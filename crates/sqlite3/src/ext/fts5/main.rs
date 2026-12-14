//! `fts5_main.c`: the `fts5` virtual-table module, its cursors, and the
//! API auxiliary functions are given ([`Fts5Context`]).
//!
//! C links cursors into a list on the `Fts5Global` and finds them by id
//! when an auxiliary function is called (its first argument is the hidden
//! column holding the cursor id).  Here a cursor's state is shared
//! (`Arc<Mutex<..>>`) between the cursor object the VDBE owns and that
//! registry.  A table's configuration, index and storage are shared the same
//! way between the table object and its cursors; methods hold the lock only
//! while they work on them, never while running SQL that may come back to
//! the table.

use std::any::Any;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};

use super::config::{
    decode_locale_value, parse_rank, Fts5Config, CONTENT_EXTERNAL, CONTENT_NONE, CONTENT_NORMAL,
    CONTENT_UNINDEXED, DETAIL_COLUMNS, DETAIL_FULL,
};
use super::expr::Fts5Expr;
use super::index::{Fts5Index, Ix};
use super::storage::{stmt, Fts5Storage, St};
use super::{
    fast_get_varint32, mprintf, pos2column, pos2offset, Fts5Global, PoslistReader, TokenFn,
    TOKENIZE_AUX, TOKEN_COLOCATED,
};
use crate::connection::Connection;
use crate::error::ErrorCode;
use crate::printf::Arg;
use crate::utf::Encoding;
use crate::util::strings::str_icmp;
use crate::vdbe::api::{prep, Statement};
use crate::vdbe::exec::Step;
use crate::vdbe::func::{FuncContext, FuncImpl};
use crate::vdbe::mem::datatype;
use crate::vdbe::Mem;
use crate::vtab::{
    constraint_op as op, scan_flag, IndexInfo, Module, VTab, VTabCursor, VtabError, VtabResult,
};

/// `FTS5_INSTTOKEN_SUBTYPE`
pub(crate) const INSTTOKEN_SUBTYPE: u32 = 73;
/// `FTS5_DEFAULT_RANK`
const DEFAULT_RANK: &[u8] = b"bm25";

// Query plans (`FTS5_PLAN_*`).
const PLAN_MATCH: i32 = 1;
const PLAN_SOURCE: i32 = 2;
const PLAN_SPECIAL: i32 = 3;
const PLAN_SORTED_MATCH: i32 = 4;
const PLAN_SCAN: i32 = 5;
const PLAN_ROWID: i32 = 6;

// `idxNum` bits (`FTS5_BI_*`).
const BI_ORDER_RANK: i32 = 0x0020;
const BI_ORDER_ROWID: i32 = 0x0040;
const BI_ORDER_DESC: i32 = 0x0080;

// Cursor flags (`FTS5CSR_*`).
const CSR_EOF: i32 = 0x01;
const CSR_REQUIRE_CONTENT: i32 = 0x02;
const CSR_REQUIRE_DOCSIZE: i32 = 0x04;
const CSR_REQUIRE_INST: i32 = 0x08;
const CSR_REQUIRE_POSLIST: i32 = 0x40;

/// A failed method's error.
fn verr(code: ErrorCode, msg: Option<Vec<u8>>) -> VtabError {
    VtabError { code, msg }
}

/// Lock a mutex, ignoring poisoning.
fn lk<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Step a statement: `SQLITE_ROW`, `SQLITE_DONE` or an error code.
fn step(s: &mut Statement, db: &mut Connection) -> ErrorCode {
    match s.step(db) {
        Ok(Step::Row) => ErrorCode::ROW,
        Ok(Step::Done) => ErrorCode::DONE,
        Err(e) => e,
    }
}

// ---------------------------------------------------------------------------
// Auxiliary functions
// ---------------------------------------------------------------------------

/// What an auxiliary function returns: its result, or an error code and
/// message (`sqlite3_result_error` gives `SQLITE_ERROR` and a message;
/// `sqlite3_result_error_code` a code and no message).
pub type AuxResult = Result<Mem, (ErrorCode, Option<Vec<u8>>)>;

/// An auxiliary function (`fts5_extension_function`): called with the
/// API of the row being visited and the arguments after the first.
pub trait AuxFunction: Send + Sync {
    /// `xFunction`
    fn call(&self, api: &mut Fts5Context<'_>, args: &mut [Mem]) -> AuxResult;
}

/// `Fts5Auxiliary`
pub(crate) struct AuxEntry {
    /// Identifies the function (C compares the pointers).
    id: usize,
    /// `zFunc`
    name: Vec<u8>,
    /// `xFunc` and `pUserData`
    func: Arc<dyn AuxFunction>,
}

/// A cursor in the registry of a connection's FTS5.
pub(crate) struct CsrEntry {
    id: i64,
    /// Which table the cursor is on (the address of its `Table`).
    table: usize,
    state: Weak<Mutex<CursorState>>,
    /// `FTS5CSR_REQUIRE_RESEEK`, set by other methods while the cursor is
    /// not running.
    reseek: Arc<AtomicBool>,
}

impl Fts5Global {
    /// `xCreateFunction`: register auxiliary function `name`.  It replaces
    /// SQL functions of that name when called with a column of an FTS5
    /// table as its first argument.
    pub fn create_function(
        &self,
        db: &mut Connection,
        name: &str,
        func: Arc<dyn AuxFunction>,
    ) -> ErrorCode {
        crate::sql::func::overload_function(db, name, -1);
        let mut g = self.lock();
        g.next_aux += 1;
        let id = g.next_aux;
        g.aux.push(Arc::new(AuxEntry {
            id,
            name: name.as_bytes().to_vec(),
            func,
        }));
        ErrorCode::OK
    }

    /// `fts5FindAuxiliary`
    fn find_aux(&self, name: &[u8]) -> Option<Arc<AuxEntry>> {
        self.lock()
            .aux
            .iter()
            .rev()
            .find(|a| str_icmp(name, &a.name) == 0)
            .cloned()
    }

    /// `fts5CursorFromCsrid`
    fn cursor(&self, id: i64) -> Option<Arc<Mutex<CursorState>>> {
        self.lock()
            .cursors
            .iter()
            .find(|c| c.id == id)
            .and_then(|c| c.state.upgrade())
    }

    /// `sqlite3Fts5TableFromCsrid`
    pub(crate) fn table_from_csrid(&self, id: i64) -> Option<Arc<Table>> {
        let c = self.cursor(id)?;
        let t = lk(&c).table.clone();
        Some(t)
    }

    /// `fts5TripCursors`
    fn trip_cursors(&self, table: usize) {
        for c in self.lock().cursors.iter().filter(|c| c.table == table) {
            c.reseek.store(true, Ordering::Relaxed);
        }
    }

    /// Whether a cursor is open on `table`.
    fn has_cursor(&self, table: usize) -> bool {
        self.lock().cursors.iter().any(|c| c.table == table)
    }
}

// ---------------------------------------------------------------------------
// Tables
// ---------------------------------------------------------------------------

/// The parts of `Fts5FullTable` that change.
pub(crate) struct TableInner {
    pub(crate) cfg: Fts5Config,
    pub(crate) index: Fts5Index,
    pub(crate) storage: Fts5Storage,
    /// `iSavepoint`
    i_savepoint: i32,
}

impl TableInner {
    pub(crate) fn ix<'a>(&'a mut self, db: &'a mut Connection) -> Ix<'a> {
        Ix {
            p: &mut self.index,
            cfg: &mut self.cfg,
            db,
        }
    }

    fn st<'a>(&'a mut self, db: &'a mut Connection) -> St<'a> {
        St {
            s: &mut self.storage,
            p: &mut self.index,
            cfg: &mut self.cfg,
            db,
        }
    }

    /// Start keeping messages of `sqlite3Fts5ConfigErrmsg`.
    fn capture(&mut self) {
        self.cfg.capture_err = true;
        self.cfg.errmsg = None;
    }

    /// Stop keeping messages; the one kept.
    fn uncapture(&mut self) -> Option<Vec<u8>> {
        self.cfg.capture_err = false;
        self.cfg.errmsg.take()
    }
}

/// `pSortCsr`: the sorting cursor whose query is running, for the cursor
/// that query opens (`FTS5_PLAN_SOURCE`).
struct SortSource {
    expr: Arc<Mutex<Fts5Expr>>,
    b_desc: bool,
    i_first: i64,
    i_last: i64,
}

/// `Fts5FullTable`
pub(crate) struct Table {
    inner: Mutex<TableInner>,
    pub(crate) global: Arc<Fts5Global>,
    sort: Mutex<Option<SortSource>>,
    /// `pConfig->bLock` while a statement on the content table runs.
    b_lock: AtomicI32,
    // Settings that do not change after the table is made.
    pub(crate) cols: Vec<Vec<u8>>,
    pub(crate) e_detail: i32,
    e_content: i32,
    b_locale: bool,
    b_columnsize: bool,
    b_tokendata: bool,
    has_content: bool,
    unindexed: Vec<bool>,
    z_name: Vec<u8>,
    z_content: Vec<u8>,
}

impl Table {
    pub(crate) fn lock(&self) -> Result<MutexGuard<'_, TableInner>, ErrorCode> {
        match self.inner.try_lock() {
            Ok(g) => Ok(g),
            Err(std::sync::TryLockError::Poisoned(p)) => Ok(p.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) => Err(ErrorCode::LOCKED),
        }
    }

    fn addr(self: &Arc<Self>) -> usize {
        Arc::as_ptr(self) as usize
    }

    /// `fts5IsContentless`
    fn contentless(&self, b_include_unindexed: bool) -> bool {
        self.e_content == CONTENT_NONE
            || (b_include_unindexed && self.e_content == CONTENT_UNINDEXED)
    }

    /// `sqlite3Fts5IsLocaleValue`
    fn is_locale_value(&self, v: &mut Mem) -> bool {
        if v.value_type() == datatype::BLOB {
            if let Some(b) = v.value_blob() {
                return b.len() > 16 && b[..16] == self.global.locale_hdr;
            }
        }
        false
    }

    /// `sqlite3Fts5FlushToDisk`
    pub(crate) fn flush_to_disk(
        self: &Arc<Self>,
        g: &mut TableInner,
        db: &mut Connection,
    ) -> ErrorCode {
        self.global.trip_cursors(self.addr());
        g.st(db).sync()
    }
}

/// The `fts5` module.
pub(crate) struct Fts5Module(pub(crate) Arc<Fts5Global>);

impl Module for Fts5Module {
    fn connect(&self, db: &mut Connection, args: &[Vec<u8>]) -> VtabResult<Box<dyn VTab>> {
        init_vtab(&self.0, db, args, false)
    }

