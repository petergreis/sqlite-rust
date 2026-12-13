//! The FTS5 test commands (`ext/fts5/fts5_tcl.c`), the twin of
//! `tools/tcltest/fts5.c` (whose comment describes the requests and calls
//! back), with the test modules `matchinfo()` (`fts5_test_mi.c`) and
//! `fts5tokenize` (`fts5_test_tok.c`).
//!
//! A script called back can reach only the API of the innermost running
//! call (C's handles all stay usable while they run).

use std::any::Any;
use std::cell::Cell;
use std::sync::{Arc, Mutex};

use sqlite3::connection::Connection;
use sqlite3::error::ErrorCode;
use sqlite3::ext::fts5::{
    AuxFunction, AuxResult, Fts5Context, Fts5Global, TokenFn, Tokenizer, TokenizerModule,
    TOKENIZE_AUX, TOKENIZE_DOCUMENT, TOKENIZE_PREFIX, TOKENIZE_QUERY, TOKEN_COLOCATED,
};
use sqlite3::printf::{mprintf, Arg};
use sqlite3::utf::Encoding;
use sqlite3::vdbe::func::{FuncContext, FuncImpl};
use sqlite3::vdbe::mem::Mem;
use sqlite3::vtab::{
    constraint_op as op, CreateKind, IndexInfo, Module, VTab, VTabCursor, VtabError, VtabResult,
};

use crate::{int, mem, num, recv, s, send, value, with_db, Frame, Lent};

thread_local! {
    /// The numbers of the next "f5t_N" and "f5t_2_N" handles.
    static NEXT_CMD: Cell<i64> = const { Cell::new(0) };
    static NEXT_CMD2: Cell<i64> = const { Cell::new(0) };
}

/// Start afresh (a new server process in C).
pub(crate) fn reset() {
    NEXT_CMD.with(|c| c.set(0));
    NEXT_CMD2.with(|c| c.set(0));
}

/// The FTS5 of connection `db` (`f5tDbAndApi`): `Err` with the reply,
/// "err error: MSG", when `SELECT fts5(?1)` fails or does not give it.
fn api(db: &mut Connection) -> Result<Arc<Fts5Global>, Frame> {
    match sqlite3::ext::fts5::api_from_db(db, false) {
        Ok(Some(g)) => Ok(g),
        _ => Err(vec![s("err"), [b"error: ".to_vec(), db.errmsg()].concat()]),
    }
}

/// Send a call back and serve requests until its reply, answering those
/// `hook` takes (it returns their replies).
fn call_back_hooked(f: Frame, hook: &mut dyn FnMut(&Frame) -> Option<Frame>) -> Option<Frame> {
    send(f);
    let mut lent: Lent<'_> = None;
    while let Some(f) = recv() {
        if f.is_empty() {
            continue;
        }
        if let Some(r) = hook(&f) {
            send(r);
            continue;
        }
        if let Err(r) = crate::handle(f, &mut lent) {
            return Some(r);
        }
    }
    None
}

fn is_ret(r: &Option<Frame>) -> bool {
    r.as_ref()
        .is_some_and(|r| r.first().map(Vec::as_slice) == Some(b"ret"))
}

/// `f5tResultToErrorCode` of a reply.
fn result_code(r: &Option<Frame>) -> ErrorCode {
    let Some(r) = r.as_ref().filter(|_| is_ret(r)) else {
        return ErrorCode::ERROR;
    };
    let z = r.get(1).map_or(&[][..], |v| &v[1.min(v.len())..]);
    if z.eq_ignore_ascii_case(b"SQLITE_DONE") {
        ErrorCode::DONE
    } else if z.eq_ignore_ascii_case(b"SQLITE_ERROR") {
        ErrorCode::ERROR
    } else if z.is_empty() || z.eq_ignore_ascii_case(b"SQLITE_OK") {
        ErrorCode::OK
    } else {
        ErrorCode::ERROR
    }
}

fn arg(f: &Frame, i: usize) -> &[u8] {
    f.get(i).map_or(&[][..], Vec::as_slice)
}

/// What a script keeps with `xSetAuxdata` or `xSetAuxdataInt`.
enum AuxData {
    Obj(Vec<u8>),
    Int(i32),
}

fn err_rc(rc: ErrorCode) -> Frame {
    vec![s("err"), int(i64::from(rc.0))]
}

