//! UPSERT (`upsert.c`): matching ON CONFLICT targets to the table's
//! unique constraints, and the DO UPDATE coded where a constraint fails.
//!
//! C keeps the clauses as a list whose nodes also carry the INSERT's
//! cursors and registers; here the clauses are a vector ([`UpsertCtx`])
//! with that state beside it.

use super::ast::{Expr, SrcList, Upsert};
use super::exprinfo::expr_compare;
use super::parse::Parse;
use super::resolve::{NameCtx, Resolver};
use super::schema::{Index, Table, XN_EXPR, XN_ROWID};
use super::tk;
use crate::error::ErrorCode;
use crate::vdbe::opcodes::op;
use crate::vdbe::program::P4;

/// The ON CONFLICT clauses of an INSERT, and what C stores in them.
#[derive(Debug, Clone)]
pub struct UpsertCtx {
    /// The clauses, first first.
    pub clauses: Vec<Upsert>,
    /// `pUpsertIdx`: the index each clause's target matched (`None`: the
    /// rowid, or no target).
    pub idx: Vec<Option<usize>>,
    /// `pUpsertSrc`: the INSERT's table.
    pub src: Option<Box<SrcList>>,
    /// `regData`
    pub reg_data: i32,
    /// `iDataCur`
    pub i_data_cur: i32,
    /// `iIdxCur`
    pub i_idx_cur: i32,
}

/// What `sqlite3Update` needs of an UPSERT's DO UPDATE.
#[derive(Debug, Clone)]
pub struct UpsertUpd {
    /// The INSERT's table (for `excluded.*`).
    pub tab: Box<Table>,
    /// `regData`
    pub reg_data: i32,
    /// `iDataCur`
    pub i_data_cur: i32,
    /// `iIdxCur`
    pub i_idx_cur: i32,
}

impl UpsertCtx {
    /// The clauses of `u`, in order.
    pub fn new(u: Box<Upsert>) -> UpsertCtx {
        let mut clauses = Vec::new();
        let mut cur = Some(u);
        while let Some(mut c) = cur {
            cur = c.next.take();
            clauses.push(*c);
        }
        let n = clauses.len();
        UpsertCtx {
            clauses,
            idx: vec![None; n],
            src: None,
            reg_data: 0,
            i_data_cur: 0,
            i_idx_cur: 0,
        }
    }

    /// `sqlite3UpsertOfIndex`: the first clause from `start` whose target
    /// is index `ix` (`None`: the rowid) or that has no target.
    pub fn of_index(&self, start: usize, ix: Option<usize>) -> Option<usize> {
        let mut i = start;
        while i < self.clauses.len() && self.clauses[i].target.is_some() && self.idx[i] != ix {
            i += 1;
        }
        (i < self.clauses.len()).then_some(i)
    }

    /// `sqlite3UpsertNextIsIPK`
    pub fn next_is_ipk(&self, i: usize) -> bool {
        let mut j = i + 1;
        loop {
            let Some(c) = self.clauses.get(j) else {
                return true;
            };
            if c.target.is_none() || self.idx[j].is_none() {
                return true;
            }
            if !c.is_dup {
                return false;
            }
            j += 1;
        }
    }
}

/// `sqlite3UpsertAnalyzeTarget`: resolves the targets and finds the
/// unique index each names.  True on error.
pub fn analyze_target(p: &mut Parse, tab: &Table, u: &mut UpsertCtx) -> bool {
    let src = u.src.take().expect("the table");
    let i_cursor = src.a[0].i_cursor;
    let mut r = Resolver {
        p,
        stack: vec![NameCtx {
            src: Some(src),
            ..Default::default()
        }],
    };
    let mut n_clause = 0;
    let mut err = false;
    let mut i = 0;
    while i < u.clauses.len() && u.clauses[i].target.is_some() {
        if r.resolve_expr_list_names(u.clauses[i].target.as_deref_mut())
            || r.resolve_expr_names(u.clauses[i].target_where.as_deref_mut())
        {
            err = true;
            break;
        }
        let target = u.clauses[i].target.as_deref().expect("a target");
        let rowid_target = tab.has_rowid()
            && target.a.len() == 1
            && target.a[0]
                .expr
                .as_deref()
                .is_some_and(|e| e.op == tk::COLUMN && e.i_column == XN_ROWID);
        if !rowid_target {
            for (k, ix) in tab.indexes.iter().enumerate() {
                if !ix.is_unique() || target.a.len() != usize::from(ix.n_key_col) {
                    continue;
                }
                if let Some(w) = ix.part_idx_where.as_deref() {
                    let Some(tw) = u.clauses[i].target_where.as_deref() else {
                        continue;
                    };
                    if expr_compare(Some(tw), Some(w), i_cursor) != 0 {
                        continue;
                    }
                }
                if !target_matches(target, ix, i_cursor) {
                    continue;
                }
                u.idx[i] = Some(k);
                if u.of_index(0, Some(k)) != Some(i) {
                    u.clauses[i].is_dup = true;
                }
                break;
            }
            if u.idx[i].is_none() {
                let which = if n_clause == 0 && u.clauses.len() == 1 {
                    String::new()
                } else {
                    format!("{} ", ordinal(n_clause + 1))
                };
                r.p.error_msg(format!(
                    "{which}ON CONFLICT clause does not match any PRIMARY KEY or UNIQUE constraint"
                ));
                r.p.rc = ErrorCode::ERROR;
                err = true;
                break;
            }
        }
        i += 1;
        n_clause += 1;
    }
    let nc = r.stack.pop().expect("the context");
    u.src = nc.src;
    err
}

