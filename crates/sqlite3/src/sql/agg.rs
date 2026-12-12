//! Aggregate contexts (`AggInfo` in `sqliteInt.h`): the columns and
//! aggregate functions an aggregate query accumulates.

use std::sync::Arc;

use crate::vdbe::program::FuncDef;

use super::ast::{Expr, ExprList, TabRef};

/// One column the aggregate reads (`AggInfo_col`).
#[derive(Debug, Clone)]
pub struct AggCol {
    /// `pTab`
    pub tab: Option<TabRef>,
    /// `pCExpr`: a copy of the original expression.
    pub c_expr: Box<Expr>,
    /// `iTable`
    pub i_table: i32,
    /// `iColumn`
    pub i_column: i32,
    /// `iSorterColumn`
    pub i_sorter_column: i32,
}

/// One aggregate function (`AggInfo_func`).
#[derive(Debug, Clone)]
pub struct AggFunc {
    /// `pFExpr`: a copy of the function's expression.
    pub f_expr: Box<Expr>,
    /// `pFunc`
    pub func: Arc<FuncDef>,
    /// `iDistinct`: the ephemeral table that enforces DISTINCT, or -1.
    pub i_distinct: i32,
    /// `iDistAddr`: the address of its `OP_OpenEphemeral`.
    pub i_dist_addr: i32,
    /// `iOBTab`: the ephemeral table of an ORDER BY, or -1.
    pub i_ob_tab: i32,
    /// `bOBPayload`
    pub b_ob_payload: bool,
    /// `bOBUnique`
    pub b_ob_unique: bool,
    /// `bUseSubtype`
    pub b_use_subtype: bool,
}

/// `AggInfo`
#[derive(Debug, Clone, Default)]
pub struct AggInfo {
    /// `directMode`
    pub direct_mode: bool,
    /// `useSortingIdx`
    pub use_sorting_idx: bool,
    /// `nSortingColumn`
    pub n_sorting_column: u32,
    /// `sortingIdx`
    pub sorting_idx: i32,
    /// `sortingIdxPTab`
    pub sorting_idx_ptab: i32,
    /// `iFirstReg`
    pub i_first_reg: i32,
    /// `pGroupBy`: a copy of the GROUP BY clause.
    pub group_by: Option<Box<ExprList>>,
    /// `aCol`
    pub cols: Vec<AggCol>,
    /// `nAccumulator`
    pub n_accumulator: i32,
    /// `aFunc`
    pub funcs: Vec<AggFunc>,
    /// `selId`
    pub sel_id: u32,
    /// The cursors of the FROM clause (`pNC->pSrcList`).
    pub cursors: Vec<i32>,
}

impl AggInfo {
    /// `AggInfoColumnReg`
    pub fn column_reg(&self, i: i32) -> i32 {
        self.i_first_reg + i
    }

    /// `AggInfoFuncReg`
    pub fn func_reg(&self, i: i32) -> i32 {
        self.i_first_reg + self.cols.len() as i32 + i
    }
}

use super::ast::ep;
use super::exprinfo::expr_compare;
use super::parse::Parse;
use super::tk;
use super::walker::{walk_expr, Walker, Wrc};

/// The walk of `sqlite3ExprAnalyzeAggregates`.
struct Analyzer<'r, 'a> {
    p: &'r mut Parse<'a>,
    /// The aggregate context (an index into `Parse::agg_infos`).
    ai: usize,
    /// `walkerDepth`
    depth: i32,
    /// `NC_InAggFunc`: inside the arguments of an aggregate function.
    in_agg_func: bool,
}

