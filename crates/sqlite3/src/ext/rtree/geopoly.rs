//! Geopoly (`ext/rtree/geopoly.c`): polygons stored in an r-tree, and the
//! SQL functions on them.
//!
//! C compiles it in with `SQLITE_ENABLE_GEOPOLY`; here [`init`] registers
//! the `geopoly` module and the `geopoly_*` functions on a connection
//! (`sqlite3_geopoly_init`).  The table is an r-tree of two dimensions
//! whose first auxiliary column, `_shape`, holds the polygon, so the
//! cursor and table code is the r-tree's, with the methods that differ
//! here.
//!
//! A polygon in binary form is a 4-byte header (a byte that says the
//! byte order of the coordinates, then the number of vertices in three
//! big-endian bytes) and an `f32` X and Y per vertex.

use std::sync::Arc;

use super::{
    lock, ok, read_int64, verr, Cell, Constraint, Cursor, Rtree, RtreeVtab, PARTLY_WITHIN,
    RTREE_COORD_REAL32, RTREE_GE, RTREE_LE, RTREE_MAX_AUX_COLUMN,
};
use crate::connection::Connection;
use crate::error::ErrorCode;
use crate::printf::{mprintf_internal, Arg};
use crate::sql::callback;
use crate::vdbe::func::{AggregateFunction, FuncContext, FuncImpl};
use crate::vdbe::mem::datatype;
use crate::vdbe::Mem;
use crate::vtab::{constraint_op, scan_flag, IndexInfo, Module, VTab, VtabError, VtabResult};

/// The first header byte of a polygon in this machine's byte order (C's
/// `*(unsigned char*)&x` with `x = 1`).
const NATIVE: u8 = if cfg!(target_endian = "little") { 1 } else { 0 };

/// `GeoPoly`: a polygon.
#[derive(Debug, Clone)]
pub(super) struct GeoPoly {
    hdr: [u8; 4],
    /// X and Y of each vertex.
    a: Vec<f32>,
}

impl GeoPoly {
    fn new(a: Vec<f32>) -> GeoPoly {
        let n = a.len() / 2;
        GeoPoly {
            hdr: [
                NATIVE,
                ((n >> 16) & 0xff) as u8,
                ((n >> 8) & 0xff) as u8,
                (n & 0xff) as u8,
            ],
            a,
        }
    }

    fn n(&self) -> usize {
        self.a.len() / 2
    }

    fn x(&self, i: usize) -> f32 {
        self.a[2 * i]
    }

    fn y(&self, i: usize) -> f32 {
        self.a[2 * i + 1]
    }

    /// The binary form.
    fn blob(&self) -> Vec<u8> {
        let mut v = self.hdr.to_vec();
        for f in &self.a {
            v.extend_from_slice(&f.to_ne_bytes());
        }
        v
    }
}

/// The byte at `i`, or 0 past the end (C's NUL terminator).
fn at(z: &[u8], i: isize) -> u8 {
    if i < 0 {
        0
    } else {
        z.get(i as usize).copied().unwrap_or(0)
    }
}

/// `fast_isspace`
fn is_space(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\n' | b'\r')
}

/// `GeoParse`
struct GeoParse<'a> {
    z: &'a [u8],
    pos: usize,
}

impl GeoParse<'_> {
    fn cur(&self, k: isize) -> u8 {
        at(self.z, self.pos as isize + k)
    }

    /// `geopolySkipSpace`
    fn skip_space(&mut self) -> u8 {
        while is_space(self.cur(0)) {
            self.pos += 1;
        }
        self.cur(0)
    }

    /// `geopolyParseNumber`: 1 for a number (its value), 0 for none, and
    /// -1 (as true as 1 to the caller, but with nothing read) for a second
    /// exponent.
    fn parse_number(&mut self) -> (i32, f32) {
        let mut c = self.skip_space();
        let z = |k: isize| self.cur(k);
        let mut j: isize = 0;
        let mut seen_dp = false;
        let mut seen_e = false;
        if c == b'-' {
            j = 1;
            c = z(j);
        }
        if c == b'0' && z(j + 1).is_ascii_digit() {
            return (0, 0.0);
        }
        loop {
            c = z(j);
            if c.is_ascii_digit() {
                j += 1;
                continue;
            }
            if c == b'.' {
                if z(j - 1) == b'-' || seen_dp {
                    return (0, 0.0);
                }
                seen_dp = true;
                j += 1;
                continue;
            }
            if c == b'e' || c == b'E' {
                if z(j - 1) < b'0' {
                    return (0, 0.0);
                }
                if seen_e {
                    return (-1, 0.0);
                }
                seen_dp = true;
                seen_e = true;
                c = z(j + 1);
                if c == b'+' || c == b'-' {
                    j += 1;
                    c = z(j + 1);
                }
                if !c.is_ascii_digit() {
                    return (0, 0.0);
                }
                j += 1;
                continue;
            }
            break;
        }
        if z(j - 1) < b'0' {
            return (0, 0.0);
        }
        let rest = &self.z[self.pos..];
        let end = rest.iter().position(|&b| b == 0).unwrap_or(rest.len());
        let v = crate::util::num::atof(&rest[..end]).value as f32;
        self.pos += j as usize;
        (1, v)
    }
}

