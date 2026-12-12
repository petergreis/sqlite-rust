//! Window functions (`window.c`): the rewrite of a SELECT with window
//! functions into one that reads a subquery, and the code that computes
//! the functions over the subquery's rows (`sqlite3WindowCodeInit`,
//! `sqlite3WindowCodeStep`).
//!
//! C keeps the coding state of each window function on its `Window`
//! object, which the function's expression points to.  Here the windows
//! live in their expressions and the coding state is a separate
//! [`MWin`], kept on the parse while the SELECT is coded
//! (`Parse::win_stack`); a window function's expression finds its result
//! register there by the window's identity.

// (The loops index parallel arrays, as C's do.)
#![allow(clippy::needless_range_loop)]

use super::ast::{ep, so, Expr, ExprList, ExprX, ExprY, Select, Shared, SrcList, TabRef, Window};
use super::codegen::{expr_nn_coll, key_info_from_expr_list};
use super::exprinfo::expr_compare;
use super::parse::Parse;
use super::schema::{tf, Table};
use super::tk;
use super::walker::{walk_expr_list, Walker, Wrc};
use crate::vdbe::exec::OPFLAG_SAVEPOSITION;
use crate::vdbe::mem::aff;
use crate::vdbe::opcodes::op;
use crate::vdbe::program::{FuncDef, P4};
use std::sync::Arc;

/// `SQLITE_FUNC_MINMAX`
const FUNC_MINMAX: u32 = 0x1000;
/// `SQLITE_FUNC_NEEDCOLL`
const FUNC_NEEDCOLL: u32 = 0x0020;
/// `SQLITE_SUBTYPE` (as a function flag)
const FUNC_SUBTYPE: u32 = 0x0010_0000;

/// A window function being coded (the coding fields of C's `Window`).
#[derive(Debug, Clone)]
pub struct WinFn {
    /// The window's identity.
    pub id: u32,
    /// `pWFunc`
    pub func: Arc<FuncDef>,
    /// `pWFunc->zName`
    pub name: Vec<u8>,
    /// `pWFunc->funcFlags`
    pub flags: u32,
    /// `pOwner->x.pList`: the arguments.
    pub args: Option<Box<ExprList>>,
    /// Whether there is a FILTER clause.
    pub has_filter: bool,
    /// `eStart`
    pub e_start: u8,
    /// `iArgCol`
    pub i_arg_col: i32,
    /// `bExprArgs`
    pub b_expr_args: bool,
    /// `regAccum`
    pub reg_accum: i32,
    /// `regResult`
    pub reg_result: i32,
    /// `csrApp`
    pub csr_app: i32,
    /// `regApp`
    pub reg_app: i32,
}

impl WinFn {
    fn is(&self, name: &str) -> bool {
        self.name == name.as_bytes()
    }

    /// `windowArgCount`
    fn arg_count(&self) -> i32 {
        self.args.as_ref().map_or(0, |l| l.a.len() as i32)
    }
}

/// The windows of a SELECT, as coded (C's `pMWin`, the first window, and
/// the list it heads).
#[derive(Debug, Clone, Default)]
pub struct MWin {
    /// The window functions, first first.
    pub wins: Vec<WinFn>,
    /// `pPartition`
    pub partition: Option<Box<ExprList>>,
    /// `pOrderBy`
    pub order_by: Option<Box<ExprList>>,
    /// `eFrmType`
    pub e_frm_type: u8,
    /// `eStart`
    pub e_start: u8,
    /// `eEnd`
    pub e_end: u8,
    /// `eExclude`
    pub e_exclude: u8,
    /// `pStart`
    pub start: Option<Box<Expr>>,
    /// `pEnd`
    pub end: Option<Box<Expr>>,
    /// `iEphCsr`
    pub i_eph_csr: i32,
    /// `nBufferCol`
    pub n_buffer_col: i32,
    /// `regPart`
    pub reg_part: i32,
    /// `regOne`
    pub reg_one: i32,
    /// `regStartRowid`
    pub reg_start_rowid: i32,
    /// `regEndRowid`
    pub reg_end_rowid: i32,
    /// `csrApp` of the main window.
    pub csr_app: i32,
}

/// The window function expression with identity `id` in `e`.
fn find_owner(e: &mut Expr, id: u32) -> Option<&mut Expr> {
    if e.has(ep::WIN_FUNC) {
        if let ExprY::Win(w) = &e.y {
            if w.id == id {
                return Some(e);
            }
        }
    }
    if e.has(ep::TOKEN_ONLY | ep::LEAF) {
        return None;
    }
    if let Some(l) = e.left.as_deref_mut() {
        if let Some(x) = find_owner(l, id) {
            return Some(x);
        }
    }
    if let Some(r) = e.right.as_deref_mut() {
        if let Some(x) = find_owner(r, id) {
            return Some(x);
        }
    }
    if let ExprX::List(l) = &mut e.x {
        for it in &mut l.a {
            if let Some(x) = it.expr.as_deref_mut().and_then(|x| find_owner(x, id)) {
                return Some(x);
            }
        }
    }
    None
}

/// The expression of window function `id` in the result set or ORDER BY
/// of `s`.
fn owner_mut(s: &mut Select, id: u32) -> Option<&mut Expr> {
    for l in [s.e_list.as_deref_mut(), s.order_by.as_deref_mut()]
        .into_iter()
        .flatten()
    {
        for it in &mut l.a {
            if let Some(x) = it.expr.as_deref_mut().and_then(|x| find_owner(x, id)) {
                return Some(x);
            }
        }
    }
    None
}

/// The window `id` in `e`.
fn find_window(e: &Expr, id: u32) -> Option<&Window> {
    if e.has(ep::WIN_FUNC) {
        if let ExprY::Win(w) = &e.y {
            if w.id == id {
                return Some(w);
            }
        }
    }
    if e.has(ep::TOKEN_ONLY | ep::LEAF) {
        return None;
    }
    e.left
        .as_deref()
        .and_then(|l| find_window(l, id))
        .or_else(|| e.right.as_deref().and_then(|r| find_window(r, id)))
        .or_else(|| match &e.x {
            ExprX::List(l) => {
                l.a.iter()
                    .find_map(|it| it.expr.as_deref().and_then(|x| find_window(x, id)))
            }
            _ => None,
        })
}

/// The main window of `s` (C's `pWin`), if it has window functions.
pub fn main_window(s: &Select) -> Option<&Window> {
    let id = *s.win.first()?;
    [s.e_list.as_deref(), s.order_by.as_deref()]
        .into_iter()
        .flatten()
        .flat_map(|l| l.a.iter())
        .find_map(|it| it.expr.as_deref().and_then(|x| find_window(x, id)))
}

/// `selectWindowRewriteExprCb` and `selectWindowRewriteSelectCb`.
struct Rewrite<'r, 'a> {
    p: &'r mut Parse<'a>,
    ids: Vec<u32>,
    src_cursors: Vec<i32>,
    tab: Shared<Table>,
    i_eph_csr: i32,
    sub: Option<Box<ExprList>>,
    /// How deep in sub-selects the walk is.
    depth: usize,
}

