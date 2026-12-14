//! The database connection (C's `sqlite3`), as far as it exists so far.
//!
//! The VDBE needs a connection to run: the text encoding, the limits, the
//! interrupt flag, change counters and so on.  This holds those parts;
//! Phase 7 (`main.c`) grows it into the whole connection.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use crate::btree::Btree;
use crate::error::ErrorCode;
use crate::os::Vfs;
use crate::utf::Encoding;
use crate::vdbe::{Mem, Vdbe};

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
    /// The database's schema was given as rows (the golden tests), standing
    /// in for an open b-tree: [`Db::has_bt`] is true, and the settings of
    /// [`Db::stand_in`] are those of the b-tree and pager.
    pub bt_stand_in: bool,
    /// The b-tree and pager settings of a stand-in b-tree.
    pub stand_in: PagerSettings,
    /// `safety_level`: `PAGER_SYNCHRONOUS_*`.
    pub safety_level: u8,
    /// `pSchema->schema_cookie`
    pub schema_cookie: i32,
    /// `pSchema->iGeneration`
    pub generation: i32,
    /// `sqlite3BtreeSharable(pBt)`: the b-tree is in shared-cache mode
    /// (its tables are locked: `OP_TableLock`).
    pub sharable: bool,
    /// `pSchema->file_format`: 0 until the schema is read.
    pub file_format: u8,
    /// `pSchema->cache_size`: pages, or KiB if negative (`PRAGMA
    /// cache_size`).  The sorter sizes its memory from the main database's.
    pub cache_size: i32,
    /// `DB_SchemaLoaded`: the schema has been read.
    pub schema_loaded: bool,
    /// `DB_ResetWanted`: the schema is to be forgotten once nothing holds
    /// it (`nSchemaLock` is 0).
    pub reset_wanted: bool,
    /// Whether `cache_size` has been set (C's `pSchema->cache_size` is 0
    /// until the schema is first read or `PRAGMA cache_size` runs; the
    /// port keeps the default in `cache_size` meanwhile, for the sorter).
    pub cache_size_set: bool,
    /// `pSchema`: the schema's objects.
    pub schema: crate::sql::schema::Schema,
}

impl Db {
    /// `pBt!=0`: the database has a b-tree open (or one stands in).
    pub fn has_bt(&self) -> bool {
        self.bt.is_some() || self.bt_stand_in
    }

    /// A database entry.
    pub fn new(name: &str, bt: Option<Btree>) -> Db {
        Db {
            name: name.into(),
            bt,
            bt_stand_in: false,
            stand_in: PagerSettings::default(),
            safety_level: 3,
            schema_cookie: 0,
            generation: 0,
            sharable: false,
            file_format: 0,
            cache_size: DEFAULT_CACHE_SIZE,
            schema_loaded: false,
            reset_wanted: false,
            cache_size_set: false,
            // (sqlite3SchemaGet: a new schema is UTF-8.)
            schema: crate::sql::schema::Schema {
                enc: 1,
                ..Default::default()
            },
        }
    }

