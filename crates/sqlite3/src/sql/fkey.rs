//! Foreign keys (`fkey.c`): the checks of rows added to and removed from
//! child and parent tables, and the ON DELETE / ON UPDATE actions, coded
//! as trigger programs.
//!
//! C links a table's foreign keys newest first (`pNextFrom`); the port
//! keeps them in a vector oldest first, so they are walked backwards.  A
//! table's children are the chains of the schema's `fkeyHash`.

// (The loops index several parallel arrays, as C's do; a missing parent
// index is an error already reported, hence the unit error.)
#![allow(clippy::needless_range_loop, clippy::result_unit_err)]

use super::ast::{ep, oe, Expr, ExprList, ExprY, SrcList, SrcU4, TabRef};
use super::expr::{expr_and, p_expr};
use super::parse::Parse;
use super::resolve::{NameCtx, Resolver};
use super::schema::{colflag, FKey, Table, Trigger, TriggerStep};
use super::tk;
use crate::connection::flags as cflags;
use crate::error::ErrorCode;
use crate::util::bstr::bstr;
use crate::util::strings::str_icmp;
use crate::vdbe::opcodes::op;
use crate::vdbe::program::P4;

/// `SQLITE_FkNoAction`
const FK_NO_ACTION: u64 = 0x0008 << 32;
/// `P5_ConstraintFK`
const P5_CONSTRAINT_FK: u16 = 4;

/// `COLUMN_MASK`
fn column_mask(x: i32) -> u32 {
    if x > 31 {
        0xffff_ffff
    } else {
        1u32 << x
    }
}

/// `sqlite3FkReferences`: the foreign keys whose parent is `tab`, as
/// (child table, position in its list).
pub fn fk_references(p: &Parse, tab: &Table) -> Vec<(Vec<u8>, usize)> {
    p.db.dbs[tab.i_db]
        .schema
        .fkey_hash
        .find(&tab.name)
        .cloned()
        .unwrap_or_default()
}

/// A child table of `tab` and its foreign key.
fn child_fkey(p: &Parse, i_db: usize, child: &[u8], pos: usize) -> Option<(Table, FKey)> {
    let t = p.db.dbs[i_db].schema.tbl_hash.find(child)?.clone();
    let fk = t.fkeys().get(pos)?.clone();
    Some((t, fk))
}

/// `%w`: doubled double quotes.
fn w(z: &[u8]) -> String {
    bstr(z).replace('"', "\"\"")
}

/// `sqlite3FkLocateIndex`: the unique index of `parent` the foreign key
/// `fk` of `from` refers to (`None`: the INTEGER PRIMARY KEY), and for a
/// key of more than one column the child column of each index column.
/// `Err` (with an error, unless triggers are off) if there is none.
#[allow(clippy::type_complexity)]
pub fn locate_index(
    p: &mut Parse,
    parent: &Table,
    fk: &FKey,
    want_cols: bool,
) -> Result<(Option<usize>, Option<Vec<i32>>), ()> {
    let n_col = fk.cols.len();
    let z_key = fk.cols[0].1.as_deref();
    if n_col == 1 && parent.i_pkey >= 0 {
        match z_key {
            None => return Ok((None, None)),
            Some(k) => {
                if str_icmp(&parent.cols[parent.i_pkey as usize].name, k) == 0 {
                    return Ok((None, None));
                }
            }
        }
    }
    let mut ai_col: Option<Vec<i32>> = (n_col > 1 && want_cols).then(|| vec![0; n_col]);
    let mut found = None;
    for (k, ix) in parent.indexes.iter().enumerate() {
        if usize::from(ix.n_key_col) != n_col || !ix.is_unique() || ix.part_idx_where.is_some() {
            continue;
        }
        match z_key {
            None => {
                if ix.is_primary_key() {
                    if let Some(a) = ai_col.as_mut() {
                        for i in 0..n_col {
                            a[i] = fk.cols[i].0;
                        }
                    }
                    found = Some(k);
                    break;
                }
            }
            Some(_) => {
                let mut i = 0;
                while i < n_col {
                    let i_col = ix.ai_column[i];
                    if i_col < 0 {
                        break;
                    }
                    let dflt = super::schema::column_coll(&parent.cols[i_col as usize])
                        .unwrap_or(b"BINARY");
                    if str_icmp(&ix.coll[i], dflt) != 0 {
                        break;
                    }
                    let z_idx_col = &parent.cols[i_col as usize].name;
                    let mut j = 0;
                    while j < n_col {
                        if fk.cols[j]
                            .1
                            .as_deref()
                            .is_some_and(|c| str_icmp(c, z_idx_col) == 0)
                        {
                            if let Some(a) = ai_col.as_mut() {
                                a[i] = fk.cols[j].0;
                            }
                            break;
                        }
                        j += 1;
                    }
                    if j == n_col {
                        break;
                    }
                    i += 1;
                }
                if i == n_col {
                    found = Some(k);
                    break;
                }
            }
        }
    }
    match found {
        Some(k) => Ok((Some(k), ai_col)),
        None => {
            if !p.disable_triggers {
                p.error_msg(format!(
                    "foreign key mismatch - \"{}\" referencing \"{}\"",
                    w(&fk.from),
                    w(&fk.to)
                ));
            }
            Err(())
        }
    }
}

