//! `ext/misc/totype.c`: `tointeger(X)` and `toreal(X)`, X as an integer
//! or a real when that is exact (or an 8-byte blob holding one), else NULL.

use std::sync::Arc;

use sqlite3::connection::Connection;
use sqlite3::error::ErrorCode;
use sqlite3::sql::callback::{DETERMINISTIC, INNOCUOUS};
use sqlite3::utf::Encoding;
use sqlite3::vdbe::func::{FuncContext, FuncImpl};
use sqlite3::vdbe::mem::{datatype, Mem};

/// `totypeIsspace`
fn is_space(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r')
}

/// The byte at `i` (C reads the terminating NUL past the end).
fn at(z: &[u8], i: usize) -> u8 {
    z.get(i).copied().unwrap_or(0)
}

/// `totypeCompare2pow63`
fn compare_2pow63(z: &[u8]) -> i32 {
    let pow63 = b"922337203685477580";
    let mut c = 0;
    let mut i = 0;
    while c == 0 && i < 18 {
        c = (i32::from(at(z, i)) - i32::from(pow63[i])) * 10;
        i += 1;
    }
    if c == 0 {
        c = i32::from(at(z, 18)) - i32::from(b'8');
    }
    c
}

/// `totypeAtoi64`: 0 and the value if `z` is an integer that fits, 1 if
/// not, 2 for 9223372036854775808 (the value is then the smallest).
fn atoi64(z: &[u8]) -> (i32, i64) {
    let end = z.len();
    let mut p = 0;
    while p < end && is_space(z[p]) {
        p += 1;
    }
    let mut neg = false;
    if p < end {
        if z[p] == b'-' {
            neg = true;
            p += 1;
        } else if z[p] == b'+' {
            p += 1;
        }
    }
    let start = p;
    while p < end && z[p] == b'0' {
        p += 1;
    }
    let mut u: u64 = 0;
    let mut i = 0;
    let mut c = 0u8;
    while p + i < end {
        c = z[p + i];
        if !c.is_ascii_digit() {
            break;
        }
        u = u.wrapping_mul(10).wrapping_add(u64::from(c - b'0'));
        i += 1;
    }
    let v = if u > i64::MAX as u64 {
        i64::MIN
    } else if neg {
        -(u as i64)
    } else {
        u as i64
    };
    if (c != 0 && p + i < end) || (i == 0 && start == p) || i > 19 {
        (1, v)
    } else if i < 19 {
        (0, v)
    } else {
        match compare_2pow63(&z[p..]) {
            c if c < 0 => (0, v),
            c if c > 0 => (1, v),
            _ => (if neg { 0 } else { 2 }, v),
        }
    }
}

/// `totypeAtoF`: the value, and whether all of `z` is a number.
fn atof(z: &[u8]) -> (bool, f64) {
    const MAX: i64 = i64::MAX;
    let end = z.len();
    let mut p = 0;
    let mut sign = 1;
    let mut s: i64 = 0;
    let mut d: i32 = 0;
    let mut esign = 1;
    let mut e: i32 = 0;
    let mut e_valid = true;
    let mut n_digits = 0;
    let digit = |p: usize| p < end && z[p].is_ascii_digit();
    while p < end && is_space(z[p]) {
        p += 1;
    }
    if p >= end {
        return (false, 0.0);
    }
    'calc: {
        if z[p] == b'-' {
            sign = -1;
            p += 1;
        } else if z[p] == b'+' {
            p += 1;
        }
        while p < end && z[p] == b'0' {
            p += 1;
            n_digits += 1;
        }
        while digit(p) && s < (MAX - 9) / 10 {
            s = s * 10 + i64::from(z[p] - b'0');
            p += 1;
            n_digits += 1;
        }
        while digit(p) {
            p += 1;
            n_digits += 1;
            d += 1;
        }
        if p >= end {
            break 'calc;
        }
        if z[p] == b'.' {
            p += 1;
            while digit(p) && s < (MAX - 9) / 10 {
                s = s * 10 + i64::from(z[p] - b'0');
                p += 1;
                n_digits += 1;
                d -= 1;
            }
            while digit(p) {
                p += 1;
                n_digits += 1;
            }
        }
        if p >= end {
            break 'calc;
        }
        if z[p] == b'e' || z[p] == b'E' {
            p += 1;
            e_valid = false;
            if p >= end {
                break 'calc;
            }
            if z[p] == b'-' {
                esign = -1;
                p += 1;
            } else if z[p] == b'+' {
                p += 1;
            }
            while digit(p) {
                e = if e < 10000 {
                    e * 10 + i32::from(z[p] - b'0')
                } else {
                    10000
                };
                p += 1;
                e_valid = true;
            }
        }
        if n_digits > 0 && e_valid {
            while p < end && is_space(z[p]) {
                p += 1;
            }
        }
    }
    e = e * esign + d;
    if e < 0 {
        esign = -1;
        e = -e;
    } else {
        esign = 1;
    }
    let result = if s == 0 {
        if sign < 0 && n_digits > 0 {
            -0.0
        } else {
            0.0
        }
    } else {
        if esign > 0 {
            while s < MAX / 10 && e > 0 {
                e -= 1;
                s *= 10;
            }
        } else {
            while s % 10 == 0 && e > 0 {
                e -= 1;
                s /= 10;
            }
        }
        if sign < 0 {
            s = -s;
        }
        let sf = s as f64;
        if e != 0 {
            let mut scale = 1.0f64;
            if e > 307 && e < 342 {
                while e % 308 != 0 {
                    scale *= 1.0e+1;
                    e -= 1;
                }
                if esign < 0 {
                    sf / scale / 1.0e+308
                } else {
                    sf * scale * 1.0e+308
                }
            } else if e >= 342 {
                if esign < 0 {
                    0.0 * sf
                } else {
                    f64::INFINITY * sf
                }
            } else {
                while e % 22 != 0 {
                    scale *= 1.0e+1;
                    e -= 1;
                }
                while e > 0 {
                    scale *= 1.0e+22;
                    e -= 22;
                }
                if esign < 0 {
                    sf / scale
                } else {
                    sf * scale
                }
            }
        } else {
            sf
        }
    };
    (p >= end && n_digits > 0 && e_valid, result)
}

