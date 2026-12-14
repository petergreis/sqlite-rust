//! `vdbevtab.c`: the `bytecode()` and `tables_used()` table-valued
//! functions, the bytecode of a statement and the tables and indexes it
//! opens.
//!
//! As [`super::dbstat`], an opt-in module ([`register`]), as C's is with
//! `SQLITE_ENABLE_BYTECODE_VTAB`.  A statement is given as its SQL text;
//! C also takes a statement pointer (`sqlite3_bind_pointer` with type
//! "stmt-pointer"), which this API has no way to pass.

use std::sync::Arc;

use crate::connection::Connection;
use crate::error::ErrorCode;
use crate::utf::Encoding;
use crate::vdbe::api::Statement;
use crate::vdbe::func::FuncContext;
use crate::vdbe::mem::{datatype, Mem};
use crate::vdbe::opcodes::{op, opcode_name};
use crate::vdbe::program::{display_p4, Lister, Op, P4};
use crate::vtab::{
    constraint_op, CreateKind, IndexInfo, Module, VTab, VTabCursor, VtabError, VtabResult,
};

/// The module: `tables_used()` if `tables_used`, else `bytecode()`.
struct BytecodeModule {
    tables_used: bool,
}

impl Module for BytecodeModule {
    /// `bytecodevtabConnect`
    fn connect(&self, db: &mut Connection, _args: &[Vec<u8>]) -> VtabResult<Box<dyn VTab>> {
        let schema = if self.tables_used {
            "CREATE TABLE x(type TEXT,schema TEXT,name TEXT,wr INT,subprog TEXT,stmt HIDDEN);"
        } else {
            "CREATE TABLE x(addr INT,opcode TEXT,p1 INT,p2 INT,p3 INT,p4 TEXT,p5 INT,\
             comment TEXT,subprog TEXT,nexec INT,ncycle INT,stmt HIDDEN);"
        };
        let rc = db.declare_vtab(schema);
        if rc != ErrorCode::OK {
            return Err(VtabError::new(rc, db.errmsg()));
        }
        Ok(Box::new(BytecodeTab {
            tables_used: self.tables_used,
        }))
    }

    /// (No `xCreate`: only the table-valued functions.)
    fn create_kind(&self) -> CreateKind {
        CreateKind::EponymousOnly
    }
}

struct BytecodeTab {
    tables_used: bool,
}

impl VTab for BytecodeTab {
    /// `bytecodevtabBestIndex`: a `stmt=?` constraint is needed;
    /// `idxNum` 1 for `subprog IS NULL` (no trigger programs).
    fn best_index(&mut self, p: &mut IndexInfo) -> VtabResult<()> {
        let mut ok = false;
        let base = if self.tables_used { 4 } else { 10 };
        p.estimated_cost = 100.0;
        p.estimated_rows = 100;
        p.idx_num = 0;
        for i in 0..p.constraints.len() {
            let c = p.constraints[i];
            if !c.usable {
                continue;
            }
            if c.op == constraint_op::EQ && c.i_column == base + 1 {
                ok = true;
                p.usage[i].omit = true;
                p.usage[i].argv_index = 1;
            }
            if c.op == constraint_op::ISNULL && c.i_column == base {
                p.usage[i].omit = true;
                p.idx_num = 1;
            }
        }
        if ok {
            Ok(())
        } else {
            Err(VtabError::code(ErrorCode::CONSTRAINT))
        }
    }

    fn open(&mut self) -> VtabResult<Box<dyn VTabCursor>> {
        Ok(Box::new(BytecodeCursor {
            tables_used: self.tables_used,
            stmt: None,
            ops: Vec::new(),
            lister: None,
            rowid: 0,
            cur: None,
            names: None,
        }))
    }
}

