//! The analysis of WHERE clauses (`whereexpr.c`): splitting a clause into
//! terms, and working out which cursors and columns each term constrains,
//! adding the terms that can be derived from it (commuted comparisons,
//! BETWEEN, OR made into IN, LIKE prefixes, IS NOT NULL, row values).

use std::cell::Cell;

use super::ast::{ep, jt, sf, Expr, ExprList, ExprX, Select, SrcList};
use super::exprinfo::{expr_affinity, expr_can_be_null, expr_compare, with_tab};
use super::parse::Parse;
use super::schema::LogEst;
use super::tk;
use super::whereint::*;

#[allow(missing_debug_implementations)]
/// The context of an analysis: the parse, the FROM clause and its masks.
pub struct Analysis<'r, 'p, 'a> {
    /// `pWInfo->pParse`
    pub p: &'r mut Parse<'a>,
    /// `pSrc`
    pub src: &'p SrcList,
    /// `pWInfo->sMaskSet`
    pub mask: &'p WhereMaskSet,
}

/// `whereClauseInsert`: adds the term `e` (without its COLLATE and
/// likely()), from `origin` in the clause's expression.
pub fn clause_insert(
    wc: &mut WhereClause,
    e: Box<Expr>,
    wt_flags: u16,
    origin: Option<Vec<Step>>,
) -> usize {
    let idx = wc.a.len();
    let truth_prob: LogEst = if e.has(ep::UNLIKELY) {
        crate::util::logest::log_est(e.i_table as u64) - 270
    } else {
        1
    };
    let path = skip_collate_and_likely_path(&e);
    let mut e = e;
    for s in &path {
        let child = match *s {
            Step::Left => e.left.take(),
            Step::Right => e.right.take(),
            Step::List(i) => match &mut e.x {
                ExprX::List(l) => l.a[usize::from(i)].expr.take(),
                _ => None,
            },
        };
        e = child.expect("a child");
    }
    let origin = origin.map(|mut o| {
        o.extend(path);
        o
    });
    if wt_flags & term::VIRTUAL == 0 {
        wc.n_base = idx + 1;
    }
    wc.a.push(WhereTerm {
        expr: e,
        truth_prob: Cell::new(truth_prob),
        wt_flags: Cell::new(wt_flags),
        e_operator: 0,
        n_child: 0,
        e_match_op: 0,
        i_parent: -1,
        left_cursor: 0,
        left_column: 0,
        i_field: 0,
        sub: None,
        or_indexable: 0,
        prereq_right: 0,
        prereq_all: 0,
        origin,
    });
    idx
}

/// `allowedOp`
pub fn allowed_op(op: u8) -> bool {
    if op > tk::GE {
        return false;
    }
    if op >= tk::EQ {
        return true;
    }
    op == tk::IN || op == tk::ISNULL || op == tk::IS
}

/// `exprCommute`
fn expr_commute(p: &mut Parse, e: &mut Expr) {
    let l = e.left.as_deref().expect("an operand");
    let r = e.right.as_deref().expect("an operand");
    let flip = l.op == tk::VECTOR || r.op == tk::VECTOR || {
        let a = super::exprcode::binary_compare_coll(p, l, Some(r)).map(|c| c.name.clone());
        let b = super::exprcode::binary_compare_coll(p, r, Some(l)).map(|c| c.name.clone());
        a != b
    };
    if flip {
        e.flags ^= ep::COMMUTED;
    }
    std::mem::swap(&mut e.left, &mut e.right);
    if e.op >= tk::GT {
        e.op = ((e.op - tk::GT) ^ 2) + tk::GT;
    }
}

/// `operatorMask`
pub fn operator_mask(op: u8) -> u16 {
    if op >= tk::EQ {
        wo::EQ << (op - tk::EQ)
    } else if op == tk::IN {
        wo::IN
    } else if op == tk::ISNULL {
        wo::ISNULL
    } else {
        wo::IS
    }
}

/// `sqlite3IsLikeFunction`: the wildcards of a LIKE or GLOB, and whether
/// it ignores case.
fn is_like_function(db: &crate::connection::Connection, e: &Expr) -> Option<([u8; 4], bool)> {
    let l = e.list()?;
    let n = l.a.len();
    let name = e.token.as_deref().unwrap_or_default();
    let f = super::expr::find_function(db, name, n as i32, 1)?;
    if f.flags & super::expr::func::LIKE == 0 {
        return None;
    }
    let mut wc = if f.name == "glob" {
        [b'*', b'?', b'[', 0]
    } else {
        [b'%', b'_', 0, 0]
    };
    if n >= 3 {
        let esc = l.a[2].expr.as_deref()?;
        if esc.op != tk::STRING {
            return None;
        }
        let z = esc.token.as_deref().unwrap_or_default();
        if z.len() != 1 || z[0] == wc[0] || z[0] == wc[1] {
            return None;
        }
        wc[3] = z[0];
    }
    // (PRAGMA case_sensitive_like registers like() again with
    // SQLITE_FUNC_CASE.)
    let case = f.flags & super::expr::func::CASE != 0
        || (f.user.is_none() && f.name == "like" && db.case_sensitive_like);
    Some((wc, !case))
}

