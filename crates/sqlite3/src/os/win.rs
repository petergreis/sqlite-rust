//! The Windows VFS: port of `os_win.c`.
//!
//! Four VFSes are registered on Windows, as in C:
//!
//! * `"win32"` (the default): `LockFileEx` locking, paths up to
//!   `MAX_PATH` (260) characters.
//! * `"win32-longpath"`: the same with paths up to 32 767 characters.
//! * `"win32-none"`, `"win32-longpath-none"`: no locking.
//!
//! # Structure
//!
//! The VFS logic (the lock state machine, the anti-virus retry loop, the
//! WAL-index protocol, temporary names, path handling) is written against
//! the [`WinApi`] trait, which has one method per Win32 call `os_win.c`
//! makes.  On Windows, `SysApi` implements it with the real calls (in
//! `sqlite3-os-sys`).  Everywhere, the unit tests implement it with a
//! simulated Windows file system that follows the Win32 rules SQLite
//! depends on (per-handle mandatory byte-range locks, share modes,
//! delete-on-close, no truncation of a mapped file), so the logic is
//! tested on every platform.
//!
//! A [`WinOs`] is one process's view: the handle to the API, the list of
//! open WAL-index files (`winShmNodeList`) and the retry settings
//! (`winIoerrRetry`, `winIoerrRetryDelay`).  The real VFSes share one
//! static `WinOs`; the tests create two to act as two processes.
//!
//! # Differences from C
//!
//! * Memory-mapped I/O (`mmap_size`) is as in C, a read-only view of the
//!   start of the file (`winMapfile`), except that a fetched page is a
//!   copy of the mapped bytes, as on Unix.
//! * `SQLITE_FCNTL_WIN32_GET_HANDLE` and `_SET_HANDLE` are not offered
//!   (a raw handle cannot cross the safe API).  `SQLITE_FCNTL_WIN32_AV_RETRY`
//!   is [`FileControl::Other`] with opcode 9 and the two integers packed
//!   in the argument (retry count in the low 32 bits, delay in the high).
//! * Only the Unicode (`...W`) calls are used: the ANSI paths for Windows
//!   9x, WinCE, WinRT and Cygwin are not ported.
//! * `xGetLastError` returns the error number without the message.
//! * `xOpen` returns the caller's flags with `READWRITE`/`READONLY`
//!   adjusted, where C returns only the one flag (callers look at only
//!   those two bits).

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use super::simulate;
use super::{
    AccessCheck, DEFAULT_SECTOR_SIZE, FileControl, FileName, IoCap, LockLevel, OpenFlags,
    SHM_NLOCK, ShmLockOp, ShmMapped, ShmRegion, SyncFlags, TEMP_FILE_PREFIX, Vfs, VfsFile,
};
use crate::error::{ErrorCode, Result};
use sqlite3_os_sys::lock_bytes::{PENDING_BYTE, RESERVED_BYTE, SHARED_FIRST, SHARED_SIZE};

// ---------------------------------------------------------------------------
// Win32 constants
// ---------------------------------------------------------------------------

/// Win32 error codes and flags used by `os_win.c`.
pub mod consts {
    #![allow(missing_docs)]
    pub const NO_ERROR: u32 = 0;
    pub const ERROR_FILE_NOT_FOUND: u32 = 2;
    pub const ERROR_PATH_NOT_FOUND: u32 = 3;
    pub const ERROR_ACCESS_DENIED: u32 = 5;
    pub const ERROR_INVALID_HANDLE: u32 = 6;
    pub const ERROR_NOT_ENOUGH_MEMORY: u32 = 8;
    pub const ERROR_SHARING_VIOLATION: u32 = 32;
    pub const ERROR_LOCK_VIOLATION: u32 = 33;
    pub const ERROR_HANDLE_EOF: u32 = 38;
    pub const ERROR_HANDLE_DISK_FULL: u32 = 39;
    pub const ERROR_DEV_NOT_EXIST: u32 = 55;
    pub const ERROR_NETNAME_DELETED: u32 = 64;
    pub const ERROR_FILE_EXISTS: u32 = 80;
    pub const ERROR_INVALID_PARAMETER: u32 = 87;
    pub const ERROR_DISK_FULL: u32 = 112;
    pub const ERROR_SEM_TIMEOUT: u32 = 121;
    pub const ERROR_NOT_LOCKED: u32 = 158;
    pub const ERROR_ALREADY_EXISTS: u32 = 183;
    pub const ERROR_USER_MAPPED_FILE: u32 = 1224;
    pub const ERROR_NETWORK_UNREACHABLE: u32 = 1231;

    pub const GENERIC_READ: u32 = 0x8000_0000;
    pub const GENERIC_WRITE: u32 = 0x4000_0000;

    pub const FILE_SHARE_READ: u32 = 1;
    pub const FILE_SHARE_WRITE: u32 = 2;
    pub const FILE_SHARE_DELETE: u32 = 4;

    pub const CREATE_NEW: u32 = 1;
    pub const OPEN_EXISTING: u32 = 3;
    pub const OPEN_ALWAYS: u32 = 4;

    pub const FILE_ATTRIBUTE_READONLY: u32 = 0x1;
    pub const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
    pub const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
    pub const FILE_ATTRIBUTE_NORMAL: u32 = 0x80;
    pub const FILE_ATTRIBUTE_TEMPORARY: u32 = 0x100;
    pub const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;

    /// `MAX_PATH`
    pub const MAX_PATH: usize = 260;
    /// `UNICODE_STRING_MAX_CHARS`
    pub const UNICODE_STRING_MAX_CHARS: usize = 32767;
}
use consts::*;

/// `SQLITE_WIN32_MAX_PATH_BYTES`: `mxPathname` of `"win32"`.
pub const WIN32_MAX_PATH_BYTES: usize = MAX_PATH * 4;
/// `SQLITE_WINNT_MAX_PATH_BYTES`: `mxPathname` of `"win32-longpath"`.
pub const WINNT_MAX_PATH_BYTES: usize = 2 * UNICODE_STRING_MAX_CHARS;
/// `SQLITE_WIN32_IOERR_RETRY`
pub const IOERR_RETRY: i32 = 10;
/// `SQLITE_WIN32_IOERR_RETRY_DELAY` (milliseconds)
pub const IOERR_RETRY_DELAY: i32 = 25;
/// `MX_CLOSE_ATTEMPT`
const MX_CLOSE_ATTEMPT: usize = 3;
/// `SQLITE_POWERSAFE_OVERWRITE`
const POWERSAFE_OVERWRITE_DEFAULT: bool = true;
/// `WIN_SHM_BASE`: offset of the first WAL-index lock byte in `-shm`.
const WIN_SHM_BASE: u64 = (22 + SHM_NLOCK as u64) * 4;
/// `WIN_SHM_DMS`: the "dead man switch" byte.
const WIN_SHM_DMS: u64 = WIN_SHM_BASE + SHM_NLOCK as u64;
/// `winFiletimeEpoch`: the Julian day of 1601-01-01, in milliseconds.
const FILETIME_EPOCH_JD_MS: i64 = 23_058_135 * 8_640_000;

// winFile.ctrlFlags
const RDONLY: u8 = 0x02;
const PERSIST_WAL: u8 = 0x04;
const PSOW: u8 = 0x10;

// ---------------------------------------------------------------------------
// The Win32 interface
// ---------------------------------------------------------------------------

/// A Win32 error code (`GetLastError()`).
pub type WinError = u32;
/// The result of a Win32 call.
pub type WinResult<T> = std::result::Result<T, WinError>;

/// The arguments of a `CreateFileW` call (the security attributes and the
/// template are always null).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CreateFile {
    /// `GENERIC_READ`, plus `GENERIC_WRITE` for read/write.
    pub desired_access: u32,
    /// `FILE_SHARE_*`
    pub share_mode: u32,
    /// `CREATE_NEW`, `OPEN_ALWAYS` or `OPEN_EXISTING`.
    pub disposition: u32,
    /// `FILE_ATTRIBUTE_*` and `FILE_FLAG_*`
    pub flags_and_attributes: u32,
}

