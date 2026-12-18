//! The debugging functions FTS5 has when built with `SQLITE_TEST` or
//! `SQLITE_FTS5_DEBUG` (`fts5_index.c` and `fts5_expr.c`), registered with
//! [`register_debug_functions`]: `fts5_decode()`, `fts5_decode_none()`,
//! `fts5_rowid()`, the `fts5_structure` table, `fts5_expr()`,
//! `fts5_expr_tcl()`, `fts5_isalnum()` and `fts5_fold()`.  SQLite's own
//! FTS5 tests use them; the C library has them only in such builds.

use std::sync::Arc;

use super::Fts5Global;
use super::config::Fts5Config;
use super::expr::{FTS5_AND, FTS5_EOF, FTS5_NOT, FTS5_STRING, FTS5_TERM, Fts5Expr, Node};
use super::index::debug;
use crate::connection::Connection;
use crate::error::ErrorCode;
use crate::utf::Encoding;
use crate::vdbe::func::{FuncContext, FuncImpl};
use crate::vdbe::mem::Mem;
use crate::vtab::{
    CreateKind, IndexInfo, Module, VTab, VTabCursor, VtabError, VtabResult, constraint_op as op,
};

/// Text up to its first NUL (what C's string functions see).
fn cstr(z: &[u8]) -> &[u8] {
    &z[..z.iter().position(|&c| c == 0).unwrap_or(z.len())]
}

fn text(m: &mut Mem) -> Option<Vec<u8>> {
    m.value_text(Encoding::Utf8).map(|z| cstr(z).to_vec())
}

/// `fts5DecodeFunction`
fn decode_func(ctx: &mut FuncContext<'_>, args: &mut [Mem], detail_none: bool) {
    let rowid = args[0].int_value();
    let blob = args[1].value_blob().map(<[u8]>::to_vec).unwrap_or_default();
    match debug::decode(rowid, &blob, detail_none) {
        Ok(s) => ctx.result_text(&s),
        Err(rc) => ctx.result_error_code(rc),
    }
}

/// `fts5RowidFunction`
fn rowid_func(ctx: &mut FuncContext<'_>, args: &mut [Mem]) {
    if args.is_empty() {
        ctx.result_error(b"should be: fts5_rowid(subject, ....)");
        return;
    }
    let z = text(&mut args[0]);
    if z.is_some_and(|z| z.eq_ignore_ascii_case(b"segment")) {
        if args.len() != 3 {
            ctx.result_error(b"should be: fts5_rowid('segment', segid, pgno))");
        } else {
            let segid = args[1].int_value() as i32;
            let pgno = args[2].int_value() as i32;
            ctx.result_int(debug::segment_rowid(segid, pgno));
        }
    } else {
        ctx.result_error(b"first arg to fts5_rowid() must be 'segment'");
    }
}

/// `fts5ExprTermPrint`: a term and its synonyms, quoted.
fn term_print(terms: &[super::expr::Term]) -> Vec<u8> {
    let mut z = Vec::new();
    for (i, t) in terms.iter().enumerate() {
        z.push(b'"');
        for &c in &t.term[..t.n_query_term.min(t.term.len())] {
            if c == b'"' {
                z.push(b'"');
            }
            z.push(c);
        }
        z.push(b'"');
        if i + 1 < terms.len() {
            z.push(b'|');
        }
    }
    if terms.first().is_some_and(|t| t.b_prefix) {
        z.extend_from_slice(b" *");
    }
    // (C builds a C string.)
    cstr(&z).to_vec()
}

