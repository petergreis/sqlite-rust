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

mod cksumvfs;
mod crash;
mod devsym;
mod echo;
mod ext;
mod fsmod;
mod fts5;
mod hooks;
pub mod inflate;
mod intarray;
mod md5;
mod multiplex;
mod quota;
mod rtreedoc;
mod rtreegeom;
mod schemamod;
mod superlock;
mod tclvar;
mod tclvt;
mod test1func;
mod testfunc;
mod tvfs;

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
    /// Connections closed with `sqlite3_close_v2` while statements were
    /// left: they live on, under handles from [`ZOMBIE_BASE`] up that the
    /// caller never sees, until the last statement is finalized.
    zombies: std::collections::HashMap<usize, Option<Connection>>,
    next_zombie: usize,
    /// Connections being closed: their changes, total changes and last
    /// rowid, for `sqlite3_errcode` and friends called back meanwhile
    /// (which C answers with SQLITE_MISUSE, the handle being half gone).
    closing: std::collections::HashMap<usize, (i64, i64, i64)>,
    /// `sqlite3_shutdown` was called and `sqlite3_initialize` not since
    /// (`!sqlite3GlobalConfig.isInit`): only now may `sqlite3_config` run.
    shut_down: bool,
    /// Incremental blob handles (from 1), with their connection's handle.
    blobs: Vec<Option<(usize, sqlite3::vdbe::blob::Blob)>>,
    /// Handles of opens that failed but were kept (`sqlite3_open` gives a
    /// connection even then): the error code and message.
    failed: std::collections::HashMap<usize, (ErrorCode, Vec<u8>, i32)>,
    /// Each connection's interrupt flag, which can be reached while the
    /// connection is lent to a callback (sqlite3_interrupt).
    interrupts: std::collections::HashMap<usize, sqlite3::connection::InterruptHandle>,
    /// autoinstall_test_functions was called (sqlite3_auto_extension).
    autoinstall: bool,
    /// sqlite3_multiplex_initialize installed multiplex_control() as an
    /// auto-extension (after the test functions if those came first).
    mpx_autoext: bool,
    /// sqlite3_register_cksumvfs installed verify_checksum() as an
    /// auto-extension.
    cksum_autoext: bool,
    /// Backups (sqlite3_backup) by id: the destination and source
    /// connections' handles and the backup.
    backups: Vec<Option<(usize, usize, sqlite3::backup::Backup)>>,
    /// sqlite3demo_superlock locks (from 1).
    superlocks: Vec<Option<superlock::Superlock>>,
    /// quota_FILE handles (from 1).
    quota_files: Vec<Option<quota::QuotaFile>>,
    /// sqlite3_intarray_create arrays (from 1).
    intarrays: Vec<intarray::IntArray>,
}

/// The first handle of a zombie connection.
const ZOMBIE_BASE: usize = 1 << 30;

/// The test VFSes ("testvfs"), by name: the VFS and its registration.
type TvfsMap = std::collections::HashMap<
    String,
    (
        std::sync::Arc<tvfs::TestVfs>,
        std::sync::Arc<dyn sqlite3::os::Vfs>,
    ),
>;

thread_local! {
    /// vfs_unregister_all's saved VFSes.
    static SAVED_VFS: RefCell<Vec<Arc<dyn sqlite3::os::Vfs>>> = const { RefCell::new(Vec::new()) };
}

/// `btree_varint_test` (test3.c): the error, or empty.
fn varint_test(start: u32, mult: u32, count: u32, incr: u32) -> Vec<u8> {
    use sqlite3::util::varint::{get_varint, get_varint32, put_varint};
    let mut v = u64::from(start).wrapping_mul(u64::from(mult));
    let mut buf = [0u8; 100];
    for _ in 0..count as i32 {
        let n1 = put_varint(&mut buf, v);
        if !(1..=9).contains(&n1) {
            return format!("putVarint returned {n1} - should be between 1 and 9").into_bytes();
        }
        let (out, n2) = get_varint(&buf);
        if n1 != n2 {
            return format!("putVarint returned {n1} and getVarint returned {n2}").into_bytes();
        }
        if v != out {
            return format!("Wrote 0x{v:016x} and got back 0x{out:016x}").into_bytes();
        }
        if v & 0xffff_ffff == v {
            let (out32, n2) = get_varint32(&buf);
            if n1 != n2 {
                return format!("putVarint returned {n1} and GetVarint32 returned {n2}")
                    .into_bytes();
            }
            if v != u64::from(out32) {
                return format!(
                    "Wrote 0x{v:016x} and got back 0x{:016x} from GetVarint32",
                    out32
                )
                .into_bytes();
            }
        }
        v = v.wrapping_add(u64::from(incr));
    }
    Vec::new()
}

