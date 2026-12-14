//! The query planner (`where.c`): the loops that could scan each table of
//! a FROM clause, their costs, and the cheapest order of them; then the
//! start and end of the loops (`sqlite3WhereBegin`, `sqlite3WhereEnd`).

use std::cell::Cell;
use std::rc::Rc;

use super::ast::{ep, jt, Expr, ExprList, Select, SrcList};
use super::exprinfo::{expr_affinity, expr_compare};
use super::parse::Parse;
use super::schema::{Index, LogEst, Table};
use super::selectcode::{distinct, wf};
use super::tk;
use super::whereint::*;
use crate::connection::opt;
use crate::util::logest::{log_est, log_est_add};
use crate::vdbe::record::{KEYINFO_ORDER_BIGNULL, KEYINFO_ORDER_DESC};

/// `WHERE_*` flags of `sqlite3WhereBegin` this module adds to
/// [`super::selectcode::wf`].
pub mod wf2 {
    #![allow(missing_docs)]
    pub const ONEPASS_DESIRED: u16 = 0x0004;
    pub const ONEPASS_MULTIROW: u16 = 0x0008;
    pub const DUPLICATES_OK: u16 = 0x0010;
    pub const OR_SUBCLAUSE: u16 = 0x0020;
    pub const ORDERBY_LIMIT: u16 = 0x0800;
    pub const RIGHT_JOIN: u16 = 0x1000;
    pub const KEEP_ALL_JOINS: u16 = 0x2000;
    pub const USE_LIMIT: u16 = 0x4000;
}

/// `SQLITE_IDXTYPE_*`
pub use super::schema::idxtype;

/// Which index a loop uses (`WhereLoop.u.btree.pIndex`).
#[derive(Debug, Clone, Default)]
pub enum IdxRef {
    /// None (a full scan, or the rowid).
    #[default]
    None,
    /// The table's index at this position.
    Table(usize),
    /// `sPk`: the rowid as an index, while loops are built.
    Pk,
    /// An automatic index.
    Auto(Rc<Index>),
}

impl IdxRef {
    /// Whether this is no index.
    pub fn is_none(&self) -> bool {
        matches!(self, IdxRef::None)
    }

    /// C's pointer comparison.
    pub fn same(&self, o: &IdxRef) -> bool {
        match (self, o) {
            (IdxRef::None, IdxRef::None) | (IdxRef::Pk, IdxRef::Pk) => true,
            (IdxRef::Table(a), IdxRef::Table(b)) => a == b,
            (IdxRef::Auto(a), IdxRef::Auto(b)) => Rc::ptr_eq(a, b),
            _ => false,
        }
    }
}

/// A term of a loop (`WhereLoop.aLTerm[]`): which clause of the scan's
/// chain (0, or its outer clauses) and which term.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TermRef {
    /// The clause.
    pub c: u8,
    /// The term.
    pub i: u16,
}

/// One way to scan one table (`WhereLoop`).
#[derive(Debug, Clone, Default)]
pub struct WhereLoop {
    /// `prereq`
    pub prereq: Bitmask,
    /// `maskSelf`
    pub mask_self: Bitmask,
    /// `iTab`
    pub i_tab: u8,
    /// `iSortIdx`
    pub i_sort_idx: u8,
    /// `rSetup`
    pub r_setup: LogEst,
    /// `rRun`
    pub r_run: LogEst,
    /// `nOut`
    pub n_out: LogEst,
    /// `u.btree.nEq`
    pub n_eq: u16,
    /// `u.btree.nBtm`
    pub n_btm: u16,
    /// `u.btree.nTop`
    pub n_top: u16,
    /// `u.btree.nDistinctCol`
    pub n_distinct_col: Cell<u16>,
    /// `u.btree.pIndex`
    pub index: IdxRef,
    /// `u.btree.pOrderBy`: the ORDER BY of a subquery.
    pub order_by: Option<Box<ExprList>>,
    /// `wsFlags`
    pub ws_flags: Cell<u32>,
    /// `nSkip`
    pub n_skip: u16,
    /// `aLTerm[0..nLTerm]`
    pub l_term: Vec<Option<TermRef>>,
    /// `u.vtab`, for a virtual-table loop.
    pub vtab: Option<Box<super::where_vtab::VtabLoop>>,
}

impl WhereLoop {
    /// The flags.
    pub fn flags(&self) -> u32 {
        self.ws_flags.get()
    }

    /// Replaces the flags.
    pub fn set_flags(&self, f: u32) {
        self.ws_flags.set(f);
    }

    /// Adds flags.
    pub fn add_flags(&self, f: u32) {
        self.ws_flags.set(self.ws_flags.get() | f);
    }

    /// `nLTerm`
    pub fn n_l_term(&self) -> usize {
        self.l_term.len()
    }
}

/// `WhereOrCost`
#[derive(Debug, Clone, Copy, Default)]
struct WhereOrCost {
    prereq: Bitmask,
    r_run: LogEst,
    n_out: LogEst,
}

/// `N_OR_COST`
const N_OR_COST: usize = 3;

/// `WhereOrSet`
#[derive(Debug, Clone, Default)]
pub struct WhereOrSet {
    a: Vec<WhereOrCost>,
}

/// `whereOrInsert`
fn or_insert(set: &mut WhereOrSet, prereq: Bitmask, r_run: LogEst, n_out: LogEst) -> bool {
    let mut at = None;
    for (i, p) in set.a.iter().enumerate() {
        if r_run <= p.r_run && (prereq & p.prereq) == prereq {
            at = Some(i);
            break;
        }
        if p.r_run <= r_run && (p.prereq & prereq) == p.prereq {
            return false;
        }
    }
    let i = match at {
        Some(i) => i,
        None => {
            if set.a.len() < N_OR_COST {
                set.a.push(WhereOrCost {
                    prereq: 0,
                    r_run: 0,
                    n_out,
                });
                set.a.len() - 1
            } else {
                let mut j = 0;
                for i in 1..set.a.len() {
                    if set.a[j].r_run > set.a[i].r_run {
                        j = i;
                    }
                }
                if set.a[j].r_run <= r_run {
                    return false;
                }
                j
            }
        }
    };
    let p = &mut set.a[i];
    p.prereq = prereq;
    p.r_run = r_run;
    if p.n_out > n_out {
        p.n_out = n_out;
    }
    true
}

/// `estLog`
pub fn est_log(n: LogEst) -> LogEst {
    if n <= 10 {
        0
    } else {
        log_est(n as u64) - 33
    }
}

/// What the planner knows of a FROM clause and its WHERE clause.
#[derive(Debug, Default)]
pub struct WhereCtx {
    /// `pTabList`
    pub src: SrcList,
    /// The tables of the FROM clause (copies).
    pub tabs: Vec<Table>,
    /// `sPk` for each table.
    pub pks: Vec<Index>,
    /// The database of each table (-1 for a table made for a subquery).
    pub dbs: Vec<i32>,
    /// `sWC`
    pub wc: WhereClause,
    /// `sMaskSet`
    pub mask: WhereMaskSet,
    /// `wctrlFlags`
    pub wctrl: u16,
    /// `pOrderBy`
    pub order_by: Option<Box<ExprList>>,
    /// `pResultSet`
    pub result_set: Option<Box<ExprList>>,
    /// `iLimit`
    pub i_limit: LogEst,
    /// `nLevel`
    pub n_level: usize,
    /// `pSelect != 0`
    pub has_select: bool,
    /// `pSelect->pEList->nExpr`
    pub n_result: usize,
    /// `pSelect` for `whereIsCoveringIndex`, as a copy of its expressions.
    pub cov_exprs: Vec<Expr>,
}

impl WhereCtx {
    /// The index a loop of table `i_tab` refers to.
    pub fn index<'s>(&'s self, i_tab: usize, r: &'s IdxRef) -> Option<&'s Index> {
        match r {
            IdxRef::None => None,
            IdxRef::Table(i) => Some(&self.tabs[i_tab].indexes[*i]),
            IdxRef::Pk => Some(&self.pks[i_tab]),
            IdxRef::Auto(x) => Some(x),
        }
    }
}

/// `sqlite3IndexAffinityStr` without caching it: the affinity of each
/// column of an index.
pub fn index_affinity_str(tab: &Table, idx: &Index) -> Vec<u8> {
    if let Some(a) = &idx.col_aff {
        return a.clone();
    }
    let mut v = Vec::with_capacity(usize::from(idx.n_column));
    for n in 0..usize::from(idx.n_column) {
        let x = idx.ai_column[n];
        let mut aff = if x >= 0 {
            tab.cols[x as usize].affinity
        } else if i32::from(x) == XN_ROWID {
            crate::vdbe::mem::aff::INTEGER
        } else {
            let e = idx.col_expr.as_deref().and_then(|l| l.a[n].expr.as_deref());
            e.map_or(crate::vdbe::mem::aff::BLOB, |e| {
                super::exprinfo::expr_affinity_tab(tab, e)
            })
        };
        aff = aff.clamp(crate::vdbe::mem::aff::BLOB, crate::vdbe::mem::aff::NUMERIC);
        v.push(aff);
    }
    v
}

/// `sqlite3TableColumnAffinity`
pub fn table_column_affinity(tab: &Table, i_col: i32) -> u8 {
    if i_col < 0 || i_col >= tab.cols.len() as i32 {
        crate::vdbe::mem::aff::INTEGER
    } else {
        tab.cols[i_col as usize].affinity
    }
}

/// `comparisonAffinity`
pub fn comparison_affinity(p: &Parse, e: &Expr) -> u8 {
    let mut aff = expr_affinity(p.db, e.left.as_deref().expect("an operand"));
    if let Some(r) = e.right.as_deref() {
        aff = super::exprcode::compare_affinity(p, r, aff);
    } else if let Some(s) = e.select() {
        let x = s
            .e_list
            .as_ref()
            .and_then(|l| l.a[0].expr.as_deref())
            .expect("a column");
        aff = super::exprcode::compare_affinity(p, x, aff);
    } else if aff == 0 {
        aff = crate::vdbe::mem::aff::BLOB;
    }
    aff
}

/// `sqlite3IndexAffinityOk`
pub fn index_affinity_ok(p: &Parse, e: &Expr, idx_aff: u8) -> bool {
    use crate::vdbe::mem::aff;
    let a = comparison_affinity(p, e);
    if a < aff::TEXT {
        return true;
    }
    if a == aff::TEXT {
        return idx_aff == aff::TEXT;
    }
    idx_aff >= aff::NUMERIC
}

/// The collation name of `sqlite3ExprCompareCollSeq` (BINARY when there
/// is none).
fn compare_coll_name(p: &mut Parse, e: &Expr) -> Vec<u8> {
    super::exprcode::expr_compare_coll(p, e)
        .map_or_else(|| b"BINARY".to_vec(), |c| c.name.as_bytes().to_vec())
}

/// `indexInAffinityOk`
fn index_in_affinity_ok(p: &mut Parse, t: &WhereTerm, idx_aff: u8) -> Option<Vec<u8>> {
    let x = &t.expr;
    let left = x.left.as_deref().expect("an operand");
    if super::exprcode::is_vector(left) {
        let f = (t.i_field - 1) as usize;
        let mut tmp = Expr::new(tk::EQ);
        tmp.left = left.list().and_then(|l| l.a[f].expr.clone());
        tmp.right = x
            .select()
            .and_then(|s| s.e_list.as_ref())
            .and_then(|l| l.a[f].expr.clone());
        if index_affinity_ok(p, &tmp, idx_aff) {
            return Some(compare_coll_name(p, &tmp));
        }
        return None;
    }
    if index_affinity_ok(p, x, idx_aff) {
        return Some(compare_coll_name(p, x));
    }
    None
}

/// `whereRightSubexprIsColumn`
fn right_subexpr_is_column(e: &Expr) -> Option<&Expr> {
    let r = super::expr::skip_collate_and_likely(e.right.as_deref()?);
    (r.op == tk::COLUMN && !r.has(ep::FIXED_COL)).then_some(r)
}

#[allow(missing_debug_implementations)]
/// `WhereScan`: the terms that constrain one column, through the
/// columns it is known to equal.
pub struct WhereScan<'w> {
    chain: &'w [&'w WhereClause],
    cur: usize,
    k: usize,
    coll_name: Option<Vec<u8>>,
    idx_expr: Option<&'w Expr>,
    op_mask: u16,
    idxaff: u8,
    /// `iEquiv`
    pub i_equiv: usize,
    n_equiv: usize,
    ai_cur: [i32; 11],
    ai_column: [i32; 11],
}

impl<'w> WhereScan<'w> {
    /// `whereScanInit`: the first term (and the scan, for the others).
    pub fn init(
        p: &mut Parse,
        chain: &'w [&'w WhereClause],
        i_cur: i32,
        i_column: i32,
        op_mask: u16,
        idx: Option<(&'w Table, &'w Index)>,
    ) -> (WhereScan<'w>, Option<TermRef>) {
        let mut s = WhereScan {
            chain,
            cur: 0,
            k: 0,
            coll_name: None,
            idx_expr: None,
            op_mask,
            idxaff: 0,
            i_equiv: 1,
            n_equiv: 1,
            ai_cur: [0; 11],
            ai_column: [0; 11],
        };
        s.ai_cur[0] = i_cur;
        let mut i_column = i_column;
        if let Some((tab, idx)) = idx {
            let j = i_column as usize;
            i_column = i32::from(idx.ai_column[j]);
            if i_column == i32::from(tab.i_pkey) {
                i_column = XN_ROWID;
            } else if i_column >= 0 {
                s.idxaff = tab.cols[i_column as usize].affinity;
                s.coll_name = Some(idx.coll[j].clone());
            } else if i_column == XN_EXPR {
                let e = idx
                    .col_expr
                    .as_deref()
                    .and_then(|l| l.a[j].expr.as_deref())
                    .expect("an expression");
                s.idx_expr = Some(e);
                s.coll_name = Some(idx.coll[j].clone());
                s.ai_column[0] = XN_EXPR;
                s.idxaff = super::exprinfo::expr_affinity_tab(tab, e);
                let t = s.next(p);
                return (s, t);
            }
        } else if i_column == XN_EXPR {
            return (s, None);
        }
        s.ai_column[0] = i_column;
        let t = s.next(p);
        (s, t)
    }

    /// The term of a result.
    pub fn term(&self, t: TermRef) -> &'w WhereTerm {
        &self.chain[usize::from(t.c)].a[usize::from(t.i)]
    }

    /// `whereScanNext`
    pub fn next(&mut self, p: &mut Parse) -> Option<TermRef> {
        let mut wc = self.cur;
        let mut k = self.k;
        loop {
            let i_column = self.ai_column[self.i_equiv - 1];
            let i_cur = self.ai_cur[self.i_equiv - 1];
            loop {
                let clause = self.chain[wc];
                while k < clause.a.len() {
                    let t = &clause.a[k];
                    let ki = k;
                    k += 1;
                    if !(t.left_cursor == i_cur
                        && t.left_column == i_column
                        && (i_column != XN_EXPR
                            || expr_compare(
                                Some(super::build::skip_collate(
                                    t.expr.left.as_deref().expect("an operand"),
                                )),
                                self.idx_expr.map(super::build::skip_collate),
                                i_cur,
                            ) == 0)
                        && (self.i_equiv <= 1 || !t.expr.has(ep::OUTER_ON)))
                    {
                        continue;
                    }
                    if t.e_operator & wo::EQUIV != 0 && self.n_equiv < 11 {
                        if let Some(x) = right_subexpr_is_column(&t.expr) {
                            let (xt, xc) = (x.i_table, i32::from(x.i_column));
                            let found = (0..self.n_equiv)
                                .any(|j| self.ai_cur[j] == xt && self.ai_column[j] == xc);
                            if !found {
                                self.ai_cur[self.n_equiv] = xt;
                                self.ai_column[self.n_equiv] = xc;
                                self.n_equiv += 1;
                            }
                        }
                    }
                    if t.e_operator & self.op_mask != 0 {
                        if let Some(cn) = &self.coll_name {
                            if t.e_operator & wo::ISNULL == 0 {
                                let z = if t.e_operator & wo::IN != 0 {
                                    match index_in_affinity_ok(p, t, self.idxaff) {
                                        Some(z) => z,
                                        None => continue,
                                    }
                                } else {
                                    if !index_affinity_ok(p, &t.expr, self.idxaff) {
                                        continue;
                                    }
                                    compare_coll_name(p, &t.expr)
                                };
                                if crate::util::strings::str_icmp(&z, cn) != 0 {
                                    continue;
                                }
                            }
                        }
                        if t.e_operator & (wo::EQ | wo::IS) != 0 {
                            if let Some(x) = t.expr.right.as_deref() {
                                if x.op == tk::COLUMN
                                    && x.i_table == self.ai_cur[0]
                                    && i32::from(x.i_column) == self.ai_column[0]
                                {
                                    continue;
                                }
                            }
                        }
                        self.cur = wc;
                        self.k = k;
                        return Some(TermRef {
                            c: wc as u8,
                            i: ki as u16,
                        });
                    }
                }
                wc += 1;
                k = 0;
                if wc >= self.chain.len() {
                    break;
                }
            }
            if self.i_equiv >= self.n_equiv {
                break;
            }
            wc = 0;
            k = 0;
            self.i_equiv += 1;
        }
        self.cur = wc.min(self.chain.len() - 1);
        self.k = self.chain[self.cur].a.len();
        None
    }
}

/// `sqlite3WhereFindTerm`
pub fn find_term(
    p: &mut Parse,
    chain: &[&WhereClause],
    i_cur: i32,
    i_column: i32,
    not_ready: Bitmask,
    op: u16,
    idx: Option<(&Table, &Index)>,
) -> Option<TermRef> {
    let (mut s, mut t) = WhereScan::init(p, chain, i_cur, i_column, op, idx);
    let op = op & (wo::EQ | wo::IS);
    let mut result = None;
    while let Some(r) = t {
        let term = s.term(r);
        if term.prereq_right & not_ready == 0 {
            if term.prereq_right == 0 && term.e_operator & op != 0 {
                return Some(r);
            }
            if result.is_none() {
                result = Some(r);
            }
        }
        t = s.next(p);
    }
    result
}

/// `findIndexCol`
fn find_index_col(
    p: &mut Parse,
    list: &ExprList,
    i_base: i32,
    idx: &Index,
    i_col: usize,
) -> Option<usize> {
    for (i, it) in list.a.iter().enumerate() {
        let e = it.expr.as_deref().expect("an expression");
        let x = super::expr::skip_collate_and_likely(e);
        if (x.op == tk::COLUMN || x.op == tk::AGG_COLUMN)
            && x.i_column == idx.ai_column[i_col]
            && x.i_table == i_base
        {
            let c = super::codegen::expr_nn_coll(p, e);
            if crate::util::strings::str_icmp(c.name.as_bytes(), &idx.coll[i_col]) == 0 {
                return Some(i);
            }
        }
    }
    None
}

