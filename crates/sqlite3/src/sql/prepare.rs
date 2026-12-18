//! Reading a database's schema (`prepare.c`): each row of `sqlite_schema`
//! is parsed again, its CREATE statement made into schema objects.
//!
//! The rows come from the database file, read with the program C compiles
//! for `SELECT*FROM sqlite_schema ORDER BY rowid`, or from the caller
//! ([`SchemaRows`], for tests).

use crate::connection::{
    Connection, DBFLAG_ENCODING_FIXED, DBFLAG_SCHEMA_CHANGE, DBFLAG_SCHEMA_KNOWN_OK, flags, limit,
};
use crate::error::ErrorCode;
use crate::utf::Encoding;
use crate::util::num::get_uint32;
use crate::vdbe::opcodes::op;
use crate::vdbe::{ReadyParams, Statement, Step, Vdbe};

use super::analyze::analysis_load;
use super::build::{find_index, fkey_unlink, schema_table};
use super::grammar::run_parser;
use super::parse::Parse;

/// One row of `sqlite_schema`: type, name, tbl_name, rootpage and sql, as
/// text (`None` for NULL).
pub type SchemaRow = [Option<Vec<u8>>; 5];

/// What a database holds for its schema to be read from.
#[derive(Debug, Clone, Default)]
pub struct SchemaRows {
    /// `sqlite3BtreeLastPage`: the database's size in pages.
    pub mx_page: u32,
    /// The rows of `sqlite_schema`, in rowid order.
    pub rows: Vec<SchemaRow>,
    /// The rows (tbl, idx, stat) of `sqlite_stat1`, if it has them.
    pub stat1: Vec<[Option<Vec<u8>>; 3]>,
}

/// `InitData`
#[derive(Debug)]
struct InitData {
    i_db: usize,
    rc: ErrorCode,
    err: Option<Vec<u8>>,
    mx_page: u32,
    /// `mInitFlags`: `INITFLAG_Alter*` while ALTER TABLE reloads a
    /// schema.
    m_init_flags: u16,
}

/// The text of a column, as C's `sqlite3_exec` hands it on: up to the
/// first NUL.
fn cstr(v: &Option<Vec<u8>>) -> Option<&[u8]> {
    v.as_deref()
        .map(|z| &z[..z.iter().position(|&c| c == 0).unwrap_or(z.len())])
}

/// `corruptSchema`: the first error is kept.
fn corrupt_schema(
    db: &Connection,
    d: &mut InitData,
    ty: Option<&[u8]>,
    name: Option<&[u8]>,
    extra: Option<&[u8]>,
) {
    if d.err.is_some() {
        return;
    }
    if d.m_init_flags & 0x0007 != 0 {
        const ALTER_TYPE: [&[u8]; 4] =
            [b"rename", b"drop column", b"add column", b"drop constraint"];
        let mut z = b"error in ".to_vec();
        z.extend_from_slice(ty.unwrap_or_default());
        z.push(b' ');
        z.extend_from_slice(name.unwrap_or_default());
        z.extend_from_slice(b" after ");
        z.extend_from_slice(ALTER_TYPE[usize::from(d.m_init_flags & 0x0007) - 1]);
        z.extend_from_slice(b": ");
        z.extend_from_slice(extra.unwrap_or_default());
        d.err = Some(z);
        d.rc = ErrorCode::ERROR;
        return;
    }
    if db.flags & flags::WRITE_SCHEMA != 0 {
        d.rc = ErrorCode::CORRUPT;
        return;
    }
    let mut z = b"malformed database schema (".to_vec();
    z.extend_from_slice(name.unwrap_or(b"?"));
    z.push(b')');
    if let Some(x) = extra.filter(|x| !x.is_empty()) {
        z.extend_from_slice(b" - ");
        z.extend_from_slice(x);
    }
    d.err = Some(z);
    d.rc = ErrorCode::CORRUPT;
}