impl Walker for Analyzer<'_, '_> {
    /// `analyzeAggregate`
    fn expr(&mut self, e: &mut Expr) -> Wrc {
        match e.op {
            tk::IF_NULL_ROW | tk::AGG_COLUMN | tk::COLUMN => {
                if self.p.agg_infos[self.ai].cursors.contains(&e.i_table) {
                    find_or_create_column(self.p, self.ai, e);
                }
                Wrc::Continue
            }
            tk::AGG_FUNCTION => {
                if self.in_agg_func || self.depth != i32::from(e.op2) || e.agg != 0 {
                    return Wrc::Continue;
                }
                let mx = self.p.limit(crate::connection::limit::COLUMN) as usize;
                let info = &self.p.agg_infos[self.ai];
                let mut i = info
                    .funcs
                    .iter()
                    .position(|f| expr_compare(Some(&f.f_expr), Some(e), -1) == 0)
                    .unwrap_or(info.funcs.len());
                if i > mx {
                    self.p.error_msg(format!("more than {mx} aggregate terms"));
                    i = mx;
                } else if i >= info.funcs.len() {
                    let n_arg = e.list().map_or(0, |l| l.a.len());
                    let enc = self.p.db.enc as u8;
                    let name = e.token.clone().unwrap_or_default();
                    let Some((func, _)) =
                        super::codegen::find_func_def(self.p.db, &name, n_arg as i32, enc)
                    else {
                        return Wrc::Prune;
                    };
                    let mut f = AggFunc {
                        f_expr: Box::new(Expr::new(0)),
                        func,
                        i_distinct: -1,
                        i_dist_addr: 0,
                        i_ob_tab: -1,
                        b_ob_payload: false,
                        b_ob_unique: false,
                        b_use_subtype: false,
                    };
                    if let Some(ob) = e.left.as_deref().and_then(Expr::list) {
                        if f.func.func_flags & super::codegen::funcflag::NEEDCOLL == 0 {
                            f.i_ob_tab = self.p.n_tab;
                            self.p.n_tab += 1;
                            let args = e.list();
                            if ob.a.len() == 1
                                && n_arg == 1
                                && expr_compare(
                                    ob.a[0].expr.as_deref(),
                                    args.and_then(|l| l.a[0].expr.as_deref()),
                                    -1,
                                ) == 0
                            {
                                f.b_ob_payload = false;
                                f.b_ob_unique = e.has(ep::DISTINCT);
                            } else {
                                f.b_ob_payload = true;
                            }
                            f.b_use_subtype = f.func.func_flags & super::expr::func::SUBTYPE != 0;
                        }
                    }
                    if e.has(ep::DISTINCT) && !f.b_ob_unique {
                        f.i_distinct = self.p.n_tab;
                        self.p.n_tab += 1;
                    }
                    i = self.p.agg_infos[self.ai].funcs.len();
                    e.vva_flags |= ep::VVA_NO_REDUCE;
                    e.i_agg = i as i16;
                    e.agg = (self.ai + 1) as u16;
                    f.f_expr = Box::new(e.clone());
                    self.p.agg_infos[self.ai].funcs.push(f);
                    return Wrc::Prune;
                }
                e.vva_flags |= ep::VVA_NO_REDUCE;
                e.i_agg = i as i16;
                e.agg = (self.ai + 1) as u16;
                Wrc::Prune
            }
            _ => {
                // An expression of an index on expressions, in the
                // arguments of an aggregate function: read it from the
                // index.
                if !self.in_agg_func || self.p.idx_epr.is_empty() {
                    return Wrc::Continue;
                }
                let found = self.p.idx_epr.iter().rev().find(|x| {
                    x.i_data_cur >= 0 && expr_compare(Some(e), Some(&x.expr), x.i_data_cur) == 0
                });
                let Some(x) = found else { return Wrc::Continue };
                let (i_idx_cur, i_idx_col, i_data_cur) = (x.i_idx_cur, x.i_idx_col, x.i_data_cur);
                if !self.p.agg_infos[self.ai].cursors.contains(&i_data_cur) || e.agg != 0 {
                    return Wrc::Continue;
                }
                if self.p.n_err > 0 {
                    return Wrc::Abort;
                }
                let mut tmp = Expr::new(tk::AGG_COLUMN);
                tmp.i_table = i_idx_cur;
                tmp.i_column = i_idx_col as i16;
                find_or_create_column(self.p, self.ai, &mut tmp);
                if self.p.n_err > 0 {
                    return Wrc::Abort;
                }
                let k = tmp.i_agg;
                e.agg = (self.ai + 1) as u16;
                e.i_agg = k;
                let col = &mut self.p.agg_infos[self.ai].cols[k as usize];
                *col.c_expr = e.clone();
                col.tab = None;
                Wrc::Prune
            }
        }
    }

    /// `sqlite3WalkerDepthIncrease`
    fn select(&mut self, _s: &mut super::ast::Select) -> Option<Wrc> {
        self.depth += 1;
        Some(Wrc::Continue)
    }

    /// `sqlite3WalkerDepthDecrease`
    fn select2(&mut self, _s: &mut super::ast::Select) {
        self.depth -= 1;
    }
}

