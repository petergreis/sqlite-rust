//! `ext/misc/unionvtab.c`: the virtual tables `unionvtab` (the rows of
//! several tables with disjoint rowid ranges, as one table) and
//! `swarmvtab` (the same over tables in database files it opens itself, at
//! most `maxopen` at a time, with optional `missing` and `openclose` SQL
//! functions called as files are needed, opened and closed).
//!
//! Unlike C, `openclose` is called for the files still open only when the
//! table is dropped or the connection closes, not when the schema is
//! reset: a virtual table is dropped then without its connection.

use std::sync::{Arc, Mutex, MutexGuard};

use sqlite3::connection::Connection;
use sqlite3::error::ErrorCode;
use sqlite3::os::OpenFlags;
use sqlite3::printf::{mprintf, Arg};
use sqlite3::vdbe::func::FuncContext;
use sqlite3::vdbe::mem::Mem;
use sqlite3::vdbe::{Statement, Step};
use sqlite3::vtab::{
    constraint_op as op, scan_flag, CreateKind, IndexInfo, Module, VTab, VTabCursor, VtabError,
    VtabResult,
};

/// `SWARMVTAB_MAX_OPEN`
const MAX_OPEN: i32 = 9;

/// An error: the code and, if there is one, the message.
type Err = (ErrorCode, Option<Vec<u8>>);
type Res<T> = Result<T, Err>;

fn err(rc: ErrorCode, msg: impl Into<Vec<u8>>) -> Err {
    (rc, Some(msg.into()))
}

/// `UnionSrc`
#[derive(Default)]
struct Src {
    /// `zDb` (unionvtab)
    db_name: Option<Vec<u8>>,
    /// `zTab`
    tab: Vec<u8>,
    min: i64,
    max: i64,
    /// `zFile` (swarmvtab)
    file: Option<Vec<u8>>,
    /// `zContext`
    context: Option<Vec<u8>>,
    /// `nUser`: cursors reading it.
    n_user: i32,
    /// `db`: the file opened (swarmvtab).
    conn: Option<Connection>,
}

/// `UnionTab` (what the cursors share with the table).
struct Inner {
    swarm: bool,
    /// `iPK`: the INTEGER PRIMARY KEY column, or -1.
    i_pk: i32,
    srcs: Vec<Src>,
    has_context: bool,
    /// `zSourceStr`: the schema every file's table must have.
    source_str: Option<Vec<u8>>,
    /// `pNotFound`: on the main connection.
    not_found: Option<Statement>,
    /// `pOpenClose`: on the main connection.
    open_close: Option<Statement>,
    /// `pClosable`: the open sources no cursor uses, most recent first.
    closable: Vec<usize>,
    n_open: i32,
    max_open: i32,
}

/// `unionDequote`
fn dequote(z: &[u8]) -> Vec<u8> {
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

/// `sqlite3_stricmp`, with NULLs.
fn stricmp(a: Option<&[u8]>, b: Option<&[u8]>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
        _ => false,
    }
}

fn s(z: &[u8]) -> String {
    String::from_utf8_lossy(z).into_owned()
}

/// `unionPrepare`: "sql error: ..." on failure.
fn prepare(db: &mut Connection, sql: &[u8]) -> Res<Option<Statement>> {
    match db.prepare_v2(sql) {
        Ok((st, _)) => Ok(st),
        Err(rc) => {
            let m = format!("sql error: {}", s(&db.errmsg()));
            Err(err(rc, m))
        }
    }
}

/// `unionFinalize`
fn finalize(db: &mut Connection, st: Option<Statement>) -> Res<()> {
    let rc = st.map_or(ErrorCode::OK, |st| st.finalize(db));
    if rc != ErrorCode::OK {
        return Err(err(rc, db.errmsg()));
    }
    Ok(())
}

fn bind_opt(st: &mut Statement, db: &mut Connection, i: i32, z: Option<&[u8]>) {
    match z {
        Some(z) => st.bind_text(db, i, z),
        None => st.bind_null(db, i),
    };
}

impl Inner {
    /// `unionInvokeOpenClose`
    fn open_close(&mut self, db: &mut Connection, i: usize, close: bool) -> Res<()> {
        let Some(st) = self.open_close.as_mut() else {
            return Ok(());
        };
        let src = &self.srcs[i];
        bind_opt(st, db, 1, src.file.as_deref());
        if self.has_context {
            bind_opt(st, db, 2, src.context.as_deref());
        }
        st.bind_int(db, 2 + i32::from(self.has_context), i32::from(close));
        let _ = st.step(db);
        let rc = st.reset(db);
        if rc != ErrorCode::OK {
            return Err(err(rc, db.errmsg()));
        }
        Ok(())
    }

