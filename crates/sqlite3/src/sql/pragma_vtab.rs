//! The eponymous virtual tables `pragma_<name>` (the end of `pragma.c`):
//! a pragma that returns rows, read as a table whose HIDDEN columns
//! `arg` and `schema` are the pragma's argument and database.

use std::sync::Arc;

use crate::connection::{limit, Connection};
use crate::error::ErrorCode;
use crate::printf::{mprintf_internal, Arg};
use crate::vdbe::api::Statement;
use crate::vdbe::exec::Step;
use crate::vdbe::func::FuncContext;
use crate::vdbe::Mem;
use crate::vtab::{
    constraint_op, CreateKind, IndexInfo, Module, VTab, VTabCursor, VtabError, VtabResult,
};

use super::pragma_tab::{flg as pragflg, PragmaName, PRAG_CNAME};

/// `pragmaVtabModule` with its `pAux`, the pragma.
#[derive(Debug)]
struct PragmaModule(&'static PragmaName);

/// `PragmaVtab`
#[derive(Debug)]
struct PragmaVtab {
    pragma: &'static PragmaName,
    /// `nHidden`
    n_hidden: i32,
    /// `iHidden`
    i_hidden: i32,
}

/// `PragmaVtabCursor`
struct PragmaCursor {
    pragma: &'static PragmaName,
    i_hidden: i32,
    /// `pPragma`
    stmt: Option<Statement>,
    /// `iRowid`
    rowid: i64,
    /// `azArg`: the argument and the schema.
    args: [Option<Vec<u8>>; 2],
}

impl Module for PragmaModule {
    /// `pragmaVtabConnect`
    fn connect(&self, db: &mut Connection, _args: &[Vec<u8>]) -> VtabResult<Box<dyn VTab>> {
        let pr = self.0;
        let mut z = String::from("CREATE TABLE x");
        let mut sep = '(';
        let mut i = 0;
        for j in 0..usize::from(pr.n_cname) {
            z.push(sep);
            z.push('"');
            z.push_str(PRAG_CNAME[usize::from(pr.i_cname) + j]);
            z.push('"');
            sep = ',';
            i += 1;
        }
        if i == 0 {
            z.push_str(&format!("(\"{}\"", pr.name));
            i += 1;
        }
        let mut j = 0;
        if pr.flags & pragflg::RESULT1 != 0 {
            z.push_str(",arg HIDDEN");
            j += 1;
        }
        if pr.flags & (pragflg::SCHEMA_OPT | pragflg::SCHEMA_REQ) != 0 {
            z.push_str(",schema HIDDEN");
            j += 1;
        }
        z.push(')');
        let rc = db.declare_vtab(&z);
        if rc != ErrorCode::OK {
            return Err(VtabError::new(rc, db.errmsg()));
        }
        Ok(Box::new(PragmaVtab {
            pragma: pr,
            n_hidden: j,
            i_hidden: i,
        }))
    }

    fn create_kind(&self) -> CreateKind {
        CreateKind::EponymousOnly
    }
}

impl VTab for PragmaVtab {
    /// `pragmaVtabBestIndex`
    fn best_index(&mut self, p: &mut IndexInfo) -> VtabResult<()> {
        p.estimated_cost = 1.0;
        if self.n_hidden == 0 {
            return Ok(());
        }
        let mut seen = [0usize; 2];
        for (i, c) in p.constraints.iter().enumerate() {
            if c.i_column < self.i_hidden || c.op != constraint_op::EQ {
                continue;
            }
            if !c.usable {
                return Err(VtabError::code(ErrorCode::CONSTRAINT));
            }
            let j = (c.i_column - self.i_hidden) as usize;
            seen[j] = i + 1;
        }
        if seen[0] == 0 {
            p.estimated_cost = 2_147_483_647.0;
            p.estimated_rows = 2_147_483_647;
            return Ok(());
        }
        let j = seen[0] - 1;
        p.usage[j].argv_index = 1;
        p.usage[j].omit = true;
        p.estimated_cost = 20.0;
        p.estimated_rows = 20;
        if seen[1] != 0 {
            let j = seen[1] - 1;
            p.usage[j].argv_index = 2;
            p.usage[j].omit = true;
        }
        Ok(())
    }

    fn open(&mut self) -> VtabResult<Box<dyn VTabCursor>> {
        Ok(Box::new(PragmaCursor {
            pragma: self.pragma,
            i_hidden: self.i_hidden,
            stmt: None,
            rowid: 0,
            args: [None, None],
        }))
    }
}

impl PragmaCursor {
    /// `pragmaVtabCursorClear`
    fn clear(&mut self, db: &mut Connection) {
        if let Some(s) = self.stmt.take() {
            s.finalize(db);
        }
        self.rowid = 0;
        self.args = [None, None];
    }
}

impl VTabCursor for PragmaCursor {
    /// `pragmaVtabFilter`
    fn filter(
        &mut self,
        db: &mut Connection,
        _idx_num: i32,
        _idx_str: Option<&[u8]>,
        args: &mut [Mem],
    ) -> VtabResult<()> {
        self.clear(db);
        let j0 = usize::from(self.pragma.flags & pragflg::RESULT1 == 0);
        for (j, a) in (j0..).zip(args.iter_mut()) {
            if let Some(z) = a.value_text(crate::utf::Encoding::Utf8) {
                if j < 2 {
                    self.args[j] = Some(z.to_vec());
                }
            }
        }
        let mut sql = b"PRAGMA ".to_vec();
        if let Some(s) = &self.args[1] {
            sql.extend(
                mprintf_internal(i64::MAX, b"%Q.", &[Arg::from(&s[..])]).unwrap_or_default(),
            );
        }
        sql.extend_from_slice(self.pragma.name.as_bytes());
        if let Some(a) = &self.args[0] {
            sql.extend(
                mprintf_internal(i64::MAX, b"=%Q", &[Arg::from(&a[..])]).unwrap_or_default(),
            );
        }
        if sql.len() as i64 > i64::from(db.limit(limit::SQL_LENGTH)) {
            return Err(VtabError::code(ErrorCode::TOOBIG));
        }
        match db.prepare_v2(&sql) {
            Ok((st, _)) => self.stmt = st,
            Err(rc) => return Err(VtabError::new(rc, db.errmsg())),
        }
        self.next(db)
    }

    /// `pragmaVtabNext`
    fn next(&mut self, db: &mut Connection) -> VtabResult<()> {
        self.rowid += 1;
        let Some(st) = self.stmt.as_mut() else {
            return Ok(());
        };
        if !matches!(st.step(db), Ok(Step::Row)) {
            let st = self.stmt.take().expect("the statement");
            let rc = st.finalize(db);
            self.clear(db);
            if rc != ErrorCode::OK {
                return Err(VtabError::code(rc));
            }
        }
        Ok(())
    }

    fn eof(&self) -> bool {
        self.stmt.is_none()
    }

    /// `pragmaVtabColumn`
    fn column(&mut self, db: &mut Connection, ctx: &mut FuncContext<'_>, i: i32) -> VtabResult<()> {
        if i < self.i_hidden {
            if let Some(st) = self.stmt.as_mut() {
                let v = st.column_value(db, i);
                ctx.result_value(&v);
            }
        } else {
            match &self.args[(i - self.i_hidden) as usize] {
                Some(z) => ctx.result_text(z),
                None => ctx.result_null(),
            }
        }
        Ok(())
    }

    fn rowid(&mut self, _db: &mut Connection) -> VtabResult<i64> {
        Ok(self.rowid)
    }
}

/// `sqlite3PragmaVtabRegister`: register the module `pragma_<x>` for
/// `name`, if `<x>` is a pragma that returns rows.
pub fn register(db: &mut Connection, name: &[u8]) -> Option<Arc<crate::vtab::ModuleEntry>> {
    let pr = super::pragma::pragma_locate(name.get(7..)?, false)?;
    if pr.flags & (pragflg::RESULT0 | pragflg::RESULT1) == 0 {
        return None;
    }
    let z = String::from_utf8_lossy(name).into_owned();
    db.create_module(&z, Some(Arc::new(PragmaModule(pr))));
    db.modules.find(name).cloned()
}
