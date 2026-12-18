//! The code generator's plumbing: registers (`sqlite3GetTempReg` and
//! friends in `expr.c`), the program (`sqlite3GetVdbe`), the end of a
//! statement (`sqlite3FinishCoding` in `build.c`), and the function,
//! collation and key descriptions the instructions carry.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use crate::error::ErrorCode;

use crate::utf::Encoding;
use crate::vdbe::mem::CollSeq;
use crate::vdbe::opcodes::op;
use crate::vdbe::program::{FuncDef, P4, Vdbe};
use crate::vdbe::record::KeyInfo;

use super::ast::*;
use super::parse::Parse;

/// `SQLITE_ECEL_*`: flags of `sqlite3ExprCodeExprList`.
pub mod ecel {
    #![allow(missing_docs)]
    pub const DUP: u8 = 0x01;
    pub const FACTOR: u8 = 0x02;
    pub const REF: u8 = 0x04;
    pub const OMITREF: u8 = 0x08;
}

/// `SQLITE_JUMPIFNULL`
pub const JUMPIFNULL: i32 = 0x10;
/// `SQLITE_NOTNULL`: a comparison's operands are known not to be NULL.
pub const SQLITE_NOTNULL: u8 = 0x90;
/// `SQLITE_NULLEQ`
pub const NULLEQ: i32 = 0x80;
/// `SQLITE_STOREP2`
pub const STOREP2: i32 = 0x20;

