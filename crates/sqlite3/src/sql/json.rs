//! The JSON SQL functions (`json.c`): `json()`, `jsonb()`, `json_extract()`
//! and `->`/`->>`, `json_set()` and the other editors, `json_patch()`,
//! `json_valid()`, `json_group_array()` ... and the JSONB binary format
//! they all work in.  The table-valued `json_each()` and `json_tree()`
//! come with virtual tables (Phase 8).
//!
//! As C, a statement keeps a cache of the last few texts it parsed
//! (`jsonCacheSearch`), so a document used by several calls on a row is
//! parsed once.

use std::sync::Arc;

use crate::printf::{mprintf, Arg};
use crate::utf::{utf8_read_limited, Encoding};
use crate::util::ctype::{hex_to_int, is_alnum, is_digit, is_json_id1, is_json_id2, is_xdigit};
use crate::util::num::{atof, dec_or_hex_to_i64, AtoiStatus};
use crate::vdbe::func::{AggregateFunction, FuncContext, FuncImpl};
use crate::vdbe::mem::datatype::{BLOB, FLOAT, INTEGER, NULL, TEXT};
use crate::vdbe::Mem;

// JSONB element types.
const JSONB_NULL: u8 = 0;
const JSONB_TRUE: u8 = 1;
const JSONB_FALSE: u8 = 2;
const JSONB_INT: u8 = 3;
const JSONB_INT5: u8 = 4;
const JSONB_FLOAT: u8 = 5;
const JSONB_FLOAT5: u8 = 6;
const JSONB_TEXT: u8 = 7;
const JSONB_TEXTJ: u8 = 8;
const JSONB_TEXT5: u8 = 9;
const JSONB_TEXTRAW: u8 = 10;
const JSONB_ARRAY: u8 = 11;
const JSONB_OBJECT: u8 = 12;

/// `jsonbType`: the name `json_type()` gives each element type.
const JSONB_TYPE: [&str; 17] = [
    "null", "true", "false", "integer", "integer", "real", "real", "text", "text", "text", "text",
    "array", "object", "", "", "", "",
];

/// `JSON_SUBTYPE`: the subtype of text known to be JSON ("J").
pub const JSON_SUBTYPE: u32 = 74;

// The flags of each function (its `sqlite3_user_data`).
/// `JSON_JSON`: the result is always JSON (`->`).
const JSON_JSON: u32 = 0x01;
/// `JSON_SQL`: the result is always SQL (`->>`).
const JSON_SQL: u32 = 0x02;
/// `JSON_ABPATH`: abbreviated paths are allowed.
const JSON_ABPATH: u32 = 0x03;
/// `JSON_ISSET`: `json_set()`, not `json_insert()`.
const JSON_ISSET: u32 = 0x04;
/// `JSON_AINS`: `json_array_insert()`.
const JSON_AINS: u32 = 0x08;
/// `JSON_BLOB`: the result is JSONB.
const JSON_BLOB: u32 = 0x10;

// `JsonString.eErr`
const JSTRING_OOM: u8 = 0x01;
const JSTRING_MALFORMED: u8 = 0x02;
const JSTRING_TOODEEP: u8 = 0x04;
const JSTRING_ERR: u8 = 0x08;

// `JsonParse.eEdit`
const JEDIT_DEL: u8 = 1;
const JEDIT_REPL: u8 = 2;
const JEDIT_INS: u8 = 3;
const JEDIT_SET: u8 = 4;
const JEDIT_AINS: u8 = 5;

/// `JSON_MAX_DEPTH`
const JSON_MAX_DEPTH: u32 = 1000;

// `jsonParseFuncArg` flags.
const JSON_KEEPERROR: u32 = 0x02;
const JSON_NOCACHE: u32 = 0x04;

/// `JSON_CACHE_ID`: the statement's auxiliary data holding the cache.
const JSON_CACHE_ID: i32 = -429938;
/// `JSON_CACHE_SIZE`
const JSON_CACHE_SIZE: usize = 4;

/// `JsonCache`: the successful parses of the last few texts, oldest
/// first.  A hit gives a copy of the parse, which is what parsing the
/// text again would give.
#[derive(Default)]
struct JsonCache {
    a: Vec<JsonParse>,
}

/// `jsonCacheSearch`: the parse of `z` (the text of a TEXT argument), if
/// cached; it becomes the most recently used entry.
fn cache_search(ctx: &mut FuncContext<'_>, z: &[u8]) -> Option<JsonParse> {
    let c = ctx
        .get_auxdata(JSON_CACHE_ID)?
        .downcast_mut::<JsonCache>()?;
    let i =
        c.a.iter()
            .position(|p| p.n_json as usize == z.len() && p.json.get(..z.len()) == Some(z))?;
    let e = c.a.remove(i);
    let copy = e.clone();
    c.a.push(e);
    Some(copy)
}

/// `jsonCacheInsert`: remember the parse `p` of a text, expelling the
/// least recently used entry when full.
fn cache_insert(ctx: &mut FuncContext<'_>, p: &JsonParse) {
    if ctx.get_auxdata(JSON_CACHE_ID).is_none() {
        ctx.set_auxdata(JSON_CACHE_ID, Box::new(JsonCache::default()));
    }
    let Some(c) = ctx
        .get_auxdata(JSON_CACHE_ID)
        .and_then(|d| d.downcast_mut::<JsonCache>())
    else {
        return;
    };
    if c.a.len() >= JSON_CACHE_SIZE {
        c.a.remove(0);
    }
    c.a.push(p.clone());
}

/// `JSON_INVALID_CHAR`
const JSON_INVALID_CHAR: u32 = 0x99999;

// `jsonLookupStep` results past any index.
const JSON_LOOKUP_ERROR: u32 = 0xffff_ffff;
const JSON_LOOKUP_NOTFOUND: u32 = 0xffff_fffe;
const JSON_LOOKUP_NOTARRAY: u32 = 0xffff_fffd;
const JSON_LOOKUP_TOODEEP: u32 = 0xffff_fffc;
const JSON_LOOKUP_PATHERROR: u32 = 0xffff_fffb;

/// `JSON_LOOKUP_ISERROR`
fn lookup_is_error(x: u32) -> bool {
    x >= JSON_LOOKUP_PATHERROR
}

/// `jsonIsspace`: JSON's own four whitespace characters.
fn is_space(c: u8) -> bool {
    matches!(c, 0x09 | 0x0a | 0x0d | 0x20)
}

/// `jsonIsOk`: characters that need no escape in a JSON string (the
/// single quote is left out so that JSON5 strings can be spotted).
fn is_ok(c: u8) -> bool {
    c >= 0x20 && c != b'"' && c != b'\'' && c != b'\\'
}

/// The byte at `i`, or 0 past the end (C's NUL terminator).
fn at(z: &[u8], i: usize) -> u8 {
    z.get(i).copied().unwrap_or(0)
}

/// The text up to its first NUL, as C sees it.
fn cstr(z: &[u8]) -> &[u8] {
    &z[..z.iter().position(|&c| c == 0).unwrap_or(z.len())]
}

/// `jsonHexToInt4`
fn hex4(z: &[u8], i: usize) -> u32 {
    (u32::from(hex_to_int(at(z, i))) << 12)
        + (u32::from(hex_to_int(at(z, i + 1))) << 8)
        + (u32::from(hex_to_int(at(z, i + 2))) << 4)
        + u32::from(hex_to_int(at(z, i + 3)))
}

/// `jsonIs2Hex`
fn is_2hex(z: &[u8], i: usize) -> bool {
    is_xdigit(at(z, i)) && is_xdigit(at(z, i + 1))
}

/// `jsonIs4Hex`
fn is_4hex(z: &[u8], i: usize) -> bool {
    is_2hex(z, i) && is_2hex(z, i + 2)
}

/// `json5Whitespace`: the bytes of JSON5 whitespace and comments at `z[i..]`.
fn json5_whitespace(z: &[u8], i: usize) -> usize {
    let c = |k: usize| at(z, i + k);
    let mut n = 0usize;
    loop {
        match c(n) {
            0x09 | 0x0a | 0x0b | 0x0c | 0x0d | 0x20 => n += 1,
            b'/' => {
                if c(n + 1) == b'*' && c(n + 2) != 0 {
                    let mut j = n + 3;
                    while c(j) != b'/' || c(j - 1) != b'*' {
                        if c(j) == 0 {
                            return n;
                        }
                        j += 1;
                    }
                    n = j + 1;
                } else if c(n + 1) == b'/' {
                    let mut j = n + 2;
                    loop {
                        let ch = c(j);
                        if ch == 0 {
                            break;
                        }
                        if ch == b'\n' || ch == b'\r' {
                            break;
                        }
                        if ch == 0xe2 && c(j + 1) == 0x80 && (c(j + 2) == 0xa8 || c(j + 2) == 0xa9)
                        {
                            j += 2;
                            break;
                        }
                        j += 1;
                    }
                    n = j;
                    if c(n) != 0 {
                        n += 1;
                    }
                } else {
                    return n;
                }
            }
            0xc2 if c(n + 1) == 0xa0 => n += 2,
            0xe1 if c(n + 1) == 0x9a && c(n + 2) == 0x80 => n += 3,
            0xe2 if c(n + 1) == 0x80
                && c(n + 2) >= 0x80
                && (c(n + 2) <= 0x8a || matches!(c(n + 2), 0xa8 | 0xa9 | 0xaf)) =>
            {
                n += 3
            }
            0xe2 if c(n + 1) == 0x81 && c(n + 2) == 0x9f => n += 3,
            0xe3 if c(n + 1) == 0x80 && c(n + 2) == 0x80 => n += 3,
            0xef if c(n + 1) == 0xbb && c(n + 2) == 0xbf => n += 3,
            _ => return n,
        }
    }
}

/// `aNanInfName`: the spellings of infinity and NaN JSON5 accepts.
/// One `NanInfName`: two first letters, the spelling, the JSONB type
/// and the replacement text.
type NanInfName = (u8, u8, &'static [u8], u8, &'static [u8]);

const NAN_INF_NAMES: [NanInfName; 5] = [
    (b'i', b'I', b"inf", JSONB_FLOAT, b"9.0e999"),
    (b'i', b'I', b"infinity", JSONB_FLOAT, b"9.0e999"),
    (b'n', b'N', b"NaN", JSONB_NULL, b"null"),
    (b'q', b'Q', b"QNaN", JSONB_NULL, b"null"),
    (b's', b'S', b"SNaN", JSONB_NULL, b"null"),
];

/// `sqlite3StrNICmp(&z[i], m, m.len()) == 0`
fn starts_with_nocase(z: &[u8], i: usize, m: &[u8]) -> bool {
    m.iter()
        .enumerate()
        .all(|(k, &c)| at(z, i + k).eq_ignore_ascii_case(&c))
}

// ---------------------------------------------------------------------------
// JsonString: JSON text under construction
// ---------------------------------------------------------------------------

/// `JsonString`.  Errors C reports to the function context at once are
/// kept in `err_msg` until the function returns.
#[derive(Debug, Clone, Default)]
struct JsonString {
    buf: Vec<u8>,
    e_err: u8,
    err_msg: Option<Vec<u8>>,
}

impl JsonString {
    /// `jsonStringReset`
    fn reset(&mut self) {
        self.buf.clear();
    }

    /// `jsonStringTooDeep`
    fn too_deep(&mut self) {
        self.e_err |= JSTRING_TOODEEP;
        self.err_msg = Some(b"JSON nested too deep".to_vec());
        self.reset();
    }

    /// `jsonAppendRaw`
    fn append_raw(&mut self, z: &[u8]) {
        self.buf.extend_from_slice(z);
    }

    /// `jsonAppendChar`
    fn append_char(&mut self, c: u8) {
        self.buf.push(c);
    }

    /// `jsonStringTrimOneChar`
    fn trim_one_char(&mut self) {
        if self.e_err == 0 {
            self.buf.pop();
        }
    }

    /// `jsonAppendSeparator`: a comma unless just after `[` or `{`.
    fn append_separator(&mut self) {
        match self.buf.last() {
            None | Some(b'[' | b'{') => {}
            Some(_) => self.append_char(b','),
        }
    }

    /// `jsonAppendControlChar`
    fn append_control_char(&mut self, c: u8) {
        const SPECIAL: [u8; 32] = [
            0, 0, 0, 0, 0, 0, 0, 0, b'b', b't', b'n', 0, b'f', b'r', 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
            0, 0, 0, 0, 0, 0, 0, 0,
        ];
        let s = SPECIAL[usize::from(c)];
        if s != 0 {
            self.buf.extend_from_slice(&[b'\\', s]);
        } else {
            const HEX: &[u8; 16] = b"0123456789abcdef";
            self.buf.extend_from_slice(&[
                b'\\',
                b'u',
                b'0',
                b'0',
                HEX[usize::from(c >> 4)],
                HEX[usize::from(c & 0xf)],
            ]);
        }
    }

    /// `jsonAppendString`: `z` as a quoted, escaped JSON string.
    fn append_string(&mut self, z: &[u8]) {
        self.buf.push(b'"');
        for &c in z {
            if is_ok(c) || c == b'\'' {
                self.buf.push(c);
            } else if c == b'"' || c == b'\\' {
                self.buf.extend_from_slice(&[b'\\', c]);
            } else {
                self.append_control_char(c);
            }
        }
        self.buf.push(b'"');
    }

    /// `jsonAppendSqlValue`: an SQL value as JSON.
    fn append_sql_value(&mut self, v: &mut Mem) {
        match v.value_type() {
            NULL => self.append_raw(b"null"),
            FLOAT => {
                let z = mprintf(b"%!0.17g", &[Arg::Double(v.real_value())]).unwrap_or_default();
                self.append_raw(&z);
            }
            INTEGER => {
                let z = v
                    .value_text(Encoding::Utf8)
                    .map(<[u8]>::to_vec)
                    .unwrap_or_default();
                self.append_raw(&z);
            }
            TEXT => {
                let z = v
                    .value_text(Encoding::Utf8)
                    .map(<[u8]>::to_vec)
                    .unwrap_or_default();
                if v.value_subtype() == JSON_SUBTYPE {
                    self.append_raw(&z);
                } else {
                    self.append_string(&z);
                }
            }
            _ => {
                let mut px = JsonParse::default();
                if arg_is_jsonb(v, &mut px) {
                    px.translate_blob_to_text(0, self);
                } else if self.e_err == 0 {
                    self.err_msg = Some(b"JSON cannot hold BLOB values".to_vec());
                    self.e_err = JSTRING_ERR;
                    self.reset();
                }
            }
        }
    }

    /// Report an error C would already have given the function context.
    fn flush_err(&mut self, ctx: &mut FuncContext<'_>) {
        if let Some(m) = self.err_msg.take() {
            ctx.result_error(&m);
        }
    }
}

/// `jsonReturnString`: the text built in `s` as the result (JSONB if the
/// function returns that), or its error.
fn return_string(s: &mut JsonString, ctx: &mut FuncContext<'_>, flags: u32) {
    if s.e_err == 0 {
        if flags & JSON_BLOB != 0 {
            return_string_as_blob(s, ctx);
        } else {
            ctx.result_text(&s.buf);
        }
    } else {
        s.flush_err(ctx);
        if s.e_err & JSTRING_OOM != 0 {
            ctx.result_error_nomem();
        } else if s.e_err & JSTRING_TOODEEP != 0 {
            // The error is already given.
        } else if s.e_err & JSTRING_MALFORMED != 0 {
            ctx.result_error(b"malformed JSON");
        }
    }
    s.reset();
}

/// `jsonReturnStringAsBlob`: the JSON text in `s` as JSONB.
fn return_string_as_blob(s: &JsonString, ctx: &mut FuncContext<'_>) {
    let mut px = JsonParse::from_text(&s.buf);
    let _ = px.translate_text_to_blob(0);
    ctx.result_blob(&px.blob);
}