/// "f5tapi HANDLE SUB ARG..." for the call whose handle is `name`.
fn api_request(ctx: &mut Fts5Context<'_>, name: &[u8], f: &Frame) -> Option<Frame> {
    if f.first().map(Vec::as_slice) != Some(b"f5tapi") || arg(f, 1) != name {
        return None;
    }
    let i2 = num(f, 3) as i32;
    let i3 = num(f, 4) as i32;
    let mut o = vec![s("ok")];
    let r: Result<(), ErrorCode> = (|| {
        match arg(f, 2) {
            b"xColumnCount" => o.push(int(i64::from(ctx.column_count()))),
            b"xRowCount" => o.push(int(ctx.row_count()?)),
            b"xColumnTotalSize" => o.push(int(ctx.column_total_size(i2)?)),
            b"xTokenize" => {
                let text = arg(f, 3).to_vec();
                let mut cb = |_tflags: i32, tok: &[u8], a: i32, b: i32| {
                    let r = call_back_hooked(
                        vec![s("f5tcb"), tok.to_vec(), int(a.into()), int(b.into())],
                        &mut |_| None,
                    );
                    result_code(&r)
                };
                let rc = ctx.tokenize(&text, None, &mut cb);
                o = vec![s("rc"), int(i64::from(rc.0))];
            }
            b"xPhraseCount" => o.push(int(i64::from(ctx.phrase_count()))),
            b"xPhraseSize" => o.push(int(i64::from(ctx.phrase_size(i2)))),
            b"xInstCount" => o.push(int(i64::from(ctx.inst_count()?))),
            b"xInst" => {
                let (p, c, off) = ctx.inst(i2)?;
                o.extend([int(p.into()), int(c.into()), int(off.into())]);
            }
            b"xRowid" => o.push(int(ctx.rowid())),
            b"xColumnText" => o.push(ctx.column_text(i2)?.unwrap_or_default()),
            b"xColumnSize" => o.push(int(i64::from(ctx.column_size(i2)?))),
            b"xQueryPhrase" => {
                let mut cb = |c2: &mut Fts5Context<'_>| {
                    let n = NEXT_CMD2.with(|c| {
                        let v = c.get();
                        c.set(v + 1);
                        v
                    });
                    let name2 = format!("f5t_2_{n}").into_bytes();
                    let r = call_back_hooked(vec![s("f5tqp"), name2.clone()], &mut |q| {
                        api_request(c2, &name2, q)
                    });
                    result_code(&r)
                };
                let rc = ctx.query_phrase(i2, &mut cb);
                o = vec![s("rc"), int(i64::from(rc.0))];
            }
            b"xSetAuxdata" => ctx.set_auxdata(Box::new(AuxData::Obj(arg(f, 3).to_vec()))),
            b"xGetAuxdata" => {
                let v = if i2 != 0 {
                    ctx.take_auxdata()
                        .and_then(|b| match b.downcast::<AuxData>() {
                            Ok(b) => match *b {
                                AuxData::Obj(v) => Some(v),
                                AuxData::Int(_) => None,
                            },
                            Err(_) => None,
                        })
                } else {
                    ctx.auxdata()
                        .and_then(|b| match b.downcast_ref::<AuxData>() {
                            Some(AuxData::Obj(v)) => Some(v.clone()),
                            _ => None,
                        })
                };
                if let Some(v) = v {
                    o.push(v);
                }
            }
            b"xSetAuxdataInt" => ctx.set_auxdata(Box::new(AuxData::Int(i2))),
            b"xGetAuxdataInt" => {
                let v = if i2 != 0 {
                    ctx.take_auxdata()
                        .map_or(0, |b| match b.downcast_ref::<AuxData>() {
                            Some(AuxData::Int(v)) => *v,
                            _ => 0,
                        })
                } else {
                    ctx.auxdata()
                        .map_or(0, |b| match b.downcast_ref::<AuxData>() {
                            Some(AuxData::Int(v)) => *v,
                            _ => 0,
                        })
                };
                o.push(int(v.into()));
            }
            b"phraselist" => {
                let (mut it, mut c, mut off) = ctx.phrase_first(i2)?;
                while c >= 0 {
                    o.extend([int(c.into()), int(off.into())]);
                    ctx.phrase_next(&mut it, &mut c, &mut off);
                }
            }
            b"phrasecols" => {
                let (mut it, mut c) = ctx.phrase_first_column(i2)?;
                while c >= 0 {
                    o.push(int(c.into()));
                    ctx.phrase_next_column(&mut it, &mut c);
                }
            }
            b"xQueryToken" => o.push(ctx.query_token(i2, i3)?),
            b"xInstToken" => o.push(ctx.inst_token(i2, i3)?.unwrap_or_default()),
            b"xColumnLocale" => {
                if let Some(z) = ctx.column_locale(i2)? {
                    o.push(z);
                }
            }
            _ => {
                o = vec![s("err"), s("harness: unknown sub-command")];
            }
        }
        Ok(())
    })();
    Some(match r {
        Ok(()) => o,
        Err(rc) => err_rc(rc),
    })
}

