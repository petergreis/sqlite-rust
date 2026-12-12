//! `fts5_tokenize.c`: the built-in tokenizers `unicode61`, `ascii`,
//! `porter` and `trigram`.

use super::unicode;
use super::{Fts5Global, TokenFn, Tokenizer, TokenizerModule, PATTERN_GLOB, PATTERN_LIKE};
use crate::error::ErrorCode;
use crate::util::strings::str_icmp;

/// `aAsciiTokenChar`
const ASCII_TOKEN_CHAR: [u8; 128] = {
    let mut a = [0u8; 128];
    let mut i = 0;
    while i < 128 {
        let c = i as u8;
        a[i] = (c.is_ascii_digit() || c.is_ascii_alphabetic()) as u8;
        i += 1;
    }
    a
};

fn icmp(a: &[u8], b: &str) -> bool {
    str_icmp(a, b.as_bytes()) == 0
}

/// `fts5Utf8Trans1`
const UTF8_TRANS1: [u8; 64] = [
    0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x0e, 0x0f,
    0x10, 0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17, 0x18, 0x19, 0x1a, 0x1b, 0x1c, 0x1d, 0x1e, 0x1f,
    0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x0e, 0x0f,
    0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x00, 0x01, 0x02, 0x03, 0x00, 0x01, 0x00, 0x00,
];

/// `FTS5_READ_UTF8`: the character at `*i` (advanced past it), reading no
/// further than `end`.
pub(super) fn read_utf8(z: &[u8], i: &mut usize, end: usize) -> u32 {
    let mut c = u32::from(z[*i]);
    *i += 1;
    if c >= 0xc0 {
        c = u32::from(UTF8_TRANS1[(c - 0xc0) as usize]);
        while *i < end && (z[*i] & 0xc0) == 0x80 {
            c = (c << 6) + u32::from(0x3f & z[*i]);
            *i += 1;
        }
        if c < 0x80 || (c & 0xFFFF_F800) == 0xD800 || (c & 0xFFFF_FFFE) == 0xFFFE {
            c = 0xFFFD;
        }
    }
    c
}

/// `FTS5_WRITE_UTF8`
pub(super) fn write_utf8(out: &mut Vec<u8>, c: u32) {
    if c < 0x80 {
        out.push((c & 0xFF) as u8);
    } else if c < 0x800 {
        out.push(0xC0 + ((c >> 6) & 0x1F) as u8);
        out.push(0x80 + (c & 0x3F) as u8);
    } else if c < 0x10000 {
        out.push(0xE0 + ((c >> 12) & 0x0F) as u8);
        out.push(0x80 + ((c >> 6) & 0x3F) as u8);
        out.push(0x80 + (c & 0x3F) as u8);
    } else {
        out.push(0xF0 + ((c >> 18) & 0x07) as u8);
        out.push(0x80 + ((c >> 12) & 0x3F) as u8);
        out.push(0x80 + ((c >> 6) & 0x3F) as u8);
        out.push(0x80 + (c & 0x3F) as u8);
    }
}

fn done_ok(rc: ErrorCode) -> ErrorCode {
    if rc == ErrorCode::DONE {
        ErrorCode::OK
    } else {
        rc
    }
}

// ---------------------------------------------------------------------------
// ascii
// ---------------------------------------------------------------------------

/// `AsciiTokenizer`
struct AsciiTokenizer {
    token_char: [u8; 128],
}

/// The `ascii` tokenizer's module.
pub(super) struct AsciiModule;

impl TokenizerModule for AsciiModule {
    /// `fts5AsciiCreate`
    fn create(&self, _g: &Fts5Global, args: &[Vec<u8>]) -> Result<Box<dyn Tokenizer>, ErrorCode> {
        if args.len() % 2 != 0 {
            return Err(ErrorCode::ERROR);
        }
        let mut p = AsciiTokenizer {
            token_char: ASCII_TOKEN_CHAR,
        };
        for kv in args.chunks(2) {
            let b = if icmp(&kv[0], "tokenchars") {
                1
            } else if icmp(&kv[0], "separators") {
                0
            } else {
                return Err(ErrorCode::ERROR);
            };
            for &c in &kv[1] {
                if c & 0x80 == 0 {
                    p.token_char[usize::from(c)] = b;
                }
            }
        }
        Ok(Box::new(p))
    }
}

