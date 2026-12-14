//! The built-in SQL functions of `func.c`: scalar functions (`abs()`,
//! `substr()`, `printf()`, `like()`, ...) and aggregates (`count()`,
//! `sum()`, `group_concat()`, ...).
//!
//! Each is a closure or [`AggregateFunction`] that [`builtin_impl`] hands
//! the code generator for the built-in function of that name and number of
//! arguments; what C passes as `pUserData` (which end `trim()` trims,
//! whether `max()` or `min()`) is captured instead.

use std::sync::Arc;

use crate::connection::limit;
use crate::error::ErrorCode;
use crate::printf::{Arg, SqlArgs, StrAccum, StrError};
use crate::utf::{push_utf8, skip_utf8, utf8_char_len, utf8_read, Encoding};
use crate::util::ctype::{hex_to_int, is_id_char, is_xdigit};
use crate::util::num::{add_int64, atof, sub_int64};
use crate::vdbe::func::{AggregateFunction, FuncContext, FuncImpl};
use crate::vdbe::mem::{mem_compare, Mem};

/// `SQLITE_INTEGER` ... `SQLITE_NULL`
const INTEGER: i32 = 1;
const FLOAT: i32 = 2;
const TEXT: i32 = 3;
const BLOB: i32 = 4;
const NULL: i32 = 5;

const UTF8: Encoding = Encoding::Utf8;

/// `sqlite3_value_text`: the value as UTF-8 text (`None` for NULL).
fn text(m: &mut Mem) -> Option<Vec<u8>> {
    m.value_text(UTF8).map(<[u8]>::to_vec)
}

/// The text up to its first NUL, as C's string functions see it.
fn cstr(z: &[u8]) -> &[u8] {
    &z[..z.iter().position(|&c| c == 0).unwrap_or(z.len())]
}

/// `sqlite3_value_bytes` of the value as UTF-8 text or as a blob.
fn bytes(m: &mut Mem) -> i64 {
    i64::from(m.value_bytes(UTF8))
}

/// `sqlite3_value_blob`
fn blob(m: &mut Mem) -> Option<Vec<u8>> {
    if m.value_type() == NULL {
        return None;
    }
    Some(m.value_blob().map(<[u8]>::to_vec).unwrap_or_default())
}

/// A connection limit, or its default without a connection.
fn ctx_limit(ctx: &FuncContext<'_>, i: usize) -> i64 {
    ctx.db()
        .map_or(i64::from(crate::connection::DEFAULT_LIMITS[i]), |d| {
            i64::from(d.limit(i))
        })
}

/// `sqlite3_result_str`: the text built in `s`, or its error.
fn result_str(ctx: &mut FuncContext<'_>, s: StrAccum) {
    match s.error() {
        Some(StrError::TooBig) => ctx.result_error_toobig(),
        Some(StrError::NoMem) => ctx.result_error_nomem(),
        None => {
            let z = s.finish().unwrap_or_default();
            ctx.result_text(&z);
        }
    }
}

/// `contextMalloc`'s limit: a result of `n` bytes is too big.
fn too_big(ctx: &mut FuncContext<'_>, n: i64) -> bool {
    if n > ctx.limit_length() {
        ctx.result_error_toobig();
        return true;
    }
    false
}

// ---------------------------------------------------------------------
// Scalar functions
// ---------------------------------------------------------------------

/// `minmaxFunc`: `min(X,Y,...)` (`max` false) or `max(X,Y,...)`.
fn minmax_func(max: bool) -> impl Fn(&mut FuncContext<'_>, &mut [Mem]) + Send + Sync {
    move |ctx, argv| {
        let mask = if max { -1 } else { 0 };
        let coll = ctx.coll_seq().cloned();
        let mut best = 0;
        if argv[0].value_type() == NULL {
            return;
        }
        for i in 1..argv.len() {
            if argv[i].value_type() == NULL {
                return;
            }
            if (mem_compare(&argv[best], &argv[i], coll.as_deref()) ^ mask) >= 0 {
                best = i;
            }
        }
        let v = argv[best].clone();
        ctx.result_value(&v);
    }
}

/// `typeofFunc`
fn typeof_func(ctx: &mut FuncContext<'_>, argv: &mut [Mem]) {
    const TYPES: [&[u8]; 5] = [b"integer", b"real", b"text", b"blob", b"null"];
    let i = argv[0].value_type() - 1;
    ctx.result_text(TYPES[i as usize]);
}

/// `subtypeFunc`
fn subtype_func(ctx: &mut FuncContext<'_>, argv: &mut [Mem]) {
    ctx.result_int(i64::from(argv[0].value_subtype()));
}

/// `lengthFunc`: characters of text, bytes of a blob or number.
fn length_func(ctx: &mut FuncContext<'_>, argv: &mut [Mem]) {
    match argv[0].value_type() {
        BLOB | INTEGER | FLOAT => {
            let n = bytes(&mut argv[0]);
            ctx.result_int(n);
        }
        TEXT => {
            let Some(z) = text(&mut argv[0]) else { return };
            // Any byte from 0x80 up starts a character, and the
            // continuation bytes (10xxxxxx) after it belong to it.
            let (mut i, mut n) = (0, 0i64);
            while i < z.len() && z[i] != 0 {
                i = next_char_lenient(&z, i);
                n += 1;
            }
            ctx.result_int(n);
        }
        _ => ctx.result_null(),
    }
}

/// The character after the one at `i`, by the rule `length()` and
/// `substr()` use for malformed UTF-8 (C's tag-20260418-01): any byte from
/// 0x80 up starts a character, and the continuation bytes after it belong
/// to it.
fn next_char_lenient(z: &[u8], mut i: usize) -> usize {
    i += 1;
    if z[i - 1] >= 0x80 {
        while i < z.len() && z[i] & 0xc0 == 0x80 {
            i += 1;
        }
    }
    i
}

/// `bytelengthFunc`: `octet_length(X)`.
fn bytelength_func(ctx: &mut FuncContext<'_>, argv: &mut [Mem]) {
    match argv[0].value_type() {
        BLOB => {
            let n = bytes(&mut argv[0]);
            ctx.result_int(n);
        }
        INTEGER | FLOAT => {
            let m = if ctx.encoding() == UTF8 { 1 } else { 2 };
            let n = bytes(&mut argv[0]);
            ctx.result_int(n * m);
        }
        TEXT => {
            let enc = argv[0].value_encoding();
            let n = argv[0].value_bytes(enc);
            ctx.result_int(i64::from(n));
        }
        _ => ctx.result_null(),
    }
}

/// `absFunc`
fn abs_func(ctx: &mut FuncContext<'_>, argv: &mut [Mem]) {
    match argv[0].value_type() {
        INTEGER => {
            let v = argv[0].int_value();
            if v == i64::MIN {
                ctx.result_error(b"integer overflow");
                return;
            }
            ctx.result_int(v.abs());
        }
        NULL => ctx.result_null(),
        _ => {
            let r = argv[0].real_value();
            ctx.result_double(if r < 0.0 { -r } else { r });
        }
    }
}

/// `instrFunc`: the 1-based character (or byte) position of the needle.
fn instr_func(ctx: &mut FuncContext<'_>, argv: &mut [Mem]) {
    let th = argv[0].value_type();
    let tn = argv[1].value_type();
    if th == NULL || tn == NULL {
        return;
    }
    let mut n_haystack = bytes(&mut argv[0]);
    let mut n_needle = bytes(&mut argv[1]);
    let mut n = 1i64;
    if n_needle > 0 {
        let (hay, needle, is_text) = if th == BLOB && tn == BLOB {
            (
                blob(&mut argv[0]).unwrap_or_default(),
                blob(&mut argv[1]).unwrap_or_default(),
                false,
            )
        } else if th != BLOB && tn != BLOB {
            (
                text(&mut argv[0]).unwrap_or_default(),
                text(&mut argv[1]).unwrap_or_default(),
                true,
            )
        } else {
            let mut c1 = argv[0].value_dup();
            let h = text(&mut c1).unwrap_or_default();
            n_haystack = bytes(&mut c1);
            let mut c2 = argv[1].value_dup();
            let nd = text(&mut c2).unwrap_or_default();
            n_needle = bytes(&mut c2);
            (h, nd, true)
        };
        let (n_needle, mut n_hay) = (n_needle as usize, n_haystack as usize);
        let mut pos = 0usize;
        let at = |i: usize| hay.get(i).copied().unwrap_or(0);
        while n_needle <= n_hay
            && (at(pos) != needle[0] || hay[pos..pos + n_needle] != needle[..n_needle])
        {
            n += 1;
            loop {
                n_hay -= 1;
                pos += 1;
                if !(is_text && (at(pos) & 0xc0) == 0x80) {
                    break;
                }
            }
        }
        if n_needle > n_hay {
            n = 0;
        }
    }
    ctx.result_int(n);
}

/// The arguments of `printf()` (`PrintfArguments`).
struct PrintfArgs<'m> {
    argv: &'m mut [Mem],
    used: usize,
}

impl SqlArgs for PrintfArgs<'_> {
    fn next_int(&mut self) -> i64 {
        let Some(m) = self.argv.get(self.used) else {
            return 0;
        };
        self.used += 1;
        m.int_value()
    }
    fn next_double(&mut self) -> f64 {
        let Some(m) = self.argv.get(self.used) else {
            return 0.0;
        };
        self.used += 1;
        m.real_value()
    }
    fn next_text(&mut self) -> Option<Vec<u8>> {
        let m = self.argv.get_mut(self.used)?;
        self.used += 1;
        text(m)
    }
}

/// `printfFunc`: `printf(FORMAT,...)` and `format(FORMAT,...)`.
fn printf_func(ctx: &mut FuncContext<'_>, argv: &mut [Mem]) {
    if argv.is_empty() {
        return;
    }
    let Some(fmt) = text(&mut argv[0]) else {
        return;
    };
    let mut s = StrAccum::new(ctx_limit(ctx, limit::LENGTH));
    let mut a = PrintfArgs {
        argv: &mut argv[1..],
        used: 0,
    };
    s.appendf_sql(cstr(&fmt), &mut a);
    result_str(ctx, s);
}

