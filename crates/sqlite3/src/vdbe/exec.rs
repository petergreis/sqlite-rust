//! Running programs: `sqlite3VdbeExec` (vdbe.c) and the parts of
//! vdbeaux.c around it (`MakeReady`, `Rewind`, `Halt`, `Reset`).
//!
//! Phase 5 step 3a: the loop, the register and control-flow opcodes,
//! arithmetic, comparison, logic, casts, `OP_Affinity` and
//! `OP_MakeRecord`.  Cursors, transactions, triggers, aggregates and
//! functions follow in steps 3b and 3c; until then their opcodes stop the
//! program with `SQLITE_INTERNAL`.
//!
//! Registers own their values: where C makes a shallow copy (`OP_SCopy`,
//! `OP_Copy`, `OP_Variable`) the port copies.  The code generator never
//! reads a shallow copy after its source changes (debug builds of C check
//! this), so the results are the same.

use super::cursor::{
    btree, column, cursor_restore, finish_moveto, BtSrc, ColumnArgs, ColumnErr, CurKind, EphBtree,
    VdbeCursor, CACHE_STALE,
};
use super::frame::{take_frame_registers, Frame};
use super::func::{delete_aux_data, FuncContext, FuncImpl};
use super::halt::{SAVEPOINT_BEGIN, SAVEPOINT_RELEASE, SAVEPOINT_ROLLBACK};
use super::mem::{aff, flags as mf, mem_compare, Mem, MemObject};
use super::mem::{int_float_compare, real_to_i64};
use super::opcodes::op;
use super::program::{State, Vdbe, P4};
use super::record::{idx_rowid, SharedKeyInfo, UnpackedRecord};
use super::record::{make_record_into, KEYINFO_ORDER_BIGNULL, KEYINFO_ORDER_DESC};
use super::sort::{Sorter, SorterConfig};
use crate::btree::{self as btree_c, meta, Btree, BtreePayload};
use crate::connection::{flags as cflags, Savepoint, DBFLAG_SCHEMA_CHANGE};
use crate::connection::{limit, Connection};
use crate::error::ErrorCode;
use crate::os::OpenFlags;
use crate::utf::Encoding;
use crate::util::logest::log_est;
use crate::util::num::{add_int64, mul_int64, sub_int64};
use std::sync::Arc;

/// `COLFLAG_GENERATED`
const GENERATED: u16 = 0x0060;
/// `COLFLAG_VIRTUAL`
const VIRTUAL_COL: u16 = 0x0020;

/// `OPFLAG_*` bits of P5 (and of P2 for `OP_Delete`).
pub const OPFLAG_NCHANGE: u16 = 0x01;
/// `OPFLAG_SAVEPOSITION`
pub const OPFLAG_SAVEPOSITION: u16 = 0x02;
/// `OPFLAG_ISUPDATE`
pub const OPFLAG_ISUPDATE: u16 = 0x04;
/// `OPFLAG_APPEND`
pub const OPFLAG_APPEND: u16 = 0x08;
/// `OPFLAG_USESEEKRESULT`
pub const OPFLAG_USESEEKRESULT: u16 = 0x10;
/// `OPFLAG_LASTROWID`
pub const OPFLAG_LASTROWID: u16 = 0x20;
/// `OPFLAG_ISNOOP`
pub const OPFLAG_ISNOOP: u16 = 0x40;
/// `OPFLAG_NOCHNG`: `OP_VColumn` of a column an UPDATE does not change.
pub const OPFLAG_NOCHNG: u16 = 0x01;
/// `OPFLAG_PREFORMAT`
pub const OPFLAG_PREFORMAT: u16 = 0x80;
/// `OPFLAG_BULKCSR`
pub const OPFLAG_BULKCSR: u16 = 0x01;
/// `OPFLAG_SEEKEQ`
pub const OPFLAG_SEEKEQ: u16 = 0x02;
/// `OPFLAG_P2ISREG`
pub const OPFLAG_P2ISREG: u16 = 0x10;
/// `BTREE_SEEK_EQ`
pub const BTREE_SEEK_EQ: u32 = 0x02;

/// `OE_*`: what to do about a constraint violation or error.
pub mod oe {
    #![allow(missing_docs)]
    pub const NONE: u8 = 0;
    pub const ROLLBACK: u8 = 1;
    pub const ABORT: u8 = 2;
    pub const FAIL: u8 = 3;
    pub const IGNORE: u8 = 4;
    pub const REPLACE: u8 = 5;
    pub const UPDATE: u8 = 6;
    pub const RESTRICT: u8 = 7;
    pub const SET_NULL: u8 = 8;
    pub const SET_DFLT: u8 = 9;
    pub const CASCADE: u8 = 10;
    pub const DEFAULT: u8 = 11;
}

/// `SQLITE_JUMPIFNULL`: a comparison with a NULL operand jumps.
pub const JUMPIFNULL: u16 = 0x10;
/// `SQLITE_NULLEQ`: NULL compares equal to NULL.
pub const NULLEQ: u16 = 0x80;
/// `SQLITE_AFF_MASK`: the affinity bits of a comparison's P5.
pub const AFF_MASK: u16 = 0x47;
/// `OPFLAG_PERMUTE`: `OP_Compare` uses the preceding `OP_Permutation`.
pub const OPFLAG_PERMUTE: u16 = 0x01;
/// `SQLITE_STMTSTATUS_SORT`
pub const STMTSTATUS_SORT: usize = 2;
/// `SQLITE_STMTSTATUS_VM_STEP`
pub const STMTSTATUS_VM_STEP: usize = 4;
/// `SQLITE_STMTSTATUS_FILTER_MISS`
pub const STMTSTATUS_FILTER_MISS: usize = 7;
/// `SQLITE_STMTSTATUS_FILTER_HIT`
pub const STMTSTATUS_FILTER_HIT: usize = 8;
/// `SQLITE_STMTSTATUS_RUN`
pub const STMTSTATUS_RUN: usize = 6;
/// `sqlite3GlobalConfig.iOnceResetThreshold`
pub const ONCE_RESET_THRESHOLD: i32 = 0x7fff_fffe;

/// How a step ended (C's `SQLITE_ROW` and `SQLITE_DONE`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// A row is available ([`Vdbe::row`]).
    Row,
    /// The program has finished.
    Done,
}

/// The ways out of the loop other than a row or `OP_Halt`.
enum Abort {
    /// `abort_due_to_error` with this code.
    Error(ErrorCode),
    /// `too_big`
    TooBig,
    /// `no_mem`
    #[allow(dead_code)]
    NoMem,
    /// `abort_due_to_interrupt`
    Interrupt,
    /// `vdbe_return` with this code (no error handling).
    Return(ErrorCode),
}

/// The parameters `sqlite3VdbeMakeReady` takes from the parser.
#[derive(Debug, Clone, Copy, Default)]
pub struct ReadyParams {
    /// `Parse.nMem`: registers used (1-based).
    pub n_mem: i32,
    /// `Parse.nTab`: cursors used.
    pub n_tab: i32,
    /// `Parse.nVar`: parameters.
    pub n_var: i32,
    /// `Parse.nMaxArg`
    pub n_max_arg: i32,
    /// `Parse.explain`
    pub explain: u8,
    /// `Parse.isMultiWrite && Parse.mayAbort`
    pub uses_stmt_journal: bool,
}

/// Which of `<`, `==` and `>` make `OP_Lt` ... `OP_Ge` jump
/// (`sqlite3aLTb`, `sqlite3aEQb`, `sqlite3aGTb`).
fn cmp_jumps(opcode: u8, res: i32) -> bool {
    match opcode {
        op::EQ => res == 0,
        op::NE => res != 0,
        op::LT => res < 0,
        op::LE => res <= 0,
        op::GT => res > 0,
        _ => res >= 0, // OP_Ge
    }
}

/// `applyAffinity` with `OP_Affinity`'s rule that a REAL column keeps an
/// integer as a real.
fn affinity_real(m: &mut Mem, a: u8, enc: crate::utf::Encoding) {
    m.apply_affinity(a, enc);
    if a == aff::REAL && m.flags & mf::INT != 0 {
        m.r = m.i as f64;
        m.flags |= mf::REAL;
        m.flags &= !(mf::INT | mf::STR);
    }
}

impl Vdbe {
    /// `sqlite3VdbeMakeReady`: size the registers, parameters and cursors
    /// and get ready for the first step.
    pub fn make_ready(&mut self, p: ReadyParams) {
        let mut n_mem = p.n_mem + p.n_tab;
        if p.n_tab == 0 && n_mem > 0 {
            n_mem += 1;
        }
        self.resolve_p2_values(p.n_max_arg);
        self.uses_stmt_journal = p.uses_stmt_journal;
        if p.explain != 0 {
            n_mem = n_mem.max(10);
            self.list_mode = p.explain;
            self.n_res_column = 12 - 4 * u16::from(p.explain);
        }
        self.expired = 0;
        self.n_cursor = p.n_tab;
        self.vars = vec![Mem::null(); p.n_var.max(0) as usize];
        self.cursors = (0..p.n_tab.max(0)).map(|_| None).collect();
        self.ephemerals.clear();
        self.mem = vec![Mem::undefined(); n_mem.max(0) as usize];
        self.rewind();
    }

    /// `sqlite3VdbeRewind`: back to the start, ready to run again.
    pub fn rewind(&mut self) {
        self.state = State::Ready;
        self.pc = -1;
        self.rc = ErrorCode::OK;
        self.error_action = oe::ABORT;
        self.n_change = 0;
        self.cache_ctr = 1;
        self.min_write_file_format = 255;
        self.i_statement = 0;
        self.n_fk_constraint = 0;
        self.lister = None;
    }

    /// `sqlite3VtabImportErrmsg` and `abort_due_to_error` for a failed
    /// virtual-table method.
    fn vtab_abort(&mut self, e: crate::vtab::VtabError) -> Abort {
        if let Some(m) = e.msg {
            self.set_error(m);
        }
        Abort::Error(e.code)
    }

    /// `sqlite3VdbeError`: set the error message.
    pub fn set_error(&mut self, msg: impl Into<Vec<u8>>) {
        self.err_msg = Some(msg.into());
    }

    /// The message `sqlite3_errmsg` reports after an error from this
    /// statement: `sqlite3VdbeTransferError` copies [`Vdbe::err_msg`] to
    /// the connection, which fails for a message longer than
    /// `SQLITE_LIMIT_LENGTH`; then (or without a message) it is the
    /// generic text for the code.
    pub fn api_error_message(&self, db: &Connection) -> Vec<u8> {
        match &self.err_msg {
            Some(m) if m.len() as i64 <= i64::from(db.limit(limit::LENGTH)) => m.clone(),
            _ => self.rc.errstr().as_bytes().to_vec(),
        }
    }

    /// The row that the last [`Step::Row`] made available.
    pub fn row(&self) -> &[Mem] {
        match self.result_row {
            Some((a, n)) => &self.mem[a..a + n],
            None => &[],
        }
    }

    /// Bind parameter `i` (1-based) as `sqlite3_bind_*` would, converting
    /// text to the database encoding.  The full binding API comes with
    /// `sqlite3_stmt` in step 4.
    ///
    /// A blob takes the database encoding, as C's `bindText` gives it (its
    /// bytes are read as text in that encoding when converted).
    pub fn bind(&mut self, i: usize, mut v: Mem, enc: crate::utf::Encoding) {
        if v.flags & mf::STR != 0 {
            v.change_encoding(enc);
        } else if v.flags & mf::BLOB != 0 && v.flags & mf::ZERO == 0 {
            v.enc = enc;
        }
        self.vars[i - 1] = v;
    }

    /// `sqlite3VdbeReset` (the part that does not report to the
    /// connection): halt, keep the error, and rewind.
    pub fn reset(&mut self, db: &mut Connection) {
        if self.state == State::Run {
            self.halt(db);
        }
        self.err_msg = None;
        self.result_row = None;
        self.rewind();
    }

    /// One `sqlite3_step` (the part of `sqlite3Step` that runs the
    /// program; the statement API proper comes in step 4).  An error
    /// halts the program and leaves the message in [`Vdbe::err_msg`].
    pub fn step(&mut self, db: &mut Connection) -> Result<Step, ErrorCode> {
        if self.state == State::Halt {
            self.reset(db);
        }
        if self.state == State::Ready {
            if self.expired != 0 {
                self.rc = ErrorCode::SCHEMA;
                return Err(self.rc);
            }
            if db.n_vdbe_active == 0 {
                db.interrupt.clear();
            }
            db.n_vdbe_active += 1;
            if !self.read_only {
                db.n_vdbe_write += 1;
            }
            if self.is_reader {
                db.n_vdbe_read += 1;
            }
            self.state = State::Run;
            self.pc = 0;
        }
        db.n_vdbe_exec += 1;
        let rc = self.exec(db);
        db.n_vdbe_exec -= 1;
        if rc != ErrorCode::ROW {
            self.result_row = None;
        }
        match rc {
            ErrorCode::ROW => Ok(Step::Row),
            ErrorCode::DONE => Ok(Step::Done),
            _ => Err(self.rc),
        }
    }

