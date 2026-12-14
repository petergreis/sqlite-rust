//! The write-ahead log: port of `wal.c`.
//!
//! In WAL mode, changes are appended to `<db>-wal` as frames (a page plus
//! a 24-byte header) instead of being written to the database, and readers
//! find the newest copy of each page through the *wal-index*, a hash table
//! in shared memory (`<db>-shm`, mapped through the VFS).  Checkpoints copy
//! frames back into the database.
//!
//! Everything that other processes see is identical to C: the WAL file
//! format and its checksums, the wal-index layout (headers, checkpoint
//! info, read marks, hash tables), and the locking protocol on the eight
//! wal-index lock slots.  C and Rust connections can therefore share a WAL
//! database concurrently.
//!
//! # Differences in shape
//!
//! * The database file is not stored in the [`Wal`]; methods that need it
//!   (for the wal-index mapping, locks and checkpoints) take it as a
//!   parameter.  The pager owns both.
//! * Wal-index pages are [`ShmRegion`] handles with atomic accessors, not
//!   raw pointers.  Heap-memory mode (`unix-excl`, `locking_mode=EXCLUSIVE`
//!   before the first read) uses heap regions with the same layout.
//! * `sqlite3WalUndo` returns the page numbers to undo instead of calling
//!   back into the pager.
//! * Not ported: snapshots (`SQLITE_ENABLE_SNAPSHOT`), blocking locks
//!   (`SQLITE_ENABLE_SETLK_TIMEOUT`) and Windows structured exception
//!   handling, none of which are in a default build.

use std::sync::atomic::Ordering;
use std::sync::Arc;

use crate::error::{ErrorCode, Result};
use crate::os::shm_region::ShmMemory;
use crate::os::{
    FileControl, FileName, IoCap, LockLevel, OpenFlags, ShmLockOp, ShmRegion, SyncFlags, Vfs,
    VfsFile,
};
use crate::pcache::{flags as pg, PageCache, PageId, Pgno};

/// `SQLITE_CHECKPOINT_NOOP`
pub const CHECKPOINT_NOOP: i32 = -1;
/// `SQLITE_CHECKPOINT_PASSIVE`
pub const CHECKPOINT_PASSIVE: i32 = 0;
/// `SQLITE_CHECKPOINT_FULL`
pub const CHECKPOINT_FULL: i32 = 1;
/// `SQLITE_CHECKPOINT_RESTART`
pub const CHECKPOINT_RESTART: i32 = 2;
/// `SQLITE_CHECKPOINT_TRUNCATE`
pub const CHECKPOINT_TRUNCATE: i32 = 3;

const WAL_MAX_VERSION: u32 = 3_007_000;
const WALINDEX_MAX_VERSION: u32 = 3_007_000;

const WAL_WRITE_LOCK: usize = 0;
const WAL_ALL_BUT_WRITE: usize = 1;
const WAL_CKPT_LOCK: usize = 1;
const WAL_RECOVER_LOCK: usize = 2;
const fn wal_read_lock(i: usize) -> usize {
    3 + i
}
/// `WAL_NREADER`
const WAL_NREADER: usize = crate::os::SHM_NLOCK - 3;
const READMARK_NOT_USED: u32 = 0xffff_ffff;

/// `sizeof(WalIndexHdr)`
const HDR_SIZE: usize = 48;
/// Offsets in `WalCkptInfo`, which follows the two header copies.
const CKPT_BASE: usize = 2 * HDR_SIZE;
const CKPT_NBACKFILL: usize = CKPT_BASE;
const fn ckpt_read_mark(i: usize) -> usize {
    CKPT_BASE + 4 + 4 * i
}
const CKPT_NBACKFILL_ATTEMPTED: usize = CKPT_BASE + 4 + 4 * WAL_NREADER + 8;
/// `WALINDEX_HDR_SIZE`
const WALINDEX_HDR_SIZE: usize = CKPT_BASE + 40;

const WAL_FRAME_HDRSIZE: usize = 24;
const WAL_HDRSIZE: usize = 32;
const WAL_MAGIC: u32 = 0x377f_0682;

const HASHTABLE_NPAGE: u32 = 4096;
const HASHTABLE_HASH_1: u32 = 383;
const HASHTABLE_NSLOT: u32 = HASHTABLE_NPAGE * 2;
const HASHTABLE_NPAGE_ONE: u32 = HASHTABLE_NPAGE - (WALINDEX_HDR_SIZE / 4) as u32;
/// `WALINDEX_PGSZ`: bytes per wal-index page.
pub const WALINDEX_PGSZ: usize = 2 * HASHTABLE_NSLOT as usize + 4 * HASHTABLE_NPAGE as usize;
/// Byte offset of the hash slots in a wal-index page.
const HASH_OFFSET: usize = 4 * HASHTABLE_NPAGE as usize;

const WAL_NORMAL_MODE: u8 = 0;
const WAL_EXCLUSIVE_MODE: u8 = 1;
const WAL_HEAPMEMORY_MODE: u8 = 2;

const WAL_RDONLY: u8 = 1;
const WAL_SHM_RDONLY: u8 = 2;

const WAL_RETRY_PROTOCOL_LIMIT: i32 = 100;

/// `SQLITE_BIGENDIAN`
const BIGENDIAN: u8 = if cfg!(target_endian = "big") { 1 } else { 0 };

/// `SQLITE_FCNTL_CKPT_DONE` / `CKPT_START`
const FCNTL_CKPT_DONE: i32 = 37;
const FCNTL_CKPT_START: i32 = 39;

/// `walFrameOffset`
fn frame_offset(i_frame: u32, sz_page: u32) -> i64 {
    WAL_HDRSIZE as i64 + i64::from(i_frame - 1) * (i64::from(sz_page) + WAL_FRAME_HDRSIZE as i64)
}

fn get4(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}
fn put4(b: &mut [u8], v: u32) {
    b[..4].copy_from_slice(&v.to_be_bytes());
}

/// `walChecksumBytes`: the Fletcher-like checksum over `a` (a multiple of 8
/// bytes) taken as native (or, with `native` false, byte-swapped) 32-bit
/// words, continuing from `init`.
fn checksum_bytes(native: bool, a: &[u8], init: Option<[u32; 2]>) -> [u32; 2] {
    debug_assert!(a.len() >= 8 && a.len() % 8 == 0);
    let [mut s1, mut s2] = init.unwrap_or([0, 0]);
    for w in a.chunks_exact(8) {
        let mut x = u32::from_ne_bytes([w[0], w[1], w[2], w[3]]);
        let mut y = u32::from_ne_bytes([w[4], w[5], w[6], w[7]]);
        if !native {
            x = x.swap_bytes();
            y = y.swap_bytes();
        }
        s1 = s1.wrapping_add(x).wrapping_add(s2);
        s2 = s2.wrapping_add(y).wrapping_add(s1);
    }
    [s1, s2]
}

/// `WalIndexHdr`, kept in host byte order as in shared memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct WalIndexHdr {
    i_version: u32,
    unused: u32,
    i_change: u32,
    is_init: u8,
    big_end_cksum: u8,
    sz_page: u16,
    mx_frame: u32,
    n_page: u32,
    a_frame_cksum: [u32; 2],
    /// The two salts, as the raw bytes of the WAL header.
    a_salt: [u8; 8],
    a_cksum: [u32; 2],
}

impl WalIndexHdr {
    fn to_bytes(self) -> [u8; HDR_SIZE] {
        let mut b = [0u8; HDR_SIZE];
        b[0..4].copy_from_slice(&self.i_version.to_ne_bytes());
        b[4..8].copy_from_slice(&self.unused.to_ne_bytes());
        b[8..12].copy_from_slice(&self.i_change.to_ne_bytes());
        b[12] = self.is_init;
        b[13] = self.big_end_cksum;
        b[14..16].copy_from_slice(&self.sz_page.to_ne_bytes());
        b[16..20].copy_from_slice(&self.mx_frame.to_ne_bytes());
        b[20..24].copy_from_slice(&self.n_page.to_ne_bytes());
        b[24..28].copy_from_slice(&self.a_frame_cksum[0].to_ne_bytes());
        b[28..32].copy_from_slice(&self.a_frame_cksum[1].to_ne_bytes());
        b[32..40].copy_from_slice(&self.a_salt);
        b[40..44].copy_from_slice(&self.a_cksum[0].to_ne_bytes());
        b[44..48].copy_from_slice(&self.a_cksum[1].to_ne_bytes());
        b
    }

    fn from_bytes(b: &[u8]) -> Self {
        let u = |i: usize| u32::from_ne_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
        let mut salt = [0u8; 8];
        salt.copy_from_slice(&b[32..40]);
        WalIndexHdr {
            i_version: u(0),
            unused: u(4),
            i_change: u(8),
            is_init: b[12],
            big_end_cksum: b[13],
            sz_page: u16::from_ne_bytes([b[14], b[15]]),
            mx_frame: u(16),
            n_page: u(20),
            a_frame_cksum: [u(24), u(28)],
            a_salt: salt,
            a_cksum: [u(40), u(44)],
        }
    }
}

/// `walHash`
fn wal_hash(i_page: u32) -> u32 {
    i_page.wrapping_mul(HASHTABLE_HASH_1) & (HASHTABLE_NSLOT - 1)
}
/// `walNextHash`
fn wal_next_hash(k: u32) -> u32 {
    (k + 1) & (HASHTABLE_NSLOT - 1)
}

