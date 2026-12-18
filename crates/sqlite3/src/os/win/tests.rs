//! Tests of the Windows VFS logic against a simulated Win32 file system.
//!
//! [`SimFs`] follows the Win32 rules `os_win.c` relies on:
//!
//! * byte-range locks belong to a handle, are mandatory (a read of bytes
//!   another handle holds exclusively, or a write of bytes another handle
//!   holds at all, fails with `ERROR_LOCK_VIOLATION`), an exclusive lock
//!   conflicts with any overlapping lock and a shared one with any
//!   overlapping exclusive lock, even of the same handle, and an unlock
//!   must name exactly a range that is locked;
//! * share modes are checked both ways when a file is opened, and a file
//!   cannot be deleted while a handle without `FILE_SHARE_DELETE` is open;
//! * `FILE_FLAG_DELETE_ON_CLOSE` deletes the file when its last handle
//!   closes, and closing a handle drops its locks;
//! * a file with mapped views cannot be truncated below them
//!   (`ERROR_USER_MAPPED_FILE`), and views of the same bytes, in any
//!   process, share memory that file reads and writes see;
//! * names are case-insensitive, and `/` and `\` are both separators.
//!
//! Errors can be injected per call to test the anti-virus retry loop.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use super::*;
use crate::connection::Connection;

thread_local! {
    static LAST_ERROR: Cell<u32> = const { Cell::new(0) };
}

#[derive(Debug, Default)]
struct SimFile {
    data: Vec<u8>,
    readonly: bool,
    /// Delete when the last handle closes.
    delete_pending: bool,
}

#[derive(Debug, Clone)]
struct SimHandle {
    key: String,
    read: bool,
    write: bool,
    share: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SimLock {
    h: u64,
    offset: u64,
    len: u64,
    exclusive: bool,
}

#[derive(Default)]
struct Inner {
    files: BTreeMap<String, SimFile>,
    dirs: Vec<String>,
    handles: BTreeMap<u64, SimHandle>,
    locks: Vec<SimLock>,
    /// Views: (file key, offset, region).
    views: Vec<(String, u64, ShmRegion)>,
    next: u64,
    /// Injected failures: (call name, error, remaining count).
    fail: Vec<(&'static str, u32, usize)>,
}

/// The simulated file system, shared by the [`WinOs`] "processes" of a
/// test.
#[derive(Default)]
pub(super) struct SimFs {
    inner: Mutex<Inner>,
    slept_ms: AtomicU64,
    calls: AtomicU64,
}

/// One process's API: the file system plus a process id.
#[derive(Clone)]
pub(super) struct SimApi {
    fs: Arc<SimFs>,
    pid: u32,
}

fn key(path: &[u16]) -> String {
    let s = String::from_utf16_lossy(path).replace('/', "\\");
    let s = s.strip_prefix("\\\\?\\").unwrap_or(&s).to_string();
    s.to_ascii_lowercase()
}

fn parent(k: &str) -> &str {
    match k.rfind('\\') {
        Some(i) => &k[..i],
        None => "",
    }
}

fn overlaps(a_off: u64, a_len: u64, b_off: u64, b_len: u64) -> bool {
    a_off < b_off + b_len && b_off < a_off + a_len
}

fn err<T>(e: u32) -> WinResult<T> {
    LAST_ERROR.with(|c| c.set(e));
    Err(e)
}

impl SimFs {
    fn new() -> Arc<Self> {
        let fs = SimFs::default();
        fs.inner.lock().unwrap().dirs = vec!["c:".into(), "c:\\work".into(), "c:\\temp".into()];
        Arc::new(fs)
    }

    fn api(self: &Arc<Self>, pid: u32) -> SimApi {
        SimApi {
            fs: Arc::clone(self),
            pid,
        }
    }

    fn inject(&self, call: &'static str, e: u32, n: usize) {
        self.inner.lock().unwrap().fail.push((call, e, n));
    }

    fn exists(&self, path: &str) -> bool {
        let k = key(&path.encode_utf16().collect::<Vec<_>>());
        self.inner.lock().unwrap().files.contains_key(&k)
    }

    fn open_handles(&self) -> usize {
        self.inner.lock().unwrap().handles.len()
    }

    fn file_len(&self, path: &str) -> Option<usize> {
        let k = key(&path.encode_utf16().collect::<Vec<_>>());
        self.inner
            .lock()
            .unwrap()
            .files
            .get(&k)
            .map(|f| f.data.len())
    }
}

impl Inner {
    fn injected(&mut self, call: &str) -> Option<u32> {
        let i = self.fail.iter().position(|f| f.0 == call && f.2 > 0)?;
        self.fail[i].2 -= 1;
        Some(self.fail[i].1)
    }

    fn live_views(&mut self, k: &str) -> Vec<(u64, ShmRegion)> {
        // A view whose only holder is this table is unmapped.
        self.views.retain(|(_, _, r)| r.handle_count() > 1);
        self.views
            .iter()
            .filter(|(f, _, _)| f == k)
            .map(|(_, o, r)| (*o, r.clone()))
            .collect()
    }
}

impl WinApi for SimApi {
    type Handle = u64;

