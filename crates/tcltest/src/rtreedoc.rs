//! The r-tree callbacks of testfixture's `register_box_geom` and
//! `register_box_query` (`ext/rtree/test_rtreedoc.c`), with their TCL
//! scripts called back over the pipe.  The twin of
//! `tools/tcltest/rtreedoc.c`, which describes the exchange.

use std::sync::Arc;

use sqlite3::connection::Connection;
use sqlite3::error::ErrorCode;
use sqlite3::ext::rtree::RtreeQueryInfo;
use sqlite3::printf::{mprintf, Arg};

use crate::{int, s, send, serve_until_ret, Lent};

/// The doubles as text ("%!.17g"), separated by spaces.
fn doubles(a: &[f64]) -> Vec<u8> {
    let mut out = Vec::new();
    for (i, &x) in a.iter().enumerate() {
        if i > 0 {
            out.push(b' ');
        }
        out.extend(mprintf(b"%!.17g", &[Arg::Double(x)]).unwrap_or_default());
    }
    out
}

/// Send a "tcl call" and wait: the reply's text, or `None` for an error.
/// The script may use connection `h` (lent to the requests it makes).
fn call(frame: Vec<Vec<u8>>, mut lent: Lent<'_>) -> Option<Vec<u8>> {
    send(frame);
    match serve_until_ret(&mut lent) {
        Some(r) if r.first().map(Vec::as_slice) == Some(b"ret") && r.len() > 1 => {
            Some(r[1][1.min(r[1].len())..].to_vec())
        }
        _ => None,
    }
}

/// The "user" script: run when the query is done (`xDelUser`).
struct DelUser(Vec<u8>);

impl Drop for DelUser {
    fn drop(&mut self) {
        let _ = call(
            vec![
                s("tcl"),
                s("call"),
                s("::harness_box_deluser"),
                std::mem::take(&mut self.0),
            ],
            None,
        );
    }
}

/// `invokeTclGeomCb`: true if the script answered "zero".
fn geom_cb(
    db: (usize, &mut Connection),
    id: i64,
    name: &str,
    p: &mut RtreeQueryInfo,
    coords: &[f64],
) -> Result<bool, ErrorCode> {
    let res = call(
        vec![
            s("tcl"),
            s("call"),
            s("::harness_box_geom"),
            int(id),
            s(name),
            doubles(&p.params),
            doubles(coords),
        ],
        Some(db),
    );
    let Some(res) = res else {
        return Err(ErrorCode::ERROR);
    };
    match res.first() {
        Some(b'E') => return Err(ErrorCode::ERROR),
        Some(b'Z') => {
            // (aParam[0] = 0.0, nParam = 1)
            p.params.truncate(1);
            if let Some(x) = p.params.first_mut() {
                *x = 0.0;
            }
            return Ok(true);
        }
        Some(b'U') => {
            if p.user.is_some() {
                return Err(ErrorCode::ERROR);
            }
            p.user = Some(Box::new(DelUser(res[1..].to_vec())));
        }
        Some(b'I') if p.user.is_some() => return Err(ErrorCode::ERROR),
        _ => {}
    }
    Ok(false)
}

/// `box_geom`
fn box_geom(
    db: (usize, &mut Connection),
    id: i64,
    p: &mut RtreeQueryInfo,
    coords: &[f64],
) -> Result<bool, ErrorCode> {
    if p.params.len() != coords.len() {
        let _ = geom_cb(db, id, "box", p, coords);
        return Err(ErrorCode::ERROR);
    }
    // (After "zero", C's nParam is 1 but aParam[] keeps its other values,
    // which the test below reads.)
    let mut params = p.params.clone();
    if geom_cb(db, id, "box", p, coords)? {
        params[0] = 0.0;
    }
    for ii in (0..coords.len()).step_by(2) {
        if coords[ii] > params[ii + 1] || coords[ii + 1] < params[ii] {
            return Ok(false);
        }
    }
    Ok(true)
}

/// `box_query`
fn box_query(
    db: (usize, &mut Connection),
    id: i64,
    p: &mut RtreeQueryInfo,
) -> Result<(), ErrorCode> {
    const WITHIN: [&str; 3] = ["not", "partly", "fully"];
    let mut a = b"aParam {".to_vec();
    a.extend(doubles(&p.params));
    a.extend_from_slice(b"} aCoord {");
    a.extend(doubles(&p.coords));
    a.extend_from_slice(b"} anQueue {");
    let q: Vec<String> = (0..=p.mx_level.max(-1))
        .map(|i| p.an_queue.get(i as usize).copied().unwrap_or(0).to_string())
        .collect();
    a.extend_from_slice(q.join(" ").as_bytes());
    a.extend(
        mprintf(
            b"} iLevel %d mxLevel %d iRowid %lld rParentScore %!.17g eParentWithin %s",
            &[
                Arg::Int(i64::from(p.i_level)),
                Arg::Int(i64::from(p.mx_level)),
                Arg::Int(p.i_rowid),
                Arg::Double(p.r_parent_score),
                Arg::Str(Some(
                    WITHIN[p.e_parent_within.clamp(0, 2) as usize].as_bytes(),
                )),
            ],
        )
        .unwrap_or_default(),
    );
    let res = call(
        vec![s("tcl"), s("call"), s("::harness_box_query"), int(id), a],
        Some(db),
    );
    let res = res
        .filter(|r| r.first() != Some(&b'E'))
        .ok_or(ErrorCode::ERROR)?;
    let text = String::from_utf8_lossy(&res).into_owned();
    let mut it = text.splitn(2, ' ');
    let e = it.next().and_then(|x| x.parse::<i32>().ok()).unwrap_or(0);
    let score = it
        .next()
        .and_then(|x| x.trim().parse::<f64>().ok())
        .unwrap_or(0.0);
    // (test_rtreedoc.c sets eParentWithin, not eWithin.)
    p.e_parent_within = e;
    p.r_score = score;
    Ok(())
}

/// `register_box_geom` on connection `h` (the TCL side keeps the script
/// as `id`).
pub(crate) fn register_geom(db: &mut Connection, h: usize, id: i64) -> ErrorCode {
    db.rtree_geometry_callback(
        "box",
        Arc::new(
            move |db: &mut Connection, p: &mut RtreeQueryInfo, c: &[f64]| {
                box_geom((h, db), id, p, c)
            },
        ),
    )
}

/// `register_box_query`
pub(crate) fn register_query(db: &mut Connection, h: usize, id: i64) -> ErrorCode {
    db.rtree_query_callback(
        "qbox",
        Arc::new(move |db: &mut Connection, p: &mut RtreeQueryInfo| box_query((h, db), id, p)),
    )
}
