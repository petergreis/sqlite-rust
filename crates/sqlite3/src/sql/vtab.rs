//! `vtab.c`: CREATE VIRTUAL TABLE, connecting a virtual table of the
//! schema to its module, `sqlite3_declare_vtab`, the virtual tables in a
//! transaction, and eponymous virtual tables.
//!
//! A [`Table`] of the schema is copied about freely, so the connected
//! object of a virtual table (C's `pTab->u.vtab.p`) is kept beside it, in
//! [`super::schema::Schema::vtabs`] by name (and, for an eponymous table,
//! in [`Connection::epo_vtabs`]); [`get_vtable`] finds it.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use crate::connection::Connection;
use crate::error::ErrorCode;
use crate::printf::Arg;
use crate::util::bstr::bstr;
use crate::util::strings::{str_icmp, strnicmp};
use crate::vdbe::opcodes::op;
use crate::vdbe::program::P4;
use crate::vtab::{CreateKind, ModuleEntry, VTable, VtabCtx, VtabError, VtabResult};

use super::ast::Token;
use super::parse::{Parse, parse_mode};
use super::schema::{Table, TableKind, colflag, tf};

/// The connected object of virtual table `t` (`sqlite3GetVTable`).
pub fn get_vtable(db: &Connection, t: &Table) -> Option<Arc<VTable>> {
    if t.tab_flags & tf::EPONYMOUS != 0 {
        db.epo_vtabs.find(&t.name).cloned()
    } else {
        db.dbs.get(t.i_db)?.schema.vtabs.find(&t.name).cloned()
    }
}

/// The table a constructor is building: of the schema, or eponymous.
fn table_mut<'d>(
    db: &'d mut Connection,
    i_db: usize,
    name: &[u8],
    epo: bool,
) -> Option<&'d mut Table> {
    if epo {
        db.epo_tabs.find_mut(name)
    } else {
        db.dbs.get_mut(i_db)?.schema.tbl_hash.find_mut(name)
    }
}

/// `addModuleArgument`
fn add_module_argument(p: &mut Parse, arg: Vec<u8>) {
    let n_col_limit = p.limit(crate::connection::limit::COLUMN);
    let Some(t) = p.new_table.as_deref_mut() else {
        return;
    };
    let name = t.name.clone();
    let TableKind::Virtual { args } = &mut t.kind else {
        return;
    };
    let too_many = args.len() as i32 + 3 >= n_col_limit;
    args.push(arg);
    if too_many {
        p.error_msg(format!("too many columns on {}", bstr(&name)));
    }
}

/// `sqlite3VtabBeginParse`: the start of CREATE VIRTUAL TABLE.
pub fn begin_parse(p: &mut Parse, n1: &Token, n2: &Token, module: &Token, if_not_exists: bool) {
    super::build::start_table(p, n1, n2, false, false, true, if_not_exists);
    let Some(t) = p.new_table.as_deref_mut() else {
        return;
    };
    t.kind = TableKind::Virtual { args: Vec::new() };
    let name = t.name.clone();
    let i_db = t.i_db;
    let m = super::select::name_from_token(p, Some(module)).unwrap_or_default();
    add_module_argument(p, m.clone());
    add_module_argument(p, Vec::new());
    add_module_argument(p, name.clone());
    if let (Some(z), Some(mz)) = (p.s_name_token.z, module.z) {
        p.s_name_token.n = mz + module.n - z;
    }
    // The second authorizer call: to create the virtual table.
    let z_db = p.db.dbs[i_db].name.clone().into_bytes();
    super::auth::denied(
        p,
        super::auth::action::CREATE_VTABLE,
        Some(&name),
        Some(&m),
        Some(&z_db),
    );
}

/// `addArgumentToVtab`
fn add_argument_to_vtab(p: &mut Parse) {
    if let Some(a) = p.s_arg {
        if p.new_table.is_some() {
            let z = p.text(&a).to_vec();
            add_module_argument(p, z);
        }
    }
}