impl Tokenizer for AsciiTokenizer {
    /// `fts5AsciiTokenize`
    fn tokenize(
        &mut self,
        _flags: i32,
        text: &[u8],
        _locale: Option<&[u8]>,
        x_token: &mut TokenFn<'_>,
    ) -> ErrorCode {
        let a = &self.token_char;
        let n = text.len();
        let mut rc = ErrorCode::OK;
        let mut is = 0usize;
        let mut fold = Vec::new();
        while is < n && rc == ErrorCode::OK {
            while is < n && (text[is] & 0x80 == 0 && a[usize::from(text[is])] == 0) {
                is += 1;
            }
            if is == n {
                break;
            }
            let mut ie = is + 1;
            while ie < n && (text[ie] & 0x80 != 0 || a[usize::from(text[ie])] != 0) {
                ie += 1;
            }
            fold.clear();
            fold.extend(
                text[is..ie]
                    .iter()
                    .map(|&c| if c.is_ascii_uppercase() { c + 32 } else { c }),
            );
            rc = x_token(0, &fold, is as i32, ie as i32);
            is = ie + 1;
        }
        done_ok(rc)
    }
}

// ---------------------------------------------------------------------------
// unicode61
// ---------------------------------------------------------------------------

/// `Unicode61Tokenizer`
struct Unicode61 {
    token_char: [u8; 128],
    remove_diacritic: i32,
    exceptions: Vec<i32>,
    category: [u8; 32],
}

impl Unicode61 {
    /// `fts5UnicodeAddExceptions`
    fn add_exceptions(&mut self, z: &[u8], b_token_chars: u8) {
        let n = z.len();
        let mut i = 0;
        while i < n {
            let code = read_utf8(z, &mut i, n);
            if code < 128 {
                self.token_char[code as usize] = b_token_chars;
            } else {
                let b_token = self.category[unicode::category(code)];
                if b_token != b_token_chars && !unicode::is_diacritic(code as i32) {
                    let pos = self
                        .exceptions
                        .iter()
                        .position(|&e| e as u32 > code)
                        .unwrap_or(self.exceptions.len());
                    self.exceptions.insert(pos, code as i32);
                }
            }
        }
    }

    /// `fts5UnicodeIsException`
    fn is_exception(&self, code: i32) -> bool {
        self.exceptions.binary_search(&code).is_ok()
    }

    /// `fts5UnicodeIsAlnum`
    fn is_alnum(&self, code: u32) -> bool {
        (self.category[unicode::category(code)] ^ u8::from(self.is_exception(code as i32))) != 0
    }

    /// `unicodeSetCategories`
    fn set_categories(&mut self, z: &[u8]) -> ErrorCode {
        let mut i = 0;
        let at = |i: usize| z.get(i).copied().unwrap_or(0);
        while at(i) != 0 {
            while at(i) == b' ' || at(i) == b'\t' {
                i += 1;
            }
            if at(i) != 0 && unicode::cat_parse(&z[i..], &mut self.category) {
                return ErrorCode::ERROR;
            }
            while at(i) != b' ' && at(i) != b'\t' && at(i) != 0 {
                i += 1;
            }
        }
        unicode::ascii(&self.category, &mut self.token_char);
        ErrorCode::OK
    }
}

/// The `unicode61` tokenizer's module.
pub(super) struct Unicode61Module;

impl TokenizerModule for Unicode61Module {
    /// `fts5UnicodeCreate`
    fn create(&self, _g: &Fts5Global, args: &[Vec<u8>]) -> Result<Box<dyn Tokenizer>, ErrorCode> {
        if args.len() % 2 != 0 {
            return Err(ErrorCode::ERROR);
        }
        let mut p = Unicode61 {
            token_char: [0; 128],
            remove_diacritic: 1,
            exceptions: Vec::new(),
            category: [0; 32],
        };
        let mut z_cat: &[u8] = b"L* N* Co";
        for kv in args.chunks(2) {
            if icmp(&kv[0], "categories") {
                z_cat = &kv[1];
            }
        }
        if p.set_categories(z_cat) != ErrorCode::OK {
            return Err(ErrorCode::ERROR);
        }
        for kv in args.chunks(2) {
            let z = &kv[1];
            if icmp(&kv[0], "remove_diacritics") {
                if !matches!(z.first(), Some(b'0'..=b'2')) || z.len() > 1 {
                    return Err(ErrorCode::ERROR);
                }
                p.remove_diacritic = i32::from(z[0] - b'0');
            } else if icmp(&kv[0], "tokenchars") {
                p.add_exceptions(z, 1);
            } else if icmp(&kv[0], "separators") {
                p.add_exceptions(z, 0);
            } else if icmp(&kv[0], "categories") {
            } else {
                return Err(ErrorCode::ERROR);
            }
        }
        Ok(Box::new(p))
    }
}

