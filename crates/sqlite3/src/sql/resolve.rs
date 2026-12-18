//! Name resolution (`resolve.c`): column names bound to the tables of the
//! FROM clauses in scope, functions checked and aggregates marked, aliases
//! of the result set, ORDER BY and GROUP BY terms, window functions.
//!
//! C chains name contexts through pointers (`NameContext.pNext`) into the
//! SELECTs being resolved.  Here a [`Resolver`] keeps the contexts as a
//! stack, innermost last; while a SELECT's expressions are resolved, its
//! FROM clause (and, where aliases may be used, its result set) is moved
//! into its context and put back afterwards.  The DML contexts (triggers'
//! `new` and `old`, upserts' `excluded`, RETURNING) come with step 7.

use crate::util::bstr::bstr;
use crate::util::num::atof;
use crate::util::strings::{str_icmp, strnicmp};
use crate::vdbe::mem::aff;

use super::ast::*;
use super::expr::{
    expr_alloc, expr_dup, expr_int32, find_function, func, id_to_true_false, list_append,
    order_by_aggregate_error, vector_size,
};
use super::exprinfo::{
    AFF_DEFER, expr_can_be_null, expr_compare, expr_is_integer, references_src_list,
    window_compare, with_tab,
};
use super::parse::Parse;
use super::schema::{Table, colflag, tf};
use super::tk;
use super::walker::{Walker, Wrc, walk_expr, walk_expr_list, walk_expr_nn, walk_select};

/// `NC_*`: name-context flags.
pub mod ncf {
    #![allow(missing_docs)]
    pub const ALLOW_AGG: u32 = 0x00_0001;
    pub const PART_IDX: u32 = 0x00_0002;
    pub const IS_CHECK: u32 = 0x00_0004;
    pub const GEN_COL: u32 = 0x00_0008;
    pub const HAS_AGG: u32 = 0x00_0010;
    pub const IDX_EXPR: u32 = 0x00_0020;
    pub const SELF_REF: u32 = 0x00_002e;
    pub const SUBQUERY: u32 = 0x00_0040;
    pub const UE_LIST: u32 = 0x00_0080;
    pub const U_UPSERT: u32 = 0x00_0200;
    pub const U_BASE_REG: u32 = 0x00_0400;
    pub const MIN_MAX_AGG: u32 = 0x00_1000;
    pub const ALLOW_WIN: u32 = 0x00_4000;
    pub const HAS_WIN: u32 = 0x00_8000;
    pub const IS_DDL: u32 = 0x01_0000;
    pub const FROM_DDL: u32 = 0x04_0000;
    pub const NO_SELECT: u32 = 0x08_0000;
    pub const WHERE: u32 = 0x10_0000;
    pub const ORDER_AGG: u32 = 0x800_0000;
}

const AGG_FLAGS: u32 = ncf::HAS_AGG | ncf::MIN_MAX_AGG | ncf::HAS_WIN | ncf::ORDER_AGG;

/// `BMS`
const BMS: i32 = 64;

/// A name context (`NameContext`).
#[derive(Debug, Default)]
pub struct NameCtx {
    /// `pSrcList`: moved out of its SELECT while in scope.
    pub src: Option<Box<SrcList>>,
    /// `uNC.pEList` (with `NC_UEList`): moved out of its SELECT.
    pub e_list: Option<Box<ExprList>>,
    /// `ncFlags`
    pub nc_flags: u32,
    /// `nRef`
    pub n_ref: i32,
    /// `nNcErr`
    pub n_nc_err: i32,
    /// `nNestedSelect`
    pub n_nested_select: i32,
    /// `pWinSelect != 0`: window functions are linked to this context's
    /// SELECT.
    pub win_select: bool,
    /// `pWinSelect->pWinDefn`: moved out of the SELECT.
    pub win_defn: Option<Box<Window>>,
    /// `pWinSelect->pWin`: the windows linked so far (copies), first first.
    pub win_links: Vec<Window>,
    /// `SF_MultiPart` for the SELECT.
    pub multi_part: bool,
    /// The table of a self-reference ([`TabRef::Owner`]).
    pub owner: Option<Table>,
    /// `uNC.pUpsert` (with `NC_UUpsert`): the table an UPSERT inserts
    /// into and the register of its first new column (`regData`), for
    /// `excluded.*`.
    pub upsert: Option<(Box<Table>, i32)>,
    /// `uNC.iBaseReg` (with `NC_UBaseReg`): the registers of the row a
    /// RETURNING clause reads (OLD.* then NEW.*).
    pub base_reg: i32,
}

/// The resolver: the parse context and the name contexts in scope.
#[derive(Debug)]
pub struct Resolver<'r, 'a> {
    /// `pParse`
    pub p: &'r mut Parse<'a>,
    /// The name contexts, outermost first.
    pub stack: Vec<NameCtx>,
}

/// `sqlite3IsRowid`
pub fn is_rowid(z: &[u8]) -> bool {
    str_icmp(z, b"_ROWID_") == 0 || str_icmp(z, b"ROWID") == 0 || str_icmp(z, b"OID") == 0
}

/// `isValidSchemaTableName`
fn is_valid_schema_table_name(z_tab: &[u8], tab_name: &[u8], has_db: bool) -> bool {
    if strnicmp(Some(z_tab), Some(b"sqlite_"), 7) != 0 {
        return false;
    }
    let rest = &z_tab[7..];
    if tab_name.get(7..) == Some(&b"temp_master"[..]) {
        if str_icmp(rest, b"temp_schema") == 0 {
            return true;
        }
        if !has_db {
            return false;
        }
        str_icmp(rest, b"master") == 0 || str_icmp(rest, b"schema") == 0
    } else {
        str_icmp(rest, b"schema") == 0
    }
}

/// `exprProbability`
fn expr_probability(e: &Expr) -> i32 {
    if e.op != tk::FLOAT {
        return -1;
    }
    let r = atof(e.token.as_deref().unwrap_or_default()).value;
    if r > 1.0 {
        return -1;
    }
    (r * 134_217_728.0) as i32
}

/// `resolveSetExprSubtypeArg`
fn set_subtype_arg(l: Option<&mut ExprList>) {
    let Some(l) = l else { return };
    for it in &mut l.a {
        let mut e = match it.expr.as_deref_mut() {
            Some(e) => e,
            None => continue,
        };
        loop {
            e.flags |= ep::SUBT_ARG;
            if e.op == tk::SELECT {
                if let ExprX::Select(s) = &mut e.x {
                    set_subtype_arg(s.e_list.as_deref_mut());
                }
                break;
            }
            if e.op == tk::UPLUS {
                e = e.left.as_deref_mut().expect("an operand");
            } else {
                break;
            }
        }
    }
}

/// `sqlite3ExprSkipCollateAndLikely`, for changing the node.
pub fn skip_collate_and_likely_mut(e: &mut Expr) -> &mut Expr {
    if e.has(ep::UNLIKELY) && matches!(e.x, ExprX::List(_)) {
        match &mut e.x {
            ExprX::List(l) => {
                return skip_collate_and_likely_mut(
                    l.a[0].expr.as_deref_mut().expect("an argument"),
                );
            }
            _ => unreachable!(),
        }
    }
    if e.has(ep::SKIP) && !e.has(ep::UNLIKELY) && e.op == tk::COLLATE && e.left.is_some() {
        return skip_collate_and_likely_mut(e.left.as_deref_mut().expect("an operand"));
    }
    e
}

/// `sqlite3MatchEName`
pub fn match_ename(
    it: &ExprListItem,
    z_col: Option<&[u8]>,
    z_tab: Option<&[u8]>,
    z_db: Option<&[u8]>,
    b_rowid: Option<&mut bool>,
) -> bool {
    let e = it.e_ename;
    if e != ename::TAB && (e != ename::ROWID || b_rowid.is_none()) {
        return false;
    }
    let span = it.z_ename.as_deref().unwrap_or_default();
    let mut parts = span.splitn(3, |&c| c == b'.');
    let sdb = parts.next().unwrap_or_default();
    let stab = parts.next().unwrap_or_default();
    let scol = parts.next().unwrap_or_default();
    if let Some(d) = z_db {
        if str_icmp(sdb, d) != 0 {
            return false;
        }
    }
    if let Some(t) = z_tab {
        if str_icmp(stab, t) != 0 {
            return false;
        }
    }
    if let Some(c) = z_col {
        if e == ename::TAB && str_icmp(scol, c) != 0 {
            return false;
        }
        if e == ename::ROWID && !is_rowid(c) {
            return false;
        }
    }
    if e == ename::ROWID {
        if let Some(b) = b_rowid {
            *b = true;
        }
    }
    true
}

/// `sqlite3IdListIndex`
pub fn id_list_index(l: &IdList, name: &[u8]) -> Option<usize> {
    l.a.iter()
        .position(|z| z.as_deref().is_some_and(|z| str_icmp(z, name) == 0))
}

/// The USING list of a FROM item, if it has one.
fn using_of(it: &SrcItem) -> Option<&IdList> {
    match &it.u3 {
        OnOrUsing::Using(l) if it.fg.is_using => Some(l),
        _ => None,
    }
}

/// The result set of a FROM item's subquery.
fn subq_elist(it: &SrcItem) -> Option<&ExprList> {
    match &it.u4 {
        SrcU4::Subq(q) => q.select.e_list.as_deref(),
        _ => None,
    }
}