/// A TCL auxiliary function (`xF5tFunction`).
struct TclAux {
    id: i64,
}

impl AuxFunction for TclAux {
    fn call(&self, api: &mut Fts5Context<'_>, args: &mut [Mem]) -> AuxResult {
        let n = NEXT_CMD.with(|c| {
            let v = c.get();
            c.set(v + 1);
            v
        });
        let name = format!("f5t_{n}").into_bytes();
        let mut f = vec![s("f5tcall"), int(self.id), name.clone()];
        for a in args.iter_mut() {
            f.push(value(a));
        }
        let r = call_back_hooked(f, &mut |q| api_request(api, &name, q));
        match r {
            Some(r) if is_ret(&Some(r.clone())) && r.len() > 1 => {
                let v = &r[1];
                Ok(match v.first() {
                    Some(b'i' | b'r' | b'b') => mem(v),
                    _ => Mem::from_text(&v[1.min(v.len())..], Encoding::Utf8),
                })
            }
            Some(r) => Err((ErrorCode::ERROR, Some(cstr(arg(&r, 1)).to_vec()))),
            None => Err((ErrorCode::ERROR, Some(b"harness: connection lost".to_vec()))),
        }
    }
}

fn cstr(z: &[u8]) -> &[u8] {
    &z[..z.iter().position(|&c| c == 0).unwrap_or(z.len())]
}

// ---------------------------------------------------------------------------
// TCL tokenizers
// ---------------------------------------------------------------------------

/// `F5tTokenizerModule`
struct TclTokModule {
    id: i64,
    v2: bool,
    parent: Option<Arc<dyn TokenizerModule>>,
}

/// `F5tTokenizerInstance`
struct TclTok {
    script: Vec<u8>,
    v2: bool,
    parent: Option<Box<dyn Tokenizer>>,
}

impl TokenizerModule for TclTokModule {
    /// `f5tTokenizerCreate`
    fn create(
        &self,
        global: &Fts5Global,
        args: &[Vec<u8>],
    ) -> Result<Box<dyn Tokenizer>, ErrorCode> {
        let parent = match &self.parent {
            Some(p) => Some(p.create(global, &[])?),
            None => None,
        };
        let mut f = vec![s("f5ttok"), s("create"), int(self.id)];
        f.extend(args.iter().map(|a| cstr(a).to_vec()));
        let r = call_back_hooked(f, &mut |_| None);
        if !is_ret(&r) {
            return Err(ErrorCode::ERROR);
        }
        let r = r.expect("a reply");
        let script = cstr(&arg(&r, 1)[1.min(arg(&r, 1).len())..]).to_vec();
        Ok(Box::new(TclTok {
            script,
            v2: self.v2,
            parent,
        }))
    }
}

/// `f5tTokenizerReallyTokenize`: run the script on `text`, its tokens
/// going to `x_token`.
fn really_tokenize(
    script: &[u8],
    flags: i32,
    text: &[u8],
    locale: &[u8],
    x_token: &mut TokenFn<'_>,
) -> ErrorCode {
    let z_flags: &str = match flags {
        TOKENIZE_DOCUMENT => "document",
        TOKENIZE_AUX => "aux",
        TOKENIZE_QUERY => "query",
        x if x == TOKENIZE_PREFIX | TOKENIZE_QUERY => "prefixquery",
        _ => "invalid",
    };
    let f = vec![
        s("f5ttok"),
        s("tok"),
        script.to_vec(),
        s(z_flags),
        text.to_vec(),
    ];
    let mut hook = |q: &Frame| -> Option<Frame> {
        match q.first().map(Vec::as_slice) {
            Some(b"f5ttoken") => {
                let tflags = if num(q, 1) != 0 { TOKEN_COLOCATED } else { 0 };
                let rc = x_token(tflags, arg(q, 2), num(q, 3) as i32, num(q, 4) as i32);
                Some(vec![s("ok"), int(i64::from(rc.0))])
            }
            Some(b"f5tlocale") => Some(vec![s("ok"), locale.to_vec()]),
            _ => None,
        }
    };
    let r = call_back_hooked(f, &mut hook);
    if is_ret(&r) {
        ErrorCode::OK
    } else {
        ErrorCode::ERROR
    }
}

