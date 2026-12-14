//! FTS3 and FTS4 (`ext/fts3`): full-text search tables, their tokenizers,
//! the `fts4aux` and `fts3tokenize` tables, and the `fts3_tokenizer()`
//! function.
//!
//! [`init`] registers it all on a connection (C's `sqlite3Fts3Init`).
//! The tokenizer modules a connection knows (C's hash table of
//! `sqlite3_tokenizer_module` pointers) are kept in its [`Fts3Global`].
//!
//! `fts3_tokenizer()` hands out and takes back C pointers to tokenizer
//! modules as 8-byte blobs.  The port cannot do that; a module is
//! represented by a handle instead, the number (from 1) of the order in
//! which the process first saw it ([`module_handle`]), stored as 8
//! little-endian bytes.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use crate::connection::Connection;
use crate::error::ErrorCode;
use crate::utf::Encoding;
use crate::vdbe::func::{FuncContext, FuncImpl};
use crate::vdbe::Mem;

pub mod doclist;
pub(crate) mod eval;
pub(crate) mod expr;
pub mod fts4aux;
pub mod main;
pub(crate) mod snippet;
pub(crate) mod table;
pub mod term;
pub mod tokenize_vtab;
pub mod tokenizer;
pub mod unicode;
pub(crate) mod write;

use tokenizer::{Tokenizer, TokenizerModule};

/// Whether the interfaces C has only in test builds (`SQLITE_TEST`) are
/// on: the `fts3_tokenizer_test` and `fts3_exprtest` functions, the
/// `fts4term` table and the "nodesize=" and similar commands.
static TEST_INTERFACE: AtomicBool = AtomicBool::new(false);

/// Turn the test-build interfaces on or off, process-wide.  They are
/// registered on the connections [`init`] is called for while on.
pub fn set_test_interface(on: bool) {
    TEST_INTERFACE.store(on, Ordering::Relaxed);
}

/// Whether the test-build interfaces are on.
pub fn test_interface() -> bool {
    TEST_INTERFACE.load(Ordering::Relaxed)
}

pub use expr::set_enable_parentheses;

/// Whether the enhanced query syntax is on (see
/// [`set_enable_parentheses`]).
pub fn enable_parentheses() -> bool {
    expr::enable_parentheses()
}

/// The modules `fts3_tokenizer()` has given handles to, by handle - 1
/// (`None`: C's NULL pointer).
static HANDLES: Mutex<Vec<Option<Arc<dyn TokenizerModule>>>> = Mutex::new(Vec::new());

fn handles() -> MutexGuard<'static, Vec<Option<Arc<dyn TokenizerModule>>>> {
    HANDLES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn same(a: &Option<Arc<dyn TokenizerModule>>, b: &Option<Arc<dyn TokenizerModule>>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => Arc::as_ptr(x).cast::<()>() == Arc::as_ptr(y).cast::<()>(),
        _ => false,
    }
}

/// The handle of module `m` (`None`: a NULL pointer), given one the first
/// time it is seen.
pub fn module_handle(m: Option<&Arc<dyn TokenizerModule>>) -> i64 {
    let m = m.cloned();
    let mut h = handles();
    if let Some(i) = h.iter().position(|x| same(x, &m)) {
        return i as i64 + 1;
    }
    if h.len() < 1024 {
        h.push(m);
    }
    h.len() as i64
}

/// The module of handle `h`, if it is one.
pub fn module_from_handle(h: i64) -> Option<Arc<dyn TokenizerModule>> {
    let v = handles();
    if h >= 1 && h <= v.len() as i64 {
        v[h as usize - 1].clone()
    } else {
        None
    }
}

/// Forget the handles given out (for a test harness starting afresh).
pub fn reset_handles() {
    handles().clear();
}

/// A tokenizer and its module.
pub type TokenizerPair = (Arc<dyn TokenizerModule>, Box<dyn Tokenizer>);

/// The FTS3 of a connection: its tokenizer modules by name.
#[derive(Default)]
pub struct Fts3Global {
    tokenizers: Mutex<HashMap<Vec<u8>, Arc<dyn TokenizerModule>>>,
}

impl std::fmt::Debug for Fts3Global {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Fts3Global").finish_non_exhaustive()
    }
}

impl Fts3Global {
    fn map(&self) -> MutexGuard<'_, HashMap<Vec<u8>, Arc<dyn TokenizerModule>>> {
        self.tokenizers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The tokenizer module called `name`.
    pub fn find(&self, name: &[u8]) -> Option<Arc<dyn TokenizerModule>> {
        self.map().get(name).cloned()
    }

