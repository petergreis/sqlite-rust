//! Running VDBE programs against C (Phase 5 step 3a).
//!
//! `tools/golden/vdbe_exec_golden.c` has C compile SELECT statements over
//! bound parameters, prints each program, and runs it with 80 sets of
//! bound values in a UTF-8, a UTF-16le and a UTF-16be database, printing
//! every result register (type bits, value bytes, encoding) or the error.
//! This test loads the same programs into [`Vdbe`], runs them with the same
//! values, and must print the same.

use std::fmt::Write as _;
use std::sync::Arc;

use sqlite3::connection::Connection;
use sqlite3::utf::Encoding;
use sqlite3::vdbe::mem::{flags as mf, CollSeq, Mem};
use sqlite3::vdbe::record::KeyInfo;
use sqlite3::vdbe::{Op, ReadyParams, Step, Vdbe, P4};

fn unhex(s: &str) -> Vec<u8> {
    if s == "-" || s == "N" {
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

fn coll(name: &str, enc: Encoding) -> Option<Arc<CollSeq>> {
    match name {
        "-" => None,
        "BINARY" => Some(Arc::new(CollSeq::binary(enc))),
        "NOCASE" => Some(Arc::new(CollSeq::nocase())),
        "RTRIM" => Some(Arc::new(CollSeq::rtrim())),
        x => panic!("collation {x}"),
    }
}

fn parse_op(f: &[&str], enc: Encoding) -> Op {
    let n = |i: usize| f[i].parse::<i32>().unwrap();
    let p4 = match f[6] {
        "none" => P4::NotUsed,
        "int" => P4::Int32(n(7)),
        "str" => {
            if f[7] == "N" {
                P4::NotUsed
            } else {
                P4::Str(unhex(f[7]))
            }
        }
        "coll" => P4::CollSeq(coll(f[7], enc).unwrap()),
        "keyinfo" => {
            let (nk, nx) = (n(7) as u16, n(8) as u16);
            let mut k = KeyInfo::new(enc, nk, nx);
            for i in 0..(nk + nx) as usize {
                let (c, s) = f[9 + i].split_once(':').unwrap();
                k.coll[i] = coll(c, enc);
                k.sort_flags[i] = s.parse().unwrap();
            }
            P4::KeyInfo(Arc::new(k))
        }
        "intarray" => P4::IntArray(
            f[8..8 + n(7) as usize]
                .iter()
                .map(|x| x.parse().unwrap())
                .collect(),
        ),
        x => panic!("p4 {x}"),
    };
    Op {
        opcode: n(1) as u8,
        p1: n(2),
        p2: n(3),
        p3: n(4),
        p4,
        p5: n(5) as u16,
        comment: None,
    }
}

fn value(f: &[&str]) -> (Mem, usize) {
    match f[0] {
        "int" => (Mem::from_int(f[1].parse().unwrap()), 2),
        "real" => (
            Mem::from_real(f64::from_bits(u64::from_str_radix(f[1], 16).unwrap())),
            2,
        ),
        "text" => (Mem::from_text(&unhex(f[1]), Encoding::Utf8), 2),
        "blob" => (Mem::from_blob(&unhex(f[1])), 2),
        "null" => (Mem::null(), 1),
        "zero" => (Mem::zeroblob(f[1].parse().unwrap()), 2),
        x => panic!("value {x}"),
    }
}

/// A register as `printMem` in the harness shows it.
fn pm(m: &Mem, out: &mut String) {
    let f = m.flags & 0x0c3f;
    write!(out, " [{f:x}").unwrap();
    if f & (mf::INT | mf::INT_REAL) != 0 {
        write!(out, " i{}", m.i).unwrap();
    }
    if f & mf::REAL != 0 {
        write!(out, " r{:016x}", m.r.to_bits()).unwrap();
    }
    if f & (mf::STR | mf::BLOB) != 0 {
        write!(out, " z{}", hex(&m.z)).unwrap();
    }
    if f & mf::STR != 0 {
        write!(out, " e{}", m.enc as i32).unwrap();
    }
    if f & mf::ZERO != 0 {
        write!(out, " n{}", m.n_zero).unwrap();
    }
    out.push(']');
}

#[test]
fn vdbe_exec_matches_c() {
    let golden = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/vdbe_exec.txt"),
    )
    .unwrap();
    let lines: Vec<&str> = golden.lines().collect();
    let mut out = String::new();
    let mut db = Connection::new(Encoding::Utf8);
    let mut v = Vdbe::new();
    let mut i = 0;
    while i < lines.len() {
        let l = lines[i];
        let f: Vec<&str> = l.split(' ').collect();
        i += 1;
        match f[0] {
            "encoding" => {
                db = Connection::new(Encoding::from_code(f[1].parse().unwrap()).unwrap());
                out.push_str(l);
                out.push('\n');
            }
            "limit" => {
                db.limits[sqlite3::connection::limit::LENGTH] = f[1].parse().unwrap();
                out.push_str(l);
                out.push('\n');
            }
            "sql" | "skip" | "prepare" | "hand" => {
                out.push_str(l);
                out.push('\n');
            }
            "ready" => {
                out.push_str(l);
                out.push('\n');
                let n = |k: usize| f[k].parse::<i32>().unwrap();
                v = Vdbe::new();
                v.ops.clear();
                for _ in 0..n(4) {
                    let o: Vec<&str> = lines[i].split(' ').collect();
                    v.ops.push(parse_op(&o, db.enc));
                    out.push_str(lines[i]);
                    out.push('\n');
                    i += 1;
                }
                v.make_ready(ReadyParams {
                    n_mem: n(1),
                    n_tab: n(2),
                    n_var: n(3),
                    ..Default::default()
                });
            }
            "run" => {
                out.push_str(l);
                out.push('\n');
                let mut k = 1;
                let mut p = 1;
                while k < f.len() {
                    let (m, used) = value(&f[k..]);
                    v.bind(p, m, db.enc);
                    p += 1;
                    k += used;
                }
                loop {
                    match v.step(&mut db) {
                        Ok(Step::Row) => {
                            out.push_str("row");
                            for m in v.row() {
                                pm(m, &mut out);
                            }
                            out.push('\n');
                        }
                        Ok(Step::Done) => {
                            out.push_str("done\n");
                            break;
                        }
                        Err(rc) => {
                            let msg = v.api_error_message(&db);
                            writeln!(out, "error {} {}", rc.0, hex(&msg)).unwrap();
                            break;
                        }
                    }
                }
                v.reset(&mut db);
                // Skip C's output for this run.
                while i < lines.len()
                    && matches!(lines[i].split(' ').next(), Some("row" | "done" | "error"))
                {
                    i += 1;
                }
            }
            x => panic!("unexpected line {x}"),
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
