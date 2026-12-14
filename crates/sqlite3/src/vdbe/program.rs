//! VDBE programs: building them, patching them, and listing them for
//! `EXPLAIN` (the program half of `vdbeaux.c`).
//!
//! A [`Vdbe`] here is a program under construction, as C's `Vdbe` is in
//! `VDBE_INIT_STATE`.  It also holds the few pieces of C's `Parse` that the
//! functions in `vdbeaux.c` manage: the label table and the
//! `EXPLAIN QUERY PLAN` parent.  The code generator (Phase 6) owns one.
//!
//! [`P4`] is C's tagged `p4` union.  Strings are byte strings (an `OP_Blob`
//! operand is binary), and C's three string kinds (static, dynamic and the
//! transient copies `sqlite3VdbeChangeP4` makes) are one variant here.
//!
//! The listing follows a build with `SQLITE_ENABLE_EXPLAIN_COMMENTS`, as
//! the `sqlite3` command-line shell is built: comments are recorded and the
//! eighth `EXPLAIN` column is filled in.  [`Vdbe::comments`] switches this
//! off to get the plain library's behaviour (no comments, and
//! `sqlite3VdbeNoopComment` adds nothing).

use std::sync::Arc;

use super::mem::{flags as mf, CollSeq, Mem, MAX_LENGTH};
use super::opcodes::{
    op, opcode_name, opcode_property, opcode_synopsis, MX_JUMP_OPCODE, OPFLG_JUMP,
};
use super::record::{KeyInfo, KEYINFO_ORDER_BIGNULL, KEYINFO_ORDER_DESC};
use crate::error::ErrorCode;
use crate::printf::{snprintf, Arg, StrAccum};

/// `P4_*`: the C codes of the P4 kinds, as [`P4::type_code`] reports them.
pub mod p4type {
    #![allow(missing_docs)]
    pub const NOTUSED: i8 = 0;
    pub const STATIC: i8 = -1;
    pub const COLLSEQ: i8 = -2;
    pub const INT32: i8 = -3;
    pub const SUBPROGRAM: i8 = -4;
    pub const TABLE: i8 = -5;
    pub const INDEX: i8 = -6;
    pub const DYNAMIC: i8 = -7;
    pub const FUNCDEF: i8 = -8;
    pub const KEYINFO: i8 = -9;
    pub const EXPR: i8 = -10;
    pub const MEM: i8 = -11;
    pub const VTAB: i8 = -12;
    pub const INTARRAY: i8 = -13;
    pub const FUNCCTX: i8 = -14;
    pub const TABLEREF: i8 = -15;
    pub const SUBRTNSIG: i8 = -16;
}

/// `NC_SelfRef`: the calling contexts in which a function may not refer to
/// the row it is computed for (`sqlite3VdbeAddFunctionCall` copies them to
/// P5).
pub const NC_SELF_REF: i32 = 0x2e;

/// `OPFLAG_TYPEOFARG`: an `OP_Column` whose result only feeds `typeof()`.
pub const OPFLAG_TYPEOFARG: u16 = 0x80;

/// An SQL function (`FuncDef`): its name, argument count, flags and
/// implementation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FuncDef {
    /// `zName`
    pub name: String,
    /// `nArg`: the number of arguments, -1 for any.
    pub n_arg: i16,
    /// `funcFlags`: `SQLITE_FUNC_*` bits.
    pub func_flags: u32,
    /// What the function does (`xSFunc`, `xFinalize`, ...).
    pub imp: super::func::FuncImpl,
}

/// The fixed part of a function call (`P4_FUNCCTX`, C's `sqlite3_context`
/// as `sqlite3VdbeAddFunctionCall` prepares it).
#[derive(Debug, Clone)]
pub struct FuncCtx {
    /// `pFunc`
    pub func: Arc<FuncDef>,
    /// `argc`
    pub argc: i32,
    /// `iOp`: the address of the call.
    pub i_op: i32,
}

/// `SubrtnSig`: the signature of a subroutine that computes the right-hand
/// side of an `IN` operator, so that equal ones can share it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubrtnSig {
    /// `selId`: the SELECT on the right-hand side.
    pub sel_id: i32,
    /// `bComplete`: fully coded and reusable.
    pub complete: bool,
    /// `zAff`: the affinity of the `IN` expression.
    pub aff: String,
    /// `iTable`: the ephemeral table the subroutine fills.
    pub i_table: i32,
    /// `iAddr`: the subroutine's entry address.
    pub i_addr: i32,
    /// `regReturn`: the return-address register.
    pub reg_return: i32,
}

/// A table or index as an instruction refers to it (`P4_TABLE`,
/// `P4_INDEX`): the parts of C's `Table` and `Index` the VDBE reads.  The
/// schema objects themselves come with the code generator in Phase 6.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SchemaObject {
    /// `zName`
    pub name: String,
    /// `HasRowid(pTab)` (tables).
    pub has_rowid: bool,
    /// The columns, for `OP_TypeCheck` (`pTab->aCol`): empty elsewhere.
    pub cols: Vec<SchemaColumn>,
    /// Indexes: `nColumn`.
    pub n_column: u16,
    /// Indexes: the bit of each of the first 64 key columns that is an
    /// expression or a VIRTUAL generated column, the fields
    /// `sqlite3VdbeFindIndexKey` may overlook.
    pub expr_mask: u64,
}

/// What `OP_TypeCheck` reads of a column of a STRICT table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchemaColumn {
    /// `zCnName`
    pub name: Vec<u8>,
    /// `affinity`
    pub affinity: u8,
    /// `eCType`: `COLTYPE_*`.
    pub e_ctype: u8,
    /// `colFlags`
    pub col_flags: u16,
}

/// A trigger program (`SubProgram`), run by `OP_Program`.
///
/// A trigger that changes its own table (or a table whose triggers change
/// it back) calls its own program: C makes the `SubProgram` before coding
/// its body, which may refer to it.  So the body is set once after the
/// program is made, the statement owns its programs
/// ([`Vdbe::link_sub_program`], C's `pProgram` list) and `P4_SUBPROGRAM`
/// operands refer to them weakly ([`SubRef`]), which leaves no reference
/// cycles.
#[derive(Debug)]
pub struct SubProgram {
    /// `token`: identifies the trigger, for recursive-trigger checks.
    pub token: usize,
    body: std::sync::OnceLock<SubBody>,
}

/// The body of a [`SubProgram`].
#[derive(Debug)]
pub struct SubBody {
    /// `aOp`
    pub ops: Vec<Op>,
    /// `nMem`: registers the program needs.
    pub n_mem: i32,
    /// `nCsr`: cursors the program needs.
    pub n_csr: i32,
}

