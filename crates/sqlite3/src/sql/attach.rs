//! Fixing the objects of a view, trigger or index to one database (the
//! `DbFixer` of `attach.c`): their table names may not name another
//! database, and get bound to theirs.

use super::ast::*;
use super::parse::Parse;
use super::schema::TriggerStep;
use super::tk;
use super::walker::{walk_expr, walk_expr_list, walk_select, Walker, Wrc};
use crate::util::bstr::bstr;
use crate::vdbe::func::FuncImpl;
use crate::vdbe::opcodes::op;
use crate::vdbe::program::FuncDef;

/// `DbFixer`
#[derive(Debug)]
pub struct DbFixer<'p, 'a> {
    /// `pParse`
    pub p: &'p mut Parse<'a>,
    /// `zDb`'s database
    i_db: usize,
    /// `zType`: "view", "trigger" or "index".
    z_type: &'static str,
    /// `pName`: the name of the object, for messages.
    name: Vec<u8>,
    /// `bTemp`
    b_temp: bool,
}

impl<'p, 'a> DbFixer<'p, 'a> {
    /// `sqlite3FixInit`
    pub fn new(p: &'p mut Parse<'a>, i_db: usize, z_type: &'static str, name: Vec<u8>) -> Self {
        DbFixer {
            p,
            i_db,
            z_type,
            name,
            b_temp: i_db == 1,
        }
    }

    /// `sqlite3FixSrcList`: true on error.
    pub fn fix_src_list(&mut self, l: Option<&mut SrcList>) -> bool {
        let Some(l) = l else { return false };
        let mut s = Select {
            src: Some(Box::new(std::mem::take(l))),
            ..empty_select()
        };
        let r = walk_select(self, Some(&mut s));
        *l = *s.src.take().expect("the list");
        r
    }

    /// `sqlite3FixSelect`: true on error.
    pub fn fix_select(&mut self, s: Option<&mut Select>) -> bool {
        walk_select(self, s)
    }

    /// `sqlite3FixExpr`: true on error.
    pub fn fix_expr(&mut self, e: Option<&mut Expr>) -> bool {
        walk_expr(self, e)
    }

    /// `sqlite3FixTriggerStep`: true on error.
    pub fn fix_trigger_steps(&mut self, steps: &mut [TriggerStep]) -> bool {
        for st in steps {
            if walk_select(self, st.select.as_deref_mut())
                || walk_expr(self, st.where_.as_deref_mut())
                || walk_expr_list(self, st.expr_list.as_deref_mut())
                || self.fix_src_list(st.src.as_deref_mut())
            {
                return true;
            }
            let mut up = st.upsert.as_deref_mut();
            while let Some(u) = up {
                if walk_expr_list(self, u.target.as_deref_mut())
                    || walk_expr(self, u.target_where.as_deref_mut())
                    || walk_expr_list(self, u.set.as_deref_mut())
                    || walk_expr(self, u.where_.as_deref_mut())
                {
                    return true;
                }
                up = u.next.as_deref_mut();
            }
        }
        false
    }
}

/// A SELECT with nothing in it (C's zeroed `Select`).
pub fn empty_select() -> Select {
    Select {
        op: 0,
        n_select_row: 0,
        sel_flags: 0,
        i_limit: 0,
        i_offset: 0,
        sel_id: 0,
        e_list: None,
        src: None,
        where_: None,
        group_by: None,
        having: None,
        order_by: None,
        prior: None,
        limit: None,
        with: None,
        win: Vec::new(),
        win_defn: None,
    }
}

impl Walker for DbFixer<'_, '_> {
    /// `fixExprCb`
    fn expr(&mut self, e: &mut Expr) -> Wrc {
        if !self.b_temp {
            e.flags |= ep::FROM_DDL;
        }
        if e.op == tk::VARIABLE {
            if self.p.init_busy() {
                e.op = tk::NULL;
            } else {
                let msg = format!("{} cannot use variables", self.z_type);
                self.p.error_msg(msg);
                return Wrc::Abort;
            }
        }
        Wrc::Continue
    }

