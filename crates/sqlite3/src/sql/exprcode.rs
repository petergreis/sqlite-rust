//! Code for expressions (`expr.c`): `sqlite3ExprCodeTarget` and the
//! functions around it, conditional jumps (`sqlite3ExprIfTrue` and
//! `IfFalse`), comparisons, IN, subqueries, constant factoring.

use std::sync::Arc;

use crate::util::num::{atof, dec_or_hex_to_i64, AtoiStatus, SMALLEST_INT64};
use crate::util::strings::strnicmp;
use crate::vdbe::mem::{aff, CollSeq};
use crate::vdbe::opcodes::op;
use crate::vdbe::program::{SubrtnSig, P4};

use super::ast::*;
use super::codegen::{
    coll_seq, ecel, expr_coll, find_func_def, funcflag, inline, inline_id, key_info_alloc,
    JUMPIFNULL, NULLEQ,
};
use super::expr::{expr_dup, func, skip_collate_and_likely, truth_value};
use super::exprinfo::{expr_affinity, expr_can_be_null, expr_compare, AFF_FLEXNUM};
use super::parse::Parse;
use super::resolve::skip_collate_and_likely_mut;
use super::schema::affinity_type;
use super::selectcode::{select_code, srt, SelectDest};
use super::tk;

/// `ExprAlwaysTrue`
pub fn always_true(e: &Expr) -> bool {
    e.flags & (ep::OUTER_ON | ep::IS_TRUE) == ep::IS_TRUE
}

/// `ExprAlwaysFalse`
pub fn always_false(e: &Expr) -> bool {
    e.flags & (ep::OUTER_ON | ep::IS_FALSE) == ep::IS_FALSE
}

/// `sqlite3ExprIsVector`
pub fn is_vector(e: &Expr) -> bool {
    expr_vector_size(e) > 1
}

/// `sqlite3ExprVectorSize` (also for a node made a register).
pub fn expr_vector_size(e: &Expr) -> usize {
    let mut o = e.op;
    if o == tk::REGISTER {
        o = e.op2;
    }
    match o {
        tk::VECTOR => e.list().map_or(0, |l| l.a.len()),
        tk::SELECT => e
            .select()
            .and_then(|s| s.e_list.as_ref())
            .map_or(0, |l| l.a.len()),
        _ => 1,
    }
}

/// `sqlite3VectorFieldSubexpr`
pub fn vector_field(e: &Expr, i: usize) -> &Expr {
    if is_vector(e) {
        if e.op == tk::SELECT || e.op2 == tk::SELECT {
            return e
                .select()
                .and_then(|s| s.e_list.as_ref())
                .map(|l| l.a[i].expr.as_deref().expect("a column"))
                .expect("a SELECT");
        }
        return e.list().expect("a vector").a[i]
            .expr
            .as_deref()
            .expect("a field");
    }
    e
}

/// `sqlite3IsNumericAffinity`
pub fn is_numeric_affinity(a: u8) -> bool {
    a >= aff::NUMERIC
}

/// `sqlite3CompareAffinity`
pub fn compare_affinity(p: &Parse, e: &Expr, aff2: u8) -> u8 {
    let aff1 = expr_affinity(p.db, e);
    if aff1 > aff::NONE && aff2 > aff::NONE {
        if is_numeric_affinity(aff1) || is_numeric_affinity(aff2) {
            aff::NUMERIC
        } else {
            aff::BLOB
        }
    } else {
        (if aff1 <= aff::NONE { aff2 } else { aff1 }) | aff::NONE
    }
}

/// `binaryCompareP5`
fn binary_compare_p5(p: &Parse, e1: &Expr, e2: &Expr, jump_if_null: i32) -> u16 {
    let a = expr_affinity(p.db, e2);
    u16::from(compare_affinity(p, e1, a)) | jump_if_null as u16
}

/// `sqlite3BinaryCompareCollSeq`
pub fn binary_compare_coll(
    p: &mut Parse,
    left: &Expr,
    right: Option<&Expr>,
) -> Option<Arc<CollSeq>> {
    if left.has(ep::COLLATE) {
        expr_coll(p, left)
    } else if let Some(r) = right.filter(|r| r.has(ep::COLLATE)) {
        expr_coll(p, r)
    } else {
        expr_coll(p, left).or_else(|| right.and_then(|r| expr_coll(p, r)))
    }
}

/// `sqlite3ExprCompareCollSeq`
pub fn expr_compare_coll(p: &mut Parse, e: &Expr) -> Option<Arc<CollSeq>> {
    let (l, r) = (e.left.as_deref().expect("an operand"), e.right.as_deref());
    if e.has(ep::COMMUTED) {
        binary_compare_coll(p, r.expect("an operand"), Some(l))
    } else {
        binary_compare_coll(p, l, r)
    }
}

/// `codeCompare`
#[allow(clippy::too_many_arguments)]
fn code_compare(
    p: &mut Parse,
    left: &Expr,
    right: &Expr,
    opcode: u8,
    in1: i32,
    in2: i32,
    dest: i32,
    jump_if_null: i32,
    commuted: bool,
) -> i32 {
    if p.n_err > 0 {
        return 0;
    }
    let p4 = if commuted {
        binary_compare_coll(p, right, Some(left))
    } else {
        binary_compare_coll(p, left, Some(right))
    };
    let p5 = binary_compare_p5(p, left, right, jump_if_null);
    let v = p.vdbe();
    let addr = v.add_op4(opcode, in2, dest, in1, p4.map_or(P4::NotUsed, P4::CollSeq));
    v.change_p5(p5);
    addr
}

/// `sqlite3ExprToRegister`
pub fn expr_to_register(e: &mut Expr, reg: i32) {
    let x = skip_collate_and_likely_mut(e);
    if x.op != tk::REGISTER {
        x.op2 = x.op;
        x.op = tk::REGISTER;
        x.i_table = reg;
        x.flags &= !ep::SKIP;
    }
}

/// `sqlite3ExprIsConstantNotJoin`
pub fn is_constant_not_join(p: &Parse, e: &mut Expr) -> bool {
    super::expr::expr_is_const_code(Some(p), e, 2)
}

/// `ConstFactorOk`
fn const_factor_ok(p: &Parse) -> bool {
    p.ok_const_factor
}

/// `sqlite3ExprCodeRunJustOnce`
pub fn run_just_once(p: &mut Parse, e: &Expr, reg_dest: i32) -> i32 {
    let mut reg_dest = reg_dest;
    if reg_dest < 0 {
        for (x, r, reusable) in &p.const_expr {
            if *reusable && expr_compare(Some(x), Some(e), -1) == 0 {
                return *r;
            }
        }
    }
    let mut dup = expr_dup(e);
    if dup.has(ep::HAS_FUNC) {
        let addr = p.vdbe().add_op0(op::ONCE);
        p.ok_const_factor = false;
        if reg_dest < 0 {
            p.n_mem += 1;
            reg_dest = p.n_mem;
        }
        expr_code(p, &mut dup, reg_dest);
        p.ok_const_factor = true;
        p.vdbe().jump_here(addr);
    } else {
        let reusable = reg_dest < 0;
        if reg_dest < 0 {
            p.n_mem += 1;
            reg_dest = p.n_mem;
        }
        p.const_expr.push((dup, reg_dest, reusable));
    }
    reg_dest
}

/// `sqlite3ExprNullRegisterRange`
pub fn null_register_range(p: &mut Parse, reg: i32, n: i32) {
    let saved = p.ok_const_factor;
    let mut t = Expr::new(tk::NULLS);
    t.y = ExprY::NReg(n);
    p.ok_const_factor = true;
    run_just_once(p, &t, reg);
    p.ok_const_factor = saved;
}

/// `sqlite3ExprCodeTemp`: code `e` into a register of its choice; also
/// returns the temporary register to release (0 for none).
pub fn expr_code_temp(p: &mut Parse, e: &mut Expr) -> (i32, i32) {
    let e = skip_collate_and_likely_mut(e);
    if const_factor_ok(p) && e.op != tk::REGISTER && is_constant_not_join(p, e) {
        let r = run_just_once(p, e, -1);
        (r, 0)
    } else {
        let r1 = p.get_temp_reg();
        let r2 = expr_code_target(p, e, r1);
        if r2 == r1 {
            (r2, r1)
        } else {
            p.release_temp_reg(r1);
            (r2, 0)
        }
    }
}

/// `sqlite3ExprCode`
pub fn expr_code(p: &mut Parse, e: &mut Expr, target: i32) {
    let in_reg = expr_code_target(p, e, target);
    if in_reg != target {
        let x = skip_collate_and_likely(e);
        let o = if x.has(ep::SUBQUERY) || x.op == tk::REGISTER {
            op::COPY
        } else {
            op::S_COPY
        };
        p.vdbe().add_op2(o, in_reg, target);
    }
}

/// `sqlite3ExprCode` of an optional expression (`NULL` for none).
pub fn expr_code_opt(p: &mut Parse, e: Option<&mut Expr>, target: i32) {
    match e {
        Some(e) => expr_code(p, e, target),
        None => {
            p.vdbe().add_op2(op::NULL, 0, target);
        }
    }
}

/// `sqlite3ExprCodeCopy`
pub fn expr_code_copy(p: &mut Parse, e: &Expr, target: i32) {
    let mut d = expr_dup(e);
    expr_code(p, &mut d, target);
}

/// `sqlite3ExprCodeFactorable`
pub fn expr_code_factorable(p: &mut Parse, e: &mut Expr, target: i32) {
    if p.ok_const_factor && is_constant_not_join(p, e) {
        run_just_once(p, e, target);
    } else {
        expr_code_copy(p, e, target);
    }
}

/// `sqlite3ExprCodeExprList`: returns the number of values coded.
pub fn expr_code_expr_list(
    p: &mut Parse,
    l: &mut ExprList,
    target: i32,
    src_reg: i32,
    flags: u8,
) -> i32 {
    let copy_op = if flags & ecel::DUP != 0 {
        op::COPY
    } else {
        op::S_COPY
    };
    let mut flags = flags;
    if !const_factor_ok(p) {
        flags &= !ecel::FACTOR;
    }
    let mut n = l.a.len() as i32;
    let mut i: i32 = 0;
    for it in &mut l.a {
        let j = i32::from(it.i_order_by_col);
        let e = it.expr.as_deref_mut().expect("an expression");
        if flags & ecel::REF != 0 && j > 0 {
            if flags & ecel::OMITREF != 0 {
                n -= 1;
                continue;
            }
            p.vdbe().add_op2(copy_op, j + src_reg - 1, target + i);
        } else if flags & ecel::FACTOR != 0 && is_constant_not_join(p, e) {
            run_just_once(p, e, target + i);
        } else {
            let in_reg = expr_code_target(p, e, target + i);
            if in_reg != target + i {
                let v = p.vdbe();
                let o = v.get_last_op();
                if copy_op == op::COPY
                    && o.opcode == op::COPY
                    && o.p1 + o.p3 + 1 == in_reg
                    && o.p2 + o.p3 + 1 == target + i
                    && o.p5 == 0
                {
                    o.p3 += 1;
                } else {
                    v.add_op2(copy_op, in_reg, target + i);
                }
            }
        }
        i += 1;
    }
    n
}

/// `sqlite3ExprCodeMove`
pub fn expr_code_move(p: &mut Parse, from: i32, to: i32, n: i32) {
    p.vdbe().add_op3(op::MOVE, from, to, n);
}

/// `exprCodeVector`: returns the first register and the one to release.
fn expr_code_vector(p: &mut Parse, e: &mut Expr) -> (i32, i32) {
    let n = expr_vector_size(e) as i32;
    if n == 1 {
        return expr_code_temp(p, e);
    }
    if e.op == tk::SELECT {
        return (code_subselect(p, e), 0);
    }
    let r = p.n_mem + 1;
    p.n_mem += n;
    if let ExprX::List(l) = &mut e.x {
        for (i, it) in l.a.iter_mut().enumerate() {
            expr_code_factorable(p, it.expr.as_deref_mut().expect("a field"), r + i as i32);
        }
    }
    (r, 0)
}

/// `setDoNotMergeFlagOnCopy`
fn set_do_not_merge_flag_on_copy(p: &mut Parse) {
    let v = p.vdbe();
    if v.get_last_op().opcode == op::COPY {
        v.change_p5(1);
    }
}

/// `codeReal`
fn code_real(p: &mut Parse, z: &[u8], negate: bool, mem: i32) {
    let mut value = atof(z).value;
    if negate {
        value = -value;
    }
    p.vdbe().add_double(mem, value);
}

/// `codeInteger`
fn code_integer(p: &mut Parse, e: &Expr, neg: bool, mem: i32) {
    if e.has(ep::INT_VALUE) {
        let i = if neg {
            e.i_value.wrapping_neg()
        } else {
            e.i_value
        };
        p.vdbe().add_op2(op::INTEGER, i, mem);
    } else {
        let z = e.token.clone().unwrap_or_default();
        let (value, c) = dec_or_hex_to_i64(&z);
        if (c == AtoiStatus::TwoPow63 && !neg)
            || c == AtoiStatus::Overflow
            || (neg && value == SMALLEST_INT64)
        {
            if strnicmp(Some(&z), Some(b"0x"), 2) == 0 {
                let sign = if neg { "-" } else { "" };
                p.error_msg(format!(
                    "hex literal too big: {sign}{}",
                    crate::util::bstr::bstr(&z)
                ));
            } else {
                code_real(p, &z, neg, mem);
            }
        } else {
            let value = if neg {
                if c == AtoiStatus::TwoPow63 {
                    SMALLEST_INT64
                } else {
                    value.wrapping_neg()
                }
            } else {
                value
            };
            p.vdbe().add_int64(mem, value);
        }
    }
}

