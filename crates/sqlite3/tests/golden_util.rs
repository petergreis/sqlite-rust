//! Compares the `util.c` ports with output from the C functions.

mod common;
use common::{hex, records, show, unhex, Mismatches};
use sqlite3::utf::Encoding;
use sqlite3::util::logest::{log_est, log_est_add, log_est_from_double, log_est_to_int};
use sqlite3::util::num::{atof, atoi64, dec_or_hex_to_i64, fp_decode, get_int32, get_uint32};
use sqlite3::util::strings::{str_icmp, str_ihash, strnicmp};
use sqlite3::util::varint::{encode_varint, get_varint, get_varint32, varint_len};

#[test]
fn atof_matches_c() {
    let mut m = Mismatches::default();
    for r in records("atof.txt") {
        let input = unhex(&r[0]);
        let rc: i32 = r[1].parse().unwrap();
        let bits = u64::from_str_radix(&r[2], 16).unwrap();
        let got = atof(&input);
        m.check(got.rc == rc && got.value.to_bits() == bits, || {
            format!(
                "atof({}) = ({}, {:016x}), C gives ({rc}, {bits:016x})",
                show(&input),
                got.rc,
                got.value.to_bits()
            )
        });
    }
    m.finish("sqlite3AtoF");
}

#[test]
fn integer_parsing_matches_c() {
    let mut m = Mismatches::default();
    for r in records("atoi.txt") {
        let input = unhex(&r[1]);
        let a: i64 = r[2].parse().unwrap();
        let b: i64 = r[3].parse().unwrap();
        match r[0].as_str() {
            "a8" | "a16le" | "a16be" => {
                let enc = match r[0].as_str() {
                    "a8" => Encoding::Utf8,
                    "a16le" => Encoding::Utf16le,
                    _ => Encoding::Utf16be,
                };
                let (v, st) = atoi64(&input, enc);
                m.check(st.code() as i64 == a && v == b, || {
                    format!(
                        "atoi64({}, {enc:?}) = ({}, {v}), C gives ({a}, {b})",
                        show(&input),
                        st.code()
                    )
                });
            }
            "dh" => {
                let (v, st) = dec_or_hex_to_i64(&input);
                m.check(st.code() as i64 == a && v == b, || {
                    format!(
                        "dec_or_hex({}) = ({}, {v}), C gives ({a}, {b})",
                        show(&input),
                        st.code()
                    )
                });
            }
            "i32" => {
                let got = get_int32(&input);
                let want = (a != 0).then_some(b as i32);
                m.check(got == want, || {
                    format!("get_int32({}) = {got:?}, C gives {want:?}", show(&input))
                });
            }
            "u32" => {
                let got = get_uint32(&input);
                let want = (a != 0).then_some(b as u32);
                m.check(got == want, || {
                    format!("get_uint32({}) = {got:?}, C gives {want:?}", show(&input))
                });
            }
            other => panic!("unknown record {other}"),
        }
    }
    m.finish("integer parsing");
}

#[test]
fn fp_decode_matches_c() {
    let mut m = Mismatches::default();
    for r in records("fpdecode.txt") {
        let x = f64::from_bits(u64::from_str_radix(&r[0], 16).unwrap());
        let i_round: i32 = r[1].parse().unwrap();
        let mx: i32 = r[2].parse().unwrap();
        let sign = r[3].as_bytes()[0];
        let special: u8 = r[4].parse().unwrap();
        let digits = unhex(&r[5]);
        let i_dp: i32 = r[6].parse().unwrap();
        let d = fp_decode(x, i_round, mx);
        // C leaves iDP/digits meaningless for Inf/NaN apart from n=0, iDP=0.
        m.check(
            d.sign == sign && d.is_special == special && d.digits == digits && d.i_dp == i_dp,
            || {
                format!(
                    "fp_decode({x:e}, {i_round}, {mx}) = ({} {} {} {}), C gives ({} {special} {} {i_dp})",
                    d.sign as char,
                    d.is_special,
                    show(&d.digits),
                    d.i_dp,
                    sign as char,
                    show(&digits)
                )
            },
        );
    }
    m.finish("sqlite3FpDecode");
}

