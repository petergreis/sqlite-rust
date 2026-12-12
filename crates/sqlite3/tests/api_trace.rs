//! Statement tracing (`sqlite3_trace_v2`, `sqlite3_trace`,
//! `sqlite3_expanded_sql`).  The same calls as `tools/golden/api_trace.c`
//! make the same output (`tests/data/api_trace.expected`, from the C
//! library).

use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, Mutex};

use sqlite3::connection::Connection;
use sqlite3::vdbe::trace::{TraceEvent, TRACE_CLOSE, TRACE_PROFILE, TRACE_ROW, TRACE_STMT};

type Out = Arc<Mutex<Vec<String>>>;

fn push(out: &Out, s: String) {
    out.lock().unwrap().push(s);
}

fn lossy(z: Option<&[u8]>) -> String {
    z.map_or("(null)".into(), |z| String::from_utf8_lossy(z).into_owned())
}

fn run(db: &mut Connection, out: &Out, sql: &str) {
    let o = out.clone();
    let r = db.exec(
        sql.as_bytes(),
        Some(&mut |row: &[Option<Vec<u8>>], _n: &[Vec<u8>]| {
            push(
                &o,
                row.iter()
                    .map(|c| c.as_ref().map_or("NULL".to_string(), |v| lossy(Some(v))))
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

fn tracer(out: &Out, n_prof: &Arc<AtomicI32>) -> Box<sqlite3::vdbe::trace::TraceFn> {
    let (o, n) = (out.clone(), n_prof.clone());
    Box::new(move |ev| match ev {
        TraceEvent::Stmt(st, z) => {
            let e = st.expanded_sql();
            push(
                &o,
                format!("STMT [{}] [{}]", lossy(Some(z)), lossy(e.as_deref())),
            );
        }
        TraceEvent::Row(st) => push(&o, format!("ROW [{}]", lossy(st.sql()))),
        TraceEvent::Profile(_, ns) => {
            if ns >= 0 {
                n.fetch_add(1, Ordering::SeqCst);
            }
        }
        TraceEvent::Close => push(&o, "CLOSE".into()),
    })
}

#[test]
fn trace_as_c() {
    let out: Out = Arc::new(Mutex::new(Vec::new()));
    let o = &out;
    let n_prof = Arc::new(AtomicI32::new(0));
    let mut db = Connection::open_default(":memory:").unwrap();
    db.trace_v2(
        TRACE_STMT | TRACE_ROW | TRACE_PROFILE | TRACE_CLOSE,
        Some(tracer(&out, &n_prof)),
    );
    run(
        &mut db,
        o,
        "CREATE TABLE t(a,b); CREATE TABLE log(x); CREATE TRIGGER tr AFTER INSERT ON t \
         BEGIN INSERT INTO log VALUES(new.a); END;",
    );
    run(
        &mut db,
        o,
        "INSERT INTO t VALUES(1,2); SELECT * FROM t; SELECT * FROM log",
    );
    run(&mut db, o, "VACUUM");
    run(
        &mut db,
        o,
        "CREATE INDEX ta ON t(a); ANALYZE; PRAGMA optimize",
    );
    let (st, _) = db
        .prepare_v2(b"SELECT ?, ?5, :nm, $x, @y, ?, 'a?b' -- ?\n , ?")
        .unwrap();
    let mut st = st.unwrap();
    st.bind_int(&mut db, 1, 42);
    st.bind_double(&mut db, 5, 1.5);
    st.bind_text(&mut db, 6, b"it's");
    st.bind_blob(&mut db, 7, b"\x01\xab");
    st.bind_zeroblob(&mut db, 8, 3);
    st.bind_double(&mut db, 9, 1e100);
    push(
        o,
        format!("EXP [{}]", lossy(st.expanded_sql(&db).as_deref())),
    );
    let _ = st.step(&mut db);
    st.finalize(&mut db);
    let (st, _) = db.prepare_v2(b"SELECT a FROM t").unwrap();
    let mut st = st.unwrap();
    run(&mut db, o, "ALTER TABLE t ADD COLUMN c");
    let _ = st.step(&mut db);
    st.finalize(&mut db);
    push(
        o,
        format!("prof>0 {}", i32::from(n_prof.load(Ordering::SeqCst) > 0)),
    );
    let o2 = out.clone();
    db.trace(Some(Box::new(move |z: &[u8]| {
        push(&o2, format!("LEGACY [{}]", lossy(Some(z))));
    })));
    let (st, _) = db.prepare_v2(b"SELECT ?1 + ?").unwrap();
    let mut st = st.unwrap();
    st.bind_int(&mut db, 1, 7);
    let _ = st.step(&mut db);
    st.finalize(&mut db);
    run(&mut db, o, "INSERT INTO t VALUES(3,4,5)");
    db.trace(None);
    db.trace_v2(TRACE_CLOSE, Some(tracer(&out, &n_prof)));
    db.close();

    let got = out.lock().unwrap().join("\n") + "\n";
    let want = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/data/api_trace.expected"
    ))
    .unwrap();
    assert_eq!(got, want);
}
