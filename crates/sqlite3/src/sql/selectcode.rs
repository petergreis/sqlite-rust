//! Code for SELECT statements (`select.c`'s `sqlite3Select` and what it
//! calls), for the queries that need no query planner: those without a
//! FROM clause (`where.c` and the rest come with step 6).

use std::sync::Arc;

use crate::connection::opt;
use crate::util::logest::log_est;
use crate::vdbe::opcodes::op;
use crate::vdbe::program::P4;
use crate::vdbe::record::KEYINFO_ORDER_DESC;

use super::ast::*;
use super::codegen::{ecel, key_info_from_expr_list, JUMPIFNULL, NULLEQ};
use super::exprcode::{expr_code, expr_code_expr_list, expr_code_move, if_false};
use super::exprinfo::{expr_is_integer, expr_list_compare};
use super::parse::Parse;

/// `SRT_*`: where the rows of a SELECT go.
pub mod srt {
    #![allow(missing_docs)]
    pub const EXISTS: u8 = 1;
    pub const DISCARD: u8 = 2;
    pub const DIST_FIFO: u8 = 3;
    pub const DIST_QUEUE: u8 = 4;
    pub const QUEUE: u8 = 5;
    pub const FIFO: u8 = 6;
    pub const OUTPUT: u8 = 7;
    pub const MEM: u8 = 8;
    pub const SET: u8 = 9;
    pub const EPHEM_TAB: u8 = 10;
    pub const COROUTINE: u8 = 11;
    pub const TABLE: u8 = 12;
    pub const UPFROM: u8 = 13;
    /// `SRT_Union` and the like (multiSelect)
    pub const UNION: u8 = 1;
}

/// `WHERE_DISTINCT_*`
pub mod distinct {
    #![allow(missing_docs)]
    pub const NOOP: u8 = 0;
    pub const UNIQUE: u8 = 1;
    pub const ORDERED: u8 = 2;
    pub const UNORDERED: u8 = 3;
}

/// `WHERE_*` flags of `sqlite3WhereBegin`.
pub mod wf {
    #![allow(missing_docs)]
    pub const ORDERBY_MIN: u16 = 0x0001;
    pub const ORDERBY_MAX: u16 = 0x0002;
    pub const GROUPBY: u16 = 0x0040;
    pub const DISTINCTBY: u16 = 0x0080;
    pub const WANT_DISTINCT: u16 = 0x0100;
    pub const SORTBYGROUP: u16 = 0x0200;
    pub const AGG_DISTINCT: u16 = 0x0400;
}

/// Where a SELECT's rows go (`SelectDest`).
#[derive(Debug, Clone, Default)]
pub struct SelectDest {
    /// `eDest`
    pub e_dest: u8,
    /// `iSDParm`
    pub i_sd_parm: i32,
    /// `iSDParm2`
    pub i_sd_parm2: i32,
    /// `zAffSdst`
    pub z_aff_sdst: Option<Vec<u8>>,
    /// `iSdst`
    pub i_sdst: i32,
    /// `nSdst`
    pub n_sdst: i32,
    /// `pOrderBy`: the key of a queue (`SRT_Queue`, `SRT_DistQueue`).
    pub order_by: Option<Box<ExprList>>,
}

impl SelectDest {
    /// `sqlite3SelectDestInit`
    pub fn new(e_dest: u8, i_parm: i32) -> SelectDest {
        SelectDest {
            e_dest,
            i_sd_parm: i_parm,
            ..Default::default()
        }
    }
}

/// `SORTFLAG_UseSorter`
const SORTFLAG_USE_SORTER: u8 = 0x01;

/// The ORDER BY state of a SELECT (`SortCtx`).
#[derive(Debug, Default)]
struct SortCtx {
    /// `pOrderBy` (the SELECT's own).
    has_order_by: bool,
    n_ob_sat: i32,
    i_ecursor: i32,
    reg_return: i32,
    label_bk_out: i32,
    addr_sort_index: i32,
    label_done: i32,
    label_ob_lopt: i32,
    sort_flags: u8,
    /// `pDeferredRowLoad`: the row is loaded by `makeSorterRecord`.
    deferred_row_load: Option<(i32, u8)>,
}

/// The DISTINCT state of a SELECT (`DistinctCtx`).
#[derive(Debug, Default, Clone, Copy)]
struct DistinctCtx {
    is_tnct: u8,
    e_tnct_type: u8,
    tab_tnct: i32,
    addr_tnct: i32,
}

use super::tk;

/// The cursor and the number of columns of the subquery a SELECT with
/// window functions reads (`csrInput` and `nInput` of
/// `sqlite3WindowCodeStep`).
fn window_input(s: &Select) -> (i32, i32) {
    let it = &s.src.as_deref().expect("a FROM clause").a[0];
    let n = match &it.tab {
        Some(TabRef::Eph(t)) => t.lock().cols.len() as i32,
        _ => 0,
    };
    (it.i_cursor, n)
}

/// Whether `s` (or a SELECT inside it) has a FROM clause or something
/// else the code generator cannot code yet.
pub fn needs_planner(s: &Select) -> Option<&'static str> {
    fn ex(e: Option<&Expr>) -> Option<&'static str> {
        let e = e?;
        if let ExprX::Select(s) = &e.x {
            if let Some(w) = needs_planner(s) {
                return Some(w);
            }
        }
        if e.has(ep::TOKEN_ONLY | ep::LEAF) {
            return None;
        }
        ex(e.left.as_deref())
            .or_else(|| ex(e.right.as_deref()))
            .or_else(|| match &e.x {
                ExprX::List(l) => li(Some(l)),
                _ => None,
            })
    }
    fn li(l: Option<&ExprList>) -> Option<&'static str> {
        l?.a.iter().find_map(|it| ex(it.expr.as_deref()))
    }
    let mut cur = Some(s);
    while let Some(x) = cur {
        if let Some(src) = x.src.as_deref() {
            for it in &src.a {
                if let SrcU4::Subq(q) = &it.u4 {
                    if let Some(w) = needs_planner(&q.select) {
                        return Some(w);
                    }
                }
            }
        }
        if let Some(w) = li(x.e_list.as_deref())
            .or_else(|| ex(x.where_.as_deref()))
            .or_else(|| li(x.group_by.as_deref()))
            .or_else(|| ex(x.having.as_deref()))
            .or_else(|| li(x.order_by.as_deref()))
            .or_else(|| ex(x.limit.as_deref()))
        {
            return Some(w);
        }
        cur = x.prior.as_deref();
    }
    None
}

/// `codeOffset`
fn code_offset(p: &mut Parse, i_offset: i32, i_continue: i32) {
    if i_offset > 0 {
        p.vdbe().add_op3(op::IF_POS, i_offset, i_continue, 1);
        p.comment("OFFSET");
    }
}

/// `computeLimitRegisters`
fn compute_limit_registers(p: &mut Parse, s: &mut Select, i_break: i32) {
    if s.i_limit != 0 {
        return;
    }
    let Some(limit) = s.limit.as_deref_mut() else {
        return;
    };
    p.n_mem += 1;
    let i_limit = p.n_mem;
    s.i_limit = i_limit;
    let left = limit.left.as_deref_mut().expect("a limit");
    if let Some(n) = super::exprinfo::expr_is_integer_p(left, p, false) {
        p.vdbe().add_op2(op::INTEGER, n, i_limit);
        p.comment("LIMIT counter");
        if n == 0 {
            p.vdbe().goto(i_break);
        } else if n >= 0 && s.n_select_row > log_est(n as u64) {
            s.n_select_row = log_est(n as u64);
            s.sel_flags |= sf::FIXED_LIMIT;
        }
    } else {
        expr_code(p, left, i_limit);
        p.vdbe().add_op1(op::MUST_BE_INT, i_limit);
        p.comment("LIMIT counter");
        p.may_abort();
        p.vdbe().add_op2(op::IF_NOT, i_limit, i_break);
    }
    if let Some(r) = limit.right.as_deref_mut() {
        p.n_mem += 1;
        let i_offset = p.n_mem;
        s.i_offset = i_offset;
        p.n_mem += 1;
        expr_code(p, r, i_offset);
        p.vdbe().add_op1(op::MUST_BE_INT, i_offset);
        p.may_abort();
        p.comment("OFFSET counter");
        p.vdbe()
            .add_op3(op::OFFSET_LIMIT, i_limit, i_offset + 1, i_offset);
        p.comment("LIMIT+OFFSET");
    }
}

/// `codeDistinct`
fn code_distinct(
    p: &mut Parse,
    e_type: u8,
    i_tab: i32,
    addr_repeat: i32,
    el: &ExprList,
    reg_elem: i32,
) -> i32 {
    let n = el.a.len() as i32;
    match e_type {
        distinct::ORDERED => {
            let reg_prev = p.n_mem + 1;
            p.n_mem += n;
            let i_jump = p.current_addr() + n;
            for i in 0..n {
                let c = expr_nn_coll_opt(p, el.a[i as usize].expr.as_deref().expect("a column"));
                let v = p.vdbe();
                if i < n - 1 {
                    v.add_op3(op::NE, reg_elem + i, i_jump, reg_prev + i);
                } else {
                    v.add_op3(op::EQ, reg_elem + i, addr_repeat, reg_prev + i);
                }
                v.change_p4(-1, c.map_or(P4::NotUsed, P4::CollSeq));
                v.change_p5(NULLEQ as u16);
            }
            p.vdbe().add_op3(op::COPY, reg_elem, reg_prev, n - 1);
            reg_prev
        }
        distinct::UNIQUE => 0,
        _ => {
            let r1 = p.get_temp_reg();
            let v = p.vdbe();
            v.add_op4_int(op::FOUND, i_tab, addr_repeat, reg_elem, n);
            v.add_op3(op::MAKE_RECORD, reg_elem, n, r1);
            v.add_op4_int(op::IDX_INSERT, i_tab, r1, reg_elem, n);
            v.change_p5(OPFLAG_USESEEKRESULT);
            p.release_temp_reg(r1);
            i_tab
        }
    }
}

/// `sqlite3ExprCollSeq` (which may be none), as `codeDistinct` uses it.
fn expr_nn_coll_opt(p: &mut Parse, e: &Expr) -> Option<Arc<crate::vdbe::mem::CollSeq>> {
    super::codegen::expr_coll(p, e)
}

/// `OPFLAG_USESEEKRESULT`
pub(super) const OPFLAG_USESEEKRESULT: u16 = 0x10;
/// `OPFLAG_APPEND`
const OPFLAG_APPEND: u16 = 0x08;
/// `BTREE_UNORDERED`
const BTREE_UNORDERED: u16 = 8;

/// `fixDistinctOpenEph`
fn fix_distinct_open_eph(p: &mut Parse, e_type: u8, i_val: i32, addr: i32) {
    if p.n_err == 0 && (e_type == distinct::UNIQUE || e_type == distinct::ORDERED) {
        let v = p.vdbe();
        v.change_to_noop(addr);
        if v.get_op(addr + 1).opcode == op::EXPLAIN {
            v.change_to_noop(addr + 1);
        }
        if e_type == distinct::ORDERED {
            let o = v.get_op(addr);
            o.opcode = op::NULL;
            o.p1 = 1;
            o.p2 = i_val;
        }
    }
}

/// `makeSorterRecord`
fn make_sorter_record(
    p: &mut Parse,
    sort: &mut SortCtx,
    s: &mut Select,
    reg_base: i32,
    n_base: i32,
) -> i32 {
    let n_ob_sat = sort.n_ob_sat;
    p.n_mem += 1;
    let reg_out = p.n_mem;
    if let Some((reg, flags)) = sort.deferred_row_load.take() {
        expr_code_expr_list(
            p,
            s.e_list.as_deref_mut().expect("a result set"),
            reg,
            0,
            flags,
        );
    }
    p.vdbe().add_op3(
        op::MAKE_RECORD,
        reg_base + n_ob_sat,
        n_base - n_ob_sat,
        reg_out,
    );
    reg_out
}

/// `pushOntoSorter`
#[allow(clippy::too_many_arguments)]
fn push_onto_sorter(
    p: &mut Parse,
    sort: &mut SortCtx,
    s: &mut Select,
    order_by: &mut ExprList,
    reg_data: i32,
    reg_orig_data: i32,
    n_data: i32,
    n_prefix_reg: i32,
) {
    let b_seq = i32::from(sort.sort_flags & SORTFLAG_USE_SORTER == 0);
    let n_expr = order_by.a.len() as i32;
    let n_base = n_expr + b_seq + n_data;
    let reg_base;
    if n_prefix_reg != 0 {
        reg_base = reg_data - n_prefix_reg;
    } else {
        reg_base = p.n_mem + 1;
        p.n_mem += n_base;
    }
    let i_limit = if s.i_offset != 0 {
        s.i_offset + 1
    } else {
        s.i_limit
    };
    sort.label_done = p.make_label();
    let flags = ecel::DUP | if reg_orig_data != 0 { ecel::REF } else { 0 };
    expr_code_expr_list(p, order_by, reg_base, reg_orig_data, flags);
    if b_seq != 0 {
        p.vdbe()
            .add_op2(op::SEQUENCE, sort.i_ecursor, reg_base + n_expr);
    }
    if n_prefix_reg == 0 && n_data > 0 {
        expr_code_move(p, reg_data, reg_base + n_expr + b_seq, n_data);
    }
    let mut reg_record = 0;
    if sort.n_ob_sat > 0 {
        reg_record = make_sorter_record(p, sort, s, reg_base, n_base);
        let reg_prev_key = p.n_mem + 1;
        p.n_mem += sort.n_ob_sat;
        let n_key = n_expr - sort.n_ob_sat + b_seq;
        let addr_first = if b_seq != 0 {
            p.vdbe().add_op1(op::IF_NOT, reg_base + n_expr)
        } else {
            p.vdbe().add_op1(op::SEQUENCE_TEST, sort.i_ecursor)
        };
        p.vdbe()
            .add_op3(op::COMPARE, reg_prev_key, reg_base, sort.n_ob_sat);
        let old = {
            let o = p.vdbe().get_op(sort.addr_sort_index);
            o.p2 = n_key + n_data;
            match &o.p4 {
                P4::KeyInfo(k) => (**k).clone(),
                _ => unreachable!("the sorter's key"),
            }
        };
        let mut ki = old.clone();
        for f in ki.sort_flags.iter_mut().take(usize::from(ki.n_key_field)) {
            *f = 0;
        }
        p.vdbe().change_p4(-1, P4::KeyInfo(Arc::new(ki)));
        let n_extra = usize::from(old.n_all_field) - usize::from(old.n_key_field) - 1;
        let k2 = key_info_from_expr_list(p, order_by, sort.n_ob_sat as usize, n_extra);
        p.vdbe().get_op(sort.addr_sort_index).p4 = P4::KeyInfo(Arc::new(k2));
        let addr_jmp = p.current_addr();
        p.vdbe().add_op3(op::JUMP, addr_jmp + 1, 0, addr_jmp + 1);
        sort.label_bk_out = p.make_label();
        p.n_mem += 1;
        sort.reg_return = p.n_mem;
        p.vdbe()
            .add_op2(op::GOSUB, sort.reg_return, sort.label_bk_out);
        p.vdbe().add_op1(op::RESET_SORTER, sort.i_ecursor);
        if i_limit != 0 {
            p.vdbe().add_op2(op::IF_NOT, i_limit, sort.label_done);
        }
        p.vdbe().jump_here(addr_first);
        expr_code_move(p, reg_base, reg_prev_key, sort.n_ob_sat);
        p.vdbe().jump_here(addr_jmp);
    }
    let mut i_skip = 0;
    if i_limit != 0 {
        let i_csr = sort.i_ecursor;
        let v = p.vdbe();
        let a = v.current_addr() + 4;
        v.add_op2(op::IF_NOT_ZERO, i_limit, a);
        v.add_op2(op::LAST, i_csr, 0);
        i_skip = v.add_op4_int(
            op::IDX_LE,
            i_csr,
            0,
            reg_base + sort.n_ob_sat,
            n_expr - sort.n_ob_sat,
        );
        v.add_op1(op::DELETE, i_csr);
    }
    if reg_record == 0 {
        reg_record = make_sorter_record(p, sort, s, reg_base, n_base);
    }
    let o = if sort.sort_flags & SORTFLAG_USE_SORTER != 0 {
        op::SORTER_INSERT
    } else {
        op::IDX_INSERT
    };
    let v = p.vdbe();
    v.add_op4_int(
        o,
        sort.i_ecursor,
        reg_record,
        reg_base + sort.n_ob_sat,
        n_base - sort.n_ob_sat,
    );
    if i_skip != 0 {
        let to = if sort.label_ob_lopt != 0 {
            sort.label_ob_lopt
        } else {
            v.current_addr()
        };
        v.change_p2(i_skip, to);
    }
}

/// `selectInnerLoop` with `srcTab` -1.
#[allow(clippy::too_many_arguments)]
fn select_inner_loop(
    p: &mut Parse,
    s: &mut Select,
    sort: Option<&mut SortCtx>,
    order_by: Option<&mut ExprList>,
    dist: Option<&DistinctCtx>,
    dest: &mut SelectDest,
    i_continue: i32,
    i_break: i32,
) {
    select_inner_loop_src(p, s, -1, sort, order_by, dist, dest, i_continue, i_break);
}

