//! The FTS3 tokenizer interface (`fts3_tokenizer.h`) and the built-in
//! tokenizers: `simple` (`fts3_tokenizer1.c`), `porter` (`fts3_porter.c`)
//! and `unicode61` (`fts3_unicode.c`).

use crate::error::ErrorCode;

use super::unicode;

/// A token (`xNext`'s outputs): its text, the byte range of the input it
/// came from, and its position.
#[derive(Debug, Clone, Copy)]
pub struct Token<'t> {
    /// `*ppToken`, `*pnBytes`
    pub text: &'t [u8],
    /// `*piStartOffset`
    pub start: i32,
    /// `*piEndOffset`
    pub end: i32,
    /// `*piPosition`
    pub pos: i32,
}

/// `sqlite3_tokenizer_module`: makes tokenizers.
pub trait TokenizerModule: Send + Sync {
    /// `iVersion` (1 if the tokenizers have `xLanguageid`).
    fn version(&self) -> i32 {
        0
    }

    /// `xCreate`, with the arguments that follow the tokenizer's name.
    fn create(&self, args: &[Vec<u8>]) -> Result<Box<dyn Tokenizer>, ErrorCode>;
}

/// `sqlite3_tokenizer`
pub trait Tokenizer: Send + Sync {
    /// `xOpen`: a cursor on `input`.
    fn open<'a>(&'a self, input: &'a [u8]) -> Result<Box<dyn TokenCursor + 'a>, ErrorCode>;
}

/// `sqlite3_tokenizer_cursor`
pub trait TokenCursor {
    /// `xNext`: the next token, `None` at the end (`SQLITE_DONE`).
    fn next(&mut self) -> Result<Option<Token<'_>>, ErrorCode>;

    /// `xLanguageid` (only for modules of version 1).
    fn language(&mut self, _langid: i32) -> ErrorCode {
        ErrorCode::OK
    }
}

/// `sqlite3Fts3OpenTokenizer`: a cursor on `input`, with the language set
/// for a module of version 1.
pub fn open_tokenizer<'a>(
    module: &dyn TokenizerModule,
    tok: &'a dyn Tokenizer,
    langid: i32,
    input: &'a [u8],
) -> Result<Box<dyn TokenCursor + 'a>, ErrorCode> {
    let mut c = tok.open(input)?;
    if module.version() >= 1 {
        let rc = c.language(langid);
        if rc != ErrorCode::OK {
            return Err(rc);
        }
    }
    Ok(c)
}

// ---------------------------------------------------------------------
// simple
// ---------------------------------------------------------------------

/// The `simple` tokenizer module.
#[derive(Debug)]
pub struct SimpleModule;

struct Simple {
    /// `delim`: the delimiter characters (ASCII only).
    delim: [bool; 128],
}

impl TokenizerModule for SimpleModule {
    /// `simpleCreate`: the second argument, if any, lists the delimiters.
    fn create(&self, args: &[Vec<u8>]) -> Result<Box<dyn Tokenizer>, ErrorCode> {
        let mut t = Simple {
            delim: [false; 128],
        };
        if args.len() > 1 {
            for &ch in cstr(&args[1]) {
                if ch >= 0x80 {
                    return Err(ErrorCode::ERROR);
                }
                t.delim[ch as usize] = true;
            }
        } else {
            for i in 1..0x80u8 {
                t.delim[i as usize] = !i.is_ascii_alphanumeric();
            }
        }
        Ok(Box::new(t))
    }
}

/// The bytes of a C string: up to the first NUL.
fn cstr(z: &[u8]) -> &[u8] {
    &z[..z.iter().position(|&c| c == 0).unwrap_or(z.len())]
}

struct SimpleCursor<'a> {
    t: &'a Simple,
    input: &'a [u8],
    off: usize,
    token: i32,
    buf: Vec<u8>,
}

impl Tokenizer for Simple {
    fn open<'a>(&'a self, input: &'a [u8]) -> Result<Box<dyn TokenCursor + 'a>, ErrorCode> {
        Ok(Box::new(SimpleCursor {
            t: self,
            input,
            off: 0,
            token: 0,
            buf: Vec::new(),
        }))
    }
}

impl SimpleCursor<'_> {
    /// `simpleDelim`
    fn delim(&self, c: u8) -> bool {
        c < 0x80 && self.t.delim[c as usize]
    }
}

