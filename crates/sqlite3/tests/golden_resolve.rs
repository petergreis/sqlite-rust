//! Name resolution against C (Phase 6 step 4).
//!
//! `tools/golden/resolve_golden.c` runs statements from SQLite's own test
//! scripts in order.  Before each one it records the rows each schema is
//! read from; for each SELECT statement ("cmd ::= select") it records the
//! result of `sqlite3_prepare` and, when `sqlite3SelectPrep` succeeded, a
//! hash of the expanded and resolved tree as C's tree viewer prints it.
//! This test reads the same schemas with the port, parses the statement
//! with "#resolve" tracing on and compares the tree, or, where C's
//! `sqlite3SelectPrep` failed, the error message.
//!
//! Skipped: schemas with virtual tables and statements that use
//! eponymous virtual tables (Phase 8), statements after PRAGMA
//! case_sensitive_like (Phase 7), and schemas the port cannot read from
//! the rows (`golden_schema` covers those).
//!
//! With `RESOLVE_FULL_FILE` set to the output of `RESOLVE_FULL=1
//! resolve_golden`, a mismatch also shows C's tree.  `RESOLVE_GOLDEN`
//! names another golden file to run.

use std::collections::HashMap;

use sqlite3::connection::{flags, Connection, Db};
use sqlite3::sql::prepare::{init_from_rows, SchemaRows};
use sqlite3::sql::{run_parser, Parse};
use sqlite3::utf::Encoding;

fn fnv(z: &[u8]) -> u64 {
    z.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3)
    })
}

fn unhex(s: &str) -> Vec<u8> {
    if s == "-" {
        return Vec::new();
    }
    (0..s.len() / 2)
        .map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap())
        .collect()
}

fn field(s: &str) -> Option<Vec<u8>> {
    match s {
        "N" => None,
        _ => Some(unhex(s)),
    }
}

fn is_vtab(row: &[Option<Vec<u8>>; 5]) -> bool {
    row[4]
        .as_deref()
        .is_some_and(|s| s.len() >= 14 && s[..14].eq_ignore_ascii_case(b"create virtual"))
}

/// The golden file's text.
fn golden_text() -> String {
    let path = std::env::var("RESOLVE_GOLDEN").map_or_else(
        |_| std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/resolve.txt"),
        std::path::PathBuf::from,
    );
    String::from_utf8_lossy(&std::fs::read(path).expect("the golden file")).into_owned()
}

/// C's trees in full (from a `RESOLVE_FULL=1` run), by SQL text (hex).
fn full_trees() -> HashMap<String, String> {
    let Ok(path) = std::env::var("RESOLVE_FULL_FILE") else {
        return HashMap::new();
    };
    let text = std::fs::read_to_string(path).expect("RESOLVE_FULL_FILE");
    let mut m: HashMap<String, String> = HashMap::new();
    let mut cur = String::new();
    for l in text.lines() {
        if let Some(h) = l.strip_prefix("s ") {
            cur = h.to_string();
            m.insert(cur.clone(), String::new());
        } else if let Some(d) = l.strip_prefix("| ") {
            let t = m.get_mut(&cur).unwrap();
            t.push_str(d);
            t.push('\n');
        }
    }
    m
}