/// `selectInnerLoop`: the row of `s` (or of the table `src_tab`, if not
/// negative) goes to `dest`.
#[allow(clippy::too_many_lines, clippy::too_many_arguments)]
fn select_inner_loop_src(
    p: &mut Parse,
    s: &mut Select,
    src_tab: i32,
    sort: Option<&mut SortCtx>,
    order_by: Option<&mut ExprList>,
    dist: Option<&DistinctCtx>,
    dest: &mut SelectDest,
    i_continue: i32,
    i_break: i32,
) {
    let has_distinct = dist.map_or(distinct::NOOP, |d| d.e_tnct_type);
    let e_dest = dest.e_dest;
    let i_parm = dest.i_sd_parm;
    let (mut sort, mut order_by) = match (sort, order_by) {
        (Some(a), Some(b)) => (Some(a), Some(b)),
        _ => (None, None),
    };
    if sort.is_none() && has_distinct == 0 {
        code_offset(p, s.i_offset, i_continue);
    }
    let mut n_result_col = s.e_list.as_ref().map_or(0, |l| l.a.len()) as i32;
    let mut n_prefix_reg = 0;
    if dest.i_sdst == 0 {
        if let (Some(st), Some(ob)) = (&sort, &order_by) {
            n_prefix_reg = ob.a.len() as i32;
            if st.sort_flags & SORTFLAG_USE_SORTER == 0 {
                n_prefix_reg += 1;
            }
            p.n_mem += n_prefix_reg;
        }
        dest.i_sdst = p.n_mem + 1;
        p.n_mem += n_result_col;
    } else if dest.i_sdst + n_result_col > p.n_mem {
        p.n_mem += n_result_col;
    }
    dest.n_sdst = n_result_col;
    let reg_result = dest.i_sdst;
    let mut reg_orig = reg_result;
    if src_tab >= 0 {
        for i in 0..n_result_col {
            p.vdbe().add_op3(op::COLUMN, src_tab, i, reg_result + i);
            let name = s.e_list.as_ref().expect("a result set").a[i as usize]
                .z_ename
                .clone()
                .unwrap_or_default();
            p.comment(crate::util::bstr::bstr(&name).to_string());
        }
    } else if e_dest != srt::EXISTS {
        let mut ecel_flags =
            if e_dest == srt::MEM || e_dest == srt::OUTPUT || e_dest == srt::COROUTINE {
                ecel::DUP
            } else {
                0
            };
        if let (Some(st), Some(ob)) = (&sort, &order_by) {
            if has_distinct == 0 && e_dest != srt::EPHEM_TAB && e_dest != srt::TABLE {
                ecel_flags |= ecel::OMITREF | ecel::REF;
                let el = s.e_list.as_deref_mut().expect("a result set");
                for i in st.n_ob_sat as usize..ob.a.len() {
                    let j = usize::from(ob.a[i].i_order_by_col);
                    if j > 0 {
                        el.a[j - 1].i_order_by_col = (i + 1 - st.n_ob_sat as usize) as u16;
                    }
                }
                for it in &el.a {
                    if it.i_order_by_col > 0 {
                        n_result_col -= 1;
                        reg_orig = 0;
                    }
                }
            }
        }
        if s.i_limit != 0 && ecel_flags & ecel::OMITREF != 0 && n_prefix_reg > 0 {
            sort.as_mut().expect("a sort").deferred_row_load = Some((reg_result, ecel_flags));
            reg_orig = 0;
        } else {
            expr_code_expr_list(
                p,
                s.e_list.as_deref_mut().expect("a result set"),
                reg_result,
                0,
                ecel_flags,
            );
        }
    }
    if has_distinct != 0 {
        let d = dist.expect("a DISTINCT");
        let el = s.e_list.as_deref().expect("a result set").clone();
        let i_tab = code_distinct(p, d.e_tnct_type, d.tab_tnct, i_continue, &el, reg_result);
        fix_distinct_open_eph(p, d.e_tnct_type, i_tab, d.addr_tnct);
        if sort.is_none() {
            code_offset(p, s.i_offset, i_continue);
        }
    }
    match e_dest {
        srt::FIFO | srt::DIST_FIFO | srt::TABLE | srt::EPHEM_TAB => {
            let r1 = p.get_temp_range(n_prefix_reg + 1);
            p.vdbe()
                .add_op3(op::MAKE_RECORD, reg_result, n_result_col, r1 + n_prefix_reg);
            if e_dest == srt::TABLE && dest.i_sd_parm2 != 0 {
                // OPFLAG_NOCHNG_MAGIC: an UPDATE ... FROM of a view (the
                // SQLITE_DEBUG build the golden listings come from marks it).
                p.vdbe().change_p5(0x6d);
            }
            if e_dest == srt::DIST_FIFO {
                let v = p.vdbe();
                let addr = v.current_addr() + 4;
                v.add_op4_int(op::FOUND, i_parm + 1, addr, r1, 0);
                v.add_op4_int(op::IDX_INSERT, i_parm + 1, r1, reg_result, n_result_col);
            }
            if let (Some(st), Some(ob)) = (sort.as_deref_mut(), order_by.as_deref_mut()) {
                push_onto_sorter(p, st, s, ob, r1 + n_prefix_reg, reg_orig, 1, n_prefix_reg);
            } else {
                let r2 = p.get_temp_reg();
                let v = p.vdbe();
                v.add_op2(op::NEW_ROWID, i_parm, r2);
                v.add_op3(op::INSERT, i_parm, r1, r2);
                v.change_p5(OPFLAG_APPEND);
                p.release_temp_reg(r2);
            }
            p.release_temp_range(r1, n_prefix_reg + 1);
        }
        srt::SET => {
            if let (Some(st), Some(ob)) = (sort.as_deref_mut(), order_by.as_deref_mut()) {
                push_onto_sorter(
                    p,
                    st,
                    s,
                    ob,
                    reg_result,
                    reg_orig,
                    n_result_col,
                    n_prefix_reg,
                );
                dest.i_sd_parm2 = 0;
            } else {
                let r1 = p.get_temp_reg();
                let aff = dest.z_aff_sdst.clone().unwrap_or_default();
                let v = p.vdbe();
                v.add_op4(op::MAKE_RECORD, reg_result, n_result_col, r1, P4::Str(aff));
                v.add_op4_int(op::IDX_INSERT, i_parm, r1, reg_result, n_result_col);
                if dest.i_sd_parm2 != 0 {
                    v.add_op4_int(op::FILTER_ADD, dest.i_sd_parm2, 0, reg_result, n_result_col);
                    p.explain_qp(false, "CREATE BLOOM FILTER");
                }
                p.release_temp_reg(r1);
            }
        }
        srt::EXISTS => {
            p.vdbe().add_op2(op::INTEGER, 1, i_parm);
        }
        srt::UPFROM => {
            if sort.is_some() {
                // (Only with SQLITE_ENABLE_UPDATE_DELETE_LIMIT.)
                p.not_yet("an UPDATE FROM with ORDER BY");
            } else {
                let i2 = dest.i_sd_parm2;
                let r1 = p.get_temp_reg();
                p.vdbe().add_op2(op::IS_NULL, reg_result, i_break);
                let k = i32::from(i2 < 0);
                p.vdbe()
                    .add_op3(op::MAKE_RECORD, reg_result + k, n_result_col - k, r1);
                if i2 < 0 {
                    p.vdbe().add_op3(op::INSERT, i_parm, r1, reg_result);
                } else {
                    p.vdbe()
                        .add_op4_int(op::IDX_INSERT, i_parm, r1, reg_result, i2);
                }
            }
        }
        srt::MEM => {
            if let (Some(st), Some(ob)) = (sort.as_deref_mut(), order_by.as_deref_mut()) {
                push_onto_sorter(
                    p,
                    st,
                    s,
                    ob,
                    reg_result,
                    reg_orig,
                    n_result_col,
                    n_prefix_reg,
                );
                dest.i_sd_parm = reg_result;
            } else if reg_result != i_parm {
                p.vdbe()
                    .add_op3(op::COPY, reg_result, i_parm, n_result_col - 1);
            }
        }
        srt::COROUTINE | srt::OUTPUT => {
            if let (Some(st), Some(ob)) = (sort.as_deref_mut(), order_by) {
                push_onto_sorter(
                    p,
                    st,
                    s,
                    ob,
                    reg_result,
                    reg_orig,
                    n_result_col,
                    n_prefix_reg,
                );
            } else if e_dest == srt::COROUTINE {
                p.vdbe().add_op1(op::YIELD, i_parm);
            } else {
                p.vdbe().add_op2(op::RESULT_ROW, reg_result, n_result_col);
            }
        }
        srt::QUEUE | srt::DIST_QUEUE => {
            let so = dest.order_by.clone().expect("a queue key");
            let n_key = so.a.len() as i32;
            let r1 = p.get_temp_reg();
            let r2 = p.get_temp_range(n_key + 2);
            let r3 = r2 + n_key + 1;
            let mut addr_test = 0;
            if e_dest == srt::DIST_QUEUE {
                addr_test =
                    p.vdbe()
                        .add_op4_int(op::FOUND, i_parm + 1, 0, reg_result, n_result_col);
            }
            p.vdbe()
                .add_op3(op::MAKE_RECORD, reg_result, n_result_col, r3);
            if e_dest == srt::DIST_QUEUE {
                p.vdbe().add_op2(op::IDX_INSERT, i_parm + 1, r3);
                p.vdbe().change_p5(OPFLAG_USESEEKRESULT);
            }
            for (i, it) in so.a.iter().enumerate() {
                p.vdbe().add_op2(
                    op::S_COPY,
                    reg_result + i32::from(it.i_order_by_col) - 1,
                    r2 + i as i32,
                );
            }
            p.vdbe().add_op2(op::SEQUENCE, i_parm, r2 + n_key);
            p.vdbe().add_op3(op::MAKE_RECORD, r2, n_key + 2, r1);
            p.vdbe()
                .add_op4_int(op::IDX_INSERT, i_parm, r1, r2, n_key + 2);
            if addr_test != 0 {
                p.vdbe().jump_here(addr_test);
            }
            p.release_temp_reg(r1);
            p.release_temp_range(r2, n_key + 2);
        }
        srt::DISCARD => {}
        _ => p.not_yet("a queue destination"),
    }
    if sort.is_none() && s.i_limit != 0 {
        p.vdbe().add_op2(op::DECR_JUMP_ZERO, s.i_limit, i_break);
    }
}

/// `generateSortTail`
#[allow(clippy::too_many_lines)]
fn generate_sort_tail(
    p: &mut Parse,
    s: &mut Select,
    sort: &mut SortCtx,
    order_by: &ExprList,
    n_column: i32,
    dest: &mut SelectDest,
) {
    let mut n_column = n_column;
    if sort.label_done == 0 {
        // (The loop was not coded: an error, or something not ported.)
        return;
    }
    let addr_break = sort.label_done;
    let addr_continue = p.make_label();
    let e_dest = dest.e_dest;
    let i_parm = dest.i_sd_parm;
    let n_key = order_by.a.len() as i32 - sort.n_ob_sat;
    if sort.n_ob_sat == 0 || n_key == 1 {
        let z = if sort.n_ob_sat != 0 {
            "LAST TERM OF "
        } else {
            ""
        };
        p.explain_qp(false, format!("USE TEMP B-TREE FOR {z}ORDER BY"));
    } else {
        p.explain_qp(
            false,
            format!("USE TEMP B-TREE FOR LAST {n_key} TERMS OF ORDER BY"),
        );
    }
    if sort.label_bk_out != 0 {
        let v = p.vdbe();
        v.add_op2(op::GOSUB, sort.reg_return, sort.label_bk_out);
        v.goto(addr_break);
        v.resolve_label(sort.label_bk_out);
    }
    let i_tab = sort.i_ecursor;
    let (reg_row, reg_rowid);
    if e_dest == srt::OUTPUT || e_dest == srt::COROUTINE || e_dest == srt::MEM {
        if e_dest == srt::MEM && s.i_offset != 0 {
            p.vdbe().add_op2(op::NULL, 0, dest.i_sdst);
        }
        reg_rowid = 0;
        reg_row = dest.i_sdst;
    } else {
        reg_rowid = p.get_temp_reg();
        if e_dest == srt::EPHEM_TAB || e_dest == srt::TABLE {
            reg_row = p.get_temp_reg();
            n_column = 0;
        } else {
            reg_row = p.get_temp_range(n_column);
        }
    }
    let addr;
    let i_sort_tab;
    let b_seq;
    if sort.sort_flags & SORTFLAG_USE_SORTER != 0 {
        p.n_mem += 1;
        let reg_sort_out = p.n_mem;
        i_sort_tab = p.n_tab;
        p.n_tab += 1;
        let mut addr_once = 0;
        if sort.label_bk_out != 0 {
            addr_once = p.vdbe().add_op0(op::ONCE);
        }
        let v = p.vdbe();
        v.add_op3(
            op::OPEN_PSEUDO,
            i_sort_tab,
            reg_sort_out,
            n_key + 1 + n_column,
        );
        if addr_once != 0 {
            v.jump_here(addr_once);
        }
        addr = 1 + v.add_op2(op::SORTER_SORT, i_tab, addr_break);
        v.add_op3(op::SORTER_DATA, i_tab, reg_sort_out, i_sort_tab);
        b_seq = 0;
    } else {
        addr = 1 + p.vdbe().add_op2(op::SORT, i_tab, addr_break);
        code_offset(p, s.i_offset, addr_continue);
        i_sort_tab = i_tab;
        b_seq = 1;
        if s.i_offset > 0 {
            p.vdbe().add_op2(op::ADD_IMM, s.i_limit, -1);
        }
    }
    let out = s.e_list.as_deref().expect("a result set");
    let mut i_col = n_key + b_seq - 1;
    for i in 0..n_column as usize {
        if out.a[i].i_order_by_col == 0 {
            i_col += 1;
        }
    }
    for i in (0..n_column as usize).rev() {
        let i_read = if out.a[i].i_order_by_col != 0 {
            i32::from(out.a[i].i_order_by_col) - 1
        } else {
            let r = i_col;
            i_col -= 1;
            r
        };
        let name = out.a[i].z_ename.clone();
        let v = p.vdbe();
        v.add_op3(op::COLUMN, i_sort_tab, i_read, reg_row + i as i32);
        v.comment(name.unwrap_or_default());
    }
    match e_dest {
        srt::TABLE | srt::EPHEM_TAB => {
            let v = p.vdbe();
            v.add_op3(op::COLUMN, i_sort_tab, n_key + b_seq, reg_row);
            v.add_op2(op::NEW_ROWID, i_parm, reg_rowid);
            v.add_op3(op::INSERT, i_parm, reg_row, reg_rowid);
            v.change_p5(OPFLAG_APPEND);
        }
        srt::SET => {
            let aff = dest.z_aff_sdst.clone().unwrap_or_default();
            let v = p.vdbe();
            v.add_op4(op::MAKE_RECORD, reg_row, n_column, reg_rowid, P4::Str(aff));
            v.add_op4_int(op::IDX_INSERT, i_parm, reg_rowid, reg_row, n_column);
        }
        srt::MEM => {}
        _ => {
            if e_dest == srt::OUTPUT {
                p.vdbe().add_op2(op::RESULT_ROW, dest.i_sdst, n_column);
            } else {
                p.vdbe().add_op1(op::YIELD, dest.i_sd_parm);
            }
        }
    }
    if reg_rowid != 0 {
        if e_dest == srt::SET {
            p.release_temp_range(reg_row, n_column);
        } else {
            p.release_temp_reg(reg_row);
        }
        p.release_temp_reg(reg_rowid);
    }
    p.resolve_label(addr_continue);
    let v = p.vdbe();
    if sort.sort_flags & SORTFLAG_USE_SORTER != 0 {
        v.add_op2(op::SORTER_NEXT, i_tab, addr);
    } else {
        v.add_op2(op::NEXT, i_tab, addr);
    }
    if sort.reg_return != 0 {
        v.add_op1(op::RETURN, sort.reg_return);
    }
    v.resolve_label(addr_break);
}

/// `sqlite3CopySortOrder`
fn copy_sort_order(p1: &mut ExprList, p2: Option<&ExprList>) -> bool {
    match p2 {
        Some(p2) if p1.a.len() == p2.a.len() => {
            for (a, b) in p1.a.iter_mut().zip(&p2.a) {
                a.sort_flags = b.sort_flags & KEYINFO_ORDER_DESC;
            }
            true
        }
        _ => false,
    }
}

/// `sameSrcAlias`: whether a FROM item other than `p0` (the first of
/// `src` if `skip_first`) has its table and alias.
fn same_src_alias(p0: &SrcItem, src: &SrcList, skip_first: bool) -> bool {
    for (i, p1) in src.a.iter().enumerate() {
        if skip_first && i == 0 {
            continue;
        }
        let same_tab = match (&p0.tab, &p1.tab) {
            (Some(TabRef::Eph(a)), Some(TabRef::Eph(b))) => std::sync::Arc::ptr_eq(&a.0, &b.0),
            (a, b) => a == b,
        };
        let same_alias = match (&p0.z_alias, &p1.z_alias) {
            (None, None) => true,
            (Some(a), Some(b)) => crate::util::strings::str_icmp(a, b) == 0,
            _ => false,
        };
        if same_tab && same_alias {
            return true;
        }
        if let SrcU4::Subq(sq) = &p1.u4 {
            if p1.fg.is_subquery && sq.select.sel_flags & sf::NESTED_FROM != 0 {
                if let Some(inner) = sq.select.src.as_deref() {
                    if same_src_alias(p0, inner, false) {
                        return true;
                    }
                }
            }
        }
    }
    false
}

/// `sqlite3Select`: code `s`, sending its rows to `dest`.  True on error.
#[allow(clippy::too_many_lines)]
pub fn select_code(p: &mut Parse, s: &mut Select, dest: &mut SelectDest) -> bool {
    select_code_inner(p, s, dest, false)
}

/// `sqlite3Select`, for a SELECT that is the left part of a compound
/// (`has_next`: C's `pNext` is set) or not.
fn select_code_inner(p: &mut Parse, s: &mut Select, dest: &mut SelectDest, has_next: bool) -> bool {
    p.vdbe();
    if p.n_err > 0 {
        return true;
    }
    if super::auth::denied(p, super::auth::action::SELECT, None, None, None) {
        return true;
    }
    let saved_ob = s.order_by.clone();
    let rc = select_code_body(p, s, dest, has_next);
    // (A compound keeps the ORDER BY that multiSelect gave it, as in C.)
    if s.order_by.is_none() || saved_ob.is_some() {
        s.order_by = saved_ob;
    }
    rc
}

