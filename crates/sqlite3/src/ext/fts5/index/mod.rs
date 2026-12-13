//! `fts5_index.c`: the inverted index, a log-structured set of segments
//! (b-trees of pages in the `%_data` table, with their terms in `%_idx`),
//! the in-memory hash of pending writes, merging, tombstones, and the
//! iterators that read doclists for queries.
//!
//! The C code passes around an `Fts5Index` that points at the table's
//! `Fts5Config` and the connection.  Here [`Ix`] bundles the three for
//! the duration of a call; the iterators hold no reference to the index
//! and are given one each time.  Pages (`Fts5Data`) are owned, with C's
//! padding of zero bytes after the data, so the decoders may read a few
//! bytes past the end as C does.

use std::sync::Arc;

use super::config::Fts5Config;
use super::hash::Fts5Hash;
use super::mprintf;
use crate::connection::Connection;
use crate::error::ErrorCode;
use crate::printf::Arg;
use crate::vdbe::api::{prep, Statement};
use crate::vdbe::blob::Blob;
use crate::vdbe::exec::Step;

pub(crate) mod debug;
mod iter;
mod write;

pub(crate) use iter::{Colset, Fts5Iter};
pub(crate) use write::{charlen_to_bytelen, entry_cksum, iter_clear_tokendata};

/// `FTS5_OPT_WORK_UNIT`
pub(super) const OPT_WORK_UNIT: i32 = 1000;
/// `FTS5_WORK_UNIT`
pub(super) const WORK_UNIT: i32 = 64;
/// `FTS5_MIN_DLIDX_SIZE`
pub(super) const MIN_DLIDX_SIZE: i32 = 4;
/// `FTS5_MAIN_PREFIX`
pub(crate) const MAIN_PREFIX: u8 = b'0';
/// `FTS5_MAX_LEVEL`
pub(super) const MAX_LEVEL: usize = 64;
/// `FTS5_STRUCTURE_V2`
const STRUCTURE_V2: [u8; 4] = [0xFF, 0x00, 0x00, 0x01];
/// `FTS5_AVERAGES_ROWID`
pub(super) const AVERAGES_ROWID: i64 = 1;
/// `FTS5_STRUCTURE_ROWID`
pub(super) const STRUCTURE_ROWID: i64 = 10;
const DATA_ID_B: i64 = 16;
const DATA_DLI_B: i64 = 1;
const DATA_HEIGHT_B: i64 = 5;
const DATA_PAGE_B: i64 = 31;
/// `FTS5_MAX_PGNO`
pub(super) const MAX_PGNO: i32 = 0x7FFF_FF00;
/// `FTS5_DATA_ZERO_PADDING`
pub(super) const DATA_ZERO_PADDING: usize = 8;
/// `FTS5_DATA_PADDING`
pub(super) const DATA_PADDING: usize = 20;

/// `FTS5INDEX_QUERY_*`
pub(crate) mod query {
    pub(crate) const PREFIX: i32 = 0x0001;
    pub(crate) const DESC: i32 = 0x0002;
    pub(crate) const SCAN: i32 = 0x0008;
    pub(crate) const SKIPEMPTY: i32 = 0x0010;
    pub(crate) const NOOUTPUT: i32 = 0x0020;
    pub(crate) const SKIPHASH: i32 = 0x0040;
    pub(crate) const NOTOKENDATA: i32 = 0x0080;
    pub(crate) const SCANONETERM: i32 = 0x0100;
}

/// `fts5_dri`
pub(super) const fn dri(segid: i32, dlidx: i32, height: i32, pgno: i32) -> i64 {
    ((segid as i64) << (DATA_PAGE_B + DATA_HEIGHT_B + DATA_DLI_B))
        + ((dlidx as i64) << (DATA_PAGE_B + DATA_HEIGHT_B))
        + ((height as i64) << DATA_PAGE_B)
        + (pgno as i64)
}

/// `FTS5_SEGMENT_ROWID`
pub(super) const fn segment_rowid(segid: i32, pgno: i32) -> i64 {
    dri(segid, 0, 0, pgno)
}

/// `FTS5_DLIDX_ROWID`
pub(super) const fn dlidx_rowid(segid: i32, height: i32, pgno: i32) -> i64 {
    dri(segid, 1, height, pgno)
}

/// `FTS5_TOMBSTONE_ROWID`
pub(super) const fn tombstone_rowid(segid: i32, ipg: i32) -> i64 {
    dri(segid + (1 << 16), 0, 0, ipg)
}