/// `substrFunc`: `substr(X,Y[,Z])`, in characters for text and bytes for
/// a blob.
fn substr_func(ctx: &mut FuncContext<'_>, argv: &mut [Mem]) {
    let p0type = argv[0].value_type();
    let mut p1 = argv[1].int_value();
    let z: Vec<u8>;
    let mut len: i64 = 0;
    if p0type == BLOB {
        len = bytes(&mut argv[0]);
        match blob(&mut argv[0]) {
            Some(b) => z = b,
            None => return,
        }
    } else {
        match text(&mut argv[0]) {
            Some(t) => z = cstr(&t).to_vec(),
            None => return,
        }
        if p1 < 0 {
            len = utf8_char_len(&z, None) as i64;
        }
    }
    let mut p2 = if argv.len() == 3 {
        let p2 = argv[2].int_value();
        if p2 == 0 && argv[2].value_type() == NULL {
            return;
        }
        p2
    } else {
        i64::MAX
    };
    if p1 == 0 && argv[1].value_type() == NULL {
        return;
    }
    if p1 < 0 {
        p1 += len;
        if p1 < 0 {
            if p2 < 0 {
                p2 = 0;
            } else {
                p2 += p1;
            }
            p1 = 0;
        }
    } else if p1 > 0 {
        p1 -= 1;
    } else if p2 > 0 {
        p2 -= 1;
    }
    if p2 < 0 {
        if p2 < -p1 {
            p2 = p1;
        } else {
            p2 = -p2;
        }
        p1 -= p2;
    }
    if p0type != BLOB {
        let mut i = 0usize;
        while p1 > 0 && i < z.len() {
            i = next_char_lenient(&z, i);
            p1 -= 1;
        }
        let mut j = i;
        while p2 > 0 && j < z.len() {
            j = next_char_lenient(&z, j);
            p2 -= 1;
        }
        ctx.result_text(&z[i..j]);
    } else {
        if p1 >= len {
            p1 = 0;
            p2 = 0;
        } else if p2 > len - p1 {
            p2 = len - p1;
        }
        let (a, b) = (p1 as usize, (p1 + p2) as usize);
        ctx.result_blob(&z[a.min(z.len())..b.min(z.len())]);
    }
}

/// `roundFunc`: `round(X[,Y])`.
fn round_func(ctx: &mut FuncContext<'_>, argv: &mut [Mem]) {
    let mut n: i64 = 0;
    if argv.len() == 2 {
        if argv[1].value_type() == NULL {
            return;
        }
        n = argv[1].int_value().clamp(0, 30);
    }
    if argv[0].value_type() == NULL {
        return;
    }
    let mut r = argv[0].real_value();
    if !(-4_503_599_627_370_496.0..=4_503_599_627_370_496.0).contains(&r) {
        // (Already an integer.)
    } else if n == 0 {
        r = (r + if r < 0.0 { -0.5 } else { 0.5 }) as i64 as f64;
    } else {
        let z =
            crate::printf::mprintf(b"%!.*f", &[Arg::Int(n), Arg::Double(r)]).unwrap_or_default();
        r = atof(&z).value;
    }
    ctx.result_double(r);
}

/// `upperFunc` and `lowerFunc`.
fn case_func(upper: bool) -> impl Fn(&mut FuncContext<'_>, &mut [Mem]) + Send + Sync {
    move |ctx, argv| {
        let Some(mut z) = text(&mut argv[0]) else {
            return;
        };
        if too_big(ctx, z.len() as i64 + 1) {
            return;
        }
        for c in &mut z {
            *c = if upper {
                c.to_ascii_uppercase()
            } else {
                c.to_ascii_lowercase()
            };
        }
        ctx.result_text(&z);
    }
}

/// `randomFunc`
fn random_func(ctx: &mut FuncContext<'_>, _argv: &mut [Mem]) {
    let mut b = [0u8; 8];
    crate::random::randomness(&mut b);
    let mut r = i64::from_ne_bytes(b);
    if r < 0 {
        r = -(r & i64::MAX);
    }
    ctx.result_int(r);
}

/// `randomBlob`: `randomblob(N)`.
fn randomblob_func(ctx: &mut FuncContext<'_>, argv: &mut [Mem]) {
    let n = argv[0].int_value().max(1);
    if too_big(ctx, n) {
        return;
    }
    let mut b = vec![0u8; n as usize];
    crate::random::randomness(&mut b);
    ctx.result_blob(&b);
}

/// `last_insert_rowid()`
fn last_insert_rowid_func(ctx: &mut FuncContext<'_>, _argv: &mut [Mem]) {
    let v = ctx.db().map_or(0, |d| d.last_rowid);
    ctx.result_int(v);
}

/// `changes()`
fn changes_func(ctx: &mut FuncContext<'_>, _argv: &mut [Mem]) {
    let v = ctx.db().map_or(0, |d| d.n_change);
    ctx.result_int(v);
}

/// `total_changes()`
fn total_changes_func(ctx: &mut FuncContext<'_>, _argv: &mut [Mem]) {
    let v = ctx.db().map_or(0, |d| d.n_total_change);
    ctx.result_int(v);
}

/// `compareInfo`: the wildcards of GLOB or LIKE.
#[derive(Debug, Clone, Copy)]
pub struct CompareInfo {
    /// `matchAll`: `*` or `%`
    pub match_all: u32,
    /// `matchOne`: `?` or `_`
    pub match_one: u32,
    /// `matchSet`: `[` or 0
    pub match_set: u32,
    /// `noCase`
    pub no_case: bool,
}

/// `globInfo`
pub const GLOB_INFO: CompareInfo = CompareInfo {
    match_all: b'*' as u32,
    match_one: b'?' as u32,
    match_set: b'[' as u32,
    no_case: false,
};
/// `likeInfoNorm`
pub const LIKE_INFO_NORM: CompareInfo = CompareInfo {
    match_all: b'%' as u32,
    match_one: b'_' as u32,
    match_set: 0,
    no_case: true,
};
/// `likeInfoAlt`: LIKE after `PRAGMA case_sensitive_like=ON`.
pub const LIKE_INFO_ALT: CompareInfo = CompareInfo {
    no_case: false,
    ..LIKE_INFO_NORM
};

/// `SQLITE_MATCH`
pub const MATCH: i32 = 0;
/// `SQLITE_NOMATCH`
pub const NOMATCH: i32 = 1;
/// `SQLITE_NOWILDCARDMATCH`
pub const NOWILDCARDMATCH: i32 = 2;

/// `Utf8Read`: one character of `z` at `*i` (0 at the end).
fn read(z: &[u8], i: &mut usize) -> u32 {
    if *i < z.len() && z[*i] < 0x80 {
        let c = u32::from(z[*i]);
        *i += 1;
        if c == 0 {
            // (A NUL ends C's string.)
            *i -= 1;
            return 0;
        }
        return c;
    }
    let c = utf8_read(z, i);
    if c == 0 {
        *i -= 1;
    }
    c
}

/// The byte at `i`, or 0 past the end (C's terminator).
fn at(z: &[u8], i: usize) -> u8 {
    z.get(i).copied().unwrap_or(0)
}

/// `patternCompare`: match `string` against the GLOB or LIKE `pattern`;
/// `match_other` is the escape character (LIKE) or `[` (GLOB).
pub fn pattern_compare(pattern: &[u8], string: &[u8], info: &CompareInfo, match_other: u32) -> i32 {
    pattern_compare_at(pattern, 0, string, 0, info, match_other)
}

fn pattern_compare_at(
    zp: &[u8],
    mut p: usize,
    zs: &[u8],
    mut s: usize,
    info: &CompareInfo,
    match_other: u32,
) -> i32 {
    let match_one = info.match_one;
    let match_all = info.match_all;
    let no_case = info.no_case;
    let mut escaped: Option<usize> = None;
    loop {
        let mut c = read(zp, &mut p);
        if c == 0 {
            break;
        }
        if c == match_all {
            loop {
                c = read(zp, &mut p);
                if !(c == match_all || (c == match_one && match_one != 0)) {
                    break;
                }
                if c == match_one && read(zs, &mut s) == 0 {
                    return NOWILDCARDMATCH;
                }
            }
            if c == 0 {
                return MATCH;
            } else if c == match_other {
                if info.match_set == 0 {
                    c = read(zp, &mut p);
                    if c == 0 {
                        return NOWILDCARDMATCH;
                    }
                } else {
                    while at(zs, s) != 0 {
                        let m = pattern_compare_at(zp, p - 1, zs, s, info, match_other);
                        if m != NOMATCH {
                            return m;
                        }
                        s = skip_utf8(zs, s);
                    }
                    return NOWILDCARDMATCH;
                }
            }
            if c < 0x80 {
                let (a, b) = if no_case {
                    (
                        (c as u8).to_ascii_uppercase(),
                        (c as u8).to_ascii_lowercase(),
                    )
                } else {
                    (c as u8, c as u8)
                };
                loop {
                    while at(zs, s) != 0 && at(zs, s) != a && at(zs, s) != b {
                        s += 1;
                    }
                    if at(zs, s) == 0 {
                        break;
                    }
                    s += 1;
                    let m = pattern_compare_at(zp, p, zs, s, info, match_other);
                    if m != NOMATCH {
                        return m;
                    }
                }
            } else {
                loop {
                    let c2 = read(zs, &mut s);
                    if c2 == 0 {
                        break;
                    }
                    if c2 != c {
                        continue;
                    }
                    let m = pattern_compare_at(zp, p, zs, s, info, match_other);
                    if m != NOMATCH {
                        return m;
                    }
                }
            }
            return NOWILDCARDMATCH;
        }
        if c == match_other {
            if info.match_set == 0 {
                c = read(zp, &mut p);
                if c == 0 {
                    return NOMATCH;
                }
                escaped = Some(p);
            } else {
                let mut prior_c = 0u32;
                let mut seen = false;
                let mut invert = false;
                c = read(zs, &mut s);
                if c == 0 {
                    return NOMATCH;
                }
                let mut c2 = read(zp, &mut p);
                if c2 == u32::from(b'^') {
                    invert = true;
                    c2 = read(zp, &mut p);
                }
                if c2 == u32::from(b']') {
                    if c == u32::from(b']') {
                        seen = true;
                    }
                    c2 = read(zp, &mut p);
                }
                while c2 != 0 && c2 != u32::from(b']') {
                    if c2 == u32::from(b'-') && at(zp, p) != b']' && at(zp, p) != 0 && prior_c > 0 {
                        c2 = read(zp, &mut p);
                        if c >= prior_c && c <= c2 {
                            seen = true;
                        }
                        prior_c = 0;
                    } else {
                        if c == c2 {
                            seen = true;
                        }
                        prior_c = c2;
                    }
                    c2 = read(zp, &mut p);
                }
                if c2 == 0 || !(seen ^ invert) {
                    return NOMATCH;
                }
                continue;
            }
        }
        let c2 = read(zs, &mut s);
        if c == c2 {
            continue;
        }
        if no_case && c < 0x80 && c2 < 0x80 && (c as u8).eq_ignore_ascii_case(&(c2 as u8)) {
            continue;
        }
        if c == match_one && Some(p) != escaped && c2 != 0 {
            continue;
        }
        return NOMATCH;
    }
    if at(zs, s) == 0 {
        MATCH
    } else {
        NOMATCH
    }
}