    fn create(&self, db: &mut Connection, args: &[Vec<u8>]) -> VtabResult<Box<dyn VTab>> {
        init_vtab(&self.0, db, args, true)
    }

    /// `fts5ShadowName`
    fn shadow_name(&self, suffix: &[u8]) -> Option<bool> {
        Some(
            [&b"config"[..], b"content", b"data", b"docsize", b"idx"]
                .iter()
                .any(|n| str_icmp(suffix, n) == 0),
        )
    }
}

/// `fts5InitVtab`
fn init_vtab(
    global: &Arc<Fts5Global>,
    db: &mut Connection,
    args: &[Vec<u8>],
    b_create: bool,
) -> VtabResult<Box<dyn VTab>> {
    let mut cfg =
        Fts5Config::parse(global.clone(), args).map_err(|m| verr(ErrorCode::ERROR, Some(m)))?;
    cfg.capture_err = true;
    let fail = |cfg: &mut Fts5Config, rc: ErrorCode, msg: Option<Vec<u8>>| {
        let m = msg.or_else(|| cfg.errmsg.take());
        verr(rc, m)
    };
    let preload = cfg
        .t
        .args
        .as_ref()
        .is_some_and(|a| !a.is_empty() && str_icmp(&a[0], b"trigram") == 0);
    if b_create || preload {
        let rc = cfg.load_tokenizer();
        if rc != ErrorCode::OK {
            return Err(fail(&mut cfg, rc, None));
        }
    }
    let mut index = match Fts5Index::open(&mut cfg, db, b_create) {
        Ok(i) => i,
        Err((rc, m)) => return Err(fail(&mut cfg, rc, m)),
    };
    let storage = match St::open(&mut cfg, &mut index, db, b_create) {
        Ok(s) => s,
        Err((rc, m)) => {
            index.close(db);
            return Err(fail(&mut cfg, rc, m));
        }
    };
    let mut rc = cfg.declare_vtab(db);
    if rc == ErrorCode::OK {
        let c = cfg.i_cookie - 1;
        rc = cfg.load(db, c);
    }
    if rc == ErrorCode::OK && cfg.e_content == CONTENT_NORMAL {
        db.vtab_config(crate::vtab::config::CONSTRAINT_SUPPORT, 1);
    }
    if rc == ErrorCode::OK {
        db.vtab_config(crate::vtab::config::INNOCUOUS, 0);
    }
    if rc != ErrorCode::OK {
        let mut storage = storage;
        St::close(&mut storage, db);
        index.close(db);
        return Err(fail(&mut cfg, rc, None));
    }
    cfg.capture_err = false;
    cfg.errmsg = None;
    let table = Table {
        global: global.clone(),
        sort: Mutex::new(None),
        b_lock: AtomicI32::new(0),
        cols: cfg.cols.clone(),
        e_detail: cfg.e_detail,
        e_content: cfg.e_content,
        b_locale: cfg.b_locale,
        b_columnsize: cfg.b_columnsize,
        b_tokendata: cfg.b_tokendata,
        has_content: cfg.z_content.is_some(),
        unindexed: cfg.unindexed.clone(),
        z_name: cfg.z_name.clone(),
        z_content: cfg.z_content.clone().unwrap_or_default(),
        inner: Mutex::new(TableInner {
            cfg,
            index,
            storage,
            i_savepoint: 0,
        }),
    };
    Ok(Box::new(Fts5VTab(Arc::new(table))))
}

/// The table object (`sqlite3_vtab`).
struct Fts5VTab(Arc<Table>);

impl Fts5VTab {
    fn lock(&self) -> VtabResult<MutexGuard<'_, TableInner>> {
        self.0.lock().map_err(VtabError::code)
    }
}

/// `fts5UsePatternMatch`
fn use_pattern_match(pattern: i32, o: u8) -> bool {
    if pattern == i32::from(op::GLOB) && o == op::GLOB {
        return true;
    }
    pattern == i32::from(op::LIKE) && (o == op::LIKE || o == op::GLOB)
}

impl VTab for Fts5VTab {
    /// `fts5BestIndexMethod`
    fn best_index(&mut self, info: &mut IndexInfo) -> VtabResult<()> {
        let t = &self.0;
        let n_col = t.cols.len() as i32;
        let (b_lock, pattern) = match t.inner.try_lock() {
            Ok(g) => (g.cfg.b_lock, g.cfg.t.pattern),
            Err(std::sync::TryLockError::Poisoned(p)) => {
                let g = p.into_inner();
                (g.cfg.b_lock, g.cfg.t.pattern)
            }
            Err(std::sync::TryLockError::WouldBlock) => (true, 0),
        };
        if b_lock || t.b_lock.load(Ordering::Relaxed) > 0 {
            return Err(VtabError::error("recursively defined fts5 content table"));
        }
        let mut idx_str: Vec<u8> = Vec::new();
        let mut i_cons = 0;
        let (mut b_seen_eq, mut b_seen_gt, mut b_seen_lt, mut b_seen_rank) =
            (false, false, false, false);
        let mut n_seen_match = 0;
        let mut idx_flags = 0;
        for i in 0..info.constraints.len() {
            let p = info.constraints[i];
            let i_col = p.i_column;
            if p.op == op::MATCH || (p.op == op::EQ && i_col >= n_col) {
                if !p.usable || i_col < 0 {
                    info.idx_str = Some(idx_str);
                    return Err(VtabError::code(ErrorCode::CONSTRAINT));
                }
                if i_col == n_col + 1 {
                    if b_seen_rank {
                        continue;
                    }
                    idx_str.push(b'r');
                    b_seen_rank = true;
                } else {
                    n_seen_match += 1;
                    idx_str.push(b'M');
                    idx_str.extend(i_col.to_string().bytes());
                }
                i_cons += 1;
                info.usage[i].argv_index = i_cons;
                info.usage[i].omit = true;
            } else if p.usable {
                if i_col >= 0 && i_col < n_col && use_pattern_match(pattern, p.op) {
                    idx_str.push(if p.op == op::LIKE { b'L' } else { b'G' });
                    idx_str.extend(i_col.to_string().bytes());
                    i_cons += 1;
                    info.usage[i].argv_index = i_cons;
                    n_seen_match += 1;
                } else if !b_seen_eq && p.op == op::EQ && i_col < 0 {
                    idx_str.push(b'=');
                    b_seen_eq = true;
                    i_cons += 1;
                    info.usage[i].argv_index = i_cons;
                    info.usage[i].omit = true;
                }
            }
        }
        if !b_seen_eq {
            for i in 0..info.constraints.len() {
                let p = info.constraints[i];
                if p.i_column < 0 && p.usable {
                    if p.op == op::LT || p.op == op::LE {
                        if b_seen_lt {
                            continue;
                        }
                        idx_str.push(b'<');
                        i_cons += 1;
                        info.usage[i].argv_index = i_cons;
                        b_seen_lt = true;
                    } else if p.op == op::GT || p.op == op::GE {
                        if b_seen_gt {
                            continue;
                        }
                        idx_str.push(b'>');
                        i_cons += 1;
                        info.usage[i].argv_index = i_cons;
                        b_seen_gt = true;
                    }
                }
            }
        }
        if info.order_by.len() == 1 {
            let i_sort = info.order_by[0].i_column;
            if i_sort == n_col + 1 && n_seen_match > 0 {
                idx_flags |= BI_ORDER_RANK;
            } else if i_sort == -1 && (!info.order_by[0].desc || !t.b_tokendata) {
                idx_flags |= BI_ORDER_ROWID;
            }
            if idx_flags & (BI_ORDER_RANK | BI_ORDER_ROWID) != 0 {
                info.order_by_consumed = true;
                if info.order_by[0].desc {
                    idx_flags |= BI_ORDER_DESC;
                }
            }
        }
        if b_seen_eq {
            info.estimated_cost = if n_seen_match > 0 { 25000.0 } else { 25.0 };
            info.estimated_rows = 1;
            info.idx_flags |= scan_flag::UNIQUE;
        } else {
            let n_est;
            if n_seen_match > 0 {
                info.estimated_cost = if b_seen_lt && b_seen_gt {
                    50000.0
                } else if b_seen_lt || b_seen_gt {
                    37500.0
                } else {
                    50000.0
                };
                let mut n = (info.estimated_cost / 40.0) as i64;
                for _ in 1..n_seen_match {
                    info.estimated_cost *= 2.5;
                    n /= 2;
                }
                n_est = n;
            } else {
                info.estimated_cost = if b_seen_lt && b_seen_gt {
                    750000.0
                } else if b_seen_lt || b_seen_gt {
                    2250000.0
                } else {
                    3000000.0
                };
                n_est = (info.estimated_cost / 4.0) as i64;
            }
            info.estimated_rows = n_est.max(1);
        }
        info.idx_num = idx_flags;
        info.idx_str = Some(idx_str);
        Ok(())
    }

    /// `fts5OpenMethod`
    fn open(&mut self) -> VtabResult<Box<dyn VTabCursor>> {
        let t = &self.0;
        let pending_reset = !t.global.has_cursor(t.addr());
        let reseek = Arc::new(AtomicBool::new(false));
        let id = {
            let mut g = t.global.lock();
            g.next_id += 1;
            g.next_id
        };
        let state = Arc::new(Mutex::new(CursorState::new(
            t.clone(),
            id,
            reseek.clone(),
            pending_reset,
        )));
        t.global.lock().cursors.insert(
            0,
            CsrEntry {
                id,
                table: t.addr(),
                state: Arc::downgrade(&state),
                reseek,
            },
        );
        Ok(Box::new(Fts5Cursor(state)))
    }

    /// `fts5DestroyMethod`
    fn destroy(&mut self, db: &mut Connection) -> VtabResult<()> {
        let g = self.lock()?;
        let rc = super::storage::drop_all(&g.cfg, db);
        if rc != ErrorCode::OK {
            return Err(VtabError::code(rc));
        }
        Ok(())
    }

    fn writable(&self) -> bool {
        true
    }

    /// `fts5UpdateMethod`
    fn update(&mut self, db: &mut Connection, args: &mut [Mem]) -> VtabResult<i64> {
        let t = self.0.clone();
        let mut g = self.lock()?;
        if g.cfg.pgsz == 0 {
            let c = g.cfg.i_cookie;
            let rc = g.cfg.load(db, c);
            if rc != ErrorCode::OK {
                return Err(VtabError::code(rc));
            }
        }
        g.capture();
        let r = update(&t, &mut g, db, args);
        g.ix(db).close_reader_ret();
        let msg = g.uncapture();
        r.map_err(|(rc, m)| verr(rc, m.or(msg)))
    }

    fn transactional(&self) -> bool {
        true
    }