/// `sqlite3VtabArgInit`
pub fn arg_init(p: &mut Parse) {
    add_argument_to_vtab(p);
    p.s_arg = None;
}

/// `sqlite3VtabArgExtend`
pub fn arg_extend(p: &mut Parse, t: &Token) {
    let Some(tz) = t.z else {
        return;
    };
    match &mut p.s_arg {
        None => p.s_arg = Some(*t),
        Some(a) => {
            let az = a.z.unwrap_or(tz);
            a.n = tz + t.n - az;
        }
    }
}

/// `sqlite3VtabFinishParse`: the end of CREATE VIRTUAL TABLE (`end`, the
/// closing parenthesis of its arguments).
pub fn finish_parse(p: &mut Parse, end: Option<&Token>) {
    if p.new_table.is_none() {
        return;
    }
    add_argument_to_vtab(p);
    p.s_arg = None;
    let n_arg = match &p.new_table.as_deref().expect("the table").kind {
        TableKind::Virtual { args } => args.len(),
        _ => 0,
    };
    if n_arg < 1 {
        return;
    }
    if !p.init_busy() {
        p.may_abort();
        if let (Some(e), Some(z)) = (end.and_then(|e| e.z.map(|ez| (ez, e.n))), p.s_name_token.z) {
            p.s_name_token.n = e.0 - z + e.1;
        }
        let mut stmt = b"CREATE VIRTUAL TABLE ".to_vec();
        stmt.extend_from_slice(p.text(&p.s_name_token.clone()));
        let t = p.new_table.as_deref().expect("the table");
        let (name, i_db) = (t.name.clone(), t.i_db);
        let db_name = p.db.dbs[i_db].name.clone();
        let reg_rowid = p.cr_reg_rowid;
        super::build::nested_parse(
            p,
            "UPDATE %Q.sqlite_master SET type='table', name=%Q, tbl_name=%Q, rootpage=0, sql=%Q WHERE rowid=#%d",
            &[
                Arg::from(db_name.as_str()),
                Arg::from(&name[..]),
                Arg::from(&name[..]),
                Arg::from(&stmt[..]),
                Arg::from(reg_rowid),
            ],
        );
        super::build::change_cookie(p, i_db);
        p.vdbe().add_op0(op::EXPIRE);
        let w = crate::printf::mprintf_internal(
            i64::MAX,
            b"name=%Q AND sql=%Q",
            &[Arg::from(&name[..]), Arg::from(&stmt[..])],
        )
        .unwrap_or_default();
        let n_db = p.db.dbs.len();
        p.vdbe().add_parse_schema_op(i_db as i32, Some(&w), 0, n_db);
        p.n_mem += 1;
        let i_reg = p.n_mem;
        p.vdbe().load_string(i_reg, &name[..]);
        p.vdbe().add_op2(op::V_CREATE, i_db as i32, i_reg);
    } else {
        // Reading the schema: the table goes into it.
        let t = p.new_table.take().expect("the table");
        let (i_db, name) = (t.i_db, t.name.clone());
        mark_all_shadow_tables_of(p.db, &t);
        let sch = &mut p.db.dbs[i_db].schema;
        sch.tbl_hash.insert(&name, *t);
        p.db.m_db_flags |= crate::connection::DBFLAG_SCHEMA_CHANGE;
    }
}

/// `sqlite3ReadOnlyShadowTables`: whether shadow tables may not be
/// written directly (`SQLITE_DBCONFIG_DEFENSIVE`, outside the methods of
/// virtual tables).
pub fn read_only_shadow_tables(db: &Connection) -> bool {
    db.flags & crate::connection::flags::DEFENSIVE != 0
        && db.vtab_ctx.is_empty()
        && db.n_vdbe_exec == 0
        && db.v_trans.is_some()
}