impl SubProgram {
    /// A program whose body is set later with [`set_body`](Self::set_body).
    pub fn new(token: usize) -> SubProgram {
        SubProgram {
            token,
            body: std::sync::OnceLock::new(),
        }
    }

    /// A program with its body.
    pub fn with_body(ops: Vec<Op>, n_mem: i32, n_csr: i32, token: usize) -> SubProgram {
        let p = SubProgram::new(token);
        p.set_body(ops, n_mem, n_csr);
        p
    }

    /// Set the body (once; later calls are ignored).
    pub fn set_body(&self, ops: Vec<Op>, n_mem: i32, n_csr: i32) {
        let _ = self.body.set(SubBody { ops, n_mem, n_csr });
    }

    /// `aOp` (empty until the body is set).
    pub fn ops(&self) -> &[Op] {
        self.body.get().map_or(&[], |b| b.ops.as_slice())
    }

    /// `nMem`
    pub fn n_mem(&self) -> i32 {
        self.body.get().map_or(0, |b| b.n_mem)
    }

    /// `nCsr`
    pub fn n_csr(&self) -> i32 {
        self.body.get().map_or(0, |b| b.n_csr)
    }
}

/// A `P4_SUBPROGRAM` operand: a weak reference to a program the statement
/// owns.
#[derive(Debug, Clone)]
pub struct SubRef(std::sync::Weak<SubProgram>);

impl SubRef {
    /// A reference to `p`.
    pub fn new(p: &Arc<SubProgram>) -> SubRef {
        SubRef(Arc::downgrade(p))
    }

    /// The program, while its statement holds it.
    pub fn get(&self) -> Option<Arc<SubProgram>> {
        self.0.upgrade()
    }
}

/// The fourth operand of an instruction (C's `p4` union and `p4type`).
#[derive(Debug, Clone, Default)]
pub enum P4 {
    /// `P4_NOTUSED`
    #[default]
    NotUsed,
    /// `P4_INT32`
    Int32(i32),
    /// `P4_STATIC`, `P4_DYNAMIC` and transient strings (copied).
    Str(Vec<u8>),
    /// `P4_COLLSEQ`
    CollSeq(Arc<CollSeq>),
    /// `P4_FUNCDEF`
    FuncDef(Arc<FuncDef>),
    /// `P4_FUNCCTX`
    FuncCtx(Box<FuncCtx>),
    /// `P4_KEYINFO`
    KeyInfo(Arc<KeyInfo>),
    /// `P4_MEM`
    Mem(Box<Mem>),
    /// `P4_INTARRAY`: the elements (C keeps the count in element 0).
    IntArray(Vec<u32>),
    /// `P4_SUBPROGRAM`
    SubProgram(SubRef),
    /// `P4_SUBRTNSIG`
    SubrtnSig(Box<SubrtnSig>),
    /// `P4_TABLE`
    Table(Arc<SchemaObject>),
    /// `P4_INDEX`
    Index(Arc<SchemaObject>),
    /// `P4_VTAB`
    Vtab(Arc<crate::vtab::VTable>),
}

impl P4 {
    /// The `P4_*` code of this kind (strings report `P4_DYNAMIC`).
    pub fn type_code(&self) -> i8 {
        match self {
            P4::NotUsed => p4type::NOTUSED,
            P4::Int32(_) => p4type::INT32,
            P4::Str(_) => p4type::DYNAMIC,
            P4::CollSeq(_) => p4type::COLLSEQ,
            P4::FuncDef(_) => p4type::FUNCDEF,
            P4::FuncCtx(_) => p4type::FUNCCTX,
            P4::KeyInfo(_) => p4type::KEYINFO,
            P4::Mem(_) => p4type::MEM,
            P4::IntArray(_) => p4type::INTARRAY,
            P4::SubProgram(_) => p4type::SUBPROGRAM,
            P4::SubrtnSig(_) => p4type::SUBRTNSIG,
            P4::Table(_) => p4type::TABLE,
            P4::Index(_) => p4type::INDEX,
            P4::Vtab(_) => p4type::VTAB,
        }
    }

    /// A string operand as `sqlite3VdbeChangeP4(..., z, n)` makes one for
    /// `n >= 0`: the first `n` bytes, or up to the first NUL if `n` is 0.
    /// C stores a NULL pointer when `z` is NULL, which displays like an
    /// unused operand; that is [`P4::NotUsed`] here.
    pub fn str_n(z: Option<&[u8]>, n: i32) -> P4 {
        match z {
            None => P4::NotUsed,
            Some(z) => {
                let len = if n == 0 {
                    z.iter().position(|&b| b == 0).unwrap_or(z.len()) & 0x3fff_ffff
                } else {
                    (n as usize).min(z.len())
                };
                P4::Str(z[..len].to_vec())
            }
        }
    }

    /// A string operand (all of `z`).
    pub fn str(z: impl Into<Vec<u8>>) -> P4 {
        P4::Str(z.into())
    }

    /// `p4.i` as C reads it for the `@P4` synopsis forms: the integer of a
    /// `P4_INT32` operand, 0 for an unused one.  (C reads the low bits of
    /// the pointer for the other kinds; no opcode with such a synopsis has
    /// one.)
    fn as_i(&self) -> i32 {
        match self {
            P4::Int32(i) => *i,
            _ => 0,
        }
    }
}

/// One instruction (`VdbeOp`).
#[derive(Debug, Clone, Default)]
pub struct Op {
    /// `opcode`: one of [`op`].
    pub opcode: u8,
    /// `p1`
    pub p1: i32,
    /// `p2`: often a jump target (a negative label until resolved).
    pub p2: i32,
    /// `p3`
    pub p3: i32,
    /// `p4`
    pub p4: P4,
    /// `p5`
    pub p5: u16,
    /// `zComment`
    pub comment: Option<Vec<u8>>,
}

impl Op {
    fn new(opcode: u8, p1: i32, p2: i32, p3: i32) -> Op {
        Op {
            opcode,
            p1,
            p2,
            p3,
            ..Op::default()
        }
    }
}

/// One entry of an `sqlite3VdbeAddOpList` template (`VdbeOpList`).
#[derive(Debug, Clone, Copy)]
pub struct OpTemplate {
    /// `opcode`
    pub opcode: u8,
    /// `p1`
    pub p1: i8,
    /// `p2`: for jumps, an address relative to the start of the list.
    pub p2: i8,
    /// `p3`
    pub p3: i8,
}

/// One value for [`Vdbe::multi_load`].
#[derive(Debug, Clone, Copy)]
pub enum Load<'a> {
    /// `'s'`: a string, or NULL.
    S(Option<&'a str>),
    /// `'i'`: an integer.
    I(i32),
}