    /// `unionCloseSources`: close the least recently used of the unused
    /// sources until no more than `n_max` are open.
    fn close_sources(&mut self, db: &mut Connection, n_max: i32) {
        while self.n_open > n_max {
            let Some(i) = self.closable.pop() else {
                break;
            };
            if let Some(c) = self.srcs[i].conn.take() {
                c.close();
            }
            self.n_open -= 1;
            let _ = self.open_close(db, i, true);
        }
    }

    /// `unionDisconnect`: close the open files, with their `openclose`
    /// calls.
    fn close_all(&mut self, db: &mut Connection) {
        for i in 0..self.srcs.len() {
            if let Some(c) = self.srcs[i].conn.take() {
                c.close();
                let _ = self.open_close(db, i, true);
            }
        }
    }

    /// `unionIsIntkeyTable`
    fn is_intkey(conn: &mut Connection, src: &Src) -> Res<()> {
        let z_db = src.db_name.as_deref().map(s);
        let tab = s(&src.tab);
        let bad = match conn.table_column_metadata(z_db.as_deref(), &tab, Some("_rowid_")) {
            Ok(md) => {
                !md.primary_key
                    || !md
                        .data_type
                        .as_deref()
                        .is_some_and(|t| t.eq_ignore_ascii_case(b"integer"))
            }
            Err(rc) if rc.0 & 0xff == ErrorCode::ERROR.0 => true,
            Err(rc) => return Err((rc, None)),
        };
        if bad {
            let m = match &z_db {
                Some(d) => format!("no such rowid table: {d}.{tab}"),
                None => format!("no such rowid table: {tab}"),
            };
            return Err(err(ErrorCode::ERROR, m));
        }
        Ok(())
    }

    /// `unionSourceToStr`: the columns of source `i`'s table, as text.
    fn source_to_str(&mut self, db: &mut Connection, i: usize) -> Res<Option<Vec<u8>>> {
        let mut own = if self.swarm {
            self.srcs[i].conn.take()
        } else {
            None
        };
        let r = {
            let conn = own.as_mut().unwrap_or(db);
            Self::source_str_on(conn, &self.srcs[i])
        };
        if self.swarm {
            self.srcs[i].conn = own;
        }
        r
    }

    fn source_str_on(conn: &mut Connection, src: &Src) -> Res<Option<Vec<u8>>> {
        Self::is_intkey(conn, src)?;
        let mut st = prepare(
            conn,
            b"SELECT group_concat(quote(name) || '.' || quote(type)) FROM pragma_table_info(?, ?)",
        )?;
        let mut z = None;
        if let Some(st) = st.as_mut() {
            st.bind_text(conn, 1, &src.tab);
            bind_opt(st, conn, 2, src.db_name.as_deref());
            if let Ok(Step::Row) = st.step(conn) {
                z = st.column_text(conn, 0);
            }
        }
        finalize(conn, st)?;
        Ok(z)
    }

    /// `unionSourceCheck` (unionvtab): every table has the first's columns.
    fn source_check(&mut self, db: &mut Connection) -> Res<()> {
        let z0 = self.source_to_str(db, 0)?;
        for i in 1..self.srcs.len() {
            let z = self.source_to_str(db, i)?;
            if !stricmp(z.as_deref(), z0.as_deref()) {
                return Err(err(ErrorCode::ERROR, "source table schema mismatch"));
            }
        }
        Ok(())
    }

    /// `unionOpenDatabaseInner`
    fn open_inner(&mut self, db: &mut Connection, i: usize) -> Res<()> {
        self.open_close(db, i, false)?;
        let file = s(self.srcs[i].file.as_deref().unwrap_or_default());
        // (As C's sqlite3_open_v2, with the built-in extensions.)
        let flags = (OpenFlags::READONLY | OpenFlags::URI).0;
        let mut r = crate::open_aux(&file, flags);
        if r.is_ok() {
            self.srcs[i].conn = r.ok();
            return Ok(());
        }
        if let Some(st) = self.not_found.as_mut() {
            let src = &self.srcs[i];
            bind_opt(st, db, 1, src.file.as_deref());
            if self.has_context {
                bind_opt(st, db, 2, src.context.as_deref());
            }
            let _ = st.step(db);
            let rc = st.reset(db);
            if rc != ErrorCode::OK {
                return Err(err(rc, db.errmsg()));
            }
            r = crate::open_aux(&file, flags);
        }
        match r {
            Ok(c) => {
                self.srcs[i].conn = Some(c);
                Ok(())
            }
            Err((rc, m)) => Err(err(rc, m)),
        }
    }

