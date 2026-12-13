//! Extensions of `ext/misc` that testfixture links in and tests load
//! with `load_static_extension`, ported: each `init` registers what the C
//! extension's `sqlite3_*_init` does.

use sqlite3::connection::Connection;
use sqlite3::error::ErrorCode;

mod csv;
mod decimal;
mod eval;
mod ieee754;
mod prefixes;
mod qpvtab;
mod randomjson;
mod regexp;
mod remember;
mod series;
mod stmtrand;
mod strdup;
mod wholenumber;

/// Run extension `name`'s initializer on `db`: its result code and error
/// message, or `None` if there is no such extension (or not one the
/// harness offers: `tools/tcltest/server.c` has the same list).
pub(crate) fn init(db: &mut Connection, name: &str) -> Option<(ErrorCode, Option<Vec<u8>>)> {
    let rc = match name {
        "csv" => csv::init(db),
        "decimal" => decimal::init(db),
        "eval" => eval::init(db),
        "ieee754" => ieee754::init(db),
        "prefixes" => prefixes::init(db),
        "qpvtab" => qpvtab::init(db),
        "randomjson" => randomjson::init(db),
        "regexp" => regexp::init(db),
        "remember" => remember::init(db),
        "series" => series::init(db),
        "stmtrand" => stmtrand::init(db),
        "strdup" => strdup::init(db),
        "wholenumber" => wholenumber::init(db),
        _ => return None,
    };
    Some((rc, None))
}
