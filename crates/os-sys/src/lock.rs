//! POSIX byte-range advisory locks.
//!
//! These are the locks `os_unix.c` takes with `fcntl(F_SETLK)`.  Two things
//! about them shape the VFS built on top:
//!
//! * They belong to the process, not to the file descriptor.  Two
//!   connections in the same process never conflict with each other, and
//!   closing *any* descriptor for the file drops *all* of the process's
//!   locks on it.  The VFS must therefore share one lock state per inode
//!   between connections and defer closing descriptors, as `os_unix.c`
//!   does with `unixInodeInfo`.
//! * `F_GETLK` reports locks held by other processes only.

use std::io;
use std::os::fd::{AsRawFd, BorrowedFd};

/// The kind of lock to take on a byte range.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockKind {
    /// Shared lock (`F_RDLCK`).  The file must be open for reading.
    Read,
    /// Exclusive lock (`F_WRLCK`).  The file must be open for writing.
    Write,
    /// Release the range (`F_UNLCK`).
    Unlock,
}

impl LockKind {
    fn to_c(self) -> libc::c_short {
        (match self {
            LockKind::Read => libc::F_RDLCK,
            LockKind::Write => libc::F_WRLCK,
            LockKind::Unlock => libc::F_UNLCK,
        }) as libc::c_short
    }
}

/// A lock held by another process, as reported by [`get_lock`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Conflict {
    /// [`LockKind::Read`] or [`LockKind::Write`].
    pub kind: LockKind,
    /// Process holding the lock.
    pub pid: i32,
    /// First byte of the conflicting lock.
    pub start: u64,
    /// Length of the conflicting lock; 0 means "to end of file and beyond".
    pub len: u64,
}

fn flock(kind: LockKind, start: u64, len: u64) -> io::Result<libc::flock> {
    let start =
        libc::off_t::try_from(start).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    let len =
        libc::off_t::try_from(len).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    // SAFETY: flock is a plain C struct of integers; all-zero is a valid value.
    let mut fl: libc::flock = unsafe { std::mem::zeroed() };
    fl.l_type = kind.to_c();
    fl.l_whence = libc::SEEK_SET as libc::c_short;
    fl.l_start = start;
    fl.l_len = len;
    Ok(fl)
}

fn fcntl_lock(fd: BorrowedFd<'_>, cmd: libc::c_int, fl: &mut libc::flock) -> io::Result<()> {
    loop {
        // SAFETY: `fd` is a valid open descriptor for the lifetime of the
        // borrow, and `fl` points to a properly initialized flock struct that
        // outlives the call.  F_SETLK/F_SETLKW/F_GETLK read (and for F_GETLK
        // write) only that struct.
        let rc = unsafe { libc::fcntl(fd.as_raw_fd(), cmd, fl as *mut libc::flock) };
        if rc != -1 {
            return Ok(());
        }
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::Interrupted {
            return Err(err);
        }
    }
}

fn is_busy(e: &io::Error) -> bool {
    matches!(e.raw_os_error(), Some(c) if c == libc::EAGAIN || c == libc::EACCES)
}

/// Take, change or release a lock on bytes `start..start+len` without
/// waiting (`F_SETLK`).  A `len` of 0 means "to the end of the file and
/// beyond".
///
/// Returns `Ok(true)` on success and `Ok(false)` if another process holds a
/// conflicting lock (`SQLITE_BUSY` territory).  Other failures, such as
/// `EBADF` for a write lock on a read-only descriptor, are errors.
pub fn set_lock(fd: BorrowedFd<'_>, kind: LockKind, start: u64, len: u64) -> io::Result<bool> {
    let mut fl = flock(kind, start, len)?;
    match fcntl_lock(fd, libc::F_SETLK, &mut fl) {
        Ok(()) => Ok(true),
        Err(e) if is_busy(&e) => Ok(false),
        Err(e) => Err(e),
    }
}

/// Like [`set_lock`] but waits until the lock can be taken (`F_SETLKW`).
/// Used by builds with `SQLITE_ENABLE_SETLK_TIMEOUT`.  Can fail with
/// `EDEADLK` if waiting would deadlock.
pub fn set_lock_wait(fd: BorrowedFd<'_>, kind: LockKind, start: u64, len: u64) -> io::Result<()> {
    let mut fl = flock(kind, start, len)?;
    fcntl_lock(fd, libc::F_SETLKW, &mut fl)
}

/// Would a `kind` lock on the range conflict with a lock held by another
/// process (`F_GETLK`)?  Returns the first conflicting lock, if any.  Locks
/// held by this process are never reported.
pub fn get_lock(
    fd: BorrowedFd<'_>,
    kind: LockKind,
    start: u64,
    len: u64,
) -> io::Result<Option<Conflict>> {
    assert!(kind != LockKind::Unlock, "get_lock needs Read or Write");
    let mut fl = flock(kind, start, len)?;
    fcntl_lock(fd, libc::F_GETLK, &mut fl)?;
    if fl.l_type == libc::F_UNLCK as libc::c_short {
        return Ok(None);
    }
    Ok(Some(Conflict {
        kind: if fl.l_type == libc::F_WRLCK as libc::c_short {
            LockKind::Write
        } else {
            LockKind::Read
        },
        pid: fl.l_pid,
        start: u64::try_from(fl.l_start).unwrap_or(0),
        len: u64::try_from(fl.l_len).unwrap_or(0),
    }))
}
