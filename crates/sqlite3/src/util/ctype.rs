//! Character classification and case folding.
//!
//! Port of the `sqlite3UpperToLower[]` and `sqlite3CtypeMap[]` tables from
//! `global.c` and of the `sqlite3Isspace()`-family macros in `sqliteInt.h`.
//!
//! SQLite deliberately does not use the C library's `<ctype.h>`: the result
//! must not depend on the locale, and only ASCII letters fold case.  Every
//! byte at or above 0x80 counts as an identifier character, which is how
//! non-ASCII UTF-8 identifiers work without decoding them.
//!
//! Only the ASCII build is ported.  The EBCDIC tables are left out.

/// Bit flags stored in [`CTYPE_MAP`].
pub mod flags {
    /// Whitespace: space, `\t`, `\n`, `\v` (0x0b), `\f`, `\r`.
    pub const SPACE: u8 = 0x01;
    /// ASCII letter.
    pub const ALPHA: u8 = 0x02;
    /// ASCII digit.
    pub const DIGIT: u8 = 0x04;
    /// Hexadecimal digit.
    pub const XDIGIT: u8 = 0x08;
    /// Lower-case ASCII letter (`toupper` clears this bit).
    pub const LOWER: u8 = 0x20;
    /// `$`, `_` and every byte >= 0x80: allowed in identifiers.
    pub const IDCHAR: u8 = 0x40;
    /// Quote characters: `"`, `'`, `[` and `` ` ``.
    pub const QUOTE: u8 = 0x80;
}

/// Maps ASCII upper-case letters to lower case; every other byte maps to
/// itself.  (`sqlite3UpperToLower`)
pub static UPPER_TO_LOWER: [u8; 256] = {
    let mut t = [0u8; 256];
    let mut i = 0;
    while i < 256 {
        t[i] = if i >= b'A' as usize && i <= b'Z' as usize {
            (i + 32) as u8
        } else {
            i as u8
        };
        i += 1;
    }
    t
};

/// The comparison-result lookup tables that follow `sqlite3UpperToLower[]`
/// in `global.c` (`sqlite3aLTb`, `sqlite3aEQb`, `sqlite3aGTb`).  Each is
/// indexed by `opcode - OP_Ne` for the opcodes NE, EQ, GT, LE, LT, GE.
pub static A_LT_B: [u8; 6] = [1, 0, 0, 1, 1, 0];
/// See [`A_LT_B`].
pub static A_EQ_B: [u8; 6] = [0, 1, 0, 1, 0, 1];
/// See [`A_LT_B`].
pub static A_GT_B: [u8; 6] = [1, 0, 1, 0, 0, 1];

/// Character-class bits for every byte value (`sqlite3CtypeMap`).
#[rustfmt::skip]
pub static CTYPE_MAP: [u8; 256] = [
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,  /* 00..07    ........ */
    0x00, 0x01, 0x01, 0x01, 0x01, 0x01, 0x00, 0x00,  /* 08..0f    ........ */
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,  /* 10..17    ........ */
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,  /* 18..1f    ........ */
    0x01, 0x00, 0x80, 0x00, 0x40, 0x00, 0x00, 0x80,  /* 20..27     !"#$%&' */
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,  /* 28..2f    ()*+,-./ */
    0x0c, 0x0c, 0x0c, 0x0c, 0x0c, 0x0c, 0x0c, 0x0c,  /* 30..37    01234567 */
    0x0c, 0x0c, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,  /* 38..3f    89:;<=>? */

    0x00, 0x0a, 0x0a, 0x0a, 0x0a, 0x0a, 0x0a, 0x02,  /* 40..47    @ABCDEFG */
    0x02, 0x02, 0x02, 0x02, 0x02, 0x02, 0x02, 0x02,  /* 48..4f    HIJKLMNO */
    0x02, 0x02, 0x02, 0x02, 0x02, 0x02, 0x02, 0x02,  /* 50..57    PQRSTUVW */
    0x02, 0x02, 0x02, 0x80, 0x00, 0x00, 0x00, 0x40,  /* 58..5f    XYZ[\]^_ */
    0x80, 0x2a, 0x2a, 0x2a, 0x2a, 0x2a, 0x2a, 0x22,  /* 60..67    `abcdefg */
    0x22, 0x22, 0x22, 0x22, 0x22, 0x22, 0x22, 0x22,  /* 68..6f    hijklmno */
    0x22, 0x22, 0x22, 0x22, 0x22, 0x22, 0x22, 0x22,  /* 70..77    pqrstuvw */
    0x22, 0x22, 0x22, 0x00, 0x00, 0x00, 0x00, 0x00,  /* 78..7f    xyz{|}~. */

    0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40,  /* 80..87    ........ */
    0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40,  /* 88..8f    ........ */
    0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40,  /* 90..97    ........ */
    0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40,  /* 98..9f    ........ */
    0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40,  /* a0..a7    ........ */
    0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40,  /* a8..af    ........ */
    0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40,  /* b0..b7    ........ */
    0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40,  /* b8..bf    ........ */

    0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40,  /* c0..c7    ........ */
    0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40,  /* c8..cf    ........ */
    0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40,  /* d0..d7    ........ */
    0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40,  /* d8..df    ........ */
    0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40,  /* e0..e7    ........ */
    0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40,  /* e8..ef    ........ */
    0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40,  /* f0..f7    ........ */
    0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40,  /* f8..ff    ........ */
];

