//! The readers of `fts5_index.c`: `Fts5SegIter` (one segment, or the
//! in-memory hash), `Fts5Iter` (several merged), and the position-list
//! filters by column.

use std::sync::{Arc, Mutex};

use super::{
    at, fgv32, gv, gv32, query, segment_rowid, tail, tombstone_rowid, DlidxIter, Fts5Data, Ix, Seg,
    Structure, DATA_ZERO_PADDING,
};
use crate::error::ErrorCode;
use crate::ext::fts5::config::{CURRENT_VERSION, DETAIL_COLUMNS, DETAIL_FULL, DETAIL_NONE};

/// `FTS5_SEGITER_ONETERM`
pub(super) const SEGITER_ONETERM: i32 = 0x01;
/// `FTS5_SEGITER_REVERSE`
pub(super) const SEGITER_REVERSE: i32 = 0x02;

/// `Fts5Colset`: the columns a query is restricted to, in order.
pub(crate) type Colset = Vec<i32>;

/// `Fts5IndexIter`: what an index iterator gives its user.
#[derive(Debug, Default, Clone)]
pub(crate) struct Fts5IndexIter {
    pub(crate) i_rowid: i64,
    /// `pData`: the position list (or column list) of the current row.
    pub(crate) data: Vec<u8>,
    /// `nData`
    pub(crate) n_data: usize,
    pub(crate) b_eof: bool,
}

impl Fts5IndexIter {
    /// The position list (`pData`, `nData`).
    pub(crate) fn poslist(&self) -> &[u8] {
        &self.data[..self.n_data.min(self.data.len())]
    }
}

/// Which `xNext` a segment iterator uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum NextKind {
    /// `fts5SegIterNext`
    #[default]
    Normal,
    /// `fts5SegIterNext_Reverse`
    Reverse,
    /// `fts5SegIterNext_None`
    None,
}

/// `Fts5TombstoneArray`: the tombstone pages of a segment, read when
/// first needed.
#[derive(Debug, Default)]
pub(super) struct TombArray {
    pub(super) pages: Vec<Option<Fts5Data>>,
}

/// `Fts5SegIter`
#[derive(Debug, Default)]
pub(super) struct SegIter {
    /// `pSeg`: a copy of the segment (none for the hash).
    pub(super) seg: Option<Seg>,
    /// Where the segment is in the structure (for `fts5TrimSegments`).
    pub(super) seg_pos: Option<(usize, usize)>,
    pub(super) flags: i32,
    pub(super) i_leaf_pgno: i32,
    pub(super) leaf: Option<Fts5Data>,
    pub(super) next_leaf: Option<Fts5Data>,
    pub(super) i_leaf_offset: usize,
    pub(super) tomb: Option<Arc<Mutex<TombArray>>>,
    pub(super) x_next: NextKind,
    pub(super) i_term_leaf_pgno: i32,
    pub(super) i_term_leaf_offset: usize,
    pub(super) i_pgidx_off: usize,
    pub(super) i_endof_doclist: usize,
    pub(super) i_rowid_offset: usize,
    pub(super) rowid_offsets: Vec<usize>,
    pub(super) dlidx: Option<DlidxIter>,
    pub(super) term: Vec<u8>,
    pub(super) i_rowid: i64,
    pub(super) n_pos: i32,
    pub(super) b_del: bool,
}

/// `fts5GetPoslistSize`: (bytes read, size, delete flag).
pub(super) fn get_poslist_size(p: &[u8], i: usize) -> (usize, i32, bool) {
    let mut n = i;
    let sz = fgv32(p, &mut n);
    (n - i, sz / 2, sz & 1 != 0)
}

impl SegIter {
    fn segid(&self) -> i32 {
        self.seg.map_or(0, |s| s.i_segid)
    }

    fn leaf(&self) -> &Fts5Data {
        self.leaf.as_ref().expect("a leaf")
    }

    fn corrupt(&self, ix: &mut Ix<'_>) {
        ix.corrupt_iter(self.i_leaf_pgno, self.segid());
    }

    /// `fts5SegIterNextPage`
    pub(super) fn next_page(&mut self, ix: &mut Ix<'_>) {
        let seg = self.seg.expect("a segment");
        self.leaf = None;
        self.i_leaf_pgno += 1;
        if let Some(n) = self.next_leaf.take() {
            self.leaf = Some(n);
        } else if self.i_leaf_pgno <= seg.pgno_last {
            self.leaf = ix.leaf_read(segment_rowid(seg.i_segid, self.i_leaf_pgno));
        }
        if let Some(l) = &self.leaf {
            self.i_pgidx_off = l.sz_leaf;
            if l.is_termless() {
                self.i_endof_doclist = l.nn + 1;
            } else {
                let (v, k) = gv32(&l.p, self.i_pgidx_off);
                self.i_endof_doclist = v as usize;
                self.i_pgidx_off += k;
            }
        }
    }

    /// `fts5SegIterLoadNPos`
    pub(super) fn load_npos(&mut self, ix: &mut Ix<'_>) {
        if !ix.ok() {
            return;
        }
        let mut off = self.i_leaf_offset;
        let leaf = self.leaf.as_ref().expect("a leaf");
        if ix.cfg.e_detail == DETAIL_NONE {
            let eod = self.i_endof_doclist.min(leaf.sz_leaf);
            self.b_del = false;
            self.n_pos = 1;
            if off < eod && leaf.p[off] == 0 {
                self.b_del = true;
                off += 1;
                if off < eod && leaf.p[off] == 0 {
                    self.n_pos = 1;
                    off += 1;
                } else {
                    self.n_pos = 0;
                }
            }
        } else {
            let sz = fgv32(&leaf.p, &mut off);
            self.b_del = sz & 1 != 0;
            self.n_pos = sz >> 1;
        }
        self.i_leaf_offset = off;
    }

    /// `fts5SegIterLoadRowid`
    fn load_rowid(&mut self, ix: &mut Ix<'_>) {
        let mut off = self.i_leaf_offset;
        while off >= self.leaf().sz_leaf {
            self.next_page(ix);
            if self.leaf.is_none() {
                if ix.ok() {
                    self.corrupt(ix);
                }
                return;
            }
            off = 4;
        }
        let (v, k) = gv(&self.leaf().p, off);
        self.i_rowid = v as i64;
        self.i_leaf_offset = off + k;
    }

    /// `fts5SegIterLoadTerm`
    pub(super) fn load_term(&mut self, ix: &mut Ix<'_>, n_keep: usize) {
        let leaf = self.leaf.as_ref().expect("a leaf");
        let mut off = self.i_leaf_offset;
        let (n_new, k) = gv32(&leaf.p, off);
        off += k;
        let n_new = n_new as usize;
        if off + n_new > leaf.sz_leaf || n_keep > self.term.len() || n_new == 0 {
            self.corrupt(ix);
            return;
        }
        self.term.truncate(n_keep);
        self.term.extend_from_slice(&leaf.p[off..off + n_new]);
        off += n_new;
        self.i_term_leaf_offset = off;
        self.i_term_leaf_pgno = self.i_leaf_pgno;
        self.i_leaf_offset = off;
        if self.i_pgidx_off >= leaf.nn {
            self.i_endof_doclist = leaf.nn + 1;
        } else {
            let (extra, k) = gv32(&leaf.p, self.i_pgidx_off);
            self.i_pgidx_off += k;
            self.i_endof_doclist += extra as usize;
        }
        self.load_rowid(ix);
    }

