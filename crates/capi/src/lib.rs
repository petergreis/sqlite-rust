//! The C interface of the SQLite port: the functions of `sqlite3.h`
//! (`include/sqlite3.h`), with C SQLite's names and signatures, built as a
//! static and a shared library, so C code (and anything that calls C:
//! Swift, Python's ctypes, ...) can use the port in place of
//! `libsqlite3`.
//!
//! It covers the core of the API: opening and closing connections, `exec`
//! and `get_table`, prepared statements (prepare, bind, step, column,
//! reset, finalize), errors, changes and row ids, busy handling and
//! interrupts, commit/rollback/update hooks, application-defined scalar,
//! aggregate and window functions, collations, online backup, and
//! `sqlite3_malloc`/`sqlite3_free`.  Functions outside it are not
//! declared in the header, so a program that needs one fails to link
//! rather than misbehaving.
//!
//! Threads: like C SQLite built with `SQLITE_THREADSAFE=2` (multi-thread):
//! a connection and its statements may be used from any thread, but by
//! one thread at a time; `sqlite3_interrupt` may be called from another
//! thread at any time.  Application-defined functions, collations and
//! hooks must not call back into their own connection (other than through
//! the `sqlite3_context`, `sqlite3_value` and `sqlite3_result_*`
//! functions they are given).
//!
//! This is the second crate of the workspace allowed `unsafe` code (after
//! `os-sys`): a C interface is raw pointers.  The library itself stays
//! free of it.

#![allow(non_camel_case_types)]

use std::cell::UnsafeCell;
use std::collections::HashMap;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;

use port::connection::{Connection, InterruptHandle};
use port::error::ErrorCode;
use port::vdbe::Statement;

mod backup;
mod db;
mod func;
mod stmt;

pub use backup::*;
pub use db::*;
pub use func::*;
pub use stmt::*;

/// `sqlite3_int64`
pub type sqlite3_int64 = i64;
/// `sqlite3_uint64`
pub type sqlite3_uint64 = u64;
/// `sqlite3_destructor_type`, taken as an address: 0 is `SQLITE_STATIC`,
/// -1 `SQLITE_TRANSIENT`, anything else a function to call on the data.
pub type sqlite3_destructor = isize;

const SQLITE_OK: c_int = 0;
const SQLITE_INTERNAL: c_int = 2;
const SQLITE_BUSY: c_int = 5;
const SQLITE_NOMEM: c_int = 7;
const SQLITE_MISUSE: c_int = 21;
const SQLITE_ROW: c_int = 100;
const SQLITE_DONE: c_int = 101;

/// A connection (`sqlite3*`).
pub struct sqlite3 {
    /// Kept outside the cell: `sqlite3_interrupt` may come from another
    /// thread while the connection is in use.
    interrupt: InterruptHandle,
    inner: UnsafeCell<DbInner>,
}

/// The parts of a connection handle used by one thread at a time.
struct DbInner {
    /// `None` when opening failed (the handle still reports the error).
    conn: Option<Connection>,
    /// The error of a failed open.
    open_err: (ErrorCode, Vec<u8>),
    /// The text returned by the last `sqlite3_errmsg`.
    errmsg: Vec<u8>,
    /// File names returned by `sqlite3_db_filename`, by schema name.
    filenames: HashMap<Vec<u8>, Vec<u8>>,
    /// Statements not yet finalized (`sqlite3_next_stmt`), oldest first.
    stmts: Vec<*mut sqlite3_stmt>,
    /// Backups using the connection, not yet finished.
    n_backup: usize,
    /// `sqlite3_close_v2` was called with statements or backups left:
    /// close when the last one goes.
    zombie: bool,
    /// The arguments of the hooks, returned when a hook is replaced.
    commit_arg: *mut c_void,
    rollback_arg: *mut c_void,
    update_arg: *mut c_void,
}

/// A prepared statement (`sqlite3_stmt*`).
pub struct sqlite3_stmt {
    st: Option<Statement>,
    db: *mut sqlite3,
    /// Text and blob values returned for the current row, by column.
    values: Vec<Option<Vec<u8>>>,
    /// Column names and the like, by (kind, column): kept until the
    /// statement is finalized.
    names: HashMap<(u8, c_int), Vec<u8>>,
    /// The texts of `sqlite3_sql` and `sqlite3_bind_parameter_name`.
    texts: HashMap<c_int, Vec<u8>>,
}