fn select_code_body(p: &mut Parse, s: &mut Select, dest: &mut SelectDest, has_next: bool) -> bool {
    if dest.e_dest <= srt::DIST_QUEUE {
        if let Some(ob) = s.order_by.take() {
            if !s.win.is_empty() {
                p.win_orphans.push(ob);
            }
        }
        s.sel_flags &= !sf::DISTINCT;
    }
    super::select_prep::select_prep(p, s, &mut Vec::new());
    if p.n_err > 0 {
        p.explain_pop();
        return true;
    }
    if s.sel_flags & sf::UF_SRC_CHECK != 0 {
        let src = s.src.as_deref().expect("a FROM clause");
        if same_src_alias(&src.a[0], src, true) {
            let p0 = &src.a[0];
            let name = match (&p0.z_alias, &p0.tab) {
                (Some(a), _) => a.clone(),
                (None, Some(TabRef::Schema { name, .. })) => name.clone(),
                _ => p0.z_name.clone().unwrap_or_default(),
            };
            p.error_msg(format!(
                "target object/alias may not appear in FROM clause: {}",
                crate::util::bstr::bstr(&name)
            ));
            p.explain_pop();
            return true;
        }
        s.sel_flags &= !sf::UF_SRC_CHECK;
    }
    if dest.e_dest == srt::OUTPUT {
        super::select_prep::generate_column_names(p, s);
    }
    if super::window_code::window_rewrite(p, s) {
        p.explain_pop();
        return true;
    }
    if subquery_prep(p, s, dest) {
        p.explain_pop();
        return true;
    }
    if let Some(w) = needs_planner(s) {
        p.not_yet(w);
        return true;
    }
    if s.prior.is_some() {
        let rc = multi_select(p, s, dest, has_next);
        if !has_next {
            p.explain_pop();
        }
        return rc;
    }
    if p.b_has_exists && p.db.opt_enabled(opt::EXISTS_TO_JOIN) {
        exists_to_join(p, s, &mut Vec::new(), &mut 0);
    }
    if s.where_.as_deref().is_some_and(|w| w.op == tk::AND)
        && p.db.opt_enabled(opt::PROPAGATE_CONST)
    {
        propagate_constants(p, s);
    }
    if p.db.opt_enabled(opt::QUERY_FLATTENER | opt::COUNT_OF_VIEW) {
        count_of_view_optimization(p, s);
    }
    if code_from_subqueries(p, s) {
        p.explain_pop();
        return true;
    }
    let mut order_by = if dest.e_dest <= srt::FIFO {
        None
    } else {
        s.order_by.take()
    };
    if dest.e_dest <= srt::FIFO {
        // (IgnorableOrderby: C keeps the clause but does not sort.)
        order_by = None;
    }
    let mut sort = SortCtx {
        has_order_by: order_by.is_some(),
        ..Default::default()
    };
    let mut dist = DistinctCtx {
        is_tnct: u8::from(s.sel_flags & sf::DISTINCT != 0),
        ..Default::default()
    };
    if s.sel_flags & (sf::DISTINCT | sf::AGGREGATE) == sf::DISTINCT && s.win.is_empty() {
        let el = s.e_list.as_deref_mut().expect("a result set");
        if copy_sort_order(el, order_by.as_deref())
            && expr_list_compare(Some(el), order_by.as_deref(), -1) == 0
            && p.db.opt_enabled(opt::GROUP_BY_ORDER)
        {
            s.sel_flags &= !sf::DISTINCT;
            let mut gb = el.clone();
            for (i, it) in gb.a.iter_mut().enumerate() {
                it.i_order_by_col = (i + 1) as u16;
            }
            s.group_by = Some(Box::new(gb));
            s.sel_flags |= sf::AGGREGATE;
            dist.is_tnct = 2;
        }
    }
    let mut n_result = s.e_list.as_ref().map_or(0, |l| l.a.len());
    if let Some(ob) = order_by.as_deref() {
        let k = key_info_from_expr_list(p, ob, 0, n_result);
        sort.i_ecursor = p.n_tab;
        p.n_tab += 1;
        let n = ob.a.len() as i32 + 1 + n_result as i32;
        sort.addr_sort_index = p.vdbe().add_op4(
            op::OPEN_EPHEMERAL,
            sort.i_ecursor,
            n,
            0,
            P4::KeyInfo(Arc::new(k)),
        );
    } else {
        sort.addr_sort_index = -1;
    }
    if dest.e_dest == srt::EPHEM_TAB {
        p.vdbe()
            .add_op2(op::OPEN_EPHEMERAL, dest.i_sd_parm, n_result as i32);
        if s.sel_flags & sf::NESTED_FROM != 0 {
            // Result columns that are never used: the trailing ones go,
            // the others become NULL.
            let el = s.e_list.as_deref_mut().expect("a result set");
            while el.a.len() > 1 && !el.a[el.a.len() - 1].b_used {
                el.a.pop();
            }
            for it in &mut el.a {
                if !it.b_used {
                    if let Some(e) = it.expr.as_deref_mut() {
                        e.op = tk::NULL;
                    }
                }
            }
            n_result = el.a.len();
        }
    }
    let i_end = p.make_label();
    if s.sel_flags & sf::FIXED_LIMIT == 0 {
        s.n_select_row = 320;
    }
    if s.limit.is_some() {
        compute_limit_registers(p, s, i_end);
    }
    if s.i_limit == 0 && sort.addr_sort_index >= 0 {
        p.vdbe()
            .change_opcode(sort.addr_sort_index, op::SORTER_OPEN);
        sort.sort_flags |= SORTFLAG_USE_SORTER;
    }
    if s.sel_flags & sf::DISTINCT != 0 {
        dist.tab_tnct = p.n_tab;
        p.n_tab += 1;
        let k = key_info_from_expr_list(p, s.e_list.as_deref().expect("a result set"), 0, 0);
        dist.addr_tnct = p.vdbe().add_op4(
            op::OPEN_EPHEMERAL,
            dist.tab_tnct,
            0,
            0,
            P4::KeyInfo(Arc::new(k)),
        );
        p.vdbe().change_p5(BTREE_UNORDERED);
        dist.e_tnct_type = distinct::UNORDERED;
    } else {
        dist.e_tnct_type = distinct::NOOP;
    }
    if s.sel_flags & sf::AGGREGATE == 0 && s.group_by.is_none() {
        let wctrl = (if dist.is_tnct != 0 {
            wf::WANT_DISTINCT
        } else {
            0
        }) | (s.sel_flags & sf::FIXED_LIMIT) as u16;
        let win = s.win.first().copied();
        let mut win_input = (0, 0);
        if let Some(id) = win {
            win_input = window_input(s);
            let n_eph = match s.src.as_deref().map(|l| &l.a[0].u4) {
                Some(SrcU4::Subq(q)) => q.select.e_list.as_ref().map_or(0, |l| l.a.len()) as i32,
                _ => 0,
            };
            super::window_code::code_init(p, id, n_eph);
        }
        let src = s.src.take().map(|b| *b).unwrap_or_default();
        let n_select_row = i32::from(s.n_select_row);
        let r = super::where_::where_begin(
            p,
            src,
            s.where_.as_deref(),
            order_by.as_deref(),
            s.e_list.as_deref(),
            Some(&*s),
            order_by.as_deref(),
            wctrl,
            n_select_row,
        );
        let wi = match r {
            Ok(wi) => wi,
            Err(src) => {
                s.src = Some(Box::new(src));
                p.explain_pop();
                return true;
            }
        };
        if wi.n_row_out < s.n_select_row {
            s.n_select_row = wi.n_row_out;
            if dest.e_dest <= srt::DIST_QUEUE && dest.e_dest >= srt::DIST_FIFO {
                s.n_select_row -= 30;
            }
        }
        if dist.is_tnct != 0 && wi.e_distinct != 0 {
            dist.e_tnct_type = wi.e_distinct;
        }
        if let Some(ob) = order_by.as_deref() {
            sort.n_ob_sat = wi.is_ordered();
            sort.label_ob_lopt = wi.order_by_limit_opt_label();
            if sort.n_ob_sat == ob.a.len() as i32 {
                order_by = None;
                sort.has_order_by = false;
            }
        }
        if sort.addr_sort_index >= 0 && order_by.is_none() {
            p.vdbe().change_to_noop(sort.addr_sort_index);
        }
        let mut ob = order_by.take();
        if let Some(id) = win {
            let addr_gosub = p.make_label();
            let i_cont = p.make_label();
            let i_break = p.make_label();
            p.n_mem += 1;
            let reg_gosub = p.n_mem;
            let (csr, n_input) = win_input;
            let src = super::window_code::code_step(p, id, csr, n_input, wi, reg_gosub, addr_gosub);
            s.src = Some(Box::new(src));
            p.vdbe().add_op2(op::GOTO, 0, i_break);
            p.resolve_label(addr_gosub);
            p.noop_comment("inner-loop subroutine");
            sort.label_ob_lopt = 0;
            select_inner_loop(
                p,
                s,
                if ob.is_some() { Some(&mut sort) } else { None },
                ob.as_deref_mut(),
                Some(&dist),
                dest,
                i_cont,
                i_break,
            );
            p.resolve_label(i_cont);
            p.vdbe().add_op1(op::RETURN, reg_gosub);
            p.comment("end inner-loop subroutine");
            p.resolve_label(i_break);
            super::window_code::code_done(p, id);
        } else {
            let (i_cont, i_brk) = (wi.i_continue, wi.i_break);
            select_inner_loop(
                p,
                s,
                if ob.is_some() { Some(&mut sort) } else { None },
                ob.as_deref_mut(),
                Some(&dist),
                dest,
                i_cont,
                i_brk,
            );
            let src = super::where_::where_end(p, wi);
            s.src = Some(Box::new(src));
        }
        order_by = ob;
    } else {
        code_aggregate(p, s, &mut sort, &mut order_by, &dist, dest);
    }
    if dist.e_tnct_type == distinct::UNORDERED {
        p.explain_qp(false, "USE TEMP B-TREE FOR DISTINCT");
    }
    if let Some(ob) = order_by.as_deref() {
        generate_sort_tail(p, s, &mut sort, ob, n_result as i32, dest);
    }
    p.resolve_label(i_end);
    let rc = p.n_err > 0;
    p.explain_pop();
    rc
}

/// `sqlite3SelectOpName`
fn op_name(o: u8) -> &'static str {
    super::select::select_op_name(o)
}

/// The SELECT `d` steps along `pPrior` from `s`.
fn nth_prior(s: &mut Select, d: usize) -> &mut Select {
    let mut cur = s;
    for _ in 0..d {
        cur = cur.prior.as_deref_mut().expect("a prior");
    }
    cur
}

/// `multiSelect`: a compound SELECT.  True on error.
fn multi_select(p: &mut Parse, s: &mut Select, out: &mut SelectDest, has_next: bool) -> bool {
    let mut dest = out.clone();
    if dest.e_dest == srt::EPHEM_TAB {
        let n = s.e_list.as_ref().map_or(0, |l| l.a.len()) as i32;
        p.vdbe().add_op2(op::OPEN_EPHEMERAL, dest.i_sd_parm, n);
        dest.e_dest = srt::TABLE;
    }
    let mut rc = false;
    let mut done = false;
    if s.sel_flags & sf::MULTI_VALUE != 0 {
        if let Some(r) = multi_select_values(p, s, &mut dest) {
            rc = r;
            done = true;
        }
    }
    if !done {
        if s.sel_flags & sf::RECURSIVE != 0 && has_anchor(s) {
            generate_with_recursive_query(p, s, &mut dest);
            rc = p.n_err > 0;
        } else if s.order_by.is_some() {
            return multi_select_by_merge(p, s, out, has_next);
        } else if s.op != tk::ALL && !union_with_limit_one(p.db, s) {
            let mut one = super::expr::expr_int32(1);
            one.n_height = 1;
            let mut l = super::expr::list_append(None, Some(one));
            l.a[0].i_order_by_col = 1;
            s.order_by = Some(l);
            return multi_select_by_merge(p, s, out, has_next);
        } else {
            let mut prior = s.prior.take().expect("a prior");
            if prior.prior.is_none() {
                p.explain_qp(true, "COMPOUND QUERY");
                p.explain_qp(true, "LEFT-MOST SUBQUERY");
            }
            prior.i_limit = s.i_limit;
            prior.i_offset = s.i_offset;
            prior.limit = s.limit.as_deref().map(super::expr::expr_dup);
            rc = select_code_inner(p, &mut prior, &mut dest, true);
            prior.limit = None;
            if rc {
                s.prior = Some(prior);
            } else {
                s.i_limit = prior.i_limit;
                s.i_offset = prior.i_offset;
                let mut addr = 0;
                if s.i_limit != 0 {
                    addr = p.vdbe().add_op1(op::IF_NOT, s.i_limit);
                    p.comment("Jump ahead if LIMIT reached");
                    if s.i_offset != 0 {
                        let (l, o) = (s.i_limit, s.i_offset);
                        p.vdbe().add_op3(op::OFFSET_LIMIT, l, o + 1, o);
                    }
                }
                p.explain_qp(true, "UNION ALL");
                rc = select_code_inner(p, s, &mut dest, has_next);
                s.n_select_row =
                    crate::util::logest::log_est_add(s.n_select_row, prior.n_select_row);
                s.prior = Some(prior);
                if let Some(n) = s.limit.as_deref().and_then(|l| {
                    super::exprinfo::expr_is_integer_p(
                        l.left.as_deref().expect("a limit"),
                        p,
                        false,
                    )
                }) {
                    if n > 0 && s.n_select_row > log_est(n as u64) {
                        s.n_select_row = log_est(n as u64);
                    }
                }
                if addr != 0 {
                    p.vdbe().jump_here(addr);
                }
                if !has_next {
                    p.explain_pop();
                }
            }
        }
    }
    out.i_sdst = dest.i_sdst;
    out.n_sdst = dest.n_sdst;
    out.i_sd_parm2 = dest.i_sd_parm2;
    rc
}

/// `unionWithLimitOne`
fn union_with_limit_one(db: &crate::connection::Connection, s: &Select) -> bool {
    if s.op != tk::UNION {
        return false;
    }
    let Some(l) = s.limit.as_deref() else {
        return false;
    };
    if l.right.is_some() {
        return false;
    }
    expr_is_integer(l.left.as_deref().expect("a limit")) == Some(1)
        && db.opt_enabled(opt::UNION_LIMIT)
}

/// `multiSelectValues`: `None` if the VALUES has a window function (C's
/// -1), else whether it failed.
fn multi_select_values(p: &mut Parse, s: &mut Select, dest: &mut SelectDest) -> Option<bool> {
    let show_all = s.limit.is_none();
    let n_parts = super::resolve::compound_len(s);
    let mut n_row = 1;
    for d in 0..n_parts {
        if !nth_prior(s, d).win.is_empty() {
            return None;
        }
        if d + 1 < n_parts {
            n_row += i32::from(show_all);
        }
    }
    let rows = if n_row == 1 { "" } else { "S" };
    p.explain_qp(false, format!("SCAN {n_row} CONSTANT ROW{rows}"));
    for idx in 0..n_parts {
        let part = super::resolve::compound_part(s, idx);
        select_inner_loop(p, part, None, None, None, dest, 1, 1);
        if !show_all {
            break;
        }
        // (C stores the count of rows itself here, not its LogEst.)
        part.n_select_row = n_row as i16;
    }
    Some(false)
}

/// `multiSelectCollSeq`
fn multi_select_coll(
    p: &mut Parse,
    s: &Select,
    i_col: usize,
) -> Option<Arc<crate::vdbe::mem::CollSeq>> {
    let r = match s.prior.as_deref() {
        Some(pr) => multi_select_coll(p, pr, i_col),
        None => None,
    };
    if r.is_some() {
        return r;
    }
    let e = s
        .e_list
        .as_ref()
        .and_then(|l| l.a.get(i_col))
        .and_then(|it| it.expr.as_deref())?;
    super::codegen::expr_coll(p, e)
}

/// `multiSelectByMergeKeyInfo`
fn merge_key_info(p: &mut Parse, s: &mut Select, n_extra: usize) -> crate::vdbe::record::KeyInfo {
    let n_ob = s.order_by.as_ref().map_or(0, |l| l.a.len());
    let mut k = super::codegen::key_info_alloc(p, n_ob + n_extra, 1);
    for i in 0..n_ob {
        let (has_collate, col) = {
            let it = &s.order_by.as_ref().expect("an ORDER BY").a[i];
            (
                it.expr.as_deref().expect("a term").has(ep::COLLATE),
                usize::from(it.i_order_by_col),
            )
        };
        let c;
        if has_collate {
            let e = s.order_by.as_ref().expect("an ORDER BY").a[i]
                .expr
                .clone()
                .expect("a term");
            c = super::codegen::expr_coll(p, &e);
        } else {
            let enc = p.db.enc;
            let cc = multi_select_coll(p, s, col.wrapping_sub(1))
                .unwrap_or_else(|| super::codegen::coll_seq(p.db, b"BINARY", enc));
            let name = cc.name.clone();
            let ob = s.order_by.as_deref_mut().expect("an ORDER BY");
            let t = ob.a[i].expr.take().expect("a term");
            ob.a[i].expr = Some(super::resolve::add_collate_string(p, t, name.as_bytes()));
            c = Some(cc);
        }
        k.coll[i] = c;
        k.sort_flags[i] = s.order_by.as_ref().expect("an ORDER BY").a[i].sort_flags;
    }
    k
}

/// `generateOutputSubroutine`
#[allow(clippy::too_many_arguments)]
fn generate_output_subroutine(
    p: &mut Parse,
    s: &Select,
    input: &SelectDest,
    dest: &mut SelectDest,
    reg_return: i32,
    reg_prev: i32,
    key_info: Option<&Arc<crate::vdbe::record::KeyInfo>>,
    i_break: i32,
) -> i32 {
    let addr = p.current_addr();
    let i_continue = p.make_label();
    if reg_prev != 0 {
        let v = p.vdbe();
        let addr1 = v.add_op1(op::IF_NOT, reg_prev);
        let k = key_info.cloned().map_or(P4::NotUsed, P4::KeyInfo);
        let addr2 = v.add_op4(op::COMPARE, input.i_sdst, reg_prev + 1, input.n_sdst, k);
        v.add_op3(op::JUMP, addr2 + 2, i_continue, addr2 + 2);
        v.jump_here(addr1);
        v.add_op3(op::COPY, input.i_sdst, reg_prev + 1, input.n_sdst - 1);
        v.add_op2(op::INTEGER, 1, reg_prev);
    }
    code_offset(p, s.i_offset, i_continue);
    match dest.e_dest {
        srt::FIFO | srt::DIST_FIFO | srt::TABLE | srt::EPHEM_TAB => {
            let r1 = p.get_temp_reg();
            let r2 = p.get_temp_reg();
            let i_parm = dest.i_sd_parm;
            let v = p.vdbe();
            v.add_op3(op::MAKE_RECORD, input.i_sdst, input.n_sdst, r1);
            if dest.e_dest == srt::DIST_FIFO {
                v.add_op4_int(op::IDX_INSERT, i_parm + 1, r1, input.i_sdst, input.n_sdst);
            }
            v.add_op2(op::NEW_ROWID, i_parm, r2);
            v.add_op3(op::INSERT, i_parm, r1, r2);
            v.change_p5(OPFLAG_APPEND);
            p.release_temp_reg(r2);
            p.release_temp_reg(r1);
        }
        srt::EXISTS => {
            p.vdbe().add_op2(op::INTEGER, 1, dest.i_sd_parm);
        }
        srt::SET => {
            let r1 = p.get_temp_reg();
            let aff = dest.z_aff_sdst.clone().unwrap_or_default();
            let v = p.vdbe();
            v.add_op4(
                op::MAKE_RECORD,
                input.i_sdst,
                input.n_sdst,
                r1,
                P4::Str(aff),
            );
            v.add_op4_int(
                op::IDX_INSERT,
                dest.i_sd_parm,
                r1,
                input.i_sdst,
                input.n_sdst,
            );
            if dest.i_sd_parm2 > 0 {
                v.add_op4_int(
                    op::FILTER_ADD,
                    dest.i_sd_parm2,
                    0,
                    input.i_sdst,
                    input.n_sdst,
                );
                p.explain_qp(false, "CREATE BLOOM FILTER");
            }
            p.release_temp_reg(r1);
        }
        srt::MEM => expr_code_move(p, input.i_sdst, dest.i_sd_parm, input.n_sdst),
        srt::COROUTINE => {
            if dest.i_sdst == 0 {
                dest.i_sdst = p.get_temp_range(input.n_sdst);
                dest.n_sdst = input.n_sdst;
            }
            expr_code_move(p, input.i_sdst, dest.i_sdst, input.n_sdst);
            p.vdbe().add_op1(op::YIELD, dest.i_sd_parm);
        }
        srt::DISCARD => {}
        srt::QUEUE | srt::DIST_QUEUE => {
            // The rows of a recursive CTE's compound with ORDER BY go into
            // its queue (an index on the ORDER BY key, a sequence number
            // and the record).
            let so = dest.order_by.clone().expect("a queue key");
            let n_key = so.a.len() as i32;
            let i_parm = dest.i_sd_parm;
            let r1 = p.get_temp_reg();
            let r2 = p.get_temp_range(n_key + 2);
            let r3 = r2 + n_key + 1;
            p.vdbe()
                .add_op3(op::MAKE_RECORD, input.i_sdst, input.n_sdst, r3);
            if dest.e_dest == srt::DIST_QUEUE {
                p.vdbe().add_op2(op::IDX_INSERT, i_parm + 1, r3);
            }
            for (ii, it) in so.a.iter().enumerate() {
                p.vdbe().add_op2(
                    op::S_COPY,
                    input.i_sdst + i32::from(it.i_order_by_col) - 1,
                    r2 + ii as i32,
                );
            }
            p.vdbe().add_op2(op::SEQUENCE, i_parm, r2 + n_key);
            p.vdbe().add_op3(op::MAKE_RECORD, r2, n_key + 2, r1);
            p.vdbe()
                .add_op4_int(op::IDX_INSERT, i_parm, r1, r2, n_key + 2);
            p.release_temp_reg(r1);
            p.release_temp_range(r2, n_key + 2);
        }
        _ => {
            p.vdbe().add_op2(op::RESULT_ROW, input.i_sdst, input.n_sdst);
        }
    }
    if s.i_limit != 0 {
        p.vdbe().add_op2(op::DECR_JUMP_ZERO, s.i_limit, i_break);
    }
    p.resolve_label(i_continue);
    p.vdbe().add_op1(op::RETURN, reg_return);
    addr
}

