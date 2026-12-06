//! Flushing file data to stable storage, as `full_fsync()` in `os_unix.c`.

use std::io;
use std::os::fd::{AsRawFd, BorrowedFd};

fn retry(mut f: impl FnMut() -> libc::c_int) -> io::Result<()> {
    loop {
        if f() != -1 {
            return Ok(());
        }
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::Interrupted {
            return Err(e);
        }
    }
}

/// `full_fsync(fd, fullSync, dataOnly)`, with the same choice of system
/// call as C:
///
/// * macOS and iOS: with `full_sync` (`PRAGMA fullfsync`),
///   `fcntl(F_FULLFSYNC)`, which also flushes the drive's write cache,
///   falling back to `fsync` if the file system does not support it.
///   Otherwise `fsync` (C avoids `fdatasync` on Apple systems because of an
///   HFS+ bug with file sizes).
/// * Linux and Android: `fdatasync`, which there also flushes a changed file
///   size.
/// * Other Unix systems: `fsync`.
///
/// `data_only` is accepted for parity with C, which ignores it too.
pub fn full_fsync(fd: BorrowedFd<'_>, full_sync: bool, data_only: bool) -> io::Result<()> {
    let raw = fd.as_raw_fd();
    let _ = (full_sync, data_only);
    #[cfg(target_vendor = "apple")]
    if full_sync {
        // SAFETY: `raw` is valid for the borrow; F_FULLFSYNC takes no
        // pointer argument.
        if retry(|| unsafe { libc::fcntl(raw, libc::F_FULLFSYNC, 0) }).is_ok() {
            return Ok(());
        }
    }
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        // SAFETY: `raw` is a valid descriptor for the borrow.
        retry(|| unsafe { libc::fdatasync(raw) })
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        // SAFETY: `raw` is a valid descriptor for the borrow.
        retry(|| unsafe { libc::fsync(raw) })
    }
}
