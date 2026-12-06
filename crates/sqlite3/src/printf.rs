//! SQLite's own `printf` and the `sqlite3_str` string builder.
//!
//! Port of `printf.c`.  SQLite formats everything (error messages, SQL it
//! generates internally, `quote()`, the `printf()`/`format()` SQL functions,
//! `sqlite3_mprintf`) with this code rather than the C library, so the
//! output does not depend on the platform or the locale.  The output must
//! match byte for byte, including the extensions:
//!
//! | Conversion | Meaning |
//! |---|---|
//! | `%q` | string with `'` doubled |
//! | `%Q` | like `%q` inside `'...'`; a NULL argument gives `NULL` |
//! | `%w` | string with `"` doubled (for identifiers) |
//! | `%j`, `%J` | JSON string escaping, without / with the quotes |
//! | `%r` | ordinal: 1st, 2nd, 3rd, ... |
//! | `%z` | like `%s` (in C it also frees the string) |
//! | `%T`, `%S` | a token / a FROM-clause item (internal use only) |
//! | `!` flag | width and precision count characters, not bytes; for floats, 20 significant digits instead of 16 |
//! | `,` flag | thousands separators for `%d` and for floats |
//! | `#` with `%q`/`%Q` | escape control characters `unistr()`-style |
//!
//! C passes arguments as `va_list`.  Here they are a slice of [`Arg`].  The
//! C types still matter: without `l`/`ll`, `%d` reads an `int`, so an
//! [`Arg::Int`] is truncated to 32 bits, as C would see it.  The
//! `printf()` SQL function uses a different argument source
//! (`SQLITE_PRINTF_SQLFUNC`); see [`SqlArgs`].
//!
//! [`StrAccum`] keeps C's buffer accounting (`nAlloc`, `mxAlloc`) because
//! it decides where output is truncated and when `SQLITE_TOOBIG` happens.
//! Buffer growth is modelled on SQLite's default allocator, which rounds
//! sizes up to a multiple of 8.

use crate::utf::encode_utf8;
use crate::util::num::fp_decode;
use std::borrow::Cow;

/// `SQLITE_MAX_LENGTH`: the default limit on string and blob length.
pub const SQLITE_MAX_LENGTH: i64 = 1_000_000_000;
/// `SQLITE_PRINT_BUF_SIZE`: size of the on-stack buffer C starts with.
pub const SQLITE_PRINT_BUF_SIZE: i64 = 70;
/// `etBUFSIZE`
const ET_BUFSIZE: i64 = SQLITE_PRINT_BUF_SIZE;
/// `SQLITE_FP_PRECISION_LIMIT`
const FP_PRECISION_LIMIT: i64 = 100_000_000;

/// Why a [`StrAccum`] stopped accepting text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StrError {
    /// `SQLITE_NOMEM` (7).  Kept for API parity; Rust aborts instead.
    NoMem,
    /// `SQLITE_TOOBIG` (18): the text would exceed the limit.
    TooBig,
}

impl StrError {
    /// The C error code.
    pub fn code(self) -> i32 {
        match self {
            StrError::NoMem => 7,
            StrError::TooBig => 18,
        }
    }
}

/// One argument for [`StrAccum::appendf`], standing in for a C vararg.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Arg<'a> {
    /// Any integer.  `%d %i %u %x %X %o %r %c` and `*` widths read it.
    Int(i64),
    /// A `double` for `%f %e %E %g %G`.
    Double(f64),
    /// A string for `%s %z %q %Q %w %j %J`; `None` is a NULL pointer.
    Str(Option<&'a [u8]>),
    /// A pointer value for `%p`.
    Ptr(usize),
    /// Token text for `%T` and `%#T` (internal mode only).
    Token(&'a [u8]),
    /// A FROM-clause item for `%S` (internal mode only).
    SrcItem(SrcItemName<'a>),
}

impl<'a> From<&'a str> for Arg<'a> {
    fn from(s: &'a str) -> Self {
        Arg::Str(Some(s.as_bytes()))
    }
}
impl<'a> From<&'a [u8]> for Arg<'a> {
    fn from(s: &'a [u8]) -> Self {
        Arg::Str(Some(s))
    }
}
impl From<i64> for Arg<'_> {
    fn from(v: i64) -> Self {
        Arg::Int(v)
    }
}
impl From<i32> for Arg<'_> {
    fn from(v: i32) -> Self {
        Arg::Int(i64::from(v))
    }
}
impl From<u32> for Arg<'_> {
    fn from(v: u32) -> Self {
        Arg::Int(i64::from(v))
    }
}
impl From<f64> for Arg<'_> {
    fn from(v: f64) -> Self {
        Arg::Double(v)
    }
}

/// What `%S` shows for a FROM-clause item (`SrcItem`).  Until the parser is
/// ported this carries just the fields `%S` reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SrcItemName<'a> {
    /// `zAlias`
    pub alias: Option<&'a [u8]>,
    /// `zName`
    pub name: Option<&'a [u8]>,
    /// `u4.zDatabase`, shown as `db.name` when present.
    pub database: Option<&'a [u8]>,
    /// For a subquery with neither name nor alias, the text C builds from
    /// the `Select` (for example `(subquery-3)`).
    pub subquery: Option<&'a [u8]>,
}

/// Arguments of the `printf()`/`format()` SQL function
/// (`PrintfArguments`).  Each call takes the next argument, converted as
/// `sqlite3_value_int64`, `_double` or `_text` would.  When the arguments
/// run out, the defaults are 0, 0.0 and NULL.
pub trait SqlArgs {
    /// `getIntArg`
    fn next_int(&mut self) -> i64;
    /// `getDoubleArg`
    fn next_double(&mut self) -> f64;
    /// `getTextArg`
    fn next_text(&mut self) -> Option<Vec<u8>>;
}

/// The string builder (`StrAccum`, `sqlite3_str`).
#[derive(Debug, Clone)]
pub struct StrAccum {
    text: Vec<u8>,
    /// `nAlloc`: bytes C would have available, including the terminator.
    n_alloc: i64,
    /// `mxAlloc`: 0 for a fixed buffer, otherwise the growth limit.
    mx_alloc: i64,
    err: Option<StrError>,
    /// `SQLITE_PRINTF_INTERNAL`: allow `%T` and `%S`.
    internal: bool,
}

#[inline]
fn round8(n: i64) -> i64 {
    (n + 7) & !7
}

impl StrAccum {
    /// A builder that grows as needed up to `max_len` bytes
    /// (`sqlite3_str_new`; `sqlite3StrAccumInit(p, db, 0, 0, max_len)`).
    pub fn new(max_len: i64) -> Self {
        Self::with_initial(0, max_len)
    }

