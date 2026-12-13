//! The "devsym" VFS of testfixture (`src/test_devsym.c`, set up by
//! `sqlite3_simulate_device` of `src/test6.c`): the default VFS of the
//! moment it is first asked for, with the sector size and device
//! characteristics the test chooses.  The twin of `tools/tcltest/devsym.c`.

use std::sync::{Arc, Mutex};

use sqlite3::error::ErrorCode;
use sqlite3::os::{
    AccessCheck, FileControl, FileName, IoCap, LockLevel, OpenFlags, ShmLockOp, ShmMapped,
    SyncFlags, Vfs, VfsFile,
};

type Result<T> = std::result::Result<T, ErrorCode>;

/// `DEVSYM_MAX_PATHNAME`
const MAX_PATHNAME: usize = 512;

/// `struct DevsymGlobal`: the VFS wrapped, the device characteristics and
/// the sector size.
type Global = (Option<Arc<dyn Vfs>>, u32, i32);
static G: Mutex<Global> = Mutex::new((None, 0, 512));

/// The registered devsym VFS.
static REGISTERED: Mutex<Option<Arc<dyn Vfs>>> = Mutex::new(None);

fn real() -> Result<Arc<dyn Vfs>> {
    G.lock()
        .unwrap_or_else(|e| e.into_inner())
        .0
        .clone()
        .ok_or(ErrorCode::ERROR)
}

/// `devsym_register`: register "devsym" (once, wrapping the default VFS
/// of the moment) and set the device characteristics and sector size
/// (-1: 0 and 512).
pub(crate) fn register(dc: i32, sector: i32) {
    let mut g = G.lock().unwrap_or_else(|e| e.into_inner());
    if g.0.is_none() {
        g.0 = sqlite3::os::vfs_find(None);
        let v: Arc<dyn Vfs> = Arc::new(Devsym);
        sqlite3::os::vfs_register(v.clone(), false);
        *REGISTERED.lock().unwrap_or_else(|e| e.into_inner()) = Some(v);
    }
    g.1 = if dc >= 0 { dc as u32 } else { 0 };
    g.2 = if sector >= 0 { sector } else { 512 };
}

/// Forget it all (a new server process).
pub(crate) fn reset() {
    if let Some(v) = REGISTERED.lock().unwrap_or_else(|e| e.into_inner()).take() {
        sqlite3::os::vfs_unregister(&v);
    }
    *G.lock().unwrap_or_else(|e| e.into_inner()) = (None, 0, 512);
}

/// `devsym_vfs`
struct Devsym;

/// `devsym_file`
struct DevsymFile(Box<dyn VfsFile>);

impl Vfs for Devsym {
    fn name(&self) -> &str {
        "devsym"
    }
    fn max_pathname(&self) -> usize {
        MAX_PATHNAME
    }
    fn open(
        &self,
        name: Option<&FileName>,
        flags: OpenFlags,
    ) -> Result<(Box<dyn VfsFile>, OpenFlags)> {
        let (f, out) = real()?.open(name, flags)?;
        Ok((Box::new(DevsymFile(f)), out))
    }
    fn delete(&self, path: &[u8], dir_sync: bool) -> Result<()> {
        real()?.delete(path, dir_sync)
    }
    fn access(&self, path: &[u8], check: AccessCheck) -> Result<bool> {
        real()?.access(path, check)
    }
    fn full_pathname(&self, path: &[u8]) -> Result<(Vec<u8>, bool)> {
        real()?.full_pathname(path)
    }
    fn randomness(&self, buf: &mut [u8]) -> usize {
        real().map_or(0, |v| v.randomness(buf))
    }
    fn sleep(&self, micros: i32) -> i32 {
        real().map_or(0, |v| v.sleep(micros))
    }
    fn current_time_i64(&self) -> Result<i64> {
        real()?.current_time_i64()
    }
}

impl VfsFile for DevsymFile {
    fn read(&mut self, buf: &mut [u8], offset: i64) -> Result<()> {
        self.0.read(buf, offset)
    }
    fn write(&mut self, buf: &[u8], offset: i64) -> Result<()> {
        self.0.write(buf, offset)
    }
    fn truncate(&mut self, size: i64) -> Result<()> {
        self.0.truncate(size)
    }
    fn sync(&mut self, flags: SyncFlags) -> Result<()> {
        self.0.sync(flags)
    }
    fn file_size(&mut self) -> Result<i64> {
        self.0.file_size()
    }
    fn lock(&mut self, level: LockLevel) -> Result<()> {
        self.0.lock(level)
    }
    fn unlock(&mut self, level: LockLevel) -> Result<()> {
        self.0.unlock(level)
    }
    fn check_reserved_lock(&mut self) -> Result<bool> {
        self.0.check_reserved_lock()
    }
    fn file_control(&mut self, op: &mut FileControl) -> Result<()> {
        self.0.file_control(op)
    }
    fn sector_size(&mut self) -> i32 {
        G.lock().unwrap_or_else(|e| e.into_inner()).2
    }
    fn device_characteristics(&mut self) -> IoCap {
        IoCap(G.lock().unwrap_or_else(|e| e.into_inner()).1)
    }
    /// (`devsym_io_methods` is version 2: no memory mapping.)
    fn io_version(&self) -> i32 {
        2
    }
    fn has_shm(&self) -> bool {
        self.0.has_shm()
    }
    fn shm_map(&mut self, region: usize, region_size: usize, extend: u8) -> Result<ShmMapped> {
        self.0.shm_map(region, region_size, extend)
    }
    fn shm_lock(&mut self, offset: usize, n: usize, op: ShmLockOp) -> Result<()> {
        self.0.shm_lock(offset, n, op)
    }
    fn shm_barrier(&mut self) {
        self.0.shm_barrier();
    }
    fn shm_unmap(&mut self, delete: bool) -> Result<()> {
        self.0.shm_unmap(delete)
    }
}
