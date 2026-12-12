//! `fts5_config.c`: the options of an FTS5 table, from its CREATE VIRTUAL
//! TABLE arguments and its `%_config` table.

use std::sync::Arc;

use super::{is_bareword, mprintf, Fts5Global, TokenFn, Tokenizer};
use crate::connection::Connection;
use crate::error::ErrorCode;
use crate::printf::Arg;
use crate::util::strings::{str_icmp, strnicmp};
use crate::vdbe::mem::datatype;
use crate::vdbe::Mem;

/// `FTS5_DEFAULT_PAGE_SIZE`
const DEFAULT_PAGE_SIZE: i32 = 4050;
/// `FTS5_DEFAULT_AUTOMERGE`
const DEFAULT_AUTOMERGE: i32 = 4;
/// `FTS5_DEFAULT_USERMERGE`
const DEFAULT_USERMERGE: i32 = 4;
/// `FTS5_DEFAULT_CRISISMERGE`
const DEFAULT_CRISISMERGE: i32 = 16;
/// `FTS5_DEFAULT_HASHSIZE`
const DEFAULT_HASHSIZE: i32 = 1024 * 1024;
/// `FTS5_DEFAULT_DELETE_AUTOMERGE`
const DEFAULT_DELETE_AUTOMERGE: i32 = 10;
/// `FTS5_MAX_PAGE_SIZE`
const MAX_PAGE_SIZE: i32 = 64 * 1024;
/// `FTS5_MAX_PREFIX_INDEXES`
const MAX_PREFIX_INDEXES: usize = 31;
/// `FTS5_MAX_SEGMENT`
pub(crate) const MAX_SEGMENT: i32 = 2000;

/// `FTS5_CURRENT_VERSION`
pub(crate) const CURRENT_VERSION: i32 = 4;
/// `FTS5_CURRENT_VERSION_SECUREDELETE`
pub(crate) const CURRENT_VERSION_SECUREDELETE: i32 = 5;

/// `FTS5_CONTENT_NORMAL`
pub(crate) const CONTENT_NORMAL: i32 = 0;
/// `FTS5_CONTENT_NONE`
pub(crate) const CONTENT_NONE: i32 = 1;
/// `FTS5_CONTENT_EXTERNAL`
pub(crate) const CONTENT_EXTERNAL: i32 = 2;
/// `FTS5_CONTENT_UNINDEXED`
pub(crate) const CONTENT_UNINDEXED: i32 = 3;

/// `FTS5_DETAIL_FULL`
pub(crate) const DETAIL_FULL: i32 = 0;
/// `FTS5_DETAIL_NONE`
pub(crate) const DETAIL_NONE: i32 = 1;
/// `FTS5_DETAIL_COLUMNS`
pub(crate) const DETAIL_COLUMNS: i32 = 2;

/// `FTS5_RANK_NAME`
pub(crate) const RANK_NAME: &[u8] = b"rank";
/// `FTS5_ROWID_NAME`
pub(crate) const ROWID_NAME: &[u8] = b"rowid";

/// The byte at `i`, or 0 past the end (C's NUL).
fn at(z: &[u8], i: usize) -> u8 {
    z.get(i).copied().unwrap_or(0)
}

/// The callback of [`Fts5Config::tokenize_with`].
pub(crate) type ConfigTokenFn<'a> =
    dyn FnMut(&mut Fts5Config, i32, &[u8], i32, i32) -> ErrorCode + 'a;

/// `Fts5TokenizerConfig`
#[derive(Default)]
pub(crate) struct TokenizerConfig {
    /// `pTok`: the tokenizer, made when first needed.
    pub(crate) tok: Option<Box<dyn Tokenizer>>,
    /// `azArg`: the `tokenize=` arguments, the tokenizer's name first.
    pub(crate) args: Option<Vec<Vec<u8>>>,
    /// `ePattern`
    pub(crate) pattern: i32,
    /// `pLocale`: the locale of the text being tokenized.
    pub(crate) locale: Option<Vec<u8>>,
}

