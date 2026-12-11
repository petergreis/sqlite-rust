//! Coding triggers (`trigger.c`): which triggers fire, the trigger
//! programs (`codeRowTrigger`, coded in a parse of their own, run by
//! `OP_Program`), and the columns they read.
//!
//! RETURNING (which C builds as a trigger) comes later in step 7.

use super::ast::oe;
use super::delete::delete_from;
use super::exprcode::if_false;
use super::insert::insert;
use super::parse::Parse;
use super::resolve::{NameCtx, Resolver};
use super::schema::{Table, Trigger, TriggerStep, TRIGGER_AFTER, TRIGGER_BEFORE};
use super::selectcode::{select_code, srt, SelectDest};
use super::tk;
use super::update::update;
use crate::connection::flags as cflags;
use crate::util::bstr::bstr;
use crate::util::strings::str_icmp;
use crate::vdbe::opcodes::op;
use crate::vdbe::program::{SubProgram, SubRef, P4};
use std::sync::Arc;

/// A trigger program coded for the statement (`TriggerPrg`).
#[derive(Debug, Clone)]
pub struct TriggerPrg {
    /// `pTrigger`: the trigger's database and name.
    pub key: (usize, Vec<u8>),
    /// `orconf`
    pub orconf: u8,
    /// `pProgram`
    pub program: Arc<SubProgram>,
    /// `aColmask`: the `old.*` and `new.*` columns the program reads.
    pub colmask: [u32; 2],
}

/// `sqlite3TriggerList`: the triggers of `tab`, TEMP triggers on it
/// first.
pub fn trigger_list(p: &Parse, tab: &Table) -> Vec<Trigger> {
    let mut list: Vec<Trigger> = Vec::new();
    if let Some(tmp) = p.db.dbs.get(1) {
        for (_, t) in tmp.schema.trig_hash.iter() {
            if t.i_tab_db == tab.i_db
                && !t.table.is_empty()
                && str_icmp(&t.table, &tab.name) == 0
                && t.i_tab_db != 1
            {
                list.insert(0, t.clone());
            }
        }
    }
    let n_temp = list.len();
    for name in &tab.triggers {
        if let Some(t) = p.db.dbs[tab.i_db].schema.trig_hash.find(name) {
            list.push(t.clone());
        }
    }
    // SQLITE_DBCONFIG_ENABLE_TRIGGER off: only TEMP triggers fire.
    if p.db.flags & cflags::ENABLE_TRIGGER == 0 && list.len() > n_temp && tab.i_db != 1 {
        list.truncate(n_temp);
    }
    list
}

/// `checkColumnOverlap`: whether an `UPDATE OF` trigger's columns meet the
/// columns an UPDATE changes (always, if either list is missing).
fn check_column_overlap(t: &Trigger, changes: Option<&super::ast::ExprList>) -> bool {
    let (Some(ids), Some(l)) = (t.columns.as_deref(), changes) else {
        return true;
    };
    l.a.iter().any(|it| {
        it.z_ename.as_deref().is_some_and(|z| {
            ids.a
                .iter()
                .any(|x| x.as_deref().is_some_and(|y| str_icmp(y, z) == 0))
        })
    })
}

/// `sqlite3TriggersExist`: the triggers of `tab` if any fires for `op`
/// (with `changes`, an UPDATE's SET list), and the mask of
/// `TRIGGER_BEFORE`/`TRIGGER_AFTER` of those that do.
pub fn triggers_exist(
    p: &Parse,
    tab: &Table,
    op: u8,
    changes: Option<&super::ast::ExprList>,
) -> (Vec<Trigger>, u8) {
    if p.disable_triggers {
        return (Vec::new(), 0);
    }
    let list = trigger_list(p, tab);
    let mut mask = 0;
    for t in &list {
        if t.op == op && check_column_overlap(t, changes) {
            mask |= t.tr_tm;
        }
    }
    if mask == 0 {
        (Vec::new(), 0)
    } else {
        (list, mask)
    }
}

/// `onErrorText`
fn on_error_text(on_error: u8) -> &'static str {
    match on_error {
        oe::ABORT => "abort",
        oe::ROLLBACK => "rollback",
        oe::FAIL => "fail",
        oe::REPLACE => "replace",
        oe::IGNORE => "ignore",
        oe::DEFAULT => "default",
        _ => "n/a",
    }
}

/// An identity for a trigger's programs (C uses the `Trigger` pointer):
/// the same for every program of one trigger, for `OP_Program`'s
/// recursion check.
fn trigger_token(key: &(usize, Vec<u8>)) -> usize {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325 ^ key.0 as u64;
    for &c in &key.1 {
        h = (h ^ u64::from(c.to_ascii_lowercase())).wrapping_mul(0x100_0000_01b3);
    }
    (h as usize) | 1
}

