//! The Win32 calls of `os_win.c`.
//!
//! Each function is one Win32 call (or the fixed pair `os_win.c` always
//! makes together, such as `SetFilePointerEx` + `SetEndOfFile`).  Failures
//! are reported as the `GetLastError()` code, so the VFS can apply
//! `os_win.c`'s retry and error-mapping rules to them.  Paths are UTF-16
//! without the terminating NUL; it is added here.
//!
//! Handles are plain `HANDLE` values ([`RawHandle`]); the caller closes them
//! with [`close_handle`] exactly once.
//!
//! None of this can be compiled or run except on Windows.

use std::ptr::NonNull;

use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, LocalFree, BOOL, FILETIME, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, DeleteFileW, FlushFileBuffers, GetDriveTypeW, GetFileAttributesExW,
    GetFileExInfoStandard, GetFileSizeEx, GetFullPathNameW, GetTempPathW, LockFileEx, ReadFile,
    SetEndOfFile, SetFilePointerEx, UnlockFileEx, WriteFile, FILE_BEGIN, LOCKFILE_EXCLUSIVE_LOCK,
    LOCKFILE_FAIL_IMMEDIATELY, WIN32_FILE_ATTRIBUTE_DATA,
};
use windows_sys::Win32::System::Diagnostics::Debug::{
    FormatMessageW, FORMAT_MESSAGE_ALLOCATE_BUFFER, FORMAT_MESSAGE_FROM_SYSTEM,
    FORMAT_MESSAGE_IGNORE_INSERTS,
};
use windows_sys::Win32::System::Memory::{
    CreateFileMappingW, MapViewOfFile, UnmapViewOfFile, FILE_MAP_READ, FILE_MAP_WRITE,
    MEMORY_MAPPED_VIEW_ADDRESS, PAGE_READONLY, PAGE_READWRITE,
};
use windows_sys::Win32::System::Performance::QueryPerformanceCounter;
use windows_sys::Win32::System::SystemInformation::{
    GetSystemInfo, GetSystemTimeAsFileTime, GetTickCount64, SYSTEM_INFO,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcessId, Sleep};
use windows_sys::Win32::System::IO::OVERLAPPED;

use crate::shared_mem::SharedMemory;
use crate::time::LocalTime;

/// A Win32 `HANDLE`.
pub type RawHandle = isize;

/// A Win32 error code (`GetLastError()`).
pub type Error = u32;

fn last_error() -> Error {
    // SAFETY: GetLastError has no preconditions; it reads a thread-local.
    unsafe { GetLastError() }
}

/// `GetLastError()`.
pub fn get_last_error() -> Error {
    last_error()
}

fn check(ok: BOOL) -> Result<(), Error> {
    if ok != 0 {
        Ok(())
    } else {
        Err(last_error())
    }
}

/// `path` plus a terminating NUL.
fn wide(path: &[u16]) -> Vec<u16> {
    let mut v = Vec::with_capacity(path.len() + 1);
    v.extend_from_slice(path);
    v.push(0);
    v
}

fn overlapped(offset: u64) -> OVERLAPPED {
    // SAFETY: OVERLAPPED is a plain C struct (integers, a union of integers
    // and a pointer, and a handle); all-zero is its documented initial
    // value.
    let mut o: OVERLAPPED = unsafe { std::mem::zeroed() };
    o.Anonymous.Anonymous.Offset = offset as u32;
    o.Anonymous.Anonymous.OffsetHigh = (offset >> 32) as u32;
    o
}

/// `CreateFileW(path, access, share, NULL, disposition, flags, NULL)`.
pub fn create_file(
    path: &[u16],
    desired_access: u32,
    share_mode: u32,
    disposition: u32,
    flags_and_attributes: u32,
) -> Result<RawHandle, Error> {
    let p = wide(path);
    // SAFETY: `p` is a NUL-terminated UTF-16 string that outlives the
    // call; the security attributes and template handle may be null.
    let h = unsafe {
        CreateFileW(
            p.as_ptr(),
            desired_access,
            share_mode,
            std::ptr::null(),
            disposition,
            flags_and_attributes,
            0,
        )
    };
    if h == INVALID_HANDLE_VALUE {
        Err(last_error())
    } else {
        Ok(h)
    }
}

