//! `fts3_expr.c`: the parser of FTS3 MATCH expressions, in the standard
//! syntax (`a b -c`, `"a b"`, `a OR b`, `a NEAR/3 b`) or, with the
//! parentheses switch on, the enhanced one (`AND`, `NOT`, brackets).
//!
//! The tree is an arena: nodes refer to each other by index (C's
//! `pParent`, `pLeft` and `pRight` pointers), which the rebalancing of
//! `fts3ExprBalance` rewires as C does.

use std::sync::atomic::{AtomicBool, Ordering};

use crate::error::ErrorCode;

use super::eval::PhraseState;
use super::tokenizer::{Tokenizer, TokenizerModule, open_tokenizer};

/// `FTSQUERY_NEAR`
pub const NEAR: i32 = 1;
/// `FTSQUERY_NOT`
pub const NOT: i32 = 2;
/// `FTSQUERY_AND`
pub const AND: i32 = 3;
/// `FTSQUERY_OR`
pub const OR: i32 = 4;
/// `FTSQUERY_PHRASE`
pub const PHRASE: i32 = 5;

/// `SQLITE_FTS3_DEFAULT_NEAR_PARAM`
const DEFAULT_NEAR_PARAM: i32 = 10;
/// `SQLITE_FTS3_MAX_EXPR_DEPTH`
pub const MAX_EXPR_DEPTH: i32 = 12;
/// `SQLITE_MAX_EXPR_DEPTH`
const MAX_NEST: i32 = 1000;

/// `sqlite3_fts3_enable_parentheses`: the enhanced query syntax.  C fixes
/// it when it is compiled (`SQLITE_ENABLE_FTS3_PARENTHESIS`), or, in a
/// test build, makes it a variable; it is off unless set.
static ENABLE_PARENTHESES: AtomicBool = AtomicBool::new(false);

/// Turn the enhanced query syntax on or off, process-wide (see
/// `ENABLE_PARENTHESES`).
pub fn set_enable_parentheses(on: bool) {
    ENABLE_PARENTHESES.store(on, Ordering::Relaxed);
}

/// Whether the enhanced query syntax is on.
pub fn enable_parentheses() -> bool {
    ENABLE_PARENTHESES.load(Ordering::Relaxed)
}

/// `Fts3PhraseToken`
#[derive(Default)]
pub struct PhraseToken {
    /// `z`, `n`
    pub z: Vec<u8>,
    /// `isPrefix`
    pub is_prefix: bool,
    /// `bFirst`
    pub b_first: bool,
    /// `pDeferred`: index in the cursor's deferred tokens.
    pub deferred: Option<usize>,
    /// `pSegcsr`
    pub segcsr: Option<Box<super::write::MultiSegReader>>,
}

/// `Fts3Phrase`
#[derive(Default)]
pub struct Phrase {
    /// The evaluation state (`doclist`, `bIncr`, `iDoclistToken`,
    /// `pOrPoslist`, `iOrDocid`).
    pub st: PhraseState,
    /// `iColumn`
    pub i_column: i32,
    /// `aToken` (`nToken` is its length).
    pub tokens: Vec<PhraseToken>,
}

/// `Fts3Expr`: a node.
#[derive(Default)]
pub struct Node {
    /// `eType`
    pub e_type: i32,
    /// `nNear`
    pub n_near: i32,
    /// `pParent`
    pub parent: Option<usize>,
    /// `pLeft`
    pub left: Option<usize>,
    /// `pRight`
    pub right: Option<usize>,
    /// `pPhrase`
    pub phrase: Option<Box<Phrase>>,
    /// `iDocid`
    pub i_docid: i64,
    /// `bEof`
    pub b_eof: bool,
    /// `bStart`
    pub b_start: bool,
    /// `bDeferred`
    pub b_deferred: bool,
    /// `iPhrase`
    pub i_phrase: i32,
    /// `aMI`
    pub a_mi: Vec<u32>,
}

/// A parsed expression: its nodes, and the root.
#[derive(Default)]
pub struct Expr {
    /// The nodes (some may be unused after rebalancing).
    pub nodes: Vec<Node>,
    /// The root.
    pub root: Option<usize>,
}

impl Expr {
    fn add(&mut self, n: Node) -> usize {
        self.nodes.push(n);
        self.nodes.len() - 1
    }

