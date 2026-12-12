//! CREATE TRIGGER made into a schema object (`trigger.c`).
//!
//! As in [`super::build`], this runs while a schema is read; writing the
//! trigger's row and coding its program come with the code generator.

use crate::connection::limit;
use crate::printf::Arg;
use crate::util::bstr::bstr;
use crate::util::ctype::is_space;
use crate::vdbe::opcodes::op;
use crate::vdbe::program::P4;

use super::ast::*;
use super::attach::DbFixer;
use super::build::{check_object_name, has_explicit_nulls, locate_table_item, two_part_name};
use super::expr::{expr_dup_flags, list_dup_flags, select_dup, span_dup, src_list_dup, PExpr};
use super::parse::Parse;
use super::schema::*;
use super::select::{append_from_term, append_list, name_from_token, select_new};
use super::tk;

/// `%w`: double quotes doubled.
fn escape_w(z: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(z.len());
    for &c in z {
        v.push(c);
        if c == b'"' {
            v.push(c);
        }
    }
    v
}

/// `triggerSpanDup`: the text from `start` to `end`, white space made
/// blanks.
fn trigger_span_dup(sql: &[u8], start: usize, end: usize) -> Vec<u8> {
    let mut z = span_dup(sql, start, end);
    for c in &mut z {
        if is_space(*c) {
            *c = b' ';
        }
    }
    z
}

/// `sqlite3BeginTrigger`: start the trigger `n1[.n2]` (`p.new_trigger`).
#[allow(clippy::too_many_arguments)]
pub fn begin_trigger(
    p: &mut Parse,
    n1: &Token,
    n2: &Token,
    tr_tm: u8,
    op: u8,
    columns: Option<Box<IdList>>,
    table: Option<Box<SrcList>>,
    when: PExpr,
    is_temp: bool,
    no_err: bool,
) {
    p.new_trigger = None;
    let (mut i_db, name_tok) = if is_temp {
        if n2.n > 0 {
            p.error_msg("temporary trigger may not have qualified name");
            return;
        }
        (1, *n1)
    } else {
        match two_part_name(p, n1, n2) {
            Some(x) => x,
            None => return,
        }
    };
    let Some(mut table) = table else { return };
    if p.init_busy() && i_db != 1 {
        if let SrcU4::Database(_) = table.a[0].u4 {
            table.a[0].u4 = SrcU4::None;
        }
    }
    let first = locate_table_item(p, 0, &table.a[0]);
    table.a[0].fg.not_cte = true;
    if !p.init_busy() && n2.n == 0 && first.as_ref().is_some_and(|(d, _)| *d == 1) {
        i_db = 1;
    }
    let raw = p.text(&name_tok).to_vec();
    let mut fix = DbFixer::new(p, i_db, "trigger", raw);
    if fix.fix_src_list(Some(&mut table)) {
        return;
    }
    let orphan = |p: &mut Parse| {
        if p.db.init.i_db == 1 {
            p.db.init.orphan_trigger = true;
        }
    };
    let Some((i_tab_db, tab_name)) = locate_table_item(p, 0, &table.a[0]) else {
        orphan(p);
        return;
    };
    let tab = p.db.dbs[i_tab_db]
        .schema
        .tbl_hash
        .find(&tab_name)
        .expect("the table")
        .clone();
    if tab.is_virtual() {
        p.error_msg("cannot create triggers on virtual tables");
        orphan(p);
        return;
    }
    if tab.tab_flags & super::schema::tf::SHADOW != 0 && super::vtab::read_only_shadow_tables(p.db)
    {
        p.error_msg("cannot create triggers on shadow tables");
        orphan(p);
        return;
    }
    let Some(z_name) = name_from_token(p, Some(&name_tok)) else {
        return;
    };
    if check_object_name(p, &z_name, b"trigger", &tab.name) {
        return;
    }
    if !p.in_rename_object() && p.db.dbs[i_db].schema.trig_hash.find(&z_name).is_some() {
        if !no_err {
            let n = bstr(p.text(&name_tok));
            p.error_msg(format!("trigger {n} already exists"));
        } else if p.init_busy() {
            p.error_msg("");
        } else {
            p.code_verify_schema(i_db);
        }
        return;
    }
    if is_sqlite_name(&tab.name) {
        p.error_msg("cannot create trigger on system table");
        return;
    }
    let item_name = super::select::src_item_name(&table.a[0]);
    let item_name = bstr(&item_name);
    if tab.is_view() && tr_tm != tk::INSTEAD {
        let w = if tr_tm == tk::BEFORE {
            "BEFORE"
        } else {
            "AFTER"
        };
        p.error_msg(format!("cannot create {w} trigger on view: {item_name}"));
        orphan(p);
        return;
    }
    if !tab.is_view() && tr_tm == tk::INSTEAD {
        p.error_msg(format!(
            "cannot create INSTEAD OF trigger on table: {item_name}"
        ));
        orphan(p);
        return;
    }
    if !p.in_rename_object() {
        use super::auth::{action, denied, schema_table_name};
        let z_db = p.db.dbs[i_tab_db].name.clone().into_bytes();
        let z_db_trig = if is_temp {
            p.db.dbs[1].name.clone().into_bytes()
        } else {
            z_db.clone()
        };
        let code = if i_tab_db == 1 || is_temp {
            action::CREATE_TEMP_TRIGGER
        } else {
            action::CREATE_TRIGGER
        };
        if denied(p, code, Some(&z_name), Some(&tab.name), Some(&z_db_trig))
            || denied(
                p,
                action::INSERT,
                Some(schema_table_name(i_tab_db)),
                None,
                Some(&z_db),
            )
        {
            return;
        }
    }
    let tr_tm = if tr_tm == tk::INSTEAD {
        tk::BEFORE
    } else {
        tr_tm
    };
    let rename = p.in_rename_object();
    let tab_table = table.a[0].z_name.clone().unwrap_or_default();
    if rename {
        p.rename_token_remap(
            super::rename::key_name(&tab_table),
            super::rename::key_opt_name(&table.a[0].z_name),
        );
    }
    let when = if rename {
        when
    } else {
        expr_dup_flags(when.as_deref(), true)
    };
    p.new_trigger = Some(Box::new(Trigger {
        name: z_name,
        table: tab_table,
        op,
        tr_tm: if tr_tm == tk::BEFORE {
            TRIGGER_BEFORE
        } else {
            TRIGGER_AFTER
        },
        b_returning: false,
        when,
        columns,
        i_db,
        i_tab_db,
        steps: Vec::new(),
        fk_key: None,
    }));
}

