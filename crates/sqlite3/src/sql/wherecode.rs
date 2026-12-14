//! The code of each loop (`wherecode.c`): the scans, seeks and range
//! tests a loop chosen by the planner needs, and the WHERE terms left to
//! test in its body.

use super::ast::{ep, jt, Expr, ExprX};
use super::codegen::JUMPIFNULL;
use super::exprcode::{expr_code, expr_code_target, expr_code_temp, if_false};
use super::parse::Parse;
use super::schema::{Index, Table};
use super::tk;
use super::where_::*;
use super::whereint::*;
use crate::connection::opt;
use crate::vdbe::mem::aff;
use crate::vdbe::opcodes::op;
use crate::vdbe::program::P4;

/// `explainIndexColumnName`
fn index_column_name(tab: &Table, idx: &Index, i: usize) -> Vec<u8> {
    let c = i32::from(idx.ai_column[i]);
    if c == XN_EXPR {
        b"<expr>".to_vec()
    } else if c == XN_ROWID {
        b"rowid".to_vec()
    } else {
        tab.cols[c as usize].name.clone()
    }
}

/// `explainAppendTerm`
fn append_term(
    s: &mut Vec<u8>,
    tab: &Table,
    idx: &Index,
    n_term: usize,
    i_term: usize,
    b_and: bool,
    z_op: u8,
) {
    if b_and {
        s.extend_from_slice(b" AND ");
    }
    if n_term > 1 {
        s.push(b'(');
    }
    for i in 0..n_term {
        if i > 0 {
            s.push(b',');
        }
        s.extend(index_column_name(tab, idx, i_term + i));
    }
    if n_term > 1 {
        s.push(b')');
    }
    s.push(z_op);
    if n_term > 1 {
        s.push(b'(');
    }
    for i in 0..n_term {
        if i > 0 {
            s.push(b',');
        }
        s.push(b'?');
    }
    if n_term > 1 {
        s.push(b')');
    }
}

/// `explainIndexRange`
fn index_range(s: &mut Vec<u8>, tab: &Table, idx: &Index, l: &WhereLoop) {
    let n_eq = usize::from(l.n_eq);
    let n_skip = usize::from(l.n_skip);
    if n_eq == 0 && l.flags() & (ws::BTM_LIMIT | ws::TOP_LIMIT) == 0 {
        return;
    }
    s.extend_from_slice(b" (");
    for i in 0..n_eq {
        let z = index_column_name(tab, idx, i);
        if i > 0 {
            s.extend_from_slice(b" AND ");
        }
        if i >= n_skip {
            s.extend(z);
            s.extend_from_slice(b"=?");
        } else {
            s.extend_from_slice(b"ANY(");
            s.extend(z);
            s.push(b')');
        }
    }
    let j = n_eq;
    let mut b_and = n_eq > 0;
    if l.flags() & ws::BTM_LIMIT != 0 {
        append_term(s, tab, idx, usize::from(l.n_btm), j, b_and, b'>');
        b_and = true;
    }
    if l.flags() & ws::TOP_LIMIT != 0 {
        append_term(s, tab, idx, usize::from(l.n_top), j, b_and, b'<');
    }
    s.push(b')');
}

/// The text of `sqlite3WhereAddExplainText`.
fn explain_text(wi: &WhereInfo, i_level: usize, wctrl: u16) -> Vec<u8> {
    let lv = &wi.levels[i_level];
    let it = &wi.ctx.src.a[lv.i_from];
    let tab = &wi.ctx.tabs[lv.i_from];
    let l = &lv.wloop;
    let flags = l.flags();
    let is_search = flags & (ws::BTM_LIMIT | ws::TOP_LIMIT) != 0
        || (flags & ws::VIRTUALTABLE == 0 && l.n_eq > 0)
        || wctrl & (super::selectcode::wf::ORDERBY_MIN | super::selectcode::wf::ORDERBY_MAX) != 0;
    let mut s: Vec<u8> = Vec::new();
    s.extend_from_slice(if is_search { b"SEARCH " } else { b"SCAN " });
    match &it.z_alias {
        Some(a) => s.extend_from_slice(a),
        None => s.extend(super::select::src_item_name(it)),
    }
    if it.fg.from_exists {
        s.extend_from_slice(b" EXISTS");
    }
    if flags & (ws::IPK | ws::VIRTUALTABLE) == 0 {
        let idx = wi.level_index(lv);
        let fmt: Option<Vec<u8>> = match idx {
            Some(x) if !tab.has_rowid() && x.is_primary_key() => {
                is_search.then(|| b"PRIMARY KEY".to_vec())
            }
            _ if flags & ws::PARTIALIDX != 0 => Some(b"AUTOMATIC PARTIAL COVERING INDEX".to_vec()),
            _ if flags & ws::AUTO_INDEX != 0 => Some(b"AUTOMATIC COVERING INDEX".to_vec()),
            Some(x) if flags & (ws::IDX_ONLY | ws::EXPRIDX) != 0 => {
                let mut v = b"COVERING INDEX ".to_vec();
                v.extend_from_slice(&x.name);
                Some(v)
            }
            Some(x) => {
                let mut v = b"INDEX ".to_vec();
                v.extend_from_slice(&x.name);
                Some(v)
            }
            None => None,
        };
        if let Some(f) = fmt {
            s.extend_from_slice(b" USING ");
            s.extend(f);
            if let Some(x) = idx {
                index_range(&mut s, tab, x, l);
            }
        }
    } else if flags & ws::IPK != 0 && flags & ws::CONSTRAINT != 0 {
        s.extend_from_slice(b" USING INTEGER PRIMARY KEY (rowid");
        let c = if flags & (ws::COLUMN_EQ | ws::COLUMN_IN) != 0 {
            b'='
        } else if flags & ws::BOTH_LIMIT == ws::BOTH_LIMIT {
            s.extend_from_slice(b">? AND rowid");
            b'<'
        } else if flags & ws::BTM_LIMIT != 0 {
            b'>'
        } else {
            b'<'
        };
        s.push(c);
        s.extend_from_slice(b"?)");
    } else if flags & ws::VIRTUALTABLE != 0 {
        s.extend_from_slice(b" VIRTUAL TABLE INDEX ");
        let vl = l.vtab.as_deref().cloned().unwrap_or_default();
        if vl.b_idx_num_hex {
            s.extend_from_slice(format!("0x{:x}:", vl.idx_num).as_bytes());
        } else {
            s.extend_from_slice(format!("{}:", vl.idx_num).as_bytes());
        }
        s.extend_from_slice(vl.idx_str.as_deref().unwrap_or(b""));
    }
    if it.fg.jointype & jt::LEFT != 0 {
        s.extend_from_slice(b" LEFT-JOIN");
    }
    s
}

/// `sqlite3WhereAddExplainText`: rewrites the text of the OP_Explain at
/// `addr`, if there is one, for level `i_level`.
pub fn add_explain_text(p: &mut Parse, wi: &WhereInfo, i_level: usize, addr: i32) {
    if addr < 0 || p.vdbe().get_op(addr).opcode != op::EXPLAIN {
        return;
    }
    let text = explain_text(wi, i_level, wi.ctx.wctrl);
    p.vdbe().get_op(addr).p4 = P4::Str(text);
}

/// `sqlite3WhereExplainOneScan`
pub fn explain_one_scan(p: &mut Parse, wi: &WhereInfo, i_level: usize, wctrl: u16) -> i32 {
    let lv = &wi.levels[i_level];
    if lv.wloop.flags() & ws::MULTI_OR != 0 || wctrl & wf2::OR_SUBCLAUSE != 0 {
        return 0;
    }
    let text = explain_text(wi, i_level, wctrl);
    let r_run = lv.wloop.r_run;
    let v = p.vdbe();
    if v.explain != 2 && !v.explain_always {
        return 0;
    }
    let parent = v.addr_explain;
    let addr = v.current_addr();
    let ret = v.add_op3(op::EXPLAIN, addr, parent, i32::from(r_run));
    v.change_p4(-1, P4::Str(text));
    ret
}

/// `disableTerm`
pub fn disable_term(wi: &mut WhereInfo, i_level: usize, t: usize) {
    let lv_left = wi.levels[i_level].i_left_join;
    let not_ready = wi.levels[i_level].not_ready;
    let wc = &mut wi.ctx.wc;
    let mut t = t;
    let mut n_loop = 0;
    loop {
        let term = &wc.a[t];
        if term.flags() & term::CODED != 0
            || !(lv_left == 0 || term.expr.has(ep::OUTER_ON))
            || not_ready & term.prereq_all != 0
        {
            break;
        }
        if n_loop > 0 && term.flags() & term::LIKE != 0 {
            term.set_flags(term::LIKECOND);
        } else {
            term.set_flags(term::CODED);
        }
        if term.i_parent < 0 {
            break;
        }
        t = term.i_parent as usize;
        wc.a[t].n_child -= 1;
        if wc.a[t].n_child != 0 {
            break;
        }
        n_loop += 1;
    }
}

/// `codeApplyAffinity`
fn code_apply_affinity(p: &mut Parse, base: i32, n: i32, z_aff: Option<&[u8]>) {
    let Some(z) = z_aff else { return };
    let mut base = base;
    let mut n = n;
    let mut z = z;
    while n > 0 && z[0] <= aff::BLOB {
        n -= 1;
        base += 1;
        z = &z[1..];
    }
    while n > 1 && z[(n - 1) as usize] <= aff::BLOB {
        n -= 1;
    }
    if n > 0 {
        let s = z[..n as usize].to_vec();
        p.vdbe().add_op4(op::AFFINITY, base, n, 0, P4::Str(s));
    }
}

/// `sqlite3VectorFieldSubexpr`
fn vector_field_subexpr(v: &Expr, i: usize) -> &Expr {
    if super::exprcode::is_vector(v) {
        if v.op == tk::SELECT || v.op2 == tk::SELECT {
            return v
                .select()
                .and_then(|s| s.e_list.as_ref())
                .and_then(|l| l.a[i].expr.as_deref())
                .expect("a field");
        }
        return v
            .list()
            .and_then(|l| l.a[i].expr.as_deref())
            .expect("a field");
    }
    v
}

/// `sqlite3ExprNeedsNoAffinityChange`
pub fn needs_no_affinity_change(e: &Expr, a: u8) -> bool {
    if a == aff::BLOB {
        return true;
    }
    let mut e = e;
    let mut unary_minus = false;
    while e.op == tk::UPLUS || e.op == tk::UMINUS {
        if e.op == tk::UMINUS {
            unary_minus = true;
        }
        e = e.left.as_deref().expect("an operand");
    }
    let mut o = e.op;
    if o == tk::REGISTER {
        o = e.op2;
    }
    match o {
        tk::INTEGER | tk::FLOAT => a >= aff::NUMERIC,
        tk::STRING => !unary_minus && a == aff::TEXT,
        tk::BLOB => !unary_minus,
        tk::COLUMN => a >= aff::NUMERIC && e.i_column < 0,
        _ => false,
    }
}