    /// `fts5SegIterSetNext`
    pub(super) fn set_next(&mut self, ix: &Ix<'_>) {
        self.x_next = if self.flags & SEGITER_REVERSE != 0 {
            NextKind::Reverse
        } else if ix.cfg.e_detail == DETAIL_NONE {
            NextKind::None
        } else {
            NextKind::Normal
        };
    }

    /// `fts5SegIterAllocTombstone`
    pub(super) fn alloc_tombstone(&mut self, rc: &mut ErrorCode) {
        if let Some(s) = self.seg {
            if s.n_pg_tombstone > 0 {
                // (sqlite3Fts5MallocZero of the array: C refuses requests
                // over SQLITE_MAX_ALLOCATION_SIZE.)
                let n_byte = 8 + 8 * (i64::from(s.n_pg_tombstone) + 1);
                if *rc != ErrorCode::OK {
                    return;
                }
                if n_byte as u64 > crate::malloc::MAX_ALLOCATION_SIZE {
                    *rc = ErrorCode::NOMEM;
                    return;
                }
                let mut t = TombArray::default();
                t.pages.resize_with(s.n_pg_tombstone as usize, || None);
                self.tomb = Some(Arc::new(Mutex::new(t)));
            }
        }
    }

    /// `fts5SegIterInit`
    pub(super) fn init(ix: &mut Ix<'_>, seg: Seg, pos: Option<(usize, usize)>) -> SegIter {
        let mut it = SegIter::default();
        if seg.pgno_first == 0 {
            // C leaves `pSeg` unset here.
            return it;
        }
        if ix.ok() {
            it.set_next(ix);
            it.seg = Some(seg);
            it.seg_pos = pos;
            it.i_leaf_pgno = seg.pgno_first - 1;
            loop {
                it.next_page(ix);
                if !(ix.ok() && it.leaf.as_ref().is_some_and(|l| l.nn == 4)) {
                    break;
                }
            }
        }
        if ix.ok() && it.leaf.is_some() {
            it.i_leaf_offset = 4;
            it.i_pgidx_off = it.leaf().sz_leaf + 1;
            it.load_term(ix, 0);
            it.load_npos(ix);
            it.alloc_tombstone(&mut ix.p.rc);
        }
        it
    }

    /// `fts5SegIterReverseInitPage`
    pub(super) fn reverse_init_page(&mut self, ix: &mut Ix<'_>) {
        let e_detail = ix.cfg.e_detail;
        let leaf = self.leaf.as_ref().expect("a leaf");
        let n = leaf.sz_leaf.min(self.i_endof_doclist);
        let mut i = self.i_leaf_offset;
        let a = &leaf.p;
        let mut k = 0usize;
        loop {
            if i >= n {
                break;
            }
            if e_detail == DETAIL_NONE {
                if i < n && a[i] == 0 {
                    i += 1;
                    if i < n && a[i] == 0 {
                        i += 1;
                    }
                }
            } else {
                let (nb, n_pos, _) = get_poslist_size(a, i);
                i += nb + n_pos.max(0) as usize;
            }
            if i >= n {
                break;
            }
            let (d, kk) = gv(a, i);
            i += kk;
            self.i_rowid = self.i_rowid.wrapping_add(d as i64);
            if k >= self.rowid_offsets.len() {
                self.rowid_offsets.resize(k + 8, 0);
            }
            self.rowid_offsets[k] = self.i_leaf_offset;
            k += 1;
            self.i_leaf_offset = i;
        }
        self.i_rowid_offset = k;
        self.load_npos(ix);
    }

    /// `fts5SegIterReverseNewPage`
    fn reverse_new_page(&mut self, ix: &mut Ix<'_>) {
        let segid = self.segid();
        self.leaf = None;
        while ix.ok() && self.i_leaf_pgno > self.i_term_leaf_pgno {
            self.i_leaf_pgno -= 1;
            if let Some(new) = ix.leaf_read(segment_rowid(segid, self.i_leaf_pgno)) {
                if self.i_leaf_pgno == self.i_term_leaf_pgno {
                    if self.i_term_leaf_offset < new.sz_leaf {
                        self.i_leaf_offset = self.i_term_leaf_offset;
                        self.leaf = Some(new);
                    }
                } else {
                    let off = new.first_rowid_off();
                    if off != 0 {
                        if off >= new.sz_leaf {
                            self.corrupt(ix);
                        } else {
                            self.i_leaf_offset = off;
                            self.leaf = Some(new);
                        }
                    }
                }
                if let Some(l) = &self.leaf {
                    let (v, k) = gv(&l.p, self.i_leaf_offset);
                    self.i_rowid = v as i64;
                    self.i_leaf_offset += k;
                    break;
                }
            }
        }
        if let Some(l) = &self.leaf {
            self.i_endof_doclist = l.nn + 1;
            self.reverse_init_page(ix);
        }
    }

    /// `fts5SegIterNext_Reverse`
    fn next_reverse(&mut self, ix: &mut Ix<'_>) {
        if self.i_rowid_offset > 0 {
            self.i_rowid_offset -= 1;
            self.i_leaf_offset = self.rowid_offsets[self.i_rowid_offset];
            self.load_npos(ix);
            let mut off = self.i_leaf_offset;
            if ix.cfg.e_detail != DETAIL_NONE {
                off += self.n_pos.max(0) as usize;
            }
            let (d, _) = gv(&self.leaf().p, off);
            self.i_rowid = self.i_rowid.wrapping_sub(d as i64);
        } else {
            self.reverse_new_page(ix);
        }
    }

    /// The next entry of the hash, as a leaf (the hash iterator's
    /// `xNext`): false at the end.
    fn hash_next_entry(&mut self, ix: &mut Ix<'_>, end_plus_one: bool) -> bool {
        let Some(h) = ix.p.hash.as_mut() else {
            return false;
        };
        h.scan_next();
        match h.scan_entry() {
            Some((term, list)) => {
                let n = list.len();
                let mut d = Fts5Data::from_bytes(&list);
                d.sz_leaf = n;
                self.i_endof_doclist = if end_plus_one { n + 1 } else { n };
                self.term = term;
                let (v, k) = gv(&d.p, 0);
                self.i_rowid = v as i64;
                self.i_leaf_offset = k;
                self.leaf = Some(d);
                true
            }
            None => false,
        }
    }

