//! The operating-system calls that the SQLite port cannot make in safe Rust.
//!
//! This is the only crate in the workspace allowed to use `unsafe`.  It is
//! kept small, and every unsafe block carries a `// SAFETY:` comment
//! (enforced by clippy).  It provides:
//!
//! * [`lock`]: POSIX byte-range advisory locks (`fcntl` `F_SETLK`,
//!   `F_SETLKW`, `F_GETLK`).  SQLite coordinates processes by locking
//!   particular bytes of the database file and of the `-shm` file, so these
//!   must be real byte-range locks on the same offsets C SQLite uses, or
//!   the two would not see each other's locks.
//! * [`shm`]: shared memory mappings of a file (`mmap` with `MAP_SHARED`),
//!   for the WAL index.  The memory is accessed only through atomic loads
//!   and stores, because other processes write to it concurrently.
//! * [`sync`]: `fsync`/`fdatasync`/`F_FULLFSYNC`, as `full_fsync()` in
//!   `os_unix.c` chooses between them.
//! * [`page_size`]: the system page size.
//! * [`fs`]: `access()`, the `O_NOFOLLOW` open flag, and the `errno`
//!   values the VFS maps to SQLite result codes.
//! * [`math`]: libm's `acosh`, `asinh` and `atanh`, for the math SQL
//!   functions.
//! * [`time`]: `localtime_r`, for the date functions' `localtime` and
//!   `utc` modifiers.
//!
//! Everything here is safe to call.  The rest of the port uses this crate
//! instead of `unsafe`.
//!
//! On Windows, `win` wraps the Win32 calls of `os_win.c` instead
//! (`CreateFileW`, `LockFileEx`, `CreateFileMappingW`, ...); the VFS logic
//! that uses them lives in the main crate, where it is tested against a
//! simulated Win32 API on every platform.

#![cfg_attr(not(unix), allow(unused))]

#[cfg(unix)]
pub mod fs;
#[cfg(unix)]
pub mod lock;
pub mod math;
pub mod shared_mem;
#[cfg(unix)]
pub mod shm;
#[cfg(unix)]
pub mod sync;
pub mod time;
#[cfg(any(windows, feature = "win-check"))]
pub mod win;

/// Byte offsets of the database-file locks, from `os.h`.
///
/// These must not change: they are what lets separate processes, C or
/// Rust, see each other's locks.
pub mod lock_bytes {
    /// `PENDING_BYTE` (the 1 GiB mark).  The page that holds it is never
    /// used for data.
    pub const PENDING_BYTE: u64 = 0x4000_0000;
    /// `RESERVED_BYTE`
    pub const RESERVED_BYTE: u64 = PENDING_BYTE + 1;
    /// `SHARED_FIRST`: start of the range for shared locks.
    pub const SHARED_FIRST: u64 = PENDING_BYTE + 2;
    /// `SHARED_SIZE`: length of the range for shared locks.
    pub const SHARED_SIZE: u64 = 510;

    /// `SQLITE_SHM_NLOCK`: number of WAL-index locks.
    pub const SHM_NLOCK: u64 = 8;
    /// `UNIX_SHM_BASE`: offset of the first WAL-index lock byte in `-shm`.
    pub const UNIX_SHM_BASE: u64 = (22 + SHM_NLOCK) * 4;
    /// `UNIX_SHM_DMS`: the "dead man switch" byte in `-shm`.
    pub const UNIX_SHM_DMS: u64 = UNIX_SHM_BASE + SHM_NLOCK;
}

/// The system page size (`osGetpagesize()` / `sysconf(_SC_PAGESIZE)`).
#[cfg(unix)]
pub fn page_size() -> usize {
    // SAFETY: sysconf has no preconditions and only reads system settings.
    let n = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    usize::try_from(n).ok().filter(|&n| n > 0).unwrap_or(4096)
}

#[cfg(all(test, unix))]
mod tests {
    #[test]
    fn page_size_is_power_of_two() {
        let p = super::page_size();
        assert!(p >= 4096 && p.is_power_of_two(), "{p}");
    }
}
