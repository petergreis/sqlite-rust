//! `ext/misc/regexp.c`: the SQL functions `regexp(PATTERN, STRING)` (the
//! REGEXP operator) and `regexpi()`, its caseless twin.  A pattern is
//! compiled to a small NFA whose states are run side by side over the
//! string, as C does.

use std::sync::Arc;

use sqlite3::connection::{limit, Connection};
use sqlite3::error::ErrorCode;
use sqlite3::sql::callback::{DETERMINISTIC, INNOCUOUS};
use sqlite3::utf::Encoding;
use sqlite3::vdbe::func::{FuncContext, FuncImpl};
use sqlite3::vdbe::mem::Mem;

/// `RE_EOF`
const EOF: i32 = 0;
/// `RE_START`: before the start of the input.
const START: i32 = 0xfff_ffff;

/// The opcodes (`RE_OP_*`).
mod op {
    pub const MATCH: u8 = 1;
    pub const ANY: u8 = 2;
    pub const ANYSTAR: u8 = 3;
    pub const FORK: u8 = 4;
    pub const GOTO: u8 = 5;
    pub const ACCEPT: u8 = 6;
    pub const CC_INC: u8 = 7;
    pub const CC_EXC: u8 = 8;
    pub const CC_VALUE: u8 = 9;
    pub const CC_RANGE: u8 = 10;
    pub const WORD: u8 = 11;
    pub const NOTWORD: u8 = 12;
    pub const DIGIT: u8 = 13;
    pub const NOTDIGIT: u8 = 14;
    pub const SPACE: u8 = 15;
    pub const NOTSPACE: u8 = 16;
    pub const BOUNDARY: u8 = 17;
    pub const ATSTART: u8 = 18;
}

/// `ReInput`
struct Input<'a> {
    z: &'a [u8],
    i: usize,
}

impl Input<'_> {
    /// `re_next_char`: the next character (U+FFFD for bad UTF-8), 0 at
    /// the end.
    fn next(&mut self) -> i32 {
        let z = self.z;
        let mx = z.len();
        if self.i >= mx {
            return 0;
        }
        let mut c = u32::from(z[self.i]);
        self.i += 1;
        let i = self.i;
        let cont = |k: usize| k < mx && z[k] & 0xc0 == 0x80;
        if c >= 0x80 {
            if c & 0xe0 == 0xc0 && cont(i) {
                c = (c & 0x1f) << 6 | u32::from(z[i] & 0x3f);
                self.i += 1;
                if c < 0x80 {
                    c = 0xfffd;
                }
            } else if c & 0xf0 == 0xe0 && i + 1 < mx && cont(i) && cont(i + 1) {
                c = (c & 0x0f) << 12 | u32::from(z[i] & 0x3f) << 6 | u32::from(z[i + 1] & 0x3f);
                self.i += 2;
                if c <= 0x7ff || (0xd800..=0xdfff).contains(&c) {
                    c = 0xfffd;
                }
            } else if c & 0xf8 == 0xf0 && i + 2 < mx && cont(i) && cont(i + 1) && cont(i + 2) {
                c = (c & 0x07) << 18
                    | u32::from(z[i] & 0x3f) << 12
                    | u32::from(z[i + 1] & 0x3f) << 6
                    | u32::from(z[i + 2] & 0x3f);
                self.i += 3;
                if c <= 0xffff || c > 0x10ffff {
                    c = 0xfffd;
                }
            } else {
                c = 0xfffd;
            }
        }
        c as i32
    }

    /// `re_next_char` or `re_next_char_nocase`.
    fn next_c(&mut self, nocase: bool) -> i32 {
        let c = self.next();
        if nocase && (i32::from(b'A')..=i32::from(b'Z')).contains(&c) {
            c + 32
        } else {
            c
        }
    }

    /// `rePeek`
    fn peek(&self) -> u8 {
        self.z.get(self.i).copied().unwrap_or(0)
    }
}

/// `ReCompiled`
struct Re {
    ops: Vec<u8>,
    args: Vec<i32>,
    /// `nAlloc`: the room C has, which limits growth.
    n_alloc: usize,
    /// `mxAlloc`: the complexity limit.
    mx_alloc: usize,
    nocase: bool,
    /// `zInit`: the bytes a match must start with.
    init: Vec<u8>,
    /// `zErr`
    err: Option<&'static str>,
}

