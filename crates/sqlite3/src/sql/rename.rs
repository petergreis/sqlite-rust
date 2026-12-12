//! The rename-token machinery of `alter.c` (`sqlite3RenameTokenMap` and
//! friends) and the SQL functions of ALTER TABLE RENAME and DROP COLUMN
//! that use it.
//!
//! A parse in [`parse_mode::RENAME`] remembers which token of the SQL text
//! each name and expression came from.  C keys that list by the object's
//! address; so does the port, with the address of an [`Expr`] node, or of
//! the heap text of a name (a `Vec<u8>` keeps its buffer while it is moved
//! about), or one past an object's address for a second key on the same
//! object (`&pExpr->y.pTab`, `&pTab->iPKey`).  The keys are only compared,
//! never followed.

use super::ast::*;
use super::parse::{parse_mode, Parse};
use super::walker::{walk_expr, walk_expr_list, Walker, Wrc};

/// The key of an expression node.
pub fn key_expr(e: &Expr) -> usize {
    e as *const Expr as usize
}

/// The key of an expression's table reference (`&pExpr->y.pTab`).
pub fn key_ytab(e: &Expr) -> usize {
    key_expr(e) + 1
}

/// The key of a name: the address of its text.
pub fn key_name(z: &[u8]) -> usize {
    z.as_ptr() as usize
}

/// The key of an optional name (0 for none).
pub fn key_opt_name(z: &Option<Vec<u8>>) -> usize {
    z.as_deref().map_or(0, key_name)
}

/// The key of a table's INTEGER PRIMARY KEY (`&pTab->iPKey`).
pub fn key_ipkey(t: &super::schema::Table) -> usize {
    t as *const super::schema::Table as usize + 1
}

/// `renameUnmapExprCb` and `renameUnmapSelectCb`: forget the tokens of
/// everything in an expression.
struct Unmap<'p, 'a> {
    p: &'p mut Parse<'a>,
}

impl Walker for Unmap<'_, '_> {
    fn expr(&mut self, e: &mut Expr) -> Wrc {
        self.p.rename_token_remap(0, key_expr(e));
        if matches!(e.y, ExprY::Tab(_)) {
            self.p.rename_token_remap(0, key_ytab(e));
        }
        Wrc::Continue
    }

    fn select(&mut self, s: &mut Select) -> Option<Wrc> {
        if self.p.n_err > 0 {
            return Some(Wrc::Abort);
        }
        if s.sel_flags & (sf::VIEW | sf::COPY_CTE) != 0 {
            return Some(Wrc::Prune);
        }
        if let Some(l) = s.e_list.as_deref() {
            for it in &l.a {
                if it.z_ename.is_some() && it.e_ename == ename::NAME {
                    self.p.rename_token_remap(0, key_opt_name(&it.z_ename));
                }
            }
        }
        if let Some(src) = s.src.as_deref_mut() {
            for it in &mut src.a {
                self.p.rename_token_remap(0, key_opt_name(&it.z_name));
                if !it.fg.is_using {
                    if let OnOrUsing::On(e) = &mut it.u3 {
                        walk_expr(self, Some(e));
                    }
                } else if let OnOrUsing::Using(ids) = &it.u3 {
                    for n in &ids.a {
                        self.p.rename_token_remap(0, key_opt_name(n));
                    }
                }
            }
        }
        rename_walk_with(self, s);
        Some(Wrc::Continue)
    }

    fn walks_win_defn(&self) -> bool {
        true
    }
}

/// A walker that knows its parse (for [`rename_walk_with`]).
pub trait RenameWalker<'a>: Walker {
    /// The parse.
    fn parse(&mut self) -> &mut Parse<'a>;
}

impl<'a> RenameWalker<'a> for Unmap<'_, 'a> {
    fn parse(&mut self) -> &mut Parse<'a> {
        self.p
    }
}

/// `renameWalkWith`: walk the CTEs of a SELECT's WITH clause (resolving
/// them first if the SELECT has not been expanded yet).
pub fn rename_walk_with<'a, W: RenameWalker<'a>>(w: &mut W, s: &mut Select) {
    let Some(with) = s.with.as_deref_mut() else {
        return;
    };
    let expanded = with
        .a
        .first()
        .and_then(|c| c.select.as_deref())
        .is_some_and(|sel| sel.sel_flags & sf::EXPANDED != 0);
    let pushed = if !expanded {
        // Push a copy of the WITH clause, for the CTEs to see each other.
        let copy = with.clone();
        w.parse().with.push(copy);
        true
    } else {
        false
    };
    for cte in &mut with.a {
        if let Some(sel) = cte.select.as_deref_mut() {
            if pushed {
                super::select_prep::select_prep(w.parse(), sel, &mut Vec::new());
            }
            super::walker::walk_select(w, Some(sel));
        }
        expr_list_unmap(w.parse(), cte.cols.as_deref_mut());
    }
    if pushed {
        w.parse().with.pop();
    }
}

/// `sqlite3RenameExprUnmap`: forget the tokens of an expression about to
/// be deleted, so that a later object at its address is not mistaken for
/// it.
pub fn expr_unmap(p: &mut Parse, e: Option<&mut Expr>) {
    let mode = p.e_parse_mode;
    p.e_parse_mode = parse_mode::UNMAP;
    walk_expr(&mut Unmap { p }, e);
    p.e_parse_mode = mode;
}

/// `sqlite3RenameExprlistUnmap`
pub fn expr_list_unmap(p: &mut Parse, l: Option<&mut ExprList>) {
    let Some(l) = l else {
        return;
    };
    let mode = p.e_parse_mode;
    p.e_parse_mode = parse_mode::UNMAP;
    {
        let mut w = UnmapExprsOnly { p: &mut *p };
        walk_expr_list(&mut w, Some(l));
    }
    p.e_parse_mode = mode;
    for it in &l.a {
        if it.e_ename == ename::NAME {
            p.rename_token_remap(0, key_opt_name(&it.z_ename));
        }
    }
}

