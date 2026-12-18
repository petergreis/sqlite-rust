//! The connection API of `main.c`: URI file names (`sqlite3_open_v2`,
//! ATTACH), `sqlite3_db_config`, `sqlite3_limit`,
//! `sqlite3_table_column_metadata` and the small getters.  The same calls
//! as `tools/golden/api_conn.c` make the same output
//! (`tests/data/api_conn.expected`, from the C library).

use std::sync::{Arc, Mutex};

use sqlite3::connection::Connection;
use sqlite3::dbconfig::op;
use sqlite3::os::OpenFlags;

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

fn op_line(out: &Out, label: &str, uri: &str, flags: u32) {
    let mut s = format!("open {label} {flags:x} -> ");
    match Connection::open_v2(uri, OpenFlags(flags), None) {
        Err((rc, m)) => s += &format!("{} {m}", rc.0),
        Ok(db) => {
            let f = db.db_filename(Some("main")).unwrap_or_default();
            let f = String::from_utf8_lossy(&f).into_owned();
            let base = f.rsplit(['/', '\\']).next().unwrap_or("").to_string();
            let p = db
                .db_uri_parameter(Some("main"), "p")
                .map_or("-".to_string(), |v| {
                    String::from_utf8_lossy(&v).into_owned()
                });
            s += &format!(
                "0 not an error file=[{base}] ro={} p={p}",
                db.db_readonly(Some("main"))
            );
            db.close();
        }
    }
    push(out, s);
}

