//! Prepared statements: prepare, bind, step, columns, reset, finalize.

use std::collections::HashMap;
use std::ffi::{c_char, c_double, c_int, c_void};
use std::ptr;

use port::connection::Connection;
use port::utf::Encoding;
use port::vdbe::Statement;
use port::vdbe::exec::Step;

use crate::{
    SQLITE_DONE, SQLITE_MISUSE, SQLITE_OK, SQLITE_ROW, bytes, conn, cstr, destroy, guard, inner,
    keep, malloc_str, sqlite3, sqlite3_destructor, sqlite3_int64, sqlite3_stmt, sqlite3_uint64,
};

/// The statement of a handle and the connection it runs on.
///
/// # Safety
/// `p` is null or a live statement handle, whose connection is live; both
/// used by this thread only.
unsafe fn parts<'a>(p: *mut sqlite3_stmt) -> Option<(&'a mut sqlite3_stmt, &'a mut Connection)> {
    if p.is_null() {
        return None;
    }
    // SAFETY: the caller guarantees a live handle.
    let s = unsafe { &mut *p };
    // SAFETY: a statement's connection outlives it (closing waits for it).
    let c = unsafe { conn(s.db) }?;
    s.st.as_ref()?;
    Some((s, c))
}

/// `SQLITE_PREPARE_*` flags the port takes, by C's bit values.
fn prep_flags(f: u32) -> u8 {
    (f & 0xff) as u8
}

/// `sqlite3_prepare*`
///
/// # Safety
/// The arguments of `sqlite3_prepare_v2`.
unsafe fn prepare(
    db: *mut sqlite3,
    z_sql: *const c_char,
    n_byte: c_int,
    flags: Option<u32>,
    pp_stmt: *mut *mut sqlite3_stmt,
    pz_tail: *mut *const c_char,
) -> c_int {
    if pp_stmt.is_null() {
        return SQLITE_MISUSE;
    }
    // SAFETY: the caller's out-parameter.
    unsafe { *pp_stmt = ptr::null_mut() };
    // SAFETY: null or a live handle, as the C API requires.
    let Some(c) = (unsafe { conn(db) }) else {
        return SQLITE_MISUSE;
    };
    if z_sql.is_null() {
        return SQLITE_MISUSE;
    }
    // SAFETY: `n_byte` bytes or up to the NUL, as the C API requires;
    // the text ends at a NUL within `n_byte` too.
    let all = unsafe { bytes(z_sql.cast(), i64::from(n_byte)) }.unwrap_or(b"");
    let sql = match all.iter().position(|&b| b == 0) {
        Some(k) => &all[..k],
        None => all,
    };
    let r = guard(
        Err(port::error::ErrorCode(crate::SQLITE_INTERNAL)),
        || match flags {
            Some(f) => c.prepare_v3(sql, prep_flags(f)),
            None => c.prepare_legacy(sql),
        },
    );
    match r {
        Ok((st, rest)) => {
            if !pz_tail.is_null() {
                // SAFETY: an offset within the caller's text.
                unsafe { *pz_tail = z_sql.add(sql.len() - rest.len()) };
            }
            if let Some(st) = st {
                let h = Box::into_raw(Box::new(sqlite3_stmt {
                    st: Some(st),
                    db,
                    values: Vec::new(),
                    names: HashMap::new(),
                    texts: HashMap::new(),
                }));
                // SAFETY: a live handle (checked above).
                if let Some(i) = unsafe { inner(db) } {
                    i.stmts.push(h);
                }
                // SAFETY: the caller's out-parameter.
                unsafe { *pp_stmt = h };
            }
            SQLITE_OK
        }
        Err(e) => {
            if !pz_tail.is_null() {
                // C points at where parsing stopped; the port does not say,
                // so the end of the text.
                // SAFETY: the caller's out-parameter, set to an offset
                // within the caller's text.
                unsafe { *pz_tail = z_sql.add(sql.len()) };
            }
            e.0
        }
    }
}

/// `sqlite3_prepare` (legacy: an error is `SQLITE_ERROR` until reset, and
/// a schema change is not retried)
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_prepare(
    db: *mut sqlite3,
    z_sql: *const c_char,
    n_byte: c_int,
    pp_stmt: *mut *mut sqlite3_stmt,
    pz_tail: *mut *const c_char,
) -> c_int {
    // SAFETY: forwarded.
    unsafe { prepare(db, z_sql, n_byte, None, pp_stmt, pz_tail) }
}

