//! UPDATE (`update.c`): `sqlite3Update`.
//!
//! Not yet: virtual tables (Phase 8).

use super::ast::{ep, oe, sf, Expr, ExprList, SrcList};
use super::delete::{
    begin_write_operation, code_change_count, generate_row_index_delete, is_read_only, multi_write,
    open_table_and_indices, src_list_lookup,
};
use super::exprcode::{code_get_column_of_table, expr_code};
use super::insert::{
    autoincrement_end, complete_insertion, compute_generated_columns,
    expr_references_updated_column, generate_constraint_checks, ConstraintChecks,
};
use super::parse::Parse;
use super::resolve::ncf;
use super::resolve::{NameCtx, Resolver};
use super::schema::{colflag, Index, Table, XN_EXPR};
use super::schema::{TRIGGER_AFTER, TRIGGER_BEFORE};
use super::selectcode::{select_code, srt, SelectDest};
use super::tk;
use super::trigger_code::{code_row_trigger, trigger_colmask, triggers_exist, TRIGGER_BOTH};
use super::upsert::UpsertUpd;
use super::where_::{self, wf2, ONEPASS_MULTI, ONEPASS_OFF, ONEPASS_SINGLE};
use crate::connection::flags as cflags;
use crate::util::bstr::bstr;
use crate::vdbe::exec::{OPFLAG_ISUPDATE, OPFLAG_SAVEPOSITION};
use crate::vdbe::opcodes::op;
use crate::vdbe::program::P4;
use std::sync::Arc;

/// `indexColumnIsBeingUpdated`
fn index_column_is_being_updated(ix: &Index, i_col: usize, xref: &[i32], chng_rowid: bool) -> bool {
    let c = ix.ai_column[i_col];
    if c >= 0 {
        return xref[c as usize] >= 0;
    }
    debug_assert_eq!(c, XN_EXPR);
    ix.col_expr
        .as_deref()
        .and_then(|l| l.a[i_col].expr.as_deref())
        .is_some_and(|e| expr_references_updated_column(e, xref, chng_rowid))
}

/// `indexWhereClauseMightChange`
fn index_where_clause_might_change(ix: &Index, xref: &[i32], chng_rowid: bool) -> bool {
    ix.part_idx_where
        .as_deref()
        .is_some_and(|w| expr_references_updated_column(w, xref, chng_rowid))
}

/// `exprRowColumn`: the `TK_ROW` reference to column `i_col` of the
/// first FROM item (the rowid if -1).
fn expr_row_column(p: &mut Parse, i_col: i32) -> Box<Expr> {
    let mut e = super::expr::p_expr(p, super::tk::ROW, None, None);
    e.i_column = (i_col + 1) as i16;
    e
}

/// `updateFromSelect`: fills the table `i_eph` with the key of each row
/// to change (the rowid, or the PRIMARY KEY `pk`) and the new values.
fn update_from_select(
    p: &mut Parse,
    i_eph: i32,
    pk: Option<&Index>,
    tab: &Table,
    changes: &ExprList,
    src: &SrcList,
    where_: Option<&Expr>,
) {
    let mut s = src.clone();
    s.a[0].i_cursor = -1;
    s.a[0].tab = None;
    let mut list: Option<Box<ExprList>> = None;
    let mut e_dest = if tab.is_virtual() {
        srt::TABLE
    } else {
        srt::UPFROM
    };
    if let Some(k) = pk {
        for i in 0..usize::from(k.n_key_col) {
            let e = expr_row_column(p, i32::from(k.ai_column[i]));
            list = Some(super::expr::list_append(list, Some(e)));
        }
    } else if tab.is_view() {
        for i in 0..tab.cols.len() {
            let e = expr_row_column(p, i as i32);
            list = Some(super::expr::list_append(list, Some(e)));
        }
        e_dest = srt::TABLE;
    } else {
        let e = super::expr::p_expr(p, super::tk::ROW, None, None);
        list = Some(super::expr::list_append(list, Some(e)));
    }
    for it in &changes.a {
        list = Some(super::expr::list_append(list, it.expr.clone()));
    }
    let mut sel = super::select::select_new(
        p,
        list,
        Some(Box::new(s)),
        where_.map(|w| Box::new(w.clone())),
        None,
        None,
        None,
        sf::UF_SRC_CHECK | sf::INCLUDE_HIDDEN | sf::UPDATE_FROM,
        None,
    );
    sel.sel_flags |= sf::ORDER_BY_REQD;
    let mut dest = SelectDest::new(e_dest, i_eph);
    dest.i_sd_parm2 = pk.map_or(-1, |k| i32::from(k.n_key_col));
    select_code(p, &mut sel, &mut dest);
}