impl Tokenizer for TclTok {
    /// `f5tTokenizerTokenize_v2` (a tokenizer made with the version 1 API
    /// sees no locale).
    fn tokenize(
        &mut self,
        flags: i32,
        text: &[u8],
        locale: Option<&[u8]>,
        x_token: &mut TokenFn<'_>,
    ) -> ErrorCode {
        let locale = if self.v2 { locale } else { None };
        let loc = locale.unwrap_or_default().to_vec();
        let script = self.script.clone();
        match self.parent.as_mut() {
            Some(p) => {
                let mut cb = |_tf: i32, tok: &[u8], _a: i32, _b: i32| {
                    really_tokenize(&script, flags, tok, &loc, x_token)
                };
                p.tokenize(flags, text, locale, &mut cb)
            }
            None => really_tokenize(&script, flags, text, &loc, x_token),
        }
    }
}

// ---------------------------------------------------------------------------
// origintext (f5tRegisterOriginText)
// ---------------------------------------------------------------------------

struct OriginModule;
struct Origin(Box<dyn Tokenizer>);

impl TokenizerModule for OriginModule {
    fn create(
        &self,
        global: &Fts5Global,
        args: &[Vec<u8>],
    ) -> Result<Box<dyn Tokenizer>, ErrorCode> {
        let Some(name) = args.first() else {
            return Err(ErrorCode::ERROR);
        };
        let m = global.find_tokenizer(Some(name)).ok_or(ErrorCode::ERROR)?;
        Ok(Box::new(Origin(m.create(global, &args[1..])?)))
    }
}

impl Tokenizer for Origin {
    /// `f5tOrigintextTokenize` (with the version 1 API: no locale).
    fn tokenize(
        &mut self,
        flags: i32,
        text: &[u8],
        _locale: Option<&[u8]>,
        x_token: &mut TokenFn<'_>,
    ) -> ErrorCode {
        let mut cb = |tflags: i32, tok: &[u8], a: i32, b: i32| {
            let (ua, ub) = (a.max(0) as usize, b.max(0) as usize);
            let orig = text.get(ua..ub.max(ua)).unwrap_or_default();
            if tok.len() as i32 == b - a && tok == orig {
                x_token(tflags, tok, a, b)
            } else {
                let mut buf = tok.to_vec();
                buf.push(0);
                buf.extend_from_slice(orig);
                x_token(tflags, &buf, a, b)
            }
        };
        self.0.tokenize(flags, text, None, &mut cb)
    }
}

// ---------------------------------------------------------------------------
// matchinfo() (fts5_test_mi.c)
// ---------------------------------------------------------------------------

/// `Fts5MatchinfoCtx`
struct MiCtx {
    n_col: i32,
    n_phrase: i32,
    z_arg: Vec<u8>,
    a_ret: Vec<u32>,
}

/// `fts5MatchinfoFlagsize`
fn flag_size(n_col: i32, n_phrase: i32, f: u8) -> i32 {
    match f {
        b'p' | b'c' | b'n' => 1,
        b'x' => 3 * n_col * n_phrase,
        b'y' => n_col * n_phrase,
        b'b' => ((n_col + 31) / 32) * n_phrase,
        b'a' | b'l' | b's' => n_col,
        _ => -1,
    }
}

