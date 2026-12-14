//! `fts3_snippet.c`: the `snippet()`, `offsets()` and `matchinfo()`
//! functions.

use super::doclist::{get_varint, get_varint32, get_varint_bounded, rd};
use super::eval::{expr_phrases, CursorState};
use super::main::code_err;
use super::table::*;
use super::tokenizer::open_tokenizer;
use crate::error::ErrorCode;
use crate::utf::Encoding;
use crate::vdbe::func::ConnFnResult;
use crate::vdbe::mem::datatype;
use crate::vdbe::Mem;

// matchinfo() format characters (`FTS3_MATCHINFO_*`).
const MI_NPHRASE: u8 = b'p';
const MI_NCOL: u8 = b'c';
const MI_NDOC: u8 = b'n';
const MI_AVGLENGTH: u8 = b'a';
const MI_LENGTH: u8 = b'l';
const MI_LCS: u8 = b's';
const MI_HITS: u8 = b'x';
const MI_LHITS: u8 = b'y';
const MI_LHITS_BM: u8 = b'b';
/// `FTS3_MATCHINFO_DEFAULT`
const MI_DEFAULT: &[u8] = b"pcx";

/// `MatchinfoBuffer`: the matchinfo() values of the first call for a
/// cursor (the "global" ones stay valid for the later calls), and the
/// format they were made for.
#[derive(Debug, Default)]
pub struct MiBuffer {
    format: Vec<u8>,
    n_phrase: i32,
    values: Vec<u32>,
}

/// The bytes of `z` before the first NUL (C's `strlen`).
fn cstr(z: &[u8]) -> &[u8] {
    &z[..z.iter().position(|&c| c == 0).unwrap_or(z.len())]
}

/// `fts3GetDeltaPosition`
fn get_delta_position(a: &[u8], p: &mut usize, pos: &mut i64) {
    let (v, k) = get_varint32(a, *p);
    *p += k;
    *pos += i64::from(v) - 2;
}

/// `SnippetPhrase`: the positions of a phrase in the column, read by two
/// cursors.
#[derive(Default, Clone)]
struct SnippetPhrase {
    n_token: i32,
    list: Option<Vec<u8>>,
    head: Option<usize>,
    i_head: i64,
    tail: Option<usize>,
    i_tail: i64,
}

/// `SnippetIter`
struct SnippetIter {
    n_snippet: i32,
    phrases: Vec<SnippetPhrase>,
    i_current: i32,
}

/// `SnippetFragment`
#[derive(Default, Clone, Copy)]
struct Fragment {
    i_col: i32,
    i_pos: i32,
    covered: u64,
    hlmask: u64,
}

/// `fts3SnippetAdvance`
fn snippet_advance(list: &[u8], iter: &mut Option<usize>, i_iter: &mut i64, i_next: i32) {
    if let Some(mut p) = *iter {
        let mut i = *i_iter;
        while i < i64::from(i_next) {
            if rd(list, p) & 0xFE == 0 {
                i = -1;
                *iter = None;
                *i_iter = i;
                return;
            }
            get_delta_position(list, &mut p, &mut i);
        }
        *i_iter = i;
        *iter = Some(p);
    }
}

impl SnippetIter {
    /// `fts3SnippetNextCandidate`: true at the end.
    fn next_candidate(&mut self) -> bool {
        if self.i_current < 0 {
            self.i_current = 0;
            let n = self.n_snippet;
            for ph in &mut self.phrases {
                let l = ph.list.clone().unwrap_or_default();
                snippet_advance(&l, &mut ph.head, &mut ph.i_head, n);
            }
        } else {
            let mut i_end = 0x7FFF_FFFFi64;
            for ph in &self.phrases {
                if ph.head.is_some() && ph.i_head < i_end {
                    i_end = ph.i_head;
                }
            }
            if i_end == 0x7FFF_FFFF {
                return true;
            }
            let i_start = i_end as i32 - self.n_snippet + 1;
            self.i_current = i_start;
            for ph in &mut self.phrases {
                let l = ph.list.clone().unwrap_or_default();
                snippet_advance(&l, &mut ph.head, &mut ph.i_head, i_end as i32 + 1);
                snippet_advance(&l, &mut ph.tail, &mut ph.i_tail, i_start);
            }
        }
        false
    }