/// `multiSelectByMerge`: a compound SELECT with an ORDER BY, as two
/// co-routines merged.  True on error.
#[allow(clippy::too_many_lines)]
fn multi_select_by_merge(
    p: &mut Parse,
    s: &mut Select,
    out: &mut SelectDest,
    has_next: bool,
) -> bool {
    let _ = has_next;
    let label_end = p.make_label();
    let label_cmpr = p.make_label();
    let o = s.op;
    let n_e = s.e_list.as_ref().map_or(0, |l| l.a.len());
    if o != tk::ALL {
        for i in 1..=n_e {
            let present = s
                .order_by
                .as_ref()
                .expect("an ORDER BY")
                .a
                .iter()
                .any(|it| usize::from(it.i_order_by_col) == i);
            if !present {
                let ne = super::expr::expr_int32(i as i32);
                let l = super::expr::list_append(s.order_by.take(), Some(ne));
                s.order_by = Some(l);
                let ob = s.order_by.as_deref_mut().expect("an ORDER BY");
                let k = ob.a.len() - 1;
                ob.a[k].i_order_by_col = i as u16;
            }
        }
    }
    let n_order_by = s.order_by.as_ref().map_or(0, |l| l.a.len());
    let mut permute: Vec<u32> = vec![n_order_by as u32];
    let mut keep = false;
    for (i, it) in s
        .order_by
        .as_ref()
        .expect("an ORDER BY")
        .a
        .iter()
        .enumerate()
    {
        let v = u32::from(it.i_order_by_col).wrapping_sub(1);
        permute.push(v);
        if v != i as u32 {
            keep = true;
        }
    }
    let permute = keep.then_some(permute);
    let key_merge = merge_key_info(p, s, 1);
    let reg_prev;
    let mut key_dup = None;
    if o == tk::ALL {
        reg_prev = 0;
    } else {
        reg_prev = p.n_mem + 1;
        p.n_mem += n_e as i32 + 1;
        p.vdbe().add_op2(op::INTEGER, 0, reg_prev);
        let mut k = super::codegen::key_info_alloc(p, n_e, 1);
        for i in 0..n_e {
            k.coll[i] = multi_select_coll(p, s, i);
            k.sort_flags[i] = 0;
        }
        key_dup = Some(Arc::new(k));
    }
    let mut n_select = 1;
    if (o == tk::ALL || o == tk::UNION) && p.db.opt_enabled(opt::BALANCED_MERGE) {
        let mut cur: &Select = s;
        while let Some(pr) = cur.prior.as_deref() {
            if cur.op != o {
                break;
            }
            n_select += 1;
            cur = pr;
        }
    }
    let split_d = if n_select <= 3 {
        0
    } else {
        (2..n_select).step_by(2).count()
    };
    let mut prior = nth_prior(s, split_d).prior.take().expect("a prior");
    prior.order_by = s.order_by.as_deref().map(super::expr::list_dup);
    {
        let el = s.e_list.take();
        let mut ob = s.order_by.take();
        super::resolve::resolve_order_group_by_alias(p, el.as_deref(), ob.as_deref_mut(), "ORDER");
        s.e_list = el;
        s.order_by = ob;
        let el = prior.e_list.take();
        let mut ob = prior.order_by.take();
        super::resolve::resolve_order_group_by_alias(p, el.as_deref(), ob.as_deref_mut(), "ORDER");
        prior.e_list = el;
        prior.order_by = ob;
    }
    compute_limit_registers(p, s, label_end);
    let (reg_limit_a, reg_limit_b);
    if s.i_limit != 0 && (o == tk::ALL || union_with_limit_one(p.db, s)) {
        p.n_mem += 1;
        reg_limit_a = p.n_mem;
        p.n_mem += 1;
        reg_limit_b = p.n_mem;
        let from = if s.i_offset != 0 {
            s.i_offset + 1
        } else {
            s.i_limit
        };
        let v = p.vdbe();
        v.add_op2(op::COPY, from, reg_limit_a);
        v.add_op2(op::COPY, reg_limit_a, reg_limit_b);
    } else {
        reg_limit_a = 0;
        reg_limit_b = 0;
    }
    s.limit = None;
    let reg_addr_a = p.n_mem + 1;
    let reg_addr_b = p.n_mem + 2;
    let reg_out_a = p.n_mem + 3;
    let reg_out_b = p.n_mem + 4;
    p.n_mem += 4;
    let mut dest_a = SelectDest::new(srt::COROUTINE, reg_addr_a);
    let mut dest_b = SelectDest::new(srt::COROUTINE, reg_addr_b);
    p.explain_qp(true, format!("MERGE ({})", op_name(s.op)));
    let addr_select_a = p.current_addr() + 1;
    let addr1 = p
        .vdbe()
        .add_op3(op::INIT_COROUTINE, reg_addr_a, 0, addr_select_a);
    p.comment("SUBR: next-A");
    prior.i_limit = reg_limit_a;
    p.explain_qp(true, "LEFT");
    select_code_inner(p, &mut prior, &mut dest_a, false);
    p.vdbe().end_coroutine(reg_addr_a);
    p.clear_temp_reg_cache();
    p.vdbe().jump_here(addr1);
    let addr_select_b = p.current_addr() + 1;
    let addr1 = p
        .vdbe()
        .add_op3(op::INIT_COROUTINE, reg_addr_b, 0, addr_select_b);
    p.comment("SUBR: next-B");
    let saved_limit = s.i_limit;
    let saved_offset = s.i_offset;
    s.i_limit = reg_limit_b;
    s.i_offset = 0;
    p.explain_qp(true, "RIGHT");
    select_code_inner(p, s, &mut dest_b, has_next);
    s.i_limit = saved_limit;
    s.i_offset = saved_offset;
    p.vdbe().end_coroutine(reg_addr_b);
    p.clear_temp_reg_cache();
    p.noop_comment("SUBR: out-A");
    let addr_out_a = generate_output_subroutine(
        p,
        s,
        &dest_a,
        out,
        reg_out_a,
        reg_prev,
        key_dup.as_ref(),
        label_end,
    );
    let mut addr_out_b = 0;
    if o == tk::ALL || o == tk::UNION {
        p.noop_comment("SUBR: out-B");
        addr_out_b = generate_output_subroutine(
            p,
            s,
            &dest_b,
            out,
            reg_out_b,
            reg_prev,
            key_dup.as_ref(),
            label_end,
        );
    }
    let (addr_eof_a, addr_eof_a_no_b);
    if o == tk::EXCEPT || o == tk::INTERSECT {
        addr_eof_a = label_end;
        addr_eof_a_no_b = label_end;
    } else {
        p.noop_comment("SUBR: eof-A");
        addr_eof_a = p.vdbe().add_op2(op::GOSUB, reg_out_b, addr_out_b);
        p.comment("out-B");
        addr_eof_a_no_b = p.vdbe().add_op2(op::YIELD, reg_addr_b, label_end);
        p.comment("next-B");
        p.vdbe().goto(addr_eof_a);
        let pr = prior.n_select_row;
        s.n_select_row = crate::util::logest::log_est_add(s.n_select_row, pr);
    }
    let addr_eof_b;
    if o == tk::INTERSECT {
        addr_eof_b = addr_eof_a;
        let pr = prior.n_select_row;
        if s.n_select_row > pr {
            s.n_select_row = pr;
        }
    } else {
        p.noop_comment("SUBR: eof-B");
        addr_eof_b = p.vdbe().add_op2(op::GOSUB, reg_out_a, addr_out_a);
        p.comment("out-A");
        p.vdbe().add_op2(op::YIELD, reg_addr_a, label_end);
        p.comment("next-A");
        p.vdbe().goto(addr_eof_b);
    }
    let mut addr_alt_b = p.vdbe().add_op2(op::GOSUB, reg_out_a, addr_out_a);
    p.comment("out-A");
    p.vdbe().add_op2(op::YIELD, reg_addr_a, addr_eof_a);
    p.comment("next-A");
    p.vdbe().goto(label_cmpr);
    let addr_aeq_b;
    if o == tk::ALL {
        addr_aeq_b = addr_alt_b;
    } else if o == tk::INTERSECT {
        addr_aeq_b = addr_alt_b;
        addr_alt_b += 1;
    } else {
        addr_aeq_b = addr_alt_b + 1;
    }
    let mut addr_agt_b = p.current_addr();
    if o == tk::ALL || o == tk::UNION {
        p.vdbe().add_op2(op::GOSUB, reg_out_b, addr_out_b);
        p.comment("out-B");
        p.vdbe().add_op2(op::YIELD, reg_addr_b, addr_eof_b);
        p.comment("next-B");
        p.vdbe().goto(label_cmpr);
    } else {
        addr_agt_b += 1;
    }
    p.vdbe().jump_here(addr1);
    p.vdbe().add_op2(op::YIELD, reg_addr_a, addr_eof_a_no_b);
    p.comment("next-A");
    p.vdbe().add_op2(op::YIELD, reg_addr_b, addr_eof_b);
    p.comment("next-B");
    if let Some(pm) = &permute {
        p.vdbe()
            .add_op4(op::PERMUTATION, 0, 0, 0, P4::IntArray(pm[1..].to_vec()));
    }
    p.resolve_label(label_cmpr);
    let v = p.vdbe();
    v.add_op4(
        op::COMPARE,
        dest_a.i_sdst,
        dest_b.i_sdst,
        n_order_by as i32,
        P4::KeyInfo(Arc::new(key_merge)),
    );
    if permute.is_some() {
        v.change_p5(OPFLAG_PERMUTE);
    }
    v.add_op3(op::JUMP, addr_alt_b, addr_aeq_b, addr_agt_b);
    v.resolve_label(label_end);
    prior.order_by = None;
    nth_prior(s, split_d).prior = Some(prior);
    p.explain_pop();
    p.n_err != 0
}

/// `OPFLAG_PERMUTE`
const OPFLAG_PERMUTE: u16 = 0x01;

/// `minMaxQuery`: whether the aggregate `f` is a `min()` or `max()` the
/// planner can answer from an index (here only whether it hands an ORDER
/// BY to `sqlite3WhereBegin`).
fn min_max_query(p: &Parse, f: &Expr) -> (u16, Option<Box<ExprList>>) {
    let Some(l) = f.list() else { return (0, None) };
    if l.a.len() != 1 || f.has(ep::WIN_FUNC) || !p.db.opt_enabled(opt::MIN_MAX_OPT) {
        return (0, None);
    }
    let name = f.token.as_deref().unwrap_or_default();
    let (ret, sort_flags) = if crate::util::strings::str_icmp(name, b"min") == 0 {
        let a = l.a[0].expr.as_deref().expect("an argument");
        let sf = if super::exprinfo::expr_can_be_null(p.db, a) {
            crate::vdbe::record::KEYINFO_ORDER_BIGNULL
        } else {
            0
        };
        (wf::ORDERBY_MIN, sf)
    } else if crate::util::strings::str_icmp(name, b"max") == 0 {
        (wf::ORDERBY_MAX, KEYINFO_ORDER_DESC)
    } else {
        return (0, None);
    };
    let mut ob = super::expr::list_dup(l);
    ob.a[0].sort_flags = sort_flags;
    (ret, Some(ob))
}

/// `havingToWhere`: moves the HAVING terms that depend only on the GROUP
/// BY terms into the WHERE clause.
fn having_to_where(p: &mut Parse, s: &mut Select, group_by: &ExprList) {
    fn walk(p: &mut Parse, e: &mut Box<Expr>, gb: &ExprList, w: &mut Option<Box<Expr>>) {
        if e.op == tk::AND {
            if let Some(l) = e.left.as_mut() {
                walk(p, l, gb, w);
            }
            if let Some(r) = e.right.as_mut() {
                walk(p, r, gb, w);
            }
            return;
        }
        if super::agg::is_constant_or_group_by(p, e, gb)
            && !super::exprcode::always_false(e)
            && e.agg == 0
        {
            let old = std::mem::replace(e, super::expr::expr_int32(1));
            *w = super::expr::expr_and(p, w.take(), Some(old));
        }
    }
    let mut h = s.having.take();
    let mut w = s.where_.take();
    if let Some(e) = h.as_mut() {
        walk(p, e, group_by, &mut w);
    }
    s.having = h;
    s.where_ = w;
}

/// `assignAggregateRegisters`
fn assign_aggregate_registers(p: &mut Parse, ai: usize) {
    let a = &mut p.agg_infos[ai];
    a.i_first_reg = p.n_mem + 1;
    p.n_mem += (a.cols.len() + a.funcs.len()) as i32;
}

/// The argument list of an aggregate function's expression.
fn agg_args(f: &Expr) -> Option<&ExprList> {
    f.list()
}

/// The ORDER BY list of an aggregate function (`pFExpr->pLeft->x.pList`).
fn agg_order_by(f: &Expr) -> Option<&ExprList> {
    f.left.as_deref().and_then(Expr::list)
}

/// `resetAccumulator`
fn reset_accumulator(p: &mut Parse, ai: usize) {
    let n_reg = (p.agg_infos[ai].funcs.len() + p.agg_infos[ai].cols.len()) as i32;
    if n_reg == 0 || p.n_err > 0 {
        return;
    }
    let first = p.agg_infos[ai].i_first_reg;
    p.vdbe().add_op3(op::NULL, 0, first, first + n_reg - 1);
    for i in 0..p.agg_infos[ai].funcs.len() {
        let f = p.agg_infos[ai].funcs[i].clone();
        if f.i_distinct >= 0 {
            match agg_args(&f.f_expr) {
                Some(l) if l.a.len() == 1 => {
                    let k = key_info_from_expr_list(p, l, 0, 0);
                    let addr = p.vdbe().add_op4(
                        op::OPEN_EPHEMERAL,
                        f.i_distinct,
                        0,
                        0,
                        P4::KeyInfo(Arc::new(k)),
                    );
                    p.agg_infos[ai].funcs[i].i_dist_addr = addr;
                    p.explain_qp(
                        false,
                        format!("USE TEMP B-TREE FOR {}(DISTINCT)", f.func.name),
                    );
                }
                _ => {
                    p.error_msg("DISTINCT aggregates must have exactly one argument");
                    p.agg_infos[ai].funcs[i].i_distinct = -1;
                }
            }
        }
        if f.i_ob_tab >= 0 {
            let ob = agg_order_by(&f.f_expr).expect("an ORDER BY");
            let n_args = agg_args(&f.f_expr).map_or(0, |l| l.a.len());
            let mut n_extra = 0;
            if !f.b_ob_unique {
                n_extra += 1;
            }
            if f.b_ob_payload {
                n_extra += n_args;
            }
            if f.b_use_subtype {
                n_extra += n_args;
            }
            let mut k = key_info_from_expr_list(p, ob, 0, n_extra);
            if !f.b_ob_unique && p.n_err == 0 {
                k.n_key_field += 1;
            }
            p.vdbe().add_op4(
                op::OPEN_EPHEMERAL,
                f.i_ob_tab,
                (ob.a.len() + n_extra) as i32,
                0,
                P4::KeyInfo(Arc::new(k)),
            );
            p.explain_qp(
                false,
                format!("USE TEMP B-TREE FOR {}(ORDER BY)", f.func.name),
            );
        }
    }
}

/// `updateAccumulator`
fn update_accumulator(p: &mut Parse, reg_acc: i32, ai: usize, e_distinct_type: u8) {
    if p.n_err > 0 {
        return;
    }
    let mut reg_hit = 0;
    p.agg_infos[ai].direct_mode = true;
    for i in 0..p.agg_infos[ai].funcs.len() {
        let mut fe =
            std::mem::replace(&mut p.agg_infos[ai].funcs[i].f_expr, Box::new(Expr::new(0)));
        let f = p.agg_infos[ai].funcs[i].clone();
        let mut addr_next = 0;
        let n_arg;
        let reg_agg;
        let mut reg_agg_sz = 0;
        let mut reg_distinct = 0;
        if fe.has(ep::WIN_FUNC) {
            if p.agg_infos[ai].n_accumulator != 0
                && f.func.func_flags & super::codegen::funcflag::NEEDCOLL != 0
                && reg_acc != 0
            {
                if reg_hit == 0 {
                    p.n_mem += 1;
                    reg_hit = p.n_mem;
                }
                p.vdbe().add_op2(op::COPY, reg_acc, reg_hit);
            }
            addr_next = p.make_label();
            if let ExprY::Win(w) = &mut fe.y {
                if let Some(fl) = w.filter.as_deref_mut() {
                    if_false(p, fl, addr_next, JUMPIFNULL);
                }
            }
        }
        if f.i_ob_tab >= 0 {
            n_arg = agg_args(&fe).map_or(0, |l| l.a.len()) as i32;
            let n_ob = agg_order_by(&fe).expect("an ORDER BY").a.len() as i32;
            reg_agg_sz = n_ob;
            if !f.b_ob_unique {
                reg_agg_sz += 1;
            }
            if f.b_ob_payload {
                reg_agg_sz += n_arg;
            }
            if f.b_use_subtype {
                reg_agg_sz += n_arg;
            }
            reg_agg_sz += 1;
            reg_agg = p.get_temp_range(reg_agg_sz);
            reg_distinct = reg_agg;
            if let Some(ExprX::List(ob)) = fe.left.as_deref_mut().map(|x| &mut x.x) {
                expr_code_expr_list(p, ob, reg_agg, 0, ecel::DUP);
            }
            let mut jj = n_ob;
            if !f.b_ob_unique {
                p.vdbe().add_op2(op::SEQUENCE, f.i_ob_tab, reg_agg + jj);
                jj += 1;
            }
            if f.b_ob_payload {
                reg_distinct = reg_agg + jj;
                if let ExprX::List(l) = &mut fe.x {
                    expr_code_expr_list(p, l, reg_distinct, 0, ecel::DUP);
                }
                jj += n_arg;
            }
            if f.b_use_subtype {
                let reg_base = if f.b_ob_payload {
                    reg_distinct
                } else {
                    reg_agg
                };
                for kk in 0..n_arg {
                    p.vdbe()
                        .add_op2(op::GET_SUBTYPE, reg_base + kk, reg_agg + jj);
                    jj += 1;
                }
            }
        } else if let ExprX::List(l) = &mut fe.x {
            n_arg = l.a.len() as i32;
            reg_agg = p.get_temp_range(n_arg);
            reg_distinct = reg_agg;
            expr_code_expr_list(p, l, reg_agg, 0, ecel::DUP);
        } else {
            n_arg = 0;
            reg_agg = 0;
        }
        if f.i_distinct >= 0 {
            if let Some(l) = agg_args(&fe) {
                if addr_next == 0 {
                    addr_next = p.make_label();
                }
                let d = code_distinct(p, e_distinct_type, f.i_distinct, addr_next, l, reg_distinct);
                p.agg_infos[ai].funcs[i].i_distinct = d;
            }
        }
        if f.i_ob_tab >= 0 {
            let v = p.vdbe();
            v.add_op3(
                op::MAKE_RECORD,
                reg_agg,
                reg_agg_sz - 1,
                reg_agg + reg_agg_sz - 1,
            );
            v.add_op4_int(
                op::IDX_INSERT,
                f.i_ob_tab,
                reg_agg + reg_agg_sz - 1,
                reg_agg,
                reg_agg_sz - 1,
            );
            p.release_temp_range(reg_agg, reg_agg_sz);
        } else {
            if f.func.func_flags & super::codegen::funcflag::NEEDCOLL != 0 {
                let mut coll = None;
                if let Some(l) = agg_args(&fe) {
                    for it in &l.a {
                        coll =
                            super::codegen::expr_coll(p, it.expr.as_deref().expect("an argument"));
                        if coll.is_some() {
                            break;
                        }
                    }
                }
                let enc = p.db.enc;
                let coll = coll.unwrap_or_else(|| super::codegen::coll_seq(p.db, b"BINARY", enc));
                if reg_hit == 0 && p.agg_infos[ai].n_accumulator != 0 {
                    p.n_mem += 1;
                    reg_hit = p.n_mem;
                }
                p.vdbe()
                    .add_op4(op::COLL_SEQ, reg_hit, 0, 0, P4::CollSeq(coll));
            }
            let reg = p.agg_infos[ai].func_reg(i as i32);
            let v = p.vdbe();
            v.add_op3(op::AGG_STEP, 0, reg_agg, reg);
            v.append_p4(P4::FuncDef(f.func.clone()));
            v.change_p5(n_arg as u16);
            p.release_temp_range(reg_agg, n_arg);
        }
        if addr_next != 0 {
            p.resolve_label(addr_next);
        }
        p.agg_infos[ai].funcs[i].f_expr = fe;
        if p.n_err > 0 {
            return;
        }
    }
    if reg_hit == 0 && p.agg_infos[ai].n_accumulator != 0 {
        reg_hit = reg_acc;
    }
    let mut addr_hit_test = 0;
    if reg_hit != 0 {
        addr_hit_test = p.vdbe().add_op1(op::IF, reg_hit);
    }
    for i in 0..p.agg_infos[ai].n_accumulator as usize {
        let mut c = p.agg_infos[ai].cols[i].c_expr.clone();
        let reg = p.agg_infos[ai].column_reg(i as i32);
        expr_code(p, &mut c, reg);
        if p.n_err > 0 {
            return;
        }
    }
    p.agg_infos[ai].direct_mode = false;
    if addr_hit_test != 0 {
        p.vdbe().jump_here_or_pop_inst(addr_hit_test);
    }
}

/// `finalizeAggFunctions`
fn finalize_agg_functions(p: &mut Parse, ai: usize) {
    for i in 0..p.agg_infos[ai].funcs.len() {
        if p.n_err > 0 {
            return;
        }
        let f = p.agg_infos[ai].funcs[i].clone();
        let n_list = agg_args(&f.f_expr).map(|l| l.a.len() as i32);
        let reg = p.agg_infos[ai].func_reg(i as i32);
        if f.i_ob_tab >= 0 {
            let n_arg = n_list.unwrap_or(0);
            let reg_agg = p.get_temp_range(n_arg);
            let n_key = if f.b_ob_payload {
                agg_order_by(&f.f_expr).map_or(0, |l| l.a.len() as i32) + i32::from(!f.b_ob_unique)
            } else {
                0
            };
            let i_top = p.vdbe().add_op1(op::REWIND, f.i_ob_tab);
            for j in (0..n_arg).rev() {
                p.vdbe()
                    .add_op3(op::COLUMN, f.i_ob_tab, n_key + j, reg_agg + j);
            }
            if f.b_use_subtype {
                let reg_subtype = p.get_temp_reg();
                let i_base_col = n_key + n_arg + i32::from(!f.b_ob_payload && !f.b_ob_unique);
                for j in (0..n_arg).rev() {
                    let v = p.vdbe();
                    v.add_op3(op::COLUMN, f.i_ob_tab, i_base_col + j, reg_subtype);
                    v.add_op2(op::SET_SUBTYPE, reg_subtype, reg_agg + j);
                }
                p.release_temp_reg(reg_subtype);
            }
            let v = p.vdbe();
            v.add_op3(op::AGG_STEP, 0, reg_agg, reg);
            v.append_p4(P4::FuncDef(f.func.clone()));
            v.change_p5(n_arg as u16);
            v.add_op2(op::NEXT, f.i_ob_tab, i_top + 1);
            v.jump_here(i_top);
            p.release_temp_range(reg_agg, n_arg);
        }
        let v = p.vdbe();
        v.add_op2(op::AGG_FINAL, reg, n_list.unwrap_or(0));
        v.append_p4(P4::FuncDef(f.func.clone()));
    }
}