/// `isLikeOrGlob`: the prefix a LIKE or GLOB pattern fixes, whether the
/// pattern is just that prefix and a trailing wildcard, and whether it
/// ignores case.
fn is_like_or_glob(p: &mut Parse, e: &Expr) -> Option<(Box<Expr>, bool, bool)> {
    let (wc, no_case) = is_like_function(p.db, e)?;
    let l = e.list().expect("arguments");
    let left = l.a[1].expr.as_deref().expect("an operand");
    let right = super::build::skip_collate(l.a[0].expr.as_deref().expect("an operand"));
    let op = right.op;
    let zv: Vec<u8>;
    let z: &[u8] = if op == tk::VARIABLE && !p.qpsg() {
        // A bound parameter's value is known when re-preparing.
        let i_col = i32::from(right.i_column);
        let v = p
            .bound_value(i_col)
            .filter(|v| v.value_type() == crate::vdbe::mem::datatype::TEXT);
        p.reprepare_on_bind(i_col, false);
        let mut v = v?;
        zv = v
            .value_text(crate::utf::Encoding::Utf8)
            .unwrap_or_default()
            .to_vec();
        &zv
    } else if op == tk::STRING {
        right.token.as_deref().unwrap_or_default()
    } else {
        return None;
    };
    let at = |i: usize| z.get(i).copied().unwrap_or(0);
    let mut cnt = 0usize;
    let mut c;
    loop {
        c = at(cnt);
        if c == 0 || c == wc[0] || c == wc[1] || c == wc[2] {
            break;
        }
        cnt += 1;
        if c == wc[3] && at(cnt) > 0 && at(cnt) < 0x80 {
            cnt += 1;
        } else if c >= 0x80 {
            let mut pos = cnt - 1;
            let ch = crate::utf::utf8_read(z, &mut pos);
            if c == 0xff || ch == 0xfffd || p.db.enc == crate::utf::Encoding::Utf16le {
                cnt -= 1;
                break;
            }
            cnt = pos;
        }
    }
    if !((cnt > 1 || (cnt > 0 && at(0) != wc[3])) && at(cnt - 1) != 255) {
        return None;
    }
    let is_complete = c == wc[0] && at(cnt + 1) == 0 && p.db.enc != crate::utf::Encoding::Utf16le;
    let mut new = Vec::with_capacity(cnt);
    let mut i = 0;
    while i < cnt {
        if at(i) == wc[3] {
            i += 1;
        }
        new.push(at(i));
        i += 1;
    }
    let is_text_col = left.op == tk::COLUMN
        && expr_affinity(p.db, left) == crate::vdbe::mem::aff::TEXT
        && !matches!(&left.y, super::ast::ExprY::Tab(t) if with_tab(p.db, t, |t| t.is_virtual()).unwrap_or(false));
    if !is_text_col {
        let mut is_num = crate::util::num::atof(&new).rc;
        if is_num <= 0 {
            if new.len() == 1 && new[0] == b'-' {
                is_num = 1;
            } else if let Some(last) = new.last_mut() {
                *last = last.wrapping_add(1);
                is_num = crate::util::num::atof(&new).rc;
                let last = new.last_mut().expect("a byte");
                *last = last.wrapping_sub(1);
            }
        }
        if is_num > 0 {
            return None;
        }
    }
    let prefix = super::expr::expr(tk::STRING, Some(&new));
    if op == tk::VARIABLE {
        p.reprepare_on_bind(i32::from(right.i_column), false);
        if is_complete && right.token.as_deref().is_some_and(|t| t.len() > 1) {
            // No OP_Variable would be coded when the LIKE is not needed,
            // which sqlite3_bind_parameter_name() relies on: add one.
            let r1 = p.get_temp_reg();
            let mut r = right.clone();
            super::exprcode::expr_code_target(p, &mut r, r1);
            let a = p.current_addr() - 1;
            p.vdbe().change_p3(a, 0);
            p.release_temp_reg(r1);
        }
    }
    Some((prefix, is_complete, no_case))
}

/// `transferJoinMarkings`
fn transfer_join_markings(derived: &mut Expr, base: &Expr) {
    if base.has(ep::OUTER_ON | ep::INNER_ON) {
        derived.flags |= base.flags & (ep::OUTER_ON | ep::INNER_ON);
        derived.w = base.w;
    }
}

/// `markTermAsChild`
fn mark_term_as_child(wc: &mut WhereClause, child: usize, parent: usize) {
    wc.a[child].i_parent = parent as i32;
    let tp = wc.a[parent].truth_prob.get();
    wc.a[child].truth_prob.set(tp);
    wc.a[parent].n_child += 1;
}

/// `whereNthSubterm`
fn nth_subterm(t: &WhereTerm, n: usize) -> Option<&WhereTerm> {
    if t.e_operator != wo::AND {
        return (n == 0).then_some(t);
    }
    t.sub.as_ref().and_then(|s| s.a.get(n))
}

/// `whereCombineDisjuncts`: the new expression, if any.
fn combine_disjuncts(one: &WhereTerm, two: &WhereTerm) -> Option<Box<Expr>> {
    let mut e_op = one.e_operator | two.e_operator;
    if (one.flags() | two.flags()) & term::VNULL != 0 {
        return None;
    }
    let cmp = wo::EQ | wo::LT | wo::LE | wo::GT | wo::GE;
    if one.e_operator & cmp == 0 || two.e_operator & cmp == 0 {
        return None;
    }
    if e_op & (wo::EQ | wo::LT | wo::LE) != e_op && e_op & (wo::EQ | wo::GT | wo::GE) != e_op {
        return None;
    }
    let a = &one.expr;
    let b = &two.expr;
    if expr_compare(a.left.as_deref(), b.left.as_deref(), -1) != 0 {
        return None;
    }
    if expr_compare(a.right.as_deref(), b.right.as_deref(), -1) != 0 {
        return None;
    }
    if a.has(ep::COMMUTED) != b.has(ep::COMMUTED) {
        return None;
    }
    if e_op & (e_op - 1) != 0 {
        e_op = if e_op & (wo::LT | wo::LE) != 0 {
            wo::LE
        } else {
            wo::GE
        };
    }
    let mut new = super::expr::expr_dup(a);
    let mut op = tk::EQ;
    while e_op != wo::EQ << (op - tk::EQ) {
        op += 1;
    }
    new.op = op;
    Some(new)
}

