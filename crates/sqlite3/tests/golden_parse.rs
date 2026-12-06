//! Compares the tokenizer and `sqlite3_incomplete` with output from the C
//! code.

mod common;
use common::{records, show, unhex, Mismatches};
use sqlite3::parse::{get_token, incomplete, ParserTokens, TokenizeOptions};

/// Raw token stream in the golden-file format: `type:len,` per token.
fn raw_tokens(sql: &[u8]) -> String {
    let mut out = String::new();
    let mut rest = sql;
    loop {
        let (n, tk) = get_token(rest);
        if n == 0 {
            break;
        }
        out.push_str(&format!("{}:{},", tk.code(), n));
        rest = &rest[n.min(rest.len())..];
    }
    if out.is_empty() {
        out.push('-');
    }
    out
}

/// Parser token stream in the golden-file format; 0 is end of input and
/// `E<offset>:<len>` an unrecognized token.
fn parser_tokens(sql: &[u8]) -> String {
    let mut out = String::new();
    for r in ParserTokens::new(sql, TokenizeOptions::default()) {
        match r {
            Ok(t) => out.push_str(&format!(
                "{}:{},",
                t.kind.map_or(0, |k| k.code()),
                t.text.len()
            )),
            Err(sqlite3::parse::TokenizeError::Unrecognized { offset, text }) => {
                out.push_str(&format!("E{offset}:{}", text.len()));
            }
            Err(e) => panic!("{e}"),
        }
    }
    out
}

#[test]
fn tokenizer_matches_c() {
    let mut m = Mismatches::default();
    for r in records("tokens.txt") {
        let sql = unhex(&r[0]);
        let raw = raw_tokens(&sql);
        m.check(raw == r[1], || {
            format!(
                "get_token on {}:\n  rust {raw}\n  C    {}",
                show(&sql),
                r[1]
            )
        });
        let ps = parser_tokens(&sql);
        m.check(ps == r[2], || {
            format!(
                "parser stream on {}:\n  rust {ps}\n  C    {}",
                show(&sql),
                r[2]
            )
        });
    }
    m.finish("tokenizer");
}

#[test]
fn incomplete_matches_c() {
    let mut m = Mismatches::default();
    for r in records("complete.txt") {
        let sql = unhex(&r[0]);
        let want: i64 = r[1].parse().unwrap();
        let got = incomplete(&sql);
        m.check(got == want, || {
            format!("incomplete({}) = {got:#x}, C gives {want:#x}", show(&sql))
        });
    }
    m.finish("sqlite3_incomplete");
}
