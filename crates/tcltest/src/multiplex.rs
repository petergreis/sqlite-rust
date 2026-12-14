//! The multiplex VFS (`test_multiplex.c`): a shim over another VFS that
//! keeps a file in chunks (`test.db`, `test.db001`, `test.db002`, ...) of
//! `chunksize` bytes, and the `multiplex_control()` SQL function that
//! `sqlite3_multiplex_initialize` installs as an auto-extension.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use sqlite3::connection::Connection;
use sqlite3::error::{ErrorCode, Result};
use sqlite3::os::{
    AccessCheck, FileControl, FileName, IoCap, LockLevel, OpenFlags, ShmLockOp, ShmMapped,
    SyncFlags, Vfs, VfsFile,
};
use sqlite3::vdbe::func::FuncImpl;
use sqlite3::vdbe::Mem;

/// `MULTIPLEX_CTRL_ENABLE`
pub const CTRL_ENABLE: i32 = 214_014;
/// `MULTIPLEX_CTRL_SET_CHUNK_SIZE`
pub const CTRL_SET_CHUNK_SIZE: i32 = 214_015;
/// `MULTIPLEX_CTRL_SET_MAX_CHUNKS`
pub const CTRL_SET_MAX_CHUNKS: i32 = 214_016;

const MAX_PAGE_SIZE: u32 = 0x10000;
const DEFAULT_SECTOR_SIZE: i32 = 0x1000;
const MX_CHUNK_NUMBER: usize = 299;
/// `SQLITE_MULTIPLEX_CHUNK_SIZE`
const CHUNK_SIZE: i64 = 2_147_418_112;
/// `sqlite3PendingByte` (the default)
const PENDING_BYTE: u32 = 0x4000_0000;

/// `gMultiplex`: the registered shim and its `isInitialized`, if any.
type Registered = (Arc<dyn Vfs>, Arc<AtomicBool>);
static G: Mutex<Option<Registered>> = Mutex::new(None);

fn g() -> std::sync::MutexGuard<'static, Option<Registered>> {
    G.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// `multiplexFilename`: the name of chunk `i` of `base`.
fn chunk_name(base: &[u8], i: usize) -> Vec<u8> {
    let mut z = base.to_vec();
    if i != 0 && i <= MX_CHUNK_NUMBER {
        z.extend_from_slice(format!("{i:03}").as_bytes());
    }
    z
}

/// `multiplexReal`
#[derive(Default)]
struct Real {
    file: Option<Box<dyn VfsFile>>,
    name: Option<Vec<u8>>,
}

/// `multiplexGroup` and `multiplexConn`.
struct MultiplexFile {
    orig: Arc<dyn Vfs>,
    /// `gMultiplex.isInitialized` (shared with the VFS).
    initialized: Arc<AtomicBool>,
    reals: Vec<Real>,
    name: Option<Vec<u8>>,
    flags: OpenFlags,
    sz_chunk: u32,
    enabled: u8,
    truncate: bool,
    io_version: i32,
}

fn log(rc: ErrorCode, what: &str, name: &[u8]) {
    let msg = format!(
        "multiplexor.{what} failure on {}",
        String::from_utf8_lossy(name)
    );
    sqlite3::log::log(rc, msg.as_bytes());
}

impl MultiplexFile {
    /// `multiplexSubFilename`
    fn sub_filename(&mut self, i: usize) {
        if i >= self.reals.len() {
            self.reals.resize_with(i + 1, Real::default);
        }
        if let Some(n) = &self.name {
            if self.reals[i].name.is_none() {
                self.reals[i].name = Some(chunk_name(n, i));
            }
        }
    }

    /// `multiplexSubOpen`: chunk `i`, opened if need be (created with
    /// `create`).  `None` with `*rc` OK when the chunk does not exist.
    fn sub_open(
        &mut self,
        i: usize,
        rc: &mut ErrorCode,
        out_flags: Option<&mut OpenFlags>,
        create: bool,
    ) -> Option<&mut Box<dyn VfsFile>> {
        self.sub_filename(i);
        *rc = ErrorCode::OK;
        if self.reals[i].file.is_none() {
            let mut flags = self.flags;
            if create {
                flags |= OpenFlags::CREATE;
            } else if i != 0 {
                let z = self.reals[i].name.clone()?;
                match self.orig.access(&z, AccessCheck::Exists) {
                    Ok(true) => {}
                    Ok(false) => return None,
                    Err(e) => {
                        *rc = e;
                        log(e, "xAccess", &z);
                        return None;
                    }
                }
                flags &= !OpenFlags::CREATE;
            }
            let name = self.reals[i].name.clone().map(FileName::new);
            match self.orig.open(name.as_ref(), flags) {
                Ok((f, out)) => {
                    if let Some(o) = out_flags {
                        *o = out;
                    }
                    self.reals[i].file = Some(f);
                }
                Err(e) => {
                    *rc = e;
                    log(e, "xOpen", name.as_ref().map_or(&[][..], |n| &n.path));
                    return None;
                }
            }
        }
        self.reals[i].file.as_mut()
    }

