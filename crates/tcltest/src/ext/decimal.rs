//! `ext/misc/decimal.c`: arithmetic on decimal numbers held as text, with
//! any number of digits: `decimal()`, `decimal_exp()`, `decimal_cmp()`,
//! `decimal_add()`, `decimal_sub()`, `decimal_mul()`, `decimal_pow2()`, the
//! window function `decimal_sum()` and the collation `decimal`.

use std::sync::Arc;

use sqlite3::connection::Connection;
use sqlite3::error::ErrorCode;
use sqlite3::sql::callback::{DETERMINISTIC, INNOCUOUS};
use sqlite3::utf::Encoding;
use sqlite3::vdbe::func::{AggregateFunction, FuncContext, FuncImpl};
use sqlite3::vdbe::mem::{Mem, datatype};

/// `SQLITE_DECIMAL_MAX_DIGIT`
const MAX_DIGIT: i64 = 10_000_000;

/// `Decimal`: digits most significant first, `n_frac` of them after the
/// point.  The counts are C's `int`s, kept as they are even where C's
/// arithmetic makes them odd.
#[derive(Debug, Clone, Default)]
struct Decimal {
    sign: bool,
    oom: bool,
    is_null: bool,
    is_init: bool,
    n_digit: i32,
    n_frac: i32,
    a: Vec<i8>,
}

impl Decimal {
    fn d(&self, i: i32) -> i8 {
        usize::try_from(i)
            .ok()
            .and_then(|i| self.a.get(i))
            .copied()
            .unwrap_or(0)
    }

    /// Make room for `n` digits.
    fn reserve(&mut self, n: i32) {
        let n = usize::try_from(n).unwrap_or(0);
        if self.a.len() < n {
            self.a.resize(n, 0);
        }
    }
}

/// `decimalNewFromText`
fn new_from_text(z: &[u8]) -> Option<Decimal> {
    let n = z.len();
    let mut p = Decimal {
        is_init: true,
        a: vec![0; n + 1],
        ..Decimal::default()
    };
    let mut i = 0;
    let mut i_exp: i32 = 0;
    while i < n && z[i].is_ascii_whitespace() || (i < n && z[i] == 0x0b) {
        i += 1;
    }
    if i < n && z[i] == b'-' {
        p.sign = true;
        i += 1;
    } else if i < n && z[i] == b'+' {
        i += 1;
    }
    while i < n && z[i] == b'0' {
        i += 1;
    }
    while i < n {
        let c = z[i];
        if c.is_ascii_digit() {
            p.a[p.n_digit as usize] = (c - b'0') as i8;
            p.n_digit += 1;
        } else if c == b'.' {
            p.n_frac = p.n_digit + 1;
        } else if c == b'e' || c == b'E' {
            let mut j = i + 1;
            let mut neg = false;
            if j >= n {
                break;
            }
            if z[j] == b'-' {
                neg = true;
                j += 1;
            } else if z[j] == b'+' {
                j += 1;
            }
            while j < n && i_exp < 1_000_000 {
                if z[j].is_ascii_digit() {
                    i_exp = i_exp * 10 + i32::from(z[j] - b'0');
                }
                j += 1;
            }
            if neg {
                i_exp = -i_exp;
            }
            break;
        }
        i += 1;
    }
    if p.n_frac != 0 {
        p.n_frac = p.n_digit - (p.n_frac - 1);
    }
    if i_exp > 0 {
        if p.n_frac > 0 {
            if i_exp <= p.n_frac {
                p.n_frac -= i_exp;
                i_exp = 0;
            } else {
                i_exp -= p.n_frac;
                p.n_frac = 0;
            }
        }
        if i_exp > 0 {
            if i64::from(p.n_digit) + i64::from(i_exp) > MAX_DIGIT {
                return None;
            }
            p.reserve(p.n_digit + i_exp + 1);
            for k in 0..i_exp {
                p.a[(p.n_digit + k) as usize] = 0;
            }
            p.n_digit += i_exp;
        }
    } else if i_exp < 0 {
        i_exp = -i_exp;
        let n_extra = p.n_digit - p.n_frac - 1;
        if n_extra != 0 {
            if n_extra >= i_exp {
                p.n_frac += i_exp;
                i_exp = 0;
            } else {
                i_exp -= n_extra;
                p.n_frac = p.n_digit - 1;
            }
        }
        if i_exp > 0 {
            if i64::from(p.n_digit) + i64::from(i_exp) > MAX_DIGIT {
                return None;
            }
            let nd = p.n_digit.max(0) as usize;
            let ie = i_exp as usize;
            let mut a = vec![0i8; ie];
            a.extend_from_slice(&p.a[..nd]);
            a.push(0);
            p.a = a;
            p.n_digit += i_exp;
            p.n_frac += i_exp;
        }
    }
    if p.sign && (0..p.n_digit).all(|i| p.d(i) == 0) {
        p.sign = false;
    }
    if i64::from(p.n_digit) > MAX_DIGIT {
        return None;
    }
    Some(p)
}

