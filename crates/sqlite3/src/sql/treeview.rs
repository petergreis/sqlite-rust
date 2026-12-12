//! A printer for parse trees (`treeview.c`, which C compiles into debug
//! builds only): the same text as C's, line for line, so that the trees can
//! be compared with C's (pointers print as 0, as with `sqlite3TreeTrace`
//! bit `0x100000`).
//!
//! As in C, one [`TreeView`] carries the indentation through nested calls:
//! it is "null" (C's `pView == 0`) until a function pushes a level, and
//! becomes null again when that level is popped.  Each line is assembled
//! in a 1000-byte buffer, so lines longer than 999 bytes are cut short
//! (and lose their newline), as in C; the labels of list items are written
//! straight to the output and are not.

use super::ast::*;
use super::expr::truth_value;
use super::tk;

/// The indentation state (`TreeView`) and the output.
#[derive(Debug, Default)]
pub struct TreeView {
    out: Vec<u8>,
    /// `iLevel`, or `None` for C's null `pView`.
    level: Option<i32>,
    /// `bLine`: whether more follows at each level (C keeps 100).
    b_line: Vec<bool>,
    /// The tables of the schemas, for resolved trees (by database).
    tables: Vec<(usize, super::schema::Table)>,
}

const MAX_LINE: usize = 999;
const N_BLINE: i32 = 100;

fn quote(z: Option<&[u8]>) -> Vec<u8> {
    match z {
        None => b"NULL".to_vec(),
        Some(z) => {
            let mut v = vec![b'\''];
            for &c in z {
                v.push(c);
                if c == b'\'' {
                    v.push(c);
                }
            }
            v.push(b'\'');
            v
        }
    }
}

fn escape_w(z: &[u8]) -> Vec<u8> {
    let mut v = Vec::new();
    for &c in z {
        v.push(c);
        if c == b'"' {
            v.push(c);
        }
    }
    v
}

fn cat(parts: &[&[u8]]) -> Vec<u8> {
    parts.concat()
}

/// The window with identity `id` among the expressions of `s` (not its
/// subqueries'), for `Select::win`.
fn find_window(s: &Select, id: u32) -> Option<&Window> {
    fn in_expr(e: Option<&Expr>, id: u32) -> Option<&Window> {
        let e = e?;
        if let ExprY::Win(w) = &e.y {
            if w.id == id {
                return Some(w);
            }
        }
        if let Some(w) = in_expr(e.left.as_deref(), id).or_else(|| in_expr(e.right.as_deref(), id))
        {
            return Some(w);
        }
        if let ExprX::List(l) = &e.x {
            if let Some(w) = in_list(Some(l), id) {
                return Some(w);
            }
        }
        if let ExprY::Win(w) = &e.y {
            return in_list(w.order_by.as_deref(), id)
                .or_else(|| in_list(w.partition.as_deref(), id))
                .or_else(|| in_expr(w.filter.as_deref(), id))
                .or_else(|| in_expr(w.start.as_deref(), id))
                .or_else(|| in_expr(w.end.as_deref(), id));
        }
        None
    }
    fn in_list(l: Option<&ExprList>, id: u32) -> Option<&Window> {
        l?.a.iter().find_map(|it| in_expr(it.expr.as_deref(), id))
    }
    in_list(s.e_list.as_deref(), id)
        .or_else(|| in_list(s.order_by.as_deref(), id))
        .or_else(|| in_expr(s.having.as_deref(), id))
        .or_else(|| in_expr(s.where_.as_deref(), id))
        .or_else(|| in_list(s.group_by.as_deref(), id))
        .or_else(|| in_expr(s.limit.as_deref(), id))
}

impl TreeView {
    /// `sqlite3TreeViewWinFunc`
    pub fn win_func(&mut self, w: &Window, more: bool) {
        self.push(more);
        let (name, n) = match &w.w_func {
            Some((z, n, _)) => (z.clone(), *n),
            None => (Vec::new(), 0),
        };
        self.line(&cat(&[b"WINFUNC ", &name, format!("({n})").as_bytes()]));
        self.window(Some(w), false);
        self.pop();
    }

    /// A printer with nothing printed.
    pub fn new() -> TreeView {
        TreeView {
            out: Vec::new(),
            level: None,
            b_line: vec![false; N_BLINE as usize],
            tables: Vec::new(),
        }
    }

    /// Take a copy of the schemas' tables, which resolved trees refer to.
    pub fn set_tables(&mut self, db: &crate::connection::Connection) {
        self.tables = db
            .dbs
            .iter()
            .enumerate()
            .flat_map(|(i, d)| d.schema.tbl_hash.iter().map(move |(_, t)| (i, t.clone())))
            .collect();
        // The eponymous virtual tables (a reference to one is to database
        // 0), after the schema's.
        self.tables
            .extend(db.epo_tabs.iter().map(|(_, t)| (0, t.clone())));
    }

    /// `f` on the table `t` refers to.
    fn with_table<R>(&self, t: &TabRef, f: impl FnOnce(&super::schema::Table) -> R) -> Option<R> {
        match t {
            TabRef::Owner => None,
            TabRef::Schema { i_db, name } => self
                .tables
                .iter()
                .find(|(i, x)| i == i_db && crate::util::strings::str_icmp(&x.name, name) == 0)
                .map(|(_, x)| f(x)),
            TabRef::Eph(x) => Some(f(&x.lock())),
        }
    }