/// `sqlite3HexToBlob` of the digits of an `x'...'` literal.
fn hex_to_blob(z: &[u8]) -> Vec<u8> {
    use crate::util::ctype::hex_to_int;
    z.chunks(2)
        .filter(|c| c.len() == 2)
        .map(|c| (hex_to_int(c[0]) << 4) | hex_to_int(c[1]))
        .collect()
}

/// `exprComputeOperands`: (`r1`, `r2`, free1, free2, `addrIsNull`).
fn compute_operands(p: &mut Parse, e: &mut Expr) -> (i32, i32, i32, i32, i32) {
    let rhs_first = eval_rhs_first(e);
    let mut r2 = 0;
    let mut f2 = 0;
    let mut addr_is_null = 0;
    if rhs_first && expr_can_be_null(p.db, e.right.as_deref().expect("an operand")) {
        let (r, f) = expr_code_temp(p, e.right.as_deref_mut().expect("an operand"));
        r2 = r;
        f2 = f;
        addr_is_null = p.vdbe().add_op1(op::IS_NULL, r2);
        p.comment("skip left operand");
    }
    let (r1, f1) = expr_code_temp(p, e.left.as_deref_mut().expect("an operand"));
    if addr_is_null == 0 {
        if e.right.as_deref().expect("an operand").has(ep::SUBQUERY)
            && expr_can_be_null(p.db, e.left.as_deref().expect("an operand"))
        {
            addr_is_null = p.vdbe().add_op1(op::IS_NULL, r1);
            p.comment("skip right operand");
        }
        let (r, f) = expr_code_temp(p, e.right.as_deref_mut().expect("an operand"));
        r2 = r;
        f2 = f;
    }
    (r1, r2, f1, f2, addr_is_null)
}

/// `exprEvalRhsFirst`
fn eval_rhs_first(e: &Expr) -> bool {
    e.left.as_deref().is_some_and(|l| l.has(ep::SUBQUERY))
        && !e.right.as_deref().is_some_and(|r| r.has(ep::SUBQUERY))
}

/// `sqlite3ExprSimplifiedAndOr`: which node (a path of left/right steps)
/// `e` simplifies to.
pub fn simplified_and_or_path(e: &Expr) -> Vec<bool> {
    if e.op == tk::AND || e.op == tk::OR {
        let rp = simplified_and_or_path(e.right.as_deref().expect("an operand"));
        let lp = simplified_and_or_path(e.left.as_deref().expect("an operand"));
        let r = follow(e.right.as_deref().expect("an operand"), &rp);
        let l = follow(e.left.as_deref().expect("an operand"), &lp);
        let pick = |right: bool| {
            let mut v = vec![right];
            v.extend(if right { rp.clone() } else { lp.clone() });
            v
        };
        if always_true(l) || always_false(r) {
            return pick(e.op == tk::AND);
        } else if always_true(r) || always_false(l) {
            return pick(e.op != tk::AND);
        }
    }
    Vec::new()
}

pub fn follow<'e>(e: &'e Expr, path: &[bool]) -> &'e Expr {
    let mut x = e;
    for &right in path {
        x = if right {
            x.right.as_deref()
        } else {
            x.left.as_deref()
        }
        .expect("an operand");
    }
    x
}

pub fn follow_mut<'e>(e: &'e mut Expr, path: &[bool]) -> &'e mut Expr {
    let mut x = e;
    for &right in path {
        x = if right {
            x.right.as_deref_mut()
        } else {
            x.left.as_deref_mut()
        }
        .expect("an operand");
    }
    x
}

/// `exprCodeTargetAndOr`: returns (result register, temp to free).
fn code_and_or(p: &mut Parse, e: &mut Expr, target: i32) -> (i32, i32) {
    let o = e.op;
    let path = simplified_and_or_path(e);
    if !path.is_empty() {
        let alt = follow_mut(e, &path);
        let r1 = expr_code_target(p, alt, target);
        p.vdbe().add_op3(op::AND, r1, r1, target);
        return (target, 0);
    }
    let skip_op = if o == tk::AND { op::IF_NOT } else { op::IF };
    let (r1, r2, addr_skip, reg_ss, free);
    if eval_rhs_first(e) {
        let r = expr_code_target(p, e.right.as_deref_mut().expect("an operand"), target);
        r2 = r;
        reg_ss = r;
        addr_skip = p.vdbe().add_op1(skip_op, r2);
        p.comment("skip left operand");
        let (a, f) = expr_code_temp(p, e.left.as_deref_mut().expect("an operand"));
        r1 = a;
        free = f;
    } else {
        r1 = expr_code_target(p, e.left.as_deref_mut().expect("an operand"), target);
        if e.right.as_deref().expect("an operand").has(ep::SUBQUERY) {
            reg_ss = r1;
            addr_skip = p.vdbe().add_op1(skip_op, r1);
            p.comment("skip right operand");
        } else {
            reg_ss = 0;
            addr_skip = 0;
        }
        let (b, f) = expr_code_temp(p, e.right.as_deref_mut().expect("an operand"));
        r2 = b;
        free = f;
    }
    p.vdbe().add_op3(o, r2, r1, target);
    if addr_skip != 0 {
        let v = p.vdbe();
        let a = v.current_addr() + 2;
        v.add_op2(op::GOTO, 0, a);
        v.jump_here(addr_skip);
        v.add_op3(op::OR, reg_ss, reg_ss, target);
        v.comment("short-circut value");
    }
    (target, free)
}

/// Take the expression out of a slot (to build a temporary tree around it,
/// as C points at it); [`put_back`] returns it.
fn take(slot: &mut Option<Box<Expr>>) -> Box<Expr> {
    slot.take().expect("an expression")
}

fn put_back(slot: &mut Option<Box<Expr>>, e: Box<Expr>) {
    *slot = Some(e);
}

