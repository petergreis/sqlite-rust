//! The prepared-statement interface (`vdbeapi.c`): [`Statement`]
//! (`sqlite3_stmt`) with stepping, resetting, binding and reading columns;
//! the `sqlite3_value_*` accessors on [`Mem`]; and what the compiler calls
//! to describe a statement (column names, parameter names, the SQL text).
//!
//! A statement does not hold its connection: each call that needs one
//! takes it, as `&mut Connection`.  A statement must be finished with
//! [`Statement::finalize`] on its connection (dropping a running statement
//! leaves the connection counting it as active).
//!
//! The connection keeps the result of the last call (`errcode`, `errmsg`)
//! as C does, and these functions update it the same way, including C's
//! quirks: `sqlite3_bind_int64` leaves the error code alone on success
//! while the other binds clear it, and a message can outlive its code.

use std::any::Any;
use std::sync::Arc;

use crate::connection::{flags as dbflags, limit, Connection};
use crate::error::ErrorCode;
use crate::utf::Encoding;

use super::exec::Step;
use super::mem::{flags as mf, MemObject, PointerValue};
use super::program::{ListRow, Lister, State, Vdbe};
use super::Mem;

/// `SQLITE_PREPARE_*` flags.
pub mod prep {
    /// `SQLITE_PREPARE_PERSISTENT`
    pub const PERSISTENT: u8 = 0x01;
    /// `SQLITE_PREPARE_NORMALIZE`
    pub const NORMALIZE: u8 = 0x02;
    /// `SQLITE_PREPARE_NO_VTAB`
    pub const NO_VTAB: u8 = 0x04;
    /// `SQLITE_PREPARE_DONT_LOG`
    pub const DONT_LOG: u8 = 0x10;
    /// `SQLITE_PREPARE_FROM_DDL`
    pub const FROM_DDL: u8 = 0x20;
    /// `SQLITE_PREPARE_MASK`: the public flags.
    pub const MASK: u8 = 0x3f;
    /// `SQLITE_PREPARE_SAVESQL`: keep the SQL (`sqlite3_prepare_v2` and
    /// `_v3`), which lets the statement be prepared again when it expires
    /// and makes `sqlite3_step` return the real error code.
    pub const SAVESQL: u8 = 0x80;
}

/// `SQLITE_STMTSTATUS_*`: the counters of [`Statement::status`].
pub mod stmtstatus {
    #![allow(missing_docs)]
    pub const FULLSCAN_STEP: i32 = 1;
    pub const SORT: i32 = 2;
    pub const AUTOINDEX: i32 = 3;
    pub const VM_STEP: i32 = 4;
    pub const REPREPARE: i32 = 5;
    pub const RUN: i32 = 6;
    pub const FILTER_MISS: i32 = 7;
    pub const FILTER_HIT: i32 = 8;
    pub const MEMUSED: i32 = 99;
}

/// `COLNAME_*`: the kinds of column name.
pub mod colname {
    /// `COLNAME_NAME`: `sqlite3_column_name`
    pub const NAME: usize = 0;
    /// `COLNAME_DECLTYPE`: `sqlite3_column_decltype`
    pub const DECLTYPE: usize = 1;
    /// `COLNAME_DATABASE`: `sqlite3_column_database_name`
    pub const DATABASE: usize = 2;
    /// `COLNAME_TABLE`: `sqlite3_column_table_name`
    pub const TABLE: usize = 3;
    /// `COLNAME_COLUMN`: `sqlite3_column_origin_name`
    pub const COLUMN: usize = 4;
    /// `COLNAME_N`
    pub const N: usize = 5;
}

/// `SQLITE_MAX_SCHEMA_RETRY`: how many times `sqlite3_step` prepares an
/// expired statement again before giving up.
pub const MAX_SCHEMA_RETRY: i32 = 50;

/// The column names of `EXPLAIN` (8) and `EXPLAIN QUERY PLAN` (4)
/// (`azExplainColNames8`).
const EXPLAIN_COL_NAMES: [&str; 12] = [
    "addr", "opcode", "p1", "p2", "p3", "p4", "p5", "comment", "id", "parent", "notused", "detail",
];

// ---------------------------------------------------------------------
// What the compiler records on a program
// ---------------------------------------------------------------------

impl Vdbe {
    /// `sqlite3VdbeSetNumCols`: the statement returns `n` columns.
    pub fn set_num_cols(&mut self, n: u16) {
        self.n_res_alloc = n;
        self.n_res_column = n;
        self.col_names = vec![None; usize::from(n) * colname::N];
    }

    /// `sqlite3VdbeSetColName`: name `var` (a [`colname`] kind) of column
    /// `idx`.
    pub fn set_col_name(&mut self, idx: usize, var: usize, name: impl Into<Vec<u8>>) {
        let i = idx + var * usize::from(self.n_res_alloc);
        self.col_names[i] = Some(name.into());
    }

    /// `sqlite3VdbeSetSql`: remember the SQL and the prepare flags.
    pub fn set_sql(&mut self, sql: &[u8], prep_flags: u8) {
        self.prep_flags = prep_flags;
        if prep_flags & prep::SAVESQL == 0 {
            self.expmask = 0;
            self.smimask = 0;
        }
        self.sql = Some(sql.to_vec());
    }