/// `sqlite3_strglob`: 0 if `string` matches the GLOB `pattern`.
pub fn strglob(pattern: Option<&[u8]>, string: Option<&[u8]>) -> i32 {
    match (pattern, string) {
        (p, None) => i32::from(p.is_some()),
        (None, _) => 1,
        (Some(p), Some(s)) => pattern_compare(p, s, &GLOB_INFO, u32::from(b'[')),
    }
}

/// `sqlite3_strlike`: 0 if `string` matches the LIKE `pattern`, with
/// escape character `esc`.
pub fn strlike(pattern: Option<&[u8]>, string: Option<&[u8]>, esc: u32) -> i32 {
    match (pattern, string) {
        (p, None) => i32::from(p.is_some()),
        (None, _) => 1,
        (Some(p), Some(s)) => pattern_compare(p, s, &LIKE_INFO_NORM, esc),
    }
}

/// `likeFunc`: `like(A,B[,E])` or `glob(A,B)` (`glob`); `case_sensitive`
/// selects `likeInfoAlt` for LIKE.
pub(crate) fn like_func_with(
    glob: bool,
    case_sensitive: bool,
) -> impl Fn(&mut FuncContext<'_>, &mut [Mem]) + Send + Sync {
    move |ctx, argv| {
        let mut info = if glob {
            GLOB_INFO
        } else if case_sensitive {
            LIKE_INFO_ALT
        } else {
            LIKE_INFO_NORM
        };
        let n_pat = bytes(&mut argv[0]);
        if n_pat > ctx_limit(ctx, limit::LIKE_PATTERN_LENGTH) {
            ctx.result_error(b"LIKE or GLOB pattern too complex");
            return;
        }
        let escape;
        if argv.len() == 3 {
            let Some(e) = text(&mut argv[2]) else { return };
            if utf8_char_len(&e, None) != 1 {
                ctx.result_error(b"ESCAPE expression must be a single character");
                return;
            }
            let mut i = 0;
            escape = utf8_read(&e, &mut i);
            if escape == info.match_all {
                info.match_all = 0;
            }
            if escape == info.match_one {
                info.match_one = 0;
            }
        } else {
            escape = info.match_set;
        }
        // (Both read in place: no copies.)
        let (pat, rest) = argv.split_at_mut(1);
        let b = pat[0].value_text(UTF8);
        let a = rest[0].value_text(UTF8);
        if let (Some(a), Some(b)) = (a, b) {
            let r = pattern_compare(cstr(b), cstr(a), &info, escape);
            ctx.result_int(i64::from(r == MATCH));
        }
    }
}

/// `nullifFunc`
fn nullif_func(ctx: &mut FuncContext<'_>, argv: &mut [Mem]) {
    let coll = ctx.coll_seq().cloned();
    if mem_compare(&argv[0], &argv[1], coll.as_deref()) != 0 {
        let v = argv[0].clone();
        ctx.result_value(&v);
    }
}

/// `SQLITE_VERSION`
pub const SQLITE_VERSION: &str = "3.54.1";
/// `SQLITE_SOURCE_ID`
pub const SQLITE_SOURCE_ID: &str =
    "2026-10-16 14:45:20 555e07ef33f69a0957d24d8e555b702464a131d6f1607f4c3c1e4551e8e6ca76";

/// `versionFunc`
fn version_func(ctx: &mut FuncContext<'_>, _argv: &mut [Mem]) {
    ctx.result_text(SQLITE_VERSION.as_bytes());
}

/// `sourceidFunc`
fn sourceid_func(ctx: &mut FuncContext<'_>, _argv: &mut [Mem]) {
    ctx.result_text(SQLITE_SOURCE_ID.as_bytes());
}

/// `errlogFunc`: `sqlite_log(CODE,MSG)`.
fn errlog_func(_ctx: &mut FuncContext<'_>, argv: &mut [Mem]) {
    let code = argv[0].int_value() as i32;
    let msg = text(&mut argv[1]).unwrap_or_default();
    crate::log::log(ErrorCode(code), cstr(&msg));
}

/// `azCompileOpt`: the options C's build reports, with the extensions the
/// port has built in (FTS5, R-Tree, Geopoly, `carray()`, `dbstat`).
pub const COMPILE_OPTIONS: &[&str] = &[
    "ATOMIC_INTRINSICS=1",
    "COMPILER=gcc-13.3.0",
    "DEFAULT_AUTOVACUUM",
    "DEFAULT_CACHE_SIZE=-2000",
    "DEFAULT_FILE_FORMAT=4",
    "DEFAULT_JOURNAL_SIZE_LIMIT=-1",
    "DEFAULT_MMAP_SIZE=0",
    "DEFAULT_PAGE_SIZE=4096",
    "DEFAULT_PCACHE_INITSZ=20",
    "DEFAULT_RECURSIVE_TRIGGERS",
    "DEFAULT_SECTOR_SIZE=4096",
    "DEFAULT_SYNCHRONOUS=2",
    "DEFAULT_WAL_AUTOCHECKPOINT=1000",
    "DEFAULT_WAL_SYNCHRONOUS=2",
    "DEFAULT_WORKER_THREADS=0",
    "DIRECT_OVERFLOW_READ",
    "ENABLE_BYTECODE_VTAB",
    "ENABLE_CARRAY",
    "ENABLE_DBPAGE_VTAB",
    "ENABLE_DBSTAT_VTAB",
    "ENABLE_FTS3",
    "ENABLE_FTS4",
    "ENABLE_FTS5",
    "ENABLE_GEOPOLY",
    "ENABLE_MATH_FUNCTIONS",
    "ENABLE_PERCENTILE",
    "ENABLE_RTREE",
    "MALLOC_SOFT_LIMIT=1024",
    "MAX_ATTACHED=10",
    "MAX_COLUMN=2000",
    "MAX_COMPOUND_SELECT=500",
    "MAX_DEFAULT_PAGE_SIZE=8192",
    "MAX_EXPR_DEPTH=1000",
    "MAX_FUNCTION_ARG=1000",
    "MAX_LENGTH=1000000000",
    "MAX_LIKE_PATTERN_LENGTH=50000",
    "MAX_MMAP_SIZE=0x7fff0000",
    "MAX_PAGE_COUNT=0xfffffffe",
    "MAX_PAGE_SIZE=65536",
    "MAX_SCHEMA=10000000",
    "MAX_SQL_LENGTH=1000000000",
    "MAX_TRIGGER_DEPTH=1000",
    "MAX_VARIABLE_NUMBER=32766",
    "MAX_VDBE_OP=250000000",
    "MAX_WORKER_THREADS=8",
    "MUTEX_PTHREADS",
    "SYSTEM_MALLOC",
    "TEMP_STORE=1",
    "THREADSAFE=1",
];

/// `sqlite3_compileoption_used`
pub fn compileoption_used(name: &[u8]) -> bool {
    let name = if name.len() >= 7 && name[..7].eq_ignore_ascii_case(b"SQLITE_") {
        &name[7..]
    } else {
        name
    };
    let name = cstr(name);
    let n = name.len();
    compile_options().any(|o| {
        let o = o.as_bytes();
        o.len() >= n && o[..n].eq_ignore_ascii_case(name) && !is_id_char(at(o, n))
    })
}

/// `sqlite3_compileoption_get`
pub fn compileoption_get(n: i64) -> Option<&'static str> {
    usize::try_from(n)
        .ok()
        .and_then(|i| compile_options().nth(i))
}

/// [`COMPILE_OPTIONS`] with the default page size in use
/// (`pager::set_default_page_size`).
pub fn compile_options() -> impl Iterator<Item = &'static str> {
    COMPILE_OPTIONS.iter().map(|&o| {
        if !o.starts_with("DEFAULT_PAGE_SIZE=") {
            return o;
        }
        match crate::pager::default_page_size() {
            512 => "DEFAULT_PAGE_SIZE=512",
            1024 => "DEFAULT_PAGE_SIZE=1024",
            2048 => "DEFAULT_PAGE_SIZE=2048",
            8192 => "DEFAULT_PAGE_SIZE=8192",
            _ => o,
        }
    })
}

