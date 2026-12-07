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

use super::mem::{aff, flags as mf, mem_compare, Mem};
use super::opcodes::op;
use super::program::{State, Vdbe, P4};
use super::record::{make_record, KEYINFO_ORDER_BIGNULL, KEYINFO_ORDER_DESC};
use crate::connection::{limit, Connection};
use crate::error::ErrorCode;
use crate::util::num::{add_int64, mul_int64, sub_int64};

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
/// `SQLITE_STMTSTATUS_VM_STEP`
pub const STMTSTATUS_VM_STEP: usize = 4;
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

    /// `sqlite3VdbeHalt`, as far as programs without cursors or
    /// transactions need it (step 3b adds the rest).
    pub fn halt(&mut self, db: &mut Connection) {
        if self.state != State::Run {
            return;
        }
        let _ = db;
        self.state = State::Halt;
    }

    /// `sqlite3VdbeReset` (the part that does not report to the
    /// connection): halt, keep the error, and rewind.
    pub fn reset(&mut self, db: &mut Connection) {
        self.halt(db);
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
            self.state = State::Run;
            self.pc = 0;
        }
        db.n_vdbe_exec += 1;
        let rc = self.exec(db);
        db.n_vdbe_exec -= 1;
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
        let mut pc = self.pc.max(0) as usize;
        self.rc = ErrorCode::OK;
        self.result_row = None;

        let abort: Abort = 'run: {
            if db.interrupt.is_interrupted() {
                break 'run Abort::Interrupt;
            }
            loop {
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
                        if db.interrupt.is_interrupted() {
                            break 'run Abort::Interrupt;
                        }
                    }
                    op::GOSUB => {
                        mem[p1 as usize].set_int(pc as i64);
                        next = to_p2;
                        if db.interrupt.is_interrupted() {
                            break 'run Abort::Interrupt;
                        }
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
                        // (Trigger frames: step 3c.)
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
                        }
                        self.pc = pc as i32;
                        self.halt(db);
                        let rc = if self.rc != ErrorCode::OK {
                            ErrorCode::ERROR
                        } else {
                            ErrorCode::DONE
                        };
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
                            let mut v = mem[p1 as usize + k].clone();
                            if v.flags & mf::SUBTYPE != 0 && p5 & 0x0002 != 0 {
                                v.flags &= !mf::SUBTYPE;
                            }
                            mem[p2 as usize + k] = v;
                        }
                    }
                    op::S_COPY => {
                        let v = mem[p1 as usize].clone();
                        mem[p2 as usize] = v;
                    }
                    op::INT_COPY => {
                        let v = mem[p1 as usize].i;
                        mem[p2 as usize].set_int(v);
                    }
                    op::RESULT_ROW => {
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
                    op::ONCE => {
                        // (Trigger frames keep their own flags: step 3c.)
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
                            P4::Str(z) => Some(cut_nul(z).to_vec()),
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
                        let mut fields: Vec<Mem> = mem[start..start + n].to_vec();
                        let rec =
                            match make_record(&mut fields, None, self.min_write_file_format, enc) {
                                Ok(r) => r,
                                Err(_) => break 'run Abort::TooBig,
                            };
                        if rec.z.len() as i64 + i64::from(rec.n_zero) > limit_length {
                            break 'run Abort::TooBig;
                        }
                        // Fields that were real-valued integers stay so.
                        for (k, f) in fields.into_iter().enumerate() {
                            mem[start + k] = f;
                        }
                        mem[p3 as usize] = rec;
                    }
                    op::MEM_MAX => {
                        // (The outermost frame's register: step 3c.)
                        mem[p1 as usize].integerify();
                        mem[p2 as usize].integerify();
                        if mem[p1 as usize].i < mem[p2 as usize].i {
                            mem[p1 as usize].i = mem[p2 as usize].i;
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
                        // (Statement tracing comes with the connection's trace
                        // hooks in Phase 7.)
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
                    op::NOOP | op::EXPLAIN | op::ABORTABLE | op::CURSOR_HINT => {}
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

        // abort_due_to_error
        let rc = match abort {
            Abort::Error(rc) => rc,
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
        if self.state == State::Run {
            self.halt(db);
        }
        self.counters[STMTSTATUS_VM_STEP] =
            self.counters[STMTSTATUS_VM_STEP].wrapping_add(n_vm_step as u32);
        ErrorCode::ERROR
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
