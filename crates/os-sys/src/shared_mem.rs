//! Atomic access to memory shared with other processes.
//!
//! [`SharedMemory`] is the part of a shared mapping that the WAL index
//! uses: a base pointer and a length, read and written only through
//! atomic operations, because other processes write the same memory
//! concurrently.  The platform modules create and destroy the mappings
//! ([`crate::shm::SharedMapping`] on Unix, `win::ViewMapping` on
//! Windows) and hand out a `SharedMemory` for access.

use std::ptr::NonNull;
use std::sync::atomic::{AtomicU8, AtomicU16, AtomicU32, AtomicU64, Ordering};

/// A live, page-aligned shared mapping of `len` bytes.  Does not own the
/// mapping: the platform type that contains it unmaps it.
#[derive(Debug)]
pub struct SharedMemory {
    ptr: NonNull<u8>,
    len: usize,
    writable: bool,
}

// SAFETY: the memory is only accessed through atomic operations, so it may
// be used from any thread.
unsafe impl Send for SharedMemory {}
// SAFETY: as above; every access through &self is atomic.
unsafe impl Sync for SharedMemory {}

impl SharedMemory {
    /// Wrap a mapping.
    ///
    /// # Safety
    /// `ptr` must point to `len` bytes of mapped memory, aligned to at
    /// least 4 bytes, that stay mapped (readable, and writable if
    /// `writable`) for as long as the returned value exists, and that are
    /// accessed by anyone else only atomically.
    pub(crate) unsafe fn new(ptr: NonNull<u8>, len: usize, writable: bool) -> Self {
        SharedMemory { ptr, len, writable }
    }

    /// The base pointer (for unmapping).
    #[allow(dead_code)]
    pub(crate) fn as_ptr(&self) -> *mut u8 {
        self.ptr.as_ptr()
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
    /// atomic integer types, after [`Self::check`] (or, for `AtomicU64`,
    /// [`Self::check8`] with the address 8-byte aligned).
    fn atomic<T>(&self, byte_offset: usize) -> &T {
        // SAFETY: `check` was called by every caller, so `byte_offset` is
        // within the mapping and the result stays inside the same
        // allocation (the mapping).
        let p = unsafe { self.ptr.as_ptr().add(byte_offset) };
        // SAFETY: `p` is in bounds of the live mapping and aligned for T (the
        // base is at least 4-byte aligned and `check` required the offset to be a
        // multiple of size_of::<T>(); `check8`'s callers checked the
        // address itself).  T is an atomic integer type, which
        // has the layout of the integer and may alias memory that other
        // processes access atomically.  The reference lives no longer than
        // &self, and the owner unmaps only after dropping this value.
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
    /// As for [`SharedMemory::store_u32`].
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
    /// As for [`SharedMemory::store_u32`].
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
        let mut i = 0;
        let base = self.ptr.as_ptr() as usize;
        while i < out.len() {
            let off = byte_offset + i;
            // (Whole aligned words at once: a page of a memory-mapped
            // database is copied this way.)
            if (base + off) % 8 == 0 && out.len() - i >= 8 {
                self.check8(off);
                let w = self.atomic::<AtomicU64>(off).load(Ordering::Relaxed);
                out[i..i + 8].copy_from_slice(&w.to_ne_bytes());
                i += 8;
            } else {
                self.check(off, 1, false);
                out[i] = self.atomic::<AtomicU8>(off).load(Ordering::Relaxed);
                i += 1;
            }
        }
    }

    /// [`Self::check`] for an 8-byte load whose address (not just offset)
    /// is 8-byte aligned.
    fn check8(&self, byte_offset: usize) {
        assert!(
            byte_offset.checked_add(8).is_some_and(|e| e <= self.len),
            "shared-memory access of 8 bytes at {byte_offset} is out of bounds (len {})",
            self.len
        );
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