    /// `sqlite3SchemaClear`: forget the schema; programs made for it no
    /// longer match its generation.
    pub fn schema_clear(&mut self) {
        self.schema.clear();
        if self.schema_loaded {
            self.generation = self.generation.wrapping_add(1);
        }
        self.schema_loaded = false;
        self.reset_wanted = false;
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
/// `DBFLAG_PreferBuiltin`: built-in functions win over application ones
/// (while SQL made by `sqlite3NestedParse` is compiled).
pub const DBFLAG_PREFER_BUILTIN: u32 = 0x0002;
/// `DBFLAG_Vacuum`: a VACUUM is running.
pub const DBFLAG_VACUUM: u32 = 0x0004;
/// `DBFLAG_VacuumInto`: the VACUUM is a VACUUM INTO.
pub const DBFLAG_VACUUM_INTO: u32 = 0x0008;
/// `DBFLAG_SchemaKnownOk`: the schema is known to be valid.
pub const DBFLAG_SCHEMA_KNOWN_OK: u32 = 0x0010;
/// `DBFLAG_InternalFunc`: internal functions may be called.
pub const DBFLAG_INTERNAL_FUNC: u32 = 0x0020;
/// `DBFLAG_EncodingFixed`: the text encoding can no longer change.
pub const DBFLAG_ENCODING_FIXED: u32 = 0x0040;

/// The settings of a b-tree and its pager that pragmas read and set, kept
/// for a database whose b-tree is a stand-in ([`Db::bt_stand_in`]).
#[derive(Debug, Clone, Default)]
pub struct PagerSettings {
    /// `sqlite3BtreeGetPageSize`
    pub page_size: i32,
    /// `sqlite3BtreeSecureDelete(pBt, -1)`
    pub secure_delete: i32,
    /// `sqlite3PagerLockingMode(pPager, QUERY)`
    pub locking_mode: i32,
    /// `sqlite3PagerJournalSizeLimit(pPager, -2)`
    pub journal_size_limit: i64,
    /// `sqlite3BtreeGetAutoVacuum`
    pub auto_vacuum: i32,
    /// `sqlite3BtreeSetSpillSize(pBt, 0)`
    pub spill_size: i32,
    /// The result of `SQLITE_FCNTL_MMAP_SIZE` and the size it gives.
    pub mmap: (i32, i64),
    /// The pager's `tempFile`, and whether its WAL is in heap memory: the
    /// locking mode cannot change then.
    pub fixed_locking: bool,
    /// `BTS_PAGESIZE_FIXED`: the page size (and whether there is
    /// auto-vacuum) can no longer change.
    pub page_size_fixed: bool,
}

/// `db->init`: the state of reading a schema (`sqlite3InitOne`).
#[derive(Debug, Clone, Default)]
pub struct InitState {
    /// `busy`: 0, or 1 while a schema is read (2 for ALTER TABLE ADD).
    pub busy: u8,
    /// `reopenMemdb`: the ATTACH being run reopens database `i_db` as an
    /// empty memdb database (`sqlite3_deserialize`).
    pub reopen_memdb: bool,
    /// `iDb`: the database whose schema is read.
    pub i_db: usize,
    /// `newTnum`: the root page of the object being read.
    pub new_tnum: u32,
    /// `orphanTrigger`: the trigger read has no table.
    pub orphan_trigger: bool,
    /// `imposterTable`: 1 or 2 when building an imposter table.
    pub imposter_table: u8,
    /// `azInit[0..3]`: the type, name and table name of the row read.
    pub az_init: [Option<Vec<u8>>; 3],
}

/// `SQLITE_*` connection flags the VDBE reads.
/// The optimizations `SQLITE_TESTCTRL_OPTIMIZATIONS` can turn off (bits of
/// [`Connection::db_opt_flags`], `SQLITE_QueryFlattener`, ...).
pub mod opt {
    #![allow(missing_docs)]
    pub const QUERY_FLATTENER: u32 = 0x0000_0001;
    pub const WINDOW_FUNC: u32 = 0x0000_0002;
    pub const GROUP_BY_ORDER: u32 = 0x0000_0004;
    pub const DISTINCT_OPT: u32 = 0x0000_0010;
    pub const COVER_IDX_SCAN: u32 = 0x0000_0020;
    pub const ORDER_BY_IDX_JOIN: u32 = 0x0000_0040;
    pub const TRANSITIVE: u32 = 0x0000_0080;
    pub const OMIT_NOOP_JOIN: u32 = 0x0000_0100;
    pub const COUNT_OF_VIEW: u32 = 0x0000_0200;
    pub const CURSOR_HINTS: u32 = 0x0000_0400;
    pub const STAT4: u32 = 0x0000_0800;
    pub const PUSH_DOWN: u32 = 0x0000_1000;
    pub const SIMPLIFY_JOIN: u32 = 0x0000_2000;
    pub const SKIP_SCAN: u32 = 0x0000_4000;
    pub const PROPAGATE_CONST: u32 = 0x0000_8000;
    pub const MIN_MAX_OPT: u32 = 0x0001_0000;
    pub const SEEK_SCAN: u32 = 0x0002_0000;
    pub const OMIT_ORDER_BY: u32 = 0x0004_0000;
    pub const BLOOM_FILTER: u32 = 0x0008_0000;
    pub const BALANCED_MERGE: u32 = 0x0020_0000;
    pub const RELEASE_REG: u32 = 0x0040_0000;
    pub const FLTTN_UNION_ALL: u32 = 0x0080_0000;
    pub const INDEXED_EXPR: u32 = 0x0100_0000;
    pub const COROUTINES: u32 = 0x0200_0000;
    pub const NULL_UNUSED_COLS: u32 = 0x0400_0000;
    pub const ONE_PASS: u32 = 0x0800_0000;
    pub const ORDER_BY_SUBQ: u32 = 0x1000_0000;
    pub const STAR_QUERY: u32 = 0x2000_0000;
    pub const EXISTS_TO_JOIN: u32 = 0x4000_0000;
    pub const UNION_LIMIT: u32 = 0x8000_0000;
}

pub mod flags {
    #![allow(missing_docs)]
    pub const COUNT_ROWS: u64 = 0x0001 << 32;
    pub const FULL_FSYNC: u64 = 0x0000_0008;
    pub const CKPT_FULL_FSYNC: u64 = 0x0000_0010;
    pub const CACHE_SPILL: u64 = 0x0000_0020;
    pub const NULL_CALLBACK: u64 = 0x0000_0100;
    pub const CELL_SIZE_CK: u64 = 0x0020_0000;
    pub const LEGACY_ALTER: u64 = 0x0400_0000;
    pub const READ_UNCOMMIT: u64 = 0x0004 << 32;
    pub const QUERY_ONLY: u64 = 0x0010_0000;
    pub const DEFER_FKS: u64 = 0x0008_0000;
    pub const CORRUPT_RD_ONLY: u64 = 0x0002 << 32;
    pub const TRIGGER_EQP: u64 = 0x0100_0000;
    pub const FOREIGN_KEYS: u64 = 0x0000_4000;
    pub const WRITE_SCHEMA: u64 = 0x0000_0001;
    pub const LEGACY_FILE_FMT: u64 = 0x0000_0002;
    pub const TRUSTED_SCHEMA: u64 = 0x0000_0080;
    pub const RESET_DATABASE: u64 = 0x0200_0000;
    pub const NO_SCHEMA_ERROR: u64 = 0x0800_0000;
    pub const DEFENSIVE: u64 = 0x1000_0000;
    pub const FULL_COL_NAMES: u64 = 0x0000_0004;
    pub const SHORT_COL_NAMES: u64 = 0x0000_0040;
    pub const DQS_DDL: u64 = 0x2000_0000;
    pub const DQS_DML: u64 = 0x4000_0000;
    pub const ENABLE_VIEW: u64 = 0x8000_0000;
    pub const AUTO_INDEX: u64 = 0x0000_8000;
    pub const REVERSE_ORDER: u64 = 0x0000_1000;
    pub const REC_TRIGGERS: u64 = 0x0000_2000;
    pub const ENABLE_TRIGGER: u64 = 0x0004_0000;
    pub const IGNORE_CHECKS: u64 = 0x0000_0200;
    pub const NO_CKPT_ON_CLOSE: u64 = 0x0000_0800;
    pub const ATTACH_CREATE: u64 = 0x0010 << 32;
    pub const ATTACH_WRITE: u64 = 0x0020 << 32;
    pub const COMMENTS: u64 = 0x0040 << 32;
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
    /// `dbOptFlags`: the optimizations turned off (`SQLITE_TESTCTRL_OPTIMIZATIONS`).
    pub db_opt_flags: u32,
    /// The last `PRAGMA case_sensitive_like` setting (which registers
    /// `like()` again for the connection, `sqlite3RegisterLikeFunctions`).
    pub case_sensitive_like: bool,
    /// `nAnalysisLimit`: `PRAGMA analysis_limit`, 0 for none.
    pub n_analysis_limit: i32,
    /// `nSqlExec`: how many `OP_SqlExec`s are running.
    pub n_sql_exec: i32,
    /// `temp_store`: 1 for files, 2 for memory, 0 for the default.
    pub temp_store: u8,
    /// `dfltLockMode`: the locking mode of databases attached later.
    pub dflt_lock_mode: u8,
    /// `busyTimeout`: milliseconds (`PRAGMA busy_timeout`).
    pub busy_timeout: i32,
    /// `szMmap`: the mmap size of databases attached later.
    pub sz_mmap: i64,
    /// The frames after which the default WAL hook checkpoints, or 0 if
    /// another hook is set (`db->pWalArg` with `sqlite3WalDefaultHook`).
    pub wal_autocheckpoint: i32,
    /// `nextAutovac`: the auto-vacuum setting of a database made next.
    pub next_autovac: i8,
    /// `nextPagesize`: the page size of a database made next.
    pub next_pagesize: i32,
    /// `nVdbeRead`: running statements that read.
    pub n_vdbe_read: i32,
    /// `nSchemaLock`: calls of a virtual table's constructor or
    /// `xBestIndex` running, during which the schema is not forgotten (a
    /// reset is deferred).
    pub n_schema_lock: u32,
    /// `nVdbeWrite`: running statements that write.
    pub n_vdbe_write: i32,
    /// `init`
    pub init: InitState,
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
    /// The least memory, in pages, this connection's sorters fill before
    /// spilling to a temporary file, if not the process-wide setting
    /// (`sqlite3GlobalConfig.szPma`, [`crate::vdbe::sort::config_pmasz`]);
    /// for tests that run side by side.
    pub sorter_pma_pages: Option<u32>,
    /// `nSpill`: bytes the sorter wrote to temporary files.
    pub n_spill: u64,
    /// `errCode`: the result of the last API call (primary or extended).
    pub err_code: ErrorCode,
    /// `pErr`: the error message, once there has been one (`None` until
    /// then; a NULL value when cleared).
    pub err: Option<Mem>,
    /// `errMask`: `0xff`, or all bits with extended result codes on.
    pub err_mask: u32,
    /// `errByteOffset`: where in the SQL the last error was, or -1.
    pub err_byte_offset: i32,
    /// `iSysErrno`: the VFS's last error after an I/O or open error.
    pub sys_errno: i32,
    /// `xAutovacPages`
    pub autovac_pages: Option<crate::btree::AutovacPages>,
    /// How many times `sqlite3ExpirePreparedStatements` has run.  C walks
    /// the connection's list of statements and marks each; here each
    /// statement remembers the count it last saw ([`Vdbe::expire_seen`])
    /// and marks itself when it is next used.
    pub expire_gen: u64,
    /// The `iCode` of the last `sqlite3ExpirePreparedStatements`.
    pub expire_code: u8,
    /// What prepares SQL again for `sqlite3Reprepare`: the compiler, from
    /// Phase 6 on.
    pub preparer: Option<PreparerHook>,
    /// The schemas are read by the statement being compiled, after its
    /// text is parsed, rather than before (as when C's schemas were reset
    /// first).  What the parse sees of them meanwhile can differ: a
    /// RETURNING clause's trigger takes its place among the TEMP
    /// triggers (`sqlite3AddReturning`) before they are read.
    pub schemas_read_by_statement: bool,
    /// `aFunc`: the functions the application defined on the connection
    /// (`sqlite3_create_function` and `sqlite3_overload_function`).
    pub funcs: Vec<UserFunc>,
    /// `aCollSeq`: the collating sequences, by name.
    pub colls: crate::hash::Hash<crate::sql::callback::CollEntry>,
    /// `xCollNeeded`
    pub coll_needed: Option<crate::sql::callback::CollNeeded>,
    /// `busyHandler`, shared with the b-trees.
    pub busy: crate::hooks::SharedBusy,
    /// `xCommitCallback`
    pub commit_cb: Option<crate::hooks::Hook<crate::hooks::CommitFn>>,
    /// `xRollbackCallback`
    pub rollback_cb: Option<crate::hooks::Hook<crate::hooks::RollbackFn>>,
    /// `xUpdateCallback`
    pub update_cb: Option<crate::hooks::Hook<crate::hooks::UpdateFn>>,
    /// Bumped whenever a commit, rollback, update or progress hook is set,
    /// so a hook that is running (and so taken out) is put back only if it
    /// was not replaced or removed meanwhile.
    pub hook_gen: u64,
    /// `xProgress`
    pub progress_cb: Option<crate::hooks::Hook<crate::hooks::ProgressFn>>,
    /// `nProgressOps`
    pub n_progress_ops: u32,
    /// `xWalCallback`, unless it is the automatic checkpoint
    /// ([`Connection::wal_autocheckpoint`]).
    pub wal_cb: Option<crate::hooks::Hook<crate::hooks::WalFn>>,
    /// `mTrace`: the `SQLITE_TRACE_*` events traced.
    pub m_trace: u32,
    /// `trace`: the trace callback.
    pub trace_cb: Option<crate::vdbe::trace::TraceCb>,
    /// For tests that compare parse trees with C's: build every multi-row
    /// VALUES as a compound SELECT, as `tools/golden/tree_patch.py` makes
    /// C do (`sqlite3MultiValues` never makes a co-routine).
    pub multi_values_compound: bool,
    /// `nFpDigit`: the significant digits of a REAL turned into text
    /// (`SQLITE_DBCONFIG_FP_DIGITS`).
    pub n_fp_digit: u8,
    /// `xAuth`
    pub auth_cb: Option<crate::hooks::Hook<crate::sql::auth::AuthFn>>,
    /// `xProfile`
    pub profile_cb: Option<crate::hooks::Hook<crate::vdbe::trace::ProfileFn>>,
    /// `openFlags`: the `SQLITE_OPEN_*` flags the connection was opened
    /// with (ATTACH opens its databases with them).
    pub open_flags: u32,
    /// `aModule`: the virtual-table modules.
    pub modules: crate::hash::Hash<Arc<crate::vtab::ModuleEntry>>,
    /// `pEpoTab` of each module that has made one: the eponymous virtual
    /// tables, by module name.
    pub epo_tabs: crate::hash::Hash<crate::sql::schema::Table>,
    /// The connected objects of the eponymous tables.
    pub epo_vtabs: crate::hash::Hash<Arc<crate::vtab::VTable>>,
    /// `pVtabCtx`: the virtual-table constructors running, innermost last.
    pub vtab_ctx: Vec<crate::vtab::VtabCtx>,
    /// `aVTrans`: the virtual tables in the transaction; `None` while
    /// `xSync` methods run (`sqlite3VtabInSync`).
    pub v_trans: Option<Vec<Arc<crate::vtab::VTable>>>,
    /// Ends of transactions (`true` for a commit) for virtual tables whose
    /// method was running when the transaction ended (a statement inside
    /// that method failed and rolled everything back).  C calls them
    /// re-entrantly; the port calls them once the method has returned.
    pub v_trans_deferred: Vec<(Arc<crate::vtab::VTable>, bool)>,
    /// `vtabOnConflict`
    pub vtab_on_conflict: u8,
}

/// A function the application defined on the connection.
#[derive(Debug, Clone)]
pub struct UserFunc {
    /// The definition (its implementation and `SQLITE_FUNC_*` flags).
    pub def: Arc<crate::vdbe::program::FuncDef>,
    /// `xValue`: an aggregate usable as a window function.
    pub has_value: bool,
}

/// Compiles SQL into a program (`sqlite3LockAndPrepare`).  An error is
/// left in the connection (`sqlite3ErrorWithMsg`) and its code returned.
pub trait Preparer: Send + Sync {
    /// Prepare `sql` with `prep_flags` (`SQLITE_PREPARE_*`, including
    /// `SAVESQL`).  `old` is the statement being prepared again (C's
    /// `pReprepare`): its bound values may shape the new program.
    fn prepare(
        &self,
        db: &mut Connection,
        sql: &[u8],
        prep_flags: u8,
        old: Option<&Vdbe>,
    ) -> Result<Vdbe, ErrorCode>;
}

/// The connection's [`Preparer`].
#[derive(Clone)]
pub struct PreparerHook(pub Arc<dyn Preparer>);

impl std::fmt::Debug for PreparerHook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PreparerHook")
    }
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
        let mut db = Connection {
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
            db_opt_flags: 0,
            case_sensitive_like: false,
            n_analysis_limit: 0,
            n_sql_exec: 0,
            temp_store: 0,
            dflt_lock_mode: 0,
            busy_timeout: 0,
            sz_mmap: 0,
            wal_autocheckpoint: 1000,
            next_autovac: -1,
            next_pagesize: 0,
            n_vdbe_read: 0,
            n_schema_lock: 0,
            n_vdbe_write: 0,
            n_v_destroy: 0,
            init: InitState::default(),
            enc,
            limits: DEFAULT_LIMITS,
            // (main.c's default: SQLITE_TRUSTED_SCHEMA is 1.)
            flags: flags::TRUSTED_SCHEMA
                | flags::SHORT_COL_NAMES
                | flags::ENABLE_VIEW
                | flags::DQS_DDL
                | flags::DQS_DML
                | flags::COMMENTS
                | flags::AUTO_INDEX,
            interrupt: InterruptHandle::default(),
            n_change: 0,
            n_total_change: 0,
            last_rowid: 0,
            n_vdbe_active: 0,
            n_vdbe_exec: 0,
            sorter_pma_pages: None,
            n_spill: 0,
            err_code: ErrorCode::OK,
            err: None,
            err_mask: 0xff,
            err_byte_offset: -1,
            sys_errno: 0,
            autovac_pages: None,
            expire_gen: 0,
            expire_code: 0,
            preparer: None,
            schemas_read_by_statement: false,
            funcs: Vec::new(),
            colls: crate::hash::Hash::new(),
            coll_needed: None,
            busy: Default::default(),
            commit_cb: None,
            rollback_cb: None,
            update_cb: None,
            progress_cb: None,
            hook_gen: 0,
            n_progress_ops: 0,
            wal_cb: None,
            m_trace: 0,
            trace_cb: None,
            profile_cb: None,
            auth_cb: None,
            n_fp_digit: 17,
            multi_values_compound: false,
            open_flags: 0x06,
            modules: crate::hash::Hash::new(),
            epo_tabs: crate::hash::Hash::new(),
            epo_vtabs: crate::hash::Hash::new(),
            vtab_ctx: Vec::new(),
            v_trans: Some(Vec::new()),
            v_trans_deferred: Vec::new(),
            vtab_on_conflict: 0,
        };
        crate::sql::callback::register_builtin_collations(&mut db);
        db
    }

    /// `db->aLimit[i]`
    pub fn limit(&self, i: usize) -> i32 {
        self.limits[i]
    }

    /// `sqlite3_limit` with a new value: set limit `i` to `n`, at most its
    /// hard limit (which for the worker threads is
    /// `SQLITE_MAX_WORKER_THREADS`, 8); the old value.
    pub fn set_limit(&mut self, i: usize, n: i32) -> i32 {
        let old = self.limits[i];
        if n >= 0 {
            let hard = if i == limit::WORKER_THREADS {
                8
            } else {
                DEFAULT_LIMITS[i]
            };
            // (SQLITE_MIN_LENGTH: no value limit below 30 bytes.)
            self.limits[i] = if n > hard {
                hard
            } else if i == limit::LENGTH && n < 30 {
                30
            } else {
                n
            };
        }
        old
    }

    /// `sqlite3SetTextEncoding`: the connection's text encoding.
    pub fn set_text_encoding(&mut self, enc: u8) {
        self.enc = match enc {
            2 => Encoding::Utf16le,
            3 => Encoding::Utf16be,
            _ => Encoding::Utf8,
        };
    }
}

