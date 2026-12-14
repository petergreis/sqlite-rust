//! `testvfs` (`src/test_vfs.c`) on the port, the twin of
//! `tools/tcltest/tvfs.c`: a VFS that passes I/O to the VFS that was the
//! default when it was made, keeps its own shared memory, injects faults,
//! and calls the TCL script (on the harness side) for the methods in its
//! filter, with "vfs NAME METHOD ARG..." frames.

use std::sync::{Arc, Mutex, MutexGuard};

use sqlite3::error::ErrorCode;
use sqlite3::os::{
    self, AccessCheck, FileControl, FileName, IoCap, LockLevel, OpenFlags, ShmLockOp, ShmMapped,
    ShmRegion, SyncFlags, Vfs, VfsFile,
};

type Result<T> = std::result::Result<T, ErrorCode>;

const SHMOPEN: u32 = 0x1;
const SHMLOCK: u32 = 0x10;
const SHMMAP: u32 = 0x20;
const SHMBARRIER: u32 = 0x40;
const SHMCLOSE: u32 = 0x80;
const OPEN: u32 = 0x100;
const SYNC: u32 = 0x200;
const DELETE: u32 = 0x400;
const CLOSE: u32 = 0x800;
const WRITE: u32 = 0x1000;
const TRUNCATE: u32 = 0x2000;
const ACCESS: u32 = 0x4000;
const FULLPATHNAME: u32 = 0x8000;
const READ: u32 = 0x10000;
const UNLOCK: u32 = 0x20000;
const LOCK: u32 = 0x40000;
const CKLOCK: u32 = 0x80000;
const FCNTL: u32 = 0x100000;
const SLEEP: u32 = 0x200000;
const ALL: u32 = 0x3F_FFFF;
const MAX_PAGES: usize = 1024;

/// `TestFaultInject`
#[derive(Default)]
struct Fault {
    cnt: i32,
    /// 0 none, 1 transient, 2 persistent.
    kind: u8,
    n_fail: i32,
}

impl Fault {
    /// `tvfsInjectFault`
    fn inject(&mut self) -> bool {
        if self.kind != 0 && std::env::var_os("TVFS_TRACE").is_some() {
            eprintln!("TVFS inject cnt={}", self.cnt);
        }
        if self.kind != 0 {
            self.cnt -= 1;
            if self.cnt == 0 || (self.cnt < 0 && self.kind == 2) {
                self.n_fail += 1;
                return true;
            }
        }
        false
    }
}

/// `TestvfsBuffer`: the shared memory of one file.
struct Buffer {
    file: Vec<u8>,
    pgsz: usize,
    pages: Vec<ShmRegion>,
    /// The connected files, newest first (`pFile` list): id and locks
    /// (exclusive, shared).
    fds: Vec<(u64, u32, u32)>,
}

/// The state shared by the VFS and its files (`Testvfs`).
struct State {
    has_script: bool,
    mask: u32,
    ioerr: Fault,
    full: Fault,
    cantopen: Fault,
    devchar: i32,
    sectorsize: i32,
    buffers: Vec<Buffer>,
    next_fd: u64,
}

/// A test VFS (`testvfs NAME`).
pub struct TestVfs {
    name: String,
    parent: Arc<dyn Vfs>,
    st: Arc<Mutex<State>>,
    noshm: bool,
    fullshm: bool,
    iversion: i32,
    mxpathname: usize,
}

fn lock(st: &Mutex<State>) -> MutexGuard<'_, State> {
    st.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Run the script: "vfs NAME METHOD ARG...", returning its result.
fn exec(name: &str, method: &str, args: &[&[u8]]) -> Vec<u8> {
    let mut f = vec![
        b"vfs".to_vec(),
        name.as_bytes().to_vec(),
        method.as_bytes().to_vec(),
    ];
    f.extend(args.iter().map(|a| a.to_vec()));
    let r = crate::call_back(f);
    match r {
        Some(r) if r.first().map(Vec::as_slice) == Some(b"ret") && r.len() > 1 => {
            r[1].get(1..).unwrap_or_default().to_vec()
        }
        _ => Vec::new(),
    }
}