impl Walker for Rewrite<'_, '_> {
    fn expr(&mut self, e: &mut Expr) -> Wrc {
        if self.depth > 0 && (e.op != tk::COLUMN || !self.src_cursors.contains(&e.i_table)) {
            return Wrc::Continue;
        }
        match e.op {
            tk::FUNCTION if !e.has(ep::WIN_FUNC) => return Wrc::Continue,
            tk::FUNCTION | tk::IF_NULL_ROW | tk::AGG_FUNCTION | tk::COLUMN => {
                if e.op == tk::FUNCTION {
                    if let ExprY::Win(w) = &e.y {
                        if self.ids.contains(&w.id) {
                            return Wrc::Prune;
                        }
                    }
                }
                let mut i_col = -1;
                if let Some(sub) = self.sub.as_deref() {
                    for (i, it) in sub.a.iter().enumerate() {
                        if expr_compare(it.expr.as_deref(), Some(e), -1) == 0 {
                            i_col = i as i32;
                            break;
                        }
                    }
                }
                if i_col < 0 {
                    let mut dup = super::expr::expr_dup(e);
                    if dup.op == tk::AGG_FUNCTION {
                        dup.op = tk::FUNCTION;
                    }
                    self.sub = Some(super::expr::list_append(self.sub.take(), Some(dup)));
                }
                let f = e.flags & (ep::COLLATE | ep::OUTER_ON | ep::INNER_ON);
                let i_join = e.w;
                let mut n = Expr::new(tk::COLUMN);
                n.i_column = if i_col < 0 {
                    (self.sub.as_ref().map_or(0, |l| l.a.len()) - 1) as i16
                } else {
                    i_col as i16
                };
                n.i_table = self.i_eph_csr;
                n.y = ExprY::Tab(TabRef::Eph(self.tab.clone()));
                n.flags = f;
                if f & (ep::OUTER_ON | ep::INNER_ON) != 0 {
                    n.w = i_join;
                }
                *e = n;
            }
            _ => {}
        }
        let _ = &self.p;
        Wrc::Continue
    }

    fn select(&mut self, _s: &mut Select) -> Option<Wrc> {
        self.depth += 1;
        Some(Wrc::Continue)
    }

    fn select2(&mut self, _s: &mut Select) {
        self.depth -= 1;
    }
}

/// `exprListAppendList`
fn append_list(
    list: Option<Box<ExprList>>,
    add: Option<&ExprList>,
    int_to_null: bool,
) -> Option<Box<ExprList>> {
    let Some(add) = add else { return list };
    let mut list = list;
    for it in &add.a {
        let Some(e) = it.expr.as_deref() else {
            continue;
        };
        let mut dup = super::expr::expr_dup(e);
        if int_to_null {
            let x = super::resolve::skip_collate_and_likely_mut(&mut dup);
            if super::exprinfo::expr_is_integer(x).is_some() {
                x.op = tk::NULL;
                x.flags &= !(ep::INT_VALUE | ep::IS_TRUE | ep::IS_FALSE);
                x.token = None;
            }
        }
        let mut l = super::expr::list_append(list, Some(dup));
        l.a.last_mut().expect("an item").sort_flags = it.sort_flags;
        list = Some(l);
    }
    list
}

/// `sqlite3WindowExtraAggFuncDepth`: aggregates of the new subquery are a
/// level deeper.
struct AggDepth {
    depth: u8,
}

impl Walker for AggDepth {
    fn expr(&mut self, e: &mut Expr) -> Wrc {
        if e.op == tk::AGG_FUNCTION && e.op2 >= self.depth {
            e.op2 += 1;
        }
        Wrc::Continue
    }

    fn select(&mut self, _s: &mut Select) -> Option<Wrc> {
        self.depth += 1;
        Some(Wrc::Continue)
    }

    fn select2(&mut self, _s: &mut Select) {
        self.depth -= 1;
    }
}

/// `disallowAggregatesInOrderByCb`
struct NoAggInOrderBy<'r, 'a> {
    p: &'r mut Parse<'a>,
}

impl Walker for NoAggInOrderBy<'_, '_> {
    fn expr(&mut self, e: &mut Expr) -> Wrc {
        if e.op == tk::AGG_FUNCTION && e.agg == 0 {
            let name = crate::util::bstr::bstr(e.token.as_deref().unwrap_or_default()).to_string();
            self.p.error_msg(format!("misuse of aggregate: {name}()"));
        }
        Wrc::Continue
    }
}

