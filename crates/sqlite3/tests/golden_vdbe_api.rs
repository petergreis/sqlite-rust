//! The prepared-statement interface against C (Phase 5 step 4a).
//!
//! `tools/golden/vdbe_api_golden.c` builds a small database in each of the
//! three text encodings, then makes 700 random calls on six statement
//! slots: prepare (legacy, `_v2`, `_v3`), bind (every kind, by number and
//! by name, out of range, while busy, past the length limit), step (with
//! the automatic re-prepare after expiry, a bound value the planner used,
//! or a schema change), reading columns (with conversions in several
//! orders), reset, finalize, clearing and moving bindings, column and
//! parameter names, `sqlite3_stmt_explain`, the statement counters,
//! extended result codes and interrupts — printing each result and the
//! connection's error state.  The compiler is not ported yet, so C prints
//! each program it makes (and those `sqlite3_step` makes again); this test
//! loads them through a [`Preparer`] and must print the same results.

mod vdbe_common;

use std::fmt::Write as _;
use std::sync::Arc;

use sqlite3::connection::{flags as dbflags, limit, Connection, Preparer, PreparerHook};
use sqlite3::utf::Encoding;
use sqlite3::vdbe::api::{prep, Statement};
use sqlite3::vdbe::mem::Mem;
use sqlite3::vdbe::Step;
use vdbe_common::*;

/// One column with recipe `r` (`getCol`).
fn get_col(st: &mut Statement, db: &mut Connection, c: i32, r: i32, out: &mut String) {
    write!(out, "> col {c} {r}").unwrap();
    match r {
        0 => {
            let t1 = st.column_type(db, c);
            let x = st.column_int64(db, c);
            let t2 = st.column_type(db, c);
            write!(out, " {t1} {x} {t2}").unwrap();
        }
        1 | 2 => {
            let z = if r == 1 {
                st.column_text(db, c)
            } else {
                st.column_blob(db, c)
            };
            let n = st.column_bytes(db, c);
            let t = st.column_type(db, c);
            write!(out, " {} {n} {t}", hexo(z.as_deref())).unwrap();
        }
        3 => {
            let d = st.column_double(db, c);
            let x = st.column_int(db, c);
            let t = st.column_type(db, c);
            write!(out, " {:016x} {x} {t}", d.to_bits()).unwrap();
        }
        4 => {
            let n16 = st.column_bytes16(db, c);
            let z = st.column_text16(db, c);
            let _n2 = st.column_bytes16(db, c);
            let n = st.column_bytes(db, c);
            let t = st.column_type(db, c);
            write!(out, " {n16} {} {n} {t}", hexo(z.as_deref())).unwrap();
        }
        5 => {
            let mut v = st.column_value(db, c).value_dup();
            let t = v.value_type();
            let e = if t == 3 { v.value_encoding() as i32 } else { 0 };
            write!(
                out,
                " {t} {} {} {} {e} {}",
                v.value_subtype(),
                i32::from(v.value_frombind()),
                i32::from(v.value_nochange()),
                v.int_value()
            )
            .unwrap();
            let z = v.value_text(Encoding::Utf8).map(<[u8]>::to_vec);
            write!(out, " {}", hexo(z.as_deref())).unwrap();
        }
        6 => {
            let z = st.column_text(db, c);
            let t = st.column_type(db, c);
            let x = st.column_int64(db, c);
            let d = st.column_double(db, c);
            write!(
                out,
                " {} {t} {x} {:016x}",
                hexo(z.as_deref().map(cstr)),
                d.to_bits()
            )
            .unwrap();
        }
        _ => {
            let n = st.column_bytes(db, c);
            let z = st.column_blob(db, c);
            let z16 = st.column_text16(db, c);
            let _ = st.column_bytes16(db, c);
            write!(out, " {n} {} {}", hexo(z.as_deref()), hexo(z16.as_deref())).unwrap();
        }
    }
    out.push('\n');
}

