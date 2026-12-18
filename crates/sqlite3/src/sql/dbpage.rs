//! `dbpage.c`: the `sqlite_dbpage` virtual table, the raw pages of a
//! database file, one row per page, which can also be written.
//!
//! As [`super::dbstat`], an opt-in module ([`register`]), as C's is with
//! `SQLITE_ENABLE_DBPAGE_VTAB`.

use std::sync::Arc;

use crate::connection::{Connection, flags};
use crate::error::ErrorCode;
use crate::pcache::PageId;
use crate::vdbe::func::FuncContext;
use crate::vdbe::mem::{Mem, datatype};
use crate::vtab::{
    CreateKind, IndexInfo, Module, VTab, VTabCursor, VtabError, VtabResult, config, constraint_op,
};

/// `SQLITE_INDEX_SCAN_UNIQUE`
const SCAN_UNIQUE: i32 = 1;

/// The column of `schema`.
const COLUMN_SCHEMA: i32 = 2;

/// The module.
struct DbpageModule;

impl Module for DbpageModule {
    /// `dbpageConnect`
    fn connect(&self, db: &mut Connection, _args: &[Vec<u8>]) -> VtabResult<Box<dyn VTab>> {
        db.vtab_config(config::DIRECTONLY, 0);
        db.vtab_config(config::USES_ALL_SCHEMAS, 0);
        let rc =
            db.declare_vtab("CREATE TABLE x(pgno INTEGER PRIMARY KEY, data BLOB, schema HIDDEN)");
        if rc != ErrorCode::OK {
            return Err(VtabError::new(rc, db.errmsg()));
        }
        Ok(Box::new(DbpageTable::default()))
    }

    fn create_kind(&self) -> CreateKind {
        CreateKind::Eponymous
    }
}

/// `DbpageTable`
#[derive(Default)]
struct DbpageTable {
    /// `iDbTrunc`: the database to truncate.
    i_db_trunc: usize,
    /// `pgnoTrunc`: the size to truncate it to (0: none).
    pgno_trunc: u32,
}

/// The b-tree of database `i_db`, if it is open.
fn btree(db: &mut Connection, i_db: usize) -> Option<&mut crate::btree::Btree> {
    db.dbs.get_mut(i_db).and_then(|d| d.bt.as_mut())
}

/// `sqlite3FindDbName` on a value's text.
fn find_db(db: &Connection, v: &mut Mem) -> Option<usize> {
    let z = v
        .value_text(crate::utf::Encoding::Utf8)
        .map(<[u8]>::to_vec)?;
    super::build::find_db_name(db, &z)
}

impl VTab for DbpageTable {
    /// `dbpageBestIndex`: `idxNum` bit 2 for `schema=?`, bit 1 for
    /// `pgno=?`.
    fn best_index(&mut self, p: &mut IndexInfo) -> VtabResult<()> {
        let mut i_plan = 0;
        for i in 0..p.constraints.len() {
            let c = p.constraints[i];
            if c.i_column != COLUMN_SCHEMA || c.op != constraint_op::EQ {
                continue;
            }
            if !c.usable {
                // No solution.
                return Err(VtabError::code(ErrorCode::CONSTRAINT));
            }
            i_plan = 2;
            p.usage[i].argv_index = 1;
            p.usage[i].omit = true;
            break;
        }
        p.estimated_cost = 1.0e6;
        for i in 0..p.constraints.len() {
            let c = p.constraints[i];
            if c.usable && c.i_column <= 0 && c.op == constraint_op::EQ {
                p.estimated_rows = 1;
                p.idx_flags = SCAN_UNIQUE;
                p.estimated_cost = 1.0;
                p.usage[i].argv_index = if i_plan != 0 { 2 } else { 1 };
                p.usage[i].omit = true;
                i_plan |= 1;
                break;
            }
        }
        p.idx_num = i_plan;
        if p.order_by
            .first()
            .is_some_and(|o| o.i_column <= 0 && !o.desc)
        {
            p.order_by_consumed = true;
        }
        Ok(())
    }

    fn open(&mut self) -> VtabResult<Box<dyn VTabCursor>> {
        Ok(Box::new(DbpageCursor::default()))
    }

    fn writable(&self) -> bool {
        true
    }