impl Connection {
    /// `sqlite3RollbackAll`: roll back every database's transaction,
    /// tripping cursors with `trip`.
    pub fn rollback_all(&mut self, trip: crate::error::ErrorCode) {
        // (A schema being read is not a change to roll back.)
        let schema_change = self.m_db_flags & DBFLAG_SCHEMA_CHANGE != 0 && self.init.busy == 0;
        for i in 0..self.dbs.len() {
            self.sync_btree_config(i);
        }
        let mut in_trans = false;
        for d in &mut self.dbs {
            if let Some(bt) = &mut d.bt {
                if bt.txn_state() == crate::btree::trans::WRITE {
                    in_trans = true;
                }
                let _ = bt.rollback(trip, !schema_change);
            }
        }
        crate::sql::vtab::rollback(self);
        if schema_change {
            self.expire_prepared_statements(0);
            self.reset_all_schemas();
        }
        self.n_deferred_cons = 0;
        self.n_deferred_imm_cons = 0;
        self.flags &= !(flags::DEFER_FKS | flags::CORRUPT_RD_ONLY);
        if in_trans || !self.auto_commit {
            self.call_rollback_hook();
        }
    }

    /// `sqlite3ResetAllSchemasOfConnection`: forget every schema, so the
    /// next statement prepared reads it again (later, if `nSchemaLock`).
    pub fn reset_all_schemas(&mut self) {
        let locked = self.n_schema_lock != 0;
        for d in &mut self.dbs {
            if locked {
                d.reset_wanted = true;
            } else {
                d.schema_clear();
            }
        }
        self.m_db_flags &= !(DBFLAG_SCHEMA_CHANGE | DBFLAG_SCHEMA_KNOWN_OK);
    }

