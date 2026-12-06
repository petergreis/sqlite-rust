//! Port of `test/printf.test`.
//!
//! Most of the file is generated into `generated/printf_cases.rs` by
//! `tools/tcl2rust/printf_test.py`: one row per `do_test`, naming the
//! `test1.c` helper it called.  [`run`] reproduces those helpers.  The tests
//! the converter could not translate are ported by hand below, except:
//!
//! * printf-malloc-*: inject `malloc()` failures; Rust aborts instead.
//! * printf-16.* to printf-20.*: run SQL; they wait for the engine.

use sqlite3::printf::{mprintf, snprintf, Arg};

/// A call to one of the TCL test commands from `src/test1.c`.
#[derive(Debug)]
pub enum Call {
    /// `sqlite3_mprintf_int FORMAT A B C`: three C `int`s.
    Int(&'static [u8], [i32; 3]),
    /// `sqlite3_mprintf_int64 FORMAT A B C`: three 64-bit integers.
    Int64(&'static [u8], [i64; 3]),
    /// `sqlite3_mprintf_long FORMAT A B C`: `long`s masked to 32 bits.
    Long(&'static [u8], [i32; 3]),
    /// `sqlite3_mprintf_str FORMAT A B ?STRING?`
    Str(&'static [u8], i32, i32, Option<&'static [u8]>),
    /// `sqlite3_snprintf_str N FORMAT A B ?STRING?`
    SnStr(i32, &'static [u8], i32, i32, Option<&'static [u8]>),
    /// `sqlite3_mprintf_double FORMAT A B R` (R as the bits of an f64)
    Double(&'static [u8], i32, i32, u64),
    /// `sqlite3_mprintf_scaled FORMAT R1 R2`: formats `R1*R2` (as f64 bits).
    Scaled(&'static [u8], u64, u64),
    /// `sqlite3_mprintf_stronly FORMAT STRING`
    StrOnly(&'static [u8], &'static [u8]),
    /// `sqlite3_mprintf_hexdouble FORMAT HEX`: the double with those bits.
    HexDouble(&'static [u8], u64),
    /// `sqlite3_snprintf_int SIZE FORMAT INT`: into a 100-byte buffer that
    /// first holds the alphabet.
    SnInt(i64, &'static [u8], i64),
    /// `sqlite3_mprintf_z_test SEP ARG...`: joins with repeated `%z%s%s`.
    ZTest(&'static [u8], &'static [&'static [u8]]),
}

/// The expected TCL result.
#[derive(Debug)]
pub enum Expect {
    Exact(&'static str),
    /// `/PATTERN/`: an unanchored regular expression made only of literal
    /// characters and `.`.
    Like(&'static str),
}

#[derive(Debug)]
pub struct Case {
    pub name: &'static str,
    pub call: Call,
    pub expect: Expect,
}

#[path = "generated/printf_cases.rs"]
mod cases;

/// The C string a helper hands to TCL: up to the first NUL; NULL is "".
fn cstr(r: Option<Vec<u8>>) -> Vec<u8> {
    let mut r = r.unwrap_or_default();
    if let Some(n) = r.iter().position(|&b| b == 0) {
        r.truncate(n);
    }
    r
}

/// Run a helper as `test1.c` does and return its result bytes.
fn run(call: &Call) -> Vec<u8> {
    let ints = |v: &[i32]| v.iter().map(|&x| Arg::Int(x.into())).collect::<Vec<_>>();
    match call {
        Call::Int(f, a) => cstr(mprintf(f, &ints(a))),
        Call::Int64(f, a) => cstr(mprintf(f, &a.map(Arg::Int))),
        Call::Long(f, a) => cstr(mprintf(f, &a.map(|x| Arg::Int(i64::from(x as u32))))),
        Call::Str(f, a, b, s) => cstr(mprintf(
            f,
            &[Arg::Int((*a).into()), Arg::Int((*b).into()), Arg::Str(*s)],
        )),
        Call::SnStr(n, f, a, b, s) => cstr(Some(snprintf(
            *n as usize,
            f,
            &[Arg::Int((*a).into()), Arg::Int((*b).into()), Arg::Str(*s)],
        ))),
        Call::Double(f, a, b, r) => cstr(mprintf(
            f,
            &[
                Arg::Int((*a).into()),
                Arg::Int((*b).into()),
                Arg::Double(f64::from_bits(*r)),
            ],
        )),
        Call::Scaled(f, r1, r2) => cstr(mprintf(
            f,
            &[Arg::Double(f64::from_bits(*r1) * f64::from_bits(*r2))],
        )),
        Call::StrOnly(f, s) => cstr(mprintf(f, &[Arg::Str(Some(s))])),
        Call::HexDouble(f, bits) => cstr(mprintf(f, &[Arg::Double(f64::from_bits(*bits))])),
        Call::SnInt(n, f, a) => {
            let n = (*n).min(100);
            if n <= 0 {
                // sqlite3_snprintf with n<=0 leaves the buffer alone.
                b"abcdefghijklmnopqrstuvwxyz".to_vec()
            } else {
                cstr(Some(snprintf(n as usize, f, &[Arg::Int(*a)])))
            }
        }
        Call::ZTest(sep, args) => {
            let mut acc: Option<Vec<u8>> = None;
            for (i, a) in args.iter().enumerate() {
                if i > 0 && acc.is_none() {
                    break;
                }
                acc = mprintf(
                    b"%z%s%s",
                    &[
                        Arg::Str(acc.as_deref()),
                        Arg::Str(Some(sep)),
                        Arg::Str(Some(a)),
                    ],
                );
            }
            cstr(acc)
        }
    }
}

/// How TCL turns the C result into a string: valid UTF-8 decodes normally,
/// any other byte becomes the character with that code.
fn tcl_string(b: &[u8]) -> String {
    let mut out = String::new();
    let mut rest = b;
    while !rest.is_empty() {
        match std::str::from_utf8(rest) {
            Ok(s) => {
                out.push_str(s);
                break;
            }
            Err(e) => {
                let (good, bad) = rest.split_at(e.valid_up_to());
                out.push_str(std::str::from_utf8(good).unwrap());
                out.push(char::from(bad[0]));
                rest = &bad[1..];
            }
        }
    }
    out
}

/// Unanchored match where `.` is any character.
fn like(pattern: &str, s: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = s.chars().collect();
    if p.len() > t.len() {
        return false;
    }
    (0..=t.len() - p.len()).any(|i| p.iter().zip(&t[i..]).all(|(a, b)| *a == '.' || a == b))
}

#[test]
fn printf_generated_cases() {
    let mut failures = Vec::new();
    for c in cases::CASES {
        let got = tcl_string(&run(&c.call));
        let ok = match c.expect {
            Expect::Exact(e) => got == e,
            Expect::Like(p) => like(p, &got),
        };
        if !ok {
            failures.push(format!(
                "{}: {:?}\n   got      {got:?}\n   expected {:?}",
                c.name, c.call, c.expect
            ));
        }
    }
    assert!(cases::CASES.len() > 1000);
    assert!(
        failures.is_empty(),
        "{} of {} printf.test cases failed:\n{}",
        failures.len(),
        cases::CASES.len(),
        failures
            .iter()
            .take(20)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    );
}

// ---------------------------------------------------------------------------
// Ported by hand
// ---------------------------------------------------------------------------

fn s(r: Vec<u8>) -> String {
    tcl_string(&r)
}

/// printf-1.17.4 expects `/.*/`: anything, as long as it does not fail.
#[test]
fn printf_1_17_4() {
    let _ = run(&Call::Int(b"abd: %.2147483648d %x %x", [1, 1, 1]));
}

/// printf-3.1 to 3.6 compare with TCL's own `format`, which agrees with C
/// for these string conversions.
#[test]
fn printf_3() {
    let st: &[u8] = b"This is the string";
    let cases: &[(&str, &[u8], i32, i32, &str)] = &[
        (
            "3.1",
            b"A String: (%*.*s)",
            10,
            10,
            "A String: (This is th)",
        ),
        ("3.2", b"A String: (%*.*s)", 10, 5, "A String: (     This )"),
        (
            "3.3",
            b"A String: (%*.*s)",
            -10,
            5,
            "A String: (This      )",
        ),
        (
            "3.4",
            b"%d %d A String: (%s)",
            1,
            2,
            "1 2 A String: (This is the string)",
        ),
        (
            "3.5",
            b"%d %d A String: (%30s)",
            1,
            2,
            "1 2 A String: (            This is the string)",
        ),
        (
            "3.6",
            b"%d %d A String: (%-30s)",
            1,
            2,
            "1 2 A String: (This is the string            )",
        ),
    ];
    for (name, f, a, b, want) in cases {
        assert_eq!(
            s(run(&Call::Str(f, *a, *b, Some(st)))),
            *want,
            "printf-{name}"
        );
    }
    // printf-3.7: a width of 2147483647 exceeds SQLITE_MAX_LENGTH: NULL, so "".
    assert_eq!(
        s(run(&Call::Str(
            b"%d A String: (%*s)",
            1,
            2147483647,
            Some(st)
        ))),
        "",
        "printf-3.7"
    );
}

/// printf-5.1: `%100000s` pads to 100000 characters.
#[test]
fn printf_5_1() {
    let x = run(&Call::Str(b"%d %d %100000s", 0, 0, Some(b"Hello")));
    assert_eq!(x.len(), 100004);
}

/// printf-9.5: a negative `*` width left-justifies `%c`.
#[test]
fn printf_9_5() {
    let fifty = " ".repeat(50);
    assert_eq!(
        s(run(&Call::Int(b"%d %*c", [1, -201, 67]))),
        format!("1 C{}", fifty.repeat(4))
    );
}

/// printf-14.2: `%n` reports the length so far.  There is no pointer to
/// store into in Rust; the output length is what %n would have stored.
#[test]
fn printf_14_2() {
    let out = mprintf(b"%s%n", &[Arg::Str(Some(b"xyzzy")), Arg::Ptr(0)]).unwrap();
    assert_eq!(out.len(), 5);
}

/// printf-14.90.N: `%*.*s` with width N and precision 500.
#[test]
fn printf_14_90() {
    for i in 2..200 {
        let want = format!("{}x", " ".repeat(i as usize - 1));
        assert_eq!(
            s(run(&Call::Str(b"%*.*s", i, 500, Some(b"x")))),
            want,
            "printf-14.90.{i}"
        );
    }
}
