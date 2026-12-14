//! `ext/misc/normalize.c`: `sqlite3_normalize()`, SQL text with its
//! literals made into "?", its white space and comments taken out, and
//! its keywords and identifiers in lower case (the test command
//! `sqlite3_normalize`).  It has its own small tokenizer, ported here.

const CC_X: u8 = 0;
const CC_KYWD: u8 = 1;
const CC_ID: u8 = 2;
const CC_DIGIT: u8 = 3;
const CC_DOLLAR: u8 = 4;
const CC_VARALPHA: u8 = 5;
const CC_VARNUM: u8 = 6;
const CC_SPACE: u8 = 7;
const CC_QUOTE: u8 = 8;
const CC_QUOTE2: u8 = 9;
const CC_PIPE: u8 = 10;
const CC_MINUS: u8 = 11;
const CC_LT: u8 = 12;
const CC_GT: u8 = 13;
const CC_EQ: u8 = 14;
const CC_BANG: u8 = 15;
const CC_SLASH: u8 = 16;
const CC_LP: u8 = 17;
const CC_RP: u8 = 18;
const CC_SEMI: u8 = 19;
const CC_PLUS: u8 = 20;
const CC_STAR: u8 = 21;
const CC_PERCENT: u8 = 22;
const CC_COMMA: u8 = 23;
const CC_AND: u8 = 24;
const CC_TILDA: u8 = 25;
const CC_DOT: u8 = 26;

/// `aiClass`
const AI_CLASS: [u8; 256] = [
    27, 27, 27, 27, 27, 27, 27, 27, 27, 7, 7, 27, 7, 7, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27,
    27, 27, 27, 27, 27, 27, 27, 7, 15, 8, 5, 4, 22, 24, 8, 17, 18, 21, 20, 23, 11, 26, 16, 3, 3, 3,
    3, 3, 3, 3, 3, 3, 3, 5, 19, 12, 14, 13, 6, 5, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1,
    1, 1, 1, 1, 1, 1, 1, 0, 1, 1, 9, 27, 27, 27, 1, 8, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1,
    1, 1, 1, 1, 1, 1, 1, 1, 0, 1, 1, 27, 10, 27, 25, 27, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2,
    2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2,
    2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2,
    2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2,
    2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2,
];

/// `sqlite3CtypeMap`
const CTYPE: [u8; 256] = [
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x01, 0x01, 0x01, 0x01, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x01, 0x00, 0x80, 0x00, 0x40, 0x00, 0x00, 0x80, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x0c, 0x0c, 0x0c, 0x0c, 0x0c, 0x0c, 0x0c, 0x0c, 0x0c, 0x0c, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x0a, 0x0a, 0x0a, 0x0a, 0x0a, 0x0a, 0x02, 0x02, 0x02, 0x02, 0x02, 0x02, 0x02, 0x02, 0x02,
    0x02, 0x02, 0x02, 0x02, 0x02, 0x02, 0x02, 0x02, 0x02, 0x02, 0x02, 0x80, 0x00, 0x00, 0x00, 0x40,
    0x80, 0x2a, 0x2a, 0x2a, 0x2a, 0x2a, 0x2a, 0x22, 0x22, 0x22, 0x22, 0x22, 0x22, 0x22, 0x22, 0x22,
    0x22, 0x22, 0x22, 0x22, 0x22, 0x22, 0x22, 0x22, 0x22, 0x22, 0x22, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40,
    0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40,
    0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40,
    0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40,
    0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40,
    0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40,
    0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40,
    0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40,
];

fn is_space(c: u8) -> bool {
    CTYPE[c as usize] & 0x01 != 0
}
fn is_digit(c: u8) -> bool {
    CTYPE[c as usize] & 0x04 != 0
}
fn is_xdigit(c: u8) -> bool {
    CTYPE[c as usize] & 0x08 != 0
}
/// `IdChar`
fn id_char(c: u8) -> bool {
    CTYPE[c as usize] & 0x46 != 0
}

/// The token types normalize tells apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tk {
    Space,
    Name,
    Literal,
    Punct,
    Error,
}