const _: () = assert!(DATA_ID_B == 16);

/// The byte at `i`, or 0 past the end.
#[inline]
pub(super) fn at(a: &[u8], i: usize) -> u8 {
    a.get(i).copied().unwrap_or(0)
}

/// `&a[i..]`, empty past the end.
#[inline]
pub(super) fn tail(a: &[u8], i: usize) -> &[u8] {
    &a[i.min(a.len())..]
}

/// `fts5GetU16`
pub(super) fn get_u16(a: &[u8]) -> u16 {
    (u16::from(at(a, 0)) << 8) + u16::from(at(a, 1))
}

/// `fts5PutU16`
pub(super) fn put_u16(a: &mut [u8], v: u16) {
    a[0] = (v >> 8) as u8;
    a[1] = (v & 0xFF) as u8;
}

/// `fts5GetU32`
pub(super) fn get_u32(a: &[u8]) -> u32 {
    u32::from_be_bytes([at(a, 0), at(a, 1), at(a, 2), at(a, 3)])
}

/// `fts5PutU32`
pub(super) fn put_u32(a: &mut [u8], v: u32) {
    a[..4].copy_from_slice(&v.to_be_bytes());
}

/// `fts5GetU64`
pub(super) fn get_u64(a: &[u8]) -> u64 {
    let mut b = [0u8; 8];
    for (i, x) in b.iter_mut().enumerate() {
        *x = at(a, i);
    }
    u64::from_be_bytes(b)
}

/// `fts5PutU64`
pub(super) fn put_u64(a: &mut [u8], v: u64) {
    a[..8].copy_from_slice(&v.to_be_bytes());
}

/// `fts5GetVarint32` at an offset: the value and its length.
#[inline]
pub(super) fn gv32(a: &[u8], i: usize) -> (i32, usize) {
    let (v, n) = super::get_varint32(tail(a, i));
    (v as i32, n)
}

/// `fts5GetVarint` at an offset.
#[inline]
pub(super) fn gv(a: &[u8], i: usize) -> (u64, usize) {
    super::get_varint(tail(a, i))
}

/// `fts5FastGetVarint32` at `*i` (advanced).
#[inline]
pub(super) fn fgv32(a: &[u8], i: &mut usize) -> i32 {
    super::fast_get_varint32(a, i) as i32
}

/// `Fts5Data`: a record of the `%_data` table, with `DATA_PADDING` zero
/// bytes after it.
#[derive(Debug, Clone, Default)]
pub(crate) struct Fts5Data {
    pub(super) p: Vec<u8>,
    pub(super) nn: usize,
    pub(super) sz_leaf: usize,
}

impl Fts5Data {
    /// A record with the given bytes (and the padding).
    pub(super) fn from_bytes(b: &[u8]) -> Fts5Data {
        let mut p = Vec::with_capacity(b.len() + DATA_PADDING);
        p.extend_from_slice(b);
        p.resize(b.len() + DATA_PADDING, 0);
        Fts5Data {
            p,
            nn: b.len(),
            sz_leaf: 0,
        }
    }

    /// The bytes of the record.
    pub(super) fn bytes(&self) -> &[u8] {
        &self.p[..self.nn]
    }

    /// `fts5LeafIsTermless`
    pub(super) fn is_termless(&self) -> bool {
        self.sz_leaf >= self.nn
    }

    /// `fts5LeafFirstRowidOff`
    pub(super) fn first_rowid_off(&self) -> usize {
        usize::from(get_u16(&self.p))
    }

    /// `fts5LeafFirstTermOff`
    pub(super) fn first_term_off(&self) -> usize {
        gv32(&self.p, self.sz_leaf).0 as usize
    }
}

/// `Fts5StructureSegment`
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Seg {
    pub(crate) i_segid: i32,
    pub(crate) pgno_first: i32,
    pub(crate) pgno_last: i32,
    pub(crate) i_origin1: u64,
    pub(crate) i_origin2: u64,
    pub(crate) n_pg_tombstone: i32,
    pub(crate) n_entry_tombstone: u64,
    pub(crate) n_entry: u64,
}

impl Seg {
    /// `fts5SegmentSize`
    pub(super) fn size(&self) -> i32 {
        1 + self.pgno_last - self.pgno_first
    }
}

/// `Fts5StructureLevel`
#[derive(Debug, Clone, Default)]
pub(crate) struct Level {
    pub(crate) n_merge: i32,
    pub(crate) segs: Vec<Seg>,
}