/// `sqlite3_prepare_v2`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_prepare_v2(
    db: *mut sqlite3,
    z_sql: *const c_char,
    n_byte: c_int,
    pp_stmt: *mut *mut sqlite3_stmt,
    pz_tail: *mut *const c_char,
) -> c_int {
    // SAFETY: forwarded.
    unsafe { prepare(db, z_sql, n_byte, Some(0), pp_stmt, pz_tail) }
}

/// `sqlite3_prepare_v3`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_prepare_v3(
    db: *mut sqlite3,
    z_sql: *const c_char,
    n_byte: c_int,
    prep_flags: u32,
    pp_stmt: *mut *mut sqlite3_stmt,
    pz_tail: *mut *const c_char,
) -> c_int {
    // SAFETY: forwarded.
    unsafe { prepare(db, z_sql, n_byte, Some(prep_flags), pp_stmt, pz_tail) }
}

/// `sqlite3_step`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_step(p: *mut sqlite3_stmt) -> c_int {
    // SAFETY: null or a live statement, as the C API requires.
    let Some((s, c)) = (unsafe { parts(p) }) else {
        return SQLITE_MISUSE;
    };
    s.values.clear();
    let st = s.st.as_mut().expect("checked by parts");
    guard(crate::SQLITE_INTERNAL, || match st.step(c) {
        Ok(Step::Row) => SQLITE_ROW,
        Ok(Step::Done) => SQLITE_DONE,
        Err(e) => e.0,
    })
}

/// `sqlite3_reset`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_reset(p: *mut sqlite3_stmt) -> c_int {
    // SAFETY: null or a live statement, as the C API requires.
    let Some((s, c)) = (unsafe { parts(p) }) else {
        return SQLITE_OK;
    };
    s.values.clear();
    let st = s.st.as_mut().expect("checked by parts");
    guard(crate::SQLITE_INTERNAL, || st.reset(c).0)
}

/// `sqlite3_finalize`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_finalize(p: *mut sqlite3_stmt) -> c_int {
    if p.is_null() {
        return SQLITE_OK;
    }
    // SAFETY: a live statement, as the C API requires; not used again.
    let mut h = unsafe { Box::from_raw(p) };
    let db = h.db;
    // SAFETY: the statement's connection is live.
    let rc = match (h.st.take(), unsafe { conn(db) }) {
        (Some(st), Some(c)) => guard(crate::SQLITE_INTERNAL, || st.finalize(c).0),
        _ => SQLITE_OK,
    };
    drop(h);
    // SAFETY: as above.
    if let Some(i) = unsafe { inner(db) } {
        i.stmts.retain(|&s| s != p);
    }
    // SAFETY: as above.
    unsafe { crate::db::close_if_unused(db) };
    rc
}

/// `sqlite3_clear_bindings`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_clear_bindings(p: *mut sqlite3_stmt) -> c_int {
    // SAFETY: null or a live statement, as the C API requires.
    let Some((s, c)) = (unsafe { parts(p) }) else {
        return SQLITE_MISUSE;
    };
    s.st.as_mut().expect("checked by parts").clear_bindings(c).0
}

/// `sqlite3_db_handle`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_db_handle(p: *mut sqlite3_stmt) -> *mut sqlite3 {
    if p.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: a live statement, as the C API requires.
    unsafe { (*p).db }
}

/// Run `f` on a statement and its connection; `dflt` for a null or
/// finalized statement.
///
/// # Safety
/// `p` is null or a live statement handle.
unsafe fn with<T>(
    p: *mut sqlite3_stmt,
    dflt: T,
    f: impl FnOnce(&mut Statement, &mut Connection) -> T,
) -> T {
    // SAFETY: forwarded.
    match unsafe { parts(p) } {
        Some((s, c)) => {
            let st = s.st.as_mut().expect("checked by parts");
            f(st, c)
        }
        None => dflt,
    }
}

// ---------------------------------------------------------------------------
// Binding
// ---------------------------------------------------------------------------

/// `sqlite3_bind_blob`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_bind_blob(
    p: *mut sqlite3_stmt,
    i: c_int,
    z: *const c_void,
    n: c_int,
    d: sqlite3_destructor,
) -> c_int {
    // SAFETY: forwarded.
    unsafe { sqlite3_bind_blob64(p, i, z, n.max(0) as sqlite3_uint64, d) }
}

