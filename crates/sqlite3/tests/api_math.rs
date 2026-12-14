//! The math SQL functions (`SQLITE_ENABLE_MATH_FUNCTIONS`: `ceil()`,
//! `log()`, `pow()`, `acosh()`, `pi()`, ...) and the percentile functions
//! (`SQLITE_ENABLE_PERCENTILE`: `median()`, `percentile()`,
//! `percentile_cont()`, `percentile_disc()`, also as window functions).
//! The expected output is what the C library gives with
//! `tools/golden/api_math.c` for `data/math/math.sql`, with each result
//! also printed to 17 digits.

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

/// Equal, but for the last bits of a number: the math functions come from
/// the platform's math library (C's do too), and those differ in the last
/// place between glibc versions, macOS and Windows.
fn same(got: &str, want: &str) -> bool {
    if got == want {
        return true;
    }
    let (g, w): (Vec<&str>, Vec<&str>) = (got.split('|').collect(), want.split('|').collect());
    g.len() == w.len()
        && g.iter().zip(&w).all(|(a, b)| {
            a == b
                || match (a.parse::<f64>(), b.parse::<f64>()) {
                    (Ok(x), Ok(y)) => (x - y).abs() <= 8.0 * f64::EPSILON * x.abs().max(y.abs()),
                    _ => false,
                }
        })
}

#[test]
fn math_and_percentile_functions() {
    let mut out = vec!["## math.sql".to_string()];
    let mut db = Connection::open_default(":memory:").unwrap();
    for line in include_str!("data/math/math.sql").lines() {
        let l = line.trim_end_matches(';');
        if !l.is_empty() {
            run(&mut db, &mut out, l);
        }
    }
    let want: Vec<&str> = include_str!("data/api_math.expected").lines().collect();
    for (i, (g, w)) in out.iter().zip(want.iter()).enumerate() {
        assert!(same(g, w), "line {}\n   got: {g}\n  want: {w}", i + 1);
    }
    assert_eq!(out.len(), want.len());
}
