//! Getting a SELECT ready for code generation (`select.c`'s
//! `sqlite3SelectPrep` and what it calls): compound SELECTs with COLLATE
//! in their ORDER BY made into subqueries, the FROM clause looked up
//! (tables, views, CTEs, subqueries), joins turned into WHERE terms, `*`
//! expanded, the names resolved ([`super::resolve`]) and the column types
//! of subqueries worked out.

use crate::connection::flags as dbf;
use crate::connection::limit;
use crate::util::bstr::bstr;
use crate::util::strings::{str_icmp, str_ihash};
use crate::vdbe::mem::aff;

use super::ast::*;
use super::build::locate_table_item;
use super::expr::{
    expr, expr_alloc, expr_and, list_append, p_expr, select_dup, set_height_and_flags,
    skip_collate_and_likely,
};
use super::exprinfo::{
    expr_affinity, expr_coll_seq, expr_data_type, with_tab, with_tab_mut, AFF_FLEXNUM,
};
use super::parse::Parse;
use super::resolve::{
    create_column_expr, id_list_index, match_ename, resolve_select_names, src_item_column_used,
    NameCtx,
};
use super::schema::{
    affinity_type, colflag, column_type, tf, Column, Table, TableKind, STD_TYPE, STD_TYPE_AFFINITY,
};
use super::select::{attach_subquery, src_item_name};
use super::tk;
use super::walker::{
    walk_expr, walk_expr_list, walk_expr_nn, walk_select, walk_select_expr, walk_select_from,
    Walker, Wrc,
};

/// `sqlite3SelectPrep`: expand, resolve and type `s`, within the outer
/// name contexts `outer`.
pub fn select_prep(p: &mut Parse, s: &mut Select, outer: &mut Vec<NameCtx>) {
    if s.sel_flags & sf::HAS_TYPE_INFO != 0 {
        return;
    }
    select_expand(p, s);
    if p.n_err > 0 {
        return;
    }
    resolve_select_names(p, s, outer);
    if p.n_err > 0 {
        return;
    }
    select_add_type_info(p, s);
}