/// The Win32 calls `os_win.c` makes (its `aSyscall[]` table).  Paths are
/// UTF-16 without a terminating NUL.  Failures are the `GetLastError()`
/// code.
pub trait WinApi: Send + Sync + 'static {
    /// A `HANDLE`.  Closed only by [`WinApi::close_handle`].
    type Handle: Copy + Send + Sync + std::fmt::Debug + 'static;

    /// `CreateFileW`
    fn create_file(&self, path: &[u16], args: CreateFile) -> WinResult<Self::Handle>;
    /// `CloseHandle`
    fn close_handle(&self, h: Self::Handle) -> WinResult<()>;
    /// `ReadFile` at `offset`: the number of bytes read.  At or past the
    /// end of the file, either `Ok` with a short count or
    /// `Err(ERROR_HANDLE_EOF)`.
    fn read_at(&self, h: Self::Handle, buf: &mut [u8], offset: u64) -> WinResult<usize>;
    /// `WriteFile` at `offset`: the number of bytes written.
    fn write_at(&self, h: Self::Handle, buf: &[u8], offset: u64) -> WinResult<usize>;
    /// `SetFilePointerEx` + `SetEndOfFile`.
    fn set_end_of_file(&self, h: Self::Handle, size: u64) -> WinResult<()>;
    /// `FlushFileBuffers`
    fn flush_file_buffers(&self, h: Self::Handle) -> WinResult<()>;
    /// `GetFileSizeEx`
    fn file_size(&self, h: Self::Handle) -> WinResult<u64>;
    /// `LockFileEx` with `LOCKFILE_FAIL_IMMEDIATELY`.
    fn lock_file(&self, h: Self::Handle, offset: u64, len: u64, exclusive: bool) -> WinResult<()>;
    /// `UnlockFileEx`
    fn unlock_file(&self, h: Self::Handle, offset: u64, len: u64) -> WinResult<()>;
    /// `GetFileAttributesExW`: the attributes and the size.
    fn file_attributes(&self, path: &[u16]) -> WinResult<(u32, u64)>;
    /// `DeleteFileW`
    fn delete_file(&self, path: &[u16]) -> WinResult<()>;
    /// `GetFullPathNameW`
    fn full_path_name(&self, path: &[u16]) -> WinResult<Vec<u16>>;
    /// `GetTempPathW` with a buffer of `max` units.
    fn temp_path(&self, max: usize) -> WinResult<Vec<u16>>;
    /// `GetDriveTypeW(root) == DRIVE_REMOTE`
    fn is_remote_drive(&self, root: &[u16]) -> bool;
    /// `CreateFileMappingW` + `MapViewOfFile`: `len` bytes of the file
    /// from `offset`.
    fn map_view(
        &self,
        h: Self::Handle,
        offset: u64,
        len: usize,
        writable: bool,
    ) -> WinResult<ShmRegion>;
    /// `Sleep`
    fn sleep(&self, ms: u32);
    /// `GetSystemTimeAsFileTime`
    fn system_time_as_file_time(&self) -> u64;
    /// `GetCurrentProcessId`
    fn process_id(&self) -> u32;
    /// `GetTickCount64`
    fn tick_count(&self) -> u64;
    /// `QueryPerformanceCounter`
    fn performance_counter(&self) -> u64;
    /// `FormatMessageW`
    fn format_message(&self, err: WinError) -> Option<String>;
    /// `GetLastError`
    fn last_error(&self) -> WinError;
}

// ---------------------------------------------------------------------------
// Strings
// ---------------------------------------------------------------------------

/// `winUtf8ToUnicode` (invalid UTF-8 becomes U+FFFD, as
/// `MultiByteToWideChar` does).
pub fn utf8_to_wide(s: &[u8]) -> Vec<u16> {
    String::from_utf8_lossy(s).encode_utf16().collect()
}

/// `winUnicodeToUtf8`
pub fn wide_to_utf8(w: &[u16]) -> Vec<u8> {
    String::from_utf16_lossy(w).into_bytes()
}

fn is_dir_sep(c: u8) -> bool {
    c == b'/' || c == b'\\'
}

/// `winIsDriveLetterAndColon`
fn is_drive_letter_and_colon(p: &[u8]) -> bool {
    p.len() >= 2 && p[0].is_ascii_alphabetic() && p[1] == b':'
}

/// `winIsLongPathPrefix`
fn is_long_path_prefix(p: &[u8]) -> bool {
    p.starts_with(b"\\\\?\\")
}

/// `winIsVerbatimPathname`
fn is_verbatim_pathname(p: &[u8]) -> bool {
    p.first().copied().is_some_and(is_dir_sep) || is_drive_letter_and_colon(p)
}

/// `winIsUNCPath` (without the test override).
fn is_unc_path(p: &[u8]) -> bool {
    if p.len() >= 2 && p[0] == b'\\' && p[1] == b'\\' {
        !(p.len() >= 7
            && p[2] == b'?'
            && p[3] == b'\\'
            && p[4].is_ascii_alphabetic()
            && p[5] == b':'
            && is_dir_sep(p[6]))
    } else {
        false
    }
}

// ---------------------------------------------------------------------------
// Process state
// ---------------------------------------------------------------------------

/// One process's state for the Windows VFS: the Win32 API, the WAL-index
/// files open in the process (`winShmNodeList`, under `winBigLock`), and
/// the anti-virus retry settings.
pub struct WinOs<A: WinApi> {
    api: A,
    shm_nodes: Mutex<Vec<Arc<ShmNode<A>>>>,
    retry: AtomicI32,
    retry_delay: AtomicI32,
    /// `sqlite3_win_test_unc_locking`: use UNC-style shared-memory locking
    /// for every file.
    test_unc_locking: AtomicBool,
}

impl<A: WinApi> std::fmt::Debug for WinOs<A> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WinOs").finish_non_exhaustive()
    }
}

impl<A: WinApi> WinOs<A> {
    /// A process using `api`.
    pub fn new(api: A) -> Self {
        WinOs {
            api,
            shm_nodes: Mutex::new(Vec::new()),
            retry: AtomicI32::new(IOERR_RETRY),
            retry_delay: AtomicI32::new(IOERR_RETRY_DELAY),
            test_unc_locking: AtomicBool::new(false),
        }
    }

    /// The Win32 API.
    pub fn api(&self) -> &A {
        &self.api
    }

    /// `sqlite3_win_test_unc_locking`
    pub fn set_test_unc_locking(&self, on: bool) {
        self.test_unc_locking.store(on, Ordering::Relaxed);
    }

    fn big_lock(&self) -> MutexGuard<'_, Vec<Arc<ShmNode<A>>>> {
        self.shm_nodes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// `winRetryIoerr`: should a failed call with error `e` be retried?
    /// Sleeps before saying yes.
    fn retry_ioerr(&self, n_retry: &mut i32, e: WinError) -> bool {
        if *n_retry >= self.retry.load(Ordering::Relaxed) {
            return false;
        }
        // winIoerrCanRetry1
        if matches!(
            e,
            ERROR_ACCESS_DENIED
                | ERROR_SHARING_VIOLATION
                | ERROR_LOCK_VIOLATION
                | ERROR_DEV_NOT_EXIST
                | ERROR_NETNAME_DELETED
                | ERROR_SEM_TIMEOUT
                | ERROR_NETWORK_UNREACHABLE
        ) {
            let delay = self.retry_delay.load(Ordering::Relaxed) * (1 + *n_retry);
            self.api.sleep(delay.max(0) as u32);
            *n_retry += 1;
            return true;
        }
        false
    }

    /// `winLogIoerr`
    fn log_ioerr(&self, n_retry: i32) {
        if n_retry > 0 && crate::log::is_enabled() {
            let delay = self.retry_delay.load(Ordering::Relaxed);
            let msg = format!(
                "delayed {}ms for lock/sharing conflict",
                delay * n_retry * (n_retry + 1) / 2
            );
            crate::log::log(ErrorCode::NOTICE, msg.as_bytes());
        }
    }

    /// `winLogErrorAtLine`: log an OS error and return `code`.
    fn log_error(&self, code: ErrorCode, err: WinError, func: &str, path: &[u8]) -> ErrorCode {
        if crate::log::is_enabled() {
            let text = self
                .api
                .format_message(err)
                .unwrap_or_else(|| format!("OsError 0x{err:x} ({err})"));
            let text = text.split(['\r', '\n']).next().unwrap_or("");
            let msg = format!(
                "os_win: ({err}) {func}({}) - {text}",
                String::from_utf8_lossy(path)
            );
            crate::log::log(code, msg.as_bytes());
        }
        code
    }

    /// `winIsDir`
    fn is_dir(&self, path: &[u16]) -> bool {
        let mut cnt = 0;
        loop {
            match self.api.file_attributes(path) {
                Ok((attr, _)) => return attr & FILE_ATTRIBUTE_DIRECTORY != 0,
                Err(e) => {
                    if !self.retry_ioerr(&mut cnt, e) {
                        return false;
                    }
                }
            }
        }
    }

