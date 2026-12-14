//! The R*Tree virtual table (`ext/rtree/rtree.c`): the modules `rtree`
//! and `rtree_i32`, the SQL functions `rtreenode()`, `rtreedepth()` and
//! `rtreecheck()`, and the geometry and query callbacks
//! (`sqlite3_rtree_geometry_callback`, `sqlite3_rtree_query_callback`).
//!
//! C's build compiles this in with `SQLITE_ENABLE_RTREE`; here
//! [`init`] registers it on a connection (`sqlite3RtreeInit`).
//!
//! The table's state (C's `Rtree`) is shared by the table and its
//! cursors.  Its in-memory nodes live in an arena; C's pointers to them
//! (a node's parent, a cursor's node cache) are indices into it, with C's
//! reference counts.

use std::any::Any;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use crate::connection::Connection;
use crate::error::ErrorCode;
use crate::printf::{mprintf_internal, Arg};
use crate::vdbe::api::{prep, Statement};
use crate::vdbe::blob::Blob;
use crate::vdbe::exec::Step;
use crate::vdbe::func::{FuncContext, FuncImpl};
use crate::vdbe::mem::datatype;
use crate::vdbe::Mem;
pub mod geopoly;

use crate::vtab::{
    constraint_op, scan_flag, IndexInfo, Module, VTab, VTabCursor, VtabError, VtabResult,
};

/// `RTREE_MAX_DIMENSIONS`
const RTREE_MAX_DIMENSIONS: usize = 5;
/// `RTREE_MAX_AUX_COLUMN`
const RTREE_MAX_AUX_COLUMN: usize = 100;
/// `RTREE_DEFAULT_ROWEST`
const RTREE_DEFAULT_ROWEST: i64 = 1_048_576;
/// `RTREE_MIN_ROWEST`
const RTREE_MIN_ROWEST: i64 = 100;
/// `RTREE_MAXCELLS`
const RTREE_MAXCELLS: usize = 51;
/// `RTREE_MAX_DEPTH`
const RTREE_MAX_DEPTH: i32 = 40;
/// `RTREE_CACHE_SZ`
const RTREE_CACHE_SZ: usize = 5;

/// `RTREE_COORD_REAL32`
pub(crate) const RTREE_COORD_REAL32: u8 = 0;
/// `RTREE_COORD_INT32`
pub(crate) const RTREE_COORD_INT32: u8 = 1;

const RTREE_EQ: u8 = 0x41;
const RTREE_LE: u8 = 0x42;
const RTREE_LT: u8 = 0x43;
const RTREE_GE: u8 = 0x44;
const RTREE_GT: u8 = 0x45;
const RTREE_MATCH: u8 = 0x46;
const RTREE_QUERY: u8 = 0x47;
const RTREE_TRUE: u8 = 0x3f;
const RTREE_FALSE: u8 = 0x40;

/// `NOT_WITHIN`: the object is outside the region.
pub const NOT_WITHIN: i32 = 0;
/// `PARTLY_WITHIN`
pub const PARTLY_WITHIN: i32 = 1;
/// `FULLY_WITHIN`
pub const FULLY_WITHIN: i32 = 2;

// ---------------------------------------------------------------------------
// The public callback interface (sqlite3rtree.h)
// ---------------------------------------------------------------------------

/// `sqlite3_rtree_query_info` (and `sqlite3_rtree_geometry`, which is its
/// first fields): what a geometry or query callback is given.
pub struct RtreeQueryInfo {
    /// `aParam`: the arguments of the SQL function, as reals.
    pub params: Vec<f64>,
    /// `apSqlParam`: the arguments as SQL values.
    pub sql_params: Vec<Mem>,
    /// `pUser`: the callback's own data, kept across calls for a query.
    pub user: Option<Box<dyn Any + Send>>,
    /// `aCoord`: the coordinates of the cell being tested.
    pub coords: Vec<f64>,
    /// `anQueue`: the entries waiting at each level.
    pub an_queue: Vec<u32>,
    /// `nCoord`
    pub n_coord: i32,
    /// `iLevel`
    pub i_level: i32,
    /// `mxLevel`
    pub mx_level: i32,
    /// `iRowid`
    pub i_rowid: i64,
    /// `rParentScore`
    pub r_parent_score: f64,
    /// `eParentWithin`
    pub e_parent_within: i32,
    /// `eWithin` (set by the callback)
    pub e_within: i32,
    /// `rScore` (set by the callback)
    pub r_score: f64,
}

impl std::fmt::Debug for RtreeQueryInfo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RtreeQueryInfo")
            .field("params", &self.params)
            .field("coords", &self.coords)
            .field("i_level", &self.i_level)
            .finish()
    }
}

/// A geometry callback (`xGeom` of `sqlite3_rtree_geometry_callback`):
/// whether the box `coords` may hold matches.  It is given the connection
/// that runs the query, on which it may run SQL (as a C callback may on
/// the connection it keeps).
pub type GeomFn =
    dyn Fn(&mut Connection, &mut RtreeQueryInfo, &[f64]) -> Result<bool, ErrorCode> + Send + Sync;

/// A query callback (`xQueryFunc` of `sqlite3_rtree_query_callback`): sets
/// `e_within` and `r_score`.  Like [`GeomFn`], it is given the connection.
pub type QueryFn =
    dyn Fn(&mut Connection, &mut RtreeQueryInfo) -> Result<(), ErrorCode> + Send + Sync;

/// `RtreeGeomCallback`
#[derive(Clone)]
enum GeomCallback {
    Geom(Arc<GeomFn>),
    Query(Arc<QueryFn>),
}

/// `RtreeMatchArg`: what the SQL function of a callback returns, for a
/// MATCH constraint.
struct MatchArg {
    cb: GeomCallback,
    params: Vec<f64>,
    sql_params: Vec<Mem>,
}

// ---------------------------------------------------------------------------
// Bytes
// ---------------------------------------------------------------------------

fn read_int16(p: &[u8]) -> i32 {
    (i32::from(p[0]) << 8) + i32::from(p[1])
}

fn read_coord(p: &[u8]) -> u32 {
    u32::from_be_bytes([p[0], p[1], p[2], p[3]])
}

fn read_int64(p: &[u8]) -> i64 {
    i64::from_be_bytes(p[..8].try_into().expect("8 bytes"))
}

fn write_int16(p: &mut [u8], i: i32) {
    p[0] = ((i >> 8) & 0xff) as u8;
    p[1] = (i & 0xff) as u8;
}

fn write_coord(p: &mut [u8], c: u32) {
    p[..4].copy_from_slice(&c.to_be_bytes());
}

fn write_int64(p: &mut [u8], i: i64) {
    p[..8].copy_from_slice(&i.to_be_bytes());
}

/// `rtreeValueInt32`
fn value_int32(v: &Mem) -> i32 {
    v.int_value()
        .clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
}

/// A coordinate's bits as C's `RtreeCoord.f`.
fn cf(u: u32) -> f32 {
    f32::from_bits(u)
}

/// A coordinate's bits as C's `RtreeCoord.i`.
fn ci(u: u32) -> i32 {
    u as i32
}

// ---------------------------------------------------------------------------
// Rtree
// ---------------------------------------------------------------------------

/// `RtreeNode`
#[derive(Debug)]
struct Node {
    parent: Option<usize>,
    i_node: i64,
    n_ref: i32,
    is_dirty: bool,
    data: Vec<u8>,
    /// `pNext`, for the list of deleted nodes.
    next: Option<usize>,
}

/// `RtreeCell`
#[derive(Debug, Clone, Copy, Default)]
struct Cell {
    i_rowid: i64,
    coord: [u32; RTREE_MAX_DIMENSIONS * 2],
}

/// The statements of `rtreeSqlInit`, in C's order.
mod st {
    pub const WRITE_NODE: usize = 0;
    pub const DELETE_NODE: usize = 1;
    pub const READ_ROWID: usize = 2;
    pub const WRITE_ROWID: usize = 3;
    pub const DELETE_ROWID: usize = 4;
    pub const READ_PARENT: usize = 5;
    pub const WRITE_PARENT: usize = 6;
    pub const DELETE_PARENT: usize = 7;
}

/// `Rtree`
pub(crate) struct Rtree {
    pub(crate) i_node_size: usize,
    pub(crate) n_dim: u8,
    pub(crate) n_dim2: u8,
    pub(crate) e_coord_type: u8,
    pub(crate) n_bytes_per_cell: usize,
    in_wr_trans: bool,
    pub(crate) n_aux: u16,
    pub(crate) n_aux_not_null: u8,
    pub(crate) i_depth: i32,
    pub(crate) z_db: Vec<u8>,
    pub(crate) z_name: Vec<u8>,
    z_node_name: Vec<u8>,
    n_row_est: i64,
    n_cursor: u32,
    n_node_ref: u32,
    z_read_aux_sql: Option<Vec<u8>>,
    deleted: Option<usize>,
    node_blob: Option<Blob>,
    stmts: [Stmt; 8],
    pub(crate) write_aux: Option<Statement>,
    nodes: Vec<Option<Node>>,
    free: Vec<usize>,
    hash: HashMap<i64, usize>,
}

impl std::fmt::Debug for Rtree {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Rtree")
            .field("name", &String::from_utf8_lossy(&self.z_name))
            .field("n_dim", &self.n_dim)
            .finish()
    }
}

pub(crate) type Shared = Arc<Mutex<Rtree>>;

fn lock(t: &Shared) -> MutexGuard<'_, Rtree> {
    t.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Steps a statement: C's `sqlite3_step` result code.
fn step(s: &mut Statement, db: &mut Connection) -> ErrorCode {
    match s.step(db) {
        Ok(Step::Row) => ErrorCode::ROW,
        Ok(Step::Done) => ErrorCode::DONE,
        Err(e) => e,
    }
}

/// One of the tree's statements, which may be missing: C goes on when a
/// statement of `rtreeSqlInit` fails to prepare but a later one succeeds
/// (the auxiliary-column UPDATE overwrites the error), and then calls the
/// API with a NULL statement, which does nothing (`SQLITE_MISUSE` from a
/// bind or step, `SQLITE_OK` from a reset, 0 from a column).
#[derive(Default)]
struct Stmt(Option<Statement>);

impl Stmt {
    fn bind_int64(&mut self, db: &mut Connection, i: i32, v: i64) {
        if let Some(s) = self.0.as_mut() {
            s.bind_int64(db, i, v);
        }
    }

    fn bind_null(&mut self, db: &mut Connection, i: i32) {
        if let Some(s) = self.0.as_mut() {
            s.bind_null(db, i);
        }
    }

    fn bind_blob(&mut self, db: &mut Connection, i: i32, z: &[u8]) {
        if let Some(s) = self.0.as_mut() {
            s.bind_blob(db, i, z);
        }
    }

    fn step(&mut self, db: &mut Connection) -> ErrorCode {
        match self.0.as_mut() {
            Some(s) => step(s, db),
            None => ErrorCode::MISUSE,
        }
    }

    fn reset(&mut self, db: &mut Connection) -> ErrorCode {
        self.0.as_mut().map_or(ErrorCode::OK, |s| s.reset(db))
    }

    fn column_int64(&mut self, db: &mut Connection, i: i32) -> i64 {
        self.0.as_mut().map_or(0, |s| s.column_int64(db, i))
    }
}

impl Rtree {
    fn new(e_coord_type: u8, z_db: &[u8], z_name: &[u8]) -> Rtree {
        let mut z_node_name = z_name.to_vec();
        z_node_name.extend_from_slice(b"_node");
        Rtree {
            i_node_size: 0,
            n_dim: 0,
            n_dim2: 0,
            e_coord_type,
            n_bytes_per_cell: 0,
            in_wr_trans: false,
            n_aux: 0,
            n_aux_not_null: 0,
            i_depth: 0,
            z_db: z_db.to_vec(),
            z_name: z_name.to_vec(),
            z_node_name,
            n_row_est: 0,
            n_cursor: 0,
            n_node_ref: 0,
            z_read_aux_sql: None,
            deleted: None,
            node_blob: None,
            stmts: Default::default(),
            write_aux: None,
            nodes: Vec::new(),
            free: Vec::new(),
            hash: HashMap::new(),
        }
    }

    fn node(&self, n: usize) -> &Node {
        self.nodes[n].as_ref().expect("a live node")
    }

    fn node_mut(&mut self, n: usize) -> &mut Node {
        self.nodes[n].as_mut().expect("a live node")
    }

    /// `RTREE_MINCELLS`
    fn min_cells(&self) -> usize {
        ((self.i_node_size - 4) / self.n_bytes_per_cell) / 3
    }

    /// `NCELL`
    fn ncell(&self, n: usize) -> usize {
        read_int16(&self.node(n).data[2..]) as usize
    }

    /// `DCOORD`
    fn dcoord(&self, c: u32) -> f64 {
        if self.e_coord_type == RTREE_COORD_REAL32 {
            f64::from(cf(c))
        } else {
            f64::from(ci(c))
        }
    }

    fn alloc_node(&mut self, n: Node) -> usize {
        match self.free.pop() {
            Some(i) => {
                self.nodes[i] = Some(n);
                i
            }
            None => {
                self.nodes.push(Some(n));
                self.nodes.len() - 1
            }
        }
    }

