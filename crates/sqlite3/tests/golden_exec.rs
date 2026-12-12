//! Running SQL against C (Phase 7).
//!
//! `tools/golden/exec_golden.c` runs the statements of SQLite's own test
//! scripts in order, a new in-memory database for each script, and records
//! each statement's result columns, rows and final error.  This test runs
//! the same statements through the port and compares.
//!
//! Once the port reports that something is not supported yet, the rest of
//! that script is skipped (its databases no longer match C's), and the
//! summary counts the reasons.  A script is also left after a statement C
//! interrupted for running too long, and after the first mismatch.
//!
//! `EXEC_GOLDEN` names another golden file to run; `EXEC_SHOW` sets how
//! many mismatches are shown (default 10); `EXEC_DUMP` names a directory
//! to write each mismatch's two outputs to.

use std::collections::HashMap;
use std::fmt::Write as _;

use sqlite3::connection::Connection;
use sqlite3::vdbe::Step;

fn unhex(s: &str) -> Vec<u8> {
    if s == "-" {
        return Vec::new();
    }
    (0..s.len() / 2)
        .map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap())
        .collect()
}

fn hex(z: &[u8]) -> String {
    if z.is_empty() {
        return "-".into();
    }
    z.iter().fold(String::new(), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

/// `exec_golden.c`'s `hexText`: [`hex`] with the working directory's path
/// written "@W".
fn hex_text(z: &[u8], work: &[u8]) -> String {
    if work.is_empty() {
        return hex(z);
    }
    let mut out = Vec::with_capacity(z.len());
    let mut i = 0;
    while i < z.len() {
        if z[i..].starts_with(work) {
            out.extend_from_slice(b"@W");
            i += work.len();
        } else {
            out.push(z[i]);
            i += 1;
        }
    }
    hex(&out)
}

/// The lines the port gives for `sql`, as `exec_golden.c` prints them
/// (after the "s" line).
fn run(db: &mut Connection, sql: &[u8], work: &[u8]) -> Vec<String> {
    sqlite3::os::set_prng_seed(1);
    sqlite3::random::randomness(&mut []);
    let mut out = Vec::new();
    let rc = match db.prepare_v2(sql) {
        Err(e) => e.0,
        Ok((None, _)) => 0,
        Ok((Some(mut st), _)) => {
            let n = st.column_count();
            let mut h = format!("h {n}");
            for i in 0..n {
                let name = st.column_name(i).unwrap_or_default();
                let ty = st.column_decltype(i).unwrap_or_default();
                let _ = write!(h, " {} {}", hex(&name), hex(&ty));
            }
            out.push(h);
            while let Ok(Step::Row) = st.step(db) {
                let mut r = String::from("r");
                for i in 0..n {
                    match st.column_type(db, i) {
                        5 => r.push_str(" n"),
                        1 => {
                            let _ = write!(r, " i{}", st.column_int64(db, i));
                        }
                        2 => {
                            let _ = write!(r, " f{:016x}", st.column_double(db, i).to_bits());
                        }
                        3 => {
                            let z = st.column_text(db, i).unwrap_or_default();
                            let _ = write!(r, " t{}", hex_text(&z, work));
                        }
                        _ => {
                            let z = st.column_blob(db, i).unwrap_or_default();
                            let _ = write!(r, " b{}", hex(&z));
                        }
                    }
                }
                out.push(r);
            }
            st.finalize(db).0
        }
    };
    out.push(format!("> {rc} {}", hex_text(&db.errmsg(), work)));
    out
}

/// A reason to stop comparing a script: the port lacks something.
fn not_yet(lines: &[String]) -> Option<String> {
    let last = lines.last()?;
    let msg = String::from_utf8_lossy(&unhex(last.split(' ').nth(2).unwrap_or("-"))).into_owned();
    if msg.contains("is not supported yet") {
        return Some(msg);
    }
    // (Eponymous virtual tables come with Phase 8.)
    for t in [
        "pragma_",
        "json_each",
        "json_tree",
        "carray",
        "sqlite_dbpage",
        "sqlite_stmt",
        "dbstat",
        "generate_series",
    ] {
        if msg.starts_with(&format!("no such table: {t}"))
            || msg.starts_with(&format!("no such table: main.{t}"))
        {
            return Some(format!("no such table: {t}... (Phase 8)"));
        }
    }
    None
}

#[test]
fn results_match_c() {
    let path = std::env::var("EXEC_GOLDEN").map_or_else(
        |_| std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/exec.txt"),
        std::path::PathBuf::from,
    );
    let text = std::fs::read_to_string(&path).expect("the golden file");
    let show: usize = std::env::var("EXEC_SHOW")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(10);
    let work = std::env::temp_dir().join(format!("sqlite-rs-exec-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).unwrap();
    // (Its real path, as getcwd() and so the database file names have it.)
    let work = std::fs::canonicalize(&work).unwrap();
    let work_bytes = {
        use std::os::unix::ffi::OsStrExt;
        work.as_os_str().as_bytes().to_vec()
    };
    let saved_dir = std::env::current_dir().unwrap();
    // As exec_golden.c: a fixed "now", and local time is UTC.
    sqlite3::os::set_test_current_time(212_635_240_496_789);
    sqlite3::os::set_alt_localtime(Some(sqlite3::os::gmtime));
    std::env::set_current_dir(&work).unwrap();

    let lines: Vec<&str> = text.lines().collect();
    let mut db: Option<Connection> = None;
    let mut skipping = false;
    let mut script = "";
    let (mut n, mut n_bad, mut n_skip_stmt) = (0usize, 0usize, 0usize);
    let mut skipped: HashMap<String, usize> = HashMap::new();
    let mut i = 0;
    let mut n_script = 0;
    while i < lines.len() {
        let l = lines[i];
        if let Some(name) = l.strip_prefix("# ") {
            script = name;
            // A working directory for each script, as exec_golden.c has.
            n_script += 1;
            let dir = work.join(format!("s{n_script}"));
            std::fs::create_dir_all(&dir).unwrap();
            std::env::set_current_dir(&dir).unwrap();
            drop(db.take());
            db = Some(Connection::open_default(":memory:").expect("open"));
            skipping = false;
            i += 1;
            continue;
        }
        let sql = unhex(l.strip_prefix("s ").expect("an s line"));
        i += 1;
        let start = i;
        while i < lines.len() && !lines[i].starts_with("s ") && !lines[i].starts_with("# ") {
            i += 1;
        }
        let want: Vec<String> = lines[start..i].iter().map(|s| (*s).to_string()).collect();
        if skipping {
            n_skip_stmt += 1;
            continue;
        }
        // C interrupted it: the port has no progress handler yet.
        if want.last().is_some_and(|w| w.starts_with("> 9 ")) {
            *skipped.entry("interrupted by C".into()).or_insert(0) += 1;
            skipping = true;
            n_skip_stmt += 1;
            continue;
        }
        let got = run(db.as_mut().expect("a connection"), &sql, &work_bytes);
        if let Some(why) = not_yet(&got) {
            *skipped.entry(why).or_insert(0) += 1;
            skipping = true;
            n_skip_stmt += 1;
            continue;
        }
        n += 1;
        if got != want {
            n_bad += 1;
            skipping = true;
            if let Ok(d) = std::env::var("EXEC_DUMP") {
                let _ = std::fs::write(format!("{d}/{n_bad}.c"), want.join("\n"));
                let _ = std::fs::write(format!("{d}/{n_bad}.port"), got.join("\n"));
            }
            if n_bad <= show {
                eprintln!("--- {script}: {}", String::from_utf8_lossy(&sql).trim());
                for (k, w) in want.iter().enumerate() {
                    let g = got.get(k).map_or("", String::as_str);
                    if g != w {
                        eprintln!("  line {k}\n    C:    {}\n    port: {}", trunc(w), trunc(g));
                        break;
                    }
                }
                if got.len() != want.len() {
                    eprintln!("  C: {} lines, port: {} lines", want.len(), got.len());
                }
            }
        }
    }
    std::env::set_current_dir(saved_dir).unwrap();
    let _ = std::fs::remove_dir_all(&work);
    let mut sk: Vec<_> = skipped.into_iter().collect();
    sk.sort_by_key(|x| std::cmp::Reverse(x.1));
    eprintln!(
        "{n} statements compared, {n_bad} mismatches (each ends its script), {n_skip_stmt} skipped"
    );
    for (why, c) in sk.iter().take(40) {
        eprintln!("  {c:6}  {why}");
    }
    assert_eq!(n_bad, 0, "the results differ");
}

fn trunc(s: &str) -> String {
    if s.len() > 200 {
        format!("{}...", &s[..200])
    } else {
        s.to_string()
    }
}
