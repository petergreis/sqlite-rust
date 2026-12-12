//! DELETE (`delete.c`): `sqlite3DeleteFrom` and the code that removes a
//! row and its index entries, which INSERT and UPDATE use too.
//!
//! Not yet: virtual tables (Phase 8).

use super::ast::oe;
use super::ast::{Expr, SrcList, TabRef};
use super::codegen::JUMPIFNULL;
use super::exprcode::{code_get_column_of_table, if_false_dup};
use super::parse::Parse;
use super::resolve::{ncf, NameCtx, Resolver};
use super::schema::{Index, Table, Trigger, TRIGGER_AFTER, TRIGGER_BEFORE, XN_EXPR};
use super::tk;
use super::trigger_code::{code_row_trigger, trigger_colmask, triggers_exist, TRIGGER_BOTH};
use super::where_::{self, wf2, ONEPASS_MULTI, ONEPASS_OFF, ONEPASS_SINGLE};
use crate::connection::flags as cflags;
use crate::vdbe::exec::{OPFLAG_NCHANGE, OPFLAG_SAVEPOSITION};
use crate::vdbe::opcodes::op;
use crate::vdbe::program::{SchemaObject, P4};
use std::sync::Arc;

/// `OPFLAG_AUXDELETE`
pub const OPFLAG_AUXDELETE: u16 = 0x04;

/// `sqlite3SrcListLookup`: the table of the first FROM term, which it
/// now refers to; `None` (with an error) if there is none or its INDEXED
/// BY names no index.
pub fn src_list_lookup(p: &mut Parse, src: &mut SrcList) -> Option<Table> {
    let it = &src.a[0];
    let (i_db, name) = super::build::locate_table_item(p, 0, it)?;
    let tab = p.db.located_table(i_db, &name).cloned()?;
    let it = &mut src.a[0];
    it.tab = Some(TabRef::Schema { i_db, name });
    it.fg.not_cte = true;
    if it.fg.is_indexed_by {
        let it = src.a[0].clone();
        if super::select_prep::indexed_by_lookup(p, &it) {
            return None;
        }
    }
    Some(tab)
}

/// `sqlite3CodeChangeCount`: the row of the number of rows changed.
pub fn code_change_count(p: &mut Parse, reg_counter: i32, col_name: &str) {
    p.vdbe().add_op0(op::FK_CHECK);
    p.vdbe().add_op2(op::RESULT_ROW, reg_counter, 1);
    p.vdbe().set_num_cols(1);
    p.vdbe().set_col_name(
        0,
        crate::vdbe::api::colname::NAME,
        col_name.as_bytes().to_vec(),
    );
}

/// `vtabIsReadOnly`
fn vtab_is_read_only(p: &mut Parse, tab: &Table) -> bool {
    let Some(vt) = super::vtab::get_vtable(p.db, tab) else {
        return true;
    };
    if !vt.lock().is_ok_and(|x| x.writable()) {
        return true;
    }
    if (p.trigger_tab.is_some() || p.prep_flags & crate::vdbe::api::prep::FROM_DDL != 0)
        && vt.e_vtab_risk > u8::from(p.db.flags & cflags::TRUSTED_SCHEMA != 0)
    {
        p.error_msg(format!(
            "unsafe use of virtual table \"{}\"",
            crate::util::bstr::bstr(&tab.name)
        ));
    }
    false
}

/// `tabIsReadOnly`
fn tab_is_read_only(p: &mut Parse, tab: &Table) -> bool {
    use super::schema::tf;
    if tab.is_virtual() {
        return vtab_is_read_only(p, tab);
    }
    if tab.tab_flags & (tf::READONLY | tf::SHADOW) == 0 {
        return false;
    }
    if tab.tab_flags & tf::READONLY != 0 {
        return !super::build::writable_schema(p.db) && p.nested == 0;
    }
    super::vtab::read_only_shadow_tables(p.db)
}