    /// `unionOpenDatabase` (swarmvtab): open source `i` if it is not.
    fn open_database(&mut self, db: &mut Connection, i: usize) -> Res<()> {
        if self.srcs[i].conn.is_some() {
            return Ok(());
        }
        self.close_sources(db, self.max_open - 1);
        let mut r = self.open_inner(db, i);
        if r.is_ok() {
            r = self.source_to_str(db, i).and_then(|z| {
                if self.source_str.is_none() {
                    self.source_str = z;
                    Ok(())
                } else if !stricmp(z.as_deref(), self.source_str.as_deref()) {
                    Err(err(ErrorCode::ERROR, "source table schema mismatch"))
                } else {
                    Ok(())
                }
            });
        }
        if r.is_ok() {
            self.closable.insert(0, i);
            self.n_open += 1;
        } else {
            if let Some(c) = self.srcs[i].conn.take() {
                c.close();
            }
            let _ = self.open_close(db, i, true);
        }
        r
    }

    /// `unionIncrRefcount`
    fn incr_refcount(&mut self, i: usize) {
        if self.swarm {
            if self.srcs[i].n_user == 0 {
                self.closable.retain(|&x| x != i);
            }
            self.srcs[i].n_user += 1;
        }
    }

    /// `unionConfigureVtab` (swarmvtab): the options after the SQL.
    fn configure(&mut self, db: &mut Connection, st: &mut Statement, args: &[Vec<u8>]) -> Res<()> {
        let is_space = |c: u8| matches!(c, b' ' | b'\n' | b'\r' | b'\t');
        // (C's test leaves out 'Z'.)
        let is_id =
            |c: u8| c.is_ascii_lowercase() || (b'A'..=b'Y').contains(&c) || c.is_ascii_digit();
        self.has_context = st.column_count() > 4;
        for (i, raw) in args.iter().enumerate() {
            let arg = dequote(raw);
            let mut p = arg.iter().take_while(|&&c| is_space(c)).count();
            let opt_start = p;
            if arg.get(p) == Some(&b':') {
                p += 1;
            }
            while arg.get(p).is_some_and(|&c| is_id(c)) {
                p += 1;
            }
            let opt = arg[opt_start..p].to_vec();
            while arg.get(p).is_some_and(|&c| is_space(c)) {
                p += 1;
            }
            if arg.get(p) == Some(&b'=') {
                p += 1;
                while arg.get(p).is_some_and(|&c| is_space(c)) {
                    p += 1;
                }
                let val = dequote(&arg[p..]);
                let o = s(&opt);
                if opt.first() == Some(&b':') {
                    let k = st.bind_parameter_index(&opt);
                    if k == 0 {
                        return Err(err(
                            ErrorCode::ERROR,
                            format!("swarmvtab: no such SQL parameter: {o}"),
                        ));
                    }
                    let rc = st.bind_text(db, k, &val);
                    if rc != ErrorCode::OK {
                        return Err((rc, None));
                    }
                } else if opt.len() == 7 && opt.eq_ignore_ascii_case(b"maxopen") {
                    self.max_open = atoi(&val);
                    if self.max_open <= 0 {
                        return Err(err(ErrorCode::ERROR, "swarmvtab: illegal maxopen value"));
                    }
                } else if opt.len() == 7 && opt.eq_ignore_ascii_case(b"missing") {
                    if self.not_found.is_some() {
                        return Err(err(
                            ErrorCode::ERROR,
                            "swarmvtab: duplicate \"missing\" option",
                        ));
                    }
                    let ctx: &[u8] = if self.has_context { b",?" } else { b"" };
                    let sql = mprintf(
                        b"SELECT \"%w\"(?%s)",
                        &[Arg::from(&val[..]), Arg::from(ctx)],
                    )
                    .unwrap_or_default();
                    self.not_found = prepare(db, &sql)?;
                } else if opt.len() == 9 && opt.eq_ignore_ascii_case(b"openclose") {
                    if self.open_close.is_some() {
                        return Err(err(
                            ErrorCode::ERROR,
                            "swarmvtab: duplicate \"openclose\" option",
                        ));
                    }
                    let ctx: &[u8] = if self.has_context { b",?" } else { b"" };
                    let sql = mprintf(
                        b"SELECT \"%w\"(?,?%s)",
                        &[Arg::from(&val[..]), Arg::from(ctx)],
                    )
                    .unwrap_or_default();
                    self.open_close = prepare(db, &sql)?;
                } else {
                    return Err(err(
                        ErrorCode::ERROR,
                        format!("swarmvtab: unrecognized option: {o}"),
                    ));
                }
            } else if i == 0 && args.len() == 1 {
                let sql = mprintf(b"SELECT \"%w\"(?)", &[Arg::from(&arg[..])]).unwrap_or_default();
                self.not_found = prepare(db, &sql)?;
            } else {
                return Err(err(
                    ErrorCode::ERROR,
                    format!("swarmvtab: parse error: {}", s(raw)),
                ));
            }
        }
        Ok(())
    }
}