/// `CloseHandle`.
pub fn close_handle(h: RawHandle) -> Result<(), Error> {
    // SAFETY: closing a handle has no memory-safety preconditions; an
    // invalid handle makes the call fail with ERROR_INVALID_HANDLE.
    check(unsafe { CloseHandle(h as HANDLE) })
}

/// `ReadFile` at `offset` (with an `OVERLAPPED` carrying the offset, on a
/// handle opened without `FILE_FLAG_OVERLAPPED`, so the call is
/// synchronous).  Returns the number of bytes read.
pub fn read_at(h: RawHandle, buf: &mut [u8], offset: u64) -> Result<usize, Error> {
    let n = u32::try_from(buf.len()).unwrap_or(u32::MAX);
    let mut got: u32 = 0;
    let mut o = overlapped(offset);
    // SAFETY: `buf` is valid for `n` bytes of writes, and `got` and `o`
    // are live locals.  The handle is synchronous, so the call completes
    // before returning and nothing refers to `o` or `buf` afterwards.
    let ok = unsafe { ReadFile(h as HANDLE, buf.as_mut_ptr(), n, &mut got, &mut o) };
    check(ok).map(|()| got as usize)
}

/// `WriteFile` at `offset`; returns the number of bytes written.
pub fn write_at(h: RawHandle, buf: &[u8], offset: u64) -> Result<usize, Error> {
    let n = u32::try_from(buf.len()).unwrap_or(u32::MAX);
    let mut done: u32 = 0;
    let mut o = overlapped(offset);
    // SAFETY: `buf` is valid for `n` bytes of reads, and `done` and `o`
    // are live locals; the handle is synchronous (see `read_at`).
    let ok = unsafe { WriteFile(h as HANDLE, buf.as_ptr(), n, &mut done, &mut o) };
    check(ok).map(|()| done as usize)
}

/// `SetFilePointerEx(h, size, NULL, FILE_BEGIN)` then `SetEndOfFile(h)`.
pub fn set_end_of_file(h: RawHandle, size: u64) -> Result<(), Error> {
    let size = i64::try_from(size).map_err(|_| 87u32)?; // ERROR_INVALID_PARAMETER
                                                        // SAFETY: the new-position pointer may be null.
    check(unsafe { SetFilePointerEx(h as HANDLE, size, std::ptr::null_mut(), FILE_BEGIN) })?;
    // SAFETY: no pointers are involved.
    check(unsafe { SetEndOfFile(h as HANDLE) })
}

/// `FlushFileBuffers`.
pub fn flush_file_buffers(h: RawHandle) -> Result<(), Error> {
    // SAFETY: no pointers are involved.
    check(unsafe { FlushFileBuffers(h as HANDLE) })
}

/// `GetFileSizeEx`.
pub fn file_size(h: RawHandle) -> Result<u64, Error> {
    let mut n: i64 = 0;
    // SAFETY: `n` is a live local.
    check(unsafe { GetFileSizeEx(h as HANDLE, &mut n) })?;
    Ok(n as u64)
}

/// `LockFileEx` with `LOCKFILE_FAIL_IMMEDIATELY` (and
/// `LOCKFILE_EXCLUSIVE_LOCK` if `exclusive`) on `len` bytes at `offset`.
pub fn lock_file(h: RawHandle, offset: u64, len: u64, exclusive: bool) -> Result<(), Error> {
    let mut o = overlapped(offset);
    let flags = LOCKFILE_FAIL_IMMEDIATELY
        | if exclusive {
            LOCKFILE_EXCLUSIVE_LOCK
        } else {
            0
        };
    // SAFETY: `o` is a live local; with LOCKFILE_FAIL_IMMEDIATELY on a
    // synchronous handle the call does not keep it after returning.
    check(unsafe {
        LockFileEx(
            h as HANDLE,
            flags,
            0,
            len as u32,
            (len >> 32) as u32,
            &mut o,
        )
    })
}