/// The aggregate branch of `sqlite3Select` (tag-select-0800): a SELECT
/// with aggregate functions, a GROUP BY clause or both.
fn code_aggregate(
    p: &mut Parse,
    s: &mut Select,
    sort: &mut SortCtx,
    order_by: &mut Option<Box<ExprList>>,
    dist: &DistinctCtx,
    dest: &mut SelectDest,
) {
    let mut group_by = s.group_by.take();
    let mut order_by_grp = false;
    if let Some(gb) = group_by.as_deref_mut() {
        if let Some(el) = s.e_list.as_deref_mut() {
            for it in &mut el.a {
                it.i_alias = 0;
            }
        }
        for it in &mut gb.a {
            it.i_alias = 0;
        }
        if s.n_select_row > 66 {
            s.n_select_row = 66;
        }
        if copy_sort_order(gb, order_by.as_deref())
            && expr_list_compare(Some(gb), order_by.as_deref(), -1) == 0
        {
            order_by_grp = true;
        }
    } else {
        s.n_select_row = 0;
    }
    let addr_end = p.make_label();
    let ai = p.agg_infos.len();
    p.agg_infos.push(super::agg::AggInfo {
        sel_id: s.sel_id,
        n_sorting_column: group_by.as_ref().map_or(0, |g| g.a.len() as u32),
        group_by: group_by.clone(),
        cursors: s
            .src
            .as_ref()
            .map_or_else(Vec::new, |x| x.a.iter().map(|it| it.i_cursor).collect()),
        ..Default::default()
    });
    super::agg::analyze_agg_list(p, ai, s.e_list.as_deref_mut());
    super::agg::analyze_agg_list(p, ai, order_by.as_deref_mut());
    if s.having.is_some() {
        if let Some(gb) = group_by.as_deref() {
            having_to_where(p, s, gb);
        }
        super::agg::analyze_aggregates(p, ai, s.having.as_deref_mut());
    }
    p.agg_infos[ai].n_accumulator = p.agg_infos[ai].cols.len() as i32;
    let (min_max_flag, min_max_ob) =
        if group_by.is_none() && s.having.is_none() && p.agg_infos[ai].funcs.len() == 1 {
            let fe = p.agg_infos[ai].funcs[0].f_expr.clone();
            min_max_query(p, &fe)
        } else {
            (0, None)
        };
    super::agg::analyze_agg_func_args(p, ai);
    if p.n_err > 0 {
        s.group_by = group_by;
        return;
    }
    let sel_id = s.sel_id;
    if let Some(gb) = group_by.as_deref_mut() {
        let n_gb = gb.a.len() as i32;
        let mut distinct_list: Option<ExprList> = None;
        {
            let f = &p.agg_infos[ai].funcs;
            if f.len() == 1 && f[0].i_distinct >= 0 {
                if let Some(a0) = agg_args(&f[0].f_expr).and_then(|l| l.a[0].expr.as_deref()) {
                    let mut l = gb.clone();
                    l.a.push(super::ast::ExprListItem {
                        expr: Some(super::expr::expr_dup(a0)),
                        ..Default::default()
                    });
                    distinct_list = Some(l);
                }
            }
        }
        let dist_flag = distinct_list.is_some();
        p.agg_infos[ai].sorting_idx = p.n_tab;
        p.n_tab += 1;
        let n_col = p.agg_infos[ai].cols.len();
        let k = Arc::new(key_info_from_expr_list(p, gb, 0, n_col));
        let sorting_idx = p.agg_infos[ai].sorting_idx;
        let n_sorting = p.agg_infos[ai].n_sorting_column as i32;
        let addr_sorting_idx = p.vdbe().add_op4(
            op::SORTER_OPEN,
            sorting_idx,
            n_sorting,
            0,
            P4::KeyInfo(k.clone()),
        );
        p.n_mem += 1;
        let i_use_flag = p.n_mem;
        p.n_mem += 1;
        let i_abort_flag = p.n_mem;
        p.n_mem += 1;
        let reg_output_row = p.n_mem;
        let addr_output_row = p.make_label();
        p.n_mem += 1;
        let reg_reset = p.n_mem;
        let addr_reset = p.make_label();
        let i_amem = p.n_mem + 1;
        p.n_mem += n_gb;
        let i_bmem = p.n_mem + 1;
        p.n_mem += n_gb;
        p.vdbe().add_op2(op::INTEGER, 0, i_abort_flag);
        p.comment("clear abort flag");
        p.vdbe().add_op3(op::NULL, 0, i_amem, i_amem + n_gb - 1);
        super::exprcode::null_register_range(p, i_amem, n_gb);
        p.vdbe().add_op2(op::GOSUB, reg_reset, addr_reset);
        let wctrl = (if dist.is_tnct == 2 {
            wf::DISTINCTBY
        } else {
            wf::GROUPBY
        }) | (if order_by_grp { wf::SORTBYGROUP } else { 0 })
            | (if dist_flag {
                wf::WANT_DISTINCT | wf::AGG_DISTINCT
            } else {
                0
            });
        let src = s.src.take().map(|b| *b).unwrap_or_default();
        // (whereIsCoveringIndex looks at the GROUP BY too.)
        s.group_by = Some(Box::new(gb.clone()));
        let r = super::where_::where_begin(
            p,
            src,
            s.where_.as_deref(),
            Some(&*gb),
            distinct_list.as_ref(),
            Some(&*s),
            order_by.as_deref(),
            wctrl,
            0,
        );
        s.group_by = None;
        let mut wi = match r {
            Ok(wi) => Some(wi),
            Err(src) => {
                s.src = Some(Box::new(src));
                s.group_by = group_by;
                return;
            }
        };
        if !p.idx_epr.is_empty() {
            super::agg::optimize_aggregate_use_of_indexed_expr(p, ai, n_gb as usize);
        }
        assign_aggregate_registers(p, ai);
        let e_dist = wi.as_ref().map_or(0, |w| w.e_distinct);
        let group_by_sort = wi.as_ref().is_some_and(|w| w.is_ordered() != n_gb);
        let mut sort_p_tab = 0;
        let mut sort_out = 0;
        if group_by_sort {
            let what = if dist.is_tnct != 0 && s.sel_flags & sf::DISTINCT == 0 {
                "DISTINCT"
            } else {
                "GROUP BY"
            };
            p.explain_qp(false, format!("USE TEMP B-TREE FOR {what}"));
            let mut n_col = n_gb;
            let mut j = n_gb;
            for c in &p.agg_infos[ai].cols {
                if c.i_sorter_column >= j {
                    n_col += 1;
                    j += 1;
                }
            }
            let reg_base = p.get_temp_range(n_col);
            expr_code_expr_list(p, gb, reg_base, 0, 0);
            let mut j = n_gb;
            p.agg_infos[ai].direct_mode = true;
            for i in 0..p.agg_infos[ai].cols.len() {
                if p.agg_infos[ai].cols[i].i_sorter_column >= j {
                    let mut c = p.agg_infos[ai].cols[i].c_expr.clone();
                    expr_code(p, &mut c, j + reg_base);
                    j += 1;
                }
            }
            p.agg_infos[ai].direct_mode = false;
            let reg_record = p.get_temp_reg();
            p.vdbe()
                .add_op3(op::MAKE_RECORD, reg_base, n_col, reg_record);
            p.vdbe().add_op2(op::SORTER_INSERT, sorting_idx, reg_record);
            p.release_temp_reg(reg_record);
            p.release_temp_range(reg_base, n_col);
            let src = super::where_::where_end(p, wi.take().expect("the loops"));
            s.src = Some(Box::new(src));
            sort_p_tab = p.n_tab;
            p.n_tab += 1;
            p.agg_infos[ai].sorting_idx_ptab = sort_p_tab;
            sort_out = p.get_temp_reg();
            p.vdbe()
                .add_op3(op::OPEN_PSEUDO, sort_p_tab, sort_out, n_col);
            p.vdbe().add_op2(op::SORTER_SORT, sorting_idx, addr_end);
            p.comment("GROUP BY sort");
            p.agg_infos[ai].use_sorting_idx = true;
        }
        if !p.idx_epr.is_empty() {
            super::agg::convert_indexed_expr_ref_to_column(p, ai);
        }
        if order_by_grp
            && p.db.opt_enabled(opt::GROUP_BY_ORDER)
            && (group_by_sort || wi.as_ref().is_some_and(|w| w.sorted))
        {
            *order_by = None;
            sort.has_order_by = false;
            p.vdbe().change_to_noop(sort.addr_sort_index);
        }
        let addr_top_of_loop = p.current_addr();
        if group_by_sort {
            p.vdbe()
                .add_op3(op::SORTER_DATA, sorting_idx, sort_out, sort_p_tab);
        }
        for j in 0..gb.a.len() {
            let i_order_by_col = usize::from(gb.a[j].i_order_by_col);
            if group_by_sort {
                p.vdbe()
                    .add_op3(op::COLUMN, sort_p_tab, j as i32, i_bmem + j as i32);
            } else {
                p.agg_infos[ai].direct_mode = true;
                expr_code(
                    p,
                    gb.a[j].expr.as_deref_mut().expect("a term"),
                    i_bmem + j as i32,
                );
            }
            if i_order_by_col > 0 {
                let x = s
                    .e_list
                    .as_deref_mut()
                    .and_then(|l| l.a[i_order_by_col - 1].expr.as_deref_mut())
                    .expect("a result column");
                let mut path_x: &mut Expr = x;
                loop {
                    let base_op = super::expr::skip_collate_and_likely(path_x).op;
                    if base_op == tk::IF_NULL_ROW {
                        let b = super::resolve::skip_collate_and_likely_mut(path_x);
                        path_x = b.left.as_deref_mut().expect("an operand");
                        continue;
                    }
                    break;
                }
                let base = super::expr::skip_collate_and_likely(path_x).op;
                if base != tk::AGG_COLUMN && base != tk::REGISTER {
                    super::exprcode::expr_to_register(path_x, i_amem + j as i32);
                }
            }
        }
        p.vdbe()
            .add_op4(op::COMPARE, i_amem, i_bmem, n_gb, P4::KeyInfo(k));
        let addr1 = p.current_addr();
        p.vdbe().add_op3(op::JUMP, addr1 + 1, 0, addr1 + 1);
        p.vdbe().add_op2(op::GOSUB, reg_output_row, addr_output_row);
        p.comment(format!("output one row of {sel_id}"));
        expr_code_move(p, i_bmem, i_amem, n_gb);
        p.vdbe().add_op2(op::IF_POS, i_abort_flag, addr_end);
        p.comment("check abort flag");
        p.vdbe().add_op2(op::GOSUB, reg_reset, addr_reset);
        p.comment(format!("reset accumulator {sel_id}"));
        p.vdbe().jump_here(addr1);
        update_accumulator(p, i_use_flag, ai, e_dist);
        p.vdbe().add_op2(op::INTEGER, 1, i_use_flag);
        p.comment(format!("indicate data in accumulator {sel_id}"));
        if group_by_sort {
            p.vdbe()
                .add_op2(op::SORTER_NEXT, sorting_idx, addr_top_of_loop);
        } else {
            let src = super::where_::where_end(p, wi.take().expect("the loops"));
            s.src = Some(Box::new(src));
            p.vdbe().change_to_noop(addr_sorting_idx);
        }
        p.vdbe().add_op2(op::GOSUB, reg_output_row, addr_output_row);
        p.comment(format!("output final row of {sel_id}"));
        p.vdbe().add_op2(op::GOTO, 0, addr_end);
        let addr_set_abort = p.current_addr();
        p.vdbe().add_op2(op::INTEGER, 1, i_abort_flag);
        p.comment("set abort flag");
        p.vdbe().add_op1(op::RETURN, reg_output_row);
        p.resolve_label(addr_output_row);
        let addr_out = p.current_addr();
        p.vdbe().add_op2(op::IF_POS, i_use_flag, addr_out + 2);
        p.comment(format!("Groupby result generator entry point {sel_id}"));
        p.vdbe().add_op1(op::RETURN, reg_output_row);
        finalize_agg_functions(p, ai);
        if let Some(h) = s.having.as_deref_mut() {
            if_false(p, h, addr_out + 1, JUMPIFNULL);
        }
        let mut ob = order_by.take();
        let has_ob = ob.is_some();
        select_inner_loop(
            p,
            s,
            if has_ob { Some(sort) } else { None },
            ob.as_deref_mut(),
            Some(dist),
            dest,
            addr_out + 1,
            addr_set_abort,
        );
        *order_by = ob;
        p.vdbe().add_op1(op::RETURN, reg_output_row);
        p.comment(format!("end groupby result generator {sel_id}"));
        p.resolve_label(addr_reset);
        reset_accumulator(p, ai);
        p.vdbe().add_op2(op::INTEGER, 0, i_use_flag);
        p.comment(format!("indicate accumulator {sel_id} empty"));
        p.vdbe().add_op1(op::RETURN, reg_reset);
        if dist_flag && e_dist != distinct::NOOP {
            let f = &p.agg_infos[ai].funcs[0];
            let (d, a) = (f.i_distinct, f.i_dist_addr);
            fix_distinct_open_eph(p, e_dist, d, a);
        }
    } else if let Some((i_db, tab, best)) = is_simple_count(p, s, ai) {
        let i_csr = p.n_tab;
        p.n_tab += 1;
        p.code_verify_schema(i_db);
        p.table_lock(i_db, tab.tnum, false, &tab.name);
        let (i_root, key) = match &best {
            Some(ix) => (ix.tnum, p.key_info_of_index(ix)),
            None => (tab.tnum, None),
        };
        p.vdbe()
            .add_op4_int(op::OPEN_READ, i_csr, i_root as i32, i_db as i32, 1);
        if let Some(k) = key {
            p.vdbe().change_p4(-1, P4::KeyInfo(Arc::new(k)));
        }
        assign_aggregate_registers(p, ai);
        let r = p.agg_infos[ai].func_reg(0);
        p.vdbe().add_op2(op::COUNT, i_csr, r);
        p.vdbe().add_op1(op::CLOSE, i_csr);
        if p.vdbe().explain == 2 {
            let cover = best
                .as_ref()
                .filter(|ix| tab.has_rowid() || !ix.is_primary_key());
            match cover {
                Some(ix) => p.explain_qp(
                    false,
                    format!(
                        "SCAN {} USING COVERING INDEX {}",
                        crate::util::bstr::bstr(&tab.name),
                        crate::util::bstr::bstr(&ix.name)
                    ),
                ),
                None => p.explain_qp(
                    false,
                    format!("SCAN {}", crate::util::bstr::bstr(&tab.name)),
                ),
            };
        }
        *order_by = None;
        if let Some(h) = s.having.as_deref_mut() {
            if_false(p, h, addr_end, JUMPIFNULL);
        }
        select_inner_loop(p, s, None, None, None, dest, addr_end, addr_end);
    } else {
        let mut reg_acc = 0;
        let mut distinct_list: Option<ExprList> = None;
        if p.agg_infos[ai].n_accumulator != 0 {
            let mut i = 0;
            let funcs = &p.agg_infos[ai].funcs;
            while i < funcs.len() {
                if !funcs[i].f_expr.has(ep::WIN_FUNC)
                    && funcs[i].func.func_flags & super::codegen::funcflag::NEEDCOLL != 0
                {
                    break;
                }
                i += 1;
            }
            if i == funcs.len() {
                p.n_mem += 1;
                reg_acc = p.n_mem;
                p.vdbe().add_op2(op::INTEGER, 0, reg_acc);
            }
        } else if p.agg_infos[ai].funcs.len() == 1 && p.agg_infos[ai].funcs[0].i_distinct >= 0 {
            distinct_list = agg_args(&p.agg_infos[ai].funcs[0].f_expr).cloned();
        }
        let dist_flag = if distinct_list.is_some() {
            wf::WANT_DISTINCT | wf::AGG_DISTINCT
        } else {
            0
        };
        assign_aggregate_registers(p, ai);
        reset_accumulator(p, ai);
        let src = s.src.take().map(|b| *b).unwrap_or_default();
        let r = super::where_::where_begin(
            p,
            src,
            s.where_.as_deref(),
            min_max_ob.as_deref(),
            distinct_list.as_ref(),
            Some(&*s),
            order_by.as_deref(),
            min_max_flag | dist_flag,
            0,
        );
        let wi = match r {
            Ok(wi) => wi,
            Err(src) => {
                s.src = Some(Box::new(src));
                s.group_by = group_by;
                return;
            }
        };
        let e_dist = wi.e_distinct;
        update_accumulator(p, reg_acc, ai, e_dist);
        if e_dist != distinct::NOOP {
            if let Some(f) = p.agg_infos[ai].funcs.first() {
                let (d, a) = (f.i_distinct, f.i_dist_addr);
                fix_distinct_open_eph(p, e_dist, d, a);
            }
        }
        if reg_acc != 0 {
            p.vdbe().add_op2(op::INTEGER, 1, reg_acc);
        }
        if min_max_flag != 0 {
            wi.min_max_opt_early_out(p);
        }
        let src = super::where_::where_end(p, wi);
        s.src = Some(Box::new(src));
        finalize_agg_functions(p, ai);
        *order_by = None;
        if let Some(h) = s.having.as_deref_mut() {
            if_false(p, h, addr_end, JUMPIFNULL);
        }
        select_inner_loop(p, s, None, None, None, dest, addr_end, addr_end);
    }
    p.resolve_label(addr_end);
    s.group_by = group_by;
}

/// `isSimpleCount`: for `SELECT count(*) FROM tab`, the table's database,
/// the table, and the narrowest index to count.
fn is_simple_count(
    p: &Parse,
    s: &Select,
    ai: usize,
) -> Option<(usize, super::schema::Table, Option<super::schema::Index>)> {
    let info = &p.agg_infos[ai];
    let src = s.src.as_deref()?;
    if s.where_.is_some()
        || s.e_list.as_ref().map_or(0, |l| l.a.len()) != 1
        || src.a.len() != 1
        || src.a[0].fg.is_subquery
        || info.funcs.len() != 1
        || s.having.is_some()
    {
        return None;
    }
    let it = &src.a[0];
    let Some(super::ast::TabRef::Schema { i_db, .. }) = &it.tab else {
        return None;
    };
    let tab = super::exprinfo::with_tab(p.db, it.tab.as_ref()?, super::schema::Table::clone)?;
    if !tab.is_ordinary() {
        return None;
    }
    let e = s.e_list.as_ref()?.a[0].expr.as_deref()?;
    if e.op != tk::AGG_FUNCTION || usize::from(e.agg) != ai + 1 {
        return None;
    }
    if info.funcs[0].func.func_flags & super::codegen::funcflag::COUNT == 0 {
        return None;
    }
    if e.has(ep::DISTINCT | ep::WIN_FUNC) {
        return None;
    }
    let mut best: Option<super::schema::Index> = None;
    if !tab.has_rowid() {
        best = tab.primary_key_index().map(|i| tab.indexes[i].clone());
    }
    if !it.fg.not_indexed {
        for ix in &tab.indexes {
            if !ix.b_unordered
                && ix.sz_idx_row < tab.sz_tab_row
                && ix.part_idx_where.is_none()
                && best.as_ref().map_or(true, |b| ix.sz_idx_row < b.sz_idx_row)
            {
                best = Some(ix.clone());
            }
        }
    }
    Some((*i_db, tab, best))
}

/// One constant `propagateConstants` found: the column (and where it is
/// in the WHERE clause) and its value.
struct WhereConstItem {
    i_table: i32,
    i_column: i16,
    path: Vec<super::whereint::Step>,
    value: Box<Expr>,
    aff_blob: bool,
}

/// `WhereConst`
struct WhereConst {
    items: Vec<WhereConstItem>,
    exclude_on: u32,
    has_aff_blob: bool,
    n_chng: usize,
}

