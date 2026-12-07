//! VDBE values and records against C.
//!
//! `tools/golden/vdbe_mem_golden.c` runs about 150 values through every
//! conversion of `vdbemem.c` (and affinity from `vdbe.c`), compares pairs
//! with each built-in collation, inserts rows of them with SQL into a table
//! with every column affinity (in UTF-8 and both UTF-16 databases), reads
//! the stored records back, and compares records with unpacked keys under
//! assorted collations and sort orders.  This test does the same with
//! [`Mem`], [`make_record`] and [`UnpackedRecord`] and must print the same.

use std::fmt::Write as _;
use std::sync::Arc;

use sqlite3::utf::Encoding;
use sqlite3::vdbe::mem::{flags as mf, mem_compare, CollSeq, Mem};
use sqlite3::vdbe::record::{make_record, KeyInfo, UnpackedRecord};

fn unhex(s: &str) -> Vec<u8> {
    if s == "-" {
        return Vec::new();
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

fn hex(a: &[u8]) -> String {
    if a.is_empty() {
        return "-".into();
    }
    a.iter().map(|b| format!("{b:02x}")).collect()
}

fn enc_of(e: i32) -> Encoding {
    Encoding::from_code(e as u8).unwrap()
}

/// `printMem`
fn pm(m: &Mem) -> String {
    let f = m.flags & 0x0d3f;
    let mut s = format!(" f={f:x}");
    if f & (mf::INT | mf::INT_REAL) != 0 {
        write!(s, " i={}", m.i).unwrap();
    }
    if f & mf::REAL != 0 {
        write!(s, " r={:016x}", m.r.to_bits()).unwrap();
    }
    if f & (mf::STR | mf::BLOB) != 0 {
        write!(s, " z={}", hex(&m.z)).unwrap();
    }
    if f & mf::STR != 0 {
        write!(s, " e={}", m.enc as i32).unwrap();
    }
    if f & mf::ZERO != 0 {
        write!(s, " nz={}", m.n_zero).unwrap();
    }
    s
}

/// A value as the harness describes it on a `v` line.
#[derive(Clone)]
enum Val {
    Int(i64),
    Real(f64),
    Text(Encoding, Vec<u8>),
    Blob(Vec<u8>),
    Null,
    Zero(i32),
}

impl Val {
    fn parse(rest: &[&str]) -> Val {
        match rest[0] {
            "int" => Val::Int(rest[1].parse().unwrap()),
            "real" => Val::Real(f64::from_bits(u64::from_str_radix(rest[1], 16).unwrap())),
            "text" => Val::Text(enc_of(rest[1].parse().unwrap()), unhex(rest[2])),
            "blob" => Val::Blob(unhex(rest[1])),
            "null" => Val::Null,
            "zero" => Val::Zero(rest[1].parse().unwrap()),
            x => panic!("{x}"),
        }
    }

    /// `makeMem`
    fn mem(&self) -> Mem {
        match self {
            Val::Int(i) => Mem::from_int(*i),
            Val::Real(r) => Mem::from_real(*r),
            Val::Text(e, z) => Mem::from_text(z, *e),
            Val::Blob(z) => Mem::from_blob(z),
            Val::Null => Mem::null(),
            Val::Zero(n) => Mem::zeroblob(*n),
        }
    }

    /// The value as `sqlite3_bind_*` leaves it in a database of `enc`.
    /// `sqlite3_bind_text16` and `_text64` drop an odd trailing byte of
    /// UTF-16 text.
    fn bound(&self, enc: Encoding) -> Mem {
        if let Val::Text(e, z) = self {
            let n = if *e == Encoding::Utf8 {
                z.len()
            } else {
                z.len() & !1
            };
            let mut m = Mem::from_text(&z[..n], *e);
            m.change_encoding(enc);
            return m;
        }
        self.mem()
    }
}

const ENCS: [i32; 3] = [1, 2, 3];
const AFFS: [u8; 7] = [0x40, 0x41, 0x42, 0x43, 0x44, 0x45, 0x46];

fn values_section(vals: &[Val], out: &mut String) {
    for (k, v) in vals.iter().enumerate() {
        let m = v.mem();
        writeln!(out, "mem{}", pm(&m)).unwrap();
        writeln!(out, "type {}", m.value_type()).unwrap();
        writeln!(out, "int {}", m.int_value()).unwrap();
        writeln!(out, "real {:016x}", m.real_value().to_bits()).unwrap();
        writeln!(
            out,
            "bool {} {}",
            m.boolean_value(false) as i32,
            m.boolean_value(true) as i32
        )
        .unwrap();
        for e in ENCS {
            for force in 0..2 {
                let mut m = v.mem();
                if m.flags & (mf::INT | mf::REAL | mf::INT_REAL) != 0 {
                    m.stringify(enc_of(e), force == 1);
                    writeln!(out, "str {e} {force}{}", pm(&m)).unwrap();
                    let e2 = ENCS[(e as usize + force) % 3];
                    let y = if m.value_text(enc_of(e2)).is_some() {
                        "y"
                    } else {
                        "n"
                    };
                    writeln!(out, "strtext {e2} {y}{}", pm(&m)).unwrap();
                }
            }
            let mut m = v.mem();
            let y = if m.value_text(enc_of(e)).is_some() {
                "y"
            } else {
                "n"
            };
            writeln!(out, "text {e} {y}{}", pm(&m)).unwrap();
        }
        let mut m = v.mem();
        m.numerify();
        writeln!(out, "numerify{}", pm(&m)).unwrap();
        let mut m = v.mem();
        m.integerify();
        writeln!(out, "integerify{}", pm(&m)).unwrap();
        let mut m = v.mem();
        m.realify();
        writeln!(out, "realify{}", pm(&m)).unwrap();
        let mut m = v.mem();
        if m.flags & (mf::REAL | mf::INT_REAL) != 0 {
            m.integer_affinity();
            writeln!(out, "intaff{}", pm(&m)).unwrap();
        }
        let mut m = v.mem();
        let t = m.value_numeric_type();
        writeln!(out, "numtype {t}{}", pm(&m)).unwrap();
        let mut m = v.mem();
        let t = m.numeric_type();
        write!(out, "ntype {t}").unwrap();
        if t & mf::INT != 0 {
            write!(out, " {}", m.i).unwrap();
        }
        if t & mf::REAL != 0 {
            write!(out, " {:016x}", m.r.to_bits()).unwrap();
        }
        out.push('\n');
        for (a, &af) in AFFS.iter().enumerate() {
            for (ei, e) in ENCS.into_iter().enumerate() {
                if ei == 2 && a != 2 && a != 1 {
                    continue;
                }
                let mut m = v.mem();
                m.cast(af, enc_of(e));
                writeln!(out, "cast {} {e}{}", af as char, pm(&m)).unwrap();
                let mut m = v.mem();
                m.apply_affinity(af, enc_of(e));
                writeln!(out, "aff {} {e}{}", af as char, pm(&m)).unwrap();
            }
        }
        let _ = k;
    }
}

#[test]
fn vdbe_values_and_records_match_c() {
    let golden = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/vdbe_mem.txt"),
    )
    .unwrap();
    let lines: Vec<&str> = golden.lines().collect();
    let mut vals: Vec<Val> = Vec::new();
    let mut out = String::new();
    let mut i = 0;
    // Part 1: values, one block per `v` line.
    while i < lines.len() && !lines[i].starts_with("cmp ") {
        let l = lines[i];
        if let Some(rest) = l.strip_prefix("v ") {
            let f: Vec<&str> = rest.split(' ').collect();
            vals.push(Val::parse(&f[1..]));
            out.push_str(l);
            out.push('\n');
            values_section(&vals[vals.len() - 1..], &mut out);
        }
        i += 1;
    }
    let colls = [
        None,
        Some(CollSeq::binary(Encoding::Utf8)),
        Some(CollSeq::nocase()),
        Some(CollSeq::rtrim()),
    ];
    // Comparisons, then records.
    while i < lines.len() {
        let l = lines[i];
        let f: Vec<&str> = l.split(' ').collect();
        match f[0] {
            "cmp" => {
                let (a, b): (usize, usize) = (f[1].parse().unwrap(), f[2].parse().unwrap());
                let (ma, mb) = (vals[a].mem(), vals[b].mem());
                write!(out, "cmp {a} {b}").unwrap();
                for c in &colls {
                    write!(out, " {}", mem_compare(&ma, &mb, c.as_ref()).signum()).unwrap();
                }
                out.push('\n');
                i += 1;
            }
            "records" => {
                let enc = enc_of(f[1].parse().unwrap());
                out.push_str(l);
                out.push('\n');
                i += 1;
                i = records_section(&lines, i, enc, &vals, &mut out);
            }
            "wide" => {
                let enc = enc_of(f[1].parse().unwrap());
                out.push_str(l);
                out.push('\n');
                i += 1;
                i = wide_section(&lines, i, enc, &vals, &mut out);
            }
            _ => panic!("unexpected line {l}"),
        }
    }
    let expected: String = lines.iter().map(|l| format!("{l}\n")).collect();
    if out != expected {
        for (n, (g, e)) in out.lines().zip(expected.lines()).enumerate() {
            assert_eq!(g, e, "first difference at line {}", n + 1);
        }
        assert_eq!(out.lines().count(), expected.lines().count());
    }
}

/// One `records` section: rows, the stored records, then comparisons.
fn records_section(
    lines: &[&str],
    mut i: usize,
    enc: Encoding,
    vals: &[Val],
    out: &mut String,
) -> usize {
    let mut rows: Vec<Vec<usize>> = Vec::new();
    while lines[i].starts_with("row ") {
        let f: Vec<&str> = lines[i].split(' ').collect();
        rows.push(f[2..].iter().map(|x| x.parse().unwrap()).collect());
        out.push_str(lines[i]);
        out.push('\n');
        i += 1;
    }
    // The records Rust builds for the rows.
    let mut recs: Vec<Vec<u8>> = Vec::new();
    for (r, row) in rows.iter().enumerate() {
        let mut fields: Vec<Mem> = row.iter().map(|&k| vals[k].bound(enc)).collect();
        let mut rec = make_record(&mut fields, Some(b"DBAECA"), 4, enc).unwrap();
        rec.expand_blob();
        writeln!(out, "rec {} {}", r + 1, hex(&rec.z)).unwrap();
        recs.push(rec.z);
    }
    while i < lines.len() && lines[i].starts_with("rec ") {
        i += 1;
    }
    // Comparisons.
    while i < lines.len() && lines[i].starts_with("keyinfo ") {
        let f: Vec<&str> = lines[i].split(' ').collect();
        out.push_str(lines[i]);
        out.push('\n');
        let mut ki = KeyInfo::new(enc, 6, 0);
        for (k, spec) in f[2..].iter().enumerate() {
            let (cc, sf) = spec.split_once(':').unwrap();
            ki.coll[k] = match cc {
                "0" => None,
                "1" => Some(Arc::new(CollSeq::binary(enc))),
                "2" => Some(Arc::new(CollSeq::nocase())),
                _ => Some(Arc::new(CollSeq::rtrim())),
            };
            ki.sort_flags[k] = sf.parse().unwrap();
        }
        let ki = Arc::new(ki);
        i += 1;
        while i < lines.len() && lines[i].starts_with("rc ") {
            let f: Vec<i64> = lines[i][3..]
                .split(' ')
                .map(|x| x.parse().unwrap())
                .collect();
            let (a, b, n_field, dflt) = (f[0] as usize, f[1] as usize, f[2] as u16, f[3] as i8);
            let mut p = UnpackedRecord::from_record(ki.clone(), &recs[b]);
            if n_field < p.n_field {
                p.n_field = n_field;
            }
            p.default_rc = dflt;
            p.err_code = sqlite3::error::ErrorCode::OK;
            let rc1 = p.compare_with_skip(&recs[a], false);
            let e1 = p.err_code.0;
            p.err_code = sqlite3::error::ErrorCode::OK;
            p.find_compare();
            let rc2 = p.compare(&recs[a]);
            let e2 = p.err_code.0;
            writeln!(
                out,
                "rc {a} {b} {n_field} {dflt} {} {e1} {} {e2}",
                rc1.signum(),
                rc2.signum()
            )
            .unwrap();
            i += 1;
        }
    }
    i
}

/// One `wide` section: 70-column rows (no column affinity) and their records.
fn wide_section(
    lines: &[&str],
    mut i: usize,
    enc: Encoding,
    vals: &[Val],
    out: &mut String,
) -> usize {
    let mut recs = String::new();
    let mut n = 0;
    while i < lines.len() && lines[i].starts_with("wrow ") {
        let f: Vec<&str> = lines[i].split(' ').collect();
        out.push_str(lines[i]);
        out.push('\n');
        let mut fields: Vec<Mem> = f[2..]
            .iter()
            .map(|x| vals[x.parse::<usize>().unwrap()].bound(enc))
            .collect();
        let mut rec = make_record(&mut fields, None, 4, enc).unwrap();
        rec.expand_blob();
        n += 1;
        writeln!(recs, "wrec {n} {}", hex(&rec.z)).unwrap();
        i += 1;
    }
    out.push_str(&recs);
    while i < lines.len() && lines[i].starts_with("wrec ") {
        i += 1;
    }
    i
}