    fn create_file(&self, path: &[u16], a: CreateFile) -> WinResult<u64> {
        self.fs.calls.fetch_add(1, Ordering::Relaxed);
        let mut g = self.fs.inner.lock().unwrap();
        if let Some(e) = g.injected("create_file") {
            return err(e);
        }
        let k = key(path);
        if g.dirs.contains(&k) {
            return err(ERROR_ACCESS_DENIED);
        }
        if !g.dirs.iter().any(|d| d == parent(&k)) {
            return err(ERROR_PATH_NOT_FOUND);
        }
        let read = a.desired_access & GENERIC_READ != 0;
        let write = a.desired_access & GENERIC_WRITE != 0;
        let exists = g.files.contains_key(&k);
        match a.disposition {
            CREATE_NEW if exists => return err(ERROR_FILE_EXISTS),
            OPEN_EXISTING if !exists => return err(ERROR_FILE_NOT_FOUND),
            _ => {}
        }
        if exists {
            let f = &g.files[&k];
            if f.delete_pending {
                return err(ERROR_ACCESS_DENIED);
            }
            if write && f.readonly {
                return err(ERROR_ACCESS_DENIED);
            }
            for h in g.handles.values().filter(|h| h.key == k) {
                let denied = (read && h.share & FILE_SHARE_READ == 0)
                    || (write && h.share & FILE_SHARE_WRITE == 0)
                    || (h.read && a.share_mode & FILE_SHARE_READ == 0)
                    || (h.write && a.share_mode & FILE_SHARE_WRITE == 0);
                if denied {
                    return err(ERROR_SHARING_VIOLATION);
                }
            }
        } else {
            g.files.insert(k.clone(), SimFile::default());
        }
        if a.flags_and_attributes & FILE_FLAG_DELETE_ON_CLOSE != 0 {
            g.files.get_mut(&k).expect("exists").delete_pending = true;
        }
        g.next += 1;
        let id = g.next;
        g.handles.insert(
            id,
            SimHandle {
                key: k,
                read,
                write,
                share: a.share_mode,
            },
        );
        Ok(id)
    }

    fn close_handle(&self, h: u64) -> WinResult<()> {
        let mut g = self.fs.inner.lock().unwrap();
        let Some(sh) = g.handles.remove(&h) else {
            return err(ERROR_INVALID_HANDLE);
        };
        g.locks.retain(|l| l.h != h);
        let last = !g.handles.values().any(|x| x.key == sh.key);
        if last && g.files.get(&sh.key).is_some_and(|f| f.delete_pending) {
            g.files.remove(&sh.key);
        }
        Ok(())
    }

    fn read_at(&self, h: u64, buf: &mut [u8], offset: u64) -> WinResult<usize> {
        let mut g = self.fs.inner.lock().unwrap();
        if let Some(e) = g.injected("read_at") {
            return err(e);
        }
        let Some(sh) = g.handles.get(&h).cloned() else {
            return err(ERROR_INVALID_HANDLE);
        };
        if !sh.read {
            return err(ERROR_ACCESS_DENIED);
        }
        let len = buf.len() as u64;
        if g.locks.iter().any(|l| {
            l.h != h
                && l.exclusive
                && overlaps(l.offset, l.len, offset, len)
                && g.handles.get(&l.h).is_some_and(|o| o.key == sh.key)
        }) {
            return err(ERROR_LOCK_VIOLATION);
        }
        let views = g.live_views(&sh.key);
        let f = &g.files[&sh.key];
        if offset >= f.data.len() as u64 {
            return err(ERROR_HANDLE_EOF);
        }
        let n = (f.data.len() as u64 - offset).min(len) as usize;
        buf[..n].copy_from_slice(&f.data[offset as usize..offset as usize + n]);
        for (vo, r) in views {
            for (i, out) in buf[..n].iter_mut().enumerate() {
                let abs = offset + i as u64;
                if abs >= vo && abs < vo + r.len() as u64 {
                    let mut b = [0u8];
                    r.read_bytes((abs - vo) as usize, &mut b);
                    *out = b[0];
                }
            }
        }
        Ok(n)
    }

    fn write_at(&self, h: u64, buf: &[u8], offset: u64) -> WinResult<usize> {
        let mut g = self.fs.inner.lock().unwrap();
        if let Some(e) = g.injected("write_at") {
            return err(e);
        }
        let Some(sh) = g.handles.get(&h).cloned() else {
            return err(ERROR_INVALID_HANDLE);
        };
        if !sh.write {
            return err(ERROR_ACCESS_DENIED);
        }
        let len = buf.len() as u64;
        if g.locks.iter().any(|l| {
            (l.h != h || !l.exclusive)
                && overlaps(l.offset, l.len, offset, len)
                && g.handles.get(&l.h).is_some_and(|o| o.key == sh.key)
        }) {
            return err(ERROR_LOCK_VIOLATION);
        }
        let views = g.live_views(&sh.key);
        let f = g.files.get_mut(&sh.key).expect("open file exists");
        let end = offset as usize + buf.len();
        if f.data.len() < end {
            f.data.resize(end, 0);
        }
        f.data[offset as usize..end].copy_from_slice(buf);
        for (vo, r) in views {
            for (i, &b) in buf.iter().enumerate() {
                let abs = offset + i as u64;
                if abs >= vo && abs < vo + r.len() as u64 {
                    r.write_bytes((abs - vo) as usize, &[b]);
                }
            }
        }
        Ok(buf.len())
    }

    fn set_end_of_file(&self, h: u64, size: u64) -> WinResult<()> {
        let mut g = self.fs.inner.lock().unwrap();
        if let Some(e) = g.injected("set_end_of_file") {
            return err(e);
        }
        let Some(sh) = g.handles.get(&h).cloned() else {
            return err(ERROR_INVALID_HANDLE);
        };
        if !sh.write {
            return err(ERROR_ACCESS_DENIED);
        }
        let views = g.live_views(&sh.key);
        if views.iter().any(|(o, r)| size < o + r.len() as u64) {
            return err(ERROR_USER_MAPPED_FILE);
        }
        g.files
            .get_mut(&sh.key)
            .expect("open file exists")
            .data
            .resize(size as usize, 0);
        Ok(())
    }

