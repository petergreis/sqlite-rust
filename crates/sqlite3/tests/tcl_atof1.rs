//! Port of `test/atof1.test` (atof1-1.*).
//!
//! atof1-1.N.1: text produced by `format %.32e` must convert to exactly the
//! double that TCL's `strtod` gives.  Rust's `str::parse::<f64>` rounds
//! correctly, so it stands in for TCL here.
//!
//! atof1-1.N.2 checks that `CAST(quote($x) AS real)` gives back exactly
//! `$x`.  `quote()` renders a real with `%!.17g`, which goes through
//! `sqlite3FpDecode(x, 17, 20)`.  This port builds the same text from
//! `fp_decode` and converts it back with `atof`.
//!
//! The TCL test uses `expr srand(1)`; this port uses its own fixed-seed
//! generator over the same distribution.
//!
//! atof1-2.* and atof-3.* run SQL and wait for the engine.

use sqlite3::random::Prng;
use sqlite3::util::num::{atof, fp_decode};

/// Uniform in [0, 1), like TCL's `rand()`.
fn rand(p: &mut Prng) -> f64 {
    (p.next_i64() as u64 >> 11) as f64 / (1u64 << 53) as f64
}

/// `%!.17g` as `printf.c` renders it for `quote()`: the shortest of up to 17
/// significant digits that round-trips, in scientific notation.
fn quote_real(x: f64) -> String {
    let d = fp_decode(x, 17, 20);
    let digits = std::str::from_utf8(&d.digits).unwrap();
    let sign = if d.sign == b'-' { "-" } else { "" };
    let (first, rest) = digits.split_at(1);
    let rest = if rest.is_empty() { "0" } else { rest };
    format!("{sign}{first}.{rest}e{}", d.i_dp - 1)
}

#[test]
fn atof1_1() {
    const MXPOW: f64 = 35.0;
    let mut p = Prng::from_seed(&[1; 44]);
    for i in 1..20000 {
        let pow = ((rand(&mut p) - 0.5) * MXPOW) as i32;
        let x = ((rand(&mut p) - 0.5) * 2.0 * rand(&mut p)).powi(pow);
        if !x.is_finite() {
            continue;
        }
        let xf = format!("{x:.32e}");
        let r = atof(xf.as_bytes());
        assert!(r.is_number(), "atof1-1.{i}.1: {xf} not a number");
        assert_eq!(
            r.value.to_bits(),
            xf.parse::<f64>().unwrap().to_bits(),
            "atof1-1.{i}.1: {xf}"
        );
        let q = quote_real(x);
        assert_eq!(
            atof(q.as_bytes()).value.to_bits(),
            x.to_bits(),
            "atof1-1.{i}.2: {x:e} quoted as {q}"
        );
    }
}