/// `sqlite3GetToken` of normalize.c: the length of the token at `z[i..]`
/// (a NUL-terminated text: bytes past the end read as 0), and its type.
fn get_token(z: &[u8], start: usize) -> (usize, Tk) {
    let at = |k: usize| -> u8 { z.get(start + k).copied().unwrap_or(0) };
    let c0 = at(0);
    let mut i: usize;
    let mut c: u8;
    match AI_CLASS[c0 as usize] {
        CC_SPACE => {
            i = 1;
            while is_space(at(i)) {
                i += 1;
            }
            return (i, Tk::Space);
        }
        CC_MINUS => {
            if at(1) == b'-' {
                i = 2;
                while at(i) != 0 && at(i) != b'\n' {
                    i += 1;
                }
                return (i, Tk::Space);
            }
            return (1, Tk::Punct);
        }
        CC_LP | CC_RP | CC_SEMI | CC_PLUS | CC_STAR | CC_PERCENT | CC_COMMA | CC_AND | CC_TILDA => {
            return (1, Tk::Punct);
        }
        CC_SLASH => {
            if at(1) != b'*' || at(2) == 0 {
                return (1, Tk::Punct);
            }
            i = 3;
            c = at(2);
            loop {
                if c == b'*' && at(i) == b'/' {
                    break;
                }
                c = at(i);
                if c == 0 {
                    break;
                }
                i += 1;
            }
            if c != 0 {
                i += 1;
            }
            return (i, Tk::Space);
        }
        CC_EQ => return (1 + usize::from(at(1) == b'='), Tk::Punct),
        CC_LT => {
            return match at(1) {
                b'=' | b'>' | b'<' => (2, Tk::Punct),
                _ => (1, Tk::Punct),
            };
        }
        CC_GT => {
            return match at(1) {
                b'=' | b'>' => (2, Tk::Punct),
                _ => (1, Tk::Punct),
            };
        }
        CC_BANG => {
            return if at(1) != b'=' {
                (1, Tk::Error)
            } else {
                (2, Tk::Punct)
            };
        }
        CC_PIPE => return (if at(1) != b'|' { 1 } else { 2 }, Tk::Punct),
        CC_QUOTE => {
            let delim = c0;
            i = 1;
            loop {
                let x = at(i);
                if x == 0 {
                    c = 0;
                    break;
                }
                c = x;
                if c == delim {
                    if at(i + 1) == delim {
                        i += 1;
                    } else {
                        break;
                    }
                }
                i += 1;
            }
            return if c == b'\'' {
                (i + 1, Tk::Literal)
            } else if c != 0 {
                (i + 1, Tk::Name)
            } else {
                (i, Tk::Error)
            };
        }
        CC_DOT if !is_digit(at(1)) => return (1, Tk::Punct),
        CC_DOT | CC_DIGIT => {
            let mut t = Tk::Literal;
            if c0 == b'0' && (at(1) == b'x' || at(1) == b'X') && is_xdigit(at(2)) {
                i = 3;
                while is_xdigit(at(i)) {
                    i += 1;
                }
                return (i, t);
            }
            i = 0;
            while is_digit(at(i)) {
                i += 1;
            }
            if at(i) == b'.' {
                i += 1;
                while is_digit(at(i)) {
                    i += 1;
                }
            }
            if (at(i) == b'e' || at(i) == b'E')
                && (is_digit(at(i + 1))
                    || ((at(i + 1) == b'+' || at(i + 1) == b'-') && is_digit(at(i + 2))))
            {
                i += 2;
                while is_digit(at(i)) {
                    i += 1;
                }
            }
            while id_char(at(i)) {
                t = Tk::Error;
                i += 1;
            }
            return (i, t);
        }
        CC_QUOTE2 => {
            i = 1;
            c = c0;
            while c != b']' {
                c = at(i);
                if c == 0 {
                    break;
                }
                i += 1;
            }
            return (i, if c == b']' { Tk::Name } else { Tk::Error });
        }
        CC_VARNUM => {
            i = 1;
            while is_digit(at(i)) {
                i += 1;
            }
            return (i, Tk::Literal);
        }
        CC_DOLLAR | CC_VARALPHA => {
            let mut n = 0;
            let mut t = Tk::Literal;
            i = 1;
            loop {
                c = at(i);
                if c == 0 {
                    break;
                }
                if id_char(c) {
                    n += 1;
                } else if c == b'(' && n > 0 {
                    loop {
                        i += 1;
                        c = at(i);
                        if c == 0 || is_space(c) || c == b')' {
                            break;
                        }
                    }
                    if c == b')' {
                        i += 1;
                    } else {
                        t = Tk::Error;
                    }
                    break;
                } else if c == b':' && at(i + 1) == b':' {
                    i += 1;
                } else {
                    break;
                }
                i += 1;
            }
            if n == 0 {
                t = Tk::Error;
            }
            return (i, t);
        }
        CC_KYWD => {
            i = 1;
            while AI_CLASS[at(i) as usize] <= CC_KYWD {
                i += 1;
            }
            if id_char(at(i)) {
                // (Not a keyword: an identifier.)
                i += 1;
            } else {
                return (i, Tk::Name);
            }
        }
        CC_X => {
            if at(1) == b'\'' {
                let mut t = Tk::Literal;
                i = 2;
                while is_xdigit(at(i)) {
                    i += 1;
                }
                if at(i) != b'\'' || i % 2 != 0 {
                    t = Tk::Error;
                    while at(i) != 0 && at(i) != b'\'' {
                        i += 1;
                    }
                }
                if at(i) != 0 {
                    i += 1;
                }
                return (i, t);
            }
            i = 1;
        }
        CC_ID => i = 1,
        _ => return (1, Tk::Error),
    }
    while id_char(at(i)) {
        i += 1;
    }
    (i, Tk::Name)
}

