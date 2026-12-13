//! The parse context (`Parse` in `sqliteInt.h`): what the grammar actions
//! and, later, the code generators share while one statement is compiled.

use crate::connection::Connection;
use crate::error::ErrorCode;
use crate::util::vlist::VList;

use super::ast::{ExprList, Token, With};
use super::schema::{Table, Trigger};

/// `SQLITE_VNBMC`: how many 64-bit words cache which variable numbers
/// have names.
const VNBMC: usize = 2;

/// `PARSE_MODE_*`: what [`Parse::e_parse_mode`] says the parse is for.
pub mod parse_mode {
    /// `PARSE_MODE_NORMAL`
    pub const NORMAL: u8 = 0;
    /// `PARSE_MODE_DECLARE_VTAB`
    pub const DECLARE_VTAB: u8 = 1;
    /// `PARSE_MODE_RENAME`
    pub const RENAME: u8 = 2;
    /// `PARSE_MODE_UNMAP`
    pub const UNMAP: u8 = 3;
}

/// `RenameToken`: the token an object (by address) was parsed from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RenameToken {
    /// `p`: the object's key (0: forgotten).
    pub p: usize,
    /// `t`
    pub t: Token,
}

/// The state of one compilation (`Parse`).
#[derive(Debug)]
pub struct Parse<'a> {
    /// `db`
    pub db: &'a mut Connection,
    /// The SQL text the tokens point into (`zTail` at the start).  Shared,
    /// so that a nested parse (`sqlite3NestedParse`) can put its own text
    /// here for a while.
    pub sql: std::rc::Rc<[u8]>,
    /// `zErrMsg`
    pub z_err_msg: Option<Vec<u8>>,
    /// `rc`
    pub rc: ErrorCode,
    /// `nErr`
    pub n_err: i32,
    /// `nProgressSteps`: [`Parse::progress_check`] calls since the progress
    /// handler last ran.
    pub n_progress_steps: u32,
    /// `nested`: parsing SQL made by `sqlite3NestedParse`.
    pub nested: u8,
    /// `isMultiWrite`: the statement may change more than one row.
    pub is_multi_write: bool,
    /// `mayAbort`: the statement may abort part way.
    pub may_abort: bool,
    /// `disableTriggers`
    pub disable_triggers: bool,
    /// `explain`: 1 for EXPLAIN, 2 for EXPLAIN QUERY PLAN.
    pub explain: u8,
    /// The bound values of the statement being prepared again (the
    /// `aVar` of `pReprepare`), for plans that use them.
    pub reprepare_vars: Option<Vec<crate::vdbe::Mem>>,
    /// The references this parse made to each schema table (by database
    /// and lower-case name): C counts them in `Table.nTabRef`, which may
    /// not pass 65535.
    pub tab_refs: std::collections::HashMap<(usize, Vec<u8>), u32>,
    /// `nSelect`: the last `selId` handed out.
    pub n_select: u32,
    /// `nVar`: the largest parameter number used.
    pub n_var: i32,
    /// `pVList`: the names of named parameters.
    pub v_list: VList,
    /// `aVnbmc`: which parameter numbers below 128 have names.
    a_vnbmc: [u64; VNBMC],
    /// `pWith`: the WITH clauses in scope, innermost last (C links them
    /// through `With.pOuter`).
    pub with: Vec<With>,
    /// `bReturning` and `u1.d.pReturning->pReturnEL`: the RETURNING list.
    pub returning: Option<Box<ExprList>>,
    /// `sLastToken`: the token being parsed.
    pub s_last_token: Token,
    /// `isCreate`/`disableLookaside`: inside a CREATE statement.
    pub disable_lookaside: u32,
    /// Set by the grammar's `cmdx ::= cmd` action: the statement is complete
    /// (C's `pParse->rc == SQLITE_DONE` after `sqlite3FinishCoding`).
    pub done: bool,
    /// `bReturning`
    pub b_returning: bool,
    /// `hasCompound`: there is a compound SELECT other than UNION ALL.
    pub has_compound: bool,
    /// `bHasWith`: there is a WITH clause.
    pub b_has_with: bool,
    /// `pNewTrigger`: the trigger a CREATE TRIGGER is building.
    pub new_trigger: Option<Box<Trigger>>,
    /// `pNewTable`: the table a CREATE TABLE or VIEW is building.
    pub new_table: Option<Box<Table>>,
    /// `pNewIndex`: in a rename parse, the index a CREATE INDEX built
    /// (and, after a CREATE TABLE, its UNIQUE and PRIMARY KEY indexes are
    /// on the table).
    pub new_index: Vec<Box<super::schema::Index>>,
    /// `eParseMode`: [`parse_mode`].
    pub e_parse_mode: u8,
    /// `zAuthContext`: the trigger or view being coded, for the
    /// authorizer.
    pub auth_context: Option<Vec<u8>>,
    /// `pRename`: in a rename parse, which token each name or expression
    /// came from (the newest first).  The keys are the addresses of the
    /// objects (see [`super::rename`]), as C uses its pointers.
    pub rename: Vec<RenameToken>,
    /// `u1.cr.constraintName`
    pub constraint_name: Token,
    /// `sNameToken`: the name of the object a CREATE makes.
    pub s_name_token: Token,
    /// `iPkSortOrder`: ASC or DESC of an INTEGER PRIMARY KEY.
    pub i_pk_sort_order: u8,
    /// `nHeight`: the depth of the expressions being resolved.
    pub n_height: i32,
    /// `checkSchema`: an error may come from an out-of-date schema.
    pub check_schema: bool,
    /// `isCreate` (C's debug builds): a CREATE statement's `createkw`.
    pub is_create: bool,
    /// The trees the grammar actions hand on, printed as C's tree viewer
    /// prints them (see `tools/golden/tree_patch.py`), when not `None`.
    /// The code generators that would take them are not ported yet.
    pub tree_trace: Option<Vec<u8>>,
    /// The offset of the last token given to the parser (`sLastToken`).
    pub last_token: Option<usize>,
    /// `db->suppressErr`: errors are counted by the caller, not recorded.
    pub suppress_err: bool,
    /// `nTab`: cursors handed out.
    pub n_tab: i32,
    /// `nNestSel`: how deep subqueries and views are nested.
    pub n_nest_sel: i32,
    /// `bHasExists`: there is an EXISTS subquery.
    pub b_has_exists: bool,
    /// When not `None`, "cmd ::= select" expands and resolves its SELECT
    /// and prints it here (see `tools/golden/resolve_patch.py`); the code
    /// generator that would do so is not ported yet.
    pub resolve_trace: Option<Vec<u8>>,
    /// `pVdbe`: the program being generated.
    pub v: Option<Box<crate::vdbe::program::Vdbe>>,
    /// `nMem`: registers handed out.
    pub n_mem: i32,
    /// `aTempReg[0..nTempReg]`: released single registers (at most 8).
    pub temp_regs: Vec<i32>,
    /// `nRangeReg`
    pub n_range_reg: i32,
    /// `iRangeReg`
    pub i_range_reg: i32,
    /// `okConstFactor`: constant expressions may be moved to the end.
    pub ok_const_factor: bool,
    /// `pConstExpr`: the factored constant expressions, with their
    /// registers and whether they may be shared (`fg.reusable`).
    pub const_expr: Vec<(Box<super::ast::Expr>, i32, bool)>,
    /// `cookieMask`: the databases whose schema cookie is checked.
    pub cookie_mask: u32,
    /// `writeMask`: the databases written.
    pub write_mask: u32,
    /// `iSelfTab`
    pub i_self_tab: i32,
    /// `withinRJSubrtn`
    pub within_rj_subrtn: u8,
    /// `mSubrtnSig`
    pub m_subrtn_sig: u8,
    /// `prepFlags`
    pub prep_flags: u8,
    /// `sArg`: the virtual-table argument being read.
    pub s_arg: Option<Token>,
    /// `apVtabLock`: the virtual tables the statement writes.
    pub vtab_lock: Vec<std::sync::Arc<crate::vtab::VTable>>,
    /// `aTableLock`: (`iDb`, `iTab`, `isWriteLock`, `zLockName`).
    pub table_locks: Vec<(usize, u32, bool, Vec<u8>)>,
    /// `pIdxPartExpr`: columns whose values partial indexes fix
    /// (newest first).
    pub idx_part_expr: Vec<super::where_::IdxPartExpr>,
    /// `pIdxEpr`: expressions of indexes on expressions that loops read
    /// (newest last; C's list is newest first).
    pub idx_epr: Vec<super::where_::IndexedExpr>,
    /// The generated columns being coded (C's `COLFLAG_BUSY`): table name
    /// and column.
    pub gen_busy: Vec<(Vec<u8>, i32)>,
    /// The generated columns not computed yet (C's `COLFLAG_NOTAVAIL`):
    /// table name and column.
    pub gen_notavail: Vec<(Vec<u8>, i32)>,
    /// `pAinc`: the AUTOINCREMENT tables written (newest first).
    pub ainc: Vec<super::insert::AutoincInfo>,
    /// `pTriggerTab`: the table whose trigger this parse codes.
    pub trigger_tab: Option<Box<super::schema::Table>>,
    /// `eTriggerOp`
    pub e_trigger_op: u8,
    /// `eOrconf`
    pub e_orconf: u8,
    /// `oldmask`: the `old.*` columns the trigger reads.
    pub oldmask: u32,
    /// `newmask`: the `new.*` columns the trigger reads.
    pub newmask: u32,
    /// How deep in trigger programs this parse is (0: the statement
    /// itself, C's `pToplevel==0`).  The state C keeps on the top-level
    /// parse (`cookieMask`, `writeMask`, `isMultiWrite`, `mayAbort`, the
    /// table locks, `pAinc`, `pTriggerPrg`) moves into a trigger's parse
    /// while it is coded, and back.
    pub sub_depth: u32,
    /// `u1.d.pReturning`: the statement's RETURNING clause and its
    /// trigger (top-level state, moved into a trigger's parse like the
    /// rest).
    pub ret: Option<Box<super::trigger_code::Returning>>,
    /// `pTriggerPrg`: the trigger programs coded for the statement.
    pub trigger_prgs: Vec<super::trigger_code::TriggerPrg>,
    /// In a trigger's parse, the top-level parse's `nMem` (AUTOINCREMENT
    /// registers live in the top-level program).
    pub top_n_mem: i32,
    /// `u1.cr.regRowid`: the register with the rowid of a CREATE
    /// statement's row in `sqlite_schema`.
    pub cr_reg_rowid: i32,
    /// `u1.cr.regRoot`: the register with the new table's root page.
    pub cr_reg_root: i32,
    /// `u1.cr.addrCrTab`: the `OP_CreateBtree` of the new table.
    pub cr_addr_cr_tab: i32,
    /// The windows of the SELECTs being coded (C keeps these on the
    /// `Window` objects).
    pub win_stack: Vec<super::window_code::MWin>,
    /// ORDER BY clauses a SELECT dropped while their windows are still
    /// the SELECT's (C frees such a clause only when the statement is
    /// done).
    pub win_orphans: Vec<Box<super::ast::ExprList>>,
    /// The tables whose own expressions (generated columns, index
    /// expressions) are being coded: `TabRef::Owner` columns refer to the
    /// last.
    pub owner_tabs: Vec<super::schema::Table>,
    /// `nQueryLoop`
    pub n_query_loop: i16,
    /// The aggregate contexts of the SELECTs being coded (`AggInfo`);
    /// `Expr::agg` refers to them (1-based).
    pub agg_infos: Vec<super::agg::AggInfo>,
    /// When set, "cmd ::= select" generates the SELECT's program (the step
    /// 5 tests); the rest of the compiler does not call the code generator
    /// yet.
    pub code_select: bool,
    /// Programs are made as C's `SQLITE_DEBUG` builds make them (for the
    /// tests): `OP_Explain` even outside `EXPLAIN QUERY PLAN`,
    /// `OP_Abortable`, and instruction comments.
    pub explain_always: bool,
    /// The subqueries a `TK_SELECT_COLUMN` coded (C shares the node): its
    /// SELECT number, result register and `op2`.
    pub subq_columns: Vec<(u32, i32, u8)>,
    /// The scalar subqueries coded as subroutines: SELECT id, the
    /// subroutine's address and return register, and the result register
    /// (C's copies of a coded subquery carry these).
    pub subq_subrtns: Vec<(u32, i32, i32, i32)>,
    /// Set when the code generator meets something it cannot code yet (a
    /// FROM clause: the query planner is step 6): what it was.
    pub unsupported: Option<&'static str>,
    /// `colNamesSet`: the result columns' names are set.
    pub col_names_set: bool,
}

