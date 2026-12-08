//! Reading a database's schema (`prepare.c`): each row of `sqlite_schema`
//! is parsed again, its CREATE statement made into schema objects.
//!
//! The rows come from the caller for now ([`SchemaRows`]); reading them
//! from the database file comes next.

use crate::connection::{flags, limit, Connection, DBFLAG_SCHEMA_KNOWN_OK};
use crate::error::ErrorCode;
use crate::util::num::get_uint32;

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
}

/// The text of a column, as C's `sqlite3_exec` hands it on: up to the
/// first NUL.
fn cstr(v: &Option<Vec<u8>>) -> Option<&[u8]> {
    v.as_deref()
        .map(|z| &z[..z.iter().position(|&c| c == 0).unwrap_or(z.len())])
}

/// `corruptSchema`: the first error is kept.
fn corrupt_schema(db: &Connection, d: &mut InitData, name: Option<&[u8]>, extra: Option<&[u8]>) {
    if d.err.is_some() {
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
    let a: [Option<&[u8]>; 5] = std::array::from_fn(|i| cstr(&argv[i]));
    let is_create = a[4].is_some_and(|s| s.len() >= 2 && s[..2].eq_ignore_ascii_case(b"cr"));
    if a[3].is_none() {
        corrupt_schema(db, d, a[1], None);
    } else if is_create {
        let sql = a[4].expect("the sql");
        let saved = db.init.i_db;
        db.init.i_db = i_db;
        match get_uint32(a[3].expect("the rootpage")) {
            Some(n) => {
                db.init.new_tnum = n;
                if n > d.mx_page && d.mx_page > 0 {
                    corrupt_schema(db, d, a[1], Some(b"invalid rootpage"));
                }
            }
            None => {
                db.init.new_tnum = 0;
                corrupt_schema(db, d, a[1], Some(b"invalid rootpage"));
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
                    corrupt_schema(db, d, a[1], Some(&msg));
                }
            }
        } else if tail < sql.len() {
            corrupt_schema(db, d, a[1], None);
        }
        db.init.az_init = Default::default();
    } else if a[1].is_none() || a[4].is_some_and(|s| !s.is_empty()) {
        corrupt_schema(db, d, a[1], None);
    } else {
        // An index made by a UNIQUE or PRIMARY KEY constraint: its row
        // gives its root page.
        let z_db = db.dbs[i_db].name.clone().into_bytes();
        let name = a[1].expect("the name");
        match find_index(db, name, Some(&z_db)).map(|(d, _, x)| (d, x.name.clone())) {
            None => corrupt_schema(db, d, a[1], Some(b"orphan index")),
            Some((di, xn)) => {
                let tnum = get_uint32(a[3].expect("the rootpage"));
                let x = db.dbs[di].schema.find_index_mut(&xn).expect("the index");
                x.tnum = tnum.unwrap_or(0);
                let (tnum, table) = (x.tnum, x.table.clone());
                let t = db.dbs[di].schema.tbl_hash.find(&table).expect("the table");
                let dup = t.indexes.iter().filter(|o| o.tnum == tnum).count() > 1;
                if tnum_bad(tnum, d.mx_page) || dup {
                    corrupt_schema(db, d, a[1], Some(b"invalid rootpage"));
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

/// `sqlite3ResetOneSchema`: forget database `i_db`'s schema, and TEMP's.
pub fn reset_one_schema(db: &mut Connection, i_db: usize) {
    db.m_db_flags &= !DBFLAG_SCHEMA_KNOWN_OK;
    db.dbs[i_db].schema_clear();
    if db.dbs.len() > 1 {
        db.dbs[1].schema_clear();
    }
}

/// `sqlite3InitOne`: read database `i_db`'s schema from `src` (`None`:
/// the database has no file yet).  On error the result code and the
/// message, if there is one.
pub fn init_one_from_rows(
    db: &mut Connection,
    i_db: usize,
    src: Option<&SchemaRows>,
) -> Result<(), (ErrorCode, Option<Vec<u8>>)> {
    db.init.busy = 1;
    let mut d = InitData {
        i_db,
        rc: ErrorCode::OK,
        err: None,
        mx_page: 0,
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
    let mut rc = d.rc;
    if rc == ErrorCode::OK {
        match src {
            None => db.dbs[i_db].schema_loaded = true,
            Some(src) => {
                d.mx_page = src.mx_page;
                rc = ErrorCode::OK;
                for row in &src.rows {
                    if !init_callback(db, &mut d, row) {
                        // sqlite3_exec stops: the callback asked it to.
                        rc = ErrorCode::ABORT;
                        break;
                    }
                }
                if rc == ErrorCode::OK {
                    rc = d.rc;
                }
                if rc == ErrorCode::OK {
                    analysis_load(db, i_db, &src.stat1);
                }
                if rc == ErrorCode::OK
                    || (db.flags & flags::NO_SCHEMA_ERROR != 0 && rc != ErrorCode::NOMEM)
                {
                    db.dbs[i_db].schema_loaded = true;
                    rc = ErrorCode::OK;
                }
            }
        }
    }
    db.init.busy = 0;
    if rc != ErrorCode::OK {
        reset_one_schema(db, i_db);
        return Err((rc, d.err));
    }
    Ok(())
}

/// `sqlite3Init`: read every database's schema not read yet, main first
/// and TEMP last.  `srcs[i]` is database `i`'s.
pub fn init_from_rows(
    db: &mut Connection,
    srcs: &[Option<SchemaRows>],
) -> Result<(), (ErrorCode, Option<Vec<u8>>)> {
    let src = |i: usize| srcs.get(i).and_then(Option::as_ref);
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
