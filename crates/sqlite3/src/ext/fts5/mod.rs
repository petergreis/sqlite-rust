//! FTS5, the full-text search extension (`ext/fts5`).
//!
//! C compiles it in with `SQLITE_ENABLE_FTS5`; here [`init`] registers it
//! on a connection (`sqlite3Fts5Init`) and returns its [`Fts5Global`],
//! through which an application adds tokenizers and auxiliary functions
//! (C's `fts5_api`).
//!
//! | C | Rust |
//! |---|---|
//! | `fts5_buffer.c`, `fts5_varint.c` | this module (buffers are `Vec<u8>`) |
//! | `fts5_unicode2.c` | `unicode.rs`, `unicode_tables.rs` |
//! | `fts5_tokenize.c` | `tokenize.rs` |
//! | `fts5_config.c` | `config.rs` |

use std::sync::{Arc, Mutex, MutexGuard};

use crate::error::ErrorCode;

mod auxfunc;
mod config;
mod debug;
mod expr;
mod hash;
mod index;
mod main;
mod storage;
mod tokenize;
pub(crate) mod unicode;
mod unicode_tables;
mod vocab;

pub use main::{AuxFunction, AuxResult, Fts5Context, PhraseIter};

/// The value of `fts5_source_id()`.
pub(crate) const SOURCE_ID: &str =
    "fts5: 2026-10-16 14:45:20 555e07ef33f69a0957d24d8e555b702464a131d6f1607f4c3c1e4551e8e6ca76";

/// `FTS5_TOKENIZE_QUERY`: the text is a query.
pub const TOKENIZE_QUERY: i32 = 0x0001;
/// `FTS5_TOKENIZE_PREFIX`: the query term is a prefix.
pub const TOKENIZE_PREFIX: i32 = 0x0002;
/// `FTS5_TOKENIZE_DOCUMENT`: the text is a document being written.
pub const TOKENIZE_DOCUMENT: i32 = 0x0004;
/// `FTS5_TOKENIZE_AUX`: the text is tokenized for an auxiliary function.
pub const TOKENIZE_AUX: i32 = 0x0008;
/// `FTS5_TOKEN_COLOCATED`: the token is at the same position as the one
/// before (a synonym).
pub const TOKEN_COLOCATED: i32 = 0x0001;

/// `FTS5_PATTERN_NONE`
pub const PATTERN_NONE: i32 = 0;
/// `FTS5_PATTERN_LIKE`: the tokenizer can answer LIKE.
pub const PATTERN_LIKE: i32 = 65;
/// `FTS5_PATTERN_GLOB`: the tokenizer can answer GLOB.
pub const PATTERN_GLOB: i32 = 66;

/// The callback a tokenizer calls for each token: flags
/// ([`TOKEN_COLOCATED`]), the token, and its start and end byte offsets
/// in the text.  A result other than `SQLITE_OK` stops the tokenizer,
/// which returns it (`SQLITE_DONE` is often turned into `SQLITE_OK`).
pub type TokenFn<'a> = dyn FnMut(i32, &[u8], i32, i32) -> ErrorCode + 'a;

/// A tokenizer instance (C's `Fts5Tokenizer` with `fts5_tokenizer_v2`).
pub trait Tokenizer: Send {
    /// `xTokenize`: split `text` into tokens.  `flags` is one of the
    /// `TOKENIZE_*` values; `locale` is the locale the text was given
    /// with, if any.
    fn tokenize(
        &mut self,
        flags: i32,
        text: &[u8],
        locale: Option<&[u8]>,
        x_token: &mut TokenFn<'_>,
    ) -> ErrorCode;

    /// `sqlite3Fts5TokenizerPattern`: whether the tokens can answer LIKE
    /// or GLOB patterns (only `trigram` can).
    fn pattern(&self) -> i32 {
        PATTERN_NONE
    }
}

/// A kind of tokenizer, which makes instances from arguments (`xCreate`
/// of `fts5_tokenizer_v2`, with its user data).
pub trait TokenizerModule: Send + Sync {
    /// `xCreate`: a tokenizer for the arguments of a `tokenize=` option
    /// (after the name).  `global` gives access to the other tokenizers,
    /// as `porter` needs.
    fn create(
        &self,
        global: &Fts5Global,
        args: &[Vec<u8>],
    ) -> Result<Box<dyn Tokenizer>, ErrorCode>;
}

