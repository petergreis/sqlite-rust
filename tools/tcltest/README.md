# The TCL test suite, recorded with C and replayed on the port

SQLite's tests (`test/*.test`) are TCL scripts run by `testfixture`, a
`tclsh` with the library and many test commands built in.  The port
cannot be linked into TCL without `unsafe` code, so the suite runs on
plain `tclsh` instead, and the library is reached through a pipe:

* `harness.tcl` runs an original test file.  It defines the `sqlite3`
  command and its database commands (`eval`, `onecolumn`, `function`,
  `collate`, `transaction`, ...) the way `tclsqlite.c` does, but each call
  of the SQLite API (open, prepare, bind, step, finalize, ...) goes to a
  server process as a request.  SQL functions and collations written in
  TCL are called back over the same pipe.  File operations of the tests
  (deleting and copying databases and directories, writing corrupt bytes
  into them, truncating them, making symbolic links with `file link` or
  `exec ln -s`) go through the server too, so the replay does them at the
  same moment; so does a file a test writes itself, when it is flushed
  or closed.  Testfixture's test modules that reach into the library are
  in both servers, with the TCL they need called back over the pipe:
  `testvfs` (`tvfs.c`, `src/tvfs.rs`), the virtual tables of
  `register_tcl_module` (`tclvt.c`, `src/tclvt.rs`) and
  `register_echo_module` (`echo.c`, `src/echo.rs`), the test functions
  every connection gets (`testfunc.c`, `src/testfunc.rs`) and those of
  `sqlite3_create_function` (`test1func.c`, `src/test1func.rs`), the
  connection's hooks (`hooks.c`, `src/hooks.rs`), the MD5 checksums
  (`md5.c`, `src/md5.rs`), backups (`backup.c`), incremental blobs
  (`blob.c`; a `db incrblob` channel is a TCL reflected channel that
  reads and writes through the server), the "devsym" and "writecrash"
  VFSes (`devsym.c`, `src/devsym.rs`), the superlock, multiplexor,
  checksum and quota VFSes (`superlock.c`, `multiplex.c`, `cksumvfs.c` of
  `ext/misc`, `quota.c`, and `src/superlock.rs`, `src/multiplex.rs`,
  `src/cksumvfs.rs`, `src/quota.rs`), the crash VFS (`crash.c`,
  `src/crash.rs`) and the extensions of `ext/misc` that
  `load_static_extension` loads (compiled in from the SQLite sources on
  the C side; ported in `src/ext`).  A child testfixture that a test
  launches (`launch_testfixture`, for `do_multiclient_test`) is another
  interpreter of the harness on the same server.  So is the child that
  `crashsql` runs (`exec testfixture crash.tcl`): its exit, by a
  simulated crash or at the end of its script, is simulated too, so that
  nothing it does from then on reaches the disk (see `crash.c`).  Other
  testfixture commands for fault injection and the like are stubs, or
  missing; a test file stops at the first one it needs.
* `server.c` is the server, built on the C library.  It logs every
  request and reply.
* `crates/tcltest` has the same server on the port.  Its test,
  `tests/replay.rs`, feeds the port each recorded request and checks that
  every reply is the one C gave.  The C library is the reference: the
  TCL tests' own expected results do not matter here.  The first
  difference in a log is reported with the name of the TCL test it is in.

Both servers fix the time (`now` is 2026-12-12 12:00:00 UTC) and seed the
random number generator, so a recording is the same every time.

## Recording

```sh
./build.sh <amalgamation> <sqlite>/ext /tmp/tclsrv_c
EXTDIR=<sqlite>/ext ./record.sh /tmp/tclsrv_c <sqlite>/test /tmp/clogs ../../crates/tcltest/logs
```

`build.sh` compiles the server with the amalgamation (which must have
this version's `sqlite3ext.h`: the extensions include it) and the
extensions of `ext/misc` that `load_static_extension` offers.  A
recording takes about a quarter of an hour, and the raw logs in the log
directory grow to about 9 GB (they can be deleted once cut).  The harness
files are read by every test, so they should not be edited while one runs
(record from a copy of this directory).

`record.sh` runs every test file (except `bigsort.test`, which writes a
3 GB database) in `/tmp/sqlite-tcltest/<name>` with `TZ=UTC`, then cuts
each log to its first megabyte and gzips it into `crates/tcltest/logs`.
`<name>.out` in the log directory is the test's own output (with C, about
804,000 test cases run, counted as each file counts them; 1,321 of the
1,373 files run to their end, the others stop at a testfixture command the
harness does not have).  `fts5.tcl` and `fts5.c` (with its twin
`crates/tcltest/src/fts5.rs`) give the FTS5 tests their commands
(`sqlite3_fts5_create_function`, `sqlite3_fts5_create_tokenizer`, ...).
`build.sh` compiles the library through `ioerr_patch.py`, which turns on
the simulated I/O errors of `SQLITE_TEST` builds (and nothing else of
them), and with `-DSQLITE_DEFAULT_PAGE_SIZE=1024`, as testfixture is
built; the port's server does the same (`os::simulate`, with the
`simulate-io-errors` feature, and `pager::set_default_page_size`).
`testapi.tcl` has the testfixture commands of the C API (`test1.c`); the
shared cache, which the port leaves out, is never turned on.

## Running the TCL tests on the port directly

`cargo build --release -p tcltest` builds `tclsrv`, the port's server:

```sh
./run.sh ../../target/release/tclsrv /tmp/rlogs <sqlite>/test/select1.test
```

`tclreplay LOG...` replays logs and prints how far each matches.

## Looking at a difference

`TCLTEST_SNAPSHOT=<test name>` makes both servers copy the files of the
test directory when that test starts: `server.c` to
`/tmp/tcltest-snapshot-c`, `tclreplay` to `/tmp/tcltest-snapshot`.  From
there the statements of the test can be run on a copy of the database
with each library to find where they part.

`TVFS_TRACE` traces the calls a `testvfs` can fail, with the test names:
`server.c` appends them to the file it names, `tclreplay` prints them to
stderr.  Comparing the two shows the first call where C and the port
part, which is how a fault-injection test that gives a different error
is found.