    /// `sqlite3TreeViewColumnList`
    fn column_list(&mut self, cols: &[super::schema::Column], more: bool) {
        use super::schema::{colflag, coltype};
        self.push(more);
        self.line(b"COLUMNS");
        let n = cols.len();
        for (i, c) in cols.iter().enumerate() {
            let flg = c.col_flags;
            self.push(i + 1 < n);
            self.line_start();
            let mut z = vec![b' '];
            z.extend_from_slice(&c.name);
            match c.e_ctype {
                coltype::ANY => z.extend_from_slice(b" ANY"),
                coltype::BLOB => z.extend_from_slice(b" BLOB"),
                coltype::INT => z.extend_from_slice(b" INT"),
                coltype::INTEGER => z.extend_from_slice(b" INTEGER"),
                coltype::REAL => z.extend_from_slice(b" REAL"),
                coltype::TEXT => z.extend_from_slice(b" TEXT"),
                _ => {
                    if flg & colflag::HASTYPE != 0 {
                        z.extend_from_slice(b" X-");
                        z.extend_from_slice(c.type_.as_deref().unwrap_or_default());
                    }
                }
            }
            if flg & colflag::PRIMKEY != 0 {
                z.extend_from_slice(b" PRIMARY KEY");
            }
            if flg & colflag::HIDDEN != 0 {
                z.extend_from_slice(b" HIDDEN");
            }
            if flg & colflag::NOEXPAND != 0 {
                z.extend_from_slice(b" NO-EXPAND");
            }
            if flg != 0 {
                z.extend_from_slice(format!(" flags={flg:04x}").as_bytes());
            }
            z.push(b'\n');
            self.raw(&z);
            self.pop();
        }
        self.pop();
    }

    /// What has been printed.
    pub fn into_bytes(self) -> Vec<u8> {
        self.out
    }

    /// Print `z` as it is.
    pub fn raw(&mut self, z: &[u8]) {
        self.out.extend_from_slice(z);
    }

    /// `sqlite3TreeViewPush`
    fn push(&mut self, more: bool) {
        let l = match self.level {
            None => {
                self.b_line.iter_mut().for_each(|b| *b = false);
                0
            }
            Some(l) => l + 1,
        };
        self.level = Some(l);
        if l < N_BLINE {
            self.b_line[l as usize] = more;
        }
    }

    /// `sqlite3TreeViewPop`
    fn pop(&mut self) {
        if let Some(l) = self.level {
            self.level = if l == 0 { None } else { Some(l - 1) };
        }
    }

    fn prefix(&self) -> Vec<u8> {
        let mut v = Vec::new();
        if let Some(l) = self.level {
            let mut i = 0;
            while i < l && i < N_BLINE - 1 {
                v.extend_from_slice(if self.b_line[i as usize] {
                    b"|   "
                } else {
                    b"    "
                });
                i += 1;
            }
            v.extend_from_slice(if self.b_line[i as usize] {
                b"|-- "
            } else {
                b"'-- "
            });
        }
        v
    }

    /// `sqlite3TreeViewLine` with a format: the prefix, `text` and a
    /// newline, cut to 999 bytes.
    fn line(&mut self, text: &[u8]) {
        let mut v = self.prefix();
        v.extend_from_slice(text);
        v.push(b'\n');
        v.truncate(MAX_LINE);
        self.out.extend_from_slice(&v);
    }

    /// `sqlite3TreeViewLine(p, 0)`: the prefix alone.
    fn line_start(&mut self) {
        let mut v = self.prefix();
        v.truncate(MAX_LINE);
        self.out.extend_from_slice(&v);
    }

    /// `sqlite3TreeViewItem`
    fn item(&mut self, label: &[u8], more: bool) {
        self.push(more);
        self.line(label);
    }

    /// `sqlite3TreeViewWith`
    pub fn with(&mut self, w: Option<&With>, has_outer: bool, more: bool) {
        let Some(w) = w else { return };
        if w.a.is_empty() {
            return;
        }
        if has_outer {
            self.line(b"WITH (0x0, pOuter=0x0)");
        } else {
            self.line(b"WITH (0x0)");
        }
        self.push(more);
        let n = w.a.len();
        for (i, c) in w.a.iter().enumerate() {
            let mut z = c.z_name.clone();
            if let Some(cols) = c.cols.as_ref().filter(|l| !l.a.is_empty()) {
                let mut sep = b'(';
                for it in &cols.a {
                    z.push(sep);
                    z.extend_from_slice(it.z_ename.as_deref().unwrap_or_default());
                    sep = b',';
                }
                z.push(b')');
            }
            if c.e_m10d != m10d::ANY {
                z.extend_from_slice(if c.e_m10d == m10d::NO {
                    b" NOT MATERIALIZED"
                } else {
                    b" MATERIALIZED"
                });
            }
            if let Some(u) = c.p_use.lock().as_ref() {
                z.extend_from_slice(format!(" (pUse=0x0, nUse={})", u.lock().n_use).as_bytes());
            }
            z.truncate(MAX_LINE);
            self.item(&z, i < n - 1);
            self.select(c.select.as_deref(), false);
            self.pop();
        }
        self.pop();
    }

