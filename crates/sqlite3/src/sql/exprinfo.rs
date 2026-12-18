//! What an expression is, once its names are resolved (`expr.c`):
//! affinity, data type, collation, comparison of two expressions, whether
//! it refers to a FROM clause.

use crate::connection::Connection;
use crate::util::strings::str_icmp;
use crate::vdbe::mem::aff;

use super::ast::*;
use super::parse::Parse;
use super::schema::{Table, affinity_type, column_coll};
use super::tk;

/// `f` on the table `t` refers to (`None` for the owner of a
/// self-reference, or a table that is gone).
pub fn with_tab<R>(db: &Connection, t: &TabRef, f: impl FnOnce(&Table) -> R) -> Option<R> {
    match t {
        TabRef::Owner => None,
        TabRef::Schema { i_db, name } => match db.dbs.get(*i_db)?.schema.tbl_hash.find(name) {
            Some(t) => Some(f(t)),
            // An eponymous virtual table.
            None if *i_db == 0 => db.epo_tabs.find(name).map(f),
            None => None,
        },
        TabRef::Eph(s) => Some(f(&s.lock())),
    }
}

/// `f` on the table `t` refers to, to change it.
pub fn with_tab_mut<R>(
    db: &mut Connection,
    t: &TabRef,
    f: impl FnOnce(&mut Table) -> R,
) -> Option<R> {
    match t {
        TabRef::Owner => None,
        TabRef::Schema { i_db, name } => {
            if db.dbs.get(*i_db)?.schema.tbl_hash.find(name).is_some() {
                db.dbs[*i_db].schema.tbl_hash.find_mut(name).map(f)
            } else if *i_db == 0 {
                db.epo_tabs.find_mut(name).map(f)
            } else {
                None
            }
        }
        TabRef::Eph(s) => Some(f(&mut s.lock())),
    }
}

/// The table of a resolved column (`y.pTab`).
pub fn expr_tab(e: &Expr) -> Option<&TabRef> {
    match &e.y {
        ExprY::Tab(t) => Some(t),
        _ => None,
    }
}

/// `sqlite3TableColumnAffinity`
pub fn table_column_affinity(t: &Table, i_col: i16) -> u8 {
    if i_col < 0 || i_col as usize >= t.cols.len() {
        aff::INTEGER
    } else {
        t.cols[i_col as usize].affinity
    }
}

/// `SQLITE_AFF_NONE`
pub const AFF_NONE: u8 = 0x40;
/// `SQLITE_AFF_DEFER`
pub const AFF_DEFER: u8 = 0x58;
/// `SQLITE_AFF_FLEXNUM`
pub const AFF_FLEXNUM: u8 = 0x46;

/// `sqlite3ExprAffinity`
pub fn expr_affinity(db: &Connection, e: &Expr) -> u8 {
    let mut e = e;
    let mut op = e.op;
    loop {
        if op == tk::COLUMN || (op == tk::AGG_COLUMN && matches!(e.y, ExprY::Tab(_))) {
            return expr_tab(e)
                .and_then(|t| with_tab(db, t, |t| table_column_affinity(t, e.i_column)))
                .unwrap_or(aff::INTEGER);
        }
        if op == tk::SELECT {
            if let Some(f) = e
                .select()
                .and_then(|s| s.e_list.as_deref())
                .and_then(|l| l.a[0].expr.as_deref())
            {
                return expr_affinity(db, f);
            }
        }
        if op == tk::CAST {
            return affinity_type(e.token.as_deref().unwrap_or_default(), None);
        }
        if op == tk::SELECT_COLUMN {
            if let Some(f) = e
                .left
                .as_deref()
                .and_then(Expr::select)
                .and_then(|s| s.e_list.as_deref())
                .and_then(|l| l.a.get(e.i_column as usize))
                .and_then(|it| it.expr.as_deref())
            {
                return expr_affinity(db, f);
            }
        }
        if op == tk::VECTOR || (op == tk::FUNCTION && e.aff_expr == AFF_DEFER) {
            if let Some(f) = e.list().and_then(|l| l.a[0].expr.as_deref()) {
                return expr_affinity(db, f);
            }
        }
        if e.has(ep::SKIP | ep::IF_NULL_ROW) {
            if let Some(l) = e.left.as_deref() {
                e = l;
                op = e.op;
                continue;
            }
        }
        if op != tk::REGISTER {
            break;
        }
        op = e.op2;
        if op == tk::REGISTER {
            break;
        }
    }
    e.aff_expr
}