/// A SELECT with nothing in it (C's zeroed `Select`).
fn empty_select() -> Select {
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

/// The SELECT `d` steps along `pPrior` from `s`.
fn nth_prior(s: &mut Select, d: usize) -> &mut Select {
    let mut cur = s;
    for _ in 0..d {
        cur = cur.prior.as_deref_mut().expect("a prior");
    }
    cur
}

/// The left-most SELECT of the compound `s`.
fn leftmost(s: &Select) -> &Select {
    let mut cur = s;
    while let Some(x) = cur.prior.as_deref() {
        cur = x;
    }
    cur
}

/// The parts of the compound `s`, left-most first (C's `pNext` order).
fn parts_left_to_right(s: &Select) -> Vec<&Select> {
    let mut v = vec![s];
    let mut cur = s;
    while let Some(x) = cur.prior.as_deref() {
        v.push(x);
        cur = x;
    }
    v.reverse();
    v
}

/// `sqlite3SelectExpand`
fn select_expand(p: &mut Parse, s: &mut Select) {
    if p.has_compound {
        let mut w = Converter { p };
        walk_select(&mut w, Some(s));
    }
    let mut w = Expander { p, e_code: false };
    w.walk(s);
}

/// The walk of `convertCompoundSelectToSubquery`.
struct Converter<'r, 'a> {
    p: &'r mut Parse<'a>,
}

impl Walker for Converter<'_, '_> {
    fn expr(&mut self, _e: &mut Expr) -> Wrc {
        Wrc::Continue
    }

    fn select(&mut self, s: &mut Select) -> Option<Wrc> {
        convert_compound_select_to_subquery(self.p, s);
        Some(Wrc::Continue)
    }
}

/// `convertCompoundSelectToSubquery`
fn convert_compound_select_to_subquery(p: &mut Parse, s: &mut Select) {
    if s.prior.is_none() {
        return;
    }
    let Some(ob) = &s.order_by else { return };
    let mut x = Some(&*s);
    while let Some(y) = x {
        if y.op != tk::ALL && y.op != tk::SELECT {
            break;
        }
        x = y.prior.as_deref();
    }
    if x.is_none() {
        return;
    }
    if ob.a[0].i_order_by_col != 0 {
        return;
    }
    if !ob
        .a
        .iter()
        .any(|it| it.expr.as_deref().is_some_and(|e| e.has(ep::COLLATE)))
    {
        return;
    }
    let mut sub = std::mem::replace(s, empty_select());
    s.op = tk::SELECT;
    s.sel_id = sub.sel_id;
    s.n_select_row = sub.n_select_row;
    s.sel_flags = (sub.sel_flags & !sf::COMPOUND) | sf::CONVERTED;
    s.win = sub.win.clone();
    s.group_by = sub.group_by.take();
    s.having = sub.having.take();
    s.order_by = sub.order_by.take();
    s.limit = sub.limit.take();
    s.e_list = Some(list_append(None, Some(expr(tk::ASTERISK, None))));
    let mut src = super::select::src_list_append(p, None, None, None).expect("a FROM clause");
    attach_subquery(&mut src.a[0], Box::new(sub));
    s.src = Some(src);
}

/// The walk of `selectExpander` and `sqlite3SelectPopWith`.
struct Expander<'r, 'a> {
    p: &'r mut Parse<'a>,
    /// `eCode`: give the SELECTs new identities (they are copies of a
    /// view's).
    e_code: bool,
}

impl Walker for Expander<'_, '_> {
    fn expr(&mut self, _e: &mut Expr) -> Wrc {
        Wrc::Continue
    }

    fn select(&mut self, s: &mut Select) -> Option<Wrc> {
        Some(if self.walk(s) { Wrc::Abort } else { Wrc::Prune })
    }

    /// (C's `xSelectCallback2` is `sqlite3SelectPopWith`.)
    fn walks_win_defn(&self) -> bool {
        true
    }
}

impl Expander<'_, '_> {
    /// `sqlite3WalkSelect` with this walk's callbacks: true if aborted.
    fn walk(&mut self, s: &mut Select) -> bool {
        let n = {
            let mut n = 1;
            let mut cur = s.prior.as_deref();
            while let Some(x) = cur {
                n += 1;
                cur = x.prior.as_deref();
            }
            n
        };
        // The WITH clause of the compound (on its right-most SELECT) and
        // the stack's length before it was pushed.
        let mut pushed: Option<usize> = None;
        for d in 0..n {
            let x = nth_prior(s, d);
            let (rc, push) = self.expand(x);
            if d == 0 {
                pushed = push;
            }
            match rc {
                Wrc::Abort => return true,
                Wrc::Prune => return false,
                Wrc::Continue => {}
            }
            if walk_select_expr(self, x) || walk_select_from(self, x) {
                return true;
            }
            if x.prior.is_none() {
                // sqlite3SelectPopWith
                if let Some(len) = pushed {
                    if !self.p.with.is_empty() {
                        self.p.with.truncate(len);
                    }
                }
            }
        }
        false
    }

    /// `selectExpander`, with where `sqlite3WithPush` left the stack.
    #[allow(clippy::too_many_lines)]
    fn expand(&mut self, s: &mut Select) -> (Wrc, Option<usize>) {
        let sel_flags = s.sel_flags;
        s.sel_flags |= sf::EXPANDED;
        if sel_flags & sf::EXPANDED != 0 {
            return (Wrc::Prune, None);
        }
        if self.e_code {
            self.p.n_select += 1;
            s.sel_id = self.p.n_select;
        }
        if !self.p.with.is_empty() && s.sel_flags & sf::VIEW != 0 {
            s.with.get_or_insert_with(Box::default).b_view = true;
        }
        let mut pushed = None;
        if let Some(w) = s.with.as_deref_mut() {
            if self.p.n_err == 0 {
                w.has_outer = !self.p.with.is_empty();
                pushed = Some(self.p.with.len());
                self.p.with.push(w.clone());
            }
        }
        if let Some(src) = s.src.as_deref_mut() {
            assign_cursors(self.p, src);
        }
        let n_src = s.src.as_ref().map_or(0, |x| x.a.len());
        for i in 0..n_src {
            let it = &mut s.src.as_mut().expect("a FROM clause").a[i];
            if it.tab.is_some() {
                continue;
            }
            if it.z_name.is_none() {
                if let SrcU4::Subq(q) = &mut it.u4 {
                    if self.walk(&mut q.select) {
                        return (Wrc::Abort, pushed);
                    }
                }
                if expand_subquery(self.p, it) {
                    return (Wrc::Abort, pushed);
                }
            } else {
                let rc = self.resolve_cte_term(it);
                if rc > 1 {
                    return (Wrc::Abort, pushed);
                }
                if rc == 0 {
                    let Some((i_db, name)) = locate_table_item(self.p, 0, it) else {
                        return (Wrc::Abort, pushed);
                    };
                    let n_ref = self
                        .p
                        .tab_refs
                        .entry((i_db, name.to_ascii_lowercase()))
                        .or_insert(0);
                    if 1 + *n_ref >= 0xffff {
                        self.p.error_msg(format!(
                            "too many references to \"{}\": max 65535",
                            bstr(&name)
                        ));
                        return (Wrc::Abort, pushed);
                    }
                    *n_ref += 1;
                    let tref = TabRef::Schema {
                        i_db,
                        name: name.clone(),
                    };
                    it.tab = Some(tref.clone());
                    let (is_virtual, is_ordinary, is_view) = with_tab(self.p.db, &tref, |t| {
                        (t.is_virtual(), t.is_ordinary(), t.is_view())
                    })
                    .unwrap_or((false, true, false));
                    if !is_virtual && cannot_be_function(self.p, it) {
                        return (Wrc::Abort, pushed);
                    }
                    if !is_ordinary {
                        if view_get_column_names(self.p, &tref) {
                            return (Wrc::Abort, pushed);
                        }
                        if is_view {
                            if self.p.db.flags & dbf::ENABLE_VIEW == 0 && i_db != 1 {
                                self.p.error_msg(format!(
                                    "access to view \"{}\" prohibited",
                                    bstr(&name)
                                ));
                            }
                            let sel = with_tab(self.p.db, &tref, |t| match &t.kind {
                                TableKind::View { select: Some(s) } => Some(select_dup(s, false)),
                                _ => None,
                            })
                            .flatten();
                            if let Some(sel) = sel {
                                attach_subquery(it, sel);
                            }
                        } else if is_virtual
                            && (it.fg.from_ddl
                                || self.p.prep_flags & crate::vdbe::api::prep::FROM_DDL != 0)
                        {
                            let risk = with_tab(self.p.db, &tref, |t| {
                                super::vtab::get_vtable(self.p.db, t).map_or(0, |v| v.e_vtab_risk)
                            })
                            .unwrap_or(0);
                            let trusted = u8::from(self.p.db.flags & dbf::TRUSTED_SCHEMA != 0);
                            if risk > trusted {
                                self.p.error_msg(format!(
                                    "unsafe use of virtual table \"{}\"",
                                    bstr(&name)
                                ));
                            }
                        }
                        with_tab_mut(self.p.db, &tref, |t| t.n_col_busy = true);
                        let saved = self.e_code;
                        self.e_code = true;
                        let mut rc = false;
                        if it.fg.is_subquery {
                            if let SrcU4::Subq(q) = &mut it.u4 {
                                rc = self.walk(&mut q.select);
                            }
                        }
                        self.e_code = saved;
                        with_tab_mut(self.p.db, &tref, |t| t.n_col_busy = false);
                        // (C does not stop here on an error: the walk's
                        // caller sees it in nErr.)
                        let _ = rc;
                    }
                }
            }
            let it = &s.src.as_ref().expect("a FROM clause").a[i];
            if it.fg.is_indexed_by && indexed_by_lookup(self.p, it) {
                return (Wrc::Abort, pushed);
            }
        }
        if self.p.n_err > 0 || process_join(self.p, s) {
            return (Wrc::Abort, pushed);
        }
        expand_stars(self.p, s, sel_flags);
        if let Some(l) = &s.e_list {
            if l.a.len() as i32 > self.p.limit(limit::COLUMN) {
                self.p.error_msg("too many columns in result set");
                return (Wrc::Abort, pushed);
            }
        }
        (Wrc::Continue, pushed)
    }

    /// `resolveFromTermToCte`: 0 if `it` names no CTE, 1 if it does, 2 on
    /// error.
    #[allow(clippy::too_many_lines)]
    fn resolve_cte_term(&mut self, it: &mut SrcItem) -> i32 {
        if self.p.with.is_empty() || self.p.n_err > 0 {
            return 0;
        }
        if !it.fg.fixed_schema && matches!(it.u4, SrcU4::Database(_)) {
            return 0;
        }
        if it.fg.not_cte {
            return 0;
        }
        // searchWith
        let name = it.z_name.clone().unwrap_or_default();
        let mut found = None;
        for (wi, w) in self.p.with.iter().enumerate().rev() {
            if let Some(ci) = w.a.iter().position(|c| str_icmp(&name, &c.z_name) == 0) {
                found = Some((wi, ci));
                break;
            }
            if w.b_view {
                break;
            }
        }
        let Some((wi, ci)) = found else { return 0 };
        let cte_name = self.p.with[wi].a[ci].z_name.clone();
        if let Some(e) = self.p.with[wi].a[ci].z_cte_err {
            self.p.error_msg(e.replace("%s", &bstr(&cte_name)));
            return 2;
        }
        if cannot_be_function(self.p, it) {
            return 2;
        }
        let cte_use = {
            let c = &self.p.with[wi].a[ci];
            let mut cell = c.p_use.lock();
            cell.get_or_insert_with(|| {
                Shared::new(CteUse {
                    n_use: 0,
                    e_m10d: c.e_m10d,
                    ..Default::default()
                })
            })
            .clone()
        };
        let tab = Shared::new(Table {
            name: cte_name.clone(),
            n_tab_ref: 1,
            i_pkey: -1,
            n_row_log_est: 200,
            tab_flags: tf::EPHEMERAL | tf::NO_VISIBLE_ROWID,
            ..Default::default()
        });
        it.tab = Some(TabRef::Eph(tab.clone()));
        let sel = self.p.with[wi].a[ci]
            .select
            .as_deref()
            .map(|s| select_dup(s, false))
            .unwrap_or_else(|| Box::new(empty_select()));
        attach_subquery(it, sel);
        let SrcU4::Subq(q) = &mut it.u4 else {
            unreachable!()
        };
        let sel = &mut q.select;
        sel.sel_flags |= sf::COPY_CTE;
        if it.fg.is_indexed_by {
            let ib = match &it.u1 {
                SrcU1::IndexedBy(z) => z.clone(),
                _ => Vec::new(),
            };
            self.p
                .error_msg(format!("no such index: \"{}\"", bstr(&ib)));
            return 2;
        }
        it.fg.is_cte = true;
        it.cte_use = Some(cte_use.clone());
        cte_use.lock().n_use += 1;
        let SrcU4::Subq(q) = &mut it.u4 else {
            unreachable!()
        };
        let sel = &mut q.select;
        // Is it recursive?
        let sel_op = sel.op;
        let may_recursive = sel_op == tk::ALL || sel_op == tk::UNION;
        let mut rec_d = 0;
        let mut i_rec_tab = -1;
        while may_recursive && nth_prior(sel, rec_d).op == sel_op {
            let n_tab = &mut self.p.n_tab;
            let rec = nth_prior(sel, rec_d);
            let mut err = false;
            if let Some(src) = rec.src.as_deref_mut() {
                for item in &mut src.a {
                    if item
                        .z_name
                        .as_deref()
                        .is_some_and(|n| str_icmp(n, &cte_name) == 0)
                        && !item.fg.had_schema
                        && !item.fg.is_subquery
                        && (item.fg.fixed_schema || !matches!(item.u4, SrcU4::Database(_)))
                    {
                        item.tab = Some(TabRef::Eph(tab.clone()));
                        tab.lock().n_tab_ref += 1;
                        item.fg.is_recursive = true;
                        if rec.sel_flags & sf::RECURSIVE != 0 {
                            err = true;
                            break;
                        }
                        rec.sel_flags |= sf::RECURSIVE;
                        if i_rec_tab < 0 {
                            i_rec_tab = *n_tab;
                            *n_tab += 1;
                        }
                        item.i_cursor = i_rec_tab;
                    }
                }
            }
            if err {
                self.p.error_msg(format!(
                    "multiple references to recursive table: {}",
                    bstr(&cte_name)
                ));
                return 2;
            }
            if rec.sel_flags & sf::RECURSIVE == 0 || rec.prior.is_none() {
                break;
            }
            rec_d += 1;
        }
        let depth_limit = self.p.limit(limit::EXPR_DEPTH);
        if self.p.n_tab >= depth_limit {
            self.p.n_nest_sel = self.p.n_tab;
        }
        self.p.n_nest_sel += 1;
        if check_subquery_nesting_depth(self.p) {
            return 2;
        }
        self.p.with[wi].a[ci].z_cte_err = Some("circular reference: %s");
        let saved_tail = self.p.with.split_off(wi + 1);
        // pWith: an error clears pParse->pWith, and C puts it back from
        // its own pointers.
        let prefix = self.p.with.clone();
        let restore = |p: &mut Parse, tail: Vec<With>| {
            if p.with.len() < wi + 1 {
                p.with = prefix.clone();
            }
            p.with.truncate(wi + 1);
            p.with.extend(tail);
        };
        let rc = if sel.sel_flags & sf::RECURSIVE != 0 {
            let w = sel.with.take();
            let rec = nth_prior(sel, rec_d);
            rec.with = w;
            let rc = self.walk(rec);
            let w = rec.with.take();
            sel.with = w;
            rc
        } else {
            self.walk(sel)
        };
        if rc {
            restore(self.p, saved_tail);
            return 2;
        }
        if self.p.with.len() < wi + 1 {
            self.p.with = prefix.clone();
        }
        self.p.with.truncate(wi + 1);
        self.p.n_nest_sel -= 1;
        let left = leftmost(sel);
        let mut e_list = left.e_list.as_deref();
        let cols = self.p.with.get(wi).and_then(|w| w.a[ci].cols.clone());
        if let Some(cols) = &cols {
            if let Some(l) = e_list {
                if l.a.len() != cols.a.len() {
                    self.p.error_msg(format!(
                        "table {} has {} values for {} columns",
                        bstr(&cte_name),
                        l.a.len(),
                        cols.a.len()
                    ));
                    restore(self.p, saved_tail);
                    return 2;
                }
            }
            e_list = Some(cols);
        }
        let columns = columns_from_expr_list(self.p, e_list);
        tab.lock().cols = columns;
        if may_recursive {
            let e: &'static str = if sel.sel_flags & sf::RECURSIVE != 0 {
                "multiple recursive references: %s"
            } else {
                "recursive reference in a subquery: %s"
            };
            if let Some(w) = self.p.with.get_mut(wi) {
                w.a[ci].z_cte_err = Some(e);
            }
            self.walk(sel);
            if self.p.with.len() < wi + 1 {
                self.p.with = prefix.clone();
            }
        }
        if let Some(w) = self.p.with.get_mut(wi) {
            w.a[ci].z_cte_err = None;
        }
        restore(self.p, saved_tail);
        1
    }
}