    /// `sqlite3VdbeReprepareOnBind`: a new value for parameter `i_var`
    /// (1-based) may change the best plan; with `small_int`, only a change
    /// into or out of the integers 0 and 1 does.
    pub fn reprepare_on_bind(&mut self, i_var: i32, small_int: bool) {
        let m = var_bit(i_var - 1);
        if small_int {
            if self.expmask & m == 0 {
                self.smimask |= m;
            }
        } else {
            self.smimask &= !m;
        }
        self.expmask |= m;
    }

    /// Take up an expiry of the connection's statements that happened since
    /// this statement last looked (C marks every statement at once).
    pub fn sync_expiry(&mut self, db: &Connection) {
        if self.expire_seen != db.expire_gen {
            self.expire_seen = db.expire_gen;
            self.expired = db.expire_code + 1;
        }
    }

    /// `sqlite3VdbeResetStepResult`
    pub fn reset_step_result(&mut self) {
        self.rc = ErrorCode::OK;
    }
}

/// The `expmask` bit of 0-based parameter `i`: parameters past 31 share
/// the top bit.
fn var_bit(i: i32) -> u32 {
    if i >= 31 {
        0x8000_0000
    } else {
        1u32 << i
    }
}

/// `checkProfileCallback`: report a finished run's time to the profile
/// callbacks (`invokeProfileCallback`).
fn check_profile(v: &mut Vdbe, db: &mut Connection) {
    if v.start_time > 0 {
        let now = db.vfs.current_time_i64().unwrap_or(v.start_time);
        let nanos = (now - v.start_time) * 1_000_000;
        db.trace_profile(v, nanos);
        v.start_time = 0;
    }
}

/// `sqlite3VdbeTransferError`: copy the statement's error to the
/// connection; returns the statement's code.
pub fn transfer_error(v: &Vdbe, db: &mut Connection) -> ErrorCode {
    let rc = v.rc;
    if let Some(m) = &v.err_msg {
        let too_big = m.len() as i64 > i64::from(db.limit(limit::LENGTH));
        let e = db.err.get_or_insert_with(Mem::null);
        if too_big {
            // sqlite3ValueSetStr fails with SQLITE_TOOBIG, leaving NULL.
            e.set_null();
        } else {
            e.set_str(m, Some(Encoding::Utf8));
            e.flags |= mf::TERM;
        }
    } else if let Some(e) = &mut db.err {
        e.set_null();
    }
    db.err_code = rc;
    db.err_byte_offset = -1;
    rc
}

/// `sqlite3VdbeReset`: halt if running, pass the result to the
/// connection, and forget the error message.  Returns the result code,
/// masked.
pub fn vdbe_reset(v: &mut Vdbe, db: &mut Connection) -> ErrorCode {
    if v.state == State::Run {
        v.halt(db);
    }
    if v.pc >= 0 {
        if db.err.is_some() || v.err_msg.is_some() {
            transfer_error(v, db);
        } else {
            db.err_code = v.rc;
        }
    }
    v.err_msg = None;
    v.result_row = None;
    db.mask(v.rc)
}

// ---------------------------------------------------------------------
// Statements
// ---------------------------------------------------------------------

/// A prepared statement (`sqlite3_stmt`).
#[derive(Debug)]
pub struct Statement {
    v: Vdbe,
}

impl Statement {
    /// A statement running the prepared program `v` on `db` (the end of
    /// `sqlite3_prepare`).
    pub fn new(mut v: Vdbe, db: &Connection) -> Statement {
        v.expire_seen = db.expire_gen;
        Statement { v }
    }

    /// The program.
    pub fn vdbe(&self) -> &Vdbe {
        &self.v
    }

    /// The program, to change.
    pub fn vdbe_mut(&mut self) -> &mut Vdbe {
        &mut self.v
    }

    /// The program, giving up the statement.
    pub fn into_vdbe(self) -> Vdbe {
        self.v
    }

    /// `sqlite3_finalize`: finish and free the statement.  Returns the
    /// result of its last run.
    pub fn finalize(mut self, db: &mut Connection) -> ErrorCode {
        check_profile(&mut self.v, db);
        let rc = vdbe_reset(&mut self.v, db);
        drop(self);
        db.api_exit(rc)
    }

    /// `sqlite3_reset`: back to the start, keeping the bindings.  Returns
    /// the result of the last run.
    pub fn reset(&mut self, db: &mut Connection) -> ErrorCode {
        check_profile(&mut self.v, db);
        let rc = vdbe_reset(&mut self.v, db);
        self.v.rewind();
        db.api_exit(rc)
    }

    /// `sqlite3_step`: run to the next row or the end, preparing the
    /// statement again (up to [`MAX_SCHEMA_RETRY`] times) when it has
    /// expired.  The error code is the real one for statements prepared
    /// with [`prep::SAVESQL`], else `SQLITE_ERROR` (the real code then
    /// comes from [`reset`](Self::reset)).
    pub fn step(&mut self, db: &mut Connection) -> Result<Step, ErrorCode> {
        let n = i32::from(db.n_fp_digit);
        super::mem::with_fp_digits(n, || self.step_digits(db))
    }

