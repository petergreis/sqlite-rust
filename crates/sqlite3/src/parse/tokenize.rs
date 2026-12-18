//! The SQL tokenizer.
//!
//! Port of `tokenize.c`: [`get_token`] is `sqlite3GetToken`, and
//! [`ParserTokens`] is the token-filtering loop of `sqlite3RunParser`: it
//! drops whitespace and comments, decides whether `WINDOW`, `OVER` and
//! `FILTER` are keywords, and adds the final `;` and end-of-input tokens.
//! The parser that consumes those tokens is not ported yet.
//!
//! Input is a byte slice.  The end of the slice, or an embedded NUL byte,
//! ends the SQL text, as the NUL terminator does in C.

use super::keywords::keyword_code;
use super::token::Tk;
use crate::util::ctype::{is_digit, is_id_char, is_space, is_xdigit};
use std::fmt;

/// Character classes (`CC_*` in `tokenize.c`).
mod cc {
    pub const X: u8 = 0; // 'x' or 'X': start of a BLOB literal
    pub const KYWD0: u8 = 1; // first letter of a keyword
    pub const KYWD: u8 = 2; // letter or '_' that may be in a keyword
    pub const DIGIT: u8 = 3;
    pub const DOLLAR: u8 = 4;
    pub const VARALPHA: u8 = 5; // '@', '#', ':'
    pub const VARNUM: u8 = 6; // '?'
    pub const SPACE: u8 = 7;
    pub const QUOTE: u8 = 8; // '"', '\'', '`'
    pub const QUOTE2: u8 = 9; // '['
    pub const PIPE: u8 = 10;
    pub const MINUS: u8 = 11;
    pub const LT: u8 = 12;
    pub const GT: u8 = 13;
    pub const EQ: u8 = 14;
    pub const BANG: u8 = 15;
    pub const SLASH: u8 = 16;
    pub const LP: u8 = 17;
    pub const RP: u8 = 18;
    pub const SEMI: u8 = 19;
    pub const PLUS: u8 = 20;
    pub const STAR: u8 = 21;
    pub const PERCENT: u8 = 22;
    pub const COMMA: u8 = 23;
    pub const AND: u8 = 24;
    pub const TILDA: u8 = 25;
    pub const DOT: u8 = 26;
    pub const ID: u8 = 27; // non-ASCII bytes usable in identifiers
    #[allow(dead_code)]
    pub const ILLEGAL: u8 = 28;
    pub const NUL: u8 = 29;
    pub const BOM: u8 = 30; // first byte of the UTF-8 BOM
}

/// `aiClass[]` for ASCII.
#[rustfmt::skip]
static AI_CLASS: [u8; 256] = [
/*         x0  x1  x2  x3  x4  x5  x6  x7  x8  x9  xa  xb  xc  xd  xe  xf */
/* 0x */   29, 28, 28, 28, 28, 28, 28, 28, 28,  7,  7, 28,  7,  7, 28, 28,
/* 1x */   28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28,
/* 2x */    7, 15,  8,  5,  4, 22, 24,  8, 17, 18, 21, 20, 23, 11, 26, 16,
/* 3x */    3,  3,  3,  3,  3,  3,  3,  3,  3,  3,  5, 19, 12, 14, 13,  6,
/* 4x */    5,  1,  1,  1,  1,  1,  1,  1,  1,  1,  1,  1,  1,  1,  1,  1,
/* 5x */    1,  1,  1,  1,  1,  1,  1,  1,  0,  2,  2,  9, 28, 28, 28,  2,
/* 6x */    8,  1,  1,  1,  1,  1,  1,  1,  1,  1,  1,  1,  1,  1,  1,  1,
/* 7x */    1,  1,  1,  1,  1,  1,  1,  1,  0,  2,  2, 28, 10, 28, 25, 28,
/* 8x */   27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27,
/* 9x */   27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27,
/* Ax */   27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27,
/* Bx */   27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27,
/* Cx */   27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27,
/* Dx */   27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27,
/* Ex */   27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 30,
/* Fx */   27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27,
];

/// `SQLITE_DIGIT_SEPARATOR`
pub const DIGIT_SEPARATOR: u8 = b'_';

#[inline]
fn at(z: &[u8], i: usize) -> u8 {
    z.get(i).copied().unwrap_or(0)
}

