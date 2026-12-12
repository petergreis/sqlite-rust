//! Opening and closing connections, and running SQL through them (the core
//! of `main.c`, `prepare.c`'s `sqlite3_prepare*` and `legacy.c`'s
//! `sqlite3_exec`).

use std::sync::Arc;

use crate::btree::{Btree, DbConfig};
use crate::connection::{flags, Connection, PreparerHook};
use crate::error::ErrorCode;
use crate::os::{FileName, OpenFlags};
use crate::sql::prepare::{prepare, SqlPreparer};
use crate::utf::Encoding;
use crate::vdbe::api::prep;
use crate::vdbe::{Statement, Step};

/// The callback of [`Connection::exec`]: a row's values as text (`None`
/// for NULL) and the column names; false stops the call.
pub type ExecCallback<'a> = dyn FnMut(&[Option<Vec<u8>>], &[Vec<u8>]) -> bool + 'a;

/// `SQLITE_DEFAULT_SYNCHRONOUS`
const DEFAULT_SYNCHRONOUS: u8 = 2;
/// `PAGER_SYNCHRONOUS_OFF`
const PAGER_SYNCHRONOUS_OFF: u8 = 1;

/// The connection flags a new connection has (`openDatabase`).
pub const DEFAULT_FLAGS: u64 = flags::SHORT_COL_NAMES
    | flags::ENABLE_TRIGGER
    | flags::ENABLE_VIEW
    | flags::CACHE_SPILL
    | flags::ATTACH_CREATE
    | flags::ATTACH_WRITE
    | flags::COMMENTS
    | flags::TRUSTED_SCHEMA
    | flags::DQS_DML
    | flags::DQS_DDL
    | flags::AUTO_INDEX;

/// The b-tree's view of the connection, for database `i_db`.
pub fn db_config(db: &Connection, i_db: usize) -> DbConfig {
    DbConfig {
        cell_size_check: db.flags & flags::CELL_SIZE_CK != 0,
        reset_database: db.flags & flags::RESET_DATABASE != 0,
        writable_schema: crate::sql::build::writable_schema(db),
        pager_flags: (db.flags & 0x38) as u32,
        n_savepoint: db.n_savepoint.max(0) as usize,
        other_readers: db.n_vdbe_read > 1,
        mmap_size: db.sz_mmap,
        safety_level: db.dbs.get(i_db).map_or(0, |d| d.safety_level),
        sync_set: false,
        is_temp_schema: i_db == 1,
        // (sqlite3TempInMemory with SQLITE_TEMP_STORE 1: only PRAGMA
        // temp_store=MEMORY keeps TEMP in memory.)
        temp_in_memory: db.temp_store == 2,
        no_ckpt_on_close: db.flags & flags::NO_CKPT_ON_CLOSE != 0,
    }
}

impl Connection {
    /// `sqlite3_open_v2`: open `filename` (`":memory:"` for an in-memory
    /// database, `""` for a private temporary one) with `SQLITE_OPEN_*`
    /// `open_flags`.  (URI filenames come later.)
    pub fn open(filename: &str, open_flags: OpenFlags) -> Result<Connection, (ErrorCode, String)> {
        let mut f = open_flags.0;
        if (1u32 << (f & 7)) & 0x46 == 0 {
            return Err((ErrorCode::MISUSE, ErrorCode::MISUSE.errstr().into()));
        }
        // (The flags only the VFS layer may give.)
        f &= !(0x0000_0008 // DELETEONCLOSE
            | 0x0000_0010 // EXCLUSIVE
            | 0x0000_0100 // MAIN_DB
            | 0x0000_0200 // TEMP_DB
            | 0x0000_0400 // TRANSIENT_DB
            | 0x0000_0800 // MAIN_JOURNAL
            | 0x0000_1000 // TEMP_JOURNAL
            | 0x0000_2000 // SUBJOURNAL
            | 0x0000_4000 // SUPER_JOURNAL
            | 0x0000_8000 // NOMUTEX
            | 0x0001_0000 // FULLMUTEX
            | 0x0008_0000); // WAL
        let mut db = Connection::new(Encoding::Utf8);
        db.flags = DEFAULT_FLAGS;
        db.open_flags = f;
        db.err_mask = if f & 0x0200_0000 != 0 { u32::MAX } else { 0xff };
        db.limits[crate::connection::limit::WORKER_THREADS] = 0;
        db.dbs[0].safety_level = DEFAULT_SYNCHRONOUS + 1;
        db.dbs[1].safety_level = PAGER_SYNCHRONOUS_OFF;
        let name = FileName::new(filename.as_bytes().to_vec());
        let cfg = db_config(&db, 0);
        let bt = Btree::open(
            db.vfs.clone(),
            Some(&name),
            cfg,
            0,
            OpenFlags(f) | OpenFlags::MAIN_DB,
        );
        let bt = match bt {
            Ok(bt) => bt,
            Err(rc) => {
                let rc = if rc == ErrorCode::IOERR_NOMEM {
                    ErrorCode::NOMEM
                } else {
                    rc
                };
                return Err((rc, rc.errstr().into()));
            }
        };
        let mut bt = bt;
        bt.set_busy_handler(Some(db.btree_busy_handler()));
        db.dbs[0].bt = Some(bt);
        // sqlite3SetTextEncoding(db, SCHEMA_ENC(db)): a new schema is
        // UTF-8 until it is read.
        db.preparer = Some(PreparerHook(Arc::new(SqlPreparer)));
        db.error(ErrorCode::OK);
        // sqlite3RegisterPerConnectionBuiltinFunctions
        crate::sql::func::overload_function(&mut db, "MATCH", 2);
        Ok(db)
    }

