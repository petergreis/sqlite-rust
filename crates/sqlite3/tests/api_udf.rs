//! Application-defined functions and collating sequences
//! (`sqlite3_create_function_v2`, `sqlite3_create_window_function`,
//! `sqlite3_create_collation_v2`, `sqlite3_collation_needed`).  The
//! expected results are what the C library gives for the same calls.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use sqlite3::connection::Connection;
use sqlite3::error::ErrorCode;
use sqlite3::sql::callback::{DETERMINISTIC, UTF16, UTF16_ALIGNED};
use sqlite3::utf::Encoding;
use sqlite3::vdbe::func::{AggregateFunction, FuncContext, FuncImpl};
use sqlite3::vdbe::Mem;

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
    if let Err((_, m)) = r {
        out.push(format!("ERR {}", String::from_utf8_lossy(&m)));
    }
    out
}

fn scalar(f: impl Fn(&mut FuncContext<'_>, &mut [Mem]) + Send + Sync + 'static) -> FuncImpl {
    FuncImpl::Scalar(Arc::new(f))
}

/// A sum usable as a window function.
struct MySum;

#[derive(Debug, Clone, Default)]
struct Acc(i64);

impl AggregateFunction for MySum {
    fn step(&self, ctx: &mut FuncContext<'_>, args: &mut [Mem]) {
        let v = args[0].int_value();
        ctx.aggregate_context::<Acc>().0 += v;
    }
    fn finalize(&self, ctx: &mut FuncContext<'_>) {
        let v = ctx.existing_aggregate_context::<Acc>().map_or(0, |a| a.0);
        ctx.result_int(v);
    }
    fn value(&self, ctx: &mut FuncContext<'_>) {
        let v = ctx.existing_aggregate_context::<Acc>().map_or(0, |a| a.0);
        ctx.result_int(v);
    }
    fn inverse(&self, ctx: &mut FuncContext<'_>, args: &mut [Mem]) {
        let v = args[0].int_value();
        ctx.aggregate_context::<Acc>().0 -= v;
    }
}

#[test]
fn scalar_functions() {
    let mut db = Connection::open_default(":memory:").unwrap();
    db.create_function(
        "twice",
        1,
        1 | DETERMINISTIC,
        scalar(|ctx, a| {
            let v = a[0].int_value();
            ctx.result_int(v * 2);
        }),
        false,
    )
    .unwrap();
    // Any number of arguments: the count.
    db.create_function(
        "nargs",
        -1,
        1,
        scalar(|ctx, a| ctx.result_int(a.len() as i64)),
        false,
    )
    .unwrap();
    // A two-argument overload is preferred to the variadic one.
    db.create_function(
        "nargs",
        2,
        1,
        scalar(|ctx, _| ctx.result_text(b"two")),
        false,
    )
    .unwrap();
    db.create_function(
        "fail",
        0,
        1,
        scalar(|ctx, _| ctx.result_error(b"it failed")),
        false,
    )
    .unwrap();
    assert_eq!(run(&mut db, "SELECT twice(21), TWICE('4')"), ["42|8"]);
    assert_eq!(
        run(
            &mut db,
            "SELECT nargs(), nargs(1), nargs(1,2), nargs(1,2,3)"
        ),
        ["0|1|two|3"]
    );
    assert_eq!(run(&mut db, "SELECT fail()"), ["ERR it failed"]);
    assert_eq!(
        run(&mut db, "SELECT twice()"),
        ["ERR wrong number of arguments to function twice()"]
    );
    // A deterministic function may be used in an index expression.
    assert_eq!(
        run(
            &mut db,
            "CREATE TABLE t(x); CREATE INDEX tx ON t(twice(x)); \
             INSERT INTO t VALUES(1),(2),(3); SELECT x FROM t WHERE twice(x)=4"
        ),
        ["2"]
    );
    // ... but not a non-deterministic one.
    db.create_function(
        "nd",
        1,
        1,
        scalar(|ctx, a| {
            let v = a[0].int_value();
            ctx.result_int(v);
        }),
        false,
    )
    .unwrap();
    assert_eq!(
        run(&mut db, "CREATE INDEX tn ON t(nd(x))"),
        ["ERR non-deterministic functions prohibited in index expressions"]
    );
    // Overriding a built-in.
    db.create_function(
        "upper",
        1,
        1,
        scalar(|ctx, _| ctx.result_text(b"mine")),
        false,
    )
    .unwrap();
    assert_eq!(run(&mut db, "SELECT upper('a'), lower('B')"), ["mine|b"]);
    // Deleting it leaves an entry without an implementation, which hides
    // the built-in (as in C); deleting one that does not exist is a no-op.
    db.create_function("upper", 1, 1, FuncImpl::None, false)
        .unwrap();
    db.create_function("nosuch", 1, 1, FuncImpl::None, false)
        .unwrap();
    assert_eq!(
        run(&mut db, "SELECT upper('a')"),
        ["ERR wrong number of arguments to function upper()"]
    );
    db.create_function("twice", 1, 1, FuncImpl::None, false)
        .unwrap();
    assert_eq!(
        run(&mut db, "SELECT twice(1)"),
        ["ERR no such function: twice"]
    );
    // Misuse.
    assert_eq!(
        db.create_function("f", 1001, 1, scalar(|_, _| {}), false),
        Err(ErrorCode::MISUSE)
    );
    assert_eq!(
        db.create_function(&"x".repeat(256), 1, 1, scalar(|_, _| {}), false),
        Err(ErrorCode::MISUSE)
    );
    assert_eq!(
        db.create_function("f", 1, 1, scalar(|_, _| {}), true),
        Err(ErrorCode::MISUSE)
    );
}

#[test]
fn aggregate_and_window_functions() {
    let mut db = Connection::open_default(":memory:").unwrap();
    db.create_function("mysum", 1, 1, FuncImpl::Aggregate(Arc::new(MySum)), true)
        .unwrap();
    db.create_function("aggonly", 1, 1, FuncImpl::Aggregate(Arc::new(MySum)), false)
        .unwrap();
    run(
        &mut db,
        "CREATE TABLE t(g, v); INSERT INTO t VALUES(1,1),(1,2),(2,3),(2,4),(2,5)",
    );
    assert_eq!(
        run(&mut db, "SELECT g, mysum(v), aggonly(v) FROM t GROUP BY g"),
        ["1|3|3", "2|12|12"]
    );
    assert_eq!(run(&mut db, "SELECT mysum(v) FROM t WHERE 0"), ["0"]);
    assert_eq!(
        run(
            &mut db,
            "SELECT v, mysum(v) OVER (ORDER BY v ROWS BETWEEN 1 PRECEDING AND CURRENT ROW) FROM t"
        ),
        ["1|1", "2|3", "3|5", "4|7", "5|9"]
    );
    assert_eq!(
        run(&mut db, "SELECT aggonly(v) OVER () FROM t"),
        ["ERR aggonly() may not be used as a window function"]
    );
}

#[test]
fn function_flags_and_lists() {
    let mut db = Connection::open_default(":memory:").unwrap();
    db.create_function("f_any", 2, 5, scalar(|_, _| {}), false)
        .unwrap();
    db.create_function("f_det", 1, 1 | DETERMINISTIC, scalar(|_, _| {}), false)
        .unwrap();
    let mut rows: Vec<String> = run(&mut db, "PRAGMA function_list")
        .into_iter()
        .filter(|r| r.starts_with("f_"))
        .collect();
    rows.sort();
    assert_eq!(
        rows,
        [
            "f_any|0|s|utf16be|2|0",
            "f_any|0|s|utf16le|2|0",
            "f_any|0|s|utf8|2|0",
            "f_det|0|s|utf8|1|2048"
        ]
    );
}

#[test]
fn busy_while_statements_run() {
    let mut db = Connection::open_default(":memory:").unwrap();
    db.create_function("f", 0, 1, scalar(|ctx, _| ctx.result_int(1)), false)
        .unwrap();
    db.create_collation("c", 1, Some(Box::new(|a, b| a.cmp(b) as i32)))
        .unwrap();
    run(&mut db, "CREATE TABLE t(x); INSERT INTO t VALUES(1),(2)");
    let (st, _) = db.prepare_v2(b"SELECT f() FROM t").unwrap();
    let mut st = st.unwrap();
    st.step(&mut db).unwrap();
    assert_eq!(
        db.create_function("f", 0, 1, scalar(|ctx, _| ctx.result_int(2)), false),
        Err(ErrorCode::BUSY)
    );
    assert_eq!(
        String::from_utf8_lossy(&db.errmsg()),
        "unable to delete/modify user-function due to active statements"
    );
    // A function of another arity is a new one, which is allowed.
    db.create_function("f", 1, 1, scalar(|ctx, _| ctx.result_int(3)), false)
        .unwrap();
    assert_eq!(db.create_collation("c", 1, None), Err(ErrorCode::BUSY));
    assert_eq!(
        String::from_utf8_lossy(&db.errmsg()),
        "unable to delete/modify collation sequence due to active statements"
    );
    st.finalize(&mut db);
    db.create_function("f", 0, 1, scalar(|ctx, _| ctx.result_int(2)), false)
        .unwrap();
    assert_eq!(run(&mut db, "SELECT f(), f(0)"), ["2|3"]);
}

/// Compare by length, then bytes.
fn by_len(a: &[u8], b: &[u8]) -> i32 {
    (a.len(), a).cmp(&(b.len(), b)) as i32
}

#[test]
fn collations() {
    let mut db = Connection::open_default(":memory:").unwrap();
    db.create_collation("bylen", 1, Some(Box::new(by_len)))
        .unwrap();
    run(
        &mut db,
        "CREATE TABLE t(x TEXT COLLATE bylen); \
         INSERT INTO t VALUES('ccc'),('a'),('bb'),('dddd'),('b')",
    );
    assert_eq!(
        run(
            &mut db,
            "SELECT group_concat(x) FROM (SELECT x FROM t ORDER BY x)"
        ),
        ["a,b,bb,ccc,dddd"]
    );
    assert_eq!(
        run(
            &mut db,
            "SELECT group_concat(x) FROM (SELECT x FROM t ORDER BY x COLLATE binary)"
        ),
        ["a,b,bb,ccc,dddd"]
    );
    assert_eq!(
        run(&mut db, "SELECT x FROM t WHERE x > 'zz' ORDER BY x"),
        ["ccc", "dddd"]
    );
    assert_eq!(
        run(&mut db, "SELECT 'zz' < 'aaa' COLLATE bylen, 'zz' < 'aaa'"),
        ["1|0"]
    );
    run(&mut db, "CREATE INDEX tx ON t(x)");
    assert_eq!(
        run(&mut db, "SELECT x FROM t WHERE x BETWEEN 'a' AND 'zz'"),
        ["a", "b", "bb"]
    );
    assert_eq!(run(&mut db, "SELECT max(x), min(x) FROM t"), ["dddd|a"]);
    assert_eq!(
        run(&mut db, "SELECT 1 FROM t ORDER BY x COLLATE nosuch"),
        ["ERR no such collation sequence: nosuch"]
    );
    assert_eq!(
        run(&mut db, "PRAGMA collation_list"),
        ["0|bylen", "1|RTRIM", "2|NOCASE", "3|BINARY"]
    );
    // Replacing it (no statement is running; the index, sorted by the old
    // function, would be stale).
    run(&mut db, "DROP INDEX tx");
    db.create_collation("BYLEN", 1, Some(Box::new(|a, b| -by_len(a, b))))
        .unwrap();
    assert_eq!(
        run(
            &mut db,
            "SELECT group_concat(x) FROM (SELECT x FROM t ORDER BY x COLLATE bylen)"
        ),
        ["dddd,ccc,bb,b,a"]
    );
    assert_eq!(
        db.create_collation("c", 7, Some(Box::new(by_len))),
        Err(ErrorCode::MISUSE)
    );
}

#[test]
fn collation_encodings() {
    // A collation registered for UTF-16 only is used by a UTF-8 database,
    // with the text converted.
    let mut db = Connection::open_default(":memory:").unwrap();
    let seen = Arc::new(AtomicUsize::new(0));
    let s2 = seen.clone();
    db.create_collation(
        "u16",
        UTF16,
        Some(Box::new(move |a, b| {
            // Native UTF-16: every ASCII character is two bytes.
            s2.store(a.len().max(b.len()), Ordering::SeqCst);
            a.cmp(b) as i32
        })),
    )
    .unwrap();
    assert_eq!(run(&mut db, "SELECT 'abc' = 'abc' COLLATE u16"), ["1"]);
    assert_eq!(seen.load(Ordering::SeqCst), 6);
    db.create_collation("u16a", UTF16_ALIGNED, Some(Box::new(by_len)))
        .unwrap();
    assert_eq!(run(&mut db, "SELECT 'b' < 'aa' COLLATE u16a"), ["1"]);
    // Removing the UTF-16 version leaves nothing.
    db.create_collation("u16", Encoding::UTF16_NATIVE as u32, None)
        .unwrap();
    assert_eq!(
        run(&mut db, "SELECT 'a' = 'a' COLLATE u16"),
        ["ERR no such collation sequence: u16"]
    );
}

#[test]
fn collation_needed_and_schemas() {
    let path = std::env::temp_dir().join(format!("udf-coll-{}.db", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let p = path.to_str().unwrap().to_string();
    {
        let mut db = Connection::open_default(&p).unwrap();
        db.create_collation("bylen", 1, Some(Box::new(by_len)))
            .unwrap();
        run(
            &mut db,
            "CREATE TABLE t(x TEXT COLLATE bylen); CREATE INDEX tx ON t(x); \
             INSERT INTO t VALUES('ccc'),('a'),('bb')",
        );
        db.close();
    }
    {
        // Without the collation: the schema loads, but the table cannot be
        // used.
        let mut db = Connection::open_default(&p).unwrap();
        assert_eq!(
            run(&mut db, "SELECT x FROM t ORDER BY x"),
            ["ERR no such collation sequence: bylen"]
        );
        assert_eq!(
            run(&mut db, "PRAGMA collation_list"),
            ["0|bylen", "1|RTRIM", "2|NOCASE", "3|BINARY"]
        );
        db.close();
    }
    {
        // The collation-needed callback supplies it on demand.
        let mut db = Connection::open_default(&p).unwrap();
        let asked = Arc::new(AtomicUsize::new(0));
        let a2 = asked.clone();
        db.collation_needed(Some(Arc::new(
            move |db: &mut Connection, enc, name: &[u8]| {
                assert_eq!(enc, Encoding::Utf8);
                assert_eq!(name, b"bylen");
                a2.fetch_add(1, Ordering::SeqCst);
                db.create_collation("bylen", 1, Some(Box::new(by_len)))
                    .unwrap();
            },
        )));
        assert_eq!(
            run(&mut db, "SELECT x FROM t ORDER BY x"),
            ["a", "bb", "ccc"]
        );
        assert_eq!(run(&mut db, "SELECT x FROM t WHERE x>'z'"), ["bb", "ccc"]);
        assert_eq!(asked.load(Ordering::SeqCst), 1);
        assert_eq!(run(&mut db, "PRAGMA integrity_check"), ["ok"]);
        db.close();
    }
    let _ = std::fs::remove_file(&path);
}

/// An index whose collation is missing is switched off for the rest of
/// the connection: the statement is prepared again without it
/// (`SQLITE_ERROR_RETRY`), even once the collation is registered.
#[test]
fn index_with_missing_collation() {
    let path = std::env::temp_dir().join(format!("udf-noquery-{}.db", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let p = path.to_str().unwrap().to_string();
    {
        let mut db = Connection::open_default(&p).unwrap();
        db.create_collation("bylen", 1, Some(Box::new(by_len)))
            .unwrap();
        run(
            &mut db,
            "CREATE TABLE u(a, b COLLATE bylen); CREATE INDEX ua ON u(a, b); \
             INSERT INTO u VALUES(1,'x'),(2,'yy')",
        );
        db.close();
    }
    let mut db = Connection::open_default(&p).unwrap();
    assert_eq!(run(&mut db, "SELECT a FROM u WHERE a=1"), ["1"]);
    assert_eq!(
        run(&mut db, "EXPLAIN QUERY PLAN SELECT a FROM u WHERE a=2"),
        ["2|0|216|SCAN u"]
    );
    assert_eq!(
        run(&mut db, "INSERT INTO u VALUES(3,'z')"),
        ["ERR no such collation sequence: bylen"]
    );
    assert_eq!(db.extended_errcode().0, 257);
    db.create_collation("bylen", 1, Some(Box::new(by_len)))
        .unwrap();
    assert_eq!(run(&mut db, "SELECT a FROM u WHERE a=2"), ["2"]);
    assert_eq!(
        run(&mut db, "EXPLAIN QUERY PLAN SELECT a FROM u WHERE a=2"),
        ["2|0|216|SCAN u"]
    );
    db.close();
    let _ = std::fs::remove_file(&path);
}
