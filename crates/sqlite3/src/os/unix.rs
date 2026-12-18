//! The Unix VFS: port of `os_unix.c`.
//!
//! Three VFSes are registered, as in a default C build on Linux:
//!
//! * `"unix"` (the default): POSIX advisory locks (`fcntl`).
//! * `"unix-none"`: no locking at all.
//! * `"unix-dotfile"`: a lock directory `<db>.lock` next to the database
//!   (any lock is exclusive; no shared memory, so no WAL).
//! * `"unix-excl"`: POSIX locks, but the first lock taken is an exclusive
//!   lock on the whole shared-lock range, held until close, so only one
//!   process can use the database.  Shared memory for WAL then lives on
//!   the heap.
//!
//! The dot-file, `flock()`, AFP, NFS and proxy locking styles that C
//! offers on some platforms or with `SQLITE_ENABLE_LOCKING_STYLE` are not
//! ported.
//!
//! Memory-mapped I/O (`mmap_size`) is as in C: a read-only `MAP_SHARED`
//! mapping of the start of the database file, made when the pager first
//! fetches a page (`unixFetch`) and grown with the file, serves reads and
//! fetched pages; writes always use `pwrite`.  A fetched page is copied out
//! of the mapping (the pager never writes it, and no one else changes it
//! while it is referenced), so the mapping is never borrowed.
//!
//! # POSIX locks and the inode table
//!
//! POSIX locks belong to the process, not to the file descriptor, and
//! closing *any* descriptor for a file releases all the process's locks on
//! it.  So, exactly as in C:
//!
//! * There is one `Inode` per open file (keyed by device and inode
//!   number), shared by every connection in the process.  It holds the
//!   process's lock level and counts.  A connection asking for a lock that
//!   another connection in the same process already holds just bumps the
//!   counts.
//! * When a connection closes while other connections still hold locks on
//!   the same file, its descriptor is not closed but parked on the inode's
//!   `unused` list, and closed when the last lock goes.  A later open of
//!   the same file may reuse a parked descriptor.
//!
//! The lock bytes and the `-shm` layout are those of C SQLite, so Rust and
//! C processes can share databases.
//!
//! Mutex order (as C's `unixBigLock` before `pLockMutex`): the global
//! `BIG` lock, then an inode's lock, then a shared-memory node's lock.

use std::collections::BTreeMap;
use std::fs::{File, OpenOptions, Permissions};
use std::io;
use std::os::fd::AsFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use super::simulate;
use sqlite3_os_sys::fs::{Access, access, errno};
use sqlite3_os_sys::lock::{LockKind, get_lock, set_lock};
use sqlite3_os_sys::lock_bytes::{
    PENDING_BYTE, RESERVED_BYTE, SHARED_FIRST, SHARED_SIZE, UNIX_SHM_BASE, UNIX_SHM_DMS,
};
use sqlite3_os_sys::shm::SharedMapping;
use sqlite3_os_sys::sync::full_fsync;

use super::shm_region::ShmMemory;
use super::{
    AccessCheck, DEFAULT_SECTOR_SIZE, FileControl, FileName, IoCap, LockLevel, MAX_PATHNAME,
    OpenFlags, SHM_NLOCK, ShmLockOp, ShmMapped, ShmRegion, SyncFlags, TEMP_FILE_PREFIX,
    UNIX_EPOCH_JD_MS, Vfs, VfsFile, bytes_to_path,
};
use crate::error::{ErrorCode, Result};

/// `SQLITE_DEFAULT_FILE_PERMISSIONS`
pub const DEFAULT_FILE_PERMISSIONS: u32 = 0o644;
/// `SQLITE_MAX_SYMLINKS`
const MAX_SYMLINKS: usize = 100;
/// `SQLITE_MINIMUM_FILE_DESCRIPTOR`
const MINIMUM_FILE_DESCRIPTOR: i32 = 3;
/// `SQLITE_POWERSAFE_OVERWRITE`
const POWERSAFE_OVERWRITE_DEFAULT: bool = true;

// UNIXFILE_* control flags
const EXCL: u16 = 0x01;
const RDONLY: u16 = 0x02;
const PERSIST_WAL: u16 = 0x04;
const DIRSYNC: u16 = 0x08;
const PSOW: u16 = 0x10;
const DELETE: u16 = 0x20;
const URI: u16 = 0x40;
const NOLOCK: u16 = 0x80;

// ---------------------------------------------------------------------------
// Error helpers
// ---------------------------------------------------------------------------

fn os_errno(e: &io::Error) -> i32 {
    e.raw_os_error().unwrap_or(errno::EIO)
}

/// `unixLogErrorAtLine`: log an OS error and return `code`.
fn log_error(code: ErrorCode, func: &str, path: &[u8], err: i32) -> ErrorCode {
    if crate::log::is_enabled() {
        let msg = format!(
            "os_unix: ({err}) {func}({}) - {}",
            String::from_utf8_lossy(path),
            io::Error::from_raw_os_error(err)
        );
        crate::log::log(code, msg.as_bytes());
    }
    code
}

/// `sqliteErrorFromPosixError`
fn error_from_posix(err: i32, io_err: ErrorCode) -> ErrorCode {
    match err {
        errno::EACCES
        | errno::EAGAIN
        | errno::ETIMEDOUT
        | errno::EBUSY
        | errno::EINTR
        | errno::ENOLCK => ErrorCode::BUSY,
        errno::EPERM => ErrorCode::PERM,
        _ => io_err,
    }
}

fn ebadf() -> io::Error {
    io::Error::from_raw_os_error(errno::EBADF)
}

/// Take, change or drop a POSIX lock; on failure, the `errno`.  A busy lock
/// reports `EAGAIN`.
fn posix_lock(f: &File, kind: LockKind, start: u64, len: u64) -> std::result::Result<(), i32> {
    match set_lock(f.as_fd(), kind, start, len) {
        Ok(true) => Ok(()),
        Ok(false) => Err(errno::EAGAIN),
        Err(e) => Err(os_errno(&e)),
    }
}

// ---------------------------------------------------------------------------
// The inode table (unixInodeInfo)
// ---------------------------------------------------------------------------

/// `unixFileId`
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct FileId {
    dev: u64,
    ino: u64,
}

/// A descriptor whose close was deferred (`UnixUnusedFd`).
#[derive(Debug)]
struct UnusedFd {
    file: File,
    /// `SQLITE_OPEN_READONLY` or `SQLITE_OPEN_READWRITE`
    flags: OpenFlags,
}

/// The lock fields of `unixInodeInfo`, guarded by its `pLockMutex`.
#[derive(Debug, Default)]
struct InodeLock {
    n_shared: i32,
    n_lock: i32,
    level: LockLevel,
    process_lock: bool,
    unused: Vec<UnusedFd>,
}

/// `unixInodeInfo`: what the process shares about one open file.
#[derive(Debug)]
struct Inode {
    id: FileId,
    lock: Mutex<InodeLock>,
}

