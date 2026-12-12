//! Building SELECT, FROM, WITH and ON CONFLICT trees: the constructors of
//! `select.c`, `build.c`, `upsert.c` and `insert.c` that the grammar
//! actions call, and the helpers `parse.y` keeps for itself.

use crate::connection::limit;
use crate::util::bstr::bstr;
use crate::util::strings::{dequote, eq_ignore_case, str_icmp};

use super::ast::*;
use super::expr::{expr, list_append, set_name, PExpr};
use super::parse::Parse;
use super::tk;

/// `SQLITE_MAX_SRCLIST`: the most terms a FROM clause may have.
pub const MAX_SRCLIST: usize = 200;

/// `sqlite3SelectNew`: a SELECT (`SELECT *` when `e_list` is `None`).
#[allow(clippy::too_many_arguments)]
pub fn select_new(
    p: &mut Parse,
    e_list: Option<Box<ExprList>>,
    src: Option<Box<SrcList>>,
    where_: PExpr,
    group_by: Option<Box<ExprList>>,
    having: PExpr,
    order_by: Option<Box<ExprList>>,
    sel_flags: u32,
    limit: PExpr,
) -> Box<Select> {
    let e_list = e_list.unwrap_or_else(|| list_append(None, Some(expr(tk::ASTERISK, None))));
    p.n_select += 1;
    Box::new(Select {
        op: tk::SELECT,
        n_select_row: 0,
        sel_flags,
        i_limit: 0,
        i_offset: 0,
        sel_id: p.n_select,
        e_list: Some(e_list),
        // (An empty FROM clause has no slots: C's zeroed SrcList.)
        src: Some(src.unwrap_or_default()),
        where_,
        group_by,
        having,
        order_by,
        prior: None,
        limit,
        with: None,
        win: Vec::new(),
        win_defn: None,
    })
}

/// `sqlite3SelectOpName`: the name of a compound operator.
pub fn select_op_name(op: u8) -> &'static str {
    match op {
        tk::ALL => "UNION ALL",
        tk::INTERSECT => "INTERSECT",
        tk::EXCEPT => "EXCEPT",
        _ => "UNION",
    }
}

/// `sqlite3NameFromToken`: the token's text, dequoted (`None` for no token,
/// or one without text).
pub fn name_from_token(p: &Parse, t: Option<&Token>) -> Option<Vec<u8>> {
    let t = t?;
    t.z?;
    let z = p.text(t);
    Some(dequote(z).unwrap_or_else(|| z.to_vec()))
}

fn new_src_item() -> SrcItem {
    SrcItem {
        i_cursor: -1,
        ..Default::default()
    }
}

/// `sqlite3SrcListEnlarge`: make room for `n_extra` new items at `i_start`.
/// False (with an error) if the FROM clause would be too long.
pub fn src_list_enlarge(p: &mut Parse, s: &mut SrcList, n_extra: usize, i_start: usize) -> bool {
    let n = s.a.len();
    if (n + n_extra) as u64 > u64::from(s.n_alloc) {
        if n + n_extra >= MAX_SRCLIST {
            p.error_msg(format!("too many FROM clause terms, max: {MAX_SRCLIST}"));
            return false;
        }
        s.n_alloc = (2 * n + n_extra).min(MAX_SRCLIST) as u32;
    }
    for i in 0..n_extra {
        s.a.insert(i_start + i, new_src_item());
    }
    true
}

/// `sqlite3SrcListAppend`: add the table `table` (of schema `database`) to
/// `list`, or start a list.  `None` if the list would be too long.
pub fn src_list_append(
    p: &mut Parse,
    list: Option<Box<SrcList>>,
    table: Option<&Token>,
    database: Option<&Token>,
) -> Option<Box<SrcList>> {
    let mut list = match list {
        None => Box::new(SrcList {
            a: vec![new_src_item()],
            n_alloc: 1,
        }),
        Some(mut l) => {
            let n = l.a.len();
            if !src_list_enlarge(p, &mut l, 1, n) {
                return None;
            }
            l
        }
    };
    let database = database.filter(|d| d.z.is_some());
    let (name, db) = match database {
        Some(d) => (name_from_token(p, Some(d)), name_from_token(p, table)),
        None => (name_from_token(p, table), None),
    };
    let item = list.a.last_mut().expect("an item");
    item.z_name = name;
    item.u4 = db.map_or(SrcU4::None, SrcU4::Database);
    Some(list)
}

