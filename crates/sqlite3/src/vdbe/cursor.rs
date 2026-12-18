//! VDBE cursors (`VdbeCursor`) and the column reader (`OP_Column`).
//!
//! A cursor reads a b-tree of an attached database, an ephemeral b-tree of
//! its own (shared with `OP_OpenDup` copies), or a register holding a
//! record (a pseudo-cursor).  `OP_Column` parses the record header lazily
//! and caches it until the cursor moves (`cacheStatus` against the
//! statement's `cacheCtr`), as C does.

use std::sync::Arc;

use super::mem::{Mem, flags as mf};
use super::record::{KeyInfo, serial_get_into, serial_type_len};
use crate::btree::{Btree, CursorId};
use crate::connection::Db;
use crate::error::{ErrorCode, Result};
use crate::pcache::Pgno;
use crate::utf::Encoding;

/// `CACHE_STALE`: the cached header is not valid.
pub const CACHE_STALE: u32 = 0;

/// `OPFLAG_BYTELENARG`: the column only feeds `length()` or `octet_length()`.
pub const OPFLAG_BYTELENARG: u16 = 0xc0;
/// `OPFLAG_TYPEOFARG`
pub const OPFLAG_TYPEOFARG: u16 = 0x80;

/// Where a b-tree cursor's b-tree lives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BtSrc {
    /// `db->aDb[i].pBt`
    Db(usize),
    /// An ephemeral b-tree owned by the statement (slot index).
    Eph(usize),
}

/// What a cursor reads (`eCurType` and `uc`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CurKind {
    /// `CURTYPE_BTREE`
    Btree {
        /// The b-tree.
        src: BtSrc,
        /// The b-tree cursor.
        cur: CursorId,
    },
    /// `CURTYPE_PSEUDO`: the record is in register `seek_result`.
    Pseudo,
    /// `CURTYPE_SORTER`: sorter `k` of the statement (`Vdbe::sorters`).
    Sorter(usize),
    /// `CURTYPE_VTAB`: virtual-table cursor `k` of the statement
    /// (`Vdbe::vcursors`).
    Vtab(usize),
}

/// An ephemeral b-tree and the number of cursors on it.
#[derive(Debug)]
pub struct EphBtree {
    /// The b-tree.
    pub bt: Btree,
    /// Cursors open on it.
    pub refs: u32,
}

/// A cursor (`VdbeCursor`).
#[derive(Debug)]
pub struct VdbeCursor {
    /// `eCurType` and `uc`
    pub kind: CurKind,
    /// `iDb`: the database (-1 for ephemeral and pseudo cursors).
    pub i_db: i32,
    /// `nullRow`: pointing at no row.
    pub null_row: bool,
    /// `deferredMoveto`: seek to `moveto_target` before reading.
    pub deferred_moveto: bool,
    /// `isTable`: a rowid table (else an index).
    pub is_table: bool,
    /// `isEphemeral`
    pub is_ephemeral: bool,
    /// `useRandomRowid`
    pub use_random_rowid: bool,
    /// `isOrdered`
    pub is_ordered: bool,
    /// `noReuse`: `OP_OpenEphemeral` must not reuse it.
    pub no_reuse: bool,
    /// `wrFlag`
    pub wr_flag: u32,
    /// `seekOp`: the last seek (debugging aid in C).
    pub seek_op: u8,
    /// `seekHit`
    pub seek_hit: u16,
    /// `seekResult`: the last seek's result, or the record register of a
    /// pseudo-cursor.
    pub seek_result: i32,
    /// `movetoTarget`
    pub moveto_target: i64,
    /// `seqCount`
    pub seq_count: i64,
    /// `pgnoRoot`
    pub pgno_root: Pgno,
    /// `pKeyInfo`
    pub key_info: Option<Arc<KeyInfo>>,
    /// `nField`
    pub n_field: usize,
    /// `ub.aAltMap`: column map for a deferred seek (C's element 0, the
    /// count, is not kept).
    pub alt_map: Option<Vec<u32>>,
    /// `pAltCursor`: the index cursor of a deferred seek.
    pub alt_cursor: Option<usize>,
    /// `maskUsed`
    pub mask_used: u64,
    /// `cacheStatus`
    pub cache_status: u32,
    /// `payloadSize`
    pub payload_size: u32,
    /// `szRow`: how many bytes of the record are available without
    /// reading overflow pages (`None` when the header itself overflows).
    /// As C's `aRow`, they are read in place: from the cursor's page, or a
    /// pseudo-cursor's register.
    pub row_len: Option<u32>,
    /// Where those bytes are, for a b-tree cursor: the page and the offset
    /// of the payload on it.
    pub row_at: (Option<crate::pcache::PageId>, u32),
    /// `iHdrOffset`
    pub i_hdr_offset: u32,
    /// `nHdrParsed`
    pub n_hdr_parsed: u32,
    /// `aType`
    pub a_type: Vec<u32>,
    /// `aOffset`
    pub a_offset: Vec<u32>,
}