/// `updateRangeAffinityStr`
fn update_range_affinity_str(p: &Parse, right: &Expr, n: usize, z_aff: &mut [u8]) {
    for (i, za) in z_aff.iter_mut().enumerate().take(n) {
        let x = vector_field_subexpr(right, i);
        if super::exprcode::compare_affinity(p, x, *za) == aff::BLOB
            || needs_no_affinity_change(x, *za)
        {
            *za = aff::BLOB;
        }
    }
}

/// The term a loop's term refers to (in the main clause).
fn lterm(wi: &WhereInfo, i_level: usize, j: usize) -> usize {
    usize::from(wi.levels[i_level].wloop.l_term[j].expect("a term").i)
}

/// Codes `f` on the expression of term `t` of the main clause.
fn with_term_expr<R>(wi: &mut WhereInfo, t: usize, f: impl FnOnce(&mut Box<Expr>) -> R) -> R {
    let mut e = std::mem::replace(&mut wi.ctx.wc.a[t].expr, Box::new(Expr::new(0)));
    let r = f(&mut e);
    wi.ctx.wc.a[t].expr = e;
    r
}

/// `adjustOrderByCol`
fn adjust_order_by_col(ob: Option<&mut super::ast::ExprList>, el: &super::ast::ExprList) {
    let Some(ob) = ob else { return };
    for it in &mut ob.a {
        let t = it.i_order_by_col;
        if t == 0 {
            continue;
        }
        it.i_order_by_col =
            el.a.iter()
                .position(|x| x.i_order_by_col == t)
                .map_or(0, |j| (j + 1) as u16);
    }
}

/// `removeUnindexableInClauseTerms`: a copy of the vector IN `x` with
/// only the fields `fields` (in that order) on both sides.
fn remove_unindexable_in_clause_terms(p: &mut Parse, x: &Expr, fields: &[usize]) -> Box<Expr> {
    let mut new = super::expr::expr_dup(x);
    let mut reordered = false;
    for (n, &f) in fields.iter().enumerate() {
        if f != n {
            reordered = true;
        }
    }
    if reordered {
        new.flags &= !ep::SUBRTN;
    }
    let ExprX::Select(sel) = &mut new.x else {
        unreachable!()
    };
    let mut cur: Option<&mut super::ast::Select> = Some(&mut **sel);
    while let Some(s) = cur {
        let mut orig = s.e_list.take().expect("a result set");
        let mut rhs = super::ast::ExprList::default();
        for &f in fields {
            let Some(e) = orig.a[f].expr.take() else {
                continue;
            };
            rhs.a.push(super::ast::ExprListItem {
                expr: Some(e),
                i_order_by_col: (f + 1) as u16,
                ..Default::default()
            });
        }
        p.n_select += 1;
        s.sel_id = p.n_select;
        adjust_order_by_col(s.order_by.as_deref_mut(), &rhs);
        adjust_order_by_col(s.group_by.as_deref_mut(), &rhs);
        for it in &mut rhs.a {
            it.i_order_by_col = 0;
        }
        s.e_list = Some(Box::new(rhs));
        cur = s.prior.as_deref_mut();
    }
    // The left side: the same fields of the vector.
    let left = new.left.take().expect("an operand");
    let mut left = *left;
    if let ExprX::List(l) = &mut left.x {
        let mut picked: Vec<Box<Expr>> = Vec::new();
        for &f in fields {
            if let Some(e) = l.a[f].expr.take() {
                picked.push(e);
            }
        }
        if picked.len() == 1 {
            new.left = picked.pop();
        } else {
            l.a = picked
                .into_iter()
                .map(|e| super::ast::ExprListItem {
                    expr: Some(e),
                    ..Default::default()
                })
                .collect();
            new.left = Some(Box::new(left));
        }
    } else {
        new.left = Some(Box::new(left));
    }
    new
}

/// `codeINTerm`
fn code_in_term(
    p: &mut Parse,
    wi: &mut WhereInfo,
    i_level: usize,
    t: usize,
    i_eq: usize,
    b_rev: bool,
    i_target: i32,
) {
    let mut b_rev = b_rev;
    let chain_id = |wi: &WhereInfo, j: usize| -> usize {
        let tr = wi.levels[i_level].wloop.l_term[j].expect("a term");
        let term = &wi.ctx.wc.a[usize::from(tr.i)];
        if term.flags() & term::SLICE != 0
            && term.i_field > 0
            && term.expr.op == tk::IN
            && term.i_parent >= 0
        {
            term.i_parent as usize
        } else {
            usize::from(tr.i)
        }
    };
    let my_id = {
        let term = &wi.ctx.wc.a[t];
        if term.flags() & term::SLICE != 0
            && term.i_field > 0
            && term.expr.op == tk::IN
            && term.i_parent >= 0
        {
            term.i_parent as usize
        } else {
            t
        }
    };
    {
        let lp = &wi.levels[i_level].wloop;
        if lp.flags() & ws::VIRTUALTABLE == 0 {
            if let Some(x) = wi.level_index(&wi.levels[i_level]) {
                if x.sort_order[i_eq] != 0 {
                    b_rev = !b_rev;
                }
            }
        }
    }
    for i in 0..i_eq {
        if wi.levels[i_level].wloop.l_term[i].is_some() && chain_id(wi, i) == my_id {
            disable_term(wi, i_level, t);
            return;
        }
    }
    let n_lterm = wi.levels[i_level].wloop.l_term.len();
    let n_eq = (i_eq..n_lterm)
        .filter(|&i| chain_id(wi, i) == my_id)
        .count();
    let multi = wi.ctx.wc.a[t]
        .expr
        .select()
        .is_some_and(|s| s.e_list.as_ref().map_or(0, |l| l.a.len()) != 1);
    let (e_type, i_tab, ai_map) = if multi {
        let fields: Vec<usize> = (i_eq..n_lterm)
            .filter(|&i| chain_id(wi, i) == my_id)
            .map(|i| {
                let tr = wi.levels[i_level].wloop.l_term[i].expect("a term");
                (wi.ctx.wc.a[usize::from(tr.i)].i_field - 1) as usize
            })
            .collect();
        let mut x_mod = remove_unindexable_in_clause_terms(p, &wi.ctx.wc.a[t].expr, &fields);
        if n_eq > 1 {
            let lp = &wi.levels[i_level].wloop;
            lp.set_flags(lp.flags() & !ws::IN_SEEKSCAN);
        }
        let (e_type, i_tab, _, ai_map) =
            super::exprcode::find_in_index(p, &mut x_mod, super::exprcode::in_index::LOOP, false);
        (e_type, i_tab, ai_map)
    } else {
        let (e_type, i_tab, _, ai_map) = with_term_expr(wi, t, |e| {
            super::exprcode::find_in_index(p, e, super::exprcode::in_index::LOOP, false)
        });
        (e_type, i_tab, ai_map)
    };
    if e_type == super::exprcode::in_index::INDEX_DESC {
        b_rev = !b_rev;
    }
    p.vdbe()
        .add_op2(if b_rev { op::LAST } else { op::REWIND }, i_tab, 0);
    let lv = &mut wi.levels[i_level];
    lv.wloop.add_flags(ws::IN_ABLE);
    if lv.in_loops.is_empty() {
        lv.addr_nxt = p.make_label();
    }
    if i_eq > 0 && lv.wloop.flags() & ws::IN_SEEKSCAN == 0 {
        lv.wloop.add_flags(ws::IN_EARLYOUT);
    }
    let mut i_map = 0;
    for i in i_eq..n_lterm {
        if chain_id(wi, i) != my_id {
            continue;
        }
        let i_out = i_target + i as i32 - i_eq as i32;
        let addr = if e_type == super::exprcode::in_index::ROWID {
            p.vdbe().add_op2(op::ROWID, i_tab, i_out)
        } else {
            let c = if multi { ai_map[i_map] } else { 0 };
            i_map += 1;
            p.vdbe().add_op3(op::COLUMN, i_tab, c, i_out)
        };
        p.vdbe().add_op1(op::IS_NULL, i_out);
        let mut inl = InLoop {
            addr_in_top: addr,
            ..Default::default()
        };
        if i == i_eq {
            inl.i_cur = i_tab;
            inl.e_end_loop_op = if b_rev { op::PREV } else { op::NEXT };
            if i_eq > 0 {
                inl.i_base = i_target - i as i32;
                inl.n_prefix = i as i32;
            }
        } else {
            inl.e_end_loop_op = op::NOOP;
        }
        wi.levels[i_level].in_loops.push(inl);
    }
    let lv = &wi.levels[i_level];
    if i_eq > 0 && lv.wloop.flags() & (ws::IN_SEEKSCAN | ws::VIRTUALTABLE) == 0 {
        let c = lv.i_idx_cur;
        p.vdbe().add_op3(op::SEEK_HIT, c, 0, i_eq as i32);
    }
}

/// `filterPullDown`: checks the Bloom filters of inner loops as early as
/// their keys are known.
fn filter_pull_down(
    p: &mut Parse,
    wi: &mut WhereInfo,
    i_level: usize,
    addr_nxt: i32,
    not_ready: Bitmask,
) {
    for il in i_level + 1..wi.levels.len() {
        let rf = wi.levels[il].reg_filter;
        if rf == 0 || wi.levels[il].wloop.n_skip != 0 {
            continue;
        }
        if wi.levels[il].wloop.prereq & not_ready != 0 {
            continue;
        }
        let saved_brk = wi.levels[il].addr_brk;
        wi.levels[il].addr_brk = addr_nxt;
        if wi.levels[il].wloop.flags() & ws::IPK != 0 {
            let t = lterm(wi, il, 0);
            let r = p.get_temp_reg();
            let r = code_equality_term(p, wi, il, t, 0, false, r);
            p.vdbe().add_op2(op::MUST_BE_INT, r, addr_nxt);
            p.vdbe().add_op4_int(op::FILTER, rf, addr_nxt, r, 1);
        } else {
            let n_eq = i32::from(wi.levels[il].wloop.n_eq);
            let (r1, aff) = code_all_equality_terms(p, wi, il, false, 0);
            code_apply_affinity(p, r1, n_eq, Some(&aff));
            p.vdbe().add_op4_int(op::FILTER, rf, addr_nxt, r1, n_eq);
        }
        wi.levels[il].reg_filter = 0;
        wi.levels[il].addr_brk = saved_brk;
    }
}

/// `codeEqualityTerm`
fn code_equality_term(
    p: &mut Parse,
    wi: &mut WhereInfo,
    i_level: usize,
    t: usize,
    i_eq: usize,
    b_rev: bool,
    i_target: i32,
) -> i32 {
    let o = wi.ctx.wc.a[t].expr.op;
    let i_reg = if o == tk::EQ || o == tk::IS {
        with_term_expr(wi, t, |e| {
            expr_code_target(p, e.right.as_deref_mut().expect("an operand"), i_target)
        })
    } else if o == tk::ISNULL {
        p.vdbe().add_op2(op::NULL, 0, i_target);
        i_target
    } else {
        code_in_term(p, wi, i_level, t, i_eq, b_rev, i_target);
        i_target
    };
    if wi.levels[i_level].wloop.flags() & ws::TRANSCONS == 0
        || wi.ctx.wc.a[t].e_operator & wo::EQUIV == 0
    {
        disable_term(wi, i_level, t);
    }
    i_reg
}

