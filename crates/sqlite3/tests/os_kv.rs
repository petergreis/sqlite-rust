//! The key-value VFS, "kvvfs" (`os_kv.c`), over its file store: the
//! records it writes for the "local" and "session" databases.  The
//! expected output is what the C library (built with
//! `SQLITE_OS_KV_OPTIONAL`) gives with `tools/golden/os_kv.c`.
//!
//! (The store's files are in the current directory: this test is alone in
//! its process, and moves into a directory of its own.)

use sqlite3::connection::Connection;
use sqlite3::os::OpenFlags;

fn run(db: &mut Connection, out: &mut Vec<String>, sql: &str) {
    out.push(format!("> {sql}"));
    let mut rows = Vec::new();
    let r = db.exec(
        sql.as_bytes(),
        Some(&mut |row: &[Option<Vec<u8>>], _n: &[Vec<u8>]| {
            rows.push(
                row.iter()
                    .map(|c| {
                        c.as_ref()
                            .map_or("NULL".to_string(), |v| String::from_utf8_lossy(v).into())
                    })
                    .collect::<Vec<_>>()
                    .join("|"),
            );
            true
        }),
    );
    out.extend(rows);
    if let Err((_, m)) = r {
        let code = db.extended_errcode().0;
        out.push(format!("ERR {code} {}", String::from_utf8_lossy(&m)));
    }
}

/// The records: name, size and (up to 200 bytes of) content.
fn dump(out: &mut Vec<String>) {
    out.push("## records".into());
    let mut names: Vec<String> = std::fs::read_dir(".")
        .unwrap()
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter(|n| n.starts_with("kvvfs-"))
        .collect();
    names.sort();
    for n in names {
        let data = std::fs::read(&n).unwrap();
        let shown = &data[..data.len().min(200)];
        out.push(format!(
            "{n} {} {}",
            data.len(),
            String::from_utf8_lossy(shown)
        ));
    }
}

fn open(out: &mut Vec<String>, uri: &str) -> Option<Connection> {
    let flags = OpenFlags::READWRITE | OpenFlags::CREATE | OpenFlags::URI;
    match Connection::open(uri, flags) {
        Ok(db) => {
            out.push(format!("open {uri}: 0"));
            Some(db)
        }
        Err((rc, _)) => {
            out.push(format!("open {uri}: {}", rc.0));
            None
        }
    }
}

#[test]
fn kvvfs_records() {
    let dir = std::env::temp_dir().join(format!("sqlite3-os-kv-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::env::set_current_dir(&dir).unwrap();
    sqlite3::os::kv::register();

    let mut out = Vec::new();
    let o = &mut out;
    let mut db = open(o, "file:local?vfs=kvvfs").unwrap();
    run(
        &mut db,
        o,
        "CREATE TABLE t1(a INTEGER PRIMARY KEY, b TEXT, c BLOB)",
    );
    dump(o);
    run(
        &mut db,
        o,
        "INSERT INTO t1 VALUES(1,'one',zeroblob(10)),(2,'two',x'00010203000000ff'),(3,printf('%.*c',3000,'x'),zeroblob(5000))",
    );
    run(&mut db, o, "SELECT a, length(b), hex(c) FROM t1 WHERE a<3");
    dump(o);
    run(
        &mut db,
        o,
        "BEGIN; UPDATE t1 SET b='changed' WHERE a=1; DELETE FROM t1 WHERE a=3;",
    );
    run(&mut db, o, "SELECT a, b FROM t1");
    run(&mut db, o, "ROLLBACK");
    run(&mut db, o, "SELECT a, length(b) FROM t1");
    dump(o);
    run(
        &mut db,
        o,
        "CREATE TEMP TABLE tt(x); INSERT INTO tt VALUES(42); SELECT * FROM tt",
    );
    run(&mut db, o, "PRAGMA journal_mode");
    run(&mut db, o, "PRAGMA journal_mode=WAL");
    run(&mut db, o, "DELETE FROM t1 WHERE a=3; VACUUM");
    run(&mut db, o, "PRAGMA page_count; PRAGMA integrity_check");
    dump(o);
    drop(db);

    let mut db = open(o, "file:session?vfs=kvvfs").unwrap();
    run(
        &mut db,
        o,
        "PRAGMA page_size=1024; CREATE TABLE s(x); INSERT INTO s VALUES('session data')",
    );
    run(&mut db, o, "SELECT * FROM s");
    dump(o);
    drop(db);

    // Only "local" and "session" open.  (The C test runs its SQL on the
    // failed handle, which gives the open's error.)
    assert!(open(o, "file:other?vfs=kvvfs").is_none());
    o.push("> SELECT 1".into());
    o.push("ERR 14 (null)".into());

    let mut db = open(o, "file:local?vfs=kvvfs").unwrap();
    run(&mut db, o, "SELECT a, b, hex(c) FROM t1 WHERE a<3");
    run(&mut db, o, "DROP TABLE t1; PRAGMA page_count");
    dump(o);
    drop(db);

    // With the kvvfs feature (SQLITE_OS_KV_OPTIONAL), kvvfs is there from
    // the start and ":localStorage:" names the "local" database.
    #[cfg(all(unix, feature = "kvvfs"))]
    {
        let mut db = Connection::open_default(":localStorage:").unwrap();
        let mut o2 = Vec::new();
        run(&mut db, &mut o2, "SELECT count(*) FROM sqlite_schema");
        assert_eq!(o2[1], "0");
    }

    let want: Vec<&str> = include_str!("data/os_kv.expected").lines().collect();
    for (i, (g, w)) in out.iter().zip(want.iter()).enumerate() {
        assert_eq!(g, w, "line {}", i + 1);
    }
    assert_eq!(out.len(), want.len());
    let _ = std::fs::remove_dir_all(&dir);
}