/// `constInsert`
fn const_insert(
    p: &mut Parse,
    x: &mut WhereConst,
    col: &Expr,
    path: Vec<super::whereint::Step>,
    value: &Expr,
    e: &Expr,
) {
    if col.has(ep::FIXED_COL) {
        return;
    }
    if super::exprinfo::expr_affinity(p.db, value) != 0 {
        return;
    }
    if !super::exprcode::expr_compare_coll(p, e).map_or(true, |c| c.is_binary) {
        return;
    }
    if super::exprcode::can_return_subtype(p, value) {
        return;
    }
    if x.items
        .iter()
        .any(|i| i.i_table == col.i_table && i.i_column == col.i_column)
    {
        return;
    }
    let aff_blob = super::exprinfo::expr_affinity(p.db, col) <= crate::vdbe::mem::aff::BLOB;
    if aff_blob {
        x.has_aff_blob = true;
    }
    x.items.push(WhereConstItem {
        i_table: col.i_table,
        i_column: col.i_column,
        path,
        value: Box::new(value.clone()),
        aff_blob,
    });
}

/// `findConstInWhere`
fn find_const_in_where(
    p: &mut Parse,
    x: &mut WhereConst,
    e: &Expr,
    path: &mut Vec<super::whereint::Step>,
) {
    use super::whereint::Step;
    if e.has(x.exclude_on) {
        return;
    }
    if e.op == tk::AND {
        path.push(Step::Right);
        find_const_in_where(p, x, e.right.as_deref().expect("an operand"), path);
        path.pop();
        path.push(Step::Left);
        find_const_in_where(p, x, e.left.as_deref().expect("an operand"), path);
        path.pop();
        return;
    }
    if e.op != tk::EQ {
        return;
    }
    let r = e.right.as_deref().expect("an operand");
    let l = e.left.as_deref().expect("an operand");
    if r.op == tk::COLUMN && super::expr::is_constant(Some(&*p), &mut l.clone()) {
        let mut q = path.clone();
        q.push(Step::Right);
        const_insert(p, x, r, q, l, e);
    }
    if l.op == tk::COLUMN && super::expr::is_constant(Some(&*p), &mut r.clone()) {
        let mut q = path.clone();
        q.push(Step::Left);
        const_insert(p, x, l, q, r, e);
    }
}

/// `propagateConstantExprRewriteOne`: whether to walk the children.
fn rewrite_one(
    p: &Parse,
    x: &mut WhereConst,
    e: &mut Expr,
    path: Option<&[super::whereint::Step]>,
    ignore_aff_blob: bool,
) -> bool {
    if e.op != tk::COLUMN {
        return true;
    }
    if e.has(ep::FIXED_COL | x.exclude_on) {
        return true;
    }
    for it in &x.items {
        if path.is_some_and(|q| q == it.path.as_slice()) {
            continue;
        }
        if it.i_table != e.i_table || it.i_column != e.i_column {
            continue;
        }
        if ignore_aff_blob && it.aff_blob {
            break;
        }
        x.n_chng += 1;
        e.flags &= !ep::LEAF;
        e.flags |= ep::FIXED_COL;
        e.left = Some(super::expr::expr_dup(&it.value));
        break;
    }
    let _ = p;
    false
}

/// The walk of `propagateConstantExprRewrite` (`path` is `None` inside a
/// subquery).
fn rewrite_walk(
    p: &Parse,
    x: &mut WhereConst,
    e: &mut Expr,
    path: Option<&mut Vec<super::whereint::Step>>,
) {
    use super::whereint::Step;
    let mut path = path;
    if x.has_aff_blob && ((e.op >= tk::EQ && e.op <= tk::GE) || e.op == tk::IS) {
        let lp = path.as_ref().map(|q| {
            let mut v = q.to_vec();
            v.push(Step::Left);
            v
        });
        rewrite_one(
            p,
            x,
            e.left.as_deref_mut().expect("an operand"),
            lp.as_deref(),
            false,
        );
        if super::exprinfo::expr_affinity(p.db, e.left.as_deref().expect("an operand"))
            != crate::vdbe::mem::aff::TEXT
        {
            let rp = path.as_ref().map(|q| {
                let mut v = q.to_vec();
                v.push(Step::Right);
                v
            });
            rewrite_one(
                p,
                x,
                e.right.as_deref_mut().expect("an operand"),
                rp.as_deref(),
                false,
            );
        }
    }
    let ignore = x.has_aff_blob;
    if !rewrite_one(p, x, e, path.as_deref().map(|v| v.as_slice()), ignore) {
        return;
    }
    if e.has(ep::TOKEN_ONLY | ep::LEAF) {
        return;
    }
    if let Some(l) = e.left.as_deref_mut() {
        if let Some(q) = path.as_deref_mut() {
            q.push(Step::Left);
            rewrite_walk(p, x, l, Some(q));
            q.pop();
        } else {
            rewrite_walk(p, x, l, None);
        }
    }
    if let Some(r) = e.right.as_deref_mut() {
        if let Some(q) = path.as_deref_mut() {
            q.push(Step::Right);
            rewrite_walk(p, x, r, Some(q));
            q.pop();
        } else {
            rewrite_walk(p, x, r, None);
        }
    } else {
        match &mut e.x {
            ExprX::List(l) => {
                for (i, it) in l.a.iter_mut().enumerate() {
                    if let Some(c) = it.expr.as_deref_mut() {
                        if let Some(q) = path.as_deref_mut() {
                            q.push(Step::List(i as u16));
                            rewrite_walk(p, x, c, Some(q));
                            q.pop();
                        } else {
                            rewrite_walk(p, x, c, None);
                        }
                    }
                }
            }
            ExprX::Select(s) => rewrite_select(p, x, s),
            ExprX::None => {}
        }
    }
}

/// The subquery part of the rewrite walk (`sqlite3SelectWalkNoop`).
fn rewrite_select(p: &Parse, x: &mut WhereConst, s: &mut Select) {
    let mut cur = Some(s);
    while let Some(s) = cur {
        for l in [
            s.e_list.as_deref_mut(),
            s.group_by.as_deref_mut(),
            s.order_by.as_deref_mut(),
        ]
        .into_iter()
        .flatten()
        {
            for it in &mut l.a {
                if let Some(c) = it.expr.as_deref_mut() {
                    rewrite_walk(p, x, c, None);
                }
            }
        }
        for e in [
            s.where_.as_deref_mut(),
            s.having.as_deref_mut(),
            s.limit.as_deref_mut(),
        ]
        .into_iter()
        .flatten()
        {
            rewrite_walk(p, x, e, None);
        }
        if let Some(src) = s.src.as_deref_mut() {
            for it in &mut src.a {
                if let super::ast::SrcU4::Subq(q) = &mut it.u4 {
                    rewrite_select(p, x, &mut q.select);
                }
                if let super::ast::OnOrUsing::On(on) = &mut it.u3 {
                    rewrite_walk(p, x, on, None);
                }
                if let super::ast::SrcU1::FuncArg(Some(a)) = &mut it.u1 {
                    for it in &mut a.a {
                        if let Some(c) = it.expr.as_deref_mut() {
                            rewrite_walk(p, x, c, None);
                        }
                    }
                }
            }
        }
        cur = s.prior.as_deref_mut();
    }
}

/// `propagateConstants`
fn propagate_constants(p: &mut Parse, s: &mut Select) -> usize {
    let mut n_chng = 0;
    loop {
        let exclude_on = if s
            .src
            .as_ref()
            .is_some_and(|x| !x.a.is_empty() && x.a[0].fg.jointype & super::ast::jt::LTORJ != 0)
        {
            ep::INNER_ON | ep::OUTER_ON
        } else {
            ep::OUTER_ON
        };
        let mut x = WhereConst {
            items: Vec::new(),
            exclude_on,
            has_aff_blob: false,
            n_chng: 0,
        };
        let Some(w) = s.where_.take() else { break };
        find_const_in_where(p, &mut x, &w, &mut Vec::new());
        let mut w = w;
        if !x.items.is_empty() {
            rewrite_walk(p, &mut x, &mut w, Some(&mut Vec::new()));
            n_chng += x.n_chng;
        }
        s.where_ = Some(w);
        if x.n_chng == 0 {
            break;
        }
    }
    n_chng
}

/// `unsetJoinExpr`
fn unset_join_expr(e: Option<&mut Expr>, i_table: i32, nullable: bool) {
    let mut cur = e;
    while let Some(p) = cur {
        if i_table < 0 || (p.has(ep::OUTER_ON) && p.w == i_table) {
            p.flags &= !(ep::OUTER_ON | ep::INNER_ON);
            if i_table >= 0 {
                p.flags |= ep::INNER_ON;
            }
        }
        if p.op == tk::COLUMN && p.i_table == i_table && !nullable {
            p.flags &= !ep::CAN_BE_NULL;
        }
        if p.op == tk::FUNCTION {
            if let ExprX::List(l) = &mut p.x {
                for it in &mut l.a {
                    unset_join_expr(it.expr.as_deref_mut(), i_table, nullable);
                }
            }
        }
        unset_join_expr(p.left.as_deref_mut(), i_table, nullable);
        cur = p.right.as_deref_mut();
    }
}

/// tag-select-0220, the outer-join strength reduction, for the `i`-th
/// FROM term: a LEFT JOIN whose right table the WHERE clause needs to be
/// non-NULL is an inner join.
fn simplify_join_at(p: &mut Parse, s: &mut Select, i: usize) {
    use super::ast::jt;
    let n = s.src.as_ref().map_or(0, |x| x.a.len());
    {
        let (jointype, i_cursor) = {
            let it = &s.src.as_ref().expect("a FROM clause").a[i];
            (it.fg.jointype, it.i_cursor)
        };
        if jointype & (jt::LEFT | jt::LTORJ) != 0
            && super::exprinfo::implies_non_null_row(
                p.db,
                s.where_.as_deref(),
                i_cursor,
                jointype & jt::LTORJ != 0,
            )
            && p.db.opt_enabled(opt::SIMPLIFY_JOIN)
        {
            if jointype & jt::LEFT != 0 {
                let it = &mut s.src.as_mut().expect("a FROM clause").a[i];
                if jointype & jt::RIGHT != 0 {
                    it.fg.jointype &= !jt::LEFT;
                } else {
                    it.fg.jointype &= !(jt::LEFT | jt::OUTER);
                    unset_join_expr(s.where_.as_deref_mut(), i_cursor, false);
                }
            }
            if jointype & jt::LTORJ != 0 {
                let src = s.src.as_mut().expect("a FROM clause");
                for j in i + 1..n {
                    let jt2 = src.a[j].fg.jointype;
                    if jt2 & jt::RIGHT != 0 {
                        if jt2 & jt::LEFT != 0 {
                            src.a[j].fg.jointype &= !jt::RIGHT;
                        } else {
                            src.a[j].fg.jointype &= !(jt::RIGHT | jt::OUTER);
                            let c = src.a[j].i_cursor;
                            unset_join_expr(s.where_.as_deref_mut(), c, true);
                        }
                    }
                }
                let src = s.src.as_mut().expect("a FROM clause");
                for j in (0..n).rev() {
                    src.a[j].fg.jointype &= !jt::LTORJ;
                    if src.a[j].fg.jointype & jt::RIGHT != 0 {
                        break;
                    }
                }
            }
        }
    }
}

/// `sqlite3ExprColUsed`
pub fn expr_col_used(p: &Parse, e: &Expr) -> u64 {
    let n = i32::from(e.i_column);
    let gen = super::exprinfo::expr_tab(e)
        .and_then(|t| {
            super::exprinfo::with_tab(p.db, t, |tb| {
                (tb.tab_flags & super::schema::tf::HAS_GENERATED != 0
                    && tb
                        .cols
                        .get(n as usize)
                        .is_some_and(|c| c.col_flags & super::schema::colflag::GENERATED != 0))
                .then_some(tb.cols.len())
            })
        })
        .flatten();
    match gen {
        Some(nc) if nc >= 64 => u64::MAX,
        Some(nc) => (1u64 << nc) - 1,
        None => 1u64 << n.min(63),
    }
}

/// `renumberCursorsCb`
struct RenumberCursors<'m> {
    map: &'m [i32],
}

impl RenumberCursors<'_> {
    /// `renumberCursorDoMapping`
    fn map(&self, c: &mut i32) {
        let i = *c;
        if i < self.map[0] && self.map[(i + 1) as usize] > 0 {
            *c = self.map[(i + 1) as usize];
        }
    }
}

impl super::walker::Walker for RenumberCursors<'_> {
    fn expr(&mut self, e: &mut Expr) -> super::walker::Wrc {
        if e.op == tk::COLUMN || e.op == tk::IF_NULL_ROW {
            let mut c = e.i_table;
            self.map(&mut c);
            e.i_table = c;
        }
        if e.has(ep::OUTER_ON | ep::INNER_ON) {
            let mut c = e.w;
            self.map(&mut c);
            e.w = c;
        }
        super::walker::Wrc::Continue
    }

    fn select(&mut self, _s: &mut Select) -> Option<super::walker::Wrc> {
        Some(super::walker::Wrc::Continue)
    }
}

/// `srclistRenumberCursors`
fn srclist_renumber_cursors(
    p: &mut Parse,
    map: &mut [i32],
    src: Option<&mut super::ast::SrcList>,
    i_except: i32,
) {
    let Some(src) = src else { return };
    for (i, it) in src.a.iter_mut().enumerate() {
        if i as i32 == i_except {
            continue;
        }
        let k = (it.i_cursor + 1) as usize;
        if !it.fg.is_recursive || map[k] == 0 {
            map[k] = p.n_tab;
            p.n_tab += 1;
        }
        it.i_cursor = map[k];
        if let super::ast::SrcU4::Subq(q) = &mut it.u4 {
            let mut cur = Some(&mut *q.select);
            while let Some(s) = cur {
                srclist_renumber_cursors(p, map, s.src.as_deref_mut(), -1);
                cur = s.prior.as_deref_mut();
            }
        }
    }
}

/// `renumberCursors`
pub fn renumber_cursors(p: &mut Parse, s: &mut Select, i_except: i32, map: &mut [i32]) {
    srclist_renumber_cursors(p, map, s.src.as_deref_mut(), i_except);
    let mut w = RenumberCursors { map };
    super::walker::walk_select(&mut w, Some(s));
}

/// `recomputeColumnsUsed`
pub fn recompute_columns_used(p: &Parse, s: &mut Select, i_item: usize) {
    struct W<'r, 'a> {
        p: &'r Parse<'a>,
        cur: i32,
        used: u64,
    }
    impl super::walker::Walker for W<'_, '_> {
        fn expr(&mut self, e: &mut Expr) -> super::walker::Wrc {
            if e.op == tk::COLUMN && e.i_table == self.cur && e.i_column >= 0 {
                self.used |= expr_col_used(self.p, e);
            }
            super::walker::Wrc::Continue
        }
        fn select(&mut self, _s: &mut Select) -> Option<super::walker::Wrc> {
            Some(super::walker::Wrc::Continue)
        }
    }
    let cur = s.src.as_ref().expect("a FROM clause").a[i_item].i_cursor;
    let mut w = W { p, cur, used: 0 };
    super::walker::walk_select(&mut w, Some(s));
    s.src.as_mut().expect("a FROM clause").a[i_item].col_used = w.used;
}

/// `existsToJoin`: `EXISTS (SELECT ... FROM t WHERE x)` in the WHERE
/// clause made into a join with `t` (marked `fromExists`).
fn exists_to_join(
    p: &mut Parse,
    s: &mut Select,
    path: &mut Vec<super::whereint::Step>,
    n_conv: &mut usize,
) {
    use super::whereint::{node_at_mut, Step};
    let full = |path: &[Step], n: usize| {
        let mut v = vec![Step::Left; n];
        v.extend_from_slice(path);
        v
    };
    let ok = {
        let Some(w) = s.where_.as_deref_mut() else {
            return;
        };
        let e = node_at_mut(w, &full(path, *n_conv));
        p.n_err == 0
            && !e.has(ep::OUTER_ON | ep::INNER_ON)
            && s.src.as_ref().is_some_and(|x| x.a.len() < 64)
            && s.limit.as_deref().map_or(true, |l| l.right.is_none())
    };
    if !ok {
        return;
    }
    let op = node_at_mut(
        s.where_.as_deref_mut().expect("a WHERE clause"),
        &full(path, *n_conv),
    )
    .op;
    if op == tk::AND {
        path.push(Step::Left);
        exists_to_join(p, s, path, n_conv);
        path.pop();
        path.push(Step::Right);
        exists_to_join(p, s, path, n_conv);
        path.pop();
    } else if op == tk::EXISTS {
        let at = full(path, *n_conv);
        let e = node_at_mut(s.where_.as_deref_mut().expect("a WHERE clause"), &at);
        let transformable = e.select().is_some_and(|sub| {
            sub.src.as_ref().is_some_and(|x| x.a.len() == 1)
                && sub.sel_flags & sf::AGGREGATE == 0
                && !sub.src.as_ref().is_some_and(|x| x.a[0].fg.is_subquery)
                && sub.limit.is_none()
                && sub.prior.is_none()
        });
        if !transformable {
            return;
        }
        let ExprX::Select(mut sub) = std::mem::take(&mut e.x) else {
            unreachable!()
        };
        let mut map = vec![0i32; (p.n_tab + 2) as usize];
        map[0] = p.n_tab + 1;
        renumber_cursors(p, &mut sub, -1, &mut map);
        let e = node_at_mut(s.where_.as_deref_mut().expect("a WHERE clause"), &at);
        *e = Expr::new(tk::INTEGER);
        e.i_value = 1;
        e.flags |= ep::INT_VALUE;
        let mut sub_src = sub.src.take().expect("a FROM clause");
        sub_src.a[0].fg.from_exists = true;
        let src = s.src.get_or_insert_with(Default::default);
        let ltorj = sub_src.a[0].fg.jointype & super::ast::jt::LTORJ;
        src.a.append(&mut sub_src.a);
        src.a[0].fg.jointype |= ltorj;
        if let Some(sw) = sub.where_.take() {
            let w = s.where_.take();
            s.where_ = Some(super::expr::p_expr(p, tk::AND, w, Some(sw)));
            *n_conv += 1;
        }
        let n = s.src.as_ref().expect("a FROM clause").a.len();
        recompute_columns_used(p, s, n - 1);
    }
}

/// tag-select-0200: the checks and optimizations of `sqlite3Select` on
/// each subquery in FROM (the query flattener comes here).  True on
/// error.
fn subquery_prep(p: &mut Parse, s: &mut Select, _dest: &SelectDest) -> bool {
    if s.prior.is_some() {
        return false;
    }
    let mut i = 0;
    while s.prior.is_none() && i < s.src.as_ref().map_or(0, |x| x.a.len()) {
        simplify_join_at(p, s, i);
        let outer_ob = s.order_by.is_some();
        let outer_flags = s.sel_flags;
        let src = s.src.as_deref_mut().expect("a FROM clause");
        let n_src = src.a.len();
        let it = &mut src.a[i];
        let n_col = it
            .tab
            .as_ref()
            .and_then(|t| super::exprinfo::with_tab(p.db, t, |t| t.cols.len()))
            .unwrap_or(0);
        let is_m10d_yes = it.fg.is_cte
            && it
                .cte_use
                .as_ref()
                .is_some_and(|c| c.lock().e_m10d == m10d::YES);
        let tab_name = it
            .tab
            .as_ref()
            .and_then(|t| super::exprinfo::with_tab(p.db, t, |t| t.name.clone()))
            .unwrap_or_default();
        let SrcU4::Subq(q) = &mut it.u4 else {
            i += 1;
            continue;
        };
        let sub = &mut q.select;
        let n_expr = sub.e_list.as_ref().map_or(0, |l| l.a.len());
        if n_col != n_expr {
            p.error_msg(format!(
                "expected {n_col} columns for '{}' but got {n_expr}",
                crate::util::bstr::bstr(&tab_name)
            ));
            return true;
        }
        if is_m10d_yes || sub.sel_flags & sf::AGGREGATE != 0 {
            i += 1;
            continue;
        }
        if sub.order_by.is_some()
            && (outer_ob || n_src > 1)
            && sub.limit.is_none()
            && sub.sel_flags & (sf::ORDER_BY_REQD | sf::RECURSIVE) == 0
            && outer_flags & sf::ORDER_BY_REQD == 0
            && p.db.opt_enabled(opt::OMIT_ORDER_BY)
        {
            sub.order_by = None;
        }
        if sub.order_by.is_some()
            && i == 0
            && outer_flags & sf::COMPLEX_RESULT != 0
            && (n_src == 1 || src.a[1].fg.jointype & (jt::OUTER | jt::CROSS) != 0)
        {
            i += 1;
            continue;
        }
        let is_agg = outer_flags & sf::AGGREGATE != 0;
        if flatten_subquery(p, s, i, is_agg) {
            if p.n_err > 0 {
                return true;
            }
            i = 0;
            continue;
        }
        i += 1;
    }
    false
}

