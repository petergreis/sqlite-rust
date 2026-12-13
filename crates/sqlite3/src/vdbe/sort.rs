//! The sorter (`vdbesort.c`): an external merge sort for `ORDER BY`,
//! `GROUP BY`, `DISTINCT` and `CREATE INDEX`.
//!
//! Records written to the sorter are kept in memory.  When they would
//! take more than the threshold (`mxPmaSize`, the main database's cache
//! size, at least `szPma` pages), the records in memory are sorted and
//! written to a temporary file as a "PMA" (packed memory array), and
//! collecting starts again.  At rewind, a sorter that never spilled sorts
//! its records in memory; otherwise the rest is written as a last PMA and
//! the PMAs are merged as rows are read, through a tree of merge engines
//! with at most 16 inputs each.
//!
//! Both the in-memory sort (C's bottom-up merge sort, which takes the
//! records newest first so that the older record wins a tie) and the merge
//! of PMAs (the oldest PMA wins a tie) are stable: records whose key
//! fields compare equal come out in the order they were written, whether
//! or not the sorter spilled.  The rule for when to spill is ported as
//! well, so the temporary-file I/O and the spill statistic are C's.
//!
//! Differences from C (none of them changes the records returned or their
//! order):
//!
//! * Only the single-threaded sorter: worker threads (`PRAGMA threads`)
//!   are not used.
//! * C's incremental merger copies merged output in chunks to a second
//!   temporary file and reads it back; the port reads straight from the
//!   lower merge engines.
//! * The comparison is always the general record comparison; C picks
//!   faster versions when every first field is an integer, a BINARY text
//!   or a real, which give the same results.

use std::sync::Arc;

use super::record::{KeyInfo, UnpackedRecord};
use crate::error::{ErrorCode, Result};
use crate::os::{OpenFlags, Vfs, VfsFile};
use crate::util::varint::{get_varint, put_varint, varint_len};

/// `SORTER_MAX_MERGE_COUNT`: the most PMAs one merge engine merges.
const MAX_MERGE_COUNT: usize = 16;
/// `sqlite3GlobalConfig.szPma`
static PMASZ: std::sync::atomic::AtomicU32 =
    std::sync::atomic::AtomicU32::new(crate::connection::SORTER_PMASZ);

/// `sqlite3_config(SQLITE_CONFIG_PMASZ, n)`: the least memory, in pages,
/// sorters fill before spilling to a temporary file (for the sorters
/// made from now on).
pub fn config_pmasz(n: u32) {
    PMASZ.store(n, std::sync::atomic::Ordering::Relaxed);
}

/// `sqlite3GlobalConfig.szPma`
pub fn pmasz() -> u32 {
    PMASZ.load(std::sync::atomic::Ordering::Relaxed)
}

/// `SQLITE_MAX_PMASZ`
const MAX_PMASZ: i64 = 1 << 29;
/// `sizeof(SorterRecord)` on a 64-bit build: what each record costs in
/// memory besides its bytes.
const SORTER_RECORD_SIZE: i64 = 16;

/// The comparison of two records (`vdbeSorterCompare`) on the first
/// `n_key_field` fields.
#[derive(Debug)]
struct Cmp {
    n_key_field: u16,
    r: UnpackedRecord,
}

impl Cmp {
    fn new(key_info: Arc<KeyInfo>, n_key_field: u16) -> Cmp {
        Cmp {
            n_key_field,
            r: UnpackedRecord::new(key_info),
        }
    }

    /// Negative, zero or positive as `a` sorts before, with or after `b`.
    fn compare(&mut self, a: &[u8], b: &[u8]) -> i32 {
        self.r.n_field = self.n_key_field;
        self.r.unpack(b);
        self.r.compare_with_skip(a, false)
    }
}

/// `vdbeSorterMerge`: merge two sorted lists; on equal keys `p1` goes
/// first.
fn merge(cmp: &mut Cmp, recs: &[Vec<u8>], p1: Vec<usize>, p2: Vec<usize>) -> Vec<usize> {
    let mut out = Vec::with_capacity(p1.len() + p2.len());
    let (mut i, mut j) = (0, 0);
    loop {
        if cmp.compare(&recs[p1[i]], &recs[p2[j]]) <= 0 {
            out.push(p1[i]);
            i += 1;
            if i == p1.len() {
                out.extend_from_slice(&p2[j..]);
                break;
            }
        } else {
            out.push(p2[j]);
            j += 1;
            if j == p2.len() {
                out.extend_from_slice(&p1[i..]);
                break;
            }
        }
    }
    out
}