/// `decimal_new`: `Err` for an error (reported as out of memory).
fn decimal_new(v: &mut Mem, text_only: bool) -> Result<Option<Decimal>, ()> {
    let mut e_type = v.value_type();
    if text_only && (e_type == datatype::FLOAT || e_type == datatype::BLOB) {
        e_type = datatype::TEXT;
    }
    match e_type {
        datatype::TEXT | datatype::INTEGER => {
            let z = v.value_text(Encoding::Utf8).map(<[u8]>::to_vec).ok_or(())?;
            new_from_text(&z).map(Some).ok_or(())
        }
        datatype::FLOAT => Ok(from_double(v.real_value())),
        datatype::BLOB => {
            let b = v.value_blob().unwrap_or_default();
            match <[u8; 8]>::try_from(b) {
                Ok(b) => Ok(from_double(f64::from_bits(u64::from_be_bytes(b)))),
                Err(_) => Ok(None),
            }
        }
        _ => Ok(None),
    }
}

/// `decimal_result`
fn result(ctx: &mut FuncContext<'_>, p: Option<&mut Decimal>) {
    let Some(p) = p.filter(|p| !p.oom) else {
        ctx.result_error_nomem();
        return;
    };
    if p.is_null {
        ctx.result_null();
        return;
    }
    let mut z = Vec::new();
    if p.n_digit == 0 || (p.n_digit == 1 && p.d(0) == 0) {
        p.sign = false;
    }
    if p.sign {
        z.push(b'-');
    }
    let mut n = p.n_digit - p.n_frac;
    if n <= 0 {
        z.push(b'0');
    }
    let mut j = 0;
    while n > 1 && p.d(j) == 0 {
        j += 1;
        n -= 1;
    }
    while n > 0 {
        z.push((p.d(j) as u8).wrapping_add(b'0'));
        j += 1;
        n -= 1;
    }
    if p.n_frac != 0 {
        z.push(b'.');
        loop {
            z.push((p.d(j) as u8).wrapping_add(b'0'));
            j += 1;
            if j >= p.n_digit {
                break;
            }
        }
    }
    ctx.result_text(&z);
}

/// `decimal_round`
fn round(p: &mut Decimal, n: i32) {
    if n < 1 || p.n_digit <= n {
        return;
    }
    let mut n_zero = 0;
    while n_zero < p.n_digit && p.d(n_zero) == 0 {
        n_zero += 1;
    }
    let n = n + n_zero;
    if p.n_digit <= n {
        return;
    }
    if p.d(n) >= 5 {
        let mut i = 0;
        while i < n && p.d(i) == 9 {
            i += 1;
        }
        if i == n {
            expand(p, p.n_digit + 1, p.n_frac);
            if p.oom {
                return;
            }
        }
        p.a[(n - 1) as usize] += 1;
        let mut i = n - 1;
        while i > 0 && p.d(i) > 9 {
            p.a[i as usize] = 0;
            p.a[(i - 1) as usize] += 1;
            i -= 1;
        }
    }
    for k in n..p.n_digit {
        p.a[k as usize] = 0;
    }
}