/// A registered tokenizer (`Fts5TokenizerModule`).
struct TokenizerEntry {
    name: Vec<u8>,
    module: Arc<dyn TokenizerModule>,
}

/// The registries of a connection's FTS5 (the rest of `Fts5Global`).
#[derive(Default)]
struct GlobalInner {
    /// In the order made; the first is the default.
    tokenizers: Vec<TokenizerEntry>,
    /// `pAux`: the auxiliary functions, in the order made.
    aux: Vec<Arc<main::AuxEntry>>,
    /// `pCsr`: the open cursors, newest first.
    cursors: Vec<main::CsrEntry>,
    /// `iNextId`
    next_id: i64,
    /// For the ids of auxiliary functions.
    next_aux: usize,
}

/// `Fts5Global`: FTS5 on one connection, and its `fts5_api`.
pub struct Fts5Global {
    inner: Mutex<GlobalInner>,
    /// `aLocaleHdr`: the random header of `fts5_locale()` values.
    pub(crate) locale_hdr: [u8; 16],
}

impl std::fmt::Debug for Fts5Global {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Fts5Global").finish_non_exhaustive()
    }
}

impl Fts5Global {
    fn new() -> Fts5Global {
        let mut hdr = [0u8; 16];
        crate::random::randomness(&mut hdr);
        let xor: [u32; 4] = [0xF924_976D, 0x1659_6E13, 0x7C80_BEAA, 0x9B03_A67F];
        for (i, x) in xor.iter().enumerate() {
            let v = u32::from_ne_bytes(hdr[4 * i..4 * i + 4].try_into().expect("4 bytes")) ^ x;
            hdr[4 * i..4 * i + 4].copy_from_slice(&v.to_ne_bytes());
        }
        Fts5Global {
            inner: Mutex::new(GlobalInner::default()),
            locale_hdr: hdr,
        }
    }

    fn lock(&self) -> MutexGuard<'_, GlobalInner> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// `xCreateTokenizer_v2`: register a tokenizer under `name`.  A later
    /// one of the same name hides an earlier one.
    pub fn create_tokenizer(&self, name: &str, module: Arc<dyn TokenizerModule>) -> ErrorCode {
        self.lock().tokenizers.push(TokenizerEntry {
            name: name.as_bytes().to_vec(),
            module,
        });
        ErrorCode::OK
    }

    /// `xFindTokenizer_v2` (`fts5LocateTokenizer`): the tokenizer called
    /// `name` (case-insensitively), or the default one for `None`.
    pub fn find_tokenizer(&self, name: Option<&[u8]>) -> Option<Arc<dyn TokenizerModule>> {
        let g = self.lock();
        match name {
            None => g.tokenizers.first().map(|t| t.module.clone()),
            Some(n) => g
                .tokenizers
                .iter()
                .rev()
                .find(|t| crate::util::strings::str_icmp(n, &t.name) == 0)
                .map(|t| t.module.clone()),
        }
    }
}

// ---------------------------------------------------------------------------
// fts5_buffer.c and fts5_varint.c
// ---------------------------------------------------------------------------

/// `sqlite3Fts5GetVarint`
pub(crate) fn get_varint(p: &[u8]) -> (u64, usize) {
    crate::util::varint::get_varint(p)
}

/// `sqlite3Fts5GetVarint32`: values that do not fit keep their low 31
/// bits.
pub(crate) fn get_varint32(p: &[u8]) -> (u32, usize) {
    let (v, n) = crate::util::varint::get_varint(p);
    if n <= 3 {
        (v as u32, n)
    } else {
        ((v as u32) & 0x7FFF_FFFF, n)
    }
}

/// `fts5FastGetVarint32`: the varint at `*i` (advanced past it).
pub(crate) fn fast_get_varint32(a: &[u8], i: &mut usize) -> u32 {
    let b = a.get(*i).copied().unwrap_or(0);
    if b & 0x80 == 0 {
        *i += 1;
        u32::from(b)
    } else {
        let (v, n) = get_varint32(&a[(*i).min(a.len())..]);
        *i += n;
        v
    }
}

