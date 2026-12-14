//! Shared-memory mappings for the WAL index (`-shm` file).
//!
//! `os_unix.c` maps the `-shm` file in 32 KiB regions with
//! `mmap(PROT_READ|PROT_WRITE, MAP_SHARED)`, and every connection to the
//! database, in any process, reads and writes the same memory.  The C code
//! uses ordinary loads and stores plus memory barriers.  In Rust, plain
//! access to memory that another process writes concurrently would be a data
//! race, so this module only exposes atomic access: [`SharedMemory::load_u32`](crate::shared_mem::SharedMemory::load_u32)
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

use crate::shared_mem::SharedMemory;

/// A `MAP_SHARED` mapping of part of a file.  Unmapped on drop.
#[derive(Debug)]
pub struct SharedMapping {
    mem: SharedMemory,
}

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
        // SAFETY: mmap returned a page-aligned mapping of `len` bytes with
        // the requested protection; it stays mapped until Drop, after
        // `mem` is no longer reachable.
        let mem = unsafe { SharedMemory::new(ptr, len, writable) };
        Ok(SharedMapping { mem })
    }
}

impl std::ops::Deref for SharedMapping {
    type Target = SharedMemory;
    fn deref(&self) -> &SharedMemory {
        &self.mem
    }
}

impl Drop for SharedMapping {
    fn drop(&mut self) {
        // SAFETY: the pointer and length describe a mapping created by mmap
        // in `map` and not yet unmapped.  No references into it can outlive
        // `self`, and `drop` has exclusive access.
        unsafe {
            libc::munmap(self.mem.as_ptr().cast(), self.mem.len());
        }
    }
}