    fn step_digits(&mut self, db: &mut Connection) -> Result<Step, ErrorCode> {
        let mut cnt = 0;
        let rc = loop {
            let rc = self.step_once(db);
            if rc != ErrorCode::SCHEMA || cnt >= MAX_SCHEMA_RETRY {
                break rc;
            }
            cnt += 1;
            let saved_pc = self.v.pc;
            let r = self.reprepare(db);
            if r != ErrorCode::OK {
                self.v.err_msg = db.err.as_ref().and_then(|e| {
                    let mut e = e.clone();
                    e.value_text(Encoding::Utf8).map(<[u8]>::to_vec)
                });
                let rc = db.api_exit(r);
                self.v.rc = rc;
                break rc;
            }
            self.reset(db);
            if saved_pc >= 0 {
                self.v.min_write_file_format = 254;
            }
        };
        match rc {
            ErrorCode::ROW => Ok(Step::Row),
            ErrorCode::DONE => Ok(Step::Done),
            e => Err(e),
        }
    }

    /// `sqlite3Step`: one try.
    fn step_once(&mut self, db: &mut Connection) -> ErrorCode {
        self.v.sync_expiry(db);
        if self.v.state != State::Run {
            if self.v.state == State::Halt {
                self.reset(db);
            }
            debug_assert_eq!(self.v.state, State::Ready);
            if self.v.expired != 0 {
                self.v.rc = ErrorCode::SCHEMA;
                let mut rc = ErrorCode::ERROR;
                if self.v.prep_flags & prep::SAVESQL != 0 {
                    rc = transfer_error(&self.v, db);
                }
                return db.mask(rc);
            }
            if db.n_vdbe_active == 0 {
                db.interrupt.clear();
            }
            if db.m_trace & (super::trace::TRACE_PROFILE | super::trace::TRACE_XPROFILE) != 0
                && db.init.busy == 0
                && self.v.sql.is_some()
            {
                self.v.start_time = db.vfs.current_time_i64().unwrap_or(0);
            }
            db.n_vdbe_active += 1;
            if !self.v.read_only {
                db.n_vdbe_write += 1;
            }
            if self.v.is_reader {
                db.n_vdbe_read += 1;
            }
            self.v.pc = 0;
            self.v.state = State::Run;
        }
        let mut rc = if self.v.list_mode != 0 {
            self.list(db)
        } else {
            db.n_vdbe_exec += 1;
            let rc = self.v.exec(db);
            db.n_vdbe_exec -= 1;
            rc
        };
        if rc == ErrorCode::ROW {
            db.err_code = ErrorCode::ROW;
            return ErrorCode::ROW;
        }
        check_profile(&mut self.v, db);
        self.v.result_row = None;
        if rc == ErrorCode::DONE && db.auto_commit {
            self.v.rc = db.do_wal_callbacks();
            if self.v.rc != ErrorCode::OK {
                rc = ErrorCode::ERROR;
            }
        } else if rc != ErrorCode::DONE && self.v.prep_flags & prep::SAVESQL != 0 {
            rc = transfer_error(&self.v, db);
        }
        db.err_code = rc;
        if self.v.rc == ErrorCode::IOERR_NOMEM {
            // sqlite3ApiExit turns it into SQLITE_NOMEM.
            db.error(ErrorCode::NOMEM);
            self.v.rc = ErrorCode::NOMEM;
            if self.v.prep_flags & prep::SAVESQL != 0 {
                rc = self.v.rc;
            }
        }
        db.mask(rc)
    }

    /// `sqlite3VdbeList`: the next row of an `EXPLAIN` listing.
    fn list(&mut self, db: &mut Connection) -> ErrorCode {
        let v = &mut self.v;
        for m in &mut v.mem[1..9] {
            m.set_null();
        }
        let (mode, comments) = (v.list_mode, v.comments);
        let lister = v.lister.get_or_insert_with(|| {
            let mut l = Lister::new(mode, db.flags & dbflags::TRIGGER_EQP != 0);
            l.comments = comments;
            l
        });
        let Some(row) = lister.next_row(&v.ops) else {
            v.rc = ErrorCode::OK;
            return ErrorCode::DONE;
        };
        v.pc = lister.pc;
        if db.interrupt.is_interrupted() {
            v.rc = ErrorCode::INTERRUPT;
            v.set_error(ErrorCode::INTERRUPT.errstr());
            return ErrorCode::ERROR;
        }
        let text = |z: Option<Vec<u8>>| match z {
            Some(z) => {
                let mut m = Mem::from_text(&z, Encoding::Utf8);
                m.flags |= mf::TERM;
                m
            }
            None => Mem::null(),
        };
        let m = &mut v.mem;
        match row {
            ListRow::Plan {
                id,
                parent,
                notused,
                detail,
            } => {
                m[1].set_int(id.into());
                m[2].set_int(parent.into());
                m[3].set_int(notused.into());
                m[4] = text(detail);
            }
            ListRow::Op {
                addr,
                opcode,
                p1,
                p2,
                p3,
                p4,
                p5,
                comment,
            } => {
                m[1].set_int(addr.into());
                m[2] = text(Some(opcode.as_bytes().to_vec()));
                m[2].flags |= mf::STATIC;
                m[3].set_int(p1.into());
                m[4].set_int(p2.into());
                m[5].set_int(p3.into());
                m[7].set_int(p5.into());
                m[8] = text(comment);
                m[6] = text(p4);
            }
        }
        v.result_row = Some((1, usize::from(v.n_res_column)));
        v.rc = ErrorCode::OK;
        ErrorCode::ROW
    }