thread_local! {
    /// test1.c's `zNeededCollation`.
    static NEEDED: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

thread_local! {
    static TVFS: RefCell<TvfsMap> = RefCell::new(TvfsMap::new());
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

/// A tagged text or blob, or `n` for none.
/// The length of UTF-16 text up to its first U+0000 (as test1.c counts).
fn u16_len(z: &[u8]) -> usize {
    z.chunks_exact(2)
        .position(|u| u == [0, 0])
        .map_or(z.len() & !1, |k| k * 2)
}

/// test1.c's `test_stmt_utf16`: the text up to its first U+0000, and that
/// U+0000; "n" for none.
fn u16z(v: Option<Vec<u8>>) -> Vec<u8> {
    match v {
        None => b"n".to_vec(),
        Some(z) => {
            let mut out = vec![b'b'];
            out.extend_from_slice(&z[..u16_len(&z)]);
            out.extend_from_slice(&[0, 0]);
            out
        }
    }
}

/// UTF-8 text as native UTF-16.
fn to_utf16(z: &[u8]) -> Vec<u8> {
    sqlite3::utf::translate(
        z,
        sqlite3::utf::Encoding::Utf8,
        sqlite3::utf::Encoding::UTF16_NATIVE,
    )
}

fn tagged(tag: u8, v: Option<Vec<u8>>) -> Vec<u8> {
    match v {
        None => b"n".to_vec(),
        Some(v) => {
            let mut out = vec![tag];
            out.extend_from_slice(&v);
            out
        }
    }
}

/// A real value as the protocol sends it.
fn real(d: f64) -> Vec<u8> {
    let mut v = b"r".to_vec();
    v.extend_from_slice(&d.to_ne_bytes());
    v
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
/// The reply to a prepare: "ok", the statement's handle (0 for none), the
/// tail, and the statement's parameter and column names.
fn prep_reply(h: usize, st: Option<Statement>, tail: Vec<u8>) -> Vec<Vec<u8>> {
    let Some(st) = st else {
        return vec![s("ok"), int(0), tail];
    };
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

fn with_db<R>(h: usize, lent: &mut Lent<'_>, f: impl FnOnce(&mut Connection) -> R) -> Option<R> {
    if let Some((lh, db)) = lent {
        if *lh == h {
            return Some(f(db));
        }
    }
    if h >= ZOMBIE_BASE {
        let mut db = STATE.with(|st| st.borrow_mut().zombies.get_mut(&h).and_then(Option::take))?;
        let r = f(&mut db);
        STATE.with(|st| st.borrow_mut().zombies.insert(h, Some(db)));
        return Some(r);
    }
    let mut db = STATE.with(|st| st.borrow_mut().dbs.get_mut(h).and_then(Option::take))?;
    let r = f(&mut db);
    STATE.with(|st| st.borrow_mut().dbs[h] = Some(db));
    Some(r)
}

/// Run `f` on connections `h1` and `h2` (distinct).
fn with_two_dbs<R>(
    h1: usize,
    h2: usize,
    lent: &mut Lent<'_>,
    f: impl FnOnce(&mut Connection, &mut Connection) -> R,
) -> Option<R> {
    if let Some((lh, ldb)) = lent {
        let lh = *lh;
        if lh == h1 {
            return with_db(h2, &mut None, |d2| f(ldb, d2));
        }
        if lh == h2 {
            return with_db(h1, &mut None, |d1| f(d1, ldb));
        }
    }
    with_db(h1, &mut None, |d1| with_db(h2, &mut None, |d2| f(d1, d2))).flatten()
}

/// Open a connection the way the C library does for the harness itself
/// (tclsqlite's backup and restore), with the auto-extensions.
pub(crate) fn open_aux(file: &str, flags: u32) -> Result<Connection, (ErrorCode, String)> {
    let mut db = Connection::open_v2(file, OpenFlags(flags), None)?;
    let _ = sqlite3::ext::fts3::init(&mut db);
    let _ = sqlite3::ext::fts5::init_with(&mut db, true);
    sqlite3::ext::rtree::init(&mut db);
    sqlite3::ext::rtree::geopoly::init(&mut db);
    if STATE.with(|st| st.borrow().autoinstall) {
        testfunc::register(&mut db);
        md5::register(&mut db);
    }
    if STATE.with(|st| st.borrow().mpx_autoext) {
        multiplex::register(&mut db);
    }
    if STATE.with(|st| st.borrow().cksum_autoext) {
        cksumvfs::register_func(&mut db);
    }
    Ok(db)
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

/// The requests on a quota_FILE handle (the file is out of the state
/// while it runs: a write may call back into TCL).
fn quota_file_request(c: &[u8], f: &Frame) -> Frame {
    let h = usize::try_from(num(f, 1)).unwrap_or(0);
    let qf = STATE.with(|st| {
        st.borrow_mut()
            .quota_files
            .get_mut(h)
            .and_then(Option::take)
    });
    let Some(mut qf) = qf else {
        // (A handle not open: the C code would crash.)
        return vec![s("ok"), int(-1)];
    };
    let size = || usize::try_from(num(f, 2)).unwrap_or(0);
    let r = match c {
        b"quotafread" => vec![
            s("ok"),
            qf.fread(size(), usize::try_from(num(f, 3)).unwrap_or(0)),
        ],
        b"quotafwrite" => {
            let buf = f.get(4).map_or(&[][..], |x| &x[..]);
            vec![
                s("ok"),
                int(qf.fwrite(buf, size(), usize::try_from(num(f, 3)).unwrap_or(0)) as i64),
            ]
        }
        b"quotafclose" => return vec![s("ok"), int(i64::from(qf.fclose()))],
        b"quotafflush" => vec![s("ok"), int(i64::from(qf.fflush(num(f, 2) != 0)))],
        b"quotafseek" => vec![
            s("ok"),
            int(i64::from(qf.fseek(num(f, 2), num(f, 3) as i32))),
        ],
        b"quotarewind" => {
            qf.rewind();
            vec![s("ok")]
        }
        b"quotaftell" => vec![s("ok"), int(qf.ftell())],
        b"quotaferror" => vec![s("ok"), int(i64::from(qf.ferror()))],
        b"quotaftruncate" => vec![s("ok"), int(i64::from(qf.ftruncate(num(f, 2))))],
        b"quotafsize" => vec![s("ok"), int(qf.file_size())],
        b"quotatruesize" => vec![s("ok"), int(qf.truesize())],
        b"quotaavail" => vec![s("ok"), int(qf.available())],
        _ => err_unknown(),
    };
    STATE.with(|st| {
        if let Some(slot) = st.borrow_mut().quota_files.get_mut(h) {
            *slot = Some(qf);
        }
    });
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
/// A collation calling TCL for text in `enc` (`SQLITE_UTF8`,
/// `SQLITE_UTF16LE` or `SQLITE_UTF16BE`): the texts go as UTF-8.
fn tcl_coll(id: i64, enc: u32) -> sqlite3::vdbe::mem::CollFn {
    let e = match enc {
        2 => Some(Encoding::Utf16le),
        3 => Some(Encoding::Utf16be),
        _ => None,
    };
    Box::new(move |a: &[u8], b: &[u8]| match e {
        Some(e) => tcl_cmp(
            id,
            &sqlite3::utf::translate(&a[..a.len() & !1], e, Encoding::Utf8),
            &sqlite3::utf::translate(&b[..b.len() & !1], e, Encoding::Utf8),
        ),
        None => tcl_cmp(id, a, b),
    })
}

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

/// A destructor calling TCL (`sqlite3_create_function_v2` and
/// `sqlite3_create_collation_v2` of test1.c): when SQLite releases what
/// holds it, [::harness_destroy ID] runs the script kept for ID.
struct TclDestroy(i64);

impl Drop for TclDestroy {
    fn drop(&mut self) {
        if self.0 != 0 {
            send(vec![
                s("tcl"),
                s("call"),
                s("::harness_destroy"),
                int(self.0),
            ]);
            let mut lent: Lent<'_> = None;
            let _ = serve_until_ret(&mut lent);
        }
    }
}

/// The aggregate of `sqlite3_create_function_v2` with `-step` and
/// `-final`: does nothing.
struct Cf2Agg(#[allow(dead_code)] TclDestroy);

impl sqlite3::vdbe::func::AggregateFunction for Cf2Agg {
    fn step(&self, _: &mut sqlite3::vdbe::func::FuncContext<'_>, _: &mut [Mem]) {}
    fn finalize(&self, _: &mut sqlite3::vdbe::func::FuncContext<'_>) {}
}

/// An OS error logged by the Unix VFS, "os_unix: (ERRNO) FUNC(PATH) -
/// TEXT", as only "os_unix: FUNC(PATH)" (the C server cuts its messages
/// the same way: the errno and the text depend on the system).
fn os_log_message(msg: &[u8]) -> Vec<u8> {
    let Some(rest) = msg.strip_prefix(b"os_unix: (") else {
        return msg.to_vec();
    };
    let Some(i) = rest.windows(2).position(|w| w == b") ") else {
        return msg.to_vec();
    };
    let z = &rest[i + 2..];
    let n = z
        .windows(4)
        .position(|w| w == b") - ")
        .map_or(z.len(), |e| e + 1);
    let mut out = b"os_unix: ".to_vec();
    out.extend_from_slice(&z[..n]);
    out
}

/// The TCL authorizer: "auth ID CODE A1 A2 A3 A4" (NULL as ""), and the
/// code it answers.
fn tcl_auth(id: i64, code: i32, a: [Option<&str>; 4]) -> i32 {
    let mut f = vec![s("auth"), int(id), int(i64::from(code))];
    for x in a {
        f.push(tagged(b't', Some(x.unwrap_or("").as_bytes().to_vec())));
    }
    send(f);
    let mut lent: Lent<'_> = None;
    match serve_until_ret(&mut lent) {
        Some(r) if r.first().map(Vec::as_slice) == Some(b"ret") && r.len() > 1 => {
            std::str::from_utf8(&r[1][1.min(r[1].len())..])
                .ok()
                .and_then(|x| x.parse().ok())
                .unwrap_or(999)
        }
        _ => 999,
    }
}

/// A free connection handle (the lowest, as the C server picks), marked
/// open.
fn new_handle(st: &mut State) -> usize {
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
    st.open[h] = true;
    h
}

/// Handle one request.  `None` for a "ret" or "reterr" (the reply to a
/// call back), which is returned in `Err`.
fn handle(f: Frame, lent: &mut Lent<'_>) -> Result<(), Frame> {
    let cmd = f.first().cloned().unwrap_or_default();
    let reply: Frame = match &cmd[..] {
        b"ret" | b"reterr" => return Err(f),
        c if c != b"crashchild" && crash::stopped() => vec![s("dead")],
        b"open" => {
            initialize(); // (sqlite3_open_v2 calls sqlite3_initialize.)
            let flags = num(&f, 2) as u32;
            let vfs = text(&f, 3);
            let opened = if f.len() > 5 && num(&f, 5) == 1 {
                // open16: the name is UTF-16.
                let z = f.get(1).cloned().unwrap_or_default();
                let name = sqlite3::utf::utf16_to_8(&z, sqlite3::utf::Encoding::UTF16_NATIVE);
                Connection::open16(&String::from_utf8_lossy(&name))
            } else {
                Connection::open_v2(
                    &text(&f, 1),
                    OpenFlags(flags),
                    (!vfs.is_empty()).then_some(vfs.as_str()),
                )
            };
            match opened {
                Ok(mut db) => STATE.with(|st| {
                    // The extensions C has built in (sqlite3BuiltinExtensions):
                    // FTS3 (with the interfaces of a test build), and FTS5
                    // with its debugging functions (SQLITE_FTS5_DEBUG).
                    let _ = sqlite3::ext::fts3::init(&mut db);
                    let _ = sqlite3::ext::fts5::init_with(&mut db, true);
                    sqlite3::ext::rtree::init(&mut db);
                    sqlite3::ext::rtree::geopoly::init(&mut db);
                    sqlite3::sql::dbpage::register(&mut db);
                    sqlite3::sql::dbstat::register(&mut db);
                    sqlite3::sql::bytecode_vtab::register(&mut db);
                    // The auto-extension (autoinstall_test_functions).
                    if st.borrow().autoinstall {
                        testfunc::register(&mut db);
                        md5::register(&mut db);
                    }
                    if st.borrow().mpx_autoext {
                        multiplex::register(&mut db);
                    }
                    if st.borrow().cksum_autoext {
                        cksumvfs::register_func(&mut db);
                    }
                    let mut st = st.borrow_mut();
                    let h = new_handle(&mut st);
                    st.interrupts.insert(h, db.interrupt.clone());
                    st.dbs[h] = Some(db);
                    vec![s("ok"), int(h as i64)]
                }),
                Err((rc, msg)) => {
                    // sqlite3_open_v2 returns the primary code unless the
                    // flags ask for extended ones (SQLITE_OPEN_EXRESCODE).
                    let mask = if flags & 0x0200_0000 != 0 { !0 } else { 0xff };
                    let mut out = vec![
                        s("err"),
                        int(i64::from(rc.0 & mask)),
                        msg.clone().into_bytes(),
                    ];
                    if num(&f, 4) == 1 {
                        // Kept (sqlite3_open): a handle that only reports
                        // the error, until it is closed.
                        let h = STATE.with(|st| {
                            let mut st = st.borrow_mut();
                            let h = new_handle(&mut st);
                            // (sqlite3SystemError: the VFS's last error.)
                            let errno = sqlite3::os::vfs_find(None).map_or(0, |v| {
                                if rc.0 & 0xff == 14 || rc.0 & 0xff == 10 {
                                    v.get_last_error()
                                } else {
                                    0
                                }
                            });
                            st.failed.insert(h, (rc, msg.into_bytes(), errno));
                            h
                        });
                        out.push(int(h as i64));
                    }
                    out
                }
            }
        }
        b"close" if STATE.with(|st| st.borrow().failed.contains_key(&(num(&f, 1) as usize))) => {
            STATE.with(|st| {
                let mut st = st.borrow_mut();
                let h = num(&f, 1) as usize;
                st.failed.remove(&h);
                st.open[h] = false;
            });
            ok_rc(ErrorCode::OK)
        }
        b"dbapi" if STATE.with(|st| st.borrow().failed.contains_key(&(num(&f, 1) as usize))) => {
            // A connection that failed to open has no databases.
            let (_, msg, errno) =
                STATE.with(|st| st.borrow().failed[&(num(&f, 1) as usize)].clone());
            let v = match &f.get(2).cloned().unwrap_or_default()[..] {
                b"filename" => tagged(b'n', None),
                b"system_errno" => int(i64::from(errno)),
                b"is_interrupted" | b"interrupt" => int(0),
                b"errmsg16" => to_utf16(&msg),
                b"readonly" | b"error_offset" => int(-1),
                b"txn_state" | b"cacheflush" => int(0),
                _ => int(-1),
            };
            vec![s("ok"), v]
        }
        b"dbinfo" if STATE.with(|st| st.borrow().failed.contains_key(&(num(&f, 1) as usize))) => {
            let (rc, msg, _) = STATE.with(|st| st.borrow().failed[&(num(&f, 1) as usize)].clone());
            vec![
                s("ok"),
                int(i64::from(rc.0 & 0xff)),
                int(i64::from(rc.0)),
                msg,
                int(0),
                int(0),
                int(0),
                int(1),
            ]
        }
        b"close" => {
            let h = num(&f, 1) as usize;
            let v2 = num(&f, 2) == 2;
            let busy = STATE.with(|st| {
                let st = st.borrow();
                st.stmts.iter().flatten().any(|e| e.0 == h)
                    || st.blobs.iter().flatten().any(|e| e.0 == h)
            });
            if busy && v2 {
                // sqlite3_close_v2: a zombie until its statements are gone.
                STATE.with(|st| {
                    let mut st = st.borrow_mut();
                    let z = ZOMBIE_BASE + st.next_zombie;
                    st.next_zombie += 1;
                    let db = st.dbs.get_mut(h).and_then(Option::take);
                    st.zombies.insert(z, db);
                    st.open[h] = false;
                    for e in st.stmts.iter_mut().flatten() {
                        if e.0 == h {
                            e.0 = z;
                        }
                    }
                    for e in st.blobs.iter_mut().flatten() {
                        if e.0 == h {
                            e.0 = z;
                        }
                    }
                });
                ok_rc(ErrorCode::OK)
            } else if busy {
                ok_rc(ErrorCode::BUSY)
            } else {
                let db = STATE.with(|st| {
                    let mut st = st.borrow_mut();
                    if h < st.open.len() {
                        st.open[h] = false;
                    }
                    let db = st.dbs.get_mut(h).and_then(Option::take);
                    if let Some(d) = &db {
                        st.closing
                            .insert(h, (d.changes(), d.total_changes(), d.last_insert_rowid()));
                    }
                    db
                });
                let rc = db.map_or(ErrorCode::OK, Connection::close);
                STATE.with(|st| {
                    let mut st = st.borrow_mut();
                    st.closing.remove(&h);
                    st.interrupts.remove(&h);
                });
                ok_rc(rc)
            }
        }
        b"prepare" => {
            let h = num(&f, 1) as usize;
            let sql = f.get(2).cloned().unwrap_or_default();
            let ver = if f.len() > 3 { num(&f, 3) } else { 2 };
            let pflags = num(&f, 4) as u8;
            let r = with_db(h, lent, |db| {
                match match ver {
                    1 => db.prepare_legacy(&sql),
                    3 => db.prepare_v3(&sql, pflags),
                    _ => db.prepare_v2(&sql),
                } {
                    Ok((st, tail)) => Ok((st, tail.to_vec())),
                    Err(rc) => Err((rc, db.errmsg())),
                }
            });
            match r {
                // sqlite3_prepare(NULL, ...): SQLITE_MISUSE, and
                // sqlite3_errmsg(NULL) is "out of memory".
                None => vec![s("err"), int(21), s("out of memory")],
                Some(Err((rc, msg))) => vec![s("err"), int(i64::from(rc.0)), msg],
                Some(Ok((st, tail))) => prep_reply(h, st, tail),
            }
        }
        b"prepare16" => {
            // test1.c's test_prepare16: the tail is the rest of the
            // argument from where the statement ended.
            let h = num(&f, 1) as usize;
            let sql = f.get(2).cloned().unwrap_or_default();
            let n_byte = num(&f, 3);
            let ver = num(&f, 4);
            // sqlite3Prepare16: a length is rounded up to an even number
            // of bytes (and the text ends at its first U+0000 anyway).
            let n = if n_byte < 0 {
                sql.len()
            } else {
                ((n_byte as usize + 1) & !1).min(sql.len())
            };
            let r = with_db(h, lent, |db| {
                match if ver == 1 {
                    db.prepare16_legacy(&sql[..n])
                } else {
                    db.prepare16_v2(&sql[..n])
                } {
                    Ok((st, off)) => Ok((st, sql[off..].to_vec())),
                    Err(rc) => Err((rc, db.errmsg())),
                }
            });
            match r {
                None => vec![s("err"), int(21), s("out of memory")],
                Some(Err((rc, msg))) => vec![s("err"), int(i64::from(rc.0)), msg],
                Some(Ok((st, tail))) => prep_reply(h, st, tail),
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
                    Some(b'Z') => st.bind_zeroblob64(
                        db,
                        i,
                        std::str::from_utf8(p)
                            .ok()
                            .and_then(|x| x.parse().ok())
                            .unwrap_or(0),
                    ),
                    Some(b'u') => st.bind_text16(db, i, p),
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
        b"col" => {
            let h = num(&f, 1) as usize;
            let i = num(&f, 2) as i32;
            let kind = f.get(3).cloned().unwrap_or_default();
            let r = with_stmt(h, lent, |st, db| {
                let v = match &kind[..] {
                    b"type" => int(i64::from(st.column_type(db, i))),
                    b"int" => int(i64::from(st.column_int(db, i))),
                    b"int64" => int(st.column_int64(db, i)),
                    b"double" => real(st.column_double(db, i)),
                    b"bytes" => int(i64::from(st.column_bytes(db, i))),
                    b"bytes16" => int(i64::from(st.column_bytes16(db, i))),
                    b"text" => tagged(b't', st.column_text(db, i)),
                    b"blob" => {
                        // As test_column_blob: the size first, then the blob.
                        let n = st.column_bytes(db, i).max(0) as usize;
                        let mut b = st.column_blob(db, i).unwrap_or_default();
                        b.truncate(n);
                        tagged(b'b', Some(b))
                    }
                    b"name" => tagged(b't', st.column_name(i)),
                    b"decltype" => tagged(b't', st.column_decltype(i)),
                    b"count" => int(i64::from(st.column_count())),
                    b"data_count" => int(i64::from(st.data_count())),
                    b"text16" => u16z(st.column_text16(db, i)),
                    b"name16" => u16z(st.column_name16(i)),
                    b"decltype16" => u16z(st.column_decltype16(i)),
                    b"expired" => int(i64::from(st.expired(db))),
                    b"readonly" => int(i64::from(st.readonly())),
                    b"busy" => int(i64::from(st.busy())),
                    b"isexplain" => int(i64::from(st.isexplain())),
                    _ => s("n"),
                };
                vec![s("ok"), v]
            });
            // What the C API gives for a null statement.
            r.unwrap_or_else(|| {
                let v = match &kind[..] {
                    b"type" => int(5),
                    b"double" => real(0.0),
                    b"blob" => s("b"),
                    b"text" | b"name" | b"decltype" | b"text16" | b"name16" | b"decltype16" => {
                        s("n")
                    }
                    b"int" | b"int64" | b"bytes" | b"bytes16" | b"count" | b"data_count" => int(0),
                    b"expired" => int(1),
                    // (sqlite3_stmt_readonly(NULL) is true.)
                    b"readonly" => int(1),
                    b"busy" | b"isexplain" => int(0),
                    _ => s("n"),
                };
                vec![s("ok"), v]
            })
        }
        b"bparam" => {
            let h = num(&f, 1) as usize;
            let kind = f.get(2).cloned().unwrap_or_default();
            let arg = f.get(3).cloned().unwrap_or_default();
            let r = with_stmt(h, lent, |st, _db| {
                let v = match &kind[..] {
                    b"count" => int(i64::from(st.bind_parameter_count())),
                    b"name" => tagged(
                        b't',
                        st.bind_parameter_name(num(&f, 3) as i32)
                            .map(<[u8]>::to_vec),
                    ),
                    _ => int(i64::from(st.bind_parameter_index(&arg))),
                };
                vec![s("ok"), v]
            });
            // A null statement has no parameters.
            r.unwrap_or_else(|| vec![s("ok"), if kind == b"name" { s("n") } else { int(0) }])
        }
        b"exec" => {
            let h = num(&f, 1) as usize;
            let sql = f.get(2).cloned().unwrap_or_default();
            let r = with_db(h, lent, |db| {
                let mut out = vec![s("ok"), int(0), s("n")];
                let mut cb = |row: &[Option<Vec<u8>>], names: &[Vec<u8>]| {
                    if out.len() == 3 {
                        out.push(int(names.len() as i64));
                        out.extend(names.iter().map(|n| tagged(b't', Some(n.clone()))));
                    }
                    out.extend(row.iter().map(|v| tagged(b't', v.clone())));
                    true
                };
                let r = db.exec(&sql, Some(&mut cb));
                if let Err((rc, msg)) = r {
                    out[1] = int(i64::from(rc.0));
                    out[2] = tagged(b't', Some(msg));
                }
                out
            });
            r.unwrap_or_else(err_unknown)
        }
        b"dbapi"
            if matches!(
                &f.get(2).cloned().unwrap_or_default()[..],
                b"interrupt" | b"is_interrupted"
            ) && STATE
                .with(|st| st.borrow().interrupts.contains_key(&(num(&f, 1) as usize))) =>
        {
            // (Even while the connection is lent out, as C's pointer is.)
            let h = num(&f, 1) as usize;
            let ih = STATE.with(|st| st.borrow().interrupts[&h].clone());
            if f[2] == b"interrupt" {
                ih.interrupt();
                vec![s("ok"), int(0)]
            } else {
                vec![s("ok"), int(i64::from(ih.is_interrupted()))]
            }
        }
        b"dbapi" => {
            let h = num(&f, 1) as usize;
            let kind = f.get(2).cloned().unwrap_or_default();
            let arg = Some(text(&f, 3)).filter(|a| !a.is_empty());
            let r = with_db(h, lent, |db| {
                let name = arg.as_deref().unwrap_or("main");
                let v = match &kind[..] {
                    b"txn_state" => int(i64::from(db.txn_state(arg.as_deref()))),
                    b"filename" => tagged(b't', db.db_filename(Some(name))),
                    b"readonly" => int(i64::from(db.db_readonly(Some(name)))),
                    b"cacheflush" => int(i64::from(db.db_cacheflush().0)),
                    b"error_offset" => int(i64::from(db.error_offset())),
                    b"system_errno" => int(i64::from(db.sys_errno)),
                    b"ndb" => int(db.dbs.len() as i64),
                    b"interrupt" => {
                        db.interrupt.interrupt();
                        int(0)
                    }
                    b"is_interrupted" => int(i64::from(db.interrupt.is_interrupted())),
                    b"wal_autocheckpoint" => {
                        db.wal_autocheckpoint(arg.as_deref().map_or(0, |a| a.parse().unwrap_or(0)));
                        int(0)
                    }
                    b"errmsg16" => {
                        let z = db.errmsg16();
                        z[..u16_len(&z)].to_vec()
                    }
                    _ => int(-1),
                };
                vec![s("ok"), v]
            });
            r.unwrap_or_else(|| match &kind[..] {
                // What C gives for a connection that is closed or NULL.
                b"errmsg16" => vec![s("ok"), to_utf16(b"out of memory")],
                b"system_errno" | b"is_interrupted" => vec![s("ok"), int(0)],
                _ => err_unknown(),
            })
        }
        b"reset" => {
            // sqlite3_reset(NULL) is SQLITE_OK.
            let h = num(&f, 1) as usize;
            ok_rc(with_stmt(h, lent, |st, db| st.reset(db)).unwrap_or(ErrorCode::OK))
        }
        b"authorizer" => {
            let h = num(&f, 1) as usize;
            let id = num(&f, 2);
            with_db(h, lent, |db| {
                db.set_authorizer((id != 0).then(|| {
                    Box::new(
                        move |code: i32,
                              a1: Option<&str>,
                              a2: Option<&str>,
                              a3: Option<&str>,
                              a4: Option<&str>| {
                            tcl_auth(id, code, [a1, a2, a3, a4])
                        },
                    ) as Box<sqlite3::sql::auth::AuthFn>
                }));
            });
            ok_rc(ErrorCode::OK)
        }
        b"tvfs_new" => {
            // tvfs_new NAME NOSHM FULLSHM DEFAULT IVERSION MXPATHNAME SZOSFILE
            let name = text(&f, 1);
            if let Some((_, old)) = TVFS.with(|t| t.borrow_mut().remove(&name)) {
                sqlite3::os::vfs_unregister(&old);
            }
            let (t, v) = tvfs::TestVfs::create(
                &name,
                num(&f, 2) != 0,
                num(&f, 3) != 0,
                num(&f, 4) != 0,
                num(&f, 5) as i32,
                num(&f, 6) as i32,
            );
            TVFS.with(|m| m.borrow_mut().insert(name, (t, v)));
            vec![s("ok"), Vec::new()]
        }
        b"fsmod" => {
            let h = num(&f, 1) as usize;
            with_db(h, lent, |db| {
                db.create_module("fs", Some(Arc::new(fsmod::FsModule)));
                db.create_module("fsdir", Some(Arc::new(fsmod::FsdirModule)));
                db.create_module("fstree", Some(Arc::new(fsmod::FstreeModule)));
            });
            ok_rc(ErrorCode::OK)
        }
        b"schemamod" => {
            let h = num(&f, 1) as usize;
            let m = Arc::new(schemamod::SchemaModule);
            ok_rc(
                with_db(h, lent, |db| db.create_module("schema", Some(m)))
                    .unwrap_or(ErrorCode::MISUSE),
            )
        }
        b"tclvarmod" => {
            let h = num(&f, 1) as usize;
            let m = Arc::new(tclvar::TclvarModule { h });
            ok_rc(
                with_db(h, lent, |db| db.create_module("tclvar", Some(m)))
                    .unwrap_or(ErrorCode::MISUSE),
            )
        }
        b"tclmod" => {
            let h = num(&f, 1) as usize;
            let default = f.get(2).cloned();
            let m = Arc::new(tclvt::TclModule { h, default });
            match with_db(h, lent, |db| db.create_module("tcl", Some(m))) {
                Some(rc) => ok_rc(rc),
                None => ok_rc(ErrorCode::MISUSE),
            }
        }
        b"bestindex" => vec![s("err"), int(1), s("harness: no xBestIndex running")],
        b"autoinstall" => {
            STATE.with(|st| st.borrow_mut().autoinstall = true);
            ok_rc(ErrorCode::OK)
        }
        b"resetautoext" => {
            STATE.with(|st| {
                let mut st = st.borrow_mut();
                st.autoinstall = false;
                st.mpx_autoext = false;
                st.cksum_autoext = false;
            });
            ok_rc(ErrorCode::OK)
        }
        b"hook" => {
            let h = num(&f, 1) as usize;
            let kind = f.get(2).cloned().unwrap_or_default();
            with_db(h, lent, |db| hooks::request(db, h, &kind, &f));
            ok_rc(ErrorCode::OK)
        }
        b"bk_init" => {
            let (hd, hs) = (num(&f, 1) as usize, num(&f, 3) as usize);
            let (dn, sn) = (text(&f, 2), text(&f, 4));
            let b = if hd == hs {
                with_db(hd, lent, |db| {
                    db.error_with_msg(ErrorCode::ERROR, b"source and destination must be distinct");
                });
                None
            } else {
                with_two_dbs(hd, hs, lent, |d, sdb| {
                    sqlite3::backup::Backup::init(d, &dn, sdb, &sn)
                })
                .flatten()
            };
            match b {
                Some(b) => STATE.with(|st| {
                    let mut st = st.borrow_mut();
                    if st.backups.is_empty() {
                        st.backups.push(None);
                    }
                    st.backups.push(Some((hd, hs, b)));
                    vec![s("ok"), int(st.backups.len() as i64 - 1)]
                }),
                None => vec![s("err")],
            }
        }
        b"bk" => {
            let id = num(&f, 1) as usize;
            let sub = f.get(2).cloned().unwrap_or_default();
            let Some((hd, hs, mut b)) =
                STATE.with(|st| st.borrow_mut().backups.get_mut(id).and_then(Option::take))
            else {
                send(vec![s("err")]);
                return Ok(());
            };
            let r = match &sub[..] {
                b"step" => {
                    let n = num(&f, 3) as i32;
                    with_two_dbs(hd, hs, lent, |d, sdb| b.step(d, sdb, n).0).unwrap_or(21)
                }
                b"finish" => {
                    let r = with_two_dbs(hd, hs, lent, |d, sdb| b.finish(d, sdb).0).unwrap_or(21);
                    send(vec![s("ok"), int(i64::from(r))]);
                    return Ok(());
                }
                b"remaining" => b.remaining(),
                _ => b.pagecount(),
            };
            STATE.with(|st| st.borrow_mut().backups[id] = Some((hd, hs, b)));
            vec![s("ok"), int(i64::from(r))]
        }
        b"serialize" => {
            let h = num(&f, 1) as usize;
            let schema = text(&f, 2);
            let (data, _) =
                with_db(h, lent, |db| db.serialize(Some(&schema), 0)).unwrap_or((None, -1));
            vec![s("ok"), data.unwrap_or_default()]
        }
        b"deserialize" => {
            let h = num(&f, 1) as usize;
            let schema = text(&f, 2);
            let data = f.get(3).cloned().unwrap_or_default();
            let mx = num(&f, 4);
            let ro = num(&f, 5) != 0;
            // SQLITE_DESERIALIZE_FREEONCLOSE | READONLY or RESIZEABLE
            let flags = if ro { 1 | 4 } else { 1 | 2 };
            let rc = with_db(h, lent, |db| {
                let z = (!schema.is_empty()).then_some(schema.as_str());
                let len = data.len() as i64;
                let rc = db.deserialize(z, data, len, flags);
                if mx > 0 {
                    let i = sqlite3::sql::build::find_db_name(db, z.unwrap_or("main").as_bytes());
                    if let Some(bt) = i.and_then(|i| db.dbs[i].bt.as_mut()) {
                        let mut fc = sqlite3::os::FileControl::Other { op: 36, arg: mx };
                        let _ = bt.pager_mut().file_control(&mut fc);
                    }
                }
                rc
            });
            ok_rc(rc.unwrap_or(ErrorCode::MISUSE))
        }
        b"dbbackup" | b"dbrestore" => {
            let h = num(&f, 1) as usize;
            let (dbname, file) = (text(&f, 2), text(&f, 3));
            let uri = num(&f, 4) as u32;
            let restore = cmd == b"dbrestore";
            let flags = if restore { 1 | uri } else { 2 | 4 | uri };
            let msg = with_db(h, lent, |db| match open_aux(&file, flags) {
                Err((_, m)) => Some(format!(
                    "cannot open {} database: {m}",
                    if restore { "source" } else { "target" }
                )),
                Ok(mut other) => {
                    let (d, sdb, dn, sn): (&mut Connection, &mut Connection, &str, &str) =
                        if restore {
                            (db, &mut other, &dbname, "main")
                        } else {
                            (&mut other, db, "main", &dbname)
                        };
                    let what = if restore { "restore" } else { "backup" };
                    match sqlite3::backup::Backup::init(d, dn, sdb, sn) {
                        None => Some(format!(
                            "{what} failed: {}",
                            String::from_utf8_lossy(&d.errmsg())
                        )),
                        Some(mut b) => {
                            let mut n_timeout = 0;
                            let rc = loop {
                                let rc = b.step(d, sdb, 100);
                                if rc == ErrorCode::OK {
                                    continue;
                                }
                                if restore && rc == ErrorCode::BUSY {
                                    n_timeout += 1;
                                    if n_timeout > 3 {
                                        break rc;
                                    }
                                    std::thread::sleep(std::time::Duration::from_millis(100));
                                    continue;
                                }
                                break rc;
                            };
                            b.finish(d, sdb);
                            if rc == ErrorCode::DONE {
                                None
                            } else if restore && (rc == ErrorCode::BUSY || rc == ErrorCode::LOCKED)
                            {
                                Some("restore failed: source database busy".to_string())
                            } else {
                                Some(format!(
                                    "{what} failed: {}",
                                    String::from_utf8_lossy(&d.errmsg())
                                ))
                            }
                        }
                    }
                }
            });
            match msg {
                Some(None) => vec![s("ok")],
                Some(Some(m)) => vec![s("err"), m.into_bytes()],
                None => vec![s("err"), s("no such database")],
            }
        }
        b"md5" => vec![
            s("ok"),
            md5::md5(f.get(2).map_or(&[][..], |x| &x[..]), num(&f, 1) != 0).into_bytes(),
        ],
        b"md5file" => match md5::md5file(&text(&f, 2), num(&f, 3), num(&f, 4), num(&f, 1) != 0) {
            Some(d) => vec![s("ok"), d.into_bytes()],
            None => vec![s("err")],
        },
        b"loadext" => {
            let h = num(&f, 1) as usize;
            let name = text(&f, 2);
            match with_db(h, lent, |db| ext::init(db, &name)) {
                Some(Some((rc, msg))) => vec![s("ok"), int(i64::from(rc.0)), tagged(b't', msg)],
                Some(None) => vec![s("err"), int(1), s("no such extension")],
                None => vec![s("err"), int(1), s("no such extension")],
            }
        }
        b"shutdown" => {
            STATE.with(|st| {
                let mut st = st.borrow_mut();
                if !st.shut_down {
                    // sqlite3_reset_auto_extension, and the directories
                    // are forgotten with the heap.
                    st.shut_down = true;
                    st.autoinstall = false;
                    sqlite3::os::unix::set_temp_directory(None);
                }
            });
            ok_rc(ErrorCode::OK)
        }
        b"initialize" => {
            initialize();
            ok_rc(ErrorCode::OK)
        }
        b"config" => {
            let n = num(&f, 2);
            let rc = if !STATE.with(|st| st.borrow().shut_down) {
                ErrorCode::MISUSE
            } else {
                match &f.get(1).cloned().unwrap_or_default()[..] {
                    b"uri" => {
                        sqlite3::open::config_uri(n != 0);
                        ErrorCode::OK
                    }
                    b"pmasz" => {
                        sqlite3::vdbe::sort::config_pmasz(n as u32);
                        ErrorCode::OK
                    }
                    b"cis" => {
                        sqlite3::open::config_covering_index_scan(n != 0);
                        ErrorCode::OK
                    }
                    // SINGLETHREAD, MULTITHREAD, SERIALIZED: the port's
                    // connections are safe to share in every mode.
                    _ if (1..=3).contains(&n) => ErrorCode::OK,
                    _ => ErrorCode::ERROR,
                }
            };
            ok_rc(rc)
        }
        b"t1func" => {
            let h = num(&f, 1) as usize;
            ok_rc(with_db(h, lent, test1func::register).unwrap_or(ErrorCode::MISUSE))
        }
        b"echomod" => {
            let h = num(&f, 1) as usize;
            let r = with_db(h, lent, |db| {
                let m: Arc<dyn sqlite3::vtab::Module> = Arc::new(echo::EchoModule { h });
                let rc = db.create_module("echo", Some(m.clone()));
                if rc == ErrorCode::OK {
                    db.create_module("echo_v2", Some(m))
                } else {
                    rc
                }
            });
            ok_rc(r.unwrap_or(ErrorCode::MISUSE))
        }
        b"declarevtab" => {
            let h = num(&f, 1) as usize;
            let sql = text(&f, 2);
            let r = with_db(h, lent, |db| {
                let rc = db.declare_vtab(&sql);
                let m = if rc == ErrorCode::OK {
                    Vec::new()
                } else {
                    db.errmsg()
                };
                (rc, m)
            });
            let (rc, m) = r.unwrap_or((ErrorCode::MISUSE, Vec::new()));
            vec![s("ok"), int(i64::from(rc.0)), m]
        }
        b"tvfs" => {
            let name = text(&f, 1);
            let Some((t, v)) = TVFS.with(|m| m.borrow().get(&name).cloned()) else {
                send(vec![s("err"), int(1), s("no such testvfs")]);
                return Ok(());
            };
            if f.get(2).map(Vec::as_slice) == Some(b"delete") {
                sqlite3::os::vfs_unregister(&v);
                TVFS.with(|m| m.borrow_mut().remove(&name));
                vec![s("ok"), Vec::new()]
            } else {
                tvfs::request(&t, &f)
            }
        }
        b"testctrl" => {
            // sqlite3_test_control: SQLITE_TESTCTRL_INTERNAL_FUNCTIONS (17),
            // SQLITE_TESTCTRL_IMPOSTER (25) and SQLITE_TESTCTRL_SORTER_MMAP
            // (24, which changes nothing the port can show).
            let op = num(&f, 1);
            let h = num(&f, 2) as usize;
            with_db(h, lent, |db| match op {
                17 => db.m_db_flags ^= sqlite3::connection::DBFLAG_INTERNAL_FUNC,
                // SQLITE_TESTCTRL_OPTIMIZATIONS
                15 => db.db_opt_flags = num(&f, 3) as u32,
                25 => {
                    let name = f.get(3).cloned().unwrap_or_default();
                    if let Some(i) = sqlite3::sql::build::find_db_name(db, &name) {
                        let on = num(&f, 4) as u8;
                        db.init.i_db = i;
                        db.init.busy = on;
                        db.init.imposter_table = on;
                        db.init.new_tnum = num(&f, 5) as u32;
                        if on == 0 && db.init.new_tnum > 0 {
                            db.reset_all_schemas();
                        }
                    }
                }
                _ => {}
            });
            ok_rc(ErrorCode::OK)
        }
        b"coltypes" => {
            let h = num(&f, 1) as usize;
            with_stmt(h, lent, |st, _db| {
                let mut out = vec![s("ok")];
                for i in 0..st.column_count() {
                    out.push(st.column_decltype(i).unwrap_or_default());
                }
                out
            })
            .unwrap_or_else(err_unknown)
        }
        b"sql" => {
            let h = num(&f, 1) as usize;
            with_stmt(h, lent, |st, db| {
                vec![
                    s("ok"),
                    st.sql().map(<[u8]>::to_vec).unwrap_or_default(),
                    st.expanded_sql(db).unwrap_or_default(),
                ]
            })
            .unwrap_or_else(err_unknown)
        }
        b"blob_open" => {
            let h = num(&f, 1) as usize;
            let (zdb, table, column) = (text(&f, 2), text(&f, 3), text(&f, 4));
            let (row, flags) = (num(&f, 5), num(&f, 6));
            let r = if table.is_empty() {
                // (No table: C would crash; the harness says MISUSE.)
                Some(Err(ErrorCode::MISUSE))
            } else {
                with_db(h, lent, |db| {
                    db.blob_open(Some(&zdb), &table, &column, row, flags != 0)
                })
            };
            match r {
                Some(Ok(b)) => {
                    let id = STATE.with(|st| {
                        let mut st = st.borrow_mut();
                        if st.blobs.is_empty() {
                            st.blobs.push(None);
                        }
                        st.blobs.push(Some((h, b)));
                        st.blobs.len() - 1
                    });
                    vec![s("ok"), int(0), int(id as i64)]
                }
                Some(Err(rc)) => vec![s("ok"), int(i64::from(rc.0)), int(0)],
                None => vec![s("ok"), int(21), int(0)],
            }
        }
        b"blob_close" | b"blob_bytes" | b"blob_read" | b"blob_write" | b"blob_reopen" => {
            blob_request(&cmd, &f, lent)
        }
        b"fcntl" => {
            use sqlite3::os::FileControl as Fc;
            let h = num(&f, 1) as usize;
            let zdb = f.get(2).cloned().unwrap_or_default();
            let (op, arg) = (num(&f, 3) as i32, num(&f, 4));
            let mut fc = match op {
                4 => Fc::LastErrno(0),
                5 => Fc::SizeHint(arg),
                6 => Fc::ChunkSize(arg as i32),
                10 => Fc::PersistWal(arg as i32),
                12 => Fc::VfsName(None),
                13 => Fc::PowersafeOverwrite(arg as i32),
                16 => Fc::TempFilename(None),
                35 => Fc::Other { op, arg: 0 },
                40 => Fc::ExternalReader(false),
                _ => Fc::Other {
                    op,
                    arg: i64::from(arg as i32),
                },
            };
            let rc = with_db(h, lent, |db| {
                db.file_control((!zdb.is_empty()).then_some(&zdb[..]), &mut fc)
            })
            .unwrap_or(ErrorCode::MISUSE);
            let out = match fc {
                Fc::VfsName(z) => z.map(String::into_bytes).unwrap_or_default(),
                Fc::TempFilename(z) => z.unwrap_or_default(),
                Fc::SizeHint(x) => int(x),
                Fc::ChunkSize(x) | Fc::PersistWal(x) | Fc::PowersafeOverwrite(x) => {
                    int(i64::from(x))
                }
                Fc::Other { op: 35, arg } => int(arg),
                Fc::ExternalReader(b) => int(i64::from(b)),
                Fc::LastErrno(e) => int(i64::from(e)),
                Fc::Other { arg, .. } => int(i64::from(arg as i32)),
                _ => int(arg),
            };
            vec![s("ok"), int(i64::from(rc.0)), out]
        }
        b"mmapwarm" => {
            // sqlite3_mmap_warm DB ?DBNAME? (ext/misc/mmapwarm.c)
            let zdb = (f.len() > 2).then(|| text(&f, 2));
            let rc = with_db(num(&f, 1) as usize, lent, |db| {
                ext::mmapwarm::mmap_warm(db, zdb.as_deref())
            })
            .unwrap_or(ErrorCode::MISUSE);
            ok_rc(rc)
        }
        b"abusecf" => {
            // abuse_create_function (test_func.c), without the calls with
            // impossible sets of callbacks.
            let long = format!("funcxx{}", "_123456789".repeat(25));
            let max = format!("nullx{}", "_123456789".repeat(25));
            let nop = || {
                sqlite3::vdbe::func::FuncImpl::Scalar(Arc::new(
                    |_c: &mut sqlite3::vdbe::func::FuncContext<'_>,
                     _a: &mut [sqlite3::vdbe::Mem]| {},
                ))
            };
            let bad = with_db(num(&f, 1) as usize, lent, |db| {
                let mut bad = false;
                for (name, n) in [("tx", -2), ("tx", 32768), (long.as_str(), 1)] {
                    if db.create_function(name, n, 1, nop(), false) != Err(ErrorCode::MISUSE) {
                        bad = true;
                    }
                }
                db.limit_api(6, 1_000_000);
                let mx = db.limit_api(6, -1);
                if db.create_function(&max, mx, 1, nop(), false).is_err() {
                    bad = true;
                }
                bad
            })
            .unwrap_or(true);
            ok_rc(ErrorCode(i32::from(bad)))
        }
        b"collbad" => {
            // c_collation_test (test9.c)
            let rc = match Connection::open_default(":memory:") {
                Ok(mut db) => match db.create_collation("collate", 456, None) {
                    Ok(()) => ErrorCode::OK,
                    Err(rc) => rc,
                },
                Err((rc, _)) => rc,
            };
            ok_rc(rc)
        }
        b"translate" => {
            // test_translate, as the C server does it: the text bound to a
            // statement (taken to UTF-8), read back in the encoding wanted.
            use sqlite3::utf::Encoding;
            let enc = |e: i64| match e {
                1 => Encoding::Utf8,
                2 => Encoding::Utf16le,
                3 => Encoding::Utf16be,
                _ => Encoding::UTF16_NATIVE,
            };
            let (ef, et) = (num(&f, 1), num(&f, 2));
            let z = f.get(3).cloned().unwrap_or_default();
            let len = if ef == 1 {
                z.iter().position(|&c| c == 0).unwrap_or(z.len())
            } else {
                z.chunks_exact(2)
                    .position(|u| u == [0, 0])
                    .unwrap_or(z.len() / 2)
                    * 2
            };
            let mut m = sqlite3::vdbe::Mem::default();
            m.set_str(&z[..len], Some(enc(ef)));
            m.change_encoding(Encoding::Utf8);
            let mut out = m
                .value_text(enc(et))
                .map(<[u8]>::to_vec)
                .unwrap_or_default();
            out.extend_from_slice(if et == 1 { &[0][..] } else { &[0, 0][..] });
            vec![s("ok"), out]
        }
        b"hasfile" => {
            let name = f.get(2).cloned().unwrap_or_default();
            let open = with_db(num(&f, 1) as usize, lent, |db| {
                db.with_db_file(Some(&name), |_| ()).is_some()
            })
            .unwrap_or(false);
            vec![s("ok"), int(i64::from(open))]
        }
        b"icecube" => {
            let rc = with_db(num(&f, 1) as usize, lent, |db| {
                db.set_main_db_name("icecube");
                ErrorCode::OK
            })
            .unwrap_or(ErrorCode::MISUSE);
            ok_rc(rc)
        }
        b"ckpt" => {
            let (h, mode, zdb) = (num(&f, 1) as usize, num(&f, 2) as i32, text(&f, 3));
            let r = with_db(h, lent, |db| {
                db.wal_checkpoint_v2((!zdb.is_empty()).then_some(zdb.as_str()), mode)
            });
            let (rc, l, c) = r.unwrap_or((ErrorCode::MISUSE, -555, -555));
            vec![
                s("ok"),
                int(i64::from(rc.0)),
                int(i64::from(l)),
                int(i64::from(c)),
            ]
        }
        b"carrayptr" => {
            // bind_carray_intptr: an int32 array as a "carray" pointer.
            let (h, idx) = (num(&f, 1) as usize, num(&f, 2) as i32);
            let a: Vec<i32> = (3..f.len()).map(|i| num(&f, i) as i32).collect();
            let data = std::sync::Arc::new(sqlite3::sql::carray::CarrayData::Int32(a));
            ok_rc(
                with_stmt(h, lent, |st, db| st.bind_pointer(db, idx, data, "carray"))
                    .unwrap_or(ErrorCode::MISUSE),
            )
        }
        b"carray" => {
            use sqlite3::sql::carray::{carray_bind, CarrayData};
            let dec = |v: &Vec<u8>| String::from_utf8_lossy(v).parse::<i64>().unwrap_or(0);
            let (h, idx, fl, ty) = (
                num(&f, 1) as usize,
                num(&f, 2) as i32,
                num(&f, 3) as i32,
                num(&f, 4),
            );
            let vals = f.get(5..).unwrap_or(&[]);
            let data = match ty {
                // (Decimal integers, and doubles as their 8 bytes.)
                0 => CarrayData::Int32(vals.iter().map(|v| dec(v) as i32).collect()),
                1 => CarrayData::Int64(vals.iter().map(dec).collect()),
                2 => CarrayData::Double(
                    vals.iter()
                        .map(|v| {
                            f64::from_le_bytes(
                                v.get(..8).and_then(|b| b.try_into().ok()).unwrap_or([0; 8]),
                            )
                        })
                        .collect(),
                ),
                3 => CarrayData::Text(
                    vals.iter()
                        .map(|v| {
                            (v.first() != Some(&b'n')).then(|| v.get(1..).unwrap_or(&[]).to_vec())
                        })
                        .collect(),
                ),
                _ => CarrayData::Blob(vals.to_vec()),
            };
            let rc = with_stmt(h, lent, |st, db| carray_bind(st, db, idx, data, fl))
                .unwrap_or(ErrorCode::MISUSE);
            vec![s("ok"), int(i64::from(rc.0)), s(rc.errstr())]
        }
        b"crashonwrite" => {
            devsym::crash_on_write(num(&f, 1) as i32);
            ok_rc(ErrorCode::OK)
        }
        b"devsym" => {
            devsym::register(num(&f, 1) as i32, num(&f, 2) as i32);
            ok_rc(ErrorCode::OK)
        }
        b"stmtstatus" => {
            let (h, op, reset) = (num(&f, 1) as usize, num(&f, 2) as i32, num(&f, 3) != 0);
            let v = with_stmt(h, lent, |st, _db| st.status(op, reset)).unwrap_or(0);
            vec![s("ok"), int(i64::from(v))]
        }
        b"dbstatus" => {
            let (h, op, reset) = (num(&f, 1) as usize, num(&f, 2) as i32, num(&f, 3) != 0);
            match with_db(h, lent, |db| db.db_status(op, reset)) {
                Some(Ok((cur, hi))) => vec![
                    s("ok"),
                    int(0),
                    int(i64::from(cur as i32)),
                    int(i64::from(hi as i32)),
                ],
                Some(Err(rc)) => vec![s("ok"), int(i64::from(rc.0)), int(0), int(0)],
                None => vec![s("ok"), int(21), int(0), int(0)],
            }
        }
        b"nextstmt" => {
            // sqlite3_next_stmt: the connection's statements, newest
            // (the highest handle) first.
            let (h, cur) = (num(&f, 1) as usize, num(&f, 2) as usize);
            let next = STATE.with(|st| {
                st.borrow()
                    .stmts
                    .iter()
                    .enumerate()
                    .filter(|(i, e)| matches!(e, Some((d, _)) if *d == h) && (cur == 0 || *i < cur))
                    .map(|(i, _)| i)
                    .max()
            });
            vec![s("ok"), int(next.unwrap_or(0) as i64)]
        }
        b"stmt_info" => {
            let h = num(&f, 1) as usize;
            with_stmt(h, lent, |st, _db| {
                vec![
                    s("ok"),
                    int(i64::from(st.readonly())),
                    int(i64::from(st.busy())),
                    int(i64::from(st.isexplain())),
                ]
            })
            .unwrap_or_else(err_unknown)
        }
        b"limit" => {
            let h = num(&f, 1) as usize;
            let (id, v) = (num(&f, 2) as i32, num(&f, 3) as i32);
            with_db(h, lent, |db| {
                vec![s("ok"), int(i64::from(db.limit_api(id, v)))]
            })
            .unwrap_or_else(err_unknown)
        }
        b"db_config" => {
            let h = num(&f, 1) as usize;
            let (op, v) = (num(&f, 2) as i32, num(&f, 3) as i32);
            with_db(h, lent, |db| match db.db_config(op, v) {
                Ok(x) => vec![s("ok"), int(0), int(i64::from(x))],
                Err(rc) => vec![s("ok"), int(i64::from(rc.0)), int(-1)],
            })
            // (No such connection: misuse, as server.c.)
            .unwrap_or_else(|| vec![s("ok"), int(21), int(-1)])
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
                    let rc = with_db(dbh, lent, |db| st.finalize(db)).unwrap_or(ErrorCode::MISUSE);
                    reap_zombie(dbh);
                    ok_rc(rc)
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
            .unwrap_or_else(|| {
                match STATE.with(|st| st.borrow().closing.get(&h).copied()) {
                    Some((n, t, r)) => vec![
                        s("ok"),
                        int(21),
                        int(21),
                        s("bad parameter or other API misuse"),
                        int(n),
                        int(t),
                        int(r),
                        int(1),
                    ],
                    // sqlite3_errcode(NULL) and friends.
                    None => vec![
                        s("ok"),
                        int(7),
                        int(7),
                        s("out of memory"),
                        int(0),
                        int(0),
                        int(0),
                        int(1),
                    ],
                }
            })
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
        b"mpxinit" => {
            // (sqlite3_vfs_find runs sqlite3_initialize.)
            initialize();
            let name = text(&f, 1);
            let rc =
                multiplex::initialize((!name.is_empty()).then_some(name.as_str()), num(&f, 2) != 0);
            if rc == ErrorCode::OK {
                STATE.with(|st| st.borrow_mut().mpx_autoext = true);
            }
            ok_rc(rc)
        }
        b"mpxshut" => ok_rc(multiplex::shutdown()),
        b"intarraycreate" => {
            let name = f.get(2).cloned().unwrap_or_default();
            let r = with_db(num(&f, 1) as usize, lent, |db| intarray::create(db, &name))
                .unwrap_or(Err(ErrorCode::MISUSE));
            match r {
                Ok(a) => {
                    let h = STATE.with(|st| {
                        let mut st = st.borrow_mut();
                        if st.intarrays.is_empty() {
                            st.intarrays
                                .push(Arc::new(std::sync::Mutex::new(Vec::new())));
                        }
                        st.intarrays.push(a);
                        st.intarrays.len() - 1
                    });
                    vec![s("ok"), int(h as i64), int(0)]
                }
                Err(rc) => vec![s("ok"), int(0), int(i64::from(rc.0))],
            }
        }
        b"intarraybind" => {
            let h = num(&f, 1) as usize;
            let vals: Vec<i64> = (2..f.len()).map(|i| num(&f, i)).collect();
            STATE.with(|st| {
                if let Some(a) = st.borrow().intarrays.get(h).filter(|_| h > 0) {
                    *a.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = vals;
                }
            });
            vec![s("ok")]
        }
        b"crashenable" => {
            crash::enable(num(&f, 1) != 0, num(&f, 2) != 0);
            vec![s("ok")]
        }
        b"crashparams" => {
            let file = f.get(4).map_or(&[][..], |x| &x[..]);
            // The test names the file from `pwd`, which Tcl gives with
            // symbolic links resolved (macOS: /tmp is /private/tmp), as
            // opened files' full paths are; a replay names it from the
            // recorded directory, so resolve its directory here.
            let file = resolve_dir(file);
            let ok = crash::params(
                num(&f, 1) as i32,
                num(&f, 2) as i32,
                num(&f, 3) as i32,
                &file,
            );
            vec![s("ok"), int(i64::from(!ok))]
        }
        b"crashabort" => {
            crash::abort();
            vec![s("ok")]
        }
        b"crashnow" => {
            crash::crash_now();
            vec![s("ok")]
        }
        b"crashchild" => {
            let op = num(&f, 1);
            let crashed = crash::child(op);
            if op == 0 {
                vec![s("ok"), int(crashed)]
            } else {
                vec![s("ok")]
            }
        }
        b"quotainit" => {
            initialize();
            let name = text(&f, 1);
            ok_rc(quota::initialize(
                (!name.is_empty()).then_some(name.as_str()),
                num(&f, 2) != 0,
            ))
        }
        b"quotashut" => ok_rc(quota::shutdown()),
        b"quotaset" => ok_rc(quota::set(
            f.get(1).map_or(&[][..], |x| &x[..]),
            num(&f, 2),
            num(&f, 3),
        )),
        b"quotafile" => ok_rc(quota::file(f.get(1).map_or(&[][..], |x| &x[..]))),
        b"quotaremove" => vec![
            s("ok"),
            int(i64::from(
                quota::remove(f.get(1).map_or(&[][..], |x| &x[..])).0,
            )),
        ],
        b"quotadump" => {
            let mut r = vec![s("ok")];
            for (pat, limit, size, files) in quota::dump() {
                r.extend([s("g"), pat, int(limit), int(size), int(files.len() as i64)]);
                for (name, sz, nref, doc) in files {
                    r.extend([name, int(sz), int(i64::from(nref)), int(i64::from(doc))]);
                }
            }
            r
        }
        b"quotafopen" => {
            let name = f.get(1).map_or(&[][..], |x| &x[..]);
            let mode = f.get(2).map_or(&[][..], |x| &x[..]);
            let h = match quota::fopen(name, mode) {
                Some(qf) => STATE.with(|st| {
                    let mut st = st.borrow_mut();
                    if st.quota_files.is_empty() {
                        st.quota_files.push(None);
                    }
                    st.quota_files.push(Some(qf));
                    st.quota_files.len() - 1
                }),
                None => 0,
            };
            vec![s("ok"), int(h as i64)]
        }
        c if c.starts_with(b"quota") && c != b"quotaglob" => quota_file_request(c, &f),
        b"cksumreg" => {
            initialize();
            let (rc, new) = cksumvfs::register();
            if new {
                STATE.with(|st| st.borrow_mut().cksum_autoext = true);
            }
            ok_rc(rc)
        }
        b"cksumunreg" => {
            if cksumvfs::unregister() {
                STATE.with(|st| st.borrow_mut().cksum_autoext = false);
            }
            ok_rc(ErrorCode::OK)
        }
        b"superlock" => {
            // superlock PATH VFS BUSYID: rc handle
            let path = text(&f, 1);
            let vfs = text(&f, 2);
            let r =
                superlock::superlock(&path, (!vfs.is_empty()).then_some(vfs.as_str()), num(&f, 3));
            match r {
                Ok(l) => {
                    let h = STATE.with(|st| {
                        let mut st = st.borrow_mut();
                        if st.superlocks.is_empty() {
                            st.superlocks.push(None);
                        }
                        st.superlocks.push(Some(l));
                        st.superlocks.len() - 1
                    });
                    vec![s("ok"), int(0), int(h as i64)]
                }
                Err(rc) => vec![s("ok"), int(i64::from(rc.0)), int(0)],
            }
        }
        b"superunlock" => {
            let h = num(&f, 1) as usize;
            let l = STATE.with(|st| st.borrow_mut().superlocks.get_mut(h).and_then(Option::take));
            if let Some(l) = l {
                l.unlock();
            }
            vec![s("ok")]
        }
        b"xferbind" => {
            // sqlite3_transfer_bindings STMT1 STMT2
            let (h1, h2) = (num(&f, 1) as usize, num(&f, 2) as usize);
            let rc = if h1 == h2 {
                ErrorCode::OK
            } else {
                match take_stmt(h2) {
                    Some((_, mut to)) => {
                        let r = with_stmt(h1, lent, |from, db| {
                            Statement::transfer_bindings(db, from, &mut to)
                        });
                        put_stmt(h2, to);
                        r.unwrap_or(ErrorCode::MISUSE)
                    }
                    None => ErrorCode::MISUSE,
                }
            };
            vec![s("ok"), int(i64::from(rc.0))]
        }
        b"cf2" => {
            // sqlite3_create_function_v2 DB NAME NARG ENC FUNC STEP FINAL
            // DESTROYID: functions that do nothing, with a destructor.
            let h = num(&f, 1) as usize;
            let name = text(&f, 2);
            let (n_arg, enc) = (num(&f, 3) as i32, num(&f, 4) as u32);
            let (func, step, fin) = (num(&f, 5) != 0, num(&f, 6) != 0, num(&f, 7) != 0);
            let guard = TclDestroy(num(&f, 8));
            let rc = with_db(h, lent, |db| {
                if (func && (step || fin)) || step != fin {
                    // C's misuse: a scalar and an aggregate, or half an
                    // aggregate (the destructor runs at once).
                    drop(guard);
                    return db
                        .create_function(&name, -2, enc, FuncImpl::None, false)
                        .err()
                        .unwrap_or(ErrorCode::MISUSE);
                }
                let imp = if func {
                    FuncImpl::Scalar(Arc::new(
                        move |_: &mut sqlite3::vdbe::func::FuncContext<'_>, _: &mut [Mem]| {
                            let _ = &guard;
                        },
                    ))
                } else if step {
                    FuncImpl::Aggregate(Arc::new(Cf2Agg(guard)))
                } else {
                    // Deleting: nothing keeps the destructor.
                    let r = db.create_function(&name, n_arg, enc, FuncImpl::None, false);
                    drop(guard);
                    return r.err().unwrap_or(ErrorCode::OK);
                };
                db.create_function(&name, n_arg, enc, imp, false)
                    .err()
                    .unwrap_or(ErrorCode::OK)
            });
            ok_rc(rc.unwrap_or(ErrorCode::MISUSE))
        }
        b"coll2" => {
            // sqlite3_create_collation_v2 DB NAME CMPID DELID: the invalid
            // encoding first (which must be refused), then UTF-8.
            let h = num(&f, 1) as usize;
            let name = text(&f, 2);
            let (cid, did) = (num(&f, 3), num(&f, 4));
            let msg = with_db(h, lent, |db| {
                if db.create_collation(&name, 16, Some(tcl_coll(cid, 1))) != Err(ErrorCode::MISUSE)
                {
                    return b"sqlite3_create_collate_v2() failed to detect an invalid encoding"
                        .to_vec();
                }
                let guard = TclDestroy(did);
                let cmp = tcl_coll(cid, 1);
                let _ = db.create_collation(
                    &name,
                    1,
                    Some(Box::new(move |a: &[u8], b: &[u8]| {
                        let _ = &guard;
                        cmp(a, b)
                    })),
                );
                Vec::new()
            });
            vec![s("ok"), msg.unwrap_or_default()]
        }
        b"shmlock" => {
            // vfs_shmlock DB DBNAME EXCL UNLOCK OFFSET N
            use sqlite3::os::ShmLockOp as L;
            let h = num(&f, 1) as usize;
            let zdb = f.get(2).cloned().unwrap_or_default();
            let op = match (num(&f, 3) != 0, num(&f, 4) != 0) {
                (false, false) => L::LockShared,
                (true, false) => L::LockExclusive,
                (false, true) => L::UnlockShared,
                (true, true) => L::UnlockExclusive,
            };
            let (off, n) = (num(&f, 5) as usize, num(&f, 6) as usize);
            let r = with_db(h, lent, |db| {
                db.with_db_file(Some(&zdb), |file| match file.shm_lock(off, n, op) {
                    Ok(()) => ErrorCode::OK,
                    Err(e) => e,
                })
            })
            .flatten();
            match r {
                Some(rc) => vec![s("ok"), int(1), int(i64::from(rc.0))],
                None => vec![s("ok"), int(0), int(0)],
            }
        }
        b"readmark" => {
            // vfs_set_readmark DB DBNAME SLOT SET VALUE
            let h = num(&f, 1) as usize;
            let zdb = f.get(2).cloned().unwrap_or_default();
            let off = 4 * (12 * 2 + 1 + num(&f, 3)) as usize;
            let set = (num(&f, 4) != 0).then(|| num(&f, 5) as i32 as u32);
            let r = with_db(h, lent, |db| {
                db.with_db_file(Some(&zdb), |file| match file.shm_map(0, 32 * 1024, 0) {
                    Err(e) => vec![s("ok"), s("e"), int(i64::from(e.0))],
                    Ok(m) => match m.region {
                        None => vec![s("ok"), s("m")],
                        Some(r) => {
                            use std::sync::atomic::Ordering;
                            if let Some(v) = set {
                                r.store_u32(off, v, Ordering::SeqCst);
                            }
                            let v = r.load_u32(off, Ordering::SeqCst) as i32;
                            vec![s("ok"), s("v"), int(i64::from(v))]
                        }
                    },
                })
            })
            .flatten();
            r.unwrap_or_else(|| vec![s("ok"), s("x")])
        }
        b"collate" => {
            let h = num(&f, 1) as usize;
            let name = text(&f, 2);
            let id = num(&f, 3);
            let enc = if f.len() > 4 { num(&f, 4) as u32 } else { 1 };
            let cmp = (id != 0).then(|| tcl_coll(id, enc));
            let rc = with_db(h, lent, |db| match db.create_collation(&name, enc, cmp) {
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
        b"t1reg" => {
            let h = num(&f, 1) as usize;
            let name = text(&f, 2);
            ok_rc(
                with_db(h, lent, |db| test1func::register_test_function(db, &name))
                    .unwrap_or(ErrorCode::MISUSE),
            )
        }
        b"t1agg" => {
            let h = num(&f, 1) as usize;
            ok_rc(with_db(h, lent, test1func::create_aggregate).unwrap_or(ErrorCode::MISUSE))
        }
        b"collneeded16" => {
            // add_test_collate_needed: register test_collate, in the
            // connection's encoding, when a collation is needed.
            let h = num(&f, 1) as usize;
            let ids = [num(&f, 2), num(&f, 3), num(&f, 4)];
            NEEDED.with(|n| n.borrow_mut().clear());
            let cb: Arc<sqlite3::sql::callback::CollNeededFn> =
                Arc::new(move |db: &mut Connection, enc: Encoding, name: &[u8]| {
                    // (test1.c keeps the non-zero bytes of the UTF-16 name.)
                    let z16 = sqlite3::utf::translate(name, Encoding::Utf8, Encoding::UTF16_NATIVE);
                    let mut z: Vec<u8> = z16.into_iter().filter(|&c| c != 0).collect();
                    z.truncate(199);
                    NEEDED.with(|n| *n.borrow_mut() = z);
                    let e = enc as u32;
                    let _ = db.create_collation(
                        "test_collate",
                        e,
                        Some(tcl_coll(ids[e as usize - 1], e)),
                    );
                });
            with_db(h, lent, |db| db.collation_needed(Some(cb)));
            ok_rc(ErrorCode::OK)
        }
        b"lastneeded" => vec![s("ok"), NEEDED.with(|n| n.borrow().clone())],
        b"boxgeom" | b"boxquery" => {
            let (h, id) = (num(&f, 1) as usize, num(&f, 2));
            let geom = f[0] == b"boxgeom";
            ok_rc(
                with_db(h, lent, |db| {
                    if geom {
                        rtreedoc::register_geom(db, h, id)
                    } else {
                        rtreedoc::register_query(db, h, id)
                    }
                })
                .unwrap_or(ErrorCode::MISUSE),
            )
        }
        b"rtreegeom" => {
            let h = num(&f, 1) as usize;
            let which = f.get(2).cloned().unwrap_or_default();
            ok_rc(
                with_db(h, lent, |db| rtreegeom::register(db, &which)).unwrap_or(ErrorCode::MISUSE),
            )
        }
        b"winfunc" => {
            let h = num(&f, 1) as usize;
            let name = text(&f, 2);
            let id = num(&f, 3);
            let imp = FuncImpl::Aggregate(Arc::new(test1func::WinFunc { id }));
            ok_rc(
                with_db(h, lent, |db| {
                    match db.create_function(&name, -1, 1, imp, true) {
                        Ok(()) => ErrorCode::OK,
                        Err(rc) => rc,
                    }
                })
                .unwrap_or(ErrorCode::MISUSE),
            )
        }
        b"sumint" => {
            let h = num(&f, 1) as usize;
            let o = num(&f, 2) != 0;
            ok_rc(with_db(h, lent, |db| test1func::sumint(db, o)).unwrap_or(ErrorCode::MISUSE))
        }
        b"aligncoll" => {
            // add_alignment_test_collations: memcmp, then the lengths.
            let h = num(&f, 1) as usize;
            let cmp = || -> sqlite3::vdbe::mem::CollFn {
                Box::new(|a: &[u8], b: &[u8]| {
                    let n = a.len().min(b.len());
                    match a[..n].cmp(&b[..n]) {
                        std::cmp::Ordering::Equal => a.len() as i32 - b.len() as i32,
                        std::cmp::Ordering::Less => -1,
                        std::cmp::Ordering::Greater => 1,
                    }
                })
            };
            with_db(h, lent, |db| {
                let _ = db.create_collation("utf16_unaligned", 4, Some(cmp()));
                let _ = db.create_collation("utf16_aligned", 8, Some(cmp()));
            });
            ok_rc(ErrorCode::OK)
        }
        b"quotaglob" => {
            let (pat, z) = (
                f.get(1).cloned().unwrap_or_default(),
                f.get(2).cloned().unwrap_or_default(),
            );
            vec![s("ok"), int(i64::from(test1func::quota_strglob(&pat, &z)))]
        }
        b"normalize" => {
            let sql = f.get(1).cloned().unwrap_or_default();
            vec![s("ok"), tagged(b't', ext::normalize::normalize(&sql))]
        }
        b"bitvec" => {
            let sz = num(&f, 1) as i32;
            let mut ops: Vec<i32> = (2..f.len().min(101)).map(|i| num(&f, i) as i32).collect();
            ops.push(0);
            let rc = sqlite3::bitvec::builtin_test(sz, &mut ops, || {
                let mut b = [0u8; 4];
                sqlite3::random::randomness(&mut b);
                u32::from_ne_bytes(b)
            });
            vec![s("ok"), int(i64::from(rc))]
        }
        b"varint" => {
            let (start, mult, count, incr) = (
                num(&f, 1) as u32,
                num(&f, 2) as u32,
                num(&f, 3) as u32,
                num(&f, 4) as u32,
            );
            vec![s("ok"), varint_test(start, mult, count, incr)]
        }
        b"tkt3134" => {
            let h = num(&f, 1) as usize;
            let r = with_db(h, lent, |db| match db.prepare_v2(b"") {
                Ok((st, _)) => {
                    let has = st.is_some();
                    if let Some(st) = st {
                        st.finalize(db);
                    }
                    vec![s("ok"), int(0), Vec::new(), int(i64::from(has))]
                }
                Err(rc) => vec![s("ok"), int(i64::from(rc.0)), db.errmsg(), int(0)],
            });
            r.unwrap_or_else(err_unknown)
        }
        b"vfsunreg" => {
            SAVED_VFS.with(|v| {
                let mut v = v.borrow_mut();
                v.clear();
                while v.len() < 20 {
                    let Some(x) = sqlite3::os::vfs_find(None) else {
                        break;
                    };
                    sqlite3::os::vfs_unregister(&x);
                    v.push(x);
                }
            });
            ok_rc(ErrorCode::OK)
        }
        b"vfsrereg" => {
            SAVED_VFS.with(|v| {
                for x in v.borrow().iter().rev() {
                    sqlite3::os::vfs_register(x.clone(), true);
                }
            });
            ok_rc(ErrorCode::OK)
        }
        b"avp" => {
            let h = num(&f, 1) as usize;
            let cb: Option<Arc<sqlite3::btree::AutovacPagesFn>> = (num(&f, 2) != 0).then(|| {
                Arc::new(|schema: &[u8], a: u32, b: u32, c: u32| {
                    let r = call_back_lent(
                        vec![
                            s("tcl"),
                            s("call"),
                            s("::harness_avp"),
                            schema.to_vec(),
                            int(i64::from(a)),
                            int(i64::from(b)),
                            int(i64::from(c)),
                        ],
                        None,
                        None,
                    );
                    match r {
                        Some(r) if r.len() > 1 && r[1].len() > 1 => std::str::from_utf8(&r[1][1..])
                            .ok()
                            .and_then(|x| x.parse::<i64>().ok())
                            .unwrap_or(0)
                            as u32,
                        _ => b,
                    }
                }) as Arc<sqlite3::btree::AutovacPagesFn>
            });
            ok_rc(with_db(h, lent, |db| db.autovacuum_pages(cb)).unwrap_or(ErrorCode::MISUSE))
        }
        b"colmeta" => {
            let h = num(&f, 1) as usize;
            let zdb = text(&f, 2);
            let tbl = text(&f, 3);
            let col = (f.len() > 4).then(|| text(&f, 4));
            let r = with_db(h, lent, |db| {
                match db.table_column_metadata(
                    (!zdb.is_empty()).then_some(zdb.as_str()),
                    &tbl,
                    col.as_deref(),
                ) {
                    Ok(m) => vec![
                        s("ok"),
                        int(0),
                        m.data_type.unwrap_or_default(),
                        m.coll_seq,
                        int(i64::from(m.not_null)),
                        int(i64::from(m.primary_key)),
                        int(i64::from(m.autoinc)),
                    ],
                    Err(rc) => vec![s("ok"), int(i64::from(rc.0)), db.errmsg()],
                }
            });
            r.unwrap_or_else(err_unknown)
        }
        b"bindsel" => {
            let h = num(&f, 1) as usize;
            let idx = num(&f, 2) as i32;
            let sql = f.get(3).cloned().unwrap_or_default();
            let r = with_stmt(h, lent, |st, db| {
                let sql = &sql[..sql.iter().position(|&c| c == 0).unwrap_or(sql.len())];
                match db.prepare_v2(sql) {
                    Err(_) => vec![s("ok"), int(1), s("error in SQL: "), db.errmsg()],
                    Ok((p2, _)) => {
                        let mut rc = ErrorCode::OK;
                        if let Some(mut p2) = p2 {
                            if matches!(p2.step(db), Ok(Step::Row)) {
                                let v = p2.column_value(db, 0);
                                st.bind_value(db, idx, &v);
                            }
                            rc = p2.finalize(db);
                        }
                        if rc == ErrorCode::OK {
                            vec![s("ok"), int(0)]
                        } else {
                            vec![s("ok"), int(1), s("error runnning SQL: "), db.errmsg()]
                        }
                    }
                }
            });
            r.unwrap_or_else(err_unknown)
        }
        b"log" => {
            // test_sqlite3_log: the callback calls [::harness_log CODE MSG].
            sqlite3::log::set_log_hook(None);
            if num(&f, 1) != 0 {
                sqlite3::log::set_log_hook(Some(Arc::new(|rc: ErrorCode, msg: &[u8]| {
                    call_back_lent(
                        vec![
                            s("tcl"),
                            s("call"),
                            s("::harness_log"),
                            int(i64::from(rc.0)),
                            os_log_message(msg),
                        ],
                        None,
                        None,
                    );
                })));
            }
            ok_rc(ErrorCode::OK)
        }
        b"gettable" => {
            let h = num(&f, 1) as usize;
            let sql = f.get(2).cloned().unwrap_or_default();
            // (sqlite3_exec stops at a NUL.)
            let sql = sql[..sql.iter().position(|&c| c == 0).unwrap_or(sql.len())].to_vec();
            let r = with_db(h, lent, |db| db.get_table(&sql));
            match r {
                Some(Ok(t)) => {
                    let mut out =
                        vec![s("ok"), int(0), int(t.n_row as i64), int(t.n_column as i64)];
                    out.extend(t.values.into_iter().map(|v| tagged(b't', v)));
                    out
                }
                // (An abort that was not the callback's: SQLITE_OK, no rows.)
                Some(Err((rc, _))) if rc == ErrorCode::OK => vec![s("ok"), int(0), int(0), int(0)],
                Some(Err((rc, msg))) => vec![s("ok"), int(i64::from(rc.0)), msg],
                None => vec![s("ok"), int(21), Vec::new()],
            }
        }
        b"mprintf" => {
            // sqlite3_mprintf (N < 0) or sqlite3_snprintf (N bytes) with
            // typed arguments (see the C server).
            use sqlite3::printf::Arg;
            let n = num(&f, 1);
            let fmt = f.get(2).cloned().unwrap_or_default();
            let vals: Vec<Vec<u8>> = f.iter().skip(3).cloned().collect();
            let args: Vec<Arg<'_>> = vals
                .iter()
                .map(|v| {
                    let p = &v[1.min(v.len())..];
                    let int = || {
                        std::str::from_utf8(p)
                            .ok()
                            .and_then(|x| x.parse::<i64>().ok())
                            .unwrap_or(0)
                    };
                    match v.first() {
                        Some(b'i') => Arg::Int(i64::from(int() as i32)),
                        Some(b'I') => Arg::Int(int()),
                        Some(b'r') => {
                            Arg::Double(f64::from_le_bytes(p[..8].try_into().unwrap_or([0; 8])))
                        }
                        Some(b's') => Arg::Str(Some(p)),
                        _ => Arg::Str(None),
                    }
                })
                .collect();
            let z = if n < 0 {
                sqlite3::printf::mprintf(&fmt, &args).unwrap_or_default()
            } else {
                sqlite3::printf::snprintf(n as usize, &fmt, &args)
            };
            vec![s("ok"), z]
        }
        b"snprintf_int" => {
            use sqlite3::printf::Arg;
            let n = (num(&f, 1) as i32).min(100);
            let fmt = f.get(2).cloned().unwrap_or_default();
            let a = num(&f, 3) as i32;
            let mut z = b"abcdefghijklmnopqrstuvwxyz".to_vec();
            if n > 0 {
                let w = sqlite3::printf::snprintf(n as usize, &fmt, &[Arg::Int(i64::from(a))]);
                // (Written over the start of the buffer, with its NUL.)
                z.splice(..w.len().min(z.len()), w.iter().copied());
                if w.len() < 26 {
                    z.truncate(w.len());
                }
            }
            vec![s("ok"), z]
        }
        b"seterrmsg" => {
            let h = num(&f, 1) as usize;
            let code = ErrorCode(num(&f, 2) as i32);
            let msg = f.get(3).cloned();
            ok_rc(
                with_db(h, lent, |db| db.set_errmsg(code, msg.as_deref()))
                    .unwrap_or(ErrorCode::MISUSE),
            )
        }
        b"errstr" => vec![s("ok"), s(ErrorCode(num(&f, 1) as i32).errstr())],
        b"complete16" => {
            let sql = f.get(1).cloned().unwrap_or_default();
            vec![
                s("ok"),
                int(i64::from(sqlite3::parse::complete::complete16(&sql))),
            ]
        }
        b"note" => ok_rc(ErrorCode::OK),
        b"xcodes" => {
            let h = num(&f, 1) as usize;
            let on = num(&f, 2) != 0;
            with_db(h, lent, |db| db.extended_result_codes(on));
            ok_rc(ErrorCode::OK)
        }
        b"pagerstats" => {
            // pagerstats DB I: btree_pager_stats of the b-tree of database I.
            let (h, i) = (num(&f, 1) as usize, num(&f, 2));
            with_db(h, lent, |db| {
                usize::try_from(i)
                    .ok()
                    .and_then(|i| db.dbs.get(i))
                    .and_then(|d| d.bt.as_ref())
                    .map(|bt| {
                        let mut r = vec![s("ok")];
                        r.extend(bt.pager().stats().iter().map(|&v| int(i64::from(v))));
                        r
                    })
            })
            .flatten()
            .unwrap_or_else(|| vec![s("err"), int(1), s("no such b-tree")])
        }
        b"ioerr" => {
            // ioerr get NAME | ioerr set NAME VALUE: the simulated I/O
            // errors (os::simulate; test2.c links them to TCL variables).
            use sqlite3::os::simulate as sim;
            use std::sync::atomic::Ordering;
            let v = match text(&f, 2).as_str() {
                "pending" => Some(&sim::IO_ERROR_PENDING),
                "hit" => Some(&sim::IO_ERROR_HIT),
                "hardhit" => Some(&sim::IO_ERROR_HARDHIT),
                "persist" => Some(&sim::IO_ERROR_PERSIST),
                "benign" => Some(&sim::IO_ERROR_BENIGN),
                "diskfull_pending" => Some(&sim::DISKFULL_PENDING),
                "diskfull" => Some(&sim::DISKFULL),
                _ => None,
            };
            match v {
                Some(v) => {
                    if text(&f, 1) == "set" {
                        v.store(text(&f, 3).parse().unwrap_or(0), Ordering::Relaxed);
                    }
                    vec![s("ok"), int(i64::from(v.load(Ordering::Relaxed)))]
                }
                None => vec![s("err"), int(1), s("no such variable")],
            }
        }
        b"prng" => {
            match &f.get(1).cloned().unwrap_or_default()[..] {
                b"save" => sqlite3::random::save_state(),
                b"restore" => sqlite3::random::restore_state(),
                b"reset" => sqlite3::random::randomness(&mut []),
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
            int(i64::from(std::fs::create_dir_all(text(&f, 1)).is_err())),
        ],
        b"fchdir" => vec![
            s("ok"),
            int(i64::from(std::env::set_current_dir(text(&f, 1)).is_err())),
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
        b"fts3paren" => {
            // sqlite3_fts3_enable_parentheses (a variable in a test build).
            if f.get(1).map(|x| &x[..]) == Some(b"set") {
                sqlite3::ext::fts3::set_enable_parentheses(num(&f, 2) != 0);
            }
            vec![
                s("ok"),
                int(i64::from(sqlite3::ext::fts3::enable_parentheses())),
            ]
        }
        b"fts3incr" => {
            // fts3_configure_incr_load: C never loads incrementally, so
            // the values only need keeping.
            let old = FTS3_INCR.with(|x| x.get());
            if f.len() >= 3 {
                FTS3_INCR.with(|x| x.set((num(&f, 1) as i32, num(&f, 2) as i32)));
            }
            vec![s("ok"), int(i64::from(old.0)), int(i64::from(old.1))]
        }
        b"f3rank" => {
            // install_fts3_rank_function
            let h = num(&f, 1) as usize;
            with_db(h, lent, |db| {
                let imp =
                    sqlite3::vdbe::func::FuncImpl::Scalar(std::sync::Arc::new(testfunc::rank_func));
                let _ = db.create_function("rank", -1, 1, imp, false);
                vec![s("ok")]
            })
            .unwrap_or_else(err_unknown)
        }
        b"dropmods" => {
            // sqlite3_drop_modules
            let h = num(&f, 1) as usize;
            let names: Vec<String> = (2..f.len())
                .map(|i| String::from_utf8_lossy(&f[i]).into_owned())
                .collect();
            with_db(h, lent, |db| {
                let keep: Vec<&str> = names.iter().map(String::as_str).collect();
                db.drop_modules(if f.len() > 2 { Some(&keep[..]) } else { None });
                vec![s("ok")]
            })
            .unwrap_or_else(err_unknown)
        }
        b"stmtjournal" => {
            // uses_stmt_journal
            let h = num(&f, 1) as usize;
            with_stmt(h, lent, |st, _db| {
                vec![s("ok"), int(i64::from(st.vdbe().uses_stmt_journal))]
            })
            .unwrap_or_else(err_unknown)
        }
        b"fts3testtok" => {
            // fts3_test_tokenizer: the handle of the test tokenizer.
            let m: std::sync::Arc<dyn sqlite3::ext::fts3::tokenizer::TokenizerModule> =
                FTS3_TEST_TOK.with(|x| x.clone());
            let h = sqlite3::ext::fts3::module_handle(Some(&m));
            vec![s("ok"), tagged(b'b', Some(h.to_le_bytes().to_vec()))]
        }
        c if c.starts_with(b"f5t") => fts5::request(c, &f, lent).unwrap_or_else(err_unknown),
        _ => err_unknown(),
    };
    send(reply);
    Ok(())
}

/// Send a call back and serve requests until its reply comes (as for a
/// collation, no connection is lent: the one being used is busy).
pub(crate) fn call_back(f: Frame) -> Option<Frame> {
    send(f);
    let mut lent: Lent<'_> = None;
    serve_until_ret(&mut lent)
}

/// Send a call back and serve requests until its reply comes, lending
/// connection `lent` (the one whose method is running) and answering
/// "bestindex" requests with `hook` (the handle of a running xBestIndex).
pub(crate) fn call_back_lent(
    f: Frame,
    lent: Option<(usize, &mut Connection)>,
    mut hook: Option<&mut dyn FnMut(&Frame) -> Frame>,
) -> Option<Frame> {
    send(f);
    let mut lent: Lent<'_> = lent;
    while let Some(f) = recv() {
        if f.is_empty() {
            continue;
        }
        if let Some(h) = hook.as_mut() {
            if f.first().map(Vec::as_slice) == Some(b"bestindex") {
                send(h(&f));
                continue;
            }
        }
        if let Err(r) = handle(f, &mut lent) {
            return Some(r);
        }
    }
    None
}

/// Unregister the test VFSes (as a new server process starts without them).
fn drop_test_vfses() {
    let all: Vec<_> = TVFS.with(|t| t.borrow_mut().drain().collect());
    for (_, (_, v)) in all {
        sqlite3::os::vfs_unregister(&v);
    }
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

thread_local! {
    /// The chunk size and threshold `fts3_configure_incr_load` sets.
    static FTS3_INCR: std::cell::Cell<(i32, i32)> = const { std::cell::Cell::new((4 * 1024, 4 * 1024 * 4)) };
    /// The module of `fts3_test_tokenizer` (one object, as C's static
    /// module, so its handle stays the same).
    static FTS3_TEST_TOK: std::sync::Arc<dyn sqlite3::ext::fts3::tokenizer::TokenizerModule> =
        std::sync::Arc::new(sqlite3::ext::fts3::tokenizer::TestModule);
}

/// Serve all the requests of `io`.
pub fn serve(io: Box<dyn Io>) {
    // As server.c: "now" is 2026-12-12 12:00:00 UTC, in the UTC time zone.
    sqlite3::os::set_test_current_time(212_663_836_800_000);
    sqlite3::os::set_alt_localtime(Some(sqlite3::os::gmtime));
    sqlite3::os::set_prng_seed(1);
    sqlite3::random::randomness(&mut []);
    // As testfixture (and server.c): -DSQLITE_DEFAULT_PAGE_SIZE=1024.
    sqlite3::pager::set_default_page_size(1024);
    // (A new process each time in C.)
    sqlite3::os::simulate::reset();
    fts5::reset();
    sqlite3::ext::fts3::set_test_interface(true);
    sqlite3::ext::fts3::set_enable_parentheses(false);
    sqlite3::ext::fts3::reset_handles();
    FTS3_INCR.with(|x| x.set((4 * 1024, 4 * 1024 * 4)));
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
                    snapshot(&self.test);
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
            Some((b'>', g)) if *g == f || same_but_pointers(g, &f) => self.pos += 1,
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

/// Close zombie connection `h` (`sqlite3_close_v2`'d) if its last statement
/// or blob handle is gone.
fn reap_zombie(h: usize) {
    let db = STATE.with(|stt| {
        let mut stt = stt.borrow_mut();
        let last = stt.zombies.contains_key(&h)
            && !stt.stmts.iter().flatten().any(|e| e.0 == h)
            && !stt.blobs.iter().flatten().any(|e| e.0 == h);
        if !last {
            return None;
        }
        stt.zombies.remove(&h).flatten()
    });
    if let Some(db) = db {
        db.close();
    }
}

/// The requests on an incremental blob handle (`blob_close`,
/// `blob_bytes`, `blob_read`, `blob_write`, `blob_reopen`).
fn blob_request(cmd: &[u8], f: &Frame, lent: &mut Lent<'_>) -> Frame {
    let id = num(f, 1) as usize;
    let taken = STATE.with(|st| st.borrow_mut().blobs.get_mut(id).and_then(Option::take));
    let Some((h, mut b)) = taken else {
        // A NULL handle: sqlite3_blob_close(0) is a no-op, the
        // others are misuse (or 0 bytes).
        return match cmd {
            b"blob_close" => ok_rc(ErrorCode::OK),
            b"blob_bytes" => vec![s("ok"), int(0)],
            b"blob_read" => vec![s("ok"), int(21), Vec::new()],
            _ => ok_rc(ErrorCode::MISUSE),
        };
    };
    if cmd == b"blob_bytes" {
        let n = b.bytes();
        STATE.with(|st| st.borrow_mut().blobs[id] = Some((h, b)));
        return vec![s("ok"), int(i64::from(n))];
    }
    if cmd == b"blob_close" {
        let rc = with_db(h, lent, |db| b.close(db)).unwrap_or(ErrorCode::MISUSE);
        reap_zombie(h);
        return ok_rc(rc);
    }
    let out = with_db(h, lent, |db| match cmd {
        b"blob_read" => {
            let (off, n) = (num(f, 2) as i32, num(f, 3) as i32);
            if n < 0 {
                db.error(ErrorCode::ERROR);
                return vec![s("ok"), int(1), Vec::new()];
            }
            let mut buf = vec![0u8; n as usize];
            let rc = b.read(db, &mut buf, off);
            if rc != ErrorCode::OK {
                buf.clear();
            }
            vec![s("ok"), int(i64::from(rc.0)), buf]
        }
        b"blob_write" => {
            let off = num(f, 2) as i32;
            let n = num(f, 4) as i32;
            if n < 0 {
                db.error(ErrorCode::ERROR);
                return ok_rc(ErrorCode::ERROR);
            }
            let mut data = f.get(3).cloned().unwrap_or_default();
            data.resize(n as usize, 0);
            ok_rc(b.write(db, &data, off))
        }
        _ => ok_rc(b.reopen(db, num(f, 2))),
    })
    .unwrap_or_else(|| ok_rc(ErrorCode::MISUSE));
    STATE.with(|st| st.borrow_mut().blobs[id] = Some((h, b)));
    out
}

/// `sqlite3_initialize` after `sqlite3_shutdown`: the built-in VFSes are
/// registered again.
pub(crate) fn initialize() {
    let was_down = STATE.with(|st| std::mem::replace(&mut st.borrow_mut().shut_down, false));
    if was_down {
        sqlite3::os::os_reinit();
    }
}

/// Replay a log in the current directory.  `paths` maps prefixes of the
/// port's replies (the real path of the directory) to the ones recorded.
pub fn replay(log: &[u8], paths: Vec<(Vec<u8>, Vec<u8>)>) -> ReplayResult {
    // Each log starts from a fresh server (what the last one left open is
    // dropped).
    STATE.with(|st| *st.borrow_mut() = State::default());
    drop_test_vfses();
    tclvt::reset();
    test1func::reset();
    sqlite3::log::set_log_hook(None);
    NEEDED.with(|n| n.borrow_mut().clear());
    devsym::reset();
    // (A new server process: sqlite3_temp_directory is not set, nor the
    // global configuration.)
    sqlite3::os::unix::set_temp_directory(None);
    sqlite3::open::config_uri(false);
    sqlite3::open::config_covering_index_scan(true);
    sqlite3::vdbe::sort::config_pmasz(sqlite3::connection::SORTER_PMASZ);
    let _ = multiplex::shutdown();
    let _ = cksumvfs::unregister();
    quota::reset();
    crash::reset();
    sqlite3::os::os_reinit();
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

/// `file` with its directory's symbolic links resolved (as it is when it
/// exists; otherwise unchanged).
fn resolve_dir(file: &[u8]) -> Vec<u8> {
    let Some(k) = file.iter().rposition(|&c| c == b'/') else {
        return file.to_vec();
    };
    let dir = String::from_utf8_lossy(&file[..k]).into_owned();
    match std::fs::canonicalize(if dir.is_empty() { "/" } else { &dir }) {
        Ok(real) => {
            let mut out = real.to_string_lossy().into_owned().into_bytes();
            if out.last() != Some(&b'/') {
                out.push(b'/');
            }
            out.extend_from_slice(&file[k + 1..]);
            out
        }
        Err(_) => file.to_vec(),
    }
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

/// The frames are the same but for the pointers that EXPLAIN shows as P4
/// of a virtual table (`vtab:<hex address>`), which differ from run to run.
fn same_but_pointers(a: &Frame, b: &Frame) -> bool {
    fn mask(x: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(x.len());
        let mut i = 0;
        while i < x.len() {
            if x[i..].starts_with(b"vtab:") {
                out.extend_from_slice(b"vtab:");
                i += 5;
                while i < x.len() && x[i].is_ascii_hexdigit() {
                    i += 1;
                }
            } else {
                out.push(x[i]);
                i += 1;
            }
        }
        out
    }
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x == y || mask(x) == mask(y))
}

/// When the test named by `TCLTEST_SNAPSHOT` starts, copy the files of the
/// test directory (the current one) to `/tmp/tcltest-snapshot`, to look at
/// the state the port is in there.
fn snapshot(test: &str) {
    if std::env::var_os("TVFS_TRACE").is_some() {
        eprintln!("{test}...");
    }
    if std::env::var("TCLTEST_SNAPSHOT").ok().as_deref() != Some(test) {
        return;
    }
    let out = std::path::Path::new("/tmp/tcltest-snapshot");
    let _ = std::fs::remove_dir_all(out);
    let _ = std::fs::create_dir_all(out);
    if let Ok(rd) = std::fs::read_dir(".") {
        for e in rd.flatten() {
            if e.path().is_file() {
                let _ = std::fs::copy(e.path(), out.join(e.file_name()));
            }
        }
    }
}
