//! [`ShmRegion`]: a handle on one region of WAL-index shared memory.
//!
//! In C, `xShmMap` hands back a `void volatile*` and the WAL code reads and
//! writes through it.  Here the region is either a `MAP_SHARED` mapping of
//! the `-shm` file (shared with other processes) or, for the `unix-excl`
//! VFS which needs no cross-process sharing, heap memory.  Either way all
//! access is atomic, because other connections use the memory
//! concurrently.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

use sqlite3_os_sys::shared_mem::SharedMemory;

/// A platform mapping of shared memory (`mmap` on Unix, a file view on
/// Windows), unmapped when dropped.
pub(crate) type Mapping = Box<dyn MappedMemory>;

/// What a [`Mapping`] is: shared memory, unmapped on drop.
pub(crate) trait MappedMemory:
    std::ops::Deref<Target = SharedMemory> + Send + Sync + std::fmt::Debug
{
}

impl<T: std::ops::Deref<Target = SharedMemory> + Send + Sync + std::fmt::Debug> MappedMemory for T {}

/// The memory behind one or more regions.
#[derive(Debug)]
pub(crate) enum ShmMemory {
    /// A mapping of the `-shm` file.
    Mapped(Mapping),
    /// Process-private memory, as `u32` words (native byte order).
    Heap(Box<[AtomicU32]>),
}

impl ShmMemory {
    pub(crate) fn heap(len: usize) -> Self {
        ShmMemory::Heap((0..len.div_ceil(4)).map(|_| AtomicU32::new(0)).collect())
    }
}

/// One `szRegion`-byte region of the WAL index.  Cheap to clone; the memory
/// stays valid as long as any handle exists, even after `xShmUnmap`.
#[derive(Debug, Clone)]
pub struct ShmRegion {
    mem: Arc<ShmMemory>,
    base: usize,
    len: usize,
}

impl ShmRegion {
    pub(crate) fn new(mem: Arc<ShmMemory>, base: usize, len: usize) -> Self {
        ShmRegion { mem, base, len }
    }

    /// A region of `len` zeroed bytes of process-private memory (for a VFS
    /// that keeps its shared memory itself, as the test VFS does).
    pub fn heap(len: usize) -> Self {
        ShmRegion::new(Arc::new(ShmMemory::heap(len)), 0, len)
    }

    /// Size of the region in bytes.
    pub fn len(&self) -> usize {
        self.len
    }

    /// Is the region empty?  (Never, for a region from `xShmMap`.)
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// How many handles share this memory (for a simulated VFS that must
    /// know whether a region is still mapped).
    pub fn handle_count(&self) -> usize {
        Arc::strong_count(&self.mem)
    }

    /// Do two handles refer to the same memory?
    pub fn same_memory(&self, other: &ShmRegion) -> bool {
        Arc::ptr_eq(&self.mem, &other.mem) && self.base == other.base
    }

    fn at(&self, off: usize, size: usize) -> usize {
        assert!(
            off % size == 0 && off.checked_add(size).is_some_and(|e| e <= self.len),
            "shm access of {size} bytes at {off} is out of bounds or misaligned (region {})",
            self.len
        );
        self.base + off
    }

    fn word(words: &[AtomicU32], abs: usize) -> &AtomicU32 {
        &words[abs / 4]
    }

    /// Atomically load the native-endian `u32` at byte `off`.
    pub fn load_u32(&self, off: usize, order: Ordering) -> u32 {
        let abs = self.at(off, 4);
        match &*self.mem {
            ShmMemory::Mapped(m) => m.load_u32(abs, order),
            ShmMemory::Heap(w) => Self::word(w, abs).load(order),
        }
    }

    /// Atomically store a native-endian `u32` at byte `off`.
    pub fn store_u32(&self, off: usize, v: u32, order: Ordering) {
        let abs = self.at(off, 4);
        match &*self.mem {
            ShmMemory::Mapped(m) => m.store_u32(abs, v, order),
            ShmMemory::Heap(w) => Self::word(w, abs).store(v, order),
        }
    }

    /// Atomic compare-and-swap of the `u32` at byte `off`.
    pub fn compare_exchange_u32(&self, off: usize, current: u32, new: u32) -> Result<u32, u32> {
        let abs = self.at(off, 4);
        match &*self.mem {
            ShmMemory::Mapped(m) => m.compare_exchange_u32(abs, current, new),
            ShmMemory::Heap(w) => Self::word(w, abs).compare_exchange(
                current,
                new,
                Ordering::SeqCst,
                Ordering::SeqCst,
            ),
        }
    }

    /// Bit shift of the `u16` at `abs` within its native-endian word.
    fn half_shift(abs: usize) -> u32 {
        let low_half_first = cfg!(target_endian = "little");
        if (abs % 4 == 0) == low_half_first {
            0
        } else {
            16
        }
    }

