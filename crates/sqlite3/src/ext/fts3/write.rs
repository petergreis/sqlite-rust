//! `fts3_write.c`: the pending terms, the segment b-trees (reading,
//! writing and merging them), the `%_docsize` and `%_stat` tables, the
//! special INSERT commands and `xUpdate`.

use super::doclist::{
    first_filter, get_varint, get_varint32, get_varint_u, put_varint, rd, varint_len, VARINT_MAX,
};
use super::table::*;
use super::tokenizer::open_tokenizer;
use crate::error::ErrorCode;
use crate::printf::Arg;
use crate::utf::Encoding;
use crate::vdbe::api::Statement;
use crate::vdbe::mem::datatype;
use crate::vdbe::Mem;

/// `FTS_MAX_APPENDABLE_HEIGHT`
const MAX_APPENDABLE_HEIGHT: usize = 16;
/// `FTS3_NODE_PADDING`
pub(crate) const NODE_PADDING: usize = VARINT_MAX * 2;
/// `FTS3_MAX_BTREE_HEIGHT`
pub(crate) const MAX_BTREE_HEIGHT: i32 = 32;

// Keys of the `%_stat` table (`FTS_STAT_*`).
const STAT_DOCTOTAL: i32 = 0;
const STAT_INCRMERGEHINT: i32 = 1;
const STAT_AUTOINCRMERGE: i32 = 2;

/// `FTS3_SEGCURSOR_PENDING`
pub(crate) const SEGCURSOR_PENDING: i32 = -1;
/// `FTS3_SEGCURSOR_ALL`
pub(crate) const SEGCURSOR_ALL: i32 = -2;

// `Fts3SegFilter.flags` (`FTS3_SEGMENT_*`).
pub(crate) const SEGMENT_REQUIRE_POS: i32 = 0x01;
pub(crate) const SEGMENT_IGNORE_EMPTY: i32 = 0x02;
pub(crate) const SEGMENT_COLUMN_FILTER: i32 = 0x04;
pub(crate) const SEGMENT_PREFIX: i32 = 0x08;
pub(crate) const SEGMENT_SCAN: i32 = 0x10;
pub(crate) const SEGMENT_FIRST: i32 = 0x20;

/// `Fts3SegFilter`
#[derive(Debug, Clone, Default)]
pub(crate) struct SegFilter {
    /// `zTerm` (`None`: no term)
    pub term: Option<Vec<u8>>,
    /// `iCol`
    pub i_col: i32,
    /// `flags`
    pub flags: i32,
}

// ---------------------------------------------------------------------------
// Pending lists
// ---------------------------------------------------------------------------

/// `fts3PendingListAppendVarint`
pub(crate) fn pending_list_append_varint(p: &mut Option<PendingList>, i: i64) {
    let l = p.get_or_insert_with(PendingList::default);
    put_varint(&mut l.data, i);
}

/// `fts3PendingListAppend`: add an entry for (`docid`, `i_col`, `i_pos`);
/// with `i_col` negative just the docid.
pub(crate) fn pending_list_append(p: &mut Option<PendingList>, docid: i64, i_col: i64, i_pos: i64) {
    if p.as_ref().map(|l| l.i_last_docid) != Some(docid) {
        let base = p.as_ref().map(|l| l.i_last_docid).unwrap_or(0);
        let delta = (docid as u64).wrapping_sub(base as u64) as i64;
        if let Some(l) = p.as_mut() {
            l.data.push(0);
        }
        pending_list_append_varint(p, delta);
        let l = p.as_mut().expect("list");
        l.i_last_col = -1;
        l.i_last_pos = 0;
        l.i_last_docid = docid;
    }
    let l = p.as_mut().expect("list");
    if i_col > 0 && l.i_last_col != i_col {
        put_varint(&mut l.data, 1);
        put_varint(&mut l.data, i_col);
        l.i_last_col = i_col;
        l.i_last_pos = 0;
    }
    if i_col >= 0 {
        put_varint(&mut l.data, 2 + i_pos - l.i_last_pos);
        l.i_last_pos = i_pos;
    }
}

/// `fts3GetAbsoluteLevel`
pub(crate) fn absolute_level(t: &Fts3Table, i_langid: i32, i_index: i32, i_level: i32) -> i64 {
    let n_index = t.index.len() as i64;
    (i64::from(i_langid) * n_index + i64::from(i_index)) * SEGDIR_MAXLEVEL + i64::from(i_level)
}

/// The column values of the current row of `st` as text (`None` for
/// NULL), and their sizes: for `fts3DeleteTerms` and friends.
fn column_text(st: &mut Statement, w: &mut W<'_>, i: i32) -> (Option<Vec<u8>>, i32) {
    let z = st.column_text(w.db, i);
    let n = st.column_bytes(w.db, i);
    (z, n)
}

/// `langidFromSelect`
fn langid_from_select(
    t: &Fts3Table,
    st: &mut Statement,
    db: &mut crate::connection::Connection,
) -> i32 {
    if t.languageid.is_some() {
        st.column_int(db, t.cols.len() as i32 + 1)
    } else {
        0
    }
}

// ---------------------------------------------------------------------------
// Segment readers
// ---------------------------------------------------------------------------

/// A term and its doclist.
type TermDoclist = (Vec<u8>, Vec<u8>);

/// `Fts3SegReader`
#[derive(Debug, Default)]
pub(crate) struct SegReader {
    /// `iIdx` (0x7FFFFFFF for the pending terms)
    pub i_idx: i32,
    /// `bLookup`
    pub b_lookup: bool,
    /// `rootOnly`
    pub root_only: bool,
    /// `iStartBlock`
    pub i_start_block: i64,
    /// `iLeafEndBlock`
    pub i_leaf_end_block: i64,
    /// `iEndBlock`
    pub i_end_block: i64,
    /// `iCurrentBlock`
    pub i_current_block: i64,
    /// `aNode` (`None` at EOF); reads past its end give zeros, as C's
    /// padding does.
    pub node: Option<Vec<u8>>,
    /// The terms and doclists of a pending-terms reader still to visit
    /// (`ppNextElem`), in order, and the next one.
    pending: Option<(Vec<TermDoclist>, usize)>,
    /// `zTerm`
    pub term: Vec<u8>,
    /// `aDoclist`: its offset in the node.
    pub doclist: Option<usize>,
    /// `nDoclist`
    pub n_doclist: usize,
    /// `pOffsetList`: its offset in the node.
    pub offset_list: Option<usize>,
    /// `nOffsetList`
    pub n_offset_list: usize,
    /// `iDocid`
    pub docid: i64,
}

impl SegReader {
    /// `fts3SegReaderIsPending`
    pub(crate) fn is_pending(&self) -> bool {
        self.pending.is_some()
    }

    fn node(&self) -> &[u8] {
        self.node.as_deref().unwrap_or(&[])
    }

    /// The doclist of the current term.
    pub(crate) fn doclist_bytes(&self) -> &[u8] {
        match self.doclist {
            Some(d) => {
                let n = self.node();
                let e = (d + self.n_doclist).min(n.len());
                &n[d.min(e)..e]
            }
            None => &[],
        }
    }

    /// `fts3SegReaderSetEof`
    fn set_eof(&mut self) {
        self.node = None;
    }

    /// `sqlite3Fts3SegReaderNew`
    pub(crate) fn new(
        i_age: i32,
        b_lookup: bool,
        i_start_leaf: i64,
        i_end_leaf: i64,
        i_end_block: i64,
        root: &[u8],
    ) -> R<SegReader> {
        let mut r = SegReader {
            i_idx: i_age,
            b_lookup,
            i_start_block: i_start_leaf,
            i_leaf_end_block: i_end_leaf,
            i_end_block,
            ..Default::default()
        };
        if i_start_leaf == 0 {
            if i_end_leaf != 0 {
                return Err(ErrorCode::CORRUPT_VTAB);
            }
            r.root_only = true;
            r.node = Some(root.to_vec());
        } else {
            r.i_current_block = i_start_leaf - 1;
        }
        Ok(r)
    }
}

/// `fts3SegReaderCmp`
fn seg_reader_cmp(l: &SegReader, r: &SegReader) -> i32 {
    let mut rc;
    if l.node.is_some() && r.node.is_some() {
        let rc2 = l.term.len() as i32 - r.term.len() as i32;
        let n = l.term.len().min(r.term.len());
        rc = memcmp(&l.term[..n], &r.term[..n]);
        if rc == 0 {
            rc = rc2;
        }
    } else {
        rc = i32::from(l.node.is_none()) - i32::from(r.node.is_none());
    }
    if rc == 0 {
        rc = r.i_idx - l.i_idx;
    }
    rc
}

/// `fts3SegReaderDoclistCmp`
fn seg_reader_doclist_cmp(l: &SegReader, r: &SegReader) -> i32 {
    let mut rc = i32::from(l.offset_list.is_none()) - i32::from(r.offset_list.is_none());
    if rc == 0 {
        rc = if l.docid == r.docid {
            r.i_idx - l.i_idx
        } else if l.docid > r.docid {
            1
        } else {
            -1
        };
    }
    rc
}

/// `fts3SegReaderDoclistCmpRev`
fn seg_reader_doclist_cmp_rev(l: &SegReader, r: &SegReader) -> i32 {
    let mut rc = i32::from(l.offset_list.is_none()) - i32::from(r.offset_list.is_none());
    if rc == 0 {
        rc = if l.docid == r.docid {
            r.i_idx - l.i_idx
        } else if l.docid < r.docid {
            1
        } else {
            -1
        };
    }
    rc
}

/// `memcmp` as an `int` sign.
pub(crate) fn memcmp(a: &[u8], b: &[u8]) -> i32 {
    match a.cmp(b) {
        std::cmp::Ordering::Less => -1,
        std::cmp::Ordering::Equal => 0,
        std::cmp::Ordering::Greater => 1,
    }
}

/// `fts3SegReaderTermCmp`
fn seg_reader_term_cmp(seg: &SegReader, term: &[u8]) -> i32 {
    let mut res = 0;
    if seg.node.is_some() {
        let n = seg.term.len().min(term.len());
        res = memcmp(&seg.term[..n], &term[..n]);
        if res == 0 {
            res = seg.term.len() as i32 - term.len() as i32;
        }
    }
    res
}

type SegCmp = fn(&SegReader, &SegReader) -> i32;

/// `fts3SegReaderSort`: sort the first `n` readers of `a`, of which the
/// first `n_suspect` may be out of place.
fn seg_reader_sort(a: &mut [SegReader], n: usize, n_suspect: usize, cmp: SegCmp) {
    let mut n_suspect = n_suspect;
    if n_suspect == n {
        n_suspect = n_suspect.saturating_sub(1);
    }
    for i in (0..n_suspect).rev() {
        let mut j = i;
        while j + 1 < n {
            if cmp(&a[j], &a[j + 1]) < 0 {
                break;
            }
            a.swap(j, j + 1);
            j += 1;
        }
    }
}

/// `fts3ColumnFilter`: the part of position list `list` for column
/// `i_col`, as (start, length); with `zero`, the rest is zeroed.
pub(crate) fn column_filter(i_col: i32, zero: bool, list: &mut [u8], n: usize) -> (usize, usize) {
    let end = n;
    let mut start = 0usize;
    let mut n_list = n as isize;
    let mut cur = 0i32;
    let mut p = 0usize;
    loop {
        let mut c = 0u8;
        while p < end && (c | rd(list, p)) & 0xFE != 0 {
            c = rd(list, p) & 0x80;
            p += 1;
        }
        if i_col == cur {
            n_list = (p - start) as isize;
            break;
        }
        n_list -= (p - start) as isize;
        start = p;
        if n_list <= 0 {
            break;
        }
        p = start + 1;
        let (v, k) = get_varint32(list, p);
        p += k;
        cur = v;
    }
    let n_list = n_list.max(0) as usize;
    if zero && end > start + n_list {
        for b in list.iter_mut().take(end).skip(start + n_list) {
            *b = 0;
        }
    }
    (start, n_list)
}

/// `Fts3MultiSegReader`
#[derive(Debug, Default)]
pub(crate) struct MultiSegReader {
    /// `apSegment`
    pub segs: Vec<SegReader>,
    /// `nAdvance`
    pub n_advance: usize,
    /// `pFilter`
    pub filter: Option<SegFilter>,
    /// `iColFilter`
    pub i_col_filter: i32,
    /// `bRestart`
    pub b_restart: bool,
    /// `bLookup`
    pub b_lookup: bool,
    /// `zTerm`: the term of the current row.
    pub term: Vec<u8>,
    /// `aDoclist`: the doclist of the current row (followed by
    /// [`NODE_PADDING`] zeros).
    pub doclist: Vec<u8>,
    /// `nDoclist`
    pub n_doclist: usize,
}

/// What [`W::msr_incr_next`] gives: a docid, its position list (with
/// zeros after it) and the list's size, and where the list is in the node
/// of a reader (its `iIdx` and offset) unless it is a copy; or `None` at
/// the end.
pub(crate) type IncrEntry = Option<(i64, Vec<u8>, usize, Option<(i32, usize)>)>;