/// `UnlockFileEx` on `len` bytes at `offset`.
pub fn unlock_file(h: RawHandle, offset: u64, len: u64) -> Result<(), Error> {
    let mut o = overlapped(offset);
    // SAFETY: `o` is a live local, not kept after the call.
    check(unsafe { UnlockFileEx(h as HANDLE, 0, len as u32, (len >> 32) as u32, &mut o) })
}

/// `GetFileAttributesExW(path, GetFileExInfoStandard)`: the attributes and
/// the size.
pub fn file_attributes(path: &[u16]) -> Result<(u32, u64), Error> {
    let p = wide(path);
    // SAFETY: an all-zero WIN32_FILE_ATTRIBUTE_DATA is a valid value (all
    // integers).
    let mut d: WIN32_FILE_ATTRIBUTE_DATA = unsafe { std::mem::zeroed() };
    // SAFETY: `p` is NUL terminated; `d` is the structure that
    // GetFileExInfoStandard fills in.
    let ok = unsafe {
        GetFileAttributesExW(
            p.as_ptr(),
            GetFileExInfoStandard,
            (&mut d as *mut WIN32_FILE_ATTRIBUTE_DATA).cast(),
        )
    };
    check(ok)?;
    let size = (u64::from(d.nFileSizeHigh) << 32) | u64::from(d.nFileSizeLow);
    Ok((d.dwFileAttributes, size))
}

/// `DeleteFileW`.
pub fn delete_file(path: &[u16]) -> Result<(), Error> {
    let p = wide(path);
    // SAFETY: `p` is NUL terminated and outlives the call.
    check(unsafe { DeleteFileW(p.as_ptr()) })
}

/// `GetFullPathNameW`, called twice as `os_win.c` does (once for the
/// length).
pub fn full_path_name(path: &[u16]) -> Result<Vec<u16>, Error> {
    let p = wide(path);
    // SAFETY: a zero-length buffer may be null; the call only returns the
    // required length.
    let n = unsafe { GetFullPathNameW(p.as_ptr(), 0, std::ptr::null_mut(), std::ptr::null_mut()) };
    if n == 0 {
        return Err(last_error());
    }
    let mut buf = vec![0u16; n as usize + 3];
    // SAFETY: `buf` has room for `buf.len()` UTF-16 units; the file-part
    // pointer may be null.
    let m = unsafe {
        GetFullPathNameW(
            p.as_ptr(),
            buf.len() as u32,
            buf.as_mut_ptr(),
            std::ptr::null_mut(),
        )
    };
    if m == 0 {
        return Err(last_error());
    }
    buf.truncate((m as usize).min(buf.len()));
    Ok(buf)
}

/// `GetTempPathW` (with a buffer of `max` units, as `os_win.c` passes
/// `mxPathname`).
pub fn temp_path(max: usize) -> Result<Vec<u16>, Error> {
    let mut buf = vec![0u16; max.max(1)];
    // SAFETY: `buf` has room for `buf.len()` units.
    let n = unsafe { GetTempPathW(buf.len() as u32, buf.as_mut_ptr()) };
    if n == 0 || n as usize > buf.len() {
        return Err(last_error());
    }
    buf.truncate(n as usize);
    Ok(buf)
}

/// Is `root` (such as `C:\`) a network drive (`GetDriveTypeW` returns
/// `DRIVE_REMOTE`)?
pub fn is_remote_drive(root: &[u16]) -> bool {
    const DRIVE_REMOTE: u32 = 4;
    let p = wide(root);
    // SAFETY: `p` is NUL terminated.
    unsafe { GetDriveTypeW(p.as_ptr()) == DRIVE_REMOTE }
}

