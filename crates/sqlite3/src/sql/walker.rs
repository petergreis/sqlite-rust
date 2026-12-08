//! Walking parse trees (`walker.c`): a [`Walker`] is called back for each
//! expression and, if it wants, each SELECT, in C's order.

use super::ast::*;

/// What a callback tells the walker to do next (`WRC_*`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wrc {
    /// `WRC_Continue`: walk the node's children.
    Continue,
    /// `WRC_Prune`: skip the node's children.
    Prune,
    /// `WRC_Abort`: stop the walk.
    Abort,
}

/// The callbacks of a walk (C's `Walker`).
pub trait Walker {
    /// `xExprCallback`
    fn expr(&mut self, e: &mut Expr) -> Wrc;

    /// `xSelectCallback`, or `None` for none (then SELECTs are not
    /// entered).
    fn select(&mut self, _s: &mut Select) -> Option<Wrc> {
        None
    }

    /// `xSelectCallback2`, called after a SELECT's children.
    fn select2(&mut self, _s: &mut Select) {}

    /// Whether the window definitions of a SELECT (`WINDOW w AS ...`) are
    /// walked (C: `xSelectCallback2` is `sqlite3WalkWinDefnDummyCallback`
    /// or `sqlite3SelectPopWith`, or the parse is a rename).
    fn walks_win_defn(&self) -> bool {
        false
    }
}

/// `sqlite3WalkExpr`: true if the walk was aborted.
pub fn walk_expr<W: Walker + ?Sized>(w: &mut W, e: Option<&mut Expr>) -> bool {
    match e {
        Some(e) => walk_expr_nn(w, e),
        None => false,
    }
}

/// `sqlite3WalkExprNN`
pub fn walk_expr_nn<W: Walker + ?Sized>(w: &mut W, mut e: &mut Expr) -> bool {
    loop {
        match w.expr(e) {
            Wrc::Abort => return true,
            Wrc::Prune => return false,
            Wrc::Continue => {}
        }
        if e.has(ep::TOKEN_ONLY | ep::LEAF) {
            return false;
        }
        if let Some(l) = e.left.as_deref_mut() {
            if walk_expr_nn(w, l) {
                return true;
            }
        }
        if e.right.is_some() {
            e = e.right.as_deref_mut().expect("a right operand");
            continue;
        }
        match &mut e.x {
            ExprX::Select(s) => return walk_select(w, Some(s)),
            ExprX::List(l) => {
                if walk_expr_list(w, Some(l)) {
                    return true;
                }
            }
            ExprX::None => {}
        }
        if e.has(ep::WIN_FUNC) {
            if let ExprY::Win(win) = &mut e.y {
                if walk_window_list(w, Some(win), true) {
                    return true;
                }
            }
        }
        return false;
    }
}

/// `sqlite3WalkExprList`
pub fn walk_expr_list<W: Walker + ?Sized>(w: &mut W, l: Option<&mut ExprList>) -> bool {
    if let Some(l) = l {
        for it in &mut l.a {
            if walk_expr(w, it.expr.as_deref_mut()) {
                return true;
            }
        }
    }
    false
}

/// `walkWindowList`: the expressions of a window (and, unless `one_only`,
/// of the windows chained to it).
pub fn walk_window_list<W: Walker + ?Sized>(
    w: &mut W,
    mut win: Option<&mut Window>,
    one_only: bool,
) -> bool {
    while let Some(x) = win {
        if walk_expr_list(w, x.order_by.as_deref_mut())
            || walk_expr_list(w, x.partition.as_deref_mut())
            || walk_expr(w, x.filter.as_deref_mut())
            || walk_expr(w, x.start.as_deref_mut())
            || walk_expr(w, x.end.as_deref_mut())
        {
            return true;
        }
        if one_only {
            break;
        }
        win = x.next_win.as_deref_mut();
    }
    false
}

/// `sqlite3WalkSelectExpr`: the expressions of one SELECT.
pub fn walk_select_expr<W: Walker + ?Sized>(w: &mut W, s: &mut Select) -> bool {
    if walk_expr_list(w, s.e_list.as_deref_mut())
        || walk_expr(w, s.where_.as_deref_mut())
        || walk_expr_list(w, s.group_by.as_deref_mut())
        || walk_expr(w, s.having.as_deref_mut())
        || walk_expr_list(w, s.order_by.as_deref_mut())
        || walk_expr(w, s.limit.as_deref_mut())
    {
        return true;
    }
    if s.win_defn.is_some() && w.walks_win_defn() {
        return walk_window_list(w, s.win_defn.as_deref_mut(), false);
    }
    false
}

/// `sqlite3WalkSelectFrom`: the subqueries and table-function arguments of
/// a FROM clause.
pub fn walk_select_from<W: Walker + ?Sized>(w: &mut W, s: &mut Select) -> bool {
    if let Some(src) = s.src.as_deref_mut() {
        for it in &mut src.a {
            if it.fg.is_subquery {
                if let SrcU4::Subq(sq) = &mut it.u4 {
                    if walk_select(w, Some(&mut sq.select)) {
                        return true;
                    }
                }
            }
            if it.fg.is_tab_func {
                if let SrcU1::FuncArg(a) = &mut it.u1 {
                    if walk_expr_list(w, a.as_deref_mut()) {
                        return true;
                    }
                }
            }
        }
    }
    false
}

/// `sqlite3WalkSelect`: a SELECT and the SELECTs of its compound.
pub fn walk_select<W: Walker + ?Sized>(w: &mut W, s: Option<&mut Select>) -> bool {
    let mut s = match s {
        Some(s) => s,
        None => return false,
    };
    loop {
        match w.select(s) {
            None => return false,
            Some(Wrc::Abort) => return true,
            Some(Wrc::Prune) => return false,
            Some(Wrc::Continue) => {}
        }
        if walk_select_expr(w, s) || walk_select_from(w, s) {
            return true;
        }
        w.select2(s);
        match s.prior.as_deref_mut() {
            Some(p) => s = p,
            None => return false,
        }
    }
}
