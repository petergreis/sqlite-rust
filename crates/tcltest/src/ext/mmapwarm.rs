//! `ext/misc/mmapwarm.c`: `sqlite3_mmap_warm`, which touches each page of
//! the memory mapping of a database (fetching it from the VFS and giving
//! it back) inside a read transaction.

use sqlite3::connection::Connection;
use sqlite3::error::ErrorCode;
use sqlite3::printf::{Arg, mprintf};
use sqlite3::vdbe::exec::Step;

/// `"'zDb'."`, or nothing for no name, as the C code writes the prefix.
fn prefix(z_db: Option<&str>) -> Vec<u8> {
    match z_db {
        Some(z) => mprintf(b"'%q'.", &[Arg::Str(Some(z.as_bytes()))]).unwrap_or_default(),
        None => Vec::new(),
    }
}

/// `sqlite3_mmap_warm`
pub(crate) fn mmap_warm(db: &mut Connection, z_db: Option<&str>) -> ErrorCode {
    if !db.get_autocommit() {
        return ErrorCode::MISUSE;
    }
    let pfx = prefix(z_db);
    let mut sql = b"BEGIN; SELECT * FROM ".to_vec();
    sql.extend_from_slice(&pfx);
    sql.extend_from_slice(b"sqlite_schema");
    let mut rc = match db.exec(&sql, None) {
        Ok(()) => ErrorCode::OK,
        Err((rc, _)) => rc,
    };
    let mut pgsz = 0;
    if rc == ErrorCode::OK {
        let mut sql = b"PRAGMA ".to_vec();
        sql.extend_from_slice(&pfx);
        sql.extend_from_slice(b"page_size");
        match db.prepare_v2(&sql) {
            Ok((Some(mut st), _)) => {
                if matches!(st.step(db), Ok(Step::Row)) {
                    pgsz = st.column_int(db, 0);
                }
                rc = st.finalize(db);
            }
            Ok((None, _)) => {}
            Err(e) => rc = e,
        }
        if rc == ErrorCode::OK && pgsz == 0 {
            rc = ErrorCode::ERROR;
        }
    }
    if rc == ErrorCode::OK {
        let ps = i64::from(pgsz);
        let touched = db.with_db_file(z_db.map(str::as_bytes), |f| {
            if f.io_version() < 3 {
                return None;
            }
            let mut rc = ErrorCode::OK;
            let mut i_pg: i64 = 1;
            loop {
                match f.fetch(ps * i_pg, ps as usize) {
                    Ok(Some(_)) => {}
                    Ok(None) => break,
                    Err(e) => {
                        rc = e;
                        break;
                    }
                }
                if let Err(e) = f.unfetch(ps * i_pg, true) {
                    rc = e;
                    break;
                }
                i_pg += 1;
            }
            Some((rc, i_pg))
        });
        match touched {
            None => rc = ErrorCode::ERROR,
            Some(None) => {}
            Some(Some((r, i_pg))) => {
                rc = r;
                let name = db.db_filename(z_db).unwrap_or_default();
                let msg = format!(
                    "sqlite3_mmap_warm_cache: Warmed up {} pages of {}",
                    if i_pg == 1 { 0 } else { i_pg },
                    String::from_utf8_lossy(&name)
                );
                sqlite3::log::log(ErrorCode::OK, msg.as_bytes());
            }
        }
        let rc2 = match db.exec(b"END", None) {
            Ok(()) => ErrorCode::OK,
            Err((rc, _)) => rc,
        };
        if rc == ErrorCode::OK {
            rc = rc2;
        }
    }
    rc
}