/// `indexColumnNotNull`
fn index_column_not_null(tab: &Table, idx: &Index, i_col: usize) -> bool {
    let j = i32::from(idx.ai_column[i_col]);
    if j >= 0 {
        tab.cols[j as usize].not_null != 0
    } else {
        j == -1
    }
}

/// `isDistinctRedundant`
fn is_distinct_redundant(p: &mut Parse, ctx: &WhereCtx, distinct: &ExprList) -> bool {
    if ctx.src.a.len() != 1 {
        return false;
    }
    let i_base = ctx.src.a[0].i_cursor;
    let tab = &ctx.tabs[0];
    for it in &distinct.a {
        let Some(e) = it.expr.as_deref() else {
            continue;
        };
        let x = super::expr::skip_collate_and_likely(e);
        if (x.op == tk::COLUMN || x.op == tk::AGG_COLUMN) && x.i_table == i_base && x.i_column < 0 {
            return true;
        }
    }
    let chain = [&ctx.wc];
    for idx in &tab.indexes {
        if !idx.is_unique() || idx.part_idx_where.is_some() {
            continue;
        }
        let mut i = 0;
        while i < usize::from(idx.n_key_col) {
            if find_term(p, &chain, i_base, i as i32, !0, wo::EQ, Some((tab, idx))).is_none() {
                if find_index_col(p, distinct, i_base, idx, i).is_none() {
                    break;
                }
                if !index_column_not_null(tab, idx, i) {
                    break;
                }
            }
            i += 1;
        }
        if i == usize::from(idx.n_key_col) {
            return true;
        }
    }
    false
}

/// `constraintCompatibleWithOuterJoin`
pub fn constraint_compatible_with_outer_join(t: &WhereTerm, i_cursor: i32, jointype: u8) -> bool {
    if !t.expr.has(ep::OUTER_ON | ep::INNER_ON) || t.expr.w != i_cursor {
        return false;
    }
    !(jointype & (jt::LEFT | jt::RIGHT) != 0 && t.expr.has(ep::INNER_ON))
}

/// `columnIsGoodIndexCandidate`
fn column_is_good_index_candidate(tab: &Table, i_col: i32) -> bool {
    for idx in &tab.indexes {
        for j in 0..usize::from(idx.n_key_col) {
            if i32::from(idx.ai_column[j]) == i_col {
                if j == 0 {
                    return false;
                }
                if idx.has_stat1 && idx.ai_row_log_est[j + 1] > 20 {
                    return false;
                }
                break;
            }
        }
    }
    true
}

/// `termCanDriveIndex`
pub fn term_can_drive_index(
    p: &Parse,
    t: &WhereTerm,
    ctx: &WhereCtx,
    i_src: usize,
    not_ready: Bitmask,
) -> bool {
    let src = &ctx.src.a[i_src];
    if t.left_cursor != src.i_cursor {
        return false;
    }
    if t.e_operator & (wo::EQ | wo::IS) == 0 {
        return false;
    }
    if src.fg.jointype & (jt::LEFT | jt::LTORJ | jt::RIGHT) != 0
        && !constraint_compatible_with_outer_join(t, src.i_cursor, src.fg.jointype)
    {
        return false;
    }
    if t.prereq_right & not_ready != 0 {
        return false;
    }
    let left_col = t.left_column;
    if left_col < 0 {
        return false;
    }
    let tab = &ctx.tabs[i_src];
    let aff = tab.cols[left_col as usize].affinity;
    if !index_affinity_ok(p, &t.expr, aff) {
        return false;
    }
    column_is_good_index_candidate(tab, left_col)
}

/// `whereRangeAdjust`
fn range_adjust(t: Option<&WhereTerm>, n_new: LogEst) -> LogEst {
    let mut n = n_new;
    if let Some(t) = t {
        if t.truth_prob.get() <= 0 {
            n += t.truth_prob.get();
        } else if t.flags() & term::VNULL == 0 {
            n -= 20;
        }
    }
    n
}

/// `whereRangeScanEst` (without `SQLITE_ENABLE_STAT4`)
fn range_scan_est(lower: Option<&WhereTerm>, upper: Option<&WhereTerm>, l: &mut WhereLoop) {
    let mut n_out = i32::from(l.n_out);
    let mut n_new = range_adjust(lower, l.n_out);
    n_new = range_adjust(upper, n_new);
    if lower.is_some_and(|t| t.truth_prob.get() > 0)
        && upper.is_some_and(|t| t.truth_prob.get() > 0)
    {
        n_new -= 20;
    }
    n_out -= i32::from(lower.is_some()) + i32::from(upper.is_some());
    if n_new < 10 {
        n_new = 10;
    }
    if i32::from(n_new) < n_out {
        n_out = i32::from(n_new);
    }
    l.n_out = n_out as LogEst;
}

/// `whereLoopCheaperProperSubset`
fn cheaper_proper_subset(x: &WhereLoop, y: &WhereLoop) -> bool {
    if x.r_run > y.r_run && x.n_out > y.n_out {
        return false;
    }
    if x.n_eq < y.n_eq && x.index.same(&y.index) && x.n_skip == 0 && y.n_skip == 0 {
        return true;
    }
    if x.n_l_term() as i32 - i32::from(x.n_skip) >= y.n_l_term() as i32 - i32::from(y.n_skip) {
        return false;
    }
    if y.n_skip > x.n_skip {
        return false;
    }
    for t in x.l_term.iter().rev() {
        let Some(t) = t else { continue };
        if !y.l_term.iter().any(|u| u.as_ref() == Some(t)) {
            return false;
        }
    }
    !(x.flags() & ws::IDX_ONLY != 0 && y.flags() & ws::IDX_ONLY == 0)
}

/// `whereLoopAdjustCost`
fn adjust_cost(loops: &[WhereLoop], tmpl: &mut WhereLoop) {
    if tmpl.flags() & ws::INDEXED == 0 {
        return;
    }
    for p in loops {
        if p.i_tab != tmpl.i_tab || p.flags() & ws::INDEXED == 0 {
            continue;
        }
        if cheaper_proper_subset(p, tmpl) {
            tmpl.r_run = p.r_run.min(tmpl.r_run);
            tmpl.n_out = (p.n_out - 1).min(tmpl.n_out);
        } else if cheaper_proper_subset(tmpl, p) {
            tmpl.r_run = p.r_run.max(tmpl.r_run);
            tmpl.n_out = (p.n_out + 1).max(tmpl.n_out);
        }
    }
}

/// `whereLoopFindLesser`: from `start`, the position to put the template
/// at (`Some(len)` to append), or `None` if a loop as good exists.
fn find_lesser(loops: &[WhereLoop], start: usize, t: &WhereLoop) -> Option<usize> {
    for (i, p) in loops.iter().enumerate().skip(start) {
        if p.i_tab != t.i_tab || p.i_sort_idx != t.i_sort_idx {
            continue;
        }
        if p.flags() & ws::AUTO_INDEX != 0
            && t.n_skip == 0
            && t.flags() & ws::INDEXED != 0
            && t.flags() & ws::COLUMN_EQ != 0
            && (p.prereq & t.prereq) == t.prereq
        {
            return Some(i);
        }
        if (p.prereq & t.prereq) == p.prereq
            && p.r_setup <= t.r_setup
            && p.r_run <= t.r_run
            && p.n_out <= t.n_out
        {
            return None;
        }
        if (p.prereq & t.prereq) == t.prereq && p.r_run >= t.r_run && p.n_out >= t.n_out {
            return Some(i);
        }
    }
    Some(loops.len())
}

/// The state of `whereLoopAddAll` and what it calls (`WhereLoopBuilder`
/// and `pWInfo->pLoops`).
pub struct Planner<'r, 'a, 'w> {
    /// `pParse`
    pub p: &'r mut Parse<'a>,
    /// The FROM and WHERE clauses.
    pub ctx: &'w WhereCtx,
    /// `pLoops`
    pub loops: Vec<WhereLoop>,
    /// `iPlanLimit`
    pub plan_limit: u32,
    /// `bldFlags1`
    pub bld_flags1: u8,
    /// The FROM items whose tables get `TF_MaybeReanalyze` (C sets the
    /// flag on the schema's table at once; here the planner sees copies).
    pub reanalyze: Bitmask,
    /// `mUnusable` of the table whose loops are being added (for the
    /// virtual tables in OR clauses).
    pub m_unusable: Bitmask,
}

/// `SQLITE_BLDF1_INDEXED`
const BLDF1_INDEXED: u8 = 1;
/// `SQLITE_BLDF1_UNIQUE`
const BLDF1_UNIQUE: u8 = 2;

impl std::fmt::Debug for Planner<'_, '_, '_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Planner")
            .field("loops", &self.loops)
            .finish()
    }
}

impl<'w> Planner<'_, '_, 'w> {
    /// `whereLoopInsert`
    pub(super) fn insert(&mut self, tmpl: &mut WhereLoop, or_set: Option<&mut WhereOrSet>) -> bool {
        if self.plan_limit == 0 {
            if let Some(s) = or_set {
                s.a.clear();
            }
            return false;
        }
        self.plan_limit -= 1;
        adjust_cost(&self.loops, tmpl);
        if let Some(s) = or_set {
            if !tmpl.l_term.is_empty() {
                or_insert(s, tmpl.prereq, tmpl.r_run, tmpl.n_out);
            }
            return true;
        }
        let Some(at) = find_lesser(&self.loops, 0, tmpl) else {
            return true;
        };
        let mut l = tmpl.clone();
        if let Some(x) = self.ctx.index(usize::from(l.i_tab), &l.index) {
            if x.idx_type == idxtype::IPK {
                l.index = IdxRef::None;
            }
        }
        if at == self.loops.len() {
            self.loops.push(l);
        } else {
            // Delete the other loops the template is better than.
            let mut tail = at + 1;
            while tail < self.loops.len() {
                match find_lesser(&self.loops, tail, tmpl) {
                    Some(i) if i < self.loops.len() => {
                        self.loops.remove(i);
                        tail = i;
                    }
                    _ => break,
                }
            }
            self.loops[at] = l;
        }
        true
    }

    /// `whereLoopOutputAdjust`
    fn output_adjust(&mut self, wc: &WhereClause, l: &mut WhereLoop, n_row: LogEst) {
        let not_allowed = !(l.prereq | l.mask_self);
        let mut i_reduce: LogEst = 0;
        if self.ctx.src.a.len() <= 1 && self.ctx.order_by.is_none() {
            return;
        }
        for (ti, t) in wc.a.iter().enumerate().take(wc.n_base) {
            if t.prereq_all & not_allowed != 0
                || t.prereq_all & l.mask_self == 0
                || t.flags() & term::VIRTUAL != 0
            {
                continue;
            }
            let mut found = false;
            for x in l.l_term.iter().rev() {
                let Some(x) = x else { continue };
                // (Loops here refer to the main clause.)
                if x.c != 0 {
                    continue;
                }
                let xt = &wc.a[usize::from(x.i)];
                if usize::from(x.i) == ti || (xt.i_parent >= 0 && xt.i_parent as usize == ti) {
                    found = true;
                    break;
                }
            }
            if found {
                continue;
            }
            self.p.progress_check();
            if l.mask_self == t.prereq_all
                && (t.e_operator & 0x3f != 0
                    || self.ctx.src.a[usize::from(l.i_tab)].fg.jointype & (jt::LEFT | jt::LTORJ)
                        == 0)
            {
                l.add_flags(ws::SELFCULL);
            }
            if t.truth_prob.get() <= 0 {
                l.n_out += t.truth_prob.get();
            } else {
                let o = &t.expr;
                l.n_out -= 1;
                // (TERM_HIGHTRUTH is 0 without SQLITE_ENABLE_STAT4.)
                if t.e_operator & (wo::EQ | wo::IS) != 0 {
                    let k = match super::exprinfo::expr_is_integer_p(
                        o.right.as_deref().expect("an operand"),
                        self.p,
                        true,
                    ) {
                        Some(k) if (-1..=1).contains(&k) => 10,
                        _ => 20,
                    };
                    if i_reduce < k {
                        t.set_flags(term::HEURTRUTH);
                        i_reduce = k;
                    }
                } else if o.has(ep::INFIX_FUNC) && o.op == tk::FUNCTION {
                    let name = o.token.as_deref().unwrap_or_default();
                    let e_op = like_operator(name);
                    if e_op > 0 {
                        let rhs = o.list().expect("arguments").a[0]
                            .expr
                            .as_deref()
                            .expect("a pattern");
                        let sz = est_like_pattern_length(rhs, e_op == LIKE_OP);
                        if sz > 0 {
                            l.n_out -= (sz * 2) as LogEst;
                        }
                    }
                }
            }
        }
        if l.n_out > n_row - i_reduce {
            l.n_out = n_row - i_reduce;
        }
    }
}

/// `SQLITE_INDEX_CONSTRAINT_LIKE`
const LIKE_OP: u8 = 65;

/// `sqlite3ExprIsLikeOperator`
pub(super) fn like_operator(name: &[u8]) -> u8 {
    for (z, op) in [
        (&b"match"[..], 64u8),
        (b"glob", 66),
        (b"like", 65),
        (b"regexp", 67),
    ] {
        if crate::util::strings::str_icmp(name, z) == 0 {
            return op;
        }
    }
    0
}

/// `estLikePatternLength`
fn est_like_pattern_length(e: &Expr, is_like: bool) -> usize {
    fn walk(e: &Expr, is_like: bool, sz: &mut usize) {
        if e.op == tk::STRING {
            let (c1, c2, c3) = if is_like {
                (b'%', b'_', 0)
            } else {
                (b'*', b'?', b'[')
            };
            let z = e.token.as_deref().unwrap_or_default();
            let mut n = 0;
            let mut i = 0;
            while i < z.len() && z[i] != 0 {
                let c = z[i];
                i += 1;
                if c == c3 {
                    if i < z.len() {
                        i += 1;
                    }
                    while i < z.len() && z[i] != b']' {
                        i += 1;
                    }
                } else if c != c1 && c != c2 {
                    n += 1;
                }
            }
            if n > *sz {
                *sz = n;
            }
        }
        if e.has(ep::TOKEN_ONLY | ep::LEAF) {
            return;
        }
        for x in [e.left.as_deref(), e.right.as_deref()]
            .into_iter()
            .flatten()
        {
            walk(x, is_like, sz);
        }
        if let Some(l) = e.list() {
            for x in l.a.iter().filter_map(|i| i.expr.as_deref()) {
                walk(x, is_like, sz);
            }
        }
    }
    let mut sz = 0;
    walk(e, is_like, &mut sz);
    sz
}

/// The identity of a term's expression (C compares `pExpr` pointers): the
/// slices of a vector IN share the IN's.
fn expr_id(chain: &[&WhereClause], t: TermRef) -> (u8, u16) {
    let term = &chain[usize::from(t.c)].a[usize::from(t.i)];
    if term.flags() & term::SLICE != 0
        && term.i_field > 0
        && term.expr.op == tk::IN
        && term.i_parent >= 0
    {
        (t.c, term.i_parent as u16)
    } else {
        (t.c, t.i)
    }
}

/// `whereRangeVectorLen`
fn range_vector_len(
    p: &mut Parse,
    i_cur: i32,
    tab: &Table,
    idx: &Index,
    n_eq: usize,
    t: &WhereTerm,
) -> u16 {
    let e = &t.expr;
    let left = e.left.as_deref().expect("an operand");
    let n_cmp = super::exprcode::expr_vector_size(left).min(usize::from(idx.n_column) - n_eq);
    let mut i = 1;
    while i < n_cmp {
        let lhs = left.list().expect("a vector").a[i]
            .expr
            .as_deref()
            .expect("a field");
        let r = e.right.as_deref().expect("an operand");
        let rhs = match r.select() {
            Some(s) => s.e_list.as_ref().and_then(|l| l.a[i].expr.as_deref()),
            None => r.list().and_then(|l| l.a[i].expr.as_deref()),
        }
        .expect("a field");
        if lhs.op != tk::COLUMN
            || lhs.i_table != i_cur
            || lhs.i_column != idx.ai_column[i + n_eq]
            || idx.sort_order[i + n_eq] != idx.sort_order[n_eq]
        {
            break;
        }
        let aff = super::exprcode::compare_affinity(p, rhs, expr_affinity(p.db, lhs));
        let idxaff = table_column_affinity(tab, i32::from(lhs.i_column));
        if aff != idxaff {
            break;
        }
        let (a, b) = if e.has(ep::COMMUTED) {
            (rhs, lhs)
        } else {
            (lhs, rhs)
        };
        let Some(c) = super::exprcode::binary_compare_coll(p, a, Some(b)) else {
            break;
        };
        if crate::util::strings::str_icmp(c.name.as_bytes(), &idx.coll[i + n_eq]) != 0 {
            break;
        }
        i += 1;
    }
    i as u16
}