    /// `sqlite3TreeViewSrcList`
    pub fn src_list(&mut self, s: Option<&SrcList>) {
        let Some(s) = s else { return };
        let n_src = s.a.len();
        for (i, it) in s.a.iter().enumerate() {
            let mut x = format!("{{{}:*}} ", it.i_cursor).into_bytes();
            x.extend_from_slice(&super::select::src_item_name(it));
            if let Some(t) = &it.tab {
                let (name, n_col) = self
                    .with_table(t, |t| (t.name.clone(), t.cols.len()))
                    .unwrap_or_default();
                x.extend_from_slice(b" tab=");
                x.extend_from_slice(&quote(Some(&name)));
                x.extend_from_slice(
                    format!(
                        " nCol={n_col} ptr=0 used={:x}{}",
                        it.col_used,
                        if it.fg.rowid_used { "+rowid" } else { "" }
                    )
                    .as_bytes(),
                );
            }
            let j = it.fg.jointype;
            if j & (jt::LEFT | jt::RIGHT) == (jt::LEFT | jt::RIGHT) {
                x.extend_from_slice(b" FULL-OUTER-JOIN");
            } else if j & jt::LEFT != 0 {
                x.extend_from_slice(b" LEFT-JOIN");
            } else if j & jt::RIGHT != 0 {
                x.extend_from_slice(b" RIGHT-JOIN");
            } else if j & jt::CROSS != 0 {
                x.extend_from_slice(b" CROSS-JOIN");
            }
            if j & jt::LTORJ != 0 {
                x.extend_from_slice(b" LTORJ");
            }
            if it.fg.from_ddl {
                x.extend_from_slice(b" DDL");
            }
            if it.fg.is_cte {
                if let Some(u) = &it.cte_use {
                    let u = u.lock();
                    let mat = match u.e_m10d {
                        m10d::YES => ",MAT",
                        m10d::NO => ",NO-MAT",
                        _ => "",
                    };
                    x.extend_from_slice(format!(" CteUse={}{mat}", u.n_use).as_bytes());
                }
            }
            let has_on = matches!(it.u3, OnOrUsing::On(_));
            if it.fg.is_on || (!it.fg.is_using && has_on) {
                x.extend_from_slice(b" isOn");
            }
            for (f, name) in [
                (it.fg.is_tab_func, &b" isTabFunc"[..]),
                (it.fg.is_correlated, b" isCorrelated"),
                (it.fg.is_materialized, b" isMaterialized"),
                (it.fg.via_coroutine, b" viaCoroutine"),
                (it.fg.not_cte, b" notCte"),
                (it.fg.is_nested_from, b" isNestedFrom"),
                (it.fg.fixed_schema, b" fixedSchema"),
                (it.fg.had_schema, b" hadSchema"),
                (it.fg.is_subquery, b" isSubquery"),
            ] {
                if f {
                    x.extend_from_slice(name);
                }
            }
            x.truncate(MAX_LINE);
            self.item(&x, i < n_src - 1);
            let mut n = 0;
            if it.fg.is_subquery {
                n += 1;
            }
            if it.fg.is_tab_func {
                n += 1;
            }
            if it.fg.is_using || has_on {
                n += 1;
            }
            match &it.u3 {
                OnOrUsing::Using(u) if it.fg.is_using => {
                    n -= 1;
                    self.id_list(Some(u), n > 0, "USING");
                }
                OnOrUsing::On(e) => {
                    n -= 1;
                    self.item(b"ON", n > 0);
                    self.expr(Some(e), false);
                    self.pop();
                }
                _ => {}
            }
            if let SrcU4::Subq(sq) = &it.u4 {
                if it.fg.is_subquery {
                    if let Some(t) = &it.tab {
                        if let Some(cols) = self.with_table(t, |t| t.cols.clone()) {
                            self.column_list(&cols, true);
                        }
                    }
                    self.select(Some(&sq.select), false);
                }
            }
            if it.fg.is_tab_func {
                let args = match &it.u1 {
                    SrcU1::FuncArg(a) => a.as_deref(),
                    _ => None,
                };
                self.expr_list(args, false, "func-args:");
            }
            self.pop();
        }
    }