    /// `fts5SegIterNext_None`
    fn next_none(&mut self, ix: &mut Ix<'_>, new_term: &mut bool) {
        let mut off = self.i_leaf_offset;
        while self.seg.is_some() && off >= self.leaf().sz_leaf {
            self.next_page(ix);
            if !ix.ok() || self.leaf.is_none() {
                return;
            }
            self.i_rowid = 0;
            off = 4;
        }
        if off < self.i_endof_doclist {
            let (d, k) = gv(&self.leaf().p, off);
            self.i_leaf_offset = off + k;
            self.i_rowid = self.i_rowid.wrapping_add(d as i64);
        } else if self.flags & SEGITER_ONETERM == 0 {
            if self.seg.is_some() {
                let mut n_keep = 0;
                if off != self.leaf().first_term_off() {
                    let (v, k) = gv32(&self.leaf().p, off);
                    n_keep = v as usize;
                    off += k;
                }
                self.i_leaf_offset = off;
                self.load_term(ix, n_keep);
            } else if !self.hash_next_entry(ix, false) {
                self.leaf = None;
                return;
            }
            *new_term = true;
        } else {
            self.leaf = None;
            return;
        }
        self.load_npos(ix);
    }

    /// `fts5SegIterNext`
    fn next_normal(&mut self, ix: &mut Ix<'_>, new_term: &mut bool) {
        let mut b_new_term = false;
        let mut n_keep = 0usize;
        let (n, first_term_off) = {
            let l = self.leaf();
            (l.sz_leaf, l.first_term_off())
        };
        let mut off = self.i_leaf_offset + self.n_pos.max(0) as usize;
        if off < n {
            if off >= self.i_endof_doclist {
                b_new_term = true;
                if off != first_term_off {
                    let (v, k) = gv32(&self.leaf().p, off);
                    n_keep = v as usize;
                    off += k;
                }
            } else {
                let (d, k) = gv(&self.leaf().p, off);
                off += k;
                self.i_rowid = self.i_rowid.wrapping_add(d as i64);
            }
            self.i_leaf_offset = off;
        } else if self.seg.is_none() {
            let ok = self.flags & SEGITER_ONETERM == 0 && self.hash_next_entry(ix, true);
            if !ok {
                self.leaf = None;
            } else {
                *new_term = true;
            }
        } else {
            off = 0;
            while off == 0 {
                self.next_page(ix);
                let Some(leaf) = self.leaf.as_ref() else {
                    break;
                };
                let fro = leaf.first_rowid_off();
                if fro != 0 && fro < leaf.sz_leaf {
                    let (v, k) = gv(&leaf.p, fro);
                    self.i_rowid = v as i64;
                    off = fro + k;
                    self.i_leaf_offset = off;
                    if leaf.nn > leaf.sz_leaf {
                        let (v, k) = gv32(&leaf.p, leaf.sz_leaf);
                        self.i_endof_doclist = v as usize;
                        self.i_pgidx_off = leaf.sz_leaf + k;
                    }
                } else if leaf.nn > leaf.sz_leaf {
                    let (v, k) = gv32(&leaf.p, leaf.sz_leaf);
                    off = v as usize;
                    self.i_pgidx_off = leaf.sz_leaf + k;
                    self.i_leaf_offset = off;
                    self.i_endof_doclist = off;
                    b_new_term = true;
                } else {
                    off = fro;
                }
                if off > leaf.sz_leaf {
                    self.corrupt(ix);
                    return;
                }
            }
        }
        if self.leaf.is_some() {
            if b_new_term {
                if self.flags & SEGITER_ONETERM != 0 {
                    self.leaf = None;
                } else {
                    self.load_term(ix, n_keep);
                    self.load_npos(ix);
                    *new_term = true;
                }
            } else {
                let mut o = self.i_leaf_offset;
                let sz = fgv32(&self.leaf().p, &mut o);
                self.i_leaf_offset = o;
                self.b_del = sz & 1 != 0;
                self.n_pos = sz >> 1;
            }
        }
    }

    /// `pIter->xNext(p, pIter, pbNewTerm)`
    pub(super) fn x_next(&mut self, ix: &mut Ix<'_>, new_term: &mut bool) {
        match self.x_next {
            NextKind::Normal => self.next_normal(ix, new_term),
            NextKind::Reverse => self.next_reverse(ix),
            NextKind::None => self.next_none(ix, new_term),
        }
    }

    /// `fts5SegIterReverse`
    fn reverse(&mut self, ix: &mut Ix<'_>) {
        let mut last: Option<Fts5Data> = None;
        let mut pgno_last = 0;
        let seg = self.seg.expect("a segment");
        if let (Some(d), true) = (&self.dlidx, ix.cfg.i_version == CURRENT_VERSION) {
            pgno_last = d.pgno();
            last = ix.leaf_read(segment_rowid(seg.i_segid, pgno_last));
        } else {
            let leaf = self.leaf.as_ref().expect("a leaf");
            let mut poslist = if self.i_term_leaf_pgno == self.i_leaf_pgno {
                self.i_term_leaf_offset
            } else {
                4
            };
            // fts5IndexSkipVarint
            let end = poslist + 9;
            loop {
                let b = at(&leaf.p, poslist);
                poslist += 1;
                if !(b & 0x80 != 0 && poslist < end) {
                    break;
                }
            }
            self.i_leaf_offset = poslist;
            if self.i_endof_doclist >= leaf.sz_leaf {
                let mut pgno = self.i_leaf_pgno + 1;
                while ix.ok() && pgno <= seg.pgno_last {
                    if let Some(new) = ix.leaf_read(segment_rowid(seg.i_segid, pgno)) {
                        let fro = new.first_rowid_off();
                        let termless = new.is_termless();
                        if fro != 0 {
                            last = Some(new);
                            pgno_last = pgno;
                        }
                        if !termless {
                            break;
                        }
                    }
                    pgno += 1;
                }
            }
        }
        if let Some(l) = last {
            self.i_leaf_pgno = pgno_last;
            if ix.ok() {
                let off = l.first_rowid_off();
                if off > l.sz_leaf {
                    self.leaf = Some(l);
                    self.corrupt(ix);
                    return;
                }
                let (v, k) = gv(&l.p, off);
                self.i_rowid = v as i64;
                self.i_leaf_offset = off + k;
                self.i_endof_doclist = if l.is_termless() {
                    l.nn + 1
                } else {
                    l.first_term_off()
                };
            }
            self.leaf = Some(l);
        }
        self.reverse_init_page(ix);
    }

    /// `fts5SegIterLoadDlidx`
    fn load_dlidx(&mut self, ix: &mut Ix<'_>) {
        let b_rev = self.flags & SEGITER_REVERSE != 0;
        let leaf = self.leaf();
        if self.i_term_leaf_pgno == self.i_leaf_pgno && self.i_endof_doclist < leaf.sz_leaf {
            return;
        }
        self.dlidx = DlidxIter::init(ix, b_rev, self.segid(), self.i_term_leaf_pgno);
    }

