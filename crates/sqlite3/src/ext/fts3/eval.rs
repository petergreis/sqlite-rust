//! The evaluation of MATCH expressions (the second half of `fts3.c`):
//! loading or iterating the doclist of each phrase, merging them by the
//! operators of the expression, the deferred tokens, and the per-phrase
//! statistics and position lists the auxiliary functions use.

use std::sync::{Arc, Mutex};

use super::doclist::{
    columnlist_copy, count_docids, docid_cmp, doclist_next, doclist_or_merge, doclist_phrase_merge,
    doclist_prev, get_varint, get_varint32, poslist_copy, poslist_near_merge, poslist_phrase_merge,
    rd, BUFFER_PADDING,
};
use super::expr::{Expr, AND, NEAR, NOT, OR, PHRASE};
use super::table::*;
use super::tokenizer::open_tokenizer;
use super::write::{
    pending_list_append, pending_list_append_varint, MultiSegReader, SegFilter, SEGCURSOR_ALL,
    SEGMENT_COLUMN_FILTER, SEGMENT_FIRST, SEGMENT_IGNORE_EMPTY, SEGMENT_PREFIX,
    SEGMENT_REQUIRE_POS,
};
use crate::error::ErrorCode;
use crate::printf::Arg;
use crate::vdbe::api::Statement;

/// `MAX_INCR_PHRASE_TOKENS`
const MAX_INCR_PHRASE_TOKENS: usize = 4;

// Search strategies (`FTS3_*_SEARCH`).
pub(crate) const FULLSCAN_SEARCH: i32 = 0;
pub(crate) const DOCID_SEARCH: i32 = 1;
pub(crate) const FULLTEXT_SEARCH: i32 = 2;

/// Where the position list of a phrase's current row is (`pList`).
#[derive(Debug, Default, Clone)]
pub enum ListLoc {
    /// `pList==0`
    #[default]
    None,
    /// In the phrase's `aAll`, at this offset.
    All(usize),
    /// In its own buffer (`bFreeList`, or a copy of data C points to).
    Own(Vec<u8>),
    /// A copy of a list in the node of a segment reader of the phrase's
    /// first token (the reader's `iIdx` and the offset), where changes are
    /// written back.
    Seg(i32, usize, Vec<u8>),
}

/// `Fts3Doclist`
#[derive(Debug, Default)]
pub struct Doclist {
    /// `aAll` (`None`: NULL), followed by zeros.
    pub all: Option<Vec<u8>>,
    /// `nAll`
    pub n_all: usize,
    /// `pNextDocid`
    pub next_docid: Option<usize>,
    /// `iDocid`
    pub docid: i64,
    /// `pList`
    pub list: ListLoc,
    /// `nList`
    pub n_list: usize,
}

impl Doclist {
    /// The bytes of `aAll`.
    pub fn all(&self) -> &[u8] {
        self.all.as_deref().unwrap_or(&[])
    }

    /// The bytes from `pList` on (empty if `pList` is NULL).
    pub fn list(&self) -> &[u8] {
        match &self.list {
            ListLoc::None => &[],
            ListLoc::All(o) => {
                let a = self.all();
                &a[(*o).min(a.len())..]
            }
            ListLoc::Own(v) | ListLoc::Seg(_, _, v) => v,
        }
    }

    /// Whether `pList` is not NULL.
    pub fn has_list(&self) -> bool {
        !matches!(self.list, ListLoc::None)
    }

    /// `memset(pList, 0, n)`
    fn zero_list(&mut self, n: usize) {
        match &mut self.list {
            ListLoc::None => {}
            ListLoc::All(o) => {
                if let Some(a) = self.all.as_mut() {
                    let e = (*o + n).min(a.len());
                    a[(*o).min(e)..e].iter_mut().for_each(|b| *b = 0);
                }
            }
            ListLoc::Own(v) | ListLoc::Seg(_, _, v) => {
                let e = n.min(v.len());
                v[..e].iter_mut().for_each(|b| *b = 0);
            }
        }
    }

    /// Write `data` at `pList` (within the list's bytes).
    fn write_list(&mut self, data: &[u8]) {
        match &mut self.list {
            ListLoc::None => {}
            ListLoc::All(o) => {
                if let Some(a) = self.all.as_mut() {
                    for (i, b) in data.iter().enumerate() {
                        if let Some(x) = a.get_mut(*o + i) {
                            *x = *b;
                        }
                    }
                }
            }
            ListLoc::Own(v) | ListLoc::Seg(_, _, v) => {
                if v.len() < data.len() {
                    v.resize(data.len(), 0);
                }
                v[..data.len()].copy_from_slice(data);
            }
        }
    }
}

/// The evaluation state of `Fts3Phrase`.
#[derive(Debug, Default)]
pub struct PhraseState {
    /// `doclist`
    pub doclist: Doclist,
    /// `bIncr`
    pub b_incr: bool,
    /// `iDoclistToken`
    pub i_doclist_token: i32,
    /// `pOrPoslist` (an offset in `doclist.all`)
    pub or_poslist: Option<usize>,
    /// `iOrDocid`
    pub i_or_docid: i64,
}

/// `Fts3DeferredToken`
#[derive(Debug)]
pub struct Deferred {
    /// The token (`pToken`): its node and index in the phrase.
    pub _node: usize,
    pub _i_token: usize,
    /// A copy of the token's text and flags.
    pub z: Vec<u8>,
    pub is_prefix: bool,
    pub b_first: bool,
    /// `iCol`
    pub i_col: i32,
    /// `pList`
    pub list: Option<PendingList>,
}

/// The state of an `Fts3Cursor`, which the auxiliary functions share.
pub struct CursorState {
    /// The table.
    pub table: Arc<Mutex<Fts3Table>>,
    /// `eSearch`
    pub e_search: i32,
    /// `isEof`
    pub is_eof: bool,
    /// `isRequireSeek`
    pub is_require_seek: bool,
    /// `bSeekStmt`
    pub b_seek_stmt: bool,
    /// `pStmt`
    pub stmt: Option<Statement>,
    /// `pExpr`
    pub expr: Option<Expr>,
    /// `iLangid`
    pub i_langid: i32,
    /// `pDeferred` (in the order made; C's list is the reverse).
    pub deferred: Vec<Deferred>,
    /// `iPrevId`
    pub i_prev_id: i64,
    /// `bDesc`
    pub b_desc: bool,
    /// `nRowAvg`
    pub n_row_avg: i32,
    /// `nDoc`
    pub n_doc: i64,
    /// `iMinDocid`
    pub i_min_docid: i64,
    /// `iMaxDocid`
    pub i_max_docid: i64,
    /// `isMatchinfoNeeded`
    pub is_matchinfo_needed: bool,
    /// `pMIBuffer`
    pub mi_buffer: Option<super::snippet::MiBuffer>,
}

impl CursorState {
    /// A cursor of table `table`, cleared.
    pub fn new(table: Arc<Mutex<Fts3Table>>) -> CursorState {
        CursorState {
            table,
            e_search: 0,
            is_eof: false,
            is_require_seek: false,
            b_seek_stmt: false,
            stmt: None,
            expr: None,
            i_langid: 0,
            deferred: Vec::new(),
            i_prev_id: 0,
            b_desc: false,
            n_row_avg: 0,
            n_doc: 0,
            i_min_docid: 0,
            i_max_docid: 0,
            is_matchinfo_needed: false,
            mi_buffer: None,
        }
    }

    fn expr(&mut self) -> &mut Expr {
        self.expr.as_mut().expect("expr")
    }

    fn ph(&mut self, i: usize) -> &mut super::expr::Phrase {
        self.expr().nodes[i].phrase.as_mut().expect("phrase")
    }

    fn st(&mut self, i: usize) -> &mut PhraseState {
        &mut self.ph(i).st
    }
}

/// `fts3TermSelectMerge` and `fts3TermSelectFinishMerge`: the doclists of
/// the terms a token matches, merged pairwise as a binary counter does.
#[derive(Default)]
struct TermSelect {
    out: [Option<Vec<u8>>; 16],
}