    /// `multiplexSubSize`
    fn sub_size(&mut self, i: usize, rc: &mut ErrorCode) -> i64 {
        if *rc != ErrorCode::OK {
            return 0;
        }
        let mut r = ErrorCode::OK;
        let n = match self.sub_open(i, &mut r, None, false) {
            None => 0,
            Some(f) => match f.file_size() {
                Ok(n) => n,
                Err(e) => {
                    r = e;
                    0
                }
            },
        };
        *rc = r;
        n
    }

    /// `multiplexSubClose`: close chunk `i`, deleting it if `delete`.
    fn sub_close(&mut self, i: usize, delete: bool) {
        let r = std::mem::take(&mut self.reals[i]);
        if r.file.is_some() {
            drop(r.file);
            if delete {
                if let Some(z) = &r.name {
                    let _ = self.orig.delete(z, false);
                }
            }
        }
    }

    /// The first chunk, or `err`.
    fn first(&mut self, err: ErrorCode) -> std::result::Result<&mut Box<dyn VfsFile>, ErrorCode> {
        let mut rc = ErrorCode::OK;
        self.sub_open(0, &mut rc, None, false).ok_or(err)
    }

    fn chunk(&self) -> i64 {
        i64::from(self.sz_chunk)
    }
}

impl VfsFile for MultiplexFile {
    /// `multiplexRead`
    fn read(&mut self, buf: &mut [u8], offset: i64) -> Result<()> {
        if self.enabled == 0 {
            return self.first(ErrorCode::IOERR_READ)?.read(buf, offset);
        }
        let sz = self.chunk();
        let (mut done, mut ofst) = (0usize, offset);
        let mut amt = buf.len() as i64;
        while amt > 0 {
            let i = (ofst / sz) as usize;
            let mut rc = ErrorCode::OK;
            let Some(f) = self.sub_open(i, &mut rc, None, true) else {
                return Err(ErrorCode::IOERR_READ);
            };
            let extra = ((ofst % sz) + amt - sz).max(0);
            amt -= extra;
            let n = amt as usize;
            f.read(&mut buf[done..done + n], ofst % sz)?;
            done += n;
            ofst += amt;
            amt = extra;
        }
        Ok(())
    }

    /// `multiplexWrite`
    fn write(&mut self, buf: &[u8], offset: i64) -> Result<()> {
        if self.enabled == 0 {
            return self.first(ErrorCode::IOERR_WRITE)?.write(buf, offset);
        }
        let sz = self.chunk();
        let (mut done, mut ofst) = (0usize, offset);
        let mut amt = buf.len() as i64;
        let mut rc = Ok(());
        while rc.is_ok() && amt > 0 {
            let i = (ofst / sz) as usize;
            let mut r = ErrorCode::OK;
            match self.sub_open(i, &mut r, None, true) {
                Some(f) => {
                    let extra = ((ofst % sz) + amt - sz).max(0);
                    amt -= extra;
                    let n = amt as usize;
                    rc = f.write(&buf[done..done + n], ofst % sz);
                    done += n;
                    ofst += amt;
                    amt = extra;
                }
                None => rc = Err(r),
            }
        }
        rc
    }

    /// `multiplexTruncate`
    fn truncate(&mut self, size: i64) -> Result<()> {
        if self.enabled == 0 {
            return self.first(ErrorCode::IOERR_TRUNCATE)?.truncate(size);
        }
        let sz = self.chunk();
        let base = (size / sz) as usize;
        let mut rc = ErrorCode::OK;
        let mut i = self.reals.len() as i64 - 1;
        while i > base as i64 && rc == ErrorCode::OK {
            if self.truncate {
                self.sub_close(i as usize, true);
            } else if let Some(f) = self.sub_open(i as usize, &mut rc, None, false) {
                if let Err(e) = f.truncate(0) {
                    rc = e;
                }
            }
            i -= 1;
        }
        if rc == ErrorCode::OK {
            if let Some(f) = self.sub_open(base, &mut rc, None, false) {
                if let Err(e) = f.truncate(size % sz) {
                    rc = e;
                }
            }
        }
        if rc != ErrorCode::OK {
            return Err(ErrorCode::IOERR_TRUNCATE);
        }
        Ok(())
    }