/// C's `atoi`
fn atoi(z: &[u8]) -> i32 {
    let n = z
        .iter()
        .take_while(|&&c| c == b' ' || (9..=13).contains(&c))
        .count();
    let z = &z[n..];
    let (neg, d) = match z.first() {
        Some(b'-') => (true, &z[1..]),
        Some(b'+') => (false, &z[1..]),
        _ => (false, z),
    };
    let v = d
        .iter()
        .take_while(|c| c.is_ascii_digit())
        .fold(0i64, |a, &c| {
            a.wrapping_mul(10).wrapping_add(i64::from(c - b'0'))
        });
    (if neg { -v } else { v }) as i32
}

fn lock(m: &Mutex<Inner>) -> MutexGuard<'_, Inner> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The module: `unionvtab` or `swarmvtab`.
struct Union {
    swarm: bool,
}

struct Table(Arc<Mutex<Inner>>);

/// `UnionCsr`
struct Cursor {
    tab: Arc<Mutex<Inner>>,
    stmt: Option<Statement>,
    /// `iMaxRowid` (swarmvtab)
    max_rowid: i64,
    /// `iTab`: the source `stmt` reads.
    i_tab: usize,
}

impl Union {
    /// `unionConnect`
    fn connect_union(&self, db: &mut Connection, args: &[Vec<u8>]) -> Res<Table> {
        let name = if self.swarm { "swarmvtab" } else { "unionvtab" };
        if !args.get(1).is_some_and(|d| d.eq_ignore_ascii_case(b"temp")) {
            return Err(err(
                ErrorCode::ERROR,
                format!("{name} tables must be created in TEMP schema"),
            ));
        }
        if args.len() < 4 || (args.len() > 4 && !self.swarm) {
            return Err(err(
                ErrorCode::ERROR,
                format!("wrong number of arguments for {name}"),
            ));
        }
        let arg = dequote(&args[3]);
        let sql =
            mprintf(b"SELECT * FROM (%s) ORDER BY 3", &[Arg::from(&arg[..])]).unwrap_or_default();
        let mut st = prepare(db, &sql)?;
        let mut t = Inner {
            swarm: self.swarm,
            i_pk: -1,
            srcs: Vec::new(),
            has_context: false,
            source_str: None,
            not_found: None,
            open_close: None,
            closable: Vec::new(),
            n_open: 0,
            max_open: MAX_OPEN,
        };
        let r = (|| -> Res<()> {
            if let (true, Some(st)) = (self.swarm, st.as_mut()) {
                t.configure(db, st, &args[4..])?;
            }
            if let Some(st) = st.as_mut() {
                while let Ok(Step::Row) = st.step(db) {
                    let z_db = st.column_text(db, 0);
                    let tab = st.column_text(db, 1).unwrap_or_default();
                    let min = st.column_int64(db, 2);
                    let max = st.column_int64(db, 3);
                    if max < min || t.srcs.last().is_some_and(|p| min <= p.max) {
                        return Err(err(ErrorCode::ERROR, "rowid range mismatch error"));
                    }
                    let mut src = Src {
                        tab,
                        min,
                        max,
                        ..Src::default()
                    };
                    if self.swarm {
                        src.file = z_db;
                    } else {
                        src.db_name = z_db;
                    }
                    if t.has_context {
                        src.context = st.column_text(db, 4);
                    }
                    t.srcs.push(src);
                }
            }
            Ok(())
        })();
        let fin = finalize(db, st);
        r?;
        fin?;
        let r = (|| -> Res<()> {
            if t.srcs.is_empty() {
                return Err(err(ErrorCode::ERROR, "no source tables configured"));
            }
            if self.swarm {
                t.open_database(db, 0)?;
            } else {
                t.source_check(db)?;
            }
            // The declaration: the first table's columns.
            let src = &t.srcs[0];
            let sql = mprintf(
                b"SELECT 'CREATE TABLE xyz('    || group_concat(quote(name) || ' ' || type, ', ')    || ')',\
max((cid+1) * (type='INTEGER' COLLATE nocase AND pk=1))-1 FROM pragma_table_info(%Q, ?)",
                &[Arg::from(&src.tab[..])],
            )
            .unwrap_or_default();
            let mut own = if t.swarm { t.srcs[0].conn.take() } else { None };
            let r = (|| -> Res<()> {
                let tdb = own.as_mut().unwrap_or(db);
                let mut st = prepare(tdb, &sql)?;
                let mut decl = None;
                if let Some(st) = st.as_mut() {
                    if let Ok(Step::Row) = st.step(tdb) {
                        decl = Some((
                            st.column_text(tdb, 0).unwrap_or_default(),
                            st.column_int(tdb, 1),
                        ));
                    }
                }
                finalize(tdb, st)?;
                Ok(()).map(|()| decl).and_then(|d| {
                    if let Some((z, pk)) = d {
                        t.i_pk = pk;
                        Err((ErrorCode::OK, Some(z)))
                    } else {
                        Ok(())
                    }
                })
            })();
            if t.swarm {
                t.srcs[0].conn = own;
            }
            match r {
                // (The declaration, passed out to be made on `db`.)
                Err((ErrorCode::OK, Some(z))) => {
                    let rc = db.declare_vtab(&s(&z));
                    if rc != ErrorCode::OK {
                        return Err((rc, None));
                    }
                    Ok(())
                }
                other => other,
            }
        })();
        if let Err(e) = r {
            t.close_all(db);
            if let Some(st) = t.not_found.take() {
                st.finalize(db);
            }
            if let Some(st) = t.open_close.take() {
                st.finalize(db);
            }
            return Err(e);
        }
        Ok(Table(Arc::new(Mutex::new(t))))
    }
}