impl<'w> Planner<'_, '_, 'w> {
    /// `whereLoopAddBtreeIndex`
    #[allow(clippy::too_many_lines)]
    fn add_btree_index<'s>(
        &mut self,
        chain: &'s [&'s WhereClause],
        mut or_set: Option<&mut WhereOrSet>,
        new: &mut WhereLoop,
        i_src: usize,
        probe: &'s IdxRef,
        n_in_mul: LogEst,
    ) -> bool
    where
        'w: 's,
    {
        let ctx = self.ctx;
        if self.p.n_err > 0 {
            return false;
        }
        let src = &ctx.src.a[i_src];
        let tab = &ctx.tabs[i_src];
        let idx = ctx.index(i_src, probe).expect("an index");
        let mut op_mask = if new.flags() & ws::BTM_LIMIT != 0 {
            wo::LT | wo::LE
        } else {
            wo::EQ | wo::IN | wo::GT | wo::GE | wo::LT | wo::LE | wo::ISNULL | wo::IS
        };
        if idx.b_unordered {
            op_mask &= !(wo::GT | wo::GE | wo::LT | wo::LE);
        }
        let saved_n_eq = new.n_eq;
        let saved_n_btm = new.n_btm;
        let saved_n_top = new.n_top;
        let saved_n_skip = new.n_skip;
        let saved_n_l_term = new.l_term.len();
        let saved_ws = new.flags();
        let saved_prereq = new.prereq;
        let saved_n_out = new.n_out;
        let (mut scan, mut cur) = WhereScan::init(
            self.p,
            chain,
            src.i_cursor,
            i32::from(saved_n_eq),
            op_mask,
            Some((tab, idx)),
        );
        new.r_setup = 0;
        let r_size = idx.ai_row_log_est[0];
        let r_log_size = est_log(r_size);
        let mut ok = true;
        while ok {
            let Some(tr) = cur else { break };
            let t = scan.term(tr);
            let e_op = t.e_operator;
            let mut n_in: LogEst = 0;
            let next = |s: &mut WhereScan<'s>, p: &mut Parse| s.next(p);
            if (e_op == wo::ISNULL || t.flags() & term::VNULL != 0)
                && index_column_not_null(tab, idx, usize::from(saved_n_eq))
            {
                cur = next(&mut scan, self.p);
                continue;
            }
            if t.prereq_right & new.mask_self != 0 {
                cur = next(&mut scan, self.p);
                continue;
            }
            if t.flags() & term::LIKEOPT != 0 && t.e_operator == wo::LT {
                cur = next(&mut scan, self.p);
                continue;
            }
            if src.fg.jointype & (jt::LEFT | jt::LTORJ | jt::RIGHT) != 0
                && !constraint_compatible_with_outer_join(t, src.i_cursor, src.fg.jointype)
            {
                cur = next(&mut scan, self.p);
                continue;
            }
            if idx.is_unique() && i32::from(saved_n_eq) == i32::from(idx.n_key_col) - 1 {
                self.bld_flags1 |= BLDF1_UNIQUE;
            } else {
                self.bld_flags1 |= BLDF1_INDEXED;
            }
            new.set_flags(saved_ws);
            new.n_eq = saved_n_eq;
            new.n_btm = saved_n_btm;
            new.n_top = saved_n_top;
            new.l_term.truncate(saved_n_l_term);
            new.l_term.push(Some(tr));
            new.prereq = (saved_prereq | t.prereq_right) & !new.mask_self;
            let mut btm: Option<&WhereTerm> = None;
            let mut top: Option<&WhereTerm> = None;
            if e_op & wo::IN != 0 {
                let e = &t.expr;
                if e.select().is_some() {
                    n_in = 46;
                    let mut redundant = false;
                    let id = expr_id(chain, tr);
                    for x in new.l_term[..new.l_term.len() - 1].iter().flatten() {
                        if expr_id(chain, *x) == id {
                            n_in = 0;
                            if scan.term(*x).i_field == t.i_field {
                                redundant = true;
                            }
                        }
                    }
                    if redundant {
                        new.l_term.pop();
                        cur = next(&mut scan, self.p);
                        continue;
                    }
                } else if let Some(l) = e.list() {
                    if !l.a.is_empty() {
                        n_in = log_est(l.a.len() as u64);
                    }
                }
                if idx.has_stat1 && r_log_size >= 10 {
                    let m = idx.ai_row_log_est[usize::from(saved_n_eq)];
                    let log_k = est_log(n_in);
                    let x = m + log_k + 10 - (n_in + r_log_size);
                    if x >= 0 {
                    } else if n_in_mul < 2 && self.p.db.opt_enabled(opt::SEEK_SCAN) {
                        new.add_flags(ws::IN_SEEKSCAN);
                    } else {
                        cur = next(&mut scan, self.p);
                        continue;
                    }
                }
                new.add_flags(ws::COLUMN_IN);
            } else if e_op & (wo::EQ | wo::IS) != 0 {
                let i_col = i32::from(idx.ai_column[usize::from(saved_n_eq)]);
                new.add_flags(ws::COLUMN_EQ);
                if i_col == XN_ROWID
                    || (i_col >= 0
                        && n_in_mul == 0
                        && i32::from(saved_n_eq) == i32::from(idx.n_key_col) - 1)
                {
                    if i_col == XN_ROWID
                        || idx.uniq_not_null
                        || (idx.n_key_col == 1 && idx.on_error != 0 && e_op & wo::EQ != 0)
                    {
                        new.add_flags(ws::ONEROW);
                    } else {
                        new.add_flags(ws::UNQ_WANTED);
                    }
                }
                if scan.i_equiv > 1 {
                    new.add_flags(ws::TRANSCONS);
                }
            } else if e_op & wo::ISNULL != 0 {
                new.add_flags(ws::COLUMN_NULL);
            } else {
                let n_vec =
                    range_vector_len(self.p, src.i_cursor, tab, idx, usize::from(saved_n_eq), t);
                if e_op & (wo::GT | wo::GE) != 0 {
                    new.add_flags(ws::COLUMN_RANGE | ws::BTM_LIMIT);
                    new.n_btm = n_vec;
                    btm = Some(t);
                    top = None;
                    if t.flags() & term::LIKEOPT != 0 {
                        let tt = TermRef {
                            c: tr.c,
                            i: tr.i + 1,
                        };
                        top = Some(scan.term(tt));
                        new.l_term.push(Some(tt));
                        new.add_flags(ws::TOP_LIMIT);
                        new.n_top = 1;
                    }
                } else {
                    new.add_flags(ws::COLUMN_RANGE | ws::TOP_LIMIT);
                    new.n_top = n_vec;
                    top = Some(t);
                    btm = if new.flags() & ws::BTM_LIMIT != 0 {
                        let b = new.l_term[new.l_term.len() - 2].expect("a term");
                        Some(scan.term(b))
                    } else {
                        None
                    };
                }
            }
            if new.flags() & ws::COLUMN_RANGE != 0 {
                range_scan_est(btm, top, new);
            } else {
                new.n_eq += 1;
                let n_eq = usize::from(new.n_eq);
                if t.truth_prob.get() <= 0 && idx.ai_column[usize::from(saved_n_eq)] >= 0 {
                    new.n_out += t.truth_prob.get();
                    new.n_out -= n_in;
                } else {
                    new.n_out += idx.ai_row_log_est[n_eq] - idx.ai_row_log_est[n_eq - 1];
                    if e_op & wo::ISNULL != 0 {
                        new.n_out += 10;
                    }
                }
            }
            let mut r_cost_idx = if idx.idx_type == idxtype::IPK {
                new.n_out + 16
            } else {
                (i32::from(new.n_out)
                    + 1
                    + (15 * i32::from(idx.sz_idx_row)) / i32::from(tab.sz_tab_row))
                    as LogEst
            };
            r_cost_idx = log_est_add(r_log_size, r_cost_idx);
            new.r_run = r_cost_idx;
            if new.flags() & (ws::IDX_ONLY | ws::IPK | ws::EXPRIDX) == 0 {
                new.r_run = log_est_add(new.r_run, new.n_out + 16);
            }
            let n_out_unadjusted = new.n_out;
            new.r_run += n_in_mul + n_in;
            new.n_out += n_in_mul + n_in;
            self.output_adjust(chain[0], new, r_size);
            if src.fg.from_exists {
                new.n_out = 0;
            }
            ok = self.insert(new, or_set.as_deref_mut());
            if new.flags() & ws::COLUMN_RANGE != 0 {
                new.n_out = saved_n_out;
            } else {
                new.n_out = n_out_unadjusted;
            }
            if new.flags() & ws::TOP_LIMIT == 0
                && new.n_eq < idx.n_column
                && (new.n_eq < idx.n_key_col || idx.idx_type != idxtype::PRIMARYKEY)
            {
                if new.n_eq > 3 {
                    self.p.progress_check();
                }
                self.add_btree_index(
                    chain,
                    or_set.as_deref_mut(),
                    new,
                    i_src,
                    probe,
                    n_in_mul + n_in,
                );
            }
            new.n_out = saved_n_out;
            cur = next(&mut scan, self.p);
        }
        new.prereq = saved_prereq;
        new.n_eq = saved_n_eq;
        new.n_btm = saved_n_btm;
        new.n_top = saved_n_top;
        new.n_skip = saved_n_skip;
        new.set_flags(saved_ws);
        new.n_out = saved_n_out;
        new.l_term.truncate(saved_n_l_term);
        if saved_n_eq == saved_n_skip
            && usize::from(saved_n_eq) + 1 < usize::from(idx.n_key_col)
            && usize::from(saved_n_eq) == new.l_term.len()
            && !idx.no_skip_scan
            && idx.has_stat1
            && self.p.db.opt_enabled(opt::SKIP_SCAN)
            && idx.ai_row_log_est[usize::from(saved_n_eq) + 1] >= 42
            && !src.fg.from_exists
        {
            new.n_eq += 1;
            new.n_skip += 1;
            new.l_term.push(None);
            new.add_flags(ws::SKIPSCAN);
            let mut n_iter = idx.ai_row_log_est[usize::from(saved_n_eq)]
                - idx.ai_row_log_est[usize::from(saved_n_eq) + 1];
            new.n_out -= n_iter;
            n_iter += 5;
            self.add_btree_index(chain, or_set, new, i_src, probe, n_iter + n_in_mul);
            new.n_out = saved_n_out;
            new.n_eq = saved_n_eq;
            new.n_skip = saved_n_skip;
            new.set_flags(saved_ws);
            new.l_term.truncate(saved_n_l_term);
        }
        ok
    }
}

/// `indexMightHelpWithOrderBy`
fn index_might_help_with_order_by(ctx: &WhereCtx, idx: &Index, i_cursor: i32) -> bool {
    if idx.b_unordered {
        return false;
    }
    let Some(ob) = ctx.order_by.as_deref() else {
        return false;
    };
    for it in &ob.a {
        let Some(e) = it.expr.as_deref() else {
            continue;
        };
        let e = super::expr::skip_collate_and_likely(e);
        if (e.op == tk::COLUMN || e.op == tk::AGG_COLUMN) && e.i_table == i_cursor {
            if e.i_column < 0 {
                return true;
            }
            for jj in 0..usize::from(idx.n_key_col) {
                if e.i_column == idx.ai_column[jj] {
                    return true;
                }
            }
        } else if let Some(ce) = idx.col_expr.as_deref() {
            for jj in 0..usize::from(idx.n_key_col) {
                if i32::from(idx.ai_column[jj]) != XN_EXPR {
                    continue;
                }
                if expr_compare(
                    Some(super::build::skip_collate(e)),
                    ce.a[jj].expr.as_deref().map(super::build::skip_collate),
                    i_cursor,
                ) == 0
                {
                    return true;
                }
            }
        }
    }
    false
}

/// `whereUsablePartialIndex`
fn usable_partial_index(
    c: &super::exprinfo::VarCtx,
    i_tab: i32,
    jointype: u8,
    wc: &WhereClause,
    w: &Expr,
) -> bool {
    if jointype & jt::LTORJ != 0 {
        return false;
    }
    let mut w = w;
    while w.op == tk::AND {
        if !usable_partial_index(
            c,
            i_tab,
            jointype,
            wc,
            w.left.as_deref().expect("an operand"),
        ) {
            return false;
        }
        w = w.right.as_deref().expect("an operand");
    }
    for t in &wc.a {
        let e = &t.expr;
        if (!e.has(ep::OUTER_ON) || e.w == i_tab)
            && (jointype & jt::OUTER == 0 || e.has(ep::OUTER_ON))
            && super::exprinfo::expr_implies_expr_v(Some(c), e, w, i_tab)
            && !super::exprinfo::expr_implies_expr_v(Some(c), e, w, -1)
            && t.flags() & term::VNULL == 0
        {
            return true;
        }
    }
    false
}

/// `exprIsCoveredByIndex`
fn expr_is_covered_by_index(e: &Expr, idx: &Index, i_tab_cur: i32) -> bool {
    for i in 0..usize::from(idx.n_column) {
        if i32::from(idx.ai_column[i]) == XN_EXPR
            && expr_compare(
                Some(e),
                idx.col_expr.as_deref().and_then(|l| l.a[i].expr.as_deref()),
                i_tab_cur,
            ) == 0
        {
            return true;
        }
    }
    false
}

/// `whereIsCoveringIndex`
fn is_covering_index(ctx: &WhereCtx, idx: &Index, i_tab_cur: i32) -> u32 {
    if !ctx.has_select {
        return 0;
    }
    if !idx.b_has_expr {
        let any = (0..usize::from(idx.n_column)).any(|i| i32::from(idx.ai_column[i]) >= BMS - 1);
        if !any {
            return 0;
        }
    }
    // The walk of whereIsCoveringIndexWalkCallback.
    fn walk(e: &Expr, idx: &Index, cur: i32, b_expr: &mut bool) -> bool {
        if e.op == tk::COLUMN || e.op == tk::AGG_COLUMN {
            if e.i_table != cur {
                return true;
            }
            return (0..usize::from(idx.n_column)).any(|i| idx.ai_column[i] == e.i_column);
        } else if idx.b_has_expr && expr_is_covered_by_index(e, idx, cur) {
            *b_expr = true;
            return true;
        }
        if !e.has(ep::TOKEN_ONLY | ep::LEAF) {
            for x in [e.left.as_deref(), e.right.as_deref()]
                .into_iter()
                .flatten()
            {
                if !walk(x, idx, cur, b_expr) {
                    return false;
                }
            }
            match &e.x {
                super::ast::ExprX::List(l) => {
                    for x in l.a.iter().filter_map(|i| i.expr.as_deref()) {
                        if !walk(x, idx, cur, b_expr) {
                            return false;
                        }
                    }
                }
                super::ast::ExprX::Select(s) => {
                    if !walk_select(s, idx, cur, b_expr) {
                        return false;
                    }
                }
                super::ast::ExprX::None => {}
            }
        }
        true
    }
    fn walk_select(s: &Select, idx: &Index, cur: i32, b_expr: &mut bool) -> bool {
        let mut x = Some(s);
        while let Some(s) = x {
            for e in list_exprs(s.e_list.as_deref())
                .chain(s.where_.as_deref())
                .chain(list_exprs(s.group_by.as_deref()))
                .chain(s.having.as_deref())
                .chain(list_exprs(s.order_by.as_deref()))
                .chain(s.limit.as_deref())
            {
                if !walk(e, idx, cur, b_expr) {
                    return false;
                }
            }
            x = s.prior.as_deref();
        }
        true
    }
    let mut b_expr = false;
    for e in &ctx.cov_exprs {
        if !walk(e, idx, i_tab_cur, &mut b_expr) {
            return 0;
        }
    }
    if b_expr {
        ws::EXPRIDX
    } else {
        ws::IDX_ONLY
    }
}

/// An `IndexedExpr` of `pParse->pIdxPartExpr`: a column a partial
/// index's WHERE clause fixes to a constant.
#[derive(Debug, Clone)]
pub struct IdxPartExpr {
    /// `pExpr`: the value.
    pub expr: Box<Expr>,
    /// `iDataCur`
    pub i_data_cur: i32,
    /// `iIdxCur`
    pub i_idx_cur: i32,
    /// `iIdxCol`: the table column.
    pub i_idx_col: i32,
    /// `bMaybeNullRow`
    pub b_maybe_null_row: bool,
    /// `aff`
    pub aff: u8,
}

/// `ONEPASS_OFF`, `ONEPASS_SINGLE`, `ONEPASS_MULTI`: how an UPDATE or
/// DELETE changes the rows its loop finds.
pub const ONEPASS_OFF: u8 = 0;
/// See [`ONEPASS_OFF`].
pub const ONEPASS_SINGLE: u8 = 1;
/// See [`ONEPASS_OFF`].
pub const ONEPASS_MULTI: u8 = 2;
/// `SQLITE_OnePass`
/// `OPFLAG_FORDELETE`
pub const OPFLAG_FORDELETE: u16 = 0x08;

/// `IndexedExpr`: an expression of an index on expressions that a loop
/// reads, so code can take its value from the index.
#[derive(Debug, Clone)]
pub struct IndexedExpr {
    /// `pExpr`
    pub expr: Box<Expr>,
    /// `iDataCur`
    pub i_data_cur: i32,
    /// `iIdxCur`
    pub i_idx_cur: i32,
    /// `iIdxCol`
    pub i_idx_col: i32,
    /// `bMaybeNullRow`
    pub b_maybe_null_row: bool,
    /// `aff`
    pub aff: u8,
    /// `zIdxName`
    pub idx_name: Vec<u8>,
}

/// `whereAddIndexedExpr`
fn add_indexed_expr(
    p: &mut Parse,
    tab: &Table,
    idx: &Index,
    i_idx_cur: i32,
    item: &super::ast::SrcItem,
) {
    let aff = index_affinity_str(tab, idx);
    for i in 0..usize::from(idx.n_column) {
        let j = idx.ai_column[i];
        let e = if j == super::schema::XN_EXPR {
            idx.col_expr.as_ref().and_then(|l| l.a[i].expr.clone())
        } else if j >= 0 && tab.cols[j as usize].col_flags & super::schema::colflag::VIRTUAL != 0 {
            tab.column_expr(j as usize).map(|x| Box::new(x.clone()))
        } else {
            continue;
        };
        let Some(e) = e else { continue };
        let mut c = e.clone();
        if super::expr::is_constant(None, &mut c) {
            continue;
        }
        p.idx_epr.push(IndexedExpr {
            expr: e,
            i_data_cur: item.i_cursor,
            i_idx_cur,
            i_idx_col: i as i32,
            b_maybe_null_row: item.fg.jointype & (jt::LEFT | jt::LTORJ | jt::RIGHT) != 0,
            aff: aff.get(i).copied().unwrap_or(0),
            idx_name: idx.name.clone(),
        });
    }
}

/// `wherePartIdxExpr` (the coding half: the columns go into
/// `pParse->pIdxPartExpr`).
fn part_idx_expr_record(
    p: &mut Parse,
    tab: &Table,
    part: &Expr,
    i_idx_cur: i32,
    item: &super::ast::SrcItem,
) {
    let mut part = part;
    if part.op == tk::AND {
        part_idx_expr_record(
            p,
            tab,
            part.right.as_deref().expect("an operand"),
            i_idx_cur,
            item,
        );
        part = part.left.as_deref().expect("an operand");
    }
    if part.op == tk::EQ || part.op == tk::IS {
        let l = part.left.as_deref().expect("an operand");
        let r = part.right.as_deref().expect("an operand");
        if l.op != tk::COLUMN || !super::expr::is_constant(None, &mut r.clone()) {
            return;
        }
        let c = super::exprcode::expr_compare_coll(p, part);
        if !c.map_or(true, |c| c.is_binary) || l.i_column < 0 {
            return;
        }
        let aff = tab.cols[l.i_column as usize].affinity;
        if aff >= crate::vdbe::mem::aff::TEXT {
            p.idx_part_expr.insert(
                0,
                IdxPartExpr {
                    expr: super::expr::expr_dup(r),
                    i_data_cur: item.i_cursor,
                    i_idx_cur,
                    i_idx_col: i32::from(l.i_column),
                    b_maybe_null_row: item.fg.jointype & (jt::LEFT | jt::LTORJ) != 0,
                    aff,
                },
            );
        }
    }
}