/// `exprAnalyzeOrTerm`
fn analyze_or_term(a: &mut Analysis, wc: &mut WhereClause, idx_term: usize) {
    let mut or_wc = WhereClause::default();
    {
        let e = &wc.a[idx_term].expr;
        where_split(&mut or_wc, e, tk::OR, Some(Vec::new()));
    }
    where_expr_analyze(a, &mut or_wc);
    let mut indexable: Bitmask = !0;
    let mut chng_to_in: Bitmask = !0;
    let n = or_wc.a.len();
    let mut k = 0;
    while k < n && indexable != 0 {
        if or_wc.a[k].e_operator & wo::SINGLE == 0 {
            chng_to_in = 0;
            let mut and_wc = WhereClause::default();
            where_split(&mut and_wc, &or_wc.a[k].expr, tk::AND, Some(Vec::new()));
            where_expr_analyze(a, &mut and_wc);
            let mut b: Bitmask = 0;
            for t in &and_wc.a {
                if allowed_op(t.expr.op) || t.e_operator == wo::AUX {
                    b |= a.mask.get_mask(t.left_cursor);
                }
            }
            // The conjuncts' changes, back in the operand.
            write_back(&and_wc, &mut or_wc.a[k].expr);
            let t = &mut or_wc.a[k];
            t.set_flags(term::ANDINFO);
            t.e_operator = wo::AND;
            t.left_cursor = -1;
            t.sub = Some(Box::new(and_wc));
            indexable &= b;
        } else if or_wc.a[k].flags() & term::COPIED != 0 {
            // Skip this term for now: its virtual child is analyzed.
        } else {
            let t = &or_wc.a[k];
            let mut b = a.mask.get_mask(t.left_cursor);
            if t.flags() & term::VIRTUAL != 0 {
                let other = &or_wc.a[t.i_parent as usize];
                b |= a.mask.get_mask(other.left_cursor);
            }
            indexable &= b;
            if t.e_operator & wo::EQ == 0 {
                chng_to_in = 0;
            } else {
                chng_to_in &= b;
            }
        }
        k += 1;
    }
    // The operands' changes, back in the OR.
    write_back(&or_wc, &mut wc.a[idx_term].expr);
    {
        let t = &mut wc.a[idx_term];
        t.or_indexable = indexable;
        t.e_operator = wo::OR;
        t.left_cursor = -1;
        t.set_flags(term::ORINFO);
    }
    if indexable != 0 {
        wc.has_or = true;
    }
    let mut new_terms: Vec<Box<Expr>> = Vec::new();
    if indexable != 0 && or_wc.a.len() == 2 {
        let mut i_one = 0;
        while let Some(one) = nth_subterm(&or_wc.a[0], i_one) {
            i_one += 1;
            let mut i_two = 0;
            while let Some(two) = nth_subterm(&or_wc.a[1], i_two) {
                i_two += 1;
                if let Some(e) = combine_disjuncts(one, two) {
                    new_terms.push(e);
                }
            }
        }
    }
    // whereCombineDisjuncts inserts and analyzes as it goes: the clause
    // only grows, so doing it after is the same.
    for e in new_terms {
        let i = clause_insert(wc, e, term::VIRTUAL | term::DYNAMIC, None);
        expr_analyze(a, wc, i);
    }
    if chng_to_in != 0 {
        let mut ok = false;
        let mut i_column = -1;
        let mut i_cursor = -1;
        for _ in 0..2 {
            if ok {
                break;
            }
            let mut left: Option<usize> = None;
            let mut i = 0;
            while i < or_wc.a.len() {
                let t = &or_wc.a[i];
                t.clear_flags(term::OK);
                if t.left_cursor == i_cursor {
                    i += 1;
                    continue;
                }
                if chng_to_in & a.mask.get_mask(t.left_cursor) == 0 {
                    i += 1;
                    continue;
                }
                i_column = t.left_column;
                i_cursor = t.left_cursor;
                left = Some(i);
                break;
            }
            let Some(li) = left else { break };
            ok = true;
            while i < or_wc.a.len() && ok {
                let t = &or_wc.a[i];
                if t.left_cursor != i_cursor {
                    t.clear_flags(term::OK);
                } else if t.left_column != i_column
                    || (i_column == XN_EXPR
                        && expr_compare(
                            t.expr.left.as_deref(),
                            or_wc.a[li].expr.left.as_deref(),
                            -1,
                        ) != 0)
                {
                    ok = false;
                } else {
                    let aff_right =
                        expr_affinity(a.p.db, t.expr.right.as_deref().expect("an operand"));
                    let aff_left =
                        expr_affinity(a.p.db, t.expr.left.as_deref().expect("an operand"));
                    if aff_right != 0 && aff_right != aff_left {
                        ok = false;
                    } else {
                        t.set_flags(term::OK);
                    }
                }
                i += 1;
            }
        }
        if ok {
            let mut list: Option<Box<ExprList>> = None;
            let mut left: Option<&Expr> = None;
            let mut coll: Option<Vec<u8>> = None;
            let mut give_up = false;
            for t in &or_wc.a {
                if t.flags() & term::OK == 0 {
                    continue;
                }
                let dup = super::expr::expr_dup(t.expr.right.as_deref().expect("an operand"));
                list = Some(super::expr::list_append(list, Some(dup)));
                let c = super::exprcode::expr_compare_coll(a.p, &t.expr)
                    .map(|c| c.name.as_bytes().to_vec());
                if left.is_none() {
                    left = t.expr.left.as_deref();
                    coll = c;
                } else if !same_coll(&coll, &c) {
                    give_up = true;
                    break;
                }
            }
            if !give_up {
                if let Some(left) = left {
                    let mut dup = super::expr::expr_dup(left);
                    let dc = super::exprinfo::expr_coll_seq(a.p, &dup);
                    if let Some(c) = &coll {
                        if !same_coll(&dc, &coll) {
                            dup = super::resolve::add_collate_string(a.p, dup, c);
                        }
                    }
                    let mut new = super::expr::p_expr(a.p, tk::IN, Some(dup), None);
                    let base = wc.a[idx_term].expr.clone();
                    transfer_join_markings(&mut new, &base);
                    new.x = ExprX::List(list.expect("a list"));
                    let i = clause_insert(wc, new, term::VIRTUAL | term::DYNAMIC, None);
                    expr_analyze(a, wc, i);
                    mark_term_as_child(wc, i, idx_term);
                }
            }
        }
    }
    wc.a[idx_term].sub = Some(Box::new(or_wc));
}