/// `Fts5Structure`: the levels of segments.  Shared (C's `nRef`) between
/// the index and its iterators; [`Arc::make_mut`] is
/// `fts5StructureMakeWritable`.
#[derive(Debug, Clone, Default)]
pub(crate) struct Structure {
    pub(crate) n_write_counter: u64,
    pub(crate) n_origin_cntr: u64,
    pub(crate) n_segment: i32,
    pub(crate) levels: Vec<Level>,
}

impl Structure {
    /// `fts5StructureDecode`: the cookie and the structure.
    pub(super) fn decode(data: &[u8], n_data: usize) -> Result<(i32, Structure), ErrorCode> {
        let cookie = super::get32(data);
        let mut i = 4;
        let mut v2 = false;
        if data[4..8] == STRUCTURE_V2 {
            i += 4;
            v2 = true;
        }
        let (n_level, k) = gv32(data, i);
        i += k;
        let (mut n_segment, k) = gv32(data, i);
        i += k;
        if !(0..=super::config::MAX_SEGMENT).contains(&n_level)
            || !(0..=super::config::MAX_SEGMENT).contains(&n_segment)
        {
            return Err(ErrorCode::CORRUPT_VTAB);
        }
        let mut s = Structure {
            n_segment,
            ..Default::default()
        };
        let (wc, k) = gv(data, i);
        s.n_write_counter = wc;
        i += k;
        let mut n_origin = 0u64;
        for i_lvl in 0..n_level {
            if i >= n_data {
                return Err(ErrorCode::CORRUPT_VTAB);
            }
            let (n_merge, k) = gv32(data, i);
            i += k;
            let (n_total, k) = gv32(data, i);
            i += k;
            if n_total < n_merge || n_total < 0 {
                return Err(ErrorCode::CORRUPT_VTAB);
            }
            // (C allocates the segments, 56 bytes each; it refuses requests
            // over SQLITE_MAX_ALLOCATION_SIZE.)
            if n_total as u64 * 56 > crate::malloc::MAX_ALLOCATION_SIZE {
                return Err(ErrorCode::NOMEM);
            }
            n_segment -= n_total;
            let mut lvl = Level {
                n_merge,
                segs: Vec::new(),
            };
            for _ in 0..n_total {
                if i >= n_data {
                    return Err(ErrorCode::CORRUPT_VTAB);
                }
                let mut sg = Seg::default();
                let (v, k) = gv32(data, i);
                sg.i_segid = v;
                i += k;
                let (v, k) = gv32(data, i);
                sg.pgno_first = v;
                i += k;
                let (v, k) = gv32(data, i);
                sg.pgno_last = v;
                i += k;
                if v2 {
                    let (v, k) = gv(data, i);
                    sg.i_origin1 = v;
                    i += k;
                    let (v, k) = gv(data, i);
                    sg.i_origin2 = v;
                    i += k;
                    let (v, k) = gv32(data, i);
                    sg.n_pg_tombstone = v;
                    i += k;
                    let (v, k) = gv(data, i);
                    sg.n_entry_tombstone = v;
                    i += k;
                    let (v, k) = gv(data, i);
                    sg.n_entry = v;
                    i += k;
                    n_origin = n_origin.max(sg.i_origin2);
                }
                if sg.pgno_last < sg.pgno_first || sg.pgno_last > MAX_PGNO {
                    return Err(ErrorCode::CORRUPT_VTAB);
                }
                lvl.segs.push(sg);
            }
            if i_lvl > 0 && s.levels[i_lvl as usize - 1].n_merge != 0 && n_total == 0 {
                return Err(ErrorCode::CORRUPT_VTAB);
            }
            if i_lvl == n_level - 1 && lvl.n_merge != 0 {
                return Err(ErrorCode::CORRUPT_VTAB);
            }
            s.levels.push(lvl);
        }
        if n_segment != 0 {
            return Err(ErrorCode::CORRUPT_VTAB);
        }
        if v2 {
            s.n_origin_cntr = n_origin + 1;
        }
        Ok((cookie, s))
    }

    /// `fts5StructureAddLevel`
    pub(super) fn add_level(&mut self) {
        self.levels.push(Level::default());
    }

    /// `fts5StructureExtendLevel` (with `bInsert`): add `n` empty segments
    /// to the start or the end of a level.
    pub(super) fn extend_level(&mut self, i_lvl: usize, n: usize, b_insert: bool) {
        let segs = &mut self.levels[i_lvl].segs;
        if b_insert {
            segs.splice(0..0, std::iter::repeat(Seg::default()).take(n));
        } else {
            segs.extend(std::iter::repeat(Seg::default()).take(n));
        }
    }
}