    fn op(&mut self, e_type: i32, n_near: i32) -> usize {
        self.add(Node {
            e_type,
            n_near,
            ..Node::default()
        })
    }

    fn phrase(&mut self, ph: Phrase) -> usize {
        self.add(Node {
            e_type: PHRASE,
            phrase: Some(Box::new(ph)),
            ..Node::default()
        })
    }

    /// The node `i`.
    pub fn n(&self, i: usize) -> &Node {
        &self.nodes[i]
    }

    /// The node `i`, to change.
    pub fn nm(&mut self, i: usize) -> &mut Node {
        &mut self.nodes[i]
    }
}

/// `ParseContext`
struct ParseContext<'a> {
    module: &'a dyn TokenizerModule,
    tokenizer: &'a dyn Tokenizer,
    i_langid: i32,
    cols: &'a [Vec<u8>],
    b_fts4: bool,
    i_default_col: i32,
    is_not: bool,
    n_nest: i32,
    paren: bool,
}

/// `fts3isspace`
fn is_space(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
}

fn at(z: &[u8], i: usize) -> u8 {
    z.get(i).copied().unwrap_or(0)
}

/// `sqlite3Fts3ReadInt`: the digits at the start of `z` as a number (in
/// `*out`), and how many there are; -1 past 2^31-1 (`*out` unchanged).
pub fn read_int(z: &[u8], out: &mut i32) -> i32 {
    let mut v: u64 = 0;
    let mut i = 0;
    while at(z, i).is_ascii_digit() {
        v = v * 10 + u64::from(at(z, i) - b'0');
        if v > 0x7FFF_FFFF {
            return -1;
        }
        i += 1;
    }
    *out = v as i32;
    i as i32
}