/// Whether two collation names (C compares the `CollSeq` pointers) are the
/// same collation.
fn same_coll(a: &Option<Vec<u8>>, b: &Option<Vec<u8>>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => crate::util::strings::str_icmp(x, y) == 0,
        _ => false,
    }
}

/// Copies the terms of a sub-clause that came from `root` back there.
pub fn write_back(wc: &WhereClause, root: &mut Expr) {
    for t in &wc.a {
        if let Some(o) = &t.origin {
            *node_at_mut(root, o) = (*t.expr).clone();
        }
    }
}

/// `termIsEquivalence`
fn term_is_equivalence(p: &mut Parse, e: &Expr, src: &SrcList) -> bool {
    if e.op != tk::EQ && e.op != tk::IS {
        return false;
    }
    if e.has(ep::OUTER_ON | ep::COLLATE) {
        return false;
    }
    if e.op == tk::IS && src.a.len() >= 2 && src.a[0].fg.jointype & jt::LTORJ != 0 {
        return false;
    }
    let l = e.left.as_deref().expect("an operand");
    let r = e.right.as_deref().expect("an operand");
    let aff1 = expr_affinity(p.db, l);
    let aff2 = expr_affinity(p.db, r);
    if aff1 != aff2
        && (!super::exprcode::is_numeric_affinity(aff1)
            || !super::exprcode::is_numeric_affinity(aff2))
    {
        return false;
    }
    let c1 = super::codegen::expr_nn_coll(p, l);
    let c2 = super::codegen::expr_nn_coll(p, r);
    crate::util::strings::str_icmp(c1.name.as_bytes(), c2.name.as_bytes()) == 0
}

/// `exprSelectUsage`
pub fn select_usage(m: &WhereMaskSet, s: &Select) -> Bitmask {
    let mut mask = 0;
    let mut cur = Some(s);
    while let Some(s) = cur {
        mask |= list_usage(m, s.e_list.as_deref());
        mask |= list_usage(m, s.group_by.as_deref());
        mask |= list_usage(m, s.order_by.as_deref());
        mask |= expr_usage(m, s.where_.as_deref());
        mask |= expr_usage(m, s.having.as_deref());
        if let Some(src) = s.src.as_deref() {
            for it in &src.a {
                if let super::ast::SrcU4::Subq(q) = &it.u4 {
                    mask |= select_usage(m, &q.select);
                }
                if !it.fg.is_using {
                    if let super::ast::OnOrUsing::On(on) = &it.u3 {
                        mask |= expr_usage(m, Some(on));
                    }
                }
                if it.fg.is_tab_func {
                    if let super::ast::SrcU1::FuncArg(a) = &it.u1 {
                        mask |= list_usage(m, a.as_deref());
                    }
                }
            }
        }
        cur = s.prior.as_deref();
    }
    mask
}

/// `exprMightBeIndexed2`
fn might_be_indexed2(
    db: &crate::connection::Connection,
    from: &SrcList,
    e: &Expr,
    j: usize,
) -> Option<(i32, i32)> {
    for it in &from.a[j..] {
        let cur = it.i_cursor;
        let found = it.tab.as_ref().and_then(|t| {
            with_tab(db, t, |t| {
                for idx in &t.indexes {
                    let Some(ce) = idx.col_expr.as_deref() else {
                        continue;
                    };
                    for i in 0..usize::from(idx.n_key_col) {
                        if i32::from(idx.ai_column[i]) != XN_EXPR {
                            continue;
                        }
                        let ie = ce.a[i].expr.as_deref().expect("an expression");
                        if expr_compare(
                            Some(super::build::skip_collate(e)),
                            Some(super::build::skip_collate(ie)),
                            cur,
                        ) == 0
                            && !super::expr::is_constant(None, &mut ie.clone())
                        {
                            return true;
                        }
                    }
                }
                false
            })
        });
        if found == Some(true) {
            return Some((cur, XN_EXPR));
        }
    }
    None
}