    /// `fts5LeafSeek`
    fn leaf_seek(&mut self, ix: &mut Ix<'_>, b_ge: bool, term: &[u8]) {
        let n_term = term.len();
        let mut a = self.leaf().p.clone();
        let mut n = self.leaf().nn;
        let mut n_match = 0usize;
        let mut n_keep = 0usize;
        let mut n_new: usize;
        let mut b_end_of_page = false;
        let mut i_pgidx = self.leaf().sz_leaf;
        let (t, k) = gv32(&a, i_pgidx);
        let mut i_term_off = t as usize;
        i_pgidx += k;
        let mut off = i_term_off;
        if off > n {
            self.corrupt(ix);
            return;
        }
        enum Out {
            Success,
            Failed,
        }
        let out = loop {
            n_new = fgv32(&a, &mut off) as usize;
            if n_keep < n_match {
                break Out::Failed;
            }
            if off + n_new > n {
                self.corrupt(ix);
                return;
            }
            if n_keep == n_match {
                let n_cmp = n_new.min(n_term - n_match);
                let mut i = 0;
                while i < n_cmp {
                    if a[off + i] != term[n_match + i] {
                        break;
                    }
                    i += 1;
                }
                n_match += i;
                if n_term == n_match {
                    if i == n_new {
                        break Out::Success;
                    } else {
                        break Out::Failed;
                    }
                } else if i < n_new && a[off + i] > term[n_match] {
                    break Out::Failed;
                }
            }
            if i_pgidx >= n {
                b_end_of_page = true;
                break Out::Failed;
            }
            let (v, k) = gv32(&a, i_pgidx);
            i_pgidx += k;
            n_keep = v as usize;
            i_term_off += n_keep;
            off = i_term_off;
            if off >= n {
                self.corrupt(ix);
                return;
            }
            n_keep = fgv32(&a, &mut off) as usize;
        };
        if let Out::Failed = out {
            if !b_ge {
                self.leaf = None;
                return;
            } else if b_end_of_page {
                loop {
                    self.next_page(ix);
                    let Some(l) = self.leaf.as_ref() else {
                        return;
                    };
                    if !l.is_termless() {
                        a = l.p.clone();
                        i_pgidx = l.sz_leaf;
                        let (v, k) = gv32(&a, i_pgidx);
                        i_pgidx += k;
                        off = v as usize;
                        if off < 4 || off >= l.sz_leaf {
                            self.corrupt(ix);
                            return;
                        }
                        n_keep = 0;
                        i_term_off = off;
                        n = l.nn;
                        let (v, k) = gv32(&a, off);
                        n_new = v as usize;
                        off += k;
                        break;
                    }
                }
            }
        }
        // search_success:
        if off + n_new > n || n_new < 1 {
            self.corrupt(ix);
            return;
        }
        self.i_leaf_offset = off + n_new;
        self.i_term_leaf_offset = self.i_leaf_offset;
        self.i_term_leaf_pgno = self.i_leaf_pgno;
        self.term.clear();
        self.term.extend_from_slice(&term[..n_keep.min(term.len())]);
        self.term.extend_from_slice(&a[off..off + n_new]);
        if i_pgidx >= n {
            self.i_endof_doclist = self.leaf().nn + 1;
        } else {
            let (v, k) = gv32(&a, i_pgidx);
            i_pgidx += k;
            self.i_endof_doclist = i_term_off + v as usize;
        }
        self.i_pgidx_off = i_pgidx;
        self.load_rowid(ix);
        self.load_npos(ix);
    }

    /// `fts5SegIterSeekInit`
    pub(super) fn seek_init(
        ix: &mut Ix<'_>,
        term: &[u8],
        flags: i32,
        seg: Seg,
        pos: Option<(usize, usize)>,
    ) -> SegIter {
        let mut it = SegIter {
            seg: Some(seg),
            seg_pos: pos,
            ..Default::default()
        };
        let mut i_pg = 1;
        let b_ge = flags & query::SCAN != 0;
        let mut b_dlidx = false;
        if ix.p.idx_select.is_none() {
            let sql = ix.sql(b"SELECT pgno FROM '%q'.'%q_idx' WHERE segid=? AND term<=? ORDER BY term DESC LIMIT 1");
            ix.p.idx_select = ix.prepare_stmt(&sql);
        }
        if !ix.ok() {
            return it;
        }
        {
            let db = &mut *ix.db;
            let s = ix.p.idx_select.as_mut().expect("prepared");
            s.bind_int(db, 1, seg.i_segid);
            s.bind_blob(db, 2, term);
            if super::step(s, db) == ErrorCode::ROW {
                let val = i64::from(s.column_int(db, 0));
                i_pg = (val >> 1) as i32;
                b_dlidx = val & 1 != 0;
            }
            ix.p.rc = s.reset(db);
            s.bind_null(db, 2);
        }
        if i_pg < seg.pgno_first {
            i_pg = seg.pgno_first;
            b_dlidx = false;
        }
        it.i_leaf_pgno = i_pg - 1;
        it.next_page(ix);
        if it.leaf.is_some() {
            it.leaf_seek(ix, b_ge, term);
        }
        if ix.ok() && (!b_ge || flags & query::SCANONETERM != 0) {
            it.flags |= SEGITER_ONETERM;
            if it.leaf.is_some() {
                if flags & query::DESC != 0 {
                    it.flags |= SEGITER_REVERSE;
                }
                if b_dlidx {
                    it.load_dlidx(ix);
                }
                if flags & query::DESC != 0 {
                    it.reverse(ix);
                }
            }
        }
        it.set_next(ix);
        if flags & query::SCANONETERM == 0 {
            it.alloc_tombstone(&mut ix.p.rc);
        }
        it
    }

    /// `fts5SegIterNextInit`
    pub(super) fn next_init(ix: &mut Ix<'_>, term: &[u8], seg: Seg) -> SegIter {
        let mut i_pg = -1;
        let mut b_dlidx = false;
        if ix.p.idx_next_select.is_none() {
            let sql = ix.sql(b"SELECT pgno FROM '%q'.'%q_idx' WHERE segid=? AND term>? ORDER BY term ASC LIMIT 1");
            ix.p.idx_next_select = ix.prepare_stmt(&sql);
        }
        let mut it = SegIter::default();
        if let Some(s) = ix.p.idx_next_select.as_mut() {
            let db = &mut *ix.db;
            s.bind_int(db, 1, seg.i_segid);
            s.bind_blob(db, 2, term);
            if super::step(s, db) == ErrorCode::ROW {
                let val = s.column_int64(db, 0);
                i_pg = (val >> 1) as i32;
                b_dlidx = val & 1 != 0;
            }
            ix.p.rc = s.reset(db);
            s.bind_null(db, 2);
            if !ix.ok() {
                return it;
            }
        }
        it.seg = Some(seg);
        it.flags |= SEGITER_ONETERM;
        if i_pg >= 0 {
            it.i_leaf_pgno = i_pg - 1;
            it.next_page(ix);
            it.set_next(ix);
        }
        if let Some(l) = &it.leaf {
            let mut po = l.sz_leaf;
            let (t, k) = gv32(&l.p, po);
            po += k;
            it.i_pgidx_off = po;
            if t as usize > l.sz_leaf {
                ix.p.rc = ErrorCode::CORRUPT_VTAB;
                return it;
            }
            it.i_leaf_offset = t as usize;
            it.load_term(ix, 0);
            it.load_npos(ix);
            if b_dlidx {
                it.load_dlidx(ix);
            }
        }
        it
    }

