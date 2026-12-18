//! `ext/misc/fileio.c`: the SQL functions `readfile(FILE)`,
//! `writefile(FILE, DATA [, MODE [, MTIME]])`, `lsmode(MODE)` and
//! `realpath(PATH)`, and the table-valued function `fsdir(PATH [, DIR])`,
//! which lists a file or a directory tree (Unix only, as the port).

use std::ffi::OsStr;
use std::fs::{self, File, Metadata};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sqlite3::connection::Connection;
use sqlite3::error::ErrorCode;
use sqlite3::sql::callback::DIRECTONLY;
use sqlite3::utf::Encoding;
use sqlite3::vdbe::func::{FuncContext, FuncImpl};
use sqlite3::vdbe::mem::Mem;
use sqlite3::vtab::{
    CreateKind, IndexInfo, Module, VTab, VTabCursor, VtabError, VtabResult, config,
    constraint_op as op,
};

/// `S_IFMT` and the file types of `st_mode`.
const S_IFMT: u32 = 0o170_000;
const S_IFLNK: u32 = 0o120_000;
const S_IFREG: u32 = 0o100_000;
const S_IFDIR: u32 = 0o040_000;

const ENOENT: i32 = 2;
const EEXIST: i32 = 17;

fn is_lnk(m: u32) -> bool {
    m & S_IFMT == S_IFLNK
}
fn is_dir(m: u32) -> bool {
    m & S_IFMT == S_IFDIR
}
fn is_reg(m: u32) -> bool {
    m & S_IFMT == S_IFREG
}

/// A path from the bytes of an SQL value (up to a NUL, as C's string).
fn path(z: &[u8]) -> &Path {
    let n = z.iter().position(|&c| c == 0).unwrap_or(z.len());
    Path::new(OsStr::from_bytes(&z[..n]))
}

/// The text of argument `v` (`sqlite3_value_text`), `None` for NULL.
fn text(v: &mut Mem) -> Option<Vec<u8>> {
    v.value_text(Encoding::Utf8).map(<[u8]>::to_vec)
}

fn errno(e: &std::io::Error) -> i32 {
    e.raw_os_error().unwrap_or(0)
}

/// `readFileContents`: the file as a blob, nothing (NULL) if it cannot be
/// opened, `SQLITE_TOOBIG` past the length limit, `SQLITE_IOERR` if it
/// cannot be read whole.
fn read_file_contents(ctx: &mut FuncContext<'_>, name: &[u8]) {
    let Ok(mut f) = File::open(path(name)) else {
        return;
    };
    // (fseek to the end and ftell, as C: a directory says what lseek says.)
    let n = f.seek(SeekFrom::End(0)).map_or(-1, |n| n as i64);
    let _ = f.seek(SeekFrom::Start(0));
    if n > ctx.limit_length() {
        ctx.result_error_code(ErrorCode::TOOBIG);
        return;
    }
    let n = n.max(0) as usize;
    let mut buf = Vec::with_capacity(n);
    let got = (&mut f).take(n as u64).read_to_end(&mut buf).unwrap_or(0);
    if got == n && buf.len() == n {
        ctx.result_blob(&buf);
    } else {
        ctx.result_error_code(ErrorCode::IOERR);
    }
}

/// `readfileFunc`
fn readfile(ctx: &mut FuncContext<'_>, args: &mut [Mem]) {
    if let Some(name) = text(&mut args[0]) {
        read_file_contents(ctx, &name);
    }
}

/// `makeDirectory`: create the missing directories on the way to `file`.
fn make_directory(file: &[u8]) -> bool {
    let n = file.len();
    let mut i = 1;
    loop {
        while i < n && file[i] != b'/' {
            i += 1;
        }
        if i >= n {
            return true;
        }
        let p = path(&file[..i]);
        match fs::metadata(p) {
            Err(_) => {
                if fs::DirBuilder::new().mode(0o777).create(p).is_err() {
                    return false;
                }
            }
            Ok(m) => {
                if !m.is_dir() {
                    return false;
                }
            }
        }
        i += 1;
    }
}

/// What `writeFile` returns: 0 done, 1 failed (with C's `errno`), 2 the
/// file was written but its data or mode not.
struct WriteRes(i32, i32);