impl VdbeCursor {
    /// `allocateCursor`
    pub fn new(kind: CurKind, n_field: usize) -> VdbeCursor {
        VdbeCursor {
            kind,
            i_db: -1,
            null_row: false,
            deferred_moveto: false,
            is_table: false,
            is_ephemeral: false,
            use_random_rowid: false,
            is_ordered: false,
            no_reuse: false,
            wr_flag: 0,
            seek_op: 0,
            seek_hit: 0,
            seek_result: 0,
            moveto_target: 0,
            seq_count: 0,
            pgno_root: 0,
            key_info: None,
            n_field,
            alt_map: None,
            alt_cursor: None,
            mask_used: 0,
            cache_status: CACHE_STALE,
            payload_size: 0,
            row_len: None,
            row_at: (None, 0),
            i_hdr_offset: 0,
            n_hdr_parsed: 0,
            a_type: vec![0; n_field],
            a_offset: vec![0; n_field + 1],
        }
    }

    /// [`VdbeCursor::new`] reusing the header arrays of a closed cursor
    /// from `pool` (C allocates cursors in a register, reusing its memory).
    pub fn pooled(
        pool: &mut Vec<(Vec<u32>, Vec<u32>)>,
        kind: CurKind,
        n_field: usize,
    ) -> VdbeCursor {
        let mut c = VdbeCursor::new(kind, 0);
        let (mut t, mut o) = pool.pop().unwrap_or_default();
        t.clear();
        t.resize(n_field, 0);
        o.clear();
        o.resize(n_field + 1, 0);
        c.n_field = n_field;
        c.a_type = t;
        c.a_offset = o;
        c
    }

    /// The b-tree cursor, for a b-tree cursor.
    pub fn bt_cursor(&self) -> Option<(BtSrc, CursorId)> {
        match self.kind {
            CurKind::Btree { src, cur } => Some((src, cur)),
            CurKind::Pseudo | CurKind::Sorter(_) | CurKind::Vtab(_) => None,
        }
    }
}

/// The b-tree a cursor reads.
pub fn btree<'a>(dbs: &'a mut [Db], eph: &'a mut [Option<EphBtree>], src: BtSrc) -> &'a mut Btree {
    match src {
        BtSrc::Db(i) => dbs[i].bt.as_mut().expect("the database is open"),
        BtSrc::Eph(k) => &mut eph[k].as_mut().expect("the ephemeral b-tree is open").bt,
    }
}

/// `sqlite3VdbeFinishMoveto`
pub fn finish_moveto(c: &mut VdbeCursor, bt: &mut Btree) -> Result<()> {
    let (_, cur) = c.bt_cursor().expect("a b-tree cursor");
    let res = bt.table_moveto(cur, c.moveto_target, false)?;
    if res != 0 {
        return Err(ErrorCode::CORRUPT);
    }
    c.deferred_moveto = false;
    c.cache_status = CACHE_STALE;
    Ok(())
}

/// `sqlite3VdbeHandleMovedCursor`
pub fn handle_moved_cursor(c: &mut VdbeCursor, bt: &mut Btree) -> Result<()> {
    let (_, cur) = c.bt_cursor().expect("a b-tree cursor");
    let different = bt.cursor_restore(cur)?;
    c.cache_status = CACHE_STALE;
    if different {
        c.null_row = true;
    }
    Ok(())
}

/// `sqlite3VdbeCursorRestore`
pub fn cursor_restore(c: &mut VdbeCursor, bt: &mut Btree) -> Result<()> {
    let (_, cur) = c.bt_cursor().expect("a b-tree cursor");
    if bt.cursor_has_moved(cur) {
        handle_moved_cursor(c, bt)?;
    }
    Ok(())
}

/// How `OP_Column` ended.
#[derive(Debug)]
pub enum ColumnErr {
    /// `abort_due_to_error` with this code.
    Error(ErrorCode),
    /// `too_big`
    TooBig,
    /// `op_column_corrupt`
    Corrupt,
}