    /// `sqlite3TreeViewSelect`
    pub fn select(&mut self, p: Option<&Select>, more: bool) {
        let Some(mut p) = p else {
            self.line(b"nil-SELECT");
            return;
        };
        let mut cnt = 0;
        self.push(more);
        if let Some(w) = &p.with {
            self.with(Some(w), w.has_outer, true);
            cnt = 1;
            self.push(true);
        }
        loop {
            if p.sel_flags & sf::WHERE_BEGIN != 0 {
                self.line(b"sqlite3WhereBegin()");
            } else {
                let l = format!(
                    "SELECT{}{} ({}/0) selFlags=0x{:x} nSelectRow={}",
                    if p.sel_flags & sf::DISTINCT != 0 {
                        " DISTINCT"
                    } else {
                        ""
                    },
                    if p.sel_flags & sf::AGGREGATE != 0 {
                        " agg_flag"
                    } else {
                        ""
                    },
                    p.sel_id,
                    p.sel_flags,
                    p.n_select_row
                );
                self.line(l.as_bytes());
            }
            if cnt > 0 {
                self.pop();
            }
            cnt += 1;
            let has_src = p
                .src
                .as_ref()
                .is_some_and(|s| !s.a.is_empty() && s.n_alloc > 0);
            let mut n: i32 = if p.prior.is_some() {
                1000
            } else {
                [
                    has_src,
                    p.where_.is_some(),
                    p.group_by.is_some(),
                    p.having.is_some(),
                    p.order_by.is_some(),
                    p.limit.is_some(),
                    !p.win.is_empty(),
                    p.win_defn.is_some(),
                ]
                .iter()
                .filter(|&&b| b)
                .count() as i32
            };
            if let Some(l) = &p.e_list {
                self.expr_list(Some(l), n > 0, "result-set");
            }
            n -= 1;
            if !p.win.is_empty() {
                self.push(n > 0);
                n -= 1;
                self.line(b"window-functions");
                for (k, id) in p.win.iter().enumerate() {
                    if let Some(w) = find_window(p, *id) {
                        self.win_func(w, k + 1 < p.win.len());
                    }
                }
                self.pop();
            }
            if has_src {
                self.push(n > 0);
                n -= 1;
                self.line(b"FROM");
                self.src_list(p.src.as_deref());
                self.pop();
            }
            if let Some(w) = &p.where_ {
                self.item(b"WHERE", n > 0);
                n -= 1;
                self.expr(Some(w), false);
                self.pop();
            }
            if let Some(g) = &p.group_by {
                self.expr_list(Some(g), n > 0, "GROUPBY");
                n -= 1;
            }
            if let Some(h) = &p.having {
                self.item(b"HAVING", n > 0);
                n -= 1;
                self.expr(Some(h), false);
                self.pop();
            }
            if p.win_defn.is_some() {
                self.item(b"WINDOW", n > 0);
                n -= 1;
                let mut w = p.win_defn.as_deref();
                while let Some(x) = w {
                    self.window(Some(x), x.next_win.is_some());
                    w = x.next_win.as_deref();
                }
                self.pop();
            }
            if let Some(o) = &p.order_by {
                self.expr_list(Some(o), n > 0, "ORDERBY");
                n -= 1;
            }
            if let Some(l) = &p.limit {
                self.item(b"LIMIT", n > 0);
                self.expr(l.left.as_deref(), l.right.is_some());
                if let Some(r) = &l.right {
                    self.item(b"OFFSET", false);
                    self.expr(Some(r), false);
                    self.pop();
                }
                self.pop();
            }
            match p.prior.as_deref() {
                Some(prior) => {
                    let op = match p.op {
                        tk::ALL => "UNION ALL",
                        tk::INTERSECT => "INTERSECT",
                        tk::EXCEPT => "EXCEPT",
                        _ => "UNION",
                    };
                    self.item(op.as_bytes(), true);
                    p = prior;
                }
                None => break,
            }
        }
        self.pop();
    }

    /// `sqlite3TreeViewBound`
    fn bound(&mut self, e_bound: u8, e: Option<&Expr>, more: bool) {
        match e_bound {
            tk::UNBOUNDED => {
                self.item(b"UNBOUNDED", more);
                self.pop();
            }
            tk::CURRENT => {
                self.item(b"CURRENT", more);
                self.pop();
            }
            tk::PRECEDING => {
                self.item(b"PRECEDING", more);
                self.expr(e, false);
                self.pop();
            }
            tk::FOLLOWING => {
                self.item(b"FOLLOWING", more);
                self.expr(e, false);
                self.pop();
            }
            _ => {}
        }
    }

    /// `sqlite3TreeViewWindow`
    pub fn window(&mut self, w: Option<&Window>, more: bool) {
        let Some(w) = w else { return };
        if let Some(f) = &w.filter {
            self.item(b"FILTER", true);
            self.expr(Some(f), false);
            self.pop();
            if w.e_frm_type == tk::FILTER {
                return;
            }
        }
        self.push(more);
        match &w.z_name {
            Some(n) => self.line(&cat(&[b"OVER ", n, b" (0)"])),
            None => self.line(b"OVER (0)"),
        }
        let has_frame = w.e_frm_type != 0 && w.e_frm_type != tk::FILTER;
        let mut n = i32::from(w.z_base.is_some())
            + i32::from(w.order_by.is_some())
            + i32::from(has_frame)
            + i32::from(w.e_exclude != 0);
        if let Some(b) = &w.z_base {
            n -= 1;
            self.push(n > 0);
            self.line(&cat(&[b"window: ", b]));
            self.pop();
        }
        if let Some(pt) = &w.partition {
            self.expr_list(Some(pt), n > 0, "PARTITION-BY");
        }
        if let Some(o) = &w.order_by {
            n -= 1;
            self.expr_list(Some(o), n > 0, "ORDER-BY");
        }
        if has_frame {
            let t = match w.e_frm_type {
                tk::RANGE => "RANGE",
                tk::GROUPS => "GROUPS",
                _ => "ROWS",
            };
            let z = format!("{t}{}", if w.b_implicit_frame { " (implied)" } else { "" });
            n -= 1;
            self.item(z.as_bytes(), n > 0);
            self.bound(w.e_start, w.start.as_deref(), true);
            self.bound(w.e_end, w.end.as_deref(), false);
            self.pop();
        }
        if w.e_exclude != 0 {
            let z = match w.e_exclude {
                tk::NO => "NO OTHERS".to_string(),
                tk::CURRENT => "CURRENT ROW".to_string(),
                tk::GROUP => "GROUP".to_string(),
                tk::TIES => "TIES".to_string(),
                x => format!("invalid({x})"),
            };
            self.push(false);
            self.line(format!("EXCLUDE {z}").as_bytes());
            self.pop();
        }
        self.pop();
    }

