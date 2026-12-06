//! Port of `test/keyword1.test`, as far as it goes without the engine.
//!
//! The TCL test creates a table, an index and a column named after each
//! keyword in its list and queries them.  That works because these keywords
//! "fall back" to plain identifiers in the grammar.  This port checks that
//! property directly: each word is a keyword, and its token falls back to
//! an identifier.  The SQL part will be added once the parser and VDBE are
//! ported.

use sqlite3::parse::{keyword_code, Tk};

const KWLIST: &[&str] = &[
    "abort",
    "after",
    "analyze",
    "asc",
    "attach",
    "before",
    "begin",
    "by",
    "cascade",
    "cast",
    "column",
    "conflict",
    "current_date",
    "current_time",
    "current_timestamp",
    "database",
    "deferred",
    "desc",
    "detach",
    "end",
    "each",
    "exclusive",
    "explain",
    "fail",
    "for",
    "glob",
    "if",
    "ignore",
    "immediate",
    "initially",
    "instead",
    "key",
    "like",
    "match",
    "of",
    "offset",
    "plan",
    "pragma",
    "query",
    "raise",
    "recursive",
    "regexp",
    "reindex",
    "release",
    "rename",
    "replace",
    "restrict",
    "rollback",
    "row",
    "savepoint",
    "temp",
    "temporary",
    "trigger",
    "vacuum",
    "view",
    "virtual",
    "with",
    "without",
];

#[test]
fn keyword1_words_can_be_identifiers() {
    for kw in KWLIST {
        let tk = keyword_code(kw.as_bytes());
        assert_ne!(tk, Tk::Id, "{kw} should be a keyword");
        assert!(
            tk.falls_back_to_id(),
            "keyword1-{kw}: {} does not fall back to ID",
            tk.name()
        );
        // Case does not matter.
        assert_eq!(keyword_code(kw.to_uppercase().as_bytes()), tk);
    }
}

/// Reserved words that do not fall back, for contrast.
#[test]
fn reserved_words_do_not_fall_back() {
    for kw in [
        "select", "from", "where", "table", "create", "and", "or", "not", "null",
    ] {
        assert!(!keyword_code(kw.as_bytes()).falls_back_to_id(), "{kw}");
    }
}
