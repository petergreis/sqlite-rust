# sqlite-rust

An idiomatic Rust port of SQLite 3.54.1, in progress.  The C source it is
ported from is in `../sqlite-src-3540100`.

**Status: the library is complete for Unix (phases 1 to 8 of
[PORTING.md](PORTING.md)); Phase 9, running SQLite's TCL test suite
against it, is under way.**  The SQL engine, the b-tree, the pager and WAL,
the Unix VFS, the Windows VFS (tested on Windows by CI, `.github/workflows/windows.yml`), JSON, FTS3/FTS4, FTS5, R-Tree, Geopoly, `dbstat`,
`sqlite_dbpage`, `bytecode()` and `carray()` are ported.  The files the
port writes are byte-identical to C's, and it shares
live databases with C SQLite processes.  About 804,000 test cases of
SQLite's own TCL suite (with its FTS3, R-Tree and FTS5 tests) run through a C
build and this port of the same test server, and every reply is compared.  For 21,500 statements taken from SQLite's
tests, the port generates the same bytecode as C.

New users: start with **[GETTING_STARTED.md](GETTING_STARTED.md)**
(installing, and the main calls), then
[docs/API.md](docs/API.md) (each C function and its Rust counterpart) and
the reference (`cargo doc --no-deps -p sqlite3 --open`).

Comparing with C turned up bugs in SQLite 3.54.1; they are fixed here, and
`upstream/` has a report and patch for the SQLite developers.  See
[PORTING.md](PORTING.md) for the plan, the status of each C file, and the
deliberate differences from C.

## Layout

```
Cargo.toml                  workspace
crates/os-sys/              the only unsafe code: fcntl locks, mmap, fsync
crates/sqlite3/             the library (no unsafe)
  examples/quickstart.rs    a tour of the API (GETTING_STARTED.md)
  src/util/                 util.c: numbers, varints, strings, LogEst
  src/printf.rs             printf.c
  src/hash.rs, rowset.rs, status.rs
  src/malloc.rs, mutex.rs, threads.rs
  src/utf.rs                utf.c
  src/bitvec.rs             bitvec.c
  src/random.rs             random.c
  src/parse/                tokenize.c, complete.c, keywords, token codes
  src/os/                   os.c (VFS traits), os_unix.c, os_win.c, os_kv.c,
                            memjournal.c, memdb.c
  src/log.rs                sqlite3_log
  src/pcache.rs             pcache.c + pcache1.c
  src/pager.rs              pager.c
  src/wal.rs                wal.c
  src/btree/                btree.c, backup.c's page copying
  src/vdbe/                 vdbe*.c, vdbesort.c, vdbeblob.c, the VDBE and sqlite3_stmt
  src/sql/                  the SQL front end and built-in functions: parse.y, build.c,
                            select.c, where*.c, expr.c, func.c, date.c, json.c, window.c, ...
  src/ext/                  FTS3/FTS4, FTS5, R-Tree and Geopoly
  src/connection.rs, open.rs, dbconfig.rs, hooks.rs   main.c and friends
  src/vtab.rs               the virtual-table traits
  tests/golden_*.rs         compare with output from the C functions
  tests/tcl_*.rs            ports of test/*.test
  tests/os_unix.rs          Unix VFS, incl. locking against C SQLite
  src/os/win.rs, win/tests.rs   Windows VFS, tested against a simulated Win32 API
  tests/os_win.rs           Windows VFS on real Windows (runs on Windows only)
  tests/pager_interop.rs    pager/WAL sharing real databases with C SQLite
  tests/data/               golden data (generated)
crates/tcltest/             the TCL suite's test server on the port, and its replay test
tools/tcltest/              the TCL harness and the C test server (tools/tcltest/README.md)
tools/golden/               harnesses that produce tests/data from the C code
tools/codegen/              generates parse/token.rs, parse/keywords.rs, error.rs, vdbe/opcodes.rs
tools/tcl2rust/             converts TCL test files into Rust test tables
upstream/                   report and patch for the SQLite bug found
GETTING_STARTED.md          installing and using the library
docs/API.md                 the C API and its Rust counterparts
PORTING.md                  roadmap and status
```

## Building and testing

```
cargo test --release  # all tests (about 10 minutes, most of it the TCL suite)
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
