//! Reading schemas from database files against C (Phase 6 step 3b).
//!
//! `tools/golden/schema_file_golden.c` builds a few databases
//! (`tests/data/schema_files/`: schemas of many shapes, UTF-16, a schema
//! table several pages deep with overflow, an empty file, odd
//! `sqlite_stat1` tables, an attached database) and reads their schemas as
//! built and with bytes changed: header fields (file format, text
//! encoding, schema cookie, default cache size, page count, the header
//! string) and random damage to the first pages, some with a low limit on
//! the number of schema objects.  For each it records `sqlite3Init`'s result and a hash of
//! the schemas' picture (`sqlite3::sql::schema_dump`) with what was read
//! from the headers.  This test makes the same files and reads them with
//! the port.
//!
//! With `SCHEMA_FULL_FILE` set to the output of `SCHEMA_FULL=1
//! schema_file_golden`, a mismatch also shows C's picture.

use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use sqlite3::btree::{Btree, DbConfig};
use sqlite3::connection::{Connection, Db};
use sqlite3::os::{FileName, OpenFlags};
use sqlite3::sql::prepare::init;
use sqlite3::sql::schema_dump::{dump_meta, dump_schema};
use sqlite3::utf::Encoding;

fn fnv(z: &[u8]) -> u64 {
    z.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3)
    })
}

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len() / 2)
        .map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap())
        .collect()
}

fn open(path: &Path) -> Btree {
    Btree::open(
        sqlite3::os::vfs_find(None).unwrap(),
        Some(&FileName::new(path.as_os_str().as_bytes())),
        DbConfig {
            pager_flags: sqlite3::pager::pager_flags::CACHESPILL,
            ..DbConfig::default()
        },
        0,
        OpenFlags::READWRITE | OpenFlags::CREATE | OpenFlags::MAIN_DB,
    )
    .unwrap()
}

fn full_pictures() -> Vec<String> {
    let Ok(path) = std::env::var("SCHEMA_FULL_FILE") else {
        return Vec::new();
    };
    let text =
        String::from_utf8_lossy(&std::fs::read(path).expect("SCHEMA_FULL_FILE")).into_owned();
    let mut v: Vec<String> = Vec::new();
    for l in text.lines() {
        if l.starts_with("L ") {
            v.push(String::new());
        } else if let Some(d) = l.strip_prefix("| ") {
            let last = v.last_mut().unwrap();
            last.push_str(d);
            last.push('\n');
        }
    }
    v
}

#[test]
fn schema_files_match_c() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data");
    let golden = String::from_utf8(std::fs::read(root.join("schema_file.txt")).unwrap()).unwrap();
    let full = full_pictures();
    let work: PathBuf = std::env::temp_dir().join(format!("schema_file_{}", std::process::id()));
    std::fs::create_dir_all(&work).unwrap();
    let (mut main, mut aux, mut limit) = (String::new(), None::<String>, -1i32);
    let mut patches = String::new();
    let (mut n, mut n_load, mut n_err) = (0, 0, 0);
    let mut failures = Vec::new();
    for (lineno, l) in golden.lines().enumerate() {
        let f: Vec<&str> = l.split(' ').collect();
        match f[0] {
            "F" => {
                main = f[2].to_string();
                aux = (f[3] != "-").then(|| f[3].to_string());
                limit = f[4].parse().unwrap();
                continue;
            }
            "V" => {
                patches = f[1].to_string();
                continue;
            }
            "L" => {}
            _ => continue,
        }
        n_load += 1;
        if f[1] == "skip" {
            continue;
        }
        n += 1;
        let c_rc: i32 = f[1].parse().unwrap();
        let c_msg = match f[2] {
            "N" => None,
            "-" => Some(Vec::new()),
            h => Some(unhex(h)),
        };
        let c_hash = u64::from_str_radix(f[3], 16).unwrap();
        if c_rc != 0 {
            n_err += 1;
        }
        // The files.
        let pm = work.join("v.db");
        let pa = work.join("v-aux.db");
        let mut am = std::fs::read(root.join("schema_files").join(&main)).unwrap();
        let mut aa = aux
            .as_ref()
            .map(|a| std::fs::read(root.join("schema_files").join(a)).unwrap());
        let mut aux_patched = aa.clone();
        if patches != "-" {
            for p in patches.split(',') {
                let (file, rest) = p.split_once('@').unwrap();
                let (off, v) = rest.split_once('=').unwrap();
                let (off, v): (usize, u8) = (off.parse().unwrap(), v.parse().unwrap());
                let a = if file == "m" {
                    &mut am
                } else {
                    aux_patched.as_mut().unwrap()
                };
                a[off] = v;
            }
        }
        std::fs::write(&pm, &am).unwrap();
        let mut db = Connection::new(Encoding::Utf8);
        db.dbs = vec![Db::new("main", Some(open(&pm))), Db::new("temp", None)];
        if limit >= 0 {
            db.limits[sqlite3::connection::limit::SCHEMA] = limit;
        }
        if let Some(clean) = aa.as_mut() {
            // As C's harness: attach the file as built (which reads every
            // schema), forget the schemas, change the file under the
            // connection, read them again.
            std::fs::write(&pa, &*clean).unwrap();
            db.dbs.push(Db::new("aux", Some(open(&pa))));
            init(&mut db).expect("the files as built read");
            db.reset_all_schemas();
            std::fs::write(&pa, aux_patched.as_ref().unwrap()).unwrap();
        }
        let (rc, msg) = match init(&mut db) {
            Ok(()) => (0, None),
            Err((rc, m)) => (rc.0, m),
        };
        let mut pic = Vec::new();
        for k in 0..db.dbs.len() {
            pic.extend(dump_schema(&db, k));
        }
        pic.extend(dump_meta(&db));
        drop(db);
        if rc != c_rc || msg != c_msg || fnv(&pic) != c_hash {
            if let Ok(dir) = std::env::var("SCHEMA_DUMP_DIR") {
                std::fs::write(Path::new(&dir).join(format!("load{n_load}.txt")), &pic).unwrap();
            }
            let mut s = format!(
                "load {n_load} (line {}): {main} {aux:?} {patches}: C rc={c_rc} msg={:?}; port rc={rc} msg={:?}\n",
                lineno + 1,
                c_msg.as_deref().map(String::from_utf8_lossy),
                msg.as_deref().map(String::from_utf8_lossy),
            );
            if failures.len() < 2 {
                s.push_str("port:\n");
                s.push_str(&String::from_utf8_lossy(&pic));
                if let Some(c) = full.get(n_load - 1) {
                    s.push_str("C:\n");
                    s.push_str(c);
                }
            }
            failures.push(s);
        }
    }
    let _ = std::fs::remove_dir_all(&work);
    eprintln!("{n} schema reads from files compared ({n_err} with errors)");
    assert!(n > 300, "too few: {n}");
    if !failures.is_empty() {
        let k = failures.len();
        failures.truncate(8);
        panic!("{k} mismatches:\n{}", failures.join("\n"));
    }
}

