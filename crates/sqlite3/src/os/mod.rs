//! The operating-system interface: port of `os.c`, `os.h` and the VFS
//! parts of `sqlite.h`.
//!
//! SQLite never touches files directly.  Everything above this layer goes
//! through a *VFS* ([`Vfs`], C's `sqlite3_vfs`), which opens files, and the
//! files it opens ([`VfsFile`], C's `sqlite3_file` with its
//! `sqlite3_io_methods`).  VFSes are kept in a process-wide registry
//! ([`vfs_find`], [`vfs_register`], [`vfs_unregister`]); the first one is
//! the default.
//!
//! Differences from the C interface, all of them mechanical:
//!
//! * Methods return [`Result`] instead of an `int` plus out-parameters.
//! * A file is closed by dropping it.  (`sqlite3OsClose` ignores the
//!   result of `xClose`, so nothing is lost.)
//! * File names are [`FileName`] values: the path plus the URI query
//!   parameters that C appends after the name's NUL terminator.
//! * `xFileControl` takes a typed [`FileControl`] instead of an opcode and
//!   a `void*`.
//! * `xShmMap` returns a [`ShmRegion`], a handle with atomic accessors,
//!   instead of a raw pointer to shared memory.
//! * Loadable-extension hooks (`xDlOpen` and friends) and the
//!   system-call override hooks (`xSetSystemCall`) are not part of the
//!   trait.  Extension loading is decided in a later phase.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use crate::error::{ErrorCode, Result};

pub mod kv;
pub mod memdb;
pub mod memjournal;
pub(crate) mod shm_region;
pub mod simulate;
#[cfg(unix)]
pub mod unix;
pub mod win;

pub use shm_region::ShmRegion;

// ---------------------------------------------------------------------------
// Flags and small types
// ---------------------------------------------------------------------------

/// `SQLITE_OPEN_*` flags, as passed to [`Vfs::open`].
#[derive(Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct OpenFlags(pub u32);

#[allow(missing_docs)]
impl OpenFlags {
    pub const READONLY: Self = Self(0x0000_0001);
    pub const READWRITE: Self = Self(0x0000_0002);
    pub const CREATE: Self = Self(0x0000_0004);
    pub const DELETEONCLOSE: Self = Self(0x0000_0008);
    pub const EXCLUSIVE: Self = Self(0x0000_0010);
    pub const AUTOPROXY: Self = Self(0x0000_0020);
    pub const URI: Self = Self(0x0000_0040);
    pub const MEMORY: Self = Self(0x0000_0080);
    pub const MAIN_DB: Self = Self(0x0000_0100);
    pub const TEMP_DB: Self = Self(0x0000_0200);
    pub const TRANSIENT_DB: Self = Self(0x0000_0400);
    pub const MAIN_JOURNAL: Self = Self(0x0000_0800);
    pub const TEMP_JOURNAL: Self = Self(0x0000_1000);
    pub const SUBJOURNAL: Self = Self(0x0000_2000);
    pub const SUPER_JOURNAL: Self = Self(0x0000_4000);
    pub const NOMUTEX: Self = Self(0x0000_8000);
    pub const FULLMUTEX: Self = Self(0x0001_0000);
    pub const SHAREDCACHE: Self = Self(0x0002_0000);
    pub const PRIVATECACHE: Self = Self(0x0004_0000);
    pub const WAL: Self = Self(0x0008_0000);
    pub const NOFOLLOW: Self = Self(0x0100_0000);
    pub const EXRESCODE: Self = Self(0x0200_0000);

    /// The flags `sqlite3OsOpen` lets through to the VFS (`0x1087f7f`).
    pub const VFS_MASK: Self = Self(0x0108_7f7f);
    /// The bits that name the file type (`flags & 0x0FFF00` in `unixOpen`).
    pub const TYPE_MASK: Self = Self(0x000F_FF00);

    /// Are all bits of `other` set?
    pub fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }
    /// Is any bit of `other` set?
    pub fn intersects(self, other: Self) -> bool {
        self.0 & other.0 != 0
    }
    /// The file-type part of the flags.
    pub fn file_type(self) -> Self {
        self & Self::TYPE_MASK
    }
}

impl std::ops::BitOr for OpenFlags {
    type Output = Self;
    fn bitor(self, r: Self) -> Self {
        Self(self.0 | r.0)
    }
}
impl std::ops::BitOrAssign for OpenFlags {
    fn bitor_assign(&mut self, r: Self) {
        self.0 |= r.0;
    }
}
impl std::ops::BitAnd for OpenFlags {
    type Output = Self;
    fn bitand(self, r: Self) -> Self {
        Self(self.0 & r.0)
    }
}
impl std::ops::Not for OpenFlags {
    type Output = Self;
    fn not(self) -> Self {
        Self(!self.0)
    }
}
impl std::ops::BitAndAssign for OpenFlags {
    fn bitand_assign(&mut self, r: Self) {
        self.0 &= r.0;
    }
}
impl std::fmt::Debug for OpenFlags {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "OpenFlags({:#x})", self.0)
    }
}

