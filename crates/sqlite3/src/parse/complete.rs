//! Is this SQL text a complete statement?
//!
//! Port of `complete.c` (`sqlite3_incomplete`, `sqlite3_complete` and
//! `sqlite3_complete16`).  The command-line shell uses this to decide
//! whether to run the input or wait for more lines.  It does not parse SQL.
//! It checks that every comment, string and quoted identifier is closed and
//! that the text ends with `;`.  A `CREATE TRIGGER` statement must end with
//! `;END;`.

use crate::utf::{utf16_to_8, Encoding};
use crate::util::ctype::is_id_char;
use crate::util::strings::{at, strnicmp};

/// `SQLITE_EMPTY`: returned by [`incomplete`] for empty or blank input.
pub const SQLITE_EMPTY: i64 = 16;

// Token classes for the state machine.
const TK_SEMI: usize = 0;
const TK_WS: usize = 1;
const TK_OTHER: usize = 2;
const TK_EXPLAIN: usize = 3;
const TK_CREATE: usize = 4;
const TK_TEMP: usize = 5;
const TK_TRIGGER: usize = 6;
const TK_END: usize = 7;

/// State transitions.  States: 0 NOTHING, 1 START, 2 NORMAL, 3 EXPLAIN,
/// 4 CREATE, 5 TRIGGER, 6 SEMI, 7 END.
#[rustfmt::skip]
static TRANS: [[u8; 8]; 8] = [
    /* Token:          SEMI  WS  OTHER  EXPLAIN  CREATE  TEMP  TRIGGER  END */
    /* 0 NOTHING: */ [    1,  0,     2,       3,      4,    2,       2,   2, ],
    /* 1   START: */ [    1,  1,     2,       3,      4,    2,       2,   2, ],
    /* 2  NORMAL: */ [    1,  2,     2,       2,      2,    2,       2,   2, ],
    /* 3 EXPLAIN: */ [    1,  3,     3,       2,      4,    2,       2,   2, ],
    /* 4  CREATE: */ [    1,  4,     2,       2,      2,    4,       5,   2, ],
    /* 5 TRIGGER: */ [    6,  5,     5,       5,      5,    5,       5,   5, ],
    /* 6    SEMI: */ [    6,  6,     5,       5,      5,    5,       5,   7, ],
    /* 7     END: */ [    1,  7,     5,       5,      5,    5,       5,   5, ],
];

/// The "yy" byte of the result for each state.
static STATEMAP: [u8; 8] = [0, 0, 1, 1, 1, 3, 2, 1];