    /// `sqlite3ResetOneSchema`: forget the schema of database `i_db` and
    /// of TEMP (whose triggers may refer to it); later, if `nSchemaLock`.
    pub fn reset_one_schema(&mut self, i_db: usize) {
        self.dbs[i_db].reset_wanted = true;
        if self.dbs.len() > 1 {
            self.dbs[1].reset_wanted = true;
        }
        self.m_db_flags &= !DBFLAG_SCHEMA_KNOWN_OK;
        self.reset_wanted_schemas();
    }

    /// `sqlite3ResetOneSchema(db, -1)`: do the resets that were deferred.
    pub fn reset_wanted_schemas(&mut self) {
        if self.n_schema_lock == 0 {
            for d in &mut self.dbs {
                if d.reset_wanted {
                    d.schema_clear();
                    self.m_db_flags &= !DBFLAG_SCHEMA_KNOWN_OK;
                }
            }
        }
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
        let reset_database = self.flags & flags::RESET_DATABASE != 0;
        let cell_size_check = self.flags & flags::CELL_SIZE_CK != 0;
        let writable_schema = crate::sql::build::writable_schema(self);
        if let Some(bt) = self.dbs[i_db].bt.as_mut() {
            bt.db.n_savepoint = n_savepoint;
            bt.db.other_readers = other_readers;
            bt.db.reset_database = reset_database;
            bt.db.cell_size_check = cell_size_check;
            bt.db.writable_schema = writable_schema;
        }
        let avp = self
            .autovac_pages
            .clone()
            .map(|c| (c, self.dbs[i_db].name.as_bytes().to_vec()));
        let interrupt = self.interrupt.clone();
        if let Some(bt) = self.dbs[i_db].bt.as_mut() {
            bt.db.autovac_pages = avp;
            bt.db.interrupt = Some(interrupt);
        }
    }

