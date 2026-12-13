//! The writers of `fts5_index.c` (segments, merges, secure-delete,
//! tombstones), the prefix and tokendata iterators, the integrity check,
//! and the `sqlite3Fts5Index*` interface the rest of FTS5 uses.

use std::sync::Arc;

use super::iter::{
    chunk_iterate, get_poslist_size, segiter_poslist, Colset, Fts5Iter, SegIter, SEGITER_ONETERM,
};
use super::{
    at, dlidx_rowid, fgv32, gv, gv32, put_u16, put_u32, put_u64, query, segment_rowid, step, tail,
    tombstone_rowid, DlidxIter, Fts5Data, Fts5Index, Ix, Seg, Structure, AVERAGES_ROWID,
    DATA_ZERO_PADDING, MAIN_PREFIX, MAX_LEVEL, MIN_DLIDX_SIZE, OPT_WORK_UNIT, STRUCTURE_ROWID,
    WORK_UNIT,
};
use crate::error::ErrorCode;
use crate::ext::fts5::config::{
    Fts5Config, CURRENT_VERSION, CURRENT_VERSION_SECUREDELETE, DETAIL_FULL, DETAIL_NONE,
    MAX_SEGMENT,
};
use crate::ext::fts5::hash::Fts5Hash;
use crate::ext::fts5::{
    append_varint, mprintf, poslist_next64, poslist_safe_append, PoslistReader,
};
use crate::printf::Arg;
use crate::util::varint::push_varint;

/// `Fts5PageWriter`
#[derive(Debug, Default)]
struct PageWriter {
    pgno: i32,
    i_prev_pgidx: usize,
    buf: Vec<u8>,
    pgidx: Vec<u8>,
    term: Vec<u8>,
}

/// `Fts5DlidxWriter`
#[derive(Debug, Default)]
struct DlidxWriter {
    pgno: i32,
    b_prev_valid: bool,
    i_prev: i64,
    buf: Vec<u8>,
}

/// `Fts5SegWriter`
#[derive(Debug, Default)]
struct SegWriter {
    i_segid: i32,
    writer: PageWriter,
    i_prev_rowid: i64,
    b_first_rowid_in_doclist: bool,
    b_first_rowid_in_page: bool,
    b_first_term_in_page: bool,
    n_leaf_written: i32,
    n_empty: i32,
    dlidx: Vec<DlidxWriter>,
    btterm: Vec<u8>,
    i_bt_page: i32,
}

/// `fts5PrefixCompress`
fn prefix_compress(old: &[u8], new: &[u8]) -> usize {
    old.iter().zip(new).take_while(|(a, b)| a == b).count()
}

