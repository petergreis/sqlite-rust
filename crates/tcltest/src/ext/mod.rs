//! Extensions of `ext/misc` that testfixture links in and tests load
//! with `load_static_extension`, ported: each `init` registers what the C
//! extension's `sqlite3_*_init` does.

use sqlite3::connection::Connection;
use sqlite3::error::ErrorCode;

mod decimal;
mod eval;
mod ieee754;
mod series;
mod wholenumber;

/// Run extension `name`'s initializer on `db`: its result code and error
/// message, or `None` if there is no such extension (or not one the
/// harness offers: `tools/tcltest/server.c` has the same list).
pub(crate) fn init(db: &mut Connection, name: &str) -> Option<(ErrorCode, Option<Vec<u8>>)> {
    let rc = match name {
        "decimal" => decimal::init(db),
        "eval" => eval::init(db),
        "ieee754" => ieee754::init(db),
        "series" => series::init(db),
        "wholenumber" => wholenumber::init(db),
        _ => return None,
    };
    Some((rc, None))
}
