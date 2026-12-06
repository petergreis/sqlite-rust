//! Case-insensitive comparison, hashing and dequoting of identifiers.
//!
//! Port of `sqlite3StrICmp`, `sqlite3_stricmp`, `sqlite3_strnicmp`,
//! `sqlite3StrIHash`, `sqlite3Dequote` and `sqlite3DequoteToken` from
//! `util.c`.
//!
//! The C functions work on NUL-terminated strings.  These take byte
//! slices: the end of the slice counts as the terminator, and so does an
//! embedded NUL byte, exactly as it would in C.

use super::ctype::{is_quote, UPPER_TO_LOWER};
use std::cmp::Ordering;

/// Byte `i` of `z`, or 0 past the end (the C terminator).
#[inline]
pub(crate) fn at(z: &[u8], i: usize) -> u8 {
    z.get(i).copied().unwrap_or(0)
}

#[inline]
fn fold(c: u8) -> i32 {
    i32::from(UPPER_TO_LOWER[usize::from(c)])
}

/// `sqlite3StrICmp`: compare two strings ignoring ASCII case.  Returns the
/// difference of the first pair of folded bytes that differ, like C.
pub fn str_icmp(left: &[u8], right: &[u8]) -> i32 {
    let mut i = 0;
    loop {
        let c = at(left, i);
        let x = at(right, i);
        if c == x {
            if c == 0 {
                return 0;
            }
        } else {
            let d = fold(c) - fold(x);
            if d != 0 {
                return d;
            }
        }
        i += 1;
    }
}

/// `sqlite3_stricmp`: like [`str_icmp`], but a missing string sorts first.
pub fn stricmp(left: Option<&[u8]>, right: Option<&[u8]>) -> i32 {
    match (left, right) {
        (None, None) => 0,
        (None, Some(_)) => -1,
        (Some(_), None) => 1,
        (Some(a), Some(b)) => str_icmp(a, b),
    }
}

/// `sqlite3_strnicmp`: compare at most `n` bytes ignoring ASCII case.
pub fn strnicmp(left: Option<&[u8]>, right: Option<&[u8]>, n: i32) -> i32 {
    let (a, b) = match (left, right) {
        (None, None) => return 0,
        (None, Some(_)) => return -1,
        (Some(_), None) => return 1,
        (Some(a), Some(b)) => (a, b),
    };
    let mut n = n;
    let mut i = 0;
    loop {
        // Mirrors: while( N-- > 0 && *a!=0 && fold(*a)==fold(*b) )
        let more = n > 0;
        n -= 1;
        if !(more && at(a, i) != 0 && fold(at(a, i)) == fold(at(b, i))) {
            break;
        }
        i += 1;
    }
    if n < 0 {
        0
    } else {
        fold(at(a, i)) - fold(at(b, i))
    }
}

/// Case-insensitive equality, the idiomatic form of `sqlite3StrICmp()==0`.
#[inline]
pub fn eq_ignore_case(a: &[u8], b: &[u8]) -> bool {
    str_icmp(a, b) == 0
}

/// Case-insensitive ordering, for sorting identifiers.
pub fn cmp_ignore_case(a: &[u8], b: &[u8]) -> Ordering {
    str_icmp(a, b).cmp(&0)
}

/// `sqlite3StrIHash`: an 8-bit hash that ignores ASCII case.
pub fn str_ihash(z: &[u8]) -> u8 {
    z.iter()
        .take_while(|&&c| c != 0)
        .fold(0u8, |h, &c| h.wrapping_add(UPPER_TO_LOWER[usize::from(c)]))
}

/// `sqlite3Dequote`: if `z` starts with a quote character (`'`, `"`, `` ` ``
/// or `[`), return the text between the quotes with doubled quote
/// characters collapsed.  `[x]` becomes `x`.  Returns `None` if `z` is not
/// quoted.
///
/// C asserts that the closing quote is present.  If it is missing, this
/// returns everything after the opening quote.
pub fn dequote(z: &[u8]) -> Option<Vec<u8>> {
    let first = *z.first()?;
    if !is_quote(first) {
        return None;
    }
    let quote = if first == b'[' { b']' } else { first };
    let mut out = Vec::with_capacity(z.len());
    let mut i = 1;
    while i < z.len() && z[i] != 0 {
        if z[i] == quote {
            if at(z, i + 1) == quote {
                out.push(quote);
                i += 2;
                continue;
            }
            break;
        }
        out.push(z[i]);
        i += 1;
    }
    Some(out)
}

/// Like [`dequote`] but returns the input unchanged when it is not quoted.
pub fn dequoted(z: &[u8]) -> std::borrow::Cow<'_, [u8]> {
    match dequote(z) {
        Some(v) => std::borrow::Cow::Owned(v),
        None => std::borrow::Cow::Borrowed(z),
    }
}

/// `sqlite3DequoteToken`: strip the outer quotes from a token if that can
/// be done without copying, which is when no other quote character
/// appears inside.  `"abc"` becomes `abc`; `"ab""cd"` is left alone.
pub fn dequote_token(z: &[u8]) -> &[u8] {
    if z.len() < 2 || !is_quote(z[0]) {
        return z;
    }
    if z[1..z.len() - 1].iter().any(|&c| is_quote(c)) {
        return z;
    }
    &z[1..z.len() - 1]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icmp() {
        assert_eq!(str_icmp(b"abc", b"ABC"), 0);
        assert!(str_icmp(b"abc", b"abd") < 0);
        assert!(str_icmp(b"abcd", b"ABC") > 0);
        assert_eq!(str_icmp(b"a\0x", b"A\0y"), 0);
        assert_eq!(stricmp(None, None), 0);
        assert_eq!(stricmp(None, Some(b"")), -1);
        assert_eq!(strnicmp(Some(b"abcX"), Some(b"ABCy"), 3), 0);
        assert!(strnicmp(Some(b"abcX"), Some(b"ABCy"), 4) < 0);
        assert_eq!(strnicmp(Some(b"ab"), Some(b"AB"), 10), 0);
    }

    #[test]
    fn dequoting() {
        assert_eq!(dequote(b"'a''b'").unwrap(), b"a'b");
        assert_eq!(dequote(b"\"x\"\"y\"").unwrap(), b"x\"y");
        assert_eq!(dequote(b"[a-b-c]").unwrap(), b"a-b-c");
        assert_eq!(dequote(b"`q`").unwrap(), b"q");
        assert!(dequote(b"plain").is_none());
        assert_eq!(dequote_token(b"\"abc\""), b"abc");
        assert_eq!(dequote_token(b"\"ab\"\"cd\""), b"\"ab\"\"cd\"");
    }

    #[test]
    fn ihash() {
        assert_eq!(str_ihash(b"Main"), str_ihash(b"MAIN"));
        assert_eq!(str_ihash(b""), 0);
    }
}
