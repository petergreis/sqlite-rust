//! The authorizer.
//!
//! Port of `auth.c`: `sqlite3_set_authorizer`, `sqlite3AuthCheck`,
//! `sqlite3AuthReadCol`, `sqlite3AuthRead` and the auth context
//! (`sqlite3AuthContextPush`/`Pop`, here [`Parse::auth_context`] saved and
//! restored by the caller).  The callback is a closure; the names it gets
//! are C's strings (`None` for C's NULL).

use super::parse::Parse;
use crate::connection::Connection;
use crate::error::ErrorCode;

/// `SQLITE_OK`: allow.
pub const OK: i32 = 0;
/// `SQLITE_DENY`: fail the statement with "not authorized".
pub const DENY: i32 = 1;
/// `SQLITE_IGNORE`: leave the action out (a column read gives NULL).
pub const IGNORE: i32 = 2;

/// The action codes (`SQLITE_CREATE_INDEX`, ...).
pub mod action {
    #![allow(missing_docs)]
    pub const CREATE_INDEX: i32 = 1;
    pub const CREATE_TABLE: i32 = 2;
    pub const CREATE_TEMP_INDEX: i32 = 3;
    pub const CREATE_TEMP_TABLE: i32 = 4;
    pub const CREATE_TEMP_TRIGGER: i32 = 5;
    pub const CREATE_TEMP_VIEW: i32 = 6;
    pub const CREATE_TRIGGER: i32 = 7;
    pub const CREATE_VIEW: i32 = 8;
    pub const DELETE: i32 = 9;
    pub const DROP_INDEX: i32 = 10;
    pub const DROP_TABLE: i32 = 11;
    pub const DROP_TEMP_INDEX: i32 = 12;
    pub const DROP_TEMP_TABLE: i32 = 13;
    pub const DROP_TEMP_TRIGGER: i32 = 14;
    pub const DROP_TEMP_VIEW: i32 = 15;
    pub const DROP_TRIGGER: i32 = 16;
    pub const DROP_VIEW: i32 = 17;
    pub const INSERT: i32 = 18;
    pub const PRAGMA: i32 = 19;
    pub const READ: i32 = 20;
    pub const SELECT: i32 = 21;
    pub const TRANSACTION: i32 = 22;
    pub const UPDATE: i32 = 23;
    pub const ATTACH: i32 = 24;
    pub const DETACH: i32 = 25;
    pub const ALTER_TABLE: i32 = 26;
    pub const REINDEX: i32 = 27;
    pub const ANALYZE: i32 = 28;
    pub const CREATE_VTABLE: i32 = 29;
    pub const DROP_VTABLE: i32 = 30;
    pub const FUNCTION: i32 = 31;
    pub const SAVEPOINT: i32 = 32;
    pub const RECURSIVE: i32 = 33;
}

/// `sqlite3_set_authorizer`'s callback: the action code, its two
/// arguments, the database's name and the innermost trigger or view
/// (`zAuthContext`); returns [`OK`], [`DENY`] or [`IGNORE`].
pub type AuthFn =
    dyn FnMut(i32, Option<&str>, Option<&str>, Option<&str>, Option<&str>) -> i32 + Send;

fn s(z: Option<&[u8]>) -> Option<std::borrow::Cow<'_, str>> {
    z.map(String::from_utf8_lossy)
}

impl Connection {
    /// `sqlite3_set_authorizer`: check each action of the statements
    /// prepared from now on with `f` (`None`: allow all).  Statements
    /// already prepared are prepared again.
    pub fn set_authorizer(&mut self, f: Option<Box<AuthFn>>) {
        self.auth_cb = f.map(crate::hooks::Hook);
        self.expire_prepared_statements(1);
    }

    fn call_auth(
        &mut self,
        code: i32,
        a1: Option<&[u8]>,
        a2: Option<&[u8]>,
        a3: Option<&[u8]>,
        ctx: Option<&[u8]>,
    ) -> i32 {
        let (a1, a2, a3, ctx) = (s(a1), s(a2), s(a3), s(ctx));
        match self.auth_cb.as_mut() {
            Some(h) => (h.0)(
                code,
                a1.as_deref(),
                a2.as_deref(),
                a3.as_deref(),
                ctx.as_deref(),
            ),
            None => OK,
        }
    }
}

/// `sqliteAuthBadReturnCode`
fn bad_return_code(p: &mut Parse) {
    p.error_msg("authorizer malfunction");
    p.rc = ErrorCode::ERROR;
}