    /// `multiplexSync`
    fn sync(&mut self, flags: SyncFlags) -> Result<()> {
        let mut rc = Ok(());
        for r in &mut self.reals {
            if let Some(f) = r.file.as_mut() {
                if let Err(e) = f.sync(flags) {
                    rc = Err(e);
                }
            }
        }
        rc
    }

    /// `multiplexFileSize`
    fn file_size(&mut self) -> Result<i64> {
        if self.enabled == 0 {
            return self.first(ErrorCode::IOERR_FSTAT)?.file_size();
        }
        let mut size = 0;
        let mut rc = ErrorCode::OK;
        let mut i = 0usize;
        while rc == ErrorCode::OK {
            let sz = self.sub_size(i, &mut rc);
            if sz == 0 {
                break;
            }
            size = i as i64 * self.chunk() + sz;
            i += 1;
        }
        if rc != ErrorCode::OK {
            return Err(rc);
        }
        Ok(size)
    }

    /// `multiplexLock`
    fn lock(&mut self, level: LockLevel) -> Result<()> {
        self.first(ErrorCode::BUSY)?.lock(level)
    }

    /// `multiplexUnlock`
    fn unlock(&mut self, level: LockLevel) -> Result<()> {
        self.first(ErrorCode::IOERR_UNLOCK)?.unlock(level)
    }

    /// `multiplexCheckReservedLock`
    fn check_reserved_lock(&mut self) -> Result<bool> {
        self.first(ErrorCode::IOERR_CHECKRESERVEDLOCK)?
            .check_reserved_lock()
    }

    /// `multiplexFileControl`
    fn file_control(&mut self, op: &mut FileControl) -> Result<()> {
        if !self.initialized.load(Ordering::Relaxed) {
            return Err(ErrorCode::MISUSE);
        }
        match op {
            FileControl::Other {
                op: CTRL_ENABLE,
                arg,
            } => {
                self.enabled = *arg as i32 as u8;
                return Ok(());
            }
            FileControl::Other {
                op: CTRL_SET_CHUNK_SIZE,
                arg,
            } => {
                let sz = *arg as i32 as u32;
                if sz < 1 {
                    return Err(ErrorCode::MISUSE);
                }
                self.sz_chunk = sz.wrapping_add(MAX_PAGE_SIZE - 1) & !(MAX_PAGE_SIZE - 1);
                return Ok(());
            }
            FileControl::Other {
                op: CTRL_SET_MAX_CHUNKS,
                ..
            }
            | FileControl::SizeHint(_)
            | FileControl::ChunkSize(_) => return Ok(()),
            FileControl::Pragma {
                name,
                value,
                result,
            } if name.len() >= 10 && name[..10].eq_ignore_ascii_case(b"multiplex_") => {
                let _ = self.file_size();
                if name.eq_ignore_ascii_case(b"multiplex_truncate") {
                    if let Some(v) = value.as_deref().filter(|v| !v.is_empty()) {
                        if v.eq_ignore_ascii_case(b"on") || v == b"1" {
                            self.truncate = true;
                        } else if v.eq_ignore_ascii_case(b"off") || v == b"0" {
                            self.truncate = false;
                        }
                    }
                    *result = Some(if self.truncate {
                        b"on".to_vec()
                    } else {
                        b"off".to_vec()
                    });
                    return Ok(());
                }
                if name.eq_ignore_ascii_case(b"multiplex_enabled") {
                    *result = Some(format!("{}", u8::from(self.enabled != 0)).into_bytes());
                    return Ok(());
                }
                if name.eq_ignore_ascii_case(b"multiplex_chunksize") && self.enabled != 0 {
                    *result = Some(format!("{}", self.sz_chunk).into_bytes());
                    return Ok(());
                }
                if name.eq_ignore_ascii_case(b"multiplex_filecount") {
                    let n = self.reals.iter().filter(|r| r.file.is_some()).count();
                    *result = Some(format!("{n}").into_bytes());
                    return Ok(());
                }
            }
            _ => {}
        }
        let mut rc = ErrorCode::OK;
        let Some(f) = self.sub_open(0, &mut rc, None, false) else {
            return Err(if rc == ErrorCode::OK {
                ErrorCode::ERROR
            } else {
                rc
            });
        };
        let r = f.file_control(op);
        if r.is_ok() {
            if let FileControl::VfsName(Some(n)) = op {
                *n = format!("multiplex/{n}");
            }
        }
        r
    }

