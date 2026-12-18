//! Online backup: `sqlite3_backup_*`.

use std::ffi::{c_char, c_int};
use std::ptr;

use port::backup::Backup;

use crate::{SQLITE_MISUSE, SQLITE_OK, conn, cstr, guard, inner, sqlite3};

/// A backup in progress (`sqlite3_backup*`).
pub struct sqlite3_backup {
    b: Option<Backup>,
    dest: *mut sqlite3,
    src: *mut sqlite3,
}

/// `sqlite3_backup_init`: null on error, which is left in `dest`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_backup_init(
    dest: *mut sqlite3,
    dest_name: *const c_char,
    src: *mut sqlite3,
    src_name: *const c_char,
) -> *mut sqlite3_backup {
    if dest.is_null() || src.is_null() || dest == src {
        // SAFETY: null or a live handle, as the C API requires.
        if let Some(c) = unsafe { conn(dest) } {
            c.error_with_msg(
                port::error::ErrorCode::ERROR,
                "source and destination must be distinct",
            );
        }
        return ptr::null_mut();
    }
    // SAFETY: two distinct live handles, as the C API requires.
    let (Some(d), Some(s)) = (unsafe { conn(dest) }, unsafe { conn(src) }) else {
        return ptr::null_mut();
    };
    // SAFETY: NUL-terminated, as the C API requires.
    let (dn, sn) = unsafe { (cstr(dest_name), cstr(src_name)) };
    let dn = String::from_utf8_lossy(dn.unwrap_or(b"main")).into_owned();
    let sn = String::from_utf8_lossy(sn.unwrap_or(b"main")).into_owned();
    let Some(b) = guard(None, || Backup::init(d, &dn, s, &sn)) else {
        return ptr::null_mut();
    };
    for h in [dest, src] {
        // SAFETY: live handles (checked above).
        if let Some(i) = unsafe { inner(h) } {
            i.n_backup += 1;
        }
    }
    Box::into_raw(Box::new(sqlite3_backup {
        b: Some(b),
        dest,
        src,
    }))
}

/// `sqlite3_backup_step`: copy up to `n` pages (all if negative).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_backup_step(p: *mut sqlite3_backup, n: c_int) -> c_int {
    if p.is_null() {
        return SQLITE_MISUSE;
    }
    // SAFETY: a live backup, as the C API requires.
    let h = unsafe { &mut *p };
    // SAFETY: the backup's connections stay open while it exists.
    let (Some(d), Some(s)) = (unsafe { conn(h.dest) }, unsafe { conn(h.src) }) else {
        return SQLITE_MISUSE;
    };
    match h.b.as_mut() {
        Some(b) => guard(crate::SQLITE_INTERNAL, || b.step(d, s, n).0),
        None => SQLITE_MISUSE,
    }
}

/// `sqlite3_backup_finish`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_backup_finish(p: *mut sqlite3_backup) -> c_int {
    if p.is_null() {
        return SQLITE_OK;
    }
    // SAFETY: a live backup, as the C API requires; not used again.
    let mut h = unsafe { Box::from_raw(p) };
    // SAFETY: the backup's connections stay open while it exists.
    let rc = match (h.b.take(), unsafe { conn(h.dest) }, unsafe { conn(h.src) }) {
        (Some(b), Some(d), Some(s)) => guard(crate::SQLITE_INTERNAL, || b.finish(d, s).0),
        _ => SQLITE_OK,
    };
    for db in [h.dest, h.src] {
        // SAFETY: as above.
        if let Some(i) = unsafe { inner(db) } {
            i.n_backup = i.n_backup.saturating_sub(1);
        }
        // SAFETY: as above.
        unsafe { crate::db::close_if_unused(db) };
    }
    rc
}

/// `sqlite3_backup_remaining`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_backup_remaining(p: *mut sqlite3_backup) -> c_int {
    if p.is_null() {
        return 0;
    }
    // SAFETY: a live backup, as the C API requires.
    unsafe { &*p }.b.as_ref().map_or(0, Backup::remaining)
}

/// `sqlite3_backup_pagecount`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_backup_pagecount(p: *mut sqlite3_backup) -> c_int {
    if p.is_null() {
        return 0;
    }
    // SAFETY: a live backup, as the C API requires.
    unsafe { &*p }.b.as_ref().map_or(0, Backup::pagecount)
}