/// `Sleep(ms)`.
pub fn sleep(ms: u32) {
    // SAFETY: no preconditions.
    unsafe { Sleep(ms) }
}

/// `GetSystemTimeAsFileTime`: 100-nanosecond units since 1601.
pub fn system_time_as_file_time() -> u64 {
    let mut ft = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    // SAFETY: `ft` is a live local.
    unsafe { GetSystemTimeAsFileTime(&mut ft) };
    (u64::from(ft.dwHighDateTime) << 32) | u64::from(ft.dwLowDateTime)
}

/// `GetCurrentProcessId`.
pub fn process_id() -> u32 {
    // SAFETY: no preconditions.
    unsafe { GetCurrentProcessId() }
}

/// `GetTickCount64`.
pub fn tick_count() -> u64 {
    // SAFETY: no preconditions.
    unsafe { GetTickCount64() }
}

/// `QueryPerformanceCounter`.
pub fn performance_counter() -> u64 {
    let mut n: i64 = 0;
    // SAFETY: `n` is a live local.
    unsafe { QueryPerformanceCounter(&mut n) };
    n as u64
}

/// `FormatMessageW(FROM_SYSTEM)`: the system's text for `err`, if any.
pub fn format_message(err: Error) -> Option<String> {
    let mut p: *mut u16 = std::ptr::null_mut();
    // SAFETY: with FORMAT_MESSAGE_ALLOCATE_BUFFER the buffer argument is a
    // pointer to a pointer, which receives a LocalAlloc'd buffer.  The
    // source and arguments may be null with FROM_SYSTEM | IGNORE_INSERTS.
    let n = unsafe {
        FormatMessageW(
            FORMAT_MESSAGE_ALLOCATE_BUFFER
                | FORMAT_MESSAGE_FROM_SYSTEM
                | FORMAT_MESSAGE_IGNORE_INSERTS,
            std::ptr::null(),
            err,
            0,
            (&mut p as *mut *mut u16).cast(),
            0,
            std::ptr::null(),
        )
    };
    if n == 0 || p.is_null() {
        return None;
    }
    // SAFETY: FormatMessageW returned `n` units written at `p`.
    let s = unsafe { std::slice::from_raw_parts(p, n as usize) };
    let text = String::from_utf16_lossy(s);
    // SAFETY: `p` was allocated by FormatMessageW with LocalAlloc and is
    // not used after this.
    unsafe { LocalFree(p.cast()) };
    Some(text)
}

fn system_info() -> SYSTEM_INFO {
    // SAFETY: an all-zero SYSTEM_INFO is valid (integers and pointers).
    let mut si: SYSTEM_INFO = unsafe { std::mem::zeroed() };
    // SAFETY: `si` is a live local.
    unsafe { GetSystemInfo(&mut si) };
    si
}

/// The system page size (`SYSTEM_INFO.dwPageSize`).
pub fn page_size() -> usize {
    (system_info().dwPageSize as usize).max(4096)
}

/// `SYSTEM_INFO.dwAllocationGranularity`: file views start at multiples
/// of this.
pub fn allocation_granularity() -> u64 {
    u64::from(system_info().dwAllocationGranularity).max(1)
}

/// A view of part of a file (`CreateFileMappingW` + `MapViewOfFile`), as
/// `winShmMap` creates for each WAL-index region.  Accessed through
/// [`SharedMemory`] (by `Deref`); unmapped on drop.
#[derive(Debug)]
pub struct ViewMapping {
    mem: SharedMemory,
    view: *mut core::ffi::c_void,
    map: RawHandle,
}

// SAFETY: the view is plain memory, accessed only atomically through
// `mem`; the raw view pointer and mapping handle are only used in Drop.
unsafe impl Send for ViewMapping {}
// SAFETY: as above.
unsafe impl Sync for ViewMapping {}