impl TermSelect {
    fn merge(&mut self, desc: bool, doclist: &[u8]) -> R<()> {
        if self.out[0].is_none() {
            self.out[0] = Some(doclist.to_vec());
            return Ok(());
        }
        let mut merge = doclist.to_vec();
        for i in 0..self.out.len() {
            match self.out[i].take() {
                None => {
                    self.out[i] = Some(merge);
                    return Ok(());
                }
                Some(o) => {
                    merge = doclist_or_merge(desc, &merge, &o)?;
                    if i + 1 == self.out.len() {
                        self.out[i] = Some(merge);
                        return Ok(());
                    }
                }
            }
        }
        Ok(())
    }

    fn finish(mut self, desc: bool) -> R<Option<Vec<u8>>> {
        let mut acc: Option<Vec<u8>> = None;
        for i in 0..self.out.len() {
            if let Some(o) = self.out[i].take() {
                acc = Some(match acc {
                    None => o,
                    Some(a) => doclist_or_merge(desc, &o, &a)?,
                });
            }
        }
        Ok(acc)
    }
}

impl W<'_> {
    /// `fts3TermSegReaderCursor`
    pub(crate) fn term_seg_reader_cursor(
        &mut self,
        i_langid: i32,
        term: &[u8],
        is_prefix: bool,
    ) -> (MultiSegReader, R<()>) {
        let n_term = term.len() as i32;
        let n_index = self.t.index.len();
        if is_prefix {
            for i in 1..n_index {
                if self.t.index[i].n_prefix == n_term {
                    let (mut c, r) = self.seg_reader_cursor(
                        i_langid,
                        i as i32,
                        SEGCURSOR_ALL,
                        Some(term),
                        false,
                        false,
                    );
                    c.b_lookup = true;
                    return (c, r);
                }
            }
            for i in 1..n_index {
                if self.t.index[i].n_prefix == n_term + 1 {
                    let (mut c, mut r) = self.seg_reader_cursor(
                        i_langid,
                        i as i32,
                        SEGCURSOR_ALL,
                        Some(term),
                        true,
                        false,
                    );
                    if r.is_ok() {
                        r = self.seg_reader_cursor_add(
                            i_langid,
                            0,
                            SEGCURSOR_ALL,
                            Some(term),
                            false,
                            false,
                            &mut c,
                        );
                    }
                    return (c, r);
                }
            }
        }
        let (mut c, r) =
            self.seg_reader_cursor(i_langid, 0, SEGCURSOR_ALL, Some(term), is_prefix, false);
        c.b_lookup = !is_prefix;
        (c, r)
    }

    /// `fts3TermSelect`: the doclist of a token (the union of the terms
    /// it matches), restricted to column `i_column` if it is one.
    fn term_select(
        &mut self,
        mut segcsr: MultiSegReader,
        z: &[u8],
        is_prefix: bool,
        b_first: bool,
        i_column: i32,
    ) -> R<Option<Vec<u8>>> {
        let n_col = self.t.cols.len() as i32;
        let mut flags = SEGMENT_IGNORE_EMPTY | SEGMENT_REQUIRE_POS;
        if is_prefix {
            flags |= SEGMENT_PREFIX;
        }
        if b_first {
            flags |= SEGMENT_FIRST;
        }
        if i_column < n_col {
            flags |= SEGMENT_COLUMN_FILTER;
        }
        let filter = SegFilter {
            term: Some(z.to_vec()),
            i_col: i_column,
            flags,
        };
        let desc = self.t.b_desc_idx;
        let mut tsc = TermSelect::default();
        self.seg_reader_start(&mut segcsr, filter)?;
        while self.seg_reader_step(&mut segcsr)? {
            tsc.merge(desc, &segcsr.doclist[..segcsr.n_doclist])?;
        }
        tsc.finish(desc)
    }

    /// `fts3CursorSeekStmt`: the cursor's statement on the content table.
    pub(crate) fn cursor_seek_stmt(&mut self, c: &mut CursorState) -> R<()> {
        if c.stmt.is_none() {
            if let Some(st) = self.t.seek_stmt.take() {
                c.stmt = Some(st);
            } else {
                let sql = mprintf(
                    b"SELECT %s WHERE rowid = ?",
                    &[Arg::from(&self.t.read_exprlist[..])],
                );
                self.t.b_lock += 1;
                let r = prepare_stmt(self.db, &sql, true, true);
                self.t.b_lock -= 1;
                c.stmt = Some(r?);
            }
            c.b_seek_stmt = true;
        }
        Ok(())
    }

    /// `fts3CursorSeek`: load the cursor's row from the content table,
    /// if it is not loaded.
    pub(crate) fn cursor_seek(&mut self, c: &mut CursorState) -> R<()> {
        if c.is_require_seek {
            self.cursor_seek_stmt(c)?;
            let st = c.stmt.as_mut().expect("stmt");
            self.t.b_lock += 1;
            st.bind_int64(self.db, 1, c.i_prev_id);
            c.is_require_seek = false;
            if step(st, self.db) == ErrorCode::ROW {
                self.t.b_lock -= 1;
                return Ok(());
            }
            self.t.b_lock -= 1;
            let rc = st.reset(self.db);
            if rc == ErrorCode::OK && self.t.content_tbl.is_none() {
                c.is_eof = true;
                return Err(ErrorCode::CORRUPT_VTAB);
            }
            return ok(rc);
        }
        Ok(())
    }

    /// `fts3CursorFinalizeStmt`
    pub(crate) fn cursor_finalize_stmt(&mut self, c: &mut CursorState) {
        if c.b_seek_stmt {
            if self.t.seek_stmt.is_none() {
                if let Some(mut st) = c.stmt.take() {
                    st.reset(self.db);
                    self.t.seek_stmt = Some(st);
                }
            }
            c.b_seek_stmt = false;
        }
        if let Some(st) = c.stmt.take() {
            st.finalize(self.db);
        }
    }

    /// `fts3ClearCursor`
    pub(crate) fn clear_cursor(&mut self, c: &mut CursorState) {
        self.cursor_finalize_stmt(c);
        c.deferred.clear();
        c.mi_buffer = None;
        c.expr = None;
        let table = c.table.clone();
        *c = CursorState::new(table);
    }

    // -----------------------------------------------------------------------
    // Deferred tokens (fts3_write.c)
    // -----------------------------------------------------------------------

    /// `sqlite3Fts3CacheDeferredDoclists`: tokenize the current row and
    /// build the position list of each deferred token.
    fn cache_deferred_doclists(&mut self, c: &mut CursorState) -> R<()> {
        if c.deferred.is_empty() {
            return Ok(());
        }
        let n_col = self.t.cols.len();
        let st = c.stmt.as_mut().expect("stmt");
        let docid = st.column_int64(self.db, 0);
        for i in 0..n_col {
            if self.t.not_indexed[i] {
                continue;
            }
            let text = st.column_text(self.db, i as i32 + 1);
            let z = text.as_deref().unwrap_or(b"");
            let z = &z[..z.iter().position(|&c| c == 0).unwrap_or(z.len())];
            let t = &*self.t;
            let mut tc = open_tokenizer(&*t.module, &*t.tokenizer, c.i_langid, z)?;
            loop {
                match tc.next() {
                    Ok(Some(tk)) => {
                        // C walks its list from the newest token.
                        for d in c.deferred.iter_mut().rev() {
                            if (d.i_col >= n_col as i32 || d.i_col == i as i32)
                                && (!d.b_first || tk.pos == 0)
                                && (d.z.len() == tk.text.len()
                                    || (d.is_prefix && d.z.len() < tk.text.len()))
                                && tk.text.starts_with(&d.z)
                            {
                                pending_list_append(
                                    &mut d.list,
                                    docid,
                                    i as i64,
                                    i64::from(tk.pos),
                                );
                            }
                        }
                    }
                    Ok(None) => break,
                    Err(e) => return Err(e),
                }
            }
        }
        for d in &mut c.deferred {
            if d.list.is_some() {
                pending_list_append_varint(&mut d.list, 0);
            }
        }
        Ok(())
    }
}

