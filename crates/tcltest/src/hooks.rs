//! The hooks of tclsqlite's database command (`busy`, `commit_hook`,
//! `progress`, `rollback_hook`, `update_hook`, `wal_hook`, `trace`), the
//! twin of `tools/tcltest/hooks.c`: each calls back "hook DB KIND ARG..."
//! and the script's result decides as tclsqlite's handlers do.

use sqlite3::connection::Connection;
use sqlite3::error::ErrorCode;

use crate::{call_back_lent, int, s, Frame};

/// Call back: the script's result, or `None` if it failed.
fn call(
    h: usize,
    kind: &str,
    args: &[&[u8]],
    lend: Option<(usize, &mut Connection)>,
) -> Option<Vec<u8>> {
    let mut f: Frame = vec![s("hook"), int(h as i64), s(kind)];
    f.extend(args.iter().map(|a| a.to_vec()));
    let r = call_back_lent(f, lend, None)?;
    (r.first().map(Vec::as_slice) == Some(b"ret") && r.len() > 1)
        .then(|| r[1][1.min(r[1].len())..].to_vec())
}

/// C's `atoi`.
fn atoi(z: &[u8]) -> i64 {
    let t = String::from_utf8_lossy(z);
    let t = t.trim_start();
    let (neg, d) = match t.as_bytes().first() {
        Some(b'-') => (true, &t[1..]),
        Some(b'+') => (false, &t[1..]),
        _ => (false, t),
    };
    let n: i64 = d.bytes().take_while(u8::is_ascii_digit).fold(0i64, |a, c| {
        a.wrapping_mul(10).wrapping_add(i64::from(c - b'0'))
    });
    if neg {
        -n
    } else {
        n
    }
}

/// `Tcl_GetIntFromObj` on the WAL hook's result: an integer, else `None`.
fn tcl_int(z: &[u8]) -> Option<i32> {
    let t = std::str::from_utf8(z).ok()?.trim();
    let (neg, d) = match t.as_bytes().first() {
        Some(b'-') => (true, &t[1..]),
        Some(b'+') => (false, &t[1..]),
        _ => (false, t),
    };
    let v = if let Some(x) = d.strip_prefix("0x").or_else(|| d.strip_prefix("0X")) {
        i64::from_str_radix(x, 16).ok()?
    } else {
        d.parse::<i64>().ok()?
    };
    Some((if neg { -v } else { v }) as i32)
}

/// "hook DB KIND ON ?N?", or "hook DB dbhook UPDATE ROLLBACK WAL".
pub(crate) fn request(db: &mut Connection, h: usize, kind: &[u8], f: &Frame) {
    let num = |i: usize| atoi(f.get(i).map_or(&[][..], |x| &x[..]));
    let on = num(3) != 0;
    match kind {
        b"busy" => db.busy_handler(on.then(|| {
            Box::new(move |n: i32| {
                let r = call(h, "busy", &[n.to_string().as_bytes()], None);
                r.is_some_and(|z| atoi(&z) == 0)
            }) as Box<_>
        })),
        b"commit_hook" => {
            db.commit_hook(on.then(|| {
                Box::new(move |db: &mut Connection| {
                    call(h, "commit_hook", &[], Some((h, db))).map_or(true, |z| atoi(&z) != 0)
                }) as Box<_>
            }));
        }
        b"progress" => db.progress_handler(
            if on { num(4) as i32 } else { 0 },
            on.then(|| {
                Box::new(move |db: &mut Connection| {
                    call(h, "progress", &[], Some((h, db))).map_or(true, |z| atoi(&z) != 0)
                }) as Box<_>
            }),
        ),
        b"dbhook" => {
            db.update_hook(on.then(|| {
                Box::new(
                    move |db: &mut Connection, op: i32, zdb: &str, tbl: &str, rowid: i64| {
                        let name = match op {
                            9 => "DELETE",
                            18 => "INSERT",
                            _ => "UPDATE",
                        };
                        call(
                            h,
                            "update_hook",
                            &[
                                name.as_bytes(),
                                zdb.as_bytes(),
                                tbl.as_bytes(),
                                rowid.to_string().as_bytes(),
                            ],
                            Some((h, db)),
                        );
                    },
                ) as Box<_>
            }));
            db.rollback_hook((num(4) != 0).then(|| {
                Box::new(move |db: &mut Connection| {
                    call(h, "rollback_hook", &[], Some((h, db)));
                }) as Box<_>
            }));
            db.wal_hook((num(5) != 0).then(|| {
                Box::new(move |db: &mut Connection, zdb: &str, n: i32| {
                    let r = call(
                        h,
                        "wal_hook",
                        &[zdb.as_bytes(), n.to_string().as_bytes()],
                        Some((h, db)),
                    );
                    ErrorCode(r.and_then(|z| tcl_int(&z)).unwrap_or(0))
                }) as Box<_>
            }));
        }
        b"trace" => db.trace(on.then(|| {
            Box::new(move |sql: &[u8]| {
                call(h, "trace", &[sql], None);
            }) as Box<_>
        })),
        _ => {}
    }
}