/// `fts5ExprPrintTcl`
fn print_tcl(e: &Fts5Expr, nearset_cmd: &[u8], node: &Node) -> Vec<u8> {
    let mut z = Vec::new();
    if node.e_type == FTS5_STRING || node.e_type == FTS5_TERM {
        let near = node.near.as_ref().expect("a nearset");
        z.extend_from_slice(nearset_cmd);
        z.push(b' ');
        if let Some(cs) = &near.colset {
            if cs.len() == 1 {
                z.extend_from_slice(format!("-col {} ", cs[0]).as_bytes());
            } else {
                z.extend_from_slice(format!("-col {{{}", cs[0]).as_bytes());
                for c in &cs[1..] {
                    z.extend_from_slice(format!(" {c}").as_bytes());
                }
                z.extend_from_slice(b"} ");
            }
        }
        if near.phrases.len() > 1 {
            z.extend_from_slice(format!("-near {} ", near.n_near).as_bytes());
        }
        z.extend_from_slice(b"--");
        for &ip in &near.phrases {
            let ph = &e.phrases[ip];
            z.extend_from_slice(b" {");
            for (i, t) in ph.terms.iter().enumerate() {
                if i > 0 {
                    z.push(b' ');
                }
                let t0 = &t[0];
                z.extend_from_slice(cstr(&t0.term[..t0.n_query_term.min(t0.term.len())]));
                if t0.b_prefix {
                    z.push(b'*');
                }
            }
            z.push(b'}');
        }
    } else if node.e_type == FTS5_EOF {
        z.extend_from_slice(b"{}");
    } else {
        z.extend_from_slice(match node.e_type {
            FTS5_AND => b"AND".as_slice(),
            FTS5_NOT => b"NOT",
            _ => b"OR",
        });
        for &c in &node.children {
            z.extend_from_slice(b" [");
            z.extend_from_slice(&print_tcl(e, nearset_cmd, &e.nodes[c]));
            z.push(b']');
        }
    }
    z
}

/// `fts5ExprPrint`
fn print(cfg: &Fts5Config, e: &Fts5Expr, node: &Node) -> Vec<u8> {
    let mut z = Vec::new();
    if node.e_type == FTS5_EOF {
        return b"\"\"".to_vec();
    }
    if node.e_type == FTS5_STRING || node.e_type == FTS5_TERM {
        let near = node.near.as_ref().expect("a nearset");
        if let Some(cs) = &near.colset {
            if cs.len() > 1 {
                z.push(b'{');
            }
            for (ii, &c) in cs.iter().enumerate() {
                z.extend_from_slice(cstr(&cfg.cols[c as usize]));
                if ii + 1 != cs.len() {
                    z.push(b' ');
                }
            }
            z.extend_from_slice(if cs.len() > 1 { b"} : " } else { b" : " });
        }
        if near.phrases.len() > 1 {
            z.extend_from_slice(b"NEAR(");
        }
        for (i, &ip) in near.phrases.iter().enumerate() {
            if i != 0 {
                z.push(b' ');
            }
            for (it, t) in e.phrases[ip].terms.iter().enumerate() {
                if it != 0 {
                    z.extend_from_slice(b" + ");
                }
                z.extend_from_slice(&term_print(t));
            }
        }
        if near.phrases.len() > 1 {
            z.extend_from_slice(format!(", {})", near.n_near).as_bytes());
        }
    } else {
        let op: &[u8] = match node.e_type {
            FTS5_AND => b" AND ",
            FTS5_NOT => b" NOT ",
            _ => b" OR ",
        };
        for (i, &c) in node.children.iter().enumerate() {
            let child = &e.nodes[c];
            let b = child.e_type != FTS5_STRING
                && child.e_type != FTS5_TERM
                && child.e_type != FTS5_EOF;
            if i != 0 {
                z.extend_from_slice(op);
            }
            if b {
                z.push(b'(');
            }
            z.extend_from_slice(&print(cfg, e, child));
            if b {
                z.push(b')');
            }
        }
    }
    z
}

