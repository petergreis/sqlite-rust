//! The page cache: port of `pcache.c` (the cache interface the pager uses)
//! together with `pcache1.c` (SQLite's default cache implementation).
//!
//! In C these are two layers joined by the pluggable `sqlite3_pcache_methods2`
//! interface.  The port merges them into one [`PageCache`], keeping the
//! behaviour of the default configuration exactly: the same LRU
//! replacement, the same limits (`n90pct`, `mxPinned`, the spill size), the
//! same dirty-list order and the same choice of page to spill.  A
//! replacement cache supplied with `SQLITE_CONFIG_PCACHE2` is not
//! supported (see PORTING.md).
//!
//! # Pages and handles
//!
//! C hands out raw `PgHdr*` pointers that the pager and b-tree share.  Here
//! the cache owns every page in an arena and hands out [`PageId`] handles;
//! page contents are reached through [`PageCache::page`] and
//! [`PageCache::page_mut`].  A handle is valid while the page is
//! referenced (`nRef > 0`); after the last [`PageCache::release`] the slot
//! may be recycled for another page, exactly when C would reuse the memory.
//!
//! Each page carries `E`, the "extra" space (`pExtra` in C; the b-tree
//! keeps its `MemPage` there).  It is reset to `E::default()` whenever the
//! slot gets a new page number, as C zeroes the first 8 bytes of `pExtra`.
//!
//! # Spilling
//!
//! When the cache is full, C's `sqlite3PcacheFetchStress` calls back into
//! the pager (`xStress`) to write a dirty page out.  A callback into the
//! object that owns the cache does not fit Rust's borrowing rules, so the
//! function is split: [`PageCache::stress_candidate`] picks the page (with
//! C's rules) and [`PageCache::fetch_after_stress`] finishes; the pager
//! spills the page in between.

use std::collections::BTreeMap;

use crate::malloc::{self, Charge, NoMem};

/// A page number (`Pgno`).  Page 1 is the first page.
pub type Pgno = u32;

/// A handle on a page in a [`PageCache`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PageId(u32);

impl PageId {
    /// The arena slot, for diagnostics.
    pub fn slot(self) -> u32 {
        self.0
    }
}

/// `PGHDR_*` page flags.
pub mod flags {
    /// Not on the dirty list.
    pub const CLEAN: u16 = 0x001;
    /// On the dirty list.
    pub const DIRTY: u16 = 0x002;
    /// Journaled and ready to modify.
    pub const WRITEABLE: u16 = 0x004;
    /// The journal must be synced before this page is written.
    pub const NEED_SYNC: u16 = 0x008;
    /// Do not write the content to disk.
    pub const DONT_WRITE: u16 = 0x010;
    /// A memory-mapped page (not in the cache: see
    /// [`PageCache::mmap_acquire`](super::PageCache::mmap_acquire)).
    pub const MMAP: u16 = 0x020;
    /// Appended to the WAL file.
    pub const WAL_APPEND: u16 = 0x040;
}

/// `SQLITE_DEFAULT_PCACHE_INITSZ`: pages allocated in one block when a
/// cache gets its first page.
pub const DEFAULT_PCACHE_INITSZ: i64 = 20;

/// `ROUND8(sizeof(PgHdr))` on a 64-bit build: header bytes per page in
/// `pcache.c`, used for memory accounting.
pub const PGHDR_SIZE: usize = 80;
/// `ROUND8(sizeof(PgHdr1))` on a 64-bit build.
pub const PGHDR1_SIZE: usize = 56;
/// `sizeof(void*)`: bytes per hash-table slot.
const HASH_SLOT_SIZE: u64 = 8;

/// One page: its content, the caller's extra data, and the header fields
/// the pager may use directly.
#[derive(Debug)]
pub struct Page<E> {
    /// The page content (`pData`), `page_size` bytes.
    pub data: Vec<u8>,
    /// The extra data (`pExtra`).
    pub extra: E,
    /// Set by the pager when it has initialised the page (`pPager!=0`).
    /// Cleared whenever the slot is given a new page.
    pub pager_init: bool,
    pgno: Pgno,
    flags: u16,
    n_ref: i64,
}

impl<E> Page<E> {
    /// The page number.
    pub fn pgno(&self) -> Pgno {
        self.pgno
    }
    /// The `PGHDR_*` flags.
    pub fn flags(&self) -> u16 {
        self.flags
    }
    /// The page's reference count (`sqlite3PcachePageRefcount`).
    pub fn ref_count(&self) -> i64 {
        self.n_ref
    }
}

/// An arena slot (`PgHdr` + `PgHdr1`).
#[derive(Debug)]
struct Slot<E> {
    page: Page<E>,
    /// `PgHdr.pPage!=0`: the pcache.c header has been initialised.
    hdr_init: bool,
    /// In the hash table (`pcache1`'s view: the page exists).
    live: bool,
    /// Taken from the bulk block (`isBulkLocal`).
    bulk: bool,
    /// Accounting for a page that is not bulk-local.
    charge: Option<Charge>,
    dirty_next: Option<u32>,
    dirty_prev: Option<u32>,
    /// On the LRU list (unpinned).  `pLruNext!=0` in C.
    unpinned: bool,
    lru_next: Option<u32>,
    lru_prev: Option<u32>,
}