/// A program under construction (C's `Vdbe` in `VDBE_INIT_STATE`, plus the
/// label table and `EXPLAIN QUERY PLAN` parent from `Parse`).
#[derive(Debug)]
pub struct Vdbe {
    /// `aOp`
    pub ops: Vec<Op>,
    /// `Parse.nLabel`: minus the number of labels made.
    n_label: i32,
    /// `Parse.aLabel`: the address each resolved label stands for (-1 for
    /// one not resolved).
    labels: Vec<i32>,
    /// Progress checks owed by [`Vdbe::resolve_label`] (C's
    /// `resizeResolveLabel` calls `sqlite3ProgressCheck` each time the
    /// label table passes another 100), paid by the parse.
    pub progress_due: u32,
    /// `Parse.addrExplain`: the current `EXPLAIN QUERY PLAN` parent.
    pub addr_explain: i32,
    /// `Parse.explain`: 2 for `EXPLAIN QUERY PLAN`, which is when
    /// [`Vdbe::explain`] adds `OP_Explain` instructions.
    pub explain: u8,
    /// `Parse.mayAbort`: the program may abort with a constraint error.
    pub may_abort: bool,
    /// `SQLITE_ENABLE_EXPLAIN_COMMENTS`: record comments (default on).
    pub comments: bool,
    /// Add `OP_Explain` instructions to every program, as C's
    /// `SQLITE_DEBUG` builds do (default off: only `EXPLAIN QUERY PLAN`).
    pub explain_always: bool,
    /// `readOnly`: set by [`Vdbe::resolve_p2_values`].
    pub read_only: bool,
    /// `bIsReader`: set by [`Vdbe::resolve_p2_values`].
    pub is_reader: bool,
    /// `btreeMask`: the attached databases the program uses.
    pub btree_mask: u32,

    // ---- Running (vdbeaux.c, vdbe.c) ----
    /// `eVdbeState`
    pub state: State,
    /// `pc`: the next instruction (-1 before the first step).
    pub pc: i32,
    /// `rc`: the result of the last step.
    pub rc: ErrorCode,
    /// `aMem`: the registers (`nMem` of them).
    pub mem: Vec<Mem>,
    /// `aVar`: the bound parameters.
    pub vars: Vec<Mem>,
    /// `nCursor`
    pub n_cursor: i32,
    /// `zErrMsg`
    pub err_msg: Option<Vec<u8>>,
    /// `pResultRow`: the first register and the number of columns of the
    /// row `OP_ResultRow` made available.
    pub result_row: Option<(usize, usize)>,
    /// Registers copied as a search key (C points `UnpackedRecord.aMem`
    /// at the registers); kept between uses for their buffers.
    pub key_scratch: Vec<super::mem::Mem>,
    /// The header arrays of closed cursors, for new ones
    /// ([`VdbeCursor::pooled`](super::cursor::VdbeCursor::pooled)).
    pub cursor_pool: Vec<(Vec<u32>, Vec<u32>)>,
    /// `nChange`: rows changed by this statement.
    pub n_change: i64,
    /// `errorAction`: `OE_*` for an error.
    pub error_action: u8,
    /// `minWriteFileFormat`
    pub min_write_file_format: u8,
    /// `startTime`: when the run began (milliseconds, Julian), while a
    /// profile callback is set.
    pub start_time: i64,
    /// `cacheCtr`: changes whenever cursors may have moved.
    pub cache_ctr: u32,
    /// `iStatement`: the statement-transaction level, 0 for none.
    pub i_statement: i32,
    /// `nFkConstraint`: immediate foreign-key violations.
    pub n_fk_constraint: i64,
    /// `aCounter`: `SQLITE_STMTSTATUS_*` counters.
    pub counters: [u32; 9],
    /// `Vdbe.explain`: 1 while running as `EXPLAIN`, 2 as
    /// `EXPLAIN QUERY PLAN`.
    pub list_mode: u8,
    /// `nResColumn`
    pub n_res_column: u16,
    /// `usesStmtJournal`
    pub uses_stmt_journal: bool,
    /// `expired`: 1 to re-prepare, 2 to re-prepare after the run.
    pub expired: u8,
    /// `apCsr`: the cursors.
    pub cursors: Vec<Option<super::cursor::VdbeCursor>>,
    /// The ephemeral b-trees of `OP_OpenEphemeral` (C keeps each in its
    /// cursor, shared with `OP_OpenDup` copies).
    pub ephemerals: Vec<Option<super::cursor::EphBtree>>,
    /// The sorters of sorter cursors (`CurKind::Sorter`).
    pub sorters: Vec<Option<super::sort::Sorter>>,
    /// The cursors of virtual-table cursors (`CurKind::Vtab`).
    pub vcursors: Vec<Option<super::vtab::VCursor>>,
    /// `pProgram`: the trigger programs the statement owns.
    pub programs: Vec<Arc<SubProgram>>,
    /// `pAuxData`: function aux data of the running frame.
    pub aux_data: Vec<super::func::AuxData>,
    /// `iCurrentTime`: the time the date functions see as "now" during one
    /// `sqlite3_step` (0 until one asks).
    pub i_current_time: i64,
    /// `pFrame` (innermost last): the running trigger sub-programs.
    pub frames: Vec<super::frame::Frame>,
    /// `changeCntOn`: count changes into `sqlite3_changes()`.
    pub change_cnt_on: bool,
    /// `nStmtDefCons`: deferred constraints when the statement
    /// transaction began.
    pub n_stmt_def_cons: i64,
    /// `nStmtDefImmCons`
    pub n_stmt_def_imm_cons: i64,

    // ---- The statement interface (vdbeapi.c) ----
    /// `zSql`: the SQL text, kept for `sqlite3_sql` and re-preparing.
    pub sql: Option<Vec<u8>>,
    /// `prepFlags`: `SQLITE_PREPARE_*`.
    pub prep_flags: u8,
    /// `expmask`: parameters whose new values expire the statement (the
    /// query planner looked at them).  Bit 31 stands for parameters 32 on.
    pub expmask: u32,
    /// `smimask`: of those, the ones that matter only when the value moves
    /// into or out of the integers 0 and 1.
    pub smimask: u32,
    /// `aColName`: `COLNAME_N` names for each of `n_res_alloc` columns
    /// (all names, then all declared types, ...), in UTF-8.
    pub col_names: Vec<Option<Vec<u8>>>,
    /// `nResAlloc`: the columns `col_names` was sized for.
    pub n_res_alloc: u16,
    /// `pVList`: the names of named parameters, with their numbers.
    pub var_names: Vec<(i32, Vec<u8>)>,
    /// The connection's expiry count this statement last saw (see
    /// `Connection::expire_gen`).
    pub expire_seen: u64,
    /// `haveEqpOps`: the program has `OP_Explain` instructions.
    pub have_eqp_ops: bool,
    /// The listing of a running `EXPLAIN` (C keeps its place in `pc` and
    /// its trigger programs in register 9).
    pub lister: Option<Lister>,
}

