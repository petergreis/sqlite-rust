//! `fts5_aux.c`: the built-in auxiliary functions `bm25()`,
//! `highlight()`, `snippet()` and `fts5_get_locale()`.

use std::sync::Arc;

use super::main::{AuxFunction, AuxResult, Fts5Context};
use super::{Fts5Global, TOKEN_COLOCATED};
use crate::connection::Connection;
use crate::error::ErrorCode;
use crate::utf::Encoding;
use crate::vdbe::Mem;
use crate::vdbe::mem::datatype;

/// `fts5ValueClampedInt`
fn clamped_int(v: &Mem) -> i32 {
    v.int_value().clamp(-1, 0x7FFF_FFFF) as i32
}

/// `sqlite3_value_text`, as an owned value.
fn text(v: &mut Mem) -> Option<Vec<u8>> {
    v.value_text(Encoding::Utf8).map(<[u8]>::to_vec)
}

/// An error with a message (`sqlite3_result_error`).
fn err_msg(m: &str) -> AuxResult {
    Err((ErrorCode::ERROR, Some(m.as_bytes().to_vec())))
}

/// `CInstIter`: the instances of one column, with overlapping phrases
/// merged.  C reads the instances through the API as it goes; here they
/// are read when the iterator is made.
#[derive(Default)]
struct CInstIter {
    i_col: i32,
    i_inst: usize,
    /// Phrase, column and offset of each instance of the row.
    inst: Vec<(i32, i32, i32)>,
    /// The size of each phrase.
    sizes: Vec<i32>,
    i_start: i32,
    i_end: i32,
}

impl CInstIter {
    /// `fts5CInstIterInit`
    fn new(api: &mut Fts5Context<'_>, i_col: i32) -> Result<CInstIter, ErrorCode> {
        let n = api.inst_count()?;
        let mut inst = Vec::with_capacity(n as usize);
        for i in 0..n {
            inst.push(api.inst(i)?);
        }
        let sizes = (0..api.phrase_count())
            .map(|i| api.phrase_size(i))
            .collect();
        let mut it = CInstIter {
            i_col,
            inst,
            sizes,
            ..Default::default()
        };
        it.next();
        Ok(it)
    }

    /// `fts5CInstIterNext`
    fn next(&mut self) {
        self.i_start = -1;
        self.i_end = -1;
        while self.i_inst < self.inst.len() {
            let (ip, ic, io) = self.inst[self.i_inst];
            if ic == self.i_col {
                let i_end = io - 1 + self.sizes.get(ip as usize).copied().unwrap_or(0);
                if self.i_start < 0 {
                    self.i_start = io;
                    self.i_end = i_end;
                } else if io <= self.i_end {
                    if i_end > self.i_end {
                        self.i_end = i_end;
                    }
                } else {
                    break;
                }
            }
            self.i_inst += 1;
        }
    }
}

/// `HighlightContext`
#[derive(Default)]
struct Highlight {
    i_range_start: i32,
    i_range_end: i32,
    open: Option<Vec<u8>>,
    close: Option<Vec<u8>>,
    input: Vec<u8>,
    iter: CInstIter,
    i_pos: i32,
    i_off: i32,
    b_open: bool,
    out: Vec<u8>,
}

impl Highlight {
    /// `fts5HighlightAppend` of a whole string (nothing for `None`).
    fn append(&mut self, z: Option<&[u8]>) {
        if let Some(z) = z {
            let n = z.iter().position(|&c| c == 0).unwrap_or(z.len());
            self.out.extend_from_slice(&z[..n]);
        }
    }

    /// `fts5HighlightAppend` of `n` bytes of the input from `i_off`.
    fn append_in(&mut self, n: i32) {
        let s = (self.i_off.max(0) as usize).min(self.input.len());
        let e = (s + n.max(0) as usize).min(self.input.len());
        let z = &self.input[s..e];
        let n = z.iter().position(|&c| c == 0).unwrap_or(z.len());
        self.out.extend_from_slice(&z[..n]);
    }