impl ParseContext<'_> {
    /// `findBarredChar`
    fn find_barred(&self, z: &[u8], n: usize) -> Option<usize> {
        (0..n).find(|&i| z[i] == b'"' || (self.paren && (z[i] == b'(' || z[i] == b')')))
    }

    /// `getNextToken`: a phrase of the next token of `z` (`None` if there
    /// is none), and the bytes used.
    fn next_token(
        &mut self,
        expr: &mut Expr,
        i_col: i32,
        z: &[u8],
        n: usize,
    ) -> Result<(Option<usize>, usize), ErrorCode> {
        let mut consumed = n;
        let mut ret = None;
        let mut c = open_tokenizer(self.module, self.tokenizer, self.i_langid, &z[..n])?;
        match c.next()? {
            Some(t) => {
                let (start, end) = (t.start as usize, t.end as usize);
                if let Some(barred) = self.find_barred(z, end) {
                    drop(c);
                    return self.next_token(expr, i_col, z, barred);
                }
                let mut tok = PhraseToken {
                    z: t.text.to_vec(),
                    ..PhraseToken::default()
                };
                let mut end = end;
                if end < n && z[end] == b'*' {
                    tok.is_prefix = true;
                    end += 1;
                }
                let mut start = start;
                loop {
                    if !self.paren && start > 0 && z[start - 1] == b'-' {
                        self.is_not = true;
                        start -= 1;
                    } else if self.b_fts4 && start > 0 && z[start - 1] == b'^' {
                        tok.b_first = true;
                        start -= 1;
                    } else {
                        break;
                    }
                }
                ret = Some(expr.phrase(Phrase {
                    i_column: i_col,
                    tokens: vec![tok],
                    ..Phrase::default()
                }));
                consumed = end;
            }
            None => {
                if n > 0 {
                    if let Some(barred) = self.find_barred(z, n) {
                        consumed = barred;
                    }
                }
            }
        }
        Ok((ret, consumed))
    }

    /// `getNextString`: the phrase of the tokens of `input` (a quoted
    /// string).
    fn next_string(&mut self, expr: &mut Expr, input: &[u8]) -> Result<usize, ErrorCode> {
        let mut tokens = Vec::new();
        let mut c = open_tokenizer(self.module, self.tokenizer, self.i_langid, input)?;
        while let Some(t) = c.next()? {
            let (b, e) = (t.start as usize, t.end as usize);
            tokens.push(PhraseToken {
                z: t.text.to_vec(),
                is_prefix: e < input.len() && input[e] == b'*',
                b_first: b > 0 && input[b - 1] == b'^',
                ..PhraseToken::default()
            });
        }
        Ok(expr.phrase(Phrase {
            i_column: self.i_default_col,
            tokens,
            ..Phrase::default()
        }))
    }

    /// `getNextNode`: the next node of `z` and the bytes used, or the end
    /// (`SQLITE_DONE`) and the bytes used (a `)`).
    fn next_node(&mut self, expr: &mut Expr, z: &[u8]) -> Result<NextNode, ErrorCode> {
        const KEYWORDS: [(&[u8], bool, i32); 4] = [
            (b"OR", false, OR),
            (b"AND", true, AND),
            (b"NOT", true, NOT),
            (b"NEAR", false, NEAR),
        ];
        self.is_not = false;
        let mut skip = 0;
        while skip < z.len() && is_space(z[skip]) {
            skip += 1;
        }
        let input = &z[skip..];
        if input.is_empty() {
            return Ok(NextNode::Done(0));
        }
        for &(kw, paren_only, e_type) in &KEYWORDS {
            if paren_only && !self.paren {
                continue;
            }
            if input.len() >= kw.len() && &input[..kw.len()] == kw {
                let mut n_near = DEFAULT_NEAR_PARAM;
                let mut n_key = kw.len();
                if e_type == NEAR && at(input, 4) == b'/' && at(input, 5).is_ascii_digit() {
                    let k = read_int(&input[n_key + 1..], &mut n_near);
                    n_key = (n_key as i32 + 1 + k) as usize;
                    if n_near >= 1_000_000_000 {
                        n_near = 1_000_000_000;
                    }
                }
                let c_next = at(input, n_key);
                if is_space(c_next) || matches!(c_next, b'"' | b'(' | b')' | 0) {
                    let p = expr.op(e_type, n_near);
                    return Ok(NextNode::Node(Some(p), skip + n_key));
                }
            }
        }
        if input[0] == b'"' {
            let mut ii = 1;
            while ii < input.len() && input[ii] != b'"' {
                ii += 1;
            }
            let consumed = skip + ii + 1;
            if ii == input.len() {
                return Err(ErrorCode::ERROR);
            }
            let p = self.next_string(expr, &input[1..ii])?;
            return Ok(NextNode::Node(Some(p), consumed));
        }
        if self.paren {
            if input[0] == b'(' {
                self.n_nest += 1;
                if self.n_nest > MAX_NEST {
                    return Err(ErrorCode::ERROR);
                }
                let (p, n) = self.parse(expr, &input[1..])?;
                return Ok(NextNode::Node(p, skip + 1 + n));
            } else if input[0] == b')' {
                self.n_nest -= 1;
                return Ok(NextNode::Done(skip + 1));
            }
        }
        let mut i_col = self.i_default_col;
        let mut col_len = 0;
        for (ii, s) in self.cols.iter().enumerate() {
            let ns = s.len();
            if input.len() > ns && input[ns] == b':' && input[..ns].eq_ignore_ascii_case(s) {
                i_col = ii as i32;
                col_len = skip + ns + 1;
                break;
            }
        }
        let (p, n) = self.next_token(expr, i_col, &z[col_len..], z.len() - col_len)?;
        Ok(NextNode::Node(p, n + col_len))
    }

    /// `opPrecedence`
    fn precedence(&self, expr: &Expr, p: usize) -> i32 {
        let t = expr.n(p).e_type;
        if self.paren {
            t
        } else if t == NEAR {
            1
        } else if t == OR {
            2
        } else {
            3
        }
    }

    /// `insertBinaryOperator`
    fn insert_binary(&self, expr: &mut Expr, head: &mut Option<usize>, prev: usize, new: usize) {
        let mut split = prev;
        while let Some(par) = expr.n(split).parent {
            if self.precedence(expr, par) <= self.precedence(expr, new) {
                split = par;
            } else {
                break;
            }
        }
        if let Some(par) = expr.n(split).parent {
            expr.nm(par).right = Some(new);
            expr.nm(new).parent = Some(par);
        } else {
            *head = Some(new);
        }
        expr.nm(new).left = Some(split);
        expr.nm(split).parent = Some(new);
    }

    /// `fts3ExprParse`: the expression in `z`, and the bytes used (a `)`
    /// ends it).
    fn parse(&mut self, expr: &mut Expr, z: &[u8]) -> Result<(Option<usize>, usize), ErrorCode> {
        let mut ret: Option<usize> = None;
        let mut prev: Option<usize> = None;
        let mut not_branch: Option<usize> = None;
        let mut off = 0usize;
        let mut is_require_phrase = true;
        let rc;
        loop {
            match self.next_node(expr, &z[off..]) {
                Ok(NextNode::Node(p, n)) => {
                    if let Some(p) = p {
                        if !self.paren && expr.n(p).e_type == PHRASE && self.is_not {
                            // An implicit NOT.
                            let not = expr.op(NOT, 0);
                            expr.nm(not).right = Some(p);
                            expr.nm(p).parent = Some(not);
                            if let Some(nb) = not_branch {
                                expr.nm(not).left = Some(nb);
                                expr.nm(nb).parent = Some(not);
                            }
                            not_branch = Some(not);
                            // (p = pPrev: the previous node stays.)
                        } else {
                            let e_type = expr.n(p).e_type;
                            let is_phrase = e_type == PHRASE || expr.n(p).left.is_some();
                            if !is_phrase && is_require_phrase {
                                rc = ErrorCode::ERROR;
                                break;
                            }
                            if is_phrase && !is_require_phrase {
                                // An implicit AND.
                                let and = expr.op(AND, 0);
                                self.insert_binary(expr, &mut ret, prev.expect("prev"), and);
                                prev = Some(and);
                            }
                            if let Some(pv) = prev {
                                let pt = expr.n(pv).e_type;
                                if (e_type == NEAR && !is_phrase && pt != PHRASE)
                                    || (e_type != PHRASE && is_phrase && pt == NEAR)
                                {
                                    rc = ErrorCode::ERROR;
                                    break;
                                }
                            }
                            if is_phrase {
                                if ret.is_some() {
                                    let pv = prev.expect("prev");
                                    expr.nm(pv).right = Some(p);
                                    expr.nm(p).parent = Some(pv);
                                } else {
                                    ret = Some(p);
                                }
                            } else {
                                self.insert_binary(expr, &mut ret, prev.expect("prev"), p);
                            }
                            is_require_phrase = !is_phrase;
                            prev = Some(p);
                        }
                    }
                    off += n;
                }
                Ok(NextNode::Done(n)) => {
                    off += n;
                    rc = ErrorCode::DONE;
                    break;
                }
                Err(e) => {
                    rc = e;
                    break;
                }
            }
        }
        let mut rc = rc;
        if rc == ErrorCode::DONE && ret.is_some() && is_require_phrase {
            rc = ErrorCode::ERROR;
        }
        if rc == ErrorCode::DONE {
            rc = ErrorCode::OK;
            if !self.paren {
                if let Some(nb) = not_branch {
                    match ret {
                        None => rc = ErrorCode::ERROR,
                        Some(r) => {
                            let mut it = nb;
                            while let Some(l) = expr.n(it).left {
                                it = l;
                            }
                            expr.nm(it).left = Some(r);
                            expr.nm(r).parent = Some(it);
                            ret = Some(nb);
                        }
                    }
                }
            }
        }
        if rc != ErrorCode::OK {
            return Err(rc);
        }
        Ok((ret, off))
    }
}