/// `sqlite3SrcItemAttachSubquery`: make `sel` the item's subquery.
pub fn attach_subquery(item: &mut SrcItem, sel: Box<Select>) {
    item.fg.fixed_schema = false;
    item.u4 = SrcU4::Subq(Box::new(Subquery {
        select: sel,
        addr_fill_sub: 0,
        reg_return: 0,
        reg_result: 0,
    }));
    item.fg.is_subquery = true;
}

/// `sqlite3SrcListAppendFromTerm`: add a term (a table, or a subquery,
/// with its alias and ON or USING clause) to a FROM clause.
pub fn append_from_term(
    p: &mut Parse,
    list: Option<Box<SrcList>>,
    table: Option<&Token>,
    database: Option<&Token>,
    alias: &Token,
    subquery: Option<Box<Select>>,
    on_using: OnOrUsing,
) -> Option<Box<SrcList>> {
    if list.is_none() && on_using != OnOrUsing::None {
        let what = if matches!(on_using, OnOrUsing::On(_)) {
            "ON"
        } else {
            "USING"
        };
        p.error_msg(format!("a JOIN clause is required before {what}"));
        return None;
    }
    let mut list = src_list_append(p, list, table, database)?;
    if p.in_rename_object() {
        let item = list.a.last().expect("an item");
        if item.z_name.is_some() {
            let tok = match database {
                Some(d) if d.z.is_some() => d,
                _ => table.expect("a table name"),
            };
            p.rename_token_map(super::rename::key_opt_name(&item.z_name), tok);
        }
    }
    let alias_name = if alias.n > 0 {
        name_from_token(p, Some(alias))
    } else {
        None
    };
    let item = list.a.last_mut().expect("an item");
    if alias.n > 0 {
        item.z_alias = alias_name;
    }
    if let Some(s) = subquery {
        let nested = s.sel_flags & sf::NESTED_FROM != 0;
        attach_subquery(item, s);
        if nested {
            item.fg.is_nested_from = true;
        }
    }
    if let OnOrUsing::Using(_) = on_using {
        item.fg.is_using = true;
    }
    item.u3 = on_using;
    Some(list)
}

/// `sqlite3SrcListIndexedBy`: the INDEXED BY or NOT INDEXED of the last
/// term (NOT INDEXED is a token of length 1 without text).
pub fn indexed_by(p: &Parse, list: Option<&mut SrcList>, t: &Token) {
    let Some(list) = list else { return };
    if t.n == 0 {
        return;
    }
    let name = name_from_token(p, Some(t));
    let item = list.a.last_mut().expect("an item");
    if t.n == 1 && t.z.is_none() {
        item.fg.not_indexed = true;
    } else {
        item.u1 = SrcU1::IndexedBy(name.unwrap_or_default());
        item.fg.is_indexed_by = true;
    }
}

/// `sqlite3SrcListFuncArgs`: the arguments of a table-valued function (the
/// last term).
pub fn func_args(list: Option<&mut SrcList>, args: Option<Box<ExprList>>) {
    if let Some(list) = list {
        let item = list.a.last_mut().expect("an item");
        item.u1 = SrcU1::FuncArg(args);
        item.fg.is_tab_func = true;
    }
}

/// `sqlite3SrcListShiftJoinType`: move each join type from the term before
/// the operator to the term after it, and mark the terms left of a RIGHT
/// JOIN.
pub fn shift_join_type(list: Option<&mut SrcList>) {
    let Some(s) = list else { return };
    let n = s.a.len();
    if n <= 1 {
        return;
    }
    let mut all = 0u8;
    for i in (1..n).rev() {
        s.a[i].fg.jointype = s.a[i - 1].fg.jointype;
        all |= s.a[i].fg.jointype;
    }
    s.a[0].fg.jointype = 0;
    if all & jt::RIGHT != 0 {
        let mut i = n - 1;
        while i > 0 && s.a[i].fg.jointype & jt::RIGHT == 0 {
            i -= 1;
        }
        for it in &mut s.a[..i] {
            it.fg.jointype |= jt::LTORJ;
        }
    }
}