    fn flush_file_buffers(&self, h: u64) -> WinResult<()> {
        let mut g = self.fs.inner.lock().unwrap();
        if let Some(e) = g.injected("flush") {
            return err(e);
        }
        if g.handles.contains_key(&h) {
            Ok(())
        } else {
            err(ERROR_INVALID_HANDLE)
        }
    }

    fn file_size(&self, h: u64) -> WinResult<u64> {
        let g = self.fs.inner.lock().unwrap();
        match g.handles.get(&h) {
            Some(sh) => Ok(g.files[&sh.key].data.len() as u64),
            None => err(ERROR_INVALID_HANDLE),
        }
    }

    fn lock_file(&self, h: u64, offset: u64, len: u64, exclusive: bool) -> WinResult<()> {
        let mut g = self.fs.inner.lock().unwrap();
        let Some(sh) = g.handles.get(&h).cloned() else {
            return err(ERROR_INVALID_HANDLE);
        };
        let conflict = g.locks.iter().any(|l| {
            g.handles.get(&l.h).is_some_and(|o| o.key == sh.key)
                && overlaps(l.offset, l.len, offset, len)
                && (exclusive || l.exclusive)
        });
        if conflict {
            return err(ERROR_LOCK_VIOLATION);
        }
        g.locks.push(SimLock {
            h,
            offset,
            len,
            exclusive,
        });
        Ok(())
    }

    fn unlock_file(&self, h: u64, offset: u64, len: u64) -> WinResult<()> {
        let mut g = self.fs.inner.lock().unwrap();
        match g
            .locks
            .iter()
            .position(|l| l.h == h && l.offset == offset && l.len == len)
        {
            Some(i) => {
                g.locks.remove(i);
                Ok(())
            }
            None => err(ERROR_NOT_LOCKED),
        }
    }

    fn file_attributes(&self, path: &[u16]) -> WinResult<(u32, u64)> {
        let mut g = self.fs.inner.lock().unwrap();
        if let Some(e) = g.injected("file_attributes") {
            return err(e);
        }
        let k = key(path);
        if g.dirs.contains(&k) {
            return Ok((FILE_ATTRIBUTE_DIRECTORY, 0));
        }
        match g.files.get(&k) {
            Some(f) => Ok((
                if f.readonly {
                    FILE_ATTRIBUTE_READONLY
                } else {
                    FILE_ATTRIBUTE_NORMAL
                },
                f.data.len() as u64,
            )),
            None if g.dirs.iter().any(|d| d == parent(&k)) => err(ERROR_FILE_NOT_FOUND),
            None => err(ERROR_PATH_NOT_FOUND),
        }
    }

    fn delete_file(&self, path: &[u16]) -> WinResult<()> {
        let mut g = self.fs.inner.lock().unwrap();
        if let Some(e) = g.injected("delete_file") {
            return err(e);
        }
        let k = key(path);
        if !g.files.contains_key(&k) {
            return err(ERROR_FILE_NOT_FOUND);
        }
        if g.handles
            .values()
            .any(|h| h.key == k && h.share & FILE_SHARE_DELETE == 0)
        {
            return err(ERROR_SHARING_VIOLATION);
        }
        g.files.remove(&k);
        Ok(())
    }

    fn full_path_name(&self, path: &[u16]) -> WinResult<Vec<u16>> {
        let s = String::from_utf16_lossy(path).replace('/', "\\");
        let full = if s.len() >= 2 && s.as_bytes()[1] == b':' {
            s
        } else {
            format!("C:\\work\\{s}")
        };
        Ok(full.encode_utf16().collect())
    }

    fn temp_path(&self, _max: usize) -> WinResult<Vec<u16>> {
        Ok("C:\\Temp\\".encode_utf16().collect())
    }

    fn is_remote_drive(&self, root: &[u16]) -> bool {
        String::from_utf16_lossy(root).eq_ignore_ascii_case("N:\\")
    }

    fn map_view(&self, h: u64, offset: u64, len: usize, writable: bool) -> WinResult<ShmRegion> {
        let mut g = self.fs.inner.lock().unwrap();
        let Some(sh) = g.handles.get(&h).cloned() else {
            return err(ERROR_INVALID_HANDLE);
        };
        if writable && !sh.write {
            return err(ERROR_ACCESS_DENIED);
        }
        let end = offset as usize + len;
        let size = g.files[&sh.key].data.len();
        if size < end {
            if !writable {
                return err(ERROR_ACCESS_DENIED);
            }
            g.files.get_mut(&sh.key).expect("open").data.resize(end, 0);
        }
        if let Some((_, r)) = g
            .live_views(&sh.key)
            .into_iter()
            .find(|(o, r)| *o == offset && r.len() == len)
        {
            return Ok(r);
        }
        let r = ShmRegion::heap(len);
        r.write_bytes(0, &g.files[&sh.key].data[offset as usize..end]);
        g.views.push((sh.key.clone(), offset, r.clone()));
        Ok(r)
    }

    fn sleep(&self, ms: u32) {
        self.fs.slept_ms.fetch_add(u64::from(ms), Ordering::Relaxed);
    }

    fn system_time_as_file_time(&self) -> u64 {
        // 2024-01-01T00:00:00Z
        133_485_408_000_000_000
    }

    fn process_id(&self) -> u32 {
        self.pid
    }

    fn tick_count(&self) -> u64 {
        12345
    }

    fn performance_counter(&self) -> u64 {
        self.fs.calls.fetch_add(1, Ordering::Relaxed)
    }

    fn format_message(&self, err: WinError) -> Option<String> {
        Some(format!("simulated error {err}\r\n"))
    }

