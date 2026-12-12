//! Runs SQLite's TCL test suite against the port.
//!
//! `tools/tcltest/harness.tcl` runs an original test file with plain
//! `tclsh`; its `sqlite3` command sends each call of the SQLite API to a
//! server over a pipe.  `tools/tcltest/server.c` is that server on the C
//! library, and it logs every request and reply.  This crate is the same
//! server on the port ([`serve`]), with two ways to drive it: the `tclsrv`
//! binary (a live server, to run the TCL tests on the port directly) and
//! [`replay`], which feeds it the requests of a log recorded with C and
//! checks that each reply is the one C gave.
//!
//! The protocol: a frame is a line holding the number of fields, then each
//! field as a line holding its length in bytes, followed by the bytes.  A
//! value is a tag byte (`n`, `i`, `r`, `t`, `b`, `z`) and a payload: an
//! integer in decimal, a real as its 8 bytes in native order, text in
//! UTF-8, a blob, or the size of a zero-blob.

#![allow(clippy::missing_panics_doc)]

pub mod inflate;

use std::cell::RefCell;
use std::sync::Arc;

use sqlite3::connection::Connection;
use sqlite3::error::ErrorCode;
use sqlite3::os::OpenFlags;
use sqlite3::utf::Encoding;
use sqlite3::vdbe::api::Statement;
use sqlite3::vdbe::exec::Step;
use sqlite3::vdbe::func::FuncImpl;
use sqlite3::vdbe::mem::datatype;
use sqlite3::vdbe::Mem;

/// A message: its fields.
pub type Frame = Vec<Vec<u8>>;

/// Where requests come from and replies go.
pub trait Io {
    /// The next request, or `None` at the end.
    fn recv(&mut self) -> Option<Frame>;
    /// Send a reply (or a call back to TCL).
    fn send(&mut self, f: Frame);
}

/// Write a frame in the protocol's form.
pub fn encode(f: &Frame, out: &mut Vec<u8>) {
    out.extend(format!("{}\n", f.len()).bytes());
    for x in f {
        out.extend(format!("{}\n", x.len()).bytes());
        out.extend_from_slice(x);
    }
}

/// Read a frame from `data` at `*pos`.
pub fn decode(data: &[u8], pos: &mut usize) -> Option<Frame> {
    fn line(data: &[u8], pos: &mut usize) -> Option<usize> {
        let e = data[*pos..].iter().position(|&c| c == b'\n')? + *pos;
        let v = std::str::from_utf8(&data[*pos..e])
            .ok()?
            .trim()
            .parse()
            .ok()?;
        *pos = e + 1;
        Some(v)
    }
    let n = line(data, pos)?;
    let mut f = Vec::with_capacity(n);
    for _ in 0..n {
        let len = line(data, pos)?;
        f.push(data.get(*pos..*pos + len)?.to_vec());
        *pos += len;
    }
    Some(f)
}

// ---------------------------------------------------------------------------
// Server state
// ---------------------------------------------------------------------------

#[derive(Default)]
struct State {
    /// Connections by handle (taken out while one is in use).
    dbs: Vec<Option<Connection>>,
    /// Whether handle `i` is open (its connection may be taken out).
    open: Vec<bool>,
    /// Statements by handle, with their connection's handle.
    stmts: Vec<Option<(usize, Option<Statement>)>>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
    static IO: RefCell<Option<Box<dyn Io>>> = RefCell::new(None);
}

fn send(f: Frame) {
    IO.with(|io| {
        if let Some(io) = io.borrow_mut().as_mut() {
            io.send(f);
        }
    });
}

fn recv() -> Option<Frame> {
    IO.with(|io| io.borrow_mut().as_mut().and_then(|io| io.recv()))
}

fn int(v: i64) -> Vec<u8> {
    v.to_string().into_bytes()
}

fn s(z: &str) -> Vec<u8> {
    z.as_bytes().to_vec()
}

fn num(f: &Frame, i: usize) -> i64 {
    f.get(i)
        .and_then(|x| std::str::from_utf8(x).ok())
        .and_then(|x| x.trim().parse().ok())
        .unwrap_or(0)
}

fn text(f: &Frame, i: usize) -> String {
    String::from_utf8_lossy(f.get(i).map_or(&[][..], |x| &x[..])).into_owned()
}

