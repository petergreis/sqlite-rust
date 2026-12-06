//! The in-memory rollback journal: port of `memjournal.c`.
//!
//! Used for the journals of `:memory:` databases, for
//! `journal_mode=MEMORY`, and to hold statement journals and other
//! non-critical journals in memory until they grow past a threshold, at
//! which point they "spill" into a real file.
//!
//! In C the spill overwrites the `sqlite3_file` object in place with one
//! from the real VFS.  Here a [`Journal`] is an enum that switches from
//! [`Journal::Memory`] to [`Journal::File`].
//!
//! The content is kept, as in C, as a list of fixed-size chunks (1016
//! bytes by default, or the spill size), so memory accounting matches.

use std::sync::Arc;

use super::{os_open, FileName, OpenFlags, SyncFlags, Vfs, VfsFile};
use crate::error::{ErrorCode, Result};
use crate::malloc::MemBuf;

/// `MEMJOURNAL_DFLT_FILECHUNKSIZE`: bytes allocated per chunk by default.
pub const DEFAULT_FILE_CHUNK_SIZE: usize = 1024;

/// Bytes of overhead per chunk in C (`sizeof(FileChunk) - 8`: the `pNext`
/// pointer on a 64-bit machine).
const CHUNK_OVERHEAD: usize = 8;

/// The in-memory part of a journal (`MemJournal`).
#[derive(Debug)]
pub struct MemJournal {
    chunk_size: usize,
    /// `nSpill`: spill to a file past this many bytes; negative: never.
    spill: i64,
    chunks: Vec<MemBuf>,
    /// `endpoint.iOffset`: the size of the journal.
    end: i64,
    flags: OpenFlags,
    vfs: Option<Arc<dyn Vfs>>,
    name: Option<FileName>,
}

impl std::fmt::Debug for dyn Vfs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Vfs({:?})", self.name())
    }
}

impl MemJournal {
    fn new(
        vfs: Option<Arc<dyn Vfs>>,
        name: Option<FileName>,
        flags: OpenFlags,
        spill: i64,
    ) -> Self {
        let chunk_size = if spill > 0 {
            spill as usize
        } else {
            DEFAULT_FILE_CHUNK_SIZE - CHUNK_OVERHEAD
        };
        MemJournal {
            chunk_size,
            spill,
            chunks: Vec::new(),
            end: 0,
            flags,
            vfs,
            name,
        }
    }

    /// `memjrnlRead`.  Unlike a real file, a read past the end leaves `buf`
    /// unchanged.
    fn read(&self, buf: &mut [u8], offset: i64) -> Result<()> {
        if buf.len() as i64 + offset > self.end {
            return Err(ErrorCode::IOERR_SHORT_READ);
        }
        let cs = self.chunk_size as i64;
        let mut i = (offset / cs) as usize;
        let mut in_chunk = (offset % cs) as usize;
        let mut done = 0;
        while done < buf.len() {
            let n = (buf.len() - done).min(self.chunk_size - in_chunk);
            buf[done..done + n].copy_from_slice(&self.chunks[i][in_chunk..in_chunk + n]);
            done += n;
            i += 1;
            in_chunk = 0;
        }
        Ok(())
    }

    /// The in-memory part of `memjrnlWrite`.
    fn write(&mut self, buf: &[u8], offset: i64) -> Result<()> {
        // Only appends happen, except that the atomic-write optimization
        // may rewrite the first 28 bytes.
        debug_assert!(offset <= self.end);
        if offset > 0 && offset != self.end {
            self.truncate(offset);
        }
        if offset == 0 && !self.chunks.is_empty() {
            debug_assert!(self.chunk_size > buf.len());
            self.chunks[0][..buf.len()].copy_from_slice(buf);
            return Ok(());
        }
        let mut rest = buf;
        while !rest.is_empty() {
            let in_chunk = (self.end % self.chunk_size as i64) as usize;
            let n = rest.len().min(self.chunk_size - in_chunk);
            if in_chunk == 0 {
                let c = MemBuf::zeroed(self.chunk_size + CHUNK_OVERHEAD)
                    .map_err(|_| ErrorCode::IOERR_NOMEM)?;
                self.chunks.push(c);
            }
            let last = self.chunks.last_mut().expect("chunk exists");
            last[in_chunk..in_chunk + n].copy_from_slice(&rest[..n]);
            rest = &rest[n..];
            self.end += n as i64;
        }
        Ok(())
    }

    /// `memjrnlTruncate`: shrink only.
    fn truncate(&mut self, size: i64) {
        if size < self.end {
            if size == 0 {
                self.chunks.clear();
            } else {
                // Keep the chunks that hold bytes below `size`.
                let keep = ((size + self.chunk_size as i64 - 1) / self.chunk_size as i64) as usize;
                self.chunks.truncate(keep.max(1));
            }
            self.end = size;
        }
    }
}