/// `jsonWrongNumArgs`
fn wrong_num_args(ctx: &mut FuncContext<'_>, name: &str) {
    let m = format!("json_{name}() needs an odd number of arguments");
    ctx.result_error(m.as_bytes());
}

// ---------------------------------------------------------------------------
// JsonParse: a JSON value as JSONB
// ---------------------------------------------------------------------------

/// `JsonParse`: a JSON value in JSONB form (`blob`), with the text it was
/// parsed from and the state of a search or edit.
#[derive(Debug, Clone, Default)]
struct JsonParse {
    /// `aBlob[0..nBlob]`
    blob: Vec<u8>,
    /// `zJson`, with a NUL after it.
    json: Vec<u8>,
    /// `nJson`
    n_json: u32,
    /// `iErr`: where parsing failed.
    i_err: u32,
    /// `iDepth` (a `u16`, as in C: `jsonCreateEditSubstructure` can take
    /// it below zero, and it wraps).
    i_depth: u16,
    /// `nErr`
    n_err: u8,
    /// `hasNonstd`: the text used JSON5 extensions.
    has_nonstd: bool,
    /// `eEdit`
    e_edit: u8,
    /// `delta`: the size change of the edit in progress.
    delta: i64,
    /// `aIns[0..nIns]`: what the edit inserts.
    ins: Vec<u8>,
    /// `iLabel`
    i_label: u32,
}

impl JsonParse {
    /// A parse of the text `z` (not yet translated).
    fn from_text(z: &[u8]) -> Self {
        let mut json = z.to_vec();
        json.push(0);
        JsonParse {
            json,
            n_json: z.len() as u32,
            ..Default::default()
        }
    }

    /// `nBlob`
    fn n_blob(&self) -> u32 {
        self.blob.len() as u32
    }

    /// The text byte at `i` (0 at and past the end).
    fn zc(&self, i: u32) -> u8 {
        at(&self.json, i as usize)
    }

    /// The JSONB byte at `i` (0 past the end).
    fn bz(&self, i: u32) -> u8 {
        at(&self.blob, i as usize)
    }

    /// `jsonBlobAppendOneByte`
    fn append_one_byte(&mut self, c: u8) {
        self.blob.push(c);
    }

    /// `jsonBlobAppendNode`: a node header, and its payload if given.
    fn append_node(&mut self, e_type: u8, sz: u64, payload: Option<&[u8]>) {
        append_header(&mut self.blob, e_type, sz);
        if let Some(p) = payload {
            self.blob.extend_from_slice(&p[..sz as usize]);
        }
    }

    /// `jsonBlobChangePayloadSize`: give the node at `i` payload size `sz`,
    /// resizing its header.  Returns the change in the header's size.
    fn change_payload_size(&mut self, i: u32, sz: u32) -> i64 {
        let i = i as usize;
        let sz_type = self.blob[i] >> 4;
        let n_extra: i64 = match sz_type {
            0..=11 => 0,
            12 => 1,
            13 => 2,
            14 => 4,
            _ => 8,
        };
        let n_needed: i64 = if sz <= 11 {
            0
        } else if sz <= 0xff {
            1
        } else if sz <= 0xffff {
            2
        } else {
            4
        };
        let delta = n_needed - n_extra;
        if delta > 0 {
            let at_ = i + 1;
            self.blob
                .splice(at_..at_, std::iter::repeat(0u8).take(delta as usize));
        } else if delta < 0 {
            self.blob.drain(i + 1..i + 1 + (-delta) as usize);
        }
        let a = &mut self.blob[i..];
        let t = a[0] & 0x0f;
        match n_needed {
            0 => a[0] = t | ((sz as u8) << 4),
            1 => {
                a[0] = t | 0xc0;
                a[1] = sz as u8;
            }
            2 => {
                a[0] = t | 0xd0;
                a[1] = (sz >> 8) as u8;
                a[2] = sz as u8;
            }
            _ => {
                a[0] = t | 0xe0;
                a[1..5].copy_from_slice(&sz.to_be_bytes());
            }
        }
        delta
    }

    /// `jsonbPayloadSize`: the header size of the node at `i` and its
    /// payload size, or (0, 0) if it is malformed or runs past the end.
    fn payload_size(&self, i: u32) -> (u32, u32) {
        let nb = self.blob.len() as i64;
        let iu = i as usize;
        if iu >= self.blob.len() {
            return (0, 0);
        }
        let b = &self.blob;
        let x = b[iu] >> 4;
        let (sz, n): (u32, u32) = if x <= 11 {
            (u32::from(x), 1)
        } else if x == 12 {
            if i64::from(i) + 1 >= nb {
                return (0, 0);
            }
            (u32::from(b[iu + 1]), 2)
        } else if x == 13 {
            if i64::from(i) + 2 >= nb {
                return (0, 0);
            }
            ((u32::from(b[iu + 1]) << 8) + u32::from(b[iu + 2]), 3)
        } else if x == 14 {
            if i64::from(i) + 4 >= nb {
                return (0, 0);
            }
            (
                u32::from_be_bytes([b[iu + 1], b[iu + 2], b[iu + 3], b[iu + 4]]),
                5,
            )
        } else {
            if i64::from(i) + 8 >= nb || b[iu + 1..iu + 5].iter().any(|&c| c != 0) {
                return (0, 0);
            }
            (
                u32::from_be_bytes([b[iu + 5], b[iu + 6], b[iu + 7], b[iu + 8]]),
                9,
            )
        };
        let end = i64::from(i) + i64::from(sz) + i64::from(n);
        if end > nb && end > nb - self.delta {
            return (0, 0);
        }
        (n, sz)
    }

    /// The payload size in the header at `i`, unchecked (C's
    /// `jsonAfterEditSizeAdjust` sets `nBlob` to `nBlobAlloc` to get it).
    fn payload_size_unchecked(&self, i: u32) -> u32 {
        let i = i as usize;
        let b = |k: usize| u32::from(at(&self.blob, i + k));
        match at(&self.blob, i) >> 4 {
            x @ 0..=11 => u32::from(x),
            12 => b(1),
            13 => (b(1) << 8) + b(2),
            14 => (b(1) << 24) + (b(2) << 16) + (b(3) << 8) + b(4),
            _ => (b(5) << 24) + (b(6) << 16) + (b(7) << 8) + b(8),
        }
    }
}

/// The header of a node of type `e_type` with an `sz`-byte payload.
fn append_header(out: &mut Vec<u8>, e_type: u8, sz: u64) {
    if sz <= 11 {
        out.push(e_type | ((sz as u8) << 4));
    } else if sz <= 0xff {
        out.extend_from_slice(&[e_type | 0xc0, sz as u8]);
    } else if sz <= 0xffff {
        out.extend_from_slice(&[e_type | 0xd0, (sz >> 8) as u8, sz as u8]);
    } else {
        out.push(e_type | 0xe0);
        out.extend_from_slice(&(sz as u32).to_be_bytes());
    }
}

// ---------------------------------------------------------------------------
// Checking JSONB
// ---------------------------------------------------------------------------

impl JsonParse {
    /// `jsonbValidityCheck`: 0 if the element at `i..i_end` is well-formed
    /// JSONB, else one more than the offset of a problem.
    fn validity_check(&self, i: u32, i_end: u32, i_depth: u32) -> u32 {
        if i_depth > JSON_MAX_DEPTH {
            return i + 1;
        }
        let (n, sz) = self.payload_size(i);
        if n == 0 || i + n + sz != i_end {
            return i + 1;
        }
        let z = |k: u32| self.bz(k);
        let x = z(i) & 0x0f;
        match x {
            JSONB_NULL | JSONB_TRUE | JSONB_FALSE => {
                if n + sz == 1 {
                    0
                } else {
                    i + 1
                }
            }
            JSONB_INT => {
                if sz < 1 {
                    return i + 1;
                }
                let mut j = i + n;
                if z(j) == b'-' {
                    j += 1;
                    if sz < 2 {
                        return i + 1;
                    }
                }
                let k = i + n + sz;
                while j < k {
                    if is_digit(z(j)) {
                        j += 1;
                    } else {
                        return j + 1;
                    }
                }
                0
            }
            JSONB_INT5 => {
                if sz < 3 {
                    return i + 1;
                }
                let mut j = i + n;
                if z(j) == b'-' {
                    if sz < 4 {
                        return i + 1;
                    }
                    j += 1;
                }
                if z(j) != b'0' {
                    return i + 1;
                }
                if z(j + 1) != b'x' && z(j + 1) != b'X' {
                    return j + 2;
                }
                j += 2;
                let k = i + n + sz;
                while j < k {
                    if is_xdigit(z(j)) {
                        j += 1;
                    } else {
                        return j + 1;
                    }
                }
                0
            }
            JSONB_FLOAT | JSONB_FLOAT5 => {
                let mut seen = 0u8;
                if sz < 2 {
                    return i + 1;
                }
                let mut j = i + n;
                let k = j + sz;
                if z(j) == b'-' {
                    j += 1;
                    if sz < 3 {
                        return i + 1;
                    }
                }
                if z(j) == b'.' {
                    if x == JSONB_FLOAT {
                        return j + 1;
                    }
                    if !is_digit(z(j + 1)) {
                        return j + 1;
                    }
                    j += 2;
                    seen = 1;
                } else if z(j) == b'0' && x == JSONB_FLOAT {
                    if j + 3 > k {
                        return j + 1;
                    }
                    if z(j + 1) != b'.' && z(j + 1) != b'e' && z(j + 1) != b'E' {
                        return j + 1;
                    }
                    j += 1;
                }
                while j < k {
                    let c = z(j);
                    if is_digit(c) {
                        j += 1;
                        continue;
                    }
                    if c == b'.' {
                        if seen > 0 {
                            return j + 1;
                        }
                        if x == JSONB_FLOAT && (j == k - 1 || !is_digit(z(j + 1))) {
                            return j + 1;
                        }
                        seen = 1;
                        j += 1;
                        continue;
                    }
                    if c == b'e' || c == b'E' {
                        if seen == 2 {
                            return j + 1;
                        }
                        if j == k - 1 {
                            return j + 1;
                        }
                        if z(j + 1) == b'+' || z(j + 1) == b'-' {
                            j += 1;
                            if j == k - 1 {
                                return j + 1;
                            }
                        }
                        seen = 2;
                        j += 1;
                        continue;
                    }
                    return j + 1;
                }
                if seen == 0 {
                    return i + 1;
                }
                0
            }
            JSONB_TEXT => {
                let mut j = i + n;
                let k = j + sz;
                while j < k {
                    if !is_ok(z(j)) && z(j) != b'\'' {
                        return j + 1;
                    }
                    j += 1;
                }
                0
            }
            JSONB_TEXTJ | JSONB_TEXT5 => {
                let mut j = i + n;
                let k = j + sz;
                while j < k {
                    let c = z(j);
                    if !is_ok(c) && c != b'\'' {
                        if c == b'"' || c <= 0x1f {
                            // (Control characters are allowed in JSON5.)
                            if x == JSONB_TEXTJ {
                                return j + 1;
                            }
                        } else if c != b'\\' || j + 1 >= k {
                            return j + 1;
                        } else if z(j + 1) == 0 || b"\"\\/bfnrt".contains(&z(j + 1)) {
                            j += 1;
                        } else if z(j + 1) == b'u' {
                            if j + 5 >= k {
                                return j + 1;
                            }
                            if !is_4hex(&self.blob, (j + 2) as usize) {
                                return j + 1;
                            }
                            j += 1;
                        } else if x != JSONB_TEXT5 {
                            return j + 1;
                        } else {
                            let (sz_c, ch) = unescape_one_char(&self.blob[j as usize..k as usize]);
                            if ch == JSON_INVALID_CHAR {
                                return j + 1;
                            }
                            j += sz_c - 1;
                        }
                    }
                    j += 1;
                }
                0
            }
            JSONB_TEXTRAW => 0,
            JSONB_ARRAY => {
                let mut j = i + n;
                let k = j + sz;
                while j < k {
                    let (n, sz) = self.payload_size(j);
                    if n == 0 {
                        return j + 1;
                    }
                    if j + n + sz > k {
                        return j + 1;
                    }
                    let sub = self.validity_check(j, j + n + sz, i_depth + 1);
                    if sub != 0 {
                        return sub;
                    }
                    j += n + sz;
                }
                0
            }
            JSONB_OBJECT => {
                let mut cnt = 0u32;
                let mut j = i + n;
                let k = j + sz;
                while j < k {
                    let (n, sz) = self.payload_size(j);
                    if n == 0 {
                        return j + 1;
                    }
                    if j + n + sz > k {
                        return j + 1;
                    }
                    if cnt & 1 == 0 {
                        let x = z(j) & 0x0f;
                        if !(JSONB_TEXT..=JSONB_TEXTRAW).contains(&x) {
                            return j + 1;
                        }
                    }
                    let sub = self.validity_check(j, j + n + sz, i_depth + 1);
                    if sub != 0 {
                        return sub;
                    }
                    cnt += 1;
                    j += n + sz;
                }
                if cnt & 1 != 0 {
                    return j + 1;
                }
                0
            }
            _ => i + 1,
        }
    }
}

// ---------------------------------------------------------------------------
// Text to JSONB
// ---------------------------------------------------------------------------

impl JsonParse {
    /// `jsonIs4HexB`: `\uXXXX` at `i`, which makes the label `JSONB_TEXTJ`.
    fn is_4hex_b(&self, i: u32, op: &mut u8) -> bool {
        if self.zc(i) != b'u' || !is_4hex(&self.json, (i + 1) as usize) {
            return false;
        }
        *op = JSONB_TEXTJ;
        true
    }

    /// `strspn(&z[i], jsonSpaces)`
    fn spaces(&self, i: u32) -> u32 {
        let mut k = i;
        while is_space(self.zc(k)) {
            k += 1;
        }
        k - i
    }

    /// `jsonTranslateTextToBlob`: translate the value starting at text
    /// offset `i`, appending it to the blob.  Returns the offset just past
    /// it; 0 at the end of the text; -1 on a syntax error (at `i_err`);
    /// -2, -3, -4 or -5 for a `}`, `]`, `,` or `:` (at `i_err`).
    fn translate_text_to_blob(&mut self, mut i: u32) -> i64 {
        loop {
            let c0 = self.zc(i);
            match c0 {
                b'{' => return self.parse_object(i),
                b'[' => return self.parse_array(i),
                b'\'' => {
                    self.has_nonstd = true;
                    return self.parse_string(i);
                }
                b'"' => return self.parse_string(i),
                b't' => {
                    if self.json[i as usize..].starts_with(b"true") && !is_alnum(self.zc(i + 4)) {
                        self.append_one_byte(JSONB_TRUE);
                        return i64::from(i) + 4;
                    }
                    self.i_err = i;
                    return -1;
                }
                b'f' => {
                    if self.json[i as usize..].starts_with(b"false") && !is_alnum(self.zc(i + 5)) {
                        self.append_one_byte(JSONB_FALSE);
                        return i64::from(i) + 5;
                    }
                    self.i_err = i;
                    return -1;
                }
                b'+' => {
                    self.has_nonstd = true;
                    return self.parse_number(i, 0x00, false);
                }
                b'.' => {
                    if is_digit(self.zc(i + 1)) {
                        self.has_nonstd = true;
                        return self.parse_number(i, 0x03, true);
                    }
                    self.i_err = i;
                    return -1;
                }
                b'-' | b'0'..=b'9' => return self.parse_number(i, 0x00, false),
                b'}' => {
                    self.i_err = i;
                    return -2;
                }
                b']' => {
                    self.i_err = i;
                    return -3;
                }
                b',' => {
                    self.i_err = i;
                    return -4;
                }
                b':' => {
                    self.i_err = i;
                    return -5;
                }
                0 => return 0,
                0x09 | 0x0a | 0x0d | 0x20 => {
                    i += 1 + self.spaces(i + 1);
                    continue;
                }
                0x0b | 0x0c | b'/' | 0xc2 | 0xe1 | 0xe2 | 0xe3 | 0xef => {
                    let j = json5_whitespace(&self.json, i as usize) as u32;
                    if j > 0 {
                        i += j;
                        self.has_nonstd = true;
                        continue;
                    }
                    self.i_err = i;
                    return -1;
                }
                _ => {
                    if c0 == b'n'
                        && self.json[i as usize..].starts_with(b"null")
                        && !is_alnum(self.zc(i + 4))
                    {
                        self.append_one_byte(JSONB_NULL);
                        return i64::from(i) + 4;
                    }
                    for &(c1, c2, m, e_type, _) in &NAN_INF_NAMES {
                        if c0 != c1 && c0 != c2 {
                            continue;
                        }
                        let nn = m.len() as u32;
                        if !starts_with_nocase(&self.json, i as usize, m) {
                            continue;
                        }
                        if is_alnum(self.zc(i + nn)) {
                            continue;
                        }
                        if e_type == JSONB_FLOAT {
                            self.append_node(JSONB_FLOAT, 5, Some(b"9e999"));
                        } else {
                            self.append_one_byte(JSONB_NULL);
                        }
                        self.has_nonstd = true;
                        return i64::from(i + nn);
                    }
                    self.i_err = i;
                    return -1;
                }
            }
        }
    }

