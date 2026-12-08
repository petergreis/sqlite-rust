//! Name resolution (`resolve.c`), so far for expressions that refer to
//! the table that holds them: CHECK constraints, generated columns, the
//! expressions and WHERE clause of an index (`sqlite3ResolveSelfReference`).
//! The rest of `resolve.c` (SELECTs, outer contexts, aliases, triggers,
//! upserts, aggregates) comes with step 4.

use crate::util::num::atof;
use crate::util::strings::{str_icmp, strnicmp};
use crate::vdbe::mem::aff;

use super::ast::*;
use super::expr::{find_function, func, id_to_true_false, order_by_aggregate_error, vector_size};
use super::parse::Parse;
use super::schema::Table;
use super::tk;
use super::walker::{walk_expr_list, walk_expr_nn, Walker, Wrc};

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
    pub const MIN_MAX_AGG: u32 = 0x00_1000;
    pub const ALLOW_WIN: u32 = 0x00_4000;
    pub const HAS_WIN: u32 = 0x00_8000;
    pub const IS_DDL: u32 = 0x01_0000;
    pub const FROM_DDL: u32 = 0x04_0000;
    pub const WHERE: u32 = 0x10_0000;
    pub const ORDER_AGG: u32 = 0x800_0000;
}

/// A name context (`NameContext`) whose FROM clause is one table (C's
/// fake `SrcList` of `sqlite3ResolveSelfReference`, cursor -1).
#[derive(Debug)]
pub struct SelfRefNc<'t, 'p, 'a> {
    /// `pParse`
    pub p: &'p mut Parse<'a>,
    /// The table.
    pub tab: Option<&'t Table>,
    /// `ncFlags`
    pub nc_flags: u32,
    /// `nRef`
    pub n_ref: i32,
    /// `nNcErr`
    pub n_nc_err: i32,
}

/// `sqlite3IsRowid`
pub fn is_rowid(z: &[u8]) -> bool {
    str_icmp(z, b"_ROWID_") == 0 || str_icmp(z, b"ROWID") == 0 || str_icmp(z, b"OID") == 0
}