/// `sqlite3MarkAllShadowTablesOf`
pub fn mark_all_shadow_tables_of(db: &mut Connection, t: &Table) {
    let TableKind::Virtual { args } = &t.kind else {
        return;
    };
    let Some(m) = args.first().and_then(|a| db.modules.find(a)).cloned() else {
        return;
    };
    let n = t.name.len();
    let Some(sch) = db.dbs.get_mut(t.i_db).map(|d| &mut d.schema) else {
        return;
    };
    let names: Vec<Vec<u8>> = sch.tbl_hash.keys().map(<[u8]>::to_vec).collect();
    for on in names {
        let Some(other) = sch.tbl_hash.find_mut(&on) else {
            continue;
        };
        if !other.is_ordinary() || other.tab_flags & tf::SHADOW != 0 {
            continue;
        }
        if other.name.len() > n
            && strnicmp(Some(&other.name), Some(&t.name), n as i32) == 0
            && other.name[n] == b'_'
            && m.module.shadow_name(&other.name[n + 1..]) == Some(true)
        {
            other.tab_flags |= tf::SHADOW;
        }
    }
}

/// `sqlite3IsShadowTableOf`: whether `name` is a shadow table of virtual
/// table `t`.
pub fn is_shadow_table_of(db: &Connection, t: &Table, name: &[u8]) -> bool {
    let TableKind::Virtual { args } = &t.kind else {
        return false;
    };
    let n = t.name.len();
    if name.len() <= n || strnicmp(Some(name), Some(&t.name), n as i32) != 0 || name[n] != b'_' {
        return false;
    }
    let Some(m) = args.first().and_then(|a| db.modules.find(a)) else {
        return false;
    };
    m.module.shadow_name(&name[n + 1..]) == Some(true)
}