/// What `getNextNode` found.
enum NextNode {
    /// A node (or nothing, for text without tokens) and the bytes used.
    Node(Option<usize>, usize),
    /// The end (`SQLITE_DONE`): of the input, or of a level of brackets
    /// (a `)`, whose bytes count).
    Done(usize),
}

/// `fts3ExprCheckDepth`
fn check_depth(expr: &Expr, p: Option<usize>, max: i32) -> ErrorCode {
    let Some(p) = p else {
        return ErrorCode::OK;
    };
    if max < 0 {
        return ErrorCode::TOOBIG;
    }
    let rc = check_depth(expr, expr.n(p).left, max - 1);
    if rc != ErrorCode::OK {
        return rc;
    }
    check_depth(expr, expr.n(p).right, max - 1)
}

/// `fts3ExprBalance`: rebuild the runs of AND and of OR as balanced trees.
fn balance(expr: &mut Expr, pp: &mut Option<usize>, max: i32) -> ErrorCode {
    let mut rc = ErrorCode::OK;
    let Some(mut root) = *pp else {
        return rc;
    };
    let e_type = expr.n(root).e_type;
    if max == 0 {
        rc = ErrorCode::ERROR;
    }
    let mut root_opt = Some(root);
    if rc == ErrorCode::OK {
        if e_type == AND || e_type == OR {
            let mut leaf: Vec<Option<usize>> = vec![None; max.max(0) as usize];
            let mut free: Option<usize> = None;
            let mut p = root;
            while expr.n(p).e_type == e_type {
                p = expr.n(p).left.expect("left");
            }
            loop {
                let parent = expr.n(p).parent;
                expr.nm(p).parent = None;
                if let Some(par) = parent {
                    expr.nm(par).left = None;
                } else {
                    root_opt = None;
                }
                let mut sub = Some(p);
                rc = balance(expr, &mut sub, max - 1);
                if rc != ErrorCode::OK {
                    break;
                }
                let mut cur = sub;
                let mut lvl = 0;
                while let Some(c) = cur {
                    if lvl >= max as usize {
                        break;
                    }
                    match leaf[lvl] {
                        None => {
                            leaf[lvl] = Some(c);
                            cur = None;
                        }
                        Some(l) => {
                            let f = free.expect("a free node");
                            expr.nm(f).left = Some(l);
                            expr.nm(f).right = Some(c);
                            expr.nm(l).parent = Some(f);
                            expr.nm(c).parent = Some(f);
                            free = expr.n(f).parent;
                            expr.nm(f).parent = None;
                            cur = Some(f);
                            leaf[lvl] = None;
                        }
                    }
                    lvl += 1;
                }
                if cur.is_some() {
                    rc = ErrorCode::TOOBIG;
                    break;
                }
                let Some(par) = parent else {
                    break;
                };
                let mut q = expr.n(par).right.expect("right");
                while expr.n(q).e_type == e_type {
                    q = expr.n(q).left.expect("left");
                }
                p = q;
                let pr = expr.n(par).right.expect("right");
                let gp = expr.n(par).parent;
                expr.nm(pr).parent = gp;
                if let Some(g) = gp {
                    expr.nm(g).left = Some(pr);
                } else {
                    root_opt = Some(pr);
                }
                expr.nm(par).parent = free;
                free = Some(par);
            }
            if rc == ErrorCode::OK {
                let mut cur: Option<usize> = None;
                for l in leaf.iter().flatten() {
                    match cur {
                        None => {
                            cur = Some(*l);
                            expr.nm(*l).parent = None;
                        }
                        Some(c) => {
                            let f = free.expect("a free node");
                            expr.nm(f).right = Some(c);
                            expr.nm(f).left = Some(*l);
                            expr.nm(*l).parent = Some(f);
                            expr.nm(c).parent = Some(f);
                            free = expr.n(f).parent;
                            expr.nm(f).parent = None;
                            cur = Some(f);
                        }
                    }
                }
                root_opt = cur;
            }
        } else if e_type == NOT {
            let left = expr.n(root).left;
            let right = expr.n(root).right;
            expr.nm(root).left = None;
            expr.nm(root).right = None;
            if let Some(l) = left {
                expr.nm(l).parent = None;
            }
            if let Some(r) = right {
                expr.nm(r).parent = None;
            }
            let (mut l, mut r) = (left, right);
            rc = balance(expr, &mut l, max - 1);
            if rc == ErrorCode::OK {
                rc = balance(expr, &mut r, max - 1);
            }
            if rc == ErrorCode::OK {
                let (l, r) = (l.expect("left"), r.expect("right"));
                root = root_opt.expect("root");
                expr.nm(root).left = Some(l);
                expr.nm(l).parent = Some(root);
                expr.nm(root).right = Some(r);
                expr.nm(r).parent = Some(root);
            }
        }
    }
    *pp = if rc == ErrorCode::OK { root_opt } else { None };
    rc
}