/// `compoundHasDifferentAffinities`
fn compound_has_different_affinities(p: &Parse, s: &Select) -> bool {
    let l = s.e_list.as_deref().expect("a result set");
    for (ii, it) in l.a.iter().enumerate() {
        let aff = super::exprinfo::expr_affinity(p.db, it.expr.as_deref().expect("a column"));
        let mut x = s.prior.as_deref();
        while let Some(y) = x {
            let e = y.e_list.as_deref().expect("a result set").a[ii]
                .expr
                .as_deref()
                .expect("a column");
            if super::exprinfo::expr_affinity(p.db, e) != aff {
                return true;
            }
            x = y.prior.as_deref();
        }
    }
    false
}

/// `SubstContext`
struct Subst<'l> {
    i_table: i32,
    i_new_table: i32,
    is_outer_join: bool,
    n_sel_depth: u8,
    e_list: &'l ExprList,
    c_list: &'l ExprList,
}

/// `substExpr`
fn subst_expr(p: &mut Parse, x: &mut Subst, e: &mut Option<Box<Expr>>) {
    let Some(ex) = e.as_deref_mut() else { return };
    if ex.has(ep::OUTER_ON | ep::INNER_ON) && ex.w == x.i_table {
        ex.w = x.i_new_table;
    }
    if ex.op == tk::COLUMN && ex.i_table == x.i_table && !ex.has(ep::FIXED_COL) {
        let i_column = ex.i_column as usize;
        let copy = x.e_list.a[i_column].expr.as_deref().expect("a column");
        if super::exprcode::is_vector(copy) {
            super::exprcode::vector_error_msg(p, copy);
            return;
        }
        let mut new = if x.is_outer_join && (copy.op != tk::COLUMN || copy.i_table != x.i_new_table)
        {
            let mut inr = Expr::new(tk::IF_NULL_ROW);
            inr.left = Some(super::expr::expr_dup(copy));
            inr.i_table = x.i_new_table;
            inr.i_column = -99;
            inr.flags = ep::IF_NULL_ROW;
            Box::new(inr)
        } else {
            super::expr::expr_dup(copy)
        };
        if x.is_outer_join {
            new.flags |= ep::CAN_BE_NULL;
        }
        if new.op == tk::TRUEFALSE {
            new.i_value = i32::from(super::expr::truth_value(&new));
            new.op = tk::INTEGER;
            new.flags |= ep::INT_VALUE;
        }
        let nat = super::codegen::expr_coll(p, &new);
        let coll =
            super::codegen::expr_coll(p, x.c_list.a[i_column].expr.as_deref().expect("a column"));
        let same = match (&nat, &coll) {
            (None, None) => true,
            (Some(a), Some(b)) => Arc::ptr_eq(a, b) || a.name.eq_ignore_ascii_case(&b.name),
            _ => false,
        };
        if !same || (new.op != tk::COLUMN && new.op != tk::COLLATE) {
            let name = coll
                .as_ref()
                .map_or_else(|| b"BINARY".to_vec(), |c| c.name.as_bytes().to_vec());
            new = super::resolve::add_collate_string(p, new, &name);
        }
        new.flags &= !ep::COLLATE;
        if ex.has(ep::OUTER_ON | ep::INNER_ON) {
            let (w, fl) = (ex.w, ex.flags & (ep::OUTER_ON | ep::INNER_ON));
            super::select_prep::set_join_expr(Some(&mut new), w, fl);
        }
        *e = Some(new);
        return;
    }
    if ex.op == tk::IF_NULL_ROW && ex.i_table == x.i_table {
        ex.i_table = x.i_new_table;
    }
    if ex.op == tk::AGG_FUNCTION && ex.op2 >= x.n_sel_depth {
        ex.op2 -= 1;
    }
    subst_expr(p, x, &mut ex.left);
    subst_expr(p, x, &mut ex.right);
    match &mut ex.x {
        ExprX::Select(sub) => subst_select(p, x, sub, true),
        ExprX::List(l) => subst_expr_list(p, x, Some(l)),
        ExprX::None => {}
    }
    if ex.has(ep::WIN_FUNC) {
        if let ExprY::Win(w) = &mut ex.y {
            subst_expr(p, x, &mut w.filter);
            subst_expr_list(p, x, w.partition.as_deref_mut());
            subst_expr_list(p, x, w.order_by.as_deref_mut());
        }
    }
}

/// `substExprList`
fn subst_expr_list(p: &mut Parse, x: &mut Subst, l: Option<&mut ExprList>) {
    let Some(l) = l else { return };
    for it in &mut l.a {
        subst_expr(p, x, &mut it.expr);
    }
}

/// `substSelect`
fn subst_select(p: &mut Parse, x: &mut Subst, s: &mut Select, do_prior: bool) {
    x.n_sel_depth += 1;
    let mut cur = Some(s);
    while let Some(y) = cur {
        subst_expr_list(p, x, y.e_list.as_deref_mut());
        subst_expr_list(p, x, y.group_by.as_deref_mut());
        subst_expr_list(p, x, y.order_by.as_deref_mut());
        subst_expr(p, x, &mut y.having);
        subst_expr(p, x, &mut y.where_);
        if let Some(src) = y.src.as_deref_mut() {
            for it in &mut src.a {
                if let SrcU4::Subq(q) = &mut it.u4 {
                    subst_select(p, x, &mut q.select, true);
                }
                if it.fg.is_tab_func {
                    if let SrcU1::FuncArg(a) = &mut it.u1 {
                        subst_expr_list(p, x, a.as_deref_mut());
                    }
                }
            }
        }
        if !do_prior {
            break;
        }
        cur = y.prior.as_deref_mut();
    }
    x.n_sel_depth -= 1;
}

/// `flattenSubquery`: merges the subquery in `s.src.a[i_from]` into `s`.
/// True if it did.
#[allow(clippy::too_many_lines)]
fn flatten_subquery(p: &mut Parse, s: &mut Select, i_from: usize, is_agg: bool) -> bool {
    if !p.db.opt_enabled(opt::QUERY_FLATTENER) {
        return false;
    }
    let n_src = s.src.as_ref().map_or(0, |x| x.a.len());
    let n_select = p.n_select;
    let mut use_map = false;
    {
        let src = s.src.as_deref().expect("a FROM clause");
        let item = &src.a[i_from];
        let Some(sub) = subq_select(item) else {
            return false;
        };
        if !s.win.is_empty() || !sub.win.is_empty() {
            return false;
        }
        let sub_src = sub.src.as_deref();
        let sub_n = sub_src.map_or(0, |x| x.a.len());
        let sl = sub.limit.as_deref();
        if sl.is_some() && s.limit.is_some() {
            return false;
        }
        if sl.is_some_and(|l| l.right.is_some()) {
            return false;
        }
        if s.sel_flags & sf::COMPOUND != 0 && sl.is_some() {
            return false;
        }
        if sub_n == 0 || sub.sel_flags & sf::DISTINCT != 0 {
            return false;
        }
        if sl.is_some() && (n_src > 1 || is_agg) {
            return false;
        }
        if s.order_by.is_some() && sub.order_by.is_some() {
            return false;
        }
        if is_agg && sub.order_by.is_some() {
            return false;
        }
        if sl.is_some() && s.where_.is_some() {
            return false;
        }
        if sl.is_some() && s.sel_flags & sf::DISTINCT != 0 {
            return false;
        }
        if sub.sel_flags & sf::RECURSIVE != 0 {
            return false;
        }
        let mut is_outer = false;
        if item.fg.jointype & (jt::OUTER | jt::LTORJ) != 0 {
            if sub_n > 1 || s.sel_flags & sf::DISTINCT != 0 || item.fg.jointype & jt::RIGHT != 0 {
                return false;
            }
            is_outer = true;
        }
        if i_from > 0 && sub_src.expect("a FROM clause").a[0].fg.jointype & jt::LTORJ != 0 {
            return false;
        }
        if sub.prior.is_some() {
            if sub.order_by.is_some() {
                return false;
            }
            if is_agg || s.sel_flags & sf::DISTINCT != 0 || is_outer {
                return false;
            }
            let mut x = Some(sub);
            while let Some(y) = x {
                let n = y.src.as_ref().map_or(0, |z| z.a.len());
                if y.sel_flags & (sf::DISTINCT | sf::AGGREGATE) != 0
                    || (y.prior.is_some() && y.op != tk::ALL)
                    || n < 1
                    || !y.win.is_empty()
                {
                    return false;
                }
                if i_from > 0
                    && y.src.as_ref().expect("a FROM clause").a[0].fg.jointype & jt::LTORJ != 0
                {
                    return false;
                }
                x = y.prior.as_deref();
            }
            if let Some(ob) = &s.order_by {
                if ob.a.iter().any(|it| it.i_order_by_col == 0) {
                    return false;
                }
            }
            if s.sel_flags & sf::RECURSIVE != 0 {
                return false;
            }
            if compound_has_different_affinities(p, sub) {
                return false;
            }
            if n_src > 1 {
                if n_select > 500 || !p.db.opt_enabled(opt::FLTTN_UNION_ALL) {
                    return false;
                }
                use_map = true;
            }
        }
    }
    let mut map = if use_map {
        let mut m = vec![0i32; p.n_tab as usize + 1];
        m[0] = p.n_tab;
        Some(m)
    } else {
        None
    };
    // Flattening is permitted.  Authorize the subquery (a refusal leaves
    // its error, but the flattening goes on, as in C).
    if p.db.auth_cb.is_some() {
        let saved = p.auth_context.clone();
        p.auth_context = s.src.as_deref().expect("a FROM clause").a[i_from]
            .z_name
            .clone();
        super::auth::auth_check(p, super::auth::action::SELECT, None, None, None);
        p.auth_context = saved;
    }
    // Detach the subquery.
    let (i_parent, jointype0, sub1) = {
        let it = &mut s.src.as_deref_mut().expect("a FROM clause").a[i_from];
        let SrcU4::Subq(q) = std::mem::take(&mut it.u4) else {
            unreachable!()
        };
        it.fg.is_subquery = false;
        it.z_name = None;
        it.z_alias = None;
        (it.i_cursor, it.fg.jointype, q.select)
    };
    let is_outer_join = jointype0 & (jt::OUTER | jt::LTORJ) != 0;
    let mut sub1 = sub1;
    // Compound subquery: copies of the outer query joined by UNION ALL.
    {
        let mut n_prior = 0;
        let mut x = sub1.prior.as_deref();
        while let Some(y) = x {
            n_prior += 1;
            x = y.prior.as_deref();
        }
        for _ in 0..n_prior {
            let ob = s.order_by.take();
            let limit = s.limit.take();
            let prior = s.prior.take();
            let tab = s.src.as_deref_mut().expect("a FROM clause").a[i_from]
                .tab
                .take();
            let mut new = super::expr::select_dup(s, false);
            s.limit = limit;
            s.order_by = ob;
            s.op = tk::ALL;
            s.src.as_deref_mut().expect("a FROM clause").a[i_from].tab = tab;
            p.n_select += 1;
            new.sel_id = p.n_select;
            if let Some(m) = map.as_deref_mut() {
                renumber_cursors(p, &mut new, i_from as i32, m);
            }
            new.prior = prior;
            s.prior = Some(new);
        }
    }
    s.src.as_deref_mut().expect("a FROM clause").a[i_from].tab = None;
    // Merge each term of the subquery into the matching term of the
    // outer query.
    let mut parent: Option<&mut Select> = Some(s);
    let mut sub: Option<&mut Select> = Some(&mut sub1);
    while let (Some(par), Some(sb)) = (parent, sub) {
        let jointype = par.src.as_deref().expect("a FROM clause").a[i_from]
            .fg
            .jointype;
        let mut sub_src = sb.src.take().expect("a FROM clause");
        let n_sub = sub_src.a.len();
        {
            let src = par.src.as_deref_mut().expect("a FROM clause");
            if n_sub > 1 && !super::select::src_list_enlarge(p, src, n_sub - 1, i_from + 1) {
                break;
            }
        }
        let i_new_parent = sub_src.a[0].i_cursor;
        {
            let src = par.src.as_deref_mut().expect("a FROM clause");
            for (k, it) in sub_src.a.drain(..).enumerate() {
                let mut it = it;
                it.fg.jointype |= jointype & jt::LTORJ;
                src.a[k + i_from] = it;
            }
            src.a[i_from].fg.jointype |= jointype;
        }
        if let Some(mut ob) = sb.order_by.take() {
            for it in &mut ob.a {
                it.i_order_by_col = 0;
            }
            par.order_by = Some(ob);
        }
        let mut wh = sb.where_.take();
        if is_outer_join {
            super::select_prep::set_join_expr(wh.as_deref_mut(), i_new_parent, ep::OUTER_ON);
        }
        if let Some(w) = wh {
            par.where_ = Some(match par.where_.take() {
                Some(pw) => super::expr::p_expr(p, tk::AND, Some(w), Some(pw)),
                None => w,
            });
        }
        {
            let e_list = sb.e_list.take().expect("a result set");
            let c_list = {
                let mut l = &*sb;
                while let Some(pr) = l.prior.as_deref() {
                    l = pr;
                }
                if l.prior.is_none() && std::ptr::eq(l, &*sb) {
                    None
                } else {
                    Some(l.e_list.clone().expect("a result set"))
                }
            };
            let c_list_ref: &ExprList = c_list.as_deref().unwrap_or(&e_list);
            let mut x = Subst {
                i_table: i_parent,
                i_new_table: i_new_parent,
                is_outer_join,
                n_sel_depth: 0,
                e_list: &e_list,
                c_list: c_list_ref,
            };
            subst_select(p, &mut x, par, false);
            sb.e_list = Some(e_list);
        }
        par.sel_flags |= sb.sel_flags & sf::COMPOUND;
        if let Some(l) = sb.limit.take() {
            par.limit = Some(l);
        }
        for k in 0..n_sub {
            recompute_columns_used(p, par, k + i_from);
        }
        parent = par.prior.as_deref_mut();
        sub = sb.prior.as_deref_mut();
    }
    true
}

/// `fromClauseTermCanBeCoroutine`
fn from_clause_term_can_be_coroutine(
    db: &crate::connection::Connection,
    src: &SrcList,
    i: usize,
    sel_flags: u32,
) -> bool {
    let it = &src.a[i];
    if it.fg.is_cte {
        if let Some(c) = &it.cte_use {
            let c = c.lock();
            if c.e_m10d == m10d::YES || (c.n_use >= 2 && c.e_m10d != m10d::NO) {
                return false;
            }
        }
    }
    if src.a[0].fg.jointype & jt::LTORJ != 0 {
        return false;
    }
    if !db.opt_enabled(opt::COROUTINES) {
        return false;
    }
    if is_self_join_view(src, i, i + 1, src.a.len()).is_some() {
        return false;
    }
    if i == 0 {
        if src.a.len() == 1 || src.a[1].fg.jointype & jt::CROSS != 0 {
            return true;
        }
        return sel_flags & sf::UPDATE_FROM == 0;
    }
    if sel_flags & sf::UPDATE_FROM != 0 {
        return false;
    }
    let mut k = i;
    loop {
        if src.a[k].fg.jointype & (jt::OUTER | jt::CROSS) != 0 {
            return false;
        }
        if k == 0 {
            break;
        }
        k -= 1;
        if src.a[k].fg.is_subquery {
            return false;
        }
    }
    true
}

fn subq_select(it: &SrcItem) -> Option<&Select> {
    match &it.u4 {
        SrcU4::Subq(q) => Some(&q.select),
        _ => None,
    }
}

/// `isSelfJoinView`: an earlier materialization of the same view among
/// `src.a[first..end]`.
fn is_self_join_view(src: &SrcList, this: usize, first: usize, end: usize) -> Option<usize> {
    let me = &src.a[this];
    let sel = subq_select(me)?;
    if sel.sel_flags & sf::PUSH_DOWN != 0 {
        return None;
    }
    let schema_of = |it: &SrcItem| -> Option<usize> {
        match it.tab.as_ref()? {
            TabRef::Eph(_) => None,
            TabRef::Schema { i_db, .. } => Some(*i_db),
            TabRef::Owner => None,
        }
    };
    for k in first..end {
        let it = &src.a[k];
        let Some(s1) = subq_select(it) else { continue };
        if it.fg.via_coroutine {
            continue;
        }
        let (Some(n1), Some(n2)) = (&it.z_name, &me.z_name) else {
            continue;
        };
        if schema_of(it) != schema_of(me) {
            continue;
        }
        if crate::util::strings::str_icmp(n1, n2) != 0 {
            continue;
        }
        if schema_of(it).is_none() && sel.sel_id != s1.sel_id {
            continue;
        }
        if s1.sel_flags & sf::PUSH_DOWN != 0 {
            continue;
        }
        return Some(k);
    }
    None
}

/// `disableUnusedSubqueryResultColumns`
fn disable_unused_subquery_result_columns(it: &mut SrcItem) -> usize {
    if it.fg.is_correlated || it.fg.is_cte {
        return 0;
    }
    let col_used0 = it.col_used;
    let SrcU4::Subq(q) = &mut it.u4 else { return 0 };
    let sub = &mut q.select;
    let mut x = Some(&**sub);
    while let Some(y) = x {
        if y.sel_flags & (sf::DISTINCT | sf::AGGREGATE) != 0 {
            return 0;
        }
        if y.prior.is_some() && y.op != tk::ALL {
            return 0;
        }
        if !y.win.is_empty() {
            return 0;
        }
        x = y.prior.as_deref();
    }
    let mut col_used = col_used0;
    if let Some(ob) = &sub.order_by {
        for it in &ob.a {
            if it.i_order_by_col > 0 {
                let c = u32::from(it.i_order_by_col - 1).min(63);
                col_used |= 1u64 << c;
            }
        }
    }
    let n_col = sub.e_list.as_ref().map_or(0, |l| l.a.len());
    let mut n_chng = 0;
    for j in 0..n_col {
        let m = if j < 63 { 1u64 << j } else { 1u64 << 63 };
        if m & col_used != 0 {
            continue;
        }
        let mut x: Option<&mut Select> = Some(&mut **sub);
        while let Some(y) = x {
            let e = y.e_list.as_deref_mut().expect("a result set").a[j]
                .expr
                .as_deref_mut()
                .expect("a column");
            if e.op != tk::NULL {
                e.op = tk::NULL;
                e.flags &= !(ep::SKIP | ep::UNLIKELY);
                y.sel_flags |= sf::PUSH_DOWN;
                n_chng += 1;
            }
            x = y.prior.as_deref_mut();
        }
    }
    n_chng
}