impl Ix<'_> {
    /// `fts5AllocateSegid`
    fn allocate_segid(&mut self, s: &Structure) -> i32 {
        let mut segid = 0;
        if self.ok() {
            if s.n_segment >= MAX_SEGMENT {
                self.p.rc = ErrorCode::FULL;
            } else {
                let mut used = [0u32; (MAX_SEGMENT as usize).div_ceil(32)];
                for l in &s.levels {
                    for sg in &l.segs {
                        let id = sg.i_segid;
                        if id <= MAX_SEGMENT && id > 0 {
                            used[(id as usize - 1) / 32] |= 1u32 << ((id - 1) % 32);
                        }
                    }
                }
                let mut i = 0;
                while used[i] == 0xFFFF_FFFF {
                    i += 1;
                }
                let mask = used[i];
                while mask & (1u32 << segid) != 0 {
                    segid += 1;
                }
                segid += 1 + (i as i32) * 32;
            }
        }
        segid
    }

    /// `fts5IndexDiscardData`
    fn discard_data(&mut self) {
        if let Some(h) = self.p.hash.as_mut() {
            h.clear();
            self.p.n_pending_data = 0;
            self.p.n_pending_row = 0;
            self.p.flush_rc = ErrorCode::OK;
        }
        self.p.n_contentless_delete = 0;
    }

    /// `fts5WriteDlidxClear`
    fn write_dlidx_clear(&mut self, w: &mut SegWriter, b_flush: bool) {
        for i in 0..w.dlidx.len() {
            if w.dlidx[i].buf.is_empty() {
                break;
            }
            if b_flush {
                let id = dlidx_rowid(w.i_segid, i as i32, w.dlidx[i].pgno);
                let b = std::mem::take(&mut w.dlidx[i].buf);
                self.data_write(id, &b);
            }
            w.dlidx[i].buf.clear();
            w.dlidx[i].b_prev_valid = false;
        }
    }

    /// `fts5WriteDlidxGrow`
    fn write_dlidx_grow(&mut self, w: &mut SegWriter, n_lvl: usize) {
        if self.ok() && n_lvl >= w.dlidx.len() {
            w.dlidx.resize_with(n_lvl, DlidxWriter::default);
        }
    }

    /// `fts5WriteFlushDlidx`
    fn write_flush_dlidx(&mut self, w: &mut SegWriter) -> bool {
        let flag = !w.dlidx[0].buf.is_empty() && w.n_empty >= MIN_DLIDX_SIZE;
        self.write_dlidx_clear(w, flag);
        w.n_empty = 0;
        flag
    }

    /// `fts5WriteFlushBtree`
    fn write_flush_btree(&mut self, w: &mut SegWriter) {
        if w.i_bt_page == 0 {
            return;
        }
        let flag = self.write_flush_dlidx(w);
        if self.ok() {
            let db = &mut *self.db;
            let s = self.p.idx_writer.as_mut().expect("prepared");
            s.bind_blob(db, 2, &w.btterm);
            s.bind_int64(db, 3, i64::from(flag) + (i64::from(w.i_bt_page) << 1));
            step(s, db);
            self.p.rc = s.reset(db);
            s.bind_null(db, 2);
        }
        w.i_bt_page = 0;
    }

    /// `fts5WriteBtreeTerm`
    fn write_btree_term(&mut self, w: &mut SegWriter, term: &[u8]) {
        self.write_flush_btree(w);
        if self.ok() {
            w.btterm = term.to_vec();
            w.i_bt_page = w.writer.pgno;
        }
    }

    /// `fts5WriteBtreeNoTerm`
    fn write_btree_no_term(w: &mut SegWriter) {
        if w.b_first_rowid_in_page && !w.dlidx[0].buf.is_empty() {
            append_varint(&mut w.dlidx[0].buf, 0);
        }
        w.n_empty += 1;
    }

    /// `fts5WriteDlidxAppend`
    fn write_dlidx_append(&mut self, w: &mut SegWriter, rowid: i64) {
        let mut i = 0;
        let mut done = false;
        while self.ok() && !done {
            if w.dlidx[i].buf.len() >= self.cfg.pgsz as usize {
                w.dlidx[i].buf[0] = 0x01;
                let id = dlidx_rowid(w.i_segid, i as i32, w.dlidx[i].pgno);
                let b = w.dlidx[i].buf.clone();
                self.data_write(id, &b);
                self.write_dlidx_grow(w, i + 2);
                if self.ok() && w.dlidx[i + 1].buf.is_empty() {
                    // fts5DlidxExtractFirstRowid
                    let b = &w.dlidx[i].buf;
                    let (_, k) = gv(b, 1);
                    let (first, _) = gv(b, 1 + k);
                    let first = first as i64;
                    let pg = w.dlidx[i].pgno;
                    let nx = &mut w.dlidx[i + 1];
                    nx.pgno = pg;
                    append_varint(&mut nx.buf, 0);
                    append_varint(&mut nx.buf, i64::from(pg));
                    append_varint(&mut nx.buf, first);
                    nx.b_prev_valid = true;
                    nx.i_prev = first;
                }
                w.dlidx[i].buf.clear();
                w.dlidx[i].b_prev_valid = false;
                w.dlidx[i].pgno += 1;
            } else {
                done = true;
            }
            let val = if w.dlidx[i].b_prev_valid {
                (rowid as u64).wrapping_sub(w.dlidx[i].i_prev as u64) as i64
            } else {
                let pg = if i == 0 {
                    w.writer.pgno
                } else {
                    w.dlidx[i - 1].pgno
                };
                let d = &mut w.dlidx[i];
                append_varint(&mut d.buf, i64::from(!done));
                append_varint(&mut d.buf, i64::from(pg));
                rowid
            };
            let d = &mut w.dlidx[i];
            append_varint(&mut d.buf, val);
            d.b_prev_valid = true;
            d.i_prev = rowid;
            i += 1;
        }
    }

    /// `fts5WriteFlushLeaf`
    fn write_flush_leaf(&mut self, w: &mut SegWriter) {
        let n = w.writer.buf.len() as u16;
        put_u16(&mut w.writer.buf[2..], n);
        if w.b_first_term_in_page {
            Self::write_btree_no_term(w);
        } else {
            let pg = std::mem::take(&mut w.writer.pgidx);
            w.writer.buf.extend_from_slice(&pg);
        }
        let id = segment_rowid(w.i_segid, w.writer.pgno);
        let b = std::mem::take(&mut w.writer.buf);
        self.data_write(id, &b);
        w.writer.buf = b;
        w.writer.buf.clear();
        w.writer.pgidx.clear();
        w.writer.buf.extend_from_slice(&[0, 0, 0, 0]);
        w.writer.i_prev_pgidx = 0;
        w.writer.pgno += 1;
        w.n_leaf_written += 1;
        w.b_first_term_in_page = true;
        w.b_first_rowid_in_page = true;
    }

    /// `fts5WriteAppendTerm`
    fn write_append_term(&mut self, w: &mut SegWriter, term: &[u8]) {
        let n_term = term.len();
        if w.writer.buf.len() + w.writer.pgidx.len() + n_term + 2 >= self.cfg.pgsz as usize
            && w.writer.buf.len() > 4
        {
            self.write_flush_leaf(w);
            if !self.ok() {
                return;
            }
        }
        let delta = w.writer.buf.len() - w.writer.i_prev_pgidx;
        push_varint(&mut w.writer.pgidx, delta as u64);
        w.writer.i_prev_pgidx = w.writer.buf.len();
        let n_prefix;
        if w.b_first_term_in_page {
            n_prefix = 0;
            if w.writer.pgno != 1 {
                let mut n = n_term;
                if !w.writer.term.is_empty() {
                    n = 1 + prefix_compress(&w.writer.term, term);
                }
                self.write_btree_term(w, &term[..n.min(n_term)]);
                if !self.ok() {
                    return;
                }
            }
        } else {
            n_prefix = prefix_compress(&w.writer.term, term);
            append_varint(&mut w.writer.buf, n_prefix as i64);
        }
        append_varint(&mut w.writer.buf, (n_term - n_prefix) as i64);
        w.writer.buf.extend_from_slice(&term[n_prefix..]);
        w.writer.term = term.to_vec();
        w.b_first_term_in_page = false;
        w.b_first_rowid_in_page = false;
        w.b_first_rowid_in_doclist = true;
        w.dlidx[0].pgno = w.writer.pgno;
    }

    /// `fts5WriteAppendRowid`
    fn write_append_rowid(&mut self, w: &mut SegWriter, rowid: i64) {
        if !self.ok() {
            return;
        }
        if w.writer.buf.len() + w.writer.pgidx.len() >= self.cfg.pgsz as usize {
            self.write_flush_leaf(w);
        }
        if w.b_first_rowid_in_page {
            let n = w.writer.buf.len() as u16;
            put_u16(&mut w.writer.buf, n);
            self.write_dlidx_append(w, rowid);
        }
        if w.b_first_rowid_in_doclist || w.b_first_rowid_in_page {
            append_varint(&mut w.writer.buf, rowid);
        } else {
            push_varint(
                &mut w.writer.buf,
                (rowid as u64).wrapping_sub(w.i_prev_rowid as u64),
            );
        }
        w.i_prev_rowid = rowid;
        w.b_first_rowid_in_doclist = false;
        w.b_first_rowid_in_page = false;
    }

    /// `fts5WriteAppendPoslistData`
    fn write_append_poslist_data(&mut self, w: &mut SegWriter, data: &[u8]) {
        let pgsz = self.cfg.pgsz as usize;
        let mut a = data;
        while self.ok() && w.writer.buf.len() + w.writer.pgidx.len() + a.len() >= pgsz {
            let n_req = pgsz as isize - w.writer.buf.len() as isize - w.writer.pgidx.len() as isize;
            let mut n_copy = 0usize;
            while (n_copy as isize) < n_req {
                n_copy += gv(a, n_copy).1;
            }
            let n_copy = n_copy.min(a.len());
            w.writer.buf.extend_from_slice(&a[..n_copy]);
            a = &a[n_copy..];
            self.write_flush_leaf(w);
        }
        if !a.is_empty() {
            w.writer.buf.extend_from_slice(a);
        }
    }

    /// `fts5WriteFinish`: the last page written.
    fn write_finish(&mut self, w: &mut SegWriter) -> i32 {
        let mut n_leaf = 0;
        if self.ok() {
            if w.writer.buf.len() > 4 {
                self.write_flush_leaf(w);
            }
            n_leaf = w.writer.pgno - 1;
            if w.writer.pgno > 1 {
                self.write_flush_btree(w);
            }
        }
        n_leaf
    }

    /// `fts5WriteInit`
    fn write_init(&mut self, segid: i32) -> SegWriter {
        let mut w = SegWriter {
            i_segid: segid,
            ..Default::default()
        };
        self.write_dlidx_grow(&mut w, 1);
        w.writer.pgno = 1;
        w.b_first_term_in_page = true;
        w.i_bt_page = 1;
        if self.p.idx_writer.is_none() {
            let sql = self.sql(b"INSERT INTO '%q'.'%q_idx'(segid,term,pgno) VALUES(?,?,?)");
            self.p.idx_writer = self.prepare_stmt(&sql);
        }
        if self.ok() {
            w.writer.buf.extend_from_slice(&[0, 0, 0, 0]);
            let db = &mut *self.db;
            let s = self.p.idx_writer.as_mut().expect("prepared");
            s.bind_int(db, 1, segid);
        }
        w
    }

    /// `fts5TrimSegments`
    fn trim_segments(&mut self, it: &Fts5Iter, s: &mut Structure) {
        for sg in &it.seg {
            if !self.ok() {
                break;
            }
            let (Some(seg), Some((il, is))) = (sg.seg, sg.seg_pos) else {
                continue;
            };
            if sg.leaf.is_none() {
                s.levels[il].segs[is].pgno_last = 0;
                s.levels[il].segs[is].pgno_first = 0;
                continue;
            }
            let off = sg.i_term_leaf_offset;
            let id = seg.i_segid;
            let leaf_rowid = segment_rowid(id, sg.i_term_leaf_pgno);
            if let Some(d) = self.leaf_read(leaf_rowid) {
                if off > d.sz_leaf {
                    self.corrupt_rowid(leaf_rowid);
                } else {
                    let mut buf = vec![0u8; 4];
                    append_varint(&mut buf, sg.term.len() as i64);
                    buf.extend_from_slice(&sg.term);
                    buf.extend_from_slice(&d.p[off..d.sz_leaf]);
                    let n = buf.len() as u16;
                    put_u16(&mut buf[2..], n);
                    append_varint(&mut buf, 4);
                    if sg.i_leaf_pgno == sg.i_term_leaf_pgno
                        && sg.i_endof_doclist < d.sz_leaf
                        && sg.i_pgidx_off <= d.nn
                    {
                        let n_diff = d.sz_leaf - sg.i_endof_doclist;
                        let v = buf.len() as i64 - 1 - n_diff as i64 - 4;
                        append_varint(&mut buf, v);
                        buf.extend_from_slice(&d.p[sg.i_pgidx_off..d.nn]);
                    }
                    s.levels[il].segs[is].pgno_first = sg.i_term_leaf_pgno;
                    self.data_delete(segment_rowid(id, 1), leaf_rowid);
                    self.data_write(leaf_rowid, &buf);
                }
            }
        }
    }

    /// `fts5IndexMergeLevel`
    fn merge_level(&mut self, s: &mut Structure, i_lvl: usize, n_rem_io: Option<&mut i32>) {
        let n_rem = n_rem_io.as_ref().map_or(0, |r| **r);
        let has_rem = n_rem_io.is_some();
        let e_detail = self.cfg.e_detail;
        let mut term: Vec<u8> = Vec::new();
        let mut term_written = false;
        let n_input;
        let (out_lvl, out_seg);
        let mut w;
        if s.levels[i_lvl].n_merge != 0 {
            out_lvl = i_lvl + 1;
            n_input = s.levels[i_lvl].n_merge as usize;
            out_seg = s.levels[out_lvl].segs.len() - 1;
            let sg = s.levels[out_lvl].segs[out_seg];
            w = self.write_init(sg.i_segid);
            w.writer.pgno = sg.pgno_last + 1;
            w.i_bt_page = 0;
        } else {
            let segid = self.allocate_segid(s);
            if i_lvl == s.levels.len() - 1 {
                s.add_level();
            }
            s.extend_level(i_lvl + 1, 0, false);
            if !self.ok() {
                return;
            }
            out_lvl = i_lvl + 1;
            w = self.write_init(segid);
            out_seg = s.levels[out_lvl].segs.len();
            s.levels[out_lvl].segs.push(Seg {
                pgno_first: 1,
                i_segid: segid,
                ..Default::default()
            });
            s.n_segment += 1;
            n_input = s.levels[i_lvl].segs.len();
            if s.n_origin_cntr > 0 {
                let lv = &s.levels[i_lvl];
                let (o1, o2) = (lv.segs[0].i_origin1, lv.segs[lv.segs.len() - 1].i_origin2);
                let os = &mut s.levels[out_lvl].segs[out_seg];
                os.i_origin1 = o1;
                os.i_origin2 = o2;
            }
        }
        let b_oldest = s.levels[out_lvl].segs.len() == 1 && s.levels.len() == i_lvl + 2;

        let mut it = Fts5Iter::new(self, s, query::NOOUTPUT, None, None, i_lvl as i32, n_input);
        if let Some(it) = it.as_mut() {
            while !it.eof(self) {
                let f = it.first_idx();
                let t = it.seg[f].term.clone();
                if t != term {
                    if has_rem && w.n_leaf_written > n_rem {
                        break;
                    }
                    term = t;
                    term_written = false;
                }
                let (n_pos, b_del) = (it.seg[f].n_pos, it.seg[f].b_del);
                if n_pos == 0 && (b_oldest || !b_del) {
                    it.next(self, false, 0);
                    continue;
                }
                if self.ok() && !term_written {
                    self.write_append_term(&mut w, &term);
                    term_written = true;
                }
                let r = it.rowid();
                self.write_append_rowid(&mut w, r);
                if e_detail == DETAIL_NONE {
                    if b_del {
                        append_varint(&mut w.writer.buf, 0);
                        if n_pos > 0 {
                            append_varint(&mut w.writer.buf, 0);
                        }
                    }
                } else {
                    let np = n_pos * 2 + i32::from(b_del);
                    append_varint(&mut w.writer.buf, i64::from(np));
                    let seg = &mut it.seg[f];
                    chunk_iterate(self, seg, &mut |ix, chunk| {
                        ix.write_append_poslist_data(&mut w, chunk)
                    });
                }
                it.next(self, false, 0);
            }
        }
        let last = self.write_finish(&mut w);
        s.levels[out_lvl].segs[out_seg].pgno_last = last;
        let at_eof = it.as_ref().map_or(true, |i| i.eof(self));
        if at_eof {
            let mut n_entry = 0u64;
            for i in 0..n_input {
                let old = s.levels[i_lvl].segs[i];
                n_entry = n_entry.wrapping_add(old.n_entry.wrapping_sub(old.n_entry_tombstone));
                self.data_remove_segment(&old);
            }
            s.levels[out_lvl].segs[out_seg].n_entry = s.levels[out_lvl].segs[out_seg]
                .n_entry
                .wrapping_add(n_entry);
            s.levels[i_lvl].segs.drain(..n_input);
            s.n_segment -= n_input as i32;
            s.levels[i_lvl].n_merge = 0;
            if s.levels[out_lvl].segs[out_seg].pgno_last == 0 {
                s.levels[out_lvl].segs.pop();
                s.n_segment -= 1;
            }
        } else {
            if let Some(it) = it.as_ref() {
                self.trim_segments(it, s);
            }
            s.levels[i_lvl].n_merge = n_input as i32;
        }
        if let Some(r) = n_rem_io {
            *r -= w.n_leaf_written;
        }
    }

    /// `fts5IndexFindDeleteMerge`
    fn find_delete_merge(&self, s: &Structure) -> i32 {
        let mut ret = -1;
        if self.cfg.b_contentless_delete && self.cfg.n_delete_merge > 0 {
            let mut best = 0i64;
            for (ii, lvl) in s.levels.iter().enumerate() {
                let n_entry: i64 = lvl.segs.iter().map(|x| x.n_entry as i64).sum();
                let n_tomb: i64 = lvl.segs.iter().map(|x| x.n_entry_tombstone as i64).sum();
                if n_entry > 0 {
                    let pct = (n_tomb * 100) / n_entry;
                    if pct >= i64::from(self.cfg.n_delete_merge) && pct > best {
                        ret = ii as i32;
                        best = pct;
                    }
                }
                if lvl.n_merge != 0 {
                    break;
                }
            }
        }
        ret
    }

    /// `fts5IndexMerge`: whether any merging was done.
    fn merge(&mut self, s: &mut Structure, n_pg: i32, mut n_min: i32) -> bool {
        let mut n_rem = n_pg;
        let mut ret = false;
        while n_rem > 0 && self.ok() {
            let mut best_lvl: i32 = 0;
            let mut n_best = 0;
            for (il, lvl) in s.levels.iter().enumerate() {
                if lvl.n_merge != 0 {
                    if lvl.n_merge > n_best {
                        best_lvl = il as i32;
                        n_best = n_min;
                    }
                    break;
                }
                if lvl.segs.len() as i32 > n_best {
                    n_best = lvl.segs.len() as i32;
                    best_lvl = il as i32;
                }
            }
            if n_best < n_min {
                best_lvl = self.find_delete_merge(s);
            }
            if best_lvl < 0 {
                break;
            }
            ret = true;
            self.merge_level(s, best_lvl as usize, Some(&mut n_rem));
            if self.ok() && s.levels[best_lvl as usize].n_merge == 0 {
                self.structure_promote(s, best_lvl as usize + 1);
            }
            if n_min == 1 {
                n_min = 2;
            }
        }
        ret
    }

    /// `fts5IndexAutomerge`
    fn automerge(&mut self, s: &mut Structure, n_leaf: i32) {
        if self.ok() && self.cfg.n_automerge > 0 {
            let n_write = s.n_write_counter;
            let wu = self.p.n_work_unit as u64;
            let n_work = ((n_write + n_leaf as u64) / wu) as i64 - (n_write / wu) as i64;
            s.n_write_counter += n_leaf as u64;
            let n_rem = (i64::from(self.p.n_work_unit) * n_work * s.levels.len() as i64) as i32;
            let n_min = self.cfg.n_automerge;
            self.merge(s, n_rem, n_min);
        }
    }

    /// `fts5IndexCrisismerge`
    fn crisismerge(&mut self, s: &mut Structure) {
        let n_crisis = self.cfg.n_crisis_merge as usize;
        if !s.levels.is_empty() {
            let mut il = 0;
            while self.ok() && s.levels[il].segs.len() >= n_crisis {
                self.merge_level(s, il, None);
                self.structure_promote(s, il + 1);
                il += 1;
            }
        }
    }

    /// `fts5IndexReturn`
    pub(crate) fn ret(&mut self) -> ErrorCode {
        std::mem::replace(&mut self.p.rc, ErrorCode::OK)
    }

    /// `sqlite3Fts5IndexCloseReader`
    pub(crate) fn close_reader_ret(&mut self) {
        self.close_reader();
        self.ret();
    }

    /// `fts5SecureDeleteIdxEntry`
    fn secure_delete_idx_entry(&mut self, segid: i32, pgno: i32) {
        if pgno != 1 {
            if self.p.delete_from_idx.is_none() {
                let sql = self.sql(b"DELETE FROM '%q'.'%q_idx' WHERE (segid, (pgno/2)) = (?1, ?2)");
                self.p.delete_from_idx = self.prepare_stmt(&sql);
            }
            if self.ok() {
                let db = &mut *self.db;
                let s = self.p.delete_from_idx.as_mut().expect("prepared");
                s.bind_int(db, 1, segid);
                s.bind_int(db, 2, pgno);
                step(s, db);
                self.p.rc = s.reset(db);
            }
        }
    }

    /// `fts5SecureDeleteOverflow`: whether the entry was the last of its
    /// doclist.
    fn secure_delete_overflow(&mut self, seg: &Seg, pgno0: i32) -> bool {
        let b_detail_none = self.cfg.e_detail == DETAIL_NONE;
        let mut last_in_doclist = true;
        let mut pgno = pgno0;
        while self.ok() && pgno <= seg.pgno_last {
            let rowid = segment_rowid(seg.i_segid, pgno);
            let Some(mut leaf) = self.leaf_read(rowid) else {
                break;
            };
            let mut next = usize::from(super::get_u16(&leaf.p));
            if next != 0 {
                last_in_doclist = false;
            }
            if next == 0 && leaf.sz_leaf < leaf.nn {
                next = gv32(&leaf.p, leaf.sz_leaf).0 as usize;
            }
            if next == 0 {
                if !b_detail_none {
                    self.data_write(rowid, &[0x00, 0x00, 0x00, 0x04]);
                }
            } else if b_detail_none {
                break;
            } else if next >= leaf.sz_leaf || leaf.nn < leaf.sz_leaf || next < 4 {
                self.corrupt_rowid(rowid);
                break;
            } else {
                let n_shift = next - 4;
                let mut idx: Vec<u8> = Vec::new();
                if leaf.nn > leaf.sz_leaf {
                    let mut i1 = leaf.sz_leaf;
                    let (first, k) = gv32(&leaf.p, i1);
                    i1 += k;
                    if (first as usize) < next {
                        self.corrupt_rowid(rowid);
                        break;
                    }
                    push_varint(&mut idx, (first as usize - n_shift) as u64);
                    if i1 < leaf.nn {
                        idx.extend_from_slice(&leaf.p[i1..leaf.nn]);
                    }
                }
                let mut n_pg = leaf.sz_leaf - n_shift;
                leaf.p.copy_within(4 + n_shift..4 + n_shift + n_pg - 4, 4);
                put_u16(&mut leaf.p[2..], n_pg as u16);
                if super::get_u16(&leaf.p) != 0 {
                    put_u16(&mut leaf.p, 4);
                }
                let mut out = leaf.p[..n_pg].to_vec();
                if !idx.is_empty() {
                    out.extend_from_slice(&idx);
                    n_pg += idx.len();
                }
                self.data_write(rowid, &out[..n_pg]);
                break;
            }
            pgno += 1;
        }
        last_in_doclist
    }

    /// `fts5DoSecureDelete`
    fn do_secure_delete(&mut self, sg: &SegIter) {
        let b_detail_none = self.cfg.e_detail == DETAIL_NONE;
        let seg = sg.seg.expect("a segment");
        let segid = seg.i_segid;
        let leaf = sg.leaf.as_ref().expect("a leaf");
        let mut pg = leaf.p.clone();
        let n_pg = leaf.nn;
        let mut i_pg_idx = leaf.sz_leaf;
        let mut delta: u64;
        let mut i_next_off;
        let mut last_in_doclist = false;
        let mut i_del_key_off = 0usize;
        let n_idx = n_pg - i_pg_idx;
        let mut idx = pg[i_pg_idx..n_pg].to_vec();
        idx.resize(n_idx + 16, 0);
        let mut i_start = if sg.i_leaf_pgno == sg.i_term_leaf_pgno {
            sg.i_term_leaf_offset
        } else {
            usize::from(super::get_u16(&pg))
        };
        if i_start > n_pg {
            self.corrupt_idx();
            return;
        }
        {
            let (d, k) = gv(&pg, i_start);
            delta = d;
            let mut i_sop = i_start + k;
            if b_detail_none {
                while i_sop < sg.i_leaf_offset {
                    if at(&pg, i_sop) == 0 {
                        i_sop += 1;
                    }
                    if at(&pg, i_sop) == 0 {
                        i_sop += 1;
                    }
                    i_start = i_sop;
                    let (d, k) = gv(&pg, i_start);
                    delta = d;
                    i_sop = i_start + k;
                }
                i_next_off = i_sop;
                if i_next_off < sg.i_endof_doclist && at(&pg, i_next_off) == 0 {
                    i_next_off += 1;
                }
                if i_next_off < sg.i_endof_doclist && at(&pg, i_next_off) == 0 {
                    i_next_off += 1;
                }
            } else {
                let (mut n_pos, k) = gv32(&pg, i_sop);
                i_sop += k;
                while i_sop < sg.i_leaf_offset {
                    i_start = i_sop + (n_pos / 2) as usize;
                    let (d, k) = gv(&pg, i_start);
                    delta = d;
                    i_sop = i_start + k;
                    let (np, k) = gv32(&pg, i_sop);
                    n_pos = np;
                    i_sop += k;
                }
                i_next_off = i_sop + sg.n_pos.max(0) as usize;
            }
        }
        let mut i_off = i_start;
        if i_next_off >= i_pg_idx {
            last_in_doclist = self.secure_delete_overflow(&seg, sg.i_leaf_pgno + 1);
            i_next_off = i_pg_idx;
        }
        if !sg.b_del {
            if i_next_off != i_pg_idx {
                let mut key_off = 0usize;
                let mut ii = 0;
                while ii < n_idx {
                    let (v, k) = gv32(&idx, ii);
                    ii += k;
                    key_off += v as usize;
                    if key_off == i_next_off {
                        last_in_doclist = true;
                    }
                }
            }
            if usize::from(super::get_u16(&pg)) == i_start
                && (last_in_doclist || i_next_off == i_pg_idx)
            {
                put_u16(&mut pg, 0);
            }
        }
        if sg.b_del {
            let mut v = [0u8; 9];
            let k = crate::ext::fts5::put_varint(&mut v, delta);
            pg[i_off..i_off + k].copy_from_slice(&v[..k]);
            i_off += k;
            pg[i_off] = 0x01;
            i_off += 1;
        } else if !last_in_doclist {
            if i_next_off != i_pg_idx {
                let (nd, k) = gv(&pg, i_next_off);
                i_next_off += k;
                let mut v = [0u8; 9];
                let k = crate::ext::fts5::put_varint(&mut v, delta.wrapping_add(nd));
                pg[i_off..i_off + k].copy_from_slice(&v[..k]);
                i_off += k;
            }
        } else if sg.i_leaf_pgno == sg.i_term_leaf_pgno && i_start == sg.i_term_leaf_offset {
            let mut i_key = 0;
            let mut key_off = 0usize;
            let mut ii = 0;
            while ii < n_idx {
                let (v, k) = gv32(&idx, ii);
                ii += k;
                if key_off + v as usize > i_start {
                    break;
                }
                key_off += v as usize;
                i_key += 1;
            }
            i_del_key_off = key_off;
            i_off = key_off;
            if i_next_off != i_pg_idx {
                i_del_key_off = i_next_off;
                let (np2, k) = gv(&pg, i_next_off);
                i_next_off += k;
                let (ns2, k) = gv(&pg, i_next_off);
                i_next_off += k;
                let mut np: u64 = 0;
                if i_key != 1 {
                    let (v, k) = gv(&pg, key_off);
                    np = v;
                    key_off += k;
                }
                let (_ns, k) = gv(&pg, key_off);
                key_off += k;
                let np = np.min(np2);
                let ns = (np2 + ns2) - np;
                if key_off as u64 + ns > i_pg_idx as u64
                    || i_next_off as u64 + ns2 > i_pg_idx as u64
                {
                    self.corrupt_idx();
                } else {
                    let mut v = [0u8; 9];
                    if i_key != 1 {
                        let k = crate::ext::fts5::put_varint(&mut v, np);
                        pg[i_off..i_off + k].copy_from_slice(&v[..k]);
                        i_off += k;
                    }
                    let k = crate::ext::fts5::put_varint(&mut v, ns);
                    pg[i_off..i_off + k].copy_from_slice(&v[..k]);
                    i_off += k;
                    if np2 > sg.term.len() as u64 {
                        self.corrupt_idx();
                    } else if np2 > np {
                        let part = &sg.term[np as usize..np2 as usize];
                        pg[i_off..i_off + part.len()].copy_from_slice(part);
                        i_off += part.len();
                    }
                    let ns2 = ns2 as usize;
                    pg.copy_within(i_next_off..i_next_off + ns2, i_off);
                    i_off += ns2;
                    i_next_off += ns2;
                }
            }
        } else if i_start == 4 {
            let mut i_pgno = sg.i_leaf_pgno - 1;
            while i_pgno > sg.i_term_leaf_pgno {
                let d = self.leaf_read(segment_rowid(segid, i_pgno));
                let empty = d.as_ref().is_some_and(|x| x.nn == 4);
                if !empty {
                    break;
                }
                i_pgno -= 1;
            }
            if i_pgno == sg.i_term_leaf_pgno {
                let id = segment_rowid(segid, sg.i_term_leaf_pgno);
                if let Some(mut t) = self.leaf_read(id) {
                    if t.sz_leaf == sg.i_term_leaf_offset {
                        let n_term_idx0 = t.nn - t.sz_leaf;
                        let mut i_term_idx = 0usize;
                        let mut term_off = 0usize;
                        loop {
                            let (v, nb) = gv32(&t.p, t.sz_leaf + i_term_idx);
                            term_off += v as usize;
                            if i_term_idx + nb >= n_term_idx0 {
                                break;
                            }
                            i_term_idx += nb;
                        }
                        let n_term_idx = i_term_idx;
                        if term_off > t.sz_leaf {
                            self.corrupt_idx();
                        } else {
                            let sz = t.sz_leaf;
                            t.p.copy_within(sz..sz + n_term_idx, term_off);
                            put_u16(&mut t.p[2..], term_off as u16);
                            let out = t.p[..term_off + n_term_idx].to_vec();
                            self.data_write(id, &out);
                            if n_term_idx == 0 {
                                self.secure_delete_idx_entry(segid, sg.i_term_leaf_pgno);
                            }
                        }
                    }
                }
            }
        }
        if self.ok() {
            let n_move = n_pg as isize - i_next_off as isize;
            let n_shift = i_next_off - i_off;
            if n_move > 0 {
                pg.copy_within(i_next_off..n_pg, i_off);
            }
            i_pg_idx -= n_shift;
            let mut out = pg[..i_pg_idx].to_vec();
            put_u16(&mut out[2..], i_pg_idx as u16);
            let mut prev_out = 0usize;
            let mut key_in = 0usize;
            let mut ii = 0;
            while ii < n_idx {
                let (v, k) = gv32(&idx, ii);
                ii += k;
                key_in += v as usize;
                if key_in > n_pg {
                    self.corrupt_idx();
                    break;
                }
                if key_in != i_del_key_off {
                    let key_out = key_in - if key_in > i_off { n_shift } else { 0 };
                    push_varint(&mut out, (key_out - prev_out) as u64);
                    prev_out = key_out;
                }
            }
            if self.ok() && i_pg_idx == out.len() && n_idx > 0 && sg.i_leaf_pgno != 1 {
                self.secure_delete_idx_entry(segid, sg.i_leaf_pgno);
            }
            self.data_write(segment_rowid(segid, sg.i_leaf_pgno), &out);
        }
    }

    /// `fts5FlushSecureDelete`: the error code (0 when the entry was
    /// deleted, or not found).
    fn flush_secure_delete(&mut self, s: &Structure, term: &[u8], rowid: i64) -> ErrorCode {
        if self.cfg.i_version != CURRENT_VERSION_SECUREDELETE {
            let sql = mprintf(
                b"REPLACE INTO %Q.'%q_config' VALUES ('version', %d)",
                &[
                    Arg::from(&self.cfg.z_db[..]),
                    Arg::from(&self.cfg.z_name[..]),
                    Arg::Int(i64::from(CURRENT_VERSION_SECUREDELETE)),
                ],
            );
            if let Some(mut st) = self.prepare_stmt(&sql) {
                step(&mut st, self.db);
                let rc = st.finalize(self.db);
                if self.ok() {
                    self.p.rc = rc;
                }
                self.cfg.i_cookie += 1;
                self.cfg.i_version = CURRENT_VERSION_SECUREDELETE;
            }
        }
        let mut it = Fts5Iter::new(self, s, query::SKIPHASH, None, Some(term), -1, 0);
        if let Some(it) = it.as_mut() {
            if !it.eof(self) {
                if it.rowid() < rowid {
                    it.next_from(self, rowid);
                }
                if self.ok() && !it.eof(self) && rowid == it.rowid() {
                    let f = it.first_idx();
                    let sg = std::mem::take(&mut it.seg[f]);
                    self.do_secure_delete(&sg);
                    it.seg[f] = sg;
                }
            }
        }
        self.p.rc
    }

    /// `fts5FlushOneHash`
    fn flush_one_hash(&mut self) {
        let arc = self.structure_read();
        self.structure_invalidate();
        let Some(arc) = arc else {
            return;
        };
        let mut s: Structure = (*arc).clone();
        drop(arc);
        let mut pgno_last = 0;
        let mut hash = self.p.hash.take().expect("a hash");
        if !hash.is_empty() {
            let segid = self.allocate_segid(&s);
            if segid != 0 {
                let pgsz = self.cfg.pgsz as usize;
                let e_detail = self.cfg.e_detail;
                let b_secure_delete = self.cfg.b_secure_delete;
                let mut w = self.write_init(segid);
                if self.ok() {
                    hash.scan_init(None);
                }
                while self.ok() && !hash.scan_eof() {
                    let (term, doclist) = hash.scan_entry().expect("an entry");
                    let n_doclist = doclist.len();
                    if !b_secure_delete {
                        self.write_append_term(&mut w, &term);
                        if !self.ok() {
                            break;
                        }
                    }
                    if !b_secure_delete
                        && pgsz > w.writer.buf.len() + w.writer.pgidx.len() + n_doclist
                    {
                        w.writer.buf.extend_from_slice(&doclist);
                    } else {
                        let mut term_written = !b_secure_delete;
                        let mut rowid: i64 = 0;
                        let mut prev: i64 = 0;
                        let mut off = 0usize;
                        let dl = &doclist[..];
                        while self.ok() && off < n_doclist {
                            let (d, k) = gv(dl, off);
                            off += k;
                            rowid = rowid.wrapping_add(d as i64);
                            if b_secure_delete {
                                if e_detail == DETAIL_NONE {
                                    if off < n_doclist
                                        && dl[off] == 0x00
                                        && self.flush_secure_delete(&s, &term, rowid)
                                            == ErrorCode::OK
                                    {
                                        off += 1;
                                        if off < n_doclist && dl[off] == 0x00 {
                                            off += 1;
                                        } else {
                                            continue;
                                        }
                                    }
                                } else if at(dl, off) & 0x01 != 0
                                    && self.flush_secure_delete(&s, &term, rowid) == ErrorCode::OK
                                    && (!self.ok() || at(dl, off) == 0x01)
                                {
                                    off += 1;
                                    continue;
                                }
                            }
                            if self.ok() && !term_written {
                                self.write_append_term(&mut w, &term);
                                term_written = true;
                            }
                            if w.b_first_rowid_in_page {
                                let n = w.writer.buf.len() as u16;
                                put_u16(&mut w.writer.buf, n);
                                append_varint(&mut w.writer.buf, rowid);
                                w.b_first_rowid_in_page = false;
                                self.write_dlidx_append(&mut w, rowid);
                            } else {
                                push_varint(
                                    &mut w.writer.buf,
                                    (rowid as u64).wrapping_sub(prev as u64),
                                );
                            }
                            if !self.ok() {
                                break;
                            }
                            prev = rowid;
                            if e_detail == DETAIL_NONE {
                                if off < n_doclist && dl[off] == 0 {
                                    w.writer.buf.push(0);
                                    off += 1;
                                    if off < n_doclist && dl[off] == 0 {
                                        w.writer.buf.push(0);
                                        off += 1;
                                    }
                                }
                                if w.writer.buf.len() + w.writer.pgidx.len() >= pgsz {
                                    self.write_flush_leaf(&mut w);
                                }
                            } else {
                                let (mut n_copy, n_pos, b_del) = get_poslist_size(dl, off);
                                let n_pos = n_pos.max(0) as usize;
                                if b_del && b_secure_delete {
                                    append_varint(&mut w.writer.buf, (n_pos * 2) as i64);
                                    off += n_copy;
                                    n_copy = n_pos;
                                } else {
                                    n_copy += n_pos;
                                }
                                let end = (off + n_copy).min(dl.len());
                                if w.writer.buf.len() + w.writer.pgidx.len() + n_copy <= pgsz {
                                    w.writer.buf.extend_from_slice(&dl[off..end]);
                                } else {
                                    let poslist = &dl[off..end];
                                    let mut i_pos = 0usize;
                                    while self.ok() {
                                        // May be negative, as in C.
                                        let n_space = pgsz as isize
                                            - w.writer.buf.len() as isize
                                            - w.writer.pgidx.len() as isize;
                                        let n = if (n_copy - i_pos) as isize <= n_space {
                                            n_copy - i_pos
                                        } else {
                                            poslist_prefix(&poslist[i_pos..], n_space)
                                        };
                                        let e = (i_pos + n).min(poslist.len());
                                        w.writer.buf.extend_from_slice(&poslist[i_pos..e]);
                                        i_pos += n;
                                        if w.writer.buf.len() + w.writer.pgidx.len() >= pgsz {
                                            self.write_flush_leaf(&mut w);
                                        }
                                        if i_pos >= n_copy {
                                            break;
                                        }
                                    }
                                }
                                off += n_copy;
                            }
                        }
                    }
                    if self.ok() {
                        hash.scan_next();
                    }
                }
                pgno_last = self.write_finish(&mut w);
                if pgno_last > 0 {
                    if s.levels.is_empty() {
                        s.add_level();
                    }
                    if self.ok() {
                        let mut sg = Seg {
                            i_segid: segid,
                            pgno_first: 1,
                            pgno_last,
                            ..Default::default()
                        };
                        if s.n_origin_cntr > 0 {
                            sg.i_origin1 = s.n_origin_cntr;
                            sg.i_origin2 = s.n_origin_cntr;
                            sg.n_entry = self.p.n_pending_row as u64;
                            s.n_origin_cntr += 1;
                        }
                        s.levels[0].segs.push(sg);
                        s.n_segment += 1;
                    }
                    self.structure_promote(&mut s, 0);
                }
            }
        }
        self.p.hash = Some(hash);
        let nl = pgno_last + self.p.n_contentless_delete;
        self.automerge(&mut s, nl);
        self.crisismerge(&mut s);
        self.structure_write(&s);
    }

    /// `fts5IndexFlush`
    pub(crate) fn flush(&mut self) {
        if self.p.flush_rc != ErrorCode::OK {
            self.p.rc = self.p.flush_rc;
            return;
        }
        if self.p.n_pending_data != 0 || self.p.n_contentless_delete != 0 {
            self.flush_one_hash();
            if self.ok() {
                if let Some(h) = self.p.hash.as_mut() {
                    h.clear();
                }
                self.p.n_pending_data = 0;
                self.p.n_pending_row = 0;
                self.p.n_contentless_delete = 0;
            } else if self.p.n_pending_data != 0 || self.p.n_contentless_delete != 0 {
                self.p.flush_rc = self.p.rc;
            }
        }
    }

    /// `fts5IndexOptimizeStruct`
    fn optimize_struct(s: &Structure) -> Option<Structure> {
        let n_seg = s.n_segment;
        if n_seg == 0 {
            return None;
        }
        for lvl in &s.levels {
            let n_this = lvl.segs.len() as i32;
            let n_merge = lvl.n_merge;
            if n_this > 0 && (n_this == n_seg || (n_this == n_seg - 1 && n_merge == n_this)) {
                if n_seg == 1 && n_this == 1 && lvl.segs[0].n_pg_tombstone == 0 {
                    return None;
                }
                return Some(s.clone());
            }
        }
        let n_level = (s.levels.len() + 1).min(MAX_LEVEL);
        let mut new = Structure {
            n_write_counter: s.n_write_counter,
            n_origin_cntr: s.n_origin_cntr,
            n_segment: n_seg,
            levels: vec![super::Level::default(); n_level],
        };
        let out = &mut new.levels[n_level - 1].segs;
        for lvl in s.levels.iter().rev() {
            out.extend_from_slice(&lvl.segs);
        }
        Some(new)
    }

    /// `sqlite3Fts5IndexOptimize`
    pub(crate) fn optimize(&mut self) -> ErrorCode {
        self.flush();
        let s = self.structure_read();
        self.structure_invalidate();
        let new = s.and_then(|s| Self::optimize_struct(&s));
        if let Some(mut new) = new {
            let mut il = 0;
            while new.levels[il].segs.is_empty() {
                il += 1;
            }
            while self.ok() && !new.levels[il].segs.is_empty() {
                let mut n_rem = OPT_WORK_UNIT;
                self.merge_level(&mut new, il, Some(&mut n_rem));
            }
            self.structure_write(&new);
        }
        self.ret()
    }

    /// `sqlite3Fts5IndexMerge`
    pub(crate) fn merge_cmd(&mut self, mut n_merge: i32) -> ErrorCode {
        self.flush();
        if let Some(arc) = self.structure_read() {
            let mut n_min = self.cfg.n_usermerge;
            self.structure_invalidate();
            let mut s = Some((*arc).clone());
            if n_merge < 0 {
                s = Self::optimize_struct(&arc);
                n_min = 1;
                n_merge = if n_merge == i32::MIN {
                    i32::MAX
                } else {
                    -n_merge
                };
            }
            if let Some(s) = s.as_mut() {
                if !s.levels.is_empty() && self.merge(s, n_merge, n_min) {
                    self.structure_write(s);
                }
            }
        }
        self.ret()
    }

    // ---- prefix queries ----

    /// `fts5VisitEntries`
    fn visit_entries(
        &mut self,
        colset: Option<&Colset>,
        token: &[u8],
        b_prefix: bool,
        x: &mut VisitFn<'_>,
    ) -> ErrorCode {
        let flags = if b_prefix { query::SCAN } else { 0 } | query::SKIPEMPTY | query::NOOUTPUT;
        let mut new_term = true;
        let Some(s) = self.structure_read() else {
            return self.p.rc;
        };
        let mut p1 = Fts5Iter::new(self, &s, flags, colset.cloned(), Some(token), -1, 0);
        if let Some(p1) = p1.as_mut() {
            p1.set_output_cb(self);
            while !p1.eof(self) {
                p1.set_outputs(self);
                if !self.ok() {
                    break;
                }
                let mut new = None;
                if new_term {
                    let t = p1.term().to_vec();
                    if t.len() < token.len() || t[..token.len()] != *token {
                        break;
                    }
                    new = Some(t);
                }
                x(self, p1, new.as_deref());
                p1.next2(self, &mut new_term);
            }
        }
        self.p.rc
    }

    /// `fts5SetupPrefixIter`
    fn setup_prefix_iter(
        &mut self,
        b_desc: bool,
        i_idx: usize,
        token: &mut [u8],
        colset: Option<&Colset>,
    ) -> Option<Fts5Iter> {
        let detail_none = self.cfg.e_detail == DETAIL_NONE;
        let n_merge: usize = if detail_none { 1 } else { MERGE_NLIST - 1 };
        let n_buf = if detail_none { 32 } else { n_merge * 8 };
        let with_tokendata =
            i_idx == 0 && self.cfg.e_detail == DETAIL_FULL && self.cfg.b_prefix_insttoken;
        let mut td = with_tokendata.then(|| TokendataSetup {
            t: TokenDataIter::default(),
            i_term_off: 0,
            n_term_byte: 0,
        });
        let mut bufs: Vec<Vec<u8>> = vec![Vec::new(); n_buf];
        let mut doclist: Vec<u8> = Vec::new();
        let mut last_rowid: i64 = 0;
        let s = self.structure_read();
        let mut ret = None;
        if self.ok() && s.is_some() {
            drop(s);
            let mut cb = |ix: &mut Ix<'_>, p1: &Fts5Iter, new: Option<&[u8]>| {
                // prefixIterSetupCb
                if p1.base.n_data > 0 {
                    if p1.base.i_rowid <= last_rowid && !doclist.is_empty() {
                        let mut i = 0;
                        while ix.ok() && !doclist.is_empty() {
                            let i1 = i * n_merge;
                            let mut stored = false;
                            for b in bufs.iter_mut().skip(i1).take(n_merge) {
                                if b.is_empty() {
                                    std::mem::swap(&mut doclist, b);
                                    doclist.clear();
                                    stored = true;
                                    break;
                                }
                            }
                            if !stored {
                                if detail_none {
                                    merge_rowid_lists(&mut doclist, &bufs[i1]);
                                } else {
                                    ix.merge_prefix_lists(&mut doclist, &bufs[i1..i1 + n_merge]);
                                }
                                for b in bufs.iter_mut().skip(i1).take(n_merge) {
                                    b.clear();
                                }
                            }
                            i += 1;
                        }
                        last_rowid = 0;
                    }
                    let delta = (p1.base.i_rowid as u64).wrapping_sub(last_rowid as u64);
                    if detail_none {
                        push_varint(&mut doclist, delta);
                    } else if ix.ok() {
                        // fts5AppendPoslist
                        let d = p1.base.poslist();
                        push_varint(&mut doclist, delta);
                        push_varint(&mut doclist, (p1.base.n_data * 2) as u64);
                        doclist.extend_from_slice(d);
                    }
                    last_rowid = p1.base.i_rowid;
                }
                if let Some(td) = td.as_mut() {
                    td.setup_cb(ix, p1, new);
                }
            };
            if i_idx != 0 {
                token[0] = MAIN_PREFIX;
                self.visit_entries(colset, token, false, &mut cb);
            }
            token[0] = MAIN_PREFIX + i_idx as u8;
            self.visit_entries(colset, token, true, &mut cb);
            let mut i = 0;
            while i < n_buf {
                if self.ok() {
                    if detail_none {
                        merge_rowid_lists(&mut doclist, &bufs[i]);
                    } else {
                        self.merge_prefix_lists(&mut doclist, &bufs[i..i + n_merge]);
                    }
                }
                i += n_merge;
            }
            let mut data = Fts5Data::from_bytes(&doclist);
            data.sz_leaf = doclist.len();
            let mut it = Fts5Iter::new2(self, data, b_desc);
            if self.ok() {
                if let Some(mut td) = td {
                    td.t.sort_map();
                    it.token_data = Some(Box::new(td.t));
                }
            }
            ret = Some(it);
        }
        ret
    }

    /// `fts5MergePrefixLists`: merge the doclists of `bufs` into `p1`.
    fn merge_prefix_lists(&mut self, p1: &mut Vec<u8>, bufs: &[Vec<u8>]) {
        let n_buf = bufs.len();
        let mut mg: Vec<PrefixMerger> = Vec::with_capacity(n_buf + 1);
        let src: Vec<&[u8]> = bufs
            .iter()
            .map(Vec::as_slice)
            .chain(std::iter::once(&p1[..]))
            .collect();
        for (k, b) in src.iter().enumerate() {
            mg.push(PrefixMerger {
                iter: DoclistIter::new(b),
                src: k,
                i_pos: 0,
                i_off: 0,
                next: None,
            });
        }
        let mut head: Option<usize> = Some(n_buf);
        let n_out: usize = bufs.iter().map(Vec::len).sum();
        for i in 0..n_buf {
            insert_by_rowid(&mut mg, &mut head, i);
        }
        if n_out == 0 {
            return;
        }
        let mut out: Vec<u8> = Vec::with_capacity(n_out + p1.len() + 9 + 10 * n_buf);
        let mut last_rowid: i64 = 0;
        while let Some(h) = head {
            let r = mg[h].iter.i_rowid;
            push_varint(&mut out, (r as u64).wrapping_sub(last_rowid as u64));
            last_rowid = r;
            let nx = mg[h].next;
            if nx.is_some_and(|n| mg[n].iter.i_rowid == last_rowid) {
                let mut prev: i64 = 0;
                let mut n_tmp = DATA_ZERO_PADDING;
                let mut save = Some(h);
                head = None;
                while let Some(sv) = save {
                    if mg[sv].iter.i_rowid != last_rowid {
                        break;
                    }
                    let nn = mg[sv].next;
                    mg[sv].i_off = 0;
                    mg[sv].i_pos = 0;
                    let pl = mg[sv].poslist(&src);
                    let mut off = 0usize;
                    let mut pos = 0i64;
                    poslist_next64(pl, &mut off, &mut pos);
                    mg[sv].i_off = off;
                    mg[sv].i_pos = pos;
                    n_tmp += mg[sv].iter.n_poslist + 10;
                    insert_by_position(&mut mg, &mut head, sv);
                    save = nn;
                }
                let Some(hh) = head else {
                    self.corrupt_idx();
                    break;
                };
                if mg[hh].next.is_none() {
                    self.corrupt_idx();
                    break;
                }
                let mut tmp: Vec<u8> = Vec::new();
                let mut this = hh;
                head = mg[this].next;
                poslist_safe_append(&mut tmp, &mut prev, mg[this].i_pos);
                mg[this].advance_position(&src);
                insert_by_position(&mut mg, &mut head, this);
                while let Some(h2) = head {
                    if mg[h2].next.is_none() {
                        break;
                    }
                    this = h2;
                    if mg[this].i_pos != prev {
                        poslist_safe_append(&mut tmp, &mut prev, mg[this].i_pos);
                    }
                    mg[this].advance_position(&src);
                    head = mg[this].next;
                    insert_by_position(&mut mg, &mut head, this);
                }
                let h2 = head.expect("a head");
                if mg[h2].i_pos != prev {
                    poslist_safe_append(&mut tmp, &mut prev, mg[h2].i_pos);
                }
                let n_tail = mg[h2].iter.n_poslist as isize - mg[h2].i_off as isize;
                if tmp.len() as isize + n_tail > n_tmp as isize - DATA_ZERO_PADDING as isize {
                    if self.ok() {
                        self.corrupt_idx();
                    }
                    break;
                }
                push_varint(&mut out, ((tmp.len() as isize + n_tail) * 2) as u64);
                out.extend_from_slice(&tmp);
                if n_tail > 0 {
                    let pl = mg[h2].poslist(&src);
                    let o = mg[h2].i_off;
                    out.extend_from_slice(&pl[o..o + n_tail as usize]);
                }
                head = save;
                for i in 0..=n_buf {
                    if mg[i].iter.valid() && mg[i].iter.i_rowid == last_rowid {
                        let k = mg[i].src;
                        mg[i].iter.next(src[k]);
                        insert_by_rowid(&mut mg, &mut head, i);
                    }
                }
            } else {
                let this = h;
                let it = &mg[this].iter;
                let b = src[mg[this].src];
                out.extend_from_slice(&b[it.a_poslist..it.a_poslist + it.n_poslist + it.n_size]);
                mg[this].iter.next(b);
                head = mg[this].next;
                insert_by_rowid(&mut mg, &mut head, this);
            }
        }
        *p1 = out;
    }

    // ---- the interface ----

    /// `sqlite3Fts5IndexBeginWrite`
    pub(crate) fn begin_write(&mut self, b_delete: bool, rowid: i64) -> ErrorCode {
        if self.p.hash.is_none() {
            self.p.hash = Some(Fts5Hash::new(self.cfg.e_detail));
        }
        if rowid < self.p.i_write_rowid
            || (rowid == self.p.i_write_rowid && !self.p.b_delete)
            || self.p.n_pending_data > i64::from(self.cfg.n_hash_size)
        {
            self.flush();
        }
        self.p.i_write_rowid = rowid;
        self.p.b_delete = b_delete;
        if !b_delete {
            self.p.n_pending_row += 1;
        }
        self.ret()
    }

    /// `sqlite3Fts5IndexSync`
    pub(crate) fn sync(&mut self) -> ErrorCode {
        self.flush();
        self.close_reader();
        self.ret()
    }

    /// `sqlite3Fts5IndexRollback`
    pub(crate) fn rollback(&mut self) -> ErrorCode {
        self.close_reader();
        self.discard_data();
        self.structure_invalidate();
        self.ret()
    }

    /// `sqlite3Fts5IndexReinit`
    pub(crate) fn reinit(&mut self) -> ErrorCode {
        self.structure_invalidate();
        self.discard_data();
        let mut tmp = Structure::default();
        if self.cfg.b_contentless_delete {
            tmp.n_origin_cntr = 1;
        }
        self.data_write(AVERAGES_ROWID, b"");
        self.structure_write(&tmp);
        self.ret()
    }

    /// `sqlite3Fts5IndexWrite`
    pub(crate) fn write(&mut self, i_col: i32, i_pos: i32, token: &[u8]) -> ErrorCode {
        let rowid = self.p.i_write_rowid;
        let mut n = self.p.n_pending_data;
        let h = self.p.hash.as_mut().expect("a hash");
        h.write(rowid, i_col, i_pos, MAIN_PREFIX, token, &mut n);
        for (i, &n_char) in self.cfg.prefix.iter().enumerate() {
            let nb = charlen_to_bytelen(token, n_char as usize);
            if nb != 0 {
                h.write(
                    rowid,
                    i_col,
                    i_pos,
                    MAIN_PREFIX + i as u8 + 1,
                    &token[..nb],
                    &mut n,
                );
            }
        }
        self.p.n_pending_data = n;
        ErrorCode::OK
    }

    /// `sqlite3Fts5IndexQuery`
    pub(crate) fn query(
        &mut self,
        token: &[u8],
        flags: i32,
        colset: Option<&Colset>,
    ) -> Result<Fts5Iter, ErrorCode> {
        let mut buf = Vec::with_capacity(token.len() + 1);
        buf.push(0);
        buf.extend_from_slice(token);
        let mut i_idx = 0usize;
        let mut i_prefix_idx = 0usize;
        let mut b_tokendata = self.cfg.b_tokendata;
        if flags & (query::NOTOKENDATA | query::SCAN) != 0 {
            b_tokendata = false;
        }
        if flags & query::PREFIX != 0 {
            let n_char = charlen(token);
            i_idx = 1;
            while i_idx <= self.cfg.prefix.len() {
                let n_idx_char = self.cfg.prefix[i_idx - 1] as usize;
                if n_idx_char == n_char {
                    break;
                }
                if n_idx_char == n_char + 1 {
                    i_prefix_idx = i_idx;
                }
                i_idx += 1;
            }
        }
        let mut ret: Option<Fts5Iter> = None;
        if b_tokendata && i_idx == 0 {
            buf[0] = MAIN_PREFIX;
            ret = self.setup_tokendata_iter(&buf, colset);
        } else if i_idx <= self.cfg.prefix.len() {
            if let Some(s) = self.structure_read() {
                buf[0] = MAIN_PREFIX + i_idx as u8;
                ret = Fts5Iter::new(
                    self,
                    &s,
                    flags | query::SKIPEMPTY,
                    colset.cloned(),
                    Some(&buf),
                    -1,
                    0,
                );
            }
        } else {
            let b_desc = flags & query::DESC != 0;
            ret = self.setup_prefix_iter(b_desc, i_prefix_idx, &mut buf, colset);
            if let Some(r) = ret.as_mut() {
                r.set_output_cb(self);
                if self.ok() && r.seg[r.first_idx()].leaf.is_some() {
                    r.set_outputs(self);
                }
            }
        }
        if !self.ok() {
            ret = None;
            self.close_reader();
        }
        let rc = self.ret();
        match ret {
            Some(r) if rc == ErrorCode::OK => Ok(r),
            _ => Err(if rc == ErrorCode::OK {
                ErrorCode::NOMEM
            } else {
                rc
            }),
        }
    }

    /// `sqlite3Fts5IterNext`
    pub(crate) fn iter_next(&mut self, it: &mut Fts5Iter) -> ErrorCode {
        if it.seg.is_empty() {
            self.tokendata_iter_next(it, false, 0);
        } else {
            it.next(self, false, 0);
        }
        self.ret()
    }

    /// `sqlite3Fts5IterNextScan`
    pub(crate) fn iter_next_scan(&mut self, it: &mut Fts5Iter) -> ErrorCode {
        it.next(self, false, 0);
        if self.ok() {
            let f = it.first_idx();
            let s = &mut it.seg[f];
            if s.leaf.is_some() && s.term.first().copied() != Some(MAIN_PREFIX) {
                s.leaf = None;
                it.base.b_eof = true;
            }
        }
        self.ret()
    }

    /// `sqlite3Fts5IterNextFrom`
    pub(crate) fn iter_next_from(&mut self, it: &mut Fts5Iter, i_match: i64) -> ErrorCode {
        if it.seg.is_empty() {
            self.tokendata_iter_next(it, true, i_match);
        } else {
            it.next_from(self, i_match);
        }
        self.ret()
    }

    /// `sqlite3Fts5IterClose`
    pub(crate) fn iter_close(&mut self, it: Fts5Iter) {
        drop(it);
        self.close_reader();
        self.ret();
    }

    /// `sqlite3Fts5IndexGetAverages`
    pub(crate) fn get_averages(&mut self, n_row: &mut i64, sizes: &mut [i64]) -> ErrorCode {
        *n_row = 0;
        for x in sizes.iter_mut() {
            *x = 0;
        }
        let d = self.data_read(AVERAGES_ROWID);
        if self.ok() {
            let d = d.expect("read");
            if d.nn != 0 {
                let (v, k) = gv(&d.p, 0);
                *n_row = v as i64;
                let mut i = k;
                let mut c = 0;
                while i < d.nn && c < sizes.len() {
                    let (v, k) = gv(&d.p, i);
                    sizes[c] = v as i64;
                    i += k;
                    c += 1;
                }
            }
        }
        self.ret()
    }

    /// `sqlite3Fts5IndexSetAverages`
    pub(crate) fn set_averages(&mut self, data: &[u8]) -> ErrorCode {
        self.data_write(AVERAGES_ROWID, data);
        self.ret()
    }

    /// `sqlite3Fts5IndexSetCookie`
    pub(crate) fn set_cookie(&mut self, new: i32) -> ErrorCode {
        let mut c = [0u8; 4];
        crate::ext::fts5::put32(&mut c, new);
        let z_db = String::from_utf8_lossy(&self.cfg.z_db).into_owned();
        let tbl = String::from_utf8_lossy(&self.p.z_data_tbl).into_owned();
        match self
            .db
            .blob_open(Some(&z_db), &tbl, "block", STRUCTURE_ROWID, true)
        {
            Ok(mut b) => {
                b.write(self.db, &c, 0);
                b.close(self.db)
            }
            Err(rc) => rc,
        }
    }

    /// `sqlite3Fts5IndexLoadConfig`
    pub(crate) fn load_config(&mut self) -> ErrorCode {
        self.structure_read();
        self.ret()
    }

    /// `sqlite3Fts5IndexGetOrigin`
    pub(crate) fn get_origin(&mut self, origin: &mut i64) -> ErrorCode {
        if let Some(s) = self.structure_read() {
            *origin = s.n_origin_cntr as i64;
        }
        self.ret()
    }

    /// `sqlite3Fts5IndexReset`
    pub(crate) fn reset(&mut self) -> ErrorCode {
        if self.data_version() != self.p.i_struct_version {
            self.structure_invalidate();
        }
        self.ret()
    }

    // ---- tombstones ----

    /// `fts5IndexTombstoneRehash`
    fn tombstone_rehash(
        &mut self,
        seg: &Seg,
        data1: Option<&Fts5Data>,
        i_pg1: i32,
        sz_key: usize,
        out: &mut [Fts5Data],
    ) -> i32 {
        let n_out = out.len();
        for o in out.iter_mut() {
            o.p[0] = sz_key as u8;
            put_u32(&mut o.p[4..], 0);
        }
        let mut res = 0;
        let mut ii = 0;
        while res == 0 && ii < seg.n_pg_tombstone {
            let read;
            let data = if ii == i_pg1 {
                data1
            } else {
                read = self.data_read(tombstone_rowid(seg.i_segid, ii));
                read.as_ref()
            };
            if let Some(d) = data {
                let sz_in = if d.p[0] == 4 { 4 } else { 8 };
                let n_slot_in = (d.nn.saturating_sub(8)) / sz_in;
                for i_in in 0..n_slot_in {
                    let o = 8 + i_in * sz_in;
                    let v = if sz_in == 4 {
                        u64::from(super::get_u32(&d.p[o..]))
                    } else {
                        super::get_u64(&d.p[o..])
                    };
                    if v != 0 {
                        let k = (v % n_out as u64) as usize;
                        res = tombstone_add_to_page(&mut out[k], false, n_out, v);
                        if res != 0 {
                            break;
                        }
                    }
                }
                if ii == 0 {
                    out[0].p[1] = d.p[1];
                }
            }
            ii += 1;
        }
        res
    }

    /// `fts5IndexTombstoneRebuild`
    fn tombstone_rebuild(
        &mut self,
        seg: &Seg,
        data1: Option<&Fts5Data>,
        i_pg1: i32,
        sz_key: usize,
    ) -> Vec<Fts5Data> {
        const MINSLOT: i64 = 32;
        let n_slot_per_page = MINSLOT.max((i64::from(self.cfg.pgsz) - 8) / sz_key as i64);
        let mut n_slot: i64 = 0;
        let mut n_out: i64 = 0;
        if seg.n_pg_tombstone == 0 {
            n_out = 1;
            n_slot = MINSLOT;
        } else if seg.n_pg_tombstone == 1 {
            let n_elem = super::get_u32(&data1.expect("page").p[4..]);
            if i64::from(n_elem) > n_slot_per_page / 4 {
                n_out = 0;
            } else {
                n_out = 1;
                n_slot = (i64::from(n_elem) * 4).max(MINSLOT);
            }
        }
        if n_out == 0 {
            n_out = i64::from(seg.n_pg_tombstone) * 2 + 1;
            n_slot = n_slot_per_page;
        }
        loop {
            let sz_page = 8 + n_slot as usize * sz_key;
            let mut out: Vec<Fts5Data> = (0..n_out)
                .map(|_| {
                    let mut d = Fts5Data::from_bytes(&vec![0u8; sz_page]);
                    d.sz_leaf = 0;
                    d
                })
                .collect();
            let mut res = 0;
            if self.ok() {
                res = self.tombstone_rehash(seg, data1, i_pg1, sz_key, &mut out);
            }
            if res == 0 {
                if !self.ok() {
                    return Vec::new();
                }
                return out;
            }
            n_slot = n_slot_per_page;
            n_out = n_out * 2 + 1;
        }
    }

    /// `fts5IndexTombstoneAdd`
    fn tombstone_add(&mut self, seg: &mut Seg, rowid: u64) -> bool {
        let mut struct_changed = false;
        self.p.n_contentless_delete += 1;
        let mut pg: Option<Fts5Data> = None;
        let mut i_pg = -1;
        if seg.n_pg_tombstone > 0 {
            i_pg = (rowid % seg.n_pg_tombstone as u64) as i32;
            let Some(mut d) = self.data_read(tombstone_rowid(seg.i_segid, i_pg)) else {
                return false;
            };
            if tombstone_add_to_page(&mut d, false, seg.n_pg_tombstone as usize, rowid) == 0 {
                let b = d.bytes().to_vec();
                self.data_write(tombstone_rowid(seg.i_segid, i_pg), &b);
                return false;
            }
            pg = Some(d);
        }
        let mut sz_key = pg.as_ref().map_or(4, |d| if d.p[0] == 4 { 4 } else { 8 });
        if rowid > 0xFFFF_FFFF {
            sz_key = 8;
        }
        let mut hash = self.tombstone_rebuild(seg, pg.as_ref(), i_pg, sz_key);
        let n_hash = hash.len();
        if n_hash > 0 {
            let k = (rowid % n_hash as u64) as usize;
            tombstone_add_to_page(&mut hash[k], true, n_hash, rowid);
            for (ii, h) in hash.iter().enumerate() {
                let id = tombstone_rowid(seg.i_segid, ii as i32);
                let b = h.bytes().to_vec();
                self.data_write(id, &b);
            }
            seg.n_pg_tombstone = n_hash as i32;
            struct_changed = true;
        }
        struct_changed
    }

    /// `sqlite3Fts5IndexContentlessDelete`
    pub(crate) fn contentless_delete(&mut self, origin: i64, rowid: i64) -> ErrorCode {
        if self.structure_read().is_some() {
            let mut arc = self.p.structure.take().expect("cached");
            let s = Arc::make_mut(&mut arc);
            let mut found = false;
            let mut write = false;
            for il in (0..s.levels.len()).rev() {
                for is in (0..s.levels[il].segs.len()).rev() {
                    let sg = &mut s.levels[il].segs[is];
                    if sg.i_origin1 <= origin as u64 && sg.i_origin2 >= origin as u64 {
                        if !found {
                            sg.n_entry_tombstone += 1;
                            found = true;
                        }
                        let mut copy = *sg;
                        if self.tombstone_add(&mut copy, rowid as u64) {
                            s.levels[il].segs[is] = copy;
                            write = true;
                            // C writes the structure as soon as a tombstone
                            // hash is rebuilt.
                            self.structure_write(s);
                        } else {
                            s.levels[il].segs[is] = copy;
                        }
                    }
                }
            }
            let _ = write;
            self.p.structure = Some(arc);
        }
        self.ret()
    }

    // ---- integrity check ----

    /// `fts5IndexIntegrityCheckEmpty`
    fn integrity_check_empty(&mut self, seg: &Seg, first: i32, no_rowid: i32, last: i32) {
        let mut i = first;
        while self.ok() && i <= last {
            let id = segment_rowid(seg.i_segid, i);
            if let Some(l) = self.leaf_read(id) {
                if !l.is_termless() || (i >= no_rowid && l.first_rowid_off() != 0) {
                    self.corrupt_rowid(id);
                }
            }
            i += 1;
        }
    }

    /// `fts5IntegrityCheckPgidx`
    fn integrity_check_pgidx(&mut self, rowid: i64, leaf: &Fts5Data) {
        let mut term_off = 0usize;
        let mut buf1: Vec<u8> = Vec::new();
        let mut buf2: Vec<u8> = Vec::new();
        let mut ii = leaf.sz_leaf;
        while ii < leaf.nn && self.ok() {
            let (incr, k) = gv32(&leaf.p, ii);
            ii += k;
            term_off += incr as usize;
            let mut off = term_off;
            if off >= leaf.sz_leaf {
                self.corrupt_rowid(rowid);
            } else if term_off == incr as usize {
                let (nb, k) = gv32(&leaf.p, off);
                off += k;
                if off + nb as usize > leaf.sz_leaf {
                    self.corrupt_rowid(rowid);
                } else {
                    buf1 = leaf.p[off..off + nb as usize].to_vec();
                }
            } else {
                let (n_keep, k) = gv32(&leaf.p, off);
                off += k;
                let (nb, k) = gv32(&leaf.p, off);
                off += k;
                if n_keep as usize > buf1.len() || off + nb as usize > leaf.sz_leaf {
                    self.corrupt_rowid(rowid);
                } else {
                    buf1.truncate(n_keep as usize);
                    buf1.extend_from_slice(&leaf.p[off..off + nb as usize]);
                }
                if self.ok() && buf1 <= buf2 {
                    self.corrupt_rowid(rowid);
                }
            }
            buf2 = buf1.clone();
        }
    }

    /// `fts5IndexIntegrityCheckSegment`
    fn integrity_check_segment(&mut self, seg: &Seg) {
        let b_secure_delete = self.cfg.i_version == CURRENT_VERSION_SECUREDELETE;
        let mut idx_prev_leaf = seg.pgno_first - 1;
        let mut dlidx_prev_leaf = seg.pgno_last;
        if seg.pgno_first == 0 {
            return;
        }
        let sql = mprintf(
            b"SELECT segid, term, (pgno>>1), (pgno&1) FROM %Q.'%q_idx' WHERE segid=%d ORDER BY 1, 2",
            &[Arg::from(&self.cfg.z_db[..]), Arg::from(&self.cfg.z_name[..]), Arg::Int(i64::from(seg.i_segid))],
        );
        let Some(mut st) = self.prepare_stmt(&sql) else {
            return;
        };
        while self.ok() && step(&mut st, self.db) == ErrorCode::ROW {
            let idx_term = st.column_blob(self.db, 1).unwrap_or_default();
            let idx_leaf = st.column_int(self.db, 2);
            let idx_dlidx = st.column_int(self.db, 3) != 0;
            if idx_leaf < seg.pgno_first {
                continue;
            }
            let row = segment_rowid(seg.i_segid, idx_leaf);
            let Some(leaf) = self.leaf_read(row) else {
                break;
            };
            if leaf.nn <= leaf.sz_leaf {
                if !(idx_term.is_empty()
                    && self.cfg.i_version == CURRENT_VERSION_SECUREDELETE
                    && leaf.nn == leaf.sz_leaf
                    && leaf.nn == 4)
                {
                    self.corrupt_rowid(row);
                }
            } else {
                let mut off = leaf.first_term_off();
                let rowid_off = leaf.first_rowid_off();
                if rowid_off >= off || off >= leaf.sz_leaf {
                    self.corrupt_rowid(row);
                } else {
                    let (n_term, k) = gv32(&leaf.p, off);
                    off += k;
                    if off + n_term as usize > leaf.sz_leaf {
                        self.corrupt_rowid(row);
                    } else {
                        let t = &leaf.p[off..off + n_term as usize];
                        let n = t.len().min(idx_term.len());
                        let mut res = t[..n].cmp(&idx_term[..n]);
                        if res == std::cmp::Ordering::Equal {
                            res = t.len().cmp(&idx_term.len());
                        }
                        if res == std::cmp::Ordering::Less {
                            self.corrupt_rowid(row);
                        }
                    }
                }
                self.integrity_check_pgidx(row, &leaf);
            }
            if !self.ok() {
                break;
            }
            self.integrity_check_empty(seg, idx_prev_leaf + 1, dlidx_prev_leaf + 1, idx_leaf - 1);
            if !self.ok() {
                break;
            }
            if idx_dlidx {
                let mut prev_leaf = idx_leaf;
                let segid = seg.i_segid;
                let mut pg = 0;
                if let Some(mut dl) = DlidxIter::init(self, false, segid, idx_leaf) {
                    while !dl.eof(self) {
                        pg = prev_leaf + 1;
                        while pg < dl.pgno() {
                            let key = segment_rowid(segid, pg);
                            if let Some(l) = self.leaf_read(key) {
                                if l.first_rowid_off() != 0 {
                                    self.corrupt_rowid(key);
                                }
                            }
                            pg += 1;
                        }
                        prev_leaf = dl.pgno();
                        let key = segment_rowid(segid, prev_leaf);
                        if let Some(l) = self.leaf_read(key) {
                            let ro = l.first_rowid_off();
                            if ro >= l.sz_leaf {
                                self.corrupt_rowid(key);
                            } else if !b_secure_delete || ro > 0 {
                                let dl_rowid = dl.rowid();
                                let r = gv(&l.p, ro).0 as i64;
                                if r < dl_rowid || (!b_secure_delete && r != dl_rowid) {
                                    self.corrupt_rowid(key);
                                }
                            }
                        }
                        dl.next(self);
                    }
                }
                dlidx_prev_leaf = pg;
            } else {
                dlidx_prev_leaf = seg.pgno_last;
            }
            idx_prev_leaf = idx_leaf;
        }
        let rc2 = st.finalize(self.db);
        if self.ok() {
            self.p.rc = rc2;
        }
    }

    /// `sqlite3Fts5IndexIntegrityCheck`
    pub(crate) fn integrity_check(&mut self, cksum: u64, b_use_cksum: bool) -> ErrorCode {
        let e_detail = self.cfg.e_detail;
        let mut cksum2: u64 = 0;
        let Some(s) = self.structure_read() else {
            return self.ret();
        };
        for l in &s.levels {
            for sg in &l.segs {
                self.integrity_check_segment(sg);
            }
        }
        let mut it = Fts5Iter::new(self, &s, query::NOOUTPUT, None, None, -1, 0);
        if let Some(it) = it.as_mut() {
            while !it.eof(self) {
                let rowid = it.rowid();
                let z = it.term().to_vec();
                if e_detail == DETAIL_NONE {
                    if !it.is_empty_pub(self) {
                        cksum2 ^= entry_cksum(rowid, 0, 0, -1, &z);
                    }
                } else {
                    let mut pl = Vec::new();
                    let f = it.first_idx();
                    segiter_poslist(self, &mut it.seg[f], None, &mut pl);
                    pl.extend_from_slice(&[0, 0, 0, 0]);
                    let mut off = 0usize;
                    let mut pos = 0i64;
                    while !poslist_next64(&pl, &mut off, &mut pos) {
                        let c = crate::ext::fts5::pos2column(pos);
                        let t = crate::ext::fts5::pos2offset(pos);
                        cksum2 ^= entry_cksum(rowid, c, t, -1, &z);
                    }
                }
                it.next(self, false, 0);
            }
        }
        if self.ok() && b_use_cksum && cksum != cksum2 {
            self.p.rc = ErrorCode::CORRUPT_VTAB;
            let m = mprintf(
                b"fts5: checksum mismatch for table \"%s\"",
                &[Arg::from(&self.cfg.z_name[..])],
            );
            self.cfg.set_errmsg(m);
        }
        self.ret()
    }

    // ---- tokendata ----

    /// `fts5SetupTokendataIter`
    fn setup_tokendata_iter(&mut self, token: &[u8], colset: Option<&Colset>) -> Option<Fts5Iter> {
        let flags = query::SCANONETERM | query::SCAN;
        self.flush();
        let s = self.structure_read()?;
        let mut set: Vec<Fts5Iter> = Vec::new();
        let mut small: Option<Vec<u8>> = None;
        while self.ok() {
            let mut new = Fts5Iter::alloc(s.n_segment as usize);
            let seek: Vec<u8> = match &small {
                Some(sm) => {
                    let mut b = sm.clone();
                    b.push(0);
                    b
                }
                None => token.to_vec(),
            };
            let has_prev = !set.is_empty();
            let mut k = 0usize;
            'outer: for (il, lvl) in s.levels.iter().enumerate() {
                for is in (0..lvl.segs.len()).rev() {
                    let sg = lvl.segs[is];
                    let mut done = false;
                    if has_prev {
                        let prev = set.last_mut().expect("prev");
                        let pi = &mut prev.seg[k];
                        if small.as_deref() != Some(&pi.term[..]) {
                            new.seg[k] = std::mem::take(pi);
                            done = true;
                        } else if pi
                            .leaf
                            .as_ref()
                            .is_some_and(|l| pi.i_endof_doclist > l.sz_leaf)
                        {
                            new.seg[k] = SegIter::next_init(self, &seek[..seek.len() - 1], sg);
                            done = true;
                        }
                    }
                    if !done {
                        new.seg[k] = SegIter::seek_init(self, &seek, flags, sg, Some((il, is)));
                    }
                    if has_prev {
                        let prev = set.last().expect("prev");
                        if let Some(t) = prev.seg[k].tomb.clone() {
                            new.seg[k].tomb = Some(t);
                        }
                    } else {
                        new.seg[k].alloc_tombstone(&mut self.p.rc);
                    }
                    k += 1;
                    if !self.ok() {
                        break 'outer;
                    }
                }
            }
            // fts5TokendataSetTermIfEof
            if let (Some(prev), Some(sm)) = (set.last_mut(), small.as_ref()) {
                if prev.seg[0].leaf.is_none() {
                    prev.seg[0].term = sm.clone();
                }
            }
            new.b_skip_empty = true;
            new.colset = colset.cloned();
            new.set_output_cb(self);
            small = None;
            for sgi in &mut new.seg {
                if !is_tokendata_prefix(&sgi.term, token) {
                    sgi.leaf = None;
                }
                if sgi.leaf.is_some() && small.as_ref().map_or(true, |sm| sm[..] > sgi.term[..]) {
                    small = Some(sgi.term.clone());
                }
            }
            if small.is_none() {
                break;
            }
            set.push(new);
        }
        if self.ok() && !set.is_empty() {
            for it in &mut set {
                for sgi in &mut it.seg {
                    sgi.flags |= SEGITER_ONETERM;
                }
                it.finish_setup(self);
            }
        }
        if !self.ok() {
            return None;
        }
        let mut ret = Fts5Iter::default();
        let empty = set.is_empty();
        ret.token_data = Some(Box::new(TokenDataIter {
            iters: set,
            ..Default::default()
        }));
        if empty {
            ret.base.b_eof = true;
        } else {
            self.set_outputs_tokendata(&mut ret);
        }
        Some(ret)
    }

    /// `fts5IterSetOutputsTokendata`
    fn set_outputs_tokendata(&mut self, it: &mut Fts5Iter) {
        let e_detail = self.cfg.e_detail;
        let t = it.token_data.as_mut().expect("tokendata");
        let mut n_hit = 0;
        let mut rowid = i64::MIN;
        let mut i_min = 0;
        it.base.n_data = 0;
        it.base.data.clear();
        for (ii, p) in t.iters.iter().enumerate() {
            if !p.base.b_eof {
                if n_hit == 0 || p.base.i_rowid < rowid {
                    rowid = p.base.i_rowid;
                    n_hit = 1;
                    it.base.data = p.base.data.clone();
                    it.base.n_data = p.base.n_data;
                    i_min = ii;
                } else if p.base.i_rowid == rowid {
                    n_hit += 1;
                }
            }
        }
        if n_hit == 0 {
            it.base.b_eof = true;
            return;
        }
        it.base.b_eof = false;
        it.base.i_rowid = rowid;
        if n_hit == 1 && e_detail == DETAIL_FULL {
            t.map.push(TokenDataMap {
                i_rowid: rowid,
                i_pos: -1,
                i_iter: i_min as i32,
                n_byte: 0,
            });
        } else if n_hit > 1 && e_detail != DETAIL_NONE {
            let mut readers: Vec<(PoslistReader, usize)> = Vec::new();
            for (ii, p) in t.iters.iter().enumerate() {
                if rowid == p.base.i_rowid {
                    readers.push((PoslistReader::new(p.base.poslist()), ii));
                }
            }
            let mut out = Vec::new();
            let mut prev = 0i64;
            loop {
                let mut min_pos = i64::MAX;
                let mut im = 0;
                for (k, (r, _)) in readers.iter().enumerate() {
                    if !r.b_eof && r.i_pos < min_pos {
                        min_pos = r.i_pos;
                        im = k;
                    }
                }
                if min_pos == i64::MAX {
                    break;
                }
                poslist_safe_append(&mut out, &mut prev, min_pos);
                let src = readers[im].1;
                readers[im].0.next(t.iters[src].base.poslist());
                if e_detail == DETAIL_FULL {
                    t.map.push(TokenDataMap {
                        i_rowid: rowid,
                        i_pos: min_pos,
                        i_iter: src as i32,
                        n_byte: 0,
                    });
                }
            }
            it.base.n_data = out.len();
            it.base.data = out;
        }
    }

    /// `fts5TokendataIterNext`
    fn tokendata_iter_next(&mut self, it: &mut Fts5Iter, b_from: bool, i_from: i64) {
        let cur = it.base.i_rowid;
        let t = it.token_data.as_mut().expect("tokendata");
        for p in &mut t.iters {
            if !p.base.b_eof && (p.base.i_rowid == cur || (b_from && p.base.i_rowid < i_from)) {
                p.next(self, b_from, i_from);
                while b_from && !p.base.b_eof && p.base.i_rowid < i_from && self.ok() {
                    p.next(self, false, 0);
                }
            }
        }
        if self.ok() {
            self.set_outputs_tokendata(it);
        }
    }

    /// `fts5SetupPrefixIterTokendata`
    fn setup_prefix_iter_tokendata(&mut self, it: &mut Fts5Iter, token: &[u8]) -> ErrorCode {
        let mut tok = Vec::with_capacity(token.len() + 1);
        tok.push(MAIN_PREFIX);
        tok.extend_from_slice(token);
        let mut ctx = TokendataSetup {
            t: TokenDataIter::default(),
            i_term_off: 0,
            n_term_byte: 0,
        };
        if self.ok() {
            self.visit_entries(None, &tok, true, &mut |ix, p1, new| {
                ctx.setup_cb(ix, p1, new)
            });
            ctx.t.sort_map();
        }
        if self.ok() {
            it.token_data = Some(Box::new(ctx.t));
        }
        self.ret()
    }

    /// `sqlite3Fts5IterToken`: the original token (with its tokendata) at
    /// (`rowid`, `i_col`, `i_off`), if known.
    pub(crate) fn iter_token(
        &mut self,
        it: &mut Fts5Iter,
        token: &[u8],
        rowid: i64,
        i_col: i32,
        i_off: i32,
    ) -> Result<Option<Vec<u8>>, ErrorCode> {
        let pos = (i64::from(i_col) << 32) + i64::from(i_off);
        if it.token_data.is_none() {
            let rc = self.setup_prefix_iter_tokendata(it, token);
            if rc != ErrorCode::OK {
                return Err(rc);
            }
        }
        let t = it.token_data.as_ref().expect("tokendata");
        let map = &t.map;
        let (mut i1, mut i2) = (0usize, map.len());
        let mut test = 0usize;
        while i2 > i1 {
            test = (i1 + i2) / 2;
            let m = &map[test];
            if m.i_rowid < rowid {
                i1 = test + 1;
            } else if m.i_rowid > rowid {
                i2 = test;
            } else if m.i_pos < pos {
                if m.i_pos < 0 {
                    break;
                }
                i1 = test + 1;
            } else if m.i_pos > pos {
                i2 = test;
            } else {
                break;
            }
        }
        if i2 > i1 {
            if it.seg.is_empty() {
                let p = &t.iters[map[test].i_iter as usize];
                return Ok(Some(p.seg[0].term[1..].to_vec()));
            }
            let m = &map[test];
            let s = m.i_iter as usize;
            return Ok(Some(t.terms[s..s + m.n_byte as usize].to_vec()));
        }
        Ok(None)
    }

    /// `sqlite3Fts5IndexIterWriteTokendata`
    pub(crate) fn iter_write_tokendata(
        &mut self,
        it: &mut Fts5Iter,
        token: &[u8],
        rowid: i64,
        i_col: i32,
        i_off: i32,
    ) -> ErrorCode {
        let pos = (i64::from(i_col) << 32) + i64::from(i_off);
        if !it.seg.is_empty() {
            let t = it.token_data.get_or_insert_with(Default::default);
            t.map.push(TokenDataMap {
                i_rowid: rowid,
                i_pos: pos,
                i_iter: t.terms.len() as i32,
                n_byte: token.len() as i32,
            });
            t.terms.extend_from_slice(token);
        } else if let Some(t) = it.token_data.as_mut() {
            let found = t.iters.iter().position(|p| {
                let term = &p.seg[0].term;
                term.len() == token.len() + 1 && term[1..] == *token
            });
            if let Some(ii) = found {
                t.map.push(TokenDataMap {
                    i_rowid: rowid,
                    i_pos: pos,
                    i_iter: ii as i32,
                    n_byte: 0,
                });
            }
        }
        self.ret()
    }
}

