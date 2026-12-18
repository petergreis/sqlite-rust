# Getting started

This is SQLite 3.54.1 ported to safe Rust.  It reads and writes the same
database files as C SQLite.  It runs the same SQL with the same results
and error messages.  Its API follows the C API call for call.  If you know
`sqlite3_open`, `sqlite3_prepare_v2`, `sqlite3_step` and `sqlite3_column_*`,
you already know most of it.

This page covers installing it, the main calls, and where to look next.
A runnable version of every example is in
[`crates/sqlite3/examples/quickstart.rs`](crates/sqlite3/examples/quickstart.rs).

## Requirements

* Rust 1.85 or later (`rustup update stable`).
* Linux, macOS or Windows.  CI runs the gates and the whole test suite
  on Linux, the test suite and the TCL suite on macOS, a build with Rust 1.85
  (`.github/workflows/unix.yml`), and the library's test suite on
  Windows (`.github/workflows/windows.yml`).  The
  tests that compare with C SQLite in another process are Unix-only, as is
  the TCL-suite harness (`crates/tcltest`).
* From C or Swift: `crates/capi` builds the port as a library with
  SQLite's own `sqlite3.h` interface (see `crates/capi/README.md`), and
  `swift/` is a Swift package over it (`swift/README.md`).
* No C compiler and no C SQLite are needed.  The library is all Rust.  Its
  one dependency, `crates/os-sys`, holds the few system calls that need
  `unsafe` (file locks, `mmap` for the WAL index, `fsync`; on Windows the
  Win32 equivalents) and uses `libc` (on Windows `windows-sys`).

## Installing

The crate is not on crates.io yet.  Add it to your `Cargo.toml` as a git
dependency:

```toml
[dependencies]
sqlite3 = { git = "https://github.com/petergreis/sqlite-rust" }
```

Or use a path dependency on a local checkout:

```toml
[dependencies]
sqlite3 = { path = "../sqlite-src-rust/crates/sqlite3" }
```

To build the repository itself and run the example:

```sh
git clone https://github.com/petergreis/sqlite-rust sqlite-src-rust
cd sqlite-src-rust
cargo build --release
cargo run --release -p sqlite3 --example quickstart
```

## The model in one paragraph

A `Connection` is C's `sqlite3*` and a `Statement` is C's `sqlite3_stmt*`.
They are separate values, so a statement does not borrow the connection.
Instead, each statement call takes `&mut Connection` as an argument, as
in `st.step(&mut db)`.  This lets you keep several statements open at once
while Rust still checks every access.  Method names are the C names
without the `sqlite3_` prefix (`sqlite3_bind_text` → `bind_text`), and each
item's documentation names the C function it ports.  Text and blobs are
byte slices (`&[u8]` in, `Vec<u8>` out).  Errors are `ErrorCode` values,
which are the C result codes (`ErrorCode::BUSY`, `ErrorCode::CONSTRAINT`,
...), and the message is in `db.errmsg()`.

## Opening and closing

```rust
use sqlite3::connection::Connection;
use sqlite3::error::ErrorCode;
use sqlite3::os::OpenFlags;

let mut db = Connection::open("app.db", OpenFlags::READWRITE | OpenFlags::CREATE)
    .unwrap_or_else(|(rc, msg)| panic!("cannot open: {msg} ({rc:?})"));
// ... use db ...
assert_eq!(db.close(), ErrorCode::OK);
```

* `":memory:"` opens an in-memory database, and `""` opens a private
  temporary one.
* `OpenFlags::READONLY` opens read-only.  Add `OpenFlags::URI` to accept
  `file:` URIs (`file:data.db?mode=ro&cache=private`).
* `Connection::open_v2(name, flags, Some("unix-excl"))` picks a VFS.
* `Connection::open_default(name)` is `sqlite3_open`.
* `close` returns `ErrorCode::BUSY` if statements are still open.  Finalize
  them first, as in C.

## Running SQL

### Without results: `exec`

```rust
db.exec(b"CREATE TABLE fruit(id INTEGER PRIMARY KEY, name TEXT, price REAL)", None)
    .expect("create table");
```

`exec` runs every statement in the text.  It returns `Err((code, message))`
on the first error.  (The examples here use `expect` for brevity.)