/// `Fts5Config`
pub(crate) struct Fts5Config {
    pub(crate) global: Arc<Fts5Global>,
    pub(crate) z_db: Vec<u8>,
    pub(crate) z_name: Vec<u8>,
    /// `azCol`
    pub(crate) cols: Vec<Vec<u8>>,
    /// `abUnindexed`
    pub(crate) unindexed: Vec<bool>,
    /// `aPrefix`
    pub(crate) prefix: Vec<i32>,
    pub(crate) e_content: i32,
    pub(crate) b_contentless_delete: bool,
    pub(crate) b_contentless_unindexed: bool,
    pub(crate) z_content: Option<Vec<u8>>,
    pub(crate) z_content_rowid: Vec<u8>,
    /// Whether a `content_rowid=` option was given.
    z_content_rowid_set: bool,
    pub(crate) b_columnsize: bool,
    pub(crate) b_tokendata: bool,
    pub(crate) b_locale: bool,
    pub(crate) e_detail: i32,
    pub(crate) z_content_exprlist: Vec<u8>,
    pub(crate) t: TokenizerConfig,
    pub(crate) b_lock: bool,

    pub(crate) i_version: i32,
    pub(crate) i_cookie: i32,
    pub(crate) pgsz: i32,
    pub(crate) n_automerge: i32,
    pub(crate) n_crisis_merge: i32,
    pub(crate) n_usermerge: i32,
    pub(crate) n_hash_size: i32,
    pub(crate) z_rank: Option<Vec<u8>>,
    pub(crate) z_rank_args: Option<Vec<u8>>,
    pub(crate) b_secure_delete: bool,
    pub(crate) n_delete_merge: i32,
    pub(crate) b_prefix_insttoken: bool,

    /// Whether `pzErrmsg` is set: [`Fts5Config::errmsg`] then keeps the
    /// message of `sqlite3Fts5ConfigErrmsg`.
    pub(crate) capture_err: bool,
    /// The message kept while `capture_err` is set.
    pub(crate) errmsg: Option<Vec<u8>>,
}

impl std::fmt::Debug for Fts5Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Fts5Config")
            .field("name", &String::from_utf8_lossy(&self.z_name))
            .finish_non_exhaustive()
    }
}

/// `fts5ConfigSkipWhitespace`
fn skip_ws(z: &[u8], p: Option<usize>) -> Option<usize> {
    let mut p = p?;
    while at(z, p) == b' ' {
        p += 1;
    }
    Some(p)
}

/// `fts5ConfigSkipBareword`
fn skip_bareword(z: &[u8], p: usize) -> Option<usize> {
    let mut i = p;
    while at(z, i) != 0 && is_bareword(at(z, i)) {
        i += 1;
    }
    (i != p).then_some(i)
}

/// `fts5ConfigSkipLiteral`
fn skip_literal(z: &[u8], p_in: usize) -> Option<usize> {
    let mut p = p_in;
    match at(z, p) {
        b'n' | b'N' => {
            if strnicmp(Some(b"null"), Some(&z[p..]), 4) == 0 {
                Some(p + 4)
            } else {
                None
            }
        }
        b'x' | b'X' => {
            p += 1;
            if at(z, p) == b'\'' {
                p += 1;
                while at(z, p).is_ascii_hexdigit() {
                    p += 1;
                }
                if at(z, p) == b'\'' && (p - p_in) % 2 == 0 {
                    Some(p + 1)
                } else {
                    None
                }
            } else {
                None
            }
        }
        b'\'' => {
            p += 1;
            loop {
                if at(z, p) == b'\'' {
                    p += 1;
                    if at(z, p) != b'\'' {
                        break;
                    }
                }
                p += 1;
                if at(z, p) == 0 {
                    return None;
                }
            }
            Some(p)
        }
        _ => {
            if at(z, p) == b'+' || at(z, p) == b'-' {
                p += 1;
            }
            while at(z, p).is_ascii_digit() {
                p += 1;
            }
            if at(z, p) == b'.' && at(z, p + 1).is_ascii_digit() {
                p += 2;
                while at(z, p).is_ascii_digit() {
                    p += 1;
                }
            }
            (p != p_in).then_some(p)
        }
    }
}