    /// `fts5HighlightCb`
    fn token(&mut self, tflags: i32, i_start_off: i32, i_end_off: i32) -> ErrorCode {
        if tflags & TOKEN_COLOCATED != 0 {
            return ErrorCode::OK;
        }
        let i_pos = self.i_pos;
        self.i_pos += 1;
        if self.i_range_end >= 0 {
            if i_pos < self.i_range_start || i_pos > self.i_range_end {
                return ErrorCode::OK;
            }
            if self.i_range_start != 0 && i_pos == self.i_range_start {
                self.i_off = i_start_off;
            }
        }
        if self.b_open
            && (i_pos <= self.iter.i_start || self.iter.i_start < 0)
            && i_start_off > self.i_off
        {
            let c = self.close.clone();
            self.append(c.as_deref());
            self.b_open = false;
        }
        if i_pos == self.iter.i_start && !self.b_open {
            self.append_in(i_start_off - self.i_off);
            let o = self.open.clone();
            self.append(o.as_deref());
            self.i_off = i_start_off;
            self.b_open = true;
        }
        if i_pos == self.iter.i_end {
            if !self.b_open {
                let o = self.open.clone();
                self.append(o.as_deref());
                self.b_open = true;
            }
            self.append_in(i_end_off - self.i_off);
            self.i_off = i_end_off;
            self.iter.next();
        }
        if i_pos == self.i_range_end {
            if self.b_open {
                if self.iter.i_start >= 0 && i_pos >= self.iter.i_start {
                    self.append_in(i_end_off - self.i_off);
                    self.i_off = i_end_off;
                }
                let c = self.close.clone();
                self.append(c.as_deref());
                self.b_open = false;
            }
            self.append_in(i_end_off - self.i_off);
            self.i_off = i_end_off;
        }
        ErrorCode::OK
    }

    /// The rest of the input after the last token.
    fn append_rest(&mut self) {
        let n = self.input.len() as i32 - self.i_off;
        self.append_in(n);
    }
}

/// Tokenize `text` with the table's tokenizer, for `h`.
fn highlight_tokens(api: &mut Fts5Context<'_>, h: &mut Highlight, loc: Option<&[u8]>) -> ErrorCode {
    let input = h.input.clone();
    api.tokenize(&input, loc, &mut |tf, _t, s, e| h.token(tf, s, e))
}

/// `fts5HighlightFunction`
struct HighlightFn;

impl AuxFunction for HighlightFn {
    fn call(&self, api: &mut Fts5Context<'_>, args: &mut [Mem]) -> AuxResult {
        if args.len() != 3 {
            return err_msg("wrong number of arguments to function highlight()");
        }
        let i_col = clamped_int(&args[0]);
        let mut h = Highlight {
            open: text(&mut args[1]),
            close: text(&mut args[2]),
            i_range_end: -1,
            ..Default::default()
        };
        let input = match api.column_text(i_col) {
            Err(ErrorCode::RANGE) => return Ok(Mem::from_text(b"", Encoding::Utf8)),
            Err(rc) => return Err((rc, None)),
            Ok(None) => return Ok(Mem::null()),
            Ok(Some(z)) => z,
        };
        h.input = input;
        h.iter = CInstIter::new(api, i_col).map_err(|rc| (rc, None))?;
        let loc = api.column_locale(i_col).map_err(|rc| (rc, None))?;
        let rc = highlight_tokens(api, &mut h, loc.as_deref());
        if rc != ErrorCode::OK {
            return Err((rc, None));
        }
        if h.b_open {
            let c = h.close.clone();
            h.append(c.as_deref());
        }
        h.append_rest();
        Ok(Mem::from_text(&h.out, Encoding::Utf8))
    }
}

