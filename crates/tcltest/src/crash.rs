//! The crash VFS (test6.c): writes are kept in a list until a sync, and the
//! N'th sync of the crash file writes out some of them, drops some and
//! trashes the sectors of others at random, then "exits".
//!
//! A child "testfixture" (crashsql) runs in this process, so the exit is
//! simulated (see crash.c of the C server): the crash marks the VFS dead,
//! and until the child is reaped its writes, truncates, syncs and deletes
//! change nothing on disk, nor does the closing of its connections.  The
//! child starts with a crash VFS state of its own; the parent's comes back
//! when it is reaped.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use sqlite3::error::{ErrorCode, Result};
use sqlite3::os::{
    AccessCheck, FileControl, FileName, IoCap, LockLevel, OpenFlags, ShmLockOp, ShmMapped,
    SyncFlags, Vfs, VfsFile,
};

/// `SQLITE_DEFAULT_SECTOR_SIZE`
const DEFAULT_SECTOR_SIZE: i32 = 4096;

/// The file below a crash file, shared with the write list.
struct Real {
    file: Mutex<Box<dyn VfsFile>>,
}

impl Real {
    fn get(&self) -> MutexGuard<'_, Box<dyn VfsFile>> {
        self.file.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// `WriteBuffer`: a write (`data`) or a truncate (`None`) not yet synced.
struct WriteBuffer {
    offset: i64,
    data: Option<Vec<u8>>,
    file: Arc<Real>,
}

/// `CrashGlobal`
struct Global {
    list: Vec<WriteBuffer>,
    sector_size: i32,
    devchar: u32,
    crash: i32,
    crash_file: Vec<u8>,
}

impl Global {
    const fn new() -> Self {
        Global {
            list: Vec::new(),
            sector_size: DEFAULT_SECTOR_SIZE,
            devchar: 0,
            crash: 0,
            crash_file: Vec::new(),
        }
    }
}

struct State {
    g: Global,
    /// The simulated exit happened: nothing more reaches the disk.
    dead: bool,
    /// It was an abort (the writecrash VFS).
    abort: bool,
    /// It came by a crash: until the child is reaped, the reply to its
    /// requests is "dead" (and the harness stops it).
    stop: bool,
    /// The registered VFS, if any.
    vfs: Option<Arc<dyn Vfs>>,
    /// While a child runs: the parent's state, and whether the VFS was
    /// registered for it (and as the default).
    parent: Option<(Global, bool, bool)>,
}

static STATE: Mutex<State> = Mutex::new(State {
    g: Global::new(),
    dead: false,
    abort: false,
    stop: false,
    vfs: None,
    parent: None,
});

fn st() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

fn random_i32() -> i32 {
    let mut b = [0u8; 4];
    sqlite3::random::randomness(&mut b);
    i32::from_ne_bytes(b)
}

/// `writeListSync`: write out the list up to the last write of `file` (on
/// a sync or close), or crash (`file` `None` for `sqlite3_crash_now`).
fn write_list_sync(s: &mut State, file: Option<&Arc<Real>>, is_crash: bool) -> Result<()> {
    if s.dead {
        return Ok(());
    }
    let g = &mut s.g;
    let dc = g.devchar;
    let is = |w: &WriteBuffer| file.is_some_and(|f| Arc::ptr_eq(&w.file, f));
    // The index of the final write to handle.
    let mut fin: Option<usize> = None;
    if !is_crash {
        fin = g.list.iter().rposition(is);
    } else if dc & (IoCap::SEQUENTIAL.0 | IoCap::SAFE_APPEND.0) != 0 {
        let n = g.list.len() as i32;
        let r = random_i32();
        let mut i = if n == 0 {
            0
        } else {
            (if r < 0 { r.wrapping_neg() } else { r }) % n
        };
        let mut k = 0usize;
        while i > 0 {
            k += 1;
            i -= 1;
        }
        fin = Some(k);
    }

    let mut rc = Ok(());
    let mut i = 0usize;
    // (The position in the original list, to find the final write.)
    let mut orig = 0usize;
    while rc.is_ok() && i < g.list.len() {
        let w = &g.list[i];
        let action = if !is_crash {
            if is(w) || dc & IoCap::SEQUENTIAL.0 != 0 {
                1
            } else {
                2
            }
        } else {
            let mut b = [0u8; 1];
            sqlite3::random::randomness(&mut b);
            let mut random = b[0];
            if dc & IoCap::ATOMIC.0 != 0 || w.data.is_none() {
                random &= 0x01;
            }
            if dc & IoCap::SEQUENTIAL.0 != 0 && fin != Some(orig) {
                random = 0;
            }
            if dc & IoCap::SAFE_APPEND.0 != 0 && w.data.is_some() {
                let size = w.file.get().file_size().unwrap_or(0);
                if size == w.offset {
                    random = 0;
                }
            }
            if random & 0x06 == 0x06 {
                3
            } else if random & 0x01 != 0 {
                2
            } else {
                1
            }
        };
        match action {
            1 => {
                let w = g.list.remove(i);
                rc = match &w.data {
                    Some(d) if !d.is_empty() => w.file.get().write(d, w.offset),
                    Some(_) => Ok(()),
                    None => w.file.get().truncate(w.offset),
                };
            }
            2 => i += 1,
            _ => {
                let ss = i64::from(g.sector_size);
                let n = w.data.as_ref().map_or(0, Vec::len) as i64;
                let first = w.offset / ss;
                let last = (w.offset + n - 1) / ss;
                let mut garbage = vec![0u8; g.sector_size.max(0) as usize];
                let mut k = first;
                while rc.is_ok() && k <= last {
                    sqlite3::random::randomness(&mut garbage);
                    if !garbage.is_empty() {
                        rc = w.file.get().write(&garbage, k * ss);
                    }
                    k += 1;
                }
                i += 1;
            }
        }
        if fin == Some(orig) {
            break;
        }
        orig += 1;
    }

    if rc.is_ok() && is_crash {
        // exit(-1)
        s.dead = true;
        s.stop = true;
        s.g.list.clear();
    }
    rc
}

/// `CrashFile`
struct CrashFile {
    real: Arc<Real>,
    name: Vec<u8>,
    /// The file's content as written so far (may run past `size`).
    data: Vec<u8>,
    size: i64,
}

impl CrashFile {
    /// `writeListAppend`
    fn append(&self, offset: i64, data: Option<&[u8]>) {
        let mut s = st();
        if s.dead {
            return;
        }
        s.g.list.push(WriteBuffer {
            offset,
            data: data.map(<[u8]>::to_vec),
            file: Arc::clone(&self.real),
        });
    }