/// `exprMightBeIndexed`: the cursor and column (or [`XN_EXPR`]) of an
/// expression that an index might help with.
pub fn might_be_indexed(
    db: &crate::connection::Connection,
    from: &SrcList,
    e: &Expr,
    op: u8,
) -> Option<(i32, i32)> {
    let mut e = e;
    if e.op == tk::VECTOR && (tk::GT..=tk::GE).contains(&op) {
        e = e.list().expect("a vector").a[0]
            .expr
            .as_deref()
            .expect("a field");
    }
    if e.op == tk::COLUMN {
        return Some((e.i_table, i32::from(e.i_column)));
    }
    for (i, it) in from.a.iter().enumerate() {
        let has = it
            .tab
            .as_ref()
            .and_then(|t| with_tab(db, t, |t| t.indexes.iter().any(|x| x.col_expr.is_some())))
            .unwrap_or(false);
        if has {
            return might_be_indexed2(db, from, e, i);
        }
    }
    None
}

/// `sqlite3ExprCheckIN`
fn check_in(p: &mut Parse, e: &Expr) -> bool {
    let n = super::exprcode::expr_vector_size(e.left.as_deref().expect("an operand"));
    if let Some(s) = e.select() {
        let ne = s.e_list.as_ref().map_or(0, |l| l.a.len());
        if n != ne {
            super::exprcode::subselect_error(p, ne, n);
            return true;
        }
    } else if n != 1 {
        super::exprcode::vector_error_msg(p, e.left.as_deref().expect("an operand"));
        return true;
    }
    false
}

