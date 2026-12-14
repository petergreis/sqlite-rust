//! File-system odds and ends that `std` does not expose: `access(2)`, the
//! `O_NOFOLLOW` open flag, and the `errno` values `os_unix.c` inspects.

use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

/// `O_NOFOLLOW`, for `OpenOptionsExt::custom_flags`: refuse to open a
/// symbolic link.
pub const O_NOFOLLOW: i32 = libc::O_NOFOLLOW;

/// `O_EXCL`, for use with [`O_TMPFILE`] (with `O_CREAT`, use
/// `OpenOptions::create_new` instead).
pub const O_EXCL: i32 = libc::O_EXCL;

/// `O_TMPFILE` (Linux): create an unnamed temporary file in a directory.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub const O_TMPFILE: i32 = libc::O_TMPFILE;

/// `errno` values that `os_unix.c` maps to particular SQLite result codes.
#[allow(missing_docs)]
pub mod errno {
    pub const EACCES: i32 = libc::EACCES;
    pub const EAGAIN: i32 = libc::EAGAIN;
    pub const ETIMEDOUT: i32 = libc::ETIMEDOUT;
    pub const EBUSY: i32 = libc::EBUSY;
    pub const EINTR: i32 = libc::EINTR;
    pub const ENOLCK: i32 = libc::ENOLCK;
    pub const EPERM: i32 = libc::EPERM;
    pub const ERANGE: i32 = libc::ERANGE;
    pub const EIO: i32 = libc::EIO;
    pub const ENXIO: i32 = libc::ENXIO;
    pub const ENOSPC: i32 = libc::ENOSPC;
    pub const EISDIR: i32 = libc::EISDIR;
    pub const ENOENT: i32 = libc::ENOENT;
    pub const EBADF: i32 = libc::EBADF;
    /// `EDEVERR` (Apple only): a device error.
    #[cfg(target_vendor = "apple")]
    pub const EDEVERR: i32 = libc::EDEVERR;
}

/// Which permissions [`access`] checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    /// `F_OK`: the path exists.
    Exists,
    /// `R_OK|W_OK`: readable and writable.
    ReadWrite,
    /// `W_OK|X_OK` (mode 03): a directory one can create files in, as
    /// `unixTempFileDir` checks.
    WriteExecute,
}

/// `access(path, mode) == 0`.  Unlike opening the file, this checks the
/// *real* user's permissions, as SQLite's `xAccess` does.  A path containing
/// a NUL byte is reported as inaccessible.
pub fn access(path: &Path, mode: Access) -> bool {
    let Ok(c) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    let m = match mode {
        Access::Exists => libc::F_OK,
        Access::ReadWrite => libc::R_OK | libc::W_OK,
        Access::WriteExecute => libc::W_OK | libc::X_OK,
    };
    // SAFETY: `c` is a valid NUL-terminated string that outlives the call;
    // access() only reads it.
    unsafe { libc::access(c.as_ptr(), m) == 0 }
}

/// The names in a directory in `readdir(3)` order, `.` and `..`
/// included (which `std::fs::read_dir` leaves out).
pub fn read_dir_raw(path: &Path) -> std::io::Result<Vec<Vec<u8>>> {
    let c = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
    // SAFETY: `c` is a valid NUL-terminated string that outlives the call.
    let dir = unsafe { libc::opendir(c.as_ptr()) };
    if dir.is_null() {
        return Err(std::io::Error::last_os_error());
    }
    let mut out = Vec::new();
    loop {
        // SAFETY: `dir` is an open directory stream from opendir() above,
        // not yet closed.
        let ent = unsafe { libc::readdir(dir) };
        if ent.is_null() {
            break;
        }
        // SAFETY: readdir() returned a valid, non-null entry, valid until
        // the next readdir() on `dir`.
        let d_name = unsafe { (*ent).d_name.as_ptr() };
        // SAFETY: d_name is a NUL-terminated string in that entry.
        let name = unsafe { std::ffi::CStr::from_ptr(d_name) };
        out.push(name.to_bytes().to_vec());
    }
    // SAFETY: `dir` is open and is not used again.
    unsafe { libc::closedir(dir) };
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn access_basics() {
        let dir = std::env::temp_dir();
        assert!(access(&dir, Access::Exists));
        assert!(access(&dir, Access::WriteExecute));
        assert!(!access(Path::new("/definitely/not/here"), Access::Exists));
        assert!(!access(Path::new("a\0b"), Access::Exists));
    }
}