/// `sqlite3ExprAnalyzeAggregates` for the aggregate context `ai`.
pub fn analyze_aggregates(p: &mut Parse, ai: usize, e: Option<&mut Expr>) {
    let mut w = Analyzer {
        p,
        ai,
        depth: 0,
        in_agg_func: false,
    };
    walk_expr(&mut w, e);
}

/// `sqlite3ExprAnalyzeAggList`
pub fn analyze_agg_list(p: &mut Parse, ai: usize, l: Option<&mut ExprList>) {
    let mut w = Analyzer {
        p,
        ai,
        depth: 0,
        in_agg_func: false,
    };
    if let Some(l) = l {
        for it in &mut l.a {
            w.depth = 0;
            walk_expr(&mut w, it.expr.as_deref_mut());
        }
    }
}

/// `analyzeAggFuncArgs`: the arguments (and ORDER BY terms) of the
/// aggregate functions of `ai`.
pub fn analyze_agg_func_args(p: &mut Parse, ai: usize) {
    for i in 0..p.agg_infos[ai].funcs.len() {
        let mut fe =
            std::mem::replace(&mut p.agg_infos[ai].funcs[i].f_expr, Box::new(Expr::new(0)));
        {
            let mut w = Analyzer {
                p: &mut *p,
                ai,
                depth: 0,
                in_agg_func: true,
            };
            if let super::ast::ExprX::List(l) = &mut fe.x {
                for it in &mut l.a {
                    w.depth = 0;
                    walk_expr(&mut w, it.expr.as_deref_mut());
                }
            }
            if let Some(super::ast::ExprX::List(l)) = fe.left.as_deref_mut().map(|x| &mut x.x) {
                for it in &mut l.a {
                    w.depth = 0;
                    walk_expr(&mut w, it.expr.as_deref_mut());
                }
            }
            if fe.has(ep::WIN_FUNC) {
                if let super::ast::ExprY::Win(win) = &mut fe.y {
                    w.depth = 0;
                    walk_expr(&mut w, win.filter.as_deref_mut());
                }
            }
        }
        p.agg_infos[ai].funcs[i].f_expr = fe;
    }
}

/// `sqlite3ExprIsConstantOrGroupBy`
pub fn is_constant_or_group_by(p: &mut Parse, e: &mut Expr, group_by: &ExprList) -> bool {
    for t in &group_by.a {
        let te = t.expr.as_deref().expect("a term");
        if expr_compare(Some(e), Some(te), -1) < 2 && super::codegen::expr_nn_coll(p, te).is_binary
        {
            return true;
        }
    }
    if matches!(e.x, super::ast::ExprX::Select(_)) {
        return false;
    }
    match e.op {
        tk::FUNCTION => {
            if e.has(ep::WIN_FUNC) {
                return false;
            }
            if !e.has(ep::CONST_FUNC) {
                let n = e.list().map_or(0, |l| l.a.len());
                if let super::ast::ExprX::List(l) = &mut e.x {
                    for it in &mut l.a {
                        if !is_constant_or_group_by(
                            p,
                            it.expr.as_deref_mut().expect("an argument"),
                            group_by,
                        ) {
                            return false;
                        }
                    }
                }
                let name = e.token.clone().unwrap_or_default();
                return matches!(
                    super::expr::find_function(p.db, &name, n as i32, p.db.enc as u8),
                    Some(f) if !f.is_agg && f.flags & (super::expr::func::CONSTANT | super::expr::func::SLOCHNG) != 0
                );
            }
        }
        tk::ID | tk::COLUMN | tk::AGG_FUNCTION | tk::AGG_COLUMN => {
            if e.op == tk::ID && super::expr::id_to_true_false(e) {
                return true;
            }
            if !e.has(ep::FIXED_COL) {
                return false;
            }
        }
        tk::IF_NULL_ROW | tk::REGISTER | tk::DOT | tk::RAISE => return false,
        _ => {}
    }
    if e.has(ep::TOKEN_ONLY | ep::LEAF) {
        return true;
    }
    for x in [e.left.as_deref_mut(), e.right.as_deref_mut()]
        .into_iter()
        .flatten()
    {
        if !is_constant_or_group_by(p, x, group_by) {
            return false;
        }
    }
    if let super::ast::ExprX::List(l) = &mut e.x {
        for it in &mut l.a {
            if let Some(x) = it.expr.as_deref_mut() {
                if !is_constant_or_group_by(p, x, group_by) {
                    return false;
                }
            }
        }
    }
    true
}