    /// `winAccess`, with `no_retry` for the `NORETRY` flag.
    fn access(&self, path: &[u8], check: AccessCheck, no_retry: bool) -> Result<bool> {
        if simulate::io_error() {
            return Err(ErrorCode::IOERR_ACCESS);
        }
        let w = utf8_to_wide(path);
        let mut cnt = 0;
        let attr = loop {
            match self.api.file_attributes(&w) {
                Ok((attr, size)) => {
                    // An empty file "does not exist" for SQLITE_ACCESS_EXISTS.
                    break if check == AccessCheck::Exists && size == 0 {
                        None
                    } else {
                        Some(attr)
                    };
                }
                Err(e) => {
                    if !no_retry && self.retry_ioerr(&mut cnt, e) {
                        continue;
                    }
                    self.log_ioerr(cnt);
                    if e != ERROR_FILE_NOT_FOUND && e != ERROR_PATH_NOT_FOUND {
                        return Err(self.log_error(ErrorCode::IOERR_ACCESS, e, "winAccess", path));
                    }
                    break None;
                }
            }
        };
        Ok(match check {
            AccessCheck::Read | AccessCheck::Exists => attr.is_some(),
            AccessCheck::ReadWrite => attr.is_some_and(|a| a & FILE_ATTRIBUTE_READONLY == 0),
        })
    }

    /// `winGetTempname`: a fresh temporary file name (`max_pathname` is
    /// the VFS's `mxPathname`).
    fn get_tempname(&self, max_pathname: usize) -> Result<Vec<u8>> {
        const CHARS: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
        if simulate::io_error() {
            return Err(ErrorCode::IOERR);
        }
        let n_pre = TEMP_FILE_PREFIX.len();
        let n_max = max_pathname;
        let n_buf = n_max + 2;
        let n_dir = n_max.saturating_sub(n_pre + 15);
        let mut buf: Vec<u8>;
        if let Some(dir) = super::temp_directory() {
            // sqlite3_temp_directory (an empty one gives an empty buffer,
            // which fails below, as in C).
            if let Some(&last) = dir.last() {
                let n = dir.len() + usize::from(!is_dir_sep(last));
                if n > n_dir {
                    return Err(self.log_error(ErrorCode::ERROR, 0, "winGetTempname1", b""));
                }
            }
            buf = dir;
            buf.truncate(n_max.saturating_sub(1));
        } else {
            match self.api.temp_path(n_max) {
                Ok(w) => {
                    buf = wide_to_utf8(&w);
                    buf.truncate(n_max.saturating_sub(1));
                }
                Err(e) => {
                    return Err(self.log_error(
                        ErrorCode::IOERR_GETTEMPPATH,
                        e,
                        "winGetTempname2",
                        b"",
                    ));
                }
            }
        }
        // winMakeEndInDirSep(nDir+1, zBuf)
        match buf.last() {
            Some(&c) if is_dir_sep(c) => {}
            Some(_) if buf.len() + 1 < n_dir + 1 => buf.push(b'\\'),
            _ => return Err(self.log_error(ErrorCode::ERROR, 0, "winGetTempname4", b"")),
        }
        if buf.len() + n_pre + 17 > n_buf {
            return Err(self.log_error(ErrorCode::ERROR, 0, "winGetTempname5", b""));
        }
        buf.extend_from_slice(TEMP_FILE_PREFIX.as_bytes());
        let mut r = [0u8; 15];
        crate::random::randomness(&mut r);
        let mut pid = self.api.process_id();
        for b in r {
            let b = b.wrapping_add((pid & 0xff) as u8);
            pid >>= 8;
            buf.push(CHARS[usize::from(b) % CHARS.len()]);
        }
        Ok(buf)
    }
}

// ---------------------------------------------------------------------------
// Shared memory (the WAL index)
// ---------------------------------------------------------------------------

/// `winShmNode`: one `-shm` file open in this process, shared by every
/// connection to its database.
struct ShmNode<A: WinApi> {
    /// `zFilename`
    filename: Vec<u8>,
    /// `hSharedShm`: used for the DMS lock, truncation and mapping (and
    /// all locks if `use_shared_lock_handle`).
    shared: A::Handle,
    /// `bUseSharedLockHandle`: UNC paths and network drives lock through
    /// the one shared handle.
    use_shared_lock_handle: bool,
    st: Mutex<ShmNodeState>,
}

struct ShmNodeState {
    /// `isUnlocked`: the DMS lock is not held yet.
    unlocked: bool,
    /// `isReadonly`
    readonly: bool,
    /// `szRegion`
    sz_region: usize,
    /// `aRegion[]`
    regions: Vec<ShmRegion>,
    /// `lastErrno`
    last_errno: WinError,
    /// The lock masks of each connection (`pWinShmList`), by `id`:
    /// (shared, exclusive).
    masks: BTreeMap<u8, (u16, u16)>,
    /// `nextShmId`
    next_id: u8,
}

impl<A: WinApi> ShmNode<A> {
    fn state(&self) -> MutexGuard<'_, ShmNodeState> {
        self.st
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// `winShm`: a connection's link to a [`ShmNode`].
struct WinShm<A: WinApi> {
    node: Arc<ShmNode<A>>,
    id: u8,
    /// `hShm`: this connection's own handle, for its locks (none if the
    /// node locks through its shared handle).
    h_shm: Option<A::Handle>,
}

/// `winHandleOpen`: open a `-shm` file, falling back to read-only.
fn shm_handle_open<A: WinApi>(
    os: &WinOs<A>,
    name: &[u8],
    readonly: &mut bool,
) -> Result<A::Handle> {
    let w = utf8_to_wide(name);
    if os.is_dir(&w) {
        return Err(ErrorCode::CANTOPEN_ISDIR);
    }
    loop {
        let args = CreateFile {
            desired_access: GENERIC_READ | if *readonly { 0 } else { GENERIC_WRITE },
            share_mode: FILE_SHARE_READ | FILE_SHARE_WRITE,
            disposition: OPEN_ALWAYS,
            flags_and_attributes: FILE_ATTRIBUTE_NORMAL,
        };
        match os.api.create_file(&w, args) {
            Ok(h) => return Ok(h),
            Err(_) if !*readonly => *readonly = true,
            Err(_) => return Err(ErrorCode::CANTOPEN),
        }
    }
}

// ---------------------------------------------------------------------------
// The VFS
// ---------------------------------------------------------------------------

/// A Windows VFS (`winVfs`, `winLongPathVfs`, `winNolockVfs`,
/// `winLongPathNolockVfs`).
pub struct WinVfs<A: WinApi> {
    name: String,
    os: Arc<WinOs<A>>,
    max_pathname: usize,
    no_lock: bool,
}

impl<A: WinApi> std::fmt::Debug for WinVfs<A> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WinVfs")
            .field("name", &self.name)
            .field("max_pathname", &self.max_pathname)
            .field("no_lock", &self.no_lock)
            .finish()
    }
}

impl<A: WinApi> WinVfs<A> {
    /// A VFS called `name` in process `os`.  `long_path` selects
    /// `"win32-longpath"`'s path limit; `no_lock` the no-op locking.
    pub fn new(name: &str, os: Arc<WinOs<A>>, long_path: bool, no_lock: bool) -> Self {
        WinVfs {
            name: name.to_owned(),
            os,
            max_pathname: if long_path {
                WINNT_MAX_PATH_BYTES
            } else {
                WIN32_MAX_PATH_BYTES
            },
            no_lock,
        }
    }

    /// The four VFSes of `sqlite3_os_init`, default first.
    pub fn builtin(os: &Arc<WinOs<A>>) -> [Self; 4] {
        [
            WinVfs::new("win32", Arc::clone(os), false, false),
            WinVfs::new("win32-longpath", Arc::clone(os), true, false),
            WinVfs::new("win32-none", Arc::clone(os), false, true),
            WinVfs::new("win32-longpath-none", Arc::clone(os), true, true),
        ]
    }