/// Scan digits, allowing `_` separators.  Returns the index after the run
/// and whether a separator was seen.
#[inline]
fn scan_digits(z: &[u8], mut i: usize, is_d: fn(u8) -> bool) -> (usize, bool) {
    let mut sep = false;
    loop {
        let c = at(z, i);
        if !is_d(c) {
            if c == DIGIT_SEPARATOR {
                sep = true;
            } else {
                return (i, sep);
            }
        }
        i += 1;
    }
}

/// `sqlite3GetToken`: the length and type of the token at the start of `z`.
///
/// At the end of input (or at a NUL byte) this returns `(0, Tk::Illegal)`.
pub fn get_token(z: &[u8]) -> (usize, Tk) {
    let c0 = at(z, 0);
    let i: usize;
    match AI_CLASS[usize::from(c0)] {
        cc::SPACE => {
            let mut i = 1;
            while is_space(at(z, i)) {
                i += 1;
            }
            return (i, Tk::Space);
        }
        cc::MINUS => {
            if at(z, 1) == b'-' {
                let mut i = 2;
                while !matches!(at(z, i), 0 | b'\n') {
                    i += 1;
                }
                return (i, Tk::Comment);
            } else if at(z, 1) == b'>' {
                return (2 + usize::from(at(z, 2) == b'>'), Tk::Ptr);
            }
            return (1, Tk::Minus);
        }
        cc::LP => return (1, Tk::Lp),
        cc::RP => return (1, Tk::Rp),
        cc::SEMI => return (1, Tk::Semi),
        cc::PLUS => return (1, Tk::Plus),
        cc::STAR => return (1, Tk::Star),
        cc::SLASH => {
            if at(z, 1) != b'*' || at(z, 2) == 0 {
                return (1, Tk::Slash);
            }
            // for(i=3, c=z[2]; (c!='*' || z[i]!='/') && (c=z[i])!=0; i++){}
            let mut i = 3;
            let mut c = at(z, 2);
            loop {
                if c == b'*' && at(z, i) == b'/' {
                    break;
                }
                c = at(z, i);
                if c == 0 {
                    break;
                }
                i += 1;
            }
            if c != 0 {
                i += 1;
            }
            return (i, Tk::Comment);
        }
        cc::PERCENT => return (1, Tk::Rem),
        cc::EQ => return (1 + usize::from(at(z, 1) == b'='), Tk::Eq),
        cc::LT => {
            return match at(z, 1) {
                b'=' => (2, Tk::Le),
                b'>' => (2, Tk::Ne),
                b'<' => (2, Tk::Lshift),
                _ => (1, Tk::Lt),
            };
        }
        cc::GT => {
            return match at(z, 1) {
                b'=' => (2, Tk::Ge),
                b'>' => (2, Tk::Rshift),
                _ => (1, Tk::Gt),
            };
        }
        cc::BANG => {
            return if at(z, 1) != b'=' {
                (1, Tk::Illegal)
            } else {
                (2, Tk::Ne)
            };
        }
        cc::PIPE => {
            return if at(z, 1) != b'|' {
                (1, Tk::Bitor)
            } else {
                (2, Tk::Concat)
            };
        }
        cc::COMMA => return (1, Tk::Comma),
        cc::AND => return (1, Tk::Bitand),
        cc::TILDA => return (1, Tk::Bitnot),
        cc::QUOTE => {
            let delim = c0;
            let mut i = 1;
            let mut c;
            loop {
                c = at(z, i);
                if c == 0 {
                    break;
                }
                if c == delim {
                    if at(z, i + 1) == delim {
                        i += 1;
                    } else {
                        break;
                    }
                }
                i += 1;
            }
            return if c == b'\'' {
                (i + 1, Tk::String)
            } else if c != 0 {
                (i + 1, Tk::Id)
            } else {
                (i, Tk::Illegal)
            };
        }
        cc::DOT if !is_digit(at(z, 1)) => return (1, Tk::Dot),
        cc::DOT | cc::DIGIT => return scan_number(z),
        cc::QUOTE2 => {
            // for(i=1, c=z[0]; c!=']' && (c=z[i])!=0; i++){}
            let mut i = 1;
            let mut c = c0;
            while c != b']' {
                c = at(z, i);
                if c == 0 {
                    break;
                }
                i += 1;
            }
            return (i, if c == b']' { Tk::Id } else { Tk::Illegal });
        }
        cc::VARNUM => {
            let mut i = 1;
            while is_digit(at(z, i)) {
                i += 1;
            }
            return (i, Tk::Variable);
        }
        cc::DOLLAR | cc::VARALPHA => return scan_variable(z),
        cc::KYWD0 => {
            if AI_CLASS[usize::from(at(z, 1))] > cc::KYWD {
                i = 1;
            } else {
                let mut j = 2;
                while AI_CLASS[usize::from(at(z, j))] <= cc::KYWD {
                    j += 1;
                }
                if is_id_char(at(z, j)) {
                    // Started like a keyword but continues with a character
                    // keywords never contain, so it is an identifier.
                    i = j + 1;
                } else {
                    return (j, keyword_code(&z[..j]));
                }
            }
        }
        cc::X => {
            if at(z, 1) == b'\'' {
                let mut tk = Tk::Blob;
                let mut i = 2;
                while is_xdigit(at(z, i)) {
                    i += 1;
                }
                if at(z, i) != b'\'' || i % 2 != 0 {
                    tk = Tk::Illegal;
                    while at(z, i) != 0 && at(z, i) != b'\'' {
                        i += 1;
                    }
                }
                if at(z, i) != 0 {
                    i += 1;
                }
                return (i, tk);
            }
            i = 1;
        }
        cc::KYWD | cc::ID => i = 1,
        cc::BOM => {
            if at(z, 1) == 0xbb && at(z, 2) == 0xbf {
                return (3, Tk::Space);
            }
            i = 1;
        }
        cc::NUL => return (0, Tk::Illegal),
        _ => return (1, Tk::Illegal),
    }
    let mut i = i;
    while is_id_char(at(z, i)) {
        i += 1;
    }
    (i, Tk::Id)
}