/// `decimal_result_sci`
fn result_sci(ctx: &mut FuncContext<'_>, p: Option<&Decimal>, n: i32) {
    let Some(p) = p.filter(|p| !p.oom) else {
        ctx.result_error_nomem();
        return;
    };
    if p.is_null {
        ctx.result_null();
        return;
    }
    let n = n.max(0);
    let mut n_digit = p.n_digit;
    while n_digit > n && p.d(n_digit - 1) == 0 {
        n_digit -= 1;
    }
    let mut n_zero = 0;
    while n_zero < n_digit && p.d(n_zero) == 0 {
        n_zero += 1;
    }
    let mut n_frac = p.n_frac + (n_digit - p.n_digit);
    n_digit -= n_zero;
    let a: Vec<i8> = if n_digit == 0 {
        n_digit = 1;
        n_frac = 0;
        vec![0]
    } else {
        (n_zero..n_zero + n_digit).map(|i| p.d(i)).collect()
    };
    let mut z = Vec::new();
    z.push(if p.sign && n_digit > 0 { b'-' } else { b'+' });
    z.push((a[0] as u8).wrapping_add(b'0'));
    z.push(b'.');
    if n_digit == 1 {
        z.push(b'0');
    } else {
        for &d in &a[1..] {
            z.push((d as u8).wrapping_add(b'0'));
        }
    }
    let exp = n_digit - n_frac - 1;
    z.extend_from_slice(format!("e{exp:+03}").as_bytes());
    ctx.result_text(&z);
}

/// `decimal_cmp`
fn cmp(a: &mut Decimal, b: &mut Decimal) -> i32 {
    while a.n_frac > 0 && a.d(a.n_digit - 1) == 0 {
        a.n_digit -= 1;
        a.n_frac -= 1;
    }
    while b.n_frac > 0 && b.d(b.n_digit - 1) == 0 {
        b.n_digit -= 1;
        b.n_frac -= 1;
    }
    if a.sign != b.sign {
        return if a.sign { -1 } else { 1 };
    }
    let (pa, pb) = if a.sign { (&*b, &*a) } else { (&*a, &*b) };
    let n_a_sig = pa.n_digit - pa.n_frac;
    let n_b_sig = pb.n_digit - pb.n_frac;
    if n_a_sig != n_b_sig {
        return n_a_sig - n_b_sig;
    }
    let n = pa.n_digit.min(pb.n_digit);
    for i in 0..n {
        let (x, y) = (pa.d(i) as u8, pb.d(i) as u8);
        if x != y {
            return i32::from(x) - i32::from(y);
        }
    }
    pa.n_digit - pb.n_digit
}

/// `decimal_expand`
fn expand(p: &mut Decimal, n_digit: i32, n_frac: i32) {
    let n_add_frac = n_frac - p.n_frac;
    let n_add_sig = (n_digit - p.n_digit) - n_add_frac;
    if n_add_frac == 0 && n_add_sig == 0 {
        return;
    }
    if i64::from(n_digit) + 1 > MAX_DIGIT {
        p.oom = true;
        return;
    }
    let nd = p.n_digit.max(0) as usize;
    let mut a: Vec<i8> = Vec::with_capacity(n_digit.max(0) as usize + 1);
    if n_add_sig > 0 {
        a.resize(n_add_sig as usize, 0);
    }
    a.extend_from_slice(&p.a[..nd.min(p.a.len())]);
    p.n_digit += n_add_sig.max(0);
    if n_add_frac > 0 {
        a.resize(a.len() + n_add_frac as usize, 0);
        p.n_digit += n_add_frac;
        p.n_frac += n_add_frac;
    }
    a.push(0);
    p.a = a;
}

