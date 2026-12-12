//! Coding triggers (`trigger.c`): which triggers fire, the trigger
//! programs (`codeRowTrigger`, coded in a parse of their own, run by
//! `OP_Program`), and the columns they read.
//!
//! RETURNING (which C builds as a trigger) comes later in step 7.

use super::ast::{oe, Expr, ExprList, ExprListItem, SrcItem, SrcList, TabRef};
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

/// A statement's RETURNING clause and its trigger (C's `Returning`, whose
/// `retTrig` lives in the TEMP schema's trigger hash while the statement
/// is compiled).
#[derive(Debug, Clone)]
pub struct Returning {
    /// `pReturnEL`
    pub list: Box<ExprList>,
    /// `retTrig.op`: `TK_RETURNING` until a statement claims it.
    pub op: u8,
    /// `retTrig.tr_tm`
    pub tr_tm: u8,
    /// `retTrig.table` and its database, once claimed.
    pub table: Option<(usize, Vec<u8>)>,
    /// How many TEMP triggers there were when the clause was parsed (the
    /// trigger's place in the hash).
    pub n_temp_before: usize,
    /// `nRetCol`
    pub n_ret_col: i32,
    /// `iRetCur`
    pub i_ret_cur: i32,
    /// `iRetReg`
    pub i_ret_reg: i32,
}

/// The name of the RETURNING trigger (C's is `sqlite_returning_%p`).
const RETURNING_NAME: &[u8] = b"sqlite_returning";

impl Returning {
    /// `retTrig`
    fn trigger(&self, tab: &Table) -> Trigger {
        Trigger {
            name: RETURNING_NAME.to_vec(),
            table: self
                .table
                .as_ref()
                .map_or_else(|| tab.name.clone(), |t| t.1.clone()),
            op: self.op,
            tr_tm: self.tr_tm,
            b_returning: true,
            i_db: 1,
            i_tab_db: self.table.as_ref().map_or(1, |t| t.0),
            ..Default::default()
        }
    }
}