    fn last_error(&self) -> WinError {
        LAST_ERROR.with(Cell::get)
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

static UNIQUE: AtomicU64 = AtomicU64::new(0);

/// A file system with one process, and its default VFS registered under a
/// fresh name.
fn setup() -> (Arc<SimFs>, Arc<WinOs<SimApi>>, String) {
    let fs = SimFs::new();
    let os = Arc::new(WinOs::new(fs.api(100)));
    let name = register(&os);
    (fs, os, name)
}

fn register(os: &Arc<WinOs<SimApi>>) -> String {
    let n = UNIQUE.fetch_add(1, Ordering::Relaxed);
    let name = format!("simwin{n}");
    let v: Arc<dyn Vfs> = Arc::new(WinVfs::new(&name, Arc::clone(os), false, false));
    crate::os::vfs_register(v, false);
    name
}

fn open_db(path: &str, vfs: &str) -> Connection {
    let flags = OpenFlags::READWRITE | OpenFlags::CREATE;
    Connection::open_v2(path, flags, Some(vfs)).expect("open")
}

fn exec(db: &mut Connection, sql: &str) -> std::result::Result<(), ErrorCode> {
    db.exec(sql.as_bytes(), None).map_err(|(e, _)| e)
}

fn query(db: &mut Connection, sql: &str) -> Vec<String> {
    let t = db.get_table(sql.as_bytes()).expect("query");
    t.values[t.n_column..]
        .iter()
        .map(|v| String::from_utf8_lossy(v.as_deref().unwrap_or(b"NULL")).into_owned())
        .collect()
}

fn vfs_file(os: &Arc<WinOs<SimApi>>, path: &str, flags: OpenFlags) -> Box<dyn VfsFile> {
    let v = WinVfs::new("t", Arc::clone(os), false, false);
    v.open(Some(&FileName::new(path)), flags).expect("open").0
}

const MAIN_RW: OpenFlags =
    OpenFlags(OpenFlags::READWRITE.0 | OpenFlags::CREATE.0 | OpenFlags::MAIN_DB.0);

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[test]
fn strings_and_paths() {
    assert_eq!(
        wide_to_utf8(&utf8_to_wide("C:\\é\\x".as_bytes())),
        "C:\\é\\x".as_bytes()
    );
    assert!(is_unc_path(b"\\\\server\\share\\x.db"));
    assert!(!is_unc_path(b"\\\\?\\C:\\x.db"));
    assert!(is_unc_path(b"\\\\?\\UNC\\server\\x"));
    assert!(is_verbatim_pathname(b"/x") && is_verbatim_pathname(b"d:x"));
    assert!(!is_verbatim_pathname(b"x.db"));
}

#[test]
fn read_write_truncate_delete() {
    let (fs, os, _) = setup();
    let v = WinVfs::new("t", Arc::clone(&os), false, false);
    let mut f = vfs_file(&os, "C:\\work\\a.db", MAIN_RW);
    f.write(b"hello world", 0).unwrap();
    let mut b = [0u8; 5];
    f.read(&mut b, 6).unwrap();
    assert_eq!(&b, b"world");
    // Past the end: zero-filled short read.
    let mut b = [9u8; 8];
    assert_eq!(f.read(&mut b, 8), Err(ErrorCode::IOERR_SHORT_READ));
    assert_eq!(&b, b"rld\0\0\0\0\0");
    assert_eq!(f.read(&mut b, 100), Err(ErrorCode::IOERR_SHORT_READ));
    assert_eq!(f.file_size().unwrap(), 11);
    // Chunked truncation rounds up.
    let mut fc = FileControl::ChunkSize(8);
    f.file_control(&mut fc).unwrap();
    f.truncate(3).unwrap();
    assert_eq!(f.file_size().unwrap(), 8);
    f.sync(SyncFlags::NORMAL).unwrap();
    assert!(v.access(b"C:\\work\\a.db", AccessCheck::Exists).unwrap());
    // Windows cannot delete an open file (no FILE_SHARE_DELETE): the
    // retry loop gives up with SQLITE_IOERR_DELETE.
    assert_eq!(
        v.delete(b"C:\\work\\a.db", false),
        Err(ErrorCode::IOERR_DELETE)
    );
    assert!(fs.slept_ms.load(Ordering::Relaxed) > 0);
    drop(f);
    assert_eq!(fs.open_handles(), 0);
    v.delete(b"C:\\work\\a.db", false).unwrap();
    assert!(!fs.exists("C:\\work\\a.db"));
    assert_eq!(
        v.delete(b"C:\\work\\a.db", false),
        Err(ErrorCode::IOERR_DELETE_NOENT)
    );
    // Directories are not opened, deleted or reported as files.
    let e = v.open(Some(&FileName::new("C:\\work")), MAIN_RW).err();
    assert_eq!(e, Some(ErrorCode::CANTOPEN_ISDIR));
    assert_eq!(v.delete(b"C:\\work", false), Err(ErrorCode::IOERR_DELETE));
    let e = v
        .open(Some(&FileName::new("C:\\nodir\\x.db")), MAIN_RW)
        .err();
    assert_eq!(e, Some(ErrorCode::CANTOPEN));
}

#[test]
fn empty_file_does_not_exist() {
    let (_fs, os, _) = setup();
    let v = WinVfs::new("t", Arc::clone(&os), false, false);
    let f = vfs_file(&os, "C:\\work\\e.db", MAIN_RW);
    assert!(!v.access(b"C:\\work\\e.db", AccessCheck::Exists).unwrap());
    assert!(v.access(b"C:\\work\\e.db", AccessCheck::ReadWrite).unwrap());
    drop(f);
}

#[test]
fn read_only_fallback_and_attribute() {
    let (fs, os, _) = setup();
    drop(vfs_file(&os, "C:\\work\\ro.db", MAIN_RW));
    fs.inner
        .lock()
        .unwrap()
        .files
        .get_mut("c:\\work\\ro.db")
        .unwrap()
        .readonly = true;
    let v = WinVfs::new("t", Arc::clone(&os), false, false);
    assert!(
        !v.access(b"C:\\work\\ro.db", AccessCheck::ReadWrite)
            .unwrap()
    );
    assert!(v.access(b"C:\\work\\ro.db", AccessCheck::Read).unwrap());
    let (mut f, out) = v
        .open(Some(&FileName::new("C:\\work\\ro.db")), MAIN_RW)
        .unwrap();
    assert!(out.contains(OpenFlags::READONLY) && !out.contains(OpenFlags::READWRITE));
    // A read-only file cannot take a write lock.
    f.lock(LockLevel::Shared).unwrap();
    assert_eq!(f.lock(LockLevel::Reserved), Err(ErrorCode::IOERR_LOCK));
}

#[test]
fn lock_state_machine_between_handles() {
    let (_fs, os, _) = setup();
    let mut a = vfs_file(&os, "C:\\work\\l.db", MAIN_RW);
    let mut b = vfs_file(&os, "C:\\work\\l.db", MAIN_RW);
    a.lock(LockLevel::Shared).unwrap();
    b.lock(LockLevel::Shared).unwrap();
    assert!(!b.check_reserved_lock().unwrap());
    a.lock(LockLevel::Reserved).unwrap();
    assert!(b.check_reserved_lock().unwrap());
    assert!(a.check_reserved_lock().unwrap());
    // Only one RESERVED.
    assert_eq!(b.lock(LockLevel::Reserved), Err(ErrorCode::BUSY));
    assert_eq!(b.lock(LockLevel::Exclusive), Err(ErrorCode::BUSY));
    // a gets PENDING but not EXCLUSIVE while b reads.
    assert_eq!(a.lock(LockLevel::Exclusive), Err(ErrorCode::BUSY));
    let mut fc = FileControl::LockState(LockLevel::None);
    a.file_control(&mut fc).unwrap();
    assert_eq!(fc, FileControl::LockState(LockLevel::Pending));
    // PENDING keeps new readers out.
    let mut c = vfs_file(&os, "C:\\work\\l.db", MAIN_RW);
    assert_eq!(c.lock(LockLevel::Shared), Err(ErrorCode::BUSY));
    b.unlock(LockLevel::None).unwrap();
    a.lock(LockLevel::Exclusive).unwrap();
    // Exclusive: no one else reads.
    assert_eq!(c.lock(LockLevel::Shared), Err(ErrorCode::BUSY));
    a.unlock(LockLevel::Shared).unwrap();
    c.lock(LockLevel::Shared).unwrap();
    a.unlock(LockLevel::None).unwrap();
    c.unlock(LockLevel::None).unwrap();
    a.lock(LockLevel::Shared).unwrap();
    a.lock(LockLevel::Reserved).unwrap();
    a.lock(LockLevel::Exclusive).unwrap();
    a.unlock(LockLevel::None).unwrap();
}

#[test]
fn nolock_vfs_never_locks() {
    let (_fs, os, _) = setup();
    let v = WinVfs::new("t-none", Arc::clone(&os), false, true);
    let open = || {
        v.open(Some(&FileName::new("C:\\work\\n.db")), MAIN_RW)
            .unwrap()
            .0
    };
    let (mut a, mut b) = (open(), open());
    a.lock(LockLevel::Shared).unwrap();
    a.lock(LockLevel::Exclusive).unwrap();
    b.lock(LockLevel::Shared).unwrap();
    b.lock(LockLevel::Exclusive).unwrap();
    assert!(!b.check_reserved_lock().unwrap());
}

#[test]
fn io_errors_are_retried_then_reported() {
    let (fs, os, _) = setup();
    let mut f = vfs_file(&os, "C:\\work\\r.db", MAIN_RW);
    f.write(b"abcd", 0).unwrap();
    // Two sharing violations, then success: 25 + 50 ms of sleeping.
    fs.inject("read_at", ERROR_SHARING_VIOLATION, 2);
    let before = fs.slept_ms.load(Ordering::Relaxed);
    let mut b = [0u8; 4];
    f.read(&mut b, 0).unwrap();
    assert_eq!(&b, b"abcd");
    assert_eq!(fs.slept_ms.load(Ordering::Relaxed) - before, 75);
    // Not retryable: reported at once.
    fs.inject("read_at", ERROR_INVALID_PARAMETER, 1);
    assert_eq!(f.read(&mut b, 0), Err(ErrorCode::IOERR_READ));
    let mut fc = FileControl::LastErrno(0);
    f.file_control(&mut fc).unwrap();
    assert_eq!(fc, FileControl::LastErrno(ERROR_INVALID_PARAMETER as i32));
    // Too many retries.
    fs.inject("write_at", ERROR_LOCK_VIOLATION, 100);
    assert_eq!(f.write(b"x", 0), Err(ErrorCode::IOERR_WRITE));
    fs.inner.lock().unwrap().fail.clear();
    // Disk full.
    fs.inject("write_at", ERROR_DISK_FULL, 1);
    assert_eq!(f.write(b"x", 0), Err(ErrorCode::FULL));
    // SQLITE_FCNTL_WIN32_AV_RETRY: query, then set 2 retries of 7 ms.
    let mut fc = FileControl::Other { op: 9, arg: 0 };
    f.file_control(&mut fc).unwrap();
    assert_eq!(
        fc,
        FileControl::Other {
            op: 9,
            arg: 10 | (25 << 32)
        }
    );
    let mut fc = FileControl::Other {
        op: 9,
        arg: 2 | (7 << 32),
    };
    f.file_control(&mut fc).unwrap();
    fs.inject("read_at", ERROR_SHARING_VIOLATION, 5);
    let before = fs.slept_ms.load(Ordering::Relaxed);
    assert_eq!(f.read(&mut b, 0), Err(ErrorCode::IOERR_READ));
    assert_eq!(fs.slept_ms.load(Ordering::Relaxed) - before, 7 + 14);
}

#[test]
fn temp_files_are_deleted_on_close() {
    let (fs, os, _) = setup();
    let v = WinVfs::new("t", Arc::clone(&os), false, false);
    let flags = OpenFlags::READWRITE
        | OpenFlags::CREATE
        | OpenFlags::EXCLUSIVE
        | OpenFlags::DELETEONCLOSE
        | OpenFlags::TEMP_JOURNAL;
    let (mut f, _) = v.open(None, flags).unwrap();
    f.write(b"tmp", 0).unwrap();
    let names: Vec<String> = fs.inner.lock().unwrap().files.keys().cloned().collect();
    assert_eq!(names.len(), 1);
    assert!(names[0].starts_with("c:\\temp\\etilqs_"), "{names:?}");
    assert_eq!(names[0].len(), "c:\\temp\\etilqs_".len() + 15);
    drop(f);
    assert!(fs.inner.lock().unwrap().files.is_empty());
    // An explicit temp directory wins, and gets a separator.
    crate::os::set_temp_directory(Some(b"C:\\work".to_vec()));
    let mut fc = FileControl::TempFilename(None);
    let mut g = vfs_file(&os, "C:\\work\\x.db", MAIN_RW);
    let r = g.file_control(&mut fc);
    crate::os::set_temp_directory(None);
    r.unwrap();
    let FileControl::TempFilename(Some(n)) = fc else {
        panic!()
    };
    assert!(
        n.starts_with(b"C:\\work\\etilqs_"),
        "{}",
        String::from_utf8_lossy(&n)
    );
}

#[test]
fn full_pathname_and_data_directory() {
    let (_fs, os, _) = setup();
    let v = WinVfs::new("t", Arc::clone(&os), false, false);
    assert_eq!(v.full_pathname(b"x.db").unwrap().0, b"C:\\work\\x.db");
    assert_eq!(v.full_pathname(b"/C:/a/b.db").unwrap().0, b"C:\\a\\b.db");
    crate::os::set_data_directory(Some(b"D:\\data".to_vec()));
    let r1 = v.full_pathname(b"x.db");
    let r2 = v.full_pathname(b"E:\\y.db");
    crate::os::set_data_directory(None);
    assert_eq!(r1.unwrap().0, b"D:\\data\\x.db");
    assert_eq!(r2.unwrap().0, b"E:\\y.db");
}

#[test]
fn time_sleep_randomness() {
    let (fs, os, _) = setup();
    let v = WinVfs::new("t", Arc::clone(&os), false, false);
    // 2024-01-01 is Julian day 2460310.5.
    assert_eq!(v.current_time_i64().unwrap(), 2_460_310_500 * 86_400);
    assert_eq!(v.sleep(1), 1000);
    assert_eq!(v.sleep(1500), 2000);
    assert_eq!(fs.slept_ms.load(Ordering::Relaxed), 3);
    let mut b = [0u8; 64];
    assert_eq!(v.randomness(&mut b), 28);
    let mut b = [0u8; 4];
    assert_eq!(v.randomness(&mut b), 4);
}

#[test]
fn sql_rollback_journal() {
    let (fs, _os, vfs) = setup();
    let mut db = open_db("C:\\work\\j.db", &vfs);
    exec(&mut db, "CREATE TABLE t(a INTEGER PRIMARY KEY, b); BEGIN;").unwrap();
    for i in 0..500 {
        exec(
            &mut db,
            &format!("INSERT INTO t VALUES({i}, randomblob(200));"),
        )
        .unwrap();
    }
    exec(&mut db, "COMMIT;").unwrap();
    assert!(!fs.exists("C:\\work\\j.db-journal"));
    exec(&mut db, "BEGIN; DELETE FROM t WHERE a%2; ROLLBACK;").unwrap();
    assert_eq!(query(&mut db, "SELECT count(*) FROM t"), ["500"]);
    assert_eq!(query(&mut db, "PRAGMA integrity_check"), ["ok"]);

    // A second connection sees the data, and the locks interact.
    let mut db2 = open_db("C:\\work\\j.db", &vfs);
    assert_eq!(query(&mut db2, "SELECT count(*) FROM t"), ["500"]);
    exec(&mut db2, "BEGIN; SELECT count(*) FROM t;").unwrap();
    exec(&mut db, "BEGIN IMMEDIATE; INSERT INTO t VALUES(1000, 1);").unwrap();
    assert_eq!(exec(&mut db, "COMMIT"), Err(ErrorCode::BUSY));
    exec(&mut db2, "COMMIT").unwrap();
    exec(&mut db, "COMMIT").unwrap();
    assert_eq!(query(&mut db2, "SELECT count(*) FROM t"), ["501"]);
    assert_eq!(db.close(), ErrorCode::OK);
    assert_eq!(db2.close(), ErrorCode::OK);
    assert_eq!(fs.open_handles(), 0);
}

#[test]
fn sql_wal_mode_two_processes() {
    let fs = SimFs::new();
    let p1 = Arc::new(WinOs::new(fs.api(1)));
    let p2 = Arc::new(WinOs::new(fs.api(2)));
    let (v1, v2) = (register(&p1), register(&p2));
    let mut a = open_db("C:\\work\\w.db", &v1);
    assert_eq!(query(&mut a, "PRAGMA journal_mode=WAL"), ["wal"]);
    exec(
        &mut a,
        "CREATE TABLE t(x); INSERT INTO t VALUES(1),(2),(3);",
    )
    .unwrap();
    assert!(fs.exists("C:\\work\\w.db-wal") && fs.exists("C:\\work\\w.db-shm"));

    // Another "process" reads through its own view of the -shm file.
    let mut b = open_db("C:\\work\\w.db", &v2);
    assert_eq!(query(&mut b, "SELECT sum(x) FROM t"), ["6"]);
    // A reader keeps its snapshot while the other process writes.
    exec(&mut b, "BEGIN; SELECT * FROM t;").unwrap();
    exec(&mut a, "INSERT INTO t VALUES(10);").unwrap();
    assert_eq!(query(&mut b, "SELECT sum(x) FROM t"), ["6"]);
    exec(&mut b, "COMMIT").unwrap();
    assert_eq!(query(&mut b, "SELECT sum(x) FROM t"), ["16"]);
    // One writer at a time across processes.
    exec(&mut a, "BEGIN IMMEDIATE").unwrap();
    assert_eq!(exec(&mut b, "BEGIN IMMEDIATE"), Err(ErrorCode::BUSY));
    exec(&mut a, "COMMIT").unwrap();
    exec(&mut b, "INSERT INTO t VALUES(100)").unwrap();
    assert_eq!(query(&mut a, "SELECT sum(x) FROM t"), ["116"]);
    // A second connection in the same process shares the shm node.
    let mut a2 = open_db("C:\\work\\w.db", &v1);
    assert_eq!(query(&mut a2, "SELECT sum(x) FROM t"), ["116"]);
    assert_eq!(p1.big_lock().len(), 1);
    assert_eq!(a2.close(), ErrorCode::OK);
    // A full checkpoint: every WAL frame copied back.
    let ck = query(&mut a, "PRAGMA wal_checkpoint");
    assert!(ck[0] == "0" && ck[1] == ck[2] && ck[1] != "0", "{ck:?}");
    assert_eq!(b.close(), ErrorCode::OK);
    assert_eq!(a.close(), ErrorCode::OK);
    // The last connection checkpoints and removes the WAL and -shm.
    assert!(!fs.exists("C:\\work\\w.db-wal"));
    assert!(!fs.exists("C:\\work\\w.db-shm"));
    assert_eq!(fs.open_handles(), 0);
    assert!(p1.big_lock().is_empty() && p2.big_lock().is_empty());

    let mut c = open_db("C:\\work\\w.db", &v2);
    assert_eq!(query(&mut c, "SELECT sum(x) FROM t"), ["116"]);
    assert_eq!(query(&mut c, "PRAGMA integrity_check"), ["ok"]);
}

#[test]
fn sql_wal_unc_style_locking() {
    // With UNC-style locking every lock goes through the node's one
    // handle; connections of one process share it.
    let fs = SimFs::new();
    let p1 = Arc::new(WinOs::new(fs.api(1)));
    let p2 = Arc::new(WinOs::new(fs.api(2)));
    p1.set_test_unc_locking(true);
    p2.set_test_unc_locking(true);
    let (v1, v2) = (register(&p1), register(&p2));
    let mut a = open_db("C:\\work\\u.db", &v1);
    exec(
        &mut a,
        "PRAGMA journal_mode=WAL; CREATE TABLE t(x); INSERT INTO t VALUES(1);",
    )
    .unwrap();
    let mut a2 = open_db("C:\\work\\u.db", &v1);
    let mut b = open_db("C:\\work\\u.db", &v2);
    exec(&mut a2, "BEGIN; SELECT * FROM t;").unwrap();
    exec(&mut b, "BEGIN; SELECT * FROM t;").unwrap();
    exec(&mut a, "INSERT INTO t VALUES(2)").unwrap();
    exec(&mut a2, "COMMIT").unwrap();
    exec(&mut b, "COMMIT").unwrap();
    assert_eq!(query(&mut a2, "SELECT sum(x) FROM t"), ["3"]);
    assert_eq!(query(&mut b, "SELECT sum(x) FROM t"), ["3"]);
    exec(&mut a, "BEGIN IMMEDIATE").unwrap();
    assert_eq!(exec(&mut a2, "BEGIN IMMEDIATE"), Err(ErrorCode::BUSY));
    assert_eq!(exec(&mut b, "BEGIN IMMEDIATE"), Err(ErrorCode::BUSY));
    exec(&mut a, "ROLLBACK").unwrap();
}

#[test]
fn shm_survives_mapped_truncate() {
    // The first connection of a process whose -shm another process still
    // has mapped cannot truncate it; it zeroes the header instead.
    let fs = SimFs::new();
    let os = Arc::new(WinOs::new(fs.api(1)));
    let mut f = vfs_file(&os, "C:\\work\\s.db", MAIN_RW);
    let m = f.shm_map(0, 32768, 1).unwrap();
    let r = m.region.unwrap();
    r.store_u32(0, 0xdead_beef, Ordering::SeqCst);
    f.shm_unmap(false).unwrap();
    // `r` still maps the region (as another process would), but no
    // connection holds the DMS lock.
    let mut g = vfs_file(&os, "C:\\work\\s.db", MAIN_RW);
    let m = g.shm_map(0, 32768, 0).unwrap();
    assert_eq!(r.load_u32(0, Ordering::SeqCst), 0);
    assert_eq!(fs.file_len("C:\\work\\s.db-shm"), Some(32768));
    assert!(m.region.unwrap().same_memory(&r));
    g.shm_unmap(true).unwrap();
    drop(r);
    assert!(!fs.exists("C:\\work\\s.db-shm"));
}

#[test]
fn readonly_shm_cannot_init() {
    let (_fs, os, _) = setup();
    let v = WinVfs::new("t", Arc::clone(&os), false, false);
    let name = FileName::new("C:\\work\\r.db").with_param("readonly_shm", "1");
    let (mut f, _) = v.open(Some(&name), MAIN_RW).unwrap();
    assert_eq!(
        f.shm_map(0, 32768, 0).err(),
        Some(ErrorCode::READONLY_CANTINIT)
    );
    f.shm_unmap(false).unwrap();
}

#[test]
fn exclusive_uri_denies_sharing() {
    let (_fs, os, _) = setup();
    let v = WinVfs::new("t", Arc::clone(&os), false, false);
    let name = FileName::new("C:\\work\\x.db").with_param("exclusive", "1");
    let (f, _) = v.open(Some(&name), MAIN_RW).unwrap();
    // The sharing violation is retried, then read-only access is tried
    // (also refused), then the open fails.
    assert_eq!(
        v.open(Some(&FileName::new("C:\\work\\x.db")), MAIN_RW)
            .err(),
        Some(ErrorCode::CANTOPEN)
    );
    drop(f);
}

#[test]
fn vfs_names_and_limits() {
    let (_fs, os, _) = setup();
    let all = WinVfs::builtin(&os);
    let names: Vec<&str> = all.iter().map(|v| v.name()).collect();
    assert_eq!(
        names,
        [
            "win32",
            "win32-longpath",
            "win32-none",
            "win32-longpath-none"
        ]
    );
    assert_eq!(all[0].max_pathname(), 1040);
    assert_eq!(all[1].max_pathname(), 65534);
    let mut f = vfs_file(&os, "C:\\work\\v.db", MAIN_RW);
    assert_eq!(f.sector_size(), 4096);
    let c = f.device_characteristics();
    assert_eq!(
        c.0,
        (IoCap::UNDELETABLE_WHEN_OPEN | IoCap::SUBPAGE_READ | IoCap::POWERSAFE_OVERWRITE).0
    );
    let mut fc = FileControl::VfsName(None);
    f.file_control(&mut fc).unwrap();
    assert_eq!(fc, FileControl::VfsName(Some("t".into())));
}

/// The same workload, mapped or not.
fn mmap_workload(vfs: &str, path: &str, mmap: i64) -> Vec<String> {
    let mut db = open_db(path, vfs);
    let mut other = open_db(path, vfs);
    let mut out = Vec::new();
    for d in [&mut db, &mut other] {
        exec(d, &format!("PRAGMA mmap_size={mmap}")).unwrap();
    }
    out.extend(query(&mut db, "PRAGMA mmap_size"));
    exec(
        &mut db,
        "CREATE TABLE t(a INTEGER PRIMARY KEY, b TEXT);
         WITH s(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM s WHERE i<1000)
         INSERT INTO t SELECT i, printf('%.*c', 300 + i % 200, 'x') FROM s;",
    )
    .unwrap();
    out.extend(query(&mut other, "SELECT count(*), sum(length(b)) FROM t"));
    exec(
        &mut other,
        "DELETE FROM t WHERE a > 600; UPDATE t SET b = 'y' WHERE a < 50",
    )
    .unwrap();
    out.extend(query(&mut db, "SELECT count(*), sum(length(b)) FROM t"));
    exec(&mut db, "DELETE FROM t WHERE a > 100; VACUUM").unwrap();
    out.extend(query(&mut other, "SELECT count(*), sum(length(b)) FROM t"));
    out.extend(query(&mut other, "PRAGMA integrity_check"));
    assert_eq!(db.close(), ErrorCode::OK);
    assert_eq!(other.close(), ErrorCode::OK);
    out
}

#[test]
fn sql_memory_mapped() {
    let (fs, _os, vfs) = setup();
    let plain = mmap_workload(&vfs, "C:\\work\\m0.db", 0);
    let mapped = mmap_workload(&vfs, "C:\\work\\m1.db", 1 << 30);
    assert_eq!(plain[0], "0");
    assert_eq!(mapped[0], "1073741824");
    assert_eq!(plain[1..], mapped[1..]);
    assert_eq!(fs.open_handles(), 0);
}

#[test]
fn fetch_follows_the_limit() {
    let (_fs, os, _vfs) = setup();
    let mut f = vfs_file(&os, "C:\\work\\f.db", MAIN_RW);
    f.write(&vec![7u8; 10000], 0).unwrap();
    // No limit: nothing is mapped.
    assert_eq!(f.fetch(0, 1024).unwrap(), None);
    let mut fc = FileControl::MmapSize(5000);
    f.file_control(&mut fc).unwrap();
    // The mapping is the limit in whole pages, 4096 bytes: a page fits
    // with 256 bytes to spare only below 3840.
    assert_eq!(f.fetch(0, 1024).unwrap(), Some(vec![7u8; 1024]));
    assert_eq!(f.fetch(3072, 1024).unwrap(), None);
    // While a page is out, the limit stays, and truncating does nothing.
    let mut fc = FileControl::MmapSize(8192);
    f.file_control(&mut fc).unwrap();
    assert_eq!(fc, FileControl::MmapSize(5000));
    f.truncate(100).unwrap();
    assert_eq!(f.file_size().unwrap(), 10000);
    f.unfetch(0, true).unwrap();
    let mut fc = FileControl::MmapSize(8192);
    f.file_control(&mut fc).unwrap();
    // Writes show through the mapping; reads come from it.
    f.write(&[1, 2, 3], 100).unwrap();
    let mut b = [0u8; 4];
    f.read(&mut b, 99).unwrap();
    assert_eq!(b, [7, 1, 2, 3]);
    assert_eq!(f.fetch(4096, 1024).unwrap(), Some(vec![7u8; 1024]));
    f.unfetch(4096, true).unwrap();
    // Truncating remaps to what is left.
    f.truncate(6000).unwrap();
    assert_eq!(f.file_size().unwrap(), 6000);
    assert_eq!(f.fetch(4096, 1024).unwrap(), None);
    assert_eq!(f.fetch(1024, 1024).unwrap(), Some(vec![7u8; 1024]));
    f.unfetch(1024, true).unwrap();
}