/// `sqlite3Fts5IndexIterClearTokendata`
pub(crate) fn iter_clear_tokendata(it: &mut Fts5Iter, e_detail: i32) {
    let n_seg = it.seg.len();
    if let Some(t) = it.token_data.as_mut() {
        if n_seg == 0 || e_detail != DETAIL_FULL {
            t.map.clear();
        }
    }
}

impl Fts5Iter {
    /// `fts5MultiIterIsEmpty` for the integrity check.
    fn is_empty_pub(&self, ix: &Ix<'_>) -> bool {
        let s = &self.seg[self.first_idx()];
        ix.ok() && s.leaf.is_some() && s.n_pos == 0
    }
}

/// `fts5PoslistPrefix`
fn poslist_prefix(a: &[u8], n_max: isize) -> usize {
    let mut ret = gv32(a, 0).1;
    if (ret as isize) < n_max {
        loop {
            let i = gv32(a, ret).1;
            if (ret + i) as isize > n_max {
                break;
            }
            ret += i;
        }
    }
    ret
}

/// `fts5IndexTombstoneAddToPage`: 0 on success, 1 if the page is full, 2
/// if the key does not fit.
fn tombstone_add_to_page(pg: &mut Fts5Data, b_force: bool, n_pg: usize, rowid: u64) -> i32 {
    let sz_key = if pg.p[0] == 4 { 4 } else { 8 };
    let n_slot = super::iter::tombstone_nslot(pg);
    let n_elem = super::get_u32(&pg.p[4..]) as usize;
    let mut i_slot = ((rowid / n_pg as u64) % n_slot as u64) as usize;
    let mut n_collide = n_slot as i64;
    if sz_key == 4 && rowid > 0xFFFF_FFFF {
        return 2;
    }
    if rowid == 0 {
        pg.p[1] = 0x01;
        return 0;
    }
    if !b_force && n_elem >= n_slot / 2 {
        return 1;
    }
    put_u32(&mut pg.p[4..], (n_elem + 1) as u32);
    let get = |p: &[u8], k: usize| -> u64 {
        let o = 8 + k * sz_key;
        if sz_key == 4 {
            u64::from(super::get_u32(tail(p, o)))
        } else {
            super::get_u64(tail(p, o))
        }
    };
    while get(&pg.p, i_slot) != 0 {
        i_slot = (i_slot + 1) % n_slot;
        if n_collide == 0 {
            return 0;
        }
        n_collide -= 1;
    }
    let o = 8 + i_slot * sz_key;
    if sz_key == 4 {
        put_u32(&mut pg.p[o..], rowid as u32);
    } else {
        put_u64(&mut pg.p[o..], rowid);
    }
    0
}

