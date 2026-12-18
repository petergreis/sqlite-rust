//! Port of the `sqlite3_complete()` tests in `test/main.test` (main-1.*).
//!
//! The rest of main.test (main-2.* onwards) opens databases and runs SQL.
//! It will be ported with the engine.

use sqlite3::parse::complete;

fn c(sql: &str) -> u8 {
    u8::from(complete(sql.as_bytes()))
}

#[test]
fn main_1_basic() {
    assert_eq!(c("This is a test"), 0, "main-1.1");
    assert_eq!(c("\n  "), 0, "main-1.2.0");
    assert_eq!(c(""), 0, "main-1.2.1");
    assert_eq!(c("\n     -- a comment ;\n  "), 0, "main-1.3.0");
    assert_eq!(c("\n     /* a comment ; */\n  "), 0, "main-1.3.1");
    assert_eq!(c("\n     -- a comment ;\n     ;\n  "), 1, "main-1.4.0");
    assert_eq!(c("\n     /* a comment ; */\n     ;\n  "), 1, "main-1.4.1");
    assert_eq!(c("\n     /* a comment ; */ ;\n  "), 1, "main-1.4.2");
    assert_eq!(c("DROP TABLE 'xyz;"), 0, "main-1.5");
    assert_eq!(c("DROP TABLE 'xyz';"), 1, "main-1.6");
    assert_eq!(c("DROP TABLE \"xyz;"), 0, "main-1.7");
    assert_eq!(c("DROP TABLE \"xyz';"), 0, "main-1.8");
    assert_eq!(c("DROP TABLE \"xyz\";"), 1, "main-1.9");
    assert_eq!(c("DROP TABLE xyz; hi"), 0, "main-1.10");
    assert_eq!(c("DROP TABLE xyz; "), 1, "main-1.11");
    assert_eq!(c("DROP TABLE xyz; -- hi "), 0, "main-1.12");
    assert_eq!(c("DROP TABLE xyz; -- hi\n  "), 1, "main-1.13");
    assert_eq!(c("SELECT a-b FROM t1; "), 1, "main-1.14");
    assert_eq!(c("SELECT a/e FROM t1 "), 0, "main-1.15");
    assert_eq!(c("\n    CREATE TABLE abc(x,y);\n  "), 1, "main-1.16");
}