/// `sqlite3RenameExprlistUnmap`'s walker: only `renameUnmapExprCb`.
struct UnmapExprsOnly<'p, 'a> {
    p: &'p mut Parse<'a>,
}

impl Walker for UnmapExprsOnly<'_, '_> {
    fn expr(&mut self, e: &mut Expr) -> Wrc {
        self.p.rename_token_remap(0, key_expr(e));
        if matches!(e.y, ExprY::Tab(_)) {
            self.p.rename_token_remap(0, key_ytab(e));
        }
        Wrc::Continue
    }
}

// ---------------------------------------------------------------------------
// Finding and editing tokens
// ---------------------------------------------------------------------------

use super::parse::RenameToken;
use super::schema::{Table, TableKind};
use crate::connection::Connection;
use crate::error::ErrorCode;
use crate::utf::Encoding;
use crate::util::strings::str_icmp;
use crate::vdbe::Mem;

/// A function result or error.
type FnResult = Result<Mem, (ErrorCode, Vec<u8>)>;

/// The table a rename is about (`RenameCtx.pTab`), as names in parse
/// trees refer to it.
#[derive(Debug, Clone, Default)]
pub struct TabTarget {
    /// The schema table (database and name), if any.
    pub schema: Option<(usize, Vec<u8>)>,
    /// Whether [`TabRef::Owner`] (an expression of the table being
    /// walked) means the target.
    pub owner: bool,
}

impl TabTarget {
    /// `p->pTab == pExpr->y.pTab` (or a FROM item's table).
    fn is(&self, r: &TabRef) -> bool {
        match r {
            TabRef::Owner => self.owner,
            TabRef::Schema { i_db, name } => self
                .schema
                .as_ref()
                .is_some_and(|(d, n)| d == i_db && str_icmp(n, name) == 0),
            TabRef::Eph(_) => false,
        }
    }
}

/// `RenameCtx`: the tokens found to replace.
#[derive(Debug, Default)]
pub struct RenameCtx {
    /// `pList`: the newest first.
    list: Vec<RenameToken>,
    /// `iCol`: the column renamed (-1 for the INTEGER PRIMARY KEY).
    i_col: i32,
    /// `pTab`
    tab: TabTarget,
}

/// `renameTokenFind`: the token mapped to `key`, moved to `ctx`'s list if
/// given.
fn token_find(p: &mut Parse, ctx: Option<&mut RenameCtx>, key: usize) -> Option<Token> {
    if key == 0 {
        return None;
    }
    let i = p.rename.iter().position(|r| r.p == key)?;
    let t = p.rename[i];
    if let Some(c) = ctx {
        p.rename.remove(i);
        c.list.insert(0, t);
    }
    Some(t.t)
}

/// `renameEditSql`: `sql` with each token of `ctx` replaced by `new`
/// (quoted unless an identifier character starts the old token and
/// `quote` is false), or, with no `new`, each double-quoted string made a
/// single-quoted one.
fn edit_sql(ctx: &mut RenameCtx, sql: &[u8], new: Option<&[u8]>, quote: bool) -> Vec<u8> {
    let sql = &sql[..sql.iter().position(|&c| c == 0).unwrap_or(sql.len())];
    let at = |i: usize| sql.get(i).copied().unwrap_or(0);
    let z_quot: Vec<u8> = new.map_or_else(Vec::new, |n| {
        let mut q = vec![b'"'];
        for &c in n {
            q.push(c);
            if c == b'"' {
                q.push(b'"');
            }
        }
        q.extend_from_slice(b"\" ");
        q
    });
    let n_quot = z_quot.len().saturating_sub(1);
    let mut out = sql.to_vec();
    while !ctx.list.is_empty() {
        // renameColumnTokenNext: the token furthest into the text.
        let mut best = 0;
        for (k, t) in ctx.list.iter().enumerate().skip(1) {
            if t.t.z > ctx.list[best].t.z {
                best = k;
            }
        }
        let tok = ctx.list.remove(best).t;
        let off = tok.z.unwrap_or(0);
        let replace: Vec<u8> = match new {
            Some(n) => {
                if !quote && crate::util::ctype::is_id_char(at(off)) {
                    n.to_vec()
                } else {
                    let mut k = n_quot;
                    if at(off + tok.n) == b'"' {
                        k += 1;
                    }
                    z_quot[..k].to_vec()
                }
            }
            None => {
                let raw = &sql[off..off + tok.n];
                let z = crate::util::strings::dequote(raw).unwrap_or_else(|| raw.to_vec());
                let z = &z[..z.iter().position(|&c| c == 0).unwrap_or(z.len())];
                let mut q = vec![b'\''];
                for &c in z {
                    q.push(c);
                    if c == b'\'' {
                        q.push(b'\'');
                    }
                }
                q.push(b'\'');
                if at(off + tok.n) == b'\'' {
                    q.push(b' ');
                }
                q
            }
        };
        out.splice(off..off + tok.n, replace);
    }
    out
}

// ---------------------------------------------------------------------------
// Walkers
// ---------------------------------------------------------------------------

/// What a rename walk looks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Find {
    /// `renameColumnExprCb`
    Column,
    /// `renameTableExprCb` and `renameTableSelectCb`
    Table,
    /// `renameQuotefixExprCb`
    Quotefix,
}

/// The rename walkers of `alter.c`.
struct RenameWalk<'p, 'a, 'c> {
    p: &'p mut Parse<'a>,
    ctx: &'c mut RenameCtx,
    find: Find,
}