/// `sqlite3Prepare` of a statement read from the schema: parse it (the
/// actions make the objects).  The result code, its message, and where
/// parsing stopped.
fn prepare_schema_sql(db: &mut Connection, sql: &[u8]) -> (ErrorCode, Vec<u8>, usize) {
    let mut p = Parse::new(db, sql);
    let tail = run_parser(&mut p);
    // sqlite3RunParser: what an unfinished statement leaves.
    if let Some(t) = p.new_table.take() {
        fkey_unlink(p.db, &t);
    }
    p.new_trigger = None;
    let rc = if p.rc == ErrorCode::DONE {
        ErrorCode::OK
    } else {
        p.rc
    };
    let msg = match (&p.z_err_msg, rc) {
        (_, ErrorCode::OK) => Vec::new(),
        (Some(m), _) => m.clone(),
        (None, rc) => rc.errstr().as_bytes().to_vec(),
    };
    (rc, msg, tail)
}

/// `sqlite3InitCallback`: one row.  False to stop (C's non-zero return).
fn init_callback(db: &mut Connection, d: &mut InitData, argv: &SchemaRow) -> bool {
    let i_db = d.i_db;
    db.m_db_flags |= DBFLAG_ENCODING_FIXED;
    let a: [Option<&[u8]>; 5] = std::array::from_fn(|i| cstr(&argv[i]));
    let is_create = a[4].is_some_and(|s| s.len() >= 2 && s[..2].eq_ignore_ascii_case(b"cr"));
    if a[3].is_none() {
        corrupt_schema(db, d, a[0], a[1], None);
    } else if is_create {
        let sql = a[4].expect("the sql");
        let saved = db.init.i_db;
        db.init.i_db = i_db;
        match get_uint32(a[3].expect("the rootpage")) {
            Some(n) => {
                db.init.new_tnum = n;
                if n > d.mx_page && d.mx_page > 0 {
                    corrupt_schema(db, d, a[0], a[1], Some(b"invalid rootpage"));
                }
            }
            None => {
                db.init.new_tnum = 0;
                corrupt_schema(db, d, a[0], a[1], Some(b"invalid rootpage"));
            }
        }
        db.init.orphan_trigger = false;
        db.init.az_init = [
            a[0].map(<[u8]>::to_vec),
            a[1].map(<[u8]>::to_vec),
            a[2].map(<[u8]>::to_vec),
        ];
        let (rc, msg, tail) = prepare_schema_sql(db, sql);
        db.init.i_db = saved;
        if rc != ErrorCode::OK {
            if !db.init.orphan_trigger {
                if rc.0 > d.rc.0 {
                    d.rc = rc;
                }
                if rc != ErrorCode::INTERRUPT && rc.0 & 0xff != ErrorCode::LOCKED.0 {
                    corrupt_schema(db, d, a[0], a[1], Some(&msg));
                }
            }
        } else if tail < sql.len() {
            corrupt_schema(db, d, a[0], a[1], None);
        }
        db.init.az_init = Default::default();
    } else if a[1].is_none() || a[4].is_some_and(|s| !s.is_empty()) {
        corrupt_schema(db, d, a[0], a[1], None);
    } else {
        // An index made by a UNIQUE or PRIMARY KEY constraint: its row
        // gives its root page.
        let z_db = db.dbs[i_db].name.clone().into_bytes();
        let name = a[1].expect("the name");
        match find_index(db, name, Some(&z_db)).map(|(d, _, x)| (d, x.name.clone())) {
            None => corrupt_schema(db, d, a[0], a[1], Some(b"orphan index")),
            Some((di, xn)) => {
                let tnum = get_uint32(a[3].expect("the rootpage"));
                let x = db.dbs[di].schema.find_index_mut(&xn).expect("the index");
                x.tnum = tnum.unwrap_or(0);
                let (tnum, table) = (x.tnum, x.table.clone());
                let t = db.dbs[di].schema.tbl_hash.find(&table).expect("the table");
                let dup = t.indexes.iter().filter(|o| o.tnum == tnum).count() > 1;
                if tnum_bad(tnum, d.mx_page) || dup {
                    corrupt_schema(db, d, a[0], a[1], Some(b"invalid rootpage"));
                }
            }
        }
    }
    if d.err.is_none() {
        let s = &db.dbs[i_db].schema;
        let n = s.tbl_hash.len() + s.idx_hash.len() + s.trig_hash.len();
        if n as i64 > i64::from(db.limit(limit::SCHEMA)) {
            d.err = Some(b"too many schema objects".to_vec());
            d.rc = ErrorCode::ERROR;
            return false;
        }
    }
    true
}