impl From<ErrorCode> for ColumnErr {
    fn from(e: ErrorCode) -> Self {
        ColumnErr::Error(e)
    }
}

/// Parameters of one `OP_Column` (after any deferred-seek redirection).
#[derive(Debug)]
pub struct ColumnArgs<'a> {
    /// P2: the column.
    pub p2: usize,
    /// P5
    pub p5: u16,
    /// P4 when it is the column's default value (`P4_MEM`).
    pub default: Option<&'a Mem>,
    /// `p->cacheCtr`
    pub cache_ctr: u32,
    /// `ENC(db)`
    pub enc: Encoding,
    /// `SQLITE_LIMIT_LENGTH`
    pub limit: i64,
}

/// The record bytes on hand (C's `aRow`): a pseudo-cursor's register, or
/// the local payload on the cursor's page.
fn row_bytes<'a>(
    c: &VdbeCursor,
    bt: &'a mut Option<&mut Btree>,
    pseudo_row: Option<&'a [u8]>,
) -> &'a [u8] {
    match (c.kind, pseudo_row, c.row_at.0) {
        (CurKind::Pseudo, Some(r), _) => r,
        (_, _, Some(page)) => {
            let start = c.row_at.1 as usize;
            let len = c.row_len.unwrap_or(0) as usize;
            &bt.as_deref_mut().expect("a b-tree cursor").page_bytes(page)[start..start + len]
        }
        _ => {
            let (_, cur) = c.bt_cursor().expect("a b-tree cursor");
            bt.as_deref_mut()
                .expect("a b-tree cursor")
                .payload_fetch(cur)
        }
    }
}