    /// `fixSelectCb`
    fn select(&mut self, s: &mut Select) -> Option<Wrc> {
        let i_db = self.i_db;
        let Some(src) = s.src.as_deref_mut() else {
            return Some(Wrc::Continue);
        };
        for i in 0..src.a.len() {
            let it = &mut src.a[i];
            if !self.b_temp && !it.fg.is_subquery {
                if !it.fg.fixed_schema {
                    if let SrcU4::Database(d) = &it.u4 {
                        if find_db_name(self.p, d) != Some(i_db) {
                            let msg = format!(
                                "{} {} cannot reference objects in database {}",
                                self.z_type,
                                bstr(&self.name),
                                bstr(d)
                            );
                            self.p.error_msg(msg);
                            return Some(Wrc::Abort);
                        }
                        it.fg.not_cte = true;
                        it.fg.had_schema = true;
                    }
                }
                it.u4 = SrcU4::Schema(i_db);
                it.fg.from_ddl = true;
                it.fg.fixed_schema = true;
            }
            if !src.a[i].fg.is_using {
                if let OnOrUsing::On(e) = &mut src.a[i].u3 {
                    if walk_expr(self, Some(e)) {
                        return Some(Wrc::Abort);
                    }
                }
            }
        }
        if let Some(w) = s.with.as_deref_mut() {
            for c in &mut w.a {
                if walk_select(self, c.select.as_deref_mut()) {
                    return Some(Wrc::Abort);
                }
            }
        }
        Some(Wrc::Continue)
    }

    /// (`sqlite3WalkWinDefnDummyCallback`)
    fn walks_win_defn(&self) -> bool {
        true
    }
}

/// `sqlite3FindDbName`: the database called `name` ("main" always names
/// the first).
pub fn find_db_name(p: &Parse, name: &[u8]) -> Option<usize> {
    let dbs = &p.db.dbs;
    for i in (0..dbs.len()).rev() {
        if crate::util::strings::str_icmp(dbs[i].name.as_bytes(), name) == 0 {
            return Some(i);
        }
        if i == 0 && crate::util::strings::str_icmp(b"main", name) == 0 {
            return Some(0);
        }
    }
    None
}

/// `resolveAttachExpr`: an identifier is taken as a string (`ATTACH foo AS
/// bar` means the file "foo"); anything else is resolved without a FROM
/// clause.  True on error.
fn resolve_attach_expr(p: &mut Parse, e: Option<&mut Expr>) -> bool {
    let Some(e) = e else { return false };
    if e.op == tk::ID {
        e.op = tk::STRING;
        return false;
    }
    let mut r = super::resolve::Resolver {
        p,
        stack: vec![super::resolve::NameCtx::default()],
    };
    r.resolve_expr_names(Some(e))
}