/// `wherePartIdxExpr` (the planning half: the columns of `mask` the
/// partial index's WHERE clause fixes).
fn part_idx_expr_mask(p: &mut Parse, tab: &Table, part: &Expr, mask: &mut Bitmask) {
    let mut part = part;
    if part.op == tk::AND {
        part_idx_expr_mask(p, tab, part.right.as_deref().expect("an operand"), mask);
        part = part.left.as_deref().expect("an operand");
    }
    if part.op == tk::EQ || part.op == tk::IS {
        let l = part.left.as_deref().expect("an operand");
        let r = part.right.as_deref().expect("an operand");
        if l.op != tk::COLUMN {
            return;
        }
        if !super::expr::is_constant(None, &mut r.clone()) {
            return;
        }
        let c = super::exprcode::expr_compare_coll(p, part);
        if !c.map_or(true, |c| c.is_binary) {
            return;
        }
        if l.i_column < 0 {
            return;
        }
        let aff = tab.cols[l.i_column as usize].affinity;
        if aff >= crate::vdbe::mem::aff::TEXT && i32::from(l.i_column) < BMS - 1 {
            *mask &= !(1u64 << l.i_column);
        }
    }
}

/// `sqlite3ExprCoveredByIndex`
pub fn expr_covered_by_index(e: &Expr, i_cur: i32, tab: &Table, idx: &Index) -> bool {
    fn walk(e: &Expr, i_cur: i32, tab: &Table, idx: &Index) -> bool {
        if e.op == tk::COLUMN
            && e.i_table == i_cur
            && table_column_to_index(tab, idx, i32::from(e.i_column)) < 0
        {
            return false;
        }
        if e.has(ep::TOKEN_ONLY | ep::LEAF) {
            return true;
        }
        for x in [e.left.as_deref(), e.right.as_deref()]
            .into_iter()
            .flatten()
        {
            if !walk(x, i_cur, tab, idx) {
                return false;
            }
        }
        match &e.x {
            super::ast::ExprX::List(l) => {
                l.a.iter()
                    .filter_map(|i| i.expr.as_deref())
                    .all(|x| walk(x, i_cur, tab, idx))
            }
            super::ast::ExprX::Select(s) => select_covered(s, i_cur, tab, idx),
            super::ast::ExprX::None => true,
        }
    }
    fn select_covered(s: &Select, i_cur: i32, tab: &Table, idx: &Index) -> bool {
        let mut x = Some(s);
        while let Some(s) = x {
            let ok = list_exprs(s.e_list.as_deref())
                .chain(s.where_.as_deref())
                .chain(list_exprs(s.group_by.as_deref()))
                .chain(s.having.as_deref())
                .chain(list_exprs(s.order_by.as_deref()))
                .chain(s.limit.as_deref())
                .all(|e| walk(e, i_cur, tab, idx));
            if !ok {
                return false;
            }
            x = s.prior.as_deref();
        }
        true
    }
    walk(e, i_cur, tab, idx)
}

/// `sqlite3TableColumnToIndex`: the index column of table column `i_col`
/// (-1 if none).
pub fn table_column_to_index(tab: &Table, idx: &Index, i_col: i32) -> i32 {
    let _ = tab;
    let i_col = i_col as i16;
    for i in 0..usize::from(idx.n_column) {
        if i_col == idx.ai_column[i] {
            return i as i32;
        }
    }
    -1
}

impl<'w> Planner<'_, '_, 'w> {
    /// The indexes to try for table `i_src`, in C's order (`sPk` first for
    /// a rowid table).
    fn probes(&self, i_src: usize) -> Vec<IdxRef> {
        let src = &self.ctx.src.a[i_src];
        let tab = &self.ctx.tabs[i_src];
        if src.fg.is_indexed_by {
            if let super::ast::SrcU1::IndexedBy(name) = &src.u1 {
                if let Some(i) = tab
                    .indexes
                    .iter()
                    .position(|x| crate::util::strings::str_icmp(&x.name, name) == 0)
                {
                    return vec![IdxRef::Table(i)];
                }
            }
            return Vec::new();
        }
        if !tab.has_rowid() {
            return (0..tab.indexes.len()).map(IdxRef::Table).collect();
        }
        let mut v = vec![IdxRef::Pk];
        if !src.fg.not_indexed {
            v.extend((0..tab.indexes.len()).map(IdxRef::Table));
        }
        v
    }

    /// `whereLoopAddBtree`
    #[allow(clippy::too_many_lines)]
    fn add_btree<'s>(
        &mut self,
        chain: &'s [&'s WhereClause],
        mut or_set: Option<&mut WhereOrSet>,
        new: &mut WhereLoop,
        m_prereq: Bitmask,
    ) -> bool
    where
        'w: 's,
    {
        let ctx = self.ctx;
        let i_src = usize::from(new.i_tab);
        let src = &ctx.src.a[i_src];
        let tab = &ctx.tabs[i_src];
        let wc = chain[0];
        let mut r_size = tab.n_row_log_est;
        let mut ok = true;
        // Automatic indexes.
        if or_set.is_none()
            && ctx.wctrl & (wf2::RIGHT_JOIN | wf2::OR_SUBCLAUSE) == 0
            && self.p.db.flags & crate::connection::flags::AUTO_INDEX != 0
            && !src.fg.is_indexed_by
            && !src.fg.not_indexed
            && !src.fg.is_correlated
            && !src.fg.is_recursive
            && src.fg.jointype & jt::RIGHT == 0
        {
            let r_log_size = est_log(r_size);
            for (ti, t) in wc.a.iter().enumerate() {
                if !ok {
                    break;
                }
                if t.prereq_right & new.mask_self != 0 {
                    continue;
                }
                if term_can_drive_index(self.p, t, ctx, i_src, 0) {
                    new.n_eq = 1;
                    new.n_skip = 0;
                    new.index = IdxRef::None;
                    new.l_term = vec![Some(TermRef { c: 0, i: ti as u16 })];
                    new.r_setup = r_log_size + r_size;
                    if !tab.is_view() && tab.tab_flags & super::schema::tf::EPHEMERAL == 0 {
                        new.r_setup += 28;
                    } else {
                        new.r_setup -= 25;
                    }
                    if new.r_setup < 0 {
                        new.r_setup = 0;
                    }
                    new.n_out = 43;
                    new.r_run = log_est_add(r_log_size, new.n_out);
                    new.set_flags(ws::AUTO_INDEX);
                    new.prereq = m_prereq | t.prereq_right;
                    ok = self.insert(new, None);
                }
            }
        }
        let probes = self.probes(i_src);
        let mut i_sort_idx = 1u8;
        for probe in &probes {
            if !ok {
                break;
            }
            let idx = ctx.index(i_src, probe).expect("an index");
            let this_sort = i_sort_idx;
            i_sort_idx = i_sort_idx.wrapping_add(1);
            if let Some(w) = idx.part_idx_where.as_deref() {
                let vc = super::exprinfo::VarCtx::of(self.p);
                let usable = usable_partial_index(&vc, src.i_cursor, src.fg.jointype, wc, w);
                vc.apply(self.p);
                if !usable {
                    continue;
                }
            }
            if idx.b_no_query {
                continue;
            }
            r_size = idx.ai_row_log_est[0];
            new.n_eq = 0;
            new.n_btm = 0;
            new.n_top = 0;
            new.n_distinct_col.set(0);
            new.n_skip = 0;
            new.l_term.clear();
            new.i_sort_idx = 0;
            new.r_setup = 0;
            new.prereq = m_prereq;
            new.n_out = r_size;
            new.index = probe.clone();
            new.order_by = None;
            let b = index_might_help_with_order_by(ctx, idx, src.i_cursor);
            if idx.idx_type == idxtype::IPK {
                new.set_flags(ws::IPK);
                new.i_sort_idx = if b { this_sort } else { 0 };
                new.r_run = r_size + 16;
                self.output_adjust(wc, new, r_size);
                if let super::ast::SrcU4::Subq(q) = &src.u4 {
                    if src.fg.via_coroutine {
                        new.add_flags(ws::COROUTINE);
                    }
                    if q.select.sel_flags & super::ast::sf::RECURSIVE == 0 {
                        new.order_by = q.select.order_by.clone();
                    }
                } else if src.fg.from_exists {
                    new.n_out = 0;
                }
                ok = self.insert(new, or_set.as_deref_mut());
                new.n_out = r_size;
                if !ok {
                    break;
                }
            } else {
                let mut m: Bitmask;
                if idx.is_covering {
                    m = 0;
                    new.set_flags(ws::IDX_ONLY | ws::INDEXED);
                } else {
                    m = src.col_used & idx.col_not_idxed;
                    if let Some(w) = idx.part_idx_where.as_deref() {
                        part_idx_expr_mask(self.p, tab, w, &mut m);
                    }
                    new.set_flags(ws::INDEXED);
                    if m == 1u64 << 63 || (idx.b_has_expr && !idx.b_has_vcol && m != 0) {
                        let is_cov = is_covering_index(ctx, idx, src.i_cursor);
                        if is_cov != 0 {
                            m = 0;
                            new.add_flags(is_cov);
                        }
                    } else if m == 0 && (tab.has_rowid() || ctx.has_select) {
                        new.set_flags(ws::IDX_ONLY | ws::INDEXED);
                    }
                }
                if b || !tab.has_rowid()
                    || idx.part_idx_where.is_some()
                    || src.fg.is_indexed_by
                    || (m == 0
                        && !idx.b_unordered
                        && idx.sz_idx_row < tab.sz_tab_row
                        && ctx.wctrl & wf2::ONEPASS_DESIRED == 0
                        && crate::open::covering_index_scan()
                        && self.p.db.opt_enabled(opt::COVER_IDX_SCAN))
                {
                    new.i_sort_idx = if b { this_sort } else { 0 };
                    new.r_run = (i32::from(r_size)
                        + 1
                        + (15 * i32::from(idx.sz_idx_row)) / i32::from(tab.sz_tab_row))
                        as LogEst;
                    if m != 0 {
                        let mut n_lookup: LogEst = r_size + 16;
                        let i_cur = src.i_cursor;
                        for t in &ctx.wc.a {
                            if !expr_covered_by_index(&t.expr, i_cur, tab, idx) {
                                break;
                            }
                            if t.truth_prob.get() <= 0 {
                                n_lookup += t.truth_prob.get();
                            } else {
                                n_lookup -= 1;
                                if t.e_operator & (wo::EQ | wo::IS) != 0 {
                                    n_lookup -= 19;
                                }
                            }
                        }
                        new.r_run = log_est_add(new.r_run, n_lookup);
                    }
                    self.output_adjust(wc, new, r_size);
                    if !(src.fg.jointype & jt::RIGHT != 0 && idx.col_expr.is_some()) {
                        if src.fg.from_exists {
                            new.n_out = 0;
                        }
                        ok = self.insert(new, or_set.as_deref_mut());
                    }
                    new.n_out = r_size;
                    if !ok {
                        break;
                    }
                }
            }
            self.bld_flags1 = 0;
            ok = self.add_btree_index(chain, or_set.as_deref_mut(), new, i_src, probe, 0);
            if self.bld_flags1 == BLDF1_INDEXED {
                // stat1 matters for scoring this plan.
                self.reanalyze |= 1u64 << i_src;
            }
        }
        ok
    }

    /// `whereLoopAddOr`
    fn add_or<'s>(
        &mut self,
        chain: &'s [&'s WhereClause],
        mut or_set: Option<&mut WhereOrSet>,
        new: &mut WhereLoop,
        m_prereq: Bitmask,
    ) -> bool
    where
        'w: 's,
    {
        let ctx = self.ctx;
        let wc = chain[0];
        let src = &ctx.src.a[usize::from(new.i_tab)];
        let i_cur = src.i_cursor;
        let mut ok = true;
        if src.fg.jointype & jt::RIGHT != 0 {
            return true;
        }
        for (ti, t) in wc.a.iter().enumerate() {
            if !ok {
                break;
            }
            if t.e_operator & wo::OR == 0 || t.or_indexable & new.mask_self == 0 {
                continue;
            }
            let or_wc = t.sub.as_deref().expect("an OR clause");
            let mut sum = WhereOrSet::default();
            let mut once = true;
            for ot in &or_wc.a {
                let temp;
                let mut sub_chain: Vec<&WhereClause> = Vec::with_capacity(chain.len() + 1);
                if ot.e_operator & wo::AND != 0 {
                    sub_chain.push(ot.sub.as_deref().expect("an AND clause"));
                } else if ot.left_cursor == i_cur {
                    temp = WhereClause {
                        op: tk::AND,
                        has_or: false,
                        n_base: 1,
                        a: vec![ot.clone()],
                    };
                    sub_chain.push(&temp);
                } else {
                    continue;
                }
                sub_chain.extend_from_slice(chain);
                let mut cur = WhereOrSet::default();
                let mut r = if ctx.tabs[usize::from(new.i_tab)].is_virtual() {
                    let m_unusable = self.m_unusable;
                    self.add_virtual(&sub_chain, Some(&mut cur), new, m_prereq, m_unusable)
                } else {
                    self.add_btree(&sub_chain, Some(&mut cur), new, m_prereq)
                };
                if r {
                    r = self.add_or(&sub_chain, Some(&mut cur), new, m_prereq);
                }
                let _ = r;
                if cur.a.is_empty() {
                    sum.a.clear();
                    break;
                } else if once {
                    sum = cur;
                    once = false;
                } else {
                    let prev = std::mem::take(&mut sum);
                    for a in &prev.a {
                        for b in &cur.a {
                            or_insert(
                                &mut sum,
                                a.prereq | b.prereq,
                                log_est_add(a.r_run, b.r_run),
                                log_est_add(a.n_out, b.n_out),
                            );
                        }
                    }
                }
            }
            new.l_term = vec![Some(TermRef { c: 0, i: ti as u16 })];
            new.set_flags(ws::MULTI_OR);
            new.r_setup = 0;
            new.i_sort_idx = 0;
            new.n_eq = 0;
            new.n_btm = 0;
            new.n_top = 0;
            new.n_distinct_col.set(0);
            new.index = IdxRef::None;
            new.order_by = None;
            for c in &sum.a {
                if !ok {
                    break;
                }
                new.r_run = c.r_run + 1;
                new.n_out = c.n_out;
                new.prereq = c.prereq;
                ok = self.insert(new, or_set.as_deref_mut());
            }
        }
        ok
    }

    /// `whereLoopAddAll`
    pub fn add_all(&mut self) {
        let ctx = self.ctx;
        let mut new = WhereLoop::default();
        let mut m_prereq: Bitmask = 0;
        let mut m_prior: Bitmask = 0;
        let mut first_past_rj = false;
        let mut has_right_cross_join = false;
        self.plan_limit = 20000;
        let chain = [&ctx.wc];
        for (i_tab, it) in ctx.src.a.iter().enumerate().take(ctx.n_level) {
            new.i_tab = i_tab as u8;
            self.plan_limit += 1000;
            new.mask_self = ctx.mask.get_mask(it.i_cursor);
            if first_past_rj || it.fg.jointype & (jt::OUTER | jt::CROSS | jt::LTORJ) != 0 {
                if it.fg.jointype & (jt::LTORJ | jt::CROSS) != 0 {
                    has_right_cross_join = true;
                }
                m_prereq |= m_prior;
                first_past_rj = it.fg.jointype & jt::RIGHT != 0;
            } else if it.fg.from_exists {
                for t in ctx.wc.a.iter().take(ctx.wc.n_base) {
                    if new.mask_self & t.prereq_all != 0 {
                        m_prereq |= t.prereq_all & (new.mask_self - 1);
                    }
                }
            } else if !has_right_cross_join {
                m_prereq = 0;
            }
            let mut ok = if ctx.tabs[i_tab].is_virtual() {
                let mut m_unusable: Bitmask = 0;
                for p2 in ctx.src.a.iter().take(ctx.n_level).skip(i_tab + 1) {
                    if p2.fg.jointype & (jt::OUTER | jt::CROSS) != 0 {
                        m_unusable |= ctx.mask.get_mask(p2.i_cursor);
                    }
                }
                self.m_unusable = m_unusable;
                self.add_virtual(&chain, None, &mut new, m_prereq, m_unusable)
            } else {
                self.m_unusable = 0;
                self.add_btree(&chain, None, &mut new, m_prereq)
            };
            if ok && ctx.wc.has_or {
                ok = self.add_or(&chain, None, &mut new, m_prereq);
            }
            m_prior |= new.mask_self;
            let _ = ok;
            if self.p.n_err > 0 {
                break;
            }
        }
    }
}

/// What the path solver decides (the fields of `WhereInfo` it sets).
#[derive(Debug, Default, Clone)]
pub struct Solution {
    /// The loop of each level (indexes into the loops).
    pub levels: Vec<usize>,
    /// `nOBSat`
    pub n_ob_sat: i8,
    /// `eDistinct`
    pub e_distinct: u8,
    /// `revMask`
    pub rev_mask: Bitmask,
    /// `bOrderedInnerLoop`
    pub b_ordered_inner_loop: bool,
    /// `sorted`
    pub sorted: bool,
    /// `nRowOut`
    pub n_row_out: LogEst,
    /// `bStarDone`
    pub b_star_done: bool,
    /// `bStarUsed`
    pub b_star_used: bool,
}

/// `WherePath`
#[derive(Debug, Clone, Default)]
struct WherePath {
    mask_loop: Bitmask,
    rev_loop: Bitmask,
    n_row: LogEst,
    r_cost: LogEst,
    r_unsort: LogEst,
    is_ordered: i8,
    a_loop: Vec<usize>,
}