/// `sqlite3TriggerList`: the triggers of `tab`, TEMP triggers on it
/// first.
pub fn trigger_list(p: &Parse, tab: &Table) -> Vec<Trigger> {
    let mut list: Vec<Trigger> = Vec::new();
    if let Some(tmp) = p.db.dbs.get(1) {
        let n = tmp.schema.trig_hash.len();
        let ret_at = p.ret.as_ref().map(|r| n.saturating_sub(r.n_temp_before));
        let mut k = 0;
        let mut it = tmp.schema.trig_hash.iter().map(|(_, t)| t);
        loop {
            if ret_at == Some(k) {
                let r = p.ret.as_ref().expect("RETURNING");
                let mine = match &r.table {
                    None => true,
                    Some((d, name)) => *d == tab.i_db && str_icmp(name, &tab.name) == 0,
                };
                if mine {
                    list.insert(0, r.trigger(tab));
                }
            }
            let Some(t) = it.next() else { break };
            k += 1;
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
    p: &mut Parse,
    tab: &Table,
    op: u8,
    changes: Option<&super::ast::ExprList>,
) -> (Vec<Trigger>, u8) {
    if p.disable_triggers {
        return (Vec::new(), 0);
    }
    let mut list = trigger_list(p, tab);
    let mut mask = 0;
    for t in &mut list {
        if t.op == op && check_column_overlap(t, changes) {
            mask |= t.tr_tm;
        } else if t.op == tk::RETURNING {
            // The first statement to look claims the RETURNING trigger.
            t.op = op;
            t.tr_tm = TRIGGER_AFTER;
            t.i_tab_db = tab.i_db;
            if let Some(r) = p.ret.as_deref_mut() {
                r.op = op;
                r.tr_tm = TRIGGER_AFTER;
                r.table = Some((tab.i_db, tab.name.clone()));
            }
            mask |= t.tr_tm;
        } else if t.b_returning && t.op == tk::INSERT && op == tk::UPDATE && p.sub_depth == 0 {
            mask |= t.tr_tm;
        }
    }
    if mask == 0 {
        (Vec::new(), 0)
    } else {
        (list, mask)
    }
}

/// The identity of a trigger, for the programs coded for it.
fn trigger_key(t: &Trigger) -> (usize, Vec<u8>) {
    match &t.fk_key {
        Some(k) => (usize::MAX, k.clone()),
        None => (t.i_db, t.name.clone()),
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
        // (The step's expressions are copied full size, as C's
        // sqlite3ExprDup(..., 0) copies them.)
        use super::expr::{expr_dup_flags, list_dup_flags, select_dup, src_list_dup};
        let src = st.src.as_deref().map(|s| src_list_dup(s, false));
        match st.op {
            tk::UPDATE => {
                update(
                    p,
                    src,
                    st.expr_list.as_deref().map(|l| list_dup_flags(l, false)),
                    expr_dup_flags(st.where_.as_deref(), false),
                    e_orconf,
                    None,
                );
                p.vdbe().add_op0(op::RESET_COUNT);
            }
            tk::INSERT => {
                insert(
                    p,
                    src,
                    st.select.as_deref().map(|s| select_dup(s, false)),
                    st.id_list.clone(),
                    e_orconf,
                    st.upsert.as_deref().map(upsert_dup),
                );
                p.vdbe().add_op0(op::RESET_COUNT);
            }
            tk::DELETE => {
                delete_from(p, src, expr_dup_flags(st.where_.as_deref(), false));
                p.vdbe().add_op0(op::RESET_COUNT);
            }
            _ => {
                if let Some(mut s) = st.select.as_deref().map(|s| select_dup(s, false)) {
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
    let key = trigger_key(t);
    let program = Arc::new(SubProgram::new(trigger_token(&key)));
    p.trigger_prgs.push(TriggerPrg {
        key: key.clone(),
        orconf,
        program: program.clone(),
        colmask: [0xffff_ffff; 2],
    });
    let sql = p.sql.clone();
    let mut sub = Parse::new(&mut *p.db, &[]);
    sub.sql = sql;
    // The top-level state moves into the trigger's parse.
    sub.cookie_mask = p.cookie_mask;
    sub.write_mask = p.write_mask;
    sub.is_multi_write = p.is_multi_write;
    sub.may_abort = p.may_abort;
    sub.table_locks = std::mem::take(&mut p.table_locks);
    sub.vtab_lock = std::mem::take(&mut p.vtab_lock);
    sub.prep_flags = p.prep_flags;
    sub.ainc = std::mem::take(&mut p.ainc);
    sub.trigger_prgs = std::mem::take(&mut p.trigger_prgs);
    sub.ret = p.ret.take();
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
    sub.auth_context = Some(t.name.clone());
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
    let vtab_lock = std::mem::take(&mut sub.vtab_lock);
    let ainc = std::mem::take(&mut sub.ainc);
    let prgs = std::mem::take(&mut sub.trigger_prgs);
    let ret = sub.ret.take();
    let unsupported = sub.unsupported;
    let top_n_mem = sub.top_n_mem;
    drop(sub);
    p.cookie_mask = cookie_mask;
    p.write_mask = write_mask;
    p.is_multi_write = is_multi_write;
    p.may_abort = may_abort || sub_may_abort;
    p.table_locks = table_locks;
    p.vtab_lock = vtab_lock;
    p.ainc = ainc;
    p.trigger_prgs = prgs;
    p.ret = ret;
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
    let key = trigger_key(t);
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
        if (t.op == op || (t.b_returning && t.op == tk::INSERT && op == tk::UPDATE))
            && t.tr_tm == tr_tm
            && check_column_overlap(t, changes)
        {
            if !t.b_returning {
                code_row_trigger_direct(p, t, tab, reg, orconf, ignore_jump);
            } else if p.sub_depth == 0 {
                code_returning_trigger(p, tab, reg);
            }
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

/// `isAsteriskTerm`
fn is_asterisk_term(p: &mut Parse, e: &Expr) -> bool {
    if e.op == tk::ASTERISK {
        return true;
    }
    if e.op != tk::DOT {
        return false;
    }
    if e.right.as_deref().map_or(true, |r| r.op != tk::ASTERISK) {
        return false;
    }
    p.error_msg("RETURNING may not use \"TABLE.*\" wildcards");
    true
}

/// `sqlite3ExpandReturning`: the RETURNING list with `*` expanded.
fn expand_returning(p: &mut Parse, list: &ExprList, tab: &Table) -> ExprList {
    let mut out = ExprList::default();
    for it in &list.a {
        let Some(e) = it.expr.as_deref() else {
            continue;
        };
        if is_asterisk_term(p, e) {
            for c in &tab.cols {
                if c.col_flags & super::schema::colflag::HIDDEN != 0 {
                    continue;
                }
                let mut x = Expr::new(tk::ID);
                x.token = Some(c.name.clone());
                let mut n = ExprListItem {
                    expr: Some(Box::new(x)),
                    ..Default::default()
                };
                n.z_ename = Some(c.name.clone());
                n.e_ename = super::ast::ename::NAME;
                out.a.push(n);
            }
        } else {
            out.a.push(ExprListItem {
                expr: Some(Box::new(e.clone())),
                z_ename: it.z_ename.clone(),
                e_ename: it.e_ename,
                ..Default::default()
            });
        }
    }
    out
}

/// `sqlite3ProcessReturningSubqueries`: subqueries that read `tab` are
/// correlated (their values change from row to row).
fn process_returning_subqueries(l: &mut ExprList, tab: &Table) {
    use super::walker::{walk_expr_list, Walker, Wrc};
    struct Mark<'t> {
        tab: &'t Table,
        hit: bool,
    }
    impl Walker for Mark<'_> {
        fn expr(&mut self, _e: &mut Expr) -> Wrc {
            Wrc::Continue
        }
        fn select(&mut self, s: &mut super::ast::Select) -> Option<Wrc> {
            if let Some(src) = s.src.as_deref() {
                let me = TabRef::Schema {
                    i_db: self.tab.i_db,
                    name: self.tab.name.clone(),
                };
                if src.a.iter().any(|it| it.tab.as_ref() == Some(&me)) {
                    s.sel_flags |= super::ast::sf::CORRELATED;
                    self.hit = true;
                }
            }
            Some(Wrc::Continue)
        }
    }
    struct VarSel;
    impl Walker for VarSel {
        fn expr(&mut self, e: &mut Expr) -> Wrc {
            if let super::ast::ExprX::Select(s) = &e.x {
                if s.sel_flags & super::ast::sf::CORRELATED != 0 {
                    e.flags |= super::ast::ep::VAR_SELECT;
                }
            }
            Wrc::Continue
        }
    }
    let mut m = Mark { tab, hit: false };
    walk_expr_list(&mut m, Some(l));
    if m.hit {
        walk_expr_list(&mut VarSel, Some(l));
    }
}

/// `codeReturningTrigger`: puts the RETURNING values of the row in the
/// registers from `reg_in` (OLD.* then NEW.*) into the RETURNING table.
fn code_returning_trigger(p: &mut Parse, tab: &Table, reg_in: i32) {
    if !p.b_returning {
        return;
    }
    let Some(ret) = p.ret.as_deref() else { return };
    let ret_list = ret.list.clone();
    let op = ret.op;
    // The column names come from a SELECT prepared for the purpose; its
    // FROM term takes a cursor number.
    let mut from = SrcList {
        a: vec![SrcItem {
            z_name: Some(tab.name.clone()),
            tab: Some(TabRef::Schema {
                i_db: tab.i_db,
                name: tab.name.clone(),
            }),
            i_cursor: -1,
            ..Default::default()
        }],
        n_alloc: 1,
    };
    from.a[0].fg.not_cte = true;
    let mut sel = super::ast::Select {
        e_list: Some(ret_list.clone()),
        src: Some(Box::new(from)),
        ..Default::default()
    };
    super::select_prep::select_prep(p, &mut sel, &mut Vec::new());
    if p.n_err == 0 {
        super::select_prep::generate_column_names(p, &sel);
    }
    drop(sel);
    let mut new = expand_returning(p, &ret_list, tab);
    if p.n_err > 0 {
        return;
    }
    {
        let r = p.ret.as_deref_mut().expect("RETURNING");
        if r.n_ret_col == 0 {
            r.n_ret_col = new.a.len() as i32;
            r.i_ret_cur = p.n_tab;
            p.n_tab += 1;
        }
    }
    p.e_trigger_op = op;
    p.trigger_tab = Some(Box::new(tab.clone()));
    let mut r = Resolver {
        p,
        stack: vec![NameCtx {
            nc_flags: super::resolve::ncf::U_BASE_REG,
            base_reg: reg_in,
            ..Default::default()
        }],
    };
    let failed = r.resolve_expr_list_names(Some(&mut new));
    let p = r.p;
    if !failed {
        let n_col = new.a.len() as i32;
        let reg = p.n_mem + 1;
        process_returning_subqueries(&mut new, tab);
        p.n_mem += n_col + 2;
        let i_ret_cur = {
            let r = p.ret.as_deref_mut().expect("RETURNING");
            r.i_ret_reg = reg;
            r.i_ret_cur
        };
        for (i, it) in new.a.iter_mut().enumerate() {
            let e = it.expr.as_deref_mut().expect("an expression");
            super::exprcode::expr_code_factorable(p, e, reg + i as i32);
            if super::exprinfo::expr_affinity(p.db, e) == crate::vdbe::mem::aff::REAL {
                p.vdbe().add_op1(op::REAL_AFFINITY, reg + i as i32);
            }
        }
        p.vdbe().add_op3(op::MAKE_RECORD, reg, n_col, reg + n_col);
        p.vdbe().add_op2(op::NEW_ROWID, i_ret_cur, reg + n_col + 1);
        p.vdbe()
            .add_op3(op::INSERT, i_ret_cur, reg + n_col, reg + n_col + 1);
    }
    p.e_trigger_op = 0;
    p.trigger_tab = None;
}

/// Whether `list` has a trigger that could do a change to a view
/// (`sqlite3IsReadOnly`: not just the RETURNING trigger on its own).
pub fn instead_of_possible(list: &[Trigger]) -> bool {
    !(list.is_empty() || (list.len() == 1 && list[0].b_returning))
}

/// `sqlite3UpsertDup`
fn upsert_dup(u: &super::ast::Upsert) -> Box<super::ast::Upsert> {
    use super::expr::{expr_dup_flags, list_dup_flags};
    Box::new(super::ast::Upsert {
        target: u.target.as_deref().map(|l| list_dup_flags(l, false)),
        target_where: expr_dup_flags(u.target_where.as_deref(), false),
        set: u.set.as_deref().map(|l| list_dup_flags(l, false)),
        where_: expr_dup_flags(u.where_.as_deref(), false),
        next: u.next.as_deref().map(upsert_dup),
        is_do_update: u.is_do_update,
        is_dup: false,
    })
}
