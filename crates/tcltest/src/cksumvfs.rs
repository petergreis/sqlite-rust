//! The checksum VFS (`ext/misc/cksumvfs.c`): a shim over the default VFS
//! that keeps an 8-byte checksum in the reserved bytes at the end of each
//! page of a database whose header reserves 8 bytes, and checks it on
//! every read; and its `verify_checksum(PAGE)` SQL function, installed as
//! an auto-extension.

use std::sync::{Arc, Mutex};

use sqlite3::connection::Connection;
use sqlite3::error::{ErrorCode, Result};
use sqlite3::os::{
    AccessCheck, FileControl, FileName, IoCap, LockLevel, OpenFlags, ShmLockOp, ShmMapped,
    SyncFlags, Vfs, VfsFile,
};
use sqlite3::vdbe::func::{FuncContext, FuncImpl};
use sqlite3::vdbe::Mem;

/// The registered VFS, if any.
static VFS: Mutex<Option<Arc<dyn Vfs>>> = Mutex::new(None);

fn registered() -> std::sync::MutexGuard<'static, Option<Arc<dyn Vfs>>> {
    VFS.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// `cksmCompute`: the checksum of `a` (a multiple of 8 bytes).
fn compute(a: &[u8]) -> [u8; 8] {
    let (mut s1, mut s2) = (0u32, 0u32);
    for w in a.chunks_exact(8) {
        let x0 = u32::from_le_bytes([w[0], w[1], w[2], w[3]]);
        let x1 = u32::from_le_bytes([w[4], w[5], w[6], w[7]]);
        s1 = s1.wrapping_add(x0).wrapping_add(s2);
        s2 = s2.wrapping_add(x1).wrapping_add(s1);
    }
    let mut out = [0u8; 8];
    out[..4].copy_from_slice(&s1.to_le_bytes());
    out[4..].copy_from_slice(&s2.to_le_bytes());
    out
}

/// A database header (the first page, or enough of it)?
fn is_header(d: &[u8], offset: i64) -> bool {
    offset == 0 && d.len() >= 100 && (d.starts_with(b"SQLite format 3\0") || d.starts_with(b"ZV-"))
}

/// `CksmFile`
struct CksmFile {
    orig: Box<dyn VfsFile>,
    name: Vec<u8>,
    compute: bool,
    verify: bool,
}

impl CksmFile {
    /// `cksmSetFlags`
    fn set_flags(&mut self, has_correct_reserve: bool) {
        if has_correct_reserve != self.compute {
            self.compute = has_correct_reserve;
            self.verify = has_correct_reserve;
        }
    }
}

impl VfsFile for CksmFile {
    /// `cksmRead`
    fn read(&mut self, buf: &mut [u8], offset: i64) -> Result<()> {
        self.orig.read(buf, offset)?;
        if is_header(buf, offset) {
            self.set_flags(buf[20] == 8);
        }
        let n = buf.len();
        if n >= 512 && n.is_power_of_two() && self.verify && compute(&buf[..n - 8]) != buf[n - 8..]
        {
            let msg = format!(
                "checksum fault offset {offset} of \"{}\"",
                String::from_utf8_lossy(&self.name)
            );
            sqlite3::log::log(ErrorCode::IOERR_DATA, msg.as_bytes());
            return Err(ErrorCode::IOERR_DATA);
        }
        Ok(())
    }

    /// `cksmWrite`
    fn write(&mut self, buf: &[u8], offset: i64) -> Result<()> {
        if is_header(buf, offset) {
            self.set_flags(buf[20] == 8);
        }
        let n = buf.len();
        if n >= 512 && self.compute {
            let mut b = buf.to_vec();
            let c = compute(&b[..n - 8]);
            b[n - 8..].copy_from_slice(&c);
            return self.orig.write(&b, offset);
        }
        self.orig.write(buf, offset)
    }

    fn truncate(&mut self, size: i64) -> Result<()> {
        self.orig.truncate(size)
    }

    fn sync(&mut self, flags: SyncFlags) -> Result<()> {
        self.orig.sync(flags)
    }

    fn file_size(&mut self) -> Result<i64> {
        self.orig.file_size()
    }

    fn lock(&mut self, level: LockLevel) -> Result<()> {
        self.orig.lock(level)
    }

    fn unlock(&mut self, level: LockLevel) -> Result<()> {
        self.orig.unlock(level)
    }

    fn check_reserved_lock(&mut self) -> Result<bool> {
        self.orig.check_reserved_lock()
    }

    /// `cksmFileControl`
    fn file_control(&mut self, op: &mut FileControl) -> Result<()> {
        if let FileControl::Pragma {
            name,
            value,
            result,
        } = op
        {
            if name.eq_ignore_ascii_case(b"checksum_verification") {
                if let Some(z) = value.as_deref() {
                    let on = z.first().is_some_and(|c| (b'1'..=b'9').contains(c))
                        || (z.len() >= 6 && z[..6].eq_ignore_ascii_case(b"enable"))
                        || z.eq_ignore_ascii_case(b"yes")
                        || z.eq_ignore_ascii_case(b"on");
                    self.verify = on && self.compute;
                }
                *result = Some(format!("{}", u8::from(self.verify)).into_bytes());
                return Ok(());
            }
            if self.compute && value.is_some() && name.eq_ignore_ascii_case(b"page_size") {
                // No page size changes on a checksummed database.
                return Ok(());
            }
        }
        let r = self.orig.file_control(op);
        if r.is_ok() {
            if let FileControl::VfsName(Some(n)) = op {
                *n = format!("cksm/{n}");
            }
        }
        r
    }

