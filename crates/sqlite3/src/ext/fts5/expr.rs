//! `fts5_expr.c` and `fts5parse.y`: full-text query expressions, their
//! parser (Lemon's tables for `fts5parse.y`, copied from the C build), and
//! their evaluation against the index.
//!
//! The C tree of nodes, nearsets, phrases and terms (with back pointers
//! from phrases to nodes) is kept here in arenas: [`Fts5Expr::nodes`] and
//! [`Fts5Expr::phrases`], linked by index.

use super::config::{DETAIL_FULL, DETAIL_NONE, Fts5Config, dequote};
use super::index::{Colset, Fts5Iter, Ix, query};
use super::{
    PoslistReader, PoslistWriter, TOKEN_COLOCATED, TOKENIZE_DOCUMENT, TOKENIZE_PREFIX,
    TOKENIZE_QUERY, is_bareword, mprintf, poslist_next64, poslist_safe_append,
};
use crate::error::ErrorCode;
use crate::printf::Arg;
use crate::util::strings::str_icmp;

/// `SQLITE_FTS5_MAX_EXPR_DEPTH`
const MAX_EXPR_DEPTH: i32 = 256;
/// `FTS5_MAX_TOKEN_SIZE`
const MAX_TOKEN_SIZE: usize = 32768;
/// `FTS5_DEFAULT_NEARDIST`
const DEFAULT_NEARDIST: i32 = 10;

// Token codes of fts5parse.y (and node types).
pub(crate) const FTS5_EOF: i32 = 0;
pub(crate) const FTS5_OR: i32 = 1;
pub(crate) const FTS5_AND: i32 = 2;
pub(crate) const FTS5_NOT: i32 = 3;
pub(crate) const FTS5_TERM: i32 = 4;
const FTS5_COLON: i32 = 5;
const FTS5_MINUS: i32 = 6;
const FTS5_LCP: i32 = 7;
const FTS5_RCP: i32 = 8;
pub(crate) const FTS5_STRING: i32 = 9;
const FTS5_LP: i32 = 10;
const FTS5_RP: i32 = 11;
const FTS5_CARET: i32 = 12;
const FTS5_COMMA: i32 = 13;
const FTS5_PLUS: i32 = 14;
const FTS5_STAR: i32 = 15;

/// `Fts5ExprTerm` (one of a chain of synonyms).
#[derive(Debug, Default)]
pub(crate) struct Term {
    pub(crate) b_prefix: bool,
    pub(crate) b_first: bool,
    /// `pTerm` (`nFullTerm` bytes).
    pub(crate) term: Vec<u8>,
    pub(crate) n_query_term: usize,
    pub(crate) iter: Option<Fts5Iter>,
}

impl Term {
    fn eof(&self) -> bool {
        self.iter.as_ref().is_none_or(|i| i.base.b_eof)
    }

    fn rowid(&self) -> i64 {
        self.iter.as_ref().map_or(0, |i| i.base.i_rowid)
    }

    fn it(&mut self) -> &mut Fts5Iter {
        self.iter.as_mut().expect("an iterator")
    }
}

/// `Fts5ExprPhrase`
#[derive(Debug, Default)]
pub(crate) struct Phrase {
    /// `pNode`
    pub(crate) node: usize,
    /// `poslist` (its bytes) and `poslist.n`, which C sometimes uses
    /// without bytes, as a flag.
    pub(crate) poslist: Vec<u8>,
    pub(crate) n: usize,
    /// `aTerm`: each term with its synonyms after it (C's `pSynonym`
    /// chain).
    pub(crate) terms: Vec<Vec<Term>>,
}

impl Phrase {
    fn set_poslist(&mut self, v: &[u8]) {
        self.poslist.clear();
        self.poslist.extend_from_slice(v);
        self.n = v.len();
    }

    /// The bytes of the position list.
    pub(crate) fn pl(&self) -> &[u8] {
        &self.poslist[..self.n.min(self.poslist.len())]
    }
}

/// `Fts5ExprNearset`
#[derive(Debug, Default, Clone)]
pub(crate) struct Nearset {
    pub(crate) n_near: i32,
    pub(crate) colset: Option<Colset>,
    pub(crate) phrases: Vec<usize>,
}

/// `Fts5ExprNode`
#[derive(Debug, Default, Clone)]
pub(crate) struct Node {
    pub(crate) e_type: i32,
    pub(crate) b_eof: bool,
    pub(crate) b_nomatch: bool,
    i_height: i32,
    pub(crate) i_rowid: i64,
    pub(crate) near: Option<Nearset>,
    pub(crate) children: Vec<usize>,
}

/// `Fts5Expr`
#[derive(Debug, Default)]
pub(crate) struct Fts5Expr {
    pub(crate) nodes: Vec<Node>,
    pub(crate) phrases: Vec<Phrase>,
    /// `apExprPhrase`: the phrases in query order.
    pub(crate) ap: Vec<usize>,
    pub(crate) root: usize,
    pub(crate) b_desc: bool,
}

/// `Fts5Parse`
struct Parse<'a> {
    cfg: &'a mut Fts5Config,
    err: Option<Vec<u8>>,
    rc: ErrorCode,
    /// `apPhrase`
    ap: Vec<usize>,
    expr: Option<usize>,
    b_phrase_to_and: bool,
    nodes: Vec<Node>,
    phrases: Vec<Phrase>,
    input: Vec<u8>,
}

/// `Fts5Token`: a range of the input.
#[derive(Debug, Clone, Copy, Default)]
struct Token {
    start: usize,
    n: usize,
}