impl W<'_> {
    // -----------------------------------------------------------------------
    // Pending terms
    // -----------------------------------------------------------------------

    /// `fts3PendingTermsAddOne`
    fn pending_terms_add_one(&mut self, i_col: i32, i_pos: i32, idx: usize, tok: &[u8]) {
        let docid = self.t.i_prev_docid;
        let hash = &mut self.t.index[idx].pending;
        let mut list = hash.remove(tok);
        if let Some(l) = &list {
            self.t.n_pending_data -= l.n_data() as i32 + tok.len() as i32 + HASH_ELEM_SIZE;
        }
        pending_list_append(&mut list, docid, i64::from(i_col), i64::from(i_pos));
        let l = list.expect("list");
        self.t.n_pending_data += l.n_data() as i32 + tok.len() as i32 + HASH_ELEM_SIZE;
        self.t.index[idx].pending.insert(tok.to_vec(), l);
    }

    /// `fts3PendingTermsAdd`: tokenize `text` and add its terms to the
    /// pending terms (`i_col` -1 for a delete marker).
    pub(crate) fn pending_terms_add(
        &mut self,
        i_langid: i32,
        text: Option<&[u8]>,
        i_col: i32,
        n_word: &mut u32,
    ) -> R<()> {
        let Some(text) = text else {
            *n_word = 0;
            return Ok(());
        };
        // (C passes the length -1: the text up to a NUL.)
        let text = &text[..text.iter().position(|&c| c == 0).unwrap_or(text.len())];
        let mut toks: Vec<(Vec<u8>, i32)> = Vec::new();
        let mut err = None;
        let mut n_w = 0i32;
        {
            let t = &*self.t;
            let mut c = open_tokenizer(&*t.module, &*t.tokenizer, i_langid, text)?;
            loop {
                match c.next() {
                    Ok(Some(tk)) => {
                        if tk.pos >= n_w {
                            n_w = tk.pos + 1;
                        }
                        if tk.pos < 0 || tk.text.is_empty() {
                            err = Some(ErrorCode::ERROR);
                            break;
                        }
                        toks.push((tk.text.to_vec(), tk.pos));
                    }
                    Ok(None) => break,
                    Err(e) => {
                        err = Some(e);
                        break;
                    }
                }
            }
        }
        for (tok, pos) in &toks {
            self.pending_terms_add_one(i_col, *pos, 0, tok);
            for i in 1..self.t.index.len() {
                let np = self.t.index[i].n_prefix as usize;
                if tok.len() < np {
                    continue;
                }
                self.pending_terms_add_one(i_col, *pos, i, &tok[..np]);
            }
        }
        *n_word = n_word.wrapping_add(n_w as u32);
        match err {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    /// `fts3PendingTermsDocid`
    pub(crate) fn pending_terms_docid(
        &mut self,
        b_delete: bool,
        i_langid: i32,
        docid: i64,
    ) -> R<()> {
        let t = &*self.t;
        if docid < t.i_prev_docid
            || (docid == t.i_prev_docid && !t.b_prev_delete)
            || t.i_prev_langid != i_langid
            || t.n_pending_data > t.n_max_pending_data
        {
            self.pending_terms_flush()?;
        }
        self.t.i_prev_docid = docid;
        self.t.i_prev_langid = i_langid;
        self.t.b_prev_delete = b_delete;
        Ok(())
    }

    /// `fts3InsertTerms`
    fn insert_terms(&mut self, i_langid: i32, vals: &mut [Mem], sz: &mut [u32]) -> R<()> {
        let n_col = self.t.cols.len();
        for (i_col, v) in vals[2..n_col + 2].iter_mut().enumerate() {
            if !self.t.not_indexed[i_col] {
                let text = v.value_text(Encoding::Utf8).map(<[u8]>::to_vec);
                self.pending_terms_add(i_langid, text.as_deref(), i_col as i32, &mut sz[i_col])?;
                sz[n_col] = sz[n_col].wrapping_add(v.value_bytes(Encoding::Utf8) as u32);
            }
        }
        Ok(())
    }

    /// `fts3InsertData`: write the row to `%_content`; its docid.
    fn insert_data(&mut self, vals: &mut [Mem]) -> R<i64> {
        let n_col = self.t.cols.len();
        if self.t.content_tbl.is_some() {
            let mut rowid = &vals[n_col + 3];
            if rowid.value_type() == datatype::NULL {
                rowid = &vals[1];
            }
            if rowid.value_type() != datatype::INTEGER {
                return Err(ErrorCode::CONSTRAINT);
            }
            return Ok(rowid.int_value());
        }
        let has_langid = self.t.languageid.is_some();
        let langid = vals[n_col + 4].int_value() as i32;
        let docid_null = vals[3 + n_col].value_type() == datatype::NULL;
        let conflict =
            vals[0].value_type() == datatype::NULL && vals[1].value_type() != datatype::NULL;
        let docid = vals[3 + n_col].clone();
        self.with_stmt(SQL_CONTENT_INSERT, Some(&vals[1..]), |st, w| {
            if has_langid {
                ok(st.bind_int(w.db, n_col as i32 + 2, langid))?;
            }
            if !docid_null {
                if conflict {
                    // A rowid/docid conflict.
                    return Err(ErrorCode::ERROR);
                }
                ok(st.bind_value(w.db, 1, &docid))?;
            }
            step(st, w.db);
            ok(st.reset(w.db))?;
            Ok(w.db.last_insert_rowid())
        })
    }

    /// `fts3DeleteAll`
    fn delete_all(&mut self, b_content: bool) -> R<()> {
        self.pending_terms_clear();
        let mut rc = ErrorCode::OK;
        if b_content {
            self.sql_exec(&mut rc, SQL_DELETE_ALL_CONTENT, None);
        }
        self.sql_exec(&mut rc, SQL_DELETE_ALL_SEGMENTS, None);
        self.sql_exec(&mut rc, SQL_DELETE_ALL_SEGDIR, None);
        if self.t.b_has_docsize {
            self.sql_exec(&mut rc, SQL_DELETE_ALL_DOCSIZE, None);
        }
        if self.t.b_has_stat != 0 {
            self.sql_exec(&mut rc, SQL_DELETE_ALL_STAT, None);
        }
        ok(rc)
    }

    /// `sqlite3Fts3PendingTermsClear`
    pub(crate) fn pending_terms_clear(&mut self) {
        for ix in &mut self.t.index {
            ix.pending.clear();
        }
        self.t.n_pending_data = 0;
    }

    /// `fts3DeleteTerms`: add delete markers for the terms of row `rowid`;
    /// whether the row exists.
    fn delete_terms(&mut self, rowid: &Mem, sz: &mut [u32]) -> R<bool> {
        let vals = [rowid.clone()];
        self.with_stmt(SQL_SELECT_CONTENT_BY_ROWID, Some(&vals), |st, w| {
            let mut found = false;
            if step(st, w.db) == ErrorCode::ROW {
                let i_langid = langid_from_select(w.t, st, w.db);
                let docid = st.column_int64(w.db, 0);
                let mut r = w.pending_terms_docid(true, i_langid, docid);
                let n_col = w.t.cols.len();
                let mut i = 1;
                while r.is_ok() && i <= n_col {
                    let i_col = i - 1;
                    if !w.t.not_indexed[i_col] {
                        let (z, n) = column_text(st, w, i as i32);
                        r = w.pending_terms_add(i_langid, z.as_deref(), -1, &mut sz[i_col]);
                        sz[n_col] = sz[n_col].wrapping_add(n as u32);
                    }
                    i += 1;
                }
                if let Err(e) = r {
                    st.reset(w.db);
                    return Err(e);
                }
                found = true;
            }
            ok(st.reset(w.db))?;
            Ok(found)
        })
    }

    /// `fts3AllocateSegdirIdx`
    fn allocate_segdir_idx(&mut self, i_langid: i32, i_index: i32, i_level: i32) -> R<i32> {
        let lvl = absolute_level(self.t, i_langid, i_index, i_level);
        let i_next = self.with_stmt(SQL_NEXT_SEGMENT_INDEX, None, |st, w| {
            st.bind_int64(w.db, 1, lvl);
            let mut n = 0;
            if step(st, w.db) == ErrorCode::ROW {
                n = st.column_int(w.db, 0);
            }
            ok(st.reset(w.db))?;
            Ok(n)
        })?;
        if i_next >= self.merge_count() {
            self.segment_merge(i_langid, i_index, i_level)?;
            Ok(0)
        } else {
            Ok(i_next)
        }
    }

    /// `sqlite3Fts3ReadBlock`: block `i_blockid` of `%_segments` (its
    /// size only, if `want_data` is false).
    pub(crate) fn read_block(&mut self, i_blockid: i64, want_data: bool) -> R<(Vec<u8>, usize)> {
        let rc = if let Some(b) = self.t.segments.as_mut() {
            b.reopen(self.db, i_blockid)
        } else {
            let tbl = format!("{}_segments", String::from_utf8_lossy(&self.t.name));
            let zdb = String::from_utf8_lossy(&self.t.db_name).into_owned();
            match self
                .db
                .blob_open(Some(&zdb), &tbl, "block", i_blockid, false)
            {
                Ok(b) => {
                    self.t.segments = Some(b);
                    ErrorCode::OK
                }
                Err(e) => e,
            }
        };
        if rc == ErrorCode::OK {
            let b = self.t.segments.as_mut().expect("blob");
            let n = b.bytes().max(0) as usize;
            if want_data {
                let mut buf = vec![0u8; n];
                let rc = b.read(self.db, &mut buf, 0);
                if rc != ErrorCode::OK {
                    return Err(rc);
                }
                return Ok((buf, n));
            }
            Ok((Vec::new(), n))
        } else if rc == ErrorCode::ERROR {
            Err(ErrorCode::CORRUPT_VTAB)
        } else {
            Err(rc)
        }
    }

    /// `sqlite3Fts3SegmentsClose`
    pub(crate) fn segments_close(&mut self) {
        if let Some(b) = self.t.segments.take() {
            b.close(self.db);
        }
    }

    /// `fts3SegReaderNext`
    fn seg_reader_next(&mut self, r: &mut SegReader) -> R<()> {
        let n_node = r.node().len();
        let p_next = match r.doclist {
            None => r.node.as_ref().map(|_| 0usize),
            Some(d) => Some(d + r.n_doclist),
        };
        let mut p_next = match p_next {
            Some(p) if r.node.is_some() && p < n_node => p,
            _ => {
                if let Some((elems, next)) = r.pending.as_mut() {
                    r.node = None;
                    if let Some((term, data)) = elems.get(*next) {
                        r.term.clone_from(term);
                        let mut copy = data.clone();
                        copy.push(0);
                        r.n_doclist = copy.len();
                        r.node = Some(copy);
                        r.doclist = Some(0);
                        *next += 1;
                    } else {
                        r.doclist = None;
                    }
                    return Ok(());
                }
                r.set_eof();
                r.doclist = None;
                if r.i_current_block >= r.i_leaf_end_block {
                    return Ok(());
                }
                r.i_current_block += 1;
                let (buf, _) = self.read_block(r.i_current_block, true)?;
                r.node = Some(buf);
                0
            }
        };
        let node = r.node.as_deref().unwrap_or(&[]);
        let n_node = node.len();
        let (n_prefix, k) = get_varint32(node, p_next);
        p_next += k;
        let (n_suffix, k) = get_varint32(node, p_next);
        p_next += k;
        if n_suffix <= 0
            || (n_node as isize - p_next as isize) < n_suffix as isize
            || n_prefix as usize > r.term.len()
            || n_prefix < 0
        {
            return Err(ErrorCode::CORRUPT_VTAB);
        }
        let (n_prefix, n_suffix) = (n_prefix as usize, n_suffix as usize);
        r.term.truncate(n_prefix);
        r.term.extend_from_slice(&node[p_next..p_next + n_suffix]);
        p_next += n_suffix;
        let (nd, k) = get_varint32(node, p_next);
        p_next += k;
        r.doclist = Some(p_next);
        r.offset_list = None;
        if nd <= 0
            || nd as usize > n_node.saturating_sub(p_next)
            || rd(node, p_next + nd as usize - 1) != 0
        {
            r.n_doclist = nd.max(0) as usize;
            return Err(ErrorCode::CORRUPT_VTAB);
        }
        r.n_doclist = nd as usize;
        Ok(())
    }

    /// `fts3SegReaderFirstDocid`
    fn seg_reader_first_docid(&mut self, r: &mut SegReader) {
        let d = r.doclist.unwrap_or(0);
        if self.t.b_desc_idx && r.is_pending() {
            let mut eof = false;
            r.docid = 0;
            r.n_offset_list = 0;
            let mut it = None;
            let dl = r.doclist_bytes().to_vec();
            super::doclist::doclist_prev(
                false,
                &dl,
                dl.len(),
                &mut it,
                &mut r.docid,
                &mut r.n_offset_list,
                &mut eof,
            );
            r.offset_list = it.map(|o| d + o);
        } else {
            let (v, n) = get_varint(r.node(), d);
            r.docid = v;
            r.offset_list = Some(d + n);
        }
    }

    /// `fts3SegReaderNextDocid`: advance to the next docid; the position
    /// list of the current one (offset in the node and size).
    fn seg_reader_next_docid(&mut self, r: &mut SegReader) -> (usize, usize) {
        let p0 = r.offset_list.unwrap_or(0);
        let d = r.doclist.unwrap_or(0);
        if self.t.b_desc_idx && r.is_pending() {
            let out = (p0, r.n_offset_list.saturating_sub(1));
            let mut eof = false;
            let dl = r.doclist_bytes().to_vec();
            let mut it = Some(p0 - d);
            super::doclist::doclist_prev(
                false,
                &dl,
                dl.len(),
                &mut it,
                &mut r.docid,
                &mut r.n_offset_list,
                &mut eof,
            );
            r.offset_list = if eof { None } else { it.map(|o| d + o) };
            out
        } else {
            let node = r.node.as_deref().unwrap_or(&[]);
            let end = d + r.n_doclist;
            let mut p = p0;
            let mut c = 0u8;
            while rd(node, p) | c != 0 {
                c = rd(node, p) & 0x80;
                p += 1;
            }
            p += 1;
            let out = (p0, p - p0 - 1);
            while p < end && rd(node, p) == 0 {
                p += 1;
            }
            if p >= end {
                r.offset_list = None;
            } else {
                let (delta, n) = get_varint_u(node, p);
                r.offset_list = Some(p + n);
                r.docid = if self.t.b_desc_idx {
                    (r.docid as u64).wrapping_sub(delta) as i64
                } else {
                    (r.docid as u64).wrapping_add(delta) as i64
                };
            }
            out
        }
    }

    /// `sqlite3Fts3SegReaderPending`: a reader on the pending terms of
    /// index `i_index` that are `term`, or start with it with `prefix`.
    pub(crate) fn seg_reader_pending(
        &self,
        i_index: usize,
        term: &[u8],
        prefix: bool,
    ) -> Option<SegReader> {
        let hash = &self.t.index[i_index].pending;
        let mut elems: Vec<TermDoclist> = Vec::new();
        if prefix {
            for (k, v) in hash {
                if term.is_empty() || (k.len() >= term.len() && k.starts_with(term)) {
                    elems.push((k.clone(), v.data.clone()));
                }
            }
            elems.sort_by(|a, b| a.0.cmp(&b.0));
        } else if let Some(v) = hash.get(term) {
            elems.push((term.to_vec(), v.data.clone()));
        }
        if elems.is_empty() {
            return None;
        }
        Some(SegReader {
            i_idx: 0x7FFF_FFFF,
            pending: Some((elems, 0)),
            ..Default::default()
        })
    }

    /// `fts3WriteSegment`: write block `i_block` (`None`: a NULL block).
    fn write_segment(&mut self, i_block: i64, data: Option<&[u8]>) -> R<()> {
        self.with_stmt(SQL_INSERT_SEGMENTS, None, |st, w| {
            st.bind_int64(w.db, 1, i_block);
            match data {
                Some(d) => st.bind_blob(w.db, 2, d),
                None => st.bind_null(w.db, 2),
            };
            step(st, w.db);
            let rc = st.reset(w.db);
            st.bind_null(w.db, 2);
            ok(rc)
        })
    }

    /// `sqlite3Fts3MaxLevel`
    pub(crate) fn max_level(&mut self) -> R<i32> {
        self.with_stmt(SQL_SELECT_MXLEVEL, None, |st, w| {
            let mut mx = 0;
            if step(st, w.db) == ErrorCode::ROW {
                mx = st.column_int(w.db, 0);
            }
            ok(st.reset(w.db))?;
            Ok(mx)
        })
    }

    /// `fts3WriteSegdir`
    #[allow(clippy::too_many_arguments)]
    fn write_segdir(
        &mut self,
        i_level: i64,
        i_idx: i32,
        i_start_block: i64,
        i_leaf_end_block: i64,
        i_end_block: i64,
        n_leaf_data: i64,
        root: &[u8],
    ) -> R<()> {
        self.with_stmt(SQL_INSERT_SEGDIR, None, |st, w| {
            st.bind_int64(w.db, 1, i_level);
            st.bind_int(w.db, 2, i_idx);
            st.bind_int64(w.db, 3, i_start_block);
            st.bind_int64(w.db, 4, i_leaf_end_block);
            if n_leaf_data == 0 {
                st.bind_int64(w.db, 5, i_end_block);
            } else {
                let z = format!("{i_end_block} {n_leaf_data}");
                st.bind_text(w.db, 5, z.as_bytes());
            }
            st.bind_blob(w.db, 6, root);
            step(st, w.db);
            let rc = st.reset(w.db);
            st.bind_null(w.db, 6);
            ok(rc)
        })
    }
}

/// `fts3PrefixCompress`
fn prefix_compress(prev: &[u8], next: &[u8]) -> usize {
    prev.iter().zip(next).take_while(|(a, b)| a == b).count()
}

impl W<'_> {
    // -----------------------------------------------------------------------
    // Multi-segment readers
    // -----------------------------------------------------------------------

    /// `sqlite3Fts3AllSegdirs`: the statement on the `%_segdir` entries of
    /// a level (or all levels, with `i_level` negative), bound.
    fn all_segdirs(&mut self, i_langid: i32, i_index: i32, i_level: i32) -> R<(usize, Statement)> {
        if i_level < 0 {
            let lo = absolute_level(self.t, i_langid, i_index, 0);
            let hi = absolute_level(self.t, i_langid, i_index, SEGDIR_MAXLEVEL as i32 - 1);
            let mut st = self.take(SQL_SELECT_LEVEL_RANGE)?;
            st.bind_int64(self.db, 1, lo);
            st.bind_int64(self.db, 2, hi);
            Ok((SQL_SELECT_LEVEL_RANGE, st))
        } else {
            let l = absolute_level(self.t, i_langid, i_index, i_level);
            let mut st = self.take(SQL_SELECT_LEVEL)?;
            st.bind_int64(self.db, 1, l);
            Ok((SQL_SELECT_LEVEL, st))
        }
    }

    /// `fts3SegReaderCursor`: add the segments of a level (or all) to
    /// `csr`, and the pending terms if `i_level` is negative.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn seg_reader_cursor_add(
        &mut self,
        i_langid: i32,
        i_index: i32,
        i_level: i32,
        term: Option<&[u8]>,
        is_prefix: bool,
        is_scan: bool,
        csr: &mut MultiSegReader,
    ) -> R<()> {
        if i_level < 0 && !self.t.index.is_empty() && self.t.i_prev_langid == i_langid {
            if let Some(seg) =
                self.seg_reader_pending(i_index as usize, term.unwrap_or(b""), is_prefix || is_scan)
            {
                csr.segs.push(seg);
            }
        }
        if i_level != SEGCURSOR_PENDING {
            let (e, mut st) = self.all_segdirs(i_langid, i_index, i_level)?;
            let mut r = Ok(());
            loop {
                let s = step(&mut st, self.db);
                if s != ErrorCode::ROW {
                    if s != ErrorCode::DONE {
                        r = Err(s);
                    }
                    break;
                }
                let mut i_start_block = st.column_int64(self.db, 1);
                let mut i_leaves_end_block = st.column_int64(self.db, 2);
                let i_end_block = st.column_int64(self.db, 3);
                let root = st.column_blob(self.db, 4);
                if i_start_block != 0 {
                    if let (Some(t), Some(root)) = (term, root.as_deref()) {
                        let mut leaf2 = i_leaves_end_block;
                        let res = self.select_leaf(
                            t,
                            root,
                            &mut i_start_block,
                            if is_prefix { Some(&mut leaf2) } else { None },
                        );
                        if let Err(e) = res {
                            r = Err(e);
                            break;
                        }
                        if is_prefix {
                            i_leaves_end_block = leaf2;
                        }
                        if !is_prefix && !is_scan {
                            i_leaves_end_block = i_start_block;
                        }
                    }
                }
                match SegReader::new(
                    csr.segs.len() as i32 + 1,
                    !is_prefix && !is_scan,
                    i_start_block,
                    i_leaves_end_block,
                    i_end_block,
                    root.as_deref().unwrap_or(&[]),
                ) {
                    Ok(seg) => csr.segs.push(seg),
                    Err(e) => {
                        r = Err(e);
                        break;
                    }
                }
            }
            let rc2 = st.reset(self.db);
            self.put(e, st);
            r?;
            ok(rc2)?;
        }
        Ok(())
    }

    /// `sqlite3Fts3SegReaderCursor`
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn seg_reader_cursor(
        &mut self,
        i_langid: i32,
        i_index: i32,
        i_level: i32,
        term: Option<&[u8]>,
        is_prefix: bool,
        is_scan: bool,
    ) -> (MultiSegReader, R<()>) {
        let mut csr = MultiSegReader::default();
        let r = self.seg_reader_cursor_add(
            i_langid, i_index, i_level, term, is_prefix, is_scan, &mut csr,
        );
        (csr, r)
    }

    /// `fts3SegReaderStart`
    fn seg_reader_start_term(&mut self, csr: &mut MultiSegReader, term: Option<&[u8]>) -> R<()> {
        let n_seg = csr.segs.len();
        if !csr.b_restart {
            for i in 0..n_seg {
                let mut res = 0;
                let mut seg = std::mem::take(&mut csr.segs[i]);
                let r = loop {
                    if let Err(e) = self.seg_reader_next(&mut seg) {
                        break Err(e);
                    }
                    match term {
                        Some(t) => {
                            res = seg_reader_term_cmp(&seg, t);
                            if res >= 0 {
                                break Ok(());
                            }
                        }
                        None => break Ok(()),
                    }
                };
                if r.is_ok() && seg.b_lookup && res != 0 {
                    seg.set_eof();
                }
                csr.segs[i] = seg;
                r?;
            }
        }
        seg_reader_sort(&mut csr.segs, n_seg, n_seg, seg_reader_cmp);
        Ok(())
    }

    /// `sqlite3Fts3SegReaderStart`
    pub(crate) fn seg_reader_start(
        &mut self,
        csr: &mut MultiSegReader,
        filter: SegFilter,
    ) -> R<()> {
        let term = filter.term.clone();
        csr.filter = Some(filter);
        self.seg_reader_start_term(csr, term.as_deref())
    }

    /// `sqlite3Fts3MsrIncrStart`
    pub(crate) fn msr_incr_start(
        &mut self,
        csr: &mut MultiSegReader,
        i_col: i32,
        term: &[u8],
    ) -> R<()> {
        let cmp: SegCmp = if self.t.b_desc_idx {
            seg_reader_doclist_cmp_rev
        } else {
            seg_reader_doclist_cmp
        };
        self.seg_reader_start_term(csr, Some(term))?;
        let n_segment = csr.segs.len();
        let mut i = 0;
        while i < n_segment {
            let s = &csr.segs[i];
            if s.node.is_none() || seg_reader_term_cmp(s, term) != 0 {
                break;
            }
            i += 1;
        }
        csr.n_advance = i;
        for j in 0..csr.n_advance {
            let mut seg = std::mem::take(&mut csr.segs[j]);
            self.seg_reader_first_docid(&mut seg);
            csr.segs[j] = seg;
        }
        seg_reader_sort(&mut csr.segs, i, i, cmp);
        csr.i_col_filter = i_col;
        Ok(())
    }

    /// `sqlite3Fts3MsrIncrNext`
    pub(crate) fn msr_incr_next(&mut self, csr: &mut MultiSegReader) -> R<IncrEntry> {
        let n_merge = csr.n_advance;
        let cmp: SegCmp = if self.t.b_desc_idx {
            seg_reader_doclist_cmp_rev
        } else {
            seg_reader_doclist_cmp
        };
        if n_merge == 0 {
            return Ok(None);
        }
        loop {
            if csr.segs[0].offset_list.is_none() {
                return Ok(None);
            }
            let docid = csr.segs[0].docid;
            let mut s0 = std::mem::take(&mut csr.segs[0]);
            let (off, n_list) = self.seg_reader_next_docid(&mut s0);
            let src = s0.i_idx;
            csr.segs[0] = s0;
            let mut j = 1;
            while j < n_merge && csr.segs[j].offset_list.is_some() && csr.segs[j].docid == docid {
                let mut sj = std::mem::take(&mut csr.segs[j]);
                self.seg_reader_next_docid(&mut sj);
                csr.segs[j] = sj;
                j += 1;
            }
            seg_reader_sort(&mut csr.segs, n_merge, j, cmp);
            // C copies the list to a buffer if the first reader (after
            // sorting) is on the pending terms; otherwise it works on the
            // list where it is, in the node of its reader, and the zeros
            // the column filter writes (and those fts3EvalNearTrim writes
            // later) stay there.
            let copy = n_list > 0 && csr.segs[0].is_pending();
            let seg = csr
                .segs
                .iter_mut()
                .find(|s| s.i_idx == src)
                .expect("reader");
            let (mut start, mut n) = (0usize, n_list);
            let list = if copy {
                let node = seg.node();
                let mut list: Vec<u8> = (off..off + n_list + 1).map(|i| rd(node, i)).collect();
                list.resize(n_list + 1 + NODE_PADDING, 0);
                if csr.i_col_filter >= 0 {
                    let r = column_filter(csr.i_col_filter, true, &mut list, n_list);
                    start = r.0;
                    n = r.1;
                }
                list[start..].to_vec()
            } else {
                if csr.i_col_filter >= 0 {
                    if let Some(node) = seg.node.as_mut() {
                        let o = off.min(node.len());
                        let r = column_filter(csr.i_col_filter, true, &mut node[o..], n_list);
                        start = r.0;
                        n = r.1;
                    }
                }
                let node = seg.node();
                let mut l: Vec<u8> = node[(off + start).min(node.len())..].to_vec();
                l.resize(l.len() + NODE_PADDING, 0);
                l
            };
            if n > 0 {
                let loc = (!copy).then_some((src, off + start));
                return Ok(Some((docid, list, n, loc)));
            }
        }
    }

    /// `sqlite3Fts3SegReaderStep`: the next term and its (merged)
    /// doclist, in `csr.term` and `csr.doclist`; false at the end.
    pub(crate) fn seg_reader_step(&mut self, csr: &mut MultiSegReader) -> R<bool> {
        let filter = csr.filter.clone().unwrap_or_default();
        let is_ignore_empty = filter.flags & SEGMENT_IGNORE_EMPTY != 0;
        let is_require_pos = filter.flags & SEGMENT_REQUIRE_POS != 0;
        let is_col_filter = filter.flags & SEGMENT_COLUMN_FILTER != 0;
        let is_prefix = filter.flags & SEGMENT_PREFIX != 0;
        let is_scan = filter.flags & SEGMENT_SCAN != 0;
        let is_first = filter.flags & SEGMENT_FIRST != 0;
        let n_segment = csr.segs.len();
        let desc = self.t.b_desc_idx;
        let cmp: SegCmp = if desc {
            seg_reader_doclist_cmp_rev
        } else {
            seg_reader_doclist_cmp
        };
        if n_segment == 0 {
            return Ok(false);
        }
        loop {
            for i in 0..csr.n_advance {
                let mut seg = std::mem::take(&mut csr.segs[i]);
                let r = if seg.b_lookup {
                    seg.set_eof();
                    Ok(())
                } else {
                    self.seg_reader_next(&mut seg)
                };
                csr.segs[i] = seg;
                r?;
            }
            seg_reader_sort(&mut csr.segs, n_segment, csr.n_advance, seg_reader_cmp);
            csr.n_advance = 0;
            if csr.segs[0].node.is_none() {
                return Ok(false);
            }
            csr.term.clone_from(&csr.segs[0].term);
            if let Some(ft) = &filter.term {
                if !is_scan
                    && (csr.term.len() < ft.len()
                        || (!is_prefix && csr.term.len() > ft.len())
                        || csr.term[..ft.len()] != ft[..])
                {
                    return Ok(false);
                }
            }
            let mut n_merge = 1;
            while n_merge < n_segment
                && csr.segs[n_merge].node.is_some()
                && csr.segs[n_merge].term == csr.term
            {
                n_merge += 1;
            }
            let mut found = false;
            if n_merge == 1 && !is_ignore_empty && !is_first && (!desc || !csr.segs[0].is_pending())
            {
                let d = csr.segs[0].doclist_bytes();
                csr.n_doclist = csr.segs[0].n_doclist;
                csr.doclist.clear();
                csr.doclist.extend_from_slice(d);
                csr.doclist.resize(csr.n_doclist + NODE_PADDING, 0);
                found = true;
            } else {
                let mut out: Vec<u8> = Vec::new();
                let mut i_prev = 0i64;
                for i in 0..n_merge {
                    let mut seg = std::mem::take(&mut csr.segs[i]);
                    self.seg_reader_first_docid(&mut seg);
                    csr.segs[i] = seg;
                }
                seg_reader_sort(&mut csr.segs, n_merge, n_merge, cmp);
                while csr.segs[0].offset_list.is_some() {
                    let docid = csr.segs[0].docid;
                    let mut s0 = std::mem::take(&mut csr.segs[0]);
                    let (off, n_list) = self.seg_reader_next_docid(&mut s0);
                    // (The rest of the node: a corrupt list may be read
                    // past its end.)
                    let mut list: Vec<u8> = {
                        let node = s0.node();
                        let mut l = node[off.min(node.len())..].to_vec();
                        l.resize(l.len().max(n_list + 1) + NODE_PADDING, 0);
                        l
                    };
                    csr.segs[0] = s0;
                    let mut j = 1;
                    while j < n_merge
                        && csr.segs[j].offset_list.is_some()
                        && csr.segs[j].docid == docid
                    {
                        let mut sj = std::mem::take(&mut csr.segs[j]);
                        self.seg_reader_next_docid(&mut sj);
                        csr.segs[j] = sj;
                        j += 1;
                    }
                    let (mut ls, mut ln) = (0usize, n_list);
                    if is_col_filter {
                        let r = column_filter(filter.i_col, false, &mut list, n_list);
                        ls = r.0;
                        ln = r.1;
                    }
                    if !is_ignore_empty || ln > 0 {
                        let delta = if desc && !out.is_empty() {
                            if i_prev <= docid {
                                return Err(ErrorCode::CORRUPT_VTAB);
                            }
                            (i_prev as u64).wrapping_sub(docid as u64) as i64
                        } else {
                            if !out.is_empty() && i_prev >= docid {
                                return Err(ErrorCode::CORRUPT_VTAB);
                            }
                            (docid as u64).wrapping_sub(i_prev as u64) as i64
                        };
                        if is_first {
                            let n0 = out.len();
                            first_filter(delta, &list[ls..], ln, &mut out);
                            if out.len() > n0 {
                                i_prev = docid;
                            }
                        } else {
                            put_varint(&mut out, delta);
                            i_prev = docid;
                            if is_require_pos {
                                out.extend_from_slice(&list[ls..ls + ln]);
                                out.push(0);
                            }
                        }
                    }
                    seg_reader_sort(&mut csr.segs, n_merge, j, cmp);
                }
                if !out.is_empty() {
                    csr.n_doclist = out.len();
                    out.resize(out.len() + NODE_PADDING, 0);
                    csr.doclist = out;
                    found = true;
                }
            }
            csr.n_advance = n_merge;
            if found {
                return Ok(true);
            }
        }
    }

    /// `sqlite3Fts3MsrIncrRestart`
    pub(crate) fn msr_incr_restart(csr: &mut MultiSegReader) {
        csr.n_advance = 0;
        csr.b_restart = true;
        for s in &mut csr.segs {
            s.offset_list = None;
            s.n_offset_list = 0;
            s.docid = 0;
        }
    }

    /// `sqlite3Fts3MsrOvfl`: the overflow pages the doclists of `csr`
    /// take.
    pub(crate) fn msr_ovfl(&mut self, csr: &MultiSegReader) -> R<i32> {
        let mut n_ovfl = 0;
        let pgsz = self.t.n_pgsz;
        for s in &csr.segs {
            if !s.is_pending() && !s.root_only {
                let mut jj = s.i_start_block;
                while jj <= s.i_leaf_end_block {
                    let (_, n_blob) = self.read_block(jj, false)?;
                    let n_blob = n_blob as i32;
                    if n_blob + 35 > pgsz {
                        n_ovfl += (n_blob + 34) / pgsz;
                    }
                    jj += 1;
                }
            }
        }
        Ok(n_ovfl)
    }

    // -----------------------------------------------------------------------
    // Interior nodes on lookup (fts3.c)
    // -----------------------------------------------------------------------

    /// `fts3SelectLeaf`: the leaf (or leaves, for a prefix) that may hold
    /// `term`, from the interior node `node`.
    pub(crate) fn select_leaf(
        &mut self,
        term: &[u8],
        node: &[u8],
        leaf: &mut i64,
        leaf2: Option<&mut i64>,
    ) -> R<()> {
        self.select_leaf_opt(term, node, Some(leaf), leaf2)
    }

    fn select_leaf_opt(
        &mut self,
        term: &[u8],
        node: &[u8],
        mut leaf: Option<&mut i64>,
        mut leaf2: Option<&mut i64>,
    ) -> R<()> {
        let (i_height, _) = get_varint32(node, 0);
        if i_height > MAX_BTREE_HEIGHT {
            return Err(ErrorCode::CORRUPT_VTAB);
        }
        scan_interior_node(term, node, leaf.as_deref_mut(), leaf2.as_deref_mut())?;
        if i_height > 1 {
            if let (Some(l1), Some(l2)) = (leaf.as_deref_mut(), leaf2.as_deref_mut()) {
                if *l1 != *l2 {
                    let (blob, _) = self.read_block(*l1, true)?;
                    self.select_leaf_opt(term, &blob, Some(l1), None)?;
                    leaf = None;
                }
            }
            let blk = match (&leaf, &leaf2) {
                (Some(l), _) => **l,
                (None, Some(l)) => **l,
                _ => 0,
            };
            let (blob, _) = self.read_block(blk, true)?;
            let (h, _) = get_varint32(&blob, 0);
            if h >= i_height {
                return Err(ErrorCode::CORRUPT_VTAB);
            }
            self.select_leaf_opt(term, &blob, leaf, leaf2)?;
        }
        Ok(())
    }
}