/// `fts5Dequote`: the unquoted text of the quoted string at the start of
/// `z`, and the index just after the closing quote.
fn dequote_at(z: &[u8]) -> (Vec<u8>, usize) {
    let mut q = z[0];
    if q == b'[' {
        q = b']';
    }
    let mut out = Vec::new();
    let mut i = 1;
    while at(z, i) != 0 {
        if z[i] == q {
            if at(z, i + 1) != q {
                i += 1;
                break;
            }
            i += 2;
            out.push(q);
        } else {
            out.push(z[i]);
            i += 1;
        }
    }
    (out, i)
}

fn is_open_quote(c: u8) -> bool {
    matches!(c, b'"' | b'\'' | b'[' | b'`')
}

/// `sqlite3Fts5Dequote`
pub(crate) fn dequote(z: &[u8]) -> Vec<u8> {
    if !z.is_empty() && is_open_quote(z[0]) {
        dequote_at(z).0
    } else {
        z.to_vec()
    }
}

/// `fts5ConfigGobbleWord`: the word (dequoted) at `p`, where it ends, and
/// whether it was quoted.
fn gobble_word(z: &[u8], p: usize) -> Option<(Vec<u8>, usize, bool)> {
    let rest = &z[p.min(z.len())..];
    // C copies up to the NUL: an argument may hold one.
    let rest = &rest[..rest.iter().position(|&c| c == 0).unwrap_or(rest.len())];
    if !rest.is_empty() && is_open_quote(rest[0]) {
        let (w, ii) = dequote_at(rest);
        Some((w, p + ii, true))
    } else {
        let e = skip_bareword(rest, 0)?;
        Some((rest[..e].to_vec(), p + e, false))
    }
}

/// `fts5ConfigSetEnum`
fn set_enum(names: &[(&str, i32)], z: &[u8]) -> Option<i32> {
    let mut val = -1;
    for (name, v) in names {
        if strnicmp(Some(name.as_bytes()), Some(z), z.len() as i32) == 0 {
            if val >= 0 {
                return None;
            }
            val = *v;
        }
    }
    (val >= 0).then_some(val)
}

fn is_bool_arg(z: &[u8]) -> Option<bool> {
    match z {
        b"0" => Some(false),
        b"1" => Some(true),
        _ => None,
    }
}

/// The result of a parse step: an error message on failure.
type ParseResult = Result<(), Vec<u8>>;