#[test]
fn varints_match_c() {
    let mut m = Mismatches::default();
    for r in records("varint.txt") {
        if r[0] == "get" {
            let buf = unhex(&r[1]);
            let n: usize = r[2].parse().unwrap();
            let v = u64::from_str_radix(&r[3], 16).unwrap();
            let n32: usize = r[4].parse().unwrap();
            let v32: u32 = r[5].parse().unwrap();
            m.check(get_varint(&buf) == (v, n), || {
                format!("get_varint({}) differs", hex(&buf))
            });
            m.check(get_varint32(&buf) == (v32, n32), || {
                format!(
                    "get_varint32({}) = {:?}, C gives ({v32}, {n32})",
                    hex(&buf),
                    get_varint32(&buf)
                )
            });
        } else {
            let v = u64::from_str_radix(&r[0], 16).unwrap();
            let enc = unhex(&r[1]);
            let len: usize = r[2].parse().unwrap();
            let v32: u32 = r[3].parse().unwrap();
            let n32: usize = r[4].parse().unwrap();
            let (buf, n) = encode_varint(v);
            m.check(buf[..n] == enc[..], || {
                format!("put_varint({v:#x}) = {}, C gives {}", hex(&buf[..n]), r[1])
            });
            m.check(get_varint(&enc) == (v, n), || {
                format!("get_varint({}) differs", r[1])
            });
            m.check(varint_len(v) == len, || {
                format!("varint_len({v:#x}) = {}, C gives {len}", varint_len(v))
            });
            m.check(get_varint32(&enc) == (v32, n32), || {
                format!("get_varint32({}) differs", r[1])
            });
        }
    }
    m.finish("varints");
}

#[test]
fn log_est_matches_c() {
    let mut m = Mismatches::default();
    for r in records("logest.txt") {
        match r[0].as_str() {
            "est" => {
                let x: u64 = r[1].parse().unwrap();
                let want: i16 = r[2].parse().unwrap();
                m.check(log_est(x) == want, || {
                    format!("log_est({x}) = {}, C gives {want}", log_est(x))
                });
            }
            "toint" => {
                let x: i16 = r[1].parse().unwrap();
                let want: u64 = r[2].parse().unwrap();
                m.check(log_est_to_int(x) == want, || {
                    format!(
                        "log_est_to_int({x}) = {}, C gives {want}",
                        log_est_to_int(x)
                    )
                });
            }
            "add" => {
                let a: i16 = r[1].parse().unwrap();
                let b: i16 = r[2].parse().unwrap();
                let want: i16 = r[3].parse().unwrap();
                m.check(log_est_add(a, b) == want, || {
                    format!("log_est_add({a},{b}) differs")
                });
            }
            "dbl" => {
                let x = f64::from_bits(u64::from_str_radix(&r[1], 16).unwrap());
                let want: i16 = r[2].parse().unwrap();
                m.check(log_est_from_double(x) == want, || {
                    format!(
                        "log_est_from_double({x:e}) = {}, C gives {want}",
                        log_est_from_double(x)
                    )
                });
            }
            other => panic!("unknown record {other}"),
        }
    }
    m.finish("LogEst");
}

#[test]
fn case_insensitive_compare_matches_c() {
    let mut m = Mismatches::default();
    for r in records("strings.txt") {
        match r[0].as_str() {
            "icmp" => {
                let (a, b) = (unhex(&r[1]), unhex(&r[2]));
                let want: i32 = r[3].parse().unwrap();
                m.check(str_icmp(&a, &b) == want, || {
                    format!("str_icmp({}, {}) differs", show(&a), show(&b))
                });
            }
            "nicmp" => {
                let (a, b) = (unhex(&r[1]), unhex(&r[2]));
                let n: i32 = r[3].parse().unwrap();
                let want: i32 = r[4].parse().unwrap();
                let got = strnicmp(Some(&a), Some(&b), n);
                m.check(got == want, || {
                    format!(
                        "strnicmp({}, {}, {n}) = {got}, C gives {want}",
                        show(&a),
                        show(&b)
                    )
                });
            }
            "ihash" => {
                let a = unhex(&r[1]);
                let want: u8 = r[2].parse().unwrap();
                m.check(str_ihash(&a) == want, || {
                    format!("str_ihash({}) differs", show(&a))
                });
            }
            other => panic!("unknown record {other}"),
        }
    }
    m.finish("string compare");
}
