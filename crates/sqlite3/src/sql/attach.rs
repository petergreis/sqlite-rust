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
///
/// (The two functions, `attachFunc` and `detachFunc`, open and close the
/// database when the program runs; they come with the public API, Phase
/// 7.)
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
    // (Authorization comes with the authorizer.)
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
        imp: FuncImpl::None,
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