fn subq_elist_mut(it: &mut SrcItem) -> Option<&mut ExprList> {
    match &mut it.u4 {
        SrcU4::Subq(q) => q.select.e_list.as_deref_mut(),
        _ => None,
    }
}

/// `sqlite3SrcItemColumnUsed`
pub fn src_item_column_used(it: &mut SrcItem, i_col: usize) {
    if it.fg.is_nested_from {
        if let Some(l) = subq_elist_mut(it) {
            if let Some(x) = l.a.get_mut(i_col) {
                x.b_used = true;
            }
        }
    }
}

/// What lookups need of a table.
#[derive(Debug, Clone, Default)]
struct TabInfo {
    name: Vec<u8>,
    i_db: Option<usize>,
    tnum: u32,
    i_pkey: i16,
    visible_rowid: bool,
}

impl Resolver<'_, '_> {
    /// The table `t` (in context `k`) means, through `f`.
    fn with_table<R>(&self, k: usize, t: &TabRef, f: impl FnOnce(&Table) -> R) -> Option<R> {
        match t {
            TabRef::Owner => self.stack[..=k]
                .iter()
                .rev()
                .find_map(|c| c.owner.as_ref())
                .map(f),
            _ => with_tab(self.p.db, t, f),
        }
    }

    /// `sqlite3AuthRead`: may the column `e` reads be read?  If the
    /// authorizer says to ignore it, `e` becomes NULL.  (Columns of
    /// subqueries are not asked about.)
    fn auth_read(&mut self, k: usize, e: &mut Expr) {
        let ExprY::Tab(t) = &e.y else { return };
        let t = t.clone();
        let Some(i_db) = self.tab_info(k, &t).i_db else {
            return;
        };
        let i_col = e.i_column;
        let Some((z_tab, z_col)) = self.with_table(k, &t, |tb| {
            let z_col = if i_col >= 0 {
                tb.cols[i_col as usize].name.clone()
            } else if tb.i_pkey >= 0 {
                tb.cols[tb.i_pkey as usize].name.clone()
            } else {
                b"ROWID".to_vec()
            };
            (tb.name.clone(), z_col)
        }) else {
            return;
        };
        if super::auth::auth_read_col(self.p, &z_tab, &z_col, i_db) == super::auth::IGNORE {
            e.op = tk::NULL;
        }
    }

    fn tab_info(&self, k: usize, t: &TabRef) -> TabInfo {
        let i_db = match t {
            TabRef::Schema { i_db, .. } => Some(*i_db),
            TabRef::Owner => self.stack[..=k]
                .iter()
                .rev()
                .find_map(|c| c.owner.as_ref())
                .map(|t| t.i_db),
            TabRef::Eph(_) => None,
        };
        self.with_table(k, t, |tb| TabInfo {
            name: tb.name.clone(),
            i_db,
            tnum: tb.tnum,
            i_pkey: tb.i_pkey,
            visible_rowid: tb.visible_rowid(),
        })
        .unwrap_or_default()
    }

    /// `sqlite3ColumnIndex` on table `t`.
    fn column_index(&self, k: usize, t: &TabRef, z: &[u8]) -> Option<usize> {
        self.with_table(k, t, |tb| tb.column_index(z)).flatten()
    }

    /// `sqlite3ExprColUsed` of a column `i_col` of `t`.
    fn col_used(&self, k: usize, t: &TabRef, i_col: i16) -> u64 {
        let n = i32::from(i_col);
        self.with_table(k, t, |tb| {
            if tb.tab_flags & tf::HAS_GENERATED != 0
                && tb
                    .cols
                    .get(n as usize)
                    .is_some_and(|c| c.col_flags & colflag::GENERATED != 0)
            {
                if tb.cols.len() as i32 >= BMS {
                    u64::MAX
                } else {
                    (1u64 << tb.cols.len()) - 1
                }
            } else {
                1u64 << n.min(BMS - 1)
            }
        })
        .unwrap_or(0)
    }

    /// `notValidImpl`
    fn not_valid(&mut self, what: &str, e: Option<&mut Expr>) {
        let f = self.stack.last().expect("a context").nc_flags;
        let z_in = if f & ncf::IDX_EXPR != 0 {
            "index expressions"
        } else if f & ncf::IS_CHECK != 0 {
            "CHECK constraints"
        } else if f & ncf::GEN_COL != 0 {
            "generated columns"
        } else {
            "partial index WHERE clauses"
        };
        self.p.error_msg(format!("{what} prohibited in {z_in}"));
        if let Some(e) = e {
            e.op = tk::NULL;
        }
    }

    /// `sqlite3ResolveNotValid`
    fn not_valid_if(&mut self, what: &str, mask: u32, e: Option<&mut Expr>) {
        if self.stack.last().expect("a context").nc_flags & mask != 0 {
            self.not_valid(what, e);
        }
    }

    fn top(&mut self) -> &mut NameCtx {
        self.stack.last_mut().expect("a context")
    }

    /// `extendFJMatch`
    fn extend_fj_match(&self, list: &mut Option<Box<ExprList>>, k: usize, i: usize, i_column: i16) {
        let it = &self.stack[k].src.as_ref().expect("a FROM clause").a[i];
        let mut n = expr_alloc(tk::COLUMN, None, false);
        n.i_table = it.i_cursor;
        n.i_column = i_column;
        if let Some(t) = &it.tab {
            n.y = ExprY::Tab(t.clone());
        }
        n.flags |= ep::CAN_BE_NULL;
        *list = Some(list_append(list.take(), Some(n)));
    }

    /// `areDoubleQuotedStringsEnabled`, for the innermost context.
    fn dqs_enabled(&self) -> bool {
        use crate::connection::flags as f;
        let db = &*self.p.db;
        if db.init.busy != 0 {
            return true;
        }
        if self.stack.last().expect("a context").nc_flags & ncf::IS_DDL != 0 {
            if db.flags & (f::WRITE_SCHEMA | f::DEFENSIVE) == f::WRITE_SCHEMA
                && db.flags & f::DQS_DML != 0
            {
                return true;
            }
            db.flags & f::DQS_DDL != 0
        } else {
            db.flags & f::DQS_DML != 0
        }
    }

    /// `resolveAlias`: make `e` a copy of column `j` of context `k`'s
    /// result set, moved `n_subquery` levels of SELECT.
    fn resolve_alias(&mut self, k: usize, j: usize, e: &mut Expr, n_subquery: i32) {
        let orig = self.stack[k].e_list.as_ref().expect("a result set").a[j]
            .expr
            .as_deref()
            .expect("an expression");
        resolve_alias_from(self.p, orig, e, n_subquery);
    }