    /// `fts5BeginMethod` (`fts5NewTransaction`)
    fn begin(&mut self, db: &mut Connection) -> VtabResult<()> {
        let t = &self.0;
        if t.global.has_cursor(t.addr()) {
            return Ok(());
        }
        let mut g = self.lock()?;
        match g.st(db).reset() {
            ErrorCode::OK => Ok(()),
            rc => Err(VtabError::code(rc)),
        }
    }

    /// `fts5SyncMethod`
    fn sync(&mut self, db: &mut Connection) -> VtabResult<()> {
        let t = self.0.clone();
        let mut g = self.lock()?;
        g.capture();
        let rc = t.flush_to_disk(&mut g, db);
        let msg = g.uncapture();
        if rc != ErrorCode::OK {
            return Err(verr(rc, msg));
        }
        Ok(())
    }

    /// `fts5RollbackMethod`
    fn rollback(&mut self, db: &mut Connection) -> VtabResult<()> {
        let mut g = self.lock()?;
        let rc = g.st(db).rollback();
        g.cfg.pgsz = 0;
        if rc != ErrorCode::OK {
            return Err(VtabError::code(rc));
        }
        Ok(())
    }

    /// `fts5SavepointMethod`
    fn savepoint(&mut self, db: &mut Connection, i: i32) -> VtabResult<()> {
        let t = self.0.clone();
        let mut g = self.lock()?;
        let rc = t.flush_to_disk(&mut g, db);
        if rc != ErrorCode::OK {
            return Err(VtabError::code(rc));
        }
        g.i_savepoint = i + 1;
        Ok(())
    }

    /// `fts5ReleaseMethod`
    fn release(&mut self, db: &mut Connection, i: i32) -> VtabResult<()> {
        let t = self.0.clone();
        let mut g = self.lock()?;
        if i + 1 < g.i_savepoint {
            let rc = t.flush_to_disk(&mut g, db);
            if rc != ErrorCode::OK {
                return Err(VtabError::code(rc));
            }
            g.i_savepoint = i;
        }
        Ok(())
    }

    /// `fts5RollbackToMethod`
    fn rollback_to(&mut self, db: &mut Connection, i: i32) -> VtabResult<()> {
        let t = self.0.clone();
        t.global.trip_cursors(t.addr());
        let mut g = self.lock()?;
        if i < g.i_savepoint {
            g.cfg.pgsz = 0;
            let rc = g.st(db).rollback();
            if rc != ErrorCode::OK {
                return Err(VtabError::code(rc));
            }
        }
        Ok(())
    }

    /// `fts5FindFunctionMethod`
    fn find_function(&self, _n_arg: i32, name: &[u8]) -> Option<(i32, FuncImpl)> {
        let aux = self.0.global.find_aux(name)?;
        let global = self.0.global.clone();
        let f = move |db: &mut Connection, args: &mut [Mem]| api_callback(&global, &aux, db, args);
        Some((1, FuncImpl::Connection(Arc::new(f))))
    }

    fn renamable(&self) -> bool {
        true
    }

    /// `fts5RenameMethod`
    fn rename(&mut self, db: &mut Connection, new_name: &[u8]) -> VtabResult<()> {
        let mut g = self.lock()?;
        match g.st(db).rename(new_name) {
            ErrorCode::OK => Ok(()),
            rc => Err(VtabError::code(rc)),
        }
    }

    fn has_integrity(&self) -> bool {
        true
    }

    /// `fts5IntegrityMethod`
    fn integrity(
        &mut self,
        db: &mut Connection,
        schema: &[u8],
        table: &[u8],
        _flags: i32,
    ) -> Option<VtabResult<Option<Vec<u8>>>> {
        let mut g = match self.lock() {
            Ok(g) => g,
            Err(e) => return Some(Err(e)),
        };
        g.capture();
        let mut rc = g.st(db).integrity(0);
        let mut err = g.uncapture();
        if err.is_none() && rc != ErrorCode::OK {
            if rc.primary() == ErrorCode::CORRUPT {
                err = Some(mprintf(
                    b"malformed inverted index for FTS5 table %s.%s",
                    &[Arg::from(schema), Arg::from(table)],
                ));
                rc = ErrorCode::OK;
            } else {
                err = Some(mprintf(
                    b"unable to validate the inverted index for FTS5 table %s.%s: %s",
                    &[
                        Arg::from(schema),
                        Arg::from(table),
                        Arg::from(rc.errstr().as_bytes()),
                    ],
                ));
            }
        } else if rc.primary() == ErrorCode::CORRUPT {
            rc = ErrorCode::OK;
        }
        g.ix(db).close_reader();
        Some(if rc == ErrorCode::OK {
            Ok(err)
        } else {
            Err(verr(rc, err))
        })
    }
}

type UpdErr = (ErrorCode, Option<Vec<u8>>);

fn chk(rc: ErrorCode) -> Result<(), UpdErr> {
    if rc == ErrorCode::OK {
        Ok(())
    } else {
        Err((rc, None))
    }
}

/// The body of `fts5UpdateMethod`.
fn update(
    t: &Arc<Table>,
    g: &mut TableInner,
    db: &mut Connection,
    args: &mut [Mem],
) -> Result<i64, UpdErr> {
    let n_col = g.cfg.cols.len();
    t.global.trip_cursors(t.addr());
    let e_type0 = args[0].value_type();
    if e_type0 == datatype::NULL && args[2 + n_col].value_type() != datatype::NULL {
        // A special INSERT command.
        let z = args[2 + n_col]
            .value_text(Encoding::Utf8)
            .map(<[u8]>::to_vec)
            .unwrap_or_default();
        if g.cfg.e_content != CONTENT_NORMAL && str_icmp(b"delete", &z) == 0 {
            if g.cfg.b_contentless_delete {
                return Err((
                    ErrorCode::ERROR,
                    Some(b"'delete' may not be used with a contentless_delete=1 table".to_vec()),
                ));
            }
            // fts5SpecialDelete
            if args[1].value_type() == datatype::INTEGER {
                let i_del = args[1].int_value();
                chk(g.st(db).delete(i_del, Some(&mut args[2..]), false))?;
            }
            return Ok(0);
        }
        let mut v = std::mem::take(&mut args[2 + n_col + 1]);
        let r = special_insert(t, g, db, &z, &mut v);
        args[2 + n_col + 1] = v;
        return r.map(|()| 0);
    }

    let mut e_conflict = 4; // SQLITE_ABORT
    if g.cfg.e_content == CONTENT_NORMAL || g.cfg.b_contentless_delete {
        e_conflict = db.vtab_on_conflict();
    }
    const REPLACE: i32 = 5;
    if args.len() == 1 {
        if t.contentless(true) && !g.cfg.b_contentless_delete {
            return Err((
                ErrorCode::ERROR,
                Some(mprintf(
                    b"cannot DELETE from contentless fts5 table: %s",
                    &[Arg::from(&g.cfg.z_name[..])],
                )),
            ));
        }
        let i_del = args[0].int_value();
        chk(g.st(db).delete(i_del, None, false))?;
        return Ok(0);
    }
    let e_type1 = args[1].value_numeric_type();
    if !g.cfg.b_locale {
        for ii in 0..n_col {
            if t.is_locale_value(&mut args[ii + 2]) {
                return Err((
                    ErrorCode::MISMATCH,
                    Some(b"fts5_locale() requires locale=1".to_vec()),
                ));
            }
        }
    }
    if e_type0 != datatype::INTEGER {
        // INSERT
        if e_conflict == REPLACE && e_type1 == datatype::INTEGER {
            let i_new = args[1].int_value();
            chk(g.st(db).delete(i_new, None, false))?;
        }
        return storage_insert(g, db, args);
    }
    // UPDATE
    let i_old = args[0].int_value();
    let i_new = args[1].int_value();
    let mut b_content = false;
    if t.contentless(true) {
        // fts5ContentlessUpdate
        let mut seen_index = 0;
        let mut seen_index_nc = 0;
        for ii in 0..n_col {
            if !g.cfg.unindexed[ii] {
                if args[ii + 2].nochange() {
                    seen_index_nc += 1;
                } else {
                    seen_index += 1;
                }
            }
        }
        if seen_index == 0 && i_old == i_new {
            b_content = true;
        } else if seen_index_nc > 0 || !g.cfg.b_contentless_delete {
            let f: &[u8] = if g.cfg.b_contentless_delete {
                b"%s a subset of columns on fts5 contentless-delete table: %s"
            } else {
                b"%s contentless fts5 table: %s"
            };
            let m = mprintf(
                f,
                &[
                    Arg::from(&b"cannot UPDATE"[..]),
                    Arg::from(&g.cfg.z_name[..]),
                ],
            );
            return Err((ErrorCode::ERROR, Some(m)));
        }
    }
    let r = if e_type1 != datatype::INTEGER {
        Err((ErrorCode::MISMATCH, None))
    } else if i_old != i_new {
        if e_conflict == REPLACE {
            let mut rc = g.st(db).delete(i_old, None, true);
            if rc == ErrorCode::OK {
                rc = g.st(db).delete(i_new, None, false);
            }
            chk(rc).and_then(|()| storage_insert(g, db, args))
        } else {
            let mut rc = g.st(db).find_delete_row(i_old);
            let mut rowid = 0;
            if rc == ErrorCode::OK {
                match g.st(db).content_insert(false, args) {
                    Ok(r) => rowid = r,
                    Err(e) => rc = e,
                }
            }
            if rc == ErrorCode::OK {
                rc = g.st(db).delete(i_old, None, false);
            }
            if rc == ErrorCode::OK {
                rc = g.st(db).index_insert(args, rowid);
            }
            chk(rc).map(|()| rowid)
        }
    } else if b_content {
        let mut rc = g.st(db).find_delete_row(i_old);
        let mut rowid = 0;
        if rc == ErrorCode::OK {
            match g.st(db).content_insert(true, args) {
                Ok(r) => rowid = r,
                Err(e) => rc = e,
            }
        }
        chk(rc).map(|()| rowid)
    } else {
        let rc = g.st(db).delete(i_old, None, true);
        chk(rc).and_then(|()| storage_insert(g, db, args))
    };
    g.st(db).release_delete_row();
    r
}

/// `fts5StorageInsert`
fn storage_insert(
    g: &mut TableInner,
    db: &mut Connection,
    args: &mut [Mem],
) -> Result<i64, UpdErr> {
    let rowid = g
        .st(db)
        .content_insert(false, args)
        .map_err(|rc| (rc, None))?;
    chk(g.st(db).index_insert(args, rowid))?;
    Ok(rowid)
}