/// `codeTriggerProgram`
fn code_trigger_program(p: &mut Parse, steps: &[TriggerStep], orconf: u8) {
    for st in steps {
        p.e_orconf = if orconf == oe::DEFAULT {
            st.orconf
        } else {
            orconf
        };
        if let Some(span) = &st.span {
            let mut z = b"-- ".to_vec();
            z.extend_from_slice(span);
            p.vdbe().add_op4(op::TRACE, 0x7fff_ffff, 1, 0, P4::Str(z));
        }
        let e_orconf = p.e_orconf;
        match st.op {
            tk::UPDATE => {
                update(
                    p,
                    st.src.clone(),
                    st.expr_list.clone(),
                    st.where_.clone(),
                    e_orconf,
                    None,
                );
                p.vdbe().add_op0(op::RESET_COUNT);
            }
            tk::INSERT => {
                insert(
                    p,
                    st.src.clone(),
                    st.select.clone(),
                    st.id_list.clone(),
                    e_orconf,
                    st.upsert.clone(),
                );
                p.vdbe().add_op0(op::RESET_COUNT);
            }
            tk::DELETE => {
                delete_from(p, st.src.clone(), st.where_.clone());
                p.vdbe().add_op0(op::RESET_COUNT);
            }
            _ => {
                if let Some(mut s) = st.select.clone() {
                    let mut dest = SelectDest::new(srt::DISCARD, 0);
                    select_code(p, &mut s, &mut dest);
                }
            }
        }
    }
}

/// `codeRowTrigger`: codes the program of trigger `t` of `tab` with
/// conflict rule `orconf`, in a parse of its own.
fn code_row_trigger_prg(p: &mut Parse, t: &Trigger, tab: &Table, orconf: u8) -> Option<usize> {
    if p.sub_depth as i32 >= p.db.limit(crate::connection::limit::TRIGGER_DEPTH) {
        p.error_msg("triggers nested too deep");
        return None;
    }
    let key = (t.i_db, t.name.clone());
    let program = Arc::new(SubProgram::new(trigger_token(&key)));
    p.trigger_prgs.push(TriggerPrg {
        key: key.clone(),
        orconf,
        program: program.clone(),
        colmask: [0xffff_ffff; 2],
    });
    let sql = p.sql;
    let mut sub = Parse::new(&mut *p.db, sql);
    // The top-level state moves into the trigger's parse.
    sub.cookie_mask = p.cookie_mask;
    sub.write_mask = p.write_mask;
    sub.is_multi_write = p.is_multi_write;
    sub.may_abort = p.may_abort;
    sub.table_locks = std::mem::take(&mut p.table_locks);
    sub.ainc = std::mem::take(&mut p.ainc);
    sub.trigger_prgs = std::mem::take(&mut p.trigger_prgs);
    sub.unsupported = p.unsupported;
    sub.top_n_mem = if p.sub_depth == 0 {
        p.n_mem
    } else {
        p.top_n_mem
    };
    sub.sub_depth = p.sub_depth + 1;
    sub.code_select = p.code_select;
    sub.explain_always = p.explain_always;
    sub.n_query_loop = p.n_query_loop;
    sub.trigger_tab = Some(Box::new(tab.clone()));
    sub.e_trigger_op = t.op;

    sub.vdbe();
    let when = if t.tr_tm == TRIGGER_BEFORE {
        "BEFORE"
    } else {
        "AFTER"
    };
    let what = match t.op {
        tk::UPDATE => "UPDATE",
        tk::INSERT => "INSERT",
        tk::DELETE => "DELETE",
        _ => "",
    };
    sub.comment(format!(
        "Start: {}.{} ({} {} ON {})",
        bstr(&t.name),
        on_error_text(orconf),
        when,
        what,
        bstr(&tab.name)
    ));
    if !t.name.is_empty() {
        let mut z = b"-- TRIGGER ".to_vec();
        z.extend_from_slice(&t.name);
        sub.vdbe().change_p4(-1, P4::Str(z));
    }
    let mut end_trigger = 0;
    if let Some(w) = &t.when {
        let mut w = w.clone();
        let mut r = Resolver {
            p: &mut sub,
            stack: vec![NameCtx::default()],
        };
        if !r.resolve_expr_names(Some(&mut w)) {
            end_trigger = sub.make_label();
            if_false(&mut sub, &mut w, end_trigger, super::codegen::JUMPIFNULL);
        }
    }
    code_trigger_program(&mut sub, &t.steps, orconf);
    if end_trigger != 0 {
        sub.resolve_label(end_trigger);
    }
    sub.vdbe().add_op0(op::HALT);
    sub.comment(format!("End: {}.{}", bstr(&t.name), on_error_text(orconf)));
    let sub_may_abort = sub.vdbe().may_abort;
    let (n_err, z_err, rc) = (sub.n_err, sub.z_err_msg.take(), sub.rc);
    let ops = if n_err == 0 {
        Some(sub.vdbe().take_op_array(0).0)
    } else {
        None
    };
    let (n_mem, n_csr, oldmask, newmask) = (sub.n_mem, sub.n_tab, sub.oldmask, sub.newmask);
    // The top-level state moves back.
    let (cookie_mask, write_mask, is_multi_write, may_abort) = (
        sub.cookie_mask,
        sub.write_mask,
        sub.is_multi_write,
        sub.may_abort,
    );
    let table_locks = std::mem::take(&mut sub.table_locks);
    let ainc = std::mem::take(&mut sub.ainc);
    let prgs = std::mem::take(&mut sub.trigger_prgs);
    let unsupported = sub.unsupported;
    let top_n_mem = sub.top_n_mem;
    drop(sub);
    p.cookie_mask = cookie_mask;
    p.write_mask = write_mask;
    p.is_multi_write = is_multi_write;
    p.may_abort = may_abort || sub_may_abort;
    p.table_locks = table_locks;
    p.ainc = ainc;
    p.trigger_prgs = prgs;
    p.unsupported = unsupported;
    if p.sub_depth == 0 {
        p.n_mem = top_n_mem;
    } else {
        p.top_n_mem = top_n_mem;
    }
    // transferParseError
    if p.n_err == 0 && n_err > 0 {
        p.z_err_msg = z_err;
        p.n_err = n_err;
        p.rc = rc;
    }
    if p.n_err == 0 {
        if let Some(ops) = ops {
            program.set_body(ops, n_mem, n_csr);
        }
    }
    let i = p
        .trigger_prgs
        .iter()
        .position(|x| x.key == key && x.orconf == orconf)
        .expect("the program");
    p.trigger_prgs[i].colmask = [oldmask, newmask];
    Some(i)
}