    /// `lookupName`
    #[allow(clippy::too_many_lines)]
    fn lookup_name(
        &mut self,
        z_db: Option<Vec<u8>>,
        z_tab: Option<Vec<u8>>,
        right_dq: bool,
        z_col: &[u8],
        e: &mut Expr,
    ) -> Wrc {
        let mut cnt = 0;
        let mut cnt_tab = 0;
        let mut n_subquery = 0;
        let mut e_new_op = tk::COLUMN;
        let mut fj: Option<Box<ExprList>> = None;
        let mut z_db = z_db;
        let mut schema_db: Option<usize> = None;
        let top = self.stack.len() - 1;
        // The matching item: context, index.
        let mut m: Option<(usize, usize)> = None;
        e.i_table = -1;
        e.vva_flags |= ep::VVA_NO_REDUCE;
        if let Some(d) = &z_db {
            if self.stack[top].nc_flags & (ncf::PART_IDX | ncf::IS_CHECK) != 0 {
                z_db = None;
            } else {
                let dbs = &self.p.db.dbs;
                schema_db = dbs.iter().position(|x| str_icmp(x.name.as_bytes(), d) == 0);
                if schema_db.is_none() && str_icmp(b"main", d) == 0 {
                    schema_db = Some(0);
                    z_db = Some(dbs[0].name.as_bytes().to_vec());
                }
            }
        }
        let mut k = top;
        loop {
            let n_src = self.stack[k].src.as_ref().map_or(0, |s| s.a.len());
            for i in 0..n_src {
                let it = &self.stack[k].src.as_ref().expect("a FROM clause").a[i];
                let Some(tref) = it.tab.clone() else { continue };
                if it.fg.is_nested_from {
                    let mut hit = false;
                    let n_e = subq_elist(it).map_or(0, |l| l.a.len());
                    let mut j = 0;
                    while j < n_e {
                        let it = &self.stack[k].src.as_ref().expect("a FROM clause").a[i];
                        let item_e = &subq_elist(it).expect("a result set").a[j];
                        let mut b_rowid = false;
                        if !match_ename(
                            item_e,
                            Some(z_col),
                            z_tab.as_deref(),
                            z_db.as_deref(),
                            Some(&mut b_rowid),
                        ) {
                            j += 1;
                            continue;
                        }
                        if !b_rowid {
                            if cnt > 0 {
                                let is_using_col =
                                    using_of(it).is_some_and(|u| id_list_index(u, z_col).is_some());
                                if !it.fg.is_using || !is_using_col || m == Some((k, i)) {
                                    fj = None;
                                } else if it.fg.jointype & jt::RIGHT == 0 {
                                    j += 1;
                                    continue;
                                } else if it.fg.jointype & jt::LEFT == 0 {
                                    cnt = 0;
                                    fj = None;
                                } else {
                                    let (mk, mi) = m.expect("a match");
                                    self.extend_fj_match(&mut fj, mk, mi, e.i_column);
                                }
                            }
                            cnt += 1;
                            hit = true;
                        } else if cnt > 0 {
                            j += 1;
                            continue;
                        }
                        cnt_tab += 1;
                        m = Some((k, i));
                        e.i_column = j as i16;
                        let it = &mut self.stack[k].src.as_mut().expect("a FROM clause").a[i];
                        let l = subq_elist_mut(it).expect("a result set");
                        l.a[j].b_used = true;
                        if l.a[j].b_using_term {
                            break;
                        }
                        j += 1;
                    }
                    if hit || z_tab.is_none() {
                        continue;
                    }
                }
                let it = &self.stack[k].src.as_ref().expect("a FROM clause").a[i];
                let ti = self.tab_info(k, &tref);
                if let Some(zt) = &z_tab {
                    if z_db.is_some() {
                        if ti.i_db != schema_db {
                            continue;
                        }
                        if schema_db.is_none() && z_db.as_deref() != Some(b"*") {
                            continue;
                        }
                    }
                    if let Some(a) = &it.z_alias {
                        if str_icmp(zt, a) != 0 {
                            continue;
                        }
                    } else if str_icmp(zt, &ti.name) != 0 {
                        if ti.tnum != 1 {
                            continue;
                        }
                        if !is_valid_schema_table_name(zt, &ti.name, z_db.is_some()) {
                            continue;
                        }
                    }
                    if self.p.in_rename_object() && it.z_alias.is_some() {
                        self.p.rename_token_remap(0, super::rename::key_ytab(e));
                    }
                }
                if let Some(j) = self.column_index(k, &tref, z_col) {
                    let mut skip = false;
                    if cnt > 0 {
                        let it = &self.stack[k].src.as_ref().expect("a FROM clause").a[i];
                        let is_using_col =
                            using_of(it).is_some_and(|u| id_list_index(u, z_col).is_some());
                        if !it.fg.is_using || !is_using_col {
                            fj = None;
                        } else if it.fg.jointype & jt::RIGHT == 0 {
                            skip = true;
                        } else if it.fg.jointype & jt::LEFT == 0 {
                            cnt = 0;
                            fj = None;
                        } else {
                            let (mk, mi) = m.expect("a match");
                            self.extend_fj_match(&mut fj, mk, mi, e.i_column);
                        }
                    }
                    if !skip {
                        cnt += 1;
                        m = Some((k, i));
                        e.i_column = if j as i16 == ti.i_pkey { -1 } else { j as i16 };
                        let it = &mut self.stack[k].src.as_mut().expect("a FROM clause").a[i];
                        if it.fg.is_nested_from {
                            src_item_column_used(it, j);
                        }
                    }
                }
                if cnt == 0 && ti.visible_rowid {
                    cnt_tab += 1;
                    m = Some((k, i));
                }
            }
            if let Some((mk, mi)) = m {
                if mk == k {
                    let it = &self.stack[k].src.as_ref().expect("a FROM clause").a[mi];
                    e.i_table = it.i_cursor;
                    if let Some(t) = &it.tab {
                        e.y = ExprY::Tab(t.clone());
                    }
                    if it.fg.jointype & (jt::LEFT | jt::LTORJ) != 0 {
                        e.flags |= ep::CAN_BE_NULL;
                    }
                }
            }
            // Triggers' new.* and old.*, and upserts' excluded.*.
            if cnt == 0 && z_db.is_none() && self.p.b_returning {
                if let Some(tt) = self.p.trigger_tab.as_deref() {
                    let ok = self.stack[k].nc_flags & ncf::U_BASE_REG != 0
                        && z_tab.as_deref().is_none_or(|zt| {
                            str_icmp(zt, &tt.name) == 0
                                || is_valid_schema_table_name(zt, &tt.name, false)
                        });
                    if ok {
                        let w = i32::from(self.p.e_trigger_op != tk::DELETE);
                        e.i_table = w;
                        cnt_tab += 1;
                        let n_col = tt.cols.len() as i32;
                        let mut i_col = match tt.column_index(z_col) {
                            Some(j) => j as i32,
                            None if is_rowid(z_col) && tt.visible_rowid() => -1,
                            None => n_col,
                        };
                        if i_col >= 0 && i_col == i32::from(tt.i_pkey) {
                            i_col = -1;
                        }
                        if i_col < n_col {
                            cnt += 1;
                            m = None;
                            e.y = ExprY::Tab(TabRef::Schema {
                                i_db: tt.i_db,
                                name: tt.name.clone(),
                            });
                            e_new_op = tk::REGISTER;
                            e.op2 = tk::COLUMN;
                            e.i_column = i_col as i16;
                            e.i_table = self.stack[k].base_reg
                                + (n_col + 1) * w
                                + i32::from(tt.column_to_storage(i_col as i16))
                                + 1;
                        }
                    }
                }
            }
            if cnt == 0 && z_db.is_none() && self.stack[k].nc_flags & ncf::U_UPSERT != 0 {
                if let (Some((ut, reg_data)), Some(t)) =
                    (self.stack[k].upsert.as_ref(), z_tab.as_deref())
                {
                    if str_icmp(b"excluded", t) == 0 {
                        cnt_tab += 1;
                        let n_col = ut.cols.len() as i32;
                        let mut i_col = match ut.column_index(z_col) {
                            Some(j) => j as i32,
                            None if is_rowid(z_col) && ut.visible_rowid() => -1,
                            None => n_col,
                        };
                        if i_col >= 0 && i_col == i32::from(ut.i_pkey) {
                            i_col = -1;
                        }
                        if i_col < n_col {
                            cnt += 1;
                            m = None;
                            if self.p.in_rename_object() {
                                e.i_column = i_col as i16;
                                e.y = ExprY::Tab(TabRef::Schema {
                                    i_db: ut.i_db,
                                    name: ut.name.clone(),
                                });
                                e_new_op = tk::COLUMN;
                            } else {
                                e.i_table =
                                    reg_data + i32::from(ut.column_to_storage(i_col as i16));
                                e_new_op = tk::REGISTER;
                            }
                        }
                    }
                }
            }
            if cnt == 0 && z_db.is_none() && !self.p.b_returning {
                if let Some(tt) = self.p.trigger_tab.as_deref() {
                    let op = self.p.e_trigger_op;
                    let which = match z_tab.as_deref() {
                        Some(t) if op != tk::DELETE && str_icmp(b"new", t) == 0 => Some(1),
                        Some(t) if op != tk::INSERT && str_icmp(b"old", t) == 0 => Some(0),
                        _ => None,
                    };
                    if let Some(w) = which {
                        e.i_table = w;
                        cnt_tab += 1;
                        let n_col = tt.cols.len() as i32;
                        let mut i_col = match tt.column_index(z_col) {
                            Some(j) => j as i32,
                            None if is_rowid(z_col) && tt.visible_rowid() => -1,
                            None => n_col,
                        };
                        if i_col >= 0 && i_col == i32::from(tt.i_pkey) {
                            i_col = -1;
                        }
                        if i_col < n_col {
                            cnt += 1;
                            m = None;
                            e.y = ExprY::Tab(TabRef::Schema {
                                i_db: tt.i_db,
                                name: tt.name.clone(),
                            });
                            e.i_column = i_col as i16;
                            e_new_op = tk::TRIGGER;
                            let bit = if i_col >= 32 {
                                0xffff_ffff
                            } else {
                                1u32 << i_col.max(0)
                            };
                            if i_col < 0 {
                                e.aff_expr = aff::INTEGER;
                            } else if w == 0 {
                                self.p.oldmask |= bit;
                            } else {
                                self.p.newmask |= bit;
                            }
                        }
                    }
                }
            }
            if cnt == 0 && cnt_tab >= 1 {
                if let Some((mk, mi)) = m {
                    let it = &self.stack[mk].src.as_ref().expect("a FROM clause").a[mi];
                    let vis = it
                        .tab
                        .as_ref()
                        .is_some_and(|t| self.tab_info(mk, t).visible_rowid);
                    if self.stack[k].nc_flags & (ncf::IDX_EXPR | ncf::GEN_COL) == 0
                        && is_rowid(z_col)
                        && (vis || it.fg.is_nested_from)
                    {
                        cnt = cnt_tab;
                        if !it.fg.is_nested_from {
                            e.i_column = -1;
                        }
                        e.aff_expr = aff::INTEGER;
                    }
                }
            }
            if cnt == 0 && self.stack[k].nc_flags & ncf::UE_LIST != 0 && z_tab.is_none() {
                let n_e = self.stack[k].e_list.as_ref().map_or(0, |l| l.a.len());
                for j in 0..n_e {
                    let it = &self.stack[k].e_list.as_ref().expect("a result set").a[j];
                    if it.e_ename == ename::NAME
                        && it
                            .z_ename
                            .as_deref()
                            .is_some_and(|z| str_icmp(z, z_col) == 0)
                    {
                        let za = it.z_ename.clone().unwrap_or_default();
                        let orig = it.expr.as_deref().expect("an expression");
                        if self.stack[k].nc_flags & ncf::ALLOW_AGG == 0 && orig.has(ep::AGG) {
                            self.p
                                .error_msg(format!("misuse of aliased aggregate {}", bstr(&za)));
                            return Wrc::Abort;
                        }
                        if orig.has(ep::WIN)
                            && (self.stack[k].nc_flags & ncf::ALLOW_WIN == 0 || k != top)
                        {
                            self.p.error_msg(format!(
                                "misuse of aliased window function {}",
                                bstr(&za)
                            ));
                            return Wrc::Abort;
                        }
                        if vector_size(orig) != 1 {
                            self.p.error_msg("row value misused");
                            return Wrc::Abort;
                        }
                        self.resolve_alias(k, j, e, n_subquery);
                        if self.p.in_rename_object() {
                            self.p.rename_token_remap(0, super::rename::key_expr(e));
                        }
                        // lookupname_end
                        for c in &mut self.stack[k..] {
                            c.n_ref += 1;
                        }
                        return Wrc::Prune;
                    }
                }
            }
            if cnt > 0 || k == 0 {
                break;
            }
            k -= 1;
            n_subquery += 1;
        }
        if cnt == 0 && z_tab.is_none() {
            if e.has(ep::DBL_QUOTED) && self.dqs_enabled() {
                e.op = tk::STRING;
                e.y = ExprY::None;
                return Wrc::Prune;
            }
            if id_to_true_false(e) {
                return Wrc::Prune;
            }
        }
        if cnt != 1 {
            if let Some(mut list) = fj.take() {
                if list.a.len() == cnt - 1 {
                    if e.has(ep::LEAF) {
                        e.flags &= !ep::LEAF;
                    } else {
                        e.left = None;
                        e.right = None;
                    }
                    let (mk, mi) = m.expect("a match");
                    let mut l2 = Some(list);
                    self.extend_fj_match(&mut l2, mk, mi, e.i_column);
                    list = l2.expect("the list");
                    e.op = tk::FUNCTION;
                    e.token = Some(b"coalesce".to_vec());
                    if self.p.db.auth_cb.is_some() {
                        for it in &mut list.a {
                            if let Some(x) = it.expr.as_deref_mut() {
                                self.auth_read(k, x);
                            }
                        }
                    }
                    e.x = ExprX::List(list);
                    e.aff_expr = AFF_DEFER;
                    for c in &mut self.stack[k..] {
                        c.n_ref += 1;
                    }
                    return Wrc::Prune;
                }
            }
            let z_err = if cnt == 0 {
                "no such column"
            } else {
                "ambiguous column name"
            };
            let col = bstr(z_col);
            let msg = if let Some(d) = &z_db {
                format!(
                    "{z_err}: {}.{}.{col}",
                    bstr(d),
                    bstr(z_tab.as_deref().unwrap_or_default())
                )
            } else if let Some(t) = &z_tab {
                format!("{z_err}: {}.{col}", bstr(t))
            } else if cnt == 0 && right_dq {
                format!("{z_err}: \"{col}\" - should this be a string literal in single-quotes?")
            } else {
                format!("{z_err}: {col}")
            };
            self.p.error_msg(msg);
            self.p.check_schema = true;
            self.stack[top].n_nc_err += 1;
            e_new_op = tk::NULL;
        }
        if !e.has(ep::TOKEN_ONLY | ep::LEAF) {
            e.left = None;
            e.right = None;
            e.flags |= ep::LEAF;
        }
        if let Some((mk, mi)) = m {
            let tref = self.stack[mk].src.as_ref().expect("a FROM clause").a[mi]
                .tab
                .clone();
            if e.i_column >= 0 {
                let used = tref.map_or(0, |t| self.col_used(mk, &t, e.i_column));
                self.stack[mk].src.as_mut().expect("a FROM clause").a[mi].col_used |= used;
            } else {
                self.stack[mk].src.as_mut().expect("a FROM clause").a[mi]
                    .fg
                    .rowid_used = true;
            }
        }
        e.op = e_new_op;
        if cnt == 1 {
            if self.p.db.auth_cb.is_some() && (e.op == tk::COLUMN || e.op == tk::TRIGGER) {
                self.auth_read(k, e);
            }
            for c in &mut self.stack[k..] {
                c.n_ref += 1;
            }
            Wrc::Prune
        } else {
            Wrc::Abort
        }
    }