/// `exprAnalyze`
pub fn expr_analyze(a: &mut Analysis, wc: &mut WhereClause, idx_term: usize) {
    let mut extra_right: Bitmask = 0;
    let mut prereq_left;
    let mut prereq_all;
    loop {
        a.mask.b_var_select.set(false);
        let e = &wc.a[idx_term].expr;
        prereq_left = expr_usage(a.mask, e.left.as_deref());
        let op = e.op;
        if op == tk::IN {
            if check_in(a.p, &wc.a[idx_term].expr) {
                return;
            }
            let e = &wc.a[idx_term].expr;
            let pr = match &e.x {
                ExprX::Select(s) => select_usage(a.mask, s),
                ExprX::List(l) => list_usage(a.mask, Some(l)),
                ExprX::None => 0,
            };
            wc.a[idx_term].prereq_right = pr;
            prereq_all = prereq_left | pr;
        } else {
            let pr = expr_usage(a.mask, e.right.as_deref());
            prereq_all = if e.left.is_none()
                || e.has(ep::X_IS_SELECT | ep::IF_NULL_ROW)
                || !matches!(e.x, ExprX::None)
            {
                expr_usage_nn(a.mask, e)
            } else {
                prereq_left | pr
            };
            wc.a[idx_term].prereq_right = pr;
        }
        if a.mask.b_var_select.get() {
            wc.a[idx_term].set_flags(term::VARSELECT);
        }
        {
            let t = &mut wc.a[idx_term];
            if t.expr.has(ep::OUTER_ON | ep::INNER_ON) {
                let x = a.mask.get_mask(t.expr.w);
                if t.expr.has(ep::OUTER_ON) {
                    prereq_all |= x;
                    extra_right = x.wrapping_sub(1);
                } else if (prereq_all >> 1) >= x {
                    t.expr.flags &= !ep::INNER_ON;
                }
            }
            t.prereq_all = prereq_all;
            t.left_cursor = -1;
            t.i_parent = -1;
            t.e_operator = 0;
        }
        if wc.a[idx_term].expr.op == tk::OR && !wc.a[idx_term].expr.has(ep::COLLATE) {
            // sqlite3ExprSimplifiedAndOr
            let path = super::exprcode::simplified_and_or_path(&wc.a[idx_term].expr);
            if !path.is_empty() {
                let t = &mut wc.a[idx_term];
                let mut steps: Vec<Step> = path
                    .iter()
                    .map(|&r| if r { Step::Right } else { Step::Left })
                    .collect();
                let mut node = (*t.expr).clone();
                for s in &steps {
                    node = match s {
                        Step::Right => *node.right.take().expect("an operand"),
                        _ => *node.left.take().expect("an operand"),
                    };
                }
                let skip = skip_collate_and_likely_path(&node);
                for s in &skip {
                    node = match s {
                        Step::Left => *node.left.take().expect("an operand"),
                        Step::List(i) => match &mut node.x {
                            ExprX::List(l) => *l.a[usize::from(*i)].expr.take().expect("an item"),
                            _ => unreachable!(),
                        },
                        Step::Right => unreachable!(),
                    };
                }
                steps.extend(skip);
                *t.expr = node;
                if let Some(o) = &mut t.origin {
                    o.extend(steps);
                }
                continue;
            }
        }
        break;
    }
    let op = wc.a[idx_term].expr.op;
    if allowed_op(op) {
        let (prereq_right, i_field) = (wc.a[idx_term].prereq_right, wc.a[idx_term].i_field);
        let op_mask = if prereq_right & prereq_left == 0 {
            wo::ALL
        } else {
            wo::EQUIV
        };
        let (left_ix, right_ix, right_fixed) = {
            let e = &wc.a[idx_term].expr;
            let mut left = super::build::skip_collate(e.left.as_deref().expect("an operand"));
            if i_field > 0 {
                left = left.list().expect("a vector").a[(i_field - 1) as usize]
                    .expr
                    .as_deref()
                    .expect("a field");
            }
            let li = might_be_indexed(a.p.db, a.src, left, op);
            let right = e.right.as_deref().map(super::build::skip_collate);
            let ri = right.and_then(|r| might_be_indexed(a.p.db, a.src, r, op));
            (li, ri, right.is_some_and(|r| r.has(ep::FIXED_COL)))
        };
        if let Some((c, col)) = left_ix {
            let t = &mut wc.a[idx_term];
            t.left_cursor = c;
            t.left_column = col;
            t.e_operator = operator_mask(op) & op_mask;
        }
        if op == tk::IS {
            wc.a[idx_term].set_flags(term::IS);
        }
        if let (Some((c, col)), false) = (right_ix, right_fixed) {
            let mut e_extra_op = 0;
            let target;
            if wc.a[idx_term].left_cursor >= 0 {
                let dup = super::expr::expr_dup(&wc.a[idx_term].expr);
                let i_new = clause_insert(wc, dup, term::VIRTUAL | term::DYNAMIC, None);
                mark_term_as_child(wc, i_new, idx_term);
                if op == tk::IS {
                    wc.a[i_new].set_flags(term::IS);
                }
                wc.a[idx_term].set_flags(term::COPIED);
                if term_is_equivalence(a.p, &wc.a[i_new].expr, a.src) {
                    wc.a[idx_term].e_operator |= wo::EQUIV;
                    e_extra_op = wo::EQUIV;
                }
                target = i_new;
            } else {
                target = idx_term;
            }
            let mut ex = std::mem::replace(&mut wc.a[target].expr, Box::new(Expr::new(0)));
            expr_commute(a.p, &mut ex);
            let new_op = ex.op;
            wc.a[target].expr = ex;
            let t = &mut wc.a[target];
            t.left_cursor = c;
            t.left_column = col;
            t.prereq_right = prereq_left | extra_right;
            t.prereq_all = prereq_all;
            t.e_operator = (operator_mask(new_op) + e_extra_op) & op_mask;
        } else if op == tk::ISNULL && !wc.a[idx_term].expr.has(ep::OUTER_ON) && {
            let e = &wc.a[idx_term].expr;
            let left = super::build::skip_collate(e.left.as_deref().expect("an operand"));
            !expr_can_be_null(a.p.db, left)
        } {
            let t = &mut wc.a[idx_term];
            t.expr.op = tk::TRUEFALSE;
            t.expr.token = Some(b"false".to_vec());
            t.expr.flags |= ep::IS_FALSE;
            t.prereq_all = 0;
            t.e_operator = 0;
        }
    } else if op == tk::BETWEEN && wc.op == tk::AND {
        for (i, o) in [tk::GE, tk::LE].into_iter().enumerate() {
            let (l, r, base) = {
                let e = &wc.a[idx_term].expr;
                (
                    super::expr::expr_dup(e.left.as_deref().expect("an operand")),
                    super::expr::expr_dup(
                        e.list().expect("bounds").a[i]
                            .expr
                            .as_deref()
                            .expect("a bound"),
                    ),
                    Expr {
                        flags: e.flags,
                        w: e.w,
                        ..Expr::new(0)
                    },
                )
            };
            let mut new = super::expr::p_expr(a.p, o, Some(l), Some(r));
            transfer_join_markings(&mut new, &base);
            let i_new = clause_insert(wc, new, term::VIRTUAL | term::DYNAMIC, None);
            expr_analyze(a, wc, i_new);
            mark_term_as_child(wc, i_new, idx_term);
        }
    } else if op == tk::OR && !wc.a[idx_term].expr.has(ep::COLLATE) {
        analyze_or_term(a, wc, idx_term);
    } else if op == tk::NOTNULL {
        let ok = {
            let e = &wc.a[idx_term].expr;
            let l = e.left.as_deref().expect("an operand");
            l.op == tk::COLUMN && l.i_column >= 0 && !e.has(ep::OUTER_ON)
        };
        if ok {
            let l = super::expr::expr_dup(wc.a[idx_term].expr.left.as_deref().expect("an operand"));
            let (cur, col) = (l.i_table, i32::from(l.i_column));
            let null = super::expr::expr_alloc(tk::NULL, None, false);
            let new = super::expr::p_expr(a.p, tk::GT, Some(l), Some(null));
            let i_new = clause_insert(wc, new, term::VIRTUAL | term::DYNAMIC | term::VNULL, None);
            {
                let t = &mut wc.a[i_new];
                t.prereq_right = 0;
                t.left_cursor = cur;
                t.left_column = col;
                t.e_operator = wo::GT;
            }
            mark_term_as_child(wc, i_new, idx_term);
            wc.a[idx_term].set_flags(term::COPIED);
            wc.a[i_new].prereq_all = wc.a[idx_term].prereq_all;
        }
    } else if op == tk::FUNCTION && wc.op == tk::AND {
        if let Some((str1, mut is_complete, no_case)) = is_like_or_glob(a.p, &wc.a[idx_term].expr) {
            let mut s1 = str1.token.clone().unwrap_or_default();
            let mut s2 = s1.clone();
            if no_case {
                wc.a[idx_term].set_flags(term::LIKE);
                for i in 0..s1.len() {
                    let c = s1[i];
                    s1[i] = c.to_ascii_uppercase();
                    s2[i] = c.to_ascii_lowercase();
                }
            }
            if let Some(mut k) = s2.len().checked_sub(1) {
                if no_case {
                    if s2[k] == b'A' - 1 {
                        is_complete = false;
                    }
                    s2[k] = s2[k].to_ascii_lowercase();
                }
                while s2[k] == 0xBF && k > 0 {
                    s2[k] = 0x80;
                    k -= 1;
                }
                s2[k] = s2[k].wrapping_add(1);
            }
            let coll: &[u8] = if no_case { b"NOCASE" } else { b"BINARY" };
            let wt = term::LIKEOPT | term::VIRTUAL | term::DYNAMIC;
            let (left, base) = {
                let e = &wc.a[idx_term].expr;
                (
                    e.list().expect("arguments").a[1]
                        .expr
                        .as_deref()
                        .expect("an operand")
                        .clone(),
                    Expr {
                        flags: e.flags,
                        w: e.w,
                        ..Expr::new(0)
                    },
                )
            };
            let mut news = Vec::new();
            for (o, s) in [(tk::GE, s1), (tk::LT, s2)] {
                let l = super::resolve::add_collate_string(a.p, super::expr::expr_dup(&left), coll);
                let r = super::expr::expr(tk::STRING, Some(&s));
                let mut new = super::expr::p_expr(a.p, o, Some(l), Some(r));
                transfer_join_markings(&mut new, &base);
                news.push(clause_insert(wc, new, wt, None));
            }
            expr_analyze(a, wc, news[0]);
            expr_analyze(a, wc, news[1]);
            if is_complete {
                mark_term_as_child(wc, news[0], idx_term);
                mark_term_as_child(wc, news[1], idx_term);
            }
        }
    }
    // Row values.
    let (op, n_left, n_right, both_select) = {
        let e = &wc.a[idx_term].expr;
        match (e.left.as_deref(), e.right.as_deref()) {
            (Some(l), Some(r)) => (
                e.op,
                super::exprcode::expr_vector_size(l),
                super::exprcode::expr_vector_size(r),
                l.has(ep::X_IS_SELECT) && r.has(ep::X_IS_SELECT),
            ),
            _ => (e.op, 0, 0, true),
        }
    };
    if (op == tk::EQ || op == tk::IS)
        && n_left > 1
        && n_right == n_left
        && !both_select
        && wc.op == tk::AND
    {
        for i in 0..n_left {
            let (l, r, base) = {
                let e = wc.a[idx_term].expr.clone();
                let l = super::expr::for_vector_field(
                    a.p,
                    e.left.as_deref().expect("an operand"),
                    i,
                    n_left,
                );
                let r = super::expr::for_vector_field(
                    a.p,
                    e.right.as_deref().expect("an operand"),
                    i,
                    n_left,
                );
                (l, r, e)
            };
            let mut new = super::expr::p_expr(a.p, op, Some(l), Some(r));
            transfer_join_markings(&mut new, &base);
            let i_new = clause_insert(wc, new, term::DYNAMIC | term::SLICE, None);
            expr_analyze(a, wc, i_new);
        }
        let t = &mut wc.a[idx_term];
        t.set_flags(term::CODED | term::VIRTUAL);
        t.e_operator = wo::ROWVAL;
    } else if op == tk::IN && wc.a[idx_term].i_field == 0 && wc.op == tk::AND && {
        let t = &wc.a[idx_term];
        let e = &t.expr;
        e.left.as_deref().is_some_and(|l| l.op == tk::VECTOR)
            && e.select().is_some_and(|s| {
                (s.prior.is_none() || s.sel_flags & sf::VALUES != 0)
                    && s.win.is_empty()
                    && s.sel_flags & sf::MIN_MAX_AGG == 0
                    && s.e_list.as_ref().map_or(0, |l| l.a.len()) <= 255
            })
    } {
        let n = super::exprcode::expr_vector_size(
            wc.a[idx_term].expr.left.as_deref().expect("an operand"),
        );
        for i in 0..n {
            let e = wc.a[idx_term].expr.clone();
            let i_new = clause_insert(wc, e, term::VIRTUAL | term::SLICE, None);
            wc.a[i_new].i_field = i as i32 + 1;
            expr_analyze(a, wc, i_new);
            mark_term_as_child(wc, i_new, idx_term);
        }
    } else if wc.op == tk::AND {
        // A WO_AUX term for each "column OP expr" whose OP is one virtual
        // tables are told of (MATCH, LIKE, GLOB, REGEXP, !=, IS NOT, NOT
        // NULL, or a function the table overloads).
        let (res, op2, left, right) = is_auxiliary_vtab_operator(a.p, &wc.a[idx_term].expr);
        let (mut left, mut right) = (left, right);
        for _ in 0..res {
            let prereq_expr = expr_usage(a.mask, right.as_ref());
            let prereq_column = expr_usage(a.mask, left.as_ref());
            if prereq_expr & prereq_column == 0 {
                let rd = right.as_ref().map(|r| Box::new(r.clone()));
                let mut new = super::expr::p_expr(a.p, tk::MATCH, None, rd);
                let base = &wc.a[idx_term].expr;
                if base.has(ep::OUTER_ON) {
                    new.flags |= ep::OUTER_ON;
                    new.w = base.w;
                }
                let i_new = clause_insert(wc, new, term::VIRTUAL | term::DYNAMIC, None);
                let l = left.as_ref().expect("a column");
                let t = &mut wc.a[i_new];
                t.prereq_right = prereq_expr | extra_right;
                t.left_cursor = l.i_table;
                t.left_column = i32::from(l.i_column);
                t.e_operator = wo::AUX;
                t.e_match_op = op2;
                mark_term_as_child(wc, i_new, idx_term);
                wc.a[idx_term].set_flags(term::COPIED);
                wc.a[i_new].prereq_all = wc.a[idx_term].prereq_all;
            }
            std::mem::swap(&mut left, &mut right);
        }
    }
    wc.a[idx_term].prereq_right |= extra_right;
}

