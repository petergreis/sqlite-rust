//! The b-tree layer: `btree.c`, `btreeInt.h` and `btree.h`.
//!
//! This is step 1 of the b-tree port, the read path:
//!
//! * the on-page format: decoding page headers, parsing cells and
//!   computing cell sizes, exactly as C does (including the way C clips
//!   oversized varints);
//! * opening a database file, reading page 1 (`lockBtree`), switching to
//!   WAL when the header asks for it, and read transactions;
//! * cursors: moving to the first, last, next and previous entries, seeking
//!   by rowid and by index key, reading payloads (including overflow
//!   chains), counting entries, and saving and restoring a cursor's
//!   position.
//!
//! Writing (insert, delete, balance, the freelist), auto-vacuum, the
//! integrity check and shared cache come in later steps.
//!
//! # How the C structures map
//!
//! * `MemPage` is the pager's per-page extra data ([`MemPage`], the `E` of
//!   [`Pager<E>`]); the page bytes stay in the page cache.  Pointers into a
//!   page (`aCellIdx`, `aDataOfst`, `pPayload`) become offsets.
//! * `BtShared` and `Btree` are merged into [`Btree`]: there is no shared
//!   cache yet, so each `BtShared` has exactly one `Btree`.
//! * Cursors live in an arena inside the [`Btree`] and are named by
//!   [`CursorId`] handles, so the b-tree can reach every open cursor (as
//!   `saveAllCursors` must) without shared mutable pointers.
//! * Record comparison belongs to the VDBE.  Index seeks take an
//!   [`UnpackedKey`], and index cursors carry a [`KeyInfo`] that can unpack
//!   a saved key when a cursor's position has to be restored.
//!
//! Page reads never index past the page: a corrupt page that points
//! outside itself reads zeros there instead of whatever lies beyond the
//! buffer in C, so damaged files cannot cause a panic.

use std::fmt;

pub mod backup;
mod balance;
mod check;
mod write;

pub use check::IntegrityReport;

use std::sync::{Arc, Mutex};
pub use write::{BtreePayload, APPEND, AUXDELETE, PREFORMAT, SAVEPOSITION};

use crate::error::{ErrorCode, Result};
use crate::os::{FileName, OpenFlags, Vfs};
use crate::pager::{self, Pager};
use crate::pcache::{Page, PageId, Pgno};

// ---------------------------------------------------------------------------
// Constants (btree.h, btreeInt.h)
// ---------------------------------------------------------------------------

/// `BTREE_OMIT_JOURNAL`: open flag, no rollback journal.
pub const OMIT_JOURNAL: u32 = 1;
/// `BTREE_MEMORY`: open flag, an in-memory database.
pub const MEMORY: u32 = 2;
/// `BTREE_SINGLE`: open flag, the file holds at most one b-tree.
pub const SINGLE: u32 = 4;
/// `BTREE_UNORDERED`: open flag, a hash implementation is acceptable.
pub const UNORDERED: u32 = 8;

/// `BTREE_INTKEY`: create flag, a table b-tree (64-bit integer keys).
pub const INTKEY: u32 = 1;
/// `BTREE_BLOBKEY`: create flag, an index b-tree (keys only).
pub const BLOBKEY: u32 = 2;

/// Meta-value indexes for [`Btree::get_meta`] (`BTREE_FREE_PAGE_COUNT`, ...).
pub mod meta {
    /// `BTREE_FREE_PAGE_COUNT`
    pub const FREE_PAGE_COUNT: usize = 0;
    /// `BTREE_SCHEMA_VERSION`
    pub const SCHEMA_VERSION: usize = 1;
    /// `BTREE_FILE_FORMAT`
    pub const FILE_FORMAT: usize = 2;
    /// `BTREE_DEFAULT_CACHE_SIZE`
    pub const DEFAULT_CACHE_SIZE: usize = 3;
    /// `BTREE_LARGEST_ROOT_PAGE`
    pub const LARGEST_ROOT_PAGE: usize = 4;
    /// `BTREE_TEXT_ENCODING`
    pub const TEXT_ENCODING: usize = 5;
    /// `BTREE_USER_VERSION`
    pub const USER_VERSION: usize = 6;
    /// `BTREE_INCR_VACUUM`
    pub const INCR_VACUUM: usize = 7;
    /// `BTREE_APPLICATION_ID`
    pub const APPLICATION_ID: usize = 8;
    /// `BTREE_DATA_VERSION`: a virtual meta-value.
    pub const DATA_VERSION: usize = 15;
}

/// `BTREE_WRCSR`: cursor flag, a read-write cursor.
pub const WRCSR: u32 = 0x04;
/// `BTREE_FORDELETE`: cursor flag, the cursor is for seek/delete only.
pub const FORDELETE: u32 = 0x08;

/// `PTF_INTKEY`
pub const PTF_INTKEY: u8 = 0x01;
/// `PTF_ZERODATA`
pub const PTF_ZERODATA: u8 = 0x02;
/// `PTF_LEAFDATA`
pub const PTF_LEAFDATA: u8 = 0x04;
/// `PTF_LEAF`
pub const PTF_LEAF: u8 = 0x08;

/// Transaction states (`TRANS_NONE`, `TRANS_READ`, `TRANS_WRITE`).
pub mod trans {
    /// `TRANS_NONE`
    pub const NONE: u8 = 0;
    /// `TRANS_READ`
    pub const READ: u8 = 1;
    /// `TRANS_WRITE`
    pub const WRITE: u8 = 2;
}

/// `BtShared.btsFlags` bits (`BTS_*`).
pub mod bts {
    /// `BTS_READ_ONLY`
    pub const READ_ONLY: u16 = 0x0001;
    /// `BTS_PAGESIZE_FIXED`
    pub const PAGESIZE_FIXED: u16 = 0x0002;
    /// `BTS_SECURE_DELETE`
    pub const SECURE_DELETE: u16 = 0x0004;
    /// `BTS_OVERWRITE`
    pub const OVERWRITE: u16 = 0x0008;
    /// `BTS_FAST_SECURE`
    pub const FAST_SECURE: u16 = 0x000c;
    /// `BTS_INITIALLY_EMPTY`
    pub const INITIALLY_EMPTY: u16 = 0x0010;
    /// `BTS_NO_WAL`
    pub const NO_WAL: u16 = 0x0020;
    /// `BTS_EXCLUSIVE`
    pub const EXCLUSIVE: u16 = 0x0040;
    /// `BTS_PENDING`
    pub const PENDING: u16 = 0x0080;
}

/// `BtCursor.curFlags` bits (`BTCF_*`).
pub mod btcf {
    /// `BTCF_WriteFlag`
    pub const WRITE_FLAG: u8 = 0x01;
    /// `BTCF_ValidNKey`
    pub const VALID_NKEY: u8 = 0x02;
    /// `BTCF_ValidOvfl`
    pub const VALID_OVFL: u8 = 0x04;
    /// `BTCF_AtLast`
    pub const AT_LAST: u8 = 0x08;
    /// `BTCF_Incrblob`
    pub const INCRBLOB: u8 = 0x10;
    /// `BTCF_Multiple`
    pub const MULTIPLE: u8 = 0x20;
    /// `BTCF_Pinned`
    pub const PINNED: u8 = 0x40;
}

/// Cursor states (`CURSOR_*`).
pub mod cursor_state {
    /// `CURSOR_VALID`
    pub const VALID: u8 = 0;
    /// `CURSOR_INVALID`
    pub const INVALID: u8 = 1;
    /// `CURSOR_SKIPNEXT`
    pub const SKIPNEXT: u8 = 2;
    /// `CURSOR_REQUIRESEEK`
    pub const REQUIRESEEK: u8 = 3;
    /// `CURSOR_FAULT`
    pub const FAULT: u8 = 4;
}
use cursor_state::{FAULT, INVALID, REQUIRESEEK, SKIPNEXT, VALID};

/// `BTCURSOR_MAX_DEPTH`
pub const BTCURSOR_MAX_DEPTH: usize = 20;

/// Pointer-map entry types (`PTRMAP_*`).
pub mod ptrmap {
    /// `PTRMAP_ROOTPAGE`
    pub const ROOTPAGE: u8 = 1;
    /// `PTRMAP_FREEPAGE`
    pub const FREEPAGE: u8 = 2;
    /// `PTRMAP_OVERFLOW1`
    pub const OVERFLOW1: u8 = 3;
    /// `PTRMAP_OVERFLOW2`
    pub const OVERFLOW2: u8 = 4;
    /// `PTRMAP_BTREE`
    pub const BTREE: u8 = 5;
}

/// `zMagicHeader`: the first 16 bytes of every database file.
pub const MAGIC_HEADER: &[u8; 16] = b"SQLite format 3\0";

/// `sizeof(MemPage)` in C (64-bit builds).  The pager's extra space per
/// page counts toward the cache's byte budget (a negative cache size is
/// KiB, divided by page size plus extra), so passing C's figure rather
/// than the size of the Rust struct keeps the number of cached pages, and
/// with it when dirty pages spill to the file, the same as C's.
pub const C_MEMPAGE_SIZE: usize = 136;

/// `SQLITE_DEFAULT_CACHE_SIZE`
pub const DEFAULT_CACHE_SIZE: i32 = -2000;
/// `SQLITE_DEFAULT_SYNCHRONOUS`
const DEFAULT_SYNCHRONOUS: u8 = 2;
/// `SQLITE_DEFAULT_WAL_SYNCHRONOUS`
const DEFAULT_WAL_SYNCHRONOUS: u8 = 2;
/// `PAGER_FLAGS_MASK`: the bits of the connection flags passed to the pager.
const PAGER_FLAGS_MASK: u32 = 0x38;

// ---------------------------------------------------------------------------
// Byte access that cannot run off the page
// ---------------------------------------------------------------------------

#[inline]
fn rd(d: &[u8], i: usize) -> u8 {
    d.get(i).copied().unwrap_or(0)
}

/// `get2byte`
#[inline]
fn get2(d: &[u8], i: usize) -> u32 {
    (u32::from(rd(d, i)) << 8) | u32::from(rd(d, i + 1))
}

/// `get2byteNotZero`: a 2-byte value where 0 means 65536.
#[inline]
fn get2_not_zero(d: &[u8], i: usize) -> u32 {
    ((get2(d, i).wrapping_sub(1)) & 0xffff) + 1
}

/// `get4byte`
#[inline]
fn get4(d: &[u8], i: usize) -> u32 {
    (u32::from(rd(d, i)) << 24)
        | (u32::from(rd(d, i + 1)) << 16)
        | (u32::from(rd(d, i + 2)) << 8)
        | u32::from(rd(d, i + 3))
}

/// `put2byte`
#[inline]
fn put2(d: &mut [u8], i: usize, v: u32) {
    d[i] = (v >> 8) as u8;
    d[i + 1] = v as u8;
}

/// `put4byte`
#[inline]
fn put4(d: &mut [u8], i: usize, v: u32) {
    d[i..i + 4].copy_from_slice(&v.to_be_bytes());
}

/// `sqlite3GetVarint` on page bytes; returns the value and its length.
#[inline]
fn get_varint_at(d: &[u8], at: usize) -> (u64, usize) {
    // Fast paths: a one-byte varint, or all nine bytes in range.
    if let Some(&b0) = d.get(at) {
        if b0 < 0x80 {
            return (u64::from(b0), 1);
        }
    }
    if let Some(s) = d.get(at..at + 9) {
        let mut v: u64 = 0;
        for (i, &b) in s[..8].iter().enumerate() {
            v = (v << 7) | u64::from(b & 0x7f);
            if b < 0x80 {
                return (v, i + 1);
            }
        }
        return ((v << 8) | u64::from(s[8]), 9);
    }
    let mut v: u64 = 0;
    for i in 0..8 {
        let b = rd(d, at + i);
        v = (v << 7) | u64::from(b & 0x7f);
        if b < 0x80 {
            return (v, i + 1);
        }
    }
    v = (v << 8) | u64::from(rd(d, at + 8));
    (v, 9)
}

/// The payload-size varint as the cell parsers read it: at most nine
/// bytes of seven bits each, then clipped to 32 bits.  (C reads the ninth
/// byte with only seven bits, unlike a normal varint.)  Returns the value
/// and the offset of the byte after it.
#[inline]
fn get_payload_size(d: &[u8], at: usize) -> (u32, usize) {
    if let Some(&b0) = d.get(at) {
        if b0 < 0x80 {
            return (u32::from(b0), at + 1);
        }
    }
    let mut p = at;
    let mut n = u64::from(rd(d, p));
    if n >= 0x80 {
        let end = at + 8;
        n &= 0x7f;
        loop {
            p += 1;
            n = (n << 7) | u64::from(rd(d, p) & 0x7f);
            if !(rd(d, p) >= 0x80 && p < end) {
                break;
            }
        }
        n &= 0xffff_ffff;
    }
    (n as u32, p + 1)
}

// ---------------------------------------------------------------------------
// MemPage
// ---------------------------------------------------------------------------

/// The values from `BtShared` that page decoding needs.  Each [`MemPage`]
/// keeps a copy, so a page can be re-initialised from inside the pager
/// (`pageReinit`) without reaching back into the b-tree.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BtParams {
    /// `pageSize`
    pub page_size: u32,
    /// `usableSize`
    pub usable_size: u32,
    /// `maxLocal`
    pub max_local: u16,
    /// `minLocal`
    pub min_local: u16,
    /// `maxLeaf`
    pub max_leaf: u16,
    /// `minLeaf`
    pub min_leaf: u16,
    /// `max1bytePayload`
    pub max1byte_payload: u8,
    /// `SQLITE_CellSizeCk`: check every cell's size when a page is loaded.
    pub cell_size_check: bool,
}

/// Which of C's `xParseCell` / `xCellSize` pairs a page uses.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PageKind {
    /// Table leaf: `btreeParseCellPtr`, `cellSizePtrTableLeaf`.
    TableLeaf,
    /// Table interior: `btreeParseCellPtrNoPayload`, `cellSizePtrNoPayload`.
    TableInterior,
    /// Index leaf: `btreeParseCellPtrIndex`, `cellSizePtrIdxLeaf`.
    #[default]
    IndexLeaf,
    /// Index interior: `btreeParseCellPtrIndex`, `cellSizePtr`.
    IndexInterior,
}