/// `compileoptionusedFunc`
fn compileoption_used_func(ctx: &mut FuncContext<'_>, argv: &mut [Mem]) {
    if let Some(z) = text(&mut argv[0]) {
        ctx.result_int(i64::from(compileoption_used(&z)));
    }
}

/// `compileoptiongetFunc`
fn compileoption_get_func(ctx: &mut FuncContext<'_>, argv: &mut [Mem]) {
    let n = i64::from(argv[0].int_value() as i32);
    match compileoption_get(n) {
        Some(z) => ctx.result_text(z.as_bytes()),
        None => ctx.result_null(),
    }
}

const HEXDIGITS: &[u8; 16] = b"0123456789ABCDEF";

/// `sqlite3QuoteValue`: append `v` as an SQL literal; with `escape`,
/// control characters in text become `unistr()` escapes.
pub fn quote_value(s: &mut StrAccum, v: &mut Mem, escape: bool) {
    match v.value_type() {
        FLOAT => s.appendf(b"%!0.17g", &[Arg::Double(v.real_value())]),
        INTEGER => s.appendf(b"%lld", &[Arg::Int(v.int_value())]),
        BLOB => {
            let b = blob(v).unwrap_or_default();
            let mut z = Vec::with_capacity(b.len() * 2 + 3);
            z.extend_from_slice(b"X'");
            for c in &b {
                z.push(HEXDIGITS[usize::from(c >> 4)]);
                z.push(HEXDIGITS[usize::from(c & 0x0f)]);
            }
            z.push(b'\'');
            s.append(&z);
        }
        TEXT => {
            let t = text(v).unwrap_or_default();
            let f: &[u8] = if escape { b"%#Q" } else { b"%Q" };
            s.appendf(f, &[Arg::Str(Some(cstr(&t)))]);
        }
        _ => s.append(b"NULL"),
    }
}

/// `isNHex`: the value of the `n` hex digits at `z[i..]`, if they are.
fn is_n_hex(z: &[u8], i: usize, n: usize) -> Option<u32> {
    let mut v = 0u32;
    for k in 0..n {
        let c = at(z, i + k);
        if !is_xdigit(c) {
            return None;
        }
        v = (v << 4) + u32::from(hex_to_int(c));
    }
    Some(v)
}

/// `unistrFunc`: `unistr(X)`, with its backslash escapes decoded.
fn unistr_func(ctx: &mut FuncContext<'_>, argv: &mut [Mem]) {
    let Some(z) = text(&mut argv[0]) else { return };
    let z = cstr(&z).to_vec();
    let n = z.len();
    let mut out = Vec::with_capacity(n);
    let mut i = 0;
    while i < n {
        let Some(k) = z[i..].iter().position(|&c| c == b'\\') else {
            out.extend_from_slice(&z[i..]);
            break;
        };
        out.extend_from_slice(&z[i..i + k]);
        i += k;
        let c1 = at(&z, i + 1);
        let v = if c1 == b'\\' {
            i += 2;
            out.push(b'\\');
            continue;
        } else if is_xdigit(c1) {
            let v = is_n_hex(&z, i + 1, 4);
            i += 5;
            v
        } else if c1 == b'+' {
            let v = is_n_hex(&z, i + 2, 6);
            i += 8;
            v
        } else if c1 == b'u' {
            let v = is_n_hex(&z, i + 2, 4);
            i += 6;
            v
        } else if c1 == b'U' {
            let v = is_n_hex(&z, i + 2, 8);
            i += 10;
            v
        } else {
            None
        };
        match v {
            Some(v) => push_utf8(&mut out, v),
            None => {
                ctx.result_error(b"invalid Unicode escape");
                return;
            }
        }
    }
    ctx.result_text(&out);
}

/// `quoteFunc`: `quote(X)` (or `unistr_quote(X)`, `escape`).
fn quote_func(escape: bool) -> impl Fn(&mut FuncContext<'_>, &mut [Mem]) + Send + Sync {
    move |ctx, argv| {
        let mut s = StrAccum::new(ctx_limit(ctx, limit::LENGTH));
        quote_value(&mut s, &mut argv[0], escape);
        result_str(ctx, s);
    }
}

/// `unicodeFunc`
fn unicode_func(ctx: &mut FuncContext<'_>, argv: &mut [Mem]) {
    if let Some(z) = text(&mut argv[0]) {
        if at(&z, 0) != 0 {
            let mut i = 0;
            ctx.result_int(i64::from(utf8_read(&z, &mut i)));
        }
    }
}

/// `charFunc`: `char(X,...)`.
fn char_func(ctx: &mut FuncContext<'_>, argv: &mut [Mem]) {
    let mut out = Vec::with_capacity(argv.len() * 4);
    for a in argv.iter() {
        let mut x = a.int_value();
        if !(0..=0x10ffff).contains(&x) {
            x = 0xfffd;
        }
        let c = (x & 0x1f_ffff) as u32;
        if c < 0x80 {
            out.push((c & 0xff) as u8);
        } else if c < 0x800 {
            out.push(0xc0 + ((c >> 6) & 0x1f) as u8);
            out.push(0x80 + (c & 0x3f) as u8);
        } else if c < 0x10000 {
            out.push(0xe0 + ((c >> 12) & 0x0f) as u8);
            out.push(0x80 + ((c >> 6) & 0x3f) as u8);
            out.push(0x80 + (c & 0x3f) as u8);
        } else {
            out.push(0xf0 + ((c >> 18) & 0x07) as u8);
            out.push(0x80 + ((c >> 12) & 0x3f) as u8);
            out.push(0x80 + ((c >> 6) & 0x3f) as u8);
            out.push(0x80 + (c & 0x3f) as u8);
        }
    }
    ctx.result_text(&out);
}

/// `hexFunc`
fn hex_func(ctx: &mut FuncContext<'_>, argv: &mut [Mem]) {
    let b = argv[0].value_blob().map(<[u8]>::to_vec).unwrap_or_default();
    if too_big(ctx, b.len() as i64 * 2 + 1) {
        return;
    }
    let mut z = Vec::with_capacity(b.len() * 2);
    for c in &b {
        z.push(HEXDIGITS[usize::from(c >> 4)]);
        z.push(HEXDIGITS[usize::from(c & 0x0f)]);
    }
    ctx.result_text(&z);
}

/// `strContainsChar`
fn str_contains_char(z: &[u8], ch: u32) -> bool {
    let mut i = 0;
    while i < z.len() {
        if read(z, &mut i) == ch {
            return true;
        }
        if at(z, i) == 0 && i < z.len() {
            i += 1;
        }
    }
    false
}

/// `unhexFunc`: `unhex(X[,Y])`.
fn unhex_func(ctx: &mut FuncContext<'_>, argv: &mut [Mem]) {
    let pass = if argv.len() == 2 {
        text(&mut argv[1])
    } else {
        Some(Vec::new())
    };
    let hex = text(&mut argv[0]);
    let (Some(hex), Some(pass)) = (hex, pass) else {
        return;
    };
    let hex = cstr(&hex);
    if too_big(ctx, hex.len() as i64 / 2 + 1) {
        return;
    }
    let mut out = Vec::with_capacity(hex.len() / 2);
    let mut i = 0;
    'outer: while at(hex, i) != 0 {
        let mut c = at(hex, i);
        while !is_xdigit(c) {
            let ch = read(hex, &mut i);
            if !str_contains_char(&pass, ch) {
                return;
            }
            c = at(hex, i);
            if c == 0 {
                break 'outer;
            }
        }
        i += 1;
        let d = at(hex, i);
        i += 1;
        if !is_xdigit(d) {
            return;
        }
        out.push((hex_to_int(c) << 4) | hex_to_int(d));
    }
    ctx.result_blob(&out);
}

/// `zeroblobFunc`
fn zeroblob_func(ctx: &mut FuncContext<'_>, argv: &mut [Mem]) {
    let n = argv[0].int_value().max(0);
    ctx.result_zeroblob(n as u64);
}

/// `replaceFunc`: `replace(A,B,C)`.
fn replace_func(ctx: &mut FuncContext<'_>, argv: &mut [Mem]) {
    let Some(s) = text(&mut argv[0]) else { return };
    let Some(pat) = text(&mut argv[1]) else {
        return;
    };
    if at(&pat, 0) == 0 {
        ctx.result_text(&s);
        return;
    }
    let Some(rep) = text(&mut argv[2]) else {
        return;
    };
    let limit = ctx.limit_length();
    let (n_str, n_pat, n_rep) = (s.len(), pat.len(), rep.len());
    if too_big(ctx, n_str as i64 + 1) {
        return;
    }
    let mut n_out = n_str as i64 + 1;
    let mut out = Vec::with_capacity(n_str);
    let mut i = 0usize;
    while i + n_pat <= n_str {
        if s[i] != pat[0] || s[i..i + n_pat] != pat[..] {
            out.push(s[i]);
        } else {
            if n_rep > n_pat {
                n_out += (n_rep - n_pat) as i64;
                if n_out - 1 > limit {
                    ctx.result_error_toobig();
                    return;
                }
            }
            out.extend_from_slice(&rep);
            i += n_pat - 1;
        }
        i += 1;
    }
    out.extend_from_slice(&s[i.min(n_str)..]);
    ctx.result_text(&out);
}

/// `trimFunc`: `ltrim`, `rtrim` and `trim` (`flags` 1, 2 and 3).
fn trim_func(flags: u8) -> impl Fn(&mut FuncContext<'_>, &mut [Mem]) + Send + Sync {
    move |ctx, argv| {
        if argv[0].value_type() == NULL {
            return;
        }
        let Some(z) = text(&mut argv[0]) else { return };
        let chars: Vec<Vec<u8>> = if argv.len() == 1 {
            vec![b" ".to_vec()]
        } else {
            let Some(set) = text(&mut argv[1]) else {
                return;
            };
            let set = cstr(&set);
            let mut v = Vec::new();
            let mut i = 0;
            while i < set.len() {
                let j = skip_utf8(set, i).min(set.len());
                v.push(set[i..j].to_vec());
                i = j;
            }
            v
        };
        let (mut a, mut b) = (0usize, z.len());
        if !chars.is_empty() {
            if flags & 1 != 0 {
                while a < b {
                    let Some(c) = chars
                        .iter()
                        .find(|c| c.len() <= b - a && z[a..a + c.len()] == c[..])
                    else {
                        break;
                    };
                    a += c.len();
                }
            }
            if flags & 2 != 0 {
                while a < b {
                    let Some(c) = chars
                        .iter()
                        .find(|c| c.len() <= b - a && z[b - c.len()..b] == c[..])
                    else {
                        break;
                    };
                    b -= c.len();
                }
            }
        }
        ctx.result_text(&z[a..b]);
    }
}

