//! Connections: open and close, errors, `exec` and `get_table`, changes,
//! busy handling, interrupts and hooks.

use std::cell::UnsafeCell;
use std::collections::HashMap;
use std::ffi::{c_char, c_int, c_void};
use std::ptr;

use port::connection::Connection;
use port::error::ErrorCode;
use port::os::OpenFlags;

use crate::{
    DbInner, SQLITE_BUSY, SQLITE_MISUSE, SQLITE_OK, SendPtr, conn, cstr, guard, inner, keep,
    malloc_str, sqlite3, sqlite3_int64, sqlite3_stmt,
};

/// Make a handle for `r`, the result of opening.
fn new_handle(r: Result<Connection, (ErrorCode, String)>) -> (*mut sqlite3, c_int) {
    let (conn, err, rc) = match r {
        Ok(c) => (Some(c), (ErrorCode::OK, Vec::new()), SQLITE_OK),
        Err((e, m)) => (None, (e, m.into_bytes()), e.0),
    };
    let interrupt = conn
        .as_ref()
        .map(|c| c.interrupt.clone())
        .unwrap_or_default();
    let h = Box::new(sqlite3 {
        interrupt,
        inner: UnsafeCell::new(DbInner {
            conn,
            open_err: err,
            errmsg: Vec::new(),
            filenames: HashMap::new(),
            stmts: Vec::new(),
            n_backup: 0,
            zombie: false,
            commit_arg: ptr::null_mut(),
            rollback_arg: ptr::null_mut(),
            update_arg: ptr::null_mut(),
        }),
    });
    (Box::into_raw(h), rc)
}

/// `sqlite3_open`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_open(filename: *const c_char, pp_db: *mut *mut sqlite3) -> c_int {
    // SAFETY: forwarded with the default flags.
    unsafe { sqlite3_open_v2(filename, pp_db, 0x6, ptr::null()) }
}

/// `sqlite3_open_v2`: the handle is made even when opening fails, so
/// `sqlite3_errmsg` can say why; close it with `sqlite3_close`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_open_v2(
    filename: *const c_char,
    pp_db: *mut *mut sqlite3,
    flags: c_int,
    z_vfs: *const c_char,
) -> c_int {
    if pp_db.is_null() {
        return SQLITE_MISUSE;
    }
    // SAFETY: NUL-terminated strings, as the C API requires.
    let (name, vfs) = unsafe { (cstr(filename), cstr(z_vfs)) };
    let name = String::from_utf8_lossy(name.unwrap_or(b"")).into_owned();
    let vfs = vfs.map(|v| String::from_utf8_lossy(v).into_owned());
    let (h, rc) = guard((ptr::null_mut(), crate::SQLITE_NOMEM), || {
        new_handle(Connection::open_v2(
            &name,
            OpenFlags(flags as u32),
            vfs.as_deref(),
        ))
    });
    // SAFETY: checked non-null above; the caller's out-parameter.
    unsafe { *pp_db = h };
    rc
}

/// Close the connection of handle `db` and free it.
///
/// # Safety
/// `db` is a live handle with no statements or backups left.
unsafe fn really_close(db: *mut sqlite3) -> c_int {
    // SAFETY: the caller guarantees a live handle; it is not used again.
    let h = unsafe { Box::from_raw(db) };
    let i = h.inner.into_inner();
    match i.conn {
        Some(c) => guard(crate::SQLITE_INTERNAL, || c.close().0),
        None => SQLITE_OK,
    }
}

/// `sqlite3_close`: `SQLITE_BUSY` (and the connection stays open) while
/// statements or backups are left.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_close(db: *mut sqlite3) -> c_int {
    // SAFETY: null or a live handle, as the C API requires.
    let Some(i) = (unsafe { inner(db) }) else {
        return SQLITE_OK;
    };
    if !i.stmts.is_empty() || i.n_backup > 0 {
        if let Some(c) = i.conn.as_mut() {
            c.error_with_msg(
                ErrorCode::BUSY,
                "unable to close due to unfinalized statements or unfinished backups",
            );
        }
        return SQLITE_BUSY;
    }
    // SAFETY: a live handle with nothing left using it.
    unsafe { really_close(db) }
}