impl Fts5Config {
    /// `fts5ConfigParseSpecial`: a `cmd=arg` option.
    fn parse_special(&mut self, cmd: &[u8], arg: &[u8]) -> ParseResult {
        let n_cmd = cmd.len() as i32;
        let is = |name: &str| strnicmp(Some(name.as_bytes()), Some(cmd), n_cmd) == 0;
        let err = |m: &str| Err(m.as_bytes().to_vec());
        if is("prefix") {
            let mut p = 0usize;
            let mut first = true;
            loop {
                while at(arg, p) == b' ' {
                    p += 1;
                }
                if !first && at(arg, p) == b',' {
                    p += 1;
                    while at(arg, p) == b' ' {
                        p += 1;
                    }
                } else if at(arg, p) == 0 {
                    break;
                }
                if !at(arg, p).is_ascii_digit() {
                    return err("malformed prefix=... directive");
                }
                if self.prefix.len() == MAX_PREFIX_INDEXES {
                    return Err(
                        format!("too many prefix indexes (max {MAX_PREFIX_INDEXES})").into_bytes(),
                    );
                }
                let mut n_pre = 0;
                while at(arg, p).is_ascii_digit() && n_pre < 1000 {
                    n_pre = n_pre * 10 + i32::from(arg[p] - b'0');
                    p += 1;
                }
                if n_pre <= 0 || n_pre >= 1000 {
                    return err("prefix length out of range (max 999)");
                }
                self.prefix.push(n_pre);
                first = false;
            }
            return Ok(());
        }
        if is("tokenize") {
            if self.t.args.is_some() {
                return err("multiple tokenize=... directives");
            }
            let mut out = Vec::new();
            let mut p = Some(0usize);
            while let Some(pp) = p {
                if at(arg, pp) == 0 {
                    break;
                }
                let p2 = skip_ws(arg, Some(pp)).expect("some");
                p = if at(arg, p2) == b'\'' {
                    skip_literal(arg, p2)
                } else {
                    skip_bareword(arg, p2)
                };
                if let Some(e) = p {
                    out.push(dequote(&arg[p2..e]));
                    p = skip_ws(arg, Some(e));
                }
            }
            if p.is_none() {
                return err("parse error in tokenize directive");
            }
            self.t.args = Some(out);
            return Ok(());
        }
        if is("content") {
            if self.e_content != CONTENT_NORMAL {
                return err("multiple content=... directives");
            }
            if !arg.is_empty() {
                self.e_content = CONTENT_EXTERNAL;
                self.z_content = Some(mprintf(
                    b"%Q.%Q",
                    &[Arg::from(&self.z_db[..]), Arg::from(arg)],
                ));
            } else {
                self.e_content = CONTENT_NONE;
            }
            return Ok(());
        }
        if is("contentless_delete") {
            match is_bool_arg(arg) {
                Some(b) => self.b_contentless_delete = b,
                None => return err("malformed contentless_delete=... directive"),
            }
            return Ok(());
        }
        if is("contentless_unindexed") {
            match is_bool_arg(arg) {
                Some(b) => self.b_contentless_unindexed = b,
                None => return err("malformed contentless_delete=... directive"),
            }
            return Ok(());
        }
        if is("content_rowid") {
            if self.z_content_rowid_set {
                return err("multiple content_rowid=... directives");
            }
            self.z_content_rowid = arg.to_vec();
            self.z_content_rowid_set = true;
            return Ok(());
        }
        if is("columnsize") {
            match is_bool_arg(arg) {
                Some(b) => self.b_columnsize = b,
                None => return err("malformed columnsize=... directive"),
            }
            return Ok(());
        }
        if is("locale") {
            match is_bool_arg(arg) {
                Some(b) => self.b_locale = b,
                None => return err("malformed locale=... directive"),
            }
            return Ok(());
        }
        if is("detail") {
            match set_enum(
                &[
                    ("none", DETAIL_NONE),
                    ("full", DETAIL_FULL),
                    ("columns", DETAIL_COLUMNS),
                ],
                arg,
            ) {
                Some(v) => self.e_detail = v,
                None => return err("malformed detail=... directive"),
            }
            return Ok(());
        }
        if is("tokendata") {
            match is_bool_arg(arg) {
                Some(b) => self.b_tokendata = b,
                None => return err("malformed tokendata=... directive"),
            }
            return Ok(());
        }
        Err(mprintf(
            b"unrecognized option: \"%.*s\"",
            &[Arg::Int(i64::from(n_cmd)), Arg::from(cmd)],
        ))
    }

    /// `fts5ConfigParseColumn`
    fn parse_column(
        &mut self,
        col: Vec<u8>,
        arg: Option<Vec<u8>>,
        b_unindexed: &mut bool,
    ) -> ParseResult {
        let mut r = Ok(());
        if str_icmp(&col, RANK_NAME) == 0 || str_icmp(&col, ROWID_NAME) == 0 {
            r = Err(mprintf(
                b"reserved fts5 column name: %s",
                &[Arg::from(&col[..])],
            ));
            self.unindexed.push(false);
        } else if let Some(a) = arg {
            if str_icmp(&a, b"unindexed") == 0 {
                self.unindexed.push(true);
                *b_unindexed = true;
            } else {
                r = Err(mprintf(
                    b"unrecognized column option: %s",
                    &[Arg::from(&a[..])],
                ));
                self.unindexed.push(false);
            }
        } else {
            self.unindexed.push(false);
        }
        self.cols.push(col);
        r
    }