    fn grow(&mut self, to: i64) {
        let to = usize::try_from(to).unwrap_or(0);
        if self.data.len() < to {
            self.data.resize(to, 0);
        }
    }
}

impl Drop for CrashFile {
    /// `cfClose`
    fn drop(&mut self) {
        let _ = write_list_sync(&mut st(), Some(&self.real), false);
    }
}

impl VfsFile for CrashFile {
    /// `cfRead`: from the cache.
    fn read(&mut self, buf: &mut [u8], offset: i64) -> Result<()> {
        let avail = (self.size - offset).max(0);
        let n = (buf.len() as i64).min(avail) as usize;
        if n > 0 {
            let o = offset as usize;
            self.grow(offset + n as i64);
            buf[..n].copy_from_slice(&self.data[o..o + n]);
        }
        if n < buf.len() {
            buf[n..].fill(0);
            return Err(ErrorCode::IOERR_SHORT_READ);
        }
        Ok(())
    }

    /// `cfWrite`
    fn write(&mut self, buf: &[u8], offset: i64) -> Result<()> {
        let end = offset + buf.len() as i64;
        if end > self.size {
            self.size = end;
        }
        self.grow(self.size);
        let o = offset as usize;
        self.data[o..o + buf.len()].copy_from_slice(buf);
        self.append(offset, Some(buf));
        Ok(())
    }

    /// `cfTruncate`
    fn truncate(&mut self, size: i64) -> Result<()> {
        if self.size > size {
            self.size = size;
        }
        self.append(size, None);
        Ok(())
    }