/// `Fts5Index`
pub(crate) struct Fts5Index {
    pub(super) z_data_tbl: Vec<u8>,
    pub(super) n_work_unit: i32,
    pub(super) hash: Option<Fts5Hash>,
    pub(super) n_pending_data: i64,
    pub(super) i_write_rowid: i64,
    pub(super) b_delete: bool,
    pub(super) n_contentless_delete: i32,
    pub(super) n_pending_row: i32,
    pub(crate) rc: ErrorCode,
    pub(super) flush_rc: ErrorCode,
    pub(super) reader: Option<Blob>,
    pub(super) writer: Option<Statement>,
    pub(super) deleter: Option<Statement>,
    pub(super) idx_writer: Option<Statement>,
    pub(super) idx_deleter: Option<Statement>,
    pub(super) idx_select: Option<Statement>,
    pub(super) idx_next_select: Option<Statement>,
    pub(super) n_read: i32,
    pub(super) delete_from_idx: Option<Statement>,
    pub(super) data_version: Option<Statement>,
    pub(super) i_struct_version: i64,
    pub(super) structure: Option<Arc<Structure>>,
}

impl Default for Fts5Index {
    fn default() -> Fts5Index {
        Fts5Index {
            z_data_tbl: Vec::new(),
            n_work_unit: 0,
            hash: None,
            n_pending_data: 0,
            i_write_rowid: 0,
            b_delete: false,
            n_contentless_delete: 0,
            n_pending_row: 0,
            rc: ErrorCode::OK,
            flush_rc: ErrorCode::OK,
            reader: None,
            writer: None,
            deleter: None,
            idx_writer: None,
            idx_deleter: None,
            idx_select: None,
            idx_next_select: None,
            n_read: 0,
            delete_from_idx: None,
            data_version: None,
            i_struct_version: 0,
            structure: None,
        }
    }
}

impl std::fmt::Debug for Fts5Index {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Fts5Index")
            .field("rc", &self.rc)
            .finish_non_exhaustive()
    }
}

/// The index with the table's configuration and the connection, for one
/// call (C's `Fts5Index` with its `pConfig` and `pConfig->db`).
pub(crate) struct Ix<'a> {
    pub(crate) p: &'a mut Fts5Index,
    pub(crate) cfg: &'a mut Fts5Config,
    pub(crate) db: &'a mut Connection,
}

/// Steps a statement: the C result code.
pub(super) fn step(s: &mut Statement, db: &mut Connection) -> ErrorCode {
    match s.step(db) {
        Ok(Step::Row) => ErrorCode::ROW,
        Ok(Step::Done) => ErrorCode::DONE,
        Err(e) => e,
    }
}