    /// The object case of `jsonTranslateTextToBlob`.
    fn parse_object(&mut self, i: u32) -> i64 {
        let i_this = self.n_blob();
        self.append_node(JSONB_OBJECT, u64::from(self.n_json - i), None);
        self.i_depth = self.i_depth.wrapping_add(1);
        if u32::from(self.i_depth) > JSON_MAX_DEPTH {
            self.i_err = i;
            return -1;
        }
        let i_start = self.n_blob();
        let mut j = i + 1;
        loop {
            let i_blob = self.n_blob();
            let mut x = self.translate_text_to_blob(j);
            if x <= 0 {
                if x == -2 {
                    j = self.i_err;
                    if self.n_blob() != i_start {
                        self.has_nonstd = true;
                    }
                    break;
                }
                j += json5_whitespace(&self.json, j as usize) as u32;
                let mut op = JSONB_TEXT;
                if is_json_id1(self.zc(j))
                    || (self.zc(j) == b'\\' && self.is_4hex_b(j + 1, &mut op))
                {
                    let mut k = j + 1;
                    while (is_json_id2(self.zc(k)) && json5_whitespace(&self.json, k as usize) == 0)
                        || (self.zc(k) == b'\\' && self.is_4hex_b(k + 1, &mut op))
                    {
                        k += 1;
                    }
                    let label = self.json[j as usize..k as usize].to_vec();
                    self.append_node(op, u64::from(k - j), Some(&label));
                    self.has_nonstd = true;
                    x = i64::from(k);
                } else {
                    if x != -1 {
                        self.i_err = j;
                    }
                    return -1;
                }
            }
            let t = self.blob[i_blob as usize] & 0x0f;
            if !(JSONB_TEXT..=JSONB_TEXTRAW).contains(&t) {
                self.i_err = j;
                return -1;
            }
            j = x as u32;
            let mut value_next = false;
            if self.zc(j) == b':' {
                j += 1;
            } else {
                if is_space(self.zc(j)) {
                    loop {
                        j += 1;
                        if !is_space(self.zc(j)) {
                            break;
                        }
                    }
                    if self.zc(j) == b':' {
                        j += 1;
                        value_next = true;
                    }
                }
                if !value_next {
                    let x = self.translate_text_to_blob(j);
                    if x != -5 {
                        if x != -1 {
                            self.i_err = j;
                        }
                        return -1;
                    }
                    j = self.i_err + 1;
                }
            }
            // parse_object_value:
            let x = self.translate_text_to_blob(j);
            if x <= 0 {
                if x != -1 {
                    self.i_err = j;
                }
                return -1;
            }
            j = x as u32;
            if self.zc(j) == b',' {
                j += 1;
                continue;
            } else if self.zc(j) == b'}' {
                break;
            } else {
                if is_space(self.zc(j)) {
                    j += 1 + self.spaces(j + 1);
                    if self.zc(j) == b',' {
                        j += 1;
                        continue;
                    } else if self.zc(j) == b'}' {
                        break;
                    }
                }
                let x = self.translate_text_to_blob(j);
                if x == -4 {
                    j = self.i_err + 1;
                    continue;
                }
                if x == -2 {
                    j = self.i_err;
                    break;
                }
            }
            self.i_err = j;
            return -1;
        }
        let n = self.n_blob() - i_start;
        self.change_payload_size(i_this, n);
        self.i_depth = self.i_depth.wrapping_sub(1);
        i64::from(j) + 1
    }

    /// The array case of `jsonTranslateTextToBlob`.
    fn parse_array(&mut self, i: u32) -> i64 {
        let i_this = self.n_blob();
        self.append_node(JSONB_ARRAY, u64::from(self.n_json - i), None);
        let i_start = self.n_blob();
        self.i_depth = self.i_depth.wrapping_add(1);
        if u32::from(self.i_depth) > JSON_MAX_DEPTH {
            self.i_err = i;
            return -1;
        }
        let mut j = i + 1;
        loop {
            let x = self.translate_text_to_blob(j);
            if x <= 0 {
                if x == -3 {
                    j = self.i_err;
                    if self.n_blob() != i_start {
                        self.has_nonstd = true;
                    }
                    break;
                }
                if x != -1 {
                    self.i_err = j;
                }
                return -1;
            }
            j = x as u32;
            if self.zc(j) == b',' {
                j += 1;
                continue;
            } else if self.zc(j) == b']' {
                break;
            } else {
                if is_space(self.zc(j)) {
                    j += 1 + self.spaces(j + 1);
                    if self.zc(j) == b',' {
                        j += 1;
                        continue;
                    } else if self.zc(j) == b']' {
                        break;
                    }
                }
                let x = self.translate_text_to_blob(j);
                if x == -4 {
                    j = self.i_err + 1;
                    continue;
                }
                if x == -3 {
                    j = self.i_err;
                    break;
                }
            }
            self.i_err = j;
            return -1;
        }
        let n = self.n_blob() - i_start;
        self.change_payload_size(i_this, n);
        self.i_depth = self.i_depth.wrapping_sub(1);
        i64::from(j) + 1
    }

    /// The string case of `jsonTranslateTextToBlob`.
    fn parse_string(&mut self, i: u32) -> i64 {
        let mut opcode = JSONB_TEXT;
        let c_delim = self.zc(i);
        let mut j = i + 1;
        loop {
            // Skip the ordinary characters (C: three at a time; here over
            // the slice, which ends where C's NUL is).
            {
                let rest = self.json.get(j as usize..).unwrap_or(&[]);
                j += rest.iter().take_while(|&&b| is_ok(b)).count() as u32;
            }
            let mut c = self.zc(j);
            if c == c_delim {
                break;
            } else if c == b'\\' {
                j += 1;
                c = self.zc(j);
                if matches!(c, b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't')
                    || (c == b'u' && is_4hex(&self.json, (j + 1) as usize))
                {
                    if opcode == JSONB_TEXT {
                        opcode = JSONB_TEXTJ;
                    }
                } else if c == b'\''
                    || c == b'v'
                    || c == b'\n'
                    || (c == b'0' && !is_digit(self.zc(j + 1)))
                    || (c == 0xe2
                        && self.zc(j + 1) == 0x80
                        && (self.zc(j + 2) == 0xa8 || self.zc(j + 2) == 0xa9))
                    || (c == b'x' && is_2hex(&self.json, (j + 1) as usize))
                {
                    opcode = JSONB_TEXT5;
                    self.has_nonstd = true;
                } else if c == b'\r' {
                    if self.zc(j + 1) == b'\n' {
                        j += 1;
                    }
                    opcode = JSONB_TEXT5;
                    self.has_nonstd = true;
                } else {
                    self.i_err = j;
                    return -1;
                }
            } else if c <= 0x1f {
                if c == 0 {
                    self.i_err = j;
                    return -1;
                }
                opcode = JSONB_TEXT5;
                self.has_nonstd = true;
            } else if c == b'"' {
                opcode = JSONB_TEXT5;
            }
            j += 1;
        }
        // (Straight from the text: the input and the blob are separate.)
        append_header(&mut self.blob, opcode, u64::from(j - 1 - i));
        self.blob
            .extend_from_slice(&self.json[(i + 1) as usize..j as usize]);
        i64::from(j) + 1
    }

    /// The number case of `jsonTranslateTextToBlob`.  Bit 0x01 of `t`:
    /// JSON5; bit 0x02: a float.  `at_2` starts at C's `parse_number_2`.
    fn parse_number(&mut self, mut i: u32, mut t: u8, at_2: bool) -> i64 {
        let mut seen_e = false;
        let mut j;
        'finish: {
            if !at_2 {
                let c = self.zc(i);
                if c <= b'0' {
                    if c == b'0' {
                        if (self.zc(i + 1) == b'x' || self.zc(i + 1) == b'X')
                            && is_xdigit(self.zc(i + 2))
                        {
                            self.has_nonstd = true;
                            t = 0x01;
                            j = i + 3;
                            while is_xdigit(self.zc(j)) {
                                j += 1;
                            }
                            break 'finish;
                        } else if is_digit(self.zc(i + 1)) {
                            self.i_err = i + 1;
                            return -1;
                        }
                    } else {
                        if !is_digit(self.zc(i + 1)) {
                            if (self.zc(i + 1) == b'I' || self.zc(i + 1) == b'i')
                                && starts_with_nocase(&self.json, (i + 1) as usize, b"inf")
                            {
                                self.has_nonstd = true;
                                if self.zc(i) == b'-' {
                                    self.append_node(JSONB_FLOAT, 6, Some(b"-9e999"));
                                } else {
                                    self.append_node(JSONB_FLOAT, 5, Some(b"9e999"));
                                }
                                let k =
                                    if starts_with_nocase(&self.json, (i + 4) as usize, b"inity") {
                                        9
                                    } else {
                                        4
                                    };
                                return i64::from(i + k);
                            }
                            if self.zc(i + 1) == b'.' {
                                self.has_nonstd = true;
                                t |= 0x01;
                                // goto parse_number_2
                            } else {
                                self.i_err = i;
                                return -1;
                            }
                        } else if self.zc(i + 1) == b'0' {
                            if is_digit(self.zc(i + 2)) {
                                self.i_err = i + 1;
                                return -1;
                            } else if (self.zc(i + 2) == b'x' || self.zc(i + 2) == b'X')
                                && is_xdigit(self.zc(i + 3))
                            {
                                self.has_nonstd = true;
                                t |= 0x01;
                                j = i + 4;
                                while is_xdigit(self.zc(j)) {
                                    j += 1;
                                }
                                break 'finish;
                            }
                        }
                    }
                }
            }
            // parse_number_2:
            j = i + 1;
            loop {
                let c = self.zc(j);
                if is_digit(c) {
                    j += 1;
                    continue;
                }
                if c == b'.' {
                    if t & 0x02 != 0 {
                        self.i_err = j;
                        return -1;
                    }
                    t |= 0x02;
                    j += 1;
                    continue;
                }
                if c == b'e' || c == b'E' {
                    if self.zc(j - 1) < b'0' {
                        if self.zc(j - 1) == b'.' && j >= i + 2 && is_digit(self.zc(j - 2)) {
                            self.has_nonstd = true;
                            t |= 0x01;
                        } else {
                            self.i_err = j;
                            return -1;
                        }
                    }
                    if seen_e {
                        self.i_err = j;
                        return -1;
                    }
                    t |= 0x02;
                    seen_e = true;
                    let mut c = self.zc(j + 1);
                    if c == b'+' || c == b'-' {
                        j += 1;
                        c = self.zc(j + 1);
                    }
                    if !c.is_ascii_digit() {
                        self.i_err = j;
                        return -1;
                    }
                    j += 1;
                    continue;
                }
                break;
            }
            if self.zc(j - 1) < b'0' {
                if self.zc(j - 1) == b'.' && j >= i + 2 && is_digit(self.zc(j - 2)) {
                    self.has_nonstd = true;
                    t |= 0x01;
                } else {
                    self.i_err = j;
                    return -1;
                }
            }
        }
        // parse_number_finish:
        if self.zc(i) == b'+' {
            i += 1;
        }
        append_header(&mut self.blob, JSONB_INT + t, u64::from(j - i));
        self.blob
            .extend_from_slice(&self.json[i as usize..j as usize]);
        i64::from(j)
    }

    /// `jsonConvertTextToBlob`: translate all of the text.  On failure the
    /// blob is cleared and, if `ctx` is given, "malformed JSON" reported.
    fn convert_text_to_blob(&mut self, ctx: Option<&mut FuncContext<'_>>) -> bool {
        let mut i = self.translate_text_to_blob(0);
        if i > 0 {
            while is_space(self.zc(i as u32)) {
                i += 1;
            }
            if self.zc(i as u32) != 0 {
                i += json5_whitespace(&self.json, i as usize) as i64;
                if self.zc(i as u32) != 0 {
                    if let Some(c) = ctx {
                        c.result_error(b"malformed JSON");
                    }
                    self.blob.clear();
                    return true;
                }
                self.has_nonstd = true;
            }
        }
        if i <= 0 {
            if let Some(c) = ctx {
                c.result_error(b"malformed JSON");
            }
            self.blob.clear();
            return true;
        }
        false
    }
}

// ---------------------------------------------------------------------------
// JSONB to text
// ---------------------------------------------------------------------------