/// `fts5SnippetScore`: the score of the `n_token` tokens from `i_pos` of
/// column `i_col`, and where a snippet around them would start.
#[allow(clippy::too_many_arguments)]
fn snippet_score(
    api: &mut Fts5Context<'_>,
    n_docsize: i32,
    seen: &mut [bool],
    i_col: i32,
    i_pos: i32,
    n_token: i64,
    rc: &mut ErrorCode,
) -> (i32, i32) {
    let mut n_score = 0;
    let mut i_first = -1i64;
    let mut i_last = 0i64;
    let i_end = i64::from(i_pos) + n_token;
    let n_inst = match api.inst_count() {
        Ok(n) => {
            *rc = ErrorCode::OK;
            n
        }
        Err(e) => {
            *rc = e;
            0
        }
    };
    let mut i = 0;
    while i < n_inst && *rc == ErrorCode::OK {
        match api.inst(i) {
            Ok((ip, ic, io)) => {
                if ic == i_col && io >= i_pos && i64::from(io) < i_end {
                    n_score += if seen[ip as usize] { 1 } else { 1000 };
                    seen[ip as usize] = true;
                    if i_first < 0 {
                        i_first = i64::from(io);
                    }
                    i_last = i64::from(io) + i64::from(api.phrase_size(ip));
                }
            }
            Err(e) => *rc = e,
        }
        i += 1;
    }
    let mut i_adj = i_first - (n_token - (i_last - i_first)) / 2;
    if i_adj + n_token > i64::from(n_docsize) {
        i_adj = i64::from(n_docsize) - n_token;
    }
    if i_adj < 0 {
        i_adj = 0;
    }
    (n_score, i_adj as i32)
}

/// `fts5SnippetFunction`
struct SnippetFn;

/// `rc = X` in C, for an API call: its value, and the code it leaves.
fn try_rc<T: Default>(r: Result<T, ErrorCode>, rc: &mut ErrorCode) -> T {
    match r {
        Ok(v) => {
            *rc = ErrorCode::OK;
            v
        }
        Err(e) => {
            *rc = e;
            T::default()
        }
    }
}