    /// The `TK_FUNCTION` case of `resolveExprStep`.
    #[allow(clippy::too_many_lines)]
    fn function(&mut self, e: &mut Expr) -> Wrc {
        let n = e.list().map_or(0, |l| l.a.len());
        let name = e.token.clone().unwrap_or_default();
        let enc = self.p.db.enc as u8;
        let mut no_such_func = 0;
        let mut wrong_num_args = false;
        let mut is_agg = false;
        let saved_allow = self.top().nc_flags & (ncf::ALLOW_AGG | ncf::ALLOW_WIN);
        let has_win =
            e.has(ep::WIN_FUNC) && matches!(&e.y, ExprY::Win(w) if w.e_frm_type != tk::FILTER);
        let fname = || bstr(&name);
        let mut def = find_function(self.p.db, &name, n as i32, enc);
        match def.clone() {
            None => {
                if find_function(self.p.db, &name, -2, enc).is_none() {
                    no_such_func = 1;
                } else {
                    wrong_num_args = true;
                }
            }
            Some(d) => {
                is_agg = d.is_agg;
                if d.flags & func::UNLIKELY != 0 {
                    e.flags |= ep::UNLIKELY;
                    if n == 2 {
                        let pr = expr_probability(
                            e.list().expect("arguments").a[1]
                                .expr
                                .as_deref()
                                .expect("an argument"),
                        );
                        e.i_table = pr;
                        if pr < 0 {
                            self.p.error_msg(format!(
                                "second argument to {}() must be a constant between 0.0 and 1.0",
                                fname()
                            ));
                            self.top().n_nc_err += 1;
                        }
                    } else {
                        e.i_table = if d.name.starts_with('u') {
                            8_388_608
                        } else {
                            125_829_120
                        };
                    }
                }
                let auth = super::auth::auth_check(
                    self.p,
                    super::auth::action::FUNCTION,
                    None,
                    Some(d.name.as_bytes()),
                    None,
                );
                if auth != super::auth::OK {
                    if auth == super::auth::DENY {
                        self.p
                            .error_msg(format!("not authorized to use function: {}", fname()));
                        self.top().n_nc_err += 1;
                    }
                    e.op = tk::NULL;
                    return Wrc::Prune;
                }
                if d.flags & func::SUBTYPE != 0 || e.has(ep::SUBT_ARG) {
                    if let ExprX::List(l) = &mut e.x {
                        set_subtype_arg(Some(l));
                    }
                }
                if d.flags & (func::CONSTANT | func::SLOCHNG) != 0 {
                    e.flags |= ep::CONST_FUNC;
                }
                if d.flags & func::CONSTANT == 0 {
                    self.not_valid_if(
                        "non-deterministic functions",
                        ncf::IDX_EXPR | ncf::PART_IDX | ncf::GEN_COL,
                        None,
                    );
                } else {
                    e.op2 = (self.top().nc_flags & ncf::SELF_REF) as u8;
                }
                if d.flags & func::INTERNAL != 0
                    && self.p.nested == 0
                    && self.p.db.m_db_flags & crate::connection::DBFLAG_INTERNAL_FUNC == 0
                {
                    no_such_func = 2;
                    def = None;
                } else if d.flags & (func::DIRECT | func::UNSAFE) != 0 && !self.p.in_rename_object()
                {
                    if self.top().nc_flags & ncf::FROM_DDL != 0 {
                        e.flags |= ep::FROM_DDL;
                    }
                    expr_function_usable(self.p, e, d.flags);
                }
            }
        }
        if !self.p.in_rename_object() {
            let nc_flags = self.top().nc_flags;
            if def.as_ref().is_some_and(|d| !d.has_value) && has_win {
                self.p.error_msg(format!(
                    "{}() may not be used as a window function",
                    fname()
                ));
                self.top().n_nc_err += 1;
            } else if (is_agg && nc_flags & ncf::ALLOW_AGG == 0)
                || (is_agg && def.as_ref().is_some_and(|d| d.flags & func::WINDOW != 0) && !has_win)
                || (is_agg && has_win && nc_flags & ncf::ALLOW_WIN == 0)
            {
                let z_type = if def.as_ref().is_some_and(|d| d.flags & func::WINDOW != 0) || has_win
                {
                    "window"
                } else {
                    "aggregate"
                };
                self.p
                    .error_msg(format!("misuse of {z_type} function {}()", fname()));
                self.top().n_nc_err += 1;
                is_agg = false;
            } else if no_such_func != 0
                && (self.p.db.init.busy == 0 || (no_such_func == 2 && self.p.db.init.busy == 2))
            {
                self.p.error_msg(format!("no such function: {}", fname()));
                self.top().n_nc_err += 1;
            } else if wrong_num_args {
                self.p.error_msg(format!(
                    "wrong number of arguments to function {}()",
                    fname()
                ));
                self.top().n_nc_err += 1;
            } else if !is_agg && e.has(ep::WIN_FUNC) {
                self.p.error_msg(format!(
                    "FILTER may not be used with non-aggregate {}()",
                    fname()
                ));
                self.top().n_nc_err += 1;
            } else if !is_agg && e.left.is_some() {
                order_by_aggregate_error(self.p, e);
                self.top().n_nc_err += 1;
            }
            if is_agg {
                let clear = ncf::ALLOW_WIN | if has_win { 0 } else { ncf::ALLOW_AGG };
                self.top().nc_flags &= !clear;
            }
        } else if e.has(ep::WIN_FUNC) || e.left.is_some() {
            is_agg = true;
        }
        if let ExprX::List(l) = &mut e.x {
            walk_expr_list(self, Some(l));
        }
        if is_agg {
            if let Some(l) = e.left.as_deref_mut() {
                if let ExprX::List(ol) = &mut l.x {
                    walk_expr_list(self, Some(ol));
                }
            }
            if has_win && self.p.n_err == 0 {
                let d = def.clone();
                let ExprY::Win(win) = &mut e.y else {
                    unreachable!()
                };
                // sqlite3WindowUpdate
                if let (false, Some(d)) = (self.p.in_rename_object(), &d) {
                    let defn = self.top().win_defn.take();
                    window_update(self.p, defn.as_deref(), win, d);
                    self.top().win_defn = defn;
                }
                walk_expr_list(self, win.partition.as_deref_mut());
                walk_expr_list(self, win.order_by.as_deref_mut());
                walk_expr(self, win.filter.as_deref_mut());
                // sqlite3WindowLink
                let w = (**win).clone();
                let top = self.top();
                if top.win_select {
                    let linked = match top.win_links.first() {
                        None => true,
                        Some(h) => window_compare(h, &w, false) == 0,
                    };
                    if linked {
                        top.win_links.insert(0, w);
                    } else if super::exprinfo::expr_list_compare(
                        w.partition.as_deref(),
                        top.win_links[0].partition.as_deref(),
                        -1,
                    ) != 0
                    {
                        top.multi_part = true;
                    }
                }
                top.nc_flags |= ncf::HAS_WIN;
            } else {
                e.op = tk::AGG_FUNCTION;
                e.op2 = 0;
                if e.has(ep::WIN_FUNC) {
                    if let ExprY::Win(w) = &mut e.y {
                        walk_expr(self, w.filter.as_deref_mut());
                    }
                }
                let mut k = self.stack.len();
                let mut found = None;
                while k > 0 {
                    k -= 1;
                    if references_src_list(e, self.stack[k].src.as_deref()) != 0 {
                        found = Some(k);
                        break;
                    }
                    e.op2 = e
                        .op2
                        .wrapping_add((1 + self.stack[k].n_nested_select) as u8);
                }
                if let (Some(k), Some(d)) = (found, def) {
                    e.op2 = e.op2.wrapping_add(self.stack[k].n_nested_select as u8);
                    self.stack[k].nc_flags |= ncf::HAS_AGG
                        | ((d.flags ^ func::ANYORDER) & (func::MINMAX | func::ANYORDER));
                }
            }
            self.top().nc_flags |= saved_allow;
        }
        Wrc::Prune
    }
}

