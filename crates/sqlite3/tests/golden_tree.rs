//! Parse trees against C (Phase 6 step 2).
//!
//! `tools/golden/tree_golden.c` prepares 18,000 statements from SQLite's
//! own test scripts with C's grammar actions patched (`tree_patch.py`) to
//! print, with C's tree viewer, the trees they build: the SELECT, INSERT,
//! UPDATE and DELETE statements with their RETURNING lists, and the trees
//! the DDL actions receive.  It records a hash of each printed tree, where
//! the parse stopped, and the error, if any.  This test parses the same
//! statements with the port's grammar actions, prints the trees with the
//! port's tree viewer, and compares.
//!
//! The port's DDL actions and code generators are not written yet, so C
//! can stop a statement with an error the port cannot raise (a missing
//! table, a table that already exists, ...).  Then C's trees must be the
//! first of the port's, and the port must not have stopped earlier.  When
//! C's error is one the grammar actions raise (a syntax error, a window
//! that cannot be overridden, ...), the port must raise the same error at
//! the same token, with the same trees.
//!
//! With `TREE_FULL_FILE` set to the output of `TREE_FULL=1 tree_golden`,
//! a mismatch also shows C's trees.

use std::collections::HashMap;

use sqlite3::connection::Connection;
use sqlite3::parse::tables::YY_RULE_NAME;
use sqlite3::sql::{Parse, run_parser};
use sqlite3::utf::Encoding;

/// The errors the port's grammar actions and parser raise.
const PARSE_ERRORS: &[&str] = &[
    ": syntax error",
    "incomplete input",
    "unrecognized token: ",
    "Recursion limit",
    "Expression tree is too large",
    "unknown table option: ",
    "unsupported frame specification",
    "no such window: ",
    "cannot override ",
    "DISTINCT is not supported for window functions",
    "duplicate WITH table name: ",
    "cannot use RETURNING in a trigger",
    "unknown join type: ",
    "a JOIN clause is required before ",
    " clause should come after ",
    "too many terms in compound SELECT",
    "syntax error after column name ",
    "clause is not allowed on UPDATE or DELETE statements within triggers",
    "too many FROM clause terms",
    "IN(...) element has ",
    "too many arguments on function ",
    "ORDER BY may not be used with non-aggregate ",
    "too many terms in ORDER BY clause",
    "variable number must be between ",
    "too many SQL variables",
    " columns assigned ",
    "too many columns in set list",
];

/// Errors the grammar actions raise that C's code generators can raise too
/// (when resolving a window by name, coding a vector assignment, checking
/// the depth of a whole statement, flattening an UPDATE's FROM clause into
/// its table list, ...).  If C stops with one of these at
/// the end of the statement and the port does not, C raised it after the
/// parse.
const LATER_TOO: &[&str] = &[
    "no such window: ",
    "cannot override ",
    " columns assigned ",
    "Expression tree is too large",
    "too many FROM clause terms",
    "ORDER BY may not be used with non-aggregate ",
];

fn fnv(z: &[u8]) -> u64 {
    z.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3)
    })
}

fn unhex(s: &str) -> Vec<u8> {
    if s == "-" || s == "N" {
        return Vec::new();
    }
    (0..s.len() / 2)
        .map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap())
        .collect()
}

/// The port's trees, split at "#rule" lines.
fn split_dumps(out: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i < out.len() {
        if (i == 0 || out[i - 1] == b'\n') && out[i..].starts_with(b"#rule ") {
            starts.push(i);
        }
        i += 1;
    }
    let mut v = Vec::new();
    for (k, &s) in starts.iter().enumerate() {
        let e = starts.get(k + 1).copied().unwrap_or(out.len());
        v.push(&out[s..e]);
    }
    v
}

/// C's trees in full, by statement (from a `TREE_FULL=1` run), if given.
fn full_trees() -> HashMap<String, Vec<String>> {
    let mut m = HashMap::new();
    let Ok(path) = std::env::var("TREE_FULL_FILE") else {
        return m;
    };
    let text = std::fs::read_to_string(path).expect("TREE_FULL_FILE");
    let mut key = String::new();
    let mut dumps: Vec<String> = Vec::new();
    for l in text.lines() {
        if let Some(h) = l.strip_prefix("s ") {
            if !key.is_empty() {
                m.insert(std::mem::take(&mut key), std::mem::take(&mut dumps));
            }
            key = h.to_string();
        } else if let Some(d) = l.strip_prefix("| ") {
            if d.starts_with("#rule ") {
                dumps.push(String::new());
            }
            if let Some(last) = dumps.last_mut() {
                last.push_str(d);
                last.push('\n');
            }
        }
    }
    if !key.is_empty() {
        m.insert(key, dumps);
    }
    m
}