/// A value as the protocol sends it.
fn value(m: &mut Mem) -> Vec<u8> {
    match m.value_type() {
        datatype::NULL => b"n".to_vec(),
        datatype::INTEGER => format!("i{}", m.int_value()).into_bytes(),
        datatype::FLOAT => {
            let mut v = b"r".to_vec();
            v.extend_from_slice(&m.real_value().to_ne_bytes());
            v
        }
        datatype::TEXT => {
            let mut v = b"t".to_vec();
            v.extend_from_slice(m.value_text(Encoding::Utf8).unwrap_or_default());
            v
        }
        _ => {
            let mut v = b"b".to_vec();
            v.extend_from_slice(m.value_blob().unwrap_or_default());
            v
        }
    }
}

/// A value of the protocol, as a `Mem`.
fn mem(v: &[u8]) -> Mem {
    let p = &v[1.min(v.len())..];
    match v.first() {
        Some(b'n') | None => Mem::null(),
        Some(b'i') => Mem::from_int(
            std::str::from_utf8(p)
                .ok()
                .and_then(|x| x.parse().ok())
                .unwrap_or(0),
        ),
        Some(b'r') => Mem::from_real(f64::from_ne_bytes(
            p.get(..8).and_then(|x| x.try_into().ok()).unwrap_or([0; 8]),
        )),
        Some(b't') => Mem::from_text(p, Encoding::Utf8),
        _ => Mem::from_blob(p),
    }
}

/// A connection lent to the code below a call into the port (the
/// connection whose statement is running when an SQL function calls back).
type Lent<'a> = Option<(usize, &'a mut Connection)>;

/// Run `f` on connection `h`: the lent one, or the one in the state (taken
/// out while `f` runs, so callbacks can reach the rest of the state).
fn with_db<R>(h: usize, lent: &mut Lent<'_>, f: impl FnOnce(&mut Connection) -> R) -> Option<R> {
    if let Some((lh, db)) = lent {
        if *lh == h {
            return Some(f(db));
        }
    }
    let mut db = STATE.with(|st| st.borrow_mut().dbs.get_mut(h).and_then(Option::take))?;
    let r = f(&mut db);
    STATE.with(|st| st.borrow_mut().dbs[h] = Some(db));
    Some(r)
}

/// Take statement `h` out of the state: its connection's handle and the
/// statement.
fn take_stmt(h: usize) -> Option<(usize, Statement)> {
    STATE.with(|st| {
        let mut st = st.borrow_mut();
        let e = st.stmts.get_mut(h)?.as_mut()?;
        let db = e.0;
        Some((db, e.1.take()?))
    })
}

fn put_stmt(h: usize, s: Statement) {
    STATE.with(|st| {
        if let Some(Some(e)) = st.borrow_mut().stmts.get_mut(h) {
            e.1 = Some(s);
        }
    });
}

/// Run `f` on statement `h` and its connection.
fn with_stmt<R>(
    h: usize,
    lent: &mut Lent<'_>,
    f: impl FnOnce(&mut Statement, &mut Connection) -> R,
) -> Option<R> {
    let (dbh, mut s) = take_stmt(h)?;
    let r = with_db(dbh, lent, |db| f(&mut s, db));
    put_stmt(h, s);
    r
}

fn ok_rc(rc: ErrorCode) -> Frame {
    vec![s("ok"), int(i64::from(rc.0))]
}

fn err_unknown() -> Frame {
    vec![s("err"), int(1), s("harness: unknown request")]
}

/// A TCL function, called from SQL: send the call, then serve requests
/// until the reply comes.
fn tcl_func(
    h: usize,
    id: i64,
    db: &mut Connection,
    args: &mut [Mem],
) -> Result<Mem, (ErrorCode, Vec<u8>)> {
    let mut f = vec![s("call"), int(id)];
    for a in args.iter_mut() {
        f.push(value(a));
    }
    send(f);
    let mut lent: Lent<'_> = Some((h, db));
    match serve_until_ret(&mut lent) {
        Some(r) if r.first().map(Vec::as_slice) == Some(b"ret") && r.len() > 1 => Ok(mem(&r[1])),
        Some(r) => Err((ErrorCode::ERROR, r.get(1).cloned().unwrap_or_default())),
        None => Err((ErrorCode::ERROR, b"harness: connection lost".to_vec())),
    }
}