    /// `sqlite3_autovacuum_pages`: the callback that says how many free
    /// pages an auto-vacuum commit removes (`None`: all of them).
    pub fn autovacuum_pages(
        &mut self,
        cb: Option<std::sync::Arc<crate::btree::AutovacPagesFn>>,
    ) -> ErrorCode {
        self.autovac_pages = cb.map(crate::btree::AutovacPages);
        ErrorCode::OK
    }
}

/// Error state (`sqlite3Error` and friends in `main.c` and `util.c`) and
/// the error interface.
impl Connection {
    /// `sqlite3Error`: set the error code and clear the message.
    pub fn error(&mut self, code: ErrorCode) {
        self.err_code = code;
        if code != ErrorCode::OK || self.err.is_some() {
            // sqlite3ErrorFinish
            if let Some(e) = &mut self.err {
                e.set_null();
            }
            self.system_error(code);
        } else {
            self.err_byte_offset = -1;
        }
    }

    /// `sqlite3ErrorWithMsg`: set the error code and message.
    pub fn error_with_msg(&mut self, code: ErrorCode, msg: impl AsRef<[u8]>) {
        self.err_code = code;
        self.system_error(code);
        let e = self.err.get_or_insert_with(Mem::null);
        e.set_str(msg.as_ref(), Some(Encoding::Utf8));
        e.flags |= crate::vdbe::mem::flags::TERM;
    }

