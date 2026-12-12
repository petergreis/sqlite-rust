//! Building expression trees (the constructors of `expr.c`, and the
//! helpers `parse.y` keeps for itself).

use crate::connection::limit;
use crate::util::bstr::bstr;
use crate::util::ctype::{is_digit, is_quote, is_space, is_xdigit};
use crate::util::num::get_int32;
use crate::util::strings::{dequote, str_icmp};

use super::ast::*;
use super::parse::Parse;
use super::tk;
use super::walker::{walk_expr_list, walk_expr_nn, Walker, Wrc};

/// A boxed expression, as the builders pass them around (`Expr*`).
pub type PExpr = Option<Box<Expr>>;

/// `sqlite3DequoteExpr`: mark the token quoted and remove the quotes.
pub fn dequote_expr(p: &mut Expr) {
    let tok = p.token.as_ref().expect("a token");
    p.flags |= if tok.first() == Some(&b'"') {
        ep::QUOTED | ep::DBL_QUOTED
    } else {
        ep::QUOTED
    };
    if let Some(d) = dequote(tok) {
        p.token = Some(d);
    }
}

/// `sqlite3ExprAlloc`: a node with opcode `op` and, if `token` is given,
/// its text (dequoted if `dequote` and quoted).
pub fn expr_alloc(op: u8, token: Option<&[u8]>, dequote: bool) -> Box<Expr> {
    let mut e = Expr::new(op);
    if let Some(t) = token {
        e.token = Some(t.to_vec());
        if dequote && t.first().is_some_and(|&c| is_quote(c)) {
            dequote_expr(&mut e);
        }
    }
    e.n_height = 1;
    Box::new(e)
}

/// `sqlite3Expr`: a node with opcode `op` and the text `token` (empty
/// for `None`, as C's zero-length token).
pub fn expr(op: u8, token: Option<&[u8]>) -> Box<Expr> {
    expr_alloc(op, Some(token.unwrap_or_default()), false)
}

/// `sqlite3ExprInt32`
pub fn expr_int32(v: i32) -> Box<Expr> {
    let mut e = Expr::new(tk::INTEGER);
    e.flags = ep::INT_VALUE | ep::LEAF | if v != 0 { ep::IS_TRUE } else { ep::IS_FALSE };
    e.i_value = v;
    e.n_height = 1;
    Box::new(e)
}

/// `sqlite3ExprAttachSubtrees`
pub fn attach_subtrees(root: &mut Expr, left: PExpr, right: PExpr) {
    if let Some(r) = right {
        root.flags |= ep::PROPAGATE & r.flags;
        root.n_height = r.n_height + 1;
        root.right = Some(r);
    } else {
        root.n_height = 1;
    }
    if let Some(l) = left {
        root.flags |= ep::PROPAGATE & l.flags;
        if l.n_height >= root.n_height {
            root.n_height = l.n_height + 1;
        }
        root.left = Some(l);
    }
}

/// `sqlite3ExprCheckHeight`: false (with an error) if `n` is too deep.
pub fn check_height(p: &mut Parse, n: i32) -> bool {
    let mx = p.limit(limit::EXPR_DEPTH);
    if n > mx {
        p.error_msg(format!("Expression tree is too large (maximum depth {mx})"));
        return false;
    }
    true
}

/// `sqlite3PExpr`
pub fn p_expr(p: &mut Parse, op: u8, left: PExpr, right: PExpr) -> Box<Expr> {
    let mut e = Box::new(Expr::new(op));
    attach_subtrees(&mut e, left, right);
    check_height(p, e.n_height);
    e
}

fn height_of_expr(e: &PExpr, h: &mut i32) {
    if let Some(e) = e {
        *h = (*h).max(e.n_height);
    }
}

fn height_of_list(l: &Option<Box<ExprList>>, h: &mut i32) {
    if let Some(l) = l {
        for it in &l.a {
            height_of_expr(&it.expr, h);
        }
    }
}

fn height_of_select(s: &Select, h: &mut i32) {
    let mut p = Some(s);
    while let Some(s) = p {
        height_of_expr(&s.where_, h);
        height_of_expr(&s.having, h);
        height_of_expr(&s.limit, h);
        height_of_list(&s.e_list, h);
        height_of_list(&s.group_by, h);
        height_of_list(&s.order_by, h);
        p = s.prior.as_deref();
    }
}

/// `sqlite3ExprListFlags`
pub fn list_flags(l: &ExprList) -> u32 {
    l.a.iter()
        .map(|it| it.expr.as_ref().map_or(0, |e| e.flags))
        .fold(0, |a, b| a | b)
}

/// `exprSetHeight`
fn set_height(e: &mut Expr) {
    let mut h = e.left.as_ref().map_or(0, |l| l.n_height);
    if let Some(r) = &e.right {
        h = h.max(r.n_height);
    }
    match &e.x {
        ExprX::Select(s) => height_of_select(s, &mut h),
        ExprX::List(l) => {
            for it in &l.a {
                height_of_expr(&it.expr, &mut h);
            }
            e.flags |= ep::PROPAGATE & list_flags(l);
        }
        ExprX::None => {}
    }
    e.n_height = h + 1;
}