    fn sector_size(&mut self) -> i32 {
        self.orig.sector_size()
    }

    /// `cksmDeviceCharacteristics`: never `SQLITE_IOCAP_SUBPAGE_READ`.
    fn device_characteristics(&mut self) -> IoCap {
        IoCap(self.orig.device_characteristics().0 & !IoCap::SUBPAGE_READ.0)
    }

    fn io_version(&self) -> i32 {
        3
    }

    /// `cksmFetch`: no mapped pages while checksums are computed.
    fn fetch(&mut self, offset: i64, amt: usize) -> Result<Option<Vec<u8>>> {
        if self.compute || self.orig.io_version() <= 2 {
            return Ok(None);
        }
        self.orig.fetch(offset, amt)
    }

    /// `cksmUnfetch`
    fn unfetch(&mut self, offset: i64, page: bool) -> Result<()> {
        if self.compute || self.orig.io_version() <= 2 {
            return Ok(());
        }
        self.orig.unfetch(offset, page)
    }

    fn has_shm(&self) -> bool {
        self.orig.has_shm()
    }

    fn shm_map(&mut self, region: usize, region_size: usize, extend: u8) -> Result<ShmMapped> {
        self.orig.shm_map(region, region_size, extend)
    }

    fn shm_lock(&mut self, offset: usize, n: usize, op: ShmLockOp) -> Result<()> {
        self.orig.shm_lock(offset, n, op)
    }

    fn shm_barrier(&mut self) {
        self.orig.shm_barrier();
    }

    fn shm_unmap(&mut self, delete: bool) -> Result<()> {
        self.orig.shm_unmap(delete)
    }
}

/// `cksm_vfs`
struct CksmVfs {
    orig: Arc<dyn Vfs>,
}

impl Vfs for CksmVfs {
    fn name(&self) -> &str {
        "cksmvfs"
    }

    fn max_pathname(&self) -> usize {
        1024
    }

    /// `cksmOpen`: only main databases are checksummed.
    fn open(
        &self,
        name: Option<&FileName>,
        flags: OpenFlags,
    ) -> Result<(Box<dyn VfsFile>, OpenFlags)> {
        let (f, out) = self.orig.open(name, flags)?;
        if !flags.contains(OpenFlags::MAIN_DB) {
            return Ok((f, out));
        }
        let file = CksmFile {
            orig: f,
            name: name.map(|n| n.path.clone()).unwrap_or_default(),
            compute: false,
            verify: false,
        };
        Ok((Box::new(file), out))
    }

    fn delete(&self, path: &[u8], dir_sync: bool) -> Result<()> {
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

/// `cksmVerifyFunc`: `verify_checksum(PAGE)`.
fn verify_func(ctx: &mut FuncContext<'_>, argv: &mut [Mem]) {
    if argv[0].value_type() == 5 {
        return;
    }
    let data = argv[0].value_blob().map(<[u8]>::to_vec).unwrap_or_default();
    if argv[0].value_type() != 4 {
        return;
    }
    let n = data.len();
    if !(512..=65536).contains(&n) || !n.is_power_of_two() {
        return;
    }
    ctx.result_int(i64::from(compute(&data[..n - 8]) == data[n - 8..]));
}

/// `cksmRegisterFunc`, the auto-extension.
pub fn register_func(db: &mut Connection) {
    // SQLITE_UTF8|SQLITE_INNOCUOUS|SQLITE_DETERMINISTIC
    let _ = db.create_function(
        "verify_checksum",
        1,
        1 | 0x0020_0000 | 0x0000_0800,
        FuncImpl::Scalar(Arc::new(verify_func)),
        false,
    );
}

/// `sqlite3_register_cksumvfs` (`cksmRegisterVfs`): over the default VFS,
/// made the default.  Also whether it was registered now (and so the
/// auto-extension is to be installed).
pub fn register() -> (ErrorCode, bool) {
    let Some(orig) = sqlite3::os::vfs_find(None) else {
        return (ErrorCode::ERROR, false);
    };
    let mut r = registered();
    if sqlite3::os::vfs_find(Some("cksmvfs")).is_some() {
        return (ErrorCode::OK, false);
    }
    let v: Arc<dyn Vfs> = Arc::new(CksmVfs { orig });
    sqlite3::os::vfs_register(Arc::clone(&v), true);
    *r = Some(v);
    (ErrorCode::OK, true)
}

/// `sqlite3_unregister_cksumvfs`: whether it was registered (and so the
/// auto-extension is to be cancelled).
pub fn unregister() -> bool {
    match registered().take() {
        Some(v) => {
            sqlite3::os::vfs_unregister(&v);
            true
        }
        None => false,
    }
}