impl Inode {
    fn lock(&self) -> MutexGuard<'_, InodeLock> {
        self.lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// An entry of the inode list, guarded by [`BIG`].
#[derive(Debug)]
struct InodeSlot {
    inode: Arc<Inode>,
    n_ref: usize,
    /// `pShmNode` and its `nRef`.
    shm: Option<(Arc<ShmNode>, usize)>,
}

/// `unixBigLock` and the `inodeList` it protects.
static BIG: Mutex<BTreeMap<FileId, InodeSlot>> = Mutex::new(BTreeMap::new());

fn big() -> MutexGuard<'static, BTreeMap<FileId, InodeSlot>> {
    BIG.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Number of inodes in the table (for tests).
pub fn open_inode_count() -> usize {
    big().len()
}

/// `findInodeInfo`
fn find_inode(table: &mut BTreeMap<FileId, InodeSlot>, file: &File) -> io::Result<Arc<Inode>> {
    let md = file.metadata()?;
    let id = FileId {
        dev: md.dev(),
        ino: md.ino(),
    };
    let slot = table.entry(id).or_insert_with(|| InodeSlot {
        inode: Arc::new(Inode {
            id,
            lock: Mutex::new(InodeLock::default()),
        }),
        n_ref: 0,
        shm: None,
    });
    slot.n_ref += 1;
    Ok(Arc::clone(&slot.inode))
}

/// `releaseInodeInfo`
fn release_inode(table: &mut BTreeMap<FileId, InodeSlot>, inode: &Inode) {
    if let Some(slot) = table.get_mut(&inode.id) {
        slot.n_ref -= 1;
        if slot.n_ref == 0 {
            debug_assert!(slot.shm.is_none());
            slot.inode.lock().unused.clear();
            table.remove(&inode.id);
        }
    }
}

/// `findReusableFd`: a parked descriptor for `path` opened with the same
/// read-only/read-write flag.
fn find_reusable_fd(path: &[u8], flags: OpenFlags) -> Option<UnusedFd> {
    let mut table = big();
    if table.is_empty() {
        return None;
    }
    let md = std::fs::metadata(bytes_to_path(path)).ok()?;
    let slot = table.get_mut(&FileId {
        dev: md.dev(),
        ino: md.ino(),
    })?;
    let want = flags & (OpenFlags::READONLY | OpenFlags::READWRITE);
    let mut st = slot.inode.lock();
    let i = st.unused.iter().position(|u| u.flags == want)?;
    Some(st.unused.remove(i))
}

// ---------------------------------------------------------------------------
// Opening files
// ---------------------------------------------------------------------------

/// `robust_open`: open with `O_CLOEXEC` (always, in std) and `O_NOFOLLOW`
/// as `flags` asks.  `mode` 0 means the default permissions, subject to
/// the umask; otherwise new files get exactly `mode`.  Never returns one of
/// the standard descriptors 0-2.
fn robust_open(path: &[u8], opts: &OpenOptions, mode: u32, create_excl: bool) -> io::Result<File> {
    let p = bytes_to_path(path);
    let mut o = opts.clone();
    o.mode(if mode != 0 {
        mode
    } else {
        DEFAULT_FILE_PERMISSIONS
    });
    let f = loop {
        let f = o.open(p)?;
        if std::os::fd::AsRawFd::as_raw_fd(&f) >= MINIMUM_FILE_DESCRIPTOR {
            break f;
        }
        // A standard descriptor was closed by the application.  Do not
        // let database writes land on what code elsewhere thinks is
        // stderr: occupy the slot with /dev/null and try again.
        let fd = std::os::fd::AsRawFd::as_raw_fd(&f);
        if create_excl {
            let _ = std::fs::remove_file(p);
        }
        drop(f);
        crate::log::log(
            ErrorCode::WARNING,
            format!(
                "attempt to open \"{}\" as file descriptor {fd}",
                String::from_utf8_lossy(path)
            )
            .as_bytes(),
        );
        std::mem::forget(File::open("/dev/null")?);
    };
    if mode != 0 {
        if let Ok(md) = f.metadata() {
            if md.len() == 0 && md.mode() & 0o777 != mode {
                let _ = f.set_permissions(Permissions::from_mode(mode));
            }
        }
    }
    Ok(f)
}

fn open_options(readonly: bool, create: bool, exclusive: bool) -> OpenOptions {
    let mut o = OpenOptions::new();
    o.read(true);
    if !readonly {
        o.write(true);
    }
    if exclusive {
        o.create_new(true);
    } else if create {
        o.create(true);
    }
    o.custom_flags(sqlite3_os_sys::fs::O_NOFOLLOW);
    o
}

/// `getFileMode`: permissions, owner and group of `path`.
fn get_file_mode(path: &[u8]) -> Result<(u32, u32, u32)> {
    match std::fs::metadata(bytes_to_path(path)) {
        Ok(md) => Ok((md.mode() & 0o777, md.uid(), md.gid())),
        Err(_) => Err(ErrorCode::IOERR_FSTAT),
    }
}

/// `findCreateFileMode`: the permissions (and owner) for a new file.
fn find_create_file_mode(name: &FileName, flags: OpenFlags) -> Result<(u32, u32, u32)> {
    if flags.intersects(OpenFlags::WAL | OpenFlags::MAIN_JOURNAL) {
        // "<db>-journal", "<db>-wal", "<db>-journalNN", "<db>-walNN"
        let z = &name.path;
        let mut n = z.len().saturating_sub(1);
        while n > 0 && z[n] != b'.' {
            if z[n] == b'-' {
                return get_file_mode(&z[..n]);
            }
            n -= 1;
        }
        Ok((0, 0, 0))
    } else if flags.contains(OpenFlags::DELETEONCLOSE) {
        Ok((0o600, 0, 0))
    } else if flags.contains(OpenFlags::URI) {
        match name.uri_parameter(b"modeof") {
            Some(z) => get_file_mode(z),
            None => Ok((0, 0, 0)),
        }
    } else {
        Ok((0, 0, 0))
    }
}

pub use super::{set_temp_directory, temp_directory};
static TEMPDIR_MUTEX: Mutex<()> = Mutex::new(());

/// `unixTempFileDir`
fn temp_file_dir() -> Option<Vec<u8>> {
    let configured = temp_directory();
    let env = |k: &str| std::env::var_os(k).map(|v| v.as_bytes().to_vec());
    let candidates = [
        configured,
        env("SQLITE_TMPDIR"),
        env("TMPDIR"),
        Some(b"/var/tmp".to_vec()),
        Some(b"/usr/tmp".to_vec()),
        Some(b"/tmp".to_vec()),
        Some(b".".to_vec()),
    ];
    candidates.into_iter().flatten().find(|d| {
        let p = bytes_to_path(d);
        std::fs::metadata(p).is_ok_and(|m| m.is_dir()) && access(p, Access::WriteExecute)
    })
}

/// `unixGetTempname`: a fresh name for a temporary file.  `n_buf` is the
/// C buffer size (`mxPathname`).
fn get_tempname(n_buf: usize) -> Result<Vec<u8>> {
    if simulate::io_error() {
        return Err(ErrorCode::IOERR);
    }
    let _g = TEMPDIR_MUTEX
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let dir = temp_file_dir().ok_or(ErrorCode::IOERR_GETTEMPPATH)?;
    let mut tries = 0;
    loop {
        let mut r = [0u8; 8];
        crate::random::randomness(&mut r);
        let mut name = dir.clone();
        name.extend_from_slice(
            format!("/{TEMP_FILE_PREFIX}{:x}", u64::from_ne_bytes(r)).as_bytes(),
        );
        // C formats into nBuf bytes and fails if the name did not fit.
        if name.len() + 1 >= n_buf || tries > 10 {
            return Err(ErrorCode::ERROR);
        }
        tries += 1;
        if !access(bytes_to_path(&name), Access::Exists) {
            return Ok(name);
        }
    }
}

/// `openDirectory`: open the directory containing `path`.
fn open_directory(path: &[u8]) -> Result<File> {
    let z = &path[..path.len().min(MAX_PATHNAME - 1)];
    let dir: &[u8] = match z.iter().rposition(|&c| c == b'/') {
        Some(i) if i > 0 => &z[..i],
        _ if z.first() == Some(&b'/') => b"/",
        _ => b".",
    };
    File::open(bytes_to_path(dir))
        .map_err(|e| log_error(ErrorCode::CANTOPEN, "openDirectory", dir, os_errno(&e)))
}

static RANDOMNESS_PID: AtomicU32 = AtomicU32::new(0);

// ---------------------------------------------------------------------------
// The VFS objects
// ---------------------------------------------------------------------------

/// Which locking the VFS uses (C's "finder" function).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockStyle {
    /// `posixIoMethods`
    Posix,
    /// `nolockIoMethods`
    None,
    /// `dotlockIoMethods`
    Dotfile,
}

/// A Unix VFS (`sqlite3_vfs` from `UNIXVFS(...)`).
#[derive(Debug)]
pub struct UnixVfs {
    name: &'static str,
    style: LockStyle,
}

impl UnixVfs {
    /// The VFS called `name` with locking `style`.  `"unix-excl"` selects
    /// exclusive (one-process) locking.
    pub const fn new(name: &'static str, style: LockStyle) -> Self {
        UnixVfs { name, style }
    }
}

/// The VFSes `sqlite3_os_init` registers, default first.
pub(crate) fn builtin_vfses() -> [Arc<dyn Vfs>; 4] {
    [
        Arc::new(UnixVfs::new("unix", LockStyle::Posix)),
        Arc::new(UnixVfs::new("unix-none", LockStyle::None)),
        Arc::new(UnixVfs::new("unix-dotfile", LockStyle::Dotfile)),
        Arc::new(UnixVfs::new("unix-excl", LockStyle::Posix)),
    ]
}

impl Vfs for UnixVfs {
    fn name(&self) -> &str {
        self.name
    }

    /// `unixOpen`
    fn open(
        &self,
        name: Option<&FileName>,
        mut flags: OpenFlags,
    ) -> Result<(Box<dyn VfsFile>, OpenFlags)> {
        let e_type = flags.file_type();
        let is_exclusive = flags.contains(OpenFlags::EXCLUSIVE);
        let is_delete = flags.contains(OpenFlags::DELETEONCLOSE);
        let is_create = flags.contains(OpenFlags::CREATE);
        let mut is_readonly = flags.contains(OpenFlags::READONLY);
        let is_readwrite = flags.contains(OpenFlags::READWRITE);
        let is_new_jrnl = is_create
            && (e_type == OpenFlags::SUPER_JOURNAL
                || e_type == OpenFlags::MAIN_JOURNAL
                || e_type == OpenFlags::WAL);
        debug_assert!(is_readonly != is_readwrite);
        debug_assert!(!is_create || is_readwrite);
        debug_assert!(!is_exclusive || is_create);
        debug_assert!(!is_delete || is_create);

        // A forked child must not share the parent's random sequence.
        let pid = std::process::id();
        if RANDOMNESS_PID.swap(pid, Ordering::Relaxed) != pid {
            crate::random::randomness(&mut []);
        }

        let mut reused: Option<UnusedFd> = None;
        let mut path: Option<FileName> = name.cloned();
        let is_main_db = e_type == OpenFlags::MAIN_DB;

        if is_main_db {
            if let Some(n) = name {
                reused = find_reusable_fd(&n.path, flags);
            }
        } else if name.is_none() {
            debug_assert!(is_delete && is_exclusive && is_readwrite && !is_new_jrnl);
            #[cfg(any(target_os = "linux", target_os = "android"))]
            if let Some(dir) = temp_file_dir() {
                let mut o = OpenOptions::new();
                o.read(true)
                    .write(true)
                    .mode(0o600)
                    .custom_flags(sqlite3_os_sys::fs::O_TMPFILE | sqlite3_os_sys::fs::O_EXCL);
                if let Ok(f) = o.open(bytes_to_path(&dir)) {
                    let file = UnixFile::new(self.name, f, None, NOLOCK, None, false)?;
                    return Ok((Box::new(file), flags));
                }
            }
            path = Some(FileName::new(get_tempname(self.max_pathname())?));
        }
        let zname = path.as_ref().map_or(&[][..], |p| p.path.as_slice());

        let file = match reused {
            Some(u) => u.file,
            None => {
                let none = FileName::default();
                let (mode, uid, gid) =
                    find_create_file_mode(path.as_ref().unwrap_or(&none), flags)?;
                let opts = open_options(is_readonly, is_create, is_exclusive);
                let mut res = robust_open(zname, &opts, mode, is_exclusive);
                let mut rc = None;
                if let Err(e) = &res {
                    let err = os_errno(e);
                    if is_new_jrnl
                        && err == errno::EACCES
                        && !access(bytes_to_path(zname), Access::Exists)
                    {
                        rc = Some(ErrorCode::READONLY_DIRECTORY);
                    } else if err != errno::EISDIR && is_readwrite {
                        // Fall back to read-only.
                        flags &= !(OpenFlags::READWRITE | OpenFlags::CREATE);
                        flags |= OpenFlags::READONLY;
                        is_readonly = true;
                        res = match find_reusable_fd(zname, flags) {
                            Some(u) => Ok(u.file),
                            None => {
                                robust_open(zname, &open_options(true, false, false), mode, false)
                            }
                        };
                    }
                }
                let f = match res {
                    Ok(f) => f,
                    Err(e) => {
                        let rc2 = log_error(ErrorCode::CANTOPEN, "open", zname, os_errno(&e));
                        return Err(rc.unwrap_or(rc2));
                    }
                };
                if mode != 0 && flags.intersects(OpenFlags::WAL | OpenFlags::MAIN_JOURNAL) {
                    // Make the journal belong to the database's owner (only
                    // possible for root; harmless otherwise).
                    let _ = std::os::unix::fs::fchown(&f, Some(uid), Some(gid));
                }
                f
            }
        };

        if is_delete {
            let _ = std::fs::remove_file(bytes_to_path(zname));
        }

        let mut ctrl = 0u16;
        if is_delete {
            ctrl |= DELETE;
        }
        if is_readonly {
            ctrl |= RDONLY;
        }
        let no_lock = !is_main_db || self.style == LockStyle::None;
        if no_lock {
            ctrl |= NOLOCK;
        }
        if is_new_jrnl {
            ctrl |= DIRSYNC;
        }
        if flags.contains(OpenFlags::URI) {
            ctrl |= URI;
        }
        let reuse_flags = is_main_db.then(|| flags & (OpenFlags::READONLY | OpenFlags::READWRITE));
        let mut file = if !no_lock && self.style == LockStyle::Dotfile {
            // dotlockIoMethods: no inode, a lock directory instead.
            let mut f = UnixFile::new(self.name, file, path, ctrl | NOLOCK, reuse_flags, false)?;
            f.ctrl &= !NOLOCK;
            let mut lock_path = f.path_bytes().to_vec();
            lock_path.extend_from_slice(b".lock");
            f.dotlock = Some(lock_path);
            f.verify_db_file();
            f
        } else {
            UnixFile::new(self.name, file, path, ctrl, reuse_flags, true)?
        };
        file.shm_ok = file.dotlock.is_none();
        Ok((Box::new(file), flags))
    }