/// The page cache (`PCache` with its `PCache1` and `PGroup`).
#[derive(Debug)]
pub struct PageCache<E> {
    // ---- pcache.c (PCache)
    dirty: Option<u32>,
    dirty_tail: Option<u32>,
    synced: Option<u32>,
    n_ref_sum: i64,
    sz_cache: i32,
    sz_spill: i32,
    sz_page: usize,
    sz_extra: usize,
    purgeable: bool,
    e_create: u8,

    // ---- pcache1.c (PCache1, PGroup; one group per cache as in the
    // default `separateCache` mode)
    slots: Vec<Slot<E>>,
    /// Arena slots holding no page and not on the bulk free list.
    vacant: Vec<u32>,
    /// `pFree`: bulk-local slots ready for reuse (LIFO, as C).
    bulk_free: Vec<u32>,
    /// `pBulk`
    bulk_charge: Option<Charge>,
    /// `apHash`, as a map from page number to slot.
    hash: BTreeMap<Pgno, u32>,
    n_hash: u32,
    hash_charge: Option<Charge>,
    n_min: u32,
    n_max: u32,
    n90pct: u32,
    i_max_key: u32,
    n_recyclable: u32,
    /// `nPage`
    n_page: u32,
    /// The LRU list: head is most recently unpinned.
    lru_head: Option<u32>,
    lru_tail: Option<u32>,
    /// `pMmapFreelist` (kept by the pager in C): slots of memory-mapped
    /// pages given back, for reuse (LIFO).
    mmap_free: Vec<u32>,
    // PGroup
    g_max_page: u32,
    g_min_page: u32,
    g_mx_pinned: u32,
    /// `nPurgeable` (or `nPurgeableDummy`)
    n_purgeable: u32,
}

impl<E: Default> PageCache<E> {
    /// `sqlite3PcacheOpen`: a cache for pages of `sz_page` bytes.
    /// `sz_extra` is the size the extra data has in C (`sizeof(MemPage)`
    /// for the b-tree), used for memory accounting and for `cache_size`
    /// given in KiB.  Starts with `cache_size` 100 and spill size 1.
    pub fn open(sz_page: usize, sz_extra: usize, purgeable: bool) -> Result<Self, NoMem> {
        let mut c = PageCache {
            dirty: None,
            dirty_tail: None,
            synced: None,
            n_ref_sum: 0,
            sz_cache: 100,
            sz_spill: 1,
            sz_page: 1,
            sz_extra,
            purgeable,
            e_create: 2,
            slots: Vec::new(),
            vacant: Vec::new(),
            bulk_free: Vec::new(),
            bulk_charge: None,
            hash: BTreeMap::new(),
            n_hash: 0,
            hash_charge: None,
            n_min: 0,
            n_max: 0,
            n90pct: 0,
            i_max_key: 0,
            n_recyclable: 0,
            n_page: 0,
            lru_head: None,
            lru_tail: None,
            mmap_free: Vec::new(),
            g_max_page: 0,
            g_min_page: 0,
            g_mx_pinned: 10,
            n_purgeable: 0,
        };
        c.set_page_size(sz_page)?;
        Ok(c)
    }

    /// `sqlite3PcacheSetPageSize`: discard everything and use a new page
    /// size.  No page may be referenced or dirty.
    pub fn set_page_size(&mut self, sz_page: usize) -> Result<(), NoMem> {
        debug_assert!(self.n_ref_sum == 0 && self.dirty.is_none());
        debug_assert!(sz_page.is_power_of_two() && (512..=65536).contains(&sz_page));
        // pcache1Create allocates the new cache (with its hash table)
        // before pcache1Destroy frees the old one, and the cache size is
        // computed with the old page size.
        let new_hash = Charge::new(256 * HASH_SLOT_SIZE)?;
        let n = self.number_of_cache_pages();
        self.destroy_pcache1();
        self.sz_page = sz_page;
        self.hash_charge = Some(new_hash);
        self.n_hash = 256;
        self.g_mx_pinned = 10;
        if self.purgeable {
            self.n_min = 10;
            self.g_min_page += self.n_min;
            self.g_mx_pinned = self.g_max_page + 10 - self.g_min_page;
        }
        self.pcache1_cachesize(n);
        Ok(())
    }

    /// `pcache1Destroy`: drop every page and the configuration.
    fn destroy_pcache1(&mut self) {
        if self.n_page > 0 {
            self.truncate_unsafe(0);
        }
        self.g_max_page -= self.n_max;
        self.g_min_page -= self.n_min;
        self.g_mx_pinned = self.g_max_page + 10 - self.g_min_page;
        self.enforce_max_page();
        self.slots.clear();
        self.vacant.clear();
        self.mmap_free.clear();
        self.bulk_free.clear();
        self.bulk_charge = None;
        self.hash.clear();
        self.hash_charge = None;
        self.n_hash = 0;
        self.n_min = 0;
        self.n_max = 0;
        self.n90pct = 0;
        self.i_max_key = 0;
        self.n_recyclable = 0;
        self.lru_head = None;
        self.lru_tail = None;
        self.n_purgeable = 0;
    }

    // -----------------------------------------------------------------
    // Accessors
    // -----------------------------------------------------------------

    /// The page behind a handle.
    pub fn page(&self, id: PageId) -> &Page<E> {
        &self.slots[id.0 as usize].page
    }

