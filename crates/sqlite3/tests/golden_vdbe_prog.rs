//! Building and listing VDBE programs against C.
//!
//! `tools/golden/vdbe_prog_golden.c` prints the opcode table, then builds
//! 300 random programs (with trigger subprograms) through C's
//! program-building API, printing each call and what it returned, and
//! finally each program's flags, `sqlite3VdbePrintOp` lines, `EXPLAIN`
//! listing and `EXPLAIN QUERY PLAN` listings.  This test makes the same
//! calls on [`Vdbe`] and must print the same.

use std::fmt::Write as _;
use std::sync::Arc;

use sqlite3::utf::Encoding;
use sqlite3::vdbe::mem::{CollSeq, Mem};
use sqlite3::vdbe::opcodes::{
    MX_JUMP_OPCODE, N_OPCODE, op, opcode_name, opcode_property, opcode_synopsis,
};
use sqlite3::vdbe::program::{
    FuncDef, Load, OpTemplate, P4, SubProgram, SubRef, SubrtnSig, print_op,
};
use sqlite3::vdbe::record::KeyInfo;
use sqlite3::vdbe::{ListRow, Lister, Vdbe};

fn unhex(s: &str) -> Option<Vec<u8>> {
    match s {
        "N" => None,
        "-" => Some(Vec::new()),
        _ => Some(
            (0..s.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
                .collect(),
        ),
    }
}

fn hexz(a: Option<&[u8]>) -> String {
    match a {
        None => "N".into(),
        Some([]) => "-".into(),
        Some(a) => a.iter().map(|b| format!("{b:02x}")).collect(),
    }
}

fn int(s: &str) -> i32 {
    s.parse().unwrap()
}

struct Pools {
    colls: Vec<Arc<CollSeq>>,
    funcs: Vec<Arc<FuncDef>>,
    subs: Vec<Arc<SubProgram>>,
}

/// Parses a P4 description starting at `f[0]`; returns it and the number
/// of fields used.
fn parse_p4(f: &[&str], pools: &Pools) -> (P4, usize) {
    match f[0] {
        "none" => (P4::NotUsed, 1),
        "int" => (P4::Int32(int(f[1])), 2),
        "str" => {
            let z = unhex(f[1]).unwrap();
            let n = int(f[2]);
            (
                if n < 0 {
                    P4::Str(z)
                } else {
                    P4::str_n(Some(&z), n)
                },
                3,
            )
        }
        "nullstr" => (P4::str_n(None, int(f[1]).max(0)), 2),
        "coll" => (P4::CollSeq(pools.colls[int(f[1]) as usize].clone()), 2),
        "func" => (P4::FuncDef(pools.funcs[int(f[1]) as usize].clone()), 2),
        "keyinfo" => {
            let (nk, nx) = (int(f[1]) as u16, int(f[2]) as u16);
            let mut k = KeyInfo::new(Encoding::Utf8, nk, nx);
            for i in 0..(nk + nx) as usize {
                let (c, s) = f[3 + i].split_once(':').unwrap();
                let c = int(c);
                k.coll[i] = if c < 0 {
                    None
                } else {
                    Some(pools.colls[c as usize].clone())
                };
                k.sort_flags[i] = int(s) as u8;
            }
            (P4::KeyInfo(Arc::new(k)), 3 + (nk + nx) as usize)
        }
        "mem" => match f[1] {
            "int" => (P4::Mem(Box::new(Mem::from_int(f[2].parse().unwrap()))), 3),
            "real" => (
                P4::Mem(Box::new(Mem::from_real(f64::from_bits(
                    u64::from_str_radix(f[2], 16).unwrap(),
                )))),
                3,
            ),
            "text" => (
                P4::Mem(Box::new(Mem::from_text(
                    &unhex(f[2]).unwrap(),
                    Encoding::Utf8,
                ))),
                3,
            ),
            "null" => (P4::Mem(Box::new(Mem::null())), 2),
            _ => (P4::Mem(Box::new(Mem::from_blob(b"ab"))), 2),
        },
        "intarray" => {
            let n = int(f[1]) as usize;
            (
                P4::IntArray(f[2..2 + n].iter().map(|x| x.parse().unwrap()).collect()),
                2 + n,
            )
        }
        "sub" => (
            P4::SubProgram(SubRef::new(&pools.subs[int(f[1]) as usize])),
            2,
        ),
        "sig" => {
            let s = SubrtnSig {
                sel_id: int(f[1]),
                complete: false,
                aff: String::from_utf8(unhex(f[2]).unwrap()).unwrap(),
                i_table: 0,
                i_addr: 0,
                reg_return: 0,
            };
            (P4::SubrtnSig(Box::new(s)), 3)
        }
        x => panic!("p4 {x}"),
    }
}

/// Makes the call a build line describes; returns its result if it has one.
fn replay(v: &mut Vdbe, f: &[&str], pools: &Pools) -> Option<i64> {
    let n = |i: usize| int(f[i]);
    let r = match f[0] {
        "add3" => v.add_op3(n(1) as u8, n(2), n(3), n(4)).into(),
        "add4int" => v.add_op4_int(n(1) as u8, n(2), n(3), n(4), n(5)).into(),
        "add4" => {
            let (p4, _) = parse_p4(&f[5..], pools);
            v.add_op4(n(1) as u8, n(2), n(3), n(4), p4).into()
        }
        "label" => v.make_label().into(),
        "resolve" => {
            v.resolve_label(n(1));
            return None;
        }
        "jumphere" => {
            v.jump_here(n(1));
            return None;
        }
        "changeop" => {
            v.change_opcode(n(1), n(2) as u8);
            return None;
        }
        "change1" => {
            v.change_p1(n(1), n(2));
            return None;
        }
        "change2" => {
            v.change_p2(n(1), n(2));
            return None;
        }
        "change3" => {
            v.change_p3(n(1), n(2));
            return None;
        }
        "change5" => {
            v.change_p5(n(1) as u16);
            return None;
        }
        "tonoop" => i64::from(v.change_to_noop(n(1))),
        "delprior" => i64::from(v.delete_prior_opcode(n(1) as u8)),
        "comment" => {
            v.comment(unhex(f[1]).unwrap());
            return None;
        }
        "noopcomment" => {
            v.noop_comment(unhex(f[1]).unwrap());
            return None;
        }
        "int64" => v.add_int64(n(1), f[2].parse().unwrap()).into(),
        "double" => v
            .add_double(n(1), f64::from_bits(u64::from_str_radix(f[2], 16).unwrap()))
            .into(),
        "goto" => v.goto(n(1)).into(),
        "loadstring" => {
            let z = String::from_utf8(unhex(f[2]).unwrap()).unwrap();
            v.load_string(n(1), &z).into()
        }
        "multiload" => {
            let strs: Vec<Option<String>> = f[3..]
                .iter()
                .map(|x| {
                    x.strip_prefix("s:")
                        .and_then(|h| unhex(h).map(|b| String::from_utf8(b).unwrap()))
                })
                .collect();
            let loads: Vec<Load<'_>> = f[3..]
                .iter()
                .zip(&strs)
                .map(|(x, s)| {
                    if x.starts_with("s:") {
                        Load::S(s.as_deref())
                    } else {
                        Load::I(int(&x[2..]))
                    }
                })
                .collect();
            v.multi_load(n(1), &loads, n(2) == 1);
            return None;
        }
        "explainpop" => {
            v.explain_pop();
            return None;
        }
        "explain" => v.explain(n(1) == 1, unhex(f[2]).unwrap()).into(),
        "oplist" => {
            let list: Vec<OpTemplate> = f[1..]
                .iter()
                .take_while(|x| **x != "=")
                .map(|x| {
                    let p: Vec<i32> = x.split(':').map(int).collect();
                    OpTemplate {
                        opcode: p[0] as u8,
                        p1: p[1] as i8,
                        p2: p[2] as i8,
                        p3: p[3] as i8,
                    }
                })
                .collect();
            v.add_op_list(&list).into()
        }
        "endcoroutine" => {
            v.end_coroutine(n(1));
            return None;
        }
        "runonlyonce" => {
            v.run_only_once();
            return None;
        }
        "reusable" => {
            v.reusable();
            return None;
        }
        "typeofcolumn" => {
            v.typeof_column(n(1));
            return None;
        }
        "jumphereorpop" => {
            v.jump_here_or_pop_inst(n(1));
            return None;
        }
        "funccall" => {
            let func = pools.funcs[n(5) as usize].clone();
            v.add_function_call(n(1), n(2), n(3), n(4), func, n(6))
                .into()
        }
        "parseschema" => {
            let w = unhex(f[2]).map(|b| String::from_utf8(b).unwrap());
            v.add_parse_schema_op(n(1), w.as_deref().map(str::as_bytes), n(3) as u16, 2);
            return None;
        }
        "appendp4" => {
            if f.last() != Some(&"skip") {
                v.append_p4(parse_p4(&f[1..], pools).0);
            }
            return None;
        }
        "changep4" => {
            v.change_p4(n(1), parse_p4(&f[2..], pools).0);
            return None;
        }
        "program" => {
            let sp = pools.subs[n(4) as usize].clone();
            v.link_sub_program(sp.clone());
            v.add_op4(
                op::PROGRAM,
                n(1),
                n(2),
                n(3),
                P4::SubProgram(SubRef::new(&sp)),
            )
            .into()
        }
        x => panic!("unknown call {x}"),
    };
    Some(r)
}

fn listing(v: &Vdbe, out: &mut String) {
    for (i, o) in v.ops.iter().enumerate() {
        out.push_str(&String::from_utf8(print_op(i as i32, o, true)).unwrap());
    }
    for mode in 0..3 {
        writeln!(out, "listing {mode}").unwrap();
        let mut l = if mode == 0 {
            Lister::new(1, false)
        } else {
            Lister::new(2, mode == 2)
        };
        while let Some(row) = l.next_row(&v.ops) {
            match row {
                ListRow::Op {
                    addr,
                    opcode,
                    p1,
                    p2,
                    p3,
                    p4,
                    p5,
                    comment,
                } => writeln!(
                    out,
                    "L {addr} {opcode} {p1} {p2} {p3} {} {p5} {}",
                    hexz(p4.as_deref()),
                    hexz(comment.as_deref())
                )
                .unwrap(),
                ListRow::Plan {
                    id,
                    parent,
                    notused,
                    detail,
                } => {
                    writeln!(out, "Q {id} {parent} {notused} {}", hexz(detail.as_deref())).unwrap()
                }
            }
        }
    }
}

#[test]
fn vdbe_programs_match_c() {
    let golden = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/vdbe_prog.txt"),
    )
    .unwrap();
    let lines: Vec<&str> = golden.split_inclusive('\n').collect();
    let mut out = String::new();
    let mut pools = Pools {
        colls: Vec::new(),
        funcs: Vec::new(),
        subs: Vec::new(),
    };
    let mut v = Vdbe::new();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i].trim_end_matches('\n');
        let f: Vec<&str> = line.split(' ').collect();
        i += 1;
        match f[0] {
            "mxjump" => writeln!(out, "mxjump {MX_JUMP_OPCODE}").unwrap(),
            "opcode" => {
                let k = int(f[1]) as u8;
                assert!((k as usize) < N_OPCODE);
                let syn = opcode_synopsis(k).as_bytes();
                writeln!(
                    out,
                    "opcode {k} {} {} {}",
                    opcode_name(k),
                    hexz(Some(syn)),
                    opcode_property(k)
                )
                .unwrap();
            }
            "coll" => {
                let name = String::from_utf8(unhex(f[2]).unwrap()).unwrap();
                let enc = Encoding::from_code(int(f[3]) as u8).unwrap();
                let mut c = CollSeq::binary(enc);
                c.name = name;
                pools.colls.push(Arc::new(c));
                out.push_str(lines[i - 1]);
            }
            "func" => {
                let name = String::from_utf8(unhex(f[2]).unwrap()).unwrap();
                pools.funcs.push(Arc::new(FuncDef {
                    name,
                    n_arg: int(f[3]) as i16,
                    func_flags: 0,
                    imp: Default::default(),
                }));
                out.push_str(lines[i - 1]);
            }
            "prog" => {
                pools.subs.clear();
                out.push_str(lines[i - 1]);
            }
            "sub" | "main" => {
                v = Vdbe::new();
                v.explain = int(f[f.len() - 1]) as u8;
                out.push_str(lines[i - 1]);
            }
            "endsub" => {
                let (ops, n_max) = v.take_op_array(0);
                let flags = i32::from(v.read_only) * 2 + i32::from(v.is_reader);
                writeln!(out, "endsub {} {n_max} {flags}", ops.len()).unwrap();
                pools.subs.push(Arc::new(SubProgram::with_body(
                    ops,
                    0,
                    0,
                    pools.subs.len() + 1,
                )));
            }
            "resolve2" => {
                let n_max = v.resolve_p2_values(int(f[1]));
                writeln!(
                    out,
                    "resolve2 {} = {n_max} {} {}",
                    f[1],
                    i32::from(v.read_only),
                    i32::from(v.is_reader)
                )
                .unwrap();
                listing(&v, &mut out);
                // Skip C's listing (its lines may hold newlines from P4).
                while i < lines.len() && !lines[i].starts_with("prog ") {
                    i += 1;
                }
            }
            _ => {
                let r = replay(&mut v, &f, &pools);
                match (r, line.split_once(" = ")) {
                    (Some(r), Some((head, _))) => writeln!(out, "{head} = {r}").unwrap(),
                    _ => out.push_str(lines[i - 1]),
                }
            }
        }
    }
    if out != golden {
        for (n, (g, e)) in out.lines().zip(golden.lines()).enumerate() {
            assert_eq!(g, e, "first difference at line {}", n + 1);
        }
        assert_eq!(out.lines().count(), golden.lines().count());
    }
}