    /// `sqlite3Reprepare`: compile the SQL again with the connection's
    /// [`Preparer`](crate::connection::Preparer), keeping the bindings and
    /// counters.
    fn reprepare(&mut self, db: &mut Connection) -> ErrorCode {
        let sql = self.v.sql.clone().unwrap_or_default();
        let Some(hook) = db.preparer.clone() else {
            db.error_with_msg(ErrorCode::ERROR, "no SQL compiler");
            return ErrorCode::ERROR;
        };
        let new = match hook.0.prepare(db, &sql, self.v.prep_flags, Some(&self.v)) {
            Ok(n) => n,
            Err(rc) => return rc,
        };
        let mut old = std::mem::replace(&mut self.v, new);
        // sqlite3VdbeSwap: the handle keeps its SQL, flags and counters.
        let v = &mut self.v;
        v.sql = old.sql.take();
        v.expmask |= old.expmask;
        v.smimask |= old.smimask;
        v.prep_flags = old.prep_flags;
        v.counters = old.counters;
        let k = stmtstatus::REPREPARE as usize;
        v.counters[k] = v.counters[k].wrapping_add(1);
        v.expire_seen = db.expire_gen;
        // sqlite3TransferBindings
        for (to, from) in v.vars.iter_mut().zip(old.vars.iter_mut()) {
            *to = std::mem::take(from);
        }
        old.reset_step_result();
        // sqlite3VdbeFinalize of the old program.
        vdbe_reset(&mut old, db);
        ErrorCode::OK
    }

    // ---- Bindings ----

    /// `vdbeUnbind`: check that parameter `i` (0-based) can be bound, note
    /// whether the new value expires the statement, and make it NULL.
    fn unbind(&mut self, db: &mut Connection, i: u32) -> ErrorCode {
        let v = &mut self.v;
        v.sync_expiry(db);
        if v.state != State::Ready {
            db.error(ErrorCode::MISUSE);
            return ErrorCode::MISUSE;
        }
        if i >= v.vars.len() as u32 {
            db.error(ErrorCode::RANGE);
            return ErrorCode::RANGE;
        }
        let m = var_bit(i.min(31) as i32);
        if v.expmask & m != 0 {
            // With the smimask bit set too, only when the value replaced
            // was the integer 0 or 1.
            let var = &v.vars[i as usize];
            if v.smimask == 0
                || v.smimask & m == 0
                || (var.flags & mf::INT != 0 && (0..=1).contains(&var.i))
            {
                v.expired = 1;
            }
        }
        v.vars[i as usize] = Mem::null();
        db.err_code = ErrorCode::OK;
        ErrorCode::OK
    }

    /// `bindText`: bind text in `enc`, or a blob (`None`).
    fn bind_text_enc(
        &mut self,
        db: &mut Connection,
        i: i32,
        z: &[u8],
        enc: Option<Encoding>,
    ) -> ErrorCode {
        let mut rc = self.unbind(db, (i - 1) as u32);
        if rc != ErrorCode::OK {
            return rc;
        }
        let var = &mut self.v.vars[(i - 1) as usize];
        if z.len() as i64 > i64::from(db.limit(limit::LENGTH)) {
            var.set_null();
            rc = ErrorCode::TOOBIG;
        } else {
            var.set_str(z, enc);
            match enc {
                Some(_) => var.change_encoding(db.enc),
                None => var.enc = db.enc,
            }
        }
        if rc != ErrorCode::OK {
            db.error(rc);
            rc = db.api_exit(rc);
        }
        rc
    }

    /// `sqlite3_bind_blob`: bind parameter `i` (1-based) to a blob.
    pub fn bind_blob(&mut self, db: &mut Connection, i: i32, z: &[u8]) -> ErrorCode {
        self.bind_text_enc(db, i, z, None)
    }

    /// `sqlite3_bind_text`: bind UTF-8 text.
    pub fn bind_text(&mut self, db: &mut Connection, i: i32, z: &[u8]) -> ErrorCode {
        self.bind_text_enc(db, i, z, Some(Encoding::Utf8))
    }

    /// `sqlite3_bind_text16`: bind native-order UTF-16 text (an odd last
    /// byte is ignored; a byte-order mark is honoured).
    pub fn bind_text16(&mut self, db: &mut Connection, i: i32, z: &[u8]) -> ErrorCode {
        let n = z.len() & !1;
        self.bind_text_enc(db, i, &z[..n], Some(Encoding::UTF16_NATIVE))
    }

    /// `sqlite3_bind_text64`: bind text in `enc`.
    pub fn bind_text64(
        &mut self,
        db: &mut Connection,
        i: i32,
        z: &[u8],
        enc: Encoding,
    ) -> ErrorCode {
        let n = if enc == Encoding::Utf8 {
            z.len()
        } else {
            z.len() & !1
        };
        self.bind_text_enc(db, i, &z[..n], Some(enc))
    }