/// File lock levels (`SQLITE_LOCK_*`).  Only increase with
/// [`VfsFile::lock`] and decrease with [`VfsFile::unlock`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[repr(u8)]
pub enum LockLevel {
    /// `SQLITE_LOCK_NONE`
    #[default]
    None = 0,
    /// `SQLITE_LOCK_SHARED`: reading.
    Shared = 1,
    /// `SQLITE_LOCK_RESERVED`: intends to write; other readers allowed.
    Reserved = 2,
    /// `SQLITE_LOCK_PENDING`: waiting for readers to finish; no new ones.
    Pending = 3,
    /// `SQLITE_LOCK_EXCLUSIVE`: writing.
    Exclusive = 4,
}

/// `xSync` flags (`SQLITE_SYNC_*`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SyncFlags(pub u32);

#[allow(missing_docs)]
impl SyncFlags {
    pub const NORMAL: Self = Self(0x02);
    pub const FULL: Self = Self(0x03);
    pub const DATAONLY: Self = Self(0x10);

    /// `(flags & 0x0F) == SQLITE_SYNC_FULL`
    pub fn is_full(self) -> bool {
        self.0 & 0x0F == Self::FULL.0
    }
    /// `flags & SQLITE_SYNC_DATAONLY`
    pub fn is_data_only(self) -> bool {
        self.0 & Self::DATAONLY.0 != 0
    }
}

/// Device characteristics (`SQLITE_IOCAP_*`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct IoCap(pub u32);

#[allow(missing_docs)]
impl IoCap {
    pub const ATOMIC: Self = Self(0x0000_0001);
    pub const ATOMIC512: Self = Self(0x0000_0002);
    pub const ATOMIC1K: Self = Self(0x0000_0004);
    pub const ATOMIC2K: Self = Self(0x0000_0008);
    pub const ATOMIC4K: Self = Self(0x0000_0010);
    pub const ATOMIC8K: Self = Self(0x0000_0020);
    pub const ATOMIC16K: Self = Self(0x0000_0040);
    pub const ATOMIC32K: Self = Self(0x0000_0080);
    pub const ATOMIC64K: Self = Self(0x0000_0100);
    pub const SAFE_APPEND: Self = Self(0x0000_0200);
    pub const SEQUENTIAL: Self = Self(0x0000_0400);
    pub const UNDELETABLE_WHEN_OPEN: Self = Self(0x0000_0800);
    pub const POWERSAFE_OVERWRITE: Self = Self(0x0000_1000);
    pub const IMMUTABLE: Self = Self(0x0000_2000);
    pub const BATCH_ATOMIC: Self = Self(0x0000_4000);
    pub const SUBPAGE_READ: Self = Self(0x0000_8000);

    /// Are all bits of `other` set?
    pub fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }
}

impl std::ops::BitOr for IoCap {
    type Output = Self;
    fn bitor(self, r: Self) -> Self {
        Self(self.0 | r.0)
    }
}

/// What [`Vfs::access`] checks (`SQLITE_ACCESS_*`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccessCheck {
    /// `SQLITE_ACCESS_EXISTS`
    Exists,
    /// `SQLITE_ACCESS_READWRITE`
    ReadWrite,
    /// `SQLITE_ACCESS_READ` (unused by SQLite itself)
    Read,
}

/// A request to [`VfsFile::shm_lock`] (`SQLITE_SHM_*` flag pairs).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShmLockOp {
    /// `SQLITE_SHM_LOCK|SQLITE_SHM_SHARED`
    LockShared,
    /// `SQLITE_SHM_LOCK|SQLITE_SHM_EXCLUSIVE`
    LockExclusive,
    /// `SQLITE_SHM_UNLOCK|SQLITE_SHM_SHARED`
    UnlockShared,
    /// `SQLITE_SHM_UNLOCK|SQLITE_SHM_EXCLUSIVE`
    UnlockExclusive,
}

impl ShmLockOp {
    /// The C flag value.
    pub fn flags(self) -> i32 {
        match self {
            ShmLockOp::LockShared => 2 | 4,
            ShmLockOp::LockExclusive => 2 | 8,
            ShmLockOp::UnlockShared => 1 | 4,
            ShmLockOp::UnlockExclusive => 1 | 8,
        }
    }
    /// Is this an unlock?
    pub fn is_unlock(self) -> bool {
        matches!(self, ShmLockOp::UnlockShared | ShmLockOp::UnlockExclusive)
    }
    /// Is this about shared (rather than exclusive) locks?
    pub fn is_shared(self) -> bool {
        matches!(self, ShmLockOp::LockShared | ShmLockOp::UnlockShared)
    }
}

/// `SQLITE_SHM_NLOCK`: number of WAL-index lock slots.
pub const SHM_NLOCK: usize = 8;