/// `sqlite3Fts3DeferredTokenList`: the position list of a deferred token
/// for the current row (`None` if it is not in it), with its size.
fn deferred_token_list(d: &Deferred) -> Option<(Vec<u8>, usize)> {
    let l = d.list.as_ref()?;
    let (_, n_skip) = get_varint(&l.data, 0);
    let mut v = l.data[n_skip.min(l.data.len())..].to_vec();
    let n = v.len();
    v.resize(v.len() + BUFFER_PADDING, 0);
    Some((v, n))
}

/// `fts3EvalPhraseMergeToken`
fn phrase_merge_token(desc: bool, p: &mut PhraseState, i_token: i32, list: Option<Vec<u8>>) {
    match list {
        None => {
            p.doclist.all = None;
            p.doclist.n_all = 0;
        }
        Some(l) if p.i_doclist_token < 0 => {
            p.doclist.n_all = l.len();
            p.doclist.all = Some(pad(l));
        }
        Some(_) if p.doclist.all.is_none() => {}
        Some(l) => {
            let cur = p.doclist.all.take().unwrap_or_default();
            let cur = &cur[..p.doclist.n_all];
            let out = if p.i_doclist_token < i_token {
                doclist_phrase_merge(desc, i_token - p.i_doclist_token, cur, &l)
            } else {
                doclist_phrase_merge(desc, p.i_doclist_token - i_token, &l, cur)
            };
            p.doclist.n_all = out.len();
            p.doclist.all = Some(pad(out));
        }
    }
    if i_token > p.i_doclist_token {
        p.i_doclist_token = i_token;
    }
}

/// A doclist followed by zeros (C's padding).
fn pad(mut v: Vec<u8>) -> Vec<u8> {
    v.resize(v.len() + BUFFER_PADDING + super::doclist::VARINT_MAX, 0);
    v
}

/// `fts3EvalDlPhraseNext`
fn dl_phrase_next(desc_idx: bool, dl: &mut Doclist, eof: &mut bool) {
    let start = match dl.next_docid {
        Some(p) => Some(p),
        None => dl.all.as_ref().map(|_| 0),
    };
    let n_all = dl.n_all;
    match start {
        Some(mut p) if p < n_all => {
            let a = dl.all.as_deref().unwrap_or(&[]);
            let (delta, k) = get_varint(a, p);
            p += k;
            if !desc_idx || dl.next_docid.is_none() {
                dl.docid = dl.docid.wrapping_add(delta);
            } else {
                dl.docid = dl.docid.wrapping_sub(delta);
            }
            let l = p;
            poslist_copy(None, a, &mut p);
            dl.n_list = p - l;
            while p < n_all && rd(a, p) == 0 {
                p += 1;
            }
            dl.list = ListLoc::All(l);
            dl.next_docid = Some(p);
            *eof = false;
        }
        _ => *eof = true,
    }
}

/// `TokenDoclist`
#[derive(Default, Clone)]
struct TokenDoclist {
    b_ignore: bool,
    docid: i64,
    list: Vec<u8>,
    n_list: usize,
}