/// Numbers: the `CC_DIGIT` case (and `CC_DOT` followed by a digit).
fn scan_number(z: &[u8]) -> (usize, Tk) {
    let mut tk = Tk::Integer;
    let mut i;
    if at(z, 0) == b'0' && matches!(at(z, 1), b'x' | b'X') && is_xdigit(at(z, 2)) {
        let (j, sep) = scan_digits(z, 3, is_xdigit);
        i = j;
        if sep {
            tk = Tk::Qnumber;
        }
    } else {
        let (j, sep) = scan_digits(z, 0, is_digit);
        i = j;
        if sep {
            tk = Tk::Qnumber;
        }
        if at(z, i) == b'.' {
            if tk == Tk::Integer {
                tk = Tk::Float;
            }
            let (j, sep) = scan_digits(z, i + 1, is_digit);
            i = j;
            if sep {
                tk = Tk::Qnumber;
            }
        }
        let c = at(z, i);
        let c1 = at(z, i + 1);
        if (c == b'e' || c == b'E')
            && (is_digit(c1) || ((c1 == b'+' || c1 == b'-') && is_digit(at(z, i + 2))))
        {
            if tk == Tk::Integer {
                tk = Tk::Float;
            }
            let (j, sep) = scan_digits(z, i + 2, is_digit);
            i = j;
            if sep {
                tk = Tk::Qnumber;
            }
        }
    }
    while is_id_char(at(z, i)) {
        tk = Tk::Illegal;
        i += 1;
    }
    (i, tk)
}

/// Named parameters: `$name`, `@name`, `#name`, `:name`, including the TCL
/// forms `$a::b` and `$a(index)`.
fn scan_variable(z: &[u8]) -> (usize, Tk) {
    let mut tk = Tk::Variable;
    let mut n = 0;
    let mut i = 1;
    loop {
        let c = at(z, i);
        if c == 0 {
            break;
        }
        if is_id_char(c) {
            n += 1;
        } else if c == b'(' && n > 0 {
            loop {
                i += 1;
                let c = at(z, i);
                if c == 0 || is_space(c) || c == b')' {
                    break;
                }
            }
            if at(z, i) == b')' {
                i += 1;
            } else {
                tk = Tk::Illegal;
            }
            break;
        } else if c == b':' && at(z, i + 1) == b':' {
            i += 1;
        } else {
            break;
        }
        i += 1;
    }
    if n == 0 {
        tk = Tk::Illegal;
    }
    (i, tk)
}

/// A token and where it came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Token<'a> {
    pub kind: Tk,
    pub text: &'a [u8],
    /// Byte offset of the token in the input.
    pub offset: usize,
}

/// Iterator over every token of `sql`, including spaces and comments.  Stops
/// at the end of input or at a NUL byte.
#[derive(Debug, Clone)]
pub struct Tokens<'a> {
    sql: &'a [u8],
    pos: usize,
}

/// Tokenize `sql` with [`get_token`].
pub fn tokens(sql: &[u8]) -> Tokens<'_> {
    Tokens { sql, pos: 0 }
}