impl Module for Union {
    fn connect(&self, db: &mut Connection, args: &[Vec<u8>]) -> VtabResult<Box<dyn VTab>> {
        match self.connect_union(db, args) {
            Ok(t) => Ok(Box::new(t)),
            Err((rc, Some(m))) => Err(VtabError::new(rc, m)),
            Err((rc, None)) => Err(VtabError::code(rc)),
        }
    }
    fn create_kind(&self) -> CreateKind {
        CreateKind::Eponymous
    }
}

impl VTab for Table {
    /// `unionBestIndex`: the rowid (or INTEGER PRIMARY KEY) constraints.
    fn best_index(&mut self, p: &mut IndexInfo) -> VtabResult<()> {
        let i_pk = lock(&self.0).i_pk;
        let (mut eq, mut lt, mut gt) = (None, None, None);
        for (i, c) in p.constraints.iter().enumerate() {
            if c.usable && (c.i_column < 0 || c.i_column == i_pk) {
                match c.op {
                    op::EQ => eq = Some(i),
                    op::LE | op::LT => lt = Some(i),
                    op::GE | op::GT => gt = Some(i),
                    _ => {}
                }
            }
        }
        if let Some(i) = eq {
            p.estimated_rows = 1;
            p.idx_flags = scan_flag::UNIQUE;
            p.estimated_cost = 3.0;
            p.idx_num = i32::from(op::EQ);
            p.usage[i].argv_index = 1;
            p.usage[i].omit = true;
        } else {
            let mut idx_num = 0;
            let mut n_row: i64 = 1_000_000;
            for (n_cons, i) in (1..).zip([lt, gt].into_iter().flatten()) {
                n_row /= 2;
                p.usage[i].argv_index = n_cons;
                p.usage[i].omit = true;
                idx_num |= i32::from(p.constraints[i].op);
            }
            p.estimated_rows = n_row;
            p.estimated_cost = 3.0 * n_row as f64;
            p.idx_num = idx_num;
        }
        Ok(())
    }