/// Whether a constraint failure should halt at once (an immediate
/// constraint in a single-row statement).
fn immediate(p: &Parse, fk: &FKey) -> bool {
    fk.is_deferred == 0
        && p.db.flags & cflags::DEFER_FKS == 0
        && p.sub_depth == 0
        && !p.is_multi_write
}

/// `fkLookupParent`
#[allow(clippy::too_many_arguments)]
fn lookup_parent(
    p: &mut Parse,
    i_db: usize,
    tab: &Table,
    idx: Option<usize>,
    fk: &FKey,
    from: &Table,
    ai_col: &[i32],
    reg_data: i32,
    n_incr: i32,
    is_ignore: bool,
) {
    let i_cur = p.n_tab - 1;
    let i_ok = p.make_label();
    if immediate(p, fk) && p.explain_always {
        p.vdbe().add_op0(op::ABORTABLE);
    }
    if n_incr < 0 {
        p.vdbe()
            .add_op2(op::FK_IF_ZERO, i32::from(fk.is_deferred), i_ok);
    }
    let same = tab.name == from.name && tab.i_db == from.i_db;
    for &c in ai_col.iter().take(fk.cols.len()) {
        let i_reg = i32::from(from.column_to_storage(c as i16)) + reg_data + 1;
        p.vdbe().add_op2(op::IS_NULL, i_reg, i_ok);
    }
    if !is_ignore {
        match idx {
            None => {
                let reg_temp = p.get_temp_reg();
                let r = i32::from(from.column_to_storage(ai_col[0] as i16)) + 1 + reg_data;
                p.vdbe().add_op2(op::S_COPY, r, reg_temp);
                let must = p.vdbe().add_op2(op::MUST_BE_INT, reg_temp, 0);
                if same && n_incr == 1 {
                    p.vdbe().add_op3(op::EQ, reg_data, i_ok, reg_temp);
                    p.vdbe()
                        .change_p5(u16::from(super::codegen::SQLITE_NOTNULL));
                }
                p.open_table(i_cur, i_db, tab, op::OPEN_READ);
                p.vdbe().add_op3(op::NOT_EXISTS, i_cur, 0, reg_temp);
                p.vdbe().goto(i_ok);
                let here = p.current_addr();
                p.vdbe().jump_here(here - 2);
                p.vdbe().jump_here(must);
                p.release_temp_reg(reg_temp);
            }
            Some(k) => {
                let ix = &tab.indexes[k];
                let n_col = fk.cols.len() as i32;
                let reg_temp = p.get_temp_range(n_col);
                p.vdbe()
                    .add_op3(op::OPEN_READ, i_cur, ix.tnum as i32, i_db as i32);
                p.set_p4_key_info(ix);
                for i in 0..n_col as usize {
                    let r = i32::from(from.column_to_storage(ai_col[i] as i16)) + 1 + reg_data;
                    p.vdbe().add_op2(op::COPY, r, reg_temp + i as i32);
                }
                if same && n_incr == 1 {
                    let i_jump = p.current_addr() + n_col + 1;
                    for i in 0..n_col as usize {
                        let i_child =
                            i32::from(from.column_to_storage(ai_col[i] as i16)) + 1 + reg_data;
                        let mut i_parent =
                            1 + reg_data + i32::from(tab.column_to_storage(ix.ai_column[i]));
                        if ix.ai_column[i] == tab.i_pkey {
                            i_parent = reg_data;
                        }
                        p.vdbe().add_op3(op::NE, i_child, i_jump, i_parent);
                        p.vdbe().change_p5(super::codegen::JUMPIFNULL as u16);
                    }
                    p.vdbe().goto(i_ok);
                }
                let mut aff = super::where_::index_affinity_str(tab, ix);
                aff.truncate(n_col as usize);
                p.vdbe()
                    .add_op4(op::AFFINITY, reg_temp, n_col, 0, P4::Str(aff));
                p.vdbe()
                    .add_op4_int(op::FOUND, i_cur, i_ok, reg_temp, n_col);
                p.release_temp_range(reg_temp, n_col);
            }
        }
    }
    if immediate(p, fk) {
        // (sqlite3HaltConstraint with no message: OP_Halt supplies it.)
        p.may_abort();
        p.vdbe().add_op3(
            op::HALT,
            ErrorCode::CONSTRAINT_FOREIGNKEY.0,
            i32::from(oe::ABORT),
            0,
        );
        p.vdbe().change_p5(P5_CONSTRAINT_FK);
    } else {
        if n_incr > 0 && fk.is_deferred == 0 {
            p.may_abort();
        }
        p.vdbe()
            .add_op2(op::FK_COUNTER, i32::from(fk.is_deferred), n_incr);
    }
    p.resolve_label(i_ok);
    p.vdbe().add_op1(op::CLOSE, i_cur);
}