    /// `fts5ConfigMakeExprlist`
    fn make_exprlist(&mut self) {
        let mut buf = mprintf(b"T.%Q", &[Arg::from(&self.z_content_rowid[..])]);
        if self.e_content != CONTENT_NONE {
            for (i, c) in self.cols.iter().enumerate() {
                if self.e_content == CONTENT_EXTERNAL {
                    buf.extend(mprintf(b", T.%Q", &[Arg::from(&c[..])]));
                } else if self.e_content == CONTENT_NORMAL || self.unindexed[i] {
                    buf.extend(format!(", T.c{i}").bytes());
                } else {
                    buf.extend_from_slice(b", NULL");
                }
            }
        }
        if self.e_content == CONTENT_NORMAL && self.b_locale {
            for i in 0..self.cols.len() {
                if !self.unindexed[i] {
                    buf.extend(format!(", T.l{i}").bytes());
                } else {
                    buf.extend_from_slice(b", NULL");
                }
            }
        }
        self.z_content_exprlist = buf;
    }

    /// `sqlite3Fts5ConfigParse`: the configuration of a table from its
    /// arguments (module name, database, table name, then the columns and
    /// options), or an error message.
    pub(crate) fn parse(global: Arc<Fts5Global>, args: &[Vec<u8>]) -> Result<Fts5Config, Vec<u8>> {
        let mut c = Fts5Config {
            global,
            z_db: args[1].clone(),
            z_name: args[2].clone(),
            cols: Vec::new(),
            unindexed: Vec::new(),
            prefix: Vec::new(),
            e_content: CONTENT_NORMAL,
            b_contentless_delete: false,
            b_contentless_unindexed: false,
            z_content: None,
            z_content_rowid: Vec::new(),
            z_content_rowid_set: false,
            b_columnsize: true,
            b_tokendata: false,
            b_locale: false,
            e_detail: DETAIL_FULL,
            z_content_exprlist: Vec::new(),
            t: TokenizerConfig::default(),
            b_lock: false,
            i_version: 0,
            i_cookie: -1,
            pgsz: 0,
            n_automerge: 0,
            n_crisis_merge: 0,
            n_usermerge: 0,
            n_hash_size: 0,
            z_rank: None,
            z_rank_args: None,
            b_secure_delete: false,
            n_delete_merge: 0,
            b_prefix_insttoken: false,
            capture_err: false,
            errmsg: None,
        };
        let mut b_unindexed = false;
        if str_icmp(&c.z_name, RANK_NAME) == 0 {
            return Err(mprintf(
                b"reserved fts5 table name: %s",
                &[Arg::from(&c.z_name[..])],
            ));
        }
        for orig in &args[3..] {
            let z = &orig[..];
            let mut b_option = false;
            let g1 = gobble_word(z, 0);
            let (one, mut p, b_must_be_col) = match g1 {
                Some((w, e, q)) => (Some(w), Some(e), q),
                None => (None, None, false),
            };
            p = skip_ws(z, p);
            if let Some(pp) = p {
                if at(z, pp) == b'=' {
                    b_option = true;
                    p = if b_must_be_col { None } else { Some(pp + 1) };
                }
            }
            p = skip_ws(z, p);
            let mut two = None;
            if let Some(pp) = p {
                if at(z, pp) != 0 {
                    match gobble_word(z, pp) {
                        Some((w, e, _)) => {
                            two = Some(w);
                            p = if at(z, e) != 0 { None } else { Some(e) };
                        }
                        None => p = None,
                    }
                }
            }
            if p.is_none() {
                return Err(mprintf(b"parse error in \"%s\"", &[Arg::from(z)]));
            }
            if b_option {
                c.parse_special(one.as_deref().unwrap_or(b""), two.as_deref().unwrap_or(b""))?;
            } else {
                c.parse_column(one.unwrap_or_default(), two, &mut b_unindexed)?;
            }
        }
        if c.b_contentless_delete && c.e_content != CONTENT_NONE {
            return Err(b"contentless_delete=1 requires a contentless table".to_vec());
        }
        if c.b_contentless_delete && !c.b_columnsize {
            return Err(b"contentless_delete=1 is incompatible with columnsize=0".to_vec());
        }
        if c.b_contentless_unindexed && c.e_content != CONTENT_NONE {
            return Err(b"contentless_unindexed=1 requires a contentless table".to_vec());
        }
        if c.z_content.is_none() {
            let mut tail: Option<&str> = None;
            if c.e_content == CONTENT_NORMAL {
                tail = Some("content");
            } else if b_unindexed && c.b_contentless_unindexed {
                c.e_content = CONTENT_UNINDEXED;
                tail = Some("content");
            } else if c.b_columnsize {
                tail = Some("docsize");
            }
            if let Some(t) = tail {
                c.z_content = Some(mprintf(
                    b"%Q.'%q_%s'",
                    &[
                        Arg::from(&c.z_db[..]),
                        Arg::from(&c.z_name[..]),
                        Arg::from(t),
                    ],
                ));
            }
        }
        if !c.z_content_rowid_set {
            c.z_content_rowid = b"rowid".to_vec();
        }
        c.make_exprlist();
        Ok(c)
    }