/// `sqlite3ExprSetHeightAndFlags`
pub fn set_height_and_flags(p: &mut Parse, e: &mut Expr) {
    if p.n_err != 0 {
        return;
    }
    set_height(e);
    check_height(p, e.n_height);
}

/// `sqlite3ExprAnd`
pub fn expr_and(p: &mut Parse, left: PExpr, right: PExpr) -> PExpr {
    match (left, right) {
        (None, r) => r,
        (l, None) => l,
        (Some(l), Some(r)) => {
            let f = l.flags | r.flags;
            if f & (ep::OUTER_ON | ep::INNER_ON | ep::IS_FALSE | ep::HAS_FUNC) == ep::IS_FALSE
                && !p.in_rename_object()
            {
                Some(expr_int32(0))
            } else {
                Some(p_expr(p, tk::AND, Some(l), Some(r)))
            }
        }
    }
}

/// `sqlite3ExprFunction`: a call of the function named by `name` with
/// `list` (`distinct` is `SF_Distinct`, `SF_All` or 0).
pub fn expr_function(
    p: &mut Parse,
    list: Option<Box<ExprList>>,
    name: &Token,
    distinct: u32,
) -> Box<Expr> {
    let text = p.text(name);
    let mut e = expr_alloc(tk::FUNCTION, Some(text), true);
    e.w = name.z.unwrap_or(0) as i32;
    if let Some(l) = &list {
        if l.a.len() as i32 > p.limit(limit::FUNCTION_ARG) && p.nested == 0 {
            p.error_msg(format!("too many arguments on function {}", bstr(text)));
        }
    }
    if let Some(l) = list {
        e.x = ExprX::List(l);
    }
    e.flags |= ep::HAS_FUNC;
    set_height_and_flags(p, &mut e);
    if distinct == sf::DISTINCT {
        e.flags |= ep::DISTINCT;
    }
    e
}

/// `sqlite3ExprOrderByAggregateError`
pub fn order_by_aggregate_error(p: &mut Parse, e: &Expr) {
    let name = bstr(e.token.as_deref().unwrap_or_default());
    p.error_msg(format!(
        "ORDER BY may not be used with non-aggregate {name}()"
    ));
}

/// `sqlite3ExprAddFunctionOrderBy`: attach the ORDER BY of an aggregate
/// call (`f(x ORDER BY y)`).
pub fn add_function_order_by(p: &mut Parse, e: Option<&mut Expr>, order_by: Box<ExprList>) {
    let Some(e) = e else { return };
    if e.list().map_or(true, |l| l.a.is_empty()) {
        // C keeps the list for clean-up but does not attach it.
        return;
    }
    if e.has(ep::WIN_FUNC) {
        order_by_aggregate_error(p, e);
        return;
    }
    if order_by.a.len() as i32 > p.limit(limit::COLUMN) {
        p.error_msg("too many terms in ORDER BY clause");
        return;
    }
    let mut ob = expr_alloc(tk::ORDER, None, false);
    ob.x = ExprX::List(order_by);
    ob.flags |= ep::FULL_SIZE;
    e.left = Some(ob);
}

/// `sqlite3ExprListAppend`
pub fn list_append(list: Option<Box<ExprList>>, e: PExpr) -> Box<ExprList> {
    let mut l = list.unwrap_or_default();
    l.a.push(ExprListItem {
        expr: e,
        ..Default::default()
    });
    l
}

/// `sqlite3ExprVectorSize`
pub fn vector_size(e: &Expr) -> usize {
    let op = if e.op == tk::REGISTER { e.op2 } else { e.op };
    match op {
        tk::VECTOR => e.list().map_or(0, |l| l.a.len()),
        tk::SELECT => e
            .select()
            .and_then(|s| s.e_list.as_ref())
            .map_or(0, |l| l.a.len()),
        _ => 1,
    }
}

/// `sqlite3ExprDup` with no flags: a deep copy, with the copies marked as
/// full-size, non-static nodes and their debug flags cleared.
pub fn expr_dup(e: &Expr) -> Box<Expr> {
    Box::new(dup_node(e, false, false))
}

/// `sqlite3ExprDup`: a deep copy; with `reduce` (`EXPRDUP_REDUCE`), the
/// copies are made as small as C makes them: a node without children
/// keeps only its token (`EP_TokenOnly`), others lose the fields from
/// `iTable` on (`EP_Reduced`), unless `EP_FullSize`; the nodes below the
/// top one share its allocation (`EP_Static`); every copy is marked
/// immutable.
pub fn expr_dup_flags(e: Option<&Expr>, reduce: bool) -> PExpr {
    e.map(|e| Box::new(dup_node(e, reduce, false)))
}