    /// The page behind a handle, for changing.
    pub fn page_mut(&mut self, id: PageId) -> &mut Page<E> {
        &mut self.slots[id.0 as usize].page
    }

    /// Mutable access to several distinct pages at once.
    ///
    /// # Panics
    /// If two handles are equal.
    pub fn pages_mut<const N: usize>(&mut self, ids: [PageId; N]) -> [&mut Page<E>; N] {
        for i in 0..N {
            for j in i + 1..N {
                assert_ne!(ids[i], ids[j], "pages_mut: the same page twice");
            }
        }
        let mut out: [Option<&mut Page<E>>; N] = std::array::from_fn(|_| None);
        for (k, slot) in self.slots.iter_mut().enumerate() {
            if let Some(i) = ids.iter().position(|id| id.0 as usize == k) {
                out[i] = Some(&mut slot.page);
            }
        }
        out.map(|p| p.expect("valid page handle"))
    }

    /// Set the `PGHDR_*` flags of a page directly, as the pager does with
    /// `NEED_SYNC`, `WRITEABLE`, `DONT_WRITE` and `WAL_APPEND`.  The
    /// `CLEAN`/`DIRTY` bits must only change through
    /// [`make_dirty`](Self::make_dirty) and [`make_clean`](Self::make_clean).
    pub fn set_flags(&mut self, id: PageId, f: u16) {
        let p = &mut self.slots[id.0 as usize].page;
        debug_assert_eq!(
            p.flags & (flags::CLEAN | flags::DIRTY),
            f & (flags::CLEAN | flags::DIRTY)
        );
        p.flags = f;
    }

    /// The page size.
    pub fn page_size(&self) -> usize {
        self.sz_page
    }

    // -----------------------------------------------------------------
    // pcache.c
    // -----------------------------------------------------------------

    /// `numberOfCachePages`
    fn number_of_cache_pages(&self) -> u32 {
        if self.sz_cache >= 0 {
            self.sz_cache as u32
        } else {
            let n = (-1024 * i64::from(self.sz_cache)) / (self.sz_page + self.sz_extra) as i64;
            n.min(1_000_000_000) as u32
        }
    }

    /// `sqlite3PcacheFetch`: the page, if it is in the cache; with
    /// `create`, a new slot for it if the cache has room.  Finish with
    /// [`fetch_finish`](Self::fetch_finish).
    pub fn fetch(&mut self, pgno: Pgno, create: bool) -> Option<PageId> {
        debug_assert_eq!(
            self.e_create,
            if self.purgeable && self.dirty.is_some() {
                1
            } else {
                2
            }
        );
        let e_create = if create { 3 & self.e_create } else { 0 };
        self.pcache1_fetch(pgno, e_create).map(PageId)
    }

    /// The first half of `sqlite3PcacheFetchStress`: the dirty page the
    /// pager should write out to make room, if any.  The pager calls its
    /// stress routine on it (which normally makes it clean), then
    /// [`fetch_after_stress`](Self::fetch_after_stress).
    pub fn stress_candidate(&mut self) -> Option<PageId> {
        if self.e_create == 2 {
            return None;
        }
        if self.page_count() as i64 <= i64::from(self.sz_spill) {
            return None;
        }
        // First choice: an unreferenced page that needs no journal sync,
        // searching back from the last synced page.
        let mut p = self.synced;
        while let Some(i) = p {
            let pg = &self.slots[i as usize].page;
            if pg.n_ref == 0 && pg.flags & flags::NEED_SYNC == 0 {
                break;
            }
            p = self.slots[i as usize].dirty_prev;
        }
        self.synced = p;
        if p.is_none() {
            // Otherwise any unreferenced dirty page, oldest first.
            p = self.dirty_tail;
            while let Some(i) = p {
                if self.slots[i as usize].page.n_ref == 0 {
                    break;
                }
                p = self.slots[i as usize].dirty_prev;
            }
        }
        p.map(PageId)
    }

    /// Whether [`fetch_after_stress`](Self::fetch_after_stress) is
    /// reachable: C's `sqlite3PcacheFetchStress` returns at once (with no
    /// page and no error) when `eCreate==2`.
    pub fn stress_allowed(&self) -> bool {
        self.e_create != 2
    }

    /// The second half of `sqlite3PcacheFetchStress`: fetch with
    /// `createFlag` 2 (allocate even if the cache is over its limit).
    pub fn fetch_after_stress(&mut self, pgno: Pgno) -> Result<PageId, NoMem> {
        self.pcache1_fetch(pgno, 2).map(PageId).ok_or(NoMem)
    }

    /// `sqlite3PcacheFetchFinish`: take a reference on a fetched page,
    /// initialising its header if it is new.
    pub fn fetch_finish(&mut self, id: PageId) -> PageId {
        let s = &mut self.slots[id.0 as usize];
        if !s.hdr_init {
            // pcacheFetchFinishWithInit
            s.hdr_init = true;
            s.page.pager_init = false;
            s.page.n_ref = 0;
            s.page.flags = flags::CLEAN;
            s.dirty_next = None;
            s.dirty_prev = None;
            s.page.extra = E::default();
        }
        self.n_ref_sum += 1;
        s.page.n_ref += 1;
        id
    }