/// `sqlite3ExprCodeTarget`: code `e`; the result is in `target`, or in the
/// register returned.
#[allow(clippy::too_many_lines)]
pub fn expr_code_target(p: &mut Parse, e: &mut Expr, target: i32) -> i32 {
    if !p.idx_epr.is_empty() && !e.has(ep::LEAF) {
        let r = indexed_expr_lookup(p, e, target);
        if r >= 0 {
            return r;
        }
    }
    let mut in_reg = target;
    let mut free1 = 0;
    let mut free2 = 0;
    let mut o = e.op;
    let mut p5 = 0;
    match o {
        tk::AGG_COLUMN => {
            let ai = &p.agg_infos[usize::from(e.agg) - 1];
            if e.i_agg as usize >= ai.cols.len() {
                p.vdbe().add_op2(op::NULL, 0, target);
            } else if !ai.direct_mode {
                return ai.column_reg(i32::from(e.i_agg));
            } else if ai.use_sorting_idx {
                let col = &ai.cols[e.i_agg as usize];
                let (ptab, sc, ic) = (ai.sorting_idx_ptab, col.i_sorter_column, col.i_column);
                let t = col.tab.clone();
                p.vdbe().add_op3(op::COLUMN, ptab, sc, target);
                if let Some(t) =
                    t.and_then(|t| super::exprinfo::with_tab(p.db, &t, super::schema::Table::clone))
                {
                    let mut c = t.name.clone();
                    if ic < 0 {
                        c.extend_from_slice(b".rowid");
                        p.vdbe().comment(c);
                    } else {
                        c.push(b'.');
                        c.extend_from_slice(&t.cols[ic as usize].name);
                        p.vdbe().comment(c);
                        if t.cols[ic as usize].affinity == crate::vdbe::mem::aff::REAL {
                            p.vdbe().add_op1(op::REAL_AFFINITY, target);
                        }
                    }
                }
                return target;
            } else if super::exprinfo::expr_tab(e).is_none() {
                p.vdbe()
                    .add_op3(op::COLUMN, e.i_table, i32::from(e.i_column), target);
                return target;
            } else {
                return code_column(p, e, target);
            }
        }
        tk::COLUMN => {
            return code_column(p, e, target);
        }
        tk::INTEGER => {
            code_integer(p, e, false, target);
            return target;
        }
        tk::TRUEFALSE => {
            let t = i32::from(truth_value(e));
            p.vdbe().add_op2(op::INTEGER, t, target);
            return target;
        }
        tk::FLOAT => {
            let z = e.token.clone().unwrap_or_default();
            code_real(p, &z, false, target);
            return target;
        }
        tk::STRING => {
            let z = e.token.clone().unwrap_or_default();
            p.vdbe().add_op4(op::STRING8, 0, target, 0, P4::Str(z));
            return target;
        }
        tk::NULLS => {
            let n = match e.y {
                ExprY::NReg(n) => n,
                _ => 1,
            };
            p.vdbe().add_op3(op::NULL, 0, target, target + n - 1);
            return target;
        }
        tk::BLOB => {
            let tok = e.token.clone().unwrap_or_default();
            let z = &tok[2.min(tok.len())..];
            let n = z.len() as i32 - 1;
            let blob = hex_to_blob(&z[..n.max(0) as usize]);
            p.vdbe().add_op4(op::BLOB, n / 2, target, 0, P4::Str(blob));
            return target;
        }
        tk::VARIABLE => {
            p.vdbe()
                .add_op2(op::VARIABLE, i32::from(e.i_column), target);
            return target;
        }
        tk::REGISTER => return e.i_table,
        tk::CAST => {
            expr_code_opt(p, e.left.as_deref_mut(), target);
            let a = affinity_type(e.token.as_deref().unwrap_or_default(), None);
            p.vdbe().add_op2(op::CAST, target, i32::from(a));
            return in_reg;
        }
        tk::IS | tk::ISNOT | tk::LT | tk::LE | tk::GT | tk::GE | tk::NE | tk::EQ => {
            if o == tk::IS || o == tk::ISNOT {
                o = if o == tk::IS { tk::EQ } else { tk::NE };
                p5 = NULLEQ;
            }
            if is_vector(e.left.as_deref().expect("an operand")) {
                code_vector_compare(p, e, target, o, p5);
            } else {
                let (r1, r2, addr_is_null);
                if e.has(ep::SUBQUERY) && p5 != NULLEQ {
                    let (a, b, f1, f2, n) = compute_operands(p, e);
                    r1 = a;
                    r2 = b;
                    free1 = f1;
                    free2 = f2;
                    addr_is_null = n;
                } else {
                    let (a, f1) = expr_code_temp(p, e.left.as_deref_mut().expect("an operand"));
                    let (b, f2) = expr_code_temp(p, e.right.as_deref_mut().expect("an operand"));
                    r1 = a;
                    r2 = b;
                    free1 = f1;
                    free2 = f2;
                    addr_is_null = 0;
                }
                p.vdbe().add_op2(op::INTEGER, 1, in_reg);
                let dest = p.current_addr() + 2;
                code_compare(
                    p,
                    e.left.as_deref().expect("an operand"),
                    e.right.as_deref().expect("an operand"),
                    o,
                    r1,
                    r2,
                    dest,
                    p5,
                    e.has(ep::COMMUTED),
                );
                let v = p.vdbe();
                if p5 == NULLEQ {
                    v.add_op2(op::INTEGER, 0, in_reg);
                } else {
                    v.add_op3(op::ZERO_OR_NULL, r1, in_reg, r2);
                    if addr_is_null != 0 {
                        let a = v.current_addr() + 2;
                        v.add_op2(op::GOTO, 0, a);
                        v.jump_here(addr_is_null);
                        v.add_op2(op::NULL, 0, in_reg);
                    }
                }
            }
        }
        tk::AND | tk::OR => {
            let (r, f) = code_and_or(p, e, target);
            in_reg = r;
            free1 = f;
        }
        tk::PLUS
        | tk::STAR
        | tk::MINUS
        | tk::REM
        | tk::BITAND
        | tk::BITOR
        | tk::SLASH
        | tk::LSHIFT
        | tk::RSHIFT
        | tk::CONCAT => {
            let (r1, r2, addr_is_null);
            if e.has(ep::SUBQUERY) {
                let (a, b, f1, f2, n) = compute_operands(p, e);
                r1 = a;
                r2 = b;
                free1 = f1;
                free2 = f2;
                addr_is_null = n;
            } else {
                let (a, f1) = expr_code_temp(p, e.left.as_deref_mut().expect("an operand"));
                let (b, f2) = expr_code_temp(p, e.right.as_deref_mut().expect("an operand"));
                r1 = a;
                r2 = b;
                free1 = f1;
                free2 = f2;
                addr_is_null = 0;
            }
            let v = p.vdbe();
            v.add_op3(o, r2, r1, target);
            if addr_is_null != 0 {
                let a = v.current_addr() + 2;
                v.add_op2(op::GOTO, 0, a);
                v.jump_here(addr_is_null);
                v.add_op2(op::NULL, 0, target);
                v.comment("short-circut value");
            }
        }
        tk::UMINUS => {
            let left = e.left.as_deref_mut().expect("an operand");
            if left.op == tk::INTEGER {
                code_integer(p, left, true, target);
                return target;
            } else if left.op == tk::FLOAT {
                let z = left.token.clone().unwrap_or_default();
                code_real(p, &z, true, target);
                return target;
            }
            let mut zero = Expr::new(tk::INTEGER);
            zero.flags = ep::INT_VALUE | ep::TOKEN_ONLY;
            let (r1, f1) = expr_code_temp(p, &mut zero);
            let (r2, f2) = expr_code_temp(p, left);
            free1 = f1;
            free2 = f2;
            p.vdbe().add_op3(op::SUBTRACT, r2, r1, target);
        }
        tk::BITNOT | tk::NOT => {
            let (r1, f1) = expr_code_temp(p, e.left.as_deref_mut().expect("an operand"));
            free1 = f1;
            p.vdbe().add_op2(o, r1, in_reg);
        }
        tk::TRUTH => {
            let (r1, f1) = expr_code_temp(p, e.left.as_deref_mut().expect("an operand"));
            free1 = f1;
            let is_true = i32::from(truth_value(e.right.as_deref().expect("TRUE or FALSE")));
            let b_normal = i32::from(e.op2 == tk::IS);
            p.vdbe().add_op4_int(
                op::IS_TRUE,
                r1,
                in_reg,
                i32::from(is_true == 0),
                is_true ^ b_normal,
            );
        }
        tk::ISNULL | tk::NOTNULL => {
            p.vdbe().add_op2(op::INTEGER, 1, target);
            let (r1, f1) = expr_code_temp(p, e.left.as_deref_mut().expect("an operand"));
            free1 = f1;
            let v = p.vdbe();
            let addr = v.add_op1(o, r1);
            v.add_op2(op::INTEGER, 0, target);
            v.jump_here(addr);
        }
        tk::AGG_FUNCTION => {
            if e.agg == 0
                || e.i_agg < 0
                || e.i_agg as usize >= p.agg_infos[usize::from(e.agg) - 1].funcs.len()
            {
                let name = crate::util::bstr::bstr(e.token.as_deref().unwrap_or_default());
                p.error_msg(format!("misuse of aggregate: {name}()"));
            } else {
                return p.agg_infos[usize::from(e.agg) - 1].func_reg(i32::from(e.i_agg));
            }
        }
        tk::FUNCTION => return code_function(p, e, target),
        tk::EXISTS | tk::SELECT => {
            let n_col = e
                .select()
                .and_then(|s| s.e_list.as_ref())
                .map_or(0, |l| l.a.len());
            if o == tk::SELECT && n_col != 1 {
                subselect_error(p, n_col, 1);
            } else {
                return code_subselect(p, e);
            }
        }
        tk::SELECT_COLUMN => {
            // C shares the subquery between the fields (`pLeft`); here each
            // field has a copy, and the register of the one coded is
            // remembered by SELECT.
            let n = {
                let within = p.within_rj_subrtn;
                let left = e.left.as_deref_mut().expect("a subquery");
                let id = left.select().map_or(0, |s| s.sel_id);
                if let Some(&(_, r, o2)) = p.subq_columns.iter().find(|x| x.0 == id) {
                    if within <= o2 && (left.i_table == 0 || left.op2 < o2) {
                        left.i_table = r;
                        left.op2 = o2;
                    }
                }
                if left.i_table == 0 || within > left.op2 {
                    left.i_table = code_subselect(p, left);
                    left.op2 = p.within_rj_subrtn;
                    p.subq_columns.retain(|x| x.0 != id);
                    p.subq_columns.push((id, left.i_table, left.op2));
                }
                expr_vector_size(left) as i32
            };
            if e.i_table != n {
                let msg = format!("{} columns assigned {} values", e.i_table, n);
                p.error_msg(msg);
            }
            return e.left.as_deref().expect("a subquery").i_table + i32::from(e.i_column);
        }
        tk::IN => {
            let dest_if_false = p.make_label();
            let dest_if_null = p.make_label();
            p.vdbe().add_op2(op::NULL, 0, target);
            expr_code_in(p, e, dest_if_false, dest_if_null);
            p.vdbe().add_op2(op::INTEGER, 1, target);
            p.resolve_label(dest_if_false);
            p.vdbe().add_op2(op::ADD_IMM, target, 0);
            p.resolve_label(dest_if_null);
            return target;
        }
        tk::BETWEEN => {
            code_between(p, e, target, None, 0);
            return target;
        }
        tk::COLLATE => {
            if !e.has(ep::COLLATE) {
                expr_code_opt(p, e.left.as_deref_mut(), target);
                p.vdbe().add_op1(op::CLR_SUBTYPE, target);
                return target;
            }
            return code_left_or_null(p, e, target);
        }
        tk::SPAN | tk::UPLUS => return code_left_or_null(p, e, target),
        tk::VECTOR => p.error_msg("row value misused"),
        tk::IF_NULL_ROW => {
            if e.agg != 0 {
                let ai = &p.agg_infos[usize::from(e.agg) - 1];
                if !ai.direct_mode {
                    in_reg = ai.column_reg(i32::from(e.i_agg));
                    return in_reg;
                }
                if ai.use_sorting_idx {
                    let (ptab, sc) = (
                        ai.sorting_idx_ptab,
                        ai.cols[e.i_agg as usize].i_sorter_column,
                    );
                    p.vdbe().add_op3(op::COLUMN, ptab, sc, target);
                    return target;
                }
            }
            let saved = p.ok_const_factor;
            let addr = p.vdbe().add_op3(op::IF_NULL_ROW, e.i_table, 0, target);
            p.ok_const_factor = false;
            expr_code_opt(p, e.left.as_deref_mut(), target);
            p.ok_const_factor = saved;
            p.vdbe().jump_here(addr);
        }
        tk::CASE => code_case(p, e, target),
        tk::RAISE => {
            if p.trigger_tab.is_none() && p.nested == 0 {
                p.error_msg("RAISE() may only be used within a trigger-program");
                return 0;
            }
            if e.aff_expr == super::ast::oe::ABORT {
                p.may_abort();
            }
            if e.aff_expr == super::ast::oe::IGNORE {
                p.vdbe()
                    .add_op2(op::HALT, 0, i32::from(super::ast::oe::IGNORE));
            } else {
                let (r1, f1) = match e.left.as_deref_mut() {
                    Some(l) => expr_code_temp(p, l),
                    None => (0, 0),
                };
                free1 = f1;
                let err = if p.trigger_tab.is_some() {
                    crate::error::ErrorCode::CONSTRAINT_TRIGGER.0
                } else {
                    crate::error::ErrorCode::ERROR.0
                };
                p.vdbe().add_op3(op::HALT, err, i32::from(e.aff_expr), r1);
            }
        }
        tk::TRIGGER => {
            let tab = match &e.y {
                ExprY::Tab(t) => super::exprinfo::with_tab(p.db, t, super::schema::Table::clone),
                _ => None,
            };
            let Some(tab) = tab else {
                p.not_yet("a trigger column");
                return target;
            };
            let i_col = e.i_column;
            let p1 = e.i_table * (tab.cols.len() as i32 + 1)
                + 1
                + i32::from(tab.column_to_storage(i_col));
            p.vdbe().add_op2(op::PARAM, p1, target);
            let col = if i_col < 0 {
                b"rowid".to_vec()
            } else {
                tab.cols[i_col as usize].name.clone()
            };
            p.comment(format!(
                "r[{target}]={}.{}",
                if e.i_table != 0 { "new" } else { "old" },
                crate::util::bstr::bstr(&col)
            ));
            let c_aff = if i_col < 0 {
                aff::INTEGER
            } else {
                tab.cols[i_col as usize].affinity
            };
            if i_col >= 0 && c_aff == aff::REAL {
                p.vdbe().add_op1(op::REAL_AFFINITY, target);
            }
            return target;
        }
        _ => {
            p.vdbe().add_op2(op::NULL, 0, target);
            return target;
        }
    }
    p.release_temp_reg(free1);
    p.release_temp_reg(free2);
    in_reg
}

/// The `expr_code_doover` of `sqlite3ExprCodeTarget`: code the left
/// operand (NULL if there is none).
fn code_left_or_null(p: &mut Parse, e: &mut Expr, target: i32) -> i32 {
    match e.left.as_deref_mut() {
        Some(l) => expr_code_target(p, l, target),
        None => {
            p.vdbe().add_op2(op::NULL, 0, target);
            target
        }
    }
}

/// `sqlite3ExprCodeTarget` of an optional expression.
pub fn expr_code_target_opt(p: &mut Parse, e: Option<&mut Expr>, target: i32) -> i32 {
    match e {
        Some(e) => expr_code_target(p, e, target),
        None => {
            p.vdbe().add_op2(op::NULL, 0, target);
            target
        }
    }
}

/// `sqlite3SubselectError`
pub fn subselect_error(p: &mut Parse, n_actual: usize, n_expect: usize) {
    if p.n_err == 0 {
        p.error_msg(format!(
            "sub-select returns {n_actual} columns - expected {n_expect}"
        ));
    }
}

/// `sqlite3VectorErrorMsg`
pub fn vector_error_msg(p: &mut Parse, e: &Expr) {
    if let Some(s) = e.select() {
        subselect_error(p, s.e_list.as_ref().map_or(0, |l| l.a.len()), 1);
    } else {
        p.error_msg("row value misused");
    }
}

/// The `TK_FUNCTION` case of `sqlite3ExprCodeTarget`.
fn code_function(p: &mut Parse, e: &mut Expr, target: i32) -> i32 {
    if e.has(ep::WIN_FUNC) {
        return match &e.y {
            ExprY::Win(w) => w.reg_result,
            _ => target,
        };
    }
    if const_factor_ok(p) && is_constant_not_join(p, e) {
        return run_just_once(p, e, -1);
    }
    let n_farg = e.list().map_or(0, |l| l.a.len());
    let enc = p.db.enc as u8;
    let name = e.token.clone().unwrap_or_default();
    let def = find_func_def(p.db, &name, n_farg as i32, enc);
    let ok = def.as_ref().is_some_and(|(d, b)| {
        !b.is_agg
            && !(d.func_flags & func::INTERNAL != 0
                && p.nested == 0
                && p.db.m_db_flags & crate::connection::DBFLAG_INTERNAL_FUNC == 0)
    });
    if !ok {
        p.error_msg(format!(
            "unknown function: {}()",
            crate::util::bstr::bstr(&name)
        ));
        return target;
    }
    let (def, _) = def.expect("a function");
    let flags = def.func_flags;
    if flags & func::INLINE != 0 && n_farg > 0 {
        let id = inline_id(&def.name);
        let ExprX::List(l) = &mut e.x else {
            unreachable!()
        };
        return code_inline_function(p, l, id, target);
    } else if flags & (func::DIRECT | func::UNSAFE) != 0 {
        super::resolve::expr_function_usable(p, e, flags);
    }
    let mut const_mask: u32 = 0;
    let mut coll: Option<Arc<CollSeq>> = None;
    if let ExprX::List(l) = &mut e.x {
        for (i, it) in l.a.iter_mut().enumerate() {
            let a = it.expr.as_deref_mut().expect("an argument");
            if i < 32 && super::expr::is_constant(Some(&*p), a) {
                const_mask |= 1u32 << i;
            }
            if flags & funcflag::NEEDCOLL != 0 && coll.is_none() {
                coll = expr_coll(p, a);
            }
        }
    }
    let r1;
    if let ExprX::List(l) = &mut e.x {
        if const_mask != 0 {
            r1 = p.n_mem + 1;
            p.n_mem += n_farg as i32;
        } else {
            r1 = p.get_temp_range(n_farg as i32);
        }
        if flags & (funcflag::LENGTH | funcflag::TYPEOF) != 0 {
            let a0 = l.a[0].expr.as_deref_mut().expect("an argument");
            if a0.op == tk::COLUMN || a0.op == tk::AGG_COLUMN {
                a0.op2 = (flags & 0xc0) as u8;
            }
        }
        expr_code_expr_list(p, l, r1, 0, ecel::FACTOR);
    } else {
        r1 = 0;
    }
    // A function overloaded by the virtual table of its first argument
    // (the second, for the infix LIKE, GLOB, REGEXP and MATCH).
    let mut def = def;
    if let ExprX::List(l) = &e.x {
        let k = if n_farg >= 2 && e.has(ep::INFIX_FUNC) {
            1
        } else {
            0
        };
        if n_farg > 0 {
            if let Some(a) = l.a[k].expr.as_deref() {
                def = super::vtab::overload_function(p.db, def, n_farg as i32, a);
            }
        }
    }
    if flags & funcflag::NEEDCOLL != 0 {
        let c = coll.unwrap_or_else(|| {
            let e = p.db.enc;
            coll_seq(p.db, b"BINARY", e)
        });
        p.vdbe().add_op4(op::COLL_SEQ, 0, 0, 0, P4::CollSeq(c));
    }
    p.vdbe().add_function_call(
        const_mask as i32,
        r1,
        target,
        n_farg as i32,
        def,
        i32::from(e.op2),
    );
    if n_farg > 0 && const_mask == 0 {
        p.release_temp_range(r1, n_farg as i32);
    }
    target
}