/// The SELECT number of the subquery a `TK_SELECT_COLUMN` reads.
fn select_column_subquery(e: &Expr) -> Option<u32> {
    if e.op != super::tk::SELECT_COLUMN {
        return None;
    }
    match &e.left.as_deref()?.x {
        super::ast::ExprX::Select(s) => Some(s.sel_id),
        _ => None,
    }
}

/// `sqlite3Update`
pub fn update(
    p: &mut Parse,
    src: Option<Box<SrcList>>,
    changes: Option<Box<ExprList>>,
    where_: Option<Box<Expr>>,
    on_error: u8,
    upsert: Option<&UpsertUpd>,
) {
    // (sqlite3AuthContextPush for a view; Pop at update_cleanup.)
    let saved = p.auth_context.clone();
    update_body(p, src, changes, where_, on_error, upsert);
    p.auth_context = saved;
}

/// The `SQLITE_UPDATE` authorization of column `j` (`None`: the rowid) of
/// `tab`: whether it was refused.  If the authorizer says to ignore it,
/// the column is left unchanged.
fn update_auth(p: &mut Parse, tab: &Table, j: Option<usize>, xref: &mut [i32]) -> bool {
    let z_db = p.db.dbs[tab.i_db].name.clone().into_bytes();
    let z_col: &[u8] = match j {
        Some(j) => &tab.cols[j].name,
        None => b"ROWID",
    };
    let rc = super::auth::auth_check(
        p,
        super::auth::action::UPDATE,
        Some(&tab.name),
        Some(z_col),
        Some(&z_db),
    );
    if rc == super::auth::DENY {
        return true;
    }
    if rc == super::auth::IGNORE {
        // (C writes aXRef[-1] for the rowid, which changes nothing.)
        if let Some(j) = j {
            xref[j] = -1;
        }
    }
    false
}