    /// `multiplexSectorSize`
    fn sector_size(&mut self) -> i32 {
        match self.first(ErrorCode::OK) {
            Ok(f) => f.sector_size(),
            Err(_) => DEFAULT_SECTOR_SIZE,
        }
    }

    /// `multiplexDeviceCharacteristics`
    fn device_characteristics(&mut self) -> IoCap {
        match self.first(ErrorCode::OK) {
            Ok(f) => f.device_characteristics(),
            Err(_) => IoCap(0),
        }
    }

    fn io_version(&self) -> i32 {
        self.io_version
    }

    fn has_shm(&self) -> bool {
        self.io_version >= 2
            && self
                .reals
                .first()
                .and_then(|r| r.file.as_ref())
                .is_some_and(|f| f.has_shm())
    }

    /// `multiplexShmMap`
    fn shm_map(&mut self, region: usize, region_size: usize, extend: u8) -> Result<ShmMapped> {
        self.first(ErrorCode::IOERR)?
            .shm_map(region, region_size, extend)
    }

    /// `multiplexShmLock`
    fn shm_lock(&mut self, offset: usize, n: usize, op: ShmLockOp) -> Result<()> {
        self.first(ErrorCode::BUSY)?.shm_lock(offset, n, op)
    }

    /// `multiplexShmBarrier`
    fn shm_barrier(&mut self) {
        if let Ok(f) = self.first(ErrorCode::OK) {
            f.shm_barrier();
        }
    }

    /// `multiplexShmUnmap`
    fn shm_unmap(&mut self, delete: bool) -> Result<()> {
        match self.first(ErrorCode::OK) {
            Ok(f) => f.shm_unmap(delete),
            Err(_) => Ok(()),
        }
    }
}

/// `gMultiplex.sThisVfs`
struct MultiplexVfs {
    orig: Arc<dyn Vfs>,
    initialized: Arc<AtomicBool>,
}

impl Vfs for MultiplexVfs {
    fn name(&self) -> &str {
        "multiplex"
    }

    fn max_pathname(&self) -> usize {
        self.orig.max_pathname()
    }

    /// `multiplexOpen`
    fn open(
        &self,
        name: Option<&FileName>,
        flags: OpenFlags,
    ) -> Result<(Box<dyn VfsFile>, OpenFlags)> {
        let uri = if flags.contains(OpenFlags::URI) {
            name
        } else {
            None
        };
        let truncate = match uri {
            Some(u) => u.uri_boolean(b"truncate", !flags.contains(OpenFlags::MAIN_DB)),
            None => !flags.contains(OpenFlags::MAIN_DB),
        };
        let chunk = uri.map_or(CHUNK_SIZE, |u| u.uri_int64(b"chunksize", CHUNK_SIZE));
        let mut sz_chunk = (chunk as i32 as u32).wrapping_add(0xffff) & !0xffff;
        // Keep the pending byte out of the last 64 KiB of a chunk.
        while sz_chunk != 0 && PENDING_BYTE % sz_chunk >= sz_chunk.wrapping_sub(65536) {
            sz_chunk = sz_chunk.wrapping_add(65536);
        }
        let mut g = MultiplexFile {
            orig: Arc::clone(&self.orig),
            initialized: Arc::clone(&self.initialized),
            reals: Vec::new(),
            name: name.map(|n| n.path.clone()),
            flags: flags & !OpenFlags::URI,
            sz_chunk,
            enabled: 0xff,
            truncate,
            io_version: 2,
        };
        g.sub_filename(1);
        let mut rc = ErrorCode::OK;
        let mut out = flags;
        let size = match g.sub_open(0, &mut rc, Some(&mut out), false) {
            None => {
                return Err(if rc == ErrorCode::OK {
                    ErrorCode::CANTOPEN
                } else {
                    rc
                });
            }
            Some(f) => f.file_size(),
        };
        let sz64 = size?;
        if name.is_some() {
            if flags.contains(OpenFlags::SUPER_JOURNAL) {
                g.enabled = 0;
            } else if sz64 == 0 {
                if flags.contains(OpenFlags::MAIN_JOURNAL) {
                    // An empty first chunk: delete the old overflow files.
                    let mut i = 1;
                    loop {
                        let z = g.reals[i].name.clone().unwrap_or_default();
                        let exists = self.orig.access(&z, AccessCheck::Exists)?;
                        if !exists {
                            break;
                        }
                        self.orig.delete(&z, false)?;
                        i += 1;
                        g.sub_filename(i);
                    }
                }
            } else {
                let z = g.reals[1].name.clone().unwrap_or_default();
                let mut rc = match self.orig.access(&z, AccessCheck::Exists) {
                    Ok(_) => ErrorCode::OK,
                    Err(e) => e,
                };
                let exists = g.sub_size(1, &mut rc) > 0;
                if rc != ErrorCode::OK {
                    return Err(rc);
                }
                if exists && sz64 == sz64 & 0xffff_0000 && sz64 > 0 && sz64 != i64::from(g.sz_chunk)
                {
                    g.sz_chunk = sz64 as i32 as u32;
                } else if !exists && sz64 > i64::from(g.sz_chunk) {
                    g.enabled = 0;
                }
            }
        }
        g.io_version = if g.reals[0].file.as_ref().map_or(3, |f| f.io_version()) == 1 {
            1
        } else {
            2
        };
        Ok((Box::new(g), out))
    }

