//! Incremental blob I/O (`vdbeblob.c`): [`Blob`] (`sqlite3_blob`) reads
//! and writes one TEXT or BLOB value of a table row in place, without
//! loading it whole.
//!
//! As in C, a blob handle runs a small program that starts a transaction,
//! opens a cursor on the table and seeks the row; the handle then borrows
//! the program's b-tree cursor.  Changing the row through another cursor
//! invalidates the handle (reads and writes then fail with
//! `SQLITE_ABORT`).
//!
//! Finding the table and column by name, and refusing views, virtual
//! tables, tables without rowid or with generated columns, and (for
//! writing) indexed or foreign-key columns, needs the schema, which comes
//! with Phase 6: until then the caller does it, in the `locate` function
//! given to [`Blob::open`].

use crate::btree::CursorId;
use crate::connection::Connection;
use crate::error::ErrorCode;
use crate::pcache::Pgno;

use super::api::{vdbe_reset, MAX_SCHEMA_RETRY};
use super::cursor::{btree, BtSrc};
use super::opcodes::op;
use super::program::{OpTemplate, Vdbe, P4};
use super::record::serial_type_len;
use super::{ReadyParams, Statement};

/// What [`Blob::open`] needs to know about the table: what
/// `sqlite3LocateTable` and the checks of `sqlite3_blob_open` find.
#[derive(Debug, Clone)]
pub struct BlobTable {
    /// The database the table is in (`iDb`).
    pub i_db: usize,
    /// The table's root page (`pTab->tnum`).
    pub root: Pgno,
    /// Its number of columns (`pTab->nCol`).
    pub n_col: u16,
    /// The column to open (`iCol`).
    pub i_col: u16,
    /// Its name (for `OP_TableLock`).
    pub name: String,
}

/// An open blob (`sqlite3_blob`, C's `Incrblob`).
#[derive(Debug)]
pub struct Blob {
    /// `pStmt`: the program holding the cursor open; `None` once the
    /// handle has been invalidated.
    stmt: Option<Statement>,
    /// `iCol`
    i_col: u16,
    /// `nByte`: the size of the value.
    n_byte: i32,
    /// `iOffset`: where the value starts in the row's payload.
    i_offset: i32,
    /// `pCsr`: the borrowed b-tree cursor.
    cur: Option<(BtSrc, CursorId)>,
}

/// The program after `OP_Init` and `OP_Transaction` (`openBlob`).
const OPEN_BLOB: [OpTemplate; 6] = [
    OpTemplate {
        opcode: op::TABLE_LOCK,
        p1: 0,
        p2: 0,
        p3: 0,
    },
    OpTemplate {
        opcode: op::OPEN_READ,
        p1: 0,
        p2: 0,
        p3: 0,
    },
    // blobSeekToRow() sets r[1] to the rowid.
    OpTemplate {
        opcode: op::NOT_EXISTS,
        p1: 0,
        p2: 5,
        p3: 1,
    },
    OpTemplate {
        opcode: op::COLUMN,
        p1: 0,
        p2: 0,
        p3: 1,
    },
    OpTemplate {
        opcode: op::RESULT_ROW,
        p1: 1,
        p2: 0,
        p3: 0,
    },
    OpTemplate {
        opcode: op::HALT,
        p1: 0,
        p2: 0,
        p3: 0,
    },
];

/// The address of `OP_NotExists` in the program.
const NOT_EXISTS_ADDR: i32 = 4;

impl Blob {
    /// `sqlite3_blob_open`: open the value in row `row` of the column that
    /// `locate` finds, for reading or also for `write`.  `locate` returns
    /// the table, or the error message of why it cannot be opened.  If the
    /// schema changes while opening, `locate` is called again (up to
    /// [`MAX_SCHEMA_RETRY`] times).
    pub fn open(
        db: &mut Connection,
        row: i64,
        write: bool,
        mut locate: impl FnMut(&mut Connection) -> Result<BlobTable, Option<String>>,
    ) -> Result<Blob, ErrorCode> {
        let mut n_attempt = 0;
        let mut err: Option<String>;
        let mut result: Option<Blob>;
        let mut rc;
        loop {
            result = None;
            let t = match locate(db) {
                Ok(t) => t,
                Err(msg) => {
                    err = msg;
                    rc = ErrorCode::ERROR;
                    break;
                }
            };
            let mut v = Vdbe::new();
            let d = &db.dbs[t.i_db];
            v.add_op4_int(
                op::TRANSACTION,
                t.i_db as i32,
                i32::from(write),
                d.schema_cookie,
                d.generation,
            );
            v.change_p5(1);
            let base = v.add_op_list(&OPEN_BLOB);
            debug_assert_eq!(base, 2);
            v.uses_btree(t.i_db);
            let a = base as usize;
            v.ops[a].p1 = t.i_db as i32;
            v.ops[a].p2 = t.root as i32;
            v.ops[a].p3 = i32::from(write);
            v.ops[a].p4 = P4::Str(t.name.clone().into_bytes());
            if write {
                v.ops[a + 1].opcode = op::OPEN_WRITE;
            }
            v.ops[a + 1].p2 = t.root as i32;
            v.ops[a + 1].p3 = t.i_db as i32;
            // One column more than the table has: reading it (always NULL)
            // parses the whole header without I/O.
            v.ops[a + 1].p4 = P4::Int32(i32::from(t.n_col) + 1);
            v.ops[a + 3].p2 = i32::from(t.n_col);
            v.make_ready(ReadyParams {
                n_mem: 1,
                n_tab: 1,
                ..Default::default()
            });
            let mut b = Blob {
                stmt: Some(Statement::new(v, db)),
                i_col: t.i_col,
                n_byte: 0,
                i_offset: 0,
                cur: None,
            };
            let (r, e) = b.seek_to_row(db, row);
            rc = r;
            err = e;
            result = Some(b);
            n_attempt += 1;
            if n_attempt >= MAX_SCHEMA_RETRY || rc != ErrorCode::SCHEMA {
                break;
            }
        }
        // blob_open_out
        let out = if rc == ErrorCode::OK {
            result
        } else {
            if let Some(st) = result.and_then(|b| b.stmt) {
                // sqlite3VdbeFinalize
                let mut v = st.into_vdbe();
                vdbe_reset(&mut v, db);
            }
            None
        };
        db.error_with_opt_msg(rc, err.as_deref());
        let rc = db.api_exit(rc);
        out.ok_or(rc)
    }