impl SnippetFn {
    /// As C, an error of one column's scoring is forgotten when a later
    /// column is looked at (each step there sets `rc` afresh).
    fn run(api: &mut Fts5Context<'_>, args: &mut [Mem]) -> Result<Option<Vec<u8>>, ErrorCode> {
        let n_col = api.column_count();
        let i_col = clamped_int(&args[0]);
        let mut h = Highlight {
            open: Some(text(&mut args[1]).unwrap_or_default()),
            close: Some(text(&mut args[2]).unwrap_or_default()),
            i_range_end: -1,
            ..Default::default()
        };
        let ellips = text(&mut args[3]).unwrap_or_default();
        let n_token = args[4].int_value().clamp(0, 64);
        let mut i_best_col = if i_col >= 0 { i_col } else { 0 };
        let mut i_best_start = 0;
        let mut n_best_score = 0;
        let mut n_col_size = 0;
        let n_phrase = api.phrase_count().max(0) as usize;
        let mut seen = vec![false; n_phrase];
        let mut rc = ErrorCode::OK;
        let n_inst = match api.inst_count() {
            Ok(n) => n,
            Err(e) => {
                rc = e;
                0
            }
        };

        for i in 0..n_col {
            if i_col >= 0 && i_col != i {
                continue;
            }
            let doc = try_rc(api.column_text(i), &mut rc).unwrap_or_default();
            if rc != ErrorCode::OK {
                break;
            }
            let loc = try_rc(api.column_locale(i), &mut rc);
            if rc != ErrorCode::OK {
                break;
            }
            // fts5SentenceFinderCb
            let mut first: Vec<i32> = Vec::new();
            let mut i_pos = 0;
            rc = api.tokenize(&doc, loc.as_deref(), &mut |tf, _t, start, _end| {
                if tf & TOKEN_COLOCATED == 0 {
                    if i_pos > 0 {
                        let mut c = 0u8;
                        let mut j = start - 1;
                        while j >= 0 {
                            c = doc.get(j as usize).copied().unwrap_or(0);
                            if c != b' ' && c != b'\t' && c != b'\n' && c != b'\r' {
                                break;
                            }
                            j -= 1;
                        }
                        if j != start - 1 && (c == b'.' || c == b':') {
                            first.push(i_pos);
                        }
                    } else {
                        first.push(0);
                    }
                    i_pos += 1;
                }
                ErrorCode::OK
            });
            if rc != ErrorCode::OK {
                break;
            }
            let n_docsize = try_rc(api.column_size(i), &mut rc);
            if rc != ErrorCode::OK {
                break;
            }
            let (mut ic, mut io) = (0, 0);
            let mut ii = 0;
            while rc == ErrorCode::OK && ii < n_inst {
                match api.inst(ii) {
                    Ok((_ip, c, o)) => {
                        ic = c;
                        io = o;
                    }
                    Err(e) => rc = e,
                }
                ii += 1;
                if ic != i {
                    continue;
                }
                if io > n_docsize {
                    rc = ErrorCode::CORRUPT_VTAB;
                }
                if rc != ErrorCode::OK {
                    continue;
                }
                seen.fill(false);
                let (n_score, i_adj) =
                    snippet_score(api, n_docsize, &mut seen, i, io, n_token, &mut rc);
                if rc == ErrorCode::OK && n_score > n_best_score {
                    n_best_score = n_score;
                    i_best_col = i;
                    i_best_start = i_adj;
                    n_col_size = n_docsize;
                }
                if rc == ErrorCode::OK && !first.is_empty() && i64::from(n_docsize) > n_token {
                    let mut jj = 0;
                    while jj < first.len() - 1 {
                        if first[jj + 1] > io {
                            break;
                        }
                        jj += 1;
                    }
                    if first[jj] < io {
                        seen.fill(false);
                        let (mut n_score, _) = snippet_score(
                            api, n_docsize, &mut seen, i, first[jj], n_token, &mut rc,
                        );
                        n_score += if first[jj] == 0 { 120 } else { 100 };
                        if rc == ErrorCode::OK && n_score > n_best_score {
                            n_best_score = n_score;
                            i_best_col = i;
                            i_best_start = first[jj];
                            n_col_size = n_docsize;
                        }
                    }
                }
            }
        }

        let mut input = None;
        // (A NULL column, as in a contentless table, gives a NULL snippet.)
        let mut is_null = true;
        if rc == ErrorCode::OK {
            input = try_rc(api.column_text(i_best_col), &mut rc);
        }
        if rc == ErrorCode::OK && n_col_size == 0 {
            n_col_size = try_rc(api.column_size(i_best_col), &mut rc);
        }
        if let Some(input) = input {
            is_null = false;
            h.input = input;
            if rc == ErrorCode::OK {
                match CInstIter::new(api, i_best_col) {
                    Ok(it) => h.iter = it,
                    Err(e) => rc = e,
                }
            }
            h.i_range_start = i_best_start;
            h.i_range_end = i_best_start + n_token as i32 - 1;
            if i_best_start > 0 && rc == ErrorCode::OK {
                h.append(Some(&ellips));
            }
            while h.iter.i_start >= 0 && h.iter.i_start < i_best_start && rc == ErrorCode::OK {
                h.iter.next();
            }
            let mut loc = None;
            if rc == ErrorCode::OK {
                loc = try_rc(api.column_locale(i_best_col), &mut rc);
            }
            if rc == ErrorCode::OK {
                rc = highlight_tokens(api, &mut h, loc.as_deref());
            }
            if rc == ErrorCode::OK {
                if h.b_open {
                    let c = h.close.clone();
                    h.append(c.as_deref());
                }
                if h.i_range_end >= n_col_size - 1 {
                    h.append_rest();
                } else {
                    h.append(Some(&ellips));
                }
            }
        }
        if rc != ErrorCode::OK {
            return Err(rc);
        }
        Ok((!is_null).then_some(h.out))
    }
}

impl AuxFunction for SnippetFn {
    fn call(&self, api: &mut Fts5Context<'_>, args: &mut [Mem]) -> AuxResult {
        if args.len() != 5 {
            return err_msg("wrong number of arguments to function snippet()");
        }
        match SnippetFn::run(api, args) {
            Ok(Some(out)) => Ok(Mem::from_text(&out, Encoding::Utf8)),
            Ok(None) => Ok(Mem::null()),
            Err(rc) => Err((rc, None)),
        }
    }
}