/// `isValidSchemaTableName`
fn is_valid_schema_table_name(z_tab: &[u8], tab: &Table, has_db: bool) -> bool {
    if strnicmp(Some(z_tab), Some(b"sqlite_"), 7) != 0 {
        return false;
    }
    let rest = &z_tab[7..];
    if tab.name.get(7..) == Some(&b"temp_master"[..]) {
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
fn skip_collate_and_likely_mut(e: &mut Expr) -> &mut Expr {
    if e.has(ep::UNLIKELY) && matches!(e.x, ExprX::List(_)) {
        match &mut e.x {
            ExprX::List(l) => {
                return skip_collate_and_likely_mut(
                    l.a[0].expr.as_deref_mut().expect("an argument"),
                )
            }
            _ => unreachable!(),
        }
    }
    if e.has(ep::SKIP) && !e.has(ep::UNLIKELY) && e.op == tk::COLLATE && e.left.is_some() {
        return skip_collate_and_likely_mut(e.left.as_deref_mut().expect("an operand"));
    }
    e
}

impl SelfRefNc<'_, '_, '_> {
    /// `notValidImpl`: `what` may not appear here.
    fn not_valid(&mut self, what: &str, e: Option<&mut Expr>) {
        let z_in = if self.nc_flags & ncf::IDX_EXPR != 0 {
            "index expressions"
        } else if self.nc_flags & ncf::IS_CHECK != 0 {
            "CHECK constraints"
        } else if self.nc_flags & ncf::GEN_COL != 0 {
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
        if self.nc_flags & mask != 0 {
            self.not_valid(what, e);
        }
    }

    /// `lookupName`, with the one table of a self-reference.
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
        let mut matched = false;
        let mut z_db = z_db;
        let mut e_new_op = tk::COLUMN;
        e.i_table = -1;
        e.vva_flags |= ep::VVA_NO_REDUCE;
        let mut schema: Option<usize> = None;
        if let Some(d) = &z_db {
            if self.nc_flags & (ncf::PART_IDX | ncf::IS_CHECK) != 0 {
                // Database names are ignored in CHECK constraints and
                // partial indexes.
                z_db = None;
            } else {
                let dbs = &self.p.db.dbs;
                schema = dbs.iter().position(|x| str_icmp(x.name.as_bytes(), d) == 0);
                if schema.is_none() && str_icmp(b"main", d) == 0 {
                    schema = Some(0);
                    z_db = Some(dbs[0].name.as_bytes().to_vec());
                }
            }
        }
        if let Some(tab) = self.tab {
            let mut skip = false;
            if let Some(zt) = &z_tab {
                if z_db.is_some() {
                    if Some(tab.i_db) != schema {
                        skip = true;
                    }
                    if schema.is_none() && z_db.as_deref() != Some(b"*") {
                        skip = true;
                    }
                }
                if !skip
                    && str_icmp(zt, &tab.name) != 0
                    && (tab.tnum != 1 || !is_valid_schema_table_name(zt, tab, z_db.is_some()))
                {
                    skip = true;
                }
            }
            if !skip {
                if let Some(j) = tab.column_index(z_col) {
                    cnt += 1;
                    matched = true;
                    e.i_column = if j as i16 == tab.i_pkey { -1 } else { j as i16 };
                }
                if cnt == 0 && tab.visible_rowid() {
                    cnt_tab += 1;
                    matched = true;
                }
            }
            if matched {
                e.i_table = -1;
                e.y = ExprY::Tab;
            }
        }
        // (No triggers, upserts or RETURNING in a self-reference.)
        if cnt == 0
            && cnt_tab >= 1
            && matched
            && self.nc_flags & (ncf::IDX_EXPR | ncf::GEN_COL) == 0
            && is_rowid(z_col)
            && self.tab.is_some_and(Table::visible_rowid)
        {
            cnt = cnt_tab;
            e.i_column = -1;
            e.aff_expr = aff::INTEGER;
        }
        if cnt == 0 && z_tab.is_none() {
            // A double-quoted name that is no column is a string (always,
            // when a schema is read; see areDoubleQuotedStringsEnabled).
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
            let z_err = if cnt == 0 {
                "no such column"
            } else {
                "ambiguous column name"
            };
            let col = String::from_utf8_lossy(z_col);
            let msg = if let Some(d) = &z_db {
                format!(
                    "{z_err}: {}.{}.{col}",
                    String::from_utf8_lossy(d),
                    String::from_utf8_lossy(z_tab.as_deref().unwrap_or_default())
                )
            } else if let Some(t) = &z_tab {
                format!("{z_err}: {}.{col}", String::from_utf8_lossy(t))
            } else if cnt == 0 && right_dq {
                format!("{z_err}: \"{col}\" - should this be a string literal in single-quotes?")
            } else {
                format!("{z_err}: {col}")
            };
            self.p.error_msg(msg);
            self.p.check_schema = true;
            self.n_nc_err += 1;
            e_new_op = tk::NULL;
        }
        if !e.has(ep::TOKEN_ONLY | ep::LEAF) {
            e.left = None;
            e.right = None;
            e.flags |= ep::LEAF;
        }
        e.op = e_new_op;
        if cnt == 1 {
            self.n_ref += 1;
            Wrc::Prune
        } else {
            Wrc::Abort
        }
    }

    /// `areDoubleQuotedStringsEnabled`
    fn dqs_enabled(&self) -> bool {
        // (Reading a schema; the DQS flags come with main.c.)
        true
    }

    /// The `TK_FUNCTION` case of `resolveExprStep`.
    fn function(&mut self, e: &mut Expr) -> Wrc {
        let n = e.list().map_or(0, |l| l.a.len());
        let name = e.token.clone().unwrap_or_default();
        let enc = self.p.db.enc as u8;
        let mut no_such_func = 0;
        let mut wrong_num_args = false;
        let mut is_agg = false;
        let has_win =
            e.has(ep::WIN_FUNC) && matches!(&e.y, ExprY::Win(w) if w.e_frm_type != tk::FILTER);
        let fname = || String::from_utf8_lossy(&name).into_owned();
        let mut def = find_function(&name, n as i32, enc);
        match def {
            None => {
                if find_function(&name, -2, enc).is_none() {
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
                            self.n_nc_err += 1;
                        }
                    } else {
                        e.i_table = if d.name.starts_with('u') {
                            8_388_608
                        } else {
                            125_829_120
                        };
                    }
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
                    e.op2 = (self.nc_flags & ncf::SELF_REF) as u8;
                }
                if d.flags & func::INTERNAL != 0
                    && self.p.nested == 0
                    && self.p.db.m_db_flags & crate::connection::DBFLAG_INTERNAL_FUNC == 0
                {
                    no_such_func = 2;
                    def = None;
                } else if d.flags & (func::DIRECT | func::UNSAFE) != 0 {
                    if self.nc_flags & ncf::FROM_DDL != 0 {
                        e.flags |= ep::FROM_DDL;
                    }
                    // sqlite3ExprFunctionUsable
                    if e.has(ep::FROM_DDL)
                        && (d.flags & func::DIRECT != 0
                            || self.p.db.flags & crate::connection::flags::TRUSTED_SCHEMA == 0)
                    {
                        self.p.error_msg(format!("unsafe use of {}()", fname()));
                    }
                }
            }
        }
        if def.is_some_and(|d| !d.has_value) && has_win {
            self.p.error_msg(format!(
                "{}() may not be used as a window function",
                fname()
            ));
            self.n_nc_err += 1;
        } else if (is_agg && self.nc_flags & ncf::ALLOW_AGG == 0)
            || (is_agg && def.is_some_and(|d| d.flags & func::WINDOW != 0) && !has_win)
            || (is_agg && has_win && self.nc_flags & ncf::ALLOW_WIN == 0)
        {
            let z_type = if def.is_some_and(|d| d.flags & func::WINDOW != 0) || has_win {
                "window"
            } else {
                "aggregate"
            };
            self.p
                .error_msg(format!("misuse of {z_type} function {}()", fname()));
            self.n_nc_err += 1;
            is_agg = false;
        } else if no_such_func != 0
            && (self.p.db.init.busy == 0 || (no_such_func == 2 && self.p.db.init.busy == 2))
        {
            self.p.error_msg(format!("no such function: {}", fname()));
            self.n_nc_err += 1;
        } else if wrong_num_args {
            self.p.error_msg(format!(
                "wrong number of arguments to function {}()",
                fname()
            ));
            self.n_nc_err += 1;
        } else if !is_agg && e.has(ep::WIN_FUNC) {
            self.p.error_msg(format!(
                "FILTER may not be used with non-aggregate {}()",
                fname()
            ));
            self.n_nc_err += 1;
        } else if !is_agg && e.left.is_some() {
            order_by_aggregate_error(self.p, e);
            self.n_nc_err += 1;
        }
        let saved = self.nc_flags & (ncf::ALLOW_AGG | ncf::ALLOW_WIN);
        if is_agg {
            self.nc_flags &= !(ncf::ALLOW_WIN | if has_win { 0 } else { ncf::ALLOW_AGG });
        }
        if let ExprX::List(l) = &mut e.x {
            walk_expr_list(self, Some(l));
        }
        if is_agg {
            // (Aggregates are refused in a self-reference, above.)
            self.nc_flags |= saved;
        }
        Wrc::Prune
    }
}

