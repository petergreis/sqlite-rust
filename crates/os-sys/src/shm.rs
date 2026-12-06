//! Shared-memory mappings for the WAL index (`-shm` file).
//!
//! `os_unix.c` maps the `-shm` file in 32 KiB regions with
//! `mmap(PROT_READ|PROT_WRITE, MAP_SHARED)`, and every connection to the
//! database, in any process, reads and writes the same memory.  The C code
//! uses ordinary loads and stores plus memory barriers.  In Rust, plain
//! access to memory that another process writes concurrently would be a data
//! race, so this module only exposes atomic access: [`SharedMapping::load_u32`]
//! and friends.  Atomic operations on naturally aligned values are what the
//! hardware does for the C code too, so the two interoperate.
//!
//! One hazard cannot be removed: if another process truncates the file
//! below the mapped length, touching the missing pages raises `SIGBUS`.  C
//! SQLite has the same exposure and avoids it by never shrinking a `-shm`
//! file that others may have mapped.  The VFS must follow the same rule.

use std::fs::File;
use std::io;
use std::os::fd::AsRawFd;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicU16, AtomicU32, AtomicU8, Ordering};

/// A `MAP_SHARED` mapping of part of a file.  Unmapped on drop.
#[derive(Debug)]
pub struct SharedMapping {
    ptr: NonNull<u8>,
    len: usize,
    writable: bool,
}

// SAFETY: the mapping is plain memory that is only accessed through atomic
// operations, so it may be used and dropped from any thread.
unsafe impl Send for SharedMapping {}
// SAFETY: as above; every access through &self is atomic.
unsafe impl Sync for SharedMapping {}