/// `checkSubqueryNestingDepth`: true (with an error) if too deep.
fn check_subquery_nesting_depth(p: &mut Parse) -> bool {
    if p.n_nest_sel >= p.limit(limit::EXPR_DEPTH) {
        p.error_msg("VIEWs and/or subqueries nested too deep");
        return true;
    }
    false
}

/// `cannotBeFunction`
fn cannot_be_function(p: &mut Parse, it: &SrcItem) -> bool {
    if it.fg.is_tab_func {
        p.error_msg(format!(
            "'{}' is not a function",
            bstr(it.z_name.as_deref().unwrap_or_default())
        ));
        return true;
    }
    false
}

/// `sqlite3IndexedByLookup`: true (with an error) if the index is not
/// there.
pub fn indexed_by_lookup(p: &mut Parse, it: &SrcItem) -> bool {
    let z = match &it.u1 {
        SrcU1::IndexedBy(z) => z.clone(),
        _ => Vec::new(),
    };
    let found = it
        .tab
        .as_ref()
        .and_then(|t| {
            with_tab(p.db, t, |t| {
                t.indexes.iter().any(|x| str_icmp(&x.name, &z) == 0)
            })
        })
        .unwrap_or(false);
    if !found {
        p.error_msg(format!("no such index: {}", bstr(&z)));
        p.check_schema = true;
        return true;
    }
    false
}

/// `sqlite3SrcListAssignCursors`
pub fn assign_cursors(p: &mut Parse, list: &mut SrcList) {
    for it in &mut list.a {
        if it.i_cursor >= 0 {
            continue;
        }
        it.i_cursor = p.n_tab;
        p.n_tab += 1;
        if it.fg.is_subquery {
            if let SrcU4::Subq(q) = &mut it.u4 {
                if let Some(src) = q.select.src.as_deref_mut() {
                    assign_cursors(p, src);
                }
            }
        }
    }
}

/// `sqlite3ExpandSubquery`: the table of a subquery in a FROM clause.
/// True on error.
fn expand_subquery(p: &mut Parse, it: &mut SrcItem) -> bool {
    let name = match &it.z_alias {
        Some(a) => a.clone(),
        None => src_item_name(it),
    };
    let SrcU4::Subq(q) = &it.u4 else { return false };
    let cols = columns_from_expr_list(p, leftmost(&q.select).e_list.as_deref());
    let t = Table {
        name,
        cols,
        n_tab_ref: 1,
        i_pkey: -1,
        kind: TableKind::View { select: None },
        n_row_log_est: 200,
        tab_flags: tf::EPHEMERAL | tf::NO_VISIBLE_ROWID,
        ..Default::default()
    };
    it.tab = Some(TabRef::Eph(Shared::new(t)));
    p.n_err > 0
}