impl Walker for SelfRefNc<'_, '_, '_> {
    /// `resolveExprStep`
    fn expr(&mut self, e: &mut Expr) -> Wrc {
        match e.op {
            tk::NOTNULL | tk::ISNULL => {
                if let Some(l) = e.left.as_deref_mut() {
                    walk_expr_nn(self, l);
                }
                // (Not in a WHERE clause: nothing to simplify.)
                return Wrc::Prune;
            }
            tk::ID | tk::DOT => {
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
                    if right.op == tk::ID {
                        z_db = None;
                        z_tab = left.token.clone();
                        col = right.token.clone().unwrap_or_default();
                        dq = right.has(ep::DBL_QUOTED);
                    } else {
                        z_db = left.token.clone();
                        z_tab = right.left.as_deref().and_then(|x| x.token.clone());
                        let r = right.right.as_deref().expect("a column name");
                        col = r.token.clone().unwrap_or_default();
                        dq = r.has(ep::DBL_QUOTED);
                    }
                }
                return self.lookup_name(z_db, z_tab, dq, &col, e);
            }
            tk::FUNCTION => return self.function(e),
            tk::EXISTS | tk::SELECT | tk::IN => {
                if matches!(e.x, ExprX::Select(_)) {
                    // (A self-reference refuses subqueries.)
                    self.not_valid("subqueries", Some(e));
                    self.nc_flags |= ncf::SUBQUERY;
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
}

/// `sqlite3ResolveExprNames`: true on error.
pub fn resolve_expr_names(nc: &mut SelfRefNc, e: Option<&mut Expr>) -> bool {
    let Some(e) = e else { return false };
    let saved = nc.nc_flags & (ncf::HAS_AGG | ncf::MIN_MAX_AGG | ncf::HAS_WIN | ncf::ORDER_AGG);
    nc.nc_flags &= !(ncf::HAS_AGG | ncf::MIN_MAX_AGG | ncf::HAS_WIN | ncf::ORDER_AGG);
    nc.p.n_height += e.n_height;
    if !super::expr::check_height(nc.p, nc.p.n_height) {
        return true;
    }
    walk_expr_nn(nc, e);
    nc.p.n_height -= e.n_height;
    e.flags |= nc.nc_flags & (ncf::HAS_AGG | ncf::HAS_WIN);
    nc.nc_flags |= saved;
    nc.n_nc_err > 0 || nc.p.n_err > 0
}

/// `sqlite3ResolveExprListNames`: true on error.
pub fn resolve_expr_list_names(nc: &mut SelfRefNc, l: Option<&mut ExprList>) -> bool {
    let Some(l) = l else { return false };
    let mask = ncf::HAS_AGG | ncf::MIN_MAX_AGG | ncf::HAS_WIN | ncf::ORDER_AGG;
    let mut saved = nc.nc_flags & mask;
    nc.nc_flags &= !mask;
    for it in &mut l.a {
        let Some(e) = it.expr.as_deref_mut() else {
            continue;
        };
        nc.p.n_height += e.n_height;
        if !super::expr::check_height(nc.p, nc.p.n_height) {
            return true;
        }
        walk_expr_nn(nc, e);
        nc.p.n_height -= e.n_height;
        if nc.nc_flags & mask != 0 {
            e.flags |= nc.nc_flags & (ncf::HAS_AGG | ncf::HAS_WIN);
            saved |= nc.nc_flags & mask;
            nc.nc_flags &= !mask;
        }
        if nc.p.n_err > 0 {
            return true;
        }
    }
    nc.nc_flags |= saved;
    false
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
    if let Some(t) = tab {
        if t.i_db != 1 {
            // Functions in schemas other than TEMP come from the database
            // file (EP_FromDDL).
            type_ |= ncf::FROM_DDL;
        }
    }
    let mut nc = SelfRefNc {
        p,
        tab,
        nc_flags: type_ | ncf::IS_DDL,
        n_ref: 0,
        n_nc_err: 0,
    };
    if resolve_expr_names(&mut nc, e) {
        return true;
    }
    if l.is_some() {
        return resolve_expr_list_names(&mut nc, l);
    }
    false
}
