//! Extensions of `ext/misc` that testfixture links in and tests load
//! with `load_static_extension`, ported: each `init` registers what the C
//! extension's `sqlite3_*_init` does.

use sqlite3::connection::Connection;
use sqlite3::error::ErrorCode;

mod closure;
mod csv;
mod decimal;
mod eval;
mod explain;
mod fileio;
mod fuzzer;
mod ieee754;
pub(crate) mod mmapwarm;
mod nextchar;
pub(crate) mod normalize;
mod prefixes;
mod qpvtab;
mod randomjson;
mod regexp;
mod remember;
mod series;
mod spellfix;
mod stmtrand;
mod strdup;
mod totype;
mod unionvtab;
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
        "unionvtab" => unionvtab::init(db),
        "totype" => totype::init(db),
        "explain" => explain::init(db),
        "closure" => closure::init(db),
        "fuzzer" => fuzzer::init(db),
        "spellfix" => spellfix::init(db),
        "nextchar" => nextchar::init(db),
        "wholenumber" => wholenumber::init(db),
        "fileio" => fileio::init(db),
        _ => return None,
    };
    Some((rc, None))
}