/// `fts3ScanInteriorNode`
fn scan_interior_node(
    term: &[u8],
    node: &[u8],
    mut first: Option<&mut i64>,
    mut last: Option<&mut i64>,
) -> R<()> {
    let n_node = node.len();
    let mut p = 0usize;
    let mut buf: Vec<u8> = Vec::new();
    let mut is_first = true;
    let (_, k) = get_varint_u(node, p);
    p += k;
    let (mut i_child, k) = get_varint_u(node, p);
    p += k;
    if p > n_node {
        return Err(ErrorCode::CORRUPT_VTAB);
    }
    while p < n_node && (first.is_some() || last.is_some()) {
        let mut n_prefix = 0i32;
        if !is_first {
            let (v, k) = get_varint32(node, p);
            p += k;
            n_prefix = v;
            if n_prefix as usize > buf.len() {
                return Err(ErrorCode::CORRUPT_VTAB);
            }
        }
        is_first = false;
        let (n_suffix, k) = get_varint32(node, p);
        p += k;
        if n_prefix as isize > p as isize
            || n_suffix as isize > n_node as isize - p as isize
            || n_suffix == 0
        {
            return Err(ErrorCode::CORRUPT_VTAB);
        }
        buf.truncate(n_prefix as usize);
        buf.extend_from_slice(&node[p..p + n_suffix as usize]);
        p += n_suffix as usize;
        let n = buf.len().min(term.len());
        let cmp = memcmp(&term[..n], &buf[..n]);
        if first.is_some() && (cmp < 0 || (cmp == 0 && buf.len() > term.len())) {
            if let Some(f) = first.take() {
                *f = i_child as i64;
            }
        }
        if last.is_some() && cmp < 0 {
            if let Some(l) = last.take() {
                *l = i_child as i64;
            }
        }
        i_child = i_child.wrapping_add(1);
    }
    if let Some(f) = first {
        *f = i_child as i64;
    }
    if let Some(l) = last {
        *l = i_child as i64;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Segment writers (fts3SegWriter*)
// ---------------------------------------------------------------------------

/// `SegmentNode`: an interior node being built, in an arena.
#[derive(Debug, Default)]
struct SegNode {
    parent: Option<usize>,
    right: Option<usize>,
    leftmost: usize,
    n_entry: i32,
    /// `zTerm` (`None` until the first term)
    term: Option<Vec<u8>>,
    /// `aData`, from byte 0 (the first `1 + VARINT_MAX` bytes are
    /// reserved for the height and left-child pointer).
    data: Vec<u8>,
}

/// `SegmentWriter`
#[derive(Debug, Default)]
struct SegWriter {
    nodes: Vec<SegNode>,
    tree: Option<usize>,
    i_first: i64,
    i_free: i64,
    term: Vec<u8>,
    data: Vec<u8>,
    n_leaf_data: i64,
}

impl W<'_> {
    /// `fts3NodeAddTerm`: add `term` to the interior node `*tree` (a new
    /// node, and new parents, as need be).
    fn node_add_term(
        &mut self,
        sw: &mut SegWriter,
        tree: &mut Option<usize>,
        term: &[u8],
    ) -> R<()> {
        let node_size = self.t.n_node_size as usize;
        if let Some(ti) = *tree {
            let n = &mut sw.nodes[ti];
            let n_prefix = prefix_compress(n.term.as_deref().unwrap_or(&[]), term);
            let n_suffix = term.len() as isize - n_prefix as isize;
            if n_suffix <= 0 {
                return Err(ErrorCode::CORRUPT_VTAB);
            }
            let n_suffix = n_suffix as usize;
            let n_req =
                n.data.len() + varint_len(n_prefix as u64) + varint_len(n_suffix as u64) + n_suffix;
            if n_req <= node_size || n.term.is_none() {
                if n.term.is_some() {
                    put_varint(&mut n.data, n_prefix as i64);
                }
                put_varint(&mut n.data, n_suffix as i64);
                n.data.extend_from_slice(&term[n_prefix..]);
                n.n_entry += 1;
                n.term = Some(term.to_vec());
                return Ok(());
            }
        }
        let new_i = sw.nodes.len();
        sw.nodes.push(SegNode {
            data: vec![0u8; 1 + VARINT_MAX],
            leftmost: new_i,
            ..Default::default()
        });
        let r = if let Some(ti) = *tree {
            let mut parent = sw.nodes[ti].parent;
            let r = self.node_add_term(sw, &mut parent, term);
            if sw.nodes[ti].parent.is_none() {
                sw.nodes[ti].parent = parent;
            }
            sw.nodes[ti].right = Some(new_i);
            sw.nodes[new_i].leftmost = sw.nodes[ti].leftmost;
            sw.nodes[new_i].parent = parent;
            r
        } else {
            let mut t = Some(new_i);
            self.node_add_term(sw, &mut t, term)
        };
        *tree = Some(new_i);
        r
    }

    /// `fts3NodeWrite`: write the interior nodes at `tree`'s level and up;
    /// (the last block id written, the root node).
    fn node_write(
        &mut self,
        sw: &mut SegWriter,
        tree: usize,
        i_height: i32,
        i_leaf: i64,
        i_free: i64,
    ) -> R<(i64, Vec<u8>)> {
        match sw.nodes[tree].parent {
            None => {
                let n_start = tree_finish_node(&mut sw.nodes[tree], i_height, i_leaf);
                Ok((i_free - 1, sw.nodes[tree].data[n_start..].to_vec()))
            }
            Some(parent) => {
                let mut i_next_free = i_free;
                let mut i_next_leaf = i_leaf;
                let mut it = Some(sw.nodes[tree].leftmost);
                while let Some(i) = it {
                    let n_start = tree_finish_node(&mut sw.nodes[i], i_height, i_next_leaf);
                    let d = sw.nodes[i].data[n_start..].to_vec();
                    self.write_segment(i_next_free, Some(&d))?;
                    i_next_free += 1;
                    i_next_leaf += i64::from(sw.nodes[i].n_entry) + 1;
                    it = sw.nodes[i].right;
                }
                self.node_write(sw, parent, i_height + 1, i_free, i_next_free)
            }
        }
    }

    /// `fts3SegWriterAdd`
    fn seg_writer_add(&mut self, sw: &mut Option<SegWriter>, term: &[u8], doclist: &[u8]) -> R<()> {
        if sw.is_none() {
            let mut w = SegWriter::default();
            let free = self.with_stmt(SQL_NEXT_SEGMENTS_ID, None, |st, w2| {
                let mut v = None;
                if step(st, w2.db) == ErrorCode::ROW {
                    v = Some(st.column_int64(w2.db, 0));
                }
                ok(st.reset(w2.db))?;
                Ok(v)
            });
            match free {
                Ok(v) => {
                    if let Some(v) = v {
                        w.i_free = v;
                        w.i_first = v;
                    }
                    *sw = Some(w);
                }
                Err(e) => {
                    *sw = Some(w);
                    return Err(e);
                }
            }
        }
        let mut wr = sw.take().expect("writer");
        let r = self.seg_writer_add_inner(&mut wr, term, doclist);
        *sw = Some(wr);
        r
    }

    fn seg_writer_add_inner(&mut self, wr: &mut SegWriter, term: &[u8], doclist: &[u8]) -> R<()> {
        let node_size = self.t.n_node_size as i64;
        let n_term = term.len();
        let n_doclist = doclist.len();
        let mut n_prefix = prefix_compress(&wr.term, term);
        let mut n_suffix = n_term as isize - n_prefix as isize;
        if n_suffix <= 0 {
            return Err(ErrorCode::CORRUPT_VTAB);
        }
        let mut n_req = (varint_len(n_prefix as u64)
            + varint_len(n_suffix as u64)
            + n_suffix as usize
            + varint_len(n_doclist as u64)
            + n_doclist) as i64;
        if !wr.data.is_empty() && wr.data.len() as i64 + n_req > node_size {
            if wr.i_free == i64::MAX {
                return Err(ErrorCode::CORRUPT_VTAB);
            }
            let blk = wr.i_free;
            wr.i_free += 1;
            let d = std::mem::take(&mut wr.data);
            self.write_segment(blk, Some(&d))?;
            self.t.n_leaf_add = self.t.n_leaf_add.wrapping_add(1);
            let mut tree = wr.tree;
            let r = {
                let mut tmp = std::mem::take(wr);
                let r = self.node_add_term(&mut tmp, &mut tree, &term[..n_prefix + 1]);
                *wr = tmp;
                r
            };
            wr.tree = tree;
            r?;
            wr.term.clear();
            n_prefix = 0;
            n_suffix = n_term as isize;
            n_req =
                (1 + varint_len(n_term as u64) + n_term + varint_len(n_doclist as u64) + n_doclist)
                    as i64;
        }
        wr.n_leaf_data += n_req;
        put_varint(&mut wr.data, n_prefix as i64);
        put_varint(&mut wr.data, n_suffix as i64);
        wr.data.extend_from_slice(&term[n_prefix..]);
        put_varint(&mut wr.data, n_doclist as i64);
        wr.data.extend_from_slice(doclist);
        wr.term = term.to_vec();
        Ok(())
    }

    /// `fts3SegWriterFlush`
    fn seg_writer_flush(&mut self, wr: &mut SegWriter, i_level: i64, i_idx: i32) -> R<()> {
        let r = if let Some(tree) = wr.tree {
            let i_last_leaf = wr.i_free;
            wr.i_free += 1;
            let d = std::mem::take(&mut wr.data);
            let mut r = self.write_segment(i_last_leaf, Some(&d));
            let mut root = (0i64, Vec::new());
            if r.is_ok() {
                match self.node_write(wr, tree, 1, wr.i_first, wr.i_free) {
                    Ok(x) => root = x,
                    Err(e) => r = Err(e),
                }
            }
            if r.is_ok() {
                r = self.write_segdir(
                    i_level,
                    i_idx,
                    wr.i_first,
                    i_last_leaf,
                    root.0,
                    wr.n_leaf_data,
                    &root.1,
                );
            }
            r
        } else {
            let d = wr.data.clone();
            self.write_segdir(i_level, i_idx, 0, 0, 0, wr.n_leaf_data, &d)
        };
        self.t.n_leaf_add = self.t.n_leaf_add.wrapping_add(1);
        r
    }

    /// `fts3IsEmpty`
    fn is_empty(&mut self, rowid: &Mem) -> R<bool> {
        if self.t.content_tbl.is_some() {
            return Ok(false);
        }
        let vals = [rowid.clone()];
        self.with_stmt(SQL_IS_EMPTY, Some(&vals), |st, w| {
            let mut e = false;
            if step(st, w.db) == ErrorCode::ROW {
                e = st.column_int(w.db, 0) != 0;
            }
            ok(st.reset(w.db))?;
            Ok(e)
        })
    }

    /// `fts3SegmentMaxLevel`
    fn segment_max_level(&mut self, i_langid: i32, i_index: i32) -> R<i64> {
        let lo = absolute_level(self.t, i_langid, i_index, 0);
        let hi = absolute_level(self.t, i_langid, i_index, SEGDIR_MAXLEVEL as i32 - 1);
        self.with_stmt(SQL_SELECT_SEGDIR_MAX_LEVEL, None, |st, w| {
            st.bind_int64(w.db, 1, lo);
            st.bind_int64(w.db, 2, hi);
            let mut mx = 0;
            if step(st, w.db) == ErrorCode::ROW {
                mx = st.column_int64(w.db, 0);
            }
            ok(st.reset(w.db))?;
            Ok(mx)
        })
    }

    /// `fts3SegmentIsMaxLevel`
    fn segment_is_max_level(&mut self, i_abs_level: i64) -> R<bool> {
        let hi = (((i_abs_level as u64) / SEGDIR_MAXLEVEL as u64) + 1) as i64 * SEGDIR_MAXLEVEL;
        self.with_stmt(SQL_SELECT_SEGDIR_MAX_LEVEL, None, |st, w| {
            st.bind_int64(w.db, 1, i_abs_level + 1);
            st.bind_int64(w.db, 2, hi);
            let mut b = false;
            if step(st, w.db) == ErrorCode::ROW {
                b = st.column_type(w.db, 0) == datatype::NULL;
            }
            ok(st.reset(w.db))?;
            Ok(b)
        })
    }

    /// `fts3DeleteSegment`
    fn delete_segment(&mut self, seg: &SegReader) -> R<()> {
        if seg.i_start_block != 0 {
            let (a, b) = (seg.i_start_block, seg.i_end_block);
            self.with_stmt(SQL_DELETE_SEGMENTS_RANGE, None, |st, w| {
                st.bind_int64(w.db, 1, a);
                st.bind_int64(w.db, 2, b);
                step(st, w.db);
                ok(st.reset(w.db))
            })?;
        }
        Ok(())
    }

    /// `fts3DeleteSegdir`
    fn delete_segdir(
        &mut self,
        i_langid: i32,
        i_index: i32,
        i_level: i32,
        segs: &[SegReader],
    ) -> R<()> {
        for s in segs {
            self.delete_segment(s)?;
        }
        if i_level == SEGCURSOR_ALL {
            let lo = absolute_level(self.t, i_langid, i_index, 0);
            let hi = absolute_level(self.t, i_langid, i_index, SEGDIR_MAXLEVEL as i32 - 1);
            self.with_stmt(SQL_DELETE_SEGDIR_RANGE, None, |st, w| {
                st.bind_int64(w.db, 1, lo);
                st.bind_int64(w.db, 2, hi);
                step(st, w.db);
                ok(st.reset(w.db))
            })
        } else {
            let l = absolute_level(self.t, i_langid, i_index, i_level);
            self.with_stmt(SQL_DELETE_SEGDIR_LEVEL, None, |st, w| {
                st.bind_int64(w.db, 1, l);
                step(st, w.db);
                ok(st.reset(w.db))
            })
        }
    }

    /// `fts3PromoteSegments`
    fn promote_segments(&mut self, i_abs_level: i64, n_byte: i64) -> R<()> {
        let mut range = self.take(SQL_SELECT_LEVEL_RANGE2)?;
        let r = self.promote_segments_inner(&mut range, i_abs_level, n_byte);
        self.put(SQL_SELECT_LEVEL_RANGE2, range);
        r
    }

    fn promote_segments_inner(
        &mut self,
        range: &mut Statement,
        i_abs_level: i64,
        n_byte: i64,
    ) -> R<()> {
        let mut b_ok = false;
        let i_last = (i_abs_level / SEGDIR_MAXLEVEL + 1) * SEGDIR_MAXLEVEL - 1;
        let n_limit = (n_byte * 3) / 2;
        range.bind_int64(self.db, 1, i_abs_level + 1);
        range.bind_int64(self.db, 2, i_last);
        while step(range, self.db) == ErrorCode::ROW {
            let (_, n_size) = read_end_block_field(range.column_text(self.db, 2).as_deref());
            if n_size <= 0 || n_size > n_limit {
                b_ok = false;
                break;
            }
            b_ok = true;
        }
        let mut rc = range.reset(self.db);
        if b_ok {
            let mut idx = 0;
            let mut up1 = None;
            let mut up2 = None;
            if rc == ErrorCode::OK {
                match self.take(SQL_UPDATE_LEVEL_IDX) {
                    Ok(s) => up1 = Some(s),
                    Err(e) => rc = e,
                }
            }
            if rc == ErrorCode::OK {
                match self.take(SQL_UPDATE_LEVEL) {
                    Ok(s) => up2 = Some(s),
                    Err(e) => rc = e,
                }
            }
            if rc == ErrorCode::OK {
                let u1 = up1.as_mut().expect("stmt");
                range.bind_int64(self.db, 1, i_abs_level);
                while step(range, self.db) == ErrorCode::ROW {
                    u1.bind_int(self.db, 1, idx);
                    idx += 1;
                    let a = range.column_int(self.db, 0);
                    let b = range.column_int(self.db, 1);
                    u1.bind_int(self.db, 2, a);
                    u1.bind_int(self.db, 3, b);
                    step(u1, self.db);
                    rc = u1.reset(self.db);
                    if rc != ErrorCode::OK {
                        range.reset(self.db);
                        break;
                    }
                }
            }
            if rc == ErrorCode::OK {
                rc = range.reset(self.db);
            }
            if rc == ErrorCode::OK {
                let u2 = up2.as_mut().expect("stmt");
                u2.bind_int64(self.db, 1, i_abs_level);
                step(u2, self.db);
                rc = u2.reset(self.db);
            }
            if let Some(s) = up1 {
                self.put(SQL_UPDATE_LEVEL_IDX, s);
            }
            if let Some(s) = up2 {
                self.put(SQL_UPDATE_LEVEL, s);
            }
        }
        ok(rc)
    }

    /// `fts3SegmentMerge`: merge the segments of a level (or all, or the
    /// pending terms) into one.  `Err(DONE)`: nothing to do.
    pub(crate) fn segment_merge(&mut self, i_langid: i32, i_index: i32, i_level: i32) -> R<()> {
        let mut writer: Option<SegWriter> = None;
        let (mut csr, r) = self.seg_reader_cursor(i_langid, i_index, i_level, None, true, false);
        r?;
        if csr.segs.is_empty() {
            return Ok(());
        }
        let mut i_max_level = 0;
        if i_level != SEGCURSOR_PENDING {
            i_max_level = self.segment_max_level(i_langid, i_index)?;
        }
        let i_new_level;
        let mut i_idx = 0;
        let b_ignore_empty;
        if i_level == SEGCURSOR_ALL {
            if csr.segs.len() == 1 && !csr.segs[0].is_pending() {
                return Err(ErrorCode::DONE);
            }
            i_new_level = i_max_level;
            b_ignore_empty = true;
        } else {
            i_new_level = absolute_level(self.t, i_langid, i_index, i_level + 1);
            i_idx = self.allocate_segdir_idx(i_langid, i_index, i_level + 1)?;
            b_ignore_empty = i_level != SEGCURSOR_PENDING && i_new_level > i_max_level;
        }
        let mut flags = SEGMENT_REQUIRE_POS;
        if b_ignore_empty {
            flags |= SEGMENT_IGNORE_EMPTY;
        }
        self.seg_reader_start(
            &mut csr,
            SegFilter {
                flags,
                ..Default::default()
            },
        )?;
        while self.seg_reader_step(&mut csr)? {
            let term = csr.term.clone();
            let dl = csr.doclist[..csr.n_doclist].to_vec();
            self.seg_writer_add(&mut writer, &term, &dl)?;
        }
        if i_level != SEGCURSOR_PENDING {
            self.delete_segdir(i_langid, i_index, i_level, &csr.segs)?;
        }
        if let Some(mut wr) = writer {
            self.seg_writer_flush(&mut wr, i_new_level, i_idx)?;
            if i_level == SEGCURSOR_PENDING || i_new_level < i_max_level {
                self.promote_segments(i_new_level, wr.n_leaf_data)?;
            }
        }
        Ok(())
    }

    /// `sqlite3Fts3PendingTermsFlush`
    pub(crate) fn pending_terms_flush(&mut self) -> R<()> {
        for i in 0..self.t.index.len() {
            match self.segment_merge(self.t.i_prev_langid, i as i32, SEGCURSOR_PENDING) {
                Ok(()) | Err(ErrorCode::DONE) => {}
                Err(e) => return Err(e),
            }
        }
        if self.t.b_has_stat != 0 && self.t.n_autoincrmerge == 0xff && self.t.n_leaf_add > 0 {
            let v = self.with_stmt(SQL_SELECT_STAT, None, |st, w| {
                st.bind_int(w.db, 1, STAT_AUTOINCRMERGE);
                let s = step(st, w.db);
                let mut v = None;
                if s == ErrorCode::ROW {
                    let mut n = st.column_int(w.db, 0);
                    if n == 1 {
                        n = 8;
                    }
                    v = Some(n);
                } else if s == ErrorCode::DONE {
                    v = Some(0);
                }
                ok(st.reset(w.db))?;
                Ok(v)
            })?;
            if let Some(v) = v {
                self.t.n_autoincrmerge = v;
            }
        }
        self.pending_terms_clear();
        Ok(())
    }

    /// `fts3InsertDocsize`
    fn insert_docsize(&mut self, rc: &mut ErrorCode, sz: &[u32]) {
        if *rc != ErrorCode::OK {
            return;
        }
        let n_col = self.t.cols.len();
        let blob = encode_int_array(&sz[..n_col]);
        let docid = self.t.i_prev_docid;
        *rc = match self.with_stmt(SQL_REPLACE_DOCSIZE, None, |st, w| {
            st.bind_int64(w.db, 1, docid);
            st.bind_blob(w.db, 2, &blob);
            step(st, w.db);
            ok(st.reset(w.db))
        }) {
            Ok(()) => ErrorCode::OK,
            Err(e) => e,
        };
    }

    /// `fts3UpdateDocTotals`
    fn update_doc_totals(&mut self, rc: &mut ErrorCode, ins: &[u32], del: &[u32], n_chng: i32) {
        if *rc != ErrorCode::OK {
            return;
        }
        let n_stat = self.t.cols.len() + 2;
        let r = self.with_stmt(SQL_SELECT_STAT, None, |st, w| {
            st.bind_int(w.db, 1, STAT_DOCTOTAL);
            let a = if step(st, w.db) == ErrorCode::ROW {
                let b = st.column_blob(w.db, 0).unwrap_or_default();
                decode_int_array(n_stat, &b)
            } else {
                vec![0u32; n_stat]
            };
            ok(st.reset(w.db))?;
            Ok(a)
        });
        let mut a = match r {
            Ok(a) => a,
            Err(e) => {
                *rc = e;
                return;
            }
        };
        if n_chng < 0 && a[0] < n_chng.unsigned_abs() {
            a[0] = 0;
        } else {
            a[0] = a[0].wrapping_add(n_chng as u32);
        }
        for i in 0..self.t.cols.len() + 1 {
            let mut x = a[i + 1];
            if x.wrapping_add(ins[i]) < del[i] {
                x = 0;
            } else {
                x = x.wrapping_add(ins[i]).wrapping_sub(del[i]);
            }
            a[i + 1] = x;
        }
        let blob = encode_int_array(&a);
        *rc = match self.with_stmt(SQL_REPLACE_STAT, None, |st, w| {
            st.bind_int(w.db, 1, STAT_DOCTOTAL);
            st.bind_blob(w.db, 2, &blob);
            step(st, w.db);
            let rc = st.reset(w.db);
            st.bind_null(w.db, 2);
            ok(rc)
        }) {
            Ok(()) => ErrorCode::OK,
            Err(e) => e,
        };
    }

    /// `fts3DoOptimize`: `Err(DONE)` with `return_done` if the index was
    /// already optimal.
    pub(crate) fn do_optimize(&mut self, return_done: bool) -> R<()> {
        let mut seen_done = false;
        let mut r = self.pending_terms_flush();
        if r.is_ok() {
            let mut st = None;
            match self.take(SQL_SELECT_ALL_LANGID) {
                Ok(s) => st = Some(s),
                Err(e) => r = Err(e),
            }
            if let Some(mut s) = st {
                let prev = self.t.i_prev_langid;
                let n_index = self.t.index.len() as i32;
                s.bind_int(self.db, 1, prev);
                s.bind_int(self.db, 2, n_index);
                while step(&mut s, self.db) == ErrorCode::ROW {
                    let i_langid = s.column_int(self.db, 0);
                    let mut i = 0;
                    while r.is_ok() && i < n_index {
                        match self.segment_merge(i_langid, i, SEGCURSOR_ALL) {
                            Err(ErrorCode::DONE) => seen_done = true,
                            x => r = x,
                        }
                        i += 1;
                    }
                }
                let rc2 = s.reset(self.db);
                self.put(SQL_SELECT_ALL_LANGID, s);
                if r.is_ok() {
                    r = ok(rc2);
                }
            }
        }
        self.segments_close();
        if r.is_ok() && return_done && seen_done {
            return Err(ErrorCode::DONE);
        }
        r
    }

    /// `fts3DoRebuild`
    fn do_rebuild(&mut self) -> R<()> {
        self.delete_all(false)?;
        let n_col = self.t.cols.len();
        let sql = mprintf(b"SELECT %s", &[Arg::from(&self.t.read_exprlist[..])]);
        let mut st = prepare_stmt(self.db, &sql, false, true)?;
        let mut sz = vec![0u32; n_col + 1];
        let mut ins = vec![0u32; n_col + 1];
        let del = vec![0u32; n_col + 1];
        let mut n_entry = 0;
        let mut rc = ErrorCode::OK;
        let mut alive = true;
        while rc == ErrorCode::OK && step(&mut st, self.db) == ErrorCode::ROW {
            let i_langid = langid_from_select(self.t, &mut st, self.db);
            let docid = st.column_int64(self.db, 0);
            rc = rc_of(&self.pending_terms_docid(false, i_langid, docid));
            sz.iter_mut().for_each(|x| *x = 0);
            let mut i_col = 0;
            while rc == ErrorCode::OK && i_col < n_col {
                if !self.t.not_indexed[i_col] {
                    let z = st.column_text(self.db, i_col as i32 + 1);
                    let n = st.column_bytes(self.db, i_col as i32 + 1);
                    rc = rc_of(&self.pending_terms_add(
                        i_langid,
                        z.as_deref(),
                        i_col as i32,
                        &mut sz[i_col],
                    ));
                    sz[n_col] = sz[n_col].wrapping_add(n as u32);
                }
                i_col += 1;
            }
            if self.t.b_has_docsize {
                self.insert_docsize(&mut rc, &sz);
            }
            if rc != ErrorCode::OK {
                alive = false;
                break;
            }
            n_entry += 1;
            for i in 0..=n_col {
                ins[i] = ins[i].wrapping_add(sz[i]);
            }
        }
        if self.t.b_fts4 {
            self.update_doc_totals(&mut rc, &ins, &del, n_entry);
        }
        let rc2 = st.finalize(self.db);
        if alive && rc == ErrorCode::OK {
            rc = rc2;
        }
        ok(rc)
    }
}

/// `fts3TreeFinishNode`: put the height and left-child pointer before the
/// node's terms; the offset at which the node starts.
fn tree_finish_node(n: &mut SegNode, i_height: i32, i_left_child: i64) -> usize {
    let n_start = VARINT_MAX - varint_len(i_left_child as u64);
    n.data[n_start] = i_height as u8;
    let mut v = Vec::new();
    put_varint(&mut v, i_left_child);
    n.data[n_start + 1..n_start + 1 + v.len()].copy_from_slice(&v);
    n_start
}

/// `fts3ReadEndBlockField`: the end block and the size of the leaf data
/// from the `end_block` column of `%_segdir` ("END" or "END SIZE").
pub(crate) fn read_end_block_field(z: Option<&[u8]>) -> (i64, i64) {
    let Some(z) = z else {
        return (0, 0);
    };
    let mut i = 0;
    let mut v: u64 = 0;
    while rd(z, i).is_ascii_digit() {
        v = v.wrapping_mul(10).wrapping_add(u64::from(rd(z, i) - b'0'));
        i += 1;
    }
    let end = v as i64;
    while rd(z, i) == b' ' {
        i += 1;
    }
    v = 0;
    let mut mul = 1i64;
    if rd(z, i) == b'-' {
        i += 1;
        mul = -1;
    }
    while rd(z, i).is_ascii_digit() {
        v = v.wrapping_mul(10).wrapping_add(u64::from(rd(z, i) - b'0'));
        i += 1;
    }
    if v as i64 == i64::MIN {
        mul = 1;
    }
    (end, (v as i64).wrapping_mul(mul))
}

/// `fts3EncodeIntArray`
pub(crate) fn encode_int_array(a: &[u32]) -> Vec<u8> {
    let mut out = Vec::new();
    for &x in a {
        put_varint(&mut out, i64::from(x));
    }
    out
}

/// `fts3DecodeIntArray`
pub(crate) fn decode_int_array(n: usize, z: &[u8]) -> Vec<u32> {
    let mut a = vec![0u32; n];
    if let Some(&last) = z.last() {
        if last & 0x80 == 0 {
            let mut i = 0;
            let mut j = 0;
            while i < n && j < z.len() {
                let (x, k) = get_varint(z, j);
                j += k;
                a[i] = (x & 0xffff_ffff) as u32;
                i += 1;
            }
        }
    }
    a
}

// ---------------------------------------------------------------------------
// Incremental merge (fts3Incrmerge*)
// ---------------------------------------------------------------------------

/// `NodeWriter`
#[derive(Debug, Default, Clone)]
struct NodeWriter {
    i_block: i64,
    key: Vec<u8>,
    block: Vec<u8>,
}

/// `IncrmergeWriter`
#[derive(Debug, Default)]
struct IncrmergeWriter {
    n_leaf_est: i64,
    n_work: i64,
    i_abs_level: i64,
    i_idx: i32,
    i_start: i64,
    i_end: i64,
    n_leaf_data: i64,
    b_no_leaf_data: bool,
    nodes: [NodeWriter; MAX_APPENDABLE_HEIGHT],
}

/// `NodeReader`: iterates through the entries of a node.
#[derive(Debug, Default)]
struct NodeReader<'a> {
    /// `aNode` (`None` at EOF)
    node: Option<&'a [u8]>,
    i_off: usize,
    i_child: i64,
    term: Vec<u8>,
    doclist: Option<(usize, usize)>,
}