/// `vdbeSorterSort`: the order in which to return `recs` (oldest first).
/// C's list has the newest record first, and it merges each record into
/// slots of 1, 2, 4, ... records.
fn sort(cmp: &mut Cmp, recs: &[Vec<u8>]) -> Vec<usize> {
    let mut slots: Vec<Option<Vec<usize>>> = vec![None; 64];
    for k in (0..recs.len()).rev() {
        let mut p = vec![k];
        let mut i = 0;
        while let Some(s) = slots[i].take() {
            p = merge(cmp, recs, p, s);
            i += 1;
        }
        slots[i] = Some(p);
    }
    let mut p: Option<Vec<usize>> = None;
    for s in slots.into_iter().flatten() {
        p = Some(match p {
            Some(p) => merge(cmp, recs, p, s),
            None => s,
        });
    }
    p.unwrap_or_default()
}

/// Reads one PMA from the temporary file (`PmaReader` without `pIncr`).
#[derive(Debug)]
struct FileReader {
    /// `iReadOff`
    off: i64,
    /// `iEof`
    eof: i64,
    /// Bytes of the file from `buf_off`.
    buf: Vec<u8>,
    buf_off: i64,
}

impl FileReader {
    fn read(&mut self, file: &mut dyn VfsFile, n: usize, pgsz: usize) -> Result<Vec<u8>> {
        let mut out = Vec::with_capacity(n);
        while out.len() < n {
            let rel = self.off - self.buf_off;
            if rel < 0 || rel >= self.buf.len() as i64 {
                // Refill from the page boundary at or before the offset.
                let start = self.off - self.off % pgsz as i64;
                let len = (self.eof - start).min(pgsz as i64).max(0) as usize;
                if len == 0 || start + (len as i64) <= self.off {
                    return Err(ErrorCode::CORRUPT);
                }
                self.buf.resize(len, 0);
                file.read(&mut self.buf, start)?;
                self.buf_off = start;
                continue;
            }
            let avail = self.buf.len() - rel as usize;
            let take = avail.min(n - out.len());
            out.extend_from_slice(&self.buf[rel as usize..rel as usize + take]);
            self.off += take as i64;
        }
        Ok(out)
    }

    fn read_varint(&mut self, file: &mut dyn VfsFile, pgsz: usize) -> Result<u64> {
        let mut a = Vec::with_capacity(9);
        loop {
            let b = self.read(file, 1, pgsz)?[0];
            a.push(b);
            if b & 0x80 == 0 || a.len() == 9 {
                break;
            }
        }
        Ok(get_varint(&a).0)
    }
}

/// Where a `PmaReader` gets its records.
#[derive(Debug)]
enum Src {
    /// At end of file (C: `pFd==0`), or an unused input of a merge engine.
    None,
    /// One PMA of the temporary file.
    File(FileReader),
    /// The output of a lower merge engine (C: an `IncrMerger`).
    Incr(Box<MergeEngine>),
}

/// `PmaReader`: an input of a merge engine, with its current record.
#[derive(Debug)]
struct Reader {
    /// `aKey`, or `None` at end of file.
    key: Option<Vec<u8>>,
    src: Src,
}

impl Reader {
    fn empty() -> Reader {
        Reader {
            key: None,
            src: Src::None,
        }
    }

    /// `vdbePmaReaderNext`
    fn next(&mut self, ctx: &mut Ctx<'_>) -> Result<()> {
        match &mut self.src {
            Src::None => self.key = None,
            Src::File(f) => {
                if f.off >= f.eof {
                    self.key = None;
                    self.src = Src::None;
                } else {
                    let n = f.read_varint(ctx.file, ctx.pgsz)?;
                    self.key = Some(f.read(ctx.file, n as usize, ctx.pgsz)?);
                }
            }
            Src::Incr(e) => match e.current() {
                Some(k) => {
                    let k = k.to_vec();
                    e.step(ctx)?;
                    self.key = Some(k);
                }
                None => {
                    self.key = None;
                    self.src = Src::None;
                }
            },
        }
        Ok(())
    }
}