    /// `sqlite3TreeViewExpr`
    pub fn expr(&mut self, e: Option<&Expr>, more: bool) {
        self.push(more);
        let Some(e) = e else {
            self.line(b"nil");
            self.pop();
            return;
        };
        let flgs: Vec<u8> = if e.flags != 0 || e.aff_expr != 0 || e.vva_flags != 0 {
            let mut x = format!(" fg.af={:x}.", e.flags).into_bytes();
            x.push(if e.aff_expr != 0 { e.aff_expr } else { b'n' });
            if e.has(ep::OUTER_ON) {
                x.extend_from_slice(format!(" outer.iJoin={}", e.w).as_bytes());
            }
            if e.has(ep::INNER_ON) {
                x.extend_from_slice(format!(" inner.iJoin={}", e.w).as_bytes());
            }
            if e.has(ep::FROM_DDL) {
                x.extend_from_slice(b" DDL");
            }
            if e.vva_flags & ep::VVA_IMMUTABLE != 0 {
                x.extend_from_slice(b" IMMUTABLE");
            }
            x.truncate(199);
            x
        } else {
            Vec::new()
        };
        let tok = e.token.as_deref();
        let tokz = tok.unwrap_or_default();
        let mut bin: Option<&str> = None;
        let mut uni: Option<&str> = None;
        match e.op {
            tk::AGG_COLUMN => {
                self.line(&cat(&[
                    format!("AGG{{{}:{}}}", e.i_table, e.i_column).as_bytes(),
                    &flgs,
                ]));
            }
            tk::COLUMN => {
                if e.i_table < 0 {
                    let op2 = if e.op2 != 0 {
                        format!(" op2=0x{:02x}", e.op2)
                    } else {
                        String::new()
                    };
                    self.line(&cat(&[
                        format!("COLUMN({})", e.i_column).as_bytes(),
                        &flgs,
                        op2.as_bytes(),
                    ]));
                } else {
                    self.line(&cat(&[
                        format!("{{{}:{}}} pTab=0", e.i_table, e.i_column).as_bytes(),
                        &flgs,
                    ]));
                }
                if e.has(ep::FIXED_COL) {
                    self.expr(e.left.as_deref(), false);
                }
            }
            tk::INTEGER => {
                if e.has(ep::INT_VALUE) {
                    self.line(e.i_value.to_string().as_bytes());
                } else {
                    self.line(tokz);
                }
            }
            tk::FLOAT | tk::BLOB => self.line(tokz),
            tk::STRING => self.line(&quote(tok)),
            tk::NULL => self.line(b"NULL"),
            tk::TRUEFALSE => {
                let t: &[u8] = if truth_value(e) { b"TRUE" } else { b"FALSE" };
                self.line(&cat(&[t, &flgs]));
            }
            tk::VARIABLE => {
                self.line(&cat(&[
                    b"VARIABLE(",
                    tokz,
                    format!(",{})", e.i_column).as_bytes(),
                ]));
            }
            tk::REGISTER => self.line(format!("REGISTER({})", e.i_table).as_bytes()),
            tk::ID => self.line(&cat(&[b"ID \"", &escape_w(tokz), b"\""])),
            tk::ASTERISK => self.line(b"ASKTERISK"),
            tk::CAST => {
                self.line(&cat(&[b"CAST ", &quote(tok)]));
                self.expr(e.left.as_deref(), false);
            }
            tk::LT => bin = Some("LT"),
            tk::LE => bin = Some("LE"),
            tk::GT => bin = Some("GT"),
            tk::GE => bin = Some("GE"),
            tk::NE => bin = Some("NE"),
            tk::EQ => bin = Some("EQ"),
            tk::IS => bin = Some("IS"),
            tk::ISNOT => bin = Some("ISNOT"),
            tk::AND => bin = Some("AND"),
            tk::OR => bin = Some("OR"),
            tk::PLUS => bin = Some("ADD"),
            tk::STAR => bin = Some("MUL"),
            tk::MINUS => bin = Some("SUB"),
            tk::REM => bin = Some("REM"),
            tk::BITAND => bin = Some("BITAND"),
            tk::BITOR => bin = Some("BITOR"),
            tk::SLASH => bin = Some("DIV"),
            tk::LSHIFT => bin = Some("LSHIFT"),
            tk::RSHIFT => bin = Some("RSHIFT"),
            tk::CONCAT => bin = Some("CONCAT"),
            tk::DOT => bin = Some("DOT"),
            tk::LIMIT => bin = Some("LIMIT"),
            tk::UMINUS => uni = Some("UMINUS"),
            tk::UPLUS => uni = Some("UPLUS"),
            tk::BITNOT => uni = Some("BITNOT"),
            tk::NOT => uni = Some("NOT"),
            tk::ISNULL => uni = Some("ISNULL"),
            tk::NOTNULL => uni = Some("NOTNULL"),
            tk::TRUTH => {
                const AZ: [&str; 4] = ["IS-FALSE", "IS-TRUE", "IS-NOT-FALSE", "IS-NOT-TRUE"];
                let x = usize::from(e.op2 == tk::ISNOT) * 2
                    + usize::from(e.right.as_deref().is_some_and(truth_value));
                uni = Some(AZ[x]);
            }
            tk::SPAN => {
                self.line(&cat(&[b"SPAN ", &quote(tok)]));
                self.expr(e.left.as_deref(), false);
            }
            tk::COLLATE => {
                let soft: &[u8] = if e.has(ep::COLLATE) { b"" } else { b"SOFT-" };
                self.line(&cat(&[soft, b"COLLATE ", &quote(tok), &flgs]));
                self.expr(e.left.as_deref(), false);
            }
            tk::AGG_FUNCTION | tk::FUNCTION => {
                let (farg, win) = if e.has(ep::TOKEN_ONLY) {
                    (None, None)
                } else {
                    let w = e
                        .win()
                        .filter(|w| e.has(ep::WIN_FUNC) && w.e_frm_type != tk::FILTER);
                    (e.list(), w)
                };
                if e.op == tk::AGG_FUNCTION {
                    self.line(&cat(&[
                        format!("AGG_FUNCTION{} ", e.op2).as_bytes(),
                        &quote(tok),
                        &flgs,
                        format!(" agg=0[{}]/0", e.i_agg).as_bytes(),
                    ]));
                } else if e.op2 != 0 {
                    let op2 = match u32::from(e.op2) {
                        nc::IS_CHECK => "NC_IsCheck".to_string(),
                        nc::IDX_EXPR => "NC_IdxExpr".to_string(),
                        nc::PART_IDX => "NC_PartIdx".to_string(),
                        nc::GEN_COL => "NC_GenCol".to_string(),
                        x => format!("0x{x:02x}"),
                    };
                    self.line(&cat(&[
                        b"FUNCTION ",
                        &quote(tok),
                        &flgs,
                        b" op2=",
                        op2.as_bytes(),
                    ]));
                } else {
                    self.line(&cat(&[b"FUNCTION ", &quote(tok), &flgs]));
                }
                if let Some(farg) = farg {
                    self.expr_list(Some(farg), win.is_some() || e.left.is_some(), "");
                    if let Some(ob) = &e.left {
                        self.expr_list(ob.list(), win.is_some(), "ORDERBY");
                    }
                }
                if let Some(w) = win {
                    self.window(Some(w), false);
                }
            }
            tk::ORDER => self.expr_list(e.list(), false, "ORDERBY"),
            tk::EXISTS => {
                self.line(format!("EXISTS-expr flags=0x{:x}", e.flags).as_bytes());
                self.select(e.select(), false);
            }
            tk::SELECT => {
                self.line(format!("subquery-expr flags=0x{:x}", e.flags).as_bytes());
                self.select(e.select(), false);
            }
            tk::IN => {
                let mut z = format!("IN flags=0x{:x}", e.flags);
                if e.i_table != 0 {
                    z.push_str(&format!(" iTable={}", e.i_table));
                }
                if let ExprY::Sub { i_addr, reg_return } = e.y {
                    if e.has(ep::SUBRTN) {
                        z.push_str(&format!(" subrtn({reg_return},{i_addr})"));
                    }
                }
                self.line(z.as_bytes());
                self.expr(e.left.as_deref(), true);
                match &e.x {
                    ExprX::Select(s) => self.select(Some(s), false),
                    ExprX::List(l) => self.expr_list(Some(l), false, ""),
                    ExprX::None => self.expr_list(None, false, ""),
                }
            }
            tk::BETWEEN => {
                let l = e.list().expect("BETWEEN's operands");
                self.line(&cat(&[b"BETWEEN", &flgs]));
                self.expr(e.left.as_deref(), true);
                self.expr(l.a[0].expr.as_deref(), true);
                self.expr(l.a[1].expr.as_deref(), false);
            }
            tk::TRIGGER => {
                let t = if e.i_table != 0 { "NEW" } else { "OLD" };
                self.line(format!("{t}({})", e.i_column).as_bytes());
            }
            tk::CASE => {
                self.line(b"CASE");
                self.expr(e.left.as_deref(), true);
                self.expr_list(e.list(), false, "");
            }
            tk::RAISE => {
                let t = match e.aff_expr {
                    oe::ROLLBACK => "rollback",
                    oe::ABORT => "abort",
                    oe::FAIL => "fail",
                    oe::IGNORE => "ignore",
                    _ => "unk",
                };
                self.line(format!("RAISE {t}").as_bytes());
                self.expr(e.left.as_deref(), false);
            }
            tk::MATCH => {
                self.line(&cat(&[
                    format!("MATCH {{{}:{}}}", e.i_table, e.i_column).as_bytes(),
                    &flgs,
                ]));
                self.expr(e.right.as_deref(), false);
            }
            tk::VECTOR => {
                let label = cat(&[b"VECTOR", &flgs]);
                self.bare_expr_list(e.list(), &label);
            }
            tk::SELECT_COLUMN => {
                // The first field of a vector assigned from a subquery owns
                // it (C: pRight == pLeft).
                let owner = if e.right.is_some() {
                    " (SELECT-owner)"
                } else {
                    ""
                };
                self.line(
                    format!(
                        "SELECT-COLUMN {} of [0..{}]{owner}",
                        e.i_column,
                        e.i_table - 1
                    )
                    .as_bytes(),
                );
                self.select(e.left.as_deref().and_then(|l| l.select()), false);
            }
            tk::IF_NULL_ROW => {
                self.line(format!("IF-NULL-ROW {}", e.i_table).as_bytes());
                self.expr(e.left.as_deref(), false);
            }
            tk::ERROR => {
                self.line(b"ERROR");
                let mut tmp = e.clone();
                tmp.op = e.op2;
                self.expr(Some(&tmp), false);
            }
            tk::ROW => {
                if e.i_column <= 0 {
                    self.line(b"First FROM table rowid");
                } else {
                    self.line(format!("First FROM table column {}", e.i_column - 1).as_bytes());
                }
            }
            op => self.line(format!("op={op}").as_bytes()),
        }
        if let Some(b) = bin {
            self.line(&cat(&[b.as_bytes(), &flgs]));
            self.expr(e.left.as_deref(), true);
            self.expr(e.right.as_deref(), false);
        } else if let Some(u) = uni {
            self.line(&cat(&[u.as_bytes(), &flgs]));
            self.expr(e.left.as_deref(), false);
        }
        self.pop();
    }