    /// `winOpen` for `flags` (called again read-only on fallback).
    fn open_file(
        &self,
        name: Option<&FileName>,
        flags: OpenFlags,
    ) -> Result<(Box<dyn VfsFile>, OpenFlags)> {
        let os = &self.os;
        let e_type = flags.file_type();
        let is_exclusive = flags.contains(OpenFlags::EXCLUSIVE);
        let is_delete = flags.contains(OpenFlags::DELETEONCLOSE);
        let is_create = flags.contains(OpenFlags::CREATE);
        let is_readonly = flags.contains(OpenFlags::READONLY);
        let is_readwrite = flags.contains(OpenFlags::READWRITE);
        debug_assert!(is_readonly != is_readwrite);
        debug_assert!(!is_create || is_readwrite);
        debug_assert!(!is_exclusive || is_create);
        debug_assert!(!is_delete || is_create);

        let path: Vec<u8> = match name {
            Some(n) => n.path.clone(),
            None => {
                debug_assert!(is_delete);
                os.get_tempname(self.max_pathname)?
            }
        };
        let w = utf8_to_wide(&path);
        if os.is_dir(&w) {
            return Err(ErrorCode::CANTOPEN_ISDIR);
        }
        let exclusive_uri = name.is_some_and(|n| n.uri_boolean(b"exclusive", false));
        let args = CreateFile {
            desired_access: if is_readwrite {
                GENERIC_READ | GENERIC_WRITE
            } else {
                GENERIC_READ
            },
            share_mode: if exclusive_uri {
                0
            } else {
                FILE_SHARE_READ | FILE_SHARE_WRITE
            },
            disposition: if is_exclusive {
                CREATE_NEW
            } else if is_create {
                OPEN_ALWAYS
            } else {
                OPEN_EXISTING
            },
            flags_and_attributes: if is_delete {
                FILE_ATTRIBUTE_TEMPORARY | FILE_ATTRIBUTE_HIDDEN | FILE_FLAG_DELETE_ON_CLOSE
            } else {
                FILE_ATTRIBUTE_NORMAL
            },
        };
        let mut cnt = 0;
        let mut is_ro = false;
        let mut last_errno = 0;
        let mut handle = None;
        loop {
            match os.api.create_file(&w, args) {
                Ok(h) => {
                    handle = Some(h);
                    break;
                }
                Err(e) => {
                    last_errno = e;
                    if is_readwrite {
                        crate::malloc::begin_benign_malloc();
                        let r = os.access(&path, AccessCheck::Read, true);
                        crate::malloc::end_benign_malloc();
                        if r == Ok(true) {
                            is_ro = true;
                            break;
                        }
                    }
                    if !os.retry_ioerr(&mut cnt, e) {
                        break;
                    }
                }
            }
        }
        os.log_ioerr(cnt);
        let Some(h) = handle else {
            if is_readwrite && is_ro && !is_exclusive {
                let ro =
                    (flags | OpenFlags::READONLY) & !(OpenFlags::CREATE | OpenFlags::READWRITE);
                return self.open_file(name, ro);
            }
            os.log_error(ErrorCode::CANTOPEN, last_errno, "winOpen", &path);
            return Err(ErrorCode::CANTOPEN);
        };
        let mut ctrl = 0u8;
        if is_readonly {
            ctrl |= RDONLY;
        }
        if e_type == OpenFlags::MAIN_DB
            && name.map_or(POWERSAFE_OVERWRITE_DEFAULT, |n| {
                n.uri_boolean(b"psow", POWERSAFE_OVERWRITE_DEFAULT)
            })
        {
            ctrl |= PSOW;
        }
        let file = WinFile {
            os: Arc::clone(os),
            vfs_name: self.name.clone(),
            max_pathname: self.max_pathname,
            h: Some(h),
            no_lock: self.no_lock,
            level: LockLevel::None,
            ctrl,
            last_errno: NO_ERROR,
            shm: None,
            name: name.cloned().unwrap_or_else(|| FileName::new(path)),
            sz_chunk: 0,
            mmap_size_max: 0,
            mmap_size: 0,
            map: None,
            n_fetch_out: 0,
        };
        Ok((Box::new(file), flags))
    }
}

impl<A: WinApi> Vfs for WinVfs<A> {
    fn name(&self) -> &str {
        &self.name
    }

    fn max_pathname(&self) -> usize {
        self.max_pathname
    }

    /// `winOpen`
    fn open(
        &self,
        name: Option<&FileName>,
        flags: OpenFlags,
    ) -> Result<(Box<dyn VfsFile>, OpenFlags)> {
        self.open_file(name, flags)
    }

    /// `winDelete`
    fn delete(&self, path: &[u8], _dir_sync: bool) -> Result<()> {
        if simulate::io_error() {
            return Err(ErrorCode::IOERR_DELETE);
        }
        let os = &self.os;
        let w = utf8_to_wide(path);
        let mut cnt = 0;
        let mut last_errno = 0;
        let rc = loop {
            match os.api.file_attributes(&w) {
                Err(e) => {
                    last_errno = e;
                    break if e == ERROR_FILE_NOT_FOUND || e == ERROR_PATH_NOT_FOUND {
                        Err(ErrorCode::IOERR_DELETE_NOENT)
                    } else {
                        Err(ErrorCode::ERROR)
                    };
                }
                Ok((attr, _)) if attr & FILE_ATTRIBUTE_DIRECTORY != 0 => {
                    break Err(ErrorCode::ERROR);
                }
                Ok(_) => {}
            }
            match os.api.delete_file(&w) {
                Ok(()) => break Ok(()),
                Err(e) => {
                    last_errno = e;
                    if !os.retry_ioerr(&mut cnt, e) {
                        break Err(ErrorCode::ERROR);
                    }
                }
            }
        };
        match rc {
            Err(e) if e != ErrorCode::IOERR_DELETE_NOENT => {
                Err(os.log_error(ErrorCode::IOERR_DELETE, last_errno, "winDelete", path))
            }
            _ => {
                os.log_ioerr(cnt);
                rc
            }
        }
    }

    /// `winAccess`
    fn access(&self, path: &[u8], check: AccessCheck) -> Result<bool> {
        self.os.access(path, check, false)
    }

    /// `winFullPathname`
    fn full_pathname(&self, path: &[u8]) -> Result<(Vec<u8>, bool)> {
        let mut rel = path;
        // "/X:..." and "/\\?\..." drop the leading '/'.
        if rel.first() == Some(&b'/')
            && (is_drive_letter_and_colon(&rel[1..]) || is_long_path_prefix(&rel[1..]))
        {
            rel = &rel[1..];
        }
        if simulate::io_error() {
            return Err(ErrorCode::ERROR);
        }
        // The core passes a buffer of mxPathname+1 bytes; C copies at most
        // min(nFull, mxPathname)-1 bytes.
        let limit = self.max_pathname.saturating_sub(1);
        if let Some(dir) = super::data_directory() {
            if !is_verbatim_pathname(rel) {
                let mut out = dir;
                out.push(b'\\');
                out.extend_from_slice(rel);
                out.truncate(limit);
                return Ok((out, false));
            }
        }
        let w = utf8_to_wide(rel);
        match self.os.api.full_path_name(&w) {
            Ok(full) => {
                let mut out = wide_to_utf8(&full);
                out.truncate(limit);
                Ok((out, false))
            }
            Err(e) => {
                Err(self
                    .os
                    .log_error(ErrorCode::CANTOPEN_FULLPATH, e, "winFullPathname1", rel))
            }
        }
    }

    /// `winRandomness`: the system time, process id, tick count and
    /// performance counter, XORed into the buffer.
    fn randomness(&self, buf: &mut [u8]) -> usize {
        buf.fill(0);
        if buf.is_empty() {
            return 0;
        }
        let api = &self.os.api;
        let mut k = 0;
        let mut n_xor = 0;
        let mut xor = |x: &[u8]| {
            for &b in x {
                buf[k] ^= b;
                k += 1;
                if k >= buf.len() {
                    k = 0;
                }
            }
            n_xor += x.len();
        };
        xor(&api.system_time_as_file_time().to_le_bytes());
        xor(&api.process_id().to_le_bytes());
        xor(&api.tick_count().to_le_bytes());
        xor(&api.performance_counter().to_le_bytes());
        n_xor.min(buf.len())
    }

    /// `winSleep`
    fn sleep(&self, micros: i32) -> i32 {
        let ms = (micros.max(0) + 999) / 1000;
        self.os.api.sleep(ms as u32);
        ms * 1000
    }

    /// `winCurrentTimeInt64`
    fn current_time_i64(&self) -> Result<i64> {
        let ft = self.os.api.system_time_as_file_time() as i64;
        Ok(FILETIME_EPOCH_JD_MS + ft / 10_000)
    }

    /// `winGetLastError`
    fn get_last_error(&self) -> i32 {
        self.os.api.last_error() as i32
    }
}

// ---------------------------------------------------------------------------
// The file
// ---------------------------------------------------------------------------