/// `exprCodeInlineFunction`
fn code_inline_function(p: &mut Parse, args: &mut ExprList, id: i32, target: i32) -> i32 {
    match id {
        inline::COALESCE => {
            let end = p.make_label();
            expr_code_opt(p, args.a[0].expr.as_deref_mut(), target);
            for i in 1..args.a.len() {
                p.vdbe().add_op2(op::NOT_NULL, target, end);
                expr_code_opt(p, args.a[i].expr.as_deref_mut(), target);
            }
            set_do_not_merge_flag_on_copy(p);
            p.resolve_label(end);
            target
        }
        inline::IIF => {
            let mut case = Expr::new(tk::CASE);
            case.x = ExprX::List(Box::new(std::mem::take(args)));
            let r = expr_code_target(p, &mut case, target);
            if let ExprX::List(l) = case.x {
                *args = *l;
            }
            r
        }
        inline::SQLITE_OFFSET => {
            p.vdbe().add_op2(op::NULL, 0, target);
            target
        }
        inline::EXPR_COMPARE => {
            let r = expr_compare(args.a[0].expr.as_deref(), args.a[1].expr.as_deref(), -1);
            p.vdbe().add_op2(op::INTEGER, r, target);
            target
        }
        inline::EXPR_IMPLIES_EXPR => {
            let c = super::exprinfo::VarCtx::of(p);
            let r = super::exprinfo::expr_implies_expr_v(
                Some(&c),
                args.a[0].expr.as_deref().expect("an argument"),
                args.a[1].expr.as_deref().expect("an argument"),
                -1,
            );
            c.apply(p);
            p.vdbe().add_op2(op::INTEGER, i32::from(r), target);
            target
        }
        inline::IMPLIES_NONNULL_ROW => {
            let a1 = args.a[1].expr.as_deref().expect("an argument");
            if a1.op == tk::COLUMN {
                let r = super::exprinfo::implies_non_null_row(
                    p.db,
                    args.a[0].expr.as_deref(),
                    a1.i_table,
                    true,
                );
                p.vdbe().add_op2(op::INTEGER, i32::from(r), target);
            } else {
                p.vdbe().add_op2(op::NULL, 0, target);
            }
            target
        }
        inline::AFFINITY => {
            const AZ: [&str; 6] = ["blob", "text", "numeric", "integer", "real", "flexnum"];
            let a = expr_affinity(p.db, args.a[0].expr.as_deref().expect("an argument"));
            let z = if a <= aff::NONE {
                "none"
            } else {
                AZ[usize::from(a.min(AFF_FLEXNUM) - aff::BLOB)]
            };
            p.vdbe().load_string(target, z);
            target
        }
        _ => expr_code_target_opt(p, args.a[0].expr.as_deref_mut(), target),
    }
}

/// The `TK_CASE` case of `sqlite3ExprCodeTarget`.
fn code_case(p: &mut Parse, e: &mut Expr, target: i32) {
    let end_label = p.make_label();
    let mut base: Option<Box<Expr>> = None;
    if let Some(x) = e.left.as_deref() {
        let mut d = expr_dup(x);
        let (r, _) = expr_code_vector(p, &mut d);
        expr_to_register(&mut d, r);
        base = Some(d);
    }
    let ExprX::List(l) = &mut e.x else { return };
    let n = l.a.len();
    let mut i = 0;
    while i + 1 < n {
        let next_case = p.make_label();
        match &base {
            Some(b) => {
                let mut cmp = Expr::new(tk::EQ);
                cmp.left = Some(b.clone());
                cmp.right = Some(take(&mut l.a[i].expr));
                if_false(p, &mut cmp, next_case, JUMPIFNULL);
                put_back(&mut l.a[i].expr, cmp.right.take().expect("the WHEN"));
            }
            None => {
                if_false(
                    p,
                    l.a[i].expr.as_deref_mut().expect("a WHEN"),
                    next_case,
                    JUMPIFNULL,
                );
            }
        }
        expr_code_opt(p, l.a[i + 1].expr.as_deref_mut(), target);
        p.vdbe().goto(end_label);
        p.resolve_label(next_case);
        i += 2;
    }
    if n % 2 == 1 {
        expr_code_opt(p, l.a[n - 1].expr.as_deref_mut(), target);
    } else {
        p.vdbe().add_op2(op::NULL, 0, target);
    }
    set_do_not_merge_flag_on_copy(p);
    p.resolve_label(end_label);
}

/// A conditional jump (`sqlite3ExprIfTrue` or `IfFalse`).
type JumpFn = fn(&mut Parse, &mut Expr, i32, i32);

/// `exprCodeBetween`
fn code_between(p: &mut Parse, e: &mut Expr, dest: i32, jump: Option<JumpFn>, jump_if_null: i32) {
    let mut del = expr_dup(e.left.as_deref().expect("an operand"));
    let (r, free) = expr_code_vector(p, &mut del);
    expr_to_register(&mut del, r);
    let ExprX::List(l) = &mut e.x else { return };
    let mut comp_left = Expr::new(tk::GE);
    comp_left.left = Some(del.clone());
    comp_left.right = Some(take(&mut l.a[0].expr));
    let mut comp_right = Expr::new(tk::LE);
    comp_right.left = Some(del);
    comp_right.right = Some(take(&mut l.a[1].expr));
    let mut and = Expr::new(tk::AND);
    and.left = Some(Box::new(comp_left));
    and.right = Some(Box::new(comp_right));
    match jump {
        Some(f) => f(p, &mut and, dest, jump_if_null),
        None => {
            // (C marks the shared operand EP_OuterON.)
            for side in [and.left.as_deref_mut(), and.right.as_deref_mut()]
                .into_iter()
                .flatten()
            {
                if let Some(x) = side.left.as_deref_mut() {
                    x.flags |= ep::OUTER_ON;
                }
            }
            expr_code_target(p, &mut and, dest);
        }
    }
    p.release_temp_reg(free);
    let mut cl = and.left.take().expect("the GE");
    let mut cr = and.right.take().expect("the LE");
    put_back(&mut l.a[0].expr, cl.right.take().expect("the lower bound"));
    put_back(&mut l.a[1].expr, cr.right.take().expect("the upper bound"));
}

/// `exprVectorRegister`: the register of field `i` of `vector` and the
/// expression for it (a copy where C makes a temporary node); also the
/// register to release.
fn vector_register(
    p: &mut Parse,
    vector: &mut Expr,
    i: usize,
    reg_select: i32,
) -> (i32, Box<Expr>, i32) {
    match vector.op {
        tk::REGISTER => {
            let x = Box::new(vector_field(vector, i).clone());
            (vector.i_table + i as i32, x, 0)
        }
        tk::SELECT => {
            let mut t = Expr::new(tk::SELECT_COLUMN);
            t.left = Some(Box::new(vector.clone()));
            t.i_column = i as i16;
            t.i_table = vector
                .select()
                .and_then(|s| s.e_list.as_ref())
                .map_or(0, |l| l.a.len()) as i32;
            (reg_select + i as i32, Box::new(t), 0)
        }
        tk::VECTOR => {
            let ExprX::List(l) = &mut vector.x else {
                unreachable!()
            };
            let x = l.a[i].expr.as_deref_mut().expect("a field");
            let (r, f) = expr_code_temp(p, x);
            (r, Box::new(x.clone()), f)
        }
        _ => (0, Box::new(vector.clone()), 0),
    }
}

/// `codeVectorCompare`
fn code_vector_compare(p: &mut Parse, e: &mut Expr, dest: i32, o: u8, p5: i32) {
    let n_left = expr_vector_size(e.left.as_deref().expect("an operand"));
    let addr_done = p.make_label();
    let commuted = e.has(ep::COMMUTED);
    if p.n_err > 0 {
        return;
    }
    if n_left != expr_vector_size(e.right.as_deref().expect("an operand")) {
        p.error_msg("row value misused");
        return;
    }
    let mut opx = o;
    if o == tk::LE {
        opx = tk::LT;
    }
    if o == tk::GE {
        opx = tk::GT;
    }
    if o == tk::NE {
        opx = tk::EQ;
    }
    let reg_left = code_subselect_if_select(p, e.left.as_deref_mut().expect("an operand"));
    let reg_right = code_subselect_if_select(p, e.right.as_deref_mut().expect("an operand"));
    p.vdbe().add_op2(op::INTEGER, 1, dest);
    let mut addr_cmp = 0;
    let mut i = 0;
    loop {
        if addr_cmp != 0 {
            p.vdbe().jump_here(addr_cmp);
        }
        let (r1, pl, f1) =
            vector_register(p, e.left.as_deref_mut().expect("an operand"), i, reg_left);
        let (r2, pr, f2) =
            vector_register(p, e.right.as_deref_mut().expect("an operand"), i, reg_right);
        addr_cmp = p.current_addr();
        code_compare(p, &pl, &pr, opx, r1, r2, addr_done, p5, commuted);
        p.release_temp_reg(f1);
        p.release_temp_reg(f2);
        if (opx == tk::LT || opx == tk::GT) && i < n_left - 1 {
            addr_cmp = p.vdbe().add_op0(op::ELSE_EQ);
        }
        if p5 == NULLEQ {
            p.vdbe().add_op2(op::INTEGER, 0, dest);
        } else {
            p.vdbe().add_op3(op::ZERO_OR_NULL, r1, dest, r2);
        }
        if i == n_left - 1 {
            break;
        }
        if opx == tk::EQ {
            p.vdbe().add_op2(op::NOT_NULL, dest, addr_done);
        } else {
            p.vdbe().add_op2(op::GOTO, 0, addr_done);
            if i == n_left - 2 {
                opx = o;
            }
        }
        i += 1;
    }
    p.vdbe().jump_here(addr_cmp);
    p.resolve_label(addr_done);
    if o == tk::NE {
        p.vdbe().add_op2(op::NOT, dest, dest);
    }
}

/// `exprCodeSubselect`
fn code_subselect_if_select(p: &mut Parse, e: &mut Expr) -> i32 {
    if e.op == tk::SELECT {
        code_subselect(p, e)
    } else {
        0
    }
}

/// `sqlite3ExprIfTrue`
pub fn if_true(p: &mut Parse, e: &mut Expr, dest: i32, jump_if_null: i32) {
    let mut jump_if_null = jump_if_null;
    let mut free1 = 0;
    let mut free2 = 0;
    let mut o = e.op;
    match e.op {
        tk::AND | tk::OR => {
            let path = simplified_and_or_path(e);
            if !path.is_empty() {
                if_true(p, follow_mut(e, &path), dest, jump_if_null);
            } else {
                let rhs_first = eval_rhs_first(e);
                let (first, second) = split_operands(e, rhs_first);
                if o == tk::AND {
                    let d2 = p.make_label();
                    if_false(p, first, d2, jump_if_null ^ JUMPIFNULL);
                    if_true(p, second, dest, jump_if_null);
                    p.resolve_label(d2);
                } else {
                    if_true(p, first, dest, jump_if_null);
                    if_true(p, second, dest, jump_if_null);
                }
            }
        }
        tk::NOT => if_false(
            p,
            e.left.as_deref_mut().expect("an operand"),
            dest,
            jump_if_null,
        ),
        tk::TRUTH => {
            let is_not = e.op2 == tk::ISNOT;
            let is_true = truth_value(e.right.as_deref().expect("TRUE or FALSE"));
            let jn = if is_not { JUMPIFNULL } else { 0 };
            if is_true ^ is_not {
                if_true(p, e.left.as_deref_mut().expect("an operand"), dest, jn);
            } else {
                if_false(p, e.left.as_deref_mut().expect("an operand"), dest, jn);
            }
        }
        tk::IS | tk::ISNOT | tk::LT | tk::LE | tk::GT | tk::GE | tk::NE | tk::EQ
            if !is_vector(e.left.as_deref().expect("an operand")) =>
        {
            if o == tk::IS || o == tk::ISNOT {
                o = if o == tk::IS { tk::EQ } else { tk::NE };
                jump_if_null = NULLEQ;
            }
            let (f1, f2) = code_comparison_jump(p, e, o, dest, jump_if_null);
            free1 = f1;
            free2 = f2;
        }
        tk::ISNULL | tk::NOTNULL => {
            let (r1, f1) = expr_code_temp(p, e.left.as_deref_mut().expect("an operand"));
            free1 = f1;
            let v = p.vdbe();
            if f1 != 0 {
                v.typeof_column(r1);
            }
            v.add_op2(o, r1, dest);
        }
        tk::BETWEEN => code_between(p, e, dest, Some(if_true), jump_if_null),
        tk::IN => {
            let dest_if_false = p.make_label();
            let dest_if_null = if jump_if_null != 0 {
                dest
            } else {
                dest_if_false
            };
            expr_code_in(p, e, dest_if_false, dest_if_null);
            p.vdbe().goto(dest);
            p.resolve_label(dest_if_false);
        }
        _ => {
            if always_true(e) {
                p.vdbe().goto(dest);
            } else if always_false(e) {
            } else {
                let (r1, f1) = expr_code_temp(p, e);
                free1 = f1;
                p.vdbe()
                    .add_op3(op::IF, r1, dest, i32::from(jump_if_null != 0));
            }
        }
    }
    p.release_temp_reg(free1);
    p.release_temp_reg(free2);
}

/// The two operands of an AND or OR, in the order they are coded.
fn split_operands(e: &mut Expr, rhs_first: bool) -> (&mut Expr, &mut Expr) {
    let l = e.left.as_deref_mut().expect("an operand");
    let r = e.right.as_deref_mut().expect("an operand");
    if rhs_first {
        (r, l)
    } else {
        (l, r)
    }
}