/// `SQLITE_DEFAULT_SECTOR_SIZE`
pub const DEFAULT_SECTOR_SIZE: i32 = 4096;

/// `SQLITE_MAX_PATHLEN` (`MAX_PATHNAME` in `os_unix.c`).
pub const MAX_PATHNAME: usize = 512;

/// `SQLITE_TEMP_FILE_PREFIX`
pub const TEMP_FILE_PREFIX: &str = "etilqs_";

// ---------------------------------------------------------------------------
// File names
// ---------------------------------------------------------------------------

/// A file name as the core passes it to [`Vfs::open`]: the path and, for
/// database files opened from a URI, its query parameters.
///
/// In C these are one buffer: the path, a NUL, then NUL-separated
/// key/value pairs, ending with an empty key.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FileName {
    /// The path, as bytes (Unix paths are not necessarily UTF-8).
    pub path: Vec<u8>,
    /// URI query parameters, in order.
    pub params: Vec<(Vec<u8>, Vec<u8>)>,
}

impl FileName {
    /// A plain path with no parameters.
    pub fn new(path: impl Into<Vec<u8>>) -> Self {
        FileName {
            path: path.into(),
            params: Vec::new(),
        }
    }

    /// Add a URI parameter.
    pub fn with_param(mut self, key: impl Into<Vec<u8>>, value: impl Into<Vec<u8>>) -> Self {
        self.params.push((key.into(), value.into()));
        self
    }

    /// `sqlite3_uri_parameter`: the first value for `key` (exact match).
    pub fn uri_parameter(&self, key: &[u8]) -> Option<&[u8]> {
        self.params
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_slice())
    }

    /// `sqlite3_uri_boolean`
    pub fn uri_boolean(&self, key: &[u8], default: bool) -> bool {
        match self.uri_parameter(key) {
            Some(v) => get_boolean(v, default),
            None => default,
        }
    }

    /// `sqlite3_uri_int64`
    pub fn uri_int64(&self, key: &[u8], default: i64) -> i64 {
        use crate::util::num::{AtoiStatus, dec_or_hex_to_i64};
        match self.uri_parameter(key) {
            Some(v) => match dec_or_hex_to_i64(v) {
                (n, AtoiStatus::Ok) => n,
                _ => default,
            },
            None => default,
        }
    }

    /// The path as an OS path.
    #[cfg(unix)]
    pub fn as_path(&self) -> &std::path::Path {
        bytes_to_path(&self.path)
    }
}

/// View path bytes as a [`std::path::Path`].
#[cfg(unix)]
pub fn bytes_to_path(b: &[u8]) -> &std::path::Path {
    use std::os::unix::ffi::OsStrExt;
    std::path::Path::new(std::ffi::OsStr::from_bytes(b))
}

static TEMP_DIRECTORY: Mutex<Option<Vec<u8>>> = Mutex::new(None);
static DATA_DIRECTORY: Mutex<Option<Vec<u8>>> = Mutex::new(None);

/// `sqlite3_temp_directory`: the directory for temporary files, tried
/// first by the VFSes (on Unix before `$SQLITE_TMPDIR`, `$TMPDIR`,
/// `/var/tmp`, `/usr/tmp`, `/tmp`, `.`; on Windows before `GetTempPathW`).
pub fn set_temp_directory(dir: Option<Vec<u8>>) {
    *TEMP_DIRECTORY
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = dir;
}

