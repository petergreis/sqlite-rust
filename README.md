# sqlite-src-rust

An idiomatic Rust port of SQLite 3.54.1, in progress.  The C source it is
ported from is in `../sqlite-src-3540100`.

**Status: phases 1 to 4 of 8 complete; Phase 5 (VDBE) under way.**  Ported and checked against the C code
so far: number parsing and formatting, varints, UTF-8/16, SQLite's
`printf`, the symbol hash table, the bitvec, the rowset, status counters,
memory accounting and heap limits, mutexes, worker threads, the PRNG, the
SQL tokenizer and keyword table, `sqlite3_complete`, and the OS layer: the
VFS interface and the Unix VFS (file locking compatible with C SQLite
processes, the WAL-index shared memory, journals in memory or on disk),
the page cache, the pager (rollback journals, crash recovery,
savepoints) and the write-ahead log.  The Rust pager produces
byte-identical database, journal and WAL files to C's and shares live
databases with C SQLite processes.  The b-tree reads and writes database files exactly as C does: after
every operation of 300 random scripts the pages, and after every commit
the files, are byte-identical to C's, and C SQLite's `PRAGMA
integrity_check` passes on SQL databases the Rust b-tree builds.  Its
own integrity check gives C's messages word for word, on 2,800 damaged
files.  There is no SQL engine yet.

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
  src/os/                   os.c (VFS traits), os_unix.c, memjournal.c
  src/log.rs                sqlite3_log
  src/pcache.rs             pcache.c + pcache1.c
  src/pager.rs              pager.c
  src/wal.rs                wal.c
  tests/golden_*.rs         compare with output from the C functions
  tests/tcl_*.rs            ports of test/*.test
  tests/os_unix.rs          Unix VFS, incl. locking against C SQLite
  tests/pager_interop.rs    pager/WAL sharing real databases with C SQLite
  tests/data/               golden data (generated)
tools/golden/               harnesses that produce tests/data from the C code
tools/codegen/              generates parse/token.rs, parse/keywords.rs, error.rs, vdbe/opcodes.rs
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

The `sqlite3` crate has no `unsafe` and depends only on `os-sys`.  All
`unsafe` code is in `crates/os-sys`, which depends only on `libc`; each
unsafe block there has a `// SAFETY:` comment, enforced by clippy.  Needs
Rust 1.75 or later.  The interop tests use `python3` (its built-in
`sqlite3` module is C SQLite) and are skipped if it is missing.

## Regenerating generated files

Both scripts need a C compiler and Python 3, and take the path to the
SQLite source tree:

```
tools/golden/run.sh  ../sqlite-src-3540100   # tests/data/*.txt
tools/golden/run_amalgamation.sh ../sqlite-src-3540100   # pcache, pager, btree*, vdbe_*.txt
tools/codegen/run.sh ../sqlite-src-3540100   # src/parse/token.rs, keywords.rs, src/error.rs, src/vdbe/opcodes.rs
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