/// `concatFuncCore`
fn concat_core(ctx: &mut FuncContext<'_>, argv: &mut [Mem], sep: &[u8]) {
    let mut out = Vec::new();
    let mut not_null = false;
    for a in argv.iter_mut() {
        if a.value_type() != NULL {
            if let Some(v) = text(a) {
                if not_null && !sep.is_empty() {
                    out.extend_from_slice(sep);
                }
                out.extend_from_slice(&v);
                not_null = true;
            }
        }
    }
    ctx.result_text(&out);
}

/// `concatFunc`
fn concat_func(ctx: &mut FuncContext<'_>, argv: &mut [Mem]) {
    concat_core(ctx, argv, b"");
}

/// `concatwsFunc`
fn concat_ws_func(ctx: &mut FuncContext<'_>, argv: &mut [Mem]) {
    let Some(sep) = text(&mut argv[0]) else {
        return;
    };
    concat_core(ctx, &mut argv[1..], &sep);
}

/// `signFunc`
fn sign_func(ctx: &mut FuncContext<'_>, argv: &mut [Mem]) {
    let t = argv[0].value_numeric_type();
    if t != INTEGER && t != FLOAT {
        return;
    }
    let x = argv[0].real_value();
    ctx.result_int(if x < 0.0 {
        -1
    } else if x > 0.0 {
        1
    } else {
        0
    });
}

/// `loadExt`: extensions cannot be loaded.
fn load_ext_func(ctx: &mut FuncContext<'_>, _argv: &mut [Mem]) {
    ctx.result_error(b"not authorized");
}

// ---------------------------------------------------------------------
// Aggregates
// ---------------------------------------------------------------------

/// `SumCtx`
#[derive(Debug, Clone, Default)]
struct SumCtx {
    r_sum: f64,
    r_err: f64,
    i_sum: i64,
    cnt: i64,
    approx: bool,
    ovrfl: bool,
}

/// `sqlite3IsOverflow`: infinite or NaN.
fn is_overflow(x: f64) -> bool {
    !x.is_finite()
}

impl SumCtx {
    /// `kahanBabuskaNeumaierStep`
    fn kbn_step(&mut self, r: f64) {
        let s = self.r_sum;
        let t = s + r;
        if s.abs() > r.abs() {
            self.r_err += (s - t) + r;
        } else {
            self.r_err += (r - t) + s;
        }
        self.r_sum = t;
    }

    /// `kahanBabuskaNeumaierStepInt64`
    fn kbn_step_int(&mut self, v: i64) {
        if v <= -4_503_599_627_370_496 || v >= 4_503_599_627_370_496 {
            let sm = v % 16384;
            let big = v - sm;
            self.kbn_step(big as f64);
            self.kbn_step(sm as f64);
        } else {
            self.kbn_step(v as f64);
        }
    }

    /// `kahanBabuskaNeumaierInit`
    fn kbn_init(&mut self, v: i64) {
        if v <= -4_503_599_627_370_496 || v >= 4_503_599_627_370_496 {
            let sm = v % 16384;
            self.r_sum = (v - sm) as f64;
            self.r_err = sm as f64;
        } else {
            self.r_sum = v as f64;
            self.r_err = 0.0;
        }
    }
}

/// `sum()`, `total()` and `avg()`.
#[derive(Debug, Clone, Copy)]
enum SumKind {
    Sum,
    Total,
    Avg,
}

struct SumFunc(SumKind);

impl AggregateFunction for SumFunc {
    fn step(&self, ctx: &mut FuncContext<'_>, argv: &mut [Mem]) {
        let t = argv[0].value_numeric_type();
        let p = ctx.aggregate_context::<SumCtx>();
        if t == NULL {
            return;
        }
        p.cnt += 1;
        if !p.approx {
            if t != INTEGER {
                p.kbn_init(p.i_sum);
                p.approx = true;
                p.kbn_step(argv[0].real_value());
            } else {
                let v = argv[0].int_value();
                match add_int64(p.i_sum, v) {
                    Some(x) => p.i_sum = x,
                    None => {
                        p.ovrfl = true;
                        p.kbn_init(p.i_sum);
                        p.approx = true;
                        p.kbn_step_int(v);
                    }
                }
            }
        } else if t == INTEGER {
            p.kbn_step_int(argv[0].int_value());
        } else {
            p.ovrfl = false;
            p.kbn_step(argv[0].real_value());
        }
    }

    fn inverse(&self, ctx: &mut FuncContext<'_>, argv: &mut [Mem]) {
        let t = argv[0].value_numeric_type();
        let p = ctx.aggregate_context::<SumCtx>();
        if t == NULL {
            return;
        }
        p.cnt -= 1;
        if !p.approx {
            if let Some(x) = sub_int64(p.i_sum, argv[0].int_value()) {
                p.i_sum = x;
                return;
            }
            p.ovrfl = true;
            p.approx = true;
            p.kbn_init(p.i_sum);
        }
        if t == INTEGER {
            let v = argv[0].int_value();
            if v != i64::MIN {
                p.kbn_step_int(-v);
            } else {
                p.kbn_step_int(i64::MAX);
                p.kbn_step_int(1);
            }
        } else {
            p.kbn_step(-argv[0].real_value());
        }
    }

    fn finalize(&self, ctx: &mut FuncContext<'_>) {
        let p = ctx.existing_aggregate_context::<SumCtx>().cloned();
        match self.0 {
            SumKind::Sum => {
                let Some(p) = p.filter(|p| p.cnt > 0) else {
                    return;
                };
                if p.approx {
                    if p.ovrfl {
                        ctx.result_error(b"integer overflow");
                    } else if !is_overflow(p.r_err) {
                        ctx.result_double(p.r_sum + p.r_err);
                    } else {
                        ctx.result_double(p.r_sum);
                    }
                } else {
                    ctx.result_int(p.i_sum);
                }
            }
            SumKind::Avg => {
                let Some(p) = p.filter(|p| p.cnt > 0) else {
                    return;
                };
                let r = if p.approx {
                    let mut r = p.r_sum;
                    if !is_overflow(p.r_err) {
                        r += p.r_err;
                    }
                    r
                } else {
                    p.i_sum as f64
                };
                ctx.result_double(r / p.cnt as f64);
            }
            SumKind::Total => {
                let r = match p {
                    Some(p) if p.approx => {
                        let mut r = p.r_sum;
                        if !is_overflow(p.r_err) {
                            r += p.r_err;
                        }
                        r
                    }
                    Some(p) => p.i_sum as f64,
                    None => 0.0,
                };
                ctx.result_double(r);
            }
        }
    }

    fn value(&self, ctx: &mut FuncContext<'_>) {
        self.finalize(ctx);
    }
}

/// `CountCtx`
#[derive(Debug, Clone, Default)]
struct CountCtx {
    n: i64,
}

/// `count()` and `count(X)`.
struct CountFunc;

impl AggregateFunction for CountFunc {
    fn step(&self, ctx: &mut FuncContext<'_>, argv: &mut [Mem]) {
        let counts = argv.is_empty() || argv[0].value_type() != NULL;
        let p = ctx.aggregate_context::<CountCtx>();
        if counts {
            p.n += 1;
        }
    }
    fn inverse(&self, ctx: &mut FuncContext<'_>, argv: &mut [Mem]) {
        let counts = argv.is_empty() || argv[0].value_type() != NULL;
        let p = ctx.aggregate_context::<CountCtx>();
        if counts {
            p.n -= 1;
        }
    }
    fn finalize(&self, ctx: &mut FuncContext<'_>) {
        let n = ctx
            .existing_aggregate_context::<CountCtx>()
            .map_or(0, |p| p.n);
        ctx.result_int(n);
    }
    fn value(&self, ctx: &mut FuncContext<'_>) {
        self.finalize(ctx);
    }
}

/// The best value so far of `min(X)` or `max(X)` (C keeps a `Mem` whose
/// `flags` are 0 until the first value).
#[derive(Debug, Clone, Default)]
struct MinMaxCtx {
    best: Option<Mem>,
}

/// `min(X)` and `max(X)`: `minmaxStep`, `minMaxFinalize`, `minMaxValue`.
struct MinMaxFunc {
    max: bool,
}

impl AggregateFunction for MinMaxFunc {
    fn step(&self, ctx: &mut FuncContext<'_>, argv: &mut [Mem]) {
        let coll = ctx.coll_seq().cloned();
        let is_null = argv[0].value_type() == NULL;
        let p = ctx.aggregate_context::<MinMaxCtx>();
        let skip = match &p.best {
            _ if is_null => p.best.is_some(),
            Some(b) => {
                let cmp = mem_compare(b, &argv[0], coll.as_deref());
                if (self.max && cmp < 0) || (!self.max && cmp > 0) {
                    p.best = Some(argv[0].clone());
                    false
                } else {
                    true
                }
            }
            None => {
                p.best = Some(argv[0].clone());
                false
            }
        };
        if skip {
            ctx.skip_accumulator_load();
        }
    }
    fn finalize(&self, ctx: &mut FuncContext<'_>) {
        let b = ctx
            .existing_aggregate_context::<MinMaxCtx>()
            .and_then(|p| p.best.clone());
        if let Some(b) = b {
            ctx.result_value(&b);
        }
    }
    fn value(&self, ctx: &mut FuncContext<'_>) {
        self.finalize(ctx);
    }
}

