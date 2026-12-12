use sqlite3::connection::Connection;

fn run(db: &mut Connection, sql: &str) -> Vec<String> {
    let mut out = Vec::new();
    let r = db.exec(
        sql.as_bytes(),
        Some(&mut |row: &[Option<Vec<u8>>], _n: &[Vec<u8>]| {
            out.push(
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
    if let Err((rc, m)) = r {
        out.push(format!("ERR {:?} {}", rc, String::from_utf8_lossy(&m)));
    }
    out
}

/// SQL runs end to end through `Connection::open`, `prepare_v2` and
/// `exec` (Phase 7 step 1).
#[test]
fn smoke() {
    let mut db = Connection::open_default(":memory:").unwrap();
    let cases: &[(&str, &[&str])] = &[
        ("CREATE TABLE t(a INTEGER PRIMARY KEY, b TEXT, c REAL)", &[]),
        (
            "INSERT INTO t VALUES(1,'one',1.5),(2,'two',2.5),(3,'three',NULL)",
            &[],
        ),
        (
            "SELECT * FROM t ORDER BY a DESC",
            &["3|three|NULL", "2|two|2.5", "1|one|1.5"],
        ),
        ("CREATE INDEX tb ON t(b)", &[]),
        ("SELECT a FROM t WHERE b='two'", &["2"]),
        ("UPDATE t SET c=c*2 WHERE a<3", &[]),
        (
            "SELECT a,c FROM t ORDER BY a",
            &["1|3.0", "2|5.0", "3|NULL"],
        ),
        ("DELETE FROM t WHERE a=1", &[]),
        ("SELECT a,b FROM t ORDER BY a", &["2|two", "3|three"]),
        ("CREATE TEMP TABLE x(y)", &[]),
        ("INSERT INTO x SELECT b FROM t ORDER BY a", &[]),
        ("SELECT * FROM x", &["two", "three"]),
        ("SELECT 1+2, 'a'||'b', NULL", &["3|ab|NULL"]),
        ("SELECT name FROM sqlite_schema ORDER BY name", &["t", "tb"]),
        ("DROP TABLE t", &[]),
        ("SELECT name FROM sqlite_schema", &[]),
        (
            "SELECT * FROM nosuch",
            &["ERR SQLITE_ERROR no such table: nosuch"],
        ),
    ];
    for (sql, want) in cases {
        assert_eq!(run(&mut db, sql), *want, "{sql}");
    }
}