/// `VDBE_*_STATE`: where a statement is in its life.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// `VDBE_INIT_STATE`: being built.
    Init,
    /// `VDBE_READY_STATE`: ready to run.
    Ready,
    /// `VDBE_RUN_STATE`: running.
    Run,
    /// `VDBE_HALT_STATE`: finished, not yet reset.
    Halt,
}

impl Default for Vdbe {
    fn default() -> Self {
        Vdbe::new()
    }
}

impl Vdbe {
    /// `sqlite3VdbeCreate`: an empty program that starts with `OP_Init`.
    pub fn new() -> Vdbe {
        let mut v = Vdbe {
            ops: Vec::new(),
            n_label: 0,
            labels: Vec::new(),
            progress_due: 0,
            addr_explain: 0,
            explain: 0,
            may_abort: false,
            comments: true,
            explain_always: false,
            read_only: false,
            is_reader: false,
            btree_mask: 0,
            state: State::Init,
            pc: -1,
            rc: ErrorCode::OK,
            mem: Vec::new(),
            vars: Vec::new(),
            n_cursor: 0,
            err_msg: None,
            result_row: None,
            key_scratch: Vec::new(),
            cursor_pool: Vec::new(),
            n_change: 0,
            error_action: 0,
            min_write_file_format: 255,
            start_time: 0,
            cache_ctr: 1,
            i_statement: 0,
            n_fk_constraint: 0,
            counters: [0; 9],
            list_mode: 0,
            n_res_column: 0,
            uses_stmt_journal: false,
            expired: 0,
            cursors: Vec::new(),
            ephemerals: Vec::new(),
            sorters: Vec::new(),
            vcursors: Vec::new(),
            frames: Vec::new(),
            aux_data: Vec::new(),
            i_current_time: 0,
            programs: Vec::new(),
            change_cnt_on: false,
            n_stmt_def_cons: 0,
            n_stmt_def_imm_cons: 0,
            sql: None,
            prep_flags: 0,
            expmask: 0,
            smimask: 0,
            col_names: Vec::new(),
            n_res_alloc: 0,
            var_names: Vec::new(),
            expire_seen: 0,
            have_eqp_ops: false,
            lister: None,
        };
        v.add_op2(op::INIT, 0, 1);
        v
    }

    /// `sqlite3VdbeCurrentAddr`: the address the next instruction gets.
    pub fn current_addr(&self) -> i32 {
        self.ops.len() as i32
    }

    /// `sqlite3VdbeAddOp0`
    pub fn add_op0(&mut self, opcode: u8) -> i32 {
        self.add_op3(opcode, 0, 0, 0)
    }

    /// `sqlite3VdbeAddOp1`
    pub fn add_op1(&mut self, opcode: u8, p1: i32) -> i32 {
        self.add_op3(opcode, p1, 0, 0)
    }

    /// `sqlite3VdbeAddOp2`
    pub fn add_op2(&mut self, opcode: u8, p1: i32, p2: i32) -> i32 {
        self.add_op3(opcode, p1, p2, 0)
    }

    /// `sqlite3VdbeAddOp3`: append an instruction; returns its address.
    pub fn add_op3(&mut self, opcode: u8, p1: i32, p2: i32, p3: i32) -> i32 {
        let i = self.current_addr();
        self.ops.push(Op::new(opcode, p1, p2, p3));
        i
    }

    /// `sqlite3VdbeAddOp4Int`
    pub fn add_op4_int(&mut self, opcode: u8, p1: i32, p2: i32, p3: i32, p4: i32) -> i32 {
        let i = self.add_op3(opcode, p1, p2, p3);
        self.ops[i as usize].p4 = P4::Int32(p4);
        i
    }

    /// `sqlite3VdbeLinkSubProgram`: the statement takes ownership of a
    /// trigger program its instructions refer to.
    pub fn link_sub_program(&mut self, p: Arc<SubProgram>) {
        if !self.programs.iter().any(|q| Arc::ptr_eq(q, &p)) {
            self.programs.push(p);
        }
    }

    /// `sqlite3VdbeAddOp4`: append an instruction with a P4 operand.
    pub fn add_op4(&mut self, opcode: u8, p1: i32, p2: i32, p3: i32, p4: P4) -> i32 {
        let i = self.add_op3(opcode, p1, p2, p3);
        self.change_p4(i, p4);
        i
    }

    /// `sqlite3VdbeAddInt64`: load a 64-bit integer into `dest`.
    pub fn add_int64(&mut self, dest: i32, val: i64) -> i32 {
        self.add_op3(op::INT64, val as i32, dest, (val >> 32) as i32)
    }

    /// `sqlite3VdbeAddDouble`: load a real into `dest`.
    pub fn add_double(&mut self, dest: i32, val: f64) -> i32 {
        let b = val.to_bits() as i64;
        self.add_op3(op::REAL, b as i32, dest, (b >> 32) as i32)
    }

    /// `sqlite3VdbeGoto`
    pub fn goto(&mut self, dest: i32) -> i32 {
        self.add_op3(op::GOTO, 0, dest, 0)
    }

    /// `sqlite3VdbeLoadString`
    pub fn load_string(&mut self, dest: i32, z: impl AsRef<[u8]>) -> i32 {
        self.add_op4(op::STRING8, 0, dest, 0, P4::str(z.as_ref()))
    }