    /// `cfSync`: the crash comes on the N'th sync of the crash file (a
    /// name ending in "*" matches as a prefix).
    fn sync(&mut self, _flags: SyncFlags) -> Result<()> {
        let mut s = st();
        if s.dead {
            return Ok(());
        }
        let mut cf: &[u8] = &s.g.crash_file;
        let mut name: &[u8] = &self.name;
        if cf.last() == Some(&b'*') {
            cf = &cf[..cf.len() - 1];
            if name.len() > cf.len() {
                name = &name[..cf.len()];
            }
        }
        let mut is_crash = false;
        if name == cf {
            s.g.crash -= 1;
            is_crash = s.g.crash == 0;
        }
        write_list_sync(&mut s, Some(&self.real), is_crash)
    }

    fn file_size(&mut self) -> Result<i64> {
        Ok(self.size)
    }

    fn lock(&mut self, level: LockLevel) -> Result<()> {
        self.real.get().lock(level)
    }

    fn unlock(&mut self, level: LockLevel) -> Result<()> {
        self.real.get().unlock(level)
    }

    fn check_reserved_lock(&mut self) -> Result<bool> {
        self.real.get().check_reserved_lock()
    }

    /// `cfFileControl`: a size hint is a pending truncate (extension).
    fn file_control(&mut self, op: &mut FileControl) -> Result<()> {
        if let FileControl::SizeHint(n) = op {
            let n = *n;
            if n > self.size {
                self.append(n, None);
                self.size = n;
                self.grow(n);
            }
            return Ok(());
        }
        self.real.get().file_control(op)
    }

    fn sector_size(&mut self) -> i32 {
        st().g.sector_size
    }

    fn device_characteristics(&mut self) -> IoCap {
        IoCap(st().g.devchar)
    }

    fn io_version(&self) -> i32 {
        2
    }

    fn has_shm(&self) -> bool {
        self.real.get().has_shm()
    }

    fn shm_map(&mut self, region: usize, region_size: usize, extend: u8) -> Result<ShmMapped> {
        self.real.get().shm_map(region, region_size, extend)
    }

    fn shm_lock(&mut self, offset: usize, n: usize, op: ShmLockOp) -> Result<()> {
        self.real.get().shm_lock(offset, n, op)
    }

    fn shm_barrier(&mut self) {
        self.real.get().shm_barrier();
    }

    /// (A dead process deletes nothing.)
    fn shm_unmap(&mut self, delete: bool) -> Result<()> {
        let dead = st().dead;
        self.real.get().shm_unmap(delete && !dead)
    }
}

/// `crashVfs`
struct CrashVfs {
    orig: Arc<dyn Vfs>,
}

impl Vfs for CrashVfs {
    fn name(&self) -> &str {
        "crash"
    }

    fn max_pathname(&self) -> usize {
        self.orig.max_pathname()
    }

    /// `cfOpen`: the file's content is read into the cache.
    fn open(
        &self,
        name: Option<&FileName>,
        flags: OpenFlags,
    ) -> Result<(Box<dyn VfsFile>, OpenFlags)> {
        let (mut f, out) = self.orig.open(name, flags)?;
        let size = f.file_size()?;
        let mut data = vec![0u8; usize::try_from(size).unwrap_or(0) + 4096];
        let mut off = 0i64;
        let mut rc = Ok(());
        while off < size {
            let n = (size - off).min(512) as usize;
            let o = off as usize;
            rc = f.read(&mut data[o..o + n], off);
            off += 512;
        }
        let file = CrashFile {
            real: Arc::new(Real {
                file: Mutex::new(f),
            }),
            name: name.map(|n| n.path.clone()).unwrap_or_default(),
            data,
            size,
        };
        rc?;
        Ok((Box::new(file), out))
    }

    fn delete(&self, path: &[u8], dir_sync: bool) -> Result<()> {
        if st().dead {
            return Ok(());
        }
        self.orig.delete(path, dir_sync)
    }

    fn access(&self, path: &[u8], check: AccessCheck) -> Result<bool> {
        self.orig.access(path, check)
    }