### With a callback

The callback receives each row as text values (`None` for NULL) plus the
column names.  Return `false` from it to stop.

```rust
let mut cb = |values: &[Option<Vec<u8>>], names: &[Vec<u8>]| {
    println!("{:?} = {:?}", names, values);
    true
};
db.exec(b"SELECT count(*), max(price) FROM fruit", Some(&mut cb)).expect("query");
```

### Prepared statements and parameters

```rust
use sqlite3::vdbe::Step;

let (st, _tail) = db.prepare_v2(b"INSERT INTO fruit(name, price) VALUES(?1, ?2)")
    .expect("prepare");
let mut st = st.expect("the text held a statement");
for (name, price) in [("apple", 0.5), ("cherry", 3.0)] {
    st.bind_text(&mut db, 1, name.as_bytes());
    st.bind_double(&mut db, 2, price);
    assert_eq!(st.step(&mut db), Ok(Step::Done));
    st.reset(&mut db);
}
st.finalize(&mut db);
```

* Parameters are numbered from 1.  `?NNN`, `:name`, `@name` and `$name`
  all work, and `st.bind_parameter_index(b":name")` finds a named one.
* The `bind_*` functions are `bind_int`, `bind_int64`, `bind_double`,
  `bind_text`, `bind_blob`, `bind_null`, `bind_zeroblob` and `bind_value`.
* `prepare_v2` returns `None` for the statement when the text holds no SQL
  (only spaces or comments).  `_tail` is the rest of the text after the
  first statement.

### Reading rows

```rust
let (st, _) = db.prepare_v2(b"SELECT id, name, price FROM fruit ORDER BY price")
    .expect("prepare");
let mut st = st.unwrap();
while let Ok(Step::Row) = st.step(&mut db) {
    let id = st.column_int64(&mut db, 0);
    let name = st.column_text(&mut db, 1);      // Option<Vec<u8>>; None is NULL
    let price = st.column_double(&mut db, 2);
}
st.finalize(&mut db);
```

* `column_type` gives the type, as one of the `datatype::*` constants
  (`INTEGER`, `FLOAT`, `TEXT`, `BLOB`, `NULL`).
* `column_blob`, `column_bytes`, `column_value` (a `Mem`), `column_count`
  and `column_name` work as their C namesakes do.
* `step` returns `Err(code)` on failure.  `st.finalize(&mut db)` then
  returns the same code, and `db.errmsg()` has the message.

### Transactions

These are plain SQL: `db.exec(b"BEGIN", None)`, `COMMIT`, `ROLLBACK` and
`SAVEPOINT`.  Use `db.get_autocommit()` to check whether a transaction is
open.  Use `db.set_busy_timeout(ms)` or `db.busy_handler(...)` to wait for
locks that another connection or process holds.

## Extending SQL

### Functions

```rust
use std::sync::Arc;
use sqlite3::sql::callback::DETERMINISTIC;
use sqlite3::vdbe::func::{FuncContext, FuncImpl};
use sqlite3::vdbe::mem::Mem;

const UTF8: u32 = 1; // SQLITE_UTF8
db.create_function("half", 1, UTF8 | DETERMINISTIC,
    FuncImpl::Scalar(Arc::new(|ctx: &mut FuncContext<'_>, args: &mut [Mem]| {
        ctx.result_double(args[0].real_value() / 2.0);
    })),
    false)
    .expect("create_function");
```

* For an aggregate, implement `AggregateFunction` (`step`, `finalize`, and
  for a window function also `value` and `inverse`).  Pass it as
  `FuncImpl::Aggregate`.  Keep per-group state with
  `ctx.aggregate_context::<T>()`, where `T` is any `Clone + Debug + Default`
  type.
* The argument values are `Mem`s.  `value_type`, `int_value`,
  `real_value`, `value_text(Encoding::Utf8)` and `value_blob` read them.
* The result functions are `result_int`, `result_double`, `result_text`,
  `result_blob`, `result_null`, `result_error` and `result_value`.

### Collations

```rust
db.create_collation("rev", UTF8, Some(Box::new(|a: &[u8], b: &[u8]| {
    b.cmp(a) as i32
}))).expect("create_collation");
```