    /// `sqlite3TreeViewBareExprList` (an empty label is "LIST").
    fn bare_expr_list(&mut self, l: Option<&ExprList>, label: &[u8]) {
        let label: &[u8] = if label.is_empty() { b"LIST" } else { label };
        let Some(l) = l else {
            self.line(&cat(&[label, b" (empty)"]));
            return;
        };
        self.line(label);
        let n = l.a.len();
        for (i, it) in l.a.iter().enumerate() {
            let j = it.i_order_by_col;
            let mut more = i < n - 1;
            let labelled = j != 0 || it.z_ename.is_some() || it.sort_flags != 0;
            if labelled {
                self.push(more);
                more = false;
                self.line_start();
                if let Some(z) = &it.z_ename {
                    match it.e_ename {
                        ename::TAB => {
                            self.raw(&cat(&[b"TABLE-ALIAS-NAME(\"", z, b"\") "]));
                            if it.b_used {
                                self.raw(b"(used) ");
                            }
                            if it.b_using_term {
                                self.raw(b"(USING-term) ");
                            }
                            if it.b_no_expand {
                                self.raw(b"(NoExpand) ");
                            }
                        }
                        ename::SPAN => self.raw(&cat(&[b"SPAN(\"", z, b"\") "])),
                        _ => self.raw(&cat(&[b"AS ", z, b" "])),
                    }
                }
                if j != 0 {
                    self.raw(format!("iOrderByCol={j} ").as_bytes());
                }
                if it.sort_flags & so::KEYINFO_ORDER_DESC != 0 {
                    self.raw(b"DESC ");
                } else if it.sort_flags & so::KEYINFO_ORDER_BIGNULL != 0 {
                    self.raw(b"NULLS-LAST");
                }
                self.raw(b"\n");
            }
            self.expr(it.expr.as_deref(), more);
            if labelled {
                self.pop();
            }
        }
    }