#[test]
fn statement_api_matches_c() {
    let golden = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/vdbe_api.txt"),
    )
    .unwrap();
    let dir = tmpdir("vapi");
    let path = dir.join("main.db");
    let lines: Vec<&str> = golden.lines().collect();
    let mut out = String::new();
    let pre = Arc::new(QueuePreparer::default());
    let mut db = Connection::new(Encoding::Utf8);
    let mut slots: Vec<Option<Statement>> = (0..6).map(|_| None).collect();
    let mut i = 0;
    while i < lines.len() {
        let l = lines[i];
        i += 1;
        if l.starts_with("> ") {
            continue; // C's results: this test prints its own
        }
        out.push_str(l);
        out.push('\n');
        let f: Vec<&str> = l.split(' ').collect();
        let n = |k: usize| f[k].parse::<i64>().unwrap();
        let s = if f.len() > 1 {
            f[1].parse::<usize>().unwrap_or(0)
        } else {
            0
        };
        match f[0] {
            "scenario" => {
                for st in slots.iter_mut() {
                    assert!(st.is_none());
                }
                db = Connection::new(Encoding::from_code(n(2) as u8).unwrap());
                db.preparer = Some(PreparerHook(pre.clone()));
            }
            "file" => {
                std::fs::write(&path, unhex(f[1])).unwrap();
                db.dbs = vec![
                    db_as_read("main", Some(open(&path))),
                    db_as_read("temp", None),
                ];
            }
            "limit" => db.limits[limit::LENGTH] = n(1) as i32,
            "extcodes" => db.extended_result_codes(n(1) != 0),
            "schema" => {
                db.dbs[0].schema_cookie = n(1) as i32;
                db.dbs[0].generation = n(2) as i32;
                db.dbs[0].schema_loaded = true;
                db.dbs[1].schema_loaded = true;
            }
            "prepare" => {
                let flags = match n(2) {
                    0 => 0,
                    1 => prep::SAVESQL,
                    _ => prep::SAVESQL | prep::PERSISTENT,
                };
                let sql = unhex(f[3]);
                if !lines[i].starts_with("> ") {
                    let p = read_program(&lines, &mut i, db.enc, &mut out);
                    pre.q.lock().unwrap().push_back(p);
                }
                let hook = pre.clone();
                match hook.prepare(&mut db, &sql, flags, None) {
                    Ok(v) => slots[s] = Some(Statement::new(v, &db)),
                    Err(rc) => writeln!(out, "> fail {}", rc.0).unwrap(),
                }
                err(&db, &mut out);
            }
            "finalize" => {
                let rc = slots[s].take().unwrap().finalize(&mut db);
                writeln!(out, "> rc {}", rc.0).unwrap();
                err(&db, &mut out);
            }
            "bind" => {
                let st = slots[s].as_mut().unwrap();
                let j = n(2) as i32;
                let rc = match f[3] {
                    "int" => st.bind_int64(&mut db, j, n(4)),
                    "int32" => st.bind_int(&mut db, j, n(4) as i32),
                    "double" => st.bind_double(
                        &mut db,
                        j,
                        f64::from_bits(u64::from_str_radix(f[4], 16).unwrap()),
                    ),
                    "text" => st.bind_text(&mut db, j, &unhex(f[4])),
                    "text16" => st.bind_text16(&mut db, j, &unhex(f[4])),
                    "blob" => st.bind_blob(&mut db, j, &unhex(f[4])),
                    "zero" => st.bind_zeroblob(&mut db, j, n(4) as i32),
                    "zero64" => st.bind_zeroblob64(&mut db, j, n(4) as u64),
                    "null" => st.bind_null(&mut db, j),
                    "ptr" => st.bind_pointer(&mut db, j, Arc::new(n(5)), f[4]),
                    "long" => {
                        let z: Vec<u8> = (0..n(4)).map(|k| b'a' + (k % 26) as u8).collect();
                        st.bind_text(&mut db, j, &z)
                    }
                    "text64" => st.bind_text64(
                        &mut db,
                        j,
                        &unhex(f[5]),
                        Encoding::from_code(n(4) as u8).unwrap(),
                    ),
                    "value" => {
                        let v = match n(4) {
                            0 => Mem::from_int(17),
                            1 => Mem::from_real(2.5),
                            2 => {
                                let mut m = Mem::from_text(b"kiwi", Encoding::Utf8);
                                m.change_encoding(db.enc);
                                m
                            }
                            _ => Mem::from_blob(&[1, 2]),
                        };
                        let rc = st.bind_value(&mut db, j, &v);
                        // C gets the value from "SELECT ...", finalized after
                        // the bind, which clears the connection's error.
                        db.error_clear();
                        rc
                    }
                    x => panic!("bind {x}"),
                };
                writeln!(out, "> rc {}", rc.0).unwrap();
                err(&db, &mut out);
            }
            "step" => {
                queue_reprepared(&lines, &mut i, db.enc, &mut out, &pre);
                let st = slots[s].as_mut().unwrap();
                let rc = match st.step(&mut db) {
                    Ok(Step::Row) => 100,
                    Ok(Step::Done) => 101,
                    Err(e) => e.0,
                };
                writeln!(
                    out,
                    "> step {rc} {} {}",
                    st.data_count(),
                    i32::from(st.busy())
                )
                .unwrap();
                err(&db, &mut out);
                if !pre.q.lock().unwrap().is_empty() {
                    first_diff(&out, &lines);
                    panic!("line {i}: unused programs");
                }
            }
            "get" => {
                let st = slots[s].as_mut().unwrap();
                for (c, r) in f[2..].iter().enumerate() {
                    get_col(st, &mut db, c as i32, r.parse().unwrap(), &mut out);
                }
                err(&db, &mut out);
            }
            "reset" => {
                let rc = slots[s].as_mut().unwrap().reset(&mut db);
                writeln!(out, "> rc {}", rc.0).unwrap();
                err(&db, &mut out);
            }
            "clear" => {
                let rc = slots[s].as_mut().unwrap().clear_bindings(&db);
                writeln!(out, "> rc {}", rc.0).unwrap();
            }
            "names" => {
                let st = slots[s].as_ref().unwrap();
                for c in -1..=st.column_count() {
                    for k in 0..5 {
                        let (z, z16) = match k {
                            0 => (st.column_name(c), st.column_name16(c)),
                            1 => (st.column_decltype(c), st.column_decltype16(c)),
                            2 => (st.column_database_name(c), st.column_database_name16(c)),
                            3 => (st.column_table_name(c), st.column_table_name16(c)),
                            _ => (st.column_origin_name(c), st.column_origin_name16(c)),
                        };
                        writeln!(
                            out,
                            "> name {c} {k} {} {}",
                            hexo(z.as_deref()),
                            hexo(z16.as_deref())
                        )
                        .unwrap();
                    }
                }
            }
            "about" => {
                let st = slots[s].as_mut().unwrap();
                writeln!(out, "> sql {}", hexo(st.sql())).unwrap();
                let nv = st.bind_parameter_count();
                let expired = st.expired(&db);
                writeln!(
                    out,
                    "> flags {} {} {} {} {} {} {}",
                    i32::from(st.readonly()),
                    st.isexplain(),
                    i32::from(st.busy()),
                    expired,
                    nv,
                    st.column_count(),
                    st.data_count()
                )
                .unwrap();
                for k in 0..=nv + 1 {
                    let z = st.bind_parameter_name(k).map(<[u8]>::to_vec);
                    write!(out, "> param {k} {}", hexo(z.as_deref())).unwrap();
                    if let Some(z) = z {
                        write!(out, " {}", st.bind_parameter_index(&z)).unwrap();
                    }
                    out.push('\n');
                }
                writeln!(
                    out,
                    "> index {} {}",
                    st.bind_parameter_index(b":nope"),
                    st.bind_parameter_index(b"?1")
                )
                .unwrap();
                out.push_str("> status");
                for k in 0..9 {
                    write!(out, " {}", st.status(k, false)).unwrap();
                }
                out.push('\n');
            }
            "status" => {
                let v = slots[s].as_mut().unwrap().status(n(2) as i32, n(3) != 0);
                writeln!(out, "> {v}").unwrap();
            }
            "explain" => {
                queue_reprepared(&lines, &mut i, db.enc, &mut out, &pre);
                let st = slots[s].as_mut().unwrap();
                let rc = st.explain(&mut db, n(2) as i32);
                writeln!(
                    out,
                    "> rc {} {} {}",
                    rc.0,
                    st.isexplain(),
                    st.column_count()
                )
                .unwrap();
                err(&db, &mut out);
                if !pre.q.lock().unwrap().is_empty() {
                    first_diff(&out, &lines);
                    panic!("line {i}: unused programs");
                }
            }
            "expire" => {
                if n(1) == 0 {
                    // sqlite3_db_config(SQLITE_DBCONFIG_TRIGGER_EQP) toggled
                    db.flags ^= dbflags::TRIGGER_EQP;
                    db.expire_prepared_statements(0);
                } else {
                    // sqlite3_set_authorizer
                    db.expire_prepared_statements(1);
                }
            }
            "transfer" => {
                let t = n(2) as usize;
                if t == s || slots[t].is_none() {
                    out.push_str("> -\n");
                } else {
                    let (a, b) = if s < t {
                        let (x, y) = slots.split_at_mut(t);
                        (x[s].as_mut().unwrap(), y[0].as_mut().unwrap())
                    } else {
                        let (x, y) = slots.split_at_mut(s);
                        (y[0].as_mut().unwrap(), x[t].as_mut().unwrap())
                    };
                    let rc = Statement::transfer_bindings(&db, a, b);
                    writeln!(out, "> rc {}", rc.0).unwrap();
                }
            }
            "errmsg16" => {
                let z = db.errmsg16();
                writeln!(out, "> {}", hex(&z)).unwrap();
                err(&db, &mut out);
            }
            "interrupt" => db.interrupt.interrupt(),
            x => panic!("line {i}: {x}"),
        }
    }
    for st in slots.iter_mut() {
        assert!(st.is_none());
    }
    first_diff(&out, &lines);
    let got: Vec<&str> = out.lines().collect();
    assert_eq!(got.len(), lines.len());
}