/// `getRowTrigger`: the program of trigger `t` with conflict rule
/// `orconf`, coded now unless it was already.
fn get_row_trigger(p: &mut Parse, t: &Trigger, tab: &Table, orconf: u8) -> Option<usize> {
    let key = (t.i_db, t.name.clone());
    if let Some(i) = p
        .trigger_prgs
        .iter()
        .position(|x| x.key == key && x.orconf == orconf)
    {
        return Some(i);
    }
    code_row_trigger_prg(p, t, tab, orconf)
}

/// `sqlite3CodeRowTriggerDirect`: calls the program of trigger `t`.
pub fn code_row_trigger_direct(
    p: &mut Parse,
    t: &Trigger,
    tab: &Table,
    reg: i32,
    orconf: u8,
    ignore_jump: i32,
) {
    p.vdbe();
    let Some(i) = get_row_trigger(p, t, tab, orconf) else {
        return;
    };
    let prog = p.trigger_prgs[i].program.clone();
    let recursive = !t.name.is_empty() && p.db.flags & cflags::REC_TRIGGERS == 0;
    p.n_mem += 1;
    let m = p.n_mem;
    p.vdbe().add_op4(
        op::PROGRAM,
        reg,
        ignore_jump,
        m,
        P4::SubProgram(SubRef::new(&prog)),
    );
    let name = if t.name.is_empty() {
        "fkey".to_string()
    } else {
        bstr(&t.name).to_string()
    };
    p.comment(format!("Call: {}.{}", name, on_error_text(orconf)));
    p.vdbe().change_p5(u16::from(recursive));
}

/// `sqlite3CodeRowTrigger`: calls the programs of the triggers of `list`
/// that fire for `op` at time `tr_tm`.
#[allow(clippy::too_many_arguments)]
pub fn code_row_trigger(
    p: &mut Parse,
    list: &[Trigger],
    op: u8,
    changes: Option<&super::ast::ExprList>,
    tr_tm: u8,
    tab: &Table,
    reg: i32,
    orconf: u8,
    ignore_jump: i32,
) {
    for t in list {
        if t.op == op && t.tr_tm == tr_tm && check_column_overlap(t, changes) && !t.b_returning {
            code_row_trigger_direct(p, t, tab, reg, orconf, ignore_jump);
        }
    }
}

/// `sqlite3TriggerColmask`: the `old.*` (or, with `is_new`, `new.*`)
/// columns the triggers of `list` read.
pub fn trigger_colmask(
    p: &mut Parse,
    list: &[Trigger],
    changes: Option<&super::ast::ExprList>,
    is_new: bool,
    tr_tm: u8,
    tab: &Table,
    orconf: u8,
) -> u32 {
    let op = if changes.is_some() {
        tk::UPDATE
    } else {
        tk::DELETE
    };
    if tab.is_view() {
        return 0xffff_ffff;
    }
    let mut mask = 0;
    for t in list {
        if t.op == op && tr_tm & t.tr_tm != 0 && check_column_overlap(t, changes) {
            if t.b_returning {
                mask = 0xffff_ffff;
            } else if let Some(i) = get_row_trigger(p, t, tab, orconf) {
                mask |= p.trigger_prgs[i].colmask[usize::from(is_new)];
            }
        }
    }
    mask
}

/// Both trigger times.
pub const TRIGGER_BOTH: u8 = TRIGGER_BEFORE | TRIGGER_AFTER;