#[test]
fn resolved_trees_match_c() {
    let golden = golden_text();
    let full = full_trees();
    let mut rows: HashMap<usize, [Option<Vec<u8>>; 5]> = HashMap::new();
    let mut stats: HashMap<usize, [Option<Vec<u8>>; 3]> = HashMap::new();
    let lines: Vec<&str> = golden.lines().collect();
    let (mut n, mut n_tree, mut n_err, mut n_skip) = (0, 0, 0, 0);
    let mut failures = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let f: Vec<&str> = lines[i].split(' ').collect();
        i += 1;
        match f[0] {
            "R" => {
                rows.insert(
                    f[1].parse().unwrap(),
                    std::array::from_fn(|k| field(f[2 + k])),
                );
                continue;
            }
            "A" => {
                stats.insert(
                    f[1].parse().unwrap(),
                    std::array::from_fn(|k| field(f[2 + k])),
                );
                continue;
            }
            "s" => {}
            _ => continue,
        }
        let at = i;
        let hexsql = f[1].to_string();
        let sql = unhex(f[1]);
        let mut dbs: Vec<(String, u8, Option<SchemaRows>)> = Vec::new();
        let (mut col_flags, mut like_builtin) = (0u64, true);
        while i < lines.len()
            && matches!(lines[i].as_bytes().first(), Some(b'F' | b'B' | b'r' | b'a'))
        {
            let g: Vec<&str> = lines[i].split(' ').collect();
            match g[0] {
                "F" => {
                    col_flags = u64::from_str_radix(g[1], 16).unwrap();
                    like_builtin = g[2] == "1";
                }
                "B" => {
                    let src = (g[3] == "1").then(|| SchemaRows {
                        mx_page: g[5].parse().unwrap(),
                        ..Default::default()
                    });
                    let name = String::from_utf8(unhex(g[2])).unwrap();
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
        let r: Vec<&str> = lines[i].split(' ').collect();
        i += 1;
        let c_has_dump = r[2] == "1";
        let c_msg = unhex(r[3]);
        let c_dump = if c_has_dump {
            let d: Vec<&str> = lines[i].split(' ').collect();
            i += 1;
            Some((
                u64::from_str_radix(d[1], 16).unwrap(),
                d[2].parse::<usize>().unwrap(),
            ))
        } else {
            None
        };
        // (PRAGMA case_sensitive_like comes with Phase 7.)
        if !like_builtin
            || dbs
                .iter()
                .any(|d| d.2.as_ref().is_some_and(|s| s.rows.iter().any(is_vtab)))
        {
            n_skip += 1;
            continue;
        }
        let mut db = Connection::new(Encoding::Utf8);
        // (tools/golden/tree_patch.py makes C build every multi-row VALUES
        // as a compound.)
        db.multi_values_compound = true;
        db.flags = (db.flags & !(flags::FULL_COL_NAMES | flags::SHORT_COL_NAMES)) | col_flags;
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
        if init_from_rows(&mut db, &srcs).is_err() {
            n_skip += 1;
            continue;
        }
        n += 1;
        sqlite3::os::set_prng_seed(1);
        sqlite3::random::randomness(&mut []);
        let mut p = Parse::new(&mut db, &sql);
        p.resolve_trace = Some(Vec::new());
        run_parser(&mut p);
        let out = p.resolve_trace.take().unwrap();
        let p_msg = p.z_err_msg.clone();
        let tree = out.strip_prefix(b"#resolve\n");
        // (Eponymous virtual tables -- json_each, pragma_table_info, ...
        // -- come with Phase 8.)
        if p_msg.as_deref().is_some_and(|m| {
            let m = String::from_utf8_lossy(m).to_ascii_lowercase();
            ["json_each", "json_tree", "pragma_"]
                .iter()
                .any(|v| m.starts_with(&format!("no such table: {v}")))
        }) {
            n -= 1;
            n_skip += 1;
            continue;
        }
        let problem = match (c_dump, tree) {
            (Some((h, _)), Some(t)) => {
                n_tree += 1;
                (fnv(t) != h).then(|| "the trees differ".to_string())
            }
            (Some(_), None) => Some(format!(
                "the port failed: {:?}",
                p_msg.as_deref().map(String::from_utf8_lossy)
            )),
            (None, Some(_)) => Some(format!(
                "C failed ({:?}), the port did not",
                String::from_utf8_lossy(&c_msg)
            )),
            (None, None) => {
                n_err += 1;
                (p_msg.as_deref() != Some(&c_msg[..])).then(|| {
                    format!(
                        "error {:?}, C's {:?}",
                        p_msg.as_deref().map(String::from_utf8_lossy),
                        String::from_utf8_lossy(&c_msg)
                    )
                })
            }
        };
        if let Some(why) = problem {
            if let Ok(dir) = std::env::var("RESOLVE_DUMP_DIR") {
                let k = failures.len();
                let head = format!("{}\n{why}\n", String::from_utf8_lossy(&sql));
                let mut pt = head.clone().into_bytes();
                pt.extend_from_slice(&out);
                std::fs::write(format!("{dir}/{k}.port"), pt).unwrap();
                let ct = format!("{head}{}", full.get(&hexsql).cloned().unwrap_or_default());
                std::fs::write(format!("{dir}/{k}.c"), ct).unwrap();
            }
            let mut s = format!(
                "golden line {at}: {}\n  {why}\n",
                String::from_utf8_lossy(&sql)
            );
            if failures.len() < 3 {
                s.push_str("--- port:\n");
                s.push_str(&String::from_utf8_lossy(&out));
                if let Some(c) = full.get(&hexsql) {
                    s.push_str("--- C:\n");
                    s.push_str(c);
                }
            }
            failures.push(s);
        }
    }
    eprintln!(
        "{n} SELECT statements compared ({n_tree} trees, {n_err} errors), {n_skip} skipped, {} mismatches",
        failures.len()
    );
    assert!(n > 5000, "too few statements: {n}");
    if !failures.is_empty() {
        let k = failures.len();
        failures.truncate(12);
        panic!("{k} mismatches:\n{}", failures.join("\n"));
    }
}