/// `sqlite3ColumnsFromExprList`: columns named after the expressions of
/// a result set (`column1`, ... for expressions without names), made
/// unique.
pub fn columns_from_expr_list(p: &mut Parse, l: Option<&ExprList>) -> Vec<Column> {
    let Some(l) = l else { return Vec::new() };
    let mut cols: Vec<Column> = Vec::new();
    // The names so far (lower case) and their items.
    let mut seen: Vec<(Vec<u8>, usize)> = Vec::new();
    for (i, x) in l.a.iter().enumerate() {
        if p.n_err > 0 {
            break;
        }
        let mut col = Column::default();
        let mut z_name: Option<Vec<u8>> = x.z_ename.clone();
        if x.z_ename.is_some() && x.e_ename == ename::NAME {
            // The column has an "AS name".
        } else if let Some(e) = x.expr.as_deref() {
            let mut ce = skip_collate_and_likely(e);
            while ce.op == tk::DOT {
                match ce.right.as_deref() {
                    Some(r) => ce = r,
                    None => break,
                }
            }
            if ce.op == tk::COLUMN {
                if let ExprY::Tab(t) = &ce.y {
                    let i_col = ce.i_column;
                    z_name = with_tab(p.db, t, |t| {
                        let c = if i_col < 0 { t.i_pkey } else { i_col };
                        if c >= 0 {
                            t.cols
                                .get(c as usize)
                                .map_or_else(Vec::new, |c| c.name.clone())
                        } else {
                            b"rowid".to_vec()
                        }
                    });
                }
            } else if ce.op == tk::ID {
                z_name = ce.token.clone();
            }
        }
        let mut name = match z_name {
            Some(z) if super::expr::is_true_or_false(&z) == 0 => z,
            _ => format!("column{}", i + 1).into_bytes(),
        };
        let mut cnt: u32 = 0;
        while let Some(&(_, k)) = seen.iter().find(|(n, _)| str_icmp(n, &name) == 0) {
            if l.a[k].b_using_term {
                col.col_flags |= colflag::NOEXPAND;
            }
            let mut n_name = name.len();
            if n_name > 0 {
                let mut j = n_name - 1;
                while j > 0 && name[j].is_ascii_digit() {
                    j -= 1;
                }
                if name[j] == b':' {
                    n_name = j;
                }
            }
            cnt += 1;
            let mut z = name[..n_name].to_vec();
            z.extend_from_slice(format!(":{cnt}").as_bytes());
            name = z;
            p.progress_check();
            if cnt > 3 {
                let mut b = [0u8; 4];
                crate::random::randomness(&mut b);
                cnt = u32::from_ne_bytes(b);
            }
        }
        col.h_name = str_ihash(&name);
        if x.b_no_expand {
            col.col_flags |= colflag::NOEXPAND;
        }
        seen.push((name.clone(), i));
        col.name = name;
        cols.push(col);
    }
    if p.n_err > 0 {
        return Vec::new();
    }
    cols
}

/// `columnTypeImpl`: the declared type of the column `e` refers to, if
/// any.  `chain` are the FROM clauses in scope, innermost first.
fn column_type_impl(p: &Parse, chain: &[&SrcList], e: &Expr) -> Option<Vec<u8>> {
    match e.op {
        tk::COLUMN => {
            let mut hit = None;
            for (k, src) in chain.iter().enumerate() {
                if let Some(it) = src.a.iter().find(|it| it.i_cursor == e.i_table) {
                    hit = Some((k, it));
                    break;
                }
            }
            let (k, it) = hit?;
            let tab = it.tab.as_ref()?;
            if it.fg.is_subquery {
                let SrcU4::Subq(q) = &it.u4 else { return None };
                let s = &q.select;
                let i_col = e.i_column;
                let l = s.e_list.as_deref()?;
                if i_col >= 0 && (i_col as usize) < l.a.len() {
                    let x = l.a[i_col as usize].expr.as_deref()?;
                    let mut c2: Vec<&SrcList> = Vec::with_capacity(chain.len() + 1);
                    if let Some(src) = s.src.as_deref() {
                        c2.push(src);
                    }
                    c2.extend_from_slice(&chain[k..]);
                    return column_type_impl(p, &c2, x);
                }
                None
            } else if e.i_column < 0 {
                Some(b"INTEGER".to_vec())
            } else {
                let i = e.i_column as usize;
                with_tab(p.db, tab, |t| {
                    // (sqlite3ColumnType(pCol, 0): no type is NULL, an
                    // empty one, as HIDDEN can leave, is "".)
                    t.cols.get(i).and_then(|c| {
                        (c.col_flags & colflag::HASTYPE != 0 || c.e_ctype != 0)
                            .then(|| column_type(c, b"").to_vec())
                    })
                })
                .flatten()
            }
        }
        tk::SELECT => {
            let s = e.select()?;
            let x = s.e_list.as_deref()?.a.first()?.expr.as_deref()?;
            let mut c2: Vec<&SrcList> = Vec::with_capacity(chain.len() + 1);
            if let Some(src) = s.src.as_deref() {
                c2.push(src);
            }
            c2.extend_from_slice(chain);
            column_type_impl(p, &c2, x)
        }
        _ => None,
    }
}

/// `sqlite3SubqueryColumnTypes`: the affinities, types and collations of
/// the columns of `tab`, from the result set of `s`.
pub fn subquery_column_types(p: &mut Parse, tab: &Shared<Table>, s: &Select, aff_default: u8) {
    if p.in_rename_object() {
        return;
    }
    let parts = parts_left_to_right(s);
    let left = parts[0];
    let Some(a) = left.e_list.as_deref() else {
        return;
    };
    let n_col = tab.lock().cols.len();
    for i in 0..n_col {
        let col_flags = tab.lock().cols[i].col_flags;
        tab.lock().tab_flags |= u32::from(col_flags & colflag::NOINSERT);
        let Some(pe) = a.a.get(i).and_then(|x| x.expr.as_deref()) else {
            continue;
        };
        let mut m = 0;
        let mut k = 0;
        let mut affinity = expr_affinity(p.db, pe);
        let nth = |k: usize| {
            parts[k]
                .e_list
                .as_deref()
                .and_then(|l| l.a.get(i))
                .and_then(|x| x.expr.as_deref())
        };
        while affinity <= aff::NONE && k + 1 < parts.len() {
            m |= expr_data_type(p.db, nth(k));
            k += 1;
            affinity = nth(k).map_or(0, |e| expr_affinity(p.db, e));
        }
        if affinity <= aff::NONE {
            affinity = aff_default;
        }
        if affinity >= aff::TEXT && (k + 1 < parts.len() || k != 0) {
            for kk in k + 1..parts.len() {
                m |= expr_data_type(p.db, nth(kk));
            }
            if (affinity == aff::TEXT && m & 0x01 != 0)
                || (affinity >= aff::NUMERIC && m & 0x02 != 0)
            {
                affinity = aff::BLOB;
            }
            if affinity >= aff::NUMERIC && pe.op == tk::CAST {
                affinity = AFF_FLEXNUM;
            }
        }
        tab.lock().cols[i].affinity = affinity;
        let chain: Vec<&SrcList> = left.src.as_deref().into_iter().collect();
        let mut z_type = column_type_impl(p, &chain, pe);
        if z_type
            .as_deref()
            .map_or(true, |z| affinity != affinity_type(z, None))
        {
            if affinity == aff::NUMERIC || affinity == AFF_FLEXNUM {
                z_type = Some(b"NUM".to_vec());
            } else {
                z_type = (1..STD_TYPE.len())
                    .find(|&j| STD_TYPE_AFFINITY[j] == affinity)
                    .map(|j| STD_TYPE[j].to_vec());
            }
        }
        if let Some(z) = z_type {
            let mut t = tab.lock();
            let c = &mut t.cols[i];
            c.col_flags &= !(colflag::HASTYPE | colflag::HASCOLL);
            c.coll = None;
            c.type_ = Some(z);
            c.col_flags |= colflag::HASTYPE;
        }
        if let Some(coll) = expr_coll_seq(p, pe) {
            let mut t = tab.lock();
            let c = &mut t.cols[i];
            c.coll = Some(coll);
            c.col_flags |= colflag::HASCOLL;
        }
    }
    tab.lock().sz_tab_row = 1;
}