/// `exprDup`
fn dup_node(p: &Expr, reduce: bool, in_buf: bool) -> Expr {
    let size = if !reduce || p.has(ep::FULL_SIZE) {
        0
    } else if p.left.is_some() || !matches!(p.x, ExprX::None) {
        ep::REDUCED
    } else {
        ep::TOKEN_ONLY
    };
    let mut n = Expr {
        left: None,
        right: None,
        x: ExprX::None,
        y: ExprY::None,
        ..Expr::new(p.op)
    };
    n.aff_expr = p.aff_expr;
    n.op2 = p.op2;
    n.flags = p.flags;
    n.token = p.token.clone();
    n.i_value = p.i_value;
    if size != ep::TOKEN_ONLY {
        n.n_height = p.n_height;
    } else {
        n.n_height = 0;
    }
    if size == 0 {
        n.i_table = p.i_table;
        n.i_column = p.i_column;
        n.i_agg = p.i_agg;
        n.agg = p.agg;
        n.w = p.w;
        n.y = p.y.clone();
    } else {
        // (Not in the reduced node at all.)
        n.i_agg = 0;
    }
    n.flags &= !(ep::REDUCED | ep::TOKEN_ONLY | ep::STATIC);
    n.flags |= size;
    if in_buf {
        n.flags |= ep::STATIC;
    }
    n.vva_flags = if reduce { ep::VVA_IMMUTABLE } else { 0 };
    if (p.flags | n.flags) & (ep::TOKEN_ONLY | ep::LEAF) == 0 {
        n.x = match &p.x {
            ExprX::Select(s) => ExprX::Select(select_dup(s, reduce)),
            ExprX::List(l) => ExprX::List(list_dup_flags(l, reduce && p.op != tk::ORDER)),
            ExprX::None => ExprX::None,
        };
        if p.has(ep::WIN_FUNC) {
            if let ExprY::Win(w) = &p.y {
                n.y = ExprY::Win(window_dup(w));
            }
        }
        n.left = if p.op == tk::SELECT_COLUMN {
            p.left.clone()
        } else {
            p.left
                .as_deref()
                .map(|l| Box::new(dup_node(l, reduce, reduce)))
        };
        n.right = p
            .right
            .as_deref()
            .map(|r| Box::new(dup_node(r, reduce, reduce)));
    }
    n
}

/// `sqlite3ExprListDup` with no flags.
pub fn list_dup(l: &ExprList) -> Box<ExprList> {
    list_dup_flags(l, false)
}

/// `sqlite3ExprListDup`.  The fields of a vector assigned from a subquery
/// take their subquery from the copy of the first field, as in C.
pub fn list_dup_flags(l: &ExprList, reduce: bool) -> Box<ExprList> {
    let mut n = Box::new(ExprList {
        a: Vec::with_capacity(l.a.len()),
    });
    let mut prior_new: Option<Box<Expr>> = None;
    for it in &l.a {
        let mut e = expr_dup_flags(it.expr.as_deref(), reduce);
        if let Some(ne) = e.as_mut().filter(|x| x.op == tk::SELECT_COLUMN) {
            if ne.right.is_some() {
                prior_new = ne.right.clone();
                ne.left = ne.right.clone();
            } else {
                if prior_new.is_none() {
                    prior_new = it
                        .expr
                        .as_ref()
                        .and_then(|o| o.left.as_deref())
                        .map(|x| Box::new(dup_node(x, reduce, false)));
                    ne.right = prior_new.clone();
                }
                ne.left = prior_new.clone();
            }
        }
        n.a.push(ExprListItem {
            expr: e,
            ..it.clone_without_expr()
        });
    }
    n
}

/// `sqlite3WindowDup`
pub fn window_dup(w: &Window) -> Box<Window> {
    Box::new(Window {
        z_name: w.z_name.clone(),
        z_base: w.z_base.clone(),
        filter: expr_dup_flags(w.filter.as_deref(), false),
        partition: w.partition.as_deref().map(list_dup),
        order_by: w.order_by.as_deref().map(list_dup),
        e_frm_type: w.e_frm_type,
        e_end: w.e_end,
        e_start: w.e_start,
        e_exclude: w.e_exclude,
        b_expr_args: w.b_expr_args,
        start: expr_dup_flags(w.start.as_deref(), false),
        end: expr_dup_flags(w.end.as_deref(), false),
        b_implicit_frame: w.b_implicit_frame,
        w_func: w.w_func.clone(),
        reg_result: w.reg_result,
        ..Default::default()
    })
}

/// `sqlite3WindowListDup`
pub fn window_list_dup(w: Option<&Window>) -> Option<Box<Window>> {
    let w = w?;
    let mut n = window_dup(w);
    n.next_win = window_list_dup(w.next_win.as_deref());
    Some(n)
}

/// `sqlite3SrcListDup`
pub fn src_list_dup(s: &SrcList, reduce: bool) -> Box<SrcList> {
    let mut n = Box::new(SrcList {
        a: Vec::with_capacity(s.a.len()),
        n_alloc: s.a.len() as u32,
    });
    for it in &s.a {
        let mut ni = it.clone();
        if let SrcU4::Subq(sq) = &it.u4 {
            let mut q = sq.clone();
            q.select = select_dup(&sq.select, reduce);
            ni.u4 = SrcU4::Subq(q);
        }
        if let SrcU1::FuncArg(Some(a)) = &it.u1 {
            ni.u1 = SrcU1::FuncArg(Some(list_dup_flags(a, reduce)));
        }
        if let OnOrUsing::On(e) = &it.u3 {
            ni.u3 = OnOrUsing::On(Box::new(dup_node(e, reduce, false)));
        }
        if it.fg.is_cte {
            if let Some(u) = &it.cte_use {
                u.lock().n_use += 1;
            }
        }
        n.a.push(ni);
    }
    n
}