/// `codeAllEqualityTerms`: the first register, and the affinities.
fn code_all_equality_terms(
    p: &mut Parse,
    wi: &mut WhereInfo,
    i_level: usize,
    b_rev: bool,
    n_extra_reg: i32,
) -> (i32, Vec<u8>) {
    let lp = wi.levels[i_level].wloop.clone();
    let n_eq = usize::from(lp.n_eq);
    let n_skip = usize::from(lp.n_skip);
    let idx = wi
        .level_index(&wi.levels[i_level])
        .expect("an index")
        .clone();
    let tab = wi.ctx.tabs[wi.levels[i_level].i_from].clone();
    let reg_base = p.n_mem + 1;
    let n_reg = n_eq as i32 + n_extra_reg;
    p.n_mem += n_reg;
    let mut z_aff = index_affinity_str(&tab, &idx);
    if n_skip > 0 {
        let i_idx_cur = wi.levels[i_level].i_idx_cur;
        p.vdbe()
            .add_op3(op::NULL, 0, reg_base, reg_base + n_skip as i32 - 1);
        p.vdbe()
            .add_op1(if b_rev { op::LAST } else { op::REWIND }, i_idx_cur);
        let mut c = b"begin skip-scan on ".to_vec();
        c.extend_from_slice(&idx.name);
        p.vdbe().comment(c);
        let j = p.vdbe().add_op0(op::GOTO);
        let a = p.vdbe().add_op4_int(
            if b_rev { op::SEEK_LT } else { op::SEEK_GT },
            i_idx_cur,
            0,
            reg_base,
            n_skip as i32,
        );
        wi.levels[i_level].addr_skip = a;
        p.vdbe().jump_here(j);
        for j in 0..n_skip {
            p.vdbe()
                .add_op3(op::COLUMN, i_idx_cur, j as i32, reg_base + j as i32);
            p.vdbe().comment(index_column_name(&tab, &idx, j));
        }
    }
    #[allow(clippy::needless_range_loop)]
    for j in n_skip..n_eq {
        let t = lterm(wi, i_level, j);
        let r1 = code_equality_term(p, wi, i_level, t, j, b_rev, reg_base + j as i32);
        if r1 != reg_base + j as i32 {
            p.vdbe().add_op2(op::COPY, r1, reg_base + j as i32);
        }
        let term = &wi.ctx.wc.a[t];
        if term.e_operator & wo::IN != 0 {
            if term.expr.has(ep::X_IS_SELECT) {
                z_aff[j] = aff::BLOB;
            }
        } else if term.e_operator & wo::ISNULL == 0 {
            let right = term.expr.right.as_deref().expect("an operand");
            if term.flags() & term::IS == 0 && super::exprinfo::expr_can_be_null(p.db, right) {
                let brk = wi.levels[i_level].addr_brk;
                p.vdbe().add_op2(op::IS_NULL, reg_base + j as i32, brk);
            }
            if p.n_err == 0 {
                if super::exprcode::compare_affinity(p, right, z_aff[j]) == aff::BLOB {
                    z_aff[j] = aff::BLOB;
                }
                if needs_no_affinity_change(right, z_aff[j]) {
                    z_aff[j] = aff::BLOB;
                }
            }
        }
    }
    (reg_base, z_aff)
}

/// `whereLikeOptimizationStringFixup`
fn like_string_fixup(p: &mut Parse, wi: &WhereInfo, i_level: usize, t: usize) {
    if wi.ctx.wc.a[t].flags() & term::LIKEOPT != 0 {
        let c = wi.levels[i_level].i_like_rep_cntr;
        let o = p.vdbe().get_last_op();
        o.p3 = (c >> 1) as i32;
        o.p5 = (c & 1) as u16;
    }
}

/// `codeDeferredSeek`
fn code_deferred_seek(
    p: &mut Parse,
    wi: &mut WhereInfo,
    tab: &Table,
    idx: &Index,
    i_cur: i32,
    i_idx_cur: i32,
) {
    wi.b_deferred_seek = true;
    p.vdbe().add_op3(op::DEFERRED_SEEK, i_idx_cur, 0, i_cur);
    if wi.ctx.wctrl & (wf2::OR_SUBCLAUSE | wf2::RIGHT_JOIN) != 0 && p.write_mask == 0 {
        // Which index column holds each table column, for reading the
        // table's columns from the index.
        // (C's array starts with its length; P4::IntArray leaves it out.)
        let mut ai = vec![0u32; tab.cols.len()];
        for i in 0..usize::from(idx.n_column).saturating_sub(1) {
            let x1 = idx.ai_column[i];
            if x1 >= 0 {
                let x2 = tab.column_to_storage(x1);
                ai[x2 as usize] = i as u32 + 1;
            }
        }
        p.vdbe()
            .change_p4(-1, crate::vdbe::program::P4::IntArray(ai));
    }
}

/// `codeExprOrVector`
fn code_expr_or_vector(p: &mut Parse, e: &mut Expr, i_reg: i32, n_reg: usize) {
    if super::exprcode::is_vector(e) {
        if e.select().is_some() {
            let i_select = super::exprcode::code_subselect(p, e);
            p.vdbe()
                .add_op3(op::COPY, i_select, i_reg, n_reg as i32 - 1);
        } else if let ExprX::List(l) = &mut e.x {
            for i in 0..n_reg {
                expr_code(
                    p,
                    l.a[i].expr.as_deref_mut().expect("a field"),
                    i_reg + i as i32,
                );
            }
        }
    } else {
        expr_code(p, e, i_reg);
    }
}

/// `whereApplyPartialIndexConstraints`
fn apply_partial_index_constraints(truth: &Expr, i_tab_cur: i32, wc: &WhereClause) {
    let mut truth = truth;
    while truth.op == tk::AND {
        apply_partial_index_constraints(truth.left.as_deref().expect("an operand"), i_tab_cur, wc);
        truth = truth.right.as_deref().expect("an operand");
    }
    for t in &wc.a {
        if t.flags() & term::CODED != 0 {
            continue;
        }
        if super::exprinfo::expr_compare(Some(&t.expr), Some(truth), i_tab_cur) == 0 {
            t.set_flags(term::CODED);
        }
    }
}

/// `whereLoopIsOneRow`
fn loop_is_one_row(wi: &WhereInfo, i_level: usize) -> bool {
    let lp = &wi.levels[i_level].wloop;
    let idx = wi.level_index(&wi.levels[i_level]).expect("an index");
    if idx.on_error != 0 && lp.n_skip == 0 && lp.n_eq == idx.n_key_col {
        for j in 0..usize::from(lp.n_eq) {
            if wi.ctx.wc.a[lterm(wi, i_level, j)].e_operator & (wo::IS | wo::ISNULL) != 0 {
                return false;
            }
        }
        return true;
    }
    false
}

/// Case 5 of `sqlite3WhereCodeOneLoopStart`: two or more separately
/// indexed terms connected by OR, each run as its own WHERE loop.
#[allow(clippy::too_many_lines)]
fn code_multi_or(p: &mut Parse, wi: &mut WhereInfo, i_level: usize, i_cur: i32) {
    let i_cov_cur = p.n_tab;
    p.n_tab += 1;
    p.n_mem += 1;
    let reg_return = p.n_mem;
    let mut reg_rowset = 0;
    let mut reg_rowid = 0;
    let i_loop_body = p.make_label();
    let mut untested_terms = false;
    let i_from = wi.levels[i_level].i_from;
    let tab = wi.ctx.tabs[i_from].clone();
    let t = lterm(wi, i_level, 0);
    let or_wc = wi.ctx.wc.a[t].sub.as_deref().expect("an OR clause").clone();
    wi.levels[i_level].op = op::RETURN;
    wi.levels[i_level].p1 = reg_return;
    // The FROM clause of the sub-WHEREs: this table and those not ready.
    let n_level = wi.levels.len();
    let mut or_tab = super::ast::SrcList::default();
    if n_level > 1 || wi.ctx.src.a[i_from].fg.from_exists {
        let mut it0 = wi.ctx.src.a[i_from].clone();
        it0.fg.from_exists = false;
        or_tab.a.push(it0);
        for k in i_level + 1..n_level {
            or_tab.a.push(wi.ctx.src.a[wi.levels[k].i_from].clone());
        }
        or_tab.n_alloc = or_tab.a.len() as u32;
    } else {
        or_tab = wi.ctx.src.clone();
    }
    let duplicates_ok = wi.ctx.wctrl & wf2::DUPLICATES_OK != 0;
    let pk = if tab.has_rowid() {
        None
    } else {
        tab.primary_key_index().map(|i| tab.indexes[i].clone())
    };
    if !duplicates_ok {
        if let Some(pk) = &pk {
            reg_rowset = p.n_tab;
            p.n_tab += 1;
            p.vdbe()
                .add_op2(op::OPEN_EPHEMERAL, reg_rowset, i32::from(pk.n_key_col));
            p.set_p4_key_info(pk);
        } else {
            p.n_mem += 1;
            reg_rowset = p.n_mem;
            p.vdbe().add_op2(op::NULL, 0, reg_rowset);
        }
        p.n_mem += 1;
        reg_rowid = p.n_mem;
    }
    let i_ret_init = p.vdbe().add_op2(op::INTEGER, 0, reg_return);
    // (x1 OR x2 OR ...) AND y: y goes into each sub-WHERE.
    let mut and_expr: Option<Box<Expr>> = None;
    if wi.ctx.wc.a.len() > 1 {
        for it in 0..wi.ctx.wc.a.len() {
            if it == t {
                continue;
            }
            let x = &wi.ctx.wc.a[it];
            if x.flags() & (term::VIRTUAL | term::CODED | term::SLICE) != 0 {
                continue;
            }
            if x.e_operator & wo::ALL == 0 {
                continue;
            }
            if x.expr.has(ep::SUBQUERY) {
                continue;
            }
            if !expr_is_ready(wi, i_level, &x.expr) {
                continue;
            }
            let e = super::expr::expr_dup(&wi.ctx.wc.a[it].expr);
            and_expr = super::expr::expr_and(p, and_expr, Some(e));
        }
        if and_expr.is_some() {
            and_expr = Some(super::expr::p_expr(p, tk::AND, None, and_expr));
        }
    }
    p.explain_qp(true, "MULTI-INDEX OR");
    let mut cov: Option<IdxRef> = None;
    let n_or = or_wc.a.len();
    for ii in 0..n_or {
        let ot = &or_wc.a[ii];
        if !(ot.left_cursor == i_cur || ot.e_operator & wo::AND != 0) {
            continue;
        }
        let or_expr = super::expr::expr_dup(&ot.expr);
        let full = match &and_expr {
            Some(a) => {
                let mut a = a.clone();
                a.left = Some(or_expr);
                a
            }
            None => or_expr,
        };
        p.explain_qp(true, format!("INDEX {}", ii + 1));
        let r = super::where_::where_begin(
            p,
            or_tab.clone(),
            Some(&full),
            None,
            None,
            None,
            None,
            wf2::OR_SUBCLAUSE,
            i_cov_cur,
        );
        if let Ok(sub) = r {
            explain_one_scan(p, &sub, 0, 0);
            let mut jmp1 = 0;
            if !duplicates_ok {
                let i_set = if ii == n_or - 1 { -1 } else { ii as i32 };
                if let Some(pk) = &pk {
                    let n_pk = i32::from(pk.n_key_col);
                    let r = p.get_temp_range(n_pk);
                    for i_pk in 0..n_pk as usize {
                        let c = i32::from(pk.ai_column[i_pk]);
                        super::exprcode::code_get_column_of_table(
                            p,
                            &tab,
                            i_cur,
                            c,
                            r + i_pk as i32,
                        );
                    }
                    if i_set != 0 {
                        jmp1 = p.vdbe().add_op4_int(op::FOUND, reg_rowset, 0, r, n_pk);
                    }
                    if i_set >= 0 {
                        p.vdbe().add_op3(op::MAKE_RECORD, r, n_pk, reg_rowid);
                        p.vdbe()
                            .add_op4_int(op::IDX_INSERT, reg_rowset, reg_rowid, r, n_pk);
                        if i_set != 0 {
                            p.vdbe().change_p5(0x10);
                        }
                    }
                    p.release_temp_range(r, n_pk);
                } else {
                    super::exprcode::code_get_column_of_table(p, &tab, i_cur, -1, reg_rowid);
                    jmp1 = p
                        .vdbe()
                        .add_op4_int(op::ROW_SET_TEST, reg_rowset, 0, reg_rowid, i_set);
                }
            }
            p.vdbe().add_op2(op::GOSUB, reg_return, i_loop_body);
            if jmp1 != 0 {
                p.vdbe().jump_here(jmp1);
            }
            if sub.untested_terms {
                untested_terms = true;
            }
            let sl = &sub.levels[0].wloop;
            let ok = sl.flags() & ws::INDEXED != 0
                && (ii == 0 || cov.as_ref().is_some_and(|c| c.same(&sl.index)))
                && (tab.has_rowid()
                    || !sub
                        .level_index(&sub.levels[0])
                        .is_some_and(Index::is_primary_key));
            cov = if ok { Some(sl.index.clone()) } else { None };
            if sub.b_deferred_seek {
                wi.b_deferred_seek = true;
            }
            super::where_::where_end(p, sub);
            p.explain_pop();
        }
    }
    p.explain_pop();
    if cov.is_some() {
        wi.levels[i_level].i_idx_cur = i_cov_cur;
    }
    wi.levels[i_level].covering_idx = cov;
    let a = p.current_addr();
    p.vdbe().change_p1(i_ret_init, a);
    let brk = wi.levels[i_level].addr_brk;
    p.vdbe().goto(brk);
    p.resolve_label(i_loop_body);
    wi.levels[i_level].p2 = p.current_addr();
    if !untested_terms {
        disable_term(wi, i_level, t);
    }
}

