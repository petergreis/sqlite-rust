# sqlite3-capi: the C interface of the port

This crate builds the port as a C library with SQLite's own interface:
`include/sqlite3.h` declares the functions with C SQLite's names and
signatures, so C code (and anything that can call C: Swift, Python's
`ctypes`, Go's cgo, ...) can use the port in place of `libsqlite3`.

```
cargo build --release -p sqlite3-capi
```

gives, in `target/release/`:

| File | What |
|---|---|
| `libsqlite3_capi.a` (Windows: `sqlite3_capi.lib`) | the static library |
| `libsqlite3_capi.so` / `.dylib` (Windows: `sqlite3_capi.dll`) | the shared library |

and the header is `crates/capi/include/sqlite3.h`.  Compile and link:

```
cc -I crates/capi/include app.c target/release/libsqlite3_capi.a -lpthread -ldl -lm      # Linux, static
cc -I crates/capi/include app.c target/release/libsqlite3_capi.a                         # macOS, static
cc -I crates/capi/include app.c -L target/release -lsqlite3_capi -Wl,-rpath,target/release  # shared
```

To replace a system `libsqlite3` without relinking, copy or link the
shared library under the name the program expects (`libsqlite3.so.0`,
`libsqlite3.dylib`).  Only the functions below exist, so a program that
needs another one fails to link instead of misbehaving.

## What it covers

115 functions, the core of the API:

* the library: `sqlite3_libversion`, `_libversion_number`, `_sourceid`,
  `_threadsafe`, `_initialize`, `_shutdown`, `_errstr`, `_complete`,
  `_sleep`, `_malloc`, `_malloc64`, `_realloc`, `_realloc64`, `_free`;
* connections: `sqlite3_open`, `_open_v2`, `_close`, `_close_v2`,
  `_errcode`, `_extended_errcode`, `_errmsg`, `_error_offset`,
  `_extended_result_codes`, `_exec`, `_get_table`, `_free_table`,
  `_changes`, `_changes64`, `_total_changes`, `_total_changes64`,
  `_last_insert_rowid`, `_get_autocommit`, `_db_filename`, `_db_readonly`,
  `_busy_timeout`, `_busy_handler`, `_interrupt`, `_is_interrupted`,
  `_commit_hook`, `_rollback_hook`, `_update_hook`, `_next_stmt`;
* statements: `sqlite3_prepare`, `_prepare_v2`, `_prepare_v3`, `_step`,
  `_reset`, `_finalize`, `_clear_bindings`, `_db_handle`, `_sql`,
  `_expanded_sql`, `_stmt_readonly`, `_stmt_busy`, `_stmt_isexplain`; the
  `sqlite3_bind_*` functions (`blob`, `blob64`, `double`, `int`, `int64`,
  `null`, `text`, `text64`, `zeroblob`, `zeroblob64`, `parameter_count`,
  `parameter_name`, `parameter_index`); the `sqlite3_column_*` functions
  (`count`, `type`, `int`, `int64`, `double`, `text`, `blob`, `bytes`,
  `name`, `decltype`, `database_name`, `table_name`, `origin_name`) and
  `sqlite3_data_count`;
* functions and collations: `sqlite3_create_function`, `_function_v2`,
  `_window_function`, `_collation`, `_collation_v2`, `sqlite3_user_data`,
  `_context_db_handle`, `_aggregate_context`, the `sqlite3_value_*`
  functions (`type`, `int`, `int64`, `double`, `text`, `blob`, `bytes`) and
  the `sqlite3_result_*` functions (`null`, `int`, `int64`, `double`,
  `text`, `blob`, `zeroblob`, `zeroblob64`, `value`, `error`, `error_code`,
  `error_toobig`, `error_nomem`);
* online backup: `sqlite3_backup_init`, `_step`, `_finish`, `_remaining`,
  `_pagecount`.

Not there (yet): the UTF-16 functions, `sqlite3_mprintf` and the other
variadic functions (stable Rust cannot define C variadic functions),
`sqlite3_config` and `sqlite3_db_config`, blobs (`sqlite3_blob_*`),
virtual tables and custom VFSes from C, `sqlite3_trace_v2`, the
authorizer, and `sqlite3_serialize`.  The Rust library has all of them;
each is a small wrapper away, added as needed.

## Behaviour

* Results, error codes and messages are the library's, which match C's;
  `tests/c/capi_test.c` exercises every group above and must print exactly
  what it prints when linked with C SQLite (`tests/data/capi.expected`,
  recorded by `tools/capi/record.sh`; the test is
  `cargo test -p sqlite3-capi`, Unix only, and needs a C compiler).
* Threads: as C SQLite built with `SQLITE_THREADSAFE=2`
  (`sqlite3_threadsafe()` returns 2): a connection and its statements are
  used by one thread at a time; `sqlite3_interrupt` may be called from any
  thread.  Application-defined functions, collations and hooks must not
  call back into their own connection, except through the context, values
  and `sqlite3_result_*` functions they are given.
* Pointers returned by `sqlite3_column_text`/`_blob` are valid until the
  next step, reset or finalize of the statement, or the next text or blob
  call on that column; `sqlite3_errmsg` until the next call on the
  connection; column names until the statement is finalized; values'
  text and blobs until the function returns.
* Bound text and blobs, and function results, are always copied, so
  `SQLITE_STATIC` and `SQLITE_TRANSIENT` behave alike; a destructor
  passed instead is called once the data is copied.
* When `sqlite3_prepare*` fails, `*pzTail` points to the end of the text
  (C points where parsing stopped).
* `sqlite3_open_v2` always returns a handle (also on error, so
  `sqlite3_errmsg` can say why); close it.
* `sqlite3_close` returns `SQLITE_BUSY` while statements or backups are
  left; `sqlite3_close_v2` closes when the last of them goes.

## Safety

This is the second crate of the workspace allowed `unsafe` code (after
`crates/os-sys`): a C interface is raw pointers and `extern "C"`
functions.  Every unsafe block says why it is sound (clippy enforces the
comments), panics never unwind into C (each entry point catches them),
and the `sqlite3` crate itself stays free of `unsafe`.

The header is generated from upstream's `sqlite3.h` (public domain) by
`tools/capi/make_header.py`, which declares exactly the functions this
crate exports; run it after adding one.