/// `walFramePage`: which wal-index page holds frame `i_frame`.
fn frame_page(i_frame: u32) -> usize {
    ((i_frame + HASHTABLE_NPAGE - HASHTABLE_NPAGE_ONE - 1) / HASHTABLE_NPAGE) as usize
}

/// `WalHashLoc`
struct HashLoc {
    page: ShmRegion,
    /// Byte offset of `aPgno[0]`.
    pgno_base: usize,
    i_zero: u32,
}

impl HashLoc {
    fn pgno(&self, k: u32) -> u32 {
        self.page
            .load_u32(self.pgno_base + 4 * k as usize, Ordering::Relaxed)
    }
    fn set_pgno(&self, k: u32, v: u32) {
        self.page
            .store_u32(self.pgno_base + 4 * k as usize, v, Ordering::Relaxed);
    }
    fn hash(&self, k: u32) -> u32 {
        u32::from(
            self.page
                .load_u16(HASH_OFFSET + 2 * k as usize, Ordering::Acquire),
        )
    }
    fn set_hash(&self, k: u32, v: u16) {
        self.page
            .store_u16(HASH_OFFSET + 2 * k as usize, v, Ordering::Release);
    }
    /// Number of `aPgno` entries in this page.
    fn n_pgno(&self) -> u32 {
        ((HASH_OFFSET - self.pgno_base) / 4) as u32
    }
    fn zero_bytes(&self, from: usize, to: usize) {
        // Word stores: every range here is 4-byte aligned.
        let mut o = from;
        while o < to {
            self.page.store_u32(o, 0, Ordering::Relaxed);
            o += 4;
        }
    }
}

/// `sqlite3_log`-style message.
fn log(code: ErrorCode, msg: String) {
    crate::log::log(code, msg.as_bytes());
}

/// An open write-ahead log (`Wal`).
pub struct Wal {
    /// The connection's interrupt flag, which a checkpoint checks between
    /// pages (`db->u1.isInterrupted`).
    pub interrupt: Option<crate::connection::InterruptHandle>,
    vfs: Arc<dyn Vfs>,
    wal_fd: Box<dyn VfsFile>,
    i_callback: u32,
    mx_wal_size: i64,
    /// `apWiData`: mapped (or heap) wal-index pages.
    wi_data: Vec<Option<ShmRegion>>,
    sz_page: u32,
    read_lock: i16,
    exclusive_mode: u8,
    write_lock: u8,
    ckpt_lock: bool,
    read_only: u8,
    truncate_on_commit: bool,
    sync_header: bool,
    pad_to_sector_boundary: bool,
    shm_unreliable: bool,
    hdr: WalIndexHdr,
    min_frame: u32,
    i_re_cksum: u32,
    wal_name: Vec<u8>,
    n_ckpt: u32,
}

impl std::fmt::Debug for Wal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Wal")
            .field("name", &String::from_utf8_lossy(&self.wal_name))
            .field("mx_frame", &self.hdr.mx_frame)
            .field("read_lock", &self.read_lock)
            .field("write_lock", &self.write_lock)
            .finish_non_exhaustive()
    }
}

/// `WAL_RETRY` inside `Result`.
const WAL_RETRY: ErrorCode = ErrorCode(-1);

impl Wal {
    // -----------------------------------------------------------------
    // Opening and closing
    // -----------------------------------------------------------------

    /// `sqlite3WalOpen`.  `no_shm`: keep the wal-index in heap memory
    /// (exclusive locking mode).
    pub fn open(
        vfs: Arc<dyn Vfs>,
        db: &mut dyn VfsFile,
        wal_name: &[u8],
        no_shm: bool,
        mx_wal_size: i64,
    ) -> Result<Wal> {
        let flags = OpenFlags::READWRITE | OpenFlags::CREATE | OpenFlags::WAL;
        let (fd, out) = crate::os::os_open(&*vfs, Some(&FileName::new(wal_name)), flags)?;
        let i_dc = db.device_characteristics();
        Ok(Wal {
            interrupt: None,
            vfs,
            wal_fd: fd,
            i_callback: 0,
            mx_wal_size,
            wi_data: Vec::new(),
            sz_page: 0,
            read_lock: -1,
            exclusive_mode: if no_shm {
                WAL_HEAPMEMORY_MODE
            } else {
                WAL_NORMAL_MODE
            },
            write_lock: 0,
            ckpt_lock: false,
            read_only: if out.contains(OpenFlags::READONLY) {
                WAL_RDONLY
            } else {
                0
            },
            truncate_on_commit: false,
            sync_header: !i_dc.contains(IoCap::SEQUENTIAL),
            pad_to_sector_boundary: !i_dc.contains(IoCap::POWERSAFE_OVERWRITE),
            shm_unreliable: false,
            hdr: WalIndexHdr::default(),
            min_frame: 0,
            i_re_cksum: 0,
            wal_name: wal_name.to_vec(),
            n_ckpt: 0,
        })
    }

    /// `sqlite3WalClose`.  With `buf` (a page-sized buffer), try to
    /// checkpoint and delete the WAL if no other connection uses it.
    pub fn close(
        mut self,
        db: &mut dyn VfsFile,
        sync_flags: u32,
        page_size: usize,
        buf: Option<&mut [u8]>,
    ) -> Result<()> {
        let mut is_delete = false;
        let mut rc = Ok(());
        if let Some(buf) = buf {
            rc = db.lock(LockLevel::Exclusive);
            if rc.is_ok() {
                if self.exclusive_mode == WAL_NORMAL_MODE {
                    self.exclusive_mode = WAL_EXCLUSIVE_MODE;
                }
                rc = self
                    .checkpoint(db, CHECKPOINT_PASSIVE, None, sync_flags, page_size, buf)
                    .0;
                if rc.is_ok() {
                    let mut fc = FileControl::PersistWal(-1);
                    crate::os::os_file_control_hint(db, &mut fc);
                    let persist = matches!(fc, FileControl::PersistWal(1));
                    if !persist {
                        is_delete = true;
                    } else if self.mx_wal_size >= 0 {
                        self.limit_size(0);
                    }
                }
            }
        }
        self.index_close(db, is_delete);
        let vfs = Arc::clone(&self.vfs);
        let name = self.wal_name.clone();
        drop(self);
        if is_delete {
            crate::malloc::begin_benign_malloc();
            let _ = vfs.delete(&name, false);
            crate::malloc::end_benign_malloc();
        }
        rc
    }

    /// `walIndexClose`
    fn index_close(&mut self, db: &mut dyn VfsFile, is_delete: bool) {
        if self.exclusive_mode == WAL_HEAPMEMORY_MODE || self.shm_unreliable {
            for p in &mut self.wi_data {
                *p = None;
            }
        }
        if self.exclusive_mode != WAL_HEAPMEMORY_MODE {
            let _ = db.shm_unmap(is_delete);
        }
    }

    /// `sqlite3WalLimit`
    pub fn limit(&mut self, limit: i64) {
        self.mx_wal_size = limit;
    }

    /// `walLimitSize`
    fn limit_size(&mut self, n_max: i64) {
        crate::malloc::begin_benign_malloc();
        let rx = self.wal_fd.file_size().and_then(|sz| {
            if sz > n_max {
                self.wal_fd.truncate(n_max)
            } else {
                Ok(())
            }
        });
        crate::malloc::end_benign_malloc();
        if let Err(e) = rx {
            log(
                e,
                format!(
                    "cannot limit WAL size: {}",
                    String::from_utf8_lossy(&self.wal_name)
                ),
            );
        }
    }

    // -----------------------------------------------------------------
    // The wal-index
    // -----------------------------------------------------------------

    /// `walIndexPage` (with `walIndexPageRealloc`).
    fn index_page(&mut self, db: &mut dyn VfsFile, i_page: usize) -> Result<Option<ShmRegion>> {
        if let Some(Some(p)) = self.wi_data.get(i_page) {
            return Ok(Some(p.clone()));
        }
        if self.wi_data.len() <= i_page {
            self.wi_data.resize(i_page + 1, None);
        }
        let mut rc = Ok(());
        if self.exclusive_mode == WAL_HEAPMEMORY_MODE {
            let mem = Arc::new(ShmMemory::heap(WALINDEX_PGSZ));
            self.wi_data[i_page] = Some(ShmRegion::new(mem, 0, WALINDEX_PGSZ));
        } else {
            match db.shm_map(i_page, WALINDEX_PGSZ, self.write_lock) {
                Ok(m) => {
                    if m.readonly {
                        // C: SQLITE_READONLY with a mapping.
                        self.read_only |= WAL_SHM_RDONLY;
                    }
                    self.wi_data[i_page] = m.region;
                    if i_page > 0 && crate::malloc::fault_sim(600) != 0 {
                        rc = Err(ErrorCode::NOMEM);
                    }
                }
                Err(e) => {
                    if e.primary() == ErrorCode::READONLY {
                        self.read_only |= WAL_SHM_RDONLY;
                    }
                    rc = Err(e);
                }
            }
        }
        rc.map(|()| self.wi_data[i_page].clone())
    }

    fn page0(&self) -> &ShmRegion {
        self.wi_data[0]
            .as_ref()
            .expect("wal-index page 0 is mapped")
    }