/// The comparison case of `sqlite3ExprIfTrue` and `IfFalse`: the
/// temporary registers to release.
fn code_comparison_jump(
    p: &mut Parse,
    e: &mut Expr,
    o: u8,
    dest: i32,
    jump_if_null: i32,
) -> (i32, i32) {
    let (r1, r2, f1, f2, addr_is_null);
    if e.has(ep::SUBQUERY) && jump_if_null != NULLEQ {
        let (a, b, x, y, n) = compute_operands(p, e);
        r1 = a;
        r2 = b;
        f1 = x;
        f2 = y;
        addr_is_null = n;
    } else {
        let (a, x) = expr_code_temp(p, e.left.as_deref_mut().expect("an operand"));
        let (b, y) = expr_code_temp(p, e.right.as_deref_mut().expect("an operand"));
        r1 = a;
        r2 = b;
        f1 = x;
        f2 = y;
        addr_is_null = 0;
    }
    code_compare(
        p,
        e.left.as_deref().expect("an operand"),
        e.right.as_deref().expect("an operand"),
        o,
        r1,
        r2,
        dest,
        jump_if_null,
        e.has(ep::COMMUTED),
    );
    if addr_is_null != 0 {
        let v = p.vdbe();
        if jump_if_null != 0 {
            v.change_p2(addr_is_null, dest);
        } else {
            v.jump_here(addr_is_null);
        }
    }
    (f1, f2)
}

/// `sqlite3ExprIfFalse`
pub fn if_false(p: &mut Parse, e: &mut Expr, dest: i32, jump_if_null: i32) {
    let mut jump_if_null = jump_if_null;
    let mut free1 = 0;
    let mut free2 = 0;
    // The opposite comparison (C's arithmetic on the token codes).
    let mut o = ((e.op + (tk::ISNULL & 1)) ^ 1) - (tk::ISNULL & 1);
    match e.op {
        tk::AND | tk::OR => {
            let path = simplified_and_or_path(e);
            if !path.is_empty() {
                if_false(p, follow_mut(e, &path), dest, jump_if_null);
            } else {
                let is_and = e.op == tk::AND;
                let rhs_first = eval_rhs_first(e);
                let (first, second) = split_operands(e, rhs_first);
                if is_and {
                    if_false(p, first, dest, jump_if_null);
                    if_false(p, second, dest, jump_if_null);
                } else {
                    let d2 = p.make_label();
                    if_true(p, first, d2, jump_if_null ^ JUMPIFNULL);
                    if_false(p, second, dest, jump_if_null);
                    p.resolve_label(d2);
                }
            }
        }
        tk::NOT => if_true(
            p,
            e.left.as_deref_mut().expect("an operand"),
            dest,
            jump_if_null,
        ),
        tk::TRUTH => {
            let is_not = e.op2 == tk::ISNOT;
            let is_true = truth_value(e.right.as_deref().expect("TRUE or FALSE"));
            let jn = if is_not { 0 } else { JUMPIFNULL };
            if is_true ^ is_not {
                if_false(p, e.left.as_deref_mut().expect("an operand"), dest, jn);
            } else {
                if_true(p, e.left.as_deref_mut().expect("an operand"), dest, jn);
            }
        }
        tk::IS | tk::ISNOT | tk::LT | tk::LE | tk::GT | tk::GE | tk::NE | tk::EQ
            if !is_vector(e.left.as_deref().expect("an operand")) =>
        {
            if e.op == tk::IS || e.op == tk::ISNOT {
                o = if e.op == tk::IS { tk::NE } else { tk::EQ };
                jump_if_null = NULLEQ;
            }
            let (f1, f2) = code_comparison_jump(p, e, o, dest, jump_if_null);
            free1 = f1;
            free2 = f2;
        }
        tk::ISNULL | tk::NOTNULL => {
            let (r1, f1) = expr_code_temp(p, e.left.as_deref_mut().expect("an operand"));
            free1 = f1;
            let v = p.vdbe();
            if f1 != 0 {
                v.typeof_column(r1);
            }
            v.add_op2(o, r1, dest);
        }
        tk::BETWEEN => code_between(p, e, dest, Some(if_false), jump_if_null),
        tk::IN => {
            if jump_if_null != 0 {
                expr_code_in(p, e, dest, dest);
            } else {
                let dest_if_null = p.make_label();
                expr_code_in(p, e, dest, dest_if_null);
                p.resolve_label(dest_if_null);
            }
        }
        _ => {
            if always_false(e) {
                p.vdbe().goto(dest);
            } else if always_true(e) {
            } else {
                let (r1, f1) = expr_code_temp(p, e);
                free1 = f1;
                p.vdbe()
                    .add_op3(op::IF_NOT, r1, dest, i32::from(jump_if_null != 0));
            }
        }
    }
    p.release_temp_reg(free1);
    p.release_temp_reg(free2);
}

/// `sqlite3ExprIfFalseDup`
pub fn if_false_dup(p: &mut Parse, e: &Expr, dest: i32, jump_if_null: i32) {
    let mut d = expr_dup(e);
    if_false(p, &mut d, dest, jump_if_null);
}

/// `sqlite3ExprCanReturnSubtype`
pub fn can_return_subtype(p: &Parse, e: &Expr) -> bool {
    match e.op {
        tk::CASE | tk::UPLUS | tk::COLLATE | tk::CAST => {}
        tk::FUNCTION | tk::AGG_FUNCTION => {
            let n = e.list().map_or(0, |l| l.a.len());
            if let Some((d, _)) = find_func_def(
                p.db,
                e.token.as_deref().unwrap_or_default(),
                n as i32,
                p.db.enc as u8,
            ) {
                if d.func_flags & funcflag::RESULT_SUBTYPE != 0 {
                    return true;
                }
            }
        }
        _ => return false,
    }
    if e.has(ep::TOKEN_ONLY | ep::LEAF) {
        return false;
    }
    let sub = |x: Option<&Expr>| x.is_some_and(|x| can_return_subtype(p, x));
    if sub(e.left.as_deref()) || sub(e.right.as_deref()) {
        return true;
    }
    if let ExprX::List(l) = &e.x {
        if l.a.iter().any(|it| sub(it.expr.as_deref())) {
            return true;
        }
    }
    if let ExprY::Win(w) = &e.y {
        if e.has(ep::WIN_FUNC) {
            let li = |l: Option<&ExprList>| {
                l.is_some_and(|l| l.a.iter().any(|it| sub(it.expr.as_deref())))
            };
            return li(w.order_by.as_deref())
                || li(w.partition.as_deref())
                || sub(w.filter.as_deref())
                || sub(w.start.as_deref())
                || sub(w.end.as_deref());
        }
    }
    false
}

/// `sqlite3CodeSubselect`: code a scalar or EXISTS subquery as a
/// subroutine; returns the register of its result.
pub fn code_subselect(p: &mut Parse, e: &mut Expr) -> i32 {
    if p.n_err > 0 {
        return 0;
    }
    let sel_id = e.select().map_or(0, |s| s.sel_id);
    if e.has(ep::SUBRTN) {
        p.explain_qp(false, format!("REUSE SUBQUERY {sel_id}"));
        if let ExprY::Sub { i_addr, reg_return } = e.y {
            p.vdbe().add_op2(op::GOSUB, reg_return, i_addr);
        }
        return e.i_table;
    }
    e.flags |= ep::SUBRTN;
    p.n_mem += 1;
    let reg_return = p.n_mem;
    let i_addr = p.vdbe().add_op2(op::BEGIN_SUBRTN, 0, reg_return) + 1;
    e.y = ExprY::Sub { i_addr, reg_return };
    let mut addr_once = 0;
    if !e.has(ep::VAR_SELECT) {
        addr_once = p.vdbe().add_op0(op::ONCE);
    }
    let corr = if addr_once != 0 { "" } else { "CORRELATED " };
    p.explain_qp(true, format!("{corr}SCALAR SUBQUERY {sel_id}"));
    let is_select = e.op == tk::SELECT;
    let ExprX::Select(sel) = &mut e.x else {
        return 0;
    };
    let n_reg = if is_select {
        sel.e_list.as_ref().map_or(0, |l| l.a.len()) as i32
    } else {
        1
    };
    let mut dest = SelectDest::new(0, p.n_mem + 1);
    p.n_mem += n_reg;
    if is_select {
        dest.e_dest = srt::MEM;
        if sel.sel_flags & sf::DISTINCT != 0
            && sel.limit.as_ref().is_some_and(|l| l.right.is_some())
        {
            dest.i_sdst = p.n_mem + 1;
            p.n_mem += n_reg;
        } else {
            dest.i_sdst = dest.i_sd_parm;
        }
        dest.n_sdst = n_reg;
        let (a, b) = (dest.i_sd_parm, p.n_mem);
        p.vdbe().add_op3(op::NULL, 0, a, b);
        p.comment("Init subquery result");
    } else {
        dest.e_dest = srt::EXISTS;
        let a = dest.i_sd_parm;
        p.vdbe().add_op2(op::INTEGER, 0, a);
        p.comment("Init EXISTS result");
    }
    if let Some(lim) = sel.limit.as_deref_mut() {
        let left = lim.left.as_deref().expect("a limit");
        if !left.has(ep::INT_VALUE) || (left.i_value != 1 && left.i_value != 0) {
            let mut zero = super::expr::expr_int32(0);
            zero.aff_expr = aff::NUMERIC;
            let l = lim.left.take();
            let ne = super::expr::p_expr(p, tk::NE, l, Some(zero));
            lim.left = Some(ne);
        }
    } else {
        let one = super::expr::expr_int32(1);
        sel.limit = Some(super::expr::p_expr(p, tk::LIMIT, Some(one), None));
    }
    sel.i_limit = 0;
    if select_code(p, sel, &mut dest) {
        e.op2 = e.op;
        e.op = tk::ERROR;
        return 0;
    }
    let r_reg = dest.i_sd_parm;
    e.i_table = r_reg;
    e.vva_flags |= ep::VVA_NO_REDUCE;
    if addr_once != 0 {
        p.vdbe().jump_here(addr_once);
    }
    if dest.e_dest == srt::MEM {
        let first = e
            .select()
            .and_then(|s| s.e_list.as_ref())
            .and_then(|l| l.a[0].expr.as_deref());
        if first.is_some_and(|x| can_return_subtype(p, x)) {
            p.vdbe().add_op1(op::CLR_SUBTYPE, r_reg);
        }
    }
    p.vdbe().add_op3(op::RETURN, reg_return, i_addr, 1);
    p.clear_temp_reg_cache();
    p.subq_subrtns.push((sel_id, i_addr, reg_return, r_reg));
    r_reg
}

/// Marks the scalar subqueries in `e` (a copy of an expression whose
/// fields were coded through their own copies) as already coded, as the
/// copy C makes of the coded expression is.
pub fn mark_coded_subqueries(p: &Parse, e: &mut Expr) {
    struct W<'a> {
        done: &'a [(u32, i32, i32, i32)],
    }
    impl super::walker::Walker for W<'_> {
        fn expr(&mut self, e: &mut Expr) -> super::walker::Wrc {
            if e.op == tk::SELECT && !e.has(ep::SUBRTN) {
                let id = e.select().map_or(0, |s| s.sel_id);
                if let Some(&(_, a, r, t)) = self.done.iter().rev().find(|x| x.0 == id) {
                    e.flags |= ep::SUBRTN;
                    e.y = ExprY::Sub {
                        i_addr: a,
                        reg_return: r,
                    };
                    e.i_table = t;
                }
            }
            super::walker::Wrc::Continue
        }
    }
    super::walker::walk_expr(
        &mut W {
            done: &p.subq_subrtns,
        },
        Some(e),
    );
}

/// `exprINAffinity`
fn in_affinity(p: &Parse, e: &Expr) -> Vec<u8> {
    let left = e.left.as_deref().expect("an operand");
    let n = expr_vector_size(left);
    let sel = e.select();
    (0..n)
        .map(|i| {
            let a = expr_affinity(p.db, vector_field(left, i));
            match sel {
                Some(s) => compare_affinity(
                    p,
                    s.e_list.as_ref().expect("a result set").a[i]
                        .expr
                        .as_deref()
                        .expect("a column"),
                    a,
                ),
                None => a,
            }
        })
        .collect()
}

/// `sqlite3ExprCheckIN`: true (with an error) if the sizes differ.
fn check_in(p: &mut Parse, e: &Expr) -> bool {
    let n = expr_vector_size(e.left.as_deref().expect("an operand"));
    if let Some(s) = e.select() {
        let m = s.e_list.as_ref().map_or(0, |l| l.a.len());
        if n != m {
            subselect_error(p, m, n);
            return true;
        }
    } else if n != 1 {
        vector_error_msg(p, e.left.as_deref().expect("an operand"));
        return true;
    }
    false
}

/// `IN_INDEX_*`
pub mod in_index {
    #![allow(missing_docs)]
    pub const ROWID: i32 = 1;
    pub const EPH: i32 = 2;
    pub const INDEX_ASC: i32 = 3;
    pub const INDEX_DESC: i32 = 4;
    pub const NOOP: i32 = 5;
    pub const NOOP_OK: u32 = 0x0001;
    pub const MEMBERSHIP: u32 = 0x0002;
    pub const LOOP: u32 = 0x0004;
}

/// `sqlite3InRhsIsConstant`
fn in_rhs_is_constant(p: &Parse, e: &mut Expr) -> bool {
    let left = e.left.take();
    let r = super::expr::is_constant(Some(p), e);
    e.left = left;
    r
}