/// `tvfsResultCode`
fn result_code(z: &[u8]) -> Option<i32> {
    Some(match z {
        b"SQLITE_OK" => 0,
        b"SQLITE_ERROR" => 1,
        b"SQLITE_IOERR" => 10,
        b"SQLITE_LOCKED" => 6,
        b"SQLITE_BUSY" => 5,
        b"SQLITE_READONLY" => 8,
        b"SQLITE_READONLY_CANTINIT" => 8 | (5 << 8),
        b"SQLITE_NOTFOUND" => 12,
        b"SQLITE_OMIT" => -1,
        _ => return None,
    })
}

fn rc_result(rc: i32) -> Result<()> {
    if rc == 0 {
        Ok(())
    } else {
        Err(ErrorCode(rc))
    }
}

/// A word of a TCL list (as `Tcl_ListObj` prints the plain words the URI
/// parameters are), appended to `out`.
fn list_append(out: &mut Vec<u8>, w: &[u8]) {
    let brace = w.is_empty() || w.iter().any(|c| b" \t\n\r{}[]$\"\\;".contains(c));
    if !out.is_empty() {
        out.push(b' ');
    }
    if brace {
        out.push(b'{');
    }
    out.extend_from_slice(w);
    if brace {
        out.push(b'}');
    }
}

impl TestVfs {
    /// `testvfs NAME ...`: register a new test VFS over the current default.
    pub fn create(
        name: &str,
        noshm: bool,
        fullshm: bool,
        default: bool,
        iversion: i32,
        mxpathname: i32,
    ) -> (Arc<TestVfs>, Arc<dyn Vfs>) {
        let parent = os::vfs_find(None).expect("a default VFS");
        let mut mx = parent.max_pathname();
        if mxpathname >= 0 && (mxpathname as usize) < mx {
            mx = mxpathname as usize;
        }
        let t = Arc::new(TestVfs {
            name: name.to_string(),
            parent,
            st: Arc::new(Mutex::new(State {
                has_script: false,
                mask: ALL,
                ioerr: Fault::default(),
                full: Fault::default(),
                cantopen: Fault::default(),
                devchar: -1,
                sectorsize: -1,
                buffers: Vec::new(),
                next_fd: 1,
            })),
            noshm,
            fullshm,
            iversion,
            mxpathname: mx,
        });
        let v: Arc<dyn Vfs> = t.clone();
        os::vfs_register(v.clone(), default);
        (t, v)
    }

    /// Does the script run for `m`?
    fn script(&self, m: u32) -> bool {
        let st = lock(&self.st);
        st.has_script && st.mask & m != 0
    }
}