/// `GroupConcatCtx`: the text so far, and for removing rows from the
/// front (`xInverse`), the lengths of the separators.
#[derive(Debug, Clone, Default)]
struct GroupConcatCtx {
    text: Vec<u8>,
    /// The `StrAccum`'s `mxAlloc` is set: a value has been added.
    started: bool,
    /// `accError` is `SQLITE_TOOBIG`.
    too_big: bool,
    n_accum: i32,
    n_first_sep: i32,
    sep_lengths: Option<Vec<i32>>,
}

impl GroupConcatCtx {
    /// `sqlite3_str_append`, which gives up (and empties the text) past
    /// the limit.
    fn append(&mut self, z: &[u8], limit: i64) {
        if self.too_big || z.is_empty() {
            return;
        }
        if (self.text.len() + z.len() + 1) as i64 > limit {
            self.text.clear();
            self.too_big = true;
            return;
        }
        self.text.extend_from_slice(z);
    }
}

/// `group_concat(X[,SEP])` and `string_agg(X,SEP)`.
struct GroupConcatFunc;

impl AggregateFunction for GroupConcatFunc {
    fn step(&self, ctx: &mut FuncContext<'_>, argv: &mut [Mem]) {
        if argv[0].value_type() == NULL {
            return;
        }
        let limit = ctx_limit(ctx, limit::LENGTH);
        let sep = if argv.len() == 2 {
            text(&mut argv[1])
        } else {
            None
        };
        let n_sep_arg = if argv.len() == 2 {
            bytes(&mut argv[1]) as i32
        } else {
            0
        };
        let val = text(&mut argv[0]);
        let p = ctx.aggregate_context::<GroupConcatCtx>();
        let first = !p.started;
        p.started = true;
        if argv.len() == 1 {
            if !first {
                p.append(b",", limit);
            } else {
                p.n_first_sep = 1;
            }
        } else if !first {
            let n_sep = match &sep {
                Some(z) => {
                    p.append(z, limit);
                    z.len() as i32
                }
                None => 0,
            };
            if n_sep != p.n_first_sep || p.sep_lengths.is_some() {
                let n_accum = p.n_accum as usize;
                let first_sep = p.n_first_sep;
                let v = p
                    .sep_lengths
                    .get_or_insert_with(|| vec![first_sep; n_accum.saturating_sub(1)]);
                v.resize(n_accum, 0);
                if n_accum > 0 {
                    v[n_accum - 1] = n_sep;
                }
            }
        } else {
            p.n_first_sep = n_sep_arg;
        }
        p.n_accum += 1;
        if let Some(v) = val {
            p.append(&v, limit);
        }
    }

    fn inverse(&self, ctx: &mut FuncContext<'_>, argv: &mut [Mem]) {
        if argv[0].value_type() == NULL {
            return;
        }
        let _ = text(&mut argv[0]);
        let mut n_vs = bytes(&mut argv[0]) as i32;
        let p = ctx.aggregate_context::<GroupConcatCtx>();
        p.n_accum -= 1;
        if let Some(v) = &mut p.sep_lengths {
            if p.n_accum > 0 {
                n_vs += v[0];
                v.remove(0);
            }
        } else {
            n_vs += p.n_first_sep;
        }
        if n_vs as usize >= p.text.len() {
            p.text.clear();
        } else {
            p.text.drain(..n_vs as usize);
        }
        if p.text.is_empty() {
            p.started = false;
            p.sep_lengths = None;
        }
    }

    fn finalize(&self, ctx: &mut FuncContext<'_>) {
        let Some(p) = ctx.existing_aggregate_context::<GroupConcatCtx>().cloned() else {
            return;
        };
        if p.too_big {
            ctx.result_error_toobig();
        } else {
            ctx.result_text(&p.text);
        }
    }

    fn value(&self, ctx: &mut FuncContext<'_>) {
        let Some(p) = ctx.existing_aggregate_context::<GroupConcatCtx>().cloned() else {
            return;
        };
        if p.n_accum > 0 {
            if p.too_big {
                ctx.result_error_toobig();
            } else {
                ctx.result_text(&p.text);
            }
        }
    }
}

/// `sqlite3InvalidFunction`: the function `sqlite3_overload_function`
/// declares, which fails when called.
pub fn invalid_function(name: String) -> FuncImpl {
    scalar(move |ctx, _argv| {
        let msg = format!("unable to use function {name} in the requested context");
        ctx.result_error(msg.as_bytes());
    })
}

/// `sqlite3_overload_function`: declare `name` with `n_arg` arguments, if
/// no function of that name and number of arguments exists, so that a
/// virtual table may overload it.
pub fn overload_function(db: &mut crate::connection::Connection, name: &str, n_arg: i16) {
    if super::expr::find_function(db, name.as_bytes(), i32::from(n_arg), 1).is_some() {
        return;
    }
    db.funcs.insert(
        0,
        crate::connection::UserFunc {
            def: Arc::new(crate::vdbe::program::FuncDef {
                name: name.to_ascii_lowercase(),
                n_arg,
                func_flags: 1 | super::expr::func::UNSAFE,
                imp: invalid_function(name.to_string()),
            }),
            has_value: false,
        },
    );
}

// ---------------------------------------------------------------------
// The built-in window functions (window.c)
// ---------------------------------------------------------------------

/// `struct CallCount`
#[derive(Debug, Clone, Default)]
struct CallCount {
    n_value: i64,
    n_step: i64,
    n_total: i64,
}

/// The window functions of `sqlite3WindowFunctions`, by name.
#[derive(Debug, Clone, Copy, PartialEq)]
enum WinKind {
    RowNumber,
    DenseRank,
    Rank,
    PercentRank,
    CumeDist,
    Ntile,
    LastValue,
    NthValue,
    FirstValue,
    /// `lead()` and `lag()`, which the code generator computes itself.
    Noop,
}

/// `struct NtileCtx`
#[derive(Debug, Clone, Default)]
struct NtileCtx {
    n_total: i64,
    n_param: i64,
    i_row: i64,
}

/// `struct NthValueCtx` (and `first_value()`'s state)
#[derive(Debug, Clone, Default)]
struct NthValueCtx {
    n_step: i64,
    value: Option<Mem>,
}

/// `struct LastValueCtx`
#[derive(Debug, Clone, Default)]
struct LastValueCtx {
    val: Option<Mem>,
    n_val: i32,
}

struct WindowFunc(WinKind);

impl AggregateFunction for WindowFunc {
    fn step(&self, ctx: &mut FuncContext<'_>, argv: &mut [Mem]) {
        match self.0 {
            WinKind::RowNumber => ctx.aggregate_context::<CountCtx>().n += 1,
            WinKind::DenseRank => ctx.aggregate_context::<CallCount>().n_step = 1,
            WinKind::Rank => {
                let p = ctx.aggregate_context::<CallCount>();
                p.n_step += 1;
                if p.n_value == 0 {
                    p.n_value = p.n_step;
                }
            }
            WinKind::PercentRank | WinKind::CumeDist => {
                ctx.aggregate_context::<CallCount>().n_total += 1
            }
            WinKind::Ntile => {
                let n = argv[0].int_value();
                let p = ctx.aggregate_context::<NtileCtx>();
                let mut bad = false;
                if p.n_total == 0 {
                    p.n_param = n;
                    bad = n <= 0;
                }
                p.n_total += 1;
                if bad {
                    ctx.result_error(b"argument of ntile must be a positive integer");
                }
            }
            WinKind::LastValue => {
                let v = argv[0].value_dup();
                let p = ctx.aggregate_context::<LastValueCtx>();
                p.val = Some(v);
                p.n_val += 1;
            }
            WinKind::NthValue => {
                let i_val = match argv[1].value_numeric_type() {
                    INTEGER => Some(argv[1].int_value()),
                    FLOAT => {
                        let f = argv[1].real_value();
                        (crate::vdbe::mem::real_to_i64(f) as f64 == f).then_some(f as i64)
                    }
                    _ => None,
                };
                let Some(i_val) = i_val.filter(|&v| v > 0) else {
                    ctx.result_error(b"second argument to nth_value must be a positive integer");
                    return;
                };
                let v = argv[0].value_dup();
                let p = ctx.aggregate_context::<NthValueCtx>();
                p.n_step += 1;
                if i_val == p.n_step {
                    p.value = Some(v);
                }
            }
            WinKind::FirstValue => {
                let v = argv[0].value_dup();
                let p = ctx.aggregate_context::<NthValueCtx>();
                if p.value.is_none() {
                    p.value = Some(v);
                }
            }
            WinKind::Noop => {}
        }
    }

    fn inverse(&self, ctx: &mut FuncContext<'_>, _argv: &mut [Mem]) {
        match self.0 {
            WinKind::PercentRank | WinKind::CumeDist => {
                ctx.aggregate_context::<CallCount>().n_step += 1
            }
            WinKind::Ntile => ctx.aggregate_context::<NtileCtx>().i_row += 1,
            WinKind::LastValue => {
                let p = ctx.aggregate_context::<LastValueCtx>();
                p.n_val -= 1;
                if p.n_val == 0 {
                    p.val = None;
                }
            }
            _ => {}
        }
    }