impl Planner<'_, '_, '_> {
    /// `wherePathMatchSubqueryOB`
    #[allow(clippy::too_many_arguments)]
    fn path_match_subquery_ob(
        &self,
        l: &WhereLoop,
        i_loop: usize,
        i_cur: i32,
        ob: &ExprList,
        rev_mask: &mut Bitmask,
        ob_sat: &mut Bitmask,
        wctrl: u16,
    ) -> bool {
        let sub_ob = l.order_by.as_deref().expect("an ORDER BY");
        let mut i_ob = 0;
        while (1u64 << i_ob) & *ob_sat != 0 {
            i_ob += 1;
        }
        let mut j_sub = 0;
        let mut rev = 0u8;
        while j_sub < sub_ob.a.len() && i_ob < ob.a.len() {
            let sub = &sub_ob.a[j_sub];
            if sub.i_order_by_col == 0 {
                break;
            }
            let e = ob.a[i_ob].expr.as_deref().expect("a term");
            if e.op != tk::COLUMN && e.op != tk::AGG_COLUMN {
                break;
            }
            if e.i_table != i_cur {
                break;
            }
            if i32::from(e.i_column) != i32::from(sub.i_order_by_col) - 1 {
                break;
            }
            if wctrl & wf::GROUPBY == 0 {
                let sf_ob = ob.a[i_ob].sort_flags;
                let sf_sub = sub.sort_flags;
                if (sf_sub & KEYINFO_ORDER_BIGNULL) != (sf_ob & KEYINFO_ORDER_BIGNULL) {
                    break;
                }
                let rev_idx = sf_sub & KEYINFO_ORDER_DESC;
                if j_sub > 0 {
                    if (rev ^ rev_idx) != (sf_ob & KEYINFO_ORDER_DESC) {
                        break;
                    }
                } else {
                    rev = rev_idx ^ (sf_ob & KEYINFO_ORDER_DESC);
                    if rev != 0 {
                        if l.flags() & ws::COROUTINE != 0 {
                            break;
                        }
                        *rev_mask |= 1u64 << i_loop;
                    }
                }
            }
            *ob_sat |= 1u64 << i_ob;
            j_sub += 1;
            i_ob += 1;
        }
        j_sub > 0
    }

    /// `wherePathSatisfiesOrderBy`
    #[allow(clippy::too_many_lines, clippy::too_many_arguments)]
    fn path_satisfies_order_by(
        &mut self,
        ob: &ExprList,
        is_wi_ob: bool,
        path: &[usize],
        wctrl: u16,
        n_loop: usize,
        last: usize,
        rev_mask: &mut Bitmask,
    ) -> i8 {
        let ctx = self.ctx;
        if n_loop > 0 && !self.p.db.opt_enabled(opt::ORDER_BY_IDX_JOIN) {
            return 0;
        }
        let n_order_by = ob.a.len();
        if n_order_by > (BMS - 1) as usize {
            return 0;
        }
        let mut is_order_distinct = true;
        let ob_done: Bitmask = (1u64 << n_order_by) - 1;
        let mut ob_sat: Bitmask = 0;
        let mut order_distinct_mask: Bitmask = 0;
        let mut ready: Bitmask = 0;
        let mut eq_op_mask = wo::EQ | wo::IS | wo::ISNULL;
        if wctrl & (wf2::ORDERBY_LIMIT | wf::ORDERBY_MAX | wf::ORDERBY_MIN) != 0 {
            eq_op_mask |= wo::IN;
        }
        let chain = [&ctx.wc];
        let mut prev: Option<usize> = None;
        let mut i_loop = 0;
        while is_order_distinct && ob_sat < ob_done && i_loop <= n_loop {
            if let Some(pl) = prev {
                ready |= self.loops[pl].mask_self;
            }
            let li = if i_loop < n_loop {
                let li = path[i_loop];
                if wctrl & wf2::ORDERBY_LIMIT != 0 {
                    prev = Some(li);
                    i_loop += 1;
                    continue;
                }
                li
            } else {
                last
            };
            prev = Some(li);
            let l = self.loops[li].clone();
            if l.flags() & ws::VIRTUALTABLE != 0 {
                // (pWInfo->pOrderBy==pOrderBy: not the result set checked
                // for DISTINCT.)
                let is_ob = is_wi_ob;
                if l.vtab.as_ref().is_some_and(|v| v.is_ordered != 0) && is_ob {
                    ob_sat = ob_done;
                } else {
                    is_order_distinct = false;
                }
                break;
            }
            let i_tab = usize::from(l.i_tab);
            let i_cur = ctx.src.a[i_tab].i_cursor;
            let tab = &ctx.tabs[i_tab];
            for i in 0..n_order_by {
                if (1u64 << i) & ob_sat != 0 {
                    continue;
                }
                let Some(e0) = ob.a[i].expr.as_deref() else {
                    continue;
                };
                let e = super::expr::skip_collate_and_likely(e0);
                if e.op != tk::COLUMN && e.op != tk::AGG_COLUMN {
                    continue;
                }
                if e.i_table != i_cur {
                    continue;
                }
                let Some(tr) = find_term(
                    self.p,
                    &chain,
                    i_cur,
                    i32::from(e.i_column),
                    !ready,
                    eq_op_mask,
                    None,
                ) else {
                    continue;
                };
                let t = &ctx.wc.a[usize::from(tr.i)];
                if t.e_operator == wo::IN && !l.l_term.contains(&Some(tr)) {
                    continue;
                }
                if t.e_operator & (wo::EQ | wo::IS) != 0 && e.i_column >= 0 {
                    let c1 = super::codegen::expr_nn_coll(self.p, e0);
                    let c2 = super::exprcode::expr_compare_coll(self.p, &t.expr);
                    match c2 {
                        Some(c2)
                            if crate::util::strings::str_icmp(
                                c1.name.as_bytes(),
                                c2.name.as_bytes(),
                            ) == 0 => {}
                        _ => continue,
                    }
                    let aff_right =
                        expr_affinity(self.p.db, t.expr.right.as_deref().expect("an operand"));
                    if aff_right != 0
                        && aff_right
                            != expr_affinity(self.p.db, t.expr.left.as_deref().expect("an operand"))
                    {
                        continue;
                    }
                }
                ob_sat |= 1u64 << i;
            }
            if l.flags() & ws::ONEROW == 0 {
                let n_key_col;
                let n_column;
                let idx: Option<&Index>;
                if l.flags() & ws::IPK != 0 {
                    if l.order_by.is_some()
                        && self.p.db.opt_enabled(opt::ORDER_BY_SUBQ)
                        && self.path_match_subquery_ob(
                            &l,
                            i_loop,
                            i_cur,
                            ob,
                            rev_mask,
                            &mut ob_sat,
                            wctrl,
                        )
                    {
                        n_column = 0;
                        is_order_distinct = false;
                    } else {
                        n_column = 1;
                    }
                    idx = None;
                    n_key_col = 0;
                } else {
                    match ctx.index(i_tab, &l.index) {
                        Some(x) if !x.b_unordered => {
                            n_key_col = usize::from(x.n_key_col);
                            n_column = usize::from(x.n_column);
                            is_order_distinct = x.is_unique() && l.flags() & ws::SKIPSCAN == 0;
                            idx = Some(x);
                        }
                        _ => return 0,
                    }
                }
                let mut rev = 0u8;
                let mut rev_set = false;
                let mut distinct_columns = false;
                let mut j = 0;
                while j < n_column {
                    let mut b_once = true;
                    if j < usize::from(l.n_eq) && j >= usize::from(l.n_skip) {
                        let lt = l.l_term[j].expect("a term");
                        let e_op = ctx.wc.a[usize::from(lt.i)].e_operator;
                        if e_op & eq_op_mask != 0 {
                            if e_op & (wo::ISNULL | wo::IS) != 0 {
                                is_order_distinct = false;
                            }
                            j += 1;
                            continue;
                        } else if e_op & wo::IN != 0 {
                            let id = expr_id(&chain, lt);
                            for i in j + 1..usize::from(l.n_eq) {
                                if l.l_term[i].is_some_and(|x| expr_id(&chain, x) == id) {
                                    b_once = false;
                                    break;
                                }
                            }
                        }
                    }
                    let (i_column, rev_idx) = match idx {
                        Some(x) => {
                            let mut c = i32::from(x.ai_column[j]);
                            if c == i32::from(tab.i_pkey) {
                                c = XN_ROWID;
                            }
                            (c, x.sort_order[j] & KEYINFO_ORDER_DESC)
                        }
                        None => (XN_ROWID, 0),
                    };
                    if is_order_distinct {
                        if i_column >= 0
                            && j >= usize::from(l.n_eq)
                            && tab.cols[i_column as usize].not_null == 0
                        {
                            is_order_distinct = false;
                        }
                        if i_column == XN_EXPR {
                            is_order_distinct = false;
                        }
                    }
                    let mut is_match = false;
                    let mut mi = 0;
                    let mut i = 0;
                    while b_once && i < n_order_by {
                        if (1u64 << i) & ob_sat != 0 {
                            i += 1;
                            continue;
                        }
                        let Some(e0) = ob.a[i].expr.as_deref() else {
                            i += 1;
                            continue;
                        };
                        let e = super::expr::skip_collate_and_likely(e0);
                        if wctrl & (wf::GROUPBY | wf::DISTINCTBY) == 0 {
                            b_once = false;
                        }
                        if i_column >= XN_ROWID {
                            if (e.op != tk::COLUMN && e.op != tk::AGG_COLUMN)
                                || e.i_table != i_cur
                                || i32::from(e.i_column) != i_column
                            {
                                i += 1;
                                continue;
                            }
                        } else {
                            let ix = idx
                                .and_then(|x| x.col_expr.as_deref())
                                .and_then(|l| l.a[j].expr.as_deref());
                            if expr_compare(
                                Some(super::build::skip_collate(e)),
                                ix.map(super::build::skip_collate),
                                i_cur,
                            ) != 0
                            {
                                i += 1;
                                continue;
                            }
                        }
                        if i_column != XN_ROWID {
                            let c = super::codegen::expr_nn_coll(self.p, e0);
                            if crate::util::strings::str_icmp(
                                c.name.as_bytes(),
                                &idx.expect("an index").coll[j],
                            ) != 0
                            {
                                i += 1;
                                continue;
                            }
                        }
                        if wctrl & wf::DISTINCTBY != 0 {
                            self.loops[li].n_distinct_col.set(j as u16 + 1);
                        }
                        is_match = true;
                        mi = i;
                        break;
                    }
                    if is_match && wctrl & wf::GROUPBY == 0 {
                        let sf = ob.a[mi].sort_flags & KEYINFO_ORDER_DESC;
                        if rev_set {
                            if (rev ^ rev_idx) != sf {
                                is_match = false;
                            }
                        } else {
                            rev = rev_idx ^ sf;
                            if rev != 0 {
                                *rev_mask |= 1u64 << i_loop;
                            }
                            rev_set = true;
                        }
                    }
                    if is_match && ob.a[mi].sort_flags & KEYINFO_ORDER_BIGNULL != 0 {
                        if j == usize::from(l.n_eq) {
                            self.loops[li].add_flags(ws::BIGNULL_SORT);
                        } else {
                            is_match = false;
                        }
                    }
                    if is_match {
                        if i_column == XN_ROWID {
                            distinct_columns = true;
                        }
                        ob_sat |= 1u64 << mi;
                    } else {
                        if j == 0 || j < n_key_col {
                            is_order_distinct = false;
                        }
                        break;
                    }
                    j += 1;
                }
                if distinct_columns {
                    is_order_distinct = true;
                }
            }
            if is_order_distinct {
                order_distinct_mask |= l.mask_self;
                for i in 0..n_order_by {
                    if (1u64 << i) & ob_sat != 0 {
                        continue;
                    }
                    let e = ob.a[i].expr.as_deref().expect("a term");
                    let m_term = super::whereexpr::expr_usage(&ctx.mask, Some(e));
                    if m_term == 0 && !super::expr::is_constant(None, &mut e.clone()) {
                        continue;
                    }
                    if m_term & !order_distinct_mask == 0 {
                        ob_sat |= 1u64 << i;
                    }
                }
            }
            i_loop += 1;
        }
        if ob_sat == ob_done {
            return n_order_by as i8;
        }
        if !is_order_distinct {
            for i in (1..n_order_by).rev() {
                let m = (1u64 << i) - 1;
                if ob_sat & m == m {
                    return i as i8;
                }
            }
            return 0;
        }
        -1
    }

    /// `whereSortingCost`
    fn sorting_cost(&self, n_row: LogEst, n_order_by: usize, n_sorted: usize) -> LogEst {
        let ctx = self.ctx;
        let mut n_row = n_row;
        let n_col = log_est(((ctx.n_result + 59) / 30) as u64);
        let mut r = n_row + n_col;
        if n_sorted > 0 {
            r += log_est(((n_order_by - n_sorted) * 100 / n_order_by) as u64) - 66;
        }
        if ctx.wctrl & wf2::USE_LIMIT != 0 {
            r += 10;
            if n_sorted != 0 {
                r += 6;
            }
            if ctx.i_limit < n_row {
                n_row = ctx.i_limit;
            }
        } else if ctx.wctrl & wf::WANT_DISTINCT != 0 && n_row > 10 {
            n_row -= 10;
        }
        r + est_log(n_row)
    }

    /// `computeMxChoice`
    fn compute_mx_choice(&mut self, sol: &mut Solution) -> usize {
        let ctx = self.ctx;
        let n_loop = ctx.n_level;
        if n_loop >= 4 && !sol.b_star_done && self.p.db.opt_enabled(opt::STAR_QUERY) {
            sol.b_star_done = true;
            let from = &ctx.src.a;
            let mut start = 0usize;
            let mut m_self_join: Bitmask = 0;
            let mut m: Bitmask = 1;
            for i_from in 0..n_loop {
                let fact = &from[i_from];
                let mut n_dep = 0;
                let mut m_seen: Bitmask = 0;
                if fact.fg.jointype & (jt::OUTER | jt::CROSS) != 0 {
                    if i_from + 3 > n_loop {
                        break;
                    }
                    while start < self.loops.len() && usize::from(self.loops[start].i_tab) <= i_from
                    {
                        start += 1;
                    }
                }
                for l in &self.loops[start..] {
                    if from[usize::from(l.i_tab)].fg.jointype & (jt::OUTER | jt::CROSS) != 0 {
                        break;
                    }
                    if l.prereq & m != 0
                        && l.mask_self & m_seen == 0
                        && l.mask_self & m_self_join == 0
                    {
                        if same_tab(&from[usize::from(l.i_tab)], fact) {
                            m_self_join |= m;
                        } else {
                            n_dep += 1;
                            m_seen |= l.mask_self;
                        }
                    }
                }
                m <<= 1;
                if n_dep <= 2 {
                    continue;
                }
                sol.b_star_used = true;
                let mut mx_run = LogEst::MIN;
                for l in &self.loops[start..] {
                    if usize::from(l.i_tab) < i_from {
                        continue;
                    }
                    if usize::from(l.i_tab) > i_from {
                        break;
                    }
                    if l.r_run > mx_run {
                        mx_run = l.r_run;
                    }
                }
                if mx_run < LogEst::MAX {
                    mx_run += 1;
                }
                for l in &mut self.loops[start..] {
                    if l.mask_self & m_seen == 0 || !l.l_term.is_empty() {
                        continue;
                    }
                    if l.r_run < mx_run {
                        l.r_run = mx_run;
                    }
                }
            }
        }
        if sol.b_star_used {
            18
        } else {
            12
        }
    }

    /// `wherePathSolver`
    #[allow(clippy::too_many_lines)]
    pub fn path_solver(&mut self, sol: &mut Solution, n_row_est: LogEst) -> bool {
        let ctx = self.ctx;
        let n_loop = ctx.n_level;
        let mx_choice = if n_loop <= 1 {
            1
        } else if n_loop == 2 {
            5
        } else if self.p.n_err > 0 {
            1
        } else {
            self.compute_mx_choice(sol)
        };
        let ob = ctx.order_by.clone();
        let n_order_by = if ob.is_none() || n_row_est == 0 {
            0
        } else {
            ob.as_ref().map_or(0, |o| o.a.len())
        };
        let mut a_sort_cost = vec![0 as LogEst; n_order_by];
        let mut a_from: Vec<WherePath> = vec![WherePath::default()];
        a_from[0].n_row = self.p.n_query_loop.min(48);
        if n_order_by > 0 {
            a_from[0].is_ordered = if n_loop > 0 { -1 } else { n_order_by as i8 };
        }
        let mut mx_i = 0usize;
        let mut mx_cost: LogEst = 0;
        let mut mx_unsort: LogEst = 0;
        for i_loop in 0..n_loop {
            let mut a_to: Vec<WherePath> = Vec::new();
            for from in &a_from {
                for li in 0..self.loops.len() {
                    let (prereq, mask_self, flags, r_run, r_setup, l_n_out) = {
                        let l = &self.loops[li];
                        (
                            l.prereq,
                            l.mask_self,
                            l.flags(),
                            l.r_run,
                            l.r_setup,
                            l.n_out,
                        )
                    };
                    if prereq & !from.mask_loop != 0 || mask_self & from.mask_loop != 0 {
                        continue;
                    }
                    if flags & ws::AUTO_INDEX != 0 && from.n_row < 3 {
                        continue;
                    }
                    let mut r_unsort = r_run + from.n_row;
                    if r_setup != 0 {
                        r_unsort = log_est_add(r_setup, r_unsort);
                    }
                    r_unsort = log_est_add(r_unsort, from.r_unsort);
                    let n_out = from.n_row + l_n_out;
                    let mask_new = from.mask_loop | mask_self;
                    let mut is_ordered = from.is_ordered;
                    let rev_mask;
                    if is_ordered < 0 {
                        let mut rm = 0;
                        is_ordered = self.path_satisfies_order_by(
                            ob.as_deref().expect("an ORDER BY"),
                            true,
                            &from.a_loop,
                            ctx.wctrl,
                            i_loop,
                            li,
                            &mut rm,
                        );
                        rev_mask = rm;
                    } else {
                        rev_mask = from.rev_loop;
                    }
                    let r_cost;
                    if is_ordered >= 0 && (is_ordered as usize) < n_order_by {
                        if a_sort_cost[is_ordered as usize] == 0 {
                            a_sort_cost[is_ordered as usize] =
                                self.sorting_cost(n_row_est, n_order_by, is_ordered as usize);
                        }
                        r_cost = log_est_add(r_unsort, a_sort_cost[is_ordered as usize]) + 3;
                    } else {
                        r_cost = r_unsort;
                        r_unsort -= 2;
                    }
                    let mut jj = a_to
                        .iter()
                        .position(|t| {
                            t.mask_loop == mask_new
                                && (((t.is_ordered ^ is_ordered) as u8 & 0x80) == 0
                                    || i_loop == n_loop - 1)
                        })
                        .unwrap_or(a_to.len());
                    if jj >= a_to.len() {
                        if a_to.len() >= mx_choice
                            && (r_cost > mx_cost || (r_cost == mx_cost && r_unsort >= mx_unsort))
                        {
                            continue;
                        }
                        if a_to.len() < mx_choice {
                            a_to.push(WherePath::default());
                            jj = a_to.len() - 1;
                        } else {
                            jj = mx_i;
                        }
                    } else {
                        let to = &a_to[jj];
                        if to.r_cost < r_cost
                            || (to.r_cost == r_cost && to.n_row < n_out)
                            || (to.r_cost == r_cost && to.n_row == n_out && to.r_unsort < r_unsort)
                            || (to.r_cost == r_cost
                                && to.n_row == n_out
                                && to.r_unsort == r_unsort
                                && self.loop_is_no_better(li, to.a_loop[i_loop]))
                        {
                            continue;
                        }
                    }
                    let to = &mut a_to[jj];
                    to.mask_loop = from.mask_loop | mask_self;
                    to.rev_loop = rev_mask;
                    to.n_row = n_out;
                    to.r_cost = r_cost;
                    to.r_unsort = r_unsort;
                    to.is_ordered = is_ordered;
                    to.a_loop.clear();
                    to.a_loop.extend_from_slice(&from.a_loop[..i_loop]);
                    to.a_loop.push(li);
                    if a_to.len() >= mx_choice {
                        mx_i = 0;
                        mx_cost = a_to[0].r_cost;
                        mx_unsort = a_to[0].n_row;
                        for (j, t) in a_to.iter().enumerate().skip(1) {
                            if t.r_cost > mx_cost || (t.r_cost == mx_cost && t.r_unsort > mx_unsort)
                            {
                                mx_cost = t.r_cost;
                                mx_unsort = t.r_unsort;
                                mx_i = j;
                            }
                        }
                    }
                }
            }
            a_from = a_to;
        }
        if a_from.is_empty() {
            self.p.error_msg("no query solution");
            return false;
        }
        let from = a_from[0].clone();
        sol.levels = from.a_loop.clone();
        if ctx.wctrl & wf::WANT_DISTINCT != 0
            && ctx.wctrl & wf::DISTINCTBY == 0
            && sol.e_distinct == distinct::NOOP
            && n_row_est != 0
        {
            let mut not_used = 0;
            let rs = ctx.result_set.clone().expect("a result set");
            let rc = self.path_satisfies_order_by(
                &rs,
                false,
                &from.a_loop,
                wf::DISTINCTBY,
                n_loop - 1,
                from.a_loop[n_loop - 1],
                &mut not_used,
            );
            if rc as usize == rs.a.len() {
                sol.e_distinct = distinct::ORDERED;
            }
        }
        sol.b_ordered_inner_loop = false;
        if let Some(ob) = ob.as_deref() {
            sol.n_ob_sat = from.is_ordered;
            if ctx.wctrl & wf::DISTINCTBY != 0 {
                if from.is_ordered as usize == ob.a.len() && from.is_ordered >= 0 {
                    sol.e_distinct = distinct::ORDERED;
                }
            } else {
                sol.rev_mask = from.rev_loop;
                if sol.n_ob_sat <= 0 {
                    sol.n_ob_sat = 0;
                    if n_loop > 0 {
                        let f = self.loops[from.a_loop[n_loop - 1]].flags();
                        if f & ws::ONEROW == 0
                            && f & (ws::IPK | ws::COLUMN_IN) != (ws::IPK | ws::COLUMN_IN)
                        {
                            let mut m = 0;
                            let rc = self.path_satisfies_order_by(
                                ob,
                                true,
                                &from.a_loop,
                                wf2::ORDERBY_LIMIT,
                                n_loop - 1,
                                from.a_loop[n_loop - 1],
                                &mut m,
                            );
                            if rc as usize == ob.a.len() && rc >= 0 {
                                sol.b_ordered_inner_loop = true;
                                sol.rev_mask = m;
                            }
                        }
                    }
                } else if n_loop > 0
                    && sol.n_ob_sat == 1
                    && ctx.wctrl & (wf::ORDERBY_MIN | wf::ORDERBY_MAX) != 0
                {
                    sol.b_ordered_inner_loop = true;
                }
            }
            if ctx.wctrl & wf::SORTBYGROUP != 0
                && sol.n_ob_sat as usize == ob.a.len()
                && sol.n_ob_sat >= 0
                && n_loop > 0
            {
                let mut rm = 0;
                let n = self.path_satisfies_order_by(
                    ob,
                    true,
                    &from.a_loop,
                    0,
                    n_loop - 1,
                    from.a_loop[n_loop - 1],
                    &mut rm,
                );
                if n as usize == ob.a.len() && n >= 0 {
                    sol.sorted = true;
                    sol.rev_mask = rm;
                }
            }
        }
        sol.n_row_out = from.n_row;
        true
    }

    /// `whereLoopIsNoBetter`
    fn loop_is_no_better(&self, cand: usize, base: usize) -> bool {
        let c = &self.loops[cand];
        let b = &self.loops[base];
        if c.flags() & ws::INDEXED == 0 || b.flags() & ws::INDEXED == 0 {
            return true;
        }
        let ci = self
            .ctx
            .index(usize::from(c.i_tab), &c.index)
            .expect("an index");
        let bi = self
            .ctx
            .index(usize::from(b.i_tab), &b.index)
            .expect("an index");
        ci.sz_idx_row >= bi.sz_idx_row
    }

    /// `whereInterstageHeuristic`
    pub fn interstage_heuristic(&mut self, sol: &Solution) {
        for &li in &sol.levels {
            let (f, i_tab) = (self.loops[li].flags(), self.loops[li].i_tab);
            if f & ws::VIRTUALTABLE != 0 {
                break;
            }
            if f & (ws::COLUMN_EQ | ws::COLUMN_NULL | ws::COLUMN_IN) != 0 {
                for l in &mut self.loops {
                    if l.i_tab != i_tab {
                        continue;
                    }
                    if l.flags() & (ws::CONSTRAINT | ws::AUTO_INDEX) != 0 {
                        continue;
                    }
                    l.prereq = ALLBITS;
                }
            } else {
                break;
            }
        }
    }

    /// `whereShortCut`: the loop for a lookup of one row by a unique key,
    /// if that is what the query is.
    pub fn short_cut(&mut self, sol: &mut Solution) -> bool {
        let ctx = self.ctx;
        if ctx.wctrl & wf2::OR_SUBCLAUSE != 0 {
            return false;
        }
        let item = &ctx.src.a[0];
        let tab = &ctx.tabs[0];
        if tab.is_virtual() || item.fg.is_indexed_by || item.fg.not_indexed {
            return false;
        }
        let i_cur = item.i_cursor;
        let chain = [&ctx.wc];
        let mut l = WhereLoop::default();
        let mut equiv = 1;
        let (mut s, mut t) = WhereScan::init(self.p, &chain, i_cur, -1, wo::EQ | wo::IS, None);
        while let Some(tr) = t {
            if s.term(tr).prereq_right == 0 {
                break;
            }
            t = s.next(self.p);
        }
        if let Some(tr) = t {
            equiv = s.i_equiv;
            l.set_flags(ws::COLUMN_EQ | ws::IPK | ws::ONEROW);
            l.l_term = vec![Some(tr)];
            l.n_eq = 1;
            l.r_run = 33;
        } else {
            for (ii, idx) in tab.indexes.iter().enumerate() {
                if !idx.is_unique() || idx.part_idx_where.is_some() || idx.n_key_col > 3 {
                    continue;
                }
                let op_mask = if idx.uniq_not_null {
                    wo::EQ | wo::IS
                } else {
                    wo::EQ
                };
                let mut terms = Vec::new();
                let mut j = 0;
                while j < usize::from(idx.n_key_col) {
                    let (mut s, mut t) =
                        WhereScan::init(self.p, &chain, i_cur, j as i32, op_mask, Some((tab, idx)));
                    while let Some(tr) = t {
                        if s.term(tr).prereq_right == 0 {
                            break;
                        }
                        t = s.next(self.p);
                    }
                    let Some(tr) = t else { break };
                    equiv = s.i_equiv;
                    terms.push(Some(tr));
                    j += 1;
                }
                if j != usize::from(idx.n_key_col) {
                    continue;
                }
                l.set_flags(ws::COLUMN_EQ | ws::ONEROW | ws::INDEXED);
                if idx.is_covering || item.col_used & idx.col_not_idxed == 0 {
                    l.add_flags(ws::IDX_ONLY);
                }
                l.n_eq = j as u16;
                l.l_term = terms;
                l.index = IdxRef::Table(ii);
                l.r_run = 39;
                break;
            }
        }
        if l.flags() != 0 {
            l.n_out = 1;
            l.mask_self = 1;
            if equiv > 1 {
                l.add_flags(ws::TRANSCONS);
            }
            self.loops.push(l);
            sol.levels = vec![self.loops.len() - 1];
            sol.n_row_out = 1;
            if let Some(ob) = &ctx.order_by {
                sol.n_ob_sat = ob.a.len() as i8;
            }
            if ctx.wctrl & wf::WANT_DISTINCT != 0 {
                sol.e_distinct = distinct::UNIQUE;
            }
            return true;
        }
        false
    }
}