/// The requests "tvfs NAME SUB ARGS..." (see `tvfs.c`), on `v`.
pub fn request(v: &TestVfs, f: &[Vec<u8>]) -> Vec<Vec<u8>> {
    let arg = |i: usize| f.get(i).cloned().unwrap_or_default();
    let num = |i: usize| -> i64 { String::from_utf8_lossy(&arg(i)).trim().parse().unwrap_or(0) };
    let ok = |x: Vec<u8>| vec![b"ok".to_vec(), x];
    let err = |m: String| vec![b"err".to_vec(), b"1".to_vec(), m.into_bytes()];
    let int = |x: i64| x.to_string().into_bytes();
    let mut st = lock(&v.st);
    match &arg(2)[..] {
        b"script" => {
            st.has_script = num(3) != 0;
            ok(Vec::new())
        }
        b"filter" => {
            st.mask = num(3) as u32;
            ok(Vec::new())
        }
        s @ (b"ioerr" | b"fullerr" | b"cantopenerr") => {
            let t = match s {
                b"ioerr" => &mut st.ioerr,
                b"fullerr" => &mut st.full,
                _ => &mut st.cantopen,
            };
            let ret = t.n_fail;
            *t = Fault::default();
            if f.len() > 4 {
                t.kind = if num(4) != 0 { 2 } else { 1 };
                t.cnt = num(3) as i32;
            }
            ok(int(i64::from(ret)))
        }
        b"devchar" => {
            if f.len() > 3 {
                st.devchar = num(3) as i32;
            }
            ok(int(i64::from(st.devchar)))
        }
        b"sectorsize" => {
            if f.len() > 3 {
                st.sectorsize = num(3) as i32;
            }
            ok(int(i64::from(st.sectorsize)))
        }
        b"shm" => {
            let file = arg(3);
            let Ok((full, _)) = v.parent.full_pathname(&file) else {
                return err(format!(
                    "failed to get full path: {}",
                    String::from_utf8_lossy(&file)
                ));
            };
            let Some(b) = st.buffers.iter_mut().find(|b| b.file == full) else {
                return err(format!("no such file: {}", String::from_utf8_lossy(&file)));
            };
            if f.len() > 4 {
                let a = arg(4);
                let pgsz = if b.pgsz == 0 { 65536 } else { b.pgsz };
                let mut i = 0;
                while i * pgsz < a.len() {
                    alloc_page(b, i, pgsz);
                    let n = (a.len() - i * pgsz).min(pgsz);
                    b.pages[i].write_bytes(0, &a[i * pgsz..i * pgsz + n]);
                    i += 1;
                }
            }
            let pgsz = if b.pgsz == 0 { 65536 } else { b.pgsz };
            let mut out = vec![0u8; b.pages.len() * pgsz];
            for (i, p) in b.pages.iter().enumerate() {
                p.read_bytes(0, &mut out[i * pgsz..(i + 1) * pgsz]);
            }
            ok(out)
        }
        _ => err("unknown testvfs subcommand".into()),
    }
}

/// `tvfsAllocPage`
fn alloc_page(b: &mut Buffer, i: usize, pgsz: usize) {
    if i >= b.pages.len() && i < MAX_PAGES {
        // (C allocates pages as they are written; reading stops at the
        // first missing one, so they are kept in order.)
        while b.pages.len() <= i {
            b.pages.push(ShmRegion::heap(pgsz));
        }
        b.pgsz = pgsz;
    }
}

impl Vfs for TestVfs {
    fn name(&self) -> &str {
        &self.name
    }

    fn max_pathname(&self) -> usize {
        self.mxpathname
    }

    fn open(
        &self,
        name: Option<&FileName>,
        flags: OpenFlags,
    ) -> Result<(Box<dyn VfsFile>, OpenFlags)> {
        let path = name.map(|n| n.path.clone()).unwrap_or_default();
        let mut id: Option<Vec<u8>> = None;
        if self.script(OPEN) {
            let mut list = Vec::new();
            if flags.0 & OpenFlags::MAIN_DB.0 != 0 {
                for (k, v) in name.map(|n| n.params.as_slice()).unwrap_or_default() {
                    list_append(&mut list, k);
                    list_append(&mut list, v);
                }
            }
            let r = exec(&self.name, "xOpen", &[&path, &list]);
            match result_code(&r) {
                Some(rc) if rc != 0 => return Err(ErrorCode(rc)),
                Some(_) => {}
                None => id = Some(r),
            }
        }
        if std::env::var_os("TVFS_TRACE").is_some() {
            eprintln!(
                "TVFS xOpen {} {:x}",
                String::from_utf8_lossy(&path),
                flags.0
            );
        }
        {
            let mut st = lock(&self.st);
            if st.mask & OPEN != 0 && st.ioerr.inject() {
                return Err(ErrorCode::IOERR);
            }
            if st.cantopen.inject() {
                return Err(ErrorCode::CANTOPEN);
            }
            if st.full.inject() {
                return Err(ErrorCode::FULL);
            }
        }
        let (real, out) = self.parent.open(name, flags)?;
        let fd = {
            let mut st = lock(&self.st);
            st.next_fd += 1;
            st.next_fd
        };
        Ok((
            Box::new(TvfsFile {
                vfs: self.name.clone(),
                st: self.st.clone(),
                real,
                file: path,
                id: id.unwrap_or_else(|| b"anon".to_vec()),
                fd,
                shm: false,
                shm_ok: self.iversion > 1 && !self.noshm,
                fullshm: self.fullshm,
                iversion: self.iversion,
            }),
            out,
        ))
    }

