//! `register_schema_module` (`src/test_schema.c`): the "schema" virtual
//! table, a row for each column of each table of each database.  The twin
//! of `tools/tcltest/schemamod.c`.

use sqlite3::connection::Connection;
use sqlite3::error::ErrorCode;
use sqlite3::printf::{Arg, mprintf};
use sqlite3::vdbe::api::Statement;
use sqlite3::vdbe::exec::Step;
use sqlite3::vdbe::func::FuncContext;
use sqlite3::vdbe::mem::Mem;
use sqlite3::vtab::{CreateKind, IndexInfo, Module, VTab, VTabCursor, VtabError, VtabResult};

pub(crate) struct SchemaModule;

impl Module for SchemaModule {
    /// `schemaCreate`
    fn connect(&self, db: &mut Connection, _args: &[Vec<u8>]) -> VtabResult<Box<dyn VTab>> {
        let rc = db.declare_vtab(
            "CREATE TABLE x(database,tablename,cid,name,type,not_null,dflt_value,pk)",
        );
        if rc != ErrorCode::OK {
            return Err(VtabError::new(rc, Vec::new()));
        }
        Ok(Box::new(SchemaTab))
    }

    /// (xCreate is xConnect: eponymous too.)
    fn create_kind(&self) -> CreateKind {
        CreateKind::Eponymous
    }
}

struct SchemaTab;

impl VTab for SchemaTab {
    fn best_index(&mut self, _info: &mut IndexInfo) -> VtabResult<()> {
        Ok(())
    }

    fn open(&mut self) -> VtabResult<Box<dyn VTabCursor>> {
        Ok(Box::new(SchemaCursor::default()))
    }
}

#[derive(Default)]
struct SchemaCursor {
    db_list: Option<Statement>,
    table_list: Option<Statement>,
    column_list: Option<Statement>,
    rowid: i64,
}

/// `finalize`: the statement's code, and none left.
fn finalize(db: &mut Connection, st: &mut Option<Statement>) -> ErrorCode {
    st.take().map_or(ErrorCode::OK, |s| s.finalize(db))
}

fn prepare(db: &mut Connection, sql: &[u8]) -> Result<Option<Statement>, ErrorCode> {
    db.prepare_legacy(sql).map(|(st, _)| st)
}

fn stepped_row(db: &mut Connection, st: &mut Option<Statement>) -> bool {
    st.as_mut()
        .is_some_and(|s| matches!(s.step(db), Ok(Step::Row)))
}

impl SchemaCursor {
    /// `schemaNext`
    fn next_row(&mut self, db: &mut Connection) -> ErrorCode {
        while !stepped_row(db, &mut self.column_list) {
            let rc = finalize(db, &mut self.column_list);
            if rc != ErrorCode::OK {
                return rc;
            }
            while !stepped_row(db, &mut self.table_list) {
                let rc = finalize(db, &mut self.table_list);
                if rc != ErrorCode::OK {
                    return rc;
                }
                if !stepped_row(db, &mut self.db_list) {
                    return finalize(db, &mut self.db_list);
                }
                let dbl = self.db_list.as_mut().expect("a database list");
                let sql = if dbl.column_int64(db, 0) == 1 {
                    b"SELECT name FROM sqlite_temp_schema WHERE type='table'".to_vec()
                } else {
                    let name = dbl.column_text(db, 1);
                    mprintf(
                        b"SELECT name FROM %Q.sqlite_schema WHERE type='table'",
                        &[Arg::Str(name.as_deref())],
                    )
                    .unwrap_or_default()
                };
                match prepare(db, &sql) {
                    Ok(st) => self.table_list = st,
                    Err(rc) => return rc,
                }
            }
            let dname = self.db_list.as_mut().and_then(|s| s.column_text(db, 1));
            let tname = self.table_list.as_mut().and_then(|s| s.column_text(db, 0));
            let sql = mprintf(
                b"PRAGMA %Q.table_info(%Q)",
                &[Arg::Str(dname.as_deref()), Arg::Str(tname.as_deref())],
            )
            .unwrap_or_default();
            match prepare(db, &sql) {
                Ok(st) => self.column_list = st,
                Err(rc) => return rc,
            }
        }
        self.rowid += 1;
        ErrorCode::OK
    }
}

fn rc_result(rc: ErrorCode) -> VtabResult<()> {
    if rc == ErrorCode::OK {
        Ok(())
    } else {
        Err(VtabError::new(rc, Vec::new()))
    }
}

impl VTabCursor for SchemaCursor {
    /// `schemaFilter`
    fn filter(
        &mut self,
        db: &mut Connection,
        _idx_num: i32,
        _idx_str: Option<&[u8]>,
        _args: &mut [Mem],
    ) -> VtabResult<()> {
        self.rowid = 0;
        finalize(db, &mut self.table_list);
        finalize(db, &mut self.column_list);
        finalize(db, &mut self.db_list);
        match prepare(db, b"PRAGMA database_list") {
            Ok(st) => self.db_list = st,
            Err(rc) => return rc_result(rc),
        }
        rc_result(self.next_row(db))
    }

    fn next(&mut self, db: &mut Connection) -> VtabResult<()> {
        rc_result(self.next_row(db))
    }

    fn eof(&self) -> bool {
        self.db_list.is_none()
    }

    /// `schemaColumn`
    fn column(&mut self, db: &mut Connection, ctx: &mut FuncContext<'_>, i: i32) -> VtabResult<()> {
        let v = match i {
            0 => self.db_list.as_mut().map(|s| s.column_value(db, 1)),
            1 => self.table_list.as_mut().map(|s| s.column_value(db, 0)),
            _ => self.column_list.as_mut().map(|s| s.column_value(db, i - 2)),
        };
        ctx.result_value(&v.unwrap_or_else(Mem::null));
        Ok(())
    }

    fn rowid(&mut self, _db: &mut Connection) -> VtabResult<i64> {
        Ok(self.rowid)
    }

    fn close(&mut self, db: &mut Connection) {
        finalize(db, &mut self.db_list);
        finalize(db, &mut self.table_list);
        finalize(db, &mut self.column_list);
    }
}