/// Whether two FROM items are the same table (C compares `pSTab`).
fn same_tab(a: &super::ast::SrcItem, b: &super::ast::SrcItem) -> bool {
    match (&a.tab, &b.tab) {
        (Some(super::ast::TabRef::Eph(x)), Some(super::ast::TabRef::Eph(y))) => x.same(y),
        (Some(x), Some(y)) => x == y,
        _ => false,
    }
}

/// `InLoop`
#[derive(Debug, Clone, Copy, Default)]
pub struct InLoop {
    /// `iCur`
    pub i_cur: i32,
    /// `addrInTop`
    pub addr_in_top: i32,
    /// `iBase`
    pub i_base: i32,
    /// `nPrefix`
    pub n_prefix: i32,
    /// `eEndLoopOp`
    pub e_end_loop_op: u8,
}

/// `WhereRightJoin`
#[derive(Debug, Clone, Copy, Default)]
pub struct WhereRightJoin {
    /// `iMatch`
    pub i_match: i32,
    /// `regBloom`
    pub reg_bloom: i32,
    /// `regReturn`
    pub reg_return: i32,
    /// `addrSubrtn`
    pub addr_subrtn: i32,
    /// `endSubrtn`
    pub end_subrtn: i32,
}

/// One loop of the generated code (`WhereLevel`).
#[derive(Debug, Clone, Default)]
pub struct WhereLevel {
    /// `iLeftJoin`
    pub i_left_join: i32,
    /// `iTabCur`
    pub i_tab_cur: i32,
    /// `iIdxCur`
    pub i_idx_cur: i32,
    /// `addrBrk`
    pub addr_brk: i32,
    /// `addrHalt`
    pub addr_halt: i32,
    /// `addrNxt`
    pub addr_nxt: i32,
    /// `addrSkip`
    pub addr_skip: i32,
    /// `addrCont`
    pub addr_cont: i32,
    /// `addrFirst`
    pub addr_first: i32,
    /// `addrBody`
    pub addr_body: i32,
    /// `regBignull`
    pub reg_bignull: i32,
    /// `addrBignull`
    pub addr_bignull: i32,
    /// `iLikeRepCntr`
    pub i_like_rep_cntr: u32,
    /// `addrLikeRep`
    pub addr_like_rep: i32,
    /// `regFilter`
    pub reg_filter: i32,
    /// `pRJ`
    pub rj: Option<WhereRightJoin>,
    /// `iFrom`
    pub i_from: usize,
    /// `op`
    pub op: u8,
    /// `p3`
    pub p3: i32,
    /// `p5`
    pub p5: u16,
    /// `p1`
    pub p1: i32,
    /// `p2`
    pub p2: i32,
    /// `u.in.aInLoop`
    pub in_loops: Vec<InLoop>,
    /// `u.pCoveringIdx`
    pub covering_idx: Option<IdxRef>,
    /// `pWLoop`
    pub wloop: WhereLoop,
    /// `notReady`
    pub not_ready: Bitmask,
}

/// `WhereInfo`: the state of the loops from `sqlite3WhereBegin` to
/// `sqlite3WhereEnd`.
#[derive(Debug, Default)]
pub struct WhereInfo {
    /// The FROM and WHERE clauses.
    pub ctx: WhereCtx,
    /// `aiCurOnePass`
    pub ai_cur_one_pass: [i32; 2],
    /// `iContinue`
    pub i_continue: i32,
    /// `iBreak`
    pub i_break: i32,
    /// `savedNQueryLoop`
    pub saved_n_query_loop: i16,
    /// `nOBSat`
    pub n_ob_sat: i8,
    /// `eOnePass`
    pub e_one_pass: u8,
    /// `eDistinct`
    pub e_distinct: u8,
    /// `bDeferredSeek`
    pub b_deferred_seek: bool,
    /// `untestedTerms`
    pub untested_terms: bool,
    /// `bOrderedInnerLoop`
    pub b_ordered_inner_loop: bool,
    /// `sorted`
    pub sorted: bool,
    /// `nRowOut`
    pub n_row_out: LogEst,
    /// `iTop`
    pub i_top: i32,
    /// `iEndWhere`
    pub i_end_where: i32,
    /// `revMask`
    pub rev_mask: Bitmask,
    /// `a[0..nLevel]`
    pub levels: Vec<WhereLevel>,
    /// `pSelect->iOffset` (for a virtual table's OFFSET constraint).
    pub i_offset: i32,
}

impl WhereInfo {
    /// `sqlite3WhereIsOrdered`
    pub fn is_ordered(&self) -> i32 {
        i32::from(self.n_ob_sat.max(0))
    }

    /// `sqlite3WhereOrderByLimitOptLabel`
    pub fn order_by_limit_opt_label(&self) -> i32 {
        if !self.b_ordered_inner_loop {
            return self.i_continue;
        }
        let inner = self.levels.last().expect("a level");
        if inner.rj.is_some() {
            self.i_continue
        } else {
            inner.addr_nxt
        }
    }

    /// `sqlite3WhereMinMaxOptEarlyOut`
    pub fn min_max_opt_early_out(&self, p: &mut Parse) {
        if !self.b_ordered_inner_loop || self.n_ob_sat == 0 {
            return;
        }
        for l in self.levels.iter().rev() {
            if l.wloop.flags() & ws::COLUMN_IN != 0 {
                p.vdbe().goto(l.addr_nxt);
                return;
            }
        }
        p.vdbe().goto(self.i_break);
    }

    /// The index a level's loop uses.
    pub fn level_index<'s>(&'s self, l: &'s WhereLevel) -> Option<&'s Index> {
        self.ctx.index(usize::from(l.wloop.i_tab), &l.wloop.index)
    }
}

/// `exprIsDeterministic`
fn expr_is_deterministic(e: &Expr) -> bool {
    if e.op == tk::FUNCTION && !e.has(ep::CONST_FUNC) {
        return false;
    }
    if matches!(e.x, super::ast::ExprX::Select(_)) {
        return false;
    }
    if e.has(ep::TOKEN_ONLY | ep::LEAF) {
        return true;
    }
    [e.left.as_deref(), e.right.as_deref()]
        .into_iter()
        .flatten()
        .all(expr_is_deterministic)
        && list_exprs(e.list()).all(expr_is_deterministic)
        && match e.win() {
            Some(w) => {
                list_exprs(w.partition.as_deref()).all(expr_is_deterministic)
                    && list_exprs(w.order_by.as_deref()).all(expr_is_deterministic)
                    && w.filter.as_deref().map_or(true, expr_is_deterministic)
            }
            None => true,
        }
}

/// The table of a FROM item, as a copy.
fn item_table(p: &Parse, it: &super::ast::SrcItem) -> Table {
    it.tab
        .as_ref()
        .and_then(|t| super::exprinfo::with_tab(p.db, t, Table::clone))
        .unwrap_or_default()
}

/// `sPk` for a table.
fn pk_index(tab: &Table) -> Index {
    Index {
        n_key_col: 1,
        n_column: 1,
        ai_column: vec![-1],
        ai_row_log_est: vec![tab.n_row_log_est, 0],
        on_error: super::ast::oe::REPLACE,
        sz_idx_row: 3,
        idx_type: idxtype::IPK,
        coll: vec![b"BINARY".to_vec()],
        coll_dflt: vec![true],
        sort_order: vec![0],
        table: tab.name.clone(),
        ..Default::default()
    }
}

/// The database a table is in.
pub fn tab_db(t: &Table) -> usize {
    t.i_db
}

/// `whereOmitNoopJoin`
fn omit_noop_join(wi: &mut WhereInfo, not_ready: Bitmask) -> Bitmask {
    let ctx = &wi.ctx;
    let mut not_ready = not_ready;
    let mut tab_used = super::whereexpr::list_usage(&ctx.mask, ctx.result_set.as_deref());
    if let Some(ob) = ctx.order_by.as_deref() {
        tab_used |= super::whereexpr::list_usage(&ctx.mask, Some(ob));
    }
    let has_right_join = ctx.src.a[0].fg.jointype & jt::LTORJ != 0;
    let mut i = wi.levels.len() - 1;
    while i >= 1 {
        let l = &wi.levels[i].wloop;
        let item = &wi.ctx.src.a[usize::from(l.i_tab)];
        let skip = item.fg.jointype & (jt::LEFT | jt::RIGHT) != jt::LEFT
            || (wi.ctx.wctrl & wf::WANT_DISTINCT == 0 && l.flags() & ws::ONEROW == 0)
            || tab_used & l.mask_self != 0
            || wi.ctx.wc.a.iter().any(|t| {
                (t.prereq_all & l.mask_self != 0
                    && (!t.expr.has(ep::OUTER_ON) || t.expr.w != item.i_cursor))
                    || (has_right_join && t.expr.has(ep::INNER_ON) && t.expr.w == item.i_cursor)
            });
        if !skip {
            let m1 = (1u64 << i) - 1;
            wi.rev_mask = (m1 & wi.rev_mask) | ((wi.rev_mask >> 1) & !m1);
            let ms = l.mask_self;
            not_ready &= !ms;
            for t in &mut wi.ctx.wc.a {
                if t.prereq_all & ms != 0 {
                    t.set_flags(term::CODED);
                    t.prereq_all = 0;
                }
            }
            wi.levels.remove(i);
            wi.ctx.n_level -= 1;
        }
        i -= 1;
    }
    not_ready
}

/// Set `TF_MaybeReanalyze` on the schema's tables of the FROM items in
/// `mask`.
fn set_maybe_reanalyze(p: &mut Parse, ctx: &WhereCtx, mask: Bitmask) {
    for (i, t) in ctx.tabs.iter().enumerate().take(BMS as usize) {
        if mask & (1u64 << i) != 0 && t.is_ordinary() {
            if let Some(st) =
                p.db.dbs
                    .get_mut(t.i_db)
                    .and_then(|d| d.schema.tbl_hash.find_mut(&t.name))
            {
                st.tab_flags |= super::schema::tf::MAYBE_REANALYZE;
            }
        }
    }
}

/// `whereCheckIfBloomFilterIsUseful`; returns the FROM items whose tables
/// get `TF_MaybeReanalyze`.
fn check_if_bloom_filter_is_useful(wi: &mut WhereInfo) -> Bitmask {
    let mut reanalyze: Bitmask = 0;
    let mut n_search: LogEst = 0;
    for l in &wi.levels {
        let lp = &l.wloop;
        let tab = &wi.ctx.tabs[usize::from(lp.i_tab)];
        if tab.tab_flags & super::schema::tf::HAS_STAT1 == 0 {
            break;
        }
        reanalyze |= 1u64 << lp.i_tab;
        let req = ws::SELFCULL | ws::COLUMN_EQ;
        if !std::ptr::eq(l, &wi.levels[0])
            && lp.flags() & req == req
            && loop_bloomable(&wi.ctx, lp)
            && n_search > tab.n_row_log_est
        {
            lp.add_flags(ws::BLOOMFILTER);
            lp.set_flags(lp.flags() & !ws::IDX_ONLY);
        }
        n_search += lp.n_out;
    }
    reanalyze
}

