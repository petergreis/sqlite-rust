//! FTS3 and FTS4 (`ext/fts3`): the SQL scripts in `data/fts3`, each on a
//! new in-memory database (one statement a line).  The expected output is
//! what the C library gives with `tools/golden/api_fts3.c`: the rows of
//! each statement, the errors, and the shadow tables byte for byte.

use sqlite3::connection::Connection;
use sqlite3::ext::fts3;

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
    fts3::init(&mut db).unwrap();
    out.push(format!("## {name}"));
    for line in text.lines() {
        let l = line.trim_end_matches(';');
        if !l.is_empty() {
            run(&mut db, out, l);
        }
    }
}

#[test]
fn fts3() {
    let mut out = Vec::new();
    script(&mut out, "basic.sql", include_str!("data/fts3/basic.sql"));
    script(&mut out, "fts4.sql", include_str!("data/fts3/fts4.sql"));
    script(&mut out, "merge.sql", include_str!("data/fts3/merge.sql"));
    script(&mut out, "tok.sql", include_str!("data/fts3/tok.sql"));
    let want: Vec<String> = include_str!("data/api_fts3.expected")
        .lines()
        .map(str::to_string)
        .collect();
    for (i, (g, w)) in out.iter().zip(want.iter()).enumerate() {
        assert_eq!(g, w, "line {}", i + 1);
    }
    assert_eq!(out.len(), want.len());
}