/// `sqlite3_close_v2`: with statements or backups left, the connection
/// closes when the last of them is finalized or finished.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_close_v2(db: *mut sqlite3) -> c_int {
    // SAFETY: null or a live handle, as the C API requires.
    let Some(i) = (unsafe { inner(db) }) else {
        return SQLITE_OK;
    };
    if !i.stmts.is_empty() || i.n_backup > 0 {
        i.zombie = true;
        return SQLITE_OK;
    }
    // SAFETY: a live handle with nothing left using it.
    unsafe { really_close(db) }
}

/// Close a zombie connection once nothing uses it.
///
/// # Safety
/// `db` is a live handle.
pub(crate) unsafe fn close_if_unused(db: *mut sqlite3) {
    // SAFETY: the caller guarantees a live handle.
    let Some(i) = (unsafe { inner(db) }) else {
        return;
    };
    if i.zombie && i.stmts.is_empty() && i.n_backup == 0 {
        // SAFETY: nothing uses the handle any more.
        unsafe { really_close(db) };
    }
}

/// `sqlite3_errcode`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_errcode(db: *mut sqlite3) -> c_int {
    // SAFETY: null or a live handle, as the C API requires.
    match unsafe { inner(db) } {
        None => crate::SQLITE_NOMEM,
        Some(i) => match &i.conn {
            Some(c) => c.errcode().0,
            None => i.open_err.0.0 & 0xff,
        },
    }
}

/// `sqlite3_extended_errcode`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_extended_errcode(db: *mut sqlite3) -> c_int {
    // SAFETY: null or a live handle, as the C API requires.
    match unsafe { inner(db) } {
        None => crate::SQLITE_NOMEM,
        Some(i) => match &i.conn {
            Some(c) => c.extended_errcode().0,
            None => i.open_err.0.0,
        },
    }
}

/// `sqlite3_errmsg`: valid until the next call on the connection.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_errmsg(db: *mut sqlite3) -> *const c_char {
    // SAFETY: null or a live handle, as the C API requires.
    let Some(i) = (unsafe { inner(db) }) else {
        return c"out of memory".as_ptr();
    };
    let msg = match &i.conn {
        Some(c) => c.errmsg(),
        None => i.open_err.1.clone(),
    };
    keep(&mut i.errmsg, &msg)
}

/// `sqlite3_error_offset`: the byte offset of the error in the SQL text,
/// or -1.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_error_offset(db: *mut sqlite3) -> c_int {
    // SAFETY: null or a live handle, as the C API requires.
    unsafe { conn(db) }.map_or(-1, |c| c.error_offset())
}

/// `sqlite3_extended_result_codes`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_extended_result_codes(db: *mut sqlite3, onoff: c_int) -> c_int {
    // SAFETY: null or a live handle, as the C API requires.
    match unsafe { conn(db) } {
        Some(c) => {
            c.extended_result_codes(onoff != 0);
            SQLITE_OK
        }
        None => SQLITE_MISUSE,
    }
}

/// `sqlite3_exec`'s callback.
pub type sqlite3_callback =
    Option<unsafe extern "C" fn(*mut c_void, c_int, *mut *mut c_char, *mut *mut c_char) -> c_int>;