### Virtual tables

Implement the `vtab::Module`, `vtab::VTab` and `vtab::VTabCursor` traits.
Then register the module with `db.create_module("name", Some(Arc::new(m)))`.
The traits map one to one onto `sqlite3_module`.  Small complete
examples are `crates/sqlite3/src/sql/carray.rs` and the extensions in
`crates/tcltest/src/ext/`.

## Built-in extensions

JSON (`json_*`, `->`, `->>`, `jsonb_*`, `json_each`, `json_tree`) and
`carray()` are always available.  These need one call per connection,
the same as an `SQLITE_ENABLE_*` build does at open:

```rust
sqlite3::ext::fts3::init(&mut db).expect("fts3"); // FTS3 and FTS4 full-text search
sqlite3::ext::fts5::init(&mut db).expect("fts5"); // FTS5 full-text search
sqlite3::ext::rtree::init(&mut db);           // R-Tree
sqlite3::ext::rtree::geopoly::init(&mut db);  // Geopoly
sqlite3::sql::dbstat::register(&mut db);      // the dbstat table
sqlite3::sql::dbpage::register(&mut db);      // the sqlite_dbpage table
sqlite3::sql::bytecode_vtab::register(&mut db); // bytecode() and tables_used()
```

## More of the API

| Task | Call |
|---|---|
| Rows changed by the last statement | `db.changes()`, `db.total_changes()` |
| Rowid of the last insert | `db.last_insert_rowid()` |
| Cancel a query from another thread | `let h = db.interrupt.clone();` then `h.interrupt()` |
| Incremental blob I/O | `db.blob_open(Some("main"), table, column, rowid, writable)`, then `read`, `write`, `close` |
| Online backup | `sqlite3::backup::Backup::init(&mut dest, "main", &mut src, "main")`, then `step(&mut dest, &mut src, n)` and `finish` |
| Database to bytes and back | `db.serialize(Some("main"), 0)`, `db.deserialize(...)` |
| Hooks | `commit_hook`, `rollback_hook`, `update_hook`, `wal_hook`, `progress_handler`, `trace_v2`, `set_authorizer` |
| WAL checkpoints | `db.wal_checkpoint_v2(Some("main"), mode)` |
| Limits and options | `db.set_limit(...)`, `db.db_config(...)`, `PRAGMA ...` |
| Status | `db.db_status(op, reset)`, `st.status(op, reset)`, `sqlite3::status::status64` |

[docs/API.md](docs/API.md) maps each C function to its Rust counterpart.
For the details of any item, see the reference (next section).

## The reference documentation

Every public item has documentation that names the C function it ports.
Build it and open it in a browser:

```sh
cargo doc --no-deps -p sqlite3 --open
```

Start with `connection::Connection` (the `sqlite3*` calls) and
`vdbe::Statement` (the `sqlite3_stmt*` calls).  For what a call does in
detail, SQLite's own documentation at <https://sqlite.org/c3ref/intro.html>
applies, because behaviour matches C wherever it can be observed.

## Threads

`Connection` and `Statement` are `Send`, so you can move them to another
thread.  They are not shared between threads.  For parallel work, open one
connection per thread on the same file: locking between connections (and
with C SQLite processes) works as in C.  `InterruptHandle` is the one part
meant for another thread.

## What differs from C

* Some C features are not ported: loadable extensions
  (`sqlite3_load_extension`), the shared cache, application-supplied allocators and mutexes, and the lookaside
  allocator.  For the lookaside allocator and the schema and statement memory,
  `sqlite3_db_status` reports 0; its page-cache memory (`CACHE_USED`) is
  an estimate from the port's own sizes.
* Upstream bugs found during the port are fixed here.  `upstream/` has a
  report for the SQLite developers.
* [PORTING.md](PORTING.md) lists every difference ("Deliberate differences
  from C") and the state of each part of the port.

## Checking the port yourself

```sh
cargo test --release     # every test, including the replay of SQLite's TCL suite (about 10 minutes)
```

The TCL suite of SQLite runs through a C build and a Rust build of the same
test server, and every reply is compared.  See
[tools/tcltest/README.md](tools/tcltest/README.md).