impl Ix<'_> {
    pub(super) fn ok(&self) -> bool {
        self.p.rc == ErrorCode::OK
    }

    fn name(&self) -> Vec<u8> {
        self.cfg.z_name.clone()
    }

    /// `fts5IndexCorruptRowid`
    pub(super) fn corrupt_rowid(&mut self, rowid: i64) -> ErrorCode {
        self.p.rc = ErrorCode::CORRUPT_VTAB;
        let m = mprintf(
            b"fts5: corruption found reading blob %lld from table \"%s\"",
            &[Arg::Int(rowid), Arg::from(&self.name()[..])],
        );
        self.cfg.set_errmsg(m);
        ErrorCode::CORRUPT_VTAB
    }

    /// `fts5IndexCorruptIter`
    pub(super) fn corrupt_iter(&mut self, pgno: i32, segid: i32) -> ErrorCode {
        self.p.rc = ErrorCode::CORRUPT_VTAB;
        let m = mprintf(
            b"fts5: corruption on page %d, segment %d, table \"%s\"",
            &[
                Arg::Int(i64::from(pgno)),
                Arg::Int(i64::from(segid)),
                Arg::from(&self.name()[..]),
            ],
        );
        self.cfg.set_errmsg(m);
        ErrorCode::CORRUPT_VTAB
    }

    /// `fts5IndexCorruptIdx`
    pub(super) fn corrupt_idx(&mut self) -> ErrorCode {
        self.p.rc = ErrorCode::CORRUPT_VTAB;
        let m = mprintf(
            b"fts5: corruption in table \"%s\"",
            &[Arg::from(&self.name()[..])],
        );
        self.cfg.set_errmsg(m);
        ErrorCode::CORRUPT_VTAB
    }

    /// `fts5IndexCloseReader`
    pub(crate) fn close_reader(&mut self) {
        if let Some(b) = self.p.reader.take() {
            let rc = b.close(self.db);
            if self.p.rc == ErrorCode::OK {
                self.p.rc = rc;
            }
        }
    }

    /// `fts5DataRead`
    pub(super) fn data_read(&mut self, rowid: i64) -> Option<Fts5Data> {
        if self.p.rc != ErrorCode::OK {
            return None;
        }
        let mut rc = ErrorCode::OK;
        if let Some(mut b) = self.p.reader.take() {
            rc = b.reopen(self.db, rowid);
            self.p.reader = Some(b);
            if rc != ErrorCode::OK {
                self.close_reader();
            }
            if rc == ErrorCode::ABORT {
                rc = ErrorCode::OK;
            }
        }
        if self.p.reader.is_none() && rc == ErrorCode::OK {
            let z_db = String::from_utf8_lossy(&self.cfg.z_db).into_owned();
            let tbl = String::from_utf8_lossy(&self.p.z_data_tbl).into_owned();
            match self.db.blob_open(Some(&z_db), &tbl, "block", rowid, false) {
                Ok(b) => self.p.reader = Some(b),
                Err(e) => rc = e,
            }
        }
        if rc == ErrorCode::ERROR {
            rc = self.corrupt_rowid(rowid);
        }
        let mut ret = None;
        if rc == ErrorCode::OK {
            let b = self.p.reader.as_mut().expect("open");
            let n = b.bytes() as usize;
            let mut buf = vec![0u8; n];
            rc = b.read(self.db, &mut buf, 0);
            if rc == ErrorCode::OK {
                ret = Some(Fts5Data::from_bytes(&buf));
            }
        }
        self.p.rc = rc;
        self.p.n_read += 1;
        ret
    }

    /// `fts5LeafRead`
    pub(super) fn leaf_read(&mut self, rowid: i64) -> Option<Fts5Data> {
        let mut r = self.data_read(rowid)?;
        if r.nn >= 4 {
            r.sz_leaf = usize::from(get_u16(&r.p[2..]));
        }
        if r.sz_leaf < 4 || r.sz_leaf > r.nn {
            self.corrupt_rowid(rowid);
            return None;
        }
        Some(r)
    }

    /// `fts5IndexPrepareStmt`
    pub(super) fn prepare_stmt(&mut self, sql: &[u8]) -> Option<Statement> {
        if self.p.rc != ErrorCode::OK {
            return None;
        }
        match self.db.prepare_v3(sql, prep::PERSISTENT | prep::NO_VTAB) {
            Ok((s, _)) => s,
            Err(rc) => {
                self.p.rc = if rc == ErrorCode::ERROR {
                    ErrorCode::CORRUPT
                } else {
                    rc
                };
                None
            }
        }
    }

    fn sql(&self, fmt: &[u8]) -> Vec<u8> {
        mprintf(
            fmt,
            &[
                Arg::from(&self.cfg.z_db[..]),
                Arg::from(&self.cfg.z_name[..]),
            ],
        )
    }

    /// `fts5DataWrite`
    pub(super) fn data_write(&mut self, rowid: i64, data: &[u8]) {
        if self.p.rc != ErrorCode::OK {
            return;
        }
        if self.p.writer.is_none() {
            let sql = self.sql(b"REPLACE INTO '%q'.'%q_data'(id, block) VALUES(?,?)");
            self.p.writer = self.prepare_stmt(&sql);
            if self.p.rc != ErrorCode::OK {
                return;
            }
        }
        let db = &mut *self.db;
        let s = self.p.writer.as_mut().expect("prepared");
        s.bind_int64(db, 1, rowid);
        s.bind_blob(db, 2, data);
        step(s, db);
        self.p.rc = s.reset(db);
        s.bind_null(db, 2);
    }

    /// `fts5DataDelete`
    pub(super) fn data_delete(&mut self, first: i64, last: i64) {
        if self.p.rc != ErrorCode::OK {
            return;
        }
        if self.p.deleter.is_none() {
            let sql = self.sql(b"DELETE FROM '%q'.'%q_data' WHERE id>=? AND id<=?");
            self.p.deleter = self.prepare_stmt(&sql);
            if self.p.rc != ErrorCode::OK {
                return;
            }
        }
        let db = &mut *self.db;
        let s = self.p.deleter.as_mut().expect("prepared");
        s.bind_int64(db, 1, first);
        s.bind_int64(db, 2, last);
        step(s, db);
        self.p.rc = s.reset(db);
    }

    /// `fts5DataRemoveSegment`
    pub(super) fn data_remove_segment(&mut self, seg: &Seg) {
        let segid = seg.i_segid;
        self.data_delete(segment_rowid(segid, 0), segment_rowid(segid + 1, 0) - 1);
        if seg.n_pg_tombstone != 0 {
            self.data_delete(
                tombstone_rowid(segid, 0),
                tombstone_rowid(segid, seg.n_pg_tombstone - 1),
            );
        }
        if self.p.idx_deleter.is_none() {
            let sql = self.sql(b"DELETE FROM '%q'.'%q_idx' WHERE segid=?");
            self.p.idx_deleter = self.prepare_stmt(&sql);
        }
        if self.p.rc == ErrorCode::OK {
            let db = &mut *self.db;
            let s = self.p.idx_deleter.as_mut().expect("prepared");
            s.bind_int(db, 1, segid);
            step(s, db);
            self.p.rc = s.reset(db);
        }
    }

    /// `fts5StructureReadUncached`
    fn structure_read_uncached(&mut self) -> Option<Structure> {
        let data = self.data_read(STRUCTURE_ROWID);
        let mut ret = None;
        if self.p.rc == ErrorCode::OK {
            let data = data.expect("read");
            match Structure::decode(&data.p, data.nn) {
                Ok((cookie, s)) => {
                    ret = Some(s);
                    if self.cfg.pgsz == 0 || self.cfg.i_cookie != cookie {
                        self.p.rc = self.cfg.load(self.db, cookie);
                    }
                }
                Err(rc) => {
                    self.p.rc = rc;
                    if rc == ErrorCode::CORRUPT_VTAB {
                        let m = mprintf(
                            b"fts5: corrupt structure record for table \"%s\"",
                            &[Arg::from(&self.name()[..])],
                        );
                        self.cfg.set_errmsg(m);
                    }
                }
            }
            if self.p.rc != ErrorCode::OK {
                ret = None;
            }
        }
        ret
    }

    /// `fts5IndexDataVersion`
    pub(super) fn data_version(&mut self) -> i64 {
        let mut v = 0;
        if self.p.rc == ErrorCode::OK {
            if self.p.data_version.is_none() {
                let sql = mprintf(b"PRAGMA %Q.data_version", &[Arg::from(&self.cfg.z_db[..])]);
                self.p.data_version = self.prepare_stmt(&sql);
                if self.p.rc != ErrorCode::OK {
                    return 0;
                }
            }
            let db = &mut *self.db;
            let s = self.p.data_version.as_mut().expect("prepared");
            if step(s, db) == ErrorCode::ROW {
                v = s.column_int64(db, 0);
            }
            self.p.rc = s.reset(db);
        }
        v
    }

    /// `fts5StructureRead`: the structure (shared), or `None` on error.
    pub(super) fn structure_read(&mut self) -> Option<Arc<Structure>> {
        if self.p.structure.is_none() {
            self.p.i_struct_version = self.data_version();
            if self.p.rc == ErrorCode::OK {
                self.p.structure = self.structure_read_uncached().map(Arc::new);
            }
        }
        if self.p.rc != ErrorCode::OK {
            return None;
        }
        self.p.structure.clone()
    }

    /// `fts5StructureInvalidate`
    pub(super) fn structure_invalidate(&mut self) {
        self.p.structure = None;
    }

    /// `fts5StructureWrite`
    pub(super) fn structure_write(&mut self, s: &Structure) {
        if self.p.rc != ErrorCode::OK {
            return;
        }
        let mut buf = vec![0u8; 4];
        let cookie = self.cfg.i_cookie.max(0);
        super::put32(&mut buf, cookie);
        if s.n_origin_cntr > 0 {
            buf.extend_from_slice(&STRUCTURE_V2);
        }
        let av = |b: &mut Vec<u8>, v: u64| crate::util::varint::push_varint(b, v);
        av(&mut buf, s.levels.len() as u64);
        av(&mut buf, s.n_segment as u64);
        av(&mut buf, s.n_write_counter);
        for lvl in &s.levels {
            av(&mut buf, lvl.n_merge as u64);
            av(&mut buf, lvl.segs.len() as u64);
            for sg in &lvl.segs {
                av(&mut buf, sg.i_segid as u64);
                av(&mut buf, sg.pgno_first as u64);
                av(&mut buf, sg.pgno_last as u64);
                if s.n_origin_cntr > 0 {
                    av(&mut buf, sg.i_origin1);
                    av(&mut buf, sg.i_origin2);
                    av(&mut buf, sg.n_pg_tombstone as u64);
                    av(&mut buf, sg.n_entry_tombstone);
                    av(&mut buf, sg.n_entry);
                }
            }
        }
        self.data_write(STRUCTURE_ROWID, &buf);
    }

    /// `fts5StructurePromoteTo`
    fn structure_promote_to(&mut self, s: &mut Structure, i_promote: usize, sz_promote: i32) {
        if s.levels[i_promote].n_merge != 0 {
            return;
        }
        for il in i_promote + 1..s.levels.len() {
            if s.levels[il].n_merge != 0 {
                return;
            }
            let mut is = s.levels[il].segs.len() as isize - 1;
            while is >= 0 {
                let sg = s.levels[il].segs[is as usize];
                if sg.size() > sz_promote {
                    return;
                }
                s.levels[i_promote].segs.insert(0, sg);
                s.levels[il].segs.truncate(is as usize);
                is -= 1;
            }
        }
    }

    /// `fts5StructurePromote`
    pub(super) fn structure_promote(&mut self, s: &mut Structure, i_lvl: usize) {
        if self.p.rc != ErrorCode::OK {
            return;
        }
        let n_seg = s.levels[i_lvl].segs.len();
        if n_seg == 0 {
            return;
        }
        let sz_seg = s.levels[i_lvl].segs[n_seg - 1].size();
        let mut i_promote: isize = -1;
        let mut sz_promote = 0;
        let mut i_tst = i_lvl as isize - 1;
        while i_tst >= 0 && s.levels[i_tst as usize].segs.is_empty() {
            i_tst -= 1;
        }
        if i_tst >= 0 {
            let sz_max = s.levels[i_tst as usize]
                .segs
                .iter()
                .map(Seg::size)
                .max()
                .unwrap_or(0);
            if sz_max >= sz_seg {
                i_promote = i_tst;
                sz_promote = sz_max;
            }
        }
        if i_promote < 0 {
            i_promote = i_lvl as isize;
            sz_promote = sz_seg;
        }
        self.structure_promote_to(s, i_promote as usize, sz_promote);
    }
}