/// `whereExprIsReady`
fn expr_is_ready(wi: &WhereInfo, i_level: usize, e: &Expr) -> bool {
    let lv = &wi.levels[i_level];
    let jtype = wi.ctx.src.a[lv.i_from].fg.jointype;
    if jtype & (jt::LEFT | jt::LTORJ | jt::RIGHT) != 0 {
        if !e.has(ep::OUTER_ON | ep::INNER_ON) || (jtype & jt::LEFT != 0 && !e.has(ep::OUTER_ON)) {
            return false;
        }
        let m = wi.ctx.mask.get_mask(e.w);
        if m & lv.not_ready != 0 {
            return false;
        }
    }
    true
}

/// `sqlite3WhereCodeOneLoopStart`
#[allow(clippy::too_many_lines)]
pub fn code_one_loop_start(
    p: &mut Parse,
    wi: &mut WhereInfo,
    i_level: usize,
    not_ready: Bitmask,
) -> Bitmask {
    let i_from = wi.levels[i_level].i_from;
    let i_cur = wi.ctx.src.a[i_from].i_cursor;
    let jointype = wi.ctx.src.a[i_from].fg.jointype;
    wi.levels[i_level].not_ready = not_ready & !wi.ctx.mask.get_mask(i_cur);
    let b_rev = (wi.rev_mask >> i_level) & 1 != 0;
    let addr_brk = wi.levels[i_level].addr_brk;
    wi.levels[i_level].addr_nxt = addr_brk;
    let addr_cont = p.make_label();
    wi.levels[i_level].addr_cont = addr_cont;
    let mut omit_idx: Option<Index> = None;
    let tab = wi.ctx.tabs[i_from].clone();
    if i_from > 0 && jointype & jt::LEFT != 0 {
        p.n_mem += 1;
        let r = p.n_mem;
        wi.levels[i_level].i_left_join = r;
        p.vdbe().add_op2(op::INTEGER, 0, r);
        p.vdbe().comment("init LEFT JOIN match flag");
        if wi.ctx.src.a[i_from].fg.via_coroutine {
            p.vdbe().add_op2(op::NULL_ROW, i_cur, 1);
        }
    }
    let flags = wi.levels[i_level].wloop.flags();
    if wi.ctx.src.a[i_from].fg.via_coroutine {
        let (reg_yield, addr_fill) = match &wi.ctx.src.a[i_from].u4 {
            super::ast::SrcU4::Subq(q) => (q.reg_return, q.addr_fill_sub),
            _ => (0, 0),
        };
        p.vdbe()
            .add_op3(op::INIT_COROUTINE, reg_yield, 0, addr_fill);
        let a = p.vdbe().add_op2(op::YIELD, reg_yield, addr_brk);
        let mut c = b"next row of ".to_vec();
        c.extend_from_slice(&tab.name);
        p.vdbe().comment(c);
        let lv = &mut wi.levels[i_level];
        lv.p2 = a;
        lv.op = op::GOTO;
    } else if flags & ws::VIRTUALTABLE != 0 {
        code_vtab_loop(p, wi, i_level, i_cur, b_rev);
    } else if flags & ws::IPK != 0 && flags & (ws::COLUMN_IN | ws::COLUMN_EQ) != 0 {
        let t = lterm(wi, i_level, 0);
        p.n_mem += 1;
        let i_release = p.n_mem;
        let i_rowid = code_equality_term(p, wi, i_level, t, 0, b_rev, i_release);
        if i_rowid != i_release {
            p.release_temp_reg(i_release);
        }
        let addr_nxt = wi.levels[i_level].addr_nxt;
        let rf = wi.levels[i_level].reg_filter;
        if rf != 0 {
            p.vdbe().add_op2(op::MUST_BE_INT, i_rowid, addr_nxt);
            p.vdbe().add_op4_int(op::FILTER, rf, addr_nxt, i_rowid, 1);
            filter_pull_down(p, wi, i_level, addr_nxt, not_ready);
        }
        p.vdbe().add_op3(op::SEEK_ROWID, i_cur, addr_nxt, i_rowid);
        wi.levels[i_level].op = op::NOOP;
    } else if flags & ws::IPK != 0 && flags & ws::COLUMN_RANGE != 0 {
        let mut test_op = op::NOOP;
        let mut mem_end_value = 0;
        let mut j = 0;
        let mut start: Option<usize> = None;
        let mut end: Option<usize> = None;
        if flags & ws::BTM_LIMIT != 0 {
            start = Some(lterm(wi, i_level, j));
            j += 1;
        }
        if flags & ws::TOP_LIMIT != 0 {
            end = Some(lterm(wi, i_level, j));
        }
        if b_rev {
            std::mem::swap(&mut start, &mut end);
        }
        if let Some(s) = start {
            const MOVE: [u8; 4] = [op::SEEK_GT, op::SEEK_LE, op::SEEK_LT, op::SEEK_GE];
            let xop = wi.ctx.wc.a[s].expr.op;
            let is_vec = super::exprcode::is_vector(
                wi.ctx.wc.a[s].expr.right.as_deref().expect("an operand"),
            );
            let (r1, r_temp, o);
            if is_vec {
                let r = p.get_temp_reg();
                with_term_expr(wi, s, |e| {
                    code_expr_or_vector(p, e.right.as_deref_mut().expect("an operand"), r, 1)
                });
                r1 = r;
                r_temp = r;
                o = MOVE[usize::from(((xop - tk::GT).wrapping_sub(1) & 0x3) | 0x1)];
            } else {
                let (a, b) = with_term_expr(wi, s, |e| {
                    expr_code_temp(p, e.right.as_deref_mut().expect("an operand"))
                });
                r1 = a;
                r_temp = b;
                disable_term(wi, i_level, s);
                o = MOVE[usize::from(xop - tk::GT)];
            }
            p.vdbe().add_op3(o, i_cur, addr_brk, r1);
            p.vdbe().comment("pk");
            p.release_temp_reg(r_temp);
        } else {
            let halt = wi.levels[i_level].addr_halt;
            p.vdbe()
                .add_op2(if b_rev { op::LAST } else { op::REWIND }, i_cur, halt);
        }
        if let Some(e) = end {
            p.n_mem += 1;
            mem_end_value = p.n_mem;
            with_term_expr(wi, e, |x| {
                code_expr_or_vector(
                    p,
                    x.right.as_deref_mut().expect("an operand"),
                    mem_end_value,
                    1,
                )
            });
            let x = &wi.ctx.wc.a[e].expr;
            let is_vec = super::exprcode::is_vector(x.right.as_deref().expect("an operand"));
            if !is_vec && (x.op == tk::LT || x.op == tk::GT) {
                test_op = if b_rev { op::LE } else { op::GE };
            } else {
                test_op = if b_rev { op::LT } else { op::GT };
            }
            if !is_vec {
                disable_term(wi, i_level, e);
            }
        }
        let start_addr = p.current_addr();
        let lv = &mut wi.levels[i_level];
        lv.op = if b_rev { op::PREV } else { op::NEXT };
        lv.p1 = i_cur;
        lv.p2 = start_addr;
        if test_op != op::NOOP {
            p.n_mem += 1;
            let r = p.n_mem;
            p.vdbe().add_op2(op::ROWID, i_cur, r);
            p.vdbe().add_op3(test_op, mem_end_value, addr_brk, r);
            p.vdbe()
                .change_p5(u16::from(aff::NUMERIC) | JUMPIFNULL as u16);
        }
    } else if flags & ws::INDEXED != 0 {
        omit_idx = code_indexed_loop(p, wi, i_level, not_ready, b_rev, i_cur, addr_cont);
    } else if flags & ws::MULTI_OR != 0 {
        code_multi_or(p, wi, i_level, i_cur);
    } else if wi.ctx.src.a[i_from].fg.is_recursive {
        wi.levels[i_level].op = op::NOOP;
    } else {
        let halt = wi.levels[i_level].addr_halt;
        let a = p
            .vdbe()
            .add_op2(if b_rev { op::LAST } else { op::REWIND }, i_cur, halt);
        let lv = &mut wi.levels[i_level];
        lv.op = if b_rev { op::PREV } else { op::NEXT };
        lv.p1 = i_cur;
        lv.p2 = 1 + a;
        lv.p5 = SQLITE_STMTSTATUS_FULLSCAN_STEP;
    }
    // Insert code to test every subexpression that can be completely
    // computed using the current set of tables.
    let mut i_loop = if omit_idx.is_some() { 1 } else { 2 };
    while i_loop > 0 {
        let mut i_next = 0;
        for ti in 0..wi.ctx.wc.a.len() {
            let t = &wi.ctx.wc.a[ti];
            let mut skip_like_addr = 0;
            if t.flags() & (term::VIRTUAL | term::CODED) != 0 {
                continue;
            }
            if t.prereq_all & wi.levels[i_level].not_ready != 0 {
                wi.untested_terms = true;
                continue;
            }
            if !expr_is_ready(wi, i_level, &t.expr) {
                continue;
            }
            if i_loop == 1 {
                let ix = omit_idx.as_ref().expect("an index");
                if !expr_covered_by_index(&t.expr, wi.levels[i_level].i_tab_cur, &tab, ix) {
                    i_next = 2;
                    continue;
                }
            }
            if i_loop < 3 && t.flags() & term::VARSELECT != 0 {
                if i_next == 0 {
                    i_next = 3;
                }
                continue;
            }
            if t.flags() & term::LIKECOND != 0 {
                let x = wi.levels[i_level].i_like_rep_cntr;
                if x > 0 {
                    skip_like_addr = p.vdbe().add_op1(
                        if x & 1 != 0 { op::IF_NOT } else { op::IF },
                        (x >> 1) as i32,
                    );
                }
            }
            with_term_expr(wi, ti, |e| if_false(p, e, addr_cont, JUMPIFNULL));
            if skip_like_addr != 0 {
                p.vdbe().jump_here(skip_like_addr);
            }
            wi.ctx.wc.a[ti].set_flags(term::CODED);
        }
        i_loop = i_next;
    }
    // Transitive constraints.
    for ti in 0..wi.ctx.wc.n_base {
        let t = &wi.ctx.wc.a[ti];
        if t.flags() & (term::VIRTUAL | term::CODED) != 0
            || t.e_operator & (wo::EQ | wo::IS) == 0
            || t.e_operator & wo::EQUIV == 0
            || t.left_cursor != i_cur
            || jointype & (jt::LEFT | jt::LTORJ | jt::RIGHT) != 0
        {
            continue;
        }
        let left_column = t.left_column;
        let chain = [&wi.ctx.wc];
        let Some(alt) = find_term(
            p,
            &chain,
            i_cur,
            left_column,
            not_ready,
            wo::EQ | wo::IN | wo::IS,
            None,
        ) else {
            continue;
        };
        let at = usize::from(alt.i);
        let a = &wi.ctx.wc.a[at];
        if a.flags() & term::CODED != 0 || a.expr.has(ep::COLLATE) {
            continue;
        }
        if a.e_operator & wo::IN != 0
            && a.expr
                .select()
                .is_some_and(|s| s.e_list.as_ref().map_or(0, |l| l.a.len()) > 1)
        {
            continue;
        }
        let mut e_alt = (*a.expr).clone();
        e_alt.left = wi.ctx.wc.a[ti].expr.left.clone();
        if_false(p, &mut e_alt, addr_cont, JUMPIFNULL);
        wi.ctx.wc.a[at].set_flags(term::CODED);
    }
    // RIGHT JOIN: remember that this row of the right table matched.
    if let Some(rj) = wi.levels[i_level].rj {
        let tab = wi.ctx.tabs[wi.levels[i_level].i_from].clone();
        let i_tab_cur = wi.levels[i_level].i_tab_cur;
        let (r, n_pk) = if tab.has_rowid() {
            let r = p.get_temp_range(2);
            super::exprcode::code_get_column_of_table(p, &tab, i_tab_cur, -1, r + 1);
            (r, 1)
        } else {
            let pk = tab.indexes[tab.primary_key_index().expect("a primary key")].clone();
            let n_pk = i32::from(pk.n_key_col);
            let r = p.get_temp_range(n_pk + 1);
            for i_pk in 0..n_pk as usize {
                let c = i32::from(pk.ai_column[i_pk]);
                super::exprcode::code_get_column_of_table(p, &tab, i_cur, c, r + 1 + i_pk as i32);
            }
            (r, n_pk)
        };
        let jmp1 = p.vdbe().add_op4_int(op::FOUND, rj.i_match, 0, r + 1, n_pk);
        let mut c = b"match against ".to_vec();
        c.extend_from_slice(&tab.name);
        p.vdbe().comment(c);
        p.vdbe().add_op3(op::MAKE_RECORD, r + 1, n_pk, r);
        p.vdbe()
            .add_op4_int(op::IDX_INSERT, rj.i_match, r, r + 1, n_pk);
        if rj.reg_bloom != 0 {
            p.vdbe()
                .add_op4_int(op::FILTER_ADD, rj.reg_bloom, 0, r + 1, n_pk);
            p.vdbe().change_p5(super::selectcode::OPFLAG_USESEEKRESULT);
        }
        p.vdbe().jump_here(jmp1);
        p.release_temp_range(r, n_pk + 1);
    }
    let has_rj = wi.levels[i_level].rj.is_some();
    if wi.levels[i_level].i_left_join != 0 {
        let a = p.current_addr();
        wi.levels[i_level].addr_first = a;
        let r = wi.levels[i_level].i_left_join;
        p.vdbe().add_op2(op::INTEGER, 1, r);
        p.vdbe().comment("record LEFT JOIN hit");
    }
    if has_rj {
        // The interior loops and the code of the rows become a
        // subroutine, which the RIGHT JOIN pass calls too.
        let reg_return = wi.levels[i_level]
            .rj
            .as_ref()
            .expect("a RIGHT JOIN")
            .reg_return;
        p.vdbe().add_op2(op::BEGIN_SUBRTN, 0, reg_return);
        let a = p.current_addr();
        wi.levels[i_level]
            .rj
            .as_mut()
            .expect("a RIGHT JOIN")
            .addr_subrtn = a;
        p.within_rj_subrtn += 1;
    }
    if wi.levels[i_level].i_left_join != 0 || has_rj {
        // code_outer_join_constraints
        for ti in 0..wi.ctx.wc.n_base {
            let t = &wi.ctx.wc.a[ti];
            if t.flags() & (term::VIRTUAL | term::CODED) != 0 {
                continue;
            }
            if t.prereq_all & wi.levels[i_level].not_ready != 0 {
                continue;
            }
            if jointype & jt::LTORJ != 0 {
                continue;
            }
            with_term_expr(wi, ti, |e| if_false(p, e, addr_cont, JUMPIFNULL));
            wi.ctx.wc.a[ti].set_flags(term::CODED);
        }
    }
    wi.levels[i_level].not_ready
}