/// tag-select-0400: the code for each subquery in FROM.  True on error.
fn code_from_subqueries(p: &mut Parse, s: &mut Select) -> bool {
    let n_src = s.src.as_ref().map_or(0, |x| x.a.len());
    for i in 0..n_src {
        let sel_flags = s.sel_flags;
        {
            // A term none of whose columns is used is still read: the
            // authorizer is told of a read of its "" column.
            let it = &s.src.as_deref().expect("a FROM clause").a[i];
            if it.col_used == 0 && p.db.auth_cb.is_some() {
                if let Some(z_name) = it.z_name.clone() {
                    let z_db = match &it.u4 {
                        SrcU4::Schema(d) => Some(p.db.dbs[*d].name.clone().into_bytes()),
                        SrcU4::Database(d) => Some(d.clone()),
                        _ => None,
                    };
                    super::auth::auth_check(
                        p,
                        super::auth::action::READ,
                        Some(&z_name),
                        Some(b""),
                        z_db.as_deref(),
                    );
                }
            }
        }
        {
            let src = s.src.as_deref().expect("a FROM clause");
            match &src.a[i].u4 {
                SrcU4::Subq(q) if q.addr_fill_sub == 0 => {}
                _ => continue,
            }
        }
        {
            let src = s.src.as_deref().expect("a FROM clause");
            let it = &src.a[i];
            let ok = !it.fg.is_cte
                || it.cte_use.as_ref().map_or(true, |c| {
                    let c = c.lock();
                    c.e_m10d != m10d::YES && c.n_use < 2
                });
            if ok && s.where_.is_some() && p.db.opt_enabled(opt::PUSH_DOWN) {
                push_down_where_terms(p, s, i);
            }
        }
        if p.db.opt_enabled(opt::NULL_UNUSED_COLS) {
            disable_unused_subquery_result_columns(
                &mut s.src.as_deref_mut().expect("a FROM clause").a[i],
            );
        }
        let src = s.src.as_deref_mut().expect("a FROM clause");
        let coroutine = from_clause_term_can_be_coroutine(p.db, src, i, sel_flags);
        let name = super::select::src_item_name(&src.a[i]);
        let name = crate::util::bstr::bstr(&name).to_string();
        let cte = if src.a[i].fg.is_cte {
            src.a[i].cte_use.clone()
        } else {
            None
        };
        let self_join = if coroutine {
            None
        } else {
            is_self_join_view(src, i, 0, i)
        };
        let it = &mut src.a[i];
        let i_cursor = it.i_cursor;
        let correlated = it.fg.is_correlated;
        let tref = it.tab.clone();
        let saved_auth_context = std::mem::replace(&mut p.auth_context, it.z_name.clone());
        let SrcU4::Subq(q) = &mut it.u4 else {
            unreachable!()
        };
        if coroutine {
            let addr_top = p.current_addr() + 1;
            p.n_mem += 1;
            q.reg_return = p.n_mem;
            p.vdbe()
                .add_op3(op::INIT_COROUTINE, q.reg_return, 0, addr_top);
            p.comment(name.clone());
            q.addr_fill_sub = addr_top;
            let mut dest = SelectDest::new(srt::COROUTINE, q.reg_return);
            p.explain_qp(true, format!("CO-ROUTINE {name}"));
            let mut sub = std::mem::take(&mut q.select);
            let reg_return = q.reg_return;
            select_code(p, &mut sub, &mut dest);
            let src = s.src.as_deref_mut().expect("a FROM clause");
            let it = &mut src.a[i];
            if let Some(t) = &tref {
                let n = sub.n_select_row;
                super::exprinfo::with_tab_mut(p.db, t, |t| t.n_row_log_est = n);
            }
            it.fg.via_coroutine = true;
            let SrcU4::Subq(q) = &mut it.u4 else {
                unreachable!()
            };
            q.select = sub;
            q.reg_result = dest.i_sdst;
            p.vdbe().end_coroutine(reg_return);
            p.comment(format!("end {name}"));
            p.vdbe().jump_here(addr_top - 1);
            p.clear_temp_reg_cache();
        } else if let Some(c) = cte.as_ref().filter(|c| c.lock().addr_m9e > 0) {
            let (rtn, addr, cur, n_row) = {
                let c = c.lock();
                (c.reg_rtn, c.addr_m9e, c.i_cur, c.n_row_est)
            };
            p.vdbe().add_op2(op::GOSUB, rtn, addr);
            if i_cursor != cur {
                p.vdbe().add_op2(op::OPEN_DUP, i_cursor, cur);
                p.comment(name.clone());
            }
            q.select.n_select_row = n_row;
        } else if let Some(k) = self_join {
            let src = s.src.as_deref_mut().expect("a FROM clause");
            let (prior_cursor, ret, fill, n_row) = {
                let pr = &src.a[k];
                let SrcU4::Subq(pq) = &pr.u4 else {
                    unreachable!()
                };
                (
                    pr.i_cursor,
                    pq.reg_return,
                    pq.addr_fill_sub,
                    pq.select.n_select_row,
                )
            };
            if fill != 0 {
                p.vdbe().add_op2(op::GOSUB, ret, fill);
            }
            p.vdbe().add_op2(op::OPEN_DUP, i_cursor, prior_cursor);
            let SrcU4::Subq(q) = &mut src.a[i].u4 else {
                unreachable!()
            };
            q.select.n_select_row = n_row;
        } else {
            p.n_mem += 1;
            q.reg_return = p.n_mem;
            let reg_return = q.reg_return;
            let top_addr = p.vdbe().add_op0(op::GOTO);
            q.addr_fill_sub = top_addr + 1;
            it.fg.is_materialized = true;
            let mut once_addr = 0;
            if !correlated {
                once_addr = p.vdbe().add_op0(op::ONCE);
                p.comment(format!("materialize {name}"));
            } else {
                p.vdbe().noop_comment(format!("materialize {name}"));
            }
            let SrcU4::Subq(q) = &mut s.src.as_deref_mut().expect("a FROM clause").a[i].u4 else {
                unreachable!()
            };
            let mut dest = SelectDest::new(srt::EPHEM_TAB, i_cursor);
            p.explain_qp(true, format!("MATERIALIZE {name}"));
            let mut sub = std::mem::take(&mut q.select);
            select_code(p, &mut sub, &mut dest);
            if let Some(t) = &tref {
                let n = sub.n_select_row;
                super::exprinfo::with_tab_mut(p.db, t, |t| t.n_row_log_est = n);
            }
            let n_row = sub.n_select_row;
            let SrcU4::Subq(q) = &mut s.src.as_deref_mut().expect("a FROM clause").a[i].u4 else {
                unreachable!()
            };
            q.select = sub;
            if once_addr != 0 {
                p.vdbe().jump_here(once_addr);
            }
            p.vdbe().add_op2(op::RETURN, reg_return, top_addr + 1);
            p.comment(format!("end {name}"));
            p.vdbe().jump_here(top_addr);
            p.clear_temp_reg_cache();
            if let Some(c) = &cte {
                if !correlated {
                    let mut c = c.lock();
                    c.addr_m9e = top_addr + 1;
                    c.reg_rtn = reg_return;
                    c.i_cur = i_cursor;
                    c.n_row_est = n_row;
                }
            }
        }
        p.auth_context = saved_auth_context;
        if p.n_err > 0 {
            return true;
        }
    }
    false
}

/// `sqlite3ExprIsSingleTableConstraint`
pub fn is_single_table_constraint(e: &Expr, src: &SrcList, i_src: usize, allow_subq: bool) -> bool {
    let it = &src.a[i_src];
    if it.fg.jointype & jt::LTORJ != 0 {
        return false;
    }
    if it.fg.jointype & jt::LEFT != 0 {
        if !e.has(ep::OUTER_ON) || e.w != it.i_cursor {
            return false;
        }
    } else if e.has(ep::OUTER_ON) {
        return false;
    }
    if e.has(ep::OUTER_ON | ep::INNER_ON) && src.a[0].fg.jointype & jt::LTORJ != 0 {
        for jj in 0..i_src {
            if e.w == src.a[jj].i_cursor {
                if src.a[jj].fg.jointype & jt::LTORJ != 0 {
                    return false;
                }
                break;
            }
        }
    }
    let mut c = e.clone();
    super::expr::is_table_constant(&mut c, it.i_cursor, allow_subq)
}

/// `pushDownWhereTerms`: copies the terms of the outer WHERE clause that
/// constrain only the subquery `s.src.a[i_src]` into it.
fn push_down_where_terms(p: &mut Parse, s: &mut Select, i_src: usize) -> usize {
    {
        let src = s.src.as_deref().expect("a FROM clause");
        let it = &src.a[i_src];
        let Some(sub) = subq_select(it) else { return 0 };
        if sub.sel_flags & (sf::RECURSIVE | sf::MULTI_PART) != 0 {
            return 0;
        }
        if it.fg.jointype & (jt::LTORJ | jt::RIGHT) != 0 {
            return 0;
        }
        if sub.prior.is_some() {
            let mut not_union_all = false;
            let mut x = Some(sub);
            while let Some(y) = x {
                if y.op != tk::ALL && y.op != tk::SELECT {
                    not_union_all = true;
                }
                if !y.win.is_empty() {
                    return 0;
                }
                x = y.prior.as_deref();
            }
            if not_union_all {
                let mut x = Some(sub);
                while let Some(y) = x {
                    for it in &y.e_list.as_deref().expect("a result set").a {
                        let c = super::codegen::expr_coll(p, it.expr.as_deref().expect("a column"));
                        if !c
                            .as_ref()
                            .map_or(true, |c| c.name.eq_ignore_ascii_case("BINARY"))
                        {
                            return 0;
                        }
                    }
                    x = y.prior.as_deref();
                }
            }
        } else if !sub.win.is_empty()
            && super::window_code::main_window(sub).map_or(true, |w| w.partition.is_none())
        {
            return 0;
        }
        if sub.limit.is_some() {
            return 0;
        }
    }
    // The conjuncts, in C's order (right subtrees first).
    let mut paths: Vec<Vec<bool>> = Vec::new();
    {
        fn collect(e: &Expr, path: &mut Vec<bool>, out: &mut Vec<Vec<bool>>) {
            if e.op == tk::AND {
                path.push(true);
                collect(e.right.as_deref().expect("an operand"), path, out);
                path.pop();
                path.push(false);
                collect(e.left.as_deref().expect("an operand"), path, out);
                path.pop();
            } else {
                out.push(path.clone());
            }
        }
        collect(
            s.where_.as_deref().expect("a WHERE clause"),
            &mut Vec::new(),
            &mut paths,
        );
    }
    fn at<'e>(mut e: &'e mut Expr, path: &[bool]) -> &'e mut Expr {
        for &r in path {
            e = if r {
                e.right.as_deref_mut()
            } else {
                e.left.as_deref_mut()
            }
            .expect("an operand");
        }
        e
    }
    let mut n_chng = 0;
    for path in paths {
        let w = at(s.where_.as_deref_mut().expect("a WHERE clause"), &path).clone();
        let src = s.src.as_deref().expect("a FROM clause");
        if !is_single_table_constraint(&w, src, i_src, true) {
            continue;
        }
        n_chng += 1;
        let i_cursor = src.a[i_src].i_cursor;
        let mut cloned_in = false;
        let src = s.src.as_deref_mut().expect("a FROM clause");
        let SrcU4::Subq(q) = &mut src.a[i_src].u4 else {
            unreachable!()
        };
        q.select.sel_flags |= sf::PUSH_DOWN;
        let c_list = {
            let mut l: &Select = &q.select;
            while let Some(pr) = l.prior.as_deref() {
                l = pr;
            }
            l.e_list.clone().expect("a result set")
        };
        let mut cur: Option<&mut Select> = Some(&mut q.select);
        while let Some(sq) = cur {
            let mut new = Some(super::expr::expr_dup(&w));
            unset_join_expr(new.as_deref_mut(), -1, true);
            let e_list = sq.e_list.take().expect("a result set");
            {
                let mut x = Subst {
                    i_table: i_cursor,
                    i_new_table: i_cursor,
                    is_outer_join: false,
                    n_sel_depth: 0,
                    e_list: &e_list,
                    c_list: &c_list,
                };
                subst_expr(p, &mut x, &mut new);
            }
            sq.e_list = Some(e_list);
            if !sq.win.is_empty() {
                // pushDownWindowCheck: restriction (6c)
                let part = super::window_code::main_window(sq)
                    .and_then(|w| w.partition.clone())
                    .expect("a PARTITION BY");
                let ok = new
                    .as_deref_mut()
                    .is_some_and(|n| super::agg::is_constant_or_group_by(p, n, &part));
                if !ok {
                    n_chng -= 1;
                    break;
                }
            }
            if p.n_err == 0 {
                if let Some(n) = new.as_deref_mut() {
                    if n.op == tk::IN {
                        if let ExprX::Select(ns) = &mut n.x {
                            ns.sel_flags |= sf::CLONED_RHS_IN;
                            cloned_in = true;
                        }
                    }
                }
            }
            if sq.sel_flags & sf::AGGREGATE != 0 {
                sq.having = super::expr::expr_and(p, sq.having.take(), new);
            } else {
                sq.where_ = super::expr::expr_and(p, sq.where_.take(), new);
            }
            cur = sq.prior.as_deref_mut();
        }
        if cloned_in {
            let w = at(s.where_.as_deref_mut().expect("a WHERE clause"), &path);
            if let ExprX::Select(ws) = &mut w.x {
                ws.sel_flags |= sf::CLONED_RHS_IN;
            }
        }
    }
    n_chng
}

/// `hasAnchor`
fn has_anchor(s: &Select) -> bool {
    let mut x = Some(s);
    while let Some(y) = x {
        if y.sel_flags & sf::RECURSIVE == 0 {
            return true;
        }
        x = y.prior.as_deref();
    }
    false
}

/// `generateWithRecursiveQuery`
#[allow(clippy::too_many_lines)]
fn generate_with_recursive_query(p: &mut Parse, s: &mut Select, dest: &mut SelectDest) {
    if !s.win.is_empty() {
        p.error_msg("cannot use window functions in recursive queries");
        return;
    }
    if super::auth::denied(p, super::auth::action::RECURSIVE, None, None, None) {
        return;
    }
    let mut n_col = s.e_list.as_ref().map_or(0, |l| l.a.len()) as i32;
    let addr_break = p.make_label();
    s.n_select_row = 320;
    compute_limit_registers(p, s, addr_break);
    let limit = s.limit.take();
    let reg_limit = s.i_limit;
    let reg_offset = s.i_offset;
    s.i_limit = 0;
    s.i_offset = 0;
    let mut order_by = s.order_by.clone();
    let i_current = s
        .src
        .as_ref()
        .and_then(|x| x.a.iter().find(|it| it.fg.is_recursive))
        .map_or(0, |it| it.i_cursor);
    let i_queue = p.n_tab;
    p.n_tab += 1;
    let mut i_distinct = 0;
    let e_dest = if s.op == tk::UNION {
        i_distinct = p.n_tab;
        p.n_tab += 1;
        if order_by.is_some() {
            srt::DIST_QUEUE
        } else {
            srt::DIST_FIFO
        }
    } else if order_by.is_some() {
        srt::QUEUE
    } else {
        srt::FIFO
    };
    let mut dest_queue = SelectDest::new(e_dest, i_queue);
    p.n_mem += 1;
    let reg_current = p.n_mem;
    p.vdbe()
        .add_op3(op::OPEN_PSEUDO, i_current, reg_current, n_col);
    if let Some(ob) = &order_by {
        let k = merge_key_info(p, s, 1);
        let n = ob.a.len() as i32 + 2;
        p.vdbe()
            .add_op4(op::OPEN_EPHEMERAL, i_queue, n, 0, P4::KeyInfo(Arc::new(k)));
        dest_queue.order_by = s.order_by.clone();
        order_by = s.order_by.clone();
    } else {
        p.vdbe().add_op2(op::OPEN_EPHEMERAL, i_queue, n_col);
    }
    p.comment("Queue table");
    if i_distinct != 0 {
        n_col = s.e_list.as_ref().map_or(0, |l| l.a.len()) as i32;
        let mut k = super::codegen::key_info_alloc(p, n_col as usize, 1);
        let enc = p.db.enc;
        for i in 0..n_col as usize {
            let c = multi_select_coll(p, s, i)
                .unwrap_or_else(|| super::codegen::coll_seq(p.db, b"BINARY", enc));
            k.coll[i] = Some(c);
        }
        p.vdbe().add_op4(
            op::OPEN_EPHEMERAL,
            i_distinct,
            n_col,
            0,
            P4::KeyInfo(Arc::new(k)),
        );
    }
    let saved_ob = s.order_by.take();
    // How many terms of the compound are recursive.
    let mut d = 0;
    let mut failed = false;
    loop {
        let fr = nth_prior(s, d);
        if fr.sel_flags & sf::AGGREGATE != 0 {
            p.error_msg("recursive aggregate queries not supported");
            failed = true;
            break;
        }
        fr.op = tk::ALL;
        if fr.prior.as_ref().expect("a prior").sel_flags & sf::RECURSIVE == 0 {
            break;
        }
        d += 1;
    }
    if !failed {
        let mut setup = nth_prior(s, d).prior.take().expect("the setup query");
        p.explain_qp(true, "SETUP");
        let rc = select_code_inner(p, &mut setup, &mut dest_queue, false);
        if rc {
            nth_prior(s, d).prior = Some(setup);
        } else {
            let addr_top = p.vdbe().add_op2(op::REWIND, i_queue, addr_break);
            p.vdbe().add_op1(op::NULL_ROW, i_current);
            if let Some(ob) = &order_by {
                p.vdbe()
                    .add_op3(op::COLUMN, i_queue, ob.a.len() as i32 + 1, reg_current);
            } else {
                p.vdbe().add_op2(op::ROW_DATA, i_queue, reg_current);
            }
            p.vdbe().add_op1(op::DELETE, i_queue);
            let addr_cont = p.make_label();
            code_offset(p, reg_offset, addr_cont);
            select_inner_loop_src(
                p, s, i_current, None, None, None, dest, addr_cont, addr_break,
            );
            if reg_limit != 0 {
                p.vdbe().add_op2(op::DECR_JUMP_ZERO, reg_limit, addr_break);
            }
            p.resolve_label(addr_cont);
            p.explain_qp(true, "RECURSIVE STEP");
            select_code_inner(p, s, &mut dest_queue, false);
            nth_prior(s, d).prior = Some(setup);
            p.vdbe().goto(addr_top);
            p.resolve_label(addr_break);
        }
    }
    let _ = saved_ob;
    s.order_by = order_by;
    s.limit = limit;
}

/// `countOfViewOptimization`: `SELECT count(*) FROM (a UNION ALL b ...)`
/// becomes `SELECT (SELECT count(*) FROM a) + (SELECT count(*) FROM b)`.
fn count_of_view_optimization(p: &mut Parse, s: &mut Select) -> bool {
    if s.sel_flags & sf::AGGREGATE == 0
        || s.e_list.as_ref().map_or(0, |l| l.a.len()) != 1
        || s.where_.is_some()
        || s.having.is_some()
        || s.group_by.is_some()
        || s.order_by.is_some()
    {
        return false;
    }
    {
        let e = s.e_list.as_ref().expect("a result set").a[0]
            .expr
            .as_deref()
            .expect("a column");
        if e.op != tk::AGG_FUNCTION
            || !e
                .token
                .as_deref()
                .is_some_and(|t| crate::util::strings::str_icmp(t, b"count") == 0)
            || e.list().is_some()
            || e.has(ep::WIN_FUNC)
        {
            return false;
        }
        let Some(src) = s.src.as_deref() else {
            return false;
        };
        if src.a.len() != 1 || s.sel_flags & sf::CORRELATED != 0 {
            return false;
        }
        let Some(sub) = subq_select(&src.a[0]) else {
            return false;
        };
        if sub.prior.is_none() || sub.sel_flags & sf::COPY_CTE != 0 {
            return false;
        }
        let mut x = Some(sub);
        while let Some(y) = x {
            if (y.op != tk::ALL && y.prior.is_some())
                || y.where_.is_some()
                || y.limit.is_some()
                || y.sel_flags & (sf::AGGREGATE | sf::DISTINCT) != 0
            {
                return false;
            }
            x = y.prior.as_deref();
        }
    }
    let count = s.e_list.as_deref_mut().expect("a result set").a[0]
        .expr
        .take()
        .expect("a column");
    let it = &mut s.src.as_deref_mut().expect("a FROM clause").a[0];
    let SrcU4::Subq(q) = std::mem::take(&mut it.u4) else {
        unreachable!()
    };
    s.src = Some(Box::new(SrcList {
        a: Vec::new(),
        n_alloc: 1,
    }));
    let mut sub = Some(q.select);
    let mut acc: Option<Box<Expr>> = None;
    while let Some(mut y) = sub {
        let prior = y.prior.take();
        y.sel_flags |= sf::AGGREGATE;
        y.sel_flags &= !sf::COMPOUND;
        y.n_select_row = 0;
        let term = super::expr::expr_dup(&count);
        y.e_list = Some(super::expr::list_append(None, Some(term)));
        let mut t = super::expr::p_expr(p, tk::SELECT, None, None);
        super::expr::add_select(p, &mut t, y);
        acc = Some(match acc {
            None => t,
            Some(a) => super::expr::p_expr(p, tk::PLUS, Some(t), Some(a)),
        });
        sub = prior;
    }
    s.e_list.as_deref_mut().expect("a result set").a[0].expr = acc;
    s.sel_flags &= !sf::AGGREGATE;
    true
}