/// `fts5SpecialInsert`
fn special_insert(
    t: &Arc<Table>,
    g: &mut TableInner,
    db: &mut Connection,
    cmd: &[u8],
    val: &mut Mem,
) -> Result<(), UpdErr> {
    let is = |s: &str| str_icmp(s.as_bytes(), cmd) == 0;
    let mut b_load_config = false;
    let mut rc;
    if is("delete-all") {
        if g.cfg.e_content == CONTENT_NORMAL {
            return Err((
                ErrorCode::ERROR,
                Some(b"'delete-all' may only be used with a contentless or external content fts5 table".to_vec()),
            ));
        }
        rc = g.st(db).delete_all();
        b_load_config = true;
    } else if is("rebuild") {
        if t.contentless(true) {
            return Err((
                ErrorCode::ERROR,
                Some(b"'rebuild' may not be used with a contentless fts5 table".to_vec()),
            ));
        }
        rc = g.st(db).rebuild();
        b_load_config = true;
    } else if is("optimize") {
        rc = g.st(db).optimize();
    } else if is("merge") {
        let n = val.int_value() as i32;
        rc = g.st(db).merge(n);
    } else if is("integrity-check") {
        let n = val.int_value() as i32;
        rc = g.st(db).integrity(n);
    } else if is("flush") {
        rc = t.flush_to_disk(g, db);
    } else {
        rc = t.flush_to_disk(g, db);
        if rc == ErrorCode::OK {
            rc = g.ix(db).load_config();
        }
        let mut b_error = false;
        if rc == ErrorCode::OK {
            let (r, bad) = g.cfg.set_value(cmd, val);
            rc = r;
            b_error = bad;
        }
        if rc == ErrorCode::OK {
            if b_error {
                rc = ErrorCode::ERROR;
            } else {
                rc = g.st(db).config_value(cmd, Some(val), 0);
            }
        }
    }
    if rc == ErrorCode::OK && b_load_config {
        g.cfg.i_cookie -= 1;
        rc = g.ix(db).load_config();
    }
    chk(rc)
}

// ---------------------------------------------------------------------------
// Cursors
// ---------------------------------------------------------------------------

/// `Fts5Sorter`
struct Sorter {
    stmt: Statement,
    rowid: i64,
    /// `aPoslist` (a copy of the blob after its offsets).
    poslist: Vec<u8>,
    /// `aIdx`: the end offset of each phrase's list in `poslist`.
    idx: Vec<usize>,
}

/// `Fts5Cursor`
pub(crate) struct CursorState {
    pub(crate) table: Arc<Table>,
    /// `iCsrId`
    id: i64,
    e_plan: i32,
    b_desc: bool,
    i_first: i64,
    i_last: i64,
    /// `pStmt`
    stmt: Option<Statement>,
    expr: Option<Arc<Mutex<Fts5Expr>>>,
    sorter: Option<Sorter>,
    flags: i32,
    i_special: i64,
    z_rank: Vec<u8>,
    z_rank_args: Option<Vec<u8>>,
    /// `pRank`
    rank: Option<Arc<AuxEntry>>,
    /// `apRankArg` (copies of the values; C keeps their statement).
    rank_args: Vec<Mem>,
    /// `pAux`: the auxiliary function being called.
    aux: usize,
    /// `pAuxdata`
    auxdata: Vec<(usize, Box<dyn Any + Send>)>,
    /// `aInst`: phrase, column and offset of each instance.
    inst: Vec<[i32; 3]>,
    /// `aColumnSize`
    column_size: Vec<i32>,
    /// `fts5NewTransaction` of `xOpen`, done at the first `xFilter`
    /// (which has the connection).
    pending_reset: bool,
    reseek: Arc<AtomicBool>,
}

impl CursorState {
    fn new(
        table: Arc<Table>,
        id: i64,
        reseek: Arc<AtomicBool>,
        pending_reset: bool,
    ) -> CursorState {
        let n_col = table.cols.len();
        CursorState {
            table,
            id,
            e_plan: 0,
            b_desc: false,
            i_first: 0,
            i_last: 0,
            stmt: None,
            expr: None,
            sorter: None,
            flags: 0,
            i_special: 0,
            z_rank: Vec::new(),
            z_rank_args: None,
            rank: None,
            rank_args: Vec::new(),
            aux: 0,
            auxdata: Vec::new(),
            inst: Vec::new(),
            column_size: vec![0; n_col],
            pending_reset,
            reseek,
        }
    }