impl W<'_> {
    /// `fts3EvalAllocateReaders`
    fn eval_allocate_readers(
        &mut self,
        c: &mut CursorState,
        e: Option<usize>,
        n_token: &mut i32,
        n_or: &mut i32,
        rc: &mut ErrorCode,
    ) {
        let Some(i) = e else { return };
        if *rc != ErrorCode::OK {
            return;
        }
        let node_type = c.expr().nodes[i].e_type;
        if node_type == PHRASE {
            let n = c.ph(i).tokens.len();
            *n_token += n as i32;
            for k in 0..n {
                let (z, pfx) = {
                    let t = &c.ph(i).tokens[k];
                    (t.z.clone(), t.is_prefix)
                };
                let (csr, r) = self.term_seg_reader_cursor(c.i_langid, &z, pfx);
                c.ph(i).tokens[k].segcsr = Some(Box::new(csr));
                if let Err(e) = r {
                    *rc = e;
                    return;
                }
            }
            c.st(i).i_doclist_token = -1;
        } else {
            if node_type == OR {
                *n_or += 1;
            }
            let (l, r) = (c.expr().nodes[i].left, c.expr().nodes[i].right);
            self.eval_allocate_readers(c, l, n_token, n_or, rc);
            self.eval_allocate_readers(c, r, n_token, n_or, rc);
        }
    }

    /// `fts3EvalPhraseLoad`
    fn eval_phrase_load(&mut self, c: &mut CursorState, i: usize) -> R<()> {
        let n = c.ph(i).tokens.len();
        let i_column = c.ph(i).i_column;
        let desc = self.t.b_desc_idx;
        for k in 0..n {
            let tok = &mut c.ph(i).tokens[k];
            if let Some(seg) = tok.segcsr.take() {
                let (z, pfx, first) = (tok.z.clone(), tok.is_prefix, tok.b_first);
                let l = self.term_select(*seg, &z, pfx, first, i_column)?;
                phrase_merge_token(desc, c.st(i), k as i32, l);
            }
        }
        Ok(())
    }

    /// `fts3EvalDeferredPhrase`
    fn eval_deferred_phrase(&mut self, c: &mut CursorState, i: usize) {
        let mut poslist: Option<Vec<u8>> = None;
        let mut n_poslist = 0usize;
        let mut i_prev: i32 = -1;
        let n = c.ph(i).tokens.len();
        for k in 0..n {
            let Some(di) = c.ph(i).tokens[k].deferred else {
                continue;
            };
            let list = deferred_token_list(&c.deferred[di]);
            let Some((list, n_list)) = list else {
                let d = &mut c.st(i).doclist;
                d.list = ListLoc::None;
                d.n_list = 0;
                return;
            };
            match poslist.take() {
                None => {
                    poslist = Some(list);
                    n_poslist = n_list;
                }
                Some(prev) => {
                    let mut out = Vec::new();
                    let (mut p1, mut p2) = (0usize, 0usize);
                    poslist_phrase_merge(
                        &mut out,
                        k as i32 - i_prev,
                        false,
                        true,
                        &prev,
                        &mut p1,
                        &list,
                        &mut p2,
                    );
                    if out.is_empty() {
                        let d = &mut c.st(i).doclist;
                        d.list = ListLoc::None;
                        d.n_list = 0;
                        return;
                    }
                    n_poslist = out.len();
                    poslist = Some(pad(out));
                }
            }
            i_prev = k as i32;
        }
        if i_prev >= 0 {
            let prev_id = c.i_prev_id;
            let st = c.st(i);
            let poslist = poslist.unwrap_or_default();
            let n_max_undeferred = st.i_doclist_token;
            if n_max_undeferred < 0 {
                st.doclist.list = ListLoc::Own(pad(poslist));
                st.doclist.n_list = n_poslist;
                st.doclist.docid = prev_id;
            } else {
                let cur = st.doclist.list().to_vec();
                let mut out = Vec::new();
                let (mut p1, mut p2) = (0usize, 0usize);
                let hit = if n_max_undeferred > i_prev {
                    poslist_phrase_merge(
                        &mut out,
                        n_max_undeferred - i_prev,
                        false,
                        true,
                        &poslist,
                        &mut p1,
                        &cur,
                        &mut p2,
                    )
                } else {
                    poslist_phrase_merge(
                        &mut out,
                        i_prev - n_max_undeferred,
                        false,
                        true,
                        &cur,
                        &mut p1,
                        &poslist,
                        &mut p2,
                    )
                };
                if hit {
                    st.doclist.n_list = out.len();
                    st.doclist.list = ListLoc::Own(pad(out));
                } else {
                    st.doclist.list = ListLoc::None;
                    st.doclist.n_list = 0;
                }
            }
        }
    }

    /// `fts3EvalPhraseStart`
    fn eval_phrase_start(&mut self, c: &mut CursorState, b_opt_ok: bool, i: usize) -> R<()> {
        let n = c.ph(i).tokens.len();
        let mut b_have_incr = false;
        let mut b_incr_ok = b_opt_ok
            && c.b_desc == self.t.b_desc_idx
            && n <= MAX_INCR_PHRASE_TOKENS
            && n > 0
            && !self.t.b_no_incr_doclist;
        if b_incr_ok {
            for t in &c.ph(i).tokens {
                if t.b_first || t.segcsr.as_ref().is_some_and(|s| !s.b_lookup) {
                    b_incr_ok = false;
                }
                if t.segcsr.is_some() {
                    b_have_incr = true;
                }
            }
        }
        if b_incr_ok && b_have_incr {
            let n_col = self.t.cols.len() as i32;
            let i_column = c.ph(i).i_column;
            let i_col = if i_column >= n_col { -1 } else { i_column };
            for k in 0..n {
                let tok = &mut c.ph(i).tokens[k];
                let z = tok.z.clone();
                if let Some(seg) = tok.segcsr.as_mut() {
                    self.msr_incr_start(seg, i_col, &z)?;
                }
            }
            c.st(i).b_incr = true;
            Ok(())
        } else {
            let r = self.eval_phrase_load(c, i);
            c.st(i).b_incr = false;
            r
        }
    }

    /// `incrPhraseTokenNext`
    fn incr_phrase_token_next(
        &mut self,
        c: &mut CursorState,
        i: usize,
        k: usize,
        p: &mut TokenDoclist,
        eof: &mut bool,
    ) -> R<()> {
        let desc_idx = self.t.b_desc_idx;
        if c.st(i).i_doclist_token == k as i32 {
            let dl = &mut c.st(i).doclist;
            dl_phrase_next(desc_idx, dl, eof);
            p.list = dl.list().to_vec();
            p.n_list = dl.n_list;
            p.docid = dl.docid;
        } else if let Some(mut seg) = c.ph(i).tokens[k].segcsr.take() {
            let r = self.msr_incr_next(&mut seg);
            c.ph(i).tokens[k].segcsr = Some(seg);
            match r? {
                Some((d, l, n, _)) => {
                    p.docid = d;
                    p.list = l;
                    p.n_list = n;
                }
                None => {
                    p.list.clear();
                    *eof = true;
                }
            }
        } else {
            p.b_ignore = true;
        }
        Ok(())
    }

    /// `fts3EvalIncrPhraseNext`
    fn eval_incr_phrase_next(
        &mut self,
        c: &mut CursorState,
        i: usize,
        eof_out: &mut bool,
    ) -> R<()> {
        let n = c.ph(i).tokens.len();
        let mut eof = false;
        let mut rc = Ok(());
        if n == 1 {
            let mut seg = c.ph(i).tokens[0].segcsr.take().expect("segcsr");
            let r = self.msr_incr_next(&mut seg);
            c.ph(i).tokens[0].segcsr = Some(seg);
            match r {
                Ok(Some((d, l, nl, loc))) => {
                    let dl = &mut c.st(i).doclist;
                    dl.docid = d;
                    dl.list = match loc {
                        Some((idx, off)) => ListLoc::Seg(idx, off, l),
                        None => ListLoc::Own(l),
                    };
                    dl.n_list = nl;
                }
                Ok(None) => {
                    c.st(i).doclist.list = ListLoc::None;
                    eof = true;
                }
                Err(e) => rc = Err(e),
            }
        } else {
            let desc = c.b_desc;
            let mut a: Vec<TokenDoclist> = vec![TokenDoclist::default(); MAX_INCR_PHRASE_TOKENS];
            while !eof {
                let mut b_max_set = false;
                let mut i_max = 0i64;
                let mut k = 0;
                while rc.is_ok() && k < n && !eof {
                    rc = self.incr_phrase_token_next(c, i, k, &mut a[k], &mut eof);
                    if !a[k].b_ignore && (!b_max_set || docid_cmp(desc, i_max, a[k].docid) < 0) {
                        i_max = a[k].docid;
                        b_max_set = true;
                    }
                    k += 1;
                }
                let mut k = 0;
                while k < n {
                    while rc.is_ok()
                        && !eof
                        && !a[k].b_ignore
                        && docid_cmp(desc, a[k].docid, i_max) < 0
                    {
                        rc = self.incr_phrase_token_next(c, i, k, &mut a[k], &mut eof);
                        if docid_cmp(desc, a[k].docid, i_max) > 0 {
                            i_max = a[k].docid;
                            k = 0;
                        }
                    }
                    k += 1;
                }
                if !eof && rc.is_ok() {
                    let last = &a[n - 1];
                    let mut doclist: Vec<u8> =
                        last.list.iter().copied().take(last.n_list + 1).collect();
                    doclist.resize(last.n_list + 1 + BUFFER_PADDING, 0);
                    let mut n_list = 0usize;
                    let mut kk = 0;
                    while kk < n - 1 {
                        if !a[kk].b_ignore {
                            let mut out = Vec::new();
                            let (mut pl, mut pr) = (0usize, 0usize);
                            let n_dist = (n - 1 - kk) as i32;
                            let res = poslist_phrase_merge(
                                &mut out,
                                n_dist,
                                false,
                                true,
                                &a[kk].list,
                                &mut pl,
                                &doclist,
                                &mut pr,
                            );
                            if !res {
                                break;
                            }
                            n_list = out.len();
                            out.resize(out.len() + BUFFER_PADDING, 0);
                            doclist = out;
                        }
                        kk += 1;
                    }
                    if kk == n - 1 {
                        let dl = &mut c.st(i).doclist;
                        dl.docid = i_max;
                        dl.list = ListLoc::Own(doclist);
                        dl.n_list = n_list;
                        break;
                    }
                }
                if rc.is_err() {
                    break;
                }
            }
        }
        *eof_out = eof;
        rc
    }

    /// `fts3EvalPhraseNext`
    fn eval_phrase_next(&mut self, c: &mut CursorState, i: usize, eof: &mut bool) -> R<()> {
        let desc_idx = self.t.b_desc_idx;
        if c.st(i).b_incr {
            self.eval_incr_phrase_next(c, i, eof)
        } else if c.b_desc != desc_idx && c.st(i).doclist.n_all != 0 {
            let dl = &mut c.st(i).doclist;
            let a = dl.all.take().unwrap_or_default();
            let mut nl = dl.n_list;
            doclist_prev(
                desc_idx,
                &a,
                dl.n_all,
                &mut dl.next_docid,
                &mut dl.docid,
                &mut nl,
                eof,
            );
            dl.n_list = nl;
            dl.all = Some(a);
            dl.list = match dl.next_docid {
                Some(o) => ListLoc::All(o),
                None => ListLoc::None,
            };
            Ok(())
        } else {
            dl_phrase_next(desc_idx, &mut c.st(i).doclist, eof);
            Ok(())
        }
    }

    /// `fts3EvalStartReaders`
    fn eval_start_readers(&mut self, c: &mut CursorState, e: Option<usize>, rc: &mut ErrorCode) {
        let Some(i) = e else { return };
        if *rc != ErrorCode::OK {
            return;
        }
        if c.expr().nodes[i].e_type == PHRASE {
            let n = c.ph(i).tokens.len();
            if n > 0 {
                let all = c.ph(i).tokens.iter().all(|t| t.deferred.is_some());
                c.expr().nodes[i].b_deferred = all;
            }
            *rc = rc_of(&self.eval_phrase_start(c, true, i));
        } else {
            let (l, r) = (c.expr().nodes[i].left, c.expr().nodes[i].right);
            self.eval_start_readers(c, l, rc);
            self.eval_start_readers(c, r, rc);
            let ex = c.expr();
            let ld = l.is_some_and(|x| ex.nodes[x].b_deferred);
            let rd_ = r.is_some_and(|x| ex.nodes[x].b_deferred);
            ex.nodes[i].b_deferred = ld && rd_;
        }
    }
}

/// `Fts3TokenAndCost`
struct TokenAndCost {
    node: usize,
    i_token: usize,
    /// `pToken` is still to be considered.
    live: bool,
    root: Option<usize>,
    n_ovfl: i32,
    i_col: i32,
}