/// `vtabCallConstructor`: connect (or, for `create`, create) the virtual
/// table `name` of database `i_db` (or the eponymous table `name`) with
/// module `m`.  On failure, the result code and message.
fn call_constructor(
    db: &mut Connection,
    i_db: usize,
    name: &[u8],
    epo: bool,
    m: &Arc<ModuleEntry>,
    create: bool,
) -> Result<(), (ErrorCode, Vec<u8>)> {
    if db
        .vtab_ctx
        .iter()
        .any(|c| c.eponymous == epo && c.i_db == i_db && str_icmp(&c.name, name) == 0)
    {
        return Err((
            ErrorCode::LOCKED,
            format!("vtable constructor called recursively: {}", bstr(name)).into_bytes(),
        ));
    }
    let z_db = db.dbs[i_db].name.clone().into_bytes();
    let Some(t) = table_mut(db, i_db, name, epo) else {
        return Err((ErrorCode::ERROR, b"no such table".to_vec()));
    };
    let mut args = match &mut t.kind {
        TableKind::Virtual { args } => {
            if args.len() > 1 {
                args[1] = z_db;
            }
            args.clone()
        }
        _ => Vec::new(),
    };
    if args.len() > 2 {
        // (The table name as the table has it now.)
        args[2] = t.name.clone();
    }
    db.vtab_ctx.push(VtabCtx {
        i_db,
        name: name.to_vec(),
        eponymous: epo,
        b_declared: false,
        declared: None,
        b_constraint: false,
        b_all_schemas: false,
        e_vtab_risk: crate::vtab::risk::NORMAL,
        module_update: m.module.has_update(),
    });
    let module = m.module.clone();
    let r = if create {
        module.create(db, &args)
    } else {
        module.connect(db, &args)
    };
    let ctx = db.vtab_ctx.pop().expect("the constructor's context");
    let vtab = match r {
        Err(e) => {
            let msg = e.msg.unwrap_or_else(|| {
                format!("vtable constructor failed: {}", bstr(name)).into_bytes()
            });
            return Err((e.code, msg));
        }
        Ok(v) => v,
    };
    if !ctx.b_declared {
        return Err((
            ErrorCode::ERROR,
            format!("vtable constructor did not declare schema: {}", bstr(name)).into_bytes(),
        ));
    }
    let writable = vtab.writable();
    if let (None, Some(decl)) = (ctx.module_update, ctx.declared.as_deref()) {
        // WITHOUT ROWID virtual tables must be read-only or else have a
        // single-column PRIMARY KEY (sqlite3_declare_vtab's check, which
        // C makes with the module's xUpdate before the table exists).
        if !decl.has_rowid()
            && writable
            && decl
                .indexes
                .iter()
                .find(|x| x.is_primary_key())
                .map_or(0, |x| x.n_key_col)
                != 1
        {
            return Err((
                ErrorCode::ERROR,
                format!("vtable constructor failed: {}", bstr(name)).into_bytes(),
            ));
        }
    }
    let vt = Arc::new(VTable::new(m.clone(), vtab, &ctx));
    let Some(t) = table_mut(db, i_db, name, epo) else {
        return Err((ErrorCode::ERROR, b"no such table".to_vec()));
    };
    if t.cols.is_empty() {
        if let Some(decl) = ctx.declared {
            let decl = *decl;
            t.n_nv_col = decl.cols.len() as i16;
            t.cols = decl.cols;
            t.tab_flags |= decl.tab_flags & (tf::WITHOUT_ROWID | tf::NO_VISIBLE_ROWID);
            t.indexes = decl
                .indexes
                .into_iter()
                .map(|mut x| {
                    x.table = t.name.clone();
                    x.i_db = t.i_db;
                    x
                })
                .collect();
        }
    }
    let mut ooo_hidden = 0;
    for c in &mut t.cols {
        let ty = c.type_.clone().unwrap_or_default();
        let n = ty.len();
        let at = (0..n).find(|&i| {
            strnicmp(Some(&ty[i..]), Some(b"hidden"), 6) == 0
                && (i == 0 || ty[i - 1] == b' ')
                && (i + 6 >= n || ty[i + 6] == b' ')
        });
        match at {
            Some(i) => {
                let n_del = 6 + usize::from(i + 6 < n);
                let mut z = ty[..i].to_vec();
                z.extend_from_slice(&ty[(i + n_del).min(n)..]);
                if i == z.len() && i > 0 {
                    // The token was last: drop the space before it.
                    z.truncate(i - 1);
                }
                if c.col_flags & colflag::HASTYPE != 0 {
                    c.type_ = Some(z);
                }
                c.col_flags |= colflag::HIDDEN;
                t.tab_flags |= tf::HAS_HIDDEN;
                ooo_hidden = tf::OOO_HIDDEN;
            }
            None => t.tab_flags |= ooo_hidden,
        }
    }
    let tname = t.name.clone();
    if epo {
        db.epo_vtabs.insert(&tname, vt);
    } else {
        db.dbs[i_db].schema.vtabs.insert(&tname, vt);
    }
    Ok(())
}

/// `sqlite3VtabCallConnect`: make sure virtual table `name` of database
/// `i_db` is connected.
pub fn call_connect(p: &mut Parse, i_db: usize, name: &[u8], epo: bool) -> ErrorCode {
    let t = if epo {
        p.db.epo_tabs.find(name)
    } else {
        p.db.dbs[i_db].schema.tbl_hash.find(name)
    };
    let Some(t) = t else {
        return ErrorCode::OK;
    };
    if get_vtable(p.db, t).is_some() {
        return ErrorCode::OK;
    }
    let z_mod = match &t.kind {
        TableKind::Virtual { args } => args.first().cloned().unwrap_or_default(),
        _ => return ErrorCode::OK,
    };
    let Some(m) = p.db.modules.find(&z_mod).cloned() else {
        p.error_msg(format!("no such module: {}", bstr(&z_mod)));
        return ErrorCode::ERROR;
    };
    match call_constructor(p.db, i_db, name, epo, &m, false) {
        Err((rc, msg)) => {
            p.error_msg_bytes(msg);
            p.rc = rc;
            rc
        }
        Ok(()) => {
            if let Some(t) = table_mut(p.db, i_db, name, epo).cloned() {
                mark_all_shadow_tables_of(p.db, &t);
            }
            ErrorCode::OK
        }
    }
}