/// `sqlite3ExprDataType`
pub fn expr_data_type(db: &Connection, e: Option<&Expr>) -> i32 {
    let mut e = e;
    while let Some(x) = e {
        match x.op {
            tk::COLLATE | tk::IF_NULL_ROW | tk::UPLUS => e = x.left.as_deref(),
            tk::NULL => e = None,
            tk::STRING => return 0x02,
            tk::BLOB => return 0x04,
            tk::CONCAT => return 0x06,
            tk::VARIABLE | tk::AGG_FUNCTION | tk::FUNCTION => return 0x07,
            tk::COLUMN
            | tk::AGG_COLUMN
            | tk::SELECT
            | tk::CAST
            | tk::SELECT_COLUMN
            | tk::VECTOR => {
                let a = expr_affinity(db, x);
                if a >= aff::NUMERIC {
                    return 0x05;
                }
                if a == aff::TEXT {
                    return 0x06;
                }
                return 0x07;
            }
            tk::CASE => {
                let mut res = 0;
                if let Some(l) = x.list() {
                    let mut i = 1;
                    while i < l.a.len() {
                        res |= expr_data_type(db, l.a[i].expr.as_deref());
                        i += 2;
                    }
                    if l.a.len() % 2 == 1 {
                        res |= expr_data_type(db, l.a[l.a.len() - 1].expr.as_deref());
                    }
                }
                return res;
            }
            _ => return 0x01,
        }
    }
    0
}

/// `SQLITE_ERROR_MISSING_COLLSEQ`
pub const ERROR_MISSING_COLLSEQ: crate::error::ErrorCode = crate::error::ErrorCode(1 | (1 << 8));

/// `sqlite3GetCollSeq`'s failure: the error.
pub fn no_such_collation(p: &mut Parse, name: &[u8]) {
    p.error_msg(format!(
        "no such collation sequence: {}",
        crate::util::bstr::bstr(name)
    ));
    p.rc = ERROR_MISSING_COLLSEQ;
}

/// `sqlite3ExprCollSeq`: the name of the collation of `e`, if it has one
/// (an error, and `None`, if it names one that does not exist).
pub fn expr_coll_seq(p: &mut Parse, e: &Expr) -> Option<Vec<u8>> {
    let mut coll: Option<Vec<u8>> = None;
    let mut cur = Some(e);
    while let Some(x) = cur {
        let mut op = x.op;
        if op == tk::REGISTER {
            op = x.op2;
        }
        if (op == tk::AGG_COLUMN && matches!(x.y, ExprY::Tab(_)))
            || op == tk::COLUMN
            || op == tk::TRIGGER
        {
            if x.i_column >= 0 {
                let c = expr_tab(x).and_then(|t| {
                    with_tab(p.db, t, |t| {
                        t.cols
                            .get(x.i_column as usize)
                            .and_then(column_coll)
                            .map(<[u8]>::to_vec)
                    })
                });
                // (sqlite3FindCollSeq of a NULL name: the default, BINARY.)
                coll = Some(c.flatten().unwrap_or_else(|| b"BINARY".to_vec()));
                if let Some(z) = &coll {
                    // (An entry made while a schema was read has no
                    // comparison function: sqlite3CheckCollSeq fails.)
                    let z = z.clone();
                    super::build::get_coll_seq(p, &z)?;
                }
            }
            break;
        }
        if op == tk::CAST || op == tk::UPLUS {
            cur = x.left.as_deref();
            continue;
        }
        if op == tk::VECTOR || (op == tk::FUNCTION && x.aff_expr == AFF_DEFER) {
            cur = x.list().and_then(|l| l.a[0].expr.as_deref());
            continue;
        }
        if op == tk::COLLATE {
            let z = x.token.clone().unwrap_or_default();
            super::build::get_coll_seq(p, &z)?;
            coll = Some(z);
            break;
        }
        if x.has(ep::COLLATE) {
            if x.left.as_deref().is_some_and(|l| l.has(ep::COLLATE)) {
                cur = x.left.as_deref();
            } else {
                let mut next = x.right.as_deref();
                if let ExprX::List(l) = &x.x {
                    if let Some(it) =
                        l.a.iter()
                            .find(|it| it.expr.as_deref().is_some_and(|e| e.has(ep::COLLATE)))
                    {
                        next = it.expr.as_deref();
                    }
                }
                cur = next;
            }
        } else {
            break;
        }
    }
    coll
}