/// `resolveAlias`, from the column `orig` of a result set.
fn resolve_alias_from(p: &mut Parse, orig: &Expr, e: &mut Expr, n_subquery: i32) {
    let mut dup = expr_dup(orig);
    if n_subquery > 0 {
        incr_agg_depth(&mut dup, n_subquery as u8);
    }
    if e.op == tk::COLLATE {
        dup = add_collate_string(p, dup, e.token.as_deref().unwrap_or_default());
    }
    *e = *dup;
}

/// `incrAggFunctionDepth`
fn incr_agg_depth(e: &mut Expr, n: u8) {
    struct W(u8);
    impl Walker for W {
        fn expr(&mut self, e: &mut Expr) -> Wrc {
            if e.op == tk::AGG_FUNCTION {
                e.op2 = e.op2.wrapping_add(self.0);
            }
            Wrc::Continue
        }
        fn select(&mut self, _s: &mut Select) -> Option<Wrc> {
            Some(Wrc::Continue)
        }
    }
    walk_expr_nn(&mut W(n), e);
}

/// `sqlite3ExprAddCollateString`
pub fn add_collate_string(p: &mut Parse, e: Box<Expr>, name: &[u8]) -> Box<Expr> {
    if !name.is_empty() && p.n_err == 0 {
        let mut n = expr_alloc(tk::COLLATE, Some(name), false);
        n.flags |= ep::COLLATE | ep::SKIP;
        n.n_height = e.n_height + 1;
        n.left = Some(e);
        super::expr::check_height(p, n.n_height);
        n
    } else {
        e
    }
}

/// `sqlite3WindowUpdate`
pub fn window_update(
    p: &mut Parse,
    list: Option<&Window>,
    win: &mut Window,
    d: &super::expr::FuncMeta,
) {
    if win.z_name.is_some() && win.e_frm_type == 0 {
        let name = win.z_name.clone().expect("a name");
        let mut w = list;
        let mut found = None;
        while let Some(x) = w {
            if x.z_name.as_deref().is_some_and(|n| str_icmp(n, &name) == 0) {
                found = Some(x);
                break;
            }
            w = x.next_win.as_deref();
        }
        let Some(x) = found else {
            p.error_msg(format!("no such window: {}", bstr(&name)));
            return;
        };
        win.partition = x.partition.as_deref().map(super::expr::list_dup);
        win.order_by = x.order_by.as_deref().map(super::expr::list_dup);
        win.start = super::expr::expr_dup_flags(x.start.as_deref(), false);
        win.end = super::expr::expr_dup_flags(x.end.as_deref(), false);
        win.e_start = x.e_start;
        win.e_end = x.e_end;
        win.e_frm_type = x.e_frm_type;
        win.e_exclude = x.e_exclude;
    } else {
        super::window::window_chain(p, win, list);
    }
    if win.e_frm_type == tk::RANGE
        && (win.start.is_some() || win.end.is_some())
        && win.order_by.as_ref().is_none_or(|o| o.a.len() != 1)
    {
        p.error_msg("RANGE with offset PRECEDING/FOLLOWING requires one ORDER BY expression");
    } else if d.flags & func::WINDOW != 0 {
        if win.filter.is_some() {
            p.error_msg("FILTER clause may only be used with aggregate window functions");
        } else {
            const UP: [(&str, u8, u8, u8); 8] = [
                ("row_number", tk::ROWS, tk::UNBOUNDED, tk::CURRENT),
                ("dense_rank", tk::RANGE, tk::UNBOUNDED, tk::CURRENT),
                ("rank", tk::RANGE, tk::UNBOUNDED, tk::CURRENT),
                ("percent_rank", tk::GROUPS, tk::CURRENT, tk::UNBOUNDED),
                ("cume_dist", tk::GROUPS, tk::FOLLOWING, tk::UNBOUNDED),
                ("ntile", tk::ROWS, tk::CURRENT, tk::UNBOUNDED),
                ("lead", tk::ROWS, tk::UNBOUNDED, tk::UNBOUNDED),
                ("lag", tk::ROWS, tk::UNBOUNDED, tk::CURRENT),
            ];
            if let Some(u) = UP.iter().find(|u| u.0 == d.name) {
                win.start = None;
                win.end = None;
                win.e_frm_type = u.1;
                win.e_start = u.2;
                win.e_end = u.3;
                win.e_exclude = 0;
                if win.e_start == tk::FOLLOWING {
                    win.start = Some(expr_int32(1));
                }
            }
        }
    }
    win.w_func = Some((d.name.as_bytes().to_vec(), d.n_arg, d.flags));
}

impl Walker for Resolver<'_, '_> {
    /// (C's walkers that know their parse walk window definitions in a
    /// rename.)
    fn walks_win_defn(&self) -> bool {
        self.p.in_rename_object()
    }