/// What a parse failed with.
pub enum ParseError {
    /// `SQLITE_NOMEM` and the like: no message.
    Code(ErrorCode),
    /// `SQLITE_ERROR` with its message.
    Msg(Vec<u8>),
}

/// The inputs of a parse (`sqlite3Fts3ExprParse`'s arguments).
pub struct ParseArgs<'a> {
    /// The tokenizer's module and the tokenizer.
    pub module: &'a dyn TokenizerModule,
    /// `pTokenizer`
    pub tokenizer: &'a dyn Tokenizer,
    /// `iLangid`
    pub i_langid: i32,
    /// `azCol` (`nCol` is its length).
    pub cols: &'a [Vec<u8>],
    /// `bFts4`
    pub b_fts4: bool,
    /// `iDefaultCol`
    pub i_default_col: i32,
}

/// `fts3ExprParseUnbalanced`
pub fn parse_unbalanced(a: &ParseArgs<'_>, z: &[u8]) -> Result<Expr, ErrorCode> {
    let mut p = ParseContext {
        module: a.module,
        tokenizer: a.tokenizer,
        i_langid: a.i_langid,
        cols: a.cols,
        b_fts4: a.b_fts4,
        i_default_col: a.i_default_col,
        is_not: false,
        n_nest: 0,
        paren: enable_parentheses(),
    };
    let mut expr = Expr::default();
    let (root, _) = p.parse(&mut expr, z)?;
    if p.n_nest != 0 {
        return Err(ErrorCode::ERROR);
    }
    expr.root = root;
    Ok(expr)
}

