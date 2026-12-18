//! A tour of the main calls: open, run SQL, prepared statements with
//! parameters, reading rows, SQL functions and collations, incremental
//! blobs and errors.  Run it with
//!
//! ```sh
//! cargo run -p sqlite3 --example quickstart
//! ```
//!
//! GETTING_STARTED.md at the top of the repository walks through it.

use std::sync::Arc;

use sqlite3::connection::Connection;
use sqlite3::error::ErrorCode;
use sqlite3::os::OpenFlags;
use sqlite3::sql::callback::DETERMINISTIC;
use sqlite3::vdbe::Step;
use sqlite3::vdbe::func::{AggregateFunction, FuncContext, FuncImpl};
use sqlite3::vdbe::mem::{Mem, datatype};

/// `SQLITE_UTF8`, for functions and collations.
const UTF8: u32 = 1;

/// The state of `sumsq()` between rows.
#[derive(Debug, Clone, Default)]
struct SumSq(f64);

/// An aggregate function: the sum of the squares of its argument.
struct SumSquares;

impl AggregateFunction for SumSquares {
    fn step(&self, ctx: &mut FuncContext<'_>, args: &mut [Mem]) {
        let x = args[0].real_value();
        ctx.aggregate_context::<SumSq>().0 += x * x;
    }
    fn finalize(&self, ctx: &mut FuncContext<'_>) {
        let v = ctx.aggregate_context::<SumSq>().0;
        ctx.result_double(v);
    }
}

fn main() {
    // 1. Open a database: a file, ":memory:", or "" for a temporary one.
    let path = std::env::temp_dir().join("quickstart.db");
    let _ = std::fs::remove_file(&path);
    let mut db = Connection::open(
        path.to_str().expect("a UTF-8 path"),
        OpenFlags::READWRITE | OpenFlags::CREATE,
    )
    .unwrap_or_else(|(rc, msg)| panic!("open failed: {rc:?} {msg}"));

    // 2. Statements without results: sqlite3_exec.
    db.exec(
        b"CREATE TABLE fruit(id INTEGER PRIMARY KEY, name TEXT, price REAL, photo BLOB);",
        None,
    )
    .expect("create table");

    // 3. A prepared statement with parameters, run several times inside
    //    one transaction.
    db.exec(b"BEGIN", None).expect("begin");
    let (st, _tail) = db
        .prepare_v2(b"INSERT INTO fruit(name, price, photo) VALUES(?1, ?2, zeroblob(8))")
        .expect("prepare");
    let mut st = st.expect("a statement");
    for (name, price) in [("apple", 0.5), ("Banana", 0.25), ("cherry", 3.0)] {
        st.bind_text(&mut db, 1, name.as_bytes());
        st.bind_double(&mut db, 2, price);
        match st.step(&mut db) {
            Ok(Step::Done) => {}
            other => panic!(
                "insert: {other:?} {}",
                String::from_utf8_lossy(&db.errmsg())
            ),
        }
        st.reset(&mut db);
    }
    st.finalize(&mut db);
    db.exec(b"COMMIT", None).expect("commit");
    println!("last rowid: {}", db.last_insert_rowid());

    // 4. Reading rows: step until Done, reading the columns of each row.
    let (st, _) = db
        .prepare_v2(b"SELECT id, name, price FROM fruit WHERE price < ?1 ORDER BY price")
        .expect("prepare");
    let mut st = st.expect("a statement");
    st.bind_double(&mut db, 1, 1.0);
    while let Ok(Step::Row) = st.step(&mut db) {
        let id = st.column_int64(&mut db, 0);
        let name = st.column_text(&mut db, 1).unwrap_or_default();
        let price = st.column_double(&mut db, 2);
        println!("{id} {} {price}", String::from_utf8_lossy(&name));
    }
    st.finalize(&mut db);

    // 5. sqlite3_exec with a callback: every value as text (None is NULL).
    let mut cb = |values: &[Option<Vec<u8>>], names: &[Vec<u8>]| {
        for (n, v) in names.iter().zip(values) {
            let v = v.as_deref().map_or("NULL".into(), String::from_utf8_lossy);
            print!("{}={} ", String::from_utf8_lossy(n), v);
        }
        println!();
        true // false stops the statement (SQLITE_ABORT)
    };
    db.exec(
        b"SELECT count(*) AS n, max(price) AS top FROM fruit",
        Some(&mut cb),
    )
    .expect("exec");

    // 6. Application-defined SQL functions and collations.
    db.create_function(
        "half",
        1,
        UTF8 | DETERMINISTIC,
        FuncImpl::Scalar(Arc::new(|ctx: &mut FuncContext<'_>, args: &mut [Mem]| {
            if args[0].value_type() == datatype::NULL {
                ctx.result_null();
            } else {
                ctx.result_double(args[0].real_value() / 2.0);
            }
        })),
        false,
    )
    .expect("create_function");
    db.create_function(
        "sumsq",
        1,
        UTF8,
        FuncImpl::Aggregate(Arc::new(SumSquares)),
        false,
    )
    .expect("create aggregate");
    db.create_collation(
        "nocase_rev",
        UTF8,
        Some(Box::new(|a: &[u8], b: &[u8]| {
            // Case-insensitive, in reverse order.
            match b.to_ascii_lowercase().cmp(&a.to_ascii_lowercase()) {
                std::cmp::Ordering::Less => -1,
                std::cmp::Ordering::Equal => 0,
                std::cmp::Ordering::Greater => 1,
            }
        })),
    )
    .expect("create_collation");
    db.exec(
        b"SELECT half(price), name FROM fruit ORDER BY name COLLATE nocase_rev;
          SELECT sumsq(price) FROM fruit;",
        Some(&mut cb),
    )
    .expect("functions");

    // 7. Incremental I/O on a blob (sqlite3_blob_open/write/read/close).
    let mut blob = db
        .blob_open(Some("main"), "fruit", "photo", 1, true)
        .expect("blob_open");
    let rc = blob.write(&mut db, b"\x89PNG", 0);
    assert_eq!(rc, ErrorCode::OK);
    let mut buf = [0u8; 8];
    blob.read(&mut db, &mut buf, 0);
    println!("blob of {} bytes: {:02x?}", blob.bytes(), buf);
    blob.close(&mut db);

    // 8. Errors: the result code, and the message of the connection.
    match db.exec(b"SELECT * FROM no_such_table", None) {
        Ok(()) => unreachable!(),
        Err((rc, msg)) => println!(
            "error {} ({}): {}",
            rc.0,
            rc.errstr(),
            String::from_utf8_lossy(&msg)
        ),
    }

    // 9. Close (statements must be finalized first, as in C).
    assert_eq!(db.close(), ErrorCode::OK);
    let _ = std::fs::remove_file(&path);
}
