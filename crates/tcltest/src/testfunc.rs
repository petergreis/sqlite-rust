//! The SQL functions testfixture installs in every connection
//! (`src/test_func.c`, `autoinstall_test_functions`), the twin of
//! `tools/tcltest/testfunc.c`: the ones whose results do not depend on
//! when the library frees a value (`test_destructor*` and
//! `test_agg_errmsg16` are left out, in both).

use std::cell::Cell;
use std::sync::Arc;

use sqlite3::connection::Connection;
use sqlite3::error::ErrorCode;
use sqlite3::sql::callback::{DETERMINISTIC, RESULT_SUBTYPE};
use sqlite3::utf::Encoding;
use sqlite3::vdbe::func::{ConnFnResult, FuncContext, FuncImpl};
use sqlite3::vdbe::mem::{datatype, Mem};

use crate::{call_back_lent, real, s, tagged};

/// `randStr`
fn rand_str(ctx: &mut FuncContext<'_>, args: &mut [Mem]) {
    const SRC: &[u8] =
        b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789.-!,:*^+=_|?/<> ";
    let i_min = (args[0].int_value() as i32).clamp(0, 999);
    let mut i_max = args[1].int_value() as i32;
    if i_max < i_min {
        i_max = i_min;
    }
    i_max = i_max.min(999);
    let mut n = i_min;
    if i_max > i_min {
        let mut r = [0u8; 4];
        sqlite3::random::randomness(&mut r);
        let r = i32::from_ne_bytes(r) & 0x7fff_ffff;
        n += r % (i_max + 1 - i_min);
    }
    let mut buf = vec![0u8; n as usize];
    sqlite3::random::randomness(&mut buf);
    for b in &mut buf {
        *b = SRC[usize::from(*b) % SRC.len()];
    }
    ctx.result_text(&buf);
}

/// `test_auxdata`
fn test_auxdata(ctx: &mut FuncContext<'_>, args: &mut [Mem]) {
    let n = args.len();
    if n == 0 {
        return;
    }
    let mut ret = vec![0u8; n * 2];
    for (i, a) in args.iter_mut().enumerate() {
        if let Some(z) = a.value_text(Encoding::Utf8).map(<[u8]>::to_vec) {
            let had = ctx.get_auxdata(i as i32).is_some();
            ret[i * 2] = if had { b'1' } else { b'0' };
            ctx.set_auxdata(i as i32, Box::new(z));
            ret[i * 2 + 1] = b' ';
        }
    }
    ctx.result_text(&ret[..2 * n - 1]);
}

/// `test_error`
fn test_error(ctx: &mut FuncContext<'_>, args: &mut [Mem]) {
    let m = args[0].value_text(Encoding::Utf8).map(<[u8]>::to_vec);
    ctx.result_error(&m.unwrap_or_default());
    if args.len() == 2 {
        ctx.result_error_code(ErrorCode(args[1].int_value() as i32));
    }
}

/// `counterFunc`
fn counter(ctx: &mut FuncContext<'_>, args: &mut [Mem]) {
    let v = match ctx.get_auxdata(0).and_then(|a| a.downcast_mut::<i32>()) {
        Some(c) => {
            *c += 1;
            *c
        }
        None => {
            let c = args[0].int_value() as i32;
            ctx.set_auxdata(0, Box::new(c));
            c
        }
    };
    ctx.result_int(i64::from(v));
}

/// `test_isolation`
fn test_isolation(ctx: &mut FuncContext<'_>, args: &mut [Mem]) {
    args[0].value_text(Encoding::UTF16_NATIVE);
    args[0].value_text(Encoding::Utf8);
    args[0].value_text(Encoding::UTF16_NATIVE);
    args[0].value_text(Encoding::Utf8);
    ctx.result_value(&args[1]);
}

thread_local! {
    /// test_eval() is running ("test_eval()" client data in C).
    static IN_EVAL: Cell<bool> = const { Cell::new(false) };
}

/// `test_eval`
fn test_eval(db: &mut Connection, args: &mut [Mem]) -> ConnFnResult {
    if IN_EVAL.with(Cell::get) {
        return Err((ErrorCode::ERROR, b"nested test_eval()".to_vec()));
    }
    let sql = args[0]
        .value_text(Encoding::Utf8)
        .map(<[u8]>::to_vec)
        .unwrap_or_default();
    IN_EVAL.with(|e| e.set(true));
    let mut out = Mem::null();
    let rc = match db.prepare_v2(&sql) {
        Err(rc) => rc,
        Ok((None, _)) => ErrorCode::OK,
        Ok((Some(mut st), _)) => {
            if matches!(st.step(db), Ok(sqlite3::vdbe::exec::Step::Row)) {
                out = st.column_value(db, 0);
            }
            st.finalize(db)
        }
    };
    IN_EVAL.with(|e| e.set(false));
    if rc != ErrorCode::OK {
        let mut m = b"sqlite3_prepare_v2() error: ".to_vec();
        m.extend_from_slice(&db.errmsg());
        return Err((rc, m));
    }
    Ok(out)
}