fn tnum_bad(tnum: u32, mx_page: u32) -> bool {
    tnum < 2 || tnum > mx_page
}

/// Where [`init_one`] takes a database's schema from.
#[derive(Debug, Clone, Copy)]
pub enum RowSource<'a> {
    /// The database file (`db.dbs[i].bt`), as C reads it.
    File,
    /// Rows the caller read (`None`: the database has no file yet).
    Rows(Option<&'a SchemaRows>),
}

/// The text of each column of the current row, as `sqlite3_exec` hands
/// it to its callback.
fn row_text(st: &mut Statement, db: &mut Connection, n: usize) -> Vec<Option<Vec<u8>>> {
    (0..n).map(|i| st.column_text(db, i as i32)).collect()
}

/// `sqlite3_exec` of the program C compiles for `SELECT ... FROM` a table
/// of database `i_db` rooted at `root`, reading the columns `cols` (record
/// fields) of each row in rowid order: `cb` gets each row and returns false
/// to stop (then the result is `SQLITE_ABORT`).
fn exec_table_scan(
    db: &mut Connection,
    i_db: usize,
    root: u32,
    cols: &[i32],
    n_field: i32,
    mut cb: impl FnMut(&mut Connection, Vec<Option<Vec<u8>>>) -> bool,
) -> ErrorCode {
    let n = cols.len() as i32;
    // (A new program starts with its OP_Init.)
    let mut v = Vdbe::new();
    // Init / Noop / OpenRead / Rewind / Column... / ResultRow / Next /
    // Halt / Transaction / Goto, as C codes the SELECT (the Noop is the
    // sorter that ORDER BY rowid did not need; while a schema is read,
    // OP_Transaction does not check the schema cookie: P5 is 0).  The ops
    // count matters to a progress handler.
    let end = 4 + n + 3;
    v.ops[0].p2 = end;
    v.add_op2(op::NOOP, 1, n + 2);
    v.add_op4_int(op::OPEN_READ, 0, root as i32, i_db as i32, n_field);
    v.add_op2(op::REWIND, 0, end - 1);
    for (k, &c) in cols.iter().enumerate() {
        v.add_op3(op::COLUMN, 0, c, k as i32 + 1);
    }
    v.add_op2(op::RESULT_ROW, 1, n);
    v.add_op2(op::NEXT, 0, 4);
    v.change_p5(1);
    v.add_op0(op::HALT);
    let d = &db.dbs[i_db];
    v.add_op4_int(
        op::TRANSACTION,
        i_db as i32,
        0,
        d.schema_cookie,
        d.generation,
    );
    v.add_op2(op::GOTO, 0, 1);
    v.uses_btree(i_db);
    v.make_ready(ReadyParams {
        n_mem: n,
        n_tab: 1,
        ..Default::default()
    });
    v.set_num_cols(n as u16);
    let mut st = Statement::new(v, db);
    loop {
        match st.step(db) {
            Ok(Step::Row) => {
                let row = row_text(&mut st, db, cols.len());
                if !cb(db, row) {
                    let _ = st.finalize(db);
                    db.error(ErrorCode::ABORT);
                    return ErrorCode::ABORT;
                }
            }
            _ => return st.finalize(db),
        }
    }
}

/// A row of `sqlite_stat1`: `tbl`, `idx` and `stat`.
type Stat1Row = [Option<Vec<u8>>; 3];