impl W<'_> {
    /// `fts3EvalTokenCosts`
    #[allow(clippy::too_many_arguments)]
    fn eval_token_costs(
        &mut self,
        c: &mut CursorState,
        root: Option<usize>,
        e: usize,
        tc: &mut Vec<TokenAndCost>,
        ors: &mut Vec<usize>,
        rc: &mut ErrorCode,
    ) {
        if *rc != ErrorCode::OK {
            return;
        }
        let et = c.expr().nodes[e].e_type;
        if et == PHRASE {
            let n = c.ph(e).tokens.len();
            let i_col = c.ph(e).i_column;
            for k in 0..n {
                if *rc != ErrorCode::OK {
                    break;
                }
                let seg = c.ph(e).tokens[k].segcsr.take();
                let ovfl = match &seg {
                    Some(s) => self.msr_ovfl(s),
                    None => Ok(0),
                };
                c.ph(e).tokens[k].segcsr = seg;
                let n_ovfl = match ovfl {
                    Ok(v) => v,
                    Err(x) => {
                        *rc = x;
                        0
                    }
                };
                tc.push(TokenAndCost {
                    node: e,
                    i_token: k,
                    live: true,
                    root,
                    n_ovfl,
                    i_col,
                });
            }
        } else if et != NOT {
            let (l, r) = (c.expr().nodes[e].left, c.expr().nodes[e].right);
            let mut root = root;
            if et == OR {
                root = l;
                if let Some(x) = l {
                    ors.push(x);
                }
            }
            if let Some(l) = l {
                self.eval_token_costs(c, root, l, tc, ors, rc);
            }
            if et == OR {
                root = r;
                if let Some(x) = r {
                    ors.push(x);
                }
            }
            if let Some(r) = r {
                self.eval_token_costs(c, root, r, tc, ors, rc);
            }
        }
    }

    /// `fts3EvalAverageDocsize`
    fn eval_average_docsize(&mut self, c: &mut CursorState) -> R<i32> {
        if c.n_row_avg == 0 {
            let pgsz = i64::from(self.t.n_pgsz);
            let (n_doc, n_byte) = self.with_stmt(SQL_SELECT_STAT, None, |st, w| {
                st.bind_int(w.db, 1, 0);
                if step(st, w.db) != ErrorCode::ROW
                    || st.column_type(w.db, 0) != crate::vdbe::mem::datatype::BLOB
                {
                    let rc = st.reset(w.db);
                    return Err(if rc == ErrorCode::OK {
                        ErrorCode::CORRUPT_VTAB
                    } else {
                        rc
                    });
                }
                let a = st.column_blob(w.db, 0).unwrap_or_default();
                let mut n_doc = 0i64;
                let mut n_byte = 0i64;
                if !a.is_empty() {
                    let end = a.len();
                    let (v, k) = super::doclist::get_varint_bounded(&a, 0, end);
                    n_doc = v;
                    let mut p = k;
                    while p < end {
                        let (v, k) = super::doclist::get_varint_bounded(&a, p, end);
                        n_byte = v;
                        p += k;
                    }
                }
                if n_doc == 0 || n_byte == 0 {
                    st.reset(w.db);
                    return Err(ErrorCode::CORRUPT_VTAB);
                }
                ok(st.reset(w.db))?;
                Ok((n_doc, n_byte))
            })?;
            c.n_doc = n_doc;
            c.n_row_avg = (((n_byte / n_doc) + pgsz) / pgsz) as i32;
        }
        Ok(c.n_row_avg)
    }

    /// `fts3EvalSelectDeferred`
    fn eval_select_deferred(
        &mut self,
        c: &mut CursorState,
        root: Option<usize>,
        tc: &mut [TokenAndCost],
    ) -> R<()> {
        if self.t.content_tbl.is_some() {
            return Ok(());
        }
        let mut n_ovfl = 0;
        let mut n_token = 0;
        for t in tc.iter() {
            if t.root == root {
                n_ovfl += t.n_ovfl;
                n_token += 1;
            }
        }
        if n_ovfl == 0 || n_token < 2 {
            return Ok(());
        }
        let n_doc_size = self.eval_average_docsize(c)?;
        let mut n_min_est = 0i32;
        let mut n_load4 = 1i32;
        let desc = self.t.b_desc_idx;
        for ii in 0..n_token {
            let mut best: Option<usize> = None;
            for (k, t) in tc.iter().enumerate() {
                if t.live && t.root == root && best.map_or(true, |b| t.n_ovfl < tc[b].n_ovfl) {
                    best = Some(k);
                }
            }
            let Some(b) = best else { break };
            let (node, i_token, i_col, ovfl) =
                (tc[b].node, tc[b].i_token, tc[b].i_col, tc[b].n_ovfl);
            if ii != 0 && ovfl >= ((n_min_est + (n_load4 / 4) - 1) / (n_load4 / 4)) * n_doc_size {
                // Defer this token.
                let (z, pfx, first) = {
                    let t = &c.ph(node).tokens[i_token];
                    (t.z.clone(), t.is_prefix, t.b_first)
                };
                c.deferred.push(Deferred {
                    _node: node,
                    _i_token: i_token,
                    z,
                    is_prefix: pfx,
                    b_first: first,
                    i_col,
                    list: None,
                });
                let di = c.deferred.len() - 1;
                let t = &mut c.ph(node).tokens[i_token];
                t.deferred = Some(di);
                t.segcsr = None;
            } else {
                if ii < 12 {
                    n_load4 *= 4;
                }
                let n_ph_tokens = c.ph(node).tokens.len();
                if ii == 0 || (n_ph_tokens > 1 && ii != n_token - 1) {
                    let (z, pfx, first, seg) = {
                        let t = &mut c.ph(node).tokens[i_token];
                        (t.z.clone(), t.is_prefix, t.b_first, t.segcsr.take())
                    };
                    let l = match seg {
                        Some(s) => self.term_select(*s, &z, pfx, first, i_col)?,
                        None => None,
                    };
                    phrase_merge_token(desc, c.st(node), i_token as i32, l);
                    let dl = &c.st(node).doclist;
                    let n_count = count_docids(dl.all.as_deref().map(|a| &a[..dl.n_all]));
                    if ii == 0 || n_count < n_min_est {
                        n_min_est = n_count;
                    }
                }
            }
            tc[b].live = false;
        }
        Ok(())
    }

    /// `fts3EvalStart`
    pub(crate) fn eval_start(&mut self, c: &mut CursorState) -> R<()> {
        let mut rc = ErrorCode::OK;
        let mut n_token = 0;
        let mut n_or = 0;
        let root = c.expr.as_ref().and_then(|e| e.root);
        self.eval_allocate_readers(c, root, &mut n_token, &mut n_or, &mut rc);
        if rc == ErrorCode::OK && n_token > 1 && self.t.b_fts4 {
            let mut tc = Vec::new();
            let mut ors = Vec::new();
            if let Some(r) = root {
                self.eval_token_costs(c, None, r, &mut tc, &mut ors, &mut rc);
            }
            if rc == ErrorCode::OK {
                rc = rc_of(&self.eval_select_deferred(c, None, &mut tc));
                for &o in &ors {
                    if rc != ErrorCode::OK {
                        break;
                    }
                    rc = rc_of(&self.eval_select_deferred(c, Some(o), &mut tc));
                }
            }
        }
        self.eval_start_readers(c, root, &mut rc);
        ok(rc)
    }
}

/// `fts3EvalInvalidatePoslist`
fn invalidate_poslist(p: &mut PhraseState) {
    p.doclist.list = ListLoc::None;
    p.doclist.n_list = 0;
}

/// Write `data` at `off` in the node of the reader `idx` of the first
/// token of phrase `pi`.
fn write_back(c: &mut CursorState, pi: usize, idx: i32, off: usize, data: &[u8]) {
    let Some(seg) = c.ph(pi).tokens.first_mut().and_then(|t| t.segcsr.as_mut()) else {
        return;
    };
    if let Some(node) = seg
        .segs
        .iter_mut()
        .find(|s| s.i_idx == idx)
        .and_then(|s| s.node.as_mut())
    {
        for (i, b) in data.iter().enumerate() {
            if let Some(x) = node.get_mut(off + i) {
                *x = *b;
            }
        }
    }
}