impl ViewMapping {
    /// Map `len` bytes of the file `h` from `offset`.  The mapping object
    /// covers the file up to `offset + len` (the file must already be that
    /// long unless writable, when Windows extends it); the view starts at
    /// the allocation-granularity boundary below `offset`, as in
    /// `winShmMap`.
    pub fn map(h: RawHandle, offset: u64, len: usize, writable: bool) -> Result<Self, Error> {
        let end = offset + len as u64;
        let protect = if writable {
            PAGE_READWRITE
        } else {
            PAGE_READONLY
        };
        // SAFETY: the security attributes and name may be null.
        let map = unsafe {
            CreateFileMappingW(
                h as HANDLE,
                std::ptr::null(),
                protect,
                (end >> 32) as u32,
                end as u32,
                std::ptr::null(),
            )
        };
        if map == 0 {
            return Err(last_error());
        }
        let shift = offset % allocation_granularity();
        let base = offset - shift;
        let access = if writable {
            FILE_MAP_WRITE | FILE_MAP_READ
        } else {
            FILE_MAP_READ
        };
        // SAFETY: `map` is a valid mapping handle; the range lies within
        // the mapping object's size.
        let v: MEMORY_MAPPED_VIEW_ADDRESS = unsafe {
            MapViewOfFile(
                map,
                access,
                (base >> 32) as u32,
                base as u32,
                len + shift as usize,
            )
        };
        let Some(view) = NonNull::new(v.Value.cast::<u8>()) else {
            let e = last_error();
            let _ = close_handle(map);
            return Err(e);
        };
        // SAFETY: `shift` is less than the mapped length, so the result
        // stays inside the view.
        let start = unsafe { view.as_ptr().add(shift as usize) };
        let start = NonNull::new(start).ok_or(87u32)?;
        // SAFETY: the view is `len + shift` bytes; from `start` there are
        // `len` mapped bytes, aligned to at least 4 (regions are multiples
        // of 32 KiB from a granularity boundary), with the requested
        // protection.  It stays mapped until Drop.
        let mem = unsafe { SharedMemory::new(start, len, writable) };
        Ok(ViewMapping {
            mem,
            view: view.as_ptr().cast(),
            map,
        })
    }
}

impl std::ops::Deref for ViewMapping {
    type Target = SharedMemory;
    fn deref(&self) -> &SharedMemory {
        &self.mem
    }
}

impl Drop for ViewMapping {
    fn drop(&mut self) {
        // SAFETY: `view` is the address MapViewOfFile returned and has not
        // been unmapped; no reference into it outlives `self`.
        unsafe {
            UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: self.view });
        }
        let _ = close_handle(self.map);
    }
}

/// The C runtime's `struct tm`.
#[repr(C)]
#[derive(Default)]
struct Tm {
    tm_sec: i32,
    tm_min: i32,
    tm_hour: i32,
    tm_mday: i32,
    tm_mon: i32,
    tm_year: i32,
    tm_wday: i32,
    tm_yday: i32,
    tm_isdst: i32,
}

extern "C" {
    /// `_localtime64_s` from the C runtime (what `localtime()` calls in
    /// `os_win.c` builds).
    fn _localtime64_s(tm: *mut Tm, t: *const i64) -> i32;
}

/// `localtime(&t)`: the local time of `t` seconds since 1970.
pub fn localtime(t: i64) -> Option<LocalTime> {
    let mut tm = Tm::default();
    // SAFETY: both pointers refer to live locals of the declared types;
    // `_localtime64_s` writes only into `tm`.
    let rc = unsafe { _localtime64_s(&mut tm, &t) };
    if rc != 0 {
        return None;
    }
    Some(LocalTime {
        year: tm.tm_year,
        mon: tm.tm_mon,
        mday: tm.tm_mday,
        hour: tm.tm_hour,
        min: tm.tm_min,
        sec: tm.tm_sec,
    })
}