/// A TCL collation.
fn tcl_cmp(id: i64, a: &[u8], b: &[u8]) -> i32 {
    let mut ta = b"t".to_vec();
    ta.extend_from_slice(a);
    let mut tb = b"t".to_vec();
    tb.extend_from_slice(b);
    send(vec![s("cmp"), int(id), ta, tb]);
    let mut lent: Lent<'_> = None;
    match serve_until_ret(&mut lent) {
        Some(r) if r.len() > 1 => std::str::from_utf8(&r[1][1.min(r[1].len())..])
            .ok()
            .and_then(|x| x.parse().ok())
            .unwrap_or(0),
        _ => 0,
    }
}

/// Handle one request.  `None` for a "ret" or "reterr" (the reply to a
/// call back), which is returned in `Err`.
fn handle(f: Frame, lent: &mut Lent<'_>) -> Result<(), Frame> {
    let cmd = f.first().cloned().unwrap_or_default();
    let reply: Frame = match &cmd[..] {
        b"ret" | b"reterr" => return Err(f),
        b"open" => {
            let file = text(&f, 1);
            let flags = num(&f, 2) as u32;
            let vfs = text(&f, 3);
            match Connection::open_v2(
                &file,
                OpenFlags(flags),
                (!vfs.is_empty()).then_some(vfs.as_str()),
            ) {
                Ok(db) => STATE.with(|st| {
                    let mut st = st.borrow_mut();
                    if st.dbs.is_empty() {
                        st.dbs.push(None);
                        st.open.push(false);
                    }
                    let h = (1..st.dbs.len())
                        .find(|&i| !st.open[i])
                        .unwrap_or(st.dbs.len());
                    if h == st.dbs.len() {
                        st.dbs.push(None);
                        st.open.push(false);
                    }
                    st.dbs[h] = Some(db);
                    st.open[h] = true;
                    vec![s("ok"), int(h as i64)]
                }),
                Err((rc, msg)) => {
                    // sqlite3_open_v2 returns the primary code unless the
                    // flags ask for extended ones (SQLITE_OPEN_EXRESCODE).
                    let mask = if flags & 0x0200_0000 != 0 { !0 } else { 0xff };
                    vec![s("err"), int(i64::from(rc.0 & mask)), msg.into_bytes()]
                }
            }
        }
        b"close" => {
            let h = num(&f, 1) as usize;
            let busy = STATE.with(|st| st.borrow().stmts.iter().flatten().any(|e| e.0 == h));
            if busy {
                ok_rc(ErrorCode::BUSY)
            } else {
                let db = STATE.with(|st| {
                    let mut st = st.borrow_mut();
                    if h < st.open.len() {
                        st.open[h] = false;
                    }
                    st.dbs.get_mut(h).and_then(Option::take)
                });
                ok_rc(db.map_or(ErrorCode::OK, Connection::close))
            }
        }
        b"prepare" => {
            let h = num(&f, 1) as usize;
            let sql = f.get(2).cloned().unwrap_or_default();
            let r = with_db(h, lent, |db| match db.prepare_v2(&sql) {
                Ok((st, tail)) => Ok((st, tail.to_vec())),
                Err(rc) => Err((rc, db.errmsg())),
            });
            match r {
                None => err_unknown(),
                Some(Err((rc, msg))) => vec![s("err"), int(i64::from(rc.0)), msg],
                Some(Ok((None, tail))) => vec![s("ok"), int(0), tail],
                Some(Ok((Some(st), tail))) => {
                    let mut out = vec![s("ok"), Vec::new(), tail];
                    let np = st.bind_parameter_count();
                    out.push(int(i64::from(np)));
                    for i in 1..=np {
                        out.push(
                            st.bind_parameter_name(i)
                                .map(<[u8]>::to_vec)
                                .unwrap_or_default(),
                        );
                    }
                    for i in 0..st.column_count() {
                        out.push(st.column_name(i).unwrap_or_default());
                    }
                    let id = STATE.with(|stt| {
                        let mut stt = stt.borrow_mut();
                        if stt.stmts.is_empty() {
                            stt.stmts.push(None);
                        }
                        stt.stmts.push(Some((h, Some(st))));
                        stt.stmts.len() - 1
                    });
                    out[1] = int(id as i64);
                    out
                }
            }
        }
        b"bind" => {
            let h = num(&f, 1) as usize;
            let i = num(&f, 2) as i32;
            let v = f.get(3).cloned().unwrap_or_default();
            let rc = with_stmt(h, lent, |st, db| {
                let p = &v[1.min(v.len())..];
                match v.first() {
                    Some(b'n') | None => st.bind_null(db, i),
                    Some(b'i') => st.bind_int64(
                        db,
                        i,
                        std::str::from_utf8(p)
                            .ok()
                            .and_then(|x| x.parse().ok())
                            .unwrap_or(0),
                    ),
                    Some(b'r') => st.bind_double(
                        db,
                        i,
                        f64::from_ne_bytes(
                            p.get(..8).and_then(|x| x.try_into().ok()).unwrap_or([0; 8]),
                        ),
                    ),
                    Some(b't') => st.bind_text(db, i, p),
                    Some(b'z') => st.bind_zeroblob(
                        db,
                        i,
                        std::str::from_utf8(p)
                            .ok()
                            .and_then(|x| x.parse().ok())
                            .unwrap_or(0),
                    ),
                    _ => st.bind_blob(db, i, p),
                }
            });
            ok_rc(rc.unwrap_or(ErrorCode::MISUSE))
        }
        b"step" => {
            let h = num(&f, 1) as usize;
            let r = with_stmt(h, lent, |st, db| match st.step(db) {
                Ok(Step::Row) => {
                    let mut out = vec![s("row")];
                    for i in 0..st.data_count() {
                        let mut m = st.column_value(db, i);
                        out.push(value(&mut m));
                    }
                    out
                }
                Ok(Step::Done) => ok_rc(ErrorCode::DONE),
                Err(rc) => ok_rc(rc),
            });
            r.unwrap_or_else(|| ok_rc(ErrorCode::MISUSE))
        }
        b"reset" => {
            let h = num(&f, 1) as usize;
            ok_rc(with_stmt(h, lent, |st, db| st.reset(db)).unwrap_or(ErrorCode::MISUSE))
        }
        b"clear_bindings" => {
            let h = num(&f, 1) as usize;
            ok_rc(with_stmt(h, lent, |st, db| st.clear_bindings(db)).unwrap_or(ErrorCode::MISUSE))
        }
        b"finalize" => {
            let h = num(&f, 1) as usize;
            let e = STATE.with(|st| st.borrow_mut().stmts.get_mut(h).and_then(Option::take));
            match e {
                Some((dbh, Some(st))) => {
                    ok_rc(with_db(dbh, lent, |db| st.finalize(db)).unwrap_or(ErrorCode::MISUSE))
                }
                _ => ok_rc(ErrorCode::OK),
            }
        }
        b"dbinfo" => {
            let h = num(&f, 1) as usize;
            with_db(h, lent, |db| {
                vec![
                    s("ok"),
                    int(i64::from(db.errcode().0)),
                    int(i64::from(db.extended_errcode().0)),
                    db.errmsg(),
                    int(db.changes()),
                    int(db.total_changes()),
                    int(db.last_insert_rowid()),
                    int(i64::from(db.get_autocommit())),
                ]
            })
            .unwrap_or_else(err_unknown)
        }
        b"function" => {
            let h = num(&f, 1) as usize;
            let name = text(&f, 2);
            let n = num(&f, 3) as i32;
            let flags = num(&f, 4) as u32;
            let id = num(&f, 5);
            let imp = if id == 0 {
                FuncImpl::None
            } else {
                FuncImpl::Connection(Arc::new(move |db: &mut Connection, a: &mut [Mem]| {
                    tcl_func(h, id, db, a)
                }))
            };
            ok_rc(
                with_db(h, lent, |db| {
                    db.create_connection_function_flags(&name, n, flags, imp)
                })
                .unwrap_or(ErrorCode::MISUSE),
            )
        }
        b"collate" => {
            let h = num(&f, 1) as usize;
            let name = text(&f, 2);
            let id = num(&f, 3);
            let cmp: Option<sqlite3::vdbe::mem::CollFn> = (id != 0).then(|| {
                Box::new(move |a: &[u8], b: &[u8]| tcl_cmp(id, a, b)) as sqlite3::vdbe::mem::CollFn
            });
            let rc = with_db(h, lent, |db| match db.create_collation(&name, 1, cmp) {
                Ok(()) => ErrorCode::OK,
                Err(rc) => rc,
            });
            ok_rc(rc.unwrap_or(ErrorCode::MISUSE))
        }
        b"busy_timeout" => {
            let h = num(&f, 1) as usize;
            let ms = num(&f, 2) as i32;
            with_db(h, lent, |db| db.set_busy_timeout(ms));
            ok_rc(ErrorCode::OK)
        }
        b"interrupt" => {
            let h = num(&f, 1) as usize;
            with_db(h, lent, |db| db.interrupt.interrupt());
            ok_rc(ErrorCode::OK)
        }
        b"complete" => {
            let sql = f.get(1).cloned().unwrap_or_default();
            vec![
                s("ok"),
                int(i64::from(sqlite3::parse::complete::complete(&sql))),
            ]
        }
        b"note" => ok_rc(ErrorCode::OK),
        b"xcodes" => {
            let h = num(&f, 1) as usize;
            let on = num(&f, 2) != 0;
            with_db(h, lent, |db| db.extended_result_codes(on));
            ok_rc(ErrorCode::OK)
        }
        b"prng" => {
            match &f.get(1).cloned().unwrap_or_default()[..] {
                b"save" => sqlite3::random::save_state(),
                b"restore" => sqlite3::random::restore_state(),
                _ => {}
            }
            ok_rc(ErrorCode::OK)
        }
        b"frmdir" => {
            let _ = std::fs::remove_dir_all(text(&f, 1));
            ok_rc(ErrorCode::OK)
        }
        b"fdelete" => {
            let _ = std::fs::remove_file(text(&f, 1));
            ok_rc(ErrorCode::OK)
        }
        b"fsize" => {
            let n = std::fs::metadata(text(&f, 1)).map_or(-1, |m| m.len() as i64);
            vec![s("ok"), int(n)]
        }
        b"fcopy" => {
            let rc = i64::from(std::fs::copy(text(&f, 1), text(&f, 2)).is_err());
            vec![s("ok"), int(rc)]
        }
        b"fput" => {
            let rc = i64::from(
                std::fs::write(text(&f, 1), f.get(2).cloned().unwrap_or_default()).is_err(),
            );
            vec![s("ok"), int(rc)]
        }
        b"frename" => vec![
            s("ok"),
            int(i64::from(
                std::fs::rename(text(&f, 1), text(&f, 2)).is_err(),
            )),
        ],
        b"flink" => vec![
            s("ok"),
            int(i64::from(symlink(text(&f, 2), text(&f, 1)).is_err())),
        ],
        b"fmkdir" => vec![
            s("ok"),
            int(i64::from(std::fs::create_dir(text(&f, 1)).is_err())),
        ],
        b"fread" => {
            use std::io::{Read, Seek, SeekFrom};
            let mut data = Vec::new();
            if let Ok(mut file) = std::fs::File::open(text(&f, 1)) {
                let n = num(&f, 3).max(0) as u64;
                if file.seek(SeekFrom::Start(num(&f, 2).max(0) as u64)).is_ok() {
                    let _ = file.take(n).read_to_end(&mut data);
                }
            }
            vec![s("ok"), data]
        }
        b"fwrite" => {
            use std::io::{Seek, SeekFrom, Write};
            let path = text(&f, 1);
            let file = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&path)
                .or_else(|_| {
                    std::fs::OpenOptions::new()
                        .read(true)
                        .write(true)
                        .create(true)
                        .truncate(true)
                        .open(&path)
                });
            let rc = match file {
                Ok(mut file) => {
                    let ok = file.seek(SeekFrom::Start(num(&f, 2).max(0) as u64)).is_ok()
                        && file.write_all(f.get(3).map_or(&[][..], |x| &x[..])).is_ok();
                    i64::from(!ok)
                }
                Err(_) => 1,
            };
            vec![s("ok"), int(rc)]
        }
        b"ftruncate" => {
            let rc = std::fs::OpenOptions::new()
                .write(true)
                .open(text(&f, 1))
                .and_then(|file| file.set_len(num(&f, 2).max(0) as u64))
                .is_err();
            vec![s("ok"), int(i64::from(rc))]
        }
        _ => err_unknown(),
    };
    send(reply);
    Ok(())
}