    /// `fts5SegIterHashInit`
    pub(super) fn hash_init(ix: &mut Ix<'_>, term: Option<&[u8]>, flags: i32) -> SegIter {
        let mut it = SegIter::default();
        let mut leaf: Option<(Vec<u8>, Vec<u8>)> = None;
        let h = ix.p.hash.as_mut().expect("a hash");
        if let (Some(t), false) = (term, flags & query::SCAN != 0) {
            if let Some(list) = h.query(0, t) {
                leaf = Some((t.to_vec(), list));
            }
            it.flags |= SEGITER_ONETERM;
        } else {
            h.scan_init(term);
            leaf = h.scan_entry();
            ix.p.b_delete = false;
        }
        if let Some((z, list)) = leaf {
            it.term = z;
            let n = list.len();
            let mut d = Fts5Data::from_bytes(&list);
            d.sz_leaf = n;
            let (v, k) = gv(&d.p, 0);
            it.i_rowid = v as i64;
            it.i_leaf_offset = k;
            it.i_endof_doclist = n;
            it.leaf = Some(d);
            if flags & query::DESC != 0 {
                it.flags |= SEGITER_REVERSE;
                it.reverse_init_page(ix);
            } else {
                it.load_npos(ix);
            }
        }
        it.set_next(ix);
        it
    }

    /// `fts5SegIterGotoPage`
    fn goto_page(&mut self, ix: &mut Ix<'_>, pgno: i32) {
        let seg = self.seg.expect("a segment");
        if pgno > seg.pgno_last {
            ix.corrupt_idx();
            return;
        }
        self.next_leaf = None;
        self.i_leaf_pgno = pgno - 1;
        while ix.ok() {
            self.next_page(ix);
            let Some(l) = self.leaf.as_ref() else {
                break;
            };
            let off = l.first_rowid_off();
            if off > 0 {
                if off < 4 || off >= l.sz_leaf {
                    ix.corrupt_idx();
                } else {
                    let (v, k) = gv(&l.p, off);
                    self.i_rowid = v as i64;
                    self.i_leaf_offset = off + k;
                    self.load_npos(ix);
                }
                break;
            }
        }
    }

    /// `fts5SegIterNextFrom`
    fn next_from(&mut self, ix: &mut Ix<'_>, i_match: i64) {
        let b_rev = self.flags & SEGITER_REVERSE != 0;
        let mut pgno = self.i_leaf_pgno;
        let mut b_move = true;
        let mut dl = self.dlidx.take().expect("a doclist index");
        if !b_rev {
            while !dl.eof(ix) && i_match > dl.rowid() {
                pgno = dl.pgno();
                dl.next(ix);
            }
            if pgno > self.i_leaf_pgno {
                self.dlidx = Some(dl);
                self.goto_page(ix, pgno);
                b_move = false;
            } else {
                self.dlidx = Some(dl);
            }
        } else {
            while !dl.eof(ix) && i_match < dl.rowid() {
                dl.prev(ix);
            }
            pgno = dl.pgno();
            self.dlidx = Some(dl);
            if pgno < self.i_leaf_pgno {
                self.i_leaf_pgno = pgno + 1;
                self.reverse_new_page(ix);
                b_move = false;
            }
        }
        loop {
            if b_move && ix.ok() {
                let mut dummy = false;
                self.x_next(ix, &mut dummy);
            }
            if self.leaf.is_none() {
                break;
            }
            if !b_rev && self.i_rowid >= i_match {
                break;
            }
            if b_rev && self.i_rowid <= i_match {
                break;
            }
            b_move = true;
            if !ix.ok() {
                break;
            }
        }
    }
}

/// `fts5ChunkIterate`: pass the position list of the current entry of
/// `seg`, chunk by chunk (it may span pages), to `x`.
pub(super) fn chunk_iterate(
    ix: &mut Ix<'_>,
    seg: &mut SegIter,
    x: &mut dyn FnMut(&mut Ix<'_>, &[u8]),
) {
    // (Signed, as in C: an offset past the end of the page makes the first
    // chunk negative, which leaves more to read.)
    let mut n_rem = seg.n_pos as isize;
    let mut pgno = seg.i_leaf_pgno;
    let pgno_save = if seg.flags & SEGITER_REVERSE == 0 {
        pgno + 1
    } else {
        0
    };
    {
        let leaf = seg.leaf.as_ref().expect("a leaf");
        let n_chunk = n_rem.min(leaf.sz_leaf as isize - seg.i_leaf_offset as isize);
        let start = seg.i_leaf_offset.min(leaf.p.len());
        let end = (start + n_chunk.max(0) as usize).min(leaf.p.len());
        x(ix, &leaf.p[start..end]);
        n_rem -= n_chunk;
    }
    while n_rem > 0 {
        let Some(s) = seg.seg else {
            ix.corrupt_idx();
            return;
        };
        pgno += 1;
        let Some(data) = ix.leaf_read(segment_rowid(s.i_segid, pgno)) else {
            break;
        };
        let n_chunk = n_rem.min(data.sz_leaf as isize - 4);
        x(ix, &data.p[4..4 + n_chunk.max(0) as usize]);
        n_rem -= n_chunk;
        if pgno == pgno_save {
            seg.next_leaf = Some(data);
        }
    }
}

/// `fts5IndexColsetTest`
fn colset_test(c: &[i32], col: i32) -> bool {
    c.contains(&col)
}

/// `fts5SegiterPoslist`: the position list of the current entry,
/// filtered by `colset`, appended to `buf`.
pub(super) fn segiter_poslist(
    ix: &mut Ix<'_>,
    seg: &mut SegIter,
    colset: Option<&Colset>,
    buf: &mut Vec<u8>,
) {
    match colset {
        None => chunk_iterate(ix, seg, &mut |_, c| buf.extend_from_slice(c)),
        Some(cs) if ix.cfg.e_detail == DETAIL_FULL => {
            // fts5PoslistFilterCallback
            let mut e_state = i32::from(colset_test(cs, 0));
            chunk_iterate(ix, seg, &mut |_, chunk| {
                let n = chunk.len();
                if n == 0 {
                    return;
                }
                let mut i = 0usize;
                let mut i_start = 0usize;
                if e_state == 2 {
                    let col = fgv32(chunk, &mut i);
                    if colset_test(cs, col) {
                        e_state = 1;
                        buf.push(1);
                    } else {
                        e_state = 0;
                    }
                }
                loop {
                    while i < n && chunk[i] != 0x01 {
                        // fts5IndexSkipVarint
                        let end = i + 9;
                        loop {
                            let b = at(chunk, i);
                            i += 1;
                            if !(b & 0x80 != 0 && i < end) {
                                break;
                            }
                        }
                    }
                    if e_state != 0 {
                        buf.extend_from_slice(&chunk[i_start..i.min(n)]);
                    }
                    if i < n {
                        i_start = i;
                        i += 1;
                        if i >= n {
                            e_state = 2;
                        } else {
                            let col = fgv32(chunk, &mut i);
                            e_state = i32::from(colset_test(cs, col));
                            if e_state != 0 {
                                buf.extend_from_slice(&chunk[i_start..i.min(n)]);
                                i_start = i;
                            }
                        }
                    }
                    if i >= n {
                        break;
                    }
                }
            });
        }
        Some(cs) => {
            // fts5PoslistOffsetsCallback
            let mut i_read = 0i32;
            let mut i_write = 0i32;
            chunk_iterate(ix, seg, &mut |_, chunk| {
                let mut i = 0;
                while i < chunk.len() {
                    let (v, k) = gv32(chunk, i);
                    i += k;
                    let v = v + i_read - 2;
                    i_read = v;
                    if colset_test(cs, v) {
                        super::super::append_varint(buf, i64::from(v + 2 - i_write));
                        i_write = v;
                    }
                }
            });
        }
    }
}

/// `Fts5CResult`
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct CResult {
    pub(super) i_first: u16,
    pub(super) b_term_eq: bool,
}

/// Which `xSetOutputs` a multi-iterator uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum Outputs {
    #[default]
    Noop,
    None,
    Nocolset,
    ZeroColset,
    Full,
    Col100,
    Col,
}