#[allow(clippy::too_many_lines)]
fn update_body(
    p: &mut Parse,
    src: Option<Box<SrcList>>,
    changes: Option<Box<ExprList>>,
    where_: Option<Box<Expr>>,
    on_error: u8,
    upsert: Option<&UpsertUpd>,
) {
    if p.n_err > 0 {
        return;
    }
    let Some(mut src) = src else { return };
    let Some(mut changes) = changes else { return };
    let mut where_ = where_;
    let Some(tab) = src_list_lookup(p, &mut src) else {
        return;
    };
    let i_db = tab.i_db;
    let (trig, tmask) = triggers_exist(p, &tab, tk::UPDATE, Some(&changes));
    let is_view = tab.is_view();
    let n_change_from = if src.a.len() > 1 { changes.a.len() } else { 0 };
    let tref = src.a[0].tab.clone().expect("the table");
    if super::select_prep::view_get_column_names(p, &tref) {
        return;
    }
    // (A view's columns are known now.)
    let Some(tab) = super::exprinfo::with_tab(p.db, &tref, Table::clone) else {
        return;
    };
    if is_read_only(p, &tab, super::trigger_code::instead_of_possible(&trig)) {
        return;
    }
    let n_col = tab.cols.len();
    let i_base_cur = p.n_tab;
    let mut i_data_cur = p.n_tab;
    p.n_tab += 1;
    let mut i_idx_cur = i_data_cur + 1;
    let pk: Option<Index> = if tab.has_rowid() {
        None
    } else {
        Some(tab.indexes[tab.primary_key_index().expect("a primary key")].clone())
    };
    let n_idx = tab.indexes.len();
    for ix in &tab.indexes {
        if ix.is_primary_key() && pk.is_some() {
            i_data_cur = p.n_tab;
        }
        p.n_tab += 1;
    }
    if let Some(u) = upsert {
        // The INSERT's cursors.
        i_data_cur = u.i_data_cur;
        i_idx_cur = u.i_idx_cur;
        p.n_tab = i_base_cur;
    }
    src.a[0].i_cursor = i_data_cur;
    let mut xref = vec![-1i32; n_col];
    let mut reg_idx = vec![0i32; n_idx + 1];
    let mut to_open = vec![true; n_idx + 2];
    to_open[n_idx + 1] = false;
    p.vdbe();

    // Resolve the SET expressions and find their columns.
    let mut chng_rowid = false;
    let mut chng_pk = false;
    let mut i_rowid_expr: Option<usize> = None;
    let mut r = Resolver {
        p,
        stack: vec![NameCtx {
            src: Some(src),
            nc_flags: ncf::U_UPSERT,
            upsert: upsert.map(|u| (u.tab.clone(), u.reg_data)),
            ..Default::default()
        }],
    };
    // (The fields of a vector assigned from a subquery share it in C,
    // which resolves it once; here each has a copy, which is resolved
    // once and then copied.)
    let mut resolved_subq: Vec<(u32, Box<Expr>)> = Vec::new();
    for i in 0..changes.a.len() {
        let shared = changes.a[i]
            .expr
            .as_deref()
            .and_then(select_column_subquery)
            .and_then(|id| resolved_subq.iter().find(|(x, _)| *x == id))
            .map(|(_, e)| e.clone());
        if n_change_from > 0 {
            // (Resolved as part of the SELECT that fills the table.)
        } else if let Some(left) = shared {
            if let Some(e) = changes.a[i].expr.as_deref_mut() {
                e.left = Some(left);
            }
        } else {
            // (The first field also owns the subquery, in `right`: the same
            // tree in C.)
            let owned = changes.a[i]
                .expr
                .as_deref_mut()
                .filter(|e| select_column_subquery(e).is_some())
                .and_then(|e| e.right.take());
            if r.resolve_expr_names(changes.a[i].expr.as_deref_mut()) {
                return;
            }
            if let Some(e) = changes.a[i].expr.as_deref_mut() {
                if let Some(id) = select_column_subquery(e) {
                    let left = e.left.clone().expect("the subquery");
                    if owned.is_some() {
                        e.right = Some(left.clone());
                    }
                    resolved_subq.push((id, left));
                }
            }
        }
        let name = changes.a[i].z_ename.clone().unwrap_or_default();
        if let Some(j) = tab.column_index(&name) {
            if j as i32 == i32::from(tab.i_pkey) {
                chng_rowid = true;
                i_rowid_expr = Some(i);
            } else if pk.is_some() && tab.cols[j].col_flags & colflag::PRIMKEY != 0 {
                chng_pk = true;
            } else if tab.cols[j].col_flags & colflag::GENERATED != 0 {
                r.p.error_msg(format!(
                    "cannot UPDATE generated column \"{}\"",
                    bstr(&tab.cols[j].name)
                ));
                return;
            }
            xref[j] = i as i32;
            if update_auth(r.p, &tab, Some(j), &mut xref) {
                return;
            }
        } else if pk.is_none() && super::resolve::is_rowid(&name) {
            chng_rowid = true;
            i_rowid_expr = Some(i);
            if update_auth(r.p, &tab, None, &mut xref) {
                return;
            }
        } else {
            r.p.error_msg(format!("no such column: {}", bstr(&name)));
            r.p.check_schema = true;
            return;
        }
    }
    let nc = r.stack.pop().expect("the context");
    let p = r.p;
    let chng_key = chng_rowid || chng_pk;
    if tab.tab_flags & super::schema::tf::HAS_GENERATED != 0 {
        loop {
            let mut progress = false;
            for i in 0..n_col {
                if xref[i] >= 0 || tab.cols[i].col_flags & colflag::GENERATED == 0 {
                    continue;
                }
                if tab
                    .column_expr(i)
                    .is_some_and(|e| expr_references_updated_column(e, &xref, chng_rowid))
                {
                    xref[i] = 99999;
                    progress = true;
                }
            }
            if !progress {
                break;
            }
        }
    }
    let has_fk = super::fkey::fk_required(p, &tab, Some(&xref), chng_key);
    let mut b_replace = on_error == oe::REPLACE;
    for (k, ix) in tab.indexes.iter().enumerate() {
        let mut reg = 0;
        if chng_key
            || has_fk > 1
            || (ix.is_primary_key() && pk.is_some())
            || index_where_clause_might_change(ix, &xref, chng_rowid)
        {
            p.n_mem += 1;
            reg = p.n_mem;
            p.n_mem += i32::from(ix.n_column);
        } else {
            for i in 0..usize::from(ix.n_key_col) {
                if index_column_is_being_updated(ix, i, &xref, chng_rowid) {
                    p.n_mem += 1;
                    reg = p.n_mem;
                    p.n_mem += i32::from(ix.n_column);
                    if on_error == oe::DEFAULT && ix.on_error == oe::REPLACE {
                        b_replace = true;
                    }
                    break;
                }
            }
        }
        if reg == 0 {
            to_open[k + 1] = false;
        }
        reg_idx[k] = reg;
    }
    p.n_mem += 1;
    reg_idx[n_idx] = p.n_mem;
    if b_replace {
        for t in to_open.iter_mut().take(n_idx + 1) {
            *t = true;
        }
    }
    if p.nested == 0 {
        p.vdbe().change_cnt_on = true;
    }
    begin_write_operation(p, !trig.is_empty() || has_fk > 0, i_db);
    let reg_row_set = reg_idx[n_idx];
    let mut reg_old_rowid = 0;
    let mut reg_new_rowid = 0;
    let mut reg_old = 0;
    let mut reg_new = 0;
    if !tab.is_virtual() {
        p.n_mem += 1;
        reg_old_rowid = p.n_mem;
        reg_new_rowid = reg_old_rowid;
        if chng_pk || !trig.is_empty() || has_fk > 0 {
            reg_old = p.n_mem + 1;
            p.n_mem += n_col as i32;
        }
        if chng_key || !trig.is_empty() || has_fk > 0 {
            p.n_mem += 1;
            reg_new_rowid = p.n_mem;
        }
        reg_new = p.n_mem + 1;
        p.n_mem += n_col as i32;
    }
    if is_view {
        p.auth_context = Some(tab.name.clone());
    }

    if n_change_from == 0 && is_view {
        super::delete::materialize_view(p, &tab, where_.as_deref(), i_data_cur);
    }
    // Resolve the WHERE clause.
    let mut nc = nc;
    if let Some(s) = nc.src.as_deref_mut() {
        s.a[0].col_used = if tab.is_virtual() { !0 } else { 0 };
    }
    let mut r = Resolver { p, stack: vec![nc] };
    if n_change_from == 0 && r.resolve_expr_names(where_.as_deref_mut()) {
        return;
    }
    let nc = r.stack.pop().expect("the context");
    let p = r.p;
    let src = nc.src.expect("the FROM clause");
    if tab.is_virtual() {
        let rowid_expr = i_rowid_expr.and_then(|i| changes.a[i].expr.as_deref());
        update_virtual_table(
            p,
            &src,
            &tab,
            &changes,
            rowid_expr,
            &xref,
            where_.as_deref(),
            on_error,
        );
        return;
    }

    let label_break = p.make_label();
    let mut label_continue = label_break;
    let mut reg_row_count = 0;
    if p.db.flags & cflags::COUNT_ROWS != 0
        && p.nested == 0
        && p.trigger_tab.is_none()
        && !p.b_returning
        && upsert.is_none()
    {
        p.n_mem += 1;
        reg_row_count = p.n_mem;
        p.vdbe().add_op2(op::INTEGER, 0, reg_row_count);
    }
    let i_eph;
    let addr_open;
    let mut n_pk = 0i32;
    let mut i_pk = 0;
    let mut reg_key = 0;
    let mut n_key = 0;
    if n_change_from == 0 && tab.has_rowid() {
        p.vdbe().add_op3(op::NULL, 0, reg_row_set, reg_old_rowid);
        i_eph = p.n_tab;
        p.n_tab += 1;
        addr_open = p.vdbe().add_op3(op::OPEN_EPHEMERAL, i_eph, 0, reg_row_set);
    } else {
        n_pk = pk.as_ref().map_or(0, |k| i32::from(k.n_key_col));
        i_pk = p.n_mem + 1;
        p.n_mem += n_pk;
        p.n_mem += n_change_from as i32;
        p.n_mem += 1;
        reg_key = p.n_mem;
        let n_eph_col = n_pk + n_change_from as i32 + if is_view { n_col as i32 } else { 0 };
        if upsert.is_some() {
            i_eph = 0;
            addr_open = 0;
        } else {
            i_eph = p.n_tab;
            p.n_tab += 1;
            if pk.is_some() {
                p.vdbe().add_op3(op::NULL, 0, i_pk, i_pk + n_pk - 1);
            }
            addr_open = p.vdbe().add_op2(op::OPEN_EPHEMERAL, i_eph, n_eph_col);
            if let Some(k) = pk.as_ref() {
                if let Some(mut ki) = p.key_info_of_index(k) {
                    ki.n_all_field = n_eph_col as u16;
                    p.vdbe().append_p4(P4::KeyInfo(Arc::new(ki)));
                }
            }
            if n_change_from > 0 {
                update_from_select(
                    p,
                    i_eph,
                    pk.as_ref(),
                    &tab,
                    &changes,
                    &src,
                    where_.as_deref(),
                );
                if is_view {
                    i_data_cur = i_eph;
                }
            }
        }
    }
    let _ = addr_open;
    let mut e_one_pass = ONEPASS_OFF;
    let mut ai_cur_one_pass = [-1, -1];
    let mut b_finish_seek = true;
    let mut wi = None;
    if n_change_from > 0 {
        multi_write(p);
        n_key = n_pk;
        reg_key = i_pk;
    } else {
        let w = if upsert.is_some() {
            e_one_pass = ONEPASS_SINGLE;
            if let Some(w) = where_.as_deref_mut() {
                super::exprcode::if_false(p, w, label_break, super::codegen::JUMPIFNULL);
            }
            b_finish_seek = false;
            None
        } else {
            let mut flags = wf2::ONEPASS_DESIRED;
            if p.nested == 0
                && trig.is_empty()
                && has_fk == 0
                && !chng_key
                && !b_replace
                && where_.as_deref().map_or(true, |w| !w.has(ep::SUBQUERY))
            {
                flags |= wf2::ONEPASS_MULTIROW;
            }
            let w = match where_::where_begin(
                p,
                *src.clone(),
                where_.as_deref(),
                None,
                None,
                None,
                None,
                flags,
                i_idx_cur,
            ) {
                Ok(wi) => wi,
                Err(_) => return,
            };
            e_one_pass = w.e_one_pass;
            ai_cur_one_pass = w.ai_cur_one_pass;
            b_finish_seek = w.b_deferred_seek;
            if e_one_pass != ONEPASS_SINGLE {
                multi_write(p);
                if e_one_pass == ONEPASS_MULTI {
                    let c = ai_cur_one_pass[1];
                    if c >= 0 && c != i_data_cur && to_open[(c - i_base_cur) as usize] {
                        e_one_pass = ONEPASS_OFF;
                    }
                }
            }
            Some(w)
        };
        if tab.has_rowid() {
            p.vdbe().add_op2(op::ROWID, i_data_cur, reg_old_rowid);
            if e_one_pass == ONEPASS_OFF {
                p.n_mem += 1;
                reg_idx[n_idx] = p.n_mem;
                p.vdbe()
                    .add_op3(op::INSERT, i_eph, reg_row_set, reg_old_rowid);
            } else if addr_open != 0 {
                p.vdbe().change_to_noop(addr_open);
            }
        } else {
            let k = pk.as_ref().expect("a primary key");
            for i in 0..n_pk as usize {
                code_get_column_of_table(
                    p,
                    &tab,
                    i_data_cur,
                    i32::from(k.ai_column[i]),
                    i_pk + i as i32,
                );
            }
            if e_one_pass != ONEPASS_OFF {
                if addr_open != 0 {
                    p.vdbe().change_to_noop(addr_open);
                }
                n_key = n_pk;
                reg_key = i_pk;
            } else {
                let mut aff = where_::index_affinity_str(&tab, k);
                aff.truncate(n_pk as usize);
                p.vdbe()
                    .add_op4(op::MAKE_RECORD, i_pk, n_pk, reg_key, P4::Str(aff));
                p.vdbe()
                    .add_op4_int(op::IDX_INSERT, i_eph, reg_key, i_pk, n_pk);
            }
        }
        wi = w;
        if e_one_pass != ONEPASS_MULTI {
            if let Some(w) = wi.take() {
                where_::where_end(p, w);
            }
        }
    }
    let mut addr_top = 0;
    if upsert.is_none() {
        // Open the table and the indexes that change.
        if e_one_pass != ONEPASS_OFF {
            if ai_cur_one_pass[0] >= 0 {
                to_open[(ai_cur_one_pass[0] - i_base_cur) as usize] = false;
            }
            if ai_cur_one_pass[1] >= 0 {
                to_open[(ai_cur_one_pass[1] - i_base_cur) as usize] = false;
            }
        }
        let mut addr_once = 0;
        if e_one_pass == ONEPASS_MULTI && n_idx as i32 - i32::from(ai_cur_one_pass[1] >= 0) > 0 {
            addr_once = p.vdbe().add_op0(op::ONCE);
        }
        if !is_view {
            open_table_and_indices(p, &tab, op::OPEN_WRITE, 0, i_base_cur, Some(&to_open));
        }
        if addr_once != 0 {
            p.vdbe().jump_here_or_pop_inst(addr_once);
        }
        // The top of the loop.
        if e_one_pass != ONEPASS_OFF {
            if ai_cur_one_pass[0] != i_data_cur && ai_cur_one_pass[1] != i_data_cur {
                p.vdbe()
                    .add_op4_int(op::NOT_FOUND, i_data_cur, label_break, reg_key, n_key);
            }
            if e_one_pass != ONEPASS_SINGLE {
                label_continue = p.make_label();
            }
            let r = if pk.is_some() { reg_key } else { reg_old_rowid };
            p.vdbe().add_op2(op::IS_NULL, r, label_break);
        } else if pk.is_some() || n_change_from > 0 {
            label_continue = p.make_label();
            p.vdbe().add_op2(op::REWIND, i_eph, label_break);
            addr_top = p.current_addr();
            if n_change_from > 0 && is_view {
            } else if n_change_from > 0 {
                if pk.is_some() {
                    for i in 0..n_pk {
                        p.vdbe().add_op3(op::COLUMN, i_eph, i, i_pk + i);
                    }
                    p.vdbe()
                        .add_op4_int(op::NOT_FOUND, i_data_cur, label_continue, i_pk, n_pk);
                } else {
                    p.vdbe().add_op2(op::ROWID, i_eph, reg_old_rowid);
                    p.vdbe()
                        .add_op3(op::NOT_EXISTS, i_data_cur, label_continue, reg_old_rowid);
                }
            } else {
                p.vdbe().add_op2(op::ROW_DATA, i_eph, reg_key);
                p.vdbe()
                    .add_op4_int(op::NOT_FOUND, i_data_cur, label_continue, reg_key, 0);
            }
        } else {
            p.vdbe().add_op2(op::REWIND, i_eph, label_break);
            label_continue = p.make_label();
            addr_top = p.vdbe().add_op2(op::ROWID, i_eph, reg_old_rowid);
            p.vdbe()
                .add_op3(op::NOT_EXISTS, i_data_cur, label_continue, reg_old_rowid);
        }
    }
    // The new rowid.
    if chng_rowid {
        let i = i_rowid_expr.expect("the rowid");
        if n_change_from == 0 {
            let e = changes.a[i].expr.as_deref_mut().expect("an expression");
            expr_code(p, e, reg_new_rowid);
        } else {
            p.vdbe().add_op3(op::COLUMN, i_eph, i as i32, reg_new_rowid);
        }
        p.vdbe().add_op1(op::MUST_BE_INT, reg_new_rowid);
        p.may_abort();
    }
    // The old row, as far as needed.
    if chng_pk || !trig.is_empty() || has_fk > 0 {
        let fk_mask = if has_fk > 0 {
            super::fkey::fk_oldmask(p, &tab)
        } else {
            0
        };
        let oldmask = fk_mask
            | trigger_colmask(
                p,
                &trig,
                Some(&changes),
                false,
                TRIGGER_BOTH,
                &tab,
                on_error,
            );
        for i in 0..n_col {
            let k = i32::from(tab.column_to_storage(i as i16)) + reg_old;
            if oldmask == 0xffff_ffff
                || (i < 32 && oldmask & (1u32 << i) != 0)
                || tab.cols[i].col_flags & colflag::PRIMKEY != 0
            {
                code_get_column_of_table(p, &tab, i_data_cur, i as i32, k);
            } else {
                p.vdbe().add_op2(op::NULL, 0, k);
            }
        }
        if !chng_rowid && pk.is_none() {
            p.vdbe().add_op2(op::COPY, reg_old_rowid, reg_new_rowid);
        }
    }
    // The new row.
    let newmask = trigger_colmask(
        p,
        &trig,
        Some(&changes),
        true,
        TRIGGER_BEFORE,
        &tab,
        on_error,
    );
    let mut k = reg_new;
    #[allow(clippy::needless_range_loop)]
    for i in 0..n_col {
        if i as i32 == i32::from(tab.i_pkey) {
            p.vdbe().add_op2(op::NULL, 0, k);
        } else if tab.cols[i].col_flags & colflag::GENERATED != 0 {
            if tab.cols[i].col_flags & colflag::VIRTUAL != 0 {
                k -= 1;
            }
        } else {
            let j = xref[i];
            if j >= 0 && n_change_from > 0 {
                let n_off = if is_view { n_col as i32 } else { n_pk };
                p.vdbe().add_op3(op::COLUMN, i_eph, n_off + j, k);
            } else if j >= 0 {
                let e = changes.a[j as usize]
                    .expr
                    .as_deref_mut()
                    .expect("an expression");
                expr_code(p, e, k);
            } else if tmask & TRIGGER_BEFORE == 0 || i > 31 || newmask & (1u32 << i) != 0 {
                code_get_column_of_table(p, &tab, i_data_cur, i as i32, k);
                b_finish_seek = false;
            } else {
                p.vdbe().add_op2(op::NULL, 0, k);
            }
        }
        k += 1;
    }
    if tab.tab_flags & super::schema::tf::HAS_GENERATED != 0 {
        compute_generated_columns(p, reg_new, &tab);
    }
    // BEFORE triggers.
    if tmask & TRIGGER_BEFORE != 0 {
        super::insert::table_affinity(p, &tab, reg_new);
        code_row_trigger(
            p,
            &trig,
            tk::UPDATE,
            Some(&changes),
            TRIGGER_BEFORE,
            &tab,
            reg_old_rowid,
            on_error,
            label_continue,
        );
        if !is_view {
            // The trigger may have deleted the row, or changed it.
            if pk.is_some() {
                p.vdbe()
                    .add_op4_int(op::NOT_FOUND, i_data_cur, label_continue, reg_key, n_key);
            } else {
                p.vdbe()
                    .add_op3(op::NOT_EXISTS, i_data_cur, label_continue, reg_old_rowid);
            }
            let mut k = reg_new;
            #[allow(clippy::needless_range_loop)]
            for i in 0..n_col {
                if tab.cols[i].col_flags & colflag::GENERATED != 0 {
                    if tab.cols[i].col_flags & colflag::VIRTUAL != 0 {
                        k -= 1;
                    }
                } else if xref[i] < 0 && i as i32 != i32::from(tab.i_pkey) {
                    code_get_column_of_table(p, &tab, i_data_cur, i as i32, k);
                }
                k += 1;
            }
            if tab.tab_flags & super::schema::tf::HAS_GENERATED != 0 {
                compute_generated_columns(p, reg_new, &tab);
            }
        }
    }
    if !is_view {
        // Constraint checks.
        let replaced = generate_constraint_checks(
            p,
            &tab,
            &ConstraintChecks {
                reg_idx: &reg_idx,
                i_data_cur,
                i_idx_cur,
                reg_new_data: reg_new_rowid,
                reg_old_data: reg_old_rowid,
                pk_chng: chng_key,
                override_error: on_error,
                ignore_dest: label_continue,
                ai_chng: Some(&xref),
                upsert: None,
            },
        );
        if p.unsupported.is_some() {
            return;
        }
        if replaced || chng_key {
            if pk.is_some() {
                p.vdbe()
                    .add_op4_int(op::NOT_FOUND, i_data_cur, label_continue, reg_key, n_key);
            } else {
                p.vdbe()
                    .add_op3(op::NOT_EXISTS, i_data_cur, label_continue, reg_old_rowid);
            }
        }
        if has_fk > 0 {
            super::fkey::fk_check(p, &tab, reg_old_rowid, 0, Some(&xref), chng_key);
        }
        generate_row_index_delete(p, &tab, i_data_cur, i_idx_cur, Some(&reg_idx), -1);
        if b_finish_seek {
            p.vdbe().add_op1(op::FINISH_SEEK, i_data_cur);
        }
        if has_fk > 1 || chng_key {
            p.vdbe().add_op2(op::DELETE, i_data_cur, 0);
        }
        if has_fk > 0 {
            super::fkey::fk_check(p, &tab, 0, reg_new_rowid, Some(&xref), chng_key);
        }
        let flags = OPFLAG_ISUPDATE
            | if e_one_pass == ONEPASS_MULTI {
                OPFLAG_SAVEPOSITION
            } else {
                0
            };
        complete_insertion(
            p,
            &tab,
            i_data_cur,
            i_idx_cur,
            reg_new_rowid,
            &reg_idx,
            flags,
            false,
            false,
        );
        if has_fk > 0 {
            super::fkey::fk_actions(
                p,
                &tab,
                Some(&changes),
                reg_old_rowid,
                Some(&xref),
                chng_key,
            );
        }
    }
    if reg_row_count != 0 {
        p.vdbe().add_op2(op::ADD_IMM, reg_row_count, 1);
    }
    if !trig.is_empty() {
        code_row_trigger(
            p,
            &trig,
            tk::UPDATE,
            Some(&changes),
            TRIGGER_AFTER,
            &tab,
            reg_old_rowid,
            on_error,
            label_continue,
        );
    }
    // The end of the loop.
    if e_one_pass == ONEPASS_SINGLE {
    } else if e_one_pass == ONEPASS_MULTI {
        p.resolve_label(label_continue);
        where_::where_end(p, wi.take().expect("the loop"));
    } else {
        p.resolve_label(label_continue);
        p.vdbe().add_op2(op::NEXT, i_eph, addr_top);
    }
    p.resolve_label(label_break);
    if p.nested == 0 && p.trigger_tab.is_none() && upsert.is_none() {
        autoincrement_end(p);
    }
    if reg_row_count != 0 {
        code_change_count(p, reg_row_count, "rows updated");
    }
}