/// A journal file: in memory until it spills (see the module docs).
#[derive(Debug)]
pub enum Journal {
    /// Still in memory.
    Memory(MemJournal),
    /// A real file.
    File(Box<dyn VfsFile>),
}

impl std::fmt::Debug for dyn VfsFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("VfsFile")
    }
}

/// `sqlite3JournalOpen`.  `spill` 0: open the real file now; negative:
/// keep everything in memory; positive: keep in memory until the journal
/// grows past `spill` bytes.
pub fn journal_open(
    vfs: Option<Arc<dyn Vfs>>,
    name: Option<FileName>,
    flags: OpenFlags,
    spill: i64,
) -> Result<Box<dyn VfsFile>> {
    debug_assert!(name.is_some() || spill < 0 || flags.contains(OpenFlags::EXCLUSIVE));
    if spill == 0 {
        let vfs = vfs.ok_or(ErrorCode::MISUSE)?;
        let (f, _) = os_open(&*vfs, name.as_ref(), flags)?;
        return Ok(f);
    }
    Ok(Box::new(Journal::Memory(MemJournal::new(
        vfs, name, flags, spill,
    ))))
}

/// `sqlite3MemJournalOpen`: a journal that never leaves memory.
pub fn mem_journal_open() -> Box<dyn VfsFile> {
    Box::new(Journal::Memory(MemJournal::new(
        None,
        None,
        OpenFlags(0),
        -1,
    )))
}

impl Journal {
    /// `memjrnlCreateFile`: move the content into a real file.  On error
    /// the journal stays in memory, intact.
    fn create_file(&mut self) -> Result<()> {
        let Journal::Memory(m) = self else {
            return Ok(());
        };
        let vfs = m.vfs.clone().ok_or(ErrorCode::CANTOPEN)?;
        let (mut real, _) = os_open(&*vfs, m.name.as_ref(), m.flags)?;
        let mut off = 0i64;
        for c in &m.chunks {
            let n = (m.chunk_size as i64).min(m.end - off);
            if n <= 0 {
                break;
            }
            real.write(&c[..n as usize], off)?;
            off += n;
        }
        *self = Journal::File(real);
        Ok(())
    }

    /// `sqlite3JournalCreate`: spill now (for the atomic-write
    /// optimizations).  Only a journal that may spill (`spill > 0`) or a
    /// main journal is affected.
    pub fn journal_create(&mut self) -> Result<()> {
        match self {
            Journal::Memory(m) if m.spill > 0 || m.flags.contains(OpenFlags::MAIN_JOURNAL) => {
                self.create_file()
            }
            _ => Ok(()),
        }
    }
}

impl VfsFile for Journal {
    fn read(&mut self, buf: &mut [u8], offset: i64) -> Result<()> {
        match self {
            Journal::Memory(m) => m.read(buf, offset),
            Journal::File(f) => f.read(buf, offset),
        }
    }

    fn write(&mut self, buf: &[u8], offset: i64) -> Result<()> {
        match self {
            Journal::Memory(m) => {
                if m.spill > 0 && buf.len() as i64 + offset > m.spill {
                    self.create_file()?;
                    self.write(buf, offset)
                } else {
                    m.write(buf, offset)
                }
            }
            Journal::File(f) => f.write(buf, offset),
        }
    }

    fn truncate(&mut self, size: i64) -> Result<()> {
        match self {
            Journal::Memory(m) => {
                m.truncate(size);
                Ok(())
            }
            Journal::File(f) => f.truncate(size),
        }
    }

    fn sync(&mut self, flags: SyncFlags) -> Result<()> {
        match self {
            Journal::Memory(_) => Ok(()),
            Journal::File(f) => f.sync(flags),
        }
    }

    fn file_size(&mut self) -> Result<i64> {
        match self {
            Journal::Memory(m) => Ok(m.end),
            Journal::File(f) => f.file_size(),
        }
    }

    fn lock(&mut self, level: super::LockLevel) -> Result<()> {
        match self {
            Journal::Memory(_) => Ok(()),
            Journal::File(f) => f.lock(level),
        }
    }

    fn unlock(&mut self, level: super::LockLevel) -> Result<()> {
        match self {
            Journal::Memory(_) => Ok(()),
            Journal::File(f) => f.unlock(level),
        }
    }

    fn check_reserved_lock(&mut self) -> Result<bool> {
        match self {
            Journal::Memory(_) => Ok(false),
            Journal::File(f) => f.check_reserved_lock(),
        }
    }

    fn file_control(&mut self, op: &mut super::FileControl) -> Result<()> {
        match self {
            Journal::Memory(_) => Err(ErrorCode::NOTFOUND),
            Journal::File(f) => f.file_control(op),
        }
    }

    fn sector_size(&mut self) -> i32 {
        match self {
            Journal::Memory(_) => super::DEFAULT_SECTOR_SIZE,
            Journal::File(f) => f.sector_size(),
        }
    }