impl Walker for RenameWalk<'_, '_, '_> {
    fn expr(&mut self, e: &mut Expr) -> Wrc {
        match self.find {
            Find::Column => {
                let is_col = |e: &Expr, ctx: &RenameCtx| i32::from(e.i_column) == ctx.i_col;
                if e.op == super::tk::TRIGGER && is_col(e, self.ctx) {
                    let tt = self.p.trigger_tab.as_deref().map(|t| TabRef::Schema {
                        i_db: t.i_db,
                        name: t.name.clone(),
                    });
                    if tt.is_some_and(|r| self.ctx.tab.is(&r)) {
                        token_find(self.p, Some(self.ctx), key_expr(e));
                    }
                } else if e.op == super::tk::COLUMN && is_col(e, self.ctx) {
                    if let ExprY::Tab(r) = &e.y {
                        if self.ctx.tab.is(r) {
                            token_find(self.p, Some(self.ctx), key_expr(e));
                        }
                    }
                }
            }
            Find::Table => {
                if e.op == super::tk::COLUMN {
                    if let ExprY::Tab(r) = &e.y {
                        if self.ctx.tab.is(r) {
                            token_find(self.p, Some(self.ctx), key_ytab(e));
                        }
                    }
                }
            }
            Find::Quotefix => {
                if e.op == super::tk::STRING && e.has(ep::DBL_QUOTED) {
                    token_find(self.p, Some(self.ctx), key_expr(e));
                }
            }
        }
        Wrc::Continue
    }

    fn select(&mut self, s: &mut Select) -> Option<Wrc> {
        if s.sel_flags & (sf::VIEW | sf::COPY_CTE) != 0 {
            return Some(Wrc::Prune);
        }
        if self.find == Find::Table {
            let Some(src) = s.src.as_deref() else {
                return Some(Wrc::Abort);
            };
            for it in &src.a {
                if it.tab.as_ref().is_some_and(|r| self.ctx.tab.is(r)) {
                    token_find(self.p, Some(self.ctx), key_opt_name(&it.z_name));
                }
            }
        }
        rename_walk_with(self, s);
        Some(Wrc::Continue)
    }

    fn walks_win_defn(&self) -> bool {
        true
    }
}

impl<'a> RenameWalker<'a> for RenameWalk<'_, 'a, '_> {
    fn parse(&mut self) -> &mut Parse<'a> {
        self.p
    }
}

