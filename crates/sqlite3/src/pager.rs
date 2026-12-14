//! The pager: port of `pager.c`.
//!
//! The pager sits between the b-tree and the OS layer.  It reads and
//! writes the database in fixed-size pages through the page cache, takes
//! the file locks, and makes transactions atomic and durable with a
//! rollback journal or, in WAL mode, a write-ahead log ([`crate::wal`]).
//!
//! The port follows `pager.c` function by function: the same states
//! (`PAGER_OPEN` ... `PAGER_ERROR`), the same journal format byte for byte
//! (headers, page records, checksums, super-journal pointers), the same
//! order of writes and syncs, and the same recovery rules for hot
//! journals.  A Rust pager and a C pager can therefore share a database and
//! recover each other's journals.
//!
//! # Differences in shape
//!
//! * Pages are [`PageId`] handles into the pager's [`PageCache`]; read and
//!   write their contents with [`Pager::data`] and [`Pager::data_mut`]
//!   (after [`Pager::write`]).  `E` is the per-page extra data
//!   (the b-tree's `MemPage`).
//! * Results are `Result<_, ErrorCode>` instead of `int` codes.
//! * The busy handler and the page re-initialiser are closures.
//! * Memory-mapped I/O (`getPageMMap`): a page fetched from the VFS's
//!   mapping lives outside the cache (with the [`flags::MMAP`](pg::MMAP)
//!   flag), as C's do, and holds a copy of the mapped bytes.
//! * Not ported: the atomic-write and batch-atomic-write optimizations
//!   (off in default builds).
//! * The `sqlite3_backup` objects reading the pager are [`BackupLink`]s:
//!   a page written while a backup runs is queued for it
//!   (`sqlite3BackupUpdate`), to be copied at its next step.

use std::sync::Arc;

use crate::bitvec::Bitvec;
use crate::error::{ErrorCode, Result};
use crate::os::memjournal::{journal_open, mem_journal_open};
use crate::os::{
    AccessCheck, FileControl, FileName, IoCap, LockLevel, OpenFlags, SyncFlags, Vfs, VfsFile,
};
use crate::pcache::{flags as pg, Page, PageCache, PageId, Pgno};
use crate::wal::Wal;

// ---------------------------------------------------------------------------
// Constants (pager.h, pager.c)
// ---------------------------------------------------------------------------

/// `PAGER_OMIT_JOURNAL`: open without a rollback journal.
pub const PAGER_OMIT_JOURNAL: u32 = 0x0001;
/// `PAGER_MEMORY`: an in-memory database.
pub const PAGER_MEMORY: u32 = 0x0002;

/// `PAGER_GET_NOCONTENT`: the caller will overwrite the whole page.
pub const GET_NOCONTENT: u32 = 0x01;
/// `PAGER_GET_READONLY`: read-only access is enough.
pub const GET_READONLY: u32 = 0x02;

/// Journal modes (`PAGER_JOURNALMODE_*`).
pub mod journal_mode {
    /// Return the current mode without changing it.
    pub const QUERY: i32 = -1;
    /// Delete the journal when the transaction ends.
    pub const DELETE: u8 = 0;
    /// Zero the journal header instead of deleting the file.
    pub const PERSIST: u8 = 1;
    /// No journal at all.
    pub const OFF: u8 = 2;
    /// Truncate the journal to zero bytes.
    pub const TRUNCATE: u8 = 3;
    /// Keep the journal in memory.
    pub const MEMORY: u8 = 4;
    /// Write-ahead log.
    pub const WAL: u8 = 5;
}

/// Locking modes (`PAGER_LOCKINGMODE_*`).
pub mod locking_mode {
    /// Return the current mode.
    pub const QUERY: i32 = -1;
    /// Release locks at the end of each transaction.
    pub const NORMAL: i32 = 0;
    /// Keep locks once taken.
    pub const EXCLUSIVE: i32 = 1;
}

/// `PAGER_SYNCHRONOUS_*` levels and other [`Pager::set_flags`] bits.
pub mod pager_flags {
    /// `synchronous=OFF`
    pub const SYNCHRONOUS_OFF: u32 = 0x01;
    /// `synchronous=NORMAL`
    pub const SYNCHRONOUS_NORMAL: u32 = 0x02;
    /// `synchronous=FULL`
    pub const SYNCHRONOUS_FULL: u32 = 0x03;
    /// `synchronous=EXTRA`
    pub const SYNCHRONOUS_EXTRA: u32 = 0x04;
    /// Mask for the level.
    pub const SYNCHRONOUS_MASK: u32 = 0x07;
    /// `PRAGMA fullfsync`
    pub const FULLFSYNC: u32 = 0x08;
    /// `PRAGMA checkpoint_fullfsync`
    pub const CKPT_FULLFSYNC: u32 = 0x10;
    /// `PRAGMA cache_spill`
    pub const CACHESPILL: u32 = 0x20;
}

/// `SAVEPOINT_RELEASE`
pub const SAVEPOINT_RELEASE: i32 = 1;
/// `SAVEPOINT_ROLLBACK`
pub const SAVEPOINT_ROLLBACK: i32 = 2;

/// Pager states (`PAGER_OPEN` ...).
pub mod state {
    /// No lock, nothing cached that can be trusted.
    pub const OPEN: u8 = 0;
    /// A read transaction is open.
    pub const READER: u8 = 1;
    /// A write transaction is open, nothing written yet.
    pub const WRITER_LOCKED: u8 = 2;
    /// The cache has been modified (journal open).
    pub const WRITER_CACHEMOD: u8 = 3;
    /// The database file has been modified.
    pub const WRITER_DBMOD: u8 = 4;
    /// Commit phase one done.
    pub const WRITER_FINISHED: u8 = 5;
    /// An I/O error put the pager in the error state.
    pub const ERROR: u8 = 6;
}
use state::*;

const NO_LOCK: u8 = 0;
const SHARED_LOCK: u8 = 1;
const RESERVED_LOCK: u8 = 2;
#[allow(dead_code)]
const PENDING_LOCK: u8 = 3;
const EXCLUSIVE_LOCK: u8 = 4;
/// `UNKNOWN_LOCK`: the lock state is not known after a failed unlock.
const UNKNOWN_LOCK: u8 = 5;

fn lock_level(l: u8) -> LockLevel {
    match l {
        0 => LockLevel::None,
        1 => LockLevel::Shared,
        2 => LockLevel::Reserved,
        3 => LockLevel::Pending,
        _ => LockLevel::Exclusive,
    }
}

/// `MAX_SECTOR_SIZE`
const MAX_SECTOR_SIZE: u32 = 0x10000;
/// `SQLITE_DEFAULT_PAGE_SIZE`
pub const DEFAULT_PAGE_SIZE: u32 = 4096;

/// The default page size in use: [`DEFAULT_PAGE_SIZE`] unless changed by
/// [`set_default_page_size`].
static DEFAULT_PAGE_SIZE_NOW: std::sync::atomic::AtomicU32 =
    std::sync::atomic::AtomicU32::new(DEFAULT_PAGE_SIZE);

/// Change the page size of new databases, process-wide: what C fixes when
/// it is compiled (`-DSQLITE_DEFAULT_PAGE_SIZE`; SQLite's test program is
/// built with 1024).  `n` must be a power of two from 512 to 8192, or it is
/// ignored.  Meant for tests: set it before any database is opened.
pub fn set_default_page_size(n: u32) {
    if n.is_power_of_two() && (512..=MAX_DEFAULT_PAGE_SIZE).contains(&n) {
        DEFAULT_PAGE_SIZE_NOW.store(n, std::sync::atomic::Ordering::Relaxed);
    }
}

/// The page size of new databases (see [`set_default_page_size`]).
pub fn default_page_size() -> u32 {
    DEFAULT_PAGE_SIZE_NOW.load(std::sync::atomic::Ordering::Relaxed)
}
/// `SQLITE_MAX_DEFAULT_PAGE_SIZE`
pub const MAX_DEFAULT_PAGE_SIZE: u32 = 8192;
/// `SQLITE_MAX_PAGE_SIZE`
pub const MAX_PAGE_SIZE: u32 = 65536;
/// `SQLITE_MAX_PAGE_COUNT`
pub const MAX_PAGE_COUNT: Pgno = 0xfffffffe;
/// `SQLITE_DEFAULT_SYNCHRONOUS` (zero-based)
pub const DEFAULT_SYNCHRONOUS: u32 = 2;
/// `SQLITE_DEFAULT_JOURNAL_SIZE_LIMIT`
pub const DEFAULT_JOURNAL_SIZE_LIMIT: i64 = -1;
/// `SQLITE_STMTJRNL_SPILL`: statement journals spill to disk past this.
pub const STMTJRNL_SPILL: i64 = 64 * 1024;
/// `PENDING_BYTE`
pub const PENDING_BYTE: i64 = 0x4000_0000;
/// `SQLITE_VERSION_NUMBER`, written into the database header on commit.
const VERSION_NUMBER: u32 = crate::SQLITE_VERSION_NUMBER as u32;

const SPILLFLAG_OFF: u8 = 0x01;
const SPILLFLAG_ROLLBACK: u8 = 0x02;
const SPILLFLAG_NOSYNC: u8 = 0x04;

const PAGER_STAT_HIT: usize = 0;
const PAGER_STAT_MISS: usize = 1;
const PAGER_STAT_WRITE: usize = 2;
const PAGER_STAT_SPILL: usize = 3;

/// `aJournalMagic`
pub const JOURNAL_MAGIC: [u8; 8] = [0xd9, 0xd5, 0x05, 0xf9, 0x20, 0xa1, 0x63, 0xd7];

/// `SQLITE_FCNTL_SYNC`
const FCNTL_SYNC: i32 = 21;

/// `WAL_SAVEPOINT_NDATA`
pub const WAL_SAVEPOINT_NDATA: usize = 4;

fn get4(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}
fn put4(b: &mut [u8], v: u32) {
    b[..4].copy_from_slice(&v.to_be_bytes());
}

/// `read32bits`
fn read32bits(fd: &mut dyn VfsFile, offset: i64) -> Result<u32> {
    let mut ac = [0u8; 4];
    fd.read(&mut ac, offset)?;
    Ok(get4(&ac))
}

/// `write32bits`
fn write32bits(fd: &mut dyn VfsFile, offset: i64, val: u32) -> Result<()> {
    fd.write(&val.to_be_bytes(), offset)
}

/// `sqlite3SectorSize`
pub fn sector_size_of(f: &mut dyn VfsFile) -> u32 {
    let r = f.sector_size();
    if r < 32 {
        512
    } else if r as u32 > MAX_SECTOR_SIZE {
        MAX_SECTOR_SIZE
    } else {
        r as u32
    }
}

/// `pagerIsSuperJrnlName`
fn is_super_jrnl_name(z: &[u8]) -> bool {
    let n = z.len();
    if n < 12 {
        return false;
    }
    if &z[n - 12..n - 9] != b"-mj" {
        return false;
    }
    if z[n - 3] != b'9' {
        return false;
    }
    z[n - 9..].iter().all(u8::is_ascii_hexdigit)
}

/// `readSuperJournal`: the super-journal name recorded at the end of a
/// journal, if there is a valid one.
fn read_super_journal(jrnl: &mut dyn VfsFile, n_super: u64) -> Result<Option<Vec<u8>>> {
    let sz_j = jrnl.file_size()?;
    if sz_j < 16 {
        return Ok(None);
    }
    let len = read32bits(jrnl, sz_j - 16)?;
    if u64::from(len) >= n_super || i64::from(len) > sz_j - 16 || len == 0 {
        return Ok(None);
    }
    let mut cksum = read32bits(jrnl, sz_j - 12)?;
    let mut magic = [0u8; 8];
    jrnl.read(&mut magic, sz_j - 8)?;
    let mut z = vec![0u8; len as usize];
    jrnl.read(&mut z, sz_j - 16 - i64::from(len))?;
    for &c in &z {
        // C sums `char`, which is signed on most platforms.
        cksum = cksum.wrapping_sub(c as i8 as i32 as u32);
    }
    // The name ends at the first NUL, as in C.
    let name_len = z.iter().position(|&c| c == 0).unwrap_or(z.len());
    z.truncate(name_len);
    if !is_super_jrnl_name(&z) || cksum != 0 || magic != JOURNAL_MAGIC {
        return Ok(None);
    }
    Ok(Some(z))
}

/// `PagerSavepoint`
#[derive(Debug)]
struct Savepoint {
    i_offset: i64,
    i_hdr_offset: i64,
    in_savepoint: Bitvec,
    n_orig: Pgno,
    i_sub_rec: u32,
    truncate_on_release: bool,
    wal_data: [u32; WAL_SAVEPOINT_NDATA],
}

/// Called with a page whose content was reloaded (`xReiniter`).
pub type Reiniter<E> = Box<dyn FnMut(&mut Page<E>) + Send>;
/// The busy handler: return true to retry.
pub type BusyHandler = Box<dyn FnMut() -> bool + Send>;

/// What a running backup shares with the pager it reads
/// (`sqlite3_backup`'s `iNext` and the page updates it has yet to copy).
#[derive(Debug, Default)]
pub struct BackupProgress {
    /// `iNext`: the next page the backup copies (pages before it are
    /// copied: a change to them is queued in `updates`).
    pub i_next: Pgno,
    /// `isFatalError(p->rc)`: the backup failed; no more updates.
    pub fatal: bool,
    /// Pages written since they were copied, with their new contents.
    pub updates: Vec<(Pgno, Vec<u8>)>,
}

/// A backup reading a pager (an entry of C's `pBackup` list).
pub type BackupLink = Arc<std::sync::Mutex<BackupProgress>>;