    /// `fts3SnippetDetails`: (first token, score, phrases covered,
    /// highlight mask).
    fn details(&self, m_covered: u64) -> (i32, i32, u64, u64) {
        let i_start = i64::from(self.i_current);
        let n = i64::from(self.n_snippet);
        let mut score = 0;
        let mut cover = 0u64;
        let mut highlight = 0u64;
        for (i, ph) in self.phrases.iter().enumerate() {
            if let Some(mut p) = ph.tail {
                let l = ph.list.as_deref().unwrap_or(&[]);
                let mut i_csr = ph.i_tail;
                while i_csr < i_start + n && i_csr >= i_start {
                    let m_phrase = 1u64 << (i % 64);
                    let m_pos = 1u64.checked_shl((i_csr - i_start) as u32).unwrap_or(0);
                    if (cover | m_covered) & m_phrase != 0 {
                        score += 1;
                    } else {
                        score += 1000;
                    }
                    cover |= m_phrase;
                    let mut j = 0;
                    while j < ph.n_token && j < self.n_snippet {
                        highlight |= m_pos >> j;
                        j += 1;
                    }
                    if rd(l, p) & 0xFE == 0 {
                        break;
                    }
                    get_delta_position(l, &mut p, &mut i_csr);
                }
            }
        }
        (self.i_current, score, cover, highlight)
    }
}

/// The phrase nodes of the cursor's expression in `sqlite3Fts3ExprIterate`
/// order.
fn phrases(c: &CursorState) -> Vec<usize> {
    let mut v = Vec::new();
    if let Some(e) = &c.expr {
        expr_phrases(e, e.root, &mut v);
    }
    v
}