/// The rows of `sqlite_stat1` in database `i_db`, as `sqlite3AnalysisLoad`
/// reads them: `sqlite3_exec` of `SELECT tbl,idx,stat FROM %Q.sqlite_stat1`.
/// The rows read before an error are kept; the error, if any, is the
/// second value.
fn exec_stat1(db: &mut Connection, i_db: usize) -> (Vec<Stat1Row>, Option<(ErrorCode, Vec<u8>)>) {
    let z_db = db.dbs[i_db].name.clone();
    let sql = crate::printf::mprintf(
        b"SELECT tbl,idx,stat FROM %Q.sqlite_stat1",
        &[crate::printf::Arg::Str(Some(z_db.as_bytes()))],
    )
    .unwrap_or_default();
    let mut out = Vec::new();
    let r = db.exec(
        &sql,
        Some(&mut |row: &[Option<Vec<u8>>], _n: &[Vec<u8>]| {
            let mut it = row.iter().cloned();
            out.push([
                it.next().flatten(),
                it.next().flatten(),
                it.next().flatten(),
            ]);
            true
        }),
    );
    (out, r.err())
}

fn read_stat1(db: &mut Connection, i_db: usize) -> Vec<[Option<Vec<u8>>; 3]> {
    exec_stat1(db, i_db).0
}

/// `sqlite3InitOne`: read database `i_db`'s schema.  On error the result
/// code and the message, if there is one.
pub fn init_one(
    db: &mut Connection,
    i_db: usize,
    src: RowSource,
) -> Result<(), (ErrorCode, Option<Vec<u8>>)> {
    init_one_flags(db, i_db, src, 0)
}

/// [`init_one`] with `mInitFlags`.
fn init_one_flags(
    db: &mut Connection,
    i_db: usize,
    src: RowSource,
    m_init_flags: u16,
) -> Result<(), (ErrorCode, Option<Vec<u8>>)> {
    let fixed = db.m_db_flags & DBFLAG_ENCODING_FIXED;
    // (2: an ALTER TABLE's reload, stricter about function names; C tests
    // the INITFLAG_AlterAdd bits, so a rename or drop column is one too.)
    db.init.busy = 1 + u8::from(m_init_flags & 0x0003 != 0);
    let mut d = InitData {
        i_db,
        rc: ErrorCode::OK,
        err: None,
        mx_page: 0,
        m_init_flags,
    };
    let tab = schema_table(i_db).to_vec();
    let first: SchemaRow = [
        Some(b"table".to_vec()),
        Some(tab.clone()),
        Some(tab),
        Some(b"1".to_vec()),
        Some(b"CREATE TABLE x(type text,name text,tbl_name text,rootpage int,sql text)".to_vec()),
    ];
    init_callback(db, &mut d, &first);
    // (The schema table's own row does not fix the encoding.)
    db.m_db_flags = (db.m_db_flags & !DBFLAG_ENCODING_FIXED) | fixed;
    let mut rc = d.rc;
    if rc == ErrorCode::OK {
        rc = match src {
            RowSource::Rows(None) => {
                db.dbs[i_db].schema_loaded = true;
                ErrorCode::OK
            }
            RowSource::File if db.dbs[i_db].bt.is_none() => {
                db.dbs[i_db].schema_loaded = true;
                ErrorCode::OK
            }
            RowSource::Rows(Some(src)) => {
                d.mx_page = src.mx_page;
                let mut rc = ErrorCode::OK;
                for row in &src.rows {
                    if !init_callback(db, &mut d, row) {
                        // sqlite3_exec stops: the callback asked it to.
                        rc = ErrorCode::ABORT;
                        break;
                    }
                }
                finish_init(db, &mut d, rc, |_, _| src.stat1.clone())
            }
            RowSource::File => read_from_file(db, &mut d),
        };
    }
    db.init.busy = 0;
    if rc != ErrorCode::OK {
        db.reset_one_schema(i_db);
        return Err((rc, d.err));
    }
    Ok(())
}