impl W<'_> {
    /// `fts3EvalNearTrim`: trim the position list of the phrase at node
    /// `pi` to the positions near those of `poslist`; `poslist` becomes
    /// its list.
    fn eval_near_trim(
        &mut self,
        c: &mut CursorState,
        n_near: i32,
        poslist: &mut Vec<u8>,
        n_token: &mut i32,
        pi: usize,
    ) -> bool {
        let ph_n = c.ph(pi).tokens.len() as i32;
        let n1 = n_near + ph_n;
        let n2 = n_near + *n_token;
        let st = c.st(pi);
        let cur = st.doclist.list().to_vec();
        let mut out = Vec::new();
        let (mut p1, mut p2) = (0usize, 0usize);
        let res = poslist_near_merge(&mut out, n1, n2, poslist, &mut p1, &cur, &mut p2);
        if res {
            let n_new = out.len() as isize - 1;
            if n_new >= 0 && n_new as usize <= st.doclist.n_list {
                let n_new = n_new as usize;
                let n_list = st.doclist.n_list;
                let mut data = out.clone();
                if data.len() < n_list {
                    data.resize(n_list, 0);
                }
                st.doclist.write_list(&data);
                st.doclist.n_list = n_new;
                if let ListLoc::Seg(idx, off, _) = st.doclist.list {
                    // (C trims the list where it is, in the reader's node.)
                    write_back(c, pi, idx, off, &data);
                }
            }
            *poslist = c.st(pi).doclist.list().to_vec();
            *n_token = ph_n;
        }
        res
    }

    /// `fts3EvalNextRow`
    pub(crate) fn eval_next_row(&mut self, c: &mut CursorState, e: usize, rc: &mut ErrorCode) {
        if *rc != ErrorCode::OK || c.expr().nodes[e].b_eof {
            return;
        }
        let desc = c.b_desc;
        c.expr().nodes[e].b_start = true;
        let (et, l, r) = {
            let n = &c.expr().nodes[e];
            (n.e_type, n.left, n.right)
        };
        match et {
            NEAR | AND => {
                let (l, r) = (l.expect("left"), r.expect("right"));
                let (ld, rd_) = (c.expr().nodes[l].b_deferred, c.expr().nodes[r].b_deferred);
                if ld {
                    self.eval_next_row(c, r, rc);
                    let (d, f) = (c.expr().nodes[r].i_docid, c.expr().nodes[r].b_eof);
                    let n = &mut c.expr().nodes[e];
                    n.i_docid = d;
                    n.b_eof = f;
                } else if rd_ {
                    self.eval_next_row(c, l, rc);
                    let (d, f) = (c.expr().nodes[l].i_docid, c.expr().nodes[l].b_eof);
                    let n = &mut c.expr().nodes[e];
                    n.i_docid = d;
                    n.b_eof = f;
                } else {
                    self.eval_next_row(c, l, rc);
                    self.eval_next_row(c, r, rc);
                    loop {
                        let ex = c.expr();
                        if ex.nodes[l].b_eof || ex.nodes[r].b_eof || *rc != ErrorCode::OK {
                            break;
                        }
                        let diff = docid_cmp(desc, ex.nodes[l].i_docid, ex.nodes[r].i_docid);
                        if diff == 0 {
                            break;
                        }
                        if diff < 0 {
                            self.eval_next_row(c, l, rc);
                        } else {
                            self.eval_next_row(c, r, rc);
                        }
                    }
                    let ex = c.expr();
                    let d = ex.nodes[l].i_docid;
                    let f = ex.nodes[l].b_eof || ex.nodes[r].b_eof;
                    ex.nodes[e].i_docid = d;
                    ex.nodes[e].b_eof = f;
                    if et == NEAR && f {
                        if c.st(r).doclist.all.is_some() {
                            while *rc == ErrorCode::OK && !c.expr().nodes[r].b_eof {
                                let dl = &mut c.st(r).doclist;
                                let n = dl.n_list;
                                dl.zero_list(n);
                                self.eval_next_row(c, r, rc);
                            }
                        }
                        if c.expr().nodes[l].phrase.is_some() && c.st(l).doclist.all.is_some() {
                            while *rc == ErrorCode::OK && !c.expr().nodes[l].b_eof {
                                let dl = &mut c.st(l).doclist;
                                let n = dl.n_list;
                                dl.zero_list(n);
                                self.eval_next_row(c, l, rc);
                            }
                        }
                        c.expr().nodes[r].b_eof = true;
                        c.expr().nodes[l].b_eof = true;
                    }
                }
            }
            OR => {
                let (l, r) = (l.expect("left"), r.expect("right"));
                let ex = c.expr();
                let cmp = docid_cmp(desc, ex.nodes[l].i_docid, ex.nodes[r].i_docid);
                let (le, re) = (ex.nodes[l].b_eof, ex.nodes[r].b_eof);
                if re || (!le && cmp < 0) {
                    self.eval_next_row(c, l, rc);
                } else if le || cmp > 0 {
                    self.eval_next_row(c, r, rc);
                } else {
                    self.eval_next_row(c, l, rc);
                    self.eval_next_row(c, r, rc);
                }
                let ex = c.expr();
                let (le, re) = (ex.nodes[l].b_eof, ex.nodes[r].b_eof);
                ex.nodes[e].b_eof = le && re;
                let cmp = docid_cmp(desc, ex.nodes[l].i_docid, ex.nodes[r].i_docid);
                ex.nodes[e].i_docid = if re || (!le && cmp < 0) {
                    ex.nodes[l].i_docid
                } else {
                    ex.nodes[r].i_docid
                };
            }
            NOT => {
                let (l, r) = (l.expect("left"), r.expect("right"));
                if !c.expr().nodes[r].b_start {
                    self.eval_next_row(c, r, rc);
                }
                self.eval_next_row(c, l, rc);
                if !c.expr().nodes[l].b_eof {
                    loop {
                        let ex = c.expr();
                        if *rc != ErrorCode::OK
                            || ex.nodes[r].b_eof
                            || docid_cmp(desc, ex.nodes[l].i_docid, ex.nodes[r].i_docid) <= 0
                        {
                            break;
                        }
                        self.eval_next_row(c, r, rc);
                    }
                }
                let ex = c.expr();
                ex.nodes[e].i_docid = ex.nodes[l].i_docid;
                ex.nodes[e].b_eof = ex.nodes[l].b_eof;
            }
            _ => {
                invalidate_poslist(c.st(e));
                let mut eof = false;
                *rc = rc_of(&self.eval_phrase_next(c, e, &mut eof));
                let d = c.st(e).doclist.docid;
                let n = &mut c.expr().nodes[e];
                n.b_eof = eof;
                n.i_docid = d;
            }
        }
    }

    /// `fts3EvalNearTest`
    fn eval_near_test(&mut self, c: &mut CursorState, e: usize, rc: &mut ErrorCode) -> bool {
        let mut res = true;
        let ex = c.expr();
        let n = &ex.nodes[e];
        if *rc == ErrorCode::OK
            && n.e_type == NEAR
            && n.parent.map_or(true, |p| ex.nodes[p].e_type != NEAR)
        {
            // Find the left-most phrase.
            let mut p = e;
            while let Some(l) = ex.nodes[p].left {
                p = l;
            }
            let mut poslist = c.st(p).doclist.list().to_vec();
            let mut n_token = c.ph(p).tokens.len() as i32;
            let mut q = c.expr().nodes[p].parent;
            while res {
                let Some(pp) = q else { break };
                if c.expr().nodes[pp].e_type != NEAR {
                    break;
                }
                let right = c.expr().nodes[pp].right.expect("right");
                let n_near = c.expr().nodes[pp].n_near;
                res = self.eval_near_trim(c, n_near, &mut poslist, &mut n_token, right);
                q = c.expr().nodes[pp].parent;
            }
            let right = c.expr().nodes[e].right.expect("right");
            let mut poslist = c.st(right).doclist.list().to_vec();
            let mut n_token = c.ph(right).tokens.len() as i32;
            let mut q = c.expr().nodes[e].left;
            while res {
                let Some(pp) = q else { break };
                let parent = c.expr().nodes[pp].parent.expect("parent");
                let n_near = c.expr().nodes[parent].n_near;
                let target = if c.expr().nodes[pp].e_type == NEAR {
                    c.expr().nodes[pp].right.expect("right")
                } else {
                    pp
                };
                res = self.eval_near_trim(c, n_near, &mut poslist, &mut n_token, target);
                q = c.expr().nodes[pp].left;
            }
        }
        res
    }

    /// `fts3EvalTestExpr`
    fn eval_test_expr(&mut self, c: &mut CursorState, e: usize, rc: &mut ErrorCode) -> bool {
        let mut b_hit = true;
        if *rc != ErrorCode::OK {
            return b_hit;
        }
        let (et, l, r) = {
            let n = &c.expr().nodes[e];
            (n.e_type, n.left, n.right)
        };
        match et {
            NEAR | AND => {
                let (l, r) = (l.expect("left"), r.expect("right"));
                b_hit = self.eval_test_expr(c, l, rc)
                    && self.eval_test_expr(c, r, rc)
                    && self.eval_near_test(c, e, rc);
                let ex = c.expr();
                if !b_hit
                    && et == NEAR
                    && ex.nodes[e]
                        .parent
                        .map_or(true, |p| ex.nodes[p].e_type != NEAR)
                {
                    let prev = c.i_prev_id;
                    let mut p = e;
                    while c.expr().nodes[p].phrase.is_none() {
                        let rr = c.expr().nodes[p].right.expect("right");
                        if c.expr().nodes[rr].i_docid == prev {
                            invalidate_poslist(c.st(rr));
                        }
                        p = c.expr().nodes[p].left.expect("left");
                    }
                    if c.expr().nodes[p].i_docid == prev {
                        invalidate_poslist(c.st(p));
                    }
                }
            }
            OR => {
                let (l, r) = (l.expect("left"), r.expect("right"));
                let h1 = self.eval_test_expr(c, l, rc);
                let h2 = self.eval_test_expr(c, r, rc);
                b_hit = h1 || h2;
            }
            NOT => {
                let (l, r) = (l.expect("left"), r.expect("right"));
                b_hit = self.eval_test_expr(c, l, rc) && !self.eval_test_expr(c, r, rc);
            }
            _ => {
                let prev = c.i_prev_id;
                let n = &c.expr().nodes[e];
                let (b_def, docid, eof) = (n.b_deferred, n.i_docid, n.b_eof);
                let has_list = c.st(e).doclist.has_list();
                if !c.deferred.is_empty() && (b_def || (docid == prev && has_list)) {
                    if b_def {
                        invalidate_poslist(c.st(e));
                    }
                    self.eval_deferred_phrase(c, e);
                    b_hit = c.st(e).doclist.has_list();
                    c.expr().nodes[e].i_docid = prev;
                } else {
                    b_hit = !eof && docid == prev && c.st(e).doclist.n_list > 0;
                }
            }
        }
        b_hit
    }

    /// `sqlite3Fts3EvalTestDeferred`: whether the current row fails the
    /// parts of the expression that could only be tested with the row.
    pub(crate) fn eval_test_deferred(&mut self, c: &mut CursorState, rc: &mut ErrorCode) -> bool {
        let mut b_miss = false;
        if *rc == ErrorCode::OK {
            if !c.deferred.is_empty() {
                *rc = rc_of(&self.cursor_seek(c));
                if *rc == ErrorCode::OK {
                    *rc = rc_of(&self.cache_deferred_doclists(c));
                }
            }
            let root = c.expr().root.expect("root");
            b_miss = !self.eval_test_expr(c, root, rc);
            for d in &mut c.deferred {
                d.list = None;
            }
        }
        *rc == ErrorCode::OK && b_miss
    }

    /// `fts3EvalNext`
    pub(crate) fn eval_next(&mut self, c: &mut CursorState) -> R<()> {
        let mut rc = ErrorCode::OK;
        match c.expr.as_ref().and_then(|e| e.root) {
            None => c.is_eof = true,
            Some(root) => loop {
                if !c.is_require_seek {
                    if let Some(st) = c.stmt.as_mut() {
                        st.reset(self.db);
                    }
                }
                self.eval_next_row(c, root, &mut rc);
                let n = &c.expr().nodes[root];
                let (f, d) = (n.b_eof, n.i_docid);
                c.is_eof = f;
                c.is_require_seek = true;
                c.is_matchinfo_needed = true;
                c.i_prev_id = d;
                if c.is_eof || !self.eval_test_deferred(c, &mut rc) {
                    break;
                }
            },
        }
        if rc == ErrorCode::OK
            && ((!c.b_desc && c.i_prev_id > c.i_max_docid)
                || (c.b_desc && c.i_prev_id < c.i_min_docid))
        {
            c.is_eof = true;
        }
        ok(rc)
    }

    /// `fts3EvalRestart`
    fn eval_restart(&mut self, c: &mut CursorState, e: Option<usize>, rc: &mut ErrorCode) {
        let Some(i) = e else { return };
        if *rc != ErrorCode::OK {
            return;
        }
        if c.expr().nodes[i].phrase.is_some() {
            invalidate_poslist(c.st(i));
            if c.st(i).b_incr {
                for t in &mut c.ph(i).tokens {
                    if let Some(s) = t.segcsr.as_mut() {
                        W::msr_incr_restart(s);
                    }
                }
                *rc = rc_of(&self.eval_phrase_start(c, false, i));
            }
            let st = c.st(i);
            st.doclist.next_docid = None;
            st.doclist.docid = 0;
            st.or_poslist = None;
        }
        let (l, r) = {
            let n = c.expr().nm(i);
            n.i_docid = 0;
            n.b_eof = false;
            n.b_start = false;
            (n.left, n.right)
        };
        self.eval_restart(c, l, rc);
        self.eval_restart(c, r, rc);
    }

    /// `sqlite3Fts3MsrCancel`
    pub(crate) fn msr_cancel(&mut self, c: &mut CursorState, e: usize) -> R<()> {
        let mut rc = ErrorCode::OK;
        if !c.expr().nodes[e].b_eof {
            let docid = c.expr().nodes[e].i_docid;
            self.eval_restart(c, Some(e), &mut rc);
            while rc == ErrorCode::OK && c.expr().nodes[e].i_docid != docid {
                self.eval_next_row(c, e, &mut rc);
                if c.expr().nodes[e].b_eof {
                    rc = ErrorCode::CORRUPT_VTAB;
                }
            }
        }
        ok(rc)
    }
}