/// `sqlite3ResultSetOfSelect`: a table with the columns of `s`'s result
/// set (`None` on error).
pub fn result_set_of_select(p: &mut Parse, s: &mut Select, aff_default: u8) -> Option<Table> {
    p.n_nest_sel += 1;
    if check_subquery_nesting_depth(p) {
        return None;
    }
    let saved = p.db.flags;
    p.db.flags &= !dbf::FULL_COL_NAMES;
    p.db.flags |= dbf::SHORT_COL_NAMES;
    select_prep(p, s, &mut Vec::new());
    p.db.flags = saved;
    if p.n_err > 0 {
        return None;
    }
    let cols = columns_from_expr_list(p, leftmost(s).e_list.as_deref());
    let tab = Shared::new(Table {
        n_tab_ref: 1,
        n_row_log_est: 200,
        cols,
        ..Default::default()
    });
    subquery_column_types(p, &tab, s, aff_default);
    let mut t = tab.lock().clone();
    t.i_pkey = -1;
    p.n_nest_sel -= 1;
    Some(t)
}

/// `sqlite3ViewGetColumnNames`: work out the columns of the view (or
/// virtual table) `tref`.  True on error.
pub fn view_get_column_names(p: &mut Parse, tref: &TabRef) -> bool {
    // The references the view's SELECT makes while its columns are found
    // are given back when that copy is freed, as in C.
    let saved_refs = p.tab_refs.clone();
    let r = view_get_column_names_inner(p, tref);
    p.tab_refs = saved_refs;
    r
}

fn view_get_column_names_inner(p: &mut Parse, tref: &TabRef) -> bool {
    let Some((is_virtual, n_col, busy, name, sel)) = with_tab(p.db, tref, |t| {
        let sel = match &t.kind {
            TableKind::View { select: Some(s) } => Some(select_dup(s, false)),
            _ => None,
        };
        (
            t.is_virtual(),
            t.cols.len(),
            t.n_col_busy,
            t.name.clone(),
            sel,
        )
    }) else {
        return false;
    };
    if is_virtual {
        let Some((i_db, epo)) =
            with_tab(p.db, tref, |t| (t.i_db, t.tab_flags & tf::EPONYMOUS != 0))
        else {
            return false;
        };
        p.db.n_schema_lock += 1;
        let rc = super::vtab::call_connect(p, i_db, &name, epo);
        p.db.n_schema_lock -= 1;
        return rc != crate::error::ErrorCode::OK;
    }
    if !busy && n_col > 0 {
        return false;
    }
    if busy {
        p.error_msg(format!("view {} is circularly defined", bstr(&name)));
        return true;
    }
    let mut n_err = 0;
    if let Some(mut sel) = sel {
        let n_tab = p.n_tab;
        let n_select = p.n_select;
        let e_parse_mode = p.e_parse_mode;
        p.e_parse_mode = super::parse::parse_mode::NORMAL;
        if let Some(src) = sel.src.as_deref_mut() {
            assign_cursors(p, src);
        }
        with_tab_mut(p.db, tref, |t| t.n_col_busy = true);
        let saved_auth = p.db.auth_cb.take();
        let sel_tab = result_set_of_select(p, &mut sel, aff::NONE);
        p.db.auth_cb = saved_auth;
        p.n_tab = n_tab;
        p.n_select = n_select;
        p.e_parse_mode = e_parse_mode;
        let check = with_tab(p.db, tref, |t| t.check.clone()).flatten();
        match sel_tab {
            None => {
                with_tab_mut(p.db, tref, |t| {
                    t.cols.clear();
                    t.n_col_busy = false;
                });
                n_err += 1;
            }
            Some(st) => {
                if let Some(chk) = check {
                    let cols = columns_from_expr_list(p, Some(&chk));
                    let n_e = sel.e_list.as_ref().map_or(0, |l| l.a.len());
                    let tmp = with_tab(p.db, tref, |t| t.clone()).unwrap_or_default();
                    let tmp = Shared::new(Table { cols, ..tmp });
                    if p.n_err == 0 && tmp.lock().cols.len() == n_e {
                        subquery_column_types(p, &tmp, &sel, aff::NONE);
                    }
                    let t2 = tmp.lock().clone();
                    with_tab_mut(p.db, tref, |t| {
                        t.cols = t2.cols;
                        t.tab_flags = t2.tab_flags;
                        t.sz_tab_row = t2.sz_tab_row;
                    });
                } else {
                    with_tab_mut(p.db, tref, |t| {
                        t.cols = st.cols;
                        t.tab_flags |= st.tab_flags & u32::from(colflag::NOINSERT);
                    });
                }
                with_tab_mut(p.db, tref, |t| t.n_col_busy = false);
            }
        }
        with_tab_mut(p.db, tref, |t| t.n_nv_col = t.cols.len() as i16);
    } else {
        n_err += 1;
    }
    if let TabRef::Schema { i_db, .. } = tref {
        if let Some(d) = p.db.dbs.get_mut(*i_db) {
            d.schema.schema_flags |= super::schema::db_flag::UNRESET_VIEWS;
        }
    }
    n_err + p.n_err > 0
}

/// `tableAndColumnIndex`: the first item from `start` to `end` with a
/// column `z_col` (marked used if `mark`).
fn table_and_column_index(
    p: &Parse,
    src: &mut SrcList,
    start: usize,
    end: usize,
    z_col: &[u8],
    mark: bool,
    ignore_hidden: bool,
) -> Option<(usize, usize)> {
    for i in start..=end {
        let Some(t) = src.a[i].tab.as_ref() else {
            continue;
        };
        let hit = with_tab(p.db, t, |t| {
            t.column_index(z_col)
                .filter(|&c| !ignore_hidden || t.cols[c].col_flags & colflag::HIDDEN == 0)
        })
        .flatten();
        if let Some(c) = hit {
            if mark {
                src_item_column_used(&mut src.a[i], c);
            }
            return Some((i, c));
        }
    }
    None
}

/// `sqlite3ProcessJoin`: NATURAL joins get USING clauses, and USING and
/// ON clauses become terms of the WHERE clause.  True on error.
#[allow(clippy::too_many_lines)]
fn process_join(p: &mut Parse, s: &mut Select) -> bool {
    let Some(mut src) = s.src.take() else {
        return false;
    };
    let r = process_join_src(p, s, &mut src);
    s.src = Some(src);
    r
}