    /// `multiplexDelete`: the file, then its chunks from the last.
    fn delete(&self, path: &[u8], dir_sync: bool) -> Result<()> {
        self.orig.delete(path, dir_sync)?;
        for _ in 0..2 {
            // (Journal and WAL chunks: the same names without 8.3 names.)
            let mut i = 0;
            loop {
                i += 1;
                if !self
                    .orig
                    .access(&chunk_name(path, i), AccessCheck::Exists)?
                {
                    break;
                }
            }
            while i > 1 {
                i -= 1;
                self.orig.delete(&chunk_name(path, i), dir_sync)?;
            }
        }
        Ok(())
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

/// `sqlite3_multiplex_initialize`
pub fn initialize(orig: Option<&str>, make_default: bool) -> ErrorCode {
    let mut g = g();
    if g.is_some() {
        return ErrorCode::MISUSE;
    }
    let Some(orig) = sqlite3::os::vfs_find(orig) else {
        return ErrorCode::ERROR;
    };
    let initialized = Arc::new(AtomicBool::new(true));
    let v: Arc<dyn Vfs> = Arc::new(MultiplexVfs {
        orig,
        initialized: Arc::clone(&initialized),
    });
    sqlite3::os::vfs_register(Arc::clone(&v), make_default);
    *g = Some((v, initialized));
    ErrorCode::OK
}

/// `sqlite3_multiplex_shutdown`
pub fn shutdown() -> ErrorCode {
    let mut g = g();
    let Some((v, initialized)) = g.take() else {
        return ErrorCode::MISUSE;
    };
    sqlite3::os::vfs_unregister(&v);
    // (Files still open see the shim shut down.)
    initialized.store(false, Ordering::Relaxed);
    ErrorCode::OK
}

/// `multiplexControlFunc`: `multiplex_control(OP, VALUE)`.
fn control(db: &mut Connection, argv: &mut [Mem]) -> sqlite3::vdbe::func::ConnFnResult {
    let op = match argv[0].int_value() as i32 {
        1 => CTRL_ENABLE,
        2 => CTRL_SET_CHUNK_SIZE,
        3 => CTRL_SET_MAX_CHUNKS,
        _ => {
            let rc = ErrorCode::NOTFOUND;
            return Err((rc, rc.errstr().as_bytes().to_vec()));
        }
    };
    let val = argv[1].int_value() as i32;
    let mut fc = FileControl::Other {
        op,
        arg: i64::from(val),
    };
    let rc = db.file_control(None, &mut fc);
    if rc == ErrorCode::OK {
        // sqlite3_result_error_code(ctx, SQLITE_OK): the text, no error.
        Ok(Mem::from_text(
            b"not an error",
            sqlite3::utf::Encoding::Utf8,
        ))
    } else {
        Err((rc, rc.errstr().as_bytes().to_vec()))
    }
}

/// `multiplexFuncInit`, the auto-extension.
pub fn register(db: &mut Connection) {
    // (SQLITE_ANY)
    let _ = db.create_connection_function_flags(
        "multiplex_control",
        2,
        5,
        FuncImpl::Connection(Arc::new(control)),
    );
}
