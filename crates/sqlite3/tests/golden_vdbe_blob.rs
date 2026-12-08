//! Incremental blob I/O against C (Phase 5 step 4b).
//!
//! `tools/golden/vdbe_blob_golden.c` builds a database in each text
//! encoding with an attached one, then makes 500 random calls on four
//! blob handles — open (every table kind, missing columns and rows,
//! values that are NULL, integers or reals, read-only and read-write,
//! columns that cannot be written), read and write at every offset and
//! length (in range, past the end, negative), reopen, close — mixed with
//! SQL statements that change, delete or replace the rows under open
//! handles, or hold a transaction open.  After each call it prints the
//! result, the data read and the connection's error state; at the end the
//! tables' contents.  This test makes the same calls on the port and must
//! print the same.
//!
//! The name lookup and checks of `sqlite3_blob_open` need the schema
//! (Phase 6): C prints what they find ("locate" lines), and the test hands
//! that to [`Blob::open`].

mod vdbe_common;

use std::fmt::Write as _;
use std::sync::Arc;

use sqlite3::connection::{flags as dbflags, Connection, Preparer, PreparerHook};
use sqlite3::utf::Encoding;
use sqlite3::vdbe::api::prep;
use sqlite3::vdbe::{Blob, BlobTable, Step};
use vdbe_common::*;

#[test]
fn blob_handles_match_c() {
    let golden = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/vdbe_blob.txt"),
    )
    .unwrap();
    let dir = tmpdir("vblob");
    let lines: Vec<&str> = golden.lines().collect();
    let mut out = String::new();
    let pre = Arc::new(QueuePreparer::default());
    let mut db = Connection::new(Encoding::Utf8);
    let mut handles: Vec<Option<Blob>> = (0..4).map(|_| None).collect();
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
        let h = if f.len() > 1 {
            f[1].parse::<usize>().unwrap_or(0)
        } else {
            0
        };
        match f[0] {
            "scenario" => {
                assert!(handles.iter().all(Option::is_none));
                db = Connection::new(Encoding::from_code(n(2) as u8).unwrap());
                db.preparer = Some(PreparerHook(pre.clone()));
                db.dbs = Vec::new();
            }
            "file" => {
                let path = dir.join(format!("{}.db", f[1]));
                std::fs::write(&path, unhex(f[2])).unwrap();
                if f[1] == "main" {
                    db.dbs.push(db_as_read("main", Some(open(&path))));
                    db.dbs.push(db_as_read("temp", None));
                } else {
                    db.dbs.push(db_as_read(f[1], Some(open(&path))));
                }
            }
            "extcodes" => db.extended_result_codes(true),
            "fk" => db.flags |= dbflags::FOREIGN_KEYS,
            "schema" => {
                for (d, k) in [(0, 1), (2, 3)] {
                    db.dbs[d].schema_cookie = n(k) as i32;
                    db.dbs[d].generation = n(k + 1) as i32;
                }
                for d in &mut db.dbs {
                    d.schema_loaded = true;
                }
            }
            "open" => {
                let row = n(5);
                let write = n(6) != 0;
                let loc = lines[i];
                i += 1;
                out.push_str(loc);
                out.push('\n');
                let g: Vec<&str> = loc.split(' ').collect();
                let found = if g[1] == "ok" {
                    Ok(BlobTable {
                        i_db: g[2].parse().unwrap(),
                        root: g[3].parse().unwrap(),
                        n_col: g[4].parse().unwrap(),
                        i_col: g[5].parse().unwrap(),
                        name: String::from_utf8(unhex(g[6])).unwrap(),
                    })
                } else {
                    Err(Some(String::from_utf8(unhex(g[2])).unwrap()))
                };
                let r = Blob::open(&mut db, row, write, |_| found.clone());
                let bytes = r.as_ref().map_or(0, Blob::bytes);
                let rc = match r {
                    Ok(b) => {
                        handles[h] = Some(b);
                        0
                    }
                    Err(e) => e.0,
                };
                writeln!(out, "> rc {rc} {bytes}").unwrap();
                err(&db, &mut out);
            }
            "read" => {
                let off = n(2) as i32;
                let len = n(3);
                // A negative length is refused as out of range before
                // anything else; a slice cannot have one, so use an offset
                // of -1, refused the same way.
                let b = handles[h].as_mut().unwrap();
                let mut buf = vec![0x5a; len.max(0) as usize];
                let rc = if len < 0 {
                    b.read(&mut db, &mut [], -1)
                } else {
                    b.read(&mut db, &mut buf, off)
                };
                write!(out, "> rc {}", rc.0).unwrap();
                if rc.0 == 0 {
                    if len <= 32 {
                        write!(out, " {}", hex(&buf)).unwrap();
                    } else {
                        write!(out, " {len} {:016x}", fnv(&buf)).unwrap();
                    }
                }
                out.push('\n');
                err(&db, &mut out);
            }
            "write" => {
                let off = n(2) as i32;
                let len = n(3);
                let seed = n(4);
                let data: Vec<u8> = (0..len.max(0)).map(|k| (seed + k * 7) as u8).collect();
                let b = handles[h].as_mut().unwrap();
                let rc = if len < 0 {
                    b.write(&mut db, &[], -1) // (as for read)
                } else {
                    b.write(&mut db, &data, off)
                };
                writeln!(out, "> rc {}", rc.0).unwrap();
                err(&db, &mut out);
            }
            "reopen" => {
                let b = handles[h].as_mut().unwrap();
                let rc = b.reopen(&mut db, n(2));
                writeln!(out, "> rc {} {}", rc.0, b.bytes()).unwrap();
                err(&db, &mut out);
            }
            "close" => {
                let rc = handles[h].take().unwrap().close(&mut db);
                writeln!(out, "> rc {}", rc.0).unwrap();
                err(&db, &mut out);
            }
            "sql" => {
                let sql = unhex(f[1]);
                let p = read_program(&lines, &mut i, db.enc, &mut out);
                pre.q.lock().unwrap().push_back(p);
                let hook = pre.clone();
                let v = hook.prepare(&mut db, &sql, prep::SAVESQL, None).unwrap();
                let mut st = sqlite3::vdbe::Statement::new(v, &db);
                let mut n_row = 0;
                let mut hash: u64 = 0;
                let rc = loop {
                    queue_reprepared(&lines, &mut i, db.enc, &mut out, &pre);
                    match st.step(&mut db) {
                        Ok(Step::Row) => {
                            for c in 0..st.column_count() {
                                let z = st.column_blob(&mut db, c);
                                let _ = st.column_bytes(&mut db, c);
                                let t = st.column_type(&mut db, c);
                                hash = hash
                                    .wrapping_mul(31)
                                    .wrapping_add(fnv(z.as_deref().unwrap_or(&[])))
                                    .wrapping_add(t as u64);
                            }
                            n_row += 1;
                        }
                        Ok(Step::Done) => break 101,
                        Err(e) => break e.0,
                    }
                };
                writeln!(out, "> step {rc} {n_row} {hash:016x}").unwrap();
                err(&db, &mut out);
                let rc = st.finalize(&mut db);
                writeln!(out, "> rc {}", rc.0).unwrap();
                err(&db, &mut out);
                if !pre.q.lock().unwrap().is_empty() {
                    first_diff(&out, &lines);
                    panic!("line {i}: unused programs");
                }
            }
            x => panic!("line {i}: {x}"),
        }
    }
    assert!(handles.iter().all(Option::is_none));
    first_diff(&out, &lines);
    assert_eq!(out.lines().count(), lines.len());
}