/// `sqlite3_normalize`: `None` for SQL with a token it cannot read.
pub(crate) fn normalize(sql: &[u8]) -> Option<Vec<u8>> {
    let sql = &sql[..sql.iter().position(|&c| c == 0).unwrap_or(sql.len())];
    let mut z: Vec<u8> = Vec::with_capacity(sql.len() + 2);
    let mut i = 0;
    while i < sql.len() {
        let (n, t) = get_token(sql, i);
        match t {
            Tk::Space => {}
            Tk::Error => return None,
            Tk::Literal => z.push(b'?'),
            Tk::Punct | Tk::Name => {
                let mut literal_null = false;
                if n == 4 && sql[i..i + 4].eq_ignore_ascii_case(b"NULL") {
                    let j = z.len();
                    let keyword = (j >= 3 && &z[j - 2..j] == b"is" && !id_char(z[j - 3]))
                        || (j >= 4 && &z[j - 3..j] == b"not" && !id_char(z[j - 4]));
                    literal_null = !keyword;
                }
                if literal_null {
                    z.push(b'?');
                } else {
                    if z.last().is_some_and(|&c| id_char(c)) && id_char(sql[i]) {
                        z.push(b' ');
                    }
                    z.extend(sql[i..i + n].iter().map(|c| c.to_ascii_lowercase()));
                }
            }
        }
        i += n;
    }
    while z.last() == Some(&b' ') {
        z.pop();
    }
    if z.last().is_some_and(|&c| c != b';') {
        z.push(b';');
    }
    // "in(...)" not a SELECT becomes "in(?,?,?)".
    let mut i = 0;
    while i < z.len() {
        let Some(off) = z[i..].windows(3).position(|w| w == b"in(") else {
            break;
        };
        let zin = i + off;
        let n = zin + 3;
        i = n;
        let at = |k: usize| -> u8 { z.get(k).copied().unwrap_or(0) };
        if n > 3 && id_char(z[zin - 1]) {
            continue;
        }
        if z[zin..].starts_with(b"in(select") && !id_char(at(zin + 9)) {
            continue;
        }
        if z[zin..].starts_with(b"in(with") && !id_char(at(zin + 7)) {
            continue;
        }
        let mut n_paren = 1;
        let mut k = 0;
        while n + k < z.len() {
            if z[n + k] == b'(' {
                n_paren += 1;
            }
            if z[n + k] == b')' {
                n_paren -= 1;
                if n_paren == 0 {
                    break;
                }
            }
            k += 1;
        }
        z.splice(n..n + k, b"?,?,?".iter().copied());
    }
    Some(z)
}