impl W<'_> {
    /// `fts3SnippetFindPositions` for every phrase.
    fn snippet_find_positions(
        &mut self,
        c: &mut CursorState,
        it: &mut SnippetIter,
        i_col: i32,
    ) -> R<()> {
        for (k, e) in phrases(c).into_iter().enumerate() {
            let ph = &mut it.phrases[k];
            ph.n_token = c.expr.as_ref().expect("expr").nodes[e]
                .phrase
                .as_ref()
                .expect("phrase")
                .tokens
                .len() as i32;
            let l = self.eval_phrase_poslist(c, e, i_col)?;
            if let Some(l) = l {
                let mut p = 0;
                let mut first = 0i64;
                get_delta_position(&l, &mut p, &mut first);
                if first < 0 {
                    return Err(ErrorCode::CORRUPT_VTAB);
                }
                ph.list = Some(l);
                ph.head = Some(p);
                ph.tail = Some(p);
                ph.i_head = first;
                ph.i_tail = first;
            }
        }
        Ok(())
    }

    /// `fts3BestSnippet`: the best fragment of column `i_col`, and its
    /// score.
    fn best_snippet(
        &mut self,
        c: &mut CursorState,
        n_snippet: i32,
        i_col: i32,
        m_covered: u64,
        m_seen: &mut u64,
    ) -> R<(Fragment, i32)> {
        let n_list = phrases(c).len();
        let mut it = SnippetIter {
            n_snippet,
            phrases: vec![SnippetPhrase::default(); n_list],
            i_current: -1,
        };
        self.snippet_find_positions(c, &mut it, i_col)?;
        self.snippet_find_positions(c, &mut it, i_col)?;
        for (i, ph) in it.phrases.iter().enumerate() {
            if ph.head.is_some() {
                *m_seen |= 1u64 << (i % 64);
            }
        }
        let mut f = Fragment {
            i_col,
            ..Default::default()
        };
        let mut best = -1;
        while !it.next_candidate() {
            let (pos, score, cover, hl) = it.details(m_covered);
            if score > best {
                f.i_pos = pos;
                f.hlmask = hl;
                f.covered = cover;
                best = score;
            }
        }
        Ok((f, best))
    }

    /// `fts3SnippetShift`
    fn snippet_shift(
        &mut self,
        i_langid: i32,
        n_snippet: i32,
        doc: &[u8],
        pos: &mut i32,
        hlmask: &mut u64,
    ) -> R<()> {
        let hl = *hlmask;
        if hl != 0 {
            let mut n_left = 0;
            while hl & (1u64 << n_left) == 0 {
                n_left += 1;
            }
            let mut n_right = 0;
            while hl & (1u64 << (n_snippet - 1 - n_right)) == 0 {
                n_right += 1;
            }
            let n_desired = (n_left - n_right) / 2;
            if n_desired > 0 {
                let t = &*self.t;
                let mut cur = open_tokenizer(&*t.module, &*t.tokenizer, i_langid, doc)?;
                let mut i_current = 0;
                let mut done = false;
                while i_current < n_snippet + n_desired {
                    match cur.next() {
                        Ok(Some(tk)) => i_current = tk.pos,
                        Ok(None) => {
                            done = true;
                            break;
                        }
                        Err(e) => return Err(e),
                    }
                }
                let n_shift = i32::from(done) + i_current - n_snippet;
                if n_shift > 0 {
                    *pos += n_shift;
                    *hlmask = hl >> n_shift;
                }
            }
        }
        Ok(())
    }

    /// `fts3SnippetText`: append fragment `f` to `out`.
    #[allow(clippy::too_many_arguments)]
    fn snippet_text(
        &mut self,
        c: &mut CursorState,
        f: &Fragment,
        i_fragment: usize,
        is_last: bool,
        n_snippet: i32,
        open: &[u8],
        close: &[u8],
        ellipsis: &[u8],
        out_opt: &mut Option<Vec<u8>>,
    ) -> R<()> {
        let i_col = f.i_col + 1;
        let st = c.stmt.as_mut().expect("stmt");
        let Some(doc) = st.column_text(self.db, i_col) else {
            if st.column_type(self.db, i_col) != datatype::NULL {
                return Err(ErrorCode::NOMEM);
            }
            return Ok(());
        };
        let n_doc = doc.len();
        let mut i_pos = f.i_pos;
        let mut hlmask = f.hlmask;
        let mut i_end = 0usize;
        let mut shift_done = false;
        let i_langid = c.i_langid;
        // Tokenize first; the shift tokenizes the document again.
        let toks: Vec<(i32, i32, i32)>;
        let mut err = None;
        {
            let t = &*self.t;
            let mut cur = open_tokenizer(&*t.module, &*t.tokenizer, i_langid, &doc)?;
            let mut v = Vec::new();
            loop {
                match cur.next() {
                    Ok(Some(tk)) => v.push((tk.start, tk.end, tk.pos)),
                    Ok(None) => break,
                    Err(e) => {
                        err = Some(e);
                        break;
                    }
                }
            }
            toks = v;
        }
        let out = out_opt.get_or_insert_with(Vec::new);
        let mut k = 0;
        loop {
            let Some(&(i_begin, i_fin, i_current)) = toks.get(k) else {
                if let Some(e) = err {
                    return Err(e);
                }
                // The last token of the snippet is the last of the column.
                out.extend_from_slice(cstr(&doc[i_end.min(n_doc)..]));
                break;
            };
            k += 1;
            let (i_begin, i_fin) = (i_begin.max(0) as usize, i_fin.max(0) as usize);
            if i_current < i_pos {
                continue;
            }
            if !shift_done {
                let d = doc[i_begin.min(n_doc)..].to_vec();
                self.snippet_shift(i_langid, n_snippet, &d, &mut i_pos, &mut hlmask)?;
                shift_done = true;
                if i_pos > 0 || i_fragment > 0 {
                    out.extend_from_slice(cstr(ellipsis));
                } else if i_begin > 0 {
                    out.extend_from_slice(&doc[..i_begin.min(n_doc)]);
                }
                if i_current < i_pos {
                    continue;
                }
            }
            if i_current >= i_pos + n_snippet {
                if is_last {
                    out.extend_from_slice(cstr(ellipsis));
                }
                break;
            }
            let hl = hlmask & 1u64.checked_shl((i_current - i_pos) as u32).unwrap_or(0) != 0;
            if i_current > i_pos {
                out.extend_from_slice(doc.get(i_end..i_begin).unwrap_or(&[]));
            }
            if hl {
                out.extend_from_slice(cstr(open));
            }
            out.extend_from_slice(doc.get(i_begin..i_fin).unwrap_or(&[]));
            if hl {
                out.extend_from_slice(cstr(close));
            }
            i_end = i_fin;
        }
        Ok(())
    }
}

