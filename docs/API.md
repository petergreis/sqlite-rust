# The C API in Rust

This page lists each function of SQLite's C interface next to the Rust
item that ports it.  It is an index for readers who already know the C API.
For signatures and details, use the reference built by
`cargo doc --no-deps -p sqlite3 --open`: every item there names the C
function it ports.  For what each call does, SQLite's documentation
(<https://sqlite.org/c3ref/funclist.html>) applies.  See
[GETTING_STARTED.md](../GETTING_STARTED.md) for a tour.

To call the port from C with these same C names, use the C library in
`crates/capi` (`include/sqlite3.h`, `libsqlite3_capi`): it covers the core
of this list, as `crates/capi/README.md` describes.

## Types

| C | Rust |
|---|---|
| `sqlite3*` | `connection::Connection` |
| `sqlite3_stmt*` | `vdbe::Statement` |
| `sqlite3_value*` | `vdbe::Mem` |
| `sqlite3_context*` | `vdbe::func::FuncContext` |
| `sqlite3_blob*` | `vdbe::Blob` |
| `sqlite3_backup*` | `backup::Backup` |
| `sqlite3_vfs`, `sqlite3_file` | the `os::Vfs` and `os::VfsFile` traits |
| `sqlite3_module`, `sqlite3_vtab`, `sqlite3_vtab_cursor` | the `vtab::Module`, `vtab::VTab` and `vtab::VTabCursor` traits |
| `sqlite3_index_info` | `vtab::IndexInfo` |
| `sqlite3_str*` | `printf::StrAccum` |
| result codes (`SQLITE_OK`, `SQLITE_BUSY`, ...) | `error::ErrorCode` (`ErrorCode::OK`, `ErrorCode::BUSY`, ...) |
| `SQLITE_OPEN_*` flags | `os::OpenFlags` |
| `SQLITE_INTEGER` ... `SQLITE_NULL` | `vdbe::mem::datatype::*` |

Conventions:

* A statement call takes the connection as an argument
  (`st.step(&mut db)`), because statements do not borrow it.
* Text and blobs go in as `&[u8]` and come out as `Vec<u8>` or `&[u8]`.
  Where C returns NULL, Rust returns `None`.
* A function that returns a result code in C returns `ErrorCode` or
  `Result<_, ErrorCode>` in Rust.  `exec` and `open` also return the error
  message.
* C's destructor arguments (`SQLITE_STATIC`, `SQLITE_TRANSIENT`, `xDel`)
  are not needed: Rust copies or owns the data.

## Connections

| C | Rust |
|---|---|
| `sqlite3_open` | `Connection::open_default` |
| `sqlite3_open_v2` | `Connection::open`, `Connection::open_v2` (with a VFS name) |
| `sqlite3_close`, `sqlite3_close_v2` | `Connection::close` |
| `sqlite3_exec` | `Connection::exec` |
| `sqlite3_errcode`, `sqlite3_extended_errcode` | `Connection::errcode`, `Connection::extended_errcode` |
| `sqlite3_errmsg`, `sqlite3_errmsg16` | `Connection::errmsg`, `Connection::errmsg16` |
| `sqlite3_errstr` | `ErrorCode::errstr` |
| `sqlite3_error_offset` | `Connection::error_offset` |
| `sqlite3_extended_result_codes` | `Connection::extended_result_codes` |
| `sqlite3_changes64`, `sqlite3_total_changes64` | `Connection::changes`, `Connection::total_changes` |
| `sqlite3_last_insert_rowid`, `sqlite3_set_last_insert_rowid` | `Connection::last_insert_rowid`, `Connection::set_last_insert_rowid` |
| `sqlite3_get_autocommit` | `Connection::get_autocommit` |
| `sqlite3_txn_state` | `Connection::txn_state` |
| `sqlite3_interrupt`, `sqlite3_is_interrupted` | `db.interrupt` (a cloneable `InterruptHandle`): `.interrupt()`, `.is_interrupted()` |
| `sqlite3_busy_handler`, `sqlite3_busy_timeout` | `Connection::busy_handler`, `Connection::set_busy_timeout` |
| `sqlite3_limit` | `Connection::limit_api`, or `Connection::limit` and `Connection::set_limit` |
| `sqlite3_db_config` | `Connection::db_config` |
| `sqlite3_db_filename`, `sqlite3_db_name`, `sqlite3_db_readonly` | `Connection::db_filename`, `Connection::db_name`, `Connection::db_readonly` |
| `sqlite3_db_cacheflush`, `sqlite3_db_release_memory` | `Connection::db_cacheflush`, `Connection::db_release_memory` |
| `sqlite3_db_status` | `Connection::db_status` |
| `sqlite3_file_control` | `Connection::file_control` |
| `sqlite3_table_column_metadata` | `Connection::table_column_metadata` |
| `sqlite3_serialize`, `sqlite3_deserialize` | `Connection::serialize`, `Connection::deserialize` |
| `sqlite3_wal_checkpoint`, `sqlite3_wal_checkpoint_v2` | `Connection::wal_checkpoint`, `Connection::wal_checkpoint_v2` |
| `sqlite3_wal_autocheckpoint` | `Connection::wal_autocheckpoint` |

## Statements

| C | Rust |
|---|---|
| `sqlite3_prepare_v2`, `sqlite3_prepare_v3` | `Connection::prepare_v2`, `Connection::prepare_v3` |
| `sqlite3_prepare` | `Connection::prepare_legacy` |
| `sqlite3_step` | `Statement::step`: `Ok(Step::Row)`, `Ok(Step::Done)` or `Err(code)` |
| `sqlite3_reset`, `sqlite3_finalize` | `Statement::reset`, `Statement::finalize` |
| `sqlite3_bind_int`, `_int64`, `_double`, `_text`, `_text16`, `_text64`, `_blob`, `_null`, `_zeroblob`, `_zeroblob64`, `_value`, `_pointer` | `Statement::bind_int`, `bind_int64`, `bind_double`, `bind_text`, ... (same names) |
| `sqlite3_bind_parameter_count`, `_index`, `_name` | `Statement::bind_parameter_count`, `bind_parameter_index`, `bind_parameter_name` |
| `sqlite3_clear_bindings`, `sqlite3_transfer_bindings` | `Statement::clear_bindings`, `Statement::transfer_bindings` |
| `sqlite3_column_count`, `sqlite3_data_count` | `Statement::column_count`, `Statement::data_count` |
| `sqlite3_column_int`, `_int64`, `_double`, `_text`, `_text16`, `_blob`, `_bytes`, `_bytes16`, `_type`, `_value` | `Statement::column_int`, `column_int64`, ... (same names) |
| `sqlite3_column_name`, `_decltype`, `_database_name`, `_table_name`, `_origin_name` (and the `16` forms) | `Statement::column_name`, ... (same names) |
| `sqlite3_sql`, `sqlite3_expanded_sql` | `Statement::sql`, `Statement::expanded_sql` |
| `sqlite3_stmt_readonly`, `_isexplain`, `_busy`, `_explain`, `_status` | `Statement::readonly`, `isexplain`, `busy`, `explain`, `status` |
| `sqlite3_expired` | `Statement::expired` |

## Values (`sqlite3_value`)

| C | Rust (`Mem`) |
|---|---|
| `sqlite3_value_type`, `sqlite3_value_numeric_type` | `value_type`, `value_numeric_type` |
| `sqlite3_value_int`, `sqlite3_value_int64` | `int_value` |
| `sqlite3_value_double` | `real_value` |
| `sqlite3_value_text`, `sqlite3_value_text16*` | `value_text(Encoding::...)` |
| `sqlite3_value_bytes`, `sqlite3_value_bytes16` | `value_bytes(Encoding::...)` |
| `sqlite3_value_blob` | `value_blob` |
| `sqlite3_value_subtype`, `_pointer`, `_nochange`, `_frombind`, `_encoding`, `_dup` | `value_subtype`, `value_pointer`, `value_nochange`, `value_frombind`, `value_encoding`, `value_dup` |

## Application-defined functions, collations and virtual tables

| C | Rust |
|---|---|
| `sqlite3_create_function_v2`, `sqlite3_create_window_function` | `Connection::create_function`, with `FuncImpl::Scalar` (a closure) or `FuncImpl::Aggregate` (an `AggregateFunction`); `window: true` for a window function |
| `sqlite3_overload_function` | `sql::func::overload_function` |
| `sqlite3_result_int`, `_int64`, `_double`, `_text`, `_blob`, `_null`, `_zeroblob64`, `_value`, `_pointer`, `_subtype`, `_error`, `_error_code`, `_error_nomem`, `_error_toobig` | `FuncContext::result_int`, `result_double`, `result_text`, ... |
| `sqlite3_aggregate_context` | `FuncContext::aggregate_context::<T>()` |
| `sqlite3_get_auxdata`, `sqlite3_set_auxdata` | `FuncContext::get_auxdata`, `FuncContext::set_auxdata` |
| `sqlite3_context_db_handle` | `FuncContext::db` |
| `sqlite3_create_collation_v2`, `sqlite3_collation_needed` | `Connection::create_collation`, `Connection::collation_needed` |
| `sqlite3_create_module_v2`, `sqlite3_drop_modules` | `Connection::create_module`, `Connection::drop_modules` |
| `sqlite3_declare_vtab`, `sqlite3_vtab_config`, `sqlite3_vtab_on_conflict` | `Connection::declare_vtab`, `Connection::vtab_config`, `Connection::vtab_on_conflict` |
| `sqlite3_vtab_collation`, `_distinct`, `_in`, `_rhs_value` | `IndexInfo::collation`, `distinct`, `in_`, `rhs_value` |
| `sqlite3_vtab_in_first`, `sqlite3_vtab_in_next` | `vtab::in_values` |
| `sqlite3_vtab_nochange` | `FuncContext::vtab_nochange` |
| `sqlite3_carray_bind` | `sql::carray::carray_bind` |

## Hooks, tracing and authorization

| C | Rust |
|---|---|
| `sqlite3_commit_hook`, `sqlite3_rollback_hook`, `sqlite3_update_hook` | `Connection::commit_hook`, `rollback_hook`, `update_hook` |
| `sqlite3_wal_hook` | `Connection::wal_hook` |
| `sqlite3_progress_handler` | `Connection::progress_handler` |
| `sqlite3_trace_v2`, `sqlite3_trace`, `sqlite3_profile` | `Connection::trace_v2`, `trace`, `profile` |
| `sqlite3_set_authorizer` | `Connection::set_authorizer` |

## Blobs and backups

| C | Rust |
|---|---|
| `sqlite3_blob_open` | `Connection::blob_open` |
| `sqlite3_blob_read`, `_write`, `_bytes`, `_reopen`, `_close` | `Blob::read`, `write`, `bytes`, `reopen`, `close` |
| `sqlite3_backup_init`, `_step`, `_remaining`, `_pagecount`, `_finish` | `Backup::init`, `step`, `remaining`, `pagecount`, `finish` |

## Process-wide calls

| C | Rust |
|---|---|
| `sqlite3_libversion`, `sqlite3_libversion_number` | `SQLITE_VERSION`, `SQLITE_VERSION_NUMBER` |
| `sqlite3_compileoption_used`, `sqlite3_compileoption_get` | `sql::func::compileoption_used`, `sql::func::compileoption_get` |
| `sqlite3_complete`, `sqlite3_complete16` | `parse::complete::complete`, `parse::complete::complete16` |
| `sqlite3_keyword_count`, `_name`, `_check` | `parse::keywords::keyword_count`, `keyword_name`, `keyword_check` |
| `sqlite3_config(SQLITE_CONFIG_URI)`, `(SQLITE_CONFIG_PMASZ)` | `open::config_uri`, `vdbe::sort::config_pmasz` |
| `sqlite3_memory_used`, `_highwater`, `sqlite3_soft_heap_limit64`, `sqlite3_hard_heap_limit64`, `sqlite3_release_memory` | the functions of the same names in `malloc` |
| `sqlite3_status`, `sqlite3_status64` | `status::status`, `status::status64` |
| `sqlite3_randomness` | `random::randomness` |
| `sqlite3_mprintf`, `sqlite3_snprintf` | `printf::mprintf`, `printf::snprintf` |
| `sqlite3_stricmp`, `sqlite3_strnicmp` | `util::strings::stricmp`, `util::strings::strnicmp` |
| `sqlite3_strglob`, `sqlite3_strlike` | `sql::func::strglob`, `sql::func::strlike` |
| `sqlite3_log` | `log::log` (the callback: `log::set_log_hook`) |
| `sqlite3_vfs_find`, `_register`, `_unregister` | `os::vfs_find`, `os::vfs_register`, `os::vfs_unregister` |
| `sqlite3_uri_parameter`, `_boolean`, `_int64` | `os::FileName::uri_parameter`, `uri_boolean`, `uri_int64` (a VFS gets the `FileName`) |
| `sqlite3_temp_directory`, `sqlite3_data_directory` | `os::set_temp_directory`, `os::temp_directory`, `os::set_data_directory`, `os::data_directory` |
| the "kvvfs" VFS (`SQLITE_OS_KV_OPTIONAL`) | `os::kv::register()` (or the `kvvfs` feature); the store is the `os::kv::KvStore` trait |

## Extensions

| C | Rust |
|---|---|
| FTS3 and FTS4 (`SQLITE_ENABLE_FTS3`, `SQLITE_ENABLE_FTS4`) | `ext::fts3::init(&mut db)` |
| FTS5 (`SQLITE_ENABLE_FTS5`) | `ext::fts5::init(&mut db)` (`init_with(&mut db, true)` adds the functions of `SQLITE_FTS5_DEBUG`) |
| R-Tree (`SQLITE_ENABLE_RTREE`) | `ext::rtree::init(&mut db)`; `Connection::rtree_geometry_callback`, `Connection::rtree_query_callback` |
| Geopoly (`SQLITE_ENABLE_GEOPOLY`) | `ext::rtree::geopoly::init(&mut db)` |
| `dbstat` (`SQLITE_ENABLE_DBSTAT_VTAB`) | `sql::dbstat::register(&mut db)` |
| `sqlite_dbpage` (`SQLITE_ENABLE_DBPAGE_VTAB`) | `sql::dbpage::register(&mut db)` |
| `bytecode()`, `tables_used()` (`SQLITE_ENABLE_BYTECODE_VTAB`) | `sql::bytecode_vtab::register(&mut db)` |
| JSON, `carray()`, the math functions (`SQLITE_ENABLE_MATH_FUNCTIONS`), the percentile functions (`SQLITE_ENABLE_PERCENTILE`) | built in |

## Not available

* `sqlite3_load_extension`, `sqlite3_enable_load_extension`,
  `sqlite3_auto_extension`: loading native code would need `unsafe`.
  Register Rust extensions with the calls above instead.
* `sqlite3_config` options for allocators, mutexes and page caches,
  `sqlite3_enable_shared_cache`, `sqlite3_unlock_notify`, snapshots,
  `sqlite3_get_table`, `sqlite3_next_stmt`, `sqlite3_stmt_scanstatus`.
* `sqlite3_free`, `sqlite3_malloc` and friends: Rust owns the memory.

[PORTING.md](../PORTING.md) has the full status of the port.