    /// `sqlite3PcacheRelease`: drop a reference.
    pub fn release(&mut self, id: PageId) {
        let i = id.0;
        let p = &mut self.slots[i as usize].page;
        debug_assert!(p.n_ref > 0);
        self.n_ref_sum -= 1;
        p.n_ref -= 1;
        if p.n_ref == 0 {
            if p.flags & flags::CLEAN != 0 {
                self.pcache_unpin(i);
            } else {
                self.manage_dirty_list(i, DIRTYLIST_FRONT);
            }
        }
    }

    /// `pagerAcquireMapPage`: a page object for page `pgno` of a memory
    /// mapping, outside the cache (not in its hash table, LRU or dirty
    /// list, nor in its reference count), with one reference and the
    /// content `data`.  Its extra data starts as new (C zeroes its first 8
    /// bytes, which the b-tree reads first).
    pub fn mmap_acquire(&mut self, pgno: Pgno, data: &[u8]) -> PageId {
        let i = match self.mmap_free.pop() {
            Some(i) => i,
            None => self.new_slot(false, None),
        };
        let p = &mut self.slots[i as usize].page;
        p.data.clear();
        p.data.extend_from_slice(data);
        p.data.resize(self.sz_page.max(data.len()), 0);
        p.extra = E::default();
        p.pager_init = true;
        p.pgno = pgno;
        p.flags = flags::MMAP;
        p.n_ref = 1;
        PageId(i)
    }

    /// `pagerReleaseMapPage`: give back a page of
    /// [`mmap_acquire`](Self::mmap_acquire).
    pub fn mmap_release(&mut self, id: PageId) {
        let p = &mut self.slots[id.0 as usize].page;
        debug_assert!(p.flags == flags::MMAP && p.n_ref == 1);
        p.n_ref = 0;
        self.mmap_free.push(id.0);
    }

    /// `sqlite3PcacheRef`: add a reference to a referenced page.
    pub fn add_ref(&mut self, id: PageId) {
        let p = &mut self.slots[id.0 as usize].page;
        debug_assert!(p.n_ref > 0);
        p.n_ref += 1;
        self.n_ref_sum += 1;
    }

    /// `sqlite3PcacheDrop`: remove a page that has exactly one reference
    /// from the cache.
    pub fn drop_page(&mut self, id: PageId) {
        let i = id.0;
        debug_assert_eq!(self.slots[i as usize].page.n_ref, 1);
        if self.slots[i as usize].page.flags & flags::DIRTY != 0 {
            self.manage_dirty_list(i, DIRTYLIST_REMOVE);
        }
        self.n_ref_sum -= 1;
        self.pcache1_unpin(i, true);
    }

    /// `sqlite3PcacheMakeDirty`
    pub fn make_dirty(&mut self, id: PageId) {
        let i = id.0;
        let p = &mut self.slots[i as usize].page;
        debug_assert!(p.n_ref > 0);
        if p.flags & (flags::CLEAN | flags::DONT_WRITE) != 0 {
            p.flags &= !flags::DONT_WRITE;
            if p.flags & flags::CLEAN != 0 {
                p.flags ^= flags::DIRTY | flags::CLEAN;
                self.manage_dirty_list(i, DIRTYLIST_ADD);
            }
        }
    }

    /// `sqlite3PcacheMakeClean`
    pub fn make_clean(&mut self, id: PageId) {
        let i = id.0;
        debug_assert!(self.slots[i as usize].page.flags & flags::DIRTY != 0);
        self.manage_dirty_list(i, DIRTYLIST_REMOVE);
        let p = &mut self.slots[i as usize].page;
        p.flags &= !(flags::DIRTY | flags::NEED_SYNC | flags::WRITEABLE);
        p.flags |= flags::CLEAN;
        if p.n_ref == 0 {
            self.pcache_unpin(i);
        }
    }

    /// `sqlite3PcacheCleanAll`
    pub fn clean_all(&mut self) {
        while let Some(i) = self.dirty {
            self.make_clean(PageId(i));
        }
    }

    /// `sqlite3PcacheClearWritable`
    pub fn clear_writable(&mut self) {
        let mut p = self.dirty;
        while let Some(i) = p {
            let s = &mut self.slots[i as usize];
            s.page.flags &= !(flags::NEED_SYNC | flags::WRITEABLE);
            p = s.dirty_next;
        }
        self.synced = self.dirty_tail;
    }

    /// `sqlite3PcacheClearSyncFlags`
    pub fn clear_sync_flags(&mut self) {
        let mut p = self.dirty;
        while let Some(i) = p {
            let s = &mut self.slots[i as usize];
            s.page.flags &= !flags::NEED_SYNC;
            p = s.dirty_next;
        }
        self.synced = self.dirty_tail;
    }

    /// `sqlite3PcacheMove`: give a referenced page a new number,
    /// discarding any unreferenced page that had it.
    pub fn move_page(&mut self, id: PageId, new_pgno: Pgno) {
        let i = id.0;
        debug_assert!(self.slots[i as usize].page.n_ref > 0 && new_pgno > 0);
        if let Some(other) = self.pcache1_fetch(new_pgno, 0) {
            debug_assert!(self.slots[other as usize].page.n_ref == 0);
            // pcache1Fetch pinned it; pcacheFetchFinish was not called, so
            // C bumps the counts by hand before dropping.
            self.slots[other as usize].page.n_ref += 1;
            self.n_ref_sum += 1;
            self.drop_page(PageId(other));
        }
        let old = self.slots[i as usize].page.pgno;
        self.pcache1_rekey(i, old, new_pgno);
        let p = &mut self.slots[i as usize].page;
        p.pgno = new_pgno;
        if p.flags & flags::DIRTY != 0 && p.flags & flags::NEED_SYNC != 0 {
            self.manage_dirty_list(i, DIRTYLIST_FRONT);
        }
    }

