//! The r-tree geometry and query callbacks of testfixture's
//! `register_cube_geom` and `register_circle_geom` (`src/test_rtree.c`),
//! the twin of `tools/tcltest/rtreegeom.c`.

use std::sync::Arc;

use sqlite3::connection::Connection;
use sqlite3::error::ErrorCode;
use sqlite3::ext::rtree::{RtreeQueryInfo, FULLY_WITHIN, NOT_WITHIN, PARTLY_WITHIN};
use sqlite3::utf::Encoding;

/// `Circle`: a box (`aBox`) is xmin, xmax, ymin, ymax.
#[derive(Debug, Clone, Default)]
struct Circle {
    a_box: [[f64; 4]; 2],
    centerx: f64,
    centery: f64,
    radius: f64,
    mx_area: f64,
    e_score_type: i32,
}

impl Circle {
    /// The two infinite boxes split by the center (see test_rtree.c).
    fn set_boxes(&mut self) {
        self.a_box[0] = [
            self.centerx,
            self.centerx,
            self.centery + self.radius,
            self.centery - self.radius,
        ];
        self.a_box[1] = [
            self.centerx + self.radius,
            self.centerx - self.radius,
            self.centery,
            self.centery,
        ];
    }

    /// How many corners of the box lie inside the circle.
    fn corners_within(&self, xmin: f64, xmax: f64, ymin: f64, ymax: f64) -> i32 {
        let mut n = 0;
        for i in 0..4 {
            let x = if i & 1 != 0 { xmax } else { xmin };
            let y = if i & 2 != 0 { ymax } else { ymin };
            let mut d2 = (x - self.centerx) * (x - self.centerx);
            d2 += (y - self.centery) * (y - self.centery);
            if d2 < self.radius * self.radius {
                n += 1;
            }
        }
        n
    }

    /// Does the box cover a part of either infinite box?
    fn covers(&self, xmin: f64, xmax: f64, ymin: f64, ymax: f64) -> bool {
        self.a_box
            .iter()
            .any(|b| xmin <= b[0] && xmax >= b[1] && ymin <= b[2] && ymax >= b[3])
    }
}

/// `circle_geom`
fn circle_geom(
    _db: &mut Connection,
    p: &mut RtreeQueryInfo,
    coord: &[f64],
) -> Result<bool, ErrorCode> {
    let (xmin, xmax, ymin, ymax) = (coord[0], coord[1], coord[2], coord[3]);
    if p.user.is_none() {
        if coord.len() != 4 {
            return Err(ErrorCode::ERROR);
        }
        if p.params.len() != 3 || p.params[2] < 0.0 {
            return Err(ErrorCode::ERROR);
        }
        let mut c = Circle {
            centerx: p.params[0],
            centery: p.params[1],
            radius: p.params[2],
            ..Default::default()
        };
        c.set_boxes();
        c.mx_area = (xmax - xmin) * (ymax - ymin) + 1.0;
        p.user = Some(Box::new(c));
    }
    let c = p
        .user
        .as_ref()
        .and_then(|u| u.downcast_ref::<Circle>())
        .ok_or(ErrorCode::ERROR)?;
    Ok(c.corners_within(xmin, xmax, ymin, ymax) > 0 || c.covers(xmin, xmax, ymin, ymax))
}

/// C's `atof`.
fn atof(z: &[u8]) -> f64 {
    crate::test1func::c_strtod(z)
}