    /// `resolveExprStep`
    fn expr(&mut self, e: &mut Expr) -> Wrc {
        match e.op {
            tk::ROW => {
                let it = &self.top().src.as_ref().expect("a FROM clause").a[0];
                e.op = tk::COLUMN;
                if let Some(t) = &it.tab {
                    e.y = ExprY::Tab(t.clone());
                }
                e.i_table = it.i_cursor;
                e.i_column -= 1;
                e.aff_expr = aff::INTEGER;
            }
            tk::NOTNULL | tk::ISNULL => {
                let an_ref: Vec<i32> = self.stack.iter().rev().take(8).map(|c| c.n_ref).collect();
                if let Some(l) = e.left.as_deref_mut() {
                    walk_expr_nn(self, l);
                }
                if self.p.in_rename_object() {
                    return Wrc::Prune;
                }
                if e.left
                    .as_deref()
                    .is_none_or(|l| expr_can_be_null(self.p.db, l))
                {
                    return Wrc::Prune;
                }
                if self.stack.iter().any(|c| c.nc_flags & ncf::WHERE == 0) {
                    return Wrc::Prune;
                }
                e.i_value = i32::from(e.op == tk::NOTNULL);
                e.flags |= ep::INT_VALUE;
                e.op = tk::INTEGER;
                for (c, n) in self.stack.iter_mut().rev().zip(an_ref) {
                    c.n_ref = n;
                }
                e.left = None;
                return Wrc::Prune;
            }
            tk::ID | tk::DOT => {
                let mut rename_keys = None;
                let (z_db, z_tab, col, dq);
                if e.op == tk::ID {
                    z_db = None;
                    z_tab = None;
                    col = e.token.clone().unwrap_or_default();
                    dq = e.has(ep::DBL_QUOTED);
                } else {
                    self.not_valid_if("the \".\" operator", ncf::IDX_EXPR | ncf::GEN_COL, None);
                    let left = e.left.as_deref().expect("a table name");
                    let right = e.right.as_deref().expect("a column name");
                    use super::rename::key_expr;
                    if right.op == tk::ID {
                        z_db = None;
                        z_tab = left.token.clone();
                        col = right.token.clone().unwrap_or_default();
                        dq = right.has(ep::DBL_QUOTED);
                        rename_keys = Some((key_expr(right), key_expr(left)));
                    } else {
                        z_db = left.token.clone();
                        let l2 = right.left.as_deref();
                        z_tab = l2.and_then(|x| x.token.clone());
                        let r = right.right.as_deref().expect("a column name");
                        col = r.token.clone().unwrap_or_default();
                        dq = r.has(ep::DBL_QUOTED);
                        rename_keys = l2.map(|l2| (key_expr(r), key_expr(l2)));
                    }
                }
                if self.p.in_rename_object() {
                    if let Some((kr, kl)) = rename_keys {
                        self.p.rename_token_remap(super::rename::key_expr(e), kr);
                        self.p.rename_token_remap(super::rename::key_ytab(e), kl);
                    }
                }
                return self.lookup_name(z_db, z_tab, dq, &col, e);
            }
            tk::FUNCTION => return self.function(e),
            tk::EXISTS | tk::SELECT | tk::IN => {
                if matches!(e.x, ExprX::Select(_)) {
                    let n_ref = self.top().n_ref;
                    if e.op == tk::EXISTS {
                        self.p.b_has_exists = true;
                    }
                    if self.top().nc_flags & ncf::SELF_REF != 0 {
                        self.not_valid("subqueries", None);
                    } else if let ExprX::Select(s) = &mut e.x {
                        walk_select(self, Some(s));
                    }
                    if n_ref != self.top().n_ref {
                        e.flags |= ep::VAR_SELECT;
                        if let ExprX::Select(s) = &mut e.x {
                            s.sel_flags |= sf::CORRELATED;
                        }
                    }
                    self.top().nc_flags |= ncf::SUBQUERY;
                }
            }
            tk::VARIABLE => {
                self.not_valid_if(
                    "parameters",
                    ncf::IS_CHECK | ncf::PART_IDX | ncf::IDX_EXPR | ncf::GEN_COL,
                    Some(e),
                );
            }
            tk::IS
            | tk::ISNOT
            | tk::BETWEEN
            | tk::EQ
            | tk::NE
            | tk::LT
            | tk::LE
            | tk::GT
            | tk::GE => {
                if matches!(e.op, tk::IS | tk::ISNOT) {
                    if let Some(r) = e.right.as_deref_mut() {
                        let r = skip_collate_and_likely_mut(r);
                        if r.op == tk::ID || r.op == tk::TRUEFALSE {
                            if self.expr(r) == Wrc::Abort {
                                return Wrc::Abort;
                            }
                            if r.op == tk::TRUEFALSE {
                                e.op2 = e.op;
                                e.op = tk::TRUTH;
                                return Wrc::Continue;
                            }
                        }
                    }
                }
                let n_left = vector_size(e.left.as_deref().expect("an operand"));
                let n_right = if e.op == tk::BETWEEN {
                    let l = e.list().expect("BETWEEN's operands");
                    let a = vector_size(l.a[0].expr.as_deref().expect("an operand"));
                    if a == n_left {
                        vector_size(l.a[1].expr.as_deref().expect("an operand"))
                    } else {
                        a
                    }
                } else {
                    vector_size(e.right.as_deref().expect("an operand"))
                };
                if n_left != n_right {
                    self.p.error_msg("row value misused");
                }
            }
            _ => {}
        }
        if self.p.n_err > 0 {
            Wrc::Abort
        } else {
            Wrc::Continue
        }
    }

    /// `resolveSelectStep` (unless the context says `NC_NoSelect`).
    fn select(&mut self, s: &mut Select) -> Option<Wrc> {
        if self
            .stack
            .last()
            .is_some_and(|c| c.nc_flags & ncf::NO_SELECT != 0)
        {
            return None;
        }
        Some(self.resolve_select_step(s))
    }
}

impl Resolver<'_, '_> {
    /// `sqlite3ResolveExprNames`: true on error.
    pub fn resolve_expr_names(&mut self, e: Option<&mut Expr>) -> bool {
        let Some(e) = e else { return false };
        let saved = self.top().nc_flags & AGG_FLAGS;
        self.top().nc_flags &= !AGG_FLAGS;
        self.p.n_height += e.n_height;
        if !super::expr::check_height(self.p, self.p.n_height) {
            return true;
        }
        walk_expr_nn(self, e);
        self.p.n_height -= e.n_height;
        let f = self.top().nc_flags;
        e.flags |= f & (ncf::HAS_AGG | ncf::HAS_WIN);
        self.top().nc_flags |= saved;
        self.top().n_nc_err > 0 || self.p.n_err > 0
    }

    /// `sqlite3ResolveExprListNames`: true on error.
    pub fn resolve_expr_list_names(&mut self, l: Option<&mut ExprList>) -> bool {
        let Some(l) = l else { return false };
        let mut saved = self.top().nc_flags & AGG_FLAGS;
        self.top().nc_flags &= !AGG_FLAGS;
        for it in &mut l.a {
            let Some(e) = it.expr.as_deref_mut() else {
                continue;
            };
            self.p.n_height += e.n_height;
            if !super::expr::check_height(self.p, self.p.n_height) {
                return true;
            }
            walk_expr_nn(self, e);
            self.p.n_height -= e.n_height;
            let f = self.top().nc_flags;
            if f & AGG_FLAGS != 0 {
                e.flags |= f & (ncf::HAS_AGG | ncf::HAS_WIN);
                saved |= f & AGG_FLAGS;
                self.top().nc_flags &= !AGG_FLAGS;
            }
            if self.p.n_err > 0 {
                return true;
            }
        }
        self.top().nc_flags |= saved;
        false
    }

    /// `resolveAsName`
    fn resolve_as_name(l: &ExprList, e: &Expr) -> usize {
        if e.op == tk::ID {
            let z = e.token.as_deref().unwrap_or_default();
            for (i, it) in l.a.iter().enumerate() {
                if it.e_ename == ename::NAME
                    && it.z_ename.as_deref().is_some_and(|n| str_icmp(n, z) == 0)
                {
                    return i + 1;
                }
            }
        }
        0
    }

    /// `resolveOrderGroupBy`: `ob` belongs to the SELECT whose context is
    /// on top (its result set there).  True on error.
    fn resolve_order_group_by(&mut self, ob: &mut ExprList, z_type: &str) -> bool {
        let n_result = self.top().e_list.as_ref().map_or(0, |l| l.a.len());
        for i in 0..ob.a.len() {
            let e2 = super::expr::skip_collate_and_likely(ob.a[i].expr.as_deref().expect("a term"));
            if !z_type.starts_with('G') {
                let c =
                    Self::resolve_as_name(self.top().e_list.as_ref().expect("a result set"), e2);
                if c > 0 {
                    ob.a[i].i_order_by_col = c as u16;
                    continue;
                }
            }
            if let Some(c) = expr_is_integer(e2) {
                if !(1..=0xffff).contains(&c) {
                    out_of_range_error(self.p, z_type, i + 1, n_result);
                    return true;
                }
                ob.a[i].i_order_by_col = c as u16;
                continue;
            }
            ob.a[i].i_order_by_col = 0;
            if self.resolve_expr_names(ob.a[i].expr.as_deref_mut()) {
                return true;
            }
            let e = ob.a[i].expr.as_deref().expect("a term");
            let mut hits = Vec::new();
            for (j, r) in self
                .top()
                .e_list
                .as_ref()
                .expect("a result set")
                .a
                .iter()
                .enumerate()
            {
                if expr_compare(Some(e), r.expr.as_deref(), -1) == 0 {
                    hits.push(j);
                }
            }
            for j in hits {
                // windowRemoveExprFromSelect
                let mut ids = Vec::new();
                collect_win_ids(ob.a[i].expr.as_deref(), &mut ids);
                self.top().win_links.retain(|w| !ids.contains(&w.id));
                ob.a[i].i_order_by_col = (j + 1) as u16;
            }
        }
        let el = self.top().e_list.take();
        let r = resolve_order_group_by_alias(self.p, el.as_deref(), Some(ob), z_type);
        self.top().e_list = el;
        r
    }

    /// `resolveSelectStep`
    #[allow(clippy::too_many_lines)]
    fn resolve_select_step(&mut self, s: &mut Select) -> Wrc {
        if s.sel_flags & sf::RESOLVED != 0 {
            return Wrc::Prune;
        }
        if s.sel_flags & sf::EXPANDED == 0 {
            super::select_prep::select_prep(self.p, s, &mut self.stack);
            return if self.p.n_err > 0 {
                Wrc::Abort
            } else {
                Wrc::Prune
            };
        }
        let is_compound = s.prior.is_some();
        // C goes from the right-most part (`p`) along `pPrior`; the number
        // of terms is checked against the part to the right (`pNext`).
        let n = compound_len(s);
        let mut next_n: Option<(usize, u32, u8)> = None;
        for (n_compound, idx) in (0..n).rev().enumerate() {
            let x = compound_part(s, idx);
            if self.resolve_one(x, is_compound, n_compound as i32) {
                return Wrc::Abort;
            }
            let n_e = x.e_list.as_ref().map_or(0, |l| l.a.len());
            if let Some((nn, flags, op)) = next_n {
                if n_e != nn {
                    wrong_num_terms_error(self.p, flags, op);
                    return Wrc::Abort;
                }
            }
            next_n = Some((n_e, x.sel_flags, x.op));
            if x.sel_flags & sf::ON_TO_WHERE != 0 {
                super::select_prep::select_check_on_clauses(self.p, x);
                if self.p.n_err > 0 {
                    return Wrc::Abort;
                }
            }
        }
        if is_compound && resolve_compound_order_by(self.p, s) {
            return Wrc::Abort;
        }
        Wrc::Prune
    }