/// `writeFile`
fn write_file(
    ctx: &mut FuncContext<'_>,
    file: &[u8],
    data: &mut Mem,
    mode: u32,
    mtime: i64,
) -> WriteRes {
    let p = path(file);
    if is_lnk(mode) {
        let Some(to) = text(data) else {
            return WriteRes(1, 0);
        };
        let _ = fs::remove_file(p);
        if let Err(e) = std::os::unix::fs::symlink(path(&to), p) {
            return WriteRes(1, errno(&e));
        }
    } else if is_dir(mode) {
        if let Err(e) = fs::DirBuilder::new().mode(mode & 0o7777).create(p) {
            // An existing directory with (or given) the permissions will do.
            let ok = errno(&e) == EEXIST
                && fs::metadata(p).is_ok_and(|m| {
                    m.is_dir()
                        && (m.mode() & 0o777 == mode & 0o777
                            || fs::set_permissions(p, fs::Permissions::from_mode(mode & 0o777))
                                .is_ok())
                });
            if !ok {
                return WriteRes(1, errno(&e));
            }
        }
    } else {
        let mut out = match File::create(p) {
            Ok(f) => f,
            Err(e) => return WriteRes(1, errno(&e)),
        };
        // (sqlite3_value_blob: nothing for NULL or an empty value.)
        let z = if data.value_type() == sqlite3::vdbe::mem::datatype::NULL {
            Vec::new()
        } else {
            data.value_blob().map(<[u8]>::to_vec).unwrap_or_default()
        };
        let mut rc = 0;
        if !z.is_empty() && out.write_all(&z).is_err() {
            rc = 1;
        }
        drop(out);
        if rc == 0
            && mode != 0
            && fs::set_permissions(p, fs::Permissions::from_mode(mode & 0o777)).is_err()
        {
            rc = 1;
        }
        if rc != 0 {
            return WriteRes(2, 0);
        }
        ctx.result_int(z.len() as i64);
    }
    if mtime >= 0 && !is_lnk(mode) {
        // utimes(): access time now, modification time MTIME.
        let t = UNIX_EPOCH + Duration::from_secs(mtime as u64);
        let times = fs::FileTimes::new()
            .set_accessed(SystemTime::now())
            .set_modified(t);
        let r = File::open(p).and_then(|f| f.set_times(times));
        if let Err(e) = r {
            return WriteRes(1, errno(&e));
        }
    }
    WriteRes(0, 0)
}

/// `writefileFunc`
fn writefile(ctx: &mut FuncContext<'_>, args: &mut [Mem]) {
    let argc = args.len();
    if !(2..=4).contains(&argc) {
        ctx.result_error(b"wrong number of arguments to function writefile()");
        return;
    }
    let Some(file) = text(&mut args[0]) else {
        return;
    };
    let mode = if argc >= 3 {
        args[2].int_value() as u32
    } else {
        0
    };
    let mtime = if argc == 4 { args[3].int_value() } else { -1 };
    let mut res = write_file(ctx, &file, &mut args[1], mode, mtime);
    if res.0 == 1 && res.1 == ENOENT && make_directory(&file) {
        res = write_file(ctx, &file, &mut args[1], mode, mtime);
    }
    if argc > 2 && res.0 != 0 {
        let what = if is_lnk(mode) {
            "failed to create symlink: "
        } else if is_dir(mode) {
            "failed to create directory: "
        } else {
            "failed to write file: "
        };
        let mut msg = what.as_bytes().to_vec();
        msg.extend_from_slice(&file);
        ctx.result_error(&msg);
    }
}

/// `lsModeFunc`: the mode as `ls -l` shows it.
fn lsmode(ctx: &mut FuncContext<'_>, args: &mut [Mem]) {
    let m = args[0].int_value() as i32 as u32;
    let mut z = Vec::with_capacity(10);
    z.push(if is_lnk(m) {
        b'l'
    } else if is_reg(m) {
        b'-'
    } else if is_dir(m) {
        b'd'
    } else {
        b'?'
    });
    for i in 0..3 {
        let b = m >> ((2 - i) * 3);
        z.push(if b & 4 != 0 { b'r' } else { b'-' });
        z.push(if b & 2 != 0 { b'w' } else { b'-' });
        z.push(if b & 1 != 0 { b'x' } else { b'-' });
    }
    ctx.result_text(&z);
}