/// `sqlite3WithDup`
pub fn with_dup(w: &With) -> Box<With> {
    Box::new(With {
        a: w.a
            .iter()
            .map(|c| Cte {
                z_name: c.z_name.clone(),
                cols: c.cols.as_deref().map(list_dup),
                select: c.select.as_deref().map(|s| select_dup(s, false)),
                z_cte_err: None,
                e_m10d: c.e_m10d,
                p_use: Shared::default(),
            })
            .collect(),
        b_view: false,
        has_outer: false,
    })
}

/// `sqlite3SelectDup`
pub fn select_dup(s: &Select, reduce: bool) -> Box<Select> {
    let mut n = Box::new(Select {
        op: s.op,
        n_select_row: s.n_select_row,
        sel_flags: s.sel_flags,
        i_limit: 0,
        i_offset: 0,
        sel_id: s.sel_id,
        e_list: s.e_list.as_deref().map(|l| list_dup_flags(l, reduce)),
        src: s.src.as_deref().map(|x| src_list_dup(x, reduce)),
        where_: expr_dup_flags(s.where_.as_deref(), reduce),
        group_by: s.group_by.as_deref().map(|l| list_dup_flags(l, reduce)),
        having: expr_dup_flags(s.having.as_deref(), reduce),
        order_by: s.order_by.as_deref().map(|l| list_dup_flags(l, reduce)),
        prior: s.prior.as_deref().map(|p| select_dup(p, reduce)),
        limit: expr_dup_flags(s.limit.as_deref(), reduce),
        with: s.with.as_deref().map(with_dup),
        win: Vec::new(),
        win_defn: window_list_dup(s.win_defn.as_deref()),
    });
    if !s.win.is_empty() {
        super::exprinfo::gather_select_windows(&mut n);
    }
    n
}

/// `sqlite3ExprForVectorField`: field `i_field` of the `n_field`-column
/// vector `v`.  For a sub-select the result refers to it (C shares the one
/// node between the fields; here each field holds a copy).
pub fn for_vector_field(p: &mut Parse, v: &Expr, i_field: usize, n_field: usize) -> Box<Expr> {
    if v.op == tk::SELECT {
        let mut r = p_expr(p, tk::SELECT_COLUMN, None, None);
        r.flags |= ep::FULL_SIZE;
        r.i_table = n_field as i32;
        r.i_column = i_field as i16;
        r.left = Some(Box::new(v.clone()));
        r
    } else if v.op == tk::VECTOR {
        let f = v.list().expect("a vector").a[i_field]
            .expr
            .as_deref()
            .expect("a field");
        expr_dup(f)
    } else {
        expr_dup(v)
    }
}

/// `sqlite3ExprListAppendVector`: `(a, b) = expr` in an UPDATE's SET.
pub fn list_append_vector(
    p: &mut Parse,
    mut list: Option<Box<ExprList>>,
    columns: IdList,
    e: PExpr,
) -> Option<Box<ExprList>> {
    let i_first = list.as_ref().map_or(0, |l| l.a.len());
    let Some(mut e) = e else { return list };
    let n_id = columns.a.len();
    if e.op != tk::SELECT {
        let n = vector_size(&e);
        if n_id != n {
            p.error_msg(format!("{n_id} columns assigned {n} values"));
            if p.in_rename_object() {
                super::rename::expr_unmap(p, Some(&mut e));
            }
            return list;
        }
    }
    for (i, name) in columns.a.into_iter().enumerate() {
        let sub = if e.op == tk::VECTOR && p.in_rename_object() {
            // (A vector UPDATE in a trigger: the field itself, tokens and
            // all.)
            match &mut e.x {
                ExprX::List(l) => l.a[i]
                    .expr
                    .take()
                    .unwrap_or_else(|| Box::new(Expr::new(tk::NULL))),
                _ => for_vector_field(p, &e, i, n_id),
            }
        } else {
            for_vector_field(p, &e, i, n_id)
        };
        let mut l = list_append(list, Some(sub));
        l.a.last_mut().expect("appended").z_ename = name;
        list = Some(l);
    }
    if e.op == tk::SELECT {
        if let Some(l) = &mut list {
            let first = l.a[i_first].expr.as_mut().expect("a field");
            // The first field owns the sub-select (C: pRight == pLeft).
            first.right = Some(e);
            first.i_table = n_id as i32;
            return list;
        }
    }
    if p.in_rename_object() {
        super::rename::expr_unmap(p, Some(&mut e));
    }
    list
}

/// `sqlite3ExprListSetSortOrder`
pub fn set_sort_order(l: Option<&mut ExprList>, sort_order: i32, nulls: i32) {
    let Some(l) = l else { return };
    let item = l.a.last_mut().expect("an item");
    let order = if sort_order == so::UNDEFINED {
        so::ASC
    } else {
        sort_order
    };
    item.sort_flags = order as u8;
    if nulls != so::UNDEFINED {
        item.b_nulls = true;
        if order != nulls {
            item.sort_flags |= so::KEYINFO_ORDER_BIGNULL;
        }
    }
}