/// `sqlite3WhereLoopBloomable`
fn loop_bloomable(ctx: &WhereCtx, l: &WhereLoop) -> bool {
    if l.flags() & ws::IPK != 0 {
        return true;
    }
    if l.flags() & ws::INDEXED == 0 {
        return false;
    }
    let tab = &ctx.tabs[usize::from(l.i_tab)];
    let idx = ctx.index(usize::from(l.i_tab), &l.index).expect("an index");
    index_bloomable(tab, idx, usize::from(l.n_eq))
}

/// `sqlite3IndexBloomable`
pub fn index_bloomable(tab: &Table, idx: &Index, n_eq: usize) -> bool {
    for i in 0..n_eq {
        let c = idx.ai_column[i];
        if c >= 0
            && !idx.coll[i].is_empty()
            && crate::util::strings::str_icmp(&idx.coll[i], b"BINARY") != 0
        {
            return false;
        }
        if c >= 0 {
            let a = tab.cols[c as usize].affinity;
            if a == crate::vdbe::mem::aff::REAL {
                return false;
            }
        }
    }
    true
}

/// `sqlite3WhereBegin`.  The FROM clause goes into the result (and comes
/// back from [`where_end`]); on an error it is given back.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub fn where_begin(
    p: &mut Parse,
    src: SrcList,
    where_: Option<&Expr>,
    order_by: Option<&ExprList>,
    result_set: Option<&ExprList>,
    select: Option<&Select>,
    select_order_by: Option<&ExprList>,
    wctrl: u16,
    aux: i32,
) -> Result<Box<WhereInfo>, SrcList> {
    let mut wctrl = wctrl;
    let mut order_by = order_by;
    if order_by.is_some_and(|o| o.a.len() >= BMS as usize) {
        order_by = None;
        wctrl &= !wf::WANT_DISTINCT;
        wctrl |= wf2::KEEP_ALL_JOINS;
    }
    if src.a.len() > BMS as usize {
        p.error_msg(format!("at most {BMS} tables in a join"));
        return Err(src);
    }
    let n_tab_list = if wctrl & wf2::OR_SUBCLAUSE != 0 {
        1
    } else {
        src.a.len()
    };
    let mut wi = Box::new(WhereInfo::default());
    wi.ctx.tabs = src.a.iter().map(|it| item_table(p, it)).collect();
    wi.ctx.pks = wi.ctx.tabs.iter().map(pk_index).collect();
    wi.ctx.dbs = src
        .a
        .iter()
        .map(|it| match &it.tab {
            Some(super::ast::TabRef::Schema { i_db, .. }) => *i_db as i32,
            _ => -1,
        })
        .collect();
    wi.ctx.src = src;
    wi.ctx.order_by = order_by.map(|o| Box::new(o.clone()));
    wi.ctx.result_set = result_set.map(|o| Box::new(o.clone()));
    wi.ai_cur_one_pass = [-1, -1];
    wi.ctx.n_level = n_tab_list;
    wi.i_break = p.make_label();
    wi.i_continue = wi.i_break;
    wi.ctx.wctrl = wctrl;
    wi.ctx.i_limit = aux as LogEst;
    wi.saved_n_query_loop = p.n_query_loop;
    if let Some(s) = select {
        wi.i_offset = s.i_offset;
        wi.ctx.has_select = true;
        wi.ctx.n_result = s.e_list.as_ref().map_or(0, |l| l.a.len());
        let mut v: Vec<Expr> = Vec::new();
        v.extend(list_exprs(s.e_list.as_deref()).cloned());
        v.extend(s.where_.as_deref().cloned());
        v.extend(list_exprs(s.group_by.as_deref()).cloned());
        v.extend(s.having.as_deref().cloned());
        v.extend(list_exprs(s.order_by.as_deref().or(select_order_by)).cloned());
        v.extend(s.limit.as_deref().cloned());
        wi.ctx.cov_exprs = v;
    }
    if let Some(w) = where_ {
        super::whereexpr::where_split(&mut wi.ctx.wc, w, tk::AND, None);
    } else {
        wi.ctx.wc.op = tk::AND;
    }
    if n_tab_list == 0 {
        if let Some(o) = order_by {
            wi.n_ob_sat = o.a.len() as i8;
        }
        if wctrl & wf::WANT_DISTINCT != 0 && p.db.opt_enabled(opt::DISTINCT_OPT) {
            wi.e_distinct = distinct::UNIQUE;
        }
        if select.is_some_and(|s| s.sel_flags & super::ast::sf::MULTI_VALUE == 0) {
            p.explain_qp(false, "SCAN CONSTANT ROW");
        }
    } else {
        for ii in 0..wi.ctx.src.a.len() {
            let it = &wi.ctx.src.a[ii];
            wi.ctx.mask.create_mask(it.i_cursor);
            if it.fg.is_tab_func {
                tab_func_args(p, &mut wi.ctx, ii);
            }
        }
    }
    {
        let ctx = &mut wi.ctx;
        let mut wc = std::mem::take(&mut ctx.wc);
        let mut a = super::whereexpr::Analysis {
            p: &mut *p,
            src: &ctx.src,
            mask: &ctx.mask,
        };
        super::whereexpr::where_expr_analyze(&mut a, &mut wc);
        ctx.wc = wc;
    }
    if let Some(s) = select.filter(|s| s.limit.is_some()) {
        add_limit(p, &mut wi.ctx, s, s.order_by.as_deref().or(select_order_by));
    }
    if p.n_err > 0 {
        return Err(std::mem::take(&mut wi.ctx.src));
    }
    for ii in 0..wi.ctx.wc.n_base {
        let t = &wi.ctx.wc.a[ii];
        if t.flags() & term::VIRTUAL != 0 {
            continue;
        }
        if t.prereq_all == 0
            && (n_tab_list == 0 || expr_is_deterministic(&t.expr))
            && !(t.expr.has(ep::INNER_ON) && wi.ctx.src.a[0].fg.jointype & jt::LTORJ != 0)
        {
            let mut e = std::mem::replace(&mut wi.ctx.wc.a[ii].expr, Box::new(Expr::new(0)));
            super::exprcode::if_false(p, &mut e, wi.i_break, super::codegen::JUMPIFNULL);
            wi.ctx.wc.a[ii].expr = e;
            wi.ctx.wc.a[ii].set_flags(term::CODED);
        }
    }
    if wctrl & wf::WANT_DISTINCT != 0 {
        let rs = result_set.cloned().unwrap_or_default();
        if !p.db.opt_enabled(opt::DISTINCT_OPT) {
            // The DISTINCT optimization is turned off.
            wctrl &= !wf::WANT_DISTINCT;
            wi.ctx.wctrl &= !wf::WANT_DISTINCT;
        } else if is_distinct_redundant(p, &wi.ctx, &rs) {
            wi.e_distinct = distinct::UNIQUE;
        } else if order_by.is_none() {
            wi.ctx.wctrl |= wf::DISTINCTBY;
            wi.ctx.order_by = Some(Box::new(rs));
        }
    }
    let mut sol = Solution {
        e_distinct: wi.e_distinct,
        n_ob_sat: wi.n_ob_sat,
        ..Default::default()
    };
    let loops;
    let mut reanalyze: Bitmask;
    {
        let mut pl = Planner {
            p: &mut *p,
            ctx: &wi.ctx,
            loops: Vec::new(),
            plan_limit: 0,
            bld_flags1: 0,
            reanalyze: 0,
            m_unusable: 0,
        };
        if n_tab_list != 1 || !pl.short_cut(&mut sol) {
            let n_err0 = pl.p.n_err;
            pl.add_all();
            // An error from whereLoopAddAll goes to whereBeginError.
            if pl.p.n_err == n_err0 {
                pl.path_solver(&mut sol, 0);
                if wi.ctx.order_by.is_some() && pl.p.n_err == 0 {
                    pl.interstage_heuristic(&sol);
                    let est = if sol.n_row_out < 0 {
                        1
                    } else {
                        sol.n_row_out + 1
                    };
                    pl.path_solver(&mut sol, est);
                }
                if wi.ctx.wctrl & wf::WANT_DISTINCT != 0 {
                    sol.n_row_out -= 30;
                }
            }
        }
        loops = std::mem::take(&mut pl.loops);
        reanalyze = pl.reanalyze;
    }
    if p.n_err > 0 {
        p.n_query_loop = wi.saved_n_query_loop;
        return Err(std::mem::take(&mut wi.ctx.src));
    }
    wi.n_ob_sat = sol.n_ob_sat;
    wi.e_distinct = sol.e_distinct;
    wi.rev_mask = sol.rev_mask;
    wi.b_ordered_inner_loop = sol.b_ordered_inner_loop;
    wi.sorted = sol.sorted;
    wi.n_row_out = sol.n_row_out;
    wi.levels = sol
        .levels
        .iter()
        .map(|&li| {
            let l = loops[li].clone();
            let i_from = usize::from(l.i_tab);
            WhereLevel {
                i_from,
                i_tab_cur: wi.ctx.src.a[i_from].i_cursor,
                wloop: l,
                ..Default::default()
            }
        })
        .collect();
    if wi.ctx.order_by.is_none() && p.db.flags & crate::connection::flags::REVERSE_ORDER != 0 {
        for (ii, it) in wi.ctx.src.a.iter().enumerate() {
            let m10d_yes = it.fg.is_cte
                && it
                    .cte_use
                    .as_ref()
                    .is_some_and(|c| c.lock().e_m10d == super::ast::m10d::YES)
                && matches!(&it.u4, super::ast::SrcU4::Subq(q) if q.select.order_by.is_some());
            if !m10d_yes {
                wi.rev_mask |= 1u64 << ii;
            }
        }
    }
    let mut not_ready: Bitmask = !0;
    if wi.levels.len() >= 2
        && result_set.is_some()
        && wctrl & (wf::AGG_DISTINCT | wf2::KEEP_ALL_JOINS) == 0
        && p.db.opt_enabled(opt::OMIT_NOOP_JOIN)
    {
        not_ready = omit_noop_join(&mut wi, not_ready);
    }
    if wi.levels.len() >= 2 && p.db.opt_enabled(opt::BLOOM_FILTER) {
        reanalyze |= check_if_bloom_filter_is_useful(&mut wi);
    }
    set_maybe_reanalyze(p, &wi.ctx, reanalyze);
    p.n_query_loop = p.n_query_loop.saturating_add(wi.n_row_out);
    // UPDATE and DELETE: can the rows be changed as the loop finds them?
    let mut b_fordelete = 0u16;
    if wctrl & wf2::ONEPASS_DESIRED != 0 {
        let ws_flags = wi.levels[0].wloop.flags();
        let b_onerow = ws_flags & ws::ONEROW != 0;
        let tab0 = &wi.ctx.tabs[wi.levels[0].i_from];
        if b_onerow
            || (wctrl & wf2::ONEPASS_MULTIROW != 0
                && !tab0.is_virtual()
                && (ws_flags & ws::MULTI_OR == 0 || wctrl & wf2::DUPLICATES_OK != 0)
                && p.db.opt_enabled(opt::ONE_PASS))
        {
            wi.e_one_pass = if b_onerow {
                ONEPASS_SINGLE
            } else {
                ONEPASS_MULTI
            };
            if tab0.has_rowid() && ws_flags & ws::IDX_ONLY != 0 {
                if wctrl & wf2::ONEPASS_MULTIROW != 0 {
                    b_fordelete = OPFLAG_FORDELETE;
                }
                wi.levels[0].wloop.set_flags(ws_flags & !ws::IDX_ONLY);
            }
        }
    }
    let n_levels = wi.levels.len();
    for ii in 0..n_levels {
        let i_from = wi.levels[ii].i_from;
        let tab = wi.ctx.tabs[i_from].clone();
        let i_db_i = wi.ctx.dbs[i_from];
        let i_db = i_db_i.max(0) as usize;
        let jointype = wi.ctx.src.a[i_from].fg.jointype;
        let i_cursor = wi.ctx.src.a[i_from].i_cursor;
        let col_used = wi.ctx.src.a[i_from].col_used;
        let flags = wi.levels[ii].wloop.flags();
        wi.levels[ii].addr_brk = p.make_label();
        wi.levels[ii].addr_halt = if ii == 0 || jointype & jt::LEFT != 0 {
            wi.levels[ii].addr_brk
        } else if wi.levels[ii - 1].rj.is_some() {
            wi.levels[ii - 1].addr_brk
        } else {
            wi.levels[ii - 1].addr_halt
        };
        if tab.tab_flags & super::schema::tf::EPHEMERAL != 0 || tab.is_view() {
            // Nothing to open.
        } else if flags & ws::VIRTUALTABLE != 0 {
            match super::vtab::get_vtable(p.db, &tab) {
                Some(vt) => {
                    p.vdbe().add_op4(op::V_OPEN, i_cursor, 0, 0, P4::Vtab(vt));
                }
                None => p.error_msg(format!(
                    "no such table: {}",
                    crate::util::bstr::bstr(&tab.name)
                )),
            }
        } else if tab.is_virtual() {
            // (Nothing to open.)
        } else if (flags & ws::IDX_ONLY == 0 && wctrl & wf2::OR_SUBCLAUSE == 0)
            || jointype & (jt::LTORJ | jt::RIGHT) != 0
        {
            let opc = if wi.e_one_pass != ONEPASS_OFF {
                wi.ai_cur_one_pass[0] = i_cursor;
                op::OPEN_WRITE
            } else {
                op::OPEN_READ
            };
            p.open_table(i_cursor, i_db, &tab, opc);
            if wi.e_one_pass == ONEPASS_OFF
                && (tab.cols.len() as i32) < BMS
                && tab.tab_flags
                    & (super::schema::tf::HAS_GENERATED | super::schema::tf::WITHOUT_ROWID)
                    == 0
                && flags & (ws::AUTO_INDEX | ws::BLOOMFILTER) == 0
            {
                let n = 64 - col_used.leading_zeros() as i32;
                p.vdbe().change_p4(-1, P4::Int32(n));
            }
            p.vdbe().change_p5(b_fordelete);
            if ii >= 2
                && jointype & (jt::LTORJ | jt::LEFT) == 0
                && wi.levels[ii].addr_halt == wi.levels[0].addr_halt
            {
                let b = wi.i_break;
                p.vdbe().add_op2(op::IF_EMPTY, i_cursor, b);
            }
        } else {
            p.table_lock(i_db, tab.tnum, false, &tab.name);
        }
        if flags & ws::INDEXED != 0 {
            let ix = wi.level_index(&wi.levels[ii]).expect("an index").clone();
            let i_index_cur;
            let mut opc = op::OPEN_READ;
            if !tab.has_rowid() && ix.is_primary_key() && wctrl & wf2::OR_SUBCLAUSE != 0 {
                i_index_cur = wi.levels[ii].i_tab_cur;
                opc = 0;
            } else if wi.e_one_pass != ONEPASS_OFF {
                let k = tab
                    .indexes
                    .iter()
                    .position(|x| x.name == ix.name)
                    .expect("the index");
                i_index_cur = aux + k as i32;
                opc = op::OPEN_WRITE;
                wi.ai_cur_one_pass[1] = i_index_cur;
            } else if aux != 0 && wctrl & wf2::OR_SUBCLAUSE != 0 {
                i_index_cur = aux;
                opc = op::REOPEN_IDX;
            } else {
                i_index_cur = p.n_tab;
                p.n_tab += 1;
                if ix.b_has_expr && p.db.opt_enabled(opt::INDEXED_EXPR) {
                    let item = wi.ctx.src.a[i_from].clone();
                    add_indexed_expr(p, &tab, &ix, i_index_cur, &item);
                }
                if let Some(w) = ix.part_idx_where.as_deref() {
                    if jointype & jt::RIGHT == 0 {
                        let item = wi.ctx.src.a[i_from].clone();
                        part_idx_expr_record(p, &tab, w, i_index_cur, &item);
                    }
                }
            }
            wi.levels[ii].i_idx_cur = i_index_cur;
            if opc != 0 {
                p.vdbe()
                    .add_op3(opc, i_index_cur, ix.tnum as i32, i_db as i32);
                p.set_p4_key_info(&ix);
                let f = wi.levels[ii].wloop.flags();
                if f & ws::CONSTRAINT != 0
                    && f & (ws::COLUMN_RANGE | ws::SKIPSCAN) == 0
                    && f & ws::BIGNULL_SORT == 0
                    && f & ws::IN_SEEKSCAN == 0
                    && wctrl & wf::ORDERBY_MIN == 0
                    && wi.e_distinct != distinct::ORDERED
                {
                    p.vdbe().change_p5(OPFLAG_SEEKEQ);
                }
                p.vdbe().comment(ix.name.clone());
            }
        }
        if i_db_i >= 0 {
            p.code_verify_schema(i_db);
        }
        if jointype & jt::RIGHT != 0 {
            let i_match = p.n_tab;
            p.n_tab += 1;
            p.n_mem += 1;
            let reg_return = p.n_mem;
            p.vdbe().add_op2(op::NULL, 0, reg_return);
            let bloomable = if tab.has_rowid() {
                p.vdbe().add_op2(op::OPEN_EPHEMERAL, i_match, 1);
                let k = super::codegen::key_info_alloc(p, 1, 0);
                p.vdbe().change_p4(-1, P4::KeyInfo(std::sync::Arc::new(k)));
                true
            } else {
                let pk = tab.indexes[tab.primary_key_index().expect("a primary key")].clone();
                p.vdbe()
                    .add_op2(op::OPEN_EPHEMERAL, i_match, i32::from(pk.n_key_col));
                p.set_p4_key_info(&pk);
                index_bloomable(&tab, &pk, usize::from(pk.n_key_col))
            };
            let reg_bloom = if bloomable {
                p.n_mem += 1;
                let rb = p.n_mem;
                p.vdbe().add_op2(op::BLOB, 65536, rb);
                rb
            } else {
                0
            };
            wi.levels[ii].rj = Some(WhereRightJoin {
                i_match,
                reg_bloom,
                reg_return,
                addr_subrtn: 0,
                end_subrtn: 0,
            });
            let lp = &wi.levels[ii].wloop;
            lp.set_flags(lp.flags() & !ws::IDX_ONLY);
            wi.n_ob_sat = 0;
            wi.e_distinct = distinct::UNORDERED;
        }
    }
    wi.i_top = p.current_addr();
    for ii in 0..n_levels {
        if p.n_err > 0 {
            p.n_query_loop = wi.saved_n_query_loop;
            return Err(std::mem::take(&mut wi.ctx.src));
        }
        let i_from = wi.levels[ii].i_from;
        let ws_flags = wi.levels[ii].wloop.flags();
        if wi.ctx.src.a[i_from].fg.is_materialized {
            let (reg_return, addr_fill) = match &wi.ctx.src.a[i_from].u4 {
                super::ast::SrcU4::Subq(q) => (q.reg_return, q.addr_fill_sub),
                _ => (0, 0),
            };
            let i_once = if wi.ctx.src.a[i_from].fg.is_correlated {
                0
            } else {
                p.vdbe().add_op0(op::ONCE)
            };
            p.vdbe().add_op2(op::GOSUB, reg_return, addr_fill);
            let name = super::select::src_item_name(&wi.ctx.src.a[i_from]);
            let mut c = b"materialize ".to_vec();
            c.extend(name);
            p.vdbe().comment(c);
            if i_once != 0 {
                p.vdbe().jump_here(i_once);
            }
        }
        if ws_flags & (ws::AUTO_INDEX | ws::BLOOMFILTER) != 0 {
            if ws_flags & ws::AUTO_INDEX != 0 {
                super::wherecode::construct_automatic_index(p, &mut wi, not_ready, ii);
            } else {
                super::wherecode::construct_bloom_filter(p, &mut wi, ii, not_ready);
            }
        }
        super::wherecode::explain_one_scan(p, &wi, ii, wctrl);
        wi.levels[ii].addr_body = p.current_addr();
        not_ready = super::wherecode::code_one_loop_start(p, &mut wi, ii, not_ready);
        wi.i_continue = wi.levels[ii].addr_cont;
    }
    wi.i_end_where = p.current_addr();
    Ok(wi)
}