/// `Fts5DlidxLvl`
#[derive(Debug, Default)]
pub(super) struct DlidxLvl {
    pub(super) data: Option<Fts5Data>,
    pub(super) i_off: usize,
    pub(super) b_eof: bool,
    pub(super) i_first_off: usize,
    pub(super) i_leaf_pgno: i32,
    pub(super) i_rowid: i64,
}

impl DlidxLvl {
    /// `fts5DlidxLvlNext`
    fn next(&mut self) -> bool {
        let Some(d) = self.data.as_ref() else {
            self.b_eof = true;
            return true;
        };
        if self.i_off == 0 {
            self.i_off = 1;
            let (pg, k) = gv32(&d.p, 1);
            self.i_leaf_pgno = pg;
            self.i_off += k;
            let (r, k) = gv(&d.p, self.i_off);
            self.i_rowid = r as i64;
            self.i_off += k;
            self.i_first_off = self.i_off;
        } else {
            let mut i_off = self.i_off;
            while i_off < d.nn && d.p[i_off] == 0 {
                i_off += 1;
            }
            if i_off < d.nn {
                self.i_leaf_pgno += (i_off - self.i_off) as i32 + 1;
                let (v, k) = gv(&d.p, i_off);
                i_off += k;
                self.i_rowid = self.i_rowid.wrapping_add(v as i64);
                self.i_off = i_off;
            } else {
                self.b_eof = true;
            }
        }
        self.b_eof
    }