/// Serve requests until the reply to a call back comes (returned), or the
/// input ends (`None`).
fn serve_until_ret(lent: &mut Lent<'_>) -> Option<Frame> {
    while let Some(f) = recv() {
        if f.is_empty() {
            continue;
        }
        if let Err(r) = handle(f, lent) {
            return Some(r);
        }
    }
    None
}

/// Serve all the requests of `io`.
pub fn serve(io: Box<dyn Io>) {
    // As server.c: "now" is 2026-12-12 12:00:00 UTC, in the UTC time zone.
    sqlite3::os::set_test_current_time(212_663_836_800_000);
    sqlite3::os::set_alt_localtime(Some(sqlite3::os::gmtime));
    sqlite3::os::set_prng_seed(1);
    sqlite3::random::randomness(&mut []);
    IO.with(|x| *x.borrow_mut() = Some(io));
    let mut lent: Lent<'_> = None;
    serve_until_ret(&mut lent);
    // Close what the test left open.
    STATE.with(|st| {
        let mut st = st.borrow_mut();
        let stmts = std::mem::take(&mut st.stmts);
        let dbs = std::mem::take(&mut st.dbs);
        st.open.clear();
        drop(stmts);
        drop(dbs);
    });
    IO.with(|x| *x.borrow_mut() = None);
}