impl JsonParse {
    /// `jsonTranslateBlobToText`: render the element at `i` as JSON text.
    /// Returns the offset just past it.
    fn translate_blob_to_text(&mut self, i: u32, out: &mut JsonString) -> u32 {
        let (n, sz) = self.payload_size(i);
        if n == 0 {
            out.e_err |= JSTRING_MALFORMED;
            return self.n_blob() + 1;
        }
        let p0 = (i + n) as usize;
        let payload = |s: &Self| -> Vec<u8> { s.blob[p0..p0 + sz as usize].to_vec() };
        match self.blob[i as usize] & 0x0f {
            JSONB_NULL => {
                out.append_raw(b"null");
                return i + 1;
            }
            JSONB_TRUE => {
                out.append_raw(b"true");
                return i + 1;
            }
            JSONB_FALSE => {
                out.append_raw(b"false");
                return i + 1;
            }
            JSONB_INT | JSONB_FLOAT => {
                if sz == 0 {
                    out.e_err |= JSTRING_MALFORMED;
                } else {
                    out.append_raw(&self.blob[p0..p0 + sz as usize]);
                }
            }
            JSONB_INT5 => {
                let z_in = payload(self);
                if sz == 0 {
                    out.e_err |= JSTRING_MALFORMED;
                } else {
                    let mut k = 2usize;
                    let mut u: u64 = 0;
                    let mut overflow = false;
                    if z_in[0] == b'-' {
                        out.append_char(b'-');
                        k += 1;
                    } else if z_in[0] == b'+' {
                        k += 1;
                    }
                    while k < sz as usize {
                        if !is_xdigit(z_in[k]) {
                            out.e_err |= JSTRING_MALFORMED;
                            break;
                        } else if u >> 60 != 0 {
                            overflow = true;
                        } else {
                            u = u * 16 + u64::from(hex_to_int(z_in[k]));
                        }
                        k += 1;
                    }
                    if overflow {
                        out.append_raw(b"9.0e999");
                    } else {
                        out.append_raw(u.to_string().as_bytes());
                    }
                }
            }
            JSONB_FLOAT5 => {
                let z_in = payload(self);
                let sz = sz as usize;
                'f5: {
                    if sz == 0 {
                        out.e_err |= JSTRING_MALFORMED;
                        break 'f5;
                    }
                    let mut k = 0usize;
                    if z_in[0] == b'-' {
                        out.append_char(b'-');
                        if sz <= 1 {
                            out.e_err |= JSTRING_MALFORMED;
                            break 'f5;
                        }
                        k = 1;
                    }
                    if z_in[k] == b'.' {
                        out.append_char(b'0');
                    }
                    while k < sz {
                        out.append_char(z_in[k]);
                        if z_in[k] == b'.' && (k + 1 == sz || !is_digit(z_in[k + 1])) {
                            out.append_char(b'0');
                        }
                        k += 1;
                    }
                }
            }
            JSONB_TEXT | JSONB_TEXTJ => {
                out.append_char(b'"');
                out.append_raw(&self.blob[p0..p0 + sz as usize]);
                out.append_char(b'"');
            }
            JSONB_TEXT5 => {
                let z = payload(self);
                let mut zi = 0usize;
                let mut sz2 = sz as usize;
                out.append_char(b'"');
                while sz2 > 0 {
                    let mut k = 0;
                    while k < sz2 && (is_ok(z[zi + k]) || z[zi + k] == b'\'') {
                        k += 1;
                    }
                    if k > 0 {
                        out.append_raw(&z[zi..zi + k]);
                        if k >= sz2 {
                            break;
                        }
                        zi += k;
                        sz2 -= k;
                    }
                    if z[zi] == b'"' {
                        out.append_raw(b"\\\"");
                        zi += 1;
                        sz2 -= 1;
                        continue;
                    }
                    if z[zi] <= 0x1f {
                        out.append_control_char(z[zi]);
                        zi += 1;
                        sz2 -= 1;
                        continue;
                    }
                    if sz2 < 2 {
                        out.e_err |= JSTRING_MALFORMED;
                        break;
                    }
                    match z[zi + 1] {
                        b'\'' => out.append_char(b'\''),
                        b'v' => out.append_raw(b"\\u000b"),
                        b'x' => {
                            if sz2 < 4 {
                                out.e_err |= JSTRING_MALFORMED;
                                sz2 = 2;
                            } else {
                                out.append_raw(b"\\u00");
                                out.append_raw(&z[zi + 2..zi + 4]);
                                zi += 2;
                                sz2 -= 2;
                            }
                        }
                        b'0' => out.append_raw(b"\\u0000"),
                        b'\r' => {
                            if sz2 > 2 && z[zi + 2] == b'\n' {
                                zi += 1;
                                sz2 -= 1;
                            }
                        }
                        b'\n' => {}
                        0xe2 => {
                            if sz2 < 4
                                || z[zi + 2] != 0x80
                                || (z[zi + 3] != 0xa8 && z[zi + 3] != 0xa9)
                            {
                                out.e_err |= JSTRING_MALFORMED;
                                sz2 = 2;
                            } else {
                                zi += 2;
                                sz2 -= 2;
                            }
                        }
                        _ => out.append_raw(&z[zi..zi + 2]),
                    }
                    zi += 2;
                    sz2 -= 2;
                }
                out.append_char(b'"');
            }
            JSONB_TEXTRAW => {
                let z = payload(self);
                out.append_string(&z);
            }
            JSONB_ARRAY => {
                out.append_char(b'[');
                let mut j = i + n;
                let i_end = j + sz;
                self.i_depth = self.i_depth.wrapping_add(1);
                if u32::from(self.i_depth) > JSON_MAX_DEPTH {
                    out.too_deep();
                }
                while j < i_end && out.e_err == 0 {
                    j = self.translate_blob_to_text(j, out);
                    out.append_char(b',');
                }
                self.i_depth = self.i_depth.wrapping_sub(1);
                if j > i_end {
                    out.e_err |= JSTRING_MALFORMED;
                }
                if sz > 0 {
                    out.trim_one_char();
                }
                out.append_char(b']');
            }
            JSONB_OBJECT => {
                let mut x = 0u32;
                out.append_char(b'{');
                let mut j = i + n;
                let i_end = j + sz;
                self.i_depth = self.i_depth.wrapping_add(1);
                if u32::from(self.i_depth) > JSON_MAX_DEPTH {
                    out.too_deep();
                }
                while j < i_end && out.e_err == 0 {
                    j = self.translate_blob_to_text(j, out);
                    out.append_char(if x & 1 != 0 { b',' } else { b':' });
                    x += 1;
                }
                self.i_depth = self.i_depth.wrapping_sub(1);
                if x & 1 != 0 || j > i_end {
                    out.e_err |= JSTRING_MALFORMED;
                }
                if sz > 0 {
                    out.trim_one_char();
                }
                out.append_char(b'}');
            }
            _ => out.e_err |= JSTRING_MALFORMED,
        }
        i + n + sz
    }

    /// `jsonTranslateBlobToPrettyText`
    fn translate_blob_to_pretty_text(
        &mut self,
        i: u32,
        out: &mut JsonString,
        indent: &[u8],
        n_indent: &mut u32,
    ) -> u32 {
        let put_indent = |out: &mut JsonString, n: u32| {
            for _ in 0..n {
                out.append_raw(indent);
            }
        };
        let (n, sz) = self.payload_size(i);
        if n == 0 {
            out.e_err |= JSTRING_MALFORMED;
            return self.n_blob() + 1;
        }
        match self.blob[i as usize] & 0x0f {
            JSONB_ARRAY => {
                let mut j = i + n;
                let i_end = j + sz;
                out.append_char(b'[');
                if j < i_end {
                    out.append_char(b'\n');
                    *n_indent += 1;
                    if *n_indent >= JSON_MAX_DEPTH {
                        out.too_deep();
                    }
                    while out.e_err == 0 {
                        put_indent(out, *n_indent);
                        j = self.translate_blob_to_pretty_text(j, out, indent, n_indent);
                        if j >= i_end {
                            if j > i_end {
                                out.e_err |= JSTRING_MALFORMED;
                            }
                            break;
                        }
                        out.append_raw(b",\n");
                    }
                    out.append_char(b'\n');
                    *n_indent -= 1;
                    put_indent(out, *n_indent);
                }
                out.append_char(b']');
                i_end
            }
            JSONB_OBJECT => {
                let mut j = i + n;
                let i_end = j + sz;
                out.append_char(b'{');
                if j < i_end {
                    out.append_char(b'\n');
                    *n_indent += 1;
                    if *n_indent >= JSON_MAX_DEPTH {
                        out.too_deep();
                    }
                    self.i_depth = *n_indent as u16;
                    while out.e_err == 0 {
                        put_indent(out, *n_indent);
                        j = self.translate_blob_to_text(j, out);
                        if j > i_end {
                            out.e_err |= JSTRING_MALFORMED;
                            break;
                        }
                        out.append_raw(b": ");
                        j = self.translate_blob_to_pretty_text(j, out, indent, n_indent);
                        if j >= i_end {
                            break;
                        }
                        out.append_raw(b",\n");
                    }
                    out.append_char(b'\n');
                    *n_indent -= 1;
                    put_indent(out, *n_indent);
                }
                out.append_char(b'}');
                i_end
            }
            _ => self.translate_blob_to_text(i, out),
        }
    }

    /// `jsonbArrayCount`: the elements of the array at `i_root`.
    fn array_count(&self, i_root: u32) -> u32 {
        let (mut n, sz0) = self.payload_size(i_root);
        let i_end = i_root + n + sz0;
        let mut k = 0;
        let mut i = i_root + n;
        let mut sz;
        while n > 0 && i < i_end {
            (n, sz) = self.payload_size(i);
            i += sz + n;
            k += 1;
        }
        k
    }

    /// `jsonAfterEditSizeAdjust`: fix the size of the container at
    /// `i_root` after an edit inside it.
    fn after_edit_size_adjust(&mut self, i_root: u32) {
        let sz = self.payload_size_unchecked(i_root) as i64 + self.delta;
        self.delta += self.change_payload_size(i_root, sz as u32);
    }

    /// `jsonBlobEdit`: replace `n_del` bytes at `i_del` with `ins` (or with
    /// `n_ins` bytes the caller fills in).
    fn blob_edit(&mut self, i_del: u32, n_del: u32, ins: Option<&[u8]>, n_ins: u32) {
        let d = i64::from(n_ins) - i64::from(n_del);
        let (i_del, n_del, n_ins_u) = (i_del as usize, n_del as usize, n_ins as usize);
        if (-8..0).contains(&d) {
            if let Some(a) = ins {
                if blob_overwrite(
                    &mut self.blob[i_del..i_del + n_del],
                    &a[..n_ins_u],
                    (-d) as u32,
                ) {
                    return;
                }
            }
        }
        if d != 0 {
            self.blob
                .splice(i_del..i_del + n_del, std::iter::repeat(0u8).take(n_ins_u));
            self.delta += d;
        }
        if n_ins > 0 {
            if let Some(a) = ins {
                self.blob[i_del..i_del + n_ins_u].copy_from_slice(&a[..n_ins_u]);
            }
        }
    }
}

/// `jsonBlobOverwrite`: write `ins` over `out` (`d` bytes longer) by
/// widening its header, if that can be done.
fn blob_overwrite(out: &mut [u8], ins: &[u8], d: u32) -> bool {
    const TYPE: [u8; 8] = [0xc0, 0xd0, 0, 0xe0, 0, 0, 0, 0xf0];
    if ins[0] & 0x0f <= 2 {
        return false;
    }
    let (mut i, sz_hdr): (usize, usize) = match ins[0] >> 4 {
        12 => {
            if (1u32 << d) & 0x8a == 0 {
                return false;
            }
            (d as usize + 2, 2)
        }
        13 => {
            if d != 2 && d != 6 {
                return false;
            }
            (d as usize + 3, 3)
        }
        14 => {
            if d != 4 {
                return false;
            }
            (9, 5)
        }
        15 => return false,
        _ => {
            if (1u32 << d) & 0x116 == 0 {
                return false;
            }
            (d as usize + 1, 1)
        }
    };
    out[0] = (ins[0] & 0x0f) | TYPE[i - 2];
    let n_ins = ins.len();
    out[i..i + n_ins - sz_hdr].copy_from_slice(&ins[sz_hdr..]);
    let mut sz_payload = (n_ins - sz_hdr) as u64;
    loop {
        i -= 1;
        out[i] = sz_payload as u8;
        if i == 1 {
            break;
        }
        sz_payload >>= 8;
    }
    true
}

/// `jsonBytesToBypass`: the escaped line breaks at the start of `z`.
fn bytes_to_bypass(z: &[u8]) -> usize {
    let n = z.len();
    let mut i = 0;
    while i + 1 < n {
        if z[i] != b'\\' {
            return i;
        }
        if z[i + 1] == b'\n' {
            i += 2;
            continue;
        }
        if z[i + 1] == b'\r' {
            if i + 2 < n && z[i + 2] == b'\n' {
                i += 3;
            } else {
                i += 2;
            }
            continue;
        }
        if z[i + 1] == 0xe2
            && i + 3 < n
            && z[i + 2] == 0x80
            && (z[i + 3] == 0xa8 || z[i + 3] == 0xa9)
        {
            i += 4;
            continue;
        }
        break;
    }
    i
}

/// `jsonUnescapeOneChar`: decode the escape at the start of `z` (which
/// begins with a backslash).  Returns its size and the character
/// (`JSON_INVALID_CHAR` if bad).
fn unescape_one_char(z: &[u8]) -> (u32, u32) {
    let n = z.len() as u32;
    if n < 2 {
        return (n, JSON_INVALID_CHAR);
    }
    match z[1] {
        b'u' => {
            if n < 6 {
                return (n, JSON_INVALID_CHAR);
            }
            let v = hex4(z, 2);
            if v & 0xfc00 == 0xd800 && n >= 12 && z[6] == b'\\' && z[7] == b'u' {
                let vlo = hex4(z, 8);
                if vlo & 0xfc00 == 0xdc00 {
                    return (12, ((v & 0x3ff) << 10) + (vlo & 0x3ff) + 0x10000);
                }
            }
            (6, v)
        }
        b'b' => (2, 0x08),
        b'f' => (2, 0x0c),
        b'n' => (2, u32::from(b'\n')),
        b'r' => (2, u32::from(b'\r')),
        b't' => (2, u32::from(b'\t')),
        b'v' => (2, 0x0b),
        b'0' => (
            2,
            if n > 2 && is_digit(z[2]) {
                JSON_INVALID_CHAR
            } else {
                0
            },
        ),
        b'\'' | b'"' | b'/' | b'\\' => (2, u32::from(z[1])),
        b'x' => {
            if n < 4 {
                return (n, JSON_INVALID_CHAR);
            }
            (
                4,
                (u32::from(hex_to_int(z[2])) << 4) | u32::from(hex_to_int(z[3])),
            )
        }
        0xe2 | b'\r' | b'\n' => {
            let n_skip = bytes_to_bypass(z);
            if n_skip == 0 {
                (n, JSON_INVALID_CHAR)
            } else if n_skip as u32 == n {
                (n, 0)
            } else if z[n_skip] == b'\\' {
                let (s, c) = unescape_one_char(&z[n_skip..]);
                (n_skip as u32 + s, c)
            } else {
                let (c, s) = utf8_read_limited(&z[n_skip..]);
                (n_skip as u32 + s as u32, c)
            }
        }
        _ => (2, JSON_INVALID_CHAR),
    }
}

/// One character of a label for `jsonLabelCompareEscaped`.
fn label_char(z: &mut &[u8], raw: bool) -> u32 {
    if z.is_empty() {
        return 0;
    }
    if raw || z[0] != b'\\' {
        let c = u32::from(z[0]);
        if c >= 0xc0 {
            let (c, sz) = utf8_read_limited(z);
            *z = &z[sz..];
            c
        } else {
            *z = &z[1..];
            c
        }
    } else {
        let (n, c) = unescape_one_char(z);
        *z = &z[n as usize..];
        c
    }
}

/// `jsonLabelCompare`: whether two labels are the same once unescaped.
fn label_compare(left: &[u8], raw_left: bool, right: &[u8], raw_right: bool) -> bool {
    if raw_left && raw_right {
        return left == right;
    }
    let (mut l, mut r) = (left, right);
    loop {
        let cl = label_char(&mut l, raw_left);
        let cr = label_char(&mut r, raw_right);
        if cl != cr {
            return false;
        }
        if cl == 0 {
            return true;
        }
    }
}

// ---------------------------------------------------------------------------
// Searching and editing by path
// ---------------------------------------------------------------------------

impl JsonParse {
    /// `jsonCreateEditSubstructure`: the JSONB to insert for the rest of
    /// a path (`path[pos..]`) that does not exist yet.
    fn create_edit_substructure(&mut self, path: &[u8], pos: usize) -> (u32, JsonParse) {
        let mut ins = JsonParse::default();
        if at(path, pos) == 0 {
            ins.blob = self.ins.clone();
            return (0, ins);
        }
        ins.blob = vec![if at(path, pos) == b'.' {
            JSONB_OBJECT
        } else {
            JSONB_ARRAY
        }];
        ins.e_edit = self.e_edit;
        ins.ins = self.ins.clone();
        ins.i_depth = self.i_depth.wrapping_add(1);
        if u32::from(ins.i_depth) >= JSON_MAX_DEPTH {
            return (JSON_LOOKUP_TOODEEP, ins);
        }
        let rc = ins.lookup_step(0, path, pos, 0);
        self.i_depth = self.i_depth.wrapping_sub(1);
        (rc, ins)
    }