/// A pager (`Pager`).
pub struct Pager<E: Default + Send + 'static = ()> {
    /// The connection's interrupt flag for the checkpoint of a close
    /// ([`Pager::close`]).
    pub close_interrupt: Option<crate::connection::InterruptHandle>,
    /// `pBackup`: the backups reading this pager.
    backups: Vec<BackupLink>,
    vfs: Arc<dyn Vfs>,
    exclusive_mode: bool,
    journal_mode: u8,
    use_journal: bool,
    no_sync: bool,
    full_sync: bool,
    extra_sync: bool,
    sync_flags: u32,
    wal_sync_flags: u32,
    temp_file: bool,
    no_lock: bool,
    read_only: bool,
    mem_db: bool,
    mem_vfs: bool,

    e_state: u8,
    e_lock: u8,
    change_count_done: bool,
    set_super: bool,
    do_not_spill: u8,
    subj_in_memory: bool,
    has_held_shared_lock: bool,
    db_size: Pgno,
    db_orig_size: Pgno,
    db_file_size: Pgno,
    db_hint_size: Pgno,
    err_code: ErrorCode,
    n_rec: u32,
    cksum_init: u32,
    n_sub_rec: u32,
    in_journal: Option<Bitvec>,
    fd: Option<Box<dyn VfsFile>>,
    jfd: Option<Box<dyn VfsFile>>,
    sjfd: Option<Box<dyn VfsFile>>,
    journal_off: i64,
    journal_hdr: i64,
    savepoints: Vec<Savepoint>,
    data_version: u32,
    db_file_vers: [u8; 16],

    n_extra: usize,
    n_reserve: i16,
    vfs_flags: OpenFlags,
    sector_size: u32,
    mx_pgno: Pgno,
    lck_pgno: Pgno,
    page_size: i64,
    journal_size_limit: i64,
    filename: FileName,
    journal: Vec<u8>,
    wal_name: Vec<u8>,
    busy_handler: Option<BusyHandler>,
    stat: [u32; 4],
    /// `nRead` (C keeps it in test builds): pages read from the database.
    n_read: i32,
    reiniter: Option<Reiniter<E>>,
    tmp_space: Vec<u8>,
    pcache: PageCache<E>,
    wal: Option<Wal>,
    sz_mmap: i64,
    /// `bUseFetch`: pages may come from the VFS's memory mapping.
    use_fetch: bool,
    /// `nMmapOut`: memory-mapped pages referenced.
    n_mmap_out: i32,
    closed: bool,
}

impl<E: Default + Send + 'static> Drop for Pager<E> {
    fn drop(&mut self) {
        let _ = self.close_inner(false);
    }
}

impl<E: Default + Send + 'static> std::fmt::Debug for Pager<E> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pager")
            .field("filename", &String::from_utf8_lossy(&self.filename.path))
            .field("state", &self.e_state)
            .field("lock", &self.e_lock)
            .field("journal_mode", &self.journal_mode)
            .field("db_size", &self.db_size)
            .finish_non_exhaustive()
    }
}

fn is_open(f: &Option<Box<dyn VfsFile>>) -> bool {
    f.is_some()
}