/// `sqlite3ExprIsInteger` (without bound parameters).
pub fn expr_is_integer(e: &Expr) -> Option<i32> {
    let mut sign = 1i32;
    let mut p = e;
    loop {
        if p.has(ep::INT_VALUE) {
            return Some(p.i_value.wrapping_mul(sign));
        }
        if p.op == tk::UPLUS {
            p = p.left.as_deref()?;
            continue;
        }
        if p.op == tk::UMINUS {
            sign = -sign;
            p = p.left.as_deref()?;
            continue;
        }
        return None;
    }
}

/// `sqlite3ExprIsInteger` with `pParse`: as [`expr_is_integer`], but a
/// parameter (not under a unary operator) is seen through its bound value,
/// when the statement is being prepared again, and is marked so that
/// binding it again prepares the statement again (with `b_rsi`, only when
/// the value moves into or out of 0 and 1).
pub fn expr_is_integer_p(e: &Expr, p: &mut super::parse::Parse, b_rsi: bool) -> Option<i32> {
    let mut sign = 1i32;
    let mut q = e;
    let mut with_parse = true;
    loop {
        if q.has(ep::INT_VALUE) {
            return Some(q.i_value.wrapping_mul(sign));
        }
        if q.op == tk::UPLUS {
            q = q.left.as_deref()?;
            with_parse = false;
            continue;
        }
        if q.op == tk::UMINUS {
            sign = -sign;
            q = q.left.as_deref()?;
            with_parse = false;
            continue;
        }
        if q.op == tk::VARIABLE && with_parse {
            if p.v.is_none() || p.qpsg() {
                return None;
            }
            let i_var = q.i_column as i32;
            let r = p.bound_value(i_var).and_then(|v| {
                (v.value_type() == crate::vdbe::mem::datatype::INTEGER)
                    .then(|| v.int_value())
                    .filter(|vv| (0..=0x7fff_ffff).contains(vv))
                    .map(|vv| vv as i32)
            });
            p.reprepare_on_bind(i_var, b_rsi);
            return r;
        }
        return None;
    }
}

/// `sqlite3ExprCanBeNull`
pub fn expr_can_be_null(db: &Connection, e: &Expr) -> bool {
    let mut p = e;
    while p.op == tk::UPLUS || p.op == tk::UMINUS {
        match p.left.as_deref() {
            Some(l) => p = l,
            None => break,
        }
    }
    let mut op = p.op;
    if op == tk::REGISTER {
        op = p.op2;
    }
    match op {
        tk::INTEGER | tk::STRING | tk::FLOAT | tk::BLOB => false,
        tk::COLUMN => {
            if p.has(ep::CAN_BE_NULL) {
                return true;
            }
            let Some(t) = expr_tab(p) else { return true };
            p.i_column >= 0
                && with_tab(db, t, |t| {
                    t.cols
                        .get(p.i_column as usize)
                        .is_some_and(|c| c.not_null == 0)
                })
                .unwrap_or(false)
        }
        _ => true,
    }
}

/// What `sqlite3ExprCompare` needs of `pParse`: whether plans may depend on
/// bound values, the values bound to the statement being prepared again,
/// and the parameters it looked at (to mark with
/// `sqlite3VdbeReprepareOnBind` afterwards).
#[derive(Debug, Default)]
pub struct VarCtx {
    /// `SQLITE_EnableQPSG` is set.
    pub qpsg: bool,
    /// The bound values of `pReprepare`.
    pub vars: Option<Vec<crate::vdbe::Mem>>,
    /// The parameters compared.
    pub marks: std::cell::RefCell<Vec<i32>>,
}

impl VarCtx {
    /// The context of `p`.
    pub fn of(p: &Parse) -> VarCtx {
        VarCtx {
            qpsg: p.qpsg(),
            vars: p.reprepare_vars.clone(),
            marks: std::cell::RefCell::new(Vec::new()),
        }
    }