/// `sqlite3WhereSplit`: the terms of `e` split on `op` (copies; each with
/// where it came from in `e` if `origin` is given).
pub fn where_split(wc: &mut WhereClause, e: &Expr, op: u8, origin: Option<Vec<Step>>) {
    wc.op = op;
    let path = skip_collate_and_likely_path(e);
    let mut e2 = e;
    for s in &path {
        e2 = match s {
            Step::Left => e2.left.as_deref().expect("an operand"),
            Step::List(i) => e2.list().expect("a list").a[usize::from(*i)]
                .expr
                .as_deref()
                .expect("an item"),
            Step::Right => unreachable!(),
        };
    }
    if e2.op != op {
        clause_insert(wc, Box::new(e.clone()), 0, origin);
    } else {
        let sub = |s: Step| {
            origin.as_ref().map(|o| {
                let mut o = o.clone();
                o.extend(path.iter().copied());
                o.push(s);
                o
            })
        };
        where_split(
            wc,
            e2.left.as_deref().expect("an operand"),
            op,
            sub(Step::Left),
        );
        where_split(
            wc,
            e2.right.as_deref().expect("an operand"),
            op,
            sub(Step::Right),
        );
    }
}

/// `sqlite3WhereExprUsageNN`
pub fn expr_usage_nn(m: &WhereMaskSet, e: &Expr) -> Bitmask {
    if e.op == tk::COLUMN && !e.has(ep::FIXED_COL) {
        return m.get_mask(e.i_table);
    }
    if e.has(ep::TOKEN_ONLY | ep::LEAF) {
        return 0;
    }
    // sqlite3WhereExprUsageFull
    let mut mask = if e.op == tk::IF_NULL_ROW {
        m.get_mask(e.i_table)
    } else {
        0
    };
    if let Some(l) = e.left.as_deref() {
        mask |= expr_usage_nn(m, l);
    }
    if let Some(r) = e.right.as_deref() {
        mask |= expr_usage_nn(m, r);
    } else {
        match &e.x {
            ExprX::Select(s) => {
                if e.has(ep::VAR_SELECT) {
                    m.b_var_select.set(true);
                }
                mask |= select_usage(m, s);
            }
            ExprX::List(l) => mask |= list_usage(m, Some(l)),
            ExprX::None => {}
        }
    }
    if (e.op == tk::FUNCTION || e.op == tk::AGG_FUNCTION) && e.has(ep::WIN_FUNC) {
        if let Some(w) = e.win() {
            mask |= list_usage(m, w.partition.as_deref());
            mask |= list_usage(m, w.order_by.as_deref());
            mask |= expr_usage(m, w.filter.as_deref());
        }
    }
    mask
}