#[allow(clippy::too_many_lines)]
fn process_join_src(p: &mut Parse, s: &mut Select, src: &mut SrcList) -> bool {
    let mut seen_tfunc = false;
    let n = src.a.len();
    for i in 0..n.saturating_sub(1) {
        let (Some(_), Some(rtab)) = (src.a[i].tab.clone(), src.a[i + 1].tab.clone()) else {
            continue;
        };
        let join_type = if src.a[i + 1].fg.jointype & jt::OUTER != 0 {
            ep::OUTER_ON
        } else {
            ep::INNER_ON
        };
        if src.a[i + 1].fg.jointype & jt::NATURAL != 0 {
            let r = &src.a[i + 1];
            if r.fg.is_using || matches!(r.u3, OnOrUsing::On(_)) {
                p.error_msg("a NATURAL join may not have an ON or USING clause");
                return true;
            }
            let names: Vec<(Vec<u8>, bool)> = with_tab(p.db, &rtab, |t| {
                t.cols
                    .iter()
                    .map(|c| (c.name.clone(), c.col_flags & colflag::HIDDEN != 0))
                    .collect()
            })
            .unwrap_or_default();
            let mut using: Option<IdList> = None;
            for (z, hidden) in names {
                if hidden {
                    continue;
                }
                if table_and_column_index(p, src, 0, i, &z, false, true).is_some() {
                    using.get_or_insert_with(IdList::default).a.push(Some(z));
                }
            }
            if let Some(u) = using {
                let r = &mut src.a[i + 1];
                r.fg.is_using = true;
                r.fg.is_synth_using = true;
                r.u3 = OnOrUsing::Using(Box::new(u));
            }
            if p.n_err > 0 {
                return true;
            }
        }
        if src.a[i + 1].fg.is_using {
            let list = match &src.a[i + 1].u3 {
                OnOrUsing::Using(l) => (**l).clone(),
                _ => IdList::default(),
            };
            let synth = src.a[i + 1].fg.is_synth_using;
            for z in list.a.iter() {
                let z = z.clone().unwrap_or_default();
                let i_right_col = with_tab(p.db, &rtab, |t| t.column_index(&z)).flatten();
                let left = table_and_column_index(p, src, 0, i, &z, true, synth);
                let (Some(i_right_col), Some((mut i_left, mut i_left_col))) = (i_right_col, left)
                else {
                    p.error_msg(format!(
                        "cannot join using column {} - column not present in both tables",
                        bstr(&z)
                    ));
                    return true;
                };
                let mut e1 = create_column_expr(p.db, src, i_left, i_left_col);
                src_item_column_used(&mut src.a[i_left], i_left_col);
                if src.a[0].fg.jointype & jt::LTORJ != 0 && p.n_err == 0 {
                    e1.flags |= ep::CAN_BE_NULL;
                    let mut args: Option<Box<ExprList>> = None;
                    while let Some((l2, c2)) = (i_left < i)
                        .then(|| table_and_column_index(p, src, i_left + 1, i, &z, true, synth))
                        .flatten()
                    {
                        i_left = l2;
                        i_left_col = c2;
                        let it = &src.a[i_left];
                        if !it.fg.is_using
                            || !matches!(&it.u3, OnOrUsing::Using(u) if id_list_index(u, &z).is_some())
                        {
                            p.error_msg(format!("ambiguous reference to {} in USING()", bstr(&z)));
                            break;
                        }
                        args = Some(list_append(args, Some(e1)));
                        e1 = create_column_expr(p.db, src, i_left, i_left_col);
                        src_item_column_used(&mut src.a[i_left], i_left_col);
                    }
                    if let Some(a) = args {
                        let a = list_append(Some(a), Some(e1));
                        let mut f = expr_alloc(tk::FUNCTION, Some(b"coalesce"), false);
                        if a.a.len() as i32 > p.limit(limit::FUNCTION_ARG) && p.nested == 0 {
                            p.error_msg("too many arguments on function coalesce");
                        }
                        f.x = ExprX::List(a);
                        f.flags |= ep::HAS_FUNC;
                        set_height_and_flags(p, &mut f);
                        f.aff_expr = super::exprinfo::AFF_DEFER;
                        e1 = f;
                    }
                } else if src.a[i + 1].fg.jointype & jt::LEFT != 0 && p.n_err == 0 {
                    e1.flags |= ep::CAN_BE_NULL;
                }
                let e2 = create_column_expr(p.db, src, i + 1, i_right_col);
                src_item_column_used(&mut src.a[i + 1], i_right_col);
                let i_join = e2.i_table;
                let mut eq = p_expr(p, tk::EQ, Some(e1), Some(e2));
                eq.flags |= join_type;
                eq.vva_flags |= ep::VVA_NO_REDUCE;
                eq.w = i_join;
                s.where_ = expr_and(p, s.where_.take(), Some(eq));
            }
        } else if matches!(src.a[i + 1].u3, OnOrUsing::On(_)) {
            let r = &mut src.a[i + 1];
            let OnOrUsing::On(mut on) = std::mem::take(&mut r.u3) else {
                unreachable!()
            };
            set_join_expr(Some(&mut on), r.i_cursor, join_type);
            r.fg.is_on = true;
            s.where_ = expr_and(p, s.where_.take(), Some(on));
            s.sel_flags |= sf::ON_TO_WHERE;
        }
        if !seen_tfunc {
            let l = &src.a[i];
            seen_tfunc = l.fg.is_tab_func && matches!(l.u1, SrcU1::FuncArg(Some(_)));
        }
        let r = &src.a[i + 1];
        if (r.fg.is_tab_func
            && join_type == ep::OUTER_ON
            && matches!(r.u1, SrcU1::FuncArg(Some(_))))
            || (seen_tfunc && join_type == ep::OUTER_ON)
        {
            s.sel_flags |= sf::ON_TO_WHERE;
        }
    }
    false
}

/// `sqlite3SetJoinExpr`
pub fn set_join_expr(mut e: Option<&mut Expr>, i_table: i32, join_flag: u32) {
    while let Some(x) = e {
        x.flags |= join_flag;
        x.vva_flags |= ep::VVA_NO_REDUCE;
        x.w = i_table;
        if let ExprX::List(l) = &mut x.x {
            for it in &mut l.a {
                set_join_expr(it.expr.as_deref_mut(), i_table, join_flag);
            }
        }
        set_join_expr(x.left.as_deref_mut(), i_table, join_flag);
        e = x.right.as_deref_mut();
    }
}

/// `inAnyUsingClause`: whether a USING clause of the `n` items after
/// `base` names `z`.
fn in_any_using_clause(z: &[u8], src: &SrcList, base: usize, n: usize) -> bool {
    src.a[base + 1..=base + n].iter().any(|it| {
        it.fg.is_using && matches!(&it.u3, OnOrUsing::Using(u) if id_list_index(u, z).is_some())
    })
}

/// `sqlite3RowidAlias`
fn rowid_alias(t: &Table) -> Option<&'static [u8]> {
    [&b"_ROWID_"[..], b"ROWID", b"OID"]
        .into_iter()
        .find(|z| t.column_index(z).is_none())
}