fn hex_char(c: u8) -> u8 {
    match c {
        b'0'..=b'9' => c - b'0',
        b'a'..=b'f' => c - b'a' + 10,
        b'A'..=b'F' => c - b'A' + 10,
        _ => 0,
    }
}

/// `testHexToBin` of the text of `v`, `n/2` bytes long.
fn hex_to_bin(v: &mut Mem) -> Vec<u8> {
    let z = v
        .value_text(Encoding::Utf8)
        .map(<[u8]>::to_vec)
        .unwrap_or_default();
    let n = usize::try_from(v.value_bytes(Encoding::Utf8) / 2).unwrap_or(0);
    let mut out: Vec<u8> = z
        .chunks_exact(2)
        .map(|p| (hex_char(p[0]) << 4).wrapping_add(hex_char(p[1])))
        .collect();
    out.resize(n, 0);
    out
}

/// `real2hex`
fn real2hex(ctx: &mut FuncContext<'_>, args: &mut [Mem]) {
    let v = args[0].real_value().to_bits();
    ctx.result_text(format!("{v:016x}").as_bytes());
}

/// `sqlite3GetVarint`
fn varint(p: &[u8]) -> (u64, usize) {
    let mut x: u64 = 0;
    for i in 0..8 {
        let b = p.get(i).copied().unwrap_or(0);
        x = (x << 7) | u64::from(b & 0x7f);
        if b & 0x80 == 0 {
            return (x, i + 1);
        }
    }
    (x << 8 | u64::from(p.get(8).copied().unwrap_or(0)), 9)
}

fn serial_len(t: u64) -> usize {
    const LEN: [usize; 12] = [0, 1, 2, 3, 4, 6, 8, 8, 0, 0, 0, 0];
    if t >= 12 {
        ((t - 12) / 2) as usize
    } else {
        LEN[t as usize]
    }
}

/// The fields of record `rec`, decoded as the main database's text
/// encoding has them (up to field `upto`).
fn fields(ctx: &FuncContext<'_>, rec: &[u8], upto: Option<usize>) -> Vec<Mem> {
    let enc = ctx.db().map_or(Encoding::Utf8, |d| d.enc);
    let (n_hdr, mut h) = varint(rec);
    let end = n_hdr as usize;
    let mut body = end;
    let mut out = Vec::new();
    while h < end && upto.map_or(true, |u| out.len() <= u) {
        let (t, n) = varint(&rec[h..]);
        h += n;
        let mut a = rec.to_vec();
        a.resize(body + serial_len(t) + 8, 0);
        out.push(sqlite3::vdbe::record::serial_get(&a, body, t as u32, enc));
        body += serial_len(t);
    }
    out
}

/// `test_extract`
fn test_extract(ctx: &mut FuncContext<'_>, args: &mut [Mem]) {
    let rec = args[0].value_blob().unwrap_or_default().to_vec();
    let i_idx = args[1].int_value();
    let Ok(i) = usize::try_from(i_idx) else {
        return;
    };
    if let Some(m) = fields(ctx, &rec, Some(i)).get(i) {
        ctx.result_value(m);
    }
}

/// `test_decode`: the list is made by the interpreter.
fn test_decode(ctx: &mut FuncContext<'_>, args: &mut [Mem]) {
    let rec = args[0].value_blob().unwrap_or_default().to_vec();
    let mut f = vec![s("tcl"), s("list")];
    for mut m in fields(ctx, &rec, None) {
        f.push(match m.value_type() {
            datatype::NULL => s("n"),
            datatype::INTEGER => format!("i{}", m.int_value()).into_bytes(),
            datatype::FLOAT => real(m.real_value()),
            datatype::TEXT => tagged(b't', m.value_text(Encoding::Utf8).map(<[u8]>::to_vec)),
            _ => tagged(b'b', Some(m.value_blob().unwrap_or_default().to_vec())),
        });
    }
    if let Some(r) = call_back_lent(f, None, None) {
        if let Some(v) = r.get(1) {
            ctx.result_text(&v[1.min(v.len())..]);
        }
    }
}

fn test_zeroblob(ctx: &mut FuncContext<'_>, args: &mut [Mem]) {
    let n = args[0].int_value() as i32;
    ctx.result_zeroblob(u64::try_from(n).unwrap_or(0));
}