/// `decimal_add`: `a += b`.
fn add(a: &mut Decimal, b: Option<&mut Decimal>) {
    let Some(b) = b.filter(|b| !b.oom) else {
        a.oom = true;
        return;
    };
    if a.oom {
        return;
    }
    if a.is_null || b.is_null {
        a.is_null = true;
        return;
    }
    let mut n_sig = a.n_digit - a.n_frac;
    if n_sig != 0 && a.d(0) == 0 {
        n_sig -= 1;
    }
    if n_sig < b.n_digit - b.n_frac {
        n_sig = b.n_digit - b.n_frac;
    }
    let n_frac = a.n_frac.max(b.n_frac);
    let n_digit = n_sig + n_frac + 1;
    expand(a, n_digit, n_frac);
    expand(b, n_digit, n_frac);
    if a.oom || b.oom {
        a.oom = true;
        return;
    }
    a.reserve(n_digit);
    b.reserve(n_digit);
    if a.sign == b.sign {
        let mut carry = 0;
        for i in (0..n_digit as usize).rev() {
            let x = i32::from(a.a[i]) + i32::from(b.a[i]) + carry;
            if x >= 10 {
                carry = 1;
                a.a[i] = (x - 10) as i8;
            } else {
                carry = 0;
                a.a[i] = x as i8;
            }
        }
    } else {
        let nd = n_digit as usize;
        let swap = a.a[..nd]
            .iter()
            .map(|&x| x as u8)
            .lt(b.a[..nd].iter().map(|&x| x as u8));
        let (xa, xb): (Vec<i8>, Vec<i8>) = if swap {
            a.sign = !a.sign;
            (b.a[..nd].to_vec(), a.a[..nd].to_vec())
        } else {
            (a.a[..nd].to_vec(), b.a[..nd].to_vec())
        };
        let mut borrow = 0;
        for i in (0..nd).rev() {
            let x = i32::from(xa[i]) - i32::from(xb[i]) - borrow;
            if x < 0 {
                a.a[i] = (x + 10) as i8;
                borrow = 1;
            } else {
                a.a[i] = x as i8;
                borrow = 0;
            }
        }
    }
}

/// `decimalMul`: `a *= b`.
fn mul(a: &mut Decimal, b: &Decimal) {
    if a.oom || a.is_null || b.oom || b.is_null {
        return;
    }
    let sum_digit = i64::from(a.n_digit) + i64::from(b.n_digit) + 2;
    if sum_digit > MAX_DIGIT {
        a.oom = true;
        return;
    }
    let mut acc = vec![0i8; sum_digit as usize];
    let min_frac = a.n_frac.min(b.n_frac);
    for i in (0..a.n_digit).rev() {
        let f = i32::from(a.d(i));
        let mut carry = 0;
        let mut k = (i + b.n_digit - 1 + 3) as usize;
        for j in (0..b.n_digit).rev() {
            let x = i32::from(acc[k]) + f * i32::from(b.d(j)) + carry;
            acc[k] = (x % 10) as i8;
            carry = x / 10;
            k -= 1;
        }
        let x = i32::from(acc[k]) + carry;
        acc[k] = (x % 10) as i8;
        acc[k - 1] += (x / 10) as i8;
    }
    a.a = acc;
    a.n_digit += b.n_digit + 2;
    a.n_frac += b.n_frac;
    a.sign ^= b.sign;
    while a.n_frac > min_frac && a.d(a.n_digit - 1) == 0 {
        a.n_frac -= 1;
        a.n_digit -= 1;
    }
}