    fn delete(&self, path: &[u8], dir_sync: bool) -> Result<()> {
        if self.script(DELETE) {
            let r = exec(
                &self.name,
                "xDelete",
                &[path, if dir_sync { b"1" } else { b"0" }],
            );
            if let Some(rc) = result_code(&r) {
                rc_result(rc)?;
            }
        }
        self.parent.delete(path, dir_sync)
    }

    fn access(&self, path: &[u8], check: AccessCheck) -> Result<bool> {
        if self.script(ACCESS) {
            let a: &[u8] = match check {
                AccessCheck::Exists => b"SQLITE_ACCESS_EXISTS",
                AccessCheck::ReadWrite => b"SQLITE_ACCESS_READWRITE",
                AccessCheck::Read => b"SQLITE_ACCESS_READ",
            };
            let r = exec(&self.name, "xAccess", &[path, a]);
            match result_code(&r) {
                Some(rc) if rc != 0 => return Err(ErrorCode(rc)),
                Some(_) => {}
                None => {
                    // Tcl_GetBooleanFromObj
                    let z = String::from_utf8_lossy(&r).to_ascii_lowercase();
                    match z.as_str() {
                        "1" | "true" | "yes" | "on" => return Ok(true),
                        "0" | "false" | "no" | "off" => return Ok(false),
                        _ if !z.is_empty() && z.bytes().all(|c| c.is_ascii_digit()) => {
                            return Ok(z.bytes().any(|c| c != b'0'));
                        }
                        _ => {}
                    }
                }
            }
        }
        self.parent.access(path, check)
    }

    fn full_pathname(&self, path: &[u8]) -> Result<(Vec<u8>, bool)> {
        if self.script(FULLPATHNAME) {
            let r = exec(&self.name, "xFullPathname", &[path]);
            if let Some(rc) = result_code(&r) {
                rc_result(rc)?;
            }
        }
        self.parent.full_pathname(path)
    }

    fn randomness(&self, buf: &mut [u8]) -> usize {
        self.parent.randomness(buf)
    }

    fn sleep(&self, micros: i32) -> i32 {
        if self.script(SLEEP) {
            exec(&self.name, "xSleep", &[micros.to_string().as_bytes()]);
        }
        self.parent.sleep(micros)
    }

    fn current_time_i64(&self) -> Result<i64> {
        self.parent.current_time_i64()
    }
}

/// `TestvfsFd`
struct TvfsFile {
    vfs: String,
    st: Arc<Mutex<State>>,
    real: Box<dyn VfsFile>,
    file: Vec<u8>,
    id: Vec<u8>,
    fd: u64,
    /// Connected to a buffer (`pShm`).
    shm: bool,
    shm_ok: bool,
    fullshm: bool,
    iversion: i32,
}

impl TvfsFile {
    fn script(&self, m: u32) -> bool {
        let st = lock(&self.st);
        st.has_script && st.mask & m != 0
    }

    fn exec(&self, method: &str, args: &[&[u8]]) -> Vec<u8> {
        exec(&self.vfs, method, args)
    }