/// The end of `sqlite3InitOne` once the rows are read: the statistics, and
/// the schema marked as read.
fn finish_init(
    db: &mut Connection,
    d: &mut InitData,
    mut rc: ErrorCode,
    stat1: impl FnOnce(&mut Connection, usize) -> Vec<[Option<Vec<u8>>; 3]>,
) -> ErrorCode {
    let i_db = d.i_db;
    if rc == ErrorCode::OK {
        rc = d.rc;
    }
    if rc == ErrorCode::OK {
        analysis_load(db, i_db, stat1);
    }
    if rc == ErrorCode::OK || (db.flags & flags::NO_SCHEMA_ERROR != 0 && rc != ErrorCode::NOMEM) {
        db.dbs[i_db].schema_loaded = true;
        rc = ErrorCode::OK;
    }
    rc
}

/// `sqlite3InitOne`'s reading of the database file: its header, then the
/// rows of `sqlite_schema` and `sqlite_stat1`.
fn read_from_file(db: &mut Connection, d: &mut InitData) -> ErrorCode {
    let i_db = d.i_db;
    let mut opened = false;
    db.sync_btree_config(i_db);
    let bt = db.dbs[i_db].bt.as_mut().expect("a b-tree");
    if bt.txn_state() == crate::btree::trans::NONE {
        if let Err(rc) = bt.begin_trans(0) {
            d.err = Some(rc.errstr().as_bytes().to_vec());
            return rc;
        }
        opened = true;
    }
    let rc = read_opened(db, d);
    if opened {
        db.sync_btree_config(i_db);
        let _ = db.dbs[i_db].bt.as_mut().expect("a b-tree").commit();
    }
    rc
}

fn read_opened(db: &mut Connection, d: &mut InitData) -> ErrorCode {
    let i_db = d.i_db;
    let bt = db.dbs[i_db].bt.as_ref().expect("a b-tree");
    let mut meta = [0u32; 5];
    for (i, m) in meta.iter_mut().enumerate() {
        *m = bt.get_meta(i + 1);
    }
    if db.flags & flags::RESET_DATABASE != 0 {
        meta = [0; 5];
    }
    db.dbs[i_db].schema_cookie = meta[0] as i32;
    let enc_meta = meta[4];
    if enc_meta != 0 {
        if i_db == 0 && db.m_db_flags & DBFLAG_ENCODING_FIXED == 0 {
            db.enc = match enc_meta & 3 {
                2 => Encoding::Utf16le,
                3 => Encoding::Utf16be,
                _ => Encoding::Utf8,
            };
        } else if enc_meta & 3 != db.enc as u32 {
            d.err = Some(
                b"attached databases must use the same text encoding as main database".to_vec(),
            );
            return ErrorCode::ERROR;
        }
    }
    db.dbs[i_db].schema.enc = db.enc as u8;
    if !db.dbs[i_db].cache_size_set {
        let mut size = (meta[2] as i32).unsigned_abs() as i32;
        if size == 0 {
            size = crate::connection::DEFAULT_CACHE_SIZE;
        }
        let dbi = &mut db.dbs[i_db];
        dbi.cache_size = size;
        dbi.cache_size_set = true;
        dbi.bt.as_mut().expect("a b-tree").set_cache_size(size);
    }
    let mut fmt = meta[1] as u8;
    if fmt == 0 {
        fmt = 1;
    }
    db.dbs[i_db].file_format = fmt;
    if fmt > MAX_FILE_FORMAT {
        d.err = Some(b"unsupported file format".to_vec());
        return ErrorCode::ERROR;
    }
    if i_db == 0 && meta[1] >= 4 {
        db.flags &= !flags::LEGACY_FILE_FMT;
    }
    d.mx_page = db.dbs[i_db].bt.as_ref().expect("a b-tree").last_page();
    // SELECT*FROM"db".sqlite_master ORDER BY rowid
    let rc = exec_table_scan(db, i_db, 1, &[0, 1, 2, 3, 4], 5, |db, r| {
        let mut it = r.into_iter();
        let row: SchemaRow = std::array::from_fn(|_| it.next().flatten());
        init_callback(db, d, &row)
    });
    finish_init(db, d, rc, read_stat1)
}