/// `winFile`: an open file of the Windows VFS.
pub struct WinFile<A: WinApi> {
    os: Arc<WinOs<A>>,
    vfs_name: String,
    max_pathname: usize,
    /// `h` (`None` after `SQLITE_FCNTL_NULL_IO` or close).
    h: Option<A::Handle>,
    /// The VFS is a `-none` one (`winIoNolockMethod`).
    no_lock: bool,
    /// `locktype`
    level: LockLevel,
    /// `ctrlFlags`
    ctrl: u8,
    /// `lastErrno`
    last_errno: WinError,
    /// `pShm`
    shm: Option<WinShm<A>>,
    /// `zPath`: the name as opened, with any URI parameters.
    name: FileName,
    /// `szChunk`
    sz_chunk: i32,
    /// `mmapSizeMax`: the limit set with `SQLITE_FCNTL_MMAP_SIZE`.
    mmap_size_max: i64,
    /// `mmapSize`: the size of `map`.
    mmap_size: i64,
    /// `hMap` and `pMapRegion`: a read-only view of the start of the file.
    map: Option<ShmRegion>,
    /// `nFetchOut`: references on the mapping given out by `fetch`.
    n_fetch_out: i32,
}

impl<A: WinApi> std::fmt::Debug for WinFile<A> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WinFile")
            .field("path", &String::from_utf8_lossy(&self.name.path))
            .field("level", &self.level)
            .finish_non_exhaustive()
    }
}

impl<A: WinApi> WinFile<A> {
    fn path(&self) -> &[u8] {
        &self.name.path
    }

    fn api(&self) -> &A {
        &self.os.api
    }

    fn handle(&self) -> WinResult<A::Handle> {
        self.h.ok_or(ERROR_INVALID_HANDLE)
    }

    /// `winLockFile` on the file's handle.
    fn lock_bytes(&self, offset: u64, len: u64, exclusive: bool) -> WinResult<()> {
        self.api().lock_file(self.handle()?, offset, len, exclusive)
    }

    /// `winUnlockFile` on the file's handle.
    fn unlock_bytes(&self, offset: u64, len: u64) -> WinResult<()> {
        self.api().unlock_file(self.handle()?, offset, len)
    }

    /// `winGetReadLock`
    fn get_read_lock(&mut self) -> WinResult<()> {
        let r = self.lock_bytes(SHARED_FIRST, SHARED_SIZE, false);
        if let Err(e) = r {
            self.last_errno = e;
        }
        r
    }

    /// `winUnlockReadLock`
    fn unlock_read_lock(&mut self) {
        if let Err(e) = self.unlock_bytes(SHARED_FIRST, SHARED_SIZE) {
            if e != ERROR_NOT_LOCKED {
                self.last_errno = e;
                self.os.log_error(
                    ErrorCode::IOERR_UNLOCK,
                    e,
                    "winUnlockReadLock",
                    &self.name.path,
                );
            }
        }
    }

    /// `winTruncate` without the simulated error: the mapping is dropped
    /// while the file is cut, then made again.
    fn truncate_file(&mut self, size: i64) -> Result<()> {
        let mut n = size;
        if self.sz_chunk > 0 {
            let c = i64::from(self.sz_chunk);
            n = ((n + c - 1) / c) * c;
        }
        let old_mmap_size = if self.map.is_some() {
            self.mmap_size
        } else {
            0
        };
        self.unmap_file();
        let r = self
            .handle()
            .and_then(|h| self.api().set_end_of_file(h, n.max(0) as u64));
        let r = match r {
            Err(e) if e != ERROR_USER_MAPPED_FILE => {
                self.last_errno = e;
                Err(self
                    .os
                    .log_error(ErrorCode::IOERR_TRUNCATE, e, "winTruncate2", self.path()))
            }
            _ => Ok(()),
        };
        if r.is_ok() && old_mmap_size > 0 {
            let _ = if old_mmap_size > n {
                self.map_file(-1)
            } else {
                self.map_file(old_mmap_size)
            };
        }
        r
    }

    /// `winUnmapfile`
    fn unmap_file(&mut self) {
        self.map = None;
        self.mmap_size = 0;
    }

    /// `winMapfile`: map the first `n_byte` bytes (the whole file if
    /// negative), up to the limit and in whole pages; nothing while
    /// references are out.  A failure to map is logged, and the file is
    /// then read with `ReadFile`.
    fn map_file(&mut self, n_byte: i64) -> Result<()> {
        // (`winSysInfo.dwPageSize`: 4 KiB on every Windows platform.)
        const PAGE: i64 = 4096;
        if self.n_fetch_out > 0 {
            return Ok(());
        }
        let mut n = n_byte;
        if n < 0 {
            n = match self.file_size() {
                Ok(n) => n,
                Err(_) => return Err(ErrorCode::IOERR_FSTAT),
            };
        }
        n = n.min(self.mmap_size_max) & !(PAGE - 1);
        if n == 0 && self.mmap_size > 0 {
            self.unmap_file();
        }
        if n != self.mmap_size {
            self.unmap_file();
            match self
                .handle()
                .and_then(|h| self.api().map_view(h, 0, n as usize, false))
            {
                Ok(r) => {
                    self.map = Some(r);
                    self.mmap_size = n;
                }
                Err(e) => {
                    self.last_errno = e;
                    let _ = self
                        .os
                        .log_error(ErrorCode::IOERR_MMAP, e, "winMapfile1", self.path());
                }
            }
        }
        Ok(())
    }

    /// `winFileSize` without the simulated error.
    fn size(&mut self) -> Result<i64> {
        match self.handle().and_then(|h| self.api().file_size(h)) {
            Ok(n) => Ok(n as i64),
            Err(e) => {
                self.last_errno = e;
                Err(self
                    .os
                    .log_error(ErrorCode::IOERR_FSTAT, e, "winFileSize", self.path()))
            }
        }
    }

    /// `winOpenSharedMemory`
    fn open_shared_memory(&mut self) -> Result<()> {
        debug_assert!(self.shm.is_none());
        let os = Arc::clone(&self.os);
        let mut filename = self.name.path.clone();
        filename.extend_from_slice(b"-shm");
        let use_shared = os.test_unc_locking.load(Ordering::Relaxed)
            || is_unc_path(&self.name.path)
            || self.is_remote_volume();
        let readonly_shm = self.name.uri_boolean(b"readonly_shm", false);

        let node = {
            let mut list = os.big_lock();
            let found = list
                .iter()
                .find(|n| n.filename.eq_ignore_ascii_case(&filename))
                .cloned();
            let node = match found {
                Some(n) => n,
                None => {
                    let mut ro = readonly_shm;
                    let h = shm_handle_open(&os, &filename, &mut ro)?;
                    let n = Arc::new(ShmNode {
                        filename: filename.clone(),
                        shared: h,
                        use_shared_lock_handle: use_shared,
                        st: Mutex::new(ShmNodeState {
                            unlocked: true,
                            readonly: ro,
                            sz_region: 0,
                            regions: Vec::new(),
                            last_errno: 0,
                            masks: BTreeMap::new(),
                            next_id: 0,
                        }),
                    });
                    list.push(Arc::clone(&n));
                    n
                }
            };
            let id = {
                let mut st = node.state();
                let id = st.next_id;
                st.next_id = st.next_id.wrapping_add(1);
                st.masks.insert(id, (0, 0));
                id
            };
            self.shm = Some(WinShm {
                node: Arc::clone(&node),
                id,
                h_shm: None,
            });
            node
        };

        if !node.use_shared_lock_handle {
            let mut ro = readonly_shm;
            match shm_handle_open(&os, &node.filename, &mut ro) {
                Ok(h) => {
                    if let Some(s) = self.shm.as_mut() {
                        s.h_shm = Some(h);
                    }
                }
                Err(e) => {
                    self.close_shared_memory(false);
                    return Err(e);
                }
            }
        }
        Ok(())
    }

    /// `winIsRemoteVolume`
    fn is_remote_volume(&self) -> bool {
        let mut p: &[u8] = &self.name.path;
        if is_long_path_prefix(p) {
            p = &p[4..];
        }
        if p.len() < 3 || !is_drive_letter_and_colon(p) || !is_dir_sep(p[2]) {
            return false;
        }
        let root = [u16::from(p[0]), u16::from(b':'), u16::from(b'\\')];
        self.api().is_remote_drive(&root)
    }

    /// `winCloseSharedMemory`
    fn close_shared_memory(&mut self, delete: bool) {
        let Some(s) = self.shm.take() else {
            return;
        };
        if let Some(h) = s.h_shm {
            let _ = self.api().close_handle(h);
        }
        let os = Arc::clone(&self.os);
        let mut list = os.big_lock();
        let last = {
            let mut st = s.node.state();
            st.masks.remove(&s.id);
            st.masks.is_empty()
        };
        if last {
            // winShmPurge
            list.retain(|n| !Arc::ptr_eq(n, &s.node));
            s.node.state().regions.clear();
            let _ = os.api.close_handle(s.node.shared);
            if delete {
                crate::malloc::begin_benign_malloc();
                simulate::set_benign(true);
                let w = utf8_to_wide(&s.node.filename);
                let _ = os.api.delete_file(&w);
                simulate::set_benign(false);
                crate::malloc::end_benign_malloc();
            }
        }
    }