/// `sqlite3_incomplete`: 0 if `sql` is a complete statement,
/// [`SQLITE_EMPTY`] if it is empty or blank, and otherwise a value
/// describing what is missing.  Byte by byte, from least significant:
///
/// * byte 0: 1 if incomplete
/// * byte 1: 1 if a `;` is needed, 2 if `END;` is needed, 3 if `;END;` is
///   needed
/// * byte 2: the quote or comment character that is still open (`'`, `"`,
///   `` ` ``, `]`, `/` for `/*`, `-` for `--`), or 0
/// * bytes 4-7: the number of unclosed parentheses
pub fn incomplete(sql: &[u8]) -> i64 {
    let mut state: usize = 0;
    let mut pending: u8 = 0;
    let mut n_paren: i32 = 0;
    let mut i = 0usize;
    let z = sql;

    'scan: while at(z, i) != 0 {
        let token = match z[i] {
            b';' => TK_SEMI,
            b' ' | b'\r' | b'\t' | b'\n' | 0x0c => TK_WS,
            b'/' => {
                if at(z, i + 1) != b'*' {
                    TK_OTHER
                } else {
                    i += 2;
                    while at(z, i) != 0 && (at(z, i) != b'*' || at(z, i + 1) != b'/') {
                        i += 1;
                    }
                    if at(z, i) == 0 {
                        pending = b'/';
                        break 'scan;
                    }
                    i += 1;
                    TK_WS
                }
            }
            b'-' => {
                if at(z, i + 1) != b'-' {
                    TK_OTHER
                } else {
                    while at(z, i) != 0 && at(z, i) != b'\n' {
                        i += 1;
                    }
                    if at(z, i) == 0 {
                        pending = b'-';
                        break 'scan;
                    }
                    TK_WS
                }
            }
            b'[' => {
                i += 1;
                while at(z, i) != 0 && at(z, i) != b']' {
                    i += 1;
                }
                if at(z, i) == 0 {
                    pending = b']';
                    break 'scan;
                }
                TK_OTHER
            }
            c @ (b'`' | b'"' | b'\'') => {
                i += 1;
                while at(z, i) != 0 && at(z, i) != c {
                    i += 1;
                }
                if at(z, i) == 0 {
                    pending = c;
                    break 'scan;
                }
                TK_OTHER
            }
            b'(' => {
                n_paren += 1;
                TK_OTHER
            }
            b')' => {
                n_paren -= 1;
                TK_OTHER
            }
            c if is_id_char(c) => {
                let mut n_id = 1;
                while is_id_char(at(z, i + n_id)) {
                    n_id += 1;
                }
                let word = &z[i..i + n_id];
                let is = |kw: &[u8]| {
                    n_id == kw.len() && strnicmp(Some(word), Some(kw), kw.len() as i32) == 0
                };
                let token = match c {
                    b'c' | b'C' if is(b"create") => TK_CREATE,
                    b't' | b'T' if is(b"trigger") => TK_TRIGGER,
                    b't' | b'T' if is(b"temp") || is(b"temporary") => TK_TEMP,
                    b'e' | b'E' if is(b"end") => TK_END,
                    b'e' | b'E' if is(b"explain") => TK_EXPLAIN,
                    _ => TK_OTHER,
                };
                i += n_id - 1;
                token
            }
            _ => TK_OTHER,
        };
        state = usize::from(TRANS[state][token]);
        i += 1;
    }

    if state == 0 && pending == 0 {
        return SQLITE_EMPTY;
    }
    if state == 1 {
        n_paren = 0;
    }
    (((n_paren as u32 as u64) << 32)
        | (u64::from(pending) << 16)
        | (u64::from(STATEMAP[state]) << 8)
        | u64::from(state > 1 || pending != 0)) as i64
}

/// `sqlite3_complete`: true if `sql` ends a complete SQL statement.
pub fn complete(sql: &[u8]) -> bool {
    incomplete(sql) == 0
}

/// `sqlite3_complete16`: [`complete`] for native-order UTF-16 text.
pub fn complete16(sql: &[u8]) -> bool {
    complete(&utf16_to_8(sql, Encoding::UTF16_NATIVE))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn basic() {
        assert!(complete(b"SELECT 1;"));
        assert!(!complete(b"SELECT 1"));
        assert!(!complete(b"SELECT 'abc;"));
        assert_eq!(incomplete(b""), SQLITE_EMPTY);
        assert_eq!(incomplete(b"   \n"), SQLITE_EMPTY);
        assert!(complete(
            b"CREATE TRIGGER t AFTER INSERT ON x BEGIN SELECT 1; END;"
        ));
        assert!(!complete(
            b"CREATE TRIGGER t AFTER INSERT ON x BEGIN SELECT 1;"
        ));
        let u16: Vec<u8> = "SELECT 1;"
            .encode_utf16()
            .flat_map(u16::to_ne_bytes)
            .collect();
        assert!(complete16(&u16));
    }

    #[test]
    fn incomplete_details() {
        assert_eq!(incomplete(b"SELECT ("), (1 << 32) | (1 << 8) | 1);
        assert_eq!(
            incomplete(b"SELECT 'x"),
            ((b'\'' as i64) << 16) | (1 << 8) | 1
        );
        assert_eq!(incomplete(b"/* x"), (b'/' as i64) << 16 | 1);
    }
}