type MiCb = fn(&mut Fts5Context<'_>, &mut MiCtx, u8, usize) -> Result<(), ErrorCode>;

/// `fts5MatchinfoIter`
fn mi_iter(api: &mut Fts5Context<'_>, p: &mut MiCtx, x: MiCb) -> Result<(), ErrorCode> {
    let mut n = 0usize;
    let z = p.z_arg.clone();
    for &f in &z {
        x(api, p, f, n)?;
        n += flag_size(p.n_col, p.n_phrase, f).max(0) as usize;
    }
    Ok(())
}

/// `fts5MatchinfoGlobalCb`
fn mi_global(api: &mut Fts5Context<'_>, p: &mut MiCtx, f: u8, o: usize) -> Result<(), ErrorCode> {
    match f {
        b'p' => p.a_ret[o] = p.n_phrase as u32,
        b'c' => p.a_ret[o] = p.n_col as u32,
        b'x' => {
            for i in 0..p.n_phrase {
                let base = o + (i * p.n_col * 3) as usize;
                let a = &mut p.a_ret;
                let mut cb = |c2: &mut Fts5Context<'_>| {
                    // fts5MatchinfoXCb
                    let mut i_prev = -1;
                    if let Ok((mut it, mut c, mut off)) = c2.phrase_first(0) {
                        while c >= 0 {
                            a[base + (c * 3 + 1) as usize] += 1;
                            if c != i_prev {
                                a[base + (c * 3 + 2) as usize] += 1;
                            }
                            i_prev = c;
                            c2.phrase_next(&mut it, &mut c, &mut off);
                        }
                    }
                    ErrorCode::OK
                };
                let rc = api.query_phrase(i, &mut cb);
                if rc != ErrorCode::OK {
                    return Err(rc);
                }
            }
        }
        b'n' => {
            let n = api.row_count()?;
            p.a_ret[o] = n as u32;
        }
        b'a' => {
            let n_row = api.row_count()?;
            if n_row == 0 {
                for i in 0..p.n_col as usize {
                    p.a_ret[o + i] = 0;
                }
            } else {
                for i in 0..p.n_col {
                    let n_token = api.column_total_size(i)?;
                    p.a_ret[o + i as usize] = ((2 * n_token + n_row) / (2 * n_row)) as u32;
                }
            }
        }
        _ => {}
    }
    Ok(())
}

/// `fts5MatchinfoLocalCb`
fn mi_local(api: &mut Fts5Context<'_>, p: &mut MiCtx, f: u8, o: usize) -> Result<(), ErrorCode> {
    match f {
        b'b' => {
            let per = ((p.n_col + 31) / 32) as usize;
            let n_int = per * p.n_phrase as usize;
            for i in 0..n_int {
                p.a_ret[o + i] = 0;
            }
            for ip in 0..p.n_phrase {
                if let Ok((mut it, mut c)) = api.phrase_first_column(ip) {
                    while c >= 0 {
                        p.a_ret[o + ip as usize * per + (c / 32) as usize] |= 1u32 << (c % 32);
                        api.phrase_next_column(&mut it, &mut c);
                    }
                }
            }
        }
        b'x' | b'y' => {
            let n_mul = if f == b'x' { 3 } else { 1 };
            for i in 0..(p.n_col * p.n_phrase) as usize {
                p.a_ret[o + i * n_mul] = 0;
            }
            for ip in 0..p.n_phrase {
                if let Ok((mut it, mut c, mut off)) = api.phrase_first(ip) {
                    while off >= 0 {
                        p.a_ret[o + n_mul * (c + ip * p.n_col) as usize] += 1;
                        api.phrase_next(&mut it, &mut c, &mut off);
                    }
                }
            }
        }
        b'l' => {
            for i in 0..p.n_col {
                let n = api.column_size(i)?;
                p.a_ret[o + i as usize] = n as u32;
            }
        }
        b's' => {
            for i in 0..p.n_col as usize {
                p.a_ret[o + i] = 0;
            }
            let n_inst = api.inst_count()?;
            for i in 0..n_inst {
                let (ip, i_col, i_off) = api.inst(i)?;
                let mut next_phrase = ip + 1;
                let mut next_off = i_off + api.phrase_size(0);
                let mut n_seq: u32 = 1;
                for j in i + 1..n_inst {
                    let (jp, jc, jo) = api.inst(j)?;
                    if jc != i_col || jo > next_off {
                        break;
                    }
                    if jp == next_phrase && jo == next_off {
                        n_seq += 1;
                        next_phrase = jp + 1;
                        next_off = jo + api.phrase_size(jp);
                    }
                }
                if n_seq > p.a_ret[o + i_col as usize] {
                    p.a_ret[o + i_col as usize] = n_seq;
                }
            }
        }
        _ => {}
    }
    Ok(())
}

/// `fts5MatchinfoFunc`
struct Matchinfo;