/// `sqlite3Fts3Snippet`: the `snippet()` function.
pub(crate) fn snippet(
    c: &mut CursorState,
    w: &mut W<'_>,
    start: &[u8],
    end: &[u8],
    ellipsis: &[u8],
    i_col: i32,
    n_token: i32,
) -> ConnFnResult {
    if c.expr.is_none() {
        return Ok(Mem::from_text(b"", Encoding::Utf8));
    }
    let r = snippet_inner(c, w, start, end, ellipsis, i_col, n_token);
    w.segments_close();
    match r {
        Ok(Some(mut out)) => {
            out.truncate(cstr(&out).len());
            Ok(Mem::from_text(&out, Encoding::Utf8))
        }
        Ok(None) => Ok(Mem::null()),
        Err(rc) => Err(code_err(rc)),
    }
}

fn snippet_inner(
    c: &mut CursorState,
    w: &mut W<'_>,
    start: &[u8],
    end: &[u8],
    ellipsis: &[u8],
    i_col: i32,
    n_token: i32,
) -> R<Option<Vec<u8>>> {
    let n_col = w.t.cols.len() as i32;
    let mut frags = [Fragment::default(); 4];
    let mut n_snippet = 1;
    let mut n_ftoken;
    loop {
        let mut m_covered = 0u64;
        let mut m_seen = 0u64;
        n_ftoken = if n_token >= 0 {
            (n_token + n_snippet - 1) / n_snippet
        } else {
            -n_token
        };
        for f in frags.iter_mut().take(n_snippet as usize) {
            let mut best_score = -1;
            *f = Fragment::default();
            for i_read in 0..n_col {
                if i_col >= 0 && i_read != i_col {
                    continue;
                }
                let (sf, score) = w.best_snippet(c, n_ftoken, i_read, m_covered, &mut m_seen)?;
                if score > best_score {
                    *f = sf;
                    best_score = score;
                }
            }
            m_covered |= f.covered;
        }
        if m_seen == m_covered || n_snippet == 4 {
            break;
        }
        n_snippet += 1;
    }
    let mut out = None;
    #[allow(clippy::needless_range_loop)]
    for i in 0..n_snippet as usize {
        let f = frags[i];
        w.snippet_text(
            c,
            &f,
            i,
            i == n_snippet as usize - 1,
            n_ftoken,
            start,
            end,
            ellipsis,
            &mut out,
        )?;
    }
    Ok(out)
}

/// `TermOffset`
#[derive(Default, Clone)]
struct TermOffset {
    list: Option<Vec<u8>>,
    p: usize,
    i_pos: i64,
    i_off: i64,
}

/// `sqlite3Fts3Offsets`: the `offsets()` function.
pub(crate) fn offsets(c: &mut CursorState, w: &mut W<'_>) -> ConnFnResult {
    if c.expr.is_none() {
        return Ok(Mem::from_text(b"", Encoding::Utf8));
    }
    let r = offsets_inner(c, w);
    w.segments_close();
    match r {
        Ok(out) if out.is_empty() => Ok(Mem::null()),
        Ok(out) => Ok(Mem::from_text(&out[..out.len() - 1], Encoding::Utf8)),
        Err(rc) => Err(code_err(rc)),
    }
}