/// `%r`: an ordinal number (1st, 2nd, ...).
fn ordinal(n: usize) -> String {
    let suffix = if (11..=13).contains(&(n % 100)) {
        "th"
    } else {
        match n % 10 {
            1 => "st",
            2 => "nd",
            3 => "rd",
            _ => "th",
        }
    };
    format!("{n}{suffix}")
}

/// Whether every key column of `ix` matches a term of `target`.
fn target_matches(target: &super::ast::ExprList, ix: &Index, i_cursor: i32) -> bool {
    let nn = usize::from(ix.n_key_col);
    for ii in 0..nn {
        let mut coll = Expr::new(tk::COLLATE);
        coll.token = Some(ix.coll[ii].clone());
        let e: Expr = if ix.ai_column[ii] == XN_EXPR {
            let x = ix
                .col_expr
                .as_deref()
                .and_then(|l| l.a[ii].expr.as_deref())
                .cloned()
                .expect("an index expression");
            if x.op == tk::COLLATE {
                x
            } else {
                coll.left = Some(Box::new(x));
                coll
            }
        } else {
            let mut c = Expr::new(tk::COLUMN);
            c.i_table = i_cursor;
            c.i_column = ix.ai_column[ii];
            coll.left = Some(Box::new(c));
            coll
        };
        let found = target.a[..nn]
            .iter()
            .any(|t| expr_compare(t.expr.as_deref(), Some(&e), i_cursor) < 2);
        if !found {
            return false;
        }
    }
    true
}

/// `sqlite3UpsertDoUpdate`: the DO UPDATE of the clause for index `ix`
/// (`None`: the rowid), whose conflicting row is under cursor `i_cur`.
pub fn do_update(p: &mut Parse, u: &UpsertCtx, tab: &Table, ix: Option<usize>, i_cur: i32) {
    let i_data_cur = u.i_data_cur;
    let Some(c) = u.of_index(0, ix) else { return };
    p.noop_comment("Begin DO UPDATE of UPSERT");
    if let Some(k) = ix {
        if i_cur != i_data_cur {
            if tab.has_rowid() {
                let reg_rowid = p.get_temp_reg();
                p.vdbe().add_op2(op::IDX_ROWID, i_cur, reg_rowid);
                p.vdbe().add_op3(op::SEEK_ROWID, i_data_cur, 0, reg_rowid);
                p.release_temp_reg(reg_rowid);
            } else {
                let idx = &tab.indexes[k];
                let pk = &tab.indexes[tab.primary_key_index().expect("a primary key")];
                let n_pk = i32::from(pk.n_key_col);
                let i_pk = p.n_mem + 1;
                p.n_mem += n_pk;
                for i in 0..n_pk as usize {
                    let x =
                        super::where_::table_column_to_index(tab, idx, i32::from(pk.ai_column[i]));
                    p.vdbe().add_op3(op::COLUMN, i_cur, x, i_pk + i as i32);
                    p.comment(format!(
                        "{}.{}",
                        crate::util::bstr::bstr(&idx.name),
                        crate::util::bstr::bstr(&tab.cols[pk.ai_column[i] as usize].name)
                    ));
                }
                if p.explain_always {
                    p.vdbe().add_op0(op::ABORTABLE);
                }
                let a = p.vdbe().add_op4_int(op::FOUND, i_data_cur, 0, i_pk, n_pk);
                p.vdbe().add_op4(
                    op::HALT,
                    ErrorCode::CORRUPT.0,
                    i32::from(super::ast::oe::ABORT),
                    0,
                    P4::Str(b"corrupt database".to_vec()),
                );
                p.may_abort();
                p.vdbe().jump_here(a);
            }
        }
    }
    for (i, col) in tab.cols.iter().enumerate() {
        if col.affinity == crate::vdbe::mem::aff::REAL {
            let r = u.reg_data + i32::from(tab.column_to_storage(i as i16));
            p.vdbe().add_op1(op::REAL_AFFINITY, r);
        }
    }
    let clause = &u.clauses[c];
    let upd = UpsertUpd {
        tab: Box::new(tab.clone()),
        reg_data: u.reg_data,
        i_data_cur,
        i_idx_cur: u.i_idx_cur,
    };
    super::update::update(
        p,
        u.src.clone(),
        clause.set.clone(),
        clause.where_.clone(),
        super::ast::oe::ABORT,
        Some(&upd),
    );
    p.noop_comment("End DO UPDATE of UPSERT");
}