/// `sqlite3_temp_directory` as set (`None`: not set).
pub fn temp_directory() -> Option<Vec<u8>> {
    TEMP_DIRECTORY
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

/// `sqlite3_data_directory`: on Windows, relative database names are
/// taken relative to this directory instead of the current one
/// (`sqlite3_win32_set_directory(SQLITE_WIN32_DATA_DIRECTORY_TYPE, ..)`).
pub fn set_data_directory(dir: Option<Vec<u8>>) {
    *DATA_DIRECTORY
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = dir;
}

/// `sqlite3_data_directory` as set.
pub fn data_directory() -> Option<Vec<u8>> {
    DATA_DIRECTORY
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

/// `getSafetyLevel(z, omitFull, dflt)` from `pragma.c`.
pub fn get_safety_level(z: &[u8], omit_full: bool, dflt: u8) -> u8 {
    use crate::util::ctype::is_digit;
    use crate::util::strings::eq_ignore_case;
    // Matches C: the text ends at the first NUL.
    let z = z.split(|&c| c == 0).next().unwrap_or(&[]);
    if z.first().copied().is_some_and(is_digit) {
        return u8::from(crate::util::num::atoi(z) != 0);
    }
    const WORDS: [(&[u8], u8); 8] = [
        (b"on", 1),
        (b"no", 0),
        (b"off", 0),
        (b"false", 0),
        (b"yes", 1),
        (b"true", 1),
        (b"extra", 3),
        (b"full", 2),
    ];
    for (w, v) in WORDS {
        if w.len() == z.len() && eq_ignore_case(w, z) && (!omit_full || v <= 1) {
            return v;
        }
    }
    dflt
}

/// `sqlite3GetBoolean`
pub fn get_boolean(z: &[u8], default: bool) -> bool {
    get_safety_level(z, true, u8::from(default)) != 0
}

// ---------------------------------------------------------------------------
// File controls
// ---------------------------------------------------------------------------

/// A file-control request (`xFileControl` opcode plus its argument).
/// Variants carrying a value are in/out parameters exactly as in C.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileControl {
    /// `SQLITE_FCNTL_LOCKSTATE`: out: the file's lock level.
    LockState(LockLevel),
    /// `SQLITE_FCNTL_LAST_ERRNO`: out: the last OS error number.
    LastErrno(i32),
    /// `SQLITE_FCNTL_SIZE_HINT`: in: the size the file is expected to grow to.
    SizeHint(i64),
    /// `SQLITE_FCNTL_CHUNK_SIZE`: in: grow and shrink in multiples of this.
    ChunkSize(i32),
    /// `SQLITE_FCNTL_PERSIST_WAL`: in: -1 to query, 0/1 to set; out: setting.
    PersistWal(i32),
    /// `SQLITE_FCNTL_POWERSAFE_OVERWRITE`: like `PersistWal`.
    PowersafeOverwrite(i32),
    /// `SQLITE_FCNTL_VFSNAME`: out: the VFS name.
    VfsName(Option<String>),
    /// `SQLITE_FCNTL_TEMPFILENAME`: out: a fresh temporary file name.
    TempFilename(Option<Vec<u8>>),
    /// `SQLITE_FCNTL_HAS_MOVED`: out: renamed or unlinked since opened?
    HasMoved(bool),
    /// `SQLITE_FCNTL_MMAP_SIZE`: in: new limit (negative to query); out: old.
    MmapSize(i64),
    /// `SQLITE_FCNTL_EXTERNAL_READER`: out: does another process hold a
    /// WAL read lock?
    ExternalReader(bool),
    /// `SQLITE_FCNTL_NULL_IO`: close the descriptor; further I/O fails.
    NullIo,
    /// `SQLITE_FCNTL_SYNC_OMITTED`: the pager skipped an `xSync`.
    SyncOmitted,
    /// `SQLITE_FCNTL_COMMIT_PHASETWO`
    CommitPhaseTwo,
    /// `SQLITE_FCNTL_LOCK_TIMEOUT`: in: new timeout (ms); out: old.
    LockTimeout(i32),
    /// `SQLITE_FCNTL_PRAGMA`: a PRAGMA the VFS may handle.  In: the name and
    /// the value (if any); out: a result to return (or, with an error, its
    /// message).  `SQLITE_NOTFOUND` lets SQLite handle the pragma.
    Pragma {
        /// The pragma's name.
        name: Vec<u8>,
        /// Its argument, if any.
        value: Option<Vec<u8>>,
        /// The result (or error message).
        result: Option<Vec<u8>>,
    },
    /// Any other opcode, with an integer argument (in/out).
    Other {
        /// The `SQLITE_FCNTL_*` opcode.
        op: i32,
        /// The argument.
        arg: i64,
    },
}

impl FileControl {
    /// The C opcode (`SQLITE_FCNTL_*`).
    pub fn opcode(&self) -> i32 {
        match self {
            FileControl::LockState(_) => 1,
            FileControl::LastErrno(_) => 4,
            FileControl::SizeHint(_) => 5,
            FileControl::ChunkSize(_) => 6,
            FileControl::SyncOmitted => 8,
            FileControl::PersistWal(_) => 10,
            FileControl::VfsName(_) => 12,
            FileControl::PowersafeOverwrite(_) => 13,
            FileControl::TempFilename(_) => 16,
            FileControl::MmapSize(_) => 18,
            FileControl::HasMoved(_) => 20,
            FileControl::CommitPhaseTwo => 22,
            FileControl::LockTimeout(_) => 34,
            FileControl::ExternalReader(_) => 40,
            FileControl::NullIo => 43,
            FileControl::Pragma { .. } => 14,
            FileControl::Other { op, .. } => *op,
        }
    }
}

// ---------------------------------------------------------------------------
// The traits
// ---------------------------------------------------------------------------

/// An open file (`sqlite3_file` plus `sqlite3_io_methods`).  Dropping it
/// closes it (`xClose`).
///
/// The default methods are what `os.c` does when an `sqlite3_io_methods`
/// entry is missing: no locking, the default sector size, no shared
/// memory.
pub trait VfsFile: Send {
    /// `xRead`: fill `buf` from `offset`.  A read past the end of the file
    /// fills the missing part with zeros and returns
    /// [`ErrorCode::IOERR_SHORT_READ`].
    fn read(&mut self, buf: &mut [u8], offset: i64) -> Result<()>;
    /// `xWrite`
    fn write(&mut self, buf: &[u8], offset: i64) -> Result<()>;
    /// `xTruncate`
    fn truncate(&mut self, size: i64) -> Result<()>;
    /// `xSync`
    fn sync(&mut self, flags: SyncFlags) -> Result<()>;
    /// `xFileSize`
    fn file_size(&mut self) -> Result<i64>;

    /// `xLock`: raise the lock to `level`.
    fn lock(&mut self, _level: LockLevel) -> Result<()> {
        Ok(())
    }
    /// `xUnlock`: lower the lock to `level` ([`LockLevel::None`] or
    /// [`LockLevel::Shared`]).
    fn unlock(&mut self, _level: LockLevel) -> Result<()> {
        Ok(())
    }
    /// `xCheckReservedLock`: does any connection hold a RESERVED or higher
    /// lock?
    fn check_reserved_lock(&mut self) -> Result<bool> {
        Ok(false)
    }
    /// `xFileControl`.  Unknown requests return
    /// [`ErrorCode::NOTFOUND`].
    fn file_control(&mut self, _op: &mut FileControl) -> Result<()> {
        Err(ErrorCode::NOTFOUND)
    }
    /// `xSectorSize`
    fn sector_size(&mut self) -> i32 {
        DEFAULT_SECTOR_SIZE
    }
    /// `xDeviceCharacteristics`
    fn device_characteristics(&mut self) -> IoCap {
        IoCap(0)
    }

    /// `pMethods->iVersion`: 1 has no shared memory, 2 no memory mapping,
    /// 3 (the default) everything.  The pager sets the mmap limit only on
    /// a file of version 3.
    fn io_version(&self) -> i32 {
        3
    }

    /// Does this file support shared memory (has `xShmMap`)?
    fn has_shm(&self) -> bool {
        false
    }
    /// `xShmMap`: region `region` of `region_size` bytes of the WAL index.
    /// The region is `None` if it does not exist and `extend` is 0
    /// (nonzero creates it; the WAL passes its write-lock state, 1 or 2,
    /// as C passes `pWal->writeLock`, which a test VFS may see).  C
    /// signals a read-only mapping by returning `SQLITE_READONLY` together
    /// with the pointer; here that is [`ShmMapped::readonly`].
    fn shm_map(&mut self, _region: usize, _region_size: usize, _extend: u8) -> Result<ShmMapped> {
        Err(ErrorCode::IOERR_SHMMAP)
    }
    /// `xShmLock`: take or release WAL-index locks `offset..offset+n`.
    fn shm_lock(&mut self, _offset: usize, _n: usize, _op: ShmLockOp) -> Result<()> {
        Err(ErrorCode::IOERR_SHMLOCK)
    }
    /// `xShmBarrier`
    fn shm_barrier(&mut self) {
        std::sync::atomic::fence(Ordering::SeqCst);
    }
    /// `xShmUnmap`: disconnect from the WAL index, deleting it if `delete`
    /// and this was the last connection.
    fn shm_unmap(&mut self, _delete: bool) -> Result<()> {
        Ok(())
    }

    /// `xFetch`: the `amt` bytes at `offset` from a memory mapping of the
    /// file, or `None` if there is no mapping covering them (the caller
    /// then reads the page).  A `Some` is a reference on the mapping, to be
    /// given back with [`unfetch`](Self::unfetch); while any is out the
    /// mapping is not changed.  (C returns a pointer into the mapping; the
    /// page is read-only and no one writes it while it is referenced, so a
    /// copy is the same.)
    fn fetch(&mut self, _offset: i64, _amt: usize) -> Result<Option<Vec<u8>>> {
        Ok(None)
    }
    /// `xUnfetch`: give back a reference from [`fetch`](Self::fetch) (`page`
    /// true), or (`page` false, with none out) drop the mapping, which may
    /// no longer match the file.
    fn unfetch(&mut self, _offset: i64, _page: bool) -> Result<()> {
        Ok(())
    }

    /// Is this an in-memory journal ([`memjournal::MemJournal`] that has
    /// not spilled to disk)?  (`sqlite3JournalIsInMemory`.)
    fn is_in_memory_journal(&self) -> bool {
        false
    }

    /// The store of a file of the memdb VFS (C's test that a file's
    /// `pMethods` is `memdb_io_methods`).
    fn memdb_store(&self) -> Option<memdb::StoreRef> {
        None
    }
}

/// The result of [`VfsFile::shm_map`].
#[derive(Debug, Clone)]
pub struct ShmMapped {
    /// The region, or `None` if it does not exist yet.
    pub region: Option<ShmRegion>,
    /// The mapping is read-only (C returns `SQLITE_READONLY` alongside the
    /// pointer).
    pub readonly: bool,
}

/// A virtual file system (`sqlite3_vfs`).
pub trait Vfs: Send + Sync {
    /// `zName`: the name the VFS is registered and found under.
    fn name(&self) -> &str;
    /// `mxPathname`: the longest path this VFS handles.
    fn max_pathname(&self) -> usize {
        MAX_PATHNAME
    }
    /// `xOpen`.  `name` is `None` for a temporary file, which the VFS names
    /// itself.  Returns the file and the flags actually used (a read/write
    /// open may fall back to read-only).
    fn open(
        &self,
        name: Option<&FileName>,
        flags: OpenFlags,
    ) -> Result<(Box<dyn VfsFile>, OpenFlags)>;
    /// `xDelete`.  `dir_sync`: also sync the directory.
    fn delete(&self, path: &[u8], dir_sync: bool) -> Result<()>;
    /// `xAccess`
    fn access(&self, path: &[u8], check: AccessCheck) -> Result<bool>;
    /// `xFullPathname`: the absolute, canonical path.  The flag is true if
    /// a symbolic link was followed (`SQLITE_OK_SYMLINK`).
    fn full_pathname(&self, path: &[u8]) -> Result<(Vec<u8>, bool)>;
    /// `xRandomness`: fill `buf` with random bytes; returns how many bytes
    /// are actually random.
    fn randomness(&self, buf: &mut [u8]) -> usize;
    /// `xSleep`: sleep at least `micros` microseconds; returns the time
    /// actually requested.
    fn sleep(&self, micros: i32) -> i32;
    /// `xCurrentTimeInt64`: milliseconds since the Julian epoch.
    fn current_time_i64(&self) -> Result<i64>;
    /// `xGetLastError`
    fn get_last_error(&self) -> i32 {
        0
    }
}

// ---------------------------------------------------------------------------
// Registry (os.c: vfsList, sqlite3_vfs_find/register/unregister)
// ---------------------------------------------------------------------------

static VFS_LIST: Mutex<Vec<Arc<dyn Vfs>>> = Mutex::new(Vec::new());
static OS_INIT: std::sync::Once = std::sync::Once::new();

fn vfs_list() -> std::sync::MutexGuard<'static, Vec<Arc<dyn Vfs>>> {
    VFS_LIST
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The platform's VFSes, default first.
fn builtin_vfses() -> Vec<Arc<dyn Vfs>> {
    #[cfg(unix)]
    return unix::builtin_vfses().into();
    #[cfg(all(windows, not(unix)))]
    return win::builtin_vfses().into();
    #[cfg(not(any(unix, windows)))]
    return Vec::new();
}

/// `sqlite3_os_init`: register the built-in VFSes.  Runs once; called
/// automatically by the registry functions.
pub fn os_init() {
    OS_INIT.call_once(|| {
        let mut list = vfs_list();
        for (i, v) in builtin_vfses().into_iter().enumerate() {
            register_locked(&mut list, v, i == 0);
        }
        // sqlite3KvvfsInit (SQLITE_OS_KV_OPTIONAL)
        #[cfg(all(unix, feature = "kvvfs"))]
        register_locked(
            &mut list,
            Arc::new(kv::KvVfs::new(Arc::new(kv::FileStore))),
            false,
        );
        // sqlite3MemdbInit: the memdb VFS, over the default one.
        if let Some(orig) = list.first().cloned() {
            let m: Arc<dyn Vfs> = Arc::new(memdb::MemdbVfs::new(orig));
            register_locked(&mut list, m, false);
        }
        let _ = &mut list;
    });
}

/// `sqlite3_os_init` and `sqlite3MemdbInit` again, as `sqlite3_initialize`
/// runs them after `sqlite3_shutdown`: register the built-in VFSes once
/// more (the same objects), so the first is the default again.
pub fn os_reinit() {
    os_init();
    let mut list = vfs_list();
    for (i, v) in builtin_vfses().into_iter().enumerate() {
        let v = list
            .iter()
            .find(|x| x.name() == v.name())
            .cloned()
            .unwrap_or(v);
        register_locked(&mut list, v, i == 0);
    }
    if let Some(m) = list.iter().find(|x| x.name() == "memdb").cloned() {
        register_locked(&mut list, m, false);
    }
}

/// `sqlite3_vfs_find`: the VFS called `name`, or the default if `name` is
/// `None`.
pub fn vfs_find(name: Option<&str>) -> Option<Arc<dyn Vfs>> {
    os_init();
    let list = vfs_list();
    match name {
        None => list.first().cloned(),
        Some(n) => list.iter().find(|v| v.name() == n).cloned(),
    }
}

/// `sqlite3_vfs_register`: add `vfs` (replacing an earlier registration of
/// the same object).  It becomes the default if `make_default` or if it is
/// the only one; otherwise it goes second.
pub fn vfs_register(vfs: Arc<dyn Vfs>, make_default: bool) {
    os_init();
    register_locked(&mut vfs_list(), vfs, make_default);
}

fn register_locked(list: &mut Vec<Arc<dyn Vfs>>, vfs: Arc<dyn Vfs>, make_default: bool) {
    list.retain(|v| !Arc::ptr_eq(v, &vfs));
    if make_default || list.is_empty() {
        list.insert(0, vfs);
    } else {
        list.insert(1, vfs);
    }
}

/// `sqlite3_vfs_unregister`
pub fn vfs_unregister(vfs: &Arc<dyn Vfs>) {
    os_init();
    vfs_list().retain(|v| !Arc::ptr_eq(v, vfs));
}

/// The names of all registered VFSes, default first.
pub fn vfs_names() -> Vec<String> {
    os_init();
    vfs_list().iter().map(|v| v.name().to_owned()).collect()
}

// ---------------------------------------------------------------------------
// The sqlite3Os* wrappers that do more than forward
// ---------------------------------------------------------------------------

static PRNG_SEED: AtomicU32 = AtomicU32::new(0);

/// `sqlite3_test_control(SQLITE_TESTCTRL_PRNG_SEED)` / `iPrngSeed`: when
/// non-zero, [`os_randomness`] returns this value instead of OS randomness.
pub fn set_prng_seed(seed: u32) {
    PRNG_SEED.store(seed, Ordering::Relaxed);
}

/// `sqlite3OsOpen`: mask the flags to those a VFS may see, then open.
pub fn os_open(
    vfs: &dyn Vfs,
    name: Option<&FileName>,
    flags: OpenFlags,
) -> Result<(Box<dyn VfsFile>, OpenFlags)> {
    debug_assert!(name.is_some() || flags.contains(OpenFlags::EXCLUSIVE));
    vfs.open(name, flags & OpenFlags::VFS_MASK)
}

/// `sqlite3OsRandomness`
pub fn os_randomness(vfs: &dyn Vfs, buf: &mut [u8]) {
    let seed = PRNG_SEED.load(Ordering::Relaxed);
    if seed != 0 {
        buf.fill(0);
        let b = seed.to_ne_bytes();
        let n = buf.len().min(b.len());
        buf[..n].copy_from_slice(&b[..n]);
    } else {
        vfs.randomness(buf);
    }
}

/// `sqlite3OsSync`: no call at all when `flags` is 0 (`synchronous=OFF`).
pub fn os_sync(file: &mut dyn VfsFile, flags: SyncFlags) -> Result<()> {
    if flags.0 == 0 {
        return Ok(());
    }
    file.sync(flags)
}

/// `sqlite3OsFileControlHint`: a file control whose failure is ignored.
pub fn os_file_control_hint(file: &mut dyn VfsFile, op: &mut FileControl) {
    let _ = file.file_control(op);
}

/// `sqlite3OsOpenMalloc` and `sqlite3OsCloseFree` need no equivalent:
/// [`os_open`] already returns an owned box.
///
/// Julian day number of the Unix epoch, times 86 400 000 (`unixEpoch`).
pub const UNIX_EPOCH_JD_MS: i64 = 24_405_875 * 8_640_000;

/// A replacement for the local time zone (C's `xAltLocaltime`, set with
/// `SQLITE_TESTCTRL_LOCALTIME_FAULT`), for tests that must not depend on
/// where they run.
pub type AltLocaltime = fn(i64) -> Option<sqlite3_os_sys::time::LocalTime>;

static ALT_LOCALTIME: std::sync::Mutex<Option<AltLocaltime>> = std::sync::Mutex::new(None);

/// Set or clear the local-time replacement (see [`AltLocaltime`]).
pub fn set_alt_localtime(f: Option<AltLocaltime>) {
    *ALT_LOCALTIME
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = f;
}

/// `osLocaltime`: the local time of `t` seconds since 1970, or `None` when
/// the system cannot say.
pub fn localtime(t: i64) -> Option<sqlite3_os_sys::time::LocalTime> {
    let alt = *ALT_LOCALTIME
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    match alt {
        Some(f) => f(t),
        #[cfg(unix)]
        None => sqlite3_os_sys::time::localtime(t),
        #[cfg(all(windows, not(unix)))]
        None => sqlite3_os_sys::win::localtime(t),
        #[cfg(not(any(unix, windows)))]
        None => gmtime(t),
    }
}

/// `gmtime`: the UTC broken-down time of `t` seconds since 1970 (a
/// replacement for [`localtime`] in tests).
pub fn gmtime(t: i64) -> Option<sqlite3_os_sys::time::LocalTime> {
    let days = t.div_euclid(86400);
    let secs = t.rem_euclid(86400);
    // Howard Hinnant's civil_from_days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    Some(sqlite3_os_sys::time::LocalTime {
        year: i32::try_from(y - 1900).ok()?,
        mon: (m - 1) as i32,
        mday: d as i32,
        hour: (secs / 3600) as i32,
        min: ((secs / 60) % 60) as i32,
        sec: (secs % 60) as i32,
    })
}