/// `sqlite3_bind_blob64`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_bind_blob64(
    p: *mut sqlite3_stmt,
    i: c_int,
    z: *const c_void,
    n: sqlite3_uint64,
    d: sqlite3_destructor,
) -> c_int {
    // SAFETY: `n` readable bytes at `z`, as the C API requires.
    let data = unsafe { bytes(z, n.min(i64::MAX as u64) as i64) };
    // SAFETY: null or a live statement, as the C API requires.
    let rc = unsafe {
        with(p, SQLITE_MISUSE, |st, c| match data {
            Some(b) => st.bind_blob(c, i, b).0,
            None => st.bind_null(c, i).0,
        })
    };
    // SAFETY: the application's destructor for its data, copied above.
    unsafe { destroy(d, z) };
    rc
}

/// `sqlite3_bind_double`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_bind_double(p: *mut sqlite3_stmt, i: c_int, v: c_double) -> c_int {
    // SAFETY: null or a live statement, as the C API requires.
    unsafe { with(p, SQLITE_MISUSE, |st, c| st.bind_double(c, i, v).0) }
}

/// `sqlite3_bind_int`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_bind_int(p: *mut sqlite3_stmt, i: c_int, v: c_int) -> c_int {
    // SAFETY: null or a live statement, as the C API requires.
    unsafe { with(p, SQLITE_MISUSE, |st, c| st.bind_int(c, i, v).0) }
}

/// `sqlite3_bind_int64`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_bind_int64(
    p: *mut sqlite3_stmt,
    i: c_int,
    v: sqlite3_int64,
) -> c_int {
    // SAFETY: null or a live statement, as the C API requires.
    unsafe { with(p, SQLITE_MISUSE, |st, c| st.bind_int64(c, i, v).0) }
}

/// `sqlite3_bind_null`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_bind_null(p: *mut sqlite3_stmt, i: c_int) -> c_int {
    // SAFETY: null or a live statement, as the C API requires.
    unsafe { with(p, SQLITE_MISUSE, |st, c| st.bind_null(c, i).0) }
}

/// `sqlite3_bind_text`: `n` negative reads up to the NUL.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_bind_text(
    p: *mut sqlite3_stmt,
    i: c_int,
    z: *const c_char,
    n: c_int,
    d: sqlite3_destructor,
) -> c_int {
    // SAFETY: `n` bytes or a NUL-terminated string, as the C API requires.
    let data = unsafe { bytes(z.cast(), i64::from(n)) };
    // SAFETY: null or a live statement, as the C API requires.
    let rc = unsafe {
        with(p, SQLITE_MISUSE, |st, c| match data {
            Some(b) => st.bind_text(c, i, b).0,
            None => st.bind_null(c, i).0,
        })
    };
    // SAFETY: the application's destructor for its data, copied above.
    unsafe { destroy(d, z.cast()) };
    rc
}

/// `sqlite3_bind_text64`, with the text's encoding (`SQLITE_UTF8`,
/// `SQLITE_UTF16LE`, `SQLITE_UTF16BE` or `SQLITE_UTF16`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_bind_text64(
    p: *mut sqlite3_stmt,
    i: c_int,
    z: *const c_char,
    n: sqlite3_uint64,
    d: sqlite3_destructor,
    encoding: u8,
) -> c_int {
    let enc = match encoding {
        1 => Some(Encoding::Utf8),
        2 => Some(Encoding::Utf16le),
        3 => Some(Encoding::Utf16be),
        4 => Some(Encoding::UTF16_NATIVE),
        _ => None,
    };
    // SAFETY: `n` readable bytes, as the C API requires.
    let data = unsafe { bytes(z.cast(), n.min(i64::MAX as u64) as i64) };
    // SAFETY: null or a live statement, as the C API requires.
    let rc = unsafe {
        with(p, SQLITE_MISUSE, |st, c| match (data, enc) {
            (_, None) => SQLITE_MISUSE,
            (Some(b), Some(e)) => st.bind_text64(c, i, b, e).0,
            (None, _) => st.bind_null(c, i).0,
        })
    };
    // SAFETY: the application's destructor for its data, copied above.
    unsafe { destroy(d, z.cast()) };
    rc
}

/// `sqlite3_bind_zeroblob`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_bind_zeroblob(p: *mut sqlite3_stmt, i: c_int, n: c_int) -> c_int {
    // SAFETY: null or a live statement, as the C API requires.
    unsafe { with(p, SQLITE_MISUSE, |st, c| st.bind_zeroblob(c, i, n).0) }
}