    fn full_pathname(&self, path: &[u8]) -> Result<(Vec<u8>, bool)> {
        self.orig.full_pathname(path)
    }

    fn randomness(&self, buf: &mut [u8]) -> usize {
        self.orig.randomness(buf)
    }

    fn sleep(&self, micros: i32) -> i32 {
        self.orig.sleep(micros)
    }

    fn current_time_i64(&self) -> Result<i64> {
        self.orig.current_time_i64()
    }

    fn get_last_error(&self) -> i32 {
        self.orig.get_last_error()
    }
}

/// `crashEnableCmd`
fn enable_locked(s: &mut State, enable: bool, default: bool) {
    if enable == s.vfs.is_some() {
        return;
    }
    if enable {
        crate::initialize();
        let Some(orig) = sqlite3::os::vfs_find(None) else {
            return;
        };
        let v: Arc<dyn Vfs> = Arc::new(CrashVfs { orig });
        sqlite3::os::vfs_register(Arc::clone(&v), default);
        s.vfs = Some(v);
    } else if let Some(v) = s.vfs.take() {
        sqlite3::os::vfs_unregister(&v);
    }
}

/// `sqlite3_crash_enable ENABLE ?DEFAULT?`
pub fn enable(enable: bool, default: bool) {
    enable_locked(&mut st(), enable, default);
}

/// `sqlite3_crashparams`: -1 leaves the characteristics or sector size
/// as they are.  False if the name is too long.
pub fn params(devchar: i32, sector_size: i32, delay: i32, file: &[u8]) -> bool {
    if file.len() >= 500 {
        return false;
    }
    let mut s = st();
    if devchar >= 0 {
        s.g.devchar = devchar as u32;
    }
    if sector_size >= 0 {
        s.g.sector_size = sector_size;
    }
    s.g.crash = delay;
    s.g.crash_file = file.to_vec();
    true
}

/// `sqlite3_crash_now`
pub fn crash_now() {
    let _ = write_list_sync(&mut st(), None, true);
}

/// The child's life (the "crashchild" request): 1, it starts; 0, it exits
/// (1 if it crashed, 2 if it aborted); 2, it is gone, its connections
/// closed.
pub fn child(op: i64) -> i64 {
    let mut s = st();
    match op {
        1 => {
            let reg = s.vfs.is_some();
            let dflt = reg
                && match (sqlite3::os::vfs_find(None), &s.vfs) {
                    (Some(d), Some(v)) => Arc::ptr_eq(&d, v),
                    _ => false,
                };
            let g = std::mem::replace(&mut s.g, Global::new());
            s.parent = Some((g, reg, dflt));
            if let Some(v) = s.vfs.take() {
                sqlite3::os::vfs_unregister(&v);
            }
            s.dead = false;
            s.abort = false;
            s.stop = false;
            0
        }
        0 => {
            let crashed = match (s.dead, s.abort) {
                (false, _) => 0,
                (true, false) => 1,
                (true, true) => 2,
            };
            s.dead = true;
            s.abort = false;
            s.stop = false;
            crashed
        }
        _ => {
            s.g.list.clear();
            s.dead = false;
            s.abort = false;
            s.stop = false;
            if let Some(v) = s.vfs.take() {
                sqlite3::os::vfs_unregister(&v);
            }
            if let Some((g, reg, dflt)) = s.parent.take() {
                s.g = g;
                if reg {
                    enable_locked(&mut s, true, dflt);
                }
            }
            0
        }
    }
}

/// Back to no crash VFS (between replayed logs).
pub fn reset() {
    let mut s = st();
    if let Some(v) = s.vfs.take() {
        sqlite3::os::vfs_unregister(&v);
    }
    s.g = Global::new();
    s.dead = false;
    s.abort = false;
    s.stop = false;
    s.parent = None;
}

/// The child is dead: nothing more reaches the disk.
pub fn dead() -> bool {
    st().dead
}

/// The writecrash VFS's `abort()`.
pub fn abort() {
    let mut s = st();
    s.dead = true;
    s.abort = true;
    s.stop = true;
}

/// A crashed child's request gets the reply "dead".
pub fn stopped() -> bool {
    st().stop
}