    fn transactional(&self) -> bool {
        true
    }

    /// `dbpageUpdate`
    fn update(&mut self, db: &mut Connection, args: &mut [Mem]) -> VtabResult<i64> {
        match self.do_update(db, args) {
            Ok(()) => Ok(0),
            Err(Ok(rc)) => {
                self.pgno_trunc = 0;
                Err(VtabError::code(rc))
            }
            Err(Err(msg)) => {
                self.pgno_trunc = 0;
                Err(VtabError::error(msg))
            }
        }
    }

    /// `dbpageBegin`
    fn begin(&mut self, _db: &mut Connection) -> VtabResult<()> {
        self.pgno_trunc = 0;
        Ok(())
    }

    /// `dbpageSync`: truncate, just before COMMIT, as an insert of NULL
    /// asked.
    fn sync(&mut self, db: &mut Connection) -> VtabResult<()> {
        if self.pgno_trunc > 0 {
            let n = self.pgno_trunc;
            if let Some(bt) = btree(db, self.i_db_trunc) {
                if n < bt.last_page() {
                    bt.pager_mut().truncate_image(n);
                }
            }
        }
        self.pgno_trunc = 0;
        Ok(())
    }

    /// `dbpageRollbackTo`: cancel a pending truncate.
    fn rollback_to(&mut self, _db: &mut Connection, _i: i32) -> VtabResult<()> {
        self.pgno_trunc = 0;
        Ok(())
    }
}

impl DbpageTable {
    /// The work of `dbpageUpdate`: `Err(Ok(code))` for an error code
    /// alone, `Err(Err(message))` for one with a message.
    fn do_update(
        &mut self,
        db: &mut Connection,
        args: &mut [Mem],
    ) -> Result<(), Result<ErrorCode, &'static str>> {
        if db.flags & flags::DEFENSIVE != 0 {
            return Err(Err("read-only"));
        }
        if args.len() == 1 {
            return Err(Err("cannot delete"));
        }
        let (pgno64, is_insert) = if args[0].value_type() == datatype::NULL {
            (args[2].int_value(), true)
        } else {
            // ((Pgno) of the old rowid.)
            let p = i64::from(args[0].int_value() as u32);
            if args[1].int_value() != p {
                return Err(Err("cannot insert"));
            }
            (p, false)
        };
        let i_db = if args[4].value_type() == datatype::NULL {
            0
        } else {
            match find_db(db, &mut args[4]) {
                Some(i) => i,
                None => return Err(Err("no such schema")),
            }
        };
        if !(1..=4_294_967_294).contains(&pgno64) || btree(db, i_db).is_none() {
            return Err(Err("bad page number"));
        }
        let mut pgno = pgno64 as u32;
        let sz_page = btree(db, i_db).map_or(0, |b| b.page_size()) as usize;
        let data = args[3].value_type();
        if data != datatype::BLOB
            || args[3].value_bytes(crate::utf::Encoding::Utf8) as usize != sz_page
        {
            if data == datatype::NULL && is_insert && pgno > 1 {
                // "INSERT INTO dbpage($PGNO,NULL)": page $PGNO and all the
                // pages after it go.
                self.i_db_trunc = i_db;
                self.pgno_trunc = pgno - 1;
                pgno = 1;
            } else {
                return Err(Err("bad page value"));
            }
        }
        // dbpageBeginTrans
        let mut rc = Ok(());
        for i in 0..db.dbs.len() {
            if rc.is_err() {
                break;
            }
            db.sync_btree_config(i);
            if let Some(bt) = btree(db, i) {
                rc = bt.begin_trans(1).map(|_| ());
            }
        }
        if rc.is_err() {
            return Err(Err("failed to open transaction"));
        }
        let blob = if data == datatype::BLOB {
            args[3].value_blob().map(<[u8]>::to_vec)
        } else {
            None
        };
        let pager = btree(db, i_db).expect("checked above").pager_mut();
        let r = match pager.get(pgno, 0) {
            Ok(id) => {
                let w = pager.write(id);
                if w.is_ok() {
                    if let Some(b) = &blob {
                        let d = pager.data_mut(id);
                        let n = sz_page.min(d.len()).min(b.len());
                        d[..n].copy_from_slice(&b[..n]);
                        self.pgno_trunc = 0;
                    }
                }
                pager.unref(id);
                w
            }
            Err(rc) => Err(rc),
        };
        match r {
            Ok(()) => Ok(()),
            Err(rc) => {
                self.pgno_trunc = 0;
                Err(Ok(rc))
            }
        }
    }
}