/// `sqlite3WindowRewrite`: if `s` has window functions, make it read a
/// subquery of its FROM clause (with its WHERE, GROUP BY and HAVING) that
/// returns the rows in window order, and push the coding state of its
/// windows onto `Parse::win_stack`.  Returns true on error (C's
/// `SQLITE_NOMEM`; the message is on the parse).
#[allow(clippy::too_many_lines)]
pub fn window_rewrite(p: &mut Parse, s: &mut Select) -> bool {
    if s.win.is_empty() || s.prior.is_some() || s.sel_flags & super::ast::sf::WIN_REWRITE != 0 {
        return false;
    }
    p.vdbe();
    let ids = s.win.clone();
    // The windows, from their expressions.
    let mut wins: Vec<Window> = Vec::new();
    let mut owner_args: Vec<Option<Box<ExprList>>> = Vec::new();
    for &id in &ids {
        let o = match owner_mut(s, id) {
            Some(o) => o,
            None => p
                .win_orphans
                .iter_mut()
                .flat_map(|l| l.a.iter_mut())
                .find_map(|it| it.expr.as_deref_mut().and_then(|x| find_owner(x, id)))
                .expect("the window's expression"),
        };
        let w = match &o.y {
            ExprY::Win(w) => (**w).clone(),
            _ => unreachable!("a window function"),
        };
        owner_args.push(match &o.x {
            ExprX::List(l) => Some(l.clone()),
            _ => None,
        });
        wins.push(w);
    }
    let mwin = wins[0].clone();
    let tab = Shared::new(Table::default());
    if s.sel_flags & super::ast::sf::AGGREGATE == 0 {
        let mut w = NoAggInOrderBy { p };
        walk_expr_list(&mut w, s.order_by.as_deref_mut());
    }
    let src = s.src.take();
    let where_ = s.where_.take();
    let group_by = s.group_by.take();
    let having = s.having.take();
    let sel_flags = s.sel_flags;
    s.sel_flags &= !super::ast::sf::AGGREGATE;
    s.sel_flags |= super::ast::sf::WIN_REWRITE;

    let mut sort = append_list(None, mwin.partition.as_deref(), true);
    sort = append_list(sort, mwin.order_by.as_deref(), true);
    if let (Some(so_), Some(ob)) = (sort.as_deref(), s.order_by.as_deref()) {
        if ob.a.len() <= so_.a.len() {
            let mut prefix = so_.clone();
            prefix.a.truncate(ob.a.len());
            if super::exprinfo::expr_list_compare(Some(&prefix), Some(ob), -1) == 0 {
                s.order_by = None;
            }
        }
    }
    let i_eph_csr = p.n_tab;
    p.n_tab += 4;
    let src_cursors: Vec<i32> = src
        .as_deref()
        .map_or(Vec::new(), |l| l.a.iter().map(|it| it.i_cursor).collect());
    let mut rw = Rewrite {
        p,
        ids: ids.clone(),
        src_cursors,
        tab: tab.clone(),
        i_eph_csr,
        sub: None,
        depth: 0,
    };
    walk_expr_list(&mut rw, s.e_list.as_deref_mut());
    walk_expr_list(&mut rw, s.order_by.as_deref_mut());
    let n_buffer_col = rw.sub.as_ref().map_or(0, |l| l.a.len()) as i32;
    rw.sub = append_list(rw.sub.take(), mwin.partition.as_deref(), false);
    rw.sub = append_list(rw.sub.take(), mwin.order_by.as_deref(), false);
    let mut fns = Vec::new();
    let mut owner_regs = Vec::new();
    for (k, w) in wins.iter().enumerate() {
        let (name, n_arg, flags) = w.w_func.clone().expect("a resolved window function");
        let enc = rw.p.db.enc as u8;
        let Some((func, _)) = super::codegen::find_func_def(rw.p.db, &name, i32::from(n_arg), enc)
        else {
            rw.p.not_yet("a window function that is not built in");
            return true;
        };
        let mut args = owner_args[k].clone();
        let i_arg_col;
        let mut b_expr_args = false;
        if flags & FUNC_SUBTYPE != 0 {
            walk_expr_list(&mut rw, args.as_deref_mut());
            i_arg_col = rw.sub.as_ref().map_or(0, |l| l.a.len()) as i32;
            b_expr_args = true;
            // (C rewrites the arguments where they are.)
            let id = ids[k];
            let a = args.clone();
            if let Some(o) = owner_mut(s, id) {
                if let Some(a) = a {
                    o.x = ExprX::List(a);
                }
            }
        } else {
            i_arg_col = rw.sub.as_ref().map_or(0, |l| l.a.len()) as i32;
            rw.sub = append_list(rw.sub.take(), args.as_deref(), false);
        }
        if let Some(f) = w.filter.as_deref() {
            rw.sub = Some(super::expr::list_append(
                rw.sub.take(),
                Some(super::expr::expr_dup(f)),
            ));
        }
        rw.p.n_mem += 1;
        let reg_accum = rw.p.n_mem;
        rw.p.n_mem += 1;
        let reg_result = rw.p.n_mem;
        rw.p.vdbe().add_op2(op::NULL, 0, reg_accum);
        owner_regs.push((ids[k], reg_result));
        fns.push(WinFn {
            id: ids[k],
            func,
            name: name.clone(),
            flags,
            args,
            has_filter: w.filter.is_some(),
            e_start: w.e_start,
            i_arg_col,
            b_expr_args,
            reg_accum,
            reg_result,
            csr_app: 0,
            reg_app: 0,
        });
    }
    let p = rw.p;
    let mut sublist = rw.sub;
    for (id, reg) in owner_regs {
        if let Some(o) = owner_mut(s, id) {
            if let ExprY::Win(w) = &mut o.y {
                w.reg_result = reg;
            }
        }
    }
    if sublist.is_none() {
        let mut z = Expr::new(tk::INTEGER);
        z.flags |= ep::INT_VALUE;
        z.i_value = 0;
        sublist = Some(super::expr::list_append(None, Some(Box::new(z))));
    }
    let mut sub =
        super::select::select_new(p, sublist, src, where_, group_by, having, sort, 0, None);
    let Some(mut from) = super::select::src_list_append(p, None, None, None) else {
        return true;
    };
    sub.sel_flags |= super::ast::sf::EXPANDED | super::ast::sf::ORDER_BY_REQD;
    super::select::attach_subquery(&mut from.a[0], sub);
    from.a[0].fg.is_correlated = true;
    super::select_prep::assign_cursors(p, &mut from);
    let t2 = {
        let super::ast::SrcU4::Subq(q) = &mut from.a[0].u4 else {
            unreachable!("a subquery")
        };
        let t = super::select_prep::result_set_of_select(p, &mut q.select, aff::NONE);
        q.select.sel_flags |= sel_flags & super::ast::sf::AGGREGATE;
        t
    };
    let Some(mut t2) = t2 else {
        s.src = Some(from);
        return true;
    };
    t2.tab_flags |= tf::EPHEMERAL;
    *tab.lock() = t2;
    from.a[0].tab = Some(TabRef::Eph(tab));
    if let super::ast::SrcU4::Subq(q) = &mut from.a[0].u4 {
        let mut w = AggDepth { depth: 0 };
        super::walker::walk_select(&mut w, Some(&mut q.select));
    }
    s.src = Some(from);
    p.win_stack.push(MWin {
        wins: fns,
        partition: mwin.partition.clone(),
        order_by: mwin.order_by.clone(),
        e_frm_type: mwin.e_frm_type,
        e_start: mwin.e_start,
        e_end: mwin.e_end,
        e_exclude: mwin.e_exclude,
        start: mwin.start.clone(),
        end: mwin.end.clone(),
        i_eph_csr,
        n_buffer_col,
        ..Default::default()
    });
    false
}

/// Where on `Parse::win_stack` the windows whose main window is `id` are.
fn stack_index(p: &Parse, id: u32) -> usize {
    p.win_stack
        .iter()
        .rposition(|m| m.wins.first().is_some_and(|w| w.id == id))
        .expect("the windows")
}

/// Forget the windows whose main window is `id` (after the SELECT that
/// has them is coded).
pub fn code_done(p: &mut Parse, id: u32) {
    if let Some(i) = p
        .win_stack
        .iter()
        .rposition(|m| m.wins.first().is_some_and(|w| w.id == id))
    {
        p.win_stack.remove(i);
    }
}

/// `sqlite3WindowCodeInit`: `id` is the SELECT's main window.
pub fn code_init(p: &mut Parse, id: u32, n_eph_expr: i32) {
    let idx = stack_index(p, id);
    let mut m = p.win_stack.remove(idx);
    let v = p.vdbe();
    v.add_op2(op::OPEN_EPHEMERAL, m.i_eph_csr, n_eph_expr);
    v.add_op2(op::OPEN_DUP, m.i_eph_csr + 1, m.i_eph_csr);
    v.add_op2(op::OPEN_DUP, m.i_eph_csr + 2, m.i_eph_csr);
    v.add_op2(op::OPEN_DUP, m.i_eph_csr + 3, m.i_eph_csr);
    if let Some(part) = m.partition.as_deref() {
        let n = part.a.len() as i32;
        m.reg_part = p.n_mem + 1;
        p.n_mem += n;
        p.vdbe()
            .add_op3(op::NULL, 0, m.reg_part, m.reg_part + n - 1);
    }
    p.n_mem += 1;
    m.reg_one = p.n_mem;
    p.vdbe().add_op2(op::INTEGER, 1, m.reg_one);
    if m.e_exclude != 0 {
        p.n_mem += 1;
        m.reg_start_rowid = p.n_mem;
        p.n_mem += 1;
        m.reg_end_rowid = p.n_mem;
        m.csr_app = p.n_tab;
        p.n_tab += 1;
        p.vdbe().add_op2(op::INTEGER, 1, m.reg_start_rowid);
        p.vdbe().add_op2(op::INTEGER, 0, m.reg_end_rowid);
        p.vdbe().add_op2(op::OPEN_DUP, m.csr_app, m.i_eph_csr);
        p.win_stack.insert(idx, m);
        return;
    }
    for w in &mut m.wins {
        if w.flags & FUNC_MINMAX != 0 && w.e_start != tk::UNBOUNDED {
            let list = w.args.clone().unwrap_or_default();
            let mut ki = key_info_from_expr_list(p, &list, 0, 0);
            w.csr_app = p.n_tab;
            p.n_tab += 1;
            w.reg_app = p.n_mem + 1;
            p.n_mem += 3;
            if w.name.get(1) == Some(&b'i') {
                ki.sort_flags[0] = so::KEYINFO_ORDER_DESC;
            }
            p.vdbe().add_op2(op::OPEN_EPHEMERAL, w.csr_app, 2);
            p.vdbe().append_p4(P4::KeyInfo(Arc::new(ki)));
            p.vdbe().add_op2(op::INTEGER, 0, w.reg_app + 1);
        } else if w.is("nth_value") || w.is("first_value") {
            w.reg_app = p.n_mem + 1;
            w.csr_app = p.n_tab;
            p.n_tab += 1;
            p.n_mem += 2;
            p.vdbe().add_op2(op::OPEN_DUP, w.csr_app, m.i_eph_csr);
        } else if w.is("lead") || w.is("lag") {
            w.csr_app = p.n_tab;
            p.n_tab += 1;
            p.vdbe().add_op2(op::OPEN_DUP, w.csr_app, m.i_eph_csr);
        }
    }
    p.win_stack.insert(idx, m);
}