impl<'a> NodeReader<'a> {
    /// `nodeReaderInit`
    fn init(node: Option<&'a [u8]>) -> R<NodeReader<'a>> {
        let mut r = NodeReader {
            node,
            ..Default::default()
        };
        match node {
            Some(n) if rd(n, 0) != 0 => {
                let (c, k) = get_varint(n, 1);
                r.i_child = c;
                r.i_off = 1 + k;
            }
            _ => r.i_off = 1,
        }
        if node.is_some() {
            r.next()?;
        }
        Ok(r)
    }

    /// `nodeReaderNext`
    fn next(&mut self) -> R<()> {
        let b_first = self.term.is_empty();
        let mut n_prefix = 0i32;
        let node = self.node.expect("node");
        let n_node = node.len();
        if self.i_child != 0 && !b_first {
            self.i_child += 1;
        }
        if self.i_off >= n_node {
            self.node = None;
        } else {
            if !b_first {
                let (v, k) = get_varint32(node, self.i_off);
                self.i_off += k;
                n_prefix = v;
            }
            let (n_suffix, k) = get_varint32(node, self.i_off);
            self.i_off += k;
            if n_prefix as usize > self.term.len()
                || n_suffix as isize > n_node as isize - self.i_off as isize
                || n_suffix == 0
            {
                return Err(ErrorCode::CORRUPT_VTAB);
            }
            self.term.truncate(n_prefix as usize);
            self.term
                .extend_from_slice(&node[self.i_off..self.i_off + n_suffix as usize]);
            self.i_off += n_suffix as usize;
            if self.i_child == 0 {
                let (nd, k) = get_varint32(node, self.i_off);
                self.i_off += k;
                if (n_node as isize - self.i_off as isize) < nd as isize || nd < 0 {
                    return Err(ErrorCode::CORRUPT_VTAB);
                }
                self.doclist = Some((self.i_off, nd as usize));
                self.i_off += nd as usize;
            }
        }
        Ok(())
    }

    fn doclist(&self) -> Option<&'a [u8]> {
        let n = self.node?;
        self.doclist.map(|(o, l)| &n[o..o + l])
    }
}