impl<E: Default + Send + 'static> Pager<E> {
    // -----------------------------------------------------------------
    // Small helpers
    // -----------------------------------------------------------------

    fn use_wal(&self) -> bool {
        self.wal.is_some()
    }

    fn jhdr_sz(&self) -> i64 {
        i64::from(self.sector_size)
    }

    fn jpg_sz(&self) -> i64 {
        self.page_size + 8
    }

    fn fd(&mut self) -> &mut dyn VfsFile {
        self.fd.as_deref_mut().expect("database file is open")
    }

    fn jfd(&mut self) -> &mut dyn VfsFile {
        self.jfd.as_deref_mut().expect("journal is open")
    }

    fn device_characteristics(&mut self) -> IoCap {
        match self.fd.as_deref_mut() {
            Some(f) => f.device_characteristics(),
            None => IoCap(0),
        }
    }

    /// The open database file, if any (`sqlite3PagerFile`).
    pub fn file_mut(&mut self) -> Option<&mut (dyn crate::os::VfsFile + 'static)> {
        self.fd.as_deref_mut()
    }

    /// `sqlite3OsFileControl` on the database file (`sqlite3_file_control`):
    /// `SQLITE_NOTFOUND` without one.
    pub fn file_control(&mut self, op: &mut FileControl) -> Result<()> {
        match self.fd.as_deref_mut() {
            Some(f) => f.file_control(op),
            None => Err(ErrorCode::NOTFOUND),
        }
    }

    // -----------------------------------------------------------------
    // Locks (pagerUnlockDb, pagerLockDb, pager_wait_on_lock)
    // -----------------------------------------------------------------

    /// `pagerUnlockDb`
    fn unlock_db(&mut self, e_lock: u8) -> Result<()> {
        let mut rc = Ok(());
        if is_open(&self.fd) {
            if !self.no_lock {
                rc = self.fd().unlock(lock_level(e_lock));
            }
            if self.e_lock != UNKNOWN_LOCK {
                self.e_lock = e_lock;
            }
        }
        self.change_count_done = self.temp_file;
        rc
    }

    /// `pagerLockDb`
    fn lock_db(&mut self, e_lock: u8) -> Result<()> {
        let mut rc = Ok(());
        if self.e_lock < e_lock || self.e_lock == UNKNOWN_LOCK {
            if !self.no_lock {
                rc = self.fd().lock(lock_level(e_lock));
            }
            if rc.is_ok() && (self.e_lock != UNKNOWN_LOCK || e_lock == EXCLUSIVE_LOCK) {
                self.e_lock = e_lock;
            }
        }
        rc
    }

    /// `pager_wait_on_lock`
    fn wait_on_lock(&mut self, locktype: u8) -> Result<()> {
        loop {
            let rc = self.lock_db(locktype);
            if rc == Err(ErrorCode::BUSY) {
                if let Some(h) = self.busy_handler.as_mut() {
                    if h() {
                        continue;
                    }
                }
            }
            return rc;
        }
    }

    // -----------------------------------------------------------------
    // Savepoint bookkeeping
    // -----------------------------------------------------------------

    /// `subjRequiresPage`
    fn subj_requires_page(&mut self, pgno: Pgno) -> bool {
        for i in 0..self.savepoints.len() {
            let p = &self.savepoints[i];
            if p.n_orig >= pgno && !p.in_savepoint.test(pgno) {
                for q in &mut self.savepoints[i + 1..] {
                    q.truncate_on_release = false;
                }
                return true;
            }
        }
        false
    }

    /// `addToSavepointBitvecs`
    fn add_to_savepoint_bitvecs(&mut self, pgno: Pgno) {
        for p in &mut self.savepoints {
            if pgno <= p.n_orig {
                p.in_savepoint.set(pgno);
            }
        }
    }

    /// `releaseAllSavepoints`
    fn release_all_savepoints(&mut self) {
        self.savepoints.clear();
        let sj_in_memory = self.sjfd.as_ref().is_some_and(|f| f.is_in_memory_journal());
        if !self.exclusive_mode || sj_in_memory {
            self.sjfd = None;
        }
        self.n_sub_rec = 0;
    }

    // -----------------------------------------------------------------
    // Journal headers
    // -----------------------------------------------------------------

    /// `journalHdrOffset`
    fn journal_hdr_offset(&self) -> i64 {
        let c = self.journal_off;
        if c != 0 {
            ((c - 1) / self.jhdr_sz() + 1) * self.jhdr_sz()
        } else {
            0
        }
    }

    /// `zeroJournalHdr`
    fn zero_journal_hdr(&mut self, do_truncate: bool) -> Result<()> {
        if self.journal_off == 0 {
            return Ok(());
        }
        let limit = self.journal_size_limit;
        if do_truncate || limit == 0 {
            self.jfd().truncate(0)?;
        } else {
            self.jfd().write(&[0u8; 28], 0)?;
        }
        if !self.no_sync {
            let f = SyncFlags(SyncFlags::DATAONLY.0 | self.sync_flags);
            crate::os::os_sync(self.jfd(), f)?;
        }
        if limit > 0 {
            let sz = self.jfd().file_size()?;
            if sz > limit {
                self.jfd().truncate(limit)?;
            }
        }
        Ok(())
    }

    /// `writeJournalHdr`
    fn write_journal_hdr(&mut self) -> Result<()> {
        let mut n_header = self.page_size as u32;
        if i64::from(n_header) > self.jhdr_sz() {
            n_header = self.jhdr_sz() as u32;
        }
        let off = self.journal_off;
        for sp in &mut self.savepoints {
            if sp.i_hdr_offset == 0 {
                sp.i_hdr_offset = off;
            }
        }
        self.journal_off = self.journal_hdr_offset();
        self.journal_hdr = self.journal_off;

        let safe_append = self.device_characteristics().contains(IoCap::SAFE_APPEND);
        let mut hdr = std::mem::take(&mut self.tmp_space);
        if self.no_sync || self.journal_mode == journal_mode::MEMORY || safe_append {
            hdr[..8].copy_from_slice(&JOURNAL_MAGIC);
            put4(&mut hdr[8..], 0xffff_ffff);
        } else {
            hdr[..12].fill(0);
        }
        if self.journal_mode != journal_mode::MEMORY {
            let mut b = [0u8; 4];
            crate::random::randomness(&mut b);
            self.cksum_init = u32::from_ne_bytes(b);
        }
        put4(&mut hdr[12..], self.cksum_init);
        put4(&mut hdr[16..], self.db_orig_size);
        put4(&mut hdr[20..], self.sector_size);
        put4(&mut hdr[24..], self.page_size as u32);
        hdr[28..n_header as usize].fill(0);

        let mut rc = Ok(());
        let mut n_write = 0i64;
        while rc.is_ok() && n_write < self.jhdr_sz() {
            let off = self.journal_off;
            rc = self
                .jfd
                .as_deref_mut()
                .expect("journal open")
                .write(&hdr[..n_header as usize], off);
            self.journal_off += i64::from(n_header);
            n_write += i64::from(n_header);
        }
        self.tmp_space = hdr;
        rc
    }

    /// `readJournalHdr`.  `Err(DONE)` means no further valid header.
    fn read_journal_hdr(&mut self, is_hot: bool, journal_size: i64) -> Result<(u32, u32)> {
        self.journal_off = self.journal_hdr_offset();
        if self.journal_off + self.jhdr_sz() > journal_size {
            return Err(ErrorCode::DONE);
        }
        let hdr_off = self.journal_off;
        if is_hot || hdr_off != self.journal_hdr {
            let mut magic = [0u8; 8];
            self.jfd().read(&mut magic, hdr_off)?;
            if magic != JOURNAL_MAGIC {
                return Err(ErrorCode::DONE);
            }
        }
        let n_rec = read32bits(self.jfd(), hdr_off + 8)?;
        self.cksum_init = read32bits(self.jfd(), hdr_off + 12)?;
        let db_size = read32bits(self.jfd(), hdr_off + 16)?;

        if self.journal_off == 0 {
            let sector = read32bits(self.jfd(), hdr_off + 20)?;
            let mut page = read32bits(self.jfd(), hdr_off + 24)?;
            if page == 0 {
                page = self.page_size as u32;
            }
            if page < 512
                || sector < 32
                || page > MAX_PAGE_SIZE
                || sector > MAX_SECTOR_SIZE
                || (page - 1) & page != 0
                || (sector - 1) & sector != 0
            {
                return Err(ErrorCode::DONE);
            }
            let mut ps = page;
            self.set_page_size(&mut ps, -1)?;
            self.sector_size = sector;
        }
        self.journal_off += self.jhdr_sz();
        Ok((n_rec, db_size))
    }

    /// `writeSuperJournal`
    fn write_super_journal(&mut self, z_super: Option<&[u8]>) -> Result<()> {
        let Some(z) = z_super else { return Ok(()) };
        if self.journal_mode == journal_mode::MEMORY || !is_open(&self.jfd) {
            return Ok(());
        }
        self.set_super = true;
        let mut cksum: u32 = 0;
        for &c in z {
            cksum = cksum.wrapping_add(c as i8 as i32 as u32);
        }
        if self.full_sync {
            self.journal_off = self.journal_hdr_offset();
        }
        let hdr_off = self.journal_off;
        let n = z.len() as i64;
        let sj = self.lck_pgno;
        let j = self.jfd();
        write32bits(j, hdr_off, sj)?;
        j.write(z, hdr_off + 4)?;
        write32bits(j, hdr_off + 4 + n, n as u32)?;
        write32bits(j, hdr_off + 4 + n + 4, cksum)?;
        j.write(&JOURNAL_MAGIC, hdr_off + 4 + n + 8)?;
        self.journal_off += n + 20;
        let off = self.journal_off;
        let sz = self.jfd().file_size()?;
        if sz > off {
            self.jfd().truncate(off)?;
        }
        Ok(())
    }

    // -----------------------------------------------------------------
    // Reset, unlock, error, end of transaction
    // -----------------------------------------------------------------

    /// `pager_reset`
    fn reset(&mut self) {
        self.data_version = self.data_version.wrapping_add(1);
        self.backup_restart();
        self.pcache.clear();
    }

    /// `sqlite3BackupRestart`: the backups reading this pager start again.
    fn backup_restart(&mut self) {
        for b in &self.backups {
            let mut b = b.lock().unwrap_or_else(|e| e.into_inner());
            b.i_next = 1;
            b.updates.clear();
        }
    }

    /// `sqlite3BackupUpdate`: page `pgno` changed to `data`; a backup that
    /// already copied it gets the new contents.
    fn backup_update(&mut self, pgno: Pgno, data: &[u8]) {
        for b in &self.backups {
            let mut b = b.lock().unwrap_or_else(|e| e.into_inner());
            if !b.fatal && pgno < b.i_next {
                b.updates.retain(|(p, _)| *p != pgno);
                b.updates.push((pgno, data.to_vec()));
            }
        }
    }

    /// `attachBackupObject`: a backup reads this pager from now on.
    pub fn attach_backup(&mut self, link: BackupLink) {
        self.backups.insert(0, link);
    }

    /// Detach backup `link` (`sqlite3_backup_finish`).
    pub fn detach_backup(&mut self, link: &BackupLink) {
        self.backups.retain(|b| !Arc::ptr_eq(b, link));
    }

    /// `sqlite3PagerDataVersion`
    pub fn data_version(&self) -> u32 {
        self.data_version
    }

    /// `pager_unlock`
    fn pager_unlock(&mut self) {
        self.in_journal = None;
        self.release_all_savepoints();

        if self.use_wal() {
            if self.e_state == ERROR {
                let fd = self.fd.as_deref_mut().expect("db open");
                let _ = self.wal.as_mut().expect("wal").end_write(fd);
            }
            let fd = self.fd.as_deref_mut().expect("db open");
            self.wal.as_mut().expect("wal").end_read(fd);
            self.e_state = OPEN;
        } else if !self.exclusive_mode {
            let i_dc = self.device_characteristics();
            if !i_dc.contains(IoCap::UNDELETABLE_WHEN_OPEN) || 1 != (self.journal_mode & 5) {
                self.jfd = None;
            }
            let rc = self.unlock_db(NO_LOCK);
            if rc.is_err() && self.e_state == ERROR {
                self.e_lock = UNKNOWN_LOCK;
            }
            self.e_state = OPEN;
        }

        if !self.err_code.is_ok() {
            if !self.temp_file {
                self.reset();
                self.change_count_done = false;
                self.e_state = OPEN;
            } else {
                self.e_state = if is_open(&self.jfd) { OPEN } else { READER };
            }
            self.unmap_if_fetching();
            self.err_code = ErrorCode::OK;
        }
        self.journal_off = 0;
        self.journal_hdr = 0;
        self.set_super = false;
    }

    /// `pager_error`: an I/O error or disk-full puts the pager into the
    /// error state.
    fn pager_error(&mut self, rc: Result<()>) -> Result<()> {
        if let Err(e) = rc {
            let p = e.primary();
            if p == ErrorCode::FULL || p == ErrorCode::IOERR {
                self.err_code = e;
                self.e_state = ERROR;
            }
        }
        rc
    }

    /// `pagerFlushOnCommit`
    fn flush_on_commit(&mut self, commit: bool) -> bool {
        if !self.temp_file {
            return true;
        }
        if !commit {
            return false;
        }
        if !is_open(&self.fd) {
            return false;
        }
        self.pcache.percent_dirty() >= 25
    }

    /// `pager_end_transaction`
    fn end_transaction(&mut self, has_super: bool, commit: bool) -> Result<()> {
        if self.e_state < WRITER_LOCKED && self.e_lock < RESERVED_LOCK {
            return Ok(());
        }
        self.release_all_savepoints();
        let mut rc = Ok(());
        let mut rc2 = Ok(());
        if is_open(&self.jfd) {
            if self.jfd.as_ref().expect("open").is_in_memory_journal() {
                self.jfd = None;
            } else if self.journal_mode == journal_mode::TRUNCATE {
                if self.journal_off != 0 {
                    rc = self.jfd().truncate(0);
                    if rc.is_ok() && self.full_sync {
                        let f = SyncFlags(self.sync_flags);
                        rc = crate::os::os_sync(self.jfd(), f);
                    }
                }
                self.journal_off = 0;
            } else if self.journal_mode == journal_mode::PERSIST
                || (self.exclusive_mode && self.journal_mode < journal_mode::WAL)
            {
                rc = self.zero_journal_hdr(has_super || self.temp_file);
                self.journal_off = 0;
            } else {
                let delete = !self.temp_file;
                self.jfd = None;
                if delete {
                    rc = self.vfs.delete(&self.journal, self.extra_sync);
                }
            }
        }

        self.in_journal = None;
        self.n_rec = 0;
        if rc.is_ok() {
            if self.mem_db || self.flush_on_commit(commit) {
                self.pcache.clean_all();
            } else {
                self.pcache.clear_writable();
            }
            self.pcache.truncate(self.db_size);
        }

        if self.use_wal() {
            let fd = self.fd.as_deref_mut().expect("db open");
            rc2 = self.wal.as_mut().expect("wal").end_write(fd);
        } else if rc.is_ok() && commit && self.db_file_size > self.db_size {
            rc = self.truncate_file(self.db_size);
        }

        if rc.is_ok() && commit {
            rc = match self.file_control(&mut FileControl::CommitPhaseTwo) {
                Err(ErrorCode::NOTFOUND) => Ok(()),
                r => r,
            };
        }

        if !self.exclusive_mode && (!self.use_wal() || self.wal_exclusive_mode(0) != 0) {
            rc2 = self.unlock_db(SHARED_LOCK);
        }
        self.e_state = READER;
        self.set_super = false;
        rc.and(rc2)
    }

    fn wal_exclusive_mode(&mut self, op: i32) -> i32 {
        let fd = self.fd.as_deref_mut().expect("db open");
        self.wal.as_mut().expect("wal").exclusive_mode(fd, op)
    }

    /// `pagerUnlockAndRollback`
    fn unlock_and_rollback(&mut self) {
        if self.e_state != ERROR && self.e_state != OPEN {
            if self.e_state >= WRITER_LOCKED {
                crate::malloc::begin_benign_malloc();
                let _ = self.rollback();
                crate::malloc::end_benign_malloc();
            } else if !self.exclusive_mode {
                let _ = self.end_transaction(false, false);
            }
        } else if self.e_state == ERROR
            && self.journal_mode == journal_mode::MEMORY
            && is_open(&self.jfd)
        {
            // Roll back the in-memory journal so that the cached pages
            // are correct for a temp database that is kept open.
            let err = self.err_code;
            let e_lock = self.e_lock;
            self.e_state = OPEN;
            self.err_code = ErrorCode::OK;
            self.e_lock = EXCLUSIVE_LOCK;
            let _ = self.playback(true);
            self.err_code = err;
            self.e_lock = e_lock;
        }
        self.pager_unlock();
    }

    // -----------------------------------------------------------------
    // Playback
    // -----------------------------------------------------------------

    /// `pager_cksum`
    fn cksum(&self, data: &[u8]) -> u32 {
        let mut ck = self.cksum_init;
        let mut i = self.page_size - 200;
        while i > 0 {
            ck = ck.wrapping_add(u32::from(data[i as usize]));
            i -= 200;
        }
        ck
    }

    /// `pager_playback_one_page`.  `Err(DONE)` ends playback.
    fn playback_one_page(
        &mut self,
        offset: &mut i64,
        mut done: Option<&mut Bitvec>,
        is_main: bool,
        is_savepnt: bool,
    ) -> Result<()> {
        let ps = self.page_size as usize;
        let mut data = std::mem::take(&mut self.tmp_space);
        let res = (|| {
            let jfd = if is_main {
                self.jfd.as_deref_mut()
            } else {
                self.sjfd.as_deref_mut()
            }
            .expect("journal open");
            let pgno = read32bits(jfd, *offset)?;
            jfd.read(&mut data[..ps], *offset + 4)?;
            *offset += self.page_size + 4 + if is_main { 4 } else { 0 };

            if pgno == 0 || pgno == self.lck_pgno {
                return Err(ErrorCode::DONE);
            }
            if pgno > self.db_size || done.as_ref().is_some_and(|d| d.test(pgno)) {
                return Ok(());
            }
            if is_main {
                let ck = read32bits(jfd, *offset - 4)?;
                if !is_savepnt && self.cksum(&data[..ps]) != ck {
                    return Err(ErrorCode::DONE);
                }
            }
            if let Some(d) = done.as_deref_mut() {
                d.set(pgno);
            }
            if pgno == 1 && i16::from(data[20]) != self.n_reserve {
                self.n_reserve = i16::from(data[20]);
            }

            let mut write_rc = Ok(());
            let mut pg = if self.use_wal() {
                None
            } else {
                self.lookup(pgno)
            };
            let is_synced = if is_main {
                self.no_sync || *offset <= self.journal_hdr
            } else {
                pg.map_or(true, |p| self.pcache.page(p).flags() & pg::NEED_SYNC == 0)
            };
            if is_open(&self.fd)
                && (self.e_state >= WRITER_DBMOD || self.e_state == OPEN)
                && is_synced
            {
                let ofst = i64::from(pgno - 1) * self.page_size;
                // (A failed write still updates the cached page below, and
                // releases it, before the error is returned.)
                write_rc = self.fd().write(&data[..ps], ofst);
                if pgno > self.db_file_size {
                    self.db_file_size = pgno;
                }
                self.backup_update(pgno, &data[..ps]);
            } else if !is_main && pg.is_none() {
                // A page that was spilled while a savepoint was open: load
                // it into the cache so the rollback can be applied to it.
                self.do_not_spill |= SPILLFLAG_ROLLBACK;
                let r = self.get(pgno, 1);
                self.do_not_spill &= !SPILLFLAG_ROLLBACK;
                let p = r?;
                self.pcache.make_dirty(p);
                pg = Some(p);
            }
            if let Some(p) = pg {
                let page = self.pcache.page_mut(p);
                page.data[..ps].copy_from_slice(&data[..ps]);
                if let Some(r) = self.reiniter.as_mut() {
                    r(self.pcache.page_mut(p));
                }
                if pgno == 1 {
                    self.db_file_vers.copy_from_slice(&data[24..40]);
                }
                self.pcache.release(p);
            }
            write_rc
        })();
        self.tmp_space = data;
        res
    }

    /// `pager_delsuper`: delete a super-journal if no journal still refers
    /// to it.
    fn delete_super(&mut self, z_super: &[u8]) -> Result<()> {
        if !is_super_jrnl_name(z_super) {
            return Ok(());
        }
        let vfs = Arc::clone(&self.vfs);
        let flags = OpenFlags::READONLY | OpenFlags::SUPER_JOURNAL;
        let (mut sup, _) = crate::os::os_open(&*vfs, Some(&FileName::new(z_super)), flags)?;
        let n = sup.file_size()?;
        let mut content = vec![0u8; n as usize];
        sup.read(&mut content, 0)?;
        let mut seen = false;
        // NUL-separated names.
        let mut start = 0usize;
        while start < content.len() {
            let end = content[start..]
                .iter()
                .position(|&c| c == 0)
                .map_or(content.len(), |e| start + e);
            let name = &content[start..end];
            if name == self.journal.as_slice() {
                seen = true;
            } else if vfs.access(name, AccessCheck::Exists)? {
                let (mut j, _) = crate::os::os_open(&*vfs, Some(&FileName::new(name)), flags)?;
                let sp = read_super_journal(&mut *j, 1 + vfs.max_pathname() as u64)?;
                drop(j);
                if sp.as_deref() == Some(z_super) {
                    // Another journal still needs the super-journal.
                    return Ok(());
                }
            }
            start = end + 1;
        }
        drop(sup);
        if seen {
            vfs.delete(z_super, false)?;
        }
        Ok(())
    }

    /// `pager_truncate`: make the database file `n_page` pages long.
    fn truncate_file(&mut self, n_page: Pgno) -> Result<()> {
        if is_open(&self.fd) && (self.e_state >= WRITER_DBMOD || self.e_state == OPEN) {
            let sz_page = self.page_size;
            let current = self.fd().file_size()?;
            let new_size = sz_page * i64::from(n_page);
            if current != new_size {
                if current > new_size {
                    self.fd().truncate(new_size)?;
                } else if current + sz_page <= new_size {
                    let zero = vec![0u8; sz_page as usize];
                    crate::os::os_file_control_hint(
                        self.fd(),
                        &mut FileControl::SizeHint(new_size),
                    );
                    self.fd().write(&zero, new_size - sz_page)?;
                }
                self.db_file_size = n_page;
            }
        }
        Ok(())
    }

    /// `setSectorSize`
    fn set_sector_size(&mut self) {
        if self.temp_file
            || self
                .device_characteristics()
                .contains(IoCap::POWERSAFE_OVERWRITE)
        {
            self.sector_size = 512;
        } else {
            self.sector_size = sector_size_of(self.fd());
        }
    }

    /// `pager_playback`: roll back the main journal (a hot journal if
    /// `is_hot`).
    fn playback(&mut self, is_hot: bool) -> Result<()> {
        let saved_page_size = self.page_size as u32;
        let mut z_super: Option<Vec<u8>> = None;
        let mut res = true;
        let mut n_playback = 0;
        let rc: Result<()> = (|| {
            let sz_j = self.jfd().file_size()?;
            let mxp = 1 + self.vfs.max_pathname() as u64;
            z_super = read_super_journal(self.jfd(), mxp)?;
            if let Some(z) = &z_super {
                res = self.vfs.access(z, AccessCheck::Exists)?;
            }
            if !res {
                return Ok(());
            }
            self.journal_off = 0;
            let mut need_reset = is_hot;
            loop {
                let (mut n_rec, mx_pg) = match self.read_journal_hdr(is_hot, sz_j) {
                    Ok(v) => v,
                    Err(ErrorCode::DONE) => return Ok(()),
                    Err(e) => return Err(e),
                };
                if n_rec == 0xffff_ffff {
                    n_rec = ((sz_j - self.jhdr_sz()) / self.jpg_sz()) as u32;
                }
                if n_rec == 0 && !is_hot && self.journal_hdr + self.jhdr_sz() == self.journal_off {
                    n_rec = ((sz_j - self.journal_off) / self.jpg_sz()) as u32;
                }
                if self.journal_off == self.jhdr_sz() {
                    self.truncate_file(mx_pg)?;
                    self.db_size = mx_pg;
                    if self.mx_pgno < mx_pg {
                        self.mx_pgno = mx_pg;
                    }
                }
                for _ in 0..n_rec {
                    if need_reset {
                        self.reset();
                        need_reset = false;
                    }
                    let mut off = self.journal_off;
                    let r = self.playback_one_page(&mut off, None, true, false);
                    self.journal_off = off;
                    match r {
                        Ok(()) => n_playback += 1,
                        Err(ErrorCode::DONE) => {
                            self.journal_off = sz_j;
                            break;
                        }
                        // A short read means an incomplete final record:
                        // stop, but treat it as success.
                        Err(ErrorCode::IOERR_SHORT_READ) => return Ok(()),
                        Err(e) => return Err(e),
                    }
                }
            }
        })();
        let mut rc = rc;
        if rc.is_ok() {
            let mut ps = saved_page_size;
            rc = self.set_page_size(&mut ps, -1);
        }
        self.change_count_done = self.temp_file;
        if rc.is_ok() && (self.e_state >= WRITER_DBMOD || self.e_state == OPEN) {
            rc = self.sync(None);
        }
        if rc.is_ok() {
            rc = self.end_transaction(z_super.is_some(), false);
        }
        if rc.is_ok() && res {
            if let Some(z) = z_super.clone() {
                rc = self.delete_super(&z);
            }
        }
        if is_hot && n_playback > 0 {
            crate::log::log(
                ErrorCode::NOTICE_RECOVER_ROLLBACK,
                format!(
                    "recovered {n_playback} pages from {}",
                    String::from_utf8_lossy(&self.journal)
                )
                .as_bytes(),
            );
        }
        self.set_sector_size();
        rc
    }

    /// `readDbPage`
    fn read_db_page(&mut self, id: PageId) -> Result<()> {
        let pgno = self.pcache.page(id).pgno();
        let ps = self.page_size as usize;
        let mut i_frame = 0;
        if self.use_wal() {
            let fd = self.fd.as_deref_mut().expect("db open");
            i_frame = self.wal.as_mut().expect("wal").find_frame(fd, pgno)?;
        }
        let rc = if i_frame != 0 {
            let fd = self.fd.as_deref_mut().expect("db open");
            let data = &mut self.pcache.page_mut(id).data[..ps];
            self.wal
                .as_mut()
                .expect("wal")
                .read_frame(fd, i_frame, data)
        } else {
            let off = i64::from(pgno - 1) * self.page_size;
            let fd = self.fd.as_deref_mut().expect("db open");
            match fd.read(&mut self.pcache.page_mut(id).data[..ps], off) {
                Err(ErrorCode::IOERR_SHORT_READ) => Ok(()),
                r => r,
            }
        };
        if pgno == 1 {
            if rc.is_err() {
                self.db_file_vers = [0xff; 16];
            } else {
                self.db_file_vers
                    .copy_from_slice(&self.pcache.page(id).data[24..40]);
            }
        }
        self.n_read = self.n_read.wrapping_add(1);
        rc
    }

    /// `pager_write_changecounter`
    fn write_change_counter(&mut self, id: PageId) {
        let cc = get4(&self.db_file_vers).wrapping_add(1);
        let d = &mut self.pcache.page_mut(id).data;
        put4(&mut d[24..], cc);
        put4(&mut d[92..], cc);
        put4(&mut d[96..], VERSION_NUMBER);
    }

    // -----------------------------------------------------------------
    // WAL glue (pagerUndoCallback, pagerRollbackWal, pagerWalFrames,
    // pagerBeginReadTransaction, pagerOpenWalIfPresent)
    // -----------------------------------------------------------------

    /// `pagerUndoCallback`
    fn undo_callback(&mut self, pgno: Pgno) -> Result<()> {
        let mut rc = Ok(());
        if let Some(p) = self.lookup(pgno) {
            if self.pcache.page(p).ref_count() == 1 {
                self.pcache.drop_page(p);
            } else {
                rc = self.read_db_page(p);
                if rc.is_ok() {
                    if let Some(r) = self.reiniter.as_mut() {
                        r(self.pcache.page_mut(p));
                    }
                }
                self.unref(p);
            }
        }
        // (A WAL rollback cannot copy the old pages to the backups: they
        // start again.)
        self.backup_restart();
        rc
    }

    /// `pagerRollbackWal`
    fn rollback_wal(&mut self) -> Result<()> {
        self.db_size = self.db_orig_size;
        let fd = self.fd.as_deref_mut().expect("db open");
        let undo = self.wal.as_mut().expect("wal").undo(fd);
        let mut rc = Ok(());
        match undo {
            Ok(pages) => {
                for pgno in pages {
                    rc = self.undo_callback(pgno);
                    if rc.is_err() {
                        break;
                    }
                }
            }
            Err(e) => rc = Err(e),
        }
        let list = self.pcache.dirty_list();
        for id in list {
            if rc.is_err() {
                break;
            }
            let pgno = self.pcache.page(id).pgno();
            rc = self.undo_callback(pgno);
        }
        rc
    }

    /// `pagerWalFrames`
    fn wal_frames(&mut self, list: &[PageId], n_truncate: Pgno, is_commit: bool) -> Result<()> {
        let list: Vec<PageId> = if is_commit {
            list.iter()
                .copied()
                .filter(|&p| self.pcache.page(p).pgno() <= n_truncate)
                .collect()
        } else {
            list.to_vec()
        };
        self.stat[PAGER_STAT_WRITE] =
            self.stat[PAGER_STAT_WRITE].wrapping_add(if is_commit { list.len() as u32 } else { 1 });
        if let Some(&first) = list.first() {
            if self.pcache.page(first).pgno() == 1 {
                self.write_change_counter(first);
            }
        }
        let fd = self.fd.as_deref_mut().expect("db open");
        let ps = self.page_size as usize;
        let wsf = self.wal_sync_flags;
        self.wal.as_mut().expect("wal").frames(
            fd,
            ps,
            &mut self.pcache,
            &list,
            n_truncate,
            is_commit,
            wsf,
        )?;
        if !self.backups.is_empty() {
            for &p in &list {
                let pg = self.pcache.page(p);
                let (pgno, data) = (pg.pgno(), pg.data[..ps].to_vec());
                self.backup_update(pgno, &data);
            }
        }
        Ok(())
    }

    /// `pagerBeginReadTransaction`
    fn begin_read_transaction(&mut self) -> Result<()> {
        let fd = self.fd.as_deref_mut().expect("db open");
        let wal = self.wal.as_mut().expect("wal");
        wal.end_read(fd);
        let r = wal.begin_read(fd);
        match r {
            Ok(false) => Ok(()),
            Ok(true) => {
                self.reset();
                self.unmap_if_fetching();
                Ok(())
            }
            Err(e) => {
                self.reset();
                self.unmap_if_fetching();
                Err(e)
            }
        }
    }

    /// `pagerPagecount`: the size of the database in pages.
    fn page_count_from_file(&mut self) -> Result<Pgno> {
        let mut n_page = self.wal.as_ref().map_or(0, |w| w.dbsize());
        if n_page == 0 && is_open(&self.fd) {
            let n = self.fd().file_size()?;
            n_page = ((n + self.page_size - 1) / self.page_size) as Pgno;
        }
        if n_page > self.mx_pgno {
            self.mx_pgno = n_page;
        }
        Ok(n_page)
    }

    /// `pagerOpenWalIfPresent`
    fn open_wal_if_present(&mut self) -> Result<()> {
        if self.temp_file {
            return Ok(());
        }
        let is_wal = self.vfs.access(&self.wal_name, AccessCheck::Exists)?;
        if is_wal {
            let n_page = self.page_count_from_file()?;
            if n_page == 0 {
                self.vfs.delete(&self.wal_name, false)?;
            } else {
                self.open_wal_mode(None)?;
            }
        } else if self.journal_mode == journal_mode::WAL {
            self.journal_mode = journal_mode::DELETE;
        }
        Ok(())
    }

    /// `pagerPlaybackSavepoint`
    fn playback_savepoint(&mut self, sp_index: Option<usize>) -> Result<()> {
        let mut done = sp_index.map(|i| Bitvec::new(self.savepoints[i].n_orig));
        self.db_size = sp_index.map_or(self.db_orig_size, |i| self.savepoints[i].n_orig);
        self.change_count_done = self.temp_file;
        if sp_index.is_none() && self.use_wal() {
            return self.rollback_wal();
        }
        let sz_j = self.journal_off;
        let mut rc = Ok(());
        if let (Some(i), false) = (sp_index, self.use_wal()) {
            let sp = &self.savepoints[i];
            let hdr_off = if sp.i_hdr_offset != 0 {
                sp.i_hdr_offset
            } else {
                sz_j
            };
            self.journal_off = sp.i_offset;
            while rc.is_ok() && self.journal_off < hdr_off {
                let mut off = self.journal_off;
                rc = self.playback_one_page(&mut off, done.as_mut(), true, true);
                self.journal_off = off;
            }
        } else {
            self.journal_off = 0;
        }
        while rc.is_ok() && self.journal_off < sz_j {
            let (mut n_jrec, _) = match self.read_journal_hdr(false, sz_j) {
                Ok(v) => v,
                Err(e) => {
                    rc = Err(e);
                    break;
                }
            };
            if n_jrec == 0 && self.journal_hdr + self.jhdr_sz() == self.journal_off {
                n_jrec = ((sz_j - self.journal_off) / self.jpg_sz()) as u32;
            }
            let mut ii = 0;
            while rc.is_ok() && ii < n_jrec && self.journal_off < sz_j {
                let mut off = self.journal_off;
                rc = self.playback_one_page(&mut off, done.as_mut(), true, true);
                self.journal_off = off;
                ii += 1;
            }
        }
        if let Some(i) = sp_index {
            let mut offset = i64::from(self.savepoints[i].i_sub_rec) * (4 + self.page_size);
            if self.use_wal() {
                let fd = self.fd.as_deref_mut().expect("db open");
                let mut wd = self.savepoints[i].wal_data;
                rc = self.wal.as_mut().expect("wal").savepoint_undo(fd, &mut wd);
                self.savepoints[i].wal_data = wd;
            }
            let mut ii = self.savepoints[i].i_sub_rec;
            while rc.is_ok() && ii < self.n_sub_rec {
                rc = self.playback_one_page(&mut offset, done.as_mut(), false, true);
                ii += 1;
            }
        }
        if rc.is_ok() {
            self.journal_off = sz_j;
        }
        rc
    }

    // -----------------------------------------------------------------
    // Configuration
    // -----------------------------------------------------------------

    /// `sqlite3PagerSetCachesize`
    pub fn set_cache_size(&mut self, mx_page: i32) {
        self.pcache.set_cache_size(mx_page);
    }

    /// `sqlite3PagerSetSpillsize`
    pub fn set_spill_size(&mut self, mx_page: i32) -> i32 {
        self.pcache.set_spill_size(mx_page)
    }

    /// `pagerFixMaplimit`: use memory-mapped pages if the limit is above
    /// 0 (and the file can map), and tell the VFS the limit.
    fn fix_maplimit(&mut self) {
        let sz = self.sz_mmap;
        if let Some(f) = self.fd.as_deref_mut().filter(|f| f.io_version() >= 3) {
            self.use_fetch = sz > 0;
            crate::os::os_file_control_hint(f, &mut FileControl::MmapSize(sz));
        }
    }

    /// `sqlite3OsUnfetch(fd, 0, 0)` if pages may be mapped: drop the
    /// mapping, which may no longer match the file.
    fn unmap_if_fetching(&mut self) {
        if self.use_fetch {
            if let Some(f) = self.fd.as_deref_mut() {
                let _ = f.unfetch(0, false);
            }
        }
    }

    /// `getPageMMap`: a page from the memory mapping where that is allowed
    /// (not page 1; with no write transaction, or for reading only; not in
    /// the WAL), else as [`get_page_normal`](Self::get_page_normal).
    fn get_page_mmap(&mut self, pgno: Pgno, flags: u32) -> Result<PageId> {
        let mmap_ok = pgno > 1 && (self.e_state == READER || flags & GET_READONLY != 0);
        if pgno <= 1 && pgno == 0 {
            return Err(ErrorCode::CORRUPT);
        }
        let mut i_frame = 0;
        if mmap_ok && self.use_wal() {
            let fd = self.fd.as_deref_mut().expect("db open");
            i_frame = self.wal.as_mut().expect("wal").find_frame(fd, pgno)?;
        }
        if mmap_ok && i_frame == 0 {
            let ps = self.page_size as usize;
            let offset = i64::from(pgno - 1) * self.page_size;
            let fd = self.fd.as_deref_mut().expect("db open");
            if let Some(data) = fd.fetch(offset, ps)? {
                let mut pg = None;
                if self.e_state > READER || self.temp_file {
                    pg = self.lookup(pgno);
                }
                match pg {
                    Some(id) => {
                        let fd = self.fd.as_deref_mut().expect("db open");
                        let _ = fd.unfetch(offset, true);
                        return Ok(id);
                    }
                    None => {
                        // pagerAcquireMapPage
                        self.n_mmap_out += 1;
                        return Ok(self.pcache.mmap_acquire(pgno, &data));
                    }
                }
            }
        }
        self.get_page_normal(pgno, flags)
    }

    /// `pagerReleaseMapPage`
    fn release_map_page(&mut self, id: PageId) {
        let pgno = self.pcache.page(id).pgno();
        self.n_mmap_out -= 1;
        self.pcache.mmap_release(id);
        let offset = i64::from(pgno - 1) * self.page_size;
        if let Some(f) = self.fd.as_deref_mut() {
            let _ = f.unfetch(offset, true);
        }
    }

    /// `sqlite3PagerSetMmapLimit`
    pub fn set_mmap_limit(&mut self, sz: i64) {
        self.sz_mmap = sz;
        self.fix_maplimit();
    }

    /// `sqlite3PagerShrink`
    pub fn shrink(&mut self) {
        self.pcache.shrink();
    }

    /// `sqlite3PagerSetFlags`: synchronous level, fullfsync, cache_spill.
    pub fn set_flags(&mut self, pg_flags: u32) {
        use pager_flags::*;
        let level = pg_flags & SYNCHRONOUS_MASK;
        if self.temp_file || level == SYNCHRONOUS_OFF {
            self.no_sync = true;
            self.full_sync = false;
            self.extra_sync = false;
        } else {
            self.no_sync = false;
            self.full_sync = level >= SYNCHRONOUS_FULL;
            self.extra_sync = level == SYNCHRONOUS_EXTRA;
        }
        self.sync_flags = if self.no_sync {
            0
        } else if pg_flags & FULLFSYNC != 0 {
            SyncFlags::FULL.0
        } else {
            SyncFlags::NORMAL.0
        };
        self.wal_sync_flags = self.sync_flags << 2;
        if self.full_sync {
            self.wal_sync_flags |= self.sync_flags;
        }
        if pg_flags & CKPT_FULLFSYNC != 0 && !self.no_sync {
            self.wal_sync_flags |= SyncFlags::FULL.0 << 2;
        }
        if pg_flags & CACHESPILL != 0 {
            self.do_not_spill &= !SPILLFLAG_OFF;
        } else {
            self.do_not_spill |= SPILLFLAG_OFF;
        }
    }

    /// `pagerOpentemp`
    fn open_temp(&mut self, vfs_flags: OpenFlags) -> Result<Box<dyn VfsFile>> {
        let f = vfs_flags
            | OpenFlags::READWRITE
            | OpenFlags::CREATE
            | OpenFlags::EXCLUSIVE
            | OpenFlags::DELETEONCLOSE;
        Ok(crate::os::os_open(&*self.vfs, None, f)?.0)
    }

    /// `sqlite3PagerSetBusyHandler`
    pub fn set_busy_handler(&mut self, h: Option<BusyHandler>) {
        self.busy_handler = h;
    }

    /// `sqlite3PagerSetPagesize`: change the page size if nothing is
    /// cached; `n_reserve < 0` keeps the reserve.  Returns the page size in
    /// effect through `page_size`.
    pub fn set_page_size(&mut self, page_size: &mut u32, n_reserve: i32) -> Result<()> {
        let mut rc = Ok(());
        let ps = *page_size;
        if (!self.mem_db || self.db_size == 0)
            && self.pcache.ref_count() == 0
            && ps != 0
            && i64::from(ps) != self.page_size
        {
            let mut n_byte = 0i64;
            if self.e_state > OPEN && is_open(&self.fd) {
                match self.fd().file_size() {
                    Ok(n) => n_byte = n,
                    Err(e) => rc = Err(e),
                }
            }
            if rc.is_ok() {
                self.reset();
                rc = self
                    .pcache
                    .set_page_size(ps as usize)
                    .map_err(|_| ErrorCode::NOMEM);
            }
            if rc.is_ok() {
                self.tmp_space = vec![0; ps as usize + 8];
                self.db_size = ((n_byte + i64::from(ps) - 1) / i64::from(ps)) as Pgno;
                self.page_size = i64::from(ps);
                self.lck_pgno = (PENDING_BYTE / i64::from(ps)) as Pgno + 1;
            }
        }
        *page_size = self.page_size as u32;
        if rc.is_ok() {
            let nr = if n_reserve < 0 {
                i32::from(self.n_reserve)
            } else {
                n_reserve
            };
            self.n_reserve = nr as i16;
            self.fix_maplimit();
        }
        rc
    }

    /// The page size.
    pub fn page_size(&self) -> u32 {
        self.page_size as u32
    }

    /// The number of reserved bytes per page (`nReserve`).
    pub fn reserve(&self) -> i32 {
        i32::from(self.n_reserve)
    }

    /// `sqlite3PagerTempSpace`: a page-sized scratch buffer.
    pub fn temp_space(&mut self) -> &mut [u8] {
        &mut self.tmp_space
    }

    /// `sqlite3PagerMaxPageCount`
    pub fn max_page_count(&mut self, mx_page: Pgno) -> Pgno {
        if mx_page > 0 {
            self.mx_pgno = mx_page;
        }
        self.mx_pgno
    }

    /// `sqlite3PagerReadFileheader`: the first `n` bytes of the file
    /// (zeros if the file is shorter).
    pub fn read_file_header(&mut self, n: usize) -> Result<Vec<u8>> {
        let mut dest = vec![0u8; n];
        if let Some(f) = self.fd.as_deref_mut() {
            match f.read(&mut dest, 0) {
                Ok(()) | Err(ErrorCode::IOERR_SHORT_READ) => {}
                Err(e) => return Err(e),
            }
        }
        Ok(dest)
    }

    /// `sqlite3PagerDirectReadOk`: whether page `pgno` may be read straight
    /// from the database file, bypassing the cache (no dirty pages, no
    /// newer copy in the WAL, and the file allows reads smaller than a
    /// page).
    pub fn direct_read_ok(&mut self, pgno: Pgno) -> bool {
        let Some(fd) = self.fd.as_deref_mut() else {
            return false;
        };
        if self.pcache.has_dirty() {
            return false;
        }
        if let Some(w) = self.wal.as_mut() {
            // C ignores an error here and looks only at the frame number.
            if w.find_frame(fd, pgno).unwrap_or(0) != 0 {
                return false;
            }
        }
        fd.device_characteristics()
            .contains(crate::os::IoCap::SUBPAGE_READ)
    }

    /// Read `buf.len()` bytes of the database file at `offset` (for
    /// [`direct_read_ok`](Self::direct_read_ok) reads).
    pub fn read_direct(&mut self, buf: &mut [u8], offset: i64) -> Result<()> {
        match self.fd.as_deref_mut() {
            Some(f) => f.read(buf, offset),
            None => Err(ErrorCode::IOERR_READ),
        }
    }

    /// `sqlite3PagerPagecount`: the database size in pages (in a read
    /// transaction).
    pub fn page_count(&self) -> Pgno {
        self.db_size
    }

    /// `sqlite3PagerTruncateImage`: the database will be `n_page` pages
    /// long after the commit.
    pub fn truncate_image(&mut self, n_page: Pgno) {
        self.db_size = n_page;
    }

    /// `pagerSyncHotJournal`
    fn sync_hot_journal(&mut self) -> Result<()> {
        if !self.no_sync {
            self.jfd().sync(SyncFlags::NORMAL)?;
        }
        self.journal_hdr = self.jfd().file_size()?;
        Ok(())
    }

    /// `databaseIsUnmoved`
    fn database_is_unmoved(&mut self) -> Result<()> {
        if self.temp_file || self.db_size == 0 {
            return Ok(());
        }
        let mut fc = FileControl::HasMoved(false);
        match self.file_control(&mut fc) {
            Err(ErrorCode::NOTFOUND) => Ok(()),
            Ok(()) => match fc {
                FileControl::HasMoved(true) => Err(ErrorCode::READONLY_DBMOVED),
                _ => Ok(()),
            },
            Err(e) => Err(e),
        }
    }

    /// `sqlite3PagerClose`.  With `checkpoint`, a WAL database is
    /// checkpointed (and the WAL deleted) if this is the last connection.
    /// Dropping a pager closes it without a checkpoint (C's `db==0`).
    pub fn close(mut self, checkpoint: bool) -> Result<()> {
        self.close_inner(checkpoint)
    }

    fn close_inner(&mut self, checkpoint: bool) -> Result<()> {
        if self.closed {
            return Ok(());
        }
        self.closed = true;
        crate::os::simulate::disable();
        crate::malloc::begin_benign_malloc();
        self.exclusive_mode = false;
        if let Some(mut wal) = self.wal.take() {
            wal.interrupt = self.close_interrupt.take();
            let ckpt = checkpoint && self.database_is_unmoved().is_ok();
            let fd = self.fd.as_deref_mut().expect("db open");
            let mut buf = std::mem::take(&mut self.tmp_space);
            let _ = wal.close(
                fd,
                self.wal_sync_flags,
                self.page_size as usize,
                if ckpt { Some(&mut buf[..]) } else { None },
            );
            self.tmp_space = buf;
        }
        self.reset();
        if self.mem_db {
            self.pager_unlock();
        } else {
            if is_open(&self.jfd) {
                let r = self.sync_hot_journal();
                let _ = self.pager_error(r);
            }
            self.unlock_and_rollback();
        }
        crate::malloc::end_benign_malloc();
        crate::os::simulate::enable();
        self.jfd = None;
        self.fd = None;
        Ok(())
    }

    /// `sqlite3PagerRef`
    pub fn add_ref(&mut self, id: PageId) {
        self.pcache.add_ref(id);
    }

    // -----------------------------------------------------------------
    // Syncing and writing pages
    // -----------------------------------------------------------------

    /// `syncJournal`
    fn sync_journal(&mut self, new_hdr: bool) -> Result<()> {
        self.exclusive_lock()?;
        if !self.no_sync {
            if is_open(&self.jfd) && self.journal_mode != journal_mode::MEMORY {
                let i_dc = self.device_characteristics();
                if !i_dc.contains(IoCap::SAFE_APPEND) {
                    let mut header = [0u8; 12];
                    header[..8].copy_from_slice(&JOURNAL_MAGIC);
                    put4(&mut header[8..], self.n_rec);
                    let next = self.journal_hdr_offset();
                    let mut magic = [0u8; 8];
                    let mut rc = self.jfd().read(&mut magic, next);
                    if rc.is_ok() && magic == JOURNAL_MAGIC {
                        rc = self.jfd().write(&[0], next);
                    }
                    match rc {
                        Ok(()) | Err(ErrorCode::IOERR_SHORT_READ) => {}
                        Err(e) => return Err(e),
                    }
                    if self.full_sync && !i_dc.contains(IoCap::SEQUENTIAL) {
                        let f = SyncFlags(self.sync_flags);
                        crate::os::os_sync(self.jfd(), f)?;
                    }
                    let jh = self.journal_hdr;
                    self.jfd().write(&header, jh)?;
                }
                if !i_dc.contains(IoCap::SEQUENTIAL) {
                    let extra = if self.sync_flags == SyncFlags::FULL.0 {
                        SyncFlags::DATAONLY.0
                    } else {
                        0
                    };
                    let f = SyncFlags(self.sync_flags | extra);
                    crate::os::os_sync(self.jfd(), f)?;
                }
                self.journal_hdr = self.journal_off;
                if new_hdr && !i_dc.contains(IoCap::SAFE_APPEND) {
                    self.n_rec = 0;
                    self.write_journal_hdr()?;
                }
            } else {
                self.journal_hdr = self.journal_off;
            }
        }
        self.pcache.clear_sync_flags();
        self.e_state = WRITER_DBMOD;
        Ok(())
    }

    /// `pager_write_pagelist`
    fn write_pagelist(&mut self, list: &[PageId]) -> Result<()> {
        if !is_open(&self.fd) {
            let f = self.open_temp(self.vfs_flags)?;
            self.fd = Some(f);
        }
        if self.db_hint_size < self.db_size
            && (list.len() > 1
                || list
                    .first()
                    .is_some_and(|&p| self.pcache.page(p).pgno() > self.db_hint_size))
        {
            let sz = self.page_size * i64::from(self.db_size);
            crate::os::os_file_control_hint(self.fd(), &mut FileControl::SizeHint(sz));
            self.db_hint_size = self.db_size;
        }
        for &p in list {
            let pgno = self.pcache.page(p).pgno();
            if pgno <= self.db_size && self.pcache.page(p).flags() & pg::DONT_WRITE == 0 {
                let off = i64::from(pgno - 1) * self.page_size;
                if pgno == 1 {
                    self.write_change_counter(p);
                }
                let ps = self.page_size as usize;
                let fd = self.fd.as_deref_mut().expect("open");
                // (After a failed write C still does the bookkeeping below,
                // then stops.)
                let rc = fd.write(&self.pcache.page(p).data[..ps], off);
                if pgno == 1 {
                    self.db_file_vers
                        .copy_from_slice(&self.pcache.page(p).data[24..40]);
                }
                if pgno > self.db_file_size {
                    self.db_file_size = pgno;
                }
                self.stat[PAGER_STAT_WRITE] = self.stat[PAGER_STAT_WRITE].wrapping_add(1);
                if !self.backups.is_empty() {
                    let data = self.pcache.page(p).data[..ps].to_vec();
                    self.backup_update(pgno, &data);
                }
                rc?;
            }
        }
        Ok(())
    }

    /// `openSubJournal`
    fn open_sub_journal(&mut self) -> Result<()> {
        if self.sjfd.is_none() {
            let flags = OpenFlags::SUBJOURNAL
                | OpenFlags::READWRITE
                | OpenFlags::CREATE
                | OpenFlags::EXCLUSIVE
                | OpenFlags::DELETEONCLOSE;
            let spill = if self.journal_mode == journal_mode::MEMORY || self.subj_in_memory {
                -1
            } else {
                STMTJRNL_SPILL
            };
            self.sjfd = Some(journal_open(
                Some(Arc::clone(&self.vfs)),
                None,
                flags,
                spill,
            )?);
        }
        Ok(())
    }

    /// `subjournalPage`
    fn subjournal_page(&mut self, id: PageId) -> Result<()> {
        let pgno = self.pcache.page(id).pgno();
        if self.journal_mode != journal_mode::OFF {
            self.open_sub_journal()?;
            let off = i64::from(self.n_sub_rec) * (4 + self.page_size);
            let ps = self.page_size as usize;
            let sj = self.sjfd.as_deref_mut().expect("open");
            write32bits(sj, off, pgno)?;
            sj.write(&self.pcache.page(id).data[..ps], off + 4)?;
        }
        self.n_sub_rec += 1;
        self.add_to_savepoint_bitvecs(pgno);
        Ok(())
    }

    /// `subjournalPageIfRequired`
    fn subjournal_page_if_required(&mut self, id: PageId) -> Result<()> {
        let pgno = self.pcache.page(id).pgno();
        if self.subj_requires_page(pgno) {
            self.subjournal_page(id)
        } else {
            Ok(())
        }
    }

    /// `pagerStress`: write a dirty page out to make room in the cache.
    fn stress(&mut self, id: PageId) -> Result<()> {
        if !self.err_code.is_ok() {
            return Ok(());
        }
        if self.do_not_spill != 0
            && (self.do_not_spill & (SPILLFLAG_ROLLBACK | SPILLFLAG_OFF) != 0
                || self.pcache.page(id).flags() & pg::NEED_SYNC != 0)
        {
            return Ok(());
        }
        self.stat[PAGER_STAT_SPILL] = self.stat[PAGER_STAT_SPILL].wrapping_add(1);
        let mut rc;
        if self.use_wal() {
            rc = self.subjournal_page_if_required(id);
            if rc.is_ok() {
                rc = self.wal_frames(&[id], 0, false);
            }
        } else {
            rc = Ok(());
            if self.pcache.page(id).flags() & pg::NEED_SYNC != 0 || self.e_state == WRITER_CACHEMOD
            {
                rc = self.sync_journal(true);
            }
            if rc.is_ok() {
                rc = self.write_pagelist(&[id]);
            }
        }
        if rc.is_ok() {
            self.pcache.make_clean(id);
        }
        self.pager_error(rc)
    }

    /// `sqlite3PagerFlush`: spill every unreferenced dirty page.
    pub fn flush(&mut self) -> Result<()> {
        let mut rc = if self.err_code.is_ok() {
            Ok(())
        } else {
            Err(self.err_code)
        };
        if !self.mem_db {
            for id in self.pcache.dirty_list() {
                if rc.is_err() {
                    break;
                }
                if self.pcache.page(id).ref_count() == 0 {
                    rc = self.stress(id);
                }
            }
        }
        rc
    }

    // -----------------------------------------------------------------
    // Opening
    // -----------------------------------------------------------------

    /// `sqlite3PagerOpen`.  `filename` `None` (or empty) opens a temporary
    /// database; `PAGER_MEMORY` in `flags` an in-memory one.  `n_extra` is
    /// the size the per-page extra data has in C (for memory accounting).
    pub fn open(
        vfs: Arc<dyn Vfs>,
        filename: Option<&FileName>,
        n_extra: usize,
        flags: u32,
        mut vfs_flags: OpenFlags,
    ) -> Result<Self> {
        let use_journal = flags & PAGER_OMIT_JOURNAL == 0;
        let mut mem_db = false;
        let mut path: Option<FileName> = None;
        let mut filename = filename.filter(|f| !f.path.is_empty());
        if flags & PAGER_MEMORY != 0 {
            mem_db = true;
            if let Some(f) = filename {
                path = Some(FileName::new(f.path.clone()));
                filename = None;
            }
        }
        if let Some(f) = filename {
            let (full, symlink) = vfs.full_pathname(&f.path)?;
            if symlink && vfs_flags.contains(OpenFlags::NOFOLLOW) {
                return Err(ErrorCode::CANTOPEN_SYMLINK);
            }
            if full.len() + 8 > vfs.max_pathname() {
                return Err(ErrorCode::CANTOPEN);
            }
            path = Some(FileName {
                path: full,
                params: f.params.clone(),
            });
        }
        let path = path.unwrap_or_default();
        let (journal, wal_name) = if path.path.is_empty() {
            (Vec::new(), Vec::new())
        } else {
            let mut j = path.path.clone();
            j.extend_from_slice(b"-journal");
            let mut w = path.path.clone();
            w.extend_from_slice(b"-wal");
            (j, w)
        };

        let mut p = Pager {
            close_interrupt: None,
            vfs: Arc::clone(&vfs),
            exclusive_mode: false,
            journal_mode: journal_mode::DELETE,
            use_journal,
            no_sync: false,
            full_sync: false,
            extra_sync: false,
            sync_flags: 0,
            wal_sync_flags: 0,
            temp_file: false,
            no_lock: false,
            read_only: false,
            mem_db,
            mem_vfs: false,
            e_state: OPEN,
            e_lock: NO_LOCK,
            change_count_done: false,
            set_super: false,
            do_not_spill: 0,
            subj_in_memory: false,
            has_held_shared_lock: false,
            db_size: 0,
            db_orig_size: 0,
            db_file_size: 0,
            db_hint_size: 0,
            err_code: ErrorCode::OK,
            n_rec: 0,
            cksum_init: 0,
            n_sub_rec: 0,
            in_journal: None,
            fd: None,
            jfd: None,
            sjfd: None,
            journal_off: 0,
            journal_hdr: 0,
            savepoints: Vec::new(),
            data_version: 0,
            backups: Vec::new(),
            db_file_vers: [0; 16],
            n_extra: 0,
            n_reserve: 0,
            vfs_flags,
            sector_size: 0,
            mx_pgno: 0,
            lck_pgno: 0,
            page_size: 0,
            journal_size_limit: DEFAULT_JOURNAL_SIZE_LIMIT,
            filename: path,
            journal,
            wal_name,
            busy_handler: None,
            stat: [0; 4],
            n_read: 0,
            reiniter: None,
            tmp_space: Vec::new(),
            pcache: PageCache::open(512, 8, true).map_err(|_| ErrorCode::NOMEM)?,
            wal: None,
            sz_mmap: 0,
            use_fetch: false,
            n_mmap_out: 0,
            closed: false,
        };

        let mut temp_file = false;
        let mut read_only = false;
        let mut mem_jm = false;
        let mut sz_page_dflt = default_page_size();
        let mut act_like_temp = filename.is_none();
        if let Some(_f) = filename {
            let immutable = p.filename.uri_boolean(b"immutable", false);
            if immutable {
                vfs_flags |= OpenFlags::READONLY;
                vfs_flags &= !(OpenFlags::READWRITE | OpenFlags::CREATE);
            }
            let (fd, fout) = crate::os::os_open(&*vfs, Some(&p.filename), vfs_flags)?;
            p.fd = Some(fd);
            if immutable {
                act_like_temp = true;
            } else {
                mem_jm = fout.contains(OpenFlags::MEMORY);
                p.mem_vfs = mem_jm;
                read_only = fout.contains(OpenFlags::READONLY);
                let i_dc = p.device_characteristics();
                if !read_only {
                    p.set_sector_size();
                    if sz_page_dflt < p.sector_size {
                        sz_page_dflt = p.sector_size.min(MAX_DEFAULT_PAGE_SIZE);
                    }
                }
                p.no_lock = p.filename.uri_boolean(b"nolock", false);
                if i_dc.contains(IoCap::IMMUTABLE) {
                    vfs_flags |= OpenFlags::READONLY;
                    act_like_temp = true;
                }
            }
        }
        if act_like_temp {
            temp_file = true;
            p.e_state = READER;
            p.e_lock = EXCLUSIVE_LOCK;
            p.no_lock = true;
            read_only = vfs_flags.contains(OpenFlags::READONLY);
        }

        // sqlite3PagerSetPagesize() before the cache exists (its
        // pager_reset() makes the data version 1), then sqlite3PcacheOpen().
        p.data_version = 1;
        p.page_size = i64::from(sz_page_dflt);
        p.tmp_space = vec![0; sz_page_dflt as usize + 8];
        p.lck_pgno = (PENDING_BYTE / p.page_size) as Pgno + 1;
        p.fix_maplimit();
        let n_extra = n_extra.div_ceil(8) * 8;
        p.pcache = PageCache::open(sz_page_dflt as usize, n_extra.max(8), !mem_db)
            .map_err(|_| ErrorCode::NOMEM)?;

        p.use_journal = use_journal;
        p.mx_pgno = MAX_PAGE_COUNT;
        p.temp_file = temp_file;
        p.exclusive_mode = temp_file;
        p.change_count_done = temp_file;
        p.mem_db = mem_db;
        p.read_only = read_only;
        p.set_flags((DEFAULT_SYNCHRONOUS + 1) | pager_flags::CACHESPILL);
        p.n_extra = n_extra;
        p.journal_size_limit = DEFAULT_JOURNAL_SIZE_LIMIT;
        p.vfs_flags = vfs_flags;
        p.set_sector_size();
        if !use_journal {
            p.journal_mode = journal_mode::OFF;
        } else if mem_db || mem_jm {
            p.journal_mode = journal_mode::MEMORY;
        }
        Ok(p)
    }

    /// Install the page re-initialiser (`xReinit` of `sqlite3PagerOpen`).
    pub fn set_reiniter(&mut self, r: Option<Reiniter<E>>) {
        self.reiniter = r;
    }

    /// `hasHotJournal`
    fn has_hot_journal(&mut self) -> Result<bool> {
        let vfs = Arc::clone(&self.vfs);
        let jrnl_open = is_open(&self.jfd);
        let mut exists = true;
        if !jrnl_open {
            exists = vfs.access(&self.journal, AccessCheck::Exists)?;
        }
        if !exists {
            return Ok(false);
        }
        let locked = self.fd().check_reserved_lock()?;
        if locked {
            return Ok(false);
        }
        let n_page = self.page_count_from_file()?;
        if n_page == 0 && !jrnl_open {
            crate::malloc::begin_benign_malloc();
            if self.lock_db(RESERVED_LOCK).is_ok() {
                let _ = vfs.delete(&self.journal, false);
                if !self.exclusive_mode {
                    let _ = self.unlock_db(SHARED_LOCK);
                }
            }
            crate::malloc::end_benign_malloc();
            return Ok(false);
        }
        // Open the journal and read its first byte: a journal that starts
        // with a zero byte has been "deleted" by zeroing its header.
        let mut opened: Option<Box<dyn VfsFile>> = None;
        if !jrnl_open {
            let f = OpenFlags::READONLY | OpenFlags::MAIN_JOURNAL;
            match crate::os::os_open(&*vfs, Some(&FileName::new(self.journal.clone())), f) {
                Ok((j, _)) => opened = Some(j),
                Err(ErrorCode::CANTOPEN) => {
                    // Cannot be opened (permissions, or a race with another
                    // process deleting it): assume it is hot, so that the
                    // caller tries to roll it back and reports the error.
                    return Ok(true);
                }
                Err(e) => return Err(e),
            }
        }
        let j: &mut dyn VfsFile = match opened.as_deref_mut() {
            Some(j) => j,
            None => self.jfd.as_deref_mut().expect("open"),
        };
        let mut first = [0u8; 1];
        match j.read(&mut first, 0) {
            Ok(()) | Err(ErrorCode::IOERR_SHORT_READ) => {}
            Err(e) => return Err(e),
        }
        Ok(first[0] != 0)
    }

    /// `sqlite3PagerSharedLock`: start a read transaction (taking the
    /// shared lock and rolling back a hot journal if there is one).
    pub fn shared_lock(&mut self) -> Result<()> {
        let rc = self.shared_lock_inner();
        match rc {
            Err(e) => {
                self.pager_unlock();
                Err(e)
            }
            Ok(()) => {
                self.e_state = READER;
                self.has_held_shared_lock = true;
                Ok(())
            }
        }
    }

    fn shared_lock_inner(&mut self) -> Result<()> {
        if !self.use_wal() && self.e_state == OPEN {
            self.wait_on_lock(SHARED_LOCK)?;
            let mut hot = true;
            if self.e_lock <= SHARED_LOCK {
                hot = self.has_hot_journal()?;
            }
            if hot {
                if self.read_only {
                    return Err(ErrorCode::READONLY_ROLLBACK);
                }
                self.lock_db(EXCLUSIVE_LOCK)?;
                let mut rc = Ok(());
                if !is_open(&self.jfd) && self.journal_mode != journal_mode::OFF {
                    let vfs = Arc::clone(&self.vfs);
                    match vfs.access(&self.journal, AccessCheck::Exists) {
                        Ok(true) => {
                            let f = OpenFlags::READWRITE | OpenFlags::MAIN_JOURNAL;
                            match crate::os::os_open(
                                &*vfs,
                                Some(&FileName::new(self.journal.clone())),
                                f,
                            ) {
                                Ok((j, fout)) => {
                                    if fout.contains(OpenFlags::READONLY) {
                                        rc = Err(ErrorCode::CANTOPEN);
                                    } else {
                                        self.jfd = Some(j);
                                    }
                                }
                                Err(e) => rc = Err(e),
                            }
                        }
                        Ok(false) => {}
                        Err(e) => rc = Err(e),
                    }
                }
                if rc.is_ok() {
                    if is_open(&self.jfd) {
                        rc = self.sync_hot_journal();
                        if rc.is_ok() {
                            rc = self.playback(!self.temp_file);
                            self.e_state = OPEN;
                        }
                    } else if !self.exclusive_mode {
                        let _ = self.unlock_db(SHARED_LOCK);
                    }
                }
                if let Err(e) = rc {
                    let _ = self.pager_error(Err(e));
                    return Err(e);
                }
            }

            if !self.temp_file && self.has_held_shared_lock {
                // Has another connection changed the database since we
                // last read it?
                let mut vers = [0u8; 16];
                match self.fd().read(&mut vers, 24) {
                    Ok(()) => {}
                    Err(ErrorCode::IOERR_SHORT_READ) => vers = [0; 16],
                    Err(e) => return Err(e),
                }
                if self.db_file_vers != vers {
                    self.reset();
                    // The file may have been truncated and extended again
                    // since: the mapping may not match it.
                    self.unmap_if_fetching();
                }
            }
            self.open_wal_if_present()?;
        }
        if self.use_wal() {
            self.begin_read_transaction()?;
        }
        if !self.temp_file && self.e_state == OPEN {
            self.db_size = self.page_count_from_file()?;
        }
        Ok(())
    }

    /// `pagerUnlockIfUnused`
    fn unlock_if_unused(&mut self) {
        if self.pcache.ref_count() == 0 {
            self.unlock_and_rollback();
        }
    }

    /// `sqlite3PagerGet`: a reference to page `pgno` (read from disk if not
    /// cached).  `flags`: [`GET_NOCONTENT`], [`GET_READONLY`].
    pub fn get(&mut self, pgno: Pgno, flags: u32) -> Result<PageId> {
        if !self.err_code.is_ok() {
            return Err(self.err_code);
        }
        if self.use_fetch {
            return self.get_page_mmap(pgno, flags);
        }
        self.get_page_normal(pgno, flags)
    }

    /// `getPageNormal`
    fn get_page_normal(&mut self, pgno: Pgno, flags: u32) -> Result<PageId> {
        if pgno == 0 {
            return Err(ErrorCode::CORRUPT);
        }
        let base = match self.pcache.fetch(pgno, true) {
            Some(b) => b,
            None => {
                // sqlite3PcacheFetchStress
                let mut rc = Ok(());
                let got = if self.pcache.stress_allowed() {
                    if let Some(victim) = self.pcache.stress_candidate() {
                        match self.stress(victim) {
                            Ok(()) | Err(ErrorCode::BUSY) => {}
                            Err(e) => rc = Err(e),
                        }
                    }
                    if rc.is_ok() {
                        self.pcache.fetch_after_stress(pgno).ok()
                    } else {
                        None
                    }
                } else {
                    None
                };
                match (rc, got) {
                    (Err(e), _) => return self.acquire_err(None, e),
                    (Ok(()), None) => return self.acquire_err(None, ErrorCode::NOMEM),
                    (Ok(()), Some(b)) => b,
                }
            }
        };
        let id = self.pcache.fetch_finish(base);
        let no_content = flags & GET_NOCONTENT != 0;
        if self.pcache.page(id).pager_init && !no_content {
            self.stat[PAGER_STAT_HIT] = self.stat[PAGER_STAT_HIT].wrapping_add(1);
            return Ok(id);
        }
        if pgno == self.lck_pgno {
            return self.acquire_err(Some(id), ErrorCode::CORRUPT);
        }
        self.pcache.page_mut(id).pager_init = true;
        if !is_open(&self.fd) || self.db_size < pgno || no_content {
            if pgno > self.mx_pgno {
                if pgno <= self.db_size {
                    self.pcache.release(id);
                    return self.acquire_err(None, ErrorCode::FULL);
                }
                return self.acquire_err(Some(id), ErrorCode::FULL);
            }
            if no_content {
                if pgno <= self.db_orig_size {
                    if let Some(b) = self.in_journal.as_mut() {
                        b.set(pgno);
                    }
                }
                self.add_to_savepoint_bitvecs(pgno);
            }
            let ps = self.page_size as usize;
            self.pcache.page_mut(id).data[..ps].fill(0);
        } else {
            self.stat[PAGER_STAT_MISS] = self.stat[PAGER_STAT_MISS].wrapping_add(1);
            if let Err(e) = self.read_db_page(id) {
                return self.acquire_err(Some(id), e);
            }
        }
        Ok(id)
    }

    /// The `pager_acquire_err` exit of `getPageNormal`.
    fn acquire_err(&mut self, id: Option<PageId>, e: ErrorCode) -> Result<PageId> {
        if let Some(id) = id {
            self.pcache.drop_page(id);
        }
        self.unlock_if_unused();
        Err(e)
    }

    /// `sqlite3PagerLookup`: a reference to the page if it is cached.
    pub fn lookup(&mut self, pgno: Pgno) -> Option<PageId> {
        let b = self.pcache.fetch(pgno, false)?;
        Some(self.pcache.fetch_finish(b))
    }

    /// `sqlite3PagerUnref`: drop a reference.
    pub fn unref(&mut self, id: PageId) {
        if self.pcache.page(id).flags() & pg::MMAP != 0 {
            self.release_map_page(id);
        } else {
            self.pcache.release(id);
        }
    }

    /// `sqlite3PagerUnrefPageOne`: drop the reference to page 1, ending the
    /// read transaction if it was the last reference.
    pub fn unref_page_one(&mut self, id: PageId) {
        self.pcache.release(id);
        self.unlock_if_unused();
    }

    /// The page's content (`sqlite3PagerGetData`).
    pub fn data(&self, id: PageId) -> &[u8] {
        &self.pcache.page(id).data[..self.page_size as usize]
    }

    /// The page's content for changing; the page must have been made
    /// writable with [`write`](Self::write).
    pub fn data_mut(&mut self, id: PageId) -> &mut [u8] {
        debug_assert!(self.pcache.page(id).flags() & pg::WRITEABLE != 0);
        let ps = self.page_size as usize;
        &mut self.pcache.page_mut(id).data[..ps]
    }

    /// The page's extra data (`sqlite3PagerGetExtra`).
    pub fn extra(&self, id: PageId) -> &E {
        &self.pcache.page(id).extra
    }

    /// The page's extra data, for changing.
    pub fn extra_mut(&mut self, id: PageId) -> &mut E {
        &mut self.pcache.page_mut(id).extra
    }

    /// The page with its data and extra, for code that needs both.
    pub fn page_mut(&mut self, id: PageId) -> &mut Page<E> {
        self.pcache.page_mut(id)
    }

    /// The page number of a page.
    pub fn pgno(&self, id: PageId) -> Pgno {
        self.pcache.page(id).pgno()
    }

    /// The page's `PGHDR_*` flags (C reads `pDbPage->flags` directly).
    pub fn page_flags(&self, id: PageId) -> u16 {
        self.pcache.page(id).flags()
    }

    /// `sqlite3PagerPageRefcount`
    pub fn page_ref_count(&self, id: PageId) -> i64 {
        self.pcache.page(id).ref_count()
    }

    /// `sqlite3PagerRefcount`
    pub fn ref_count(&self) -> i64 {
        self.pcache.ref_count()
    }

    /// Is the page writable (`sqlite3PagerIswriteable`)?
    pub fn is_writeable(&self, id: PageId) -> bool {
        self.pcache.page(id).flags() & pg::WRITEABLE != 0
    }

    // -----------------------------------------------------------------
    // Write transactions
    // -----------------------------------------------------------------

    /// `pager_open_journal`
    fn open_journal(&mut self) -> Result<()> {
        if !self.err_code.is_ok() {
            return Err(self.err_code);
        }
        let mut rc = Ok(());
        if !self.use_wal() && self.journal_mode != journal_mode::OFF {
            self.in_journal = Some(Bitvec::new(self.db_size));
            if !is_open(&self.jfd) {
                if self.journal_mode == journal_mode::MEMORY {
                    self.jfd = Some(mem_journal_open());
                } else {
                    let mut flags = OpenFlags::READWRITE | OpenFlags::CREATE;
                    let n_spill = if self.temp_file {
                        flags |= OpenFlags::DELETEONCLOSE
                            | OpenFlags::TEMP_JOURNAL
                            | OpenFlags::EXCLUSIVE;
                        STMTJRNL_SPILL
                    } else {
                        flags |= OpenFlags::MAIN_JOURNAL;
                        0 // jrnlBufferSize() without atomic writes
                    };
                    rc = self.database_is_unmoved();
                    if rc.is_ok() {
                        let name = if self.journal.is_empty() {
                            None
                        } else {
                            Some(FileName::new(self.journal.clone()))
                        };
                        match journal_open(Some(Arc::clone(&self.vfs)), name, flags, n_spill) {
                            Ok(j) => self.jfd = Some(j),
                            Err(e) => rc = Err(e),
                        }
                    }
                }
            }
            if rc.is_ok() {
                self.n_rec = 0;
                self.journal_off = 0;
                self.set_super = false;
                self.journal_hdr = 0;
                rc = self.write_journal_hdr();
            }
        }
        if rc.is_err() {
            self.in_journal = None;
            self.journal_off = 0;
        } else {
            self.e_state = WRITER_CACHEMOD;
        }
        rc
    }

    /// `sqlite3PagerBegin`: start a write transaction (RESERVED lock, or
    /// EXCLUSIVE with `ex_flag`).
    pub fn begin(&mut self, ex_flag: bool, subj_in_memory: bool) -> Result<()> {
        if !self.err_code.is_ok() {
            return Err(self.err_code);
        }
        self.subj_in_memory = subj_in_memory;
        if self.e_state == READER {
            let rc = if self.use_wal() {
                if self.exclusive_mode && self.wal_exclusive_mode(-1) != 0 {
                    self.lock_db(EXCLUSIVE_LOCK)?;
                    self.wal_exclusive_mode(1);
                }
                let fd = self.fd.as_deref_mut().expect("db open");
                self.wal.as_mut().expect("wal").begin_write(fd)
            } else {
                let mut r = self.lock_db(RESERVED_LOCK);
                if r.is_ok() && ex_flag {
                    r = self.wait_on_lock(EXCLUSIVE_LOCK);
                }
                r
            };
            if rc.is_ok() {
                self.e_state = WRITER_LOCKED;
                self.db_hint_size = self.db_size;
                self.db_file_size = self.db_size;
                self.db_orig_size = self.db_size;
                self.journal_off = 0;
            }
            return rc;
        }
        Ok(())
    }

    /// `pagerAddPageToRollbackJournal`
    fn add_page_to_rollback_journal(&mut self, id: PageId) -> Result<()> {
        let off = self.journal_off;
        let pgno = self.pcache.page(id).pgno();
        let ps = self.page_size as usize;
        let ck = self.cksum(&self.pcache.page(id).data[..ps]);
        let f = self.pcache.page(id).flags() | pg::NEED_SYNC;
        self.pcache.set_flags(id, f);
        let j = self.jfd.as_deref_mut().expect("journal open");
        write32bits(j, off, pgno)?;
        j.write(&self.pcache.page(id).data[..ps], off + 4)?;
        write32bits(j, off + self.page_size + 4, ck)?;
        self.journal_off += 8 + self.page_size;
        self.n_rec += 1;
        self.in_journal
            .as_mut()
            .expect("in a write transaction")
            .set(pgno);
        self.add_to_savepoint_bitvecs(pgno);
        Ok(())
    }

    /// `pager_write`
    fn pager_write(&mut self, id: PageId) -> Result<()> {
        if self.e_state == WRITER_LOCKED {
            self.open_journal()?;
        }
        self.pcache.make_dirty(id);
        let pgno = self.pcache.page(id).pgno();
        if self.in_journal.as_ref().is_some_and(|b| !b.test(pgno)) {
            if pgno <= self.db_orig_size {
                self.add_page_to_rollback_journal(id)?;
            } else if self.e_state != WRITER_DBMOD {
                let f = self.pcache.page(id).flags() | pg::NEED_SYNC;
                self.pcache.set_flags(id, f);
            }
        }
        let f = self.pcache.page(id).flags() | pg::WRITEABLE;
        self.pcache.set_flags(id, f);
        let mut rc = Ok(());
        if !self.savepoints.is_empty() {
            rc = self.subjournal_page_if_required(id);
        }
        if self.db_size < pgno {
            self.db_size = pgno;
        }
        rc
    }

    /// `pagerWriteLargeSector`: journal every page of a sector together.
    fn write_large_sector(&mut self, id: PageId) -> Result<()> {
        let pgno = self.pcache.page(id).pgno();
        let per_sector = self.sector_size / self.page_size as u32;
        self.do_not_spill |= SPILLFLAG_NOSYNC;
        let pg1 = ((pgno - 1) & !(per_sector - 1)) + 1;
        let n_page_count = self.db_size;
        let n_page = if pgno > n_page_count {
            (pgno - pg1) + 1
        } else if pg1 + per_sector - 1 > n_page_count {
            n_page_count + 1 - pg1
        } else {
            per_sector
        };
        let mut rc = Ok(());
        let mut need_sync = false;
        let mut ii = 0;
        while ii < n_page && rc.is_ok() {
            let p = pg1 + ii;
            if p == pgno || !self.in_journal.as_ref().is_some_and(|b| b.test(p)) {
                if p != self.lck_pgno {
                    match self.get(p, 0) {
                        Ok(page) => {
                            rc = self.pager_write(page);
                            if self.pcache.page(page).flags() & pg::NEED_SYNC != 0 {
                                need_sync = true;
                            }
                            self.unref(page);
                        }
                        Err(e) => rc = Err(e),
                    }
                }
            } else if let Some(page) = self.lookup(p) {
                if self.pcache.page(page).flags() & pg::NEED_SYNC != 0 {
                    need_sync = true;
                }
                self.unref(page);
            }
            ii += 1;
        }
        if rc.is_ok() && need_sync {
            for ii in 0..n_page {
                if let Some(page) = self.lookup(pg1 + ii) {
                    let f = self.pcache.page(page).flags() | pg::NEED_SYNC;
                    self.pcache.set_flags(page, f);
                    self.unref(page);
                }
            }
        }
        self.do_not_spill &= !SPILLFLAG_NOSYNC;
        rc
    }

    /// `sqlite3PagerWrite`: make a page writable (journaling it first).
    pub fn write(&mut self, id: PageId) -> Result<()> {
        let pgno = self.pcache.page(id).pgno();
        if self.pcache.page(id).flags() & pg::WRITEABLE != 0 && self.db_size >= pgno {
            if !self.savepoints.is_empty() {
                return self.subjournal_page_if_required(id);
            }
            Ok(())
        } else if !self.err_code.is_ok() {
            Err(self.err_code)
        } else if i64::from(self.sector_size) > self.page_size {
            self.write_large_sector(id)
        } else {
            self.pager_write(id)
        }
    }

    /// `sqlite3PagerDontWrite`: the page's content is not needed (it is a
    /// free page), so do not write it to disk.
    pub fn dont_write(&mut self, id: PageId) {
        let f = self.pcache.page(id).flags();
        if !self.temp_file && f & pg::DIRTY != 0 && self.savepoints.is_empty() {
            self.pcache
                .set_flags(id, (f | pg::DONT_WRITE) & !pg::WRITEABLE);
        }
    }

    /// `pager_incr_changecounter`
    fn incr_change_counter(&mut self) -> Result<()> {
        if !self.change_count_done && self.db_size > 0 {
            let p = self.get(1, 0)?;
            let rc = self.write(p);
            if rc.is_ok() {
                self.write_change_counter(p);
                self.change_count_done = true;
            }
            self.unref(p);
            return rc;
        }
        Ok(())
    }

    /// `sqlite3PagerSync`: sync the database file.
    pub fn sync(&mut self, z_super: Option<&[u8]>) -> Result<()> {
        let _ = z_super;
        let mut rc = match self.file_control(&mut FileControl::Other {
            op: FCNTL_SYNC,
            arg: 0,
        }) {
            Err(ErrorCode::NOTFOUND) => Ok(()),
            r => r,
        };
        if rc.is_ok() && !self.no_sync {
            let f = SyncFlags(self.sync_flags);
            rc = crate::os::os_sync(self.fd(), f);
        }
        rc
    }

    /// `sqlite3PagerExclusiveLock`
    pub fn exclusive_lock(&mut self) -> Result<()> {
        if !self.err_code.is_ok() {
            return Err(self.err_code);
        }
        if !self.use_wal() {
            self.wait_on_lock(EXCLUSIVE_LOCK)?;
        }
        Ok(())
    }

    /// `sqlite3PagerCommitPhaseOne`: write the change counter, the
    /// super-journal name, sync the journal, write and sync the database.
    pub fn commit_phase_one(&mut self, z_super: Option<&[u8]>, no_sync: bool) -> Result<()> {
        if !self.err_code.is_ok() {
            return Err(self.err_code);
        }
        if crate::malloc::fault_sim(400) != 0 {
            return Err(ErrorCode::IOERR);
        }
        if self.e_state < WRITER_CACHEMOD {
            return Ok(());
        }
        let rc = self.commit_phase_one_inner(z_super, no_sync);
        if rc.is_ok() && !self.use_wal() {
            self.e_state = WRITER_FINISHED;
        }
        rc
    }

    fn commit_phase_one_inner(&mut self, z_super: Option<&[u8]>, no_sync: bool) -> Result<()> {
        if !self.flush_on_commit(true) {
            // (Nothing to write, or an in-memory database: a backup in
            // progress starts again.)
            self.backup_restart();
            return Ok(());
        }
        if self.use_wal() {
            let mut list = self.pcache.dirty_list();
            let mut page_one = None;
            if list.is_empty() {
                let p = self.get(1, 0)?;
                page_one = Some(p);
                list.push(p);
            }
            let rc = self.wal_frames(&list, self.db_size, true);
            if let Some(p) = page_one {
                self.unref(p);
            }
            if rc.is_ok() {
                self.pcache.clean_all();
            }
            return rc;
        }
        self.incr_change_counter()?;
        self.write_super_journal(z_super)?;
        self.sync_journal(false)?;
        let list = self.pcache.dirty_list();
        self.write_pagelist(&list)?;
        self.pcache.clean_all();
        if self.db_size > self.db_file_size {
            let n_new = self.db_size - Pgno::from(self.db_size == self.lck_pgno);
            self.truncate_file(n_new)?;
        }
        if !no_sync {
            self.sync(z_super)?;
        }
        Ok(())
    }

    /// `sqlite3PagerCommitPhaseTwo`: finish the transaction (delete,
    /// truncate or zero the journal) and drop to a shared lock.
    pub fn commit_phase_two(&mut self) -> Result<()> {
        if !self.err_code.is_ok() {
            return Err(self.err_code);
        }
        self.data_version = self.data_version.wrapping_add(1);
        if self.e_state == WRITER_LOCKED
            && self.exclusive_mode
            && self.journal_mode == journal_mode::PERSIST
        {
            self.e_state = READER;
            return Ok(());
        }
        let rc = self.end_transaction(self.set_super, true);
        self.pager_error(rc)
    }

    /// `sqlite3PagerRollback`
    pub fn rollback(&mut self) -> Result<()> {
        if self.e_state == ERROR {
            return Err(self.err_code);
        }
        if self.e_state <= READER {
            return Ok(());
        }
        let rc;
        if self.use_wal() {
            let r = self.savepoint(SAVEPOINT_ROLLBACK, -1);
            let r2 = self.end_transaction(self.set_super, false);
            rc = r.and(r2);
        } else if !is_open(&self.jfd) || self.e_state == WRITER_LOCKED {
            let e_state = self.e_state;
            let r = self.end_transaction(false, false);
            if !self.mem_db && e_state > WRITER_LOCKED {
                // Without a journal, a modified cache cannot be rolled
                // back: the pager stays in the error state until the
                // shared lock is released.
                self.err_code = ErrorCode::ABORT;
                self.e_state = ERROR;
                return r;
            }
            rc = r;
        } else {
            rc = self.playback(false);
        }
        self.pager_error(rc)
    }

    /// `sqlite3PagerIsreadonly`
    pub fn is_readonly(&self) -> bool {
        self.read_only
    }

    /// `sqlite3PagerCacheStat`: hit, miss, write, spill counters.
    /// `sqlite3PagerMemUsed`: an estimate of the memory the pager uses,
    /// as C makes it: each cached page (its content and its header), the
    /// pager itself with its file names, and a page of scratch space.
    pub fn mem_used(&self) -> i64 {
        let page_size = self.page_size.max(0) as usize;
        let per_page = page_size + self.pcache.bytes_per_page_overhead();
        let names = self.filename.path.len()
            + self
                .filename
                .params
                .iter()
                .map(|(k, v)| k.len() + v.len() + 2)
                .sum::<usize>()
            + self.journal.len()
            + self.wal_name.len();
        let n = per_page * self.pcache.page_count() as usize
            + std::mem::size_of::<Self>()
            + names
            + page_size;
        n as i64
    }

    pub fn cache_stat(&mut self, which: usize, reset: bool) -> u64 {
        let v = u64::from(self.stat[which]);
        if reset {
            self.stat[which] = 0;
        }
        v
    }

    /// `sqlite3PagerIsMemdb`
    pub fn is_memdb(&self) -> bool {
        self.temp_file || self.mem_vfs
    }

    /// `pagerOpenSavepoint` / `sqlite3PagerOpenSavepoint`: make sure at
    /// least `n` savepoints are open.
    pub fn open_savepoint(&mut self, n: usize) -> Result<()> {
        if n <= self.savepoints.len() || !self.use_journal {
            return Ok(());
        }
        for _ in self.savepoints.len()..n {
            let i_offset = if is_open(&self.jfd) && self.journal_off > 0 {
                self.journal_off
            } else {
                self.jhdr_sz()
            };
            let mut wal_data = [0u32; WAL_SAVEPOINT_NDATA];
            if let Some(w) = &self.wal {
                wal_data = w.savepoint();
            }
            self.savepoints.push(Savepoint {
                i_offset,
                i_hdr_offset: 0,
                in_savepoint: Bitvec::new(self.db_size),
                n_orig: self.db_size,
                i_sub_rec: self.n_sub_rec,
                truncate_on_release: true,
                wal_data,
            });
        }
        Ok(())
    }

    /// `sqlite3PagerSavepoint`: release (`SAVEPOINT_RELEASE`) or roll back
    /// to (`SAVEPOINT_ROLLBACK`) savepoint `i_savepoint`; -1 with rollback
    /// means the whole transaction.
    pub fn savepoint(&mut self, op: i32, i_savepoint: i32) -> Result<()> {
        if !self.err_code.is_ok() {
            return Err(self.err_code);
        }
        if i_savepoint >= self.savepoints.len() as i32 {
            return Ok(());
        }
        let n_new = (i_savepoint + if op == SAVEPOINT_RELEASE { 0 } else { 1 }) as usize;
        let mut rc = Ok(());
        if op == SAVEPOINT_RELEASE {
            let rel_trunc = self.savepoints[n_new].truncate_on_release;
            let rel_sub = self.savepoints[n_new].i_sub_rec;
            self.savepoints.truncate(n_new);
            if rel_trunc && is_open(&self.sjfd) {
                if self.sjfd.as_ref().expect("open").is_in_memory_journal() {
                    let sz = (self.page_size + 4) * i64::from(rel_sub);
                    rc = self.sjfd.as_deref_mut().expect("open").truncate(sz);
                }
                self.n_sub_rec = rel_sub;
            }
        } else {
            self.savepoints.truncate(n_new);
            if self.use_wal() || is_open(&self.jfd) {
                let sp = if n_new == 0 { None } else { Some(n_new - 1) };
                rc = self.playback_savepoint(sp);
            }
        }
        rc
    }

    /// The number of open savepoints.
    pub fn savepoint_count(&self) -> usize {
        self.savepoints.len()
    }

    /// `sqlite3PagerFilename`
    pub fn filename(&self) -> &FileName {
        &self.filename
    }

    /// `memDb`: an in-memory database.
    pub fn is_mem_db(&self) -> bool {
        self.mem_db
    }

    /// `sqlite3PagerVfs`
    pub fn vfs(&self) -> &Arc<dyn Vfs> {
        &self.vfs
    }

    /// `sqlite3PagerFile`
    pub fn file(&mut self) -> Option<&mut (dyn VfsFile + 'static)> {
        self.fd.as_deref_mut()
    }

    /// `sqlite3PagerJournalname`
    pub fn journal_name(&self) -> &[u8] {
        &self.journal
    }

    /// `sqlite3PagerMovepage`: give page `id` the number `pgno` (for
    /// auto-vacuum).
    pub fn move_page(&mut self, id: PageId, pgno: Pgno, is_commit: bool) -> Result<()> {
        if self.temp_file {
            self.write(id)?;
        }
        if self.pcache.page(id).flags() & pg::DIRTY != 0 {
            self.subjournal_page_if_required(id)?;
        }
        let mut need_sync_pgno = 0;
        let fl = self.pcache.page(id).flags();
        if fl & pg::NEED_SYNC != 0 && !is_commit {
            need_sync_pgno = self.pcache.page(id).pgno();
        }
        self.pcache.set_flags(id, fl & !pg::NEED_SYNC);
        let old = self.lookup(pgno);
        if let Some(o) = old {
            if self.pcache.page(o).ref_count() > 1 {
                self.unref(o);
                return Err(ErrorCode::CORRUPT);
            }
            let f = self.pcache.page(id).flags() | (self.pcache.page(o).flags() & pg::NEED_SYNC);
            self.pcache.set_flags(id, f);
            if self.temp_file {
                self.pcache.move_page(o, self.db_size + 1);
            } else {
                self.pcache.drop_page(o);
            }
        }
        let orig = self.pcache.page(id).pgno();
        self.pcache.move_page(id, pgno);
        self.pcache.make_dirty(id);
        if self.temp_file {
            if let Some(o) = old {
                self.pcache.move_page(o, orig);
                self.unref(o);
            }
        }
        if need_sync_pgno != 0 {
            match self.get(need_sync_pgno, 0) {
                Ok(p) => {
                    let f = self.pcache.page(p).flags() | pg::NEED_SYNC;
                    self.pcache.set_flags(p, f);
                    self.pcache.make_dirty(p);
                    self.unref(p);
                }
                Err(e) => {
                    if need_sync_pgno <= self.db_orig_size {
                        if let Some(b) = self.in_journal.as_mut() {
                            b.clear(need_sync_pgno);
                        }
                    }
                    return Err(e);
                }
            }
        }
        Ok(())
    }

    /// `sqlite3PagerRekey`
    pub fn rekey(&mut self, id: PageId, new: Pgno, flags: u16) {
        // C assigns the flags directly, including the clean/dirty bits;
        // only flags consistent with the dirty list are meaningful here.
        let cur = self.pcache.page(id).flags();
        let keep = cur & (pg::CLEAN | pg::DIRTY);
        self.pcache
            .set_flags(id, (flags & !(pg::CLEAN | pg::DIRTY)) | keep);
        self.pcache.move_page(id, new);
    }

    /// `sqlite3PagerLockingMode`
    pub fn locking_mode(&mut self, mode: i32) -> i32 {
        let heap = self.wal.as_ref().is_some_and(Wal::heap_memory);
        if mode >= 0 && !self.temp_file && !heap {
            self.exclusive_mode = mode != 0;
        }
        i32::from(self.exclusive_mode)
    }

    /// `sqlite3PagerSetJournalMode`
    pub fn set_journal_mode(&mut self, mode: i32) -> i32 {
        let e_old = self.journal_mode;
        let mut e_mode = mode as u8;
        if self.mem_db && e_mode != journal_mode::MEMORY && e_mode != journal_mode::OFF {
            e_mode = e_old;
        }
        if e_mode != e_old {
            self.journal_mode = e_mode;
            if !self.exclusive_mode && (e_old & 5) == 1 && (e_mode & 1) == 0 {
                // From DELETE/PERSIST/TRUNCATE to DELETE or MEMORY/WAL:
                // delete a persisted journal.
                self.jfd = None;
                let vfs = Arc::clone(&self.vfs);
                if self.e_lock >= RESERVED_LOCK {
                    let _ = vfs.delete(&self.journal, false);
                } else {
                    let mut rc = Ok(());
                    let state = self.e_state;
                    if state == OPEN {
                        rc = self.shared_lock();
                    }
                    if self.e_state == READER {
                        rc = self.lock_db(RESERVED_LOCK);
                    }
                    if rc.is_ok() {
                        let _ = vfs.delete(&self.journal, false);
                    }
                    if rc.is_ok() && state == READER {
                        let _ = self.unlock_db(SHARED_LOCK);
                    } else if state == OPEN {
                        self.pager_unlock();
                    }
                }
            } else if e_mode == journal_mode::OFF || e_mode == journal_mode::MEMORY {
                self.jfd = None;
            }
        }
        i32::from(self.journal_mode)
    }

    /// `sqlite3PagerGetJournalMode`
    pub fn journal_mode(&self) -> u8 {
        self.journal_mode
    }

    /// `sqlite3PagerOkToChangeJournalMode`
    pub fn ok_to_change_journal_mode(&self) -> bool {
        !(self.e_state >= WRITER_CACHEMOD || (is_open(&self.jfd) && self.journal_off > 0))
    }

    /// `sqlite3PagerJournalSizeLimit`
    pub fn journal_size_limit(&mut self, limit: i64) -> i64 {
        if limit >= -1 {
            self.journal_size_limit = limit;
            if let Some(w) = self.wal.as_mut() {
                w.limit(limit);
            }
        }
        self.journal_size_limit
    }

    /// `sqlite3PagerClearCache`
    pub fn clear_cache(&mut self) {
        if !self.temp_file {
            self.reset();
        }
    }

    /// The pager state (`eState`), for tests.
    pub fn state(&self) -> u8 {
        self.e_state
    }

    /// `sqlite3PagerStats` (testing): references, pages cached, cache size,
    /// database size (-1 in the OPEN state), state, error code, hits,
    /// misses, 0, pages read and pages written.
    pub fn stats(&self) -> [i32; 11] {
        [
            self.pcache.ref_count() as i32,
            self.pcache.page_count() as i32,
            self.pcache.cache_size() as i32,
            if self.e_state == OPEN {
                -1
            } else {
                self.db_size as i32
            },
            i32::from(self.e_state),
            self.err_code.0,
            (self.stat[PAGER_STAT_HIT] & 0x7fff_ffff) as i32,
            (self.stat[PAGER_STAT_MISS] & 0x7fff_ffff) as i32,
            0,
            self.n_read,
            (self.stat[PAGER_STAT_WRITE] & 0x7fff_ffff) as i32,
        ]
    }

    /// `PAGER_SJ_PGNO`: the page holding the lock bytes, never used.
    pub fn lck_pgno(&self) -> Pgno {
        self.lck_pgno
    }

    /// Is a WAL open (`pagerUseWal`)?
    pub fn has_wal(&self) -> bool {
        self.wal.is_some()
    }

    /// The error code of the error state, `OK` otherwise.
    pub fn error_code(&self) -> ErrorCode {
        self.err_code
    }

    // -----------------------------------------------------------------
    // WAL mode
    // -----------------------------------------------------------------

    /// `sqlite3PagerCheckpoint`: the result and `(frames in the WAL,
    /// frames checkpointed)`, `-1` where not known.
    pub fn checkpoint(&mut self, mode: i32) -> (Result<()>, i32, i32) {
        self.checkpoint_interruptible(mode, None)
    }

    /// [`Pager::checkpoint`], stopped with `SQLITE_INTERRUPT` when the
    /// connection's `interrupt` flag is set between pages.
    pub fn checkpoint_interruptible(
        &mut self,
        mode: i32,
        interrupt: Option<crate::connection::InterruptHandle>,
    ) -> (Result<()>, i32, i32) {
        let Some(wal) = self.wal.as_mut() else {
            return (Ok(()), -1, -1);
        };
        wal.interrupt = interrupt;
        let fd = self.fd.as_deref_mut().expect("db open");
        let busy = if mode <= crate::wal::CHECKPOINT_PASSIVE {
            None
        } else {
            self.busy_handler.as_mut()
        };
        let mut buf = std::mem::take(&mut self.tmp_space);
        let ps = self.page_size as usize;
        let r = wal.checkpoint(fd, mode, busy, self.wal_sync_flags, ps, &mut buf);
        wal.interrupt = None;
        self.tmp_space = buf;
        r
    }

    /// `sqlite3PagerWalCallback`
    pub fn wal_callback(&mut self) -> i32 {
        self.wal.as_mut().map_or(0, Wal::callback)
    }

    /// `sqlite3PagerWalSupported`
    pub fn wal_supported(&self) -> bool {
        if self.no_lock {
            return false;
        }
        self.exclusive_mode || self.fd.as_ref().is_some_and(|f| f.has_shm())
    }

    /// `pagerExclusiveLock`
    fn exclusive_lock_or_restore(&mut self) -> Result<()> {
        let orig = self.e_lock;
        let rc = self.lock_db(EXCLUSIVE_LOCK);
        if rc.is_err() {
            let _ = self.unlock_db(orig);
        }
        rc
    }

    /// `pagerOpenWal`
    fn open_wal_internal(&mut self) -> Result<()> {
        if self.exclusive_mode {
            self.exclusive_lock_or_restore()?;
        }
        let fd = self.fd.as_deref_mut().expect("db open");
        let w = Wal::open(
            Arc::clone(&self.vfs),
            fd,
            &self.wal_name,
            self.exclusive_mode,
            self.journal_size_limit,
        )?;
        self.wal = Some(w);
        self.fix_maplimit();
        Ok(())
    }

    /// `sqlite3PagerOpenWal`: switch to WAL mode.  Returns whether a WAL
    /// was already open.
    pub fn open_wal_mode(&mut self, _hint: Option<()>) -> Result<bool> {
        if !self.temp_file && self.wal.is_none() {
            if !self.wal_supported() {
                return Err(ErrorCode::CANTOPEN);
            }
            self.jfd = None;
            self.open_wal_internal()?;
            self.journal_mode = journal_mode::WAL;
            self.e_state = OPEN;
            Ok(false)
        } else {
            Ok(true)
        }
    }

    /// `sqlite3PagerCloseWal`: leave WAL mode (checkpointing and deleting
    /// the WAL).
    pub fn close_wal(&mut self) -> Result<()> {
        if self.wal.is_none() {
            self.lock_db(SHARED_LOCK)?;
            let exists = self.vfs.access(&self.wal_name, AccessCheck::Exists)?;
            if exists {
                self.open_wal_internal()?;
            }
        }
        if self.wal.is_some() {
            self.exclusive_lock_or_restore()?;
            let wal = self.wal.take().expect("checked");
            let fd = self.fd.as_deref_mut().expect("db open");
            let mut buf = std::mem::take(&mut self.tmp_space);
            let rc = wal.close(
                fd,
                self.wal_sync_flags,
                self.page_size as usize,
                Some(&mut buf[..]),
            );
            self.tmp_space = buf;
            self.fix_maplimit();
            if rc.is_err() && !self.exclusive_mode {
                let _ = self.unlock_db(SHARED_LOCK);
            }
            return rc;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn super_journal_names() {
        assert!(is_super_jrnl_name(b"/x/test.db-mj01234D9AB"));
        assert!(!is_super_jrnl_name(b"/x/test.db-mj01234D8AB"));
        assert!(!is_super_jrnl_name(b"-mj12345"));
        assert!(!is_super_jrnl_name(b"/x/test.db-mx01234D9AB"));
    }
}
