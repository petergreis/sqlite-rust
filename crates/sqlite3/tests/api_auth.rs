//! The authorizer (`sqlite3_set_authorizer`).  The same calls as
//! `tools/golden/api_auth.c` make the same output
//! (`tests/data/api_auth.expected`, from the C library): every request the
//! authorizer gets, and what refusing or ignoring one does.

use std::sync::{Arc, Mutex};

use sqlite3::connection::Connection;

type Out = Arc<Mutex<Vec<String>>>;

fn push(out: &Out, s: String) {
    out.lock().unwrap().push(s);
}

fn run(db: &mut Connection, out: &Out, sql: &str) {
    push(out, format!("> {sql}"));
    let o = out.clone();
    let r = db.exec(
        sql.as_bytes(),
        Some(&mut |row: &[Option<Vec<u8>>], _n: &[Vec<u8>]| {
            push(
                &o,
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
    if let Err((_, m)) = r {
        let code = db.extended_errcode().0;
        push(out, format!("ERR {code} {}", String::from_utf8_lossy(&m)));
    }
}

/// A rule: refuse or ignore (the last value) requests with this code and,
/// if given, these first two arguments.
type Rule = (i32, Option<&'static str>, Option<&'static str>, i32);

struct State {
    verbose: bool,
    rule: Option<Rule>,
}

#[test]
fn authorizer_as_c() {
    let out: Out = Arc::new(Mutex::new(Vec::new()));
    let o = &out;
    let st = Arc::new(Mutex::new(State {
        verbose: true,
        rule: None,
    }));
    let mut db = Connection::open_default(":memory:").unwrap();
    let (o2, s2) = (out.clone(), st.clone());
    db.set_authorizer(Some(Box::new(move |code, a, b, c, d| {
        let s = s2.lock().unwrap();
        if s.verbose {
            let f = |x: Option<&str>| x.unwrap_or("-").to_string();
            push(
                &o2,
                format!("  A {code} {} {} {} {}", f(a), f(b), f(c), f(d)),
            );
        }
        if let Some((rc, ra, rb, ret)) = s.rule {
            if rc == code && ra.is_none_or(|x| a == Some(x)) && rb.is_none_or(|x| b == Some(x)) {
                return ret;
            }
        }
        0
    })));
    run(
        &mut db,
        o,
        "CREATE TABLE t(a INTEGER PRIMARY KEY, b, c DEFAULT (upper('x')))",
    );
    run(
        &mut db,
        o,
        "CREATE TABLE p(k PRIMARY KEY); CREATE TABLE ch(x REFERENCES p(k))",
    );
    run(&mut db, o, "PRAGMA foreign_keys=ON");
    run(&mut db, o, "INSERT INTO t(b) VALUES(1),(2)");
    run(
        &mut db,
        o,
        "INSERT INTO p VALUES(1); INSERT INTO ch VALUES(1)",
    );
    run(&mut db, o, "SELECT a, b, c FROM t WHERE b>0 ORDER BY a");
    run(&mut db, o, "SELECT count(*) FROM t");
    run(&mut db, o, "CREATE VIEW v AS SELECT a, b+1 AS bb FROM t");
    run(&mut db, o, "SELECT * FROM v");
    run(&mut db, o, "SELECT * FROM (SELECT b FROM t) AS sq");
    run(&mut db, o, "UPDATE t SET b=b+1 WHERE a=1");
    run(
        &mut db,
        o,
        "CREATE TEMP TRIGGER tr AFTER UPDATE ON t BEGIN INSERT INTO p VALUES(new.b*100); END",
    );
    run(&mut db, o, "UPDATE t SET b=5 WHERE a=2");
    run(&mut db, o, "DELETE FROM t WHERE a=1");
    run(&mut db, o, "CREATE INDEX tb ON t(b); DROP INDEX tb");
    run(
        &mut db,
        o,
        "WITH RECURSIVE r(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM r WHERE i<3) SELECT * FROM r",
    );
    run(&mut db, o, "BEGIN; SAVEPOINT s; RELEASE s; COMMIT");
    run(&mut db, o, "ATTACH ':memory:' AS aux; DETACH aux");
    run(&mut db, o, "ANALYZE; REINDEX t");
    run(
        &mut db,
        o,
        "ALTER TABLE t ADD COLUMN d; ALTER TABLE t RENAME COLUMN d TO e; ALTER TABLE t DROP COLUMN e",
    );
    run(&mut db, o, "PRAGMA user_version");
    run(
        &mut db,
        o,
        "CREATE TABLE t2(x); INSERT INTO t2 SELECT * FROM p",
    );
    run(&mut db, o, "DROP TRIGGER tr; DROP VIEW v; DROP TABLE t2");
    st.lock().unwrap().verbose = false;
    st.lock().unwrap().rule = Some((20, Some("t"), Some("b"), 2));
    run(&mut db, o, "SELECT a, b FROM t");
    st.lock().unwrap().rule = Some((20, Some("t"), Some("b"), 1));
    run(&mut db, o, "SELECT a, b FROM t");
    st.lock().unwrap().rule = Some((9, Some("t"), None, 2));
    run(&mut db, o, "DELETE FROM t; SELECT count(*) FROM t");
    st.lock().unwrap().rule = Some((18, Some("t"), None, 1));
    run(&mut db, o, "INSERT INTO t(b) VALUES(9)");
    st.lock().unwrap().rule = Some((23, Some("t"), Some("b"), 2));
    run(&mut db, o, "UPDATE t SET b=77; SELECT b FROM t");
    st.lock().unwrap().rule = Some((31, None, Some("upper"), 1));
    run(&mut db, o, "SELECT upper('a')");
    run(&mut db, o, "INSERT INTO t(b) VALUES(3)");
    st.lock().unwrap().rule = Some((31, None, Some("lower"), 2));
    run(&mut db, o, "SELECT lower('A')");
    st.lock().unwrap().rule = Some((21, None, None, 1));
    run(&mut db, o, "SELECT 1");
    st.lock().unwrap().rule = Some((19, Some("user_version"), None, 1));
    run(&mut db, o, "PRAGMA user_version=3");
    st.lock().unwrap().rule = Some((22, Some("BEGIN"), None, 1));
    run(&mut db, o, "BEGIN");
    st.lock().unwrap().rule = Some((2, None, None, 1));
    run(&mut db, o, "CREATE TABLE z(y)");
    st.lock().unwrap().rule = Some((11, None, None, 1));
    run(&mut db, o, "DROP TABLE ch");
    st.lock().unwrap().rule = Some((26, None, None, 1));
    run(&mut db, o, "ALTER TABLE t RENAME TO t9");
    st.lock().unwrap().rule = Some((33, None, None, 1));
    run(
        &mut db,
        o,
        "WITH RECURSIVE r(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM r WHERE i<3) SELECT * FROM r",
    );
    st.lock().unwrap().rule = Some((20, Some("p"), Some("k"), 2));
    run(&mut db, o, "INSERT INTO ch VALUES(1)");
    st.lock().unwrap().rule = Some((20, Some("t"), Some("a"), 77));
    run(&mut db, o, "SELECT a FROM t");
    st.lock().unwrap().rule = Some((1, None, None, 1));
    run(&mut db, o, "CREATE INDEX ti ON t(b)");
    st.lock().unwrap().rule = Some((24, None, None, 1));
    run(&mut db, o, "ATTACH 'x.db' AS x");
    db.set_authorizer(None);
    run(&mut db, o, "SELECT a, b FROM t");
    db.close();

    let got = out.lock().unwrap().join("\n") + "\n";
    let want = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/data/api_auth.expected"
    ))
    .unwrap();
    if let Ok(f) = std::env::var("AUTH_GOT") {
        std::fs::write(f, &got).unwrap();
    }
    if got != want {
        let g: Vec<&str> = got.lines().collect();
        let w: Vec<&str> = want.lines().collect();
        let i = g
            .iter()
            .zip(&w)
            .position(|(a, b)| a != b)
            .unwrap_or(g.len().min(w.len()));
        panic!(
            "first difference at line {}:\n got: {:?}\nwant: {:?}\n(context: {:?})",
            i + 1,
            g.get(i),
            w.get(i),
            &w[i.saturating_sub(4)..(i + 2).min(w.len())]
        );
    }
}
