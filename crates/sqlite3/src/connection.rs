//! The database connection (C's `sqlite3`), as far as it exists so far.
//!
//! The VDBE needs a connection to run: the text encoding, the limits, the
//! interrupt flag, change counters and so on.  This holds those parts;
//! Phase 7 (`main.c`) grows it into the whole connection.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use crate::btree::Btree;
use crate::os::Vfs;
use crate::utf::Encoding;

/// `SQLITE_LIMIT_*`: indexes into [`Connection::limits`].
pub mod limit {
    #![allow(missing_docs)]
    pub const LENGTH: usize = 0;
    pub const SQL_LENGTH: usize = 1;
    pub const COLUMN: usize = 2;
    pub const EXPR_DEPTH: usize = 3;
    pub const COMPOUND_SELECT: usize = 4;
    pub const VDBE_OP: usize = 5;
    pub const FUNCTION_ARG: usize = 6;
    pub const ATTACHED: usize = 7;
    pub const LIKE_PATTERN_LENGTH: usize = 8;
    pub const VARIABLE_NUMBER: usize = 9;
    pub const TRIGGER_DEPTH: usize = 10;
    pub const WORKER_THREADS: usize = 11;
    pub const PARSER_DEPTH: usize = 12;
    pub const SCHEMA: usize = 13;
    pub const TRIGGER_STEPS: usize = 14;
    /// The number of limits.
    pub const N: usize = 15;
}

/// The default limits (`aHardLimit`, with `SQLITE_DEFAULT_WORKER_THREADS`).
pub const DEFAULT_LIMITS: [i32; limit::N] = [
    1_000_000_000, // LENGTH
    1_000_000_000, // SQL_LENGTH
    2000,          // COLUMN
    1000,          // EXPR_DEPTH
    500,           // COMPOUND_SELECT
    250_000_000,   // VDBE_OP
    1000,          // FUNCTION_ARG
    10,            // ATTACHED
    50000,         // LIKE_PATTERN_LENGTH
    32766,         // VARIABLE_NUMBER
    1000,          // TRIGGER_DEPTH
    0,             // WORKER_THREADS
    2500,          // PARSER_DEPTH
    10_000_000,    // SCHEMA
    65000,         // TRIGGER_STEPS
];

/// A handle that can interrupt a connection from another thread
/// (`sqlite3_interrupt`).
#[derive(Debug, Clone, Default)]
pub struct InterruptHandle(Arc<AtomicBool>);