impl AuxFunction for Matchinfo {
    fn call(&self, api: &mut Fts5Context<'_>, args: &mut [Mem]) -> AuxResult {
        let z_arg = match args.first_mut() {
            Some(a) => a
                .value_text(Encoding::Utf8)
                .map(|z| cstr(z).to_vec())
                .unwrap_or_default(),
            None => b"pcx".to_vec(),
        };
        let reuse = api
            .auxdata()
            .and_then(|b| b.downcast_ref::<MiCtx>())
            .is_some_and(|p| p.z_arg.eq_ignore_ascii_case(&z_arg));
        if !reuse {
            // fts5MatchinfoNew
            let n_col = api.column_count();
            let n_phrase = api.phrase_count();
            let mut n_int = 0;
            for &c in &z_arg {
                let n = flag_size(n_col, n_phrase, c);
                if n < 0 {
                    let m = format!("unrecognized matchinfo flag: {}", c as char);
                    return Err((ErrorCode::ERROR, Some(m.into_bytes())));
                }
                n_int += n;
            }
            let mut p = MiCtx {
                n_col,
                n_phrase,
                z_arg,
                a_ret: vec![0; n_int as usize],
            };
            if let Err(rc) = mi_iter(api, &mut p, mi_global) {
                return Err((rc, None));
            }
            api.set_auxdata(Box::new(p));
        }
        let mut p = *api
            .take_auxdata()
            .and_then(|b| b.downcast::<MiCtx>().ok())
            .expect("the matchinfo context");
        let r = mi_iter(api, &mut p, mi_local);
        let blob: Vec<u8> = p.a_ret.iter().flat_map(|v| v.to_ne_bytes()).collect();
        api.set_auxdata(Box::new(p) as Box<dyn Any + Send>);
        match r {
            Ok(()) => Ok(Mem::from_blob(&blob)),
            Err(rc) => Err((rc, None)),
        }
    }
}

// ---------------------------------------------------------------------------
// fts5tokenize (fts5_test_tok.c)
// ---------------------------------------------------------------------------

struct TokVtabModule(Arc<Fts5Global>);

/// `Fts5tokTable`: its tokenizer is shared with its cursors.
struct TokVtab {
    tok: Arc<Mutex<Box<dyn Tokenizer>>>,
}

/// `Fts5tokRow`
struct TokRow {
    token: Vec<u8>,
    start: i32,
    end: i32,
    pos: i32,
}

/// `Fts5tokCursor`
struct TokCsr {
    tok: Arc<Mutex<Box<dyn Tokenizer>>>,
    rowid: i64,
    input: Vec<u8>,
    rows: Vec<TokRow>,
}

/// `fts5tokDequote`
fn tok_dequote(z: &[u8]) -> Vec<u8> {
    let q = match z.first() {
        Some(b'[') => b']',
        Some(&q @ (b'\'' | b'"' | b'`')) => q,
        _ => return z.to_vec(),
    };
    let mut out = Vec::new();
    let mut i = 1;
    while i < z.len() {
        if z[i] == q {
            if z.get(i + 1) != Some(&q) {
                break;
            }
            i += 2;
            out.push(q);
        } else {
            out.push(z[i]);
            i += 1;
        }
    }
    out
}

impl Module for TokVtabModule {
    /// `fts5tokConnectMethod`
    fn connect(&self, db: &mut Connection, args: &[Vec<u8>]) -> VtabResult<Box<dyn VTab>> {
        let rc = db.declare_vtab("CREATE TABLE x(input HIDDEN, token, start, end, position)");
        if rc != ErrorCode::OK {
            return Err(VtabError::code(rc));
        }
        let deq: Vec<Vec<u8>> = args[3..].iter().map(|a| tok_dequote(cstr(a))).collect();
        let m = self
            .0
            .find_tokenizer(deq.first().map(Vec::as_slice))
            .ok_or(VtabError::code(ErrorCode::ERROR))?;
        let rest = if deq.len() > 1 { &deq[1..] } else { &[][..] };
        let tok = m.create(&self.0, rest).map_err(VtabError::code)?;
        Ok(Box::new(TokVtab {
            tok: Arc::new(Mutex::new(tok)),
        }))
    }
    fn create_kind(&self) -> CreateKind {
        CreateKind::Eponymous
    }
}

impl VTab for TokVtab {
    /// `fts5tokBestIndexMethod`
    fn best_index(&mut self, p: &mut IndexInfo) -> VtabResult<()> {
        for i in 0..p.constraints.len() {
            let c = &p.constraints[i];
            if c.usable && c.i_column == 0 && c.op == op::EQ {
                p.idx_num = 1;
                p.usage[i].argv_index = 1;
                p.usage[i].omit = true;
                p.estimated_cost = 1.0;
                return Ok(());
            }
        }
        p.idx_num = 0;
        Ok(())
    }

    fn open(&mut self) -> VtabResult<Box<dyn VTabCursor>> {
        Ok(Box::new(TokCsr {
            tok: self.tok.clone(),
            rowid: 0,
            input: Vec::new(),
            rows: Vec::new(),
        }))
    }
}