/// `sqlite3VtabCallCreate` (`OP_VCreate`): create virtual table `name` of
/// database `i_db`.
pub fn call_create(
    db: &mut Connection,
    i_db: usize,
    name: &[u8],
) -> Result<(), (ErrorCode, Vec<u8>)> {
    let z_mod = db.dbs[i_db]
        .schema
        .tbl_hash
        .find(name)
        .and_then(|t| match &t.kind {
            TableKind::Virtual { args } => args.first().cloned(),
            _ => None,
        })
        .unwrap_or_default();
    let m = db
        .modules
        .find(&z_mod)
        .filter(|m| m.module.create_kind() != CreateKind::EponymousOnly)
        .cloned();
    let Some(m) = m else {
        return Err((
            ErrorCode::ERROR,
            format!("no such module: {}", bstr(&z_mod)).into_bytes(),
        ));
    };
    call_constructor(db, i_db, name, false, &m, true)?;
    let vt = db.dbs[i_db]
        .schema
        .tbl_hash
        .find(name)
        .and_then(|t| get_vtable(db, t));
    if let (Some(vt), Some(list)) = (vt, db.v_trans.as_mut()) {
        list.push(vt);
    }
    Ok(())
}

/// `sqlite3VtabCallDestroy` (`OP_VDestroy`): call the `xDestroy` of
/// virtual table `name` of database `i_db`, which is being dropped.
pub fn call_destroy(db: &mut Connection, i_db: usize, name: &[u8]) -> VtabResult<()> {
    let Some(vt) = db.dbs[i_db].schema.vtabs.find(name).cloned() else {
        return Ok(());
    };
    if vt.n_cursor.load(Ordering::Relaxed) > 0 {
        return Err(VtabError::code(ErrorCode::LOCKED));
    }
    let r = vt.lock()?.destroy(db);
    if r.is_ok() {
        vt.destroyed.store(true, Ordering::Relaxed);
        db.dbs[i_db].schema.vtabs.remove(name);
    }
    r
}

/// `sqlite3VtabSync`: the `xSync` of each table in the transaction.
pub fn sync(db: &mut Connection) -> VtabResult<()> {
    let Some(list) = db.v_trans.take() else {
        return Ok(());
    };
    let mut r = Ok(());
    for vt in &list {
        if vt.destroyed.load(Ordering::Relaxed) {
            continue;
        }
        r = vt.lock().and_then(|mut v| v.sync(db));
        if r.is_err() {
            break;
        }
    }
    db.v_trans = Some(list);
    r
}

/// `callFinaliser`: commit (or roll back) each table in the transaction,
/// and empty the list.
fn call_finaliser(db: &mut Connection, commit: bool) {
    run_deferred_finalisers(db);
    let list = match db.v_trans.as_mut() {
        Some(l) => std::mem::take(l),
        None => return,
    };
    for vt in &list {
        if vt.destroyed.load(Ordering::Relaxed) {
            continue;
        }
        if vt.is_busy() {
            // A method of this table is running (and its SQL ended the
            // transaction): the call waits until it returns.
            db.v_trans_deferred.push((vt.clone(), commit));
        } else if let Ok(mut v) = vt.lock() {
            let _ = if commit { v.commit(db) } else { v.rollback(db) };
        }
        vt.i_savepoint.store(0, Ordering::Relaxed);
    }
}

/// The `xCommit`/`xRollback` calls that waited for a method of their
/// table to return (see `Connection::v_trans_deferred`).
pub fn run_deferred_finalisers(db: &mut Connection) {
    if db.v_trans_deferred.is_empty() {
        return;
    }
    let list = std::mem::take(&mut db.v_trans_deferred);
    for (vt, commit) in list {
        if vt.destroyed.load(Ordering::Relaxed) {
            continue;
        }
        if vt.is_busy() {
            db.v_trans_deferred.push((vt, commit));
        } else if let Ok(mut v) = vt.lock() {
            let _ = if commit { v.commit(db) } else { v.rollback(db) };
        }
    }
}

/// `sqlite3VtabRollback`
pub fn rollback(db: &mut Connection) {
    call_finaliser(db, false);
}