/// `MemPage`: the decoded header of a b-tree page.  It is the pager's
/// extra data for each page; the page content stays in the page cache.
#[derive(Debug, Clone, Default)]
pub struct MemPage {
    /// `isInit`
    pub is_init: bool,
    /// `intKey`: a table page.
    pub int_key: bool,
    /// `intKeyLeaf`: a table leaf.
    pub int_key_leaf: bool,
    /// `pgno`
    pub pgno: Pgno,
    /// `leaf`
    pub leaf: bool,
    /// `hdrOffset`: 100 on page 1, 0 elsewhere.
    pub hdr_offset: u8,
    /// `childPtrSize`: 0 on leaves, 4 on interior pages.
    pub child_ptr_size: u8,
    /// `max1bytePayload`
    pub max1byte_payload: u8,
    /// Cells that did not fit on the page (`apOvfl`/`aiOvfl`, with
    /// `nOverflow` their number): the index each would have, and a copy
    /// of the cell.  Only [`balance`](Btree) clears them.
    pub ovfl: Vec<(u16, Vec<u8>)>,
    /// `maxLocal`
    pub max_local: u16,
    /// `minLocal`
    pub min_local: u16,
    /// `cellOffset`: where the cell-pointer array starts (also `aCellIdx`).
    pub cell_offset: u16,
    /// `nFree`: free bytes, or -1 if not yet computed.
    pub n_free: i32,
    /// `nCell`
    pub n_cell: u16,
    /// `maskPage`
    pub mask_page: u16,
    /// The cell parser and sizer (`xParseCell`, `xCellSize`).
    pub kind: PageKind,
    /// The `BtShared` values the page was decoded with.
    pub bt: BtParams,
}

impl MemPage {
    /// A copy without the overflow cells (`ovfl`), for code that only
    /// reads the page's geometry: the searches copy the header at each
    /// level, and the cells would be copied for nothing.
    pub fn geometry(&self) -> MemPage {
        MemPage {
            is_init: self.is_init,
            int_key: self.int_key,
            int_key_leaf: self.int_key_leaf,
            pgno: self.pgno,
            leaf: self.leaf,
            hdr_offset: self.hdr_offset,
            child_ptr_size: self.child_ptr_size,
            max1byte_payload: self.max1byte_payload,
            ovfl: Vec::new(),
            max_local: self.max_local,
            min_local: self.min_local,
            cell_offset: self.cell_offset,
            n_free: self.n_free,
            n_cell: self.n_cell,
            mask_page: self.mask_page,
            kind: self.kind,
            bt: self.bt,
        }
    }
}

/// `CellInfo`: what [`MemPage::parse_cell`] learns about a cell.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CellInfo {
    /// `nKey`: the rowid (table) or the payload size (index).
    pub n_key: i64,
    /// `pPayload`, as an offset into the page; 0 when there is no payload.
    pub payload: usize,
    /// `nPayload`
    pub n_payload: u32,
    /// `nLocal`: payload bytes stored on the page.
    pub n_local: u16,
    /// `nSize`: the cell's size on the page; 0 means "not parsed".
    pub n_size: u16,
}

impl MemPage {
    /// `findCell`: the offset of cell `i`.
    #[inline]
    pub fn find_cell(&self, d: &[u8], i: usize) -> usize {
        (u32::from(self.mask_page) & get2(d, self.cell_offset as usize + 2 * i)) as usize
    }

    /// `findCellPastPtr`: the offset of cell `i` after its child pointer.
    #[inline]
    pub fn find_cell_past_ptr(&self, d: &[u8], i: usize) -> usize {
        self.child_ptr_size as usize + self.find_cell(d, i)
    }

    /// `btreeParseCell`: parse cell number `i`.
    pub fn parse_cell_idx(&self, d: &[u8], i: usize) -> CellInfo {
        self.parse_cell(d, self.find_cell(d, i))
    }

    /// `xParseCell`: parse the cell at offset `cell`.
    pub fn parse_cell(&self, d: &[u8], cell: usize) -> CellInfo {
        match self.kind {
            PageKind::TableInterior => {
                // btreeParseCellPtrNoPayload
                let (k, n) = get_varint_at(d, cell + 4);
                CellInfo {
                    n_key: k as i64,
                    payload: 0,
                    n_payload: 0,
                    n_local: 0,
                    n_size: (4 + n) as u16,
                }
            }
            PageKind::TableLeaf => {
                // btreeParseCellPtr
                let (n_payload, p) = get_payload_size(d, cell);
                let (k, n) = get_varint_at(d, p);
                self.finish_parse(d, cell, k as i64, n_payload, p + n)
            }
            PageKind::IndexLeaf | PageKind::IndexInterior => {
                // btreeParseCellPtrIndex
                let (n_payload, p) = get_payload_size(d, cell + self.child_ptr_size as usize);
                self.finish_parse(d, cell, i64::from(n_payload), n_payload, p)
            }
        }
    }

    fn finish_parse(
        &self,
        _d: &[u8],
        cell: usize,
        n_key: i64,
        n_payload: u32,
        p: usize,
    ) -> CellInfo {
        let mut info = CellInfo {
            n_key,
            payload: p,
            n_payload,
            n_local: 0,
            n_size: 0,
        };
        if n_payload <= u32::from(self.max_local) {
            info.n_size = (n_payload as u16).wrapping_add((p - cell) as u16);
            if info.n_size < 4 {
                info.n_size = 4;
            }
            info.n_local = n_payload as u16;
        } else {
            // btreeParseCellAdjustSizeForOverflow
            let min_local = u32::from(self.min_local);
            let surplus = min_local
                .wrapping_add(n_payload.wrapping_sub(min_local) % (self.bt.usable_size - 4));
            info.n_local = if surplus <= u32::from(self.max_local) {
                surplus as u16
            } else {
                min_local as u16
            };
            info.n_size = ((p + info.n_local as usize - cell) as u16).wrapping_add(4);
        }
        info
    }

    /// `btreePayloadToLocal`: how much of an `n_payload`-byte payload stays
    /// on this page.
    pub fn payload_to_local(&self, n_payload: i64) -> i32 {
        let max_local = i64::from(self.max_local);
        if n_payload <= max_local {
            n_payload as i32
        } else {
            let min_local = i64::from(self.min_local);
            let surplus =
                min_local + (n_payload - min_local) % (i64::from(self.bt.usable_size) - 4);
            if surplus <= max_local {
                surplus as i32
            } else {
                min_local as i32
            }
        }
    }

    /// `xCellSize`: the size of the cell at offset `cell`.
    pub fn cell_size_ptr(&self, d: &[u8], cell: usize) -> u16 {
        let sized = |n: u32, p: usize, min4: bool| -> u16 {
            let mut n = n;
            if n <= u32::from(self.max_local) {
                n = n.wrapping_add((p - cell) as u32);
                if min4 && n < 4 {
                    n = 4;
                }
            } else {
                let min_local = u32::from(self.min_local);
                n = min_local.wrapping_add(n.wrapping_sub(min_local) % (self.bt.usable_size - 4));
                if n > u32::from(self.max_local) {
                    n = min_local;
                }
                n = n.wrapping_add(4 + u32::from((p - cell) as u16));
            }
            n as u16
        };
        match self.kind {
            PageKind::IndexInterior => {
                // cellSizePtr
                let (n, p) = get_payload_size(d, cell + 4);
                sized(n, p, false)
            }
            PageKind::IndexLeaf => {
                // cellSizePtrIdxLeaf
                let (n, p) = get_payload_size(d, cell);
                sized(n, p, true)
            }
            PageKind::TableInterior => {
                // cellSizePtrNoPayload
                let mut p = cell + 4;
                let end = p + 9;
                loop {
                    let b = rd(d, p);
                    p += 1;
                    if !(b & 0x80 != 0 && p < end) {
                        break;
                    }
                }
                (p - cell) as u16
            }
            PageKind::TableLeaf => {
                // cellSizePtrTableLeaf
                let (n, mut p) = get_payload_size(d, cell);
                // Skip the rowid varint: up to eight bytes with the high
                // bit set, then one more.
                let mut k = 0;
                loop {
                    let b = rd(d, p);
                    p += 1;
                    k += 1;
                    if b & 0x80 == 0 {
                        break;
                    }
                    if k == 8 {
                        p += 1;
                        break;
                    }
                }
                sized(n, p, true)
            }
        }
    }

    /// `decodeFlags`: set up the page from its flag byte.
    pub fn decode_flags(&mut self, flag_byte: u8) -> Result<()> {
        let bt = self.bt;
        self.max1byte_payload = bt.max1byte_payload;
        if flag_byte >= (PTF_ZERODATA | PTF_LEAF) {
            self.child_ptr_size = 0;
            self.leaf = true;
            if flag_byte == (PTF_LEAFDATA | PTF_INTKEY | PTF_LEAF) {
                self.int_key_leaf = true;
                self.kind = PageKind::TableLeaf;
                self.int_key = true;
                self.max_local = bt.max_leaf;
                self.min_local = bt.min_leaf;
            } else if flag_byte == (PTF_ZERODATA | PTF_LEAF) {
                self.int_key = false;
                self.int_key_leaf = false;
                self.kind = PageKind::IndexLeaf;
                self.max_local = bt.max_local;
                self.min_local = bt.min_local;
            } else {
                self.int_key = false;
                self.int_key_leaf = false;
                self.kind = PageKind::IndexLeaf;
                return Err(ErrorCode::CORRUPT);
            }
        } else {
            self.child_ptr_size = 4;
            self.leaf = false;
            if flag_byte == PTF_ZERODATA {
                self.int_key = false;
                self.int_key_leaf = false;
                self.kind = PageKind::IndexInterior;
                self.max_local = bt.max_local;
                self.min_local = bt.min_local;
            } else if flag_byte == (PTF_LEAFDATA | PTF_INTKEY) {
                self.int_key_leaf = false;
                self.kind = PageKind::TableInterior;
                self.int_key = true;
                self.max_local = bt.max_leaf;
                self.min_local = bt.min_leaf;
            } else {
                self.int_key = false;
                self.int_key_leaf = false;
                self.kind = PageKind::IndexInterior;
                return Err(ErrorCode::CORRUPT);
            }
        }
        Ok(())
    }

    /// `btreeInitPage`: decode the page header of `d`.
    pub fn init(&mut self, d: &[u8]) -> Result<()> {
        let hdr = self.hdr_offset as usize;
        self.decode_flags(rd(d, hdr))?;
        let bt = self.bt;
        self.mask_page = (bt.page_size - 1) as u16;
        self.ovfl.clear();
        self.cell_offset = (hdr + 8 + self.child_ptr_size as usize) as u16;
        self.n_cell = get2(d, hdr + 3) as u16;
        if u32::from(self.n_cell) > (bt.page_size - 8) / 6 {
            return Err(ErrorCode::CORRUPT);
        }
        self.n_free = -1;
        self.is_init = true;
        if bt.cell_size_check {
            return self.cell_size_check(d);
        }
        Ok(())
    }

    /// `btreeComputeFreeSpace`
    pub fn compute_free_space(&mut self, d: &[u8]) -> Result<()> {
        let usable = self.bt.usable_size as i64;
        let hdr = self.hdr_offset as usize;
        let top = i64::from(get2_not_zero(d, hdr + 5));
        let i_cell_first =
            hdr as i64 + 8 + i64::from(self.child_ptr_size) + 2 * i64::from(self.n_cell);
        let i_cell_last = usable - 4;
        let mut pc = i64::from(get2(d, hdr + 1));
        let mut n_free = i64::from(rd(d, hdr + 7)) + top;
        if pc > 0 {
            if pc < top {
                return Err(ErrorCode::CORRUPT);
            }
            let (mut next, mut size);
            loop {
                if pc > i_cell_last {
                    return Err(ErrorCode::CORRUPT);
                }
                next = i64::from(get2(d, pc as usize));
                size = i64::from(get2(d, pc as usize + 2));
                if size < 4 {
                    return Err(ErrorCode::CORRUPT);
                }
                n_free += size;
                if next < pc + size + 4 {
                    break;
                }
                pc = next;
            }
            if next > 0 {
                return Err(ErrorCode::CORRUPT);
            }
            if pc + size > usable {
                return Err(ErrorCode::CORRUPT);
            }
        }
        if n_free > usable || n_free < i_cell_first {
            return Err(ErrorCode::CORRUPT);
        }
        self.n_free = i32::from((n_free - i_cell_first) as u16);
        Ok(())
    }

    /// `btreeCellSizeCheck`
    pub fn cell_size_check(&self, d: &[u8]) -> Result<()> {
        let i_cell_first = i64::from(self.cell_offset) + 2 * i64::from(self.n_cell);
        let usable = i64::from(self.bt.usable_size);
        let mut i_cell_last = usable - 4;
        if !self.leaf {
            i_cell_last -= 1;
        }
        for i in 0..self.n_cell as usize {
            let pc = i64::from(get2(d, self.cell_offset as usize + i * 2));
            if pc < i_cell_first || pc > i_cell_last {
                return Err(ErrorCode::CORRUPT);
            }
            let sz = i64::from(self.cell_size_ptr(d, pc as usize));
            if pc + sz > usable {
                return Err(ErrorCode::CORRUPT);
            }
        }
        Ok(())
    }

    /// `zeroPage`: make `d` an empty page of type `flags`.
    pub fn zero(&mut self, d: &mut [u8], flags: u8, bts_flags: u16) {
        let bt = self.bt;
        let hdr = self.hdr_offset as usize;
        if bts_flags & bts::FAST_SECURE != 0 {
            d[hdr..bt.usable_size as usize].fill(0);
        }
        d[hdr] = flags;
        let first = hdr + if flags & PTF_LEAF == 0 { 12 } else { 8 };
        d[hdr + 1..hdr + 5].fill(0);
        d[hdr + 7] = 0;
        put2(d, hdr + 5, bt.usable_size);
        self.n_free = i32::from((bt.usable_size as usize - first) as u16);
        let _ = self.decode_flags(flags);
        self.cell_offset = first as u16;
        self.ovfl.clear();
        self.mask_page = (bt.page_size - 1) as u16;
        self.n_cell = 0;
        self.is_init = true;
    }
}