    /// Mark the parameters compared in `p`'s program.
    pub fn apply(&self, p: &mut Parse) {
        for &v in self.marks.borrow().iter() {
            p.reprepare_on_bind(v, false);
        }
    }
}

/// `exprCompareVariable`: 0 if parameter `var` is bound to the value of the
/// constant `e`, 2 otherwise.
fn expr_compare_variable(c: &VarCtx, var: &Expr, e: &Expr) -> i32 {
    if e.op == tk::VARIABLE && var.i_column == e.i_column {
        return 0;
    }
    if c.qpsg {
        return 2;
    }
    let Some(r) = super::exprcode::value_from_expr_top(e, crate::utf::Encoding::Utf8, aff::BLOB)
    else {
        return 2;
    };
    let i_var = i32::from(var.i_column);
    c.marks.borrow_mut().push(i_var);
    let l = c
        .vars
        .as_ref()
        .and_then(|v| v.get(usize::try_from(i_var - 1).ok()?))
        .filter(|v| v.value_type() != crate::vdbe::mem::datatype::NULL);
    match l {
        Some(l) => {
            let mut l = l.clone();
            if l.value_type() == crate::vdbe::mem::datatype::TEXT {
                l.value_text(crate::utf::Encoding::Utf8);
            }
            if crate::vdbe::mem::mem_compare(&l, &r, None) != 0 {
                2
            } else {
                0
            }
        }
        None => 2,
    }
}

/// `sqlite3ExprCompare` without `pParse`.  0 for the same, 1 for the same
/// but for a COLLATE, 2 for different.
pub fn expr_compare(a: Option<&Expr>, b: Option<&Expr>, i_tab: i32) -> i32 {
    expr_compare_v(None, a, b, i_tab)
}

/// `sqlite3ExprCompare`, with `pParse` (`c`): a parameter in `a` matches a
/// constant of `b` that has its bound value.
pub fn expr_compare_v(c: Option<&VarCtx>, a: Option<&Expr>, b: Option<&Expr>, i_tab: i32) -> i32 {
    let (a, b) = match (a, b) {
        (None, None) => return 0,
        (Some(a), Some(b)) => (a, b),
        _ => return 2,
    };
    if let Some(c) = c {
        if a.op == tk::VARIABLE {
            return expr_compare_variable(c, a, b);
        }
    }
    let combined = a.flags | b.flags;
    if combined & ep::INT_VALUE != 0 {
        if a.flags & b.flags & ep::INT_VALUE != 0 && a.i_value == b.i_value {
            return 0;
        }
        return 2;
    }
    if a.op != b.op || a.op == tk::RAISE {
        if a.op == tk::COLLATE && expr_compare_v(c, a.left.as_deref(), Some(b), i_tab) < 2 {
            return 1;
        }
        if b.op == tk::COLLATE && expr_compare_v(c, Some(a), b.left.as_deref(), i_tab) < 2 {
            return 1;
        }
        if !(a.op == tk::AGG_COLUMN && b.op == tk::COLUMN && b.i_table < 0 && a.i_table == i_tab) {
            return 2;
        }
    }
    if let Some(za) = &a.token {
        if a.op == tk::FUNCTION || a.op == tk::AGG_FUNCTION {
            if str_icmp(za, b.token.as_deref().unwrap_or_default()) != 0 {
                return 2;
            }
            if a.has(ep::WIN_FUNC) != b.has(ep::WIN_FUNC) {
                return 2;
            }
            if a.has(ep::WIN_FUNC) {
                match (&a.y, &b.y) {
                    (ExprY::Win(wa), ExprY::Win(wb)) => {
                        if window_compare(wa, wb, true) != 0 {
                            return 2;
                        }
                    }
                    _ => return 2,
                }
            }
        } else if a.op == tk::NULL {
            return 0;
        } else if a.op == tk::COLLATE {
            if str_icmp(za, b.token.as_deref().unwrap_or_default()) != 0 {
                return 2;
            }
        } else if let Some(zb) = &b.token {
            if a.op != tk::COLUMN && a.op != tk::AGG_COLUMN && za != zb {
                return 2;
            }
        }
    }
    if (a.flags & (ep::DISTINCT | ep::COMMUTED)) != (b.flags & (ep::DISTINCT | ep::COMMUTED)) {
        return 2;
    }
    if combined & ep::TOKEN_ONLY == 0 {
        if combined & ep::X_IS_SELECT != 0 {
            return 2;
        }
        if combined & ep::FIXED_COL == 0
            && expr_compare_v(c, a.left.as_deref(), b.left.as_deref(), i_tab) != 0
        {
            return 2;
        }
        if expr_compare_v(c, a.right.as_deref(), b.right.as_deref(), i_tab) != 0 {
            return 2;
        }
        if expr_list_compare(a.list(), b.list(), i_tab) != 0 {
            return 2;
        }
        if a.op != tk::STRING && a.op != tk::TRUEFALSE && combined & ep::REDUCED == 0 {
            if a.i_column != b.i_column {
                return 2;
            }
            if a.op2 != b.op2 && a.op == tk::TRUTH {
                return 2;
            }
            if a.op != tk::IN && a.i_table != b.i_table && a.i_table != i_tab {
                return 2;
            }
        }
    }
    0
}