/// `windowCheckValue`
fn check_value(p: &mut Parse, reg: i32, e_cond: usize) {
    const ERR: [&str; 5] = [
        "frame starting offset must be a non-negative integer",
        "frame ending offset must be a non-negative integer",
        "second argument to nth_value must be a positive integer",
        "frame starting offset must be a non-negative number",
        "frame ending offset must be a non-negative number",
    ];
    const OPS: [u8; 5] = [op::GE, op::GE, op::GT, op::GE, op::GE];
    let reg_zero = p.get_temp_reg();
    p.vdbe().add_op2(op::INTEGER, 0, reg_zero);
    if e_cond >= 3 {
        let reg_string = p.get_temp_reg();
        p.vdbe()
            .add_op4(op::STRING8, 0, reg_string, 0, P4::Str(Vec::new()));
        let here = p.current_addr();
        p.vdbe().add_op3(op::GE, reg_string, here + 2, reg);
        p.vdbe()
            .change_p5(u16::from(aff::NUMERIC) | super::codegen::JUMPIFNULL as u16);
    } else {
        let here = p.current_addr();
        p.vdbe().add_op2(op::MUST_BE_INT, reg, here + 2);
    }
    let here = p.current_addr();
    p.vdbe().add_op3(OPS[e_cond], reg_zero, here + 2, reg);
    p.vdbe().change_p5(u16::from(aff::NUMERIC));
    p.may_abort();
    p.vdbe().add_op2(
        op::HALT,
        crate::error::ErrorCode::ERROR.0,
        i32::from(super::ast::oe::ABORT),
    );
    p.vdbe().append_p4(P4::Str(ERR[e_cond].as_bytes().to_vec()));
    p.release_temp_reg(reg_zero);
}

/// A cursor and the registers of its peer values (`WindowCsrAndReg`).
#[derive(Debug, Clone, Copy, Default)]
struct CsrAndReg {
    csr: i32,
    reg: i32,
}

/// `WINDOW_RETURN_ROW`
const RETURN_ROW: u8 = 1;
/// `WINDOW_AGGINVERSE`
const AGGINVERSE: u8 = 2;
/// `WINDOW_AGGSTEP`
const AGGSTEP: u8 = 3;

/// `WindowCodeArg`
struct Arg {
    m: MWin,
    addr_gosub: i32,
    reg_gosub: i32,
    reg_arg: i32,
    e_delete: u8,
    reg_rowid: i32,
    start: CsrAndReg,
    current: CsrAndReg,
    end: CsrAndReg,
}

/// `windowReadPeerValues`
fn read_peer_values(p: &mut Parse, a: &Arg, csr: i32, reg: i32) {
    if let Some(ob) = a.m.order_by.as_deref() {
        let i_col_off = a.m.n_buffer_col + a.m.partition.as_ref().map_or(0, |l| l.a.len() as i32);
        for i in 0..ob.a.len() as i32 {
            p.vdbe().add_op3(op::COLUMN, csr, i_col_off + i, reg + i);
        }
    }
}

/// `windowAggStep`
fn agg_step(p: &mut Parse, a: &Arg, csr: i32, b_inverse: bool, reg: i32) {
    let m = &a.m;
    for w in &m.wins {
        let mut n_arg = if w.b_expr_args { 0 } else { w.arg_count() };
        for i in 0..n_arg {
            if i != 1 || !w.is("nth_value") {
                p.vdbe().add_op3(op::COLUMN, csr, w.i_arg_col + i, reg + i);
            } else {
                p.vdbe()
                    .add_op3(op::COLUMN, m.i_eph_csr, w.i_arg_col + i, reg + i);
            }
        }
        let mut reg_arg = reg;
        let mut addr_if = 0;
        if w.has_filter {
            let reg_tmp = p.get_temp_reg();
            p.vdbe()
                .add_op3(op::COLUMN, csr, w.i_arg_col + n_arg, reg_tmp);
            addr_if = p.vdbe().add_op3(op::IF_NOT, reg_tmp, 0, 1);
            p.release_temp_reg(reg_tmp);
        }
        if m.reg_start_rowid == 0 && w.flags & FUNC_MINMAX != 0 && w.e_start != tk::UNBOUNDED {
            let addr_is_null = p.vdbe().add_op1(op::IS_NULL, reg_arg);
            if !b_inverse {
                p.vdbe().add_op2(op::ADD_IMM, w.reg_app + 1, 1);
                p.vdbe().add_op2(op::S_COPY, reg_arg, w.reg_app);
                p.vdbe()
                    .add_op3(op::MAKE_RECORD, w.reg_app, 2, w.reg_app + 2);
                p.vdbe().add_op2(op::IDX_INSERT, w.csr_app, w.reg_app + 2);
            } else {
                p.vdbe().add_op4_int(op::SEEK_GE, w.csr_app, 0, reg_arg, 1);
                p.vdbe().add_op1(op::DELETE, w.csr_app);
                let here = p.current_addr();
                p.vdbe().jump_here(here - 2);
            }
            p.vdbe().jump_here(addr_is_null);
        } else if w.reg_app != 0 {
            p.vdbe()
                .add_op2(op::ADD_IMM, w.reg_app + 1 - i32::from(b_inverse), 1);
        } else if !(w.is("lead") || w.is("lag")) {
            if w.b_expr_args {
                let mut i_op = p.current_addr();
                let mut args = w.args.clone().unwrap_or_default();
                n_arg = args.a.len() as i32;
                reg_arg = p.get_temp_range(n_arg);
                super::exprcode::expr_code_expr_list(p, &mut args, reg_arg, 0, 0);
                let end = p.current_addr();
                while i_op < end {
                    let o = p.vdbe().get_op(i_op);
                    if o.opcode == op::COLUMN && o.p1 == m.i_eph_csr {
                        o.p1 = csr;
                    }
                    i_op += 1;
                }
            }
            if w.flags & FUNC_NEEDCOLL != 0 {
                let a0 = w
                    .args
                    .as_deref()
                    .and_then(|l| l.a[0].expr.as_deref())
                    .cloned()
                    .expect("an argument");
                let c = expr_nn_coll(p, &a0);
                p.vdbe().add_op4(op::COLL_SEQ, 0, 0, 0, P4::CollSeq(c));
            }
            p.vdbe().add_op3(
                if b_inverse {
                    op::AGG_INVERSE
                } else {
                    op::AGG_STEP
                },
                i32::from(b_inverse),
                reg_arg,
                w.reg_accum,
            );
            p.vdbe().append_p4(P4::FuncDef(w.func.clone()));
            p.vdbe().change_p5(n_arg as u16);
            if w.b_expr_args {
                p.release_temp_range(reg_arg, n_arg);
            }
        }
        if addr_if != 0 {
            p.vdbe().jump_here(addr_if);
        }
    }
}