    /// `sqlite3_bind_double`: a NaN binds NULL.
    pub fn bind_double(&mut self, db: &mut Connection, i: i32, r: f64) -> ErrorCode {
        let rc = self.unbind(db, (i - 1) as u32);
        if rc == ErrorCode::OK {
            self.v.vars[(i - 1) as usize].set_double(r);
        }
        rc
    }

    /// `sqlite3_bind_int`
    pub fn bind_int(&mut self, db: &mut Connection, i: i32, x: i32) -> ErrorCode {
        self.bind_int64(db, i, x.into())
    }

    /// `sqlite3_bind_int64`.  Unlike the other binds it does not clear the
    /// connection's error code.
    pub fn bind_int64(&mut self, db: &mut Connection, i: i32, x: i64) -> ErrorCode {
        let v = &mut self.v;
        v.sync_expiry(db);
        if v.state != State::Ready {
            db.error(ErrorCode::MISUSE);
            return ErrorCode::MISUSE;
        }
        if i <= 0 || i > v.vars.len() as i32 {
            db.error(ErrorCode::RANGE);
            return ErrorCode::RANGE;
        }
        let i = (i - 1) as usize;
        let var = &v.vars[i];
        let m = if i >= 32 { 0x8000_0000 } else { 1u32 << i };
        if v.expmask & m != 0 {
            let small = |x: i64| (0..=1).contains(&x);
            if v.smimask & m != 0 {
                // Only a move into or out of {0, 1} matters.
                if (var.flags & mf::INT != 0 && small(var.i)) != small(x) {
                    v.expired = 1;
                }
            } else if var.flags & mf::INT == 0 || x != var.i {
                v.expired = 1;
            }
        }
        v.vars[i] = Mem::from_int(x);
        ErrorCode::OK
    }

    /// `sqlite3_bind_null`
    pub fn bind_null(&mut self, db: &mut Connection, i: i32) -> ErrorCode {
        self.unbind(db, (i - 1) as u32)
    }

    /// `sqlite3_bind_pointer`: bind a pointer that SQL sees as NULL and
    /// that functions can take back with [`Mem::value_pointer`] and the
    /// same `ptype`.
    pub fn bind_pointer(
        &mut self,
        db: &mut Connection,
        i: i32,
        value: Arc<dyn Any + Send + Sync>,
        ptype: &str,
    ) -> ErrorCode {
        let rc = self.unbind(db, (i - 1) as u32);
        if rc == ErrorCode::OK {
            self.v.vars[(i - 1) as usize].set_pointer(value, ptype);
        }
        rc
    }

    /// `sqlite3_bind_value`: bind a copy of `value`.
    pub fn bind_value(&mut self, db: &mut Connection, i: i32, value: &Mem) -> ErrorCode {
        match value.value_type() {
            super::mem::datatype::INTEGER => self.bind_int64(db, i, value.i),
            super::mem::datatype::FLOAT => {
                let r = if value.flags & mf::REAL != 0 {
                    value.r
                } else {
                    value.i as f64
                };
                self.bind_double(db, i, r)
            }
            super::mem::datatype::BLOB => {
                if value.flags & mf::ZERO != 0 {
                    self.bind_zeroblob(db, i, value.n_zero)
                } else {
                    self.bind_blob(db, i, &value.z)
                }
            }
            super::mem::datatype::TEXT => self.bind_text_enc(db, i, &value.z, Some(value.enc)),
            _ => self.bind_null(db, i),
        }
    }

    /// `sqlite3_bind_zeroblob`: `n` zero bytes (none if negative).
    pub fn bind_zeroblob(&mut self, db: &mut Connection, i: i32, n: i32) -> ErrorCode {
        let rc = self.unbind(db, (i - 1) as u32);
        if rc == ErrorCode::OK {
            self.v.vars[(i - 1) as usize].set_zero_blob(n);
        }
        rc
    }

    /// `sqlite3_bind_zeroblob64`: as [`bind_zeroblob`](Self::bind_zeroblob),
    /// failing with `SQLITE_TOOBIG` (without recording it) past the length
    /// limit.
    pub fn bind_zeroblob64(&mut self, db: &mut Connection, i: i32, n: u64) -> ErrorCode {
        let rc = if n > db.limit(limit::LENGTH) as u64 {
            ErrorCode::TOOBIG
        } else {
            self.bind_zeroblob(db, i, n as i32)
        };
        db.api_exit(rc)
    }

    /// `sqlite3_clear_bindings`: make every parameter NULL.
    pub fn clear_bindings(&mut self, db: &Connection) -> ErrorCode {
        self.v.sync_expiry(db);
        for m in &mut self.v.vars {
            *m = Mem::null();
        }
        if self.v.expmask != 0 {
            self.v.expired = 1;
        }
        ErrorCode::OK
    }

    /// `sqlite3_bind_parameter_count`: the largest parameter number.
    pub fn bind_parameter_count(&self) -> i32 {
        self.v.vars.len() as i32
    }

    /// `sqlite3_bind_parameter_name`: the name of parameter `i` (with its
    /// `?`, `:`, `@` or `$`), or `None` for a nameless one.
    pub fn bind_parameter_name(&self, i: i32) -> Option<&[u8]> {
        self.v
            .var_names
            .iter()
            .find(|(n, _)| *n == i)
            .map(|(_, z)| z.as_slice())
    }