/// What merging needs besides the engines: the temporary file, the page
/// size (the read buffer size) and the comparison.
struct Ctx<'a> {
    file: &'a mut dyn VfsFile,
    /// `file.iEof`: the bytes written to the file.
    file_eof: i64,
    pgsz: usize,
    cmp: &'a mut Cmp,
}

/// `MergeEngine`: merges up to 16 inputs.  `tree[1]` is the index of the
/// input holding the smallest record (see the comment on `MergeEngine` in
/// `vdbesort.c`).
#[derive(Debug)]
struct MergeEngine {
    tree: Vec<usize>,
    readers: Vec<Reader>,
}

impl MergeEngine {
    /// `vdbeMergeEngineNew`: room for `n` inputs, rounded up to a power of
    /// two, at least 2.
    fn new(n: usize) -> MergeEngine {
        let mut nt = 2;
        while nt < n {
            nt += nt;
        }
        MergeEngine {
            tree: vec![0; nt],
            readers: (0..nt).map(|_| Reader::empty()).collect(),
        }
    }

    fn n_tree(&self) -> usize {
        self.tree.len()
    }

    /// The smallest record, or `None` when every input is used up.
    fn current(&self) -> Option<&[u8]> {
        self.readers[self.tree[1]].key.as_deref()
    }

    /// `vdbeMergeEngineCompare`: recompute `tree[i_out]`.
    fn compare_at(&mut self, cmp: &mut Cmp, i_out: usize) {
        let nt = self.n_tree();
        let (i1, i2) = if i_out >= nt / 2 {
            let i1 = (i_out - nt / 2) * 2;
            (i1, i1 + 1)
        } else {
            (self.tree[i_out * 2], self.tree[i_out * 2 + 1])
        };
        let res = match (&self.readers[i1].key, &self.readers[i2].key) {
            (None, _) => i2,
            (_, None) => i1,
            (Some(a), Some(b)) => {
                if cmp.compare(a, b) <= 0 {
                    i1
                } else {
                    i2
                }
            }
        };
        self.tree[i_out] = res;
    }

    /// `vdbeMergeEngineInit`: start every input that merges a lower
    /// engine, then build the tree.
    fn init(&mut self, ctx: &mut Ctx<'_>) -> Result<()> {
        for r in &mut self.readers {
            if let Src::Incr(e) = &mut r.src {
                e.init(ctx)?;
                r.next(ctx)?;
            }
        }
        for i in (1..self.n_tree()).rev() {
            self.compare_at(ctx.cmp, i);
        }
        Ok(())
    }

    /// `vdbeMergeEngineStep`: move past the current record.
    fn step(&mut self, ctx: &mut Ctx<'_>) -> Result<()> {
        let prev = self.tree[1];
        self.readers[prev].next(ctx)?;
        let nt = self.n_tree();
        let mut r1 = prev & !1;
        let mut r2 = prev | 1;
        let mut i = (nt + prev) / 2;
        while i > 0 {
            let ires = match (&self.readers[r1].key, &self.readers[r2].key) {
                (None, _) => 1,
                (_, None) => -1,
                (Some(a), Some(b)) => ctx.cmp.compare(a, b),
            };
            // On equal keys the older PMA (lower index) goes first.
            if ires < 0 || (ires == 0 && r1 < r2) {
                self.tree[i] = r1;
                r2 = self.tree[i ^ 1];
            } else {
                self.tree[i] = r2;
                r1 = self.tree[i ^ 1];
            }
            i /= 2;
        }
        Ok(())
    }
}

/// `vdbeSorterTreeDepth`
fn tree_depth(n_pma: usize) -> usize {
    let mut depth = 0;
    let mut div = MAX_MERGE_COUNT;
    while div < n_pma {
        div *= MAX_MERGE_COUNT;
        depth += 1;
    }
    depth
}

