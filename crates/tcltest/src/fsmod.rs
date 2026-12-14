//! `register_fs_module` (`src/test_fs.c`): the "fs", "fsdir" and "fstree"
//! virtual tables (Unix only).  The twin of `tools/tcltest/fsmod.c`.

use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use sqlite3::connection::Connection;
use sqlite3::error::ErrorCode;
use sqlite3::printf::{mprintf, Arg};
use sqlite3::utf::Encoding;
use sqlite3::vdbe::api::Statement;
use sqlite3::vdbe::exec::Step;
use sqlite3::vdbe::func::FuncContext;
use sqlite3::vdbe::mem::Mem;
use sqlite3::vtab::{
    constraint_op as op, CreateKind, IndexInfo, Module, VTab, VTabCursor, VtabError, VtabResult,
};

fn err(rc: ErrorCode) -> VtabError {
    VtabError::new(rc, Vec::new())
}

fn text(m: &mut Mem) -> Option<Vec<u8>> {
    m.value_text(Encoding::Utf8).map(<[u8]>::to_vec)
}

fn path_of(z: &[u8]) -> &Path {
    let z = &z[..z.iter().position(|&c| c == 0).unwrap_or(z.len())];
    Path::new(std::ffi::OsStr::from_bytes(z))
}

// ---------------------------------------------------------------------------
// fsdir
// ---------------------------------------------------------------------------

pub(crate) struct FsdirModule;

impl Module for FsdirModule {
    fn connect(&self, db: &mut Connection, args: &[Vec<u8>]) -> VtabResult<Box<dyn VTab>> {
        if args.len() != 3 {
            return Err(VtabError::error("wrong number of arguments"));
        }
        db.declare_vtab("CREATE TABLE xyz(dir, name);");
        Ok(Box::new(FsdirTab))
    }

    fn create_kind(&self) -> CreateKind {
        CreateKind::Eponymous
    }
}

struct FsdirTab;

impl VTab for FsdirTab {
    fn best_index(&mut self, info: &mut IndexInfo) -> VtabResult<()> {
        info.estimated_cost = 1_000_000_000.0;
        for ii in 0..info.constraints.len() {
            let c = info.constraints[ii];
            if c.i_column == 0 && c.usable && c.op == op::EQ {
                info.usage[ii].omit = true;
                info.usage[ii].argv_index = 1;
                info.idx_num = 1;
                info.estimated_cost = 1.0;
                break;
            }
        }
        Ok(())
    }

    fn open(&mut self) -> VtabResult<Box<dyn VTabCursor>> {
        Ok(Box::new(FsdirCsr::default()))
    }
}

#[derive(Default)]
struct FsdirCsr {
    dir: Vec<u8>,
    /// The entries not read yet (`pDir`), with the current one first.
    entries: Option<std::collections::VecDeque<Vec<u8>>>,
    rowid: i64,
}

impl VTabCursor for FsdirCsr {
    fn filter(
        &mut self,
        _db: &mut Connection,
        idx_num: i32,
        _idx_str: Option<&[u8]>,
        args: &mut [Mem],
    ) -> VtabResult<()> {
        if idx_num != 1 || args.len() != 1 {
            return Err(err(ErrorCode::ERROR));
        }
        self.rowid = 0;
        self.dir = text(&mut args[0]).unwrap_or_default();
        // (opendir, and the first readdir of fsdirNext.)
        self.entries = sqlite3::os::read_dir_raw(path_of(&self.dir))
            .ok()
            .map(|v| v.into_iter().collect::<std::collections::VecDeque<_>>());
        if let Some(e) = &self.entries {
            if e.is_empty() {
                self.entries = None;
            }
            self.rowid += 1;
        }
        Ok(())
    }

    fn next(&mut self, _db: &mut Connection) -> VtabResult<()> {
        if let Some(e) = &mut self.entries {
            e.pop_front();
            if e.is_empty() {
                self.entries = None;
            }
            self.rowid += 1;
        }
        Ok(())
    }

    fn eof(&self) -> bool {
        self.entries.is_none()
    }

    fn column(
        &mut self,
        _db: &mut Connection,
        ctx: &mut FuncContext<'_>,
        i: i32,
    ) -> VtabResult<()> {
        if i == 0 {
            let d = &self.dir[..self
                .dir
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(self.dir.len())];
            ctx.result_text(d);
        } else if let Some(name) = self.entries.as_ref().and_then(|e| e.front()) {
            ctx.result_text(name);
        }
        Ok(())
    }

    fn rowid(&mut self, _db: &mut Connection) -> VtabResult<i64> {
        Ok(self.rowid)
    }
}

// ---------------------------------------------------------------------------
// fstree
// ---------------------------------------------------------------------------

pub(crate) struct FstreeModule;

