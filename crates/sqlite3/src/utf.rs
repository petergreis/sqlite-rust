//! Text encodings: UTF-8, UTF-16LE and UTF-16BE.
//!
//! Port of `utf.c`.  SQLite's decoders are deliberately lenient and do not
//! match `std::str`: invalid input is never rejected, it is decoded by fixed
//! rules.  Those rules decide what ends up in database files and in
//! `length()`, `substr()` and so on, so they are kept exactly:
//!
//! * A multi-byte sequence that encodes a value below 0x80, or a UTF-16
//!   surrogate (0xD800..0xDFFF), decodes as U+FFFD.
//! * A stray continuation byte (0x80..0xBF) at the start of a character
//!   decodes as itself.
//! * Over-long encodings of values 0x80 and above are accepted.
//! * An unpaired UTF-16 surrogate is passed through unchanged (SQLite is
//!   built without `SQLITE_REPLACE_INVALID_UTF` by default).
//!
//! The parts of `utf.c` that work on `Mem` cells (`sqlite3VdbeMemTranslate`,
//! `sqlite3VdbeMemHandleBom`, `sqlite3Utf16to8`) are ported here as plain
//! byte-buffer functions.  The `Mem` wrappers will live in the VDBE module.

/// A text encoding (`SQLITE_UTF8`, `SQLITE_UTF16LE`, `SQLITE_UTF16BE`).
/// The discriminants match the C constants.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Encoding {
    Utf8 = 1,
    Utf16le = 2,
    Utf16be = 3,
}

impl Encoding {
    /// `SQLITE_UTF16NATIVE`: UTF-16 in this machine's byte order.
    #[cfg(target_endian = "little")]
    pub const UTF16_NATIVE: Encoding = Encoding::Utf16le;
    /// `SQLITE_UTF16NATIVE`: UTF-16 in this machine's byte order.
    #[cfg(target_endian = "big")]
    pub const UTF16_NATIVE: Encoding = Encoding::Utf16be;

    /// Convert a C encoding constant.
    pub fn from_code(code: u8) -> Option<Self> {
        match code {
            1 => Some(Self::Utf8),
            2 => Some(Self::Utf16le),
            3 => Some(Self::Utf16be),
            _ => None,
        }
    }

    /// True for both UTF-16 variants.
    pub fn is_utf16(self) -> bool {
        self != Self::Utf8
    }
}

/// Decodes the first byte of a multi-byte UTF-8 character
/// (`sqlite3Utf8Trans1`).
#[rustfmt::skip]
static UTF8_TRANS1: [u8; 64] = [
    0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07,
    0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x0e, 0x0f,
    0x10, 0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17,
    0x18, 0x19, 0x1a, 0x1b, 0x1c, 0x1d, 0x1e, 0x1f,
    0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07,
    0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x0e, 0x0f,
    0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07,
    0x00, 0x01, 0x02, 0x03, 0x00, 0x01, 0x00, 0x00,
];

/// `sqlite3AppendOneUtf8Character` / `WRITE_UTF8`: encode `c` as UTF-8.
/// Returns the bytes and the length (1 to 4).  Surrogates and values above
/// U+10FFFF are encoded mechanically, as in C.
pub fn encode_utf8(c: u32) -> ([u8; 4], usize) {
    let mut out = [0u8; 4];
    if c < 0x80 {
        out[0] = (c & 0xff) as u8;
        (out, 1)
    } else if c < 0x800 {
        out[0] = 0xc0 + ((c >> 6) & 0x1f) as u8;
        out[1] = 0x80 + (c & 0x3f) as u8;
        (out, 2)
    } else if c < 0x10000 {
        out[0] = 0xe0 + ((c >> 12) & 0x0f) as u8;
        out[1] = 0x80 + ((c >> 6) & 0x3f) as u8;
        out[2] = 0x80 + (c & 0x3f) as u8;
        (out, 3)
    } else {
        out[0] = 0xf0 + ((c >> 18) & 0x07) as u8;
        out[1] = 0x80 + ((c >> 12) & 0x3f) as u8;
        out[2] = 0x80 + ((c >> 6) & 0x3f) as u8;
        out[3] = 0x80 + (c & 0x3f) as u8;
        (out, 4)
    }
}