/// `totypeDoubleToInt`
fn double_to_int(r: f64) -> i64 {
    if !(-9_223_372_036_854_774_784.0..=9_223_372_036_854_774_784.0).contains(&r) {
        return 0;
    }
    r as i64
}

/// `tointegerFunc`
fn tointeger(ctx: &mut FuncContext<'_>, args: &mut [Mem]) {
    match args[0].value_type() {
        datatype::FLOAT => {
            let r = args[0].real_value();
            let i = double_to_int(r);
            if r == i as f64 {
                ctx.result_int(i);
            }
        }
        datatype::INTEGER => {
            let i = args[0].int_value();
            ctx.result_int(i);
        }
        datatype::BLOB => {
            if let Some(b) = args[0].value_blob() {
                if let Ok(b) = <[u8; 8]>::try_from(b) {
                    ctx.result_int(i64::from_le_bytes(b));
                }
            }
        }
        datatype::TEXT => {
            if let Some(z) = args[0].value_text(Encoding::Utf8) {
                if !z.is_empty() && !is_space(z[0]) {
                    if let (0, v) = atoi64(z) {
                        ctx.result_int(v);
                    }
                }
            }
        }
        _ => {}
    }
}

/// `torealFunc`
fn toreal(ctx: &mut FuncContext<'_>, args: &mut [Mem]) {
    match args[0].value_type() {
        datatype::FLOAT => {
            let r = args[0].real_value();
            ctx.result_double(r);
        }
        datatype::INTEGER => {
            let i = args[0].int_value();
            let r = i as f64;
            if i == double_to_int(r) {
                ctx.result_double(r);
            }
        }
        datatype::BLOB => {
            if let Some(b) = args[0].value_blob() {
                if let Ok(b) = <[u8; 8]>::try_from(b) {
                    ctx.result_double(f64::from_be_bytes(b));
                }
            }
        }
        datatype::TEXT => {
            if let Some(z) = args[0].value_text(Encoding::Utf8) {
                if !z.is_empty() && !is_space(z[0]) && !is_space(z[z.len() - 1]) {
                    if let (true, r) = atof(z) {
                        ctx.result_double(r);
                    }
                }
            }
        }
        _ => {}
    }
}

/// `sqlite3_totype_init`
pub(super) fn init(db: &mut Connection) -> ErrorCode {
    let flags = 1 | DETERMINISTIC | INNOCUOUS;
    type F = fn(&mut FuncContext<'_>, &mut [Mem]);
    for (name, f) in [("tointeger", tointeger as F), ("toreal", toreal as F)] {
        if let Err(rc) = db.create_function(name, 1, flags, FuncImpl::Scalar(Arc::new(f)), false) {
            return rc;
        }
    }
    ErrorCode::OK
}