/// `portable_realpath`
fn portable_realpath(z: &[u8]) -> Option<Vec<u8>> {
    fs::canonicalize(path(z))
        .ok()
        .map(|p| p.as_os_str().as_bytes().to_vec())
}

/// `realpathFunc`: the absolute path, resolved as far as it exists.
fn realpath(ctx: &mut FuncContext<'_>, args: &mut [Mem]) {
    let Some(mut z) = text(&mut args[0]) else {
        return;
    };
    if let Some(n) = z.iter().position(|&c| c == 0) {
        z.truncate(n);
    }
    if z.is_empty() {
        z = b".".to_vec();
    }
    let mut len = z.len();
    while len > 1 && z[len - 1] == b'/' {
        len -= 1;
    }
    // (zCopy: the path, cut at len; cSep stands where it is cut.)
    let copy = z[..len].to_vec();
    let mut cut = len;
    let out: Option<Vec<u8>>;
    loop {
        if let Some(mut o) = portable_realpath(&copy[..cut]) {
            o.extend_from_slice(&copy[cut..]);
            out = Some(o);
            break;
        }
        let mut i = cut.saturating_sub(1);
        while i > 0 && copy[i] != b'/' {
            i -= 1;
        }
        if i == 0 {
            out = if copy[0] == b'/' {
                Some(copy.clone())
            } else {
                portable_realpath(b".").map(|mut o| {
                    o.push(b'/');
                    o.extend_from_slice(&copy);
                    o
                })
            };
            break;
        }
        cut = i;
    }
    let Some(o) = out else {
        return;
    };
    // Simplify "//", "/./" and "/../".
    let n = o.len();
    let mut r: Vec<u8> = Vec::with_capacity(n);
    let mut i = 0;
    while i < n {
        if o[i] == b'/' {
            let at = |k: usize| o.get(k).copied().unwrap_or(0);
            if at(i + 1) == b'/' {
                i += 1;
                continue;
            }
            if at(i + 1) == b'.' && i + 2 < n && at(i + 2) == b'/' {
                i += 2;
                continue;
            }
            if at(i + 1) == b'.' && i + 3 < n && at(i + 2) == b'.' && at(i + 3) == b'/' {
                while r.last().is_some_and(|&c| c != b'/') {
                    r.pop();
                }
                r.pop();
                i += 3;
                continue;
            }
        }
        r.push(o[i]);
        i += 1;
    }
    ctx.result_text(&r);
}

const COLUMN_NAME: i32 = 0;
const COLUMN_MODE: i32 = 1;
const COLUMN_MTIME: i32 = 2;
const COLUMN_DATA: i32 = 3;
const COLUMN_LEVEL: i32 = 4;
const COLUMN_PATH: i32 = 5;
const COLUMN_DIR: i32 = 6;

/// The `fsdir` module (eponymous only).
struct Fsdir;

impl Module for Fsdir {
    /// `fsdirConnect`
    fn connect(&self, db: &mut Connection, _args: &[Vec<u8>]) -> VtabResult<Box<dyn VTab>> {
        let rc =
            db.declare_vtab("CREATE TABLE x(name,mode,mtime,data,level,path HIDDEN,dir HIDDEN)");
        if rc != ErrorCode::OK {
            return Err(VtabError::code(rc));
        }
        db.vtab_config(config::DIRECTONLY, 0);
        Ok(Box::new(FsdirTab))
    }

    fn create_kind(&self) -> CreateKind {
        CreateKind::EponymousOnly
    }
}

struct FsdirTab;