/// The part of the parse context a nested parse starts afresh and gives
/// back (C's `PARSE_TAIL`, from `sLastToken` on).
#[derive(Debug, Default)]
pub struct ParseTail {
    sql: std::rc::Rc<[u8]>,
    s_last_token: Token,
    last_token: Option<usize>,
    n_var: i32,
    v_list: VList,
    a_vnbmc: [u64; VNBMC],
    i_pk_sort_order: u8,
    explain: u8,
    n_height: i32,
    with: Vec<With>,
    new_table: Option<Box<Table>>,
    new_trigger: Option<Box<Trigger>>,
    done: bool,
}

impl<'a> Parse<'a> {
    /// Take the part of the state a nested parse starts afresh
    /// (`memcpy` and `memset` of `PARSE_TAIL`), with `sql` as the text.
    pub fn take_tail(&mut self, sql: std::rc::Rc<[u8]>) -> ParseTail {
        ParseTail {
            sql: std::mem::replace(&mut self.sql, sql),
            s_last_token: std::mem::take(&mut self.s_last_token),
            last_token: self.last_token.take(),
            n_var: std::mem::take(&mut self.n_var),
            v_list: std::mem::take(&mut self.v_list),
            a_vnbmc: std::mem::take(&mut self.a_vnbmc),
            i_pk_sort_order: std::mem::take(&mut self.i_pk_sort_order),
            explain: std::mem::take(&mut self.explain),
            n_height: std::mem::take(&mut self.n_height),
            with: std::mem::take(&mut self.with),
            new_table: self.new_table.take(),
            new_trigger: self.new_trigger.take(),
            done: std::mem::take(&mut self.done),
        }
    }