/// A raw pointer that may cross threads, for C callback arguments: the
/// application vouches for them, as in C.
#[derive(Clone, Copy)]
struct SendPtr(*mut c_void);
// SAFETY: the pointer is only handed back to the application's own
// callbacks, which C SQLite also calls from whatever thread uses the
// connection; the port adds no sharing of its own.
unsafe impl Send for SendPtr {}
// SAFETY: as above; the port never dereferences it.
unsafe impl Sync for SendPtr {}

/// Run `f`, turning a panic into `on_panic` (unwinding into C is not
/// allowed).
fn guard<T>(on_panic: T, f: impl FnOnce() -> T) -> T {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or(on_panic)
}

/// The inner state of a connection handle.
///
/// # Safety
/// `db` must be a live handle from `sqlite3_open*`, used by this thread
/// only for the duration of the borrow.
unsafe fn inner<'a>(db: *mut sqlite3) -> Option<&'a mut DbInner> {
    if db.is_null() {
        return None;
    }
    // SAFETY: the caller guarantees a live handle used by one thread at a
    // time; `interrupt` (read concurrently) is outside the cell.
    Some(unsafe { &mut *(*db).inner.get() })
}

/// The open connection of a handle.
///
/// # Safety
/// As [`inner`].
unsafe fn conn<'a>(db: *mut sqlite3) -> Option<&'a mut Connection> {
    // SAFETY: forwarded.
    unsafe { inner(db) }.and_then(|i| i.conn.as_mut())
}

/// The bytes of a NUL-terminated C string (`None` for a null pointer).
///
/// # Safety
/// `p` is null or a NUL-terminated string that outlives the result.
unsafe fn cstr<'a>(p: *const c_char) -> Option<&'a [u8]> {
    if p.is_null() {
        None
    } else {
        // SAFETY: the caller guarantees a NUL-terminated string.
        Some(unsafe { CStr::from_ptr(p) }.to_bytes())
    }
}

/// `n` bytes at `p`, or up to the NUL if `n` is negative.
///
/// # Safety
/// `p` is null, or points to `n` readable bytes (`n >= 0`) or a
/// NUL-terminated string (`n < 0`).
unsafe fn bytes<'a>(p: *const c_void, n: i64) -> Option<&'a [u8]> {
    if p.is_null() {
        None
    } else if n < 0 {
        // SAFETY: NUL-terminated, as the caller guarantees.
        unsafe { cstr(p.cast()) }
    } else {
        // SAFETY: `n` readable bytes, as the caller guarantees.
        Some(unsafe { std::slice::from_raw_parts(p.cast::<u8>(), n as usize) })
    }
}

/// `v` with a NUL after it, kept in `slot`, as a C string pointer.
fn keep(slot: &mut Vec<u8>, v: &[u8]) -> *const c_char {
    slot.clear();
    slot.extend_from_slice(v);
    slot.push(0);
    slot.as_ptr().cast()
}

/// Call a C destructor (`sqlite3_destructor_type`) on `p`, unless it is
/// `SQLITE_STATIC` or `SQLITE_TRANSIENT` (the data was copied already).
///
/// # Safety
/// `d` is 0, -1 or the address of a function taking one pointer.
unsafe fn destroy(d: sqlite3_destructor, p: *const c_void) {
    if d != 0 && d != -1 && !p.is_null() {
        // SAFETY: the caller passed the address of an
        // `void (*)(void*)`, as the C API requires.
        let f: unsafe extern "C" fn(*mut c_void) = unsafe { std::mem::transmute(d) };
        // SAFETY: the application's destructor, given its own data.
        unsafe { f(p.cast_mut()) };
    }
}

/// A copy of `v` in memory from `sqlite3_malloc`, NUL-terminated, for the
/// caller to free with `sqlite3_free` (null if out of memory).
fn malloc_str(v: &[u8]) -> *mut c_char {
    // SAFETY: plain allocation; the size is at least 1.
    let p = unsafe { libc::malloc(v.len() + 1) }.cast::<u8>();
    if !p.is_null() {
        // SAFETY: `p` has room for the bytes and the NUL, and does not
        // overlap `v` (it is new).
        unsafe {
            ptr::copy_nonoverlapping(v.as_ptr(), p, v.len());
            *p.add(v.len()) = 0;
        }
    }
    p.cast()
}

// ---------------------------------------------------------------------------
// The library
// ---------------------------------------------------------------------------

static VERSION: &CStr = c"3.54.1";

/// `sqlite3_libversion`
#[unsafe(no_mangle)]
pub extern "C" fn sqlite3_libversion() -> *const c_char {
    VERSION.as_ptr()
}