/// `sqlite3SrcListAppendList`: the terms of `p2` added to `p1`.
pub fn append_list(p: &mut Parse, mut p1: Box<SrcList>, p2: Option<Box<SrcList>>) -> Box<SrcList> {
    if let Some(p2) = p2 {
        let n_old = p1.a.len();
        if src_list_enlarge(p, &mut p1, p2.a.len(), n_old) {
            let ltorj = jt::LTORJ & p2.a.first().map_or(0, |it| it.fg.jointype);
            p1.a.truncate(n_old);
            p1.a.extend(p2.a);
            p1.a[0].fg.jointype |= ltorj;
        }
    }
    p1
}

/// `sqlite3IdListAppend`
pub fn id_list_append(p: &mut Parse, list: Option<Box<IdList>>, t: &Token) -> Box<IdList> {
    let mut l = list.unwrap_or_default();
    l.a.push(name_from_token(p, Some(t)));
    if p.in_rename_object() {
        if let Some(Some(n)) = l.a.last() {
            let k = super::rename::key_name(n);
            p.rename_token_map(k, t);
        }
    }
    l
}

/// `sqlite3JoinType`: the join type of `a [b [c]] JOIN` (`NATURAL LEFT
/// OUTER`, ...).
pub fn join_type(p: &mut Parse, a: &Token, b: Option<&Token>, c: Option<&Token>) -> u8 {
    const KEYWORDS: [(&[u8], u8); 7] = [
        (b"natural", jt::NATURAL),
        (b"left", jt::LEFT | jt::OUTER),
        (b"outer", jt::OUTER),
        (b"right", jt::RIGHT | jt::OUTER),
        (b"full", jt::LEFT | jt::RIGHT | jt::OUTER),
        (b"inner", jt::INNER),
        (b"cross", jt::INNER | jt::CROSS),
    ];
    let mut jointype = 0u8;
    for t in [Some(a), b, c].into_iter().map_while(|t| t) {
        let z = p.text(t);
        match KEYWORDS.iter().find(|(k, _)| eq_ignore_case(z, k)) {
            Some((_, code)) => jointype |= code,
            None => {
                jointype |= jt::ERROR;
                break;
            }
        }
    }
    if jointype & (jt::INNER | jt::OUTER) == (jt::INNER | jt::OUTER)
        || jointype & jt::ERROR != 0
        || jointype & (jt::OUTER | jt::LEFT | jt::RIGHT) == jt::OUTER
    {
        let mut msg = b"unknown join type: ".to_vec();
        msg.extend_from_slice(p.text(a));
        if b.is_some() {
            msg.push(b' ');
        }
        msg.extend_from_slice(b.map_or(&[][..], |t| p.text(t)));
        if c.is_some() {
            msg.push(b' ');
        }
        msg.extend_from_slice(c.map_or(&[][..], |t| p.text(t)));
        p.error_msg_bytes(msg);
        jointype = jt::INNER;
    }
    jointype
}

/// `sqlite3CteNew`
pub fn cte_new(
    p: &Parse,
    name: &Token,
    cols: Option<Box<ExprList>>,
    select: Option<Box<Select>>,
    e_m10d: u8,
) -> Box<Cte> {
    Box::new(Cte {
        z_name: name_from_token(p, Some(name)).unwrap_or_default(),
        cols,
        select,
        z_cte_err: None,
        e_m10d,
        p_use: Shared::default(),
    })
}

/// `sqlite3WithAdd`: add a CTE to a WITH clause, checking that its name is
/// new.
pub fn with_add(p: &mut Parse, with: Option<Box<With>>, cte: Cte) -> Box<With> {
    if let Some(w) = &with {
        for c in &w.a {
            if str_icmp(&cte.z_name, &c.z_name) == 0 {
                p.error_msg(format!("duplicate WITH table name: {}", bstr(&cte.z_name)));
            }
        }
    }
    let mut w = with.unwrap_or_default();
    w.a.push(cte);
    w
}