    /// `blobSeekToRow`: run the program to row `row`.  On failure the
    /// program is finished and the handle is invalid.  Returns the code and
    /// an error message.
    fn seek_to_row(&mut self, db: &mut Connection, row: i64) -> (ErrorCode, Option<String>) {
        let st = self.stmt.as_mut().expect("a valid handle");
        st.vdbe_mut().mem[1].set_int(row);
        let mut rc = if st.vdbe().pc > NOT_EXISTS_ADDR {
            // Paused at OP_ResultRow: back up to the seek.
            let v = st.vdbe_mut();
            v.pc = NOT_EXISTS_ADDR;
            v.exec(db)
        } else {
            match st.step(db) {
                Ok(super::Step::Row) => ErrorCode::ROW,
                Ok(super::Step::Done) => ErrorCode::DONE,
                Err(e) => e,
            }
        };
        let mut err = None;
        if rc == ErrorCode::ROW {
            let c = st.vdbe().cursors[0].as_ref().expect("the cursor");
            let i = usize::from(self.i_col);
            let ty = if c.n_hdr_parsed as usize > i {
                c.a_type[i]
            } else {
                0
            };
            if ty < 12 {
                err = Some(format!(
                    "cannot open value of type {}",
                    match ty {
                        0 => "null",
                        7 => "real",
                        _ => "integer",
                    }
                ));
                rc = ErrorCode::ERROR;
                self.stmt.take().expect("open").finalize(db);
            } else {
                self.i_offset = c.a_offset[i] as i32;
                self.n_byte = serial_type_len(ty) as i32;
                let (src, cur) = c.bt_cursor().expect("a b-tree cursor");
                self.cur = Some((src, cur));
                let v = st.vdbe_mut();
                btree(&mut db.dbs, &mut v.ephemerals, src).incrblob_cursor(cur);
            }
        }
        if rc == ErrorCode::ROW {
            rc = ErrorCode::OK;
        } else if let Some(st) = self.stmt.take() {
            rc = st.finalize(db);
            if rc == ErrorCode::OK {
                err = Some(format!("no such rowid: {row}"));
                rc = ErrorCode::ERROR;
            } else {
                err = Some(String::from_utf8_lossy(&db.errmsg()).into_owned());
            }
        }
        (rc, err)
    }

    /// `sqlite3_blob_close`: finish the program, committing if it was the
    /// last statement of an automatic transaction.
    pub fn close(self, db: &mut Connection) -> ErrorCode {
        match self.stmt {
            Some(st) => st.finalize(db),
            None => ErrorCode::OK,
        }
    }

    /// `blobReadWrite`
    fn read_write(
        &mut self,
        db: &mut Connection,
        n: usize,
        offset: i32,
        f: impl FnOnce(&mut crate::btree::Btree, CursorId, u32) -> crate::error::Result<()>,
    ) -> ErrorCode {
        let rc = if offset < 0 || i64::from(offset) + n as i64 > i64::from(self.n_byte) {
            // Out of range: a transient error.
            ErrorCode::ERROR
        } else if let Some(st) = self.stmt.as_mut() {
            let (src, cur) = self.cur.expect("a valid handle has a cursor");
            let v = st.vdbe_mut();
            let bt = btree(&mut db.dbs, &mut v.ephemerals, src);
            let rc = match f(bt, cur, (offset + self.i_offset) as u32) {
                Ok(()) => ErrorCode::OK,
                Err(e) => e,
            };
            if rc == ErrorCode::ABORT {
                // sqlite3VdbeFinalize
                let mut v = self.stmt.take().expect("open").into_vdbe();
                vdbe_reset(&mut v, db);
                self.cur = None;
            } else {
                v.rc = rc;
            }
            rc
        } else {
            // Already invalidated.
            ErrorCode::ABORT
        };
        db.error(rc);
        db.api_exit(rc)
    }