/// `sqlite3ExprListSetName`
pub fn set_name(p: &mut Parse, l: Option<&mut ExprList>, name: &Token, dequote_it: bool) {
    let Some(l) = l else { return };
    let item = l.a.last_mut().expect("an item");
    let t = p.text(name);
    item.z_ename = Some(if dequote_it {
        dequote(t).unwrap_or_else(|| t.to_vec())
    } else {
        t.to_vec()
    });
    if dequote_it && p.in_rename_object() {
        let k = super::rename::key_opt_name(&item.z_ename);
        p.rename_token_map(k, name);
    }
}

/// `sqlite3DbSpanDup`: the text from `start` to `end`, without the space
/// around it.
pub fn span_dup(sql: &[u8], start: usize, end: usize) -> Vec<u8> {
    let mut s = start;
    while s < sql.len() && is_space(sql[s]) {
        s += 1;
    }
    let mut e = end.max(s);
    while e > s && is_space(sql[e - 1]) {
        e -= 1;
    }
    sql[s..e].to_vec()
}

/// `sqlite3ExprListSetSpan`
pub fn set_span(p: &Parse, l: Option<&mut ExprList>, start: usize, end: usize) {
    let Some(l) = l else { return };
    let item = l.a.last_mut().expect("an item");
    if item.z_ename.is_none() {
        item.z_ename = Some(span_dup(&p.sql, start, end));
        item.e_ename = ename::SPAN;
    }
}

/// `sqlite3ExprListCheckLength`
pub fn check_length(p: &mut Parse, l: Option<&ExprList>, object: &str) {
    let mx = p.limit(limit::COLUMN);
    if l.is_some_and(|l| l.a.len() as i32 > mx) {
        p.error_msg(format!("too many columns in {object}"));
    }
}

/// `sqlite3ExprAddCollateToken`
pub fn add_collate_token(p: &mut Parse, e: Box<Expr>, name: &Token, dequote_it: bool) -> Box<Expr> {
    if name.n > 0 && p.n_err == 0 {
        let mut n = expr_alloc(tk::COLLATE, Some(p.text(name)), dequote_it);
        n.flags |= ep::COLLATE | ep::SKIP;
        n.n_height = e.n_height + 1;
        n.left = Some(e);
        check_height(p, n.n_height);
        n
    } else {
        e
    }
}

/// `sqlite3IsTrueOrFalse`
pub fn is_true_or_false(z: &[u8]) -> u32 {
    if str_icmp(z, b"true") == 0 {
        ep::IS_TRUE
    } else if str_icmp(z, b"false") == 0 {
        ep::IS_FALSE
    } else {
        0
    }
}

/// `sqlite3ExprIdToTrueFalse`: turn the identifier TRUE or FALSE into the
/// boolean.
pub fn id_to_true_false(e: &mut Expr) -> bool {
    if !e.has(ep::QUOTED | ep::INT_VALUE) {
        let v = is_true_or_false(e.token.as_deref().unwrap_or_default());
        if v != 0 {
            e.op = tk::TRUEFALSE;
            e.flags |= v;
            return true;
        }
    }
    false
}

/// `sqlite3ExprSkipCollateAndLikely`
pub fn skip_collate_and_likely(mut e: &Expr) -> &Expr {
    while e.has(ep::SKIP | ep::UNLIKELY) {
        if e.has(ep::UNLIKELY) {
            match e.list().and_then(|l| l.a[0].expr.as_deref()) {
                Some(x) => e = x,
                None => break,
            }
        } else if e.op == tk::COLLATE {
            match e.left.as_deref() {
                Some(x) => e = x,
                None => break,
            }
        } else {
            break;
        }
    }
    e
}

/// [`skip_collate_and_likely`], for changing the node.
pub fn skip_collate_and_likely_mut(e: &mut Expr) -> &mut Expr {
    let into_list = e.has(ep::UNLIKELY)
        && matches!(&e.x, ExprX::List(l) if l.a.first().is_some_and(|it| it.expr.is_some()));
    let into_left =
        !e.has(ep::UNLIKELY) && e.has(ep::SKIP) && e.op == tk::COLLATE && e.left.is_some();
    if into_list {
        let ExprX::List(l) = &mut e.x else {
            unreachable!()
        };
        return skip_collate_and_likely_mut(l.a[0].expr.as_deref_mut().expect("an argument"));
    }
    if into_left {
        return skip_collate_and_likely_mut(e.left.as_deref_mut().expect("a COLLATE operand"));
    }
    e
}

/// `sqlite3ExprTruthValue`: whether a TRUE/FALSE node is TRUE.
pub fn truth_value(e: &Expr) -> bool {
    let e = skip_collate_and_likely(e);
    e.token.as_ref().is_some_and(|t| t.len() == 4)
}

/// `sqlite3PExprAddSelect`
pub fn add_select(p: &mut Parse, e: &mut Expr, s: Box<Select>) {
    e.x = ExprX::Select(s);
    e.flags |= ep::X_IS_SELECT | ep::SUBQUERY;
    set_height_and_flags(p, e);
}