    /// Register module `m` as `name` (`None`: remove the name); the module
    /// it had.
    pub fn insert(
        &self,
        name: &[u8],
        m: Option<Arc<dyn TokenizerModule>>,
    ) -> Option<Arc<dyn TokenizerModule>> {
        let mut map = self.map();
        match m {
            Some(m) => map.insert(name.to_vec(), m),
            None => map.remove(name),
        }
    }

    /// `sqlite3Fts3InitTokenizer`: the tokenizer `arg` describes (a module
    /// name and its arguments, as after "tokenize=").
    pub fn init_tokenizer(&self, arg: &[u8]) -> Result<TokenizerPair, (ErrorCode, Vec<u8>)> {
        let arg = until_nul(arg);
        let (name, mut rest) = match next_token(arg, 0) {
            Some((s, n)) => (doclist::dequote(&arg[s..s + n]), s + n + 1),
            None => (Vec::new(), arg.len() + 1),
        };
        let Some(m) = self.find(&name) else {
            let mut msg = b"unknown tokenizer: ".to_vec();
            msg.extend_from_slice(&name);
            return Err((ErrorCode::ERROR, msg));
        };
        let mut args = Vec::new();
        while rest < arg.len() {
            let Some((s, n)) = next_token(arg, rest) else {
                break;
            };
            args.push(doclist::dequote(&arg[s..s + n]));
            rest = s + n + 1;
        }
        match m.create(&args) {
            Ok(t) => Ok((m, t)),
            Err(rc) => Err((rc, b"unknown tokenizer".to_vec())),
        }
    }
}

/// The bytes before the first NUL.
fn until_nul(z: &[u8]) -> &[u8] {
    &z[..z.iter().position(|&c| c == 0).unwrap_or(z.len())]
}

/// `sqlite3Fts3IsIdChar`
pub fn is_id_char(c: u8) -> bool {
    c & 0x80 != 0 || c == b'$' || c == b'_' || c.is_ascii_alphanumeric()
}

/// `sqlite3Fts3NextToken`: the next token of `z` from `i` (a quoted
/// string, a bracketed name or a run of id characters): its start and
/// length.
pub fn next_token(z: &[u8], i: usize) -> Option<(usize, usize)> {
    let at = |k: usize| z.get(k).copied().unwrap_or(0);
    let mut z1 = i;
    loop {
        let c = at(z1);
        match c {
            0 => return None,
            b'\'' | b'"' | b'`' => {
                let mut z2 = z1;
                loop {
                    z2 += 1;
                    if at(z2) == 0 {
                        break;
                    }
                    if at(z2) == c {
                        z2 += 1;
                        if at(z2) != c {
                            break;
                        }
                    }
                }
                return Some((z1, z2 - z1));
            }
            b'[' => {
                let mut z2 = z1 + 1;
                while at(z2) != 0 && at(z2) != b']' {
                    z2 += 1;
                }
                if at(z2) != 0 {
                    z2 += 1;
                }
                return Some((z1, z2 - z1));
            }
            _ => {
                if is_id_char(c) {
                    let mut z2 = z1 + 1;
                    while is_id_char(at(z2)) {
                        z2 += 1;
                    }
                    return Some((z1, z2 - z1));
                }
                z1 += 1;
            }
        }
    }
}