    fn expr(&self) -> MutexGuard<'_, Fts5Expr> {
        lk(self.expr.as_ref().expect("an expression"))
    }

    /// `sqlite3Fts5ExprPhraseCount` (0 without an expression).
    fn n_phrase(&self) -> usize {
        self.expr.as_ref().map_or(0, |x| lk(x).phrase_count())
    }

    fn table(&self) -> Result<MutexGuard<'_, TableInner>, ErrorCode> {
        self.table.lock()
    }

    /// `fts5CsrNewrow`
    fn newrow(&mut self) {
        self.flags |=
            CSR_REQUIRE_CONTENT | CSR_REQUIRE_DOCSIZE | CSR_REQUIRE_INST | CSR_REQUIRE_POSLIST;
    }

    /// `fts5StmtType`
    fn stmt_type(&self) -> usize {
        if self.e_plan == PLAN_SCAN {
            if self.b_desc {
                stmt::SCAN_DESC
            } else {
                stmt::SCAN_ASC
            }
        } else {
            stmt::LOOKUP
        }
    }

    /// `fts5FreeCursorComponents`
    fn free_components(&mut self, db: &mut Connection) {
        self.inst.clear();
        let e = self.stmt_type();
        let st = self.stmt.take();
        let expr = self.expr.take();
        if let Ok(mut g) = self.table.lock() {
            if let Some(st) = st {
                g.st(db).release_stmt(e, st);
            }
            if self.e_plan != PLAN_SOURCE {
                if let Some(x) = expr {
                    if let Ok(m) = Arc::try_unwrap(x) {
                        m.into_inner()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .close(&mut g.ix(db));
                    }
                }
            }
            g.ix(db).close_reader();
        }
        if let Some(s) = self.sorter.take() {
            s.stmt.finalize(db);
        }
        self.auxdata.clear();
        self.rank_args.clear();
        self.e_plan = 0;
        self.b_desc = false;
        self.i_first = 0;
        self.i_last = 0;
        self.flags = 0;
        self.i_special = 0;
        self.z_rank.clear();
        self.z_rank_args = None;
        self.rank = None;
        self.aux = 0;
    }

    /// `fts5CursorRowid`
    fn rowid(&mut self, db: &mut Connection) -> i64 {
        if let Some(s) = &self.sorter {
            s.rowid
        } else if self.e_plan >= PLAN_SCAN {
            self.stmt.as_mut().map_or(0, |s| s.column_int64(db, 0))
        } else {
            self.expr().rowid()
        }
    }

    /// `fts5SorterNext`
    fn sorter_next(&mut self, db: &mut Connection) -> ErrorCode {
        let n_phrase = self.n_phrase();
        let s = self.sorter.as_mut().expect("a sorter");
        match step(&mut s.stmt, db) {
            ErrorCode::DONE => {
                self.flags |= CSR_EOF | CSR_REQUIRE_CONTENT;
                ErrorCode::OK
            }
            ErrorCode::ROW => {
                s.rowid = s.stmt.column_int64(db, 0);
                let blob = s.stmt.column_blob(db, 1).unwrap_or_default();
                if !blob.is_empty() {
                    let mut a = 0usize;
                    let mut i_off = 0usize;
                    s.idx.resize(n_phrase.max(1), 0);
                    for i in 0..n_phrase.saturating_sub(1) {
                        let v = fast_get_varint32(&blob, &mut a);
                        i_off += v as usize;
                        s.idx[i] = i_off;
                    }
                    if n_phrase > 0 {
                        s.idx[n_phrase - 1] = blob.len().saturating_sub(a);
                    }
                    s.poslist = blob[a.min(blob.len())..].to_vec();
                }
                self.newrow();
                ErrorCode::OK
            }
            rc => rc,
        }
    }

    /// `fts5CursorReseek`: whether the row is to be skipped.
    fn reseek(&mut self, db: &mut Connection) -> Result<bool, ErrorCode> {
        if !(self.e_plan == PLAN_MATCH && self.reseek.swap(false, Ordering::Relaxed)) {
            return Ok(false);
        }
        let mut skip = false;
        let b_desc = self.b_desc;
        let i_last = self.i_last;
        let mut g = self.table()?;
        let mut x = self.expr();
        let i_rowid = x.rowid();
        let rc = x.first(&mut g.ix(db), i_rowid, i_last, b_desc);
        if rc == ErrorCode::OK && i_rowid != x.rowid() {
            skip = true;
        }
        let eof = x.eof();
        drop(x);
        drop(g);
        self.newrow();
        if eof {
            self.flags |= CSR_EOF;
            skip = true;
        }
        if rc != ErrorCode::OK {
            return Err(rc);
        }
        Ok(skip)
    }

    /// `fts5NextMethod`
    fn next(&mut self, db: &mut Connection) -> VtabResult<()> {
        if self.e_plan == PLAN_MATCH && self.table.b_tokendata {
            self.expr().clear_tokens(self.table.e_detail);
        }
        if self.e_plan < 3 {
            match self.reseek(db) {
                Err(rc) => return Err(VtabError::code(rc)),
                Ok(true) => return Ok(()),
                Ok(false) => {}
            }
            let i_last = self.i_last;
            let (rc, eof) = {
                let mut g = self.table().map_err(VtabError::code)?;
                let mut x = self.expr();
                let rc = x.next(&mut g.ix(db), i_last);
                (rc, x.eof())
            };
            if eof {
                self.flags |= CSR_EOF;
            }
            self.newrow();
            if rc != ErrorCode::OK {
                return Err(VtabError::code(rc));
            }
            return Ok(());
        }
        match self.e_plan {
            PLAN_SPECIAL => {
                self.flags |= CSR_EOF;
                Ok(())
            }
            PLAN_SORTED_MATCH => match self.sorter_next(db) {
                ErrorCode::OK => Ok(()),
                rc => Err(VtabError::code(rc)),
            },
            _ => {
                let s = self.stmt.as_mut().expect("a statement");
                self.table.b_lock.fetch_add(1, Ordering::Relaxed);
                let r = step(s, db);
                self.table.b_lock.fetch_sub(1, Ordering::Relaxed);
                if r != ErrorCode::ROW {
                    self.flags |= CSR_EOF;
                    let rc = s.reset(db);
                    if rc != ErrorCode::OK {
                        return Err(verr(rc, Some(db.errmsg())));
                    }
                } else {
                    self.flags |= CSR_REQUIRE_DOCSIZE;
                }
                Ok(())
            }
        }
    }

    /// `fts5CursorFirst`
    fn first(&mut self, db: &mut Connection, b_desc: bool) -> ErrorCode {
        let (i_first, i_last) = (self.i_first, self.i_last);
        let (rc, eof) = {
            let mut g = match self.table() {
                Ok(g) => g,
                Err(rc) => return rc,
            };
            let mut x = self.expr();
            let rc = x.first(&mut g.ix(db), i_first, i_last, b_desc);
            (rc, x.eof())
        };
        if eof {
            self.flags |= CSR_EOF;
        }
        self.newrow();
        rc
    }

    /// `fts5CursorFirstSorted`
    fn first_sorted(&mut self, db: &mut Connection, b_desc: bool) -> VtabResult<()> {
        let t = self.table.clone();
        let (z_db, z_name) = {
            let g = self.table().map_err(VtabError::code)?;
            (g.cfg.z_db.clone(), g.cfg.z_name.clone())
        };
        let args = self.z_rank_args.clone();
        let sql = mprintf(
            b"SELECT rowid, rank FROM %Q.%Q ORDER BY %s(\"%w\"%s%s) %s",
            &[
                Arg::from(&z_db[..]),
                Arg::from(&z_name[..]),
                Arg::from(&self.z_rank[..]),
                Arg::from(&z_name[..]),
                Arg::from(if args.is_some() { &b", "[..] } else { &b""[..] }),
                Arg::from(args.as_deref().unwrap_or(b"")),
                Arg::from(if b_desc { &b"DESC"[..] } else { &b"ASC"[..] }),
            ],
        );
        let st = match db.prepare_v3(&sql, prep::PERSISTENT) {
            Ok((Some(s), _)) => s,
            Ok((None, _)) => return Err(VtabError::code(ErrorCode::ERROR)),
            Err(rc) => return Err(verr(rc, Some(db.errmsg()))),
        };
        self.sorter = Some(Sorter {
            stmt: st,
            rowid: 0,
            poslist: Vec::new(),
            idx: Vec::new(),
        });
        *lk(&t.sort) = Some(SortSource {
            expr: self.expr.clone().expect("an expression"),
            b_desc: self.b_desc,
            i_first: self.i_first,
            i_last: self.i_last,
        });
        let rc = self.sorter_next(db);
        *lk(&t.sort) = None;
        if rc != ErrorCode::OK {
            // (The error of the sorting statement is not copied: the
            // message is the one the table kept, if any.)
            if let Some(s) = self.sorter.take() {
                s.stmt.finalize(db);
            }
            return Err(VtabError::code(rc));
        }
        Ok(())
    }

    /// `fts5SpecialMatch`
    fn special_match(&mut self, query: &[u8]) -> VtabResult<()> {
        let z = &query[query.iter().position(|&c| c != b' ').unwrap_or(query.len())..];
        let n = z
            .iter()
            .position(|&c| c == b' ' || c == 0)
            .unwrap_or(z.len());
        self.e_plan = PLAN_SPECIAL;
        let w = &z[..n];
        if n == 5 && str_icmp(w, b"reads") == 0 {
            let t = self.table.clone();
            let g = t.lock().map_err(VtabError::code)?;
            self.i_special = i64::from(g.index.reads());
        } else if n == 2 && str_icmp(w, b"id") == 0 {
            self.i_special = self.id;
        } else {
            return Err(VtabError::error(mprintf(
                b"unknown special query: %.*s",
                &[Arg::Int(n as i64), Arg::from(w)],
            )));
        }
        Ok(())
    }

    /// `fts5FindRankFunction`
    fn find_rank_function(&mut self, db: &mut Connection) -> VtabResult<()> {
        if let Some(args) = self.z_rank_args.clone() {
            let sql = mprintf(b"SELECT %s", &[Arg::from(&args[..])]);
            match db.prepare_v3(&sql, prep::PERSISTENT) {
                Ok((Some(mut st), _)) => {
                    if step(&mut st, db) == ErrorCode::ROW {
                        let n = st.column_count();
                        self.rank_args = (0..n).map(|i| st.column_value(db, i)).collect();
                        st.finalize(db);
                    } else {
                        let rc = st.finalize(db);
                        return Err(VtabError::code(if rc == ErrorCode::OK {
                            ErrorCode::ERROR
                        } else {
                            rc
                        }));
                    }
                }
                Ok((None, _)) => {}
                Err(rc) => return Err(VtabError::code(rc)),
            }
        }
        match self.table.global.find_aux(&self.z_rank) {
            Some(a) => {
                self.rank = Some(a);
                Ok(())
            }
            None => Err(VtabError::error(mprintf(
                b"no such function: %s",
                &[Arg::from(&self.z_rank[..])],
            ))),
        }
    }

    /// `fts5CursorParseRank`
    fn parse_rank(&mut self, g: &TableInner, rank: Option<&mut Mem>) -> VtabResult<()> {
        match rank {
            Some(v) => {
                let is_null = v.value_type() == datatype::NULL;
                let z = v.value_text(Encoding::Utf8).map(<[u8]>::to_vec);
                let parsed = if z.is_none() {
                    if is_null {
                        None
                    } else {
                        Some((Vec::new(), None))
                    }
                } else {
                    parse_rank(z.as_deref())
                };
                match parsed {
                    Some((r, a)) => {
                        self.z_rank = r;
                        self.z_rank_args = a;
                        Ok(())
                    }
                    None => Err(VtabError::error(mprintf(
                        b"parse error in rank function: %s",
                        &[Arg::from(z.as_deref().unwrap_or(b""))],
                    ))),
                }
            }
            None => {
                if let Some(r) = &g.cfg.z_rank {
                    self.z_rank = r.clone();
                    self.z_rank_args = g.cfg.z_rank_args.clone();
                } else {
                    self.z_rank = DEFAULT_RANK.to_vec();
                    self.z_rank_args = None;
                }
                Ok(())
            }
        }
    }

    /// `fts5SeekCursor`
    fn seek(&mut self, db: &mut Connection, b_errormsg: bool) -> VtabResult<()> {
        if self.stmt.is_none() {
            let e = self.stmt_type();
            let t = self.table.clone();
            let mut g = t.lock().map_err(VtabError::code)?;
            match g.st(db).take_stmt(e) {
                Ok(s) => self.stmt = Some(s),
                Err((rc, m)) => return Err(verr(rc, if b_errormsg { m } else { None })),
            }
        }
        if self.flags & CSR_REQUIRE_CONTENT != 0 {
            let rowid = self.rowid(db);
            let t = self.table.clone();
            let s = self.stmt.as_mut().expect("a statement");
            s.reset(db);
            s.bind_int64(db, 1, rowid);
            t.b_lock.fetch_add(1, Ordering::Relaxed);
            let r = step(s, db);
            t.b_lock.fetch_sub(1, Ordering::Relaxed);
            if r == ErrorCode::ROW {
                self.flags &= !CSR_REQUIRE_CONTENT;
            } else {
                let rc = s.reset(db);
                if rc == ErrorCode::OK {
                    return Err(verr(
                        ErrorCode::CORRUPT_VTAB,
                        Some(mprintf(
                            b"fts5: missing row %lld from content table %s",
                            &[Arg::Int(rowid), Arg::from(&t.z_content[..])],
                        )),
                    ));
                }
                return Err(verr(rc, if b_errormsg { Some(db.errmsg()) } else { None }));
            }
        }
        Ok(())
    }

    /// `fts5TextFromStmt`: the text of column `i_col` of the content row
    /// and its locale.
    #[allow(clippy::type_complexity)]
    fn text_from_stmt(
        &mut self,
        db: &mut Connection,
        i_col: usize,
    ) -> Result<(Option<Vec<u8>>, Option<Vec<u8>>), ErrorCode> {
        let t = self.table.clone();
        let s = self.stmt.as_mut().expect("a statement");
        let mut v = s.column_value(db, i_col as i32 + 1);
        if t.b_locale && t.e_content == CONTENT_EXTERNAL && t.is_locale_value(&mut v) {
            let (text, loc) = decode_locale_value(&mut v)?;
            return Ok((Some(text), Some(loc)));
        }
        let text = v.value_text(Encoding::Utf8).map(<[u8]>::to_vec);
        let mut loc = None;
        if t.b_locale && t.e_content == CONTENT_NORMAL {
            loc = s.column_text(db, (i_col + 1 + t.cols.len()) as i32);
        }
        Ok((text, loc))
    }

    /// `fts5CsrPoslist`: a copy of phrase `i`'s position list.
    fn csr_poslist(&mut self, db: &mut Connection, i_phrase: i32) -> Result<Vec<u8>, ErrorCode> {
        let b_live = self.sorter.is_none();
        let t = self.table.clone();
        let n_phrase = self.n_phrase();
        if i_phrase < 0 || i_phrase as usize >= n_phrase {
            return Err(ErrorCode::RANGE);
        }
        if t.e_detail != DETAIL_FULL && t.contentless(true) {
            return Ok(Vec::new());
        }
        let mut rc = ErrorCode::OK;
        if self.flags & CSR_REQUIRE_POSLIST != 0 {
            if t.e_detail != DETAIL_FULL {
                let mut pops = self.expr().clear_poslists(b_live);
                if let Err(e) = self.seek(db, false) {
                    rc = e.code;
                }
                let mut i = 0;
                while i < t.cols.len() && rc == ErrorCode::OK {
                    match self.text_from_stmt(db, i) {
                        Ok((z, loc)) => {
                            let mut g = t.lock()?;
                            g.cfg.set_locale(loc.as_deref());
                            let mut x = self.expr();
                            rc = x.populate_poslists(
                                &mut g.ix(db),
                                &mut pops,
                                i as i32,
                                z.as_deref().unwrap_or(b""),
                            );
                            drop(x);
                            g.cfg.set_locale(None);
                        }
                        Err(e) => rc = e,
                    }
                    i += 1;
                }
                if let Some(s) = &self.sorter {
                    let r = s.rowid;
                    self.expr().check_poslists(r);
                }
            }
            self.flags &= !CSR_REQUIRE_POSLIST;
        }
        if rc != ErrorCode::OK {
            return Err(rc);
        }
        let ip = i_phrase as usize;
        if let (Some(s), true) = (&self.sorter, t.e_detail == DETAIL_FULL) {
            let i1 = if ip == 0 { 0 } else { s.idx[ip - 1] };
            let i2 = s.idx[ip];
            return Ok(s.poslist.get(i1..i2.max(i1)).unwrap_or_default().to_vec());
        }
        Ok(self.expr().poslist(ip).0.to_vec())
    }

    /// `fts5CacheInstArray`
    fn cache_inst_array(&mut self, db: &mut Connection) -> ErrorCode {
        let n_col = self.table.cols.len() as i32;
        let n_iter = self.n_phrase();
        let mut lists = Vec::with_capacity(n_iter);
        let mut rc = ErrorCode::OK;
        for i in 0..n_iter {
            match self.csr_poslist(db, i as i32) {
                Ok(l) => lists.push(l),
                Err(e) => {
                    rc = e;
                    break;
                }
            }
        }
        self.inst.clear();
        if rc == ErrorCode::OK {
            let mut it: Vec<PoslistReader> = lists.iter().map(|l| PoslistReader::new(l)).collect();
            loop {
                let mut best: Option<usize> = None;
                for (i, r) in it.iter().enumerate() {
                    if !r.b_eof && best.map_or(true, |b| r.i_pos < it[b].i_pos) {
                        best = Some(i);
                    }
                }
                let Some(b) = best else {
                    break;
                };
                let pos = it[b].i_pos;
                let col = pos2column(pos);
                self.inst.push([b as i32, col, pos2offset(pos)]);
                if col >= n_col {
                    rc = ErrorCode::CORRUPT_VTAB;
                    break;
                }
                it[b].next(&lists[b]);
            }
        }
        self.flags &= !CSR_REQUIRE_INST;
        rc
    }

    fn ensure_inst(&mut self, db: &mut Connection) -> Result<(), ErrorCode> {
        if self.flags & CSR_REQUIRE_INST != 0 {
            let rc = self.cache_inst_array(db);
            if rc != ErrorCode::OK {
                return Err(rc);
            }
        }
        Ok(())
    }

    /// `fts5PoslistBlob`
    fn poslist_blob(&mut self, db: &mut Connection) -> Mem {
        let n_phrase = self.n_phrase();
        let mut val = Vec::new();
        match self.table.e_detail {
            DETAIL_FULL => {
                let x = self.expr();
                for i in 0..n_phrase.saturating_sub(1) {
                    super::append_varint(&mut val, x.poslist(i).1 as i64);
                }
                for i in 0..n_phrase {
                    val.extend_from_slice(x.poslist(i).0);
                }
            }
            DETAIL_COLUMNS => {
                let x = self.expr();
                for i in 0..n_phrase.saturating_sub(1) {
                    super::append_varint(&mut val, x.phrase_collist(i).len() as i64);
                }
                for i in 0..n_phrase {
                    val.extend(x.phrase_collist(i));
                }
            }
            _ => {}
        }
        let _ = db;
        Mem::from_blob(&val)
    }
}