    /// `unixDelete`
    fn delete(&self, path: &[u8], dir_sync: bool) -> Result<()> {
        if simulate::io_error() {
            return Err(ErrorCode::IOERR_DELETE);
        }
        if let Err(e) = std::fs::remove_file(bytes_to_path(path)) {
            let err = os_errno(&e);
            if err == errno::ENOENT || !access(bytes_to_path(path), Access::Exists) {
                return Err(ErrorCode::IOERR_DELETE_NOENT);
            }
            return Err(log_error(ErrorCode::IOERR_DELETE, "unlink", path, err));
        }
        if dir_sync {
            if let Ok(d) = open_directory(path) {
                if let Err(e) = full_fsync(d.as_fd(), false, false) {
                    return Err(log_error(
                        ErrorCode::IOERR_DIR_FSYNC,
                        "fsync",
                        path,
                        os_errno(&e),
                    ));
                }
            }
        }
        Ok(())
    }

    /// `unixAccess`
    fn access(&self, path: &[u8], check: AccessCheck) -> Result<bool> {
        if simulate::io_error() {
            return Err(ErrorCode::IOERR_ACCESS);
        }
        let p = bytes_to_path(path);
        Ok(match check {
            AccessCheck::Exists => {
                std::fs::metadata(p).is_ok_and(|m| !m.file_type().is_file() || m.len() > 0)
            }
            AccessCheck::ReadWrite | AccessCheck::Read => access(p, Access::ReadWrite),
        })
    }

    /// `unixFullPathname`
    fn full_pathname(&self, path: &[u8]) -> Result<(Vec<u8>, bool)> {
        let mut out = DbPath {
            rc: None,
            n_symlink: 0,
            out: Vec::new(),
            // The core passes a buffer of mxPathname+1 bytes.
            n_out: self.max_pathname() + 1,
        };
        if path.first() != Some(&b'/') {
            let cwd = std::env::current_dir()
                .map_err(|e| log_error(ErrorCode::CANTOPEN, "getcwd", path, os_errno(&e)))?;
            let cwd = cwd.as_os_str().as_bytes();
            if cwd.len() >= MAX_PATHNAME {
                return Err(log_error(
                    ErrorCode::CANTOPEN,
                    "getcwd",
                    path,
                    errno::ERANGE,
                ));
            }
            out.append_all(cwd);
        }
        out.append_all(path);
        if out.rc.is_some() || out.out.len() < 2 {
            return Err(ErrorCode::CANTOPEN);
        }
        Ok((out.out, out.n_symlink > 0))
    }

    /// `unixRandomness`
    fn randomness(&self, buf: &mut [u8]) -> usize {
        use std::io::Read;
        buf.fill(0);
        let pid = std::process::id();
        RANDOMNESS_PID.store(pid, Ordering::Relaxed);
        match File::open("/dev/urandom") {
            Ok(mut f) => {
                let mut got = 0;
                while got < buf.len() {
                    match f.read(&mut buf[got..]) {
                        Ok(0) => break,
                        Ok(n) => got += n,
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                        Err(_) => break,
                    }
                }
                buf.len()
            }
            Err(_) => {
                let t = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs() as i64);
                let tb = t.to_ne_bytes();
                let pb = pid.to_ne_bytes();
                let n = (tb.len() + pb.len()).min(buf.len());
                let mut both = tb.to_vec();
                both.extend_from_slice(&pb);
                buf[..n].copy_from_slice(&both[..n]);
                n
            }
        }
    }

    /// `unixSleep`
    fn sleep(&self, micros: i32) -> i32 {
        std::thread::sleep(std::time::Duration::from_micros(micros.max(0) as u64));
        micros
    }

    /// `unixCurrentTimeInt64`
    fn current_time_i64(&self) -> Result<i64> {
        let now = std::time::SystemTime::now();
        let ms = match now.duration_since(std::time::UNIX_EPOCH) {
            Ok(d) => d.as_secs() as i64 * 1000 + i64::from(d.subsec_micros()) / 1000,
            Err(e) => {
                let d = e.duration();
                -(d.as_secs() as i64 * 1000 + i64::from(d.subsec_micros()) / 1000)
            }
        };
        Ok(UNIX_EPOCH_JD_MS + ms)
    }

    /// `unixGetLastError`
    fn get_last_error(&self) -> i32 {
        io::Error::last_os_error().raw_os_error().unwrap_or(0)
    }
}

/// `DbPath`: a path under construction by [`UnixVfs::full_pathname`].
struct DbPath {
    rc: Option<ErrorCode>,
    n_symlink: usize,
    out: Vec<u8>,
    n_out: usize,
}

impl DbPath {
    /// `appendOnePathElement`
    fn append_one(&mut self, name: &[u8]) {
        debug_assert!(!name.is_empty());
        if name == b"." {
            return;
        }
        if name == b".." {
            if self.out.len() > 1 {
                debug_assert_eq!(self.out[0], b'/');
                let i = self.out.iter().rposition(|&c| c == b'/').unwrap_or(0);
                self.out.truncate(i);
            }
            return;
        }
        if self.out.len() + name.len() + 2 >= self.n_out {
            self.rc = Some(ErrorCode::ERROR);
            return;
        }
        self.out.push(b'/');
        self.out.extend_from_slice(name);
        if self.rc.is_none() {
            let p = bytes_to_path(&self.out);
            match std::fs::symlink_metadata(p) {
                Err(e) => {
                    let err = os_errno(&e);
                    if err != errno::ENOENT {
                        self.rc = Some(log_error(ErrorCode::CANTOPEN, "lstat", &self.out, err));
                    }
                }
                Ok(md) if md.file_type().is_symlink() => {
                    self.n_symlink += 1;
                    if self.n_symlink > MAX_SYMLINKS + 1 {
                        self.rc = Some(ErrorCode::CANTOPEN);
                        return;
                    }
                    let lnk = match std::fs::read_link(p) {
                        Ok(l)
                            if !l.as_os_str().is_empty() && l.as_os_str().len() < MAX_PATHNAME =>
                        {
                            l.as_os_str().as_bytes().to_vec()
                        }
                        Ok(_) => {
                            self.rc = Some(log_error(
                                ErrorCode::CANTOPEN,
                                "readlink",
                                &self.out,
                                errno::ERANGE,
                            ));
                            return;
                        }
                        Err(e) => {
                            let err = os_errno(&e);
                            self.rc =
                                Some(log_error(ErrorCode::CANTOPEN, "readlink", &self.out, err));
                            return;
                        }
                    };
                    if lnk[0] == b'/' {
                        self.out.clear();
                    } else {
                        let n = self.out.len() - name.len() - 1;
                        self.out.truncate(n);
                    }
                    self.append_all(&lnk);
                }
                Ok(_) => {}
            }
        }
    }