    fn free_node(&mut self, n: usize) {
        self.nodes[n] = None;
        self.free.push(n);
    }

    /// `nodeReference`
    fn node_reference(&mut self, n: Option<usize>) {
        if let Some(n) = n {
            self.node_mut(n).n_ref += 1;
        }
    }

    /// `nodeZero`
    fn node_zero(&mut self, n: usize) {
        let sz = self.i_node_size;
        let nd = self.node_mut(n);
        for b in &mut nd.data[2..sz] {
            *b = 0;
        }
        nd.is_dirty = true;
    }

    /// `nodeHashDelete`
    fn node_hash_delete(&mut self, n: usize) {
        let i = self.node(n).i_node;
        if i != 0 && self.hash.get(&i) == Some(&n) {
            self.hash.remove(&i);
        }
    }

    /// `nodeNew`
    fn node_new(&mut self, parent: Option<usize>) -> usize {
        let n = self.alloc_node(Node {
            parent,
            i_node: 0,
            n_ref: 1,
            is_dirty: true,
            data: vec![0; self.i_node_size],
            next: None,
        });
        self.n_node_ref += 1;
        self.node_reference(parent);
        n
    }

    /// `nodeBlobReset`
    fn node_blob_reset(&mut self, db: &mut Connection) {
        if let Some(b) = self.node_blob.take() {
            b.close(db);
        }
    }

    /// `nodeAcquire`
    fn node_acquire(
        &mut self,
        db: &mut Connection,
        i_node: i64,
        parent: Option<usize>,
    ) -> Result<usize, ErrorCode> {
        if let Some(&n) = self.hash.get(&i_node) {
            if parent.is_some() && parent != self.node(n).parent {
                return Err(ErrorCode::CORRUPT_VTAB);
            }
            self.node_mut(n).n_ref += 1;
            return Ok(n);
        }
        let mut rc = ErrorCode::OK;
        if let Some(mut b) = self.node_blob.take() {
            rc = b.reopen(db, i_node);
            self.node_blob = Some(b);
            if rc != ErrorCode::OK {
                self.node_blob_reset(db);
                if rc == ErrorCode::NOMEM {
                    return Err(rc);
                }
            }
        }
        if self.node_blob.is_none() {
            let z_db = String::from_utf8_lossy(&self.z_db).into_owned();
            let z_node = String::from_utf8_lossy(&self.z_node_name).into_owned();
            match db.blob_open(Some(&z_db), &z_node, "data", i_node, false) {
                Ok(b) => {
                    self.node_blob = Some(b);
                    rc = ErrorCode::OK;
                }
                Err(e) => rc = e,
            }
        }
        let mut node = None;
        if rc != ErrorCode::OK {
            if rc == ErrorCode::ERROR {
                rc = ErrorCode::CORRUPT_VTAB;
            }
        } else if i_node <= 0 {
            rc = ErrorCode::CORRUPT_VTAB;
        } else if self.node_blob.as_ref().map_or(0, Blob::bytes) as usize == self.i_node_size {
            let mut data = vec![0u8; self.i_node_size];
            if let Some(b) = self.node_blob.as_mut() {
                rc = b.read(db, &mut data, 0);
            }
            node = Some(Node {
                parent,
                i_node,
                n_ref: 1,
                is_dirty: false,
                data,
                next: None,
            });
        }
        if rc == ErrorCode::OK && i_node == 1 {
            if let Some(nd) = &node {
                self.i_depth = read_int16(&nd.data);
                if self.i_depth >= RTREE_MAX_DEPTH {
                    rc = ErrorCode::CORRUPT_VTAB;
                }
            }
        }
        if rc == ErrorCode::OK {
            if let Some(nd) = &node {
                if read_int16(&nd.data[2..]) as usize
                    > (self.i_node_size - 4) / self.n_bytes_per_cell
                {
                    rc = ErrorCode::CORRUPT_VTAB;
                }
            }
        }
        if rc == ErrorCode::OK {
            match node {
                Some(nd) => {
                    self.n_node_ref += 1;
                    let n = self.alloc_node(nd);
                    self.node_reference(parent);
                    self.hash.insert(i_node, n);
                    Ok(n)
                }
                None => Err(ErrorCode::CORRUPT_VTAB),
            }
        } else {
            self.node_blob_reset(db);
            Err(rc)
        }
    }

    /// `nodeOverwriteCell`
    fn node_overwrite_cell(&mut self, n: usize, cell: &Cell, i_cell: usize) {
        let (bpc, nd2) = (self.n_bytes_per_cell, usize::from(self.n_dim2));
        let nd = self.node_mut(n);
        let mut p = 4 + bpc * i_cell;
        write_int64(&mut nd.data[p..], cell.i_rowid);
        p += 8;
        for ii in 0..nd2 {
            write_coord(&mut nd.data[p..], cell.coord[ii]);
            p += 4;
        }
        nd.is_dirty = true;
    }

    /// `nodeDeleteCell`
    fn node_delete_cell(&mut self, n: usize, i_cell: usize) {
        let bpc = self.n_bytes_per_cell;
        let ncell = self.ncell(n);
        let nd = self.node_mut(n);
        let dst = 4 + bpc * i_cell;
        let n_byte = (ncell - i_cell - 1) * bpc;
        nd.data.copy_within(dst + bpc..dst + bpc + n_byte, dst);
        write_int16(&mut nd.data[2..], ncell as i32 - 1);
        nd.is_dirty = true;
    }

    /// `nodeInsertCell`: true if the node is full.
    fn node_insert_cell(&mut self, n: usize, cell: &Cell) -> bool {
        let n_max = (self.i_node_size - 4) / self.n_bytes_per_cell;
        let ncell = self.ncell(n);
        if ncell < n_max {
            self.node_overwrite_cell(n, cell, ncell);
            let nd = self.node_mut(n);
            write_int16(&mut nd.data[2..], ncell as i32 + 1);
            nd.is_dirty = true;
        }
        ncell == n_max
    }

    /// `nodeWrite`
    fn node_write(&mut self, db: &mut Connection, n: usize) -> ErrorCode {
        let mut rc = ErrorCode::OK;
        if self.node(n).is_dirty {
            let i_node = self.node(n).i_node;
            let data = self.node(n).data.clone();
            let p = &mut self.stmts[st::WRITE_NODE];
            if i_node != 0 {
                p.bind_int64(db, 1, i_node);
            } else {
                p.bind_null(db, 1);
            }
            p.bind_blob(db, 2, &data);
            p.step(db);
            self.node_mut(n).is_dirty = false;
            let p = &mut self.stmts[st::WRITE_NODE];
            rc = p.reset(db);
            p.bind_null(db, 2);
            if i_node == 0 && rc == ErrorCode::OK {
                let id = db.last_rowid;
                self.node_mut(n).i_node = id;
                if id == 0 {
                    rc = ErrorCode::CORRUPT_VTAB;
                } else {
                    self.hash.insert(id, n);
                }
            }
        }
        rc
    }

    /// `nodeRelease`
    fn node_release(&mut self, db: &mut Connection, n: Option<usize>) -> ErrorCode {
        let mut rc = ErrorCode::OK;
        if let Some(n) = n {
            self.node_mut(n).n_ref -= 1;
            if self.node(n).n_ref == 0 {
                self.n_node_ref -= 1;
                if self.node(n).i_node == 1 {
                    self.i_depth = -1;
                }
                if let Some(par) = self.node(n).parent {
                    rc = self.node_release(db, Some(par));
                }
                if rc == ErrorCode::OK {
                    rc = self.node_write(db, n);
                }
                self.node_hash_delete(n);
                self.free_node(n);
            }
        }
        rc
    }

    /// `nodeGetRowid`
    fn node_get_rowid(&self, n: usize, i_cell: usize) -> i64 {
        read_int64(&self.node(n).data[4 + self.n_bytes_per_cell * i_cell..])
    }

    /// `nodeGetCoord`
    fn node_get_coord(&self, n: usize, i_cell: usize, i_coord: usize) -> u32 {
        read_coord(&self.node(n).data[12 + self.n_bytes_per_cell * i_cell + 4 * i_coord..])
    }

    /// `nodeGetCell`
    fn node_get_cell(&self, n: usize, i_cell: usize) -> Cell {
        let mut c = Cell {
            i_rowid: self.node_get_rowid(n, i_cell),
            ..Default::default()
        };
        let d = &self.node(n).data[12 + self.n_bytes_per_cell * i_cell..];
        for ii in 0..usize::from(self.n_dim2) {
            c.coord[ii] = read_coord(&d[4 * ii..]);
        }
        c
    }

    /// `nodeRowidIndex`
    fn node_rowid_index(&self, n: usize, i_rowid: i64) -> Result<usize, ErrorCode> {
        (0..self.ncell(n))
            .find(|&ii| self.node_get_rowid(n, ii) == i_rowid)
            .ok_or(ErrorCode::CORRUPT_VTAB)
    }

    /// `nodeParentIndex`
    fn node_parent_index(&self, n: usize) -> Result<Option<usize>, ErrorCode> {
        match self.node(n).parent {
            Some(par) => self.node_rowid_index(par, self.node(n).i_node).map(Some),
            None => Ok(None),
        }
    }

    // ---- cells ----

    /// `cellArea`
    fn cell_area(&self, p: &Cell) -> f64 {
        let mut area = 1.0f64;
        for d in (0..usize::from(self.n_dim)).rev() {
            if self.e_coord_type == RTREE_COORD_REAL32 {
                area *= f64::from(cf(p.coord[2 * d + 1]) - cf(p.coord[2 * d]));
            } else {
                area *= (i64::from(ci(p.coord[2 * d + 1])) - i64::from(ci(p.coord[2 * d]))) as f64;
            }
        }
        area
    }

    /// `cellMargin`
    fn cell_margin(&self, p: &Cell) -> f64 {
        let mut margin = 0.0;
        let mut ii = i32::from(self.n_dim2) - 2;
        loop {
            let i = ii as usize;
            margin += self.dcoord(p.coord[i + 1]) - self.dcoord(p.coord[i]);
            ii -= 2;
            if ii < 0 {
                break;
            }
        }
        margin
    }

    /// `cellUnion`
    fn cell_union(&self, p1: &mut Cell, p2: &Cell) {
        let n = usize::from(self.n_dim2);
        let mut ii = 0;
        if self.e_coord_type == RTREE_COORD_REAL32 {
            while ii < n {
                let (a, b) = (cf(p1.coord[ii]), cf(p2.coord[ii]));
                p1.coord[ii] = (if a > b { b } else { a }).to_bits();
                let (a, b) = (cf(p1.coord[ii + 1]), cf(p2.coord[ii + 1]));
                p1.coord[ii + 1] = (if a < b { b } else { a }).to_bits();
                ii += 2;
            }
        } else {
            while ii < n {
                p1.coord[ii] = ci(p1.coord[ii]).min(ci(p2.coord[ii])) as u32;
                p1.coord[ii + 1] = ci(p1.coord[ii + 1]).max(ci(p2.coord[ii + 1])) as u32;
                ii += 2;
            }
        }
    }

    /// `cellContains`
    fn cell_contains(&self, p1: &Cell, p2: &Cell) -> bool {
        let n = usize::from(self.n_dim2);
        let mut ii = 0;
        while ii < n {
            if self.e_coord_type == RTREE_COORD_INT32 {
                if ci(p2.coord[ii]) < ci(p1.coord[ii])
                    || ci(p2.coord[ii + 1]) > ci(p1.coord[ii + 1])
                {
                    return false;
                }
            } else if cf(p2.coord[ii]) < cf(p1.coord[ii])
                || cf(p2.coord[ii + 1]) > cf(p1.coord[ii + 1])
            {
                return false;
            }
            ii += 2;
        }
        true
    }

    /// `cellOverlap`
    fn cell_overlap(&self, p: &Cell, cells: &[Cell]) -> f64 {
        // (C's MAX and MIN macros.)
        let max = |x: f64, y: f64| if x < y { y } else { x };
        let min = |x: f64, y: f64| if x > y { y } else { x };
        let mut overlap = 0.0;
        for c in cells {
            let mut o = 1.0f64;
            let mut jj = 0;
            while jj < usize::from(self.n_dim2) {
                let x1 = max(self.dcoord(p.coord[jj]), self.dcoord(c.coord[jj]));
                let x2 = min(self.dcoord(p.coord[jj + 1]), self.dcoord(c.coord[jj + 1]));
                if x2 < x1 {
                    o = 0.0;
                    break;
                }
                o *= x2 - x1;
                jj += 2;
            }
            overlap += o;
        }
        overlap
    }

    // ---- statements ----

    fn stmt(&mut self, i: usize) -> &mut Stmt {
        &mut self.stmts[i]
    }

    /// `rowidWrite` and `parentWrite`
    fn mapping_write(&mut self, db: &mut Connection, which: usize, a: i64, b: i64) -> ErrorCode {
        let p = self.stmt(which);
        p.bind_int64(db, 1, a);
        p.bind_int64(db, 2, b);
        p.step(db);
        p.reset(db)
    }