#[test]
fn main_1_triggers() {
    let cases: &[(&str, &str, u8)] = &[
        (
            "1.17",
            "\n      CREATE TRIGGER xyz AFTER DELETE abc BEGIN UPDATE pqr;\n    ",
            0,
        ),
        (
            "1.17.2",
            "\n      EXPLAIN CREATE TRIGGER xyz AFTER DELETE abc BEGIN UPDATE pqr;\n    ",
            0,
        ),
        (
            "1.17.3",
            "\n      EXPLAIN QUERY PLAN CREATE TRIGGER xyz AFTER DELETE abc BEGIN UPDATE pqr;\n    ",
            0,
        ),
        (
            "1.18",
            "\n      CREATE TRIGGER xyz AFTER DELETE abc BEGIN UPDATE pqr; END;\n    ",
            1,
        ),
        (
            "1.19",
            "\n      CREATE TRIGGER xyz AFTER DELETE abc BEGIN\n         UPDATE pqr;\n         unknown command;\n    ",
            0,
        ),
        (
            "1.20",
            "\n      CREATE TRIGGER xyz AFTER DELETE backend BEGIN\n         UPDATE pqr;\n    ",
            0,
        ),
        (
            "1.21",
            "\n      CREATE TRIGGER xyz AFTER DELETE end BEGIN\n         SELECT a, b FROM end;\n    ",
            0,
        ),
        (
            "1.22",
            "\n      CREATE TRIGGER xyz AFTER DELETE end BEGIN\n         SELECT a, b FROM end;\n      END;\n    ",
            1,
        ),
        (
            "1.23",
            "\n      CREATE TRIGGER xyz AFTER DELETE end BEGIN\n         SELECT a, b FROM end;\n      END;\n      SELECT a, b FROM end;\n    ",
            1,
        ),
        (
            "1.24",
            "\n      CREATE TRIGGER xyz AFTER DELETE [;end;] BEGIN\n         UPDATE pqr;\n    ",
            0,
        ),
        (
            "1.25",
            "\n      CREATE TRIGGER xyz AFTER DELETE backend BEGIN\n         UPDATE cantor SET a=[;end;];;;\n    ",
            0,
        ),
        (
            "1.26",
            "\n      CREATE -- a comment\n      TRIGGER exy AFTER DELETE backend BEGIN\n         UPDATE pqr SET a=5;\n    ",
            0,
        ),
        (
            "1.27.1",
            "\n      CREATE -- a comment\n      TRIGGERX tangentxx AFTER DELETE backend BEGIN\n         UPDATE pqr SET a=5;\n    ",
            1,
        ),
        (
            "1.27.2",
            "\n      CREATE/**/TRIGGER tiger00 AFTER DELETE backend BEGIN\n         UPDATE pqr SET a=5;\n    ",
            0,
        ),
        (
            "1.27.3",
            "\n        /* */ EXPLAIN -- A comment\n        CREATE/**/TRIGGER ezxyz12 AFTER DELETE backend BEGIN\n           UPDATE pqr SET a=5;\n      ",
            0,
        ),
        (
            "1.27.4",
            "\n      BOGUS token\n      CREATE  TRIGGER xyz AFTER DELETE backend BEGIN\n         UPDATE pqr SET a=5;\n    ",
            1,
        ),
        (
            "1.27.5",
            "\n        EXPLAIN \n        CREATE TEMP TRIGGER xyz AFTER DELETE backend BEGIN\n           UPDATE pqr SET a=5;\n      ",
            0,
        ),
        (
            "1.28",
            "\n      CREATE TEMPORARY TRIGGER xyz AFTER DELETE backend BEGIN\n         UPDATE pqr SET a=5;\n    ",
            0,
        ),
        (
            "1.29",
            "\n      CREATE TRIGGER xyz AFTER DELETE backend BEGIN\n         UPDATE pqr SET a=5;\n         EXPLAIN select * from xyz;\n    ",
            0,
        ),
    ];
    for (name, sql, want) in cases {
        assert_eq!(c(sql), *want, "main-{name}");
    }
}

#[test]
fn main_1_comments_and_quotes() {
    assert_eq!(
        c("\n     CREATE TABLE /* In comment ; */\n  "),
        0,
        "main-1.30"
    );
    assert_eq!(
        c("\n     CREATE TABLE /* In comment ; */ hi;\n  "),
        1,
        "main-1.31"
    );
    assert_eq!(
        c("\n     CREATE TABLE /* In comment ; */;\n  "),
        1,
        "main-1.31b"
    );
    assert_eq!(
        c(
            "\n     stuff;\n     /*\n       CREATE TABLE\n       multiple lines\n       of text\n     */\n  "
        ),
        1,
        "main-1.32"
    );
    assert_eq!(
        c("\n     /*\n       CREATE TABLE\n       multiple lines\n       of text;\n  "),
        0,
        "main-1.33"
    );
    assert_eq!(
        c("\n     /*\n       CREATE TABLE\n       multiple lines \"*/\n       of text;\n  "),
        1,
        "main-1.34"
    );
    assert_eq!(c("hi /**/ there;"), 1, "main-1.35");
    assert_eq!(c("hi there/***/;"), 1, "main-1.36");
    assert_eq!(c("hi there/**"), 0, "main-1.37");
    assert_eq!(c("hi [there"), 0, "main-1.38");
}

/// Bytes below 0x20 are never identifier characters; bytes 0x80 and above
/// always are.
#[test]
fn main_1_100_identifier_bytes() {
    assert!(
        complete(b"create \x1f\x1e\x1d\x1ctrigger\x01\x02;"),
        "main-1.100"
    );
    assert!(complete(b"create trigger\x80;"), "main-1.101");
    assert!(complete(b"create \x80trigger;"), "main-1.102");
}