/// `exprTableRegister`: the value of column `i_col` of `tab` (the rowid
/// if negative) in the registers from `reg_base`.
fn expr_table_register(tab: &Table, reg_base: i32, i_col: i16) -> Box<Expr> {
    let mut e = Box::new(Expr::new(tk::REGISTER));
    if i_col >= 0 && i_col != tab.i_pkey {
        let c = &tab.cols[i_col as usize];
        e.i_table = reg_base + i32::from(tab.column_to_storage(i_col)) + 1;
        e.aff_expr = c.affinity;
        let coll = super::schema::column_coll(c).unwrap_or(b"BINARY").to_vec();
        let mut n = Box::new(Expr::new(tk::COLLATE));
        n.token = Some(coll);
        n.flags |= ep::COLLATE | ep::SKIP;
        n.n_height = e.n_height + 1;
        n.left = Some(e);
        n
    } else {
        e.i_table = reg_base;
        e.aff_expr = crate::vdbe::mem::aff::INTEGER;
        e
    }
}

/// `exprTableColumn`
fn expr_table_column(tab: &Table, i_cursor: i32, i_col: i16) -> Box<Expr> {
    let mut e = Box::new(Expr::new(tk::COLUMN));
    e.y = ExprY::Tab(TabRef::Schema {
        i_db: tab.i_db,
        name: tab.name.clone(),
    });
    e.i_table = i_cursor;
    e.i_column = i_col;
    e
}

/// An identifier.
fn id(z: &[u8]) -> Box<Expr> {
    super::expr::expr(tk::ID, Some(z))
}

/// `fkScanChildren`
#[allow(clippy::too_many_arguments)]
fn scan_children(
    p: &mut Parse,
    src: &SrcList,
    tab: &Table,
    idx: Option<usize>,
    fk: &FKey,
    from: &Table,
    ai_col: Option<&[i32]>,
    reg_data: i32,
    n_incr: i32,
) {
    let mut if_zero = 0;
    if n_incr < 0 {
        if_zero = p
            .vdbe()
            .add_op2(op::FK_IF_ZERO, i32::from(fk.is_deferred), 0);
    }
    let mut where_: Option<Box<Expr>> = None;
    for i in 0..fk.cols.len() {
        let i_col = idx.map_or(-1, |k| tab.indexes[k].ai_column[i]);
        let left = expr_table_register(tab, reg_data, i_col);
        let c = ai_col.map_or(fk.cols[0].0, |a| a[i]);
        let right = id(&from.cols[c as usize].name);
        let eq = p_expr(p, tk::EQ, Some(left), Some(right));
        where_ = expr_and(p, where_, Some(eq));
    }
    let same = tab.name == from.name && tab.i_db == from.i_db;
    if same && n_incr > 0 {
        let ne = if tab.has_rowid() {
            let left = expr_table_register(tab, reg_data, -1);
            let right = expr_table_column(tab, src.a[0].i_cursor, -1);
            p_expr(p, tk::NE, Some(left), Some(right))
        } else {
            let ix = &tab.indexes[idx.expect("an index")];
            let mut all: Option<Box<Expr>> = None;
            for i in 0..usize::from(ix.n_key_col) {
                let i_col = ix.ai_column[i];
                let left = expr_table_register(tab, reg_data, i_col);
                let right = id(&tab.cols[i_col as usize].name);
                let eq = p_expr(p, tk::IS, Some(left), Some(right));
                all = expr_and(p, all, Some(eq));
            }
            p_expr(p, tk::NOT, all, None)
        };
        where_ = expr_and(p, where_, Some(ne));
    }
    let mut r = Resolver {
        p,
        stack: vec![NameCtx {
            src: Some(Box::new(src.clone())),
            ..Default::default()
        }],
    };
    let _ = r.resolve_expr_names(where_.as_deref_mut());
    let nc = r.stack.pop().expect("the context");
    let p = r.p;
    if p.n_err == 0 {
        let src = *nc.src.expect("the FROM clause");
        let wi =
            super::where_::where_begin(p, src, where_.as_deref(), None, None, None, None, 0, 0);
        p.vdbe()
            .add_op2(op::FK_COUNTER, i32::from(fk.is_deferred), n_incr);
        if let Ok(wi) = wi {
            super::where_::where_end(p, wi);
        }
    }
    if if_zero != 0 {
        p.vdbe().jump_here_or_pop_inst(if_zero);
    }
}

