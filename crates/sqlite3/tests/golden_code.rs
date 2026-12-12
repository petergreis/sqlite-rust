//! Code generation against C (Phase 6 steps 5 to 7).
//!
//! `tools/golden/code_golden.c` runs statements from SQLite's own test
//! scripts in order and, for each SELECT, INSERT, UPDATE and DELETE,
//! records the rows each schema is read from, the result of
//! `sqlite3_prepare`, and a hash of the program C compiled (every
//! instruction: opcode, P1 to P3, P4 as `EXPLAIN` shows it, P5, comment).
//! This test reads the same schemas, compiles the statement with the port,
//! and compares the program, or the error message.
//!
//! Only statements the port can compile yet are compared: the port names
//! what it lacks (window functions, UPDATE, triggers, foreign keys,
//! RETURNING, UPSERT) and the summary counts them.  Also skipped: schemas with virtual tables (Phase 8) and statements after
//! `PRAGMA case_sensitive_like` (Phase 7).
//!
//! With `CODE_FULL_FILE` set to the output of `CODE_FULL=1 code_golden`, a
//! mismatch also shows C's program; `CODE_GOLDEN` names another golden file
//! to run; `CODE_DUMP_DIR` writes each mismatch's two listings there.

use std::collections::HashMap;

use sqlite3::connection::{flags, Connection, Db};
use sqlite3::sql::prepare::{init_from_rows, SchemaRows};
use sqlite3::sql::{run_parser, Parse};
use sqlite3::utf::Encoding;
use sqlite3::vdbe::opcodes::opcode_name;
use sqlite3::vdbe::program::{display_p4, Vdbe};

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
    let path = std::env::var("CODE_GOLDEN").map_or_else(
        |_| std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/code.txt"),
        std::path::PathBuf::from,
    );
    String::from_utf8_lossy(&std::fs::read(path).expect("the golden file")).into_owned()
}

fn hex(z: Option<&[u8]>) -> String {
    match z {
        None => "N".into(),
        Some([]) => "-".into(),
        Some(z) => z.iter().map(|b| format!("{b:02x}")).collect(),
    }
}

/// The listing of a program, as code_golden.c prints it.
fn listing(v: &Vdbe) -> String {
    use sqlite3::vdbe::program::{Op, SubProgram, P4};
    use std::sync::Arc;
    fn line(s: &mut String, o: &Op) {
        let p4 = display_p4(o);
        s.push_str(&format!(
            "{} {} {} {} {} {:x} {}\n",
            opcode_name(o.opcode),
            o.p1,
            o.p2,
            o.p3,
            hex(p4
                .as_deref()
                .map(|z| z.split(|&c| c == 0).next().unwrap_or_default())),
            o.p5,
            hex(o.comment.as_deref()),
        ));
    }
    // The statement's program, then each trigger program it calls (in the
    // order first called, breadth first), as code_golden.c prints them.
    let mut s = String::new();
    let mut subs: Vec<Arc<SubProgram>> = Vec::new();
    let scan = |s: &mut String, ops: &[Op], subs: &mut Vec<Arc<SubProgram>>| {
        for o in ops {
            line(s, o);
            if let P4::SubProgram(r) = &o.p4 {
                if let Some(sp) = r.get() {
                    if !subs.iter().any(|x| Arc::ptr_eq(x, &sp)) && subs.len() < 200 {
                        subs.push(sp);
                    }
                }
            }
        }
    };
    scan(&mut s, &v.ops, &mut subs);
    let mut k = 0;
    while k < subs.len() {
        let sp = subs[k].clone();
        s.push_str(&format!("sub {} {}\n", sp.n_mem(), sp.n_csr()));
        scan(&mut s, sp.ops(), &mut subs);
        k += 1;
    }
    s
}