/// `isCandidateForInOpt`: the SELECT on the right of an IN if it reads
/// the columns of one ordinary table and nothing else.
fn is_candidate_for_in_opt(e: &Expr) -> Option<&Select> {
    let s = e.select()?;
    if e.has(ep::VAR_SELECT) || s.prior.is_some() || s.sel_flags & sf::AGGREGATE != 0 {
        return None;
    }
    if s.limit.is_some() || s.where_.is_some() {
        return None;
    }
    let src = s.src.as_deref()?;
    if src.a.len() != 1 || src.a[0].fg.is_subquery {
        return None;
    }
    if !matches!(src.a[0].tab, Some(TabRef::Schema { .. })) {
        return None;
    }
    let l = s.e_list.as_deref()?;
    if l.a
        .iter()
        .any(|it| it.expr.as_deref().map_or(true, |x| x.op != tk::COLUMN))
    {
        return None;
    }
    Some(s)
}

/// `sqlite3FindInIndex`: (`eType`, `iTab`, `rRhsHasNull`, `aiMap`).
/// `aiMap` maps each field on the left to the column of the b-tree that
/// holds it.
pub fn find_in_index(
    p: &mut Parse,
    e: &mut Expr,
    in_flags: u32,
    want_null: bool,
) -> (i32, i32, i32, Vec<i32>) {
    let mut want_null = want_null;
    let must_be_unique = in_flags & in_index::LOOP != 0;
    let n_vector = expr_vector_size(e.left.as_deref().expect("an operand"));
    let mut ai_map: Vec<i32> = (0..n_vector as i32).collect();
    let mut i_tab = p.n_tab;
    p.n_tab += 1;
    if want_null {
        if let Some(s) = e.select() {
            let l = s.e_list.as_ref().expect("a result set");
            if !l
                .a
                .iter()
                .any(|it| expr_can_be_null(p.db, it.expr.as_deref().expect("a column")))
            {
                want_null = false;
            }
        }
    }
    let mut e_type = 0;
    let mut r_has_null = 0;
    let cand = if p.n_err == 0 {
        // (Not a virtual table: isCandidateForInOpt.)
        is_candidate_for_in_opt(e)
            .filter(|s| {
                let t = s.src.as_deref().and_then(|l| l.a[0].tab.as_ref());
                t.and_then(|t| super::exprinfo::with_tab(p.db, t, |t| !t.is_virtual()))
                    .unwrap_or(false)
            })
            .cloned()
    } else {
        None
    };
    if let Some(sel) = cand {
        let it = &sel.src.as_ref().expect("a FROM clause").a[0];
        let Some(TabRef::Schema { i_db, .. }) = &it.tab else {
            unreachable!()
        };
        let i_db = *i_db;
        let tab = super::exprinfo::with_tab(
            p.db,
            it.tab.as_ref().expect("a table"),
            super::schema::Table::clone,
        )
        .expect("a table");
        let el = sel.e_list.as_deref().expect("a result set");
        let n_expr = el.a.len();
        let col = |i: usize| el.a[i].expr.as_deref().expect("a column");
        p.code_verify_schema(i_db);
        p.table_lock(i_db, tab.tnum, false, &tab.name);
        if n_expr == 1 && col(0).i_column < 0 {
            let i_addr = p.vdbe().add_op0(op::ONCE);
            p.open_table(i_tab, i_db, &tab, op::OPEN_READ);
            e_type = in_index::ROWID;
            p.explain_qp(
                false,
                format!(
                    "USING ROWID SEARCH ON TABLE {} FOR IN-OPERATOR",
                    crate::util::bstr::bstr(&tab.name)
                ),
            );
            p.vdbe().jump_here(i_addr);
        } else {
            let mut affinity_ok = true;
            for i in 0..n_expr {
                if !affinity_ok {
                    break;
                }
                let lhs = vector_field(e.left.as_deref().expect("an operand"), i);
                let idxaff = super::exprinfo::table_column_affinity(&tab, col(i).i_column);
                let cmpaff = compare_affinity(p, lhs, idxaff);
                if cmpaff != aff::BLOB && cmpaff != aff::TEXT {
                    affinity_ok = is_numeric_affinity(idxaff);
                }
            }
            if affinity_ok {
                for ix in &tab.indexes {
                    if e_type != 0 {
                        break;
                    }
                    let n_column = usize::from(ix.n_column);
                    if n_column < n_expr || ix.part_idx_where.is_some() || n_column >= 63 {
                        continue;
                    }
                    if must_be_unique
                        && (usize::from(ix.n_key_col) > n_expr
                            || (n_column > n_expr && !ix.is_unique()))
                    {
                        continue;
                    }
                    let mut col_used: u64 = 0;
                    let mut map = vec![0i32; n_vector];
                    let mut i = 0;
                    while i < n_expr {
                        let lhs = vector_field(e.left.as_deref().expect("an operand"), i).clone();
                        let rhs = col(i).clone();
                        let req = binary_compare_coll(p, &lhs, Some(&rhs));
                        let mut j = 0;
                        while j < n_expr {
                            if ix.ai_column[j] != rhs.i_column {
                                j += 1;
                                continue;
                            }
                            if let Some(r) = &req {
                                if crate::util::strings::str_icmp(r.name.as_bytes(), &ix.coll[j])
                                    != 0
                                {
                                    j += 1;
                                    continue;
                                }
                            }
                            break;
                        }
                        if j == n_expr {
                            break;
                        }
                        let m = 1u64 << j;
                        if m & col_used != 0 {
                            break;
                        }
                        col_used |= m;
                        map[i] = j as i32;
                        i += 1;
                    }
                    if col_used == (1u64 << n_expr) - 1 {
                        let i_addr = p.vdbe().add_op0(op::ONCE);
                        p.explain_qp(
                            false,
                            format!(
                                "USING INDEX {} FOR IN-OPERATOR",
                                crate::util::bstr::bstr(&ix.name)
                            ),
                        );
                        p.vdbe()
                            .add_op3(op::OPEN_READ, i_tab, ix.tnum as i32, i_db as i32);
                        p.set_p4_key_info(ix);
                        p.vdbe().comment(ix.name.clone());
                        e_type = in_index::INDEX_ASC + i32::from(ix.sort_order[0]);
                        ai_map = map;
                        if want_null {
                            p.n_mem += 1;
                            r_has_null = p.n_mem;
                            if n_expr == 1 {
                                set_has_null_flag(
                                    p,
                                    i_tab,
                                    r_has_null,
                                    i32::from(ix.sort_order[0]),
                                );
                            }
                        }
                        p.vdbe().jump_here(i_addr);
                    }
                }
            }
        }
    }
    if e_type == 0
        && in_flags & in_index::NOOP_OK != 0
        && matches!(e.x, ExprX::List(_))
        && (!in_rhs_is_constant(p, e) || e.list().map_or(0, |l| l.a.len()) <= 2)
    {
        p.n_tab -= 1;
        i_tab = -1;
        e_type = in_index::NOOP;
    }
    if e_type == 0 {
        e_type = in_index::EPH;
        let saved = p.n_query_loop;
        if in_flags & in_index::LOOP != 0 {
            p.n_query_loop = 0;
        } else if want_null {
            p.n_mem += 1;
            r_has_null = p.n_mem;
        }
        let bloom_ok = in_flags & in_index::MEMBERSHIP != 0
            || e.select()
                .is_some_and(|s| s.sel_flags & sf::CLONED_RHS_IN != 0);
        code_rhs_of_in(p, e, i_tab, bloom_ok);
        if r_has_null != 0 {
            set_has_null_flag(p, i_tab, r_has_null, 0);
        }
        p.n_query_loop = saved;
    }
    if e_type != in_index::INDEX_ASC && e_type != in_index::INDEX_DESC {
        ai_map = (0..n_vector as i32).collect();
    }
    (e_type, i_tab, r_has_null, ai_map)
}

/// `sqlite3SetHasNullFlag`
fn set_has_null_flag(p: &mut Parse, i_cur: i32, reg_has_null: i32, sort_order: i32) {
    let v = p.vdbe();
    v.add_op2(op::INTEGER, 0, reg_has_null);
    let op_rewind = if sort_order != 0 {
        op::LAST
    } else {
        op::REWIND
    };
    let addr1 = v.add_op1(op_rewind, i_cur);
    v.add_op3(op::COLUMN, i_cur, 0, reg_has_null);
    v.change_p5(crate::vdbe::program::OPFLAG_TYPEOFARG);
    let what = if sort_order != 0 {
        "last_entry_in"
    } else {
        "first_entry_in"
    };
    v.comment(format!("{what}({i_cur})"));
    v.jump_here(addr1);
}

/// `findCompatibleInRhsSubrtn`
fn find_compatible_in_rhs_subrtn(p: &mut Parse, e: &mut Expr, sig: &SubrtnSig) -> bool {
    if p.m_subrtn_sig & (1 << (sig.sel_id & 7)) == 0 {
        return false;
    }
    let v = p.vdbe();
    let n = v.ops.len();
    for i in 1..n.saturating_sub(1) {
        if let P4::SubrtnSig(s) = &v.ops[i].p4 {
            if !s.complete || s.sel_id != sig.sel_id || s.aff != sig.aff {
                continue;
            }
            e.y = ExprY::Sub {
                i_addr: s.i_addr,
                reg_return: s.reg_return,
            };
            e.i_table = s.i_table;
            e.flags |= ep::SUBRTN;
            return true;
        }
    }
    false
}

/// `sqlite3CodeRhsOfIN`
#[allow(clippy::too_many_lines)]
pub(crate) fn code_rhs_of_in(p: &mut Parse, e: &mut Expr, i_tab: i32, allow_bloom: bool) {
    let mut allow_bloom = allow_bloom;
    let mut addr_once = 0;
    let mut sig: Option<SubrtnSig> = None;
    let mut sig_addr = -1;
    if !e.has(ep::VAR_SELECT) && p.i_self_tab == 0 {
        if let Some(s) = e.select().filter(|s| s.sel_flags & sf::ALL == 0) {
            let aff = String::from_utf8_lossy(&in_affinity(p, e)).into_owned();
            sig = Some(SubrtnSig {
                sel_id: s.sel_id as i32,
                complete: false,
                aff,
                i_table: 0,
                i_addr: 0,
                reg_return: 0,
            });
        }
        let reuse = e.has(ep::SUBRTN)
            || sig
                .as_ref()
                .is_some_and(|s| find_compatible_in_rhs_subrtn(p, e, s));
        if reuse {
            addr_once = p.vdbe().add_op0(op::ONCE);
            if let Some(s) = e.select() {
                let id = s.sel_id;
                p.explain_qp(false, format!("REUSE LIST SUBQUERY {id}"));
            }
            if let ExprY::Sub { i_addr, reg_return } = e.y {
                p.vdbe().add_op2(op::GOSUB, reg_return, i_addr);
            }
            let t = e.i_table;
            let v = p.vdbe();
            v.add_op2(op::OPEN_DUP, i_tab, t);
            v.jump_here(addr_once);
            return;
        }
        e.flags |= ep::SUBRTN;
        p.n_mem += 1;
        let reg_return = p.n_mem;
        let i_addr = p.vdbe().add_op2(op::BEGIN_SUBRTN, 0, reg_return) + 1;
        e.y = ExprY::Sub { i_addr, reg_return };
        if let Some(s) = sig.as_mut() {
            s.i_addr = i_addr;
            s.reg_return = reg_return;
            s.i_table = i_tab;
            p.m_subrtn_sig = 1 << (s.sel_id & 7);
            sig_addr = i_addr - 1;
            let v = p.vdbe();
            v.change_p4(sig_addr, P4::SubrtnSig(Box::new(s.clone())));
        }
        addr_once = p.vdbe().add_op0(op::ONCE);
    }
    let n_val = expr_vector_size(e.left.as_deref().expect("an operand"));
    e.i_table = i_tab;
    let addr = p.vdbe().add_op2(op::OPEN_EPHEMERAL, i_tab, n_val as i32);
    if let Some(s) = e.select() {
        let id = s.sel_id;
        p.comment(format!("Result of SELECT {id}"));
    } else {
        p.comment("RHS of IN operator");
    }
    let mut key_info = Some(key_info_alloc(p, n_val, 1));
    if matches!(e.x, ExprX::Select(_)) {
        let sel_id = e.select().map_or(0, |s| s.sel_id);
        let corr = if addr_once != 0 { "" } else { "CORRELATED " };
        p.explain_qp(true, format!("{corr}LIST SUBQUERY {sel_id}"));
        let n_e = e
            .select()
            .and_then(|s| s.e_list.as_ref())
            .map_or(0, |l| l.a.len());
        if n_e == n_val {
            let mut dest = SelectDest::new(srt::SET, i_tab);
            dest.z_aff_sdst = Some(in_affinity(p, e));
            if let ExprX::Select(s) = &mut e.x {
                s.i_limit = 0;
            }
            for i in 0..n_val {
                let (lhs, rhs) = {
                    let left = e.left.as_deref().expect("an operand");
                    let s = e.select().expect("a SELECT");
                    (
                        vector_field(left, i).clone(),
                        s.e_list.as_ref().expect("a result set").a[i]
                            .expr
                            .clone()
                            .expect("a column"),
                    )
                };
                let c = binary_compare_coll(p, &lhs, Some(&rhs));
                if !c.as_ref().map_or(true, |c| c.is_binary) {
                    allow_bloom = false;
                }
                key_info.as_mut().expect("a key").coll[i] = c;
            }
            let mut addr_bloom = 0;
            if addr_once != 0 && allow_bloom && p.db.db_opt_flags & OPT_BLOOM_FILTER == 0 {
                p.n_mem += 1;
                let reg_bloom = p.n_mem;
                addr_bloom = p.vdbe().add_op2(op::BLOB, 10000, reg_bloom);
                p.comment("Bloom filter");
                dest.i_sd_parm2 = reg_bloom;
                let k = key_info.take().expect("a key");
                p.vdbe().change_p4(addr, P4::KeyInfo(Arc::new(k)));
            }
            let mut copy = match &e.x {
                ExprX::Select(s) => super::expr::select_dup(s, false),
                _ => unreachable!(),
            };
            let rc = select_code(p, &mut copy, &mut dest);
            if addr_bloom != 0 {
                let v = p.vdbe();
                v.get_op(addr_once).p3 = dest.i_sd_parm2;
                if dest.i_sd_parm2 == 0 {
                    v.get_op(addr_bloom).p1 = 10;
                }
            }
            if rc {
                return;
            }
        }
    } else if let ExprX::List(_) = &e.x {
        let mut affinity = expr_affinity(p.db, e.left.as_deref().expect("an operand"));
        if affinity <= aff::NONE {
            affinity = aff::BLOB;
        } else if affinity == aff::REAL {
            affinity = aff::NUMERIC;
        }
        let c = expr_coll(p, e.left.as_deref().expect("an operand"));
        key_info.as_mut().expect("a key").coll[0] = c;
        let r1 = p.get_temp_reg();
        let r2 = p.get_temp_reg();
        let n = e.list().map_or(0, |l| l.a.len());
        for i in 0..n {
            let ExprX::List(l) = &mut e.x else {
                unreachable!()
            };
            let e2 = l.a[i].expr.as_deref_mut().expect("a value");
            if addr_once != 0 && !super::expr::is_constant(Some(&*p), e2) {
                let v = p.vdbe();
                v.change_to_noop(addr_once - 1);
                v.change_to_noop(addr_once);
                e.flags &= !ep::SUBRTN;
                addr_once = 0;
            }
            let ExprX::List(l) = &mut e.x else {
                unreachable!()
            };
            expr_code(p, l.a[i].expr.as_deref_mut().expect("a value"), r1);
            let v = p.vdbe();
            v.add_op4(op::MAKE_RECORD, r1, 1, r2, P4::Str(vec![affinity]));
            v.add_op4_int(op::IDX_INSERT, i_tab, r2, r1, 1);
        }
        p.release_temp_reg(r1);
        p.release_temp_reg(r2);
    }
    if let Some(s) = sig.as_mut() {
        s.complete = true;
        p.vdbe()
            .change_p4(sig_addr, P4::SubrtnSig(Box::new(s.clone())));
    }
    if let Some(k) = key_info {
        p.vdbe().change_p4(addr, P4::KeyInfo(Arc::new(k)));
    }
    if addr_once != 0 {
        p.vdbe().add_op1(op::NULL_ROW, i_tab);
        p.vdbe().jump_here(addr_once);
        if let ExprY::Sub { i_addr, reg_return } = e.y {
            p.vdbe().add_op3(op::RETURN, reg_return, i_addr, 1);
        }
        p.clear_temp_reg_cache();
    }
}

