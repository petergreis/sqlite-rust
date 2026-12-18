//! `sqlite3_serialize`, `sqlite3_deserialize` and the memdb VFS.  The same
//! calls as `tools/golden/api_serialize.c` make the same output
//! (`tests/data/api_serialize.expected`, from the C library).

use std::sync::{Arc, Mutex};

use sqlite3::connection::Connection;
use sqlite3::os::OpenFlags;
use sqlite3::os::memdb::{
    DESERIALIZE_FREEONCLOSE as FREE, DESERIALIZE_READONLY as RO, DESERIALIZE_RESIZEABLE as RS,
    SERIALIZE_NOCOPY,
};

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

fn sum(p: &[u8]) -> u32 {
    p.iter()
        .fold(0u32, |h, &b| h.wrapping_mul(31).wrapping_add(u32::from(b)))
}

fn dup(p: &[u8], cap: usize) -> Vec<u8> {
    let mut q = p.to_vec();
    q.resize(cap, 0);
    q
}

fn ptr(p: &Option<Vec<u8>>) -> &'static str {
    if p.is_some() { "ptr" } else { "NULL" }
}

#[test]
fn serialize_as_c() {
    let dir = std::env::temp_dir().join(format!("api-ser-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::env::set_current_dir(&dir).unwrap();
    let out: Out = Arc::new(Mutex::new(Vec::new()));
    let o = &out;
    let mut a = Connection::open_default("f.db").unwrap();
    run(
        &mut a,
        o,
        "PRAGMA page_size=1024; CREATE TABLE t(x,y); WITH RECURSIVE c(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM c WHERE i<50) INSERT INTO t SELECT i, printf('%0100d',i) FROM c",
    );
    let (p, n) = a.serialize(Some("main"), 0);
    let p = p.unwrap();
    push(o, format!("ser main {n} {}", sum(&p)));
    let (q, m) = a.serialize(None, SERIALIZE_NOCOPY);
    push(o, format!("nocopy file {m} {}", ptr(&q)));
    let (q, m) = a.serialize(Some("nosuch"), 0);
    push(o, format!("nosuch {m} {}", ptr(&q)));
    let n = n as usize;
    let mut b = Connection::open_default(":memory:").unwrap();
    push(
        o,
        format!(
            "deser {}",
            b.deserialize(Some("main"), dup(&p, n), n as i64, FREE).0
        ),
    );
    let f = b.db_filename(Some("main")).unwrap();
    push(o, format!("filename [{}]", String::from_utf8_lossy(&f)));
    run(
        &mut b,
        o,
        "SELECT count(*), sum(x), length(group_concat(y)) FROM t; PRAGMA page_size; PRAGMA integrity_check",
    );
    run(&mut b, o, "INSERT INTO t VALUES(51, randomblob(5000))");
    run(
        &mut b,
        o,
        "UPDATE t SET y='z' WHERE x=1; SELECT y FROM t WHERE x=1",
    );
    push(
        o,
        format!(
            "deser {}",
            b.deserialize(Some("main"), dup(&p, n + 100_000), n as i64, FREE | RS)
                .0
        ),
    );
    run(
        &mut b,
        o,
        "INSERT INTO t VALUES(51, zeroblob(5000)); SELECT count(*) FROM t",
    );
    let (q, m) = b.serialize(None, 0);
    push(o, format!("ser memdb {m} {}", q.as_deref().map_or(0, sum)));
    let (q, m) = b.serialize(None, SERIALIZE_NOCOPY);
    push(o, format!("nocopy memdb {m} {}", ptr(&q)));
    push(
        o,
        format!(
            "deser {}",
            b.deserialize(Some("main"), dup(&p, n), n as i64, FREE | RO)
                .0
        ),
    );
    run(&mut b, o, "SELECT count(*) FROM t");
    run(&mut b, o, "DELETE FROM t");
    push(
        o,
        format!(
            "deser temp {}",
            b.deserialize(Some("temp"), dup(&p, n), n as i64, FREE).0
        ),
    );
    push(
        o,
        format!(
            "deser nosuch {}",
            b.deserialize(Some("nosuch"), dup(&p, n), n as i64, FREE).0
        ),
    );
    run(&mut b, o, "ATTACH ':memory:' AS aux");
    push(
        o,
        format!(
            "deser aux {}",
            b.deserialize(Some("aux"), dup(&p, n), n as i64, FREE).0
        ),
    );
    run(
        &mut b,
        o,
        "SELECT count(*) FROM aux.t; SELECT count(*) FROM main.t",
    );
    run(&mut b, o, "BEGIN; SELECT count(*) FROM aux.t");
    push(
        o,
        format!(
            "deser busy {}",
            b.deserialize(Some("aux"), dup(&p, n), n as i64, FREE).0
        ),
    );
    run(&mut b, o, "COMMIT");
    b.close();
    let mut b = Connection::open_default(":memory:").unwrap();
    let (q, m) = b.serialize(None, 0);
    push(o, format!("empty {m} {}", ptr(&q)));
    b.close();
    let fl = OpenFlags::READWRITE | OpenFlags::CREATE | OpenFlags::URI;
    let mut b = Connection::open("file:/shared?vfs=memdb", fl).unwrap();
    let mut c = Connection::open("file:/shared?vfs=memdb", fl).unwrap();
    run(
        &mut b,
        o,
        "CREATE TABLE s(v); INSERT INTO s VALUES('hello')",
    );
    run(&mut c, o, "SELECT * FROM s");
    run(&mut b, o, "BEGIN; INSERT INTO s VALUES(2)");
    run(&mut c, o, "INSERT INTO s VALUES(3)");
    run(&mut b, o, "COMMIT");
    run(&mut c, o, "PRAGMA journal_mode=WAL");
    let (q, m) = c.serialize(None, SERIALIZE_NOCOPY);
    push(o, format!("nocopy shared {m} {}", ptr(&q)));
    b.close();
    c.close();
    let mut b = Connection::open("file:/shared?vfs=memdb", fl).unwrap();
    run(&mut b, o, "SELECT count(*) FROM sqlite_schema");
    b.close();
    a.close();
    std::env::set_current_dir(std::env::temp_dir()).unwrap();
    let _ = std::fs::remove_dir_all(&dir);

    let got = out.lock().unwrap().join("\n") + "\n";
    let want = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/data/api_serialize.expected"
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