impl TokenCursor for SimpleCursor<'_> {
    /// `simpleNext`
    fn next(&mut self) -> Result<Option<Token<'_>>, ErrorCode> {
        let n = self.input.len();
        while self.off < n {
            while self.off < n && self.delim(self.input[self.off]) {
                self.off += 1;
            }
            let start = self.off;
            while self.off < n && !self.delim(self.input[self.off]) {
                self.off += 1;
            }
            if self.off > start {
                self.buf.clear();
                self.buf.extend(
                    self.input[start..self.off]
                        .iter()
                        .map(u8::to_ascii_lowercase),
                );
                let pos = self.token;
                self.token += 1;
                return Ok(Some(Token {
                    text: &self.buf,
                    start: start as i32,
                    end: self.off as i32,
                    pos,
                }));
            }
        }
        Ok(None)
    }
}

// ---------------------------------------------------------------------
// porter
// ---------------------------------------------------------------------

/// The `porter` tokenizer module.
#[derive(Debug)]
pub struct PorterModule;

struct Porter;

impl TokenizerModule for PorterModule {
    fn create(&self, _args: &[Vec<u8>]) -> Result<Box<dyn Tokenizer>, ErrorCode> {
        Ok(Box::new(Porter))
    }
}

impl Tokenizer for Porter {
    fn open<'a>(&'a self, input: &'a [u8]) -> Result<Box<dyn TokenCursor + 'a>, ErrorCode> {
        Ok(Box::new(PorterCursor {
            input,
            off: 0,
            token: 0,
            buf: Vec::new(),
        }))
    }
}

struct PorterCursor<'a> {
    input: &'a [u8],
    off: usize,
    token: i32,
    buf: Vec<u8>,
}

/// `porterIdChar`, from 0x30.
const PORTER_ID_CHAR: [u8; 80] = [
    1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, // 3x
    0, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, // 4x
    1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 1, // 5x
    0, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, // 6x
    1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, // 7x
];

/// `isDelim`
fn porter_delim(c: u8) -> bool {
    c & 0x80 == 0 && (c < 0x30 || PORTER_ID_CHAR[(c - 0x30) as usize] == 0)
}

impl TokenCursor for PorterCursor<'_> {
    /// `porterNext`
    fn next(&mut self) -> Result<Option<Token<'_>>, ErrorCode> {
        let n = self.input.len();
        while self.off < n {
            while self.off < n && porter_delim(self.input[self.off]) {
                self.off += 1;
            }
            let start = self.off;
            while self.off < n && !porter_delim(self.input[self.off]) {
                self.off += 1;
            }
            if self.off > start {
                porter_stemmer(&self.input[start..self.off], &mut self.buf);
                let pos = self.token;
                self.token += 1;
                return Ok(Some(Token {
                    text: &self.buf,
                    start: start as i32,
                    end: self.off as i32,
                    pos,
                }));
            }
        }
        Ok(None)
    }
}

/// `cType`: 0 vowel, 1 consonant, 2 'y' (depends on what follows).
const C_TYPE: [u8; 26] = [
    0, 1, 1, 1, 0, 1, 1, 1, 0, 1, 1, 1, 1, 1, 0, 1, 1, 1, 1, 1, 0, 1, 1, 1, 2, 1,
];

/// The reversed word of the stemmer: a NUL-terminated string from `z`
/// within a buffer of zeros.
struct Rev {
    b: [u8; 28],
}

impl Rev {
    fn at(&self, i: usize) -> u8 {
        self.b.get(i).copied().unwrap_or(0)
    }

    /// `isConsonant`
    fn is_consonant(&self, z: usize) -> bool {
        let x = self.at(z);
        if x == 0 {
            return false;
        }
        let j = C_TYPE[(x - b'a') as usize];
        if j < 2 {
            return j == 1;
        }
        self.at(z + 1) == 0 || self.is_vowel(z + 1)
    }

    /// `isVowel`
    fn is_vowel(&self, z: usize) -> bool {
        let x = self.at(z);
        if x == 0 {
            return false;
        }
        let j = C_TYPE[(x - b'a') as usize];
        if j < 2 {
            return j == 0;
        }
        self.is_consonant(z + 1)
    }

    fn skip_vowels(&self, mut z: usize) -> usize {
        while self.is_vowel(z) {
            z += 1;
        }
        z
    }

    fn skip_consonants(&self, mut z: usize) -> usize {
        while self.is_consonant(z) {
            z += 1;
        }
        z
    }