/// `sqlite3WithPush` (from the grammar): the WITH clause of an INSERT,
/// UPDATE or DELETE comes into scope, unless there has been an error.
pub fn with_push(p: &mut Parse, with: Option<Box<With>>) {
    if let Some(w) = with {
        if p.n_err == 0 {
            p.with.push(*w);
        }
    }
}

/// `sqlite3UpsertNew`
pub fn upsert_new(
    target: Option<Box<ExprList>>,
    target_where: PExpr,
    set: Option<Box<ExprList>>,
    where_: PExpr,
    next: Option<Box<Upsert>>,
) -> Box<Upsert> {
    Box::new(Upsert {
        is_do_update: set.is_some(),
        target,
        target_where,
        set,
        where_,
        next,
        is_dup: false,
    })
}

/// `sqlite3AddReturning`: the RETURNING clause.
pub fn add_returning(p: &mut Parse, list: Option<Box<ExprList>>) {
    if p.new_trigger.is_some() {
        p.error_msg("cannot use RETURNING in a trigger");
    }
    p.b_returning = true;
    // (C puts the RETURNING trigger in the TEMP schema's trigger hash; its
    // place among the TEMP triggers depends on how many were there.)
    let n_temp_before = if p.db.schemas_read_by_statement {
        0
    } else {
        p.db.dbs.get(1).map_or(0, |d| d.schema.trig_hash.len())
    };
    if let Some(l) = list.as_deref() {
        p.ret = Some(Box::new(super::trigger_code::Returning {
            list: Box::new(l.clone()),
            op: super::tk::RETURNING,
            tr_tm: super::schema::TRIGGER_AFTER,
            table: None,
            n_temp_before,
            n_ret_col: 0,
            i_ret_cur: 0,
            i_ret_reg: 0,
        }));
    }
    p.returning = list;
}

/// `parserDoubleLinkSelect` (`parse.y`): mark the SELECTs of a compound
/// and check that only the last has ORDER BY or LIMIT, and that there are
/// not too many.
pub fn double_link_select(p: &mut Parse, s: &mut Select) {
    if s.prior.is_none() {
        return;
    }
    let only_values = s.sel_flags & (sf::MULTI_VALUE | sf::VALUES) != 0;
    let mut cnt = 1;
    let mut cur: &mut Select = s;
    loop {
        cur.sel_flags |= sf::COMPOUND;
        let next_op = cur.op;
        let Some(prior) = cur.prior.as_deref_mut() else {
            break;
        };
        cnt += 1;
        if prior.order_by.is_some() || prior.limit.is_some() {
            let what = if prior.order_by.is_some() {
                "ORDER BY"
            } else {
                "LIMIT"
            };
            p.error_msg(format!(
                "{what} clause should come after {} not before",
                select_op_name(next_op)
            ));
            break;
        }
        cur = prior;
    }
    let mx = p.limit(limit::COMPOUND_SELECT);
    if !only_values && mx > 0 && cnt > mx {
        p.error_msg("too many terms in compound SELECT");
    }
}

/// `attachWithToSelect` (`parse.y`)
pub fn attach_with_to_select(
    p: &mut Parse,
    s: Option<Box<Select>>,
    with: Option<Box<With>>,
) -> Option<Box<Select>> {
    let mut s = s?;
    s.with = with;
    double_link_select(p, &mut s);
    Some(s)
}

/// `parserAddExprIdListTerm` (`parse.y`): a column name in a list of them
/// (no COLLATE or ASC/DESC allowed, except in an old schema).
pub fn add_expr_id_list_term(
    p: &mut Parse,
    prior: Option<Box<ExprList>>,
    id: &Token,
    has_collate: bool,
    sort_order: i32,
) -> Box<ExprList> {
    let mut l = list_append(prior, None);
    if (has_collate || sort_order != so::UNDEFINED) && !p.init_busy() {
        let name = bstr(p.text(id));
        p.error_msg(format!("syntax error after column name \"{name}\""));
    }
    set_name(p, Some(&mut l), id, true);
    l
}