// ---------------------------------------------------------------------------
// Replay
// ---------------------------------------------------------------------------

/// The result of replaying a log: how far it went, and the first
/// difference from C.
#[derive(Debug, Default)]
pub struct ReplayResult {
    /// Frames of the log that were matched.
    pub matched: usize,
    /// Frames in the log.
    pub total: usize,
    /// The first difference: a description.
    pub mismatch: Option<String>,
}

struct ReplayIo {
    entries: Vec<(u8, Frame)>,
    pos: usize,
    mismatch: Option<String>,
    /// The test being run (from the harness's "note" requests).
    test: String,
    /// Path prefixes to map back to the ones recorded.
    paths: Vec<(Vec<u8>, Vec<u8>)>,
    /// Whether the log was cut short: the replay stops at its end.
    truncated: bool,
    /// Set when the replay reached the end of a cut log.
    ended: bool,
}

fn show(f: &Frame) -> String {
    let parts: Vec<String> = f
        .iter()
        .map(|x| {
            let t = String::from_utf8_lossy(x);
            if t.chars().count() > 200 {
                format!("{}...", t.chars().take(200).collect::<String>())
            } else {
                t.into_owned()
            }
        })
        .collect();
    format!("{parts:?}")
}

impl Io for ReplayIo {
    fn recv(&mut self) -> Option<Frame> {
        if self.mismatch.is_some() || self.ended {
            return None;
        }
        match self.entries.get(self.pos) {
            Some((b'<', f)) => {
                self.pos += 1;
                if f.first().map(Vec::as_slice) == Some(b"note") {
                    self.test = text(f, 1);
                }
                Some(f.clone())
            }
            Some((_, f)) => {
                self.mismatch = Some(format!(
                    "in {}: C replied {} where the port replied nothing more",
                    self.test,
                    show(f)
                ));
                None
            }
            None => {
                self.ended = true;
                None
            }
        }
    }