/// `pageReinit`: the pager calls this when it reloads a page's content
/// (rollback, WAL change).  A page still in use is decoded again.
fn page_reinit(page: &mut Page<MemPage>) {
    if page.extra.is_init {
        page.extra.is_init = false;
        if page.ref_count() > 1 {
            let Page { data, extra, .. } = page;
            let _ = extra.init(data);
        }
    }
}

// ---------------------------------------------------------------------------
// Keys for index seeks
// ---------------------------------------------------------------------------

/// A search key for an index b-tree: C's `UnpackedRecord` together with
/// the `RecordCompare` function chosen for it.  The VDBE supplies these.
pub trait UnpackedKey {
    /// Called once at the start of each index seek
    /// (`sqlite3VdbeFindCompare`, which picks the comparison to use).
    fn begin_search(&mut self) {}
    /// `xRecordCompare(nKey, pKey, pIdxKey)`: compare the record `key`
    /// from the b-tree with this key.  Negative if `key` is smaller,
    /// positive if larger; zero gives the key's `default_rc`.
    fn compare(&mut self, key: &[u8]) -> i32;
    /// [`compare`](Self::compare) on the record `buf[..n]`, where `buf`
    /// goes on past the record (to the end of its page): C's comparisons
    /// may read past a corrupt record, and see those bytes.
    fn compare_in(&mut self, buf: &[u8], n: usize) -> i32 {
        self.compare(&buf[..n.min(buf.len())])
    }
    /// `errCode`: set by [`compare`](Self::compare) when a record is
    /// corrupt or memory ran out.
    fn err_code(&self) -> ErrorCode;
    /// Reset `errCode` to `SQLITE_OK`.
    fn clear_err(&mut self);
}

/// What an index cursor knows about its keys (C's `KeyInfo`): enough to
/// turn a saved key back into an [`UnpackedKey`] when the cursor's
/// position must be restored (`btreeMoveto`).
pub trait KeyInfo: Send + Sync {
    /// `sqlite3VdbeAllocUnpackedRecord` + `sqlite3VdbeRecordUnpack`, with
    /// `btreeMoveto`'s check: an error (normally `SQLITE_CORRUPT`) if the
    /// record has no fields or more than the index allows.
    fn unpack(&self, key: &[u8]) -> Result<Box<dyn UnpackedKey>>;
}

/// A busy handler shared by the b-tree and its pager.
pub type SharedBusyHandler = Arc<Mutex<dyn FnMut() -> bool + Send>>;

// ---------------------------------------------------------------------------
// Cursors
// ---------------------------------------------------------------------------

/// A handle on an open cursor of a [`Btree`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CursorId(u32);

/// `BtCursor`
struct BtCursor {
    /// When the cursor was opened: C's cursor list has the newest first.
    seq: u64,
    e_state: u8,
    cur_flags: u8,
    cur_pager_flags: u32,
    hints: u8,
    skip_next: i32,
    pgno_root: Pgno,
    /// `iPage`: index of the current page in `ap_page`, or -1.
    i_page: i8,
    cur_int_key: bool,
    ix: u16,
    ai_idx: [u16; BTCURSOR_MAX_DEPTH - 1],
    ap_page: [Option<PageId>; BTCURSOR_MAX_DEPTH - 1],
    /// `pPage`: the current page (valid while `i_page >= 0`).
    page: Option<PageId>,
    info: CellInfo,
    /// `nKey`: the saved key's size (index) or rowid (table).
    n_key: i64,
    /// `pKey`: the saved key of an index cursor.
    key: Option<Vec<u8>>,
    /// `aOverflow`: cached overflow page numbers.
    overflow: Vec<Pgno>,
    key_info: Option<Arc<dyn KeyInfo>>,
}

impl fmt::Debug for BtCursor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BtCursor")
            .field("e_state", &self.e_state)
            .field("cur_flags", &self.cur_flags)
            .field("pgno_root", &self.pgno_root)
            .field("i_page", &self.i_page)
            .field("ix", &self.ix)
            .finish_non_exhaustive()
    }
}

impl BtCursor {
    fn cur_page(&self) -> PageId {
        self.page.expect("cursor has no current page")
    }
}

// ---------------------------------------------------------------------------
// The b-tree
// ---------------------------------------------------------------------------

/// The callback of `sqlite3_autovacuum_pages`: given the schema name and
/// the numbers of pages in the file, free pages and bytes per page, the
/// number of free pages to remove at a commit.
pub type AutovacPagesFn = dyn Fn(&[u8], u32, u32, u32) -> u32 + Send + Sync;

/// An `sqlite3_autovacuum_pages` callback.
#[derive(Clone)]
pub struct AutovacPages(pub std::sync::Arc<AutovacPagesFn>);

impl std::fmt::Debug for AutovacPages {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AutovacPages")
    }
}

/// The parts of the connection (`sqlite3`) the b-tree looks at.  These
/// become fields of the connection in a later phase.
#[derive(Debug, Clone, Default)]
pub struct DbConfig {
    /// `db->u1.isInterrupted`
    pub interrupt: Option<crate::connection::InterruptHandle>,
    /// `db->xAutovacPages`, with the database's name (`zDbSName`).
    pub autovac_pages: Option<(AutovacPages, Vec<u8>)>,
    /// `SQLITE_CellSizeCk`
    pub cell_size_check: bool,
    /// `SQLITE_ResetDatabase`
    pub reset_database: bool,
    /// `sqlite3WritableSchema(db)`
    pub writable_schema: bool,
    /// `db->flags & PAGER_FLAGS_MASK`
    pub pager_flags: u32,
    /// `db->nSavepoint`
    pub n_savepoint: usize,
    /// `db->nVdbeRead > 1`: another statement is still reading.
    pub other_readers: bool,
    /// `db->szMmap`
    pub mmap_size: i64,
    /// `pDb->safety_level` (0 = not yet set).
    pub safety_level: u8,
    /// `pDb->bSyncSet`
    pub sync_set: bool,
    /// The database is the TEMP schema (`pDb==&db->aDb[1]`).
    pub is_temp_schema: bool,
    /// `sqlite3TempInMemory(db)`
    pub temp_in_memory: bool,
    /// `SQLITE_NoCkptOnClose`: do not checkpoint the WAL on close.
    pub no_ckpt_on_close: bool,
}

/// The state shared by all cursors: `BtShared`.
struct Shared {
    pager: Pager<MemPage>,
    page1: Option<PageId>,
    params: BtParams,
    /// The `BTREE_*` open flags.
    open_flags: u32,
    auto_vacuum: bool,
    incr_vacuum: bool,
    in_transaction: u8,
    bts_flags: u16,
    n_reserve_wanted: u8,
    n_transaction: i32,
    n_page: Pgno,
    /// `pHasContent`: pages freed in this transaction whose old content
    /// may still be needed (they must not be fetched "no content").
    has_content: Option<crate::bitvec::Bitvec>,
    /// `bDoTruncate`: truncate the file to `n_page` at commit.
    do_truncate: bool,
    /// `pTmpSpace`: the scratch buffer new cells are built in.  It lives
    /// as long as C's (from the first write cursor until the page size
    /// changes), because bytes a short cell does not set keep what the
    /// previous cell left there, and those bytes reach the file.
    tmp_space: Option<Vec<u8>>,
    /// The scratch space of `balance_nonroot` (two pages, and one for the
    /// divider cells), kept between calls (C allocates it unzeroed).
    balance_space: Option<(Vec<u8>, Vec<u8>)>,
    /// `nPreformatSize`: the size of the cell `transfer_row` built.
    n_preformat_size: i32,
}

/// `Btree` (with its `BtShared`): an open database file.
pub struct Btree {
    sh: Shared,
    cursors: Vec<Option<BtCursor>>,
    /// The sequence number of the next cursor opened.
    next_cursor_seq: u64,
    /// `Btree.inTrans`
    in_trans: u8,
    /// `iBDataVersion`
    i_b_data_version: u32,
    /// `hasIncrblobCur`
    has_incrblob_cur: bool,
    /// `nBackup`: backups reading from this b-tree (`backup.c`).
    pub n_backup: i32,
    busy: Option<SharedBusyHandler>,
    /// The connection settings the b-tree consults.
    pub db: DbConfig,
}

impl fmt::Debug for Btree {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Btree")
            .field("page_size", &self.sh.params.page_size)
            .field("n_page", &self.sh.n_page)
            .field("in_trans", &self.in_trans)
            .finish_non_exhaustive()
    }
}

impl Shared {
    /// `btreePageFromDbPage` + `btreeGetPage`
    fn get_page(&mut self, pgno: Pgno, flags: u32) -> Result<PageId> {
        let id = self.pager.get(pgno, flags)?;
        self.page_from_db_page(id, pgno);
        Ok(id)
    }

    fn page_from_db_page(&mut self, id: PageId, pgno: Pgno) {
        let params = self.params;
        let m = self.pager.extra_mut(id);
        if m.pgno != pgno || m.bt != params {
            m.pgno = pgno;
            m.hdr_offset = if pgno == 1 { 100 } else { 0 };
            m.bt = params;
        }
    }

    fn mem(&self, id: PageId) -> &MemPage {
        self.pager.extra(id)
    }

    fn data(&self, id: PageId) -> &[u8] {
        self.pager.data(id)
    }

    /// `getAndInitPage`
    fn get_and_init_page(&mut self, pgno: Pgno, flags: u32) -> Result<PageId> {
        if pgno > self.n_page {
            return Err(ErrorCode::CORRUPT);
        }
        let id = self.pager.get(pgno, flags)?;
        if !self.pager.extra(id).is_init {
            self.page_from_db_page(id, pgno);
            let Page { data, extra, .. } = self.pager.page_mut(id);
            if let Err(e) = extra.init(data) {
                self.pager.unref(id);
                return Err(e);
            }
        }
        Ok(id)
    }

    fn release(&mut self, id: PageId) {
        self.pager.unref(id);
    }

    /// `releasePageOne`
    fn release_page_one(&mut self, id: PageId) {
        self.pager.unref_page_one(id);
    }

    /// `ptrmapPageno`
    fn ptrmap_pageno(&self, pgno: Pgno) -> Pgno {
        if pgno < 2 {
            return 0;
        }
        let n_per = self.params.usable_size / 5 + 1;
        let i = (pgno - 2) / n_per;
        let mut ret = i * n_per + 2;
        if ret == self.pending_byte_page() {
            ret += 1;
        }
        ret
    }

    /// `PENDING_BYTE_PAGE`
    fn pending_byte_page(&self) -> Pgno {
        (pager::PENDING_BYTE / i64::from(self.params.page_size)) as Pgno + 1
    }

    /// `ptrmapGet`
    fn ptrmap_get(&mut self, key: Pgno) -> Result<(u8, Pgno)> {
        let i_ptrmap = self.ptrmap_pageno(key);
        let id = self.pager.get(i_ptrmap, 0)?;
        let offset = 5 * (i64::from(key) - i64::from(i_ptrmap) - 1);
        if offset < 0 {
            self.pager.unref(id);
            return Err(ErrorCode::CORRUPT);
        }
        let d = self.pager.data(id);
        let e_type = rd(d, offset as usize);
        let pgno = get4(d, offset as usize + 1);
        self.pager.unref(id);
        if !(1..=5).contains(&e_type) {
            return Err(ErrorCode::CORRUPT);
        }
        Ok((e_type, pgno))
    }

    /// `getOverflowPage` without returning the page: the number of the
    /// page after overflow page `ovfl`.
    fn overflow_next(&mut self, ovfl: Pgno) -> Result<Pgno> {
        if self.auto_vacuum {
            let mut guess = ovfl + 1;
            while self.ptrmap_pageno(guess) == guess || guess == self.pending_byte_page() {
                guess += 1;
            }
            if guess <= self.n_page {
                match self.ptrmap_get(guess) {
                    Ok((ptrmap::OVERFLOW2, pg)) if pg == ovfl => return Ok(guess),
                    Ok(_) => {}
                    Err(e) => return Err(e),
                }
            }
        }
        let id = self.get_page(ovfl, pager::GET_READONLY)?;
        let next = get4(self.pager.data(id), 0);
        self.pager.unref(id);
        Ok(next)
    }

    /// `newDatabase`: format page 1 of an empty file.
    fn new_database(&mut self) -> Result<()> {
        if self.n_page > 0 {
            return Ok(());
        }
        let p1 = self.page1.expect("page 1");
        self.pager.write(p1)?;
        let params = self.params;
        let (av, iv, bts_flags) = (self.auto_vacuum, self.incr_vacuum, self.bts_flags);
        let Page { data, extra, .. } = self.pager.page_mut(p1);
        data[..16].copy_from_slice(MAGIC_HEADER);
        data[16] = ((params.page_size >> 8) & 0xff) as u8;
        data[17] = ((params.page_size >> 16) & 0xff) as u8;
        data[18] = 1;
        data[19] = 1;
        data[20] = (params.page_size - params.usable_size) as u8;
        data[21] = 64;
        data[22] = 32;
        data[23] = 32;
        data[24..100].fill(0);
        extra.zero(data, PTF_INTKEY | PTF_LEAF | PTF_LEAFDATA, bts_flags);
        put4(data, 36 + 4 * 4, u32::from(av));
        put4(data, 36 + 7 * 4, u32::from(iv));
        data[31] = 1;
        self.bts_flags |= bts::PAGESIZE_FIXED;
        self.n_page = 1;
        Ok(())
    }

    /// `unlockBtreeIfUnused`
    fn unlock_if_unused(&mut self) {
        if self.in_transaction == trans::NONE {
            if let Some(p1) = self.page1.take() {
                self.release_page_one(p1);
            }
        }
    }