fn offsets_inner(c: &mut CursorState, w: &mut W<'_>) -> R<Vec<u8>> {
    let ph = phrases(c);
    let n_token: usize = ph
        .iter()
        .map(|&e| {
            c.expr.as_ref().expect("expr").nodes[e]
                .phrase
                .as_ref()
                .expect("phrase")
                .tokens
                .len()
        })
        .sum();
    let mut terms = vec![TermOffset::default(); n_token];
    // fts3ExprRestartIfCb
    for &e in &ph {
        let incr = c.expr.as_ref().expect("expr").nodes[e]
            .phrase
            .as_ref()
            .expect("phrase")
            .st
            .b_incr;
        if incr {
            w.msr_cancel(c, e)?;
            c.expr.as_mut().expect("expr").nodes[e]
                .phrase
                .as_mut()
                .expect("phrase")
                .st
                .b_incr = false;
        }
    }
    let n_col = w.t.cols.len() as i32;
    let mut out = Vec::new();
    for i_col in 0..n_col {
        // fts3ExprTermOffsetInit
        let mut it = 0;
        for &e in &ph {
            let l = w.eval_phrase_poslist(c, e, i_col)?;
            let n_term = c.expr.as_ref().expect("expr").nodes[e]
                .phrase
                .as_ref()
                .expect("phrase")
                .tokens
                .len();
            let mut i_pos = 0i64;
            let mut p = 0usize;
            if let Some(l) = &l {
                get_delta_position(l, &mut p, &mut i_pos);
            }
            for k in 0..n_term {
                terms[it] = TermOffset {
                    list: l.clone(),
                    p,
                    i_pos,
                    i_off: (n_term - k - 1) as i64,
                };
                it += 1;
            }
        }
        let st = c.stmt.as_mut().expect("stmt");
        let doc = st.column_text(w.db, i_col + 1);
        let Some(doc) = doc else {
            if st.column_type(w.db, i_col + 1) == datatype::NULL {
                continue;
            }
            return Err(ErrorCode::NOMEM);
        };
        let t = &*w.t;
        let mut cur = open_tokenizer(&*t.module, &*t.tokenizer, c.i_langid, &doc)?;
        let mut tok = match cur.next() {
            Ok(Some(tk)) => Some((tk.start, tk.end, tk.pos)),
            Ok(None) => None,
            Err(e) => return Err(e),
        };
        while let Some((mut i_start, mut i_end, mut i_current)) = tok {
            let mut min_pos = 0x7FFF_FFFFi64;
            let mut best: Option<usize> = None;
            for (i, tm) in terms.iter().enumerate() {
                if tm.list.is_some() && tm.i_pos - tm.i_off < min_pos {
                    min_pos = tm.i_pos - tm.i_off;
                    best = Some(i);
                }
            }
            let Some(b) = best else {
                break;
            };
            {
                let tm = &mut terms[b];
                let l = tm.list.take().unwrap_or_default();
                if rd(&l, tm.p) & 0xFE == 0 {
                    tm.list = None;
                } else {
                    get_delta_position(&l, &mut tm.p, &mut tm.i_pos);
                    tm.list = Some(l);
                }
            }
            let mut at_end = false;
            while i64::from(i_current) < min_pos {
                match cur.next() {
                    Ok(Some(tk)) => {
                        i_start = tk.start;
                        i_end = tk.end;
                        i_current = tk.pos;
                    }
                    Ok(None) => {
                        at_end = true;
                        break;
                    }
                    Err(e) => return Err(e),
                }
            }
            if at_end {
                if t.content_tbl.is_none() {
                    return Err(ErrorCode::CORRUPT_VTAB);
                }
                tok = None;
                continue;
            }
            out.extend(format!("{} {} {} {} ", i_col, b as i32, i_start, i_end - i_start).bytes());
            tok = Some((i_start, i_end, i_current));
        }
    }
    Ok(out)
}

/// The values a matchinfo() format character gives (`fts3MatchinfoSize`).
fn mi_size(n_col: i32, n_phrase: i32, c: u8) -> usize {
    let (n_col, n_phrase) = (n_col as usize, n_phrase as usize);
    match c {
        MI_NDOC | MI_NPHRASE | MI_NCOL => 1,
        MI_AVGLENGTH | MI_LENGTH | MI_LCS => n_col,
        MI_LHITS => n_col * n_phrase,
        MI_LHITS_BM => n_phrase * n_col.div_ceil(32),
        _ => n_col * n_phrase * 3,
    }
}

/// `fts3ColumnlistCount`
fn columnlist_count(a: &[u8], p: &mut usize) -> u32 {
    let mut c = 0u8;
    let mut n = 0;
    while 0xFE & (rd(a, *p) | c) != 0 {
        c = rd(a, *p) & 0x80;
        *p += 1;
        if c == 0 {
            n += 1;
        }
    }
    n
}