/// Append `c` to `out` as UTF-8.
pub fn push_utf8(out: &mut Vec<u8>, c: u32) {
    let (b, n) = encode_utf8(c);
    out.extend_from_slice(&b[..n]);
}

/// `WRITE_UTF16LE`
pub fn push_utf16le(out: &mut Vec<u8>, c: u32) {
    if c <= 0xffff {
        out.push((c & 0xff) as u8);
        out.push(((c >> 8) & 0xff) as u8);
    } else {
        out.push((((c >> 10) & 0x3f) + (((c.wrapping_sub(0x10000)) >> 10) & 0xc0)) as u8);
        out.push((0xd8 + ((c.wrapping_sub(0x10000) >> 18) & 0x03)) as u8);
        out.push((c & 0xff) as u8);
        out.push((0xdc + ((c >> 8) & 0x03)) as u8);
    }
}

/// `WRITE_UTF16BE`
pub fn push_utf16be(out: &mut Vec<u8>, c: u32) {
    if c <= 0xffff {
        out.push(((c >> 8) & 0xff) as u8);
        out.push((c & 0xff) as u8);
    } else {
        out.push((0xd8 + ((c.wrapping_sub(0x10000) >> 18) & 0x03)) as u8);
        out.push((((c >> 10) & 0x3f) + (((c.wrapping_sub(0x10000)) >> 10) & 0xc0)) as u8);
        out.push((0xdc + ((c >> 8) & 0x03)) as u8);
        out.push((c & 0xff) as u8);
    }
}

/// `READ_UTF8`: decode one character from `z[*pos..end]` and advance `*pos`.
/// `*pos` must be less than `end`.
#[inline]
fn read_utf8_bounded(z: &[u8], pos: &mut usize, end: usize) -> u32 {
    let mut c = u32::from(z[*pos]);
    *pos += 1;
    if c >= 0xc0 {
        c = u32::from(UTF8_TRANS1[(c - 0xc0) as usize]);
        while *pos < end && (z[*pos] & 0xc0) == 0x80 {
            c = (c << 6) + u32::from(0x3f & z[*pos]);
            *pos += 1;
        }
        if c < 0x80 || (c & 0xffff_f800) == 0xd800 {
            c = 0xfffd;
        }
    }
    c
}

/// `sqlite3Utf8Read`: decode the character at `z[*pos]` and advance `*pos`
/// past it.  The end of the slice acts as a NUL terminator.  At the end of
/// input this returns 0 and moves `*pos` one past the end, as C does.
pub fn utf8_read(z: &[u8], pos: &mut usize) -> u32 {
    if *pos >= z.len() {
        *pos += 1;
        return 0;
    }
    read_utf8_bounded(z, pos, z.len())
}

/// Iterate over the characters of UTF-8 text, decoded with SQLite's rules.
/// Stops at the end of the slice or at the first NUL.
pub fn utf8_chars(z: &[u8]) -> impl Iterator<Item = u32> + '_ {
    let mut pos = 0;
    std::iter::from_fn(move || {
        if pos >= z.len() || z[pos] == 0 {
            None
        } else {
            Some(read_utf8_bounded(z, &mut pos, z.len()))
        }
    })
}

/// `sqlite3Utf8ReadLimited`: decode one character from at most
/// `min(z.len(), 4)` bytes.  Returns the value and the bytes used (1..=4).
/// No validity checks are made.
///
/// # Panics
/// If `z` is empty.
pub fn utf8_read_limited(z: &[u8]) -> (u32, usize) {
    let mut c = u32::from(z[0]);
    let mut i = 1;
    if c >= 0xc0 {
        c = u32::from(UTF8_TRANS1[(c - 0xc0) as usize]);
        let n = z.len().min(4);
        while i < n && (z[i] & 0xc0) == 0x80 {
            c = (c << 6) + u32::from(0x3f & z[i]);
            i += 1;
        }
    }
    (c, i)
}