impl Parse<'_> {
    /// `sqlite3Fts5ParseError`
    fn error(&mut self, msg: Vec<u8>) {
        if self.rc == ErrorCode::OK {
            self.err = Some(msg);
            self.rc = ErrorCode::ERROR;
        }
    }

    fn tok(&self, t: Token) -> &[u8] {
        let e = (t.start + t.n).min(self.input.len());
        &self.input[t.start.min(e)..e]
    }

    fn syntax_error(&mut self, t: Token) {
        let s = self.tok(t).to_vec();
        let m = mprintf(
            b"fts5: syntax error near \"%.*s\"",
            &[Arg::Int(s.len() as i64), Arg::from(&s[..])],
        );
        self.error(m);
    }

    fn new_phrase(&mut self, p: Phrase) -> usize {
        self.phrases.push(p);
        self.phrases.len() - 1
    }

    fn new_node(&mut self, n: Node) -> usize {
        self.nodes.push(n);
        self.nodes.len() - 1
    }

    /// `fts5ParseTokenize` over a query string: the terms of a phrase
    /// (appended to `append`'s).
    fn tokenize_phrase(
        &mut self,
        phrase: Option<Phrase>,
        z: &[u8],
        flags: i32,
    ) -> (ErrorCode, Option<Phrase>) {
        let mut ph = phrase;
        let rc_cb = ErrorCode::OK;
        let b_tokendata = self.cfg.b_tokendata;
        let rc = self.cfg.tokenize(flags, Some(z), &mut |tflags, tok, _, _| {
            if rc_cb != ErrorCode::OK {
                return rc_cb;
            }
            let tok = &tok[..tok.len().min(MAX_TOKEN_SIZE)];
            add_token(&mut ph, tflags, tok, b_tokendata);
            ErrorCode::OK
        });
        if rc != ErrorCode::OK {
            return (rc, ph);
        }
        (rc_cb, ph)
    }

    /// `sqlite3Fts5ParseTerm`
    fn parse_term(&mut self, append: Option<usize>, t: Token, b_prefix: bool) -> Option<usize> {
        let mut z = dequote(self.tok(t));
        if let Some(p) = z.iter().position(|&c| c == 0) {
            z.truncate(p);
        }
        let flags = TOKENIZE_QUERY | if b_prefix { TOKENIZE_PREFIX } else { 0 };
        let existing = append.map(|i| std::mem::take(&mut self.phrases[i]));
        let had = existing.is_some();
        let (rc, ph) = self.tokenize_phrase(existing, &z, flags);
        if rc != ErrorCode::OK {
            self.rc = rc;
            return None;
        }
        let mut ph = ph.unwrap_or_default();
        if !had {
            self.ap.push(usize::MAX);
        }
        if let Some(last) = ph.terms.last_mut() {
            last[0].b_prefix = b_prefix;
        }
        let id = match append {
            Some(i) => {
                self.phrases[i] = ph;
                i
            }
            None => self.new_phrase(ph),
        };
        let n = self.ap.len();
        self.ap[n - 1] = id;
        Some(id)
    }

    /// `sqlite3Fts5ParseNearset`
    fn parse_nearset(&mut self, near: Option<Nearset>, phrase: Option<usize>) -> Option<Nearset> {
        if self.rc != ErrorCode::OK {
            return None;
        }
        let phrase = phrase?;
        let mut ret = near.unwrap_or_default();
        let mut phrase = phrase;
        if let Some(&last) = ret.phrases.last() {
            if self.phrases[phrase].terms.is_empty() {
                ret.phrases.pop();
                self.ap.pop();
                phrase = last;
            } else if self.phrases[last].terms.is_empty() {
                let n = self.ap.len();
                self.ap[n - 2] = phrase;
                self.ap.pop();
                ret.phrases.pop();
            }
        }
        ret.phrases.push(phrase);
        Some(ret)
    }

    /// `sqlite3Fts5ParseSetDistance`
    fn set_distance(&mut self, near: &mut Option<Nearset>, t: Token) {
        let Some(near) = near.as_mut() else {
            return;
        };
        let mut n_near = 0i32;
        if t.n > 0 {
            let s = self.tok(t).to_vec();
            for &c in &s {
                if !c.is_ascii_digit() {
                    let m = mprintf(
                        b"expected integer, got \"%.*s\"",
                        &[Arg::Int(s.len() as i64), Arg::from(&s[..])],
                    );
                    self.error(m);
                    return;
                }
                if n_near < 214_748_363 {
                    n_near = n_near * 10 + i32::from(c - b'0');
                }
            }
        } else {
            n_near = DEFAULT_NEARDIST;
        }
        near.n_near = n_near;
    }

    /// `sqlite3Fts5ParseColset`
    fn parse_colset(&mut self, cs: Option<Colset>, t: Token) -> Option<Colset> {
        if self.rc != ErrorCode::OK {
            return None;
        }
        let z = dequote(self.tok(t));
        let z: Vec<u8> = z.split(|&c| c == 0).next().unwrap_or_default().to_vec();
        let i_col = self.cfg.cols.iter().position(|c| str_icmp(c, &z) == 0);
        match i_col {
            None => {
                let m = mprintf(b"no such column: %s", &[Arg::from(&z[..])]);
                self.error(m);
                None
            }
            Some(ic) => {
                // fts5ParseColset
                let mut c = cs.unwrap_or_default();
                let ic = ic as i32;
                match c.binary_search(&ic) {
                    Ok(_) => {}
                    Err(pos) => c.insert(pos, ic),
                }
                Some(c)
            }
        }
    }

    /// `sqlite3Fts5ParseColsetInvert`
    fn colset_invert(&mut self, p: Option<Colset>) -> Option<Colset> {
        if self.rc != ErrorCode::OK {
            return None;
        }
        let p = p.unwrap_or_default();
        let n_col = self.cfg.cols.len() as i32;
        let mut ret = Vec::new();
        let mut i_old = 0;
        for i in 0..n_col {
            if i_old >= p.len() || p[i_old] != i {
                ret.push(i);
            } else {
                i_old += 1;
            }
        }
        Some(ret)
    }

    /// `fts5ParseSetColset`
    fn set_colset_r(&mut self, node: usize, cs: &Colset) {
        if self.rc != ErrorCode::OK {
            return;
        }
        let e = self.nodes[node].e_type;
        if e == FTS5_STRING || e == FTS5_TERM {
            let near = self.nodes[node].near.as_mut().expect("a nearset");
            if let Some(nc) = near.colset.as_mut() {
                // fts5MergeColset
                nc.retain(|c| cs.contains(c));
                if nc.is_empty() {
                    self.nodes[node].e_type = FTS5_EOF;
                }
            } else {
                near.colset = Some(cs.clone());
            }
        } else {
            for c in self.nodes[node].children.clone() {
                self.set_colset_r(c, cs);
            }
        }
    }

    /// `sqlite3Fts5ParseSetColset`
    fn set_colset(&mut self, node: Option<usize>, cs: Option<Colset>) {
        if self.cfg.e_detail == DETAIL_NONE {
            self.error(b"fts5: column queries are not supported (detail=none)".to_vec());
        } else if let (Some(n), Some(c)) = (node, cs) {
            self.set_colset_r(n, &c);
        }
    }

    /// `fts5ExprAssignXNext`
    fn assign_xnext(&mut self, n: usize) {
        if self.nodes[n].e_type == FTS5_STRING {
            let near = self.nodes[n].near.as_ref().expect("a nearset");
            if near.phrases.len() == 1 {
                let ph = &self.phrases[near.phrases[0]];
                if ph.terms.len() == 1 && ph.terms[0].len() == 1 && !ph.terms[0][0].b_first {
                    self.nodes[n].e_type = FTS5_TERM;
                }
            }
        }
    }

    /// `fts5ExprAddChildren`
    fn add_children(&mut self, p: usize, sub: usize) {
        let ii = self.nodes[p].children.len();
        if self.nodes[p].e_type != FTS5_NOT && self.nodes[sub].e_type == self.nodes[p].e_type {
            let ch = self.nodes[sub].children.clone();
            self.nodes[p].children.extend(ch);
        } else {
            self.nodes[p].children.push(sub);
        }
        for k in ii..self.nodes[p].children.len() {
            let c = self.nodes[p].children[k];
            let h = self.nodes[c].i_height + 1;
            if h > self.nodes[p].i_height {
                self.nodes[p].i_height = h;
            }
        }
    }

    /// `fts5ParsePhraseToAnd`
    fn phrase_to_and(&mut self, near: Nearset) -> Option<usize> {
        let ph0 = near.phrases[0];
        let n_term = self.phrases[ph0].terms.len();
        let ret = self.new_node(Node {
            e_type: FTS5_AND,
            i_height: 1,
            ..Default::default()
        });
        self.ap.pop();
        for ii in 0..n_term {
            let src = &self.phrases[ph0].terms[ii][0];
            let t = Term {
                term: src.term.clone(),
                n_query_term: src.n_query_term,
                ..Default::default()
            };
            let ph = self.new_phrase(Phrase {
                terms: vec![vec![t]],
                ..Default::default()
            });
            self.ap.push(ph);
            let ns = self.parse_nearset(None, Some(ph));
            let child = self.parse_node(FTS5_STRING, None, None, ns);
            self.nodes[ret].children.push(child?);
        }
        if self.rc != ErrorCode::OK {
            return None;
        }
        Some(ret)
    }

    /// `sqlite3Fts5ParseNode`
    fn parse_node(
        &mut self,
        e_type: i32,
        left: Option<usize>,
        right: Option<usize>,
        near: Option<Nearset>,
    ) -> Option<usize> {
        if self.rc != ErrorCode::OK {
            return None;
        }
        if e_type == FTS5_STRING && near.is_none() {
            return None;
        }
        if e_type != FTS5_STRING && left.is_none() {
            return right;
        }
        if e_type != FTS5_STRING && right.is_none() {
            return left;
        }
        if e_type == FTS5_STRING
            && self.b_phrase_to_and
            && self.phrases[near.as_ref().expect("near").phrases[0]]
                .terms
                .len()
                > 1
        {
            return self.phrase_to_and(near.expect("near"));
        }
        let ret = self.new_node(Node {
            e_type,
            near,
            ..Default::default()
        });
        self.assign_xnext(ret);
        if e_type == FTS5_STRING {
            let phs = self.nodes[ret].near.as_ref().expect("near").phrases.clone();
            for &ph in &phs {
                self.phrases[ph].node = ret;
                if self.phrases[ph].terms.is_empty() {
                    self.nodes[ret].e_type = FTS5_EOF;
                }
            }
            if self.cfg.e_detail != DETAIL_FULL {
                let ph = &self.phrases[phs[0]];
                if phs.len() != 1
                    || ph.terms.len() > 1
                    || (!ph.terms.is_empty() && ph.terms[0][0].b_first)
                {
                    let what: &[u8] = if phs.len() == 1 { b"phrase" } else { b"NEAR" };
                    let m = mprintf(
                        b"fts5: %s queries are not supported (detail!=full)",
                        &[Arg::from(what)],
                    );
                    self.error(m);
                    return None;
                }
            }
        } else {
            self.add_children(ret, left.expect("left"));
            self.add_children(ret, right.expect("right"));
            if self.nodes[ret].i_height > MAX_EXPR_DEPTH {
                let m = mprintf(
                    b"fts5 expression tree is too large (maximum depth %d)",
                    &[Arg::Int(i64::from(MAX_EXPR_DEPTH))],
                );
                self.error(m);
                return None;
            }
        }
        Some(ret)
    }

    /// `sqlite3Fts5ParseImplicitAnd`
    fn implicit_and(&mut self, left: Option<usize>, right: Option<usize>) -> Option<usize> {
        if self.rc != ErrorCode::OK {
            return None;
        }
        let (l, r) = (left?, right?);
        let prev = if self.nodes[l].e_type == FTS5_AND {
            *self.nodes[l].children.last().expect("children")
        } else {
            l
        };
        if self.nodes[r].e_type == FTS5_EOF {
            self.ap.pop();
            Some(l)
        } else if self.nodes[prev].e_type == FTS5_EOF {
            let ret = if prev == l {
                r
            } else {
                let last = self.nodes[l].children.len() - 1;
                self.nodes[l].children[last] = r;
                l
            };
            let n_right = self.nodes[r].near.as_ref().map_or(0, |n| n.phrases.len());
            let at = self.ap.len() - 1 - n_right;
            self.ap.remove(at);
            Some(ret)
        } else {
            self.parse_node(FTS5_AND, Some(l), Some(r), None)
        }
    }

    /// `fts5ExprGetToken`: the next token and its code.
    fn get_token(&mut self, pos: &mut usize) -> (i32, Token) {
        let z = &self.input;
        let at = |i: usize| z.get(i).copied().unwrap_or(0);
        let mut i = *pos;
        while matches!(at(i), b' ' | b'\t' | b'\n' | b'\r') {
            i += 1;
        }
        let mut t = Token { start: i, n: 1 };
        let tok = match at(i) {
            b'(' => FTS5_LP,
            b')' => FTS5_RP,
            b'{' => FTS5_LCP,
            b'}' => FTS5_RCP,
            b':' => FTS5_COLON,
            b',' => FTS5_COMMA,
            b'+' => FTS5_PLUS,
            b'*' => FTS5_STAR,
            b'-' => FTS5_MINUS,
            b'^' => FTS5_CARET,
            0 => FTS5_EOF,
            b'"' => {
                let mut j = i + 1;
                loop {
                    if at(j) == b'"' {
                        j += 1;
                        if at(j) != b'"' {
                            break;
                        }
                    }
                    if at(j) == 0 {
                        self.error(b"unterminated string".to_vec());
                        return (FTS5_EOF, t);
                    }
                    j += 1;
                }
                t.n = j - i;
                FTS5_STRING
            }
            c => {
                if !is_bareword(c) {
                    let s = [c];
                    let m = mprintf(b"fts5: syntax error near \"%.1s\"", &[Arg::from(&s[..])]);
                    self.error(m);
                    return (FTS5_EOF, t);
                }
                let mut j = i + 1;
                while at(j) != 0 && is_bareword(at(j)) {
                    j += 1;
                }
                t.n = j - i;
                let w = &z[i..j];
                if w == b"OR" {
                    FTS5_OR
                } else if w == b"NOT" {
                    FTS5_NOT
                } else if w == b"AND" {
                    FTS5_AND
                } else {
                    FTS5_STRING
                }
            }
        };
        *pos = t.start + t.n;
        (tok, t)
    }
}