    fn send(&mut self, mut f: Frame) {
        if self.mismatch.is_some() || self.ended {
            return;
        }
        for x in &mut f {
            for (from, to) in &self.paths {
                if !from.is_empty() && x.windows(from.len()).any(|w| w == &from[..]) {
                    let mut out = Vec::with_capacity(x.len());
                    let mut i = 0;
                    while i < x.len() {
                        if x[i..].starts_with(from) {
                            out.extend_from_slice(to);
                            i += from.len();
                        } else {
                            out.push(x[i]);
                            i += 1;
                        }
                    }
                    *x = out;
                }
            }
        }
        match self.entries.get(self.pos) {
            Some((b'>', g)) if *g == f => self.pos += 1,
            Some((b'>', g)) => {
                let req = self.entries[..self.pos]
                    .iter()
                    .rev()
                    .find(|e| e.0 == b'<')
                    .map(|e| show(&e.1))
                    .unwrap_or_default();
                self.mismatch = Some(format!(
                    "in {}: request {}\n  C:    {}\n  port: {}",
                    self.test,
                    req,
                    show(g),
                    show(&f)
                ));
            }
            Some((_, g)) => {
                self.mismatch = Some(format!(
                    "in {}: the port replied {} where C read the request {}",
                    self.test,
                    show(&f),
                    show(g)
                ));
            }
            None if self.truncated => self.ended = true,
            None => {
                self.mismatch = Some(format!(
                    "in {}: the port replied {} past the end of the log",
                    self.test,
                    show(&f)
                ));
            }
        }
    }
}