    /// Give back what [`Parse::take_tail`] took.
    pub fn restore_tail(&mut self, t: ParseTail) {
        self.sql = t.sql;
        self.s_last_token = t.s_last_token;
        self.last_token = t.last_token;
        self.n_var = t.n_var;
        self.v_list = t.v_list;
        self.a_vnbmc = t.a_vnbmc;
        self.i_pk_sort_order = t.i_pk_sort_order;
        self.explain = t.explain;
        self.n_height = t.n_height;
        self.with = t.with;
        self.new_table = t.new_table;
        self.new_trigger = t.new_trigger;
        self.done = t.done;
    }

    /// `sqlite3ParseObjectInit`
    pub fn new(db: &'a mut Connection, sql: &[u8]) -> Parse<'a> {
        Parse {
            db,
            sql: std::rc::Rc::from(sql),
            z_err_msg: None,
            rc: ErrorCode::OK,
            n_err: 0,
            n_progress_steps: 0,
            nested: 0,
            is_multi_write: false,
            may_abort: false,
            disable_triggers: false,
            prep_flags: 0,
            s_arg: None,
            vtab_lock: Vec::new(),
            explain: 0,
            reprepare_vars: None,
            tab_refs: std::collections::HashMap::new(),
            n_select: 0,
            n_var: 0,
            v_list: VList::new(),
            a_vnbmc: [0; VNBMC],
            with: Vec::new(),
            returning: None,
            s_last_token: Token::default(),
            disable_lookaside: 0,
            done: false,
            b_returning: false,
            has_compound: false,
            b_has_with: false,
            new_trigger: None,
            new_table: None,
            constraint_name: Token::default(),
            s_name_token: Token::default(),
            i_pk_sort_order: 0,
            n_height: 0,
            check_schema: false,
            is_create: false,
            tree_trace: None,
            last_token: None,
            suppress_err: false,
            n_tab: 0,
            n_nest_sel: 0,
            b_has_exists: false,
            resolve_trace: None,
            v: None,
            n_mem: 0,
            temp_regs: Vec::new(),
            n_range_reg: 0,
            i_range_reg: 0,
            ok_const_factor: false,
            const_expr: Vec::new(),
            cookie_mask: 0,
            write_mask: 0,
            i_self_tab: 0,
            within_rj_subrtn: 0,
            m_subrtn_sig: 0,
            n_query_loop: 0,
            idx_part_expr: Vec::new(),
            idx_epr: Vec::new(),
            gen_busy: Vec::new(),
            gen_notavail: Vec::new(),
            ainc: Vec::new(),
            trigger_tab: None,
            e_trigger_op: 0,
            e_orconf: 0,
            oldmask: 0,
            newmask: 0,
            sub_depth: 0,
            trigger_prgs: Vec::new(),
            ret: None,
            top_n_mem: 0,
            cr_reg_rowid: 0,
            cr_reg_root: 0,
            cr_addr_cr_tab: 0,
            win_stack: Vec::new(),
            win_orphans: Vec::new(),
            owner_tabs: Vec::new(),
            table_locks: Vec::new(),
            agg_infos: Vec::new(),
            code_select: false,
            explain_always: false,
            col_names_set: false,
            subq_columns: Vec::new(),
            subq_subrtns: Vec::new(),
            unsupported: None,
            new_index: Vec::new(),
            e_parse_mode: 0,
            auth_context: None,
            rename: Vec::new(),
        }
    }

    /// The text of token `t`.
    pub fn text(&self, t: &Token) -> &[u8] {
        match t.z {
            Some(z) => &self.sql[z..z + t.n],
            None => &[],
        }
    }

    /// `sqlite3DbStrNDup` of a token's text (`None` for a null token).
    pub fn token_str(&self, t: &Token) -> Option<Vec<u8>> {
        t.z.map(|_| self.text(t).to_vec())
    }

    /// `sqlite3ErrorMsg`: record an error (the first nErr is kept counting;
    /// the message is the last one).
    pub fn error_msg(&mut self, msg: impl AsRef<str>) {
        if self.suppress_err {
            return;
        }
        self.n_err += 1;
        // (Names and SQL text in the message go in byte for byte.)
        self.z_err_msg = Some(crate::util::bstr::resolve(msg.as_ref()));
        self.rc = ErrorCode::ERROR;
        self.with.clear();
    }

    /// [`Parse::error_msg`] with a message already in bytes.
    pub fn error_msg_bytes(&mut self, msg: Vec<u8>) {
        if self.suppress_err {
            return;
        }
        self.n_err += 1;
        self.z_err_msg = Some(msg);
        self.rc = ErrorCode::ERROR;
        self.with.clear();
    }

    /// `IN_RENAME_OBJECT`: parsing to rename something (ALTER TABLE).
    pub fn in_rename_object(&self) -> bool {
        self.e_parse_mode >= parse_mode::RENAME
    }

    /// `sqlite3RenameTokenMap`: remember that the object `key` came from
    /// token `t`.
    pub fn rename_token_map(&mut self, key: usize, t: &Token) {
        if self.e_parse_mode != parse_mode::UNMAP {
            self.rename.insert(0, RenameToken { p: key, t: *t });
        }
    }

    /// `sqlite3RenameTokenRemap`: the token of object `from` now belongs
    /// to object `to` (0: to none).
    pub fn rename_token_remap(&mut self, to: usize, from: usize) {
        if let Some(r) = self.rename.iter_mut().find(|r| r.p == from) {
            r.p = to;
        }
    }

    /// `db->init.busy`: whether a schema is being read.
    pub fn init_busy(&self) -> bool {
        self.db.init.busy != 0
    }

    /// `db->aLimit[i]`
    pub fn limit(&self, i: usize) -> i32 {
        self.db.limit(i)
    }

    /// Whether parameter `x` (below 128) is known to have a name.
    pub(crate) fn vnbmc_has(&self, x: i32) -> Option<bool> {
        let x = x as usize;
        (x < VNBMC * 64).then(|| self.a_vnbmc[x >> 6] & (1u64 << (x & 63)) != 0)
    }

    pub(crate) fn vnbmc_set(&mut self, x: i32) {
        let x = x as usize;
        if x < VNBMC * 64 {
            self.a_vnbmc[x >> 6] |= 1u64 << (x & 63);
        }
    }
}

impl Parse<'_> {
    /// `sqlite3VdbeGetBoundValue(pParse->pReprepare, i_var, SQLITE_AFF_BLOB)`:
    /// the value bound to parameter `i_var` (from 1) of the statement being
    /// prepared again, unless it is NULL.
    pub fn bound_value(&self, i_var: i32) -> Option<crate::vdbe::Mem> {
        let v = self
            .reprepare_vars
            .as_ref()?
            .get(usize::try_from(i_var - 1).ok()?)?;
        (v.value_type() != crate::vdbe::mem::datatype::NULL).then(|| v.clone())
    }

    /// `sqlite3VdbeReprepareOnBind(pParse->pVdbe, ...)`
    pub fn reprepare_on_bind(&mut self, i_var: i32, small_int: bool) {
        if let Some(v) = self.v.as_deref_mut() {
            v.reprepare_on_bind(i_var, small_int);
        }
    }

    /// Whether `SQLITE_DBCONFIG_ENABLE_QPSG` is on (plans must not depend
    /// on bound values).
    pub fn qpsg(&self) -> bool {
        self.db.flags & 0x0080_0000 != 0
    }
}