/// `vdbeSorterAddToTree`: put the `i_seq`th level-0 merge engine into the
/// tree under `root`.
fn add_to_tree(depth: usize, i_seq: usize, root: &mut MergeEngine, leaf: MergeEngine) {
    let mut div = 1;
    for _ in 1..depth {
        div *= MAX_MERGE_COUNT;
    }
    let mut p = root;
    for _ in 1..depth {
        let iter = (i_seq / div) % MAX_MERGE_COUNT;
        let r = &mut p.readers[iter];
        if !matches!(r.src, Src::Incr(_)) {
            r.src = Src::Incr(Box::new(MergeEngine::new(MAX_MERGE_COUNT)));
        }
        p = match &mut r.src {
            Src::Incr(e) => e,
            _ => unreachable!("just set"),
        };
        div /= MAX_MERGE_COUNT;
    }
    p.readers[i_seq % MAX_MERGE_COUNT].src = Src::Incr(Box::new(leaf));
}

/// How a sorter is set up (C reads these from the connection).
#[derive(Debug, Clone, Copy)]
pub struct SorterConfig {
    /// Page size of the main database.
    pub page_size: u32,
    /// `cache_size` of the main database (negative: KiB).
    pub cache_size: i32,
    /// `sqlite3GlobalConfig.szPma`: the least memory, in pages, the sorter
    /// fills before writing a PMA.
    pub pma_pages: u32,
    /// `sqlite3TempInMemory`: temporary files are kept in memory, so the
    /// sorter never spills.
    pub temp_in_memory: bool,
}

/// `VdbeSorter`
pub struct Sorter {
    vfs: Arc<dyn Vfs>,
    key_info: Arc<KeyInfo>,
    cmp: Cmp,
    /// `pgsz`
    pgsz: usize,
    /// `mnPmaSize`
    mn_pma_size: i64,
    /// `mxPmaSize` (0: never spill)
    mx_pma_size: i64,
    /// `mxKeysize`
    mx_keysize: i64,
    /// C keeps the records in one allocation (`list.aMemory`) unless
    /// temporary files are in memory.
    bulk: bool,
    /// The records in memory, oldest first (`list.pList`).
    list: Vec<Vec<u8>>,
    /// `list.szPMA`: their size as a PMA.
    sz_pma: i64,
    /// `iMemory`: the memory they take in the bulk allocation.
    i_memory: i64,
    /// After rewinding a sorter that never spilled: the records in
    /// reverse order, so that the current one is last.
    sorted: Vec<Vec<u8>>,
    /// `bUsePMA`
    use_pma: bool,
    /// The temporary file (`aTask[0].file`) and its size.
    file: Option<Box<dyn VfsFile>>,
    file_eof: i64,
    /// `aTask[0].nPMA`
    n_pma: usize,
    /// `pMerger`
    merger: Option<MergeEngine>,
    /// `pUnpacked` of `sqlite3VdbeSorterCompare`
    unpacked: Option<UnpackedRecord>,
    /// `aTask[0].nSpill`: bytes written to the temporary file.
    pub n_spill: u64,
}

impl std::fmt::Debug for Sorter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Sorter")
            .field("records", &self.list.len())
            .field("use_pma", &self.use_pma)
            .field("n_pma", &self.n_pma)
            .finish()
    }
}

impl Sorter {
    /// `sqlite3VdbeSorterInit`.  A non-zero `n_field` (P3 of
    /// `OP_SorterOpen`) limits the comparison to that many fields, which is
    /// enough because this sorter is stable.
    pub fn new(
        vfs: Arc<dyn Vfs>,
        key_info: Arc<KeyInfo>,
        n_field: u16,
        cfg: SorterConfig,
    ) -> Sorter {
        let mut ki = (*key_info).clone();
        if n_field != 0 {
            ki.n_key_field = n_field;
        }
        let key_info = Arc::new(ki);
        let pgsz = cfg.page_size as usize;
        let (mn, mx) = if cfg.temp_in_memory {
            (0, 0)
        } else {
            let mn = i64::from(cfg.pma_pages) * pgsz as i64;
            let c = i64::from(cfg.cache_size);
            let mx_cache = if c < 0 { c * -1024 } else { c * pgsz as i64 };
            let mx_cache = mx_cache.min(MAX_PMASZ);
            (mn, mn.max(i64::from(mx_cache as i32)))
        };
        Sorter {
            vfs,
            cmp: Cmp::new(key_info.clone(), key_info.n_key_field),
            key_info,
            pgsz,
            mn_pma_size: mn,
            mx_pma_size: mx,
            mx_keysize: 0,
            bulk: !cfg.temp_in_memory,
            list: Vec::new(),
            sz_pma: 0,
            i_memory: 0,
            sorted: Vec::new(),
            use_pma: false,
            file: None,
            file_eof: 0,
            n_pma: 0,
            merger: None,
            unpacked: None,
            n_spill: 0,
        }
    }