impl<'a> Iterator for Tokens<'a> {
    type Item = Token<'a>;
    fn next(&mut self) -> Option<Token<'a>> {
        let rest = &self.sql[self.pos..];
        let (n, kind) = get_token(rest);
        if n == 0 {
            return None;
        }
        let n = n.min(rest.len());
        let t = Token {
            kind,
            text: &rest[..n],
            offset: self.pos,
        };
        self.pos += n;
        Some(t)
    }
}

// ---------------------------------------------------------------------------
// WINDOW / OVER / FILTER disambiguation
// ---------------------------------------------------------------------------

/// `getToken`: the next non-space, non-comment token type, with anything
/// that can act as an identifier reported as `Tk::Id`.  Returns the type
/// and the remaining input.
fn next_significant(mut z: &[u8]) -> (Tk, &[u8]) {
    let mut t;
    loop {
        let (n, tk) = get_token(z);
        t = tk;
        z = &z[n.min(z.len())..];
        if !matches!(t, Tk::Space | Tk::Comment) {
            break;
        }
    }
    if matches!(t, Tk::Id | Tk::String | Tk::JoinKw | Tk::Window | Tk::Over) || t.falls_back_to_id()
    {
        t = Tk::Id;
    }
    (t, z)
}

/// `analyzeWindowKeyword`: `WINDOW` is a keyword only when followed by an
/// identifier and then `AS`.
fn analyze_window_keyword(z: &[u8]) -> Tk {
    let (t, z) = next_significant(z);
    if t != Tk::Id {
        return Tk::Id;
    }
    let (t, _) = next_significant(z);
    if t != Tk::As {
        return Tk::Id;
    }
    Tk::Window
}

/// `analyzeOverKeyword`: `OVER` is a keyword only after `)` and before `(`
/// or an identifier.
fn analyze_over_keyword(z: &[u8], last: Option<Tk>) -> Tk {
    if last == Some(Tk::Rp) {
        let (t, _) = next_significant(z);
        if t == Tk::Lp || t == Tk::Id {
            return Tk::Over;
        }
    }
    Tk::Id
}

/// `analyzeFilterKeyword`: `FILTER` is a keyword only after `)` and before
/// `(`.
fn analyze_filter_keyword(z: &[u8], last: Option<Tk>) -> Tk {
    if last == Some(Tk::Rp) && next_significant(z).0 == Tk::Lp {
        return Tk::Filter;
    }
    Tk::Id
}

// ---------------------------------------------------------------------------
// The token stream fed to the parser
// ---------------------------------------------------------------------------

/// Why [`ParserTokens`] stopped early.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenizeError {
    /// A token the grammar does not accept (`unrecognized token: "..."`).
    Unrecognized { offset: usize, text: Vec<u8> },
    /// The SQL is longer than `SQLITE_LIMIT_SQL_LENGTH` (`SQLITE_TOOBIG`).
    TooBig,
}

impl fmt::Display for TokenizeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unrecognized { text, .. } => {
                write!(
                    f,
                    "unrecognized token: \"{}\"",
                    String::from_utf8_lossy(text)
                )
            }
            Self::TooBig => f.write_str("string or blob too big"),
        }
    }
}

impl std::error::Error for TokenizeError {}

/// A token for the parser.  `kind == None` is the end-of-input marker (the
/// C code passes token code 0 to the parser).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParserToken<'a> {
    pub kind: Option<Tk>,
    pub text: &'a [u8],
    pub offset: usize,
}

/// Options for [`ParserTokens`].
#[derive(Debug, Clone, Copy)]
pub struct TokenizeOptions {
    /// Allow SQL comments (`SQLITE_DBCONFIG_ENABLE_COMMENTS`, on by default,
    /// and always on while the schema is being parsed).
    pub allow_comments: bool,
    /// `SQLITE_LIMIT_SQL_LENGTH`.
    pub max_sql_length: i64,
}

impl Default for TokenizeOptions {
    fn default() -> Self {
        TokenizeOptions {
            allow_comments: true,
            max_sql_length: 1_000_000_000,
        }
    }
}

/// The token stream `sqlite3RunParser` hands to the parser: whitespace and
/// comments removed, `WINDOW`/`OVER`/`FILTER` resolved, and at the end a
/// `;` (unless the last token was one) followed by the end-of-input marker.
///
/// After an error the iterator yields the error once and then stops.
/// `TK_QNUMBER` tokens (numbers with `_` separators) are passed through;
/// the parser checks them.
#[derive(Debug, Clone)]
pub struct ParserTokens<'a> {
    sql: &'a [u8],
    pos: usize,
    last: Option<Option<Tk>>,
    remaining: i64,
    opts: TokenizeOptions,
    done: bool,
}