/// `SQLITE_STMTSTATUS_FULLSCAN_STEP`
const SQLITE_STMTSTATUS_FULLSCAN_STEP: u16 = 1;

/// The `WHERE_INDEXED` case of `sqlite3WhereCodeOneLoopStart`: the index
/// the loop's terms can be tested against, if the table is not read.
#[allow(clippy::too_many_lines, clippy::too_many_arguments)]
fn code_indexed_loop(
    p: &mut Parse,
    wi: &mut WhereInfo,
    i_level: usize,
    not_ready: Bitmask,
    b_rev: bool,
    i_cur: i32,
    addr_cont: i32,
) -> Option<Index> {
    const START_OP: [u8; 8] = [
        0,
        0,
        op::REWIND,
        op::LAST,
        op::SEEK_GT,
        op::SEEK_LT,
        op::SEEK_GE,
        op::SEEK_LE,
    ];
    const END_OP: [u8; 4] = [op::IDX_GE, op::IDX_GT, op::IDX_LE, op::IDX_LT];
    let _ = not_ready;
    let lp = wi.levels[i_level].wloop.clone();
    let flags = lp.flags();
    let n_eq = usize::from(lp.n_eq);
    let mut n_btm = usize::from(lp.n_btm);
    let mut n_top = usize::from(lp.n_top);
    let idx = wi
        .level_index(&wi.levels[i_level])
        .expect("an index")
        .clone();
    let tab = wi.ctx.tabs[wi.levels[i_level].i_from].clone();
    let i_idx_cur = wi.levels[i_level].i_idx_cur;
    let mut j = n_eq;
    let mut range_start: Option<usize> = None;
    let mut range_end: Option<usize> = None;
    let mut n_extra_reg = 0i32;
    let mut b_seek_past_null = false;
    let mut b_stop_at_null = false;
    let mut reg_bignull = 0;
    let mut addr_seek_scan = 0;
    if flags & ws::BTM_LIMIT != 0 {
        range_start = Some(lterm(wi, i_level, j));
        j += 1;
        n_extra_reg = n_extra_reg.max(i32::from(lp.n_btm));
    }
    if flags & ws::TOP_LIMIT != 0 {
        let e = lterm(wi, i_level, j);
        range_end = Some(e);
        n_extra_reg = n_extra_reg.max(i32::from(lp.n_top));
        if wi.ctx.wc.a[e].flags() & term::LIKEOPT != 0 {
            p.n_mem += 1;
            let c = p.n_mem as u32;
            p.vdbe().add_op2(op::INTEGER, 1, c as i32);
            p.vdbe().comment("LIKE loop counter");
            let lv = &mut wi.levels[i_level];
            lv.addr_like_rep = p.current_addr();
            lv.i_like_rep_cntr = (c << 1) | u32::from(b_rev ^ (idx.sort_order[n_eq] == 1));
        }
        if range_start.is_none() {
            let c = i32::from(idx.ai_column[n_eq]);
            if (c >= 0 && tab.cols[c as usize].not_null == 0) || c == XN_EXPR {
                b_seek_past_null = true;
            }
        }
    }
    if flags & (ws::TOP_LIMIT | ws::BTM_LIMIT) == 0 && flags & ws::BIGNULL_SORT != 0 {
        n_extra_reg = 1;
        b_seek_past_null = true;
        p.n_mem += 1;
        reg_bignull = p.n_mem;
        wi.levels[i_level].reg_bignull = reg_bignull;
        if wi.levels[i_level].i_left_join != 0 {
            p.vdbe().add_op2(op::INTEGER, 0, reg_bignull);
        }
        wi.levels[i_level].addr_bignull = p.make_label();
    }
    if n_eq < usize::from(idx.n_column) && b_rev == (idx.sort_order[n_eq] == 0) {
        std::mem::swap(&mut range_end, &mut range_start);
        std::mem::swap(&mut b_seek_past_null, &mut b_stop_at_null);
        std::mem::swap(&mut n_btm, &mut n_top);
    }
    if i_level > 0 && flags & ws::IN_SEEKSCAN != 0 {
        p.vdbe().add_op1(op::NULL_ROW, i_idx_cur);
    }
    let (reg_base, mut z_start_aff) = code_all_equality_terms(p, wi, i_level, b_rev, n_extra_reg);
    let flags = wi.levels[i_level].wloop.flags();
    let mut z_end_aff: Option<Vec<u8>> = (n_top > 0).then(|| z_start_aff[n_eq..].to_vec());
    let addr_nxt = if reg_bignull != 0 {
        wi.levels[i_level].addr_bignull
    } else {
        wi.levels[i_level].addr_nxt
    };
    let mut start_eq =
        range_start.map_or(true, |s| wi.ctx.wc.a[s].e_operator & (wo::LE | wo::GE) != 0);
    let mut end_eq = range_end.map_or(true, |s| wi.ctx.wc.a[s].e_operator & (wo::LE | wo::GE) != 0);
    let mut start_constraints = range_start.is_some() || n_eq > 0;
    let mut n_constraint = n_eq as i32;
    if let Some(s) = range_start {
        with_term_expr(wi, s, |e| {
            code_expr_or_vector(
                p,
                e.right.as_deref_mut().expect("an operand"),
                reg_base + n_eq as i32,
                n_btm,
            )
        });
        like_string_fixup(p, wi, i_level, s);
        let right = wi.ctx.wc.a[s].expr.right.clone().expect("an operand");
        if wi.ctx.wc.a[s].flags() & term::VNULL == 0
            && super::exprinfo::expr_can_be_null(p.db, &right)
        {
            p.vdbe()
                .add_op2(op::IS_NULL, reg_base + n_eq as i32, addr_nxt);
        }
        update_range_affinity_str(p, &right, n_btm, &mut z_start_aff[n_eq..]);
        n_constraint += n_btm as i32;
        if !super::exprcode::is_vector(&right) {
            disable_term(wi, i_level, s);
        } else {
            start_eq = true;
        }
        b_seek_past_null = false;
    } else if b_seek_past_null {
        start_eq = false;
        p.vdbe().add_op2(op::NULL, 0, reg_base + n_eq as i32);
        start_constraints = true;
        n_constraint += 1;
    } else if reg_bignull != 0 {
        p.vdbe().add_op2(op::NULL, 0, reg_base + n_eq as i32);
        start_constraints = true;
        n_constraint += 1;
    }
    code_apply_affinity(
        p,
        reg_base,
        n_constraint - i32::from(b_seek_past_null),
        Some(&z_start_aff),
    );
    if lp.n_skip > 0 && n_constraint == i32::from(lp.n_skip) {
        // The skip-scan seek was coded already.
    } else {
        if reg_bignull != 0 {
            p.vdbe().add_op2(op::INTEGER, 1, reg_bignull);
            p.vdbe().comment("NULL-scan pass ctr");
        }
        let rf = wi.levels[i_level].reg_filter;
        if rf != 0 {
            let addr_nxt = wi.levels[i_level].addr_nxt;
            p.vdbe()
                .add_op4_int(op::FILTER, rf, addr_nxt, reg_base, n_eq as i32);
            filter_pull_down(p, wi, i_level, addr_nxt, not_ready);
        }
        let mut o = START_OP[(usize::from(start_constraints) << 2)
            + (usize::from(start_eq) << 1)
            + usize::from(b_rev)];
        if flags & ws::IN_SEEKSCAN != 0 && o == op::SEEK_GE {
            addr_seek_scan = p
                .vdbe()
                .add_op1(op::SEEK_SCAN, (i32::from(idx.ai_row_log_est[0]) + 9) / 10);
            if range_start.is_some() || range_end.is_some() {
                p.vdbe().change_p5(1);
                let a = p.current_addr() + 1;
                p.vdbe().change_p2(addr_seek_scan, a);
                addr_seek_scan = 0;
            }
        }
        p.vdbe()
            .add_op4_int(o, i_idx_cur, addr_nxt, reg_base, n_constraint);
        if reg_bignull != 0 {
            let a = p.current_addr() + 2;
            p.vdbe().add_op2(op::GOTO, 0, a);
            o = START_OP[usize::from(n_constraint > 1) * 4 + 2 + usize::from(b_rev)];
            p.vdbe().add_op4_int(
                o,
                i_idx_cur,
                addr_nxt,
                reg_base,
                n_constraint - i32::from(start_eq),
            );
        }
    }
    n_constraint = n_eq as i32;
    if let Some(e) = range_end {
        with_term_expr(wi, e, |x| {
            code_expr_or_vector(
                p,
                x.right.as_deref_mut().expect("an operand"),
                reg_base + n_eq as i32,
                n_top,
            )
        });
        like_string_fixup(p, wi, i_level, e);
        let right = wi.ctx.wc.a[e].expr.right.clone().expect("an operand");
        if wi.ctx.wc.a[e].flags() & term::VNULL == 0
            && super::exprinfo::expr_can_be_null(p.db, &right)
        {
            p.vdbe()
                .add_op2(op::IS_NULL, reg_base + n_eq as i32, addr_nxt);
        }
        if let Some(z) = z_end_aff.as_mut() {
            update_range_affinity_str(p, &right, n_top, z);
            code_apply_affinity(p, reg_base + n_eq as i32, n_top as i32, Some(z));
        }
        n_constraint += n_top as i32;
        if !super::exprcode::is_vector(&right) {
            disable_term(wi, i_level, e);
        } else {
            end_eq = true;
        }
    } else if b_stop_at_null {
        if reg_bignull == 0 {
            p.vdbe().add_op2(op::NULL, 0, reg_base + n_eq as i32);
            end_eq = false;
        }
        n_constraint += 1;
    }
    let _ = z_end_aff.take();
    wi.levels[i_level].p2 = p.current_addr();
    if n_constraint != 0 {
        if reg_bignull != 0 {
            let a = p.current_addr() + 3;
            p.vdbe().add_op2(op::IF_NOT, reg_bignull, a);
            p.vdbe().comment("If NULL-scan 2nd pass");
        }
        let o = END_OP[usize::from(b_rev) * 2 + usize::from(end_eq)];
        p.vdbe()
            .add_op4_int(o, i_idx_cur, addr_nxt, reg_base, n_constraint);
        if addr_seek_scan != 0 {
            p.vdbe().jump_here(addr_seek_scan);
        }
    }
    if reg_bignull != 0 {
        let a = p.current_addr() + 2;
        p.vdbe().add_op2(op::IF, reg_bignull, a);
        p.vdbe().comment("If NULL-scan 1st pass");
        let o = END_OP[usize::from(b_rev) * 2 + usize::from(b_seek_past_null)];
        p.vdbe().add_op4_int(
            o,
            i_idx_cur,
            addr_nxt,
            reg_base,
            n_constraint + i32::from(b_seek_past_null),
        );
    }
    if flags & ws::IN_EARLYOUT != 0 {
        p.vdbe()
            .add_op3(op::SEEK_HIT, i_idx_cur, n_eq as i32, n_eq as i32);
    }
    let omit_table =
        flags & ws::IDX_ONLY != 0 && wi.ctx.wctrl & (wf2::OR_SUBCLAUSE | wf2::RIGHT_JOIN) == 0;
    if omit_table {
        // Nothing to read from the table.
    } else if tab.has_rowid() {
        code_deferred_seek(p, wi, &tab, &idx, i_cur, i_idx_cur);
    } else if i_cur != i_idx_cur {
        let pk = tab.indexes[tab.primary_key_index().expect("a primary key")].clone();
        let n = i32::from(pk.n_key_col);
        let r = p.get_temp_range(n);
        for j in 0..usize::from(pk.n_key_col) {
            let k = table_column_to_index(&tab, &idx, i32::from(pk.ai_column[j]));
            p.vdbe().add_op3(op::COLUMN, i_idx_cur, k, r + j as i32);
        }
        p.vdbe().add_op4_int(op::NOT_FOUND, i_cur, addr_cont, r, n);
    }
    if wi.levels[i_level].i_left_join == 0 {
        if let Some(w) = idx.part_idx_where.as_deref() {
            if wi.levels[i_level].rj.is_none() {
                apply_partial_index_constraints(w, i_cur, &wi.ctx.wc);
            }
        }
    }
    let one_row = flags & ws::ONEROW != 0
        || (!wi.levels[i_level].in_loops.is_empty()
            && reg_bignull == 0
            && loop_is_one_row(wi, i_level));
    let lv = &mut wi.levels[i_level];
    lv.op = if one_row {
        op::NOOP
    } else if b_rev {
        op::PREV
    } else {
        op::NEXT
    };
    lv.p1 = i_idx_cur;
    lv.p3 = i32::from(flags & ws::UNQ_WANTED != 0);
    if flags & ws::CONSTRAINT == 0 {
        lv.p5 = SQLITE_STMTSTATUS_FULLSCAN_STEP;
    }
    if omit_table {
        None
    } else {
        Some(idx)
    }
}