/// `sqlite3Fts5GetVarintLen`
pub(crate) fn varint_len(v: u32) -> usize {
    if v < (1 << 7) {
        1
    } else if v < (1 << 14) {
        2
    } else if v < (1 << 21) {
        3
    } else if v < (1 << 28) {
        4
    } else {
        5
    }
}

/// `sqlite3Fts5BufferAppendVarint`
pub(crate) fn append_varint(buf: &mut Vec<u8>, v: i64) {
    crate::util::varint::push_varint(buf, v as u64);
}

/// `sqlite3Fts5PutVarint` into a slice: the number of bytes written.
pub(crate) fn put_varint(p: &mut [u8], v: u64) -> usize {
    crate::util::varint::put_varint(p, v)
}

/// `sqlite3Fts5Put32`
pub(crate) fn put32(a: &mut [u8], v: i32) {
    a[..4].copy_from_slice(&(v as u32).to_be_bytes());
}

/// `sqlite3Fts5Get32`
pub(crate) fn get32(a: &[u8]) -> i32 {
    u32::from_be_bytes([a[0], a[1], a[2], a[3]]) as i32
}

/// `FTS5_POS2COLUMN`
pub(crate) fn pos2column(pos: i64) -> i32 {
    ((pos >> 32) & 0x7FFF_FFFF) as i32
}

/// `FTS5_POS2OFFSET`
pub(crate) fn pos2offset(pos: i64) -> i32 {
    (pos & 0x7FFF_FFFF) as i32
}

/// `sqlite3Fts5PoslistNext64`: the next position of a position list
/// (`*off`, -1 at the end); true at the end.
pub(crate) fn poslist_next64(a: &[u8], i: &mut usize, off: &mut i64) -> bool {
    let n = a.len();
    if *i >= n {
        *off = -1;
        return true;
    }
    let mut j = *i;
    let mut v = fast_get_varint32(a, &mut j);
    if v <= 1 {
        if v == 0 {
            *i = j;
            return false;
        }
        v = fast_get_varint32(a, &mut j);
        let i_off = i64::from(v) << 32;
        v = fast_get_varint32(a, &mut j);
        if v < 2 {
            *off = -1;
            return true;
        }
        *off = i_off + i64::from((v - 2) & 0x7FFF_FFFF);
    } else {
        let cur = *off;
        *off = (cur & (0x7FFF_FFFFi64 << 32)) + ((cur + i64::from(v - 2)) & 0x7FFF_FFFF);
    }
    *i = j;
    false
}

/// `Fts5PoslistReader`: reads a position list.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct PoslistReader {
    pub(crate) i: usize,
    pub(crate) b_eof: bool,
    pub(crate) i_pos: i64,
}

impl PoslistReader {
    /// `sqlite3Fts5PoslistReaderInit`
    pub(crate) fn new(a: &[u8]) -> PoslistReader {
        let mut r = PoslistReader::default();
        r.next(a);
        r
    }

    /// `sqlite3Fts5PoslistReaderNext`: true at the end.
    pub(crate) fn next(&mut self, a: &[u8]) -> bool {
        if poslist_next64(a, &mut self.i, &mut self.i_pos) {
            self.b_eof = true;
        }
        self.b_eof
    }
}

/// `sqlite3Fts5PoslistSafeAppend`
pub(crate) fn poslist_safe_append(buf: &mut Vec<u8>, prev: &mut i64, pos: i64) {
    if pos >= *prev {
        let colmask = 0x7FFF_FFFFi64 << 32;
        if (pos & colmask) != (*prev & colmask) {
            buf.push(1);
            append_varint(buf, pos >> 32);
            *prev = pos & colmask;
        }
        append_varint(buf, (pos - *prev) + 2);
        *prev = pos;
    }
}

/// `Fts5PoslistWriter` with `sqlite3Fts5PoslistWriterAppend`.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct PoslistWriter {
    pub(crate) i_prev: i64,
}

impl PoslistWriter {
    pub(crate) fn append(&mut self, buf: &mut Vec<u8>, pos: i64) {
        poslist_safe_append(buf, &mut self.i_prev, pos);
    }
}

/// `sqlite3Fts5IsBareword`
pub(crate) fn is_bareword(t: u8) -> bool {
    t & 0x80 != 0 || t.is_ascii_alphanumeric() || t == b'_' || t == 0x1a
}