/// The cursor object (`sqlite3_vtab_cursor`).
struct Fts5Cursor(Arc<Mutex<CursorState>>);

impl Fts5Cursor {
    fn state(&self) -> VtabResult<MutexGuard<'_, CursorState>> {
        match self.0.try_lock() {
            Ok(g) => Ok(g),
            Err(std::sync::TryLockError::Poisoned(p)) => Ok(p.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) => Err(VtabError::code(ErrorCode::LOCKED)),
        }
    }
}

/// `fts5GetRowidLimit`
fn rowid_limit(v: Option<&mut Mem>, dflt: i64) -> i64 {
    if let Some(v) = v {
        if v.value_numeric_type() == datatype::INTEGER {
            return v.int_value();
        }
    }
    dflt
}

impl VTabCursor for Fts5Cursor {
    /// `fts5FilterMethod`
    fn filter(
        &mut self,
        db: &mut Connection,
        idx_num: i32,
        idx_str: Option<&[u8]>,
        args: &mut [Mem],
    ) -> VtabResult<()> {
        let mut c = self.state()?;
        let t = c.table.clone();
        if c.pending_reset {
            c.pending_reset = false;
            let mut g = t.lock().map_err(VtabError::code)?;
            let rc = g.st(db).reset();
            if rc != ErrorCode::OK {
                return Err(VtabError::code(rc));
            }
        }
        if c.e_plan != 0 {
            c.free_components(db);
        }
        c.reseek.store(false, Ordering::Relaxed);
        let (saved_insttoken, saved_capture) = {
            let mut g = t.lock().map_err(VtabError::code)?;
            let saved = (g.cfg.b_prefix_insttoken, g.cfg.capture_err);
            g.capture();
            saved
        };
        let mut r = filter(&mut c, &t, db, idx_num, idx_str.unwrap_or(b""), args);
        if let Ok(mut g) = t.lock() {
            g.cfg.b_prefix_insttoken = saved_insttoken;
            g.cfg.set_locale(None);
            let m = g.uncapture();
            g.cfg.capture_err = saved_capture;
            if let Err(e) = &mut r {
                if e.msg.is_none() {
                    e.msg = m;
                }
            }
        }
        r
    }

    fn next(&mut self, db: &mut Connection) -> VtabResult<()> {
        self.state()?.next(db)
    }

    fn eof(&self) -> bool {
        self.state().map_or(true, |c| c.flags & CSR_EOF != 0)
    }

    /// `fts5ColumnMethod`
    fn column(&mut self, db: &mut Connection, ctx: &mut FuncContext<'_>, i: i32) -> VtabResult<()> {
        let mut c = self.state()?;
        let t = c.table.clone();
        let n_col = t.cols.len() as i32;
        if c.e_plan == PLAN_SPECIAL {
            if i == n_col {
                ctx.result_int(c.i_special);
            }
            return Ok(());
        }
        if i == n_col {
            ctx.result_int(c.id);
        } else if i == n_col + 1 {
            if c.e_plan == PLAN_SOURCE {
                let m = c.poslist_blob(db);
                ctx.result_value(&m);
            } else if c.e_plan == PLAN_MATCH || c.e_plan == PLAN_SORTED_MATCH {
                if c.rank.is_none() {
                    c.find_rank_function(db)?;
                }
                let aux = c.rank.clone().expect("a rank function");
                let mut args = c.rank_args.clone();
                match api_invoke(&aux, &mut c, db, &mut args) {
                    Ok(m) => ctx.result_value(&m),
                    Err((rc, Some(msg))) if rc == ErrorCode::ERROR => ctx.result_error(&msg),
                    Err((rc, Some(msg))) => {
                        ctx.result_error(&msg);
                        ctx.result_error_code(rc);
                    }
                    Err((rc, None)) => ctx.result_error_code(rc),
                }
            }
        } else if !ctx.vtab_nochange() && t.e_content != CONTENT_NONE {
            c.seek(db, true)?;
            let s = c.stmt.as_mut().expect("a statement");
            let mut v = s.column_value(db, i + 1);
            if t.b_locale && t.e_content == CONTENT_EXTERNAL && t.is_locale_value(&mut v) {
                let (text, _) = decode_locale_value(&mut v).map_err(VtabError::code)?;
                ctx.result_text(&text);
            } else {
                ctx.result_value(&v);
            }
        }
        Ok(())
    }

    fn rowid(&mut self, db: &mut Connection) -> VtabResult<i64> {
        let mut c = self.state()?;
        if c.e_plan == PLAN_SPECIAL {
            return Ok(0);
        }
        Ok(c.rowid(db))
    }

    /// `fts5CloseMethod`
    fn close(&mut self, db: &mut Connection) {
        if let Ok(mut c) = self.state() {
            c.free_components(db);
            let id = c.id;
            c.table.global.lock().cursors.retain(|e| e.id != id);
        }
    }
}

/// The body of `fts5FilterMethod`.
fn filter(
    c: &mut CursorState,
    t: &Arc<Table>,
    db: &mut Connection,
    idx_num: i32,
    idx_str: &[u8],
    args: &mut [Mem],
) -> VtabResult<()> {
    let mut i_idx = 0usize;
    let mut rank: Option<usize> = None;
    let (mut row_eq, mut row_le, mut row_ge): (Option<usize>, Option<usize>, Option<usize>) =
        (None, None, None);
    let mut expr: Option<Fts5Expr> = None;
    let read_col = |i_idx: &mut usize| -> i32 {
        let mut i_col = 0i32;
        loop {
            i_col = i_col * 10
                + i32::from(
                    idx_str
                        .get(*i_idx)
                        .copied()
                        .unwrap_or(b'0')
                        .wrapping_sub(b'0'),
                );
            *i_idx += 1;
            if !idx_str.get(*i_idx).is_some_and(u8::is_ascii_digit) {
                break;
            }
        }
        i_col
    };
    for (i, arg) in args.iter_mut().enumerate() {
        let ch = idx_str.get(i_idx).copied().unwrap_or(b'>');
        i_idx += 1;
        match ch {
            b'r' => rank = Some(i),
            b'M' => {
                // fts5ExtractExprText
                let (text, loc) = if t.is_locale_value(arg) {
                    let (tx, l) = decode_locale_value(arg).map_err(VtabError::code)?;
                    (tx, Some(l))
                } else {
                    (
                        arg.value_text(Encoding::Utf8)
                            .map(<[u8]>::to_vec)
                            .unwrap_or_default(),
                        None,
                    )
                };
                let insttoken = arg.value_subtype() == INSTTOKEN_SUBTYPE;
                let i_col = read_col(&mut i_idx);
                if text.first() == Some(&b'*') {
                    return c.special_match(&text[1..]);
                }
                let mut g = t.lock().map_err(VtabError::code)?;
                if insttoken {
                    g.cfg.b_prefix_insttoken = true;
                }
                let has_loc = loc.is_some();
                if has_loc {
                    g.cfg.set_locale(loc.as_deref());
                }
                let r = Fts5Expr::new(&mut g.cfg, false, i_col, &text);
                if has_loc {
                    g.cfg.set_locale(None);
                }
                match r {
                    Ok(x) => expr = Fts5Expr::and(expr, Some(x)),
                    Err((rc, m)) => return Err(verr(rc, m)),
                }
            }
            b'L' | b'G' => {
                let b_glob = ch == b'G';
                let text = arg.value_text(Encoding::Utf8).map(<[u8]>::to_vec);
                let i_col = read_col(&mut i_idx);
                if let Some(text) = text {
                    let mut g = t.lock().map_err(VtabError::code)?;
                    match Fts5Expr::pattern(&mut g.cfg, b_glob, i_col, &text) {
                        Ok(x) => expr = Fts5Expr::and(expr, x),
                        Err((rc, m)) => return Err(verr(rc, m)),
                    }
                }
            }
            b'=' => row_eq = Some(i),
            b'<' => row_le = Some(i),
            _ => row_ge = Some(i),
        }
    }
    let b_order_by_rank = idx_num & BI_ORDER_RANK != 0;
    let b_desc = idx_num & BI_ORDER_DESC != 0;
    c.b_desc = b_desc;
    if row_eq.is_some() {
        row_le = row_eq;
        row_ge = row_eq;
    }
    let le = rowid_limit(row_le.map(|i| &mut args[i]), i64::MAX);
    let ge = rowid_limit(row_ge.map(|i| &mut args[i]), i64::MIN);
    if b_desc {
        c.i_first = le;
        c.i_last = ge;
    } else {
        c.i_last = le;
        c.i_first = ge;
    }
    {
        let mut g = t.lock().map_err(VtabError::code)?;
        let rc = g.ix(db).load_config();
        if rc != ErrorCode::OK {
            return Err(VtabError::code(rc));
        }
    }
    let sort = lk(&t.sort)
        .as_ref()
        .map(|s| (s.expr.clone(), s.b_desc, s.i_first, s.i_last));
    if let Some((x, sdesc, sfirst, slast)) = sort {
        if sdesc {
            c.i_last = sfirst;
            c.i_first = slast;
        } else {
            c.i_last = slast;
            c.i_first = sfirst;
        }
        c.e_plan = PLAN_SOURCE;
        c.expr = Some(x);
        return match c.first(db, b_desc) {
            ErrorCode::OK => Ok(()),
            rc => Err(VtabError::code(rc)),
        };
    }
    if let Some(x) = expr {
        c.expr = Some(Arc::new(Mutex::new(x)));
        {
            let g = t.lock().map_err(VtabError::code)?;
            c.parse_rank(&g, rank.map(|i| &mut args[i]))?;
        }
        if b_order_by_rank {
            c.e_plan = PLAN_SORTED_MATCH;
            return c.first_sorted(db, b_desc);
        }
        c.e_plan = PLAN_MATCH;
        return match c.first(db, b_desc) {
            ErrorCode::OK => Ok(()),
            rc => Err(VtabError::code(rc)),
        };
    }
    if !t.has_content {
        return Err(VtabError::error(mprintf(
            b"%s: table does not support scanning",
            &[Arg::from(&t.z_name[..])],
        )));
    }
    c.e_plan = if row_eq.is_some() {
        PLAN_ROWID
    } else {
        PLAN_SCAN
    };
    let e = c.stmt_type();
    {
        let mut g = t.lock().map_err(VtabError::code)?;
        match g.st(db).take_stmt(e) {
            Ok(s) => c.stmt = Some(s),
            Err((rc, m)) => return Err(verr(rc, m)),
        }
    }
    let s = c.stmt.as_mut().expect("a statement");
    if let Some(i) = row_eq {
        s.bind_value(db, 1, &args[i]);
    } else {
        s.bind_int64(db, 1, c.i_first);
        s.bind_int64(db, 2, c.i_last);
    }
    c.next(db)
}