impl VTab for FsdirTab {
    /// `fsdirBestIndex`
    fn best_index(&mut self, info: &mut IndexInfo) -> VtabResult<()> {
        let mut idx_path: i32 = -1;
        let mut idx_dir: i32 = -1;
        let mut idx_level: i32 = -1;
        let mut idx_level_eq = 0;
        let mut omit_level = false;
        let mut seen_path = false;
        let mut seen_dir = false;
        for (i, c) in info.constraints.iter().enumerate() {
            let i = i as i32;
            if c.op == op::EQ {
                match c.i_column {
                    COLUMN_PATH => {
                        if c.usable {
                            idx_path = i;
                            seen_path = false;
                        } else if idx_path < 0 {
                            seen_path = true;
                        }
                    }
                    COLUMN_DIR => {
                        if c.usable {
                            idx_dir = i;
                            seen_dir = false;
                        } else if idx_dir < 0 {
                            seen_dir = true;
                        }
                    }
                    COLUMN_LEVEL if c.usable && idx_level < 0 => {
                        idx_level = i;
                        idx_level_eq = 0x08;
                        omit_level = false;
                    }
                    _ => {}
                }
            } else if c.i_column == COLUMN_LEVEL && c.usable && idx_level < 0 {
                if c.op == op::LE {
                    idx_level = i;
                    idx_level_eq = 0x08;
                    omit_level = true;
                } else if c.op == op::LT {
                    idx_level = i;
                    idx_level_eq = 0x04;
                    omit_level = true;
                }
            }
        }
        if seen_path || seen_dir {
            return Err(VtabError::code(ErrorCode::CONSTRAINT));
        }
        if idx_path < 0 {
            info.idx_num = 0;
            info.estimated_rows = 0x7fff_ffff;
        } else {
            let u = &mut info.usage[idx_path as usize];
            u.omit = true;
            u.argv_index = 1;
            info.idx_num = 0x01;
            info.estimated_cost = 1.0e9;
            let mut i = 2;
            if idx_dir >= 0 {
                let u = &mut info.usage[idx_dir as usize];
                u.omit = true;
                u.argv_index = i;
                i += 1;
                info.idx_num |= 0x02;
                info.estimated_cost /= 1.0e4;
            }
            if idx_level >= 0 {
                let u = &mut info.usage[idx_level as usize];
                u.omit = omit_level;
                u.argv_index = i;
                info.idx_num |= idx_level_eq;
                info.estimated_cost /= 1.0e4;
            }
        }
        Ok(())
    }

    /// `fsdirOpen`
    fn open(&mut self) -> VtabResult<Box<dyn VTabCursor>> {
        Ok(Box::new(FsdirCursor {
            levels: Vec::new(),
            mx_lvl: 0,
            n_base: 0,
            stat: None,
            path: None,
            rowid: 1,
        }))
    }
}

/// `FsdirLevel`: a directory being read.
struct Level {
    dir: fs::ReadDir,
    name: Vec<u8>,
}

/// `fsdir_cursor`.  The levels opened are `levels` (`iLvl` is its length
/// less one).
struct FsdirCursor {
    levels: Vec<Level>,
    mx_lvl: i64,
    n_base: usize,
    /// `sStat`: the `lstat()` of the current entry.
    stat: Option<Metadata>,
    /// `zPath`: the current entry, `None` at the end.
    path: Option<Vec<u8>>,
    rowid: i64,
}

impl FsdirCursor {
    fn mode(&self) -> u32 {
        self.stat.as_ref().map_or(0, MetadataExt::mode)
    }
}

/// `fsdirSetErrmsg`
fn err(what: &str, p: &[u8]) -> VtabError {
    let mut m = what.as_bytes().to_vec();
    m.extend_from_slice(p);
    VtabError::error(m)
}

impl VTabCursor for FsdirCursor {
    /// `fsdirFilter`
    fn filter(
        &mut self,
        _db: &mut Connection,
        idx_num: i32,
        _idx_str: Option<&[u8]>,
        args: &mut [Mem],
    ) -> VtabResult<()> {
        // fsdirResetCursor
        self.levels.clear();
        self.path = None;
        self.stat = None;
        self.n_base = 0;
        self.rowid = 1;
        if idx_num == 0 {
            return Err(VtabError::error(
                "table function fsdir requires an argument",
            ));
        }
        let Some(dir) = text(&mut args[0]) else {
            return Err(VtabError::error(
                "table function fsdir requires a non-NULL argument",
            ));
        };
        let mut i = 1;
        let mut base = None;
        if idx_num & 0x02 != 0 {
            base = text(&mut args[i]);
            i += 1;
        }
        if idx_num & 0x0c != 0 {
            self.mx_lvl = i64::from(args[i].int_value() as i32);
            if idx_num & 0x08 != 0 {
                self.mx_lvl += 1;
            }
            if self.mx_lvl <= 0 {
                self.mx_lvl = 1_000_000_000;
            }
        } else {
            self.mx_lvl = 1_000_000_000;
        }
        let cut = |z: &[u8]| z[..z.iter().position(|&c| c == 0).unwrap_or(z.len())].to_vec();
        let p = match base {
            Some(b) => {
                let b = cut(&b);
                self.n_base = b.len() + 1;
                let mut p = b;
                p.push(b'/');
                p.extend_from_slice(&cut(&dir));
                p
            }
            None => cut(&dir),
        };
        match fs::symlink_metadata(path(&p)) {
            Ok(m) => self.stat = Some(m),
            Err(_) => return Err(err("cannot stat file: ", &p)),
        }
        self.path = Some(p);
        Ok(())
    }