impl VTabCursor for TokCsr {
    /// `fts5tokFilterMethod` (the tokenizer gets no flags)
    fn filter(
        &mut self,
        _db: &mut Connection,
        idx_num: i32,
        _s: Option<&[u8]>,
        args: &mut [Mem],
    ) -> VtabResult<()> {
        self.rows.clear();
        self.input.clear();
        self.rowid = 0;
        if idx_num != 1 {
            return Err(VtabError::code(ErrorCode::ERROR));
        }
        let text = args[0]
            .value_text(Encoding::Utf8)
            .map(<[u8]>::to_vec)
            .unwrap_or_default();
        self.input = cstr(&text).to_vec();
        let rows = &mut self.rows;
        let mut cb = |tflags: i32, tok: &[u8], a: i32, b: i32| {
            let pos = match rows.last() {
                Some(r) => r.pos + i32::from(tflags & TOKEN_COLOCATED == 0),
                None => 0,
            };
            rows.push(TokRow {
                token: cstr(tok).to_vec(),
                start: a,
                end: b,
                pos,
            });
            ErrorCode::OK
        };
        let rc = {
            let mut g = self
                .tok
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            g.tokenize(0, &text, None, &mut cb)
        };
        if rc != ErrorCode::OK {
            return Err(VtabError::code(rc));
        }
        self.rowid += 1;
        Ok(())
    }
    fn next(&mut self, _db: &mut Connection) -> VtabResult<()> {
        self.rowid += 1;
        Ok(())
    }
    fn eof(&self) -> bool {
        self.rowid > self.rows.len() as i64
    }
    fn column(
        &mut self,
        _db: &mut Connection,
        ctx: &mut FuncContext<'_>,
        i: i32,
    ) -> VtabResult<()> {
        let r = &self.rows[(self.rowid - 1) as usize];
        match i {
            0 => ctx.result_text(&self.input),
            1 => ctx.result_text(&r.token),
            2 => ctx.result_int(r.start.into()),
            3 => ctx.result_int(r.end.into()),
            _ => ctx.result_int(r.pos.into()),
        }
        Ok(())
    }
    fn rowid(&mut self, _db: &mut Connection) -> VtabResult<i64> {
        Ok(self.rowid)
    }
}

// ---------------------------------------------------------------------------
// Requests
// ---------------------------------------------------------------------------

/// `str(X)` (f5tStrFunc)
fn str_func(ctx: &mut FuncContext<'_>, args: &mut [Mem]) {
    if let Some(z) = args[0].value_text(Encoding::Utf8) {
        let z = cstr(z).to_vec();
        ctx.result_text(&z);
    }
}