/// `Fts5Iter`: an iterator over several segments (and the hash), in term
/// then rowid order.
#[derive(Debug, Default)]
pub(crate) struct Fts5Iter {
    pub(crate) base: Fts5IndexIter,
    pub(super) token_data: Option<Box<super::write::TokenDataIter>>,
    pub(super) poslist: Vec<u8>,
    pub(super) colset: Option<Colset>,
    pub(super) set_outputs: Outputs,
    pub(super) b_rev: bool,
    pub(super) b_skip_empty: bool,
    pub(super) i_switch_rowid: i64,
    pub(super) first: Vec<CResult>,
    pub(super) seg: Vec<SegIter>,
}

/// `TOMBSTONE_KEYSIZE`
fn tombstone_keysize(pg: &Fts5Data) -> usize {
    if pg.p[0] == 4 {
        4
    } else {
        8
    }
}

/// `TOMBSTONE_NSLOT`
pub(super) fn tombstone_nslot(pg: &Fts5Data) -> usize {
    if pg.nn > 16 {
        (pg.nn - 8) / tombstone_keysize(pg)
    } else {
        1
    }
}

/// `fts5IndexTombstoneQuery`
pub(super) fn tombstone_query(pg: &Fts5Data, n_hash_table: usize, rowid: u64) -> bool {
    let sz_key = tombstone_keysize(pg);
    let n_slot = tombstone_nslot(pg);
    let mut i_slot = ((rowid / n_hash_table as u64) % n_slot as u64) as usize;
    let mut n_collide = n_slot as i64;
    if rowid == 0 {
        return pg.p[1] != 0;
    }
    let slot = |k: usize| -> u64 {
        let o = 8 + k * sz_key;
        if sz_key == 4 {
            u64::from(super::get_u32(tail(&pg.p, o)))
        } else {
            super::get_u64(tail(&pg.p, o))
        }
    };
    loop {
        let v = slot(i_slot);
        if v == 0 {
            break;
        }
        if v == rowid {
            return true;
        }
        if n_collide == 0 {
            break;
        }
        n_collide -= 1;
        i_slot = (i_slot + 1) % n_slot;
    }
    false
}

impl Fts5Iter {
    pub(super) fn n_seg(&self) -> usize {
        self.seg.len()
    }

    /// The iterator of `aFirst[1]`.
    pub(super) fn first_idx(&self) -> usize {
        usize::from(self.first[1].i_first)
    }

    /// `fts5MultiIterAlloc`
    pub(super) fn alloc(n_seg: usize) -> Fts5Iter {
        let mut n_slot = 2;
        while n_slot < n_seg {
            n_slot *= 2;
        }
        let mut it = Fts5Iter::default();
        it.seg.resize_with(n_slot, SegIter::default);
        it.first = vec![CResult::default(); n_slot];
        it
    }

    /// `fts5MultiIterIsEmpty`
    fn is_empty(&self, ix: &Ix<'_>) -> bool {
        let s = &self.seg[self.first_idx()];
        ix.ok() && s.leaf.is_some() && s.n_pos == 0
    }

    /// `fts5MultiIterDoCompare`: the iterator to advance to settle a tie,
    /// or 0.
    fn do_compare(&mut self, i_out: usize) -> usize {
        let n_seg = self.n_seg();
        let (i1, i2) = if i_out >= n_seg / 2 {
            let i1 = (i_out - n_seg / 2) * 2;
            (i1, i1 + 1)
        } else {
            (
                usize::from(self.first[i_out * 2].i_first),
                usize::from(self.first[i_out * 2 + 1].i_first),
            )
        };
        let p1 = &self.seg[i1];
        let p2 = &self.seg[i2];
        let mut res_eq = false;
        let i_res = if p1.leaf.is_none() {
            i2
        } else if p2.leaf.is_none() {
            i1
        } else {
            let mut res = match p1.term.cmp(&p2.term) {
                std::cmp::Ordering::Less => -1,
                std::cmp::Ordering::Greater => 1,
                std::cmp::Ordering::Equal => 0,
            };
            if res == 0 {
                res_eq = true;
                if p1.i_rowid == p2.i_rowid {
                    self.first[i_out].b_term_eq = true;
                    return i2;
                }
                res = if (p1.i_rowid > p2.i_rowid) == self.b_rev {
                    -1
                } else {
                    1
                };
            }
            if res < 0 {
                i1
            } else {
                i2
            }
        };
        self.first[i_out].b_term_eq = res_eq;
        self.first[i_out].i_first = i_res as u16;
        0
    }

    /// `fts5MultiIterAdvanced`
    fn advanced(&mut self, ix: &mut Ix<'_>, i_changed: usize, i_minset: usize) {
        let mut i = (self.n_seg() + i_changed) / 2;
        while i >= i_minset && ix.ok() {
            let eq = self.do_compare(i);
            if eq != 0 {
                let mut d = false;
                self.seg[eq].x_next(ix, &mut d);
                i = self.n_seg() + eq;
            }
            i /= 2;
            if i == 0 {
                break;
            }
        }
    }