    /// `fts5DlidxLvlPrev`
    fn prev(&mut self) -> bool {
        let i_off = self.i_off;
        if i_off <= self.i_first_off {
            self.b_eof = true;
        } else {
            self.i_off = 0;
            self.next();
            let d = self.data.as_ref().expect("data");
            let nn = d.nn;
            loop {
                let mut n_zero = 0;
                let mut ii = self.i_off;
                while ii < nn && d.p[ii] == 0 {
                    n_zero += 1;
                    ii += 1;
                }
                let (delta, k) = gv(&d.p, ii);
                ii += k;
                if ii >= i_off {
                    break;
                }
                self.i_leaf_pgno += n_zero + 1;
                self.i_rowid = self.i_rowid.wrapping_add(delta as i64);
                self.i_off = ii;
            }
        }
        self.b_eof
    }
}

/// `Fts5DlidxIter`
#[derive(Debug, Default)]
pub(super) struct DlidxIter {
    pub(super) i_segid: i32,
    pub(super) lvl: Vec<DlidxLvl>,
}

impl DlidxIter {
    /// `fts5DlidxIterRowid`
    pub(super) fn rowid(&self) -> i64 {
        self.lvl[0].i_rowid
    }

    /// `fts5DlidxIterPgno`
    pub(super) fn pgno(&self) -> i32 {
        self.lvl[0].i_leaf_pgno
    }