impl Module for FstreeModule {
    fn connect(&self, db: &mut Connection, args: &[Vec<u8>]) -> VtabResult<Box<dyn VTab>> {
        if args.len() != 3 {
            return Err(VtabError::error("wrong number of arguments"));
        }
        db.declare_vtab("CREATE TABLE xyz(path, size, data);");
        Ok(Box::new(FstreeTab))
    }

    fn create_kind(&self) -> CreateKind {
        CreateKind::Eponymous
    }
}

struct FstreeTab;

impl VTab for FstreeTab {
    fn best_index(&mut self, info: &mut IndexInfo) -> VtabResult<()> {
        for ii in 0..info.constraints.len() {
            let c = info.constraints[ii];
            if c.i_column == 0 && c.usable && matches!(c.op, op::GLOB | op::LIKE | op::EQ) {
                info.idx_num = i32::from(c.op);
                info.usage[ii].argv_index = 1;
                info.estimated_cost = 100_000.0;
                return Ok(());
            }
        }
        info.estimated_cost = 1_000_000_000.0;
        Ok(())
    }

    fn open(&mut self) -> VtabResult<Box<dyn VTabCursor>> {
        Ok(Box::new(FstreeCsr::default()))
    }
}

#[derive(Default)]
struct FstreeCsr {
    stmt: Option<Statement>,
    /// The file open on the current path (`fd`).
    file: Option<std::fs::File>,
}

impl FstreeCsr {
    /// `fstreeNext`
    fn step(&mut self, db: &mut Connection) -> VtabResult<()> {
        self.file = None;
        let Some(st) = self.stmt.as_mut() else {
            return Ok(());
        };
        if matches!(st.step(db), Ok(Step::Row)) {
            let p = st.column_text(db, 0).unwrap_or_default();
            self.file = std::fs::File::open(path_of(&p)).ok();
            Ok(())
        } else {
            let rc = self.stmt.take().map_or(ErrorCode::OK, |s| s.finalize(db));
            if rc == ErrorCode::OK {
                Ok(())
            } else {
                Err(err(rc))
            }
        }
    }
}

const FSTREE_SQL: &[u8] =
    b"WITH r(d) AS (  SELECT CASE WHEN dir=?2 THEN ?3 ELSE dir END || '/' || name     \
FROM fsdir WHERE dir=?1 AND name NOT LIKE '.%'  UNION ALL  SELECT dir || '/' || name FROM r, fsdir \
WHERE dir=d AND name NOT LIKE '.%') SELECT d FROM r;";

impl VTabCursor for FstreeCsr {
    fn filter(
        &mut self,
        db: &mut Connection,
        idx_num: i32,
        _idx_str: Option<&[u8]>,
        args: &mut [Mem],
    ) -> VtabResult<()> {
        let root: &[u8] = b"/";
        let mut dir: Vec<u8> = root.to_vec();
        let mut n_dir = 1;
        self.file = None;
        if let Some(st) = self.stmt.take() {
            st.finalize(db);
        }
        match db.prepare_v2(FSTREE_SQL) {
            Ok((st, _)) => self.stmt = st,
            Err(rc) => return Err(err(rc)),
        }
        if idx_num != 0 {
            let q = text(&mut args[0]).unwrap_or_default();
            let q = q[..q.iter().position(|&c| c == 0).unwrap_or(q.len())].to_vec();
            let wild: [u8; 2] = match idx_num {
                x if x == i32::from(op::GLOB) => *b"*?",
                x if x == i32::from(op::LIKE) => *b"_%",
                _ => [0, 0],
            };
            // (The prefix is "": every query matches it.)
            for (i, &c) in q.iter().enumerate() {
                if c == wild[0] || c == wild[1] {
                    break;
                }
                if c == b'/' {
                    n_dir = i;
                }
            }
            dir = q;
        }
        if n_dir == 0 {
            n_dir = 1;
        }
        if let Some(st) = self.stmt.as_mut() {
            st.bind_text(db, 1, &dir[..n_dir.min(dir.len())]);
            st.bind_text(db, 2, root);
            st.bind_text(db, 3, b"");
        }
        self.step(db)
    }

    fn next(&mut self, db: &mut Connection) -> VtabResult<()> {
        self.step(db)
    }

    fn eof(&self) -> bool {
        self.stmt.is_none()
    }

    fn column(&mut self, db: &mut Connection, ctx: &mut FuncContext<'_>, i: i32) -> VtabResult<()> {
        if i == 0 {
            if let Some(st) = self.stmt.as_mut() {
                let v = st.column_value(db, 0);
                ctx.result_value(&v);
            }
            return Ok(());
        }
        let Some(f) = self.file.as_mut() else {
            return Ok(());
        };
        let Ok(m) = f.metadata() else {
            return Ok(());
        };
        if m.file_type().is_file() {
            if i == 1 {
                ctx.result_int(m.size() as i64);
            } else {
                // (As test_fs.c: st_mode bytes, not st_size.)
                let want = m.mode() as usize;
                let mut buf = vec![0u8; want];
                let n = f.read(&mut buf).unwrap_or(0);
                if n != want {
                    return Err(err(ErrorCode::IOERR));
                }
                ctx.result_blob(&buf[..n]);
            }
        }
        Ok(())
    }