/// `sqlite3_libversion_number`
#[unsafe(no_mangle)]
pub extern "C" fn sqlite3_libversion_number() -> c_int {
    port::SQLITE_VERSION_NUMBER
}

/// `sqlite3_sourceid`
#[unsafe(no_mangle)]
pub extern "C" fn sqlite3_sourceid() -> *const c_char {
    static ID: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
    ID.get_or_init(|| {
        let mut v = port::sql::func::SQLITE_SOURCE_ID.as_bytes().to_vec();
        v.push(0);
        v
    })
    .as_ptr()
    .cast()
}

/// `sqlite3_threadsafe`: 2, multi-thread (see the crate documentation).
#[unsafe(no_mangle)]
pub extern "C" fn sqlite3_threadsafe() -> c_int {
    2
}

/// `sqlite3_initialize`: nothing to do.
#[unsafe(no_mangle)]
pub extern "C" fn sqlite3_initialize() -> c_int {
    SQLITE_OK
}

/// `sqlite3_shutdown`: nothing to do.
#[unsafe(no_mangle)]
pub extern "C" fn sqlite3_shutdown() -> c_int {
    SQLITE_OK
}

/// `sqlite3_errstr`: the English text of a result code.
#[unsafe(no_mangle)]
pub extern "C" fn sqlite3_errstr(rc: c_int) -> *const c_char {
    static TEXTS: std::sync::Mutex<Option<HashMap<c_int, &'static [u8]>>> =
        std::sync::Mutex::new(None);
    guard(ptr::null(), || {
        let mut g = TEXTS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let m = g.get_or_insert_with(HashMap::new);
        let t = m.entry(rc).or_insert_with(|| {
            let mut v = ErrorCode(rc).errstr().as_bytes().to_vec();
            v.push(0);
            Box::leak(v.into_boxed_slice())
        });
        t.as_ptr().cast()
    })
}

/// `sqlite3_complete`: does the text end a complete SQL statement?
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_complete(sql: *const c_char) -> c_int {
    // SAFETY: a NUL-terminated string, as the C API requires.
    let Some(s) = (unsafe { cstr(sql) }) else {
        return 0;
    };
    guard(0, || c_int::from(port::parse::complete::complete(s)))
}

/// `sqlite3_sleep`: sleep for at least `ms` milliseconds.
#[unsafe(no_mangle)]
pub extern "C" fn sqlite3_sleep(ms: c_int) -> c_int {
    guard(0, || match port::os::vfs_find(None) {
        Some(v) => v.sleep(ms.max(0).saturating_mul(1000)) / 1000,
        None => 0,
    })
}

// ---------------------------------------------------------------------------
// Memory
// ---------------------------------------------------------------------------

/// `sqlite3_malloc`
#[unsafe(no_mangle)]
pub extern "C" fn sqlite3_malloc(n: c_int) -> *mut c_void {
    if n <= 0 {
        return ptr::null_mut();
    }
    // SAFETY: plain allocation of a positive size.
    unsafe { libc::malloc(n as usize) }
}

/// `sqlite3_malloc64`
#[unsafe(no_mangle)]
pub extern "C" fn sqlite3_malloc64(n: sqlite3_uint64) -> *mut c_void {
    if n == 0 || n > isize::MAX as u64 {
        return ptr::null_mut();
    }
    // SAFETY: plain allocation of a positive size.
    unsafe { libc::malloc(n as usize) }
}

/// `sqlite3_realloc`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_realloc(p: *mut c_void, n: c_int) -> *mut c_void {
    if n <= 0 {
        // SAFETY: `p` is null or from these functions, as C requires.
        unsafe { libc::free(p) };
        return ptr::null_mut();
    }
    // SAFETY: as above.
    unsafe { libc::realloc(p, n as usize) }
}

/// `sqlite3_realloc64`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_realloc64(p: *mut c_void, n: sqlite3_uint64) -> *mut c_void {
    if n == 0 {
        // SAFETY: `p` is null or from these functions, as C requires.
        unsafe { libc::free(p) };
        return ptr::null_mut();
    }
    if n > isize::MAX as u64 {
        return ptr::null_mut();
    }
    // SAFETY: as above.
    unsafe { libc::realloc(p, n as usize) }
}

/// `sqlite3_free`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_free(p: *mut c_void) {
    // SAFETY: `p` is null or from these functions, as C requires.
    unsafe { libc::free(p) }
}
