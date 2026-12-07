//! The database connection (C's `sqlite3`), as far as it exists so far.
//!
//! The VDBE needs a connection to run: the text encoding, the limits, the
//! interrupt flag, change counters and so on.  This holds those parts;
//! Phase 7 (`main.c`) grows it into the whole connection.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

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

/// A database connection (the part of C's `sqlite3` ported so far).
#[derive(Debug)]
pub struct Connection {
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
}

impl Default for Connection {
    fn default() -> Self {
        Connection::new(Encoding::Utf8)
    }
}

impl Connection {
    /// A connection whose database uses `enc`.
    pub fn new(enc: Encoding) -> Connection {
        Connection {
            enc,
            limits: DEFAULT_LIMITS,
            flags: 0,
            interrupt: InterruptHandle::default(),
            n_change: 0,
            n_total_change: 0,
            last_rowid: 0,
            n_vdbe_active: 0,
            n_vdbe_exec: 0,
        }
    }

    /// `db->aLimit[i]`
    pub fn limit(&self, i: usize) -> i32 {
        self.limits[i]
    }
}