    /// `sqlite3VdbeExec`: run until a row is ready, the program halts, or
    /// an error.  Returns `SQLITE_ROW`, `SQLITE_DONE`, `SQLITE_ERROR` (the
    /// code is in [`Vdbe::rc`]) or `SQLITE_BUSY`.
    pub fn exec(&mut self, db: &mut Connection) -> ErrorCode {
        let enc = db.enc;
        let limit_length = i64::from(db.limit(limit::LENGTH));
        let mut i_compare: i32 = 0;
        let mut n_vm_step: u64 = 0;
        // nProgressLimit
        let mut n_progress_limit: u64 = if db.progress_cb.is_some() && db.n_progress_ops > 0 {
            let prior = u64::from(self.counters[STMTSTATUS_VM_STEP]);
            let n = u64::from(db.n_progress_ops);
            n - (prior % n)
        } else {
            u64::MAX
        };
        db.reset_busy_count();
        let mut pc = self.pc.max(0) as usize;
        self.rc = ErrorCode::OK;
        self.result_row = None;
        self.i_current_time = 0;

        macro_rules! tri {
            ($l:lifetime, $e:expr) => {
                match $e {
                    Ok(v) => v,
                    Err(e) => break $l Abort::Error(e),
                }
            };
        }
        // `check_for_interrupt`: the interrupt flag, then the progress
        // handler (also run at `vdbe_return`).
        macro_rules! check_for_interrupt {
            ($l:lifetime) => {
                if db.interrupt.is_interrupted() {
                    break $l Abort::Interrupt;
                }
                check_progress!($l);
            };
        }
        macro_rules! check_progress {
            ($l:lifetime) => {
                while n_vm_step >= n_progress_limit && db.progress_cb.is_some() {
                    n_progress_limit = n_progress_limit.saturating_add(u64::from(db.n_progress_ops));
                    if db.call_progress() {
                        n_progress_limit = u64::MAX;
                        break $l Abort::Interrupt;
                    }
                }
            };
        }
        // `resetSchemaOnFault`: auto-vacuum moved a root page (1 + the
        // database), so the schema is forgotten if the statement fails.
        let mut reset_schema_on_fault = 0i32;
        let abort: Abort = 'run: {
            if db.interrupt.is_interrupted() {
                break 'run Abort::Interrupt;
            }
            'ops: loop {
                n_vm_step += 1;
                let (opcode, p1, p2, p3, p5) = {
                    let o = &self.ops[pc];
                    (o.opcode, o.p1, o.p2, o.p3, o.p5)
                };
                let mem = &mut self.mem;
                // The address of the next instruction (C: pOp + 1).
                let mut next = pc + 1;
                // `jump_to_p2`
                let to_p2 = p2 as usize;
                match opcode {
                    op::GOTO => {
                        // jump_to_p2_and_check_for_interrupt
                        next = to_p2;
                        check_for_interrupt!('run);
                    }
                    op::GOSUB => {
                        mem[p1 as usize].set_int(pc as i64);
                        next = to_p2;
                        check_for_interrupt!('run);
                    }
                    op::RETURN => {
                        let m = &mem[p1 as usize];
                        if m.flags & mf::INT != 0 {
                            next = m.i as usize + 1;
                        }
                    }
                    op::INIT_COROUTINE => {
                        let m = &mut mem[p1 as usize];
                        m.i = i64::from(p3) - 1;
                        m.flags = mf::INT;
                        if p2 != 0 {
                            next = to_p2;
                        }
                    }
                    op::END_COROUTINE => {
                        let caller = mem[p1 as usize].i as usize;
                        mem[p1 as usize].i = pc as i64 - 1;
                        next = self.ops[caller].p2 as usize;
                    }
                    op::YIELD => {
                        let m = &mut mem[p1 as usize];
                        m.flags = mf::INT;
                        let dest = m.i as usize;
                        m.i = pc as i64;
                        next = dest + 1;
                    }
                    op::HALT_IF_NULL | op::HALT => {
                        if opcode == op::HALT_IF_NULL && mem[p3 as usize].flags & mf::NULL == 0 {
                            pc = next;
                            continue;
                        }
                        if p1 == 0 && !self.frames.is_empty() {
                            // Return from the sub-program to its caller.
                            let frame = self.frames.pop().expect("a frame");
                            db.set_changes(self.n_change);
                            let mut pcx = self.frame_restore(frame, db);
                            if p2 == i32::from(oe::IGNORE) {
                                // RAISE(IGNORE): go on at the P2 of the
                                // calling OP_Program.
                                pcx = (self.ops[pcx].p2 - 1) as usize;
                            }
                            pc = pcx + 1;
                            continue;
                        }
                        self.rc = ErrorCode(p1);
                        self.error_action = p2 as u8;
                        if p1 != 0 {
                            let o = &self.ops[pc];
                            let msg: Vec<u8> = if p3 > 0 && matches!(o.p4, P4::NotUsed) {
                                let m = &mut self.mem[p3 as usize];
                                // sqlite3VdbeError(p, "%s", ...) stops at a NUL.
                                m.value_text(crate::utf::Encoding::Utf8)
                                    .map(|z| cut_nul(z).to_vec())
                                    .unwrap_or_default()
                            } else if p5 != 0 {
                                const TYPES: [&str; 4] =
                                    ["NOT NULL", "UNIQUE", "CHECK", "FOREIGN KEY"];
                                let mut m =
                                    format!("{} constraint failed", TYPES[(p5 - 1) as usize & 3])
                                        .into_bytes();
                                if let P4::Str(z) = &o.p4 {
                                    m.extend_from_slice(b": ");
                                    m.extend_from_slice(cut_nul(z));
                                }
                                m
                            } else if let P4::Str(z) = &o.p4 {
                                cut_nul(z).to_vec()
                            } else {
                                Vec::new()
                            };
                            self.err_msg = Some(msg);
                            self.log_abort(ErrorCode(p1), pc);
                        }
                        self.pc = pc as i32;
                        let rc = if self.halt(db) == ErrorCode::BUSY {
                            self.rc = ErrorCode::BUSY;
                            ErrorCode::BUSY
                        } else if self.rc != ErrorCode::OK {
                            ErrorCode::ERROR
                        } else {
                            ErrorCode::DONE
                        };
                        check_progress!('run);
                        self.counters[STMTSTATUS_VM_STEP] =
                            self.counters[STMTSTATUS_VM_STEP].wrapping_add(n_vm_step as u32);
                        return rc;
                    }
                    op::INTEGER => mem[p2 as usize].set_int(p1.into()),
                    op::INT64 => {
                        mem[p2 as usize].set_int((i64::from(p3) << 32) | i64::from(p1 as u32))
                    }
                    op::REAL => {
                        let bits = ((i64::from(p3) << 32) | i64::from(p1 as u32)) as u64;
                        let m = &mut mem[p2 as usize];
                        m.flags = mf::REAL;
                        m.r = f64::from_bits(bits);
                    }
                    op::STRING8 => {
                        // Convert once to the database encoding and become an
                        // OP_String.
                        let o = &mut self.ops[pc];
                        let z = match &o.p4 {
                            P4::Str(z) => cut_nul(z).to_vec(),
                            _ => Vec::new(),
                        };
                        let z = if enc != crate::utf::Encoding::Utf8 {
                            let mut m = Mem::from_text(&z, crate::utf::Encoding::Utf8);
                            m.change_encoding(enc);
                            m.z
                        } else {
                            z
                        };
                        o.p1 = z.len() as i32;
                        o.p4 = P4::Str(z);
                        if i64::from(o.p1) > limit_length {
                            break 'run Abort::TooBig;
                        }
                        o.opcode = op::STRING;
                        let n = o.p1 as usize;
                        string_op(mem, o, n, enc);
                    }
                    op::STRING => {
                        let o = &self.ops[pc];
                        string_op(mem, o, p1 as usize, enc);
                    }
                    op::BEGIN_SUBRTN | op::NULL => {
                        let flag = if p1 != 0 {
                            mf::NULL | mf::CLEARED
                        } else {
                            mf::NULL
                        };
                        let mut r = p2;
                        loop {
                            let m = &mut mem[r as usize];
                            m.flags = flag;
                            m.z.clear();
                            if r >= p3 {
                                break;
                            }
                            r += 1;
                        }
                    }
                    op::SOFT_NULL => {
                        let m = &mut mem[p1 as usize];
                        m.flags = (m.flags & !mf::AFF_MASK) | mf::NULL;
                    }
                    op::BLOB => {
                        let o = &self.ops[pc];
                        let m = &mut mem[p2 as usize];
                        match &o.p4 {
                            P4::Str(z) => {
                                let n = (p1.max(0) as usize).min(z.len());
                                *m = Mem::from_blob(&z[..n]);
                            }
                            _ => {
                                *m = Mem::zeroblob(p1);
                                m.expand_blob();
                            }
                        }
                        m.enc = enc;
                    }
                    op::VARIABLE => {
                        let v = &self.vars[p1 as usize - 1];
                        if v.too_big(limit_length) {
                            break 'run Abort::TooBig;
                        }
                        let mut m = v.clone();
                        m.flags &= !(mf::DYN | mf::EPHEM);
                        m.flags |= mf::STATIC | mf::FROM_BIND;
                        mem[p2 as usize] = m;
                    }
                    op::MOVE => {
                        for k in 0..p3.max(1) as usize {
                            // The source becomes NULL, as sqlite3VdbeMemMove leaves it.
                            let v = std::mem::take(&mut mem[p1 as usize + k]);
                            mem[p2 as usize + k] = v;
                        }
                    }
                    op::COPY => {
                        for k in 0..=p3.max(0) as usize {
                            let (from, to) = (p1 as usize + k, p2 as usize + k);
                            copy_register(mem, from, to);
                            let v = &mut mem[to];
                            if v.flags & mf::SUBTYPE != 0 && p5 & 0x0002 != 0 {
                                v.flags &= !mf::SUBTYPE;
                            }
                        }
                    }
                    op::S_COPY => {
                        copy_register(mem, p1 as usize, p2 as usize);
                    }
                    op::INT_COPY => {
                        let v = mem[p1 as usize].i;
                        mem[p2 as usize].set_int(v);
                    }
                    op::RESULT_ROW => {
                        if db.m_trace & super::trace::TRACE_ROW != 0 {
                            db.trace_row(self);
                        }
                        check_progress!('run);
                        self.cache_ctr = (self.cache_ctr.wrapping_add(2)) | 1;
                        self.result_row = Some((p1 as usize, p2 as usize));
                        self.pc = next as i32;
                        self.counters[STMTSTATUS_VM_STEP] =
                            self.counters[STMTSTATUS_VM_STEP].wrapping_add(n_vm_step as u32);
                        return ErrorCode::ROW;
                    }
                    op::CONCAT => {
                        if (mem[p1 as usize].flags | mem[p2 as usize].flags) & mf::NULL != 0 {
                            mem[p3 as usize].set_null();
                        } else {
                            let a = concat_operand(&mut mem[p1 as usize], enc);
                            let b = concat_operand(&mut mem[p2 as usize], enc);
                            let mut n = a.len() as i64 + b.len() as i64;
                            if n > limit_length || n > 2_147_483_645 {
                                break 'run Abort::TooBig;
                            }
                            if enc != crate::utf::Encoding::Utf8 {
                                n &= !1;
                            }
                            let mut z = b;
                            z.extend_from_slice(&a);
                            z.truncate(n as usize);
                            let out = &mut mem[p3 as usize];
                            out.set_type_flag(mf::STR);
                            out.z = z;
                            out.flags |= mf::TERM;
                            out.enc = enc;
                        }
                    }
                    op::ADD | op::SUBTRACT | op::MULTIPLY | op::DIVIDE | op::REMAINDER => {
                        arith(mem, opcode, p1, p2, p3);
                    }
                    op::COLL_SEQ => {
                        if p1 != 0 {
                            mem[p1 as usize].set_int(0);
                        }
                    }
                    op::BIT_AND | op::BIT_OR | op::SHIFT_LEFT | op::SHIFT_RIGHT => {
                        if (mem[p1 as usize].flags | mem[p2 as usize].flags) & mf::NULL != 0 {
                            mem[p3 as usize].set_null();
                        } else {
                            let a = mem[p2 as usize].int_value();
                            let b = mem[p1 as usize].int_value();
                            let r = bit_op(opcode, a, b);
                            let out = &mut mem[p3 as usize];
                            out.i = r;
                            out.set_type_flag(mf::INT);
                        }
                    }
                    op::ADD_IMM => {
                        let m = &mut mem[p1 as usize];
                        m.integerify();
                        m.i = m.i.wrapping_add(p2.into());
                    }
                    op::MUST_BE_INT => {
                        let m = &mut mem[p1 as usize];
                        if m.flags & mf::INT == 0 {
                            if m.flags & mf::REAL != 0 {
                                let r = m.r;
                                if (-9_223_372_036_854_775_808.0..9_223_372_036_854_775_808.0)
                                    .contains(&r)
                                {
                                    let ix = super::mem::real_to_i64(r);
                                    if ix as f64 == r {
                                        m.i = ix;
                                        m.set_type_flag(mf::INT);
                                    }
                                }
                            } else {
                                m.apply_affinity(aff::NUMERIC, enc);
                            }
                            if m.flags & mf::INT == 0 {
                                if p2 == 0 {
                                    break 'run Abort::Error(ErrorCode::MISMATCH);
                                }
                                pc = to_p2;
                                continue;
                            }
                        }
                        m.set_type_flag(mf::INT);
                    }
                    op::REAL_AFFINITY => {
                        let m = &mut mem[p1 as usize];
                        if m.flags & (mf::INT | mf::INT_REAL) != 0 {
                            m.realify();
                        }
                    }
                    op::CAST => {
                        let m = &mut mem[p1 as usize];
                        m.expand_blob();
                        m.cast(p2 as u8, enc);
                    }
                    op::EQ | op::NE | op::LT | op::LE | op::GT | op::GE => {
                        let o = &self.ops[pc];
                        let (in1, in3) = (&mem[p1 as usize], &mem[p3 as usize]);
                        let (f1, f3) = (in1.flags, in3.flags);
                        let res;
                        if f1 & f3 & mf::INT != 0 {
                            res = (in3.i > in1.i) as i32 - (in3.i < in1.i) as i32;
                        } else if (f1 | f3) & mf::NULL != 0 {
                            if p5 & NULLEQ != 0 {
                                res = if f1 & f3 & mf::NULL != 0 && f3 & mf::CLEARED == 0 {
                                    0
                                } else if f3 & mf::NULL != 0 {
                                    -1
                                } else {
                                    1
                                };
                            } else {
                                if p5 & JUMPIFNULL != 0 {
                                    pc = to_p2;
                                    continue;
                                }
                                i_compare = 1;
                                pc = next;
                                continue;
                            }
                        } else {
                            // Work on copies: C changes the registers only in
                            // ways it undoes (or that are not visible).
                            let (mut a, mut b) = (in1.clone(), in3.clone());
                            let affinity = (p5 & AFF_MASK) as u8;
                            if affinity >= aff::NUMERIC {
                                if (f1 | f3) & mf::STR != 0 {
                                    if f1 & (mf::INT | mf::INT_REAL | mf::REAL | mf::STR) == mf::STR
                                    {
                                        a.apply_numeric_affinity(false);
                                    }
                                    if f3 & (mf::INT | mf::INT_REAL | mf::REAL | mf::STR) == mf::STR
                                    {
                                        b.apply_numeric_affinity(false);
                                    }
                                }
                            } else if affinity == aff::TEXT && (f1 | f3) & mf::STR != 0 {
                                for m in [&mut a, &mut b] {
                                    if m.flags & mf::STR != 0 {
                                        m.flags &= !(mf::INT | mf::REAL | mf::INT_REAL);
                                    } else if m.flags & (mf::INT | mf::REAL | mf::INT_REAL) != 0 {
                                        m.stringify(enc, true);
                                    }
                                }
                            }
                            let coll = match &o.p4 {
                                P4::CollSeq(c) => Some(&**c),
                                _ => None,
                            };
                            res = mem_compare(&b, &a, coll);
                        }
                        i_compare = res;
                        if cmp_jumps(opcode, res) {
                            next = to_p2;
                        }
                    }
                    op::ELSE_EQ => {
                        if i_compare == 0 {
                            next = to_p2;
                        }
                    }
                    op::PERMUTATION => {}
                    op::COMPARE => {
                        let perm: Option<Vec<u32>> = if p5 & OPFLAG_PERMUTE != 0 {
                            match &self.ops[pc - 1].p4 {
                                P4::IntArray(a) => Some(a.clone()),
                                _ => None,
                            }
                        } else {
                            None
                        };
                        let o = &self.ops[pc];
                        if let P4::KeyInfo(k) = &o.p4 {
                            for i in 0..p3.max(0) as usize {
                                let idx = perm.as_ref().map_or(i, |a| a[i] as usize);
                                let coll = k.coll.get(i).and_then(|c| c.as_deref());
                                let sf = k.sort_flags.get(i).copied().unwrap_or(0);
                                let (x, y) = (&mem[p1 as usize + idx], &mem[p2 as usize + idx]);
                                i_compare = mem_compare(x, y, coll);
                                if i_compare != 0 {
                                    if sf & KEYINFO_ORDER_BIGNULL != 0
                                        && (x.flags | y.flags) & mf::NULL != 0
                                    {
                                        i_compare = -i_compare;
                                    }
                                    if sf & KEYINFO_ORDER_DESC != 0 {
                                        i_compare = -i_compare;
                                    }
                                    break;
                                }
                            }
                        }
                    }
                    op::JUMP => {
                        next = if i_compare < 0 {
                            p1 as usize
                        } else if i_compare == 0 {
                            p2 as usize
                        } else {
                            p3 as usize
                        };
                    }
                    op::AND | op::OR => {
                        let v1 = mem[p1 as usize].boolean_value_or(2);
                        let v2 = mem[p2 as usize].boolean_value_or(2);
                        const AND: [u8; 9] = [0, 0, 0, 0, 1, 2, 0, 2, 2];
                        const OR: [u8; 9] = [0, 1, 2, 1, 1, 1, 2, 1, 2];
                        let t = if opcode == op::AND { AND } else { OR };
                        let v = t[(v1 * 3 + v2) as usize];
                        let out = &mut mem[p3 as usize];
                        if v == 2 {
                            out.set_type_flag(mf::NULL);
                        } else {
                            out.i = v.into();
                            out.set_type_flag(mf::INT);
                        }
                    }
                    op::IS_TRUE => {
                        let p4 = match self.ops[pc].p4 {
                            P4::Int32(i) => i,
                            _ => 0,
                        };
                        let v = i32::from(mem[p1 as usize].boolean_value(p3 != 0)) ^ p4;
                        mem[p2 as usize].set_int(v.into());
                    }
                    op::NOT => {
                        if mem[p1 as usize].flags & mf::NULL == 0 {
                            let v = !mem[p1 as usize].boolean_value(false);
                            mem[p2 as usize].set_int(v.into());
                        } else {
                            mem[p2 as usize].set_null();
                        }
                    }
                    op::BIT_NOT => {
                        // C clears the output first, so an operand in the same
                        // register reads as NULL.
                        let isnull = p1 == p2 || mem[p1 as usize].flags & mf::NULL != 0;
                        let v = mem[p1 as usize].int_value();
                        let out = &mut mem[p2 as usize];
                        out.set_null();
                        if !isnull {
                            out.flags = mf::INT;
                            out.i = !v;
                        }
                    }
                    op::ONCE if !self.frames.is_empty() => {
                        let f = self.frames.last_mut().expect("a frame");
                        if f.once[pc / 8] & (1 << (pc & 7)) != 0 {
                            next = to_p2;
                        } else {
                            f.once[pc / 8] |= 1 << (pc & 7);
                        }
                    }
                    op::ONCE => {
                        let first = self.ops[0].p1;
                        if first == p1 {
                            next = to_p2;
                        } else {
                            self.ops[pc].p1 = first;
                        }
                    }
                    op::IF => {
                        if mem[p1 as usize].boolean_value(p3 != 0) {
                            next = to_p2;
                        }
                    }
                    op::IF_NOT => {
                        if !mem[p1 as usize].boolean_value(p3 == 0) {
                            next = to_p2;
                        }
                    }
                    op::IS_NULL => {
                        if mem[p1 as usize].flags & mf::NULL != 0 {
                            next = to_p2;
                        }
                    }
                    op::IS_TYPE if p1 < 0 => {
                        let mask = 1u16 << (mem[p3 as usize].value_type() - 1);
                        if mask & p5 != 0 {
                            next = to_p2;
                        }
                    }
                    op::ZERO_OR_NULL => {
                        if (mem[p1 as usize].flags | mem[p3 as usize].flags) & mf::NULL != 0 {
                            mem[p2 as usize].set_null();
                        } else {
                            mem[p2 as usize].set_int(0);
                        }
                    }
                    op::NOT_NULL => {
                        if mem[p1 as usize].flags & mf::NULL == 0 {
                            next = to_p2;
                        }
                    }
                    op::AFFINITY => {
                        let z = match &self.ops[pc].p4 {
                            P4::Str(z) => cut_nul(z).to_vec(),
                            _ => Vec::new(),
                        };
                        for (k, &a) in z.iter().enumerate() {
                            affinity_real(&mut mem[p1 as usize + k], a, enc);
                        }
                    }
                    op::MAKE_RECORD => {
                        let affinity = match &self.ops[pc].p4 {
                            P4::Str(z) => Some(cut_nul(z)),
                            _ => None,
                        };
                        let start = p1 as usize;
                        // P5 only trims trailing NULLs in builds with
                        // SQLITE_ENABLE_NULL_TRIM; the default build ignores it.
                        let n = p2 as usize;
                        if let Some(a) = &affinity {
                            for (k, &af) in a.iter().enumerate().take(n) {
                                let m = &mut mem[start + k];
                                m.apply_affinity(af, enc);
                                if af == aff::REAL && m.flags & mf::INT != 0 {
                                    m.flags |= mf::INT_REAL;
                                    m.flags &= !mf::INT;
                                }
                            }
                        }
                        // The record goes to P3, outside the fields (as C
                        // asserts); it is built in place there.
                        let out = p3 as usize;
                        if out >= start && out < start + n {
                            break 'run Abort::Error(ErrorCode::INTERNAL);
                        }
                        let (fields, rec) = if out < start {
                            let (lo, hi) = mem.split_at_mut(start);
                            (&mut hi[..n], &mut lo[out])
                        } else {
                            let (lo, hi) = mem.split_at_mut(out);
                            (&mut lo[start..start + n], &mut hi[0])
                        };
                        let ff = self.min_write_file_format;
                        if make_record_into(fields, None, ff, enc, rec).is_err() {
                            break 'run Abort::TooBig;
                        }
                        if rec.z.len() as i64 + i64::from(rec.n_zero) > limit_length {
                            break 'run Abort::TooBig;
                        }
                    }
                    op::MEM_MAX => {
                        // P1 is a register of the statement's own program,
                        // even inside a trigger.
                        mem[p2 as usize].integerify();
                        let v2 = mem[p2 as usize].i;
                        let m1 = match self.frames.first_mut() {
                            Some(f) => &mut f.mem[p1 as usize],
                            None => &mut self.mem[p1 as usize],
                        };
                        m1.integerify();
                        if m1.i < v2 {
                            m1.i = v2;
                        }
                    }
                    op::IF_POS => {
                        let m = &mut mem[p1 as usize];
                        if m.i > 0 {
                            m.i = m.i.wrapping_sub(p3.into());
                            next = to_p2;
                        }
                    }
                    op::OFFSET_LIMIT => {
                        let x = mem[p1 as usize].i;
                        let y = mem[p3 as usize].i.max(0);
                        let v = if x <= 0 {
                            -1
                        } else {
                            add_int64(x, y).unwrap_or(-1)
                        };
                        mem[p2 as usize].set_int(v);
                    }
                    op::IF_NOT_ZERO => {
                        let m = &mut mem[p1 as usize];
                        if m.i != 0 {
                            if m.i > 0 {
                                m.i -= 1;
                            }
                            next = to_p2;
                        }
                    }
                    op::DECR_JUMP_ZERO => {
                        let m = &mut mem[p1 as usize];
                        if m.i > i64::MIN {
                            m.i -= 1;
                        }
                        if m.i == 0 {
                            next = to_p2;
                        }
                    }
                    op::CLR_SUBTYPE => mem[p1 as usize].flags &= !mf::SUBTYPE,
                    op::GET_SUBTYPE => {
                        if mem[p1 as usize].flags & mf::SUBTYPE != 0 {
                            let s = mem[p1 as usize].e_subtype;
                            mem[p2 as usize].set_int(s.into());
                        } else {
                            mem[p2 as usize].set_null();
                        }
                    }
                    op::SET_SUBTYPE => {
                        if mem[p1 as usize].flags & mf::NULL != 0 {
                            mem[p2 as usize].flags &= !mf::SUBTYPE;
                        } else {
                            let s = (mem[p1 as usize].i & 0xff) as u8;
                            mem[p2 as usize].flags |= mf::SUBTYPE;
                            mem[p2 as usize].e_subtype = s;
                        }
                    }
                    op::INIT | op::TRACE => {
                        use super::trace::{TRACE_LEGACY, TRACE_STMT};
                        if db.m_trace & (TRACE_STMT | TRACE_LEGACY) != 0
                            && self.min_write_file_format != 254
                        {
                            let z = match &self.ops[pc].p4 {
                                P4::Str(z) => Some(z.clone()),
                                _ => self.sql.clone(),
                            };
                            if let Some(z) = z {
                                db.trace_stmt(self, &z);
                            }
                        }
                        if p1 >= ONCE_RESET_THRESHOLD {
                            if opcode == op::TRACE {
                                pc = next;
                                continue;
                            }
                            for o in self.ops.iter_mut().skip(1) {
                                if o.opcode == op::ONCE {
                                    o.p1 = 0;
                                }
                            }
                            self.ops[pc].p1 = 0;
                        }
                        self.ops[pc].p1 += 1;
                        self.counters[STMTSTATUS_RUN] =
                            self.counters[STMTSTATUS_RUN].wrapping_add(1);
                        next = to_p2;
                    }
                    op::RELEASE_REG => {
                        for i in 0..p2.max(0) as usize {
                            if (i >= 32 || p3 as u32 & (1u32 << i) == 0) && i < 32 && p5 != 0 {
                                mem[p1 as usize + i].set_type_flag(mf::UNDEFINED);
                            }
                        }
                    }
                    // ---- Transactions (step 3b) ----
                    op::SAVEPOINT => {
                        let name = match &self.ops[pc].p4 {
                            P4::Str(z) => cut_nul(z).to_vec(),
                            _ => Vec::new(),
                        };
                        if p1 == SAVEPOINT_BEGIN {
                            if db.n_vdbe_write > 0 {
                                self.set_error(
                                    "cannot open savepoint - SQL statements in progress",
                                );
                                break 'run Abort::Error(ErrorCode::BUSY);
                            }
                            let sp = db.n_statement + db.n_savepoint;
                            if let Err(e) = crate::sql::vtab::savepoint(db, SAVEPOINT_BEGIN, sp) {
                                break 'run self.vtab_abort(e);
                            }
                            if db.auto_commit {
                                db.auto_commit = false;
                                db.is_transaction_savepoint = true;
                            } else {
                                db.n_savepoint += 1;
                            }
                            db.savepoints.push(Savepoint {
                                name,
                                n_deferred_cons: db.n_deferred_cons,
                                n_deferred_imm_cons: db.n_deferred_imm_cons,
                            });
                        } else {
                            // Innermost first, as C walks its list.
                            let found = db
                                .savepoints
                                .iter()
                                .rev()
                                .position(|s| s.name.eq_ignore_ascii_case(&name));
                            let Some(i_newer) = found else {
                                let mut m = b"no such savepoint: ".to_vec();
                                m.extend_from_slice(&name);
                                self.set_error(m);
                                break 'run Abort::Error(ErrorCode::ERROR);
                            };
                            if db.n_vdbe_write > 0 && p1 == SAVEPOINT_RELEASE {
                                self.set_error(
                                    "cannot release savepoint - SQL statements in progress",
                                );
                                break 'run Abort::Error(ErrorCode::BUSY);
                            }
                            let target = db.savepoints.len() - 1 - i_newer;
                            let is_transaction = target == 0 && db.is_transaction_savepoint;
                            let vtab_sp = db.n_savepoint - i_newer as i32 - 1;
                            let mut rc = ErrorCode::OK;
                            if is_transaction && p1 == SAVEPOINT_RELEASE {
                                let frc = self.check_fk_deferred(db);
                                if frc != ErrorCode::OK {
                                    break 'run Abort::Return(frc);
                                }
                                db.auto_commit = true;
                                if self.halt(db) == ErrorCode::BUSY {
                                    self.pc = pc as i32;
                                    db.auto_commit = false;
                                    self.rc = ErrorCode::BUSY;
                                    break 'run Abort::Return(ErrorCode::BUSY);
                                }
                                rc = self.rc;
                                if rc != ErrorCode::OK {
                                    db.auto_commit = false;
                                } else {
                                    db.is_transaction_savepoint = false;
                                }
                            } else {
                                let i_sp = db.n_savepoint - i_newer as i32 - 1;
                                let mut schema_change = false;
                                if p1 == SAVEPOINT_ROLLBACK {
                                    schema_change = db.m_db_flags & DBFLAG_SCHEMA_CHANGE != 0;
                                    for d in &mut db.dbs {
                                        if let Some(bt) = d.bt.as_mut() {
                                            tri!('run, bt.trip_all_cursors(ErrorCode::ABORT_ROLLBACK, !schema_change));
                                        }
                                    }
                                }
                                for d in &mut db.dbs {
                                    if let Some(bt) = d.bt.as_mut() {
                                        tri!('run, bt.savepoint(p1, i_sp));
                                    }
                                }
                                if schema_change {
                                    db.expire_prepared_statements(0);
                                    db.reset_all_schemas();
                                    db.m_db_flags |= DBFLAG_SCHEMA_CHANGE;
                                }
                            }
                            if rc != ErrorCode::OK {
                                break 'run Abort::Error(rc);
                            }
                            while db.savepoints.len() > target + 1 {
                                db.savepoints.pop();
                                db.n_savepoint -= 1;
                            }
                            if p1 == SAVEPOINT_RELEASE {
                                db.savepoints.pop();
                                if !is_transaction {
                                    db.n_savepoint -= 1;
                                }
                            } else {
                                let sp = &db.savepoints[target];
                                db.n_deferred_cons = sp.n_deferred_cons;
                                db.n_deferred_imm_cons = sp.n_deferred_imm_cons;
                            }
                            if !is_transaction || p1 == SAVEPOINT_ROLLBACK {
                                if let Err(e) = crate::sql::vtab::savepoint(db, p1, vtab_sp) {
                                    break 'run self.vtab_abort(e);
                                }
                            }
                        }
                        if self.state == State::Halt {
                            break 'run Abort::Return(ErrorCode::DONE);
                        }
                    }
                    op::AUTO_COMMIT => {
                        let desired = p1 != 0;
                        let rollback = p2 != 0;
                        if desired != db.auto_commit {
                            if rollback {
                                db.rollback_all(ErrorCode::ABORT_ROLLBACK);
                                db.auto_commit = true;
                            } else if desired && db.n_vdbe_write > 0 {
                                self.set_error(
                                    "cannot commit transaction - SQL statements in progress",
                                );
                                break 'run Abort::Error(ErrorCode::BUSY);
                            } else {
                                let frc = self.check_fk_deferred(db);
                                if frc != ErrorCode::OK {
                                    break 'run Abort::Return(frc);
                                }
                                db.auto_commit = desired;
                            }
                            if self.halt(db) == ErrorCode::BUSY {
                                self.pc = pc as i32;
                                db.auto_commit = !desired;
                                self.rc = ErrorCode::BUSY;
                                break 'run Abort::Return(ErrorCode::BUSY);
                            }
                            db.close_savepoints();
                            let rc = if self.rc == ErrorCode::OK {
                                ErrorCode::DONE
                            } else {
                                ErrorCode::ERROR
                            };
                            break 'run Abort::Return(rc);
                        }
                        self.set_error(if !desired {
                            "cannot start a transaction within a transaction"
                        } else if rollback {
                            "cannot rollback - no transaction is active"
                        } else {
                            "cannot commit - no transaction is active"
                        });
                        break 'run Abort::Error(ErrorCode::ERROR);
                    }
                    op::TRANSACTION => {
                        if p2 != 0 && db.flags & (cflags::QUERY_ONLY | cflags::CORRUPT_RD_ONLY) != 0
                        {
                            let rc = if db.flags & cflags::QUERY_ONLY != 0 {
                                ErrorCode::READONLY
                            } else {
                                ErrorCode::CORRUPT
                            };
                            break 'run Abort::Error(rc);
                        }
                        let i_db = p1 as usize;
                        let mut i_meta: i64 = 0;
                        db.sync_btree_config(i_db);
                        let auto_commit = db.auto_commit;
                        let n_vdbe_read = db.n_vdbe_read;
                        if let Some(bt) = db.dbs[i_db].bt.as_mut() {
                            match bt.begin_trans(p2) {
                                Ok(m) => i_meta = i64::from(m as i32),
                                Err(e) if e.0 & 0xff == ErrorCode::BUSY.0 => {
                                    self.pc = pc as i32;
                                    self.rc = e;
                                    break 'run Abort::Return(e);
                                }
                                Err(e) => break 'run Abort::Error(e),
                            }
                            if self.uses_stmt_journal
                                && p2 != 0
                                && (!auto_commit || n_vdbe_read > 1)
                            {
                                if self.i_statement == 0 {
                                    db.n_statement += 1;
                                    self.i_statement = db.n_savepoint + db.n_statement;
                                }
                                if let Err(e) = crate::sql::vtab::savepoint(
                                    db,
                                    SAVEPOINT_BEGIN,
                                    self.i_statement - 1,
                                ) {
                                    break 'run self.vtab_abort(e);
                                }
                                let bt = db.dbs[i_db].bt.as_mut().expect("open");
                                tri!('run, bt.begin_stmt(self.i_statement as usize));
                                self.n_stmt_def_cons = db.n_deferred_cons;
                                self.n_stmt_def_imm_cons = db.n_deferred_imm_cons;
                            }
                        }
                        let gen = match self.ops[pc].p4 {
                            P4::Int32(g) => g,
                            _ => 0,
                        };
                        if p5 != 0 && (i_meta != i64::from(p3) || db.dbs[i_db].generation != gen) {
                            self.set_error("database schema has changed");
                            // The schema changed under this connection: read it
                            // again before the next statement is prepared.
                            if i64::from(db.dbs[i_db].schema_cookie) != i_meta {
                                db.reset_one_schema(i_db);
                            }
                            self.sync_expiry(db);
                            self.expired = 1;
                            self.change_cnt_on = false;
                            break 'run Abort::Error(ErrorCode::SCHEMA);
                        }
                    }
                    op::READ_COOKIE => {
                        let bt = db.dbs[p1 as usize].bt.as_ref().expect("open");
                        let v = bt.get_meta(p3 as usize) as i32;
                        self.mem[p2 as usize].set_int(v.into());
                    }
                    op::SET_COOKIE => {
                        let d = &mut db.dbs[p1 as usize];
                        let rc =
                            d.bt.as_mut()
                                .expect("open")
                                .update_meta(p2 as usize, p3 as u32);
                        if p2 as usize == meta::SCHEMA_VERSION {
                            d.schema_cookie = (p3 as u32).wrapping_sub(u32::from(p5)) as i32;
                            db.m_db_flags |= DBFLAG_SCHEMA_CHANGE;
                        } else if p2 as usize == meta::FILE_FORMAT {
                            d.file_format = p3 as u8;
                        }
                        if p1 == 1 {
                            // Invalidate all prepared statements whenever the
                            // TEMP schema changes (ticket #1644), but not this one.
                            db.expire_prepared_statements(0);
                            self.sync_expiry(db);
                            self.expired = 0;
                        }
                        tri!('run, rc);
                    }

                    // ---- Opening and closing cursors ----
                    op::REOPEN_IDX | op::OPEN_READ | op::OPEN_WRITE => {
                        let reuse = opcode == op::REOPEN_IDX
                            && matches!(&self.cursors[p1 as usize], Some(c) if c.pgno_root == p2 as u32);
                        let (src, bc) = if reuse {
                            let c = self.cursors[p1 as usize].as_mut().expect("open");
                            let (src, bc) = c.bt_cursor().expect("a b-tree cursor");
                            btree(&mut db.dbs, &mut self.ephemerals, src).clear_cursor(bc);
                            (src, bc)
                        } else {
                            self.sync_expiry(db);
                            if self.expired == 1 {
                                break 'run Abort::Error(ErrorCode::ABORT_ROLLBACK);
                            }
                            let i_db = p3 as usize;
                            let mut root = p2 as u32;
                            let wr = if opcode == op::OPEN_WRITE {
                                let ff = db.dbs[i_db].file_format;
                                if ff < self.min_write_file_format {
                                    self.min_write_file_format = ff;
                                }
                                if p5 & OPFLAG_P2ISREG != 0 {
                                    self.mem[p2 as usize].integerify();
                                    root = self.mem[p2 as usize].i as u32;
                                }
                                btree_c::WRCSR | (u32::from(p5) & btree_c::FORDELETE)
                            } else {
                                0
                            };
                            let (ki, n_field) = match &self.ops[pc].p4 {
                                P4::KeyInfo(k) => (Some(k.clone()), k.n_all_field as usize),
                                P4::Int32(n) => (None, *n as usize),
                                _ => (None, 0),
                            };
                            self.free_cursor(p1 as usize, db);
                            let bt = db.dbs[i_db].bt.as_mut().expect("open");
                            let dyn_ki = ki.clone().map(|k| {
                                Arc::new(SharedKeyInfo(k)) as Arc<dyn crate::btree::KeyInfo>
                            });
                            let bc = tri!('run, bt.cursor(root, wr, dyn_ki));
                            let mut c = VdbeCursor::pooled(
                                &mut self.cursor_pool,
                                CurKind::Btree {
                                    src: BtSrc::Db(i_db),
                                    cur: bc,
                                },
                                n_field,
                            );
                            c.i_db = i_db as i32;
                            c.null_row = true;
                            c.is_ordered = true;
                            c.pgno_root = root;
                            c.wr_flag = wr;
                            c.is_table = ki.is_none();
                            c.key_info = ki;
                            self.cursors[p1 as usize] = Some(c);
                            (BtSrc::Db(i_db), bc)
                        };
                        btree(&mut db.dbs, &mut self.ephemerals, src).cursor_hint_flags(
                            bc,
                            u32::from(p5 & (OPFLAG_BULKCSR | OPFLAG_SEEKEQ)),
                        );
                    }
                    op::OPEN_DUP => {
                        let orig = self.cursors[p2 as usize].as_ref().expect("cursor");
                        let (src, _) = orig.bt_cursor().expect("a b-tree cursor");
                        let (n_field, ki, is_table, root, ordered) = (
                            orig.n_field,
                            orig.key_info.clone(),
                            orig.is_table,
                            orig.pgno_root,
                            orig.is_ordered,
                        );
                        self.cursors[p2 as usize].as_mut().expect("cursor").no_reuse = true;
                        self.free_cursor(p1 as usize, db);
                        let BtSrc::Eph(k) = src else {
                            break 'run Abort::Error(ErrorCode::INTERNAL);
                        };
                        let e = self.ephemerals[k].as_mut().expect("open");
                        let dyn_ki = ki
                            .clone()
                            .map(|k| Arc::new(SharedKeyInfo(k)) as Arc<dyn crate::btree::KeyInfo>);
                        let bc = tri!('run, e.bt.cursor(root, btree_c::WRCSR, dyn_ki));
                        e.refs += 1;
                        let mut c = VdbeCursor::pooled(
                            &mut self.cursor_pool,
                            CurKind::Btree { src, cur: bc },
                            n_field,
                        );
                        c.null_row = true;
                        c.is_ephemeral = true;
                        c.key_info = ki;
                        c.is_table = is_table;
                        c.pgno_root = root;
                        c.is_ordered = ordered;
                        c.no_reuse = true;
                        self.cursors[p1 as usize] = Some(c);
                    }
                    op::OPEN_AUTOINDEX | op::OPEN_EPHEMERAL => {
                        if p3 > 0 {
                            self.mem[p3 as usize].z.clear();
                        }
                        let reuse = matches!(&self.cursors[p1 as usize],
                            Some(c) if !c.no_reuse && p2 as usize <= c.n_field);
                        if reuse {
                            let c = self.cursors[p1 as usize].as_mut().expect("cursor");
                            c.seq_count = 0;
                            c.cache_status = CACHE_STALE;
                            let (src, _) = c.bt_cursor().expect("a b-tree cursor");
                            let root = c.pgno_root;
                            tri!('run, btree(&mut db.dbs, &mut self.ephemerals, src).clear_table(root, None));
                        } else {
                            self.free_cursor(p1 as usize, db);
                            let vfs_flags = OpenFlags::READWRITE
                                | OpenFlags::CREATE
                                | OpenFlags::EXCLUSIVE
                                | OpenFlags::DELETEONCLOSE
                                | OpenFlags::TRANSIENT_DB;
                            let mut bt = tri!('run, Btree::open(
                                db.vfs.clone(),
                                None,
                                crate::btree::DbConfig::default(),
                                btree_c::OMIT_JOURNAL | btree_c::SINGLE | u32::from(p5),
                                vfs_flags,
                            ));
                            tri!('run, bt.begin_trans(1));
                            let ki = match &self.ops[pc].p4 {
                                P4::KeyInfo(k) => Some(k.clone()),
                                _ => None,
                            };
                            let (root, bc) = if let Some(k) = &ki {
                                let root =
                                    tri!('run, bt.create_table(btree_c::BLOBKEY | u32::from(p5)));
                                let dyn_ki = Arc::new(SharedKeyInfo(k.clone()))
                                    as Arc<dyn crate::btree::KeyInfo>;
                                (
                                    root,
                                    tri!('run, bt.cursor(root, btree_c::WRCSR, Some(dyn_ki))),
                                )
                            } else {
                                (1, tri!('run, bt.cursor(1, btree_c::WRCSR, None)))
                            };
                            let slot = match self.ephemerals.iter().position(Option::is_none) {
                                Some(k) => k,
                                None => {
                                    self.ephemerals.push(None);
                                    self.ephemerals.len() - 1
                                }
                            };
                            self.ephemerals[slot] = Some(EphBtree { bt, refs: 1 });
                            let mut c = VdbeCursor::pooled(
                                &mut self.cursor_pool,
                                CurKind::Btree {
                                    src: BtSrc::Eph(slot),
                                    cur: bc,
                                },
                                p2 as usize,
                            );
                            c.is_ephemeral = true;
                            c.is_table = ki.is_none();
                            c.key_info = ki;
                            c.pgno_root = root;
                            c.is_ordered = p5 as u32 != btree_c::UNORDERED;
                            self.cursors[p1 as usize] = Some(c);
                        }
                        self.cursors[p1 as usize].as_mut().expect("cursor").null_row = true;
                    }
                    op::SEQUENCE_TEST => {
                        let c = self.cursors[p1 as usize].as_mut().expect("cursor");
                        c.seq_count += 1;
                        if c.seq_count == 1 {
                            next = to_p2;
                        }
                    }
                    op::OPEN_PSEUDO => {
                        self.free_cursor(p1 as usize, db);
                        let mut c =
                            VdbeCursor::pooled(&mut self.cursor_pool, CurKind::Pseudo, p3 as usize);
                        c.null_row = true;
                        c.seek_result = p2;
                        c.is_table = true;
                        self.cursors[p1 as usize] = Some(c);
                    }
                    op::CLOSE => self.free_cursor(p1 as usize, db),
                    op::COLUMNS_USED => {
                        let c = self.cursors[p1 as usize].as_mut().expect("cursor");
                        c.mask_used = ((p3 as u32 as u64) << 32) | u64::from(p2 as u32);
                    }

                    // ---- Seeking ----
                    op::SEEK_LT | op::SEEK_LE | op::SEEK_GE | op::SEEK_GT => {
                        let mut oc = opcode;
                        let mut eq_only = false;
                        let c = self.cursors[p1 as usize].as_mut().expect("cursor");
                        c.null_row = false;
                        c.seek_op = opcode;
                        c.deferred_moveto = false;
                        c.cache_status = CACHE_STALE;
                        let (src, bc) = c.bt_cursor().expect("a b-tree cursor");
                        let bt = btree(&mut db.dbs, &mut self.ephemerals, src);
                        let mut res: i32;
                        'seek: {
                            if c.is_table {
                                let mut x = self.mem[p3 as usize].clone();
                                if x.flags & (mf::INT | mf::REAL | mf::INT_REAL | mf::STR)
                                    == mf::STR
                                {
                                    x.apply_numeric_affinity(false);
                                }
                                let i_key = x.int_value();
                                let new_type = x.flags;
                                if new_type & (mf::INT | mf::INT_REAL) == 0 {
                                    if new_type & mf::REAL == 0 {
                                        if new_type & mf::NULL != 0 || oc >= op::SEEK_GE {
                                            pc = to_p2;
                                            continue 'ops;
                                        }
                                        let empty = tri!('run, bt.last(bc));
                                        res = i32::from(empty);
                                        break 'seek;
                                    }
                                    let cmp = int_float_compare(i_key, x.r);
                                    if cmp > 0 {
                                        if oc & 1 == op::SEEK_GT & 1 {
                                            oc -= 1;
                                        }
                                    } else if cmp < 0 && oc & 1 == op::SEEK_LT & 1 {
                                        oc += 1;
                                    }
                                }
                                res = tri!('run, bt.table_moveto(bc, i_key, false));
                                c.moveto_target = i_key;
                            } else {
                                if bt.cursor_has_hint(bc, BTREE_SEEK_EQ) {
                                    eq_only = true;
                                }
                                let n = match self.ops[pc].p4 {
                                    P4::Int32(n) => n as usize,
                                    _ => 0,
                                };
                                let ki = c.key_info.clone().expect("an index cursor");
                                let dflt = if (oc - op::SEEK_LT) & 1 != 0 { -1 } else { 1 };
                                let vals = key_values(
                                    &mut self.key_scratch,
                                    &self.mem[p3 as usize..p3 as usize + n],
                                );
                                let mut r = UnpackedRecord::from_mems(ki, vals, n as u16, dflt);
                                r.eq_seen = false;
                                let moved = bt.index_moveto(bc, &mut r);
                                self.key_scratch = std::mem::take(&mut r.mem);
                                res = tri!('run, moved);
                                if eq_only && !r.eq_seen {
                                    res = 1;
                                    break 'seek;
                                }
                            }
                            if oc >= op::SEEK_GE {
                                if res < 0 || (res == 0 && oc == op::SEEK_GT) {
                                    res = 0;
                                    match bt.next(bc) {
                                        Ok(()) => {}
                                        Err(ErrorCode::DONE) => res = 1,
                                        Err(e) => break 'run Abort::Error(e),
                                    }
                                } else {
                                    res = 0;
                                }
                            } else if res > 0 || (res == 0 && oc == op::SEEK_LT) {
                                res = 0;
                                match bt.previous(bc) {
                                    Ok(()) => {}
                                    Err(ErrorCode::DONE) => res = 1,
                                    Err(e) => break 'run Abort::Error(e),
                                }
                            } else {
                                res = i32::from(bt.eof(bc));
                            }
                        }
                        if res != 0 {
                            next = to_p2;
                        } else if eq_only {
                            next = pc + 2;
                        }
                    }
                    op::SEEK_SCAN => {
                        let (np1, np3, nf, np2) = {
                            let o = &self.ops[pc + 1];
                            (
                                o.p1,
                                o.p3,
                                match o.p4 {
                                    P4::Int32(n) => n,
                                    _ => 0,
                                },
                                o.p2 as usize,
                            )
                        };
                        let c = self.cursors[np1 as usize].as_mut().expect("cursor");
                        let (src, bc) = c.bt_cursor().expect("a b-tree cursor");
                        let bt = btree(&mut db.dbs, &mut self.ephemerals, src);
                        if bt.cursor_is_valid(bc) {
                            let mut n_step = p1;
                            let ki = c.key_info.clone().expect("an index cursor");
                            let vals = key_values(
                                &mut self.key_scratch,
                                &self.mem[np3 as usize..(np3 + nf) as usize],
                            );
                            let mut r = UnpackedRecord::from_mems(ki, vals, nf as u16, 0);
                            loop {
                                let res = tri!('run, idx_key_compare(bt, bc, &mut r));
                                if res > 0 && p5 == 0 {
                                    // seekscan_search_fail: jump to the
                                    // OP_SeekGE's P2.
                                    next = np2;
                                    break;
                                }
                                if res >= 0 {
                                    next = to_p2;
                                    break;
                                }
                                if n_step <= 0 {
                                    break;
                                }
                                n_step -= 1;
                                c.cache_status = CACHE_STALE;
                                match bt.next(bc) {
                                    Ok(()) => {}
                                    Err(ErrorCode::DONE) => {
                                        next = np2;
                                        break;
                                    }
                                    Err(e) => break 'run Abort::Error(e),
                                }
                            }
                        }
                    }
                    op::SEEK_HIT => {
                        let c = self.cursors[p1 as usize].as_mut().expect("cursor");
                        if i32::from(c.seek_hit) < p2 {
                            c.seek_hit = p2 as u16;
                        } else if i32::from(c.seek_hit) > p3 {
                            c.seek_hit = p3 as u16;
                        }
                    }
                    op::IF_NO_HOPE | op::NO_CONFLICT | op::NOT_FOUND | op::FOUND => {
                        let n_field = match self.ops[pc].p4 {
                            P4::Int32(n) => n,
                            _ => 0,
                        };
                        let c = self.cursors[p1 as usize].as_mut().expect("cursor");
                        if opcode == op::IF_NO_HOPE && i32::from(c.seek_hit) >= n_field {
                            pc = next;
                            continue;
                        }
                        c.seek_op = opcode;
                        let (src, bc) = c.bt_cursor().expect("a b-tree cursor");
                        let bt = btree(&mut db.dbs, &mut self.ephemerals, src);
                        let ki = c.key_info.clone().expect("an index cursor");
                        let mut r = if n_field > 0 {
                            let vals = key_values(
                                &mut self.key_scratch,
                                &self.mem[p3 as usize..(p3 + n_field) as usize],
                            );
                            UnpackedRecord::from_mems(ki, vals, n_field as u16, 0)
                        } else {
                            self.mem[p3 as usize].expand_blob();
                            let mut r = UnpackedRecord::from_record(ki, &self.mem[p3 as usize].z);
                            r.default_rc = 0;
                            r
                        };
                        let moved = bt.index_moveto(bc, &mut r);
                        if n_field > 0 {
                            self.key_scratch = std::mem::take(&mut r.mem);
                        }
                        c.seek_result = tri!('run, moved);
                        let exists = c.seek_result == 0;
                        c.null_row = !exists;
                        c.deferred_moveto = false;
                        c.cache_status = CACHE_STALE;
                        if opcode == op::FOUND {
                            if exists {
                                next = to_p2;
                            }
                        } else if !exists {
                            next = to_p2;
                        } else {
                            if opcode == op::NO_CONFLICT
                                && (0..n_field.max(0) as usize)
                                    .any(|i| self.mem[p3 as usize + i].flags & mf::NULL != 0)
                            {
                                next = to_p2;
                            }
                            if next != to_p2 && opcode == op::IF_NO_HOPE {
                                c.seek_hit = n_field as u16;
                            }
                        }
                    }
                    op::SEEK_ROWID | op::NOT_EXISTS => {
                        let i_key;
                        let m = &self.mem[p3 as usize];
                        if opcode == op::SEEK_ROWID && m.flags & (mf::INT | mf::INT_REAL) == 0 {
                            let mut x = m.clone();
                            if x.flags & mf::STR != 0 {
                                x.apply_numeric_affinity(true);
                            }
                            if x.flags & mf::INT != 0 {
                                i_key = x.i;
                            } else if x.flags & mf::REAL == 0
                                || x.r < -9_223_372_036_854_775_808.0
                                || x.r > 9_223_372_036_854_774_784.0
                                || real_to_i64(x.r) as f64 != x.r
                            {
                                pc = to_p2;
                                continue;
                            } else {
                                i_key = real_to_i64(x.r);
                            }
                        } else {
                            i_key = m.i;
                        }
                        let c = self.cursors[p1 as usize].as_mut().expect("cursor");
                        if opcode == op::SEEK_ROWID {
                            c.seek_op = op::SEEK_ROWID;
                        }
                        let (src, bc) = c.bt_cursor().expect("a b-tree cursor");
                        let bt = btree(&mut db.dbs, &mut self.ephemerals, src);
                        let r = bt.table_moveto(bc, i_key, false);
                        c.moveto_target = i_key;
                        c.null_row = false;
                        c.cache_status = CACHE_STALE;
                        c.deferred_moveto = false;
                        let res = *r.as_ref().unwrap_or(&0);
                        c.seek_result = res;
                        if res != 0 {
                            if p2 == 0 {
                                break 'run Abort::Error(ErrorCode::CORRUPT);
                            }
                            next = to_p2;
                        }
                        if let Err(e) = r {
                            break 'run Abort::Error(e);
                        }
                    }
                    op::SEQUENCE => {
                        let c = self.cursors[p1 as usize].as_mut().expect("cursor");
                        let v = c.seq_count;
                        c.seq_count += 1;
                        self.mem[p2 as usize].set_int(v);
                    }
                    op::NEW_ROWID => {
                        let c = self.cursors[p1 as usize].as_mut().expect("cursor");
                        let (src, bc) = c.bt_cursor().expect("a b-tree cursor");
                        let bt = btree(&mut db.dbs, &mut self.ephemerals, src);
                        let mut v: i64 = 0;
                        if !c.use_random_rowid {
                            let empty = tri!('run, bt.last(bc));
                            if empty {
                                v = 1;
                            } else {
                                v = bt.integer_key(bc);
                                if v == i64::MAX {
                                    c.use_random_rowid = true;
                                } else {
                                    v += 1;
                                }
                            }
                        }
                        if p3 != 0 {
                            // The AUTOINCREMENT register is in the statement's
                            // own program, even inside a trigger.
                            let m = match self.frames.first_mut() {
                                Some(f) => &mut f.mem[p3 as usize],
                                None => &mut self.mem[p3 as usize],
                            };
                            m.integerify();
                            if m.i == i64::MAX || c.use_random_rowid {
                                break 'run Abort::Error(ErrorCode::FULL);
                            }
                            if v < m.i + 1 {
                                v = m.i + 1;
                            }
                            m.i = v;
                        }
                        if c.use_random_rowid {
                            let mut cnt = 0;
                            loop {
                                let mut b = [0u8; 8];
                                crate::random::randomness(&mut b);
                                v = i64::from_le_bytes(b) & (i64::MAX >> 1);
                                v += 1;
                                let res = tri!('run, bt.table_moveto(bc, v, false));
                                cnt += 1;
                                if res != 0 {
                                    break;
                                }
                                if cnt >= 100 {
                                    break 'run Abort::Error(ErrorCode::FULL);
                                }
                            }
                        }
                        c.deferred_moveto = false;
                        c.cache_status = CACHE_STALE;
                        self.mem[p2 as usize].set_int(v);
                    }
                    op::INSERT => {
                        // (The pre-update hook is not in a default build.)
                        let hook_tab = match &self.ops[pc].p4 {
                            P4::Table(t) if db.update_cb.is_some() => Some(t.name.clone()),
                            _ => None,
                        };
                        if p5 & OPFLAG_ISNOOP != 0 {
                            pc = next;
                            continue;
                        }
                        let n_key = self.mem[p3 as usize].i;
                        if p5 & OPFLAG_NCHANGE != 0 {
                            self.n_change += 1;
                            if p5 & OPFLAG_LASTROWID != 0 {
                                db.last_rowid = n_key;
                            }
                        }
                        let c = self.cursors[p1 as usize].as_mut().expect("cursor");
                        let (src, bc) = c.bt_cursor().expect("a b-tree cursor");
                        let bt = btree(&mut db.dbs, &mut self.ephemerals, src);
                        let data = &self.mem[p2 as usize];
                        let x = BtreePayload {
                            key: None,
                            n_key,
                            data: &data.z,
                            n_zero: if data.flags & mf::ZERO != 0 {
                                data.n_zero
                            } else {
                                0
                            },
                        };
                        let seek = if p5 & OPFLAG_USESEEKRESULT != 0 {
                            c.seek_result
                        } else {
                            0
                        };
                        let r = bt.insert(
                            bc,
                            &x,
                            (p5 & (OPFLAG_APPEND | OPFLAG_SAVEPOSITION | OPFLAG_PREFORMAT)) as u8,
                            seek,
                            None,
                        );
                        c.deferred_moveto = false;
                        c.cache_status = CACHE_STALE;
                        let i_db = c.i_db;
                        tri!('run, r);
                        if let Some(t) = hook_tab {
                            let op = if p5 & OPFLAG_ISUPDATE != 0 {
                                crate::hooks::UPDATE
                            } else {
                                crate::hooks::INSERT
                            };
                            db.call_update_hook(op, i_db as usize, &t, n_key);
                        }
                    }
                    op::ROW_CELL => {
                        let (dsrc, dc) = self.cursors[p1 as usize]
                            .as_ref()
                            .expect("cursor")
                            .bt_cursor()
                            .expect("b-tree");
                        let (ssrc, sc) = self.cursors[p2 as usize]
                            .as_ref()
                            .expect("cursor")
                            .bt_cursor()
                            .expect("b-tree");
                        let i_key = if p3 != 0 { self.mem[p3 as usize].i } else { 0 };
                        let r = if dsrc == ssrc {
                            btree(&mut db.dbs, &mut self.ephemerals, dsrc)
                                .transfer_row(dc, None, sc, i_key)
                        } else {
                            let (dbt, sbt) =
                                two_btrees(&mut db.dbs, &mut self.ephemerals, dsrc, ssrc);
                            dbt.transfer_row(dc, Some(sbt), sc, i_key)
                        };
                        tri!('run, r);
                    }
                    op::DELETE => {
                        let hook_tab = match &self.ops[pc].p4 {
                            P4::Table(t) if db.update_cb.is_some() => {
                                Some((t.name.clone(), t.has_rowid))
                            }
                            _ => None,
                        };
                        if p2 & i32::from(OPFLAG_ISNOOP) != 0 {
                            pc = next;
                            continue;
                        }
                        let c = self.cursors[p1 as usize].as_mut().expect("cursor");
                        let (src, bc) = c.bt_cursor().expect("a b-tree cursor");
                        let bt = btree(&mut db.dbs, &mut self.ephemerals, src);
                        if hook_tab.is_some() && p5 & OPFLAG_SAVEPOSITION != 0 && c.is_table {
                            c.moveto_target = bt.integer_key(bc);
                        }
                        let r = bt.delete(bc, p5 as u8);
                        c.cache_status = CACHE_STALE;
                        c.seek_result = 0;
                        let (i_db, target) = (c.i_db, c.moveto_target);
                        tri!('run, r);
                        if p2 & i32::from(OPFLAG_NCHANGE) != 0 {
                            self.n_change += 1;
                            if let Some((t, true)) = hook_tab {
                                db.call_update_hook(
                                    crate::hooks::DELETE,
                                    i_db as usize,
                                    &t,
                                    target,
                                );
                            }
                        }
                    }
                    op::RESET_COUNT => {
                        db.set_changes(self.n_change);
                        self.n_change = 0;
                    }
                    op::ROW_DATA => {
                        let c = self.cursors[p1 as usize].as_mut().expect("cursor");
                        let (src, bc) = c.bt_cursor().expect("a b-tree cursor");
                        let bt = btree(&mut db.dbs, &mut self.ephemerals, src);
                        let n = bt.payload_size(bc);
                        if i64::from(n) > limit_length {
                            break 'run Abort::TooBig;
                        }
                        let buf = tri!('run, bt.payload_zero_offset(bc, n));
                        let mut m = Mem::from_blob(&buf);
                        m.enc = self.mem[p2 as usize].enc;
                        self.mem[p2 as usize] = m;
                    }
                    op::ROWID => {
                        let c = self.cursors[p1 as usize].as_mut().expect("cursor");
                        let v;
                        if let (CurKind::Vtab(_), false) = (c.kind, c.null_row) {
                            match self.op_vrowid(db, p1 as usize) {
                                Ok(r) => self.mem[p2 as usize].set_int(r),
                                Err(e) => break 'run self.vtab_abort(e),
                            }
                            pc = next;
                            continue;
                        } else if c.null_row {
                            self.mem[p2 as usize].set_null();
                            pc = next;
                            continue;
                        } else if c.deferred_moveto {
                            v = c.moveto_target;
                        } else {
                            let (src, bc) = c.bt_cursor().expect("a b-tree cursor");
                            let bt = btree(&mut db.dbs, &mut self.ephemerals, src);
                            tri!('run, cursor_restore(c, bt));
                            if c.null_row {
                                self.mem[p2 as usize].set_null();
                                pc = next;
                                continue;
                            }
                            v = bt.integer_key(bc);
                        }
                        self.mem[p2 as usize].set_int(v);
                    }
                    op::NULL_ROW => {
                        if self.cursors[p1 as usize].is_none() {
                            let mut c =
                                VdbeCursor::pooled(&mut self.cursor_pool, CurKind::Pseudo, 1);
                            c.seek_result = 0;
                            c.is_table = true;
                            c.no_reuse = true;
                            self.cursors[p1 as usize] = Some(c);
                        }
                        let c = self.cursors[p1 as usize].as_mut().expect("cursor");
                        c.null_row = p2 == 0;
                        c.cache_status = CACHE_STALE;
                        if let Some((src, bc)) = c.bt_cursor() {
                            btree(&mut db.dbs, &mut self.ephemerals, src).clear_cursor(bc);
                        }
                        if c.seek_op == 0 {
                            c.seek_op = op::NULL_ROW;
                        }
                    }
                    op::SEEK_END | op::LAST => {
                        let c = self.cursors[p1 as usize].as_mut().expect("cursor");
                        let (src, bc) = c.bt_cursor().expect("a b-tree cursor");
                        let bt = btree(&mut db.dbs, &mut self.ephemerals, src);
                        c.seek_op = opcode;
                        if opcode == op::SEEK_END {
                            c.seek_result = -1;
                            if bt.cursor_is_valid(bc) {
                                pc = next;
                                continue;
                            }
                        }
                        let r = bt.last(bc);
                        let empty = *r.as_ref().unwrap_or(&false);
                        c.null_row = empty;
                        c.deferred_moveto = false;
                        c.cache_status = CACHE_STALE;
                        tri!('run, r);
                        if p2 > 0 && empty {
                            next = to_p2;
                        }
                    }
                    op::IF_SIZE_BETWEEN => {
                        let c = self.cursors[p1 as usize].as_mut().expect("cursor");
                        let (src, bc) = c.bt_cursor().expect("a b-tree cursor");
                        let bt = btree(&mut db.dbs, &mut self.ephemerals, src);
                        let empty = tri!('run, bt.first(bc));
                        let sz: i64 = if empty {
                            -1
                        } else {
                            i64::from(log_est(bt.row_count_est(bc) as u64))
                        };
                        let p4 = match self.ops[pc].p4 {
                            P4::Int32(n) => i64::from(n),
                            _ => 0,
                        };
                        if sz >= i64::from(p3) && sz <= p4 {
                            next = to_p2;
                        }
                    }
                    op::SORTER_SORT | op::SORT | op::REWIND => {
                        if opcode != op::REWIND {
                            self.counters[STMTSTATUS_SORT] =
                                self.counters[STMTSTATUS_SORT].wrapping_add(1);
                        }
                        let c = self.cursors[p1 as usize].as_mut().expect("cursor");
                        if let CurKind::Sorter(k) = c.kind {
                            let empty =
                                tri!('run, self.sorters[k].as_mut().expect("open").rewind());
                            c.null_row = empty;
                            if p2 > 0 && empty {
                                next = to_p2;
                            }
                            pc = next;
                            continue;
                        }
                        c.seek_op = op::REWIND;
                        let (src, bc) = c.bt_cursor().expect("a b-tree cursor");
                        let bt = btree(&mut db.dbs, &mut self.ephemerals, src);
                        let r = bt.first(bc);
                        c.deferred_moveto = false;
                        c.cache_status = CACHE_STALE;
                        let empty = tri!('run, r);
                        c.null_row = empty;
                        if p2 > 0 && empty {
                            next = to_p2;
                        }
                    }
                    op::IF_EMPTY => {
                        let c = self.cursors[p1 as usize].as_mut().expect("cursor");
                        let (src, bc) = c.bt_cursor().expect("a b-tree cursor");
                        let bt = btree(&mut db.dbs, &mut self.ephemerals, src);
                        if tri!('run, bt.is_empty(bc)) {
                            next = to_p2;
                        }
                    }
                    op::NEXT | op::PREV => {
                        let c = self.cursors[p1 as usize].as_mut().expect("cursor");
                        let (src, bc) = c.bt_cursor().expect("a b-tree cursor");
                        let bt = btree(&mut db.dbs, &mut self.ephemerals, src);
                        let r = if opcode == op::NEXT {
                            bt.next(bc)
                        } else {
                            bt.previous(bc)
                        };
                        c.cache_status = CACHE_STALE;
                        match r {
                            Ok(()) => {
                                c.null_row = false;
                                let k = p5 as usize;
                                if k < self.counters.len() {
                                    self.counters[k] = self.counters[k].wrapping_add(1);
                                }
                                next = to_p2;
                            }
                            Err(ErrorCode::DONE) => c.null_row = true,
                            Err(e) => break 'run Abort::Error(e),
                        }
                        check_for_interrupt!('run);
                    }
                    op::IDX_INSERT => {
                        if p5 & OPFLAG_NCHANGE != 0 {
                            self.n_change += 1;
                        }
                        self.mem[p2 as usize].expand_blob();
                        let c = self.cursors[p1 as usize].as_mut().expect("cursor");
                        let (src, bc) = c.bt_cursor().expect("a b-tree cursor");
                        let bt = btree(&mut db.dbs, &mut self.ephemerals, src);
                        let n_mem = match self.ops[pc].p4 {
                            P4::Int32(n) => n.max(0) as usize,
                            _ => 0,
                        };
                        let key = &self.mem[p2 as usize].z;
                        let x = BtreePayload {
                            key: Some(key),
                            n_key: key.len() as i64,
                            data: &[],
                            n_zero: 0,
                        };
                        let mut r = (n_mem > 0).then(|| {
                            let vals = key_values(
                                &mut self.key_scratch,
                                &self.mem[p3 as usize..p3 as usize + n_mem],
                            );
                            UnpackedRecord::from_mems(
                                c.key_info.clone().expect("an index cursor"),
                                vals,
                                n_mem as u16,
                                0,
                            )
                        });
                        let seek = if p5 & OPFLAG_USESEEKRESULT != 0 {
                            c.seek_result
                        } else {
                            0
                        };
                        let res = bt.insert(
                            bc,
                            &x,
                            (p5 & (OPFLAG_APPEND | OPFLAG_SAVEPOSITION | OPFLAG_PREFORMAT)) as u8,
                            seek,
                            r.as_mut().map(|r| r as &mut dyn crate::btree::UnpackedKey),
                        );
                        if let Some(r) = r.as_mut() {
                            self.key_scratch = std::mem::take(&mut r.mem);
                        }
                        c.cache_status = CACHE_STALE;
                        tri!('run, res);
                    }
                    op::IDX_DELETE => {
                        let c = self.cursors[p1 as usize].as_mut().expect("cursor");
                        let (src, bc) = c.bt_cursor().expect("a b-tree cursor");
                        let bt = btree(&mut db.dbs, &mut self.ephemerals, src);
                        let n = p5 as usize;
                        let vals = key_values(
                            &mut self.key_scratch,
                            &self.mem[p2 as usize..p2 as usize + n],
                        );
                        let mut r = UnpackedRecord::from_mems(
                            c.key_info.clone().expect("an index cursor"),
                            vals,
                            n as u16,
                            0,
                        );
                        let mut res = tri!('run, bt.index_moveto(bc, &mut r));
                        if res != 0 {
                            let mask = match &self.ops[pc].p4 {
                                P4::Index(ix) => ix.expr_mask,
                                _ => 0,
                            };
                            res = tri!('run, find_index_key(bt, bc, mask, &r, false));
                            if res != 0 {
                                if db.flags & (cflags::WRITE_SCHEMA | cflags::DEFENSIVE)
                                    != cflags::WRITE_SCHEMA
                                {
                                    self.set_error("index corruption");
                                    break 'run Abort::Error(ErrorCode::CORRUPT_INDEX);
                                }
                                c.cache_status = CACHE_STALE;
                                c.seek_result = 0;
                                pc = next;
                                continue;
                            }
                        }
                        if p3 != 0 {
                            let m = &self.mem[p3 as usize];
                            let n_key = bt.payload_size(bc);
                            if n_key as usize == m.z.len() && m.flags & mf::BLOB != 0 {
                                let r = bt.payload_zero_offset(bc, n_key);
                                if r.as_ref().map_or(true, |b| *b == m.z) {
                                    tri!('run, r);
                                    self.mem[p3 as usize].set_null();
                                    pc = next;
                                    continue;
                                }
                            }
                        }
                        tri!('run, bt.delete(bc, btree_c::AUXDELETE));
                        c.cache_status = CACHE_STALE;
                        c.seek_result = 0;
                    }
                    op::DEFERRED_SEEK | op::IDX_ROWID => {
                        let c = self.cursors[p1 as usize].as_mut().expect("cursor");
                        let (src, bc) = c.bt_cursor().expect("a b-tree cursor");
                        let bt = btree(&mut db.dbs, &mut self.ephemerals, src);
                        tri!('run, cursor_restore(c, bt));
                        if !c.null_row {
                            let n = bt.payload_size(bc);
                            let buf = tri!('run, bt.payload_zero_offset(bc, n));
                            let rowid = tri!('run, idx_rowid(&buf));
                            if opcode == op::DEFERRED_SEEK {
                                let map = match &self.ops[pc].p4 {
                                    P4::IntArray(a) => Some(a.clone()),
                                    _ => None,
                                };
                                let t = self.cursors[p3 as usize].as_mut().expect("cursor");
                                t.null_row = false;
                                t.moveto_target = rowid;
                                t.deferred_moveto = true;
                                t.cache_status = CACHE_STALE;
                                t.alt_map = map;
                                t.alt_cursor = Some(p1 as usize);
                            } else {
                                self.mem[p2 as usize].set_int(rowid);
                            }
                        } else {
                            self.mem[p2 as usize].set_null();
                        }
                    }
                    op::FINISH_SEEK => {
                        let c = self.cursors[p1 as usize].as_mut().expect("cursor");
                        if c.deferred_moveto {
                            let (src, _) = c.bt_cursor().expect("a b-tree cursor");
                            tri!('run, finish_moveto(c, btree(&mut db.dbs, &mut self.ephemerals, src)));
                        }
                    }
                    op::IDX_LE | op::IDX_GT | op::IDX_LT | op::IDX_GE => {
                        let c = self.cursors[p1 as usize].as_mut().expect("cursor");
                        let (src, bc) = c.bt_cursor().expect("a b-tree cursor");
                        let bt = btree(&mut db.dbs, &mut self.ephemerals, src);
                        let n = match self.ops[pc].p4 {
                            P4::Int32(n) => n as usize,
                            _ => 0,
                        };
                        let dflt = if opcode < op::IDX_LT { -1 } else { 0 };
                        let vals = key_values(
                            &mut self.key_scratch,
                            &self.mem[p3 as usize..p3 as usize + n],
                        );
                        let mut r = UnpackedRecord::from_mems(
                            c.key_info.clone().expect("an index cursor"),
                            vals,
                            n as u16,
                            dflt,
                        );
                        let n_cell = bt.payload_size(bc);
                        if n_cell == 0 || n_cell > 0x7fff_ffff {
                            break 'run Abort::Error(ErrorCode::CORRUPT);
                        }
                        let local = bt.payload_fetch(bc);
                        let mut res = if n_cell as usize <= local.len() {
                            r.compare_with_skip(&local[..n_cell as usize], false)
                        } else {
                            let buf = tri!('run, bt.payload_zero_offset(bc, n_cell));
                            r.compare_with_skip(&buf, false)
                        };
                        self.key_scratch = std::mem::take(&mut r.mem);
                        if opcode & 1 == op::IDX_LT & 1 {
                            res = -res;
                        } else {
                            res += 1;
                        }
                        if res > 0 {
                            next = to_p2;
                        }
                    }
                    op::DESTROY => {
                        self.mem[p2 as usize].set_null();
                        if db.n_vdbe_read > db.n_v_destroy + 1 {
                            self.error_action = oe::ABORT;
                            break 'run Abort::Error(ErrorCode::LOCKED);
                        }
                        let bt = db.dbs[p3 as usize].bt.as_mut().expect("open");
                        let r = bt.drop_table(p1 as u32);
                        self.mem[p2 as usize].set_int(i64::from(*r.as_ref().unwrap_or(&0)));
                        let moved = tri!('run, r);
                        if moved != 0 {
                            crate::sql::build::root_page_moved(db, p3 as usize, moved, p1 as u32);
                            reset_schema_on_fault = p3 + 1;
                        }
                    }
                    op::CLEAR => {
                        let mut n_change: i64 = 0;
                        let bt = db.dbs[p2 as usize].bt.as_mut().expect("open");
                        let r = bt.clear_table(p1 as u32, Some(&mut n_change));
                        if p3 != 0 {
                            self.n_change += n_change;
                            if p3 > 0 {
                                let m = &mut self.mem[p3 as usize];
                                m.i = m.i.wrapping_add(n_change);
                            }
                        }
                        tri!('run, r);
                    }
                    op::RESET_SORTER => {
                        let c = self.cursors[p1 as usize].as_mut().expect("cursor");
                        if let CurKind::Sorter(k) = c.kind {
                            self.sorters[k].as_mut().expect("open").reset();
                            pc = next;
                            continue;
                        }
                        let (src, bc) = c.bt_cursor().expect("a b-tree cursor");
                        tri!('run, btree(&mut db.dbs, &mut self.ephemerals, src).clear_table_of_cursor(bc));
                    }
                    op::CREATE_BTREE => {
                        let bt = db.dbs[p1 as usize].bt.as_mut().expect("open");
                        let pgno = tri!('run, bt.create_table(p3 as u32));
                        self.mem[p2 as usize].set_int(i64::from(pgno));
                    }
                    op::INTEGRITY_CK => {
                        let roots: Vec<u32> = match &self.ops[pc].p4 {
                            P4::IntArray(a) => a.clone(),
                            _ => Vec::new(),
                        };
                        let mx_err = (self.mem[p1 as usize].i + 1) as i32;
                        let bt = db.dbs[p5 as usize].bt.as_mut().expect("open");
                        let rep = bt.integrity_check(
                            &roots[..(p2.max(0) as usize).min(roots.len())],
                            mx_err,
                        );
                        for (i, n) in rep.n_row.iter().enumerate() {
                            self.mem[p3 as usize + i].set_int(*n);
                        }
                        self.mem[p1 as usize + 1].set_null();
                        if rep.n_err != 0 {
                            if let Err(e) = rep.rc {
                                break 'run Abort::Error(e);
                            }
                            self.mem[p1 as usize].i -= i64::from(rep.n_err) - 1;
                            let msg = rep.msg.unwrap_or_default();
                            self.mem[p1 as usize + 1] =
                                Mem::from_text(msg.as_bytes(), Encoding::Utf8);
                        }
                        self.mem[p1 as usize + 1].change_encoding(enc);
                        check_for_interrupt!('run);
                    }
                    op::INCR_VACUUM => {
                        let bt = db.dbs[p1 as usize].bt.as_mut().expect("open");
                        match bt.incr_vacuum() {
                            Ok(()) => {}
                            Err(ErrorCode::DONE) => next = to_p2,
                            Err(e) => break 'run Abort::Error(e),
                        }
                    }
                    op::MAX_PGCNT => {
                        let bt = db.dbs[p1 as usize].bt.as_mut().expect("open");
                        let mut new_max = 0u32;
                        if p3 != 0 {
                            new_max = bt.last_page().max(p3 as u32);
                        }
                        let v = bt.max_page_count(new_max);
                        self.mem[p2 as usize].set_int(i64::from(v));
                    }
                    op::PAGECOUNT => {
                        let v = db.dbs[p1 as usize].bt.as_ref().expect("open").last_page();
                        self.mem[p2 as usize].set_int(i64::from(v));
                    }
                    op::TABLE_LOCK => {
                        // Table locks only matter with shared cache, which the
                        // port leaves out (PORTING.md, decision 5).
                    }
                    op::CURSOR_LOCK | op::CURSOR_UNLOCK => {
                        let c = self.cursors[p1 as usize].as_mut().expect("cursor");
                        let (src, bc) = c.bt_cursor().expect("a b-tree cursor");
                        let bt = btree(&mut db.dbs, &mut self.ephemerals, src);
                        if opcode == op::CURSOR_LOCK {
                            bt.cursor_pin(bc);
                        } else {
                            bt.cursor_unpin(bc);
                        }
                    }
                    op::IS_TYPE => {
                        let c = self.cursors[p1 as usize].as_ref().expect("cursor");
                        let mask: u16 = if (p3 as u32) < c.n_hdr_parsed {
                            let t = c.a_type[p3 as usize];
                            if t >= 12 {
                                if t & 1 != 0 {
                                    0x04
                                } else {
                                    0x08
                                }
                            } else {
                                const M: [u16; 12] = [
                                    0x10, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x02, 0x01, 0x01,
                                    0x10, 0x10,
                                ];
                                M[t as usize]
                            }
                        } else {
                            let p4 = match self.ops[pc].p4 {
                                P4::Int32(n) => n,
                                _ => 1,
                            };
                            1u16 << (p4 - 1)
                        };
                        if mask & p5 != 0 {
                            next = to_p2;
                        }
                    }
                    op::IF_NULL_ROW => {
                        if matches!(&self.cursors[p1 as usize], Some(c) if c.null_row) {
                            self.mem[p3 as usize].set_null();
                            next = to_p2;
                        }
                    }
                    op::OFFSET => match self.cursors[p1 as usize].as_mut() {
                        Some(c) if c.bt_cursor().is_some() => {
                            let (src, bc) = c.bt_cursor().expect("a b-tree cursor");
                            let bt = btree(&mut db.dbs, &mut self.ephemerals, src);
                            if c.deferred_moveto {
                                tri!('run, finish_moveto(c, bt));
                            }
                            if bt.eof(bc) {
                                self.mem[p3 as usize].set_null();
                            } else {
                                let o = bt.offset(bc);
                                self.mem[p3 as usize].set_int(o);
                            }
                        }
                        _ => self.mem[p3 as usize].set_null(),
                    },
                    op::COLUMN => {
                        // A deferred seek may read the column from the index.
                        let mut ci = p1 as usize;
                        let mut col = p2 as usize;
                        loop {
                            let c = self.cursors[ci].as_ref().expect("cursor");
                            if c.cache_status != self.cache_ctr && !c.null_row && c.deferred_moveto
                            {
                                if let (Some(map), Some(alt)) = (&c.alt_map, c.alt_cursor) {
                                    let i_map = map.get(col).copied().unwrap_or(0);
                                    if i_map > 0 {
                                        ci = alt;
                                        col = i_map as usize - 1;
                                        continue;
                                    }
                                }
                            }
                            break;
                        }
                        let default = match &self.ops[pc].p4 {
                            P4::Mem(m) => Some(&**m),
                            _ => None,
                        };
                        let args = ColumnArgs {
                            p2: col,
                            p5,
                            default,
                            cache_ctr: self.cache_ctr,
                            enc,
                            limit: limit_length,
                        };
                        let c = self.cursors[ci].as_mut().expect("cursor");
                        // A pseudo-cursor's record is lent from its register
                        // for the call (and given back unless the result
                        // replaces that register).
                        let pseudo_reg = match c.kind {
                            CurKind::Pseudo if c.seek_result > 0 => Some(c.seek_result as usize),
                            _ => None,
                        };
                        let pseudo = pseudo_reg.map(|r| std::mem::take(&mut self.mem[r].z));
                        let bt = c
                            .bt_cursor()
                            .map(|(src, _)| btree(&mut db.dbs, &mut self.ephemerals, src));
                        let r = column(c, bt, pseudo.as_deref(), &args, &mut self.mem[p3 as usize]);
                        if let (Some(reg), Some(z)) = (pseudo_reg, pseudo) {
                            if reg != p3 as usize || r.is_err() {
                                self.mem[reg].z = z;
                            }
                        }
                        match r {
                            Ok(()) => {}
                            Err(ColumnErr::Error(e)) => break 'run Abort::Error(e),
                            Err(ColumnErr::TooBig) => break 'run Abort::TooBig,
                            Err(ColumnErr::Corrupt) => {
                                if self.ops[0].p3 > 0 {
                                    next = self.ops[0].p3 as usize;
                                } else {
                                    break 'run Abort::Error(ErrorCode::CORRUPT);
                                }
                            }
                        }
                    }
                    op::COUNT => {
                        let c = self.cursors[p1 as usize].as_mut().expect("cursor");
                        let (src, bc) = c.bt_cursor().expect("a b-tree cursor");
                        let bt = btree(&mut db.dbs, &mut self.ephemerals, src);
                        let n = if p3 != 0 {
                            bt.row_count_est(bc)
                        } else {
                            tri!('run, bt.count(bc))
                        };
                        self.mem[p2 as usize].set_int(n);
                        check_for_interrupt!('run);
                    }
                    op::EXPIRE => {
                        // P1 0 expires every statement of the connection.
                        if p1 == 0 {
                            db.expire_prepared_statements(p2 as u8);
                            self.sync_expiry(db);
                        } else {
                            self.sync_expiry(db);
                            self.expired = (p2 + 1) as u8;
                        }
                    }
                    // ---- Function calls ----
                    op::PURE_FUNC | op::FUNCTION => {
                        let (func, argc, i_op) = match &self.ops[pc].p4 {
                            P4::FuncCtx(c) => (c.func.clone(), c.argc as usize, c.i_op),
                            _ => break 'run Abort::Error(ErrorCode::INTERNAL),
                        };
                        if let FuncImpl::Connection(f) = func.imp.clone() {
                            let r = f(db, &mut self.mem[p2 as usize..p2 as usize + argc]);
                            match r {
                                Ok(mut m) => {
                                    // (sqlite3VdbeChangeEncoding, as after any function.)
                                    m.change_encoding(db.enc);
                                    self.mem[p3 as usize] = m;
                                }
                                Err((rc, msg)) => {
                                    self.mem[p3 as usize].set_null();
                                    self.set_error(msg);
                                    break 'run Abort::Error(rc);
                                }
                            }
                            pc = next;
                            continue;
                        }
                        let FuncImpl::Scalar(f) = func.imp.clone() else {
                            self.set_error(format!(
                                "function {}() is not supported yet",
                                func.name
                            ));
                            break 'run Abort::Error(ErrorCode::ERROR);
                        };
                        let mut out = std::mem::take(&mut self.mem[p3 as usize]);
                        out.set_type_flag(mf::NULL);
                        let mut ctx = FuncContext {
                            out: &mut out,
                            acc: None,
                            func: &func,
                            enc,
                            limit: limit_length,
                            is_error: 0,
                            skip_flag: false,
                            coll: coll_before(&self.ops, pc),
                            i_op,
                            aux: Some(&mut self.aux_data),
                            db: Some(&*db),
                            current_time: Some(&mut self.i_current_time),
                            pure: (opcode == op::PURE_FUNC).then_some(p5),
                        };
                        f(&mut ctx, &mut self.mem[p2 as usize..p2 as usize + argc]);
                        let is_error = ctx.is_error;
                        self.mem[p3 as usize] = out;
                        if is_error != 0 {
                            let mut rc = ErrorCode::OK;
                            if is_error > 0 {
                                let msg = self.mem[p3 as usize]
                                    .value_text(Encoding::Utf8)
                                    .unwrap_or_default()
                                    .to_vec();
                                self.set_error(msg);
                                rc = ErrorCode(is_error);
                            }
                            delete_aux_data(&mut self.aux_data, i_op, p1);
                            if rc != ErrorCode::OK {
                                break 'run Abort::Error(rc);
                            }
                        }
                    }
                    op::AGG_INVERSE | op::AGG_STEP | op::AGG_STEP1 => {
                        let (func, argc) = match &self.ops[pc].p4 {
                            P4::FuncDef(f) => (f.clone(), p5 as usize),
                            P4::FuncCtx(c) => (c.func.clone(), c.argc as usize),
                            _ => break 'run Abort::Error(ErrorCode::INTERNAL),
                        };
                        let FuncImpl::Aggregate(a) = func.imp.clone() else {
                            self.set_error(format!(
                                "function {}() is not supported yet",
                                func.name
                            ));
                            break 'run Abort::Error(ErrorCode::ERROR);
                        };
                        let mut out = Mem::null();
                        let mut acc = std::mem::take(&mut self.mem[p3 as usize]);
                        let mut ctx = FuncContext {
                            out: &mut out,
                            acc: Some(&mut acc),
                            func: &func,
                            enc,
                            limit: limit_length,
                            is_error: 0,
                            skip_flag: false,
                            coll: coll_before(&self.ops, pc),
                            i_op: pc as i32,
                            aux: Some(&mut self.aux_data),
                            db: Some(&*db),
                            current_time: Some(&mut self.i_current_time),
                            pure: None,
                        };
                        let args = &mut self.mem[p2 as usize..p2 as usize + argc];
                        if p1 != 0 {
                            a.inverse(&mut ctx, args);
                        } else {
                            a.step(&mut ctx, args);
                        }
                        let (is_error, skip) = (ctx.is_error, ctx.skip_flag);
                        self.mem[p3 as usize] = acc;
                        if is_error != 0 {
                            let mut rc = ErrorCode::OK;
                            if is_error > 0 {
                                self.set_error(
                                    out.value_text(Encoding::Utf8).unwrap_or_default().to_vec(),
                                );
                                rc = ErrorCode(is_error);
                            }
                            if skip && pc > 0 && self.ops[pc - 1].opcode == op::COLL_SEQ {
                                let i = self.ops[pc - 1].p1;
                                if i != 0 {
                                    self.mem[i as usize].set_int(1);
                                }
                            }
                            if rc != ErrorCode::OK {
                                break 'run Abort::Error(rc);
                            }
                        }
                    }
                    op::AGG_VALUE | op::AGG_FINAL => {
                        let func = match &self.ops[pc].p4 {
                            P4::FuncDef(f) => f.clone(),
                            P4::FuncCtx(c) => c.func.clone(),
                            _ => break 'run Abort::Error(ErrorCode::INTERNAL),
                        };
                        let FuncImpl::Aggregate(a) = func.imp.clone() else {
                            self.set_error(format!(
                                "function {}() is not supported yet",
                                func.name
                            ));
                            break 'run Abort::Error(ErrorCode::ERROR);
                        };
                        let target = if p3 != 0 { p3 } else { p1 } as usize;
                        let mut acc = std::mem::take(&mut self.mem[p1 as usize]);
                        let mut out = Mem::null();
                        let mut ctx = FuncContext {
                            out: &mut out,
                            acc: Some(&mut acc),
                            func: &func,
                            enc,
                            limit: limit_length,
                            is_error: 0,
                            skip_flag: false,
                            coll: None,
                            i_op: 0,
                            aux: None,
                            db: Some(&*db),
                            current_time: Some(&mut self.i_current_time),
                            pure: None,
                        };
                        if p3 != 0 {
                            // sqlite3VdbeMemAggValue
                            a.value(&mut ctx);
                        } else {
                            // sqlite3VdbeMemFinalize (which leaves no state
                            // for the release of the register to finish)
                            if let Some(MemObject::Agg(h)) =
                                ctx.acc.as_deref_mut().and_then(|m| m.obj.as_deref_mut())
                            {
                                h.func = None;
                            }
                            a.finalize(&mut ctx);
                        }
                        let is_error = ctx.is_error;
                        if p3 != 0 {
                            self.mem[p1 as usize] = acc;
                        }
                        self.mem[target] = out;
                        if is_error != 0 {
                            let msg = self.mem[target]
                                .value_text(Encoding::Utf8)
                                .unwrap_or_default()
                                .to_vec();
                            self.set_error(msg);
                            break 'run Abort::Error(ErrorCode(is_error));
                        }
                        self.mem[target].change_encoding(enc);
                    }

                    // ---- Trigger sub-programs and foreign keys ----
                    op::PROGRAM => {
                        let Some(sp) = (match &self.ops[pc].p4 {
                            P4::SubProgram(s) => s.get(),
                            _ => None,
                        }) else {
                            break 'run Abort::Error(ErrorCode::INTERNAL);
                        };
                        // With P5, a trigger already running does not fire
                        // again (recursive triggers are off).
                        if p5 != 0 && self.frames.iter().any(|f| f.token == sp.token) {
                            pc = next;
                            continue;
                        }
                        if self.frames.len() >= db.limit(limit::TRIGGER_DEPTH) as usize {
                            self.set_error("triggers nested too deep");
                            break 'run Abort::Error(ErrorCode::ERROR);
                        }
                        let (n_csr, n_op) = (sp.n_csr(), sp.ops().len());
                        let n_mem = (sp.n_mem() + n_csr + i32::from(n_csr == 0)) as usize;
                        let child = take_frame_registers(&mut self.mem[p3 as usize], n_mem);
                        let frame = Frame {
                            ops: std::mem::replace(&mut self.ops, sp.ops().to_vec()),
                            mem: std::mem::replace(&mut self.mem, child),
                            cursors: std::mem::replace(
                                &mut self.cursors,
                                (0..n_csr).map(|_| None).collect(),
                            ),
                            pc,
                            token: sp.token,
                            last_rowid: db.last_rowid,
                            n_change: self.n_change,
                            n_db_change: db.n_change,
                            once: vec![0; n_op.div_ceil(8)],
                            aux_data: std::mem::take(&mut self.aux_data),
                        };
                        self.n_change = 0;
                        self.frames.push(frame);
                        check_for_interrupt!('run);
                        pc = 0;
                        continue;
                    }
                    op::PARAM => {
                        let f = self.frames.last().expect("OP_Param runs in a sub-program");
                        let v = f.mem[(p1 + f.ops[f.pc].p1) as usize].clone();
                        self.mem[p2 as usize] = v;
                    }
                    op::FK_COUNTER => {
                        if p1 != 0 {
                            db.n_deferred_cons += i64::from(p2);
                        } else if db.flags & cflags::DEFER_FKS != 0 {
                            db.n_deferred_imm_cons += i64::from(p2);
                        } else {
                            self.n_fk_constraint += i64::from(p2);
                        }
                    }
                    op::FK_IF_ZERO => {
                        let zero = if p1 != 0 {
                            db.n_deferred_cons == 0 && db.n_deferred_imm_cons == 0
                        } else {
                            self.n_fk_constraint == 0 && db.n_deferred_imm_cons == 0
                        };
                        if zero {
                            next = to_p2;
                        }
                    }

                    // ---- The sorter ----
                    op::SORTER_OPEN => {
                        self.free_cursor(p1 as usize, db);
                        let ki = match &self.ops[pc].p4 {
                            P4::KeyInfo(k) => k.clone(),
                            _ => break 'run Abort::Error(ErrorCode::INTERNAL),
                        };
                        let page_size = db.dbs[0].bt.as_ref().map_or(4096, Btree::page_size);
                        let cfg = SorterConfig {
                            page_size,
                            cache_size: db.dbs[0].cache_size,
                            pma_pages: db.sorter_pma_pages.unwrap_or_else(super::sort::pmasz),
                            temp_in_memory: false,
                        };
                        let sorter = Sorter::new(db.vfs.clone(), ki.clone(), p3 as u16, cfg);
                        let slot = match self.sorters.iter().position(Option::is_none) {
                            Some(k) => k,
                            None => {
                                self.sorters.push(None);
                                self.sorters.len() - 1
                            }
                        };
                        self.sorters[slot] = Some(sorter);
                        let mut c = VdbeCursor::pooled(
                            &mut self.cursor_pool,
                            CurKind::Sorter(slot),
                            p2 as usize,
                        );
                        c.key_info = Some(ki);
                        self.cursors[p1 as usize] = Some(c);
                    }
                    op::SORTER_INSERT => {
                        self.mem[p2 as usize].expand_blob();
                        let c = self.cursors[p1 as usize].as_ref().expect("cursor");
                        let CurKind::Sorter(k) = c.kind else {
                            break 'run Abort::Error(ErrorCode::INTERNAL);
                        };
                        tri!('run, self.sorters[k].as_mut().expect("open").write(&self.mem[p2 as usize].z));
                    }
                    op::SORTER_NEXT => {
                        let c = self.cursors[p1 as usize].as_mut().expect("cursor");
                        let CurKind::Sorter(k) = c.kind else {
                            break 'run Abort::Error(ErrorCode::INTERNAL);
                        };
                        let done = tri!('run, self.sorters[k].as_mut().expect("open").advance());
                        c.cache_status = CACHE_STALE;
                        if done {
                            c.null_row = true;
                        } else {
                            c.null_row = false;
                            let n = p5 as usize;
                            if n < self.counters.len() {
                                self.counters[n] = self.counters[n].wrapping_add(1);
                            }
                            next = to_p2;
                        }
                        check_for_interrupt!('run);
                    }
                    op::SORTER_DATA => {
                        let c = self.cursors[p1 as usize].as_ref().expect("cursor");
                        let CurKind::Sorter(k) = c.kind else {
                            break 'run Abort::Error(ErrorCode::INTERNAL);
                        };
                        let m = Mem::from_blob(self.sorters[k].as_ref().expect("open").rowkey());
                        let enc = self.mem[p2 as usize].enc;
                        self.mem[p2 as usize] = m;
                        self.mem[p2 as usize].enc = enc;
                        if let Some(pc3) = self.cursors[p3 as usize].as_mut() {
                            pc3.cache_status = CACHE_STALE;
                        }
                    }
                    op::SORTER_COMPARE => {
                        let c = self.cursors[p1 as usize].as_ref().expect("cursor");
                        let CurKind::Sorter(k) = c.kind else {
                            break 'run Abort::Error(ErrorCode::INTERNAL);
                        };
                        let n_key_col = match self.ops[pc].p4 {
                            P4::Int32(n) => n as u16,
                            _ => 0,
                        };
                        let res = self.sorters[k]
                            .as_mut()
                            .expect("open")
                            .compare(&self.mem[p3 as usize].z, n_key_col);
                        if res != 0 {
                            next = to_p2;
                        }
                    }

                    // ---- RowSets ----
                    op::ROW_SET_ADD => {
                        let v = self.mem[p2 as usize].i;
                        rowset_of(&mut self.mem[p1 as usize]).insert(v);
                    }
                    op::ROW_SET_READ => {
                        let m = &mut self.mem[p1 as usize];
                        let val = match m.obj.as_deref_mut() {
                            Some(MemObject::RowSet(r)) if m.flags & mf::BLOB != 0 => r.next_rowid(),
                            _ => None,
                        };
                        match val {
                            None => {
                                m.set_null();
                                next = to_p2;
                            }
                            Some(v) => self.mem[p3 as usize].set_int(v),
                        }
                        check_for_interrupt!('run);
                    }
                    op::ROW_SET_TEST => {
                        let i_set = match self.ops[pc].p4 {
                            P4::Int32(n) => n,
                            _ => 0,
                        };
                        let v = self.mem[p3 as usize].i;
                        let r = rowset_of(&mut self.mem[p1 as usize]);
                        if i_set != 0 && r.test(i_set, v) {
                            next = to_p2;
                        } else if i_set >= 0 {
                            r.insert(v);
                        }
                    }
                    op::FK_CHECK => {
                        let rc = self.check_fk_immediate();
                        if rc != ErrorCode::OK {
                            break 'run Abort::Error(rc);
                        }
                    }
                    op::FILTER_ADD | op::FILTER => {
                        let n_key = match self.ops[pc].p4 {
                            P4::Int32(n) => n.max(0) as usize,
                            _ => 0,
                        };
                        let mut h = filter_hash(&self.mem[p3 as usize..p3 as usize + n_key]);
                        let f = &mut self.mem[p1 as usize];
                        let bits = (f.z.len() * 8) as u64;
                        h %= bits;
                        let (byte, bit) = ((h / 8) as usize, 1u8 << (h & 7));
                        if opcode == op::FILTER_ADD {
                            f.z[byte] |= bit;
                        } else if f.z[byte] & bit == 0 {
                            self.counters[STMTSTATUS_FILTER_HIT] =
                                self.counters[STMTSTATUS_FILTER_HIT].wrapping_add(1);
                            next = to_p2;
                        } else {
                            self.counters[STMTSTATUS_FILTER_MISS] =
                                self.counters[STMTSTATUS_FILTER_MISS].wrapping_add(1);
                        }
                    }
                    op::VACUUM => {
                        let mut out = if p2 != 0 {
                            Some(self.mem[p2 as usize].clone())
                        } else {
                            None
                        };
                        if let Err((rc, msg)) =
                            crate::sql::vacuum::run_vacuum(db, p1 as usize, out.as_mut())
                        {
                            self.set_error(msg);
                            break 'run Abort::Error(rc);
                        }
                    }
                    op::CHECKPOINT => {
                        // sqlite3Checkpoint: database P1, or all (SQLITE_MAX_DB).
                        let i_db = if p1 == 12 {
                            crate::hooks::MAX_DB
                        } else {
                            p1 as usize
                        };
                        let (r, n_log, n_ckpt) = db.checkpoint(i_db, p2);
                        let mut res = [0i64, i64::from(n_log), i64::from(n_ckpt)];
                        match r {
                            Err(ErrorCode::BUSY) => res[0] = 1,
                            r => tri!('run, r),
                        }
                        for (k, v) in res.iter().enumerate() {
                            self.mem[p3 as usize + k].set_int(*v);
                        }
                    }
                    op::JOURNAL_MODE => {
                        use crate::pager::journal_mode as jm;
                        let auto_commit = db.auto_commit;
                        let n_read = db.n_vdbe_read;
                        let bt = db.dbs[p1 as usize].bt.as_mut().expect("open");
                        let pager = bt.pager_mut();
                        let e_old = i32::from(pager.journal_mode());
                        let mut e_new = if p3 == jm::QUERY { e_old } else { p3 };
                        if !pager.ok_to_change_journal_mode() {
                            e_new = e_old;
                        }
                        let wal = i32::from(jm::WAL);
                        let no_name = pager.is_memdb() || pager.filename().path.is_empty();
                        if e_new == wal && (no_name || !pager.wal_supported()) {
                            e_new = e_old;
                        }
                        let mut rc = Ok(());
                        if e_new != e_old && (e_old == wal || e_new == wal) {
                            if !auto_commit || n_read > 1 {
                                self.set_error(format!(
                                    "cannot change {} wal mode from within a transaction",
                                    if e_new == wal { "into" } else { "out of" }
                                ));
                                break 'run Abort::Error(ErrorCode::ERROR);
                            }
                            if e_old == wal {
                                rc = pager.close_wal();
                                if rc.is_ok() {
                                    pager.set_journal_mode(e_new);
                                }
                            } else if e_old == i32::from(jm::MEMORY) {
                                pager.set_journal_mode(i32::from(jm::OFF));
                            }
                            if rc.is_ok() {
                                rc = bt.set_version(if e_new == wal { 2 } else { 1 });
                            }
                        }
                        let bt = db.dbs[p1 as usize].bt.as_mut().expect("open");
                        if rc.is_err() {
                            e_new = e_old;
                        }
                        let e_new = bt.pager_mut().set_journal_mode(e_new);
                        let name = crate::sql::pragma::journal_mode_name(e_new).unwrap_or("");
                        self.mem[p2 as usize].set_str(name.as_bytes(), Some(Encoding::Utf8));
                        self.mem[p2 as usize].change_encoding(enc);
                        tri!('run, rc);
                    }
                    op::PARSE_SCHEMA => {
                        let w = match &self.ops[pc].p4 {
                            P4::Str(z) => Some(z.clone()),
                            _ => None,
                        };
                        let r =
                            crate::sql::prepare::parse_schema(db, p1 as usize, w.as_deref(), p5);
                        if w.is_none() {
                            self.expired = 0;
                        }
                        if let Err((rc, msg)) = r {
                            db.reset_all_schemas();
                            if let Some(m) = msg {
                                self.set_error(m);
                            }
                            break 'run Abort::Error(rc);
                        }
                    }
                    op::DROP_TABLE | op::DROP_INDEX | op::DROP_TRIGGER => {
                        let name = match &self.ops[pc].p4 {
                            P4::Str(z) => z.clone(),
                            _ => Vec::new(),
                        };
                        let i_db = p1 as usize;
                        match opcode {
                            op::DROP_TABLE => {
                                crate::sql::build::unlink_and_delete_table(db, i_db, &name)
                            }
                            op::DROP_INDEX => {
                                crate::sql::build::unlink_and_delete_index(db, i_db, &name)
                            }
                            _ => crate::sql::build::unlink_and_delete_trigger(db, i_db, &name),
                        }
                    }
                    op::LOAD_ANALYSIS => {
                        if let Err((rc, msg)) = crate::sql::prepare::load_analysis(db, p1 as usize)
                        {
                            self.set_error(msg);
                            break 'run Abort::Error(rc);
                        }
                    }
                    op::SQL_EXEC => {
                        let sql = match &self.ops[pc].p4 {
                            P4::Str(z) => z.clone(),
                            _ => Vec::new(),
                        };
                        let saved_limit = db.n_analysis_limit;
                        let saved_trace = db.m_trace;
                        let saved_auth = if p1 & 0x0001 != 0 {
                            db.auth_cb.take()
                        } else {
                            None
                        };
                        if p1 & 0x0001 != 0 {
                            db.m_trace = 0;
                        }
                        if p1 & 0x0002 != 0 {
                            db.n_analysis_limit = p2;
                        }
                        db.n_sql_exec += 1;
                        let r = db.exec(&sql, None);
                        db.n_sql_exec -= 1;
                        db.m_trace = saved_trace;
                        if p1 & 0x0001 != 0 {
                            db.auth_cb = saved_auth;
                        }
                        db.n_analysis_limit = saved_limit;
                        if let Err((rc, msg)) = r {
                            self.set_error(msg);
                            break 'run Abort::Error(rc);
                        }
                    }
                    op::TYPE_CHECK => {
                        let P4::Table(t) = &self.ops[pc].p4 else {
                            break 'run Abort::Error(ErrorCode::INTERNAL);
                        };
                        let t = t.clone();
                        let enc = db.enc;
                        let (mut i, n_col) = if p3 < 2 {
                            (0, t.cols.len())
                        } else {
                            ((p3 - 2) as usize, (p3 - 1) as usize)
                        };
                        let mut r = p1 as usize;
                        let mut bad = None;
                        while i < n_col {
                            let c = &t.cols[i];
                            if c.col_flags & GENERATED != 0 && p3 < 2 {
                                if c.col_flags & VIRTUAL_COL != 0 {
                                    i += 1;
                                    continue;
                                }
                                if p3 != 0 {
                                    r += 1;
                                    i += 1;
                                    continue;
                                }
                            }
                            let m = &mut self.mem[r];
                            m.apply_affinity(c.affinity, enc);
                            if m.flags & mf::NULL == 0 {
                                let ok = match c.e_ctype {
                                    2 => m.flags & mf::BLOB != 0,
                                    3 | 4 => m.flags & mf::INT != 0,
                                    6 => m.flags & mf::STR != 0,
                                    5 => {
                                        if m.flags & mf::INT != 0 {
                                            if (-140_737_488_355_328..=140_737_488_355_327)
                                                .contains(&m.i)
                                            {
                                                m.flags = (m.flags & !mf::INT) | mf::INT_REAL;
                                            } else {
                                                m.r = m.i as f64;
                                                m.flags = (m.flags & !mf::INT) | mf::REAL;
                                            }
                                            true
                                        } else {
                                            m.flags & (mf::REAL | mf::INT_REAL) != 0
                                        }
                                    }
                                    _ => true,
                                };
                                if !ok {
                                    bad = Some((r, i));
                                    break;
                                }
                            }
                            r += 1;
                            i += 1;
                        }
                        if let Some((r, i)) = bad {
                            const TYPES: [&str; 5] = ["INT", "REAL", "TEXT", "BLOB", "NULL"];
                            let tn = TYPES[(self.mem[r].value_type() - 1) as usize];
                            let c = &t.cols[i];
                            let msg = format!(
                                "cannot store {} value in {} column {}.{}",
                                tn,
                                String::from_utf8_lossy(
                                    crate::sql::schema::STD_TYPE[usize::from(c.e_ctype) - 1]
                                ),
                                t.name,
                                String::from_utf8_lossy(&c.name)
                            );
                            self.set_error(msg);
                            break 'run Abort::Error(ErrorCode::CONSTRAINT_DATATYPE);
                        }
                    }
                    op::I_FIND_KEY => {
                        let P4::Index(ix) = &self.ops[pc].p4 else {
                            break 'run Abort::Error(ErrorCode::INTERNAL);
                        };
                        let (mask, n) = (ix.expr_mask, ix.n_column);
                        let c = self.cursors[p1 as usize].as_mut().expect("cursor");
                        let (src, bc) = c.bt_cursor().expect("a b-tree cursor");
                        let bt = btree(&mut db.dbs, &mut self.ephemerals, src);
                        let vals = key_values(
                            &mut self.key_scratch,
                            &self.mem[p3 as usize..p3 as usize + n as usize],
                        );
                        let r = UnpackedRecord::from_mems(
                            c.key_info.clone().expect("an index cursor"),
                            vals,
                            n,
                            0,
                        );
                        match find_index_key(bt, bc, mask, &r, true) {
                            Ok(0) => c.null_row = false,
                            _ => next = to_p2,
                        }
                    }
                    op::NOOP | op::EXPLAIN | op::ABORTABLE | op::CURSOR_HINT => {}

                    // ---- Virtual tables ----
                    op::V_BEGIN => {
                        let vt = match &self.ops[pc].p4 {
                            P4::Vtab(v) => Some(v.clone()),
                            _ => None,
                        };
                        if let Err(e) = crate::sql::vtab::begin(db, vt.as_ref()) {
                            break 'run self.vtab_abort(e);
                        }
                    }
                    op::V_CREATE => {
                        let name = self.mem[p2 as usize]
                            .value_text(Encoding::Utf8)
                            .map(<[u8]>::to_vec);
                        if let Some(name) = name {
                            if let Err((rc, msg)) =
                                crate::sql::vtab::call_create(db, p1 as usize, &name)
                            {
                                self.set_error(msg);
                                break 'run Abort::Error(rc);
                            }
                        }
                    }
                    op::V_DESTROY => {
                        let name = match &self.ops[pc].p4 {
                            P4::Str(z) => z.clone(),
                            _ => Vec::new(),
                        };
                        db.n_v_destroy += 1;
                        let r = crate::sql::vtab::call_destroy(db, p1 as usize, &name);
                        db.n_v_destroy -= 1;
                        if let Err(e) = r {
                            break 'run self.vtab_abort(e);
                        }
                    }
                    op::V_INIT_IN => {
                        // The values are read here, all at once (C reads
                        // them as xFilter asks; the index is not changed
                        // meanwhile).
                        let c = self.cursors[p1 as usize].as_mut().expect("cursor");
                        let (src, bc) = c.bt_cursor().expect("a b-tree cursor");
                        let bt = btree(&mut db.dbs, &mut self.ephemerals, src);
                        let mut records = Vec::new();
                        let mut empty = tri!('run, bt.first(bc));
                        while !empty {
                            let sz = bt.payload_size(bc);
                            records.push(tri!('run, bt.payload_zero_offset(bc, sz)));
                            empty = match bt.next(bc) {
                                Ok(()) => false,
                                Err(ErrorCode::DONE) => true,
                                Err(e) => break 'run Abort::Error(e),
                            };
                        }
                        let l = crate::vtab::ValueList { records, enc };
                        self.mem[p2 as usize].set_pointer(std::sync::Arc::new(l), "ValueList");
                    }
                    op::V_OPEN => {
                        let vt = match &self.ops[pc].p4 {
                            P4::Vtab(v) => v.clone(),
                            _ => break 'run Abort::Error(ErrorCode::LOCKED),
                        };
                        if let Err(e) = self.op_vopen(p1 as usize, &vt) {
                            break 'run self.vtab_abort(e);
                        }
                    }
                    op::V_FILTER => {
                        let idx_str = match &self.ops[pc].p4 {
                            P4::Str(z) => Some(z.clone()),
                            _ => None,
                        };
                        match self.op_vfilter(db, p1 as usize, p3 as usize, idx_str.as_deref()) {
                            Err(e) => break 'run self.vtab_abort(e),
                            Ok(true) => next = to_p2,
                            Ok(false) => {}
                        }
                    }
                    op::V_COLUMN => {
                        let nochng = p5 & OPFLAG_NOCHNG != 0;
                        if let Err(e) =
                            self.op_vcolumn(db, p1 as usize, p2, p3 as usize, nochng, limit_length)
                        {
                            break 'run self.vtab_abort(e);
                        }
                    }
                    op::V_NEXT => match self.op_vnext(db, p1 as usize) {
                        Err(e) => break 'run self.vtab_abort(e),
                        Ok(true) => {
                            next = to_p2;
                            check_for_interrupt!('run);
                        }
                        Ok(false) => {
                            check_for_interrupt!('run);
                        }
                    },
                    op::V_UPDATE => {
                        let vt = match &self.ops[pc].p4 {
                            P4::Vtab(v) => v.clone(),
                            _ => break 'run Abort::Error(ErrorCode::LOCKED),
                        };
                        let r = self.op_vupdate(db, &vt, p3 as usize, p2 as usize, p5 as u8);
                        // (A transaction its SQL ended reaches the table now.)
                        crate::sql::vtab::run_deferred_finalisers(db);
                        match r {
                            Ok(rowid) => {
                                if p1 != 0 {
                                    db.last_rowid = rowid;
                                }
                                self.n_change += 1;
                            }
                            Err(e) => {
                                if e.code.0 & 0xff == ErrorCode::CONSTRAINT.0 && vt.b_constraint {
                                    if p5 as u8 == oe::IGNORE {
                                        // (Ignored.)
                                    } else {
                                        self.error_action = if p5 as u8 == oe::REPLACE {
                                            oe::ABORT
                                        } else {
                                            p5 as u8
                                        };
                                        break 'run self.vtab_abort(e);
                                    }
                                } else {
                                    self.n_change += 1;
                                    break 'run self.vtab_abort(e);
                                }
                            }
                        }
                    }
                    op::V_RENAME => {
                        let vt = match &self.ops[pc].p4 {
                            P4::Vtab(v) => v.clone(),
                            _ => break 'run Abort::Error(ErrorCode::LOCKED),
                        };
                        let is_legacy = db.flags & crate::connection::flags::LEGACY_ALTER;
                        db.flags |= crate::connection::flags::LEGACY_ALTER;
                        self.mem[p1 as usize].change_encoding(Encoding::Utf8);
                        let name = self.mem[p1 as usize]
                            .value_text(Encoding::Utf8)
                            .unwrap_or_default()
                            .to_vec();
                        let r = vt.lock().and_then(|mut v| v.rename(db, &name));
                        if is_legacy == 0 {
                            db.flags &= !crate::connection::flags::LEGACY_ALTER;
                        }
                        self.expired = 0;
                        if let Err(e) = r {
                            break 'run self.vtab_abort(e);
                        }
                    }
                    op::V_CHECK => {
                        self.mem[p2 as usize].set_null();
                        let (vt, tname) = match &self.ops[pc].p4 {
                            P4::Table(t) => {
                                let tn = t.name.clone().into_bytes();
                                let vt = db.dbs[p1 as usize].schema.vtabs.find(&tn).cloned();
                                (vt, tn)
                            }
                            _ => (None, Vec::new()),
                        };
                        if let Some(vt) = vt {
                            let schema = db.dbs[p1 as usize].name.clone().into_bytes();
                            let r = vt.lock().map(|mut v| v.integrity(db, &schema, &tname, p3));
                            match r {
                                Err(e) => break 'run self.vtab_abort(e),
                                Ok(None) | Ok(Some(Ok(None))) => {}
                                Ok(Some(Ok(Some(z)))) => {
                                    self.mem[p2 as usize] = super::vtab::text_mem(Some(z));
                                }
                                Ok(Some(Err(e))) => break 'run self.vtab_abort(e),
                            }
                        }
                    }
                    _ => {
                        self.set_error(format!(
                            "opcode {} is not supported yet",
                            super::opcodes::opcode_name(opcode)
                        ));
                        break 'run Abort::Error(ErrorCode::INTERNAL);
                    }
                }
                pc = next;
            }
        };

        // abort_due_to_error, then vdbe_return: the progress handler runs
        // once more there (also after an error), and if it asks to stop the
        // statement goes back through abort_due_to_error as interrupted.
        let mut abort = abort;
        loop {
            let ret = self.abort_due_to_error(db, abort, pc, reset_schema_on_fault);
            let mut fired = false;
            while n_vm_step >= n_progress_limit && db.progress_cb.is_some() {
                n_progress_limit = n_progress_limit.saturating_add(u64::from(db.n_progress_ops));
                if db.call_progress() {
                    n_progress_limit = u64::MAX;
                    fired = true;
                    break;
                }
            }
            if fired {
                abort = Abort::Interrupt;
                continue;
            }
            self.counters[STMTSTATUS_VM_STEP] =
                self.counters[STMTSTATUS_VM_STEP].wrapping_add(n_vm_step as u32);
            return ret;
        }
    }

    /// `abort_due_to_error` (nothing for a plain `vdbe_return`): the code
    /// the statement returns.
    /// `sqlite3VdbeLogAbort`: log why the statement stops, where, and its
    /// SQL (with the trigger it is in, if any).
    fn log_abort(&self, rc: ErrorCode, pc: usize) {
        if !crate::log::is_enabled() {
            return;
        }
        let prefix: Vec<u8> = if self.frames.is_empty() {
            Vec::new()
        } else {
            match self.ops.first().map(|o| &o.p4) {
                Some(P4::Str(z)) if z.len() >= 3 => crate::printf::snprintf(
                    100,
                    b"/* %s */ ",
                    &[crate::printf::Arg::Str(Some(cut_nul(&z[3..])))],
                ),
                _ => b"/* unknown trigger */ ".to_vec(),
            }
        };
        crate::log::logf(
            rc,
            b"statement aborts at %d: %s; [%s%s]",
            &[
                crate::printf::Arg::Int(pc as i64),
                crate::printf::Arg::Str(self.err_msg.as_deref()),
                crate::printf::Arg::Str(Some(&prefix)),
                crate::printf::Arg::Str(self.sql.as_deref()),
            ],
        );
    }

    fn abort_due_to_error(
        &mut self,
        db: &mut Connection,
        abort: Abort,
        pc: usize,
        reset_schema_on_fault: i32,
    ) -> ErrorCode {
        let rc = match abort {
            Abort::Error(ErrorCode::IOERR_CORRUPTFS) => ErrorCode::CORRUPT,
            Abort::Error(rc) => rc,
            Abort::Return(rc) => return rc,
            Abort::TooBig => {
                self.set_error("string or blob too big");
                ErrorCode::TOOBIG
            }
            Abort::NoMem => {
                self.set_error("out of memory");
                ErrorCode::NOMEM
            }
            Abort::Interrupt => ErrorCode::INTERRUPT,
        };
        if self.err_msg.is_none() {
            self.set_error(rc.errstr());
        }
        self.rc = rc;
        self.pc = pc as i32;
        db.system_error(rc);
        self.log_abort(rc, pc);
        if self.state == State::Run {
            self.halt(db);
        }
        if rc == ErrorCode::CORRUPT && !db.auto_commit {
            db.flags |= crate::connection::flags::CORRUPT_RD_ONLY;
        }
        if reset_schema_on_fault > 0 {
            db.reset_one_schema((reset_schema_on_fault - 1) as usize);
        }
        ErrorCode::ERROR
    }
}

/// The collating sequence of the `OP_CollSeq` just before `pc`, if any
/// (`sqlite3GetFuncCollSeq`).
fn coll_before(ops: &[super::program::Op], pc: usize) -> Option<Arc<super::mem::CollSeq>> {
    if pc == 0 || ops[pc - 1].opcode != op::COLL_SEQ {
        return None;
    }
    match &ops[pc - 1].p4 {
        P4::CollSeq(c) => Some(c.clone()),
        _ => None,
    }
}

/// The `RowSet` in register `m`, made empty first if the register holds
/// something else (`sqlite3VdbeMemSetRowSet`).
fn rowset_of(m: &mut Mem) -> &mut crate::rowset::RowSet {
    let is_rowset =
        m.flags & mf::BLOB != 0 && matches!(m.obj.as_deref(), Some(MemObject::RowSet(_)));
    if !is_rowset {
        *m = Mem::null();
        m.flags = mf::BLOB | mf::DYN;
        m.obj = Some(Box::new(MemObject::RowSet(crate::rowset::RowSet::new())));
    }
    match m.obj.as_deref_mut() {
        Some(MemObject::RowSet(r)) => r,
        _ => unreachable!("set above"),
    }
}

/// A string operand up to its first NUL (C's P4 strings end there).
fn cut_nul(z: &[u8]) -> &[u8] {
    match z.iter().position(|&b| b == 0) {
        Some(n) => &z[..n],
        None => z,
    }
}

/// `OP_String`: register P2 gets the first `n` bytes of the P4 string
/// (a blob instead if register P3 holds P5).
fn string_op(mem: &mut [Mem], o: &super::program::Op, n: usize, enc: crate::utf::Encoding) {
    let z = match &o.p4 {
        P4::Str(z) => &z[..n.min(z.len())],
        _ => &[][..],
    };
    let as_blob = o.p3 > 0 && mem[o.p3 as usize].i == i64::from(o.p5);
    let out = &mut mem[o.p2 as usize];
    out.z = z.to_vec();
    out.enc = enc;
    out.flags = if as_blob {
        mf::BLOB | mf::STATIC | mf::TERM
    } else {
        mf::STR | mf::STATIC | mf::TERM
    };
}

/// One operand of `OP_Concat`: its bytes, as text in `enc` for a number
/// (the register keeps its numeric type) and with a zero-blob expanded in
/// the register.
fn concat_operand(m: &mut Mem, enc: crate::utf::Encoding) -> Vec<u8> {
    if m.flags & (mf::STR | mf::BLOB) == 0 {
        let mut t = m.clone();
        t.stringify(enc, false);
        t.z
    } else {
        if m.flags & mf::ZERO != 0 {
            m.expand_blob();
        }
        m.z.clone()
    }
}

/// `OP_Add` ... `OP_Remainder`: r[P3] = r[P2] op r[P1].
fn arith(mem: &mut [Mem], opcode: u8, p1: i32, p2: i32, p3: i32) {
    let (f1, f2) = (mem[p1 as usize].flags, mem[p2 as usize].flags);
    let int_math = |a: i64, b: i64| -> Option<Option<i64>> {
        // Some(Some(v)): integer result; Some(None): NULL; None: use reals.
        match opcode {
            op::ADD => add_int64(b, a).map(Some),
            op::SUBTRACT => sub_int64(b, a).map(Some),
            op::MULTIPLY => mul_int64(b, a).map(Some),
            op::DIVIDE => {
                if a == 0 {
                    Some(None)
                } else if a == -1 && b == i64::MIN {
                    None
                } else {
                    Some(Some(b / a))
                }
            }
            _ => {
                if a == 0 {
                    Some(None)
                } else {
                    let a = if a == -1 { 1 } else { a };
                    Some(Some(b % a))
                }
            }
        }
    };
    let result: Option<Result<i64, f64>>; // None: NULL
    let mut try_int = None;
    if f1 & f2 & mf::INT != 0 {
        try_int = Some((mem[p1 as usize].i, mem[p2 as usize].i));
    } else if (f1 | f2) & mf::NULL != 0 {
        mem[p3 as usize].set_null();
        return;
    } else {
        let t1 = mem[p1 as usize].numeric_type();
        let t2 = mem[p2 as usize].numeric_type();
        if t1 & t2 & mf::INT != 0 {
            try_int = Some((mem[p1 as usize].i, mem[p2 as usize].i));
        }
    }
    let int_res = try_int.and_then(|(a, b)| int_math(a, b));
    if let Some(r) = int_res {
        result = r.map(Ok);
    } else {
        // fp_math
        let ra = mem[p1 as usize].real_value();
        let mut rb = mem[p2 as usize].real_value();
        let mut is_null = false;
        match opcode {
            op::ADD => rb += ra,
            op::SUBTRACT => rb -= ra,
            op::MULTIPLY => rb *= ra,
            op::DIVIDE => {
                if ra == 0.0 {
                    is_null = true;
                } else {
                    rb /= ra;
                }
            }
            _ => {
                let ia = mem[p1 as usize].int_value();
                let ib = mem[p2 as usize].int_value();
                if ia == 0 {
                    is_null = true;
                } else {
                    let ia = if ia == -1 { 1 } else { ia };
                    rb = (ib % ia) as f64;
                }
            }
        }
        result = if is_null || rb.is_nan() {
            None
        } else {
            Some(Err(rb))
        };
    }
    let out = &mut mem[p3 as usize];
    match result {
        None => out.set_null(),
        Some(Ok(i)) => {
            out.i = i;
            out.set_type_flag(mf::INT);
        }
        Some(Err(r)) => {
            out.r = r;
            out.set_type_flag(mf::REAL);
        }
    }
}

/// `OP_BitAnd`, `OP_BitOr`, `OP_ShiftLeft`, `OP_ShiftRight`: `a op b`.
fn bit_op(opcode: u8, mut a: i64, mut b: i64) -> i64 {
    let mut op = opcode;
    if op == op::BIT_AND {
        return a & b;
    }
    if op == op::BIT_OR {
        return a | b;
    }
    if b == 0 {
        return a;
    }
    if b < 0 {
        op = if op == op::SHIFT_LEFT {
            op::SHIFT_RIGHT
        } else {
            op::SHIFT_LEFT
        };
        b = if b > -64 { -b } else { 64 };
    }
    if b >= 64 {
        a = if a >= 0 || op == op::SHIFT_LEFT {
            0
        } else {
            -1
        };
    } else {
        let mut u = a as u64;
        if op == op::SHIFT_LEFT {
            u <<= b;
        } else {
            u >>= b;
            if a < 0 {
                u |= u64::MAX << (64 - b);
            }
        }
        a = u as i64;
    }
    a
}

/// `sqlite3VdbeIdxKeyCompare`: compare the index entry under the cursor
/// with `r`.
fn idx_key_compare(
    bt: &mut Btree,
    c: crate::btree::CursorId,
    r: &mut UnpackedRecord,
) -> crate::error::Result<i32> {
    let n = bt.payload_size(c);
    if n == 0 || n > 0x7fff_ffff {
        return Err(ErrorCode::CORRUPT);
    }
    // In place when the entry is all on the page (C's
    // sqlite3VdbeMemFromBtreeZeroOffset points into the page then).
    let local = bt.payload_fetch(c);
    if n as usize <= local.len() {
        return Ok(r.compare_with_skip(&local[..n as usize], false));
    }
    let buf = bt.payload_zero_offset(c, n)?;
    Ok(r.compare_with_skip(&buf, false))
}

/// Two different b-trees at once (for `OP_RowCell`).
fn two_btrees<'a>(
    dbs: &'a mut [crate::connection::Db],
    eph: &'a mut [Option<EphBtree>],
    a: BtSrc,
    b: BtSrc,
) -> (&'a mut Btree, &'a mut Btree) {
    fn db_pair(dbs: &mut [crate::connection::Db], i: usize, j: usize) -> (&mut Btree, &mut Btree) {
        if i < j {
            let (x, y) = dbs.split_at_mut(j);
            (
                x[i].bt.as_mut().expect("open"),
                y[0].bt.as_mut().expect("open"),
            )
        } else {
            let (x, y) = dbs.split_at_mut(i);
            (
                y[0].bt.as_mut().expect("open"),
                x[j].bt.as_mut().expect("open"),
            )
        }
    }
    fn eph_pair(eph: &mut [Option<EphBtree>], i: usize, j: usize) -> (&mut Btree, &mut Btree) {
        if i < j {
            let (x, y) = eph.split_at_mut(j);
            (
                &mut x[i].as_mut().expect("open").bt,
                &mut y[0].as_mut().expect("open").bt,
            )
        } else {
            let (x, y) = eph.split_at_mut(i);
            (
                &mut y[0].as_mut().expect("open").bt,
                &mut x[j].as_mut().expect("open").bt,
            )
        }
    }
    match (a, b) {
        (BtSrc::Db(i), BtSrc::Db(j)) => db_pair(dbs, i, j),
        (BtSrc::Eph(i), BtSrc::Eph(j)) => eph_pair(eph, i, j),
        (BtSrc::Db(i), BtSrc::Eph(j)) => (
            dbs[i].bt.as_mut().expect("open"),
            &mut eph[j].as_mut().expect("open").bt,
        ),
        (BtSrc::Eph(i), BtSrc::Db(j)) => (
            &mut eph[i].as_mut().expect("open").bt,
            dbs[j].bt.as_mut().expect("open"),
        ),
    }
}

/// `filterHash`: the Bloom-filter hash of some registers.  (C copies bytes
/// into an integer in the machine's byte order; so does this.)
fn filter_hash(regs: &[Mem]) -> u64 {
    let word = |z: &[u8]| {
        let mut b = [0u8; 8];
        b[..z.len().min(8)].copy_from_slice(&z[..z.len().min(8)]);
        u64::from_ne_bytes(b)
    };
    let mut h: u64 = 0;
    for p in regs {
        if p.flags & (mf::INT | mf::INT_REAL) != 0 {
            h = h.wrapping_add(p.i as u64);
        } else if p.flags & mf::REAL != 0 {
            h = h.wrapping_add(p.int_value() as u64);
        } else if p.flags & mf::STR != 0 {
            let n = p.z.len();
            h = h.wrapping_add(n as u64);
            if n >= 8 {
                h = h.wrapping_add(word(&p.z[..8]));
                h = h.wrapping_add(word(&p.z[n - 8..]));
            } else {
                h = h.wrapping_add(word(&p.z));
            }
        } else if p.flags & mf::BLOB != 0 {
            let n = p.z.len();
            if n > 0 {
                h = h.wrapping_add(word(&p.z));
            }
            h = h.wrapping_add(n as u64);
            if p.flags & mf::ZERO != 0 {
                h = h.wrapping_add(p.n_zero as u64);
            }
        }
    }
    h
}

/// `sqlite3VdbeFindIndexKey`: called when the key `p` should be in the
/// index of cursor `bc` but `index_moveto` did not find it exactly.  An
/// indexed expression may have stored a floating-point value slightly
/// different from the one computed now, so search near the cursor (then,
/// unless `b_integrity`, the whole index) for an entry equal in every
/// field outside `mask` — or, with `b_integrity`, one whose masked fields
/// differ by at most 2 ULPs.  Returns 0 with the cursor on the entry when
/// one is found, non-zero otherwise.
fn find_index_key(
    bt: &mut Btree,
    bc: btree_c::CursorId,
    mask: u64,
    p: &UnpackedRecord,
    b_integrity: bool,
) -> Result<i32, ErrorCode> {
    const RANGE: i32 = 10;
    if mask == 0 {
        return Ok(1);
    }
    let mut rc = Ok(());
    let mut ii = 0;
    while !bt.eof(bc) && ii < RANGE {
        rc = bt.previous(bc);
        ii += 1;
    }
    let mut n_step = RANGE * 2;
    let mut res = 1;
    if rc == Err(ErrorCode::DONE) {
        if bt.first(bc)? {
            return Ok(1);
        }
        n_step = -1;
    } else {
        rc?;
    }
    while bt.cursor_is_valid(bc) {
        let mut i = 0;
        while i < n_step || n_step < 0 {
            res = matching_index_key(bt, bc, b_integrity, mask, p)?;
            if res == 0 {
                break;
            }
            match bt.next(bc) {
                Ok(()) => {}
                Err(e) if e == ErrorCode::DONE => break,
                Err(e) => return Err(e),
            }
            i += 1;
        }
        if n_step < 0 || res == 0 || b_integrity {
            break;
        }
        n_step = -1;
        if bt.first(bc)? {
            break;
        }
    }
    Ok(res)
}

/// `vdbeIsMatchingIndexKey`: compare the entry under cursor `bc` with
/// `p`, skipping the fields of `mask` (see [`find_index_key`]).
fn matching_index_key(
    bt: &mut Btree,
    bc: btree_c::CursorId,
    b_int: bool,
    mask: u64,
    p: &UnpackedRecord,
) -> Result<i32, ErrorCode> {
    use super::record::{serial_get, serial_type_len};
    use crate::util::varint::get_varint32;
    let n_rec = bt.payload_size(bc);
    if n_rec > 0x7fff_ffff {
        return Err(ErrorCode::CORRUPT);
    }
    let mut a = vec![0u8; n_rec as usize + 5];
    bt.payload(bc, 0, &mut a[..n_rec as usize])?;
    let (sz_hdr, mut idx_hdr) = get_varint32(&a);
    if sz_hdr > 98307 {
        return Err(ErrorCode::CORRUPT);
    }
    let (sz_hdr, mut idx_rec) = (sz_hdr as usize, sz_hdr as usize);
    let ki = &p.key_info;
    let mut res = 0;
    for ii in 0..usize::from(ki.n_all_field) {
        if idx_hdr >= sz_hdr {
            return Err(ErrorCode::CORRUPT);
        }
        let (t, n) = get_varint32(&a[idx_hdr..]);
        idx_hdr += n;
        let n_serial = serial_type_len(t) as usize;
        if idx_rec + n_serial > n_rec as usize {
            return Err(ErrorCode::CORRUPT);
        }
        let m = serial_get(&a, idx_rec, t, ki.enc);
        let Some(pm) = p.mem.get(ii) else { break };
        let skip = ii < 64 && mask & (1u64 << ii) != 0 && {
            !b_int
                || (pm.flags & mf::REAL != 0
                    && m.flags & mf::REAL != 0
                    && pm.r.to_bits().abs_diff(m.r.to_bits()) <= 2)
        };
        if !skip {
            res = mem_compare(&m, pm, ki.coll.get(ii).and_then(|c| c.as_deref()));
            if res != 0 {
                break;
            }
        }
        idx_rec += n_serial;
    }
    Ok(res)
}

/// Copy register `from` into register `to`, reusing `to`'s buffer.
fn copy_register(mem: &mut [Mem], from: usize, to: usize) {
    use std::cmp::Ordering;
    match from.cmp(&to) {
        Ordering::Equal => {}
        Ordering::Less => {
            let (lo, hi) = mem.split_at_mut(to);
            hi[0].clone_from(&lo[from]);
        }
        Ordering::Greater => {
            let (lo, hi) = mem.split_at_mut(from);
            lo[to].clone_from(&hi[0]);
        }
    }
}

/// The registers `src` as the values of a search key: copies into the
/// VM's scratch array (taken from `scratch`; give it back when done),
/// reusing its buffers.
fn key_values(scratch: &mut Vec<Mem>, src: &[Mem]) -> Vec<Mem> {
    let mut v = std::mem::take(scratch);
    v.truncate(src.len());
    for (d, s) in v.iter_mut().zip(src) {
        d.clone_from(s);
    }
    let k = v.len();
    v.extend_from_slice(&src[k..]);
    v
}