/// `windowAggFinal`
fn agg_final(p: &mut Parse, a: &Arg, b_fin: bool) {
    let m = &a.m;
    for w in &m.wins {
        if m.reg_start_rowid == 0 && w.flags & FUNC_MINMAX != 0 && w.e_start != tk::UNBOUNDED {
            p.vdbe().add_op2(op::NULL, 0, w.reg_result);
            p.vdbe().add_op1(op::LAST, w.csr_app);
            p.vdbe().add_op3(op::COLUMN, w.csr_app, 0, w.reg_result);
            let here = p.current_addr();
            p.vdbe().jump_here(here - 2);
        } else if w.reg_app != 0 {
        } else {
            let n_arg = w.arg_count();
            if b_fin {
                p.vdbe().add_op2(op::AGG_FINAL, w.reg_accum, n_arg);
                p.vdbe().append_p4(P4::FuncDef(w.func.clone()));
                p.vdbe().add_op2(op::COPY, w.reg_accum, w.reg_result);
                p.vdbe().add_op2(op::NULL, 0, w.reg_accum);
            } else {
                p.vdbe()
                    .add_op3(op::AGG_VALUE, w.reg_accum, n_arg, w.reg_result);
                p.vdbe().append_p4(P4::FuncDef(w.func.clone()));
            }
        }
    }
}

/// `windowFullScan`
fn full_scan(p: &mut Parse, a: &Arg) {
    let m = &a.m;
    let csr = m.csr_app;
    let n_peer = m.order_by.as_ref().map_or(0, |l| l.a.len() as i32);
    let lbl_next = p.make_label();
    let lbl_brk = p.make_label();
    let reg_c_rowid = p.get_temp_reg();
    let reg_rowid = p.get_temp_reg();
    let (mut reg_c_peer, mut reg_peer) = (0, 0);
    if n_peer > 0 {
        reg_c_peer = p.get_temp_range(n_peer);
        reg_peer = p.get_temp_range(n_peer);
    }
    p.vdbe().add_op2(op::ROWID, m.i_eph_csr, reg_c_rowid);
    read_peer_values(p, a, m.i_eph_csr, reg_c_peer);
    for w in &m.wins {
        p.vdbe().add_op2(op::NULL, 0, w.reg_accum);
    }
    p.vdbe()
        .add_op3(op::SEEK_GE, csr, lbl_brk, m.reg_start_rowid);
    let addr_next = p.current_addr();
    p.vdbe().add_op2(op::ROWID, csr, reg_rowid);
    p.vdbe()
        .add_op3(op::GT, m.reg_end_rowid, lbl_brk, reg_rowid);
    if m.e_exclude == tk::CURRENT {
        p.vdbe().add_op3(op::EQ, reg_c_rowid, lbl_next, reg_rowid);
    } else if m.e_exclude != tk::NO {
        let mut addr_eq = 0;
        let ki = m
            .order_by
            .clone()
            .map(|ob| key_info_from_expr_list(p, &ob, 0, 0));
        if m.e_exclude == tk::TIES {
            addr_eq = p.vdbe().add_op3(op::EQ, reg_c_rowid, 0, reg_rowid);
        }
        if let Some(ki) = ki {
            read_peer_values(p, a, csr, reg_peer);
            p.vdbe().add_op3(op::COMPARE, reg_peer, reg_c_peer, n_peer);
            p.vdbe().append_p4(P4::KeyInfo(Arc::new(ki)));
            let addr = p.current_addr() + 1;
            p.vdbe().add_op3(op::JUMP, addr, lbl_next, addr);
        } else {
            p.vdbe().add_op2(op::GOTO, 0, lbl_next);
        }
        if addr_eq != 0 {
            p.vdbe().jump_here(addr_eq);
        }
    }
    agg_step(p, a, csr, false, a.reg_arg);
    p.resolve_label(lbl_next);
    p.vdbe().add_op2(op::NEXT, csr, addr_next);
    p.vdbe().jump_here(addr_next - 1);
    p.vdbe().jump_here(addr_next + 1);
    p.release_temp_reg(reg_rowid);
    p.release_temp_reg(reg_c_rowid);
    if n_peer > 0 {
        p.release_temp_range(reg_peer, n_peer);
        p.release_temp_range(reg_c_peer, n_peer);
    }
    agg_final(p, a, true);
}

/// `windowReturnOneRow`
fn return_one_row(p: &mut Parse, a: &Arg) {
    let m = &a.m;
    if m.reg_start_rowid != 0 {
        full_scan(p, a);
    } else {
        for w in &m.wins {
            if w.is("nth_value") || w.is("first_value") {
                let csr = w.csr_app;
                let lbl = p.make_label();
                let tmp = p.get_temp_reg();
                p.vdbe().add_op2(op::NULL, 0, w.reg_result);
                if w.is("nth_value") {
                    p.vdbe()
                        .add_op3(op::COLUMN, m.i_eph_csr, w.i_arg_col + 1, tmp);
                    check_value(p, tmp, 2);
                } else {
                    p.vdbe().add_op2(op::INTEGER, 1, tmp);
                }
                p.vdbe().add_op3(op::ADD, tmp, w.reg_app, tmp);
                p.vdbe().add_op3(op::GT, w.reg_app + 1, lbl, tmp);
                p.vdbe().add_op3(op::SEEK_ROWID, csr, 0, tmp);
                p.vdbe().add_op3(op::COLUMN, csr, w.i_arg_col, w.reg_result);
                p.resolve_label(lbl);
                p.release_temp_reg(tmp);
            } else if w.is("lead") || w.is("lag") {
                let n_arg = w.arg_count();
                let csr = w.csr_app;
                let lbl = p.make_label();
                let tmp = p.get_temp_reg();
                let i_eph = m.i_eph_csr;
                if n_arg < 3 {
                    p.vdbe().add_op2(op::NULL, 0, w.reg_result);
                } else {
                    p.vdbe()
                        .add_op3(op::COLUMN, i_eph, w.i_arg_col + 2, w.reg_result);
                }
                p.vdbe().add_op2(op::ROWID, i_eph, tmp);
                if n_arg < 2 {
                    let val = if w.is("lead") { 1 } else { -1 };
                    p.vdbe().add_op2(op::ADD_IMM, tmp, val);
                } else {
                    let o = if w.is("lead") { op::ADD } else { op::SUBTRACT };
                    let tmp2 = p.get_temp_reg();
                    p.vdbe().add_op3(op::COLUMN, i_eph, w.i_arg_col + 1, tmp2);
                    p.vdbe().add_op3(o, tmp2, tmp, tmp);
                    p.release_temp_reg(tmp2);
                }
                p.vdbe().add_op3(op::SEEK_ROWID, csr, lbl, tmp);
                p.vdbe().add_op3(op::COLUMN, csr, w.i_arg_col, w.reg_result);
                p.resolve_label(lbl);
                p.release_temp_reg(tmp);
            }
        }
    }
    p.vdbe().add_op2(op::GOSUB, a.reg_gosub, a.addr_gosub);
}

