//! `register_tcl_module` (`src/test_bestindex.c`) on the port, the twin of
//! `tools/tcltest/tclvt.c`: a virtual-table module whose methods run a TCL
//! command, called back with "vt MODE CMD METHOD WORD..." frames (see
//! `testapi.tcl`).

use std::cell::Cell;
use std::sync::Arc;

use sqlite3::connection::Connection;
use sqlite3::error::ErrorCode;
use sqlite3::utf::Encoding;
use sqlite3::vdbe::api::Statement;
use sqlite3::vdbe::exec::Step;
use sqlite3::vdbe::func::{FuncContext, FuncImpl};
use sqlite3::vdbe::mem::Mem;
use sqlite3::vtab::{
    constraint_op as op, CreateKind, IndexInfo, Module, VTab, VTabCursor, VtabError, VtabResult,
};

use crate::{call_back_lent, int, s, Frame};

thread_local! {
    /// The number of the next xBestIndex handle ("bestindexN").
    static NEXT_HDL: Cell<i32> = const { Cell::new(43) };
}

/// Start numbering the xBestIndex handles again (a new server process).
pub(crate) fn reset() {
    NEXT_HDL.with(|n| n.set(43));
}

/// A word of a call back: a text.
fn word(z: &[u8]) -> Vec<u8> {
    let mut v = b"t".to_vec();
    v.extend_from_slice(z);
    v
}

fn start(mode: &str, cmd: &[u8], method: &str) -> Frame {
    vec![s("vt"), s(mode), cmd.to_vec(), s(method)]
}

/// The text of value `m` (`sqlite3_value_text`), `None` for NULL.
fn text_of(m: &Mem) -> Option<Vec<u8>> {
    let mut m = m.clone();
    m.value_text(Encoding::Utf8).map(<[u8]>::to_vec)
}

/// The reply to a call back: `Ok` with the fields after "ret", or `Err`
/// with the message of a "reterr".
fn reply(r: Option<Frame>) -> Result<Vec<Vec<u8>>, Vec<u8>> {
    match r {
        Some(r) if r.first().map(Vec::as_slice) == Some(b"ret") => Ok(r[1..].to_vec()),
        Some(r) if r.len() > 1 => Err(r[1].clone()),
        _ => Err(b"harness: connection lost".to_vec()),
    }
}

/// C's `atoi`/`atoll` on what the TCL side sent (already canonical).
fn atoll(z: &[u8]) -> i64 {
    std::str::from_utf8(z)
        .ok()
        .and_then(|x| x.trim().parse().ok())
        .unwrap_or(0)
}

/// `tclDequote`
fn dequote(z: &[u8]) -> Vec<u8> {
    let Some(&q) = z.first() else {
        return Vec::new();
    };
    if !matches!(q, b'[' | b'\'' | b'"' | b'`') {
        return z.to_vec();
    }
    let q = if q == b'[' { b']' } else { q };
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

/// The module: registered on connection `h`, with the default command
/// (which also makes it writable) if one was given.
pub(crate) struct TclModule {
    pub(crate) h: usize,
    pub(crate) default: Option<Vec<u8>>,
}

impl Module for TclModule {
    fn connect(&self, db: &mut Connection, args: &[Vec<u8>]) -> VtabResult<Box<dyn VTab>> {
        let cmd = match (args.len(), &self.default) {
            (4, _) => dequote(&args[3]),
            (3, Some(d)) => d.clone(),
            _ => return Err(VtabError::error("wrong number of arguments")),
        };
        let f = start("s", &cmd, "xConnect");
        match reply(call_back_lent(f, Some((self.h, db)), None)) {
            Err(m) => {
                let code = if m.eq_ignore_ascii_case(b"database schema has changed") {
                    ErrorCode::SCHEMA
                } else {
                    ErrorCode::ERROR
                };
                Err(VtabError::new(code, m))
            }
            Ok(r) => {
                let sql = r.first().map_or(&[][..], |v| &v[1.min(v.len())..]);
                let rc = db.declare_vtab(&String::from_utf8_lossy(sql));
                if rc != ErrorCode::OK {
                    let mut m = b"declare_vtab: ".to_vec();
                    m.extend_from_slice(&db.errmsg());
                    return Err(VtabError::new(rc, m));
                }
                Ok(Box::new(TclTab {
                    h: self.h,
                    cmd,
                    writable: self.default.is_some(),
                }))
            }
        }
    }

    fn create_kind(&self) -> CreateKind {
        CreateKind::Eponymous
    }
}

struct TclTab {
    h: usize,
    cmd: Vec<u8>,
    writable: bool,
}

/// The name `testBestIndexObjConstraints` gives an operator.
fn op_name(o: u8) -> Option<&'static str> {
    Some(match o {
        op::EQ => "eq",
        op::GT => "gt",
        op::LE => "le",
        op::LT => "lt",
        op::GE => "ge",
        op::MATCH => "match",
        op::LIKE => "like",
        op::GLOB => "glob",
        op::REGEXP => "regexp",
        op::NE => "ne",
        op::ISNOT => "isnot",
        op::ISNOTNULL => "isnotnull",
        op::ISNULL => "isnull",
        op::IS => "is",
        op::LIMIT => "limit",
        op::OFFSET => "offset",
        _ => return None,
    })
}