/// `fkChildIsModified`
fn child_is_modified(tab: &Table, fk: &FKey, a_change: &[i32], chng_rowid: bool) -> bool {
    fk.cols
        .iter()
        .any(|&(c, _)| a_change[c as usize] >= 0 || (c == i32::from(tab.i_pkey) && chng_rowid))
}

/// `fkParentIsModified`
fn parent_is_modified(tab: &Table, fk: &FKey, a_change: &[i32], chng_rowid: bool) -> bool {
    for (_, z_key) in &fk.cols {
        for (k, col) in tab.cols.iter().enumerate() {
            if a_change[k] >= 0 || (k as i32 == i32::from(tab.i_pkey) && chng_rowid) {
                match z_key {
                    Some(z) => {
                        if str_icmp(&col.name, z) == 0 {
                            return true;
                        }
                    }
                    None => {
                        if col.col_flags & colflag::PRIMKEY != 0 {
                            return true;
                        }
                    }
                }
            }
        }
    }
    false
}

/// The key of the action trigger of a foreign key (C keeps the trigger
/// on the `FKey`, `apTrigger`).
fn action_key(child: &[u8], pos: usize, i_action: usize) -> Vec<u8> {
    let mut k = b"\x01fk:".to_vec();
    k.extend_from_slice(child);
    k.extend_from_slice(format!(":{pos}:{i_action}").as_bytes());
    k
}

/// `isSetNullAction`: whether the trigger program being coded is the
/// SET NULL action of `fk`.
fn is_set_null_action(p: &Parse, child: &[u8], pos: usize, fk: &FKey) -> bool {
    let Some(last) = p.trigger_prgs.last() else {
        return false;
    };
    (0..2).any(|i| last.key.1 == action_key(child, pos, i) && fk.actions[i] == oe::SET_NULL)
}