/// `sqlite3WhereExprUsage`
pub fn expr_usage(m: &WhereMaskSet, e: Option<&Expr>) -> Bitmask {
    e.map_or(0, |e| expr_usage_nn(m, e))
}

/// `sqlite3WhereExprListUsage`
pub fn list_usage(m: &WhereMaskSet, l: Option<&ExprList>) -> Bitmask {
    list_exprs(l).fold(0, |a, e| a | expr_usage_nn(m, e))
}

/// `sqlite3WhereExprAnalyze`: the terms, from the last.
pub fn where_expr_analyze(a: &mut Analysis, wc: &mut WhereClause) {
    for i in (0..wc.a.len()).rev() {
        expr_analyze(a, wc, i);
    }
}

/// `ExprIsVtab`: a column of a virtual table.
fn expr_is_vtab(p: &Parse, e: &Expr) -> bool {
    e.op == tk::COLUMN
        && match &e.y {
            super::ast::ExprY::Tab(t) => with_tab(p.db, t, |t| t.is_virtual()).unwrap_or(false),
            _ => false,
        }
}

/// `isAuxiliaryVtabOperator`: how many auxiliary terms `e` makes (0, 1 or
/// 2), with the operator and the column and value operands (swapped for
/// the second).
fn is_auxiliary_vtab_operator(p: &mut Parse, e: &Expr) -> (i32, u8, Option<Expr>, Option<Expr>) {
    if e.op == tk::FUNCTION {
        let Some(l) = e.list().filter(|l| l.a.len() == 2) else {
            return (0, 0, None, None);
        };
        let a0 = l.a[0].expr.as_deref().expect("an argument");
        let a1 = l.a[1].expr.as_deref().expect("an argument");
        if expr_is_vtab(p, a1) {
            let i = super::where_::like_operator(e.token.as_deref().unwrap_or(b""));
            if i != 0 {
                return (1, i, Some(a1.clone()), Some(a0.clone()));
            }
        }
        if expr_is_vtab(p, a0) {
            let vt = match &a0.y {
                super::ast::ExprY::Tab(t) => {
                    with_tab(p.db, t, |t| super::vtab::get_vtable(p.db, t)).flatten()
                }
                _ => None,
            };
            if let Some(vt) = vt {
                let name = e.token.clone().unwrap_or_default().to_ascii_lowercase();
                let found = vt.lock().ok().and_then(|v| v.find_function(2, &name));
                if let Some((i, _)) = found {
                    if i >= i32::from(crate::vtab::constraint_op::FUNCTION) {
                        return (1, i as u8, Some(a0.clone()), Some(a1.clone()));
                    }
                }
            }
        }
        (0, 0, None, None)
    } else if e.op == tk::NE || e.op == tk::ISNOT || e.op == tk::NOTNULL {
        let mut res = 0;
        let mut left = e.left.as_deref().cloned();
        let mut right = e.right.as_deref().cloned();
        if left.as_ref().is_some_and(|l| expr_is_vtab(p, l)) {
            res += 1;
        }
        if right.as_ref().is_some_and(|r| expr_is_vtab(p, r)) {
            res += 1;
            std::mem::swap(&mut left, &mut right);
        }
        use crate::vtab::constraint_op as cop;
        let op2 = match e.op {
            tk::NE => cop::NE,
            tk::ISNOT => cop::ISNOT,
            _ => cop::ISNOTNULL,
        };
        (res, op2, left, right)
    } else {
        (0, 0, None, None)
    }
}