/// `sqlite3DequoteNumber`: a number with digit separators (`1_000`) made
/// into an INTEGER or FLOAT.
pub fn dequote_number(p: &mut Parse, e: &mut Expr) {
    let input = e.token.clone().unwrap_or_default();
    let hex = input.len() > 1 && input[0] == b'0' && (input[1] == b'x' || input[1] == b'X');
    let at = |i: isize| -> u8 {
        if i < 0 {
            0
        } else {
            input.get(i as usize).copied().unwrap_or(0)
        }
    };
    let mut out = Vec::with_capacity(input.len());
    e.op = tk::INTEGER;
    for (i, &c) in input.iter().enumerate() {
        if c != b'_' {
            out.push(c);
            if c == b'e' || c == b'E' || c == b'.' {
                e.op = tk::FLOAT;
            }
        } else {
            let (prev, next) = (at(i as isize - 1), at(i as isize + 1));
            if (!hex && (!is_digit(prev) || !is_digit(next)))
                || (hex && (!is_xdigit(prev) || !is_xdigit(next)))
            {
                p.error_msg(format!(
                    "unrecognized token: \"{}\"",
                    bstr(e.token.as_deref().unwrap_or_default())
                ));
            }
        }
    }
    e.token = Some(out);
    if hex {
        e.op = tk::INTEGER;
    }
    if e.op == tk::INTEGER {
        if let Some(v) = get_int32(e.token.as_deref().unwrap_or_default()) {
            e.i_value = v;
            e.token = None;
            e.flags |= ep::INT_VALUE;
        }
    }
}

/// `sqlite3ExprAssignVarNumber`: number the parameter `e` (`?`, `?NNN`,
/// `:name`, `@name`, `$name`).
pub fn assign_var_number(p: &mut Parse, e: &mut Expr, n: usize) {
    let z = e.token.clone().unwrap_or_default();
    let max = p.limit(limit::VARIABLE_NUMBER);
    let x: i32;
    if z.len() <= 1 {
        p.n_var += 1;
        x = p.n_var;
    } else {
        let mut do_add = false;
        let name = &z[..n.min(z.len())];
        if z[0] == b'?' {
            let digits = &name[1..];
            let v: Option<i64> = if n == 2 {
                Some(i64::from(z[1]) - i64::from(b'0'))
            } else {
                let (v, st) = crate::util::num::atoi64(digits, crate::utf::Encoding::Utf8);
                (st == crate::util::num::AtoiStatus::Ok).then_some(v)
            };
            match v {
                Some(i) if i >= 1 && i <= i64::from(max) => {
                    x = i as i32;
                }
                _ => {
                    p.error_msg(format!("variable number must be between ?1 and ?{max}"));
                    return;
                }
            }
            if x > p.n_var {
                p.n_var = x;
                do_add = true;
            } else if let Some(has) = p.vnbmc_has(x) {
                do_add = !has;
            } else if p.v_list.num_to_name(x).is_none() {
                do_add = true;
            }
        } else {
            let found = p.v_list.name_to_num(name);
            if found == 0 {
                p.n_var += 1;
                x = p.n_var;
                do_add = true;
            } else {
                x = found;
            }
        }
        if do_add {
            p.v_list.add(name, x);
            p.vnbmc_set(x);
        }
    }
    e.i_column = x as i16;
    if x > max {
        p.error_msg("too many SQL variables");
    }
}

/// `tokenExpr` (`parse.y`): a leaf for a single token.
pub fn token_expr(p: &mut Parse, op: u8, t: &Token) -> Box<Expr> {
    let mut e = Expr::new(op);
    e.flags = ep::LEAF;
    e.i_agg = 0; // (C leaves it unset; it is never read)
    e.token = Some(p.text(t).to_vec());
    e.w = t.z.unwrap_or(0) as i32;
    if p.text(t).first().is_some_and(|&c| is_quote(c)) {
        dequote_expr(&mut e);
    }
    e.n_height = 1;
    let e = Box::new(e);
    if p.in_rename_object() {
        p.rename_token_map(super::rename::key_expr(&e), t);
    }
    e
}

/// `sqlite3PExprIsNull` (`parse.y`): `x ISNULL` or `x NOTNULL`, folded to a
/// constant when `x` is a literal.
pub fn p_expr_is_null(p: &mut Parse, op: u8, left: Box<Expr>) -> Box<Expr> {
    let mut x = &*left;
    while x.op == tk::UPLUS || x.op == tk::UMINUS {
        x = x.left.as_deref().expect("an operand");
    }
    match x.op {
        tk::INTEGER | tk::STRING | tk::FLOAT | tk::BLOB => expr_int32(i32::from(op == tk::NOTNULL)),
        _ => p_expr(p, op, Some(left), None),
    }
}

/// `sqlite3PExprIs` (`parse.y`): `x IS y` or `x IS NOT y`.
pub fn p_expr_is(p: &mut Parse, op: u8, left: Box<Expr>, right: Box<Expr>) -> Box<Expr> {
    if right.op == tk::NULL {
        return p_expr_is_null(
            p,
            if op == tk::IS {
                tk::ISNULL
            } else {
                tk::NOTNULL
            },
            left,
        );
    }
    p_expr(p, op, Some(left), Some(right))
}