/// `fts3EvalUpdateCounts`
fn eval_update_counts(c: &mut CursorState, e: Option<usize>, n_col: i32) {
    let Some(i) = e else { return };
    if c.expr().nodes[i].phrase.is_some() && c.st(i).doclist.has_list() {
        let list = c.st(i).doclist.list().to_vec();
        let mut i_col = 0i32;
        let mut p = 0usize;
        loop {
            let mut ch = 0u8;
            let mut cnt = 0u32;
            while 0xFE & (rd(&list, p) | ch) != 0 {
                if ch & 0x80 == 0 {
                    cnt += 1;
                }
                ch = rd(&list, p) & 0x80;
                p += 1;
            }
            let mi = &mut c.expr().nodes[i].a_mi;
            let ic = i_col as usize;
            if let Some(x) = mi.get_mut(ic * 3 + 1) {
                *x = x.wrapping_add(cnt);
            }
            if let Some(x) = mi.get_mut(ic * 3 + 2) {
                *x = x.wrapping_add(u32::from(cnt > 0));
            }
            if rd(&list, p) == 0 {
                break;
            }
            p += 1;
            let (v, k) = get_varint32(&list, p);
            p += k;
            i_col = v;
            if i_col >= n_col || i_col < 0 {
                break;
            }
        }
    }
    let (l, r) = (c.expr().nodes[i].left, c.expr().nodes[i].right);
    eval_update_counts(c, l, n_col);
    eval_update_counts(c, r, n_col);
}

/// The phrase nodes under `e`, in the order `sqlite3Fts3ExprIterate`
/// visits them (which leaves out the right-hand side of a NOT).
pub(crate) fn expr_phrases(ex: &Expr, e: Option<usize>, out: &mut Vec<usize>) {
    let Some(i) = e else { return };
    let n = &ex.nodes[i];
    if n.e_type == PHRASE {
        out.push(i);
    } else {
        expr_phrases(ex, n.left, out);
        if n.e_type != NOT {
            expr_phrases(ex, n.right, out);
        }
    }
}

