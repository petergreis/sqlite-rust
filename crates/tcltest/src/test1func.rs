//! The SQL functions of testfixture's "sqlite3_create_function DB"
//! (`test_create_function` in `src/test1.c`), the twin of
//! `tools/tcltest/test1func.c` (which leaves out `inttoptr()` too).

use std::cell::Cell;
use std::sync::Arc;

use sqlite3::connection::Connection;
use sqlite3::error::ErrorCode;
use sqlite3::sql::callback::DETERMINISTIC;
use sqlite3::utf::Encoding;
use sqlite3::vdbe::func::{ConnFnResult, FuncContext, FuncImpl};
use sqlite3::vdbe::mem::{datatype, Mem};

thread_local! {
    /// `nondeterministicFunction`'s `static int cnt`.
    static COUNTER: Cell<i32> = const { Cell::new(0) };
}

/// Start the counter again (a new server process).
pub(crate) fn reset() {
    COUNTER.with(|c| c.set(0));
}

/// `SQLITE_UTF8`, `SQLITE_UTF16` and `SQLITE_ANY`.
const UTF8: u32 = 1;
const UTF16: u32 = 4;
const ANY: u32 = 5;

/// `x_coalesce()`: the first argument that is not NULL, as text.
fn x_coalesce(ctx: &mut FuncContext<'_>, args: &mut [Mem]) {
    for a in args.iter_mut() {
        if a.value_type() != datatype::NULL {
            let n = a.value_bytes(Encoding::Utf8) as usize;
            let z = a.value_text(Encoding::Utf8).unwrap_or_default();
            let z = z[..n.min(z.len())].to_vec();
            ctx.result_text(&z);
            break;
        }
    }
}

/// `hex8()`: the hex of the argument's UTF-8 bytes (at most 98).
fn hex8(ctx: &mut FuncContext<'_>, args: &mut [Mem]) {
    let z = args[0].value_text(Encoding::Utf8).unwrap_or_default();
    let mut out = String::new();
    for &c in z.iter().take(98).take_while(|&&c| c != 0) {
        out.push_str(&format!("{c:02x}"));
    }
    ctx.result_text(out.as_bytes());
}

/// `hex16()`: the low bytes of the argument's UTF-16 units (at most 96),
/// as four hex digits each.
fn hex16(ctx: &mut FuncContext<'_>, args: &mut [Mem]) {
    let z = args[0]
        .value_text(Encoding::UTF16_NATIVE)
        .unwrap_or_default();
    let mut out = String::new();
    let units = z.chunks_exact(2).map(|u| u16::from_ne_bytes([u[0], u[1]]));
    for u in units.take(96).take_while(|&u| u != 0) {
        out.push_str(&format!("{:04x}", u & 0xff));
    }
    ctx.result_text(out.as_bytes());
}

/// `tkt2213func()`: the argument's text, after checking that asking for it
/// three times gives the same buffer.
fn tkt2213(ctx: &mut FuncContext<'_>, args: &mut [Mem]) {
    let n = args[0].value_bytes(Encoding::Utf8) as usize;
    let mut p = [0usize; 3];
    for x in &mut p {
        *x = args[0]
            .value_text(Encoding::Utf8)
            .map_or(0, |z| z.as_ptr() as usize);
    }
    if p[0] != p[1] || p[1] != p[2] {
        ctx.result_error(b"tkt2213 is not fixed");
    } else if n == 0 {
        // C copies into sqlite3_malloc(0), which is NULL.
        ctx.result_null();
    } else {
        let z = args[0].value_text(Encoding::Utf8).unwrap_or_default()[..n].to_vec();
        ctx.result_text(&z);
    }
}

/// The buffer `sqlite3_value_text()`, `_text16()` or `_blob()` gives
/// (`cmd`), as an address; `None` for another command.
fn ptr_of(v: &mut Mem, cmd: &[u8]) -> Option<usize> {
    let p = match cmd {
        b"text" => v.value_text(Encoding::Utf8),
        b"text16" => v.value_text(Encoding::UTF16_NATIVE),
        b"blob" => v.value_blob(),
        _ => return None,
    };
    Some(p.map_or(0, |z| z.as_ptr() as usize))
}

