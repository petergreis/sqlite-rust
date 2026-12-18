# sqlite-rust

An idiomatic Rust port of SQLite 3.54.1, in progress.  The C source it is
ported from is in `../sqlite-src-3540100`.

**Status: the library is complete on Linux, macOS and Windows (phases 1
to 8 of [PORTING.md](PORTING.md)); in Phase 9, SQLite's TCL test suite,
all but three of the 1,373 recorded test logs replay to their end** (the
three are listed, with the reasons, in PORTING.md).  macOS uses the Unix
VFS with Apple's specifics, as C does (`F_FULLFSYNC` for `PRAGMA
fullfsync`, `EDEVERR`), and CI runs the whole test suite, the TCL replay
and the Swift package there; the Windows VFS is tested on Windows by CI.  The SQL engine, the b-tree, the
pager and WAL, memory-mapped I/O, the Unix, Windows and key-value
(`kvvfs`) VFSes, JSON, FTS3/FTS4, FTS5, R-Tree, Geopoly, `dbstat`,
`sqlite_dbpage`, `bytecode()` and `carray()` are ported.  It can also be
used from C, as a drop-in `sqlite3.h` library ([crates/capi](crates/capi/README.md)),
and from Swift ([swift/](swift/README.md)).  The files the
port writes are byte-identical to C's, and it shares
live databases with C SQLite processes.  About 804,000 test cases of
SQLite's own TCL suite (with its FTS3, R-Tree and FTS5 tests) run through a C
build and this port of the same test server, and every reply is compared.  For 21,500 statements taken from SQLite's
tests, the port generates the same bytecode as C.

New users: start with **[GETTING_STARTED.md](GETTING_STARTED.md)**
(installing, and the main calls), then
[docs/API.md](docs/API.md) (each C function and its Rust counterpart) and
the reference (`cargo doc --no-deps -p sqlite3 --open`).  From C, see
[crates/capi/README.md](crates/capi/README.md); from Swift,
[swift/README.md](swift/README.md).

Comparing with C turned up bugs in SQLite 3.54.1; they are fixed here
(PORTING.md, "Upstream bugs found"), and `upstream/` has a report and
patch for the SQLite developers for the `printf.c` one.  See
[PORTING.md](PORTING.md) for the plan, the status of each C file, and the
deliberate differences from C.

## Layout

```
Cargo.toml                  workspace
crates/os-sys/              unsafe system calls: fcntl locks, mmap, fsync (Win32 on Windows)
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
crates/capi/                the C interface: include/sqlite3.h, libsqlite3_capi (.a/.so/.dylib)
  tests/c/capi_test.c       a C program checked against C SQLite's output
crates/tcltest/             the TCL suite's test server on the port, and its replay test
  known_differences.txt     the logs that do not replay to their end, and why
  machine_dependent.txt     logs that read the recording machine (used by CI)
swift/                      the Swift package (SQLitePort) over the C interface
tools/tcltest/              the TCL harness and the C test server (tools/tcltest/README.md)
tools/golden/               harnesses that produce tests/data from the C code
tools/codegen/              generates parse/token.rs, parse/keywords.rs, error.rs, vdbe/opcodes.rs
tools/tcl2rust/             converts TCL test files into Rust test tables
tools/capi/                 generates crates/capi/include/sqlite3.h; records the C test's output
tools/bench/                speed against C: SQLite's speedtest1 on both (run.sh)
upstream/                   report and patch for the printf.c bug, for the SQLite developers
GETTING_STARTED.md          installing and using the library
docs/API.md                 the C API and its Rust counterparts
PORTING.md                  roadmap and status
.github/workflows/          CI: unix.yml (Linux, macOS with Swift, Rust 1.85), windows.yml
```

## Building and testing

```
cargo test --release  # all tests (about 10 minutes, most of it the TCL suite)
cargo clippy --all-targets
cargo doc --open
cargo build --release -p sqlite3-capi            # the C library
cd swift && ./build-lib.sh && swift test -Xlinker -L"$PWD/lib"   # Swift (macOS)
```

The `sqlite3` crate has no `unsafe` and depends only on `os-sys`.
`unsafe` code is in two crates only: `crates/os-sys` (the system calls;
it depends only on `libc`, or `windows-sys` on Windows) and
`crates/capi` (the C interface's raw pointers).  Each unsafe block there
has a `// SAFETY:` comment, enforced by clippy.  Needs Rust 1.85 or later
(checked by CI) and uses the 2024 edition.  The interop tests use `python3` (its built-in `sqlite3`
module is C SQLite) and are skipped if it is missing; the C interface's
test needs a C compiler.

CI (`.github/workflows/`) runs format, clippy, docs and every test on
Linux, the tests, the TCL suite and the Swift package on macOS, a build
with Rust 1.85, and the library's tests on Windows.  The TCL logs were
recorded with C on Linux; on macOS nine of them stop early by design,
where C would too: SQLite makes unnamed temporary files with `O_TMPFILE`
only on Linux, elsewhere it names them randomly, and the random values
that follow differ (`crates/tcltest/machine_dependent_no_tmpfile.txt`).

Speed: on SQLite's own benchmark (`test/speedtest1.c`, run against both
by `tools/bench/run.sh`) the port computes identical results and takes
about twice as long as C (1.9; it was 2.5 before the first round of
optimization); PORTING.md ("Performance") has the details and where the
time goes.

## Regenerating generated files

These need a C compiler and Python 3, and take the path to the SQLite
source tree (or, for `tools/capi`, a directory with the amalgamation):

```
tools/golden/run.sh  ../sqlite-src-3540100   # tests/data/*.txt
tools/golden/run_amalgamation.sh ../sqlite-src-3540100   # pcache, pager, btree*, vdbe_*.txt
tools/codegen/run.sh ../sqlite-src-3540100   # src/parse/token.rs, keywords.rs, src/error.rs, src/vdbe/opcodes.rs
tools/capi/make_header.py <dir with sqlite3.h> crates/capi   # crates/capi/include/sqlite3.h
tools/capi/record.sh <amalgamation dir>      # crates/capi/tests/data/capi.expected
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