/// `fts5ParseTokenize`: add a token to the phrase being built.
fn add_token(ph: &mut Option<Phrase>, tflags: i32, tok: &[u8], b_tokendata: bool) {
    let n_query = |t: &[u8]| -> usize {
        if b_tokendata {
            t.iter().position(|&c| c == 0).unwrap_or(t.len())
        } else {
            t.len()
        }
    };
    if let Some(p) = ph.as_mut() {
        if !p.terms.is_empty() && tflags & TOKEN_COLOCATED != 0 {
            let syn = Term {
                term: tok.to_vec(),
                n_query_term: n_query(tok),
                ..Default::default()
            };
            let last = p.terms.last_mut().expect("a term");
            last.insert(1, syn);
            return;
        }
    }
    let p = ph.get_or_insert_with(Phrase::default);
    p.terms.push(vec![Term {
        term: tok.to_vec(),
        n_query_term: n_query(tok),
        ..Default::default()
    }]);
}

// ---------------------------------------------------------------------------
// The parser (Lemon's tables for fts5parse.y)
// ---------------------------------------------------------------------------

// (Lemon's YYNOCODE is 27; this parser never needs it.)
const YY_MAX_SHIFT: i32 = 34;
const YY_MIN_SHIFTREDUCE: i32 = 52;
const YY_MAX_SHIFTREDUCE: i32 = 79;
const YY_ERROR_ACTION: i32 = 80;
const YY_ACCEPT_ACTION: i32 = 81;
const YY_MIN_REDUCE: i32 = 83;
const YY_ACTTAB_COUNT: i32 = 105;
const YY_REDUCE_COUNT: i32 = 17;
const YYSTACKDEPTH: usize = 100;

static YY_ACTION: [u8; 105] = [
    81, 20, 96, 6, 28, 99, 98, 26, 26, 18, 96, 6, 28, 17, 98, 56, 26, 19, 96, 6, 28, 14, 98, 14,
    26, 31, 92, 96, 6, 28, 108, 98, 25, 26, 21, 96, 6, 28, 78, 98, 58, 26, 29, 96, 6, 28, 107, 98,
    22, 26, 24, 16, 12, 11, 1, 13, 13, 24, 16, 23, 11, 33, 34, 13, 97, 8, 27, 32, 98, 7, 26, 3, 4,
    5, 3, 4, 5, 3, 83, 4, 5, 3, 63, 5, 3, 62, 12, 2, 86, 13, 9, 30, 10, 10, 54, 57, 75, 78, 78, 53,
    57, 15, 82, 82, 71,
];
static YY_LOOKAHEAD: [u8; 121] = [
    16, 17, 18, 19, 20, 22, 22, 24, 24, 17, 18, 19, 20, 7, 22, 9, 24, 17, 18, 19, 20, 9, 22, 9, 24,
    13, 17, 18, 19, 20, 26, 22, 24, 24, 17, 18, 19, 20, 15, 22, 9, 24, 17, 18, 19, 20, 26, 22, 21,
    24, 6, 7, 9, 9, 10, 12, 12, 6, 7, 21, 9, 24, 25, 12, 18, 5, 20, 14, 22, 5, 24, 3, 1, 2, 3, 1,
    2, 3, 0, 1, 2, 3, 11, 2, 3, 11, 9, 10, 5, 12, 23, 24, 10, 10, 8, 9, 9, 15, 15, 8, 9, 9, 27, 27,
    11, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27, 27,
];
static YY_SHIFT_OFST: [u8; 35] = [
    44, 44, 44, 44, 44, 44, 51, 77, 43, 12, 14, 83, 82, 14, 23, 23, 31, 31, 71, 74, 78, 81, 86, 91,
    6, 53, 53, 60, 64, 68, 53, 87, 92, 53, 93,
];
static YY_REDUCE_OFST: [i8; 18] = [
    -16, -8, 0, 9, 17, 25, 46, -17, -17, 37, 67, 4, 4, 8, 4, 20, 27, 38,
];
static YY_DEFAULT: [u8; 35] = [
    80, 80, 80, 80, 80, 80, 95, 80, 80, 105, 80, 110, 110, 80, 110, 110, 80, 80, 80, 80, 80, 91,
    80, 80, 80, 101, 100, 80, 80, 90, 103, 80, 80, 104, 80,
];
static YY_RULE_LHS: [u8; 28] = [
    16, 20, 20, 20, 20, 21, 21, 17, 17, 17, 17, 17, 17, 19, 19, 18, 18, 22, 22, 22, 23, 23, 25, 25,
    24, 24, 26, 26,
];
static YY_RULE_NRHS: [i8; 28] = [
    -1, -4, -3, -1, -2, -2, -1, -3, -3, -3, -5, -3, -1, -1, -2, -1, -3, -1, -2, -5, -1, -2, 0, -2,
    -4, -2, -1, 0,
];

/// A value on the parser's stack (`fts5YYMINORTYPE`).
#[derive(Debug, Default)]
enum Minor {
    #[default]
    None,
    Tok(Token),
    Int(bool),
    Colset(Option<Colset>),
    Node(Option<usize>),
    Near(Option<Nearset>),
    Phrase(Option<usize>),
}

impl Minor {
    fn tok(&self) -> Token {
        match self {
            Minor::Tok(t) => *t,
            _ => Token::default(),
        }
    }
    fn take_colset(&mut self) -> Option<Colset> {
        match std::mem::take(self) {
            Minor::Colset(c) => c,
            _ => None,
        }
    }
    fn take_node(&mut self) -> Option<usize> {
        match std::mem::take(self) {
            Minor::Node(c) => c,
            _ => None,
        }
    }
    fn take_near(&mut self) -> Option<Nearset> {
        match std::mem::take(self) {
            Minor::Near(c) => c,
            _ => None,
        }
    }
    fn take_phrase(&mut self) -> Option<usize> {
        match std::mem::take(self) {
            Minor::Phrase(c) => c,
            _ => None,
        }
    }
    fn int(&self) -> bool {
        matches!(self, Minor::Int(true))
    }
}

struct StackEntry {
    stateno: i32,
    minor: Minor,
}

/// `fts5yy_find_shift_action`
fn find_shift_action(look: i32, state: i32) -> i32 {
    if state > YY_MAX_SHIFT {
        return state;
    }
    let i = i32::from(YY_SHIFT_OFST[state as usize]) + look;
    if YY_LOOKAHEAD[i as usize] as i32 != look {
        return i32::from(YY_DEFAULT[state as usize]);
    }
    i32::from(YY_ACTION[i as usize])
}

/// `fts5yy_find_reduce_action`
fn find_reduce_action(state: i32, look: i32) -> i32 {
    if state > YY_REDUCE_COUNT {
        return i32::from(YY_DEFAULT[state as usize]);
    }
    let i = i32::from(YY_REDUCE_OFST[state as usize]) + look;
    if !(0..YY_ACTTAB_COUNT).contains(&i) || YY_LOOKAHEAD[i as usize] as i32 != look {
        return i32::from(YY_DEFAULT[state as usize]);
    }
    i32::from(YY_ACTION[i as usize])
}

/// The Lemon parser (`sqlite3Fts5Parser` and its stack).
struct Parser {
    stack: Vec<StackEntry>,
    done: bool,
}

impl Parser {
    fn new() -> Parser {
        Parser {
            stack: vec![StackEntry {
                stateno: 0,
                minor: Minor::None,
            }],
            done: false,
        }
    }

    /// `fts5yyStackOverflow`
    fn overflow(&mut self, p: &mut Parse<'_>) {
        self.stack.truncate(1);
        p.error(b"fts5: parser stack overflow".to_vec());
    }

    /// `fts5yy_shift`
    fn shift(&mut self, p: &mut Parse<'_>, mut new_state: i32, minor: Token) {
        if self.stack.len() > YYSTACKDEPTH - 1 {
            self.overflow(p);
            return;
        }
        if new_state > YY_MAX_SHIFT {
            new_state += YY_MIN_REDUCE - YY_MIN_SHIFTREDUCE;
        }
        self.stack.push(StackEntry {
            stateno: new_state,
            minor: Minor::Tok(minor),
        });
    }

