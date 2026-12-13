//! `ext/misc/ieee754.c`: functions that take a floating-point value
//! apart into its binary mantissa and exponent, and put one together.

use std::sync::Arc;

use sqlite3::connection::Connection;
use sqlite3::error::ErrorCode;
use sqlite3::sql::callback::INNOCUOUS;
use sqlite3::vdbe::func::{FuncContext, FuncImpl};
use sqlite3::vdbe::mem::{datatype, Mem};

/// A big-endian 8-byte blob as a double, if `v` is one.
fn blob_double(v: &mut Mem) -> Option<f64> {
    if v.value_type() != datatype::BLOB {
        return None;
    }
    let b = v.value_blob().unwrap_or_default();
    let b: [u8; 8] = b.try_into().ok()?;
    Some(f64::from_bits(u64::from_be_bytes(b)))
}

/// `ieee754func`, with `aux` 0 (`ieee754`), 1 (`ieee754_mantissa`) or 2
/// (`ieee754_exponent`).
fn ieee754(ctx: &mut FuncContext<'_>, args: &mut [Mem], aux: i32) {
    if args.len() == 1 {
        let mut r = blob_double(&mut args[0]).unwrap_or_else(|| args[0].real_value());
        let is_neg = r < 0.0;
        if is_neg {
            r = -r;
        }
        let a = r.to_bits() as i64;
        let (m, e): (i64, i64);
        if a == 0 {
            e = 0;
            m = 0;
        } else if a == i64::MIN {
            e = -1996;
            m = -1;
        } else {
            let mut e2 = a >> 52;
            let mut m2 = a & ((1i64 << 52) - 1);
            if e2 == 0 {
                m2 <<= 1;
            } else {
                m2 |= 1i64 << 52;
            }
            while e2 < 1075 && m2 > 0 && m2 & 1 == 0 {
                m2 >>= 1;
                e2 += 1;
            }
            if is_neg {
                m2 = -m2;
            }
            m = m2;
            e = e2;
        }
        match aux {
            0 => ctx.result_text(format!("ieee754({},{})", m, e - 1075).as_bytes()),
            1 => ctx.result_int(m),
            _ => ctx.result_int(e - 1075),
        }
    } else {
        let mut m = args[0].int_value();
        let mut e = args[1].int_value().clamp(-10000, 10000);
        let mut is_neg = false;
        if m < 0 {
            if m < -i64::MAX {
                return;
            }
            is_neg = true;
            m = -m;
        } else if m == 0 && e > -1000 && e < 1000 {
            ctx.result_double(0.0);
            return;
        }
        while (m >> 32) & 0xffe0_0000 != 0 {
            m >>= 1;
            e += 1;
        }
        while m != 0 && (m >> 32) & 0xfff0_0000 == 0 {
            m <<= 1;
            e -= 1;
        }
        e += 1075;
        if e <= 0 {
            // Subnormal.
            m = if 1 - e >= 64 { 0 } else { m >> (1 - e) };
            e = 0;
        } else if e > 0x7ff {
            e = 0x7ff;
        }
        let mut a = (m & ((1i64 << 52) - 1)) as u64;
        a |= (e as u64) << 52;
        if is_neg {
            a |= 1u64 << 63;
        }
        ctx.result_double(f64::from_bits(a));
    }
}

fn from_blob(ctx: &mut FuncContext<'_>, args: &mut [Mem]) {
    if let Some(r) = blob_double(&mut args[0]) {
        ctx.result_double(r);
    }
}

fn to_blob(ctx: &mut FuncContext<'_>, args: &mut [Mem]) {
    let t = args[0].value_type();
    if t == datatype::FLOAT || t == datatype::INTEGER {
        ctx.result_blob(&args[0].real_value().to_bits().to_be_bytes());
    }
}

fn from_int(ctx: &mut FuncContext<'_>, args: &mut [Mem]) {
    if args[0].value_type() == datatype::INTEGER {
        ctx.result_double(f64::from_bits(args[0].int_value() as u64));
    }
}

fn to_int(ctx: &mut FuncContext<'_>, args: &mut [Mem]) {
    if args[0].value_type() == datatype::FLOAT {
        ctx.result_int(args[0].real_value().to_bits() as i64);
    }
}

/// `ieee754inc`
fn inc(ctx: &mut FuncContext<'_>, args: &mut [Mem]) {
    let r = args[0].real_value();
    let n = args[1].int_value();
    ctx.result_double(f64::from_bits(r.to_bits().wrapping_add(n as u64)));
}

/// `sqlite3_ieee_init`
pub(super) fn init(db: &mut Connection) -> ErrorCode {
    type F = fn(&mut FuncContext<'_>, &mut [Mem]);
    let mk = |aux: i32| {
        FuncImpl::Scalar(Arc::new(move |c: &mut FuncContext<'_>, a: &mut [Mem]| {
            ieee754(c, a, aux)
        }))
    };
    let plain = |f: F| FuncImpl::Scalar(Arc::new(f));
    let funcs: Vec<(&str, i32, FuncImpl)> = vec![
        ("ieee754", 1, mk(0)),
        ("ieee754", 2, mk(0)),
        ("ieee754_mantissa", 1, mk(1)),
        ("ieee754_exponent", 1, mk(2)),
        ("ieee754_to_blob", 1, plain(to_blob)),
        ("ieee754_from_blob", 1, plain(from_blob)),
        ("ieee754_to_int", 1, plain(to_int)),
        ("ieee754_from_int", 1, plain(from_int)),
        ("ieee754_inc", 2, plain(inc)),
    ];
    for (name, n, f) in funcs {
        if let Err(rc) = db.create_function(name, n, 1 | INNOCUOUS, f, false) {
            return rc;
        }
    }
    ErrorCode::OK
}