/// `sqlite3ExprCodeLoadIndexColumn` for an index on table columns.
pub fn load_index_column(
    p: &mut Parse,
    tab: &Table,
    idx: &Index,
    i_tab_cur: i32,
    j: usize,
    reg_out: i32,
) {
    let c = idx.ai_column[j];
    if c == super::schema::XN_EXPR {
        p.i_self_tab = i_tab_cur + 1;
        let mut e = idx
            .col_expr
            .as_ref()
            .and_then(|l| l.a[j].expr.clone())
            .expect("an index expression");
        super::exprcode::owner_to_schema(&mut e, tab);
        p.owner_tabs.push(tab.clone());
        super::exprcode::expr_code_copy(p, &e, reg_out);
        p.owner_tabs.pop();
        p.i_self_tab = 0;
        return;
    }
    super::exprcode::code_get_column_of_table(p, tab, i_tab_cur, i32::from(c), reg_out);
}

/// `sqlite3GenerateIndexKey` (no prefix, no partial index, no prior key):
/// the first register of the key.
fn generate_index_key(
    p: &mut Parse,
    tab: &Table,
    idx: &Index,
    i_data_cur: i32,
    reg_out: i32,
) -> i32 {
    let n_col = i32::from(idx.n_column);
    let reg_base = p.get_temp_range(n_col);
    for j in 0..n_col as usize {
        load_index_column(p, tab, idx, i_data_cur, j, reg_base + j as i32);
        if idx.ai_column[j] >= 0 {
            p.vdbe().delete_prior_opcode(op::REAL_AFFINITY);
        }
    }
    if reg_out != 0 {
        p.vdbe().add_op3(op::MAKE_RECORD, reg_base, n_col, reg_out);
    }
    p.release_temp_range(reg_base, n_col);
    reg_base
}

/// `sqlite3WhereExplainBloomFilter`
fn explain_bloom_filter(p: &mut Parse, wi: &WhereInfo, i_level: usize) {
    let lv = &wi.levels[i_level];
    let it = &wi.ctx.src.a[lv.i_from];
    let tab = &wi.ctx.tabs[lv.i_from];
    let l = &lv.wloop;
    let mut s = b"BLOOM FILTER ON ".to_vec();
    match &it.z_alias {
        Some(a) => s.extend_from_slice(a),
        None => s.extend(super::select::src_item_name(it)),
    }
    s.extend_from_slice(b" (");
    if l.flags() & ws::IPK != 0 {
        if tab.i_pkey >= 0 {
            s.extend_from_slice(&tab.cols[tab.i_pkey as usize].name);
            s.extend_from_slice(b"=?");
        } else {
            s.extend_from_slice(b"rowid=?");
        }
    } else if let Some(idx) = wi.level_index(lv) {
        for i in usize::from(l.n_skip)..usize::from(l.n_eq) {
            if i > usize::from(l.n_skip) {
                s.extend_from_slice(b" AND ");
            }
            s.extend(index_column_name(tab, idx, i));
            s.extend_from_slice(b"=?");
        }
    }
    s.push(b')');
    let v = p.vdbe();
    let parent = v.addr_explain;
    let addr = v.current_addr();
    v.add_op3(op::EXPLAIN, addr, parent, 0);
    v.change_p4(-1, P4::Str(s));
}