/// `circle_query_func`
fn circle_query(_db: &mut Connection, p: &mut RtreeQueryInfo) -> Result<(), ErrorCode> {
    let (xmin, xmax, ymin, ymax) = (p.coords[0], p.coords[1], p.coords[2], p.coords[3]);
    if p.user.is_none() {
        if p.n_coord != 4 {
            return Err(ErrorCode::ERROR);
        }
        if p.params.len() != 4 && p.params.len() != 1 {
            return Err(ErrorCode::ERROR);
        }
        let mut c = Circle::default();
        if p.params.len() == 4 {
            c.centerx = p.params[0];
            c.centery = p.params[1];
            c.radius = p.params[2];
            c.e_score_type = p.params[3] as i32;
        } else {
            let z = p.sql_params[0]
                .value_text(Encoding::Utf8)
                .map(<[u8]>::to_vec)
                .unwrap_or_default();
            let mut i = 0;
            while i < z.len() && z[i] != 0 {
                let rest = &z[i..];
                if rest.len() > 1 && rest[1] == b':' && b"rxye".contains(&rest[0]) {
                    let v = atof(&rest[2..]);
                    match rest[0] {
                        b'r' => c.radius = v,
                        b'x' => c.centerx = v,
                        b'y' => c.centery = v,
                        _ => c.e_score_type = v as i32,
                    }
                } else if rest[0] == b' ' {
                    i += 1;
                    continue;
                }
                while i < z.len() && z[i] != 0 && z[i] != b' ' {
                    i += 1;
                }
                while i < z.len() && z[i] == b' ' {
                    i += 1;
                }
            }
        }
        if c.radius < 0.0 {
            return Err(ErrorCode::NOMEM);
        }
        c.set_boxes();
        c.mx_area = 200.0 * 200.0;
        p.user = Some(Box::new(c));
    }
    let c = p
        .user
        .as_ref()
        .and_then(|u| u.downcast_ref::<Circle>())
        .ok_or(ErrorCode::ERROR)?
        .clone();
    let mut n_within = c.corners_within(xmin, xmax, ymin, ymax);
    if n_within == 0 && c.covers(xmin, xmax, ymin, ymax) {
        n_within = 1;
    }
    match c.e_score_type {
        1 => p.r_score = f64::from(p.i_level),
        2 => p.r_score = 100.0 - f64::from(p.i_level),
        3 => {
            if p.i_level == 1 {
                p.r_score = 1.0 - (xmax - xmin) * (ymax - ymin) / c.mx_area;
                if p.r_score < 0.01 {
                    p.r_score = 0.01;
                }
            } else {
                p.r_score = 0.0;
            }
        }
        4 => {
            p.r_score = f64::from(p.i_level);
            if p.i_rowid & 1 != 0 {
                n_within = 0;
            }
        }
        _ => {
            p.r_score = 100.0 - f64::from(p.i_level);
            if p.i_rowid & 1 != 0 {
                n_within = 0;
            }
        }
    }
    p.e_within = if n_within == 0 {
        NOT_WITHIN
    } else if n_within >= 4 {
        FULLY_WITHIN
    } else {
        PARTLY_WITHIN
    };
    Ok(())
}

/// `bfs_query_func`
fn bfs_query(_db: &mut Connection, p: &mut RtreeQueryInfo) -> Result<(), ErrorCode> {
    if p.params.len() != 4 {
        return Err(ErrorCode::ERROR);
    }
    let (x0, x1, y0, y1) = (p.coords[0], p.coords[1], p.coords[2], p.coords[3]);
    let (bx0, bx1, by0, by1) = (p.params[0], p.params[1], p.params[2], p.params[3]);
    p.r_score = 100.0 - f64::from(p.i_level);
    p.e_within = if p.e_parent_within == FULLY_WITHIN
        || (x0 >= bx0 && x1 <= bx1 && y0 >= by0 && y1 <= by1)
    {
        FULLY_WITHIN
    } else if x1 >= bx0 && x0 <= bx1 && y1 >= by0 && y0 <= by1 {
        PARTLY_WITHIN
    } else {
        NOT_WITHIN
    };
    Ok(())
}

/// `Cube`
#[derive(Debug, Clone)]
struct Cube {
    x: f64,
    y: f64,
    z: f64,
    width: f64,
    height: f64,
    depth: f64,
}

/// `cube_geom`
fn cube_geom(_db: &mut Connection, p: &mut RtreeQueryInfo, a: &[f64]) -> Result<bool, ErrorCode> {
    if p.user.is_none() {
        let q = &p.params;
        if q.len() != 6 || a.len() != 6 || q[3] <= 0.0 || q[4] <= 0.0 || q[5] <= 0.0 {
            return Err(ErrorCode::ERROR);
        }
        p.user = Some(Box::new(Cube {
            x: q[0],
            y: q[1],
            z: q[2],
            width: q[3],
            height: q[4],
            depth: q[5],
        }));
    }
    let c = p
        .user
        .as_ref()
        .and_then(|u| u.downcast_ref::<Cube>())
        .ok_or(ErrorCode::ERROR)?;
    Ok(a[0] <= c.x + c.width
        && a[1] >= c.x
        && a[2] <= c.y + c.height
        && a[3] >= c.y
        && a[4] <= c.z + c.depth
        && a[5] >= c.z)
}

/// "rtreegeom DB cube|circle": the registrations; the result code.
pub(crate) fn register(db: &mut Connection, which: &[u8]) -> ErrorCode {
    if which == b"cube" {
        return db.rtree_geometry_callback("cube", Arc::new(cube_geom));
    }
    let mut rc = db.rtree_geometry_callback("circle", Arc::new(circle_geom));
    if rc == ErrorCode::OK {
        rc = db.rtree_query_callback("Qcircle", Arc::new(circle_query));
    }
    if rc == ErrorCode::OK {
        rc = db.rtree_query_callback("breadthfirstsearch", Arc::new(bfs_query));
    }
    rc
}