/// `SQLITE_FUNC_*` flags of [`super::builtins::Builtin::flags`].
pub mod func {
    #![allow(missing_docs)]
    pub const ENCMASK: u32 = 0x0003;
    pub const LIKE: u32 = 0x0004;
    pub const CASE: u32 = 0x0008;
    pub const UNLIKELY: u32 = 0x0400;
    pub const CONSTANT: u32 = 0x0800;
    pub const MINMAX: u32 = 0x1000;
    pub const SLOCHNG: u32 = 0x2000;
    pub const WINDOW: u32 = 0x0001_0000;
    pub const INTERNAL: u32 = 0x0004_0000;
    pub const DIRECT: u32 = 0x0008_0000;
    /// `SQLITE_SUBTYPE`
    pub const SUBTYPE: u32 = 0x0010_0000;
    pub const UNSAFE: u32 = 0x0020_0000;
    pub const INLINE: u32 = 0x0040_0000;
    pub const BUILTIN: u32 = 0x0080_0000;
    pub const ANYORDER: u32 = 0x0800_0000;
}

/// `exprIsConst`: the constant-expression walker, with C's `eCode`.
struct ConstWalker<'p, 'a> {
    p: Option<&'p Parse<'a>>,
    code: i32,
    /// `u.iCur` (with code 3)
    i_cur: i32,
    /// `exprSelectWalkTableConstant` instead of `sqlite3SelectWalkFail`.
    allow_subq: bool,
}

impl Walker for ConstWalker<'_, '_> {
    /// `exprNodeIsConstant`
    fn expr(&mut self, e: &mut Expr) -> Wrc {
        if self.code == 2 && e.has(ep::OUTER_ON) {
            self.code = 0;
            return Wrc::Abort;
        }
        let abort = |w: &mut Self| {
            w.code = 0;
            Wrc::Abort
        };
        match e.op {
            tk::FUNCTION => {
                if e.has(ep::WIN_FUNC) {
                    abort(self)
                } else if self.code == 4 || self.code == 5 {
                    // Functions in a CREATE statement are constant (they
                    // run when the row is written).
                    if self.code == 5 {
                        e.flags |= ep::FROM_DDL;
                    }
                    Wrc::Continue
                } else if e.has(ep::CONST_FUNC) {
                    Wrc::Continue
                } else if let Some(p) = self.p {
                    self.constant_function(p, e)
                } else {
                    abort(self)
                }
            }
            tk::ID | tk::COLUMN | tk::AGG_FUNCTION | tk::AGG_COLUMN => {
                if e.op == tk::ID && id_to_true_false(e) {
                    return Wrc::Prune;
                }
                if e.has(ep::FIXED_COL) && self.code != 2 {
                    return Wrc::Continue;
                }
                if self.code == 3 && e.i_table == self.i_cur {
                    return Wrc::Continue;
                }
                abort(self)
            }
            tk::IF_NULL_ROW | tk::REGISTER | tk::DOT | tk::RAISE => abort(self),
            tk::IS | tk::ISNOT if self.code == 6 => abort(self),
            tk::VARIABLE => {
                if self.code == 5 {
                    // A parameter in a CREATE statement from an old schema
                    // is NULL.
                    e.op = tk::NULL;
                    Wrc::Continue
                } else if self.code == 4 {
                    abort(self)
                } else {
                    Wrc::Continue
                }
            }
            _ => Wrc::Continue,
        }
    }

    /// `sqlite3SelectWalkFail`: a subquery is never constant.
    fn select(&mut self, s: &mut Select) -> Option<Wrc> {
        if self.allow_subq && s.sel_flags & super::ast::sf::CORRELATED == 0 {
            return Some(Wrc::Prune);
        }
        self.code = 0;
        Some(Wrc::Abort)
    }
}

impl ConstWalker<'_, '_> {
    /// `exprNodeIsConstantFunction`: a function is constant if its
    /// arguments are and it is a deterministic (or slowly changing) scalar.
    fn constant_function(&mut self, p: &Parse, e: &mut Expr) -> Wrc {
        let mut n = 0;
        if let ExprX::List(l) = &mut e.x {
            n = l.a.len();
            walk_expr_list(self, Some(l));
            if self.code == 0 {
                return Wrc::Abort;
            }
        }
        let name = e.token.as_deref().unwrap_or_default();
        match find_function(p.db, name, n as i32, p.db.enc as u8) {
            Some(f) if !f.is_agg && f.flags & (func::CONSTANT | func::SLOCHNG) != 0 => Wrc::Prune,
            _ => {
                self.code = 0;
                Wrc::Abort
            }
        }
    }
}

/// `exprIsConst`
fn expr_is_const(p: Option<&Parse>, e: &mut Expr, code: i32) -> bool {
    let mut w = ConstWalker {
        p,
        code,
        i_cur: 0,
        allow_subq: false,
    };
    walk_expr_nn(&mut w, e);
    w.code != 0
}