/// `windowInitAccum`
fn init_accum(p: &mut Parse, m: &MWin) -> i32 {
    let mut n_arg = 0;
    for w in &m.wins {
        p.vdbe().add_op2(op::NULL, 0, w.reg_accum);
        n_arg = n_arg.max(w.arg_count());
        if m.reg_start_rowid == 0 {
            if w.is("nth_value") || w.is("first_value") {
                p.vdbe().add_op2(op::INTEGER, 0, w.reg_app);
                p.vdbe().add_op2(op::INTEGER, 0, w.reg_app + 1);
            }
            if w.flags & FUNC_MINMAX != 0 && w.csr_app != 0 {
                p.vdbe().add_op1(op::RESET_SORTER, w.csr_app);
                p.vdbe().add_op2(op::INTEGER, 0, w.reg_app + 1);
            }
        }
    }
    let reg_arg = p.n_mem + 1;
    p.n_mem += n_arg;
    reg_arg
}

/// `windowCacheFrame`
fn cache_frame(m: &MWin) -> bool {
    m.reg_start_rowid != 0
        || m.wins
            .iter()
            .any(|w| w.is("nth_value") || w.is("first_value") || w.is("lead") || w.is("lag"))
}

/// `windowIfNewPeer`
fn if_new_peer(p: &mut Parse, order_by: Option<&ExprList>, reg_new: i32, reg_old: i32, addr: i32) {
    if let Some(ob) = order_by {
        let n_val = ob.a.len() as i32;
        let ki = key_info_from_expr_list(p, ob, 0, 0);
        p.vdbe().add_op3(op::COMPARE, reg_old, reg_new, n_val);
        p.vdbe().append_p4(P4::KeyInfo(Arc::new(ki)));
        let here = p.current_addr();
        p.vdbe().add_op3(op::JUMP, here + 1, addr, here + 1);
        p.vdbe().add_op3(op::COPY, reg_new, reg_old, n_val - 1);
    } else {
        p.vdbe().add_op2(op::GOTO, 0, addr);
    }
}

/// `windowCodeRangeTest`
fn code_range_test(p: &mut Parse, a: &Arg, op_: u8, csr1: i32, reg_val: i32, csr2: i32, lbl: i32) {
    let ob = a.m.order_by.clone().expect("an ORDER BY");
    let reg1 = p.get_temp_reg();
    let reg2 = p.get_temp_reg();
    p.n_mem += 1;
    let reg_string = p.n_mem;
    let mut arith = op::ADD;
    let addr_done = p.make_label();
    read_peer_values(p, a, csr1, reg1);
    read_peer_values(p, a, csr2, reg2);
    let mut o = op_;
    if ob.a[0].sort_flags & so::KEYINFO_ORDER_DESC != 0 {
        o = match o {
            op::GE => op::LE,
            op::GT => op::LT,
            _ => op::GE,
        };
        arith = op::SUBTRACT;
    }
    if ob.a[0].sort_flags & so::KEYINFO_ORDER_BIGNULL != 0 {
        let addr = p.vdbe().add_op1(op::NOT_NULL, reg1);
        match o {
            op::GE => {
                p.vdbe().add_op2(op::GOTO, 0, lbl);
            }
            op::GT => {
                p.vdbe().add_op2(op::NOT_NULL, reg2, lbl);
            }
            op::LE => {
                p.vdbe().add_op2(op::IS_NULL, reg2, lbl);
            }
            _ => {}
        }
        p.vdbe().add_op2(op::GOTO, 0, addr_done);
        p.vdbe().jump_here(addr);
        p.vdbe().add_op2(
            op::IS_NULL,
            reg2,
            if o == op::GT || o == op::GE {
                addr_done
            } else {
                lbl
            },
        );
    }
    p.vdbe()
        .add_op4(op::STRING8, 0, reg_string, 0, P4::Str(Vec::new()));
    let addr_ge = p.vdbe().add_op3(op::GE, reg_string, 0, reg1);
    if (o == op::GE && arith == op::ADD) || (o == op::LE && arith == op::SUBTRACT) {
        p.vdbe().add_op3(o, reg2, lbl, reg1);
    }
    p.vdbe().add_op3(arith, reg_val, reg1, reg1);
    p.vdbe().jump_here(addr_ge);
    p.vdbe().add_op3(o, reg2, lbl, reg1);
    let e0 = ob.a[0].expr.as_deref().cloned().expect("an expression");
    let c = expr_nn_coll(p, &e0);
    p.vdbe().append_p4(P4::CollSeq(c));
    p.vdbe().change_p5(super::codegen::NULLEQ as u16);
    p.resolve_label(addr_done);
    p.release_temp_reg(reg1);
    p.release_temp_reg(reg2);
}

/// `windowCodeOp`
fn code_op(p: &mut Parse, a: &Arg, op_: u8, reg_countdown: i32, jump_on_eof: bool) -> i32 {
    let m = &a.m;
    let mut ret = 0;
    let b_peer = m.e_frm_type != tk::ROWS;
    let lbl_done = p.make_label();
    let mut addr_next_range = 0;
    if op_ == AGGINVERSE && m.e_start == tk::UNBOUNDED {
        return 0;
    }
    if reg_countdown > 0 {
        if m.e_frm_type == tk::RANGE {
            addr_next_range = p.current_addr();
            if op_ == AGGINVERSE {
                if m.e_start == tk::FOLLOWING {
                    code_range_test(
                        p,
                        a,
                        op::LE,
                        a.current.csr,
                        reg_countdown,
                        a.start.csr,
                        lbl_done,
                    );
                } else {
                    code_range_test(
                        p,
                        a,
                        op::GE,
                        a.start.csr,
                        reg_countdown,
                        a.current.csr,
                        lbl_done,
                    );
                }
            } else {
                code_range_test(
                    p,
                    a,
                    op::GT,
                    a.end.csr,
                    reg_countdown,
                    a.current.csr,
                    lbl_done,
                );
            }
        } else {
            p.vdbe().add_op3(op::IF_POS, reg_countdown, lbl_done, 1);
        }
    }
    if op_ == RETURN_ROW && m.reg_start_rowid == 0 {
        agg_final(p, a, false);
    }
    let addr_continue = p.current_addr();
    if m.e_start == m.e_end && reg_countdown != 0 && m.e_frm_type == tk::RANGE {
        let r1 = p.get_temp_reg();
        let r2 = p.get_temp_reg();
        if op_ == AGGINVERSE {
            p.vdbe().add_op2(op::ROWID, a.start.csr, r1);
            p.vdbe().add_op2(op::ROWID, a.end.csr, r2);
            p.vdbe().add_op3(op::GE, r2, lbl_done, r1);
        } else if a.reg_rowid != 0 {
            p.vdbe().add_op2(op::ROWID, a.end.csr, r1);
            p.vdbe().add_op3(op::GE, a.reg_rowid, lbl_done, r1);
        }
        p.release_temp_reg(r1);
        p.release_temp_reg(r2);
    }
    let (csr, reg) = match op_ {
        RETURN_ROW => {
            return_one_row(p, a);
            (a.current.csr, a.current.reg)
        }
        AGGINVERSE => {
            if m.reg_start_rowid != 0 {
                p.vdbe().add_op2(op::ADD_IMM, m.reg_start_rowid, 1);
            } else {
                agg_step(p, a, a.start.csr, true, a.reg_arg);
            }
            (a.start.csr, a.start.reg)
        }
        _ => {
            if m.reg_start_rowid != 0 {
                p.vdbe().add_op2(op::ADD_IMM, m.reg_end_rowid, 1);
            } else {
                agg_step(p, a, a.end.csr, false, a.reg_arg);
            }
            (a.end.csr, a.end.reg)
        }
    };
    if op_ == a.e_delete {
        p.vdbe().add_op1(op::DELETE, csr);
        p.vdbe().change_p5(OPFLAG_SAVEPOSITION);
    }
    if jump_on_eof {
        let here = p.current_addr();
        p.vdbe().add_op2(op::NEXT, csr, here + 2);
        ret = p.vdbe().add_op0(op::GOTO);
    } else {
        let here = p.current_addr();
        p.vdbe()
            .add_op2(op::NEXT, csr, here + 1 + i32::from(b_peer));
        if b_peer {
            p.vdbe().add_op2(op::GOTO, 0, lbl_done);
        }
    }
    if b_peer {
        let n_reg = m.order_by.as_ref().map_or(0, |l| l.a.len() as i32);
        let reg_tmp = if n_reg > 0 {
            p.get_temp_range(n_reg)
        } else {
            0
        };
        read_peer_values(p, a, csr, reg_tmp);
        let ob = m.order_by.clone();
        if_new_peer(p, ob.as_deref(), reg_tmp, reg, addr_continue);
        p.release_temp_range(reg_tmp, n_reg);
    }
    if addr_next_range != 0 {
        p.vdbe().add_op2(op::GOTO, 0, addr_next_range);
    }
    p.resolve_label(lbl_done);
    ret
}