/// `sqlite3Fts3ExprParse`: the expression, rebalanced and checked for
/// depth.
pub fn parse(a: &ParseArgs<'_>, z: &[u8]) -> Result<Expr, ParseError> {
    let r = parse_unbalanced(a, z).and_then(|mut e| {
        if e.root.is_some() {
            let mut root = e.root;
            let rc = balance(&mut e, &mut root, MAX_EXPR_DEPTH);
            if rc != ErrorCode::OK {
                return Err(rc);
            }
            e.root = root;
            let rc = check_depth(&e, e.root, MAX_EXPR_DEPTH);
            if rc != ErrorCode::OK {
                return Err(rc);
            }
        }
        Ok(e)
    });
    r.map_err(|rc| {
        if rc == ErrorCode::TOOBIG {
            ParseError::Msg(
                format!("FTS expression tree is too large (maximum depth {MAX_EXPR_DEPTH})")
                    .into_bytes(),
            )
        } else if rc == ErrorCode::ERROR {
            let mut m = b"malformed MATCH expression: [".to_vec();
            m.extend_from_slice(z);
            m.push(b']');
            ParseError::Msg(m)
        } else {
            ParseError::Code(rc)
        }
    })
}

/// `exprToString` (test builds): the tree as text.
pub fn to_string(expr: &Expr, p: Option<usize>, buf: Vec<u8>) -> Vec<u8> {
    let Some(p) = p else {
        // (C starts the text again here.)
        return Vec::new();
    };
    let node = expr.n(p);
    let mut buf = buf;
    match node.e_type {
        PHRASE => {
            let ph = node.phrase.as_ref().expect("a phrase");
            buf.extend_from_slice(format!("PHRASE {} 0", ph.i_column).as_bytes());
            for t in &ph.tokens {
                buf.push(b' ');
                // (%.*s stops at a NUL.)
                let n = t.z.iter().position(|&c| c == 0).unwrap_or(t.z.len());
                buf.extend_from_slice(&t.z[..n]);
                if t.is_prefix {
                    buf.push(b'+');
                }
            }
            return buf;
        }
        NEAR => buf.extend_from_slice(format!("NEAR/{} ", node.n_near).as_bytes()),
        NOT => buf.extend_from_slice(b"NOT "),
        AND => buf.extend_from_slice(b"AND "),
        OR => buf.extend_from_slice(b"OR "),
        _ => {}
    }
    buf.push(b'{');
    let mut buf = to_string(expr, node.left, buf);
    buf.extend_from_slice(b"} {");
    let mut buf = to_string(expr, node.right, buf);
    buf.push(b'}');
    buf
}

/// `fts3ExprCheckDepth` for the test functions.
pub fn too_deep(expr: &Expr) -> bool {
    check_depth(expr, expr.root, MAX_EXPR_DEPTH) != ErrorCode::OK
}
