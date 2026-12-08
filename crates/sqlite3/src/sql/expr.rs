//! Building expression trees (the constructors of `expr.c`, and the
//! helpers `parse.y` keeps for itself).

use crate::connection::limit;
use crate::util::ctype::{is_digit, is_quote, is_space, is_xdigit};
use crate::util::num::get_int32;
use crate::util::strings::{dequote, str_icmp};

use super::ast::*;
use super::parse::Parse;
use super::tk;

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
            if f & (ep::OUTER_ON | ep::INNER_ON | ep::IS_FALSE | ep::HAS_FUNC) == ep::IS_FALSE {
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
            p.error_msg(format!(
                "too many arguments on function {}",
                String::from_utf8_lossy(text)
            ));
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
    let name = String::from_utf8_lossy(e.token.as_deref().unwrap_or_default()).into_owned();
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
    let mut n = Box::new(e.clone());
    fix_dup(&mut n);
    n
}

fn fix_dup(e: &mut Expr) {
    e.flags &= !(ep::REDUCED | ep::TOKEN_ONLY | ep::STATIC);
    e.vva_flags = 0;
    if e.flags & (ep::TOKEN_ONLY | ep::LEAF) != 0 {
        return;
    }
    if let Some(l) = &mut e.left {
        if e.op != tk::SELECT_COLUMN {
            fix_dup(l);
        }
    }
    if let Some(r) = &mut e.right {
        fix_dup(r);
    }
    if let ExprX::List(l) = &mut e.x {
        for it in &mut l.a {
            if let Some(x) = &mut it.expr {
                fix_dup(x);
            }
        }
    }
    if let ExprY::Win(w) = &mut e.y {
        for x in [&mut w.filter, &mut w.start, &mut w.end]
            .into_iter()
            .flatten()
        {
            fix_dup(x);
        }
        w.next_win = None;
    }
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
    let Some(e) = e else { return list };
    let n_id = columns.a.len();
    if e.op != tk::SELECT {
        let n = vector_size(&e);
        if n_id != n {
            p.error_msg(format!("{n_id} columns assigned {n} values"));
            return list;
        }
    }
    for (i, name) in columns.a.into_iter().enumerate() {
        let sub = for_vector_field(p, &e, i, n_id);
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
        }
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
pub fn set_name(p: &Parse, l: Option<&mut ExprList>, name: &Token, dequote_it: bool) {
    let Some(l) = l else { return };
    let item = l.a.last_mut().expect("an item");
    let t = p.text(name);
    item.z_ename = Some(if dequote_it {
        dequote(t).unwrap_or_else(|| t.to_vec())
    } else {
        t.to_vec()
    });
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
        item.z_ename = Some(span_dup(p.sql, start, end));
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
                    String::from_utf8_lossy(e.token.as_deref().unwrap_or_default())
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
pub fn token_expr(p: &Parse, op: u8, t: &Token) -> Box<Expr> {
    let mut e = Expr::new(op);
    e.flags = ep::LEAF;
    e.i_agg = 0; // (C leaves it unset; it is never read)
    e.token = Some(p.text(t).to_vec());
    e.w = t.z.unwrap_or(0) as i32;
    if p.text(t).first().is_some_and(|&c| is_quote(c)) {
        dequote_expr(&mut e);
    }
    e.n_height = 1;
    Box::new(e)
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

/// `sqlite3ExprListDup` with no flags.
pub fn list_dup(l: &ExprList) -> Box<ExprList> {
    let mut n = Box::new(l.clone());
    for it in &mut n.a {
        if let Some(e) = &mut it.expr {
            fix_dup(e);
        }
    }
    n
}

/// What the constant-expression walker does next (`WRC_*`).
#[derive(PartialEq, Eq)]
enum Wrc {
    Continue,
    Prune,
    Abort,
}

/// `sqlite3ExprIsConstant`: whether `e` is constant (no columns,
/// subqueries, non-deterministic or unknown functions, ...).  Without a
/// parse context, every function counts as non-constant.  As in C, an
/// identifier TRUE or FALSE becomes the boolean on the way.
pub fn is_constant(p: Option<&Parse>, e: &mut Expr) -> bool {
    walk_const(p, e) != Wrc::Abort
}

/// `sqlite3WalkExpr` with `exprNodeIsConstant` (`eCode` 1).
fn walk_const(p: Option<&Parse>, mut e: &mut Expr) -> Wrc {
    loop {
        match node_is_constant(p, e) {
            Wrc::Abort => return Wrc::Abort,
            Wrc::Prune => return Wrc::Continue,
            Wrc::Continue => {}
        }
        if e.has(ep::TOKEN_ONLY | ep::LEAF) {
            return Wrc::Continue;
        }
        if let Some(l) = &mut e.left {
            if walk_const(p, l) == Wrc::Abort {
                return Wrc::Abort;
            }
        }
        if e.right.is_some() {
            e = e.right.as_deref_mut().expect("a right operand");
            continue;
        }
        match &mut e.x {
            // sqlite3SelectWalkFail: a subquery is never constant.
            ExprX::Select(_) => return Wrc::Abort,
            ExprX::List(l) => {
                if walk_const_list(p, l) == Wrc::Abort {
                    return Wrc::Abort;
                }
            }
            ExprX::None => {}
        }
        if e.has(ep::WIN_FUNC) {
            if let ExprY::Win(w) = &mut e.y {
                for l in [&mut w.order_by, &mut w.partition].into_iter().flatten() {
                    if walk_const_list(p, l) == Wrc::Abort {
                        return Wrc::Abort;
                    }
                }
                for x in [&mut w.filter, &mut w.start, &mut w.end]
                    .into_iter()
                    .flatten()
                {
                    if walk_const(p, x) == Wrc::Abort {
                        return Wrc::Abort;
                    }
                }
            }
        }
        return Wrc::Continue;
    }
}

fn walk_const_list(p: Option<&Parse>, l: &mut ExprList) -> Wrc {
    for it in &mut l.a {
        if let Some(x) = &mut it.expr {
            if walk_const(p, x) == Wrc::Abort {
                return Wrc::Abort;
            }
        }
    }
    Wrc::Continue
}

/// `exprNodeIsConstant` (`eCode` 1).
fn node_is_constant(p: Option<&Parse>, e: &mut Expr) -> Wrc {
    if e.op == tk::ID && id_to_true_false(e) {
        return Wrc::Prune;
    }
    match e.op {
        tk::FUNCTION => {
            if e.has(ep::WIN_FUNC) {
                Wrc::Abort
            } else if e.has(ep::CONST_FUNC) {
                Wrc::Continue
            } else if let Some(p) = p {
                node_is_constant_function(p, e)
            } else {
                Wrc::Abort
            }
        }
        tk::ID | tk::COLUMN | tk::AGG_FUNCTION | tk::AGG_COLUMN => {
            if e.has(ep::FIXED_COL) {
                Wrc::Continue
            } else {
                Wrc::Abort
            }
        }
        tk::IF_NULL_ROW | tk::REGISTER | tk::DOT | tk::RAISE => Wrc::Abort,
        _ => Wrc::Continue,
    }
}

/// `exprNodeIsConstantFunction`: a function is constant if its arguments
/// are and it is a deterministic (or slowly changing) scalar.
fn node_is_constant_function(p: &Parse, e: &mut Expr) -> Wrc {
    let mut n = 0;
    if let ExprX::List(l) = &mut e.x {
        n = l.a.len();
        if walk_const_list(Some(p), l) == Wrc::Abort {
            return Wrc::Abort;
        }
    }
    let name = e.token.as_deref().unwrap_or_default();
    match find_builtin(name, n as i32, p.db.enc as u8) {
        Some(f) if f.has_func && f.constant => Wrc::Prune,
        _ => Wrc::Abort,
    }
}

/// `sqlite3FindFunction` (without creating), over the built-in functions
/// only: the best match for `name` with `n_arg` arguments, if it has an
/// `xSFunc`.
pub fn find_builtin(name: &[u8], n_arg: i32, enc: u8) -> Option<&'static super::builtins::Builtin> {
    let mut best = None;
    let mut best_score = 0;
    for f in super::builtins::BUILTINS {
        if str_icmp(f.name.as_bytes(), name) != 0 {
            continue;
        }
        let score = match_quality(f, n_arg, enc);
        if score > best_score {
            best = Some(f);
            best_score = score;
        }
    }
    best.filter(|f| f.has_func)
}

/// `matchQuality`
fn match_quality(f: &super::builtins::Builtin, n_arg: i32, enc: u8) -> i32 {
    let fa = i32::from(f.n_arg);
    if fa != n_arg {
        if n_arg == -2 {
            return if f.has_func { 6 } else { 0 };
        }
        if fa >= 0 {
            return 0;
        }
        if fa < -2 && n_arg < -2 - fa {
            return 0;
        }
    }
    let mut m = if fa == n_arg { 4 } else { 1 };
    if enc == f.enc {
        m += 2;
    } else if enc & f.enc & 2 != 0 {
        m += 1;
    }
    m
}