    fn value(&self, ctx: &mut FuncContext<'_>) {
        match self.0 {
            WinKind::RowNumber => {
                let n = ctx.aggregate_context::<CountCtx>().n;
                ctx.result_int(n);
            }
            WinKind::DenseRank => {
                let p = ctx.aggregate_context::<CallCount>();
                if p.n_step != 0 {
                    p.n_value += 1;
                    p.n_step = 0;
                }
                let v = p.n_value;
                ctx.result_int(v);
            }
            WinKind::Rank => {
                let p = ctx.aggregate_context::<CallCount>();
                let v = p.n_value;
                p.n_value = 0;
                ctx.result_int(v);
            }
            WinKind::PercentRank => {
                let p = ctx.aggregate_context::<CallCount>();
                p.n_value = p.n_step;
                let r = if p.n_total > 1 {
                    p.n_value as f64 / (p.n_total - 1) as f64
                } else {
                    0.0
                };
                ctx.result_double(r);
            }
            WinKind::CumeDist => {
                if let Some(p) = ctx.existing_aggregate_context::<CallCount>() {
                    let r = p.n_step as f64 / p.n_total as f64;
                    ctx.result_double(r);
                }
            }
            WinKind::Ntile => {
                let p = ctx.aggregate_context::<NtileCtx>().clone();
                if p.n_param > 0 {
                    // (C keeps the size in an int.)
                    let n_size = i64::from((p.n_total / p.n_param) as i32);
                    if n_size == 0 {
                        ctx.result_int(p.i_row + 1);
                    } else {
                        let n_large = p.n_total - p.n_param * n_size;
                        let i_small = n_large * (n_size + 1);
                        if p.i_row < i_small {
                            ctx.result_int(1 + p.i_row / (n_size + 1));
                        } else {
                            ctx.result_int(1 + n_large + (p.i_row - i_small) / n_size);
                        }
                    }
                }
            }
            WinKind::LastValue => {
                let v = ctx
                    .existing_aggregate_context::<LastValueCtx>()
                    .and_then(|p| p.val.clone());
                if let Some(v) = v {
                    ctx.result_value(&v);
                }
            }
            WinKind::NthValue | WinKind::FirstValue | WinKind::Noop => {}
        }
    }

    fn finalize(&self, ctx: &mut FuncContext<'_>) {
        match self.0 {
            WinKind::NthValue => {
                if let Some(v) = ctx
                    .existing_aggregate_context::<NthValueCtx>()
                    .and_then(|p| p.value.take())
                {
                    ctx.result_value(&v);
                }
            }
            WinKind::FirstValue => {
                if let Some(v) = ctx.aggregate_context::<NthValueCtx>().value.take() {
                    ctx.result_value(&v);
                }
            }
            WinKind::LastValue => {
                if let Some(v) = ctx.aggregate_context::<LastValueCtx>().val.take() {
                    ctx.result_value(&v);
                }
            }
            _ => self.value(ctx),
        }
    }
}

// ---------------------------------------------------------------------
// Math functions (SQLITE_ENABLE_MATH_FUNCTIONS)
// ---------------------------------------------------------------------

/// `ceilingFunc`: `ceil()`, `ceiling()`, `floor()` and `trunc()`: an
/// integer stays as it is.
fn ceiling_func(f: fn(f64) -> f64) -> impl Fn(&mut FuncContext<'_>, &mut [Mem]) {
    move |ctx, argv| match argv[0].value_numeric_type() {
        INTEGER => {
            let v = argv[0].int_value();
            ctx.result_int(v);
        }
        FLOAT => {
            let v = argv[0].real_value();
            ctx.result_double(f(v));
        }
        _ => {}
    }
}

/// `logFunc`: `ln(X)` (`base` 0), `log(X)` and `log10(X)` (1), `log2(X)`
/// (2), and `log(B,X)`.
fn log_func(base: u8) -> impl Fn(&mut FuncContext<'_>, &mut [Mem]) {
    move |ctx, argv| {
        let t = argv[0].value_numeric_type();
        if t != INTEGER && t != FLOAT {
            return;
        }
        let mut x = argv[0].real_value();
        if x <= 0.0 {
            return;
        }
        let ans = if argv.len() == 2 {
            // (C tests the type of the first argument again here.)
            let b = x.ln();
            if b <= 0.0 {
                return;
            }
            x = argv[1].real_value();
            if x <= 0.0 {
                return;
            }
            x.ln() / b
        } else {
            match base {
                1 => x.log10(),
                2 => x.log2(),
                _ => x.ln(),
            }
        };
        ctx.result_double(ans);
    }
}

/// `math1Func`: a one-argument function of a number.
fn math1_func(f: fn(f64) -> f64) -> impl Fn(&mut FuncContext<'_>, &mut [Mem]) {
    move |ctx, argv| {
        let t = argv[0].value_numeric_type();
        if t != INTEGER && t != FLOAT {
            return;
        }
        let v = argv[0].real_value();
        ctx.result_double(f(v));
    }
}

/// `math2Func`: a two-argument function of numbers.
fn math2_func(f: fn(f64, f64) -> f64) -> impl Fn(&mut FuncContext<'_>, &mut [Mem]) {
    move |ctx, argv| {
        let t0 = argv[0].value_numeric_type();
        if t0 != INTEGER && t0 != FLOAT {
            return;
        }
        let t1 = argv[1].value_numeric_type();
        if t1 != INTEGER && t1 != FLOAT {
            return;
        }
        let (v0, v1) = (argv[0].real_value(), argv[1].real_value());
        ctx.result_double(f(v0, v1));
    }
}

/// `degToRad`
fn deg_to_rad(x: f64) -> f64 {
    x * (std::f64::consts::PI / 180.0)
}

/// `radToDeg`
fn rad_to_deg(x: f64) -> f64 {
    x * (180.0 / std::f64::consts::PI)
}

// ---------------------------------------------------------------------
// median(), percentile(), percentile_cont(), percentile_disc()
// (SQLITE_ENABLE_PERCENTILE)
// ---------------------------------------------------------------------

/// The settings of a percentile function (C's user data): bit 1 for a
/// fraction from 0 to 100 (`percentile`), bit 0 for the discrete result
/// (`percentile_disc`).
#[derive(Debug, Clone, Copy)]
struct PercentFunc(u8);

/// `Percentile`: every Y value so far.
#[derive(Debug, Clone, Default)]
struct PercentCtx {
    /// `a` was allocated (C's `p->a!=0`).
    allocated: bool,
    a: Vec<f64>,
    sorted: bool,
    keep_sorted: bool,
    pct_valid: bool,
    pct: f64,
}

/// `percentIsInfinity` (any exponent of all ones)
fn percent_is_infinity(r: f64) -> bool {
    (r.to_bits() >> 52) & 0x7ff == 0x7ff
}

/// `percentSameValue`
fn percent_same_value(a: f64, b: f64) -> bool {
    let d = a - b;
    (-0.001..=0.001).contains(&d)
}

/// `percentBinarySearch`
fn percent_binary_search(a: &[f64], y: f64, exact: bool) -> i64 {
    let (mut first, mut last) = (0i64, a.len() as i64 - 1);
    while last >= first {
        let mid = (first + last) / 2;
        let x = a[mid as usize];
        if x < y {
            first = mid + 1;
        } else if x > y {
            last = mid - 1;
        } else {
            return mid;
        }
    }
    if exact {
        -1
    } else {
        first
    }
}

/// `percentError`: `fmt` with the function's name for `%s`.
fn percent_error(ctx: &mut FuncContext<'_>, msg: &str) {
    let name = ctx.func().name.clone();
    ctx.result_error(msg.replace("%s", &name).as_bytes());
}

/// `percentSort` (the values are never NaN, so any correct sort gives
/// the same array).
fn percent_sort(a: &mut [f64]) {
    a.sort_by(|x, y| x.partial_cmp(y).unwrap_or(std::cmp::Ordering::Equal));
}

impl PercentFunc {
    /// `percentCompute`
    fn compute(&self, ctx: &mut FuncContext<'_>, is_final: bool) {
        let discrete = self.0 & 1 != 0;
        let p = ctx.aggregate_context::<PercentCtx>();
        if !p.allocated {
            return;
        }
        let mut out = None;
        if !p.a.is_empty() {
            let n = p.a.len();
            let ix = p.pct * (n - 1) as f64;
            let i1 = ix as usize;
            if !p.sorted {
                percent_sort(&mut p.a);
                p.sorted = true;
            }
            out = Some(if discrete {
                p.a[i1]
            } else {
                let i2 = if ix == i1 as f64 || i1 == n - 1 {
                    i1
                } else {
                    i1 + 1
                };
                let (v1, v2) = (p.a[i1], p.a[i2]);
                v1 + (v2 - v1) * (ix - i1 as f64)
            });
        }
        if is_final {
            *p = PercentCtx::default();
        } else {
            p.keep_sorted = true;
        }
        if let Some(v) = out {
            ctx.result_double(v);
        }
    }
}

impl AggregateFunction for PercentFunc {
    /// `percentStep`
    fn step(&self, ctx: &mut FuncContext<'_>, argv: &mut [Mem]) {
        let pct = if argv.len() == 1 {
            0.5
        } else {
            let mx = if self.0 & 2 != 0 { 100.0 } else { 1.0 };
            let t = argv[1].value_numeric_type();
            let r = argv[1].real_value() / mx;
            // (Not a range test: a NaN fraction passes, as in C.)
            #[allow(clippy::manual_range_contains)]
            let out_of_range = r < 0.0 || r > 1.0;
            if (t != INTEGER && t != FLOAT) || out_of_range {
                let msg = format!(
                    "the fraction argument to %s() is not between 0.0 and {}",
                    if self.0 & 2 != 0 { "100.0" } else { "1.0" }
                );
                percent_error(ctx, &msg);
                return;
            }
            r
        };
        let t = argv[0].value_type();
        let y = if t == INTEGER || t == FLOAT {
            argv[0].real_value()
        } else {
            0.0
        };
        let p = ctx.aggregate_context::<PercentCtx>();
        if !p.pct_valid {
            p.pct = pct;
            p.pct_valid = true;
        } else if !percent_same_value(p.pct, pct) {
            percent_error(
                ctx,
                "the fraction argument to %s() is not the same for all input rows",
            );
            return;
        }
        if t == NULL {
            return;
        }
        if t != INTEGER && t != FLOAT {
            percent_error(ctx, "input to %s() is not numeric");
            return;
        }
        if percent_is_infinity(y) {
            percent_error(ctx, "Inf input to %s()");
            return;
        }
        let p = ctx.aggregate_context::<PercentCtx>();
        p.allocated = true;
        if p.a.is_empty() {
            p.a.push(y);
            p.sorted = true;
        } else if !p.sorted || y >= p.a[p.a.len() - 1] {
            p.a.push(y);
        } else if p.keep_sorted {
            let i = percent_binary_search(&p.a, y, false) as usize;
            p.a.insert(i, y);
        } else {
            p.a.push(y);
            p.sorted = false;
        }
    }