    fn rowid(&mut self, _db: &mut Connection) -> VtabResult<i64> {
        Ok(0)
    }

    fn close(&mut self, db: &mut Connection) {
        if let Some(st) = self.stmt.take() {
            st.finalize(db);
        }
    }
}

// ---------------------------------------------------------------------------
// fs
// ---------------------------------------------------------------------------

pub(crate) struct FsModule;

impl Module for FsModule {
    fn connect(&self, db: &mut Connection, args: &[Vec<u8>]) -> VtabResult<Box<dyn VTab>> {
        if args.len() != 4 {
            return Err(VtabError::error("wrong number of arguments"));
        }
        db.declare_vtab("CREATE TABLE x(path TEXT, data TEXT)");
        Ok(Box::new(FsTab {
            db_name: args[1].clone(),
            tbl: args[3].clone(),
        }))
    }

    fn create_kind(&self) -> CreateKind {
        CreateKind::Eponymous
    }
}

struct FsTab {
    db_name: Vec<u8>,
    tbl: Vec<u8>,
}

impl VTab for FsTab {
    fn best_index(&mut self, info: &mut IndexInfo) -> VtabResult<()> {
        for ii in 0..info.constraints.len() {
            let c = info.constraints[ii];
            if c.i_column < 0 && c.usable && c.op == op::EQ {
                info.usage[ii].omit = false;
                info.usage[ii].argv_index = 1;
                info.idx_num = 1;
                info.estimated_cost = 1.0;
                break;
            }
        }
        Ok(())
    }

    fn open(&mut self) -> VtabResult<Box<dyn VTabCursor>> {
        Ok(Box::new(FsCursor {
            db_name: self.db_name.clone(),
            tbl: self.tbl.clone(),
            stmt: None,
        }))
    }
}

struct FsCursor {
    db_name: Vec<u8>,
    tbl: Vec<u8>,
    stmt: Option<Statement>,
}

impl FsCursor {
    /// `fsNext`
    fn step(&mut self, db: &mut Connection) -> VtabResult<()> {
        match self.stmt.as_mut().map(|s| s.step(db)) {
            None | Some(Ok(_)) => Ok(()),
            Some(Err(rc)) => Err(err(rc)),
        }
    }
}

impl VTabCursor for FsCursor {
    fn filter(
        &mut self,
        db: &mut Connection,
        idx_num: i32,
        _idx_str: Option<&[u8]>,
        args: &mut [Mem],
    ) -> VtabResult<()> {
        let fmt: &[u8] = if idx_num == 1 {
            b"SELECT * FROM %Q.%Q WHERE rowid=?"
        } else {
            b"SELECT * FROM %Q.%Q"
        };
        let sql = mprintf(
            fmt,
            &[Arg::Str(Some(&self.db_name)), Arg::Str(Some(&self.tbl))],
        )
        .unwrap_or_default();
        if let Some(st) = self.stmt.take() {
            st.finalize(db);
        }
        match db.prepare_v2(&sql) {
            Ok((st, _)) => self.stmt = st,
            Err(rc) => return Err(err(rc)),
        }
        if idx_num == 1 {
            if let (Some(st), Some(a)) = (self.stmt.as_mut(), args.first()) {
                st.bind_value(db, 1, a);
            }
        }
        self.step(db)
    }

    fn next(&mut self, db: &mut Connection) -> VtabResult<()> {
        self.step(db)
    }

    fn eof(&self) -> bool {
        self.stmt.as_ref().map_or(true, |s| s.data_count() == 0)
    }

    fn column(&mut self, db: &mut Connection, ctx: &mut FuncContext<'_>, i: i32) -> VtabResult<()> {
        let Some(st) = self.stmt.as_mut() else {
            return Ok(());
        };
        if i == 0 {
            let v = st.column_value(db, 0);
            ctx.result_value(&v);
            return Ok(());
        }
        let file = st.column_text(db, 1).unwrap_or_default();
        let Ok(mut f) = std::fs::File::open(path_of(&file)) else {
            return Err(err(ErrorCode::IOERR));
        };
        let size = f.metadata().map(|m| m.size()).unwrap_or(0) as usize;
        let mut buf = vec![0u8; size];
        let n = f.read(&mut buf).unwrap_or(0);
        if n != size {
            return Err(err(ErrorCode::ERROR));
        }
        let z = &buf[..buf.iter().position(|&c| c == 0).unwrap_or(buf.len())];
        ctx.result_text(z);
        Ok(())
    }

    fn rowid(&mut self, db: &mut Connection) -> VtabResult<i64> {
        Ok(self.stmt.as_mut().map_or(0, |s| s.column_int64(db, 0)))
    }

    fn close(&mut self, db: &mut Connection) {
        if let Some(st) = self.stmt.take() {
            st.finalize(db);
        }
    }
}