    /// `fsdirNext`
    fn next(&mut self, _db: &mut Connection) -> VtabResult<()> {
        self.rowid += 1;
        // (iLvl+3 < mxLvl, iLvl being levels-1.)
        if is_dir(self.mode()) && (self.levels.len() as i64) + 2 < self.mx_lvl {
            let name = self.path.take().unwrap_or_default();
            match fs::read_dir(path(&name)) {
                Ok(dir) => self.levels.push(Level { dir, name }),
                Err(_) => return Err(err("cannot read directory: ", &name)),
            }
        }
        while let Some(lvl) = self.levels.last_mut() {
            match lvl.dir.next() {
                Some(Ok(e)) => {
                    let mut p = lvl.name.clone();
                    p.push(b'/');
                    p.extend_from_slice(e.file_name().as_bytes());
                    match fs::symlink_metadata(path(&p)) {
                        Ok(m) => self.stat = Some(m),
                        Err(_) => {
                            self.path = Some(p.clone());
                            return Err(err("cannot stat file: ", &p));
                        }
                    }
                    self.path = Some(p);
                    return Ok(());
                }
                // (readdir() ends at its first error.)
                Some(Err(_)) | None => {
                    self.levels.pop();
                }
            }
        }
        self.path = None;
        Ok(())
    }

    fn eof(&self) -> bool {
        self.path.is_none()
    }

    /// `fsdirColumn`
    fn column(
        &mut self,
        _db: &mut Connection,
        ctx: &mut FuncContext<'_>,
        i: i32,
    ) -> VtabResult<()> {
        let p = self.path.clone().unwrap_or_default();
        match i {
            COLUMN_NAME => ctx.result_text(&p[self.n_base.min(p.len())..]),
            COLUMN_MODE => ctx.result_int(i64::from(self.mode())),
            COLUMN_MTIME => ctx.result_int(self.stat.as_ref().map_or(0, MetadataExt::mtime)),
            COLUMN_DATA => {
                let m = self.mode();
                if is_dir(m) {
                    ctx.result_null();
                } else if is_lnk(m) {
                    match fs::read_link(path(&p)) {
                        Ok(t) if !t.as_os_str().is_empty() => {
                            ctx.result_text(t.as_os_str().as_bytes());
                        }
                        _ => ctx.result_null(),
                    }
                } else {
                    read_file_contents(ctx, &p);
                }
            }
            COLUMN_LEVEL => ctx.result_int(self.levels.len() as i64 + 1),
            _ => {}
        }
        Ok(())
    }

    fn rowid(&mut self, _db: &mut Connection) -> VtabResult<i64> {
        Ok(self.rowid)
    }
}

/// `sqlite3_fileio_init`
pub(super) fn init(db: &mut Connection) -> ErrorCode {
    let utf8 = 1;
    let fs: [(&str, i32, u32, FuncImpl); 4] = [
        (
            "readfile",
            1,
            utf8 | DIRECTONLY,
            FuncImpl::Scalar(Arc::new(readfile)),
        ),
        (
            "writefile",
            -1,
            utf8 | DIRECTONLY,
            FuncImpl::Scalar(Arc::new(writefile)),
        ),
        ("lsmode", 1, utf8, FuncImpl::Scalar(Arc::new(lsmode))),
        ("realpath", 1, utf8, FuncImpl::Scalar(Arc::new(realpath))),
    ];
    let mut fs = fs.into_iter();
    for (name, n, flags, f) in fs.by_ref().take(3) {
        if let Err(rc) = db.create_function(name, n, flags, f, false) {
            return rc;
        }
    }
    let rc = db.create_module("fsdir", Some(Arc::new(Fsdir)));
    if rc != ErrorCode::OK {
        return rc;
    }
    for (name, n, flags, f) in fs {
        if let Err(rc) = db.create_function(name, n, flags, f, false) {
            return rc;
        }
    }
    ErrorCode::OK
}