    /// `jsonLookupStep`: find (and with `e_edit` set, change) the element
    /// the path `path[pos..]` names, starting at the element at `i_root`
    /// (`i_label` is its label if it is an object's value).  Returns its
    /// offset or a `JSON_LOOKUP_*` code.
    fn lookup_step(&mut self, mut i_root: u32, path: &[u8], pos: usize, i_label: u32) -> u32 {
        let pc = |k: usize| at(path, pos + k);
        if pc(0) == 0 {
            if self.e_edit != 0 {
                let (n, mut sz) = self.payload_size(i_root);
                sz += n;
                match self.e_edit {
                    JEDIT_DEL => {
                        if i_label > 0 {
                            sz += i_root - i_label;
                            i_root = i_label;
                        }
                        self.blob_edit(i_root, sz, None, 0);
                    }
                    JEDIT_INS => {}
                    JEDIT_AINS => {
                        if pos == 0 || path[pos - 1] != b']' {
                            return JSON_LOOKUP_NOTARRAY;
                        }
                        let ins = self.ins.clone();
                        self.blob_edit(i_root, 0, Some(&ins), ins.len() as u32);
                    }
                    _ => {
                        let ins = self.ins.clone();
                        self.blob_edit(i_root, sz, Some(&ins), ins.len() as u32);
                    }
                }
            }
            self.i_label = i_label;
            return i_root;
        }
        if pc(0) == b'.' {
            let mut raw_key = true;
            let x = self.bz(i_root);
            let pos = pos + 1;
            let pc = |k: usize| at(path, pos + k);
            let (key, i): (Vec<u8>, usize);
            if pc(0) == b'"' {
                let mut k = 1;
                while pc(k) != 0 && pc(k) != b'"' {
                    if pc(k) == b'\\' && pc(k + 1) != 0 {
                        k += 1;
                    }
                    k += 1;
                }
                key = path[pos + 1..pos + k].to_vec();
                if pc(k) != 0 {
                    k += 1;
                } else {
                    return JSON_LOOKUP_PATHERROR;
                }
                i = k;
                raw_key = !key.contains(&b'\\');
            } else {
                let mut k = 0;
                while pc(k) != 0 && pc(k) != b'.' && pc(k) != b'[' {
                    k += 1;
                }
                if k == 0 {
                    return JSON_LOOKUP_PATHERROR;
                }
                key = path[pos..pos + k].to_vec();
                i = k;
            }
            if x & 0x0f != JSONB_OBJECT {
                return JSON_LOOKUP_NOTFOUND;
            }
            let (n, sz) = self.payload_size(i_root);
            let mut j = i_root + n;
            let i_end = j + sz;
            while j < i_end {
                let x = self.bz(j) & 0x0f;
                if !(JSONB_TEXT..=JSONB_TEXTRAW).contains(&x) {
                    return JSON_LOOKUP_ERROR;
                }
                let (n, sz) = self.payload_size(j);
                if n == 0 {
                    return JSON_LOOKUP_ERROR;
                }
                let k = j + n;
                if k + sz >= i_end {
                    return JSON_LOOKUP_ERROR;
                }
                let raw_label = x == JSONB_TEXT || x == JSONB_TEXTRAW;
                if label_compare(
                    &key,
                    raw_key,
                    &self.blob[k as usize..(k + sz) as usize],
                    raw_label,
                ) {
                    let v = k + sz;
                    if self.bz(v) & 0x0f > JSONB_OBJECT {
                        return JSON_LOOKUP_ERROR;
                    }
                    let (n, sz) = self.payload_size(v);
                    if n == 0 || v + n + sz > i_end {
                        return JSON_LOOKUP_ERROR;
                    }
                    self.i_depth = self.i_depth.wrapping_add(1);
                    if u32::from(self.i_depth) >= JSON_MAX_DEPTH {
                        return JSON_LOOKUP_TOODEEP;
                    }
                    let rc = self.lookup_step(v, path, pos + i, j);
                    self.i_depth = self.i_depth.wrapping_sub(1);
                    if self.delta != 0 {
                        self.after_edit_size_adjust(i_root);
                    }
                    return rc;
                }
                j = k + sz;
                if self.bz(j) & 0x0f > JSONB_OBJECT {
                    return JSON_LOOKUP_ERROR;
                }
                let (n, sz) = self.payload_size(j);
                if n == 0 {
                    return JSON_LOOKUP_ERROR;
                }
                j += n + sz;
            }
            if j > i_end {
                return JSON_LOOKUP_ERROR;
            }
            if self.e_edit >= JEDIT_INS {
                if self.e_edit == JEDIT_AINS && !cstr(&path[pos + i..]).ends_with(b"]") {
                    return JSON_LOOKUP_NOTARRAY;
                }
                let mut ix = Vec::new();
                append_header(
                    &mut ix,
                    if raw_key { JSONB_TEXTRAW } else { JSONB_TEXT5 },
                    key.len() as u64,
                );
                let (rc, v) = self.create_edit_substructure(path, pos + i);
                if !lookup_is_error(rc) {
                    let n_ins = ix.len() + key.len() + v.blob.len();
                    self.blob_edit(j, 0, None, n_ins as u32);
                    let mut k = j as usize;
                    self.blob[k..k + ix.len()].copy_from_slice(&ix);
                    k += ix.len();
                    self.blob[k..k + key.len()].copy_from_slice(&key);
                    k += key.len();
                    self.blob[k..k + v.blob.len()].copy_from_slice(&v.blob);
                    if self.delta != 0 {
                        self.after_edit_size_adjust(i_root);
                    }
                }
                return rc;
            }
        } else if pc(0) == b'[' {
            let mut kk: u64 = 0;
            let x = self.bz(i_root) & 0x0f;
            if x != JSONB_ARRAY {
                return JSON_LOOKUP_NOTFOUND;
            }
            let (n, sz) = self.payload_size(i_root);
            let mut i = 1;
            while is_digit(pc(i)) {
                if kk < 0xffff_ffff {
                    kk = kk * 10 + u64::from(pc(i) - b'0');
                }
                i += 1;
            }
            if i < 2 || pc(i) != b']' {
                if pc(1) == b'#' {
                    kk = u64::from(self.array_count(i_root));
                    i = 2;
                    if pc(2) == b'-' && is_digit(pc(3)) {
                        let mut nn: u64 = 0;
                        i = 3;
                        loop {
                            if nn < 0xffff_ffff {
                                nn = nn * 10 + u64::from(pc(i) - b'0');
                            }
                            i += 1;
                            if !is_digit(pc(i)) {
                                break;
                            }
                        }
                        if nn > kk {
                            return JSON_LOOKUP_NOTFOUND;
                        }
                        kk -= nn;
                    }
                    if pc(i) != b']' {
                        return JSON_LOOKUP_PATHERROR;
                    }
                } else {
                    return JSON_LOOKUP_PATHERROR;
                }
            }
            let mut j = i_root + n;
            let i_end = j + sz;
            while j < i_end {
                if kk == 0 {
                    self.i_depth = self.i_depth.wrapping_add(1);
                    if u32::from(self.i_depth) >= JSON_MAX_DEPTH {
                        return JSON_LOOKUP_TOODEEP;
                    }
                    let rc = self.lookup_step(j, path, pos + i + 1, 0);
                    self.i_depth = self.i_depth.wrapping_sub(1);
                    if self.delta != 0 {
                        self.after_edit_size_adjust(i_root);
                    }
                    return rc;
                }
                kk -= 1;
                let (n, sz) = self.payload_size(j);
                if n == 0 {
                    return JSON_LOOKUP_ERROR;
                }
                j += n + sz;
            }
            if j > i_end {
                return JSON_LOOKUP_ERROR;
            }
            if kk > 0 {
                return JSON_LOOKUP_NOTFOUND;
            }
            if self.e_edit >= JEDIT_INS {
                let (rc, v) = self.create_edit_substructure(path, pos + i + 1);
                if !lookup_is_error(rc) {
                    self.blob_edit(j, 0, Some(&v.blob), v.blob.len() as u32);
                }
                if self.delta != 0 {
                    self.after_edit_size_adjust(i_root);
                }
                return rc;
            }
        } else {
            return JSON_LOOKUP_PATHERROR;
        }
        JSON_LOOKUP_NOTFOUND
    }
}

// ---------------------------------------------------------------------------
// Results and arguments
// ---------------------------------------------------------------------------

/// `jsonReturnTextJsonFromBlob`: the JSONB `blob` as JSON text.
fn return_text_json_from_blob(ctx: &mut FuncContext<'_>, blob: &[u8]) {
    let mut x = JsonParse {
        blob: blob.to_vec(),
        ..Default::default()
    };
    let mut s = JsonString::default();
    x.translate_blob_to_text(0, &mut s);
    return_string(&mut s, ctx, 0);
}

/// `jsonReturnFromBlob`: the element at `i` as an SQL value; arrays and
/// objects as JSON text (`e_mode` 1) or JSONB (2), or as the function
/// returns (0).
fn return_from_blob(p: &JsonParse, i: u32, ctx: &mut FuncContext<'_>, mut e_mode: u8, flags: u32) {
    let (mut n, mut sz) = p.payload_size(i);
    if n == 0 {
        ctx.result_error(b"malformed JSON");
        return;
    }
    let malformed = |ctx: &mut FuncContext<'_>| ctx.result_error(b"malformed JSON");
    let slice = |n: u32, sz: u32| &p.blob[(i + n) as usize..(i + n + sz) as usize];
    let to_double = |ctx: &mut FuncContext<'_>, z: &[u8]| {
        let r = atof(z);
        if r.rc <= 0 {
            ctx.result_error(b"malformed JSON");
        } else {
            ctx.result_double(r.value);
        }
    };
    match p.blob[i as usize] & 0x0f {
        JSONB_NULL => {
            if sz != 0 {
                return malformed(ctx);
            }
            ctx.result_null();
        }
        JSONB_TRUE => {
            if sz != 0 {
                return malformed(ctx);
            }
            ctx.result_int(1);
        }
        JSONB_FALSE => {
            if sz != 0 {
                return malformed(ctx);
            }
            ctx.result_int(0);
        }
        JSONB_INT5 | JSONB_INT => {
            if sz == 0 {
                return malformed(ctx);
            }
            let mut neg = false;
            if p.blob[(i + n) as usize] == b'-' {
                if sz < 2 {
                    return malformed(ctx);
                }
                n += 1;
                sz -= 1;
                neg = true;
            }
            let z = cstr(slice(n, sz)).to_vec();
            let (v, st) = dec_or_hex_to_i64(&z);
            match st {
                AtoiStatus::Ok => {
                    if v < 0 {
                        let r = v as u64 as f64;
                        ctx.result_double(if neg { -r } else { r });
                    } else {
                        ctx.result_int(if neg { -v } else { v });
                    }
                }
                AtoiStatus::TwoPow63 if neg => ctx.result_int(i64::MIN),
                AtoiStatus::ExtraText => malformed(ctx),
                _ => {
                    if neg {
                        n -= 1;
                        sz += 1;
                    }
                    to_double(ctx, cstr(slice(n, sz)));
                }
            }
        }
        JSONB_FLOAT5 | JSONB_FLOAT => {
            if sz == 0 {
                return malformed(ctx);
            }
            to_double(ctx, cstr(slice(n, sz)));
        }
        JSONB_TEXTRAW | JSONB_TEXT => ctx.result_text(slice(n, sz)),
        JSONB_TEXT5 | JSONB_TEXTJ => {
            let z = slice(n, sz);
            let mut out = Vec::with_capacity(z.len());
            let mut k = 0usize;
            while k < z.len() {
                let c = z[k];
                if c == b'\\' {
                    let (sz_esc, v) = unescape_one_char(&z[k..]);
                    if v <= 0x7f {
                        out.push(v as u8);
                    } else if v <= 0x7ff {
                        out.push((0xc0 | (v >> 6)) as u8);
                        out.push((0x80 | (v & 0x3f)) as u8);
                    } else if v < 0x10000 {
                        out.push((0xe0 | (v >> 12)) as u8);
                        out.push((0x80 | ((v >> 6) & 0x3f)) as u8);
                        out.push((0x80 | (v & 0x3f)) as u8);
                    } else if v == JSON_INVALID_CHAR {
                        // Silently ignore illegal unicode.
                    } else {
                        out.push((0xf0 | (v >> 18)) as u8);
                        out.push((0x80 | ((v >> 12) & 0x3f)) as u8);
                        out.push((0x80 | ((v >> 6) & 0x3f)) as u8);
                        out.push((0x80 | (v & 0x3f)) as u8);
                    }
                    k += sz_esc as usize;
                } else {
                    out.push(c);
                    k += 1;
                }
            }
            ctx.result_text(&out);
        }
        JSONB_ARRAY | JSONB_OBJECT => {
            if e_mode == 0 {
                e_mode = if flags & JSON_BLOB != 0 { 2 } else { 1 };
            }
            let whole = &p.blob[i as usize..(i + n + sz) as usize];
            if e_mode == 2 {
                ctx.result_blob(whole);
            } else {
                return_text_json_from_blob(ctx, whole);
            }
        }
        _ => malformed(ctx),
    }
}

/// `jsonArgIsJsonb`: whether `arg` is a blob that looks like JSONB (then
/// loaded into `p`).
fn arg_is_jsonb(arg: &mut Mem, p: &mut JsonParse) -> bool {
    if arg.value_type() != BLOB {
        return false;
    }
    p.blob = arg.value_blob().map(<[u8]>::to_vec).unwrap_or_default();
    if !p.blob.is_empty() {
        let c = p.blob[0];
        if c & 0x0f <= JSONB_OBJECT {
            let (n, sz) = p.payload_size(0);
            if n > 0
                && sz + n == p.n_blob()
                && (c & 0x0f > JSONB_FALSE || sz == 0)
                && (sz > 7
                    || (c != 0x7b && c != 0x5b && !is_digit(c))
                    || p.validity_check(0, p.n_blob(), 1) == 0)
            {
                return true;
            }
        }
    }
    p.blob.clear();
    false
}

/// The value as UTF-8 text (`sqlite3_value_text`).
fn value_text(m: &mut Mem) -> Option<Vec<u8>> {
    m.value_text(Encoding::Utf8).map(<[u8]>::to_vec)
}

/// `jsonParseFuncArg`: the JSON argument `arg` as JSONB.  `None` for NULL
/// and on errors (reported, unless `JSON_KEEPERROR`, which instead
/// returns a parse with `n_err` set).
fn parse_func_arg(ctx: &mut FuncContext<'_>, arg: &mut Mem, flgs: u32) -> Option<JsonParse> {
    let e_type = arg.value_type();
    if e_type == NULL {
        return None;
    }
    if flgs & JSON_NOCACHE == 0 && e_type == TEXT {
        if let Some(z) = arg.value_text(Encoding::Utf8) {
            if let Some(p) = cache_search(ctx, z) {
                return Some(p);
            }
        }
    }
    let mut p = JsonParse::default();
    if e_type == BLOB && arg_is_jsonb(arg, &mut p) {
        return Some(p);
    }
    let z = value_text(arg).unwrap_or_default();
    let mut p = JsonParse::from_text(&z);
    if p.n_json == 0 {
        if flgs & JSON_KEEPERROR != 0 {
            p.n_err = 1;
            return Some(p);
        }
        ctx.result_error(b"malformed JSON");
        return None;
    }
    let keep = flgs & JSON_KEEPERROR != 0;
    if p.convert_text_to_blob(if keep { None } else { Some(ctx) }) {
        if keep {
            p.n_err = 1;
            return Some(p);
        }
        return None;
    }
    cache_insert(ctx, &p);
    Some(p)
}

/// `jsonFunctionArgToBlob`: an SQL value to insert, as JSONB.
fn function_arg_to_blob(ctx: &mut FuncContext<'_>, arg: &mut Mem) -> Option<JsonParse> {
    let mut p = JsonParse::default();
    match arg.value_type() {
        BLOB => {
            if !arg_is_jsonb(arg, &mut p) {
                ctx.result_error(b"JSON cannot hold BLOB values");
                return None;
            }
        }
        TEXT => {
            let z = value_text(arg).unwrap_or_default();
            if arg.value_subtype() == JSON_SUBTYPE {
                p = JsonParse::from_text(&z);
                if p.convert_text_to_blob(Some(ctx)) {
                    ctx.result_error(b"malformed JSON");
                    return None;
                }
            } else {
                p.append_node(JSONB_TEXTRAW, z.len() as u64, Some(&z));
            }
        }
        FLOAT => {
            let z = value_text(arg).unwrap_or_default();
            if at(&z, 0) == b'I' {
                p.append_node(JSONB_FLOAT, 5, Some(b"9e999"));
            } else if at(&z, 0) == b'-' && at(&z, 1) == b'I' {
                p.append_node(JSONB_FLOAT, 6, Some(b"-9e999"));
            } else {
                p.append_node(JSONB_FLOAT, z.len() as u64, Some(&z));
            }
        }
        INTEGER => {
            let z = value_text(arg).unwrap_or_default();
            p.append_node(JSONB_INT, z.len() as u64, Some(&z));
        }
        _ => p.blob = vec![0x00],
    }
    Some(p)
}

