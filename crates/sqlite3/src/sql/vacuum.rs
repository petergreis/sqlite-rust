//! VACUUM (`vacuum.c`): `sqlite3Vacuum`, the code generator's part, and
//! `sqlite3RunVacuum`, which the `OP_Vacuum` it codes runs.

use super::ast::{Expr, Token};
use super::parse::Parse;
use crate::btree::meta;
use crate::connection::{
    Connection, DBFLAG_PREFER_BUILTIN, DBFLAG_VACUUM, DBFLAG_VACUUM_INTO, flags,
};
use crate::error::ErrorCode;
use crate::os::OpenFlags;
use crate::pager::{journal_mode, pager_flags};
use crate::utf::Encoding;
use crate::vdbe::Mem;
use crate::vdbe::Step;
use crate::vdbe::opcodes::op;

/// `sqlite3Vacuum`: VACUUM, of database `nm` if given, INTO `into` if given.
pub fn vacuum(p: &mut Parse, nm: Option<&Token>, into: Option<Box<Expr>>) {
    p.vdbe();
    if p.n_err > 0 {
        return;
    }
    let mut i_db = 0;
    if let Some(t) = nm {
        match super::build::two_part_name(p, t, t) {
            Some((d, _)) => i_db = d,
            None => return,
        }
    }
    if i_db != 1 {
        let mut i_into_reg = 0;
        if let Some(mut e) = into {
            if !super::resolve::resolve_self_reference(p, None, 0, Some(&mut e), None) {
                p.n_mem += 1;
                i_into_reg = p.n_mem;
                super::exprcode::expr_code(p, &mut e, i_into_reg);
            }
        }
        let v = p.vdbe();
        v.add_op2(op::VACUUM, i_db as i32, i_into_reg);
        v.uses_btree(i_db);
    }
}

/// `execSql`: run `sql`, a SELECT, and run as SQL each value of its
/// first column that is a CREATE or INSERT statement.
fn exec_sql(db: &mut Connection, sql: &[u8]) -> Result<(), (ErrorCode, Vec<u8>)> {
    let fail = |db: &mut Connection, rc: ErrorCode| (rc, db.errmsg());
    let st = match db.prepare_v2(sql) {
        Ok((st, _)) => st,
        Err(rc) => return Err(fail(db, rc)),
    };
    let Some(mut st) = st else {
        return Ok(());
    };
    let mut rc = Ok(());
    loop {
        match st.step(db) {
            Ok(Step::Row) => {
                let sub = st.column_text(db, 0);
                if let Some(sub) = sub {
                    if sub.starts_with(b"CRE") || sub.starts_with(b"INS") {
                        rc = exec_sql(db, &sub);
                        if rc.is_err() {
                            break;
                        }
                    }
                }
            }
            Ok(Step::Done) => break,
            Err(e) => {
                rc = Err(fail(db, e));
                break;
            }
        }
    }
    if rc.is_err() {
        // The statement's error is the one reported.
        let _ = st.finalize(db);
        return rc;
    }
    let e = st.finalize(db);
    if e != ErrorCode::OK {
        return Err(fail(db, e));
    }
    Ok(())
}