    /// `sqlite3Fts5ConfigDeclareVtab`
    pub(crate) fn declare_vtab(&self, db: &mut Connection) -> ErrorCode {
        let mut sql = b"CREATE TABLE x(".to_vec();
        for (i, c) in self.cols.iter().enumerate() {
            let sep: &[u8] = if i == 0 { b"" } else { b", " };
            sql.extend_from_slice(sep);
            sql.extend(mprintf(b"%Q", &[Arg::from(&c[..])]));
        }
        sql.extend(mprintf(
            b", %Q HIDDEN, %s HIDDEN)",
            &[Arg::from(&self.z_name[..]), Arg::from(RANK_NAME)],
        ));
        db.declare_vtab(&String::from_utf8_lossy(&sql))
    }

    /// `sqlite3Fts5ConfigErrmsg`
    pub(crate) fn set_errmsg(&mut self, msg: Vec<u8>) {
        if self.capture_err {
            self.errmsg = Some(msg);
        }
    }

    /// `sqlite3Fts5LoadTokenizer`
    pub(crate) fn load_tokenizer(&mut self) -> ErrorCode {
        let args = self.t.args.clone().unwrap_or_default();
        let module = self.global.find_tokenizer(args.first().map(Vec::as_slice));
        let Some(m) = module else {
            let msg = mprintf(b"no such tokenizer: %s", &[Arg::from(&args[0][..])]);
            self.set_errmsg(msg);
            return ErrorCode::ERROR;
        };
        let rest = if args.is_empty() { &[][..] } else { &args[1..] };
        match m.create(&self.global, rest) {
            Ok(t) => {
                self.t.pattern = t.pattern();
                self.t.tok = Some(t);
                ErrorCode::OK
            }
            Err(rc) => {
                if rc != ErrorCode::NOMEM {
                    self.set_errmsg(b"error in tokenizer constructor".to_vec());
                }
                self.t.tok = None;
                rc
            }
        }
    }

    /// `sqlite3Fts5Tokenize`: tokenize `text` (nothing for `None`).
    pub(crate) fn tokenize(
        &mut self,
        flags: i32,
        text: Option<&[u8]>,
        x_token: &mut TokenFn<'_>,
    ) -> ErrorCode {
        let Some(text) = text else {
            return ErrorCode::OK;
        };
        if self.t.tok.is_none() {
            let rc = self.load_tokenizer();
            if rc != ErrorCode::OK {
                return rc;
            }
        }
        let locale = self.t.locale.clone();
        match self.t.tok.as_mut() {
            Some(t) => t.tokenize(flags, text, locale.as_deref(), x_token),
            None => ErrorCode::ERROR,
        }
    }