/// `fts5ExprFunction`: `fts5_expr(EXPR, OPTIONS...)` and
/// `fts5_expr_tcl(EXPR, NEARSET-CMD, OPTIONS...)`.
fn expr_func(g: &Arc<Fts5Global>, ctx: &mut FuncContext<'_>, args: &mut [Mem], b_tcl: bool) {
    if args.is_empty() {
        let name = if b_tcl { "fts5_expr_tcl" } else { "fts5_expr" };
        ctx.result_error(format!("wrong number of arguments to function {name}").as_bytes());
        return;
    }
    let mut nearset_cmd = b"nearset".to_vec();
    let mut i_arg = 1;
    if b_tcl && args.len() > 1 {
        nearset_cmd = text(&mut args[1]).unwrap_or_default();
        i_arg = 2;
    }
    let mut cfg_args: Vec<Vec<u8>> = vec![Vec::new(), b"main".to_vec(), b"tbl".to_vec()];
    for a in &mut args[i_arg..] {
        cfg_args.push(text(a).unwrap_or_default());
    }
    let z_expr = text(&mut args[0]).unwrap_or_default();
    let mut cfg = match Fts5Config::parse(g.clone(), &cfg_args) {
        Ok(c) => c,
        Err(m) => {
            ctx.result_error(&m);
            return;
        }
    };
    let n_col = cfg.cols.len() as i32;
    match Fts5Expr::new(&mut cfg, false, n_col, &z_expr) {
        Ok(e) => {
            let root = &e.nodes[e.root];
            let z = if root.e_type == FTS5_EOF {
                Vec::new()
            } else if b_tcl {
                print_tcl(&e, &nearset_cmd, root)
            } else {
                print(&cfg, &e, root)
            };
            ctx.result_text(cstr(&z));
        }
        Err((_, Some(m))) => ctx.result_error(&m),
        Err((rc, None)) => ctx.result_error_code(rc),
    }
}

/// `fts5ExprIsAlnum`
fn isalnum_func(ctx: &mut FuncContext<'_>, args: &mut [Mem]) {
    if args.len() != 1 {
        ctx.result_error(b"wrong number of arguments to function fts5_isalnum");
        return;
    }
    let mut a = [0u8; 32];
    super::unicode::cat_parse(b"L*", &mut a);
    super::unicode::cat_parse(b"N*", &mut a);
    super::unicode::cat_parse(b"Co", &mut a);
    let code = args[0].int_value() as i32;
    ctx.result_int(i64::from(a[super::unicode::category(code as u32)]));
}

/// `fts5ExprFold`
fn fold_func(ctx: &mut FuncContext<'_>, args: &mut [Mem]) {
    if args.len() != 1 && args.len() != 2 {
        ctx.result_error(b"wrong number of arguments to function fts5_fold");
        return;
    }
    let code = args[0].int_value() as i32;
    let remove = if args.len() == 2 {
        args[1].int_value() as i32
    } else {
        0
    };
    ctx.result_int(i64::from(super::unicode::fold(code, remove)));
}

/// The `fts5_structure` eponymous table (`fts5structure_module`).
struct StructModule;
struct StructTab;
#[derive(Default)]
struct StructCsr {
    rows: Vec<debug::StructRow>,
    i: usize,
}

impl Module for StructModule {
    fn connect(&self, db: &mut Connection, _args: &[Vec<u8>]) -> VtabResult<Box<dyn VTab>> {
        let rc = db.declare_vtab(
            "CREATE TABLE xyz(level, segment, merge, segid, leaf1, leaf2, loc1, loc2, \
npgtombstone, nentrytombstone, nentry, struct HIDDEN);",
        );
        if rc != ErrorCode::OK {
            return Err(VtabError::code(rc));
        }
        Ok(Box::new(StructTab))
    }
    fn create_kind(&self) -> CreateKind {
        CreateKind::EponymousOnly
    }
}

impl VTab for StructTab {
    /// `fts5structBestIndexMethod`: a `struct=?` constraint is needed.
    fn best_index(&mut self, p: &mut IndexInfo) -> VtabResult<()> {
        p.estimated_cost = 100.0;
        p.estimated_rows = 100;
        p.idx_num = 0;
        for i in 0..p.constraints.len() {
            let c = &p.constraints[i];
            if c.usable && c.op == op::EQ && c.i_column == 11 {
                p.usage[i].omit = true;
                p.usage[i].argv_index = 1;
                return Ok(());
            }
        }
        Err(VtabError::code(ErrorCode::CONSTRAINT))
    }

    fn open(&mut self) -> VtabResult<Box<dyn VTabCursor>> {
        Ok(Box::<StructCsr>::default())
    }
}