impl<'a> ParserTokens<'a> {
    /// Tokenize `sql` for the parser.
    pub fn new(sql: &'a [u8], opts: TokenizeOptions) -> Self {
        ParserTokens {
            sql,
            pos: 0,
            last: None,
            remaining: opts.max_sql_length,
            opts,
            done: false,
        }
    }

    /// Byte offset just past the last token handed out (`pParse->zTail`).
    pub fn tail(&self) -> usize {
        self.pos
    }
}

impl<'a> Iterator for ParserTokens<'a> {
    type Item = Result<ParserToken<'a>, TokenizeError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            return None;
        }
        loop {
            let rest = &self.sql[self.pos..];
            let (n, mut tk) = get_token(rest);
            self.remaining -= n as i64;
            if self.remaining < 0 {
                self.done = true;
                return Some(Err(TokenizeError::TooBig));
            }
            let mut n = n;
            let mut kind = Some(tk);
            if tk >= Tk::Window {
                if tk == Tk::Space {
                    self.pos += n;
                    continue;
                }
                if at(rest, 0) == 0 {
                    // End of input: a ';' if needed, then the end marker.
                    match self.last {
                        Some(Some(Tk::Semi)) => kind = None,
                        Some(None) => {
                            self.done = true;
                            return None;
                        }
                        _ => kind = Some(Tk::Semi),
                    }
                    n = 0;
                } else if tk == Tk::Window {
                    tk = analyze_window_keyword(&rest[6..]);
                    kind = Some(tk);
                } else if tk == Tk::Over {
                    tk = analyze_over_keyword(&rest[4..], self.last.flatten());
                    kind = Some(tk);
                } else if tk == Tk::Filter {
                    tk = analyze_filter_keyword(&rest[6..], self.last.flatten());
                    kind = Some(tk);
                } else if tk == Tk::Comment && self.opts.allow_comments {
                    self.pos += n;
                    continue;
                } else if tk != Tk::Qnumber {
                    self.done = true;
                    return Some(Err(TokenizeError::Unrecognized {
                        offset: self.pos,
                        text: rest[..n.min(rest.len())].to_vec(),
                    }));
                }
            }
            let t = ParserToken {
                kind,
                text: &rest[..n],
                offset: self.pos,
            };
            self.last = Some(kind);
            self.pos += n;
            return Some(Ok(t));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(sql: &str) -> Vec<Tk> {
        tokens(sql.as_bytes()).map(|t| t.kind).collect()
    }

    #[test]
    fn simple_statement() {
        use Tk::*;
        assert_eq!(
            kinds("SELECT a, 'x' FROM t1 WHERE b>=1.5;"),
            vec![
                Select, Space, Id, Comma, Space, String, Space, From, Space, Id, Space, Where,
                Space, Id, Ge, Float, Semi
            ]
        );
    }

    #[test]
    fn parser_stream_adds_terminators() {
        let ks: Vec<Option<Tk>> = ParserTokens::new(b"SELECT 1 -- hi", TokenizeOptions::default())
            .map(|r| r.unwrap().kind)
            .collect();
        assert_eq!(
            ks,
            vec![Some(Tk::Select), Some(Tk::Integer), Some(Tk::Semi), None]
        );
    }

    #[test]
    fn window_keywords() {
        let ks: Vec<Tk> = ParserTokens::new(
            b"SELECT sum(x) OVER w FROM t WINDOW w AS (ORDER BY y)",
            TokenizeOptions::default(),
        )
        .filter_map(|r| r.unwrap().kind)
        .collect();
        assert!(ks.contains(&Tk::Over));
        assert!(ks.contains(&Tk::Window));
        // "over" used as a column alias is an identifier.
        let ks: Vec<Tk> = ParserTokens::new(b"SELECT over FROM t", TokenizeOptions::default())
            .filter_map(|r| r.unwrap().kind)
            .collect();
        assert_eq!(ks[1], Tk::Id);
    }

    #[test]
    fn unrecognized() {
        let r: Vec<_> = ParserTokens::new(b"SELECT !x", TokenizeOptions::default()).collect();
        assert_eq!(
            r.last().unwrap().as_ref().unwrap_err().to_string(),
            "unrecognized token: \"!\""
        );
    }
}