    /// `sqlite3_bind_parameter_index`: the number of the parameter called
    /// `name`, or 0.
    pub fn bind_parameter_index(&self, name: &[u8]) -> i32 {
        self.v
            .var_names
            .iter()
            .find(|(_, z)| z == name)
            .map_or(0, |(n, _)| *n)
    }

    /// `sqlite3_transfer_bindings`: move the bindings of `from` to `to`
    /// (both must have the same number of parameters).
    pub fn transfer_bindings(
        db: &Connection,
        from: &mut Statement,
        to: &mut Statement,
    ) -> ErrorCode {
        if from.v.vars.len() != to.v.vars.len() {
            return ErrorCode::ERROR;
        }
        from.v.sync_expiry(db);
        to.v.sync_expiry(db);
        if to.v.expmask != 0 {
            to.v.expired = 1;
        }
        if from.v.expmask != 0 {
            from.v.expired = 1;
        }
        for (t, f) in to.v.vars.iter_mut().zip(from.v.vars.iter_mut()) {
            *t = std::mem::take(f);
        }
        ErrorCode::OK
    }

    // ---- Results ----

    /// `sqlite3_column_count`: the columns a row has.
    pub fn column_count(&self) -> i32 {
        i32::from(self.v.n_res_column)
    }

    /// `sqlite3_data_count`: the columns of the current row (0 without a
    /// row).
    pub fn data_count(&self) -> i32 {
        if self.v.result_row.is_some() {
            i32::from(self.v.n_res_column)
        } else {
            0
        }
    }

    /// `columnMem` and `columnMallocFailure` around `f`: column `i` of the
    /// row, or a NULL with `SQLITE_RANGE` recorded.
    fn with_column<R>(&mut self, db: &mut Connection, i: i32, f: impl FnOnce(&mut Mem) -> R) -> R {
        let r = match self.v.result_row {
            Some((a, _)) if i >= 0 && i < i32::from(self.v.n_res_column) => {
                let m = &mut self.v.mem[a + i as usize];
                super::mem::with_fp_digits(i32::from(db.n_fp_digit), || f(m))
            }
            _ => {
                db.error(ErrorCode::RANGE);
                f(&mut Mem::null())
            }
        };
        self.v.rc = db.api_exit(self.v.rc);
        r
    }

    /// `sqlite3_column_blob`: the value as a blob (`None` for NULL or an
    /// empty value).
    pub fn column_blob(&mut self, db: &mut Connection, i: i32) -> Option<Vec<u8>> {
        self.with_column(db, i, |m| m.value_blob().map(<[u8]>::to_vec))
    }

    /// `sqlite3_column_bytes`: the length of the value as UTF-8 text or a
    /// blob.
    pub fn column_bytes(&mut self, db: &mut Connection, i: i32) -> i32 {
        self.with_column(db, i, |m| m.value_bytes(Encoding::Utf8))
    }

    /// `sqlite3_column_bytes16`: the length as UTF-16 text.
    pub fn column_bytes16(&mut self, db: &mut Connection, i: i32) -> i32 {
        self.with_column(db, i, |m| m.value_bytes(Encoding::UTF16_NATIVE))
    }

    /// `sqlite3_column_double`
    pub fn column_double(&mut self, db: &mut Connection, i: i32) -> f64 {
        self.with_column(db, i, |m| m.real_value())
    }

    /// `sqlite3_column_int`
    pub fn column_int(&mut self, db: &mut Connection, i: i32) -> i32 {
        self.with_column(db, i, |m| m.int_value() as i32)
    }

    /// `sqlite3_column_int64`
    pub fn column_int64(&mut self, db: &mut Connection, i: i32) -> i64 {
        self.with_column(db, i, |m| m.int_value())
    }

    /// `sqlite3_column_text`: the value as UTF-8 text (`None` for NULL).
    pub fn column_text(&mut self, db: &mut Connection, i: i32) -> Option<Vec<u8>> {
        self.with_column(db, i, |m| m.value_text(Encoding::Utf8).map(<[u8]>::to_vec))
    }

    /// `sqlite3_column_text16`: the value as native-order UTF-16.
    pub fn column_text16(&mut self, db: &mut Connection, i: i32) -> Option<Vec<u8>> {
        self.with_column(db, i, |m| {
            m.value_text(Encoding::UTF16_NATIVE).map(<[u8]>::to_vec)
        })
    }

    /// `sqlite3_column_type`: `SQLITE_INTEGER` ... `SQLITE_NULL`.
    pub fn column_type(&mut self, db: &mut Connection, i: i32) -> i32 {
        self.with_column(db, i, |m| m.value_type())
    }

    /// `sqlite3_column_value`: a copy of the value.
    pub fn column_value(&mut self, db: &mut Connection, i: i32) -> Mem {
        self.with_column(db, i, |m| {
            if m.flags & mf::STATIC != 0 {
                m.flags &= !mf::STATIC;
                m.flags |= mf::EPHEM;
            }
            m.clone()
        })
    }