/// `codeAttach`: the code of ATTACH (`attach`: true) or DETACH, a call of
/// `sqlite_attach(filename, name, key)` or `sqlite_detach(name)`.
fn code_attach(
    p: &mut Parse,
    attach: bool,
    mut filename: Option<Box<Expr>>,
    mut dbname: Option<Box<Expr>>,
    mut key: Option<Box<Expr>>,
) {
    if super::prepare::read_schema(p) != crate::error::ErrorCode::OK || p.n_err > 0 {
        return;
    }
    if resolve_attach_expr(p, filename.as_deref_mut())
        || resolve_attach_expr(p, dbname.as_deref_mut())
        || resolve_attach_expr(p, key.as_deref_mut())
    {
        return;
    }
    // The argument the authorizer sees: the file name of ATTACH, the
    // name of DETACH (if a string).
    let auth_arg = if attach {
        filename.as_deref()
    } else {
        key.as_deref()
    };
    if let Some(e) = auth_arg {
        let z = if e.op == super::tk::STRING {
            e.token.clone()
        } else {
            None
        };
        let code = if attach {
            super::auth::action::ATTACH
        } else {
            super::auth::action::DETACH
        };
        if super::auth::auth_check(p, code, z.as_deref(), None, None) != super::auth::OK {
            return;
        }
    }
    p.vdbe();
    let reg_args = p.get_temp_range(4);
    for (k, e) in [filename, dbname, key].into_iter().enumerate() {
        match e {
            Some(mut e) => {
                super::exprcode::expr_code(p, &mut e, reg_args + k as i32);
            }
            None => {
                p.vdbe().add_op2(op::NULL, 0, reg_args + k as i32);
            }
        }
    }
    let (name, n_arg) = if attach {
        ("sqlite_attach", 3)
    } else {
        ("sqlite_detach", 1)
    };
    let func = std::sync::Arc::new(FuncDef {
        name: name.to_string(),
        n_arg,
        func_flags: 1, // SQLITE_UTF8
        imp: if attach {
            FuncImpl::Connection(std::sync::Arc::new(attach_func))
        } else {
            FuncImpl::Connection(std::sync::Arc::new(detach_func))
        },
    });
    p.vdbe().add_function_call(
        0,
        reg_args + 3 - i32::from(n_arg),
        reg_args + 3,
        i32::from(n_arg),
        func,
        0,
    );
    p.vdbe().add_op1(op::EXPIRE, i32::from(attach));
}

/// `sqlite3Detach`
pub fn detach(p: &mut Parse, dbname: Option<Box<Expr>>) {
    code_attach(p, false, None, None, dbname);
}

/// `sqlite3Attach`
pub fn attach(
    p: &mut Parse,
    filename: Option<Box<Expr>>,
    dbname: Option<Box<Expr>>,
    key: Option<Box<Expr>>,
) {
    code_attach(p, true, filename, dbname, key);
}

/// The text of an argument, or `""` for NULL.
fn arg_text(m: &mut crate::vdbe::Mem) -> Vec<u8> {
    let z = m
        .value_text(crate::utf::Encoding::Utf8)
        .map(<[u8]>::to_vec)
        .unwrap_or_default();
    z[..z.iter().position(|&c| c == 0).unwrap_or(z.len())].to_vec()
}