/// `sqlite3_exec`: run each statement of `sql`; on error, `*errmsg` (if
/// given) gets a message to free with `sqlite3_free`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_exec(
    db: *mut sqlite3,
    sql: *const c_char,
    callback: sqlite3_callback,
    arg: *mut c_void,
    errmsg: *mut *mut c_char,
) -> c_int {
    if !errmsg.is_null() {
        // SAFETY: the caller's out-parameter.
        unsafe { *errmsg = ptr::null_mut() };
    }
    // SAFETY: null or a live handle, as the C API requires.
    let Some(c) = (unsafe { conn(db) }) else {
        return SQLITE_MISUSE;
    };
    // SAFETY: NUL-terminated, as the C API requires.
    let sql = unsafe { cstr(sql) }.unwrap_or(b"");
    let r = guard(
        Err((ErrorCode(crate::SQLITE_INTERNAL), Vec::new())),
        || match callback {
            None => c.exec(sql, None),
            Some(cb) => {
                let mut f = |vals: &[Option<Vec<u8>>], names: &[Vec<u8>]| -> bool {
                    let mut vbuf: Vec<Vec<u8>> = Vec::with_capacity(vals.len());
                    let mut vptr: Vec<*mut c_char> = Vec::with_capacity(vals.len() + 1);
                    for v in vals {
                        match v {
                            Some(v) => {
                                let mut b = v.clone();
                                b.push(0);
                                vbuf.push(b);
                                vptr.push(
                                    vbuf.last_mut()
                                        .map_or(ptr::null_mut(), |b| b.as_mut_ptr().cast()),
                                );
                            }
                            None => vptr.push(ptr::null_mut()),
                        }
                    }
                    vptr.push(ptr::null_mut());
                    let mut nbuf: Vec<Vec<u8>> = names
                        .iter()
                        .map(|n| {
                            let mut b = n.clone();
                            b.push(0);
                            b
                        })
                        .collect();
                    let mut nptr: Vec<*mut c_char> =
                        nbuf.iter_mut().map(|b| b.as_mut_ptr().cast()).collect();
                    nptr.push(ptr::null_mut());
                    // SAFETY: the application's callback, given arrays of
                    // NUL-terminated strings that live until it returns.
                    let rc = unsafe {
                        cb(
                            arg,
                            vals.len() as c_int,
                            vptr.as_mut_ptr(),
                            nptr.as_mut_ptr(),
                        )
                    };
                    rc == 0
                };
                c.exec(sql, Some(&mut f))
            }
        },
    );
    match r {
        Ok(()) => SQLITE_OK,
        Err((code, msg)) => {
            if !errmsg.is_null() {
                // SAFETY: the caller's out-parameter.
                unsafe { *errmsg = malloc_str(&msg) };
            }
            code.0
        }
    }
}

/// `sqlite3_get_table`: the rows of `sql` as strings, the column names
/// first; free them with `sqlite3_free_table`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_get_table(
    db: *mut sqlite3,
    sql: *const c_char,
    pazresult: *mut *mut *mut c_char,
    pnrow: *mut c_int,
    pncolumn: *mut c_int,
    pzerrmsg: *mut *mut c_char,
) -> c_int {
    if pazresult.is_null() {
        return SQLITE_MISUSE;
    }
    // SAFETY: the caller's out-parameters (each may be null but the first).
    unsafe {
        *pazresult = ptr::null_mut();
        if !pnrow.is_null() {
            *pnrow = 0;
        }
        if !pncolumn.is_null() {
            *pncolumn = 0;
        }
        if !pzerrmsg.is_null() {
            *pzerrmsg = ptr::null_mut();
        }
    }
    // SAFETY: null or a live handle, as the C API requires.
    let Some(c) = (unsafe { conn(db) }) else {
        return SQLITE_MISUSE;
    };
    // SAFETY: NUL-terminated, as the C API requires.
    let sql = unsafe { cstr(sql) }.unwrap_or(b"");
    match guard(Err((ErrorCode(crate::SQLITE_INTERNAL), Vec::new())), || {
        c.get_table(sql)
    }) {
        Err((code, msg)) => {
            if !pzerrmsg.is_null() {
                // SAFETY: the caller's out-parameter.
                unsafe { *pzerrmsg = malloc_str(&msg) };
            }
            code.0
        }
        Ok(t) => {
            let n = t.values.len();
            // One block of n+1 pointers: the count first (C's azResult[-1]).
            let sz = std::mem::size_of::<*mut c_char>();
            // SAFETY: plain allocation.
            let arr = unsafe { libc::malloc((n + 1) * sz) }.cast::<*mut c_char>();
            if arr.is_null() {
                return crate::SQLITE_NOMEM;
            }
            // SAFETY: `arr` has n+1 slots; slot 0 holds the count.
            unsafe {
                *arr = n as *mut c_char;
                for (k, v) in t.values.iter().enumerate() {
                    *arr.add(k + 1) = v.as_deref().map_or(ptr::null_mut(), malloc_str);
                }
                *pazresult = arr.add(1);
                if !pnrow.is_null() {
                    *pnrow = t.n_row as c_int;
                }
                if !pncolumn.is_null() {
                    *pncolumn = t.n_column as c_int;
                }
            }
            SQLITE_OK
        }
    }
}

/// `sqlite3_free_table`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_free_table(result: *mut *mut c_char) {
    if result.is_null() {
        return;
    }
    // SAFETY: `result` came from `sqlite3_get_table`: slot -1 holds the
    // count of the strings after it, each from `malloc` or null.
    unsafe {
        let base = result.sub(1);
        let n = *base as usize;
        for k in 0..n {
            libc::free((*result.add(k)).cast());
        }
        libc::free(base.cast());
    }
}