/// `geopolyParseJson`: the polygon, or none with the result code (none
/// with `SQLITE_OK` for text that does not start with `[`, as C).
fn parse_json(z: &[u8]) -> (Option<GeoPoly>, ErrorCode) {
    let mut s = GeoParse { z, pos: 0 };
    let mut a: Vec<f32> = Vec::new();
    let mut n_vertex = 0usize;
    if s.skip_space() != b'[' {
        return (None, ErrorCode::OK);
    }
    s.pos += 1;
    while s.skip_space() == b'[' {
        let mut ii = 0;
        s.pos += 1;
        if a.len() < (n_vertex + 1) * 2 {
            a.resize((n_vertex + 1) * 2, 0.0);
        }
        loop {
            let (r, v) = s.parse_number();
            if r == 0 {
                break;
            }
            if ii <= 1 && r == 1 {
                a[n_vertex * 2 + ii] = v;
            }
            ii += 1;
            if ii == 2 {
                n_vertex += 1;
            }
            let c = s.skip_space();
            s.pos += 1;
            if c == b',' {
                if a.len() < (n_vertex + 1) * 2 {
                    a.resize((n_vertex + 1) * 2, 0.0);
                }
                continue;
            }
            if c == b']' && ii >= 2 {
                break;
            }
            return (None, ErrorCode::ERROR);
        }
        if s.skip_space() == b',' {
            s.pos += 1;
            continue;
        }
        break;
    }
    if s.skip_space() == b']'
        && (4..16_777_216).contains(&n_vertex)
        && a[0] == a[n_vertex * 2 - 2]
        && a[1] == a[n_vertex * 2 - 1]
        && {
            s.pos += 1;
            s.skip_space() == 0
        }
    {
        a.truncate((n_vertex - 1) * 2);
        return (Some(GeoPoly::new(a)), ErrorCode::OK);
    }
    (None, ErrorCode::ERROR)
}

/// `geopolyFuncParam`: the polygon of a blob or JSON text.  Without one,
/// the code says why (`SQLITE_OK` for a blob that is not a polygon).
fn func_param(v: &Mem) -> (Option<GeoPoly>, ErrorCode) {
    let ty = v.value_type();
    if ty == datatype::BLOB {
        let mut m = v.clone();
        let a = m.value_blob().unwrap_or(&[]);
        if a.len() >= 4 + 6 * 4 {
            let n_vertex = (usize::from(a[1]) << 16) + (usize::from(a[2]) << 8) + usize::from(a[3]);
            if (a[0] == 0 || a[0] == 1) && n_vertex * 2 * 4 + 4 == a.len() {
                let swap = a[0] != NATIVE;
                let coords = a[4..]
                    .chunks_exact(4)
                    .map(|c| {
                        let b = [c[0], c[1], c[2], c[3]];
                        if swap {
                            f32::from_bits(u32::from_ne_bytes(b).swap_bytes())
                        } else {
                            f32::from_ne_bytes(b)
                        }
                    })
                    .collect();
                let mut p = GeoPoly::new(coords);
                p.hdr = [a[0] ^ u8::from(swap), a[1], a[2], a[3]];
                return (Some(p), ErrorCode::OK);
            }
        }
        if a.len() >= 4 + 6 * 4 {
            return (None, ErrorCode::OK);
        }
        (None, ErrorCode::ERROR)
    } else if ty == datatype::TEXT {
        let mut m = v.clone();
        let z = m
            .value_text(crate::utf::Encoding::Utf8)
            .map(<[u8]>::to_vec)
            .unwrap_or_default();
        parse_json(&z)
    } else {
        (None, ErrorCode::ERROR)
    }
}

fn param(a: &Mem) -> Option<GeoPoly> {
    func_param(a).0
}

// ---------------------------------------------------------------------------
// SQL functions
// ---------------------------------------------------------------------------

/// `geopoly_blob(P)`
fn blob_func(ctx: &mut FuncContext<'_>, a: &mut [Mem]) {
    if let Some(p) = param(&a[0]) {
        ctx.result_blob(&p.blob());
    }
}