    /// `findLeafNode`
    fn find_leaf_node(
        &mut self,
        db: &mut Connection,
        i_rowid: i64,
    ) -> Result<Option<(usize, i64)>, ErrorCode> {
        let p = self.stmt(st::READ_ROWID);
        p.bind_int64(db, 1, i_rowid);
        if p.step(db) == ErrorCode::ROW {
            let i_node = p.column_int64(db, 0);
            let r = self.node_acquire(db, i_node, None);
            self.stmt(st::READ_ROWID).reset(db);
            r.map(|n| Some((n, i_node)))
        } else {
            let rc = self.stmt(st::READ_ROWID).reset(db);
            if rc == ErrorCode::OK {
                Ok(None)
            } else {
                Err(rc)
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Reading: the cursor
// ---------------------------------------------------------------------------

/// `RtreeSearchPoint`
#[derive(Debug, Clone, Copy, Default)]
struct SearchPoint {
    r_score: f64,
    id: i64,
    i_level: u8,
    e_within: u8,
    i_cell: u8,
}

/// `rtreeSearchPointCompare`
fn sp_compare(a: &SearchPoint, b: &SearchPoint) -> i32 {
    if a.r_score < b.r_score {
        return -1;
    }
    if a.r_score > b.r_score {
        return 1;
    }
    if a.i_level < b.i_level {
        return -1;
    }
    if a.i_level > b.i_level {
        return 1;
    }
    0
}

/// `RtreeConstraint`
struct Constraint {
    i_coord: i32,
    op: u8,
    r_value: f64,
    cb: Option<GeomCallback>,
    info: Option<Box<RtreeQueryInfo>>,
}

/// Where a search point is: C's pointer to `sPoint` or into `aPoint`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Loc {
    S,
    Q(usize),
}

/// `RtreeCursor`
struct Cursor {
    tree: Shared,
    /// A geopoly table's cursor.
    geo: bool,
    at_eof: bool,
    b_point: bool,
    b_aux_valid: bool,
    i_strategy: i32,
    constraints: Vec<Constraint>,
    points: Vec<SearchPoint>,
    read_aux: Option<Statement>,
    s_point: SearchPoint,
    a_node: [Option<usize>; RTREE_CACHE_SZ],
    an_queue: [u32; RTREE_MAX_DEPTH as usize + 2],
}

impl Cursor {
    fn pt(&mut self, l: Loc) -> &mut SearchPoint {
        match l {
            Loc::S => &mut self.s_point,
            Loc::Q(i) => &mut self.points[i],
        }
    }

    /// `rtreeSearchPointFirst`
    fn first(&self) -> Option<Loc> {
        if self.b_point {
            Some(Loc::S)
        } else if !self.points.is_empty() {
            Some(Loc::Q(0))
        } else {
            None
        }
    }

    /// `rtreeSearchPointSwap`
    fn swap(&mut self, t: &mut Rtree, db: &mut Connection, i: usize, j: usize) {
        self.points.swap(i, j);
        let (i, j) = (i + 1, j + 1);
        if i < RTREE_CACHE_SZ {
            if j >= RTREE_CACHE_SZ {
                t.node_release(db, self.a_node[i].take());
            } else {
                self.a_node.swap(i, j);
            }
        }
    }

    /// `rtreeNodeOfFirstSearchPoint`
    fn node_of_first(&mut self, t: &mut Rtree, db: &mut Connection) -> Result<usize, ErrorCode> {
        let ii = usize::from(!self.b_point);
        if self.a_node[ii].is_none() {
            let id = if ii == 1 {
                self.points[0].id
            } else {
                self.s_point.id
            };
            self.a_node[ii] = Some(t.node_acquire(db, id, None)?);
        }
        Ok(self.a_node[ii].expect("a node"))
    }

    /// `rtreeEnqueue`
    fn enqueue(&mut self, t: &mut Rtree, db: &mut Connection, r_score: f64, i_level: u8) -> Loc {
        let mut i = self.points.len();
        self.points.push(SearchPoint {
            r_score,
            i_level,
            ..Default::default()
        });
        while i > 0 {
            let j = (i - 1) / 2;
            if sp_compare(&self.points[i], &self.points[j]) >= 0 {
                break;
            }
            self.swap(t, db, j, i);
            i = j;
        }
        Loc::Q(i)
    }

    /// `rtreeSearchPointNew`
    fn point_new(&mut self, t: &mut Rtree, db: &mut Connection, r_score: f64, i_level: u8) -> Loc {
        let first = self.first().map(|l| *self.pt(l));
        self.an_queue[usize::from(i_level)] += 1;
        let before = match first {
            None => true,
            Some(f) => f.r_score > r_score || (f.r_score == r_score && f.i_level > i_level),
        };
        if before {
            if self.b_point {
                let l = self.enqueue(t, db, r_score, i_level);
                let Loc::Q(k) = l else { unreachable!() };
                let ii = k + 1;
                if ii < RTREE_CACHE_SZ {
                    self.a_node[ii] = self.a_node[0];
                } else {
                    t.node_release(db, self.a_node[0]);
                }
                self.a_node[0] = None;
                self.points[k] = self.s_point;
            }
            self.s_point.r_score = r_score;
            self.s_point.i_level = i_level;
            self.b_point = true;
            Loc::S
        } else {
            self.enqueue(t, db, r_score, i_level)
        }
    }

    /// `rtreeSearchPointPop`
    fn pop(&mut self, t: &mut Rtree, db: &mut Connection) {
        let i = usize::from(!self.b_point);
        if let Some(n) = self.a_node[i].take() {
            t.node_release(db, Some(n));
        }
        if self.b_point {
            self.an_queue[usize::from(self.s_point.i_level)] -= 1;
            self.b_point = false;
        } else if !self.points.is_empty() {
            self.an_queue[usize::from(self.points[0].i_level)] -= 1;
            let n = self.points.len() - 1;
            self.points.swap_remove(0);
            if n < RTREE_CACHE_SZ - 1 {
                self.a_node[1] = self.a_node[n + 1];
                self.a_node[n + 1] = None;
            }
            let mut i = 0;
            loop {
                let j = i * 2 + 1;
                if j >= n {
                    break;
                }
                let k = j + 1;
                if k < n && sp_compare(&self.points[k], &self.points[j]) < 0 {
                    if sp_compare(&self.points[k], &self.points[i]) < 0 {
                        self.swap(t, db, i, k);
                        i = k;
                    } else {
                        break;
                    }
                } else if sp_compare(&self.points[j], &self.points[i]) < 0 {
                    self.swap(t, db, i, j);
                    i = j;
                } else {
                    break;
                }
            }
        }
    }

    /// `rtreeCallbackConstraint`: `out` is the score and the within value.
    fn callback_constraint(
        &mut self,
        db: &mut Connection,
        ii: usize,
        e_int: bool,
        cell: &[u8],
        search: SearchPoint,
        out: (&mut f64, &mut i32),
    ) -> Result<(), ErrorCode> {
        let (r_score, e_within) = out;
        let an_queue = self.an_queue.to_vec();
        let c = &mut self.constraints[ii];
        let info = c.info.as_mut().expect("callback information");
        let n_coord = info.n_coord as usize;
        if c.op == RTREE_QUERY && search.i_level == 1 {
            info.i_rowid = read_int64(cell);
        }
        let d = &cell[8..];
        let coords: Vec<f64> = (0..n_coord)
            .map(|k| {
                let u = read_coord(&d[4 * k..]);
                if e_int {
                    f64::from(ci(u))
                } else {
                    f64::from(cf(u))
                }
            })
            .collect();
        match c.cb.clone() {
            Some(GeomCallback::Geom(f)) if c.op == RTREE_MATCH => {
                let r = f(db, info, &coords)?;
                if !r {
                    *e_within = NOT_WITHIN;
                }
                *r_score = 0.0;
            }
            Some(GeomCallback::Query(f)) => {
                info.coords = coords;
                info.an_queue = an_queue;
                info.i_level = i32::from(search.i_level) - 1;
                info.r_score = search.r_score;
                info.r_parent_score = search.r_score;
                info.e_within = i32::from(search.e_within);
                info.e_parent_within = i32::from(search.e_within);
                f(db, info)?;
                if info.e_within < *e_within {
                    *e_within = info.e_within;
                }
                if info.r_score < *r_score || *r_score < 0.0 {
                    *r_score = info.r_score;
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// `rtreeStepToLeaf`
    fn step_to_leaf(&mut self, t: &mut Rtree, db: &mut Connection) -> Result<(), ErrorCode> {
        let e_int = t.e_coord_type == RTREE_COORD_INT32;
        let n_constraint = self.constraints.len();
        let mut p = self.first();
        while let Some(pl) = p {
            if self.pt(pl).i_level == 0 {
                break;
            }
            let node = self.node_of_first(t, db)?;
            let n_cell = t.ncell(node);
            if n_cell > RTREE_MAXCELLS {
                return Err(ErrorCode::CORRUPT_VTAB);
            }
            let mut pl = pl;
            let mut cell_off = 4 + t.n_bytes_per_cell * usize::from(self.pt(pl).i_cell);
            let data = t.node(node).data.clone();
            while usize::from(self.pt(pl).i_cell) < n_cell {
                let mut r_score = -1.0f64;
                let mut e_within = FULLY_WITHIN;
                let cur = *self.pt(pl);
                let cell = &data[cell_off..];
                for ii in 0..n_constraint {
                    let op = self.constraints[ii].op;
                    if op >= RTREE_MATCH {
                        self.callback_constraint(
                            db,
                            ii,
                            e_int,
                            cell,
                            cur,
                            (&mut r_score, &mut e_within),
                        )?;
                    } else if cur.i_level == 1 {
                        leaf_constraint(&self.constraints[ii], e_int, cell, &mut e_within);
                    } else {
                        nonleaf_constraint(&self.constraints[ii], e_int, cell, &mut e_within);
                    }
                    if e_within == NOT_WITHIN {
                        self.pt(pl).i_cell += 1;
                        cell_off += t.n_bytes_per_cell;
                        break;
                    }
                }
                if e_within == NOT_WITHIN {
                    continue;
                }
                self.pt(pl).i_cell += 1;
                let x_level = cur.i_level - 1;
                let (x_id, x_cell);
                if x_level != 0 {
                    x_id = read_int64(cell);
                    if self.points.iter().any(|q| q.id == x_id) {
                        return Err(ErrorCode::CORRUPT_VTAB);
                    }
                    x_cell = 0;
                } else {
                    x_id = cur.id;
                    x_cell = self.pt(pl).i_cell - 1;
                }
                if usize::from(self.pt(pl).i_cell) >= n_cell {
                    self.pop(t, db);
                }
                if r_score < 0.0 {
                    r_score = 0.0;
                }
                pl = self.point_new(t, db, r_score, x_level);
                let np = self.pt(pl);
                np.e_within = e_within as u8;
                np.id = x_id;
                np.i_cell = x_cell;
                break;
            }
            if usize::from(self.pt(pl).i_cell) >= n_cell {
                self.pop(t, db);
            }
            p = self.first();
        }
        self.at_eof = p.is_none();
        Ok(())
    }

    /// `resetCursor`
    fn reset(&mut self, t: &mut Rtree, db: &mut Connection) {
        self.constraints.clear();
        for ii in 0..RTREE_CACHE_SZ {
            let n = self.a_node[ii].take();
            t.node_release(db, n);
        }
        self.points.clear();
        self.at_eof = false;
        self.b_point = false;
        self.b_aux_valid = false;
        self.i_strategy = 0;
        self.s_point = SearchPoint::default();
        self.an_queue = [0; RTREE_MAX_DEPTH as usize + 2];
        if let Some(s) = self.read_aux.as_mut() {
            s.reset(db);
        }
    }
}

/// `RTREE_DECODE_COORD`
fn decode(e_int: bool, p: &[u8]) -> f64 {
    let u = read_coord(p);
    if e_int {
        f64::from(ci(u))
    } else {
        f64::from(cf(u))
    }
}

/// `rtreeNonleafConstraint`
fn nonleaf_constraint(p: &Constraint, e_int: bool, cell: &[u8], e_within: &mut i32) {
    let d = &cell[8 + 4 * (p.i_coord as usize & 0xfe)..];
    match p.op {
        RTREE_TRUE => return,
        RTREE_FALSE => {}
        RTREE_EQ => {
            if p.r_value >= decode(e_int, d) && p.r_value <= decode(e_int, &d[4..]) {
                return;
            }
        }
        RTREE_LE | RTREE_LT => {
            if p.r_value >= decode(e_int, d) {
                return;
            }
        }
        _ => {
            if p.r_value <= decode(e_int, &d[4..]) {
                return;
            }
        }
    }
    *e_within = NOT_WITHIN;
}

/// `rtreeLeafConstraint`
fn leaf_constraint(p: &Constraint, e_int: bool, cell: &[u8], e_within: &mut i32) {
    let x = decode(e_int, &cell[8 + p.i_coord as usize * 4..]);
    let ok = match p.op {
        RTREE_TRUE => true,
        RTREE_FALSE => false,
        RTREE_LE => x <= p.r_value,
        RTREE_LT => x < p.r_value,
        RTREE_GE => x >= p.r_value,
        RTREE_GT => x > p.r_value,
        _ => x == p.r_value,
    };
    if !ok {
        *e_within = NOT_WITHIN;
    }
}

fn verr(rc: ErrorCode) -> VtabError {
    VtabError::code(rc)
}

impl VTabCursor for Cursor {
    /// `rtreeFilter`
    fn filter(
        &mut self,
        db: &mut Connection,
        idx_num: i32,
        idx_str: Option<&[u8]>,
        args: &mut [Mem],
    ) -> VtabResult<()> {
        if self.geo {
            return self.geopoly_filter(db, idx_num, args);
        }
        let tree = self.tree.clone();
        let mut t = lock(&tree);
        let t = &mut *t;
        self.reset(t, db);
        self.i_strategy = idx_num;
        let mut root = None;
        let mut rc = ErrorCode::OK;
        if idx_num == 1 {
            let i_rowid = args[0].int_value();
            let e_type = args[0].value_numeric_type();
            let leaf = if e_type == datatype::INTEGER
                || (e_type == datatype::FLOAT
                    && crate::vdbe::mem::int_float_compare(i_rowid, args[0].real_value()) == 0)
            {
                match t.find_leaf_node(db, i_rowid) {
                    Ok(l) => l,
                    Err(e) => {
                        rc = e;
                        None
                    }
                }
            } else {
                None
            };
            if let (ErrorCode::OK, Some((leaf, i_node))) = (rc, leaf) {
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
            } else {
                self.at_eof = true;
            }
        } else {
            match t.node_acquire(db, 1, None) {
                Ok(r) => root = Some(r),
                Err(e) => rc = e,
            }
            if rc == ErrorCode::OK && !args.is_empty() {
                let z = idx_str.unwrap_or(b"");
                for (ii, a) in args.iter_mut().enumerate() {
                    let e_type = a.value_numeric_type();
                    let mut c = Constraint {
                        op: z[ii * 2],
                        i_coord: i32::from(z[ii * 2 + 1]) - i32::from(b'0'),
                        r_value: 0.0,
                        cb: None,
                        info: None,
                    };
                    if c.op >= RTREE_MATCH {
                        let Some(ma) = a.value_pointer("RtreeMatchArg") else {
                            rc = ErrorCode::ERROR;
                            self.constraints.push(c);
                            break;
                        };
                        let Some(ma) = ma.downcast_ref::<MatchArg>() else {
                            rc = ErrorCode::ERROR;
                            self.constraints.push(c);
                            break;
                        };
                        if matches!(ma.cb, GeomCallback::Query(_)) {
                            c.op = RTREE_QUERY;
                        }
                        c.cb = Some(ma.cb.clone());
                        c.info = Some(Box::new(RtreeQueryInfo {
                            params: ma.params.clone(),
                            sql_params: ma.sql_params.clone(),
                            user: None,
                            coords: Vec::new(),
                            an_queue: Vec::new(),
                            n_coord: i32::from(t.n_dim2),
                            i_level: 0,
                            mx_level: t.i_depth + 1,
                            i_rowid: 0,
                            r_parent_score: 0.0,
                            e_parent_within: 0,
                            e_within: 0,
                            r_score: 0.0,
                        }));
                    } else if e_type == datatype::INTEGER {
                        let v = a.int_value();
                        c.r_value = v as f64;
                        if v >= 1i64 << 48 || v <= -(1i64 << 48) {
                            if c.op == RTREE_LT {
                                c.op = RTREE_LE;
                            }
                            if c.op == RTREE_GT {
                                c.op = RTREE_GE;
                            }
                        }
                    } else if e_type == datatype::FLOAT {
                        c.r_value = a.real_value();
                    } else {
                        c.r_value = 0.0;
                        c.op = if e_type == datatype::NULL {
                            RTREE_FALSE
                        } else if c.op == RTREE_LT || c.op == RTREE_LE {
                            RTREE_TRUE
                        } else {
                            RTREE_FALSE
                        };
                    }
                    self.constraints.push(c);
                }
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
        if rc == ErrorCode::OK {
            Ok(())
        } else {
            Err(verr(rc))
        }
    }

    /// `rtreeNext`
    fn next(&mut self, db: &mut Connection) -> VtabResult<()> {
        let tree = self.tree.clone();
        let mut t = lock(&tree);
        if self.b_aux_valid {
            self.b_aux_valid = false;
            if let Some(s) = self.read_aux.as_mut() {
                s.reset(db);
            }
        }
        self.pop(&mut t, db);
        self.step_to_leaf(&mut t, db).map_err(verr)
    }

    fn eof(&self) -> bool {
        self.at_eof
    }

    /// `rtreeColumn`
    fn column(&mut self, db: &mut Connection, ctx: &mut FuncContext<'_>, i: i32) -> VtabResult<()> {
        if self.geo {
            return self.geopoly_column(db, ctx, i);
        }
        let tree = self.tree.clone();
        let mut t = lock(&tree);
        let t = &mut *t;
        let Some(p) = self.first() else {
            return Ok(());
        };
        let node = self.node_of_first(t, db).map_err(verr)?;
        let i_cell = usize::from(self.pt(p).i_cell);
        if i_cell >= t.ncell(node) {
            return Err(verr(ErrorCode::ABORT));
        }
        if i == 0 {
            ctx.result_int(t.node_get_rowid(node, i_cell));
        } else if i <= i32::from(t.n_dim2) {
            let c = t.node_get_coord(node, i_cell, (i - 1) as usize);
            if t.e_coord_type == RTREE_COORD_REAL32 {
                ctx.result_double(f64::from(cf(c)));
            } else {
                ctx.result_int(i64::from(ci(c)));
            }
        } else {
            if !self.b_aux_valid {
                if self.read_aux.is_none() {
                    let sql = t.z_read_aux_sql.clone().unwrap_or_default();
                    match db.prepare_v3(&sql, 0) {
                        Ok((s, _)) => self.read_aux = s,
                        Err(rc) => return Err(verr(rc)),
                    }
                }
                let rid = t.node_get_rowid(node, i_cell);
                let s = self.read_aux.as_mut().expect("prepared");
                s.bind_int64(db, 1, rid);
                let rc = step(s, db);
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
            let v = s.column_value(db, i - i32::from(t.n_dim2) + 1);
            ctx.result_value(&v);
        }
        Ok(())
    }

    /// `rtreeRowid`
    fn rowid(&mut self, db: &mut Connection) -> VtabResult<i64> {
        let tree = self.tree.clone();
        let mut t = lock(&tree);
        let t = &mut *t;
        let Some(p) = self.first() else {
            return Ok(0);
        };
        let node = self.node_of_first(t, db).map_err(verr)?;
        let i_cell = usize::from(self.pt(p).i_cell);
        if i_cell >= t.ncell(node) {
            return Err(verr(ErrorCode::ABORT));
        }
        Ok(t.node_get_rowid(node, i_cell))
    }

    /// `rtreeClose`
    fn close(&mut self, db: &mut Connection) {
        let tree = self.tree.clone();
        let mut t = lock(&tree);
        self.reset(&mut t, db);
        if let Some(s) = self.read_aux.take() {
            s.finalize(db);
        }
        t.n_cursor -= 1;
        if t.n_cursor == 0 && !t.in_wr_trans {
            t.node_blob_reset(db);
        }
    }
}

// ---------------------------------------------------------------------------
// Writing
// ---------------------------------------------------------------------------

fn ok(rc: ErrorCode) -> Result<(), ErrorCode> {
    if rc == ErrorCode::OK {
        Ok(())
    } else {
        Err(rc)
    }
}

impl Rtree {
    /// `ChooseLeaf`
    fn choose_leaf(
        &mut self,
        db: &mut Connection,
        cell: &Cell,
        i_height: i32,
    ) -> Result<usize, ErrorCode> {
        let mut node = self.node_acquire(db, 1, None)?;
        let mut ii = 0;
        while ii < self.i_depth - i_height {
            let n_cell = self.ncell(node);
            let mut i_best = 0i64;
            let mut found = false;
            let mut f_min_growth = 0.0;
            let mut f_min_area = 0.0;
            for i_cell in 0..n_cell {
                let c = self.node_get_cell(node, i_cell);
                if self.cell_contains(&c, cell) {
                    let area = self.cell_area(&c);
                    if !found || area < f_min_area {
                        i_best = c.i_rowid;
                        f_min_area = area;
                        found = true;
                    }
                }
            }
            if !found {
                for i_cell in 0..n_cell {
                    let mut c = self.node_get_cell(node, i_cell);
                    let area = self.cell_area(&c);
                    self.cell_union(&mut c, cell);
                    let growth = self.cell_area(&c) - area;
                    if i_cell == 0
                        || growth < f_min_growth
                        || (growth == f_min_growth && area < f_min_area)
                    {
                        f_min_growth = growth;
                        f_min_area = area;
                        i_best = c.i_rowid;
                    }
                }
            }
            let child = self.node_acquire(db, i_best, Some(node));
            self.node_release(db, Some(node));
            node = child?;
            ii += 1;
        }
        Ok(node)
    }

    /// `AdjustTree`
    fn adjust_tree(&mut self, n: usize, cell: &Cell) -> Result<(), ErrorCode> {
        let mut p = n;
        let mut cnt = 0;
        while let Some(par) = self.node(p).parent {
            cnt += 1;
            if cnt > 100 {
                return Err(ErrorCode::CORRUPT_VTAB);
            }
            let Ok(Some(i_cell)) = self.node_parent_index(p) else {
                return Err(ErrorCode::CORRUPT_VTAB);
            };
            let mut c = self.node_get_cell(par, i_cell);
            if !self.cell_contains(&c, cell) {
                self.cell_union(&mut c, cell);
                self.node_overwrite_cell(par, &c, i_cell);
            }
            p = par;
        }
        Ok(())
    }

    /// `SortByDimension`
    fn sort_by_dimension(&self, idx: &mut [usize], i_dim: usize, cells: &[Cell]) {
        let n = idx.len();
        if n > 1 {
            let n_left = n / 2;
            {
                let (l, r) = idx.split_at_mut(n_left);
                self.sort_by_dimension(l, i_dim, cells);
                self.sort_by_dimension(r, i_dim, cells);
            }
            let left: Vec<usize> = idx[..n_left].to_vec();
            let right: Vec<usize> = idx[n_left..].to_vec();
            let (n_right, mut il, mut ir) = (n - n_left, 0, 0);
            while il < n_left || ir < n_right {
                let take_left = il != n_left && {
                    if ir == n_right {
                        true
                    } else {
                        let xl1 = self.dcoord(cells[left[il]].coord[i_dim * 2]);
                        let xl2 = self.dcoord(cells[left[il]].coord[i_dim * 2 + 1]);
                        let xr1 = self.dcoord(cells[right[ir]].coord[i_dim * 2]);
                        let xr2 = self.dcoord(cells[right[ir]].coord[i_dim * 2 + 1]);
                        xl1 < xr1 || (xl1 == xr1 && xl2 < xr2)
                    }
                };
                if take_left {
                    idx[il + ir] = left[il];
                    il += 1;
                } else {
                    idx[il + ir] = right[ir];
                    ir += 1;
                }
            }
        }
    }

    /// `splitNodeStartree`
    fn split_node_startree(&mut self, cells: &[Cell], left: usize, right: usize) -> (Cell, Cell) {
        let n_cell = cells.len();
        let n_dim = usize::from(self.n_dim);
        let mut sorted: Vec<Vec<usize>> = Vec::with_capacity(n_dim);
        for ii in 0..n_dim {
            let mut v: Vec<usize> = (0..n_cell).collect();
            self.sort_by_dimension(&mut v, ii, cells);
            sorted.push(v);
        }
        let (mut i_best_dim, mut i_best_split, mut f_best_margin) = (0, 0, 0.0);
        let min = self.min_cells();
        for (ii, s) in sorted.iter().enumerate() {
            let mut margin = 0.0;
            let (mut f_best_overlap, mut f_best_area, mut i_best_left) = (0.0, 0.0, 0);
            let mut n_left = min;
            while n_left <= n_cell - min {
                let mut l = cells[s[0]];
                let mut r = cells[s[n_cell - 1]];
                for (kk, &c) in s.iter().enumerate().take(n_cell - 1).skip(1) {
                    if kk < n_left {
                        self.cell_union(&mut l, &cells[c]);
                    } else {
                        self.cell_union(&mut r, &cells[c]);
                    }
                }
                margin += self.cell_margin(&l);
                margin += self.cell_margin(&r);
                let overlap = self.cell_overlap(&l, std::slice::from_ref(&r));
                let area = self.cell_area(&l) + self.cell_area(&r);
                if n_left == min
                    || overlap < f_best_overlap
                    || (overlap == f_best_overlap && area < f_best_area)
                {
                    i_best_left = n_left;
                    f_best_overlap = overlap;
                    f_best_area = area;
                }
                n_left += 1;
            }
            if ii == 0 || margin < f_best_margin {
                i_best_dim = ii;
                f_best_margin = margin;
                i_best_split = i_best_left;
            }
        }
        let s = &sorted[i_best_dim];
        let mut bl = cells[s[0]];
        let mut br = cells[s[i_best_split]];
        for (ii, &k) in s.iter().enumerate() {
            let c = &cells[k];
            if ii < i_best_split {
                self.node_insert_cell(left, c);
                self.cell_union(&mut bl, c);
            } else {
                self.node_insert_cell(right, c);
                self.cell_union(&mut br, c);
            }
        }
        (bl, br)
    }

    /// `updateMapping`
    fn update_mapping(
        &mut self,
        db: &mut Connection,
        i_rowid: i64,
        n: usize,
        i_height: i32,
    ) -> Result<(), ErrorCode> {
        if i_height > 0 {
            let child = self.hash.get(&i_rowid).copied();
            let mut p = Some(n);
            while let Some(x) = p {
                if Some(x) == child {
                    return Err(ErrorCode::CORRUPT_VTAB);
                }
                p = self.node(x).parent;
            }
            if let Some(c) = child {
                let par = self.node(c).parent;
                self.node_release(db, par);
                self.node_reference(Some(n));
                self.node_mut(c).parent = Some(n);
            }
        }
        let i_node = self.node(n).i_node;
        let which = if i_height == 0 {
            st::WRITE_ROWID
        } else {
            st::WRITE_PARENT
        };
        ok(self.mapping_write(db, which, i_rowid, i_node))
    }

    /// `SplitNode`
    fn split_node(
        &mut self,
        db: &mut Connection,
        n: usize,
        cell: &Cell,
        i_height: i32,
    ) -> Result<(), ErrorCode> {
        let n_cell = self.ncell(n);
        let mut cells: Vec<Cell> = (0..n_cell).map(|i| self.node_get_cell(n, i)).collect();
        self.node_zero(n);
        cells.push(*cell);
        let (left, right);
        let is_root = self.node(n).i_node == 1;
        if is_root {
            right = self.node_new(Some(n));
            left = self.node_new(Some(n));
            self.i_depth += 1;
            let d = self.i_depth;
            let nd = self.node_mut(n);
            nd.is_dirty = true;
            write_int16(&mut nd.data, d);
        } else {
            left = n;
            let par = self.node(left).parent;
            right = self.node_new(par);
            self.node_mut(left).n_ref += 1;
        }
        let r = self.split_node_body(db, n, cell, i_height, &cells, left, right, is_root);
        self.node_release(db, Some(right));
        self.node_release(db, Some(left));
        r
    }

    #[allow(clippy::too_many_arguments)]
    fn split_node_body(
        &mut self,
        db: &mut Connection,
        n: usize,
        cell: &Cell,
        i_height: i32,
        cells: &[Cell],
        left: usize,
        right: usize,
        is_root: bool,
    ) -> Result<(), ErrorCode> {
        let _ = n;
        for x in [left, right] {
            for b in &mut self.node_mut(x).data {
                *b = 0;
            }
        }
        let (mut lb, mut rb) = self.split_node_startree(cells, left, right);
        ok(self.node_write(db, right))?;
        if self.node(left).i_node == 0 {
            ok(self.node_write(db, left))?;
        }
        rb.i_rowid = self.node(right).i_node;
        lb.i_rowid = self.node(left).i_node;
        if is_root {
            let par = self.node(left).parent.expect("the root");
            self.insert_cell(db, par, &lb, i_height + 1)?;
        } else {
            let par = self.node(left).parent.expect("a parent");
            if let Ok(Some(i_cell)) = self.node_parent_index(left) {
                self.node_overwrite_cell(par, &lb, i_cell);
                self.adjust_tree(par, &lb)?;
            } else {
                return Err(ErrorCode::CORRUPT_VTAB);
            }
        }
        let rpar = self.node(right).parent.expect("a parent");
        self.insert_cell(db, rpar, &rb, i_height + 1)?;
        let mut new_cell_is_right = false;
        let mut i = 0;
        while i < self.ncell(right) {
            let i_rowid = self.node_get_rowid(right, i);
            let r = self.update_mapping(db, i_rowid, right, i_height);
            if i_rowid == cell.i_rowid {
                new_cell_is_right = true;
            }
            r?;
            i += 1;
        }
        if is_root {
            let mut i = 0;
            while i < self.ncell(left) {
                let i_rowid = self.node_get_rowid(left, i);
                self.update_mapping(db, i_rowid, left, i_height)?;
                i += 1;
            }
        } else if !new_cell_is_right {
            self.update_mapping(db, cell.i_rowid, left, i_height)?;
        }
        Ok(())
    }

    /// `fixLeafParent`
    fn fix_leaf_parent(&mut self, db: &mut Connection, leaf: usize) -> Result<(), ErrorCode> {
        let mut child = Some(leaf);
        while let Some(c) = child {
            if self.node(c).i_node == 1 || self.node(c).parent.is_some() {
                break;
            }
            let i_child = self.node(c).i_node;
            let p = self.stmt(st::READ_PARENT);
            p.bind_int64(db, 1, i_child);
            let mut rc = p.step(db);
            let mut rc2 = ErrorCode::OK;
            if rc == ErrorCode::ROW {
                let i_node = self.stmt(st::READ_PARENT).column_int64(db, 0);
                let mut t = Some(leaf);
                while let Some(x) = t {
                    if self.node(x).i_node == i_node {
                        break;
                    }
                    t = self.node(x).parent;
                }
                if t.is_none() {
                    match self.node_acquire(db, i_node, None) {
                        Ok(np) => self.node_mut(c).parent = Some(np),
                        Err(e) => rc2 = e,
                    }
                }
            }
            rc = self.stmt(st::READ_PARENT).reset(db);
            if rc == ErrorCode::OK {
                rc = rc2;
            }
            if rc == ErrorCode::OK && self.node(c).parent.is_none() {
                rc = ErrorCode::CORRUPT_VTAB;
            }
            ok(rc)?;
            child = self.node(c).parent;
        }
        Ok(())
    }

    /// `removeNode`
    fn remove_node(
        &mut self,
        db: &mut Connection,
        n: usize,
        i_height: i32,
    ) -> Result<(), ErrorCode> {
        let mut par = None;
        let mut rc = match self.node_parent_index(n) {
            Ok(i_cell) => {
                par = self.node(n).parent;
                self.node_mut(n).parent = None;
                match par {
                    Some(pp) => match self.delete_cell(db, pp, i_cell.unwrap_or(0), i_height + 1) {
                        Ok(()) => ErrorCode::OK,
                        Err(e) => e,
                    },
                    None => ErrorCode::OK,
                }
            }
            Err(e) => e,
        };
        let rc2 = self.node_release(db, par);
        if rc == ErrorCode::OK {
            rc = rc2;
        }
        ok(rc)?;
        let i_node = self.node(n).i_node;
        let p = self.stmt(st::DELETE_NODE);
        p.bind_int64(db, 1, i_node);
        p.step(db);
        ok(p.reset(db))?;
        let p = self.stmt(st::DELETE_PARENT);
        p.bind_int64(db, 1, i_node);
        p.step(db);
        ok(p.reset(db))?;
        self.node_hash_delete(n);
        let d = self.deleted;
        let nd = self.node_mut(n);
        nd.i_node = i64::from(i_height);
        nd.next = d;
        nd.n_ref += 1;
        self.deleted = Some(n);
        Ok(())
    }

    /// `fixBoundingBox`
    fn fix_bounding_box(&mut self, n: usize) -> Result<(), ErrorCode> {
        if let Some(par) = self.node(n).parent {
            let n_cell = self.ncell(n);
            let mut bx = self.node_get_cell(n, 0);
            for ii in 1..n_cell {
                let c = self.node_get_cell(n, ii);
                self.cell_union(&mut bx, &c);
            }
            bx.i_rowid = self.node(n).i_node;
            let i = self.node_parent_index(n)?.unwrap_or(0);
            self.node_overwrite_cell(par, &bx, i);
            self.fix_bounding_box(par)?;
        }
        Ok(())
    }

    /// `deleteCell`
    fn delete_cell(
        &mut self,
        db: &mut Connection,
        n: usize,
        i_cell: usize,
        i_height: i32,
    ) -> Result<(), ErrorCode> {
        self.fix_leaf_parent(db, n)?;
        self.node_delete_cell(n, i_cell);
        if self.node(n).parent.is_some() {
            if self.ncell(n) < self.min_cells() {
                self.remove_node(db, n, i_height)?;
            } else {
                self.fix_bounding_box(n)?;
            }
        }
        Ok(())
    }

    /// `rtreeInsertCell`
    fn insert_cell(
        &mut self,
        db: &mut Connection,
        n: usize,
        cell: &Cell,
        i_height: i32,
    ) -> Result<(), ErrorCode> {
        if i_height > 0 {
            if let Some(&c) = self.hash.get(&cell.i_rowid) {
                let par = self.node(c).parent;
                self.node_release(db, par);
                self.node_reference(Some(n));
                self.node_mut(c).parent = Some(n);
            }
        }
        if self.node_insert_cell(n, cell) {
            self.split_node(db, n, cell, i_height)
        } else {
            self.adjust_tree(n, cell)?;
            let i_node = self.node(n).i_node;
            let which = if i_height == 0 {
                st::WRITE_ROWID
            } else {
                st::WRITE_PARENT
            };
            ok(self.mapping_write(db, which, cell.i_rowid, i_node))
        }
    }

    /// `reinsertNodeContent`
    fn reinsert_node_content(&mut self, db: &mut Connection, n: usize) -> Result<(), ErrorCode> {
        let n_cell = self.ncell(n);
        let h = self.node(n).i_node as i32;
        for ii in 0..n_cell {
            let cell = self.node_get_cell(n, ii);
            let ins = self.choose_leaf(db, &cell, h)?;
            let r = self.insert_cell(db, ins, &cell, h);
            let rc2 = self.node_release(db, Some(ins));
            r?;
            ok(rc2)?;
        }
        Ok(())
    }

    /// `rtreeNewRowid`
    fn new_rowid(&mut self, db: &mut Connection) -> Result<i64, ErrorCode> {
        let p = self.stmt(st::WRITE_ROWID);
        p.bind_null(db, 1);
        p.bind_null(db, 2);
        p.step(db);
        let rc = p.reset(db);
        let r = db.last_rowid;
        ok(rc).map(|()| r)
    }

    /// `rtreeDeleteRowid`
    fn delete_rowid(&mut self, db: &mut Connection, i_delete: i64) -> Result<(), ErrorCode> {
        let mut root = None;
        let mut rc = match self.node_acquire(db, 1, None) {
            Ok(r) => {
                root = Some(r);
                ErrorCode::OK
            }
            Err(e) => e,
        };
        let mut leaf = None;
        if rc == ErrorCode::OK {
            match self.find_leaf_node(db, i_delete) {
                Ok(l) => leaf = l.map(|x| x.0),
                Err(e) => rc = e,
            }
        }
        if let (ErrorCode::OK, Some(lf)) = (rc, leaf) {
            rc = match self.node_rowid_index(lf, i_delete) {
                Ok(i_cell) => match self.delete_cell(db, lf, i_cell, 0) {
                    Ok(()) => ErrorCode::OK,
                    Err(e) => e,
                },
                Err(e) => e,
            };
            let rc2 = self.node_release(db, Some(lf));
            if rc == ErrorCode::OK {
                rc = rc2;
            }
        }
        if rc == ErrorCode::OK {
            let p = self.stmt(st::DELETE_ROWID);
            p.bind_int64(db, 1, i_delete);
            p.step(db);
            rc = p.reset(db);
        }
        if let (ErrorCode::OK, Some(rt)) = (rc, root) {
            if self.i_depth > 0 && self.ncell(rt) == 1 {
                let i_child = self.node_get_rowid(rt, 0);
                let mut child = None;
                rc = match self.node_acquire(db, i_child, Some(rt)) {
                    Ok(c) => {
                        child = Some(c);
                        let d = self.i_depth;
                        match self.remove_node(db, c, d - 1) {
                            Ok(()) => ErrorCode::OK,
                            Err(e) => e,
                        }
                    }
                    Err(e) => e,
                };
                let rc2 = self.node_release(db, child);
                if rc == ErrorCode::OK {
                    rc = rc2;
                }
                if rc == ErrorCode::OK {
                    self.i_depth -= 1;
                    let d = self.i_depth;
                    let nd = self.node_mut(rt);
                    write_int16(&mut nd.data, d);
                    nd.is_dirty = true;
                }
            }
        }
        while let Some(lf) = self.deleted {
            if rc == ErrorCode::OK {
                if let Err(e) = self.reinsert_node_content(db, lf) {
                    rc = e;
                }
            }
            self.deleted = self.node(lf).next;
            self.n_node_ref -= 1;
            self.free_node(lf);
        }
        if rc == ErrorCode::OK {
            rc = self.node_release(db, root);
        } else {
            self.node_release(db, root);
        }
        ok(rc)
    }

    /// `rtreeConstraintError`.  C prepares `SELECT * FROM` the table for
    /// its column names; here they come from the schema, since the table
    /// is busy in this update and could not be planned.
    fn constraint_error(&mut self, db: &mut Connection, i_col: usize) -> VtabError {
        let Some(tab) = crate::sql::build::find_table(db, &self.z_name, Some(&self.z_db)) else {
            return VtabError::code(ErrorCode::CONSTRAINT);
        };
        let cn = |k: usize| {
            String::from_utf8_lossy(tab.cols.get(k).map_or(&b""[..], |c| &c.name)).into_owned()
        };
        let name = String::from_utf8_lossy(&self.z_name).into_owned();
        let msg = if i_col == 0 {
            format!("UNIQUE constraint failed: {name}.{}", cn(0))
        } else {
            format!(
                "rtree constraint failed: {name}.({}<={})",
                cn(i_col),
                cn(i_col + 1)
            )
        };
        VtabError::new(ErrorCode::CONSTRAINT, msg)
    }
}

/// `rtreeValueDown`
fn value_down(v: &Mem) -> f32 {
    let d = v.real_value();
    let mut f = d as f32;
    if f64::from(f) > d {
        let x = f.to_bits();
        f = f32::from_bits(if x & 0x8000_0000 != 0 { x + 1 } else { x - 1 });
    }
    f
}

/// `rtreeValueUp`
fn value_up(v: &Mem) -> f32 {
    let d = v.real_value();
    let mut f = d as f32;
    if f64::from(f) < d {
        let x = f.to_bits();
        f = f32::from_bits(if x & 0x8000_0000 != 0 { x - 1 } else { x + 1 });
    }
    f
}

// ---------------------------------------------------------------------------
// The table
// ---------------------------------------------------------------------------

/// The `sqlite3_vtab` of an r-tree.
#[derive(Debug)]
pub(crate) struct RtreeVtab {
    pub(crate) tree: Shared,
    /// A geopoly table (`geopolyModule`).
    pub(crate) geo: bool,
}

impl RtreeVtab {
    /// `rtreeBestIndex`
    pub(crate) fn best_index_impl(&mut self, p: &mut IndexInfo) -> VtabResult<()> {
        let t = lock(&self.tree);
        let b_match = p.constraints.iter().any(|c| c.op == constraint_op::MATCH);
        let mut idx: Vec<u8> = Vec::new();
        let max = RTREE_MAX_DIMENSIONS * 8;
        let mut ii = 0;
        while ii < p.constraints.len() && idx.len() < max {
            let c = p.constraints[ii];
            if !b_match && c.usable && c.i_column <= 0 && c.op == constraint_op::EQ {
                for u in p.usage.iter_mut().take(ii) {
                    u.argv_index = 0;
                    u.omit = false;
                }
                p.idx_num = 1;
                p.usage[ii].argv_index = 1;
                p.usage[ii].omit = true;
                p.estimated_cost = 30.0;
                p.estimated_rows = 1;
                p.idx_flags = scan_flag::UNIQUE;
                return Ok(());
            }
            if c.usable
                && ((c.i_column > 0 && c.i_column <= i32::from(t.n_dim2))
                    || c.op == constraint_op::MATCH)
            {
                let (op, omit) = match c.op {
                    constraint_op::EQ => (RTREE_EQ, false),
                    constraint_op::GT => (RTREE_GT, false),
                    constraint_op::LE => (RTREE_LE, true),
                    constraint_op::LT => (RTREE_LT, false),
                    constraint_op::GE => (RTREE_GE, true),
                    constraint_op::MATCH => (RTREE_MATCH, true),
                    _ => (0, true),
                };
                if op != 0 {
                    idx.push(op);
                    idx.push((c.i_column - 1 + i32::from(b'0')) as u8);
                    p.usage[ii].argv_index = (idx.len() / 2) as i32;
                    p.usage[ii].omit = omit;
                }
            }
            ii += 1;
        }
        p.idx_num = 2;
        if !idx.is_empty() {
            p.idx_str = Some(idx.clone());
        }
        let n_row = t.n_row_est >> (idx.len() / 2);
        p.estimated_cost = 6.0 * n_row as f64;
        p.estimated_rows = n_row;
        Ok(())
    }

    /// `rtreeOpen`
    pub(crate) fn open_impl(&mut self) -> Box<dyn VTabCursor> {
        lock(&self.tree).n_cursor += 1;
        Box::new(Cursor {
            tree: self.tree.clone(),
            geo: self.geo,
            at_eof: false,
            b_point: false,
            b_aux_valid: false,
            i_strategy: 0,
            constraints: Vec::new(),
            points: Vec::new(),
            read_aux: None,
            s_point: SearchPoint::default(),
            a_node: [None; RTREE_CACHE_SZ],
            an_queue: [0; RTREE_MAX_DEPTH as usize + 2],
        })
    }

    /// `rtreeUpdate`
    pub(crate) fn update_impl(&mut self, db: &mut Connection, a: &mut [Mem]) -> VtabResult<i64> {
        let tree = self.tree.clone();
        let mut t = lock(&tree);
        let t = &mut *t;
        if t.n_node_ref != 0 {
            return Err(verr(ErrorCode::LOCKED_VTAB));
        }
        let n_data = a.len();
        let mut cell = Cell::default();
        let mut have_rowid = false;
        let mut rowid = 0;
        if n_data > 1 {
            let nn = (n_data - 4).min(usize::from(t.n_dim2));
            let mut ii = 0;
            while ii < nn {
                if t.e_coord_type == RTREE_COORD_REAL32 {
                    let (lo, hi) = (value_down(&a[ii + 3]), value_up(&a[ii + 4]));
                    cell.coord[ii] = lo.to_bits();
                    cell.coord[ii + 1] = hi.to_bits();
                    if lo > hi {
                        return Err(t.constraint_error(db, ii + 1));
                    }
                } else {
                    let (lo, hi) = (value_int32(&a[ii + 3]), value_int32(&a[ii + 4]));
                    cell.coord[ii] = lo as u32;
                    cell.coord[ii + 1] = hi as u32;
                    if lo > hi {
                        return Err(t.constraint_error(db, ii + 1));
                    }
                }
                ii += 2;
            }
            if a[2].value_type() != datatype::NULL {
                cell.i_rowid = a[2].int_value();
                if a[0].value_type() == datatype::NULL || a[0].int_value() != cell.i_rowid {
                    let p = t.stmt(st::READ_ROWID);
                    p.bind_int64(db, 1, cell.i_rowid);
                    let steprc = p.step(db);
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
                have_rowid = true;
            }
        }
        if a[0].value_type() != datatype::NULL {
            let d = a[0].int_value();
            t.delete_rowid(db, d).map_err(verr)?;
        }
        if n_data > 1 {
            if !have_rowid {
                cell.i_rowid = t.new_rowid(db).map_err(verr)?;
            }
            rowid = cell.i_rowid;
            let leaf = t.choose_leaf(db, &cell, 0).map_err(verr)?;
            let r = t.insert_cell(db, leaf, &cell, 0);
            let rc2 = t.node_release(db, Some(leaf));
            r.map_err(verr)?;
            ok(rc2).map_err(verr)?;
            if t.n_aux != 0 {
                let n_aux = usize::from(t.n_aux);
                let base = usize::from(t.n_dim2) + 3;
                let up = t.write_aux.as_mut().expect("prepared");
                up.bind_int64(db, 1, rowid);
                for jj in 0..n_aux {
                    up.bind_value(db, jj as i32 + 2, &a[base + jj]);
                }
                step(up, db);
                ok(up.reset(db)).map_err(verr)?;
            }
        }
        Ok(rowid)
    }

    /// `rtreeEndTransaction`
    fn end_transaction(&mut self, db: &mut Connection) {
        let mut t = lock(&self.tree);
        t.in_wr_trans = false;
        t.node_blob_reset(db);
    }
}

impl VTab for RtreeVtab {
    fn best_index(&mut self, p: &mut IndexInfo) -> VtabResult<()> {
        if self.geo {
            geopoly::best_index(p);
            return Ok(());
        }
        self.best_index_impl(p)
    }

    fn find_function(&self, n_arg: i32, name: &[u8]) -> Option<(i32, FuncImpl)> {
        if self.geo {
            geopoly::find_function(n_arg, name)
        } else {
            None
        }
    }

    fn open(&mut self) -> VtabResult<Box<dyn VTabCursor>> {
        Ok(self.open_impl())
    }

    /// `rtreeDestroy`
    fn destroy(&mut self, db: &mut Connection) -> VtabResult<()> {
        let (z_db, z_name) = {
            let mut t = lock(&self.tree);
            t.node_blob_reset(db);
            (t.z_db.clone(), t.z_name.clone())
        };
        let sql = mprintf_internal(
            i64::MAX,
            b"DROP TABLE '%q'.'%q_node';DROP TABLE '%q'.'%q_rowid';DROP TABLE '%q'.'%q_parent';",
            &[
                Arg::from(&z_db[..]),
                Arg::from(&z_name[..]),
                Arg::from(&z_db[..]),
                Arg::from(&z_name[..]),
                Arg::from(&z_db[..]),
                Arg::from(&z_name[..]),
            ],
        )
        .unwrap_or_default();
        db.exec(&sql, None).map_err(|(rc, _)| verr(rc))?;
        lock(&self.tree).finalize(db);
        Ok(())
    }

    fn writable(&self) -> bool {
        true
    }

    fn update(&mut self, db: &mut Connection, args: &mut [Mem]) -> VtabResult<i64> {
        if self.geo {
            return self.geopoly_update(db, args);
        }
        self.update_impl(db, args)
    }

    fn transactional(&self) -> bool {
        true
    }

    fn begin(&mut self, _db: &mut Connection) -> VtabResult<()> {
        lock(&self.tree).in_wr_trans = true;
        Ok(())
    }

    fn sync(&mut self, db: &mut Connection) -> VtabResult<()> {
        self.end_transaction(db);
        Ok(())
    }

    fn commit(&mut self, db: &mut Connection) -> VtabResult<()> {
        self.end_transaction(db);
        Ok(())
    }

    fn rollback(&mut self, db: &mut Connection) -> VtabResult<()> {
        self.end_transaction(db);
        Ok(())
    }

    /// `rtreeSavepoint`
    fn savepoint(&mut self, db: &mut Connection, _i: i32) -> VtabResult<()> {
        let mut t = lock(&self.tree);
        let iwt = t.in_wr_trans;
        t.in_wr_trans = false;
        t.node_blob_reset(db);
        t.in_wr_trans = iwt;
        Ok(())
    }

    fn renamable(&self) -> bool {
        true
    }

    /// `rtreeRename`
    fn rename(&mut self, db: &mut Connection, new_name: &[u8]) -> VtabResult<()> {
        let (z_db, z_name) = {
            let mut t = lock(&self.tree);
            t.node_blob_reset(db);
            (t.z_db.clone(), t.z_name.clone())
        };
        let mut args = Vec::new();
        for _ in 0..3 {
            args.push(Arg::from(&z_db[..]));
            args.push(Arg::from(&z_name[..]));
            args.push(Arg::from(new_name));
        }
        let sql = mprintf_internal(
            i64::MAX,
            b"ALTER TABLE %Q.'%q_node'   RENAME TO \"%w_node\";ALTER TABLE %Q.'%q_parent' RENAME TO \"%w_parent\";ALTER TABLE %Q.'%q_rowid'  RENAME TO \"%w_rowid\";",
            &args,
        )
        .unwrap_or_default();
        db.exec(&sql, None).map_err(|(rc, _)| verr(rc))
    }

    fn has_integrity(&self) -> bool {
        true
    }

    /// `rtreeIntegrity`
    fn integrity(
        &mut self,
        db: &mut Connection,
        _s: &[u8],
        _t: &[u8],
        _f: i32,
    ) -> Option<VtabResult<Option<Vec<u8>>>> {
        let (z_db, z_name) = {
            let t = lock(&self.tree);
            (t.z_db.clone(), t.z_name.clone())
        };
        let known = {
            let t = lock(&self.tree);
            (usize::from(t.n_dim), t.e_coord_type == RTREE_COORD_INT32)
        };
        Some(match check_table(db, &z_db, &z_name, Some(known)) {
            Ok(Some(r)) => {
                let mut m = format!(
                    "In RTree {}.{}:\n",
                    String::from_utf8_lossy(&z_db),
                    String::from_utf8_lossy(&z_name)
                )
                .into_bytes();
                m.extend_from_slice(&r);
                Ok(Some(m))
            }
            Ok(None) => Ok(None),
            Err(rc) => Err(verr(rc)),
        })
    }
}

impl Rtree {
    /// The end of `rtreeRelease`: the statements and the blob.
    pub(crate) fn finalize(&mut self, db: &mut Connection) {
        self.node_blob_reset(db);
        for s in self.stmts.iter_mut() {
            if let Some(s) = s.0.take() {
                s.finalize(db);
            }
        }
        if let Some(s) = self.write_aux.take() {
            s.finalize(db);
        }
    }
}

// ---------------------------------------------------------------------------
// Creating and connecting
// ---------------------------------------------------------------------------

/// `rtreeModule`, with its `pAux`: the coordinate type.
#[derive(Debug)]
struct RtreeModule(u8);

impl Module for RtreeModule {
    fn connect(&self, db: &mut Connection, args: &[Vec<u8>]) -> VtabResult<Box<dyn VTab>> {
        rtree_init(db, self.0, args, false)
    }

    fn create(&self, db: &mut Connection, args: &[Vec<u8>]) -> VtabResult<Box<dyn VTab>> {
        rtree_init(db, self.0, args, true)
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

fn errmsg(db: &Connection) -> Vec<u8> {
    db.errmsg()
}

/// `getIntFromStmt`
fn get_int_from_stmt(db: &mut Connection, sql: &[u8]) -> Result<i32, ErrorCode> {
    match db.prepare_v2(sql) {
        Ok((Some(mut s), _)) => {
            let mut v = 0;
            if step(&mut s, db) == ErrorCode::ROW {
                v = s.column_int(db, 0);
            }
            ok(s.finalize(db)).map(|()| v)
        }
        Ok((None, _)) => Ok(0),
        Err(rc) => Err(rc),
    }
}

/// `rtreeQueryStat1`
fn query_stat1(db: &mut Connection, t: &mut Rtree) -> ErrorCode {
    let z_db = String::from_utf8_lossy(&t.z_db).into_owned();
    if let Err(rc) = db.table_column_metadata(Some(&z_db), "sqlite_stat1", None) {
        t.n_row_est = RTREE_DEFAULT_ROWEST;
        return if rc == ErrorCode::ERROR {
            ErrorCode::OK
        } else {
            rc
        };
    }
    let sql = mprintf_internal(
        i64::MAX,
        b"SELECT stat FROM %Q.sqlite_stat1 WHERE tbl = '%q_rowid'",
        &[Arg::from(&t.z_db[..]), Arg::from(&t.z_name[..])],
    )
    .unwrap_or_default();
    let mut n_row = RTREE_MIN_ROWEST;
    let rc = match db.prepare_v2(&sql) {
        Ok((Some(mut s), _)) => {
            if step(&mut s, db) == ErrorCode::ROW {
                n_row = s.column_int64(db, 0);
            }
            s.finalize(db)
        }
        Ok((None, _)) => ErrorCode::OK,
        Err(rc) => rc,
    };
    t.n_row_est = n_row.max(RTREE_MIN_ROWEST);
    rc
}

/// `rtreeSqlInit`
fn sql_init(
    db: &mut Connection,
    t: &mut Rtree,
    z_db: &[u8],
    z_prefix: &[u8],
    is_create: bool,
) -> ErrorCode {
    let pf =
        |fmt: &[u8], args: &[Arg<'_>]| mprintf_internal(i64::MAX, fmt, args).unwrap_or_default();
    if is_create {
        let mut z = pf(
            b"CREATE TABLE \"%w\".\"%w_rowid\"(rowid INTEGER PRIMARY KEY,nodeno",
            &[Arg::from(z_db), Arg::from(z_prefix)],
        );
        for ii in 0..t.n_aux {
            z.extend_from_slice(format!(",a{ii}").as_bytes());
        }
        z.extend(pf(
            b");CREATE TABLE \"%w\".\"%w_node\"(nodeno INTEGER PRIMARY KEY,data);",
            &[Arg::from(z_db), Arg::from(z_prefix)],
        ));
        z.extend(pf(
            b"CREATE TABLE \"%w\".\"%w_parent\"(nodeno INTEGER PRIMARY KEY,parentnode);",
            &[Arg::from(z_db), Arg::from(z_prefix)],
        ));
        z.extend(pf(
            b"INSERT INTO \"%w\".\"%w_node\"VALUES(1,zeroblob(%d))",
            &[
                Arg::from(z_db),
                Arg::from(z_prefix),
                Arg::Int(t.i_node_size as i64),
            ],
        ));
        if let Err((rc, _)) = db.exec(&z, None) {
            return rc;
        }
    }
    const SQL: [&[u8]; 8] = [
        b"INSERT OR REPLACE INTO '%q'.'%q_node' VALUES(?1, ?2)",
        b"DELETE FROM '%q'.'%q_node' WHERE nodeno = ?1",
        b"SELECT nodeno FROM '%q'.'%q_rowid' WHERE rowid = ?1",
        b"INSERT OR REPLACE INTO '%q'.'%q_rowid' VALUES(?1, ?2)",
        b"DELETE FROM '%q'.'%q_rowid' WHERE rowid = ?1",
        b"SELECT parentnode FROM '%q'.'%q_parent' WHERE nodeno = ?1",
        b"INSERT OR REPLACE INTO '%q'.'%q_parent' VALUES(?1, ?2)",
        b"DELETE FROM '%q'.'%q_parent' WHERE nodeno = ?1",
    ];
    let f = prep::PERSISTENT | prep::NO_VTAB;
    let mut rc = query_stat1(db, t);
    let mut i = 0;
    while i < SQL.len() && rc == ErrorCode::OK {
        let fmt: &[u8] = if i != 3 || t.n_aux == 0 {
            SQL[i]
        } else {
            b"INSERT INTO\"%w\".\"%w_rowid\"(rowid,nodeno)VALUES(?1,?2)ON CONFLICT(rowid)DO UPDATE SET nodeno=excluded.nodeno"
        };
        let sql = pf(fmt, &[Arg::from(z_db), Arg::from(z_prefix)]);
        match db.prepare_v3(&sql, f) {
            Ok((s, _)) => t.stmts[i] = Stmt(s),
            Err(e) => rc = e,
        }
        i += 1;
    }
    if t.n_aux != 0 && rc != ErrorCode::NOMEM {
        t.z_read_aux_sql = Some(pf(
            b"SELECT * FROM \"%w\".\"%w_rowid\" WHERE rowid=?1",
            &[Arg::from(z_db), Arg::from(z_prefix)],
        ));
        let mut z = pf(
            b"UPDATE \"%w\".\"%w_rowid\"SET ",
            &[Arg::from(z_db), Arg::from(z_prefix)],
        );
        for ii in 0..t.n_aux {
            if ii != 0 {
                z.push(b',');
            }
            if ii < u16::from(t.n_aux_not_null) {
                z.extend_from_slice(format!("a{ii}=coalesce(?{},a{ii})", ii + 2).as_bytes());
            } else {
                z.extend_from_slice(format!("a{ii}=?{}", ii + 2).as_bytes());
            }
        }
        z.extend_from_slice(b" WHERE rowid=?1");
        match db.prepare_v3(&z, f) {
            Ok((s, _)) => {
                t.write_aux = s;
                rc = ErrorCode::OK;
            }
            Err(e) => rc = e,
        }
    }
    rc
}

/// `getNodeSize`
fn get_node_size(db: &mut Connection, t: &mut Rtree, is_create: bool) -> Result<(), VtabError> {
    if is_create {
        let sql = mprintf_internal(i64::MAX, b"PRAGMA %Q.page_size", &[Arg::from(&t.z_db[..])])
            .unwrap_or_default();
        match get_int_from_stmt(db, &sql) {
            Ok(page_size) => {
                t.i_node_size = (page_size - 64).max(0) as usize;
                if 4 + t.n_bytes_per_cell * RTREE_MAXCELLS < t.i_node_size {
                    t.i_node_size = 4 + t.n_bytes_per_cell * RTREE_MAXCELLS;
                }
                Ok(())
            }
            Err(rc) => Err(VtabError::new(rc, errmsg(db))),
        }
    } else {
        let sql = mprintf_internal(
            i64::MAX,
            b"SELECT length(data) FROM '%q'.'%q_node' WHERE nodeno = 1",
            &[Arg::from(&t.z_db[..]), Arg::from(&t.z_name[..])],
        )
        .unwrap_or_default();
        match get_int_from_stmt(db, &sql) {
            Err(rc) => Err(VtabError::new(rc, errmsg(db))),
            Ok(n) => {
                t.i_node_size = n.max(0) as usize;
                if n < 512 - 64 {
                    let m = mprintf_internal(
                        i64::MAX,
                        b"undersize RTree blobs in \"%q_node\"",
                        &[Arg::from(&t.z_name[..])],
                    )
                    .unwrap_or_default();
                    Err(VtabError::new(ErrorCode::CORRUPT_VTAB, m))
                } else {
                    Ok(())
                }
            }
        }
    }
}

/// The length of the token at the start of `z` (`rtreeTokenLength`).
pub(crate) fn token_length(z: &[u8]) -> usize {
    crate::parse::tokenize::get_token(z).0.min(z.len())
}

/// `rtreeInit`
fn rtree_init(
    db: &mut Connection,
    e_coord_type: u8,
    argv: &[Vec<u8>],
    is_create: bool,
) -> VtabResult<Box<dyn VTab>> {
    const ERRS: [&str; 5] = [
        "",
        "Wrong number of columns for an rtree table",
        "Too few columns for an rtree table",
        "Too many columns for an rtree table",
        "Auxiliary rtree columns must be last",
    ];
    let argc = argv.len();
    if !(6..=RTREE_MAX_AUX_COLUMN + 3).contains(&argc) {
        return Err(VtabError::error(ERRS[2 + usize::from(argc >= 6)]));
    }
    db.vtab_config(crate::vtab::config::CONSTRAINT_SUPPORT, 1);
    db.vtab_config(crate::vtab::config::INNOCUOUS, 0);
    let mut t = Rtree::new(e_coord_type, &argv[1], &argv[2]);
    let mut sql = b"CREATE TABLE x(".to_vec();
    sql.extend_from_slice(&argv[3][..token_length(&argv[3])]);
    sql.extend_from_slice(b" INT");
    let mut ii = 4;
    while ii < argc {
        let z = &argv[ii];
        if z.first() == Some(&b'+') {
            t.n_aux += 1;
            sql.push(b',');
            sql.extend_from_slice(&z[1..1 + token_length(&z[1..])]);
        } else if t.n_aux > 0 {
            break;
        } else {
            t.n_dim2 += 1;
            sql.push(b',');
            sql.extend_from_slice(&z[..token_length(z)]);
            sql.extend_from_slice(if e_coord_type == RTREE_COORD_REAL32 {
                b" REAL"
            } else {
                b" INT"
            });
        }
        ii += 1;
    }
    sql.extend_from_slice(b");");
    if ii < argc {
        return Err(VtabError::error(ERRS[4]));
    }
    let rc = db.declare_vtab(&String::from_utf8_lossy(&sql));
    if rc != ErrorCode::OK {
        return Err(VtabError::new(rc, errmsg(db)));
    }
    t.n_dim = t.n_dim2 / 2;
    let i_err = if t.n_dim < 1 {
        2
    } else if usize::from(t.n_dim2) > RTREE_MAX_DIMENSIONS * 2 {
        3
    } else if t.n_dim2 % 2 != 0 {
        1
    } else {
        0
    };
    if i_err != 0 {
        return Err(VtabError::error(ERRS[i_err]));
    }
    t.n_bytes_per_cell = 8 + usize::from(t.n_dim2) * 4;
    finish_init(db, t, &argv[1], &argv[2], is_create, false)
}

/// The end of `rtreeInit` (and of `geopolyInit`): the node size and the
/// statements.
pub(crate) fn finish_init(
    db: &mut Connection,
    mut t: Rtree,
    z_db: &[u8],
    z_name: &[u8],
    is_create: bool,
    geo: bool,
) -> VtabResult<Box<dyn VTab>> {
    if let Err(e) = get_node_size(db, &mut t, is_create) {
        t.finalize(db);
        return Err(e);
    }
    let rc = sql_init(db, &mut t, z_db, z_name, is_create);
    if rc != ErrorCode::OK {
        let m = errmsg(db);
        t.finalize(db);
        return Err(VtabError::new(rc, m));
    }
    Ok(Box::new(RtreeVtab {
        tree: Arc::new(Mutex::new(t)),
        geo,
    }))
}

// ---------------------------------------------------------------------------
// SQL functions
// ---------------------------------------------------------------------------

/// `rtreenode()`
fn rtreenode(ctx: &mut FuncContext<'_>, a: &mut [Mem]) {
    let n_dim = a[0].int_value();
    if !(1..=5).contains(&n_dim) {
        return;
    }
    let n_dim2 = (n_dim * 2) as usize;
    let bpc = 8 + 8 * n_dim as usize;
    let Some(data) = a[1].value_blob().map(<[u8]>::to_vec) else {
        return;
    };
    if data.len() < 4 {
        return;
    }
    let ncell = read_int16(&data[2..]) as usize;
    if data.len() < 4 + ncell * bpc {
        return;
    }
    let mut out = Vec::new();
    for ii in 0..ncell {
        let off = 4 + bpc * ii;
        if ii > 0 {
            out.push(b' ');
        }
        out.extend_from_slice(format!("{{{}", read_int64(&data[off..])).as_bytes());
        for jj in 0..n_dim2 {
            let f = cf(read_coord(&data[off + 8 + 4 * jj..]));
            out.extend(
                mprintf_internal(i64::MAX, b" %g", &[Arg::Double(f64::from(f))])
                    .unwrap_or_default(),
            );
        }
        out.push(b'}');
    }
    ctx.result_text(&out);
}

/// `rtreedepth()`
fn rtreedepth(ctx: &mut FuncContext<'_>, a: &mut [Mem]) {
    let blob = if a[0].value_type() == datatype::BLOB {
        a[0].value_blob().map(<[u8]>::to_vec)
    } else {
        None
    };
    match blob {
        Some(b) if b.len() >= 2 => ctx.result_int(i64::from(read_int16(&b))),
        _ => ctx.result_error(b"Invalid argument to rtreedepth()"),
    }
}

/// `RtreeCheck`
struct Check {
    z_db: Vec<u8>,
    z_tab: Vec<u8>,
    b_int: bool,
    n_dim: usize,
    get_node: Option<Statement>,
    check_mapping: [Option<Statement>; 2],
    n_leaf: i64,
    n_non_leaf: i64,
    rc: ErrorCode,
    report: Option<Vec<u8>>,
    n_err: i32,
}

impl Check {
    /// `rtreeCheckPrepare`
    fn prepare(&mut self, db: &mut Connection, sql: &[u8]) -> Option<Statement> {
        if self.rc != ErrorCode::OK {
            return None;
        }
        match db.prepare_v2(sql) {
            Ok((s, _)) => s,
            Err(rc) => {
                self.rc = rc;
                None
            }
        }
    }

    /// `rtreeCheckAppendMsg`
    fn msg(&mut self, z: String) {
        if self.rc == ErrorCode::OK && self.n_err < 100 {
            let r = self.report.get_or_insert_with(Vec::new);
            if !r.is_empty() {
                r.push(b'\n');
            }
            r.extend_from_slice(z.as_bytes());
            self.n_err += 1;
        }
    }

    /// `rtreeCheckGetNode`
    fn get_node(&mut self, db: &mut Connection, i_node: i64) -> Option<Vec<u8>> {
        if self.rc == ErrorCode::OK && self.get_node.is_none() {
            let sql = mprintf_internal(
                i64::MAX,
                b"SELECT data FROM %Q.'%q_node' WHERE nodeno=?",
                &[Arg::from(&self.z_db[..]), Arg::from(&self.z_tab[..])],
            )
            .unwrap_or_default();
            self.get_node = self.prepare(db, &sql);
        }
        let mut ret = None;
        if self.rc == ErrorCode::OK {
            let s = self.get_node.as_mut()?;
            s.bind_int64(db, 1, i_node);
            if step(s, db) == ErrorCode::ROW {
                ret = Some(s.column_blob(db, 0).unwrap_or_default());
            }
            let rc = s.reset(db);
            if self.rc == ErrorCode::OK {
                self.rc = rc;
            }
            if self.rc == ErrorCode::OK && ret.is_none() {
                self.msg(format!("Node {i_node} missing from database"));
            }
        }
        ret
    }

    /// `rtreeCheckMapping`
    fn mapping(&mut self, db: &mut Connection, b_leaf: bool, i_key: i64, i_val: i64) {
        let k = usize::from(b_leaf);
        if self.check_mapping[k].is_none() {
            let fmt: &[u8] = if b_leaf {
                b"SELECT nodeno FROM %Q.'%q_rowid' WHERE rowid=?1"
            } else {
                b"SELECT parentnode FROM %Q.'%q_parent' WHERE nodeno=?1"
            };
            let sql = mprintf_internal(
                i64::MAX,
                fmt,
                &[Arg::from(&self.z_db[..]), Arg::from(&self.z_tab[..])],
            )
            .unwrap_or_default();
            self.check_mapping[k] = self.prepare(db, &sql);
        }
        if self.rc != ErrorCode::OK {
            return;
        }
        let Some(s) = self.check_mapping[k].as_mut() else {
            return;
        };
        s.bind_int64(db, 1, i_key);
        let rc = step(s, db);
        let tbl = if b_leaf { "%_rowid" } else { "%_parent" };
        let mut m = None;
        if rc == ErrorCode::DONE {
            m = Some(format!(
                "Mapping ({i_key} -> {i_val}) missing from {tbl} table"
            ));
        } else if rc == ErrorCode::ROW {
            let ii = s.column_int64(db, 0);
            if ii != i_val {
                m = Some(format!(
                    "Found ({i_key} -> {ii}) in {tbl} table, expected ({i_key} -> {i_val})"
                ));
            }
        }
        let rc = s.reset(db);
        if let Some(m) = m {
            self.msg(m);
        }
        if self.rc == ErrorCode::OK {
            self.rc = rc;
        }
    }

    /// `rtreeCheckCellCoord`
    fn cell_coord(&mut self, i_node: i64, i_cell: usize, cell: &[u8], parent: Option<&[u8]>) {
        for i in 0..self.n_dim {
            let c1 = read_coord(&cell[8 * i..]);
            let c2 = read_coord(&cell[8 * i + 4..]);
            let bad = if self.b_int {
                ci(c1) > ci(c2)
            } else {
                cf(c1) > cf(c2)
            };
            if bad {
                self.msg(format!(
                    "Dimension {i} of cell {i_cell} on node {i_node} is corrupt"
                ));
            }
            if let Some(p) = parent {
                let p1 = read_coord(&p[8 * i..]);
                let p2 = read_coord(&p[8 * i + 4..]);
                let out = if self.b_int {
                    ci(c1) < ci(p1) || ci(c2) > ci(p2)
                } else {
                    cf(c1) < cf(p1) || cf(c2) > cf(p2)
                };
                if out {
                    self.msg(format!(
                        "Dimension {i} of cell {i_cell} on node {i_node} is corrupt relative to parent"
                    ));
                }
            }
        }
    }

    /// `rtreeCheckNode`
    fn node(&mut self, db: &mut Connection, mut i_depth: i32, parent: Option<&[u8]>, i_node: i64) {
        let Some(a) = self.get_node(db, i_node) else {
            return;
        };
        if a.len() < 4 {
            self.msg(format!("Node {i_node} is too small ({} bytes)", a.len()));
            return;
        }
        if parent.is_none() {
            i_depth = read_int16(&a);
            if i_depth > RTREE_MAX_DEPTH {
                self.msg(format!("Rtree depth out of range ({i_depth})"));
                return;
            }
        }
        let n_cell = read_int16(&a[2..]) as usize;
        let csz = 8 + self.n_dim * 2 * 4;
        if 4 + n_cell * csz > a.len() {
            self.msg(format!(
                "Node {i_node} is too small for cell count of {n_cell} ({} bytes)",
                a.len()
            ));
            return;
        }
        for i in 0..n_cell {
            let cell = &a[4 + i * csz..];
            let i_val = read_int64(cell);
            self.cell_coord(i_node, i, &cell[8..], parent);
            if i_depth > 0 {
                self.mapping(db, false, i_val, i_node);
                let coords = cell[8..csz].to_vec();
                self.node(db, i_depth - 1, Some(&coords), i_val);
                self.n_non_leaf += 1;
            } else {
                self.mapping(db, true, i_val, i_node);
                self.n_leaf += 1;
            }
        }
    }

    /// `rtreeCheckCount`
    fn count(&mut self, db: &mut Connection, tbl: &str, n_expect: i64) {
        if self.rc != ErrorCode::OK {
            return;
        }
        let sql = mprintf_internal(
            i64::MAX,
            b"SELECT count(*) FROM %Q.'%q%s'",
            &[
                Arg::from(&self.z_db[..]),
                Arg::from(&self.z_tab[..]),
                Arg::from(tbl),
            ],
        )
        .unwrap_or_default();
        if let Some(mut s) = self.prepare(db, &sql) {
            if step(&mut s, db) == ErrorCode::ROW {
                let n = s.column_int64(db, 0);
                if n != n_expect {
                    self.msg(format!(
                        "Wrong number of entries in %{tbl} table - expected {n_expect}, actual {n}"
                    ));
                }
            }
            self.rc = s.finalize(db);
        }
    }
}

/// `rtreeCheckTable`: the problems found (`None` for none).
///
/// `known` is the number of dimensions and whether the coordinates are
/// integers, when the caller is the table itself (`xIntegrity`).  C reads
/// them from `SELECT * FROM` the table, which here would need the table
/// that is busy running the check.
fn check_table(
    db: &mut Connection,
    z_db: &[u8],
    z_tab: &[u8],
    known: Option<(usize, bool)>,
) -> Result<Option<Vec<u8>>, ErrorCode> {
    let mut c = Check {
        z_db: z_db.to_vec(),
        z_tab: z_tab.to_vec(),
        b_int: false,
        n_dim: 0,
        get_node: None,
        check_mapping: [None, None],
        n_leaf: 0,
        n_non_leaf: 0,
        rc: ErrorCode::OK,
        report: None,
        n_err: 0,
    };
    let pf = |fmt: &[u8]| {
        mprintf_internal(i64::MAX, fmt, &[Arg::from(z_db), Arg::from(z_tab)]).unwrap_or_default()
    };
    let mut n_aux = 0;
    if let Some((n_dim, b_int)) = known {
        c.n_dim = n_dim;
        c.b_int = b_int;
    } else {
        match c.prepare(db, &pf(b"SELECT * FROM %Q.'%q_rowid'")) {
            Some(s) => {
                n_aux = s.column_count() - 2;
                s.finalize(db);
            }
            None => {
                if c.rc != ErrorCode::NOMEM {
                    c.rc = ErrorCode::OK;
                }
            }
        }
        if let Some(mut s) = c.prepare(db, &pf(b"SELECT * FROM %Q.%Q")) {
            let n_dim = (s.column_count() - 1 - n_aux) / 2;
            c.n_dim = n_dim.max(0) as usize;
            if n_dim < 1 {
                c.msg("Schema corrupt or not an rtree".to_string());
            } else if step(&mut s, db) == ErrorCode::ROW {
                c.b_int = s.column_type(db, 1) == datatype::INTEGER;
            }
            let rc = s.finalize(db);
            if rc != ErrorCode::CORRUPT {
                c.rc = rc;
            }
            if n_dim < 1 {
                c.n_dim = 0;
            }
        }
    }
    if c.n_dim >= 1 {
        if c.rc == ErrorCode::OK {
            c.node(db, 0, None, 1);
        }
        let (nl, nn) = (c.n_leaf, c.n_non_leaf);
        c.count(db, "_rowid", nl);
        c.count(db, "_parent", nn);
    }
    if let Some(s) = c.get_node.take() {
        s.finalize(db);
    }
    for s in c.check_mapping.iter_mut() {
        if let Some(s) = s.take() {
            s.finalize(db);
        }
    }
    if c.rc == ErrorCode::OK {
        Ok(c.report)
    } else {
        Err(c.rc)
    }
}

/// `rtreecheck()`
fn rtreecheck(db: &mut Connection, a: &mut [Mem]) -> crate::vdbe::func::ConnFnResult {
    if a.len() != 1 && a.len() != 2 {
        return Err((
            ErrorCode::ERROR,
            b"wrong number of arguments to function rtreecheck()".to_vec(),
        ));
    }
    let t0 = a[0]
        .value_text(crate::utf::Encoding::Utf8)
        .map(<[u8]>::to_vec)
        .unwrap_or_default();
    let (z_db, z_tab) = if a.len() == 1 {
        (b"main".to_vec(), t0)
    } else {
        let t1 = a[1]
            .value_text(crate::utf::Encoding::Utf8)
            .map(<[u8]>::to_vec)
            .unwrap_or_default();
        (t0, t1)
    };
    match check_table(db, &z_db, &z_tab, None) {
        Ok(r) => Ok(Mem::from_text(
            &r.unwrap_or_else(|| b"ok".to_vec()),
            crate::utf::Encoding::Utf8,
        )),
        Err(rc) => Err((rc, rc.errstr().as_bytes().to_vec())),
    }
}

/// `sqlite3RtreeInit`: register the r-tree modules and functions on `db`.
pub fn init(db: &mut Connection) -> ErrorCode {
    let scalar = |f: fn(&mut FuncContext<'_>, &mut [Mem])| FuncImpl::Scalar(Arc::new(f));
    let mut rc = match db.create_function("rtreenode", 2, 1, scalar(rtreenode), false) {
        Ok(()) => ErrorCode::OK,
        Err(e) => e,
    };
    if rc == ErrorCode::OK {
        rc = match db.create_function("rtreedepth", 1, 1, scalar(rtreedepth), false) {
            Ok(()) => ErrorCode::OK,
            Err(e) => e,
        };
    }
    if rc == ErrorCode::OK {
        rc = db.create_connection_function(
            "rtreecheck",
            -1,
            FuncImpl::Connection(Arc::new(rtreecheck)),
        );
    }
    if rc == ErrorCode::OK {
        rc = db.create_module("rtree", Some(Arc::new(RtreeModule(RTREE_COORD_REAL32))));
    }
    if rc == ErrorCode::OK {
        rc = db.create_module("rtree_i32", Some(Arc::new(RtreeModule(RTREE_COORD_INT32))));
    }
    rc
}

/// `geomCallback`: the SQL function of a geometry or query callback.
fn geom_callback(cb: GeomCallback) -> FuncImpl {
    FuncImpl::Scalar(Arc::new(move |ctx: &mut FuncContext<'_>, a: &mut [Mem]| {
        let ma = MatchArg {
            cb: cb.clone(),
            params: a.iter().map(Mem::real_value).collect(),
            sql_params: a.to_vec(),
        };
        ctx.result_pointer(Arc::new(ma), "RtreeMatchArg");
    }))
}

impl Connection {
    /// `sqlite3_rtree_geometry_callback`: the SQL function `name` for
    /// `MATCH name(...)` constraints on r-tree tables, tested with `f`.
    pub fn rtree_geometry_callback(&mut self, name: &str, f: Arc<GeomFn>) -> ErrorCode {
        let imp = geom_callback(GeomCallback::Geom(f));
        match self.create_function(name, -1, crate::sql::callback::ANY, imp, false) {
            Ok(()) => ErrorCode::OK,
            Err(e) => e,
        }
    }

    /// `sqlite3_rtree_query_callback`: as
    /// [`rtree_geometry_callback`](Self::rtree_geometry_callback), with the
    /// newer interface that also scores the cells.
    pub fn rtree_query_callback(&mut self, name: &str, f: Arc<QueryFn>) -> ErrorCode {
        let imp = geom_callback(GeomCallback::Query(f));
        match self.create_function(name, -1, crate::sql::callback::ANY, imp, false) {
            Ok(()) => ErrorCode::OK,
            Err(e) => e,
        }
    }
}