/// `sqlite3FkCheck`: the foreign key checks of a row removed from `tab`
/// (in the registers from `reg_old`) or added to it (from `reg_new`).
/// `a_change` and `chng_rowid` are an UPDATE's changed columns.
pub fn fk_check(
    p: &mut Parse,
    tab: &Table,
    reg_old: i32,
    reg_new: i32,
    a_change: Option<&[i32]>,
    chng_rowid: bool,
) {
    if p.db.flags & cflags::FOREIGN_KEYS == 0 || !tab.is_ordinary() {
        return;
    }
    let is_ignore_errors = p.disable_triggers;
    let i_db = tab.i_db;
    let z_db = p.db.dbs[i_db].name.clone().into_bytes();
    // The foreign keys of which tab is the child.
    for fk in tab.fkeys().iter().rev() {
        if let Some(a) = a_change {
            if str_icmp(&tab.name, &fk.to) != 0 && !child_is_modified(tab, fk, a, chng_rowid) {
                continue;
            }
        }
        let to = if p.disable_triggers {
            super::build::find_table(p.db, &fk.to, Some(&z_db)).cloned()
        } else {
            super::build::locate_table(p, 0, &fk.to, Some(&z_db))
                .and_then(|(d, n)| p.db.dbs[d].schema.tbl_hash.find(&n).cloned())
        };
        let located = match &to {
            Some(t) => locate_index(p, t, fk, true).ok(),
            None => None,
        };
        let Some((idx, ai_free)) = located else {
            if !is_ignore_errors {
                return;
            }
            if to.is_none() {
                let i_jump = p.current_addr() + fk.cols.len() as i32 + 1;
                for &(c, _) in &fk.cols {
                    let r = i32::from(tab.column_to_storage(c as i16)) + reg_old + 1;
                    p.vdbe().add_op2(op::IS_NULL, r, i_jump);
                }
                p.vdbe()
                    .add_op2(op::FK_COUNTER, i32::from(fk.is_deferred), -1);
            }
            continue;
        };
        let to = to.expect("the parent");
        let mut ai_col: Vec<i32> = ai_free.unwrap_or_else(|| vec![fk.cols[0].0]);
        let mut b_ignore = false;
        for (i, c) in ai_col.iter_mut().enumerate() {
            if *c == i32::from(tab.i_pkey) {
                *c = -1;
            }
            // Permission to read the parent key columns: SQLITE_IGNORE
            // reads them as NULL.
            if p.db.auth_cb.is_some() {
                let j = match idx {
                    Some(x) => to.indexes[x].ai_column[i],
                    None => to.i_pkey,
                };
                let z_col = to.cols[j as usize].name.clone();
                let rc = super::auth::auth_read_col(p, &to.name, &z_col, i_db);
                b_ignore = rc == super::auth::IGNORE;
            }
        }
        p.table_lock(i_db, to.tnum, false, &to.name);
        p.n_tab += 1;
        let pos = tab
            .fkeys()
            .iter()
            .position(|x| std::ptr::eq(x, fk))
            .expect("the key");
        if reg_old != 0 {
            lookup_parent(p, i_db, &to, idx, fk, tab, &ai_col, reg_old, -1, b_ignore);
        }
        if reg_new != 0 && !is_set_null_action(p, &tab.name, pos, fk) {
            lookup_parent(p, i_db, &to, idx, fk, tab, &ai_col, reg_new, 1, b_ignore);
        }
    }
    // The foreign keys of which tab is the parent.
    for (child, pos) in fk_references(p, tab) {
        let Some((from, fk)) = child_fkey(p, i_db, &child, pos) else {
            continue;
        };
        if let Some(a) = a_change {
            if !parent_is_modified(tab, &fk, a, chng_rowid) {
                continue;
            }
        }
        if immediate(p, &fk) {
            continue;
        }
        let Ok((idx, ai_col)) = locate_index(p, tab, &fk, true) else {
            if !is_ignore_errors {
                return;
            }
            continue;
        };
        let Some(mut src) = super::select::src_list_append(p, None, None, None) else {
            continue;
        };
        src.a[0].tab = Some(TabRef::Schema {
            i_db: from.i_db,
            name: from.name.clone(),
        });
        src.a[0].z_name = Some(from.name.clone());
        src.a[0].i_cursor = p.n_tab;
        p.n_tab += 1;
        if reg_new != 0 {
            scan_children(
                p,
                &src,
                tab,
                idx,
                &fk,
                &from,
                ai_col.as_deref(),
                reg_new,
                -1,
            );
        }
        if reg_old != 0 {
            let mut e_action = fk.actions[usize::from(a_change.is_some())];
            if p.db.flags & FK_NO_ACTION != 0 {
                e_action = oe::NONE;
            }
            scan_children(p, &src, tab, idx, &fk, &from, ai_col.as_deref(), reg_old, 1);
            if fk.is_deferred == 0 && e_action != oe::CASCADE && e_action != oe::SET_NULL {
                p.may_abort();
            }
        }
    }
}

/// `sqlite3FkOldmask`: the columns of the old row the checks read.
pub fn fk_oldmask(p: &mut Parse, tab: &Table) -> u32 {
    let mut mask = 0;
    if p.db.flags & cflags::FOREIGN_KEYS != 0 && tab.is_ordinary() {
        for fk in tab.fkeys().iter().rev() {
            for &(c, _) in &fk.cols {
                mask |= column_mask(c);
            }
        }
        for (child, pos) in fk_references(p, tab) {
            let Some((_, fk)) = child_fkey(p, tab.i_db, &child, pos) else {
                continue;
            };
            if let Ok((Some(k), _)) = locate_index(p, tab, &fk, false) {
                for i in 0..usize::from(tab.indexes[k].n_key_col) {
                    mask |= column_mask(i32::from(tab.indexes[k].ai_column[i]));
                }
            }
        }
    }
    mask
}