/// `sqlite3VtabCommit`
pub fn commit(db: &mut Connection) {
    call_finaliser(db, true);
}

/// `sqlite3VtabBegin` (`OP_VBegin`): add `vt` to the transaction.
pub fn begin(db: &mut Connection, vt: Option<&Arc<VTable>>) -> VtabResult<()> {
    if db.v_trans.is_none() {
        return Err(VtabError::code(ErrorCode::LOCKED));
    }
    let Some(vt) = vt else {
        return Ok(());
    };
    if !vt.lock()?.transactional() {
        return Ok(());
    }
    if db
        .v_trans
        .as_ref()
        .is_some_and(|l| l.iter().any(|x| Arc::ptr_eq(x, vt)))
    {
        return Ok(());
    }
    vt.lock()?.begin(db)?;
    let i_svpt = db.n_statement + db.n_savepoint;
    if let Some(l) = db.v_trans.as_mut() {
        l.push(vt.clone());
    }
    if i_svpt > 0 {
        vt.i_savepoint.store(i_svpt, Ordering::Relaxed);
        vt.lock()?.savepoint(db, i_svpt - 1)?;
    }
    Ok(())
}

/// `SAVEPOINT_BEGIN`
pub const SAVEPOINT_BEGIN: i32 = 0;
/// `SAVEPOINT_RELEASE`
pub const SAVEPOINT_RELEASE: i32 = 1;
/// `SAVEPOINT_ROLLBACK`
pub const SAVEPOINT_ROLLBACK: i32 = 2;

/// `sqlite3VtabSavepoint`: begin, release or roll back to savepoint
/// `i_savepoint` in each table in the transaction.
pub fn savepoint(db: &mut Connection, op_: i32, i_savepoint: i32) -> VtabResult<()> {
    let Some(list) = db.v_trans.clone() else {
        return Ok(());
    };
    for vt in &list {
        if vt.destroyed.load(Ordering::Relaxed) {
            continue;
        }
        if op_ == SAVEPOINT_BEGIN {
            vt.i_savepoint.store(i_savepoint + 1, Ordering::Relaxed);
        }
        if vt.i_savepoint.load(Ordering::Relaxed) > i_savepoint {
            let saved = db.flags & crate::connection::flags::DEFENSIVE;
            db.flags &= !crate::connection::flags::DEFENSIVE;
            // A table whose own method runs the statement that opens or
            // closes this savepoint (a write to a shadow table that has a
            // trigger, say) is in the middle of that method: C calls it
            // again here, which the port's tables are not built for, so
            // it is left out.
            if vt.is_busy() {
                continue;
            }
            let r = vt.lock().and_then(|mut v| match op_ {
                SAVEPOINT_BEGIN => v.savepoint(db, i_savepoint),
                SAVEPOINT_ROLLBACK => v.rollback_to(db, i_savepoint),
                _ => v.release(db, i_savepoint),
            });
            db.flags |= saved;
            r?;
        }
    }
    Ok(())
}

/// `sqlite3VtabOverloadFunction`: the function `def` of `n_arg`
/// arguments, or the one the virtual table of the column `arg` puts in
/// its place.
pub fn overload_function(
    db: &Connection,
    def: Arc<crate::vdbe::program::FuncDef>,
    n_arg: i32,
    arg: &super::ast::Expr,
) -> Arc<crate::vdbe::program::FuncDef> {
    if arg.op != super::tk::COLUMN {
        return def;
    }
    let super::ast::ExprY::Tab(tref) = &arg.y else {
        return def;
    };
    let vt = super::exprinfo::with_tab(db, tref, |t| {
        if t.is_virtual() {
            get_vtable(db, t)
        } else {
            None
        }
    })
    .flatten();
    let Some(vt) = vt else {
        return def;
    };
    let found = vt
        .lock()
        .ok()
        .and_then(|v| v.find_function(n_arg, def.name.as_bytes()));
    match found {
        Some((rc, imp)) if rc != 0 => {
            let mut d = (*def).clone();
            d.imp = imp;
            d.func_flags |= 0x0010; // SQLITE_FUNC_EPHEM
            Arc::new(d)
        }
        _ => def,
    }
}