/// `windowExprGtZero`
fn expr_gt_zero(p: &Parse, e: Option<&Expr>) -> bool {
    let Some(e) = e else { return false };
    super::exprcode::value_from_expr(e, p.db.enc, aff::NUMERIC).is_some_and(|v| v.int_value() > 0)
}

/// `sqlite3WindowCodeStep`: the body of the loop over the subquery's rows
/// (`wi`, which this ends) and what follows it; each row of the result is
/// returned by a call to the subroutine at `addr_gosub`.
#[allow(clippy::too_many_lines)]
pub fn code_step(
    p: &mut Parse,
    id: u32,
    csr_input: i32,
    n_input: i32,
    wi: Box<super::where_::WhereInfo>,
    reg_gosub: i32,
    addr_gosub: i32,
) -> SrcList {
    let m = p.win_stack[stack_index(p, id)].clone();
    let order_by = m.order_by.clone();
    let lbl_where_end = p.make_label();
    let mut s = Arg {
        m: m.clone(),
        addr_gosub,
        reg_gosub,
        reg_arg: 0,
        e_delete: 0,
        reg_rowid: 0,
        start: CsrAndReg::default(),
        current: CsrAndReg::default(),
        end: CsrAndReg::default(),
    };
    s.current.csr = m.i_eph_csr;
    let csr_write = s.current.csr + 1;
    s.start.csr = s.current.csr + 2;
    s.end.csr = s.current.csr + 3;
    match m.e_start {
        tk::FOLLOWING => {
            if m.e_frm_type != tk::RANGE && expr_gt_zero(p, m.start.as_deref()) {
                s.e_delete = RETURN_ROW;
            }
        }
        tk::UNBOUNDED => {
            if !cache_frame(&m) {
                if m.e_end == tk::PRECEDING {
                    if m.e_frm_type != tk::RANGE && expr_gt_zero(p, m.end.as_deref()) {
                        s.e_delete = AGGSTEP;
                    }
                } else {
                    s.e_delete = RETURN_ROW;
                }
            }
        }
        _ => s.e_delete = AGGINVERSE,
    }
    let reg_new = p.n_mem + 1;
    p.n_mem += n_input;
    p.n_mem += 1;
    let reg_record = p.n_mem;
    p.n_mem += 1;
    s.reg_rowid = p.n_mem;
    let mut reg_start = 0;
    let mut reg_end = 0;
    if m.e_start == tk::PRECEDING || m.e_start == tk::FOLLOWING {
        p.n_mem += 1;
        reg_start = p.n_mem;
    }
    if m.e_end == tk::PRECEDING || m.e_end == tk::FOLLOWING {
        p.n_mem += 1;
        reg_end = p.n_mem;
    }
    let mut reg_new_peer = 0;
    let mut reg_peer = 0;
    if m.e_frm_type != tk::ROWS {
        let n_peer = order_by.as_ref().map_or(0, |l| l.a.len() as i32);
        reg_new_peer = reg_new + m.n_buffer_col;
        if let Some(part) = m.partition.as_deref() {
            reg_new_peer += part.a.len() as i32;
        }
        reg_peer = p.n_mem + 1;
        p.n_mem += n_peer;
        s.start.reg = p.n_mem + 1;
        p.n_mem += n_peer;
        s.current.reg = p.n_mem + 1;
        p.n_mem += n_peer;
        s.end.reg = p.n_mem + 1;
        p.n_mem += n_peer;
    }
    for i in 0..n_input {
        p.vdbe().add_op3(op::COLUMN, csr_input, i, reg_new + i);
    }
    p.vdbe()
        .add_op3(op::MAKE_RECORD, reg_new, n_input, reg_record);
    let mut reg_flush_part = 0;
    let mut addr_gosub_flush = 0;
    if let Some(part) = m.partition.clone() {
        let n_part = part.a.len() as i32;
        let reg_new_part = reg_new + m.n_buffer_col;
        let ki = key_info_from_expr_list(p, &part, 0, 0);
        p.n_mem += 1;
        reg_flush_part = p.n_mem;
        let addr = p
            .vdbe()
            .add_op3(op::COMPARE, reg_new_part, m.reg_part, n_part);
        p.vdbe().append_p4(P4::KeyInfo(Arc::new(ki)));
        p.vdbe().add_op3(op::JUMP, addr + 2, addr + 4, addr + 2);
        addr_gosub_flush = p.vdbe().add_op1(op::GOSUB, reg_flush_part);
        p.comment("call flush_partition");
        p.vdbe()
            .add_op3(op::COPY, reg_new_part, m.reg_part, n_part - 1);
    }
    p.vdbe().add_op2(op::NEW_ROWID, csr_write, s.reg_rowid);
    p.vdbe()
        .add_op3(op::INSERT, csr_write, reg_record, s.reg_rowid);
    let addr_ne = p.vdbe().add_op3(op::NE, m.reg_one, 0, s.reg_rowid);
    s.reg_arg = init_accum(p, &m);
    if reg_start != 0 {
        let mut e = m.start.clone().expect("the start");
        super::exprcode::expr_code(p, &mut e, reg_start);
        check_value(p, reg_start, if m.e_frm_type == tk::RANGE { 3 } else { 0 });
    }
    if reg_end != 0 {
        let mut e = m.end.clone().expect("the end");
        super::exprcode::expr_code(p, &mut e, reg_end);
        check_value(p, reg_end, if m.e_frm_type == tk::RANGE { 4 } else { 1 });
    }
    if m.e_frm_type != tk::RANGE && m.e_start == m.e_end && reg_start != 0 {
        let o = if m.e_start == tk::FOLLOWING {
            op::GE
        } else {
            op::LE
        };
        let addr_ge = p.vdbe().add_op3(o, reg_start, 0, reg_end);
        agg_final(p, &s, false);
        p.vdbe().add_op1(op::REWIND, s.current.csr);
        return_one_row(p, &s);
        p.vdbe().add_op1(op::RESET_SORTER, s.current.csr);
        p.vdbe().add_op2(op::GOTO, 0, lbl_where_end);
        p.vdbe().jump_here(addr_ge);
    }
    if m.e_start == tk::FOLLOWING && m.e_frm_type != tk::RANGE && reg_end != 0 {
        p.vdbe()
            .add_op3(op::SUBTRACT, reg_start, reg_end, reg_start);
    }
    if m.e_start != tk::UNBOUNDED {
        p.vdbe().add_op1(op::REWIND, s.start.csr);
    }
    p.vdbe().add_op1(op::REWIND, s.current.csr);
    p.vdbe().add_op1(op::REWIND, s.end.csr);
    if reg_peer != 0 {
        if let Some(ob) = order_by.as_deref() {
            let n = ob.a.len() as i32 - 1;
            p.vdbe().add_op3(op::COPY, reg_new_peer, reg_peer, n);
            p.vdbe().add_op3(op::COPY, reg_peer, s.start.reg, n);
            p.vdbe().add_op3(op::COPY, reg_peer, s.current.reg, n);
            p.vdbe().add_op3(op::COPY, reg_peer, s.end.reg, n);
        }
    }
    p.vdbe().add_op2(op::GOTO, 0, lbl_where_end);
    p.vdbe().jump_here(addr_ne);
    if reg_peer != 0 {
        if_new_peer(
            p,
            order_by.as_deref(),
            reg_new_peer,
            reg_peer,
            lbl_where_end,
        );
    }
    if m.e_start == tk::FOLLOWING {
        code_op(p, &s, AGGSTEP, 0, false);
        if m.e_end != tk::UNBOUNDED {
            if m.e_frm_type == tk::RANGE {
                let lbl = p.make_label();
                let addr_next = p.current_addr();
                code_range_test(p, &s, op::GE, s.current.csr, reg_end, s.end.csr, lbl);
                code_op(p, &s, AGGINVERSE, reg_start, false);
                code_op(p, &s, RETURN_ROW, 0, false);
                p.vdbe().add_op2(op::GOTO, 0, addr_next);
                p.resolve_label(lbl);
            } else {
                code_op(p, &s, RETURN_ROW, reg_end, false);
                code_op(p, &s, AGGINVERSE, reg_start, false);
            }
        }
    } else if m.e_end == tk::PRECEDING {
        let b_rps = m.e_start == tk::PRECEDING && m.e_frm_type == tk::RANGE;
        code_op(p, &s, AGGSTEP, reg_end, false);
        if b_rps {
            code_op(p, &s, AGGINVERSE, reg_start, false);
        }
        code_op(p, &s, RETURN_ROW, 0, false);
        if !b_rps {
            code_op(p, &s, AGGINVERSE, reg_start, false);
        }
    } else {
        code_op(p, &s, AGGSTEP, 0, false);
        if m.e_end != tk::UNBOUNDED {
            if m.e_frm_type == tk::RANGE {
                let mut lbl = 0;
                let addr = p.current_addr();
                if reg_end != 0 {
                    lbl = p.make_label();
                    code_range_test(p, &s, op::GE, s.current.csr, reg_end, s.end.csr, lbl);
                }
                code_op(p, &s, RETURN_ROW, 0, false);
                code_op(p, &s, AGGINVERSE, reg_start, false);
                if reg_end != 0 {
                    p.vdbe().add_op2(op::GOTO, 0, addr);
                    p.resolve_label(lbl);
                }
            } else {
                let mut addr = 0;
                if reg_end != 0 {
                    addr = p.vdbe().add_op3(op::IF_POS, reg_end, 0, 1);
                }
                code_op(p, &s, RETURN_ROW, 0, false);
                code_op(p, &s, AGGINVERSE, reg_start, false);
                if reg_end != 0 {
                    p.vdbe().jump_here(addr);
                }
            }
        }
    }
    p.resolve_label(lbl_where_end);
    let src = super::where_::where_end(p, wi);
    let mut addr_integer = 0;
    if m.partition.is_some() {
        addr_integer = p.vdbe().add_op2(op::INTEGER, 0, reg_flush_part);
        p.vdbe().jump_here(addr_gosub_flush);
    }
    s.reg_rowid = 0;
    let addr_empty = p.vdbe().add_op1(op::REWIND, csr_write);
    if m.e_end == tk::PRECEDING {
        let b_rps = m.e_start == tk::PRECEDING && m.e_frm_type == tk::RANGE;
        code_op(p, &s, AGGSTEP, reg_end, false);
        if b_rps {
            code_op(p, &s, AGGINVERSE, reg_start, false);
        }
        code_op(p, &s, RETURN_ROW, 0, false);
    } else if m.e_start == tk::FOLLOWING {
        code_op(p, &s, AGGSTEP, 0, false);
        let addr_start;
        let addr_break1;
        let addr_break2;
        if m.e_frm_type == tk::RANGE {
            addr_start = p.current_addr();
            addr_break2 = code_op(p, &s, AGGINVERSE, reg_start, true);
            addr_break1 = code_op(p, &s, RETURN_ROW, 0, true);
        } else if m.e_end == tk::UNBOUNDED {
            addr_start = p.current_addr();
            addr_break1 = code_op(p, &s, RETURN_ROW, reg_start, true);
            addr_break2 = code_op(p, &s, AGGINVERSE, 0, true);
        } else {
            p.vdbe().add_op3(op::SUBTRACT, reg_start, reg_end, reg_end);
            p.vdbe().add_op2(op::INTEGER, 0, reg_start);
            addr_start = p.current_addr();
            addr_break1 = code_op(p, &s, RETURN_ROW, reg_end, true);
            addr_break2 = code_op(p, &s, AGGINVERSE, reg_start, true);
        }
        p.vdbe().add_op2(op::GOTO, 0, addr_start);
        p.vdbe().jump_here(addr_break2);
        let addr_start = p.current_addr();
        let addr_break3 = code_op(p, &s, RETURN_ROW, 0, true);
        p.vdbe().add_op2(op::GOTO, 0, addr_start);
        p.vdbe().jump_here(addr_break1);
        p.vdbe().jump_here(addr_break3);
    } else {
        code_op(p, &s, AGGSTEP, 0, false);
        let addr_start = p.current_addr();
        let addr_break = code_op(p, &s, RETURN_ROW, 0, true);
        code_op(p, &s, AGGINVERSE, reg_start, false);
        p.vdbe().add_op2(op::GOTO, 0, addr_start);
        p.vdbe().jump_here(addr_break);
    }
    p.vdbe().jump_here(addr_empty);
    p.vdbe().add_op1(op::RESET_SORTER, s.current.csr);
    if m.partition.is_some() {
        if m.reg_start_rowid != 0 {
            p.vdbe().add_op2(op::INTEGER, 1, m.reg_start_rowid);
            p.vdbe().add_op2(op::INTEGER, 0, m.reg_end_rowid);
        }
        let here = p.current_addr();
        p.vdbe().change_p1(addr_integer, here);
        p.vdbe().add_op1(op::RETURN, reg_flush_part);
    }
    src
}
