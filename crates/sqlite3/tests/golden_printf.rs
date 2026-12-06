//! Compares the `printf.c` port with output from the C code, in three
//! settings: `sqlite3_mprintf` (M), `sqlite3_snprintf` into a small buffer
//! (S<size>) and a growable builder with a small length limit (A<limit>).

mod common;
use common::{records, show, unhex, Mismatches};
use sqlite3::printf::{Arg, StrAccum, SQLITE_MAX_LENGTH};

/// 64-bit FNV-1a, which the harness records for results over 200 bytes.
fn fnv1a(b: &[u8]) -> u64 {
    b.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &c| {
        (h ^ u64::from(c)).wrapping_mul(0x100_0000_01b3)
    })
}

fn result_field(r: Option<&[u8]>) -> String {
    match r {
        None => "~".into(),
        Some(b) if b.len() > 200 => format!("#{}:{:016x}", b.len(), fnv1a(b)),
        Some(b) => common::hex(b),
    }
}

#[test]
fn printf_matches_c() {
    let mut m = Mismatches::default();
    for r in records("printf.txt") {
        let (mode, fmt, args_s, rc_s, want) = (&r[0], unhex(&r[1]), &r[2], &r[3], &r[4]);
        let strings: Vec<Option<Vec<u8>>> = args_s
            .split(',')
            .filter(|a| a.starts_with("s:"))
            .map(|a| match &a[2..] {
                "~" => None,
                h => Some(unhex(h)),
            })
            .collect();
        let mut next_str = strings.iter();
        let args: Vec<Arg<'_>> = if args_s == "-" {
            Vec::new()
        } else {
            args_s
                .split(',')
                .map(|a| {
                    let (t, v) = a.split_at(2);
                    match t {
                        "i:" | "L:" => Arg::Int(v.parse().unwrap()),
                        "u:" => Arg::Int(v.parse::<u32>().unwrap().into()),
                        "U:" => Arg::Int(v.parse::<u64>().unwrap() as i64),
                        "p:" => Arg::Ptr(usize::from_str_radix(v, 16).unwrap()),
                        "d:" => Arg::Double(f64::from_bits(u64::from_str_radix(v, 16).unwrap())),
                        "s:" => Arg::Str(next_str.next().unwrap().as_deref()),
                        _ => panic!("bad arg {a}"),
                    }
                })
                .collect()
        };
        let mut acc = match mode.as_bytes()[0] {
            b'M' => StrAccum::for_mprintf(SQLITE_MAX_LENGTH),
            b'S' => StrAccum::fixed(mode[1..].parse().unwrap()),
            b'A' => StrAccum::new(mode[1..].parse().unwrap()),
            _ => panic!("bad mode {mode}"),
        };
        acc.appendf(&fmt, &args);
        let rc = acc.error().map_or(0, |e| e.code());
        let got = if mode.starts_with('S') {
            Some(acc.as_bytes().to_vec())
        } else {
            acc.finish()
        };
        let got_s = result_field(got.as_deref());
        m.check(rc.to_string() == *rc_s && got_s == *want, || {
            format!(
                "{mode} fmt={} args={args_s}:\n   rust rc={rc} {} \n   C    rc={rc_s} {}",
                show(&fmt),
                got.as_deref().map_or("NULL".into(), show),
                if want.starts_with('#') || want == "~" {
                    want.clone()
                } else {
                    show(&unhex(want))
                }
            )
        });
    }
    m.finish("printf");
}