    /// `sqlite3ErrorWithMsg` with an optional message: without one, as
    /// [`error`](Self::error).
    pub fn error_with_opt_msg(&mut self, code: ErrorCode, msg: Option<&str>) {
        match msg {
            Some(m) => self.error_with_msg(code, m),
            None => self.error(code),
        }
    }

    /// `sqlite3SystemError`: after an I/O or open error, keep the VFS's
    /// last error (`sqlite3_system_errno`).
    pub fn system_error(&mut self, rc: ErrorCode) {
        if rc == ErrorCode::IOERR_NOMEM {
            return;
        }
        let rc = rc.0 & 0xff;
        if rc == ErrorCode::CANTOPEN.0 || rc == ErrorCode::IOERR.0 {
            self.sys_errno = self.vfs.get_last_error();
        }
    }

    /// `sqlite3_set_errmsg`: set the error code, and the message if given.
    pub fn set_errmsg(&mut self, code: ErrorCode, msg: Option<&[u8]>) -> ErrorCode {
        match msg {
            Some(m) => self.error_with_msg(code, m),
            None => self.error(code),
        }
        self.api_exit(ErrorCode::OK)
    }

    /// `sqlite3ErrorClear`
    pub fn error_clear(&mut self) {
        self.err_code = ErrorCode::OK;
        self.err_byte_offset = -1;
        if let Some(e) = &mut self.err {
            e.set_null();
        }
    }