    /// `sqlite3_open`: open `filename` for reading and writing, creating it
    /// if need be.
    pub fn open_default(filename: &str) -> Result<Connection, (ErrorCode, String)> {
        Connection::open(filename, OpenFlags::READWRITE | OpenFlags::CREATE)
    }

    /// `sqlite3_prepare_v2`: compile the first statement of `sql`.  The
    /// statement (`None` if the text holds none) and the rest of the text
    /// (`pzTail`).
    pub fn prepare_v2<'s>(
        &mut self,
        sql: &'s [u8],
    ) -> Result<(Option<Statement>, &'s [u8]), ErrorCode> {
        self.prepare_v3(sql, 0)
    }

    /// `sqlite3_prepare_v3`, with `SQLITE_PREPARE_*` flags.
    pub fn prepare_v3<'s>(
        &mut self,
        sql: &'s [u8],
        prep_flags: u8,
    ) -> Result<(Option<Statement>, &'s [u8]), ErrorCode> {
        let flags = prep::SAVESQL | (prep_flags & prep::MASK);
        // sqlite3LockAndPrepare
        let mut cnt = 0;
        let r = loop {
            match prepare(self, sql, flags, None) {
                Ok((v, tail)) => {
                    let st = v.map(|v| Statement::new(v, self));
                    break Ok((st, &sql[tail..]));
                }
                Err(rc) => {
                    cnt += 1;
                    if rc == ErrorCode::ERROR_RETRY && cnt <= crate::sql::prepare::MAX_PREPARE_RETRY
                    {
                        continue;
                    }
                    if rc == ErrorCode::SCHEMA && cnt == 1 {
                        self.reset_all_schemas();
                        continue;
                    }
                    break Err(self.api_exit(rc));
                }
            }
        };
        self.reset_busy_count();
        r
    }

    /// `sqlite3_exec`: run each statement of `sql`, giving `cb` each result
    /// row (the column values as text, and the column names); `cb` returns
    /// false to stop, which ends the call with `SQLITE_ABORT`.  On error,
    /// the code and message.
    pub fn exec(
        &mut self,
        sql: &[u8],
        mut cb: Option<&mut ExecCallback<'_>>,
    ) -> Result<(), (ErrorCode, Vec<u8>)> {
        self.error(ErrorCode::OK);
        let mut z = sql;
        let mut rc = ErrorCode::OK;
        while !z.is_empty() {
            let (st, tail) = match self.prepare_v2(z) {
                Ok(x) => x,
                Err(e) => {
                    rc = e;
                    break;
                }
            };
            let Some(mut st) = st else {
                z = tail;
                continue;
            };
            let n_col = st.column_count();
            let mut names: Option<Vec<Vec<u8>>> = None;
            let mut call_done = false;
            loop {
                match st.step(self) {
                    Ok(Step::Row) => {
                        if let Some(f) = cb.as_deref_mut() {
                            let names = names.get_or_insert_with(|| {
                                (0..n_col)
                                    .map(|i| st.column_name(i).unwrap_or_default())
                                    .collect()
                            });
                            let row: Vec<Option<Vec<u8>>> =
                                (0..n_col).map(|i| st.column_text(self, i)).collect();
                            call_done = true;
                            if !f(&row, names) {
                                let _ = st.finalize(self);
                                self.error(ErrorCode::ABORT);
                                let msg = ErrorCode::ABORT.errstr().as_bytes().to_vec();
                                return Err((ErrorCode::ABORT, msg));
                            }
                        }
                    }
                    Ok(Step::Done) => {
                        // (SQLITE_NullCallback: one call with no row.)
                        if !call_done && n_col > 0 && self.flags & flags::NULL_CALLBACK != 0 {
                            if let Some(f) = cb.as_deref_mut() {
                                let names: Vec<Vec<u8>> = (0..n_col)
                                    .map(|i| st.column_name(i).unwrap_or_default())
                                    .collect();
                                let _ = f(&[], &names);
                            }
                        }
                        rc = st.finalize(self);
                        break;
                    }
                    Err(_) => {
                        rc = st.finalize(self);
                        break;
                    }
                }
            }
            if rc != ErrorCode::OK {
                break;
            }
            z = tail;
            while let Some((&c, rest)) = z.split_first() {
                if !crate::util::ctype::is_space(c) {
                    break;
                }
                z = rest;
            }
        }
        if rc != ErrorCode::OK {
            let msg = self.errmsg();
            return Err((rc, msg));
        }
        Ok(())
    }

    /// `sqlite3_close`: roll back what is open and close the databases.
    pub fn close(mut self) -> ErrorCode {
        self.trace_close();
        self.rollback_all(ErrorCode::OK);
        for d in &mut self.dbs {
            if let Some(bt) = d.bt.take() {
                let _ = bt.close();
            }
        }
        ErrorCode::OK
    }
}