/// Parse a log: a sequence of `<` or `>` followed by a frame; a `!` marks
/// a log cut short (and is returned as an entry with no frame).
pub fn parse_log(data: &[u8]) -> Vec<(u8, Frame)> {
    let mut v = Vec::new();
    let mut pos = 0;
    while pos < data.len() {
        let dir = data[pos];
        pos += 1;
        if dir == b'!' {
            v.push((dir, Vec::new()));
            break;
        }
        match decode(data, &mut pos) {
            Some(f) => v.push((dir, f)),
            None => break,
        }
    }
    v
}

/// Replay a log in the current directory.  `paths` maps prefixes of the
/// port's replies (the real path of the directory) to the ones recorded.
pub fn replay(log: &[u8], paths: Vec<(Vec<u8>, Vec<u8>)>) -> ReplayResult {
    let mut entries = parse_log(log);
    let truncated = entries.last().is_some_and(|e| e.0 == b'!');
    if truncated {
        entries.pop();
    }
    let total = entries.len();
    let io = Rc::new(RefCell::new(ReplayIo {
        entries,
        pos: 0,
        mismatch: None,
        test: String::from("(setup)"),
        paths,
        truncated,
        ended: false,
    }));
    serve(Box::new(Shared(io.clone())));
    let io = io.borrow();
    let mut mismatch = io.mismatch.clone();
    if mismatch.is_none() && io.pos < total {
        mismatch = Some(format!(
            "in {}: the port stopped where C went on with {}",
            io.test,
            show(&io.entries[io.pos].1)
        ));
    }
    ReplayResult {
        matched: io.pos,
        total,
        mismatch,
    }
}

use std::rc::Rc;

/// An [`Io`] shared with the caller, which reads it afterwards.
struct Shared(Rc<RefCell<ReplayIo>>);

impl Io for Shared {
    fn recv(&mut self) -> Option<Frame> {
        self.0.borrow_mut().recv()
    }
    fn send(&mut self, f: Frame) {
        self.0.borrow_mut().send(f);
    }
}

/// Replay the log of test `name` in `/tmp/sqlite-tcltest/<name>` (where it
/// was recorded), made afresh.
pub fn replay_in_dir(name: &str, log: &[u8]) -> ReplayResult {
    let dir = format!("/tmp/sqlite-tcltest/{name}");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("make the test directory");
    let old = std::env::current_dir().ok();
    std::env::set_current_dir(&dir).expect("enter the test directory");
    let mut paths = Vec::new();
    if let Ok(real) = std::fs::canonicalize(&dir) {
        let real = real.to_string_lossy().into_owned();
        if real != dir {
            paths.push((real.into_bytes(), dir.clone().into_bytes()));
        }
    }
    let r = replay(log, paths);
    if let Some(o) = old {
        let _ = std::env::set_current_dir(o);
    }
    let _ = std::fs::remove_dir_all(&dir);
    r
}

/// Make symbolic link `link` pointing at `target`.
#[cfg(unix)]
fn symlink(target: String, link: String) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

/// Make symbolic link `link` pointing at `target` (unsupported here).
#[cfg(not(unix))]
fn symlink(_target: String, _link: String) -> std::io::Result<()> {
    Err(std::io::ErrorKind::Unsupported.into())
}