/// `sqlite3FinishTrigger`: give the new trigger its program `steps` and,
/// while a schema is read, link it in.
pub fn finish_trigger(p: &mut Parse, steps: Vec<TriggerStep>, all: Token) {
    let Some(mut trig) = p.new_trigger.take() else {
        return;
    };
    if p.n_err > 0 {
        return;
    }
    let i_db = trig.i_db;
    trig.steps = steps;
    if trig.steps.len() as i64 > i64::from(p.limit(limit::TRIGGER_STEPS)) {
        p.error_msg(format!(
            "trigger \"{}\" contains too many steps",
            bstr(&escape_w(&trig.name))
        ));
        return;
    }
    let name = trig.name.clone();
    let mut fix = DbFixer::new(p, i_db, "trigger", name.clone());
    if fix.fix_trigger_steps(&mut trig.steps) || fix.fix_expr(trig.when.as_deref_mut()) {
        return;
    }
    if p.in_rename_object() {
        p.new_trigger = Some(trig);
        return;
    }
    if !p.init_busy() {
        if super::vtab::read_only_shadow_tables(p.db) {
            for st in &trig.steps {
                let Some(z) = st.src.as_deref().and_then(|s| s.a[0].z_name.clone()) else {
                    continue;
                };
                if super::build::shadow_table_name(p.db, &z) {
                    p.error_msg(format!(
                        "trigger \"{}\" may not write to shadow table \"{}\"",
                        bstr(&trig.name),
                        bstr(&z)
                    ));
                    return;
                }
            }
        }
        p.vdbe();
        super::delete::begin_write_operation(p, false, i_db);
        let z = p.text(&all).to_vec();
        let db_name = p.db.dbs[i_db].name.clone();
        super::build::nested_parse(
            p,
            "INSERT INTO %Q.sqlite_master VALUES('trigger',%Q,%Q,0,'CREATE TRIGGER %q')",
            &[
                Arg::from(db_name.as_str()),
                Arg::from(&name[..]),
                Arg::from(&trig.table[..]),
                Arg::from(&z[..]),
            ],
        );
        super::build::change_cookie(p, i_db);
        let w = crate::printf::mprintf_internal(
            i64::MAX,
            b"type='trigger' AND name='%q'",
            &[Arg::from(&name[..])],
        )
        .unwrap_or_default();
        let n_db = p.db.dbs.len();
        p.vdbe()
            .add_parse_schema_op(i_db as i32, Some(&String::from_utf8_lossy(&w)), 0, n_db);
        return;
    }
    let (i_tab_db, table) = (trig.i_tab_db, trig.table.clone());
    p.db.dbs[i_db].schema.trig_hash.insert(&name, *trig);
    if i_db == i_tab_db {
        if let Some(t) = p.db.dbs[i_tab_db].schema.tbl_hash.find_mut(&table) {
            t.triggers.insert(0, name);
        }
    }
}