static TEST_CURRENT_TIME: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);

/// Make "now" a fixed time (milliseconds since the Julian epoch; 0 for the
/// real time), as a test VFS's `xCurrentTimeInt64` would.
pub fn set_test_current_time(ms: i64) {
    TEST_CURRENT_TIME.store(ms, std::sync::atomic::Ordering::Relaxed);
}

/// The fixed "now" of [`set_test_current_time`], if one is set.
pub fn test_current_time() -> Option<i64> {
    let t = TEST_CURRENT_TIME.load(std::sync::atomic::Ordering::Relaxed);
    (t != 0).then_some(t)
}

/// The names in a directory in `readdir(3)` order, `.` and `..` included
/// (for the test harness's `fsdir` table).
#[cfg(unix)]
pub fn read_dir_raw(path: &std::path::Path) -> std::io::Result<Vec<Vec<u8>>> {
    sqlite3_os_sys::fs::read_dir_raw(path)
}

/// The names in directory `path`, as UTF-8 (with `.` and `..`, as
/// `readdir` lists them on Unix).
#[cfg(not(unix))]
pub fn read_dir_raw(path: &std::path::Path) -> std::io::Result<Vec<Vec<u8>>> {
    let mut v = vec![b".".to_vec(), b"..".to_vec()];
    for e in std::fs::read_dir(path)? {
        v.push(e?.file_name().to_string_lossy().into_owned().into_bytes());
    }
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safety_levels() {
        assert_eq!(get_safety_level(b"on", true, 9), 1);
        assert_eq!(get_safety_level(b"OFF", true, 9), 0);
        assert_eq!(get_safety_level(b"full", true, 9), 9);
        assert_eq!(get_safety_level(b"full", false, 9), 2);
        assert_eq!(get_safety_level(b"Extra", false, 9), 3);
        assert_eq!(get_safety_level(b"7", false, 9), 1);
        assert_eq!(get_safety_level(b"0", false, 9), 0);
        assert_eq!(get_safety_level(b"maybe", false, 9), 9);
        assert!(get_boolean(b"yes", false));
        assert!(!get_boolean(b"no", true));
        assert!(get_boolean(b"junk", true));
    }

    #[test]
    fn uri_params() {
        let f = FileName::new(*b"/x.db")
            .with_param(*b"psow", *b"0")
            .with_param(*b"n", *b"0x10");
        assert!(!f.uri_boolean(b"psow", true));
        assert!(f.uri_boolean(b"absent", true));
        assert_eq!(f.uri_int64(b"n", 5), 16);
        assert_eq!(f.uri_int64(b"psow", 5), 0);
        assert_eq!(f.uri_parameter(b"PSOW"), None);
    }

    struct Dummy(&'static str);
    impl Vfs for Dummy {
        fn name(&self) -> &str {
            self.0
        }
        fn open(
            &self,
            _: Option<&FileName>,
            _: OpenFlags,
        ) -> Result<(Box<dyn VfsFile>, OpenFlags)> {
            Err(ErrorCode::CANTOPEN)
        }
        fn delete(&self, _: &[u8], _: bool) -> Result<()> {
            Ok(())
        }
        fn access(&self, _: &[u8], _: AccessCheck) -> Result<bool> {
            Ok(false)
        }
        fn full_pathname(&self, p: &[u8]) -> Result<(Vec<u8>, bool)> {
            Ok((p.to_vec(), false))
        }
        fn randomness(&self, b: &mut [u8]) -> usize {
            b.fill(7);
            b.len()
        }
        fn sleep(&self, m: i32) -> i32 {
            m
        }
        fn current_time_i64(&self) -> Result<i64> {
            Ok(0)
        }
    }

    #[test]
    fn registry_order() {
        // Work on a private list: the global one is shared with other tests.
        let mut list: Vec<Arc<dyn Vfs>> = Vec::new();
        let a: Arc<dyn Vfs> = Arc::new(Dummy("a"));
        let b: Arc<dyn Vfs> = Arc::new(Dummy("b"));
        let c: Arc<dyn Vfs> = Arc::new(Dummy("c"));
        register_locked(&mut list, Arc::clone(&a), false);
        register_locked(&mut list, Arc::clone(&b), false);
        register_locked(&mut list, Arc::clone(&c), false);
        let names =
            |l: &Vec<Arc<dyn Vfs>>| l.iter().map(|v| v.name().to_owned()).collect::<Vec<_>>();
        assert_eq!(names(&list), ["a", "c", "b"]);
        register_locked(&mut list, Arc::clone(&b), true);
        assert_eq!(names(&list), ["b", "a", "c"]);
        register_locked(&mut list, Arc::clone(&b), false);
        assert_eq!(names(&list), ["a", "b", "c"]);
    }

    #[test]
    fn default_vfs_is_unix() {
        #[cfg(unix)]
        {
            assert_eq!(vfs_find(None).unwrap().name(), "unix");
            for n in ["unix", "unix-none", "unix-excl"] {
                assert!(vfs_find(Some(n)).is_some(), "{n}");
            }
        }
        #[cfg(windows)]
        assert_eq!(vfs_find(None).unwrap().name(), "win32");
    }

    #[test]
    fn prng_seed_override() {
        let d = Dummy("d");
        let mut buf = [1u8; 8];
        os_randomness(&d, &mut buf);
        assert_eq!(buf, [7; 8]);
    }
}