/// `renameWalkTrigger`: walk the expressions and SELECTs of the trigger
/// being renamed.
fn walk_trigger(w: &mut RenameWalk<'_, '_, '_>, trig: &mut super::schema::Trigger) {
    walk_expr(w, trig.when.as_deref_mut());
    for st in &mut trig.steps {
        super::walker::walk_select(w, st.select.as_deref_mut());
        walk_expr(w, st.where_.as_deref_mut());
        walk_expr_list(w, st.expr_list.as_deref_mut());
        if let Some(u) = st.upsert.as_deref_mut() {
            walk_expr_list(w, u.target.as_deref_mut());
            walk_expr_list(w, u.set.as_deref_mut());
            walk_expr(w, u.where_.as_deref_mut());
            walk_expr(w, u.target_where.as_deref_mut());
        }
        if let Some(src) = st.src.as_deref_mut() {
            for it in &mut src.a {
                if it.fg.is_subquery {
                    if let SrcU4::Subq(q) = &mut it.u4 {
                        super::walker::walk_select(w, Some(&mut q.select));
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Parsing schema SQL for a rename
// ---------------------------------------------------------------------------

/// `renameParseSql`: parse `sql` (a CREATE statement of database `z_db`,
/// or of TEMP) remembering its tokens.  The parse and the result code.
fn parse_sql<'a>(
    db: &'a mut Connection,
    z_db: &[u8],
    sql: &[u8],
    b_temp: bool,
) -> (Parse<'a>, ErrorCode) {
    let i_db = if b_temp {
        1
    } else {
        super::build::find_db_name(db, z_db).unwrap_or(0)
    };
    let starts_create = sql.len() >= 7 && sql[..7].eq_ignore_ascii_case(b"CREATE ");
    let mut p = Parse::new(db, sql);
    if !starts_create {
        return (p, ErrorCode::CORRUPT);
    }
    p.db.init.i_db = i_db;
    p.e_parse_mode = parse_mode::RENAME;
    let flags = p.db.flags;
    p.db.flags |= crate::connection::flags::COMMENTS;
    super::grammar::run_parser(&mut p);
    p.db.flags = flags;
    let mut rc = if p.z_err_msg.is_some() || (p.rc != ErrorCode::OK && p.rc != ErrorCode::DONE) {
        ErrorCode::ERROR
    } else {
        ErrorCode::OK
    };
    if rc == ErrorCode::OK
        && p.new_table.is_none()
        && p.new_index.is_empty()
        && p.new_trigger.is_none()
    {
        rc = ErrorCode::CORRUPT;
    }
    p.db.init.i_db = 0;
    (p, rc)
}

/// `renameParseCleanup`: what the parse built is dropped; a CREATE
/// TABLE's foreign keys leave `fkeyHash` with it.
fn parse_cleanup(p: &mut Parse) {
    if let Some(t) = p.new_table.take() {
        super::build::fkey_unlink(p.db, &t);
    }
    p.new_index.clear();
    p.new_trigger = None;
}

/// `renameSetENames`
fn set_enames(l: Option<&mut ExprList>, val: u8) {
    if let Some(l) = l {
        for it in &mut l.a {
            it.e_ename = val;
        }
    }
}

/// `renameResolveTrigger`: resolve the names in the trigger being
/// renamed (`trig`, taken out of the parse).
fn resolve_trigger(p: &mut Parse, trig: &mut super::schema::Trigger) -> ErrorCode {
    use super::resolve::{NameCtx, Resolver};
    let tab = p.db.dbs[trig.i_tab_db]
        .schema
        .tbl_hash
        .find(&trig.table)
        .cloned();
    p.trigger_tab = tab.map(Box::new);
    p.e_trigger_op = trig.op;
    let mut rc = ErrorCode::OK;
    if let Some(t) = p.trigger_tab.as_deref() {
        let r = TabRef::Schema {
            i_db: t.i_db,
            name: t.name.clone(),
        };
        if super::select_prep::view_get_column_names(p, &r) {
            rc = ErrorCode::ERROR;
        }
        // (The copy again, with the view's columns now known.)
        let tab = p.db.dbs[trig.i_tab_db]
            .schema
            .tbl_hash
            .find(&trig.table)
            .cloned();
        p.trigger_tab = tab.map(Box::new);
    }
    if rc == ErrorCode::OK && trig.when.is_some() {
        let mut r = Resolver {
            p: &mut *p,
            stack: vec![NameCtx::default()],
        };
        if r.resolve_expr_names(trig.when.as_deref_mut()) {
            rc = ErrorCode::ERROR;
        }
    }
    for st in &mut trig.steps {
        if rc != ErrorCode::OK {
            break;
        }
        if let Some(sel) = st.select.as_deref_mut() {
            super::select_prep::select_prep(p, sel, &mut Vec::new());
            if p.n_err > 0 {
                rc = p.rc;
            }
        }
        if rc == ErrorCode::OK && st.src.is_some() {
            let src = super::expr::src_list_dup(st.src.as_deref().expect("a FROM clause"), false);
            let had_list = st.expr_list.is_some();
            let el = st.expr_list.take();
            let mut sel =
                super::select::select_new(p, el, Some(src), None, None, None, None, 0, None);
            set_enames(sel.e_list.as_deref_mut(), ename::SPAN);
            super::select_prep::select_prep(p, &mut sel, &mut Vec::new());
            set_enames(sel.e_list.as_deref_mut(), ename::NAME);
            rc = if p.n_err > 0 {
                ErrorCode::ERROR
            } else {
                ErrorCode::OK
            };
            let src = sel.src.take();
            // (The step keeps its list; select_new made a "*" list if it
            // had none.)
            if had_list {
                st.expr_list = sel.e_list.take();
            }
            if let Some(s) = st.src.as_deref_mut() {
                for it in &mut s.a {
                    if rc != ErrorCode::OK {
                        break;
                    }
                    if it.fg.is_subquery {
                        if let SrcU4::Subq(q) = &mut it.u4 {
                            super::select_prep::select_prep(p, &mut q.select, &mut Vec::new());
                        }
                    }
                }
            }
            let mut nc = NameCtx {
                src,
                ..Default::default()
            };
            if st.upsert.is_some() && rc == ErrorCode::OK {
                let target = nc
                    .src
                    .as_deref()
                    .and_then(|s| s.a.first())
                    .and_then(|it| it.tab.clone())
                    .and_then(|r| super::exprinfo::with_tab(p.db, &r, |t| t.clone()));
                if let Some(t) = target {
                    nc.upsert = Some((Box::new(t), 0));
                }
            }
            let mut r = Resolver {
                p: &mut *p,
                stack: vec![nc],
            };
            if rc == ErrorCode::OK && r.resolve_expr_names(st.where_.as_deref_mut()) {
                rc = ErrorCode::ERROR;
            }
            if rc == ErrorCode::OK && r.resolve_expr_list_names(st.expr_list.as_deref_mut()) {
                rc = ErrorCode::ERROR;
            }
            if rc == ErrorCode::OK {
                if let Some(u) = st.upsert.as_deref_mut() {
                    r.stack[0].nc_flags = super::resolve::ncf::U_UPSERT;
                    if r.resolve_expr_list_names(u.target.as_deref_mut())
                        || r.resolve_expr_list_names(u.set.as_deref_mut())
                        || r.resolve_expr_names(u.where_.as_deref_mut())
                        || r.resolve_expr_names(u.target_where.as_deref_mut())
                    {
                        rc = ErrorCode::ERROR;
                    }
                    r.stack[0].nc_flags = 0;
                }
            }
        }
    }
    rc
}

// ---------------------------------------------------------------------------
// The SQL functions
// ---------------------------------------------------------------------------

/// `sqlite3_value_text`, up to a NUL as C sees it.
fn arg_text(m: &mut Mem) -> Option<Vec<u8>> {
    let z = m.value_text(Encoding::Utf8)?;
    Some(z[..z.iter().position(|&c| c == 0).unwrap_or(z.len())].to_vec())
}

/// The result text.
fn text_result(z: &[u8]) -> FnResult {
    Ok(Mem::from_text(z, Encoding::Utf8))
}

/// `renameColumnParseError`: "error in TYPE NAME[ WHEN]: MSG".
fn parse_error(z_when: &[u8], z_type: &[u8], z_name: &[u8], msg: &[u8]) -> (ErrorCode, Vec<u8>) {
    let mut m = b"error in ".to_vec();
    m.extend_from_slice(z_type);
    m.push(b' ');
    m.extend_from_slice(z_name);
    if !z_when.is_empty() {
        m.push(b' ');
        m.extend_from_slice(z_when);
    }
    m.extend_from_slice(b": ");
    m.extend_from_slice(msg);
    (ErrorCode::ERROR, m)
}

/// The failure of a rename function: the SQL unchanged with a writable
/// schema, the parse's error, or the code.
fn rename_failure(
    db: &Connection,
    rc: ErrorCode,
    err: Option<Vec<u8>>,
    orig: &Mem,
    z_type: &[u8],
    z_name: &[u8],
) -> FnResult {
    if rc == ErrorCode::ERROR && super::build::writable_schema(db) {
        return Ok(orig.clone());
    }
    match err {
        Some(m) => Err(parse_error(b"", z_type, z_name, &m)),
        None => Err((rc, rc.errstr().as_bytes().to_vec())),
    }
}

/// `renameColumnElistNames`
fn find_elist_names(p: &mut Parse, ctx: &mut RenameCtx, l: Option<&ExprList>, z_old: &[u8]) {
    if let Some(l) = l {
        for it in &l.a {
            if it.e_ename == ename::NAME
                && it
                    .z_ename
                    .as_deref()
                    .is_some_and(|n| str_icmp(n, z_old) == 0)
            {
                token_find(p, Some(ctx), key_opt_name(&it.z_ename));
            }
        }
    }
}

/// `renameColumnIdlistNames`
fn find_idlist_names(p: &mut Parse, ctx: &mut RenameCtx, l: Option<&IdList>, z_old: &[u8]) {
    if let Some(l) = l {
        for n in &l.a {
            if n.as_deref().is_some_and(|n| str_icmp(n, z_old) == 0) {
                token_find(p, Some(ctx), key_opt_name(n));
            }
        }
    }
}

/// Walk each generated column's (and DEFAULT's) expression of `t`.
fn walk_column_exprs(w: &mut RenameWalk<'_, '_, '_>, t: &mut Table) {
    if let TableKind::Ordinary { dflt: Some(l), .. } = &mut t.kind {
        for c in &t.cols {
            if c.i_dflt > 0 {
                if let Some(it) = l.a.get_mut(usize::from(c.i_dflt) - 1) {
                    walk_expr(w, it.expr.as_deref_mut());
                }
            }
        }
    }
}

/// `renameColumnFunc`: `sqlite_rename_column(SQL, TYPE, NAME, DB, TABLE,
/// ICOL, NEW, QUOTE, TEMP)`: SQL with column ICOL of TABLE renamed NEW.
pub fn rename_column_func(db: &mut Connection, argv: &mut [Mem]) -> FnResult {
    // (No authorizer while the schema's SQL is parsed again.)
    without_auth(db, |db| rename_column_func_body(db, argv))
}

fn rename_column_func_body(db: &mut Connection, argv: &mut [Mem]) -> FnResult {
    let z_sql = arg_text(&mut argv[0]);
    let z_type = arg_text(&mut argv[1]).unwrap_or_default();
    let z_name = arg_text(&mut argv[2]).unwrap_or_default();
    let z_db = arg_text(&mut argv[3]).unwrap_or_default();
    let z_table = arg_text(&mut argv[4]);
    let i_col = argv[5].int_value() as i32;
    let z_new = arg_text(&mut argv[6]);
    let b_quote = argv[7].int_value() != 0;
    let b_temp = argv[8].int_value() != 0;
    let (Some(z_sql), Some(z_table), Some(z_new)) = (z_sql, z_table, z_new) else {
        return Ok(Mem::null());
    };
    if i_col < 0 {
        return Ok(Mem::null());
    }
    let Some(tab) = super::build::find_table(db, &z_table, Some(&z_db)).cloned() else {
        return Ok(Mem::null());
    };
    if i_col as usize >= tab.cols.len() {
        return Ok(Mem::null());
    }
    let z_old = tab.cols[i_col as usize].name.clone();
    let mut ctx = RenameCtx {
        i_col: if i_col == i32::from(tab.i_pkey) {
            -1
        } else {
            i_col
        },
        tab: TabTarget {
            schema: Some((tab.i_db, tab.name.clone())),
            owner: false,
        },
        ..Default::default()
    };
    let orig = argv[0].clone();
    let (mut p, mut rc) = parse_sql(db, &z_db, &z_sql, b_temp);
    let mut out = None;
    'done: {
        if rc != ErrorCode::OK {
            break 'done;
        }
        if let Some(mut t) = p.new_table.take() {
            if let TableKind::View { select: Some(sel) } = &mut t.kind {
                sel.sel_flags &= !sf::VIEW;
                p.rc = ErrorCode::OK;
                super::select_prep::select_prep(&mut p, sel, &mut Vec::new());
                rc = if p.n_err > 0 { p.rc } else { ErrorCode::OK };
                if rc == ErrorCode::OK {
                    let mut w = RenameWalk {
                        p: &mut p,
                        ctx: &mut ctx,
                        find: Find::Column,
                    };
                    super::walker::walk_select(&mut w, Some(sel));
                }
                p.new_table = Some(t);
                if rc != ErrorCode::OK {
                    break 'done;
                }
            } else if t.is_ordinary() {
                let fk_only = str_icmp(&z_table, &t.name) != 0;
                ctx.tab = TabTarget {
                    schema: None,
                    owner: true,
                };
                if !fk_only {
                    if (i_col as usize) < t.cols.len() {
                        token_find(
                            &mut p,
                            Some(&mut ctx),
                            key_name(&t.cols[i_col as usize].name),
                        );
                    }
                    if ctx.i_col < 0 {
                        token_find(&mut p, Some(&mut ctx), key_ipkey(&t));
                    }
                    let mut new_index = std::mem::take(&mut p.new_index);
                    {
                        let mut w = RenameWalk {
                            p: &mut p,
                            ctx: &mut ctx,
                            find: Find::Column,
                        };
                        walk_expr_list(&mut w, t.check.as_deref_mut());
                        for ix in &mut t.indexes {
                            walk_expr_list(&mut w, ix.col_expr.as_deref_mut());
                        }
                        for ix in &mut new_index {
                            walk_expr_list(&mut w, ix.col_expr.as_deref_mut());
                        }
                        walk_column_exprs(&mut w, &mut t);
                    }
                    p.new_index = new_index;
                }
                if let TableKind::Ordinary { fkeys, .. } = &t.kind {
                    for fk in fkeys {
                        for (i, c) in fk.cols.iter().enumerate() {
                            if !fk_only && c.0 == i_col {
                                let k = &fk.cols[i] as *const (i32, Option<Vec<u8>>) as usize;
                                token_find(&mut p, Some(&mut ctx), k);
                            }
                            if str_icmp(&fk.to, &z_table) == 0
                                && c.1.as_deref().is_some_and(|z| str_icmp(z, &z_old) == 0)
                            {
                                token_find(&mut p, Some(&mut ctx), key_opt_name(&c.1));
                            }
                        }
                    }
                }
                p.new_table = Some(t);
            } else {
                p.new_table = Some(t);
            }
        } else if !p.new_index.is_empty() {
            let mut new_index = std::mem::take(&mut p.new_index);
            ctx.tab.owner = true;
            {
                let ix = &mut new_index[0];
                let mut w = RenameWalk {
                    p: &mut p,
                    ctx: &mut ctx,
                    find: Find::Column,
                };
                walk_expr_list(&mut w, ix.col_expr.as_deref_mut());
                walk_expr(&mut w, ix.part_idx_where.as_deref_mut());
            }
            p.new_index = new_index;
        } else {
            let mut trig = p.new_trigger.take().expect("a trigger");
            rc = resolve_trigger(&mut p, &mut trig);
            if rc != ErrorCode::OK {
                p.new_trigger = Some(trig);
                break 'done;
            }
            for st in &trig.steps {
                let Some(src) = st.src.as_deref() else {
                    continue;
                };
                let target = super::build::locate_table_item(&mut p, 0, &src.a[0]);
                let is_tab =
                    target.is_some_and(|(d, n)| d == tab.i_db && str_icmp(&n, &tab.name) == 0);
                if is_tab {
                    if let Some(u) = st.upsert.as_deref() {
                        find_elist_names(&mut p, &mut ctx, u.set.as_deref(), &z_old);
                    }
                    find_idlist_names(&mut p, &mut ctx, st.id_list.as_deref(), &z_old);
                    find_elist_names(&mut p, &mut ctx, st.expr_list.as_deref(), &z_old);
                }
            }
            let trigger_is_tab = p
                .trigger_tab
                .as_deref()
                .is_some_and(|t| t.i_db == tab.i_db && str_icmp(&t.name, &tab.name) == 0);
            if trigger_is_tab {
                find_idlist_names(&mut p, &mut ctx, trig.columns.as_deref(), &z_old);
            }
            {
                let mut w = RenameWalk {
                    p: &mut p,
                    ctx: &mut ctx,
                    find: Find::Column,
                };
                walk_trigger(&mut w, &mut trig);
            }
            p.new_trigger = Some(trig);
        }
        out = Some(edit_sql(&mut ctx, &z_sql, Some(&z_new), b_quote));
    }
    let err = p.z_err_msg.clone();
    parse_cleanup(&mut p);
    drop(p);
    match out {
        Some(z) => text_result(&z),
        None => rename_failure(db, rc, err, &orig, &z_type, &z_name),
    }
}

/// `renameTableFunc`: `sqlite_rename_table(DB, TYPE, NAME, SQL, OLD, NEW,
/// TEMP)`: SQL with table OLD renamed NEW.
pub fn rename_table_func(db: &mut Connection, argv: &mut [Mem]) -> FnResult {
    // (No authorizer while the schema's SQL is parsed again.)
    without_auth(db, |db| rename_table_func_body(db, argv))
}

fn rename_table_func_body(db: &mut Connection, argv: &mut [Mem]) -> FnResult {
    let z_db = arg_text(&mut argv[0]).unwrap_or_default();
    let z_type = arg_text(&mut argv[1]).unwrap_or_default();
    let z_name = arg_text(&mut argv[2]).unwrap_or_default();
    let z_input = arg_text(&mut argv[3]);
    let z_old = arg_text(&mut argv[4]);
    let z_new = arg_text(&mut argv[5]);
    let b_temp = argv[6].int_value() != 0;
    let (Some(z_input), Some(z_old), Some(z_new)) = (z_input, z_old, z_new) else {
        return Ok(Mem::null());
    };
    let orig = argv[3].clone();
    let schema_tab =
        super::build::find_table(db, &z_old, Some(&z_db)).map(|t| (t.i_db, t.name.clone()));
    let is_legacy = db.flags & crate::connection::flags::LEGACY_ALTER != 0;
    let fks_on = db.flags & crate::connection::flags::FOREIGN_KEYS != 0;
    let mut ctx = RenameCtx {
        tab: TabTarget {
            schema: schema_tab.clone(),
            owner: false,
        },
        ..Default::default()
    };
    let (mut p, mut rc) = parse_sql(db, &z_db, &z_input, b_temp);
    if rc == ErrorCode::OK {
        if let Some(mut t) = p.new_table.take() {
            if let TableKind::View { select: Some(sel) } = &mut t.kind {
                if !is_legacy {
                    sel.sel_flags &= !sf::VIEW;
                    super::select_prep::select_prep(&mut p, sel, &mut Vec::new());
                    if p.n_err > 0 {
                        rc = p.rc;
                    } else {
                        let mut w = RenameWalk {
                            p: &mut p,
                            ctx: &mut ctx,
                            find: Find::Table,
                        };
                        super::walker::walk_select(&mut w, Some(sel));
                    }
                }
            } else {
                if (!is_legacy || fks_on) && !t.is_virtual() {
                    if let TableKind::Ordinary { fkeys, .. } = &t.kind {
                        for fk in fkeys {
                            if str_icmp(&fk.to, &z_old) == 0 {
                                token_find(&mut p, Some(&mut ctx), key_name(&fk.to));
                            }
                        }
                    }
                }
                if str_icmp(&z_old, &t.name) == 0 {
                    ctx.tab = TabTarget {
                        schema: None,
                        owner: true,
                    };
                    if !is_legacy {
                        let mut w = RenameWalk {
                            p: &mut p,
                            ctx: &mut ctx,
                            find: Find::Table,
                        };
                        walk_expr_list(&mut w, t.check.as_deref_mut());
                    }
                    token_find(&mut p, Some(&mut ctx), key_name(&t.name));
                }
            }
            p.new_table = Some(t);
        } else if !p.new_index.is_empty() {
            let mut new_index = std::mem::take(&mut p.new_index);
            token_find(&mut p, Some(&mut ctx), key_name(&new_index[0].name));
            if !is_legacy {
                ctx.tab.owner = true;
                let mut w = RenameWalk {
                    p: &mut p,
                    ctx: &mut ctx,
                    find: Find::Table,
                };
                walk_expr(&mut w, new_index[0].part_idx_where.as_deref_mut());
            }
            p.new_index = new_index;
        } else {
            let mut trig = p.new_trigger.take().expect("a trigger");
            let same_schema = schema_tab
                .as_ref()
                .is_some_and(|(d, _)| *d == trig.i_tab_db);
            if str_icmp(&trig.table, &z_old) == 0 && same_schema {
                token_find(&mut p, Some(&mut ctx), key_name(&trig.table));
            }
            if !is_legacy {
                rc = resolve_trigger(&mut p, &mut trig);
                if rc == ErrorCode::OK {
                    {
                        let mut w = RenameWalk {
                            p: &mut p,
                            ctx: &mut ctx,
                            find: Find::Table,
                        };
                        walk_trigger(&mut w, &mut trig);
                    }
                    for st in &trig.steps {
                        if let Some(src) = st.src.as_deref() {
                            for it in &src.a {
                                if it
                                    .z_name
                                    .as_deref()
                                    .is_some_and(|n| str_icmp(n, &z_old) == 0)
                                {
                                    token_find(&mut p, Some(&mut ctx), key_opt_name(&it.z_name));
                                }
                            }
                        }
                    }
                }
            }
            p.new_trigger = Some(trig);
        }
    }
    let out = (rc == ErrorCode::OK).then(|| edit_sql(&mut ctx, &z_input, Some(&z_new), true));
    let err = p.z_err_msg.clone();
    parse_cleanup(&mut p);
    drop(p);
    match out {
        Some(z) => text_result(&z),
        None => rename_failure(db, rc, err, &orig, &z_type, &z_name),
    }
}

/// `renameQuotefixFunc`: `sqlite_rename_quotefix(DB, SQL)`: SQL with its
/// double-quoted strings made single-quoted.
pub fn rename_quotefix_func(db: &mut Connection, argv: &mut [Mem]) -> FnResult {
    // (No authorizer while the schema's SQL is parsed again.)
    without_auth(db, |db| rename_quotefix_func_body(db, argv))
}

fn rename_quotefix_func_body(db: &mut Connection, argv: &mut [Mem]) -> FnResult {
    let (Some(z_db), Some(z_input)) = (arg_text(&mut argv[0]), arg_text(&mut argv[1])) else {
        return Ok(Mem::null());
    };
    let orig = argv[1].clone();
    let (mut p, mut rc) = parse_sql(db, &z_db, &z_input, false);
    let mut out = None;
    if rc == ErrorCode::OK {
        let mut ctx = RenameCtx::default();
        if let Some(mut t) = p.new_table.take() {
            if let TableKind::View { select: Some(sel) } = &mut t.kind {
                sel.sel_flags &= !sf::VIEW;
                p.rc = ErrorCode::OK;
                super::select_prep::select_prep(&mut p, sel, &mut Vec::new());
                rc = if p.n_err > 0 { p.rc } else { ErrorCode::OK };
                if rc == ErrorCode::OK {
                    let mut w = RenameWalk {
                        p: &mut p,
                        ctx: &mut ctx,
                        find: Find::Quotefix,
                    };
                    super::walker::walk_select(&mut w, Some(sel));
                }
            } else {
                let mut w = RenameWalk {
                    p: &mut p,
                    ctx: &mut ctx,
                    find: Find::Quotefix,
                };
                walk_expr_list(&mut w, t.check.as_deref_mut());
                walk_column_exprs(&mut w, &mut t);
            }
            p.new_table = Some(t);
        } else if !p.new_index.is_empty() {
            let mut new_index = std::mem::take(&mut p.new_index);
            {
                let ix = &mut new_index[0];
                let mut w = RenameWalk {
                    p: &mut p,
                    ctx: &mut ctx,
                    find: Find::Quotefix,
                };
                walk_expr_list(&mut w, ix.col_expr.as_deref_mut());
                walk_expr(&mut w, ix.part_idx_where.as_deref_mut());
            }
            p.new_index = new_index;
        } else {
            let mut trig = p.new_trigger.take().expect("a trigger");
            rc = resolve_trigger(&mut p, &mut trig);
            if rc == ErrorCode::OK {
                let mut w = RenameWalk {
                    p: &mut p,
                    ctx: &mut ctx,
                    find: Find::Quotefix,
                };
                walk_trigger(&mut w, &mut trig);
            }
            p.new_trigger = Some(trig);
        }
        if rc == ErrorCode::OK {
            out = Some(edit_sql(&mut ctx, &z_input, None, false));
        }
    }
    parse_cleanup(&mut p);
    drop(p);
    match out {
        Some(z) => text_result(&z),
        None if super::build::writable_schema(db) && rc == ErrorCode::ERROR => Ok(orig),
        None => Err((rc, rc.errstr().as_bytes().to_vec())),
    }
}

/// `renameTableTest`: `sqlite_rename_test(DB, SQL, TYPE, NAME, TEMP, WHEN,
/// NODQS)`: an error if SQL no longer parses and resolves (A); 1 for a
/// trigger in database DB (B); otherwise NULL.
pub fn rename_test_func(db: &mut Connection, argv: &mut [Mem]) -> FnResult {
    // (No authorizer while the schema's SQL is parsed again.)
    without_auth(db, |db| rename_test_func_body(db, argv))
}

fn rename_test_func_body(db: &mut Connection, argv: &mut [Mem]) -> FnResult {
    let z_db = arg_text(&mut argv[0]);
    let z_input = arg_text(&mut argv[1]);
    let z_type = arg_text(&mut argv[2]).unwrap_or_default();
    let z_name = arg_text(&mut argv[3]).unwrap_or_default();
    let b_temp = argv[4].int_value() != 0;
    let z_when = arg_text(&mut argv[5]);
    let b_no_dqs = argv[6].int_value() != 0;
    let is_legacy = db.flags & crate::connection::flags::LEGACY_ALTER != 0;
    let (Some(z_db), Some(z_input)) = (z_db, z_input) else {
        return Ok(Mem::null());
    };
    let flags = db.flags;
    if b_no_dqs {
        db.flags &= !(crate::connection::flags::DQS_DML | crate::connection::flags::DQS_DDL);
    }
    let i2 = super::build::find_db_name(db, &z_db);
    let (mut p, mut rc) = parse_sql(db, &z_db, &z_input, b_temp);
    p.db.flags = flags;
    let mut result = Mem::null();
    if rc == ErrorCode::OK {
        if let Some(mut t) = p.new_table.take() {
            if !is_legacy {
                if let TableKind::View { select: Some(sel) } = &mut t.kind {
                    super::select_prep::select_prep(&mut p, sel, &mut Vec::new());
                    if p.n_err > 0 {
                        rc = p.rc;
                    }
                }
            }
            p.new_table = Some(t);
        } else if let Some(mut trig) = p.new_trigger.take() {
            if !is_legacy {
                rc = resolve_trigger(&mut p, &mut trig);
            }
            if rc == ErrorCode::OK && Some(trig.i_tab_db) == i2 {
                result = Mem::from_int(1);
            }
            p.new_trigger = Some(trig);
        }
    }
    let err = p.z_err_msg.clone().unwrap_or_default();
    parse_cleanup(&mut p);
    drop(p);
    if rc != ErrorCode::OK {
        if let Some(w) = z_when {
            if !super::build::writable_schema(db) {
                return Err(parse_error(&w, &z_type, &z_name, &err));
            }
        }
    }
    Ok(result)
}

/// `dropColumnFunc`: `sqlite_drop_column(IDB, SQL, ICOL)`: the CREATE
/// TABLE text SQL without column ICOL.
pub fn drop_column_func(db: &mut Connection, argv: &mut [Mem]) -> FnResult {
    // (No authorizer while the schema's SQL is parsed again.)
    without_auth(db, |db| drop_column_func_body(db, argv))
}

fn drop_column_func_body(db: &mut Connection, argv: &mut [Mem]) -> FnResult {
    use super::alter::get_constraint_token;
    let i_schema = argv[0].int_value() as usize;
    let z_sql = arg_text(&mut argv[1]).unwrap_or_default();
    let i_col = argv[2].int_value() as i32;
    let z_db = db
        .dbs
        .get(i_schema)
        .map(|d| d.name.clone().into_bytes())
        .unwrap_or_default();
    let corrupt = || {
        Err((
            ErrorCode::CORRUPT,
            ErrorCode::CORRUPT.errstr().as_bytes().to_vec(),
        ))
    };
    let (mut p, rc) = parse_sql(db, &z_db, &z_sql, i_schema == 1);
    if rc != ErrorCode::OK {
        parse_cleanup(&mut p);
        return Err((rc, rc.errstr().as_bytes().to_vec()));
    }
    let Some(t) = p.new_table.take() else {
        parse_cleanup(&mut p);
        return corrupt();
    };
    let n_col = t.cols.len() as i32;
    if n_col == 1 || i_col >= n_col || i_col < 0 {
        p.new_table = Some(t);
        parse_cleanup(&mut p);
        return corrupt();
    }
    let i = i_col as usize;
    let (start, end): (usize, usize);
    if i_col < n_col - 1 {
        let c = token_find(&mut p, None, key_name(&t.cols[i].name));
        let e = token_find(&mut p, None, key_name(&t.cols[i + 1].name));
        let (Some(c), Some(e)) = (c, e) else {
            p.new_table = Some(t);
            parse_cleanup(&mut p);
            return corrupt();
        };
        start = c.z.unwrap_or(0);
        end = e.z.unwrap_or(0);
    } else {
        let Some(c) = token_find(&mut p, None, key_name(&t.cols[i - 1].name)) else {
            p.new_table = Some(t);
            parse_cleanup(&mut p);
            return corrupt();
        };
        let mut z = c.z.unwrap_or(0);
        loop {
            let (n, tk) = get_constraint_token(&z_sql, z);
            z += n;
            if tk == crate::parse::token::Tk::Comma || n == 0 {
                break;
            }
        }
        start = z - 1;
        end = match &t.kind {
            TableKind::Ordinary { add_col_offset, .. } => *add_col_offset as usize,
            _ => z_sql.len(),
        };
    }
    p.new_table = Some(t);
    parse_cleanup(&mut p);
    let mut out = z_sql[..start.min(z_sql.len())].to_vec();
    out.extend_from_slice(z_sql.get(end..).unwrap_or_default());
    text_result(&out)
}

/// Run `f` with the connection's authorizer switched off (C's
/// `xAuth = db->xAuth; db->xAuth = 0; ...; db->xAuth = xAuth`).
pub(crate) fn without_auth<R>(db: &mut Connection, f: impl FnOnce(&mut Connection) -> R) -> R {
    let saved = db.auth_cb.take();
    let r = f(db);
    db.auth_cb = saved;
    r
}