/// `sqlite3ExprListCompare`
pub fn expr_list_compare(a: Option<&ExprList>, b: Option<&ExprList>, i_tab: i32) -> i32 {
    let (a, b) = match (a, b) {
        (None, None) => return 0,
        (Some(a), Some(b)) => (a, b),
        _ => return 1,
    };
    if a.a.len() != b.a.len() {
        return 1;
    }
    for (x, y) in a.a.iter().zip(&b.a) {
        if x.sort_flags != y.sort_flags {
            return 1;
        }
        let r = expr_compare(x.expr.as_deref(), y.expr.as_deref(), i_tab);
        if r != 0 {
            return r;
        }
    }
    0
}

/// `sqlite3WindowCompare`
pub fn window_compare(p1: &Window, p2: &Window, b_filter: bool) -> i32 {
    if p1.e_frm_type != p2.e_frm_type
        || p1.e_start != p2.e_start
        || p1.e_end != p2.e_end
        || p1.e_exclude != p2.e_exclude
    {
        return 1;
    }
    if expr_compare(p1.start.as_deref(), p2.start.as_deref(), -1) != 0 {
        return 1;
    }
    if expr_compare(p1.end.as_deref(), p2.end.as_deref(), -1) != 0 {
        return 1;
    }
    let r = expr_list_compare(p1.partition.as_deref(), p2.partition.as_deref(), -1);
    if r != 0 {
        return r;
    }
    let r = expr_list_compare(p1.order_by.as_deref(), p2.order_by.as_deref(), -1);
    if r != 0 {
        return r;
    }
    if b_filter {
        let r = expr_compare(p1.filter.as_deref(), p2.filter.as_deref(), -1);
        if r != 0 {
            return r;
        }
    }
    0
}

/// `sqlite3WindowLink`: link window `w` (whose identity and contents are
/// given) into `sel`'s list, whose head is `head`.
pub fn window_link(sel: &mut Select, head: Option<&Window>, w: &Window) {
    match head {
        None => sel.win.insert(0, w.id),
        Some(h) if window_compare(h, w, false) == 0 => sel.win.insert(0, w.id),
        Some(h) => {
            if expr_list_compare(w.partition.as_deref(), h.partition.as_deref(), -1) != 0 {
                sel.sel_flags |= sf::MULTI_PART;
            }
        }
    }
}

