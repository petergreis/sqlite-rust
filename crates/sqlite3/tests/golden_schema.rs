//! Reading schemas against C (Phase 6 step 3).
//!
//! `tools/golden/schema_golden.c` runs statements from SQLite's own test
//! scripts and, after each one that changed what a schema is read from,
//! reads every schema again and records the rows it read (each database's
//! `sqlite_schema` and `sqlite_stat1`, and its size), the result, and a
//! hash of a picture of the objects C built: tables, columns, indexes,
//! foreign keys, triggers and the hash tables that hold them, with every
//! expression and SELECT printed by the tree viewer.  This test reads the
//! same rows with the port and compares the result and the picture
//! (`sqlite3::sql::schema_dump`).
//!
//! Skipped: schemas with virtual tables (Phase 8), and reads that C stopped
//! before the rows (a database whose text encoding differs from main's,
//! ...).
//!
//! With `SCHEMA_FULL_FILE` set to the output of `SCHEMA_FULL=1
//! schema_golden`, a mismatch also shows C's picture.

use std::collections::HashMap;

use sqlite3::connection::{Connection, Db};
use sqlite3::sql::prepare::{init_from_rows, SchemaRows};
use sqlite3::sql::schema_dump::dump_schema;
use sqlite3::utf::Encoding;

fn fnv(z: &[u8]) -> u64 {
    z.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3)
    })
}

fn field(s: &str) -> Option<Vec<u8>> {
    match s {
        "N" => None,
        "-" => Some(Vec::new()),
        _ => Some(
            (0..s.len() / 2)
                .map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap())
                .collect(),
        ),
    }
}

/// C's pictures in full (from a `SCHEMA_FULL=1` run), by load number.
fn full_pictures() -> Vec<String> {
    let Ok(path) = std::env::var("SCHEMA_FULL_FILE") else {
        return Vec::new();
    };
    let text = std::fs::read_to_string(path).expect("SCHEMA_FULL_FILE");
    let mut v: Vec<String> = Vec::new();
    for l in text.lines() {
        if l.starts_with("L ") {
            v.push(String::new());
        } else if let Some(d) = l.strip_prefix("| ") {
            let last = v.last_mut().unwrap();
            last.push_str(d);
            last.push('\n');
        } else if l == "|" {
            v.last_mut().unwrap().push('\n');
        }
    }
    v
}

fn is_vtab(row: &[Option<Vec<u8>>; 5]) -> bool {
    row[4]
        .as_deref()
        .is_some_and(|s| s.len() >= 14 && s[..14].eq_ignore_ascii_case(b"create virtual"))
}

#[test]
fn schemas_match_c() {
    let golden = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/schema.txt"),
    )
    .unwrap();
    let full = full_pictures();
    let mut rows: HashMap<usize, [Option<Vec<u8>>; 5]> = HashMap::new();
    let mut stats: HashMap<usize, [Option<Vec<u8>>; 3]> = HashMap::new();
    let lines: Vec<&str> = golden.lines().collect();
    let (mut n, mut n_skip, mut n_err, mut i_load) = (0, 0, 0, 0usize);
    let mut failures = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let l = lines[i];
        let f: Vec<&str> = l.split(' ').collect();
        i += 1;
        match f[0] {
            "R" => {
                let id = f[1].parse().unwrap();
                rows.insert(id, std::array::from_fn(|k| field(f[2 + k])));
                continue;
            }
            "A" => {
                let id = f[1].parse().unwrap();
                stats.insert(id, std::array::from_fn(|k| field(f[2 + k])));
                continue;
            }
            "L" => {}
            _ => continue,
        }
        let at = i;
        i_load += 1;
        let c_rc: i32 = f[1].parse().unwrap();
        let c_msg = field(f[2]);
        let c_hash = u64::from_str_radix(f[3], 16).unwrap();
        // The databases.
        let mut dbs: Vec<(String, u8, Option<SchemaRows>)> = Vec::new();
        while i < lines.len() && matches!(lines[i].as_bytes().first(), Some(b'B' | b'r' | b'a')) {
            let g: Vec<&str> = lines[i].split(' ').collect();
            match g[0] {
                "B" => {
                    let src = (g[3] == "1").then(|| SchemaRows {
                        mx_page: g[5].parse().unwrap(),
                        ..Default::default()
                    });
                    let name = String::from_utf8(field(g[2]).unwrap()).unwrap();
                    dbs.push((name, g[4].parse().unwrap(), src));
                }
                "r" => {
                    let r = rows[&g[1].parse::<usize>().unwrap()].clone();
                    dbs.last_mut().unwrap().2.as_mut().unwrap().rows.push(r);
                }
                _ => {
                    let a = stats[&g[1].parse::<usize>().unwrap()].clone();
                    dbs.last_mut().unwrap().2.as_mut().unwrap().stat1.push(a);
                }
            }
            i += 1;
        }
        let vtab = dbs
            .iter()
            .any(|d| d.2.as_ref().is_some_and(|s| s.rows.iter().any(is_vtab)));
        let early = c_rc != 0
            && !c_msg.as_deref().is_some_and(|m| {
                m.starts_with(b"malformed database schema") || m == b"too many schema objects"
            });
        if vtab || early {
            n_skip += 1;
            continue;
        }
        n += 1;
        if c_rc != 0 {
            n_err += 1;
        }
        let mut db = Connection::new(Encoding::Utf8);
        // (tools/golden/tree_patch.py makes C build every multi-row VALUES
        // as a compound.)
        db.multi_values_compound = true;
        db.dbs.clear();
        let mut srcs = Vec::new();
        for (name, fmt, src) in dbs {
            let mut d = Db::new(&name, None);
            if src.is_some() {
                d.file_format = fmt;
            }
            db.dbs.push(d);
            srcs.push(src);
        }
        let (rc, msg) = match init_from_rows(&mut db, &srcs) {
            Ok(()) => (0, None),
            Err((rc, m)) => (rc.0, m),
        };
        let mut pic = Vec::new();
        for k in 0..db.dbs.len() {
            pic.extend(dump_schema(&db, k));
        }
        let ok = rc == c_rc && msg == c_msg && fnv(&pic) == c_hash;
        if !ok {
            let mut s = format!(
                "load {i_load} (line {at}): C rc={c_rc} msg={:?}; port rc={rc} msg={:?}\n",
                c_msg.as_deref().map(String::from_utf8_lossy),
                msg.as_deref().map(String::from_utf8_lossy),
            );
            if failures.len() < 3 {
                s.push_str("port:\n");
                s.push_str(&String::from_utf8_lossy(&pic));
                if let Some(c) = full.get(i_load - 1) {
                    s.push_str("C:\n");
                    s.push_str(c);
                }
            }
            failures.push(s);
        }
    }
    eprintln!("{n} schema reads compared ({n_err} with errors), {n_skip} skipped");
    assert!(n > 3000, "too few schema reads: {n}");
    if !failures.is_empty() {
        let k = failures.len();
        failures.truncate(10);
        panic!("{k} mismatches:\n{}", failures.join("\n"));
    }
}