    /// `fts5yy_reduce`
    fn reduce(&mut self, p: &mut Parse<'_>, rule: usize) -> i32 {
        let top = self.stack.len() - 1;
        // m(k) is fts5yymsp[k] (k <= 0; 1 is one past the top).
        let idx = |k: isize| (top as isize + k) as usize;
        let mut lhs = Minor::None;
        macro_rules! m {
            ($k:expr) => {
                self.stack[idx($k)].minor
            };
        }
        match rule {
            0 => {
                let n = m!(0).take_node();
                p.expr = n;
            }
            1 => {
                let c = m!(-1).take_colset();
                lhs = Minor::Colset(p.colset_invert(c));
            }
            2 => {
                lhs = Minor::Colset(m!(-1).take_colset());
            }
            3 => {
                let t = m!(0).tok();
                lhs = Minor::Colset(p.parse_colset(None, t));
            }
            4 => {
                let t = m!(0).tok();
                let c = p.parse_colset(None, t);
                lhs = Minor::Colset(p.colset_invert(c));
            }
            5 => {
                let c = m!(-1).take_colset();
                let t = m!(0).tok();
                lhs = Minor::Colset(p.parse_colset(c, t));
            }
            6 => {
                let t = m!(0).tok();
                lhs = Minor::Colset(p.parse_colset(None, t));
            }
            7..=9 => {
                let r = m!(0).take_node();
                let l = m!(-2).take_node();
                let e = [FTS5_AND, FTS5_OR, FTS5_NOT][rule - 7];
                lhs = Minor::Node(p.parse_node(e, l, r, None));
            }
            10 => {
                let e = m!(-1).take_node();
                let c = m!(-4).take_colset();
                p.set_colset(e, c);
                lhs = Minor::Node(e);
            }
            11 => {
                lhs = Minor::Node(m!(-1).take_node());
            }
            12 | 13 => {
                lhs = Minor::Node(m!(0).take_node());
            }
            14 => {
                let r = m!(0).take_node();
                let l = m!(-1).take_node();
                lhs = Minor::Node(p.implicit_and(l, r));
            }
            15 => {
                let n = m!(0).take_near();
                lhs = Minor::Node(p.parse_node(FTS5_STRING, None, None, n));
            }
            16 => {
                let n = m!(0).take_near();
                let c = m!(-2).take_colset();
                let node = p.parse_node(FTS5_STRING, None, None, n);
                p.set_colset(node, c);
                lhs = Minor::Node(node);
            }
            17 => {
                let ph = m!(0).take_phrase();
                lhs = Minor::Near(p.parse_nearset(None, ph));
            }
            18 => {
                let ph = m!(0).take_phrase();
                if let Some(i) = ph {
                    if let Some(t) = p.phrases[i].terms.first_mut() {
                        t[0].b_first = true;
                    }
                }
                lhs = Minor::Near(p.parse_nearset(None, ph));
            }
            19 => {
                let near_tok = m!(-4).tok();
                if p.tok(near_tok) != b"NEAR" {
                    p.syntax_error(near_tok);
                }
                let mut ns = m!(-2).take_near();
                let dist = m!(-1).tok();
                p.set_distance(&mut ns, dist);
                lhs = Minor::Near(ns);
            }
            20 => {
                let ph = m!(0).take_phrase();
                lhs = Minor::Near(p.parse_nearset(None, ph));
            }
            21 => {
                let ph = m!(0).take_phrase();
                let ns = m!(-1).take_near();
                lhs = Minor::Near(p.parse_nearset(ns, ph));
            }
            22 => {
                lhs = Minor::Tok(Token { start: 0, n: 0 });
            }
            23 => {
                lhs = Minor::Tok(m!(0).tok());
            }
            24 => {
                let star = m!(0).int();
                let t = m!(-1).tok();
                let ph = m!(-3).take_phrase();
                lhs = Minor::Phrase(if p.rc == ErrorCode::OK {
                    ph.and_then(|x| p.parse_term(Some(x), t, star))
                } else {
                    None
                });
            }
            25 => {
                let star = m!(0).int();
                let t = m!(-1).tok();
                lhs = Minor::Phrase(if p.rc == ErrorCode::OK {
                    p.parse_term(None, t, star)
                } else {
                    None
                });
            }
            26 => lhs = Minor::Int(true),
            27 => lhs = Minor::Int(false),
            _ => {}
        }
        let goto = i32::from(YY_RULE_LHS[rule]);
        let size = i32::from(YY_RULE_NRHS[rule]);
        let base = (top as i32 + size) as usize;
        let act = find_reduce_action(self.stack[base].stateno, goto);
        self.stack.truncate(base + 1);
        self.stack.push(StackEntry {
            stateno: act,
            minor: lhs,
        });
        act
    }