    /// `unionDisconnect` as the connection closes.
    fn disconnect(&mut self, db: &mut Connection) {
        lock(&self.0).close_all(db);
    }

    /// `xDestroy` (`unionDisconnect`).
    fn destroy(&mut self, db: &mut Connection) -> VtabResult<()> {
        lock(&self.0).close_all(db);
        Ok(())
    }

    fn open(&mut self) -> VtabResult<Box<dyn VTabCursor>> {
        Ok(Box::new(Cursor {
            tab: self.0.clone(),
            stmt: None,
            max_rowid: 0,
            i_tab: 0,
        }))
    }
}

fn vt_err(e: Err) -> VtabError {
    match e {
        (rc, Some(m)) => VtabError::new(rc, m),
        (rc, None) => VtabError::code(rc),
    }
}

impl Cursor {
    /// Run `f` on the statement with the connection it belongs to.
    fn with_stmt<R>(
        &mut self,
        t: &mut Inner,
        db: &mut Connection,
        f: impl FnOnce(&mut Statement, &mut Connection) -> R,
    ) -> Option<R> {
        let st = self.stmt.as_mut()?;
        if t.swarm {
            let conn = t.srcs[self.i_tab].conn.as_mut()?;
            Some(f(st, conn))
        } else {
            Some(f(st, db))
        }
    }

    /// `unionFinalizeCsrStmt`
    fn finalize_stmt(&mut self, t: &mut Inner, db: &mut Connection) -> ErrorCode {
        let Some(st) = self.stmt.take() else {
            return ErrorCode::OK;
        };
        let rc = if t.swarm {
            match t.srcs[self.i_tab].conn.as_mut() {
                Some(c) => st.finalize(c),
                None => ErrorCode::OK,
            }
        } else {
            st.finalize(db)
        };
        if t.swarm {
            let src = &mut t.srcs[self.i_tab];
            src.n_user -= 1;
            if src.n_user == 0 {
                t.closable.insert(0, self.i_tab);
            }
            t.close_sources(db, t.max_open);
        }
        rc
    }