/// `SQLITE_MAX_FILE_FORMAT`
pub const MAX_FILE_FORMAT: u8 = 4;

/// `sqlite3InitOne` from the caller's rows (see [`init_one`]).
pub fn init_one_from_rows(
    db: &mut Connection,
    i_db: usize,
    src: Option<&SchemaRows>,
) -> Result<(), (ErrorCode, Option<Vec<u8>>)> {
    init_one(db, i_db, RowSource::Rows(src))
}

/// `sqlite3Init`: read every database's schema not read yet, main first
/// and TEMP last, from the database files.
pub fn init(db: &mut Connection) -> Result<(), (ErrorCode, Option<Vec<u8>>)> {
    let commit_internal = db.m_db_flags & DBFLAG_SCHEMA_CHANGE == 0;
    if !db.dbs[0].schema_loaded {
        init_one(db, 0, RowSource::File)?;
    }
    for i in (1..db.dbs.len()).rev() {
        if !db.dbs[i].schema_loaded {
            init_one(db, i, RowSource::File)?;
        }
    }
    if commit_internal {
        // sqlite3CommitInternalChanges
        db.m_db_flags &= !DBFLAG_SCHEMA_CHANGE;
    }
    Ok(())
}

/// `sqlite3ReadSchema`: read the schemas, unless one is being read.  An
/// error is left in `p`.
pub fn read_schema(p: &mut Parse) -> ErrorCode {
    if p.db.init.busy != 0 {
        return ErrorCode::OK;
    }
    match init(p.db) {
        Ok(()) => {
            // (No shared cache: the schema stays valid until it changes.)
            p.db.m_db_flags |= DBFLAG_SCHEMA_KNOWN_OK;
            ErrorCode::OK
        }
        Err((rc, msg)) => {
            p.z_err_msg = msg;
            p.rc = rc;
            p.n_err += 1;
            rc
        }
    }
}

/// `schemaIsValid`: after a compile that failed in a way an out-of-date
/// schema could explain (`Parse::check_schema`), compare each database's
/// schema cookie with the file's; forget a schema that is out of date
/// (and say `SQLITE_SCHEMA` if it had been read).
pub fn schema_is_valid(p: &mut Parse) {
    for i in 0..p.db.dbs.len() {
        let Some(bt) = p.db.dbs[i].bt.as_mut() else {
            continue;
        };
        let mut opened = false;
        if bt.txn_state() == crate::btree::trans::NONE {
            match bt.begin_trans(0) {
                Ok(_) => opened = true,
                Err(rc) => {
                    if rc == ErrorCode::NOMEM || rc == ErrorCode::IOERR_NOMEM {
                        p.rc = ErrorCode::NOMEM;
                    }
                    return;
                }
            }
        }
        let cookie = bt.get_meta(crate::btree::meta::SCHEMA_VERSION) as i32;
        if opened {
            let _ = bt.commit();
        }
        if cookie != p.db.dbs[i].schema_cookie {
            if p.db.dbs[i].schema_loaded {
                p.rc = ErrorCode::SCHEMA;
            }
            p.db.reset_one_schema(i);
        }
    }
}

/// `sqlite3Init` from the caller's rows: `srcs[i]` is database `i`'s.
pub fn init_from_rows(
    db: &mut Connection,
    srcs: &[Option<SchemaRows>],
) -> Result<(), (ErrorCode, Option<Vec<u8>>)> {
    let src = |i: usize| srcs.get(i).and_then(Option::as_ref);
    for (i, d) in db.dbs.iter_mut().enumerate() {
        d.bt_stand_in = src(i).is_some();
    }
    if !db.dbs[0].schema_loaded {
        init_one_from_rows(db, 0, src(0))?;
    }
    for i in (1..db.dbs.len()).rev() {
        if !db.dbs[i].schema_loaded {
            init_one_from_rows(db, i, src(i))?;
        }
    }
    Ok(())
}

