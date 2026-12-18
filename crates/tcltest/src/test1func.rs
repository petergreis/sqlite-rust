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
use sqlite3::vdbe::mem::{Mem, datatype};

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
pub(crate) fn c_strtod(z: &[u8]) -> f64 {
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

/// `sqlite_register_test_function`'s `testFunc`: pairs of a type name and
/// a value; the result is the last value, as that type.
fn test_func(ctx: &mut FuncContext<'_>, args: &mut [Mem]) {
    let mut k = 0;
    while args.len() - k >= 2 {
        let Some(z) = args[k].value_text(Encoding::Utf8).map(<[u8]>::to_vec) else {
            return test_func_error(ctx);
        };
        let is = |n: &str| z.eq_ignore_ascii_case(n.as_bytes());
        if is("int") {
            let v = args[k + 1].int_value() as i32;
            ctx.result_int(i64::from(v));
        } else if is("int64") {
            let v = args[k + 1].int_value();
            ctx.result_int(v);
        } else if is("string") {
            match args[k + 1].value_text(Encoding::Utf8).map(<[u8]>::to_vec) {
                // (sqlite3_result_text with -1: up to the first NUL.)
                Some(t) => {
                    let n = t.iter().position(|&c| c == 0).unwrap_or(t.len());
                    ctx.result_text(&t[..n]);
                }
                None => ctx.result_null(),
            }
        } else if is("double") {
            let v = args[k + 1].real_value();
            ctx.result_double(v);
        } else if is("null") {
            ctx.result_null();
        } else if is("value") {
            let i = args[k + 1].int_value() as i32 as usize;
            let v = args[k + i].clone();
            ctx.result_value(&v);
        } else {
            return test_func_error(ctx);
        }
        k += 2;
    }
}

fn test_func_error(ctx: &mut FuncContext<'_>) {
    ctx.result_error(b"first argument should be one of: int int64 string double null value");
}

/// `sqlite_register_test_function DB NAME`
pub(crate) fn register_test_function(db: &mut Connection, name: &str) -> ErrorCode {
    let f: fn(&mut FuncContext<'_>, &mut [Mem]) = test_func;
    match db.create_function(name, -1, UTF8, FuncImpl::Scalar(Arc::new(f)), false) {
        Ok(()) => ErrorCode::OK,
        Err(rc) => rc,
    }
}

/// `t1CountCtx`
#[derive(Debug, Default, Clone)]
struct CountCtx {
    n: i32,
}

/// `x_count()`: a count with errors at 40, 41 and a total of 42.
struct XCount;

impl sqlite3::vdbe::func::AggregateFunction for XCount {
    fn step(&self, ctx: &mut FuncContext<'_>, args: &mut [Mem]) {
        let counts = args.is_empty() || args[0].value_type() != datatype::NULL;
        let v = args.first_mut().map(|a| a.int_value() as i32);
        let p = ctx.aggregate_context::<CountCtx>();
        if counts {
            p.n += 1;
        }
        match v {
            Some(40) => ctx.result_error(b"value of 40 handed to x_count"),
            // (sqlite3_result_error16 with "abc".)
            Some(41) => ctx.result_error(b"abc"),
            _ => {}
        }
    }

    fn finalize(&self, ctx: &mut FuncContext<'_>) {
        let n = ctx.aggregate_context::<CountCtx>().n;
        if n == 42 {
            ctx.result_error(b"x_count totals to 42");
        } else {
            ctx.result_int(i64::from(n));
        }
    }
}

/// `legacy_count()`: `sqlite3_aggregate_count`, the number of steps.
struct LegacyCount;

impl sqlite3::vdbe::func::AggregateFunction for LegacyCount {
    fn step(&self, ctx: &mut FuncContext<'_>, _args: &mut [Mem]) {
        ctx.aggregate_context::<CountCtx>().n += 1;
    }

    fn finalize(&self, ctx: &mut FuncContext<'_>) {
        let n = ctx
            .existing_aggregate_context::<CountCtx>()
            .map_or(0, |c| c.n);
        ctx.result_int(i64::from(n));
    }
}

/// `sqlite3_create_aggregate DB`
pub(crate) fn create_aggregate(db: &mut Connection) -> ErrorCode {
    let x: Arc<dyn sqlite3::vdbe::func::AggregateFunction> = Arc::new(XCount);
    let r = db
        .create_function("x_count", 0, UTF8, FuncImpl::Aggregate(x.clone()), false)
        .and_then(|()| db.create_function("x_count", 1, UTF8, FuncImpl::Aggregate(x), false))
        .and_then(|()| {
            db.create_function(
                "legacy_count",
                0,
                ANY,
                FuncImpl::Aggregate(Arc::new(LegacyCount)),
                false,
            )
        });
    match r {
        Ok(()) => ErrorCode::OK,
        Err(rc) => rc,
    }
}

/// `TestWindowCtx`: the value between calls, as text (`pVal`).
#[derive(Debug, Default, Clone)]
struct WinCtx {
    val: Option<Vec<u8>>,
}

/// `sqlite3_create_window_function` (`test_window.c`): the methods call
/// `[::harness_win ID METHOD HASVAL VAL ARGS...]`.
pub(crate) struct WinFunc {
    pub(crate) id: i64,
}

impl WinFunc {
    fn call(&self, ctx: &mut FuncContext<'_>, method: &str, args: &mut [Mem], is_final: bool) {
        let p = ctx.aggregate_context::<WinCtx>().clone();
        let mut f = vec![
            b"tcl".to_vec(),
            b"call".to_vec(),
            b"::harness_win".to_vec(),
            self.id.to_string().into_bytes(),
            method.as_bytes().to_vec(),
            if p.val.is_some() {
                b"1".to_vec()
            } else {
                b"0".to_vec()
            },
            p.val.clone().unwrap_or_default(),
        ];
        for a in args.iter_mut() {
            f.push(
                a.value_text(Encoding::Utf8)
                    .map(<[u8]>::to_vec)
                    .unwrap_or_default(),
            );
        }
        let r = crate::call_back_lent(f, None, None);
        if let Some(r) = r.filter(|r| r.len() > 1) {
            let ok = r[0] == b"ret";
            let res = if ok {
                r[1][1.min(r[1].len())..].to_vec()
            } else {
                r[1].clone()
            };
            let res = res[..res.iter().position(|&c| c == 0).unwrap_or(res.len())].to_vec();
            if !ok {
                ctx.result_error(&res);
            } else if method == "step" || method == "inverse" {
                ctx.aggregate_context::<WinCtx>().val = Some(res);
            } else {
                ctx.result_text(&res);
            }
        }
        if is_final {
            ctx.aggregate_context::<WinCtx>().val = None;
        }
    }
}

impl sqlite3::vdbe::func::AggregateFunction for WinFunc {
    fn step(&self, ctx: &mut FuncContext<'_>, args: &mut [Mem]) {
        self.call(ctx, "step", args, false);
    }

    fn inverse(&self, ctx: &mut FuncContext<'_>, args: &mut [Mem]) {
        self.call(ctx, "inverse", args, false);
    }

    fn value(&self, ctx: &mut FuncContext<'_>) {
        self.call(ctx, "value", &mut [], false);
    }

    fn finalize(&self, ctx: &mut FuncContext<'_>) {
        self.call(ctx, "final", &mut [], true);
    }
}

/// `sumint()` of `test_window.c`: a sum of integers, as a window function.
struct SumInt;

impl sqlite3::vdbe::func::AggregateFunction for SumInt {
    fn step(&self, ctx: &mut FuncContext<'_>, args: &mut [Mem]) {
        if args[0].value_type() != datatype::INTEGER {
            ctx.result_error(b"invalid argument");
            return;
        }
        let v = args[0].int_value();
        let p = ctx.aggregate_context::<i64>();
        *p = p.wrapping_add(v);
    }

    fn inverse(&self, ctx: &mut FuncContext<'_>, args: &mut [Mem]) {
        let v = args[0].int_value();
        let p = ctx.aggregate_context::<i64>();
        *p = p.wrapping_sub(v);
    }

    fn value(&self, ctx: &mut FuncContext<'_>) {
        let v = ctx.existing_aggregate_context::<i64>().map_or(0, |p| *p);
        ctx.result_int(v);
    }

    fn finalize(&self, ctx: &mut FuncContext<'_>) {
        let v = ctx.existing_aggregate_context::<i64>().map_or(0, |p| *p);
        ctx.result_int(v);
    }
}

/// `test_create_sumint` (`over_sum` false) or `test_override_sum`.
pub(crate) fn sumint(db: &mut Connection, override_sum: bool) -> ErrorCode {
    let r = if override_sum {
        db.create_function(
            "sum",
            -1,
            UTF8,
            FuncImpl::Aggregate(Arc::new(SumInt)),
            false,
        )
    } else {
        db.create_function(
            "sumint",
            1,
            UTF8,
            FuncImpl::Aggregate(Arc::new(SumInt)),
            true,
        )
    };
    match r {
        Ok(()) => ErrorCode::OK,
        Err(rc) => rc,
    }
}

/// `quotaStrglob` (`test_quota.c`): does `z` match the glob `glob`?  `/`
/// in the pattern matches `/` or `\`.  (Both are NUL-terminated texts:
/// bytes past the end read as 0.)
pub(crate) fn quota_strglob(glob: &[u8], z: &[u8]) -> bool {
    let g = |i: usize| glob.get(i).copied().unwrap_or(0);
    let t = |i: usize| z.get(i).copied().unwrap_or(0);
    let (mut gi, mut zi) = (0usize, 0usize);
    loop {
        let mut c = g(gi);
        gi += 1;
        if c == 0 {
            break;
        }
        if c == b'*' {
            loop {
                c = g(gi);
                gi += 1;
                if c != b'*' && c != b'?' {
                    break;
                }
                if c == b'?' {
                    let x = t(zi);
                    zi += 1;
                    if x == 0 {
                        return false;
                    }
                }
            }
            if c == 0 {
                return true;
            } else if c == b'[' {
                while t(zi) != 0 && !quota_strglob(&glob[gi - 1..], &z[zi.min(z.len())..]) {
                    zi += 1;
                }
                return t(zi) != 0;
            }
            let cx = if c == b'/' { b'\\' } else { c };
            loop {
                let mut c2 = t(zi);
                zi += 1;
                if c2 == 0 {
                    break;
                }
                while c2 != c && c2 != cx {
                    c2 = t(zi);
                    zi += 1;
                    if c2 == 0 {
                        return false;
                    }
                }
                if quota_strglob(&glob[gi.min(glob.len())..], &z[zi.min(z.len())..]) {
                    return true;
                }
            }
            return false;
        } else if c == b'?' {
            let x = t(zi);
            zi += 1;
            if x == 0 {
                return false;
            }
        } else if c == b'[' {
            let mut prior_c = 0u8;
            let mut seen = false;
            let mut invert = false;
            let c = t(zi);
            zi += 1;
            if c == 0 {
                return false;
            }
            let mut c2 = g(gi);
            gi += 1;
            if c2 == b'^' {
                invert = true;
                c2 = g(gi);
                gi += 1;
            }
            if c2 == b']' {
                if c == b']' {
                    seen = true;
                }
                c2 = g(gi);
                gi += 1;
            }
            while c2 != 0 && c2 != b']' {
                if c2 == b'-' && g(gi) != b']' && g(gi) != 0 && prior_c > 0 {
                    c2 = g(gi);
                    gi += 1;
                    if c >= prior_c && c <= c2 {
                        seen = true;
                    }
                    prior_c = 0;
                } else {
                    if c == c2 {
                        seen = true;
                    }
                    prior_c = c2;
                }
                c2 = g(gi);
                gi += 1;
            }
            if c2 == 0 || seen == invert {
                return false;
            }
        } else if c == b'/' {
            if t(zi) != b'/' && t(zi) != b'\\' {
                return false;
            }
            zi += 1;
        } else {
            let x = t(zi);
            zi += 1;
            if c != x {
                return false;
            }
        }
    }
    t(zi) == 0
}