    /// `winLockSharedMemory`: take the DMS lock, truncating the `-shm` file
    /// if this is the first connection anywhere.
    fn lock_shared_memory(&self, node: &ShmNode<A>, st: &mut ShmNodeState) -> Result<()> {
        let api = self.api();
        let h = node.shared;
        let mut rc = Ok(());
        if api.lock_file(h, WIN_SHM_DMS, 1, true).is_ok() {
            if st.readonly {
                rc = Err(ErrorCode::READONLY_CANTINIT);
            } else if api.set_end_of_file(h, 0).is_err() {
                // Another process still has it mapped: zero the header.
                rc = match api.write_at(h, &[0u8; 8], 0) {
                    Ok(8) => Ok(()),
                    _ => Err(ErrorCode::IOERR_WRITE),
                };
            }
            let _ = api.unlock_file(h, WIN_SHM_DMS, 1);
        }
        rc?;
        match api.lock_file(h, WIN_SHM_DMS, 1, false) {
            Ok(()) => {
                st.unlocked = false;
                Ok(())
            }
            Err(_) => Err(ErrorCode::BUSY),
        }
    }
}

impl<A: WinApi> VfsFile for WinFile<A> {
    /// `winRead`
    fn read(&mut self, buf: &mut [u8], offset: i64) -> Result<()> {
        debug_assert!(offset >= 0 && !buf.is_empty());
        if simulate::io_error() {
            return Err(ErrorCode::IOERR_READ);
        }
        // As much as the memory mapping covers is copied from it.
        let mut buf = buf;
        let mut offset = offset;
        if offset < self.mmap_size {
            if let Some(m) = &self.map {
                let n = ((self.mmap_size - offset) as usize).min(buf.len());
                m.read_bytes(offset as usize, &mut buf[..n]);
                if n == buf.len() {
                    return Ok(());
                }
                buf = &mut buf[n..];
                offset += n as i64;
            }
        }
        let mut n_retry = 0;
        let n_read = loop {
            match self
                .handle()
                .and_then(|h| self.api().read_at(h, buf, offset as u64))
            {
                Ok(n) => break n,
                Err(ERROR_HANDLE_EOF) => break 0,
                Err(e) => {
                    if self.os.retry_ioerr(&mut n_retry, e) {
                        continue;
                    }
                    self.last_errno = e;
                    return Err(self.os.log_error(
                        ErrorCode::IOERR_READ,
                        e,
                        "winRead",
                        self.path(),
                    ));
                }
            }
        };
        self.os.log_ioerr(n_retry);
        if n_read < buf.len() {
            buf[n_read..].fill(0);
            return Err(ErrorCode::IOERR_SHORT_READ);
        }
        Ok(())
    }

    /// `winWrite`
    fn write(&mut self, buf: &[u8], offset: i64) -> Result<()> {
        debug_assert!(!buf.is_empty());
        if simulate::io_error() {
            return Err(ErrorCode::IOERR_WRITE);
        }
        if simulate::diskfull_error() {
            return Err(ErrorCode::FULL);
        }
        let mut n_retry = 0;
        let mut rem = buf;
        let mut off = offset as u64;
        let mut last_errno = NO_ERROR;
        while !rem.is_empty() {
            match self.handle().and_then(|h| self.api().write_at(h, rem, off)) {
                Err(e) => {
                    if self.os.retry_ioerr(&mut n_retry, e) {
                        continue;
                    }
                    last_errno = e;
                    break;
                }
                Ok(n) if n == 0 || n > rem.len() => {
                    last_errno = self.api().last_error();
                    break;
                }
                Ok(n) => {
                    off += n as u64;
                    rem = &rem[n..];
                }
            }
        }
        if !rem.is_empty() {
            self.last_errno = last_errno;
            if last_errno == ERROR_HANDLE_DISK_FULL || last_errno == ERROR_DISK_FULL {
                return Err(self.os.log_error(
                    ErrorCode::FULL,
                    last_errno,
                    "winWrite1",
                    self.path(),
                ));
            }
            return Err(self.os.log_error(
                ErrorCode::IOERR_WRITE,
                last_errno,
                "winWrite2",
                self.path(),
            ));
        }
        self.os.log_ioerr(n_retry);
        Ok(())
    }

    /// `winTruncate`: nothing while mapped pages are out (truncating would
    /// mean unmapping them).
    fn truncate(&mut self, size: i64) -> Result<()> {
        if self.n_fetch_out > 0 {
            return Ok(());
        }
        if simulate::io_error() {
            return Err(ErrorCode::IOERR_TRUNCATE);
        }
        self.truncate_file(size)
    }

    /// `winSync`
    fn sync(&mut self, _flags: SyncFlags) -> Result<()> {
        if simulate::diskfull_error() {
            return Err(ErrorCode::FULL);
        }
        let mut r = self.handle().and_then(|h| self.api().flush_file_buffers(h));
        if simulate::io_error() {
            r = Err(self.api().last_error());
        }
        match r {
            Ok(()) => Ok(()),
            Err(e) => {
                self.last_errno = e;
                Err(self
                    .os
                    .log_error(ErrorCode::IOERR_FSYNC, e, "winSync2", self.path()))
            }
        }
    }

    /// `winFileSize`
    fn file_size(&mut self) -> Result<i64> {
        if simulate::io_error() {
            return Err(ErrorCode::IOERR_FSTAT);
        }
        self.size()
    }

    /// `winLock`
    fn lock(&mut self, level: LockLevel) -> Result<()> {
        if self.no_lock {
            return Ok(()); // winNolockLock
        }
        if self.level >= level {
            return Ok(());
        }
        // No write lock on a read-only database.
        if self.ctrl & RDONLY != 0 && level >= LockLevel::Reserved {
            return Err(ErrorCode::IOERR_LOCK);
        }
        debug_assert!(self.level != LockLevel::None || level == LockLevel::Shared);
        debug_assert!(level != LockLevel::Pending);
        debug_assert!(level != LockLevel::Reserved || self.level == LockLevel::Shared);

        let mut res: WinResult<()> = Ok(());
        let mut new_level = self.level;
        let mut got_pending = false;

        // The PENDING byte, briefly for SHARED and kept for EXCLUSIVE.
        if level == LockLevel::Shared
            || (level == LockLevel::Exclusive && self.level == LockLevel::Reserved)
        {
            let exclusive = level == LockLevel::Exclusive;
            // Try three times: indexers and anti-virus programs open files.
            let mut cnt = 3;
            while cnt > 0 {
                res = self.lock_bytes(PENDING_BYTE, 1, exclusive);
                match res {
                    Ok(()) => break,
                    Err(ERROR_INVALID_HANDLE) => {
                        self.last_errno = ERROR_INVALID_HANDLE;
                        return Err(ErrorCode::IOERR_LOCK);
                    }
                    Err(_) => {}
                }
                cnt -= 1;
                if cnt > 0 {
                    self.api().sleep(1);
                }
            }
            got_pending = res.is_ok();
        }

        if level == LockLevel::Shared && res.is_ok() {
            debug_assert!(self.level == LockLevel::None);
            res = self.get_read_lock();
            if res.is_ok() {
                new_level = LockLevel::Shared;
            }
        }

        if level == LockLevel::Reserved && res.is_ok() {
            debug_assert!(self.level == LockLevel::Shared);
            res = self.lock_bytes(RESERVED_BYTE, 1, true);
            if res.is_ok() {
                new_level = LockLevel::Reserved;
            }
        }

        if level == LockLevel::Exclusive && res.is_ok() {
            new_level = LockLevel::Pending;
            got_pending = false;
        }

        if level == LockLevel::Exclusive && res.is_ok() {
            debug_assert!(self.level >= LockLevel::Shared);
            self.unlock_read_lock();
            res = self.lock_bytes(SHARED_FIRST, SHARED_SIZE, true);
            if res.is_ok() {
                new_level = LockLevel::Exclusive;
            } else {
                let e = res;
                let _ = self.get_read_lock();
                res = e;
            }
        }

        if got_pending && level == LockLevel::Shared {
            let _ = self.unlock_bytes(PENDING_BYTE, 1);
        }

        self.level = new_level;
        match res {
            Ok(()) => Ok(()),
            Err(e) => {
                self.last_errno = e;
                Err(ErrorCode::BUSY)
            }
        }
    }