    /// `tvfsShmOpen`
    fn shm_open(&mut self) -> Result<()> {
        if self.script(SHMOPEN) {
            let r = self.exec("xShmOpen", &[&self.file]);
            if let Some(rc) = result_code(&r) {
                rc_result(rc)?;
            }
        }
        let mut st = lock(&self.st);
        if st.mask & SHMOPEN != 0 && st.ioerr.inject() {
            return Err(ErrorCode::IOERR);
        }
        let i = match st.buffers.iter().position(|b| b.file == self.file) {
            Some(i) => i,
            None => {
                st.buffers.insert(
                    0,
                    Buffer {
                        file: self.file.clone(),
                        pgsz: 0,
                        pages: Vec::new(),
                        fds: Vec::new(),
                    },
                );
                0
            }
        };
        st.buffers[i].fds.insert(0, (self.fd, 0, 0));
        self.shm = true;
        Ok(())
    }
}

impl Drop for TvfsFile {
    fn drop(&mut self) {
        if self.script(CLOSE) {
            self.exec("xClose", &[&self.file, &self.id]);
        }
    }
}

impl VfsFile for TvfsFile {
    fn read(&mut self, buf: &mut [u8], offset: i64) -> Result<()> {
        let mut rc = 0;
        if self.script(READ) {
            let r = self.exec("xRead", &[&self.file, &self.id]);
            if let Some(x) = result_code(&r) {
                rc = x;
            }
        }
        {
            let mut st = lock(&self.st);
            if rc == 0 && st.mask & READ != 0 && st.ioerr.inject() {
                rc = 10;
            }
        }
        rc_result(rc)?;
        self.real.read(buf, offset)
    }

    fn write(&mut self, buf: &[u8], offset: i64) -> Result<()> {
        let mut rc = 0;
        if self.script(WRITE) {
            let r = self.exec(
                "xWrite",
                &[
                    &self.file,
                    &self.id,
                    offset.to_string().as_bytes(),
                    buf.len().to_string().as_bytes(),
                ],
            );
            if let Some(x) = result_code(&r) {
                rc = x;
            }
            if rc < 0 {
                return Ok(());
            }
        }
        if std::env::var_os("TVFS_TRACE").is_some() {
            eprintln!(
                "TVFS xWrite {} {offset} {}",
                String::from_utf8_lossy(&self.file),
                buf.len()
            );
        }
        {
            let mut st = lock(&self.st);
            if rc == 0 && st.full.inject() {
                rc = 13;
            }
            if rc == 0 && st.mask & WRITE != 0 && st.ioerr.inject() {
                rc = 10;
            }
        }
        rc_result(rc)?;
        self.real.write(buf, offset)
    }

    fn truncate(&mut self, size: i64) -> Result<()> {
        if self.script(TRUNCATE) {
            let r = self.exec("xTruncate", &[&self.file, &self.id]);
            if let Some(rc) = result_code(&r) {
                rc_result(rc)?;
            }
        }
        self.real.truncate(size)
    }

    fn sync(&mut self, flags: SyncFlags) -> Result<()> {
        let mut rc = 0;
        if self.script(SYNC) {
            let z: &[u8] = match flags.0 {
                0x02 => b"normal",
                0x03 => b"full",
                0x12 => b"normal|dataonly",
                0x13 => b"full|dataonly",
                _ => b"",
            };
            let r = self.exec("xSync", &[&self.file, &self.id, z]);
            if let Some(x) = result_code(&r) {
                rc = x;
            }
        }
        if std::env::var_os("TVFS_TRACE").is_some() {
            eprintln!(
                "TVFS xSync {} {}",
                String::from_utf8_lossy(&self.file),
                flags.0
            );
        }
        if rc == 0 && lock(&self.st).full.inject() {
            rc = 13;
        }
        rc_result(rc)?;
        self.real.sync(flags)
    }

    fn file_size(&mut self) -> Result<i64> {
        self.real.file_size()
    }

