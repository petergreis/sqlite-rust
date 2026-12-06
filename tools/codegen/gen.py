#!/usr/bin/env python3
"""Generate crates/sqlite3/src/parse/token.rs and keywords.rs.

usage: gen.py WORKDIR OUTDIR

WORKDIR must hold parse.h and parse.c (from lemon) and kwlist.txt (output
of list_keywords).  run.sh produces all three.
"""
import os
import re
import sys


def camel(name):
    return "".join(p.capitalize() for p in name.lower().split("_"))


def gen_tokens(work):
    toks = [(m.group(1), int(m.group(2)))
            for m in re.finditer(r"#define TK_(\w+)\s+(\d+)", open(os.path.join(work, "parse.h")).read())]
    assert all(toks[i][1] == i + 1 for i in range(len(toks))), "token codes are not dense"
    parse_c = open(os.path.join(work, "parse.c")).read()
    sec = parse_c[parse_c.index("static const YYCODETYPE yyFallback"):]
    sec = sec[: sec.index("};")]
    id_code = dict(toks)["ID"]
    fallback = [m.group(1) for m in re.finditer(r"^\s+%d,\s+/\*\s+(\w+) => ID" % id_code, sec, re.M)]

    o = ["""//! Token codes.
//!
//! These are the `TK_*` constants that the Lemon parser generator writes to
//! `parse.h` from `parse.y`.  The numeric values matter: the tokenizer and
//! parser compare them (`tokenType >= TK_WINDOW`), and code generation stores
//! some of them in `Expr.op`.  This file was generated from `parse.y` in
//! SQLite 3.54.1 by `tools/codegen/run.sh`; regenerate it if the grammar
//! changes.

/// A token or expression-node code (`TK_*`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
#[non_exhaustive]
pub enum Tk {"""]
    for n, v in toks:
        o.append(f"    /// `TK_{n}`\n    {camel(n)} = {v},")
    o.append("}\n\nimpl Tk {\n    /// Every token code, in numeric order.")
    o.append(f"    pub const ALL: [Tk; {len(toks)}] = [")
    for n, _ in toks:
        o.append(f"        Tk::{camel(n)},")
    o.append("""    ];

    /// The numeric `TK_*` value.
    #[inline]
    pub fn code(self) -> u8 {
        self as u8
    }

    /// Look up a token by its numeric value.
    pub fn from_code(code: u8) -> Option<Tk> {
        Self::ALL.get(usize::from(code).checked_sub(1)?).copied()
    }

    /// The name without the `TK_` prefix, as in `parse.h`.
    pub fn name(self) -> &'static str {
        match self {""")
    for n, _ in toks:
        o.append(f'            Tk::{camel(n)} => "{n}",')
    o.append("""        }
    }

    /// `sqlite3ParserFallback`: keywords that the grammar lets fall back to
    /// an identifier (`%fallback ID ...` in `parse.y`).
    pub fn falls_back_to_id(self) -> bool {
        matches!(
            self,""")
    o.append("            " + "\n                | ".join(f"Tk::{camel(n)}" for n in fallback))
    o.append("""        )
    }
}
""")
    return "\n".join(o)


def gen_keywords(work):
    kws = [l.split() for l in open(os.path.join(work, "kwlist.txt")) if l.strip()]
    o = ["""//! SQL keywords.
//!
//! Port of the `keywordhash.h` file that `tool/mkkeywordhash.c` generates,
//! plus `sqlite3_keyword_count`, `sqlite3_keyword_name` and
//! `sqlite3_keyword_check`.  C uses a generated perfect hash to keep the
//! table small.  Here a `match` on the upper-cased word does the lookup.
//!
//! [`KEYWORDS`] lists the keywords in the order C returns them from
//! `sqlite3_keyword_name()`.  It was generated from SQLite 3.54.1 with the
//! default compile-time options by `tools/codegen/run.sh`.

use super::token::Tk;

/// Every keyword and the token it produces, in `sqlite3_keyword_name()`
/// order.""", f"pub static KEYWORDS: [(&str, Tk); {len(kws)}] = ["]
    for k, t in kws:
        o.append(f'    ("{k}", Tk::{camel(t[3:])}),')
    maxlen = max(len(k) for k, _ in kws)
    o.append(f"""];

/// The longest keyword.
const MAX_KEYWORD_LEN: usize = {maxlen};

/// `sqlite3KeywordCode`: the token for the identifier `z` if it is a
/// keyword, or [`Tk::Id`].
///
/// Letters compare without regard to case.  As in C, the comparison clears
/// bit 0x20 of each input byte, so only ASCII letters fold.
pub fn keyword_code(z: &[u8]) -> Tk {{
    let n = z.len();
    if !(2..=MAX_KEYWORD_LEN).contains(&n) {{
        return Tk::Id;
    }}
    let mut buf = [0u8; MAX_KEYWORD_LEN];
    for (d, &s) in buf.iter_mut().zip(z) {{
        *d = s & !0x20;
    }}
    match &buf[..n] {{""")
    for k, t in kws:
        o.append(f'        b"{k}" => Tk::{camel(t[3:])},')
    o.append("""        _ => Tk::Id,
    }
}

/// `sqlite3_keyword_count`
pub fn keyword_count() -> usize {
    KEYWORDS.len()
}

/// `sqlite3_keyword_name`: the `i`-th keyword, or `None` if out of range.
pub fn keyword_name(i: usize) -> Option<&'static str> {
    KEYWORDS.get(i).map(|(k, _)| *k)
}

/// `sqlite3_keyword_check`: is `z` a keyword?
pub fn keyword_check(z: &[u8]) -> bool {
    keyword_code(z) != Tk::Id
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_and_lookup_agree() {
        for (k, t) in KEYWORDS.iter() {
            assert_eq!(keyword_code(k.as_bytes()), *t, "{k}");
            assert_eq!(keyword_code(k.to_ascii_lowercase().as_bytes()), *t, "{k}");
        }
        assert_eq!(keyword_code(b"selec"), Tk::Id);
        assert_eq!(keyword_code(b"selectx"), Tk::Id);
        assert_eq!(keyword_code(b"x"), Tk::Id);
        assert!(keyword_check(b"Select"));
        assert!(!keyword_check(b"foo"));
        assert_eq!(keyword_count(), KEYWORDS.len());
        assert_eq!(keyword_name(0), Some(KEYWORDS[0].0));
        assert_eq!(keyword_name(KEYWORDS.len()), None);
    }
}
""")
    return "\n".join(o)


def main():
    work, out = sys.argv[1], sys.argv[2]
    open(os.path.join(out, "token.rs"), "w").write(gen_tokens(work))
    open(os.path.join(out, "keywords.rs"), "w").write(gen_keywords(work))


if __name__ == "__main__":
    main()