impl Tokenizer for Unicode61 {
    /// `fts5UnicodeTokenize`
    fn tokenize(
        &mut self,
        _flags: i32,
        text: &[u8],
        _locale: Option<&[u8]>,
        x_token: &mut TokenFn<'_>,
    ) -> ErrorCode {
        let n = text.len();
        let mut i = 0usize;
        let mut fold: Vec<u8> = Vec::with_capacity(64);
        loop {
            fold.clear();
            let is;
            let mut ie;
            // Skip separators to the start of a token.
            loop {
                if i >= n {
                    return ErrorCode::OK;
                }
                if text[i] & 0x80 != 0 {
                    let start = i;
                    let code = read_utf8(text, &mut i, n);
                    if self.is_alnum(code) {
                        is = start;
                        let c = unicode::fold(code as i32, self.remove_diacritic);
                        if c != 0 {
                            write_utf8(&mut fold, c as u32);
                        }
                        ie = i;
                        break;
                    }
                } else {
                    if self.token_char[usize::from(text[i])] != 0 {
                        is = i;
                        let c = text[i];
                        fold.push(if c.is_ascii_uppercase() { c + 32 } else { c });
                        i += 1;
                        ie = i;
                        break;
                    }
                    i += 1;
                }
            }
            // The rest of the token.
            while i < n {
                if text[i] & 0x80 != 0 {
                    let code = read_utf8(text, &mut i, n);
                    if self.is_alnum(code) || unicode::is_diacritic(code as i32) {
                        let c = unicode::fold(code as i32, self.remove_diacritic);
                        if c != 0 {
                            write_utf8(&mut fold, c as u32);
                        }
                    } else {
                        break;
                    }
                } else if self.token_char[usize::from(text[i])] == 0 {
                    break;
                } else {
                    let c = text[i];
                    fold.push(if c.is_ascii_uppercase() { c + 32 } else { c });
                    i += 1;
                }
                ie = i;
            }
            let rc = x_token(0, &fold, is as i32, ie as i32);
            if rc != ErrorCode::OK {
                return done_ok(rc);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// porter
// ---------------------------------------------------------------------------

/// `FTS5_PORTER_MAX_TOKEN`
const PORTER_MAX_TOKEN: usize = 64;

/// `PorterTokenizer`
struct Porter {
    parent: Box<dyn Tokenizer>,
}

/// The `porter` tokenizer's module.
pub(super) struct PorterModule;

impl TokenizerModule for PorterModule {
    /// `fts5PorterCreate`
    fn create(&self, g: &Fts5Global, args: &[Vec<u8>]) -> Result<Box<dyn Tokenizer>, ErrorCode> {
        let mut args = args;
        let mut base: &[u8] = b"unicode61";
        while let Some(a) = args.first() {
            if icmp(a, "porter") {
                args = &args[1..];
            } else {
                base = a;
                break;
            }
        }
        let m = g.find_tokenizer(Some(base)).ok_or(ErrorCode::ERROR)?;
        let rest = if args.is_empty() { &[][..] } else { &args[1..] };
        let parent = m.create(g, rest)?;
        Ok(Box::new(Porter { parent }))
    }
}

fn is_vowel(c: u8, b_y_is_vowel: bool) -> bool {
    matches!(c, b'a' | b'e' | b'i' | b'o' | b'u') || (b_y_is_vowel && c == b'y')
}

/// `fts5PorterGobbleVC`
fn gobble_vc(z: &[u8], b_prev_cons: bool) -> usize {
    let n = z.len();
    let mut b_cons = b_prev_cons;
    let mut i = 0;
    while i < n {
        b_cons = !is_vowel(z[i], b_cons);
        if !b_cons {
            break;
        }
        i += 1;
    }
    i += 1;
    while i < n {
        b_cons = !is_vowel(z[i], b_cons);
        if b_cons {
            return i + 1;
        }
        i += 1;
    }
    0
}

fn m_gt0(z: &[u8]) -> bool {
    gobble_vc(z, false) != 0
}

fn m_gt1(z: &[u8]) -> bool {
    let n = gobble_vc(z, false);
    n != 0 && gobble_vc(&z[n..], true) != 0
}

fn m_eq1(z: &[u8]) -> bool {
    let n = gobble_vc(z, false);
    n != 0 && gobble_vc(&z[n..], true) == 0
}

/// `fts5Porter_Ostar`
fn ostar(z: &[u8]) -> bool {
    let last = z[z.len() - 1];
    if last == b'w' || last == b'x' || last == b'y' {
        return false;
    }
    let mut mask = 0;
    let mut b_cons = false;
    for &c in z {
        b_cons = !is_vowel(c, b_cons);
        mask = ((mask << 1) + i32::from(b_cons)) & 0x7;
    }
    mask == 0x5
}

fn m_gt1_and_s_or_t(z: &[u8]) -> bool {
    let last = z[z.len() - 1];
    (last == b's' || last == b't') && m_gt1(z)
}

/// `fts5Porter_Vowel`
fn has_vowel(z: &[u8]) -> bool {
    z.iter().enumerate().any(|(i, &c)| is_vowel(c, i > 0))
}

/// A condition of a rule on the stem.
#[derive(Clone, Copy)]
enum Cond {
    None,
    MGt0,
    MGt1,
    MGt1ST,
    Vowel,
}

fn cond(c: Cond, z: &[u8]) -> bool {
    match c {
        Cond::None => true,
        Cond::MGt0 => m_gt0(z),
        Cond::MGt1 => m_gt1(z),
        Cond::MGt1ST => m_gt1_and_s_or_t(z),
        Cond::Vowel => has_vowel(z),
    }
}

/// A rule of a step: if the word ends with `suffix` (and is longer than
/// it), and the stem meets the condition, replace the suffix.  The rules
/// are tried in order among those for the same second-to-last letter, as
/// C's `switch`; the first whose suffix matches decides, met or not.
struct Rule {
    suffix: &'static [u8],
    cond: Cond,
    out: &'static [u8],
    ret: bool,
}

const fn r(suffix: &'static [u8], cond: Cond, out: &'static [u8]) -> Rule {
    Rule {
        suffix,
        cond,
        out,
        ret: false,
    }
}

const fn rr(suffix: &'static [u8], cond: Cond, out: &'static [u8]) -> Rule {
    Rule {
        suffix,
        cond,
        out,
        ret: true,
    }
}

/// Applies a step: the return value is C's (1 for the rules marked so,
/// when applied).
fn apply(buf: &mut Vec<u8>, rules: &[(u8, &[Rule])]) -> bool {
    let n = buf.len();
    if n < 2 {
        return false;
    }
    let key = buf[n - 2];
    let Some((_, rs)) = rules.iter().find(|(k, _)| *k == key) else {
        return false;
    };
    for ru in *rs {
        let ns = ru.suffix.len();
        if n > ns && &buf[n - ns..] == ru.suffix {
            if cond(ru.cond, &buf[..n - ns]) {
                buf.truncate(n - ns);
                buf.extend_from_slice(ru.out);
                return ru.ret;
            }
            return false;
        }
    }
    false
}

use Cond::{MGt0, MGt1, MGt1ST, Vowel};

static STEP4: &[(u8, &[Rule])] = &[
    (b'a', &[r(b"al", MGt1, b"")]),
    (b'c', &[r(b"ance", MGt1, b""), r(b"ence", MGt1, b"")]),
    (b'e', &[r(b"er", MGt1, b"")]),
    (b'i', &[r(b"ic", MGt1, b"")]),
    (b'l', &[r(b"able", MGt1, b""), r(b"ible", MGt1, b"")]),
    (
        b'n',
        &[
            r(b"ant", MGt1, b""),
            r(b"ement", MGt1, b""),
            r(b"ment", MGt1, b""),
            r(b"ent", MGt1, b""),
        ],
    ),
    (b'o', &[r(b"ion", MGt1ST, b""), r(b"ou", MGt1, b"")]),
    (b's', &[r(b"ism", MGt1, b"")]),
    (b't', &[r(b"ate", MGt1, b""), r(b"iti", MGt1, b"")]),
    (b'u', &[r(b"ous", MGt1, b"")]),
    (b'v', &[r(b"ive", MGt1, b"")]),
    (b'z', &[r(b"ize", MGt1, b"")]),
];

static STEP1B2: &[(u8, &[Rule])] = &[
    (b'a', &[rr(b"at", Cond::None, b"ate")]),
    (b'b', &[rr(b"bl", Cond::None, b"ble")]),
    (b'i', &[rr(b"iz", Cond::None, b"ize")]),
];

static STEP2: &[(u8, &[Rule])] = &[
    (
        b'a',
        &[r(b"ational", MGt0, b"ate"), r(b"tional", MGt0, b"tion")],
    ),
    (
        b'c',
        &[r(b"enci", MGt0, b"ence"), r(b"anci", MGt0, b"ance")],
    ),
    (b'e', &[r(b"izer", MGt0, b"ize")]),
    (b'g', &[r(b"logi", MGt0, b"log")]),
    (
        b'l',
        &[
            r(b"bli", MGt0, b"ble"),
            r(b"alli", MGt0, b"al"),
            r(b"entli", MGt0, b"ent"),
            r(b"eli", MGt0, b"e"),
            r(b"ousli", MGt0, b"ous"),
        ],
    ),
    (
        b'o',
        &[
            r(b"ization", MGt0, b"ize"),
            r(b"ation", MGt0, b"ate"),
            r(b"ator", MGt0, b"ate"),
        ],
    ),
    (
        b's',
        &[
            r(b"alism", MGt0, b"al"),
            r(b"iveness", MGt0, b"ive"),
            r(b"fulness", MGt0, b"ful"),
            r(b"ousness", MGt0, b"ous"),
        ],
    ),
    (
        b't',
        &[
            r(b"aliti", MGt0, b"al"),
            r(b"iviti", MGt0, b"ive"),
            r(b"biliti", MGt0, b"ble"),
        ],
    ),
];

static STEP3: &[(u8, &[Rule])] = &[
    (b'a', &[r(b"ical", MGt0, b"ic")]),
    (b's', &[r(b"ness", MGt0, b"")]),
    (b't', &[r(b"icate", MGt0, b"ic"), r(b"iciti", MGt0, b"ic")]),
    (b'u', &[r(b"ful", MGt0, b"")]),
    (b'v', &[r(b"ative", MGt0, b"")]),
    (b'z', &[r(b"alize", MGt0, b"al")]),
];

static STEP1B: &[(u8, &[Rule])] = &[
    (b'e', &[r(b"eed", MGt0, b"ee"), rr(b"ed", Vowel, b"")]),
    (b'n', &[rr(b"ing", Vowel, b"")]),
];

/// `fts5PorterStep1A`
fn step1a(buf: &mut Vec<u8>) {
    let n = buf.len();
    if buf[n - 1] == b's' {
        if buf[n - 2] == b'e' {
            if (n > 4 && buf[n - 4] == b's' && buf[n - 3] == b's') || (n > 3 && buf[n - 3] == b'i')
            {
                buf.truncate(n - 2);
            } else {
                buf.truncate(n - 1);
            }
        } else if buf[n - 2] != b's' {
            buf.truncate(n - 1);
        }
    }
}

/// `fts5PorterCb`: the stem of a token.
fn porter_stem(tok: &[u8]) -> Option<Vec<u8>> {
    if tok.len() > PORTER_MAX_TOKEN || tok.len() < 3 {
        return None;
    }
    let mut b = tok.to_vec();
    step1a(&mut b);
    if apply(&mut b, STEP1B) && !apply(&mut b, STEP1B2) {
        let n = b.len();
        let c = b[n - 1];
        if !is_vowel(c, false) && c != b'l' && c != b's' && c != b'z' && n >= 2 && c == b[n - 2] {
            b.truncate(n - 1);
        } else if m_eq1(&b) && ostar(&b) {
            b.push(b'e');
        }
    }
    let n = b.len();
    if b[n - 1] == b'y' && has_vowel(&b[..n - 1]) {
        b[n - 1] = b'i';
    }
    apply(&mut b, STEP2);
    apply(&mut b, STEP3);
    apply(&mut b, STEP4);
    let n = b.len();
    if b[n - 1] == b'e' && (m_gt1(&b[..n - 1]) || (m_eq1(&b[..n - 1]) && !ostar(&b[..n - 1]))) {
        b.truncate(n - 1);
    }
    let n = b.len();
    if n > 1 && b[n - 1] == b'l' && b[n - 2] == b'l' && m_gt1(&b[..n - 1]) {
        b.truncate(n - 1);
    }
    Some(b)
}

impl Tokenizer for Porter {
    /// `fts5PorterTokenize`
    fn tokenize(
        &mut self,
        flags: i32,
        text: &[u8],
        locale: Option<&[u8]>,
        x_token: &mut TokenFn<'_>,
    ) -> ErrorCode {
        self.parent.tokenize(
            flags,
            text,
            locale,
            &mut |tflags, tok, s, e| match porter_stem(tok) {
                Some(b) => x_token(tflags, &b, s, e),
                None => x_token(tflags, tok, s, e),
            },
        )
    }
}

// ---------------------------------------------------------------------------
// trigram
// ---------------------------------------------------------------------------

/// `TrigramTokenizer`
struct Trigram {
    b_fold: bool,
    fold_param: i32,
}

/// The `trigram` tokenizer's module.
pub(super) struct TrigramModule;

impl TokenizerModule for TrigramModule {
    /// `fts5TriCreate`
    fn create(&self, _g: &Fts5Global, args: &[Vec<u8>]) -> Result<Box<dyn Tokenizer>, ErrorCode> {
        if args.len() % 2 != 0 {
            return Err(ErrorCode::ERROR);
        }
        let mut p = Trigram {
            b_fold: true,
            fold_param: 0,
        };
        for kv in args.chunks(2) {
            let z = &kv[1];
            if icmp(&kv[0], "case_sensitive") {
                if !matches!(z.first(), Some(b'0' | b'1')) || z.len() > 1 {
                    return Err(ErrorCode::ERROR);
                }
                p.b_fold = z[0] == b'0';
            } else if icmp(&kv[0], "remove_diacritics") {
                if !matches!(z.first(), Some(b'0'..=b'2')) || z.len() > 1 {
                    return Err(ErrorCode::ERROR);
                }
                p.fold_param = if z[0] != b'0' { 2 } else { 0 };
            } else {
                return Err(ErrorCode::ERROR);
            }
        }
        if p.fold_param != 0 && !p.b_fold {
            return Err(ErrorCode::ERROR);
        }
        Ok(Box::new(p))
    }
}

impl Tokenizer for Trigram {
    /// `fts5TriTokenize`
    fn tokenize(
        &mut self,
        _flags: i32,
        text: &[u8],
        _locale: Option<&[u8]>,
        x_token: &mut TokenFn<'_>,
    ) -> ErrorCode {
        let n = text.len();
        let mut i = 0usize;
        let mut out: Vec<u8> = Vec::with_capacity(32);
        let mut a_start = [0usize; 3];
        let mut code: u32;
        let fold = |c: u32| -> u32 {
            if self.b_fold {
                unicode::fold(c as i32, self.fold_param) as u32
            } else {
                c
            }
        };
        for start in &mut a_start {
            loop {
                *start = i;
                if i >= n {
                    return ErrorCode::OK;
                }
                code = fold(read_utf8(text, &mut i, n));
                if code != 0 {
                    break;
                }
            }
            write_utf8(&mut out, code);
        }
        loop {
            let mut i_next;
            loop {
                i_next = i;
                if i >= n {
                    code = 0;
                    break;
                }
                code = fold(read_utf8(text, &mut i, n));
                if code != 0 {
                    break;
                }
            }
            let rc = x_token(0, &out, a_start[0] as i32, i_next as i32);
            if code == 0 || rc != ErrorCode::OK {
                return rc;
            }
            // Drop the first character, as FTS5_SKIP_UTF8.
            let mut k = 1;
            if out[0] >= 0xc0 {
                while k < out.len() && (out[k] & 0xc0) == 0x80 {
                    k += 1;
                }
            }
            out.drain(..k);
            write_utf8(&mut out, code);
            a_start[0] = a_start[1];
            a_start[1] = a_start[2];
            a_start[2] = i_next;
        }
    }

    /// `sqlite3Fts5TokenizerPattern`
    fn pattern(&self) -> i32 {
        if self.fold_param == 0 {
            if self.b_fold {
                PATTERN_LIKE
            } else {
                PATTERN_GLOB
            }
        } else {
            0
        }
    }
}