/// `Fts5Termset`: a set of (index, term) pairs.
#[derive(Debug, Default)]
pub(crate) struct Termset {
    set: std::collections::HashSet<(i32, Vec<u8>)>,
}

impl Termset {
    /// `sqlite3Fts5TermsetAdd`: whether the pair was already present.
    pub(crate) fn add(&mut self, idx: i32, term: &[u8]) -> bool {
        !self.set.insert((idx, term.to_vec()))
    }
}

/// `sqlite3_mprintf` for the FTS5 code.
pub(crate) fn mprintf(fmt: &[u8], args: &[crate::printf::Arg<'_>]) -> Vec<u8> {
    crate::printf::mprintf_internal(i64::MAX, fmt, args).unwrap_or_default()
}

pub use debug::register_debug_functions;

/// What `SELECT fts5(?1)` fills in when `?1` is bound to one with
/// [`crate::vdbe::Statement::bind_pointer`] and the type `"fts5_api_ptr"`:
/// the connection's FTS5 (C's `fts5_api` pointer, see [`api_from_db`]).
pub type ApiSlot = Mutex<Option<Arc<Fts5Global>>>;

/// `fts5_api_from_db()` of the FTS5 documentation: the FTS5 of `db`, from
/// `SELECT fts5(?1)`; the code of the statement if it fails, and `None`
/// if `fts5()` is not FTS5's.  `legacy` prepares it with
/// `sqlite3_prepare()` rather than `sqlite3_prepare_v2()`.
pub fn api_from_db(
    db: &mut crate::connection::Connection,
    legacy: bool,
) -> Result<Option<Arc<Fts5Global>>, ErrorCode> {
    let sql: &[u8] = b"SELECT fts5(?1)";
    let r = if legacy {
        db.prepare_legacy(sql)
    } else {
        db.prepare_v2(sql)
    };
    let mut st = match r {
        Ok((Some(st), _)) => st,
        Ok((None, _)) => return Ok(None),
        Err(rc) => return Err(rc),
    };
    let slot: Arc<ApiSlot> = Arc::new(Mutex::new(None));
    st.bind_pointer(db, 1, slot.clone(), "fts5_api_ptr");
    let _ = st.step(db);
    let rc = st.finalize(db);
    if rc != ErrorCode::OK {
        return Err(rc);
    }
    let g = slot
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take();
    Ok(g)
}

/// `sqlite3Fts5Init`: register FTS5 on `db`: the `fts5` and `fts5vocab`
/// modules, the built-in tokenizers and auxiliary functions, and the SQL
/// functions `fts5()`, `fts5_source_id()`, `fts5_locale()` and
/// `fts5_insttoken()`.  The returned object is the connection's
/// `fts5_api`.
pub fn init(db: &mut crate::connection::Connection) -> Result<Arc<Fts5Global>, ErrorCode> {
    init_with(db, false)
}

/// [`init`], with the debugging functions of [`register_debug_functions`]
/// too if `debug` (a C build with `SQLITE_FTS5_DEBUG`), registered in C's
/// order (which `PRAGMA function_list` shows).
pub fn init_with(
    db: &mut crate::connection::Connection,
    debug: bool,
) -> Result<Arc<Fts5Global>, ErrorCode> {
    let g = Arc::new(Fts5Global::new());
    let mut rc = main::register_module(db, &g);
    if rc == ErrorCode::OK && debug {
        rc = debug::register_index_debug(db);
    }
    if rc == ErrorCode::OK && debug {
        rc = debug::register_expr_debug(db, &g);
    }
    if rc == ErrorCode::OK {
        rc = auxfunc::register(db, &g);
    }
    if rc == ErrorCode::OK {
        g.create_tokenizer("unicode61", Arc::new(tokenize::Unicode61Module));
        g.create_tokenizer("ascii", Arc::new(tokenize::AsciiModule));
        g.create_tokenizer("trigram", Arc::new(tokenize::TrigramModule));
        g.create_tokenizer("porter", Arc::new(tokenize::PorterModule));
        rc = vocab::register(db, &g);
    }
    if rc == ErrorCode::OK {
        rc = main::register(db, &g);
    }
    if rc != ErrorCode::OK {
        return Err(rc);
    }
    Ok(g)
}
