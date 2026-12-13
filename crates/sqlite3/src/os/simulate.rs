//! Simulated I/O errors: `SimulateIOError`, `SimulateDiskfullError` and
//! `SimulateIOErrorBenign` of `os_common.h`, which C compiles in only for
//! testing (`SQLITE_TEST`) and the TCL tests drive through the variables
//! `sqlite_io_error_pending`, `sqlite_io_error_hit`, ... (`test2.c`).
//!
//! Here they exist with the `simulate-io-errors` feature (the TCL test
//! server turns it on); without it every check is false and costs nothing.
//! The counters are process-wide, as C's globals are, and the Unix VFS
//! checks them at the same places as `os_unix.c`.

use std::sync::atomic::{AtomicI32, Ordering};

/// `sqlite3_io_error_hit`: I/O errors simulated so far.
pub static IO_ERROR_HIT: AtomicI32 = AtomicI32::new(0);
/// `sqlite3_io_error_hardhit`: those not marked benign.
pub static IO_ERROR_HARDHIT: AtomicI32 = AtomicI32::new(0);
/// `sqlite3_io_error_pending`: counts down to the first error (it fails
/// the check that sees 1).
pub static IO_ERROR_PENDING: AtomicI32 = AtomicI32::new(0);
/// `sqlite3_io_error_persist`: once one error is hit, every check fails.
pub static IO_ERROR_PERSIST: AtomicI32 = AtomicI32::new(0);
/// `sqlite3_io_error_benign`: errors now are benign.
pub static IO_ERROR_BENIGN: AtomicI32 = AtomicI32::new(0);
/// `sqlite3_diskfull_pending`: counts down to a simulated full disk.
pub static DISKFULL_PENDING: AtomicI32 = AtomicI32::new(0);
/// `sqlite3_diskfull`: a full disk was simulated.
pub static DISKFULL: AtomicI32 = AtomicI32::new(0);

/// `saved_cnt` of `disable_simulated_io_errors`.
static SAVED: AtomicI32 = AtomicI32::new(0);

/// Set every counter back to 0, as in a new process.
pub fn reset() {
    for v in [
        &IO_ERROR_HIT,
        &IO_ERROR_HARDHIT,
        &IO_ERROR_PENDING,
        &IO_ERROR_PERSIST,
        &IO_ERROR_BENIGN,
        &DISKFULL_PENDING,
        &DISKFULL,
        &SAVED,
    ] {
        v.store(0, Ordering::Relaxed);
    }
}

/// `local_ioerr`
fn local_ioerr() {
    IO_ERROR_HIT.fetch_add(1, Ordering::Relaxed);
    if IO_ERROR_BENIGN.load(Ordering::Relaxed) == 0 {
        IO_ERROR_HARDHIT.fetch_add(1, Ordering::Relaxed);
    }
}

/// `SimulateIOError`: whether this I/O operation is to fail.
#[inline]
pub fn io_error() -> bool {
    if !cfg!(feature = "simulate-io-errors") {
        return false;
    }
    let persist =
        IO_ERROR_PERSIST.load(Ordering::Relaxed) != 0 && IO_ERROR_HIT.load(Ordering::Relaxed) != 0;
    // (`persist && hit || pending-- == 1`: no countdown once persisting.)
    if persist || IO_ERROR_PENDING.fetch_sub(1, Ordering::Relaxed) == 1 {
        local_ioerr();
        return true;
    }
    false
}

/// `SimulateDiskfullError`: whether this write is to find the disk full.
#[inline]
pub fn diskfull_error() -> bool {
    if !cfg!(feature = "simulate-io-errors") {
        return false;
    }
    match DISKFULL_PENDING.load(Ordering::Relaxed) {
        0 => false,
        1 => {
            local_ioerr();
            DISKFULL.store(1, Ordering::Relaxed);
            IO_ERROR_HIT.store(1, Ordering::Relaxed);
            true
        }
        _ => {
            DISKFULL_PENDING.fetch_sub(1, Ordering::Relaxed);
            false
        }
    }
}

/// `SimulateIOErrorBenign`
#[inline]
pub fn set_benign(on: bool) {
    if cfg!(feature = "simulate-io-errors") {
        IO_ERROR_BENIGN.store(i32::from(on), Ordering::Relaxed);
    }
}

/// `disable_simulated_io_errors` (while a pager closes).
#[inline]
pub fn disable() {
    if cfg!(feature = "simulate-io-errors") {
        SAVED.store(IO_ERROR_PENDING.load(Ordering::Relaxed), Ordering::Relaxed);
        IO_ERROR_PENDING.store(-1, Ordering::Relaxed);
    }
}

/// `enable_simulated_io_errors`
#[inline]
pub fn enable() {
    if cfg!(feature = "simulate-io-errors") {
        IO_ERROR_PENDING.store(SAVED.load(Ordering::Relaxed), Ordering::Relaxed);
    }
}