/// `sqlite3Fts5IndexEntryCksum`
pub(crate) fn entry_cksum(rowid: i64, i_col: i32, i_pos: i32, i_idx: i32, term: &[u8]) -> u64 {
    let mut ret = rowid as u64;
    ret = ret.wrapping_add((ret << 3).wrapping_add(i_col as i64 as u64));
    ret = ret.wrapping_add((ret << 3).wrapping_add(i_pos as i64 as u64));
    if i_idx >= 0 {
        ret = ret.wrapping_add((ret << 3).wrapping_add(u64::from(MAIN_PREFIX) + i_idx as u64));
    }
    for &c in term {
        ret = ret.wrapping_add((ret << 3).wrapping_add(c as i8 as i64 as u64));
    }
    ret
}

/// `sqlite3Fts5IndexCharlenToBytelen`: the bytes of the first `n_char`
/// characters of `p`, or 0 if it has fewer.
pub(crate) fn charlen_to_bytelen(p: &[u8], n_char: usize) -> usize {
    let n_byte = p.len();
    let mut n = 0usize;
    for i in 0..n_char {
        if n >= n_byte {
            return 0;
        }
        let c = p[n];
        n += 1;
        if c >= 0xc0 {
            if n >= n_byte {
                return 0;
            }
            while at(p, n) & 0xc0 == 0x80 {
                n += 1;
                if n >= n_byte {
                    if i + 1 == n_char {
                        break;
                    }
                    return 0;
                }
            }
        }
    }
    n
}