    /// The body of `resolveSelectStep`'s loop for one part of a compound.
    /// True on error.
    #[allow(clippy::too_many_lines)]
    fn resolve_one(&mut self, p: &mut Select, is_compound: bool, n_compound: i32) -> bool {
        p.sel_flags |= sf::RESOLVED;
        // The LIMIT, in a context of its own (with no outer contexts).
        let outer = std::mem::replace(
            &mut self.stack,
            vec![NameCtx {
                win_select: true,
                ..Default::default()
            }],
        );
        let err = self.resolve_expr_names(p.limit.as_deref_mut());
        let c = std::mem::replace(&mut self.stack, outer)
            .pop()
            .expect("the context");
        p.win.extend(c.win_links.iter().map(|w| w.id));
        if err {
            return true;
        }
        if p.sel_flags & sf::CONVERTED != 0 {
            let ob = p.order_by.take();
            if let Some(SrcU4::Subq(q)) = p.src.as_mut().map(|s| &mut s.a[0].u4) {
                q.select.order_by = ob;
            }
        }
        if let Some(o) = self.stack.last_mut() {
            o.n_nested_select += 1;
        }
        let n_src = p.src.as_ref().map_or(0, |s| s.a.len());
        for i in 0..n_src {
            let it = &mut p.src.as_mut().expect("a FROM clause").a[i];
            if it.fg.is_subquery {
                if let SrcU4::Subq(q) = &mut it.u4 {
                    if q.select.sel_flags & sf::RESOLVED == 0 {
                        let n_ref = self.stack.last().map_or(0, |c| c.n_ref);
                        let saved_context = self.p.auth_context.clone();
                        if let Some(n) = &it.z_name {
                            self.p.auth_context = Some(n.clone());
                        }
                        let mut stack = std::mem::take(&mut self.stack);
                        resolve_select_names(self.p, &mut q.select, &mut stack);
                        self.stack = stack;
                        self.p.auth_context = saved_context;
                        if self.p.n_err > 0 {
                            return true;
                        }
                        if let Some(o) = self.stack.last() {
                            it.fg.is_correlated = o.n_ref > n_ref;
                        }
                    }
                }
            }
        }
        if let Some(o) = self.stack.last_mut() {
            if o.n_nested_select > 0 {
                o.n_nested_select -= 1;
            }
        }
        // sNC
        self.stack.push(NameCtx {
            src: p.src.take(),
            nc_flags: ncf::ALLOW_AGG | ncf::ALLOW_WIN,
            win_select: true,
            win_defn: p.win_defn.take(),
            ..Default::default()
        });
        let r = self.resolve_one_body(p, is_compound, n_compound);
        let c = self.stack.pop().expect("the context");
        p.src = c.src;
        p.win_defn = c.win_defn;
        if let Some(l) = c.e_list {
            p.e_list = Some(l);
        }
        // pWin: the windows linked, first first.
        let mut ids: Vec<u32> = c.win_links.iter().map(|w| w.id).collect();
        ids.extend(std::mem::take(&mut p.win));
        p.win = ids;
        if c.multi_part {
            p.sel_flags |= sf::MULTI_PART;
        }
        r
    }

    fn resolve_one_body(&mut self, p: &mut Select, is_compound: bool, n_compound: i32) -> bool {
        if self.resolve_expr_list_names(p.e_list.as_deref_mut()) {
            return true;
        }
        self.top().nc_flags &= !ncf::ALLOW_WIN;
        let has_group_by = p.group_by.is_some();
        if has_group_by || self.top().nc_flags & ncf::HAS_AGG != 0 {
            p.sel_flags |=
                sf::AGGREGATE | (self.top().nc_flags & (ncf::MIN_MAX_AGG | ncf::ORDER_AGG));
        } else {
            self.top().nc_flags &= !ncf::ALLOW_AGG;
        }
        self.top().e_list = p.e_list.take();
        self.top().nc_flags |= ncf::UE_LIST;
        if p.having.is_some() {
            if p.sel_flags & sf::AGGREGATE == 0 {
                self.p.error_msg("HAVING clause on a non-aggregate query");
                return true;
            }
            if self.resolve_expr_names(p.having.as_deref_mut()) {
                return true;
            }
        }
        self.top().nc_flags |= ncf::WHERE;
        if self.resolve_expr_names(p.where_.as_deref_mut()) {
            return true;
        }
        self.top().nc_flags &= !ncf::WHERE;
        let n_src = self.top().src.as_ref().map_or(0, |s| s.a.len());
        for i in 0..n_src {
            let it = &mut self.top().src.as_mut().expect("a FROM clause").a[i];
            if it.fg.is_tab_func {
                let mut args = match &mut it.u1 {
                    SrcU1::FuncArg(a) => a.take(),
                    _ => None,
                };
                let r = self.resolve_expr_list_names(args.as_deref_mut());
                let it = &mut self.top().src.as_mut().expect("a FROM clause").a[i];
                it.u1 = SrcU1::FuncArg(args);
                if r {
                    return true;
                }
            }
        }
        if self.p.in_rename_object() {
            let mut defn = self.top().win_defn.take();
            let mut failed = false;
            let mut w = defn.as_deref_mut();
            while let Some(x) = w {
                if self.resolve_expr_list_names(x.order_by.as_deref_mut())
                    || self.resolve_expr_list_names(x.partition.as_deref_mut())
                {
                    failed = true;
                    break;
                }
                w = x.next_win.as_deref_mut();
            }
            self.top().win_defn = defn;
            if failed {
                return true;
            }
        }
        self.top().nc_flags |= ncf::ALLOW_AGG | ncf::ALLOW_WIN;
        if p.sel_flags & sf::CONVERTED != 0 {
            let src = self.top().src.as_mut();
            if let Some(SrcU4::Subq(q)) = src.map(|s| &mut s.a[0].u4) {
                p.order_by = q.select.order_by.take();
            }
        }
        if p.order_by.is_some() && i32::from(is_compound) <= n_compound {
            let mut ob = p.order_by.take().expect("an ORDER BY");
            let r = self.resolve_order_group_by(&mut ob, "ORDER");
            p.order_by = Some(ob);
            if r {
                return true;
            }
        }
        self.top().nc_flags &= !ncf::ALLOW_WIN;
        if let Some(mut gb) = p.group_by.take() {
            let r = self.resolve_order_group_by(&mut gb, "GROUP");
            let agg =
                gb.a.iter()
                    .any(|it| it.expr.as_deref().is_some_and(|e| e.has(ep::AGG)));
            p.group_by = Some(gb);
            if r {
                return true;
            }
            if agg {
                self.p
                    .error_msg("aggregate functions are not allowed in the GROUP BY clause");
                return true;
            }
        }
        false
    }
}

/// The identities of the windows of the window functions in `e`.
fn collect_win_ids(e: Option<&Expr>, out: &mut Vec<u32>) {
    let Some(e) = e else { return };
    if e.has(ep::WIN_FUNC) {
        if let ExprY::Win(w) = &e.y {
            out.push(w.id);
        }
    }
    if e.has(ep::TOKEN_ONLY | ep::LEAF) {
        return;
    }
    collect_win_ids(e.left.as_deref(), out);
    collect_win_ids(e.right.as_deref(), out);
    if let ExprX::List(l) = &e.x {
        for it in &l.a {
            collect_win_ids(it.expr.as_deref(), out);
        }
    }
}

/// `resolveOutOfRangeError`
fn out_of_range_error(p: &mut Parse, z_type: &str, i: usize, mx: usize) {
    p.error_msg(format!(
        "{} {z_type} BY term out of range - should be between 1 and {mx}",
        ordinal(i)
    ));
}

/// `%r`: 1st, 2nd, 3rd, 4th, ...
pub fn ordinal(i: usize) -> String {
    let suffix = match (i % 100, i % 10) {
        (11..=13, _) => "th",
        (_, 1) => "st",
        (_, 2) => "nd",
        (_, 3) => "rd",
        _ => "th",
    };
    format!("{i}{suffix}")
}

/// `sqlite3SelectWrongNumTermsError` for the part with `flags` and `op`.
pub(crate) fn wrong_num_terms_error(p: &mut Parse, flags: u32, op: u8) {
    if flags & sf::VALUES != 0 {
        p.error_msg("all VALUES must have the same number of terms");
    } else {
        p.error_msg(format!(
            "SELECTs to the left and right of {} do not have the same number of result columns",
            super::select::select_op_name(op)
        ));
    }
}

/// `sqlite3ResolveOrderGroupBy`: terms that name a result column become a
/// copy of it.  True on error.
pub fn resolve_order_group_by_alias(
    p: &mut Parse,
    e_list: Option<&ExprList>,
    ob: Option<&mut ExprList>,
    z_type: &str,
) -> bool {
    let Some(ob) = ob else { return false };
    if p.in_rename_object() {
        return false;
    }
    if ob.a.len() as i64 > i64::from(p.limit(crate::connection::limit::COLUMN)) {
        p.error_msg(format!("too many terms in {z_type} BY clause"));
        return true;
    }
    let el = e_list.expect("a result set");
    for i in 0..ob.a.len() {
        let c = usize::from(ob.a[i].i_order_by_col);
        if c > 0 {
            if c > el.a.len() {
                out_of_range_error(p, z_type, i + 1, el.a.len());
                return true;
            }
            let orig = el.a[c - 1].expr.as_deref().expect("an expression");
            let e = ob.a[i].expr.as_deref_mut().expect("a term");
            resolve_alias_from(p, orig, e, 0);
        }
    }
    false
}