impl InterruptHandle {
    /// `sqlite3_interrupt`
    pub fn interrupt(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    /// `sqlite3_is_interrupted`
    pub fn is_interrupted(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }

    /// Clear the flag (C does this when the last statement stops).
    pub fn clear(&self) {
        self.0.store(false, Ordering::Relaxed);
    }
}

/// One attached database (C's `Db`, with the parts of its `Schema` the
/// VDBE reads).
#[derive(Debug)]
pub struct Db {
    /// `zDbSName`: "main", "temp", or the ATTACH name.
    pub name: String,
    /// `pBt`: the b-tree, or `None` (an unopened TEMP database).
    pub bt: Option<Btree>,
    /// `safety_level`: `PAGER_SYNCHRONOUS_*`.
    pub safety_level: u8,
    /// `pSchema->schema_cookie`
    pub schema_cookie: i32,
    /// `pSchema->iGeneration`
    pub generation: i32,
    /// `pSchema->file_format`
    pub file_format: u8,
    /// `pSchema->cache_size`: pages, or KiB if negative (`PRAGMA
    /// cache_size`).  The sorter sizes its memory from the main database's.
    pub cache_size: i32,
}

impl Db {
    /// A database entry.
    pub fn new(name: &str, bt: Option<Btree>) -> Db {
        Db {
            name: name.into(),
            bt,
            safety_level: 3,
            schema_cookie: 0,
            generation: 0,
            file_format: 4,
            cache_size: DEFAULT_CACHE_SIZE,
        }
    }
}

/// A named savepoint (`Savepoint`).
#[derive(Debug, Clone)]
pub struct Savepoint {
    /// `zName`
    pub name: Vec<u8>,
    /// `nDeferredCons` when it was opened.
    pub n_deferred_cons: i64,
    /// `nDeferredImmCons` when it was opened.
    pub n_deferred_imm_cons: i64,
}

/// `DBFLAG_SchemaChange`: the schema changed in this transaction.
pub const DBFLAG_SCHEMA_CHANGE: u32 = 0x0001;

/// `SQLITE_*` connection flags the VDBE reads.
pub mod flags {
    #![allow(missing_docs)]
    pub const COUNT_ROWS: u64 = 0x0001 << 32;
    pub const READ_UNCOMMIT: u64 = 0x0004 << 32;
    pub const QUERY_ONLY: u64 = 0x0010_0000;
    pub const DEFER_FKS: u64 = 0x0008_0000;
    pub const CORRUPT_RD_ONLY: u64 = 0x0002 << 32;
}

/// A database connection (the part of C's `sqlite3` ported so far).
#[derive(Debug)]
pub struct Connection {
    /// `pVfs`
    pub vfs: Arc<dyn Vfs>,
    /// `aDb`: main, temp, then attached databases.
    pub dbs: Vec<Db>,
    /// `autoCommit`
    pub auto_commit: bool,
    /// `pSavepoint`: open savepoints, innermost last.
    pub savepoints: Vec<Savepoint>,
    /// `nSavepoint`: savepoints other than the one that began the
    /// transaction.
    pub n_savepoint: i32,
    /// `nStatement`: open statement transactions.
    pub n_statement: i32,
    /// `isTransactionSavepoint`: the transaction began with SAVEPOINT.
    pub is_transaction_savepoint: bool,
    /// `nDeferredCons`
    pub n_deferred_cons: i64,
    /// `nDeferredImmCons`
    pub n_deferred_imm_cons: i64,
    /// `mDbFlags`: `DBFLAG_*`.
    pub m_db_flags: u32,
    /// `nVdbeRead`: running statements that read.
    pub n_vdbe_read: i32,
    /// `nVdbeWrite`: running statements that write.
    pub n_vdbe_write: i32,
    /// `nVDestroy`: running `OP_VDestroy`s.
    pub n_v_destroy: i32,
    /// `ENC(db)`: the text encoding of the main database.
    pub enc: Encoding,
    /// `aLimit`
    pub limits: [i32; limit::N],
    /// `flags`: `SQLITE_*` connection flags.
    pub flags: u64,
    /// `u1.isInterrupted`
    pub interrupt: InterruptHandle,
    /// `nChange`: rows changed by the last statement.
    pub n_change: i64,
    /// `nTotalChange`
    pub n_total_change: i64,
    /// `lastRowid`
    pub last_rowid: i64,
    /// `nVdbeActive`: statements running.
    pub n_vdbe_active: i32,
    /// `nVdbeExec`: statements inside `sqlite3VdbeExec`.
    pub n_vdbe_exec: i32,
    /// `sqlite3GlobalConfig.szPma` (`SQLITE_CONFIG_PMASZ`): the least
    /// memory, in pages, a sorter fills before spilling to a temporary
    /// file.  A process-wide setting in C; here per connection until the
    /// configuration interface arrives (Phase 7).
    pub sorter_pma_pages: u32,
    /// `nSpill`: bytes the sorter wrote to temporary files.
    pub n_spill: u64,
}

/// `SQLITE_DEFAULT_CACHE_SIZE`
pub const DEFAULT_CACHE_SIZE: i32 = -2000;
/// `SQLITE_SORTER_PMASZ`
pub const SORTER_PMASZ: u32 = 250;

impl Default for Connection {
    fn default() -> Self {
        Connection::new(Encoding::Utf8)
    }
}

impl Connection {
    /// A connection whose database uses `enc`, with no databases opened
    /// (an empty "main" and "temp").
    pub fn new(enc: Encoding) -> Connection {
        Connection {
            vfs: crate::os::vfs_find(None).expect("the default VFS"),
            dbs: vec![Db::new("main", None), Db::new("temp", None)],
            auto_commit: true,
            savepoints: Vec::new(),
            n_savepoint: 0,
            n_statement: 0,
            is_transaction_savepoint: false,
            n_deferred_cons: 0,
            n_deferred_imm_cons: 0,
            m_db_flags: 0,
            n_vdbe_read: 0,
            n_vdbe_write: 0,
            n_v_destroy: 0,
            enc,
            limits: DEFAULT_LIMITS,
            flags: 0,
            interrupt: InterruptHandle::default(),
            n_change: 0,
            n_total_change: 0,
            last_rowid: 0,
            n_vdbe_active: 0,
            n_vdbe_exec: 0,
            sorter_pma_pages: SORTER_PMASZ,
            n_spill: 0,
        }
    }

    /// `db->aLimit[i]`
    pub fn limit(&self, i: usize) -> i32 {
        self.limits[i]
    }
}

impl Connection {
    /// `sqlite3RollbackAll`: roll back every database's transaction,
    /// tripping cursors with `trip`.
    pub fn rollback_all(&mut self, trip: crate::error::ErrorCode) {
        let schema_change = self.m_db_flags & DBFLAG_SCHEMA_CHANGE != 0;
        for d in &mut self.dbs {
            if let Some(bt) = &mut d.bt {
                let _ = bt.rollback(trip, !schema_change);
            }
        }
        // (Schemas are reloaded after a schema change from Phase 6 on.)
        self.n_deferred_cons = 0;
        self.n_deferred_imm_cons = 0;
        self.flags &= !(flags::DEFER_FKS | flags::CORRUPT_RD_ONLY);
    }

    /// `sqlite3CloseSavepoints`
    pub fn close_savepoints(&mut self) {
        self.savepoints.clear();
        self.n_savepoint = 0;
        self.n_statement = 0;
        self.is_transaction_savepoint = false;
    }

    /// `sqlite3VdbeSetChanges`
    pub fn set_changes(&mut self, n: i64) {
        self.n_change = n;
        self.n_total_change += n;
    }

    /// Bring a b-tree's view of the connection up to date before a call
    /// that reads it (C's b-tree reads these from `sqlite3` directly).
    pub fn sync_btree_config(&mut self, i_db: usize) {
        let (n_savepoint, other_readers) = (self.n_savepoint.max(0) as usize, self.n_vdbe_read > 1);
        if let Some(bt) = self.dbs[i_db].bt.as_mut() {
            bt.db.n_savepoint = n_savepoint;
            bt.db.other_readers = other_readers;
        }
    }
}