#[inline]
fn class(c: u8) -> u8 {
    CTYPE_MAP[usize::from(c)]
}

/// `sqlite3Isspace`
#[inline]
pub fn is_space(c: u8) -> bool {
    class(c) & flags::SPACE != 0
}

/// `sqlite3Isalnum`
#[inline]
pub fn is_alnum(c: u8) -> bool {
    class(c) & (flags::ALPHA | flags::DIGIT) != 0
}

/// `sqlite3Isalpha`
#[inline]
pub fn is_alpha(c: u8) -> bool {
    class(c) & flags::ALPHA != 0
}

/// `sqlite3Isdigit`
#[inline]
pub fn is_digit(c: u8) -> bool {
    class(c) & flags::DIGIT != 0
}

/// `sqlite3Isxdigit`
#[inline]
pub fn is_xdigit(c: u8) -> bool {
    class(c) & flags::XDIGIT != 0
}

/// `sqlite3Isquote`
#[inline]
pub fn is_quote(c: u8) -> bool {
    class(c) & flags::QUOTE != 0
}

/// `IdChar()` / `sqlite3IsIdChar()` from `tokenize.c`: letters, digits,
/// `_`, `$` and every byte >= 0x80.
#[inline]
pub fn is_id_char(c: u8) -> bool {
    class(c) & (flags::ALPHA | flags::DIGIT | flags::IDCHAR) != 0
}

/// `sqlite3JsonId1`: may start a JSON5 identifier.
#[inline]
pub fn is_json_id1(c: u8) -> bool {
    class(c) & (flags::ALPHA | flags::IDCHAR) != 0
}

/// `sqlite3JsonId2`: may continue a JSON5 identifier.
#[inline]
pub fn is_json_id2(c: u8) -> bool {
    is_id_char(c)
}

/// `sqlite3Tolower`
#[inline]
pub fn to_lower(c: u8) -> u8 {
    UPPER_TO_LOWER[usize::from(c)]
}

/// `sqlite3Toupper`
#[inline]
pub fn to_upper(c: u8) -> u8 {
    c & !(class(c) & flags::LOWER)
}

/// `sqlite3HexToInt`: value of one hex digit.  The input must be one of
/// `0-9`, `a-f` or `A-F`; any other byte gives a meaningless result.
#[inline]
pub fn hex_to_int(h: u8) -> u8 {
    debug_assert!(h.is_ascii_hexdigit());
    let h = h + 9 * (1 & (h >> 6));
    h & 0x0f
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_std_ascii_classes() {
        for c in 0u8..=127 {
            assert_eq!(is_digit(c), c.is_ascii_digit(), "{c}");
            assert_eq!(is_alpha(c), c.is_ascii_alphabetic(), "{c}");
            assert_eq!(is_xdigit(c), c.is_ascii_hexdigit(), "{c}");
            assert_eq!(to_lower(c), c.to_ascii_lowercase(), "{c}");
            assert_eq!(to_upper(c), c.to_ascii_uppercase(), "{c}");
            // SQLite counts \v (0x0b) as space; Rust's is_ascii_whitespace
            // does not.
            assert_eq!(is_space(c), c.is_ascii_whitespace() || c == 0x0b, "{c}");
        }
        for c in 128u8..=255 {
            assert!(is_id_char(c));
            assert_eq!(to_lower(c), c);
            assert_eq!(to_upper(c), c);
        }
    }

    #[test]
    fn hex_digits() {
        for (i, c) in b"0123456789abcdef".iter().enumerate() {
            assert_eq!(usize::from(hex_to_int(*c)), i);
            assert_eq!(usize::from(hex_to_int(c.to_ascii_uppercase())), i);
        }
    }
}