    /// `m_gt_0`
    fn m_gt_0(&self, z: usize) -> bool {
        let z = self.skip_vowels(z);
        if self.at(z) == 0 {
            return false;
        }
        let z = self.skip_consonants(z);
        self.at(z) != 0
    }

    /// `m_eq_1`
    fn m_eq_1(&self, z: usize) -> bool {
        let z = self.skip_vowels(z);
        if self.at(z) == 0 {
            return false;
        }
        let z = self.skip_consonants(z);
        if self.at(z) == 0 {
            return false;
        }
        let z = self.skip_vowels(z);
        if self.at(z) == 0 {
            return true;
        }
        let z = self.skip_consonants(z);
        self.at(z) == 0
    }

    /// `m_gt_1`
    fn m_gt_1(&self, z: usize) -> bool {
        let z = self.skip_vowels(z);
        if self.at(z) == 0 {
            return false;
        }
        let z = self.skip_consonants(z);
        if self.at(z) == 0 {
            return false;
        }
        let z = self.skip_vowels(z);
        if self.at(z) == 0 {
            return false;
        }
        let z = self.skip_consonants(z);
        self.at(z) != 0
    }

    /// `hasVowel`
    fn has_vowel(&self, z: usize) -> bool {
        let z = self.skip_consonants(z);
        self.at(z) != 0
    }

    /// `doubleConsonant`
    fn double_consonant(&self, z: usize) -> bool {
        self.is_consonant(z) && self.at(z) == self.at(z + 1)
    }

    /// `star_oh`
    fn star_oh(&self, z: usize) -> bool {
        self.is_consonant(z)
            && !matches!(self.at(z), b'w' | b'x' | b'y')
            && self.is_vowel(z + 1)
            && self.is_consonant(z + 2)
    }

    /// `stem`: if the (reversed) word starts with `from`, and `cond` holds
    /// after it, replace it with `to`.  True if `from` matched.
    fn stem(
        &mut self,
        pz: &mut usize,
        from: &[u8],
        to: &[u8],
        cond: Option<fn(&Rev, usize) -> bool>,
    ) -> bool {
        let mut z = *pz;
        for &c in from {
            if self.at(z) != c {
                return false;
            }
            z += 1;
        }
        if let Some(f) = cond {
            if !f(self, z) {
                return true;
            }
        }
        for &c in to {
            z -= 1;
            self.b[z] = c;
        }
        *pz = z;
        true
    }
}

/// `copy_stemmer`: the word in lower case, shortened if long.
fn copy_stemmer(input: &[u8], out: &mut Vec<u8>) {
    out.clear();
    let mut has_digit = false;
    for &c in input {
        if c.is_ascii_uppercase() {
            out.push(c.to_ascii_lowercase());
        } else {
            if c.is_ascii_digit() {
                has_digit = true;
            }
            out.push(c);
        }
    }
    let mx = if has_digit { 3 } else { 10 };
    let n = input.len();
    if n > mx * 2 {
        let tail = out[n - mx..].to_vec();
        out.truncate(mx);
        out.extend_from_slice(&tail);
    }
}