// ---------------------------------------------------------------------------
// The API of auxiliary functions
// ---------------------------------------------------------------------------

/// `fts5ApiCallback`: an auxiliary function called from SQL; the first
/// argument is the cursor id.
fn api_callback(
    global: &Arc<Fts5Global>,
    aux: &Arc<AuxEntry>,
    db: &mut Connection,
    args: &mut [Mem],
) -> crate::vdbe::func::ConnFnResult {
    let id = args.first().map_or(0, Mem::int_value);
    let state = global.cursor(id);
    let no_such = || {
        (
            ErrorCode::ERROR,
            mprintf(b"no such cursor: %lld", &[Arg::Int(id)]),
        )
    };
    let Some(state) = state else {
        return Err(no_such());
    };
    let mut c = match state.try_lock() {
        Ok(g) => g,
        Err(std::sync::TryLockError::Poisoned(p)) => p.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => return Err(no_such()),
    };
    if c.e_plan == 0 || c.e_plan == PLAN_SPECIAL {
        return Err(no_such());
    }
    match api_invoke(aux, &mut c, db, &mut args[1..]) {
        Ok(m) => Ok(m),
        Err((rc, m)) => Err((rc, m.unwrap_or_else(|| rc.errstr().as_bytes().to_vec()))),
    }
}

/// `fts5ApiInvoke`
fn api_invoke(
    aux: &Arc<AuxEntry>,
    c: &mut CursorState,
    db: &mut Connection,
    args: &mut [Mem],
) -> AuxResult {
    let saved = c.aux;
    c.aux = aux.id;
    let mut ctx = Fts5Context { db, csr: c };
    let r = aux.func.call(&mut ctx, args);
    c.aux = saved;
    r
}

/// `Fts5PhraseIter`: walks the instances or columns of a phrase in the
/// current row.
#[derive(Debug, Clone, Default)]
pub struct PhraseIter {
    a: Vec<u8>,
    i: usize,
}

/// `Fts5Context` with `Fts5ExtensionApi`: what an auxiliary function sees
/// of the row it is called for.
pub struct Fts5Context<'a> {
    db: &'a mut Connection,
    csr: &'a mut CursorState,
}

impl std::fmt::Debug for Fts5Context<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Fts5Context")
            .field("cursor", &self.csr.id)
            .finish_non_exhaustive()
    }
}