/// `sqlite3_bind_zeroblob64`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_bind_zeroblob64(
    p: *mut sqlite3_stmt,
    i: c_int,
    n: sqlite3_uint64,
) -> c_int {
    // SAFETY: null or a live statement, as the C API requires.
    unsafe { with(p, SQLITE_MISUSE, |st, c| st.bind_zeroblob64(c, i, n).0) }
}

/// `sqlite3_bind_parameter_count`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_bind_parameter_count(p: *mut sqlite3_stmt) -> c_int {
    // SAFETY: null or a live statement, as the C API requires.
    unsafe { with(p, 0, |st, _| st.bind_parameter_count()) }
}

/// `sqlite3_bind_parameter_name`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_bind_parameter_name(
    p: *mut sqlite3_stmt,
    i: c_int,
) -> *const c_char {
    // SAFETY: null or a live statement, as the C API requires.
    let Some((s, _)) = (unsafe { parts(p) }) else {
        return ptr::null();
    };
    let st = s.st.as_ref().expect("checked by parts");
    match st.bind_parameter_name(i).map(<[u8]>::to_vec) {
        Some(n) => keep(s.texts.entry(i).or_default(), &n),
        None => ptr::null(),
    }
}

/// `sqlite3_bind_parameter_index`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_bind_parameter_index(
    p: *mut sqlite3_stmt,
    name: *const c_char,
) -> c_int {
    // SAFETY: NUL-terminated, as the C API requires.
    let Some(n) = (unsafe { cstr(name) }) else {
        return 0;
    };
    // SAFETY: null or a live statement, as the C API requires.
    unsafe { with(p, 0, |st, _| st.bind_parameter_index(n)) }
}

// ---------------------------------------------------------------------------
// Columns
// ---------------------------------------------------------------------------

/// `sqlite3_column_count`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_column_count(p: *mut sqlite3_stmt) -> c_int {
    // SAFETY: null or a live statement, as the C API requires.
    unsafe { with(p, 0, |st, _| st.column_count()) }
}

/// `sqlite3_data_count`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_data_count(p: *mut sqlite3_stmt) -> c_int {
    // SAFETY: null or a live statement, as the C API requires.
    unsafe { with(p, 0, |st, _| st.data_count()) }
}

/// `sqlite3_column_type`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_column_type(p: *mut sqlite3_stmt, i: c_int) -> c_int {
    // SAFETY: null or a live statement, as the C API requires.
    unsafe { with(p, 5, |st, c| st.column_type(c, i)) }
}

/// `sqlite3_column_int`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_column_int(p: *mut sqlite3_stmt, i: c_int) -> c_int {
    // SAFETY: null or a live statement, as the C API requires.
    unsafe { with(p, 0, |st, c| st.column_int(c, i)) }
}

/// `sqlite3_column_int64`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_column_int64(p: *mut sqlite3_stmt, i: c_int) -> sqlite3_int64 {
    // SAFETY: null or a live statement, as the C API requires.
    unsafe { with(p, 0, |st, c| st.column_int64(c, i)) }
}

/// `sqlite3_column_double`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_column_double(p: *mut sqlite3_stmt, i: c_int) -> c_double {
    // SAFETY: null or a live statement, as the C API requires.
    unsafe { with(p, 0.0, |st, c| st.column_double(c, i)) }
}

/// `sqlite3_column_bytes`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_column_bytes(p: *mut sqlite3_stmt, i: c_int) -> c_int {
    // SAFETY: null or a live statement, as the C API requires.
    unsafe { with(p, 0, |st, c| st.column_bytes(c, i)) }
}

/// Keep `v` as the value of column `i` of the current row and point at
/// it (NUL-terminated; null for `None`).  Valid until the next step,
/// reset or finalize, or the next text/blob call on the column.
fn keep_value(s: &mut sqlite3_stmt, i: c_int, v: Option<Vec<u8>>) -> *const c_void {
    let Some(mut v) = v else {
        return ptr::null();
    };
    let Ok(k) = usize::try_from(i) else {
        return ptr::null();
    };
    if s.values.len() <= k {
        s.values.resize(k + 1, None);
    }
    v.push(0);
    let slot = s.values[k].insert(v);
    slot.as_ptr().cast()
}

/// `sqlite3_column_text`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_column_text(p: *mut sqlite3_stmt, i: c_int) -> *const u8 {
    // SAFETY: null or a live statement, as the C API requires.
    let Some((s, c)) = (unsafe { parts(p) }) else {
        return ptr::null();
    };
    let v = s.st.as_mut().expect("checked by parts").column_text(c, i);
    keep_value(s, i, v).cast()
}

