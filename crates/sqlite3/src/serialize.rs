//! `sqlite3_serialize` and `sqlite3_deserialize` (`memdb.c`): a database
//! as one byte vector, and a byte vector as a database (of the memdb VFS,
//! [`crate::os::memdb`]).

use crate::connection::Connection;
use crate::error::ErrorCode;
use crate::os::memdb::{self, StoreRef, DEFAULT_MAXSIZE, SERIALIZE_NOCOPY};
use crate::vdbe::Step;

impl Connection {
    /// `memdbFromDbSchema`: the (private) memdb store behind database
    /// `z_schema`, if it is one.
    fn memdb_from_db_schema(&mut self, z_schema: &str) -> Option<StoreRef> {
        let i = crate::sql::build::find_db_name(self, z_schema.as_bytes())?;
        let store = self.dbs[i].bt.as_mut()?.pager_mut().file()?.memdb_store()?;
        let shared = store.lock().map_or(true, |s| s.is_shared());
        (!shared).then_some(store)
    }

    /// `sqlite3_serialize`: the content of database `z_schema` (`None`:
    /// main) as it would be in a file, and its size (-1 if there is no such
    /// database).  With `SQLITE_SERIALIZE_NOCOPY` only a memdb database
    /// gives its content (C lends its buffer; this is a copy of it).
    pub fn serialize(&mut self, z_schema: Option<&str>, flags: u32) -> (Option<Vec<u8>>, i64) {
        let z_schema = z_schema.map_or_else(|| self.dbs[0].name.clone(), str::to_string);
        let store = self.memdb_from_db_schema(&z_schema);
        let Some(i_db) = crate::sql::build::find_db_name(self, z_schema.as_bytes()) else {
            return (None, -1);
        };
        if let Some(s) = store {
            let s = s.lock().unwrap_or_else(|e| e.into_inner());
            return (Some(s.data.clone()), s.data.len() as i64);
        }
        let Some(bt) = self.dbs[i_db].bt.as_ref() else {
            return (None, -1);
        };
        let sz_page = i64::from(bt.page_size());
        let sql = crate::printf::mprintf(
            br#"PRAGMA "%w".page_count"#,
            &[crate::printf::Arg::Str(Some(z_schema.as_bytes()))],
        )
        .unwrap_or_default();
        let Ok((Some(mut st), _)) = self.prepare_v2(&sql) else {
            return (None, -1);
        };
        let mut out = (None, -1);
        if let Ok(Step::Row) = st.step(self) {
            let mut n_page = st.column_int64(self, 0);
            if n_page == 0 {
                st.reset(self);
                let _ = self.exec(b"BEGIN IMMEDIATE; COMMIT;", None);
                n_page = match st.step(self) {
                    Ok(Step::Row) => st.column_int64(self, 0),
                    _ => 0,
                };
            }
            let sz = n_page * sz_page;
            out.1 = sz;
            if flags & SERIALIZE_NOCOPY == 0 {
                let mut buf = vec![0u8; sz as usize];
                let n = st.column_int(self, 0);
                if let Some(bt) = self.dbs[i_db].bt.as_mut() {
                    let pager = bt.pager_mut();
                    for pgno in 1..=n.max(0) as u32 {
                        let at = sz_page as usize * (pgno as usize - 1);
                        if let Ok(pg) = pager.get(pgno, 0) {
                            buf[at..at + sz_page as usize]
                                .copy_from_slice(&pager.data(pg)[..sz_page as usize]);
                            pager.unref(pg);
                        }
                    }
                }
                out.0 = Some(buf);
            }
        }
        st.finalize(self);
        out
    }

    /// `sqlite3_deserialize`: make database `z_schema` (`None`: main; not
    /// TEMP) an in-memory database holding the first `sz_db` bytes of
    /// `data`, which may grow to the length of `data` (more with
    /// `SQLITE_DESERIALIZE_RESIZEABLE`), with `SQLITE_DESERIALIZE_*`
    /// `flags`.
    pub fn deserialize(
        &mut self,
        z_schema: Option<&str>,
        data: Vec<u8>,
        sz_db: i64,
        flags: u32,
    ) -> ErrorCode {
        if sz_db < 0 {
            return ErrorCode::MISUSE;
        }
        let z_schema = z_schema.map_or_else(|| self.dbs[0].name.clone(), str::to_string);
        let i_db = crate::sql::build::find_db_name(self, z_schema.as_bytes());
        let i_db = match i_db {
            Some(i) if i == 0 || i >= 2 => i,
            _ => return ErrorCode::ERROR,
        };
        let sql = crate::printf::mprintf(
            b"ATTACH x AS %Q",
            &[crate::printf::Arg::Str(Some(z_schema.as_bytes()))],
        )
        .unwrap_or_default();
        let mut st = match self.prepare_v2(&sql) {
            Ok((Some(st), _)) => st,
            Ok((None, _)) => return ErrorCode::OK,
            Err(rc) => return rc,
        };
        self.init.i_db = i_db;
        self.init.reopen_memdb = true;
        let _ = st.step(self);
        self.init.reopen_memdb = false;
        let rc = st.finalize(self);
        if rc != ErrorCode::OK {
            return rc;
        }
        let Some(store) = self.memdb_from_db_schema(&z_schema) else {
            return ErrorCode::ERROR;
        };
        let mut s = store.lock().unwrap_or_else(|e| e.into_inner());
        let sz_buf = data.len() as i64;
        let mut data = data;
        data.truncate(sz_db as usize);
        s.data = data;
        s.sz_alloc = sz_buf;
        s.sz_max = sz_buf.max(DEFAULT_MAXSIZE);
        s.flags = flags;
        ErrorCode::OK
    }
}

/// Re-exported flags (`SQLITE_SERIALIZE_*`, `SQLITE_DESERIALIZE_*`).
pub use memdb::{DESERIALIZE_FREEONCLOSE, DESERIALIZE_READONLY, DESERIALIZE_RESIZEABLE};