impl Parse<'_> {
    /// `sqlite3GetVdbe`: the program, made (with its `OP_Init`) on first
    /// use.
    pub fn vdbe(&mut self) -> &mut Vdbe {
        if self.v.is_none() {
            if self.sub_depth == 0 {
                self.ok_const_factor = true;
            }
            let mut v = Vdbe::new();
            v.explain = self.explain;
            v.explain_always = self.explain_always;
            // (Comments come with SQLITE_DEBUG, as OP_Explain everywhere
            // does; release builds have neither.)
            v.comments = self.explain_always;
            self.v = Some(Box::new(v));
        }
        self.v.as_mut().expect("a program")
    }

    /// `sqlite3GetTempReg`
    pub fn get_temp_reg(&mut self) -> i32 {
        match self.temp_regs.pop() {
            Some(r) => r,
            None => {
                self.n_mem += 1;
                self.n_mem
            }
        }
    }

    /// `sqlite3ReleaseTempReg` (C's debug builds also add `OP_ReleaseReg`;
    /// release builds do not).
    pub fn release_temp_reg(&mut self, r: i32) {
        if r != 0 && self.temp_regs.len() < 8 {
            self.temp_regs.push(r);
        }
    }

    /// `sqlite3GetTempRange`
    pub fn get_temp_range(&mut self, n: i32) -> i32 {
        if n == 1 {
            return self.get_temp_reg();
        }
        let i = self.i_range_reg;
        if n <= self.n_range_reg {
            self.i_range_reg += n;
            self.n_range_reg -= n;
            i
        } else {
            let i = self.n_mem + 1;
            self.n_mem += n;
            i
        }
    }

    /// `sqlite3ReleaseTempRange`
    pub fn release_temp_range(&mut self, r: i32, n: i32) {
        if n == 1 {
            self.release_temp_reg(r);
            return;
        }
        if n > self.n_range_reg {
            self.n_range_reg = n;
            self.i_range_reg = r;
        }
    }

    /// `sqlite3ClearTempRegCache`
    pub fn clear_temp_reg_cache(&mut self) {
        self.temp_regs.clear();
        self.n_range_reg = 0;
    }

    /// `sqlite3VdbeMakeLabel`
    pub fn make_label(&mut self) -> i32 {
        self.vdbe().make_label()
    }

    /// `sqlite3VdbeResolveLabel`
    pub fn resolve_label(&mut self, x: i32) {
        let v = self.vdbe();
        v.resolve_label(x);
        let due = std::mem::take(&mut v.progress_due);
        for _ in 0..due {
            self.progress_check();
        }
    }

    /// `sqlite3ProgressCheck`: stop a long prepare if the connection was
    /// interrupted, or if the progress handler, called about every
    /// `nProgressOps` checks, asks to.
    pub fn progress_check(&mut self) {
        if self.db.interrupt.is_interrupted() {
            self.n_err += 1;
            self.rc = ErrorCode::INTERRUPT;
        }
        if self.db.progress_cb.is_some() {
            if self.rc == ErrorCode::INTERRUPT {
                self.n_progress_steps = 0;
            } else {
                self.n_progress_steps += 1;
                if self.n_progress_steps >= self.db.n_progress_ops {
                    if self.db.call_progress() {
                        self.n_err += 1;
                        self.rc = ErrorCode::INTERRUPT;
                    }
                    self.n_progress_steps = 0;
                }
            }
        }
    }

    /// `sqlite3VdbeComment` (C formats only when comments are on).
    pub fn comment(&mut self, text: impl Into<Vec<u8>>) {
        self.vdbe().comment(text);
    }

    /// `sqlite3VdbeNoopComment`
    pub fn noop_comment(&mut self, text: impl Into<Vec<u8>>) {
        self.vdbe().noop_comment(text);
    }

    /// `sqlite3VdbeExplain`
    pub fn explain_qp(&mut self, push: bool, msg: impl Into<Vec<u8>>) -> i32 {
        self.vdbe().explain(push, msg)
    }

    /// `sqlite3VdbeExplainPop`
    pub fn explain_pop(&mut self) {
        self.vdbe().explain_pop();
    }

    /// `sqlite3VdbeCurrentAddr`
    pub fn current_addr(&mut self) -> i32 {
        self.vdbe().current_addr()
    }

    /// `sqlite3MayAbort`
    pub fn may_abort(&mut self) {
        self.may_abort = true;
        self.vdbe().may_abort = true;
    }

    /// Note that the code generator cannot code something yet.
    pub fn not_yet(&mut self, what: &'static str) {
        if self.unsupported.is_none() {
            self.unsupported = Some(what);
        }
    }

    /// `sqlite3FinishCoding` (for SELECT statements: no RETURNING, virtual
    /// tables, table locks or AUTOINCREMENT yet).
    pub fn finish_coding(&mut self) {
        if self.nested > 0 || self.n_err > 0 {
            return;
        }
        if self.v.is_none() && self.db.init.busy != 0 {
            // (A schema statement while the schema is read, or under
            // SQLITE_TESTCTRL_IMPOSTER: nothing to run.)
            self.rc = crate::error::ErrorCode::DONE;
            return;
        }
        self.vdbe();
        let ret = self
            .ret
            .as_deref()
            .filter(|_| self.b_returning)
            .map(|r| (r.n_ret_col, r.i_ret_cur, r.i_ret_reg));
        if let Some((n, cur, reg)) = ret {
            if n > 0 {
                self.vdbe().add_op0(op::FK_CHECK);
                let addr_rewind = self.vdbe().add_op1(op::REWIND, cur);
                for i in 0..n {
                    self.vdbe().add_op3(op::COLUMN, cur, i, reg + i);
                }
                self.vdbe().add_op2(op::RESULT_ROW, reg, n);
                self.vdbe().add_op2(op::NEXT, cur, addr_rewind + 1);
                self.vdbe().jump_here(addr_rewind);
            }
        }
        self.vdbe().add_op0(op::HALT);
        self.vdbe().jump_here(0);
        for i_db in 0..self.db.dbs.len() {
            if self.cookie_mask & (1u32 << i_db) == 0 {
                continue;
            }
            let cookie = self.db.dbs[i_db].schema_cookie;
            let generation = self.db.dbs[i_db].generation;
            let busy = self.db.init.busy;
            let w = i32::from(self.write_mask & (1u32 << i_db) != 0);
            let v = self.vdbe();
            v.uses_btree(i_db);
            v.add_op4_int(op::TRANSACTION, i_db as i32, w, cookie, generation);
            if busy == 0 {
                v.change_p5(1);
            }
            // (sqlite3VdbeAddFunctionCall's sqlite3MayAbort sets the flag on the
            // Vdbe.)
            let may_abort = self.may_abort || self.vdbe().may_abort;
            let j = i32::from(may_abort && self.is_multi_write);
            self.vdbe().comment(format!("usesStmtJournal={j}"));
        }
        super::vtab::code_vtab_locks(self);
        // codeTableLocks
        for (i_db, i_tab, w, name) in std::mem::take(&mut self.table_locks) {
            self.vdbe().add_op4(
                op::TABLE_LOCK,
                i_db as i32,
                i_tab as i32,
                i32::from(w),
                P4::Str(name),
            );
        }
        if !self.ainc.is_empty() {
            super::insert::autoincrement_begin(self);
        }
        for t in std::mem::take(&mut self.trigger_prgs) {
            self.vdbe().link_sub_program(t.program);
        }
        if !self.const_expr.is_empty() {
            self.ok_const_factor = false;
            let mut list = std::mem::take(&mut self.const_expr);
            for (e, reg, _) in &mut list {
                super::exprcode::expr_code(self, e, *reg);
            }
            self.const_expr = list;
        }
        if let Some((n, cur, _)) = ret {
            if n > 0 {
                self.vdbe().add_op2(op::OPEN_EPHEMERAL, cur, n);
            }
        }
        self.vdbe().goto(1);
        if self.n_err == 0 {
            self.vdbe().resolve_p2_values(0);
            self.done = true;
        }
    }
}