/// `fts5IndexCharlen`
fn charlen(p: &[u8]) -> usize {
    let mut n_char = 0;
    let mut i = 0;
    while i < p.len() {
        let c = p[i];
        i += 1;
        if c >= 0xc0 {
            while i < p.len() && (p[i] & 0xc0) == 0x80 {
                i += 1;
            }
        }
        n_char += 1;
    }
    n_char
}

/// `fts5IsTokendataPrefix`
fn is_tokendata_prefix(buf: &[u8], token: &[u8]) -> bool {
    buf.len() >= token.len()
        && buf[..token.len()] == *token
        && (buf.len() == token.len() || buf[token.len()] == 0)
}

/// `fts5MergeRowidLists`
fn merge_rowid_lists(p1: &mut Vec<u8>, p2: &[u8]) {
    let next = |b: &[u8], i: &mut isize, r: &mut i64| {
        if *i as usize >= b.len() {
            *i = -1;
        } else {
            let (v, k) = gv(b, *i as usize);
            *i += k as isize;
            *r = r.wrapping_add(v as i64);
        }
    };
    let (mut i1, mut i2) = (0isize, 0isize);
    let (mut r1, mut r2) = (0i64, 0i64);
    let mut out_r = 0i64;
    let mut out = Vec::with_capacity(p1.len() + p2.len() + 9);
    next(p1, &mut i1, &mut r1);
    next(p2, &mut i2, &mut r2);
    while i1 >= 0 || i2 >= 0 {
        if i1 >= 0 && (i2 < 0 || r1 < r2) {
            push_varint(&mut out, (r1 as u64).wrapping_sub(out_r as u64));
            out_r = r1;
            next(p1, &mut i1, &mut r1);
        } else {
            push_varint(&mut out, (r2 as u64).wrapping_sub(out_r as u64));
            out_r = r2;
            if i1 >= 0 && r1 == r2 {
                next(p1, &mut i1, &mut r1);
            }
            next(p2, &mut i2, &mut r2);
        }
    }
    *p1 = out;
}