/// `sqlite3AuthCheck`: ask the authorizer about action `code`; the result
/// is [`OK`], [`DENY`] (the error is recorded) or [`IGNORE`].
pub fn auth_check(
    p: &mut Parse,
    code: i32,
    a1: Option<&[u8]>,
    a2: Option<&[u8]>,
    a3: Option<&[u8]>,
) -> i32 {
    if p.db.auth_cb.is_none() || p.db.init.busy != 0 {
        return OK;
    }
    // realAuthCheck: not while sqlite3_declare_vtab or a rename parses.
    if p.e_parse_mode != 0 {
        return OK;
    }
    let ctx = p.auth_context.clone();
    let rc = p.db.call_auth(code, a1, a2, a3, ctx.as_deref());
    if rc == DENY {
        p.error_msg("not authorized");
        p.rc = ErrorCode::AUTH;
        rc
    } else if rc != OK && rc != IGNORE {
        bad_return_code(p);
        DENY
    } else {
        rc
    }
}

/// `sqlite3AuthReadCol`: may column `col` of table `tab` in database
/// `i_db` be read?
pub fn auth_read_col(p: &mut Parse, tab: &[u8], col: &[u8], i_db: usize) -> i32 {
    if p.db.init.busy != 0 {
        return OK;
    }
    let z_db = p.db.dbs[i_db].name.clone().into_bytes();
    let ctx = p.auth_context.clone();
    let rc = p.db.call_auth(
        action::READ,
        Some(tab),
        Some(col),
        Some(&z_db),
        ctx.as_deref(),
    );
    if rc == DENY {
        let mut z = Vec::new();
        if p.db.dbs.len() > 2 || i_db != 0 {
            z.extend_from_slice(&z_db);
            z.push(b'.');
        }
        z.extend_from_slice(tab);
        z.push(b'.');
        z.extend_from_slice(col);
        let mut m = b"access to ".to_vec();
        m.extend_from_slice(&z);
        m.extend_from_slice(b" is prohibited");
        p.error_msg_bytes(m);
        p.rc = ErrorCode::AUTH;
    } else if rc != IGNORE && rc != OK {
        bad_return_code(p);
    }
    rc
}

/// `authFunctions` / `sqlite3FuncAuth`: send each function `e` calls to the
/// authorizer; a refusal is the error "not authorized to use function".
pub fn func_auth(p: &mut Parse, e: &super::ast::Expr) -> bool {
    if e.op == super::tk::FUNCTION {
        let rc = auth_check(p, action::FUNCTION, None, e.token.as_deref(), None);
        if rc != OK {
            let mut m = b"not authorized to use function: ".to_vec();
            m.extend_from_slice(e.token.as_deref().unwrap_or_default());
            p.error_msg_bytes(m);
            return false;
        }
    }
    // (sqlite3WalkExpr: not into subqueries, which have no walker here.)
    {
        if let Some(l) = &e.left {
            if !func_auth(p, l) {
                return false;
            }
        }
        if let Some(r) = &e.right {
            if !func_auth(p, r) {
                return false;
            }
        }
        if let super::ast::ExprX::List(l) = &e.x {
            for it in &l.a {
                if let Some(x) = &it.expr {
                    if !func_auth(p, x) {
                        return false;
                    }
                }
            }
        }
    }
    true
}

/// `sqlite3ColumnExprAuth`: the DEFAULT (or generated) expression of
/// column `i` of `tab`, after asking the authorizer about the functions it
/// calls.
pub fn column_expr_auth(
    p: &mut Parse,
    tab: &super::schema::Table,
    i: usize,
) -> Option<super::ast::Expr> {
    let e = tab.column_expr(i).cloned();
    if p.db.auth_cb.is_some() {
        if let Some(e) = &e {
            func_auth(p, e);
        }
    }
    e
}

/// `SCHEMA_TABLE(iDb)`: the legacy name of a database's schema table, as
/// the authorizer is told it.
pub fn schema_table_name(i_db: usize) -> &'static [u8] {
    if i_db == 1 {
        b"sqlite_temp_master"
    } else {
        b"sqlite_master"
    }
}

/// [`auth_check`] with names: whether the action was refused (C's
/// `if( sqlite3AuthCheck(...) ) goto error`).
pub fn denied(
    p: &mut Parse,
    code: i32,
    a1: Option<&[u8]>,
    a2: Option<&[u8]>,
    a3: Option<&[u8]>,
) -> bool {
    auth_check(p, code, a1, a2, a3) != OK
}
