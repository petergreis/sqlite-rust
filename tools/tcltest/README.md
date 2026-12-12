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
  same moment.  Testfixture commands for fault injection,
  custom VFSes and the like are stubs, or missing; a test file stops at
  the first one it needs.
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
gcc -O1 -I<amalgamation> server.c <amalgamation>/sqlite3.c -lm -o /tmp/tclsrv_c
./record.sh /tmp/tclsrv_c <sqlite>/test /tmp/clogs ../../crates/tcltest/logs
```

`record.sh` runs every test file (except `bigsort.test`, which writes a
3 GB database) in `/tmp/sqlite-tcltest/<name>` with `TZ=UTC`, then cuts
each log to its first megabyte and gzips it into `crates/tcltest/logs`.
`<name>.out` in the log directory is the test's own output (with C, about
244,000 test cases run and 18,000 fail, nearly all because a testfixture
command is missing).

## Running the TCL tests on the port directly

`cargo build --release -p tcltest` builds `tclsrv`, the port's server:

```sh
./run.sh ../../target/release/tclsrv /tmp/rlogs <sqlite>/test/select1.test
```

`tclreplay LOG...` replays logs and prints how far each matches.