fn word(c: i32) -> bool {
    u8::try_from(c).is_ok_and(|c| c.is_ascii_alphanumeric() || c == b'_')
}
fn digit(c: i32) -> bool {
    u8::try_from(c).is_ok_and(|c| c.is_ascii_digit())
}
fn space(c: i32) -> bool {
    matches!(
        u8::try_from(c),
        Ok(b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
    )
}

/// `re_add_state`
fn add(set: &mut Vec<usize>, s: usize) {
    if !set.contains(&s) {
        set.push(s);
    }
}

impl Re {
    /// `re_resize`
    fn resize(&mut self, n: usize) -> bool {
        if n > self.mx_alloc {
            self.err = Some("REGEXP pattern too big");
            return false;
        }
        self.n_alloc = n;
        true
    }

    /// `re_insert`: the index of the new op (0 if there is no room).
    fn insert(&mut self, before: usize, o: u8, arg: i32) -> usize {
        if self.n_alloc <= self.ops.len() && !self.resize(self.n_alloc * 2) {
            return 0;
        }
        self.ops.insert(before, o);
        self.args.insert(before, arg);
        before
    }

    /// `re_append`
    fn append(&mut self, o: u8, arg: i32) -> usize {
        self.insert(self.ops.len(), o, arg)
    }

    /// `re_copy`: append a copy of `n` ops from `start`.
    fn copy(&mut self, start: usize, n: usize) {
        if self.ops.len() + n >= self.n_alloc && !self.resize(self.n_alloc * 2 + n) {
            return;
        }
        let end = (start + n).min(self.ops.len());
        let ops = self.ops[start.min(end)..end].to_vec();
        let args = self.args[start.min(end)..end].to_vec();
        self.ops.extend(ops);
        self.args.extend(args);
    }

    /// `re_esc_char`: the character after a backslash.
    fn esc_char(&mut self, input: &mut Input<'_>) -> i32 {
        const ESC: &[u8] = b"afnrtv\\()*.+?[$^{|}]-";
        const TRANS: &[u8] = b"\x07\x0c\n\r\t\x0b";
        if input.i >= input.z.len() {
            return 0;
        }
        let z = &input.z[input.i..];
        let c = z[0];
        let hex = |cs: &[u8]| -> Option<i32> {
            let mut v = 0;
            for &h in cs {
                v = v * 16 + (h as char).to_digit(16)? as i32;
            }
            Some(v)
        };
        if c == b'u' && z.len() > 4 {
            if let Some(v) = hex(&z[1..5]) {
                input.i += 5;
                return v;
            }
        }
        if c == b'x' && z.len() > 2 {
            if let Some(v) = hex(&z[1..3]) {
                input.i += 3;
                return v;
            }
        }
        match ESC.iter().position(|&e| e == c) {
            Some(i) => {
                input.i += 1;
                if i < 6 {
                    i32::from(TRANS[i])
                } else {
                    i32::from(c)
                }
            }
            None => {
                self.err = Some("unknown \\ escape");
                // (C returns a plain `char`, sign-extended.)
                (c as i8) as i32
            }
        }
    }

    /// `re_subcompile_re`: alternatives separated by `|`.
    fn subcompile_re(&mut self, input: &mut Input<'_>) -> Result<(), &'static str> {
        let start = self.ops.len();
        self.subcompile_string(input)?;
        while input.peek() == b'|' {
            let end = self.ops.len();
            self.insert(start, op::FORK, (end + 2 - start) as i32);
            let goto = self.append(op::GOTO, 0);
            input.i += 1;
            self.subcompile_string(input)?;
            self.args[goto] = (self.ops.len() - goto) as i32;
        }
        Ok(())
    }

    /// `re_subcompile_string`: a sequence of elements.
    fn subcompile_string(&mut self, input: &mut Input<'_>) -> Result<(), &'static str> {
        let mut prev: Option<usize> = None;
        loop {
            let c = input.next_c(self.nocase);
            if c == 0 {
                return Ok(());
            }
            let start = self.ops.len();
            match u8::try_from(c).unwrap_or(0xff) {
                b'|' | b')' => {
                    input.i -= 1;
                    return Ok(());
                }
                b'(' => {
                    self.subcompile_re(input)?;
                    if input.peek() != b')' {
                        return Err("unmatched '('");
                    }
                    input.i += 1;
                }
                b'.' => {
                    if input.peek() == b'*' {
                        self.append(op::ANYSTAR, 0);
                        input.i += 1;
                    } else {
                        self.append(op::ANY, 0);
                    }
                }
                b'*' => {
                    let p = prev.ok_or("'*' without operand")?;
                    let n = self.ops.len();
                    self.insert(p, op::GOTO, (n - p + 1) as i32);
                    let n = self.ops.len();
                    self.append(op::FORK, p as i32 - n as i32 + 1);
                }
                b'+' => {
                    let p = prev.ok_or("'+' without operand")?;
                    let n = self.ops.len();
                    self.append(op::FORK, p as i32 - n as i32);
                }
                b'?' => {
                    let p = prev.ok_or("'?' without operand")?;
                    let n = self.ops.len();
                    self.insert(p, op::FORK, (n - p + 1) as i32);
                }
                b'$' => {
                    self.append(op::MATCH, EOF);
                }
                b'^' => {
                    self.append(op::ATSTART, 0);
                }
                b'{' => {
                    let mut p = prev.ok_or("'{m,n}' without operand")?;
                    let (mut m, mut n) = (0usize, 0usize);
                    let mut ch = input.peek();
                    while ch.is_ascii_digit() {
                        m = m * 10 + usize::from(ch - b'0');
                        if m * 2 > self.mx_alloc {
                            return Err("REGEXP pattern too big");
                        }
                        input.i += 1;
                        ch = input.peek();
                    }
                    n = n.max(m);
                    if ch == b',' {
                        input.i += 1;
                        n = 0;
                        ch = input.peek();
                        while ch.is_ascii_digit() {
                            n = n * 10 + usize::from(ch - b'0');
                            if n * 2 > self.mx_alloc {
                                return Err("REGEXP pattern too big");
                            }
                            input.i += 1;
                            ch = input.peek();
                        }
                    }
                    if ch != b'}' {
                        return Err("unmatched '{'");
                    }
                    if n < m {
                        return Err("n less than m in '{m,n}'");
                    }
                    input.i += 1;
                    let sz = self.ops.len() - p;
                    if m == 0 {
                        if n == 0 {
                            return Err("both m and n are zero in '{m,n}'");
                        }
                        self.insert(p, op::FORK, sz as i32 + 1);
                        p += 1;
                        n -= 1;
                    } else {
                        for _ in 1..m {
                            self.copy(p, sz);
                        }
                    }
                    for _ in m..n {
                        self.append(op::FORK, sz as i32 + 1);
                        self.copy(p, sz);
                    }
                    if n == 0 && m > 0 {
                        self.append(op::FORK, -(sz as i32));
                    }
                }
                b'[' => {
                    let first = self.ops.len();
                    if input.peek() == b'^' {
                        self.append(op::CC_EXC, 0);
                        input.i += 1;
                    } else {
                        self.append(op::CC_INC, 0);
                    }
                    let mut c;
                    loop {
                        c = input.next_c(self.nocase);
                        if c == 0 {
                            break;
                        }
                        if c == i32::from(b'[') && input.peek() == b':' {
                            return Err("POSIX character classes not supported");
                        }
                        if c == i32::from(b'\\') {
                            c = self.esc_char(input);
                        }
                        if input.peek() == b'-' {
                            self.append(op::CC_RANGE, c);
                            input.i += 1;
                            c = input.next_c(self.nocase);
                            if c == i32::from(b'\\') {
                                c = self.esc_char(input);
                            }
                            self.append(op::CC_RANGE, c);
                        } else {
                            self.append(op::CC_VALUE, c);
                        }
                        if input.peek() == b']' {
                            input.i += 1;
                            break;
                        }
                    }
                    if c == 0 {
                        return Err("unclosed '['");
                    }
                    if self.ops.len() > first {
                        self.args[first] = (self.ops.len() - first) as i32;
                    }
                }
                b'\\' => {
                    let special = match input.peek() {
                        b'b' => op::BOUNDARY,
                        b'd' => op::DIGIT,
                        b'D' => op::NOTDIGIT,
                        b's' => op::SPACE,
                        b'S' => op::NOTSPACE,
                        b'w' => op::WORD,
                        b'W' => op::NOTWORD,
                        _ => 0,
                    };
                    if special != 0 {
                        input.i += 1;
                        self.append(special, 0);
                    } else {
                        let c = self.esc_char(input);
                        self.append(op::MATCH, c);
                    }
                }
                _ => {
                    self.append(op::MATCH, c);
                }
            }
            prev = Some(start);
        }
    }

    /// `re_compile`
    fn compile(pattern: &[u8], mx: usize, nocase: bool) -> Result<Re, &'static str> {
        let mut re = Re {
            ops: Vec::new(),
            args: Vec::new(),
            n_alloc: 0,
            mx_alloc: mx,
            nocase,
            init: Vec::new(),
            err: None,
        };
        if !re.resize(30) {
            return Err(re.err.unwrap_or("REGEXP pattern too big"));
        }
        // (A C string: up to the first NUL.)
        let n = pattern
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(pattern.len());
        let mut z = &pattern[..n];
        if z.first() == Some(&b'^') {
            z = &z[1..];
        } else {
            re.append(op::ANYSTAR, 0);
        }
        let mut input = Input { z, i: 0 };
        re.subcompile_re(&mut input)?;
        if input.i >= input.z.len() {
            re.append(op::ACCEPT, 0);
        } else {
            return Err("unrecognized character");
        }
        if re.ops.first() == Some(&op::ANYSTAR) && !nocase {
            let mut init = Vec::new();
            let mut i = 1;
            while init.len() < 10 && re.ops.get(i) == Some(&op::MATCH) {
                let x = re.args[i] as u32;
                if x <= 0x7f {
                    init.push(x as u8);
                } else if x <= 0x7ff {
                    init.push((0xc0 | (x >> 6)) as u8);
                    init.push((0x80 | (x & 0x3f)) as u8);
                } else if x <= 0xffff {
                    init.push((0xe0 | (x >> 12)) as u8);
                    init.push((0x80 | ((x >> 6) & 0x3f)) as u8);
                    init.push((0x80 | (x & 0x3f)) as u8);
                } else {
                    break;
                }
                i += 1;
            }
            if init.last() == Some(&0) {
                init.pop();
            }
            re.init = init;
        }
        match re.err {
            Some(e) => Err(e),
            None => Ok(re),
        }
    }

    /// `re_match`: whether the pattern matches `z` (up to its first NUL).
    fn matches(&self, z: &[u8]) -> bool {
        let n = z.iter().position(|&c| c == 0).unwrap_or(z.len());
        let z = &z[..n];
        let mut input = Input { z, i: 0 };
        let mut c = START;
        if !self.init.is_empty() {
            let k = self.init.len();
            while input.i + k <= z.len() && z[input.i..input.i + k] != self.init[..] {
                input.i += 1;
            }
            if input.i + k > z.len() {
                return false;
            }
            c = START - 1;
        }
        let mut next: Vec<usize> = vec![0];
        let mut this: Vec<usize> = Vec::new();
        while c != EOF && !next.is_empty() {
            let c_prev = c;
            c = input.next_c(self.nocase);
            std::mem::swap(&mut this, &mut next);
            next.clear();
            let mut i = 0;
            while i < this.len() {
                let x = this[i];
                i += 1;
                let arg = self.args[x];
                match self.ops[x] {
                    op::MATCH => {
                        if arg == c {
                            add(&mut next, x + 1);
                        }
                    }
                    op::ATSTART => {
                        if c_prev == START {
                            add(&mut this, x + 1);
                        }
                    }
                    op::ANY => {
                        if c != 0 {
                            add(&mut next, x + 1);
                        }
                    }
                    op::WORD => {
                        if word(c) {
                            add(&mut next, x + 1);
                        }
                    }
                    op::NOTWORD => {
                        if !word(c) && c != 0 {
                            add(&mut next, x + 1);
                        }
                    }
                    op::DIGIT => {
                        if digit(c) {
                            add(&mut next, x + 1);
                        }
                    }
                    op::NOTDIGIT => {
                        if !digit(c) && c != 0 {
                            add(&mut next, x + 1);
                        }
                    }
                    op::SPACE => {
                        if space(c) {
                            add(&mut next, x + 1);
                        }
                    }
                    op::NOTSPACE => {
                        if !space(c) && c != 0 {
                            add(&mut next, x + 1);
                        }
                    }
                    op::BOUNDARY => {
                        if word(c) != word(c_prev) {
                            add(&mut this, x + 1);
                        }
                    }
                    op::ANYSTAR => {
                        add(&mut next, x);
                        add(&mut this, x + 1);
                    }
                    op::FORK => {
                        add(&mut this, (x as i32 + arg) as usize);
                        add(&mut this, x + 1);
                    }
                    op::GOTO => {
                        add(&mut this, (x as i32 + arg) as usize);
                    }
                    op::ACCEPT => return true,
                    o @ (op::CC_INC | op::CC_EXC) => {
                        if o == op::CC_EXC && c == 0 {
                            continue;
                        }
                        let n = arg;
                        let mut hit = false;
                        let mut j = 1;
                        while j > 0 && j < n {
                            let k = x + j as usize;
                            if self.ops[k] == op::CC_VALUE {
                                if self.args[k] == c {
                                    hit = true;
                                    j = -1;
                                }
                            } else if self.args[k] <= c && self.args[k + 1] >= c {
                                hit = true;
                                j = -1;
                            } else {
                                j += 1;
                            }
                            j += 1;
                        }
                        if o == op::CC_EXC {
                            hit = !hit;
                        }
                        if hit {
                            add(&mut next, (x as i32 + n) as usize);
                        }
                    }
                    _ => {}
                }
            }
        }
        next.iter().any(|&s| {
            let mut x = s;
            while self.ops[x] == op::GOTO {
                x = (x as i32 + self.args[x]) as usize;
            }
            self.ops[x] == op::ACCEPT
        })
    }
}

/// `re_sql_func`
fn regexp(ctx: &mut FuncContext<'_>, args: &mut [Mem], nocase: bool) {
    let cached = ctx.get_auxdata(0).is_some_and(|a| a.is::<Re>());
    let mut fresh = None;
    if !cached {
        let mx_len =
            ctx.db()
                .map_or(50_000, |db| db.limit(limit::LIKE_PATTERN_LENGTH)) as usize;
        let n_pattern = args[0].value_bytes(Encoding::Utf8) as usize;
        let Some(pattern) = args[0].value_text(Encoding::Utf8).map(<[u8]>::to_vec) else {
            return;
        };
        let r = if n_pattern > mx_len {
            Err("REGEXP pattern too big")
        } else {
            Re::compile(&pattern, 75 + mx_len / 2, nocase)
        };
        match r {
            Ok(re) => fresh = Some(re),
            Err(e) => {
                ctx.result_error(e.as_bytes());
                return;
            }
        }
    }
    if let Some(z) = args[1].value_text(Encoding::Utf8).map(<[u8]>::to_vec) {
        let m = match &fresh {
            Some(re) => re.matches(&z),
            None => ctx
                .get_auxdata(0)
                .and_then(|a| a.downcast_ref::<Re>())
                .is_some_and(|re| re.matches(&z)),
        };
        ctx.result_int(i64::from(m));
    }
    if let Some(re) = fresh {
        ctx.set_auxdata(0, Box::new(re));
    }
}

/// `sqlite3_regexp_init`
pub(super) fn init(db: &mut Connection) -> ErrorCode {
    let flags = 1 | INNOCUOUS | DETERMINISTIC;
    for (name, nocase) in [("regexp", false), ("regexpi", true)] {
        let f = FuncImpl::Scalar(Arc::new(
            move |ctx: &mut FuncContext<'_>, args: &mut [Mem]| regexp(ctx, args, nocase),
        ));
        if let Err(rc) = db.create_function(name, 2, flags, f, false) {
            return rc;
        }
    }
    ErrorCode::OK
}