/// `sqlite3VtabMakeWritable`: the statement writes virtual table `vt`
/// (an `OP_VBegin` for it goes at the start of the program).
pub fn make_writable(p: &mut Parse, vt: &Arc<VTable>) {
    if !p.vtab_lock.iter().any(|x| Arc::ptr_eq(x, vt)) {
        p.vtab_lock.push(vt.clone());
    }
}

/// `sqlite3VtabEponymousTableInit`: make the eponymous table of module
/// `m`, if it has one.  False if it has none.
pub fn eponymous_table_init(p: &mut Parse, m: &Arc<ModuleEntry>) -> bool {
    if p.db.epo_tabs.find(&m.name).is_some() {
        return true;
    }
    if m.module.create_kind() == CreateKind::Separate {
        return false;
    }
    let t = Table {
        name: m.name.clone(),
        n_tab_ref: 1,
        i_pkey: -1,
        tab_flags: tf::EPONYMOUS,
        i_db: 0,
        n_row_log_est: 200,
        kind: TableKind::Virtual {
            args: vec![m.name.clone(), Vec::new(), m.name.clone()],
        },
        ..Default::default()
    };
    let name = m.name.clone();
    p.db.epo_tabs.insert(&name, t);
    p.db.n_schema_lock += 1;
    let r = call_constructor(p.db, 0, &name, true, m, false);
    p.db.n_schema_lock -= 1;
    if let Err((rc, msg)) = r {
        p.error_msg_bytes(msg);
        p.rc = rc;
        eponymous_table_clear(p.db, &name);
    }
    true
}

/// `sqlite3VtabEponymousTableClear`
pub fn eponymous_table_clear(db: &mut Connection, name: &[u8]) {
    db.epo_tabs.remove(name);
    db.epo_vtabs.remove(name);
}

impl Connection {
    /// Table `name` of database `i_db` as [`super::build::locate_table`]
    /// gives it: of the schema, or (for database 0) an eponymous virtual
    /// table.
    pub fn located_table(&self, i_db: usize, name: &[u8]) -> Option<&Table> {
        match self.dbs.get(i_db)?.schema.tbl_hash.find(name) {
            Some(t) => Some(t),
            None if i_db == 0 => self.epo_tabs.find(name),
            None => None,
        }
    }

    /// `sqlite3_create_module_v2`: register module `m` as `name` (or, with
    /// `None`, remove the module called `name`).
    pub fn create_module(
        &mut self,
        name: &str,
        m: Option<Arc<dyn crate::vtab::Module>>,
    ) -> ErrorCode {
        eponymous_table_clear(self, name.as_bytes());
        match m {
            Some(m) => {
                let e = Arc::new(ModuleEntry {
                    name: name.as_bytes().to_vec(),
                    module: m,
                });
                self.modules.insert(name.as_bytes(), e);
            }
            None => {
                self.modules.remove(name.as_bytes());
            }
        }
        self.api_exit(ErrorCode::OK)
    }

    /// `sqlite3_drop_modules`: remove every module but those of `keep`.
    pub fn drop_modules(&mut self, keep: Option<&[&str]>) -> ErrorCode {
        let names: Vec<Vec<u8>> = self.modules.iter().map(|(_, m)| m.name.clone()).collect();
        for n in names {
            if let Some(k) = keep {
                if k.iter().any(|x| x.as_bytes() == &n[..]) {
                    continue;
                }
            }
            self.create_module(&String::from_utf8_lossy(&n), None);
        }
        ErrorCode::OK
    }