    fn lock(&mut self, level: LockLevel) -> Result<()> {
        if self.script(LOCK) {
            self.exec("xLock", &[&self.file, (level as u8).to_string().as_bytes()]);
        }
        {
            let mut st = lock(&self.st);
            if st.mask & LOCK != 0 && st.ioerr.inject() {
                return Err(ErrorCode::IOERR_LOCK);
            }
        }
        self.real.lock(level)
    }

    fn unlock(&mut self, level: LockLevel) -> Result<()> {
        if self.script(UNLOCK) {
            self.exec(
                "xUnlock",
                &[&self.file, (level as u8).to_string().as_bytes()],
            );
        }
        {
            let mut st = lock(&self.st);
            if st.mask & UNLOCK != 0 && st.ioerr.inject() {
                return Err(ErrorCode::IOERR_UNLOCK);
            }
        }
        self.real.unlock(level)
    }

    fn check_reserved_lock(&mut self) -> Result<bool> {
        if self.script(CKLOCK) {
            self.exec("xCheckReservedLock", &[&self.file]);
        }
        self.real.check_reserved_lock()
    }

    fn file_control(&mut self, op: &mut FileControl) -> Result<()> {
        if let FileControl::Pragma {
            name,
            value,
            result,
        } = op
        {
            if name.eq_ignore_ascii_case(b"error") {
                // PRAGMA error = 'N MESSAGE': fail with code N (default
                // SQLITE_ERROR) and the message.
                let mut rc = 1;
                if let Some(v) = value {
                    let mut z = &v[..];
                    let digits = z.iter().take_while(|c| c.is_ascii_digit()).count();
                    let x: i32 = std::str::from_utf8(&z[..digits])
                        .ok()
                        .and_then(|d| d.parse().ok())
                        .unwrap_or(0);
                    if x != 0 {
                        rc = x;
                        z = &z[digits..];
                        while z
                            .first()
                            .is_some_and(|c| c.is_ascii_whitespace() || *c == 0x0b)
                        {
                            z = &z[1..];
                        }
                    }
                    if !z.is_empty() {
                        *result = Some(z.to_vec());
                    }
                }
                return Err(ErrorCode(rc));
            }
            if name.eq_ignore_ascii_case(b"filename") {
                *result = Some(self.file.clone());
                return Ok(());
            }
        }
        if self.script(FCNTL) {
            let name: Option<&[u8]> = match op.opcode() {
                31 => Some(b"BEGIN_ATOMIC_WRITE"),
                32 => Some(b"COMMIT_ATOMIC_WRITE"),
                25 => Some(b"ZIPVFS"),
                _ => None,
            };
            if let Some(n) = name {
                let r = self.exec("xFileControl", &[&self.file, n]);
                if let Some(rc) = result_code(&r) {
                    if rc != 0 {
                        return if rc < 0 { Ok(()) } else { Err(ErrorCode(rc)) };
                    }
                }
            }
        }
        self.real.file_control(op)
    }

    fn sector_size(&mut self) -> i32 {
        let s = lock(&self.st).sectorsize;
        if s >= 0 {
            s
        } else {
            self.real.sector_size()
        }
    }

    fn device_characteristics(&mut self) -> IoCap {
        let d = lock(&self.st).devchar;
        if d >= 0 {
            IoCap(d as u32)
        } else {
            self.real.device_characteristics()
        }
    }

    fn io_version(&self) -> i32 {
        self.real.io_version().min(self.iversion)
    }

    /// `tvfsFetch`
    fn fetch(&mut self, offset: i64, amt: usize) -> Result<Option<Vec<u8>>> {
        self.real.fetch(offset, amt)
    }

    /// `tvfsUnfetch`
    fn unfetch(&mut self, offset: i64, page: bool) -> Result<()> {
        self.real.unfetch(offset, page)
    }

    fn has_shm(&self) -> bool {
        self.shm_ok && (!self.fullshm || self.real.has_shm())
    }