    /// `sqlite3VdbeMultiLoad`: load the values into consecutive registers
    /// from `dest`, then (if `result_row`; C's type string not ending in
    /// `X`) return them as a row.
    pub fn multi_load(&mut self, dest: i32, values: &[Load<'_>], result_row: bool) {
        for (i, v) in values.iter().enumerate() {
            let r = dest + i as i32;
            match *v {
                Load::S(z) => {
                    let opc = if z.is_none() { op::NULL } else { op::STRING8 };
                    self.add_op4(opc, 0, r, 0, P4::str_n(z.map(str::as_bytes), 0));
                }
                Load::I(n) => {
                    self.add_op2(op::INTEGER, n, r);
                }
            }
        }
        if result_row {
            self.add_op2(op::RESULT_ROW, dest, values.len() as i32);
        }
    }

    /// `sqlite3VdbeAddFunctionCall`: an `OP_Function` (or `OP_PureFunc`
    /// when `call_ctx` is not 0) calling `func` with `n_arg` arguments from
    /// register `p2`, result in `p3`.
    pub fn add_function_call(
        &mut self,
        p1: i32,
        p2: i32,
        p3: i32,
        n_arg: i32,
        func: Arc<FuncDef>,
        call_ctx: i32,
    ) -> i32 {
        let ctx = FuncCtx {
            func,
            argc: n_arg,
            i_op: self.current_addr(),
        };
        let opc = if call_ctx != 0 {
            op::PURE_FUNC
        } else {
            op::FUNCTION
        };
        let addr = self.add_op4(opc, p1, p2, p3, P4::FuncCtx(Box::new(ctx)));
        self.change_p5((call_ctx & NC_SELF_REF) as u16);
        self.may_abort = true;
        addr
    }

    /// `sqlite3VdbeExplainParent`: the address of the current
    /// `EXPLAIN QUERY PLAN` parent's parent (0 for none).
    pub fn explain_parent(&self) -> i32 {
        if self.addr_explain == 0 {
            return 0;
        }
        self.ops[self.addr_explain as usize].p2
    }

    /// `sqlite3VdbeExplain`: under `EXPLAIN QUERY PLAN`, add an
    /// `OP_Explain` with `msg`, and with `push` make it the parent of the
    /// following ones.  Returns its address, or 0 if none was added.
    pub fn explain(&mut self, push: bool, msg: impl Into<Vec<u8>>) -> i32 {
        if self.explain != 2 && !self.explain_always {
            return 0;
        }
        let i_this = self.current_addr();
        let addr = self.add_op4(
            op::EXPLAIN,
            i_this,
            self.addr_explain,
            0,
            P4::Str(msg.into()),
        );
        if push {
            self.addr_explain = i_this;
        }
        addr
    }

    /// `sqlite3VdbeExplainPop`: back to the parent's parent.
    pub fn explain_pop(&mut self) {
        self.addr_explain = self.explain_parent();
    }

    /// `sqlite3VdbeUsesBtree`: the program uses attached database `i`.
    pub fn uses_btree(&mut self, i: usize) {
        self.btree_mask |= 1u32 << i;
    }

    /// `sqlite3VdbeAddParseSchemaOp`: reparse the schema of database
    /// `i_db` (the entries matching `where_` if given); marks all `n_db`
    /// databases as used.
    pub fn add_parse_schema_op(&mut self, i_db: i32, where_: Option<&[u8]>, p5: u16, n_db: usize) {
        self.add_op4(op::PARSE_SCHEMA, i_db, 0, 0, P4::str_n(where_, 0));
        self.change_p5(p5);
        for j in 0..n_db {
            self.uses_btree(j);
        }
        self.may_abort = true;
    }

    /// `sqlite3VdbeEndCoroutine`.  (C also clears the parser's cache of
    /// temporary registers here; the code generator does that.)
    pub fn end_coroutine(&mut self, reg_yield: i32) {
        self.add_op1(op::END_COROUTINE, reg_yield);
    }

    /// `sqlite3VdbeMakeLabel`: a new label, a negative number to use as a
    /// jump target until it is resolved.
    pub fn make_label(&mut self) -> i32 {
        self.n_label -= 1;
        self.n_label
    }

    /// `sqlite3VdbeResolveLabel`: label `x` stands for the address of the
    /// next instruction.
    pub fn resolve_label(&mut self, x: i32) {
        let j = !x as usize;
        if (self.labels.len() as i32) + self.n_label < 0 {
            // resizeResolveLabel
            let n_new = (25 - self.n_label) as usize;
            if n_new >= 100 && n_new / 100 > self.labels.len() / 100 {
                self.progress_due += 1;
            }
            self.labels.resize(n_new, -1);
        }
        self.labels[j] = self.current_addr();
    }

    /// `sqlite3VdbeRunOnlyOnce`
    pub fn run_only_once(&mut self) {
        self.add_op2(op::EXPIRE, 1, 1);
    }

    /// `sqlite3VdbeReusable`: undo [`Vdbe::run_only_once`].
    pub fn reusable(&mut self) {
        if self.ops.iter().skip(1).any(|o| o.opcode == op::EXPIRE) {
            // C changes instruction 1, where the OP_Expire is in practice.
            self.ops[1].opcode = op::NOOP;
        }
    }

    /// `resolveP2Values`: turn labels into addresses (from the end back to
    /// the `OP_Init`), set [`Vdbe::read_only`] and [`Vdbe::is_reader`],
    /// drop the label table, and return the largest argument count of an
    /// `OP_VUpdate` or `OP_VFilter` (at least `max_vtab_args`).  A label
    /// that was never resolved becomes -1 (C reads whatever its table
    /// holds; debug builds also store -1).
    pub fn resolve_p2_values(&mut self, max_vtab_args: i32) -> i32 {
        let mut n_max = max_vtab_args;
        self.read_only = true;
        self.is_reader = false;
        let mut i = self.ops.len();
        while i > 0 {
            i -= 1;
            let opc = self.ops[i].opcode;
            if opc > MX_JUMP_OPCODE {
                continue;
            }
            let mut fix_label = true;
            match opc {
                op::TRANSACTION | op::AUTO_COMMIT | op::SAVEPOINT => {
                    if opc == op::TRANSACTION && self.ops[i].p2 != 0 {
                        self.read_only = false;
                    }
                    self.is_reader = true;
                    fix_label = false;
                }
                op::CHECKPOINT | op::VACUUM | op::JOURNAL_MODE => {
                    self.read_only = false;
                    self.is_reader = true;
                    fix_label = false;
                }
                op::INIT => break,
                op::V_UPDATE => {
                    n_max = n_max.max(self.ops[i].p2);
                    fix_label = false;
                }
                // The OP_Integer before an OP_VFilter holds argc.
                op::V_FILTER if i > 0 => n_max = n_max.max(self.ops[i - 1].p1),
                _ => {}
            }
            if fix_label && self.ops[i].p2 < 0 {
                let j = !self.ops[i].p2 as usize;
                self.ops[i].p2 = self.labels.get(j).copied().unwrap_or(-1);
            }
        }
        self.labels = Vec::new();
        self.n_label = 0;
        n_max
    }

    /// `sqlite3VdbeTakeOpArray`: finish a trigger program; returns its
    /// instructions and the largest virtual-table argument count.
    pub fn take_op_array(&mut self, max_vtab_args: i32) -> (Vec<Op>, i32) {
        let n = self.resolve_p2_values(max_vtab_args);
        (std::mem::take(&mut self.ops), n)
    }

    /// `sqlite3VdbeAddOpList`: append instructions from a template; jump
    /// targets in it are relative to its start.  Returns the address of the
    /// first one.
    pub fn add_op_list(&mut self, list: &[OpTemplate]) -> i32 {
        let base = self.current_addr();
        for t in list {
            let mut p2 = i32::from(t.p2);
            if opcode_property(t.opcode) & OPFLG_JUMP != 0 && t.p2 > 0 {
                p2 += base;
            }
            self.ops
                .push(Op::new(t.opcode, t.p1.into(), p2, t.p3.into()));
        }
        base
    }

    /// `sqlite3VdbeChangeOpcode`
    pub fn change_opcode(&mut self, addr: i32, opcode: u8) {
        self.ops[addr as usize].opcode = opcode;
    }

    /// `sqlite3VdbeChangeP1`
    pub fn change_p1(&mut self, addr: i32, val: i32) {
        self.ops[addr as usize].p1 = val;
    }

    /// `sqlite3VdbeChangeP2`
    pub fn change_p2(&mut self, addr: i32, val: i32) {
        self.ops[addr as usize].p2 = val;
    }

    /// `sqlite3VdbeChangeP3`
    pub fn change_p3(&mut self, addr: i32, val: i32) {
        self.ops[addr as usize].p3 = val;
    }

    /// `sqlite3VdbeChangeP5`: set P5 of the last instruction.
    pub fn change_p5(&mut self, p5: u16) {
        if let Some(o) = self.ops.last_mut() {
            o.p5 = p5;
        }
    }

    /// `sqlite3VdbeTypeofColumn`: if the last instruction is an
    /// `OP_Column` into `dest`, mark it as only feeding `typeof()`.
    pub fn typeof_column(&mut self, dest: i32) {
        if let Some(o) = self.ops.last_mut() {
            if o.p3 == dest && o.opcode == op::COLUMN {
                o.p5 |= OPFLAG_TYPEOFARG;
            }
        }
    }

    /// `sqlite3VdbeJumpHere`: make the jump at `addr` go to the next
    /// instruction.
    pub fn jump_here(&mut self, addr: i32) {
        let n = self.current_addr();
        self.change_p2(addr, n);
    }

    /// `sqlite3VdbeJumpHereOrPopInst`: as [`Vdbe::jump_here`], but if the
    /// jump is the last instruction (an `OP_Once`, `OP_If` or `OP_FkIfZero`
    /// that would jump to the next one), drop it.
    pub fn jump_here_or_pop_inst(&mut self, addr: i32) {
        if addr == self.current_addr() - 1 {
            self.ops.pop();
        } else {
            self.jump_here(addr);
        }
    }

    /// `sqlite3VdbeChangeToNoop`: make instruction `addr` an `OP_Noop`
    /// (dropping its P4).  Returns true (C returns false only when out of
    /// memory).
    pub fn change_to_noop(&mut self, addr: i32) -> bool {
        let o = &mut self.ops[addr as usize];
        o.p4 = P4::NotUsed;
        o.opcode = op::NOOP;
        true
    }

    /// `sqlite3VdbeDeletePriorOpcode`: if the last instruction is `opcode`,
    /// make it an `OP_Noop`.
    pub fn delete_prior_opcode(&mut self, opcode: u8) -> bool {
        match self.ops.last() {
            Some(o) if o.opcode == opcode => {
                let a = self.current_addr() - 1;
                self.change_to_noop(a)
            }
            _ => false,
        }
    }

    /// `sqlite3VdbeChangeP4`: set the P4 operand of instruction `addr` (the
    /// last one if `addr` is negative).
    pub fn change_p4(&mut self, addr: i32, p4: P4) {
        let addr = if addr < 0 {
            self.current_addr() - 1
        } else {
            addr
        };
        self.ops[addr as usize].p4 = p4;
    }

    /// `sqlite3VdbeAppendP4`: set the P4 operand of the last instruction.
    pub fn append_p4(&mut self, p4: P4) {
        if let Some(o) = self.ops.last_mut() {
            o.p4 = p4;
        }
    }

    /// `sqlite3VdbeComment`: comment the last instruction.
    pub fn comment(&mut self, text: impl Into<Vec<u8>>) {
        if !self.comments {
            return;
        }
        if let Some(o) = self.ops.last_mut() {
            o.comment = Some(text.into());
        }
    }

    /// `sqlite3VdbeNoopComment`: an `OP_Noop` carrying a comment.
    pub fn noop_comment(&mut self, text: impl Into<Vec<u8>>) {
        if !self.comments {
            return;
        }
        self.add_op0(op::NOOP);
        self.comment(text);
    }

    /// `sqlite3VdbeGetOp`
    pub fn get_op(&mut self, addr: i32) -> &mut Op {
        &mut self.ops[addr as usize]
    }

    /// `sqlite3VdbeGetLastOp`
    pub fn get_last_op(&mut self) -> &mut Op {
        self.ops
            .last_mut()
            .expect("a program always has an OP_Init")
    }
}

/// `sqlite3VdbeDisplayP4`: the P4 column of `EXPLAIN` (`None` is NULL).
pub fn display_p4(o: &Op) -> Option<Vec<u8>> {
    let mut x = StrAccum::new(MAX_LENGTH);
    let mut z: Option<&[u8]> = None;
    let null_name: &[u8] = b"NULL";
    match &o.p4 {
        P4::KeyInfo(k) => {
            x.appendf(b"k(%d", &[Arg::Int(i64::from(k.n_key_field))]);
            for j in 0..k.n_key_field as usize {
                let coll = k
                    .coll
                    .get(j)
                    .and_then(|c| c.as_ref())
                    .map_or("", |c| c.name.as_str());
                let coll = if coll == "BINARY" { "B" } else { coll };
                let sf = k.sort_flags.get(j).copied().unwrap_or(0);
                x.appendf(
                    b",%s%s%s",
                    &[
                        Arg::Str(Some(if sf & KEYINFO_ORDER_DESC != 0 {
                            b"-"
                        } else {
                            b""
                        })),
                        Arg::Str(Some(if sf & KEYINFO_ORDER_BIGNULL != 0 {
                            b"N."
                        } else {
                            b""
                        })),
                        Arg::Str(Some(coll.as_bytes())),
                    ],
                );
            }
            x.append(b")");
        }
        P4::CollSeq(c) => {
            const ENC: [&[u8]; 4] = [b"?", b"8", b"16LE", b"16BE"];
            x.appendf(
                b"%.18s-%s",
                &[
                    Arg::Str(Some(c.name.as_bytes())),
                    Arg::Str(Some(ENC[c.enc as usize & 3])),
                ],
            );
        }
        P4::FuncDef(f) => {
            x.appendf(
                b"%s(%d)",
                &[Arg::Str(Some(f.name.as_bytes())), Arg::Int(f.n_arg.into())],
            );
        }
        P4::FuncCtx(c) => {
            x.appendf(
                b"%s(%d)",
                &[
                    Arg::Str(Some(c.func.name.as_bytes())),
                    Arg::Int(c.func.n_arg.into()),
                ],
            );
        }
        P4::Int32(i) => x.appendf(b"%d", &[Arg::Int(i64::from(*i))]),
        P4::Mem(m) => {
            if m.flags & mf::STR != 0 {
                z = Some(&m.z);
            } else if m.flags & (mf::INT | mf::INT_REAL) != 0 {
                x.appendf(b"%lld", &[Arg::Int(m.i)]);
            } else if m.flags & mf::REAL != 0 {
                x.appendf(b"%.16g", &[Arg::Double(m.r)]);
            } else if m.flags & mf::NULL != 0 {
                z = Some(null_name);
            } else {
                z = Some(b"(blob)");
            }
        }
        P4::IntArray(a) => {
            for (i, v) in a.iter().enumerate() {
                x.appendf(
                    b"%c%u",
                    &[
                        Arg::Int(if i == 0 { 91 } else { 44 }),
                        Arg::Int(i64::from(*v)),
                    ],
                );
            }
            x.append(b"]");
        }
        P4::SubProgram(_) => z = Some(b"program"),
        P4::SubrtnSig(s) => {
            x.appendf(
                b"subrtnsig:%d,%s",
                &[Arg::Int(s.sel_id.into()), Arg::Str(Some(s.aff.as_bytes()))],
            );
        }
        // (C shows the string up to a NUL.)
        P4::Str(s) => z = Some(s.split(|&c| c == 0).next().unwrap_or_default()),
        P4::Table(t) | P4::Index(t) => z = Some(t.name.as_bytes()),
        P4::Vtab(v) => {
            let a = Arc::as_ptr(v) as usize;
            x.append(format!("vtab:{a:x}").as_bytes());
        }
        P4::NotUsed => {}
    }
    if let Some(z) = z {
        x.append_all(z);
    }
    x.finish()
}

/// `translateP`: the operand a synopsis letter names.
fn translate_p(c: u8, o: &Op) -> i32 {
    match c {
        b'1' => o.p1,
        b'2' => o.p2,
        b'3' => o.p3,
        b'4' => o.p4.as_i(),
        _ => i32::from(o.p5),
    }
}

/// `sqlite3VdbeDisplayComment`: the comment column of `EXPLAIN`, from the
/// opcode's synopsis (`PX` is the instruction's own comment, `P1@P2` a
/// register range, ...) and the comment.  `p4` is [`display_p4`]'s result.
pub fn display_comment(o: &Op, p4: Option<&[u8]>) -> Option<Vec<u8>> {
    let mut x = StrAccum::new(MAX_LENGTH);
    let synopsis = opcode_synopsis(o.opcode).as_bytes();
    if !synopsis.is_empty() {
        let alt;
        let syn: &[u8] = if let Some(rest) = synopsis.strip_prefix(b"IF ") {
            alt = snprintf(50, b"if %s goto P2", &[Arg::Str(Some(rest))]);
            &alt
        } else {
            synopsis
        };
        let at = |i: usize| syn.get(i).copied().unwrap_or(0);
        let has = |i: usize, s: &[u8]| syn.get(i..).is_some_and(|t| t.starts_with(s));
        let mut seen_com = false;
        let mut ii = 0usize;
        while at(ii) != 0 {
            let c = at(ii);
            if c == b'P' {
                ii += 1;
                let c = at(ii);
                if c == b'4' {
                    x.append_all(p4.unwrap_or(b""));
                } else if c == b'X' {
                    if let Some(com) = o.comment.as_deref().filter(|c| !c.is_empty()) {
                        x.append_all(com);
                        seen_com = true;
                        break;
                    }
                } else if has(ii, b"INT13") {
                    let v = (i64::from(o.p3) << 32) | i64::from(o.p1 as u32);
                    x.appendf(b"%lld", &[Arg::Int(v)]);
                    ii += 4;
                } else if has(ii, b"DBL13") {
                    let v = (i64::from(o.p3) << 32) | i64::from(o.p1 as u32);
                    x.appendf(b"%.17g", &[Arg::Double(f64::from_bits(v as u64))]);
                    ii += 4;
                } else {
                    let v1 = translate_p(c, o);
                    if has(ii + 1, b"@P") {
                        ii += 3;
                        let mut v2 = translate_p(at(ii), o);
                        if has(ii + 1, b"+1") {
                            ii += 2;
                            v2 += 1;
                        }
                        if v2 < 2 {
                            x.appendf(b"%d", &[Arg::Int(v1.into())]);
                        } else {
                            x.appendf(
                                b"%d..%d",
                                &[
                                    Arg::Int(v1.into()),
                                    Arg::Int(i64::from(v1) + i64::from(v2) - 1),
                                ],
                            );
                        }
                    } else if has(ii + 1, b"@NP") {
                        match &o.p4 {
                            P4::FuncCtx(ctx) if ctx.argc != 1 => {
                                if ctx.argc > 1 {
                                    x.appendf(
                                        b"%d..%d",
                                        &[
                                            Arg::Int(v1.into()),
                                            Arg::Int(i64::from(v1) + i64::from(ctx.argc) - 1),
                                        ],
                                    );
                                } else if x.error().is_none() {
                                    // No arguments: take back the "r[".
                                    let n = x.len();
                                    x.truncate(n - 2);
                                    ii += 1;
                                }
                            }
                            _ => x.appendf(b"%d", &[Arg::Int(v1.into())]),
                        }
                        ii += 3;
                    } else {
                        x.appendf(b"%d", &[Arg::Int(v1.into())]);
                        if has(ii + 1, b"..P3") && o.p3 == 0 {
                            ii += 4;
                        }
                    }
                }
            } else {
                x.append_char(1, c);
            }
            ii += 1;
        }
        if !seen_com {
            if let Some(com) = &o.comment {
                x.appendf(b"; %s", &[Arg::Str(Some(com))]);
            }
        }
    } else if let Some(com) = &o.comment {
        x.append_all(com);
    }
    x.finish()
}

/// `sqlite3VdbePrintOp`: one line of a program trace,
/// `"%4d %-13s %4d %4d %4d %-13s %.2X %s\n"`.
pub fn print_op(pc: i32, o: &Op, comments: bool) -> Vec<u8> {
    let p4 = display_p4(o);
    let com = if comments {
        display_comment(o, p4.as_deref())
    } else {
        None
    };
    let mut x = StrAccum::new(MAX_LENGTH);
    x.appendf(
        b"%4d %-13s %4d %4d %4d %-13s %.2X %s\n",
        &[
            Arg::Int(pc.into()),
            Arg::Str(Some(opcode_name(o.opcode).as_bytes())),
            Arg::Int(o.p1.into()),
            Arg::Int(o.p2.into()),
            Arg::Int(o.p3.into()),
            Arg::Str(Some(p4.as_deref().unwrap_or(b""))),
            Arg::Int(o.p5.into()),
            Arg::Str(Some(com.as_deref().unwrap_or(b""))),
        ],
    );
    x.finish().unwrap_or_default()
}

/// One row of an `EXPLAIN` listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ListRow {
    /// `EXPLAIN`: addr, opcode, p1, p2, p3, p4, p5, comment.
    Op {
        /// The address (within its program).
        addr: i32,
        /// The opcode's name.
        opcode: &'static str,
        /// `p1`
        p1: i32,
        /// `p2`
        p2: i32,
        /// `p3`
        p3: i32,
        /// `p4` as displayed.
        p4: Option<Vec<u8>>,
        /// `p5`
        p5: u16,
        /// The comment (`None` without comments).
        comment: Option<Vec<u8>>,
    },
    /// `EXPLAIN QUERY PLAN`: id, parent, notused, detail.
    Plan {
        /// `p1`: the `OP_Explain`'s own address.
        id: i32,
        /// `p2`: its parent's.
        parent: i32,
        /// `p3`
        notused: i32,
        /// The text.
        detail: Option<Vec<u8>>,
    },
}

