//! The code generator's plumbing: registers (`sqlite3GetTempReg` and
//! friends in `expr.c`), the program (`sqlite3GetVdbe`), the end of a
//! statement (`sqlite3FinishCoding` in `build.c`), and the function,
//! collation and key descriptions the instructions carry.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use crate::utf::Encoding;
use crate::util::strings::str_icmp;
use crate::vdbe::mem::CollSeq;
use crate::vdbe::opcodes::op;
use crate::vdbe::program::{FuncDef, Vdbe};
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
/// `SQLITE_NULLEQ`
pub const NULLEQ: i32 = 0x80;
/// `SQLITE_STOREP2`
pub const STOREP2: i32 = 0x20;

impl Parse<'_> {
    /// `sqlite3GetVdbe`: the program, made (with its `OP_Init`) on first
    /// use.
    pub fn vdbe(&mut self) -> &mut Vdbe {
        if self.v.is_none() {
            self.ok_const_factor = true;
            let mut v = Vdbe::new();
            v.explain = self.explain;
            v.explain_always = self.explain_always;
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
        self.vdbe().resolve_label(x);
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
        self.vdbe();
        self.vdbe().add_op0(op::HALT);
        self.vdbe().jump_here(0);
        for i_db in 0..self.db.dbs.len() {
            if self.cookie_mask & (1u32 << i_db) == 0 {
                continue;
            }
            let cookie = self.db.dbs[i_db].schema_cookie;
            let gen = self.db.dbs[i_db].generation;
            let busy = self.db.init.busy;
            let w = i32::from(self.write_mask & (1u32 << i_db) != 0);
            let v = self.vdbe();
            v.uses_btree(i_db);
            v.add_op4_int(op::TRANSACTION, i_db as i32, w, cookie, gen);
            if busy == 0 {
                v.change_p5(1);
            }
            // (mayAbort && isMultiWrite: no statement here writes yet.)
            v.comment("usesStmtJournal=0");
        }
        if !self.const_expr.is_empty() {
            self.ok_const_factor = false;
            let mut list = std::mem::take(&mut self.const_expr);
            for (e, reg, _) in &mut list {
                super::exprcode::expr_code(self, e, *reg);
            }
            self.const_expr = list;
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
                        imp: Default::default(),
                    }),
                )
            })
            .collect()
    })
}

/// `sqlite3FindFunction` (without creating): the definition of the
/// built-in function `name` with `n_arg` arguments, and the built-in's
/// description.
pub fn find_func_def(
    name: &[u8],
    n_arg: i32,
    enc: u8,
) -> Option<(Arc<FuncDef>, &'static super::builtins::Builtin)> {
    let b = super::expr::find_function(name, n_arg, enc)?;
    let d = func_defs().get(&(b.name, b.n_arg))?.clone();
    Some((d, b))
}

/// The collation `name` (BINARY, NOCASE or RTRIM) as an instruction
/// carries it: BINARY in the database's encoding, the others in UTF-8 (C's
/// `synthCollSeq` copies the UTF-8 one).
pub fn coll_seq(name: &[u8], enc: Encoding) -> Arc<CollSeq> {
    if str_icmp(name, b"NOCASE") == 0 {
        Arc::new(CollSeq::nocase())
    } else if str_icmp(name, b"RTRIM") == 0 {
        Arc::new(CollSeq::rtrim())
    } else {
        Arc::new(CollSeq::binary(enc))
    }
}

/// `sqlite3ExprCollSeq` as a collation object.
pub fn expr_coll(p: &mut Parse, e: &Expr) -> Option<Arc<CollSeq>> {
    let enc = p.db.enc;
    super::exprinfo::expr_coll_seq(p, e).map(|n| coll_seq(&n, enc))
}

/// `sqlite3ExprNNCollSeq`: as [`expr_coll`], BINARY when there is none.
pub fn expr_nn_coll(p: &mut Parse, e: &Expr) -> Arc<CollSeq> {
    let enc = p.db.enc;
    expr_coll(p, e).unwrap_or_else(|| coll_seq(b"BINARY", enc))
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
