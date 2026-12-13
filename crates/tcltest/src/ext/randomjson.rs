//! `ext/misc/randomjson.c`: `random_json(SEED)` and `random_json5(SEED)`,
//! pseudo-random JSON (or JSON5) texts made from SEED, for testing.

use std::sync::Arc;

use sqlite3::connection::Connection;
use sqlite3::error::ErrorCode;
use sqlite3::sql::callback::{DETERMINISTIC, INNOCUOUS};
use sqlite3::vdbe::func::{FuncContext, FuncImpl};
use sqlite3::vdbe::mem::Mem;

/// `Prng`
struct Prng {
    x: u32,
    y: u32,
}

impl Prng {
    /// `prngSeed`
    fn new(seed: u32) -> Prng {
        Prng {
            x: seed | 1,
            y: seed,
        }
    }
    /// `prngInt`
    fn next(&mut self) -> u32 {
        self.x = (self.x >> 1) ^ (1u32.wrapping_add(!(self.x & 1)) & 0xd000_0001);
        self.y = self.y.wrapping_mul(1_103_515_245).wrapping_add(12345);
        self.x ^ self.y
    }
}

/// `azJsonAtoms`: pairs of a JSON value and its JSON5 form.
const ATOMS: &[&[u8]] = &[
    b"0",
    b"0",
    b"1",
    b"1",
    b"-1",
    b"-1",
    b"2",
    b"+2",
    b"3DDDD",
    b"3DDDD",
    b"2.5DD",
    b"2.5DD",
    b"0.75",
    b".75",
    b"-4.0e2",
    b"-4.e2",
    b"5.0e-3",
    b"+5e-3",
    b"6.DDe+0DD",
    b"6.DDe+0DD",
    b"0",
    b"0x0",
    b"512",
    b"0x200",
    b"256",
    b"+0x100",
    b"-2748",
    b"-0xabc",
    b"true",
    b"true",
    b"false",
    b"false",
    b"null",
    b"null",
    b"9.0e999",
    b"Infinity",
    b"-9.0e999",
    b"-Infinity",
    b"9.0e999",
    b"+Infinity",
    b"null",
    b"NaN",
    b"-0.0005DD",
    b"-0.0005DD",
    b"4.35e-3",
    b"+4.35e-3",
    b"\"gem\\\"hay\"",
    b"\"gem\\\"hay\"",
    b"\"icy'joy\"",
    b"'icy\\'joy\'",
    b"\"keylog\"",
    b"\"key\\\nlog\"",
    b"\"mix\\\\\\tnet\"",
    b"\"mix\\\\\\tnet\"",
    b"\"oat\\r\\n\"",
    b"\"oat\\r\\n\"",
    b"\"\\fpan\\b\"",
    b"\"\\fpan\\b\"",
    b"{}",
    b"{}",
    b"[]",
    b"[]",
    b"[]",
    b"[/*empty*/]",
    b"{}",
    b"{//empty\n}",
    b"\"ask\"",
    b"\"ask\"",
    b"\"bag\"",
    b"\"bag\"",
    b"\"can\"",
    b"\"can\"",
    b"\"day\"",
    b"\"day\"",
    b"\"end\"",
    b"'end'",
    b"\"fly\"",
    b"\"fly\"",
    b"\"\\u00XX\\u00XX\"",
    b"\"\\xXX\\xXX\"",
    b"\"y\\uXXXXz\"",
    b"\"y\\uXXXXz\"",
    b"\"\"",
    b"\"\"",
];

/// `azJsonTemplate`: pairs of a JSON container with `%` for its values
/// and its JSON5 form.
const TEMPLATES: &[&[u8]] = &[
    b"{\"a\":%,\"b\":%,\"cDD\":%}",
    b"{a:%,b:%,cDD:%}",
    b"{\"a\":%,\"b\":%,\"c\":%,\"d\":%,\"e\":%}",
    b"{a:%,b:%,c:%,d:%,e:%}",
    b"{\"a\":%,\"b\":%,\"c\":%,\"d\":%,\"\":%}",
    b"{a:%,b:%,c:%,d:%,'':%}",
    b"{\"d\":%}",
    b"{d:%}",
    b"{\"eeee\":%, \"ffff\":%}",
    b"{eeee:% /*and*/, ffff:%}",
    b"{\"$g\":%,\"_h_\":%,\"a b c d\":%}",
    b"{$g:%,_h_:%,\"a b c d\":%}",
    b"{\"x\":%,\n  \"y\":%}",
    b"{\"x\":%,\n  \"y\":%}",
    b"{\"\\u00XX\":%,\"\\uXXXX\":%}",
    b"{\"\\xXX\":%,\"\\uXXXX\":%}",
    b"{\"Z\":%}",
    b"{Z:%,}",
    b"[%]",
    b"[%,]",
    b"[%,%]",
    b"[%,%]",
    b"[%,%,%]",
    b"[%,%,%,]",
    b"[%,%,%,%]",
    b"[%,%,%,%]",
    b"[%,%,%,%,%]",
    b"[%,%,%,%,%]",
];