/// `fts3AppendToNode`
fn append_to_node(
    node: &mut Vec<u8>,
    prev: &mut Vec<u8>,
    term: &[u8],
    doclist: Option<&[u8]>,
) -> R<()> {
    let b_first = prev.is_empty();
    let n_prefix = prefix_compress(prev, term);
    let n_suffix = term.len() as isize - n_prefix as isize;
    if n_suffix <= 0 {
        return Err(ErrorCode::CORRUPT_VTAB);
    }
    prev.clear();
    prev.extend_from_slice(term);
    if !b_first {
        put_varint(node, n_prefix as i64);
    }
    put_varint(node, n_suffix as i64);
    node.extend_from_slice(&term[n_prefix..]);
    if let Some(d) = doclist {
        put_varint(node, d.len() as i64);
        node.extend_from_slice(d);
    }
    Ok(())
}

/// `fts3TermCmp`
fn term_cmp(l: &[u8], r: &[u8]) -> i32 {
    let n = l.len().min(r.len());
    let mut res = memcmp(&l[..n], &r[..n]);
    if res == 0 {
        res = l.len() as i32 - r.len() as i32;
    }
    res
}

/// `fts3StartNode`
fn start_node(node: &mut Vec<u8>, i_height: u8, i_child: i64) {
    node.clear();
    node.push(i_height);
    if i_child != 0 {
        put_varint(node, i_child);
    }
}