/// `constructAutomaticIndex`
#[allow(clippy::too_many_lines)]
pub fn construct_automatic_index(
    p: &mut Parse,
    wi: &mut WhereInfo,
    not_ready: Bitmask,
    i_level: usize,
) {
    let addr_init = p.vdbe().add_op0(op::ONCE);
    let i_from = wi.levels[i_level].i_from;
    let tab = wi.ctx.tabs[i_from].clone();
    let mut partial: Option<Box<Expr>> = None;
    let mut idx_cols: Bitmask = 0;
    let mut l_term: Vec<Option<TermRef>> = Vec::new();
    let mut drive: Vec<usize> = Vec::new();
    let mut sent_warning = false;
    for ti in 0..wi.ctx.wc.a.len() {
        let t = &wi.ctx.wc.a[ti];
        if t.flags() & term::VIRTUAL == 0
            && super::selectcode::is_single_table_constraint(&t.expr, &wi.ctx.src, i_from, false)
        {
            let e = super::expr::expr_dup(&t.expr);
            partial = super::expr::expr_and(p, partial, Some(e));
        }
        let t = &wi.ctx.wc.a[ti];
        if term_can_drive_index(p, t, &wi.ctx, i_from, not_ready) {
            let i_col = t.left_column;
            if !sent_warning {
                let cname = tab
                    .cols
                    .get(i_col as usize)
                    .map(|c| c.name.clone())
                    .unwrap_or_default();
                crate::log::logf(
                    crate::error::ErrorCode::WARNING_AUTOINDEX,
                    b"automatic index on %s(%s)",
                    &[
                        crate::printf::Arg::Str(Some(&tab.name)),
                        crate::printf::Arg::Str(Some(&cname)),
                    ],
                );
                sent_warning = true;
            }
            let m = if i_col >= 63 {
                1u64 << 63
            } else {
                1u64 << i_col
            };
            if idx_cols & m == 0 {
                l_term.push(Some(TermRef { c: 0, i: ti as u16 }));
                drive.push(ti);
                idx_cols |= m;
            }
        }
    }
    let n_eq = l_term.len();
    let col_used = wi.ctx.src.a[i_from].col_used;
    let mut extra_cols: Bitmask = if tab.is_view() {
        !idx_cols
    } else {
        col_used & (!idx_cols | (1u64 << 63))
    };
    if !tab.has_rowid() {
        for (i, c) in tab.cols.iter().enumerate() {
            if c.col_flags & super::schema::colflag::PRIMKEY == 0 {
                continue;
            }
            if i >= 63 {
                extra_cols |= 1u64 << 63;
                break;
            }
            if idx_cols & (1u64 << i) != 0 {
                continue;
            }
            extra_cols |= 1u64 << i;
        }
    }
    let mx_bit_col = tab.cols.len().min(63);
    let mut n_key_col = n_eq;
    for i in 0..mx_bit_col {
        if extra_cols & (1u64 << i) != 0 {
            n_key_col += 1;
        }
    }
    if col_used & (1u64 << 63) != 0 {
        n_key_col += tab.cols.len() - 63;
    }
    let has_rowid = tab.has_rowid();
    let n_column = n_key_col + usize::from(has_rowid);
    let mut idx = Index {
        name: b"auto-index".to_vec(),
        table: tab.name.clone(),
        n_key_col: n_key_col as u16,
        n_column: n_column as u16,
        sort_order: vec![0; n_column],
        ai_row_log_est: vec![0; n_column + 1],
        ..Default::default()
    };
    let mut use_bloom = true;
    for &ti in &drive {
        let t = &wi.ctx.wc.a[ti];
        idx.ai_column.push(t.left_column as i16);
        let x = t.expr.clone();
        let c = super::exprcode::expr_compare_coll(p, &x);
        if !c
            .as_ref()
            .map_or(true, |c| c.name.eq_ignore_ascii_case("BINARY"))
        {
            use_bloom = false;
        }
        idx.coll
            .push(c.map_or_else(|| b"BINARY".to_vec(), |c| c.name.as_bytes().to_vec()));
        idx.coll_dflt.push(false);
    }
    for i in 0..mx_bit_col {
        if extra_cols & (1u64 << i) != 0 {
            idx.ai_column.push(i as i16);
            idx.coll.push(b"BINARY".to_vec());
            idx.coll_dflt.push(true);
        }
    }
    if col_used & (1u64 << 63) != 0 {
        for i in 63..tab.cols.len() {
            idx.ai_column.push(i as i16);
            idx.coll.push(b"BINARY".to_vec());
            idx.coll_dflt.push(true);
        }
    }
    if has_rowid {
        idx.ai_column.push(super::schema::XN_ROWID);
        idx.coll.push(b"BINARY".to_vec());
        idx.coll_dflt.push(true);
    }
    {
        let lp = &mut wi.levels[i_level].wloop;
        lp.l_term = l_term;
        lp.n_eq = n_eq as u16;
        lp.set_flags(ws::COLUMN_EQ | ws::IDX_ONLY | ws::INDEXED | ws::AUTO_INDEX);
    }
    let i_idx_cur = p.n_tab;
    p.n_tab += 1;
    wi.levels[i_level].i_idx_cur = i_idx_cur;
    p.vdbe()
        .add_op2(op::OPEN_AUTOINDEX, i_idx_cur, n_key_col as i32 + 1);
    p.set_p4_key_info(&idx);
    let mut c = b"for ".to_vec();
    c.extend_from_slice(&tab.name);
    p.vdbe().comment(c);
    let idx = std::rc::Rc::new(idx);
    wi.levels[i_level].wloop.index = IdxRef::Auto(idx.clone());
    if p.db.opt_enabled(opt::BLOOM_FILTER) && use_bloom {
        explain_bloom_filter(p, wi, i_level);
        p.n_mem += 1;
        wi.levels[i_level].reg_filter = p.n_mem;
        let rf = p.n_mem;
        p.vdbe().add_op2(op::BLOB, 10000, rf);
    }
    let i_tab_cur = wi.levels[i_level].i_tab_cur;
    let via_coroutine = wi.ctx.src.a[i_from].fg.via_coroutine;
    let (addr_top, addr_counter, reg_result) = if via_coroutine {
        let super::ast::SrcU4::Subq(q) = &wi.ctx.src.a[i_from].u4 else {
            unreachable!()
        };
        let (reg_yield, fill, reg_result) = (q.reg_return, q.addr_fill_sub, q.reg_result);
        let ac = p.vdbe().add_op2(op::INTEGER, 0, 0);
        p.vdbe().add_op3(op::INIT_COROUTINE, reg_yield, 0, fill);
        let at = p.vdbe().add_op1(op::YIELD, reg_yield);
        let mut c = b"next row of ".to_vec();
        c.extend_from_slice(&tab.name);
        p.vdbe().comment(c);
        (at, ac, reg_result)
    } else {
        let halt = wi.levels[i_level].addr_halt;
        (p.vdbe().add_op2(op::REWIND, i_tab_cur, halt), 0, 0)
    };
    let mut i_continue = 0;
    if let Some(mut pe) = partial {
        i_continue = p.make_label();
        super::exprcode::if_false(p, &mut pe, i_continue, super::codegen::JUMPIFNULL);
        wi.levels[i_level].wloop.add_flags(ws::PARTIALIDX);
    }
    let reg_record = p.get_temp_reg();
    let reg_base = generate_index_key(p, &tab, &idx, i_tab_cur, reg_record);
    let rf = wi.levels[i_level].reg_filter;
    if rf != 0 {
        p.vdbe()
            .add_op4_int(op::FILTER_ADD, rf, 0, reg_base, n_eq as i32);
    }
    p.vdbe().add_op2(op::IDX_INSERT, i_idx_cur, reg_record);
    p.vdbe().change_p5(0x10);
    if i_continue != 0 {
        p.resolve_label(i_continue);
    }
    if via_coroutine {
        p.vdbe()
            .change_p2(addr_counter, reg_base + n_key_col as i32);
        super::where_::translate_column_to_copy(p, addr_top, i_tab_cur, reg_result, i_idx_cur);
        p.vdbe().goto(addr_top);
        wi.ctx.src.a[i_from].fg.via_coroutine = false;
        p.vdbe().jump_here(addr_top);
    } else {
        p.vdbe().add_op2(op::NEXT, i_tab_cur, addr_top + 1);
        p.vdbe().change_p5(3); // SQLITE_STMTSTATUS_AUTOINDEX
        if wi.ctx.src.a[i_from].fg.jointype & jt::LEFT != 0 {
            p.vdbe().jump_here(addr_top);
        }
    }
    p.release_temp_reg(reg_record);
    p.vdbe().jump_here(addr_init);
}

/// `sqlite3ConstructBloomFilter`
pub fn construct_bloom_filter(
    p: &mut Parse,
    wi: &mut WhereInfo,
    i_level: usize,
    not_ready: Bitmask,
) {
    let saved_epr = std::mem::take(&mut p.idx_epr);
    let saved_part = std::mem::take(&mut p.idx_part_expr);
    let addr_once = p.vdbe().add_op0(op::ONCE);
    let mut i_level = i_level;
    loop {
        explain_bloom_filter(p, wi, i_level);
        let addr_cont = p.make_label();
        let i_cur = wi.levels[i_level].i_tab_cur;
        p.n_mem += 1;
        wi.levels[i_level].reg_filter = p.n_mem;
        let rf = p.n_mem;
        let i_src = wi.levels[i_level].i_from;
        let tab = wi.ctx.tabs[i_src].clone();
        let sz = crate::util::logest::log_est_to_int(tab.n_row_log_est).clamp(10000, 10_000_000);
        p.vdbe().add_op2(op::BLOB, sz as i32, rf);
        let addr_top = p.vdbe().add_op1(op::REWIND, i_cur);
        for ti in 0..wi.ctx.wc.a.len() {
            let t = &wi.ctx.wc.a[ti];
            if t.flags() & term::VIRTUAL == 0
                && super::selectcode::is_single_table_constraint(&t.expr, &wi.ctx.src, i_src, false)
            {
                let mut e = t.expr.clone();
                super::exprcode::if_false(p, &mut e, addr_cont, super::codegen::JUMPIFNULL);
            }
        }
        let flags = wi.levels[i_level].wloop.flags();
        if flags & ws::IPK != 0 {
            let r1 = p.get_temp_reg();
            p.vdbe().add_op2(op::ROWID, i_cur, r1);
            p.vdbe().add_op4_int(op::FILTER_ADD, rf, 0, r1, 1);
            p.release_temp_reg(r1);
        } else {
            let idx = wi
                .level_index(&wi.levels[i_level])
                .cloned()
                .expect("an index");
            let n = usize::from(wi.levels[i_level].wloop.n_eq);
            let r1 = p.get_temp_range(n as i32);
            for jj in 0..n {
                load_index_column(p, &tab, &idx, i_cur, jj, r1 + jj as i32);
            }
            p.vdbe().add_op4_int(op::FILTER_ADD, rf, 0, r1, n as i32);
            p.release_temp_range(r1, n as i32);
        }
        p.resolve_label(addr_cont);
        let tc = wi.levels[i_level].i_tab_cur;
        p.vdbe().add_op2(op::NEXT, tc, addr_top + 1);
        p.vdbe().jump_here(addr_top);
        {
            let lp = &wi.levels[i_level].wloop;
            lp.set_flags(lp.flags() & !ws::BLOOMFILTER);
        }
        let n_level = wi.levels.len();
        loop {
            i_level += 1;
            if i_level >= n_level {
                break;
            }
            let lv = &wi.levels[i_level];
            if wi.ctx.src.a[lv.i_from].fg.jointype & (jt::LEFT | jt::LTORJ) != 0 {
                continue;
            }
            let lp = &lv.wloop;
            if lp.prereq & not_ready != 0 {
                continue;
            }
            if lp.flags() & (ws::BLOOMFILTER | ws::COLUMN_IN) == ws::BLOOMFILTER {
                break;
            }
        }
        if i_level >= n_level {
            break;
        }
    }
    p.vdbe().jump_here(addr_once);
    p.idx_epr = saved_epr;
    p.idx_part_expr = saved_part;
}