/// `triggerStepAllocate`
fn step_allocate(
    p: &mut Parse,
    op: u8,
    tab: Option<Box<SrcList>>,
    start: usize,
    end: usize,
) -> Option<TriggerStep> {
    if p.n_err > 0 {
        return None;
    }
    let tab = tab?;
    let qualified = matches!(tab.a[0].u4, SrcU4::Database(_));
    if p.new_trigger.as_ref().is_some_and(|t| t.i_db != 1) && qualified {
        p.error_msg(
            "qualified table names are not allowed on INSERT, UPDATE, and DELETE statements \
             within triggers",
        );
        return None;
    }
    let src = src_list_dup(&tab, true);
    if p.in_rename_object() {
        p.rename_token_remap(
            super::rename::key_opt_name(&src.a[0].z_name),
            super::rename::key_opt_name(&tab.a[0].z_name),
        );
    }
    Some(TriggerStep {
        op,
        src: Some(src),
        span: Some(trigger_span_dup(&p.sql, start, end)),
        ..Default::default()
    })
}

/// `sqlite3TriggerSelectStep`
pub fn select_step(
    p: &Parse,
    select: Option<Box<Select>>,
    start: usize,
    end: usize,
) -> TriggerStep {
    TriggerStep {
        op: tk::SELECT,
        select,
        orconf: oe::DEFAULT,
        span: Some(trigger_span_dup(&p.sql, start, end)),
        ..Default::default()
    }
}

/// `sqlite3TriggerInsertStep`
#[allow(clippy::too_many_arguments)]
pub fn insert_step(
    p: &mut Parse,
    tab: Option<Box<SrcList>>,
    columns: Option<Box<IdList>>,
    select: Option<Box<Select>>,
    orconf: u8,
    upsert: Option<Box<Upsert>>,
    start: usize,
    end: usize,
) -> Option<TriggerStep> {
    let mut st = step_allocate(p, tk::INSERT, tab, start, end)?;
    st.select = if p.in_rename_object() {
        select
    } else {
        select.as_deref().map(|s| select_dup(s, true))
    };
    st.id_list = columns;
    st.orconf = orconf;
    if let Some(u) = &upsert {
        has_explicit_nulls(p, u.target.as_deref());
    }
    st.upsert = upsert;
    Some(st)
}