    /// `walIndexHdr`: the live header in shared memory (first copy).
    fn live_hdr(&self) -> WalIndexHdr {
        let mut b = [0u8; HDR_SIZE];
        self.page0().read_bytes(0, &mut b);
        WalIndexHdr::from_bytes(&b)
    }

    fn ckpt_load(&self, off: usize) -> u32 {
        self.page0().load_u32(off, Ordering::Acquire)
    }
    fn ckpt_store(&self, off: usize, v: u32) {
        self.page0().store_u32(off, v, Ordering::Release);
    }

    /// `walShmBarrier`
    fn shm_barrier(&self, db: &mut dyn VfsFile) {
        if self.exclusive_mode != WAL_HEAPMEMORY_MODE {
            db.shm_barrier();
        }
    }

    /// `walIndexWriteHdr`
    fn index_write_hdr(&mut self, db: &mut dyn VfsFile) {
        self.hdr.is_init = 1;
        self.hdr.i_version = WALINDEX_MAX_VERSION;
        let b = self.hdr.to_bytes();
        self.hdr.a_cksum = checksum_bytes(true, &b[..40], None);
        let b = self.hdr.to_bytes();
        let p0 = self.page0().clone();
        p0.write_bytes(HDR_SIZE, &b);
        self.shm_barrier(db);
        p0.write_bytes(0, &b);
    }

    /// `walEncodeFrame`
    fn encode_frame(
        &mut self,
        i_page: u32,
        n_truncate: u32,
        data: &[u8],
        frame: &mut [u8; WAL_FRAME_HDRSIZE],
    ) {
        put4(&mut frame[0..], i_page);
        put4(&mut frame[4..], n_truncate);
        if self.i_re_cksum == 0 {
            frame[8..16].copy_from_slice(&self.hdr.a_salt);
            let native = self.hdr.big_end_cksum == BIGENDIAN;
            let mut ck = checksum_bytes(native, &frame[..8], Some(self.hdr.a_frame_cksum));
            ck = checksum_bytes(native, &data[..self.sz_page as usize], Some(ck));
            self.hdr.a_frame_cksum = ck;
            put4(&mut frame[16..], ck[0]);
            put4(&mut frame[20..], ck[1]);
        } else {
            frame[8..24].fill(0);
        }
    }

    /// `walDecodeFrame`: `Some((pgno, nTruncate))` if the frame is valid
    /// (and advances the running checksum).
    fn decode_frame(&mut self, data: &[u8], frame: &[u8]) -> Option<(u32, u32)> {
        if self.hdr.a_salt != frame[8..16] {
            return None;
        }
        let pgno = get4(&frame[0..]);
        if pgno == 0 {
            return None;
        }
        if self.sz_page == 0 {
            return None;
        }
        let native = self.hdr.big_end_cksum == BIGENDIAN;
        let mut ck = checksum_bytes(native, &frame[..8], Some(self.hdr.a_frame_cksum));
        ck = checksum_bytes(native, &data[..self.sz_page as usize], Some(ck));
        self.hdr.a_frame_cksum = ck;
        if ck[0] != get4(&frame[16..]) || ck[1] != get4(&frame[20..]) {
            return None;
        }
        Some((pgno, get4(&frame[4..])))
    }

    // -----------------------------------------------------------------
    // Locks
    // -----------------------------------------------------------------

    fn lock_shared(&self, db: &mut dyn VfsFile, idx: usize) -> Result<()> {
        if self.exclusive_mode != 0 {
            return Ok(());
        }
        db.shm_lock(idx, 1, ShmLockOp::LockShared)
    }
    fn unlock_shared(&self, db: &mut dyn VfsFile, idx: usize) {
        if self.exclusive_mode != 0 {
            return;
        }
        let _ = db.shm_lock(idx, 1, ShmLockOp::UnlockShared);
    }
    fn lock_exclusive(&self, db: &mut dyn VfsFile, idx: usize, n: usize) -> Result<()> {
        if self.exclusive_mode != 0 {
            return Ok(());
        }
        db.shm_lock(idx, n, ShmLockOp::LockExclusive)
    }
    fn unlock_exclusive(&self, db: &mut dyn VfsFile, idx: usize, n: usize) {
        if self.exclusive_mode != 0 {
            return;
        }
        let _ = db.shm_lock(idx, n, ShmLockOp::UnlockExclusive);
    }

    /// `walBusyLock`
    fn busy_lock(
        &self,
        db: &mut dyn VfsFile,
        busy: &mut Option<&mut Box<dyn FnMut() -> bool + Send>>,
        idx: usize,
        n: usize,
    ) -> Result<()> {
        loop {
            let rc = self.lock_exclusive(db, idx, n);
            if rc == Err(ErrorCode::BUSY) {
                if let Some(b) = busy.as_mut() {
                    if b() {
                        continue;
                    }
                }
            }
            return rc;
        }
    }

    // -----------------------------------------------------------------
    // Hash tables
    // -----------------------------------------------------------------

    /// `walHashGet`
    fn hash_get(&mut self, db: &mut dyn VfsFile, i_hash: usize) -> Result<HashLoc> {
        let page = self.index_page(db, i_hash)?.ok_or(ErrorCode::ERROR)?;
        let (pgno_base, i_zero) = if i_hash == 0 {
            (WALINDEX_HDR_SIZE, 0)
        } else {
            (
                0,
                HASHTABLE_NPAGE_ONE + (i_hash as u32 - 1) * HASHTABLE_NPAGE,
            )
        };
        Ok(HashLoc {
            page,
            pgno_base,
            i_zero,
        })
    }

    /// `walFramePgno`
    fn frame_pgno(&self, i_frame: u32) -> u32 {
        let i_hash = frame_page(i_frame);
        let page = self.wi_data[i_hash].as_ref().expect("mapped");
        if i_hash == 0 {
            page.load_u32(
                WALINDEX_HDR_SIZE + 4 * (i_frame - 1) as usize,
                Ordering::Relaxed,
            )
        } else {
            let k = (i_frame - 1 - HASHTABLE_NPAGE_ONE) % HASHTABLE_NPAGE;
            page.load_u32(4 * k as usize, Ordering::Relaxed)
        }
    }

    /// `walCleanupHash`: remove entries for frames after `hdr.mxFrame`.
    fn cleanup_hash(&mut self, db: &mut dyn VfsFile) {
        if self.hdr.mx_frame == 0 {
            return;
        }
        let Ok(loc) = self.hash_get(db, frame_page(self.hdr.mx_frame)) else {
            return;
        };
        let i_limit = self.hdr.mx_frame - loc.i_zero;
        for i in 0..HASHTABLE_NSLOT {
            if loc.hash(i) > i_limit {
                loc.set_hash(i, 0);
            }
        }
        loc.zero_bytes(loc.pgno_base + 4 * i_limit as usize, HASH_OFFSET);
    }

    /// `walIndexAppend`: record that frame `i_frame` holds page `i_page`.
    fn index_append(&mut self, db: &mut dyn VfsFile, i_frame: u32, i_page: u32) -> Result<()> {
        let loc = self.hash_get(db, frame_page(i_frame))?;
        let idx = i_frame - loc.i_zero;
        if idx == 1 {
            loc.zero_bytes(loc.pgno_base, WALINDEX_PGSZ);
        }
        if loc.pgno(idx - 1) != 0 {
            self.cleanup_hash(db);
        }
        let mut n_collide = idx as i64;
        let mut key = wal_hash(i_page);
        while loc.hash(key) != 0 {
            if n_collide == 0 {
                return Err(ErrorCode::CORRUPT);
            }
            n_collide -= 1;
            key = wal_next_hash(key);
        }
        loc.set_pgno((idx - 1) & (HASHTABLE_NPAGE - 1), i_page);
        loc.set_hash(key, idx as u16);
        Ok(())
    }

    /// `walIndexRecover`: rebuild the wal-index from the WAL file.
    fn index_recover(&mut self, db: &mut dyn VfsFile) -> Result<()> {
        let i_lock = WAL_ALL_BUT_WRITE + usize::from(self.ckpt_lock);
        self.lock_exclusive(db, i_lock, wal_read_lock(0) - i_lock)?;
        let rc = self.index_recover_locked(db);
        self.unlock_exclusive(db, i_lock, wal_read_lock(0) - i_lock);
        rc
    }