/// `OPFLAG_SEEKEQ`
pub const OPFLAG_SEEKEQ: u16 = 0x02;

/// `translateColumnToCopy`
pub fn translate_column_to_copy(
    p: &mut Parse,
    i_start: i32,
    i_tab_cur: i32,
    i_register: i32,
    i_autoidx_cur: i32,
) {
    let v = p.vdbe();
    let i_end = v.current_addr();
    for a in i_start..i_end {
        let o = v.get_op(a);
        if o.p1 != i_tab_cur {
            continue;
        }
        if o.opcode == op::COLUMN {
            o.opcode = op::COPY;
            o.p1 = o.p2 + i_register;
            o.p2 = o.p3;
            o.p3 = 0;
            o.p5 = 2;
        } else if o.opcode == op::ROWID {
            o.opcode = op::SEQUENCE;
            o.p1 = i_autoidx_cur;
        }
    }
}

/// `sqlite3WhereEnd`: closes the loops; gives back the FROM clause.
#[allow(clippy::too_many_lines)]
pub fn where_end(p: &mut Parse, mut wi: Box<WhereInfo>) -> SrcList {
    let i_end = p.current_addr();
    let mut addr_seek = 0;
    let mut n_rj = 0;
    for i in (0..wi.levels.len()).rev() {
        if wi.levels[i].rj.is_some() {
            // The end of the subroutine that is the interior of the loop
            // of the right table of a RIGHT JOIN.
            let ac = wi.levels[i].addr_cont;
            p.resolve_label(ac);
            wi.levels[i].addr_cont = p.make_label();
            let end = p.current_addr();
            let rj = wi.levels[i].rj.as_mut().expect("a RIGHT JOIN");
            rj.end_subrtn = end;
            let (ret, sub) = (rj.reg_return, rj.addr_subrtn);
            p.vdbe().add_op3(op::RETURN, ret, sub, 1);
            n_rj += 1;
        }
        let lv = wi.levels[i].clone();
        let lp = &lv.wloop;
        if lv.op != op::NOOP {
            let idx = wi.level_index(&lv).cloned();
            if wi.e_distinct == distinct::ORDERED
                && i == wi.levels.len() - 1
                && lp.flags() & ws::INDEXED != 0
                && idx.as_ref().is_some_and(|x| x.has_stat1)
                && lp.n_distinct_col.get() > 0
                && idx
                    .as_ref()
                    .is_some_and(|x| x.ai_row_log_est[usize::from(lp.n_distinct_col.get())] >= 36)
            {
                let n = i32::from(lp.n_distinct_col.get());
                let r1 = p.n_mem + 1;
                let mut addr_if_null = 0;
                if lv.i_left_join != 0 {
                    addr_if_null = p.vdbe().add_op2(op::IF_NULL_ROW, lv.i_idx_cur, r1);
                }
                for j in 0..n {
                    p.vdbe().add_op3(op::COLUMN, lv.i_idx_cur, j, r1 + j);
                }
                p.n_mem += n + 1;
                let o = if lv.op == op::PREV {
                    op::SEEK_LT
                } else {
                    op::SEEK_GT
                };
                addr_seek = p.vdbe().add_op4_int(o, lv.i_idx_cur, 0, r1, n);
                p.vdbe().add_op2(op::GOTO, 1, lv.p2);
                if lv.i_left_join != 0 {
                    p.vdbe().jump_here(addr_if_null);
                }
            }
        }
        if wi.ctx.src.a[lv.i_from].fg.from_exists {
            p.vdbe().add_op2(op::GOTO, 0, lv.addr_brk);
            p.vdbe().comment(format!("EXISTS break {i}"));
        }
        p.resolve_label(lv.addr_cont);
        if lv.op != op::NOOP {
            p.vdbe().add_op3(lv.op, lv.p1, lv.p2, lv.p3);
            p.vdbe().change_p5(lv.p5);
            if addr_seek != 0 {
                p.vdbe().jump_here(addr_seek);
                addr_seek = 0;
            }
            if lv.reg_bignull != 0 {
                p.resolve_label(lv.addr_bignull);
                p.vdbe()
                    .add_op2(op::DECR_JUMP_ZERO, lv.reg_bignull, lv.p2 - 1);
            }
        }
        if lp.flags() & ws::IN_ABLE != 0 && !lv.in_loops.is_empty() {
            p.resolve_label(lv.addr_nxt);
            for inl in lv.in_loops.iter().rev() {
                p.vdbe().jump_here(inl.addr_in_top + 1);
                if inl.e_end_loop_op != op::NOOP {
                    if inl.n_prefix != 0 {
                        let early =
                            lp.flags() & ws::VIRTUALTABLE == 0 && lp.flags() & ws::IN_EARLYOUT != 0;
                        if lv.i_left_join != 0 {
                            let a = p.current_addr() + 2 + i32::from(early);
                            p.vdbe().add_op3(op::IF_NULL_ROW, inl.i_cur, a, inl.i_base);
                        }
                        if early {
                            let a = p.current_addr() + 2;
                            p.vdbe().add_op4_int(
                                op::IF_NO_HOPE,
                                lv.i_idx_cur,
                                a,
                                inl.i_base,
                                inl.n_prefix,
                            );
                            p.vdbe().jump_here(inl.addr_in_top + 1);
                        }
                    }
                    p.vdbe()
                        .add_op2(inl.e_end_loop_op, inl.i_cur, inl.addr_in_top);
                }
                p.vdbe().jump_here(inl.addr_in_top - 1);
            }
        }
        p.resolve_label(lv.addr_brk);
        if let Some(rj) = &lv.rj {
            p.vdbe().add_op3(op::RETURN, rj.reg_return, 0, 1);
        }
        if lv.addr_skip != 0 {
            p.vdbe().goto(lv.addr_skip);
            let name = wi
                .level_index(&lv)
                .map(|x| x.name.clone())
                .unwrap_or_default();
            let mut c = b"next skip-scan on ".to_vec();
            c.extend(name);
            p.vdbe().comment(c);
            p.vdbe().jump_here(lv.addr_skip);
            p.vdbe().jump_here(lv.addr_skip - 2);
        }
        if lv.addr_like_rep != 0 {
            p.vdbe().add_op2(
                op::DECR_JUMP_ZERO,
                (lv.i_like_rep_cntr >> 1) as i32,
                lv.addr_like_rep,
            );
        }
        if lv.i_left_join != 0 {
            let wsf = lp.flags();
            let addr = p.vdbe().add_op1(op::IF_POS, lv.i_left_join);
            if wsf & ws::IDX_ONLY == 0 {
                let it = &wi.ctx.src.a[lv.i_from];
                if it.fg.via_coroutine {
                    let n = match &it.u4 {
                        super::ast::SrcU4::Subq(q) => q.reg_result,
                        _ => 0,
                    };
                    let m = wi.ctx.tabs[lv.i_from].cols.len() as i32;
                    p.vdbe().add_op3(op::NULL, 0, n, n + m - 1);
                }
                p.vdbe().add_op1(op::NULL_ROW, lv.i_tab_cur);
            }
            if wsf & ws::INDEXED != 0 || (wsf & ws::MULTI_OR != 0 && lv.covering_idx.is_some()) {
                if wsf & ws::MULTI_OR != 0 {
                    let ix = wi
                        .ctx
                        .index(lv.i_from, lv.covering_idx.as_ref().expect("an index"))
                        .expect("an index")
                        .clone();
                    let i_db = wi.ctx.dbs[lv.i_from].max(0);
                    p.vdbe()
                        .add_op3(op::REOPEN_IDX, lv.i_idx_cur, ix.tnum as i32, i_db);
                    p.set_p4_key_info(&ix);
                }
                p.vdbe().add_op1(op::NULL_ROW, lv.i_idx_cur);
            }
            if wsf & ws::IN_ABLE != 0 {
                for inl in &lv.in_loops {
                    if inl.e_end_loop_op != op::NOOP {
                        p.vdbe().add_op1(op::NULL_ROW, inl.i_cur);
                    }
                }
            }
            if lv.op == op::RETURN {
                p.vdbe().add_op2(op::GOSUB, lv.p1, lv.addr_first);
            } else {
                p.vdbe().goto(lv.addr_first);
            }
            p.vdbe().jump_here(addr);
        }
    }
    for i in 0..wi.levels.len() {
        let lv = wi.levels[i].clone();
        if lv.rj.is_some() {
            super::wherecode::right_join_loop(p, &mut wi, i);
            continue;
        }
        let it = &wi.ctx.src.a[lv.i_from];
        if it.fg.via_coroutine {
            let reg = match &it.u4 {
                super::ast::SrcU4::Subq(q) => q.reg_result,
                _ => 0,
            };
            translate_column_to_copy(p, lv.addr_body, lv.i_tab_cur, reg, 0);
            continue;
        }
        let lp = &lv.wloop;
        let idx: Option<Index> = if lp.flags() & (ws::INDEXED | ws::IDX_ONLY) != 0 {
            wi.level_index(&lv).cloned()
        } else if lp.flags() & ws::MULTI_OR != 0 {
            lv.covering_idx
                .as_ref()
                .and_then(|r| wi.ctx.index(lv.i_from, r))
                .cloned()
        } else {
            None
        };
        let Some(idx) = idx else { continue };
        let tab = &wi.ctx.tabs[lv.i_from];
        let last = if wi.e_one_pass == 0 || !tab.has_rowid() {
            i_end
        } else {
            wi.i_end_where
        };
        if idx.b_has_expr {
            for x in &mut p.idx_epr {
                if x.i_idx_cur == lv.i_idx_cur {
                    x.i_data_cur = -1;
                    x.i_idx_cur = -1;
                }
            }
        }
        let mut expridx_cleared = false;
        let mut k = lv.addr_body + 1;
        while k < last {
            let o = p.vdbe().get_op(k).clone();
            if o.p1 == lv.i_tab_cur {
                if o.opcode == op::COLUMN {
                    let mut x = o.p2;
                    if !tab.has_rowid() {
                        let pk = &tab.indexes[tab.primary_key_index().expect("a primary key")];
                        x = i32::from(pk.ai_column[x as usize]);
                    } else {
                        x = storage_column_to_table(tab, x);
                    }
                    x = table_column_to_index(tab, &idx, x);
                    if x >= 0 {
                        let o = p.vdbe().get_op(k);
                        o.p2 = x;
                        o.p1 = lv.i_idx_cur;
                    } else if lp.flags() & ws::IDX_ONLY != 0 {
                        p.error_msg("internal query planner error");
                    } else if lp.flags() & ws::EXPRIDX != 0 && !expridx_cleared {
                        // Not covering after all: the EXPLAIN text says
                        // so below.
                        expridx_cleared = true;
                    }
                } else if o.opcode == op::ROWID {
                    let o = p.vdbe().get_op(k);
                    o.p1 = lv.i_idx_cur;
                    o.opcode = op::IDX_ROWID;
                } else if o.opcode == op::IF_NULL_ROW {
                    let o = p.vdbe().get_op(k);
                    o.p1 = lv.i_idx_cur;
                }
            }
            k += 1;
        }
        if expridx_cleared {
            let lpf = wi.levels[i].wloop.flags();
            wi.levels[i].wloop.set_flags(lpf & !ws::EXPRIDX);
            super::wherecode::add_explain_text(p, &wi, i, lv.addr_body - 1);
        }
    }
    p.resolve_label(wi.i_break);
    p.within_rj_subrtn -= n_rj;
    p.n_query_loop = wi.saved_n_query_loop;
    std::mem::take(&mut wi.ctx.src)
}

/// `sqlite3StorageColumnToTable`
pub fn storage_column_to_table(tab: &Table, i_col: i32) -> i32 {
    if tab.tab_flags & super::schema::tf::HAS_VIRTUAL != 0 {
        // (C's loop bound grows with iCol.)
        let mut i_col = i_col;
        let mut i = 0;
        while i <= i_col {
            if tab
                .cols
                .get(i as usize)
                .is_some_and(|c| c.col_flags & super::schema::colflag::VIRTUAL != 0)
            {
                i_col += 1;
            }
            i += 1;
        }
        return i_col;
    }
    i_col
}

use crate::vdbe::opcodes::op;
use crate::vdbe::program::P4;

/// `sqlite3WhereTabFuncArgs`: the arguments of the table-valued function
/// of FROM item `ii`, as equality constraints on its hidden columns.
fn tab_func_args(p: &mut Parse, ctx: &mut WhereCtx, ii: usize) {
    let tab = &ctx.tabs[ii];
    let it = &ctx.src.a[ii];
    if !tab.is_virtual() {
        let n = crate::util::bstr::bstr(it.z_name.as_deref().unwrap_or_default());
        p.error_msg(format!("'{n}' is not a function"));
        return;
    }
    let args = match &it.u1 {
        super::ast::SrcU1::FuncArg(Some(l)) => l.clone(),
        _ => return,
    };
    let (i_cursor, jointype) = (it.i_cursor, it.fg.jointype);
    let tref = it.tab.clone();
    let mut k = 0;
    for (j, a) in args.a.iter().enumerate() {
        let tab = &ctx.tabs[ii];
        while k < tab.cols.len() && tab.cols[k].col_flags & super::schema::colflag::HIDDEN == 0 {
            k += 1;
        }
        if k >= tab.cols.len() {
            let n = crate::util::bstr::bstr(&tab.name);
            p.error_msg(format!("too many arguments on {n}() - max {j}"));
            return;
        }
        let mut col = Expr::new(tk::COLUMN);
        col.i_table = i_cursor;
        col.i_column = k as i16;
        if let Some(t) = &tref {
            col.y = super::ast::ExprY::Tab(t.clone());
        }
        ctx.src.a[ii].col_used |= maskbit((k as i32).min(BMS - 1));
        k += 1;
        let arg = a.expr.as_deref().map(|e| Box::new(e.clone()));
        let rhs = super::expr::p_expr(p, tk::UPLUS, arg, None);
        let mut e = super::expr::p_expr(p, tk::EQ, Some(Box::new(col)), Some(rhs));
        let join_type = if jointype & (jt::LEFT | jt::RIGHT) != 0 {
            ep::OUTER_ON
        } else {
            ep::INNER_ON
        };
        super::select_prep::set_join_expr(Some(&mut e), i_cursor, join_type);
        super::whereexpr::clause_insert(&mut ctx.wc, e, term::DYNAMIC, None);
    }
}

/// `sqlite3WhereAddLimit`: LIMIT and OFFSET as constraints a lone virtual
/// table can use.
fn add_limit(
    p: &mut Parse,
    ctx: &mut WhereCtx,
    s: &super::ast::Select,
    order_by: Option<&ExprList>,
) {
    use super::ast::sf;
    if s.group_by.is_some()
        || s.sel_flags & (sf::DISTINCT | sf::AGGREGATE) != 0
        || ctx.src.a.len() != 1
        || !ctx.tabs[0].is_virtual()
    {
        return;
    }
    let i_csr = ctx.src.a[0].i_cursor;
    let wc = &ctx.wc;
    for t in &wc.a {
        if t.flags() & term::CODED != 0 || t.n_child > 0 {
            continue;
        }
        if t.left_cursor == i_csr && t.prereq_right == 0 {
            continue;
        }
        if t.i_parent >= 0 {
            let par = &wc.a[t.i_parent as usize];
            if par.left_cursor == i_csr && par.prereq_right == 0 && par.n_child == 1 {
                continue;
            }
        }
        return;
    }
    // (p->pOrderBy: the caller may have taken it out of the Select.)
    if let Some(ob) = order_by {
        for it in &ob.a {
            let Some(e) = it.expr.as_deref() else {
                return;
            };
            if e.op != tk::COLUMN
                || e.i_table != i_csr
                || it.sort_flags & KEYINFO_ORDER_BIGNULL != 0
            {
                return;
            }
        }
    }
    let lim = s.limit.as_deref().expect("a LIMIT");
    use crate::vtab::constraint_op as cop;
    if s.i_offset != 0 && s.sel_flags & sf::COMPOUND == 0 {
        if let Some(r) = lim.right.as_deref() {
            add_limit_expr(p, &mut ctx.wc, s.i_offset, r, i_csr, cop::OFFSET);
        }
    }
    if s.i_offset == 0 || s.sel_flags & sf::COMPOUND == 0 {
        if let Some(l) = lim.left.as_deref() {
            add_limit_expr(p, &mut ctx.wc, s.i_limit, l, i_csr, cop::LIMIT);
        }
    }
}

/// `whereAddLimitExpr`
fn add_limit_expr(p: &mut Parse, wc: &mut WhereClause, i_reg: i32, e: &Expr, i_csr: i32, op2: u8) {
    let val = match super::exprinfo::expr_is_integer_p(e, p, false) {
        Some(v) if v >= 0 => super::expr::expr_int32(v),
        _ => {
            let mut r = Expr::new(tk::REGISTER);
            r.i_table = i_reg;
            Box::new(r)
        }
    };
    let new = super::expr::p_expr(p, tk::MATCH, None, Some(val));
    let idx = super::whereexpr::clause_insert(wc, new, term::DYNAMIC | term::VIRTUAL, None);
    let t = &mut wc.a[idx];
    t.left_cursor = i_csr;
    t.e_operator = wo::AUX;
    t.e_match_op = op2;
}