/// `decimalPow2`
fn pow2(n: i32) -> Option<Decimal> {
    if !(-20000..=20000).contains(&n) {
        return None;
    }
    let mut a = new_from_text(b"1.0")?;
    if n == 0 {
        return Some(a);
    }
    let (mut n, mut x) = if n > 0 {
        (n, new_from_text(b"2.0")?)
    } else {
        (-n, new_from_text(b"0.5")?)
    };
    loop {
        if n & 1 != 0 {
            mul(&mut a, &x);
            if a.oom {
                return None;
            }
        }
        n >>= 1;
        if n == 0 {
            break;
        }
        let x2 = x.clone();
        mul(&mut x, &x2);
    }
    Some(a)
}

/// `decimalFromDouble`
fn from_double(r: f64) -> Option<Decimal> {
    let is_neg = r < 0.0;
    let r = if is_neg { -r } else { r };
    let a = r.to_bits() as i64;
    let (m, e): (i64, i32);
    if a == 0 || a == i64::MIN {
        e = 0;
        m = 0;
    } else {
        let mut e2 = (a >> 52) as i32;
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
        e2 -= 1075;
        if e2 > 971 {
            return None;
        }
        m = m2;
        e = e2;
    }
    let mut pa = new_from_text(m.to_string().as_bytes());
    let px = pow2(e);
    if let (Some(pa), Some(px)) = (pa.as_mut(), &px) {
        mul(pa, px);
    }
    pa
}

/// `decimalFunc` (`sci`: decimal_exp)
fn decimal_func(ctx: &mut FuncContext<'_>, args: &mut [Mem], sci: bool) {
    let mut p = match decimal_new(&mut args[0], false) {
        Ok(p) => p,
        Err(()) => {
            ctx.result_error_nomem();
            None
        }
    };
    let n = if args.len() == 2 {
        let n = args[1].int_value() as i32;
        if n > 0 {
            if let Some(p) = p.as_mut() {
                round(p, n);
            }
        }
        n
    } else {
        0
    };
    if let Some(mut p) = p {
        if sci {
            result_sci(ctx, Some(&p), n);
        } else {
            result(ctx, Some(&mut p));
        }
    }
}

/// `decimal_new(pCtx, v, 1)` for the two-argument functions: the value,
/// or `None` (with the out-of-memory error set on failure).
fn arg(ctx: &mut FuncContext<'_>, v: &mut Mem) -> Option<Decimal> {
    match decimal_new(v, true) {
        Ok(p) => p,
        Err(()) => {
            ctx.result_error_nomem();
            None
        }
    }
}

fn cmp_func(ctx: &mut FuncContext<'_>, args: &mut [Mem]) {
    let Some(mut a) = arg(ctx, &mut args[0]).filter(|a| !a.is_null) else {
        return;
    };
    let Some(mut b) = arg(ctx, &mut args[1]).filter(|b| !b.is_null) else {
        return;
    };
    let rc = cmp(&mut a, &mut b);
    ctx.result_int(i64::from(rc.signum()));
}

fn add_func(ctx: &mut FuncContext<'_>, args: &mut [Mem]) {
    let mut a = arg(ctx, &mut args[0]);
    let mut b = arg(ctx, &mut args[1]);
    if let Some(a) = a.as_mut() {
        add(a, b.as_mut());
    }
    result(ctx, a.as_mut());
}

fn sub_func(ctx: &mut FuncContext<'_>, args: &mut [Mem]) {
    let mut a = arg(ctx, &mut args[0]);
    let b = arg(ctx, &mut args[1]);
    if let Some(mut b) = b {
        b.sign = !b.sign;
        if let Some(a) = a.as_mut() {
            add(a, Some(&mut b));
        }
        result(ctx, a.as_mut());
    }
}

fn mul_func(ctx: &mut FuncContext<'_>, args: &mut [Mem]) {
    let a = arg(ctx, &mut args[0]);
    let b = arg(ctx, &mut args[1]);
    let (Some(mut a), Some(b)) = (a, b) else {
        return;
    };
    if a.oom || a.is_null || b.oom || b.is_null {
        return;
    }
    mul(&mut a, &b);
    if a.oom {
        return;
    }
    result(ctx, Some(&mut a));
}