    /// Atomically load the native-endian `u16` at byte `off`.
    pub fn load_u16(&self, off: usize, order: Ordering) -> u16 {
        let abs = self.at(off, 2);
        match &*self.mem {
            ShmMemory::Mapped(m) => m.load_u16(abs, order),
            ShmMemory::Heap(w) => (Self::word(w, abs).load(order) >> Self::half_shift(abs)) as u16,
        }
    }

    /// Atomically store a native-endian `u16` at byte `off`.
    pub fn store_u16(&self, off: usize, v: u16, order: Ordering) {
        let abs = self.at(off, 2);
        match &*self.mem {
            ShmMemory::Mapped(m) => m.store_u16(abs, v, order),
            ShmMemory::Heap(w) => {
                let sh = Self::half_shift(abs);
                let mask = 0xFFFFu32 << sh;
                update(Self::word(w, abs), order, |x| {
                    (x & !mask) | (u32::from(v) << sh)
                });
            }
        }
    }

    /// Copy bytes out of the region (relaxed, byte by byte).
    pub fn read_bytes(&self, off: usize, out: &mut [u8]) {
        if out.is_empty() {
            return;
        }
        let abs = self.at(off, 1);
        self.at(off + out.len() - 1, 1);
        match &*self.mem {
            ShmMemory::Mapped(m) => m.read_bytes(abs, out),
            ShmMemory::Heap(w) => {
                for (i, b) in out.iter_mut().enumerate() {
                    let a = abs + i;
                    let word = Self::word(w, a).load(Ordering::Relaxed).to_ne_bytes();
                    *b = word[a % 4];
                }
            }
        }
    }

    /// Copy bytes into the region (relaxed, byte by byte).
    pub fn write_bytes(&self, off: usize, data: &[u8]) {
        if data.is_empty() {
            return;
        }
        let abs = self.at(off, 1);
        self.at(off + data.len() - 1, 1);
        match &*self.mem {
            ShmMemory::Mapped(m) => m.write_bytes(abs, data),
            ShmMemory::Heap(w) => {
                for (i, &b) in data.iter().enumerate() {
                    let a = abs + i;
                    update(Self::word(w, a), Ordering::Relaxed, |x| {
                        let mut bytes = x.to_ne_bytes();
                        bytes[a % 4] = b;
                        u32::from_ne_bytes(bytes)
                    });
                }
            }
        }
    }
}

/// Atomically replace `word` with `f` of its value, with `order` for the
/// store.  (A compare-and-swap loop: `fetch_update` is deprecated in newer
/// Rust and its replacement, `try_update`, is not in Rust 1.75.)
fn update(word: &AtomicU32, order: Ordering, f: impl Fn(u32) -> u32) {
    let mut cur = word.load(Ordering::Relaxed);
    while let Err(now) = word.compare_exchange_weak(cur, f(cur), order, Ordering::Relaxed) {
        cur = now;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heap_region_layout_matches_native_memory() {
        let mem = Arc::new(ShmMemory::heap(64));
        let r = ShmRegion::new(Arc::clone(&mem), 32, 32);
        r.store_u32(0, 0x1122_3344, Ordering::SeqCst);
        let mut b = [0u8; 4];
        r.read_bytes(0, &mut b);
        assert_eq!(b, 0x1122_3344u32.to_ne_bytes());
        r.store_u16(4, 0xAABB, Ordering::SeqCst);
        r.store_u16(6, 0xCCDD, Ordering::SeqCst);
        let mut b = [0u8; 4];
        r.read_bytes(4, &mut b);
        let mut want = [0u8; 4];
        want[..2].copy_from_slice(&0xAABBu16.to_ne_bytes());
        want[2..].copy_from_slice(&0xCCDDu16.to_ne_bytes());
        assert_eq!(b, want);
        assert_eq!(r.load_u16(6, Ordering::SeqCst), 0xCCDD);
        r.write_bytes(9, &[1, 2, 3]);
        let mut b = [0u8; 4];
        r.read_bytes(8, &mut b);
        assert_eq!(b, [0, 1, 2, 3]);
        assert_eq!(r.compare_exchange_u32(0, 0x1122_3344, 5), Ok(0x1122_3344));
        assert_eq!(r.load_u32(0, Ordering::SeqCst), 5);
        // The region sees its own slice of the memory only.
        let r0 = ShmRegion::new(mem, 0, 32);
        assert_eq!(r0.load_u32(0, Ordering::SeqCst), 0);
    }

    #[test]
    #[should_panic(expected = "out of bounds")]
    fn heap_region_bounds() {
        let r = ShmRegion::new(Arc::new(ShmMemory::heap(8)), 0, 8);
        r.load_u32(8, Ordering::SeqCst);
    }
}