/// `attachFunc`: `sqlite_attach(FILE, NAME, KEY)` opens database FILE as
/// NAME and reads its schema.
fn attach_func(
    db: &mut crate::connection::Connection,
    argv: &mut [crate::vdbe::Mem],
) -> Result<crate::vdbe::Mem, (crate::error::ErrorCode, Vec<u8>)> {
    use crate::error::ErrorCode;
    let z_file = arg_text(&mut argv[0]);
    let z_name = arg_text(&mut argv[1]);
    let err = |m: String| (ErrorCode::ERROR, m.into_bytes());
    if db.init.reopen_memdb {
        return reopen_as_memdb(db);
    }
    let n_attached = db.limit(crate::connection::limit::ATTACHED);
    if db.dbs.len() as i64 >= i64::from(n_attached) + 2 {
        return Err(err(format!(
            "too many attached databases - max {n_attached}"
        )));
    }
    for i in 0..db.dbs.len() {
        if db_is_named(db, i, &z_name) {
            return Err(err(format!("database {} is already in use", bstr(&z_name))));
        }
    }
    let mut flags = db.open_flags;
    let vfs_name = db.vfs.name().to_string();
    let (pvfs, name) = crate::open::parse_uri(Some(&vfs_name), &z_file, &mut flags)
        .map_err(|(_, m)| (ErrorCode::ERROR, m.into_bytes()))?;
    if db.flags & crate::connection::flags::ATTACH_WRITE == 0 {
        flags &= !(0x04 | 0x02);
        flags |= 0x01;
    } else if db.flags & crate::connection::flags::ATTACH_CREATE == 0 {
        flags &= !0x04;
    }
    flags |= 0x0000_0100; // SQLITE_OPEN_MAIN_DB
    let i_db = db.dbs.len();
    let mut d = crate::connection::Db::new(&String::from_utf8_lossy(&z_name), None);
    d.safety_level = 3;
    db.dbs.push(d);
    let cfg = crate::open::db_config(db, i_db);
    let r = crate::btree::Btree::open(pvfs, Some(&name), cfg, 0, crate::os::OpenFlags(flags));
    let mut rc = ErrorCode::OK;
    let mut msg: Option<String> = None;
    match r {
        Ok(mut bt) => {
            let lock_mode = db.dflt_lock_mode;
            bt.pager_mut().locking_mode(i32::from(lock_mode));
            if let Some(sd) = db.dbs[0].bt.as_mut().map(|b| b.secure_delete(-1)) {
                bt.secure_delete(sd);
            }
            bt.set_pager_flags(3 | (db.flags & 0x38) as u32);
            bt.set_busy_handler(Some(db.btree_busy_handler()));
            db.dbs[i_db].bt = Some(bt);
        }
        Err(e) => rc = e,
    }
    if rc == ErrorCode::OK {
        db.init.i_db = 0;
        db.m_db_flags &= !crate::connection::DBFLAG_SCHEMA_KNOWN_OK;
        if let Err((e, m)) = super::prepare::init(db) {
            rc = e;
            msg = m.map(|m| String::from_utf8_lossy(&m).into_owned());
        }
    }
    if rc != ErrorCode::OK {
        let i = db.dbs.len() - 1;
        if let Some(bt) = db.dbs[i].bt.take() {
            let _ = bt.close();
        }
        db.reset_all_schemas();
        db.dbs.truncate(i);
        let m = if rc == ErrorCode::NOMEM || rc == ErrorCode::IOERR_NOMEM {
            "out of memory".to_string()
        } else {
            msg.unwrap_or_else(|| format!("unable to open database: {}", bstr(&z_file)))
        };
        return Err((rc, m.into_bytes()));
    }
    Ok(crate::vdbe::Mem::null())
}

/// `attachFunc` for `sqlite3_deserialize` (`REOPEN_AS_MEMDB`): close
/// database `db.init.i_db` and open it again as an empty memdb database
/// (its schema is read once the data is in place).
fn reopen_as_memdb(
    db: &mut crate::connection::Connection,
) -> Result<crate::vdbe::Mem, (crate::error::ErrorCode, Vec<u8>)> {
    use crate::error::ErrorCode;
    let i_db = db.init.i_db;
    if db.dbs[i_db]
        .bt
        .as_ref()
        .is_some_and(|b| b.txn_state() != crate::btree::trans::NONE || b.n_backup != 0)
    {
        return Err((ErrorCode::BUSY, Vec::new()));
    }
    let Some(vfs) = crate::os::vfs_find(Some("memdb")) else {
        return Ok(crate::vdbe::Mem::null());
    };
    let cfg = crate::open::db_config(db, i_db);
    let name = crate::os::FileName::new(b"x".to_vec());
    let mut bt = crate::btree::Btree::open(vfs, Some(&name), cfg, 0, crate::os::OpenFlags::MAIN_DB)
        .map_err(|rc| (rc, Vec::new()))?;
    // detachTempTriggers: TEMP triggers on its tables now belong to TEMP.
    if i_db != 1 {
        let names: Vec<Vec<u8>> = db.dbs[1]
            .schema
            .trig_hash
            .iter()
            .map(|(n, _)| n.to_vec())
            .collect();
        for n in names {
            if let Some(t) = db.dbs[1].schema.trig_hash.find_mut(&n) {
                if t.i_tab_db == i_db {
                    t.i_tab_db = 1;
                }
            }
        }
    }
    if let Some(old) = db.dbs[i_db].bt.take() {
        let _ = old.close();
    }
    db.dbs[i_db].schema_clear();
    db.expire_prepared_statements(1);
    // (What a real ATTACH does next.)
    let lock_mode = db.dflt_lock_mode;
    bt.pager_mut().locking_mode(i32::from(lock_mode));
    if let Some(sd) = db.dbs[0].bt.as_mut().map(|b| b.secure_delete(-1)) {
        bt.secure_delete(sd);
    }
    bt.set_pager_flags(3 | (db.flags & 0x38) as u32);
    bt.set_busy_handler(Some(db.btree_busy_handler()));
    db.dbs[i_db].bt = Some(bt);
    db.dbs[i_db].safety_level = 3;
    db.init.i_db = 0;
    db.m_db_flags &= !crate::connection::DBFLAG_SCHEMA_KNOWN_OK;
    Ok(crate::vdbe::Mem::null())
}