    /// `fts5MultiIterAdvanceRowid`: true if the first iterator now has the
    /// same rowid as another (so a full comparison is needed).
    fn advance_rowid(&mut self, i_changed: usize) -> bool {
        let mut new = i_changed;
        let new_rowid = self.seg[new].i_rowid;
        if new_rowid == self.i_switch_rowid || (new_rowid < self.i_switch_rowid) == self.b_rev {
            let mut other = i_changed ^ 1;
            self.i_switch_rowid = if self.b_rev { i64::MIN } else { i64::MAX };
            let mut i = (self.n_seg() + i_changed) / 2;
            loop {
                if self.first[i].b_term_eq {
                    let (nr, orr) = (self.seg[new].i_rowid, self.seg[other].i_rowid);
                    if nr == orr {
                        return true;
                    } else if (orr > nr) == self.b_rev {
                        self.i_switch_rowid = orr;
                        new = other;
                    } else if (orr > self.i_switch_rowid) == self.b_rev {
                        self.i_switch_rowid = orr;
                    }
                }
                self.first[i].i_first = new as u16;
                if i == 1 {
                    break;
                }
                other = usize::from(self.first[i ^ 1].i_first);
                i /= 2;
            }
        }
        false
    }

    /// `fts5MultiIterSetEof`
    fn set_eof(&mut self) {
        let s = &self.seg[self.first_idx()];
        self.base.b_eof = s.leaf.is_none();
        self.i_switch_rowid = s.i_rowid;
    }

    /// `fts5MultiIterIsDeleted`
    fn is_deleted(&mut self, ix: &mut Ix<'_>) -> bool {
        let f = self.first_idx();
        let s = &self.seg[f];
        if s.leaf.is_none() {
            return false;
        }
        let Some(arr) = s.tomb.clone() else {
            return false;
        };
        let segid = s.seg.map_or(0, |x| x.i_segid);
        let rowid = s.i_rowid as u64;
        let mut a = arr
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let n = a.pages.len();
        let pg = (rowid % n as u64) as usize;
        if a.pages[pg].is_none() {
            a.pages[pg] = ix.data_read(tombstone_rowid(segid, pg as i32));
            if a.pages[pg].is_none() {
                return false;
            }
        }
        tombstone_query(a.pages[pg].as_ref().expect("read"), n, rowid)
    }

    /// `fts5MultiIterNext`
    pub(crate) fn next(&mut self, ix: &mut Ix<'_>, b_from: bool, i_from: i64) {
        let mut use_from = b_from;
        while ix.ok() {
            let f = self.first_idx();
            let mut new_term = false;
            if use_from && self.seg[f].dlidx.is_some() {
                self.seg[f].next_from(ix, i_from);
            } else {
                self.seg[f].x_next(ix, &mut new_term);
            }
            if self.seg[f].leaf.is_none() || new_term || self.advance_rowid(f) {
                self.advanced(ix, f, 1);
                self.set_eof();
                if self.seg[self.first_idx()].leaf.is_none() {
                    return;
                }
            }
            if (!self.b_skip_empty || self.seg[self.first_idx()].n_pos != 0) && !self.is_deleted(ix)
            {
                self.set_outputs(ix);
                return;
            }
            use_from = false;
        }
    }

    /// `fts5MultiIterNext2`
    pub(super) fn next2(&mut self, ix: &mut Ix<'_>, new_term_out: &mut bool) {
        if !ix.ok() {
            return;
        }
        *new_term_out = false;
        loop {
            let f = self.first_idx();
            let mut new_term = false;
            self.seg[f].x_next(ix, &mut new_term);
            if self.seg[f].leaf.is_none() || new_term || self.advance_rowid(f) {
                self.advanced(ix, f, 1);
                self.set_eof();
                *new_term_out = true;
            }
            if !((self.is_empty(ix) || self.is_deleted(ix)) && ix.ok()) {
                break;
            }
        }
    }