/// `SQLITE_BloomFilter` in `dbOptFlags` (set: turned off).
const OPT_BLOOM_FILTER: u32 = 0x0008_0000;

/// `sqlite3ExprCodeIN`
#[allow(clippy::too_many_lines)]
fn expr_code_in(p: &mut Parse, e: &mut Expr, dest_if_false: i32, dest_if_null: i32) {
    if check_in(p, e) {
        return;
    }
    let z_aff = in_affinity(p, e);
    let n_vector = expr_vector_size(e.left.as_deref().expect("an operand"));
    p.noop_comment("begin IN expr");
    let (e_type, i_tab, r_rhs_has_null, ai_map) = find_in_index(
        p,
        e,
        in_index::MEMBERSHIP | in_index::NOOP_OK,
        dest_if_false != dest_if_null,
    );
    let saved = p.ok_const_factor;
    p.ok_const_factor = false;
    let (mut r_lhs, _) = expr_code_vector(p, e.left.as_deref_mut().expect("an operand"));
    p.ok_const_factor = saved;
    if e_type == in_index::NOOP {
        let label_ok = p.make_label();
        let coll = expr_coll(p, e.left.as_deref().expect("an operand"));
        let mut reg_ck_null = 0;
        if dest_if_null != dest_if_false {
            reg_ck_null = p.get_temp_reg();
            p.vdbe().add_op3(op::BIT_AND, r_lhs, r_lhs, reg_ck_null);
        }
        let n = e.list().map_or(0, |l| l.a.len());
        for ii in 0..n {
            let ExprX::List(l) = &mut e.x else {
                unreachable!()
            };
            let x = l.a[ii].expr.as_deref_mut().expect("a value");
            let (r2, free) = expr_code_temp(p, x);
            let ExprX::List(l) = &e.x else { unreachable!() };
            if reg_ck_null != 0 && expr_can_be_null(p.db, l.a[ii].expr.as_deref().expect("a value"))
            {
                p.vdbe().add_op3(op::BIT_AND, reg_ck_null, r2, reg_ck_null);
            }
            p.release_temp_reg(free);
            let c4 = coll.clone().map_or(P4::NotUsed, P4::CollSeq);
            let v = p.vdbe();
            if ii < n - 1 || dest_if_null != dest_if_false {
                let o = if r_lhs != r2 { op::EQ } else { op::NOT_NULL };
                v.add_op4(o, r_lhs, label_ok, r2, c4);
                v.change_p5(u16::from(z_aff[0]));
            } else {
                let o = if r_lhs != r2 { op::NE } else { op::IS_NULL };
                v.add_op4(o, r_lhs, dest_if_false, r2, c4);
                v.change_p5(u16::from(z_aff[0]) | JUMPIFNULL as u16);
            }
        }
        if reg_ck_null != 0 {
            let v = p.vdbe();
            v.add_op2(op::IS_NULL, reg_ck_null, dest_if_null);
            v.goto(dest_if_false);
        }
        p.resolve_label(label_ok);
        p.release_temp_reg(reg_ck_null);
        p.comment("end IN expr");
        return;
    }
    let not_rowid = e_type != in_index::ROWID;
    if not_rowid && n_vector == 1 {
        let a = z_aff[0];
        if a >= aff::TEXT && a != expr_affinity(p.db, e.left.as_deref().expect("an operand")) {
            let r_tmp = p.get_temp_reg();
            let v = p.vdbe();
            v.add_op3(op::COPY, r_lhs, r_tmp, 0);
            r_lhs = r_tmp;
            v.add_op4(op::AFFINITY, r_lhs, 1, 0, P4::Str(z_aff[..1].to_vec()));
        }
    } else if not_rowid {
        p.vdbe().add_op4(
            op::AFFINITY,
            r_lhs,
            n_vector as i32,
            0,
            P4::Str(z_aff.clone()),
        );
    }
    if e_type != in_index::ROWID && ai_map.iter().enumerate().any(|(i, &m)| m != i as i32) {
        let orig = r_lhs;
        r_lhs = p.get_temp_range(n_vector as i32);
        for (i, &m) in ai_map.iter().enumerate() {
            p.vdbe().add_op3(op::COPY, orig + i as i32, r_lhs + m, 0);
        }
    }
    let dest_step2;
    let mut dest_step6 = 0;
    if dest_if_null == dest_if_false {
        dest_step2 = dest_if_false;
    } else {
        dest_step6 = p.make_label();
        dest_step2 = dest_step6;
    }
    for (i, &m) in ai_map.iter().enumerate() {
        if p.n_err > 0 {
            return;
        }
        let can_null = expr_can_be_null(
            p.db,
            vector_field(e.left.as_deref().expect("an operand"), i),
        );
        if can_null {
            p.vdbe().add_op2(op::IS_NULL, r_lhs + m, dest_step2);
        }
    }
    let addr_truth_op = if e_type == in_index::ROWID {
        p.vdbe()
            .add_op3(op::SEEK_ROWID, i_tab, dest_if_false, r_lhs);
        p.vdbe().add_op0(op::GOTO)
    } else {
        if dest_if_false == dest_if_null {
            if e.has(ep::SUBRTN) {
                if let ExprY::Sub { i_addr, .. } = e.y {
                    let p3 = p.vdbe().get_op(i_addr).p3;
                    if p3 > 0 {
                        p.vdbe()
                            .add_op4_int(op::FILTER, p3, dest_if_false, r_lhs, n_vector as i32);
                    }
                }
            }
            p.vdbe()
                .add_op4_int(op::NOT_FOUND, i_tab, dest_if_false, r_lhs, n_vector as i32);
            p.comment("end IN expr");
            return;
        }
        p.vdbe()
            .add_op4_int(op::FOUND, i_tab, 0, r_lhs, n_vector as i32)
    };
    if r_rhs_has_null != 0 && n_vector == 1 {
        p.vdbe()
            .add_op2(op::NOT_NULL, r_rhs_has_null, dest_if_false);
    }
    if dest_if_false == dest_if_null {
        p.vdbe().goto(dest_if_false);
    }
    if dest_step6 != 0 {
        p.resolve_label(dest_step6);
    }
    let first = if e_type == in_index::INDEX_DESC {
        op::LAST
    } else {
        op::REWIND
    };
    let addr_top = p.vdbe().add_op2(first, i_tab, dest_if_false);
    let dest_not_null = if n_vector > 1 {
        p.make_label()
    } else {
        dest_if_false
    };
    for (i, &m) in ai_map.iter().enumerate() {
        let r3 = p.get_temp_reg();
        let lhs = vector_field(e.left.as_deref().expect("an operand"), i).clone();
        let coll = match e.select() {
            Some(s) => {
                let rhs = s.e_list.as_ref().expect("a result set").a[i]
                    .expr
                    .clone()
                    .expect("a column");
                binary_compare_coll(p, &lhs, Some(&rhs))
            }
            None => expr_coll(p, &lhs),
        };
        let v = p.vdbe();
        v.add_op3(op::COLUMN, i_tab, m, r3);
        v.add_op4(
            op::NE,
            r_lhs + m,
            dest_not_null,
            r3,
            coll.map_or(P4::NotUsed, P4::CollSeq),
        );
        p.release_temp_reg(r3);
    }
    p.vdbe().add_op2(op::GOTO, 0, dest_if_null);
    if n_vector > 1 {
        p.resolve_label(dest_not_null);
        let v = p.vdbe();
        v.add_op2(op::NEXT, i_tab, addr_top + 1);
        v.add_op2(op::GOTO, 0, dest_if_false);
    }
    p.vdbe().jump_here(addr_truth_op);
    p.comment("end IN expr");
}

/// `valueFromExpr` (without `SQLITE_ENABLE_STAT4`'s functions).
pub fn value_from_expr(
    e: &Expr,
    enc: crate::utf::Encoding,
    affinity: u8,
) -> Option<crate::vdbe::mem::Mem> {
    use crate::utf::Encoding;
    use crate::vdbe::mem::{flags as mf, Mem};
    let mut e = e;
    let mut o;
    loop {
        o = e.op;
        if o == tk::UPLUS || o == tk::SPAN {
            e = e.left.as_deref()?;
            continue;
        }
        break;
    }
    if o == tk::REGISTER {
        o = e.op2;
    }
    if o == tk::CAST {
        let a = super::schema::affinity_type(e.token.as_deref().unwrap_or_default(), None);
        let mut v = value_from_expr(e.left.as_deref()?, enc, a)?;
        v.cast(a, enc);
        v.apply_affinity(affinity, enc);
        return Some(v);
    }
    let mut neg_int = 1i64;
    let mut z_neg: &[u8] = b"";
    if o == tk::UMINUS {
        let l = e.left.as_deref()?;
        if (l.op == tk::INTEGER || l.op == tk::FLOAT)
            && (l.has(ep::INT_VALUE) || {
                let t = l.token.as_deref().unwrap_or_default();
                t.first() != Some(&b'0') || (t.get(1).copied().unwrap_or(0) & !0x20) != b'X'
            })
        {
            e = l;
            o = e.op;
            neg_int = -1;
            z_neg = b"-";
        }
    }
    if o == tk::STRING || o == tk::FLOAT || o == tk::INTEGER {
        let mut v = Mem::default();
        if e.has(ep::INT_VALUE) {
            v.set_int(i64::from(e.i_value) * neg_int);
        } else {
            let tok = e.token.as_deref().unwrap_or_default();
            let parsed = (o == tk::INTEGER)
                .then(|| crate::util::num::dec_or_hex_to_i64(tok))
                .filter(|(_, s)| matches!(s, crate::util::num::AtoiStatus::Ok));
            if let Some((i, _)) = parsed {
                v.set_int(i.wrapping_mul(neg_int));
            } else {
                let mut z = z_neg.to_vec();
                z.extend_from_slice(tok);
                v.set_str(&z, Some(Encoding::Utf8));
            }
        }
        if affinity == crate::vdbe::mem::aff::BLOB {
            if o == tk::FLOAT {
                v.r = crate::util::num::atof(&v.z).value;
                v.flags = mf::REAL;
            } else if o == tk::INTEGER {
                v.apply_affinity(crate::vdbe::mem::aff::NUMERIC, Encoding::Utf8);
            }
        } else {
            v.apply_affinity(affinity, Encoding::Utf8);
        }
        if v.flags & (mf::INT | mf::INT_REAL | mf::REAL) != 0 {
            v.flags &= !mf::STR;
        }
        if enc != Encoding::Utf8 {
            v.change_encoding(enc);
        }
        return Some(v);
    }
    if o == tk::UMINUS {
        let mut v = value_from_expr(e.left.as_deref()?, enc, affinity)?;
        v.numerify();
        if v.flags & mf::REAL != 0 {
            v.r = -v.r;
        } else if v.i == i64::MIN {
            v.r = -(i64::MIN as f64);
            v.flags = (v.flags & !mf::AFF_MASK) | mf::REAL;
        } else {
            v.i = -v.i;
        }
        v.apply_affinity(affinity, enc);
        return Some(v);
    }
    if o == tk::NULL {
        let mut v = Mem::default();
        v.set_null();
        return Some(v);
    }
    if o == tk::BLOB {
        let t = e.token.as_deref().unwrap_or_default();
        let z = &t[2..t.len().saturating_sub(1)];
        return Some(Mem::from_blob(&hex_to_blob(z)));
    }
    if o == tk::TRUEFALSE {
        let mut v = Mem {
            flags: mf::INT,
            i: i64::from(e.token.as_deref().is_some_and(|t| t.len() == 4)),
            ..Default::default()
        };
        v.apply_affinity(affinity, enc);
        return Some(v);
    }
    None
}