    /// `fts5DlidxIterEof`
    pub(super) fn eof(&self, ix: &Ix<'_>) -> bool {
        !ix.ok() || self.lvl[0].b_eof
    }

    /// `fts5DlidxIterNextR`
    fn next_r(&mut self, ix: &mut Ix<'_>, i_lvl: usize) -> bool {
        if self.lvl[i_lvl].next() && i_lvl + 1 < self.lvl.len() {
            self.next_r(ix, i_lvl + 1);
            if !self.lvl[i_lvl + 1].b_eof {
                let pg = self.lvl[i_lvl + 1].i_leaf_pgno;
                self.lvl[i_lvl] = DlidxLvl::default();
                self.lvl[i_lvl].data = ix.data_read(dlidx_rowid(self.i_segid, i_lvl as i32, pg));
                if self.lvl[i_lvl].data.is_some() {
                    self.lvl[i_lvl].next();
                }
            }
        }
        self.lvl[0].b_eof
    }

    /// `fts5DlidxIterNext`
    pub(super) fn next(&mut self, ix: &mut Ix<'_>) -> bool {
        self.next_r(ix, 0)
    }

    /// `fts5DlidxIterFirst`
    fn first(&mut self) -> bool {
        for l in &mut self.lvl {
            l.next();
        }
        self.lvl[0].b_eof
    }

    /// `fts5DlidxIterLast`
    fn last(&mut self, ix: &mut Ix<'_>) {
        let mut i = self.lvl.len() as isize - 1;
        while ix.ok() && i >= 0 {
            let iu = i as usize;
            while !self.lvl[iu].next() {}
            self.lvl[iu].b_eof = false;
            if iu > 0 {
                let pg = self.lvl[iu].i_leaf_pgno;
                self.lvl[iu - 1] = DlidxLvl::default();
                self.lvl[iu - 1].data = ix.data_read(dlidx_rowid(self.i_segid, iu as i32 - 1, pg));
            }
            i -= 1;
        }
    }

    /// `fts5DlidxIterPrevR`
    fn prev_r(&mut self, ix: &mut Ix<'_>, i_lvl: usize) -> bool {
        if self.lvl[i_lvl].prev() && i_lvl + 1 < self.lvl.len() {
            self.prev_r(ix, i_lvl + 1);
            if !self.lvl[i_lvl + 1].b_eof {
                let pg = self.lvl[i_lvl + 1].i_leaf_pgno;
                self.lvl[i_lvl] = DlidxLvl::default();
                self.lvl[i_lvl].data = ix.data_read(dlidx_rowid(self.i_segid, i_lvl as i32, pg));
                if self.lvl[i_lvl].data.is_some() {
                    while !self.lvl[i_lvl].next() {}
                    self.lvl[i_lvl].b_eof = false;
                }
            }
        }
        self.lvl[0].b_eof
    }

    /// `fts5DlidxIterPrev`
    pub(super) fn prev(&mut self, ix: &mut Ix<'_>) -> bool {
        self.prev_r(ix, 0)
    }

    /// `fts5DlidxIterInit`
    pub(super) fn init(
        ix: &mut Ix<'_>,
        b_rev: bool,
        i_segid: i32,
        i_leaf_pg: i32,
    ) -> Option<DlidxIter> {
        let mut it = DlidxIter {
            i_segid,
            lvl: Vec::new(),
        };
        let mut done = false;
        let mut i = 0;
        while ix.ok() && !done {
            let l = DlidxLvl {
                data: ix.data_read(dlidx_rowid(i_segid, i, i_leaf_pg)),
                ..Default::default()
            };
            if let Some(d) = &l.data {
                if d.p[0] & 0x0001 == 0 {
                    done = true;
                }
            }
            it.lvl.push(l);
            if it.lvl.len() > (1 << DATA_HEIGHT_B) {
                ix.p.rc = ErrorCode::CORRUPT_VTAB;
            }
            i += 1;
        }
        if ix.ok() {
            if !b_rev {
                it.first();
            } else {
                it.last(ix);
            }
        }
        if ix.ok() {
            Some(it)
        } else {
            None
        }
    }
}