    /// `percentFinal`
    fn finalize(&self, ctx: &mut FuncContext<'_>) {
        self.compute(ctx, true);
    }

    /// `percentValue`
    fn value(&self, ctx: &mut FuncContext<'_>) {
        self.compute(ctx, false);
    }

    /// `percentInverse`
    fn inverse(&self, ctx: &mut FuncContext<'_>, argv: &mut [Mem]) {
        let t = argv[0].value_type();
        if t == NULL || (t != INTEGER && t != FLOAT) {
            let _ = ctx.aggregate_context::<PercentCtx>();
            return;
        }
        let y = argv[0].real_value();
        let p = ctx.aggregate_context::<PercentCtx>();
        if percent_is_infinity(y) {
            return;
        }
        if !p.sorted {
            percent_sort(&mut p.a);
            p.sorted = true;
        }
        p.keep_sorted = true;
        let i = percent_binary_search(&p.a, y, true);
        if i >= 0 {
            p.a.remove(i as usize);
        }
    }
}

// ---------------------------------------------------------------------
// The table
// ---------------------------------------------------------------------

fn scalar(f: impl Fn(&mut FuncContext<'_>, &mut [Mem]) + Send + Sync + 'static) -> FuncImpl {
    FuncImpl::Scalar(Arc::new(f))
}

fn conn(
    f: fn(&mut crate::connection::Connection, &mut [Mem]) -> crate::vdbe::func::ConnFnResult,
) -> FuncImpl {
    FuncImpl::Connection(Arc::new(f))
}

fn aggregate(f: impl AggregateFunction + 'static) -> FuncImpl {
    FuncImpl::Aggregate(Arc::new(f))
}

/// The implementation of the built-in function `name` with `n_arg`
/// arguments (as `sqlite3RegisterBuiltinFunctions` lists it), or
/// `FuncImpl::None` for the ones coded in line and those not ported yet.
pub fn builtin_impl(name: &str, n_arg: i16) -> FuncImpl {
    match (name, n_arg) {
        ("ltrim", _) => scalar(trim_func(1)),
        ("rtrim", _) => scalar(trim_func(2)),
        ("trim", _) => scalar(trim_func(3)),
        ("min", -3) => scalar(minmax_func(false)),
        ("max", -3) => scalar(minmax_func(true)),
        ("min", 1) => aggregate(MinMaxFunc { max: false }),
        ("max", 1) => aggregate(MinMaxFunc { max: true }),
        ("typeof", _) => scalar(typeof_func),
        ("subtype", _) => scalar(subtype_func),
        ("length", _) => scalar(length_func),
        ("octet_length", _) => scalar(bytelength_func),
        ("instr", _) => scalar(instr_func),
        ("printf" | "format", _) => scalar(printf_func),
        ("unicode", _) => scalar(unicode_func),
        ("char", _) => scalar(char_func),
        ("abs", _) => scalar(abs_func),
        ("round", _) => scalar(round_func),
        ("upper", _) => scalar(case_func(true)),
        ("lower", _) => scalar(case_func(false)),
        ("hex", _) => scalar(hex_func),
        ("unhex", _) => scalar(unhex_func),
        ("concat", _) => scalar(concat_func),
        ("concat_ws", _) => scalar(concat_ws_func),
        ("random", _) => scalar(random_func),
        ("randomblob", _) => scalar(randomblob_func),
        ("nullif", _) => scalar(nullif_func),
        ("sqlite_version", _) => scalar(version_func),
        ("sqlite_source_id", _) => scalar(sourceid_func),
        ("sqlite_log", _) => scalar(errlog_func),
        ("sqlite_compileoption_used", _) => scalar(compileoption_used_func),
        ("sqlite_compileoption_get", _) => scalar(compileoption_get_func),
        ("unistr", _) => scalar(unistr_func),
        ("quote", _) => scalar(quote_func(false)),
        ("unistr_quote", _) => scalar(quote_func(true)),
        ("last_insert_rowid", _) => scalar(last_insert_rowid_func),
        ("changes", _) => scalar(changes_func),
        ("total_changes", _) => scalar(total_changes_func),
        ("replace", _) => scalar(replace_func),
        ("zeroblob", _) => scalar(zeroblob_func),
        ("substr" | "substring", _) => scalar(substr_func),
        ("sum", _) => aggregate(SumFunc(SumKind::Sum)),
        ("total", _) => aggregate(SumFunc(SumKind::Total)),
        ("avg", _) => aggregate(SumFunc(SumKind::Avg)),
        ("count", _) => aggregate(CountFunc),
        ("group_concat" | "string_agg", _) => aggregate(GroupConcatFunc),
        ("glob", _) => scalar(like_func_with(true, false)),
        ("like", _) => scalar(like_func_with(false, false)),
        ("sign", _) => scalar(sign_func),
        ("ceil" | "ceiling", _) => scalar(ceiling_func(f64::ceil)),
        ("floor", _) => scalar(ceiling_func(f64::floor)),
        ("trunc", _) => scalar(ceiling_func(f64::trunc)),
        ("ln", _) => scalar(log_func(0)),
        ("log", 1) | ("log10", _) => scalar(log_func(1)),
        ("log2", _) => scalar(log_func(2)),
        ("log", 2) => scalar(log_func(0)),
        ("exp", _) => scalar(math1_func(f64::exp)),
        ("pow" | "power", _) => scalar(math2_func(f64::powf)),
        ("mod", _) => scalar(math2_func(|a, b| a % b)),
        ("acos", _) => scalar(math1_func(f64::acos)),
        ("asin", _) => scalar(math1_func(f64::asin)),
        ("atan", _) => scalar(math1_func(f64::atan)),
        ("atan2", _) => scalar(math2_func(f64::atan2)),
        ("cos", _) => scalar(math1_func(f64::cos)),
        ("sin", _) => scalar(math1_func(f64::sin)),
        ("tan", _) => scalar(math1_func(f64::tan)),
        ("cosh", _) => scalar(math1_func(f64::cosh)),
        ("sinh", _) => scalar(math1_func(f64::sinh)),
        ("tanh", _) => scalar(math1_func(f64::tanh)),
        ("acosh", _) => scalar(math1_func(sqlite3_os_sys::math::acosh)),
        ("asinh", _) => scalar(math1_func(sqlite3_os_sys::math::asinh)),
        ("atanh", _) => scalar(math1_func(sqlite3_os_sys::math::atanh)),
        ("sqrt", _) => scalar(math1_func(f64::sqrt)),
        ("radians", _) => scalar(math1_func(deg_to_rad)),
        ("degrees", _) => scalar(math1_func(rad_to_deg)),
        ("pi", _) => scalar(|ctx: &mut FuncContext<'_>, _: &mut [Mem]| {
            ctx.result_double(std::f64::consts::PI);
        }),
        ("median", _) => aggregate(PercentFunc(0)),
        ("percentile", _) => aggregate(PercentFunc(2)),
        ("percentile_cont", _) => aggregate(PercentFunc(0)),
        ("percentile_disc", _) => aggregate(PercentFunc(1)),
        ("load_extension", _) => scalar(load_ext_func),
        ("julianday", _) => scalar(super::date::julianday_func),
        ("unixepoch", _) => scalar(super::date::unixepoch_func),
        ("date", _) => scalar(super::date::date_func),
        ("time", _) => scalar(super::date::time_func),
        ("datetime", _) => scalar(super::date::datetime_func),
        ("strftime", _) => scalar(super::date::strftime_func),
        ("timediff", _) => scalar(super::date::timediff_func),
        ("current_time", _) => scalar(super::date::ctime_func),
        ("current_date", _) => scalar(super::date::cdate_func),
        ("current_timestamp", _) => scalar(super::date::ctimestamp_func),
        ("row_number", _) => aggregate(WindowFunc(WinKind::RowNumber)),
        ("dense_rank", _) => aggregate(WindowFunc(WinKind::DenseRank)),
        ("rank", _) => aggregate(WindowFunc(WinKind::Rank)),
        ("percent_rank", _) => aggregate(WindowFunc(WinKind::PercentRank)),
        ("cume_dist", _) => aggregate(WindowFunc(WinKind::CumeDist)),
        ("ntile", _) => aggregate(WindowFunc(WinKind::Ntile)),
        ("last_value", _) => aggregate(WindowFunc(WinKind::LastValue)),
        ("nth_value", _) => aggregate(WindowFunc(WinKind::NthValue)),
        ("first_value", _) => aggregate(WindowFunc(WinKind::FirstValue)),
        ("lead" | "lag", _) => aggregate(WindowFunc(WinKind::Noop)),
        ("sqlite_drop_constraint", _) => conn(super::alter::drop_constraint_func),
        ("sqlite_add_constraint", _) => conn(super::alter::add_constraint_func),
        ("sqlite_find_constraint", _) => conn(super::alter::find_constraint_func),
        ("sqlite_fail", _) => conn(super::alter::fail_func),
        ("sqlite_rename_column", _) => conn(super::rename::rename_column_func),
        ("sqlite_rename_table", _) => conn(super::rename::rename_table_func),
        ("sqlite_rename_test", _) => conn(super::rename::rename_test_func),
        ("sqlite_rename_quotefix", _) => conn(super::rename::rename_quotefix_func),
        ("sqlite_drop_column", _) => conn(super::rename::drop_column_func),
        _ => super::json::json_impl(name).unwrap_or(FuncImpl::None),
    }
}