/// The `%_stat` totals: the number of documents and the varints of the
/// column sizes after it (`fts3MatchinfoSelectDoctotal`).
fn select_doctotal(w: &mut W<'_>) -> R<(i64, Vec<u8>)> {
    let blob = w.with_stmt(SQL_SELECT_STAT, None, |st, w| {
        st.bind_int(w.db, 1, 0);
        if step(st, w.db) != ErrorCode::ROW || st.column_type(w.db, 0) != datatype::BLOB {
            let rc = st.reset(w.db);
            return Err(if rc == ErrorCode::OK {
                ErrorCode::CORRUPT_VTAB
            } else {
                rc
            });
        }
        let b = st.column_blob(w.db, 0);
        st.reset(w.db);
        Ok(b)
    })?;
    let Some(a) = blob else {
        return Err(ErrorCode::CORRUPT_VTAB);
    };
    let (n_doc, k) = get_varint_bounded(&a, 0, a.len());
    if n_doc <= 0 || k > a.len() {
        return Err(ErrorCode::CORRUPT_VTAB);
    }
    Ok((n_doc, a[k..].to_vec()))
}

/// `fts3ExprLHitGather` (and `fts3ExprLHits`).
fn lhit_gather(
    c: &CursorState,
    e: usize,
    n_col: i32,
    n_tab_col: i32,
    flag: u8,
    out: &mut [u32],
) -> R<()> {
    let ex = c.expr.as_ref().expect("expr");
    let n = &ex.nodes[e];
    if !n.b_eof && n.i_docid == c.i_prev_id {
        if let (Some(l), Some(r)) = (n.left, n.right) {
            lhit_gather(c, l, n_col, n_tab_col, flag, out)?;
            lhit_gather(c, r, n_col, n_tab_col, flag, out)?;
        } else if let Some(ph) = &n.phrase {
            let i_start = if flag == MI_LHITS {
                n.i_phrase * n_col
            } else {
                n.i_phrase * ((n_col + 31) / 32)
            } as usize;
            if ph.st.doclist.has_list() {
                let a = ph.st.doclist.list();
                let mut p = 0;
                let mut i_col = 0i32;
                loop {
                    let n_hit = columnlist_count(a, &mut p);
                    if ph.i_column >= n_tab_col || ph.i_column == i_col {
                        if flag == MI_LHITS {
                            if let Some(x) = out.get_mut(i_start + i_col as usize) {
                                *x = n_hit;
                            }
                        } else if n_hit != 0 {
                            if let Some(x) = out.get_mut(i_start + i_col as usize / 32) {
                                *x |= 1u32 << (i_col & 0x1F);
                            }
                        }
                    }
                    if rd(a, p) != 0x01 {
                        break;
                    }
                    p += 1;
                    let (v, k) = get_varint32(a, p);
                    p += k;
                    i_col = v;
                    if i_col >= n_col {
                        return Err(ErrorCode::CORRUPT_VTAB);
                    }
                }
            }
        }
    }
    Ok(())
}