    /// `sqlite3Fts5Parser`: feed one token.
    fn feed(&mut self, p: &mut Parse<'_>, major: i32, minor: Token) {
        if self.done {
            return;
        }
        let mut act = self.stack.last().expect("stack").stateno;
        loop {
            act = find_shift_action(major, act);
            if act >= YY_MIN_REDUCE {
                let rule = (act - YY_MIN_REDUCE) as usize;
                if YY_RULE_NRHS[rule] == 0 && self.stack.len() >= YYSTACKDEPTH {
                    self.overflow(p);
                    break;
                }
                act = self.reduce(p, rule);
            } else if act <= YY_MAX_SHIFTREDUCE {
                self.shift(p, act, minor);
                break;
            } else if act == YY_ACCEPT_ACTION {
                self.stack.pop();
                self.done = true;
                return;
            } else {
                debug_assert_eq!(act, YY_ERROR_ACTION);
                p.syntax_error(minor);
                break;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Making expressions
// ---------------------------------------------------------------------------

/// The result of [`Fts5Expr::new`]: the expression (none for an empty
/// query in a pattern), or a code and message.
pub(crate) type ExprResult = Result<Fts5Expr, (ErrorCode, Option<Vec<u8>>)>;

impl Fts5Expr {
    /// `sqlite3Fts5ExprNew`
    pub(crate) fn new(
        cfg: &mut Fts5Config,
        b_phrase_to_and: bool,
        i_col: i32,
        z_expr: &[u8],
    ) -> ExprResult {
        let mut input = z_expr.to_vec();
        if let Some(p) = input.iter().position(|&c| c == 0) {
            input.truncate(p);
        }
        let mut sp = Parse {
            cfg,
            err: None,
            rc: ErrorCode::OK,
            ap: Vec::new(),
            expr: None,
            b_phrase_to_and,
            nodes: Vec::new(),
            phrases: Vec::new(),
            input,
        };
        let mut parser = Parser::new();
        let mut pos = 0usize;
        loop {
            let (t, tok) = sp.get_token(&mut pos);
            parser.feed(&mut sp, t, tok);
            if !(sp.rc == ErrorCode::OK && t != FTS5_EOF) {
                break;
            }
        }
        if sp.rc == ErrorCode::OK && (i_col as usize) < sp.cfg.cols.len() {
            let e = sp.expr;
            sp.set_colset(e, Some(vec![i_col]));
        }
        if sp.rc != ErrorCode::OK {
            return Err((sp.rc, sp.err));
        }
        let mut nodes = sp.nodes;
        let root = match sp.expr {
            Some(r) => r,
            None => {
                // An empty expression: a node of type 0 (FTS5_EOF).
                nodes.push(Node::default());
                nodes.len() - 1
            }
        };
        Ok(Fts5Expr {
            nodes,
            phrases: sp.phrases,
            ap: sp.ap,
            root,
            b_desc: false,
        })
    }

    /// `sqlite3Fts5ExprPattern`: an expression for a LIKE or GLOB pattern
    /// (`None` if it holds no run of three characters).
    pub(crate) fn pattern(
        cfg: &mut Fts5Config,
        b_glob: bool,
        mut i_col: i32,
        text: &[u8],
    ) -> Result<Option<Fts5Expr>, (ErrorCode, Option<Vec<u8>>)> {
        let n_text = text.len();
        let spec: [u8; 3] = if b_glob { *b"*?[" } else { [b'_', b'%', 0] };
        let at = |i: usize| text.get(i).copied().unwrap_or(0);
        let mut out = Vec::new();
        let mut i = 0usize;
        let mut first = 0usize;
        while i <= n_text {
            if i == n_text || at(i) == spec[0] || at(i) == spec[1] || at(i) == spec[2] {
                let n_char = text[first.min(i)..i]
                    .iter()
                    .filter(|&&c| c & 0xC0 != 0x80)
                    .count();
                if n_char >= 3 {
                    out.push(b'"');
                    for &c in &text[first..i] {
                        out.push(c);
                        if c == b'"' {
                            out.push(b'"');
                        }
                    }
                    out.push(b'"');
                    out.push(b' ');
                }
                if at(i) == spec[2] {
                    i += 2;
                    if at(i - 1) == b'^' {
                        i += 1;
                    }
                    while i < n_text && at(i) != b']' {
                        i += 1;
                    }
                }
                first = i + 1;
            }
            i += 1;
        }
        if out.is_empty() {
            return Ok(None);
        }
        let mut b_and = false;
        if cfg.e_detail != DETAIL_FULL {
            b_and = true;
            if cfg.e_detail == DETAIL_NONE {
                i_col = cfg.cols.len() as i32;
            }
        }
        Fts5Expr::new(cfg, b_and, i_col, &out).map(Some)
    }

    /// `sqlite3Fts5ExprAnd`: `self AND p2` (p2's phrases come first).
    pub(crate) fn and(p1: Option<Fts5Expr>, p2: Option<Fts5Expr>) -> Option<Fts5Expr> {
        let (mut a, b) = match (p1, p2) {
            (Some(a), Some(b)) => (a, b),
            (a, None) => return a,
            (None, b) => return b,
        };
        let n_off = a.nodes.len();
        let p_off = a.phrases.len();
        for mut n in b.nodes {
            if let Some(ns) = n.near.as_mut() {
                for ph in &mut ns.phrases {
                    *ph += p_off;
                }
            }
            for c in &mut n.children {
                *c += n_off;
            }
            a.nodes.push(n);
        }
        for mut ph in b.phrases {
            ph.node += n_off;
            a.phrases.push(ph);
        }
        let b_root = b.root + n_off;
        let mut ap: Vec<usize> = b.ap.iter().map(|x| x + p_off).collect();
        ap.extend_from_slice(&a.ap);
        a.ap = ap;
        // sqlite3Fts5ParseNode(FTS5_AND, p1.root, p2.root)
        let l = a.root;
        let r = b_root;
        let new = Node {
            e_type: FTS5_AND,
            ..Default::default()
        };
        a.nodes.push(new);
        let ret = a.nodes.len() - 1;
        for sub in [l, r] {
            let ii = a.nodes[ret].children.len();
            if a.nodes[sub].e_type == FTS5_AND {
                let ch = a.nodes[sub].children.clone();
                a.nodes[ret].children.extend(ch);
            } else {
                a.nodes[ret].children.push(sub);
            }
            for k in ii..a.nodes[ret].children.len() {
                let c = a.nodes[ret].children[k];
                a.nodes[ret].i_height = a.nodes[ret].i_height.max(a.nodes[c].i_height + 1);
            }
        }
        a.root = ret;
        Some(a)
    }

    /// `sqlite3Fts5ExprClonePhrase`: an expression of phrase `i` alone.
    pub(crate) fn clone_phrase(&self, cfg: &Fts5Config, i: usize) -> Result<Fts5Expr, ErrorCode> {
        if i >= self.ap.len() {
            return Err(ErrorCode::RANGE);
        }
        let orig = &self.phrases[self.ap[i]];
        let colset = self.nodes[orig.node]
            .near
            .as_ref()
            .and_then(|n| n.colset.clone());
        let mut ph: Option<Phrase> = None;
        for t in &orig.terms {
            let mut tflags = 0;
            for s in t {
                add_token(&mut ph, tflags, &s.term, cfg.b_tokendata);
                tflags = TOKEN_COLOCATED;
            }
            let p = ph.as_mut().expect("phrase");
            let last = p.terms.last_mut().expect("term");
            last[0].b_prefix = t[0].b_prefix;
            last[0].b_first = t[0].b_first;
        }
        let ph = ph.unwrap_or_default();
        let simple = orig.terms.len() == 1 && orig.terms[0].len() == 1 && !orig.terms[0][0].b_first;
        let mut e = Fts5Expr::default();
        e.nodes.push(Node {
            e_type: if simple { FTS5_TERM } else { FTS5_STRING },
            near: Some(Nearset {
                n_near: 0,
                colset,
                phrases: vec![0],
            }),
            ..Default::default()
        });
        e.phrases.push(Phrase { node: 0, ..ph });
        e.ap = vec![0];
        e.root = 0;
        Ok(e)
    }

    /// `sqlite3Fts5ExprPhraseCount`
    pub(crate) fn phrase_count(&self) -> usize {
        self.ap.len()
    }

    /// `sqlite3Fts5ExprPhraseSize`
    pub(crate) fn phrase_size(&self, i: i32) -> i32 {
        if i < 0 || i as usize >= self.ap.len() {
            return 0;
        }
        self.phrases[self.ap[i as usize]].terms.len() as i32
    }

    // ---- evaluation ----

    fn rowid_cmp(&self, l: i64, r: i64) -> i32 {
        if !self.b_desc {
            if l < r {
                return -1;
            }
            i32::from(l > r)
        } else {
            if l > r {
                return -1;
            }
            i32::from(l < r)
        }
    }

    /// `fts5NodeCompare`
    fn node_compare(&self, a: usize, b: usize) -> i32 {
        if self.nodes[b].b_eof {
            return -1;
        }
        if self.nodes[a].b_eof {
            return 1;
        }
        self.rowid_cmp(self.nodes[a].i_rowid, self.nodes[b].i_rowid)
    }

    /// `fts5ExprSetEof`
    fn set_eof(&mut self, n: usize) {
        self.nodes[n].b_eof = true;
        self.nodes[n].b_nomatch = false;
        for c in self.nodes[n].children.clone() {
            self.set_eof(c);
        }
    }

    /// `fts5ExprNodeZeroPoslist`
    fn zero_poslist(&mut self, n: usize) {
        let e = self.nodes[n].e_type;
        if e == FTS5_STRING || e == FTS5_TERM {
            for ph in self.nodes[n].near.as_ref().expect("near").phrases.clone() {
                self.phrases[ph].n = 0;
            }
        } else {
            for c in self.nodes[n].children.clone() {
                self.zero_poslist(c);
            }
        }
    }

    /// `fts5ExprSynonymRowid`
    fn synonym_rowid(chain: &[Term], b_desc: bool, eof: Option<&mut bool>) -> i64 {
        let mut ret = 0i64;
        let mut valid = false;
        for p in chain {
            if !p.eof() {
                let r = p.rowid();
                if !valid || b_desc != (r < ret) {
                    ret = r;
                    valid = true;
                }
            }
        }
        if let Some(e) = eof {
            if !valid {
                *e = true;
            }
        }
        ret
    }

    /// `fts5ExprSynonymList`: the merged position list of a term and its
    /// synonyms at `rowid`.
    fn synonym_list(chain: &[Term], rowid: i64) -> Vec<u8> {
        let mut lists: Vec<&[u8]> = Vec::new();
        for p in chain {
            if let Some(it) = &p.iter {
                if !it.base.b_eof && it.base.i_rowid == rowid {
                    if it.base.n_data == 0 {
                        continue;
                    }
                    lists.push(it.base.poslist());
                }
            }
        }
        if lists.len() == 1 {
            return lists[0].to_vec();
        }
        let mut readers: Vec<PoslistReader> = lists.iter().map(|l| PoslistReader::new(l)).collect();
        let mut out = Vec::new();
        let mut w = PoslistWriter::default();
        let mut prev = -1i64;
        loop {
            let mut min = i64::MAX;
            for (k, r) in readers.iter_mut().enumerate() {
                if !r.b_eof {
                    if r.i_pos == prev && r.next(lists[k]) {
                        continue;
                    }
                    if r.i_pos < min {
                        min = r.i_pos;
                    }
                }
            }
            if min == i64::MAX {
                break;
            }
            w.append(&mut out, min);
            prev = min;
        }
        out
    }

    /// `fts5ExprPhraseIsMatch`
    fn phrase_is_match(&mut self, node: usize, ph: usize) -> bool {
        let rowid = self.nodes[node].i_rowid;
        let phrase = &self.phrases[ph];
        let b_first = phrase.terms[0][0].b_first;
        let lists: Vec<Vec<u8>> = phrase
            .terms
            .iter()
            .map(|t| {
                if t.len() > 1 {
                    Self::synonym_list(t, rowid)
                } else {
                    t[0].iter
                        .as_ref()
                        .map(|i| i.base.poslist().to_vec())
                        .unwrap_or_default()
                }
            })
            .collect();
        let mut out = Vec::new();
        let mut w = PoslistWriter::default();
        let mut readers: Vec<PoslistReader> = lists.iter().map(|l| PoslistReader::new(l)).collect();
        'outer: {
            if readers.iter().any(|r| r.b_eof) {
                break 'outer;
            }
            loop {
                let mut pos = readers[0].i_pos;
                loop {
                    let mut b_match = true;
                    for (i, r) in readers.iter_mut().enumerate() {
                        let adj = pos + i as i64;
                        if r.i_pos != adj {
                            b_match = false;
                            while r.i_pos < adj {
                                if r.next(&lists[i]) {
                                    break 'outer;
                                }
                            }
                            if r.i_pos > adj {
                                pos = r.i_pos - i as i64;
                            }
                        }
                    }
                    if b_match {
                        break;
                    }
                }
                if !b_first || super::pos2offset(pos) == 0 {
                    w.append(&mut out, pos);
                }
                for (i, r) in readers.iter_mut().enumerate() {
                    if r.next(&lists[i]) {
                        break 'outer;
                    }
                }
            }
        }
        let m = !out.is_empty();
        self.phrases[ph].set_poslist(&out);
        m
    }

    /// `fts5ExprNearIsMatch`
    fn near_is_match(&mut self, near: &Nearset) -> bool {
        // Fts5LookaheadReader over each phrase's list.
        #[derive(Clone, Copy)]
        struct La {
            i: usize,
            pos: i64,
            look: i64,
        }
        const LA_EOF: i64 = 1 << 62;
        let lists: Vec<Vec<u8>> = near
            .phrases
            .iter()
            .map(|&p| self.phrases[p].pl().to_vec())
            .collect();
        let next = |r: &mut La, a: &[u8]| -> bool {
            r.pos = r.look;
            if poslist_next64(a, &mut r.i, &mut r.look) {
                r.look = LA_EOF;
            }
            r.pos == LA_EOF
        };
        let mut rd: Vec<La> = Vec::new();
        for l in &lists {
            let mut r = La {
                i: 0,
                pos: 0,
                look: 0,
            };
            next(&mut r, l);
            next(&mut r, l);
            rd.push(r);
        }
        let mut outs: Vec<Vec<u8>> = vec![Vec::new(); lists.len()];
        let mut prevs = vec![0i64; lists.len()];
        let n_terms: Vec<i64> = near
            .phrases
            .iter()
            .map(|&p| self.phrases[p].terms.len() as i64)
            .collect();
        'out: loop {
            let mut max = rd[0].pos;
            loop {
                let mut b_match = true;
                for i in 0..rd.len() {
                    let min = max - n_terms[i] - i64::from(near.n_near);
                    if rd[i].pos < min || rd[i].pos > max {
                        b_match = false;
                        while rd[i].pos < min {
                            if next(&mut rd[i], &lists[i]) {
                                break 'out;
                            }
                        }
                        if rd[i].pos > max {
                            max = rd[i].pos;
                        }
                    }
                }
                if b_match {
                    break;
                }
            }
            for i in 0..rd.len() {
                let pos = rd[i].pos;
                if outs[i].is_empty() || pos != prevs[i] {
                    poslist_safe_append(&mut outs[i], &mut prevs[i], pos);
                }
            }
            let mut adv = 0;
            let mut min = rd[0].look;
            for (i, r) in rd.iter().enumerate() {
                if r.look < min {
                    min = r.look;
                    adv = i;
                }
            }
            if next(&mut rd[adv], &lists[adv]) {
                break 'out;
            }
        }
        let ret = !outs[0].is_empty();
        for (k, &p) in near.phrases.iter().enumerate() {
            let o = std::mem::take(&mut outs[k]);
            self.phrases[p].set_poslist(&o);
        }
        ret
    }

    /// `fts5ExprNearTest`
    fn near_test(&mut self, ix: &Ix<'_>, rc: &mut ErrorCode, node: usize) -> bool {
        let near = self.nodes[node].near.clone().expect("near");
        if ix.cfg.e_detail != DETAIL_FULL {
            let rowid = self.nodes[node].i_rowid;
            let ph = &mut self.phrases[near.phrases[0]];
            ph.n = 0;
            for t in &ph.terms[0] {
                if let Some(it) = &t.iter {
                    if !it.base.b_eof && it.base.i_rowid == rowid && it.base.n_data > 0 {
                        ph.n = 1;
                    }
                }
            }
            return ph.n != 0;
        }
        let mut i = 0;
        while *rc == ErrorCode::OK && i < near.phrases.len() {
            let p = near.phrases[i];
            let ph = &self.phrases[p];
            if ph.terms.len() > 1
                || ph.terms[0].len() > 1
                || near.colset.is_some()
                || ph.terms[0][0].b_first
            {
                if !self.phrase_is_match(node, p) {
                    break;
                }
            } else {
                let d = ph.terms[0][0]
                    .iter
                    .as_ref()
                    .map(|i| i.base.poslist().to_vec())
                    .unwrap_or_default();
                self.phrases[p].set_poslist(&d);
            }
            i += 1;
        }
        i == near.phrases.len() && (i == 1 || self.near_is_match(&near))
    }

    /// `fts5ExprNearInitAll`
    fn near_init_all(&mut self, ix: &mut Ix<'_>, node: usize) -> ErrorCode {
        let near = self.nodes[node].near.clone().expect("near");
        for &p in &near.phrases {
            if self.phrases[p].terms.is_empty() {
                self.nodes[node].b_eof = true;
                return ErrorCode::OK;
            }
            for j in 0..self.phrases[p].terms.len() {
                let b_prefix = self.phrases[p].terms[j][0].b_prefix;
                let mut hit = false;
                for k in 0..self.phrases[p].terms[j].len() {
                    let t = &mut self.phrases[p].terms[j][k];
                    if let Some(old) = t.iter.take() {
                        ix.iter_close(old);
                    }
                    let flags = (if b_prefix { query::PREFIX } else { 0 })
                        | (if self.b_desc { query::DESC } else { 0 });
                    let tok = t.term[..t.n_query_term].to_vec();
                    match ix.query(&tok, flags, near.colset.as_ref()) {
                        Ok(it) => {
                            if !it.base.b_eof {
                                hit = true;
                            }
                            self.phrases[p].terms[j][k].iter = Some(it);
                        }
                        Err(rc) => return rc,
                    }
                }
                if !hit {
                    self.nodes[node].b_eof = true;
                    return ErrorCode::OK;
                }
            }
        }
        self.nodes[node].b_eof = false;
        ErrorCode::OK
    }

    /// `fts5ExprAdvanceto`: true at the end.
    fn advanceto(
        ix: &mut Ix<'_>,
        it: &mut Fts5Iter,
        b_desc: bool,
        last: &mut i64,
        rc: &mut ErrorCode,
        eof: &mut bool,
    ) -> bool {
        let mut r = it.base.i_rowid;
        if (!b_desc && *last > r) || (b_desc && *last < r) {
            let c = ix.iter_next_from(it, *last);
            if c != ErrorCode::OK || it.base.b_eof {
                *rc = c;
                *eof = true;
                return true;
            }
            r = it.base.i_rowid;
        }
        *last = r;
        false
    }

    /// `fts5ExprSynonymAdvanceto`: true at the end.
    fn synonym_advanceto(
        ix: &mut Ix<'_>,
        chain: &mut [Term],
        b_desc: bool,
        last: &mut i64,
        rc: &mut ErrorCode,
    ) -> bool {
        let mut c = ErrorCode::OK;
        for p in chain.iter_mut() {
            if c != ErrorCode::OK {
                break;
            }
            if !p.eof() {
                let r = p.rowid();
                if (!b_desc && *last > r) || (b_desc && *last < r) {
                    c = ix.iter_next_from(p.it(), *last);
                }
            }
        }
        if c != ErrorCode::OK {
            *rc = c;
            true
        } else {
            let mut eof = false;
            *last = Self::synonym_rowid(chain, b_desc, Some(&mut eof));
            eof
        }
    }

    /// `fts5ExprNodeTest_STRING`
    fn test_string(&mut self, ix: &mut Ix<'_>, node: usize) -> ErrorCode {
        let near = self.nodes[node].near.clone().expect("near");
        let b_desc = self.b_desc;
        let left = near.phrases[0];
        let mut rc = ErrorCode::OK;
        let mut last = if self.phrases[left].terms[0].len() > 1 {
            Self::synonym_rowid(&self.phrases[left].terms[0], b_desc, None)
        } else {
            self.phrases[left].terms[0][0].rowid()
        };
        loop {
            let mut b_match = true;
            for &p in &near.phrases {
                for j in 0..self.phrases[p].terms.len() {
                    let chain = &mut self.phrases[p].terms[j];
                    if chain.len() > 1 {
                        let r = Self::synonym_rowid(chain, b_desc, None);
                        if r == last {
                            continue;
                        }
                        b_match = false;
                        if Self::synonym_advanceto(ix, chain, b_desc, &mut last, &mut rc) {
                            self.nodes[node].b_nomatch = false;
                            self.nodes[node].b_eof = true;
                            return rc;
                        }
                    } else {
                        if chain[0].rowid() == last {
                            continue;
                        }
                        b_match = false;
                        let mut eof = self.nodes[node].b_eof;
                        let done = Self::advanceto(
                            ix,
                            chain[0].it(),
                            b_desc,
                            &mut last,
                            &mut rc,
                            &mut eof,
                        );
                        self.nodes[node].b_eof = eof;
                        if done {
                            return rc;
                        }
                    }
                }
            }
            if b_match {
                break;
            }
        }
        self.nodes[node].i_rowid = last;
        let t = self.near_test(ix, &mut rc, node);
        self.nodes[node].b_nomatch = !t && rc == ErrorCode::OK;
        rc
    }

    /// `fts5ExprNodeNext_STRING`
    fn next_string(
        &mut self,
        ix: &mut Ix<'_>,
        node: usize,
        b_from: bool,
        i_from: i64,
    ) -> ErrorCode {
        let ph = self.nodes[node].near.as_ref().expect("near").phrases[0];
        let b_desc = self.b_desc;
        let mut rc = ErrorCode::OK;
        self.nodes[node].b_nomatch = false;
        let chain = &mut self.phrases[ph].terms[0];
        if chain.len() > 1 {
            let mut eof = true;
            let r = Self::synonym_rowid(chain, b_desc, None);
            for p in chain.iter_mut() {
                if !p.eof() {
                    let ii = p.rowid();
                    if ii == r || (b_from && ii != i_from && (ii > i_from) == b_desc) {
                        rc = if b_from {
                            ix.iter_next_from(p.it(), i_from)
                        } else {
                            ix.iter_next(p.it())
                        };
                        if rc != ErrorCode::OK {
                            break;
                        }
                        if !p.eof() {
                            eof = false;
                        }
                    } else {
                        eof = false;
                    }
                }
            }
            self.nodes[node].b_eof = rc != ErrorCode::OK || eof;
        } else {
            let it = chain[0].it();
            rc = if b_from {
                ix.iter_next_from(it, i_from)
            } else {
                ix.iter_next(it)
            };
            self.nodes[node].b_eof = rc != ErrorCode::OK || it.base.b_eof;
        }
        if !self.nodes[node].b_eof {
            rc = self.test_string(ix, node);
        }
        rc
    }

    /// `fts5ExprNodeTest_TERM`
    fn test_term(&mut self, ix: &Ix<'_>, node: usize) {
        let p = self.nodes[node].near.as_ref().expect("near").phrases[0];
        let ph = &mut self.phrases[p];
        let it = ph.terms[0][0].iter.as_ref().expect("iterator");
        ph.n = it.base.n_data;
        if ix.cfg.e_detail == DETAIL_FULL {
            ph.poslist.clear();
            ph.poslist.extend_from_slice(it.base.poslist());
        }
        let rowid = it.base.i_rowid;
        let n = ph.n;
        self.nodes[node].i_rowid = rowid;
        self.nodes[node].b_nomatch = n == 0;
    }

    /// `fts5ExprNodeNext_TERM`
    fn next_term(&mut self, ix: &mut Ix<'_>, node: usize, b_from: bool, i_from: i64) -> ErrorCode {
        let p = self.nodes[node].near.as_ref().expect("near").phrases[0];
        let it = self.phrases[p].terms[0][0].it();
        let rc = if b_from {
            ix.iter_next_from(it, i_from)
        } else {
            ix.iter_next(it)
        };
        if rc == ErrorCode::OK && !it.base.b_eof {
            self.test_term(ix, node);
        } else {
            self.nodes[node].b_eof = true;
            self.nodes[node].b_nomatch = false;
        }
        rc
    }

    /// `fts5ExprNodeTest_OR`
    fn test_or(&mut self, node: usize) {
        let ch = self.nodes[node].children.clone();
        let mut next = ch[0];
        for &c in &ch[1..] {
            let cmp = self.node_compare(next, c);
            if cmp > 0 || (cmp == 0 && !self.nodes[c].b_nomatch) {
                next = c;
            }
        }
        let (r, e, nm) = (
            self.nodes[next].i_rowid,
            self.nodes[next].b_eof,
            self.nodes[next].b_nomatch,
        );
        let n = &mut self.nodes[node];
        n.i_rowid = r;
        n.b_eof = e;
        n.b_nomatch = nm;
    }

    /// `fts5ExprNodeNext_OR`
    fn next_or(&mut self, ix: &mut Ix<'_>, node: usize, b_from: bool, i_from: i64) -> ErrorCode {
        let last = self.nodes[node].i_rowid;
        for c in self.nodes[node].children.clone() {
            if !self.nodes[c].b_eof
                && (self.nodes[c].i_rowid == last
                    || (b_from && self.rowid_cmp(self.nodes[c].i_rowid, i_from) < 0))
            {
                let rc = self.node_next(ix, c, b_from, i_from);
                if rc != ErrorCode::OK {
                    self.nodes[node].b_nomatch = false;
                    return rc;
                }
            }
        }
        self.test_or(node);
        ErrorCode::OK
    }

    /// `fts5ExprNodeTest_AND`
    fn test_and(&mut self, ix: &mut Ix<'_>, node: usize) -> ErrorCode {
        let mut last = self.nodes[node].i_rowid;
        let ch = self.nodes[node].children.clone();
        loop {
            self.nodes[node].b_nomatch = false;
            let mut b_match = true;
            for &c in &ch {
                let cmp = self.rowid_cmp(last, self.nodes[c].i_rowid);
                if cmp > 0 {
                    let rc = self.node_next(ix, c, true, last);
                    if rc != ErrorCode::OK {
                        self.nodes[node].b_nomatch = false;
                        return rc;
                    }
                }
                if self.nodes[c].b_eof {
                    self.set_eof(node);
                    b_match = true;
                    break;
                } else if last != self.nodes[c].i_rowid {
                    b_match = false;
                    last = self.nodes[c].i_rowid;
                }
                if self.nodes[c].b_nomatch {
                    self.nodes[node].b_nomatch = true;
                }
            }
            if b_match {
                break;
            }
        }
        if self.nodes[node].b_nomatch && node != self.root {
            self.zero_poslist(node);
        }
        self.nodes[node].i_rowid = last;
        ErrorCode::OK
    }

    /// `fts5ExprNodeNext_AND`
    fn next_and(&mut self, ix: &mut Ix<'_>, node: usize, b_from: bool, i_from: i64) -> ErrorCode {
        let c0 = self.nodes[node].children[0];
        let mut rc = self.node_next(ix, c0, b_from, i_from);
        if rc == ErrorCode::OK {
            rc = self.test_and(ix, node);
        } else {
            self.nodes[node].b_nomatch = false;
        }
        rc
    }

    /// `fts5ExprNodeTest_NOT`
    fn test_not(&mut self, ix: &mut Ix<'_>, node: usize) -> ErrorCode {
        let (p1, p2) = (self.nodes[node].children[0], self.nodes[node].children[1]);
        let mut rc = ErrorCode::OK;
        while rc == ErrorCode::OK && !self.nodes[p1].b_eof {
            let mut cmp = self.node_compare(p1, p2);
            if cmp > 0 {
                let r = self.nodes[p1].i_rowid;
                rc = self.node_next(ix, p2, true, r);
                cmp = self.node_compare(p1, p2);
            }
            if cmp != 0 || self.nodes[p2].b_nomatch {
                break;
            }
            rc = self.node_next(ix, p1, false, 0);
        }
        let (e, nm, r) = (
            self.nodes[p1].b_eof,
            self.nodes[p1].b_nomatch,
            self.nodes[p1].i_rowid,
        );
        let n = &mut self.nodes[node];
        n.b_eof = e;
        n.b_nomatch = nm;
        n.i_rowid = r;
        if e {
            self.zero_poslist(p2);
        }
        rc
    }

    /// `fts5ExprNodeNext_NOT`
    fn next_not(&mut self, ix: &mut Ix<'_>, node: usize, b_from: bool, i_from: i64) -> ErrorCode {
        let c0 = self.nodes[node].children[0];
        let mut rc = self.node_next(ix, c0, b_from, i_from);
        if rc == ErrorCode::OK {
            rc = self.test_not(ix, node);
        }
        if rc != ErrorCode::OK {
            self.nodes[node].b_nomatch = false;
        }
        rc
    }

    /// `fts5ExprNodeNext` (the node's `xNext`).
    fn node_next(&mut self, ix: &mut Ix<'_>, node: usize, b_from: bool, i_from: i64) -> ErrorCode {
        match self.nodes[node].e_type {
            FTS5_STRING => self.next_string(ix, node, b_from, i_from),
            FTS5_TERM => self.next_term(ix, node, b_from, i_from),
            FTS5_OR => self.next_or(ix, node, b_from, i_from),
            FTS5_AND => self.next_and(ix, node, b_from, i_from),
            FTS5_NOT => self.next_not(ix, node, b_from, i_from),
            _ => ErrorCode::OK,
        }
    }

    /// `fts5ExprNodeTest`
    fn node_test(&mut self, ix: &mut Ix<'_>, node: usize) -> ErrorCode {
        if self.nodes[node].b_eof {
            return ErrorCode::OK;
        }
        match self.nodes[node].e_type {
            FTS5_STRING => self.test_string(ix, node),
            FTS5_TERM => {
                self.test_term(ix, node);
                ErrorCode::OK
            }
            FTS5_AND => self.test_and(ix, node),
            FTS5_OR => {
                self.test_or(node);
                ErrorCode::OK
            }
            _ => self.test_not(ix, node),
        }
    }

    /// `fts5ExprNodeFirst`
    fn node_first(&mut self, ix: &mut Ix<'_>, node: usize) -> ErrorCode {
        let mut rc = ErrorCode::OK;
        self.nodes[node].b_eof = false;
        self.nodes[node].b_nomatch = false;
        let e = self.nodes[node].e_type;
        if e == FTS5_STRING || e == FTS5_TERM {
            rc = self.near_init_all(ix, node);
        } else if e == FTS5_EOF {
            self.nodes[node].b_eof = true;
        } else {
            let ch = self.nodes[node].children.clone();
            let mut n_eof = 0;
            for &c in &ch {
                if rc != ErrorCode::OK {
                    break;
                }
                rc = self.node_first(ix, c);
                n_eof += i32::from(self.nodes[c].b_eof);
            }
            self.nodes[node].i_rowid = self.nodes[ch[0]].i_rowid;
            match e {
                FTS5_AND => {
                    if n_eof > 0 {
                        self.set_eof(node);
                    }
                }
                FTS5_OR => {
                    if ch.len() as i32 == n_eof {
                        self.set_eof(node);
                    }
                }
                _ => self.nodes[node].b_eof = self.nodes[ch[0]].b_eof,
            }
        }
        if rc == ErrorCode::OK {
            rc = self.node_test(ix, node);
        }
        rc
    }

    /// `sqlite3Fts5ExprFirst`
    pub(crate) fn first(
        &mut self,
        ix: &mut Ix<'_>,
        i_first: i64,
        i_last: i64,
        b_desc: bool,
    ) -> ErrorCode {
        self.b_desc = b_desc;
        let root = self.root;
        let mut rc = self.node_first(ix, root);
        if rc == ErrorCode::OK
            && !self.nodes[root].b_eof
            && self.rowid_cmp(self.nodes[root].i_rowid, i_first) < 0
        {
            rc = self.node_next(ix, root, true, i_first);
        }
        while self.nodes[root].b_nomatch && rc == ErrorCode::OK {
            rc = self.node_next(ix, root, false, 0);
        }
        if self.rowid_cmp(self.nodes[root].i_rowid, i_last) > 0 {
            self.nodes[root].b_eof = true;
        }
        rc
    }

    /// `sqlite3Fts5ExprNext`
    pub(crate) fn next(&mut self, ix: &mut Ix<'_>, i_last: i64) -> ErrorCode {
        let root = self.root;
        let mut rc;
        loop {
            rc = self.node_next(ix, root, false, 0);
            if !self.nodes[root].b_nomatch {
                break;
            }
        }
        if self.rowid_cmp(self.nodes[root].i_rowid, i_last) > 0 {
            self.nodes[root].b_eof = true;
        }
        rc
    }

    /// `sqlite3Fts5ExprEof`
    pub(crate) fn eof(&self) -> bool {
        self.nodes[self.root].b_eof
    }

    /// `sqlite3Fts5ExprRowid`
    pub(crate) fn rowid(&self) -> i64 {
        self.nodes[self.root].i_rowid
    }

    /// `sqlite3Fts5ExprPoslist`: the position list of phrase `i` for the
    /// current row (with C's `n`, which may count no bytes).
    pub(crate) fn poslist(&self, i: usize) -> (&[u8], usize) {
        let ph = &self.phrases[self.ap[i]];
        let node = &self.nodes[ph.node];
        if !node.b_eof && node.i_rowid == self.nodes[self.root].i_rowid {
            (ph.pl(), ph.n)
        } else {
            (&[], 0)
        }
    }

    /// `sqlite3Fts5ExprClearPoslists`: (`bOk`, `bMiss`) per phrase, with
    /// writers.
    pub(crate) fn clear_poslists(&mut self, b_live: bool) -> Vec<Populator> {
        let root_rowid = self.nodes[self.root].i_rowid;
        let mut ret = Vec::with_capacity(self.ap.len());
        for &p in &self.ap {
            let ph = &mut self.phrases[p];
            let node = &self.nodes[ph.node];
            let mut pp = Populator::default();
            if b_live && (ph.n == 0 || node.i_rowid != root_rowid || node.b_eof) {
                pp.b_miss = true;
            } else {
                ph.n = 0;
                ph.poslist.clear();
            }
            ret.push(pp);
        }
        ret
    }

    /// `sqlite3Fts5ExprPopulatePoslists`
    pub(crate) fn populate_poslists(
        &mut self,
        ix: &mut Ix<'_>,
        pops: &mut [Populator],
        i_col: i32,
        z: &[u8],
    ) -> ErrorCode {
        for (k, &p) in self.ap.iter().enumerate() {
            let node = self.phrases[p].node;
            let cs = self.nodes[node]
                .near
                .as_ref()
                .and_then(|n| n.colset.as_ref());
            pops[k].b_ok = !(cs.is_some_and(|c| !c.contains(&i_col)) || pops[k].b_miss);
        }
        let mut i_off = (i64::from(i_col) << 32) - 1;
        let rowid = self.nodes[self.root].i_rowid;
        let b_tokendata = ix.cfg.b_tokendata;
        let ap = self.ap.clone();
        let phrases = &mut self.phrases;
        let p_idx = &mut *ix.p;
        let db = &mut *ix.db;
        ix.cfg
            .tokenize_with(TOKENIZE_DOCUMENT, Some(z), &mut |cfg, tflags, tok, _, _| {
                // fts5ExprPopulatePoslistsCb
                let mut n_query = tok.len().min(MAX_TOKEN_SIZE);
                if b_tokendata {
                    n_query = tok[..n_query]
                        .iter()
                        .position(|&c| c == 0)
                        .unwrap_or(n_query);
                }
                if tflags & TOKEN_COLOCATED == 0 {
                    i_off += 1;
                }
                for (k, &p) in ap.iter().enumerate() {
                    if !pops[k].b_ok {
                        continue;
                    }
                    let ph = &mut phrases[p];
                    let Some(chain) = ph.terms.first_mut() else {
                        continue;
                    };
                    for t in chain.iter_mut() {
                        let nq = t.n_query_term;
                        if (nq == n_query || (nq < n_query && t.b_prefix))
                            && t.term[..nq] == tok[..nq]
                        {
                            ph.poslist.truncate(ph.n);
                            pops[k].writer.append(&mut ph.poslist, i_off);
                            ph.n = ph.poslist.len();
                            if b_tokendata || t.b_prefix {
                                let ic = (i_off >> 32) as i32;
                                let it_off = (i_off & 0x7FFF_FFFF) as i32;
                                if let Some(it) = t.iter.as_mut() {
                                    let rc = Ix { p: p_idx, cfg, db }
                                        .iter_write_tokendata(it, tok, rowid, ic, it_off);
                                    if rc != ErrorCode::OK {
                                        return rc;
                                    }
                                }
                            }
                            break;
                        }
                    }
                }
                ErrorCode::OK
            })
    }

    /// `fts5ExprClearPoslists`
    fn clear_poslists_r(&mut self, n: usize) {
        let e = self.nodes[n].e_type;
        if e == FTS5_TERM || e == FTS5_STRING {
            let p = self.nodes[n].near.as_ref().expect("near").phrases[0];
            self.phrases[p].n = 0;
        } else {
            for c in self.nodes[n].children.clone() {
                self.clear_poslists_r(c);
            }
        }
    }

    /// `fts5ExprCheckPoslists`
    fn check_poslists_r(&mut self, n: usize, rowid: i64) -> bool {
        self.nodes[n].i_rowid = rowid;
        self.nodes[n].b_eof = false;
        match self.nodes[n].e_type {
            0 | FTS5_TERM | FTS5_STRING => {
                let p = self.nodes[n].near.as_ref().map(|x| x.phrases[0]);
                p.is_some_and(|p| self.phrases[p].n > 0)
            }
            FTS5_AND => {
                for c in self.nodes[n].children.clone() {
                    if !self.check_poslists_r(c, rowid) {
                        self.clear_poslists_r(n);
                        return false;
                    }
                }
                true
            }
            FTS5_OR => {
                let mut ret = false;
                for c in self.nodes[n].children.clone() {
                    if self.check_poslists_r(c, rowid) {
                        ret = true;
                    }
                }
                ret
            }
            _ => {
                let (c0, c1) = (self.nodes[n].children[0], self.nodes[n].children[1]);
                if !self.check_poslists_r(c0, rowid) || self.check_poslists_r(c1, rowid) {
                    self.clear_poslists_r(n);
                    return false;
                }
                true
            }
        }
    }

    /// `sqlite3Fts5ExprCheckPoslists`
    pub(crate) fn check_poslists(&mut self, rowid: i64) {
        let r = self.root;
        self.check_poslists_r(r, rowid);
    }

    /// `sqlite3Fts5ExprPhraseCollist`: the column list of phrase `i`
    /// (detail=columns).
    pub(crate) fn phrase_collist(&self, i: usize) -> Vec<u8> {
        let ph = &self.phrases[self.ap[i]];
        let node = &self.nodes[ph.node];
        if !node.b_eof && node.i_rowid == self.nodes[self.root].i_rowid && ph.n > 0 {
            let chain = &ph.terms[0];
            if chain.len() > 1 {
                return Self::synonym_list(chain, node.i_rowid);
            }
            return chain[0]
                .iter
                .as_ref()
                .map(|i| i.base.poslist().to_vec())
                .unwrap_or_default();
        }
        Vec::new()
    }

    /// `sqlite3Fts5ExprQueryToken`
    pub(crate) fn query_token(&self, i_phrase: i32, i_token: i32) -> Result<&[u8], ErrorCode> {
        if i_phrase < 0 || i_phrase as usize >= self.ap.len() {
            return Err(ErrorCode::RANGE);
        }
        let ph = &self.phrases[self.ap[i_phrase as usize]];
        if i_token < 0 || i_token as usize >= ph.terms.len() {
            return Err(ErrorCode::RANGE);
        }
        Ok(&ph.terms[i_token as usize][0].term)
    }

    /// `sqlite3Fts5ExprInstToken`
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn inst_token(
        &mut self,
        ix: &mut Ix<'_>,
        rowid: i64,
        i_phrase: i32,
        i_col: i32,
        i_off: i32,
        i_token: i32,
    ) -> Result<Option<Vec<u8>>, ErrorCode> {
        if i_phrase < 0 || i_phrase as usize >= self.ap.len() {
            return Err(ErrorCode::RANGE);
        }
        let p = self.ap[i_phrase as usize];
        let ph = &mut self.phrases[p];
        if i_token < 0 || i_token as usize >= ph.terms.len() {
            return Err(ErrorCode::RANGE);
        }
        let t = &mut ph.terms[i_token as usize][0];
        if ix.cfg.b_tokendata || t.b_prefix {
            let q = t.term[..t.n_query_term].to_vec();
            let Some(it) = t.iter.as_mut() else {
                return Ok(None);
            };
            ix.iter_token(it, &q, rowid, i_col, i_off + i_token)
        } else {
            Ok(Some(t.term.clone()))
        }
    }

    /// `sqlite3Fts5ExprClearTokens`
    pub(crate) fn clear_tokens(&mut self, e_detail: i32) {
        for &p in &self.ap {
            if let Some(chain) = self.phrases[p].terms.first_mut() {
                for t in chain.iter_mut() {
                    if let Some(it) = t.iter.as_mut() {
                        super::index::iter_clear_tokendata(it, e_detail);
                    }
                }
            }
        }
    }

    /// Close the index iterators (part of `sqlite3Fts5ExprFree`).
    pub(crate) fn close(self, ix: &mut Ix<'_>) {
        for ph in self.phrases {
            for chain in ph.terms {
                for t in chain {
                    if let Some(it) = t.iter {
                        ix.iter_close(it);
                    }
                }
            }
        }
    }
}

/// `Fts5PoslistPopulator`
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct Populator {
    writer: PoslistWriter,
    b_ok: bool,
    b_miss: bool,
}