    /// `columnName`: name `kind` (a [`colname`] kind) of column `n`, in
    /// UTF-8 or native-order UTF-16.
    fn column_name_kind(&self, n: i32, utf16: bool, kind: usize) -> Option<Vec<u8>> {
        if n < 0 {
            return None;
        }
        let n = n as usize;
        let v = &self.v;
        if v.list_mode != 0 {
            if kind > 0 {
                return None;
            }
            let cnt = if v.list_mode == 1 { 8 } else { 4 };
            if n >= cnt {
                return None;
            }
            let z = EXPLAIN_COL_NAMES[n + 8 * usize::from(v.list_mode) - 8].as_bytes();
            return Some(if utf16 { to_utf16(z) } else { z.to_vec() });
        }
        if n >= usize::from(v.n_res_column) {
            return None;
        }
        let z = v
            .col_names
            .get(n + kind * usize::from(v.n_res_alloc))?
            .as_deref()?;
        Some(if utf16 { to_utf16(z) } else { z.to_vec() })
    }

    /// `sqlite3_column_name`
    pub fn column_name(&self, n: i32) -> Option<Vec<u8>> {
        self.column_name_kind(n, false, colname::NAME)
    }

    /// `sqlite3_column_name16`
    pub fn column_name16(&self, n: i32) -> Option<Vec<u8>> {
        self.column_name_kind(n, true, colname::NAME)
    }

    /// `sqlite3_column_decltype`
    pub fn column_decltype(&self, n: i32) -> Option<Vec<u8>> {
        self.column_name_kind(n, false, colname::DECLTYPE)
    }

    /// `sqlite3_column_decltype16`
    pub fn column_decltype16(&self, n: i32) -> Option<Vec<u8>> {
        self.column_name_kind(n, true, colname::DECLTYPE)
    }

    /// `sqlite3_column_database_name`
    pub fn column_database_name(&self, n: i32) -> Option<Vec<u8>> {
        self.column_name_kind(n, false, colname::DATABASE)
    }

    /// `sqlite3_column_database_name16`
    pub fn column_database_name16(&self, n: i32) -> Option<Vec<u8>> {
        self.column_name_kind(n, true, colname::DATABASE)
    }

    /// `sqlite3_column_table_name`
    pub fn column_table_name(&self, n: i32) -> Option<Vec<u8>> {
        self.column_name_kind(n, false, colname::TABLE)
    }

    /// `sqlite3_column_table_name16`
    pub fn column_table_name16(&self, n: i32) -> Option<Vec<u8>> {
        self.column_name_kind(n, true, colname::TABLE)
    }

    /// `sqlite3_column_origin_name`
    pub fn column_origin_name(&self, n: i32) -> Option<Vec<u8>> {
        self.column_name_kind(n, false, colname::COLUMN)
    }

    /// `sqlite3_column_origin_name16`
    pub fn column_origin_name16(&self, n: i32) -> Option<Vec<u8>> {
        self.column_name_kind(n, true, colname::COLUMN)
    }

    // ---- About the statement ----

    /// `sqlite3_expanded_sql`: the statement's SQL with each parameter
    /// replaced by its bound value.
    pub fn expanded_sql(&self, db: &Connection) -> Option<Vec<u8>> {
        super::trace::TraceStmt::new(&self.v, db).expanded_sql()
    }

    /// `sqlite3_sql`: the SQL text the statement was prepared from.
    pub fn sql(&self) -> Option<&[u8]> {
        self.v.sql.as_deref()
    }

    /// `sqlite3_stmt_readonly`: the statement does not write the database
    /// directly.
    pub fn readonly(&self) -> bool {
        self.v.read_only
    }

    /// `sqlite3_stmt_isexplain`: 1 for `EXPLAIN`, 2 for `EXPLAIN QUERY
    /// PLAN`, else 0.
    pub fn isexplain(&self) -> i32 {
        i32::from(self.v.list_mode)
    }

    /// `sqlite3_stmt_busy`: the statement has started and not finished.
    pub fn busy(&self) -> bool {
        self.v.state == State::Run
    }

    /// `sqlite3_expired`
    pub fn expired(&mut self, db: &Connection) -> i32 {
        self.v.sync_expiry(db);
        i32::from(self.v.expired)
    }

    /// `sqlite3_stmt_status`: counter `op` (a [`stmtstatus`] value),
    /// zeroing it if `reset`.  `SQLITE_STMTSTATUS_MEMUSED` is not measured
    /// (Rust does not count a statement's heap) and reads 0.
    pub fn status(&mut self, op: i32, reset: bool) -> i32 {
        if !(0..9).contains(&op) {
            return 0;
        }
        let c = &mut self.v.counters[op as usize];
        let v = *c;
        if reset {
            *c = 0;
        }
        v as i32
    }