/// Append `src` to `out` as Tcl formats an element of a list (the first,
/// if `first`, where a leading `#` is quoted).
pub fn tcl_list_element(out: &mut Vec<u8>, src: &[u8], first: bool) {
    if !out.is_empty() {
        out.push(b' ');
    }
    if src.is_empty() {
        out.extend_from_slice(b"{}");
        return;
    }
    let is_space = |c: u8| matches!(c, b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r');
    let mut nesting: i32 = 0;
    let mut forbid_none = false;
    let mut require_escape = false;
    let mut prefer_escape = false;
    let mut prefer_brace = src[0] == b'#' && first;
    if src[0] == b'{' || src[0] == b'"' {
        forbid_none = true;
        prefer_brace = true;
    }
    let n = src.len();
    let mut i = 0;
    while i < n {
        let c = src[i];
        match c {
            b'{' => nesting += 1,
            b'}' => {
                if nesting < 1 {
                    require_escape = true;
                }
                nesting -= 1;
            }
            b']' | b'"' => {
                forbid_none = true;
                prefer_escape = true;
            }
            b'[' | b'$' | b';' => {
                forbid_none = true;
                prefer_brace = true;
            }
            b'\\' => {
                if i + 1 == n {
                    require_escape = true;
                } else if src[i + 1] == b'\n' {
                    require_escape = true;
                    i += 1;
                } else {
                    if matches!(src[i + 1], b'{' | b'}' | b'\\') {
                        i += 1;
                    }
                    forbid_none = true;
                    prefer_brace = true;
                }
            }
            _ => {
                if is_space(c) {
                    forbid_none = true;
                    prefer_brace = true;
                }
            }
        }
        i += 1;
    }
    if nesting != 0 {
        require_escape = true;
    }
    #[derive(PartialEq, Clone, Copy)]
    enum Conv {
        None,
        Brace,
        Escape,
        Mask,
    }
    let mut conv = if require_escape {
        Conv::Escape
    } else if forbid_none {
        if prefer_escape && !prefer_brace {
            Conv::Mask
        } else {
            Conv::Brace
        }
    } else {
        Conv::None
    };
    let mut s = src;
    if s[0] == b'#' && first {
        if conv == Conv::Escape {
            out.extend_from_slice(b"\\#");
            s = &s[1..];
        } else {
            conv = Conv::Brace;
        }
    }
    match conv {
        Conv::None => out.extend_from_slice(s),
        Conv::Brace => {
            out.push(b'{');
            out.extend_from_slice(s);
            out.push(b'}');
        }
        Conv::Escape | Conv::Mask => {
            for &c in s {
                match c {
                    b']' | b'[' | b'$' | b';' | b' ' | b'\\' | b'"' => {
                        out.push(b'\\');
                        out.push(c);
                    }
                    b'{' | b'}' => {
                        if conv == Conv::Escape {
                            out.push(b'\\');
                        }
                        out.push(c);
                    }
                    0x0c => out.extend_from_slice(b"\\f"),
                    b'\n' => out.extend_from_slice(b"\\n"),
                    b'\r' => out.extend_from_slice(b"\\r"),
                    b'\t' => out.extend_from_slice(b"\\t"),
                    0x0b => out.extend_from_slice(b"\\v"),
                    _ => out.push(c),
                }
            }
        }
    }
}

/// `SQLITE_DBCONFIG_ENABLE_FTS3_TOKENIZER`'s connection flag.
const FTS3_TOKENIZER_FLAG: u64 = 0x0040_0000;

/// `fts3TokenizerEnabled`
fn tokenizer_enabled(ctx: &FuncContext<'_>) -> bool {
    ctx.db()
        .is_some_and(|db| db.flags & FTS3_TOKENIZER_FLAG != 0)
}

/// `fts3TokenizerFunc`: `fts3_tokenizer(NAME)` and
/// `fts3_tokenizer(NAME, HANDLE)`.
fn tokenizer_func(g: &Fts3Global, ctx: &mut FuncContext<'_>, argv: &mut [Mem]) {
    let name = argv[0].value_text(Encoding::Utf8).map(<[u8]>::to_vec);
    let ptr: Option<Arc<dyn TokenizerModule>>;
    if argv.len() == 2 {
        if tokenizer_enabled(ctx) || argv[1].value_frombind() {
            let n = argv[1].value_bytes(Encoding::Utf8);
            if name.is_none() || n != 8 {
                ctx.result_error(b"argument type mismatch");
                return;
            }
            let b = argv[1].value_blob().map(<[u8]>::to_vec).unwrap_or_default();
            let mut h = [0u8; 8];
            h.copy_from_slice(&b[..8]);
            ptr = module_from_handle(i64::from_le_bytes(h));
            let name = name.unwrap_or_default();
            let old = g.insert(until_nul(&name), ptr.clone());
            if same(&old, &ptr) {
                ctx.result_error(b"out of memory");
            }
        } else {
            ctx.result_error(b"fts3tokenize disabled");
            return;
        }
    } else {
        ptr = name.as_deref().and_then(|n| g.find(n));
        if ptr.is_none() {
            let mut msg = b"unknown tokenizer: ".to_vec();
            msg.extend_from_slice(name.as_deref().map(until_nul).unwrap_or(b""));
            ctx.result_error(&msg);
            return;
        }
    }
    if tokenizer_enabled(ctx) || argv[0].value_frombind() {
        let h = module_handle(ptr.as_ref());
        ctx.result_blob(&h.to_le_bytes());
    }
}

/// `testFunc`: `fts3_tokenizer_test(NAME, ARGS..., INPUT)`, the tokens
/// of INPUT as a Tcl list of position, token and input text.
fn tokenizer_test_func(g: &Fts3Global, ctx: &mut FuncContext<'_>, argv: &mut [Mem]) {
    let argc = argv.len();
    if argc < 2 {
        ctx.result_error(b"insufficient arguments");
        return;
    }
    let name = argv[0]
        .value_text(Encoding::Utf8)
        .map(<[u8]>::to_vec)
        .unwrap_or_default();
    let input = argv[argc - 1]
        .value_text(Encoding::Utf8)
        .map(<[u8]>::to_vec)
        .unwrap_or_default();
    let Some(m) = g.find(&name) else {
        let mut msg = b"unknown tokenizer: ".to_vec();
        msg.extend_from_slice(until_nul(&name));
        ctx.result_error(&msg);
        return;
    };
    let mut args = Vec::new();
    for a in argv.iter_mut().take(argc - 1).skip(1) {
        args.push(
            a.value_text(Encoding::Utf8)
                .map(<[u8]>::to_vec)
                .unwrap_or_default(),
        );
    }
    let Ok(tok) = m.create(&args) else {
        ctx.result_error(b"error in xCreate()");
        return;
    };
    let Ok(mut c) = tokenizer::open_tokenizer(&*m, &*tok, 0, &input) else {
        ctx.result_error(b"error in xOpen()");
        return;
    };
    let mut out = Vec::new();
    while let Ok(Some(t)) = c.next() {
        let first = out.is_empty();
        tcl_list_element(&mut out, t.pos.to_string().as_bytes(), first);
        tcl_list_element(&mut out, t.text, false);
        let (s, e) = (t.start.max(0) as usize, t.end.max(0) as usize);
        let txt = input.get(s..e.min(input.len()).max(s)).unwrap_or(b"");
        tcl_list_element(&mut out, txt, false);
    }
    ctx.result_text(&out);
}

/// `intTestFunc`: `fts3_tokenizer_internal_test()`, which checks the
/// query and registration interfaces of `fts3_tokenizer()`.
fn tokenizer_internal_test_func(g: &Fts3Global, ctx: &mut FuncContext<'_>) {
    // queryTokenizer(db, "simple"), queryTokenizer(db, "nosuchtokenizer")
    if let Some(m) = g.find(b"simple") {
        module_handle(Some(&m));
    }
    if tokenizer_enabled(ctx) {
        // registerTokenizer(db, "nosuchtokenizer", simple)
        if let Some(m) = g.find(b"simple") {
            module_handle(Some(&m));
            g.insert(b"nosuchtokenizer", Some(m));
        }
    }
    ctx.result_text(b"ok");
}

/// `fts3ExprTestCommon`: `fts3_exprtest(TOKENIZER, EXPR, COL...)`, the
/// parse tree of EXPR as text.
fn expr_test(g: &Fts3Global, rebalance: bool, ctx: &mut FuncContext<'_>, argv: &mut [Mem]) {
    if argv.len() < 3 {
        ctx.result_error(b"Usage: fts3_exprtest(tokenizer, expr, col1, ...");
        return;
    }
    let ztok = argv[0]
        .value_text(Encoding::Utf8)
        .map(<[u8]>::to_vec)
        .unwrap_or_default();
    let (m, tok) = match g.init_tokenizer(&ztok) {
        Ok(x) => x,
        Err((rc, msg)) => {
            if rc == ErrorCode::NOMEM {
                ctx.result_error_nomem();
            } else {
                ctx.result_error(&msg);
            }
            return;
        }
    };
    let zexpr = argv[1].value_text(Encoding::Utf8).map(<[u8]>::to_vec);
    let cols: Vec<Vec<u8>> = argv[2..]
        .iter_mut()
        .map(|a| {
            a.value_text(Encoding::Utf8)
                .map(<[u8]>::to_vec)
                .unwrap_or_default()
        })
        .collect();
    let n_col = cols.len() as i32;
    let a = expr::ParseArgs {
        module: &*m,
        tokenizer: &*tok,
        i_langid: 0,
        cols: &cols,
        b_fts4: false,
        i_default_col: n_col,
    };
    let r: Result<Option<expr::Expr>, ErrorCode> = match &zexpr {
        None => Ok(None),
        Some(z) => {
            if rebalance {
                expr::parse(&a, z).map(Some).map_err(|e| match e {
                    expr::ParseError::Code(c) => c,
                    expr::ParseError::Msg(_) => ErrorCode::ERROR,
                })
            } else {
                expr::parse_unbalanced(&a, z).map(Some)
            }
        }
    };
    match r {
        Ok(e) => {
            if e.as_ref().is_some_and(expr::too_deep) {
                ctx.result_error(b"Expression nested too deep");
            } else {
                let s = match &e {
                    Some(e) => expr::to_string(e, e.root, Vec::new()),
                    None => Vec::new(),
                };
                ctx.result_text(&s);
            }
        }
        Err(ErrorCode::NOMEM) => ctx.result_error_nomem(),
        Err(_) => ctx.result_error(b"Error parsing expression"),
    }
}

type ModuleArc = Arc<dyn TokenizerModule>;

/// The built-in tokenizer modules: one object each for the process, as
/// C's are static (so `fts3_tokenizer()` gives the same handle on every
/// connection).
fn builtin_modules() -> (ModuleArc, ModuleArc, ModuleArc) {
    static M: std::sync::OnceLock<(ModuleArc, ModuleArc, ModuleArc)> = std::sync::OnceLock::new();
    M.get_or_init(|| {
        (
            Arc::new(tokenizer::SimpleModule),
            Arc::new(tokenizer::PorterModule),
            Arc::new(tokenizer::UnicodeModule),
        )
    })
    .clone()
}

/// A scalar function of `g`.
fn gfunc(
    g: &Arc<Fts3Global>,
    f: impl Fn(&Fts3Global, &mut FuncContext<'_>, &mut [Mem]) + Send + Sync + 'static,
) -> FuncImpl {
    let g = g.clone();
    FuncImpl::Scalar(Arc::new(
        move |ctx: &mut FuncContext<'_>, argv: &mut [Mem]| f(&g, ctx, argv),
    ))
}

/// `SQLITE_DIRECTONLY`
const DIRECTONLY: u32 = 0x0008_0000;

/// `sqlite3Fts3Init`: register the `fts3`, `fts4`, `fts4aux` and
/// `fts3tokenize` modules, the built-in tokenizers, and the functions on
/// `db`.
pub fn init(db: &mut Connection) -> Result<Arc<Fts3Global>, ErrorCode> {
    let g = Arc::new(Fts3Global::default());
    if test_interface() {
        term::init(db)?;
    }
    fts4aux::init(db)?;
    let (simple, porter, unicode) = builtin_modules();
    g.insert(b"simple", Some(simple));
    g.insert(b"porter", Some(porter));
    g.insert(b"unicode61", Some(unicode));
    let any = 1 | DIRECTONLY;
    if test_interface() {
        db.create_function(
            "fts3_exprtest",
            -1,
            1,
            gfunc(&g, |g, c, a| expr_test(g, false, c, a)),
            false,
        )?;
        db.create_function(
            "fts3_exprtest_rebalance",
            -1,
            1,
            gfunc(&g, |g, c, a| expr_test(g, true, c, a)),
            false,
        )?;
    }
    db.create_function("fts3_tokenizer", 1, any, gfunc(&g, tokenizer_func), false)?;
    db.create_function("fts3_tokenizer", 2, any, gfunc(&g, tokenizer_func), false)?;
    if test_interface() {
        db.create_function(
            "fts3_tokenizer_test",
            -1,
            any,
            gfunc(&g, tokenizer_test_func),
            false,
        )?;
        db.create_function(
            "fts3_tokenizer_internal_test",
            0,
            any,
            gfunc(&g, |g, c, _| tokenizer_internal_test_func(g, c)),
            false,
        )?;
    }
    crate::sql::func::overload_function(db, "snippet", -1);
    crate::sql::func::overload_function(db, "offsets", 1);
    crate::sql::func::overload_function(db, "matchinfo", 1);
    crate::sql::func::overload_function(db, "matchinfo", 2);
    crate::sql::func::overload_function(db, "optimize", 1);
    let m = Arc::new(main::Fts3Module { global: g.clone() });
    let rc = db.create_module("fts3", Some(m.clone()));
    if rc != ErrorCode::OK {
        return Err(rc);
    }
    let rc = db.create_module("fts4", Some(m));
    if rc != ErrorCode::OK {
        return Err(rc);
    }
    tokenize_vtab::init(db, &g)?;
    Ok(g)
}