    /// `appendAllPathElements`
    fn append_all(&mut self, path: &[u8]) {
        for part in path.split(|&c| c == b'/') {
            if !part.is_empty() {
                self.append_one(part);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Shared memory (unixShmNode, unixShm)
// ---------------------------------------------------------------------------

/// `unixShmNode`: one per `-shm` file per process.
#[derive(Debug)]
struct ShmNode {
    filename: Vec<u8>,
    state: Mutex<ShmState>,
}

#[derive(Debug)]
struct ShmState {
    /// `hShm`; `None` when the database has an exclusive process lock
    /// (`unix-excl`) and the WAL index lives on the heap.
    file: Option<File>,
    region_size: usize,
    regions: Vec<ShmRegion>,
    readonly: bool,
    unlocked: bool,
    /// Per slot: number of shared locks held in this process, or -1 for an
    /// exclusive one.
    a_lock: [i32; SHM_NLOCK],
}

impl ShmNode {
    fn state(&self) -> MutexGuard<'_, ShmState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl ShmState {
    /// `unixShmSystemLock`
    fn system_lock(&self, kind: LockKind, ofst: u64, n: u64) -> Result<()> {
        match &self.file {
            Some(f) => posix_lock(f, kind, ofst, n).map_err(|_| ErrorCode::BUSY),
            None => Ok(()),
        }
    }

    /// `unixLockSharedMemory`: take the dead-man-switch lock, truncating
    /// the file if this is the first connection anywhere.
    fn lock_shared_memory(&mut self, filename: &[u8]) -> Result<()> {
        let f = self.file.as_ref().ok_or(ErrorCode::IOERR_LOCK)?;
        match get_lock(f.as_fd(), LockKind::Write, UNIX_SHM_DMS, 1) {
            Err(_) => return Err(ErrorCode::IOERR_LOCK),
            Ok(None) => {
                if self.readonly {
                    self.unlocked = true;
                    return Err(ErrorCode::READONLY_CANTINIT);
                }
                self.system_lock(LockKind::Write, UNIX_SHM_DMS, 1)?;
                // Truncate to 3 bytes rather than 0, as a debugging aid.
                if let Err(e) = f.set_len(3) {
                    return Err(log_error(
                        ErrorCode::IOERR_SHMOPEN,
                        "ftruncate",
                        filename,
                        os_errno(&e),
                    ));
                }
            }
            Ok(Some(c)) if c.kind == LockKind::Write => return Err(ErrorCode::BUSY),
            Ok(Some(_)) => {}
        }
        self.system_lock(LockKind::Read, UNIX_SHM_DMS, 1)
    }
}

/// `unixShm`: one connection's use of a [`ShmNode`].
#[derive(Debug)]
struct ShmConn {
    node: Arc<ShmNode>,
    shared_mask: u16,
    excl_mask: u16,
}

/// `unixShmRegionPerMap`
fn shm_regions_per_map() -> usize {
    let shmsz = 32 * 1024;
    let pgsz = sqlite3_os_sys::page_size();
    if pgsz < shmsz { 1 } else { pgsz / shmsz }
}

// ---------------------------------------------------------------------------
// unixFile
// ---------------------------------------------------------------------------

/// `SQLITE_MAX_MMAP_SIZE` (Linux and macOS, 64-bit): the most of a file
/// that is memory-mapped (`sqlite3GlobalConfig.mxMmap`).
const MAX_MMAP_SIZE: i64 = 0x7fff_0000;

/// An open file of the Unix VFS (`unixFile`).
#[derive(Debug)]
pub struct UnixFile {
    vfs_name: &'static str,
    /// `h`; `None` after `SQLITE_FCNTL_NULL_IO`.
    fd: Option<File>,
    /// `pInode`; `None` for files without locking.
    inode: Option<Arc<Inode>>,
    level: LockLevel,
    ctrl: u16,
    last_errno: i32,
    /// `zPath` and its URI parameters.  `None` for an unnamed temp file.
    path: Option<FileName>,
    sz_chunk: i32,
    sector_size: i32,
    device_characteristics: IoCap,
    /// `pPreallocatedUnused->flags`: set for main database files, whose
    /// descriptor may be parked on close.
    reuse_flags: Option<OpenFlags>,
    /// `mmapSizeMax`: the limit set with `SQLITE_FCNTL_MMAP_SIZE`.
    mmap_size_max: i64,
    /// `mmapSize`: the usable size of `map`.
    mmap_size: i64,
    /// `pMapRegion` (its length is `mmapSizeActual`): a read-only
    /// `MAP_SHARED` mapping of the start of the file.
    map: Option<SharedMapping>,
    /// `nFetchOut`: references on the mapping given out by `fetch`.
    n_fetch_out: i32,
    shm: Option<ShmConn>,
    /// `lockingContext` of `dotlockIoMethods`: the lock directory.
    dotlock: Option<Vec<u8>>,
    /// The methods have `xShmMap` (all but `dotlockIoMethods`).
    shm_ok: bool,
}

impl UnixFile {
    /// `fillInUnixFile`
    fn new(
        vfs_name: &'static str,
        file: File,
        path: Option<FileName>,
        mut ctrl: u16,
        reuse_flags: Option<OpenFlags>,
        verify: bool,
    ) -> Result<Self> {
        let uri = path.as_ref().filter(|_| ctrl & URI != 0);
        if uri.map_or(POWERSAFE_OVERWRITE_DEFAULT, |p| {
            p.uri_boolean(b"psow", POWERSAFE_OVERWRITE_DEFAULT)
        }) {
            ctrl |= PSOW;
        }
        if vfs_name == "unix-excl" {
            ctrl |= EXCL;
        }
        let inode = if ctrl & NOLOCK == 0 {
            let mut table = big();
            match find_inode(&mut table, &file) {
                Ok(i) => Some(i),
                Err(_) => return Err(ErrorCode::IOERR),
            }
        } else {
            None
        };
        let f = UnixFile {
            vfs_name,
            fd: Some(file),
            inode,
            level: LockLevel::None,
            ctrl,
            last_errno: 0,
            path,
            sz_chunk: 0,
            sector_size: 0,
            device_characteristics: IoCap(0),
            reuse_flags,
            mmap_size_max: 0,
            mmap_size: 0,
            map: None,
            n_fetch_out: 0,
            shm: None,
            dotlock: None,
            shm_ok: true,
        };
        if verify {
            f.verify_db_file();
        }
        Ok(f)
    }

    fn fd(&self) -> io::Result<&File> {
        self.fd.as_ref().ok_or_else(ebadf)
    }

    fn path_bytes(&self) -> &[u8] {
        self.path.as_ref().map_or(&[], |p| p.path.as_slice())
    }

    /// `dotlockLock`: any lock is the lock directory.
    fn dotlock_lock(&mut self, level: LockLevel) -> Result<()> {
        let path = self.dotlock.clone().unwrap_or_default();
        if self.level > LockLevel::None {
            // (C also touches the directory's timestamp.)
            self.level = level;
            return Ok(());
        }
        if let Err(e) = std::fs::create_dir(bytes_to_path(&path)) {
            if e.kind() == io::ErrorKind::AlreadyExists {
                return Err(ErrorCode::BUSY);
            }
            let err = os_errno(&e);
            let rc = error_from_posix(err, ErrorCode::IOERR_LOCK);
            if rc != ErrorCode::BUSY {
                self.last_errno = err;
            }
            return Err(rc);
        }
        self.level = level;
        Ok(())
    }

    /// `dotlockUnlock`
    fn dotlock_unlock(&mut self, level: LockLevel) -> Result<()> {
        if self.level == level {
            return Ok(());
        }
        if level == LockLevel::Shared {
            self.level = LockLevel::Shared;
            return Ok(());
        }
        let path = self.dotlock.clone().unwrap_or_default();
        if let Err(e) = std::fs::remove_dir(bytes_to_path(&path)) {
            if e.kind() == io::ErrorKind::NotFound {
                return Ok(());
            }
            self.last_errno = os_errno(&e);
            return Err(ErrorCode::IOERR_UNLOCK);
        }
        self.level = LockLevel::None;
        Ok(())
    }

    /// The current lock level (`eFileLock`).
    pub fn lock_level(&self) -> LockLevel {
        self.level
    }

    /// `fileHasMoved`
    fn has_moved(&self) -> bool {
        let Some(inode) = &self.inode else {
            return false;
        };
        match std::fs::metadata(bytes_to_path(self.path_bytes())) {
            Ok(md) => md.ino() != inode.id.ino,
            Err(_) => true,
        }
    }

    /// `verifyDbFile`: warn (through the log) about suspicious database
    /// files.
    fn verify_db_file(&self) {
        if self.ctrl & NOLOCK != 0 || !crate::log::is_enabled() {
            return;
        }
        let path = String::from_utf8_lossy(self.path_bytes()).into_owned();
        let msg = match self.fd().and_then(File::metadata) {
            Err(_) => format!("cannot fstat db file {path}"),
            Ok(md) if md.nlink() == 0 => format!("file unlinked while open: {path}"),
            Ok(md) if md.nlink() > 1 => format!("multiple links to file: {path}"),
            Ok(_) if self.has_moved() => format!("file renamed while open: {path}"),
            Ok(_) => return,
        };
        crate::log::log(ErrorCode::WARNING, msg.as_bytes());
    }

    /// `unixFileLock`: one POSIX lock call, or for `unix-excl` the single
    /// process-wide exclusive lock.
    fn file_lock(
        &self,
        st: &mut InodeLock,
        kind: LockKind,
        start: u64,
        len: u64,
    ) -> std::result::Result<(), i32> {
        let f = self.fd().map_err(|e| os_errno(&e))?;
        if self.ctrl & (EXCL | RDONLY) == EXCL {
            if !st.process_lock {
                posix_lock(f, LockKind::Write, SHARED_FIRST, SHARED_SIZE)?;
                st.process_lock = true;
                st.n_lock += 1;
            }
            Ok(())
        } else {
            posix_lock(f, kind, start, len)
        }
    }

    /// `unixIsSharingShmNode`: is some other connection (in any process)
    /// using our `-shm` file?
    fn is_sharing_shm_node(&self) -> bool {
        let Some(conn) = &self.shm else {
            return false;
        };
        if self.ctrl & EXCL != 0 {
            return false;
        }
        let st = conn.node.state();
        match &st.file {
            Some(f) => matches!(
                get_lock(f.as_fd(), LockKind::Write, UNIX_SHM_DMS, 1),
                Ok(Some(_))
            ),
            None => false,
        }
    }

    /// `posixUnlock`
    fn posix_unlock(&mut self, level: LockLevel) -> Result<()> {
        debug_assert!(level <= LockLevel::Shared);
        if self.level <= level {
            return Ok(());
        }
        let inode = Arc::clone(self.inode.as_ref().expect("locking file has an inode"));
        let mut st = inode.lock();
        let rc = (|| {
            if self.level > LockLevel::Shared {
                debug_assert_eq!(st.level, self.level);
                if level == LockLevel::Shared {
                    if let Err(e) =
                        self.file_lock(&mut st, LockKind::Read, SHARED_FIRST, SHARED_SIZE)
                    {
                        // Another process broke the locking protocol.
                        self.last_errno = e;
                        return Err(ErrorCode::IOERR_RDLOCK);
                    }
                }
                match self.file_lock(&mut st, LockKind::Unlock, PENDING_BYTE, 2) {
                    Ok(()) => st.level = LockLevel::Shared,
                    Err(e) => {
                        self.last_errno = e;
                        return Err(ErrorCode::IOERR_UNLOCK);
                    }
                }
            }
            if level == LockLevel::None {
                st.n_shared -= 1;
                let mut rc = Ok(());
                if st.n_shared == 0 {
                    if let Err(e) = self.file_lock(&mut st, LockKind::Unlock, 0, 0) {
                        rc = Err(ErrorCode::IOERR_UNLOCK);
                        self.last_errno = e;
                        self.level = LockLevel::None;
                    }
                    st.level = LockLevel::None;
                }
                st.n_lock -= 1;
                debug_assert!(st.n_lock >= 0);
                if st.n_lock == 0 {
                    st.unused.clear();
                }
                return rc;
            }
            Ok(())
        })();
        drop(st);
        if rc.is_ok() {
            self.level = level;
        }
        rc
    }

    /// `unixShmPurge` + the `nRef` bookkeeping of `unixShmUnmap`.
    fn shm_disconnect(&mut self, delete: bool) {
        let Some(conn) = self.shm.take() else {
            return;
        };
        let inode = self.inode.as_ref().expect("shm needs an inode");
        let mut table = big();
        let Some(slot) = table.get_mut(&inode.id) else {
            return;
        };
        if let Some((node, n_ref)) = &mut slot.shm {
            debug_assert!(Arc::ptr_eq(node, &conn.node));
            *n_ref -= 1;
            if *n_ref == 0 {
                if delete && node.state().file.is_some() {
                    let _ = std::fs::remove_file(bytes_to_path(&node.filename));
                }
                slot.shm = None;
            }
        }
    }

    /// `unixOpenSharedMemory`
    fn open_shared_memory(&mut self) -> Result<()> {
        debug_assert!(self.shm.is_none());
        let inode = Arc::clone(self.inode.as_ref().ok_or(ErrorCode::IOERR_SHMOPEN)?);
        let mut table = big();
        let slot = table.get_mut(&inode.id).ok_or(ErrorCode::IOERR_SHMOPEN)?;
        let mut rc = Ok(());
        if slot.shm.is_none() {
            let md = self
                .fd()
                .and_then(File::metadata)
                .map_err(|_| ErrorCode::IOERR_FSTAT)?;
            let mut filename = self.path_bytes().to_vec();
            filename.extend_from_slice(b"-shm");
            let mut st = ShmState {
                file: None,
                region_size: 0,
                regions: Vec::new(),
                readonly: false,
                unlocked: false,
                a_lock: [0; SHM_NLOCK],
            };
            if !inode.lock().process_lock {
                let mode = md.mode() & 0o777;
                let readonly_shm = self
                    .path
                    .as_ref()
                    .is_some_and(|p| p.uri_boolean(b"readonly_shm", false));
                let mut f = None;
                if !readonly_shm {
                    f = robust_open(&filename, &open_options(false, true, false), mode, false).ok();
                }
                if f.is_none() {
                    match robust_open(&filename, &open_options(true, false, false), mode, false) {
                        Ok(x) => f = Some(x),
                        Err(e) => {
                            return Err(log_error(
                                ErrorCode::CANTOPEN,
                                "open",
                                &filename,
                                os_errno(&e),
                            ));
                        }
                    }
                    st.readonly = true;
                }
                let f = f.expect("opened above");
                // If root, give the -shm file the database's owner.
                let _ = std::os::unix::fs::fchown(&f, Some(md.uid()), Some(md.gid()));
                st.file = Some(f);
                rc = st.lock_shared_memory(&filename);
                if let Err(e) = rc {
                    if e != ErrorCode::READONLY_CANTINIT {
                        return Err(e);
                    }
                }
            }
            slot.shm = Some((
                Arc::new(ShmNode {
                    filename,
                    state: Mutex::new(st),
                }),
                0,
            ));
        }
        let (node, n_ref) = slot.shm.as_mut().expect("just created");
        *n_ref += 1;
        self.shm = Some(ShmConn {
            node: Arc::clone(node),
            shared_mask: 0,
            excl_mask: 0,
        });
        rc
    }

    /// `fcntlSizeHint`
    fn size_hint(&mut self, n_byte: i64) -> Result<()> {
        if self.sz_chunk > 0 {
            let f = self.fd().map_err(|_| ErrorCode::IOERR_FSTAT)?;
            let md = f.metadata().map_err(|_| ErrorCode::IOERR_FSTAT)?;
            let chunk = i64::from(self.sz_chunk);
            let n_size = ((n_byte + chunk - 1) / chunk) * chunk;
            let size = md.len() as i64;
            if n_size > size {
                // No posix_fallocate: write one byte at the end of each
                // file-system block in the new region, as C does without it.
                let n_blk = (md.blksize() as i64).max(1);
                let mut i_write = (size / n_blk) * n_blk + n_blk - 1;
                while i_write < n_size + n_blk - 1 {
                    if i_write >= n_size {
                        i_write = n_size - 1;
                    }
                    if self.write_some(&[0], i_write) != Ok(1) {
                        return Err(ErrorCode::IOERR_WRITE);
                    }
                    i_write += n_blk;
                }
            }
        }
        if self.mmap_size_max > 0 && n_byte > self.mmap_size {
            if self.sz_chunk <= 0 {
                if let Err(e) = self.fd().and_then(|f| f.set_len(n_byte.max(0) as u64)) {
                    self.last_errno = os_errno(&e);
                    return Err(log_error(
                        ErrorCode::IOERR_TRUNCATE,
                        "ftruncate",
                        self.path_bytes(),
                        self.last_errno,
                    ));
                }
            }
            return self.map_file(n_byte);
        }
        Ok(())
    }

    /// `unixUnmapfile`
    fn unmap_file(&mut self) {
        debug_assert_eq!(self.n_fetch_out, 0);
        self.map = None;
        self.mmap_size = 0;
    }

    /// `unixRemapfile`: map the first `n_new` bytes afresh (C may extend
    /// the old mapping in place, which comes to the same).  On failure the
    /// error is logged and memory-mapped I/O is turned off for the file.
    fn remap_file(&mut self, n_new: i64) {
        debug_assert!(self.n_fetch_out == 0 && n_new > self.mmap_size && n_new > 0);
        let pgsz = sqlite3_os_sys::page_size() as i64;
        // (The name C logs: "mremap" if it tried to grow the old mapping.)
        let func = if self.map.is_some() && (self.mmap_size & !(pgsz - 1)) > 0 {
            "mremap"
        } else {
            "mmap"
        };
        self.map = None;
        let r = self
            .fd()
            .and_then(|f| SharedMapping::map(f, 0, n_new as usize, false));
        match r {
            Ok(m) => {
                self.map = Some(m);
                self.mmap_size = n_new;
            }
            Err(e) => {
                self.mmap_size = 0;
                let _ = log_error(ErrorCode::OK, func, self.path_bytes(), os_errno(&e));
                self.mmap_size_max = 0;
            }
        }
    }

    /// `unixMapfile`: map the first `n_map` bytes (the whole file if
    /// negative), up to the limit; nothing while references are out.
    fn map_file(&mut self, n_map: i64) -> Result<()> {
        if self.n_fetch_out > 0 {
            return Ok(());
        }
        let mut n = n_map;
        if n < 0 {
            n = match self.fd().and_then(File::metadata) {
                Ok(md) => md.len() as i64,
                Err(_) => return Err(ErrorCode::IOERR_FSTAT),
            };
        }
        if n > self.mmap_size_max {
            n = self.mmap_size_max;
        }
        if n != self.mmap_size {
            if n > self.mmap_size {
                self.remap_file(n);
            } else if n == 0 {
                self.unmap_file();
            } else {
                // (C would remap to the smaller size; a shorter view of the
                // same mapping is the same.)
                self.mmap_size = n;
            }
        }
        Ok(())
    }

    /// `seekAndWrite`: one `pwrite`; the count written or the `errno`.
    fn write_some(&self, buf: &[u8], offset: i64) -> std::result::Result<usize, i32> {
        let f = self.fd().map_err(|e| os_errno(&e))?;
        let n = buf.len() & 0x1ffff;
        debug_assert_eq!(n, buf.len());
        loop {
            match f.write_at(&buf[..n], offset as u64) {
                Ok(w) => return Ok(w),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(os_errno(&e)),
            }
        }
    }

    /// `seekAndRead`: read until `buf` is full or end of file; the count
    /// read or the `errno`.
    fn read_some(&self, buf: &mut [u8], mut offset: i64) -> std::result::Result<usize, i32> {
        let f = self.fd().map_err(|e| os_errno(&e))?;
        let mut got = 0;
        while got < buf.len() {
            let r = f.read_at(&mut buf[got..], offset as u64);
            // (C's errno is then whatever it was: taken as no error.)
            if simulate::io_error() {
                return Err(0);
            }
            match r {
                Ok(0) => break,
                Ok(n) => {
                    got += n;
                    offset += n as i64;
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(os_errno(&e)),
            }
        }
        Ok(got)
    }

    /// The write loop of `unixWrite`.
    fn write_all(&mut self, buf: &[u8], offset: i64) -> Result<()> {
        // (C's loop writes nothing, successfully, for an empty buffer.)
        if buf.is_empty() {
            return Ok(());
        }
        let mut off = offset;
        let mut rest = buf;
        loop {
            match self.write_some(rest, off) {
                Ok(w) if w >= rest.len() => return Ok(()),
                Ok(0) => {
                    self.last_errno = 0;
                    return Err(ErrorCode::FULL);
                }
                Ok(w) => {
                    rest = &rest[w..];
                    off += w as i64;
                }
                Err(e) => {
                    self.last_errno = e;
                    if e == errno::ENOSPC {
                        self.last_errno = 0;
                        return Err(ErrorCode::FULL);
                    }
                    return Err(ErrorCode::IOERR_WRITE);
                }
            }
        }
    }

    /// `unixTruncate` after its simulated error.
    fn truncate_file(&mut self, size: i64) -> Result<()> {
        let mut n = size;
        if self.sz_chunk > 0 {
            let c = i64::from(self.sz_chunk);
            n = ((n + c - 1) / c) * c;
        }
        match self.fd().and_then(|f| f.set_len(n.max(0) as u64)) {
            Ok(()) => {
                // Data past the new end is read with read() from now on.
                if n < self.mmap_size {
                    self.mmap_size = n;
                }
                Ok(())
            }
            Err(e) => {
                self.last_errno = os_errno(&e);
                Err(log_error(
                    ErrorCode::IOERR_TRUNCATE,
                    "ftruncate",
                    self.path_bytes(),
                    self.last_errno,
                ))
            }
        }
    }

    /// `unixSync` after its simulated full disk.
    fn sync_file(&mut self, flags: SyncFlags) -> Result<()> {
        let mut r = self
            .fd()
            .and_then(|f| full_fsync(f.as_fd(), flags.is_full(), flags.is_data_only()));
        if simulate::io_error() {
            r = Err(io::Error::from_raw_os_error(0));
        }
        if let Err(e) = r {
            self.last_errno = os_errno(&e);
            return Err(log_error(
                ErrorCode::IOERR_FSYNC,
                "full_fsync",
                self.path_bytes(),
                self.last_errno,
            ));
        }
        if self.ctrl & DIRSYNC != 0 {
            if let Ok(d) = open_directory(self.path_bytes()) {
                let _ = full_fsync(d.as_fd(), false, false);
            }
            self.ctrl &= !DIRSYNC;
        }
        Ok(())
    }

    /// `unixFileSize` from the `fstat`.
    fn file_size_of(&mut self, r: io::Result<std::fs::Metadata>) -> Result<i64> {
        match r {
            Ok(md) => {
                // A one-byte file is reported as empty (Mac msdos
                // workaround in findInodeInfo, ticket #3260).
                let n = md.len() as i64;
                Ok(if n == 1 { 0 } else { n })
            }
            Err(e) => {
                self.last_errno = os_errno(&e);
                Err(ErrorCode::IOERR_FSTAT)
            }
        }
    }
}

impl VfsFile for UnixFile {
    /// `unixRead`
    fn read(&mut self, buf: &mut [u8], offset: i64) -> Result<()> {
        debug_assert!(offset >= 0 && !buf.is_empty());
        // As much as the memory mapping covers is copied from it.
        let mut buf = buf;
        let mut offset = offset;
        if offset < self.mmap_size {
            if let Some(m) = &self.map {
                let n = ((self.mmap_size - offset) as usize).min(buf.len());
                m.read_bytes(offset as usize, &mut buf[..n]);
                if n == buf.len() {
                    return Ok(());
                }
                buf = &mut buf[n..];
                offset += n as i64;
            }
        }
        match self.read_some(buf, offset) {
            Ok(n) if n == buf.len() => Ok(()),
            Ok(n) => {
                self.last_errno = 0;
                buf[n..].fill(0);
                Err(ErrorCode::IOERR_SHORT_READ)
            }
            Err(e) => {
                self.last_errno = e;
                #[cfg(target_vendor = "apple")]
                if e == errno::EDEVERR {
                    return Err(ErrorCode::IOERR_CORRUPTFS);
                }
                if e == errno::ERANGE || e == errno::EIO || e == errno::ENXIO {
                    Err(ErrorCode::IOERR_CORRUPTFS)
                } else {
                    Err(ErrorCode::IOERR_READ)
                }
            }
        }
    }

    /// `unixWrite`
    fn write(&mut self, buf: &[u8], offset: i64) -> Result<()> {
        let r = self.write_all(buf, offset);
        // The simulated errors come after the write, which has happened.
        if simulate::io_error() {
            if self.last_errno == errno::ENOSPC {
                self.last_errno = 0;
                return Err(ErrorCode::FULL);
            }
            return Err(ErrorCode::IOERR_WRITE);
        }
        if simulate::diskfull_error() {
            self.last_errno = 0;
            return Err(ErrorCode::FULL);
        }
        r
    }

    /// `unixTruncate`
    fn truncate(&mut self, size: i64) -> Result<()> {
        if simulate::io_error() {
            return Err(ErrorCode::IOERR_TRUNCATE);
        }
        self.truncate_file(size)
    }

    /// `unixSync`
    fn sync(&mut self, flags: SyncFlags) -> Result<()> {
        if simulate::diskfull_error() {
            return Err(ErrorCode::FULL);
        }
        self.sync_file(flags)
    }

    /// `unixFileSize`
    fn file_size(&mut self) -> Result<i64> {
        let r = self.fd().and_then(File::metadata);
        if simulate::io_error() {
            self.last_errno = 0;
            return Err(ErrorCode::IOERR_FSTAT);
        }
        self.file_size_of(r)
    }

    /// `unixLock`
    fn lock(&mut self, level: LockLevel) -> Result<()> {
        if self.level >= level {
            return Ok(());
        }
        if self.dotlock.is_some() {
            return self.dotlock_lock(level);
        }
        if self.inode.is_none() {
            return Ok(()); // nolockLock
        }
        debug_assert!(self.level != LockLevel::None || level == LockLevel::Shared);
        debug_assert!(level != LockLevel::Pending);
        debug_assert!(level != LockLevel::Reserved || self.level == LockLevel::Shared);

        let inode = Arc::clone(self.inode.as_ref().expect("checked"));
        let mut st = inode.lock();

        // Another connection of this process holds a lock that excludes
        // this one.
        if self.level != st.level && (st.level >= LockLevel::Pending || level > LockLevel::Shared) {
            return Err(ErrorCode::BUSY);
        }

        // Another connection of this process already holds SHARED or
        // RESERVED: just count this one.
        if level == LockLevel::Shared
            && (st.level == LockLevel::Shared || st.level == LockLevel::Reserved)
        {
            debug_assert!(self.level == LockLevel::None && st.n_shared > 0);
            self.level = LockLevel::Shared;
            st.n_shared += 1;
            st.n_lock += 1;
            return Ok(());
        }

        // A PENDING lock is needed before SHARED (released again at once)
        // and before EXCLUSIVE.
        if level == LockLevel::Shared
            || (level == LockLevel::Exclusive && self.level == LockLevel::Reserved)
        {
            let kind = if level == LockLevel::Shared {
                LockKind::Read
            } else {
                LockKind::Write
            };
            if let Err(e) = self.file_lock(&mut st, kind, PENDING_BYTE, 1) {
                let rc = error_from_posix(e, ErrorCode::IOERR_LOCK);
                if rc != ErrorCode::BUSY {
                    self.last_errno = e;
                }
                return Err(rc);
            }
            if level == LockLevel::Exclusive {
                self.level = LockLevel::Pending;
                st.level = LockLevel::Pending;
            }
        }

        let mut rc = Ok(());
        if level == LockLevel::Shared {
            debug_assert!(st.n_shared == 0 && st.level == LockLevel::None);
            let mut t_errno = 0;
            if let Err(e) = self.file_lock(&mut st, LockKind::Read, SHARED_FIRST, SHARED_SIZE) {
                t_errno = e;
                rc = Err(error_from_posix(e, ErrorCode::IOERR_LOCK));
            }
            if let Err(e) = self.file_lock(&mut st, LockKind::Unlock, PENDING_BYTE, 1) {
                if rc.is_ok() {
                    t_errno = e;
                    rc = Err(ErrorCode::IOERR_UNLOCK);
                }
            }
            match rc {
                Err(e) => {
                    if e != ErrorCode::BUSY {
                        self.last_errno = t_errno;
                    }
                    return Err(e);
                }
                Ok(()) => {
                    self.level = LockLevel::Shared;
                    st.n_lock += 1;
                    st.n_shared = 1;
                }
            }
        } else if level == LockLevel::Exclusive && st.n_shared > 1 {
            // Another connection in this process still reads.
            rc = Err(ErrorCode::BUSY);
        } else if self.is_sharing_shm_node() {
            // Closing a WAL database while another process still uses the
            // -shm file: the database locks must have been broken.
            rc = Err(ErrorCode::BUSY);
        } else {
            debug_assert!(self.level != LockLevel::None);
            let (start, len) = if level == LockLevel::Reserved {
                (RESERVED_BYTE, 1)
            } else {
                (SHARED_FIRST, SHARED_SIZE)
            };
            if let Err(e) = self.file_lock(&mut st, LockKind::Write, start, len) {
                let c = error_from_posix(e, ErrorCode::IOERR_LOCK);
                if c != ErrorCode::BUSY {
                    self.last_errno = e;
                }
                rc = Err(c);
            }
        }

        if rc.is_ok() {
            self.level = level;
            st.level = level;
        }
        rc
    }

    /// `unixUnlock`
    fn unlock(&mut self, level: LockLevel) -> Result<()> {
        if self.dotlock.is_some() {
            return self.dotlock_unlock(level);
        }
        if self.inode.is_none() {
            return Ok(()); // nolockUnlock
        }
        self.posix_unlock(level)
    }

    /// `unixCheckReservedLock`
    fn check_reserved_lock(&mut self) -> Result<bool> {
        // (nolockCheckReservedLock simulates nothing.)
        if (self.dotlock.is_some() || self.inode.is_some()) && simulate::io_error() {
            return Err(ErrorCode::IOERR_CHECKRESERVEDLOCK);
        }
        if let Some(path) = &self.dotlock {
            // dotlockCheckReservedLock
            return Ok(self.level < LockLevel::Shared
                && std::fs::symlink_metadata(bytes_to_path(path)).is_ok());
        }
        let Some(inode) = self.inode.clone() else {
            return Ok(false);
        };
        debug_assert!(self.level <= LockLevel::Shared);
        let st = inode.lock();
        if st.level > LockLevel::Shared {
            return Ok(true);
        }
        if st.process_lock {
            return Ok(false);
        }
        let f = self.fd().map_err(|_| ErrorCode::IOERR_CHECKRESERVEDLOCK)?;
        match get_lock(f.as_fd(), LockKind::Write, RESERVED_BYTE, 1) {
            Ok(c) => Ok(c.is_some()),
            Err(e) => {
                self.last_errno = os_errno(&e);
                Err(ErrorCode::IOERR_CHECKRESERVEDLOCK)
            }
        }
    }

    /// `unixFileControl`
    fn file_control(&mut self, op: &mut FileControl) -> Result<()> {
        fn mode_bit(ctrl: &mut u16, mask: u16, arg: &mut i32) {
            if *arg < 0 {
                *arg = i32::from(*ctrl & mask != 0);
            } else if *arg == 0 {
                *ctrl &= !mask;
            } else {
                *ctrl |= mask;
            }
        }
        match op {
            FileControl::NullIo => {
                self.fd = None;
                Ok(())
            }
            FileControl::LockState(l) => {
                *l = self.level;
                Ok(())
            }
            FileControl::LastErrno(e) => {
                *e = self.last_errno;
                Ok(())
            }
            FileControl::ChunkSize(n) => {
                self.sz_chunk = *n;
                Ok(())
            }
            FileControl::SizeHint(n) => {
                let n = *n;
                crate::malloc::begin_benign_malloc();
                simulate::set_benign(true);
                let rc = self.size_hint(n);
                simulate::set_benign(false);
                crate::malloc::end_benign_malloc();
                rc
            }
            FileControl::PersistWal(a) => {
                mode_bit(&mut self.ctrl, PERSIST_WAL, a);
                Ok(())
            }
            FileControl::PowersafeOverwrite(a) => {
                mode_bit(&mut self.ctrl, PSOW, a);
                Ok(())
            }
            FileControl::VfsName(out) => {
                *out = Some(self.vfs_name.to_owned());
                Ok(())
            }
            FileControl::TempFilename(out) => {
                *out = get_tempname(MAX_PATHNAME).ok();
                Ok(())
            }
            FileControl::HasMoved(out) => {
                *out = self.has_moved();
                Ok(())
            }
            FileControl::MmapSize(n) => {
                let new = (*n).min(MAX_MMAP_SIZE);
                *n = self.mmap_size_max;
                if new >= 0 && new != self.mmap_size_max && self.n_fetch_out == 0 {
                    self.mmap_size_max = new;
                    if self.mmap_size > 0 {
                        self.unmap_file();
                        return self.map_file(-1);
                    }
                }
                Ok(())
            }
            FileControl::ExternalReader(out) => {
                *out = false;
                if let Some(conn) = &self.shm {
                    let st = conn.node.state();
                    if let Some(f) = &st.file {
                        match get_lock(
                            f.as_fd(),
                            LockKind::Write,
                            UNIX_SHM_BASE + 3,
                            SHM_NLOCK as u64 - 3,
                        ) {
                            Ok(c) => *out = c.is_some(),
                            Err(_) => return Err(ErrorCode::IOERR_LOCK),
                        }
                    }
                }
                Ok(())
            }
            _ => Err(ErrorCode::NOTFOUND),
        }
    }

    /// `unixSectorSize`
    fn sector_size(&mut self) -> i32 {
        self.set_device_characteristics();
        self.sector_size
    }

    /// `unixDeviceCharacteristics`
    fn device_characteristics(&mut self) -> IoCap {
        self.set_device_characteristics();
        self.device_characteristics
    }

    fn has_shm(&self) -> bool {
        self.shm_ok
    }

    /// `unixShmMap`
    fn shm_map(&mut self, region: usize, region_size: usize, extend: u8) -> Result<ShmMapped> {
        if self.shm.is_none() {
            self.open_shared_memory()?;
        }
        let node = Arc::clone(&self.shm.as_ref().expect("opened").node);
        let mut st = node.state();
        let mut rc = Ok(());
        if st.unlocked {
            rc = st.lock_shared_memory(&node.filename);
            if rc.is_ok() {
                st.unlocked = false;
            }
        }
        if rc.is_ok() {
            rc = map_regions(&mut st, &node.filename, region, region_size, extend != 0);
        }
        let out = ShmMapped {
            region: st.regions.get(region).cloned(),
            readonly: st.readonly,
        };
        rc.map(|()| out)
    }

    /// `unixShmLock`
    fn shm_lock(&mut self, ofst: usize, n: usize, op: ShmLockOp) -> Result<()> {
        let Some(conn) = self.shm.as_mut() else {
            return Err(ErrorCode::IOERR_SHMLOCK);
        };
        debug_assert!(n >= 1 && ofst + n <= SHM_NLOCK);
        debug_assert!(n == 1 || !op.is_shared());
        let mask: u16 = ((1u32 << (ofst + n)) - (1u32 << ofst)) as u16;
        debug_assert!(op != ShmLockOp::LockExclusive || conn.excl_mask & mask == 0);

        let work = (op.is_unlock() && (conn.excl_mask | conn.shared_mask) & mask != 0)
            || (op == ShmLockOp::LockShared && conn.shared_mask & mask == 0)
            || op == ShmLockOp::LockExclusive;
        if !work {
            return Ok(());
        }
        let node = Arc::clone(&conn.node);
        let mut st = node.state();
        let base = UNIX_SHM_BASE + ofst as u64;
        let mut rc = Ok(());
        if op.is_unlock() {
            let mut unlock = true;
            if op.is_shared() {
                debug_assert!(st.a_lock[ofst] >= 1);
                if st.a_lock[ofst] > 1 {
                    unlock = false;
                    st.a_lock[ofst] -= 1;
                    conn.shared_mask &= !mask;
                }
            }
            if unlock {
                rc = st.system_lock(LockKind::Unlock, base, n as u64);
                if rc.is_ok() {
                    st.a_lock[ofst..ofst + n].fill(0);
                    conn.shared_mask &= !mask;
                    conn.excl_mask &= !mask;
                }
            }
        } else if op.is_shared() {
            if st.a_lock[ofst] < 0 {
                rc = Err(ErrorCode::BUSY);
            } else if st.a_lock[ofst] == 0 {
                rc = st.system_lock(LockKind::Read, base, n as u64);
            }
            if rc.is_ok() {
                conn.shared_mask |= mask;
                st.a_lock[ofst] += 1;
            }
        } else {
            debug_assert!(conn.shared_mask & mask == 0);
            if st.a_lock[ofst..ofst + n].iter().any(|&x| x != 0) {
                rc = Err(ErrorCode::BUSY);
            } else {
                rc = st.system_lock(LockKind::Write, base, n as u64);
                if rc.is_ok() {
                    conn.excl_mask |= mask;
                    st.a_lock[ofst..ofst + n].fill(-1);
                }
            }
        }
        rc
    }

    /// `unixShmBarrier`
    fn shm_barrier(&mut self) {
        std::sync::atomic::fence(Ordering::SeqCst);
        drop(big()); // also the mutex, for redundancy, as C does
    }

    /// `unixShmUnmap`
    fn shm_unmap(&mut self, delete: bool) -> Result<()> {
        self.shm_disconnect(delete);
        Ok(())
    }

    /// `unixFetch`: the page from the mapping (made first if there is
    /// none), if the mapping covers it and 256 bytes more.
    fn fetch(&mut self, offset: i64, amt: usize) -> Result<Option<Vec<u8>>> {
        // (C keeps 256 bytes of mapped memory after a page: a corrupt
        // database may make it read a little past the page.)
        const EOF_BUFFER: i64 = 256;
        if self.mmap_size_max <= 0 {
            return Ok(None);
        }
        if self.map.is_none() {
            self.map_file(-1)?;
        }
        if self.mmap_size >= offset + amt as i64 + EOF_BUFFER {
            if let Some(m) = &self.map {
                let mut v = vec![0u8; amt];
                m.read_bytes(offset as usize, &mut v);
                self.n_fetch_out += 1;
                return Ok(Some(v));
            }
        }
        Ok(None)
    }

    /// `unixUnfetch`
    fn unfetch(&mut self, _offset: i64, page: bool) -> Result<()> {
        if page {
            self.n_fetch_out -= 1;
        } else {
            debug_assert_eq!(self.n_fetch_out, 0);
            self.unmap_file();
        }
        debug_assert!(self.n_fetch_out >= 0);
        Ok(())
    }
}

impl UnixFile {
    /// `setDeviceCharacteristics` (non-QNX version).
    fn set_device_characteristics(&mut self) {
        if self.sector_size == 0 {
            if self.ctrl & PSOW != 0 {
                self.device_characteristics =
                    self.device_characteristics | IoCap::POWERSAFE_OVERWRITE;
            }
            self.device_characteristics = self.device_characteristics | IoCap::SUBPAGE_READ;
            self.sector_size = DEFAULT_SECTOR_SIZE;
        }
    }
}

/// The region-mapping part of `unixShmMap`.
fn map_regions(
    st: &mut ShmState,
    filename: &[u8],
    region: usize,
    region_size: usize,
    extend: bool,
) -> Result<()> {
    let per_map = shm_regions_per_map();
    let n_req = ((region + per_map) / per_map) * per_map;
    if st.regions.len() >= n_req {
        return Ok(());
    }
    debug_assert!(st.regions.is_empty() || st.region_size == region_size);
    st.region_size = region_size;
    let n_byte = (n_req * region_size) as u64;
    if let Some(f) = &st.file {
        let size = f.metadata().map_err(|_| ErrorCode::IOERR_SHMSIZE)?.len();
        if size < n_byte {
            if !extend {
                return Ok(());
            }
            // Write the last byte of each new page so that the OS
            // allocates them now (fewer SIGBUS surprises later).
            const PGSZ: u64 = 4096;
            for pg in size / PGSZ..n_byte / PGSZ {
                loop {
                    match f.write_at(&[0], pg * PGSZ + PGSZ - 1) {
                        Ok(1) => break,
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                        Ok(_) => {
                            return Err(log_error(
                                ErrorCode::IOERR_SHMSIZE,
                                "write",
                                filename,
                                errno::EIO,
                            ));
                        }
                        Err(e) => {
                            return Err(log_error(
                                ErrorCode::IOERR_SHMSIZE,
                                "write",
                                filename,
                                os_errno(&e),
                            ));
                        }
                    }
                }
            }
        }
    }
    while st.regions.len() < n_req {
        let n_map = region_size * per_map;
        let mem = match &st.file {
            Some(f) => {
                let off = (region_size * st.regions.len()) as u64;
                match SharedMapping::map(f, off, n_map, !st.readonly) {
                    Ok(m) => ShmMemory::Mapped(Box::new(m)),
                    Err(e) => {
                        return Err(log_error(
                            ErrorCode::IOERR_SHMMAP,
                            "mmap",
                            filename,
                            os_errno(&e),
                        ));
                    }
                }
            }
            None => ShmMemory::heap(n_map),
        };
        let mem = Arc::new(mem);
        for i in 0..per_map {
            st.regions.push(ShmRegion::new(
                Arc::clone(&mem),
                region_size * i,
                region_size,
            ));
        }
    }
    Ok(())
}

impl Drop for UnixFile {
    /// `unixClose` / `nolockClose`
    fn drop(&mut self) {
        // (closeUnixFile)
        self.n_fetch_out = 0;
        self.unmap_file();
        if self.shm.is_some() {
            self.shm_disconnect(false);
        }
        if self.dotlock.is_some() {
            // dotlockClose
            let _ = self.dotlock_unlock(LockLevel::None);
            return;
        }
        let Some(inode) = self.inode.clone() else {
            return; // nolockClose: just close the descriptor
        };
        self.verify_db_file();
        let _ = self.posix_unlock(LockLevel::None);
        self.inode = None;
        let mut table = big();
        {
            let mut st = inode.lock();
            if st.n_lock > 0 {
                // Closing would drop the locks of other connections in this
                // process: park the descriptor until they are released.
                if let Some(file) = self.fd.take() {
                    st.unused.push(UnusedFd {
                        file,
                        flags: self.reuse_flags.unwrap_or(OpenFlags::READWRITE),
                    });
                }
            }
        }
        release_inode(&mut table, &inode);
        // Close our descriptor while still holding the table lock.
        self.fd = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::os::{AccessCheck, vfs_find};

    fn tmpdir(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!(
            "sqlite-rs-unit-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d.canonicalize().unwrap()
    }

    fn name(p: &std::path::Path) -> FileName {
        FileName::new(p.as_os_str().as_bytes())
    }

    const RWC: OpenFlags = OpenFlags(0x0000_0002 | 0x0000_0004 | 0x0000_0100);

    #[test]
    fn open_read_write_truncate() {
        let d = tmpdir("rw");
        let vfs = vfs_find(Some("unix")).unwrap();
        let (mut f, out) = vfs.open(Some(&name(&d.join("a.db"))), RWC).unwrap();
        assert_eq!(out, RWC);
        f.write(b"hello world", 100).unwrap();
        assert_eq!(f.file_size().unwrap(), 111);
        let mut b = [9u8; 5];
        f.read(&mut b, 106).unwrap();
        assert_eq!(&b, b"world");
        let mut b = [9u8; 8];
        assert_eq!(f.read(&mut b, 108), Err(ErrorCode::IOERR_SHORT_READ));
        assert_eq!(&b, b"rld\0\0\0\0\0");
        f.truncate(50).unwrap();
        assert_eq!(f.file_size().unwrap(), 50);
        let mut fc = FileControl::ChunkSize(64);
        f.file_control(&mut fc).unwrap();
        f.truncate(65).unwrap();
        assert_eq!(f.file_size().unwrap(), 128);
        let mut fc = FileControl::SizeHint(300);
        f.file_control(&mut fc).unwrap();
        assert_eq!(f.file_size().unwrap(), 320);
        f.sync(SyncFlags::NORMAL).unwrap();
        assert_eq!(f.sector_size(), 4096);
        assert_eq!(
            f.device_characteristics(),
            IoCap::POWERSAFE_OVERWRITE | IoCap::SUBPAGE_READ
        );
        let mut fc = FileControl::VfsName(None);
        f.file_control(&mut fc).unwrap();
        assert_eq!(fc, FileControl::VfsName(Some("unix".into())));
        let mut fc = FileControl::Other { op: 999, arg: 0 };
        assert_eq!(f.file_control(&mut fc), Err(ErrorCode::NOTFOUND));
        drop(f);
        let p = d.join("a.db");
        let pb = p.as_os_str().as_bytes();
        assert!(vfs.access(pb, AccessCheck::Exists).unwrap());
        assert!(vfs.access(pb, AccessCheck::ReadWrite).unwrap());
        vfs.delete(pb, true).unwrap();
        assert!(!vfs.access(pb, AccessCheck::Exists).unwrap());
        assert_eq!(vfs.delete(pb, false), Err(ErrorCode::IOERR_DELETE_NOENT));
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn empty_file_does_not_exist_for_access() {
        let d = tmpdir("empty");
        let p = d.join("e");
        std::fs::write(&p, b"").unwrap();
        let vfs = vfs_find(None).unwrap();
        assert!(
            !vfs.access(p.as_os_str().as_bytes(), AccessCheck::Exists)
                .unwrap()
        );
        assert!(
            vfs.access(d.as_os_str().as_bytes(), AccessCheck::Exists)
                .unwrap()
        );
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn missing_file_cannot_open_without_create() {
        let d = tmpdir("missing");
        let vfs = vfs_find(None).unwrap();
        let flags = OpenFlags::READWRITE | OpenFlags::MAIN_DB;
        let r = vfs.open(Some(&name(&d.join("nope.db"))), flags);
        assert_eq!(r.err(), Some(ErrorCode::CANTOPEN));
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn readwrite_falls_back_to_readonly() {
        let d = tmpdir("ro");
        let p = d.join("ro.db");
        std::fs::write(&p, b"x").unwrap();
        std::fs::set_permissions(&p, Permissions::from_mode(0o444)).unwrap();
        let vfs = vfs_find(None).unwrap();
        let r = vfs.open(Some(&name(&p)), OpenFlags::READWRITE | OpenFlags::MAIN_DB);
        // Root ignores permissions; otherwise the open falls back.
        if let Ok((_f, out)) = r {
            if !access(&p, Access::ReadWrite) {
                assert!(out.contains(OpenFlags::READONLY));
                assert!(!out.contains(OpenFlags::READWRITE));
            }
        }
        std::fs::set_permissions(&p, Permissions::from_mode(0o644)).unwrap();
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn temp_files_vanish() {
        let vfs = vfs_find(None).unwrap();
        let flags = OpenFlags::READWRITE
            | OpenFlags::CREATE
            | OpenFlags::EXCLUSIVE
            | OpenFlags::DELETEONCLOSE
            | OpenFlags::TEMP_JOURNAL;
        let (mut f, _) = vfs.open(None, flags).unwrap();
        f.write(&[1, 2, 3], 0).unwrap();
        let mut b = [0u8; 3];
        f.read(&mut b, 0).unwrap();
        assert_eq!(b, [1, 2, 3]);
        let mut fc = FileControl::TempFilename(None);
        f.file_control(&mut fc).unwrap();
        let FileControl::TempFilename(Some(n)) = fc else {
            panic!("{fc:?}")
        };
        assert!(String::from_utf8(n).unwrap().contains("/etilqs_"));
    }

    #[test]
    fn full_pathname_canonicalizes() {
        let d = tmpdir("path");
        let vfs = vfs_find(None).unwrap();
        let db = d.as_os_str().as_bytes();
        let mut input = db.to_vec();
        input.extend_from_slice(b"/./x/../y//z.db");
        let (out, sym) = vfs.full_pathname(&input).unwrap();
        let mut want = db.to_vec();
        want.extend_from_slice(b"/y/z.db");
        assert_eq!(
            String::from_utf8_lossy(&out),
            String::from_utf8_lossy(&want)
        );
        assert!(!sym);
        // Through a symlink.
        std::fs::create_dir(d.join("real")).unwrap();
        std::os::unix::fs::symlink("real", d.join("link")).unwrap();
        let mut input = db.to_vec();
        input.extend_from_slice(b"/link/f.db");
        let (out, sym) = vfs.full_pathname(&input).unwrap();
        let mut want = db.to_vec();
        want.extend_from_slice(b"/real/f.db");
        assert_eq!(out, want);
        assert!(sym);
        // Relative paths resolve against the working directory.
        let (out, _) = vfs.full_pathname(b"rel.db").unwrap();
        assert!(out.starts_with(b"/") && out.ends_with(b"/rel.db"));
        // Too long.
        let long = vec![b'a'; 600];
        assert_eq!(vfs.full_pathname(&long).err(), Some(ErrorCode::CANTOPEN));
        // Symlink loop.
        std::os::unix::fs::symlink("loop2", d.join("loop1")).unwrap();
        std::os::unix::fs::symlink("loop1", d.join("loop2")).unwrap();
        let mut input = db.to_vec();
        input.extend_from_slice(b"/loop1");
        assert_eq!(vfs.full_pathname(&input).err(), Some(ErrorCode::CANTOPEN));
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn time_and_randomness() {
        let vfs = vfs_find(None).unwrap();
        let t = vfs.current_time_i64().unwrap();
        // Julian day of 2020-01-01 is 2458849.5.
        assert!(t > 2_458_849 * 86_400_000 + 43_200_000, "{t}");
        let mut a = [0u8; 44];
        let mut b = [0u8; 44];
        assert_eq!(vfs.randomness(&mut a), 44);
        vfs.randomness(&mut b);
        assert_ne!(a, b);
        assert_eq!(vfs.sleep(10), 10);
    }

    #[test]
    fn journal_gets_database_permissions() {
        let d = tmpdir("perm");
        let db = d.join("p.db");
        std::fs::write(&db, b"").unwrap();
        std::fs::set_permissions(&db, Permissions::from_mode(0o640)).unwrap();
        let vfs = vfs_find(None).unwrap();
        let j = d.join("p.db-journal");
        let flags = OpenFlags::READWRITE | OpenFlags::CREATE | OpenFlags::MAIN_JOURNAL;
        let (_f, _) = vfs.open(Some(&name(&j)), flags).unwrap();
        assert_eq!(std::fs::metadata(&j).unwrap().mode() & 0o777, 0o640);
        std::fs::remove_dir_all(d).unwrap();
    }
}
