//! An idiomatic Rust port of SQLite 3.54.1.
//!
//! The port works bottom-up through SQLite's layers.  See `PORTING.md` at
//! the workspace root for the full map from C source files to Rust modules
//! and what is done so far.
//!
//! ```text
//!   interface   main.c, legacy.c, vdbeapi.c, table.c, ...
//!   front end   tokenize.c [ported], complete.c [ported], parse.y,
//!               build.c, select.c, expr.c, where*.c, ...
//!   VDBE        vdbe.c, vdbeaux.c, vdbemem.c, vdbesort.c, func.c, date.c
//!   b-tree      btree.c [ported]
//!   pager       pager.c [ported], wal.c [ported], pcache*.c [ported],
//!               memjournal.c [ported], bitvec.c [ported]
//!   OS          os.c [ported], os_unix.c [ported], os_win.c, memdb.c
//!   utilities   util.c [ported], utf.c [ported], random.c [ported],
//!               global.c [tables ported], hash.c [ported],
//!               printf.c [ported], rowset.c [ported], status.c [partly],
//!               malloc.c [ported], mutex*.c [ported], threads.c [ported],
//!               fault.c [ported]
//! ```
//!
//! Ground rules:
//!
//! * No `unsafe` (the workspace forbids it).
//! * Behaviour matches C exactly wherever it is observable: file format,
//!   results, error messages, rounding, and the leniency of the text
//!   decoders.  Tests compare against output from the C library.
//! * Each item's documentation names the C function or macro it replaces,
//!   so the port can be checked against the original side by side.
//! * Byte slices stand in for C strings.  The end of the slice acts as the
//!   NUL terminator, and so does an embedded NUL wherever C would stop.

#![warn(missing_debug_implementations)]

pub mod backup;
pub mod bitvec;
pub mod btree;
pub mod connection;
pub mod dbconfig;
pub mod error;
pub mod ext;
pub mod hash;
pub mod hooks;
pub mod log;
pub mod malloc;
pub mod mutex;
pub mod open;
pub mod os;
pub mod pager;
pub mod parse;
pub mod pcache;
pub mod printf;
pub mod random;
pub mod rowset;
pub mod serialize;
pub mod sql;
pub mod status;
pub mod table;
pub mod threads;
pub mod utf;
pub mod util;
pub mod vdbe;
pub mod vtab;
pub mod wal;

/// The SQLite version this port tracks (`SQLITE_VERSION`).
pub const SQLITE_VERSION: &str = "3.54.1";
/// `SQLITE_VERSION_NUMBER`
pub const SQLITE_VERSION_NUMBER: i32 = 3_054_001;