    /// `sqlite3TreeViewExprList` (an empty label is "LIST").
    pub fn expr_list(&mut self, l: Option<&ExprList>, more: bool, label: &str) {
        self.push(more);
        self.bare_expr_list(l, label.as_bytes());
        self.pop();
    }

    /// `sqlite3TreeViewBareIdList`
    fn bare_id_list(&mut self, l: Option<&IdList>, label: &str) {
        let label = if label.is_empty() { "LIST" } else { label };
        let Some(l) = l else {
            self.line(format!("{label} (empty)").as_bytes());
            return;
        };
        self.line(label.as_bytes());
        let n = l.a.len();
        for (i, z) in l.a.iter().enumerate() {
            self.push(i < n - 1);
            self.line_start();
            self.raw(z.as_deref().unwrap_or(b"(null)"));
            self.raw(b"\n");
            self.pop();
        }
    }

    /// `sqlite3TreeViewIdList`
    pub fn id_list(&mut self, l: Option<&IdList>, more: bool, label: &str) {
        self.push(more);
        self.bare_id_list(l, label);
        self.pop();
    }

    /// `sqlite3TreeViewUpsert`
    pub fn upsert(&mut self, u: Option<&Upsert>, more: bool) {
        let Some(mut u) = u else { return };
        self.push(more);
        loop {
            self.push(u.next.is_some() || more);
            self.line(if u.is_do_update {
                b"ON CONFLICT DO UPDATE"
            } else {
                b"ON CONFLICT DO NOTHING"
            });
            let mut n = i32::from(u.set.is_some()) + i32::from(u.where_.is_some());
            self.expr_list(u.target.as_deref(), n > 0, "TARGET");
            n -= 1;
            self.expr_list(u.set.as_deref(), n > 0, "SET");
            n -= 1;
            if let Some(w) = &u.where_ {
                self.item(b"WHERE", n > 0);
                self.expr(Some(w), false);
                self.pop();
            }
            self.pop();
            match u.next.as_deref() {
                Some(x) => u = x,
                None => break,
            }
        }
        self.pop();
    }