/// `sqlite3_column_blob`: null for an empty blob.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_column_blob(p: *mut sqlite3_stmt, i: c_int) -> *const c_void {
    // SAFETY: null or a live statement, as the C API requires.
    let Some((s, c)) = (unsafe { parts(p) }) else {
        return ptr::null();
    };
    let v = s.st.as_mut().expect("checked by parts").column_blob(c, i);
    keep_value(s, i, v.filter(|b| !b.is_empty()))
}

/// The kinds of column metadata.
const NAME: u8 = 0;
const DECLTYPE: u8 = 1;
const DATABASE: u8 = 2;
const TABLE: u8 = 3;
const ORIGIN: u8 = 4;

/// A column's name or metadata, kept until the statement is finalized.
///
/// # Safety
/// `p` is null or a live statement handle.
unsafe fn column_meta(p: *mut sqlite3_stmt, kind: u8, i: c_int) -> *const c_char {
    // SAFETY: forwarded.
    let Some((s, _)) = (unsafe { parts(p) }) else {
        return ptr::null();
    };
    let st = s.st.as_ref().expect("checked by parts");
    let v = match kind {
        NAME => st.column_name(i),
        DECLTYPE => st.column_decltype(i),
        DATABASE => st.column_database_name(i),
        TABLE => st.column_table_name(i),
        _ => st.column_origin_name(i),
    };
    match v {
        Some(v) => keep(s.names.entry((kind, i)).or_default(), &v),
        None => ptr::null(),
    }
}

/// `sqlite3_column_name`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_column_name(p: *mut sqlite3_stmt, i: c_int) -> *const c_char {
    // SAFETY: forwarded.
    unsafe { column_meta(p, NAME, i) }
}

/// `sqlite3_column_decltype`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_column_decltype(p: *mut sqlite3_stmt, i: c_int) -> *const c_char {
    // SAFETY: forwarded.
    unsafe { column_meta(p, DECLTYPE, i) }
}

/// `sqlite3_column_database_name`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_column_database_name(
    p: *mut sqlite3_stmt,
    i: c_int,
) -> *const c_char {
    // SAFETY: forwarded.
    unsafe { column_meta(p, DATABASE, i) }
}

/// `sqlite3_column_table_name`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_column_table_name(
    p: *mut sqlite3_stmt,
    i: c_int,
) -> *const c_char {
    // SAFETY: forwarded.
    unsafe { column_meta(p, TABLE, i) }
}

/// `sqlite3_column_origin_name`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_column_origin_name(
    p: *mut sqlite3_stmt,
    i: c_int,
) -> *const c_char {
    // SAFETY: forwarded.
    unsafe { column_meta(p, ORIGIN, i) }
}

// ---------------------------------------------------------------------------
// About the statement
// ---------------------------------------------------------------------------

/// `sqlite3_sql`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_sql(p: *mut sqlite3_stmt) -> *const c_char {
    // SAFETY: null or a live statement, as the C API requires.
    let Some((s, _)) = (unsafe { parts(p) }) else {
        return ptr::null();
    };
    let st = s.st.as_ref().expect("checked by parts");
    match st.sql().map(<[u8]>::to_vec) {
        Some(v) => keep(s.texts.entry(-1).or_default(), &v),
        None => ptr::null(),
    }
}

/// `sqlite3_expanded_sql`: free the result with `sqlite3_free`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_expanded_sql(p: *mut sqlite3_stmt) -> *mut c_char {
    // SAFETY: null or a live statement, as the C API requires.
    unsafe {
        with(p, ptr::null_mut(), |st, c| {
            st.expanded_sql(c)
                .map_or(ptr::null_mut(), |v| malloc_str(&v))
        })
    }
}

/// `sqlite3_stmt_readonly`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_stmt_readonly(p: *mut sqlite3_stmt) -> c_int {
    // SAFETY: null or a live statement, as the C API requires.
    unsafe { with(p, 1, |st, _| c_int::from(st.readonly())) }
}

/// `sqlite3_stmt_busy`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_stmt_busy(p: *mut sqlite3_stmt) -> c_int {
    // SAFETY: null or a live statement, as the C API requires.
    unsafe { with(p, 0, |st, _| c_int::from(st.busy())) }
}

/// `sqlite3_stmt_isexplain`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_stmt_isexplain(p: *mut sqlite3_stmt) -> c_int {
    // SAFETY: null or a live statement, as the C API requires.
    unsafe { with(p, 0, |st, _| st.isexplain()) }
}