/// `sqlite3IsReadOnly` (`has_trigger`: an INSTEAD OF trigger could do
/// the change).  True, with an error, if `tab` cannot be changed.
pub fn is_read_only(p: &mut Parse, tab: &Table, has_trigger: bool) -> bool {
    if tab_is_read_only(p, tab) {
        p.error_msg(format!(
            "table {} may not be modified",
            crate::util::bstr::bstr(&tab.name)
        ));
        return true;
    }
    if tab.is_view() && !has_trigger {
        p.error_msg(format!(
            "cannot modify {} because it is a view",
            crate::util::bstr::bstr(&tab.name)
        ));
        return true;
    }
    false
}

/// `sqlite3FkRequired` for a DELETE (`aChange` and `chngRowid` zero):
/// whether foreign keys are on and `tab` is a child or a parent.
pub fn fk_required_for_delete(p: &Parse, tab: &Table) -> bool {
    if p.db.flags & cflags::FOREIGN_KEYS == 0 || !tab.is_ordinary() {
        return false;
    }
    if !tab.fkeys().is_empty() {
        return true;
    }
    p.db.dbs[tab.i_db]
        .schema
        .fkey_hash
        .find(&tab.name)
        .is_some_and(|v| !v.is_empty())
}

/// `sqlite3OpenTableAndIndices`: opens the table and its indexes (those
/// `to_open` marks, if given) from cursor `i_base` (or the next free one
/// if negative).  Returns the number of indexes, the data cursor and the
/// first index cursor.
pub fn open_table_and_indices(
    p: &mut Parse,
    tab: &Table,
    opcode: u8,
    p5: u16,
    i_base: i32,
    to_open: Option<&[bool]>,
) -> (usize, i32, i32) {
    if tab.is_virtual() {
        // (Nothing to open; the cursors returned are not valid ones.)
        return (0, -999, -999);
    }
    let i_db = tab.i_db;
    let mut i_base = if i_base < 0 { p.n_tab } else { i_base };
    let mut i_data_cur = i_base;
    i_base += 1;
    if tab.has_rowid() && to_open.map_or(true, |a| a[0]) {
        p.open_table(i_data_cur, i_db, tab, opcode);
    } else {
        p.table_lock(i_db, tab.tnum, opcode == op::OPEN_WRITE, &tab.name);
    }
    let i_idx_cur = i_base;
    let mut p5 = p5;
    for (i, ix) in tab.indexes.iter().enumerate() {
        let cur = i_base;
        i_base += 1;
        if ix.is_primary_key() && !tab.has_rowid() {
            i_data_cur = cur;
            p5 = 0;
        }
        if to_open.map_or(true, |a| a[i + 1]) {
            p.vdbe().add_op3(opcode, cur, ix.tnum as i32, i_db as i32);
            p.set_p4_key_info(ix);
            p.vdbe().change_p5(p5);
            p.vdbe().comment(ix.name.clone());
        }
    }
    if i_base > p.n_tab {
        p.n_tab = i_base;
    }
    (tab.indexes.len(), i_data_cur, i_idx_cur)
}

/// `sqlite3BeginWriteOperation`
pub fn begin_write_operation(p: &mut Parse, set_statement: bool, i_db: usize) {
    p.code_verify_schema(i_db);
    p.write_mask |= 1u32 << i_db;
    p.is_multi_write |= set_statement;
}

/// `sqlite3MultiWrite`
pub fn multi_write(p: &mut Parse) {
    p.is_multi_write = true;
}

/// `sqlite3DeleteFrom`
pub fn delete_from(p: &mut Parse, src: Option<Box<SrcList>>, where_: Option<Box<Expr>>) {
    // (sqlite3AuthContextPush for a view; Pop at delete_from_cleanup.)
    let saved = p.auth_context.clone();
    delete_from_body(p, src, where_);
    p.auth_context = saved;
}