    fn device_characteristics(&mut self) -> super::IoCap {
        match self {
            Journal::Memory(_) => super::IoCap(0),
            Journal::File(f) => f.device_characteristics(),
        }
    }

    fn is_in_memory_journal(&self) -> bool {
        matches!(self, Journal::Memory(_))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pattern(n: usize, seed: u8) -> Vec<u8> {
        (0..n)
            .map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed))
            .collect()
    }

    #[test]
    fn append_read_truncate() {
        let mut j = mem_journal_open();
        assert!(j.is_in_memory_journal());
        let a = pattern(3000, 1);
        j.write(&a[..1000], 0).unwrap();
        j.write(&a[1000..2500], 1000).unwrap();
        j.write(&a[2500..], 2500).unwrap();
        assert_eq!(j.file_size().unwrap(), 3000);
        for (off, len) in [(0, 3000), (1015, 2), (1016, 1016), (5, 2995), (2999, 1)] {
            let mut b = vec![0u8; len];
            j.read(&mut b, off as i64).unwrap();
            assert_eq!(b, &a[off..off + len], "{off} {len}");
        }
        let mut b = [7u8; 4];
        assert_eq!(j.read(&mut b, 2998), Err(ErrorCode::IOERR_SHORT_READ));
        assert_eq!(b, [7; 4], "memjournal leaves the buffer alone");

        j.truncate(1500).unwrap();
        assert_eq!(j.file_size().unwrap(), 1500);
        let mut b = [0u8; 1];
        assert!(j.read(&mut b, 1500).is_err());
        // Writing at a smaller offset truncates first.
        j.write(&[1, 2, 3], 1016).unwrap();
        assert_eq!(j.file_size().unwrap(), 1019);
        let mut b = [0u8; 4];
        j.read(&mut b, 1015).unwrap();
        assert_eq!(b, [a[1015], 1, 2, 3]);
        // Rewrite of the header leaves the size alone.
        j.write(&[9; 28], 0).unwrap();
        assert_eq!(j.file_size().unwrap(), 1019);
        let mut b = [0u8; 29];
        j.read(&mut b, 0).unwrap();
        assert_eq!(&b[..28], &[9; 28]);
        assert_eq!(b[28], a[28]);
        j.truncate(0).unwrap();
        assert_eq!(j.file_size().unwrap(), 0);
        j.write(&[5; 10], 0).unwrap();
        let mut b = [0u8; 10];
        j.read(&mut b, 0).unwrap();
        assert_eq!(b, [5; 10]);
        // Growing via truncate does nothing.
        j.truncate(100).unwrap();
        assert_eq!(j.file_size().unwrap(), 10);
    }

    #[cfg(unix)]
    #[test]
    fn spills_to_disk() {
        let dir = std::env::temp_dir().join(format!("sqlite-rs-mj-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // A main journal copies its database's permissions, so the
        // database must exist (C fails with SQLITE_IOERR_FSTAT otherwise).
        std::fs::write(dir.join("x.db"), b"").unwrap();
        let path = dir.join("x.db-journal");
        let name = FileName::new(std::os::unix::ffi::OsStrExt::as_bytes(path.as_os_str()));
        let vfs = super::super::vfs_find(None).unwrap();
        let flags = OpenFlags::READWRITE | OpenFlags::CREATE | OpenFlags::MAIN_JOURNAL;
        let mut j = journal_open(Some(vfs), Some(name), flags, 1000).unwrap();
        let a = pattern(2500, 3);
        j.write(&a[..600], 0).unwrap();
        j.write(&a[600..1000], 600).unwrap();
        assert!(j.is_in_memory_journal());
        assert!(!path.exists());
        // One byte past the threshold spills.
        j.write(&a[1000..1001], 1000).unwrap();
        assert!(!j.is_in_memory_journal());
        assert_eq!(std::fs::read(&path).unwrap(), &a[..1001]);
        j.write(&a[1001..], 1001).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), a);
        let mut b = vec![0u8; 2500];
        j.read(&mut b, 0).unwrap();
        assert_eq!(b, a);
        drop(j);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn spill_zero_opens_file_directly() {
        #[cfg(unix)]
        {
            let vfs = super::super::vfs_find(None).unwrap();
            let flags = OpenFlags::READWRITE
                | OpenFlags::CREATE
                | OpenFlags::EXCLUSIVE
                | OpenFlags::DELETEONCLOSE
                | OpenFlags::SUBJOURNAL;
            let j = journal_open(Some(vfs), None, flags, 0).unwrap();
            assert!(!j.is_in_memory_journal());
        }
    }

    #[test]
    fn nomem_while_growing() {
        let mut j = mem_journal_open();
        crate::malloc::memdebug_fail(0, 0);
        let r = j.write(&[1; 10], 0);
        crate::malloc::memdebug_fail(-1, 0);
        assert_eq!(r, Err(ErrorCode::IOERR_NOMEM));
        assert_eq!(j.file_size().unwrap(), 0);
    }
}