/// The state of an `EXPLAIN` listing (`sqlite3VdbeList` with `p->pc` and
/// the subprogram list it keeps in register 9).
#[derive(Debug)]
pub struct Lister {
    /// `p->pc`: the next row number.
    pub pc: i32,
    /// `Vdbe.explain`: 1 for `EXPLAIN`, 2 for `EXPLAIN QUERY PLAN`.
    pub mode: u8,
    /// List trigger programs too (always for `EXPLAIN`; for
    /// `EXPLAIN QUERY PLAN` with `SQLITE_TriggerEQP`).
    pub list_subprogs: bool,
    /// Fill in the comment column (`SQLITE_ENABLE_EXPLAIN_COMMENTS`).
    pub comments: bool,
    subs: Vec<Arc<SubProgram>>,
}

impl Lister {
    /// A listing of mode 1 (`EXPLAIN`) or 2 (`EXPLAIN QUERY PLAN`);
    /// `trigger_eqp` is the `SQLITE_TriggerEQP` connection flag.
    pub fn new(mode: u8, trigger_eqp: bool) -> Lister {
        Lister {
            pc: 0,
            mode,
            list_subprogs: mode == 1 || trigger_eqp,
            comments: true,
            subs: Vec::new(),
        }
    }

    /// `sqlite3VdbeNextOpcode`: the next instruction to list, as (program
    /// index, address): program 0 is `main`, `k` is the `k`-th trigger
    /// program met.  `eqp` lists only `OP_Explain` and trigger `OP_Init`
    /// instructions.  `None` at the end.
    pub fn next_opcode(&mut self, main: &[Op], eqp: bool) -> Option<(usize, i32)> {
        self.next_opcode_mode(main, u8::from(eqp))
    }