    /// `sqlite3PcacheTruncate`: drop every page with a number above
    /// `pgno`.  With `pgno == 0` and pages still referenced, page 1 is kept
    /// (zeroed).
    pub fn truncate(&mut self, mut pgno: Pgno) {
        let mut p = self.dirty;
        while let Some(i) = p {
            let next = self.slots[i as usize].dirty_next;
            if self.slots[i as usize].page.pgno > pgno {
                self.make_clean(PageId(i));
            }
            p = next;
        }
        if pgno == 0 && self.n_ref_sum != 0 {
            // C looks page 1 up with xFetch, which also pins it.
            if let Some(i) = self.pcache1_fetch(1, 0) {
                self.slots[i as usize].page.data.fill(0);
                pgno = 1;
            }
        }
        self.pcache1_truncate(pgno + 1);
    }

    /// `sqlite3PcacheClear`
    pub fn clear(&mut self) {
        self.truncate(0);
    }

    /// `sqlite3PcacheDirtyList`: all dirty pages, sorted by page number.
    pub fn dirty_list(&self) -> Vec<PageId> {
        let mut v = Vec::new();
        let mut p = self.dirty;
        while let Some(i) = p {
            v.push(PageId(i));
            p = self.slots[i as usize].dirty_next;
        }
        // C's merge sort is stable on the dirty-list order; page numbers
        // are unique, so a plain sort gives the same result.
        v.sort_by_key(|id| self.slots[id.0 as usize].page.pgno);
        v
    }

    /// The dirty pages in dirty-list order (most recently dirtied first).
    pub fn dirty_list_unsorted(&self) -> Vec<PageId> {
        let mut v = Vec::new();
        let mut p = self.dirty;
        while let Some(i) = p {
            v.push(PageId(i));
            p = self.slots[i as usize].dirty_next;
        }
        v
    }

    /// Is any page dirty?
    pub fn has_dirty(&self) -> bool {
        self.dirty.is_some()
    }

    /// `sqlite3PcacheRefCount`: total references over all pages.
    pub fn ref_count(&self) -> i64 {
        self.n_ref_sum
    }

    /// The memory one cached page takes besides its content: its arena
    /// slot (the header fields and the caller's extra data).  C counts
    /// `nExtra + sizeof(PgHdr) + 5*sizeof(void*)` (`sqlite3PagerMemUsed`).
    pub fn bytes_per_page_overhead(&self) -> usize {
        std::mem::size_of::<Slot<E>>()
    }

    /// `sqlite3PcachePagecount`: pages in the cache.
    pub fn page_count(&self) -> u32 {
        self.n_page
    }

    /// `sqlite3PcacheGetCachesize`
    pub fn cache_size(&self) -> u32 {
        self.number_of_cache_pages()
    }

    /// `sqlite3PcacheSetCachesize`: `n` pages, or `-n` KiB.
    pub fn set_cache_size(&mut self, n: i32) {
        self.sz_cache = n;
        let n = self.number_of_cache_pages();
        self.pcache1_cachesize(n);
    }

    /// `sqlite3PcacheSetSpillsize`: set the spill threshold (if `n != 0`;
    /// negative is KiB) and return the effective value.
    pub fn set_spill_size(&mut self, n: i32) -> i32 {
        if n != 0 {
            let n = if n < 0 {
                ((-1024 * i64::from(n)) / (self.sz_page + self.sz_extra) as i64) as i32
            } else {
                n
            };
            self.sz_spill = n;
        }
        (self.number_of_cache_pages() as i32).max(self.sz_spill)
    }

    /// `sqlite3PcacheShrink`: free all unreferenced clean pages.
    pub fn shrink(&mut self) {
        if self.purgeable {
            let saved = self.g_max_page;
            self.g_max_page = 0;
            self.enforce_max_page();
            self.g_max_page = saved;
        }
    }

    /// `sqlite3PCachePercentDirty`
    pub fn percent_dirty(&self) -> i32 {
        let n_dirty = self.dirty_list_unsorted().len() as i64;
        let n_cache = i64::from(self.number_of_cache_pages());
        if n_cache != 0 {
            (n_dirty * 100 / n_cache) as i32
        } else {
            0
        }
    }

    /// `pcacheUnpin`
    fn pcache_unpin(&mut self, i: u32) {
        if self.purgeable {
            self.pcache1_unpin(i, false);
        }
    }