#[test]
fn rule_numbers() {
    for (n, text) in [
        (2, "cmdx ::= cmd"),
        (84, "cmd ::= select"),
        (88, "selectnowith ::= selectnowith multiselect_op oneselect"),
        (
            115,
            "seltablist ::= stl_prefix LP seltablist RP as on_using",
        ),
        (
            164,
            "cmd ::= with insert_cmd INTO xfullname idlist_opt select upsert",
        ),
        (223, "expr ::= expr in_op LP exprlist RP"),
        (
            261,
            "trigger_decl ::= temp TRIGGER ifnotexists nm dbnm trigger_time trigger_event ON fullname foreach_clause when_clause",
        ),
        (
            301,
            "cmd ::= ALTER TABLE fullname ADD CHECK LP expr RP onconf",
        ),
        (
            327,
            "frame_opt ::= range_or_rows BETWEEN frame_bound_s AND frame_bound_e frame_exclude_opt",
        ),
        (347, "term ::= QNUMBER"),
        (348, "input ::= cmdlist"),
    ] {
        assert_eq!(YY_RULE_NAME[n], text, "rule {n}");
    }
}

#[test]
fn trees_match_c() {
    let golden = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/tree.txt"),
    )
    .unwrap();
    let full = full_trees();
    let lines: Vec<&str> = golden.lines().collect();
    let mut db = Connection::new(Encoding::Utf8);
    // (tools/golden/tree_patch.py makes C build every multi-row VALUES
    // as a compound.)
    db.multi_values_compound = true;
    let (mut n, mut n_strict, mut n_trees) = (0, 0, 0);
    let mut failures = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let Some(h) = lines[i].strip_prefix("s ") else {
            i += 1;
            continue;
        };
        let sql = unhex(h);
        let r: Vec<&str> = lines[i + 1].split(' ').collect();
        let (c_rc, c_last, c_n): (i32, i64, usize) = (
            r[1].parse().unwrap(),
            r[2].parse().unwrap(),
            r[3].parse().unwrap(),
        );
        let c_msg = String::from_utf8_lossy(&unhex(r[4])).into_owned();
        let c_dumps: Vec<(u64, usize)> = (0..c_n)
            .map(|k| {
                let d: Vec<&str> = lines[i + 2 + k].split(' ').collect();
                (
                    u64::from_str_radix(d[1], 16).unwrap(),
                    d[2].parse().unwrap(),
                )
            })
            .collect();
        let at = i + 1;
        i += 2 + c_n;
        n += 1;

        let mut p = Parse::new(&mut db, &sql);
        p.tree_trace = Some(Vec::new());
        run_parser(&mut p);
        let out = p.tree_trace.take().unwrap();
        let p_last = p.last_token.map_or(-1, |t| t as i64);
        let p_msg = p
            .z_err_msg
            .as_ref()
            .map(|m| String::from_utf8_lossy(m).into_owned());
        let p_err = p.n_err > 0;
        let dumps = split_dumps(&out);
        let hashes: Vec<u64> = dumps.iter().map(|d| fnv(d)).collect();

        let later = !p_err && p_last == c_last && LATER_TOO.iter().any(|e| c_msg.contains(e));
        let strict = c_rc == 0 || (!later && PARSE_ERRORS.iter().any(|e| c_msg.contains(e)));
        let problem = if strict {
            n_strict += 1;
            if c_rc == 0 && p_err {
                Some(format!("the port failed: {:?}", p_msg))
            } else if c_rc != 0 && p_msg.as_deref() != Some(c_msg.as_str()) {
                Some(format!("error {:?}, C's {:?}", p_msg, c_msg))
            } else if c_rc != 0 && p_last != c_last {
                Some(format!("stopped at {p_last}, C at {c_last}"))
            } else if hashes.len() != c_dumps.len() {
                Some(format!("{} trees, C has {}", hashes.len(), c_dumps.len()))
            } else {
                hashes
                    .iter()
                    .zip(&c_dumps)
                    .position(|(a, b)| *a != b.0)
                    .map(|k| format!("tree {k} differs"))
            }
        } else if p_err && p_last < c_last {
            Some(format!(
                "the port stopped at {p_last} ({:?}), before C ({c_last}: {c_msg:?})",
                p_msg
            ))
        } else if hashes.len() < c_dumps.len() {
            Some(format!(
                "{} trees, C has {} before its error {c_msg:?}",
                hashes.len(),
                c_dumps.len()
            ))
        } else {
            hashes
                .iter()
                .zip(&c_dumps)
                .position(|(a, b)| *a != b.0)
                .map(|k| format!("tree {k} differs (C stopped: {c_msg:?})"))
        };
        n_trees += c_dumps.len();
        if let Some(why) = problem {
            let c_full = full.get(h).map(|d| d.join("")).unwrap_or_default();
            failures.push(format!(
                "golden line {at}: {}\n  {why}\n--- port's trees:\n{}--- C's trees:\n{c_full}",
                String::from_utf8_lossy(&sql),
                String::from_utf8_lossy(&out),
            ));
        }
    }
    eprintln!(
        "{n} statements ({n_strict} with nothing C does that the port does not yet), \
         {n_trees} trees, {} mismatches",
        failures.len()
    );
    for f in failures.iter().take(5) {
        eprintln!("{f}");
    }
    assert!(failures.is_empty(), "{} statements differ", failures.len());
    assert!(n > 18_000);
}