/// `FTS5_MERGE_NLIST`
const MERGE_NLIST: usize = 16;

/// `Fts5DoclistIter`: over a doclist in memory (offsets into it).
#[derive(Debug, Clone, Copy, Default)]
struct DoclistIter {
    eof: usize,
    i_rowid: i64,
    /// `aPoslist`: the offset of the current entry's size (None at the
    /// end).
    a_poslist: usize,
    valid_: bool,
    n_poslist: usize,
    n_size: usize,
}

impl DoclistIter {
    /// `fts5DoclistIterInit`
    fn new(b: &[u8]) -> DoclistIter {
        let mut it = DoclistIter::default();
        if !b.is_empty() {
            it.valid_ = true;
            it.a_poslist = 0;
            it.eof = b.len();
            it.first(b);
        }
        it
    }

    fn valid(&self) -> bool {
        self.valid_
    }

    fn first(&mut self, b: &[u8]) {
        self.read_at(b, 0);
    }

    fn read_at(&mut self, b: &[u8], mut p: usize) {
        let (d, k) = gv(b, p);
        p += k;
        self.i_rowid = self.i_rowid.wrapping_add(d as i64);
        if at(b, p) & 0x80 != 0 {
            let (n, k) = gv32(b, p);
            self.n_size = k;
            self.n_poslist = (n >> 1) as usize;
        } else {
            self.n_poslist = usize::from(at(b, p) >> 1);
            self.n_size = 1;
        }
        self.a_poslist = p;
        if p + self.n_poslist > self.eof {
            self.valid_ = false;
        }
    }