    /// `sqlite3_blob_read`: fill `buf` from `offset` bytes into the value.
    pub fn read(&mut self, db: &mut Connection, buf: &mut [u8], offset: i32) -> ErrorCode {
        let n = buf.len();
        self.read_write(db, n, offset, |bt, c, off| bt.payload_checked(c, off, buf))
    }

    /// `sqlite3_blob_write`: overwrite the value from `offset` with `data`
    /// (the size of a value cannot change).
    pub fn write(&mut self, db: &mut Connection, data: &[u8], offset: i32) -> ErrorCode {
        self.read_write(db, data.len(), offset, |bt, c, off| {
            bt.put_data(c, off, data)
        })
    }

    /// `sqlite3_blob_bytes`: the size of the value (0 once the handle is
    /// invalid).
    pub fn bytes(&self) -> i32 {
        if self.stmt.is_some() {
            self.n_byte
        } else {
            0
        }
    }

    /// `sqlite3_blob_reopen`: move the handle to row `row` of the same
    /// table and column.  On failure the handle becomes invalid.
    pub fn reopen(&mut self, db: &mut Connection, row: i64) -> ErrorCode {
        let rc = match self.stmt.as_mut() {
            None => ErrorCode::ABORT,
            Some(st) => {
                st.vdbe_mut().rc = ErrorCode::OK;
                let (rc, err) = self.seek_to_row(db, row);
                if rc != ErrorCode::OK {
                    self.cur = None;
                    db.error_with_opt_msg(rc, err.as_deref());
                }
                rc
            }
        };
        db.api_exit(rc)
    }
}

impl Connection {
    /// `sqlite3_blob_open`: open the value of column `column` in row `row`
    /// of table `table` (of database `z_db`, or found as an SQL name would
    /// be), for reading or also for `write`.
    pub fn blob_open(
        &mut self,
        z_db: Option<&str>,
        table: &str,
        column: &str,
        row: i64,
        write: bool,
    ) -> Result<Blob, ErrorCode> {
        Blob::open(self, row, write, |db| {
            use crate::sql::parse::Parse;
            let mut p = Parse::new(db, b"");
            let found = crate::sql::build::locate_table(
                &mut p,
                0,
                table.as_bytes(),
                z_db.map(str::as_bytes),
            );
            let tab = found.and_then(|(i, n)| p.db.located_table(i, &n).cloned());
            let msg = |p: &mut Parse, m: String| {
                p.error_msg(m);
            };
            let tab = match tab {
                Some(t) if t.is_virtual() => {
                    msg(&mut p, format!("cannot open virtual table: {table}"));
                    None
                }
                Some(t) if !t.has_rowid() => {
                    msg(&mut p, format!("cannot open table without rowid: {table}"));
                    None
                }
                Some(t) if t.tab_flags & crate::sql::schema::tf::HAS_GENERATED != 0 => {
                    msg(
                        &mut p,
                        format!("cannot open table with generated columns: {table}"),
                    );
                    None
                }
                Some(t) if t.is_view() => {
                    msg(&mut p, format!("cannot open view: {table}"));
                    None
                }
                t => t,
            };
            let tab = match tab {
                Some(t) if !(t.i_db == 1 && crate::sql::build::open_temp_database(&mut p)) => t,
                _ => {
                    let m = p
                        .z_err_msg
                        .take()
                        .map(|m| String::from_utf8_lossy(&m).into_owned());
                    return Err(m);
                }
            };
            drop(p);
            let Some(i_col) = tab.column_index(column.as_bytes()) else {
                return Err(Some(format!("no such column: \"{column}\"")));
            };
            if write {
                let mut fault = None;
                if db.flags & crate::connection::flags::FOREIGN_KEYS != 0
                    && tab
                        .fkeys()
                        .iter()
                        .any(|fk| fk.cols.iter().any(|c| c.0 == i_col as i32))
                {
                    fault = Some("foreign key");
                }
                for x in &tab.indexes {
                    if x.ai_column[..usize::from(x.n_key_col)]
                        .iter()
                        .any(|&c| c == i_col as i16 || c == crate::sql::schema::XN_EXPR)
                    {
                        fault = Some("indexed");
                    }
                }
                if let Some(f) = fault {
                    return Err(Some(format!("cannot open {f} column for writing")));
                }
            }
            Ok(BlobTable {
                i_db: tab.i_db,
                root: tab.tnum,
                n_col: tab.cols.len() as u16,
                i_col: i_col as u16,
                name: String::from_utf8_lossy(&tab.name).into_owned(),
            })
        })
    }
}