/// `Fts5Bm25Data`
#[derive(Debug, Clone)]
struct Bm25Data {
    avgdl: f64,
    idf: Vec<f64>,
}

/// `fts5Bm25GetData`
fn bm25_data(api: &mut Fts5Context<'_>) -> Result<Bm25Data, ErrorCode> {
    if let Some(d) = api.auxdata().and_then(|d| d.downcast_ref::<Bm25Data>()) {
        return Ok(d.clone());
    }
    let n_phrase = api.phrase_count();
    let n_row = api.row_count()?;
    let n_token = api.column_total_size(-1)?;
    let avgdl = n_token as f64 / n_row as f64;
    let mut idf = Vec::with_capacity(n_phrase as usize);
    for i in 0..n_phrase {
        let mut n_hit = 0i64;
        let rc = api.query_phrase(i, &mut |_| {
            n_hit += 1;
            ErrorCode::OK
        });
        if rc != ErrorCode::OK {
            return Err(rc);
        }
        let mut v = (((n_row - n_hit) as f64 + 0.5) / (n_hit as f64 + 0.5)).ln();
        if v <= 0.0 {
            v = 1e-6;
        }
        idf.push(v);
    }
    let d = Bm25Data { avgdl, idf };
    api.set_auxdata(Box::new(d.clone()));
    Ok(d)
}

/// `fts5Bm25Function`
struct Bm25Fn;

impl AuxFunction for Bm25Fn {
    fn call(&self, api: &mut Fts5Context<'_>, args: &mut [Mem]) -> AuxResult {
        const K1: f64 = 1.2;
        const B: f64 = 0.75;
        let r = (|| -> Result<f64, ErrorCode> {
            let data = bm25_data(api)?;
            let mut freq = vec![0.0f64; data.idf.len()];
            let n_inst = api.inst_count()?;
            for i in 0..n_inst {
                let (ip, ic, _io) = api.inst(i)?;
                let w = if args.len() as i32 > ic {
                    args[ic as usize].real_value()
                } else {
                    1.0
                };
                freq[ip as usize] += w;
            }
            let d = f64::from(api.column_size(-1)?);
            let mut score = 0.0;
            for (i, f) in freq.iter().enumerate() {
                score +=
                    data.idf[i] * ((f * (K1 + 1.0)) / (f + K1 * (1.0 - B + B * d / data.avgdl)));
            }
            Ok(-score)
        })();
        match r {
            Ok(s) => Ok(Mem::from_real(s)),
            Err(rc) => Err((rc, None)),
        }
    }
}

/// `fts5GetLocaleFunction`
struct GetLocaleFn;

impl AuxFunction for GetLocaleFn {
    fn call(&self, api: &mut Fts5Context<'_>, args: &mut [Mem]) -> AuxResult {
        if args.len() != 1 {
            return err_msg("wrong number of arguments to function fts5_get_locale()");
        }
        if args[0].value_numeric_type() != datatype::INTEGER {
            return err_msg("non-integer argument passed to function fts5_get_locale()");
        }
        let i_col = clamped_int(&args[0]);
        if i_col < 0 || i_col >= api.column_count() {
            return Err((ErrorCode::RANGE, None));
        }
        match api.column_locale(i_col) {
            Ok(Some(l)) => Ok(Mem::from_text(&l, Encoding::Utf8)),
            Ok(None) => Ok(Mem::null()),
            Err(rc) => Err((rc, None)),
        }
    }
}

/// `sqlite3Fts5AuxInit`
pub(crate) fn register(db: &mut Connection, g: &Arc<Fts5Global>) -> ErrorCode {
    let fs: [(&str, Arc<dyn AuxFunction>); 4] = [
        ("snippet", Arc::new(SnippetFn)),
        ("highlight", Arc::new(HighlightFn)),
        ("bm25", Arc::new(Bm25Fn)),
        ("fts5_get_locale", Arc::new(GetLocaleFn)),
    ];
    for (name, f) in fs {
        let rc = g.create_function(db, name, f);
        if rc != ErrorCode::OK {
            return rc;
        }
    }
    ErrorCode::OK
}