    /// `fts5DoclistIterNext`
    fn next(&mut self, b: &[u8]) {
        let p = self.a_poslist + self.n_size + self.n_poslist;
        if p >= self.eof {
            self.valid_ = false;
        } else {
            self.read_at(b, p);
        }
    }
}

/// `PrefixMerger`
#[derive(Debug, Clone, Copy)]
struct PrefixMerger {
    iter: DoclistIter,
    /// Which of the merged doclists.
    src: usize,
    i_pos: i64,
    i_off: usize,
    next: Option<usize>,
}

impl PrefixMerger {
    /// `aPos` .. `aPos + nPoslist`
    fn poslist<'a>(&self, src: &[&'a [u8]]) -> &'a [u8] {
        let b = src[self.src];
        let s = self.iter.a_poslist + self.iter.n_size;
        &b[s.min(b.len())..(s + self.iter.n_poslist).min(b.len())]
    }

    /// `fts5PrefixMergerNextPosition`
    fn advance_position(&mut self, src: &[&[u8]]) {
        let pl = self.poslist(src);
        let mut off = self.i_off;
        let mut pos = self.i_pos;
        poslist_next64(pl, &mut off, &mut pos);
        self.i_off = off;
        self.i_pos = pos;
    }
}

/// `fts5PrefixMergerInsertByRowid`
fn insert_by_rowid(mg: &mut [PrefixMerger], head: &mut Option<usize>, p: usize) {
    if mg[p].iter.valid() {
        let mut prev: Option<usize> = None;
        let mut cur = *head;
        while let Some(c) = cur {
            if mg[p].iter.i_rowid > mg[c].iter.i_rowid {
                prev = Some(c);
                cur = mg[c].next;
            } else {
                break;
            }
        }
        mg[p].next = cur;
        match prev {
            None => *head = Some(p),
            Some(pr) => mg[pr].next = Some(p),
        }
    }
}

