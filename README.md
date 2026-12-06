# sqlite-src-rust

An idiomatic Rust port of SQLite 3.54.1, in progress.  The C source it is
ported from is in `../sqlite-src-3540100`.

**Status: phase 1 of 8 complete.**  Ported and checked against the C code
so far: number parsing and formatting, varints, UTF-8/16, SQLite's
`printf`, the symbol hash table, the bitvec, the rowset, status counters,
memory accounting and heap limits, mutexes, worker threads, the PRNG, the
SQL tokenizer and keyword table, `sqlite3_complete`, and the Unix
system-call layer (file locks, shared memory, fsync).  There is no
database engine yet.

The comparison with C turned up a bug in SQLite 3.54.1's `printf.c`; it is
fixed here, and `upstream/` has a report and patch for the SQLite
developers.  See
[PORTING.md](PORTING.md) for the full plan and per-file status.

## Layout

```
Cargo.toml                  workspace
crates/os-sys/              the only unsafe code: fcntl locks, mmap, fsync
crates/sqlite3/             the library (no unsafe)
  src/util/                 util.c: numbers, varints, strings, LogEst
  src/printf.rs             printf.c
  src/hash.rs, rowset.rs, status.rs
  src/malloc.rs, mutex.rs, threads.rs
  src/utf.rs                utf.c
  src/bitvec.rs             bitvec.c
  src/random.rs             random.c
  src/parse/                tokenize.c, complete.c, keywords, token codes
  tests/golden_*.rs         compare with output from the C functions
  tests/tcl_*.rs            ports of test/*.test
  tests/data/               golden data (generated)
tools/golden/               harness that produces tests/data from the C code
tools/codegen/              generates parse/token.rs and parse/keywords.rs
tools/tcl2rust/             converts TCL test files into Rust test tables
upstream/                   report and patch for the SQLite bug found
PORTING.md                  roadmap and status
```

## Building and testing

```
cargo test            # all tests (a few seconds)
cargo clippy --all-targets
cargo doc --open
```

The `sqlite3` crate has no dependencies and no `unsafe`.  All `unsafe`
code is in `crates/os-sys`, which depends only on `libc`; each unsafe block
there has a `// SAFETY:` comment, enforced by clippy.  Needs Rust 1.75 or
later.  The `os-sys` interop tests use `python3` (its built-in `sqlite3`
module is C SQLite) and are skipped if it is missing.

## Regenerating generated files

Both scripts need a C compiler and Python 3, and take the path to the
SQLite source tree:

```
tools/golden/run.sh  ../sqlite-src-3540100   # tests/data/*.txt
tools/codegen/run.sh ../sqlite-src-3540100   # src/parse/token.rs, keywords.rs
cd tools/tcl2rust && python3 printf_test.py \
    ../../../sqlite-src-3540100/test/printf.test \
    ../../crates/sqlite3/tests/generated/printf_cases.rs
```

## License

SQLite is in the public domain, and so is this port.  As the SQLite
sources say:

> May you do good and not evil.
> May you find forgiveness for yourself and forgive others.
> May you share freely, never taking more than you give.