    fn set_params_from_usable(&mut self) {
        let u = self.params.usable_size;
        self.params.max_local = ((u - 12) * 64 / 255 - 23) as u16;
        self.params.min_local = ((u - 12) * 32 / 255 - 23) as u16;
        self.params.max_leaf = (u - 35) as u16;
        self.params.min_leaf = ((u - 12) * 32 / 255 - 23) as u16;
        self.params.max1byte_payload = if self.params.max_local > 127 {
            127
        } else {
            self.params.max_local as u8
        };
    }
}

/// The outcome of one pass of `lockBtree`.
enum LockOutcome {
    /// Page 1 is loaded.
    Done,
    /// Something changed (page size, WAL opened); call again.
    Retry,
}

impl Btree {
    // -----------------------------------------------------------------
    // Opening and closing
    // -----------------------------------------------------------------

    /// `sqlite3BtreeOpen`.  `filename` `None` or empty opens a temporary
    /// database; `":memory:"` or [`OpenFlags::MEMORY`] an in-memory one.
    /// `flags` are the `BTREE_*` open flags.
    pub fn open(
        vfs: Arc<dyn Vfs>,
        filename: Option<&FileName>,
        db: DbConfig,
        mut flags: u32,
        mut vfs_flags: OpenFlags,
    ) -> Result<Btree> {
        let is_temp_db = filename.map_or(true, |f| f.path.is_empty());
        let is_memdb = filename.is_some_and(|f| f.path == b":memory:")
            || (is_temp_db && db.temp_in_memory)
            || vfs_flags.contains(OpenFlags::MEMORY);
        if is_memdb {
            flags |= MEMORY;
        }
        if vfs_flags.contains(OpenFlags::MAIN_DB) && (is_memdb || is_temp_db) {
            vfs_flags = OpenFlags((vfs_flags.0 & !OpenFlags::MAIN_DB.0) | OpenFlags::TEMP_DB.0);
        }
        let mut pager = Pager::open(vfs, filename, C_MEMPAGE_SIZE, flags, vfs_flags)?;
        pager.set_mmap_limit(db.mmap_size);
        let hdr = pager.read_file_header(100)?;
        let mut sh = Shared {
            pager,
            page1: None,
            params: BtParams::default(),
            open_flags: flags,
            auto_vacuum: false,
            incr_vacuum: false,
            in_transaction: trans::NONE,
            bts_flags: 0,
            n_reserve_wanted: 0,
            n_transaction: 0,
            n_page: 0,
            has_content: None,
            do_truncate: false,
            tmp_space: None,
            balance_space: None,
            n_preformat_size: 0,
        };
        if sh.pager.is_readonly() {
            sh.bts_flags |= bts::READ_ONLY;
        }
        let mut page_size = (u32::from(hdr[16]) << 8) | (u32::from(hdr[17]) << 16);
        let n_reserve;
        if !(512..=pager::MAX_PAGE_SIZE).contains(&page_size) || (page_size - 1) & page_size != 0 {
            page_size = 0;
            // SQLITE_DEFAULT_AUTOVACUUM is 0: nothing to set.
            n_reserve = 0;
        } else {
            n_reserve = hdr[20];
            sh.bts_flags |= bts::PAGESIZE_FIXED;
            sh.auto_vacuum = get4(&hdr, 36 + 4 * 4) != 0;
            sh.incr_vacuum = get4(&hdr, 36 + 7 * 4) != 0;
        }
        sh.pager
            .set_page_size(&mut page_size, i32::from(n_reserve))?;
        sh.params.page_size = page_size;
        sh.params.usable_size = page_size - u32::from(n_reserve);
        sh.params.cell_size_check = db.cell_size_check;
        sh.pager.set_reiniter(Some(Box::new(page_reinit)));
        // sqlite3BtreeSchema(p,0,0)==0 is always true for a new BtShared.
        sh.pager.set_cache_size(DEFAULT_CACHE_SIZE);
        Ok(Btree {
            sh,
            cursors: Vec::new(),
            next_cursor_seq: 0,
            in_trans: trans::NONE,
            i_b_data_version: 0,
            has_incrblob_cur: false,
            n_backup: 0,
            busy: None,
            db,
        })
    }

    /// `sqlite3BtreeClose`: roll back any transaction and close the file.
    /// Open cursors are closed too.
    pub fn close(mut self) -> Result<()> {
        let _ = self.rollback(ErrorCode::OK, false);
        for i in self.cursor_list() {
            self.close_cursor(CursorId(i as u32));
        }
        let ckpt = !self.db.no_ckpt_on_close;
        let interrupt = self.db.interrupt.clone();
        let Btree { mut sh, .. } = self;
        sh.pager.close_interrupt = interrupt;
        sh.pager.close(ckpt)
    }

    /// `sqlite3BtreeSetCacheSize`
    pub fn set_cache_size(&mut self, mx_page: i32) {
        self.sh.pager.set_cache_size(mx_page);
    }

    /// `sqlite3BtreeSetSpillSize`
    pub fn set_spill_size(&mut self, mx_page: i32) -> i32 {
        self.sh.pager.set_spill_size(mx_page)
    }

    /// `sqlite3BtreeSetMmapLimit`
    pub fn set_mmap_limit(&mut self, sz: i64) {
        self.sh.pager.set_mmap_limit(sz);
    }

    /// `sqlite3BtreeSetPagerFlags`
    pub fn set_pager_flags(&mut self, flags: u32) {
        self.sh.pager.set_flags(flags);
    }

    /// `sqlite3BtreeSetBusyHandler` (the b-tree's `btreeInvokeBusyHandler`
    /// and the pager share one handler).
    pub fn set_busy_handler(&mut self, h: Option<SharedBusyHandler>) {
        self.busy = h.clone();
        self.sh.pager.set_busy_handler(h.map(|h| {
            let b: pager::BusyHandler =
                Box::new(move || (h.lock().unwrap_or_else(|e| e.into_inner()))());
            b
        }));
    }

    fn invoke_busy_handler(&mut self) -> bool {
        match &self.busy {
            Some(h) => (h.lock().unwrap_or_else(|e| e.into_inner()))(),
            None => false,
        }
    }

    /// `sqlite3BtreeSetPageSize`
    pub fn set_page_size(&mut self, page_size: i32, n_reserve: i32, fix: bool) -> Result<()> {
        let sh = &mut self.sh;
        sh.n_reserve_wanted = n_reserve as u8;
        let x = (sh.params.page_size - sh.params.usable_size) as i32;
        let mut n_reserve = n_reserve;
        if x == n_reserve && (page_size == 0 || page_size as u32 == sh.params.page_size) {
            return Ok(());
        }
        if n_reserve < x {
            n_reserve = x;
        }
        if sh.bts_flags & bts::PAGESIZE_FIXED != 0 {
            return Err(ErrorCode::READONLY);
        }
        let mut ps = sh.params.page_size;
        if (512..=pager::MAX_PAGE_SIZE as i32).contains(&page_size)
            && ((page_size - 1) & page_size) == 0
        {
            ps = if n_reserve > 32 && page_size == 512 {
                1024
            } else {
                page_size as u32
            };
        }
        let rc = sh.pager.set_page_size(&mut ps, n_reserve);
        sh.params.page_size = ps;
        sh.params.usable_size = ps - (n_reserve as u16) as u32;
        if fix {
            sh.bts_flags |= bts::PAGESIZE_FIXED;
        }
        rc
    }

    /// `sqlite3BtreeGetPageSize`
    pub fn page_size(&self) -> u32 {
        self.sh.params.page_size
    }

    /// `sqlite3BtreeGetReserveNoMutex`
    pub fn reserve(&self) -> u32 {
        self.sh.params.page_size - self.sh.params.usable_size
    }

    /// `sqlite3BtreeGetRequestedReserve`
    pub fn requested_reserve(&self) -> u32 {
        u32::from(self.sh.n_reserve_wanted).max(self.reserve())
    }

    /// The usable size of each page.
    pub fn usable_size(&self) -> u32 {
        self.sh.params.usable_size
    }

    /// `sqlite3BtreeSetAutoVacuum`
    pub fn set_auto_vacuum(&mut self, av: u8) -> Result<()> {
        let sh = &mut self.sh;
        if sh.bts_flags & bts::PAGESIZE_FIXED != 0 && (av != 0) != sh.auto_vacuum {
            return Err(ErrorCode::READONLY);
        }
        sh.auto_vacuum = av != 0;
        sh.incr_vacuum = av == 2;
        Ok(())
    }

    /// `sqlite3BtreeGetAutoVacuum`: 0 none, 1 full, 2 incremental.
    pub fn auto_vacuum(&self) -> u8 {
        match (self.sh.auto_vacuum, self.sh.incr_vacuum) {
            (false, _) => 0,
            (true, false) => 1,
            (true, true) => 2,
        }
    }

    /// `sqlite3BtreeLastPage`
    pub fn last_page(&self) -> Pgno {
        self.sh.n_page
    }

    /// `sqlite3BtreeTxnState`
    pub fn txn_state(&self) -> u8 {
        self.in_trans
    }

    /// `sqlite3BtreePager`
    pub fn pager(&self) -> &Pager<MemPage> {
        &self.sh.pager
    }

    /// `sqlite3BtreePager`, for changing pager settings.
    pub fn pager_mut(&mut self) -> &mut Pager<MemPage> {
        &mut self.sh.pager
    }

    /// The `BTREE_*` flags the b-tree was opened with (`openFlags`).
    pub fn open_flags(&self) -> u32 {
        self.sh.open_flags
    }

    /// The `BTS_*` flags.
    pub fn bts_flags(&self) -> u16 {
        self.sh.bts_flags
    }

    /// Set or clear `BTS_*` flags (for `BTS_NO_WAL`, secure delete).
    pub fn set_bts_flags(&mut self, set: u16, clear: u16) {
        self.sh.bts_flags = (self.sh.bts_flags & !clear) | set;
    }

    // -----------------------------------------------------------------
    // Transactions
    // -----------------------------------------------------------------

    /// `setDefaultSyncFlag`
    fn set_default_sync_flag(&mut self, safety_level: u8) {
        if !self.db.sync_set && self.db.safety_level != safety_level && !self.db.is_temp_schema {
            self.db.safety_level = safety_level;
            self.sh
                .pager
                .set_flags(u32::from(safety_level) | (self.db.pager_flags & PAGER_FLAGS_MASK));
        }
    }

    /// `lockBtree`: get a shared lock and load page 1.
    fn lock_btree(&mut self) -> Result<LockOutcome> {
        self.sh.pager.shared_lock()?;
        let p1 = self.sh.get_page(1, 0)?;
        let d = self.sh.data(p1);
        let mut n_page = get4(d, 28);
        let n_page_file = self.sh.pager.page_count();
        if n_page == 0 || d[24..28] != d[92..96] {
            n_page = n_page_file;
        }
        if self.db.reset_database {
            n_page = 0;
        }
        if n_page > 0 {
            let fail = |s: &mut Self, rc: ErrorCode| -> Result<LockOutcome> {
                s.sh.release_page_one(p1);
                s.sh.page1 = None;
                Err(rc)
            };
            let page1 = self.sh.data(p1);
            if page1[..16] != MAGIC_HEADER[..] {
                return fail(self, ErrorCode::NOTADB);
            }
            if page1[18] > 2 {
                self.sh.bts_flags |= bts::READ_ONLY;
            }
            let page1 = self.sh.data(p1);
            if page1[19] > 2 {
                return fail(self, ErrorCode::NOTADB);
            }
            if page1[19] == 2 && self.sh.bts_flags & bts::NO_WAL == 0 {
                match self.sh.pager.open_wal_mode(None) {
                    Err(e) => return fail(self, e),
                    Ok(is_open) => {
                        self.set_default_sync_flag(DEFAULT_WAL_SYNCHRONOUS + 1);
                        if !is_open {
                            self.sh.release_page_one(p1);
                            return Ok(LockOutcome::Retry);
                        }
                    }
                }
            } else {
                self.set_default_sync_flag(DEFAULT_SYNCHRONOUS + 1);
            }
            let page1 = self.sh.data(p1);
            if page1[21..24] != [64, 32, 32] {
                return fail(self, ErrorCode::NOTADB);
            }
            let page_size = (u32::from(page1[16]) << 8) | (u32::from(page1[17]) << 16);
            if (page_size.wrapping_sub(1) & page_size) != 0
                || page_size > pager::MAX_PAGE_SIZE
                || page_size <= 256
            {
                return fail(self, ErrorCode::NOTADB);
            }
            let usable_size = page_size - u32::from(page1[20]);
            let (av, iv) = (get4(page1, 36 + 4 * 4) != 0, get4(page1, 36 + 7 * 4) != 0);
            if page_size != self.sh.params.page_size {
                self.sh.release_page_one(p1);
                self.sh.params.usable_size = usable_size;
                self.sh.params.page_size = page_size;
                self.sh.bts_flags |= bts::PAGESIZE_FIXED;
                self.sh.tmp_space = None;
                let mut ps = page_size;
                let rc = self
                    .sh
                    .pager
                    .set_page_size(&mut ps, (page_size - usable_size) as i32);
                self.sh.params.page_size = ps;
                rc?;
                return Ok(LockOutcome::Retry);
            }
            if n_page > n_page_file {
                if !self.db.writable_schema {
                    return fail(self, ErrorCode::CORRUPT);
                }
                n_page = n_page_file;
            }
            if usable_size < 480 {
                return fail(self, ErrorCode::NOTADB);
            }
            self.sh.bts_flags |= bts::PAGESIZE_FIXED;
            self.sh.params.page_size = page_size;
            self.sh.params.usable_size = usable_size;
            self.sh.auto_vacuum = av;
            self.sh.incr_vacuum = iv;
        }
        self.sh.set_params_from_usable();
        self.sh.params.cell_size_check = self.db.cell_size_check;
        // Page 1 was fetched before the parameters were final.
        self.sh.page_from_db_page(p1, 1);
        self.sh.page1 = Some(p1);
        self.sh.n_page = n_page;
        Ok(LockOutcome::Done)
    }