    /// `winUnlock`
    fn unlock(&mut self, level: LockLevel) -> Result<()> {
        if self.no_lock {
            return Ok(()); // winNolockUnlock
        }
        debug_assert!(level <= LockLevel::Shared);
        let ty = self.level;
        let mut rc = Ok(());
        if ty >= LockLevel::Exclusive {
            let _ = self.unlock_bytes(SHARED_FIRST, SHARED_SIZE);
            if level == LockLevel::Shared && self.get_read_lock().is_err() {
                // Should never happen.
                let e = self.api().last_error();
                rc = Err(self
                    .os
                    .log_error(ErrorCode::IOERR_UNLOCK, e, "winUnlock", self.path()));
            }
        }
        if ty >= LockLevel::Reserved {
            let _ = self.unlock_bytes(RESERVED_BYTE, 1);
        }
        if level == LockLevel::None && ty >= LockLevel::Shared {
            self.unlock_read_lock();
        }
        if ty >= LockLevel::Pending {
            let _ = self.unlock_bytes(PENDING_BYTE, 1);
        }
        self.level = level;
        rc
    }

    /// `winCheckReservedLock`
    fn check_reserved_lock(&mut self) -> Result<bool> {
        if self.no_lock {
            return Ok(false);
        }
        if simulate::io_error() {
            return Err(ErrorCode::IOERR_CHECKRESERVEDLOCK);
        }
        if self.level >= LockLevel::Reserved {
            return Ok(true);
        }
        let got = self.lock_bytes(RESERVED_BYTE, 1, false).is_ok();
        if got {
            let _ = self.unlock_bytes(RESERVED_BYTE, 1);
        }
        Ok(!got)
    }

    /// `winFileControl`
    fn file_control(&mut self, op: &mut FileControl) -> Result<()> {
        fn mode_bit(ctrl: &mut u8, mask: u8, arg: &mut i32) {
            if *arg < 0 {
                *arg = i32::from(*ctrl & mask != 0);
            } else if *arg == 0 {
                *ctrl &= !mask;
            } else {
                *ctrl |= mask;
            }
        }
        match op {
            FileControl::LockState(l) => {
                *l = self.level;
                Ok(())
            }
            FileControl::LastErrno(e) => {
                *e = self.last_errno as i32;
                Ok(())
            }
            FileControl::ChunkSize(n) => {
                self.sz_chunk = *n;
                Ok(())
            }
            FileControl::SizeHint(n) => {
                if self.sz_chunk <= 0 {
                    return Ok(());
                }
                let new = *n;
                crate::malloc::begin_benign_malloc();
                simulate::set_benign(true);
                let rc = self.file_size().and_then(|old| {
                    if new > old {
                        self.truncate(new)
                    } else {
                        Ok(())
                    }
                });
                simulate::set_benign(false);
                crate::malloc::end_benign_malloc();
                rc
            }
            FileControl::PersistWal(a) => {
                mode_bit(&mut self.ctrl, PERSIST_WAL, a);
                Ok(())
            }
            FileControl::PowersafeOverwrite(a) => {
                mode_bit(&mut self.ctrl, PSOW, a);
                Ok(())
            }
            FileControl::VfsName(out) => {
                *out = Some(self.vfs_name.clone());
                Ok(())
            }
            FileControl::Other { op: 9, arg } => {
                // SQLITE_FCNTL_WIN32_AV_RETRY: [retry count, delay].
                let mut a0 = *arg as i32;
                let mut a1 = (*arg >> 32) as i32;
                if a0 > 0 {
                    self.os.retry.store(a0, Ordering::Relaxed);
                } else {
                    a0 = self.os.retry.load(Ordering::Relaxed);
                }
                if a1 > 0 {
                    self.os.retry_delay.store(a1, Ordering::Relaxed);
                } else {
                    a1 = self.os.retry_delay.load(Ordering::Relaxed);
                }
                *arg = i64::from(a0 as u32) | (i64::from(a1) << 32);
                Ok(())
            }
            FileControl::NullIo => {
                if let Some(h) = self.h.take() {
                    let _ = self.api().close_handle(h);
                }
                Ok(())
            }
            FileControl::TempFilename(out) => {
                *out = Some(self.os.get_tempname(self.max_pathname)?);
                Ok(())
            }
            FileControl::MmapSize(n) => {
                // (SQLITE_MAX_MMAP_SIZE)
                let new = (*n).min(0x7fff_0000);
                *n = self.mmap_size_max;
                if new >= 0 && new != self.mmap_size_max && self.n_fetch_out == 0 {
                    self.mmap_size_max = new;
                    if self.mmap_size > 0 {
                        self.unmap_file();
                        return self.map_file(-1);
                    }
                }
                Ok(())
            }
            _ => Err(ErrorCode::NOTFOUND),
        }
    }

    /// `winSectorSize`
    fn sector_size(&mut self) -> i32 {
        DEFAULT_SECTOR_SIZE
    }

    /// `winDeviceCharacteristics`
    fn device_characteristics(&mut self) -> IoCap {
        let mut c = IoCap::UNDELETABLE_WHEN_OPEN | IoCap::SUBPAGE_READ;
        if self.ctrl & PSOW != 0 {
            c = c | IoCap::POWERSAFE_OVERWRITE;
        }
        c
    }

    fn has_shm(&self) -> bool {
        true
    }

    /// `winShmMap`
    fn shm_map(&mut self, region: usize, region_size: usize, extend: u8) -> Result<ShmMapped> {
        if self.shm.is_none() {
            self.open_shared_memory()?;
        }
        let node = Arc::clone(&self.shm.as_ref().expect("opened").node);
        let mut st = node.state();
        let rc = (|| -> Result<()> {
            if st.unlocked {
                debug_assert!(st.regions.is_empty());
                self.lock_shared_memory(&node, &mut st)?;
            }
            debug_assert!(region_size == st.sz_region || st.regions.is_empty());
            if st.regions.len() <= region {
                let api = self.api();
                let n_byte = (region as u64 + 1) * region_size as u64;
                st.sz_region = region_size;
                let sz = match api.file_size(node.shared) {
                    Ok(n) => n,
                    Err(e) => {
                        return Err(self.os.log_error(
                            ErrorCode::IOERR_FSTAT,
                            e,
                            "winShmMap1",
                            self.path(),
                        ));
                    }
                };
                if sz < n_byte {
                    if extend == 0 {
                        return Ok(());
                    }
                    if let Err(e) = api.set_end_of_file(node.shared, n_byte) {
                        return Err(self.os.log_error(
                            ErrorCode::IOERR_TRUNCATE,
                            e,
                            "winShmMap2",
                            self.path(),
                        ));
                    }
                }
                while st.regions.len() <= region {
                    let off = st.regions.len() as u64 * region_size as u64;
                    match api.map_view(node.shared, off, region_size, !st.readonly) {
                        Ok(r) => st.regions.push(r),
                        Err(e) => {
                            st.last_errno = e;
                            return Err(self.os.log_error(
                                ErrorCode::IOERR_SHMMAP,
                                e,
                                "winShmMap3",
                                self.path(),
                            ));
                        }
                    }
                }
            }
            Ok(())
        })();
        let out = ShmMapped {
            region: st.regions.get(region).cloned(),
            readonly: st.readonly && rc.is_ok(),
        };
        rc.map(|()| out)
    }