/// `resolveOrderByTermToExprList`
fn order_by_term_to_expr_list(p: &mut Parse, s: &mut Select, e: &mut Expr) -> usize {
    let mut r = Resolver {
        p,
        stack: vec![NameCtx {
            src: s.src.take(),
            e_list: s.e_list.take(),
            nc_flags: ncf::ALLOW_AGG | ncf::UE_LIST | ncf::NO_SELECT,
            ..Default::default()
        }],
    };
    let saved = r.p.suppress_err;
    r.p.suppress_err = true;
    let rc = r.resolve_expr_names(Some(e));
    r.p.suppress_err = saved;
    let c = r.stack.pop().expect("the context");
    s.src = c.src;
    s.e_list = c.e_list;
    if rc {
        return 0;
    }
    for (i, it) in s
        .e_list
        .as_ref()
        .expect("a result set")
        .a
        .iter()
        .enumerate()
    {
        if expr_compare(it.expr.as_deref(), Some(e), -1) < 2 {
            return i + 1;
        }
    }
    0
}

/// `resolveCompoundOrderBy`: the ORDER BY of the compound whose right-most
/// SELECT is `s`.  True on error.
fn resolve_compound_order_by(p: &mut Parse, s: &mut Select) -> bool {
    let Some(mut ob) = s.order_by.take() else {
        return false;
    };
    let r = compound_order_by(p, s, &mut ob);
    s.order_by = Some(ob);
    r
}

fn compound_order_by(p: &mut Parse, s: &mut Select, ob: &mut ExprList) -> bool {
    if ob.a.len() as i64 > i64::from(p.limit(crate::connection::limit::COLUMN)) {
        p.error_msg("too many terms in ORDER BY clause");
        return true;
    }
    for it in &mut ob.a {
        it.done = false;
    }
    let mut more = true;
    let n_parts = compound_len(s);
    let mut part = 0;
    while part < n_parts && more {
        more = false;
        let sel = compound_part(s, part);
        let n_e = sel.e_list.as_ref().map_or(0, |l| l.a.len());
        for i in 0..ob.a.len() {
            if ob.a[i].done {
                continue;
            }
            let e = super::expr::skip_collate_and_likely(ob.a[i].expr.as_deref().expect("a term"));
            let mut i_col: usize;
            if let Some(c) = expr_is_integer(e) {
                if c <= 0 || c as usize > n_e {
                    out_of_range_error(p, "ORDER", i + 1, n_e);
                    return true;
                }
                i_col = c as usize;
            } else {
                i_col = Resolver::resolve_as_name(sel.e_list.as_ref().expect("a result set"), e);
                if i_col == 0 {
                    let mut dup = expr_dup(e);
                    i_col = order_by_term_to_expr_list(p, sel, &mut dup);
                    if p.in_rename_object() && i_col > 0 {
                        // (So that ALTER TABLE can edit the column names
                        // in the term itself.)
                        let em = super::expr::skip_collate_and_likely_mut(
                            ob.a[i].expr.as_deref_mut().expect("a term"),
                        );
                        order_by_term_to_expr_list(p, sel, em);
                    }
                }
            }
            if i_col > 0 && p.in_rename_object() {
                let it = &mut ob.a[i];
                it.i_order_by_col = i_col as u16;
                it.done = true;
            } else if i_col > 0 {
                let mut n = expr_int32(i_col as i32);
                let it = &mut ob.a[i];
                let top = it.expr.as_deref_mut().expect("a term");
                if !top.has(ep::SKIP | ep::UNLIKELY) {
                    n.n_height = 1;
                    it.expr = Some(n);
                } else {
                    // The term under its COLLATEs.
                    let mut parent = top;
                    while parent.left.as_deref().is_some_and(|l| l.op == tk::COLLATE) {
                        parent = parent.left.as_deref_mut().expect("a COLLATE");
                    }
                    parent.left = Some(n);
                }
                it.i_order_by_col = i_col as u16;
                it.done = true;
            } else {
                more = true;
            }
        }
        part += 1;
    }
    for (i, it) in ob.a.iter().enumerate() {
        if !it.done {
            p.error_msg(format!(
                "{} ORDER BY term does not match any column in the result set",
                ordinal(i + 1)
            ));
            return true;
        }
    }
    false
}

/// The number of SELECTs in the compound whose right-most is `s`.
pub fn compound_len(s: &Select) -> usize {
    let mut n = 1;
    let mut cur = s.prior.as_deref();
    while let Some(x) = cur {
        n += 1;
        cur = x.prior.as_deref();
    }
    n
}

/// Part `i` of the compound whose right-most is `s`, counting from the
/// left-most (0).
pub fn compound_part(s: &mut Select, i: usize) -> &mut Select {
    let n = compound_len(s);
    let mut cur = s;
    for _ in 0..(n - 1 - i) {
        cur = cur.prior.as_deref_mut().expect("a prior");
    }
    cur
}

/// `sqlite3ResolveSelectNames`: resolve `s` within the outer contexts
/// `outer`.
pub fn resolve_select_names(p: &mut Parse, s: &mut Select, outer: &mut Vec<NameCtx>) {
    let mut r = Resolver {
        p,
        stack: std::mem::take(outer),
    };
    walk_select(&mut r, Some(s));
    *outer = r.stack;
}

/// `sqlite3ResolveExprNames` with a context of its own (`nc_flags`, the FROM
/// clause `src`), for callers outside SELECTs.  True on error.
pub fn resolve_expr_in(
    p: &mut Parse,
    src: Option<Box<SrcList>>,
    nc_flags: u32,
    e: Option<&mut Expr>,
) -> (bool, Option<Box<SrcList>>) {
    let mut r = Resolver {
        p,
        stack: vec![NameCtx {
            src,
            nc_flags,
            ..Default::default()
        }],
    };
    let rc = r.resolve_expr_names(e);
    let c = r.stack.pop().expect("the context");
    (rc, c.src)
}

/// `sqlite3ResolveSelfReference`: resolve the names in `e` and `l`, which
/// belong to `tab` (a CHECK constraint, generated column, index
/// expression or partial-index WHERE: `type_` says which).  True on error.
pub fn resolve_self_reference(
    p: &mut Parse,
    tab: Option<&Table>,
    mut type_: u32,
    e: Option<&mut Expr>,
    l: Option<&mut ExprList>,
) -> bool {
    let mut src = None;
    if let Some(t) = tab {
        src = Some(Box::new(SrcList {
            a: vec![SrcItem {
                z_name: Some(t.name.clone()),
                tab: Some(TabRef::Owner),
                i_cursor: -1,
                ..Default::default()
            }],
            n_alloc: 1,
        }));
        if t.i_db != 1 {
            type_ |= ncf::FROM_DDL;
        }
    }
    let mut r = Resolver {
        p,
        stack: vec![NameCtx {
            src,
            nc_flags: type_ | ncf::IS_DDL,
            owner: tab.cloned(),
            ..Default::default()
        }],
    };
    if r.resolve_expr_names(e) {
        return true;
    }
    if l.is_some() {
        return r.resolve_expr_list_names(l);
    }
    false
}

/// `sqlite3CreateColumnExpr`: a reference to column `i_col` of item `i` of
/// `src`.
pub fn create_column_expr(
    db: &crate::connection::Connection,
    src: &mut SrcList,
    i: usize,
    i_col: usize,
) -> Box<Expr> {
    let mut e = expr_alloc(tk::COLUMN, None, false);
    let it = &mut src.a[i];
    let tref = it.tab.clone().expect("a table");
    e.y = ExprY::Tab(tref.clone());
    e.i_table = it.i_cursor;
    let info = with_tab(db, &tref, |t| {
        (
            t.i_pkey,
            t.tab_flags & tf::HAS_GENERATED != 0
                && t.cols
                    .get(i_col)
                    .is_some_and(|c| c.col_flags & colflag::GENERATED != 0),
            t.cols.len(),
        )
    });
    let (i_pkey, generated, n_col) = info.unwrap_or((-1, false, 0));
    if i_pkey == i_col as i16 {
        e.i_column = -1;
    } else {
        e.i_column = i_col as i16;
        if generated {
            it.col_used = if n_col >= 64 {
                u64::MAX
            } else {
                (1u64 << n_col) - 1
            };
        } else {
            it.col_used |= 1u64 << i_col.min(63);
        }
    }
    e
}

/// `sqlite3ExprFunctionUsable`: an error if function call `e` (of a
/// function with `flags`) comes from the schema and may not be used there.
pub fn expr_function_usable(p: &mut Parse, e: &Expr, flags: u32) {
    if (e.has(ep::FROM_DDL) || p.prep_flags & crate::vdbe::api::prep::FROM_DDL != 0)
        && (flags & func::DIRECT != 0 || p.db.flags & crate::connection::flags::TRUSTED_SCHEMA == 0)
    {
        let name = e.token.as_deref().unwrap_or_default().to_vec();
        p.error_msg(format!(
            "unsafe use of {}()",
            crate::util::bstr::bstr(&name)
        ));
    }
}