    /// `sqlite3Fts5Tokenize` with a callback that is given the
    /// configuration too (the tokenizer is set aside while it runs).
    pub(crate) fn tokenize_with(
        &mut self,
        flags: i32,
        text: Option<&[u8]>,
        x: &mut ConfigTokenFn<'_>,
    ) -> ErrorCode {
        let Some(text) = text else {
            return ErrorCode::OK;
        };
        if self.t.tok.is_none() {
            let rc = self.load_tokenizer();
            if rc != ErrorCode::OK {
                return rc;
            }
        }
        let Some(mut tok) = self.t.tok.take() else {
            return ErrorCode::ERROR;
        };
        let locale = self.t.locale.clone();
        let rc = tok.tokenize(flags, text, locale.as_deref(), &mut |tf, t, s, e| {
            x(self, tf, t, s, e)
        });
        self.t.tok = Some(tok);
        rc
    }

    /// `sqlite3Fts5SetLocale`, `sqlite3Fts5ClearLocale` (`None`).
    pub(crate) fn set_locale(&mut self, loc: Option<&[u8]>) {
        self.t.locale = loc.map(<[u8]>::to_vec);
    }

    /// `sqlite3Fts5IsLocaleValue`
    pub(crate) fn is_locale_value(&self, v: &mut Mem) -> bool {
        if v.value_type() == datatype::BLOB {
            if let Some(b) = v.value_blob() {
                return b.len() > 16 && b[..16] == self.global.locale_hdr;
            }
        }
        false
    }

    /// `sqlite3Fts5ConfigSetValue`: a value of the `%_config` table; the
    /// flag is C's `*pbBadkey`.
    pub(crate) fn set_value(&mut self, key: &[u8], v: &mut Mem) -> (ErrorCode, bool) {
        let is = |k: &str| str_icmp(key, k.as_bytes()) == 0;
        let is_int = v.value_numeric_type() == datatype::INTEGER;
        let iv = v.int_value() as i32;
        let int_val = |dflt: i32| -> i32 {
            if is_int {
                iv
            } else {
                dflt
            }
        };
        let mut bad = false;
        if is("pgsz") {
            let pgsz = int_val(0);
            if !(32..=MAX_PAGE_SIZE).contains(&pgsz) {
                bad = true;
            } else {
                self.pgsz = pgsz;
            }
        } else if is("hashsize") {
            let n = int_val(-1);
            if n <= 0 {
                bad = true;
            } else {
                self.n_hash_size = n;
            }
        } else if is("automerge") {
            let mut n = int_val(-1);
            if !(0..=64).contains(&n) {
                bad = true;
            } else {
                if n == 1 {
                    n = DEFAULT_AUTOMERGE;
                }
                self.n_automerge = n;
            }
        } else if is("usermerge") {
            let n = int_val(-1);
            if !(2..=16).contains(&n) {
                bad = true;
            } else {
                self.n_usermerge = n;
            }
        } else if is("crisismerge") {
            let mut n = int_val(-1);
            if n < 0 {
                bad = true;
            } else {
                if n <= 1 {
                    n = DEFAULT_CRISISMERGE;
                }
                if n >= MAX_SEGMENT {
                    n = MAX_SEGMENT - 1;
                }
                self.n_crisis_merge = n;
            }
        } else if is("deletemerge") {
            let mut n = -1;
            if is_int {
                n = iv;
            } else {
                bad = true;
            }
            if n < 0 {
                n = DEFAULT_DELETE_AUTOMERGE;
            }
            if n > 100 {
                n = 0;
            }
            self.n_delete_merge = n;
        } else if is("rank") {
            let z = v.value_text(crate::utf::Encoding::Utf8).map(<[u8]>::to_vec);
            match parse_rank(z.as_deref()) {
                Some((r, a)) => {
                    self.z_rank = Some(r);
                    self.z_rank_args = a;
                }
                None => bad = true,
            }
        } else if is("secure-delete") {
            let n = int_val(-1);
            if n < 0 {
                bad = true;
            } else {
                self.b_secure_delete = n != 0;
            }
        } else if is("insttoken") {
            let n = int_val(-1);
            if n < 0 {
                bad = true;
            } else {
                self.b_prefix_insttoken = n != 0;
            }
        } else {
            bad = true;
        }
        (ErrorCode::OK, bad)
    }