    /// `sqlite3ShowSrcList`
    pub fn show_src_list(&mut self, s: Option<&SrcList>) {
        self.push(false);
        self.line(b"SRCLIST");
        self.src_list(s);
        self.pop();
    }

    /// `sqlite3TreeViewDelete` (without ORDER BY, LIMIT or triggers).
    pub fn delete(
        &mut self,
        with: Option<(&With, bool)>,
        tab: Option<&SrcList>,
        where_: Option<&Expr>,
    ) {
        let mut n =
            i32::from(with.is_some()) + i32::from(tab.is_some()) + i32::from(where_.is_some());
        self.push(false);
        self.line(b"DELETE");
        if let Some((w, outer)) = with {
            n -= 1;
            self.push(n > 0);
            self.with(Some(w), outer, false);
            self.pop();
        }
        if tab.is_some() {
            n -= 1;
            self.push(n > 0);
            self.line(b"FROM");
            self.src_list(tab);
            self.pop();
        }
        if let Some(w) = where_ {
            n -= 1;
            self.push(n > 0);
            self.line(b"WHERE");
            self.expr(Some(w), false);
            self.pop();
        }
        self.pop();
    }

    /// `sqlite3TreeViewInsert` (without a VALUES list or triggers).
    pub fn insert(
        &mut self,
        with: Option<(&With, bool)>,
        tab: Option<&SrcList>,
        columns: Option<&IdList>,
        select: Option<&Select>,
        on_error: u8,
        upsert: Option<&Upsert>,
    ) {
        let label: &[u8] = match on_error {
            oe::REPLACE => b"REPLACE",
            oe::IGNORE => b"INSERT OR IGNORE",
            oe::ROLLBACK => b"INSERT OR ROLLBACK",
            oe::ABORT => b"INSERT OR ABORT",
            oe::FAIL => b"INSERT OR FAIL",
            _ => b"INSERT",
        };
        self.push(false);
        self.line(label);
        let mut n = [
            with.is_some(),
            tab.is_some(),
            columns.is_some(),
            select.is_some(),
            upsert.is_some(),
        ]
        .iter()
        .filter(|&&b| b)
        .count() as i32;
        if let Some((w, outer)) = with {
            n -= 1;
            self.push(n > 0);
            self.with(Some(w), outer, false);
            self.pop();
        }
        if tab.is_some() {
            n -= 1;
            self.push(n > 0);
            self.line(b"INTO");
            self.src_list(tab);
            self.pop();
        }
        if columns.is_some() {
            n -= 1;
            self.id_list(columns, n > 0, "COLUMNS");
        }
        if select.is_some() {
            n -= 1;
            self.push(n > 0);
            self.line(b"DATA-SOURCE");
            self.select(select, false);
            self.pop();
        }
        if upsert.is_some() {
            n -= 1;
            self.push(n > 0);
            self.line(b"UPSERT");
            self.upsert(upsert, false);
            self.pop();
        }
        self.pop();
    }

    /// `sqlite3TreeViewUpdate` (without ORDER BY, LIMIT, upsert or
    /// triggers).
    pub fn update(
        &mut self,
        with: Option<(&With, bool)>,
        tab: Option<&SrcList>,
        changes: Option<&ExprList>,
        where_: Option<&Expr>,
        on_error: u8,
    ) {
        let label: &[u8] = match on_error {
            oe::REPLACE => b"UPDATE OR REPLACE",
            oe::IGNORE => b"UPDATE OR IGNORE",
            oe::ROLLBACK => b"UPDATE OR ROLLBACK",
            oe::ABORT => b"UPDATE OR ABORT",
            oe::FAIL => b"UPDATE OR FAIL",
            _ => b"UPDATE",
        };
        self.push(false);
        self.line(label);
        let mut n = [
            with.is_some(),
            tab.is_some(),
            changes.is_some(),
            where_.is_some(),
        ]
        .iter()
        .filter(|&&b| b)
        .count() as i32;
        if let Some((w, outer)) = with {
            n -= 1;
            self.push(n > 0);
            self.with(Some(w), outer, false);
            self.pop();
        }
        if tab.is_some() {
            n -= 1;
            self.push(n > 0);
            self.line(b"FROM");
            self.src_list(tab);
            self.pop();
        }
        if changes.is_some() {
            n -= 1;
            self.expr_list(changes, n > 0, "SET");
        }
        if let Some(w) = where_ {
            n -= 1;
            self.push(n > 0);
            self.line(b"WHERE");
            self.expr(Some(w), false);
            self.pop();
        }
        self.pop();
    }
}