/// `sqlite3FkRequired`: 0 if no foreign key work is needed; 1 if it is;
/// 2 if an UPDATE must also delete the old row first (it changes a
/// parent key with an action, or a self-referencing child key).
pub fn fk_required(p: &Parse, tab: &Table, a_change: Option<&[i32]>, chng_rowid: bool) -> u8 {
    if p.db.flags & cflags::FOREIGN_KEYS == 0 || !tab.is_ordinary() {
        return 0;
    }
    let mut ret = 1;
    let mut have = false;
    match a_change {
        None => {
            have = !fk_references(p, tab).is_empty() || !tab.fkeys().is_empty();
        }
        Some(a) => {
            for fk in tab.fkeys().iter().rev() {
                if child_is_modified(tab, fk, a, chng_rowid) {
                    if str_icmp(&tab.name, &fk.to) == 0 {
                        ret = 2;
                    }
                    have = true;
                }
            }
            for (child, pos) in fk_references(p, tab) {
                let Some((_, fk)) = child_fkey(p, tab.i_db, &child, pos) else {
                    continue;
                };
                if parent_is_modified(tab, &fk, a, chng_rowid) {
                    if p.db.flags & FK_NO_ACTION == 0 && fk.actions[1] != oe::NONE {
                        return 2;
                    }
                    have = true;
                }
            }
        }
    }
    if have {
        ret
    } else {
        0
    }
}

/// `fkActionTrigger`: the trigger that does the ON DELETE (or, with
/// `changes`, ON UPDATE) action of the foreign key `pos` of `child`.
fn action_trigger(
    p: &mut Parse,
    tab: &Table,
    child: &Table,
    pos: usize,
    fk: &FKey,
    changes: Option<&ExprList>,
) -> Option<Trigger> {
    let i_action = usize::from(changes.is_some());
    let mut action = fk.actions[i_action];
    if p.db.flags & FK_NO_ACTION != 0 {
        action = oe::NONE;
    }
    if action == oe::RESTRICT && p.db.flags & cflags::DEFER_FKS != 0 {
        return None;
    }
    if action == oe::NONE {
        return None;
    }
    let (idx, ai_col) = locate_index(p, tab, fk, true).ok()?;
    let mut where_: Option<Box<Expr>> = None;
    let mut when: Option<Box<Expr>> = None;
    let mut list: Option<Box<ExprList>> = None;
    for i in 0..fk.cols.len() {
        let i_from = ai_col.as_ref().map_or(fk.cols[0].0, |a| a[i]);
        let to_col = tab.cols[idx.map_or(tab.i_pkey as usize, |k| {
            tab.indexes[k].ai_column[i] as usize
        })]
        .name
        .clone();
        let from_col = child.cols[i_from as usize].name.clone();
        let old_dot = |p: &mut Parse| p_expr(p, tk::DOT, Some(id(b"old")), Some(id(&to_col)));
        let l = old_dot(p);
        let eq = p_expr(p, tk::EQ, Some(l), Some(id(&from_col)));
        where_ = expr_and(p, where_, Some(eq));
        if changes.is_some() {
            let l = old_dot(p);
            let r = p_expr(p, tk::DOT, Some(id(b"new")), Some(id(&to_col)));
            let is = p_expr(p, tk::IS, Some(l), Some(r));
            when = expr_and(p, when, Some(is));
        }
        if action != oe::RESTRICT && (action != oe::CASCADE || changes.is_some()) {
            let new = if action == oe::CASCADE {
                p_expr(p, tk::DOT, Some(id(b"new")), Some(id(&to_col)))
            } else if action == oe::SET_DFLT {
                let col = &child.cols[i_from as usize];
                let d = if col.col_flags & colflag::GENERATED != 0 {
                    None
                } else {
                    super::auth::column_expr_auth(p, child, i_from as usize)
                };
                match d {
                    Some(d) => Box::new(d),
                    None => super::expr::expr(tk::NULL, None),
                }
            } else {
                super::expr::expr(tk::NULL, None)
            };
            let mut l = super::expr::list_append(list, Some(new));
            l.a.last_mut().expect("an item").z_ename = Some(from_col.clone());
            list = Some(l);
        }
    }
    let src_item = |p: &mut Parse| {
        let mut s = super::select::src_list_append(p, None, None, None).expect("a FROM clause");
        s.a[0].z_name = Some(child.name.clone());
        s.a[0].u4 = SrcU4::Schema(tab.i_db);
        s.a[0].fg.fixed_schema = true;
        s
    };
    let mut select = None;
    if action == oe::RESTRICT {
        let msg = super::expr::expr(tk::STRING, Some(b"FOREIGN KEY constraint failed"));
        let mut raise = p_expr(p, tk::RAISE, Some(msg), None);
        raise.aff_expr = oe::ABORT;
        let src = src_item(p);
        let l = super::expr::list_append(None, Some(raise));
        select = Some(super::select::select_new(
            p,
            Some(l),
            Some(src),
            where_.take(),
            None,
            None,
            None,
            0,
            None,
        ));
    }
    let step_op = match action {
        oe::RESTRICT => tk::SELECT,
        oe::CASCADE if changes.is_none() => tk::DELETE,
        _ => tk::UPDATE,
    };
    let step = TriggerStep {
        op: step_op,
        src: Some(src_item(p)),
        where_,
        expr_list: list,
        select,
        ..Default::default()
    };
    let when = when.map(|w| p_expr(p, tk::NOT, Some(w), None));
    Some(Trigger {
        name: Vec::new(),
        table: tab.name.clone(),
        op: if changes.is_some() {
            tk::UPDATE
        } else {
            tk::DELETE
        },
        tr_tm: 0,
        when,
        i_db: tab.i_db,
        i_tab_db: tab.i_db,
        steps: vec![step],
        fk_key: Some(action_key(&child.name, pos, i_action)),
        ..Default::default()
    })
}