    /// `sqlite3BtreeBeginTrans`: start a read (`wrflag` 0) or write
    /// (`wrflag` 1, or 2 for exclusive) transaction.  Returns the schema
    /// cookie (meta value 1).
    pub fn begin_trans(&mut self, wrflag: i32) -> Result<u32> {
        let mut rc: Result<()> = Ok(());
        let begun = self.in_trans == trans::WRITE || (self.in_trans == trans::READ && wrflag == 0);
        if !begun {
            if self.db.reset_database && !self.sh.pager.is_readonly() {
                self.sh.bts_flags &= !bts::READ_ONLY;
            }
            if self.sh.bts_flags & bts::READ_ONLY != 0 && wrflag != 0 {
                return Err(ErrorCode::READONLY);
            }
            self.sh.bts_flags &= !bts::INITIALLY_EMPTY;
            if self.sh.n_page == 0 {
                self.sh.bts_flags |= bts::INITIALLY_EMPTY;
            }
            loop {
                rc = Ok(());
                while self.sh.page1.is_none() {
                    match self.lock_btree() {
                        Ok(LockOutcome::Done) => {}
                        Ok(LockOutcome::Retry) => continue,
                        Err(e) => {
                            rc = Err(e);
                            break;
                        }
                    }
                }
                if rc.is_ok() && wrflag != 0 {
                    if self.sh.bts_flags & bts::READ_ONLY != 0 {
                        rc = Err(ErrorCode::READONLY);
                    } else {
                        rc = self.sh.pager.begin(wrflag > 1, self.db.temp_in_memory);
                        match rc {
                            Ok(()) => rc = self.sh.new_database(),
                            Err(e)
                                if e == ErrorCode::BUSY_SNAPSHOT
                                    && self.sh.in_transaction == trans::NONE =>
                            {
                                rc = Err(ErrorCode::BUSY)
                            }
                            Err(_) => {}
                        }
                    }
                }
                if rc.is_err() {
                    self.sh.unlock_if_unused();
                }
                match rc {
                    Err(e)
                        if e.0 & 0xff == ErrorCode::BUSY.0
                            && self.sh.in_transaction == trans::NONE
                            && self.invoke_busy_handler() => {}
                    _ => break,
                }
            }
            rc?;
            if self.in_trans == trans::NONE {
                self.sh.n_transaction += 1;
            }
            self.in_trans = if wrflag != 0 {
                trans::WRITE
            } else {
                trans::READ
            };
            if self.in_trans > self.sh.in_transaction {
                self.sh.in_transaction = self.in_trans;
            }
            if wrflag != 0 {
                let p1 = self.sh.page1.expect("page 1");
                self.sh.bts_flags &= !bts::EXCLUSIVE;
                if wrflag > 1 {
                    self.sh.bts_flags |= bts::EXCLUSIVE;
                }
                if self.sh.n_page != get4(self.sh.data(p1), 28) {
                    self.sh.pager.write(p1)?;
                    let n = self.sh.n_page;
                    put4(self.sh.pager.data_mut(p1), 28, n);
                }
            }
        }
        let p1 = self.sh.page1.expect("page 1");
        let schema_version = get4(self.sh.data(p1), 40);
        if wrflag != 0 {
            self.sh.pager.open_savepoint(self.db.n_savepoint)?;
        }
        rc.map(|()| schema_version)
    }

    /// `btreeEndTransaction`
    fn end_transaction(&mut self) {
        self.sh.do_truncate = false;
        if self.in_trans > trans::NONE && self.db.other_readers {
            self.in_trans = trans::READ;
        } else {
            if self.in_trans != trans::NONE {
                self.sh.n_transaction -= 1;
                if self.sh.n_transaction == 0 {
                    self.sh.in_transaction = trans::NONE;
                }
            }
            self.in_trans = trans::NONE;
            self.sh.unlock_if_unused();
        }
    }

    /// `sqlite3BtreeCommitPhaseTwo`.  Write transactions are completed by
    /// the write path (a later step); this finishes read transactions
    /// and the pager side of write transactions.
    pub fn commit_phase_two(&mut self, cleanup: bool) -> Result<()> {
        if self.in_trans == trans::NONE {
            return Ok(());
        }
        if self.in_trans == trans::WRITE {
            let rc = self.sh.pager.commit_phase_two();
            if rc.is_err() && !cleanup {
                return rc;
            }
            self.i_b_data_version = self.i_b_data_version.wrapping_sub(1);
            self.sh.in_transaction = trans::READ;
            self.sh.has_content = None;
        }
        self.end_transaction();
        Ok(())
    }

    /// `sqlite3BtreeTripAllCursors`
    pub fn trip_all_cursors(&mut self, err: ErrorCode, write_only: bool) -> Result<()> {
        let mut rc = Ok(());
        for i in self.cursor_list() {
            let Some(cur) = self.cursors[i].as_mut() else {
                continue;
            };
            if write_only && cur.cur_flags & btcf::WRITE_FLAG == 0 {
                if cur.e_state == VALID || cur.e_state == SKIPNEXT {
                    if let Err(e) = save_cursor_position(&mut self.sh, cur) {
                        let _ = self.trip_all_cursors(e, false);
                        rc = Err(e);
                        break;
                    }
                }
            } else {
                cur.key = None;
                cur.e_state = FAULT;
                cur.skip_next = err.0;
            }
            release_all_cursor_pages(&mut self.sh, cur);
        }
        rc
    }

    /// The open cursors in C's list order (`pBt->pCursor`: the most
    /// recently opened first).
    fn cursor_list(&self) -> Vec<usize> {
        let mut v: Vec<(u64, usize)> = self
            .cursors
            .iter()
            .enumerate()
            .filter_map(|(i, c)| c.as_ref().map(|c| (c.seq, i)))
            .collect();
        v.sort_unstable_by_key(|x| std::cmp::Reverse(x.0));
        v.into_iter().map(|(_, i)| i).collect()
    }

    /// `saveAllCursors`: save the position of every cursor on b-tree
    /// `root` (all b-trees if 0), except `except`.
    pub fn save_all_cursors(&mut self, root: Pgno, except: Option<CursorId>) -> Result<()> {
        for i in self.cursor_list() {
            let Some(cur) = self.cursors[i].as_mut() else {
                continue;
            };
            if Some(CursorId(i as u32)) != except && (root == 0 || cur.pgno_root == root) {
                if cur.e_state == VALID || cur.e_state == SKIPNEXT {
                    save_cursor_position(&mut self.sh, cur)?;
                } else {
                    release_all_cursor_pages(&mut self.sh, cur);
                }
            }
        }
        if let Some(c) = except {
            let others = self.cursors.iter().enumerate().any(|(i, s)| {
                i as u32 != c.0 && s.as_ref().is_some_and(|x| root == 0 || x.pgno_root == root)
            });
            if !others {
                if let Some(cur) = self.cursors[c.0 as usize].as_mut() {
                    cur.cur_flags &= !btcf::MULTIPLE;
                }
            }
        }
        Ok(())
    }

    /// `sqlite3BtreeRollback`
    pub fn rollback(&mut self, trip_code: ErrorCode, write_only: bool) -> Result<()> {
        let mut rc = Ok(());
        let mut trip = trip_code;
        let mut write_only = write_only;
        if trip_code.is_ok() {
            if let Err(e) = self.save_all_cursors(0, None) {
                rc = Err(e);
                trip = e;
                write_only = false;
            }
        }
        if !trip.is_ok() {
            if let Err(e) = self.trip_all_cursors(trip, write_only) {
                rc = Err(e);
            }
        }
        if self.in_trans == trans::WRITE {
            if let Err(e) = self.sh.pager.rollback() {
                rc = Err(e);
            }
            if let Ok(p1) = self.sh.get_page(1, 0) {
                // btreeSetNPage
                let mut n = get4(self.sh.data(p1), 28);
                if n == 0 {
                    n = self.sh.pager.page_count();
                }
                self.sh.n_page = n;
                self.sh.release_page_one(p1);
            }
            self.sh.in_transaction = trans::READ;
            self.sh.has_content = None;
        }
        self.end_transaction();
        rc
    }

    /// `sqlite3BtreeGetMeta`
    pub fn get_meta(&self, idx: usize) -> u32 {
        if idx == meta::DATA_VERSION {
            self.sh
                .pager
                .data_version()
                .wrapping_add(self.i_b_data_version)
        } else {
            let p1 = self.sh.page1.expect("get_meta needs a transaction");
            get4(self.sh.data(p1), 36 + idx * 4)
        }
    }

    // -----------------------------------------------------------------
    // Cursors
    // -----------------------------------------------------------------

    fn cur(&self, c: CursorId) -> &BtCursor {
        self.cursors[c.0 as usize].as_ref().expect("closed cursor")
    }

    fn parts(&mut self, c: CursorId) -> (&mut Shared, &mut BtCursor) {
        let cur = self.cursors[c.0 as usize].as_mut().expect("closed cursor");
        (&mut self.sh, cur)
    }

    /// `sqlite3BtreeCursor`: open a cursor on the b-tree rooted at `root`.
    /// `wr_flag` is 0 or [`WRCSR`] (optionally with [`FORDELETE`]).  Index
    /// cursors need a `key_info`; table cursors must not have one.
    pub fn cursor(
        &mut self,
        root: Pgno,
        wr_flag: u32,
        key_info: Option<Arc<dyn KeyInfo>>,
    ) -> Result<CursorId> {
        let mut i_table = root;
        if i_table <= 1 {
            if i_table < 1 {
                return Err(ErrorCode::CORRUPT);
            } else if self.sh.n_page == 0 {
                i_table = 0;
            }
        }
        let mut cur = BtCursor {
            seq: 0,
            e_state: INVALID,
            cur_flags: 0,
            cur_pager_flags: 0,
            hints: 0,
            skip_next: 0,
            pgno_root: i_table,
            i_page: -1,
            cur_int_key: false,
            ix: 0,
            ai_idx: [0; BTCURSOR_MAX_DEPTH - 1],
            ap_page: [None; BTCURSOR_MAX_DEPTH - 1],
            page: None,
            info: CellInfo::default(),
            n_key: 0,
            key: None,
            overflow: Vec::new(),
            key_info,
        };
        for x in self.cursors.iter_mut().flatten() {
            if x.pgno_root == i_table {
                x.cur_flags |= btcf::MULTIPLE;
                cur.cur_flags = btcf::MULTIPLE;
            }
        }
        if wr_flag != 0 {
            cur.cur_flags |= btcf::WRITE_FLAG;
            cur.cur_pager_flags = 0;
            if self.sh.tmp_space.is_none() {
                // allocateTempSpace (C zeroes the first 8 bytes of the
                // allocation, 4 before and 4 after `pTmpSpace`).
                self.sh.tmp_space = Some(vec![0u8; self.sh.params.page_size as usize]);
            }
        } else {
            cur.cur_pager_flags = pager::GET_READONLY;
        }
        // New cursors go to the front of C's list (`seq`); reusing the
        // lowest free slot keeps handles small.  The list order is the
        // order in which saveAllCursors and tripping release pages, which
        // decides the order of the cache's dirty list.
        cur.seq = self.next_cursor_seq;
        self.next_cursor_seq += 1;
        let slot = match self.cursors.iter().position(Option::is_none) {
            Some(i) => {
                self.cursors[i] = Some(cur);
                i
            }
            None => {
                self.cursors.push(Some(cur));
                self.cursors.len() - 1
            }
        };
        Ok(CursorId(slot as u32))
    }

    /// `sqlite3BtreeCloseCursor`
    pub fn close_cursor(&mut self, c: CursorId) {
        if let Some(mut cur) = self.cursors[c.0 as usize].take() {
            release_all_cursor_pages(&mut self.sh, &mut cur);
            self.sh.unlock_if_unused();
        }
    }

    /// `sqlite3BtreeCursorHintFlags`
    pub fn cursor_hint_flags(&mut self, c: CursorId, x: u32) {
        self.parts(c).1.hints = x as u8;
    }

    /// `sqlite3BtreeCursorHasHint`: whether hint `mask` is set.
    pub fn cursor_has_hint(&mut self, c: CursorId, mask: u32) -> bool {
        u32::from(self.parts(c).1.hints) & mask != 0
    }

    /// `sqlite3BtreeCursorPin`
    pub fn cursor_pin(&mut self, c: CursorId) {
        self.parts(c).1.cur_flags |= btcf::PINNED;
    }

    /// `sqlite3BtreeCursorUnpin`
    pub fn cursor_unpin(&mut self, c: CursorId) {
        self.parts(c).1.cur_flags &= !btcf::PINNED;
    }

    /// The cursor's state (`eState`, one of [`cursor_state`]).
    pub fn cursor_state(&self, c: CursorId) -> u8 {
        self.cur(c).e_state
    }

    /// The cursor's `skipNext`.
    pub fn cursor_skip_next(&self, c: CursorId) -> i32 {
        self.cur(c).skip_next
    }

    /// `sqlite3BtreeEof`
    pub fn eof(&self, c: CursorId) -> bool {
        self.cur(c).e_state != VALID
    }

    /// `sqlite3BtreeCursorIsValidNN`
    pub fn cursor_is_valid(&self, c: CursorId) -> bool {
        self.cur(c).e_state == VALID
    }

    /// `sqlite3BtreeCursorHasMoved`
    pub fn cursor_has_moved(&self, c: CursorId) -> bool {
        self.cur(c).e_state != VALID
    }

    /// `sqlite3BtreeClearCursor`
    pub fn clear_cursor(&mut self, c: CursorId) {
        let cur = self.parts(c).1;
        cur.key = None;
        cur.e_state = INVALID;
    }

    /// `saveCursorPosition` (exposed for tests and the VDBE).
    pub fn save_cursor_position(&mut self, c: CursorId) -> Result<()> {
        let (sh, cur) = self.parts(c);
        save_cursor_position(sh, cur)
    }