/// `sqlite3WhereRightJoinLoop`: the rows of the right table of a RIGHT
/// JOIN that matched nothing, with NULL for the tables on the left.
pub fn right_join_loop(p: &mut Parse, wi: &mut WhereInfo, i_level: usize) {
    let i_from = wi.levels[i_level].i_from;
    let tab = wi.ctx.tabs[i_from].clone();
    let rj = wi.levels[i_level].rj.expect("a RIGHT JOIN");
    let mut c = b"RIGHT-JOIN ".to_vec();
    c.extend_from_slice(&tab.name);
    p.explain_qp(true, crate::util::bstr::bstr(&c).to_string());
    let mut m_all: Bitmask = 0;
    for k in 0..i_level {
        let lv = &wi.levels[k];
        m_all |= lv.wloop.mask_self;
        let right = &wi.ctx.src.a[lv.i_from];
        if right.fg.via_coroutine {
            if let super::ast::SrcU4::Subq(q) = &right.u4 {
                let n = q.select.e_list.as_ref().map_or(0, |l| l.a.len()) as i32;
                let rr = q.reg_result;
                p.vdbe().add_op3(op::NULL, 0, rr, rr + n - 1);
            }
        }
        let (tc, ic) = (lv.i_tab_cur, lv.i_idx_cur);
        p.vdbe().add_op1(op::NULL_ROW, tc);
        if ic != 0 {
            p.vdbe().add_op1(op::NULL_ROW, ic);
        }
    }
    let mut sub_where: Option<Box<Expr>> = None;
    if wi.ctx.src.a[i_from].fg.jointype & jt::LTORJ == 0 {
        m_all |= wi.levels[i_level].wloop.mask_self;
        for k in 0..wi.ctx.wc.a.len() {
            let t = &wi.ctx.wc.a[k];
            if t.flags() & (term::VIRTUAL | term::SLICE) != 0 && t.e_operator != wo::ROWVAL {
                break;
            }
            if t.prereq_all & !m_all != 0 {
                continue;
            }
            if t.expr.has(ep::OUTER_ON | ep::INNER_ON) {
                continue;
            }
            let mut e = super::expr::expr_dup(&wi.ctx.wc.a[k].expr);
            // C's term shares its subqueries with the vector fields that
            // were coded; here the fields had copies.
            super::exprcode::mark_coded_subqueries(p, &mut e);
            sub_where = super::expr::expr_and(p, sub_where, Some(e));
        }
    }
    let ic = wi.levels[i_level].i_idx_cur;
    if ic != 0 {
        p.vdbe().add_op1(op::NULL_ROW, ic);
    }
    let mut from = super::ast::SrcList::default();
    let mut it = wi.ctx.src.a[i_from].clone();
    it.fg.jointype = 0;
    from.a.push(it);
    from.n_alloc = 1;
    if p.within_rj_subrtn >= 100 {
        p.error_msg("too many RIGHT JOINs");
        return;
    }
    p.within_rj_subrtn += 1;
    let r = super::where_::where_begin(
        p,
        from,
        sub_where.as_deref(),
        None,
        None,
        None,
        None,
        wf2::RIGHT_JOIN,
        0,
    );
    if let Ok(sub) = r {
        let i_cur = wi.levels[i_level].i_tab_cur;
        p.n_mem += 1;
        let r = p.n_mem;
        let addr_cont = sub.i_continue;
        let n_pk = if tab.has_rowid() {
            super::exprcode::code_get_column_of_table(p, &tab, i_cur, -1, r);
            1
        } else {
            let pk = tab.indexes[tab.primary_key_index().expect("a primary key")].clone();
            let n_pk = i32::from(pk.n_key_col);
            p.n_mem += n_pk - 1;
            for i_pk in 0..n_pk as usize {
                let c = i32::from(pk.ai_column[i_pk]);
                super::exprcode::code_get_column_of_table(p, &tab, i_cur, c, r + i_pk as i32);
            }
            n_pk
        };
        if rj.reg_bloom != 0 {
            let a = p.current_addr();
            p.vdbe()
                .add_op4_int(op::FILTER, rj.reg_bloom, a + 2, r, n_pk);
        }
        p.vdbe()
            .add_op4_int(op::FOUND, rj.i_match, addr_cont, r, n_pk);
        let r2 = p.get_temp_reg();
        p.vdbe().add_op3(op::MAKE_RECORD, r, n_pk, r2);
        p.vdbe()
            .add_op4_int(op::IDX_INSERT, rj.i_match, r2, r, n_pk);
        p.release_temp_reg(r2);
        if rj.reg_bloom != 0 {
            p.vdbe()
                .add_op4_int(op::FILTER_ADD, rj.reg_bloom, 0, r, n_pk);
            p.vdbe().change_p5(super::selectcode::OPFLAG_USESEEKRESULT);
        }
        p.vdbe().add_op2(op::GOSUB, rj.reg_return, rj.addr_subrtn);
        super::where_::where_end(p, sub);
    }
    p.explain_pop();
    p.within_rj_subrtn -= 1;
}

/// The virtual-table case of `sqlite3WhereCodeOneLoopStart`: the
/// constraints into registers, `OP_VFilter`, and the checks of the `IN`
/// constraints the table does not handle.
fn code_vtab_loop(p: &mut Parse, wi: &mut WhereInfo, i_level: usize, i_cur: i32, b_rev: bool) {
    use crate::vtab::constraint_op as cop;
    let n_constraint = wi.levels[i_level].wloop.l_term.len();
    let vl = wi.levels[i_level].wloop.vtab.clone().unwrap_or_default();
    let i_reg = p.get_temp_range(n_constraint as i32 + 2);
    let mut addr_not_found = wi.levels[i_level].addr_brk;
    for j in 0..n_constraint {
        let i_target = i_reg + j as i32 + 2;
        let t = lterm(wi, i_level, j);
        if wi.ctx.wc.a[t].e_operator & wo::IN != 0 {
            if j < 32 && (1u32 << j) & vl.m_handle_in != 0 {
                // The table takes the whole list (sqlite3_vtab_in()).
                let i_tab = p.n_tab;
                p.n_tab += 1;
                p.n_mem += 1;
                let i_cache = p.n_mem;
                with_term_expr(wi, t, |e| {
                    super::exprcode::code_rhs_of_in(p, e, i_tab, false);
                });
                p.vdbe().add_op3(op::V_INIT_IN, i_tab, i_target, i_cache);
            } else {
                code_equality_term(p, wi, i_level, t, j, b_rev, i_target);
                addr_not_found = wi.levels[i_level].addr_nxt;
            }
        } else {
            // A term without a right-hand side (IS NULL, IS NOT NULL)
            // codes a NULL, as sqlite3ExprCode does with no expression.
            with_term_expr(wi, t, |e| match e.right.as_deref_mut() {
                Some(r) => code_expr_or_vector(p, r, i_target, 1),
                None => {
                    p.vdbe().add_op2(op::NULL, 0, i_target);
                }
            });
            if wi.ctx.wc.a[t].e_match_op == cop::OFFSET && vl.b_omit_offset {
                p.vdbe().add_op2(op::INTEGER, 0, wi.i_offset);
                p.vdbe().comment("Zero OFFSET counter");
            }
        }
    }
    p.vdbe().add_op2(op::INTEGER, vl.idx_num, i_reg);
    p.vdbe()
        .add_op2(op::INTEGER, n_constraint as i32, i_reg + 1);
    let p4 = match &vl.idx_str {
        Some(z) => crate::vdbe::program::P4::Str(z.clone()),
        None => crate::vdbe::program::P4::NotUsed,
    };
    p.vdbe()
        .add_op4(op::V_FILTER, i_cur, addr_not_found, i_reg, p4);
    let a = p.vdbe().current_addr();
    let lv = &mut wi.levels[i_level];
    lv.p1 = i_cur;
    lv.op = if wi.e_one_pass != 0 {
        op::NOOP
    } else {
        op::V_NEXT
    };
    lv.p2 = a;
    for j in 0..n_constraint {
        let t = lterm(wi, i_level, j);
        if j < 16 && (vl.omit_mask >> j) & 1 != 0 {
            disable_term(wi, i_level, t);
            continue;
        }
        if wi.ctx.wc.a[t].e_operator & wo::IN != 0 && (j >= 32 || (1u32 << j) & vl.m_handle_in == 0)
        {
            let target = i_reg + j as i32 + 2;
            let tops: Vec<i32> = wi.levels[i_level]
                .in_loops
                .iter()
                .map(|x| x.addr_in_top)
                .collect();
            for top in tops {
                let o = p.vdbe().get_op(top).clone();
                if (o.opcode == op::COLUMN && o.p3 == target)
                    || (o.opcode == op::ROWID && o.p2 == target)
                {
                    p.vdbe().add_op3(o.opcode, o.p1, o.p2, o.p3);
                    break;
                }
            }
            let i_fld = wi.ctx.wc.a[t].i_field;
            let left = wi.ctx.wc.a[t].expr.left.as_deref().expect("an operand");
            let left = if i_fld > 0 {
                match &left.x {
                    ExprX::List(l) => l.a[(i_fld - 1) as usize]
                        .expr
                        .as_deref()
                        .expect("a field")
                        .clone(),
                    _ => left.clone(),
                }
            } else {
                left.clone()
            };
            let mut rhs = Expr::new(tk::REGISTER);
            rhs.i_table = target;
            let mut cmp = Expr::new(tk::EQ);
            cmp.left = Some(Box::new(left));
            cmp.right = Some(Box::new(rhs));
            let cont = wi.levels[i_level].addr_cont;
            if_false(p, &mut cmp, cont, JUMPIFNULL);
        }
    }
}