impl W<'_> {
    /// `fts3EvalGatherStats`
    fn eval_gather_stats(&mut self, c: &mut CursorState, e: usize) -> R<()> {
        let mut rc = ErrorCode::OK;
        if c.expr().nodes[e].a_mi.is_empty() {
            let n_col = self.t.cols.len();
            let mut root = e;
            loop {
                let ex = c.expr();
                match ex.nodes[root].parent {
                    Some(p) if ex.nodes[p].e_type == NEAR || ex.nodes[root].b_deferred => root = p,
                    _ => break,
                }
            }
            let prev_id = c.i_prev_id;
            let docid = c.expr().nodes[root].i_docid;
            let b_eof = c.expr().nodes[root].b_eof;
            let mut ph = Vec::new();
            expr_phrases(c.expr(), Some(root), &mut ph);
            for &p in &ph {
                c.expr().nodes[p].a_mi = vec![0u32; n_col * 3];
            }
            self.eval_restart(c, Some(root), &mut rc);
            while !c.is_eof && rc == ErrorCode::OK {
                loop {
                    if !c.is_require_seek {
                        if let Some(st) = c.stmt.as_mut() {
                            st.reset(self.db);
                        }
                    }
                    self.eval_next_row(c, root, &mut rc);
                    let n = &c.expr().nodes[root];
                    let (f, d, et) = (n.b_eof, n.i_docid, n.e_type);
                    c.is_eof = f;
                    c.is_require_seek = true;
                    c.is_matchinfo_needed = true;
                    c.i_prev_id = d;
                    if c.is_eof || et != NEAR || !self.eval_test_deferred(c, &mut rc) {
                        break;
                    }
                }
                if rc == ErrorCode::OK && !c.is_eof {
                    eval_update_counts(c, Some(root), n_col as i32);
                }
            }
            c.is_eof = false;
            c.i_prev_id = prev_id;
            if b_eof {
                c.expr().nodes[root].b_eof = b_eof;
            } else {
                self.eval_restart(c, Some(root), &mut rc);
                loop {
                    self.eval_next_row(c, root, &mut rc);
                    if c.expr().nodes[root].b_eof {
                        rc = ErrorCode::CORRUPT_VTAB;
                    }
                    if c.expr().nodes[root].i_docid == docid || rc != ErrorCode::OK {
                        break;
                    }
                }
            }
        }
        ok(rc)
    }

    /// `sqlite3Fts3EvalPhraseStats`: (hits, docs with hits) per column for
    /// phrase `e`, in `out[col*3+1]` and `out[col*3+2]`.
    pub(crate) fn eval_phrase_stats(
        &mut self,
        c: &mut CursorState,
        e: usize,
        out: &mut [u32],
    ) -> R<()> {
        let n_col = self.t.cols.len();
        let ex = c.expr();
        let parent_near = ex.nodes[e]
            .parent
            .is_some_and(|p| ex.nodes[p].e_type == NEAR);
        if ex.nodes[e].b_deferred && !parent_near {
            let nd = c.n_doc as u32;
            for i in 0..n_col {
                out[i * 3 + 1] = nd;
                out[i * 3 + 2] = nd;
            }
        } else {
            self.eval_gather_stats(c, e)?;
            let mi = &c.expr().nodes[e].a_mi;
            for i in 0..n_col {
                out[i * 3 + 1] = mi[i * 3 + 1];
                out[i * 3 + 2] = mi[i * 3 + 2];
            }
        }
        Ok(())
    }

    /// `sqlite3Fts3EvalPhrasePoslist`: the position list of phrase `e` in
    /// column `i_col` of the current row (from that column's data on), if
    /// it has one.
    pub(crate) fn eval_phrase_poslist(
        &mut self,
        c: &mut CursorState,
        e: usize,
        i_col: i32,
    ) -> R<Option<Vec<u8>>> {
        let n_col = self.t.cols.len() as i32;
        let desc_idx = self.t.b_desc_idx;
        let ph_col = c.ph(e).i_column;
        if ph_col < n_col && ph_col != i_col {
            return Ok(None);
        }
        let mut docid = c.expr().nodes[e].i_docid;
        let mut iter: Option<Vec<u8>> = if c.st(e).doclist.has_list() {
            Some(c.st(e).doclist.list().to_vec())
        } else {
            None
        };
        if docid != c.i_prev_id || c.expr().nodes[e].b_eof {
            let mut b_or = false;
            let mut b_tree_eof = false;
            let mut near = e;
            let mut p = c.expr().nodes[e].parent;
            while let Some(pp) = p {
                let n = &c.expr().nodes[pp];
                if n.e_type == OR {
                    b_or = true;
                }
                if n.e_type == NEAR {
                    near = pp;
                }
                if n.b_eof {
                    b_tree_eof = true;
                }
                p = n.parent;
            }
            if !b_or {
                return Ok(None);
            }
            let mut run = near;
            while c.expr().nodes[run].b_deferred {
                run = c.expr().nodes[run].parent.expect("parent");
            }
            let mut rc = ErrorCode::OK;
            if c.st(e).b_incr {
                let eof_save = c.expr().nodes[run].b_eof;
                self.eval_restart(c, Some(run), &mut rc);
                while rc == ErrorCode::OK && !c.expr().nodes[run].b_eof {
                    self.eval_next_row(c, run, &mut rc);
                    if !eof_save && c.expr().nodes[run].i_docid == docid {
                        break;
                    }
                }
                if rc == ErrorCode::OK && c.expr().nodes[run].b_eof != eof_save {
                    rc = ErrorCode::CORRUPT_VTAB;
                }
            }
            if b_tree_eof {
                while rc == ErrorCode::OK && !c.expr().nodes[run].b_eof {
                    self.eval_next_row(c, run, &mut rc);
                }
            }
            ok(rc)?;
            let mut b_match = true;
            let mut p = Some(near);
            let prev_id = c.i_prev_id;
            let b_desc = c.b_desc;
            while let Some(pi) = p {
                let test = if c.expr().nodes[pi].e_type == NEAR {
                    c.expr().nodes[pi].right.expect("right")
                } else {
                    pi
                };
                let st = c.st(test);
                let mut it = st.or_poslist;
                let mut id = st.i_or_docid;
                let n_all = st.doclist.n_all;
                let a = st.doclist.all().to_vec();
                let mut eof;
                if b_desc == desc_idx {
                    eof = n_all == 0 || it.is_some_and(|x| x >= n_all);
                    while (it.is_none() || docid_cmp(desc_idx, id, prev_id) < 0) && !eof {
                        doclist_next(desc_idx, &a, n_all, &mut it, &mut id, &mut eof);
                    }
                } else {
                    eof = n_all == 0 || it.is_some_and(|x| x == 0);
                    while (it.is_none() || docid_cmp(desc_idx, id, prev_id) > 0) && !eof {
                        let mut dummy = 0;
                        doclist_prev(desc_idx, &a, n_all, &mut it, &mut id, &mut dummy, &mut eof);
                    }
                }
                let st = c.st(test);
                st.or_poslist = it;
                st.i_or_docid = id;
                if eof || id != prev_id {
                    b_match = false;
                }
                p = c.expr().nodes[pi].left;
            }
            iter = if b_match {
                let st = c.st(e);
                st.or_poslist
                    .map(|o| st.doclist.all()[o.min(st.doclist.all().len())..].to_vec())
            } else {
                None
            };
            docid = prev_id;
        }
        let _ = docid;
        let Some(a) = iter else { return Ok(None) };
        let mut p = 0usize;
        let mut i_this;
        if rd(&a, 0) == 0x01 {
            p = 1;
            let (v, k) = get_varint32(&a, p);
            p += k;
            i_this = v;
        } else {
            i_this = 0;
        }
        while i_this < i_col {
            columnlist_copy(None, &a, &mut p);
            if rd(&a, p) == 0 {
                return Ok(None);
            }
            p += 1;
            let (v, k) = get_varint32(&a, p);
            p += k;
            i_this = v;
        }
        if rd(&a, p) == 0 {
            return Ok(None);
        }
        Ok(if i_col == i_this {
            Some(a[p..].to_vec())
        } else {
            None
        })
    }
}