/// C's programs in full (from a `CODE_FULL=1` run), by SQL text (hex):
/// one per occurrence of the text, in order.
fn full_trees() -> HashMap<String, Vec<String>> {
    let Ok(path) = std::env::var("CODE_FULL_FILE") else {
        return HashMap::new();
    };
    let text = std::fs::read_to_string(path).expect("CODE_FULL_FILE");
    let mut m: HashMap<String, Vec<String>> = HashMap::new();
    let mut cur = String::new();
    for l in text.lines() {
        if let Some(h) = l.strip_prefix("s ") {
            cur = h.to_string();
            m.entry(cur.clone()).or_default().push(String::new());
        } else if let Some(d) = l.strip_prefix("| ") {
            let t = m.get_mut(&cur).unwrap().last_mut().unwrap();
            t.push_str(d);
            t.push('\n');
        }
    }
    m
}

#[test]
fn programs_match_c() {
    let golden = golden_text();
    let full = full_trees();
    let mut seen: HashMap<String, usize> = HashMap::new();
    let mut rows: HashMap<usize, [Option<Vec<u8>>; 5]> = HashMap::new();
    let mut stats: HashMap<usize, [Option<Vec<u8>>; 3]> = HashMap::new();
    let lines: Vec<&str> = golden.lines().collect();
    let (mut n, mut n_prog, mut n_err, mut n_skip) = (0, 0, 0, 0);
    let mut skipped: HashMap<&str, usize> = HashMap::new();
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
        let nth = {
            let c = seen.entry(hexsql.clone()).or_insert(0);
            *c += 1;
            *c - 1
        };
        let c_full = full.get(&hexsql).and_then(|v| v.get(nth)).cloned();
        let sql = unhex(f[1]);
        let mut dbs: Vec<(String, u8, Option<SchemaRows>)> = Vec::new();
        let mut sharable: Vec<bool> = Vec::new();
        let (mut col_flags, mut like_builtin) = (0u64, true);
        let mut db_enc = Encoding::Utf8;
        let mut auto_commit = true;
        let mut conn_settings: Vec<i64> = Vec::new();
        let mut pager_settings: Vec<Option<sqlite3::connection::PagerSettings>> = Vec::new();
        let mut cache_sizes: Vec<Option<(u8, i32)>> = Vec::new();
        while i < lines.len()
            && matches!(lines[i].as_bytes().first(), Some(b'F' | b'B' | b'r' | b'a'))
        {
            let g: Vec<&str> = lines[i].split(' ').collect();
            match g[0] {
                "F" => {
                    col_flags = u64::from_str_radix(g[1], 16).unwrap();
                    like_builtin = g[2] == "1";
                    db_enc = match g.get(3).copied() {
                        Some("2") => Encoding::Utf16le,
                        Some("3") => Encoding::Utf16be,
                        _ => Encoding::Utf8,
                    };
                    auto_commit = g.get(4).copied() != Some("0");
                    conn_settings = g[5..].iter().map(|x| x.parse().unwrap()).collect();
                }
                "B" => {
                    let src = (g[3] == "1").then(|| SchemaRows {
                        mx_page: g[5].parse().unwrap(),
                        ..Default::default()
                    });
                    let name = String::from_utf8(unhex(g[2])).unwrap();
                    dbs.push((name, g[4].parse().unwrap(), src));
                    sharable.push(g.get(6).copied() == Some("1"));
                    if g.len() > 16 {
                        let n = |k: usize| g[k].parse::<i64>().unwrap();
                        pager_settings.push(Some(sqlite3::connection::PagerSettings {
                            page_size: n(7) as i32,
                            secure_delete: n(8) as i32,
                            locking_mode: n(9) as i32,
                            journal_size_limit: n(10),
                            auto_vacuum: n(11) as i32,
                            spill_size: n(12) as i32,
                            mmap: (n(13) as i32, n(14)),
                            fixed_locking: n(17) != 0 || n(18) != 0,
                            page_size_fixed: n(19) != 0,
                        }));
                        cache_sizes.push(Some((n(15) as u8, n(16) as i32)));
                    } else {
                        pager_settings.push(None);
                        cache_sizes.push(None);
                    }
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
        let c_n_op: usize = r[2].parse().unwrap();
        let c_msg = unhex(r[3]);
        let mut cookies: Vec<(i32, i32)> = Vec::new();
        if lines.get(i).is_some_and(|l| l.starts_with("G")) {
            let g: Vec<i32> = lines[i]
                .split(' ')
                .skip(1)
                .map(|x| x.parse().unwrap())
                .collect();
            cookies = g.chunks(2).map(|c| (c[0], c[1])).collect();
            i += 1;
        }
        let c_hash = if c_n_op > 0 {
            let d: Vec<&str> = lines[i].split(' ').collect();
            i += 1;
            Some(u64::from_str_radix(d[1], 16).unwrap())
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
        let mut db = Connection::new(db_enc);
        db.flags = (db.flags
            & !(flags::FULL_COL_NAMES
                | flags::FULL_FSYNC
                | flags::CKPT_FULL_FSYNC
                | flags::CACHE_SPILL
                | flags::NULL_CALLBACK
                | flags::CELL_SIZE_CK
                | flags::IGNORE_CHECKS
                | flags::LEGACY_ALTER
                | flags::QUERY_ONLY
                | flags::READ_UNCOMMIT
                | flags::NO_SCHEMA_ERROR
                | flags::SHORT_COL_NAMES
                | flags::AUTO_INDEX
                | flags::REVERSE_ORDER
                | flags::WRITE_SCHEMA
                | flags::DEFENSIVE
                | flags::COUNT_ROWS
                | flags::FOREIGN_KEYS
                | flags::DEFER_FKS
                | flags::REC_TRIGGERS
                | flags::ENABLE_TRIGGER
                | flags::TRUSTED_SCHEMA))
            | col_flags;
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
        // (code_golden.c resets the schemas before each statement, which
        // reads them again.  The statement C runs to read them commits, in
        // autocommit mode, and so clears PRAGMA defer_foreign_keys.)
        db.schemas_read_by_statement = true;
        if auto_commit {
            db.flags &= !flags::DEFER_FKS;
        }
        // The schema cookies and generations C's program saw.
        for (d, (cookie, gen)) in db.dbs.iter_mut().zip(&cookies) {
            d.schema_cookie = *cookie;
            d.generation = *gen;
        }
        for (d, s) in db.dbs.iter_mut().zip(&sharable) {
            d.sharable = *s;
        }
        // The pager and b-tree settings, and the connection's (step 8f).
        for ((d, ps), cs) in db.dbs.iter_mut().zip(&pager_settings).zip(&cache_sizes) {
            if let Some(ps) = ps {
                d.stand_in = ps.clone();
            }
            if let Some((safety, cache)) = cs {
                d.safety_level = *safety;
                d.cache_size = *cache;
            }
        }
        if conn_settings.len() >= 9 {
            let c = &conn_settings;
            db.temp_store = c[0] as u8;
            db.dflt_lock_mode = c[1] as u8;
            db.n_analysis_limit = c[2] as i32;
            db.busy_timeout = c[3] as i32;
            db.sz_mmap = c[4];
            db.limits[sqlite3::connection::limit::WORKER_THREADS] = c[5] as i32;
            db.wal_autocheckpoint = c[6] as i32;
            sqlite3::malloc::soft_heap_limit64(c[7]);
            sqlite3::malloc::hard_heap_limit64(c[8]);
        }
        sqlite3::os::set_prng_seed(1);
        sqlite3::random::randomness(&mut []);
        let mut p = Parse::new(&mut db, &sql);
        p.code_select = true;
        p.explain_always = true;
        run_parser(&mut p);
        // The schema cookies and generations are C's (the port reads its
        // schemas from rows, not files).
        if let Some(v) = p.v.as_deref_mut() {
            for o in &mut v.ops {
                // (BEGIN's OP_Transaction checks no cookie.)
                if o.opcode == sqlite3::vdbe::opcodes::op::TRANSACTION
                    && matches!(o.p4, sqlite3::vdbe::program::P4::Int32(_))
                {
                    if let Some((c, g)) = cookies.get(o.p1 as usize) {
                        o.p3 = *c;
                        o.p4 = sqlite3::vdbe::program::P4::Int32(*g);
                    }
                }
            }
        }
        // (Eponymous virtual tables -- json_each, pragma_table_info, ...
        // -- come with Phase 8.)
        if p.z_err_msg.as_deref().is_some_and(|m| {
            let m = String::from_utf8_lossy(m).to_ascii_lowercase();
            ["json_each", "json_tree", "pragma_"]
                .iter()
                .any(|v| m.starts_with(&format!("no such table: {v}")))
        }) {
            n_skip += 1;
            continue;
        }
        if let Some(why) = p.unsupported {
            n_skip += 1;
            *skipped.entry(why).or_insert(0) += 1;
            continue;
        }
        // The programs of these pragmas list what the build has (its
        // compile-time options, its functions) or the files of the
        // databases, which the patched C build of this test and the
        // port's stand-in b-trees do not share; the results test
        // (golden_exec) checks them against a default build.
        {
            let t = String::from_utf8_lossy(&sql).to_ascii_lowercase();
            let t = t.trim_start();
            if t.starts_with("pragma")
                && ["database_list", "function_list", "compile_options"]
                    .iter()
                    .any(|w| t.contains(w))
            {
                n_skip += 1;
                *skipped.entry("build-dependent PRAGMA").or_insert(0) += 1;
                continue;
            }
        }
        n += 1;
        let p_msg = p.z_err_msg.clone();
        let out = p.v.as_deref().filter(|_| p.n_err == 0).map(listing);
        let problem = match (c_hash, &out) {
            (Some(h), Some(t)) => {
                n_prog += 1;
                (fnv(t.as_bytes()) != h).then(|| "the programs differ".to_string())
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
                // (A statement with nothing to code, ";" say: C's message
                // is then sqlite3_errmsg's "not an error".)
                let c_msg = if c_msg == b"not an error" {
                    None
                } else {
                    Some(&c_msg[..])
                };
                (p_msg.as_deref() != c_msg).then(|| {
                    format!(
                        "error {:?}, C's {:?}",
                        p_msg.as_deref().map(String::from_utf8_lossy),
                        c_msg.map(String::from_utf8_lossy)
                    )
                })
            }
        };
        let out = out.unwrap_or_default();
        if let Some(why) = problem {
            if let Ok(dir) = std::env::var("CODE_DUMP_DIR") {
                let k = failures.len();
                let head = format!("{}\n{why}\n", String::from_utf8_lossy(&sql));
                let mut pt = head.clone().into_bytes();
                pt.extend_from_slice(out.as_bytes());
                std::fs::write(format!("{dir}/{k}.port"), pt).unwrap();
                let ct = format!("{head}{}", c_full.clone().unwrap_or_default());
                std::fs::write(format!("{dir}/{k}.c"), ct).unwrap();
            }
            let mut s = format!(
                "golden line {at}: {}\n  {why}\n",
                String::from_utf8_lossy(&sql)
            );
            if failures.len() < 3 {
                s.push_str("--- port:\n");
                s.push_str(&out);
                if let Some(c) = &c_full {
                    s.push_str("--- C:\n");
                    s.push_str(c);
                }
            }
            failures.push(s);
        }
    }
    eprintln!(
        "{n} statements compared ({n_prog} programs, {n_err} errors), {n_skip} skipped, {} mismatches",
        failures.len()
    );
    eprintln!("skipped: {skipped:?}");
    assert!(n > 300, "too few statements: {n}");
    if !failures.is_empty() {
        let k = failures.len();
        failures.truncate(12);
        panic!("{k} mismatches:\n{}", failures.join("\n"));
    }
}