#[allow(clippy::too_many_lines)]
fn delete_from_body(p: &mut Parse, src: Option<Box<SrcList>>, where_: Option<Box<Expr>>) {
    if p.n_err > 0 {
        return;
    }
    let Some(mut src) = src else { return };
    let mut where_ = where_;
    let Some(tab) = src_list_lookup(p, &mut src) else {
        return;
    };
    let (trig, _) = triggers_exist(p, &tab, tk::DELETE, None);
    let has_trigger = !trig.is_empty();
    let is_view = tab.is_view();
    let mut b_complex = has_trigger || super::fkey::fk_required(p, &tab, None, false) > 0;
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
    let i_db = tab.i_db;
    let z_db = p.db.dbs[i_db].name.clone().into_bytes();
    let rcauth = super::auth::auth_check(
        p,
        super::auth::action::DELETE,
        Some(&tab.name),
        None,
        Some(&z_db),
    );
    if rcauth == super::auth::DENY {
        return;
    }
    let i_tab_cur = p.n_tab;
    src.a[0].i_cursor = i_tab_cur;
    p.n_tab += 1 + tab.indexes.len() as i32;
    if is_view {
        p.auth_context = Some(tab.name.clone());
    }
    p.vdbe();
    if p.nested == 0 {
        p.vdbe().change_cnt_on = true;
    }
    begin_write_operation(p, b_complex, i_db);
    if is_view {
        materialize_view(p, &tab, where_.as_deref(), i_tab_cur);
    }
    // Resolve the names of the WHERE clause.
    let mut r = Resolver {
        p,
        stack: vec![NameCtx {
            src: Some(src),
            ..Default::default()
        }],
    };
    if r.resolve_expr_names(where_.as_deref_mut()) {
        return;
    }
    let nc = r.stack.pop().expect("the context");
    let p = r.p;
    let src = nc.src.expect("the FROM clause");
    let mut mem_cnt = 0;
    if p.db.flags & cflags::COUNT_ROWS != 0
        && p.nested == 0
        && p.trigger_tab.is_none()
        && !p.b_returning
    {
        p.n_mem += 1;
        mem_cnt = p.n_mem;
        p.vdbe().add_op2(op::INTEGER, 0, mem_cnt);
    }
    if rcauth == super::auth::OK && where_.is_none() && !b_complex && !tab.is_virtual() {
        // The truncate optimization (not when the authorizer said to
        // ignore the DELETE: then the rows go one by one).
        p.table_lock(i_db, tab.tnum, true, &tab.name);
        let cnt = if mem_cnt != 0 { mem_cnt } else { -1 };
        if tab.has_rowid() {
            p.vdbe().add_op4(
                op::CLEAR,
                tab.tnum as i32,
                i_db as i32,
                cnt,
                P4::Str(tab.name.clone()),
            );
        }
        for ix in &tab.indexes {
            if ix.is_primary_key() && !tab.has_rowid() {
                p.vdbe()
                    .add_op3(op::CLEAR, ix.tnum as i32, i_db as i32, cnt);
            } else {
                p.vdbe().add_op2(op::CLEAR, ix.tnum as i32, i_db as i32);
            }
        }
    } else {
        if nc.nc_flags & ncf::SUBQUERY != 0 {
            b_complex = true;
        }
        let wcf = wf2::ONEPASS_DESIRED
            | wf2::DUPLICATES_OK
            | if b_complex { 0 } else { wf2::ONEPASS_MULTIROW };
        let pk: Option<Index>;
        let mut n_pk: i32 = 1;
        let mut i_pk = 0;
        let mut i_eph_cur = 0;
        let mut i_row_set = 0;
        let mut addr_eph_open = 0;
        if tab.has_rowid() {
            pk = None;
            p.n_mem += 1;
            i_row_set = p.n_mem;
            p.vdbe().add_op2(op::NULL, 0, i_row_set);
        } else {
            let k = tab.indexes[tab.primary_key_index().expect("a primary key")].clone();
            n_pk = i32::from(k.n_key_col);
            i_pk = p.n_mem + 1;
            p.n_mem += n_pk;
            i_eph_cur = p.n_tab;
            p.n_tab += 1;
            addr_eph_open = p.vdbe().add_op2(op::OPEN_EPHEMERAL, i_eph_cur, n_pk);
            p.set_p4_key_info(&k);
            pk = Some(k);
        }
        let r = where_::where_begin(
            p,
            *src,
            where_.as_deref(),
            None,
            None,
            None,
            None,
            wcf,
            i_tab_cur + 1,
        );
        let wi = match r {
            Ok(wi) => wi,
            Err(_) => return,
        };
        let e_one_pass = wi.e_one_pass;
        let ai_cur_one_pass = wi.ai_cur_one_pass;
        if e_one_pass != ONEPASS_SINGLE {
            multi_write(p);
        }
        if wi.b_deferred_seek {
            p.vdbe().add_op1(op::FINISH_SEEK, i_tab_cur);
        }
        if mem_cnt != 0 {
            p.vdbe().add_op2(op::ADD_IMM, mem_cnt, 1);
        }
        let mut i_key;
        if let Some(k) = &pk {
            for i in 0..n_pk as usize {
                code_get_column_of_table(
                    p,
                    &tab,
                    i_tab_cur,
                    i32::from(k.ai_column[i]),
                    i_pk + i as i32,
                );
            }
            i_key = i_pk;
        } else {
            p.n_mem += 1;
            i_key = p.n_mem;
            code_get_column_of_table(p, &tab, i_tab_cur, -1, i_key);
        }
        let n_key;
        let mut to_open: Vec<bool> = Vec::new();
        let mut addr_bypass = 0;
        let mut wi = Some(wi);
        if e_one_pass != ONEPASS_OFF {
            n_key = n_pk;
            let n_idx = tab.indexes.len();
            to_open = vec![true; n_idx + 2];
            to_open[n_idx + 1] = false;
            if ai_cur_one_pass[0] >= 0 {
                to_open[(ai_cur_one_pass[0] - i_tab_cur) as usize] = false;
            }
            if ai_cur_one_pass[1] >= 0 {
                to_open[(ai_cur_one_pass[1] - i_tab_cur) as usize] = false;
            }
            if addr_eph_open != 0 {
                p.vdbe().change_to_noop(addr_eph_open);
            }
            addr_bypass = p.make_label();
        } else {
            if let Some(k) = &pk {
                p.n_mem += 1;
                i_key = p.n_mem;
                n_key = 0;
                let mut aff = where_::index_affinity_str(&tab, k);
                aff.truncate(n_pk as usize);
                p.vdbe()
                    .add_op4(op::MAKE_RECORD, i_pk, n_pk, i_key, P4::Str(aff));
                p.vdbe()
                    .add_op4_int(op::IDX_INSERT, i_eph_cur, i_key, i_pk, n_pk);
            } else {
                n_key = 1;
                p.vdbe().add_op2(op::ROW_SET_ADD, i_row_set, i_key);
            }
            where_::where_end(p, wi.take().expect("the loop"));
        }
        // Open the table and its indexes for writing (unless it is a
        // view, whose rows are in the table `i_tab_cur` now).
        let (mut i_data_cur, mut i_idx_cur) = (i_tab_cur, i_tab_cur);
        if !is_view {
            let mut i_addr_once = 0;
            if e_one_pass == ONEPASS_MULTI {
                i_addr_once = p.vdbe().add_op0(op::ONCE);
            }
            let (_, d, x) = open_table_and_indices(
                p,
                &tab,
                op::OPEN_WRITE,
                where_::OPFLAG_FORDELETE,
                i_tab_cur,
                if to_open.is_empty() {
                    None
                } else {
                    Some(&to_open)
                },
            );
            (i_data_cur, i_idx_cur) = (d, x);
            if e_one_pass == ONEPASS_MULTI {
                p.vdbe().jump_here_or_pop_inst(i_addr_once);
            }
        }
        let mut addr_loop = 0;
        if e_one_pass != ONEPASS_OFF {
            if !tab.is_virtual() && to_open[(i_data_cur - i_tab_cur) as usize] {
                p.vdbe()
                    .add_op4_int(op::NOT_FOUND, i_data_cur, addr_bypass, i_key, n_key);
            }
        } else if pk.is_some() {
            addr_loop = p.vdbe().add_op2(op::REWIND, i_eph_cur, 0);
            if tab.is_virtual() {
                p.vdbe().add_op3(op::COLUMN, i_eph_cur, 0, i_key);
            } else {
                p.vdbe().add_op2(op::ROW_DATA, i_eph_cur, i_key);
            }
        } else {
            addr_loop = p.vdbe().add_op3(op::ROW_SET_READ, i_row_set, 0, i_key);
        }
        if tab.is_virtual() {
            let vt = super::vtab::get_vtable(p.db, &tab).expect("a connected table");
            super::vtab::make_writable(p, &vt);
            p.may_abort();
            if e_one_pass == ONEPASS_SINGLE {
                p.vdbe().add_op1(op::CLOSE, i_tab_cur);
                if p.trigger_tab.is_none() {
                    p.is_multi_write = false;
                }
            }
            p.vdbe().add_op4(op::V_UPDATE, 0, 1, i_key, P4::Vtab(vt));
            p.vdbe().change_p5(u16::from(oe::ABORT));
        } else {
            let count = p.nested == 0;
            generate_row_delete(
                p,
                &tab,
                &trig,
                i_data_cur,
                i_idx_cur,
                i_key,
                n_key,
                count,
                oe::DEFAULT,
                e_one_pass,
                ai_cur_one_pass[1],
            );
        }
        if e_one_pass != ONEPASS_OFF {
            p.resolve_label(addr_bypass);
            where_::where_end(p, wi.take().expect("the loop"));
        } else if pk.is_some() {
            p.vdbe().add_op2(op::NEXT, i_eph_cur, addr_loop + 1);
            p.vdbe().jump_here(addr_loop);
        } else {
            p.vdbe().goto(addr_loop);
            p.vdbe().jump_here(addr_loop);
        }
    }
    if p.nested == 0 && p.trigger_tab.is_none() {
        super::insert::autoincrement_end(p);
    }
    if mem_cnt != 0 {
        code_change_count(p, mem_cnt, "rows deleted");
    }
}