    /// A builder that starts with C's 70-byte stack buffer, as
    /// `sqlite3_mprintf` and `sqlite3MPrintf` do.
    pub fn for_mprintf(max_len: i64) -> Self {
        Self::with_initial(SQLITE_PRINT_BUF_SIZE, max_len)
    }

    fn with_initial(n_alloc: i64, mx_alloc: i64) -> Self {
        StrAccum {
            text: Vec::new(),
            n_alloc,
            mx_alloc,
            err: None,
            internal: false,
        }
    }

    /// A builder over a fixed buffer of `size` bytes, including the
    /// terminator, that never grows (`sqlite3_snprintf`).  Text that does
    /// not fit is cut off and the error becomes [`StrError::TooBig`].
    pub fn fixed(size: usize) -> Self {
        Self::with_initial(size as i64, 0)
    }

    /// Allow the internal conversions `%T` and `%S`
    /// (`SQLITE_PRINTF_INTERNAL`).
    pub fn set_internal(&mut self, on: bool) {
        self.internal = on;
    }

    /// `sqlite3_str_errcode`
    pub fn error(&self) -> Option<StrError> {
        self.err
    }

    /// `sqlite3_str_length`
    pub fn len(&self) -> usize {
        self.text.len()
    }

    /// True if no text has been collected.
    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// The text so far (`sqlite3_str_value`, but empty rather than NULL).
    pub fn as_bytes(&self) -> &[u8] {
        &self.text
    }

    /// `sqlite3_str_truncate`: shorten to at most `n` bytes.
    pub fn truncate(&mut self, n: usize) {
        if n < self.text.len() {
            self.text.truncate(n);
        }
    }

    /// `sqlite3_str_reset`: discard the text.
    pub fn reset(&mut self) {
        self.text.clear();
        self.n_alloc = 0;
    }

    /// `sqlite3StrAccumFinish` / `sqlite3_str_finish`: the result, or `None`
    /// where C returns NULL: a growable builder that overflowed, or one that
    /// never received any text, not even an empty append (it never
    /// allocated a buffer).  A fixed builder returns whatever fitted.
    pub fn finish(self) -> Option<Vec<u8>> {
        if self.mx_alloc > 0 && (self.err.is_some() || self.n_alloc == 0) {
            None
        } else {
            Some(self.text)
        }
    }

    /// `sqlite3StrAccumSetError`
    fn set_error(&mut self, e: StrError) {
        self.err = Some(e);
        if self.mx_alloc != 0 {
            self.reset();
        }
    }

    fn n_char(&self) -> i64 {
        self.text.len() as i64
    }

    /// `sqlite3StrAccumEnlarge`: make room for `n` more bytes; returns how
    /// many can be accepted.  Only called when `nChar + n >= nAlloc`.
    fn enlarge(&mut self, n: i64) -> i64 {
        if self.err.is_some() {
            return 0;
        }
        if self.mx_alloc == 0 {
            self.set_error(StrError::TooBig);
            return self.n_alloc - self.n_char() - 1;
        }
        let mut sz_new = self.n_char() + n + 1;
        if sz_new + self.n_char() <= self.mx_alloc {
            // Grow exponentially when the limit allows.
            sz_new += self.n_char();
        }
        if sz_new > self.mx_alloc {
            self.reset();
            self.set_error(StrError::TooBig);
            return 0;
        }
        self.n_alloc = round8(sz_new);
        n
    }

    /// `sqlite3StrAccumEnlargeIfNeeded`
    fn enlarge_if_needed(&mut self, n: i64) -> Option<StrError> {
        if n + self.n_char() >= self.n_alloc {
            self.enlarge(n);
        }
        self.err
    }

    /// `sqlite3_str_append`: append bytes.
    pub fn append(&mut self, z: &[u8]) {
        let mut n = z.len() as i64;
        if self.n_char() + n >= self.n_alloc {
            n = self.enlarge(n);
            if n <= 0 {
                return;
            }
        }
        self.text.extend_from_slice(&z[..n as usize]);
    }

    /// `sqlite3_str_appendall`: append up to the first NUL.
    pub fn append_all(&mut self, z: &[u8]) {
        let n = z.iter().position(|&b| b == 0).unwrap_or(z.len());
        self.append(&z[..n]);
    }

    /// `sqlite3_str_appendchar`: append `n` copies of `c`.
    pub fn append_char(&mut self, n: i64, c: u8) {
        let mut n = n;
        if self.n_char() + n >= self.n_alloc {
            n = self.enlarge(n);
            if n <= 0 {
                return;
            }
        }
        if n > 0 {
            self.text.resize(self.text.len() + n as usize, c);
        }
    }

    /// `printfTempBuf`: C allocates a scratch buffer of `n` bytes for some
    /// conversions and refuses ones larger than both the current buffer and
    /// the limit.  Returns false (with the error set) if refused.
    fn temp_buf_ok(&mut self, n: i64) -> bool {
        if self.err.is_some() {
            return false;
        }
        if n > self.n_alloc && n > self.mx_alloc {
            self.set_error(StrError::TooBig);
            return false;
        }
        true
    }