    /// `pIter->xSetOutputs(pIter, pSeg)` for the first iterator.
    pub(super) fn set_outputs(&mut self, ix: &mut Ix<'_>) {
        let f = self.first_idx();
        match self.set_outputs {
            Outputs::Noop => {}
            Outputs::None => {
                let s = &self.seg[f];
                self.base.i_rowid = s.i_rowid;
                self.base.n_data = s.n_pos.max(0) as usize;
                self.base.data.clear();
            }
            Outputs::Nocolset => {
                let s = &mut self.seg[f];
                self.base.i_rowid = s.i_rowid;
                let n_pos = s.n_pos.max(0) as usize;
                self.base.n_data = n_pos;
                let leaf = s.leaf.as_ref().expect("a leaf");
                if s.i_leaf_offset + n_pos <= leaf.sz_leaf {
                    self.base.data.clear();
                    self.base
                        .data
                        .extend_from_slice(&leaf.p[s.i_leaf_offset..s.i_leaf_offset + n_pos]);
                } else {
                    let mut buf = std::mem::take(&mut self.poslist);
                    buf.clear();
                    segiter_poslist(ix, s, None, &mut buf);
                    self.base.data.clear();
                    self.base.data.extend_from_slice(&buf);
                    self.poslist = buf;
                }
            }
            Outputs::ZeroColset => {
                self.base.n_data = 0;
                self.base.b_eof = true;
            }
            Outputs::Col => self.set_outputs_col(ix, f),
            Outputs::Col100 => {
                let s = &self.seg[f];
                let leaf = s.leaf.as_ref().expect("a leaf");
                let n_pos = s.n_pos.max(0) as usize;
                if s.i_leaf_offset + n_pos > leaf.sz_leaf || n_pos > ix.cfg.cols.len() {
                    self.set_outputs_col(ix, f);
                } else {
                    let a = &leaf.p[s.i_leaf_offset..s.i_leaf_offset + n_pos];
                    let cs = self.colset.as_ref().expect("a colset");
                    let mut out = Vec::new();
                    let mut i_prev = 0i32;
                    let mut i_prev_out = 0i32;
                    let mut ci = 0usize;
                    self.base.i_rowid = s.i_rowid;
                    'outer: for &b in a {
                        i_prev += i32::from(b) - 2;
                        while cs[ci] < i_prev {
                            ci += 1;
                            if ci == cs.len() {
                                break 'outer;
                            }
                        }
                        if cs[ci] == i_prev {
                            out.push(((i_prev - i_prev_out) + 2) as u8);
                            i_prev_out = i_prev;
                        }
                    }
                    self.base.n_data = out.len();
                    self.base.data = out;
                }
            }
            Outputs::Full => {
                let s = &mut self.seg[f];
                self.base.i_rowid = s.i_rowid;
                let leaf = s.leaf.as_ref().expect("a leaf");
                let n_pos = s.n_pos.max(0) as usize;
                let cs = self.colset.clone().expect("a colset");
                if s.i_leaf_offset + n_pos <= leaf.sz_leaf {
                    let a = leaf.p[s.i_leaf_offset..s.i_leaf_offset + n_pos].to_vec();
                    self.extract_colset(&cs, &a);
                } else {
                    let mut buf = Vec::new();
                    segiter_poslist(ix, s, Some(&cs), &mut buf);
                    self.base.n_data = buf.len();
                    self.base.data = buf;
                }
            }
        }
    }

    /// `fts5IterSetOutputs_Col`
    fn set_outputs_col(&mut self, ix: &mut Ix<'_>, f: usize) {
        let cs = self.colset.clone();
        let mut buf = Vec::new();
        let s = &mut self.seg[f];
        segiter_poslist(ix, s, cs.as_ref(), &mut buf);
        self.base.i_rowid = s.i_rowid;
        self.base.n_data = buf.len();
        self.base.data = buf;
    }

    /// `fts5IndexExtractColset`
    fn extract_colset(&mut self, cs: &[i32], pos: &[u8]) {
        let p_end = pos.len();
        let mut p = 0usize;
        let mut a_copy = 0usize;
        let mut i = 0usize;
        let mut cur = 0i32;
        let mut out: Vec<u8> = Vec::new();
        loop {
            while cs[i] < cur {
                i += 1;
                if i == cs.len() {
                    self.base.n_data = out.len();
                    self.base.data = out;
                    return;
                }
            }
            while p < p_end && pos[p] != 0x01 {
                loop {
                    let b = pos[p];
                    p += 1;
                    if !(p < p_end && b & 0x80 != 0) {
                        break;
                    }
                }
            }
            if cs[i] == cur {
                if cs.len() == 1 {
                    self.base.data = pos[a_copy..p].to_vec();
                    self.base.n_data = p - a_copy;
                    return;
                }
                out.extend_from_slice(&pos[a_copy..p]);
            }
            if p >= p_end {
                self.base.n_data = out.len();
                self.base.data = out;
                return;
            }
            a_copy = p;
            p += 1;
            let b = at(pos, p);
            p += 1;
            cur = i32::from(b);
            if b & 0x80 != 0 {
                p -= 1;
                let (v, k) = gv32(pos, p);
                cur = v;
                p += k;
            }
        }
    }

    /// `fts5IterSetOutputCb`
    pub(super) fn set_output_cb(&mut self, ix: &Ix<'_>) {
        if !ix.ok() {
            return;
        }
        let cfg = &*ix.cfg;
        self.set_outputs = if cfg.e_detail == DETAIL_NONE {
            Outputs::None
        } else if self.colset.is_none() {
            Outputs::Nocolset
        } else if self.colset.as_ref().is_some_and(Vec::is_empty) {
            Outputs::ZeroColset
        } else if cfg.e_detail == DETAIL_FULL {
            Outputs::Full
        } else {
            debug_assert_eq!(cfg.e_detail, DETAIL_COLUMNS);
            if cfg.cols.len() <= 100 {
                Outputs::Col100
            } else {
                Outputs::Col
            }
        };
    }

    /// `fts5MultiIterFinishSetup`
    pub(super) fn finish_setup(&mut self, ix: &mut Ix<'_>) {
        let mut i = self.n_seg() - 1;
        while i > 0 {
            let eq = self.do_compare(i);
            if eq != 0 {
                if ix.ok() {
                    let mut d = false;
                    self.seg[eq].x_next(ix, &mut d);
                }
                self.advanced(ix, eq, i);
            }
            i -= 1;
        }
        self.set_eof();
        if (self.b_skip_empty && self.is_empty(ix)) || self.is_deleted(ix) {
            self.next(ix, false, 0);
        } else if !self.base.b_eof {
            self.set_outputs(ix);
        }
    }

    /// `fts5MultiIterNew`: an iterator over the whole index (`i_level` <
    /// 0: for `term`, or every term for `None`), or over the first
    /// `n_segment` segments of a level.
    pub(crate) fn new(
        ix: &mut Ix<'_>,
        s: &Structure,
        flags: i32,
        colset: Option<Colset>,
        term: Option<&[u8]>,
        i_level: i32,
        n_segment: usize,
    ) -> Option<Fts5Iter> {
        if !ix.ok() {
            return None;
        }
        let use_hash = ix.p.hash.is_some() && flags & query::SKIPHASH == 0;
        let n_seg = if i_level < 0 {
            s.n_segment as usize + usize::from(use_hash)
        } else {
            s.levels[i_level as usize].segs.len().min(n_segment)
        };
        let mut new = Fts5Iter::alloc(n_seg);
        new.b_rev = flags & query::DESC != 0;
        new.b_skip_empty = flags & query::SKIPEMPTY != 0;
        new.colset = colset;
        if flags & query::NOOUTPUT == 0 {
            new.set_output_cb(ix);
        }
        if ix.ok() {
            let mut k = 0;
            if i_level < 0 {
                if use_hash {
                    new.seg[k] = SegIter::hash_init(ix, term, flags);
                    k += 1;
                }
                for (il, lvl) in s.levels.iter().enumerate() {
                    for is in (0..lvl.segs.len()).rev() {
                        let sg = lvl.segs[is];
                        new.seg[k] = match term {
                            None => SegIter::init(ix, sg, Some((il, is))),
                            Some(t) => SegIter::seek_init(ix, t, flags, sg, Some((il, is))),
                        };
                        k += 1;
                    }
                }
            } else {
                let lvl = &s.levels[i_level as usize];
                for is in (0..n_seg).rev() {
                    new.seg[k] = SegIter::init(ix, lvl.segs[is], Some((i_level as usize, is)));
                    k += 1;
                }
            }
        }
        if ix.ok() {
            new.finish_setup(ix);
            Some(new)
        } else {
            None
        }
    }

    /// `fts5MultiIterNew2`: an iterator over one doclist in memory.
    pub(super) fn new2(ix: &mut Ix<'_>, data: Fts5Data, b_desc: bool) -> Fts5Iter {
        let mut new = Fts5Iter::alloc(2);
        let it = &mut new.seg[1];
        it.flags = SEGITER_ONETERM;
        if data.sz_leaf > 0 {
            let (v, k) = gv(&data.p, 0);
            it.i_rowid = v as i64;
            it.i_leaf_offset = k;
            it.i_endof_doclist = data.nn;
            it.leaf = Some(data);
            new.first[1].i_first = 1;
            if b_desc {
                new.b_rev = true;
                new.seg[1].flags |= SEGITER_REVERSE;
                new.seg[1].reverse_init_page(ix);
            } else {
                new.seg[1].load_npos(ix);
            }
        } else {
            new.base.b_eof = true;
        }
        new.seg[1].set_next(ix);
        new
    }

    /// `fts5MultiIterEof`
    pub(crate) fn eof(&self, ix: &Ix<'_>) -> bool {
        !ix.ok() || self.base.b_eof
    }

    /// `fts5MultiIterRowid`
    pub(crate) fn rowid(&self) -> i64 {
        self.seg[self.first_idx()].i_rowid
    }

    /// `fts5MultiIterNextFrom`
    pub(crate) fn next_from(&mut self, ix: &mut Ix<'_>, i_match: i64) {
        loop {
            self.next(ix, true, i_match);
            if self.eof(ix) {
                break;
            }
            let r = self.rowid();
            if !self.b_rev && r >= i_match {
                break;
            }
            if self.b_rev && r <= i_match {
                break;
            }
        }
    }

    /// `fts5MultiIterTerm`
    pub(crate) fn term(&self) -> &[u8] {
        &self.seg[self.first_idx()].term
    }
}

/// Make sure the padding constant is used the same way as in C.
const _: usize = DATA_ZERO_PADDING;
