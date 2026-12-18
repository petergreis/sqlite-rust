//! `ext/misc/explain.c`: the eponymous virtual table `explain(SQL)`, the
//! rows of `EXPLAIN SQL` (addr, opcode, p1..p5, comment), SQL hidden.

use std::sync::Arc;

use sqlite3::connection::Connection;
use sqlite3::error::ErrorCode;
use sqlite3::vdbe::func::FuncContext;
use sqlite3::vdbe::mem::{Mem, datatype};
use sqlite3::vdbe::{Statement, Step};
use sqlite3::vtab::{
    CreateKind, IndexInfo, Module, VTab, VTabCursor, VtabError, VtabResult, constraint_op as op,
};

/// `EXPLN_COLUMN_SQL`
const COLUMN_SQL: i32 = 8;

struct Explain;
struct Table;

/// `explain_cursor`
#[derive(Default)]
struct Cursor {
    /// `zSql`
    sql: Option<Vec<u8>>,
    /// `pExplain`
    stmt: Option<Statement>,
    /// `rc`: of the last step (true: a row).
    row: bool,
}

impl Module for Explain {
    /// `explainConnect`
    fn connect(&self, db: &mut Connection, _args: &[Vec<u8>]) -> VtabResult<Box<dyn VTab>> {
        let rc = db.declare_vtab("CREATE TABLE x(addr,opcode,p1,p2,p3,p4,p5,comment,sql HIDDEN)");
        if rc != ErrorCode::OK {
            return Err(VtabError::code(rc));
        }
        Ok(Box::new(Table))
    }
    fn create_kind(&self) -> CreateKind {
        CreateKind::EponymousOnly
    }
}

impl VTab for Table {
    /// `explainBestIndex`
    fn best_index(&mut self, p: &mut IndexInfo) -> VtabResult<()> {
        p.estimated_rows = 500;
        let mut idx = None;
        let mut unusable = false;
        for (i, c) in p.constraints.iter().enumerate() {
            if c.i_column != COLUMN_SQL {
                continue;
            }
            if !c.usable {
                unusable = true;
            } else if c.op == op::EQ {
                idx = Some(i);
            }
        }
        if let Some(i) = idx {
            p.estimated_cost = 10.0;
            p.idx_num = 1;
            p.usage[i].argv_index = 1;
            p.usage[i].omit = true;
        } else if unusable {
            return Err(VtabError::code(ErrorCode::CONSTRAINT));
        }
        Ok(())
    }

    fn open(&mut self) -> VtabResult<Box<dyn VTabCursor>> {
        Ok(Box::<Cursor>::default())
    }
}

impl Cursor {
    /// Step: an error code unless a row or the end.
    fn step(&mut self, db: &mut Connection) -> VtabResult<()> {
        let r = self.stmt.as_mut().map(|st| st.step(db));
        match r {
            Some(Ok(Step::Row)) => self.row = true,
            Some(Ok(_)) | None => self.row = false,
            Some(Err(rc)) => {
                self.row = false;
                return Err(VtabError::code(rc));
            }
        }
        Ok(())
    }
}

impl VTabCursor for Cursor {
    /// `explainFilter`
    fn filter(
        &mut self,
        db: &mut Connection,
        _n: i32,
        _s: Option<&[u8]>,
        args: &mut [Mem],
    ) -> VtabResult<()> {
        if let Some(st) = self.stmt.take() {
            st.finalize(db);
        }
        let Some(a) = args
            .first_mut()
            .filter(|a| a.value_type() == datatype::TEXT)
        else {
            self.row = false;
            return Ok(());
        };
        let sql = a
            .value_text(sqlite3::utf::Encoding::Utf8)
            .map(<[u8]>::to_vec)
            .unwrap_or_default();
        // (C copies it with "%s": up to a NUL.)
        let n = sql.iter().position(|&c| c == 0).unwrap_or(sql.len());
        let sql = sql[..n].to_vec();
        let mut z = b"EXPLAIN ".to_vec();
        z.extend_from_slice(&sql);
        match db.prepare_v2(&z) {
            Ok((st, _)) => {
                self.sql = Some(sql);
                self.stmt = st;
                self.step(db)
            }
            Err(rc) => {
                self.sql = None;
                Err(VtabError::code(rc))
            }
        }
    }

    fn next(&mut self, db: &mut Connection) -> VtabResult<()> {
        self.step(db)
    }

    fn eof(&self) -> bool {
        !self.row
    }

    /// `explainColumn`
    fn column(&mut self, db: &mut Connection, ctx: &mut FuncContext<'_>, i: i32) -> VtabResult<()> {
        if i == COLUMN_SQL {
            if let Some(z) = &self.sql {
                ctx.result_text(z);
            }
        } else if let Some(st) = self.stmt.as_mut() {
            let v = st.column_value(db, i);
            ctx.result_value(&v);
        }
        Ok(())
    }

    fn rowid(&mut self, db: &mut Connection) -> VtabResult<i64> {
        Ok(self.stmt.as_mut().map_or(0, |st| st.column_int64(db, 0)))
    }

    /// `explainClose`
    fn close(&mut self, db: &mut Connection) {
        if let Some(st) = self.stmt.take() {
            st.finalize(db);
        }
    }
}

/// `sqlite3_explain_init`
pub(super) fn init(db: &mut Connection) -> ErrorCode {
    db.create_module("explain", Some(Arc::new(Explain)))
}