/// The FTS5 requests: `None` if `cmd` is not one.
pub(crate) fn request(cmd: &[u8], f: &Frame, lent: &mut Lent<'_>) -> Option<Frame> {
    let h = num(f, 1) as usize;
    Some(match cmd {
        b"f5tapi" => vec![s("err"), s("harness: no such handle")],
        b"f5ttoken" => vec![
            s("err"),
            s("sqlite3_fts5_token may only be used by tokenizer callback"),
        ],
        b"f5tlocale" => vec![
            s("err"),
            s("sqlite3_fts5_locale may only be used by tokenizer callback"),
        ],
        b"f5tfunc" => {
            let name = String::from_utf8_lossy(arg(f, 2)).into_owned();
            let id = num(f, 3);
            with_db(h, lent, |db| match api(db) {
                Ok(g) => {
                    let rc = g.create_function(db, &name, Arc::new(TclAux { id }));
                    vec![s("ok"), int(i64::from(rc.0)), db.errmsg()]
                }
                Err(r) => r,
            })?
        }
        b"f5ttokenize" => {
            let subst = num(f, 1) != 0;
            let g = match with_db(num(f, 2) as usize, lent, api)? {
                Ok(g) => g,
                Err(r) => return Some(r),
            };
            let names = &f[3..f.len() - 1];
            let text = f.last().cloned().unwrap_or_default();
            let Some(first) = names.first() else {
                return Some(vec![s("err"), s("no such tokenizer: ")]);
            };
            let Some(m) = g.find_tokenizer(Some(first)) else {
                let mut z = b"no such tokenizer: ".to_vec();
                z.extend_from_slice(first);
                return Some(vec![s("err"), z]);
            };
            let Ok(mut tok) = m.create(&g, &names[1..]) else {
                return Some(vec![s("err"), s("error in tokenizer.xCreate()")]);
            };
            let mut out = vec![s("ok")];
            let mut cb = |_tf: i32, t: &[u8], a: i32, b: i32| {
                out.push(t.to_vec());
                if subst {
                    let (a, b) = (a.max(0) as usize, b.max(0) as usize);
                    out.push(text.get(a..b.max(a)).unwrap_or_default().to_vec());
                } else {
                    out.push(int(a.into()));
                    out.push(int(b.into()));
                }
                ErrorCode::OK
            };
            let rc = tok.tokenize(TOKENIZE_DOCUMENT, &text, None, &mut cb);
            if rc != ErrorCode::OK {
                return Some(vec![s("err"), s("error in tokenizer.xTokenize()")]);
            }
            out
        }
        b"f5tcreatetok" => {
            let g = match with_db(h, lent, api)? {
                Ok(g) => g,
                Err(r) => return Some(r),
            };
            let name = String::from_utf8_lossy(arg(f, 2)).into_owned();
            let id = num(f, 3);
            let v2 = num(f, 4) != 0;
            let version = num(f, 5);
            let parent_name = arg(f, 6);
            let mut rc = ErrorCode::OK;
            let mut parent = None;
            if !parent_name.is_empty() {
                match g.find_tokenizer(Some(parent_name)) {
                    Some(p) => parent = Some(p),
                    None => rc = ErrorCode::ERROR,
                }
            }
            if rc == ErrorCode::OK {
                if v2 && version > 2 {
                    rc = ErrorCode::ERROR;
                } else {
                    rc = g.create_tokenizer(&name, Arc::new(TclTokModule { id, v2, parent }));
                }
            }
            vec![s("ok"), int(i64::from(rc.0))]
        }
        b"f5treg" => {
            let h = num(f, 2) as usize;
            let what = arg(f, 1).to_vec();
            let zdb = arg(f, 3).to_vec();
            let ztab = arg(f, 4).to_vec();
            with_db(h, lent, |db| {
                let rc = match &what[..] {
                    // (sqlite3Fts5TestRegisterMatchinfo has its own
                    // fts5_api_from_db(), with sqlite3_prepare().)
                    b"matchinfo" => match sqlite3::ext::fts5::api_from_db(db, true) {
                        Ok(Some(g)) => g.create_function(db, "matchinfo", Arc::new(Matchinfo)),
                        Ok(None) => ErrorCode::ERROR,
                        Err(rc) => rc,
                    },
                    b"fts5tokenize" => match api(db) {
                        Ok(g) => db.create_module("fts5tokenize", Some(Arc::new(TokVtabModule(g)))),
                        Err(r) => return r,
                    },
                    b"origintext" => match api(db) {
                        Ok(g) => g.create_tokenizer("origintext", Arc::new(OriginModule)),
                        Err(r) => return r,
                    },
                    b"str" => match db.create_function(
                        "str",
                        1,
                        1,
                        FuncImpl::Scalar(Arc::new(str_func)),
                        false,
                    ) {
                        Ok(()) => ErrorCode::OK,
                        Err(rc) => rc,
                    },
                    b"dropcorrupt" => drop_corrupt(db, &zdb, &ztab),
                    _ => ErrorCode::ERROR,
                };
                vec![s("ok"), int(i64::from(rc.0)), db.errmsg()]
            })?
        }
        _ => return None,
    })
}

/// `sqlite3_fts5_drop_corrupt_table`
fn drop_corrupt(db: &mut Connection, zdb: &[u8], ztab: &[u8]) -> ErrorCode {
    const DEFENSIVE: i32 = 1010;
    let b_def = match db.db_config(DEFENSIVE, -1) {
        Ok(v) => v != 0,
        Err(rc) => return rc,
    };
    let (d, t) = (Arg::from(zdb), Arg::from(ztab));
    let script = mprintf(
        b"DELETE FROM %Q.'%q_data';DELETE FROM %Q.'%q_config';INSERT INTO %Q.'%q_data' VALUES(10, X'0000000000');\
INSERT INTO %Q.'%q_config' VALUES('version', 4);DROP TABLE %Q.'%q';",
        &[d, t, d, t, d, t, d, t, d, t],
    )
    .unwrap_or_default();
    if b_def {
        let _ = db.db_config(DEFENSIVE, 0);
    }
    let rc = match db.exec(&script, None) {
        Ok(()) => ErrorCode::OK,
        Err((rc, _)) => rc,
    };
    if b_def {
        let _ = db.db_config(DEFENSIVE, 1);
    }
    rc
}
