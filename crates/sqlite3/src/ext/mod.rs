//! Extensions from `ext/` in the C tree, which C compiles in with
//! `SQLITE_ENABLE_*` options.  Each one is registered on a connection by
//! its `init` function.

pub mod fts5;
pub mod rtree;