/// `fts5PrefixMergerInsertByPosition`
fn insert_by_position(mg: &mut [PrefixMerger], head: &mut Option<usize>, p: usize) {
    if mg[p].i_pos >= 0 {
        let mut prev: Option<usize> = None;
        let mut cur = *head;
        while let Some(c) = cur {
            if mg[p].i_pos > mg[c].i_pos {
                prev = Some(c);
                cur = mg[c].next;
            } else {
                break;
            }
        }
        mg[p].next = cur;
        match prev {
            None => *head = Some(p),
            Some(pr) => mg[pr].next = Some(p),
        }
    }
}

/// `Fts5TokenDataMap`
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct TokenDataMap {
    i_rowid: i64,
    i_pos: i64,
    i_iter: i32,
    n_byte: i32,
}

/// `Fts5TokenDataIter`
#[derive(Debug, Default)]
pub(crate) struct TokenDataIter {
    map: Vec<TokenDataMap>,
    terms: Vec<u8>,
    iters: Vec<Fts5Iter>,
}

/// The callback of [`Ix::visit_entries`].
type VisitFn<'a> = dyn FnMut(&mut Ix<'_>, &Fts5Iter, Option<&[u8]>) + 'a;

impl TokenDataIter {
    /// `fts5TokendataIterSortMap`: a stable sort by (rowid, position).
    fn sort_map(&mut self) {
        self.map.sort_by_key(|a| (a.i_rowid, a.i_pos));
    }
}

/// `TokendataSetupCtx`
struct TokendataSetup {
    t: TokenDataIter,
    i_term_off: i32,
    n_term_byte: i32,
}

impl TokendataSetup {
    /// `prefixIterSetupTokendataCb`
    fn setup_cb(&mut self, _ix: &mut Ix<'_>, p1: &Fts5Iter, new: Option<&[u8]>) {
        if let Some(n) = new {
            self.n_term_byte = n.len() as i32 - 1;
            self.i_term_off = self.t.terms.len() as i32;
            self.t.terms.extend_from_slice(&n[1..]);
        }
        let pl = p1.base.poslist();
        let mut off = 0usize;
        let mut pos = 0i64;
        while !poslist_next64(pl, &mut off, &mut pos) {
            self.t.map.push(TokenDataMap {
                i_rowid: p1.base.i_rowid,
                i_pos: pos,
                i_iter: self.i_term_off,
                n_byte: self.n_term_byte,
            });
        }
    }
}

impl Fts5Index {
    /// `sqlite3Fts5IndexOpen`: the index of a table; with `create`, its
    /// `%_data` and `%_idx` tables are made first.
    pub(crate) fn open(
        cfg: &mut Fts5Config,
        db: &mut crate::connection::Connection,
        create: bool,
    ) -> Result<Fts5Index, (ErrorCode, Option<Vec<u8>>)> {
        let mut p = Fts5Index {
            n_work_unit: WORK_UNIT,
            z_data_tbl: mprintf(b"%s_data", &[Arg::from(&cfg.z_name[..])]),
            ..Default::default()
        };
        if create {
            crate::ext::fts5::storage::create_table(
                cfg,
                db,
                b"data",
                b"id INTEGER PRIMARY KEY, block BLOB",
                false,
            )?;
            crate::ext::fts5::storage::create_table(
                cfg,
                db,
                b"idx",
                b"segid, term, pgno, PRIMARY KEY(segid, term)",
                true,
            )?;
            let rc = Ix { p: &mut p, cfg, db }.reinit();
            if rc != ErrorCode::OK {
                return Err((rc, None));
            }
        }
        Ok(p)
    }

    /// `sqlite3Fts5IndexClose`
    pub(crate) fn close(mut self, db: &mut crate::connection::Connection) {
        for s in [
            self.writer.take(),
            self.deleter.take(),
            self.idx_writer.take(),
            self.idx_deleter.take(),
            self.idx_select.take(),
            self.idx_next_select.take(),
            self.data_version.take(),
            self.delete_from_idx.take(),
        ]
        .into_iter()
        .flatten()
        {
            s.finalize(db);
        }
        if let Some(b) = self.reader.take() {
            b.close(db);
        }
    }

    /// `sqlite3Fts5IndexReads`
    pub(crate) fn reads(&self) -> i32 {
        self.n_read
    }

    /// `sqlite3Fts5StructureRef`
    pub(crate) fn structure_ref(&self) -> Option<Arc<Structure>> {
        self.structure.clone()
    }

    /// `sqlite3Fts5StructureTest`
    pub(crate) fn structure_test(&self, s: &Option<Arc<Structure>>) -> ErrorCode {
        match (&self.structure, s) {
            (Some(a), Some(b)) if Arc::ptr_eq(a, b) => ErrorCode::OK,
            (None, None) => ErrorCode::OK,
            _ => ErrorCode::ABORT,
        }
    }
}

/// Unused helpers kept for the C names.
const _: fn(&[u8], &mut usize) -> i32 = fgv32;
const _: u8 = MAIN_PREFIX;
const _: i32 = CURRENT_VERSION;