/// `sqlite3DbIsNamed`
fn db_is_named(db: &crate::connection::Connection, i: usize, name: &[u8]) -> bool {
    crate::util::strings::str_icmp(db.dbs[i].name.as_bytes(), name) == 0
        || (i == 0 && crate::util::strings::str_icmp(b"main", name) == 0)
}

/// `detachFunc`: `sqlite_detach(NAME)` closes the attached database NAME.
fn detach_func(
    db: &mut crate::connection::Connection,
    argv: &mut [crate::vdbe::Mem],
) -> Result<crate::vdbe::Mem, (crate::error::ErrorCode, Vec<u8>)> {
    use crate::error::ErrorCode;
    let z_name = arg_text(&mut argv[0]);
    let err = |m: String| Err((ErrorCode::ERROR, m.into_bytes()));
    let Some(i) =
        (0..db.dbs.len()).find(|&i| db.dbs[i].bt.is_some() && db_is_named(db, i, &z_name))
    else {
        return err(format!("no such database: {}", bstr(&z_name)));
    };
    if i < 2 {
        return err(format!("cannot detach database {}", bstr(&z_name)));
    }
    if db.dbs[i]
        .bt
        .as_ref()
        .is_some_and(|b| b.txn_state() != crate::btree::trans::NONE || b.n_backup != 0)
    {
        return err(format!("database {} is locked", bstr(&z_name)));
    }
    collapse_database(db, i);
    Ok(crate::vdbe::Mem::null())
}

/// `detachTempTriggers`, `sqlite3BtreeClose` and
/// `sqlite3CollapseDatabaseArray`: remove database `i`, renumbering the
/// databases after it (their schema objects record their database).
pub(crate) fn collapse_database(db: &mut crate::connection::Connection, i: usize) {
    if let Some(bt) = db.dbs[i].bt.take() {
        let _ = bt.close();
    }
    db.dbs.remove(i);
    let renum = |d: usize| if d > i { d - 1 } else { d };
    for (k, dbi) in db.dbs.iter_mut().enumerate() {
        let s = &mut dbi.schema;
        let names: Vec<Vec<u8>> = s.tbl_hash.iter().map(|(n, _)| n.to_vec()).collect();
        for n in names {
            let t = s.tbl_hash.find_mut(&n).expect("a table");
            t.i_db = renum(t.i_db);
            for x in &mut t.indexes {
                x.i_db = renum(x.i_db);
            }
        }
        let names: Vec<Vec<u8>> = s.trig_hash.iter().map(|(n, _)| n.to_vec()).collect();
        for n in names {
            let tr = s.trig_hash.find_mut(&n).expect("a trigger");
            tr.i_db = k;
            // detachTempTriggers: a TEMP trigger on a table of the
            // database detached now belongs to TEMP.
            tr.i_tab_db = if tr.i_tab_db == i {
                tr.i_db
            } else {
                renum(tr.i_tab_db)
            };
        }
    }
}