#[test]
fn connection_api_as_c() {
    let dir = std::env::temp_dir().join(format!("api-conn-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::env::set_current_dir(&dir).unwrap();
    let out: Out = Arc::new(Mutex::new(Vec::new()));
    let o = &out;
    for (uri, flags) in [
        ("plain.db", 6),
        ("file:u1.db?p=1&mode=rwc", 0x46),
        ("file:u1.db", 6),
        ("file:u1.db?mode=ro", 0x42),
        ("file:u1.db?mode=rwc", 0x41),
        ("file:u1.db?mode=xyz", 0x46),
        ("file:u1.db?cache=weird", 0x46),
        ("file://otherhost/u1.db", 0x46),
    ] {
        op_line(o, uri, uri, flags);
    }
    // (A URI path is absolute, with '/' separators: "/C:/..." on Windows.)
    let mut d = dir.display().to_string().replace('\\', "/");
    if !d.starts_with('/') {
        d.insert(0, '/');
    }
    let real = format!("file://localhost{d}/u2.db?p=%41%42");
    op_line(o, "file://localhost/tmp/ap/u2.db?p=%41%42", &real, 0x46);
    for (uri, flags) in [
        ("file:u%31.db?p&q=2", 0x46),
        ("file:u1.db?vfs=nosuch", 0x46),
        ("file:mem1?mode=memory", 0x46),
        ("file:u1.db#frag?p=9", 0x46),
        ("file:u1.db?=x&p=7", 0x46),
    ] {
        op_line(o, uri, uri, flags);
    }

    let mut db = Connection::open_default(":memory:").unwrap();
    let v = db.db_config(op::ENABLE_FKEY, -1).unwrap();
    push(o, format!("fkey 0 {v}"));
    let v = db.db_config(op::ENABLE_FKEY, 1).unwrap();
    push(o, format!("fkey on {v}"));
    run(&mut db, o, "PRAGMA foreign_keys");
    let v = db.db_config(op::ENABLE_TRIGGER, 0).unwrap();
    push(o, format!("trigger {v}"));
    run(
        &mut db,
        o,
        "CREATE TABLE t(a INTEGER PRIMARY KEY AUTOINCREMENT, b TEXT NOT NULL COLLATE nocase, c); CREATE TABLE l(x); CREATE TRIGGER tr AFTER INSERT ON t BEGIN INSERT INTO l VALUES(1); END; INSERT INTO t(b) VALUES('x'); SELECT count(*) FROM l",
    );
    db.db_config(op::ENABLE_TRIGGER, 1).unwrap();
    db.db_config(op::ENABLE_VIEW, 0).unwrap();
    run(&mut db, o, "CREATE VIEW vv AS SELECT 1; SELECT * FROM vv");
    db.db_config(op::ENABLE_VIEW, 1).unwrap();
    db.db_config(op::DQS_DML, 0).unwrap();
    run(&mut db, o, "SELECT \"nosuchcol\"");
    db.db_config(op::DQS_DML, 1).unwrap();
    run(&mut db, o, "SELECT \"nosuchcol\"");
    db.db_config(op::DEFENSIVE, 1).unwrap();
    run(
        &mut db,
        o,
        "PRAGMA writable_schema=ON; UPDATE sqlite_schema SET sql=sql",
    );
    db.db_config(op::DEFENSIVE, 0).unwrap();
    db.db_config(op::ENABLE_COMMENTS, 0).unwrap();
    run(&mut db, o, "SELECT 1 -- c");
    db.db_config(op::ENABLE_COMMENTS, 1).unwrap();
    push(o, format!("bad {}", db.db_config(999, 1).unwrap_err().0));
    let d = db.db_config(op::FP_DIGITS, 6).unwrap();
    push(o, format!("fp {d}"));
    run(&mut db, o, "SELECT 1.0/3, CAST(2.0/3 AS TEXT)");
    let d = db.db_config(op::FP_DIGITS, 99).unwrap();
    push(o, format!("fp {d}"));
    db.db_config(op::FP_DIGITS, 17).unwrap();
    run(&mut db, o, "SELECT 1.0/3");
    db.set_main_db_name("xyz");
    run(&mut db, o, "PRAGMA database_list");
    run(&mut db, o, "SELECT count(*) FROM xyz.t");
    let l = [
        db.limit_api(0, 10),
        db.limit_api(0, -1),
        db.limit_api(2, 5),
        db.limit_api(99, 1),
        db.limit_api(7, 500),
    ];
    push(
        o,
        format!("limit {} {} {} {} {}", l[0], l[1], l[2], l[3], l[4]),
    );
    run(&mut db, o, "SELECT length(randomblob(40))");
    run(&mut db, o, "CREATE TABLE w(a,b,c,d,e,f)");
    run(&mut db, o, "PRAGMA main.user_version");
    db.limit_api(0, 1_000_000_000);
    db.limit_api(2, 2000);
    let s = |z: &Option<Vec<u8>>| {
        z.as_ref().map_or("NULL".to_string(), |v| {
            String::from_utf8_lossy(v).into_owned()
        })
    };
    for c in [
        Some("a"),
        Some("b"),
        Some("c"),
        Some("rowid"),
        Some("zz"),
        None,
    ] {
        let line = match db.table_column_metadata(None, "t", c) {
            Ok(m) => format!(
                "meta {} 0 {} {} {} {} {} ",
                c.unwrap_or("NULL"),
                s(&m.data_type),
                String::from_utf8_lossy(&m.coll_seq),
                i32::from(m.not_null),
                i32::from(m.primary_key),
                i32::from(m.autoinc)
            ),
            Err(rc) => format!(
                "meta {} {} NULL NULL 0 0 0 {}",
                c.unwrap_or("NULL"),
                rc.0,
                String::from_utf8_lossy(&db.errmsg())
            ),
        };
        push(o, line);
    }
    let rc = db
        .table_column_metadata(Some("temp"), "t", Some("a"))
        .unwrap_err();
    push(
        o,
        format!(
            "meta temp {} {}",
            rc.0,
            String::from_utf8_lossy(&db.errmsg())
        ),
    );
    let m = db.table_column_metadata(None, "l", Some("rowid")).unwrap();
    push(
        o,
        format!(
            "meta l.rowid 0 {} {} {}",
            s(&m.data_type),
            String::from_utf8_lossy(&m.coll_seq),
            i32::from(m.primary_key)
        ),
    );
    run(&mut db, o, "INSERT INTO t(b) VALUES('p'),('q')");
    push(
        o,
        format!(
            "changes {} {} {} ac={}",
            db.changes(),
            db.total_changes(),
            db.last_insert_rowid(),
            i32::from(db.get_autocommit())
        ),
    );
    db.set_last_insert_rowid(77);
    run(&mut db, o, "SELECT last_insert_rowid()");
    run(&mut db, o, "BEGIN");
    push(
        o,
        format!(
            "ac={} txn={} {}",
            i32::from(db.get_autocommit()),
            db.txn_state(None),
            db.txn_state(Some("temp"))
        ),
    );
    run(&mut db, o, "INSERT INTO l VALUES(5)");
    let t = [
        db.txn_state(None),
        db.txn_state(Some("xyz")),
        db.txn_state(Some("nosuch")),
    ];
    let fl = db.db_cacheflush();
    push(o, format!("txn={} {} {} flush={}", t[0], t[1], t[2], fl.0));
    run(&mut db, o, "COMMIT");
    push(
        o,
        format!(
            "name {} {} {} ro={} {}",
            db.db_name(0).unwrap(),
            db.db_name(1).unwrap(),
            db.db_name(2).map_or("NULL", |_| "?"),
            db.db_readonly(Some("temp")),
            db.db_readonly(Some("nosuch"))
        ),
    );
    db.close();
    let mut db = Connection::open_v2("file:u1.db?mode=rwc", OpenFlags(0x46), None).unwrap();
    run(&mut db, o, "ATTACH 'file:u3.db?mode=ro' AS a3");
    run(&mut db, o, "ATTACH 'file:u1.db?mode=ro' AS a1");
    run(&mut db, o, "CREATE TABLE a1.z(y)");
    run(&mut db, o, "ATTACH 'file:x?mode=bad' AS a4");
    run(&mut db, o, "ATTACH 'file:u1.db?vfs=nosuch' AS a5");
    db.close();
    std::env::set_current_dir(std::env::temp_dir()).unwrap();
    let _ = std::fs::remove_dir_all(&dir);

    let got = out.lock().unwrap().join("\n") + "\n";
    let want = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/data/api_conn.expected"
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