/// A "bestindex SUB ARGS..." request of the script of xBestIndex.
fn bestindex_request(info: &mut IndexInfo, f: &Frame) -> Frame {
    let mut o = vec![s("ok")];
    let arg = |i: usize| atoll(f.get(i).map_or(&[][..], |x| &x[..]));
    match f.get(1).map(Vec::as_slice) {
        Some(b"constraints") => {
            for c in &info.constraints {
                o.push(op_name(c.op).map_or_else(|| int(i64::from(c.op)), s));
                o.push(int(i64::from(c.i_column)));
                o.push(int(i64::from(c.usable)));
            }
        }
        Some(b"orderby") => {
            for c in &info.order_by {
                o.push(int(i64::from(c.i_column)));
                o.push(int(i64::from(c.desc)));
            }
        }
        Some(b"mask") => o.push(int(info.col_used as i64)),
        Some(b"distinct") => o.push(int(i64::from(info.distinct()))),
        Some(b"in") => {
            let i = arg(2);
            let r = usize::try_from(i).is_ok_and(|i| info.in_(i, arg(3) as i32));
            o.push(int(i64::from(r)));
        }
        Some(b"rhs_value") => {
            let r = usize::try_from(arg(2))
                .map_err(|_| ErrorCode::MISUSE)
                .and_then(|i| info.rhs_value(i).map(text_of));
            match r {
                Ok(v) => o.push(word(&v.unwrap_or_default())),
                Err(ErrorCode::NOTFOUND) => o.push(s("n")),
                Err(e) => return vec![s("err"), int(i64::from(e.0))],
            }
        }
        Some(b"collation") => {
            let c = usize::try_from(arg(2))
                .ok()
                .and_then(|i| info.collation(i))
                .unwrap_or_default();
            o.push(c.to_vec());
        }
        _ => {}
    }
    o
}

impl VTab for TclTab {
    fn best_index(&mut self, _info: &mut IndexInfo) -> VtabResult<()> {
        Err(VtabError::error(
            "harness: xBestIndex without the connection",
        ))
    }

    fn best_index_db(&mut self, db: &mut Connection, info: &mut IndexInfo) -> VtabResult<()> {
        let hdl = NEXT_HDL.with(|n| {
            let v = n.get();
            n.set(v + 1);
            v
        });
        let mut f = start("b", &self.cmd, "xBestIndex");
        f.push(word(format!("bestindex{hdl}").as_bytes()));
        let r = {
            let mut hook = |q: &Frame| bestindex_request(info, q);
            call_back_lent(f, Some((self.h, db)), Some(&mut hook))
        };
        let r = reply(r).map_err(VtabError::error)?;
        let mut i_argv = 1;
        for kv in r.chunks(2) {
            let (k, v) = (&kv[0][..], kv.get(1).map_or(&[][..], |x| &x[..]));
            match k {
                b"error" => return Err(VtabError::error(v)),
                b"cost" => {
                    info.estimated_cost = std::str::from_utf8(v)
                        .ok()
                        .and_then(|x| x.parse().ok())
                        .unwrap_or(0.0);
                }
                b"orderby" => info.order_by_consumed = atoll(v) as i32 != 0,
                b"idxnum" => info.idx_num = atoll(v) as i32,
                b"idxstr" => info.idx_str = Some(v.to_vec()),
                b"rows" => info.estimated_rows = atoll(v),
                b"use" | b"omit" => {
                    let i = atoll(v) as i32;
                    match usize::try_from(i)
                        .ok()
                        .filter(|&i| i < info.constraints.len())
                    {
                        None => return Err(VtabError::error(format!("unexpected: {i}"))),
                        Some(i) => {
                            info.usage[i].argv_index = i_argv;
                            info.usage[i].omit = k == b"omit";
                            i_argv += 1;
                        }
                    }
                }
                b"constraint" => return Err(VtabError::new(ErrorCode::CONSTRAINT, v)),
                _ => {
                    let mut m = b"unexpected: ".to_vec();
                    m.extend_from_slice(k);
                    return Err(VtabError::error(m));
                }
            }
        }
        Ok(())
    }

    fn open(&mut self) -> VtabResult<Box<dyn VTabCursor>> {
        Ok(Box::new(TclCursor {
            h: self.h,
            cmd: self.cmd.clone(),
            stmt: None,
        }))
    }