/// `sqlite3ValueFromExpr`
pub fn value_from_expr_top(
    e: &Expr,
    enc: crate::utf::Encoding,
    affinity: u8,
) -> Option<crate::vdbe::mem::Mem> {
    let mut v = value_from_expr(e, enc, affinity)?;
    if affinity == crate::vdbe::mem::aff::REAL
        && v.flags & crate::vdbe::mem::flags::INT != 0
        && !(-140_737_488_355_328..=140_737_488_355_327).contains(&v.i)
    {
        v.realify();
    }
    Some(v)
}

/// `sqlite3ColumnDefault`
pub fn column_default(p: &mut Parse, tab: &super::schema::Table, i: usize, i_reg: i32) {
    let c = &tab.cols[i];
    if c.i_dflt != 0 {
        let enc = p.db.enc;
        if let Some(v) = super::auth::column_expr_auth(p, tab, i)
            .and_then(|e| value_from_expr_top(&e, enc, c.affinity))
        {
            p.vdbe().append_p4(P4::Mem(Box::new(v)));
        }
    }
    if c.affinity == crate::vdbe::mem::aff::REAL {
        p.vdbe().add_op1(op::REAL_AFFINITY, i_reg);
    }
}

/// Points the `TabRef::Owner` columns of `e` (an expression of `tab`
/// itself: a generated column or an index expression) at `tab` in its
/// schema, as C's `y.pTab` does.
pub fn owner_to_schema(e: &mut Expr, tab: &super::schema::Table) {
    struct W<'t> {
        tab: &'t super::schema::Table,
    }
    impl super::walker::Walker for W<'_> {
        fn expr(&mut self, e: &mut Expr) -> super::walker::Wrc {
            if let ExprY::Tab(t) = &mut e.y {
                if matches!(t, super::ast::TabRef::Owner) {
                    *t = super::ast::TabRef::Schema {
                        i_db: self.tab.i_db,
                        name: self.tab.name.clone(),
                    };
                }
            }
            super::walker::Wrc::Continue
        }
    }
    super::walker::walk_expr(&mut W { tab }, Some(e));
}

/// `sqlite3ExprCodeGeneratedColumn`
pub fn code_generated_column(
    p: &mut Parse,
    tab: &super::schema::Table,
    i_col: usize,
    reg_out: i32,
) {
    let n_err = p.n_err;
    let i_addr = if p.i_self_tab > 0 {
        let c = p.i_self_tab - 1;
        p.vdbe().add_op3(op::IF_NULL_ROW, c, 0, reg_out)
    } else {
        0
    };
    let e = tab.column_expr(i_col).cloned();
    p.owner_tabs.push(tab.clone());
    match e {
        Some(mut e) => {
            owner_to_schema(&mut e, tab);
            expr_code_copy(p, &e, reg_out);
        }
        None => {
            p.vdbe().add_op2(op::NULL, 0, reg_out);
        }
    }
    p.owner_tabs.pop();
    let col = &tab.cols[i_col];
    if col.col_flags & super::schema::colflag::VIRTUAL != 0
        && tab.tab_flags & super::schema::tf::STRICT != 0
    {
        p.vdbe()
            .add_op3(op::TYPE_CHECK, reg_out, 1, 2 + i_col as i32);
        p.vdbe().append_p4(super::insert::p4_table(tab));
    } else if col.affinity >= aff::TEXT {
        p.vdbe()
            .add_op4(op::AFFINITY, reg_out, 1, 0, P4::Str(vec![col.affinity]));
    }
    if i_addr != 0 {
        p.vdbe().jump_here(i_addr);
    }
    let _ = n_err;
}

/// `sqlite3ExprCodeGetColumnOfTable`
pub fn code_get_column_of_table(
    p: &mut Parse,
    tab: &super::schema::Table,
    i_tab_cur: i32,
    i_col: i32,
    reg_out: i32,
) {
    if i_col < 0 || i_col == i32::from(tab.i_pkey) {
        p.vdbe().add_op2(op::ROWID, i_tab_cur, reg_out);
        let mut c = tab.name.clone();
        c.extend_from_slice(b".rowid");
        p.vdbe().comment(c);
        return;
    }
    let col = &tab.cols[i_col as usize];
    if tab.is_virtual() {
        p.vdbe().add_op3(op::V_COLUMN, i_tab_cur, i_col, reg_out);
        return;
    }
    if col.col_flags & super::schema::colflag::VIRTUAL != 0 {
        let key = (tab.name.clone(), i_col);
        if p.gen_busy.contains(&key) {
            p.error_msg(format!(
                "generated column loop on \"{}\"",
                crate::util::bstr::bstr(&col.name)
            ));
        } else {
            let saved = p.i_self_tab;
            p.gen_busy.push(key);
            p.i_self_tab = i_tab_cur + 1;
            code_generated_column(p, tab, i_col as usize, reg_out);
            p.i_self_tab = saved;
            p.gen_busy.pop();
        }
        return;
    }
    let x = if !tab.has_rowid() {
        let pk = &tab.indexes[tab.primary_key_index().expect("a primary key")];
        super::where_::table_column_to_index(tab, pk, i_col)
    } else {
        i32::from(tab.column_to_storage(i_col as i16))
    };
    p.vdbe().add_op3(op::COLUMN, i_tab_cur, x, reg_out);
    column_default(p, tab, i_col as usize, reg_out);
}

/// `sqlite3ExprCodeGetColumn`
pub fn code_get_column(
    p: &mut Parse,
    tab: &super::schema::Table,
    i_column: i32,
    i_table: i32,
    i_reg: i32,
    p5: u8,
) -> i32 {
    code_get_column_of_table(p, tab, i_table, i_column, i_reg);
    if p5 != 0 {
        let o = p.vdbe().get_last_op();
        if o.opcode == op::COLUMN {
            o.p5 = u16::from(p5);
        }
        if o.opcode == op::V_COLUMN {
            o.p5 = u16::from(p5) & 0x01;
        }
    }
    i_reg
}

/// The `TK_COLUMN` case of `sqlite3ExprCodeTarget`.
fn code_column(p: &mut Parse, e: &mut Expr, target: i32) -> i32 {
    let tab = match super::exprinfo::expr_tab(e) {
        Some(super::ast::TabRef::Owner) => p.owner_tabs.last().cloned(),
        Some(t) => super::exprinfo::with_tab(p.db, t, super::schema::Table::clone),
        None => None,
    };
    let mut i_tab = e.i_table;
    if e.has(ep::FIXED_COL) {
        let i_reg = expr_code_target(p, e.left.as_deref_mut().expect("the value"), target);
        let a = tab.as_ref().map_or(crate::vdbe::mem::aff::INTEGER, |t| {
            super::exprinfo::table_column_affinity(t, e.i_column)
        });
        if a > crate::vdbe::mem::aff::BLOB {
            p.vdbe()
                .add_op4(op::AFFINITY, i_reg, 1, 0, P4::Str(vec![a]));
        }
        return i_reg;
    }
    if i_tab < 0 {
        if p.i_self_tab < 0 {
            return code_self_column(p, tab.as_ref(), e, target);
        }
        i_tab = p.i_self_tab - 1;
    } else if !p.idx_part_expr.is_empty() {
        let r = part_idx_expr_lookup(p, e, target);
        if r != 0 {
            return r;
        }
    }
    let Some(tab) = tab else {
        p.not_yet("a column of the owner table");
        return target;
    };
    code_get_column(p, &tab, i32::from(e.i_column), i_tab, target, e.op2)
}

/// A column of the row being written, which is in the registers from
/// `-iSelfTab` (the rowid just before), for CHECK constraints, generated
/// columns and index keys.
fn code_self_column(
    p: &mut Parse,
    tab: Option<&super::schema::Table>,
    e: &Expr,
    target: i32,
) -> i32 {
    let i_col = e.i_column;
    if i_col < 0 {
        return -1 - p.i_self_tab;
    }
    let Some(tab) = tab else {
        p.not_yet("a column of the owner table");
        return target;
    };
    let col = &tab.cols[i_col as usize];
    let i_src = i32::from(tab.column_to_storage(i_col)) - p.i_self_tab;
    if col.col_flags & super::schema::colflag::GENERATED != 0 {
        let key = (tab.name.clone(), i32::from(i_col));
        if p.gen_busy.contains(&key) {
            p.error_msg(format!(
                "generated column loop on \"{}\"",
                crate::util::bstr::bstr(&col.name)
            ));
            return 0;
        }
        p.gen_busy.push(key.clone());
        if p.gen_notavail.contains(&key) {
            code_generated_column(p, tab, i_col as usize, i_src);
        }
        p.gen_busy.retain(|k| *k != key);
        p.gen_notavail.retain(|k| *k != key);
        return i_src;
    }
    if col.affinity == aff::REAL {
        p.vdbe().add_op2(op::S_COPY, i_src, target);
        p.vdbe().add_op1(op::REAL_AFFINITY, target);
        return target;
    }
    i_src
}

/// `exprPartidxExprLookup`
fn part_idx_expr_lookup(p: &mut Parse, e: &Expr, target: i32) -> i32 {
    let Some(x) = p
        .idx_part_expr
        .iter()
        .find(|x| i32::from(e.i_column) == x.i_idx_col && e.i_table == x.i_data_cur)
        .cloned()
    else {
        return 0;
    };
    let addr = if x.b_maybe_null_row {
        p.vdbe().add_op1(op::IF_NULL_ROW, x.i_idx_cur)
    } else {
        0
    };
    let mut v = x.expr.clone();
    let ret = expr_code_target(p, &mut v, target);
    p.vdbe()
        .add_op4(op::AFFINITY, ret, 1, 0, P4::Str(vec![x.aff]));
    if can_return_subtype(p, &x.expr) {
        p.vdbe().add_op1(op::CLR_SUBTYPE, ret);
    }
    if addr != 0 {
        p.vdbe().jump_here(addr);
        p.vdbe().change_p3(addr, ret);
    }
    ret
}

/// `sqlite3IndexedExprLookup`: codes `e` by reading it from an index on
/// expressions, if a loop reads one that holds it.
fn indexed_expr_lookup(p: &mut Parse, e: &mut Expr, target: i32) -> i32 {
    for k in (0..p.idx_epr.len()).rev() {
        let x = &p.idx_epr[k];
        let mut i_data_cur = x.i_data_cur;
        if i_data_cur < 0 {
            continue;
        }
        if p.i_self_tab != 0 {
            if x.i_data_cur != p.i_self_tab - 1 {
                continue;
            }
            i_data_cur = -1;
        }
        if super::exprinfo::expr_compare(Some(e), Some(&x.expr), i_data_cur) != 0 {
            continue;
        }
        let expr_aff = super::exprinfo::expr_affinity(p.db, e);
        if (expr_aff <= aff::BLOB && x.aff != aff::BLOB)
            || (expr_aff == aff::TEXT && x.aff != aff::TEXT)
            || (expr_aff >= aff::NUMERIC && x.aff != aff::NUMERIC)
        {
            continue;
        }
        if e.has(ep::SUBT_ARG) && can_return_subtype(p, e) {
            continue;
        }
        let (i_idx_cur, i_idx_col, maybe_null) = (x.i_idx_cur, x.i_idx_col, x.b_maybe_null_row);
        let mut comment = x.idx_name.clone();
        comment.extend_from_slice(format!(" expr-column {i_idx_col}").as_bytes());
        let mut c = e.clone();
        if maybe_null || super::expr::is_constant(Some(p), &mut c) {
            let addr = p.current_addr();
            p.vdbe()
                .add_op3(op::IF_NULL_ROW, i_idx_cur, addr + 3, target);
            p.vdbe().add_op3(op::COLUMN, i_idx_cur, i_idx_col, target);
            p.vdbe().comment(comment);
            p.vdbe().goto(0);
            let saved = std::mem::take(&mut p.idx_epr);
            expr_code(p, e, target);
            p.idx_epr = saved;
            p.vdbe().jump_here(addr + 2);
        } else {
            p.vdbe().add_op3(op::COLUMN, i_idx_cur, i_idx_col, target);
            p.vdbe().comment(comment);
        }
        return target;
    }
    -1
}