/// `SQLITE_FUNC_*` flags not in [`super::expr::func`].
pub mod funcflag {
    #![allow(missing_docs)]
    pub const NEEDCOLL: u32 = 0x0020;
    pub const LENGTH: u32 = 0x0040;
    pub const TYPEOF: u32 = 0x0080;
    pub const COUNT: u32 = 0x0100;
    /// `SQLITE_RESULT_SUBTYPE`
    pub const RESULT_SUBTYPE: u32 = 0x0100_0000;
}

/// `INLINEFUNC_*`: the in-line functions (`pUserData`).
pub mod inline {
    #![allow(missing_docs)]
    pub const COALESCE: i32 = 0;
    pub const IMPLIES_NONNULL_ROW: i32 = 1;
    pub const EXPR_IMPLIES_EXPR: i32 = 2;
    pub const EXPR_COMPARE: i32 = 3;
    pub const AFFINITY: i32 = 4;
    pub const IIF: i32 = 5;
    pub const SQLITE_OFFSET: i32 = 6;
    pub const UNLIKELY: i32 = 99;
}

/// The `pUserData` of an in-line built-in function.
pub fn inline_id(name: &str) -> i32 {
    match name {
        "coalesce" | "ifnull" => inline::COALESCE,
        "iif" | "if" => inline::IIF,
        "implies_nonnull_row" => inline::IMPLIES_NONNULL_ROW,
        "expr_implies_expr" => inline::EXPR_IMPLIES_EXPR,
        "expr_compare" => inline::EXPR_COMPARE,
        "affinity" => inline::AFFINITY,
        "sqlite_offset" => inline::SQLITE_OFFSET,
        _ => inline::UNLIKELY,
    }
}