/// `porter_stemmer`
#[allow(clippy::too_many_lines)]
fn porter_stemmer(input: &[u8], out: &mut Vec<u8>) {
    let n = input.len();
    if !(3..28 - 7).contains(&n) {
        copy_stemmer(input, out);
        return;
    }
    let mut r = Rev { b: [0; 28] };
    let mut j = 28 - 6;
    for &c in input {
        if c.is_ascii_uppercase() {
            r.b[j] = c.to_ascii_lowercase();
        } else if c.is_ascii_lowercase() {
            r.b[j] = c;
        } else {
            copy_stemmer(input, out);
            return;
        }
        j -= 1;
    }
    let mut z = j + 1;
    let m0: Option<fn(&Rev, usize) -> bool> = Some(Rev::m_gt_0);
    let m1: Option<fn(&Rev, usize) -> bool> = Some(Rev::m_gt_1);
    let hv: Option<fn(&Rev, usize) -> bool> = Some(Rev::has_vowel);

    // Step 1a
    if r.at(z) == b's'
        && !r.stem(&mut z, b"sess", b"ss", None)
        && !r.stem(&mut z, b"sei", b"i", None)
        && !r.stem(&mut z, b"ss", b"ss", None)
    {
        z += 1;
    }

    // Step 1b
    let z2 = z;
    if r.stem(&mut z, b"dee", b"ee", m0) {
    } else if (r.stem(&mut z, b"gni", b"", hv) || r.stem(&mut z, b"de", b"", hv)) && z != z2 {
        if r.stem(&mut z, b"ta", b"ate", None)
            || r.stem(&mut z, b"lb", b"ble", None)
            || r.stem(&mut z, b"zi", b"ize", None)
        {
        } else if r.double_consonant(z) && !matches!(r.at(z), b'l' | b's' | b'z') {
            z += 1;
        } else if r.m_eq_1(z) && r.star_oh(z) {
            z -= 1;
            r.b[z] = b'e';
        }
    }

    // Step 1c
    if r.at(z) == b'y' && r.has_vowel(z + 1) {
        r.b[z] = b'i';
    }

    // Step 2
    match r.at(z + 1) {
        b'a' => {
            if !r.stem(&mut z, b"lanoita", b"ate", m0) {
                r.stem(&mut z, b"lanoit", b"tion", m0);
            }
        }
        b'c' => {
            if !r.stem(&mut z, b"icne", b"ence", m0) {
                r.stem(&mut z, b"icna", b"ance", m0);
            }
        }
        b'e' => {
            r.stem(&mut z, b"rezi", b"ize", m0);
        }
        b'g' => {
            r.stem(&mut z, b"igol", b"log", m0);
        }
        b'l' => {
            if !r.stem(&mut z, b"ilb", b"ble", m0)
                && !r.stem(&mut z, b"illa", b"al", m0)
                && !r.stem(&mut z, b"iltne", b"ent", m0)
                && !r.stem(&mut z, b"ile", b"e", m0)
            {
                r.stem(&mut z, b"ilsuo", b"ous", m0);
            }
        }
        b'o' => {
            if !r.stem(&mut z, b"noitazi", b"ize", m0) && !r.stem(&mut z, b"noita", b"ate", m0) {
                r.stem(&mut z, b"rota", b"ate", m0);
            }
        }
        b's' => {
            if !r.stem(&mut z, b"msila", b"al", m0)
                && !r.stem(&mut z, b"ssenevi", b"ive", m0)
                && !r.stem(&mut z, b"ssenluf", b"ful", m0)
            {
                r.stem(&mut z, b"ssensuo", b"ous", m0);
            }
        }
        b't' if !r.stem(&mut z, b"itila", b"al", m0) && !r.stem(&mut z, b"itivi", b"ive", m0) => {
            r.stem(&mut z, b"itilib", b"ble", m0);
        }
        _ => {}
    }

    // Step 3
    match r.at(z) {
        b'e' => {
            if !r.stem(&mut z, b"etaci", b"ic", m0) && !r.stem(&mut z, b"evita", b"", m0) {
                r.stem(&mut z, b"ezila", b"al", m0);
            }
        }
        b'i' => {
            r.stem(&mut z, b"itici", b"ic", m0);
        }
        b'l' => {
            if !r.stem(&mut z, b"laci", b"ic", m0) {
                r.stem(&mut z, b"luf", b"", m0);
            }
        }
        b's' => {
            r.stem(&mut z, b"ssen", b"", m0);
        }
        _ => {}
    }

    // Step 4
    match r.at(z + 1) {
        b'a' => {
            if r.at(z) == b'l' && r.m_gt_1(z + 2) {
                z += 2;
            }
        }
        b'c' => {
            if r.at(z) == b'e'
                && r.at(z + 2) == b'n'
                && matches!(r.at(z + 3), b'a' | b'e')
                && r.m_gt_1(z + 4)
            {
                z += 4;
            }
        }
        b'e' => {
            if r.at(z) == b'r' && r.m_gt_1(z + 2) {
                z += 2;
            }
        }
        b'i' => {
            if r.at(z) == b'c' && r.m_gt_1(z + 2) {
                z += 2;
            }
        }
        b'l' => {
            if r.at(z) == b'e'
                && r.at(z + 2) == b'b'
                && matches!(r.at(z + 3), b'a' | b'i')
                && r.m_gt_1(z + 4)
            {
                z += 4;
            }
        }
        b'n' => {
            if r.at(z) == b't' {
                if r.at(z + 2) == b'a' {
                    if r.m_gt_1(z + 3) {
                        z += 3;
                    }
                } else if r.at(z + 2) == b'e'
                    && !r.stem(&mut z, b"tneme", b"", m1)
                    && !r.stem(&mut z, b"tnem", b"", m1)
                {
                    r.stem(&mut z, b"tne", b"", m1);
                }
            }
        }
        b'o' => {
            if r.at(z) == b'u' {
                if r.m_gt_1(z + 2) {
                    z += 2;
                }
            } else if matches!(r.at(z + 3), b's' | b't') {
                r.stem(&mut z, b"noi", b"", m1);
            }
        }
        b's' => {
            if r.at(z) == b'm' && r.at(z + 2) == b'i' && r.m_gt_1(z + 3) {
                z += 3;
            }
        }
        b't' => {
            if !r.stem(&mut z, b"eta", b"", m1) {
                r.stem(&mut z, b"iti", b"", m1);
            }
        }
        b'u' => {
            if r.at(z) == b's' && r.at(z + 2) == b'o' && r.m_gt_1(z + 3) {
                z += 3;
            }
        }
        b'v' | b'z' if r.at(z) == b'e' && r.at(z + 2) == b'i' && r.m_gt_1(z + 3) => {
            z += 3;
        }
        _ => {}
    }

    // Step 5a
    if r.at(z) == b'e' && (r.m_gt_1(z + 1) || (r.m_eq_1(z + 1) && !r.star_oh(z + 1))) {
        z += 1;
    }

    // Step 5b
    if r.m_gt_1(z) && r.at(z) == b'l' && r.at(z + 1) == b'l' {
        z += 1;
    }

    // The word, the right way round.
    out.clear();
    let mut e = z;
    while r.at(e) != 0 {
        e += 1;
    }
    out.extend(r.b[z..e].iter().rev());
}