/// `%Q`: `z` as an SQL string literal.
fn sql_quote(z: &[u8]) -> Vec<u8> {
    let mut q = vec![b'\''];
    for &c in z {
        q.push(c);
        if c == b'\'' {
            q.push(b'\'');
        }
    }
    q.push(b'\'');
    q
}

/// `jsonBadPathError`
fn bad_path_error(ctx: &mut FuncContext<'_>, path: &[u8], rc: u32) {
    let path = cstr(path);
    let msg = match rc {
        JSON_LOOKUP_NOTARRAY => [b"not an array element: ".as_slice(), &sql_quote(path)].concat(),
        JSON_LOOKUP_ERROR => b"malformed JSON".to_vec(),
        JSON_LOOKUP_TOODEEP => b"JSON path too deep".to_vec(),
        _ => [b"bad JSON path: ".as_slice(), &sql_quote(path)].concat(),
    };
    ctx.result_error(&msg);
}

/// `jsonReturnParse`: the parse as the result, JSON text or JSONB.
fn return_parse(ctx: &mut FuncContext<'_>, p: &mut JsonParse, flags: u32) {
    if flags & JSON_BLOB != 0 {
        ctx.result_blob(&p.blob);
    } else {
        let mut s = JsonString::default();
        p.delta = 0;
        p.translate_blob_to_text(0, &mut s);
        return_string(&mut s, ctx, flags);
        ctx.result_subtype(JSON_SUBTYPE);
    }
}

/// A path argument with C's NUL terminator.
fn path_arg(m: &mut Mem) -> Option<Vec<u8>> {
    let mut z = value_text(m)?;
    z.push(0);
    Some(z)
}

// ---------------------------------------------------------------------------
// The SQL functions
// ---------------------------------------------------------------------------

/// `jsonQuoteFunc`: `json_quote(X)`.
fn quote_func(ctx: &mut FuncContext<'_>, argv: &mut [Mem], flags: u32) {
    let mut jx = JsonString::default();
    jx.append_sql_value(&mut argv[0]);
    return_string(&mut jx, ctx, flags);
    ctx.result_subtype(JSON_SUBTYPE);
}

/// `jsonArrayFunc`: `json_array(...)`.
fn array_func(ctx: &mut FuncContext<'_>, argv: &mut [Mem], flags: u32) {
    let mut jx = JsonString::default();
    jx.append_char(b'[');
    for a in argv.iter_mut() {
        jx.append_separator();
        jx.append_sql_value(a);
    }
    jx.append_char(b']');
    return_string(&mut jx, ctx, flags);
    ctx.result_subtype(JSON_SUBTYPE);
}

/// `jsonArrayLengthFunc`: `json_array_length(J[,P])`.
fn array_length_func(ctx: &mut FuncContext<'_>, argv: &mut [Mem], _flags: u32) {
    let Some(mut p) = parse_func_arg(ctx, &mut argv[0], 0) else {
        return;
    };
    let mut err = false;
    let mut i = 0;
    if argv.len() == 2 {
        let Some(path) = path_arg(&mut argv[1]) else {
            return;
        };
        i = if path[0] == b'$' {
            p.lookup_step(0, &path, 1, 0)
        } else {
            p.lookup_step(0, b"@\0", 0, 0)
        };
        if lookup_is_error(i) {
            if i != JSON_LOOKUP_NOTFOUND {
                bad_path_error(ctx, &path, i);
            }
            err = true;
            i = 0;
        }
    }
    let mut cnt = 0;
    if p.bz(i) & 0x0f == JSONB_ARRAY {
        cnt = p.array_count(i);
    }
    if !err {
        ctx.result_int(i64::from(cnt));
    }
}

/// `jsonAllAlphanum`
fn all_alphanum(z: &[u8]) -> bool {
    z.iter().all(|&c| is_alnum(c) || c == b'_')
}

/// `jsonExtractFunc`: `json_extract()`, `jsonb_extract()`, `->` and `->>`.
fn extract_func(ctx: &mut FuncContext<'_>, argv: &mut [Mem], flags: u32) {
    let argc = argv.len();
    if argc < 2 {
        return;
    }
    let Some(mut p) = parse_func_arg(ctx, &mut argv[0], 0) else {
        return;
    };
    let mut jx = JsonString::default();
    if argc > 2 {
        jx.append_char(b'[');
    }
    for arg in argv[1..].iter_mut() {
        let Some(path) = path_arg(arg) else {
            return;
        };
        let zp = cstr(&path);
        let j = if zp.first() == Some(&b'$') {
            p.lookup_step(0, &path, 1, 0)
        } else if flags & JSON_ABPATH != 0 {
            // The -> and ->> operators accept abbreviated paths: "x"
            // means "$.x" and an integer N means "$[N]".
            let mut ab = Vec::new();
            if arg.value_type() == INTEGER {
                ab.push(b'[');
                if zp.first() == Some(&b'-') {
                    ab.push(b'#');
                }
                ab.extend_from_slice(zp);
                ab.push(b']');
            } else if all_alphanum(zp) {
                ab.push(b'.');
                ab.extend_from_slice(zp);
            } else if zp.first() == Some(&b'[') && zp.len() >= 3 && zp.last() == Some(&b']') {
                ab.extend_from_slice(zp);
            } else {
                ab.extend_from_slice(b".\"");
                ab.extend_from_slice(zp);
                ab.push(b'"');
            }
            ab.push(0);
            p.lookup_step(0, &ab, 0, 0)
        } else {
            bad_path_error(ctx, &path, 0);
            return;
        };
        if j < p.n_blob() {
            if argc == 2 {
                if flags & JSON_JSON != 0 {
                    let mut s = JsonString::default();
                    p.translate_blob_to_text(j, &mut s);
                    return_string(&mut s, ctx, 0);
                    ctx.result_subtype(JSON_SUBTYPE);
                } else {
                    return_from_blob(&p, j, ctx, 0, flags);
                    if flags & (JSON_SQL | JSON_BLOB) == 0 && p.bz(j) & 0x0f >= JSONB_ARRAY {
                        ctx.result_subtype(JSON_SUBTYPE);
                    }
                }
            } else {
                jx.append_separator();
                p.translate_blob_to_text(j, &mut jx);
            }
        } else if j == JSON_LOOKUP_NOTFOUND {
            if argc == 2 {
                return;
            }
            jx.append_separator();
            jx.append_raw(b"null");
        } else {
            bad_path_error(ctx, &path, j);
            return;
        }
    }
    if argc > 2 {
        jx.append_char(b']');
        return_string(&mut jx, ctx, flags);
        if flags & JSON_BLOB == 0 {
            ctx.result_subtype(JSON_SUBTYPE);
        }
    }
}

// `jsonMergePatch` results.
const JSON_MERGE_OK: i32 = 0;
const JSON_MERGE_BADTARGET: i32 = 1;
const JSON_MERGE_BADPATCH: i32 = 2;
const JSON_MERGE_TOODEEP: i32 = 4;

/// `jsonMergePatch`: RFC 7396 MergePatch of `patch` (at `i_patch`) into
/// `target` (at `i_target`).
fn merge_patch(
    target: &mut JsonParse,
    i_target: u32,
    patch: &JsonParse,
    i_patch: u32,
    i_depth: u32,
) -> i32 {
    let pb = &patch.blob;
    let x = pb[i_patch as usize] & 0x0f;
    if x != JSONB_OBJECT {
        let (n, sz) = patch.payload_size(i_patch);
        let sz_patch = n + sz;
        let (n, sz) = target.payload_size(i_target);
        let sz_target = n + sz;
        let ins = &pb[i_patch as usize..(i_patch + sz_patch) as usize];
        target.blob_edit(i_target, sz_target, Some(ins), sz_patch);
        return JSON_MERGE_OK;
    }
    let x = target.blob[i_target as usize] & 0x0f;
    if x != JSONB_OBJECT {
        let (n, sz) = target.payload_size(i_target);
        target.blob_edit(i_target + n, sz, None, 0);
        let x = target.blob[i_target as usize];
        target.blob[i_target as usize] = (x & 0xf0) | JSONB_OBJECT;
    }
    let (n, sz) = patch.payload_size(i_patch);
    if n == 0 {
        return JSON_MERGE_BADPATCH;
    }
    let mut i_p_cursor = i_patch + n;
    let i_p_end = i_p_cursor + sz;
    let (n, sz) = target.payload_size(i_target);
    if n == 0 {
        return JSON_MERGE_BADTARGET;
    }
    let i_t_start = i_target + n;
    let i_t_end_be = i_t_start + sz;

    while i_p_cursor < i_p_end {
        let i_p_label = i_p_cursor;
        let e_p_label = pb[i_p_cursor as usize] & 0x0f;
        if !(JSONB_TEXT..=JSONB_TEXTRAW).contains(&e_p_label) {
            return JSON_MERGE_BADPATCH;
        }
        let (n_p_label, sz_p_label) = patch.payload_size(i_p_cursor);
        if n_p_label == 0 {
            return JSON_MERGE_BADPATCH;
        }
        let i_p_value = i_p_cursor + n_p_label + sz_p_label;
        if i_p_value >= i_p_end {
            return JSON_MERGE_BADPATCH;
        }
        let (n_p_value, sz_p_value) = patch.payload_size(i_p_value);
        if n_p_value == 0 {
            return JSON_MERGE_BADPATCH;
        }
        i_p_cursor = i_p_value + n_p_value + sz_p_value;
        if i_p_cursor > i_p_end {
            return JSON_MERGE_BADPATCH;
        }

        let mut i_t_cursor = i_t_start;
        let i_t_end = (i64::from(i_t_end_be) + target.delta) as u32;
        let (mut i_t_label, mut n_t_label, mut sz_t_label) = (0, 0, 0);
        let (mut n_t_value, mut sz_t_value, mut i_t_value) = (0, 0, 0);
        while i_t_cursor < i_t_end {
            i_t_label = i_t_cursor;
            let e_t_label = target.blob[i_t_cursor as usize] & 0x0f;
            if !(JSONB_TEXT..=JSONB_TEXTRAW).contains(&e_t_label) {
                return JSON_MERGE_BADTARGET;
            }
            (n_t_label, sz_t_label) = target.payload_size(i_t_cursor);
            if n_t_label == 0 {
                return JSON_MERGE_BADTARGET;
            }
            i_t_value = i_t_label + n_t_label + sz_t_label;
            if i_t_value >= i_t_end {
                return JSON_MERGE_BADTARGET;
            }
            (n_t_value, sz_t_value) = target.payload_size(i_t_value);
            if n_t_value == 0 {
                return JSON_MERGE_BADTARGET;
            }
            if i_t_value + n_t_value + sz_t_value > i_t_end {
                return JSON_MERGE_BADTARGET;
            }
            let pl = (i_p_label + n_p_label) as usize;
            let tl = (i_t_label + n_t_label) as usize;
            let is_equal = label_compare(
                &pb[pl..pl + sz_p_label as usize],
                e_p_label == JSONB_TEXT || e_p_label == JSONB_TEXTRAW,
                &target.blob[tl..tl + sz_t_label as usize],
                e_t_label == JSONB_TEXT || e_t_label == JSONB_TEXTRAW,
            );
            if is_equal {
                break;
            }
            i_t_cursor = i_t_value + n_t_value + sz_t_value;
        }
        let x = pb[i_p_value as usize] & 0x0f;
        if i_t_cursor < i_t_end {
            if x == 0 {
                target.blob_edit(
                    i_t_label,
                    n_t_label + sz_t_label + n_t_value + sz_t_value,
                    None,
                    0,
                );
            } else {
                let saved_delta = target.delta;
                target.delta = 0;
                if i_depth >= JSON_MAX_DEPTH {
                    return JSON_MERGE_TOODEEP;
                }
                let rc = merge_patch(target, i_t_value, patch, i_p_value, i_depth + 1);
                if rc != 0 {
                    return rc;
                }
                target.delta += saved_delta;
            }
        } else if x > 0 {
            let sz_new = sz_p_label + n_p_label;
            let lab = &pb[i_p_label as usize..(i_p_label + sz_new) as usize];
            if pb[i_p_value as usize] & 0x0f != JSONB_OBJECT {
                target.blob_edit(i_t_end, 0, None, sz_p_value + n_p_value + sz_new);
                let e = i_t_end as usize;
                target.blob[e..e + sz_new as usize].copy_from_slice(lab);
                let v = &pb[i_p_value as usize..(i_p_value + sz_p_value + n_p_value) as usize];
                let e2 = e + sz_new as usize;
                target.blob[e2..e2 + v.len()].copy_from_slice(v);
            } else {
                target.blob_edit(i_t_end, 0, None, sz_new + 1);
                let e = i_t_end as usize;
                target.blob[e..e + sz_new as usize].copy_from_slice(lab);
                target.blob[e + sz_new as usize] = 0x00;
                let saved_delta = target.delta;
                target.delta = 0;
                if i_depth >= JSON_MAX_DEPTH {
                    return JSON_MERGE_TOODEEP;
                }
                let rc = merge_patch(target, i_t_end + sz_new, patch, i_p_value, i_depth + 1);
                if rc != 0 {
                    return rc;
                }
                target.delta += saved_delta;
            }
        }
    }
    if target.delta != 0 {
        target.after_edit_size_adjust(i_target);
    }
    JSON_MERGE_OK
}

/// `jsonPatchFunc`: `json_patch(T,P)`.
fn patch_func(ctx: &mut FuncContext<'_>, argv: &mut [Mem], flags: u32) {
    let Some(mut target) = parse_func_arg(ctx, &mut argv[0], 0) else {
        return;
    };
    let Some(patch) = parse_func_arg(ctx, &mut argv[1], 0) else {
        return;
    };
    match merge_patch(&mut target, 0, &patch, 0, 0) {
        JSON_MERGE_OK => return_parse(ctx, &mut target, flags),
        JSON_MERGE_TOODEEP => ctx.result_error(b"JSON nested too deep"),
        _ => ctx.result_error(b"malformed JSON"),
    }
}

/// `jsonObjectFunc`: `json_object(...)`.
fn object_func(ctx: &mut FuncContext<'_>, argv: &mut [Mem], flags: u32) {
    if argv.len() & 1 != 0 {
        ctx.result_error(b"json_object() requires an even number of arguments");
        return;
    }
    let mut jx = JsonString::default();
    jx.append_char(b'{');
    for pair in argv.chunks_mut(2) {
        if pair[0].value_type() != TEXT {
            ctx.result_error(b"json_object() labels must be TEXT");
            return;
        }
        jx.append_separator();
        let z = value_text(&mut pair[0]).unwrap_or_default();
        jx.append_string(&z);
        jx.append_char(b':');
        jx.append_sql_value(&mut pair[1]);
    }
    jx.append_char(b'}');
    return_string(&mut jx, ctx, flags);
    ctx.result_subtype(JSON_SUBTYPE);
}