/// `sqlite3RunVacuum` (`OP_Vacuum`): rebuild database `i_db`, or, given
/// `out` (VACUUM INTO), write a fresh copy of it to the file named.
pub fn run_vacuum(
    db: &mut Connection,
    i_db: usize,
    out: Option<&mut Mem>,
) -> Result<(), (ErrorCode, Vec<u8>)> {
    let err = |m: &str| Err((ErrorCode::ERROR, m.as_bytes().to_vec()));
    if !db.auto_commit {
        return err("cannot VACUUM from within a transaction");
    }
    if db.n_vdbe_active > 1 {
        return err("cannot VACUUM - SQL statements in progress");
    }
    let saved_open_flags = db.open_flags;
    let z_out: Vec<u8> = match &out {
        Some(m) => {
            if m.value_type() != crate::vdbe::mem::datatype::TEXT {
                return err("non-text filename");
            }
            db.open_flags &= !OpenFlags::READONLY.0;
            db.open_flags |= (OpenFlags::CREATE | OpenFlags::READWRITE).0;
            let mut m2 = (**m).clone();
            m2.value_text(Encoding::Utf8)
                .map(<[u8]>::to_vec)
                .unwrap_or_default()
        }
        None => Vec::new(),
    };
    let into = out.is_some();
    let saved_flags = db.flags;
    let saved_m_db_flags = db.m_db_flags;
    let saved_n_change = db.n_change;
    let saved_n_total_change = db.n_total_change;
    let saved_m_trace = db.m_trace;
    db.m_trace = 0;
    db.flags |= flags::WRITE_SCHEMA
        | flags::IGNORE_CHECKS
        | flags::COMMENTS
        | flags::ATTACH_CREATE
        | flags::ATTACH_WRITE;
    db.m_db_flags |= DBFLAG_PREFER_BUILTIN | DBFLAG_VACUUM;
    db.flags &=
        !(flags::FOREIGN_KEYS | flags::REVERSE_ORDER | flags::DEFENSIVE | flags::COUNT_ROWS);

    let z_db_main = db.dbs[i_db].name.clone();
    let mut rnd = [0u8; 8];
    crate::random::randomness(&mut rnd);
    let z_db_vacuum = format!("vacuum_{:016x}", u64::from_le_bytes(rnd));
    let n_db = db.dbs.len();
    let mut attach = b"ATTACH ".to_vec();
    attach.extend_from_slice(&sql_quote(&z_out));
    attach.extend_from_slice(b" AS ");
    attach.extend_from_slice(z_db_vacuum.as_bytes());
    let r = db.exec(&attach, None);
    db.open_flags = saved_open_flags;
    let attached = r.is_ok() && db.dbs.len() == n_db + 1;
    let rc = match r {
        Ok(()) => vacuum_body(db, i_db, n_db, into, z_db_main.as_bytes(), &z_db_vacuum),
        Err(e) => Err(e),
    };

    // end_of_vacuum
    db.init.i_db = 0;
    db.m_db_flags = saved_m_db_flags;
    db.flags = saved_flags;
    db.n_change = saved_n_change;
    db.n_total_change = saved_n_total_change;
    db.m_trace = saved_m_trace;
    if let Some(bt) = db.dbs[i_db].bt.as_mut() {
        let _ = bt.set_page_size(-1, 0, true);
    }
    db.auto_commit = true;
    if attached {
        if let Some(bt) = db.dbs[n_db].bt.take() {
            let _ = bt.close();
        }
    }
    db.reset_all_schemas();
    if attached {
        super::attach::collapse_database(db, n_db);
    }
    rc
}

/// `%Q`: `z` as an SQL string literal.
fn sql_quote(z: &[u8]) -> Vec<u8> {
    let mut q = vec![b'\''];
    for &c in z {
        q.push(c);
        if c == b'\'' {
            q.push(b'\'');
        }
    }
    q.push(b'\'');
    q
}

/// `%w`: `z` with each `"` doubled.
fn sql_ident(z: &[u8]) -> String {
    String::from_utf8_lossy(z).replace('"', "\"\"")
}