    /// `sqlite3VdbeSorterReset`: empty the sorter for reuse.
    pub fn reset(&mut self) {
        self.merger = None;
        self.file = None;
        self.file_eof = 0;
        self.n_pma = 0;
        self.list.clear();
        self.sorted.clear();
        self.sz_pma = 0;
        self.use_pma = false;
        self.i_memory = 0;
        self.mx_keysize = 0;
        self.unpacked = None;
    }

    /// `vdbeSorterListToPMA` (through `vdbeSorterFlushPMA`): sort the
    /// records in memory and append them to the temporary file as a PMA.
    fn flush_pma(&mut self) -> Result<()> {
        self.use_pma = true;
        if self.file.is_none() {
            let (f, _) = self.vfs.open(
                None,
                OpenFlags::TEMP_JOURNAL
                    | OpenFlags::READWRITE
                    | OpenFlags::CREATE
                    | OpenFlags::EXCLUSIVE
                    | OpenFlags::DELETEONCLOSE,
            )?;
            self.file = Some(f);
        }
        let order = sort(&mut self.cmp, &self.list);
        let mut out = Vec::with_capacity(self.sz_pma as usize + 9);
        let mut v = [0u8; 9];
        let n = put_varint(&mut v, self.sz_pma as u64);
        out.extend_from_slice(&v[..n]);
        for k in order {
            let r = &self.list[k];
            let n = put_varint(&mut v, r.len() as u64);
            out.extend_from_slice(&v[..n]);
            out.extend_from_slice(r);
        }
        self.list.clear();
        let file = self.file.as_mut().expect("opened");
        // vdbePmaWriteBlob: in pieces that end on multiples of the page
        // size, as C's PMA writer buffers them.
        let pgsz = self.pgsz.max(1) as i64;
        let mut off = self.file_eof;
        let mut rest = &out[..];
        while !rest.is_empty() {
            let room = (pgsz - off % pgsz) as usize;
            let n = room.min(rest.len());
            file.write(&rest[..n], off)?;
            off += n as i64;
            rest = &rest[n..];
        }
        self.file_eof += out.len() as i64;
        self.n_spill += out.len() as u64;
        self.n_pma += 1;
        Ok(())
    }

    /// `sqlite3VdbeSorterWrite`: add a record.
    pub fn write(&mut self, rec: &[u8]) -> Result<()> {
        let n = rec.len() as i64;
        let n_req = n + SORTER_RECORD_SIZE;
        let n_pma = n + varint_len(n as u64) as i64;
        if self.mx_pma_size != 0 {
            let flush = if self.bulk {
                self.i_memory != 0 && self.i_memory + n_req > self.mx_pma_size
            } else {
                // (C also flushes past mnPmaSize when the heap is nearly
                // full, which needs a soft heap limit.)
                self.sz_pma > self.mx_pma_size
            };
            if flush {
                self.flush_pma()?;
                self.sz_pma = 0;
                self.i_memory = 0;
            }
        }
        self.sz_pma += n_pma;
        self.mx_keysize = self.mx_keysize.max(n_pma);
        if self.bulk {
            self.i_memory += (n_req + 7) & !7;
        }
        self.list.push(rec.to_vec());
        Ok(())
    }

    /// `sqlite3VdbeSorterRewind`: sort what was written and stand on the
    /// first record.  Returns true if the sorter is empty.
    pub fn rewind(&mut self) -> Result<bool> {
        if !self.use_pma {
            if self.list.is_empty() {
                return Ok(true);
            }
            let order = sort(&mut self.cmp, &self.list);
            let mut recs: Vec<Option<Vec<u8>>> = std::mem::take(&mut self.list)
                .into_iter()
                .map(Some)
                .collect();
            self.sorted = order
                .into_iter()
                .rev()
                .map(|k| recs[k].take().expect("each once"))
                .collect();
            return Ok(false);
        }
        self.flush_pma()?;
        // vdbeSorterMergeTreeBuild for the one task.
        let mut file = self.file.take().expect("a PMA was written");
        let r = self.setup_merge(&mut *file);
        self.file = Some(file);
        r?;
        Ok(false)
    }