    /// `pcacheManageDirtyList`
    fn manage_dirty_list(&mut self, i: u32, op: u8) {
        if op & DIRTYLIST_REMOVE != 0 {
            let (prev, next) = {
                let s = &self.slots[i as usize];
                (s.dirty_prev, s.dirty_next)
            };
            if self.synced == Some(i) {
                self.synced = prev;
            }
            match next {
                Some(n) => self.slots[n as usize].dirty_prev = prev,
                None => self.dirty_tail = prev,
            }
            match prev {
                Some(p) => self.slots[p as usize].dirty_next = next,
                None => {
                    self.dirty = next;
                    if self.dirty.is_none() {
                        self.e_create = 2;
                    }
                }
            }
        }
        if op & DIRTYLIST_ADD != 0 {
            let head = self.dirty;
            {
                let s = &mut self.slots[i as usize];
                s.dirty_prev = None;
                s.dirty_next = head;
            }
            match head {
                Some(h) => self.slots[h as usize].dirty_prev = Some(i),
                None => {
                    self.dirty_tail = Some(i);
                    if self.purgeable {
                        self.e_create = 1;
                    }
                }
            }
            self.dirty = Some(i);
            if self.synced.is_none() && self.slots[i as usize].page.flags & flags::NEED_SYNC == 0 {
                self.synced = Some(i);
            }
        }
    }

    // -----------------------------------------------------------------
    // pcache1.c
    // -----------------------------------------------------------------

    /// `pcache1Cachesize`
    fn pcache1_cachesize(&mut self, n_max: u32) {
        if self.purgeable {
            let mut n = n_max;
            let lim = 0x7fff_0000u32
                .wrapping_sub(self.g_max_page)
                .wrapping_add(self.n_max);
            if n > lim {
                n = lim;
            }
            self.g_max_page = self.g_max_page.wrapping_add(n.wrapping_sub(self.n_max));
            self.g_mx_pinned = self.g_max_page + 10 - self.g_min_page;
            self.n_max = n;
            self.n90pct = self.n_max * 9 / 10;
            self.enforce_max_page();
        }
    }

    /// `pcache1UnderMemoryPressure` (no `SQLITE_CONFIG_PAGECACHE` buffer).
    fn under_memory_pressure(&self) -> bool {
        malloc::heap_nearly_full()
    }

    /// `pcache1Fetch` (with `pcache1FetchNoMutex` and
    /// `pcache1FetchStage2`).  Returns the slot.
    fn pcache1_fetch(&mut self, key: Pgno, create_flag: u8) -> Option<u32> {
        if let Some(&i) = self.hash.get(&key) {
            if self.slots[i as usize].unpinned {
                self.pin_page(i);
            }
            return Some(i);
        }
        if create_flag == 0 {
            return None;
        }
        // Step 3: abort if createFlag is 1 and the cache is nearly full.
        let n_pinned = self.n_page - self.n_recyclable;
        if create_flag == 1
            && (n_pinned >= self.g_mx_pinned
                || n_pinned >= self.n90pct
                || (self.under_memory_pressure() && self.n_recyclable < n_pinned))
        {
            return None;
        }
        if self.n_page >= self.n_hash {
            self.resize_hash();
        }
        // Step 4: try to recycle a page.
        let mut page = None;
        if self.purgeable
            && self.lru_tail.is_some()
            && (self.n_page + 1 >= self.n_max || self.under_memory_pressure())
        {
            let i = self.lru_tail.expect("checked");
            self.remove_from_hash(i, false);
            self.pin_page(i);
            // Same cache, same allocation size: always reusable.
            page = Some(i);
        }
        // Step 5: allocate.
        if page.is_none() {
            page = self.alloc_page(create_flag == 1);
        }
        let i = page?;
        self.n_page += 1;
        let s = &mut self.slots[i as usize];
        s.page.pgno = key;
        s.live = true;
        s.unpinned = false;
        s.hdr_init = false; // *(void**)pPage->page.pExtra = 0
        self.hash.insert(key, i);
        if key > self.i_max_key {
            self.i_max_key = key;
        }
        Some(i)
    }

    /// `pcache1ResizeHash`: grow the (notional) hash table.  Only the
    /// memory accounting and the failure behaviour matter here.
    fn resize_hash(&mut self) {
        let n_new = (2 * u64::from(self.n_hash)).max(256);
        let benign = self.n_hash != 0;
        if benign {
            malloc::begin_benign_malloc();
        }
        let new = Charge::new(n_new * HASH_SLOT_SIZE);
        if benign {
            malloc::end_benign_malloc();
        }
        if let Ok(c) = new {
            self.hash_charge = Some(c);
            self.n_hash = n_new as u32;
        }
    }

    /// `pcache1InitBulk`: the first allocation for an empty cache takes
    /// room for up to [`DEFAULT_PCACHE_INITSZ`] pages at once.
    fn init_bulk(&mut self) -> bool {
        if self.n_max < 3 {
            return false;
        }
        let sz_alloc = self.sz_alloc() as i64;
        let sz_bulk = (sz_alloc * DEFAULT_PCACHE_INITSZ).min(sz_alloc * i64::from(self.n_max));
        if sz_bulk >= sz_alloc {
            malloc::begin_benign_malloc();
            let c = Charge::new(sz_bulk as u64);
            malloc::end_benign_malloc();
            if let Ok(c) = c {
                let n_bulk = c.size() / sz_alloc;
                self.bulk_charge = Some(c);
                for _ in 0..n_bulk {
                    let i = self.new_slot(true, None);
                    self.bulk_free.push(i);
                }
            }
        }
        !self.bulk_free.is_empty()
    }

    /// `szAlloc`: bytes per page in C.
    fn sz_alloc(&self) -> usize {
        self.sz_page + self.sz_extra + PGHDR_SIZE + PGHDR1_SIZE
    }