    /// `sqlite3BtreeCursorRestore`: restore a saved position.  Returns
    /// whether the cursor now points at a different row.
    pub fn cursor_restore(&mut self, c: CursorId) -> Result<bool> {
        let (sh, cur) = self.parts(c);
        restore_cursor_position(sh, cur)?;
        Ok(cur.e_state != VALID)
    }

    /// `sqlite3BtreeFirst`.  Returns `true` if the b-tree is empty.
    pub fn first(&mut self, c: CursorId) -> Result<bool> {
        let (sh, cur) = self.parts(c);
        match move_to_root(sh, cur) {
            Ok(()) => move_to_leftmost(sh, cur).map(|()| false),
            Err(e) if e == ErrorCode::EMPTY => Ok(true),
            Err(e) => Err(e),
        }
    }

    /// `sqlite3BtreeIsEmpty`
    pub fn is_empty(&mut self, c: CursorId) -> Result<bool> {
        let (sh, cur) = self.parts(c);
        if cur.e_state == VALID {
            return Ok(false);
        }
        match move_to_root(sh, cur) {
            Err(e) if e == ErrorCode::EMPTY => Ok(true),
            Err(e) => Err(e),
            Ok(()) => Ok(false),
        }
    }

    /// `sqlite3BtreeLast`.  Returns `true` if the b-tree is empty.
    pub fn last(&mut self, c: CursorId) -> Result<bool> {
        let (sh, cur) = self.parts(c);
        if cur.e_state == VALID && cur.cur_flags & btcf::AT_LAST != 0 {
            return Ok(false);
        }
        match move_to_root(sh, cur) {
            Ok(()) => {
                let rc = move_to_rightmost(sh, cur);
                if rc.is_ok() {
                    cur.cur_flags |= btcf::AT_LAST;
                } else {
                    cur.cur_flags &= !btcf::AT_LAST;
                }
                rc.map(|()| false)
            }
            Err(e) if e == ErrorCode::EMPTY => Ok(true),
            Err(e) => Err(e),
        }
    }

    /// `sqlite3BtreeNext`.  `Err(SQLITE_DONE)` past the last entry.
    pub fn next(&mut self, c: CursorId) -> Result<()> {
        let (sh, cur) = self.parts(c);
        next(sh, cur)
    }

    /// `sqlite3BtreePrevious`.  `Err(SQLITE_DONE)` before the first entry.
    pub fn previous(&mut self, c: CursorId) -> Result<()> {
        let (sh, cur) = self.parts(c);
        previous(sh, cur)
    }

    /// `sqlite3BtreeTableMoveto`: seek a table cursor to rowid `int_key`.
    /// Returns C's `*pRes`: 0 on an exact match, negative if the cursor is
    /// left on a smaller key, positive if on a larger one.
    pub fn table_moveto(&mut self, c: CursorId, int_key: i64, bias_right: bool) -> Result<i32> {
        let (sh, cur) = self.parts(c);
        table_moveto(sh, cur, int_key, bias_right)
    }

    /// `sqlite3BtreeIndexMoveto`: seek an index cursor.  Returns `*pRes`
    /// as for [`table_moveto`](Self::table_moveto).
    pub fn index_moveto(&mut self, c: CursorId, key: &mut dyn UnpackedKey) -> Result<i32> {
        let (sh, cur) = self.parts(c);
        index_moveto(sh, cur, key)
    }

    /// `sqlite3BtreeIntegerKey`
    pub fn integer_key(&mut self, c: CursorId) -> i64 {
        let (sh, cur) = self.parts(c);
        get_cell_info(sh, cur);
        cur.info.n_key
    }

    /// `sqlite3BtreePayloadSize`
    pub fn payload_size(&mut self, c: CursorId) -> u32 {
        let (sh, cur) = self.parts(c);
        get_cell_info(sh, cur);
        cur.info.n_payload
    }

    /// `sqlite3BtreeMaxRecordSize`
    pub fn max_record_size(&self) -> i64 {
        i64::from(self.sh.params.page_size) * i64::from(self.sh.n_page)
    }

    /// `sqlite3BtreeOffset`: the file offset of the cell's payload.
    pub fn offset(&mut self, c: CursorId) -> i64 {
        let (sh, cur) = self.parts(c);
        get_cell_info(sh, cur);
        let pgno = sh.mem(cur.cur_page()).pgno;
        i64::from(sh.params.page_size) * (i64::from(pgno) - 1) + cur.info.payload as i64
    }

    /// `sqlite3BtreePayload`: read `buf.len()` payload bytes from `offset`.
    pub fn payload(&mut self, c: CursorId, offset: u32, buf: &mut [u8]) -> Result<()> {
        let (sh, cur) = self.parts(c);
        access_payload(sh, cur, offset, buf)
    }

    /// `sqlite3BtreePayloadChecked`: as [`payload`](Self::payload) but
    /// restores a saved cursor first.
    pub fn payload_checked(&mut self, c: CursorId, offset: u32, buf: &mut [u8]) -> Result<()> {
        let (sh, cur) = self.parts(c);
        if cur.e_state == VALID {
            return access_payload(sh, cur, offset, buf);
        }
        if cur.e_state == INVALID {
            return Err(ErrorCode::ABORT);
        }
        restore_cursor_position(sh, cur)?;
        access_payload(sh, cur, offset, buf)
    }

    /// What `OP_Column` needs when it loads a row, in one call: the
    /// payload size, the length of the part on the page, and the record's
    /// header-size varint (as [`payload_header_varint`](Self::payload_header_varint)).
    pub fn row_load(&mut self, c: CursorId) -> (u32, u32, (u32, u32), PageId, u32) {
        let (sh, cur) = self.parts(c);
        get_cell_info(sh, cur);
        let n_payload = cur.info.n_payload;
        let id = cur.cur_page();
        let ps = sh.params.page_size as usize;
        let d = sh.pager.data(id);
        let start = cur.info.payload.min(ps);
        let amt = (cur.info.n_local as usize).min(ps - start);
        // The varint, read from the page even past the local payload.
        let rest = &d[start.min(d.len())..];
        let hdr = if rest.first().is_some_and(|&b| b < 0x80) {
            (u32::from(rest[0]), 1)
        } else if rest.len() >= 9 {
            let (v, n) = crate::util::varint::get_varint32(rest);
            (v, n as u32)
        } else {
            let mut b = [0u8; 9];
            b[..rest.len()].copy_from_slice(rest);
            if b[0] < 0x80 {
                (u32::from(b[0]), 1)
            } else {
                let (v, n) = crate::util::varint::get_varint32(&b);
                (v, n as u32)
            }
        };
        (n_payload, amt as u32, hdr, id, start as u32)
    }

    /// The content of page `id` (one the cursor holds), for reading a row
    /// in place.
    pub fn page_bytes(&self, id: PageId) -> &[u8] {
        self.sh.pager.data(id)
    }

    /// `sqlite3BtreePayloadFetch`: the part of the payload stored on the
    /// cursor's page.
    pub fn payload_fetch(&mut self, c: CursorId) -> &[u8] {
        let (sh, cur) = self.parts(c);
        let id = cur.cur_page();
        let ps = sh.params.page_size as usize;
        let start = cur.info.payload.min(ps);
        let amt = (cur.info.n_local as usize).min(ps - start);
        &sh.pager.data(id)[start..start + amt]
    }

    /// The varint at the start of the payload (a record's header size), read
    /// as C's `getVarint32(pC->aRow, ...)` does: from the page, even past
    /// the local payload (a corrupt cell can have none).  Its value and size.
    pub fn payload_header_varint(&mut self, c: CursorId) -> (u32, u32) {
        let (sh, cur) = self.parts(c);
        let id = cur.cur_page();
        let d = sh.pager.data(id);
        let start = cur.info.payload.min(d.len());
        let mut b = [0u8; 9];
        let k = (d.len() - start).min(9);
        b[..k].copy_from_slice(&d[start..start + k]);
        if b[0] < 0x80 {
            (u32::from(b[0]), 1)
        } else {
            let (v, n) = crate::util::varint::get_varint32(&b);
            (v, n as u32)
        }
    }

    /// `sqlite3VdbeMemFromBtreeZeroOffset`: the first `amt` bytes of the
    /// payload, straight from the page when they are all there (with no
    /// checks of the cell), else through `sqlite3BtreePayload`.
    pub fn payload_zero_offset(&mut self, c: CursorId, amt: u32) -> Result<Vec<u8>> {
        let local = self.payload_fetch(c);
        if amt as usize <= local.len() {
            return Ok(local[..amt as usize].to_vec());
        }
        // sqlite3VdbeMemFromBtree
        if u64::from(amt) >= crate::malloc::MAX_ALLOCATION_SIZE {
            return Err(ErrorCode::NOMEM);
        }
        if u64::from(amt) > self.max_record_size() as u64 {
            return Err(ErrorCode::CORRUPT);
        }
        let mut buf = vec![0u8; amt as usize];
        self.payload(c, 0, &mut buf)?;
        Ok(buf)
    }

    /// `sqlite3BtreeRowCountEst`
    pub fn row_count_est(&self, c: CursorId) -> i64 {
        let cur = self.cur(c);
        if cur.e_state != VALID {
            return 0;
        }
        let m = self.sh.mem(cur.cur_page());
        if !m.leaf {
            return -1;
        }
        let mut n = i64::from(m.n_cell);
        for i in 0..cur.i_page as usize {
            let p = cur.ap_page[i].expect("page");
            n *= i64::from(self.sh.mem(p).n_cell) + 1;
        }
        n
    }

    /// For tests: decode page `pgno` as a b-tree page and return, for each
    /// cell, the size the cell parser computes, the size the cell sizer
    /// computes (C asserts these agree in debug builds), the local payload
    /// size the parser found and what `btreePayloadToLocal` says it is.
    #[doc(hidden)]
    pub fn debug_cell_sizes(&mut self, pgno: Pgno) -> Result<Vec<(u16, u16, u16, i32)>> {
        let id = self.sh.get_and_init_page(pgno, pager::GET_READONLY)?;
        let m = self.sh.mem(id);
        let d = self.sh.data(id);
        let v = (0..m.n_cell as usize)
            .map(|i| {
                let c = m.find_cell(d, i);
                let info = m.parse_cell(d, c);
                let to_local = if m.kind == PageKind::TableInterior {
                    0
                } else {
                    m.payload_to_local(i64::from(info.n_payload))
                };
                (info.n_size, m.cell_size_ptr(d, c), info.n_local, to_local)
            })
            .collect();
        self.sh.release(id);
        Ok(v)
    }

    /// `sqlite3BtreeCount`: the number of entries in the b-tree.  (The
    /// connection's interrupt flag is not consulted yet.)
    pub fn count(&mut self, c: CursorId) -> Result<i64> {
        let (sh, cur) = self.parts(c);
        let mut n_entry: i64 = 0;
        match move_to_root(sh, cur) {
            Err(e) if e == ErrorCode::EMPTY => return Ok(0),
            Err(e) => return Err(e),
            Ok(()) => {}
        }
        loop {
            let mut id = cur.cur_page();
            let m = sh.mem(id);
            if m.leaf || !m.int_key {
                n_entry += i64::from(m.n_cell);
            }
            if m.leaf {
                loop {
                    if cur.i_page == 0 {
                        move_to_root(sh, cur)?;
                        return Ok(n_entry);
                    }
                    move_to_parent(sh, cur);
                    if cur.ix < sh.mem(cur.cur_page()).n_cell {
                        break;
                    }
                }
                cur.ix += 1;
                id = cur.cur_page();
            }
            let m = sh.mem(id);
            let d = sh.data(id);
            let child = if cur.ix == m.n_cell {
                get4(d, m.hdr_offset as usize + 8)
            } else {
                get4(d, m.find_cell(d, cur.ix as usize))
            };
            move_to_child(sh, cur, child)?;
        }
    }
}

// ---------------------------------------------------------------------------
// Cursor movement (free functions over the split borrow)
// ---------------------------------------------------------------------------

/// `btreeReleaseAllCursorPages`
fn release_all_cursor_pages(sh: &mut Shared, cur: &mut BtCursor) {
    if cur.i_page >= 0 {
        for i in 0..cur.i_page as usize {
            if let Some(p) = cur.ap_page[i].take() {
                sh.release(p);
            }
        }
        if let Some(p) = cur.page.take() {
            sh.release(p);
        }
        cur.i_page = -1;
    }
}

/// `getCellInfo`
fn get_cell_info(sh: &Shared, cur: &mut BtCursor) {
    if cur.info.n_size == 0 {
        cur.cur_flags |= btcf::VALID_NKEY;
        let id = cur.cur_page();
        cur.info = sh.mem(id).parse_cell_idx(sh.data(id), cur.ix as usize);
    }
}

/// `saveCursorKey`
fn save_cursor_key(sh: &mut Shared, cur: &mut BtCursor) -> Result<()> {
    if cur.cur_int_key {
        get_cell_info(sh, cur);
        cur.n_key = cur.info.n_key;
        Ok(())
    } else {
        get_cell_info(sh, cur);
        cur.n_key = i64::from(cur.info.n_payload);
        let n = cur.n_key as usize;
        let mut key = vec![0u8; n + 9 + 8];
        access_payload(sh, cur, 0, &mut key[..n])?;
        cur.key = Some(key);
        Ok(())
    }
}

/// `saveCursorPosition`
fn save_cursor_position(sh: &mut Shared, cur: &mut BtCursor) -> Result<()> {
    if cur.cur_flags & btcf::PINNED != 0 {
        return Err(ErrorCode::CONSTRAINT_PINNED);
    }
    if cur.e_state == SKIPNEXT {
        cur.e_state = VALID;
    } else {
        cur.skip_next = 0;
    }
    let rc = save_cursor_key(sh, cur);
    if rc.is_ok() {
        release_all_cursor_pages(sh, cur);
        cur.e_state = REQUIRESEEK;
    }
    cur.cur_flags &= !(btcf::VALID_NKEY | btcf::VALID_OVFL | btcf::AT_LAST);
    rc
}