/// The windows of the window functions among the expressions of `s` (not
/// in its subqueries), in walk order.
fn select_windows(s: &Select) -> Vec<Window> {
    fn ex(e: Option<&Expr>, out: &mut Vec<Window>) {
        let Some(e) = e else { return };
        if e.op == tk::FUNCTION {
            if let ExprY::Win(w) = &e.y {
                if e.has(ep::WIN_FUNC) {
                    out.push((**w).clone());
                }
            }
        }
        if e.has(ep::TOKEN_ONLY | ep::LEAF) {
            return;
        }
        ex(e.left.as_deref(), out);
        ex(e.right.as_deref(), out);
        if let ExprX::List(l) = &e.x {
            li(Some(l), out);
        }
        if let ExprY::Win(w) = &e.y {
            if e.has(ep::WIN_FUNC) {
                li(w.order_by.as_deref(), out);
                li(w.partition.as_deref(), out);
                ex(w.filter.as_deref(), out);
                ex(w.start.as_deref(), out);
                ex(w.end.as_deref(), out);
            }
        }
    }
    fn li(l: Option<&ExprList>, out: &mut Vec<Window>) {
        if let Some(l) = l {
            for it in &l.a {
                ex(it.expr.as_deref(), out);
            }
        }
    }
    let mut v = Vec::new();
    li(s.e_list.as_deref(), &mut v);
    ex(s.where_.as_deref(), &mut v);
    li(s.group_by.as_deref(), &mut v);
    ex(s.having.as_deref(), &mut v);
    li(s.order_by.as_deref(), &mut v);
    ex(s.limit.as_deref(), &mut v);
    v
}

/// `gatherSelectWindows`: link the window functions of a copied SELECT
/// into its list, as `sqlite3SelectDup` does.
pub fn gather_select_windows(s: &mut Select) {
    let ws = select_windows(s);
    for w in &ws {
        let head = s
            .win
            .first()
            .and_then(|id| ws.iter().find(|x| x.id == *id))
            .cloned();
        window_link(s, head.as_ref(), w);
    }
}

/// `sqlite3ReferencesSrcList`: 1 if the aggregate `e` refers to `src`,
/// 0 if only to other tables, -1 if to none.
pub fn references_src_list(e: &Expr, src: Option<&SrcList>) -> i32 {
    struct Ctx<'a> {
        src: Option<&'a SrcList>,
        exclude: Vec<i32>,
        code: u8,
    }
    fn ex(c: &mut Ctx, e: Option<&Expr>) {
        let Some(e) = e else { return };
        if e.op == tk::COLUMN || e.op == tk::AGG_COLUMN {
            if c.src
                .is_some_and(|s| s.a.iter().any(|it| it.i_cursor == e.i_table))
            {
                c.code |= 1;
                return;
            }
            if !c.exclude.contains(&e.i_table) {
                c.code |= 2;
            }
        }
        if e.has(ep::TOKEN_ONLY | ep::LEAF) {
            return;
        }
        ex(c, e.left.as_deref());
        ex(c, e.right.as_deref());
        match &e.x {
            ExprX::List(l) => li(c, Some(l)),
            ExprX::Select(s) => sel(c, s),
            ExprX::None => {}
        }
        if let ExprY::Win(w) = &e.y {
            if e.has(ep::WIN_FUNC) {
                li(c, w.partition.as_deref());
                li(c, w.order_by.as_deref());
                ex(c, w.filter.as_deref());
            }
        }
    }
    fn li(c: &mut Ctx, l: Option<&ExprList>) {
        if let Some(l) = l {
            for it in &l.a {
                ex(c, it.expr.as_deref());
            }
        }
    }
    // selectRefEnter / selectRefLeave: a subquery's own tables do not count.
    fn sel(c: &mut Ctx, s: &Select) {
        let mut p = Some(s);
        while let Some(x) = p {
            let n = c.exclude.len();
            if let Some(src) = x.src.as_deref() {
                c.exclude.extend(src.a.iter().map(|it| it.i_cursor));
            }
            li(c, x.e_list.as_deref());
            ex(c, x.where_.as_deref());
            li(c, x.group_by.as_deref());
            ex(c, x.having.as_deref());
            li(c, x.order_by.as_deref());
            ex(c, x.limit.as_deref());
            if let Some(src) = x.src.as_deref() {
                for it in &src.a {
                    if let SrcU4::Subq(q) = &it.u4 {
                        sel(c, &q.select);
                    }
                    if let SrcU1::FuncArg(a) = &it.u1 {
                        li(c, a.as_deref());
                    }
                }
            }
            c.exclude.truncate(n);
            p = x.prior.as_deref();
        }
    }
    let mut c = Ctx {
        src,
        exclude: Vec::new(),
        code: 0,
    };
    li(&mut c, e.list());
    if let Some(l) = e.left.as_deref() {
        li(&mut c, l.list());
    }
    if let ExprY::Win(w) = &e.y {
        if e.has(ep::WIN_FUNC) {
            ex(&mut c, w.filter.as_deref());
        }
    }
    if c.code & 1 != 0 {
        1
    } else if c.code != 0 {
        0
    } else {
        -1
    }
}