/// `fts3TruncateNode`: the node `a` without the terms smaller than
/// `term`; and the block of the first child kept.
fn truncate_node(a: &[u8], term: &[u8]) -> R<(Vec<u8>, i64)> {
    if a.is_empty() {
        return Err(ErrorCode::CORRUPT_VTAB);
    }
    let b_leaf = a[0] == 0;
    let mut out = Vec::with_capacity(a.len());
    let mut prev = Vec::new();
    let mut i_block = 0i64;
    let mut reader = NodeReader::init(Some(a))?;
    while reader.node.is_some() {
        if out.is_empty() {
            let res = term_cmp(&reader.term, term);
            if res < 0 || (!b_leaf && res == 0) {
                reader.next()?;
                continue;
            }
            start_node(&mut out, a[0], reader.i_child);
            i_block = reader.i_child;
        }
        let t = reader.term.clone();
        append_to_node(&mut out, &mut prev, &t, reader.doclist())?;
        reader.next()?;
    }
    if out.is_empty() {
        start_node(&mut out, a[0], reader.i_child);
        i_block = reader.i_child;
    }
    Ok((out, i_block))
}

/// `fts3Getint`
fn get_int(z: &[u8], i: &mut usize) -> i32 {
    let mut v = 0i32;
    while rd(z, *i).is_ascii_digit() && v < 214_748_363 {
        v = 10 * v + i32::from(rd(z, *i) - b'0');
        *i += 1;
    }
    v
}

/// C's `atoi`.
pub(crate) fn atoi(z: &[u8]) -> i32 {
    let mut i = 0;
    while matches!(rd(z, i), b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c) {
        i += 1;
    }
    let mut neg = false;
    if rd(z, i) == b'-' || rd(z, i) == b'+' {
        neg = rd(z, i) == b'-';
        i += 1;
    }
    let mut v: i64 = 0;
    while rd(z, i).is_ascii_digit() {
        v = v.wrapping_mul(10).wrapping_add(i64::from(rd(z, i) - b'0'));
        i += 1;
    }
    (if neg { v.wrapping_neg() } else { v }) as i32
}

/// `fts3ChecksumEntry`
#[allow(clippy::too_many_arguments)]
fn checksum_entry(
    term: &[u8],
    i_langid: i32,
    i_index: i32,
    docid: i64,
    i_col: i32,
    i_pos: i32,
) -> u64 {
    let mut ret = docid as u64;
    let add = |ret: u64, v: i64| ret.wrapping_add(ret << 3).wrapping_add(v as u64);
    ret = add(ret, i64::from(i_langid));
    ret = add(ret, i64::from(i_index));
    ret = add(ret, i64::from(i_col));
    ret = add(ret, i64::from(i_pos));
    for &c in term {
        // C adds a (signed) char.
        ret = add(ret, i64::from(c as i8));
    }
    ret
}