impl VTabCursor for StructCsr {
    fn filter(
        &mut self,
        _db: &mut Connection,
        _n: i32,
        _s: Option<&[u8]>,
        args: &mut [Mem],
    ) -> VtabResult<()> {
        let blob = args[0].value_blob().map(<[u8]>::to_vec).unwrap_or_default();
        self.rows.clear();
        self.i = 0;
        self.rows = debug::structure_rows(&blob).map_err(VtabError::code)?;
        Ok(())
    }
    fn next(&mut self, _db: &mut Connection) -> VtabResult<()> {
        self.i += 1;
        Ok(())
    }
    fn eof(&self) -> bool {
        self.i >= self.rows.len()
    }
    fn column(
        &mut self,
        _db: &mut Connection,
        ctx: &mut FuncContext<'_>,
        i: i32,
    ) -> VtabResult<()> {
        if let Some(v) = usize::try_from(i)
            .ok()
            .and_then(|i| self.rows[self.i].get(i))
        {
            ctx.result_int(*v);
        }
        Ok(())
    }
    fn rowid(&mut self, _db: &mut Connection) -> VtabResult<i64> {
        // (C counts from 1.)
        Ok(self.i as i64 + 1)
    }
}

/// Register the debugging functions and the `fts5_structure` table on
/// `db`, whose FTS5 is `g` (what a C build with `SQLITE_FTS5_DEBUG` has),
/// in C's order: those of `sqlite3Fts5IndexInit`, then those of
/// `sqlite3Fts5ExprInit`.
pub fn register_debug_functions(db: &mut Connection, g: &Arc<Fts5Global>) -> ErrorCode {
    let rc = register_index_debug(db);
    if rc != ErrorCode::OK {
        return rc;
    }
    register_expr_debug(db, g)
}

type F = fn(&mut FuncContext<'_>, &mut [Mem]);

fn scalar(f: F) -> FuncImpl {
    FuncImpl::Scalar(Arc::new(f))
}

/// `sqlite3Fts5IndexInit` of a debugging build: `fts5_decode()`,
/// `fts5_decode_none()`, `fts5_rowid()` and the `fts5_structure` table.
pub(crate) fn register_index_debug(db: &mut Connection) -> ErrorCode {
    let funcs: Vec<(&str, i32, FuncImpl)> = vec![
        (
            "fts5_decode",
            2,
            FuncImpl::Scalar(Arc::new(|c: &mut FuncContext<'_>, a: &mut [Mem]| {
                decode_func(c, a, false)
            })),
        ),
        (
            "fts5_decode_none",
            2,
            FuncImpl::Scalar(Arc::new(|c: &mut FuncContext<'_>, a: &mut [Mem]| {
                decode_func(c, a, true)
            })),
        ),
        ("fts5_rowid", -1, scalar(rowid_func)),
    ];
    for (name, n, f) in funcs {
        if let Err(rc) = db.create_function(name, n, 1, f, false) {
            return rc;
        }
    }
    db.create_module("fts5_structure", Some(Arc::new(StructModule)))
}

/// `sqlite3Fts5ExprInit` of a debugging build: `fts5_expr()`,
/// `fts5_expr_tcl()`, `fts5_isalnum()` and `fts5_fold()`.
pub(crate) fn register_expr_debug(db: &mut Connection, g: &Arc<Fts5Global>) -> ErrorCode {
    let mut funcs: Vec<(&str, i32, FuncImpl)> = Vec::new();
    for (b_tcl, name) in [(false, "fts5_expr"), (true, "fts5_expr_tcl")] {
        let g = g.clone();
        funcs.push((
            name,
            -1,
            FuncImpl::Scalar(Arc::new(move |c: &mut FuncContext<'_>, a: &mut [Mem]| {
                expr_func(&g, c, a, b_tcl)
            })),
        ));
    }
    funcs.push(("fts5_isalnum", -1, scalar(isalnum_func)));
    funcs.push(("fts5_fold", -1, scalar(fold_func)));
    for (name, n, f) in funcs {
        if let Err(rc) = db.create_function(name, n, 1, f, false) {
            return rc;
        }
    }
    ErrorCode::OK
}