/// `tables_used`: the type ("table", "index" or "" for none found), the
/// schema and the name of what an instruction opens.
type TableNames = (&'static str, Vec<u8>, Option<Vec<u8>>);

struct BytecodeCursor {
    tables_used: bool,
    stmt: Option<Statement>,
    /// The main program's instructions (`p->aOp`).
    ops: Vec<Op>,
    lister: Option<Lister>,
    /// `iRowid`
    rowid: i32,
    /// The current instruction: (program, address); `None` at the end.
    cur: Option<(usize, i32)>,
    /// `tables_used`: the type, schema and name of the current row.
    names: Option<TableNames>,
}

impl BytecodeCursor {
    /// `bytecodevtabCursorClear`
    fn clear(&mut self, db: &mut Connection) {
        if let Some(st) = self.stmt.take() {
            st.finalize(db);
        }
        self.ops.clear();
        self.lister = None;
        self.cur = None;
        self.names = None;
    }

    fn op(&self) -> Option<&Op> {
        let (prog, addr) = self.cur?;
        let l = self.lister.as_ref()?;
        l.program(&self.ops, prog).get(addr as usize)
    }

    /// `bytecodevtabNext`
    fn advance(&mut self) {
        self.names = None;
        let mode = if self.tables_used { 2 } else { 0 };
        let Some(l) = self.lister.as_mut() else {
            self.cur = None;
            return;
        };
        self.cur = l.next_opcode_mode(&self.ops, mode);
        self.rowid = l.pc;
    }

    /// The table or index an `OP_OpenRead`/`OP_OpenWrite` opens.
    fn table_names(&mut self, db: &Connection) {
        if self.names.is_some() {
            return;
        }
        let Some(o) = self.op() else {
            return;
        };
        let (i_db, root) = (o.p3 as usize, o.p2 as u32);
        let Some(d) = db.dbs.get(i_db) else {
            return;
        };
        let schema = d.name.as_bytes().to_vec();
        let mut found: Option<(&'static str, Vec<u8>)> = None;
        for (_, t) in d.schema.tbl_hash.iter() {
            if !t.is_virtual() && t.tnum == root {
                found = Some(("table", t.name.clone()));
                break;
            }
        }
        if found.is_none() {
            for (name, _) in d.schema.idx_hash.iter() {
                if let Some((_, ix)) = d.schema.find_index(name) {
                    if ix.tnum == root {
                        found = Some(("index", ix.name.clone()));
                    }
                }
            }
        }
        self.names = Some(match found {
            Some((t, n)) => (t, schema, Some(n)),
            None => ("", schema, None),
        });
    }
}

impl VTabCursor for BytecodeCursor {
    /// `bytecodevtabFilter`
    fn filter(
        &mut self,
        db: &mut Connection,
        idx_num: i32,
        _idx_str: Option<&[u8]>,
        args: &mut [Mem],
    ) -> VtabResult<()> {
        self.clear(db);
        self.rowid = 0;
        if let Some(a) = args.first_mut() {
            if a.value_type() == datatype::TEXT {
                let sql = a
                    .value_text(Encoding::Utf8)
                    .map(<[u8]>::to_vec)
                    .unwrap_or_default();
                let sql = &sql[..sql.iter().position(|&c| c == 0).unwrap_or(sql.len())];
                if let Ok((st, _)) = db.prepare_v2(sql) {
                    self.stmt = st;
                }
            }
        }
        let Some(st) = self.stmt.as_ref() else {
            return Err(VtabError::error(format!(
                "argument to {}() is not a valid SQL statement",
                if self.tables_used {
                    "tables_used"
                } else {
                    "bytecode"
                }
            )));
        };
        self.ops = st.vdbe().ops.clone();
        let mut l = Lister::new(1, false);
        l.list_subprogs = idx_num == 0;
        self.lister = Some(l);
        self.advance();
        Ok(())
    }

    fn next(&mut self, _db: &mut Connection) -> VtabResult<()> {
        self.advance();
        Ok(())
    }

    fn eof(&self) -> bool {
        self.cur.is_none()
    }

    /// `bytecodevtabColumn`
    fn column(&mut self, db: &mut Connection, ctx: &mut FuncContext<'_>, i: i32) -> VtabResult<()> {
        let mut i = i;
        if self.tables_used {
            if i == 4 {
                i = 8;
            } else {
                if i <= 2 {
                    self.table_names(db);
                }
                i += 20;
            }
        }
        let Some((prog, addr)) = self.cur else {
            return Ok(());
        };
        let Some(o) = self.op().cloned() else {
            return Ok(());
        };
        match i {
            0 => ctx.result_int(i64::from(addr)),
            1 => ctx.result_text(opcode_name(o.opcode).as_bytes()),
            2 => ctx.result_int(i64::from(o.p1)),
            3 => ctx.result_int(i64::from(o.p2)),
            4 => ctx.result_int(i64::from(o.p3)),
            5 => {
                if let Some(z) = display_p4(&o) {
                    ctx.result_text(&z);
                }
            }
            // (comment: NULL without SQLITE_ENABLE_EXPLAIN_COMMENTS.)
            7 => {}
            6 => ctx.result_int(i64::from(o.p5)),
            8 => {
                if prog != 0 {
                    let l = self.lister.as_ref().expect("a listing");
                    match l.program(&self.ops, prog).first().map(|o| &o.p4) {
                        Some(P4::Str(z)) if z.len() >= 3 => ctx.result_text(&z[3..]),
                        _ => ctx.result_text(b"(FK)"),
                    }
                }
            }
            9 | 10 => ctx.result_int(0),
            20..=22 => {
                if let Some((t, schema, name)) = &self.names {
                    match i {
                        20 if !t.is_empty() => ctx.result_text(t.as_bytes()),
                        21 => ctx.result_text(schema),
                        22 => {
                            if let Some(n) = name {
                                ctx.result_text(n);
                            }
                        }
                        _ => {}
                    }
                }
            }
            23 => ctx.result_int(i64::from(o.opcode == op::OPEN_WRITE)),
            _ => {}
        }
        Ok(())
    }

    fn rowid(&mut self, _db: &mut Connection) -> VtabResult<i64> {
        Ok(i64::from(self.rowid))
    }

    fn close(&mut self, db: &mut Connection) {
        self.clear(db);
    }
}

/// `sqlite3VdbeBytecodeVtabInit`: the `bytecode` and `tables_used`
/// modules.
pub fn register(db: &mut Connection) -> ErrorCode {
    let rc = db.create_module(
        "bytecode",
        Some(Arc::new(BytecodeModule { tables_used: false })),
    );
    if rc != ErrorCode::OK {
        return rc;
    }
    db.create_module(
        "tables_used",
        Some(Arc::new(BytecodeModule { tables_used: true })),
    )
}