    /// `sqlite3_str_appendf`: format `args` according to `fmt` and append.
    pub fn appendf(&mut self, fmt: &[u8], args: &[Arg<'_>]) {
        let mut src = Source::Va { args, next: 0 };
        self.vappendf(fmt, &mut src);
    }

    /// `sqlite3_str_appendf` with `SQLITE_PRINTF_SQLFUNC`: the arguments
    /// come from the `printf()` SQL function.
    pub fn appendf_sql(&mut self, fmt: &[u8], args: &mut dyn SqlArgs) {
        let mut src = Source::Sql(args);
        self.vappendf(fmt, &mut src);
    }
}

/// `sqlite3_mprintf`: format into a new string, or `None` if the result
/// would be longer than [`SQLITE_MAX_LENGTH`].
pub fn mprintf(fmt: &[u8], args: &[Arg<'_>]) -> Option<Vec<u8>> {
    let mut acc = StrAccum::for_mprintf(SQLITE_MAX_LENGTH);
    acc.appendf(fmt, args);
    acc.finish()
}

/// `sqlite3MPrintf`: like [`mprintf`] with the internal conversions enabled
/// and a caller-supplied length limit (`db->aLimit[SQLITE_LIMIT_LENGTH]`).
pub fn mprintf_internal(max_len: i64, fmt: &[u8], args: &[Arg<'_>]) -> Option<Vec<u8>> {
    let mut acc = StrAccum::for_mprintf(max_len);
    acc.set_internal(true);
    acc.appendf(fmt, args);
    acc.finish()
}

/// `sqlite3_snprintf`: format into a buffer of `n` bytes (including the
/// terminator); the result is cut off to fit.
pub fn snprintf(n: usize, fmt: &[u8], args: &[Arg<'_>]) -> Vec<u8> {
    if n == 0 {
        return Vec::new();
    }
    let mut acc = StrAccum::fixed(n);
    acc.appendf(fmt, args);
    acc.text
}

/// `sqlite3_log`'s formatting (`renderLogMsg`): a fixed 700-byte buffer.
pub fn log_message(fmt: &[u8], args: &[Arg<'_>]) -> Vec<u8> {
    snprintf((SQLITE_PRINT_BUF_SIZE * 10) as usize, fmt, args)
}

// ---------------------------------------------------------------------------
// Argument sources
// ---------------------------------------------------------------------------

enum Source<'s, 'a> {
    Va { args: &'s [Arg<'a>], next: usize },
    Sql(&'s mut dyn SqlArgs),
}

impl<'a> Source<'_, 'a> {
    fn is_sql(&self) -> bool {
        matches!(self, Source::Sql(_))
    }

    fn next_va(&mut self) -> Option<Arg<'a>> {
        match self {
            Source::Va { args, next } => {
                let a = args.get(*next).copied();
                *next += 1;
                a
            }
            Source::Sql(_) => None,
        }
    }

    /// `va_arg(ap, int)` (or `getIntArg` cast to int): for `*` widths.
    fn int(&mut self) -> i64 {
        i64::from(self.i64() as i32)
    }

    /// A 64-bit integer, before any truncation for the C type.
    fn i64(&mut self) -> i64 {
        if let Source::Sql(s) = self {
            return s.next_int();
        }
        match self.next_va() {
            Some(Arg::Int(v)) => v,
            Some(Arg::Double(d)) => d as i64,
            Some(Arg::Ptr(p)) => p as i64,
            _ => 0,
        }
    }

    fn double(&mut self) -> f64 {
        if let Source::Sql(s) = self {
            return s.next_double();
        }
        match self.next_va() {
            Some(Arg::Double(d)) => d,
            Some(Arg::Int(v)) => v as f64,
            _ => 0.0,
        }
    }

    fn text(&mut self) -> Option<Cow<'a, [u8]>> {
        if let Source::Sql(s) = self {
            return s.next_text().map(Cow::Owned);
        }
        match self.next_va() {
            Some(Arg::Str(s)) => s.map(Cow::Borrowed),
            Some(Arg::Token(t)) => Some(Cow::Borrowed(t)),
            _ => None,
        }
    }
}

// ---------------------------------------------------------------------------
// The formatter
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Xtype {
    Radix,
    Float,
    Exp,
    Generic,
    Size,
    String,
    DynString,
    Percent,
    Charx,
    EscapeQ,
    EscapeQQ,
    Token,
    SrcItem,
    Pointer,
    EscapeW,
    Ordinal,
    Decimal,
    EscapeJ,
    EscapeJJ,
}

/// One row of `fmtinfo[]`.
#[derive(Clone, Copy)]
struct Info {
    base: u8,
    signed: bool,
    xtype: Xtype,
    charset: usize,
    prefix: usize,
}

const A_DIGITS: &[u8; 32] = b"0123456789ABCDEF0123456789abcdef";
const A_HEX: &[u8; 16] = b"0123456789abcdef";
const A_PREFIX: &[u8; 6] = b"-x0\0X0";

fn fmtinfo(c: u8) -> Option<Info> {
    use Xtype::*;
    let i = |base, signed, xtype, charset, prefix| {
        Some(Info {
            base,
            signed,
            xtype,
            charset,
            prefix,
        })
    };
    match c {
        b'd' => i(10, true, Decimal, 0, 0),
        b'e' => i(0, true, Exp, 30, 0),
        b'f' => i(0, true, Float, 0, 0),
        b'g' => i(0, true, Generic, 30, 0),
        b'j' => i(0, false, EscapeJ, 0, 0),
        b'i' => i(10, true, Decimal, 0, 0),
        b'Q' => i(0, false, EscapeQQ, 0, 0),
        b'p' => i(16, false, Pointer, 0, 1),
        b'S' => i(0, false, SrcItem, 0, 0),
        b'T' => i(0, false, Token, 0, 0),
        b'n' => i(0, false, Size, 0, 0),
        b'o' => i(8, false, Radix, 0, 2),
        b'%' => i(0, false, Percent, 0, 0),
        b'q' => i(0, false, EscapeQ, 0, 0),
        b'r' => i(10, true, Ordinal, 0, 0),
        b's' => i(0, false, String, 0, 0),
        b'X' => i(16, false, Radix, 0, 4),
        b'u' => i(10, false, Decimal, 0, 0),
        b'w' => i(0, false, EscapeW, 0, 0),
        b'E' => i(0, true, Exp, 14, 0),
        b'x' => i(16, false, Radix, 16, 1),
        b'G' => i(0, true, Generic, 14, 0),
        b'z' => i(0, false, DynString, 0, 0),
        b'J' => i(0, false, EscapeJJ, 0, 0),
        b'c' => i(0, false, Charx, 0, 0),
        _ => None,
    }
}

#[inline]
fn at(z: &[u8], i: usize) -> u8 {
    z.get(i).copied().unwrap_or(0)
}

/// Bytes of `z` up to its first NUL (a C string view).
fn cstr(z: &[u8]) -> &[u8] {
    let n = z.iter().position(|&b| b == 0).unwrap_or(z.len());
    &z[..n]
}

impl StrAccum {
    /// `sqlite3_str_vappendf`
    #[allow(clippy::cognitive_complexity)]
    fn vappendf(&mut self, fmt: &[u8], src: &mut Source<'_, '_>) {
        let sql_args = src.is_sql();
        let mut f = 0usize; // index into fmt
        while at(fmt, f) != 0 {
            if fmt[f] != b'%' {
                let start = f;
                while at(fmt, f) != 0 && fmt[f] != b'%' {
                    f += 1;
                }
                self.append(&fmt[start..f]);
                if at(fmt, f) == 0 {
                    break;
                }
            }
            // fmt[f] is '%'
            f += 1;
            let mut c = at(fmt, f);
            if c == 0 {
                self.append(b"%");
                break;
            }

            // Flags, width, precision, length.
            let mut flag_leftjustify = false;
            let mut flag_prefix: u8 = 0;
            let mut c_thousand: u8 = 0;
            let mut flag_alternateform = false;
            let mut flag_altform2 = false;
            let mut flag_zeropad = false;
            let mut flag_long: u8 = 0;
            let mut width: i64 = 0;
            let mut precision: i64 = -1;
            loop {
                let mut done = false;
                match c {
                    b'-' => flag_leftjustify = true,
                    b'+' => flag_prefix = b'+',
                    b' ' => flag_prefix = b' ',
                    b'#' => flag_alternateform = true,
                    b'!' => flag_altform2 = true,
                    b'0' => flag_zeropad = true,
                    b',' => c_thousand = b',',
                    b'l' => {
                        flag_long = 1;
                        f += 1;
                        c = at(fmt, f);
                        if c == b'l' {
                            f += 1;
                            c = at(fmt, f);
                            flag_long = 2;
                        }
                        done = true;
                    }
                    b'1'..=b'9' => {
                        let mut wx: u32 = u32::from(c - b'0');
                        loop {
                            f += 1;
                            c = at(fmt, f);
                            if !c.is_ascii_digit() {
                                break;
                            }
                            wx = wx.wrapping_mul(10).wrapping_add(u32::from(c - b'0'));
                        }
                        width = i64::from(wx & 0x7fff_ffff);
                        if c != b'.' && c != b'l' {
                            done = true;
                        } else {
                            f -= 1;
                        }
                    }
                    b'*' => {
                        width = src.int();
                        if width < 0 {
                            flag_leftjustify = true;
                            width = if width >= -2_147_483_647 { -width } else { 0 };
                        }
                        c = at(fmt, f + 1);
                        if c != b'.' && c != b'l' {
                            f += 1;
                            c = at(fmt, f);
                            done = true;
                        }
                    }
                    b'.' => {
                        f += 1;
                        c = at(fmt, f);
                        if c == b'*' {
                            precision = src.int();
                            if precision < 0 {
                                precision = if precision >= -2_147_483_647 {
                                    -precision
                                } else {
                                    -1
                                };
                            }
                            f += 1;
                            c = at(fmt, f);
                        } else {
                            let mut px: u32 = 0;
                            while c.is_ascii_digit() {
                                px = px.wrapping_mul(10).wrapping_add(u32::from(c - b'0'));
                                f += 1;
                                c = at(fmt, f);
                            }
                            precision = i64::from(px & 0x7fff_ffff);
                        }
                        if c == b'l' {
                            f -= 1;
                        } else {
                            done = true;
                        }
                    }
                    _ => done = true,
                }
                if done {
                    break;
                }
                f += 1;
                c = at(fmt, f);
                if c == 0 {
                    break;
                }
            }

            // An unknown conversion ends all formatting.
            let Some(info) = fmtinfo(c) else { return };
            let xtype = info.xtype;
            f += 1; // past the conversion character

            // The rendered field, before width padding.
            let mut buf: Vec<u8> = Vec::new();
            match xtype {
                Xtype::Pointer | Xtype::Ordinal | Xtype::Radix | Xtype::Decimal => {
                    if xtype == Xtype::Pointer {
                        flag_long = 2;
                    }
                    if xtype != Xtype::Decimal {
                        c_thousand = 0;
                    }
                    let prefix: u8;
                    let mut longvalue: u64;
                    if info.signed {
                        let raw = src.i64();
                        let v = if sql_args || flag_long != 0 {
                            raw
                        } else {
                            i64::from(raw as i32)
                        };
                        if v < 0 {
                            longvalue = v.unsigned_abs();
                            prefix = b'-';
                        } else {
                            longvalue = v as u64;
                            prefix = flag_prefix;
                        }
                    } else {
                        let raw = src.i64() as u64;
                        longvalue = if sql_args || flag_long != 0 {
                            raw
                        } else {
                            u64::from(raw as u32)
                        };
                        prefix = 0;
                    }
                    if longvalue == 0 {
                        flag_alternateform = false;
                    }
                    if flag_zeropad && precision < width - i64::from(prefix != 0) {
                        precision = width - i64::from(prefix != 0);
                    }
                    if precision >= ET_BUFSIZE - 10 - ET_BUFSIZE / 3 {
                        let mut n = precision as u64 + 10;
                        if c_thousand != 0 {
                            n += precision as u64 / 3;
                        }
                        if !self.temp_buf_ok(n as i64) {
                            return;
                        }
                    }
                    // Digits are produced least significant first, then
                    // reversed.
                    let mut rev: Vec<u8> = Vec::new();
                    if xtype == Xtype::Ordinal {
                        const ORD: &[u8; 8] = b"thstndrd";
                        let mut x = (longvalue % 10) as usize;
                        if x >= 4 || (longvalue / 10) % 10 == 1 {
                            x = 0;
                        }
                        rev.push(ORD[x * 2 + 1]);
                        rev.push(ORD[x * 2]);
                    }
                    let base = u64::from(info.base);
                    loop {
                        rev.push(A_DIGITS[info.charset + (longvalue % base) as usize]);
                        longvalue /= base;
                        if longvalue == 0 {
                            break;
                        }
                    }
                    let mut length = rev.len() as i64;
                    if precision > length {
                        rev.resize(precision as usize, b'0');
                        length = precision;
                    }
                    let mut digits: Vec<u8> = rev.into_iter().rev().collect();
                    if c_thousand != 0 {
                        let ix = ((length - 1) % 3 + 1) as usize;
                        let mut out = Vec::with_capacity(digits.len() * 4 / 3 + 1);
                        out.extend_from_slice(&digits[..ix]);
                        for chunk in digits[ix..].chunks(3) {
                            out.push(c_thousand);
                            out.extend_from_slice(chunk);
                        }
                        digits = out;
                    }
                    // C builds the field backwards: digits, then the sign,
                    // then the "0x"/"0" prefix in front of everything.
                    if flag_alternateform && info.prefix != 0 {
                        let pre = cstr(&A_PREFIX[info.prefix..]);
                        buf.extend(pre.iter().rev());
                    }
                    if prefix != 0 {
                        buf.push(prefix);
                    }
                    buf.extend_from_slice(&digits);
                }
                Xtype::Float | Xtype::Exp | Xtype::Generic => {
                    let realvalue = src.double();
                    match self.render_float(
                        realvalue,
                        xtype,
                        &info,
                        precision,
                        width,
                        flag_prefix,
                        flag_alternateform,
                        flag_altform2,
                        flag_zeropad,
                        flag_leftjustify,
                        c_thousand,
                    ) {
                        FloatOut::Done => continue,
                        FloatOut::Abort => return,
                        FloatOut::Special(b) => {
                            buf = b;
                        }
                    }
                }
                Xtype::Size => {
                    // %n stores a count through a pointer argument; there is
                    // nothing to store into here, but the argument is used up.
                    if !sql_args {
                        src.next_va();
                    }
                    continue;
                }
                Xtype::Percent => buf.push(b'%'),
                Xtype::Charx => {
                    if sql_args {
                        let t = src.text();
                        match t.as_deref() {
                            Some(z) => {
                                let c0 = at(z, 0);
                                buf.push(c0);
                                if c0 & 0xc0 == 0xc0 {
                                    let mut k = 1;
                                    while buf.len() < 4 && at(z, k) & 0xc0 == 0x80 {
                                        buf.push(z[k]);
                                        k += 1;
                                    }
                                }
                            }
                            None => buf.push(0),
                        }
                    } else {
                        let ch = src.i64() as u32;
                        let (b, n) = encode_utf8(ch);
                        buf.extend_from_slice(&b[..n]);
                    }
                    let length = buf.len() as i64;
                    if precision > 1 {
                        let mut n_prior: i64 = 1;
                        width -= precision - 1;
                        if width > 1 && !flag_leftjustify {
                            self.append_char(width - 1, b' ');
                            width = 0;
                        }
                        self.append(&buf);
                        precision -= 1;
                        while precision > 1 {
                            if n_prior > precision - 1 {
                                n_prior = precision - 1;
                            }
                            let n_copy = length * n_prior;
                            if self.enlarge_if_needed(n_copy).is_some() {
                                break;
                            }
                            let start = self.text.len() - n_copy as usize;
                            let copy = self.text[start..].to_vec();
                            self.append(&copy);
                            precision -= n_prior;
                            n_prior *= 2;
                        }
                    }
                    flag_altform2 = true;
                    adjust_width_for_utf8(&buf, flag_altform2, &mut width);
                }
                Xtype::String | Xtype::DynString => {
                    let t = src.text();
                    let z: &[u8] = t.as_deref().map(cstr).unwrap_or(b"");
                    let length = if precision >= 0 {
                        if flag_altform2 {
                            let mut i = 0;
                            let mut p = precision;
                            while p > 0 && at(z, i) != 0 {
                                p -= 1;
                                i = crate::utf::skip_utf8(z, i);
                            }
                            i.min(z.len())
                        } else {
                            (precision as usize).min(z.len())
                        }
                    } else {
                        z.len()
                    };
                    buf.extend_from_slice(&z[..length]);
                    adjust_width_for_utf8(&buf, flag_altform2, &mut width);
                }
                Xtype::EscapeJ | Xtype::EscapeJJ => {
                    let t = src.text();
                    self.escape_json(
                        t.as_deref(),
                        xtype == Xtype::EscapeJJ,
                        precision,
                        width,
                        flag_altform2,
                        flag_leftjustify,
                    );
                    continue;
                }
                Xtype::EscapeQ | Xtype::EscapeQQ | Xtype::EscapeW => {
                    let t = src.text();
                    match self.escape_sql(
                        t.as_deref(),
                        xtype,
                        precision,
                        flag_alternateform,
                        flag_altform2,
                    ) {
                        Some(b) => buf = b,
                        None => return,
                    }
                    adjust_width_for_utf8(&buf, flag_altform2, &mut width);
                }
                Xtype::Token => {
                    if !self.internal {
                        return;
                    }
                    if let Some(Arg::Token(t)) | Some(Arg::Str(Some(t))) = src.next_va() {
                        self.append(t);
                    }
                    continue;
                }
                Xtype::SrcItem => {
                    if !self.internal {
                        return;
                    }
                    if let Some(Arg::SrcItem(item)) = src.next_va() {
                        if let (Some(alias), false) = (item.alias, flag_altform2) {
                            self.append_all(alias);
                        } else if let Some(name) = item.name {
                            if let Some(db) = item.database {
                                self.append_all(db);
                                self.append(b".");
                            }
                            self.append_all(name);
                        } else if let Some(alias) = item.alias {
                            self.append_all(alias);
                        } else if let Some(sq) = item.subquery {
                            self.append_all(sq);
                        }
                    }
                    continue;
                }
            }
            // Output with padding.
            let length = buf.len() as i64;
            width -= length;
            if width > 0 {
                if !flag_leftjustify {
                    self.append_char(width, b' ');
                }
                self.append(&buf);
                if flag_leftjustify {
                    self.append_char(width, b' ');
                }
            } else {
                self.append(&buf);
            }
        }
    }

    /// The `etFLOAT`/`etEXP`/`etGENERIC` case.
    #[allow(clippy::too_many_arguments)]
    fn render_float(
        &mut self,
        realvalue: f64,
        xtype_in: Xtype,
        info: &Info,
        precision_in: i64,
        width: i64,
        flag_prefix: u8,
        flag_alternateform: bool,
        flag_altform2: bool,
        flag_zeropad: bool,
        flag_leftjustify: bool,
        c_thousand: u8,
    ) -> FloatOut {
        let mut xtype = xtype_in;
        let mut precision = if precision_in < 0 { 6 } else { precision_in };
        if precision > FP_PRECISION_LIMIT {
            precision = FP_PRECISION_LIMIT;
        }
        let i_round: i64 = match xtype {
            Xtype::Float => -precision,
            Xtype::Generic => {
                if precision == 0 {
                    precision = 1;
                }
                precision
            }
            _ => precision + 1,
        };
        let mut s = fp_decode(
            realvalue,
            i_round as i32,
            if flag_altform2 { 20 } else { 16 },
        );
        if s.is_special != 0 {
            if s.is_special == 2 {
                return FloatOut::Special(if flag_zeropad {
                    b"null".to_vec()
                } else {
                    b"NaN".to_vec()
                });
            } else if flag_zeropad {
                s.digits = b"9".to_vec();
                s.i_dp = 1000;
            } else {
                let mut b = b"-Inf".to_vec();
                if s.sign == b'-' {
                    // keep
                } else if flag_prefix != 0 {
                    b[0] = flag_prefix;
                } else {
                    b.remove(0);
                }
                return FloatOut::Special(b);
            }
        }
        let prefix: u8 = if s.sign == b'-' {
            if flag_alternateform
                && flag_prefix == 0
                && xtype == Xtype::Float
                && i64::from(s.i_dp) <= i_round
            {
                0
            } else {
                b'-'
            }
        } else {
            flag_prefix
        };
        let exp = i64::from(s.i_dp) - 1;
        let flag_rtz;
        if xtype == Xtype::Generic {
            precision -= 1;
            flag_rtz = !flag_alternateform;
            if exp < -4 || exp > precision {
                xtype = Xtype::Exp;
            } else {
                precision -= exp;
                xtype = Xtype::Float;
            }
        } else {
            flag_rtz = flag_altform2;
        }
        let mut e2: i64 = if xtype == Xtype::Exp {
            0
        } else {
            i64::from(s.i_dp) - 1
        };

        let mut sz_needed = e2.max(0) + precision + width + 10;
        if c_thousand != 0 && e2 > 0 {
            sz_needed += (e2 + 2) / 3;
        }
        let mut direct = true; // rendered straight into the accumulator in C
        if sz_needed + self.n_char() >= self.n_alloc {
            if self.mx_alloc == 0 && self.err.is_none() {
                direct = false; // temporary buffer, appended (and cut) below
            } else if self.enlarge(sz_needed) < sz_needed {
                return FloatOut::Done; // nothing is output
            }
        }

        let z = &s.digits;
        let n = z.len() as i64;
        let mut out: Vec<u8> = Vec::new();
        let flag_dp = precision > 0 || flag_alternateform || flag_altform2;
        if prefix != 0 {
            out.push(prefix);
        }
        let mut j: i64 = 0;
        if e2 < 0 {
            out.push(b'0');
        } else if c_thousand != 0 {
            while e2 >= 0 {
                out.push(if j < n {
                    j += 1;
                    z[j as usize - 1]
                } else {
                    b'0'
                });
                if e2 % 3 == 0 && e2 > 1 {
                    out.push(b',');
                }
                e2 -= 1;
            }
        } else {
            j = (e2 + 1).min(n);
            out.extend_from_slice(&z[..j as usize]);
            e2 -= j;
            if e2 >= 0 {
                out.resize(out.len() + (e2 + 1) as usize, b'0');
                e2 = -1;
            }
        }
        if flag_dp {
            out.push(b'.');
        }
        if e2 < -1 && precision > 0 {
            let nn = (-1 - e2).min(precision);
            out.resize(out.len() + nn as usize, b'0');
            precision -= nn;
        }
        if precision > 0 {
            let nn = (n - j).min(precision);
            if nn > 0 {
                out.extend_from_slice(&z[j as usize..(j + nn) as usize]);
                precision -= nn;
            }
            if precision > 0 && !flag_rtz {
                out.resize(out.len() + precision as usize, b'0');
            }
        }
        if flag_rtz && flag_dp {
            while out.last() == Some(&b'0') {
                out.pop();
            }
            if out.last() == Some(&b'.') {
                if flag_altform2 {
                    out.push(b'0');
                } else {
                    out.pop();
                }
            }
        }
        if xtype == Xtype::Exp {
            let mut exp = i64::from(s.i_dp) - 1;
            out.push(A_DIGITS[info.charset]);
            if exp < 0 {
                out.push(b'-');
                exp = -exp;
            } else {
                out.push(b'+');
            }
            if exp >= 100 {
                out.push((exp / 100) as u8 + b'0');
                exp %= 100;
            }
            out.push((exp / 10) as u8 + b'0');
            out.push((exp % 10) as u8 + b'0');
        }
        let length = out.len() as i64;
        let padded = length < width;
        let n_pad = if padded { (width - length) as usize } else { 0 };
        if direct {
            pad_field(
                &mut out,
                n_pad,
                prefix != 0,
                flag_leftjustify,
                flag_zeropad,
                usize::MAX,
            );
            self.text.extend_from_slice(&out);
        } else {
            // A fixed buffer that is too small: C renders the whole padded
            // field in scratch memory and appends it, cut to fit.  Only the
            // part that can fit is built here, so a huge width does not
            // allocate gigabytes.
            let room = (self.n_alloc - self.n_char() - 1).max(0) as usize;
            let total = out.len() + n_pad;
            pad_field(
                &mut out,
                n_pad,
                prefix != 0,
                flag_leftjustify,
                flag_zeropad,
                room + 1,
            );
            // FIXED UPSTREAM BUG (SQLite 3.54.1, printf.c): in this path C
            // writes the scratch buffer's NUL terminator at the *unpadded*
            // end, leaving a NUL byte inside the padded field.  The port
            // gives the intended output; see upstream/README.md.
            if self.n_char() + total as i64 >= self.n_alloc {
                self.set_error(StrError::TooBig);
                out.truncate(room);
            }
            self.text.extend_from_slice(&out);
        }
        FloatOut::Done
    }

    /// The `%q`, `%Q` and `%w` cases.  Returns `None` if formatting must
    /// stop (the scratch buffer was refused).
    fn escape_sql(
        &mut self,
        arg: Option<&[u8]>,
        xtype: Xtype,
        precision: i64,
        flag_alternateform: bool,
        flag_altform2: bool,
    ) -> Option<Vec<u8>> {
        let mut flag_alternateform = flag_alternateform;
        let mut need_quote = 0;
        let escarg: &[u8] = match arg {
            None => {
                if xtype == Xtype::EscapeQQ {
                    b"NULL"
                } else {
                    b"(NULL)"
                }
            }
            Some(a) => {
                if xtype == Xtype::EscapeQQ {
                    need_quote = 1;
                }
                cstr(a)
            }
        };
        let q = if xtype == Xtype::EscapeW {
            flag_alternateform = false;
            b'"'
        } else {
            b'\''
        };
        // Bytes (or characters, with '!') of input to use.
        let mut k = precision;
        let mut i = 0usize;
        let mut n: i64 = 0;
        while k != 0 && at(escarg, i) != 0 {
            let ch = escarg[i];
            if ch == q {
                n += 1;
            }
            if flag_altform2 && ch & 0xc0 == 0xc0 {
                while at(escarg, i + 1) & 0xc0 == 0x80 {
                    i += 1;
                }
            }
            i += 1;
            k -= 1;
        }
        let used = &escarg[..i.min(escarg.len())];
        if flag_alternateform {
            let n_back = used.iter().filter(|&&c| c == b'\\').count() as i64;
            let n_ctrl = used.iter().filter(|&&c| c != b'\\' && c <= 0x1f).count() as i64;
            if n_ctrl > 0 || xtype == Xtype::EscapeQ {
                n += n_back + 5 * n_ctrl;
                if xtype == Xtype::EscapeQQ {
                    n += 10;
                    need_quote = 2;
                }
            } else {
                flag_alternateform = false;
            }
        }
        n += i as i64 + 3;
        if n > ET_BUFSIZE && !self.temp_buf_ok(n) {
            return None;
        }
        let mut out = Vec::with_capacity(n as usize);
        if need_quote == 2 {
            out.extend_from_slice(b"unistr('");
        } else if need_quote == 1 {
            out.push(b'\'');
        }
        if flag_alternateform {
            for &ch in used {
                if ch == q {
                    out.extend_from_slice(&[ch, ch]);
                } else if ch == b'\\' {
                    out.extend_from_slice(b"\\\\");
                } else if ch <= 0x1f {
                    out.extend_from_slice(b"\\u00");
                    out.push(if ch >= 0x10 { b'1' } else { b'0' });
                    out.push(A_HEX[usize::from(ch & 0xf)]);
                } else {
                    out.push(ch);
                }
            }
        } else {
            for &ch in used {
                out.push(ch);
                if ch == q {
                    out.push(ch);
                }
            }
        }
        if need_quote != 0 {
            out.push(b'\'');
            if need_quote == 2 {
                out.push(b')');
            }
        }
        Some(out)
    }

    /// The `%j` and `%J` cases, which write straight into the accumulator.
    fn escape_json(
        &mut self,
        arg: Option<&[u8]>,
        quotes: bool,
        precision: i64,
        width: i64,
        flag_altform2: bool,
        flag_leftjustify: bool,
    ) {
        let i_start = self.text.len();
        match arg {
            None => {
                if quotes {
                    self.append(b"null");
                }
            }
            Some(e) => {
                if quotes {
                    self.append(b"\"");
                }
                let mut px = precision;
                if px < 0 {
                    px = 0x7fff_ffff;
                } else if flag_altform2 {
                    // Convert precision from characters to bytes.
                    let mut i: i64 = 0;
                    while i < px && at(e, i as usize) != 0 {
                        if at(e, i as usize) & 0xc0 == 0x80 {
                            px += 1;
                        }
                        i += 1;
                    }
                    if i == px {
                        while at(e, px as usize) & 0xc0 == 0x80 {
                            px += 1;
                        }
                    }
                }
                let mut i: i64 = 0;
                let mut j: i64 = 0;
                while i < px {
                    let ch = at(e, i as usize);
                    if ch <= 0x1f || ch == b'"' || ch == b'\\' {
                        if j < i {
                            self.append(&e[j as usize..i as usize]);
                        }
                        j = i + 1;
                        if ch == 0 {
                            break;
                        }
                        self.append_char(1, b'\\');
                        if ch > 0x1f {
                            self.append_char(1, ch);
                        } else if (1u32 << ch) & 0x3700 != 0 {
                            self.append_char(1, b"btn?fr"[usize::from(ch - 8)]);
                        } else {
                            self.append(b"u00");
                            self.append_char(1, A_HEX[usize::from(ch >> 4)]);
                            self.append_char(1, A_HEX[usize::from(ch & 0xf)]);
                        }
                    }
                    i += 1;
                }
                if j < i {
                    let end = (i as usize).min(e.len());
                    if (j as usize) < end {
                        self.append(&e[j as usize..end]);
                    }
                }
                if quotes {
                    self.append(b"\"");
                }
            }
        }
        if width > 0 && self.err.is_none() {
            let n = self.text.len() as i64 - i_start as i64;
            let mut len = n;
            if flag_altform2 && n > 0 {
                len -= self.text[i_start..]
                    .iter()
                    .filter(|&&b| b & 0xc0 == 0x80)
                    .count() as i64;
            }
            if width > len {
                let sp = width - len;
                self.append_char(sp, b' ');
                if !flag_leftjustify && n > 0 && self.err.is_none() {
                    // Move the padding in front of the text.
                    let end = self.text.len();
                    self.text[i_start..end].rotate_right(sp as usize);
                }
            }
        }
    }
}

enum FloatOut {
    /// Output (if any) has been appended.
    Done,
    /// Formatting must stop.
    #[allow(dead_code)]
    Abort,
    /// Short special text (`NaN`, `Inf`) to pad and append as usual.
    Special(Vec<u8>),
}

/// Pad a rendered float to its field width, as the end of the float case
/// in `sqlite3_str_vappendf` does, keeping at most `limit` bytes.
fn pad_field(
    out: &mut Vec<u8>,
    n_pad: usize,
    has_sign: bool,
    left: bool,
    zero: bool,
    limit: usize,
) {
    if n_pad == 0 {
        out.truncate(limit);
        return;
    }
    let body = std::mem::take(out);
    let adj = usize::from(has_sign);
    let it: Box<dyn Iterator<Item = u8>> = if left {
        Box::new(body.into_iter().chain(std::iter::repeat(b' ').take(n_pad)))
    } else if !zero {
        Box::new(std::iter::repeat(b' ').take(n_pad).chain(body))
    } else {
        let (sign, digits) = body.split_at(adj.min(body.len()));
        let (sign, digits) = (sign.to_vec(), digits.to_vec());
        Box::new(
            sign.into_iter()
                .chain(std::iter::repeat(b'0').take(n_pad))
                .chain(digits),
        )
    };
    *out = it.take(limit).collect();
}

/// `adjust_width_for_utf8`: with the `!` flag, widths count characters, so
/// add one to the width for every UTF-8 continuation byte.
fn adjust_width_for_utf8(buf: &[u8], altform2: bool, width: &mut i64) {
    if altform2 && *width > 0 {
        *width += buf.iter().filter(|&&b| b & 0xc0 == 0x80).count() as i64;
    }
}

/// `sqlite3_mprintf`-style formatting with arguments written inline:
/// `sqlite_format!("%s has %d rows", name, n)` returns `Option<Vec<u8>>`.
#[macro_export]
macro_rules! sqlite_format {
    ($fmt:expr $(, $arg:expr)* $(,)?) => {
        $crate::printf::mprintf(
            ::core::convert::AsRef::<[u8]>::as_ref($fmt),
            &[$($crate::printf::Arg::from($arg)),*],
        )
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(fmt: &str, args: &[Arg<'_>]) -> String {
        String::from_utf8(mprintf(fmt.as_bytes(), args).unwrap()).unwrap()
    }

    #[test]
    fn integers() {
        assert_eq!(
            p(
                "%d|%5d|%-5d|%05d|%+d",
                &[1.into(), 42.into(), 42.into(), (-42).into(), 7.into()]
            ),
            "1|   42|42   |-0042|+7"
        );
        assert_eq!(
            p(
                "%x %X %#x %o %#o",
                &[255.into(), 255.into(), 255.into(), 8.into(), 8.into()]
            ),
            "ff FF 0xff 10 010"
        );
        assert_eq!(
            p("%,d %,d", &[1234567.into(), (-1000).into()]),
            "1,234,567 -1,000"
        );
        assert_eq!(
            p(
                "%r %r %r %r %r %r",
                &[
                    1.into(),
                    2.into(),
                    3.into(),
                    4.into(),
                    11.into(),
                    112.into()
                ]
            ),
            "1st 2nd 3rd 4th 11th 112th"
        );
        // Without 'l', %d reads a C int.
        assert_eq!(
            p("%d %lld", &[Arg::Int(1 << 32 | 5), Arg::Int(1 << 32 | 5)]),
            "5 4294967301"
        );
        assert_eq!(p("%u", &[Arg::Int(-1)]), "4294967295");
        assert_eq!(p("%lld", &[Arg::Int(i64::MIN)]), "-9223372036854775808");
    }

    #[test]
    fn floats() {
        assert_eq!(
            p(
                "%f %.2f %e %g",
                &[1.5.into(), 2.71917.into(), 12345.678.into(), 0.0001.into()]
            ),
            "1.500000 2.72 1.234568e+04 0.0001"
        );
        assert_eq!(
            p("%g %g %g", &[1e20.into(), 100000.0.into(), 1e-5.into()]),
            "1e+20 100000 1e-05"
        );
        assert_eq!(p("%!.17g", &[49.47.into()]), "49.47");
        assert_eq!(p("%!.15g", &[1.0.into()]), "1.0");
        assert_eq!(
            p(
                "%f %f %05f",
                &[
                    f64::INFINITY.into(),
                    f64::NEG_INFINITY.into(),
                    f64::NAN.into()
                ]
            ),
            "Inf -Inf  null"
        );
        assert_eq!(p("%,.2f", &[1234567.891.into()]), "1,234,567.89");
        assert_eq!(p("%#.0f", &[Arg::Double(-0.2)]), "0.");
    }

    #[test]
    fn strings_and_escapes() {
        assert_eq!(
            p(
                "[%s] [%5s] [%-5s] [%.2s]",
                &["ab".into(), "ab".into(), "ab".into(), "abc".into()]
            ),
            "[ab] [   ab] [ab   ] [ab]"
        );
        assert_eq!(
            p(
                "%q|%Q|%Q|%w",
                &["it's".into(), "it's".into(), Arg::Str(None), "a\"b".into()]
            ),
            "it''s|'it''s'|NULL|a\"\"b"
        );
        assert_eq!(p("%#Q", &["a\nb".into()]), "unistr('a\\u000ab')");
        assert_eq!(p("%#q", &["a\\b".into()]), "a\\\\b");
        assert_eq!(
            p(
                "%J %j %J",
                &["a\"b\n\u{1}".into(), "x".into(), Arg::Str(None)]
            ),
            "\"a\\\"b\\n\\u0001\" x null"
        );
        assert_eq!(
            p("%!.2s|%!5s|", &["héllo".into(), "hé".into()]),
            "hé|   hé|"
        );
        assert_eq!(
            p("%c%c%.3c", &[Arg::Int(65), Arg::Int(0xe9), Arg::Int(120)]),
            "Aéxxx"
        );
        assert_eq!(p("100%%", &[]), "100%");
        assert_eq!(p("ab%", &[]), "ab%");
        assert_eq!(p("x%ky", &[]), "x");
    }

    #[test]
    fn internal_conversions() {
        assert_eq!(mprintf(b"a%Tb", &[Arg::Token(b"TOK")]).unwrap(), b"a");
        assert_eq!(
            mprintf_internal(SQLITE_MAX_LENGTH, b"a%Tb", &[Arg::Token(b"TOK")]).unwrap(),
            b"aTOKb"
        );
        let item = SrcItemName {
            alias: Some(b"x"),
            name: Some(b"t1"),
            database: Some(b"main"),
            subquery: None,
        };
        assert_eq!(
            mprintf_internal(
                SQLITE_MAX_LENGTH,
                b"%S/%!S",
                &[Arg::SrcItem(item), Arg::SrcItem(item)]
            )
            .unwrap(),
            b"x/main.t1"
        );
    }

    /// A padded float in a fixed buffer smaller than C's scratch-space
    /// estimate (width + precision + 10).  SQLite 3.54.1 left a NUL byte
    /// inside the field here (see upstream/README.md); the port gives the
    /// intended output.
    #[test]
    fn snprintf_padded_float_in_small_buffer() {
        assert_eq!(snprintf(5, b"<%19Gx", &[0.0.into()]), b"<   ");
        assert_eq!(
            snprintf(20, b"x%14.7Gx", &[6.562921e-319.into()]),
            b"x 6.562921E-319x"
        );
        assert_eq!(snprintf(10, b"%-8.2fy", &[1.5.into()]), b"1.50    y");
        assert_eq!(snprintf(100, b"<%5Gx", &[0.0.into()]), b"<    0x");
    }

    /// Arguments of the `printf()` SQL function: integers are not cut to 32
    /// bits, `%c` takes the first character of a text argument, missing
    /// arguments count as 0/NULL, and `%n` uses no argument.
    #[test]
    fn sql_function_arguments() {
        struct Vals(Vec<&'static str>, usize);
        impl SqlArgs for Vals {
            fn next_int(&mut self) -> i64 {
                let v = self.0.get(self.1).map_or(0, |s| s.parse().unwrap_or(0));
                self.1 += 1;
                v
            }
            fn next_double(&mut self) -> f64 {
                let v = self.0.get(self.1).map_or(0.0, |s| s.parse().unwrap_or(0.0));
                self.1 += 1;
                v
            }
            fn next_text(&mut self) -> Option<Vec<u8>> {
                let v = self.0.get(self.1).map(|s| s.as_bytes().to_vec());
                self.1 += 1;
                v
            }
        }
        let mut acc = StrAccum::for_mprintf(SQLITE_MAX_LENGTH);
        let mut a = Vals(vec!["4294967301", "été", "2.5", "x"], 0);
        acc.appendf_sql(b"%d %c %.1f %n%z %d %s|", &mut a);
        assert_eq!(acc.finish().unwrap(), "4294967301 é 2.5 x 0 |".as_bytes());
    }

    #[test]
    fn limits() {
        assert_eq!(snprintf(5, b"%s", &["hello world".into()]), b"hell");
        let mut acc = StrAccum::new(10);
        acc.appendf(b"%s", &["0123456789abc".into()]);
        assert_eq!(acc.error(), Some(StrError::TooBig));
        assert_eq!(acc.finish(), None);
        assert_eq!(crate::sqlite_format!("%s=%d", "x", 5i32).unwrap(), b"x=5");
    }
}