/// `sqlite3ExprAffinity` of an expression of the table `tab` (an index
/// expression, whose columns refer to their table as the owner).
pub fn expr_affinity_tab(tab: &Table, e: &Expr) -> u8 {
    let mut e = e;
    let mut op = e.op;
    loop {
        if op == tk::COLUMN {
            return table_column_affinity(tab, e.i_column);
        }
        if op == tk::CAST {
            return affinity_type(e.token.as_deref().unwrap_or_default(), None);
        }
        if op == tk::FUNCTION && e.aff_expr == AFF_DEFER {
            if let Some(f) = e.list().and_then(|l| l.a[0].expr.as_deref()) {
                return expr_affinity_tab(tab, f);
            }
        }
        if e.has(ep::SKIP | ep::IF_NULL_ROW) {
            if let Some(l) = e.left.as_deref() {
                e = l;
                op = e.op;
                continue;
            }
        }
        break;
    }
    e.aff_expr
}

/// `exprImpliesNotNull`
fn expr_implies_not_null(
    c: Option<&VarCtx>,
    p: &Expr,
    nn: &Expr,
    i_tab: i32,
    seen_not: bool,
) -> bool {
    if expr_compare_v(c, Some(p), Some(nn), i_tab) == 0 {
        return nn.op != tk::NULL;
    }
    let left = || p.left.as_deref();
    let rec =
        |x: Option<&Expr>, s: bool| x.is_some_and(|x| expr_implies_not_null(c, x, nn, i_tab, s));
    match p.op {
        tk::IN => {
            if seen_not && p.has(ep::X_IS_SELECT) {
                return false;
            }
            rec(left(), true)
        }
        tk::BETWEEN => {
            if seen_not {
                return false;
            }
            let l = p.list().expect("bounds");
            rec(l.a[0].expr.as_deref(), true)
                || rec(l.a[1].expr.as_deref(), true)
                || rec(left(), true)
        }
        tk::EQ
        | tk::NE
        | tk::LT
        | tk::LE
        | tk::GT
        | tk::GE
        | tk::PLUS
        | tk::MINUS
        | tk::BITOR
        | tk::LSHIFT
        | tk::RSHIFT
        | tk::CONCAT => rec(p.right.as_deref(), true) || rec(left(), true),
        tk::STAR | tk::REM | tk::BITAND | tk::SLASH => {
            rec(p.right.as_deref(), seen_not) || rec(left(), seen_not)
        }
        tk::SPAN | tk::COLLATE | tk::UPLUS | tk::UMINUS => rec(left(), seen_not),
        tk::TRUTH => {
            if seen_not || p.op2 != tk::IS {
                return false;
            }
            rec(left(), true)
        }
        tk::BITNOT | tk::NOT => rec(left(), true),
        _ => false,
    }
}

/// `sqlite3ExprImpliesExpr`: whether `e1` being true means `e2` is (C's
/// `iif()` case is left out).
pub fn expr_implies_expr(e1: &Expr, e2: &Expr, i_tab: i32) -> bool {
    expr_implies_expr_v(None, e1, e2, i_tab)
}

/// `sqlite3ExprImpliesExpr` with `pParse` (see [`expr_compare_v`]).
pub fn expr_implies_expr_v(c: Option<&VarCtx>, e1: &Expr, e2: &Expr, i_tab: i32) -> bool {
    if expr_compare_v(c, Some(e1), Some(e2), i_tab) == 0 {
        return true;
    }
    if e2.op == tk::OR
        && (expr_implies_expr_v(c, e1, e2.left.as_deref().expect("an operand"), i_tab)
            || expr_implies_expr_v(c, e1, e2.right.as_deref().expect("an operand"), i_tab))
    {
        return true;
    }
    if e2.op == tk::NOTNULL
        && expr_implies_not_null(c, e1, e2.left.as_deref().expect("an operand"), i_tab, false)
    {
        return true;
    }
    if e1.op == tk::CASE && e1.left.is_none() {
        if let Some(l) = e1.list() {
            let not_true = |x: &Expr| {
                let x = super::expr::skip_collate_and_likely(x);
                x.op == tk::NULL
                    || (x.op == tk::TRUEFALSE && !super::expr::truth_value(x))
                    || (x.has(ep::INT_VALUE) && x.i_value == 0)
            };
            if l.a.len() == 2 || (l.a.len() == 3 && l.a[2].expr.as_deref().is_some_and(not_true)) {
                return expr_implies_expr_v(
                    c,
                    l.a[0].expr.as_deref().expect("a condition"),
                    e2,
                    i_tab,
                );
            }
        }
    }
    false
}

