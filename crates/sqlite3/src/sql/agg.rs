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
                // (No FROM clause yet: columns come with step 6.)
                self.p.not_yet("a column in an aggregate");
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
                    let Some((func, _)) = super::codegen::find_func_def(&name, n_arg as i32, enc)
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
            _ => Wrc::Continue,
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
                    super::expr::find_function(&name, n as i32, p.db.enc as u8),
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