/// The `*` and `TABLE.*` expansion of `selectExpander`.
#[allow(clippy::too_many_lines)]
fn expand_stars(p: &mut Parse, s: &mut Select, sel_flags: u32) {
    let Some(e_list) = s.e_list.as_deref() else {
        return;
    };
    let mut elist_flags = 0;
    let mut k = 0;
    while k < e_list.a.len() {
        let e = e_list.a[k].expr.as_deref().expect("an expression");
        if e.op == tk::ASTERISK {
            break;
        }
        if e.op == tk::DOT && e.right.as_deref().is_some_and(|r| r.op == tk::ASTERISK) {
            break;
        }
        elist_flags |= e.flags;
        k += 1;
    }
    if k < e_list.a.len() {
        let old = s.e_list.take().expect("a result set");
        let flags = p.db.flags;
        let long_names = flags & dbf::FULL_COL_NAMES != 0 && flags & dbf::SHORT_COL_NAMES == 0;
        let mut new: Option<Box<ExprList>> = None;
        let src = s.src.as_deref().expect("a FROM clause");
        let n_src = src.a.len();
        for mut it in old.a {
            let e = it.expr.take().expect("an expression");
            elist_flags |= e.flags;
            let is_star = e.op == tk::ASTERISK
                || (e.op == tk::DOT && e.right.as_deref().is_some_and(|r| r.op == tk::ASTERISK));
            if !is_star {
                let mut l = list_append(new, Some(e));
                let x = l.a.last_mut().expect("an item");
                x.z_ename = it.z_ename.take();
                x.e_ename = it.e_ename;
                new = Some(l);
                continue;
            }
            let mut table_seen = false;
            let (z_tname, err_ofst) = if e.op == tk::DOT {
                (
                    e.left.as_deref().and_then(|l| l.token.clone()),
                    e.right.as_deref().map_or(0, |r| r.w),
                )
            } else {
                (None, e.w)
            };
            for i in 0..n_src {
                let from = &src.a[i];
                let Some(tref) = from.tab.as_ref() else {
                    continue;
                };
                let Some(tinfo) = with_tab(p.db, tref, |t| t.clone()) else {
                    continue;
                };
                let z_tab_name = from.z_alias.clone().unwrap_or_else(|| tinfo.name.clone());
                let mut nested: Option<&ExprList> = None;
                let mut z_schema_name: Option<Vec<u8>> = None;
                if from.fg.is_nested_from {
                    if let SrcU4::Subq(q) = &from.u4 {
                        nested = q.select.e_list.as_deref();
                    }
                } else {
                    if let Some(zt) = &z_tname {
                        if str_icmp(zt, &z_tab_name) != 0 {
                            continue;
                        }
                    }
                    z_schema_name = Some(match tref {
                        TabRef::Schema { i_db, .. } => p.db.dbs[*i_db].name.clone().into_bytes(),
                        _ => b"*".to_vec(),
                    });
                }
                let mut using: Option<&IdList> = None;
                if i + 1 < n_src && src.a[i + 1].fg.is_using && sel_flags & sf::NESTED_FROM != 0 {
                    if let OnOrUsing::Using(u) = &src.a[i + 1].u3 {
                        using = Some(u);
                        for z in u.a.iter() {
                            let zu = z.clone().unwrap_or_default();
                            let mut r = expr(tk::ID, Some(&zu));
                            r.w = err_ofst;
                            let mut l = list_append(new, Some(r));
                            let x = l.a.last_mut().expect("an item");
                            let mut n = b"..".to_vec();
                            n.extend_from_slice(&zu);
                            x.z_ename = Some(n);
                            x.e_ename = ename::TAB;
                            x.b_using_term = true;
                            new = Some(l);
                        }
                    }
                }
                let n_col = tinfo.cols.len();
                let mut n_add = n_col;
                if tinfo.visible_rowid() && sel_flags & sf::NESTED_FROM != 0 {
                    n_add += 1;
                }
                let from_using = match &from.u3 {
                    OnOrUsing::Using(u) if from.fg.is_using => Some(&**u),
                    _ => None,
                };
                for j in 0..n_add {
                    let z_name: Vec<u8> = if j == n_col {
                        match rowid_alias(&tinfo) {
                            Some(z) => z.to_vec(),
                            None => continue,
                        }
                    } else {
                        let c = &tinfo.cols[j];
                        if let Some(nf) = nested {
                            if nf.a.get(j).is_some_and(|x| x.e_ename == ename::ROWID) {
                                continue;
                            }
                            if let Some(zt) = &z_tname {
                                if !nf
                                    .a
                                    .get(j)
                                    .is_some_and(|x| match_ename(x, None, Some(zt), None, None))
                                {
                                    continue;
                                }
                            }
                        }
                        if s.sel_flags & sf::INCLUDE_HIDDEN == 0
                            && c.col_flags & colflag::HIDDEN != 0
                        {
                            continue;
                        }
                        if c.col_flags & colflag::NOEXPAND != 0
                            && z_tname.is_none()
                            && sel_flags & sf::NESTED_FROM == 0
                        {
                            continue;
                        }
                        c.name.clone()
                    };
                    table_seen = true;
                    if i > 0
                        && z_tname.is_none()
                        && sel_flags & sf::NESTED_FROM == 0
                        && from_using.is_some_and(|u| id_list_index(u, &z_name).is_some())
                    {
                        continue;
                    }
                    let right = expr(tk::ID, Some(&z_name));
                    let mut ex = if (n_src > 1
                        && (from.fg.jointype & jt::LTORJ == 0
                            || z_tname.is_some()
                            || sel_flags & sf::NESTED_FROM != 0
                            || !in_any_using_clause(&z_name, src, i, n_src - i - 1)))
                        || p.in_rename_object()
                    {
                        let left = expr(tk::ID, Some(&z_tab_name));
                        if p.in_rename_object() {
                            if let Some(el) = e.left.as_deref() {
                                p.rename_token_remap(
                                    super::rename::key_expr(&left),
                                    super::rename::key_expr(el),
                                );
                            }
                        }
                        let mut x = p_expr(p, tk::DOT, Some(left), Some(right));
                        if let Some(zs) = &z_schema_name {
                            let left = expr(tk::ID, Some(zs));
                            x = p_expr(p, tk::DOT, Some(left), Some(x));
                        }
                        x
                    } else {
                        right
                    };
                    ex.w = err_ofst;
                    let mut l = list_append(new, Some(ex));
                    let x = l.a.last_mut().expect("an item");
                    if sel_flags & sf::NESTED_FROM != 0 && !p.in_rename_object() {
                        if let Some(nf) = nested.filter(|nf| j < nf.a.len()) {
                            x.z_ename = nf.a[j].z_ename.clone();
                        } else {
                            let mut z = z_schema_name.clone().unwrap_or_default();
                            z.push(b'.');
                            z.extend_from_slice(&z_tab_name);
                            z.push(b'.');
                            z.extend_from_slice(&z_name);
                            x.z_ename = Some(z);
                        }
                        x.e_ename = if j == n_col { ename::ROWID } else { ename::TAB };
                        if from_using.is_some_and(|u| id_list_index(u, &z_name).is_some())
                            || using.is_some_and(|u| id_list_index(u, &z_name).is_some())
                            || (j < n_col && tinfo.cols[j].col_flags & colflag::NOEXPAND != 0)
                        {
                            x.b_no_expand = true;
                        }
                    } else if long_names {
                        let mut z = z_tab_name.clone();
                        z.push(b'.');
                        z.extend_from_slice(&z_name);
                        x.z_ename = Some(z);
                        x.e_ename = ename::NAME;
                    } else {
                        x.z_ename = Some(z_name.clone());
                        x.e_ename = ename::NAME;
                    }
                    new = Some(l);
                }
            }
            if !table_seen {
                match &z_tname {
                    Some(zt) => p.error_msg(format!("no such table: {}", bstr(zt))),
                    None => p.error_msg("no tables specified"),
                }
            }
        }
        s.e_list = new;
    }
    if s.e_list.is_some() && elist_flags & (ep::HAS_FUNC | ep::SUBQUERY) != 0 {
        s.sel_flags |= sf::COMPLEX_RESULT;
    }
}

