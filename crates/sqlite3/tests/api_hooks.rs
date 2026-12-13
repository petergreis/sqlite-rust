//! The connection's hooks: update, commit and rollback hooks, the progress
//! handler, and the busy handler and timeout.  The same calls as
//! `tools/golden/api_hooks.c` make the same output
//! (`tests/data/api_hooks.expected`, from the C library).

use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex};

use sqlite3::connection::Connection;

type Out = Arc<Mutex<Vec<String>>>;

fn push(out: &Out, s: String) {
    out.lock().unwrap().push(s);
}

fn run(db: &mut Connection, out: &Out, sql: &str) {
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
    // The C program prints each row from its callback, before the hooks a
    // later statement of the same text calls; the scripts here keep rows
    // last in their text, so printing them afterwards is the same.
    for r in rows {
        push(out, r);
    }
    if let Err((_, m)) = r {
        let code = db.extended_errcode().0;
        push(out, format!("ERR {code} {}", String::from_utf8_lossy(&m)));
    }
}

#[test]
fn hooks_as_c() {
    let out: Out = Arc::new(Mutex::new(Vec::new()));
    let mut db = Connection::open_default(":memory:").unwrap();
    let o = out.clone();
    db.update_hook(Some(Box::new(
        move |_: &mut Connection, op, d: &str, t: &str, r| {
            push(&o, format!("U {op} {d} {t} {r}"));
        },
    )));
    let n_commit = Arc::new(AtomicI32::new(0));
    let veto = Arc::new(AtomicBool::new(false));
    let (o, n, v) = (out.clone(), n_commit.clone(), veto.clone());
    db.commit_hook(Some(Box::new(move |_: &mut Connection| {
        n.fetch_add(1, Ordering::SeqCst);
        push(&o, "C".into());
        v.load(Ordering::SeqCst)
    })));
    let o = out.clone();
    db.rollback_hook(Some(Box::new(move |_: &mut Connection| {
        push(&o, "R".into())
    })));
    let o = &out;
    run(&mut db, o, "ATTACH ':memory:' AS aux");
    run(
        &mut db,
        o,
        "CREATE TABLE t(a INTEGER PRIMARY KEY, b UNIQUE); \
         CREATE TABLE w(k PRIMARY KEY, v) WITHOUT ROWID; CREATE TABLE aux.x(y)",
    );
    run(
        &mut db,
        o,
        "INSERT INTO t VALUES(1,'a'),(2,'b'); INSERT INTO w VALUES(1,2); \
         INSERT INTO aux.x VALUES(5)",
    );
    run(
        &mut db,
        o,
        "UPDATE t SET b='c' WHERE a=2; UPDATE t SET a=10 WHERE a=1",
    );
    run(&mut db, o, "INSERT OR REPLACE INTO t VALUES(3,'c')");
    run(
        &mut db,
        o,
        "INSERT INTO t VALUES(3,'z') ON CONFLICT(a) DO UPDATE SET b='zz'",
    );
    run(&mut db, o, "DELETE FROM t WHERE a=10; DELETE FROM aux.x");
    run(
        &mut db,
        o,
        "CREATE TABLE log(v); CREATE TRIGGER tr AFTER INSERT ON t BEGIN \
         INSERT INTO log VALUES(new.a); END; INSERT INTO t VALUES(7,'q')",
    );
    run(&mut db, o, "DELETE FROM t");
    run(&mut db, o, "BEGIN; INSERT INTO t VALUES(8,'r'); ROLLBACK");
    run(&mut db, o, "BEGIN; SELECT 1; COMMIT");
    run(
        &mut db,
        o,
        "INSERT INTO t VALUES(8,'a'); INSERT INTO t VALUES(9,'a')",
    );
    veto.store(true, Ordering::SeqCst);
    run(&mut db, o, "INSERT INTO t VALUES(20,'v')");
    veto.store(false, Ordering::SeqCst);
    run(&mut db, o, "SELECT count(*) FROM t WHERE a=20");
    push(o, format!("commits {}", n_commit.load(Ordering::SeqCst)));
    assert!(db.update_hook(None).is_some());
    assert!(db.commit_hook(None).is_some());
    assert!(db.rollback_hook(None).is_some());

    let n_prog = Arc::new(AtomicI32::new(0));
    let stop_at = Arc::new(AtomicI32::new(0));
    let (n, s) = (n_prog.clone(), stop_at.clone());
    db.progress_handler(
        10,
        Some(Box::new(move |_: &mut Connection| {
            let k = n.fetch_add(1, Ordering::SeqCst) + 1;
            let s = s.load(Ordering::SeqCst);
            s != 0 && k >= s
        })),
    );
    let q = "WITH RECURSIVE c(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM c WHERE i<100) \
             SELECT sum(i) FROM c";
    run(&mut db, o, q);
    push(o, format!("prog {}", n_prog.swap(0, Ordering::SeqCst)));
    stop_at.store(5, Ordering::SeqCst);
    run(&mut db, o, q);
    push(o, format!("prog {}", n_prog.swap(0, Ordering::SeqCst)));
    db.progress_handler(0, None);
    stop_at.store(0, Ordering::SeqCst);
    run(&mut db, o, "SELECT 1");
    push(o, format!("prog {}", n_prog.load(Ordering::SeqCst)));
    db.close();

    let path = std::env::temp_dir().join(format!("hooks-busy-{}.db", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let p = path.to_str().unwrap();
    let mut d1 = Connection::open_default(p).unwrap();
    let mut d2 = Connection::open_default(p).unwrap();
    run(
        &mut d1,
        o,
        "CREATE TABLE t(x); BEGIN IMMEDIATE; INSERT INTO t VALUES(1)",
    );
    let o2 = out.clone();
    d2.busy_handler(Some(Box::new(move |n| {
        push(&o2, format!("B {n}"));
        n < 3
    })));
    run(&mut d2, o, "INSERT INTO t VALUES(2)");
    run(&mut d2, o, "SELECT count(*) FROM t");
    d2.set_busy_timeout(30);
    let t0 = std::time::Instant::now();
    run(&mut d2, o, "INSERT INTO t VALUES(2)");
    assert!(t0.elapsed() >= std::time::Duration::from_millis(25));
    run(&mut d2, o, "PRAGMA busy_timeout");
    run(&mut d1, o, "COMMIT");
    run(
        &mut d2,
        o,
        "INSERT INTO t VALUES(2); SELECT count(*) FROM t",
    );
    d1.close();
    d2.close();
    let _ = std::fs::remove_file(&path);

    // The WAL hook and checkpoints.
    let path = std::env::temp_dir().join(format!("hooks-wal-{}.db", std::process::id()));
    let p = path.to_str().unwrap().to_string();
    for sfx in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{p}{sfx}"));
    }
    let mut db = Connection::open_default(&p).unwrap();
    run(
        &mut db,
        o,
        "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint",
    );
    run(&mut db, o, "CREATE TABLE t(x); INSERT INTO t VALUES(1)");
    let (rc, a, b) = db.wal_checkpoint_v2(None, sqlite3::hooks::CHECKPOINT_PASSIVE);
    push(o, format!("ck {} {a} {b}", rc.0));
    run(&mut db, o, "PRAGMA wal_autocheckpoint=3");
    for v in 2..=4 {
        run(&mut db, o, &format!("INSERT INTO t VALUES({v})"));
    }
    run(&mut db, o, "PRAGMA wal_checkpoint");
    let wal_ret = Arc::new(AtomicI32::new(0));
    let (o2, w) = (out.clone(), wal_ret.clone());
    db.wal_hook(Some(Box::new(move |_db, d: &str, n| {
        push(&o2, format!("W {d} {n}"));
        sqlite3::error::ErrorCode(w.load(Ordering::SeqCst))
    })));
    run(&mut db, o, "PRAGMA wal_autocheckpoint");
    run(
        &mut db,
        o,
        "INSERT INTO t VALUES(5); BEGIN; INSERT INTO t VALUES(6); \
         INSERT INTO t VALUES(7); COMMIT",
    );
    wal_ret.store(10, Ordering::SeqCst);
    run(&mut db, o, "INSERT INTO t VALUES(8)");
    wal_ret.store(0, Ordering::SeqCst);
    run(&mut db, o, "SELECT count(*) FROM t");
    let (rc, a, b) = db.wal_checkpoint_v2(Some("nosuch"), sqlite3::hooks::CHECKPOINT_PASSIVE);
    push(
        o,
        format!(
            "ck {} {a} {b} {}",
            rc.0,
            String::from_utf8_lossy(&db.errmsg())
        ),
    );
    let (rc, a, b) = db.wal_checkpoint_v2(Some("main"), sqlite3::hooks::CHECKPOINT_TRUNCATE);
    push(o, format!("ck {} {a} {b}", rc.0));
    push(
        o,
        format!("ck {}", db.wal_checkpoint_v2(Some("main"), 7).0 .0),
    );
    db.wal_autocheckpoint(0);
    run(&mut db, o, "PRAGMA wal_autocheckpoint");
    run(&mut db, o, "INSERT INTO t VALUES(9)");
    db.close();
    for sfx in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{p}{sfx}"));
    }

    let got = out.lock().unwrap().join("\n") + "\n";
    let want = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/data/api_hooks.expected"
    ))
    .unwrap();
    assert_eq!(got, want);
}