/// `btreeMoveto`
fn btree_moveto(
    sh: &mut Shared,
    cur: &mut BtCursor,
    key: Option<&[u8]>,
    n_key: i64,
    bias: bool,
) -> Result<i32> {
    match key {
        Some(k) => {
            let ki = cur.key_info.clone().ok_or(ErrorCode::CORRUPT)?;
            let mut idx_key = ki.unpack(&k[..n_key as usize])?;
            index_moveto(sh, cur, idx_key.as_mut())
        }
        None => table_moveto(sh, cur, n_key, bias),
    }
}

/// `btreeRestoreCursorPosition`
fn btree_restore_cursor_position(sh: &mut Shared, cur: &mut BtCursor) -> Result<()> {
    if cur.e_state == FAULT {
        return Err(ErrorCode(cur.skip_next));
    }
    cur.e_state = INVALID;
    let key = cur.key.take();
    let n_key = cur.n_key;
    match btree_moveto(sh, cur, key.as_deref(), n_key, false) {
        Ok(skip) => {
            if skip != 0 {
                cur.skip_next = skip;
            }
            if cur.skip_next != 0 && cur.e_state == VALID {
                cur.e_state = SKIPNEXT;
            }
            Ok(())
        }
        Err(e) => {
            cur.key = key;
            Err(e)
        }
    }
}

/// `restoreCursorPosition`
fn restore_cursor_position(sh: &mut Shared, cur: &mut BtCursor) -> Result<()> {
    if cur.e_state >= REQUIRESEEK {
        btree_restore_cursor_position(sh, cur)
    } else {
        Ok(())
    }
}

/// `moveToChild`
fn move_to_child(sh: &mut Shared, cur: &mut BtCursor, new_pgno: Pgno) -> Result<()> {
    if cur.i_page as usize >= BTCURSOR_MAX_DEPTH - 1 {
        return Err(ErrorCode::CORRUPT);
    }
    cur.info.n_size = 0;
    cur.cur_flags &= !(btcf::VALID_NKEY | btcf::VALID_OVFL);
    let ip = cur.i_page as usize;
    cur.ai_idx[ip] = cur.ix;
    cur.ap_page[ip] = cur.page;
    cur.ix = 0;
    cur.i_page += 1;
    let mut rc = sh.get_and_init_page(new_pgno, cur.cur_pager_flags);
    if let Ok(id) = rc {
        let m = sh.mem(id);
        if m.n_cell < 1 || m.int_key != cur.cur_int_key {
            sh.release(id);
            rc = Err(ErrorCode::CORRUPT);
        }
    }
    match rc {
        Ok(id) => {
            cur.page = Some(id);
            Ok(())
        }
        Err(e) => {
            cur.i_page -= 1;
            cur.page = cur.ap_page[cur.i_page as usize].take();
            Err(e)
        }
    }
}

/// `moveToParent`
fn move_to_parent(sh: &mut Shared, cur: &mut BtCursor) {
    cur.info.n_size = 0;
    cur.cur_flags &= !(btcf::VALID_NKEY | btcf::VALID_OVFL);
    let up = cur.i_page as usize - 1;
    cur.ix = cur.ai_idx[up];
    let leaf = cur.page.take().expect("page");
    cur.i_page -= 1;
    cur.page = cur.ap_page[up].take();
    sh.release(leaf);
}

/// `moveToRoot`
fn move_to_root(sh: &mut Shared, cur: &mut BtCursor) -> Result<()> {
    let mut skip_init = false;
    if cur.i_page >= 0 {
        if cur.i_page > 0 {
            sh.release(cur.page.take().expect("page"));
            loop {
                cur.i_page -= 1;
                if cur.i_page == 0 {
                    break;
                }
                let p = cur.ap_page[cur.i_page as usize].take().expect("page");
                sh.release(p);
            }
            cur.page = cur.ap_page[0].take();
            skip_init = true;
        }
    } else if cur.pgno_root == 0 {
        cur.e_state = INVALID;
        return Err(ErrorCode::EMPTY);
    } else {
        if cur.e_state >= REQUIRESEEK {
            if cur.e_state == FAULT {
                return Err(ErrorCode(cur.skip_next));
            }
            cur.key = None;
            cur.e_state = INVALID;
        }
        match sh.get_and_init_page(cur.pgno_root, cur.cur_pager_flags) {
            Ok(id) => cur.page = Some(id),
            Err(e) => {
                cur.e_state = INVALID;
                return Err(e);
            }
        }
        cur.i_page = 0;
        cur.cur_int_key = sh.mem(cur.cur_page()).int_key;
    }
    let root = cur.cur_page();
    if !skip_init {
        let m = sh.mem(root);
        if !m.is_init || cur.key_info.is_none() != m.int_key {
            return Err(ErrorCode::CORRUPT);
        }
    }
    cur.ix = 0;
    cur.info.n_size = 0;
    cur.cur_flags &= !(btcf::AT_LAST | btcf::VALID_NKEY | btcf::VALID_OVFL);
    let m = sh.mem(root);
    if m.n_cell > 0 {
        cur.e_state = VALID;
        Ok(())
    } else if !m.leaf {
        if m.pgno != 1 {
            return Err(ErrorCode::CORRUPT);
        }
        let sub = get4(sh.data(root), m.hdr_offset as usize + 8);
        cur.e_state = VALID;
        move_to_child(sh, cur, sub)
    } else {
        cur.e_state = INVALID;
        Err(ErrorCode::EMPTY)
    }
}

/// `moveToLeftmost`
fn move_to_leftmost(sh: &mut Shared, cur: &mut BtCursor) -> Result<()> {
    loop {
        let id = cur.cur_page();
        let m = sh.mem(id);
        if m.leaf {
            return Ok(());
        }
        let d = sh.data(id);
        let pgno = get4(d, m.find_cell(d, cur.ix as usize));
        move_to_child(sh, cur, pgno)?;
    }
}

/// `moveToRightmost`
fn move_to_rightmost(sh: &mut Shared, cur: &mut BtCursor) -> Result<()> {
    loop {
        let id = cur.cur_page();
        let m = sh.mem(id);
        if m.leaf {
            cur.ix = m.n_cell.wrapping_sub(1);
            return Ok(());
        }
        let pgno = get4(sh.data(id), m.hdr_offset as usize + 8);
        cur.ix = m.n_cell;
        move_to_child(sh, cur, pgno)?;
    }
}

/// `sqlite3BtreeNext`
fn next(sh: &mut Shared, cur: &mut BtCursor) -> Result<()> {
    cur.info.n_size = 0;
    cur.cur_flags &= !(btcf::VALID_NKEY | btcf::VALID_OVFL);
    if cur.e_state != VALID {
        return btree_next(sh, cur);
    }
    let m = sh.mem(cur.cur_page());
    cur.ix += 1;
    if cur.ix >= m.n_cell {
        cur.ix -= 1;
        return btree_next(sh, cur);
    }
    if m.leaf {
        Ok(())
    } else {
        move_to_leftmost(sh, cur)
    }
}

/// `btreeNext`
fn btree_next(sh: &mut Shared, cur: &mut BtCursor) -> Result<()> {
    if cur.e_state != VALID {
        restore_cursor_position(sh, cur)?;
        if cur.e_state == INVALID {
            return Err(ErrorCode::DONE);
        }
        if cur.e_state == SKIPNEXT {
            cur.e_state = VALID;
            if cur.skip_next > 0 {
                return Ok(());
            }
        }
    }
    let mut id = cur.cur_page();
    cur.ix = cur.ix.wrapping_add(1);
    let idx = cur.ix;
    let m = sh.mem(id);
    if !m.is_init {
        return Err(ErrorCode::CORRUPT);
    }
    if idx >= m.n_cell {
        if !m.leaf {
            let child = get4(sh.data(id), m.hdr_offset as usize + 8);
            move_to_child(sh, cur, child)?;
            return move_to_leftmost(sh, cur);
        }
        loop {
            if cur.i_page == 0 {
                cur.e_state = INVALID;
                return Err(ErrorCode::DONE);
            }
            move_to_parent(sh, cur);
            id = cur.cur_page();
            if cur.ix < sh.mem(id).n_cell {
                break;
            }
        }
        if sh.mem(id).int_key {
            return next(sh, cur);
        }
        return Ok(());
    }
    if m.leaf {
        Ok(())
    } else {
        move_to_leftmost(sh, cur)
    }
}

/// `sqlite3BtreePrevious`
fn previous(sh: &mut Shared, cur: &mut BtCursor) -> Result<()> {
    cur.cur_flags &= !(btcf::AT_LAST | btcf::VALID_OVFL | btcf::VALID_NKEY);
    cur.info.n_size = 0;
    if cur.e_state != VALID || cur.ix == 0 || !sh.mem(cur.cur_page()).leaf {
        return btree_previous(sh, cur);
    }
    cur.ix -= 1;
    Ok(())
}

/// `btreePrevious`
fn btree_previous(sh: &mut Shared, cur: &mut BtCursor) -> Result<()> {
    if cur.e_state != VALID {
        restore_cursor_position(sh, cur)?;
        if cur.e_state == INVALID {
            return Err(ErrorCode::DONE);
        }
        if cur.e_state == SKIPNEXT {
            cur.e_state = VALID;
            if cur.skip_next < 0 {
                return Ok(());
            }
        }
    }
    let id = cur.cur_page();
    let m = sh.mem(id);
    if !m.is_init {
        return Err(ErrorCode::CORRUPT);
    }
    if !m.leaf {
        let d = sh.data(id);
        let child = get4(d, m.find_cell(d, cur.ix as usize));
        move_to_child(sh, cur, child)?;
        move_to_rightmost(sh, cur)
    } else {
        while cur.ix == 0 {
            if cur.i_page == 0 {
                cur.e_state = INVALID;
                return Err(ErrorCode::DONE);
            }
            move_to_parent(sh, cur);
        }
        cur.ix -= 1;
        let m = sh.mem(cur.cur_page());
        if m.int_key && !m.leaf {
            previous(sh, cur)
        } else {
            Ok(())
        }
    }
}

/// `sqlite3BtreeTableMoveto`
fn table_moveto(
    sh: &mut Shared,
    cur: &mut BtCursor,
    int_key: i64,
    bias_right: bool,
) -> Result<i32> {
    if cur.e_state == VALID && cur.cur_flags & btcf::VALID_NKEY != 0 {
        if cur.info.n_key == int_key {
            return Ok(0);
        }
        if cur.info.n_key < int_key {
            if cur.cur_flags & btcf::AT_LAST != 0 {
                return Ok(-1);
            }
            if cur.info.n_key.wrapping_add(1) == int_key {
                match next(sh, cur) {
                    Ok(()) => {
                        get_cell_info(sh, cur);
                        if cur.info.n_key == int_key {
                            return Ok(0);
                        }
                    }
                    Err(e) if e == ErrorCode::DONE => {}
                    Err(e) => return Err(e),
                }
            }
        }
    }
    match move_to_root(sh, cur) {
        Ok(()) => {}
        Err(e) if e == ErrorCode::EMPTY => return Ok(-1),
        Err(e) => return Err(e),
    }
    let rc: Result<i32>;
    'outer: loop {
        let id = cur.cur_page();
        let m = sh.mem(id).geometry();
        let d = sh.data(id);
        let mut lwr: i32 = 0;
        let mut upr: i32 = i32::from(m.n_cell) - 1;
        let mut idx: i32 = upr >> (1 - i32::from(bias_right));
        let c: i32;
        loop {
            let mut p = m.find_cell_past_ptr(d, idx as usize);
            if m.int_key_leaf {
                loop {
                    let b = rd(d, p);
                    p += 1;
                    if b < 0x80 {
                        break;
                    }
                    if p >= m.bt.page_size as usize {
                        return Err(ErrorCode::CORRUPT);
                    }
                }
            }
            let n_cell_key = get_varint_at(d, p).0 as i64;
            if n_cell_key < int_key {
                lwr = idx + 1;
                if lwr > upr {
                    c = -1;
                    break;
                }
            } else if n_cell_key > int_key {
                upr = idx - 1;
                if lwr > upr {
                    c = 1;
                    break;
                }
            } else {
                cur.ix = idx as u16;
                if !m.leaf {
                    lwr = idx;
                    // goto moveto_table_next_layer
                    let child = if lwr >= i32::from(m.n_cell) {
                        get4(d, m.hdr_offset as usize + 8)
                    } else {
                        get4(d, m.find_cell(d, lwr as usize))
                    };
                    cur.ix = lwr as u16;
                    if let Err(e) = move_to_child(sh, cur, child) {
                        rc = Err(e);
                        break 'outer;
                    }
                    continue 'outer;
                } else {
                    cur.cur_flags |= btcf::VALID_NKEY;
                    cur.info.n_key = n_cell_key;
                    cur.info.n_size = 0;
                    return Ok(0);
                }
            }
            idx = (lwr + upr) >> 1;
        }
        if m.leaf {
            cur.ix = idx as u16;
            rc = Ok(c);
            break;
        }
        let child = if lwr >= i32::from(m.n_cell) {
            get4(d, m.hdr_offset as usize + 8)
        } else {
            get4(d, m.find_cell(d, lwr as usize))
        };
        cur.ix = lwr as u16;
        if let Err(e) = move_to_child(sh, cur, child) {
            rc = Err(e);
            break;
        }
    }
    cur.info.n_size = 0;
    rc
}

/// `indexCellCompare`
fn index_cell_compare(m: &MemPage, d: &[u8], idx: usize, key: &mut dyn UnpackedKey) -> i32 {
    let p = m.find_cell_past_ptr(d, idx);
    let end = m.bt.page_size as usize;
    let mut n_cell = rd(d, p) as usize;
    if n_cell <= m.max1byte_payload as usize {
        if p + n_cell >= end {
            return 99;
        }
        key.compare_in(&d[p + 1..], n_cell)
    } else if rd(d, p + 1) & 0x80 == 0 && {
        n_cell = ((n_cell & 0x7f) << 7) + rd(d, p + 1) as usize;
        n_cell <= m.max_local as usize
    } {
        if p + n_cell >= end {
            return 99;
        }
        key.compare_in(&d[p + 2..], n_cell)
    } else {
        99
    }
}