/// `sqlite3SelectAddTypeInfo`
fn select_add_type_info(p: &mut Parse, s: &mut Select) {
    struct W<'r, 'a> {
        p: &'r mut Parse<'a>,
    }
    impl Walker for W<'_, '_> {
        fn expr(&mut self, _e: &mut Expr) -> Wrc {
            Wrc::Continue
        }
        fn select(&mut self, _s: &mut Select) -> Option<Wrc> {
            Some(Wrc::Continue)
        }
        /// `selectAddSubqueryTypeInfo`
        fn select2(&mut self, s: &mut Select) {
            if s.sel_flags & sf::HAS_TYPE_INFO != 0 {
                return;
            }
            s.sel_flags |= sf::HAS_TYPE_INFO;
            let Some(src) = s.src.as_deref() else { return };
            for it in &src.a {
                if let (Some(TabRef::Eph(t)), SrcU4::Subq(q)) = (&it.tab, &it.u4) {
                    if it.fg.is_subquery && t.lock().tab_flags & tf::EPHEMERAL != 0 {
                        subquery_column_types(self.p, t, &q.select, aff::NONE);
                    }
                }
            }
        }
    }
    walk_select(&mut W { p }, Some(s));
}

/// The context of `sqlite3SelectCheckOnClauses` (`CheckOnCtx`), as a
/// stack of FROM clauses (cursor numbers), innermost last.
struct CheckOn<'r, 'a> {
    p: &'r mut Parse<'a>,
    /// For each level: the cursors of its FROM clause, whether it has a
    /// RIGHT JOIN, and `iJoin`.
    levels: Vec<(Vec<i32>, bool, i32)>,
    b_func_arg: bool,
}

fn src_cursors(src: &SrcList) -> Vec<i32> {
    src.a.iter().map(|it| it.i_cursor).collect()
}

impl Walker for CheckOn<'_, '_> {
    /// `selectCheckOnClausesExpr`
    fn expr(&mut self, e: &mut Expr) -> Wrc {
        let lv = self.levels.len() - 1;
        // (`hasRightJoin` was worked out when the level was made.)
        if (e.has(ep::OUTER_ON) || (e.has(ep::INNER_ON) && self.levels[lv].1))
            && self.levels[lv].2 < 0
        {
            self.levels[lv].2 = e.w;
            // sqlite3WalkExprNN: the callback runs again on `e` (now with
            // `iJoin` set), then on its children.
            let r = walk_expr_nn(self, e);
            self.levels[lv].2 = -1;
            return if r { Wrc::Abort } else { Wrc::Prune };
        }
        if e.op == tk::COLUMN {
            for k in (0..self.levels.len()).rev() {
                let (cur, _, i_join) = &self.levels[k];
                if let Some(ii) = cur.iter().position(|&c| c == e.i_table) {
                    if *i_join >= 0 && cur[..ii].contains(i_join) {
                        let what = if self.b_func_arg {
                            "table-function argument"
                        } else {
                            "ON clause"
                        };
                        self.p
                            .error_msg(format!("{what} references tables to its right"));
                        return Wrc::Abort;
                    }
                    break;
                }
            }
        }
        Wrc::Continue
    }

    /// `selectCheckOnClausesSelect`
    fn select(&mut self, s: &mut Select) -> Option<Wrc> {
        let cur = s.src.as_deref().map(src_cursors).unwrap_or_default();
        if cur == self.levels.last().expect("a level").0 || cur.is_empty() {
            return Some(Wrc::Continue);
        }
        let rj = s.src.as_deref().is_some_and(|x| {
            x.a.first()
                .is_some_and(|it| it.fg.jointype & jt::LTORJ != 0)
        });
        self.levels.push((cur, rj, -1));
        walk_select(self, Some(s));
        self.levels.pop();
        s.sel_flags &= !sf::ON_TO_WHERE;
        Some(Wrc::Prune)
    }
}

/// `sqlite3SelectCheckOnClauses`: no ON clause (or table-function
/// argument) may refer to a table to the right of its join.
pub fn select_check_on_clauses(p: &mut Parse, s: &mut Select) {
    let cur = s.src.as_deref().map(src_cursors).unwrap_or_default();
    let rj = s.src.as_deref().is_some_and(|x| {
        x.a.first()
            .is_some_and(|it| it.fg.jointype & jt::LTORJ != 0)
    });
    let mut w = CheckOn {
        p,
        levels: vec![(cur, rj, -1)],
        b_func_arg: false,
    };
    walk_expr(&mut w, s.where_.as_deref_mut());
    s.sel_flags &= !sf::ON_TO_WHERE;
    w.b_func_arg = true;
    let Some(src) = s.src.as_deref_mut() else {
        return;
    };
    let n = src.a.len();
    for ii in 0..n {
        if !src.a[ii].fg.is_tab_func {
            continue;
        }
        let mut i_join = -1;
        if src.a[ii].fg.jointype & (jt::LTORJ | jt::RIGHT) != 0 {
            i_join = src.a[ii].i_cursor;
        } else {
            for jj in ii + 1..n {
                if src.a[jj].fg.jointype & jt::OUTER != 0 {
                    i_join = src.a[jj - 1].i_cursor;
                    break;
                }
            }
        }
        w.levels[0].2 = i_join;
        if i_join >= 0 {
            if let SrcU1::FuncArg(a) = &mut src.a[ii].u1 {
                walk_expr_list(&mut w, a.as_deref_mut());
            }
        }
    }
}

/// `sqlite3GenerateColumnNames`: the names and declared types of the
/// result columns of `s` (its left-most part, for a compound), unless they
/// are set already.
pub fn generate_column_names(p: &mut Parse, s: &Select) {
    if p.col_names_set {
        return;
    }
    let left = *parts_left_to_right(s).first().expect("a SELECT");
    let Some(list) = left.e_list.as_deref() else {
        return;
    };
    p.col_names_set = true;
    let flags = p.db.flags;
    let full_name = flags & crate::connection::flags::FULL_COL_NAMES != 0;
    let src_name = flags & crate::connection::flags::SHORT_COL_NAMES != 0 || full_name;
    let n = list.a.len();
    let mut names: Vec<Vec<u8>> = Vec::with_capacity(n);
    for (i, it) in list.a.iter().enumerate() {
        let e = it.expr.as_deref().expect("a result column");
        let name = if it.z_ename.is_some() && it.e_ename == ename::NAME {
            it.z_ename.clone().expect("a name")
        } else if let (true, tk::COLUMN, ExprY::Tab(t)) = (src_name, e.op, &e.y) {
            let (tname, z_col) = with_tab(p.db, t, |tab| {
                let i_col = if e.i_column < 0 {
                    i32::from(tab.i_pkey)
                } else {
                    i32::from(e.i_column)
                };
                let z = if i_col < 0 {
                    b"rowid".to_vec()
                } else {
                    tab.cols[i_col as usize].name.clone()
                };
                (tab.name.clone(), z)
            })
            .unwrap_or_default();
            if full_name {
                let mut z = tname;
                z.push(b'.');
                z.extend_from_slice(&z_col);
                z
            } else {
                z_col
            }
        } else {
            it.z_ename
                .clone()
                .unwrap_or_else(|| format!("column{}", i + 1).into_bytes())
        };
        names.push(name);
    }
    let chain: Vec<&SrcList> = left.src.as_deref().into_iter().collect();
    let types: Vec<Option<Vec<u8>>> = list
        .a
        .iter()
        .map(|it| {
            if chain.is_empty() {
                None
            } else {
                column_type_impl(p, &chain, it.expr.as_deref().expect("a result column"))
            }
        })
        .collect();
    let v = p.vdbe();
    v.set_num_cols(n as u16);
    for (i, z) in names.into_iter().enumerate() {
        v.set_col_name(i, crate::vdbe::api::colname::NAME, z);
    }
    for (i, z) in types.into_iter().enumerate() {
        if let Some(z) = z {
            v.set_col_name(i, crate::vdbe::api::colname::DECLTYPE, z);
        }
    }
}