/// `sqlite3MaterializeView`: fills the table `i_cur` with the rows of
/// view `view` that `where_` selects.
pub fn materialize_view(p: &mut Parse, view: &Table, where_: Option<&Expr>, i_cur: i32) {
    let Some(mut from) = super::select::src_list_append(p, None, None, None) else {
        return;
    };
    from.a[0].z_name = Some(view.name.clone());
    from.a[0].u4 = super::ast::SrcU4::Database(p.db.dbs[view.i_db].name.as_bytes().to_vec());
    let mut sel = super::select::select_new(
        p,
        None,
        Some(from),
        where_.map(|w| Box::new(w.clone())),
        None,
        None,
        None,
        super::ast::sf::INCLUDE_HIDDEN,
        None,
    );
    let mut dest = super::selectcode::SelectDest::new(super::selectcode::srt::EPHEM_TAB, i_cur);
    super::selectcode::select_code(p, &mut sel, &mut dest);
}

/// `sqlite3GenerateRowDelete` (no foreign keys yet): deletes the row
/// whose key is in `i_pk`, firing the triggers of `trig` (with conflict
/// rule `onconf`).
#[allow(clippy::too_many_arguments)]
pub fn generate_row_delete(
    p: &mut Parse,
    tab: &Table,
    trig: &[Trigger],
    i_data_cur: i32,
    i_idx_cur: i32,
    i_pk: i32,
    n_pk: i32,
    count: bool,
    onconf: u8,
    e_mode: u8,
    i_idx_no_seek: i32,
) {
    let mut i_idx_no_seek = i_idx_no_seek;
    let i_label = p.make_label();
    let op_seek = if tab.has_rowid() {
        op::NOT_EXISTS
    } else {
        op::NOT_FOUND
    };
    if e_mode == ONEPASS_OFF {
        p.vdbe()
            .add_op4_int(op_seek, i_data_cur, i_label, i_pk, n_pk);
    }
    let mut i_old = 0;
    if super::fkey::fk_required(p, tab, None, false) > 0 || !trig.is_empty() {
        let mut mask = trigger_colmask(p, trig, None, false, TRIGGER_BOTH, tab, onconf);
        mask |= super::fkey::fk_oldmask(p, tab);
        i_old = p.n_mem + 1;
        p.n_mem += 1 + tab.cols.len() as i32;
        p.vdbe().add_op2(op::COPY, i_pk, i_old);
        for i_col in 0..tab.cols.len() {
            if mask == 0xffff_ffff || (i_col <= 31 && mask & (1u32 << i_col) != 0) {
                let kk = i32::from(tab.column_to_storage(i_col as i16));
                code_get_column_of_table(p, tab, i_data_cur, i_col as i32, i_old + kk + 1);
            }
        }
        let addr_start = p.current_addr();
        code_row_trigger(
            p,
            trig,
            tk::DELETE,
            None,
            TRIGGER_BEFORE,
            tab,
            i_old,
            onconf,
            i_label,
        );
        if addr_start < p.current_addr() {
            p.vdbe()
                .add_op4_int(op_seek, i_data_cur, i_label, i_pk, n_pk);
            i_idx_no_seek = -1;
        }
        super::fkey::fk_check(p, tab, i_old, 0, None, false);
    }
    if !tab.is_view() {
        let mut p5 = 0;
        generate_row_index_delete(p, tab, i_data_cur, i_idx_cur, None, i_idx_no_seek);
        p.vdbe().add_op2(
            op::DELETE,
            i_data_cur,
            if count { i32::from(OPFLAG_NCHANGE) } else { 0 },
        );
        if p.nested == 0 || crate::util::strings::str_icmp(&tab.name, b"sqlite_stat1") == 0 {
            p.vdbe().append_p4(P4::Table(Arc::new(SchemaObject {
                name: String::from_utf8_lossy(&tab.name).into_owned(),
                has_rowid: tab.has_rowid(),
                cols: Vec::new(),
            })));
        }
        if e_mode != ONEPASS_OFF {
            p.vdbe().change_p5(OPFLAG_AUXDELETE);
        }
        if i_idx_no_seek >= 0 && i_idx_no_seek != i_data_cur {
            p.vdbe().add_op1(op::DELETE, i_idx_no_seek);
        }
        if e_mode == ONEPASS_MULTI {
            p5 |= OPFLAG_SAVEPOSITION;
        }
        p.vdbe().change_p5(p5);
    }
    super::fkey::fk_actions(p, tab, None, i_old, None, false);
    if !trig.is_empty() {
        code_row_trigger(
            p,
            trig,
            tk::DELETE,
            None,
            TRIGGER_AFTER,
            tab,
            i_old,
            onconf,
            i_label,
        );
    }
    p.resolve_label(i_label);
}