fn g(f: &[u8], args: &[Arg<'_>]) -> Vec<u8> {
    mprintf_internal(i64::MAX, f, args).unwrap_or_default()
}

/// `geopoly_json(P)`
fn json_func(ctx: &mut FuncContext<'_>, a: &mut [Mem]) {
    if let Some(p) = param(&a[0]) {
        let mut x = b"[".to_vec();
        for i in 0..p.n() {
            x.extend(g(
                b"[%!g,%!g],",
                &[
                    Arg::Double(f64::from(p.x(i))),
                    Arg::Double(f64::from(p.y(i))),
                ],
            ));
        }
        x.extend(g(
            b"[%!g,%!g]]",
            &[
                Arg::Double(f64::from(p.x(0))),
                Arg::Double(f64::from(p.y(0))),
            ],
        ));
        ctx.result_text(&x);
    }
}

/// `geopoly_svg(P, ...)`
fn svg_func(ctx: &mut FuncContext<'_>, a: &mut [Mem]) {
    if a.is_empty() {
        return;
    }
    if let Some(p) = param(&a[0]) {
        let mut x = b"<polyline points=".to_vec();
        let mut sep = b'\'';
        for i in 0..p.n() {
            x.push(sep);
            x.extend(g(
                b"%g,%g",
                &[
                    Arg::Double(f64::from(p.x(i))),
                    Arg::Double(f64::from(p.y(i))),
                ],
            ));
            sep = b' ';
        }
        x.extend(g(
            b" %g,%g'",
            &[
                Arg::Double(f64::from(p.x(0))),
                Arg::Double(f64::from(p.y(0))),
            ],
        ));
        for v in a.iter_mut().skip(1) {
            if let Some(z) = v.value_text(crate::utf::Encoding::Utf8) {
                if !z.is_empty() {
                    x.push(b' ');
                    x.extend_from_slice(z);
                }
            }
        }
        x.extend_from_slice(b"></polyline>");
        ctx.result_text(&x);
    }
}

/// `geopoly_xform(P, A, B, C, D, E, F)`
fn xform_func(ctx: &mut FuncContext<'_>, a: &mut [Mem]) {
    let p = param(&a[0]);
    let m: Vec<f64> = a[1..7].iter().map(Mem::real_value).collect();
    if let Some(mut p) = p {
        for ii in 0..p.n() {
            let (x0, y0) = (f64::from(p.x(ii)), f64::from(p.y(ii)));
            p.a[2 * ii] = (m[0] * x0 + m[1] * y0 + m[4]) as f32;
            p.a[2 * ii + 1] = (m[2] * x0 + m[3] * y0 + m[5]) as f32;
        }
        ctx.result_blob(&p.blob());
    }
}

/// `geopolyArea`: C subtracts and multiplies the `float` coordinates in
/// `float`, then halves in `double`.
fn area(p: &GeoPoly) -> f64 {
    let mut r = 0.0;
    let n = p.n();
    for ii in 0..n - 1 {
        r += f64::from((p.x(ii) - p.x(ii + 1)) * (p.y(ii) + p.y(ii + 1))) * 0.5;
    }
    r += f64::from((p.x(n - 1) - p.x(0)) * (p.y(n - 1) + p.y(0))) * 0.5;
    r
}

/// `geopoly_area(P)`
fn area_func(ctx: &mut FuncContext<'_>, a: &mut [Mem]) {
    if let Some(p) = param(&a[0]) {
        ctx.result_double(area(&p));
    }
}

/// `geopoly_ccw(P)`
fn ccw_func(ctx: &mut FuncContext<'_>, a: &mut [Mem]) {
    if let Some(mut p) = param(&a[0]) {
        if area(&p) < 0.0 {
            let (mut ii, mut jj) = (1, p.n() - 1);
            while ii < jj {
                p.a.swap(2 * ii, 2 * jj);
                p.a.swap(2 * ii + 1, 2 * jj + 1);
                ii += 1;
                jj -= 1;
            }
        }
        ctx.result_blob(&p.blob());
    }
}

const GEOPOLY_PI: f64 = std::f64::consts::PI;

/// `geopolySine`: an approximation, which `geopoly_regular()` results
/// depend on.
fn sine(mut r: f64) -> f64 {
    if r >= 1.5 * GEOPOLY_PI {
        r -= 2.0 * GEOPOLY_PI;
    }
    if r >= 0.5 * GEOPOLY_PI {
        -sine(r - GEOPOLY_PI)
    } else {
        let r2 = r * r;
        let r3 = r2 * r;
        let r5 = r3 * r2;
        0.999_694_9 * r - 0.165_670_0 * r3 + 0.007_513_4 * r5
    }
}

/// `geopoly_regular(X, Y, R, N)`
fn regular_func(ctx: &mut FuncContext<'_>, a: &mut [Mem]) {
    let (x, y, r) = (a[0].real_value(), a[1].real_value(), a[2].real_value());
    let mut n = a[3].int_value();
    if n < 3 || r <= 0.0 || r >= 1e300 {
        return;
    }
    n = n.min(1000);
    let mut v = Vec::with_capacity(2 * n as usize);
    for i in 0..n {
        let angle = 2.0 * GEOPOLY_PI * i as f64 / n as f64;
        v.push((x - r * sine(angle - 0.5 * GEOPOLY_PI)) as f32);
        v.push((y + r * sine(angle)) as f32);
    }
    ctx.result_blob(&GeoPoly::new(v).blob());
}

/// The bounding box of `geopolyBBox` as (minX, maxX, minY, maxY), or
/// none, with C's result code.
fn bbox_coords(v: &Mem) -> (Option<[f32; 4]>, ErrorCode) {
    let (p, rc) = func_param(v);
    let Some(p) = p else {
        return (None, rc);
    };
    let (mut mn_x, mut mx_x, mut mn_y, mut mx_y) = (p.x(0), p.x(0), p.y(0), p.y(0));
    for ii in 1..p.n() {
        let r = f64::from(p.x(ii));
        if r < f64::from(mn_x) {
            mn_x = r as f32;
        } else if r > f64::from(mx_x) {
            mx_x = r as f32;
        }
        let r = f64::from(p.y(ii));
        if r < f64::from(mn_y) {
            mn_y = r as f32;
        } else if r > f64::from(mx_y) {
            mx_y = r as f32;
        }
    }
    (Some([mn_x, mx_x, mn_y, mx_y]), ErrorCode::OK)
}

/// The polygon of a bounding box (the `geopolyBboxFill` half).
fn bbox_poly(c: [f32; 4]) -> GeoPoly {
    let [mn_x, mx_x, mn_y, mx_y] = c;
    GeoPoly::new(vec![mn_x, mn_y, mx_x, mn_y, mx_x, mx_y, mn_x, mx_y])
}

/// `geopoly_bbox(P)`
fn bbox_func(ctx: &mut FuncContext<'_>, a: &mut [Mem]) {
    if let (Some(c), _) = bbox_coords(&a[0]) {
        ctx.result_blob(&bbox_poly(c).blob());
    }
}

/// `GeoBBox`
#[derive(Debug, Clone, Default)]
struct GeoBBox {
    is_init: bool,
    a: [f32; 4],
}

/// `geopoly_group_bbox(P)`
struct GroupBBox;

impl AggregateFunction for GroupBBox {
    /// `geopolyBBoxStep`
    fn step(&self, ctx: &mut FuncContext<'_>, args: &mut [Mem]) {
        let (c, rc) = bbox_coords(&args[0]);
        if rc == ErrorCode::OK {
            let a = c.unwrap_or_default();
            let b = ctx.aggregate_context::<GeoBBox>();
            if !b.is_init {
                b.is_init = true;
                b.a = a;
            } else {
                if a[0] < b.a[0] {
                    b.a[0] = a[0];
                }
                if a[1] > b.a[1] {
                    b.a[1] = a[1];
                }
                if a[2] < b.a[2] {
                    b.a[2] = a[2];
                }
                if a[3] > b.a[3] {
                    b.a[3] = a[3];
                }
            }
        }
    }

    /// `geopolyBBoxFinal`
    fn finalize(&self, ctx: &mut FuncContext<'_>) {
        let Some(b) = ctx.existing_aggregate_context::<GeoBBox>() else {
            return;
        };
        let a = b.a;
        ctx.result_blob(&bbox_poly(a).blob());
    }
}

/// `pointBeneathLine`: 0 if (x0, y0) is not beneath the line, 1 if it
/// is, 2 if it is on it.
fn point_beneath_line(x0: f64, y0: f64, x1: f64, y1: f64, x2: f64, y2: f64) -> i32 {
    if x0 == x1 && y0 == y1 {
        return 2;
    }
    if x1 < x2 {
        if x0 <= x1 || x0 > x2 {
            return 0;
        }
    } else if x1 > x2 {
        if x0 <= x2 || x0 > x1 {
            return 0;
        }
    } else {
        if x0 != x1 {
            return 0;
        }
        if y0 < y1 && y0 < y2 {
            return 0;
        }
        if y0 > y1 && y0 > y2 {
            return 0;
        }
        return 2;
    }
    let y = y1 + (y2 - y1) * (x0 - x1) / (x2 - x1);
    if y0 == y {
        2
    } else if y0 < y {
        1
    } else {
        0
    }
}

/// `geopoly_contains_point(P, X, Y)`
fn contains_point_func(ctx: &mut FuncContext<'_>, a: &mut [Mem]) {
    let p = param(&a[0]);
    let (x0, y0) = (a[1].real_value(), a[2].real_value());
    let Some(p) = p else {
        return;
    };
    let (xf, yf) = (|i| f64::from(p.x(i)), |i| f64::from(p.y(i)));
    let mut v = 0;
    let mut cnt = 0;
    let mut ii = 0;
    while ii < p.n() - 1 {
        v = point_beneath_line(x0, y0, xf(ii), yf(ii), xf(ii + 1), yf(ii + 1));
        if v == 2 {
            break;
        }
        cnt += v;
        ii += 1;
    }
    if v != 2 {
        v = point_beneath_line(x0, y0, xf(ii), yf(ii), xf(0), yf(0));
    }
    ctx.result_int(if v == 2 {
        1
    } else if (v + cnt) & 1 == 0 {
        0
    } else {
        2
    });
}

/// `geopoly_within(P1, P2)`
fn within_func(ctx: &mut FuncContext<'_>, a: &mut [Mem]) {
    if let (Some(p1), Some(p2)) = (param(&a[0]), param(&a[1])) {
        let x = overlap(&p1, &p2);
        ctx.result_int(match x {
            2 => 1,
            4 => 2,
            _ => 0,
        });
    }
}

/// `geopoly_overlap(P1, P2)`
fn overlap_func(ctx: &mut FuncContext<'_>, a: &mut [Mem]) {
    if let (Some(p1), Some(p2)) = (param(&a[0]), param(&a[1])) {
        ctx.result_int(i64::from(overlap(&p1, &p2)));
    }
}

/// `geopoly_debug(X)`: sets a flag only a debugging build looks at.
fn debug_func(_ctx: &mut FuncContext<'_>, _a: &mut [Mem]) {}

// ---------------------------------------------------------------------------
// Overlap: a sweep from left to right
// ---------------------------------------------------------------------------

/// `GeoEvent`
#[derive(Debug, Clone, Copy)]
struct Event {
    x: f64,
    e_type: i32,
    seg: usize,
    next: Option<usize>,
}

/// `GeoSegment`
#[derive(Debug, Clone, Copy)]
struct Segment {
    c: f64,
    b: f64,
    y: f64,
    y0: f32,
    side: u8,
    next: Option<usize>,
}

/// `GeoOverlap`
#[derive(Default)]
struct Overlap {
    events: Vec<Event>,
    segs: Vec<Segment>,
}

impl Overlap {
    /// `geopolyAddOneSegment`
    fn add_one(&mut self, mut x0: f32, mut y0: f32, mut x1: f32, mut y1: f32, side: u8) {
        if x0 == x1 {
            return;
        }
        if x0 > x1 {
            std::mem::swap(&mut x0, &mut x1);
            std::mem::swap(&mut y0, &mut y1);
        }
        let c = f64::from((y1 - y0) / (x1 - x0));
        let seg = self.segs.len();
        self.segs.push(Segment {
            c,
            b: f64::from(y1) - f64::from(x1) * c,
            y: 0.0,
            y0,
            side,
            next: None,
        });
        for (x, e_type) in [(x0, 0), (x1, 1)] {
            self.events.push(Event {
                x: f64::from(x),
                e_type,
                seg,
                next: None,
            });
        }
    }

    /// `geopolyAddSegments`
    fn add(&mut self, p: &GeoPoly, side: u8) {
        let n = p.n();
        for i in 0..n - 1 {
            self.add_one(p.x(i), p.y(i), p.x(i + 1), p.y(i + 1), side);
        }
        self.add_one(p.x(n - 1), p.y(n - 1), p.x(0), p.y(0), side);
    }

    /// `geopolyEventMerge`
    fn event_merge(&mut self, mut l: Option<usize>, mut r: Option<usize>) -> Option<usize> {
        let mut head = None;
        let mut last: Option<usize> = None;
        let mut link = |s: &mut Self, last: &mut Option<usize>, e: usize| {
            match *last {
                None => head = Some(e),
                Some(k) => s.events[k].next = Some(e),
            }
            *last = Some(e);
        };
        while let (Some(ri), Some(li)) = (r, l) {
            if self.events[ri].x <= self.events[li].x {
                r = self.events[ri].next;
                link(self, &mut last, ri);
            } else {
                l = self.events[li].next;
                link(self, &mut last, li);
            }
        }
        let rest = if r.is_some() { r } else { l };
        match last {
            None => rest,
            Some(k) => {
                self.events[k].next = rest;
                head
            }
        }
    }

    /// `geopolySortEventsByX`
    fn sort_events(&mut self) -> Option<usize> {
        let mut a: [Option<usize>; 50] = [None; 50];
        let mut mx = 0;
        for i in 0..self.events.len() {
            self.events[i].next = None;
            let mut p = Some(i);
            let mut j = 0;
            while j < mx && a[j].is_some() {
                p = self.event_merge(a[j], p);
                a[j] = None;
                j += 1;
            }
            a[j] = p;
            if j >= mx {
                mx = j + 1;
            }
        }
        let mut p = None;
        for x in a.iter().take(mx) {
            p = self.event_merge(*x, p);
        }
        p
    }

    /// `geopolySegmentMerge`
    fn seg_merge(&mut self, mut l: Option<usize>, mut r: Option<usize>) -> Option<usize> {
        let mut head = None;
        let mut last: Option<usize> = None;
        while let (Some(ri), Some(li)) = (r, l) {
            let mut d = self.segs[ri].y - self.segs[li].y;
            if d == 0.0 {
                d = self.segs[ri].c - self.segs[li].c;
            }
            let e = if d < 0.0 {
                r = self.segs[ri].next;
                ri
            } else {
                l = self.segs[li].next;
                li
            };
            match last {
                None => head = Some(e),
                Some(k) => self.segs[k].next = Some(e),
            }
            last = Some(e);
        }
        let rest = if r.is_some() { r } else { l };
        match last {
            None => rest,
            Some(k) => {
                self.segs[k].next = rest;
                head
            }
        }
    }

    /// `geopolySortSegmentsByYAndC`
    fn sort_segs(&mut self, mut list: Option<usize>) -> Option<usize> {
        let mut a: [Option<usize>; 50] = [None; 50];
        let mut mx = 0;
        while let Some(p0) = list {
            list = self.segs[p0].next;
            self.segs[p0].next = None;
            let mut p = Some(p0);
            let mut i = 0;
            while i < mx && a[i].is_some() {
                p = self.seg_merge(a[i], p);
                a[i] = None;
                i += 1;
            }
            a[i] = p;
            if i >= mx {
                mx = i + 1;
            }
        }
        let mut p = None;
        for x in a.iter().take(mx) {
            p = self.seg_merge(*x, p);
        }
        p
    }
}

/// `geopolyOverlap`: 0 if the polygons are disjoint, 1 if they overlap,
/// 2 if `p1` is inside `p2`, 3 if `p2` is inside `p1`, 4 if they are the
/// same.
fn overlap(p1: &GeoPoly, p2: &GeoPoly) -> i32 {
    let mut p = Overlap::default();
    p.add(p1, 1);
    p.add(p2, 2);
    let mut this = p.sort_events();
    let mut r_x = match this {
        Some(e) if p.events[e].x == 0.0 => -1.0,
        _ => 0.0,
    };
    let mut a_overlap = [false; 4];
    let mut active: Option<usize> = None;
    let mut need_sort = false;
    while let Some(ev) = this {
        if p.events[ev].x != r_x {
            r_x = p.events[ev].x;
            if need_sort {
                active = p.sort_segs(active);
                need_sort = false;
            }
            let mut prev: Option<usize> = None;
            let mut i_mask = 0usize;
            let mut s = active;
            while let Some(si) = s {
                if let Some(pi) = prev {
                    if p.segs[pi].y != p.segs[si].y {
                        a_overlap[i_mask] = true;
                    }
                }
                i_mask ^= usize::from(p.segs[si].side);
                prev = Some(si);
                s = p.segs[si].next;
            }
            prev = None;
            let mut s = active;
            while let Some(si) = s {
                let y = p.segs[si].c * r_x + p.segs[si].b;
                p.segs[si].y = y;
                if let Some(pi) = prev {
                    if p.segs[pi].y > p.segs[si].y && p.segs[pi].side != p.segs[si].side {
                        return 1;
                    } else if p.segs[pi].y != p.segs[si].y {
                        a_overlap[i_mask] = true;
                    }
                }
                i_mask ^= usize::from(p.segs[si].side);
                prev = Some(si);
                s = p.segs[si].next;
            }
        }
        let e = p.events[ev];
        if e.e_type == 0 {
            let si = e.seg;
            p.segs[si].y = f64::from(p.segs[si].y0);
            p.segs[si].next = active;
            active = Some(si);
            need_sort = true;
        } else if active == Some(e.seg) {
            active = active.and_then(|a| p.segs[a].next);
        } else {
            let mut s = active;
            while let Some(si) = s {
                if p.segs[si].next == Some(e.seg) {
                    p.segs[si].next = p.segs[e.seg].next;
                    break;
                }
                s = p.segs[si].next;
            }
        }
        this = p.events[ev].next;
    }
    if !a_overlap[3] {
        0
    } else if a_overlap[1] && !a_overlap[2] {
        3
    } else if !a_overlap[1] && a_overlap[2] {
        2
    } else if !a_overlap[1] && !a_overlap[2] {
        4
    } else {
        1
    }
}

// ---------------------------------------------------------------------------
// The virtual table
// ---------------------------------------------------------------------------

/// `geopolyModule`
#[derive(Debug)]
struct GeopolyModule;

impl Module for GeopolyModule {
    fn connect(&self, db: &mut Connection, args: &[Vec<u8>]) -> VtabResult<Box<dyn VTab>> {
        geopoly_init(db, args, false)
    }

    fn create(&self, db: &mut Connection, args: &[Vec<u8>]) -> VtabResult<Box<dyn VTab>> {
        geopoly_init(db, args, true)
    }

    /// `rtreeShadowName`
    fn shadow_name(&self, suffix: &[u8]) -> Option<bool> {
        Some(
            [&b"node"[..], b"parent", b"rowid"]
                .iter()
                .any(|n| crate::util::strings::str_icmp(suffix, n) == 0),
        )
    }
}

/// `geopolyInit`
fn geopoly_init(
    db: &mut Connection,
    argv: &[Vec<u8>],
    is_create: bool,
) -> VtabResult<Box<dyn VTab>> {
    if argv.len() >= RTREE_MAX_AUX_COLUMN + 4 {
        return Err(VtabError::error("Too many columns for a geopoly table"));
    }
    db.vtab_config(crate::vtab::config::CONSTRAINT_SUPPORT, 1);
    db.vtab_config(crate::vtab::config::INNOCUOUS, 0);
    let mut t = Rtree::new(RTREE_COORD_REAL32, &argv[1], &argv[2]);
    t.n_dim = 2;
    t.n_dim2 = 4;
    let mut sql = b"CREATE TABLE x(_shape".to_vec();
    t.n_aux = 1;
    t.n_aux_not_null = 1;
    for a in &argv[3..] {
        t.n_aux += 1;
        sql.push(b',');
        sql.extend_from_slice(a);
    }
    sql.extend_from_slice(b");");
    let rc = db.declare_vtab(&String::from_utf8_lossy(&sql));
    if rc != ErrorCode::OK {
        return Err(VtabError::new(rc, db.errmsg()));
    }
    t.n_bytes_per_cell = 8 + usize::from(t.n_dim2) * 4;
    super::finish_init(db, t, &argv[1], &argv[2], is_create, true)
}

/// `geopolyBestIndex`
pub(super) fn best_index(p: &mut IndexInfo) {
    let mut i_rowid = None;
    let mut i_func = None;
    let mut idx_num = 0;
    for (ii, c) in p.constraints.iter().enumerate() {
        if !c.usable {
            continue;
        }
        if c.i_column < 0 && c.op == constraint_op::EQ {
            i_rowid = Some(ii);
            break;
        }
        if c.i_column == 0 && c.op >= constraint_op::FUNCTION {
            i_func = Some(ii);
            idx_num = i32::from(c.op - constraint_op::FUNCTION) + 2;
        }
    }
    if let Some(ii) = i_rowid {
        p.idx_num = 1;
        p.idx_str = Some(b"rowid".to_vec());
        p.usage[ii].argv_index = 1;
        p.usage[ii].omit = true;
        p.estimated_cost = 30.0;
        p.estimated_rows = 1;
        p.idx_flags = scan_flag::UNIQUE;
        return;
    }
    if let Some(ii) = i_func {
        p.idx_num = idx_num;
        p.idx_str = Some(b"rtree".to_vec());
        p.usage[ii].argv_index = 1;
        p.usage[ii].omit = false;
        p.estimated_cost = 300.0;
        p.estimated_rows = 10;
        return;
    }
    p.idx_num = 4;
    p.idx_str = Some(b"fullscan".to_vec());
    p.estimated_cost = 3_000_000.0;
    p.estimated_rows = 100_000;
}

/// `geopolyFindFunction`
pub(super) fn find_function(_n_arg: i32, name: &[u8]) -> Option<(i32, FuncImpl)> {
    let f = i32::from(constraint_op::FUNCTION);
    if crate::util::strings::str_icmp(name, b"geopoly_overlap") == 0 {
        return Some((f, FuncImpl::Scalar(Arc::new(overlap_func))));
    }
    if crate::util::strings::str_icmp(name, b"geopoly_within") == 0 {
        return Some((f + 1, FuncImpl::Scalar(Arc::new(within_func))));
    }
    None
}

impl Cursor {
    /// `geopolyFilter`
    pub(super) fn geopoly_filter(
        &mut self,
        db: &mut Connection,
        idx_num: i32,
        args: &mut [Mem],
    ) -> VtabResult<()> {
        let tree = self.tree.clone();
        let mut t = lock(&tree);
        let t = &mut *t;
        self.reset(t, db);
        self.i_strategy = idx_num;
        let mut rc = ErrorCode::OK;
        let mut root = None;
        if idx_num == 1 {
            let i_rowid = args[0].int_value();
            match t.find_leaf_node(db, i_rowid) {
                Ok(Some((leaf, i_node))) => {
                    let p = self.point_new(t, db, 0.0, 0);
                    self.a_node[0] = Some(leaf);
                    let i_cell = match t.node_rowid_index(leaf, i_rowid) {
                        Ok(c) => c,
                        Err(e) => {
                            rc = e;
                            0
                        }
                    };
                    let np = self.pt(p);
                    np.id = i_node;
                    np.e_within = PARTLY_WITHIN as u8;
                    np.i_cell = i_cell as u8;
                }
                Ok(None) => self.at_eof = true,
                Err(e) => {
                    rc = e;
                    self.at_eof = true;
                }
            }
        } else {
            match t.node_acquire(db, 1, None) {
                Ok(r) => root = Some(r),
                Err(e) => rc = e,
            }
            if rc == ErrorCode::OK && idx_num <= 3 {
                let (bb, rc2) = bbox_coords(&args[0]);
                if rc2 != ErrorCode::OK {
                    t.node_release(db, root);
                    return Err(verr(rc2));
                }
                let bb = bb.unwrap_or_default();
                let mk = |op, i_coord, v: f32| Constraint {
                    i_coord,
                    op,
                    r_value: f64::from(v),
                    cb: None,
                    info: None,
                };
                self.constraints = if idx_num == 2 {
                    vec![
                        mk(RTREE_LE, 0, bb[1]),
                        mk(RTREE_GE, 1, bb[0]),
                        mk(RTREE_LE, 2, bb[3]),
                        mk(RTREE_GE, 3, bb[2]),
                    ]
                } else {
                    vec![
                        mk(RTREE_GE, 0, bb[0]),
                        mk(RTREE_LE, 1, bb[1]),
                        mk(RTREE_GE, 2, bb[2]),
                        mk(RTREE_LE, 3, bb[3]),
                    ]
                };
            }
            if rc == ErrorCode::OK {
                let p = self.point_new(t, db, 0.0, (t.i_depth + 1) as u8);
                let np = self.pt(p);
                np.id = 1;
                np.i_cell = 0;
                np.e_within = PARTLY_WITHIN as u8;
                self.a_node[0] = root.take();
                if let Err(e) = self.step_to_leaf(t, db) {
                    rc = e;
                }
            }
        }
        t.node_release(db, root);
        ok(rc).map_err(verr)
    }

    /// `geopolyColumn`
    pub(super) fn geopoly_column(
        &mut self,
        db: &mut Connection,
        ctx: &mut FuncContext<'_>,
        i: i32,
    ) -> VtabResult<()> {
        let tree = self.tree.clone();
        let mut t = lock(&tree);
        let t = &mut *t;
        let Some(p) = self.first() else {
            return Ok(());
        };
        let node = self.node_of_first(t, db).map_err(verr)?;
        if i == 0 && ctx.vtab_nochange() {
            return Ok(());
        }
        if i <= i32::from(t.n_aux) {
            if !self.b_aux_valid {
                if self.read_aux.is_none() {
                    let sql = t.z_read_aux_sql.clone().unwrap_or_default();
                    match db.prepare_v3(&sql, 0) {
                        Ok((s, _)) => self.read_aux = s,
                        Err(rc) => return Err(verr(rc)),
                    }
                }
                let rid = read_int64(
                    &t.node(node).data[4 + t.n_bytes_per_cell * usize::from(self.pt(p).i_cell)..],
                );
                let s = self.read_aux.as_mut().expect("prepared");
                s.bind_int64(db, 1, rid);
                let rc = super::step(s, db);
                if rc == ErrorCode::ROW {
                    self.b_aux_valid = true;
                } else {
                    s.reset(db);
                    return if rc == ErrorCode::DONE {
                        Ok(())
                    } else {
                        Err(verr(rc))
                    };
                }
            }
            let s = self.read_aux.as_mut().expect("prepared");
            let v = s.column_value(db, i + 2);
            ctx.result_value(&v);
        }
        Ok(())
    }
}

impl RtreeVtab {
    /// `geopolyUpdate`
    pub(super) fn geopoly_update(&mut self, db: &mut Connection, a: &mut [Mem]) -> VtabResult<i64> {
        let tree = self.tree.clone();
        let mut t = lock(&tree);
        let t = &mut *t;
        if t.n_node_ref != 0 {
            return Err(verr(ErrorCode::LOCKED_VTAB));
        }
        let n_data = a.len();
        let old_valid = a[0].value_type() != datatype::NULL;
        let old_rowid = if old_valid { a[0].int_value() } else { 0 };
        let new_valid = n_data > 1 && a[1].value_type() != datatype::NULL;
        let new_rowid = if new_valid { a[1].int_value() } else { 0 };
        let mut cell = Cell {
            i_rowid: new_rowid,
            ..Default::default()
        };
        let mut coord_change = false;
        if n_data > 1 && (!old_valid || !a[2].nochange() || old_rowid != new_rowid) {
            let (bb, rc) = bbox_coords(&a[2]);
            if rc != ErrorCode::OK {
                return Err(if rc == ErrorCode::ERROR {
                    VtabError::error("_shape does not contain a valid polygon")
                } else {
                    verr(rc)
                });
            }
            for (k, v) in bb.unwrap_or_default().iter().enumerate() {
                cell.coord[k] = v.to_bits();
            }
            coord_change = true;
            if new_valid && (!old_valid || old_rowid != new_rowid) {
                let p = t.stmt(super::st::READ_ROWID);
                p.bind_int64(db, 1, cell.i_rowid);
                let steprc = super::step(p, db);
                let rc = p.reset(db);
                if steprc == ErrorCode::ROW {
                    if db.vtab_on_conflict() == 5 {
                        t.delete_rowid(db, cell.i_rowid).map_err(verr)?;
                    } else {
                        return Err(t.constraint_error(db, 0));
                    }
                } else {
                    ok(rc).map_err(verr)?;
                }
            }
        }
        if n_data == 1 || (coord_change && old_valid) {
            t.delete_rowid(db, old_rowid).map_err(verr)?;
        }
        if n_data > 1 && coord_change {
            if !new_valid {
                cell.i_rowid = t.new_rowid(db).map_err(verr)?;
            }
            let leaf = t.choose_leaf(db, &cell, 0).map_err(verr)?;
            let r = t.insert_cell(db, leaf, &cell, 0);
            let rc2 = t.node_release(db, Some(leaf));
            r.map_err(verr)?;
            ok(rc2).map_err(verr)?;
        }
        if n_data > 1 {
            let mut n_change = 0;
            let up = t.write_aux.as_mut().expect("prepared");
            up.bind_int64(db, 1, cell.i_rowid);
            if a[2].nochange() {
                up.bind_null(db, 2);
            } else {
                let mut bound = false;
                if a[2].value_type() == datatype::TEXT {
                    if let (Some(p), ErrorCode::OK) = func_param(&a[2]) {
                        up.bind_blob(db, 2, &p.blob());
                        bound = true;
                    }
                }
                if !bound {
                    up.bind_value(db, 2, &a[2]);
                }
                n_change = 1;
            }
            for jj in 1..n_data - 2 {
                n_change += 1;
                up.bind_value(db, jj as i32 + 2, &a[jj + 2]);
            }
            if n_change != 0 {
                super::step(up, db);
                ok(up.reset(db)).map_err(verr)?;
            }
        }
        Ok(cell.i_rowid)
    }
}

/// `SQLITE_UTF8`
const SQLITE_UTF8: u32 = 1;

/// `sqlite3_geopoly_init`: register the `geopoly` module and the
/// `geopoly_*` functions on `db`.
pub fn init(db: &mut Connection) -> ErrorCode {
    type F = fn(&mut FuncContext<'_>, &mut [Mem]);
    let funcs: [(F, i32, bool, &str); 12] = [
        (area_func, 1, true, "geopoly_area"),
        (blob_func, 1, true, "geopoly_blob"),
        (json_func, 1, true, "geopoly_json"),
        (svg_func, -1, true, "geopoly_svg"),
        (within_func, 2, true, "geopoly_within"),
        (contains_point_func, 3, true, "geopoly_contains_point"),
        (overlap_func, 2, true, "geopoly_overlap"),
        (debug_func, 1, false, "geopoly_debug"),
        (bbox_func, 1, true, "geopoly_bbox"),
        (xform_func, 7, true, "geopoly_xform"),
        (regular_func, 4, true, "geopoly_regular"),
        (ccw_func, 1, true, "geopoly_ccw"),
    ];
    let pure = SQLITE_UTF8 | callback::DETERMINISTIC | callback::INNOCUOUS;
    for (f, n, b_pure, name) in funcs {
        let flags = if b_pure {
            pure
        } else {
            SQLITE_UTF8 | callback::DIRECTONLY
        };
        if let Err(e) = db.create_function(name, n, flags, FuncImpl::Scalar(Arc::new(f)), false) {
            return e;
        }
    }
    if let Err(e) = db.create_function(
        "geopoly_group_bbox",
        1,
        pure,
        FuncImpl::Aggregate(Arc::new(GroupBBox)),
        false,
    ) {
        return e;
    }
    db.create_module("geopoly", Some(Arc::new(GeopolyModule)))
}