fn pow2_func(ctx: &mut FuncContext<'_>, args: &mut [Mem]) {
    if args[0].value_type() == datatype::INTEGER {
        let a = pow2(args[0].int_value() as i32);
        result_sci(ctx, a.as_ref(), 0);
    }
}

/// `decimal_sum()`
struct Sum;

impl Sum {
    fn add(ctx: &mut FuncContext<'_>, args: &mut [Mem], inverse: bool) {
        let mut p = ctx.aggregate_context::<Decimal>().clone();
        if !inverse && !p.is_init {
            p.is_init = true;
            p.a = vec![0, 0];
            p.n_digit = 1;
            p.n_frac = 0;
        }
        if args[0].value_type() != datatype::NULL {
            let mut v = arg(ctx, &mut args[0]);
            if inverse {
                if let Some(v) = v.as_mut() {
                    v.sign = !v.sign;
                }
            }
            add(&mut p, v.as_mut());
        }
        *ctx.aggregate_context::<Decimal>() = p;
    }
}

impl AggregateFunction for Sum {
    fn step(&self, ctx: &mut FuncContext<'_>, args: &mut [Mem]) {
        Sum::add(ctx, args, false);
    }

    fn inverse(&self, ctx: &mut FuncContext<'_>, args: &mut [Mem]) {
        Sum::add(ctx, args, true);
    }

    fn value(&self, ctx: &mut FuncContext<'_>) {
        if let Some(mut p) = ctx.existing_aggregate_context::<Decimal>().cloned() {
            result(ctx, Some(&mut p));
        }
    }

    fn finalize(&self, ctx: &mut FuncContext<'_>) {
        if let Some(mut p) = ctx.existing_aggregate_context::<Decimal>().cloned() {
            result(ctx, Some(&mut p));
        }
    }
}

/// `decimalCollFunc`
fn coll(a: &[u8], b: &[u8]) -> i32 {
    match (new_from_text(a), new_from_text(b)) {
        (Some(mut a), Some(mut b)) => cmp(&mut a, &mut b),
        _ => 0,
    }
}

/// `sqlite3_decimal_init`
pub(super) fn init(db: &mut Connection) -> ErrorCode {
    let flags = 1 | INNOCUOUS | DETERMINISTIC;
    type F = fn(&mut FuncContext<'_>, &mut [Mem]);
    let dec = |sci: bool| {
        FuncImpl::Scalar(Arc::new(move |c: &mut FuncContext<'_>, a: &mut [Mem]| {
            decimal_func(c, a, sci);
        }))
    };
    let plain = |f: F| FuncImpl::Scalar(Arc::new(f));
    let funcs: Vec<(&str, i32, FuncImpl)> = vec![
        ("decimal", 1, dec(false)),
        ("decimal", 2, dec(false)),
        ("decimal_exp", 1, dec(true)),
        ("decimal_exp", 2, dec(true)),
        ("decimal_cmp", 2, plain(cmp_func)),
        ("decimal_add", 2, plain(add_func)),
        ("decimal_sub", 2, plain(sub_func)),
        ("decimal_mul", 2, plain(mul_func)),
        ("decimal_pow2", 1, plain(pow2_func)),
    ];
    for (name, n, f) in funcs {
        if let Err(rc) = db.create_function(name, n, flags, f, false) {
            return rc;
        }
    }
    if let Err(rc) = db.create_function(
        "decimal_sum",
        1,
        flags,
        FuncImpl::Aggregate(Arc::new(Sum)),
        true,
    ) {
        return rc;
    }
    match db.create_collation("decimal", 1, Some(Box::new(coll))) {
        Ok(()) => ErrorCode::OK,
        Err(rc) => rc,
    }
}