/// `sqlite3GenerateRowIndexDelete`: deletes the index entries of the row
/// (only those `reg_idx` marks, if given).
pub fn generate_row_index_delete(
    p: &mut Parse,
    tab: &Table,
    i_data_cur: i32,
    i_idx_cur: i32,
    reg_idx: Option<&[i32]>,
    i_idx_no_seek: i32,
) {
    let mut r1 = -1;
    let mut prior: Option<usize> = None;
    for (i, ix) in tab.indexes.iter().enumerate() {
        if reg_idx.is_some_and(|a| a[i] == 0) {
            continue;
        }
        if !tab.has_rowid() && ix.is_primary_key() {
            continue;
        }
        if i_idx_cur + i as i32 == i_idx_no_seek {
            continue;
        }
        let (r, part_label) = generate_index_key(
            p,
            tab,
            ix,
            i_data_cur,
            0,
            true,
            true,
            prior.map(|k| &tab.indexes[k]),
            r1,
        );
        r1 = r;
        let p3 = if ix.b_has_expr {
            reg_idx.map_or(0, |a| a[i])
        } else {
            0
        };
        p.vdbe()
            .add_op3(op::IDX_DELETE, i_idx_cur + i as i32, r1, p3);
        p.vdbe().change_p4(
            -1,
            P4::Index(Arc::new(SchemaObject {
                name: String::from_utf8_lossy(&ix.name).into_owned(),
                has_rowid: tab.has_rowid(),
                cols: Vec::new(),
            })),
        );
        p.vdbe().change_p5(if ix.uniq_not_null {
            ix.n_key_col
        } else {
            ix.n_column
        });
        resolve_part_idx_label(p, part_label);
        prior = Some(i);
    }
}