    /// `sqlite3_declare_vtab`: declare the columns of the virtual table
    /// whose constructor is running, with a CREATE TABLE statement.
    pub fn declare_vtab(&mut self, sql: &str) -> ErrorCode {
        use crate::parse::token::Tk;
        let mut z = sql.as_bytes();
        for want in [Tk::Create, Tk::Table] {
            let mut tt;
            loop {
                let (n, t) = crate::parse::tokenize::get_token(z);
                z = &z[n.min(z.len())..];
                tt = t;
                if !(t == Tk::Space || t == Tk::Comment) || n == 0 {
                    break;
                }
            }
            if tt != want {
                self.error_with_msg(ErrorCode::ERROR, "syntax error");
                return ErrorCode::ERROR;
            }
        }
        match self.vtab_ctx.last() {
            Some(c) if !c.b_declared => {}
            _ => {
                self.error(ErrorCode::MISUSE);
                return ErrorCode::MISUSE;
            }
        }
        let init_busy = self.init.busy;
        self.init.busy = 0;
        let mut p = Parse::new(self, sql.as_bytes());
        p.e_parse_mode = parse_mode::DECLARE_VTAB;
        p.disable_triggers = true;
        p.n_query_loop = 1;
        super::grammar::run_parser(&mut p);
        let ok = p.n_err == 0 && p.z_err_msg.is_none() && p.new_table.is_some();
        let err = p.z_err_msg.take();
        let new_table = p.new_table.take();
        drop(p);
        self.init.busy = init_busy;
        if ok {
            let c = self.vtab_ctx.last_mut().expect("the constructor's context");
            // WITHOUT ROWID virtual tables must be read-only or else have
            // a single-column PRIMARY KEY (the table is declared anyway).
            let bad = c.module_update == Some(true)
                && new_table.as_deref().is_some_and(|t| {
                    !t.has_rowid()
                        && t.indexes
                            .iter()
                            .find(|x| x.is_primary_key())
                            .map_or(0, |x| x.n_key_col)
                            != 1
                });
            c.declared = new_table;
            c.b_declared = true;
            self.api_exit(if bad { ErrorCode::ERROR } else { ErrorCode::OK })
        } else {
            match err {
                Some(m) => self.error_with_msg(ErrorCode::ERROR, m),
                None => self.error(ErrorCode::ERROR),
            }
            self.api_exit(ErrorCode::ERROR)
        }
    }

    /// `sqlite3_vtab_config`: an option of the virtual table whose
    /// constructor is running.
    pub fn vtab_config(&mut self, op_: i32, arg: i32) -> ErrorCode {
        use crate::vtab::config;
        let Some(c) = self.vtab_ctx.last_mut() else {
            self.error(ErrorCode::MISUSE);
            return ErrorCode::MISUSE;
        };
        match op_ {
            config::CONSTRAINT_SUPPORT => c.b_constraint = arg != 0,
            config::INNOCUOUS => c.e_vtab_risk = crate::vtab::risk::LOW,
            config::DIRECTONLY => c.e_vtab_risk = crate::vtab::risk::HIGH,
            config::USES_ALL_SCHEMAS => c.b_all_schemas = true,
            _ => {
                self.error(ErrorCode::MISUSE);
                return ErrorCode::MISUSE;
            }
        }
        ErrorCode::OK
    }

    /// `sqlite3_vtab_on_conflict`: the conflict mode of the `xUpdate`
    /// running (`SQLITE_ROLLBACK`, `SQLITE_ABORT`, ...).
    pub fn vtab_on_conflict(&self) -> i32 {
        // SQLITE_ROLLBACK, SQLITE_ABORT, SQLITE_FAIL, SQLITE_IGNORE,
        // SQLITE_REPLACE
        const MAP: [i32; 5] = [1, 4, 3, 2, 5];
        MAP[usize::from(self.vtab_on_conflict.clamp(1, 5)) - 1]
    }
}

/// `sqlite3VtabArgExtend` and friends need [`Parse::s_arg`]; the OP_VBegin
/// of [`make_writable`] is coded by `finish_coding`.
pub fn code_vtab_locks(p: &mut Parse) {
    for vt in std::mem::take(&mut p.vtab_lock) {
        p.vdbe().add_op4(op::V_BEGIN, 0, 0, 0, P4::Vtab(vt));
    }
}