/// `OP_Column` for cursor `c`: puts the column's value in `out` (reusing
/// its buffer).  `pseudo_row` is the record in a pseudo-cursor's register.
pub fn column(
    c: &mut VdbeCursor,
    mut bt: Option<&mut Btree>,
    pseudo_row: Option<&[u8]>,
    a: &ColumnArgs<'_>,
    out: &mut Mem,
) -> std::result::Result<(), ColumnErr> {
    let p2 = a.p2;
    // A record just loaded whose header is all in the local payload: C
    // jumps straight into the header loop (op_column_read_header), which
    // reads at least one type even when the header holds none.
    let mut fresh = false;
    'restart: loop {
        if c.cache_status != a.cache_ctr {
            // (The header size of a b-tree row, read from the page as C
            // does, past an empty payload too.)
            let mut hdr_varint = None;
            if c.null_row {
                match (c.kind, pseudo_row) {
                    (CurKind::Pseudo, Some(r)) if c.seek_result > 0 => {
                        c.payload_size = r.len() as u32;
                        c.row_len = Some(r.len() as u32);
                    }
                    _ => {
                        out.reset();
                        return Ok(());
                    }
                }
            } else {
                let bt = bt.as_deref_mut().expect("a b-tree cursor");
                let (_, cur) = c.bt_cursor().expect("a b-tree cursor");
                if c.deferred_moveto {
                    finish_moveto(c, bt)?;
                } else if bt.cursor_has_moved(cur) {
                    handle_moved_cursor(c, bt)?;
                    continue 'restart;
                }
                let (size, local, hdr, page, start) = bt.row_load(cur);
                c.payload_size = size;
                c.row_len = Some(local);
                c.row_at = (Some(page), start);
                hdr_varint = Some(hdr);
            }
            c.cache_status = a.cache_ctr;
            let row_len = c.row_len.expect("just set");
            let (hdr, n) = match hdr_varint {
                Some(v) => v,
                None => {
                    // (A pseudo-cursor's record.)
                    let row = pseudo_row.unwrap_or(&[]);
                    if row.first().copied().unwrap_or(0) < 0x80 {
                        (u32::from(row.first().copied().unwrap_or(0)), 1)
                    } else {
                        let (v, n) = crate::util::varint::get_varint32(row);
                        (v, n as u32)
                    }
                }
            };
            c.a_offset[0] = hdr;
            c.i_hdr_offset = n;
            c.n_hdr_parsed = 0;
            if row_len < hdr {
                c.row_len = None;
                if hdr > 98307 || hdr > c.payload_size {
                    return Err(ColumnErr::Corrupt);
                }
            } else {
                fresh = true;
            }
        } else if let Some((_, cur)) = c.bt_cursor() {
            let bt = bt.as_deref_mut().expect("a b-tree cursor");
            if bt.cursor_has_moved(cur) {
                handle_moved_cursor(c, bt)?;
                continue 'restart;
            }
        }
        break;
    }

    let t = if c.n_hdr_parsed as usize <= p2 {
        if c.i_hdr_offset < c.a_offset[0] || fresh {
            // Read more of the header.
            let owned;
            let z: &[u8] = if c.row_len.is_some() {
                row_bytes(c, &mut bt, pseudo_row)
            } else {
                let bt = bt.as_deref_mut().expect("a b-tree cursor");
                let (_, cur) = c.bt_cursor().expect("a b-tree cursor");
                owned = bt.payload_zero_offset(cur, c.a_offset[0])?;
                &owned
            };
            let mut i = c.n_hdr_parsed as usize;
            let mut offset64 = u64::from(c.a_offset[i]);
            let mut h = c.i_hdr_offset as usize;
            let end = c.a_offset[0] as usize;
            loop {
                // (Past the end of the record, C reads on into the page;
                // the record is corrupt then whatever it finds.)
                let (tt, n) = if z.get(h).copied().unwrap_or(0) < 0x80 {
                    (u32::from(z.get(h).copied().unwrap_or(0)), 1)
                } else {
                    let (v, n) = crate::util::varint::get_varint32(&z[h..]);
                    (v, n)
                };
                h += n;
                c.a_type[i] = tt;
                offset64 += u64::from(serial_type_len(tt));
                i += 1;
                c.a_offset[i] = offset64 as u32;
                if !(i <= p2 && h < end) {
                    break;
                }
            }
            if (h >= end && (h > end || offset64 != u64::from(c.payload_size)))
                || offset64 > u64::from(c.payload_size)
            {
                if c.a_offset[0] == 0 {
                    i = 0;
                    h = end;
                } else {
                    return Err(ColumnErr::Corrupt);
                }
            }
            c.n_hdr_parsed = i as u32;
            c.i_hdr_offset = h as u32;
        }
        if c.n_hdr_parsed as usize <= p2 {
            match a.default {
                Some(m) => out.clone_from(m),
                None => out.reset(),
            }
            return Ok(());
        }
        c.a_type[p2]
    } else {
        c.a_type[p2]
    };

    let start = c.a_offset[p2] as usize;
    let end = c.a_offset[p2 + 1] as usize;
    match c.row_len {
        Some(n) if n as usize >= end => {
            // In the local payload.
            let row = row_bytes(c, &mut bt, pseudo_row);
            match t {
                10 => {
                    out.reset();
                    out.flags = mf::NULL | mf::ZERO;
                    out.n_zero = 0;
                }
                t if t >= 12 => {
                    let len = ((t - 12) / 2) as i64;
                    if len > a.limit {
                        return Err(ColumnErr::TooBig);
                    }
                    serial_get_into(row, start, t, a.enc, out);
                }
                _ => serial_get_into(row, start, t, a.enc, out),
            }
            if t >= 12 {
                out.enc = a.enc;
            }
            Ok(())
        }
        _ => {
            // On overflow pages.
            let p5 = a.p5 & OPFLAG_BYTELENARG;
            if (p5 != 0
                && (p5 == OPFLAG_TYPEOFARG || (t >= 12 && (t & 1 == 0 || p5 == OPFLAG_BYTELENARG))))
                || serial_type_len(t) == 0
            {
                // Only the type and length matter: C reads the value from a
                // fixed table rather than the overflow pages.
                let len = serial_type_len(t) as usize;
                let dummy = vec![0u8; len];
                serial_get_into(&dummy, 0, t, a.enc, out);
                out.enc = a.enc;
                return Ok(());
            }
            let len = serial_type_len(t);
            if i64::from(len) > a.limit {
                return Err(ColumnErr::TooBig);
            }
            let bt = bt.expect("a b-tree cursor");
            let (_, cur) = c.bt_cursor().expect("a b-tree cursor");
            // (sqlite3VdbeMemFromBtree, used where C does not cache the
            // value: on an index, or for a value of 4000 bytes or less.)
            if (len <= 4000 || c.key_info.is_some())
                && u64::from(len) + start as u64 > bt.max_record_size() as u64
            {
                return Err(ErrorCode::CORRUPT.into());
            }
            let mut buf = vec![0u8; len as usize];
            bt.payload(cur, start as u32, &mut buf)?;
            serial_get_into(&buf, 0, t, a.enc, out);
            out.enc = a.enc;
            Ok(())
        }
    }
}