    fn setup_merge(&mut self, file: &mut dyn VfsFile) -> Result<()> {
        let mut ctx = Ctx {
            file,
            file_eof: self.file_eof,
            pgsz: self.pgsz,
            cmp: &mut self.cmp,
        };
        let n = self.n_pma;
        let mut off = 0i64;
        let mut root = if n <= MAX_MERGE_COUNT {
            level0(&mut ctx, n, &mut off)?
        } else {
            let depth = tree_depth(n);
            let mut root = MergeEngine::new(MAX_MERGE_COUNT);
            let mut i_seq = 0;
            let mut i = 0;
            while i < n {
                let leaf = level0(&mut ctx, (n - i).min(MAX_MERGE_COUNT), &mut off)?;
                add_to_tree(depth, i_seq, &mut root, leaf);
                i_seq += 1;
                i += MAX_MERGE_COUNT;
            }
            root
        };
        root.init(&mut ctx)?;
        self.merger = Some(root);
        Ok(())
    }

    /// `sqlite3VdbeSorterNext`: move to the next record.  Returns true at
    /// the end (`SQLITE_DONE`).
    pub fn advance(&mut self) -> Result<bool> {
        if self.use_pma {
            let mut file = self.file.take().expect("open");
            let m = self.merger.as_mut().expect("rewound");
            let mut ctx = Ctx {
                file: &mut *file,
                file_eof: self.file_eof,
                pgsz: self.pgsz,
                cmp: &mut self.cmp,
            };
            let r = m.step(&mut ctx);
            self.file = Some(file);
            r?;
            Ok(m.current().is_none())
        } else {
            self.sorted.pop();
            Ok(self.sorted.is_empty())
        }
    }

    /// `vdbeSorterRowkey`: the current record.
    pub fn rowkey(&self) -> &[u8] {
        if self.use_pma {
            self.merger
                .as_ref()
                .and_then(MergeEngine::current)
                .unwrap_or(&[])
        } else {
            self.sorted.last().map_or(&[], Vec::as_slice)
        }
    }

    /// `sqlite3VdbeSorterCompare`: compare the record `val` with the
    /// current record on `n_key_col` fields, a NULL in the current record
    /// making it smaller.  Returns the sign of `val` minus the current
    /// record.
    pub fn compare(&mut self, val: &[u8], n_key_col: u16) -> i32 {
        let key = self.rowkey().to_vec();
        let r2 = self.unpacked.get_or_insert_with(|| {
            let mut r = UnpackedRecord::new(self.key_info.clone());
            r.n_field = n_key_col;
            r
        });
        r2.n_field = n_key_col;
        r2.unpack(&key);
        for i in 0..usize::from(n_key_col) {
            if i < r2.mem.len() && r2.mem[i].flags & super::mem::flags::NULL != 0 {
                return -1;
            }
        }
        r2.compare_with_skip(val, false)
    }

    /// The least memory the sorter fills before spilling (`mnPmaSize`).
    pub fn min_pma_size(&self) -> i64 {
        self.mn_pma_size
    }
}

/// `vdbeMergeEngineLevel0`: an engine reading the next `n` PMAs of the
/// file from `*off`.
fn level0(ctx: &mut Ctx<'_>, n: usize, off: &mut i64) -> Result<MergeEngine> {
    let mut e = MergeEngine::new(n);
    for i in 0..n {
        let mut f = FileReader {
            off: *off,
            eof: ctx.file_eof,
            buf: Vec::new(),
            buf_off: 0,
        };
        let n_byte = f.read_varint(ctx.file, ctx.pgsz)?;
        f.eof = f.off + n_byte as i64;
        *off = f.eof;
        let r = &mut e.readers[i];
        r.src = Src::File(f);
        r.next(ctx)?;
    }
    Ok(e)
}