/// `sqlite3LocateTable` reads the schemas on first use; `schemaIsValid`
/// notices a schema changed in the file under the connection.
#[test]
fn locate_reads_and_cookie_checks() {
    use sqlite3::error::ErrorCode;
    use sqlite3::sql::build::{locate_table, LOCATE_NOERR, LOCATE_VIEW};
    use sqlite3::sql::prepare::schema_is_valid;
    use sqlite3::sql::Parse;

    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/schema_files");
    let work = std::env::temp_dir().join(format!("schema_locate_{}", std::process::id()));
    std::fs::create_dir_all(&work).unwrap();
    let path = work.join("v.db");
    let mut bytes = std::fs::read(root.join("shapes.db")).unwrap();
    std::fs::write(&path, &bytes).unwrap();
    let mut db = Connection::new(Encoding::Utf8);
    db.dbs = vec![Db::new("main", Some(open(&path))), Db::new("temp", None)];
    {
        let mut p = Parse::new(&mut db, b"");
        assert_eq!(
            locate_table(&mut p, 0, b"T1", None),
            Some((0, b"t1".to_vec()))
        );
        assert!(p.db.dbs[0].schema_loaded);
        assert_eq!(
            locate_table(&mut p, 0, b"sqlite_schema", Some(b"main")),
            Some((0, b"sqlite_master".to_vec()))
        );
        assert_eq!(locate_table(&mut p, LOCATE_NOERR, b"nosuch", None), None);
        assert_eq!(p.n_err, 0);
        assert_eq!(
            locate_table(&mut p, LOCATE_VIEW, b"nosuch", Some(b"main")),
            None
        );
        assert_eq!(
            p.z_err_msg.as_deref(),
            Some(&b"no such view: main.nosuch"[..])
        );
        assert!(p.check_schema);
        schema_is_valid(&mut p);
        assert_eq!(p.rc, ErrorCode::ERROR);
        assert!(p.db.dbs[0].schema_loaded);
    }
    // Another connection changes the schema: the cookie (and the change
    // counter, so the pager drops its cache) move on.
    bytes[43] = bytes[43].wrapping_add(1);
    bytes[27] = bytes[27].wrapping_add(1);
    std::fs::write(&path, &bytes).unwrap();
    {
        let mut p = Parse::new(&mut db, b"");
        schema_is_valid(&mut p);
        assert_eq!(p.rc, ErrorCode::SCHEMA);
        assert!(!p.db.dbs[0].schema_loaded);
        p.db.m_db_flags &= !sqlite3::connection::DBFLAG_SCHEMA_KNOWN_OK;
        assert!(locate_table(&mut p, 0, b"t2", None).is_some());
        assert_eq!(
            p.db.dbs[0].schema_cookie,
            i32::from(bytes[43]) | (i32::from(bytes[42]) << 8)
        );
    }
    drop(db);
    let _ = std::fs::remove_dir_all(&work);
}