impl Fts5Context<'_> {
    /// `xColumnCount`
    pub fn column_count(&self) -> i32 {
        self.csr.table.cols.len() as i32
    }

    /// `xRowCount`: the number of rows in the table.
    pub fn row_count(&mut self) -> Result<i64, ErrorCode> {
        let mut g = self.csr.table()?;
        let mut n = 0;
        match g.st(self.db).row_count(&mut n) {
            ErrorCode::OK => Ok(n),
            rc => Err(rc),
        }
    }

    /// `xColumnTotalSize`: the tokens in column `i_col` (all columns if
    /// negative) of all rows.
    pub fn column_total_size(&mut self, i_col: i32) -> Result<i64, ErrorCode> {
        let mut g = self.csr.table()?;
        let mut n = 0;
        match g.st(self.db).size(i_col, &mut n) {
            ErrorCode::OK => Ok(n),
            rc => Err(rc),
        }
    }

    /// `xTokenize_v2`: tokenize `text` with the table's tokenizer.
    pub fn tokenize(
        &mut self,
        text: &[u8],
        locale: Option<&[u8]>,
        x_token: &mut TokenFn<'_>,
    ) -> ErrorCode {
        let mut g = match self.csr.table() {
            Ok(g) => g,
            Err(rc) => return rc,
        };
        g.cfg.set_locale(locale);
        let rc = g.cfg.tokenize(TOKENIZE_AUX, Some(text), x_token);
        g.cfg.set_locale(None);
        rc
    }

    /// `xPhraseCount`
    pub fn phrase_count(&self) -> i32 {
        self.csr.n_phrase() as i32
    }

    /// `xPhraseSize`: the tokens in phrase `i`.
    pub fn phrase_size(&self, i: i32) -> i32 {
        self.csr.expr.as_ref().map_or(0, |x| lk(x).phrase_size(i))
    }

    /// `xInstCount`: the phrase instances in the row.
    pub fn inst_count(&mut self) -> Result<i32, ErrorCode> {
        self.csr.ensure_inst(self.db)?;
        Ok(self.csr.inst.len() as i32)
    }

    /// `xInst`: phrase, column and token offset of instance `i`.
    pub fn inst(&mut self, i: i32) -> Result<(i32, i32, i32), ErrorCode> {
        self.csr.ensure_inst(self.db)?;
        match self
            .csr
            .inst
            .get(usize::try_from(i).map_err(|_| ErrorCode::RANGE)?)
        {
            Some(&[p, c, o]) => Ok((p, c, o)),
            None => Err(ErrorCode::RANGE),
        }
    }

    /// `xRowid`
    pub fn rowid(&mut self) -> i64 {
        self.csr.rowid(self.db)
    }

    /// `xColumnText`: the text of column `i_col` of the row (`None` for
    /// NULL, or a contentless table).
    pub fn column_text(&mut self, i_col: i32) -> Result<Option<Vec<u8>>, ErrorCode> {
        let t = self.csr.table.clone();
        if i_col < 0 || i_col as usize >= t.cols.len() {
            return Err(ErrorCode::RANGE);
        }
        if t.contentless(false) {
            return Ok(None);
        }
        self.csr.seek(self.db, false).map_err(|e| e.code)?;
        Ok(self.csr.text_from_stmt(self.db, i_col as usize)?.0)
    }

    /// `xColumnSize`: the tokens in column `i_col` (all columns if
    /// negative) of the row.
    pub fn column_size(&mut self, i_col: i32) -> Result<i32, ErrorCode> {
        let t = self.csr.table.clone();
        let n_col = t.cols.len();
        let mut rc = ErrorCode::OK;
        if self.csr.flags & CSR_REQUIRE_DOCSIZE != 0 {
            if t.b_columnsize {
                let rowid = self.csr.rowid(self.db);
                let mut sizes = std::mem::take(&mut self.csr.column_size);
                rc = self.csr.table()?.st(self.db).docsize(rowid, &mut sizes);
                self.csr.column_size = sizes;
            } else if !t.has_content || t.e_content == CONTENT_UNINDEXED {
                for i in 0..n_col {
                    if !t.unindexed[i] {
                        self.csr.column_size[i] = -1;
                    }
                }
            } else {
                if let Err(e) = self.csr.seek(self.db, false) {
                    rc = e.code;
                }
                let mut i = 0;
                while rc == ErrorCode::OK && i < n_col {
                    if !t.unindexed[i] {
                        self.csr.column_size[i] = 0;
                        match self.csr.text_from_stmt(self.db, i) {
                            Ok((z, loc)) => {
                                let mut n = 0;
                                let mut g = t.lock()?;
                                g.cfg.set_locale(loc.as_deref());
                                rc = g.cfg.tokenize(
                                    TOKENIZE_AUX,
                                    z.as_deref(),
                                    &mut |tf, _, _, _| {
                                        if tf & TOKEN_COLOCATED == 0 {
                                            n += 1;
                                        }
                                        ErrorCode::OK
                                    },
                                );
                                g.cfg.set_locale(None);
                                self.csr.column_size[i] = n;
                            }
                            Err(e) => rc = e,
                        }
                    }
                    i += 1;
                }
            }
            self.csr.flags &= !CSR_REQUIRE_DOCSIZE;
        }
        let r = if i_col < 0 {
            Ok(self.csr.column_size.iter().sum())
        } else if (i_col as usize) < n_col {
            Ok(self.csr.column_size[i_col as usize])
        } else {
            Err(ErrorCode::RANGE)
        };
        if rc != ErrorCode::OK {
            return Err(rc);
        }
        r
    }

    /// `xQueryPhrase`: call `x` for each row matching phrase `i` alone, with
    /// the API of that row; `SQLITE_DONE` from `x` stops early.
    pub fn query_phrase(
        &mut self,
        i: i32,
        x: &mut dyn FnMut(&mut Fts5Context<'_>) -> ErrorCode,
    ) -> ErrorCode {
        let t = self.csr.table.clone();
        let id = {
            let mut g = t.global.lock();
            g.next_id += 1;
            g.next_id
        };
        let mut new = CursorState::new(t.clone(), id, Arc::new(AtomicBool::new(false)), false);
        new.e_plan = PLAN_MATCH;
        new.i_first = i64::MIN;
        new.i_last = i64::MAX;
        let cloned = {
            let g = match t.lock() {
                Ok(g) => g,
                Err(rc) => return rc,
            };
            match self.csr.expr.as_ref() {
                None => Err(ErrorCode::RANGE),
                Some(x) => usize::try_from(i)
                    .map_err(|_| ErrorCode::RANGE)
                    .and_then(|i| lk(x).clone_phrase(&g.cfg, i)),
            }
        };
        let mut rc = match cloned {
            Ok(e) => {
                new.expr = Some(Arc::new(Mutex::new(e)));
                ErrorCode::OK
            }
            Err(rc) => rc,
        };
        if rc == ErrorCode::OK {
            rc = new.first(self.db, false);
            while rc == ErrorCode::OK && new.flags & CSR_EOF == 0 {
                let r = {
                    let mut ctx = Fts5Context {
                        db: self.db,
                        csr: &mut new,
                    };
                    x(&mut ctx)
                };
                if r != ErrorCode::OK {
                    rc = if r == ErrorCode::DONE {
                        ErrorCode::OK
                    } else {
                        r
                    };
                    break;
                }
                rc = match new.next(self.db) {
                    Ok(()) => ErrorCode::OK,
                    Err(e) => e.code,
                };
            }
        }
        new.free_components(self.db);
        rc
    }

    /// `xSetAuxdata`: keep `data` for this function on this cursor.
    pub fn set_auxdata(&mut self, data: Box<dyn Any + Send>) {
        let id = self.csr.aux;
        if let Some(e) = self.csr.auxdata.iter_mut().find(|e| e.0 == id) {
            e.1 = data;
        } else {
            self.csr.auxdata.insert(0, (id, data));
        }
    }

    /// `xGetAuxdata`: the data kept with [`Fts5Context::set_auxdata`].
    pub fn auxdata(&mut self) -> Option<&mut (dyn Any + Send)> {
        let id = self.csr.aux;
        self.csr
            .auxdata
            .iter_mut()
            .find(|e| e.0 == id)
            .map(|e| &mut *e.1)
    }

    /// `xGetAuxdata` with `bClear`: take the data kept.
    pub fn take_auxdata(&mut self) -> Option<Box<dyn Any + Send>> {
        let id = self.csr.aux;
        let i = self.csr.auxdata.iter().position(|e| e.0 == id)?;
        Some(self.csr.auxdata.remove(i).1)
    }

    /// `xPhraseFirst`: an iterator over the instances of phrase `i`, and
    /// the column and offset of the first (-1 when there is none).
    pub fn phrase_first(&mut self, i: i32) -> Result<(PhraseIter, i32, i32), ErrorCode> {
        let a = self.csr.csr_poslist(self.db, i)?;
        let mut it = PhraseIter { a, i: 0 };
        let (mut c, mut o) = (0, 0);
        self.phrase_next(&mut it, &mut c, &mut o);
        Ok((it, c, o))
    }

    /// `xPhraseNext`
    pub fn phrase_next(&self, it: &mut PhraseIter, col: &mut i32, off: &mut i32) {
        if it.i >= it.a.len() {
            *col = -1;
            *off = -1;
            return;
        }
        let mut v = fast_get_varint32(&it.a, &mut it.i) as i32;
        if v == 1 {
            let n_col = self.csr.table.cols.len() as i32;
            v = fast_get_varint32(&it.a, &mut it.i) as i32;
            *col = if v >= n_col { n_col - 1 } else { v };
            *off = 0;
            v = fast_get_varint32(&it.a, &mut it.i) as i32;
        }
        *off += v - 2;
    }

    /// `xPhraseFirstColumn`: an iterator over the columns phrase `i`
    /// appears in, and the first (-1 when there is none).
    pub fn phrase_first_column(&mut self, i: i32) -> Result<(PhraseIter, i32), ErrorCode> {
        let t = self.csr.table.clone();
        let mut col = 0;
        if t.e_detail == DETAIL_COLUMNS {
            let n = self.csr.n_phrase();
            if i < 0 || i as usize >= n {
                return Err(ErrorCode::RANGE);
            }
            let a = if let Some(s) = &self.csr.sorter {
                let ip = i as usize;
                let i1 = if ip == 0 { 0 } else { s.idx[ip - 1] };
                s.poslist
                    .get(i1..s.idx[ip].max(i1))
                    .unwrap_or_default()
                    .to_vec()
            } else {
                self.csr.expr().phrase_collist(i as usize)
            };
            let mut it = PhraseIter { a, i: 0 };
            self.phrase_next_column(&mut it, &mut col);
            Ok((it, col))
        } else {
            let a = self.csr.csr_poslist(self.db, i)?;
            let mut it = PhraseIter { a, i: 0 };
            if it.a.is_empty() {
                col = -1;
            } else if it.a[0] == 0x01 {
                it.i = 1;
                col = fast_get_varint32(&it.a, &mut it.i) as i32;
            }
            Ok((it, col))
        }
    }

    /// `xPhraseNextColumn`
    pub fn phrase_next_column(&self, it: &mut PhraseIter, col: &mut i32) {
        if self.csr.table.e_detail == DETAIL_COLUMNS {
            if it.i >= it.a.len() {
                *col = -1;
            } else {
                let incr = fast_get_varint32(&it.a, &mut it.i) as i32;
                *col += incr - 2;
            }
        } else {
            loop {
                if it.i >= it.a.len() {
                    *col = -1;
                    return;
                }
                if it.a[it.i] == 0x01 {
                    break;
                }
                fast_get_varint32(&it.a, &mut it.i);
            }
            it.i += 1;
            *col = fast_get_varint32(&it.a, &mut it.i) as i32;
        }
    }

    /// `xQueryToken`: token `i_token` of phrase `i_phrase` of the query.
    pub fn query_token(&self, i_phrase: i32, i_token: i32) -> Result<Vec<u8>, ErrorCode> {
        let Some(x) = self.csr.expr.as_ref() else {
            return Err(ErrorCode::RANGE);
        };
        lk(x).query_token(i_phrase, i_token).map(<[u8]>::to_vec)
    }

    /// `xInstToken`: the document token matching token `i_token` of
    /// instance `i_idx`.
    pub fn inst_token(&mut self, i_idx: i32, i_token: i32) -> Result<Option<Vec<u8>>, ErrorCode> {
        self.csr.ensure_inst(self.db)?;
        let Some(&[p, c, o]) = usize::try_from(i_idx)
            .ok()
            .and_then(|i| self.csr.inst.get(i))
        else {
            return Err(ErrorCode::RANGE);
        };
        let rowid = self.csr.rowid(self.db);
        let t = self.csr.table.clone();
        let mut g = t.lock()?;
        let mut x = self.csr.expr();
        x.inst_token(&mut g.ix(self.db), rowid, p, c, o, i_token)
    }

    /// `xColumnLocale`: the locale of column `i_col` of the row.
    pub fn column_locale(&mut self, i_col: i32) -> Result<Option<Vec<u8>>, ErrorCode> {
        let t = self.csr.table.clone();
        if i_col < 0 || i_col as usize >= t.cols.len() {
            return Err(ErrorCode::RANGE);
        }
        if !t.unindexed[i_col as usize] && !t.contentless(true) && t.b_locale {
            self.csr.seek(self.db, false).map_err(|e| e.code)?;
            let (_, loc) = self.csr.text_from_stmt(self.db, i_col as usize)?;
            return Ok(loc);
        }
        Ok(None)
    }
}

// ---------------------------------------------------------------------------
// SQL functions and registration
// ---------------------------------------------------------------------------

/// `fts5LocaleFunc`
fn locale_func(global: &Fts5Global, ctx: &mut FuncContext<'_>, args: &mut [Mem]) {
    let loc = args[0]
        .value_text(Encoding::Utf8)
        .map(<[u8]>::to_vec)
        .unwrap_or_default();
    let text = args[1].value_text(Encoding::Utf8).map(<[u8]>::to_vec);
    if loc.is_empty() {
        match text {
            Some(t) => ctx.result_text(&t),
            None => ctx.result_null(),
        }
    } else {
        let mut b = global.locale_hdr.to_vec();
        b.extend_from_slice(&loc);
        b.push(0);
        b.extend_from_slice(text.as_deref().unwrap_or_default());
        ctx.result_blob(&b);
    }
}

/// The `fts5` module of `fts5Init`.
pub(crate) fn register_module(db: &mut Connection, g: &Arc<Fts5Global>) -> ErrorCode {
    db.create_module("fts5", Some(Arc::new(Fts5Module(g.clone()))))
}

/// The SQL functions of `fts5Init`.
pub(crate) fn register(db: &mut Connection, g: &Arc<Fts5Global>) -> ErrorCode {
    use crate::sql::callback as cb;
    let flags_det = 1 | cb::DETERMINISTIC | cb::INNOCUOUS;
    let gl = g.clone();
    let funcs: Vec<(&str, i32, u32, FuncImpl)> = vec![
        ("fts5", 1, 1, {
            // fts5Fts5Func: fill the slot bound as an "fts5_api_ptr".
            let g = g.clone();
            FuncImpl::Scalar(Arc::new(move |ctx: &mut FuncContext<'_>, a: &mut [Mem]| {
                if let Some(p) = a[0].value_pointer("fts5_api_ptr") {
                    if let Some(slot) = p.downcast_ref::<super::ApiSlot>() {
                        *slot
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(g.clone());
                    }
                }
                ctx.result_null()
            }))
        }),
        (
            "fts5_source_id",
            0,
            flags_det,
            FuncImpl::Scalar(Arc::new(|ctx: &mut FuncContext<'_>, _a: &mut [Mem]| {
                ctx.result_text(super::SOURCE_ID.as_bytes());
            })),
        ),
        (
            "fts5_locale",
            2,
            1 | cb::INNOCUOUS | cb::RESULT_SUBTYPE | cb::SUBTYPE,
            FuncImpl::Scalar(Arc::new(move |ctx: &mut FuncContext<'_>, a: &mut [Mem]| {
                locale_func(&gl, ctx, a)
            })),
        ),
        (
            "fts5_insttoken",
            1,
            1 | cb::INNOCUOUS | cb::RESULT_SUBTYPE,
            FuncImpl::Scalar(Arc::new(|ctx: &mut FuncContext<'_>, a: &mut [Mem]| {
                ctx.result_value(&a[0]);
                ctx.result_subtype(INSTTOKEN_SUBTYPE);
            })),
        ),
    ];
    for (name, n, flags, imp) in funcs {
        if let Err(rc) = db.create_function(name, n, flags, imp, false) {
            return rc;
        }
    }
    ErrorCode::OK
}
