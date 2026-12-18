//! The online backup API (`backup.c`).  The same calls as
//! `tools/golden/api_backup.c` make the same output
//! (`tests/data/api_backup.expected`, from the C library).

use std::sync::{Arc, Mutex};

use sqlite3::backup::Backup;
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

fn st(o: &Out, b: &mut Backup, d: &mut Connection, s: &mut Connection, n: i32) {
    let rc = b.step(d, s, n);
    push(
        o,
        format!(
            "step {n} -> {} rem={} pc={}",
            rc.0,
            b.remaining(),
            b.pagecount()
        ),
    );
}

fn msg(db: &Connection) -> String {
    String::from_utf8_lossy(&db.errmsg()).into_owned()
}

fn open(name: &str) -> Connection {
    Connection::open_default(name).unwrap()
}

#[test]
fn backup_as_c() {
    let dir = std::env::temp_dir().join(format!("api-backup-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::env::set_current_dir(&dir).unwrap();
    let out: Out = Arc::new(Mutex::new(Vec::new()));
    let o = &out;
    let (mut s, mut d, mut ot) = (open("src.db"), open("dst.db"), open("src.db"));
    run(
        &mut s,
        o,
        "PRAGMA page_size=1024; CREATE TABLE t(x); WITH RECURSIVE c(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM c WHERE i<200) INSERT INTO t SELECT randomblob(300) FROM c; CREATE INDEX tx ON t(x)",
    );
    run(
        &mut d,
        o,
        "CREATE TABLE junk(y); INSERT INTO junk VALUES(1)",
    );
    let mut b = Backup::init(&mut d, "main", &mut s, "main").unwrap();
    push(o, "init ok".into());
    st(o, &mut b, &mut d, &mut s, 5);
    st(o, &mut b, &mut d, &mut s, 5);
    run(&mut s, o, "UPDATE t SET x=zeroblob(10) WHERE rowid<=3");
    st(o, &mut b, &mut d, &mut s, 10);
    st(o, &mut b, &mut d, &mut s, -1);
    // (C evaluates printf's arguments last to first: the message is the
    // one before sqlite3_backup_finish.)
    let m0 = msg(&d);
    let rc = b.finish(&mut d, &mut s);
    push(o, format!("finish {} {m0}", rc.0));
    run(
        &mut d,
        o,
        "SELECT count(*), sum(length(x)) FROM t; PRAGMA integrity_check; PRAGMA page_size",
    );
    let mut b = Backup::init(&mut d, "main", &mut s, "main").unwrap();
    st(o, &mut b, &mut d, &mut s, 10);
    run(&mut ot, o, "DELETE FROM t WHERE rowid>150");
    st(o, &mut b, &mut d, &mut s, 10);
    st(o, &mut b, &mut d, &mut s, -1);
    push(o, format!("finish {}", b.finish(&mut d, &mut s).0));
    run(&mut d, o, "SELECT count(*) FROM t; PRAGMA integrity_check");
    for (dn, sn) in [("nosuch", "main"), ("main", "nosuch")] {
        let b = Backup::init(&mut d, dn, &mut s, sn);
        assert!(b.is_none());
        push(o, format!("init NULL {}", msg(&d)));
    }
    run(&mut d, o, "BEGIN; SELECT count(*) FROM t");
    assert!(Backup::init(&mut d, "main", &mut s, "main").is_none());
    push(o, format!("init NULL {}", msg(&d)));
    run(&mut d, o, "COMMIT");
    let mut b = Backup::init(&mut d, "main", &mut s, "main").unwrap();
    run(&mut s, o, "BEGIN; INSERT INTO t VALUES(1)");
    st(o, &mut b, &mut d, &mut s, 5);
    run(&mut s, o, "COMMIT");
    st(o, &mut b, &mut d, &mut s, -1);
    push(o, format!("finish {}", b.finish(&mut d, &mut s).0));
    let mut w = open("wal.db");
    run(
        &mut w,
        o,
        "PRAGMA page_size=4096; PRAGMA journal_mode=WAL; CREATE TABLE q(z)",
    );
    let mut b = Backup::init(&mut w, "main", &mut s, "main").unwrap();
    st(o, &mut b, &mut w, &mut s, -1);
    let m0 = msg(&w);
    let rc = b.finish(&mut w, &mut s);
    push(o, format!("finish {} {m0}", rc.0));
    let mut m = open(":memory:");
    let mut b = Backup::init(&mut m, "main", &mut s, "main").unwrap();
    st(o, &mut b, &mut m, &mut s, -1);
    push(o, format!("finish {}", b.finish(&mut m, &mut s).0));
    run(&mut m, o, "SELECT count(*) FROM t; PRAGMA page_size");
    run(
        &mut s,
        o,
        "CREATE TEMP TABLE tt(a); INSERT INTO tt VALUES(42)",
    );
    let mut b = Backup::init(&mut m, "main", &mut s, "temp").unwrap();
    st(o, &mut b, &mut m, &mut s, -1);
    push(o, format!("finish {}", b.finish(&mut m, &mut s).0));
    run(&mut m, o, "SELECT * FROM tt");
    let mut l = open("big.db");
    run(
        &mut l,
        o,
        "PRAGMA page_size=8192; CREATE TABLE z(a); INSERT INTO z VALUES(randomblob(9000))",
    );
    let mut b = Backup::init(&mut l, "main", &mut s, "main").unwrap();
    st(o, &mut b, &mut l, &mut s, -1);
    push(o, format!("finish {}", b.finish(&mut l, &mut s).0));
    run(
        &mut l,
        o,
        "SELECT count(*) FROM t; PRAGMA integrity_check; PRAGMA page_size",
    );
    run(
        &mut d,
        o,
        "ATTACH 'att.db' AS a; CREATE TABLE a.k(v); INSERT INTO a.k VALUES(1)",
    );
    let mut b = Backup::init(&mut m, "main", &mut d, "a").unwrap();
    st(o, &mut b, &mut m, &mut d, 1);
    run(&mut d, o, "DETACH a");
    push(o, format!("finish {}", b.finish(&mut m, &mut d).0));
    run(&mut d, o, "DETACH a");
    for c in [s, d, ot, w, m, l] {
        c.close();
    }
    std::env::set_current_dir(std::env::temp_dir()).unwrap();
    let _ = std::fs::remove_dir_all(&dir);

    let got = out.lock().unwrap().join("\n") + "\n";
    let want = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/data/api_backup.expected"
    ))
    .unwrap();
    if got != want {
        let g: Vec<&str> = got.lines().collect();
        let w: Vec<&str> = want.lines().collect();
        let i = g
            .iter()
            .zip(&w)
            .position(|(a, b)| a != b)
            .unwrap_or(g.len().min(w.len()));
        panic!(
            "first difference at line {}:\n got: {:?}\nwant: {:?}",
            i + 1,
            g.get(i),
            w.get(i)
        );
    }
}