    /// [`Lister::next_opcode`] with C's `eMode`: 0 lists every
    /// instruction, 1 those of `EXPLAIN QUERY PLAN`, 2 those that open a
    /// table or index (`tables_used()`).
    pub fn next_opcode_mode(&mut self, main: &[Op], mode: u8) -> Option<(usize, i32)> {
        let mut n_row: i64 =
            main.len() as i64 + self.subs.iter().map(|s| s.ops().len() as i64).sum::<i64>();
        loop {
            let mut i = self.pc as i64;
            self.pc += 1;
            if i >= n_row {
                return None;
            }
            let mut prog = 0usize;
            if i >= main.len() as i64 {
                i -= main.len() as i64;
                let mut j = 0;
                while i >= self.subs[j].ops().len() as i64 {
                    i -= self.subs[j].ops().len() as i64;
                    j += 1;
                }
                prog = j + 1;
            }
            let o = if prog == 0 {
                &main[i as usize]
            } else {
                &self.subs[prog - 1].ops()[i as usize]
            };
            let p5 = o.p5;
            let (opcode, is_sub) = (
                o.opcode,
                if let P4::SubProgram(sp) = &o.p4 {
                    sp.get()
                } else {
                    None
                },
            );
            if self.list_subprogs {
                if let Some(sp) = is_sub {
                    if !self.subs.iter().any(|s| Arc::ptr_eq(s, &sp)) {
                        n_row += sp.ops().len() as i64;
                        self.subs.push(sp);
                    }
                }
            }
            let shown = match mode {
                0 => true,
                2 => {
                    opcode == op::OPEN_READ
                        || (opcode == op::OPEN_WRITE && p5 & crate::vdbe::exec::OPFLAG_P2ISREG == 0)
                        || opcode == op::REOPEN_IDX
                }
                _ => opcode == op::EXPLAIN || (opcode == op::INIT && self.pc > 1),
            };
            if shown {
                return Some((prog, i as i32));
            }
        }
    }