    /// `doUnionNext`: `Ok(true)` to go on (a new source was started).
    fn do_next(&mut self, t: &mut Inner, db: &mut Connection) -> Res<bool> {
        let row = self.with_stmt(t, db, |st, c| matches!(st.step(c), Ok(Step::Row)));
        if row == Some(true) {
            return Ok(false);
        }
        let rc = self.finalize_stmt(t, db);
        if rc != ErrorCode::OK {
            return Err((rc, None));
        }
        if t.swarm {
            self.i_tab += 1;
            if self.i_tab < t.srcs.len() && self.max_rowid >= t.srcs[self.i_tab].min {
                // The next source is needed too.
                t.open_database(db, self.i_tab)?;
                let src = &t.srcs[self.i_tab];
                let (w, m): (&[u8], i64) = if src.max > self.max_rowid {
                    (b"WHERE _rowid_ <=", self.max_rowid)
                } else {
                    (b"-- ", self.max_rowid)
                };
                let sql = mprintf(
                    b"SELECT rowid, * FROM %Q %s %lld",
                    &[Arg::from(&src.tab[..]), Arg::from(w), Arg::Int(m)],
                )
                .unwrap_or_default();
                let conn = t.srcs[self.i_tab]
                    .conn
                    .as_mut()
                    .expect("the source is open");
                self.stmt = prepare(conn, &sql)?;
                t.incr_refcount(self.i_tab);
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// `unionNext`
    fn advance(&mut self, t: &mut Inner, db: &mut Connection) -> VtabResult<()> {
        loop {
            match self.do_next(t, db) {
                Ok(true) => continue,
                Ok(false) => return Ok(()),
                Err(e) => return Err(vt_err(e)),
            }
        }
    }
}

impl VTabCursor for Cursor {
    /// `unionFilter`
    fn filter(
        &mut self,
        db: &mut Connection,
        idx_num: i32,
        _s: Option<&[u8]>,
        args: &mut [Mem],
    ) -> VtabResult<()> {
        let tab = self.tab.clone();
        let mut t = lock(&tab);
        let (mut min, mut max) = (i64::MIN, i64::MAX);
        let mut zero = false;
        let eq = i32::from(op::EQ);
        if idx_num == eq {
            min = args[0].int_value();
            max = min;
        } else {
            if idx_num & i32::from(op::LE | op::LT) != 0 {
                max = args[0].int_value();
                if idx_num & i32::from(op::LT) != 0 {
                    if max == i64::MIN {
                        zero = true;
                    } else {
                        max -= 1;
                    }
                }
            }
            if idx_num & i32::from(op::GE | op::GT) != 0 {
                min = args[args.len() - 1].int_value();
                if idx_num & i32::from(op::GT) != 0 {
                    if min == i64::MAX {
                        zero = true;
                    } else {
                        min += 1;
                    }
                }
            }
        }
        self.finalize_stmt(&mut t, db);
        if zero {
            return Ok(());
        }
        let mut sql: Option<Vec<u8>> = None;
        let mut r = Ok(());
        for i in 0..t.srcs.len() {
            let src = &t.srcs[i];
            if min > src.max || max < src.min {
                continue;
            }
            let mut z = sql.take().map(|mut z| {
                z.extend_from_slice(b" UNION ALL ");
                z
            });
            let q = |x: &[u8]| mprintf(b"%q", &[Arg::from(x)]).unwrap_or_default();
            let mut part = b"SELECT rowid, * FROM ".to_vec();
            if let Some(d) = &src.db_name {
                part.push(b'\'');
                part.extend(q(d));
                part.extend_from_slice(b"'.");
            }
            part.extend(mprintf(b"%Q", &[Arg::from(&src.tab[..])]).unwrap_or_default());
            if min == max {
                part.extend_from_slice(format!(" WHERE rowid={min}").as_bytes());
            } else {
                let mut w = "WHERE";
                if min != i64::MIN && min > src.min {
                    part.extend_from_slice(format!(" WHERE rowid>={min}").as_bytes());
                    w = "AND";
                }
                if max != i64::MAX && max < src.max {
                    part.extend_from_slice(format!(" {w} rowid<={max}").as_bytes());
                }
            }
            z.get_or_insert_with(Vec::new).extend(part);
            sql = z;
            if t.swarm {
                self.i_tab = i;
                self.max_rowid = max;
                r = t.open_database(db, i);
                break;
            }
        }
        let Some(sql) = sql else {
            return r.map_err(vt_err);
        };
        if let Err(e) = r {
            return Err(vt_err(e));
        }
        let st = if t.swarm {
            let conn = t.srcs[self.i_tab]
                .conn
                .as_mut()
                .expect("the source is open");
            prepare(conn, &sql)
        } else {
            prepare(db, &sql)
        };
        self.stmt = st.map_err(vt_err)?;
        if self.stmt.is_some() {
            let i = self.i_tab;
            t.incr_refcount(i);
        }
        self.advance(&mut t, db)
    }

    fn next(&mut self, db: &mut Connection) -> VtabResult<()> {
        let tab = self.tab.clone();
        let mut t = lock(&tab);
        self.advance(&mut t, db)
    }

    fn eof(&self) -> bool {
        self.stmt.is_none()
    }

    /// `unionColumn`
    fn column(&mut self, db: &mut Connection, ctx: &mut FuncContext<'_>, i: i32) -> VtabResult<()> {
        let tab = self.tab.clone();
        let mut t = lock(&tab);
        if let Some(v) = self.with_stmt(&mut t, db, |st, c| st.column_value(c, i + 1)) {
            ctx.result_value(&v);
        }
        Ok(())
    }

    fn rowid(&mut self, db: &mut Connection) -> VtabResult<i64> {
        let tab = self.tab.clone();
        let mut t = lock(&tab);
        Ok(self
            .with_stmt(&mut t, db, |st, c| st.column_int64(c, 0))
            .unwrap_or(0))
    }

    /// `unionClose`
    fn close(&mut self, db: &mut Connection) {
        let tab = self.tab.clone();
        let mut t = lock(&tab);
        self.finalize_stmt(&mut t, db);
    }
}

impl Drop for Inner {
    /// `unionDisconnect` (without the `openclose` calls: no connection).
    fn drop(&mut self) {
        for src in &mut self.srcs {
            if let Some(c) = src.conn.take() {
                c.close();
            }
        }
    }
}

/// `sqlite3_unionvtab_init`
pub(super) fn init(db: &mut Connection) -> ErrorCode {
    let rc = db.create_module("unionvtab", Some(Arc::new(Union { swarm: false })));
    if rc != ErrorCode::OK {
        return rc;
    }
    db.create_module("swarmvtab", Some(Arc::new(Union { swarm: true })))
}
