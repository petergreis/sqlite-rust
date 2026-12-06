#!/usr/bin/env python3
"""Generate crates/sqlite3/src/error.rs from the result codes in
src/sqlite.h.in and the messages of sqlite3ErrStr() in src/main.c.

usage: gen_errors.py PATH/TO/sqlite-src OUT.rs
"""
import re
import sys

PRIMARY = ["OK", "ERROR", "INTERNAL", "PERM", "ABORT", "BUSY", "LOCKED", "NOMEM", "READONLY",
           "INTERRUPT", "IOERR", "CORRUPT", "NOTFOUND", "FULL", "CANTOPEN", "PROTOCOL", "EMPTY",
           "SCHEMA", "TOOBIG", "CONSTRAINT", "MISMATCH", "MISUSE", "NOLFS", "AUTH", "FORMAT",
           "RANGE", "NOTADB", "NOTICE", "WARNING", "ROW", "DONE"]


def main():
    src, out = sys.argv[1], sys.argv[2]
    h = open(f"{src}/src/sqlite.h.in").read()
    base = {}
    for p in PRIMARY:
        base[p] = int(re.search(r"^#define SQLITE_%s\s+(\d+)" % p, h, re.M).group(1))
    codes = [(p, base[p]) for p in PRIMARY]
    for m in re.finditer(r"^#define SQLITE_([A-Z]+)_([A-Z0-9_]+)\s+\(SQLITE_([A-Z]+) *\| *\(\s*(\d+)<<8\)\)", h, re.M):
        prim, rest, prim2, n = m.groups()
        if prim in base and prim == prim2:
            codes.append((f"{prim}_{rest}", base[prim] | (int(n) << 8)))
    main_c = open(f"{src}/src/main.c").read()
    body = main_c[main_c.index("const char *sqlite3ErrStr(int rc){"):]
    body = body[: body.index("\n}\n")]
    msgs = {}
    for m in re.finditer(r"/\* SQLITE_([A-Z]+) +\*/ (\"[^\"]*\"|0),", body):
        if m.group(2) != "0":
            msgs[m.group(1)] = m.group(2)
    special = {
        "ABORT_ROLLBACK": re.search(r"case SQLITE_ABORT_ROLLBACK: \{\s*zErr = (\"[^\"]*\")", body).group(1),
        "ROW": re.search(r"case SQLITE_ROW: \{\s*zErr = (\"[^\"]*\")", body).group(1),
        "DONE": re.search(r"case SQLITE_DONE: \{\s*zErr = (\"[^\"]*\")", body).group(1),
    }
    o = ["""//! Result codes (`SQLITE_OK`, `SQLITE_BUSY`, `SQLITE_IOERR_SHORT_READ`, ...).
//!
//! Generated from `sqlite.h.in` and `sqlite3ErrStr()` in `main.c` of
//! SQLite 3.54.1 by `tools/codegen/gen_errors.py`.  Do not edit.
//!
//! The values are part of the public API (applications compare them, and
//! extended codes are reported to them), so they match C exactly.  An
//! extended code is a primary code in the low byte plus a refinement in the
//! next byte.

use std::fmt;

/// A result code: one of the `SQLITE_*` constants, primary or extended.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct ErrorCode(pub i32);

impl ErrorCode {"""]
    for n, v in codes:
        o.append(f"    /// `SQLITE_{n}`\n    pub const {n}: ErrorCode = ErrorCode({v});")
    o.append("""
    /// The primary code (low 8 bits), e.g. `IOERR` for `IOERR_SHORT_READ`.
    pub fn primary(self) -> ErrorCode {
        ErrorCode(self.0 & 0xff)
    }

    /// True for `SQLITE_OK` (and its extended forms).
    pub fn is_ok(self) -> bool {
        self.primary() == ErrorCode::OK
    }

    /// The constant's name without the `SQLITE_` prefix, or `None` for a
    /// value that is not a defined code.
    pub fn name(self) -> Option<&'static str> {
        Some(match self.0 {""")
    seen = set()
    for n, v in codes:
        if v in seen:
            continue
        seen.add(v)
        o.append(f'            {v} => "{n}",')
    o.append("""            _ => return None,
        })
    }

    /// `sqlite3_errstr` / `sqlite3ErrStr`: the English description.
    pub fn errstr(self) -> &'static str {
        match self.0 {""")
    for k in ("ABORT_ROLLBACK", "ROW", "DONE"):
        o.append(f"            {dict(codes)[k]} => {special[k]},")
    o.append("            rc => match rc & 0xff {")
    for p in PRIMARY:
        if p in msgs:
            o.append(f"                {base[p]} => {msgs[p]},")
    o.append("""                _ => "unknown error",
            },
        }
    }
}

impl fmt::Debug for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.name() {
            Some(n) => write!(f, "SQLITE_{n}"),
            None => write!(f, "ErrorCode({})", self.0),
        }
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.errstr())
    }
}

impl std::error::Error for ErrorCode {}

/// A result whose error is a SQLite result code.
pub type Result<T> = std::result::Result<T, ErrorCode>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_and_messages() {
        assert_eq!(ErrorCode::IOERR_SHORT_READ.0, 522);
        assert_eq!(ErrorCode::IOERR_SHORT_READ.primary(), ErrorCode::IOERR);
        assert_eq!(ErrorCode::BUSY.errstr(), "database is locked");
        assert_eq!(ErrorCode::IOERR_SHORT_READ.errstr(), "disk I/O error");
        assert_eq!(ErrorCode::ABORT_ROLLBACK.errstr(), "abort due to ROLLBACK");
        assert_eq!(ErrorCode::INTERNAL.errstr(), "unknown error");
        assert_eq!(format!("{:?}", ErrorCode::CANTOPEN_ISDIR), "SQLITE_CANTOPEN_ISDIR");
        assert_eq!(ErrorCode(9999).name(), None);
    }
}
""")
    open(out, "w").write("\n".join(o))
    print(f"{len(codes)} codes")


if __name__ == "__main__":
    main()