impl W<'_> {
    /// `fts3MatchinfoLcs`
    fn matchinfo_lcs(&mut self, c: &mut CursorState, n_col: i32, out: &mut [u32]) -> R<()> {
        struct Lcs {
            e: usize,
            off: i32,
            read: Option<(Vec<u8>, usize)>,
            pos: i32,
        }
        /// `fts3LcsIteratorAdvance`: true at the end of the list.
        fn advance(it: &mut Lcs) -> bool {
            let Some((a, p)) = it.read.as_mut() else {
                return true;
            };
            let (v, k) = get_varint(a, *p);
            *p += k;
            if v == 0 || v == 1 {
                it.read = None;
                true
            } else {
                it.pos += (v - 2) as i32;
                false
            }
        }
        let ph = phrases(c);
        let mut n_token = 0i32;
        let mut its: Vec<Lcs> = ph
            .iter()
            .map(|&e| {
                n_token -= c.expr.as_ref().expect("expr").nodes[e]
                    .phrase
                    .as_ref()
                    .expect("phrase")
                    .tokens
                    .len() as i32;
                Lcs {
                    e,
                    off: n_token,
                    read: None,
                    pos: 0,
                }
            })
            .collect();
        for i_col in 0..n_col {
            let mut n_lcs = 0;
            let mut n_live = 0;
            for it in its.iter_mut() {
                let l = self.eval_phrase_poslist(c, it.e, i_col)?;
                it.read = l.map(|v| (v, 0));
                if it.read.is_some() {
                    it.pos = it.off;
                    advance(it);
                    if it.read.is_none() {
                        return Err(ErrorCode::CORRUPT_VTAB);
                    }
                    n_live += 1;
                }
            }
            while n_live > 0 {
                let mut adv: Option<usize> = None;
                let mut n_this = 0;
                for i in 0..its.len() {
                    if its[i].read.is_none() {
                        n_this = 0;
                    } else {
                        if adv.map_or(true, |a| its[i].pos < its[a].pos) {
                            adv = Some(i);
                        }
                        if n_this == 0 || (i > 0 && its[i].pos == its[i - 1].pos) {
                            n_this += 1;
                        } else {
                            n_this = 1;
                        }
                        if n_this > n_lcs {
                            n_lcs = n_this;
                        }
                    }
                }
                match adv {
                    Some(a) => {
                        if advance(&mut its[a]) {
                            n_live -= 1;
                        }
                    }
                    None => n_live -= 1,
                }
            }
            out[i_col as usize] = n_lcs as u32;
        }
        Ok(())
    }

    /// `fts3MatchinfoValues`
    fn matchinfo_values(
        &mut self,
        c: &mut CursorState,
        b_global: bool,
        n_phrase: i32,
        fmt: &[u8],
        out: &mut [u32],
    ) -> R<()> {
        let n_col = self.t.cols.len() as i32;
        let mut off = 0usize;
        for &f in fmt {
            let n = mi_size(n_col, n_phrase, f);
            let a = &mut out[off..off + n];
            match f {
                MI_NPHRASE => {
                    if b_global {
                        a[0] = n_phrase as u32;
                    }
                }
                MI_NCOL => {
                    if b_global {
                        a[0] = n_col as u32;
                    }
                }
                MI_NDOC => {
                    if b_global {
                        let (n_doc, _) = select_doctotal(self)?;
                        a[0] = n_doc as u32;
                    }
                }
                MI_AVGLENGTH => {
                    if b_global {
                        let (n_doc, lens) = select_doctotal(self)?;
                        let mut p = 0;
                        for x in a.iter_mut() {
                            let (n_tok, k) = get_varint(&lens, p);
                            p += k;
                            if p > lens.len() {
                                return Err(ErrorCode::CORRUPT_VTAB);
                            }
                            *x = (u64::from((n_tok & 0xffff_ffff) as u32)
                                .wrapping_add((n_doc / 2) as u64)
                                / n_doc as u64) as u32;
                        }
                    }
                }
                MI_LENGTH => {
                    let docid = c.i_prev_id;
                    let r = self.with_stmt(SQL_SELECT_DOCSIZE, None, |st, w| {
                        st.bind_int64(w.db, 1, docid);
                        let s = step(st, w.db);
                        if s != ErrorCode::ROW || st.column_type(w.db, 0) != datatype::BLOB {
                            let rc = st.reset(w.db);
                            return Err(if rc == ErrorCode::OK {
                                ErrorCode::CORRUPT_VTAB
                            } else {
                                rc
                            });
                        }
                        let b = st.column_blob(w.db, 0).unwrap_or_default();
                        st.reset(w.db);
                        Ok(b)
                    });
                    let b = r?;
                    let mut p = 0;
                    for x in a.iter_mut() {
                        let (v, k) = get_varint_bounded(&b, p, b.len());
                        p += k;
                        if p > b.len() {
                            return Err(ErrorCode::CORRUPT_VTAB);
                        }
                        *x = v as u32;
                    }
                }
                MI_LCS => self.matchinfo_lcs(c, n_col, a)?,
                MI_LHITS | MI_LHITS_BM => {
                    a.iter_mut().for_each(|x| *x = 0);
                    if let Some(root) = c.expr.as_ref().and_then(|e| e.root) {
                        lhit_gather(c, root, n_col, n_col, f, a)?;
                    }
                }
                _ => {
                    let ph = phrases(c);
                    if b_global {
                        if !c.deferred.is_empty() {
                            let (n_doc, _) = select_doctotal(self)?;
                            let _ = n_doc;
                        }
                        let mut r = Ok(());
                        for (k, &e) in ph.iter().enumerate() {
                            let s = 3 * k * n_col as usize;
                            r = self.eval_phrase_stats(c, e, &mut a[s..s + 3 * n_col as usize]);
                            if r.is_err() {
                                break;
                            }
                        }
                        let mut rc = rc_of(&r);
                        self.eval_test_deferred(c, &mut rc);
                        ok(rc)?;
                    }
                    'phrases: for (k, &e) in ph.iter().enumerate() {
                        let s = k * n_col as usize * 3;
                        for i in 0..n_col {
                            let r = self.eval_phrase_poslist(c, e, i);
                            a[s + i as usize * 3] = match &r {
                                Ok(Some(l)) => {
                                    let mut p = 0;
                                    columnlist_count(l, &mut p)
                                }
                                _ => 0,
                            };
                            if r.is_err() {
                                break 'phrases;
                            }
                        }
                    }
                }
            }
            off += n;
        }
        Ok(())
    }
}