/// `sqlite3_changes`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_changes(db: *mut sqlite3) -> c_int {
    // SAFETY: null or a live handle, as the C API requires.
    unsafe { conn(db) }.map_or(0, |c| c.changes() as c_int)
}

/// `sqlite3_changes64`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_changes64(db: *mut sqlite3) -> sqlite3_int64 {
    // SAFETY: null or a live handle, as the C API requires.
    unsafe { conn(db) }.map_or(0, |c| c.changes())
}

/// `sqlite3_total_changes`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_total_changes(db: *mut sqlite3) -> c_int {
    // SAFETY: null or a live handle, as the C API requires.
    unsafe { conn(db) }.map_or(0, |c| c.total_changes() as c_int)
}

/// `sqlite3_total_changes64`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_total_changes64(db: *mut sqlite3) -> sqlite3_int64 {
    // SAFETY: null or a live handle, as the C API requires.
    unsafe { conn(db) }.map_or(0, |c| c.total_changes())
}

/// `sqlite3_last_insert_rowid`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_last_insert_rowid(db: *mut sqlite3) -> sqlite3_int64 {
    // SAFETY: null or a live handle, as the C API requires.
    unsafe { conn(db) }.map_or(0, |c| c.last_insert_rowid())
}

/// `sqlite3_get_autocommit`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_get_autocommit(db: *mut sqlite3) -> c_int {
    // SAFETY: null or a live handle, as the C API requires.
    unsafe { conn(db) }.map_or(0, |c| c_int::from(c.get_autocommit()))
}

/// `sqlite3_db_filename`: valid while the database stays attached.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_db_filename(
    db: *mut sqlite3,
    z_db_name: *const c_char,
) -> *const c_char {
    // SAFETY: null or a live handle, as the C API requires.
    let Some(i) = (unsafe { inner(db) }) else {
        return ptr::null();
    };
    // SAFETY: NUL-terminated, as the C API requires.
    let name = unsafe { cstr(z_db_name) }.unwrap_or(b"main").to_vec();
    let Some(c) = i.conn.as_ref() else {
        return ptr::null();
    };
    let Some(f) = c.db_filename(Some(&String::from_utf8_lossy(&name))) else {
        return ptr::null();
    };
    let slot = i.filenames.entry(name).or_default();
    if slot.len() != f.len() + 1 || slot[..f.len()] != f[..] {
        keep(slot, &f);
    }
    slot.as_ptr().cast()
}

/// `sqlite3_db_readonly`: 1 read-only, 0 read-write, -1 no such database.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_db_readonly(db: *mut sqlite3, z_db_name: *const c_char) -> c_int {
    // SAFETY: null or a live handle, as the C API requires.
    let Some(c) = (unsafe { conn(db) }) else {
        return -1;
    };
    // SAFETY: NUL-terminated, as the C API requires.
    let name = unsafe { cstr(z_db_name) }.map(|n| String::from_utf8_lossy(n).into_owned());
    c.db_readonly(name.as_deref())
}

/// `sqlite3_busy_timeout`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_busy_timeout(db: *mut sqlite3, ms: c_int) -> c_int {
    // SAFETY: null or a live handle, as the C API requires.
    match unsafe { conn(db) } {
        Some(c) => {
            c.set_busy_timeout(ms);
            SQLITE_OK
        }
        None => SQLITE_MISUSE,
    }
}

/// `sqlite3_busy_handler`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_busy_handler(
    db: *mut sqlite3,
    handler: Option<unsafe extern "C" fn(*mut c_void, c_int) -> c_int>,
    arg: *mut c_void,
) -> c_int {
    // SAFETY: null or a live handle, as the C API requires.
    let Some(c) = (unsafe { conn(db) }) else {
        return SQLITE_MISUSE;
    };
    let arg = SendPtr(arg);
    c.busy_handler(handler.map(|h| -> Box<port::hooks::BusyFn> {
        Box::new(move |n| {
            let a = arg;
            // SAFETY: the application's handler and its argument.
            unsafe { h(a.0, n) != 0 }
        })
    }));
    SQLITE_OK
}