fn test_getsubtype(ctx: &mut FuncContext<'_>, args: &mut [Mem]) {
    ctx.result_int(i64::from(args[0].value_subtype() as i32));
}

fn test_frombind(ctx: &mut FuncContext<'_>, args: &mut [Mem]) {
    let mut m: u64 = 0;
    for (i, a) in args.iter().enumerate().take(63) {
        if a.value_frombind() {
            m |= 1 << i;
        }
    }
    ctx.result_int(m as i64);
}

fn test_setsubtype(ctx: &mut FuncContext<'_>, args: &mut [Mem]) {
    ctx.result_value(&args[0]);
    ctx.result_subtype(args[1].int_value() as u32);
}

/// `registerTestFunctions`
pub(crate) fn register(db: &mut Connection) {
    type F = fn(&mut FuncContext<'_>, &mut [Mem]);
    let sc = |f: F| FuncImpl::Scalar(Arc::new(f));
    let hex = |enc: u8| {
        FuncImpl::Scalar(Arc::new(move |c: &mut FuncContext<'_>, a: &mut [Mem]| {
            let b = hex_to_bin(&mut a[0]);
            match enc {
                0 => c.result_text(&b),
                1 => c.result_text_enc(&b, Encoding::Utf16be),
                _ => c.result_text_enc(&b, Encoding::Utf16le),
            }
        }))
    };
    let eval = FuncImpl::Connection(Arc::new(test_eval));
    let funcs: Vec<(&str, i32, u32, FuncImpl)> = vec![
        ("randstr", 2, 1, sc(rand_str)),
        ("hex_to_utf16be", 1, 1, hex(1)),
        ("hex_to_utf16le", 1, 1, hex(2)),
        ("hex_to_utf8", 1, 1, hex(0)),
        ("test_auxdata", -1, 1, sc(test_auxdata)),
        ("test_error", 1, 1, sc(test_error)),
        ("test_error", 2, 1, sc(test_error)),
        ("test_eval", 1, 1, eval),
        ("test_isolation", 2, 1, sc(test_isolation)),
        ("test_counter", 1, 1, sc(counter)),
        ("real2hex", 1, 1, sc(real2hex)),
        ("test_decode", 1, 1, sc(test_decode)),
        ("test_extract", 2, 1, sc(test_extract)),
        ("test_zeroblob", 1, 1 | DETERMINISTIC, sc(test_zeroblob)),
        ("test_getsubtype", 1, 1, sc(test_getsubtype)),
        (
            "test_setsubtype",
            2,
            1 | RESULT_SUBTYPE,
            sc(test_setsubtype),
        ),
        ("test_frombind", -1, 1, sc(test_frombind)),
    ];
    for (name, n, flags, f) in funcs {
        if matches!(f, FuncImpl::Connection(_)) {
            db.create_connection_function_flags(name, n, flags, f);
        } else {
            let _ = db.create_function(name, n, flags, f, false);
        }
    }
}

/// `rankfunc` of test_func.c (`install_fts3_rank_function`): a score from
/// the matchinfo() blob and a weight for each column.
pub(crate) fn rank_func(ctx: &mut FuncContext<'_>, argv: &mut [Mem]) {
    let n_val = argv.len();
    if n_val < 1 {
        ctx.result_error(b"wrong number of arguments to function rank()");
        return;
    }
    let blob = argv[0].value_blob().map(<[u8]>::to_vec).unwrap_or_default();
    let mi: Vec<i32> = blob
        .chunks_exact(4)
        .map(|c| i32::from_ne_bytes([c[0], c[1], c[2], c[3]]))
        .collect();
    let n_mi = mi.len() as i64;
    let (mut n_phrase, mut n_col) = (0i64, 0i64);
    if n_mi >= 2 {
        n_phrase = i64::from(mi[0]);
        n_col = i64::from(mi[1]);
    }
    if n_mi != 2 + 3 * n_col * n_phrase {
        ctx.result_error(b"invalid matchinfo blob passed to function rank()");
        return;
    }
    if n_val as i64 != 1 + n_col {
        ctx.result_error(b"wrong number of arguments to function rank()");
        return;
    }
    let mut score = 0.0f64;
    for ip in 0..n_phrase {
        let base = (2 + ip * n_col * 3) as usize;
        for ic in 0..n_col as usize {
            let hits = mi[base + 3 * ic];
            let global = mi[base + 3 * ic + 1];
            let weight = argv[ic + 1].real_value();
            if hits > 0 {
                score += (f64::from(hits) / f64::from(global)) * weight;
            }
        }
    }
    ctx.result_double(score);
}