/// `STRSZ`
const STRSZ: usize = 10000;

/// Replace each `pat` ("XX" or "DD") of `z` with two digits of `y` in
/// `base`, lowest first.
fn fill(z: &mut [u8], pat: &[u8; 2], mut y: u32, digits: &[u8]) {
    let base = digits.len() as u32;
    let mut i = 0;
    while i + 1 < z.len() {
        if &z[i..i + 2] == pat {
            z[i] = digits[(y % base) as usize];
            y /= base;
            z[i + 1] = digits[(y % base) as usize];
            y /= base;
            i += 2;
        } else {
            i += 1;
        }
    }
}

/// `jsonExpand`: `src` with each `%` replaced by an atom or (with
/// probability 1-r/1000; never for r 0) a template; at most `STRSZ`-1
/// bytes.
fn expand(src: Option<&[u8]>, p: &mut Prng, e_type: usize, mut r: u32) -> Vec<u8> {
    let src = src.unwrap_or(b"%");
    if src.len() >= STRSZ / 10 {
        r = 0;
    }
    let mut out = Vec::new();
    for &c in src {
        if c != b'%' {
            if out.len() < STRSZ {
                out.push(c);
            }
            continue;
        }
        let z: &[u8] = if r == 0 || (r < 1000 && p.next() % 1000 <= r) {
            let k = (p.next() as usize % (ATOMS.len() / 2)) * 2 + e_type;
            ATOMS[k]
        } else {
            let k = (p.next() as usize % (TEMPLATES.len() / 2)) * 2 + e_type;
            TEMPLATES[k]
        };
        let mut z = z.to_vec();
        let has = |z: &[u8], pat: &[u8]| z.windows(2).any(|w| w == pat);
        if has(&z, b"XX") {
            let mut y = p.next();
            if y & 0xff == (y >> 8) & 0xff {
                y = y.wrapping_add(0x100);
            }
            while y & 0xff == (y >> 16) & 0xff || (y >> 8) & 0xff == (y >> 16) & 0xff {
                y = y.wrapping_add(0x10000);
            }
            fill(&mut z, b"XX", y, b"0123456789abcdef");
        } else if has(&z, b"DD") {
            let y = p.next();
            fill(&mut z, b"DD", y, b"0123456789");
        }
        if out.len() + z.len() < STRSZ {
            out.extend_from_slice(&z);
        }
    }
    out.truncate(STRSZ - 1);
    out
}

/// `randJsonFunc`
fn rand_json(ctx: &mut FuncContext<'_>, args: &mut [Mem], e_type: usize) {
    let seed = args[0].int_value() as i32 as u32;
    let mut p = Prng::new(seed);
    let z = expand(None, &mut p, e_type, 1000);
    let z = expand(Some(&z), &mut p, e_type, 1000);
    let z = expand(Some(&z), &mut p, e_type, 100);
    let z = expand(Some(&z), &mut p, e_type, 0);
    ctx.result_text(&z);
}

/// `sqlite3_randomjson_init`
pub(super) fn init(db: &mut Connection) -> ErrorCode {
    let flags = 1 | INNOCUOUS | DETERMINISTIC;
    for (name, e) in [("random_json", 0usize), ("random_json5", 1)] {
        let f = FuncImpl::Scalar(Arc::new(
            move |ctx: &mut FuncContext<'_>, args: &mut [Mem]| rand_json(ctx, args, e),
        ));
        if let Err(rc) = db.create_function(name, 1, flags, f, false) {
            return rc;
        }
    }
    ErrorCode::OK
}