/// `SQLITE_SKIP_UTF8`: the index just past the character starting at `i`.
#[inline]
pub fn skip_utf8(z: &[u8], mut i: usize) -> usize {
    if i < z.len() {
        let c = z[i];
        i += 1;
        if c >= 0xc0 {
            while i < z.len() && (z[i] & 0xc0) == 0x80 {
                i += 1;
            }
        }
    } else {
        i += 1;
    }
    i
}

/// `sqlite3Utf8CharLen`: the number of characters in `z`, up to the first
/// NUL, and within the first `n_byte` bytes if given.
pub fn utf8_char_len(z: &[u8], n_byte: Option<usize>) -> usize {
    let end = n_byte.map_or(z.len(), |n| n.min(z.len()));
    let mut i = 0;
    let mut r = 0;
    while i < end && z[i] != 0 {
        i = skip_utf8(z, i);
        r += 1;
    }
    r
}

/// Decode a UTF-16 code unit pair stream (`sqlite3VdbeMemTranslate`, UTF-16
/// to UTF-8 direction).  `hi_first` is true for big-endian.
fn utf16_to_utf8(input: &[u8], big_endian: bool, out: &mut Vec<u8>) {
    let n = input.len() & !1;
    let unit = |k: usize| -> u32 {
        if big_endian {
            (u32::from(input[k]) << 8) | u32::from(input[k + 1])
        } else {
            u32::from(input[k]) | (u32::from(input[k + 1]) << 8)
        }
    };
    let mut i = 0;
    while i < n {
        let mut c = unit(i);
        i += 2;
        if (0xd800..0xe000).contains(&c) && i < n {
            let c2 = unit(i);
            i += 2;
            c = (c2 & 0x03ff) + ((c & 0x003f) << 10) + (((c & 0x03c0) + 0x0040) << 10);
        }
        push_utf8(out, c);
    }
}

/// Convert text between encodings (the core of `sqlite3VdbeMemTranslate`).
/// No terminator is added.  A trailing odd byte of UTF-16 input is dropped.
pub fn translate(input: &[u8], from: Encoding, to: Encoding) -> Vec<u8> {
    match (from, to) {
        _ if from == to => input.to_vec(),
        (Encoding::Utf16le, Encoding::Utf16be) | (Encoding::Utf16be, Encoding::Utf16le) => {
            // Byte swap.  C leaves a trailing odd byte in place.
            let mut out = input.to_vec();
            for pair in out.chunks_exact_mut(2) {
                pair.swap(0, 1);
            }
            out
        }
        (Encoding::Utf8, _) => {
            let mut out = Vec::with_capacity(input.len() * 2);
            let mut i = 0;
            while i < input.len() {
                let c = read_utf8_bounded(input, &mut i, input.len());
                if to == Encoding::Utf16le {
                    push_utf16le(&mut out, c);
                } else {
                    push_utf16be(&mut out, c);
                }
            }
            out
        }
        (_, _) => {
            let mut out = Vec::with_capacity(input.len() * 2);
            utf16_to_utf8(input, from == Encoding::Utf16be, &mut out);
            out
        }
    }
}

/// `sqlite3VdbeMemHandleBom`: if UTF-16 text starts with a byte-order mark,
/// return the encoding it names and the text after it.
pub fn strip_bom(z: &[u8]) -> (Option<Encoding>, &[u8]) {
    match z {
        [0xfe, 0xff, rest @ ..] => (Some(Encoding::Utf16be), rest),
        [0xff, 0xfe, rest @ ..] => (Some(Encoding::Utf16le), rest),
        _ => (None, z),
    }
}

/// `sqlite3Utf16to8`: convert UTF-16 text in encoding `enc` to UTF-8.
/// Conversion stops at the first NUL code unit, as when C is given a
/// negative length.
pub fn utf16_to_8(z: &[u8], enc: Encoding) -> Vec<u8> {
    debug_assert!(enc.is_utf16());
    let n = z
        .chunks_exact(2)
        .position(|u| u == [0, 0])
        .map_or(z.len() & !1, |k| k * 2);
    translate(&z[..n], enc, Encoding::Utf8)
}