/// `exprListIsNoAffinity`: whether `row` is constant and none of its
/// terms has an affinity.
fn expr_list_is_no_affinity(p: &mut Parse, row: Option<&mut ExprList>) -> bool {
    let Some(row) = row else { return true };
    if !expr_list_is_constant(p, row, false) {
        return false;
    }
    row.a.iter().all(|it| {
        it.expr
            .as_deref()
            .map_or(true, |e| super::exprinfo::expr_affinity(p.db, e) == 0)
    })
}

/// `sqlite3ExprListIsConstant`: whether every term of `l` is constant
/// (`no_is`: and not an IS operator).
fn expr_list_is_constant(p: &mut Parse, l: &mut ExprList, no_is: bool) -> bool {
    let code = if no_is { 6 } else { 1 };
    l.a.iter_mut().all(|it| {
        it.expr.as_deref_mut().map_or(true, |e| {
            super::expr::expr_is_const_code(Some(&*p), e, code)
        })
    })
}

/// `sqlite3MultiValues`: add the row `row` to the multi-row VALUES `left`.
///
/// When the rows are constants (and not in a WITH statement, a schema
/// being read or a special parse), the VALUES becomes a co-routine whose
/// rows are coded as they are parsed: `left` becomes `SELECT * FROM
/// (co-routine)`.  Otherwise it is a compound SELECT (`UNION ALL`) of
/// one-row VALUES.
pub fn multi_values(
    p: &mut Parse,
    mut left: Box<Select>,
    row: Option<Box<ExprList>>,
) -> Box<Select> {
    let Some(mut row) = row else { return left };
    let use_compound = p.b_has_with
        || p.db.init.busy != 0
        || !expr_list_is_constant(p, &mut row, true)
        || (left.src.as_ref().map_or(true, |s| s.a.is_empty())
            && !expr_list_is_no_affinity(p, left.e_list.as_deref_mut()))
        || p.e_parse_mode != 0
        || p.db.multi_values_compound;
    if use_compound {
        // The co-routine method cannot be used: UNION ALL.
        let mut f = sf::VALUES | sf::MULTI_VALUE;
        if left.src.as_ref().is_some_and(|s| !s.a.is_empty()) {
            multi_values_end(p, &mut left);
            f = sf::VALUES;
        } else if left.prior.is_some() {
            f &= left.sel_flags;
        }
        let mut s = select_new(p, Some(row), None, None, None, None, None, f, None);
        left.sel_flags &= !sf::MULTI_VALUE;
        s.op = tk::ALL;
        s.prior = Some(left);
        return s;
    }
    if left.src.as_ref().map_or(true, |s| s.a.is_empty()) {
        // Start the co-routine, and make the SELECT that reads it.
        p.vdbe();
        let mut ret = select_new(p, None, None, None, None, None, None, 0, None);
        // Read the schema now, for the right text encoding.
        if p.db.m_db_flags & crate::connection::DBFLAG_SCHEMA_KNOWN_OK == 0 {
            super::prepare::read_schema(p);
        }
        ret.prior = left.prior.take();
        ret.op = left.op;
        if ret.prior.is_some() {
            ret.sel_flags |= sf::VALUES;
        }
        left.op = tk::SELECT;
        let src = ret.src.get_or_insert_with(Default::default);
        src.a.push(SrcItem::default());
        src.n_alloc = src.n_alloc.max(1);
        let item = &mut src.a[0];
        item.fg.via_coroutine = true;
        item.i_cursor = -1;
        item.u1 = SrcU1::NRow(2);
        let n_expr = left.e_list.as_ref().map_or(0, |l| l.a.len()) as i32;
        attach_subquery(item, left);
        let SrcU4::Subq(q) = &mut item.u4 else {
            unreachable!()
        };
        q.addr_fill_sub = p.current_addr() + 1;
        p.n_mem += 1;
        q.reg_return = p.n_mem;
        p.vdbe().add_op3(
            crate::vdbe::opcodes::op::INIT_COROUTINE,
            q.reg_return,
            0,
            q.addr_fill_sub,
        );
        let mut dest =
            super::selectcode::SelectDest::new(super::selectcode::srt::COROUTINE, q.reg_return);
        // Two unused registers before the co-routine's output, which
        // sqlite3Insert uses directly.
        dest.i_sdst = p.n_mem + 3;
        dest.n_sdst = n_expr;
        p.n_mem += 2 + n_expr;
        q.select.sel_flags |= sf::MULTI_VALUE;
        super::selectcode::select_code(p, &mut q.select, &mut dest);
        q.reg_result = dest.i_sdst;
        left = ret;
    } else {
        let item = &mut left.src.as_mut().expect("a FROM clause").a[0];
        if let SrcU1::NRow(n) = &mut item.u1 {
            *n += 1;
        }
    }
    if p.n_err == 0 {
        let item = &left.src.as_ref().expect("a FROM clause").a[0];
        let SrcU4::Subq(q) = &item.u4 else {
            return left;
        };
        let n = q.select.e_list.as_ref().map_or(0, |l| l.a.len());
        if n != row.a.len() {
            super::resolve::wrong_num_terms_error(p, q.select.sel_flags, q.select.op);
        } else {
            let (reg_result, reg_return) = (q.reg_result, q.reg_return);
            super::exprcode::expr_code_expr_list(p, &mut row, reg_result, 0, 0);
            p.vdbe()
                .add_op1(crate::vdbe::opcodes::op::YIELD, reg_return);
        }
    }
    left
}