    fn new_slot(&mut self, bulk: bool, charge: Option<Charge>) -> u32 {
        let page = Page {
            data: vec![0; self.sz_page],
            extra: E::default(),
            pager_init: false,
            pgno: 0,
            flags: 0,
            n_ref: 0,
        };
        let s = Slot {
            page,
            hdr_init: false,
            live: false,
            bulk,
            charge,
            dirty_next: None,
            dirty_prev: None,
            unpinned: false,
            lru_next: None,
            lru_prev: None,
        };
        if let Some(i) = self.vacant.pop() {
            self.slots[i as usize] = s;
            i
        } else {
            self.slots.push(s);
            (self.slots.len() - 1) as u32
        }
    }

    /// `pcache1AllocPage`
    fn alloc_page(&mut self, benign: bool) -> Option<u32> {
        let i = if !self.bulk_free.is_empty() || (self.n_page == 0 && self.init_bulk()) {
            self.bulk_free.pop().expect("checked")
        } else {
            if benign {
                malloc::begin_benign_malloc();
            }
            let c = Charge::new(self.sz_alloc() as u64);
            if benign {
                malloc::end_benign_malloc();
            }
            let c = c.ok()?;
            self.new_slot(false, Some(c))
        };
        self.n_purgeable += u32::from(self.purgeable);
        Some(i)
    }

    /// `pcache1FreePage`
    fn free_page(&mut self, i: u32) {
        let s = &mut self.slots[i as usize];
        s.live = false;
        s.hdr_init = false;
        if s.bulk {
            self.bulk_free.push(i);
        } else {
            s.charge = None;
            s.page.data = Vec::new();
            self.vacant.push(i);
        }
        self.n_purgeable -= u32::from(self.purgeable);
    }

    /// `pcache1PinPage`: take an unpinned page off the LRU list.
    fn pin_page(&mut self, i: u32) {
        let (prev, next) = {
            let s = &self.slots[i as usize];
            debug_assert!(s.unpinned);
            (s.lru_prev, s.lru_next)
        };
        match prev {
            Some(p) => self.slots[p as usize].lru_next = next,
            None => self.lru_head = next,
        }
        match next {
            Some(n) => self.slots[n as usize].lru_prev = prev,
            None => self.lru_tail = prev,
        }
        let s = &mut self.slots[i as usize];
        s.unpinned = false;
        s.lru_next = None;
        s.lru_prev = None;
        self.n_recyclable -= 1;
    }

    /// `pcache1RemoveFromHash`
    fn remove_from_hash(&mut self, i: u32, free: bool) {
        let key = self.slots[i as usize].page.pgno;
        self.hash.remove(&key);
        self.n_page -= 1;
        if free {
            self.free_page(i);
        }
    }

    /// `pcache1EnforceMaxPage`
    fn enforce_max_page(&mut self) {
        while self.n_purgeable > self.g_max_page {
            let Some(i) = self.lru_tail else { break };
            self.pin_page(i);
            self.remove_from_hash(i, true);
        }
        if self.n_page == 0 && self.bulk_charge.is_some() {
            // Free the bulk block; its slots go away with it.
            self.bulk_charge = None;
            for i in std::mem::take(&mut self.bulk_free) {
                self.slots[i as usize].page.data = Vec::new();
                self.slots[i as usize].bulk = false;
                self.vacant.push(i);
            }
        }
    }

    /// `pcache1TruncateUnsafe`: drop pages numbered `limit` or more,
    /// pinned or not.
    fn truncate_unsafe(&mut self, limit: u32) {
        let doomed: Vec<(Pgno, u32)> = self.hash.range(limit..).map(|(&k, &v)| (k, v)).collect();
        for (k, i) in doomed {
            self.hash.remove(&k);
            self.n_page -= 1;
            if self.slots[i as usize].unpinned {
                self.pin_page(i);
            }
            self.free_page(i);
        }
    }

    /// `pcache1Unpin`
    fn pcache1_unpin(&mut self, i: u32, reuse_unlikely: bool) {
        debug_assert!(!self.slots[i as usize].unpinned);
        if reuse_unlikely || self.n_purgeable > self.g_max_page {
            self.remove_from_hash(i, true);
        } else {
            let head = self.lru_head;
            {
                let s = &mut self.slots[i as usize];
                s.unpinned = true;
                s.lru_prev = None;
                s.lru_next = head;
            }
            match head {
                Some(h) => self.slots[h as usize].lru_prev = Some(i),
                None => self.lru_tail = Some(i),
            }
            self.lru_head = Some(i);
            self.n_recyclable += 1;
        }
    }

    /// `pcache1Rekey`
    fn pcache1_rekey(&mut self, i: u32, old: Pgno, new: Pgno) {
        debug_assert_ne!(old, new);
        self.hash.remove(&old);
        debug_assert!(!self.hash.contains_key(&new));
        self.hash.insert(new, i);
        self.slots[i as usize].page.pgno = new;
        if new > self.i_max_key {
            self.i_max_key = new;
        }
    }

    /// `pcache1Truncate`
    fn pcache1_truncate(&mut self, limit: u32) {
        if limit <= self.i_max_key {
            self.truncate_unsafe(limit);
            self.i_max_key = limit - 1;
        }
    }

    // -----------------------------------------------------------------
    // Introspection (for tests and the golden comparison)
    // -----------------------------------------------------------------