    /// `sqlite3_stmt_explain`: run the statement as `EXPLAIN` (1),
    /// `EXPLAIN QUERY PLAN` (2) or itself (0), preparing it again if the
    /// program has no room for the listing.
    pub fn explain(&mut self, db: &mut Connection, mode: i32) -> ErrorCode {
        let v = &mut self.v;
        let rc = if i32::from(v.list_mode) == mode {
            ErrorCode::OK
        } else if !(0..=2).contains(&mode) || v.prep_flags & prep::SAVESQL == 0 {
            ErrorCode::ERROR
        } else if v.state != State::Ready {
            ErrorCode::BUSY
        } else if v.mem.len() >= 10 && (mode != 2 || v.have_eqp_ops) {
            v.list_mode = mode as u8;
            ErrorCode::OK
        } else {
            // Upstream bug fixed: C sets the new mode before preparing again
            // and keeps it if that fails (as it does when interrupted), so
            // the next step lists the old program, which may have fewer
            // than the 10 registers a listing writes.  Here a failure
            // leaves the statement as it was.
            let old_mode = v.list_mode;
            v.list_mode = mode as u8;
            let rc = self.reprepare(db);
            if rc == ErrorCode::OK {
                self.v.have_eqp_ops = mode == 2;
            } else {
                self.v.list_mode = old_mode;
            }
            rc
        };
        let v = &mut self.v;
        v.n_res_column = if v.list_mode != 0 {
            12 - 4 * u16::from(v.list_mode)
        } else {
            v.n_res_alloc
        };
        rc
    }
}

/// UTF-8 bytes as native-order UTF-16 (`sqlite3_value_text16` of a name).
fn to_utf16(z: &[u8]) -> Vec<u8> {
    let mut m = Mem::from_text(z, Encoding::Utf8);
    m.value_text(Encoding::UTF16_NATIVE)
        .map(<[u8]>::to_vec)
        .unwrap_or_default()
}

// ---------------------------------------------------------------------
// Values (sqlite3_value_*)
// ---------------------------------------------------------------------

impl Mem {
    /// `sqlite3VdbeMemSetPointer`
    pub fn set_pointer(&mut self, value: Arc<dyn Any + Send + Sync>, ptype: &str) {
        self.set_null();
        self.flags = mf::NULL | mf::DYN | mf::SUBTYPE | mf::TERM;
        self.e_subtype = b'p';
        self.obj = Some(Box::new(MemObject::Pointer(PointerValue {
            ptype: ptype.into(),
            value,
        })));
    }

    /// `sqlite3_value_pointer`: the pointer bound or returned with type
    /// name `ptype`, if this is one.
    pub fn value_pointer(&self, ptype: &str) -> Option<Arc<dyn Any + Send + Sync>> {
        if self.flags & (mf::TYPE_MASK | mf::TERM | mf::SUBTYPE)
            != (mf::NULL | mf::TERM | mf::SUBTYPE)
            || self.e_subtype != b'p'
        {
            return None;
        }
        match self.obj.as_deref() {
            Some(MemObject::Pointer(p)) if p.ptype == ptype => Some(p.value.clone()),
            _ => None,
        }
    }

    /// `sqlite3_value_blob`: the bytes of a blob or text (`None` if
    /// empty), else the value as UTF-8 text.
    pub fn value_blob(&mut self) -> Option<&[u8]> {
        if self.flags & (mf::BLOB | mf::STR) != 0 {
            self.expand_blob();
            self.flags |= mf::BLOB;
            if self.z.is_empty() {
                None
            } else {
                Some(&self.z)
            }
        } else {
            self.value_text(Encoding::Utf8)
        }
    }

    /// `sqlite3ValueBytes`: the length of the value as text in `enc` or as
    /// a blob.
    pub fn value_bytes(&mut self, enc: Encoding) -> i32 {
        if self.flags & mf::STR != 0
            && (self.enc == enc || (enc != Encoding::Utf8 && self.enc != Encoding::Utf8))
        {
            return self.z.len() as i32;
        }
        if self.flags & mf::BLOB != 0 {
            return if self.flags & mf::ZERO != 0 {
                self.z.len() as i32 + self.n_zero
            } else {
                self.z.len() as i32
            };
        }
        if self.flags & mf::NULL != 0 {
            return 0;
        }
        // valueBytes
        self.value_text(enc).map_or(0, |z| z.len() as i32)
    }

    /// `sqlite3_value_subtype`
    pub fn value_subtype(&self) -> u32 {
        if self.flags & mf::SUBTYPE != 0 {
            u32::from(self.e_subtype)
        } else {
            0
        }
    }

    /// `sqlite3_value_nochange`: the column `xUpdate` sees is unchanged.
    pub fn value_nochange(&self) -> bool {
        self.flags & (mf::NULL | mf::ZERO) == (mf::NULL | mf::ZERO)
    }

    /// `sqlite3_value_frombind`: the value came from a bound parameter.
    pub fn value_frombind(&self) -> bool {
        self.flags & mf::FROM_BIND != 0
    }

    /// `sqlite3_value_encoding`
    pub fn value_encoding(&self) -> Encoding {
        self.enc
    }

    /// `sqlite3_value_dup`: an independent copy (a pointer value is not
    /// copied: the copy is a plain NULL).
    pub fn value_dup(&self) -> Mem {
        let mut m = self.clone();
        m.flags &= !mf::DYN;
        if m.flags & (mf::STR | mf::BLOB) != 0 {
            m.flags &= !mf::STATIC;
            m.flags |= mf::EPHEM;
            // sqlite3VdbeMemMakeWriteable
            m.expand_blob();
            m.flags &= !mf::EPHEM;
        } else if m.flags & mf::NULL != 0 {
            m.flags &= !(mf::TERM | mf::SUBTYPE);
            m.obj = None;
        }
        m
    }
}