/// `sqlite3MultiValuesEnd`: finish the co-routine of a multi-row VALUES.
pub fn multi_values_end(p: &mut Parse, s: &mut Select) {
    let Some(item) = s.src.as_ref().and_then(|l| l.a.first()) else {
        return;
    };
    if let SrcU4::Subq(q) = &item.u4 {
        let (reg_return, addr) = (q.reg_return, q.addr_fill_sub);
        p.vdbe().end_coroutine(reg_return);
        p.vdbe().jump_here(addr - 1);
    }
}

/// `sqlite3ExprListToValues`: the right-hand side of `(a, b) IN ((1, 2),
/// (3, 4))` as a VALUES.
pub fn expr_list_to_values(p: &mut Parse, n_elem: usize, list: ExprList) -> Option<Box<Select>> {
    let mut ret: Option<Box<Select>> = None;
    for item in list.a {
        let mut e = item.expr.expect("an expression");
        let n = if e.op == tk::VECTOR {
            e.list().map_or(0, |l| l.a.len())
        } else {
            1
        };
        if n != n_elem {
            p.error_msg(format!(
                "IN(...) element has {n} term{} - expected {n_elem}",
                if n > 1 { "s" } else { "" }
            ));
            break;
        }
        let rows = match std::mem::take(&mut e.x) {
            ExprX::List(l) => Some(l),
            _ => None,
        };
        let mut s = select_new(p, rows, None, None, None, None, None, sf::VALUES, None);
        if let Some(r) = ret.take() {
            s.op = tk::ALL;
            s.prior = Some(r);
        }
        ret = Some(s);
    }
    if let Some(r) = &mut ret {
        if r.prior.is_some() {
            r.sel_flags |= sf::MULTI_VALUE;
        }
    }
    ret
}

/// `%!S`: how a FROM term names itself (its name, with the schema as
/// written, or what kind of subquery it is).
pub fn src_item_name(it: &SrcItem) -> Vec<u8> {
    if let Some(n) = &it.z_name {
        let mut v = Vec::new();
        if !it.fg.fixed_schema && !it.fg.is_subquery {
            if let SrcU4::Database(d) = &it.u4 {
                v.extend_from_slice(d);
                v.push(b'.');
            }
        }
        v.extend_from_slice(n);
        v
    } else if let Some(a) = &it.z_alias {
        a.clone()
    } else if let SrcU4::Subq(sq) = &it.u4 {
        let s = &sq.select;
        if s.sel_flags & sf::NESTED_FROM != 0 {
            format!("(join-{})", s.sel_id).into_bytes()
        } else if s.sel_flags & sf::MULTI_VALUE != 0 {
            let n = match it.u1 {
                SrcU1::NRow(n) => n,
                _ => 0,
            };
            format!("{n}-ROW VALUES CLAUSE").into_bytes()
        } else {
            format!("(subquery-{})", s.sel_id).into_bytes()
        }
    } else {
        Vec::new()
    }
}