/// `fts3MatchinfoCheck`
fn matchinfo_check(t: &Fts3Table, c: u8) -> bool {
    matches!(
        c,
        MI_NPHRASE | MI_NCOL | MI_LCS | MI_HITS | MI_LHITS | MI_LHITS_BM
    ) || (c == MI_NDOC && t.b_fts4)
        || (c == MI_AVGLENGTH && t.b_fts4)
        || (c == MI_LENGTH && t.b_has_docsize)
}

/// `sqlite3Fts3Matchinfo`: the `matchinfo()` function.
pub(crate) fn matchinfo(c: &mut CursorState, w: &mut W<'_>, arg: Option<&[u8]>) -> ConnFnResult {
    let fmt = cstr(arg.unwrap_or(MI_DEFAULT)).to_vec();
    if c.expr.is_none() {
        return Ok(Mem::from_blob(b""));
    }
    let r = get_matchinfo(c, w, &fmt);
    w.segments_close();
    r
}

/// `fts3GetMatchinfo`
fn get_matchinfo(c: &mut CursorState, w: &mut W<'_>, fmt: &[u8]) -> ConnFnResult {
    let n_col = w.t.cols.len() as i32;
    if c.mi_buffer.as_ref().is_some_and(|b| b.format != fmt) {
        c.mi_buffer = None;
    }
    let mut b_global = false;
    if c.mi_buffer.is_none() {
        let n_phrase = phrases(c).len() as i32;
        // fts3ExprPhraseCount numbers the phrases.
        for (k, e) in phrases(c).into_iter().enumerate() {
            c.expr.as_mut().expect("expr").nodes[e].i_phrase = k as i32;
        }
        let mut n = 0;
        for &f in fmt {
            if !matchinfo_check(w.t, f) {
                return Err((
                    ErrorCode::ERROR,
                    format!("unrecognized matchinfo request: {}", f as char).into_bytes(),
                ));
            }
            n += mi_size(n_col, n_phrase, f);
        }
        c.mi_buffer = Some(MiBuffer {
            format: fmt.to_vec(),
            n_phrase,
            values: vec![0; n],
        });
        c.is_matchinfo_needed = true;
        b_global = true;
    }
    let (n_phrase, mut out) = {
        let b = c.mi_buffer.as_ref().expect("buffer");
        (b.n_phrase, b.values.clone())
    };
    match w.matchinfo_values(c, b_global, n_phrase, fmt, &mut out) {
        Ok(()) => {
            if b_global {
                if let Some(b) = c.mi_buffer.as_mut() {
                    b.values.clone_from(&out);
                }
            }
            let mut blob = Vec::with_capacity(out.len() * 4);
            for v in &out {
                blob.extend_from_slice(&v.to_ne_bytes());
            }
            Ok(Mem::from_blob(&blob))
        }
        Err(rc) => Err(code_err(rc)),
    }
}