    fn shm_map(&mut self, region: usize, region_size: usize, extend: u8) -> Result<ShmMapped> {
        if self.fullshm {
            return self.real.shm_map(region, region_size, extend);
        }
        if !self.shm {
            self.shm_open()?;
        }
        let mut rc = 0;
        if self.script(SHMMAP) {
            let a = format!("{region} {region_size} {}", extend);
            let r = self.exec("xShmMap", &[&self.file, &self.id, a.as_bytes()]);
            if let Some(x) = result_code(&r) {
                rc = x;
            }
        }
        let mut st = lock(&self.st);
        if rc == 0 && st.mask & SHMMAP != 0 && st.ioerr.inject() {
            rc = 10;
        }
        let file = self.file.clone();
        let b = st
            .buffers
            .iter_mut()
            .find(|b| b.file == file)
            .expect("the file's shared memory");
        if rc == 0 && extend != 0 && b.pages.len() <= region {
            alloc_page(b, region, region_size);
        }
        if rc == 0 || rc == 8 {
            Ok(ShmMapped {
                region: b.pages.get(region).cloned(),
                readonly: rc == 8,
            })
        } else {
            Err(ErrorCode(rc))
        }
    }

    fn shm_lock(&mut self, offset: usize, n: usize, op: ShmLockOp) -> Result<()> {
        if self.fullshm {
            return self.real.shm_lock(offset, n, op);
        }
        let flags = op.flags();
        let is_lock = flags & 2 != 0;
        let is_excl = flags & 8 != 0;
        let mut rc = 0;
        if self.script(SHMLOCK) {
            let z = format!(
                "{offset} {n} {} {}",
                if is_lock { "lock" } else { "unlock" },
                if is_excl { "exclusive" } else { "shared" }
            );
            let r = self.exec("xShmLock", &[&self.file, &self.id, z.as_bytes()]);
            if let Some(x) = result_code(&r) {
                rc = x;
            }
        }
        let mut st = lock(&self.st);
        if rc == 0 && st.mask & SHMLOCK != 0 && st.ioerr.inject() {
            rc = 10;
        }
        rc_result(rc)?;
        let file = self.file.clone();
        let Some(b) = st.buffers.iter_mut().find(|b| b.file == file) else {
            return Ok(());
        };
        let mask: u32 = ((1u32 << n) - 1) << offset;
        if is_lock {
            for &(id, excl, shared) in &b.fds {
                if id != self.fd && (excl & mask != 0 || (is_excl && shared & mask != 0)) {
                    return Err(ErrorCode::BUSY);
                }
            }
        }
        if let Some(e) = b.fds.iter_mut().find(|e| e.0 == self.fd) {
            match (is_lock, is_excl) {
                (true, true) => e.1 |= mask,
                (true, false) => e.2 |= mask,
                (false, true) => e.1 &= !mask,
                (false, false) => e.2 &= !mask,
            }
        }
        Ok(())
    }

    fn shm_barrier(&mut self) {
        if self.script(SHMBARRIER) {
            let z = if self.shm {
                self.file.clone()
            } else {
                Vec::new()
            };
            self.exec("xShmBarrier", &[&z, &self.id]);
        }
        if self.fullshm {
            self.real.shm_barrier();
        }
    }

    fn shm_unmap(&mut self, delete: bool) -> Result<()> {
        if self.fullshm {
            return self.real.shm_unmap(delete);
        }
        if !self.shm {
            return Ok(());
        }
        let mut rc = 0;
        if self.script(SHMCLOSE) {
            let r = self.exec("xShmUnmap", &[&self.file, &self.id]);
            if let Some(x) = result_code(&r) {
                rc = x;
            }
        }
        let mut st = lock(&self.st);
        let file = self.file.clone();
        if let Some(i) = st.buffers.iter().position(|b| b.file == file) {
            st.buffers[i].fds.retain(|e| e.0 != self.fd);
            if st.buffers[i].fds.is_empty() {
                st.buffers.remove(i);
            }
        }
        self.shm = false;
        rc_result(rc)
    }
}