    /// `winShmLock`
    fn shm_lock(&mut self, ofst: usize, n: usize, op: ShmLockOp) -> Result<()> {
        let Some(s) = self.shm.as_ref() else {
            return Err(ErrorCode::IOERR_SHMLOCK);
        };
        debug_assert!(n >= 1 && ofst + n <= SHM_NLOCK);
        debug_assert!(n == 1 || !op.is_shared());
        let mask: u16 = ((1u32 << (ofst + n)) - (1u32 << ofst)) as u16;
        let node = Arc::clone(&s.node);
        let id = s.id;
        let (shared_mask, excl_mask) = node.state().masks.get(&id).copied().unwrap_or((0, 0));
        debug_assert!(op != ShmLockOp::LockExclusive || excl_mask & mask == 0);

        let work = (op.is_unlock() && (excl_mask | shared_mask) & mask != 0)
            || (op == ShmLockOp::LockShared && shared_mask & mask == 0)
            || op == ShmLockOp::LockExclusive;
        if !work {
            return Ok(());
        }
        let api = &self.os.api;
        let mut h = s.h_shm;
        let offset = WIN_SHM_BASE + ofst as u64;
        let mut rc = Ok(());
        if op.is_unlock() {
            if node.use_shared_lock_handle {
                h = Some(node.shared);
                if op.is_shared() {
                    let st = node.state();
                    if st
                        .masks
                        .iter()
                        .any(|(&k, &(sh, _))| k != id && sh & mask != 0)
                    {
                        // Another connection of this process still holds it.
                        h = None;
                    }
                }
            }
            if let Some(h) = h {
                if api.unlock_file(h, offset, n as u64).is_err() {
                    rc = Err(ErrorCode::IOERR_UNLOCK);
                }
            }
            if rc.is_ok() {
                if let Some(m) = node.state().masks.get_mut(&id) {
                    m.0 &= !mask;
                    m.1 &= !mask;
                }
            }
        } else {
            let excl = op == ShmLockOp::LockExclusive;
            if node.use_shared_lock_handle {
                h = Some(node.shared);
                let st = node.state();
                for &(sh, ex) in st.masks.values() {
                    if excl {
                        if (sh | ex) & mask != 0 {
                            rc = Err(ErrorCode::BUSY);
                            h = None;
                        }
                    } else if sh & mask != 0 {
                        h = None;
                    } else if ex & mask != 0 {
                        rc = Err(ErrorCode::BUSY);
                        h = None;
                    }
                }
            }
            if let Some(h) = h {
                if api.lock_file(h, offset, n as u64, excl).is_err() {
                    rc = Err(ErrorCode::BUSY);
                }
            }
            if rc.is_ok() {
                if let Some(m) = node.state().masks.get_mut(&id) {
                    if excl {
                        m.1 |= mask;
                    } else {
                        m.0 |= mask;
                    }
                }
            }
        }
        rc
    }

    /// `winShmBarrier`
    fn shm_barrier(&mut self) {
        std::sync::atomic::fence(Ordering::SeqCst);
        drop(self.os.big_lock()); // also the mutex, for redundancy
    }

    /// `winShmUnmap`
    fn shm_unmap(&mut self, delete: bool) -> Result<()> {
        self.close_shared_memory(delete);
        Ok(())
    }

    /// `winFetch`: the page from the mapping (made first if there is
    /// none), if the mapping covers it and 256 bytes more.
    fn fetch(&mut self, offset: i64, amt: usize) -> Result<Option<Vec<u8>>> {
        const EOF_BUFFER: i64 = 256;
        if self.mmap_size_max <= 0 {
            return Ok(None);
        }
        if self.map.is_none() {
            self.map_file(-1)?;
        }
        if self.mmap_size >= offset + amt as i64 + EOF_BUFFER {
            if let Some(m) = &self.map {
                let mut v = vec![0u8; amt];
                m.read_bytes(offset as usize, &mut v);
                self.n_fetch_out += 1;
                return Ok(Some(v));
            }
        }
        Ok(None)
    }

    /// `winUnfetch`
    fn unfetch(&mut self, _offset: i64, page: bool) -> Result<()> {
        if page {
            self.n_fetch_out -= 1;
        } else {
            self.unmap_file();
        }
        Ok(())
    }
}

impl<A: WinApi> Drop for WinFile<A> {
    /// `winClose`
    fn drop(&mut self) {
        debug_assert!(self.shm.is_none());
        self.close_shared_memory(false);
        self.n_fetch_out = 0;
        self.unmap_file();
        let Some(h) = self.h.take() else {
            return;
        };
        let mut cnt = 0;
        loop {
            match self.api().close_handle(h) {
                Ok(()) => return,
                Err(e) => {
                    cnt += 1;
                    if cnt >= MX_CLOSE_ATTEMPT {
                        self.os
                            .log_error(ErrorCode::IOERR_CLOSE, e, "winClose", &self.name.path);
                        return;
                    }
                    self.api().sleep(100);
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// The real Win32 API
// ---------------------------------------------------------------------------

/// The real Win32 calls (from `sqlite3-os-sys`).
#[cfg(any(windows, feature = "win-check"))]
#[derive(Debug, Clone, Copy, Default)]
pub struct SysApi;

#[cfg(any(windows, feature = "win-check"))]
impl WinApi for SysApi {
    type Handle = sqlite3_os_sys::win::RawHandle;

    fn create_file(&self, path: &[u16], a: CreateFile) -> WinResult<Self::Handle> {
        sqlite3_os_sys::win::create_file(
            path,
            a.desired_access,
            a.share_mode,
            a.disposition,
            a.flags_and_attributes,
        )
    }
    fn close_handle(&self, h: Self::Handle) -> WinResult<()> {
        sqlite3_os_sys::win::close_handle(h)
    }
    fn read_at(&self, h: Self::Handle, buf: &mut [u8], offset: u64) -> WinResult<usize> {
        sqlite3_os_sys::win::read_at(h, buf, offset)
    }
    fn write_at(&self, h: Self::Handle, buf: &[u8], offset: u64) -> WinResult<usize> {
        sqlite3_os_sys::win::write_at(h, buf, offset)
    }
    fn set_end_of_file(&self, h: Self::Handle, size: u64) -> WinResult<()> {
        sqlite3_os_sys::win::set_end_of_file(h, size)
    }
    fn flush_file_buffers(&self, h: Self::Handle) -> WinResult<()> {
        sqlite3_os_sys::win::flush_file_buffers(h)
    }
    fn file_size(&self, h: Self::Handle) -> WinResult<u64> {
        sqlite3_os_sys::win::file_size(h)
    }
    fn lock_file(&self, h: Self::Handle, offset: u64, len: u64, exclusive: bool) -> WinResult<()> {
        sqlite3_os_sys::win::lock_file(h, offset, len, exclusive)
    }
    fn unlock_file(&self, h: Self::Handle, offset: u64, len: u64) -> WinResult<()> {
        sqlite3_os_sys::win::unlock_file(h, offset, len)
    }
    fn file_attributes(&self, path: &[u16]) -> WinResult<(u32, u64)> {
        sqlite3_os_sys::win::file_attributes(path)
    }
    fn delete_file(&self, path: &[u16]) -> WinResult<()> {
        sqlite3_os_sys::win::delete_file(path)
    }
    fn full_path_name(&self, path: &[u16]) -> WinResult<Vec<u16>> {
        sqlite3_os_sys::win::full_path_name(path)
    }
    fn temp_path(&self, max: usize) -> WinResult<Vec<u16>> {
        sqlite3_os_sys::win::temp_path(max)
    }
    fn is_remote_drive(&self, root: &[u16]) -> bool {
        sqlite3_os_sys::win::is_remote_drive(root)
    }
    fn map_view(
        &self,
        h: Self::Handle,
        offset: u64,
        len: usize,
        writable: bool,
    ) -> WinResult<ShmRegion> {
        use super::shm_region::ShmMemory;
        let m = sqlite3_os_sys::win::ViewMapping::map(h, offset, len, writable)?;
        Ok(ShmRegion::new(
            Arc::new(ShmMemory::Mapped(Box::new(m))),
            0,
            len,
        ))
    }
    fn sleep(&self, ms: u32) {
        sqlite3_os_sys::win::sleep(ms);
    }
    fn system_time_as_file_time(&self) -> u64 {
        sqlite3_os_sys::win::system_time_as_file_time()
    }
    fn process_id(&self) -> u32 {
        sqlite3_os_sys::win::process_id()
    }
    fn tick_count(&self) -> u64 {
        sqlite3_os_sys::win::tick_count()
    }
    fn performance_counter(&self) -> u64 {
        sqlite3_os_sys::win::performance_counter()
    }
    fn format_message(&self, err: WinError) -> Option<String> {
        sqlite3_os_sys::win::format_message(err)
    }
    fn last_error(&self) -> WinError {
        sqlite3_os_sys::win::get_last_error()
    }
}

/// This process's [`WinOs`] for the real API.
#[cfg(any(windows, feature = "win-check"))]
pub fn system() -> &'static Arc<WinOs<SysApi>> {
    static OS: std::sync::OnceLock<Arc<WinOs<SysApi>>> = std::sync::OnceLock::new();
    OS.get_or_init(|| Arc::new(WinOs::new(SysApi)))
}

/// The VFSes `sqlite3_os_init` registers on Windows, default first.
#[cfg(any(windows, feature = "win-check"))]
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn builtin_vfses() -> [Arc<dyn Vfs>; 4] {
    WinVfs::builtin(system()).map(|v| Arc::new(v) as Arc<dyn Vfs>)
}

#[cfg(test)]
mod tests;