/// `pointer_change(X, A, B, C)`: whether the buffer of X that A gives
/// moves once B and then C are applied.
fn pointer_change(ctx: &mut FuncContext<'_>, args: &mut [Mem]) {
    if args.len() != 4 {
        return;
    }
    let cmd = |m: &mut Mem| m.value_text(Encoding::Utf8).map(<[u8]>::to_vec);
    let (Some(c1), Some(c2), Some(c3)) = (cmd(&mut args[1]), cmd(&mut args[2]), cmd(&mut args[3]))
    else {
        return;
    };
    let Some(p1) = ptr_of(&mut args[0], &c1) else {
        return;
    };
    match &c2[..] {
        b"bytes" => {
            args[0].value_bytes(Encoding::Utf8);
        }
        b"bytes16" => {
            args[0].value_bytes(Encoding::UTF16_NATIVE);
        }
        b"noop" => {}
        _ => return,
    }
    let Some(p2) = ptr_of(&mut args[0], &c3) else {
        return;
    };
    ctx.result_int(i64::from(p1 != p2));
}

/// `counter1()` and `counter2()`: 0, 1, 2, ... (shared).
fn counter(ctx: &mut FuncContext<'_>, _args: &mut [Mem]) {
    let n = COUNTER.with(|c| {
        let n = c.get();
        c.set(n.wrapping_add(1));
        n
    });
    ctx.result_int(i64::from(n));
}

/// `intreal()`: the argument as an integer that claims to be a real.
fn intreal(ctx: &mut FuncContext<'_>, args: &mut [Mem]) {
    ctx.result_int(args[0].int_value());
    ctx.result_intreal();
}

/// `add_text_type()`, `add_int_type()`, `add_real_type()`: the argument,
/// after asking for it as text, an integer or a real.
fn add_type(kind: u8) -> FuncImpl {
    FuncImpl::Scalar(Arc::new(
        move |ctx: &mut FuncContext<'_>, args: &mut [Mem]| {
            match kind {
                b't' => {
                    args[0].value_text(Encoding::Utf8);
                }
                b'i' => {
                    args[0].int_value();
                }
                _ => {
                    args[0].real_value();
                }
            }
            ctx.result_value(&args[0]);
        },
    ))
}

/// C's `strtod(z, 0)`: the longest prefix of `z` (after white space) that
/// is a number, or 0.
fn c_strtod(z: &[u8]) -> f64 {
    let mut i = 0;
    while i < z.len() && matches!(z[i], b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r') {
        i += 1;
    }
    let start = i;
    if i < z.len() && matches!(z[i], b'+' | b'-') {
        i += 1;
    }
    let neg = start < i && z[start] == b'-';
    let rest = &z[i..];
    let lower: Vec<u8> = rest.iter().take(8).map(u8::to_ascii_lowercase).collect();
    let signed = |v: f64| if neg { -v } else { v };
    if lower.starts_with(b"inf") {
        return signed(f64::INFINITY);
    }
    if lower.starts_with(b"nan") {
        return signed(f64::NAN);
    }
    if lower.starts_with(b"0x") {
        // A hexadecimal float: digits, a point, a binary exponent.
        let mut j = 2;
        let (mut m, mut e, mut any, mut dot) = (0f64, 0i32, false, false);
        while j < rest.len() {
            let c = rest[j];
            if c == b'.' && !dot {
                dot = true;
            } else if let Some(d) = (c as char).to_digit(16) {
                m = m * 16.0 + f64::from(d);
                any = true;
                if dot {
                    e -= 4;
                }
            } else {
                break;
            }
            j += 1;
        }
        if !any {
            return signed(0.0);
        }
        if j < rest.len() && matches!(rest[j], b'p' | b'P') {
            let mut k = j + 1;
            let eneg = k < rest.len() && rest[k] == b'-';
            if k < rest.len() && matches!(rest[k], b'+' | b'-') {
                k += 1;
            }
            let d0 = k;
            let mut x = 0i32;
            while k < rest.len() && rest[k].is_ascii_digit() {
                x = x
                    .saturating_mul(10)
                    .saturating_add(i32::from(rest[k] - b'0'));
                k += 1;
            }
            if k > d0 {
                e = e.saturating_add(if eneg { -x } else { x });
            }
        }
        return signed(m * 2f64.powi(e));
    }
    // A decimal number: digits, a point, digits, an exponent.
    let mut j = 0;
    let mut n_digit = 0;
    while j < rest.len() && rest[j].is_ascii_digit() {
        j += 1;
        n_digit += 1;
    }
    if j < rest.len() && rest[j] == b'.' {
        j += 1;
        while j < rest.len() && rest[j].is_ascii_digit() {
            j += 1;
            n_digit += 1;
        }
    }
    if n_digit == 0 {
        return 0.0;
    }
    if j < rest.len() && matches!(rest[j], b'e' | b'E') {
        let mut k = j + 1;
        if k < rest.len() && matches!(rest[k], b'+' | b'-') {
            k += 1;
        }
        if k < rest.len() && rest[k].is_ascii_digit() {
            while k < rest.len() && rest[k].is_ascii_digit() {
                k += 1;
            }
            j = k;
        }
    }
    let mut t = std::str::from_utf8(&rest[..j]).unwrap_or("0").to_string();
    if t.ends_with('.') {
        t.push('0');
    }
    if t.starts_with('.') {
        t.insert(0, '0');
    }
    signed(t.parse::<f64>().unwrap_or(0.0))
}