/// `DbpageCursor`
#[derive(Default)]
struct DbpageCursor {
    pgno: u32,
    mx_pgno: u32,
    i_db: usize,
    sz_page: u32,
    /// `pPage1`: page 1, held while the cursor reads.
    page1: Option<PageId>,
}

impl DbpageCursor {
    fn release_page1(&mut self, db: &mut Connection) {
        if let Some(id) = self.page1.take() {
            if let Some(bt) = btree(db, self.i_db) {
                bt.pager_mut().unref(id);
            }
        }
    }
}

impl VTabCursor for DbpageCursor {
    /// `dbpageFilter`
    fn filter(
        &mut self,
        db: &mut Connection,
        idx_num: i32,
        _idx_str: Option<&[u8]>,
        args: &mut [Mem],
    ) -> VtabResult<()> {
        self.pgno = 1;
        self.mx_pgno = 0;
        let old_db = self.i_db;
        if idx_num & 2 != 0 {
            match find_db(db, &mut args[0]) {
                Some(i) => self.i_db = i,
                None => return Ok(()),
            }
        } else {
            self.i_db = 0;
        }
        let i_db = self.i_db;
        let Some(bt) = btree(db, i_db) else {
            return Ok(());
        };
        self.sz_page = bt.page_size();
        self.mx_pgno = bt.last_page();
        if idx_num & 1 != 0 {
            let i_pg = args[(idx_num >> 1) as usize].int_value();
            if i_pg < 1 || i_pg > i64::from(self.mx_pgno) {
                self.pgno = 1;
                self.mx_pgno = 0;
            } else {
                self.pgno = i_pg as u32;
                self.mx_pgno = self.pgno;
            }
        }
        // (The page held is of the database the cursor read before.)
        if let Some(id) = self.page1.take() {
            if let Some(b) = btree(db, old_db) {
                b.pager_mut().unref(id);
            }
        }
        let bt = btree(db, i_db).expect("checked above");
        match bt.pager_mut().get(1, 0) {
            Ok(id) => {
                self.page1 = Some(id);
                Ok(())
            }
            Err(rc) => Err(VtabError::code(rc)),
        }
    }

    fn next(&mut self, _db: &mut Connection) -> VtabResult<()> {
        self.pgno += 1;
        Ok(())
    }

    fn eof(&self) -> bool {
        self.pgno > self.mx_pgno
    }

    /// `dbpageColumn`
    fn column(&mut self, db: &mut Connection, ctx: &mut FuncContext<'_>, i: i32) -> VtabResult<()> {
        match i {
            0 => ctx.result_int(i64::from(self.pgno)),
            1 => {
                let sz = self.sz_page;
                let pending = (crate::pager::PENDING_BYTE / i64::from(sz)) as u32 + 1;
                if self.pgno == pending {
                    // The pending-byte page: taken to be zeroes.
                    ctx.result_zeroblob(u64::from(sz));
                } else if let Some(bt) = btree(db, self.i_db) {
                    let pager = bt.pager_mut();
                    match pager.get(self.pgno, 0) {
                        Ok(id) => {
                            let d = pager.data(id);
                            let v = d[..(sz as usize).min(d.len())].to_vec();
                            pager.unref(id);
                            ctx.result_blob(&v);
                        }
                        Err(rc) => return Err(VtabError::code(rc)),
                    }
                }
            }
            _ => {
                let name = db.dbs[self.i_db].name.clone();
                ctx.result_text(name.as_bytes());
            }
        }
        Ok(())
    }

    fn rowid(&mut self, _db: &mut Connection) -> VtabResult<i64> {
        Ok(i64::from(self.pgno))
    }

    fn close(&mut self, db: &mut Connection) {
        self.release_page1(db);
    }
}

/// `sqlite3DbpageRegister`: the `sqlite_dbpage` module.
pub fn register(db: &mut Connection) -> ErrorCode {
    db.create_module("sqlite_dbpage", Some(Arc::new(DbpageModule)))
}