/// `sqlite3GenerateIndexKey`: the key of `ix` for the row of `i_data_cur`
/// (a prefix that is unique, if `prefix_only`), in registers, and made
/// into a record in `reg_out` if that is not 0.  With `part_label`, a
/// partial index's WHERE is tested first and the second value is the
/// label to resolve after the code for the key (0 if none).  The columns
/// `prior` (an index whose key is in `reg_prior`) shares are not coded
/// again.
#[allow(clippy::too_many_arguments)]
pub fn generate_index_key(
    p: &mut Parse,
    tab: &Table,
    ix: &Index,
    i_data_cur: i32,
    reg_out: i32,
    prefix_only: bool,
    part_label: bool,
    prior: Option<&Index>,
    reg_prior: i32,
) -> (i32, i32) {
    let mut prior = prior;
    let mut label = 0;
    if part_label {
        if let Some(w) = ix.part_idx_where.as_deref() {
            label = p.make_label();
            p.i_self_tab = i_data_cur + 1;
            let mut w = w.clone();
            super::exprcode::owner_to_schema(&mut w, tab);
            p.owner_tabs.push(tab.clone());
            if_false_dup(p, &w, label, JUMPIFNULL);
            p.owner_tabs.pop();
            p.i_self_tab = 0;
            prior = None;
        }
    }
    let n_col = if prefix_only && ix.uniq_not_null {
        i32::from(ix.n_key_col)
    } else {
        i32::from(ix.n_column)
    };
    let reg_base = p.get_temp_range(n_col);
    if prior.is_some_and(|pr| reg_base != reg_prior || pr.part_idx_where.is_some()) {
        prior = None;
    }
    for j in 0..n_col as usize {
        if let Some(pr) = prior {
            if pr.ai_column[j] == ix.ai_column[j] && pr.ai_column[j] != XN_EXPR {
                continue;
            }
        }
        super::wherecode::load_index_column(p, tab, ix, i_data_cur, j, reg_base + j as i32);
        if ix.ai_column[j] >= 0 {
            p.vdbe().delete_prior_opcode(op::REAL_AFFINITY);
        }
    }
    if reg_out != 0 {
        p.vdbe().add_op3(op::MAKE_RECORD, reg_base, n_col, reg_out);
    }
    p.release_temp_range(reg_base, n_col);
    (reg_base, label)
}

/// `sqlite3ResolvePartIdxLabel`
pub fn resolve_part_idx_label(p: &mut Parse, label: i32) {
    if label != 0 {
        p.resolve_label(label);
    }
}