    /// `sqlite3VdbeList`: the next row, or `None` at the end.
    pub fn next_row(&mut self, main: &[Op]) -> Option<ListRow> {
        let (prog, i) = self.next_opcode(main, self.mode == 2)?;
        let o = if prog == 0 {
            &main[i as usize]
        } else {
            &self.subs[prog - 1].ops()[i as usize]
        };
        let p4 = display_p4(o);
        if self.mode == 2 {
            Some(ListRow::Plan {
                id: o.p1,
                parent: o.p2,
                notused: o.p3,
                detail: p4,
            })
        } else {
            let comment = if self.comments {
                display_comment(o, p4.as_deref())
            } else {
                None
            };
            Some(ListRow::Op {
                addr: i,
                opcode: opcode_name(o.opcode),
                p1: o.p1,
                p2: o.p2,
                p3: o.p3,
                p4,
                p5: o.p5,
                comment,
            })
        }
    }

    /// The trigger programs met so far, in listing order.
    pub fn subprograms(&self) -> &[Arc<SubProgram>] {
        &self.subs
    }

    /// The instructions of program `prog` (0: `main`), as
    /// [`Lister::next_opcode`] numbers them.
    pub fn program<'a>(&'a self, main: &'a [Op], prog: usize) -> &'a [Op] {
        if prog == 0 {
            main
        } else {
            self.subs[prog - 1].ops()
        }
    }
}