    /// Page numbers of all pages in the cache, ascending.
    pub fn resident_pages(&self) -> Vec<Pgno> {
        self.hash.keys().copied().collect()
    }

    /// Page numbers on the LRU list, most recently unpinned first.
    pub fn lru_order(&self) -> Vec<Pgno> {
        let mut v = Vec::new();
        let mut p = self.lru_head;
        while let Some(i) = p {
            v.push(self.slots[i as usize].page.pgno);
            p = self.slots[i as usize].lru_next;
        }
        v
    }

    /// The page `pSynced` points at, if any.
    pub fn synced_page(&self) -> Option<Pgno> {
        self.synced.map(|i| self.slots[i as usize].page.pgno)
    }

    /// The handle of a page currently in the cache, without pinning it or
    /// otherwise changing state (unlike [`fetch`](Self::fetch)).
    pub fn lookup(&self, pgno: Pgno) -> Option<PageId> {
        self.hash.get(&pgno).map(|&i| PageId(i))
    }
}

const DIRTYLIST_REMOVE: u8 = 1;
const DIRTYLIST_ADD: u8 = 2;
const DIRTYLIST_FRONT: u8 = 3;

#[cfg(test)]
mod tests {
    use super::*;

    type C = PageCache<u64>;

    fn get(c: &mut C, pgno: Pgno) -> PageId {
        let id = c.fetch(pgno, true).expect("room");
        c.fetch_finish(id)
    }

    #[test]
    fn fetch_release_lru() {
        let mut c = C::open(1024, 8, true).unwrap();
        c.set_cache_size(20);
        let a = get(&mut c, 1);
        c.page_mut(a).data[0] = 42;
        c.page_mut(a).extra = 7;
        assert_eq!(c.ref_count(), 1);
        let f = c.fetch(1, false).unwrap();
        let a2 = c.fetch_finish(f);
        assert_eq!(a, a2);
        assert_eq!(c.page(a).ref_count(), 2);
        c.release(a);
        c.release(a);
        assert_eq!(c.ref_count(), 0);
        assert_eq!(c.lru_order(), [1]);
        // Fetched again: same content, extra kept (header was initialised).
        let f = c.fetch(1, false).unwrap();
        let a3 = c.fetch_finish(f);
        assert_eq!(c.page(a3).data[0], 42);
        assert_eq!(c.page(a3).extra, 7);
        c.release(a3);
    }

    #[test]
    fn dirty_list_and_spill_candidate() {
        let mut c = C::open(1024, 8, true).unwrap();
        c.set_cache_size(10);
        let ids: Vec<PageId> = (1..=5).map(|p| get(&mut c, p)).collect();
        for &i in ids.iter().rev() {
            c.make_dirty(i);
        }
        let order: Vec<Pgno> = c.dirty_list().iter().map(|&i| c.page(i).pgno()).collect();
        assert_eq!(order, [1, 2, 3, 4, 5]);
        let raw: Vec<Pgno> = c
            .dirty_list_unsorted()
            .iter()
            .map(|&i| c.page(i).pgno())
            .collect();
        assert_eq!(raw, [1, 2, 3, 4, 5]);
        // All referenced: nothing to spill.
        assert_eq!(c.stress_candidate(), None);
        c.release(ids[3]);
        assert_eq!(c.stress_candidate().map(|i| c.page(i).pgno()), Some(4));
        c.make_clean(ids[0]);
        assert_eq!(c.page(ids[0]).flags(), flags::CLEAN);
        c.clean_all();
        assert!(!c.has_dirty());
    }

    #[test]
    fn truncate_keeps_page_one() {
        let mut c = C::open(512, 8, true).unwrap();
        let p1 = get(&mut c, 1);
        c.page_mut(p1).data.fill(9);
        let p3 = get(&mut c, 3);
        c.release(p3);
        c.truncate(0);
        assert_eq!(c.resident_pages(), [1]);
        assert!(c.page(p1).data.iter().all(|&b| b == 0));
        c.release(p1);
        c.truncate(0);
        assert!(c.resident_pages().is_empty());
    }

    #[test]
    fn move_replaces_existing() {
        let mut c = C::open(512, 8, true).unwrap();
        let p5 = get(&mut c, 5);
        c.release(p5);
        let p2 = get(&mut c, 2);
        c.move_page(p2, 5);
        assert_eq!(c.page(p2).pgno(), 5);
        assert_eq!(c.resident_pages(), [5]);
        c.release(p2);
    }

    #[test]
    fn pages_mut_disjoint() {
        let mut c = C::open(512, 8, true).unwrap();
        let a = get(&mut c, 1);
        let b = get(&mut c, 2);
        let [x, y] = c.pages_mut([a, b]);
        x.data[0] = 1;
        y.data[0] = 2;
        assert_eq!(c.page(a).data[0], 1);
        assert_eq!(c.page(b).data[0], 2);
    }

    #[test]
    fn cache_size_in_kib() {
        let mut c = C::open(1024, 136, true).unwrap();
        c.set_cache_size(-2000);
        // C: 2048000 / (1024 + 136)
        assert_eq!(c.cache_size(), 2_048_000 / 1160);
        assert_eq!(c.set_spill_size(0), 1765);
        assert_eq!(c.set_spill_size(-4000), 3531);
    }
}
