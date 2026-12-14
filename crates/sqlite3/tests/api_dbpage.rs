//! `sqlite_dbpage` (`dbpage.c`) and `bytecode()`/`tables_used()`
//! (`vdbevtab.c`): the SQL scripts in `data/dbpage`, each on a
//! new in-memory database (one statement a line).  The expected output is
//! what the C library gives with `tools/golden/api_dbpage.c`: the rows of
//! each statement, the errors, and the pages byte for byte.

use sqlite3::connection::Connection;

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

fn script(out: &mut Vec<String>, name: &str, text: &str) {
    let mut db = Connection::open_default(":memory:").unwrap();
    sqlite3::sql::dbpage::register(&mut db);
    sqlite3::sql::bytecode_vtab::register(&mut db);
    out.push(format!("## {name}"));
    for line in text.lines() {
        let l = line.trim_end_matches(';');
        if !l.is_empty() {
            run(&mut db, out, l);
        }
    }
}

#[test]
fn dbpage_and_bytecode() {
    let mut out = Vec::new();
    script(
        &mut out,
        "dbpage.sql",
        include_str!("data/dbpage/dbpage.sql"),
    );
    script(
        &mut out,
        "bytecode.sql",
        include_str!("data/dbpage/bytecode.sql"),
    );
    // (A value with a newline is on two lines of the expected output.)
    let out: Vec<String> = out
        .iter()
        .flat_map(|l| l.split('\n').map(str::to_string).collect::<Vec<_>>())
        .collect();
    let want: Vec<String> = include_str!("data/api_dbpage.expected")
        .lines()
        .map(str::to_string)
        .collect();
    for (i, (g, w)) in out.iter().zip(want.iter()).enumerate() {
        assert_eq!(g, w, "line {}", i + 1);
    }
    assert_eq!(out.len(), want.len());
}