/// `findOrCreateAggInfoColumn`
fn find_or_create_column(p: &mut Parse, ai: usize, e: &mut Expr) {
    let mx = p.limit(crate::connection::limit::COLUMN) as usize;
    let info = &p.agg_infos[ai];
    let k = info.cols.iter().position(|c| {
        c.i_table == e.i_table && c.i_column == i32::from(e.i_column) && e.op != tk::IF_NULL_ROW
    });
    let k = match k {
        Some(k) => k,
        None => {
            let mut k = info.cols.len();
            let mut sorter = -1;
            if let Some(gb) = info.group_by.as_deref() {
                if e.op != tk::IF_NULL_ROW {
                    for (j, t) in gb.a.iter().enumerate() {
                        let pe = t.expr.as_deref().expect("a term");
                        if pe.op == tk::COLUMN
                            && pe.i_table == e.i_table
                            && pe.i_column == e.i_column
                        {
                            sorter = j as i32;
                            break;
                        }
                    }
                }
            }
            if k > mx {
                p.error_msg(format!("more than {mx} aggregate terms"));
                k = mx;
            }
            let info = &mut p.agg_infos[ai];
            if sorter < 0 {
                sorter = info.n_sorting_column as i32;
                info.n_sorting_column += 1;
            }
            let mut c = Box::new(e.clone());
            c.vva_flags |= ep::VVA_NO_REDUCE;
            c.agg = (ai + 1) as u16;
            if c.op == tk::COLUMN {
                c.op = tk::AGG_COLUMN;
            }
            c.i_agg = k as i16;
            info.cols.push(AggCol {
                tab: super::exprinfo::expr_tab(e).cloned(),
                c_expr: c,
                i_table: e.i_table,
                i_column: i32::from(e.i_column),
                i_sorter_column: sorter,
            });
            k
        }
    };
    e.vva_flags |= ep::VVA_NO_REDUCE;
    e.agg = (ai + 1) as u16;
    if e.op == tk::COLUMN {
        e.op = tk::AGG_COLUMN;
    }
    e.i_agg = k as i16;
}

/// `optimizeAggregateUseOfIndexedExpr`: the arguments of the aggregate
/// functions again, now that the loop reads an index on expressions.
pub fn optimize_aggregate_use_of_indexed_expr(p: &mut Parse, ai: usize, n_group_by: usize) {
    let info = &mut p.agg_infos[ai];
    info.cols.truncate(info.n_accumulator.max(0) as usize);
    if info.n_sorting_column > 0 {
        let mut mx = n_group_by as i32 - 1;
        for c in &info.cols {
            mx = mx.max(c.i_sorter_column);
        }
        info.n_sorting_column = (mx + 1) as u32;
    }
    analyze_agg_func_args(p, ai);
}

/// `aggregateConvertIndexedExprRefToColumn`: the expressions read from an
/// index on expressions become references to its columns.
pub fn convert_indexed_expr_ref_to_column(p: &mut Parse, ai: usize) {
    struct Conv<'i> {
        cols: &'i [AggCol],
    }
    impl Walker for Conv<'_> {
        fn expr(&mut self, e: &mut Expr) -> Wrc {
            if e.agg == 0 || matches!(e.op, tk::AGG_COLUMN | tk::AGG_FUNCTION | tk::IF_NULL_ROW) {
                return Wrc::Continue;
            }
            let Some(c) = self.cols.get(e.i_agg as usize) else {
                return Wrc::Continue;
            };
            e.op = tk::AGG_COLUMN;
            e.i_table = c.i_table;
            e.i_column = c.i_column as i16;
            e.flags &= !(ep::SKIP | ep::COLLATE | ep::UNLIKELY);
            Wrc::Prune
        }
    }
    let info = &mut p.agg_infos[ai];
    let cols = info.cols.clone();
    let mut w = Conv { cols: &cols };
    for f in &mut info.funcs {
        walk_expr(&mut w, Some(&mut f.f_expr));
    }
    // C's pCExpr of such a column is the converted node itself.
    for c in &mut info.cols {
        walk_expr(&mut w, Some(&mut c.c_expr));
    }
}