// ---------------------------------------------------------------------
// unicode61
// ---------------------------------------------------------------------

/// The `unicode61` tokenizer module.
#[derive(Debug)]
pub struct UnicodeModule;

struct Unicode61 {
    remove_diacritic: i32,
    /// `aiException`: codepoints whose class is swapped, in order.
    exceptions: Vec<i32>,
}

/// `fts3Utf8Trans1`
const UTF8_TRANS1: [u8; 64] = [
    0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x0e, 0x0f,
    0x10, 0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17, 0x18, 0x19, 0x1a, 0x1b, 0x1c, 0x1d, 0x1e, 0x1f,
    0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x0e, 0x0f,
    0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x00, 0x01, 0x02, 0x03, 0x00, 0x01, 0x00, 0x00,
];

/// `FTS3_READ_UTF8`: the codepoint at `*i`, which moves past it.
pub(super) fn read_utf8(z: &[u8], i: &mut usize) -> u32 {
    let mut c = u32::from(z[*i]);
    *i += 1;
    if c >= 0xc0 {
        c = u32::from(UTF8_TRANS1[(c - 0xc0) as usize]);
        while *i < z.len() && z[*i] & 0xc0 == 0x80 {
            c = (c << 6) + u32::from(0x3f & z[*i]);
            *i += 1;
        }
        if c < 0x80 || (c & 0xFFFF_F800) == 0xD800 || (c & 0xFFFF_FFFE) == 0xFFFE {
            c = 0xFFFD;
        }
    }
    c
}

/// `FTS3_WRITE_UTF8`
fn write_utf8(out: &mut Vec<u8>, c: u32) {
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

impl Unicode61 {
    /// `unicodeAddExceptions`
    fn add_exceptions(&mut self, alnum: bool, z: &[u8]) {
        let mut i = 0;
        while i < z.len() {
            let c = read_utf8(z, &mut i) as i32;
            if unicode::is_alnum(c) != alnum && !unicode::is_diacritic(c) {
                let at = self.exceptions.iter().take_while(|&&e| e < c).count();
                self.exceptions.insert(at, c);
            }
        }
    }

    /// `unicodeIsException`
    fn is_exception(&self, c: i32) -> bool {
        self.exceptions.binary_search(&c).is_ok()
    }

    /// `unicodeIsAlnum`
    fn is_alnum(&self, c: i32) -> bool {
        unicode::is_alnum(c) ^ self.is_exception(c)
    }
}

impl TokenizerModule for UnicodeModule {
    /// `unicodeCreate`
    fn create(&self, args: &[Vec<u8>]) -> Result<Box<dyn Tokenizer>, ErrorCode> {
        let mut t = Unicode61 {
            remove_diacritic: 1,
            exceptions: Vec::new(),
        };
        for a in args {
            let z = cstr(a);
            match z {
                b"remove_diacritics=1" => t.remove_diacritic = 1,
                b"remove_diacritics=0" => t.remove_diacritic = 0,
                b"remove_diacritics=2" => t.remove_diacritic = 2,
                _ if z.starts_with(b"tokenchars=") => t.add_exceptions(true, &z[11..]),
                _ if z.starts_with(b"separators=") => t.add_exceptions(false, &z[11..]),
                _ => return Err(ErrorCode::ERROR),
            }
        }
        Ok(Box::new(t))
    }
}

impl Tokenizer for Unicode61 {
    fn open<'a>(&'a self, input: &'a [u8]) -> Result<Box<dyn TokenCursor + 'a>, ErrorCode> {
        Ok(Box::new(UnicodeCursor {
            t: self,
            input,
            off: 0,
            token: 0,
            buf: Vec::new(),
        }))
    }
}

struct UnicodeCursor<'a> {
    t: &'a Unicode61,
    input: &'a [u8],
    off: usize,
    token: i32,
    buf: Vec<u8>,
}