/// `strtod()`: the C library's conversion of the argument.
fn strtod(ctx: &mut FuncContext<'_>, args: &mut [Mem]) {
    if let Some(z) = args[0].value_text(Encoding::Utf8).map(<[u8]>::to_vec) {
        ctx.result_double(c_strtod(&z));
    }
}

/// C's `sprintf("%#+.*e", n, r)`.
fn c_fmt_e(r: f64, n: usize) -> String {
    let sign = if r.is_sign_negative() { '-' } else { '+' };
    if r.is_nan() {
        return format!("{sign}nan");
    }
    if r.is_infinite() {
        return format!("{sign}inf");
    }
    let s = format!("{:.*e}", n, r.abs());
    let (m, e) = s.split_once('e').unwrap_or((&s, "0"));
    let e: i32 = e.parse().unwrap_or(0);
    let es = if e < 0 { '-' } else { '+' };
    format!("{sign}{m}e{es}{:02}", e.unsigned_abs())
}

/// `dtostr(X ?,N?)`: X by the C library's `%e`, with N digits (26).
fn dtostr(ctx: &mut FuncContext<'_>, args: &mut [Mem]) {
    let r = args[0].real_value();
    let n = if args.len() >= 2 {
        args[1].int_value() as i32
    } else {
        26
    };
    let n = n.clamp(1, 350) as usize;
    ctx.result_text(c_fmt_e(r, n).as_bytes());
}

/// `x_sqlite_exec()`: run the argument with `sqlite3_exec` on the same
/// connection; the values of the rows, separated by spaces.
fn x_sqlite_exec(db: &mut Connection, args: &mut [Mem]) -> ConnFnResult {
    let sql = args[0]
        .value_text(Encoding::Utf8)
        .map(<[u8]>::to_vec)
        .unwrap_or_default();
    let mut out: Option<Vec<u8>> = None;
    let mut cb = |vals: &[Option<Vec<u8>>], _names: &[Vec<u8>]| {
        for v in vals {
            let o = out.get_or_insert_with(Vec::new);
            if !o.is_empty() {
                o.push(b' ');
            }
            o.extend_from_slice(v.as_deref().unwrap_or(b"NULL"));
        }
        true
    };
    let _ = db.exec(&sql, Some(&mut cb));
    Ok(out.map_or_else(Mem::null, |z| Mem::from_text(&z, Encoding::Utf8)))
}

/// `test_create_function`: register them all; the first failure's code.
pub(crate) fn register(db: &mut Connection) -> ErrorCode {
    type F = fn(&mut FuncContext<'_>, &mut [Mem]);
    let sc = |f: F| FuncImpl::Scalar(Arc::new(f));
    let funcs: Vec<(&str, i32, u32, FuncImpl)> = vec![
        ("x_coalesce", -1, UTF8, sc(x_coalesce)),
        ("hex8", 1, UTF8 | DETERMINISTIC, sc(hex8)),
        ("hex16", 1, UTF16 | DETERMINISTIC, sc(hex16)),
        ("tkt2213func", 1, ANY, sc(tkt2213)),
        ("pointer_change", 4, ANY, sc(pointer_change)),
        ("counter1", -1, UTF8, sc(counter)),
        ("counter2", -1, UTF8 | DETERMINISTIC, sc(counter)),
        ("intreal", 1, UTF8, sc(intreal)),
        ("add_text_type", 1, UTF8, add_type(b't')),
        ("add_int_type", 1, UTF8, add_type(b'i')),
        ("add_real_type", 1, UTF8, add_type(b'r')),
        ("strtod", 1, UTF8, sc(strtod)),
        ("dtostr", 1, UTF8, sc(dtostr)),
        ("dtostr", 2, UTF8, sc(dtostr)),
    ];
    for (name, n, flags, f) in funcs {
        if let Err(rc) = db.create_function(name, n, flags, f, false) {
            return rc;
        }
    }
    db.create_connection_function_flags(
        "x_sqlite_exec",
        1,
        UTF16,
        FuncImpl::Connection(Arc::new(x_sqlite_exec)),
    )
}