    fn index_recover_locked(&mut self, db: &mut dyn VfsFile) -> Result<()> {
        let mut frame_cksum = [0u32; 2];
        self.hdr = WalIndexHdr::default();
        let n_size = self.wal_fd.file_size()?;
        let mut rc = Ok(());
        'finished: {
            if n_size <= WAL_HDRSIZE as i64 {
                break 'finished;
            }
            let mut buf = [0u8; WAL_HDRSIZE];
            self.wal_fd.read(&mut buf, 0)?;
            let magic = get4(&buf[0..]);
            let sz_page = get4(&buf[8..]);
            if magic & 0xFFFF_FFFE != WAL_MAGIC
                || sz_page & sz_page.wrapping_sub(1) != 0
                || !(512..=65536).contains(&sz_page)
            {
                break 'finished;
            }
            self.hdr.big_end_cksum = (magic & 1) as u8;
            self.sz_page = sz_page;
            self.n_ckpt = get4(&buf[12..]);
            self.hdr.a_salt.copy_from_slice(&buf[16..24]);
            self.hdr.a_frame_cksum =
                checksum_bytes(self.hdr.big_end_cksum == BIGENDIAN, &buf[..24], None);
            if self.hdr.a_frame_cksum[0] != get4(&buf[24..])
                || self.hdr.a_frame_cksum[1] != get4(&buf[28..])
            {
                break 'finished;
            }
            if get4(&buf[4..]) != WAL_MAX_VERSION {
                rc = Err(ErrorCode::CANTOPEN);
                break 'finished;
            }
            let sz_frame = sz_page as usize + WAL_FRAME_HDRSIZE;
            let mut a_frame = vec![0u8; sz_frame];
            let i_last_frame = ((n_size - WAL_HDRSIZE as i64) / sz_frame as i64) as u32;
            let mut i_pg = 0usize;
            while i_pg <= frame_page(i_last_frame) {
                let i_last = i_last_frame.min(HASHTABLE_NPAGE_ONE + i_pg as u32 * HASHTABLE_NPAGE);
                let i_first = 1 + if i_pg == 0 {
                    0
                } else {
                    HASHTABLE_NPAGE_ONE + (i_pg as u32 - 1) * HASHTABLE_NPAGE
                };
                let share = match self.index_page(db, i_pg) {
                    Ok(Some(s)) => s,
                    Ok(None) => break,
                    Err(e) => return Err(e),
                };
                // Build the page in private memory, then copy it in.
                let private =
                    ShmRegion::new(Arc::new(ShmMemory::heap(WALINDEX_PGSZ)), 0, WALINDEX_PGSZ);
                self.wi_data[i_pg] = Some(private.clone());
                let mut i_frame = i_first;
                let mut inner_rc = Ok(());
                while i_frame <= i_last {
                    let off = frame_offset(i_frame, sz_page);
                    if let Err(e) = self.wal_fd.read(&mut a_frame, off) {
                        inner_rc = Err(e);
                        break;
                    }
                    let (hdr_part, data) = a_frame.split_at(WAL_FRAME_HDRSIZE);
                    let (hdr_part, data) = (hdr_part.to_vec(), data.to_vec());
                    let Some((pgno, n_truncate)) = self.decode_frame(&data, &hdr_part) else {
                        break;
                    };
                    if let Err(e) = self.index_append(db, i_frame, pgno) {
                        inner_rc = Err(e);
                        break;
                    }
                    if n_truncate != 0 {
                        self.hdr.mx_frame = i_frame;
                        self.hdr.n_page = n_truncate;
                        self.hdr.sz_page = ((sz_page & 0xff00) | (sz_page >> 16)) as u16;
                        frame_cksum = self.hdr.a_frame_cksum;
                    }
                    i_frame += 1;
                }
                self.wi_data[i_pg] = Some(share.clone());
                let n_hdr = if i_pg == 0 { WALINDEX_HDR_SIZE } else { 0 };
                let mut o = n_hdr;
                while o < WALINDEX_PGSZ {
                    share.store_u32(o, private.load_u32(o, Ordering::Relaxed), Ordering::Relaxed);
                    o += 4;
                }
                if inner_rc.is_err() {
                    // C stops the loop on a read error (rc set) and goes on
                    // to `finished` with that error.
                    rc = inner_rc;
                    break;
                }
                if i_frame <= i_last {
                    break;
                }
                i_pg += 1;
            }
        }
        rc?;
        // finished:
        self.hdr.a_frame_cksum = frame_cksum;
        self.index_write_hdr(db);
        self.ckpt_store(CKPT_NBACKFILL, 0);
        self.ckpt_store(CKPT_NBACKFILL_ATTEMPTED, self.hdr.mx_frame);
        self.ckpt_store(ckpt_read_mark(0), 0);
        for i in 1..WAL_NREADER {
            match self.lock_exclusive(db, wal_read_lock(i), 1) {
                Ok(()) => {
                    let v = if i == 1 && self.hdr.mx_frame != 0 {
                        self.hdr.mx_frame
                    } else {
                        READMARK_NOT_USED
                    };
                    self.ckpt_store(ckpt_read_mark(i), v);
                    self.unlock_exclusive(db, wal_read_lock(i), 1);
                }
                Err(ErrorCode::BUSY) => {}
                Err(e) => return Err(e),
            }
        }
        if self.hdr.n_page != 0 {
            log(
                ErrorCode::NOTICE_RECOVER_WAL,
                format!(
                    "recovered {} frames from WAL file {}",
                    self.hdr.mx_frame,
                    String::from_utf8_lossy(&self.wal_name)
                ),
            );
        }
        Ok(())
    }

    // -----------------------------------------------------------------
    // Reading
    // -----------------------------------------------------------------

    /// `walIndexTryHdr`: `Ok(changed)` if the shared header is valid.
    fn index_try_hdr(&mut self, db: &mut dyn VfsFile) -> Option<bool> {
        let p0 = self.page0().clone();
        let mut b1 = [0u8; HDR_SIZE];
        let mut b2 = [0u8; HDR_SIZE];
        p0.read_bytes(0, &mut b1);
        self.shm_barrier(db);
        p0.read_bytes(HDR_SIZE, &mut b2);
        if b1 != b2 {
            return None;
        }
        let h1 = WalIndexHdr::from_bytes(&b1);
        if h1.is_init == 0 {
            return None;
        }
        let ck = checksum_bytes(true, &b1[..40], None);
        if ck != h1.a_cksum {
            return None;
        }
        if self.hdr != h1 {
            self.hdr = h1;
            self.sz_page =
                u32::from(self.hdr.sz_page & 0xfe00) + (u32::from(self.hdr.sz_page & 0x0001) << 16);
            return Some(true);
        }
        Some(false)
    }

    /// `walIndexReadHdr`: load the current header, running recovery if
    /// needed.  Returns whether anything changed.
    fn index_read_hdr(&mut self, db: &mut dyn VfsFile) -> Result<bool> {
        let mut changed = false;
        let mut page0 = None;
        match self.index_page(db, 0) {
            Ok(p) => page0 = p,
            Err(ErrorCode::READONLY_CANTINIT) => {
                self.shm_unreliable = true;
                self.exclusive_mode = WAL_HEAPMEMORY_MODE;
                changed = true;
            }
            Err(e) => return Err(e),
        }
        let mut bad_hdr = true;
        if page0.is_some() {
            match self.index_try_hdr(db) {
                Some(c) => {
                    bad_hdr = false;
                    changed |= c;
                }
                None => bad_hdr = true,
            }
        }
        let mut rc = Ok(());
        if bad_hdr {
            if !self.shm_unreliable && self.read_only & WAL_SHM_RDONLY != 0 {
                rc = self.lock_shared(db, WAL_WRITE_LOCK);
                if rc.is_ok() {
                    self.unlock_shared(db, WAL_WRITE_LOCK);
                    rc = Err(ErrorCode::READONLY_RECOVERY);
                }
            } else {
                let had_write_lock = self.write_lock != 0;
                if !had_write_lock {
                    rc = self.lock_exclusive(db, WAL_WRITE_LOCK, 1);
                }
                if rc.is_ok() {
                    if !had_write_lock {
                        self.write_lock = 2;
                    }
                    rc = self.index_page(db, 0).map(|_| ());
                    if rc.is_ok() {
                        match self.index_try_hdr(db) {
                            Some(c) => {
                                bad_hdr = false;
                                changed |= c;
                            }
                            None => {
                                rc = self.index_recover(db);
                                changed = true;
                            }
                        }
                    }
                    if !had_write_lock {
                        self.write_lock = 0;
                        self.unlock_exclusive(db, WAL_WRITE_LOCK, 1);
                    }
                }
            }
        }
        if !bad_hdr && self.hdr.i_version != WALINDEX_MAX_VERSION {
            rc = Err(ErrorCode::CANTOPEN);
        }
        if self.shm_unreliable {
            if let Err(e) = rc {
                self.index_close(db, false);
                self.shm_unreliable = false;
                if e == ErrorCode::IOERR_SHORT_READ {
                    rc = Err(WAL_RETRY);
                }
            }
            self.exclusive_mode = WAL_NORMAL_MODE;
        }
        rc.map(|()| changed)
    }

    /// `walBeginShmUnreliable`: a read transaction when the `-shm` file
    /// cannot be written (and nobody has initialised it).
    fn begin_shm_unreliable(&mut self, db: &mut dyn VfsFile, changed: &mut bool) -> Result<()> {
        let rc = (|| {
            match self.lock_shared(db, wal_read_lock(0)) {
                Ok(()) => {}
                Err(ErrorCode::BUSY) => return Err(WAL_RETRY),
                Err(e) => return Err(e),
            }
            self.read_lock = 0;
            match db.shm_map(0, WALINDEX_PGSZ, 0) {
                Err(ErrorCode::READONLY_CANTINIT) => {}
                Err(ErrorCode::READONLY) => return Err(WAL_RETRY),
                Err(e) => return Err(e),
                Ok(m) if m.readonly => return Err(WAL_RETRY),
                Ok(_) => return Err(WAL_RETRY),
            }
            self.hdr = self.live_hdr();
            let sz_wal = self.wal_fd.file_size()?;
            if sz_wal < WAL_HDRSIZE as i64 {
                *changed = true;
                return if self.hdr.mx_frame == 0 {
                    Ok(())
                } else {
                    Err(WAL_RETRY)
                };
            }
            let mut buf = [0u8; WAL_HDRSIZE];
            self.wal_fd.read(&mut buf, 0)?;
            if self.hdr.a_salt != buf[16..24] {
                return Err(WAL_RETRY);
            }
            let sz_frame = self.sz_page as usize + WAL_FRAME_HDRSIZE;
            let mut a_frame = vec![0u8; sz_frame];
            let save = self.hdr.a_frame_cksum;
            let mut off = frame_offset(self.hdr.mx_frame + 1, self.sz_page);
            let mut r = Ok(());
            while off + sz_frame as i64 <= sz_wal {
                if let Err(e) = self.wal_fd.read(&mut a_frame, off) {
                    r = Err(e);
                    break;
                }
                let (h, d) = a_frame.split_at(WAL_FRAME_HDRSIZE);
                let (h, d) = (h.to_vec(), d.to_vec());
                match self.decode_frame(&d, &h) {
                    None => break,
                    Some((_, n_truncate)) if n_truncate != 0 => {
                        r = Err(WAL_RETRY);
                        break;
                    }
                    Some(_) => {}
                }
                off += sz_frame as i64;
            }
            self.hdr.a_frame_cksum = save;
            r
        })();
        if rc.is_err() {
            for p in &mut self.wi_data {
                *p = None;
            }
            self.shm_unreliable = false;
            self.end_read(db);
            *changed = true;
        }
        rc
    }

    /// `walTryBeginRead`
    fn try_begin_read(
        &mut self,
        db: &mut dyn VfsFile,
        changed: &mut bool,
        use_wal: bool,
        cnt: &mut i32,
    ) -> Result<()> {
        *cnt += 1;
        if *cnt > 5 {
            let c = *cnt;
            if c > WAL_RETRY_PROTOCOL_LIMIT {
                return Err(ErrorCode::PROTOCOL);
            }
            let n_delay = if c >= 10 { (c - 9) * (c - 9) * 39 } else { 1 };
            self.vfs.sleep(n_delay);
        }
        if !use_wal {
            let mut rc = Ok(());
            if !self.shm_unreliable {
                match self.index_read_hdr(db) {
                    Ok(c) => *changed |= c,
                    Err(e) => rc = Err(e),
                }
            }
            if rc == Err(ErrorCode::BUSY) {
                // A writer is running recovery, or the header is being
                // changed.  Retry unless recovery holds the lock.
                if self.wi_data.first().map_or(true, Option::is_none) {
                    rc = Err(WAL_RETRY);
                } else {
                    match self.lock_shared(db, WAL_RECOVER_LOCK) {
                        Ok(()) => {
                            self.unlock_shared(db, WAL_RECOVER_LOCK);
                            rc = Err(WAL_RETRY);
                        }
                        Err(ErrorCode::BUSY) => rc = Err(ErrorCode::BUSY_RECOVERY),
                        Err(e) => rc = Err(e),
                    }
                }
            }
            rc?;
            if self.shm_unreliable {
                return self.begin_shm_unreliable(db, changed);
            }
        }

        if !use_wal && self.ckpt_load(CKPT_NBACKFILL) == self.hdr.mx_frame {
            // The whole WAL has been checkpointed: read from the database
            // file only, holding read-lock 0.
            match self.lock_shared(db, wal_read_lock(0)) {
                Ok(()) => {
                    self.shm_barrier(db);
                    if self.live_hdr() != self.hdr {
                        self.unlock_shared(db, wal_read_lock(0));
                        return Err(WAL_RETRY);
                    }
                    self.read_lock = 0;
                    return Ok(());
                }
                Err(ErrorCode::BUSY) => {}
                Err(e) => return Err(e),
            }
        }

        let mut mx_read_mark = 0u32;
        let mut mx_i = 0usize;
        let mx_frame = self.hdr.mx_frame;
        for i in 1..WAL_NREADER {
            let this_mark = self.ckpt_load(ckpt_read_mark(i));
            if mx_read_mark <= this_mark && this_mark <= mx_frame {
                mx_read_mark = this_mark;
                mx_i = i;
            }
        }
        let mut rc = Ok(());
        if self.read_only & WAL_SHM_RDONLY == 0 && (mx_read_mark < mx_frame || mx_i == 0) {
            for i in 1..WAL_NREADER {
                rc = self.lock_exclusive(db, wal_read_lock(i), 1);
                match rc {
                    Ok(()) => {
                        self.ckpt_store(ckpt_read_mark(i), mx_frame);
                        mx_read_mark = mx_frame;
                        mx_i = i;
                        self.unlock_exclusive(db, wal_read_lock(i), 1);
                        break;
                    }
                    Err(ErrorCode::BUSY) => {}
                    Err(e) => return Err(e),
                }
            }
        }
        if mx_i == 0 {
            return Err(if rc == Err(ErrorCode::BUSY) {
                WAL_RETRY
            } else {
                ErrorCode::READONLY_CANTINIT
            });
        }
        if let Err(e) = self.lock_shared(db, wal_read_lock(mx_i)) {
            return Err(if e.primary() == ErrorCode::BUSY {
                WAL_RETRY
            } else {
                e
            });
        }
        self.min_frame = self.ckpt_load(CKPT_NBACKFILL) + 1;
        self.shm_barrier(db);
        if self.ckpt_load(ckpt_read_mark(mx_i)) != mx_read_mark || self.live_hdr() != self.hdr {
            self.unlock_shared(db, wal_read_lock(mx_i));
            return Err(WAL_RETRY);
        }
        self.read_lock = mx_i as i16;
        Ok(())
    }

    /// `sqlite3WalBeginReadTransaction`: returns whether the database may
    /// have changed since the last read transaction (the cache must be
    /// discarded).
    pub fn begin_read(&mut self, db: &mut dyn VfsFile) -> Result<bool> {
        let mut changed = false;
        let mut cnt = 0;
        loop {
            match self.try_begin_read(db, &mut changed, false, &mut cnt) {
                Err(WAL_RETRY) => continue,
                Err(e) => return Err(e),
                Ok(()) => return Ok(changed),
            }
        }
    }

    /// `sqlite3WalEndReadTransaction`
    pub fn end_read(&mut self, db: &mut dyn VfsFile) {
        if self.read_lock >= 0 {
            let _ = self.end_write(db);
            self.unlock_shared(db, wal_read_lock(self.read_lock as usize));
            self.read_lock = -1;
        }
    }

    /// `sqlite3WalFindFrame`: the frame holding the newest copy of `pgno`
    /// visible to this reader, or 0.
    pub fn find_frame(&mut self, db: &mut dyn VfsFile, pgno: Pgno) -> Result<u32> {
        let i_last = self.hdr.mx_frame;
        if i_last == 0 || (self.read_lock == 0 && !self.shm_unreliable) {
            return Ok(0);
        }
        let mut i_read = 0;
        let i_min_hash = frame_page(self.min_frame);
        let mut i_hash = frame_page(i_last) as isize;
        while i_hash >= i_min_hash as isize {
            let loc = self.hash_get(db, i_hash as usize)?;
            let mut n_collide = HASHTABLE_NSLOT as i64;
            let mut key = wal_hash(pgno);
            loop {
                let ih = loc.hash(key);
                if ih == 0 {
                    break;
                }
                let i_frame = ih + loc.i_zero;
                if i_frame <= i_last
                    && i_frame >= self.min_frame
                    && loc.pgno((ih - 1) & (HASHTABLE_NPAGE - 1)) == pgno
                {
                    i_read = i_frame;
                }
                if n_collide == 0 {
                    return Err(ErrorCode::CORRUPT);
                }
                n_collide -= 1;
                key = wal_next_hash(key);
            }
            if i_read != 0 {
                break;
            }
            i_hash -= 1;
        }
        Ok(i_read)
    }

    /// `sqlite3WalReadFrame`: read the page content of frame `i_read`.
    pub fn read_frame(&mut self, _db: &mut dyn VfsFile, i_read: u32, out: &mut [u8]) -> Result<()> {
        let sz =
            u32::from(self.hdr.sz_page & 0xfe00) + (u32::from(self.hdr.sz_page & 0x0001) << 16);
        let mut n = out.len();
        if n > sz as usize {
            out[sz as usize..].fill(0);
            n = sz as usize;
        }
        let off = frame_offset(i_read, sz) + WAL_FRAME_HDRSIZE as i64;
        self.wal_fd.read(&mut out[..n], off)
    }

    /// `sqlite3WalDbsize`: the database size in pages for this reader.
    pub fn dbsize(&self) -> Pgno {
        if self.read_lock >= 0 {
            self.hdr.n_page
        } else {
            0
        }
    }

    // -----------------------------------------------------------------
    // Writing
    // -----------------------------------------------------------------

    /// `sqlite3WalBeginWriteTransaction`
    pub fn begin_write(&mut self, db: &mut dyn VfsFile) -> Result<()> {
        if self.read_only != 0 {
            return Err(ErrorCode::READONLY);
        }
        self.lock_exclusive(db, WAL_WRITE_LOCK, 1)?;
        self.write_lock = 1;
        if self.hdr != self.live_hdr() {
            self.unlock_exclusive(db, WAL_WRITE_LOCK, 1);
            self.write_lock = 0;
            return Err(ErrorCode::BUSY_SNAPSHOT);
        }
        Ok(())
    }

    /// `sqlite3WalEndWriteTransaction`
    pub fn end_write(&mut self, db: &mut dyn VfsFile) -> Result<()> {
        if self.write_lock != 0 {
            self.unlock_exclusive(db, WAL_WRITE_LOCK, 1);
            self.write_lock = 0;
            self.i_re_cksum = 0;
            self.truncate_on_commit = false;
        }
        Ok(())
    }

    /// `sqlite3WalUndo`: abandon the frames written in this transaction.
    /// Returns the page numbers of those frames, in frame order, for the
    /// pager to reload.
    pub fn undo(&mut self, db: &mut dyn VfsFile) -> Result<Vec<Pgno>> {
        let mut pages = Vec::new();
        if self.write_lock != 0 {
            let i_max = self.hdr.mx_frame;
            self.hdr = self.live_hdr();
            for i_frame in self.hdr.mx_frame + 1..=i_max {
                pages.push(self.frame_pgno(i_frame));
            }
            if i_max != self.hdr.mx_frame {
                self.cleanup_hash(db);
            }
            self.i_re_cksum = 0;
        }
        Ok(pages)
    }

    /// `sqlite3WalSavepoint`
    pub fn savepoint(&self) -> [u32; 4] {
        [
            self.hdr.mx_frame,
            self.hdr.a_frame_cksum[0],
            self.hdr.a_frame_cksum[1],
            self.n_ckpt,
        ]
    }

    /// `sqlite3WalSavepointUndo`
    pub fn savepoint_undo(&mut self, db: &mut dyn VfsFile, data: &mut [u32; 4]) -> Result<()> {
        if data[3] != self.n_ckpt {
            data[0] = 0;
            data[3] = self.n_ckpt;
        }
        if data[0] < self.hdr.mx_frame {
            self.hdr.mx_frame = data[0];
            self.hdr.a_frame_cksum = [data[1], data[2]];
            self.cleanup_hash(db);
            if self.i_re_cksum > self.hdr.mx_frame {
                self.i_re_cksum = 0;
            }
        }
        Ok(())
    }

    /// `walRestartHdr`
    fn restart_hdr(&mut self, db: &mut dyn VfsFile, salt1: [u8; 4]) {
        self.n_ckpt = self.n_ckpt.wrapping_add(1);
        self.hdr.mx_frame = 0;
        let s0 = get4(&self.hdr.a_salt[0..]).wrapping_add(1);
        put4(&mut self.hdr.a_salt[0..], s0);
        self.hdr.a_salt[4..8].copy_from_slice(&salt1);
        self.index_write_hdr(db);
        self.ckpt_store(CKPT_NBACKFILL, 0);
        self.ckpt_store(CKPT_NBACKFILL_ATTEMPTED, 0);
        self.ckpt_store(ckpt_read_mark(1), 0);
        for i in 2..WAL_NREADER {
            self.ckpt_store(ckpt_read_mark(i), READMARK_NOT_USED);
        }
    }

    /// `walRestartLog`: start writing at the beginning of the WAL again if
    /// it has been completely checkpointed and no reader needs it.
    fn restart_log(&mut self, db: &mut dyn VfsFile) -> Result<()> {
        if self.read_lock == 0 {
            if self.ckpt_load(CKPT_NBACKFILL) > 0 {
                let mut salt1 = [0u8; 4];
                crate::random::randomness(&mut salt1);
                match self.lock_exclusive(db, wal_read_lock(1), WAL_NREADER - 1) {
                    Ok(()) => {
                        self.restart_hdr(db, salt1);
                        self.unlock_exclusive(db, wal_read_lock(1), WAL_NREADER - 1);
                    }
                    Err(ErrorCode::BUSY) => {}
                    Err(e) => return Err(e),
                }
            }
            self.unlock_shared(db, wal_read_lock(0));
            self.read_lock = -1;
            let mut cnt = 0;
            let mut not_used = false;
            loop {
                match self.try_begin_read(db, &mut not_used, true, &mut cnt) {
                    Err(WAL_RETRY) => continue,
                    r => return r,
                }
            }
        }
        Ok(())
    }

    /// `walWriteToLog` (`WalWriter` is the `sync_point`/`sync_flags`
    /// pair).
    fn write_to_log(
        &mut self,
        sync_point: i64,
        sync_flags: u32,
        content: &[u8],
        mut offset: i64,
    ) -> Result<()> {
        let mut content = content;
        if offset < sync_point && offset + content.len() as i64 >= sync_point {
            let first = (sync_point - offset) as usize;
            self.wal_fd.write(&content[..first], offset)?;
            offset += first as i64;
            content = &content[first..];
            crate::os::os_sync(&mut *self.wal_fd, SyncFlags(sync_flags & 0x03))?;
            if content.is_empty() {
                return Ok(());
            }
        }
        self.wal_fd.write(content, offset)
    }

    /// `walWriteOneFrame`
    fn write_one_frame(
        &mut self,
        sync_point: i64,
        sync_flags: u32,
        pgno: Pgno,
        data: &[u8],
        n_truncate: u32,
        offset: i64,
    ) -> Result<()> {
        let mut frame = [0u8; WAL_FRAME_HDRSIZE];
        self.encode_frame(pgno, n_truncate, data, &mut frame);
        self.write_to_log(sync_point, sync_flags, &frame, offset)?;
        self.write_to_log(
            sync_point,
            sync_flags,
            &data[..self.sz_page as usize],
            offset + WAL_FRAME_HDRSIZE as i64,
        )
    }

    /// `walRewriteChecksums`
    fn rewrite_checksums(&mut self, i_last: u32) -> Result<()> {
        let sz_page = self.sz_page;
        let mut buf = vec![0u8; sz_page as usize + WAL_FRAME_HDRSIZE];
        let cksum_off = if self.i_re_cksum == 1 {
            24
        } else {
            frame_offset(self.i_re_cksum - 1, sz_page) + 16
        };
        let r = self.wal_fd.read(&mut buf[..8], cksum_off);
        self.hdr.a_frame_cksum = [get4(&buf[0..]), get4(&buf[4..])];
        r?;
        let mut i_read = self.i_re_cksum;
        self.i_re_cksum = 0;
        while i_read <= i_last {
            let off = frame_offset(i_read, sz_page);
            self.wal_fd.read(&mut buf, off)?;
            let pgno = get4(&buf[0..]);
            let n_db = get4(&buf[4..]);
            let mut frame = [0u8; WAL_FRAME_HDRSIZE];
            let data = buf[WAL_FRAME_HDRSIZE..].to_vec();
            self.encode_frame(pgno, n_db, &data, &mut frame);
            self.wal_fd.write(&frame, off)?;
            i_read += 1;
        }
        Ok(())
    }

    /// `sqlite3WalFrames`: append the pages `list` (in order) to the WAL.
    /// With `is_commit`, the last frame is a commit frame recording the
    /// database size `n_truncate`.
    #[allow(clippy::too_many_arguments)]
    pub fn frames<E: Default>(
        &mut self,
        db: &mut dyn VfsFile,
        sz_page: usize,
        cache: &mut PageCache<E>,
        list: &[PageId],
        n_truncate: Pgno,
        is_commit: bool,
        sync_flags: u32,
    ) -> Result<()> {
        let sz_page = sz_page as u32;
        let live = self.live_hdr();
        let i_first = if self.hdr != live {
            live.mx_frame + 1
        } else {
            0
        };
        self.restart_log(db)?;

        let mut i_frame = self.hdr.mx_frame;
        if i_frame == 0 {
            let mut wal_hdr = [0u8; WAL_HDRSIZE];
            put4(&mut wal_hdr[0..], WAL_MAGIC | u32::from(BIGENDIAN));
            put4(&mut wal_hdr[4..], WAL_MAX_VERSION);
            put4(&mut wal_hdr[8..], sz_page);
            put4(&mut wal_hdr[12..], self.n_ckpt);
            if self.n_ckpt == 0 {
                crate::random::randomness(&mut self.hdr.a_salt);
            }
            wal_hdr[16..24].copy_from_slice(&self.hdr.a_salt);
            let ck = checksum_bytes(true, &wal_hdr[..24], None);
            put4(&mut wal_hdr[24..], ck[0]);
            put4(&mut wal_hdr[28..], ck[1]);
            self.sz_page = sz_page;
            self.hdr.big_end_cksum = BIGENDIAN;
            self.hdr.a_frame_cksum = ck;
            self.truncate_on_commit = true;
            self.wal_fd.write(&wal_hdr, 0)?;
            if self.sync_header {
                crate::os::os_sync(&mut *self.wal_fd, SyncFlags((sync_flags >> 2) & 0x03))?;
            }
        }
        if self.sz_page != sz_page {
            return Err(ErrorCode::CORRUPT);
        }

        let mut sync_point = 0i64;
        let mut offset = frame_offset(i_frame + 1, sz_page);
        let sz_frame = i64::from(sz_page) + WAL_FRAME_HDRSIZE as i64;
        let mut last: Option<PageId> = None;
        for (k, &p) in list.iter().enumerate() {
            let has_next = k + 1 < list.len();
            let pgno = cache.page(p).pgno();
            if i_first != 0 && (has_next || !is_commit) {
                // A page written earlier in this transaction (and not yet
                // seen by readers) is overwritten in place.
                let i_write = self.find_frame(db, pgno).unwrap_or(0);
                if i_write >= i_first {
                    let off = frame_offset(i_write, sz_page) + WAL_FRAME_HDRSIZE as i64;
                    if self.i_re_cksum == 0 || i_write < self.i_re_cksum {
                        self.i_re_cksum = i_write;
                    }
                    self.wal_fd
                        .write(&cache.page(p).data[..sz_page as usize], off)?;
                    let f = cache.page(p).flags() & !pg::WAL_APPEND;
                    cache.set_flags(p, f);
                    continue;
                }
            }
            i_frame += 1;
            let n_db = if is_commit && !has_next {
                n_truncate
            } else {
                0
            };
            let data = cache.page(p).data.clone();
            self.write_one_frame(sync_point, sync_flags, pgno, &data, n_db, offset)?;
            last = Some(p);
            offset += sz_frame;
            let f = cache.page(p).flags() | pg::WAL_APPEND;
            cache.set_flags(p, f);
        }

        if is_commit && self.i_re_cksum != 0 {
            self.rewrite_checksums(i_frame)?;
        }

        let mut n_extra = 0u32;
        if is_commit && sync_flags & 0x03 != 0 {
            let mut do_sync = true;
            if self.pad_to_sector_boundary {
                let sector = i64::from(crate::pager::sector_size_of(&mut *self.wal_fd));
                sync_point = ((offset + sector - 1) / sector) * sector;
                do_sync = sync_point == offset;
                let lp = last.expect("a commit writes at least one frame");
                let lpgno = cache.page(lp).pgno();
                let data = cache.page(lp).data.clone();
                while offset < sync_point {
                    self.write_one_frame(sync_point, sync_flags, lpgno, &data, n_truncate, offset)?;
                    offset += sz_frame;
                    n_extra += 1;
                }
            }
            if do_sync {
                crate::os::os_sync(&mut *self.wal_fd, SyncFlags(sync_flags & 0x03))?;
            }
        }

        if is_commit && self.truncate_on_commit && self.mx_wal_size >= 0 {
            let mut sz = self.mx_wal_size;
            let end = frame_offset(i_frame + n_extra + 1, sz_page);
            if end > self.mx_wal_size {
                sz = end;
            }
            self.limit_size(sz);
            self.truncate_on_commit = false;
        }

        let mut i_frame = self.hdr.mx_frame;
        let mut rc = Ok(());
        for &p in list {
            if rc.is_err() {
                break;
            }
            if cache.page(p).flags() & pg::WAL_APPEND == 0 {
                continue;
            }
            i_frame += 1;
            rc = self.index_append(db, i_frame, cache.page(p).pgno());
        }
        while rc.is_ok() && n_extra > 0 {
            i_frame += 1;
            n_extra -= 1;
            let lp = last.expect("set");
            rc = self.index_append(db, i_frame, cache.page(lp).pgno());
        }
        if rc.is_ok() {
            self.hdr.sz_page = ((sz_page & 0xff00) | (sz_page >> 16)) as u16;
            self.hdr.mx_frame = i_frame;
            if is_commit {
                self.hdr.i_change = self.hdr.i_change.wrapping_add(1);
                self.hdr.n_page = n_truncate;
                self.index_write_hdr(db);
                self.i_callback = i_frame;
            }
        }
        rc
    }

    // -----------------------------------------------------------------
    // Checkpoints
    // -----------------------------------------------------------------

    /// `walPagesize`
    fn pagesize(&self) -> u32 {
        u32::from(self.hdr.sz_page & 0xfe00) + (u32::from(self.hdr.sz_page & 0x0001) << 16)
    }

    /// `walIteratorInit` + iteration: `(page number, frame)` pairs for
    /// the newest frame of each page in frames `n_backfill+1..=mxFrame`,
    /// in page order.
    fn checkpoint_pages(
        &mut self,
        db: &mut dyn VfsFile,
        n_backfill: u32,
    ) -> Result<Vec<(u32, u32)>> {
        let i_last = self.hdr.mx_frame;
        let i_first_page = frame_page(n_backfill + 1);
        let i_last_page = frame_page(i_last);
        let i_zero = if i_first_page != 0 {
            HASHTABLE_NPAGE_ONE + (i_first_page as u32 - 1) * HASHTABLE_NPAGE
        } else {
            0
        };
        let use_pagemap = u64::from(i_last - i_zero) * 2 > u64::from(self.hdr.n_page) * 4;
        if use_pagemap {
            // eAlg==2: a direct map from page number to frame.
            let n_pagemap = self.hdr.n_page;
            let mut map = vec![0u32; n_pagemap as usize + 1];
            for i in i_first_page..=i_last_page {
                let loc = self.hash_get(db, i)?;
                let n_entry = if i == i_last_page {
                    i_last - loc.i_zero
                } else {
                    loc.n_pgno()
                };
                for j in 0..n_entry {
                    let pgno = loc.pgno(j);
                    if pgno <= n_pagemap {
                        map[pgno as usize] = loc.i_zero + j + 1;
                    }
                }
            }
            return Ok(map
                .iter()
                .enumerate()
                .skip(1)
                .filter(|(_, &f)| f != 0)
                .map(|(p, &f)| (p as u32, f))
                .collect());
        }
        // eAlg==1: per wal-index page, entries sorted by page number with
        // the newest frame for duplicates; then a merge across pages in
        // which later pages win ties.
        struct Segment {
            entries: Vec<(u32, u32)>,
            next: usize,
        }
        let mut segs: Vec<Segment> = Vec::new();
        for i in i_first_page..=i_last_page {
            let loc = self.hash_get(db, i)?;
            let n_entry = if i == i_last_page {
                i_last - loc.i_zero
            } else {
                loc.n_pgno()
            };
            let mut v: Vec<(u32, u32)> = (0..n_entry)
                .map(|j| (loc.pgno(j), loc.i_zero + 1 + j))
                .collect();
            v.sort_by_key(|&(p, f)| (p, f));
            let mut d: Vec<(u32, u32)> = Vec::with_capacity(v.len());
            for e in v {
                match d.last_mut() {
                    Some(l) if l.0 == e.0 => *l = e,
                    _ => d.push(e),
                }
            }
            segs.push(Segment {
                entries: d,
                next: 0,
            });
        }
        // walIteratorNext
        let mut out = Vec::new();
        let mut i_prior: u32 = 0;
        loop {
            let mut i_ret = u32::MAX;
            let mut i_frame = 0;
            for s in segs.iter_mut().rev() {
                while s.next < s.entries.len() {
                    let (pg_no, fr) = s.entries[s.next];
                    if pg_no > i_prior {
                        if pg_no < i_ret {
                            i_ret = pg_no;
                            i_frame = fr;
                        }
                        break;
                    }
                    s.next += 1;
                }
            }
            if i_ret == u32::MAX {
                break;
            }
            i_prior = i_ret;
            out.push((i_ret, i_frame));
        }
        Ok(out)
    }

    /// `walCheckpoint`
    #[allow(clippy::too_many_arguments)]
    fn checkpoint_inner(
        &mut self,
        db: &mut dyn VfsFile,
        mode: i32,
        mut busy: Option<&mut Box<dyn FnMut() -> bool + Send>>,
        sync_flags: u32,
        buf: &mut [u8],
    ) -> Result<()> {
        let sz_page = self.pagesize();
        let ckpt_sync = SyncFlags((sync_flags >> 2) & 0x03);
        let mut rc: Result<()> = Ok(());
        if self.ckpt_load(CKPT_NBACKFILL) < self.hdr.mx_frame {
            let mut mx_safe_frame = self.hdr.mx_frame;
            let mx_page = self.hdr.n_page;
            for i in 1..WAL_NREADER {
                let y = self.ckpt_load(ckpt_read_mark(i));
                if mx_safe_frame > y {
                    match self.busy_lock(db, &mut busy, wal_read_lock(i), 1) {
                        Ok(()) => {
                            let mark = if i == 1 {
                                mx_safe_frame
                            } else {
                                READMARK_NOT_USED
                            };
                            self.ckpt_store(ckpt_read_mark(i), mark);
                            self.unlock_exclusive(db, wal_read_lock(i), 1);
                        }
                        Err(ErrorCode::BUSY) => {
                            mx_safe_frame = y;
                            busy = None;
                        }
                        Err(e) => return Err(e),
                    }
                }
            }
            let mut pages = None;
            if self.ckpt_load(CKPT_NBACKFILL) < mx_safe_frame {
                let nb = self.ckpt_load(CKPT_NBACKFILL);
                pages = Some(self.checkpoint_pages(db, nb)?);
            }
            if let Some(pages) = pages {
                rc = self.busy_lock(db, &mut busy, wal_read_lock(0), 1);
                if rc.is_ok() {
                    let n_backfill = self.ckpt_load(CKPT_NBACKFILL);
                    let live = self.live_hdr();
                    if live.a_salt == self.hdr.a_salt {
                        self.ckpt_store(CKPT_NBACKFILL_ATTEMPTED, mx_safe_frame);
                        rc = crate::os::os_sync(&mut *self.wal_fd, ckpt_sync);
                        if rc.is_ok() {
                            let n_req = i64::from(mx_page) * i64::from(sz_page);
                            let _ = db.file_control(&mut FileControl::Other {
                                op: FCNTL_CKPT_START,
                                arg: 0,
                            });
                            match db.file_size() {
                                Ok(n_size) if n_size < n_req => {
                                    if n_size
                                        + 65536
                                        + i64::from(self.hdr.mx_frame) * i64::from(sz_page)
                                        < n_req
                                    {
                                        rc = Err(ErrorCode::CORRUPT);
                                    } else {
                                        crate::os::os_file_control_hint(
                                            db,
                                            &mut FileControl::SizeHint(n_req),
                                        );
                                    }
                                }
                                Ok(_) => {}
                                Err(e) => rc = Err(e),
                            }
                        }
                        for &(i_dbpage, i_frame) in &pages {
                            if rc.is_err() {
                                break;
                            }
                            if self.interrupt.as_ref().is_some_and(|i| i.is_interrupted()) {
                                rc = Err(ErrorCode::INTERRUPT);
                                break;
                            }
                            if i_frame <= n_backfill
                                || i_frame > mx_safe_frame
                                || i_dbpage > mx_page
                            {
                                continue;
                            }
                            let off = frame_offset(i_frame, sz_page) + WAL_FRAME_HDRSIZE as i64;
                            rc = self.wal_fd.read(&mut buf[..sz_page as usize], off);
                            if rc.is_err() {
                                break;
                            }
                            let off = i64::from(i_dbpage - 1) * i64::from(sz_page);
                            rc = db.write(&buf[..sz_page as usize], off);
                        }
                        let _ = db.file_control(&mut FileControl::Other {
                            op: FCNTL_CKPT_DONE,
                            arg: 0,
                        });
                        if rc.is_ok() {
                            if mx_safe_frame == self.live_hdr().mx_frame {
                                let sz_db = i64::from(self.hdr.n_page) * i64::from(sz_page);
                                rc = db.truncate(sz_db);
                                if rc.is_ok() {
                                    rc = crate::os::os_sync(&mut *db, ckpt_sync);
                                }
                            }
                            if rc.is_ok() {
                                self.ckpt_store(CKPT_NBACKFILL, mx_safe_frame);
                            }
                        }
                    }
                    self.unlock_exclusive(db, wal_read_lock(0), 1);
                }
            }
            if rc == Err(ErrorCode::BUSY) {
                rc = Ok(());
            }
        }
        if rc.is_ok() && mode != CHECKPOINT_PASSIVE {
            if self.ckpt_load(CKPT_NBACKFILL) < self.hdr.mx_frame {
                rc = Err(ErrorCode::BUSY);
            } else if mode >= CHECKPOINT_RESTART {
                let mut salt1 = [0u8; 4];
                crate::random::randomness(&mut salt1);
                rc = self.busy_lock(db, &mut busy, wal_read_lock(1), WAL_NREADER - 1);
                if rc.is_ok() {
                    if mode == CHECKPOINT_TRUNCATE {
                        self.restart_hdr(db, salt1);
                        rc = self.wal_fd.truncate(0);
                    }
                    self.unlock_exclusive(db, wal_read_lock(1), WAL_NREADER - 1);
                }
            }
        }
        rc
    }

    /// `sqlite3WalCheckpoint`: the result and `(frames in the WAL, frames
    /// checkpointed)` (`-1` where C leaves them unset).  The counts are
    /// filled in for `BUSY` too.  A FULL/RESTART/TRUNCATE checkpoint that
    /// could not get the writer lock is done as PASSIVE and reported as
    /// `BUSY`.
    pub fn checkpoint(
        &mut self,
        db: &mut dyn VfsFile,
        mode: i32,
        busy: Option<&mut Box<dyn FnMut() -> bool + Send>>,
        sync_flags: u32,
        n_buf: usize,
        buf: &mut [u8],
    ) -> (Result<()>, i32, i32) {
        if self.read_only != 0 {
            return (Err(ErrorCode::READONLY), -1, -1);
        }
        let mut mode2 = mode;
        let mut busy2 = busy;
        let mut rc = Ok(());
        if mode != CHECKPOINT_NOOP {
            rc = self.lock_exclusive(db, WAL_CKPT_LOCK, 1);
            if rc.is_ok() {
                self.ckpt_lock = true;
                if mode != CHECKPOINT_PASSIVE {
                    match self.busy_lock(db, &mut busy2, WAL_WRITE_LOCK, 1) {
                        Ok(()) => self.write_lock = 1,
                        Err(ErrorCode::BUSY) => {
                            mode2 = CHECKPOINT_PASSIVE;
                            busy2 = None;
                        }
                        Err(e) => rc = Err(e),
                    }
                }
            }
        }
        let mut changed = false;
        let mut counts = (-1, -1);
        if rc.is_ok() {
            match self.index_read_hdr(db) {
                Ok(c) => changed = c,
                Err(e) => rc = Err(e),
            }
        }
        if rc.is_ok() {
            crate::malloc::fault_sim(660);
            if self.hdr.mx_frame != 0 && self.pagesize() as usize != n_buf {
                rc = Err(ErrorCode::CORRUPT);
            } else if mode2 != CHECKPOINT_NOOP {
                rc = self.checkpoint_inner(db, mode2, busy2, sync_flags, buf);
            }
            if rc.is_ok() || rc == Err(ErrorCode::BUSY) {
                counts = (
                    self.hdr.mx_frame as i32,
                    self.ckpt_load(CKPT_NBACKFILL) as i32,
                );
            }
        }
        if changed {
            // The header was read outside a read transaction; forget it
            // so that the next read transaction rereads it.
            self.hdr = WalIndexHdr::default();
        }
        let _ = self.end_write(db);
        if self.ckpt_lock {
            self.unlock_exclusive(db, WAL_CKPT_LOCK, 1);
            self.ckpt_lock = false;
        }
        let rc = match rc {
            Ok(()) if mode != mode2 => Err(ErrorCode::BUSY),
            r => r,
        };
        (rc, counts.0, counts.1)
    }

    /// The counts of the last checkpoint even when it reports `BUSY`.
    /// (`sqlite3_wal_checkpoint_v2` fills them in that case too; the
    /// caller can read them here.)
    pub fn frame_counts(&self) -> (u32, u32) {
        let nb = self
            .wi_data
            .first()
            .and_then(Option::as_ref)
            .map_or(0, |p| p.load_u32(CKPT_NBACKFILL, Ordering::Acquire));
        (self.hdr.mx_frame, nb)
    }

    /// `sqlite3WalCallback`: frames in the WAL after the last commit
    /// (once).
    pub fn callback(&mut self) -> i32 {
        let r = self.i_callback;
        self.i_callback = 0;
        r as i32
    }

    /// `sqlite3WalExclusiveMode`
    pub fn exclusive_mode(&mut self, db: &mut dyn VfsFile, op: i32) -> i32 {
        if op == 0 {
            if self.exclusive_mode != WAL_NORMAL_MODE {
                self.exclusive_mode = WAL_NORMAL_MODE;
                if self
                    .lock_shared(db, wal_read_lock(self.read_lock.max(0) as usize))
                    .is_err()
                {
                    self.exclusive_mode = WAL_EXCLUSIVE_MODE;
                }
                i32::from(self.exclusive_mode == WAL_NORMAL_MODE)
            } else {
                0
            }
        } else if op > 0 {
            self.unlock_shared(db, wal_read_lock(self.read_lock.max(0) as usize));
            self.exclusive_mode = WAL_EXCLUSIVE_MODE;
            1
        } else {
            i32::from(self.exclusive_mode == WAL_NORMAL_MODE)
        }
    }

    /// `sqlite3WalHeapMemory`
    pub fn heap_memory(&self) -> bool {
        self.exclusive_mode == WAL_HEAPMEMORY_MODE
    }

    /// `sqlite3WalFile`
    pub fn file(&mut self) -> &mut dyn VfsFile {
        &mut *self.wal_fd
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_constants_match_c() {
        assert_eq!(WALINDEX_HDR_SIZE, 136);
        assert_eq!(HASHTABLE_NPAGE_ONE, 4062);
        assert_eq!(WALINDEX_PGSZ, 32768);
        assert_eq!(CKPT_NBACKFILL_ATTEMPTED, 128);
        assert_eq!(ckpt_read_mark(4), 116);
        assert_eq!(frame_page(1), 0);
        assert_eq!(frame_page(4062), 0);
        assert_eq!(frame_page(4063), 1);
        assert_eq!(frame_page(4062 + 4096), 1);
        assert_eq!(frame_page(4062 + 4097), 2);
    }

    #[test]
    fn header_round_trip() {
        let h = WalIndexHdr {
            i_version: 3_007_000,
            unused: 7,
            i_change: 9,
            is_init: 1,
            big_end_cksum: 0,
            sz_page: 4096,
            mx_frame: 12,
            n_page: 3,
            a_frame_cksum: [1, 2],
            a_salt: [1, 2, 3, 4, 5, 6, 7, 8],
            a_cksum: [10, 11],
        };
        assert_eq!(WalIndexHdr::from_bytes(&h.to_bytes()), h);
    }

    #[test]
    fn checksum_native_and_swapped() {
        let a: Vec<u8> = (0u8..64).collect();
        let n = checksum_bytes(true, &a, None);
        let s = checksum_bytes(false, &a, None);
        assert_ne!(n, s);
        // Continuing from a prior value equals one pass over the whole.
        let first = checksum_bytes(true, &a[..32], None);
        assert_eq!(checksum_bytes(true, &a[32..], Some(first)), n);
    }
}