    /// `sqlite3Fts5ConfigLoad`
    pub(crate) fn load(&mut self, db: &mut Connection, i_cookie: i32) -> ErrorCode {
        self.pgsz = DEFAULT_PAGE_SIZE;
        self.n_automerge = DEFAULT_AUTOMERGE;
        self.n_usermerge = DEFAULT_USERMERGE;
        self.n_crisis_merge = DEFAULT_CRISISMERGE;
        self.n_hash_size = DEFAULT_HASHSIZE;
        self.n_delete_merge = DEFAULT_DELETE_AUTOMERGE;
        let sql = mprintf(
            b"SELECT k, v FROM %Q.'%q_config'",
            &[Arg::from(&self.z_db[..]), Arg::from(&self.z_name[..])],
        );
        let mut i_version = 0;
        let mut rc = match db.prepare_v2(&sql) {
            Ok((Some(mut s), _)) => {
                while let Ok(crate::vdbe::exec::Step::Row) = s.step(db) {
                    let k = s.column_text(db, 0).unwrap_or_default();
                    let mut v = s.column_value(db, 1);
                    if str_icmp(&k, b"version") == 0 {
                        i_version = v.int_value() as i32;
                    } else {
                        self.set_value(&k, &mut v);
                    }
                }
                s.finalize(db)
            }
            Ok((None, _)) => ErrorCode::OK,
            Err(e) => e,
        };
        if rc == ErrorCode::OK
            && i_version != CURRENT_VERSION
            && i_version != CURRENT_VERSION_SECUREDELETE
        {
            rc = ErrorCode::ERROR;
            let m = mprintf(
                b"invalid fts5 file format (found %d, expected %d or %d) - run 'rebuild'",
                &[
                    Arg::Int(i64::from(i_version)),
                    Arg::Int(i64::from(CURRENT_VERSION)),
                    Arg::Int(i64::from(CURRENT_VERSION_SECUREDELETE)),
                ],
            );
            self.set_errmsg(m);
        } else {
            self.i_version = i_version;
        }
        if rc == ErrorCode::OK {
            self.i_cookie = i_cookie;
        }
        rc
    }
}

/// `sqlite3Fts5DecodeLocaleValue`: the text and the locale of an
/// `fts5_locale()` value.
pub(crate) fn decode_locale_value(v: &mut Mem) -> Result<(Vec<u8>, Vec<u8>), ErrorCode> {
    let p = v.value_blob().map(<[u8]>::to_vec).unwrap_or_default();
    let n = p.len();
    let mut n_loc = 16;
    while at(&p, n_loc) != 0 {
        if n_loc == n - 1 {
            return Err(ErrorCode::MISMATCH);
        }
        n_loc += 1;
    }
    Ok((p[n_loc + 1..].to_vec(), p[16..n_loc].to_vec()))
}

/// `fts5ConfigSkipArgs`
fn skip_args(z: &[u8], p: usize) -> Option<usize> {
    let mut p = Some(p);
    loop {
        p = skip_ws(z, p);
        p = skip_literal(z, p?);
        p = skip_ws(z, p);
        let pp = p?;
        if at(z, pp) == b')' {
            return p;
        }
        if at(z, pp) != b',' {
            return None;
        }
        p = Some(pp + 1);
    }
}

/// `sqlite3Fts5ConfigParseRank`: the function name and argument text of a
/// `rank` option such as `bm25(10.0, 5.0)`; `None` for a malformed one.
pub(crate) fn parse_rank(z: Option<&[u8]>) -> Option<(Vec<u8>, Option<Vec<u8>>)> {
    let z = z?;
    let p = skip_ws(z, Some(0))?;
    let e = skip_bareword(z, p)?;
    let rank = z[p..e].to_vec();
    let mut q = skip_ws(z, Some(e))?;
    if at(z, q) != b'(' {
        return None;
    }
    q = skip_ws(z, Some(q + 1))?;
    let mut args = None;
    if at(z, q) != b')' {
        let end = skip_args(z, q)?;
        args = Some(z[q..end].to_vec());
    }
    Some((rank, args))
}