/// The part of `sqlite3RunVacuum` between attaching the new database
/// (number `n_db`) and the clean-up.
fn vacuum_body(
    db: &mut Connection,
    i_db: usize,
    n_db: usize,
    into: bool,
    z_db_main: &[u8],
    z_db_vacuum: &str,
) -> Result<(), (ErrorCode, Vec<u8>)> {
    let nomem = || {
        (
            ErrorCode::NOMEM,
            ErrorCode::NOMEM.errstr().as_bytes().to_vec(),
        )
    };
    let bterr = |e: ErrorCode| (e, e.errstr().as_bytes().to_vec());
    let mut n_res = db.dbs[i_db]
        .bt
        .as_ref()
        .map_or(0, |b| b.requested_reserve() as i32);
    let mut pgflags = pager_flags::SYNCHRONOUS_OFF;
    if into {
        let temp = db.dbs[n_db].bt.as_mut().expect("the VACUUM INTO database");
        let exists = match temp.pager_mut().file() {
            Some(f) => !matches!(f.file_size(), Ok(0)),
            None => false,
        };
        if exists {
            return Err((ErrorCode::ERROR, b"output file already exists".to_vec()));
        }
        let n_new = temp
            .pager()
            .filename()
            .uri_int64(b"reserve", i64::from(n_res));
        if (0..=255).contains(&n_new) {
            n_res = n_new as i32;
        }
        db.m_db_flags |= DBFLAG_VACUUM_INTO;
        pgflags = u32::from(db.dbs[i_db].safety_level) | (db.flags & 0x38) as u32;
    }
    let cache_size = db.dbs[i_db].cache_size;
    {
        let (a, b) = db.dbs.split_at_mut(n_db);
        let main = a[i_db].bt.as_mut().expect("the database vacuumed");
        let temp = b[0].bt.as_mut().expect("the vacuum database");
        temp.set_cache_size(cache_size);
        let spill = main.set_spill_size(0);
        temp.set_spill_size(spill);
        temp.set_pager_flags(pgflags | pager_flags::CACHESPILL);
    }
    exec_sql(db, b"BEGIN")?;
    db.sync_btree_config(i_db);
    {
        let main = db.dbs[i_db].bt.as_mut().expect("the database vacuumed");
        main.begin_trans(if into { 0 } else { 2 }).map_err(bterr)?;
        if main.pager().journal_mode() == journal_mode::WAL && !into {
            db.next_pagesize = 0;
        }
    }
    {
        let next_pagesize = db.next_pagesize;
        let next_autovac = db.next_autovac;
        let (a, b) = db.dbs.split_at_mut(n_db);
        let main = a[i_db].bt.as_mut().expect("the database vacuumed");
        let temp = b[0].bt.as_mut().expect("the vacuum database");
        if temp
            .set_page_size(main.page_size() as i32, n_res, false)
            .is_err()
            || (!is_mem(main) && temp.set_page_size(next_pagesize, n_res, false).is_err())
        {
            return Err(nomem());
        }
        let av = if next_autovac >= 0 {
            next_autovac as u8
        } else {
            main.auto_vacuum()
        };
        let _ = temp.set_auto_vacuum(av);
    }

    // Mirror the schema into the new database.
    db.init.i_db = n_db;
    let main_w = sql_ident(z_db_main);
    exec_sql(
        db,
        format!(
            "SELECT sql FROM \"{main_w}\".sqlite_schema WHERE type='table'AND name<>'sqlite_sequence' AND coalesce(rootpage,1)>0"
        )
        .as_bytes(),
    )?;
    exec_sql(
        db,
        format!("SELECT sql FROM \"{main_w}\".sqlite_schema WHERE type='index'").as_bytes(),
    )?;
    db.init.i_db = 0;

    // Copy the rows.
    let r = exec_sql(
        db,
        format!(
            "SELECT'INSERT INTO {z_db_vacuum}.'||quote(name)||' SELECT*FROM\"{main_w}\".'||quote(name)FROM {z_db_vacuum}.sqlite_schema WHERE type='table'AND coalesce(rootpage,1)>0"
        )
        .as_bytes(),
    );
    db.m_db_flags &= !DBFLAG_VACUUM;
    r?;

    // Copy the triggers, views and virtual tables.
    let mut ins = format!(
        "INSERT INTO {z_db_vacuum}.sqlite_schema SELECT*FROM \"{main_w}\".sqlite_schema WHERE type IN('view','trigger') OR(type='table'AND rootpage=0)"
    );
    let r = db.exec(ins.as_bytes(), None);
    ins.clear();
    r?;

    // Copy the meta values, then the pages.
    db.sync_btree_config(i_db);
    db.sync_btree_config(n_db);
    let (a, b) = db.dbs.split_at_mut(n_db);
    let main = a[i_db].bt.as_mut().expect("the database vacuumed");
    let temp = b[0].bt.as_mut().expect("the vacuum database");
    const COPY: [(usize, u32); 5] = [
        (meta::SCHEMA_VERSION, 1),
        (meta::DEFAULT_CACHE_SIZE, 0),
        (meta::TEXT_ENCODING, 0),
        (meta::USER_VERSION, 0),
        (meta::APPLICATION_ID, 0),
    ];
    for (idx, add) in COPY {
        let v = main.get_meta(idx);
        temp.update_meta(idx, v.wrapping_add(add)).map_err(bterr)?;
    }
    if !into {
        main.copy_file(temp).map_err(bterr)?;
    }
    temp.commit().map_err(bterr)?;
    if !into {
        let _ = main.set_auto_vacuum(temp.auto_vacuum());
        let n_res = temp.requested_reserve() as i32;
        main.set_page_size(temp.page_size() as i32, n_res, true)
            .map_err(bterr)?;
    }
    Ok(())
}

/// `sqlite3PagerIsMemdb`
fn is_mem(bt: &crate::btree::Btree) -> bool {
    bt.pager().is_memdb()
}