    fn writable(&self) -> bool {
        self.writable
    }

    fn update(&mut self, db: &mut Connection, _args: &mut [Mem]) -> VtabResult<i64> {
        let f = start("i", &self.cmd, "xUpdate");
        let r = reply(call_back_lent(f, Some((self.h, db)), None)).map_err(VtabError::error)?;
        Ok(r.first().map_or(0, |v| atoll(&v[1.min(v.len())..])))
    }

    fn find_function(&self, n_arg: i32, name: &[u8]) -> Option<(i32, FuncImpl)> {
        let mut f = start("n", &self.cmd, "xFindFunction");
        f.push(word(n_arg.to_string().as_bytes()));
        f.push(word(name));
        let r = reply(call_back_lent(f, None, None)).ok()?;
        let i_ret = r.first().map_or(0, |v| atoll(&v[1.min(v.len())..])) as i32;
        if i_ret <= 0 {
            return None;
        }
        let cmd = self.cmd.clone();
        let name = name.to_vec();
        let func = move |ctx: &mut FuncContext<'_>, args: &mut [Mem]| {
            let mut f = start("r", &cmd, "function");
            f.push(word(&name));
            for a in args.iter_mut() {
                f.push(word(a.value_text(Encoding::Utf8).unwrap_or_default()));
            }
            let res = match reply(call_back_lent(f, None, None)) {
                Ok(r) => r
                    .first()
                    .map(|v| v[1.min(v.len())..].to_vec())
                    .unwrap_or_default(),
                Err(_) => Vec::new(),
            };
            ctx.result_text(&res);
        };
        Some((i_ret, FuncImpl::Scalar(Arc::new(func))))
    }
}

struct TclCursor {
    h: usize,
    cmd: Vec<u8>,
    stmt: Option<Statement>,
}

impl VTabCursor for TclCursor {
    fn filter(
        &mut self,
        db: &mut Connection,
        idx_num: i32,
        idx_str: Option<&[u8]>,
        args: &mut [Mem],
    ) -> VtabResult<()> {
        let mut f = start("f", &self.cmd, "xFilter");
        f.push(word(idx_num.to_string().as_bytes()));
        f.push(word(idx_str.unwrap_or_default()));
        f.push(format!("l{}", args.len()).into_bytes());
        for a in args.iter_mut() {
            if let Some(t) = a.value_text(Encoding::Utf8) {
                f.push(word(t));
                continue;
            }
            // No text: the list of an IN the table takes whole (or, for a
            // NULL, an empty list, as sqlite3_vtab_in_first fails).
            let list = sqlite3::vtab::in_values(a).unwrap_or_default();
            f.push(format!("l{}", list.len()).into_bytes());
            for v in &list {
                f.push(word(&text_of(v).unwrap_or_default()));
            }
        }
        let r = reply(call_back_lent(f, Some((self.h, db)), None)).map_err(VtabError::error)?;
        for kv in r.chunks(2) {
            let (k, v) = (&kv[0][..], kv.get(1).map_or(&[][..], |x| &x[..]));
            if k.eq_ignore_ascii_case(b"sql") {
                match db.prepare_v2(v) {
                    Ok((st, _)) => self.stmt = st,
                    Err(_) => {
                        let mut m = b"unexpected: ".to_vec();
                        m.extend_from_slice(&db.errmsg());
                        return Err(VtabError::error(m));
                    }
                }
            } else {
                let mut m = b"unexpected: ".to_vec();
                m.extend_from_slice(k);
                return Err(VtabError::error(m));
            }
        }
        self.next(db)
    }

    fn next(&mut self, db: &mut Connection) -> VtabResult<()> {
        if let Some(st) = self.stmt.as_mut() {
            if !matches!(st.step(db), Ok(Step::Row)) {
                // As test_bestindex.c: an error ends the rows, and the
                // method succeeds.
                if let Some(st) = self.stmt.take() {
                    st.finalize(db);
                }
            }
        }
        Ok(())
    }

    fn eof(&self) -> bool {
        self.stmt.is_none()
    }

    fn column(&mut self, db: &mut Connection, ctx: &mut FuncContext<'_>, i: i32) -> VtabResult<()> {
        if let Some(st) = self.stmt.as_mut() {
            let v = st.column_value(db, i + 1);
            ctx.result_value(&v);
        }
        Ok(())
    }

    fn rowid(&mut self, db: &mut Connection) -> VtabResult<i64> {
        Ok(self.stmt.as_mut().map_or(0, |st| st.column_int64(db, 0)))
    }

    fn close(&mut self, db: &mut Connection) {
        if let Some(st) = self.stmt.take() {
            st.finalize(db);
        }
    }
}