/// `sqlite3Utf16ByteLen`: the number of bytes taken by the first `n_char`
/// characters of UTF-16 text (a surrogate pair counts as one character).
pub fn utf16_byte_len(z: &[u8], n_char: usize, enc: Encoding) -> usize {
    debug_assert!(enc.is_utf16());
    let hi = usize::from(enc == Encoding::Utf16le); // offset of the high byte
    let mut p = hi;
    let mut n = 0;
    while n < n_char && p < z.len() {
        let c = z[p];
        p += 2;
        if (0xd8..0xdc).contains(&c) && p < z.len() && (0xdc..0xe0).contains(&z[p]) {
            p += 2;
        }
        n += 1;
    }
    p - hi
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `sqlite3UtfSelfTest`: encoding then decoding every code point is the
    /// identity, except surrogates, which decode as U+FFFD.
    #[test]
    fn utf_self_test() {
        for i in 0u32..0x0011_0000 {
            let (b, n) = encode_utf8(i);
            let mut pos = 0;
            let c = utf8_read(&b[..n], &mut pos);
            let expect = if (0xd800..=0xdfff).contains(&i) {
                0xfffd
            } else {
                i
            };
            assert_eq!(c, expect, "code point {i:#x}");
            assert_eq!(pos, n);
        }
    }

    #[test]
    fn valid_text_matches_std() {
        let s = "héllo wörld – 漢字 🎉";
        let ours: Vec<u32> = utf8_chars(s.as_bytes()).collect();
        let std: Vec<u32> = s.chars().map(u32::from).collect();
        assert_eq!(ours, std);
        let le = translate(s.as_bytes(), Encoding::Utf8, Encoding::Utf16le);
        let std_le: Vec<u8> = s.encode_utf16().flat_map(u16::to_le_bytes).collect();
        assert_eq!(le, std_le);
        let be = translate(s.as_bytes(), Encoding::Utf8, Encoding::Utf16be);
        assert_eq!(
            translate(&be, Encoding::Utf16be, Encoding::Utf8),
            s.as_bytes()
        );
        assert_eq!(translate(&le, Encoding::Utf16le, Encoding::Utf16be), be);
        assert_eq!(utf8_char_len(s.as_bytes(), None), s.chars().count());
        assert_eq!(utf16_byte_len(&le, 100, Encoding::Utf16le), le.len());
        assert_eq!(utf16_byte_len(&le, 1, Encoding::Utf16le), 2);
    }

    #[test]
    fn lenient_decoding() {
        // Over-long encoding of '/' becomes U+FFFD.
        assert_eq!(utf8_chars(&[0xc0, 0xaf]).collect::<Vec<_>>(), vec![0xfffd]);
        // A stray continuation byte decodes as itself.
        assert_eq!(
            utf8_chars(&[0x80, b'a']).collect::<Vec<_>>(),
            vec![0x80, 0x61]
        );
        // Encoded surrogate becomes U+FFFD.
        assert_eq!(
            utf8_chars(&[0xed, 0xa0, 0x80]).collect::<Vec<_>>(),
            vec![0xfffd]
        );
        // Stops at NUL.
        assert_eq!(utf8_char_len(b"ab\0cd", None), 2);
        assert_eq!(utf8_char_len(b"abcd", Some(3)), 3);
    }

    #[test]
    fn bom() {
        assert_eq!(
            strip_bom(&[0xff, 0xfe, 1, 0]),
            (Some(Encoding::Utf16le), &[1u8, 0][..])
        );
        assert_eq!(strip_bom(&[0xfe, 0xff]), (Some(Encoding::Utf16be), &[][..]));
        assert_eq!(strip_bom(b"ab"), (None, &b"ab"[..]));
    }

    #[test]
    fn utf16_to_8_stops_at_nul() {
        let le: Vec<u8> = "ab\0cd".encode_utf16().flat_map(u16::to_le_bytes).collect();
        assert_eq!(utf16_to_8(&le, Encoding::Utf16le), b"ab");
    }
}