/// `sqlite3Prepare`: compile the first statement of `sql` into a program.
/// The program (`None` for text with no statement: blank or a comment),
/// and how many bytes of `sql` the statement took; on error, the code,
/// with the message left in the connection.  `old` is the statement being
/// prepared again (`pReprepare`).
pub fn prepare(
    db: &mut Connection,
    sql: &[u8],
    prep_flags: u8,
    old: Option<&Vdbe>,
) -> Result<(Option<Vdbe>, usize), ErrorCode> {
    if sql.len() as i64 > i64::from(db.limit(limit::SQL_LENGTH)) {
        db.error_with_msg(ErrorCode::TOOBIG, "statement too long");
        return Err(db.api_exit(ErrorCode::TOOBIG));
    }
    let busy = db.init.busy;
    let mut p = Parse::new(db, sql);
    p.code_select = true;
    p.prep_flags = prep_flags;
    if let Some(o) = old {
        p.explain = o.explain;
        p.reprepare_vars = Some(o.vars.clone());
    }
    let tail = run_parser(&mut p);
    // sqlite3RunParser deletes the table a CREATE TABLE built (the schema
    // gets its own copy when OP_ParseSchema reads it back), and with it
    // the table's entries in fkeyHash (sqlite3FkDelete).
    if let Some(t) = p.new_table.take() {
        fkey_unlink(p.db, &t);
    }
    if p.n_err == 0 {
        if let Some(what) = p.unsupported {
            p.error_msg(format!("{what} is not supported yet"));
            p.rc = ErrorCode::ERROR;
        }
    }
    if busy == 0 {
        if let Some(v) = p.v.as_deref_mut() {
            v.set_sql(&sql[..tail], prep_flags);
        }
    }
    if p.rc != ErrorCode::OK && p.rc != ErrorCode::DONE {
        if p.check_schema && busy == 0 {
            schema_is_valid(&mut p);
        }
        let rc = p.rc;
        let msg = p.z_err_msg.take();
        drop(p);
        match msg {
            Some(m) => db.error_with_msg(rc, m),
            None => db.error(rc),
        }
        return Err(rc);
    }
    let params = ReadyParams {
        n_mem: p.n_mem,
        n_tab: p.n_tab,
        n_var: p.n_var,
        n_max_arg: 0,
        explain: p.explain,
        // (sqlite3MayAbort from sqlite3VdbeAddFunctionCall and
        // sqlite3VdbeAddParseSchemaOp is kept on the program.)
        uses_stmt_journal: p.is_multi_write
            && (p.may_abort || p.v.as_deref().is_some_and(|v| v.may_abort)),
    };
    let names: Vec<(i32, Vec<u8>)> = p.v_list.iter().map(|(n, z)| (n, z.to_vec())).collect();
    let v = p.v.take().map(|mut v| {
        // (sqlite3VdbeMakeReady takes the parameter names.)
        v.var_names = names;
        v.make_ready(params);
        *v
    });
    drop(p);
    db.error_clear();
    Ok((v, tail))
}

/// The connection's [`crate::connection::Preparer`]: SQL compiled by the
/// port's own compiler (`sqlite3LockAndPrepare`).
#[derive(Debug, Default)]
pub struct SqlPreparer;

impl crate::connection::Preparer for SqlPreparer {
    fn prepare(
        &self,
        db: &mut Connection,
        sql: &[u8],
        prep_flags: u8,
        old: Option<&Vdbe>,
    ) -> Result<Vdbe, ErrorCode> {
        // sqlite3LockAndPrepare: try again while the schema changes under
        // the statement (SQLITE_SCHEMA), as C does.
        let mut cnt = 0;
        let r = loop {
            match prepare(db, sql, prep_flags, old) {
                Ok((Some(v), _)) => break Ok(v),
                Ok((None, _)) => {
                    // (C returns no statement; a statement prepared again
                    // always has one.)
                    db.error(ErrorCode::MISUSE);
                    break Err(ErrorCode::MISUSE);
                }
                Err(rc) => {
                    cnt += 1;
                    if rc == ErrorCode::ERROR_RETRY && cnt <= MAX_PREPARE_RETRY {
                        continue;
                    }
                    if rc == ErrorCode::SCHEMA && cnt == 1 {
                        db.reset_all_schemas();
                        continue;
                    }
                    break Err(rc);
                }
            }
        };
        db.reset_busy_count();
        r
    }
}