/// `jsonRemoveFunc`: `json_remove(J,...)`, and `json(J)` and `jsonb(J)`.
fn remove_func(ctx: &mut FuncContext<'_>, argv: &mut [Mem], flags: u32) {
    if argv.is_empty() {
        return;
    }
    let Some(mut p) = parse_func_arg(ctx, &mut argv[0], 0) else {
        return;
    };
    for a in argv[1..].iter_mut() {
        let Some(path) = path_arg(a) else {
            return;
        };
        if path[0] != b'$' {
            bad_path_error(ctx, &path, 0);
            return;
        }
        if path[1] == 0 {
            // json_remove(j,'$') returns NULL.
            return;
        }
        p.e_edit = JEDIT_DEL;
        p.delta = 0;
        let rc = p.lookup_step(0, &path, 1, 0);
        if lookup_is_error(rc) {
            if rc == JSON_LOOKUP_NOTFOUND {
                continue;
            }
            bad_path_error(ctx, &path, rc);
            return;
        }
    }
    return_parse(ctx, &mut p, flags);
}

/// `jsonInsertIntoBlob`: the work of `json_set()`, `json_insert()`,
/// `json_replace()` and `json_array_insert()`.
fn insert_into_blob(ctx: &mut FuncContext<'_>, argv: &mut [Mem], e_edit: u8, flags: u32) {
    let Some(mut p) = parse_func_arg(ctx, &mut argv[0], 0) else {
        return;
    };
    let mut i = 1;
    while i + 1 < argv.len() {
        if argv[i].value_type() == NULL {
            i += 2;
            continue;
        }
        let path = path_arg(&mut argv[i]).unwrap_or_else(|| vec![0]);
        if path[0] != b'$' {
            bad_path_error(ctx, &path, 0);
            return;
        }
        let Some(ax) = function_arg_to_blob(ctx, &mut argv[i + 1]) else {
            return;
        };
        let rc = if path[1] == 0 {
            if e_edit == JEDIT_REPL || e_edit == JEDIT_SET {
                let n = p.n_blob();
                p.blob_edit(0, n, Some(&ax.blob), ax.n_blob());
            }
            0
        } else {
            p.e_edit = e_edit;
            p.ins = ax.blob;
            p.delta = 0;
            p.i_depth = 0;
            p.lookup_step(0, &path, 1, 0)
        };
        i += 2;
        if rc == JSON_LOOKUP_NOTFOUND {
            continue;
        }
        if lookup_is_error(rc) {
            bad_path_error(ctx, &path, rc);
            return;
        }
    }
    return_parse(ctx, &mut p, flags);
}

/// `jsonReplaceFunc`: `json_replace(J,P,V,...)`.
fn replace_func(ctx: &mut FuncContext<'_>, argv: &mut [Mem], flags: u32) {
    if argv.is_empty() {
        return;
    }
    if argv.len() & 1 == 0 {
        wrong_num_args(ctx, "replace");
        return;
    }
    insert_into_blob(ctx, argv, JEDIT_REPL, flags);
}

/// `jsonSetFunc`: `json_set()`, `json_insert()` and `json_array_insert()`.
fn set_func(ctx: &mut FuncContext<'_>, argv: &mut [Mem], flags: u32) {
    const NAMES: [&str; 3] = ["insert", "set", "array_insert"];
    const EDITS: [u8; 3] = [JEDIT_INS, JEDIT_SET, JEDIT_AINS];
    let e_ins_type = ((flags & 0xc) >> 2) as usize;
    if argv.is_empty() {
        return;
    }
    if argv.len() & 1 == 0 {
        wrong_num_args(ctx, NAMES[e_ins_type]);
        return;
    }
    insert_into_blob(ctx, argv, EDITS[e_ins_type], flags);
}

/// `jsonTypeFunc`: `json_type(J[,P])`.
fn type_func(ctx: &mut FuncContext<'_>, argv: &mut [Mem], _flags: u32) {
    let Some(mut p) = parse_func_arg(ctx, &mut argv[0], 0) else {
        return;
    };
    let mut i = 0;
    if argv.len() == 2 {
        let Some(path) = path_arg(&mut argv[1]) else {
            return;
        };
        if path[0] != b'$' {
            bad_path_error(ctx, &path, 0);
            return;
        }
        i = p.lookup_step(0, &path, 1, 0);
        if lookup_is_error(i) {
            if i != JSON_LOOKUP_NOTFOUND {
                bad_path_error(ctx, &path, i);
            }
            return;
        }
    }
    ctx.result_text(JSONB_TYPE[usize::from(p.bz(i) & 0x0f)].as_bytes());
}

/// `jsonPrettyFunc`: `json_pretty(J[,INDENT])`.
fn pretty_func(ctx: &mut FuncContext<'_>, argv: &mut [Mem], _flags: u32) {
    let Some(mut p) = parse_func_arg(ctx, &mut argv[0], 0) else {
        return;
    };
    let indent = if argv.len() == 1 {
        None
    } else {
        value_text(&mut argv[1]).map(|z| cstr(&z).to_vec())
    };
    let indent = indent.unwrap_or_else(|| b"    ".to_vec());
    let mut s = JsonString::default();
    let mut n_indent = 0;
    p.translate_blob_to_pretty_text(0, &mut s, &indent, &mut n_indent);
    return_string(&mut s, ctx, 0);
}

/// `jsonValidFunc`: `json_valid(J[,FLAGS])`.
fn valid_func(ctx: &mut FuncContext<'_>, argv: &mut [Mem], _flags: u32) {
    let mut flags = 1u8;
    let mut res = false;
    if argv.len() == 2 {
        let f = argv[1].int_value();
        if !(1..=15).contains(&f) {
            ctx.result_error(b"FLAGS parameter to json_valid() must be between 1 and 15");
            return;
        }
        flags = (f & 0x0f) as u8;
    }
    let t = argv[0].value_type();
    if t == NULL {
        return;
    }
    let mut as_text = true;
    if t == BLOB {
        let mut py = JsonParse::default();
        if arg_is_jsonb(&mut argv[0], &mut py) {
            as_text = false;
            if flags & 0x04 != 0 {
                res = true;
            } else if flags & 0x08 != 0 {
                res = py.validity_check(0, py.n_blob(), 1) == 0;
            }
        }
    }
    if as_text && flags & 0x3 != 0 {
        if let Some(p) = parse_func_arg(ctx, &mut argv[0], JSON_KEEPERROR | JSON_NOCACHE) {
            if p.n_err != 0 {
                // Not valid.
            } else if flags & 0x02 != 0 || !p.has_nonstd {
                res = true;
            }
        }
    }
    ctx.result_int(i64::from(res));
}

/// `jsonErrorFunc`: `json_error_position(J)`.
fn error_func(ctx: &mut FuncContext<'_>, argv: &mut [Mem], _flags: u32) {
    let mut i_err_pos: i64 = 0;
    let mut s = JsonParse::default();
    if arg_is_jsonb(&mut argv[0], &mut s) {
        i_err_pos = i64::from(s.validity_check(0, s.n_blob(), 1));
    } else {
        let Some(z) = value_text(&mut argv[0]) else {
            return;
        };
        let mut s = JsonParse::from_text(&z);
        if s.convert_text_to_blob(None) {
            let mut k = 0;
            while k < s.i_err && s.zc(k) != 0 {
                if s.zc(k) & 0xc0 != 0x80 {
                    i_err_pos += 1;
                }
                k += 1;
            }
            i_err_pos += 1;
        }
    }
    ctx.result_int(i_err_pos);
}

// ---------------------------------------------------------------------------
// json_group_array() and json_group_object()
// ---------------------------------------------------------------------------

/// The aggregate context of `json_group_array()` and
/// `json_group_object()` (C's `JsonString`, with `zBuf==0` as `!started`).
#[derive(Debug, Clone, Default)]
struct JsonAggCtx {
    started: bool,
    s: JsonString,
}

/// `jsonGroupInverse`: drop the first element from the text so far.
fn group_inverse(ctx: &mut FuncContext<'_>) {
    let Some(p) = ctx.existing_aggregate_context::<JsonAggCtx>() else {
        return;
    };
    let z = &mut p.s.buf;
    let n_used = z.len();
    let mut in_str = false;
    let mut n_nest = 0i32;
    let mut i = 1;
    while i < n_used {
        let c = z[i];
        if c == b',' && !in_str && n_nest == 0 {
            break;
        }
        if c == b'"' {
            in_str = !in_str;
        } else if c == b'\\' {
            i += 1;
        } else if !in_str {
            if c == b'{' || c == b'[' {
                n_nest += 1;
            }
            if c == b'}' || c == b']' {
                n_nest -= 1;
            }
        }
        i += 1;
    }
    if i < n_used {
        z.drain(1..=i);
    } else {
        z.truncate(1);
    }
}

/// `json_group_array()` and `jsonb_group_array()`.
struct GroupArray(u32);

impl AggregateFunction for GroupArray {
    fn step(&self, ctx: &mut FuncContext<'_>, argv: &mut [Mem]) {
        let p = ctx.aggregate_context::<JsonAggCtx>();
        let mut st = std::mem::take(p);
        if !st.started {
            st.started = true;
            st.s = JsonString::default();
            st.s.append_char(b'[');
        } else if st.s.buf.len() > 1 {
            st.s.append_char(b',');
        }
        st.s.append_sql_value(&mut argv[0]);
        let mut s2 = std::mem::take(&mut st.s);
        s2.flush_err(ctx);
        st.s = s2;
        *ctx.aggregate_context::<JsonAggCtx>() = st;
    }

    fn finalize(&self, ctx: &mut FuncContext<'_>) {
        array_compute(ctx, true, self.0);
    }

    fn value(&self, ctx: &mut FuncContext<'_>) {
        array_compute(ctx, false, self.0);
    }

    fn inverse(&self, ctx: &mut FuncContext<'_>, _argv: &mut [Mem]) {
        group_inverse(ctx);
    }
}

/// `jsonArrayCompute`
fn array_compute(ctx: &mut FuncContext<'_>, is_final: bool, flags: u32) {
    let st = ctx
        .existing_aggregate_context::<JsonAggCtx>()
        .map(std::mem::take);
    if let Some(mut st) = st {
        let s = &mut st.s;
        s.append_char(b']');
        if s.e_err != 0 {
            return_string(s, ctx, 0);
        } else if flags & JSON_BLOB != 0 {
            return_string_as_blob(s, ctx);
            if !is_final {
                s.trim_one_char();
            }
        } else {
            ctx.result_text(&s.buf);
            if !is_final {
                s.trim_one_char();
            }
        }
        let blob_or_err = s.e_err != 0 || flags & JSON_BLOB != 0;
        if let Some(p) = ctx.existing_aggregate_context::<JsonAggCtx>() {
            *p = st;
        }
        if blob_or_err {
            return;
        }
    } else if flags & JSON_BLOB != 0 {
        ctx.result_blob(&[0x0b]);
    } else {
        ctx.result_text(b"[]");
    }
    ctx.result_subtype(JSON_SUBTYPE);
}

/// `json_group_object()` and `jsonb_group_object()`.
struct GroupObject(u32);

impl AggregateFunction for GroupObject {
    fn step(&self, ctx: &mut FuncContext<'_>, argv: &mut [Mem]) {
        let p = ctx.aggregate_context::<JsonAggCtx>();
        let mut st = std::mem::take(p);
        let z = value_text(&mut argv[0]).map(|z| cstr(&z).to_vec());
        if !st.started {
            st.started = true;
            st.s = JsonString::default();
            st.s.append_char(b'{');
        } else if st.s.buf.len() > 1 {
            st.s.append_char(b',');
        }
        if let Some(z) = z {
            st.s.append_string(&z);
            st.s.append_char(b':');
            st.s.append_sql_value(&mut argv[1]);
        } else {
            if let Some(c) = st.s.buf.first_mut() {
                *c = b'@';
            }
            st.s.append_raw(b"@");
        }
        let mut s2 = std::mem::take(&mut st.s);
        s2.flush_err(ctx);
        st.s = s2;
        *ctx.aggregate_context::<JsonAggCtx>() = st;
    }

    fn finalize(&self, ctx: &mut FuncContext<'_>) {
        object_compute(ctx, true, self.0);
    }

    fn value(&self, ctx: &mut FuncContext<'_>) {
        object_compute(ctx, false, self.0);
    }

    fn inverse(&self, ctx: &mut FuncContext<'_>, _argv: &mut [Mem]) {
        group_inverse(ctx);
    }
}

/// `jsonObjectCompute`
fn object_compute(ctx: &mut FuncContext<'_>, is_final: bool, flags: u32) {
    let st = ctx
        .existing_aggregate_context::<JsonAggCtx>()
        .map(std::mem::take);
    if let Some(mut st) = st {
        st.s.append_char(b'}');
        if st.s.e_err != 0 {
            return_string(&mut st.s, ctx, 0);
            if let Some(p) = ctx.existing_aggregate_context::<JsonAggCtx>() {
                *p = st;
            }
            return;
        }
        let mut tmp;
        let work: &mut JsonString = if st.s.buf.first() != Some(&b'{') {
            // Remove the entries of NULL labels ("@" marks them).
            let w = if is_final {
                &mut st.s
            } else {
                tmp = st.s.clone();
                &mut tmp
            };
            let z = &mut w.buf;
            z[0] = b'{';
            let mut in_str = false;
            let mut j = 1usize;
            let mut i = 1usize;
            while i < z.len() {
                let c = z[i];
                if c == b'"' {
                    in_str = !in_str;
                    z[j] = b'"';
                    j += 1;
                } else if c == b'\\' {
                    z[j] = b'\\';
                    j += 1;
                    i += 1;
                    z[j] = at(z, i);
                    j += 1;
                } else if c == b'@' && !in_str {
                    if at(z, i + 1) == b',' {
                        i += 1;
                    } else if z[j - 1] == b',' {
                        j -= 1;
                    }
                } else {
                    z[j] = c;
                    j += 1;
                }
                i += 1;
            }
            z.truncate(j);
            w
        } else {
            &mut st.s
        };
        if flags & JSON_BLOB != 0 {
            return_string_as_blob(work, ctx);
        } else {
            ctx.result_text(&work.buf);
        }
        if !is_final {
            st.s.trim_one_char();
        }
        if let Some(p) = ctx.existing_aggregate_context::<JsonAggCtx>() {
            *p = st;
        }
    } else if flags & JSON_BLOB != 0 {
        ctx.result_blob(&[0x0c]);
    } else {
        ctx.result_text(b"{}");
    }
    ctx.result_subtype(JSON_SUBTYPE);
}

// ---------------------------------------------------------------------------
// Registration
// ---------------------------------------------------------------------------