/// `sqlite3ExprIsTableConstant`: whether `e` is constant but for the
/// columns of cursor `i_cur`.
pub fn is_table_constant(e: &mut Expr, i_cur: i32, allow_subq: bool) -> bool {
    let mut w = ConstWalker {
        p: None,
        code: 3,
        i_cur,
        allow_subq,
    };
    walk_expr_nn(&mut w, e);
    w.code != 0
}

/// `exprIsConst` with C's `initFlag`.
pub fn expr_is_const_code(p: Option<&Parse>, e: &mut Expr, code: i32) -> bool {
    expr_is_const(p, e, code)
}

/// `sqlite3ExprIsConstant`: whether `e` is constant (no columns,
/// subqueries, non-deterministic or unknown functions, ...).  Without a
/// parse context, every function counts as non-constant.  As in C, an
/// identifier TRUE or FALSE becomes the boolean on the way.
pub fn is_constant(p: Option<&Parse>, e: &mut Expr) -> bool {
    expr_is_const(p, e, 1)
}

/// `sqlite3ExprIsConstantOrFunction`: like [`is_constant`], but any
/// function counts as constant (a column DEFAULT).  With `is_init` (the
/// schema of a database other than TEMP is being read), a parameter
/// becomes NULL and functions are marked `EP_FromDDL`; otherwise a
/// parameter is not constant.
pub fn is_constant_or_function(e: &mut Expr, is_init: bool) -> bool {
    expr_is_const(None, e, 4 + i32::from(is_init))
}

/// What the code generator knows of a function (`FuncDef`): a built-in
/// one, or one the application defined on the connection (`user`).
#[derive(Debug, Clone)]
pub struct FuncMeta {
    /// `zName` (lower case for the built-in ones)
    pub name: std::borrow::Cow<'static, str>,
    /// `nArg`
    pub n_arg: i16,
    /// `funcFlags`
    pub flags: u32,
    /// `xSFunc!=0`
    pub has_func: bool,
    /// `xFinalize!=0`: an aggregate.
    pub is_agg: bool,
    /// `xValue!=0`: usable as a window function.
    pub has_value: bool,
    /// The application's definition.
    pub user: Option<std::sync::Arc<crate::vdbe::program::FuncDef>>,
}

impl FuncMeta {
    fn of_builtin(b: &'static super::builtins::Builtin) -> FuncMeta {
        FuncMeta {
            name: std::borrow::Cow::Borrowed(b.name),
            n_arg: b.n_arg,
            flags: b.flags,
            has_func: b.has_func,
            is_agg: b.is_agg,
            has_value: b.has_value,
            user: None,
        }
    }

    fn of_user(u: &crate::connection::UserFunc) -> FuncMeta {
        let d = &u.def;
        let is_agg = matches!(d.imp, crate::vdbe::func::FuncImpl::Aggregate(_));
        FuncMeta {
            name: std::borrow::Cow::Owned(d.name.clone()),
            n_arg: d.n_arg,
            flags: d.func_flags,
            has_func: !matches!(d.imp, crate::vdbe::func::FuncImpl::None),
            is_agg,
            has_value: is_agg && u.has_value,
            user: Some(d.clone()),
        }
    }
}

/// `sqlite3FindFunction` (without creating): the function `name` that best
/// takes `n_arg` arguments (-2: any number) in encoding `enc`, among the
/// connection's own functions and then, if none is found or
/// `DBFLAG_PreferBuiltin` is set, the built-in ones.
pub fn find_function(
    db: &crate::connection::Connection,
    name: &[u8],
    n_arg: i32,
    enc: u8,
) -> Option<FuncMeta> {
    let mut best: Option<FuncMeta> = None;
    let mut best_score = 0;
    for u in &db.funcs {
        if str_icmp(u.def.name.as_bytes(), name) != 0 {
            continue;
        }
        let m = FuncMeta::of_user(u);
        let score = match_quality(m.n_arg, m.flags, m.has_func, n_arg, enc);
        if score > best_score {
            best = Some(m);
            best_score = score;
        }
    }
    if best.is_none() || db.m_db_flags & crate::connection::DBFLAG_PREFER_BUILTIN != 0 {
        best_score = 0;
        for f in super::builtins::BUILTINS {
            if str_icmp(f.name.as_bytes(), name) != 0 {
                continue;
            }
            let score = match_quality(f.n_arg, f.flags, f.has_func, n_arg, enc);
            if score > best_score {
                best = Some(FuncMeta::of_builtin(f));
                best_score = score;
            }
        }
    }
    best.filter(|f| f.has_func)
}

/// `matchQuality`
fn match_quality(f_n_arg: i16, f_flags: u32, has_func: bool, n_arg: i32, enc: u8) -> i32 {
    let fa = i32::from(f_n_arg);
    let fenc = (f_flags & func::ENCMASK) as u8;
    if fa != n_arg {
        if n_arg == -2 {
            return if has_func { 6 } else { 0 };
        }
        if fa >= 0 {
            return 0;
        }
        if fa < -2 && n_arg < -2 - fa {
            return 0;
        }
    }
    let mut m = if fa == n_arg { 4 } else { 1 };
    if enc == fenc {
        m += 2;
    } else if enc & fenc & 2 != 0 {
        m += 1;
    }
    m
}