/// `cursorOnLastPage`
fn cursor_on_last_page(sh: &Shared, cur: &BtCursor) -> bool {
    for i in 0..cur.i_page as usize {
        let p = cur.ap_page[i].expect("page");
        if cur.ai_idx[i] < sh.mem(p).n_cell {
            return false;
        }
    }
    true
}

/// `sqlite3BtreeIndexMoveto`
fn index_moveto(sh: &mut Shared, cur: &mut BtCursor, key: &mut dyn UnpackedKey) -> Result<i32> {
    key.begin_search();
    key.clear_err();
    let mut bypass = false;
    if cur.e_state == VALID && sh.mem(cur.cur_page()).leaf && cursor_on_last_page(sh, cur) {
        let id = cur.cur_page();
        let m = sh.mem(id).geometry();
        let d = sh.data(id);
        if cur.ix == m.n_cell.wrapping_sub(1) {
            let c = index_cell_compare(&m, d, cur.ix as usize, key);
            if c <= 0 && key.err_code().is_ok() {
                return Ok(c);
            }
        }
        if cur.i_page > 0 && index_cell_compare(&m, d, 0, key) <= 0 && key.err_code().is_ok() {
            cur.cur_flags &= !(btcf::VALID_OVFL | btcf::AT_LAST);
            if !m.is_init {
                return Err(ErrorCode::CORRUPT);
            }
            bypass = true;
        }
        if !bypass {
            key.clear_err();
        }
    }
    if !bypass {
        match move_to_root(sh, cur) {
            Ok(()) => {}
            Err(e) if e == ErrorCode::EMPTY => return Ok(-1),
            Err(e) => return Err(e),
        }
    }
    let rc: Result<i32>;
    'outer: loop {
        let id = cur.cur_page();
        let m = sh.mem(id).geometry();
        let end = m.bt.page_size as usize;
        let mut lwr: i32 = 0;
        let mut upr: i32 = i32::from(m.n_cell) - 1;
        let mut idx: i32 = upr >> 1;
        let mut c: i32;
        loop {
            let d = sh.data(id);
            let p = m.find_cell_past_ptr(d, idx as usize);
            let mut n_cell = rd(d, p) as usize;
            if n_cell <= m.max1byte_payload as usize {
                if p + n_cell >= end {
                    rc = Err(ErrorCode::CORRUPT);
                    break 'outer;
                }
                c = key.compare_in(&d[p + 1..], n_cell);
            } else if rd(d, p + 1) & 0x80 == 0
                && {
                    n_cell = ((n_cell & 0x7f) << 7) + rd(d, p + 1) as usize;
                    n_cell <= m.max_local as usize
                }
                && p + n_cell < end
            {
                c = key.compare_in(&d[p + 2..], n_cell);
            } else {
                let body = p - m.child_ptr_size as usize;
                cur.info = m.parse_cell(d, body);
                let n = cur.info.n_key;
                if n < 2 || n / i64::from(sh.params.usable_size) > i64::from(sh.n_page) {
                    rc = Err(ErrorCode::CORRUPT);
                    break 'outer;
                }
                let n = n as usize;
                let mut cell_key = vec![0u8; n + 18];
                cur.ix = idx as u16;
                let r = access_payload(sh, cur, 0, &mut cell_key[..n]);
                cur.cur_flags &= !btcf::VALID_OVFL;
                if let Err(e) = r {
                    rc = Err(e);
                    break 'outer;
                }
                c = key.compare_in(&cell_key, n);
            }
            if c < 0 {
                lwr = idx + 1;
            } else if c > 0 {
                upr = idx - 1;
            } else {
                cur.ix = idx as u16;
                rc = if key.err_code().is_ok() {
                    Ok(0)
                } else {
                    Err(ErrorCode::CORRUPT)
                };
                break 'outer;
            }
            if lwr > upr {
                break;
            }
            idx = (lwr + upr) >> 1;
        }
        if m.leaf {
            cur.ix = idx as u16;
            rc = Ok(c);
            break;
        }
        let d = sh.data(id);
        let child = if lwr >= i32::from(m.n_cell) {
            get4(d, m.hdr_offset as usize + 8)
        } else {
            get4(d, m.find_cell(d, lwr as usize))
        };
        cur.info.n_size = 0;
        cur.cur_flags &= !(btcf::VALID_NKEY | btcf::VALID_OVFL);
        if cur.i_page as usize >= BTCURSOR_MAX_DEPTH - 1 {
            return Err(ErrorCode::CORRUPT);
        }
        let ip = cur.i_page as usize;
        cur.ai_idx[ip] = lwr as u16;
        cur.ap_page[ip] = cur.page;
        cur.ix = 0;
        cur.i_page += 1;
        let mut r = sh.get_and_init_page(child, cur.cur_pager_flags);
        if let Ok(nid) = r {
            let nm = sh.mem(nid);
            if nm.n_cell < 1 || nm.int_key != cur.cur_int_key {
                sh.release(nid);
                r = Err(ErrorCode::CORRUPT);
            }
        }
        match r {
            Ok(nid) => cur.page = Some(nid),
            Err(e) => {
                cur.i_page -= 1;
                cur.page = cur.ap_page[cur.i_page as usize].take();
                rc = Err(e);
                break;
            }
        }
    }
    cur.info.n_size = 0;
    rc
}

/// The direction of [`access_payload_op`]: C's `eOp`.
enum PayloadOp<'a> {
    /// Copy payload bytes into the buffer.
    Read(&'a mut [u8]),
    /// Copy the buffer over payload bytes (incremental blob writes).
    Write(&'a [u8]),
}

impl PayloadOp<'_> {
    fn len(&self) -> usize {
        match self {
            PayloadOp::Read(b) => b.len(),
            PayloadOp::Write(b) => b.len(),
        }
    }
    fn is_write(&self) -> bool {
        matches!(self, PayloadOp::Write(_))
    }
}

/// `copyPayload`: copy `n` bytes between offset `at` of page `id` and
/// offset `out` of the buffer, making the page writable first for a
/// write.
fn copy_payload(
    sh: &mut Shared,
    id: PageId,
    at: usize,
    op: &mut PayloadOp<'_>,
    out: usize,
    n: usize,
) -> Result<()> {
    match op {
        PayloadOp::Read(buf) => {
            buf[out..out + n].copy_from_slice(&sh.data(id)[at..at + n]);
        }
        PayloadOp::Write(buf) => {
            sh.pager.write(id)?;
            let ps = sh.params.page_size as usize;
            sh.pager.page_mut(id).data[..ps][at..at + n].copy_from_slice(&buf[out..out + n]);
        }
    }
    Ok(())
}

/// `accessPayload` (reading): copy payload bytes from `offset` into
/// `buf`, following the overflow chain and caching its page numbers.
fn access_payload(sh: &mut Shared, cur: &mut BtCursor, offset: u32, buf: &mut [u8]) -> Result<()> {
    access_payload_op(sh, cur, offset, PayloadOp::Read(buf))
}

/// `accessPayload`
fn access_payload_op(
    sh: &mut Shared,
    cur: &mut BtCursor,
    offset: u32,
    mut op: PayloadOp<'_>,
) -> Result<()> {
    let id = cur.cur_page();
    let m = sh.mem(id);
    if cur.ix >= m.n_cell {
        return Err(ErrorCode::CORRUPT);
    }
    get_cell_info(sh, cur);
    let a_payload = cur.info.payload;
    let usable = sh.params.usable_size;
    if (a_payload as u64) > u64::from(usable.wrapping_sub(u32::from(cur.info.n_local))) {
        return Err(ErrorCode::CORRUPT);
    }
    let mut offset = offset;
    let mut amt = op.len() as u32;
    let mut out = 0usize;
    let n_local = u32::from(cur.info.n_local);
    if offset < n_local {
        let mut a = amt;
        if a + offset > n_local {
            a = n_local - offset;
        }
        copy_payload(sh, id, a_payload + offset as usize, &mut op, 0, a as usize)?;
        offset = 0;
        out += a as usize;
        amt -= a;
    } else {
        offset -= n_local;
    }
    if amt > 0 {
        let ovfl_size = usable - 4;
        let mut next_page = get4(sh.data(id), a_payload + n_local as usize);
        let mut i_idx = 0usize;
        if cur.cur_flags & btcf::VALID_OVFL == 0 {
            let n_ovfl =
                (i64::from(cur.info.n_payload) - i64::from(n_local) + i64::from(ovfl_size) - 1)
                    / i64::from(ovfl_size);
            cur.overflow.clear();
            cur.overflow.resize(n_ovfl.max(0) as usize, 0);
            cur.cur_flags |= btcf::VALID_OVFL;
        } else {
            let k = (offset / ovfl_size) as usize;
            if cur.overflow.get(k).copied().unwrap_or(0) != 0 {
                i_idx = k;
                next_page = cur.overflow[k];
                offset %= ovfl_size;
            }
        }
        while next_page != 0 {
            if next_page > sh.n_page {
                return Err(ErrorCode::CORRUPT);
            }
            if i_idx >= cur.overflow.len() {
                cur.overflow.resize(i_idx + 1, 0);
            }
            cur.overflow[i_idx] = next_page;
            if offset >= ovfl_size {
                let cached = cur.overflow.get(i_idx + 1).copied().unwrap_or(0);
                if cached != 0 {
                    next_page = cached;
                } else {
                    next_page = sh.overflow_next(next_page)?;
                }
                offset -= ovfl_size;
            } else {
                let mut a = amt;
                if a + offset > ovfl_size {
                    a = ovfl_size - offset;
                }
                // SQLITE_DIRECT_OVERFLOW_READ: C reads a whole overflow
                // page's worth straight from the file when it is safe (and
                // its output buffer has four bytes before the target to
                // hold the next-page number), leaving the cache untouched.
                if !op.is_write() && offset == 0 && out >= 4 && sh.pager.direct_read_ok(next_page) {
                    let mut tmp = vec![0u8; a as usize + 4];
                    let off = i64::from(sh.params.page_size) * (i64::from(next_page) - 1);
                    let r = sh.pager.read_direct(&mut tmp, off);
                    next_page = get4(&tmp, 0);
                    if let PayloadOp::Read(buf) = &mut op {
                        buf[out..out + a as usize].copy_from_slice(&tmp[4..]);
                    }
                    r?;
                } else {
                    let flags = if op.is_write() {
                        0
                    } else {
                        pager::GET_READONLY
                    };
                    let pid = sh.pager.get(next_page, flags)?;
                    if op.is_write() && (sh.pager.page_ref_count(pid) != 1 || sh.mem(pid).is_init) {
                        sh.pager.unref(pid);
                        return Err(ErrorCode::CORRUPT);
                    }
                    next_page = get4(sh.pager.data(pid), 0);
                    let r = copy_payload(sh, pid, offset as usize + 4, &mut op, out, a as usize);
                    sh.pager.unref(pid);
                    r?;
                    offset = 0;
                }
                amt -= a;
                if amt == 0 {
                    return Ok(());
                }
                out += a as usize;
            }
            i_idx += 1;
        }
    }
    if amt > 0 {
        return Err(ErrorCode::CORRUPT);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(kind_flag: u8, usable: u32) -> MemPage {
        let mut m = MemPage {
            bt: BtParams {
                page_size: usable,
                usable_size: usable,
                ..Default::default()
            },
            ..Default::default()
        };
        let u = usable;
        m.bt.max_local = ((u - 12) * 64 / 255 - 23) as u16;
        m.bt.min_local = ((u - 12) * 32 / 255 - 23) as u16;
        m.bt.max_leaf = (u - 35) as u16;
        m.bt.min_leaf = m.bt.min_local;
        m.bt.max1byte_payload = 127;
        m.decode_flags(kind_flag).unwrap();
        m
    }

    #[test]
    fn payload_size_varint_clipping() {
        // Nine continuation bytes: C reads 9*7 bits and masks to 32.
        let d = [0xffu8; 12];
        let (n, p) = get_payload_size(&d, 0);
        assert_eq!(p, 9);
        assert_eq!(n, 0xffff_ffff);
        let d = [0x81u8, 0x00];
        assert_eq!(get_payload_size(&d, 0), (128, 2));
    }

    #[test]
    fn table_leaf_cell_parse_and_size_agree() {
        let m = page(PTF_LEAFDATA | PTF_INTKEY | PTF_LEAF, 4096);
        // payload 3 bytes, rowid 300 (2-byte varint)
        let d = [3u8, 0x82, 0x2c, 1, 2, 3, 0, 0];
        let info = m.parse_cell(&d, 0);
        assert_eq!(info.n_key, 300);
        assert_eq!(info.n_payload, 3);
        assert_eq!(info.payload, 3);
        assert_eq!(info.n_size, 6);
        assert_eq!(m.cell_size_ptr(&d, 0), 6);
    }

    #[test]
    fn nine_byte_rowid_cell_size() {
        let m = page(PTF_LEAFDATA | PTF_INTKEY | PTF_LEAF, 4096);
        let mut d = vec![1u8];
        d.extend([0xff; 8]);
        d.push(0x01);
        d.push(7);
        let info = m.parse_cell(&d, 0);
        assert_eq!(info.payload, 10);
        assert_eq!(info.n_size, 11);
        assert_eq!(m.cell_size_ptr(&d, 0), 11);
    }

    #[test]
    fn overflow_local_size() {
        let m = page(PTF_LEAFDATA | PTF_INTKEY | PTF_LEAF, 1024);
        let n_payload = 5000u32;
        let mut d = vec![0u8; 64];
        let k = crate::util::varint::put_varint(&mut d, u64::from(n_payload));
        d[k] = 1;
        let info = m.parse_cell(&d, 0);
        let local = m.payload_to_local(i64::from(n_payload));
        assert_eq!(i32::from(info.n_local), local);
        assert_eq!(info.n_size as usize, k + 1 + local as usize + 4);
        assert_eq!(m.cell_size_ptr(&d, 0), info.n_size);
    }
}