/// `sqlite3TriggerUpdateStep`
#[allow(clippy::too_many_arguments)]
pub fn update_step(
    p: &mut Parse,
    tab: Option<Box<SrcList>>,
    from: Option<Box<SrcList>>,
    list: Option<Box<ExprList>>,
    where_: PExpr,
    orconf: u8,
    start: usize,
    end: usize,
) -> Option<TriggerStep> {
    let mut st = step_allocate(p, tk::UPDATE, tab, start, end)?;
    let rename = p.in_rename_object();
    let mut from_dup;
    if rename {
        st.expr_list = list;
        st.where_ = where_;
        from_dup = from;
    } else {
        st.expr_list = list.as_deref().map(|l| list_dup_flags(l, true));
        st.where_ = expr_dup_flags(where_.as_deref(), true);
        from_dup = from.as_deref().map(|f| src_list_dup(f, true));
    }
    st.orconf = orconf;
    let wrap = if rename { None } else { from_dup.take() };
    if let Some(fd) = wrap {
        let sub = select_new(
            p,
            None,
            Some(fd),
            None,
            None,
            None,
            None,
            sf::NESTED_FROM,
            None,
        );
        from_dup = append_from_term(
            p,
            None,
            None,
            None,
            &Token::default(),
            Some(sub),
            OnOrUsing::None,
        );
    }
    if let Some(fd) = from_dup {
        if let Some(src) = st.src.take() {
            st.src = Some(append_list(p, src, Some(fd)));
        }
    }
    Some(st)
}

/// `sqlite3TriggerDeleteStep`
pub fn delete_step(
    p: &mut Parse,
    tab: Option<Box<SrcList>>,
    where_: PExpr,
    start: usize,
    end: usize,
) -> Option<TriggerStep> {
    let mut st = step_allocate(p, tk::DELETE, tab, start, end)?;
    st.where_ = if p.in_rename_object() {
        where_
    } else {
        expr_dup_flags(where_.as_deref(), true)
    };
    st.orconf = oe::DEFAULT;
    Some(st)
}

/// `sqlite3DropTriggerPtr`: the code to drop trigger `trig`.
pub fn drop_trigger_ptr(p: &mut Parse, trig: &Trigger) {
    let i_db = trig.i_db;
    // tableOfTrigger
    let tab_name = p.db.dbs[trig.i_tab_db]
        .schema
        .tbl_hash
        .find(&trig.table)
        .map(|t| t.name.clone());
    if let Some(tab_name) = tab_name {
        use super::auth::{action, denied, schema_table_name};
        let z_db = p.db.dbs[i_db].name.clone().into_bytes();
        let code = if i_db == 1 {
            action::DROP_TEMP_TRIGGER
        } else {
            action::DROP_TRIGGER
        };
        if denied(p, code, Some(&trig.name), Some(&tab_name), Some(&z_db))
            || denied(
                p,
                action::DELETE,
                Some(schema_table_name(i_db)),
                None,
                Some(&z_db),
            )
        {
            return;
        }
    }
    p.vdbe();
    let db_name = p.db.dbs[i_db].name.clone();
    super::build::nested_parse(
        p,
        "DELETE FROM %Q.sqlite_master WHERE name=%Q AND type='trigger'",
        &[Arg::from(db_name.as_str()), Arg::from(&trig.name[..])],
    );
    super::build::change_cookie(p, i_db);
    p.vdbe().add_op4(
        op::DROP_TRIGGER,
        i_db as i32,
        0,
        0,
        P4::Str(trig.name.clone()),
    );
}

/// `sqlite3DropTrigger`: DROP TRIGGER `name`.
pub fn drop_trigger(p: &mut Parse, name: &SrcList, no_err: bool) {
    if super::prepare::read_schema(p) != crate::error::ErrorCode::OK {
        return;
    }
    let it = &name.a[0];
    let z_db = match &it.u4 {
        SrcU4::Database(d) => Some(d.clone()),
        _ => None,
    };
    let tname = it.z_name.clone().unwrap_or_default();
    let mut found = None;
    for i in 0..p.db.dbs.len() {
        let j = if i < 2 { i ^ 1 } else { i };
        if let Some(d) = &z_db {
            let named = crate::util::strings::str_icmp(p.db.dbs[j].name.as_bytes(), d) == 0
                || (j == 0 && crate::util::strings::str_icmp(b"main", d) == 0);
            if !named {
                continue;
            }
        }
        if let Some(t) = p.db.dbs[j].schema.trig_hash.find(&tname) {
            found = Some(t.clone());
            break;
        }
    }
    let Some(trig) = found else {
        if !no_err {
            let n = super::select::src_item_name(it);
            p.error_msg(format!("no such trigger: {}", bstr(&n)));
        } else {
            super::build::code_verify_named_schema(p, z_db.as_deref());
        }
        p.check_schema = true;
        return;
    };
    drop_trigger_ptr(p, &trig);
}
