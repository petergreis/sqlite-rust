//! The parser engine against C (Phase 6 step 1).
//!
//! `tools/golden/parser_golden.c` prepares 20,000 statements from SQLite's
//! own test scripts with C's parser trace on and records a hash of each
//! trace (every input token, shift, reduce, fallback, wildcard, syntax
//! error and stack growth) and the error, if any.  This test parses the
//! same statements with the port's engine and tables, tracing the same
//! way.  The grammar actions are not ported yet, so they do nothing here
//! but end the statement (`cmdx ::= cmd`); where one of C's actions
//! stopped the statement with an error (a missing table, say), only the
//! trace up to that point is compared.

use std::fmt::Write as _;

use sqlite3::parse::lemon::{run_parser, Actions, Driver, Entry, Parser};
use sqlite3::parse::tables::YY_RULE_NAME;
use sqlite3::parse::{TokenizeError, TokenizeOptions};

/// A token's text (C's `Token`).
#[derive(Debug, Default, Clone)]
struct Tok(Vec<u8>);

/// Actions that only end the statement.
struct Stub {
    err: Option<(i32, Vec<u8>)>,
    done: bool,
}

const RULE_CMDX: u16 = 2;

impl Actions for Stub {
    type Minor = Tok;
    fn reduce(&mut self, rule: u16, _rhs: &mut [Entry<Tok>], _la: &Tok) -> Tok {
        if rule == RULE_CMDX {
            // sqlite3FinishCoding: the statement is done.
            self.done = true;
        }
        Tok::default()
    }
    fn syntax_error(&mut self, _major: u16, minor: &Tok) {
        if self.err.is_none() {
            let msg = if minor.0.is_empty() {
                b"incomplete input".to_vec()
            } else {
                let mut m = b"near \"".to_vec();
                m.extend_from_slice(&minor.0);
                m.extend_from_slice(b"\": syntax error");
                m
            };
            self.err = Some((1, msg));
        }
    }
    fn stack_overflow(&mut self) {
        if self.err.is_none() {
            self.err = Some((1, b"Recursion limit".to_vec()));
        }
    }
    fn stack_size_limit(&self) -> usize {
        2500 // SQLITE_LIMIT_PARSER_DEPTH
    }
}

impl Driver for Stub {
    fn token(&mut self, text: &[u8], _offset: usize) -> Tok {
        Tok(text.to_vec())
    }
    fn stop(&self) -> bool {
        self.err.is_some() || self.done
    }
    fn tokenize_error(&mut self, e: TokenizeError) {
        self.err = Some(match e {
            TokenizeError::TooBig => (18, b"string or blob too big".to_vec()),
            e => (1, e.to_string().into_bytes()),
        });
    }
}

fn fnv(h: u64, z: &[u8]) -> u64 {
    z.iter()
        .fold(h, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3))
}

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len() / 2)
        .map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap())
        .collect()
}

#[test]
fn rule_numbers() {
    assert_eq!(YY_RULE_NAME[usize::from(RULE_CMDX)], "cmdx ::= cmd");
}

#[test]
fn parser_traces_match_c() {
    let golden = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/parser.txt"),
    )
    .unwrap();
    let lines: Vec<&str> = golden.lines().collect();
    let (mut n, mut n_full) = (0, 0);
    let mut i = 0;
    while i < lines.len() {
        let l = lines[i];
        i += 1;
        let Some(h) = l.strip_prefix("s ") else {
            continue;
        };
        let sql = if h == "-" { Vec::new() } else { unhex(h) };
        let r: Vec<&str> = lines[i].split(' ').collect();
        i += 1;
        let (class, n_ret): (&str, usize) = (r[1], r[2].parse().unwrap());
        let (c_prefix, c_full, c_rc) = (r[3], r[4], r[5].parse::<i32>().unwrap());
        let c_msg = unhex(r[6]);

        let mut a = Stub {
            err: None,
            done: false,
        };
        let mut p = Parser::new();
        p.set_trace("parser: ");
        run_parser(&mut a, &sql, TokenizeOptions::default(), &mut p);
        let trace = p.take_trace();
        let (mut h_full, mut h_prefix, mut rets) = (0xcbf2_9ce4_8422_2325u64, 0, 0);
        let mut prefix_at = None;
        for line in trace.split_inclusive('\n') {
            h_full = fnv(h_full, line.as_bytes());
            if line.starts_with("parser: Return.") {
                rets += 1;
                if rets == n_ret {
                    h_prefix = h_full;
                    prefix_at = Some(());
                }
            }
        }
        if n_ret == 0 {
            h_prefix = 0xcbf2_9ce4_8422_2325;
            prefix_at = Some(());
        }
        let sql_text = String::from_utf8_lossy(&sql);
        let at = i - 1;
        let ctx = || format!("golden line {at}: statement {sql_text:?}\nport's trace:\n{trace}");
        n += 1;
        if class == "F" {
            n_full += 1;
            assert_eq!(format!("{h_full:016x}"), c_full, "{}", ctx());
            match &a.err {
                None => assert_eq!(
                    c_rc,
                    0,
                    "C failed: {:?}\n{}",
                    String::from_utf8_lossy(&c_msg),
                    ctx()
                ),
                Some((rc, msg)) => {
                    assert_eq!((*rc, msg.as_slice()), (c_rc, c_msg.as_slice()), "{}", ctx());
                }
            }
        } else {
            assert!(prefix_at.is_some(), "the port stopped early: {}", ctx());
            assert_eq!(format!("{h_prefix:016x}"), c_prefix, "{}", ctx());
        }
    }
    let mut s = String::new();
    let _ = write!(s, "{n} statements, {n_full} compared in full");
    eprintln!("{s}");
    assert!(n > 20_000);
}