    /// `sqlite3ApiExit`: the code an API call returns for `rc`, masked
    /// unless extended result codes are on.
    pub fn api_exit(&mut self, rc: ErrorCode) -> ErrorCode {
        if rc == ErrorCode::OK {
            return rc;
        }
        // apiHandleError
        if rc == ErrorCode::IOERR_NOMEM {
            self.error(ErrorCode::NOMEM);
            return ErrorCode::NOMEM;
        }
        self.mask(rc)
    }

    /// `rc & db->errMask`
    pub fn mask(&self, rc: ErrorCode) -> ErrorCode {
        ErrorCode((rc.0 as u32 & self.err_mask) as i32)
    }

    /// `sqlite3_errcode`
    pub fn errcode(&self) -> ErrorCode {
        self.mask(self.err_code)
    }

    /// `sqlite3_extended_errcode`
    pub fn extended_errcode(&self) -> ErrorCode {
        self.err_code
    }

    /// `sqlite3_errmsg`: the message of the last error, in UTF-8.
    pub fn errmsg(&self) -> Vec<u8> {
        if self.err_code != ErrorCode::OK {
            if let Some(e) = &self.err {
                let mut e = e.clone();
                if let Some(z) = e.value_text(Encoding::Utf8) {
                    return z.to_vec();
                }
            }
        }
        self.err_code.errstr().as_bytes().to_vec()
    }