/// `SQLITE_MAX_PREPARE_RETRY`
pub const MAX_PREPARE_RETRY: i32 = 25;

/// `OP_LoadAnalysis`: read database `i_db`'s `sqlite_stat1` again.  On
/// error (a `sqlite_stat1` that cannot be read), the code and message.
pub fn load_analysis(db: &mut Connection, i_db: usize) -> Result<(), (ErrorCode, Vec<u8>)> {
    let mut err = None;
    analysis_load(db, i_db, |db, i| {
        let (rows, e) = exec_stat1(db, i);
        err = e;
        rows
    });
    err.map_or(Ok(()), Err)
}

/// `OP_ParseSchema`: read the rows of database `i_db`'s `sqlite_schema`
/// that `where_` selects into its schema; or, without `where_` (after an
/// ALTER TABLE), its whole schema again.  On error, the code and message.
pub fn parse_schema(
    db: &mut Connection,
    i_db: usize,
    where_: Option<&[u8]>,
    p5: u16,
) -> Result<(), (ErrorCode, Option<Vec<u8>>)> {
    let Some(w) = where_ else {
        db.dbs[i_db].schema_clear();
        db.m_db_flags &= !DBFLAG_SCHEMA_KNOWN_OK;
        let r = init_one_flags(db, i_db, RowSource::File, p5);
        db.m_db_flags |= DBFLAG_SCHEMA_CHANGE;
        return r;
    };
    let mx_page = db.dbs[i_db].bt.as_ref().map_or(0, |b| b.last_page());
    let sql = crate::printf::mprintf_internal(
        i64::MAX,
        b"SELECT*FROM\"%w\".sqlite_master WHERE %s ORDER BY rowid",
        &[
            crate::printf::Arg::from(db.dbs[i_db].name.as_str()),
            crate::printf::Arg::from(w),
        ],
    )
    .unwrap_or_default();
    let mut d = InitData {
        i_db,
        rc: ErrorCode::OK,
        err: None,
        mx_page,
        m_init_flags: 0,
    };
    db.init.busy = 1;
    let mut n_row = 0;
    let rc = match prepare(db, &sql, 0, None) {
        Err(rc) => {
            d.err = Some(db.errmsg());
            rc
        }
        Ok((None, _)) => ErrorCode::OK,
        Ok((Some(v), _)) => {
            let mut st = Statement::new(v, db);
            let mut rc = ErrorCode::OK;
            loop {
                match st.step(db) {
                    Ok(Step::Row) => {
                        n_row += 1;
                        let r = row_text(&mut st, db, 5);
                        let mut it = r.into_iter();
                        let row: SchemaRow = std::array::from_fn(|_| it.next().flatten());
                        if !init_callback(db, &mut d, &row) {
                            rc = ErrorCode::ABORT;
                            break;
                        }
                    }
                    Ok(Step::Done) => break,
                    Err(_) => break,
                }
            }
            let r = st.finalize(db);
            if rc == ErrorCode::OK {
                rc = r;
                if rc != ErrorCode::OK && d.err.is_none() {
                    d.err = Some(db.errmsg());
                }
            }
            rc
        }
    };
    // (A callback that stops the scan makes it SQLITE_ABORT, as
    // sqlite3_exec does.)
    let mut rc = if rc == ErrorCode::OK { d.rc } else { rc };
    if rc == ErrorCode::OK && n_row == 0 {
        rc = ErrorCode::CORRUPT;
    }
    db.init.busy = 0;
    if rc != ErrorCode::OK {
        return Err((rc, d.err));
    }
    Ok(())
}