/// `sqlite3_interrupt`: may be called from any thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_interrupt(db: *mut sqlite3) {
    if !db.is_null() {
        // SAFETY: a live handle; `interrupt` is outside the cell, so a
        // shared read is sound while another thread uses the connection.
        unsafe { (*db).interrupt.interrupt() };
    }
}

/// `sqlite3_is_interrupted`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_is_interrupted(db: *mut sqlite3) -> c_int {
    if db.is_null() {
        return 0;
    }
    // SAFETY: as in `sqlite3_interrupt`.
    c_int::from(unsafe { (*db).interrupt.is_interrupted() })
}

/// `sqlite3_commit_hook`: returns the previous hook's argument.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_commit_hook(
    db: *mut sqlite3,
    hook: Option<unsafe extern "C" fn(*mut c_void) -> c_int>,
    arg: *mut c_void,
) -> *mut c_void {
    // SAFETY: null or a live handle, as the C API requires.
    let Some(i) = (unsafe { inner(db) }) else {
        return ptr::null_mut();
    };
    let Some(c) = i.conn.as_mut() else {
        return ptr::null_mut();
    };
    let a = SendPtr(arg);
    c.commit_hook(hook.map(|h| -> Box<port::hooks::CommitFn> {
        Box::new(move |_| {
            let a = a;
            // SAFETY: the application's hook and its argument.
            unsafe { h(a.0) != 0 }
        })
    }));
    std::mem::replace(
        &mut i.commit_arg,
        if hook.is_some() { arg } else { ptr::null_mut() },
    )
}

/// `sqlite3_rollback_hook`: returns the previous hook's argument.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_rollback_hook(
    db: *mut sqlite3,
    hook: Option<unsafe extern "C" fn(*mut c_void)>,
    arg: *mut c_void,
) -> *mut c_void {
    // SAFETY: null or a live handle, as the C API requires.
    let Some(i) = (unsafe { inner(db) }) else {
        return ptr::null_mut();
    };
    let Some(c) = i.conn.as_mut() else {
        return ptr::null_mut();
    };
    let a = SendPtr(arg);
    c.rollback_hook(hook.map(|h| -> Box<port::hooks::RollbackFn> {
        Box::new(move |_| {
            let a = a;
            // SAFETY: the application's hook and its argument.
            unsafe { h(a.0) }
        })
    }));
    std::mem::replace(
        &mut i.rollback_arg,
        if hook.is_some() { arg } else { ptr::null_mut() },
    )
}

/// `sqlite3_update_hook`: returns the previous hook's argument.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_update_hook(
    db: *mut sqlite3,
    hook: Option<
        unsafe extern "C" fn(*mut c_void, c_int, *const c_char, *const c_char, sqlite3_int64),
    >,
    arg: *mut c_void,
) -> *mut c_void {
    // SAFETY: null or a live handle, as the C API requires.
    let Some(i) = (unsafe { inner(db) }) else {
        return ptr::null_mut();
    };
    let Some(c) = i.conn.as_mut() else {
        return ptr::null_mut();
    };
    let a = SendPtr(arg);
    c.update_hook(hook.map(|h| -> Box<port::hooks::UpdateFn> {
        Box::new(move |_, op, zdb, ztab, rowid| {
            let a = a;
            let mut d = zdb.as_bytes().to_vec();
            d.push(0);
            let mut t = ztab.as_bytes().to_vec();
            t.push(0);
            // SAFETY: the application's hook, given NUL-terminated names
            // that live until it returns.
            unsafe { h(a.0, op, d.as_ptr().cast(), t.as_ptr().cast(), rowid) }
        })
    }));
    std::mem::replace(
        &mut i.update_arg,
        if hook.is_some() { arg } else { ptr::null_mut() },
    )
}

/// `sqlite3_next_stmt`: the statement after `stmt` (the first if null)
/// among those of the connection not yet finalized.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_next_stmt(
    db: *mut sqlite3,
    stmt: *mut sqlite3_stmt,
) -> *mut sqlite3_stmt {
    // SAFETY: null or a live handle, as the C API requires.
    let Some(i) = (unsafe { inner(db) }) else {
        return ptr::null_mut();
    };
    if stmt.is_null() {
        return i.stmts.first().copied().unwrap_or(ptr::null_mut());
    }
    match i.stmts.iter().position(|&s| s == stmt) {
        Some(k) => i.stmts.get(k + 1).copied().unwrap_or(ptr::null_mut()),
        None => ptr::null_mut(),
    }
}