impl SharedMapping {
    /// Map `len` bytes of `file` starting at `offset`.  `offset` must be a
    /// multiple of [`crate::page_size`].  The file must already be at least
    /// `offset + len` bytes long.  Read-only mappings need the file open for
    /// reading, writable ones for reading and writing.
    pub fn map(file: &File, offset: u64, len: usize, writable: bool) -> io::Result<Self> {
        if len == 0 || offset % crate::page_size() as u64 != 0 {
            return Err(io::Error::from(io::ErrorKind::InvalidInput));
        }
        let file_len = file.metadata()?.len();
        if offset
            .checked_add(len as u64)
            .map_or(true, |end| end > file_len)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "mapping past end of file",
            ));
        }
        let off = libc::off_t::try_from(offset)
            .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        let prot = if writable {
            libc::PROT_READ | libc::PROT_WRITE
        } else {
            libc::PROT_READ
        };
        // SAFETY: a null hint lets the kernel choose the address, so no
        // existing memory is affected.  `file` is a valid open descriptor
        // for the duration of the call; the mapping keeps its own reference
        // to the file.  Length and offset were checked above.
        let p = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                prot,
                libc::MAP_SHARED,
                file.as_raw_fd(),
                off,
            )
        };
        if p == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        let ptr =
            NonNull::new(p.cast::<u8>()).ok_or_else(|| io::Error::from(io::ErrorKind::Other))?;
        Ok(SharedMapping { ptr, len, writable })
    }

    /// Length of the mapping in bytes.
    pub fn len(&self) -> usize {
        self.len
    }

    /// Always false: empty mappings cannot be created.
    pub fn is_empty(&self) -> bool {
        false
    }

    /// True if the mapping was created writable.
    pub fn is_writable(&self) -> bool {
        self.writable
    }

    fn check(&self, byte_offset: usize, size: usize, store: bool) {
        assert!(
            byte_offset % size == 0 && byte_offset.checked_add(size).is_some_and(|e| e <= self.len),
            "shared-memory access of {size} bytes at {byte_offset} is out of bounds or misaligned (len {})",
            self.len
        );
        assert!(
            !store || self.writable,
            "store to a read-only shared mapping"
        );
    }

    /// A reference to the atomic `T` at `byte_offset`.  Only called with
    /// atomic integer types, after [`Self::check`].
    fn atomic<T>(&self, byte_offset: usize) -> &T {
        // SAFETY: `check` was called by every caller, so `byte_offset` is
        // within the mapping and the result stays inside the same
        // allocation (the mapping).
        let p = unsafe { self.ptr.as_ptr().add(byte_offset) };
        // SAFETY: `p` is in bounds of the live mapping and aligned for T (the
        // mapping is page aligned and `check` required the offset to be a
        // multiple of size_of::<T>()).  T is an atomic integer type, which
        // has the layout of the integer and may alias memory that other
        // processes access atomically.  The reference lives no longer than
        // &self, and the mapping is only unmapped in Drop, which needs
        // &mut self.
        unsafe { &*p.cast::<T>() }
    }

    /// Atomically load the native-endian `u32` at `byte_offset` (which must
    /// be a multiple of 4).
    ///
    /// # Panics
    /// If the access is out of bounds or misaligned.
    pub fn load_u32(&self, byte_offset: usize, order: Ordering) -> u32 {
        self.check(byte_offset, 4, false);
        self.atomic::<AtomicU32>(byte_offset).load(order)
    }

    /// Atomically store a native-endian `u32` at `byte_offset`.
    ///
    /// # Panics
    /// If the access is out of bounds or misaligned, or the mapping is
    /// read-only.
    pub fn store_u32(&self, byte_offset: usize, value: u32, order: Ordering) {
        self.check(byte_offset, 4, true);
        self.atomic::<AtomicU32>(byte_offset).store(value, order);
    }

    /// Atomic compare-and-swap of the `u32` at `byte_offset`.
    ///
    /// # Panics
    /// As for [`SharedMapping::store_u32`].
    pub fn compare_exchange_u32(
        &self,
        byte_offset: usize,
        current: u32,
        new: u32,
    ) -> Result<u32, u32> {
        self.check(byte_offset, 4, true);
        self.atomic::<AtomicU32>(byte_offset).compare_exchange(
            current,
            new,
            Ordering::SeqCst,
            Ordering::SeqCst,
        )
    }

    /// Atomically load the native-endian `u16` at `byte_offset` (the WAL
    /// index hash tables are arrays of `u16`).
    ///
    /// # Panics
    /// If the access is out of bounds or misaligned.
    pub fn load_u16(&self, byte_offset: usize, order: Ordering) -> u16 {
        self.check(byte_offset, 2, false);
        self.atomic::<AtomicU16>(byte_offset).load(order)
    }

    /// Atomically store a native-endian `u16` at `byte_offset`.
    ///
    /// # Panics
    /// As for [`SharedMapping::store_u32`].
    pub fn store_u16(&self, byte_offset: usize, value: u16, order: Ordering) {
        self.check(byte_offset, 2, true);
        self.atomic::<AtomicU16>(byte_offset).store(value, order);
    }

    /// Copy bytes out of the mapping, one relaxed atomic byte load each.
    /// For copying headers; combine with fences and checksums as the WAL
    /// code does.
    ///
    /// # Panics
    /// If the range is out of bounds.
    pub fn read_bytes(&self, byte_offset: usize, out: &mut [u8]) {
        for (i, b) in out.iter_mut().enumerate() {
            self.check(byte_offset + i, 1, false);
            *b = self
                .atomic::<AtomicU8>(byte_offset + i)
                .load(Ordering::Relaxed);
        }
    }

    /// Copy bytes into the mapping, one relaxed atomic byte store each.
    ///
    /// # Panics
    /// If the range is out of bounds or the mapping is read-only.
    pub fn write_bytes(&self, byte_offset: usize, data: &[u8]) {
        for (i, b) in data.iter().enumerate() {
            self.check(byte_offset + i, 1, true);
            self.atomic::<AtomicU8>(byte_offset + i)
                .store(*b, Ordering::Relaxed);
        }
    }
}

impl Drop for SharedMapping {
    fn drop(&mut self) {
        // SAFETY: ptr/len describe a mapping created by mmap in `map` and
        // not yet unmapped.  No references into it can outlive `self`, and
        // `drop` has exclusive access.
        unsafe {
            libc::munmap(self.ptr.as_ptr().cast(), self.len);
        }
    }
}