type JsonFn = fn(&mut FuncContext<'_>, &mut [Mem], u32);

fn jscalar(f: JsonFn, flags: u32) -> FuncImpl {
    FuncImpl::Scalar(Arc::new(
        move |ctx: &mut FuncContext<'_>, argv: &mut [Mem]| f(ctx, argv, flags),
    ))
}

/// The implementation of the JSON function `name`, as
/// `sqlite3RegisterJsonFunctions` lists it, or `None` if `name` is not
/// one.
pub fn json_impl(name: &str) -> Option<FuncImpl> {
    let b = JSON_BLOB;
    Some(match name {
        "json" => jscalar(remove_func, 0),
        "jsonb" => jscalar(remove_func, b),
        "json_array" => jscalar(array_func, 0),
        "jsonb_array" => jscalar(array_func, b),
        "json_array_insert" => jscalar(set_func, JSON_AINS),
        "jsonb_array_insert" => jscalar(set_func, JSON_AINS | b),
        "json_array_length" => jscalar(array_length_func, 0),
        "json_error_position" => jscalar(error_func, 0),
        "json_extract" => jscalar(extract_func, 0),
        "jsonb_extract" => jscalar(extract_func, b),
        "->" => jscalar(extract_func, JSON_JSON),
        "->>" => jscalar(extract_func, JSON_SQL),
        "json_insert" => jscalar(set_func, 0),
        "jsonb_insert" => jscalar(set_func, b),
        "json_object" => jscalar(object_func, 0),
        "jsonb_object" => jscalar(object_func, b),
        "json_patch" => jscalar(patch_func, 0),
        "jsonb_patch" => jscalar(patch_func, b),
        "json_pretty" => jscalar(pretty_func, 0),
        "json_quote" => jscalar(quote_func, 0),
        "json_remove" => jscalar(remove_func, 0),
        "jsonb_remove" => jscalar(remove_func, b),
        "json_replace" => jscalar(replace_func, 0),
        "jsonb_replace" => jscalar(replace_func, b),
        "json_set" => jscalar(set_func, JSON_ISSET),
        "jsonb_set" => jscalar(set_func, JSON_ISSET | b),
        "json_type" => jscalar(type_func, 0),
        "json_valid" => jscalar(valid_func, 0),
        "json_group_array" => FuncImpl::Aggregate(Arc::new(GroupArray(0))),
        "jsonb_group_array" => FuncImpl::Aggregate(Arc::new(GroupArray(b))),
        "json_group_object" => FuncImpl::Aggregate(Arc::new(GroupObject(0))),
        "jsonb_group_object" => FuncImpl::Aggregate(Arc::new(GroupObject(b))),
        _ => return None,
    })
}

// ---------------------------------------------------------------------------
// json_each() and json_tree()
// ---------------------------------------------------------------------------

/// The columns of `json_each` and `json_tree` (`JEACH_*`).
mod jeach {
    pub const KEY: i32 = 0;
    pub const VALUE: i32 = 1;
    pub const TYPE: i32 = 2;
    pub const ATOM: i32 = 3;
    pub const ID: i32 = 4;
    pub const PARENT: i32 = 5;
    pub const FULLKEY: i32 = 6;
    pub const PATH: i32 = 7;
    pub const JSON: i32 = 8;
}

/// `JsonParent`
#[derive(Debug, Clone, Copy, Default)]
struct JsonParent {
    i_head: u32,
    i_value: u32,
    i_end: u32,
    n_path: u32,
    i_key: i64,
}

/// `jsonEachModule`, for one of `json_each`, `json_tree`, `jsonb_each`,
/// `jsonb_tree` (`eMode` and `bRecursive` come from the name).
#[derive(Debug)]
struct JsonEachModule;

/// `JsonEachConnection`
#[derive(Debug)]
struct JsonEachVtab {
    e_mode: u8,
    b_recursive: bool,
}

/// `JsonEachCursor`
#[derive(Debug, Default)]
struct JsonEachCursor {
    i_rowid: u32,
    i: u32,
    i_end: u32,
    n_root: u32,
    e_type: u8,
    b_recursive: bool,
    e_mode: u8,
    parents: Vec<JsonParent>,
    path: Vec<u8>,
    parse: JsonParse,
    /// `sParse.zJson` was set (the input was text, not JSONB).
    is_text: bool,
}

impl crate::vtab::Module for JsonEachModule {
    /// `jsonEachConnect`
    fn connect(
        &self,
        db: &mut crate::connection::Connection,
        args: &[Vec<u8>],
    ) -> crate::vtab::VtabResult<Box<dyn crate::vtab::VTab>> {
        let rc = db.declare_vtab(
            "CREATE TABLE x(key,value,type,atom,id,parent,fullkey,path,json HIDDEN,root HIDDEN)",
        );
        if rc != crate::error::ErrorCode::OK {
            return Err(crate::vtab::VtabError::code(rc));
        }
        db.vtab_config(crate::vtab::config::INNOCUOUS, 0);
        let name = &args[0];
        let e_mode = if at(name, 4) == b'b' { 2 } else { 1 };
        let b_recursive = at(name, 4 + usize::from(e_mode)) == b't';
        Ok(Box::new(JsonEachVtab {
            e_mode,
            b_recursive,
        }))
    }

    fn create_kind(&self) -> crate::vtab::CreateKind {
        crate::vtab::CreateKind::EponymousOnly
    }
}

impl crate::vtab::VTab for JsonEachVtab {
    /// `jsonEachBestIndex`
    fn best_index(&mut self, p: &mut crate::vtab::IndexInfo) -> crate::vtab::VtabResult<()> {
        let mut a_idx = [-1i32; 2];
        let mut unusable = 0;
        let mut idx_mask = 0;
        for (i, c) in p.constraints.iter().enumerate() {
            if c.i_column < jeach::JSON {
                continue;
            }
            let i_col = (c.i_column - jeach::JSON) as usize;
            let m = 1 << i_col;
            if !c.usable {
                unusable |= m;
            } else if c.op == crate::vtab::constraint_op::EQ {
                a_idx[i_col] = i as i32;
                idx_mask |= m;
            }
        }
        if !p.order_by.is_empty() && p.order_by[0].i_column < 0 && !p.order_by[0].desc {
            p.order_by_consumed = true;
        }
        if unusable & !idx_mask != 0 {
            return Err(crate::vtab::VtabError::code(
                crate::error::ErrorCode::CONSTRAINT,
            ));
        }
        if a_idx[0] < 0 {
            p.idx_num = 0;
        } else {
            p.estimated_cost = 1.0;
            let i = a_idx[0] as usize;
            p.usage[i].argv_index = 1;
            p.usage[i].omit = true;
            if a_idx[1] < 0 {
                p.idx_num = 1;
            } else {
                let i = a_idx[1] as usize;
                p.usage[i].argv_index = 2;
                p.usage[i].omit = true;
                p.idx_num = 3;
            }
        }
        Ok(())
    }

    fn open(&mut self) -> crate::vtab::VtabResult<Box<dyn crate::vtab::VTabCursor>> {
        Ok(Box::new(JsonEachCursor {
            e_mode: self.e_mode,
            b_recursive: self.b_recursive,
            ..Default::default()
        }))
    }
}

impl JsonEachCursor {
    /// `jsonEachCursorReset`
    fn reset(&mut self) {
        self.parse = JsonParse::default();
        self.is_text = false;
        self.path.clear();
        self.parents.clear();
        self.i_rowid = 0;
        self.i = 0;
        self.i_end = 0;
        self.e_type = 0;
    }

    /// `jsonSkipLabel`
    fn skip_label(&self) -> u32 {
        if self.e_type == JSONB_OBJECT {
            let (n, sz) = self.parse.payload_size(self.i);
            let sz = sz + self.i + n;
            if sz >= self.parse.n_blob() {
                self.i
            } else {
                sz
            }
        } else {
            self.i
        }
    }

    /// `jsonAppendPathName`
    fn append_path_name(&mut self) {
        if self.e_type == JSONB_ARRAY {
            let k = self.parents.last().map_or(0, |p| p.i_key);
            self.path.extend_from_slice(format!("[{k}]").as_bytes());
        } else {
            let (n, sz) = self.parse.payload_size(self.i);
            let k = (self.i + n) as usize;
            let z = &self.parse.blob[k..k + sz as usize];
            let need_quote = z.is_empty()
                || !crate::util::ctype::is_alpha(z[0])
                || !z.iter().all(|&c| is_alnum(c));
            if need_quote {
                self.path.extend_from_slice(b".\"");
                self.path.extend_from_slice(z);
                self.path.push(b'"');
            } else {
                self.path.push(b'.');
                self.path.extend_from_slice(z);
            }
        }
    }

    /// `jsonEachMalformedInput`
    fn malformed(&mut self) -> crate::vtab::VtabError {
        self.reset();
        crate::vtab::VtabError::error("malformed JSON")
    }

    /// `jsonEachPathLength`
    fn path_length(&mut self) -> u32 {
        let mut n = self.path.len() as u32;
        if self.i_rowid == 0 && self.b_recursive && n >= 2 {
            while n > 1 {
                n -= 1;
                let c = self.path[n as usize];
                if c == b'[' || c == b'.' {
                    let z = self.path[..n as usize].to_vec();
                    let x = self.parse.lookup_step(0, &z, 1, 0);
                    if lookup_is_error(x) {
                        continue;
                    }
                    let (a, b) = self.parse.payload_size(x);
                    if x + a + b == self.i {
                        break;
                    }
                }
            }
        }
        n
    }
}

impl crate::vtab::VTabCursor for JsonEachCursor {
    /// `jsonEachFilter`
    fn filter(
        &mut self,
        _db: &mut crate::connection::Connection,
        idx_num: i32,
        _idx_str: Option<&[u8]>,
        args: &mut [Mem],
    ) -> crate::vtab::VtabResult<()> {
        self.reset();
        if idx_num == 0 {
            return Ok(());
        }
        let mut parse = JsonParse::default();
        if !arg_is_jsonb(&mut args[0], &mut parse) {
            let Some(z) = value_text(&mut args[0]) else {
                self.i = 0;
                self.i_end = 0;
                return Ok(());
            };
            parse = JsonParse::from_text(&z);
            self.is_text = true;
            if parse.convert_text_to_blob(None) {
                self.parse = parse;
                return Err(self.malformed());
            }
        }
        self.parse = parse;
        let i;
        if idx_num == 3 {
            let Some(root) = value_text(&mut args[1]) else {
                return Ok(());
            };
            if root.first() != Some(&b'$') {
                self.reset();
                return Err(crate::vtab::VtabError::error(
                    [b"bad JSON path: ".as_slice(), &sql_quote(&root)].concat(),
                ));
            }
            self.n_root = root.len() as u32;
            if root.len() == 1 {
                i = 0;
                self.i = 0;
                self.e_type = 0;
            } else {
                let x = self.parse.lookup_step(0, &root, 1, 0);
                if lookup_is_error(x) {
                    if x == JSON_LOOKUP_NOTFOUND {
                        self.i = 0;
                        self.e_type = 0;
                        self.i_end = 0;
                        return Ok(());
                    }
                    self.reset();
                    return Err(crate::vtab::VtabError::error(
                        [b"bad JSON path: ".as_slice(), &sql_quote(&root)].concat(),
                    ));
                }
                i = x;
                if self.parse.i_label != 0 {
                    self.i = self.parse.i_label;
                    self.e_type = JSONB_OBJECT;
                } else {
                    self.i = x;
                    self.e_type = JSONB_ARRAY;
                }
            }
            self.path.extend_from_slice(&root);
        } else {
            i = 0;
            self.i = 0;
            self.e_type = 0;
            self.n_root = 1;
            self.path.push(b'$');
        }
        self.parents.clear();
        let (n, sz) = self.parse.payload_size(i);
        self.i_end = i + n + sz;
        let t = self.parse.blob.get(i as usize).map_or(0, |b| b & 0x0f);
        if t >= JSONB_ARRAY && !self.b_recursive {
            self.i = i + n;
            self.e_type = t;
            self.parents.push(JsonParent {
                i_key: 0,
                i_end: self.i_end,
                i_head: self.i,
                i_value: i,
                n_path: 0,
            });
        }
        Ok(())
    }

    /// `jsonEachNext`
    fn next(&mut self, _db: &mut crate::connection::Connection) -> crate::vtab::VtabResult<()> {
        if self.b_recursive {
            let mut level_change = false;
            let i = self.skip_label();
            let x = self.parse.blob.get(i as usize).map_or(0, |b| b & 0x0f);
            let (n, sz) = self.parse.payload_size(i);
            if n == 0 {
                return Err(self.malformed());
            }
            if x == JSONB_OBJECT || x == JSONB_ARRAY {
                level_change = true;
                let par = JsonParent {
                    i_head: self.i,
                    i_value: i,
                    i_end: i + n + sz,
                    i_key: -1,
                    n_path: self.path.len() as u32,
                };
                if self.e_type != 0 && !self.parents.is_empty() {
                    self.append_path_name();
                }
                self.parents.push(par);
                self.i = i + n;
            } else {
                self.i = i + n + sz;
            }
            while let Some(p) = self.parents.last() {
                if self.i < p.i_end {
                    break;
                }
                let np = p.n_path as usize;
                self.parents.pop();
                self.path.truncate(np);
                level_change = true;
            }
            if level_change {
                self.e_type = match self.parents.last() {
                    Some(p) => self.parse.blob[p.i_value as usize] & 0x0f,
                    None => 0,
                };
            }
        } else {
            let i = self.skip_label();
            let (n, sz) = self.parse.payload_size(i);
            if n == 0 {
                return Err(self.malformed());
            }
            self.i = i + n + sz;
        }
        if self.e_type == JSONB_ARRAY {
            if let Some(p) = self.parents.last_mut() {
                p.i_key += 1;
            }
        }
        self.i_rowid += 1;
        Ok(())
    }

    fn eof(&self) -> bool {
        self.i >= self.i_end
    }

    /// `jsonEachColumn`
    fn column(
        &mut self,
        _db: &mut crate::connection::Connection,
        ctx: &mut FuncContext<'_>,
        i_col: i32,
    ) -> crate::vtab::VtabResult<()> {
        match i_col {
            jeach::KEY => {
                if self.parents.is_empty() {
                    if self.n_root == 1 {
                        return Ok(());
                    }
                    let j = self.path_length();
                    let n = self.n_root - j;
                    let (j, n) = (j as usize, n as usize);
                    if n == 0 {
                    } else if self.path[j] == b'[' {
                        let (x, _) =
                            crate::util::num::atoi64(&self.path[j + 1..j + n], Encoding::Utf8);
                        ctx.result_int(x);
                    } else if self.path.get(j + 1) == Some(&b'"') {
                        ctx.result_text(&self.path[j + 2..j + n - 1]);
                    } else {
                        ctx.result_text(&self.path[j + 1..j + n]);
                    }
                    return Ok(());
                }
                if self.e_type == JSONB_OBJECT {
                    return_from_blob(&self.parse, self.i, ctx, 1, 0);
                } else {
                    ctx.result_int(self.parents.last().map_or(0, |p| p.i_key));
                }
            }
            jeach::VALUE => {
                let i = self.skip_label();
                return_from_blob(&self.parse, i, ctx, self.e_mode, 0);
                if self.parse.blob[i as usize] & 0x0f >= JSONB_ARRAY {
                    ctx.result_subtype(JSON_SUBTYPE);
                }
            }
            jeach::TYPE => {
                let i = self.skip_label();
                let t = self.parse.blob[i as usize] & 0x0f;
                ctx.result_text(JSONB_TYPE[usize::from(t)].as_bytes());
            }
            jeach::ATOM => {
                let i = self.skip_label();
                if self.parse.blob[i as usize] & 0x0f < JSONB_ARRAY {
                    return_from_blob(&self.parse, i, ctx, 1, 0);
                }
            }
            jeach::ID => ctx.result_int(i64::from(self.i)),
            jeach::PARENT => {
                if self.b_recursive {
                    if let Some(p) = self.parents.last() {
                        ctx.result_int(i64::from(p.i_head));
                    }
                }
            }
            jeach::FULLKEY => {
                let base = self.path.len();
                if !self.parents.is_empty() {
                    self.append_path_name();
                }
                ctx.result_text(&self.path);
                self.path.truncate(base);
            }
            jeach::PATH => {
                let n = self.path_length() as usize;
                ctx.result_text(&self.path[..n]);
            }
            jeach::JSON => {
                if !self.is_text {
                    ctx.result_blob(&self.parse.blob);
                } else {
                    ctx.result_text(cstr(&self.parse.json));
                }
            }
            _ => {
                ctx.result_text(&self.path[..self.n_root as usize]);
            }
        }
        Ok(())
    }

    fn rowid(&mut self, _db: &mut crate::connection::Connection) -> crate::vtab::VtabResult<i64> {
        Ok(i64::from(self.i_rowid))
    }
}

/// `sqlite3JsonVtabRegister`: register the module of `name` if it is one
/// of `json_each`, `json_tree`, `jsonb_each` and `jsonb_tree`.
pub fn vtab_register(
    db: &mut crate::connection::Connection,
    name: &[u8],
) -> Option<Arc<crate::vtab::ModuleEntry>> {
    for m in ["json_each", "json_tree", "jsonb_each", "jsonb_tree"] {
        if crate::util::strings::str_icmp(m.as_bytes(), name) == 0 {
            db.create_module(m, Some(Arc::new(JsonEachModule)));
            return db.modules.find(m.as_bytes()).cloned();
        }
    }
    None
}