impl W<'_> {
    /// `fts3IncrmergeCsr`
    fn incrmerge_csr(&mut self, i_abs_level: i64, n_seg: i32) -> R<MultiSegReader> {
        let mut csr = MultiSegReader::default();
        self.with_stmt(SQL_SELECT_LEVEL, None, |st, w| {
            st.bind_int64(w.db, 1, i_abs_level);
            let mut r = Ok(());
            let mut i = 0;
            while r.is_ok() && step(st, w.db) == ErrorCode::ROW && i < n_seg {
                let root = st.column_blob(w.db, 4).unwrap_or_default();
                match SegReader::new(
                    i,
                    false,
                    st.column_int64(w.db, 1),
                    st.column_int64(w.db, 2),
                    st.column_int64(w.db, 3),
                    &root,
                ) {
                    Ok(s) => csr.segs.push(s),
                    Err(e) => r = Err(e),
                }
                i += 1;
            }
            let rc2 = st.reset(w.db);
            r?;
            ok(rc2)
        })?;
        Ok(csr)
    }

    /// `fts3IncrmergePush`
    fn incrmerge_push(&mut self, wr: &mut IncrmergeWriter, term: &[u8]) -> R<()> {
        let node_size = self.t.n_node_size as usize;
        let mut i_ptr = wr.nodes[0].i_block;
        for i_layer in 1..MAX_APPENDABLE_HEIGHT {
            let mut i_next_ptr = 0;
            let node = &mut wr.nodes[i_layer];
            let n_prefix = prefix_compress(&node.key, term);
            let n_suffix = term.len() as isize - n_prefix as isize;
            if n_suffix <= 0 {
                return Err(ErrorCode::CORRUPT_VTAB);
            }
            let n_suffix = n_suffix as usize;
            let n_space = varint_len(n_prefix as u64) + varint_len(n_suffix as u64) + n_suffix;
            if node.key.is_empty() || node.block.len() + n_space <= node_size {
                if node.block.is_empty() {
                    node.block.push(i_layer as u8);
                    put_varint(&mut node.block, i_ptr);
                }
                if !node.key.is_empty() {
                    put_varint(&mut node.block, n_prefix as i64);
                }
                put_varint(&mut node.block, n_suffix as i64);
                node.block.extend_from_slice(&term[n_prefix..]);
                node.key = term.to_vec();
            } else {
                let (blk, data) = (node.i_block, std::mem::take(&mut node.block));
                let r = self.write_segment(blk, Some(&data));
                let node = &mut wr.nodes[i_layer];
                node.block.push(i_layer as u8);
                put_varint(&mut node.block, i_ptr + 1);
                i_next_ptr = node.i_block;
                node.i_block += 1;
                node.key.clear();
                r?;
            }
            if i_next_ptr == 0 {
                return Ok(());
            }
            i_ptr = i_next_ptr;
        }
        Ok(())
    }

    /// `fts3IncrmergeAppend`
    fn incrmerge_append(&mut self, wr: &mut IncrmergeWriter, term: &[u8], doclist: &[u8]) -> R<()> {
        let node_size = self.t.n_node_size as i64;
        let leaf = &wr.nodes[0];
        let n_prefix = prefix_compress(&leaf.key, term);
        let n_suffix = term.len() as isize - n_prefix as isize;
        if n_suffix <= 0 {
            return Err(ErrorCode::CORRUPT_VTAB);
        }
        let mut n_space = (varint_len(n_prefix as u64)
            + varint_len(n_suffix as u64)
            + n_suffix as usize
            + varint_len(doclist.len() as u64)
            + doclist.len()) as i64;
        if !leaf.block.is_empty()
            && leaf.block.len() as i64 + n_space > node_size
            && leaf.i_block < wr.i_start + wr.n_leaf_est
        {
            let (blk, data) = (leaf.i_block, leaf.block.clone());
            let mut r = self.write_segment(blk, Some(&data));
            wr.n_work += 1;
            if r.is_ok() {
                r = self.incrmerge_push(wr, &term[..n_prefix + 1]);
            }
            let leaf = &mut wr.nodes[0];
            leaf.i_block += 1;
            leaf.key.clear();
            leaf.block.clear();
            n_space = (1
                + varint_len(term.len() as u64)
                + term.len()
                + varint_len(doclist.len() as u64)
                + doclist.len()) as i64;
            r?;
        }
        wr.n_leaf_data += n_space;
        let leaf = &mut wr.nodes[0];
        if leaf.block.is_empty() {
            leaf.block.push(0);
        }
        append_to_node(&mut leaf.block, &mut leaf.key, term, Some(doclist))
    }

    /// `fts3IncrmergeRelease`
    fn incrmerge_release(&mut self, wr: &mut IncrmergeWriter, rc: &mut ErrorCode) {
        let mut i_root = MAX_APPENDABLE_HEIGHT as isize - 1;
        while i_root >= 0 {
            if !wr.nodes[i_root as usize].block.is_empty() {
                break;
            }
            i_root -= 1;
        }
        if i_root < 0 {
            return;
        }
        if i_root == 0 {
            let b = wr.nodes[0].i_block;
            let blk = &mut wr.nodes[1].block;
            blk.clear();
            blk.push(0x01);
            put_varint(blk, b);
            i_root = 1;
        }
        let i_root = i_root as usize;
        for i in 0..i_root {
            if !wr.nodes[i].block.is_empty() && *rc == ErrorCode::OK {
                let (blk, data) = (wr.nodes[i].i_block, wr.nodes[i].block.clone());
                *rc = rc_of(&self.write_segment(blk, Some(&data)));
            }
        }
        if *rc == ErrorCode::OK {
            let root = wr.nodes[i_root].block.clone();
            *rc = rc_of(&self.write_segdir(
                wr.i_abs_level + 1,
                wr.i_idx,
                wr.i_start,
                wr.nodes[0].i_block,
                wr.i_end,
                if wr.b_no_leaf_data { 0 } else { wr.n_leaf_data },
                &root,
            ));
        }
    }

    /// `fts3IsAppendable`
    fn is_appendable(&mut self, i_end: i64) -> R<bool> {
        self.with_stmt(SQL_SEGMENT_IS_APPENDABLE, None, |st, w| {
            st.bind_int64(w.db, 1, i_end);
            let b = step(st, w.db) == ErrorCode::ROW;
            ok(st.reset(w.db))?;
            Ok(b)
        })
    }

    /// `fts3IncrmergeLoad`: set `wr` up to append to segment `i_idx` of
    /// level `i_abs_level + 1`, if it can be.
    fn incrmerge_load(
        &mut self,
        i_abs_level: i64,
        i_idx: i32,
        key: &[u8],
        wr: &mut IncrmergeWriter,
    ) -> R<()> {
        let mut sel = self.take(SQL_SELECT_SEGDIR)?;
        let r = self.incrmerge_load_inner(&mut sel, i_abs_level, i_idx, key, wr);
        self.put(SQL_SELECT_SEGDIR, sel);
        r
    }

    fn incrmerge_load_inner(
        &mut self,
        sel: &mut Statement,
        i_abs_level: i64,
        i_idx: i32,
        key: &[u8],
        wr: &mut IncrmergeWriter,
    ) -> R<()> {
        sel.bind_int64(self.db, 1, i_abs_level + 1);
        sel.bind_int(self.db, 2, i_idx);
        if step(sel, self.db) != ErrorCode::ROW {
            return ok(sel.reset(self.db));
        }
        let i_start = sel.column_int64(self.db, 1);
        let i_leaf_end = sel.column_int64(self.db, 2);
        let (i_end, n_leaf) = read_end_block_field(sel.column_text(self.db, 3).as_deref());
        wr.n_leaf_data = if n_leaf < 0 {
            n_leaf.wrapping_neg()
        } else {
            n_leaf
        };
        wr.b_no_leaf_data = wr.n_leaf_data == 0;
        let n_root = sel.column_bytes(self.db, 4);
        let root = sel.column_blob(self.db, 4);
        let Some(root) = root else {
            sel.reset(self.db);
            return Err(if n_root != 0 {
                ErrorCode::NOMEM
            } else {
                ErrorCode::CORRUPT_VTAB
            });
        };
        let (mut rc, mut appendable) = match self.is_appendable(i_end) {
            Ok(b) => (ErrorCode::OK, b),
            Err(e) => (e, false),
        };
        if rc == ErrorCode::OK && appendable {
            match self.read_block(i_leaf_end, true) {
                Ok((leaf, _)) => {
                    let mut last = Vec::new();
                    match NodeReader::init(Some(&leaf)) {
                        Ok(mut reader) => {
                            let mut r = Ok(());
                            while r.is_ok() && reader.node.is_some() {
                                r = reader.next();
                            }
                            last.clone_from(&reader.term);
                            rc = rc_of(&r);
                        }
                        Err(e) => rc = e,
                    }
                    if term_cmp(key, &last) <= 0 {
                        appendable = false;
                    }
                }
                Err(e) => rc = e,
            }
        }
        if rc == ErrorCode::OK && appendable {
            let n_height = i32::from(root[0]);
            if n_height < 1 || n_height >= MAX_APPENDABLE_HEIGHT as i32 {
                sel.reset(self.db);
                return Err(ErrorCode::CORRUPT_VTAB);
            }
            let n_height = n_height as usize;
            wr.n_leaf_est = ((i_end - i_start) + 1) / MAX_APPENDABLE_HEIGHT as i64;
            wr.i_start = i_start;
            wr.i_end = i_end;
            wr.i_abs_level = i_abs_level;
            wr.i_idx = i_idx;
            for i in n_height + 1..MAX_APPENDABLE_HEIGHT {
                wr.nodes[i].i_block = wr.i_start + i as i64 * wr.n_leaf_est;
            }
            wr.nodes[n_height].i_block = wr.i_start + wr.n_leaf_est * n_height as i64;
            wr.nodes[n_height].block = root.clone();
            let mut i = n_height as isize;
            while i >= 0 && rc == ErrorCode::OK {
                let iu = i as usize;
                let blk = wr.nodes[iu].block.clone();
                let res = NodeReader::init(Some(&blk)).and_then(|mut reader| {
                    while reader.node.is_some() {
                        reader.next()?;
                    }
                    Ok((reader.term.clone(), reader.i_child))
                });
                match res {
                    Ok((last, child)) => {
                        wr.nodes[iu].key = last;
                        if iu > 0 {
                            wr.nodes[iu - 1].i_block = child;
                            match self.read_block(child, true) {
                                Ok((b, _)) => wr.nodes[iu - 1].block = b,
                                Err(e) => rc = e,
                            }
                        }
                    }
                    Err(e) => rc = e,
                }
                i -= 1;
            }
        }
        let rc2 = sel.reset(self.db);
        if rc == ErrorCode::OK {
            rc = rc2;
        }
        ok(rc)
    }

    /// `fts3IncrmergeOutputIdx`
    fn incrmerge_output_idx(&mut self, i_abs_level: i64) -> R<i32> {
        self.with_stmt(SQL_NEXT_SEGMENT_INDEX, None, |st, w| {
            st.bind_int64(w.db, 1, i_abs_level + 1);
            step(st, w.db);
            let v = st.column_int(w.db, 0);
            ok(st.reset(w.db))?;
            Ok(v)
        })
    }

    /// `fts3IncrmergeWriter`
    fn incrmerge_writer(
        &mut self,
        i_abs_level: i64,
        i_idx: i32,
        n_seg: usize,
        wr: &mut IncrmergeWriter,
    ) -> R<()> {
        let n_leaf_est = self.with_stmt(SQL_MAX_LEAF_NODE_ESTIMATE, None, |st, w| {
            st.bind_int64(w.db, 1, i_abs_level);
            st.bind_int64(w.db, 2, n_seg as i64);
            let mut n = 0;
            if step(st, w.db) == ErrorCode::ROW {
                n = st.column_int64(w.db, 0);
            }
            ok(st.reset(w.db))?;
            Ok(n)
        })?;
        let first = self.with_stmt(SQL_NEXT_SEGMENTS_ID, None, |st, w| {
            let mut v = None;
            if step(st, w.db) == ErrorCode::ROW {
                v = Some(st.column_int64(w.db, 0));
            }
            ok(st.reset(w.db))?;
            Ok(v)
        })?;
        if let Some(v) = first {
            wr.i_start = v;
            wr.i_end = v - 1 + n_leaf_est * MAX_APPENDABLE_HEIGHT as i64;
        }
        self.write_segment(wr.i_end, None)?;
        wr.i_abs_level = i_abs_level;
        wr.n_leaf_est = n_leaf_est;
        wr.i_idx = i_idx;
        for i in 0..MAX_APPENDABLE_HEIGHT {
            wr.nodes[i].i_block = wr.i_start + i as i64 * wr.n_leaf_est;
        }
        Ok(())
    }

    /// `fts3RemoveSegdirEntry`
    fn remove_segdir_entry(&mut self, i_abs_level: i64, i_idx: i32) -> R<()> {
        self.with_stmt(SQL_DELETE_SEGDIR_ENTRY, None, |st, w| {
            st.bind_int64(w.db, 1, i_abs_level);
            st.bind_int(w.db, 2, i_idx);
            step(st, w.db);
            ok(st.reset(w.db))
        })
    }

    /// `fts3RepackSegdirLevel`
    fn repack_segdir_level(&mut self, i_abs_level: i64) -> R<()> {
        let idx = self.with_stmt(SQL_SELECT_INDEXES, None, |st, w| {
            st.bind_int64(w.db, 1, i_abs_level);
            let mut v = Vec::new();
            while step(st, w.db) == ErrorCode::ROW {
                v.push(st.column_int(w.db, 0));
            }
            ok(st.reset(w.db))?;
            Ok(v)
        })?;
        let mut up = self.take(SQL_SHIFT_SEGDIR_ENTRY)?;
        up.bind_int64(self.db, 2, i_abs_level);
        self.t.b_ignore_savepoint = true;
        let mut rc = ErrorCode::OK;
        for (i, &x) in idx.iter().enumerate() {
            if rc != ErrorCode::OK {
                break;
            }
            if x != i as i32 {
                up.bind_int(self.db, 3, x);
                up.bind_int(self.db, 1, i as i32);
                step(&mut up, self.db);
                rc = up.reset(self.db);
            }
        }
        self.t.b_ignore_savepoint = false;
        self.put(SQL_SHIFT_SEGDIR_ENTRY, up);
        ok(rc)
    }

    /// `fts3TruncateSegment`
    fn truncate_segment(&mut self, i_abs_level: i64, i_idx: i32, term: &[u8]) -> R<()> {
        let mut i_block = 0i64;
        let mut i_new_start = 0i64;
        let (root, i_old_start) = self.with_stmt(SQL_SELECT_SEGDIR, None, |st, w| {
            st.bind_int64(w.db, 1, i_abs_level);
            st.bind_int(w.db, 2, i_idx);
            let mut r = Ok((Vec::new(), 0i64));
            if step(st, w.db) == ErrorCode::ROW {
                let a = st.column_blob(w.db, 4).unwrap_or_default();
                let old = st.column_int64(w.db, 1);
                r = truncate_node(&a, term).map(|(n, b)| {
                    i_block = b;
                    (n, old)
                });
            }
            let rc2 = st.reset(w.db);
            let v = r?;
            ok(rc2)?;
            Ok(v)
        })?;
        while i_block != 0 {
            i_new_start = i_block;
            let (blk, _) = self.read_block(i_block, true)?;
            let (nb, b) = truncate_node(&blk, term)?;
            i_block = b;
            self.write_segment(i_new_start, Some(&nb))?;
        }
        if i_new_start != 0 {
            self.with_stmt(SQL_DELETE_SEGMENTS_RANGE, None, |st, w| {
                st.bind_int64(w.db, 1, i_old_start);
                st.bind_int64(w.db, 2, i_new_start - 1);
                step(st, w.db);
                ok(st.reset(w.db))
            })?;
        }
        self.with_stmt(SQL_CHOMP_SEGDIR, None, |st, w| {
            st.bind_int64(w.db, 1, i_new_start);
            st.bind_blob(w.db, 2, &root);
            st.bind_int64(w.db, 3, i_abs_level);
            st.bind_int(w.db, 4, i_idx);
            step(st, w.db);
            let rc = st.reset(w.db);
            st.bind_null(w.db, 2);
            ok(rc)
        })
    }

    /// `fts3IncrmergeChomp`: the number of input segments left.
    fn incrmerge_chomp(&mut self, i_abs_level: i64, csr: &MultiSegReader) -> R<i32> {
        let mut n_rem = 0;
        let n = csr.segs.len();
        for i in (0..n).rev() {
            let seg = csr
                .segs
                .iter()
                .find(|s| s.i_idx == i as i32)
                .ok_or(ErrorCode::CORRUPT_VTAB)?;
            if seg.node.is_none() {
                self.delete_segment(seg)?;
                self.remove_segdir_entry(i_abs_level, seg.i_idx)?;
            } else {
                let t = seg.term.clone();
                self.truncate_segment(i_abs_level, seg.i_idx, &t)?;
                n_rem += 1;
            }
        }
        if n_rem != n as i32 {
            self.repack_segdir_level(i_abs_level)?;
        }
        Ok(n_rem)
    }

    /// `fts3IncrmergeHintStore`
    fn incrmerge_hint_store(&mut self, hint: &[u8]) -> R<()> {
        self.with_stmt(SQL_REPLACE_STAT, None, |st, w| {
            st.bind_int(w.db, 1, STAT_INCRMERGEHINT);
            st.bind_blob(w.db, 2, hint);
            step(st, w.db);
            let rc = st.reset(w.db);
            st.bind_null(w.db, 2);
            ok(rc)
        })
    }

    /// `fts3IncrmergeHintLoad`
    fn incrmerge_hint_load(&mut self) -> R<Vec<u8>> {
        self.with_stmt(SQL_SELECT_STAT, None, |st, w| {
            st.bind_int(w.db, 1, STAT_INCRMERGEHINT);
            let mut v = Vec::new();
            if step(st, w.db) == ErrorCode::ROW {
                if let Some(b) = st.column_blob(w.db, 0) {
                    v = b;
                }
            }
            ok(st.reset(w.db))?;
            Ok(v)
        })
    }

    /// `sqlite3Fts3Incrmerge`: write about `n_merge` leaf pages merging
    /// levels of at least `n_min` segments.
    pub(crate) fn incrmerge(&mut self, n_merge: i32, n_min: i32) -> R<()> {
        let mut n_rem = i64::from(n_merge);
        let mut hint = self.incrmerge_hint_load()?;
        let mut b_dirty_hint = false;
        let mut i_abs_level = 0i64;
        let mut rc = ErrorCode::OK;
        while rc == ErrorCode::OK && n_rem > 0 {
            let n_mod = SEGDIR_MAXLEVEL * self.t.index.len() as i64;
            let mut b_use_hint = false;
            let mut i_idx = 0;
            let mut n_seg;
            let found = self.with_stmt(SQL_FIND_MERGE_LEVEL, None, |st, w| {
                st.bind_int(w.db, 1, n_min.max(2));
                let mut v = None;
                if step(st, w.db) == ErrorCode::ROW {
                    v = Some((st.column_int64(w.db, 0), st.column_int(w.db, 1)));
                }
                ok(st.reset(w.db))?;
                Ok(v)
            });
            match found {
                Ok(Some((l, n))) => {
                    i_abs_level = l;
                    n_seg = n;
                }
                Ok(None) => n_seg = -1,
                Err(e) => {
                    rc = e;
                    n_seg = -1;
                }
            }
            if rc == ErrorCode::OK && !hint.is_empty() {
                let n_hint = hint.len();
                let mut h = hint.clone();
                let (pr, hl, hn) = hint_pop(&mut h);
                rc = rc_of(&pr);
                if n_seg < 0 || (i_abs_level % n_mod) >= (hl % n_mod) {
                    hint = h;
                    i_abs_level = hl;
                    n_seg = n_min.max(n_seg).min(hn);
                    b_use_hint = true;
                    b_dirty_hint = true;
                } else {
                    hint.truncate(n_hint);
                }
            }
            if n_seg <= 0 {
                break;
            }
            if i_abs_level < 0 || i_abs_level > (n_mod << 32) {
                rc = ErrorCode::CORRUPT_VTAB;
                break;
            }
            let mut wr = IncrmergeWriter::default();
            let mut flags = SEGMENT_REQUIRE_POS;
            if rc == ErrorCode::OK {
                match self.incrmerge_output_idx(i_abs_level) {
                    Ok(v) => i_idx = v,
                    Err(e) => rc = e,
                }
                if i_idx == 0 || (b_use_hint && i_idx == 1) {
                    match self.segment_is_max_level(i_abs_level + 1) {
                        Ok(true) => flags |= SEGMENT_IGNORE_EMPTY,
                        Ok(false) => {}
                        Err(e) => rc = e,
                    }
                }
            }
            let mut csr = MultiSegReader::default();
            if rc == ErrorCode::OK {
                match self.incrmerge_csr(i_abs_level, n_seg) {
                    Ok(c) => csr = c,
                    Err(e) => rc = e,
                }
            }
            if rc == ErrorCode::OK && csr.segs.len() as i32 == n_seg {
                rc = rc_of(&self.seg_reader_start(
                    &mut csr,
                    SegFilter {
                        flags,
                        ..Default::default()
                    },
                ));
                if rc == ErrorCode::OK {
                    let mut b_empty = false;
                    match self.seg_reader_step(&mut csr) {
                        Ok(false) => b_empty = true,
                        Ok(true) => {}
                        Err(e) => {
                            rc = e;
                            break;
                        }
                    }
                    let mut r = if b_use_hint && i_idx > 0 {
                        let key = csr.term.clone();
                        self.incrmerge_load(i_abs_level, i_idx - 1, &key, &mut wr)
                    } else {
                        self.incrmerge_writer(i_abs_level, i_idx, csr.segs.len(), &mut wr)
                    };
                    if r.is_ok() && wr.n_leaf_est != 0 {
                        if !b_empty {
                            loop {
                                let term = csr.term.clone();
                                let dl = csr.doclist[..csr.n_doclist].to_vec();
                                r = self.incrmerge_append(&mut wr, &term, &dl);
                                if r.is_err() {
                                    break;
                                }
                                match self.seg_reader_step(&mut csr) {
                                    Ok(true) => {
                                        if wr.n_work >= n_rem {
                                            break;
                                        }
                                    }
                                    Ok(false) => break,
                                    Err(e) => {
                                        r = Err(e);
                                        break;
                                    }
                                }
                            }
                        }
                        if r.is_ok() {
                            n_rem -= 1 + wr.n_work;
                            match self.incrmerge_chomp(i_abs_level, &csr) {
                                Ok(n) => {
                                    n_seg = n;
                                    if n_seg != 0 {
                                        b_dirty_hint = true;
                                        put_varint(&mut hint, i_abs_level);
                                        put_varint(&mut hint, i64::from(n_seg));
                                    }
                                }
                                Err(e) => {
                                    // fts3IncrmergeChomp sets *pnRem to 0
                                    // when it removes a whole segment.
                                    r = Err(e);
                                }
                            }
                        }
                    }
                    if n_seg != 0 {
                        wr.n_leaf_data = wr.n_leaf_data.wrapping_neg();
                    }
                    rc = rc_of(&r);
                    self.incrmerge_release(&mut wr, &mut rc);
                    if n_seg == 0 && !wr.b_no_leaf_data {
                        let _ = self.promote_segments(i_abs_level + 1, wr.n_leaf_data);
                    }
                }
            }
        }
        if b_dirty_hint && rc == ErrorCode::OK {
            rc = rc_of(&self.incrmerge_hint_store(&hint));
        }
        ok(rc)
    }

    /// `fts3DoIncrmerge`: the "merge=A,B" command.
    fn do_incrmerge(&mut self, param: &[u8]) -> R<()> {
        let mut n_min = self.merge_count() / 2;
        let mut i = 0;
        let n_merge = get_int(param, &mut i);
        if rd(param, i) == b',' && rd(param, i + 1) != 0 {
            i += 1;
            n_min = get_int(param, &mut i);
        }
        if rd(param, i) != 0 || n_min < 2 {
            return Err(ErrorCode::ERROR);
        }
        let mut rc = ErrorCode::OK;
        if self.t.b_has_stat == 0 {
            self.create_stat_table(&mut rc);
        }
        let mut r = ok(rc);
        if r.is_ok() {
            r = self.incrmerge(n_merge, n_min);
        }
        self.segments_close();
        r
    }

    /// `sqlite3Fts3CreateStatTable`
    pub(crate) fn create_stat_table(&mut self, rc: &mut ErrorCode) {
        let sql = mprintf(
            b"CREATE TABLE IF NOT EXISTS %Q.'%q_stat'(id INTEGER PRIMARY KEY, value BLOB);",
            &[Arg::from(&self.t.db_name[..]), Arg::from(&self.t.name[..])],
        );
        db_exec(rc, self.db, &sql);
        if *rc == ErrorCode::OK {
            self.t.b_has_stat = 1;
        }
    }

    /// `fts3DoAutoincrmerge`: the "automerge=N" command.
    fn do_autoincrmerge(&mut self, param: &[u8]) -> R<()> {
        let mut i = 0;
        let mut n = get_int(param, &mut i);
        if n == 1 || n > self.merge_count() {
            n = 8;
        }
        self.t.n_autoincrmerge = n;
        if self.t.b_has_stat == 0 {
            let mut rc = ErrorCode::OK;
            self.create_stat_table(&mut rc);
            ok(rc)?;
        }
        self.with_stmt(SQL_REPLACE_STAT, None, |st, w| {
            st.bind_int(w.db, 1, STAT_AUTOINCRMERGE);
            st.bind_int(w.db, 2, n);
            step(st, w.db);
            ok(st.reset(w.db))
        })
    }

    /// `fts3ChecksumIndex`
    fn checksum_index(&mut self, i_langid: i32, i_index: i32) -> R<u64> {
        let mut cksum = 0u64;
        let (mut csr, r) =
            self.seg_reader_cursor(i_langid, i_index, SEGCURSOR_ALL, None, false, true);
        r?;
        self.seg_reader_start(
            &mut csr,
            SegFilter {
                flags: SEGMENT_REQUIRE_POS | SEGMENT_IGNORE_EMPTY | SEGMENT_SCAN,
                ..Default::default()
            },
        )?;
        let desc = self.t.b_desc_idx;
        while self.seg_reader_step(&mut csr)? {
            let a = &csr.doclist;
            let end = csr.n_doclist;
            let (mut docid, k) = get_varint(a, 0);
            let mut p = k;
            let mut i_col = 0i32;
            let mut i_pos = 0u64;
            while p < end {
                let (v, k) = get_varint_u(a, p);
                p += k;
                if p < end {
                    if v == 0 || v == 1 {
                        i_col = 0;
                        i_pos = 0;
                        if v != 0 {
                            let (c, k) = get_varint32(a, p);
                            p += k;
                            i_col = c;
                        } else {
                            let (d, k) = get_varint_u(a, p);
                            p += k;
                            docid = if desc {
                                (docid as u64).wrapping_sub(d) as i64
                            } else {
                                (docid as u64).wrapping_add(d) as i64
                            };
                        }
                    } else {
                        i_pos = i_pos.wrapping_add(v - 2);
                        if i_pos > 0x7FFF_FFFF {
                            return Err(ErrorCode::CORRUPT_VTAB);
                        }
                        cksum ^= checksum_entry(
                            &csr.term,
                            i_langid,
                            i_index,
                            docid,
                            i_col,
                            i_pos as i32,
                        );
                    }
                }
            }
        }
        Ok(cksum)
    }

    /// `sqlite3Fts3IntegrityCheck`: whether the index matches the content.
    pub(crate) fn integrity_check(&mut self) -> R<bool> {
        let contentless = matches!(&self.t.content_tbl, Some(c) if c.is_empty());
        let mut cksum1 = 0u64;
        let mut cksum2 = 0u64;
        let mut rc = ErrorCode::OK;
        match self.take(SQL_SELECT_ALL_LANGID) {
            Ok(mut st) => {
                let prev = self.t.i_prev_langid;
                let n_index = self.t.index.len() as i32;
                st.bind_int(self.db, 1, prev);
                st.bind_int(self.db, 2, n_index);
                while rc == ErrorCode::OK && step(&mut st, self.db) == ErrorCode::ROW {
                    let i_langid = st.column_int(self.db, 0);
                    for i in 0..n_index {
                        if rc != ErrorCode::OK {
                            break;
                        }
                        match self.checksum_index(i_langid, i) {
                            Ok(c) => cksum1 ^= c,
                            Err(e) => rc = e,
                        }
                    }
                }
                let rc2 = st.reset(self.db);
                self.put(SQL_SELECT_ALL_LANGID, st);
                if rc == ErrorCode::OK {
                    rc = rc2;
                }
            }
            Err(e) => rc = e,
        }
        if rc == ErrorCode::OK && !contentless {
            let sql = mprintf(b"SELECT %s", &[Arg::from(&self.t.read_exprlist[..])]);
            match prepare_stmt(self.db, &sql, false, true) {
                Ok(mut st) => {
                    let n_col = self.t.cols.len();
                    while rc == ErrorCode::OK && step(&mut st, self.db) == ErrorCode::ROW {
                        let docid = st.column_int64(self.db, 0);
                        let i_lang = langid_from_select(self.t, &mut st, self.db);
                        for i_col in 0..n_col {
                            if rc != ErrorCode::OK {
                                break;
                            }
                            if self.t.not_indexed[i_col] {
                                continue;
                            }
                            let text = st.column_text(self.db, i_col as i32 + 1);
                            let t = &*self.t;
                            let z = text.as_deref().unwrap_or(b"");
                            let z = &z[..z.iter().position(|&c| c == 0).unwrap_or(z.len())];
                            let opened = open_tokenizer(&*t.module, &*t.tokenizer, i_lang, z);
                            match opened {
                                Ok(mut c) => loop {
                                    match c.next() {
                                        Ok(Some(tk)) => {
                                            cksum2 ^= checksum_entry(
                                                tk.text,
                                                i_lang,
                                                0,
                                                docid,
                                                i_col as i32,
                                                tk.pos,
                                            );
                                            for (i, ix) in t.index.iter().enumerate().skip(1) {
                                                if ix.n_prefix as usize <= tk.text.len() {
                                                    cksum2 ^= checksum_entry(
                                                        &tk.text[..ix.n_prefix as usize],
                                                        i_lang,
                                                        i as i32,
                                                        docid,
                                                        i_col as i32,
                                                        tk.pos,
                                                    );
                                                }
                                            }
                                        }
                                        Ok(None) => break,
                                        Err(e) => {
                                            rc = e;
                                            break;
                                        }
                                    }
                                },
                                Err(e) => rc = e,
                            }
                        }
                    }
                    st.finalize(self.db);
                }
                Err(e) => rc = e,
            }
        }
        if rc == ErrorCode::CORRUPT_VTAB {
            return Ok(false);
        }
        ok(rc)?;
        Ok(contentless || cksum1 == cksum2)
    }

    /// `fts3SpecialInsert`: the commands written to the hidden column.
    fn special_insert(&mut self, val: &mut Mem) -> R<()> {
        let z = val.value_text(Encoding::Utf8).map(<[u8]>::to_vec);
        let Some(z) = z else {
            return Err(ErrorCode::NOMEM);
        };
        let n = z.len();
        let is = |k: &str| n >= k.len() && z[..k.len()].eq_ignore_ascii_case(k.as_bytes());
        if n == 8 && is("optimize") {
            self.do_optimize(false)
        } else if n == 7 && is("rebuild") {
            self.do_rebuild()
        } else if n == 15 && is("integrity-check") {
            if self.integrity_check()? {
                Ok(())
            } else {
                Err(ErrorCode::CORRUPT_VTAB)
            }
        } else if n > 6 && is("merge=") {
            self.do_incrmerge(&z[6..])
        } else if n > 10 && is("automerge=") {
            self.do_autoincrmerge(&z[10..])
        } else if n == 5 && is("flush") {
            self.pending_terms_flush()
        } else if super::test_interface() {
            if n > 9 && is("nodesize=") {
                let v = atoi(&z[9..]);
                if v >= 24 && v <= self.t.n_pgsz - 35 {
                    self.t.n_node_size = v;
                }
                Ok(())
            } else if n > 11 && is("maxpending=") {
                let v = atoi(&z[11..]);
                if (64..=MAX_PENDING_DATA).contains(&v) {
                    self.t.n_max_pending_data = v;
                }
                Ok(())
            } else if n > 21 && is("test-no-incr-doclist=") {
                self.t.b_no_incr_doclist = atoi(&z[21..]) != 0;
                Ok(())
            } else if n > 11 && is("mergecount=") {
                let v = atoi(&z[11..]);
                if (4..=MERGE_COUNT).contains(&v) && v & 1 == 0 {
                    self.t.n_merge_count = v;
                }
                Ok(())
            } else {
                Err(ErrorCode::ERROR)
            }
        } else {
            Err(ErrorCode::ERROR)
        }
    }

    /// `fts3DeleteByRowid`
    fn delete_by_rowid(&mut self, rowid: &Mem, n_chng: &mut i32, del: &mut [u32]) -> R<()> {
        let found = self.delete_terms(rowid, del)?;
        if found {
            if self.is_empty(rowid)? {
                self.delete_all(true)?;
                *n_chng = 0;
                del.iter_mut().for_each(|x| *x = 0);
            } else {
                *n_chng -= 1;
                let mut rc = ErrorCode::OK;
                let vals = [rowid.clone()];
                if self.t.content_tbl.is_none() {
                    self.sql_exec(&mut rc, SQL_DELETE_CONTENT, Some(&vals));
                }
                if self.t.b_has_docsize {
                    self.sql_exec(&mut rc, SQL_DELETE_DOCSIZE, Some(&vals));
                }
                ok(rc)?;
            }
        }
        Ok(())
    }

    /// `sqlite3Fts3UpdateMethod`: `Ok(rowid)` of the row inserted.
    pub(crate) fn update(&mut self, vals: &mut [Mem]) -> R<i64> {
        let r = self.update_inner(vals);
        self.segments_close();
        r
    }

    fn update_inner(&mut self, vals: &mut [Mem]) -> R<i64> {
        let n_arg = vals.len();
        let n_col = self.t.cols.len();
        let mut rowid = 0i64;
        if n_arg > 1
            && vals[0].value_type() == datatype::NULL
            && vals[n_col + 2].value_type() != datatype::NULL
        {
            let mut v = vals[n_col + 2].clone();
            self.special_insert(&mut v)?;
            return Ok(rowid);
        }
        if n_arg > 1 && (vals[2 + n_col + 2].int_value() as i32) < 0 {
            return Err(ErrorCode::CONSTRAINT);
        }
        // sizes of the deleted ([0..n_col+1]) and inserted documents
        let mut del = vec![0u32; n_col + 1];
        let mut ins = vec![0u32; n_col + 1];
        let mut n_chng = 0i32;
        let mut b_insert_done = false;
        self.writelock()?;
        if n_arg > 1 && self.t.content_tbl.is_none() {
            let mut new_rowid = &vals[3 + n_col];
            if new_rowid.value_type() == datatype::NULL {
                new_rowid = &vals[1];
            }
            if new_rowid.value_type() != datatype::NULL
                && (vals[0].value_type() == datatype::NULL
                    || vals[0].int_value() != new_rowid.int_value())
            {
                if self.db.vtab_on_conflict() == 5 {
                    let nr = new_rowid.clone();
                    self.delete_by_rowid(&nr, &mut n_chng, &mut del)?;
                } else {
                    rowid = self.insert_data(vals)?;
                    b_insert_done = true;
                }
            }
        }
        if vals[0].value_type() != datatype::NULL {
            let old = vals[0].clone();
            self.delete_by_rowid(&old, &mut n_chng, &mut del)?;
        }
        let mut rc = ErrorCode::OK;
        if n_arg > 1 {
            let i_langid = vals[2 + n_col + 2].int_value() as i32;
            if !b_insert_done {
                match self.insert_data(vals) {
                    Ok(r) => rowid = r,
                    Err(ErrorCode::CONSTRAINT) if self.t.content_tbl.is_none() => {
                        rc = ErrorCode::CORRUPT_VTAB;
                    }
                    Err(e) => rc = e,
                }
            }
            if rc == ErrorCode::OK {
                rc = rc_of(&self.pending_terms_docid(false, i_langid, rowid));
            }
            if rc == ErrorCode::OK {
                rc = rc_of(&self.insert_terms(i_langid, vals, &mut ins));
            }
            if self.t.b_has_docsize {
                self.insert_docsize(&mut rc, &ins);
            }
            n_chng += 1;
        }
        if self.t.b_fts4 {
            self.update_doc_totals(&mut rc, &ins, &del, n_chng);
        }
        ok(rc)?;
        Ok(rowid)
    }

    /// `fts3Writelock`
    fn writelock(&mut self) -> R<()> {
        if self.t.n_pending_data == 0 {
            self.with_stmt(SQL_DELETE_SEGDIR_LEVEL, None, |st, w| {
                st.bind_null(w.db, 1);
                step(st, w.db);
                ok(st.reset(w.db))
            })?;
        }
        Ok(())
    }
}

/// `fts3IncrmergeHintPop`: remove the last (level, count) pair of the
/// hint; the result code and the pair.
fn hint_pop(hint: &mut Vec<u8>) -> (R<()>, i64, i32) {
    let n_hint = hint.len();
    if n_hint == 0 || hint[n_hint - 1] & 0x80 != 0 {
        return (Err(ErrorCode::CORRUPT_VTAB), 0, 0);
    }
    let mut i = n_hint - 1;
    while i > 0 && hint[i - 1] & 0x80 != 0 {
        i -= 1;
    }
    if i == 0 {
        return (Err(ErrorCode::CORRUPT_VTAB), 0, 0);
    }
    i -= 1;
    while i > 0 && hint[i - 1] & 0x80 != 0 {
        i -= 1;
    }
    let start = i;
    let (lvl, k) = get_varint(hint, i);
    i += k;
    let (n, k) = get_varint32(hint, i);
    i += k;
    hint.truncate(start);
    if i != n_hint {
        return (Err(ErrorCode::CORRUPT_VTAB), lvl, n);
    }
    (Ok(()), lvl, n)
}