/// `sqlite3FkActions`: the ON DELETE / ON UPDATE actions of the foreign
/// keys of which `tab` is the parent, for the row in the registers from
/// `reg_old`.
pub fn fk_actions(
    p: &mut Parse,
    tab: &Table,
    changes: Option<&ExprList>,
    reg_old: i32,
    a_change: Option<&[i32]>,
    chng_rowid: bool,
) {
    if p.db.flags & cflags::FOREIGN_KEYS == 0 {
        return;
    }
    for (child, pos) in fk_references(p, tab) {
        let Some((from, fk)) = child_fkey(p, tab.i_db, &child, pos) else {
            continue;
        };
        if a_change.map_or(true, |a| parent_is_modified(tab, &fk, a, chng_rowid)) {
            if let Some(t) = action_trigger(p, tab, &from, pos, &fk, changes) {
                super::trigger_code::code_row_trigger_direct(p, &t, tab, reg_old, oe::ABORT, 0);
            }
        }
    }
}

/// `sqlite3FkDropTable`: before `tab` is dropped, delete its rows (with
/// the foreign-key actions that brings, but no triggers), and fail if that
/// leaves an immediate foreign-key constraint broken.
pub fn fk_drop_table(p: &mut Parse, name: &SrcList, tab: &Table) {
    if p.db.flags & cflags::FOREIGN_KEYS == 0 || !tab.is_ordinary() {
        return;
    }
    let mut i_skip = 0;
    p.vdbe();
    if fk_references(p, tab).is_empty() {
        let defer = p.db.flags & cflags::DEFER_FKS != 0;
        if !tab.fkeys().iter().any(|f| f.is_deferred != 0 || defer) {
            return;
        }
        i_skip = p.make_label();
        p.vdbe().add_op2(op::FK_IF_ZERO, 1, i_skip);
    }
    p.disable_triggers = true;
    super::delete::delete_from(p, Some(super::expr::src_list_dup(name, false)), None);
    p.disable_triggers = false;
    if p.db.flags & cflags::DEFER_FKS == 0 {
        super::insert::verify_abortable(p, oe::ABORT);
        let here = p.current_addr();
        p.vdbe().add_op2(op::FK_IF_ZERO, 0, here + 2);
        // (sqlite3HaltConstraint with no message: OP_Halt supplies it.)
        p.may_abort();
        p.vdbe().add_op3(
            op::HALT,
            ErrorCode::CONSTRAINT_FOREIGNKEY.0,
            i32::from(oe::ABORT),
            0,
        );
        p.vdbe().change_p5(P5_CONSTRAINT_FK);
    }
    if i_skip != 0 {
        p.resolve_label(i_skip);
    }
}