/// The function definitions of the built-in functions, one object each
/// (the implementations come with Phase 7).
fn func_defs() -> &'static HashMap<(&'static str, i16), Arc<FuncDef>> {
    static DEFS: OnceLock<HashMap<(&'static str, i16), Arc<FuncDef>>> = OnceLock::new();
    DEFS.get_or_init(|| {
        super::builtins::BUILTINS
            .iter()
            .map(|b| {
                (
                    (b.name, b.n_arg),
                    Arc::new(FuncDef {
                        name: b.name.to_string(),
                        n_arg: b.n_arg,
                        func_flags: b.flags,
                        imp: super::func::builtin_impl(b.name, b.n_arg),
                    }),
                )
            })
            .collect()
    })
}

/// `sqlite3FindFunction` (without creating): the definition of the
/// function `name` with `n_arg` arguments (the connection's own, or the
/// built-in one with its implementation), and what the compiler knows of
/// it.
pub fn find_func_def(
    db: &crate::connection::Connection,
    name: &[u8],
    n_arg: i32,
    enc: u8,
) -> Option<(Arc<FuncDef>, super::expr::FuncMeta)> {
    let m = super::expr::find_function(db, name, n_arg, enc)?;
    let d = match &m.user {
        Some(u) => u.clone(),
        None => func_defs().get(&(m.name.as_ref(), m.n_arg))?.clone(),
    };
    Some((d, m))
}

/// The collation `name` for text in `enc`, as an instruction carries it
/// (`sqlite3GetCollSeq`; BINARY if there is none, which the caller has
/// already reported).
pub fn coll_seq(
    db: &mut crate::connection::Connection,
    name: &[u8],
    enc: Encoding,
) -> Arc<CollSeq> {
    db.get_coll_seq(enc, name)
        .or_else(|| db.get_coll_seq(enc, b"BINARY"))
        .unwrap_or_else(|| Arc::new(CollSeq::binary(enc)))
}

/// `sqlite3ExprCollSeq` as a collation object.
pub fn expr_coll(p: &mut Parse, e: &Expr) -> Option<Arc<CollSeq>> {
    let enc = p.db.enc;
    super::exprinfo::expr_coll_seq(p, e).map(|n| coll_seq(p.db, &n, enc))
}

/// `sqlite3ExprNNCollSeq`: as [`expr_coll`], BINARY when there is none.
pub fn expr_nn_coll(p: &mut Parse, e: &Expr) -> Arc<CollSeq> {
    let enc = p.db.enc;
    expr_coll(p, e).unwrap_or_else(|| coll_seq(p.db, b"BINARY", enc))
}

/// `sqlite3KeyInfoAlloc`
pub fn key_info_alloc(p: &Parse, n: usize, x: usize) -> KeyInfo {
    KeyInfo::new(p.db.enc, n as u16, x as u16)
}

/// `sqlite3KeyInfoFromExprList`
pub fn key_info_from_expr_list(
    p: &mut Parse,
    l: &ExprList,
    i_start: usize,
    n_extra: usize,
) -> KeyInfo {
    let n = l.a.len();
    let mut k = key_info_alloc(p, n - i_start, n_extra + 1);
    for i in i_start..n {
        let e = l.a[i].expr.as_deref().expect("an expression");
        k.coll[i - i_start] = Some(expr_nn_coll(p, e));
        k.sort_flags[i - i_start] = l.a[i].sort_flags;
    }
    k
}

impl Parse<'_> {
    /// `sqlite3CodeVerifySchema`
    pub fn code_verify_schema(&mut self, i_db: usize) {
        if self.cookie_mask & (1u32 << i_db) == 0 {
            self.cookie_mask |= 1u32 << i_db;
            if i_db == 1 {
                super::build::open_temp_database(self);
            }
        }
    }

    /// `sqlite3KeyInfoOfIndex`
    pub fn key_info_of_index(&mut self, idx: &super::schema::Index) -> Option<KeyInfo> {
        if self.n_err > 0 {
            return None;
        }
        let n_col = usize::from(idx.n_column);
        let n_key = usize::from(idx.n_key_col);
        let mut k = if idx.uniq_not_null {
            key_info_alloc(self, n_key, n_col - n_key)
        } else {
            key_info_alloc(self, n_col, 0)
        };
        for i in 0..n_col {
            let dflt = idx.coll_dflt.get(i).copied().unwrap_or(true);
            k.coll[i] = if dflt {
                None
            } else {
                super::build::get_coll_seq(self, &idx.coll[i])
            };
            k.sort_flags[i] = idx.sort_order[i];
        }
        if self.n_err > 0 {
            // Deactivate the index (if it is in a schema: not while CREATE
            // INDEX builds it): only a schema reload brings it back.
            let mut hit = false;
            for d in &mut self.db.dbs {
                if let Some(x) = d.schema.find_index_mut(&idx.name) {
                    if x.tnum == idx.tnum && !x.b_no_query {
                        x.b_no_query = true;
                        hit = true;
                    }
                }
            }
            if hit && !idx.b_no_query {
                self.rc = crate::error::ErrorCode::ERROR_RETRY;
            }
            return None;
        }
        Some(k)
    }

    /// `sqlite3VdbeSetP4KeyInfo`
    pub fn set_p4_key_info(&mut self, idx: &super::schema::Index) {
        if let Some(k) = self.key_info_of_index(idx) {
            self.vdbe().append_p4(P4::KeyInfo(Arc::new(k)));
        }
    }

    /// `sqlite3TableLock`
    pub fn table_lock(&mut self, i_db: usize, i_tab: u32, is_write: bool, name: &[u8]) {
        if i_db == 1 || !self.db.dbs.get(i_db).is_some_and(|d| d.sharable) {
            return;
        }
        for l in &mut self.table_locks {
            if l.0 == i_db && l.1 == i_tab {
                l.2 = l.2 || is_write;
                return;
            }
        }
        self.table_locks
            .push((i_db, i_tab, is_write, name.to_vec()));
    }

    /// `sqlite3OpenTable`
    pub fn open_table(&mut self, i_cur: i32, i_db: usize, tab: &super::schema::Table, opcode: u8) {
        self.table_lock(i_db, tab.tnum, opcode == op::OPEN_WRITE, &tab.name);
        if tab.has_rowid() {
            let v = self.vdbe();
            v.add_op4_int(
                opcode,
                i_cur,
                tab.tnum as i32,
                i_db as i32,
                i32::from(tab.n_nv_col),
            );
            v.comment(tab.name.clone());
        } else {
            let pk = tab.indexes[tab.primary_key_index().expect("a primary key")].clone();
            self.vdbe()
                .add_op3(opcode, i_cur, pk.tnum as i32, i_db as i32);
            self.set_p4_key_info(&pk);
            self.vdbe().comment(tab.name.clone());
        }
    }
}
