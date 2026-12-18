//! The R*Tree and Geopoly extensions (`ext/rtree`): the SQL scripts in
//! `data/rtree`, then a geometry callback and a query callback.  The
//! expected output is what the C library gives with
//! `tools/golden/api_rtree.c`.

use std::any::Any;
use std::sync::{Arc, Mutex};

use sqlite3::connection::Connection;
use sqlite3::error::ErrorCode;
use sqlite3::ext::rtree::{self, FULLY_WITHIN, NOT_WITHIN, PARTLY_WITHIN, RtreeQueryInfo};

type Out = Arc<Mutex<Vec<String>>>;

fn push(out: &Out, s: impl Into<String>) {
    out.lock().unwrap().push(s.into());
}

fn run(db: &mut Connection, out: &Out, sql: &str) {
    push(out, format!("> {sql}"));
    let o2 = out.clone();
    let r = db.exec(
        sql.as_bytes(),
        Some(&mut |row: &[Option<Vec<u8>>], _n: &[Vec<u8>]| {
            push(
                &o2,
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

fn script(out: &Out, name: &str, text: &str) {
    let mut db = Connection::open_default(":memory:").unwrap();
    assert_eq!(rtree::init(&mut db), ErrorCode::OK);
    assert_eq!(rtree::geopoly::init(&mut db), ErrorCode::OK);
    push(out, format!("## {name}"));
    for line in text.lines() {
        let l = line.trim_end_matches(';');
        if !l.is_empty() {
            run(&mut db, out, l);
        }
    }
}

/// The callback data of `circle()`, which logs when it is dropped (C's
/// `xDelUser`).
struct Circle {
    x: f64,
    y: f64,
    r: f64,
    n: i32,
    out: Out,
}

impl Drop for Circle {
    fn drop(&mut self) {
        push(&self.out, format!("del circle after {} calls", self.n));
    }
}

fn distance(x: f64, y: f64, a: &[f64]) -> f64 {
    let dx = if x < a[0] {
        a[0] - x
    } else if x > a[1] {
        x - a[1]
    } else {
        0.0
    };
    let dy = if y < a[2] {
        a[2] - y
    } else if y > a[3] {
        y - a[3]
    } else {
        0.0
    };
    dx * dx + dy * dy
}

#[test]
fn rtree() {
    let out: Out = Arc::new(Mutex::new(Vec::new()));
    script(&out, "basic.sql", include_str!("data/rtree/basic.sql"));
    script(&out, "split.sql", include_str!("data/rtree/split.sql"));
    script(&out, "types.sql", include_str!("data/rtree/types.sql"));
    script(&out, "geopoly.sql", include_str!("data/rtree/geopoly.sql"));

    push(&out, "## callbacks");
    let mut db = Connection::open_default(":memory:").unwrap();
    rtree::init(&mut db);
    let n_geom = Arc::new(Mutex::new(0));
    let n_query = Arc::new(Mutex::new(0));
    let (o2, ng) = (out.clone(), n_geom.clone());
    let rc = db.rtree_geometry_callback(
        "circle",
        Arc::new(
            move |_db: &mut Connection, p: &mut RtreeQueryInfo, a: &[f64]| {
                *ng.lock().unwrap() += 1;
                if p.user.is_none() {
                    if p.params.len() != 3 {
                        return Err(ErrorCode::ERROR);
                    }
                    if p.params[2] < 0.0 {
                        return Err(ErrorCode::NOMEM);
                    }
                    let c = Circle {
                        x: p.params[0],
                        y: p.params[1],
                        r: p.params[2],
                        n: 0,
                        out: o2.clone(),
                    };
                    p.user = Some(Box::new(c));
                }
                let c = p
                    .user
                    .as_mut()
                    .and_then(|u| (u.as_mut() as &mut dyn Any).downcast_mut::<Circle>())
                    .unwrap();
                c.n += 1;
                Ok(distance(c.x, c.y, a) <= c.r * c.r)
            },
        ),
    );
    push(&out, format!("geom {}", rc.0));
    let nq = n_query.clone();
    let rc = db.rtree_query_callback(
        "near",
        Arc::new(move |_db: &mut Connection, p: &mut RtreeQueryInfo| {
            *nq.lock().unwrap() += 1;
            if p.params.len() != 3 {
                return Err(ErrorCode::ERROR);
            }
            let (x, y, r) = (p.params[0], p.params[1], p.params[2]);
            let a = &p.coords;
            let d = distance(x, y, a);
            let fx = (a[0] - x).abs().max((a[1] - x).abs());
            let fy = (a[2] - y).abs().max((a[3] - y).abs());
            p.e_within = if d > r * r {
                NOT_WITHIN
            } else if fx * fx + fy * fy <= r * r {
                FULLY_WITHIN
            } else {
                PARTLY_WITHIN
            };
            if p.e_parent_within == FULLY_WITHIN && p.e_within != NOT_WITHIN {
                p.e_within = FULLY_WITHIN;
            }
            p.r_score = if p.i_level == 0 {
                d
            } else {
                f64::from(p.i_level) * 0.001 + d
            };
            if p.i_level == 0 && p.i_rowid == 13 && x == 999.0 {
                return Err(ErrorCode::ABORT);
            }
            Ok(())
        }),
    );
    push(&out, format!("query {}", rc.0));
    let o = &out;
    run(
        &mut db,
        o,
        "CREATE VIRTUAL TABLE r USING rtree(id, x0, x1, y0, y1)",
    );
    run(
        &mut db,
        o,
        "WITH RECURSIVE c(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM c WHERE i<400) INSERT INTO r SELECT i, (i*37)%100, (i*37)%100 + (i%3), (i*91)%100, (i*91)%100 + (i%5) FROM c",
    );
    run(
        &mut db,
        o,
        "SELECT group_concat(id) FROM (SELECT id FROM r WHERE id MATCH circle(50, 50, 6) ORDER BY id)",
    );
    push(o, format!("geom calls {}", n_geom.lock().unwrap()));
    for s in [
        "SELECT count(*) FROM r WHERE id MATCH circle(50, 50, 6) AND x0 > 50",
        "SELECT count(*) FROM r WHERE x1 MATCH circle(10, 10, 20)",
        "SELECT id FROM r WHERE id MATCH circle(1, 2)",
        "SELECT id FROM r WHERE id MATCH circle(1, 2, -1)",
        "SELECT id FROM r WHERE id MATCH 5",
        "SELECT id FROM r WHERE id MATCH near(1, 2, 3, 4)",
        "SELECT typeof(circle(1,2,3)), quote(circle(1,2,3))",
        "SELECT id, x0, y0 FROM r WHERE id MATCH near(30, 30, 8)",
    ] {
        run(&mut db, o, s);
    }
    push(o, format!("query calls {}", n_query.lock().unwrap()));
    for s in [
        "SELECT id FROM r WHERE id MATCH near(30, 30, 8) LIMIT 5",
        "SELECT id FROM r WHERE id MATCH near(999, 999, 2000)",
        "SELECT count(*) FROM r WHERE id MATCH near(30, 30, 8) AND id MATCH circle(31, 31, 4)",
        "SELECT id FROM r WHERE id MATCH near(60, 20, 5) AND y1 < 21",
    ] {
        run(&mut db, o, s);
    }
    drop(db);

    let got = out.lock().unwrap().clone();
    let want: Vec<String> = include_str!("data/api_rtree.expected")
        .lines()
        .map(String::from)
        .collect();
    for (i, (g, w)) in got.iter().zip(want.iter()).enumerate() {
        assert_eq!(
            g,
            w,
            "line {} differs\n{}",
            i + 1,
            got[i.saturating_sub(8)..=i].join("\n")
        );
    }
    assert_eq!(got.len(), want.len(), "{}", got.join("\n"));
}
