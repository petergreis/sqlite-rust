//! Port of `test/tokenize.test`.
//!
//! The TCL tests run `catchsql` and check the error message.  Until the
//! parser is ported, these check the same thing at the tokenizer: the token
//! stream that `sqlite3RunParser` would build stops with the same
//! "unrecognized token" error.

use sqlite3::parse::{tokens, ParserTokens, Tk, TokenizeOptions};

/// The first tokenizer error for `sql`, as SQLite would report it.
fn tokenize_error(sql: &str) -> Option<String> {
    ParserTokens::new(sql.as_bytes(), TokenizeOptions::default())
        .find_map(Result::err)
        .map(|e| e.to_string())
}

#[test]
fn tokenize_1_malformed_exponents() {
    let cases = [
        ("1.1", "SELECT 1.0e+", "1.0e"),
        ("1.2", "SELECT 1.0E+", "1.0E"),
        ("1.3", "SELECT 1.0e-", "1.0e"),
        ("1.4", "SELECT 1.0E-", "1.0E"),
        ("1.5", "SELECT 1.0e+/", "1.0e"),
        ("1.6", "SELECT 1.0E+:", "1.0E"),
        ("1.7", "SELECT 1.0e-:", "1.0e"),
        ("1.8", "SELECT 1.0E-/", "1.0E"),
        ("1.9", "SELECT 1.0F+5", "1.0F"),
        ("1.10", "SELECT 1.0d-10", "1.0d"),
        ("1.11", "SELECT 1.0e,5", "1.0e"),
        ("1.12", "SELECT 1.0E.10", "1.0E"),
    ];
    for (name, sql, tok) in cases {
        assert_eq!(
            tokenize_error(sql),
            Some(format!("unrecognized token: \"{tok}\"")),
            "tokenize-{name}"
        );
    }
}

/// tokenize-2.1: `/*` at the very end is not a comment but `/` then `*`
/// (the parser then reports `near "*": syntax error`).
#[test]
fn tokenize_2_1_unterminated_comment_start() {
    let kinds: Vec<Tk> = tokens(b"SELECT 1, 2 /*")
        .map(|t| t.kind)
        .filter(|k| *k != Tk::Space)
        .collect();
    assert_eq!(
        kinds,
        [
            Tk::Select,
            Tk::Integer,
            Tk::Comma,
            Tk::Integer,
            Tk::Slash,
            Tk::Star
        ]
    );
    assert_eq!(tokenize_error("SELECT 1, 2 /*"), None);
}

/// tokenize-2.2: `/* ` runs to the end of input as a comment, and the
/// statement is `SELECT 1, 2`.
#[test]
fn tokenize_2_2_comment_to_end_of_input() {
    let kinds: Vec<Option<Tk>> = ParserTokens::new(b"SELECT 1, 2 /* ", TokenizeOptions::default())
        .map(|r| r.unwrap().kind)
        .collect();
    assert_eq!(
        kinds,
        [
            Some(Tk::Select),
            Some(Tk::Integer),
            Some(Tk::Comma),
            Some(Tk::Integer),
            Some(Tk::Semi),
            None
        ]
    );
}