/// The walk of `impliesNotNullRow`: `Some(true)` when a column of
/// `i_cur` is found (`WRC_Abort` with `eCode` 1).
fn implies_not_null_row(
    db: &Connection,
    e: &Expr,
    i_cur: i32,
    is_rj: bool,
    code: &mut bool,
) -> bool {
    // Returns false to abort.
    if e.has(ep::OUTER_ON) {
        return true;
    }
    if e.has(ep::INNER_ON) && is_rj {
        return true;
    }
    let is_vtab_col = |x: Option<&Expr>| {
        x.is_some_and(|x| {
            x.op == tk::COLUMN
                && expr_tab(x)
                    .and_then(|t| with_tab(db, t, Table::is_virtual))
                    .unwrap_or(false)
        })
    };
    let walk = |x: &Expr, code: &mut bool| implies_not_null_row(db, x, i_cur, is_rj, code);
    let both = |a: &Expr, b: &Expr, code: &mut bool| {
        if !*code {
            walk(a, code);
            if *code {
                *code = false;
                walk(b, code);
            }
        }
    };
    match e.op {
        tk::ISNOT
        | tk::ISNULL
        | tk::NOTNULL
        | tk::IS
        | tk::VECTOR
        | tk::FUNCTION
        | tk::TRUTH
        | tk::CASE => return true,
        tk::COLUMN => {
            if e.i_table == i_cur {
                *code = true;
                return false;
            }
            return true;
        }
        tk::OR | tk::AND => {
            both(
                e.left.as_deref().expect("an operand"),
                e.right.as_deref().expect("an operand"),
                code,
            );
            return true;
        }
        tk::IN => {
            if e.list().is_some_and(|l| !l.a.is_empty()) {
                return walk(e.left.as_deref().expect("an operand"), code);
            }
            return true;
        }
        tk::BETWEEN => {
            if !walk(e.left.as_deref().expect("an operand"), code) {
                return false;
            }
            let l = e.list().expect("bounds");
            both(
                l.a[0].expr.as_deref().expect("a bound"),
                l.a[1].expr.as_deref().expect("a bound"),
                code,
            );
            return true;
        }
        tk::EQ | tk::NE | tk::LT | tk::LE | tk::GT | tk::GE
            if is_vtab_col(e.left.as_deref()) || is_vtab_col(e.right.as_deref()) =>
        {
            return true;
        }
        _ => {}
    }
    if e.has(ep::TOKEN_ONLY | ep::LEAF) {
        return true;
    }
    if let Some(l) = e.left.as_deref() {
        if !walk(l, code) {
            return false;
        }
    }
    if let Some(r) = e.right.as_deref() {
        if !walk(r, code) {
            return false;
        }
    } else if let ExprX::List(l) = &e.x {
        for x in l.a.iter().filter_map(|i| i.expr.as_deref()) {
            if !walk(x, code) {
                return false;
            }
        }
    }
    true
}

/// `sqlite3ExprImpliesNonNullRow`
pub fn implies_non_null_row(db: &Connection, e: Option<&Expr>, i_tab: i32, is_rj: bool) -> bool {
    let Some(e) = e else { return false };
    let mut p = super::expr::skip_collate_and_likely(e);
    if p.op == tk::NOTNULL {
        p = p.left.as_deref().expect("an operand");
    } else {
        while p.op == tk::AND {
            if implies_non_null_row(db, p.left.as_deref(), i_tab, is_rj) {
                return true;
            }
            p = p.right.as_deref().expect("an operand");
        }
    }
    let mut code = false;
    implies_not_null_row(db, p, i_tab, is_rj, &mut code);
    code
}