/// `updateVirtualTable`: UPDATE of a virtual table, which is an
/// `xUpdate` for each row, with its old rowid, its new rowid and every
/// column (those not changed read with `OPFLAG_NOCHNG`).
#[allow(clippy::too_many_arguments)]
fn update_virtual_table(
    p: &mut Parse,
    src: &SrcList,
    tab: &Table,
    changes: &ExprList,
    rowid: Option<&Expr>,
    xref: &[i32],
    where_: Option<&Expr>,
    on_error: u8,
) {
    let Some(vt) = super::vtab::get_vtable(p.db, tab) else {
        return;
    };
    let n_col = tab.cols.len();
    let n_arg = 2 + n_col as i32;
    let i_csr = src.a[0].i_cursor;
    let eph = p.n_tab;
    p.n_tab += 1;
    let addr = p.vdbe().add_op2(op::OPEN_EPHEMERAL, eph, n_arg);
    let reg_arg = p.n_mem + 1;
    p.n_mem += n_arg;
    let pk = tab
        .primary_key_index()
        .map(|i| tab.indexes[i].clone())
        .filter(|_| !tab.has_rowid());
    let mut wi = None;
    let e_one_pass;
    if src.a.len() > 1 {
        let row = if let Some(k) = &pk {
            let i_pk = k.ai_column[0] as usize;
            if xref[i_pk] >= 0 {
                changes.a[xref[i_pk] as usize]
                    .expr
                    .clone()
                    .expect("an expression")
            } else {
                expr_row_column(p, i_pk as i32)
            }
        } else if let Some(r) = rowid {
            Box::new(r.clone())
        } else {
            super::expr::p_expr(p, tk::ROW, None, None)
        };
        let mut list = super::expr::list_append(None, Some(row));
        for (i, &x) in xref.iter().enumerate().take(n_col) {
            let e = if x >= 0 {
                changes.a[x as usize].expr.clone().expect("an expression")
            } else {
                let mut e = expr_row_column(p, i as i32);
                e.op2 = crate::vdbe::exec::OPFLAG_NOCHNG as u8;
                e
            };
            list = super::expr::list_append(Some(list), Some(e));
        }
        update_from_select(p, eph, pk.as_ref(), tab, &list, src, where_);
        e_one_pass = ONEPASS_OFF;
    } else {
        p.n_mem += 1;
        let reg_rec = p.n_mem;
        p.n_mem += 1;
        let reg_rowid = p.n_mem;
        let w = where_::where_begin(
            p,
            src.clone(),
            where_,
            None,
            None,
            None,
            None,
            wf2::ONEPASS_DESIRED,
            0,
        );
        let Ok(w) = w else {
            return;
        };
        for (i, &x) in xref.iter().enumerate().take(n_col) {
            if x >= 0 {
                let mut e = changes.a[x as usize].expr.clone().expect("an expression");
                expr_code(p, &mut e, reg_arg + 2 + i as i32);
            } else {
                p.vdbe()
                    .add_op3(op::V_COLUMN, i_csr, i as i32, reg_arg + 2 + i as i32);
                p.vdbe().change_p5(crate::vdbe::exec::OPFLAG_NOCHNG);
            }
        }
        if let Some(k) = &pk {
            let i_pk = i32::from(k.ai_column[0]);
            p.vdbe().add_op3(op::V_COLUMN, i_csr, i_pk, reg_arg);
            p.vdbe()
                .add_op2(op::S_COPY, reg_arg + 2 + i_pk, reg_arg + 1);
        } else {
            p.vdbe().add_op2(op::ROWID, i_csr, reg_arg);
            if let Some(r) = rowid {
                let mut r = Box::new(r.clone());
                expr_code(p, &mut r, reg_arg + 1);
            } else {
                p.vdbe().add_op2(op::ROWID, i_csr, reg_arg + 1);
            }
        }
        e_one_pass = w.e_one_pass;
        if e_one_pass != ONEPASS_OFF {
            p.vdbe().change_to_noop(addr);
            p.vdbe().add_op1(op::CLOSE, i_csr);
        } else {
            multi_write(p);
            p.vdbe().add_op3(op::MAKE_RECORD, reg_arg, n_arg, reg_rec);
            p.vdbe().add_op2(op::NEW_ROWID, eph, reg_rowid);
            p.vdbe().add_op3(op::INSERT, eph, reg_rec, reg_rowid);
        }
        wi = Some(w);
    }
    let mut addr_top = 0;
    if e_one_pass == ONEPASS_OFF {
        if let Some(w) = wi.take() {
            where_::where_end(p, w);
        }
        addr_top = p.vdbe().add_op1(op::REWIND, eph);
        for i in 0..n_arg {
            p.vdbe().add_op3(op::COLUMN, eph, i, reg_arg + i);
        }
    }
    super::vtab::make_writable(p, &vt);
    p.vdbe()
        .add_op4(op::V_UPDATE, 0, n_arg, reg_arg, P4::Vtab(vt));
    p.vdbe().change_p5(u16::from(if on_error == oe::DEFAULT {
        oe::ABORT
    } else {
        on_error
    }));
    p.may_abort();
    if e_one_pass == ONEPASS_OFF {
        p.vdbe().add_op2(op::NEXT, eph, addr_top + 1);
        p.vdbe().jump_here(addr_top);
        p.vdbe().add_op2(op::CLOSE, eph, 0);
    } else if let Some(w) = wi.take() {
        where_::where_end(p, w);
    }
}