impl TokenCursor for UnicodeCursor<'_> {
    /// `unicodeNext`
    fn next(&mut self) -> Result<Option<Token<'_>>, ErrorCode> {
        let input = self.input;
        let term = input.len();
        let mut z = self.off;
        let mut start = z;
        let mut code: u32 = 0;
        // Skip the delimiters before the token.
        while z < term {
            code = read_utf8(input, &mut z);
            if self.t.is_alnum(code as i32) {
                break;
            }
            start = z;
        }
        if start >= term {
            return Ok(None);
        }
        self.buf.clear();
        let mut end;
        loop {
            end = z;
            let out = unicode::fold(code as i32, self.t.remove_diacritic);
            if out != 0 {
                write_utf8(&mut self.buf, out as u32);
            }
            if z >= term {
                break;
            }
            code = read_utf8(input, &mut z);
            if !(self.t.is_alnum(code as i32) || unicode::is_diacritic(code as i32)) {
                break;
            }
        }
        self.off = z;
        let pos = self.token;
        self.token += 1;
        Ok(Some(Token {
            text: &self.buf,
            start: start as i32,
            end: end as i32,
            pos,
        }))
    }
}

// ---------------------------------------------------------------------
// The test tokenizer of fts3_test.c
// ---------------------------------------------------------------------

/// The tokenizer of `fts3_test_tokenizer` (test builds): runs of ASCII
/// letters, folded to lower case unless the language id is odd, with
/// positions from 1; language ids of 100 and up are an error.
#[derive(Debug)]
pub struct TestModule;

#[derive(Debug)]
struct TestTokenizer;

impl TokenizerModule for TestModule {
    fn version(&self) -> i32 {
        1
    }

    fn create(&self, _args: &[Vec<u8>]) -> Result<Box<dyn Tokenizer>, ErrorCode> {
        Ok(Box::new(TestTokenizer))
    }
}

struct TestCursor<'a> {
    input: &'a [u8],
    off: usize,
    token: i32,
    buf: Vec<u8>,
    langid: i32,
}

impl Tokenizer for TestTokenizer {
    fn open<'a>(&'a self, input: &'a [u8]) -> Result<Box<dyn TokenCursor + 'a>, ErrorCode> {
        Ok(Box::new(TestCursor {
            input,
            off: 0,
            token: 0,
            buf: Vec::new(),
            langid: 0,
        }))
    }
}

impl TokenCursor for TestCursor<'_> {
    /// `testTokenizerNext`
    fn next(&mut self) -> Result<Option<Token<'_>>, ErrorCode> {
        let n = self.input.len();
        let is_tok = |c: u8| c.is_ascii_alphabetic();
        while self.off < n && !is_tok(self.input[self.off]) {
            self.off += 1;
        }
        if self.off == n {
            return Ok(None);
        }
        let start = self.off;
        while self.off < n && is_tok(self.input[self.off]) {
            self.off += 1;
        }
        let t = &self.input[start..self.off];
        self.buf.clear();
        if self.langid & 1 != 0 {
            self.buf.extend_from_slice(t);
        } else {
            self.buf.extend(t.iter().map(u8::to_ascii_lowercase));
        }
        self.token += 1;
        Ok(Some(Token {
            text: &self.buf,
            start: start as i32,
            end: self.off as i32,
            pos: self.token,
        }))
    }

    /// `testTokenizerLanguage`
    fn language(&mut self, langid: i32) -> ErrorCode {
        self.langid = langid;
        if langid >= 100 {
            ErrorCode::ERROR
        } else {
            ErrorCode::OK
        }
    }
}