    /// `sqlite3_errmsg16`: the message in native-order UTF-16.  Unlike
    /// [`errmsg`](Self::errmsg) this reports a message left behind after
    /// the code was cleared, and it stores the English text as the
    /// message when there is none, as C does.
    pub fn errmsg16(&mut self) -> Vec<u8> {
        let has_msg = self
            .err
            .as_ref()
            .is_some_and(|e| e.flags & crate::vdbe::mem::flags::NULL == 0);
        if !has_msg {
            let c = self.err_code;
            self.error_with_msg(c, c.errstr());
        }
        let e = self.err.as_mut().expect("set above");
        e.value_text(Encoding::UTF16_NATIVE)
            .map(<[u8]>::to_vec)
            .unwrap_or_default()
    }

    /// `sqlite3_errstr`
    pub fn errstr(rc: ErrorCode) -> &'static str {
        rc.errstr()
    }

    /// `sqlite3_extended_result_codes`
    pub fn extended_result_codes(&mut self, on: bool) {
        self.err_mask = if on { 0xffff_ffff } else { 0xff };
    }

    /// `sqlite3_error_offset`: the byte offset of the last error in its
    /// SQL, or -1.
    pub fn error_offset(&self) -> i32 {
        if self.err_code != ErrorCode::OK {
            self.err_byte_offset
        } else {
            -1
        }
    }

    /// `sqlite3ExpirePreparedStatements`: mark every statement of the
    /// connection to be prepared again — at once (`code` 0) or when
    /// convenient (1).
    pub fn expire_prepared_statements(&mut self, code: u8) {
        self.expire_gen += 1;
        self.expire_code = code;
    }
}

impl Connection {
    /// `OptimizationEnabled(db, mask)`: none of the optimizations in `mask`
    /// (bits of [`opt`]) is turned off.
    pub fn opt_enabled(&self, mask: u32) -> bool {
        self.db_opt_flags & mask == 0
    }

    /// `SQLITE_FCNTL_FILE_POINTER`: run `f` on the open file of database
    /// `db_name` (the main one if `None`); `None` if there is no such
    /// database or file.
    pub fn with_db_file<R>(
        &mut self,
        db_name: Option<&[u8]>,
        f: impl FnOnce(&mut dyn crate::os::VfsFile) -> R,
    ) -> Option<R> {
        let i = match db_name {
            None => Some(0),
            Some(z) => crate::sql::build::find_db_name(self, z),
        }?;
        let bt = self.dbs.get_mut(i)?.bt.as_mut()?;
        let file = bt.pager_mut().file_mut()?;
        Some(f(file))
    }

    /// `sqlite3_file_control`: `op` on the file of database `db_name` (the
    /// main one if `None`).  `SQLITE_FCNTL_DATA_VERSION` (35, out: the
    /// pager's data version), `SQLITE_FCNTL_RESERVE_BYTES` (38, in: the
    /// new reserve if 0 to 255; out: the old) and `SQLITE_FCNTL_RESET_CACHE`
    /// (42), as [`crate::os::FileControl::Other`], are answered here; the
    /// rest go to the VFS.  `SQLITE_ERROR` for no such database.
    pub fn file_control(
        &mut self,
        db_name: Option<&[u8]>,
        op: &mut crate::os::FileControl,
    ) -> ErrorCode {
        use crate::os::FileControl;
        let i = match db_name {
            None => Some(0),
            Some(z) => crate::sql::build::find_db_name(self, z),
        };
        let Some(bt) = i
            .and_then(|i| self.dbs.get_mut(i))
            .and_then(|d| d.bt.as_mut())
        else {
            return ErrorCode::ERROR;
        };
        match op {
            FileControl::Other { op: 35, arg } => {
                *arg = i64::from(bt.pager().data_version());
                ErrorCode::OK
            }
            FileControl::Other { op: 38, arg } => {
                let new = *arg;
                *arg = i64::from(bt.requested_reserve());
                if (0..=255).contains(&new) {
                    let _ = bt.set_page_size(0, new as i32, false);
                }
                ErrorCode::OK
            }
            FileControl::Other { op: 42, .. } => {
                bt.clear_cache();
                ErrorCode::OK
            }
            _ => match bt.pager_mut().file_control(op) {
                Ok(()) => ErrorCode::OK,
                Err(rc) => rc,
            },
        }
    }
}
