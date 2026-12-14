//! The b-tree write path, part 2: balancing (`balance`, `balance_quick`,
//! `balance_deeper`, `balance_nonroot` and the page editing they use).
//!
//! C's `CellArray` holds raw pointers to cells that may live in any of
//! the sibling pages, the parent, scratch buffers or overflow-cell
//! copies, and it edits those pages in place while other cells still
//! point into them.  Here a cell is a [`CellRef`]: a source and an offset.
//! Its bytes are read at the moment C would dereference the pointer, so
//! the pages come out byte for byte the same.

use super::write::{defragment_page, drop_cell, free_space, page_find_slot, BTALLOC_ANY};
use super::*;
use crate::util::varint::put_varint;

/// `NB`: the number of siblings balanced at once.
const NB: usize = 3;

/// Where a cell's bytes are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Src {
    /// In a page of the cache.
    Page(PageId),
    /// In `aSpace1` (copies of divider cells).
    Space1,
    /// In `aOvflSpace` (divider copies under secure delete).
    OvflSpace,
    /// In an owned buffer (an overflow cell).
    Buf(usize),
}

/// A pointer to a cell: C's `u8 *`.
#[derive(Debug, Clone, Copy)]
pub(super) struct CellRef {
    src: Src,
    off: usize,
}

/// The scratch buffers cells may live in.
#[derive(Default)]
pub(super) struct Bufs {
    space1: Vec<u8>,
    ovfl_space: Vec<u8>,
    bufs: Vec<Vec<u8>>,
}

impl Bufs {
    fn slice<'a>(&'a self, sh: &'a Shared, src: Src) -> &'a [u8] {
        match src {
            Src::Page(id) => sh.data(id),
            Src::Space1 => &self.space1,
            Src::OvflSpace => &self.ovfl_space,
            Src::Buf(i) => &self.bufs[i],
        }
    }

    /// The bytes from the cell to the end of its buffer.
    fn cell<'a>(&'a self, sh: &'a Shared, r: CellRef) -> &'a [u8] {
        let s = self.slice(sh, r.src);
        &s[r.off.min(s.len())..]
    }

    /// A copy of `n` bytes of the cell (zeros past the end of its buffer).
    fn copy(&self, sh: &Shared, r: CellRef, n: usize) -> Vec<u8> {
        let s = self.cell(sh, r);
        let mut v = vec![0u8; n];
        let k = n.min(s.len());
        v[..k].copy_from_slice(&s[..k]);
        v
    }

    /// [`copy`](Self::copy) into `out`, reusing its buffer.
    fn copy_into(&self, sh: &Shared, r: CellRef, n: usize, out: &mut Vec<u8>) {
        let s = self.cell(sh, r);
        let k = n.min(s.len());
        out.clear();
        out.extend_from_slice(&s[..k]);
        out.resize(n, 0);
    }

    fn len(&self, sh: &Shared, src: Src) -> usize {
        self.slice(sh, src).len()
    }
}

/// `CellArray`
pub(super) struct CellArray {
    n_cell: usize,
    /// `pRef`: the page whose cell format the cells have.
    ref_m: MemPage,
    cells: Vec<CellRef>,
    sz: Vec<u16>,
    /// `apEnd`: the buffer each range of cells comes from.
    ap_end: [Option<Src>; NB * 2],
    /// `ixNx`: where each range ends.
    ix_nx: [i32; NB * 2],
}

impl CellArray {
    fn new(ref_m: MemPage, n_max: usize) -> CellArray {
        let mut ix_nx = [0i32; NB * 2];
        ix_nx[NB * 2 - 1] = 0x7fff_ffff;
        CellArray {
            n_cell: 0,
            ref_m,
            cells: vec![
                CellRef {
                    src: Src::Space1,
                    off: 0
                };
                n_max
            ],
            sz: vec![0; n_max],
            ap_end: [None; NB * 2],
            ix_nx,
        }
    }

    /// `computeCellSize` / `cachedCellSize`
    fn cached_cell_size(&mut self, sh: &Shared, bufs: &Bufs, n: usize) -> u16 {
        if self.sz[n] == 0 {
            self.sz[n] = self.ref_m.cell_size_ptr(bufs.cell(sh, self.cells[n]), 0);
        }
        self.sz[n]
    }

    /// `populateCellCache`
    fn populate(&mut self, sh: &Shared, bufs: &Bufs, idx: usize, n: usize) {
        for i in idx..idx + n {
            self.cached_cell_size(sh, bufs, i);
        }
    }

    /// The first `k` with `ixNx[k] > i`.
    fn range_of(&self, i: usize) -> usize {
        let mut k = 0;
        while self.ix_nx[k] <= i as i32 {
            k += 1;
        }
        k
    }

    /// The overrun checks `pCell+sz > pEnd && pCell < pEnd`: only
    /// meaningful when the cell is in that same buffer.
    fn straddles(&self, sh: &Shared, bufs: &Bufs, r: CellRef, sz: usize, end: Option<Src>) -> bool {
        match end {
            Some(e) if e == r.src => {
                let len = bufs.len(sh, e);
                r.off + sz > len && r.off < len
            }
            _ => false,
        }
    }
}

/// `rebuildPage`: write cells `i_first..i_first+n_cell` of `b` as the whole
/// content of page `pg`.
fn rebuild_page(
    sh: &mut Shared,
    bufs: &Bufs,
    b: &CellArray,
    i_first: usize,
    n_cell: usize,
    pg: PageId,
) -> Result<()> {
    let usable = sh.params.usable_size as usize;
    let (hdr, cell_idx) = {
        let m = sh.mem(pg);
        (m.hdr_offset as usize, m.cell_offset as usize)
    };
    let mut j = get2(sh.data(pg), hdr + 5) as usize;
    if j > usable {
        j = 0;
    }
    // pTmp: the part of the page that holds cell content.
    let tmp = sh.data(pg)[j..usable].to_vec();
    let mut i = i_first;
    let i_end = i + n_cell;
    let mut k = b.range_of(i);
    let mut src_end = b.ap_end[k];
    let mut p_data = usable;
    let mut cell_ptr = cell_idx;
    let mut scratch = Vec::new();
    loop {
        let r = b.cells[i];
        let sz = b.sz[i] as usize;
        let bytes: &[u8] = if r.src == Src::Page(pg) && r.off >= j && r.off < usable {
            if r.off + sz > usable {
                return Err(ErrorCode::CORRUPT);
            }
            &tmp[r.off - j..r.off - j + sz]
        } else {
            if b.straddles(sh, bufs, r, sz, src_end) {
                return Err(ErrorCode::CORRUPT);
            }
            bufs.copy_into(sh, r, sz, &mut scratch);
            &scratch
        };
        if sz > p_data {
            return Err(ErrorCode::CORRUPT);
        }
        p_data -= sz;
        let d = sh.data_mut(pg);
        put2(d, cell_ptr, p_data as u32);
        cell_ptr += 2;
        if p_data < cell_ptr {
            return Err(ErrorCode::CORRUPT);
        }
        d[p_data..p_data + sz].copy_from_slice(bytes);
        i += 1;
        if i >= i_end {
            break;
        }
        if b.ix_nx[k] <= i as i32 {
            k += 1;
            src_end = b.ap_end[k];
        }
    }
    let (m, d) = sh.page(pg);
    m.n_cell = n_cell as u16;
    m.ovfl.clear();
    put2(d, hdr + 1, 0);
    put2(d, hdr + 3, n_cell as u32);
    put2(d, hdr + 5, p_data as u32);
    d[hdr + 7] = 0;
    Ok(())
}

/// `pageInsertArray`: add cells `i_first..i_first+n_cell` to page `pg`,
/// writing their pointers from `cell_ptr`.  Content goes into free blocks
/// or below `*p_data` (not below `p_begin`).  Returns `true` on failure.
#[allow(clippy::too_many_arguments)]
fn page_insert_array(
    sh: &mut Shared,
    bufs: &Bufs,
    b: &CellArray,
    pg: PageId,
    p_begin: usize,
    p_data: &mut usize,
    mut cell_ptr: usize,
    i_first: usize,
    n_cell: usize,
) -> bool {
    let mut i = i_first;
    let i_end = i_first + n_cell;
    if i_end <= i_first {
        return false;
    }
    let mut scratch = Vec::new();
    let mut k = b.range_of(i);
    let mut p_end = b.ap_end[k];
    loop {
        let sz = b.sz[i] as usize;
        let slot = {
            let (m, d) = sh.page(pg);
            let found = if d[1] == 0 && d[2] == 0 {
                None
            } else {
                page_find_slot(m, d, sz as i32).ok().flatten()
            };
            match found {
                Some(s) => s,
                None => {
                    if *p_data < p_begin || *p_data - p_begin < sz {
                        return true;
                    }
                    *p_data -= sz;
                    *p_data
                }
            }
        };
        let r = b.cells[i];
        if b.straddles(sh, bufs, r, sz, p_end) {
            return true;
        }
        bufs.copy_into(sh, r, sz, &mut scratch);
        let d = sh.data_mut(pg);
        d[slot..slot + sz].copy_from_slice(&scratch);
        put2(d, cell_ptr, slot as u32);
        cell_ptr += 2;
        i += 1;
        if i >= i_end {
            break;
        }
        if b.ix_nx[k] <= i as i32 {
            k += 1;
            p_end = b.ap_end[k];
        }
    }
    false
}

/// `pageFreeArray`: free the space of those cells
/// `i_first..i_first+n_cell` that are on page `pg`.  Returns how many.
fn page_free_array(
    sh: &mut Shared,
    b: &CellArray,
    pg: PageId,
    i_first: usize,
    n_cell: usize,
) -> usize {
    let bts_flags = sh.bts_flags;
    let (m, d) = sh.page(pg);
    let p_end = m.bt.usable_size as usize;
    let p_start = m.hdr_offset as usize + 8 + m.child_ptr_size as usize;
    let mut n_ret = 0;
    let mut n_free = 0usize;
    let mut a_ofst = [0i32; 10];
    let mut a_after = [0i32; 10];
    for i in i_first..i_first + n_cell {
        let r = b.cells[i];
        if r.src == Src::Page(pg) && r.off >= p_start && r.off < p_end {
            let sz = i32::from(b.sz[i]);
            let i_ofst = i32::from(r.off as u16);
            let i_after = i_ofst + sz;
            let mut j = 0;
            while j < n_free {
                if a_ofst[j] == i_after {
                    a_ofst[j] = i_ofst;
                    break;
                } else if a_after[j] == i_ofst {
                    a_after[j] = i_after;
                    break;
                }
                j += 1;
            }
            if j >= n_free {
                if n_free >= a_ofst.len() {
                    for j in 0..n_free {
                        let _ = free_space(m, d, a_ofst[j], a_after[j] - a_ofst[j], bts_flags);
                    }
                    n_free = 0;
                }
                a_ofst[n_free] = i_ofst;
                a_after[n_free] = i_after;
                if i_after as usize > p_end {
                    return 0;
                }
                n_free += 1;
            }
            n_ret += 1;
        }
    }
    for j in 0..n_free {
        let _ = free_space(m, d, a_ofst[j], a_after[j] - a_ofst[j], bts_flags);
    }
    n_ret
}

/// `editPage`: change page `pg`, which held cells `i_old..` of `b`, to hold
/// cells `i_new..i_new+n_new`, moving as little as possible.
fn edit_page(
    sh: &mut Shared,
    bufs: &Bufs,
    b: &mut CellArray,
    pg: PageId,
    i_old: usize,
    i_new: usize,
    n_new: usize,
) -> Result<()> {
    let (hdr, cell_idx, n_cell0, ovfl_idx) = {
        let m = sh.mem(pg);
        let ovfl: Vec<u16> = m.ovfl.iter().map(|o| o.0).collect();
        (
            m.hdr_offset as usize,
            m.cell_offset as usize,
            m.n_cell as usize,
            ovfl,
        )
    };
    let p_begin = cell_idx + n_new * 2;
    let mut n_cell = n_cell0 as i64;
    let i_old_end = i_old + n_cell0 + ovfl_idx.len();
    let i_new_end = i_new + n_new;
    let ok = 'edit: {
        if i_old < i_new {
            let n_shift = page_free_array(sh, b, pg, i_old, i_new - i_old);
            if n_shift as i64 > n_cell {
                return Err(ErrorCode::CORRUPT);
            }
            let d = sh.data_mut(pg);
            let from = cell_idx + n_shift * 2;
            let len = (n_cell as usize * 2).min(d.len() - from);
            d.copy_within(from..from + len, cell_idx);
            n_cell -= n_shift as i64;
        }
        if i_new_end < i_old_end {
            let n_tail = page_free_array(sh, b, pg, i_new_end, i_old_end - i_new_end);
            n_cell -= n_tail as i64;
        }
        let mut p_data = get2(sh.data(pg), hdr + 5) as usize;
        if p_data < p_begin {
            break 'edit false;
        }
        if p_data > sh.params.page_size as usize {
            break 'edit false;
        }
        if i_new < i_old {
            let n_add = n_new.min(i_old - i_new);
            let d = sh.data_mut(pg);
            let n = n_cell as usize * 2;
            d.copy_within(cell_idx..cell_idx + n, cell_idx + n_add * 2);
            if page_insert_array(
                sh,
                bufs,
                b,
                pg,
                p_begin,
                &mut p_data,
                cell_idx,
                i_new,
                n_add,
            ) {
                break 'edit false;
            }
            n_cell += n_add as i64;
        }
        for &ai in &ovfl_idx {
            let i_cell = (i_old as i64 + i64::from(ai)) - i_new as i64;
            if i_cell >= 0 && (i_cell as usize) < n_new {
                let i_cell = i_cell as usize;
                let cp = cell_idx + i_cell * 2;
                if n_cell > i_cell as i64 {
                    let n = (n_cell as usize - i_cell) * 2;
                    sh.data_mut(pg).copy_within(cp..cp + n, cp + 2);
                }
                n_cell += 1;
                b.cached_cell_size(sh, bufs, i_cell + i_new);
                if page_insert_array(sh, bufs, b, pg, p_begin, &mut p_data, cp, i_cell + i_new, 1) {
                    break 'edit false;
                }
            }
        }
        let cp = cell_idx + n_cell as usize * 2;
        let rest = (n_new as i64 - n_cell).max(0) as usize;
        if page_insert_array(
            sh,
            bufs,
            b,
            pg,
            p_begin,
            &mut p_data,
            cp,
            i_new + n_cell as usize,
            rest,
        ) {
            break 'edit false;
        }
        let (m, d) = sh.page(pg);
        m.n_cell = n_new as u16;
        m.ovfl.clear();
        put2(d, hdr + 3, n_new as u32);
        put2(d, hdr + 5, p_data as u32);
        true
    };
    if ok {
        return Ok(());
    }
    // editpage_fail
    if n_new < 1 {
        return Err(ErrorCode::CORRUPT);
    }
    b.populate(sh, bufs, i_new, n_new);
    rebuild_page(sh, bufs, b, i_new, n_new, pg)
}

impl Shared {
    /// `zeroPage` on page `id`.
    pub(super) fn zero_page(&mut self, id: PageId, flags: u8) {
        let bts_flags = self.bts_flags;
        let (m, d) = self.page(id);
        m.zero(d, flags, bts_flags);
    }

    /// `btreeComputeFreeSpace` on page `id`.
    pub(super) fn compute_free_space(&mut self, id: PageId) -> Result<()> {
        let (m, d) = self.page(id);
        m.compute_free_space(d)
    }

    /// `copyNodeContent`: copy page `from` onto page `to` (used to move
    /// the root's content into a child and back).
    fn copy_node_content(&mut self, rc: &mut Result<()>, from: PageId, to: PageId) {
        if rc.is_err() {
            return;
        }
        let usable = self.params.usable_size as usize;
        let fm = self.mem(from).clone();
        let fd = self.data(from).to_vec();
        let i_from_hdr = fm.hdr_offset as usize;
        let to_pgno = self.mem(to).pgno;
        let i_to_hdr = if to_pgno == 1 { 100 } else { 0 };
        let i_data = get2(&fd, i_from_hdr + 5) as usize;
        let n = fm.cell_offset as usize + 2 * fm.n_cell as usize;
        {
            let d = self.data_mut(to);
            if i_data < usable {
                d[i_data..usable].copy_from_slice(&fd[i_data..usable]);
            }
            let n = n.min(d.len() - i_to_hdr).min(fd.len() - i_from_hdr);
            d[i_to_hdr..i_to_hdr + n].copy_from_slice(&fd[i_from_hdr..i_from_hdr + n]);
        }
        let r = {
            let (m, d) = self.page(to);
            m.is_init = false;
            m.hdr_offset = i_to_hdr as u8;
            m.init(d).and_then(|()| m.compute_free_space(d))
        };
        if let Err(e) = r {
            *rc = Err(e);
            return;
        }
        if self.auto_vacuum {
            *rc = self.set_child_ptrmaps(to);
        }
    }

    /// `balance_quick`: the fast path when a row is appended to the
    /// rightmost leaf of a table: put the new row alone on a new
    /// rightmost leaf.
    fn balance_quick(&mut self, parent: PageId, page: PageId) -> Result<()> {
        if self.mem(page).n_cell == 0 {
            return Err(ErrorCode::CORRUPT);
        }
        let (new, pgno_new) = self.allocate_btree_page(0, BTALLOC_ANY)?;
        let pm = self.mem(page).clone();
        let cell = pm.ovfl[0].1.clone();
        let sz_cell = pm.cell_size_ptr(&cell, 0);
        self.zero_page(new, PTF_INTKEY | PTF_LEAFDATA | PTF_LEAF);
        let bufs = Bufs {
            bufs: vec![cell.clone()],
            ..Bufs::default()
        };
        let mut b = CellArray::new(pm.clone(), 1);
        b.n_cell = 1;
        b.cells[0] = CellRef {
            src: Src::Buf(0),
            off: 0,
        };
        b.sz[0] = sz_cell;
        b.ap_end[0] = Some(Src::Page(page));
        b.ix_nx[0] = 2;
        if let Err(e) = rebuild_page(self, &bufs, &b, 0, 1, new) {
            self.release(new);
            return Err(e);
        }
        let usable = self.params.usable_size as i32;
        {
            let m = self.pager.extra_mut(new);
            m.n_free = usable - i32::from(m.cell_offset) - 2 - i32::from(sz_cell);
        }
        let mut rc = Ok(());
        if self.auto_vacuum {
            let ppgno = self.mem(parent).pgno;
            self.ptrmap_put(&mut rc, pgno_new, ptrmap::BTREE, ppgno);
            let nm = self.mem(new).clone();
            if sz_cell > nm.min_local {
                self.ptrmap_put_ovfl_ptr(&mut rc, &nm, &cell);
            }
        }
        // The divider: the rowid of the last cell left on the page.
        let d = self.data(page);
        let mut p = pm.find_cell(d, pm.n_cell as usize - 1);
        let stop = p + 9;
        loop {
            let x = rd(d, p);
            p += 1;
            if !(x & 0x80 != 0 && p < stop) {
                break;
            }
        }
        let stop = p + 9;
        let mut space = [0u8; 13];
        let mut out = 4;
        loop {
            let x = rd(d, p);
            space[out] = x;
            out += 1;
            p += 1;
            if !(x & 0x80 != 0 && p < stop) {
                break;
            }
        }
        if rc.is_ok() {
            let n = self.mem(parent).n_cell as usize;
            let page_pgno = pm.pgno;
            rc = self.insert_cell(parent, n, &space, out, page_pgno);
        }
        let ph = self.mem(parent).hdr_offset as usize;
        put4(self.data_mut(parent), ph + 8, pgno_new);
        self.release(new);
        rc
    }

    /// `balance_deeper`: the root overflowed: move its content into a new
    /// child and make the root an empty interior page above it.
    fn balance_deeper(&mut self, root: PageId) -> Result<PageId> {
        self.pager.write(root)?;
        let root_pgno = self.mem(root).pgno;
        let mut rc = Ok(());
        let mut child = None;
        let mut pgno_child = 0;
        match self.allocate_btree_page(root_pgno, BTALLOC_ANY) {
            Ok((c, p)) => {
                child = Some(c);
                pgno_child = p;
            }
            Err(e) => rc = Err(e),
        }
        if let Some(c) = child {
            self.copy_node_content(&mut rc, root, c);
        }
        if self.auto_vacuum {
            self.ptrmap_put(&mut rc, pgno_child, ptrmap::BTREE, root_pgno);
        }
        if let Err(e) = rc {
            if let Some(c) = child {
                self.release(c);
            }
            return Err(e);
        }
        let child = child.expect("child");
        let ovfl = std::mem::take(&mut self.pager.extra_mut(root).ovfl);
        self.pager.extra_mut(child).ovfl = ovfl;
        let flags = self.data(child)[0] & !PTF_LEAF;
        self.zero_page(root, flags);
        let rh = self.mem(root).hdr_offset as usize;
        put4(self.data_mut(root), rh + 8, pgno_child);
        Ok(child)
    }

    /// `balance_nonroot`: redistribute the cells of the child of `parent`
    /// at `i_parent_idx` and up to two of its siblings over as many pages
    /// as they need.
    #[allow(clippy::cognitive_complexity)]
    fn balance_nonroot(
        &mut self,
        parent: PageId,
        i_parent_idx: usize,
        is_root: bool,
        b_bulk: bool,
    ) -> Result<()> {
        let mut ap_old: [Option<PageId>; NB] = [None; NB];
        let mut ap_new: [Option<PageId>; NB + 2] = [None; NB + 2];
        let rc = self.balance_nonroot_inner(
            parent,
            i_parent_idx,
            is_root,
            b_bulk,
            &mut ap_old,
            &mut ap_new,
        );
        for p in ap_old.iter().chain(ap_new.iter()).flatten() {
            self.release(*p);
        }
        rc
    }

    // The loops index several parallel arrays, as C's do.
    #[allow(clippy::too_many_arguments, clippy::needless_range_loop)]
    fn balance_nonroot_inner(
        &mut self,
        parent: PageId,
        i_parent_idx: usize,
        is_root: bool,
        b_bulk: bool,
        ap_old: &mut [Option<PageId>; NB],
        ap_new: &mut [Option<PageId>; NB + 2],
    ) -> Result<()> {
        let bulk = usize::from(b_bulk);
        let usable = self.params.usable_size as usize;
        let ps = self.params.page_size as usize;
        let (space1, ovfl_space) = match self.balance_space.take() {
            Some((a, b)) if a.len() == ps * 2 && b.len() == ps => (a, b),
            _ => (vec![0u8; ps * 2], vec![0u8; ps]),
        };
        let mut bufs = Bufs {
            space1,
            ovfl_space,
            bufs: Vec::new(),
        };
        let mut ap_div = [CellRef {
            src: Src::Space1,
            off: 0,
        }; NB - 1];
        let mut cnt_new = [0i32; NB + 2];
        let mut cnt_old = [0i32; NB + 2];
        let mut sz_new = [0i32; NB + 2];
        let mut ab_done = [false; NB + 2];
        let mut a_pgno: [Pgno; NB + 2] = [0; NB + 2];
        let mut n_max_cells = 0usize;
        let mut rc: Result<()> = Ok(());

        let pm = self.mem(parent).clone();
        let mut i = pm.ovfl.len() + pm.n_cell as usize;
        let nx_div;
        if i < 2 {
            nx_div = 0;
        } else {
            nx_div = if i_parent_idx == 0 {
                0
            } else if i_parent_idx == i {
                i - 2 + bulk
            } else {
                i_parent_idx - 1
            };
            i = 2 - bulk;
        }
        let n_old = i + 1;
        let right_off = {
            let d = self.data(parent);
            if i + nx_div - pm.ovfl.len() == pm.n_cell as usize {
                pm.hdr_offset as usize + 8
            } else {
                pm.find_cell(d, i + nx_div - pm.ovfl.len())
            }
        };
        let mut pgno = get4(self.data(parent), right_off);
        loop {
            rc?;
            let old = self.get_and_init_page(pgno, 0)?;
            ap_old[i] = Some(old);
            if self.mem(old).n_free < 0 {
                self.compute_free_space(old)?;
            }
            n_max_cells += self.mem(old).n_cell as usize + 4;
            if i == 0 {
                break;
            }
            i -= 1;
            let pm = self.mem(parent).clone();
            if !pm.ovfl.is_empty() && i + nx_div == pm.ovfl[0].0 as usize {
                let cell = std::mem::take(&mut self.pager.extra_mut(parent).ovfl)
                    .remove(0)
                    .1;
                pgno = get4(&cell, 0);
                sz_new[i] = i32::from(pm.cell_size_ptr(&cell, 0));
                bufs.bufs.push(cell);
                ap_div[i] = CellRef {
                    src: Src::Buf(bufs.bufs.len() - 1),
                    off: 0,
                };
            } else {
                let idx = i + nx_div - pm.ovfl.len();
                let d = self.data(parent);
                let off = pm.find_cell(d, idx);
                pgno = get4(d, off);
                let sz = pm.cell_size_ptr(d, off);
                sz_new[i] = i32::from(sz);
                ap_div[i] = CellRef {
                    src: Src::Page(parent),
                    off,
                };
                if self.bts_flags & bts::FAST_SECURE != 0 && off + sz as usize <= usable {
                    let c = d[off..off + sz as usize].to_vec();
                    bufs.ovfl_space[off..off + sz as usize].copy_from_slice(&c);
                    ap_div[i] = CellRef {
                        src: Src::OvflSpace,
                        off,
                    };
                }
                let bts_flags = self.bts_flags;
                let (m, d) = self.page(parent);
                rc = drop_cell(m, d, idx, i32::from(sz), bts_flags);
            }
        }

        let n_max_cells = (n_max_cells + 3) & !3;
        let old0 = ap_old[0].expect("old page");
        let mut b = CellArray::new(self.mem(old0).clone(), n_max_cells);
        let leaf_correction: usize = if b.ref_m.leaf { 4 } else { 0 };
        let leaf_data = b.ref_m.int_key_leaf;
        let not_leaf_data = usize::from(!leaf_data);
        let mut i_space1 = 0usize;
        let page_byte0 = self.data(old0)[0];
        for i in 0..n_old {
            let old = ap_old[i].expect("old page");
            let om = self.mem(old).clone();
            if self.data(old)[0] != page_byte0 {
                return Err(ErrorCode::CORRUPT);
            }
            let mut limit = om.n_cell as usize;
            for s in &mut b.sz[b.n_cell..b.n_cell + limit + om.ovfl.len()] {
                *s = 0;
            }
            let mut pi_cell = om.cell_offset as usize;
            let d = self.data(old);
            if !om.ovfl.is_empty() {
                if limit < om.ovfl[0].0 as usize {
                    return Err(ErrorCode::CORRUPT);
                }
                limit = om.ovfl[0].0 as usize;
                for _ in 0..limit {
                    let off = (u32::from(om.mask_page) & get2(d, pi_cell)) as usize;
                    b.cells[b.n_cell] = CellRef {
                        src: Src::Page(old),
                        off,
                    };
                    pi_cell += 2;
                    b.n_cell += 1;
                }
                for (_, c) in &om.ovfl {
                    bufs.bufs.push(c.clone());
                    b.cells[b.n_cell] = CellRef {
                        src: Src::Buf(bufs.bufs.len() - 1),
                        off: 0,
                    };
                    b.n_cell += 1;
                }
            }
            let pi_end = om.cell_offset as usize + 2 * om.n_cell as usize;
            while pi_cell < pi_end {
                let off = (u32::from(om.mask_page) & get2(d, pi_cell)) as usize;
                b.cells[b.n_cell] = CellRef {
                    src: Src::Page(old),
                    off,
                };
                pi_cell += 2;
                b.n_cell += 1;
            }
            cnt_old[i] = b.n_cell as i32;
            if i < n_old - 1 && !leaf_data {
                let sz = sz_new[i] as usize;
                let n = b.n_cell;
                b.sz[n] = sz as u16;
                let temp = i_space1;
                i_space1 += sz;
                let div = bufs.copy(self, ap_div[i], sz);
                bufs.space1[temp..temp + sz].copy_from_slice(&div);
                b.cells[n] = CellRef {
                    src: Src::Space1,
                    off: temp + leaf_correction,
                };
                b.sz[n] -= leaf_correction as u16;
                if !om.leaf {
                    let child = self.data(old)[8..12].to_vec();
                    let o = temp + leaf_correction;
                    bufs.space1[o..o + 4].copy_from_slice(&child);
                } else {
                    while b.sz[n] < 4 {
                        bufs.space1[i_space1] = 0;
                        i_space1 += 1;
                        b.sz[n] += 1;
                    }
                }
                b.n_cell += 1;
            }
        }

        let usable_space = (usable - 12 + leaf_correction) as i32;
        let mut k = 0usize;
        for i in 0..n_old {
            let p = ap_old[i].expect("old page");
            b.ap_end[k] = Some(Src::Page(p));
            b.ix_nx[k] = cnt_old[i];
            if k > 0 && b.ix_nx[k] == b.ix_nx[k - 1] {
                k -= 1;
            }
            if !leaf_data {
                k += 1;
                b.ap_end[k] = Some(Src::Page(parent));
                b.ix_nx[k] = cnt_old[i] + 1;
            }
            let pmem = self.mem(p).clone();
            sz_new[i] = usable_space - pmem.n_free;
            for (_, c) in &pmem.ovfl {
                sz_new[i] += 2 + i32::from(pmem.cell_size_ptr(c, 0));
            }
            cnt_new[i] = cnt_old[i];
            k += 1;
        }

        let n_cell_all = b.n_cell as i32;
        let mut k = n_old;
        let mut i = 0;
        while i < k {
            while sz_new[i] > usable_space {
                if i + 1 >= k {
                    k = i + 2;
                    if k > NB + 2 {
                        return Err(ErrorCode::CORRUPT);
                    }
                    sz_new[k - 1] = 0;
                    cnt_new[k - 1] = n_cell_all;
                }
                let mut sz =
                    2 + i32::from(b.cached_cell_size(self, &bufs, (cnt_new[i] - 1) as usize));
                sz_new[i] -= sz;
                if !leaf_data {
                    sz = if cnt_new[i] < n_cell_all {
                        2 + i32::from(b.cached_cell_size(self, &bufs, cnt_new[i] as usize))
                    } else {
                        0
                    };
                }
                sz_new[i + 1] += sz;
                cnt_new[i] -= 1;
            }
            while cnt_new[i] < n_cell_all {
                let mut sz = 2 + i32::from(b.cached_cell_size(self, &bufs, cnt_new[i] as usize));
                if sz_new[i] + sz > usable_space {
                    break;
                }
                sz_new[i] += sz;
                cnt_new[i] += 1;
                if !leaf_data {
                    sz = if cnt_new[i] < n_cell_all {
                        2 + i32::from(b.cached_cell_size(self, &bufs, cnt_new[i] as usize))
                    } else {
                        0
                    };
                }
                sz_new[i + 1] -= sz;
            }
            if cnt_new[i] >= n_cell_all {
                k = i + 1;
            } else if cnt_new[i] <= if i > 0 { cnt_new[i - 1] } else { 0 } {
                return Err(ErrorCode::CORRUPT);
            }
            i += 1;
        }

        let mut i = k - 1;
        while i > 0 {
            let mut sz_right = sz_new[i];
            let mut sz_left = sz_new[i - 1];
            let mut r = cnt_new[i - 1] - 1;
            let mut d = r + 1 - i32::from(leaf_data);
            b.cached_cell_size(self, &bufs, d as usize);
            loop {
                let sz_r = i32::from(b.cached_cell_size(self, &bufs, r as usize));
                let sz_d = i32::from(b.sz[d as usize]);
                if sz_right != 0
                    && (b_bulk
                        || sz_right + sz_d + 2 > sz_left - (sz_r + if i == k - 1 { 0 } else { 2 }))
                {
                    break;
                }
                sz_right += sz_d + 2;
                sz_left -= sz_r + 2;
                cnt_new[i - 1] = r;
                r -= 1;
                d -= 1;
                if r < 0 {
                    break;
                }
            }
            sz_new[i] = sz_right;
            sz_new[i - 1] = sz_left;
            if cnt_new[i - 1] <= if i > 1 { cnt_new[i - 2] } else { 0 } {
                return Err(ErrorCode::CORRUPT);
            }
            i -= 1;
        }

        // Get the pages for the new siblings.
        let page_flags = page_byte0;
        let mut n_new = 0usize;
        for i in 0..k {
            if i < n_old {
                let p = ap_old[i].take().expect("old page");
                ap_new[i] = Some(p);
                let r = self.pager.write(p);
                n_new += 1;
                let want = 1 + i64::from(i as i64 == i_parent_idx as i64 - nx_div as i64);
                r?;
                if self.pager.page_ref_count(p) != want {
                    return Err(ErrorCode::CORRUPT);
                }
            } else {
                let (p, pg) =
                    self.allocate_btree_page(if b_bulk { 1 } else { pgno }, BTALLOC_ANY)?;
                pgno = pg;
                self.zero_page(p, page_flags);
                ap_new[i] = Some(p);
                n_new += 1;
                cnt_old[i] = n_cell_all;
                if self.auto_vacuum {
                    let mut rc = Ok(());
                    let ppg = self.mem(parent).pgno;
                    self.ptrmap_put(&mut rc, pg, ptrmap::BTREE, ppg);
                    rc?;
                }
            }
        }
        let newp = |i: usize| ap_new[i].expect("new page");
        for i in 0..n_new {
            a_pgno[i] = self.mem(newp(i)).pgno;
        }
        // Give the new pages ascending page numbers, in order.
        for i in 0..n_new.saturating_sub(1) {
            let mut ib = i;
            for j in i + 1..n_new {
                if self.mem(newp(j)).pgno < self.mem(newp(ib)).pgno {
                    ib = j;
                }
            }
            if ib != i {
                let (a, bb) = (newp(i), newp(ib));
                let pgno_a = self.mem(a).pgno;
                let pgno_b = self.mem(bb).pgno;
                let pgno_temp =
                    (pager::PENDING_BYTE / i64::from(self.params.page_size)) as Pgno + 1;
                let fg_a = self.pager.page_flags(a);
                let fg_b = self.pager.page_flags(bb);
                self.pager.rekey(a, pgno_temp, fg_b);
                self.pager.rekey(bb, pgno_a, fg_a);
                self.pager.rekey(a, pgno_b, fg_b);
                self.pager.extra_mut(a).pgno = pgno_b;
                self.pager.extra_mut(bb).pgno = pgno_a;
            }
        }

        let last_pgno = self.mem(newp(n_new - 1)).pgno;
        put4(self.data_mut(parent), right_off, last_pgno);
        if page_flags & PTF_LEAF == 0 && n_old != n_new {
            let src = if n_new > n_old {
                newp(n_old - 1)
            } else {
                ap_old[n_old - 1].expect("old page")
            };
            let x = self.data(src)[8..12].to_vec();
            self.data_mut(newp(n_new - 1))[8..12].copy_from_slice(&x);
        }

        if self.auto_vacuum {
            let mut p_old = newp(0);
            let mut p_new = newp(0);
            let om = self.mem(p_old);
            let mut cnt_old_next = om.n_cell as usize + om.ovfl.len();
            let mut i_new = 0usize;
            let mut i_old = 0usize;
            let mut rc = Ok(());
            for i in 0..b.n_cell {
                let r = b.cells[i];
                while i == cnt_old_next {
                    i_old += 1;
                    p_old = if i_old < n_new {
                        newp(i_old)
                    } else {
                        ap_old[i_old].expect("old page")
                    };
                    let om = self.mem(p_old);
                    cnt_old_next += om.n_cell as usize + om.ovfl.len() + not_leaf_data;
                }
                if i as i32 == cnt_new[i_new] {
                    i_new += 1;
                    p_new = newp(i_new);
                    if !leaf_data {
                        continue;
                    }
                }
                let within = r.src == Src::Page(p_old) && r.off < ps;
                if i_old >= n_new || self.mem(p_new).pgno != a_pgno[i_old] || !within {
                    let nm = self.mem(p_new).clone();
                    if leaf_correction == 0 {
                        let child = get4(bufs.cell(self, r), 0);
                        self.ptrmap_put(&mut rc, child, ptrmap::BTREE, nm.pgno);
                    }
                    if b.cached_cell_size(self, &bufs, i) > nm.min_local {
                        let cell = bufs.cell(self, r).to_vec();
                        self.ptrmap_put_ovfl_ptr(&mut rc, &nm, &cell);
                    }
                    rc?;
                }
            }
        }

        // Insert the new dividers into the parent.
        for i in 0..n_new - 1 {
            let p_new = newp(i);
            let nm = self.mem(p_new).clone();
            let mut j = cnt_new[i] as usize;
            let r = b.cells[j];
            let mut sz = b.sz[j] as usize + leaf_correction;
            let cell: Vec<u8>;
            let cell_ref: CellRef;
            if !nm.leaf {
                let x = bufs.copy(self, r, 4);
                self.data_mut(p_new)[8..12].copy_from_slice(&x);
                cell_ref = r;
                cell = bufs.copy(self, r, sz);
            } else if leaf_data {
                j -= 1;
                let info = nm.parse_cell(bufs.cell(self, b.cells[j]), 0);
                let mut c = vec![0u8; 13];
                sz = 4 + put_varint(&mut c[4..], info.n_key as u64);
                cell_ref = CellRef {
                    src: Src::OvflSpace,
                    off: 0,
                };
                cell = c;
            } else {
                // `pCell -= 4`: the four bytes before the cell become the
                // child pointer, which insertCell overwrites.
                cell_ref = CellRef {
                    src: r.src,
                    off: r.off.wrapping_sub(4),
                };
                let mut c = vec![0u8; 4];
                c.extend_from_slice(bufs.cell(self, r));
                if b.sz[j] == 4 {
                    let pm = self.mem(parent).clone();
                    sz = pm.cell_size_ptr(&c, 0) as usize;
                }
                c.resize(sz.max(4), 0);
                cell = c;
            }
            let kk = b.range_of(j);
            if cell_ref.off <= ps && b.straddles(self, &bufs, cell_ref, sz, b.ap_end[kk]) {
                return Err(ErrorCode::CORRUPT);
            }
            let idx = nx_div + i;
            self.insert_cell(parent, idx, &cell, sz, nm.pgno)?;
        }

        // Fill the new pages, in an order that never overwrites a cell
        // before it has been copied.
        let n_new_i = n_new as i32;
        for i in (1 - n_new_i)..n_new_i {
            let i_pg = i.unsigned_abs() as usize;
            if ab_done[i_pg] {
                continue;
            }
            if i >= 0 || cnt_old[i_pg - 1] >= cnt_new[i_pg - 1] {
                let (i_new, i_old, n_new_cell) = if i_pg == 0 {
                    (0usize, 0usize, cnt_new[0] as usize)
                } else {
                    let i_old = if i_pg < n_old {
                        cnt_old[i_pg - 1] as usize + not_leaf_data
                    } else {
                        b.n_cell
                    };
                    let i_new = cnt_new[i_pg - 1] as usize + not_leaf_data;
                    (i_new, i_old, (cnt_new[i_pg] as usize).wrapping_sub(i_new))
                };
                edit_page(self, &bufs, &mut b, newp(i_pg), i_old, i_new, n_new_cell)?;
                ab_done[i_pg] = true;
                self.pager.extra_mut(newp(i_pg)).n_free = usable_space - sz_new[i_pg];
            }
        }

        let parent_m = self.mem(parent).clone();
        let new0 = newp(0);
        if is_root
            && parent_m.n_cell == 0
            && i32::from(parent_m.hdr_offset) <= self.mem(new0).n_free
        {
            // The parent is the root and now empty: copy the single child
            // into it (the tree gets shallower).
            let r = {
                let (m, d) = self.page(new0);
                defragment_page(m, d, -1)
            };
            rc = r;
            self.copy_node_content(&mut rc, new0, parent);
            self.free_page(&mut rc, new0);
        } else if self.auto_vacuum && leaf_correction == 0 {
            for i in 0..n_new {
                let p = newp(i);
                let key = get4(self.data(p), 8);
                let pg = self.mem(p).pgno;
                self.ptrmap_put(&mut rc, key, ptrmap::BTREE, pg);
            }
        }
        for i in n_new..n_old {
            let p = ap_old[i].expect("old page");
            self.free_page(&mut rc, p);
        }
        self.balance_space = Some((bufs.space1, bufs.ovfl_space));
        rc
    }
}

impl Btree {
    /// `anotherValidCursor`
    fn another_valid_cursor(&self, cur: &BtCursor) -> Result<()> {
        for o in self.cursors.iter().flatten() {
            if o.e_state == VALID && o.page == cur.page {
                return Err(ErrorCode::CORRUPT);
            }
        }
        Ok(())
    }

    /// `balance`: rebalance the page `cur` points to, and its parents,
    /// until nothing is overfull or underfull.  `cur` is out of the
    /// cursor arena while this runs.
    pub(super) fn balance(&mut self, cur: &mut BtCursor) -> Result<()> {
        let mut rc = Ok(());
        loop {
            let page = cur.cur_page();
            if self.sh.mem(page).n_free < 0 && self.sh.compute_free_space(page).is_err() {
                break;
            }
            let m = self.sh.mem(page);
            let usable = self.sh.params.usable_size as i32;
            if m.ovfl.is_empty() && m.n_free * 3 <= usable * 2 {
                break;
            } else if cur.i_page == 0 {
                if !m.ovfl.is_empty() {
                    rc = self.another_valid_cursor(cur);
                    if rc.is_ok() {
                        match self.sh.balance_deeper(page) {
                            Ok(child) => {
                                cur.i_page = 1;
                                cur.ix = 0;
                                cur.ai_idx[0] = 0;
                                cur.ap_page[0] = Some(page);
                                cur.page = Some(child);
                            }
                            Err(e) => rc = Err(e),
                        }
                    }
                } else {
                    break;
                }
            } else if self.sh.pager.page_ref_count(page) > 1 {
                rc = Err(ErrorCode::CORRUPT);
            } else {
                let ip = cur.i_page as usize;
                let parent = cur.ap_page[ip - 1].expect("parent page");
                let i_idx = cur.ai_idx[ip - 1] as usize;
                rc = self.sh.pager.write(parent);
                if rc.is_ok() && self.sh.mem(parent).n_free < 0 {
                    rc = self.sh.compute_free_space(parent);
                }
                if rc.is_ok() {
                    let m = self.sh.mem(page);
                    let pm = self.sh.mem(parent);
                    if m.int_key_leaf
                        && m.ovfl.len() == 1
                        && m.ovfl[0].0 == m.n_cell
                        && pm.pgno != 1
                        && pm.n_cell as usize == i_idx
                    {
                        rc = self.sh.balance_quick(parent, page);
                    } else {
                        let bulk = cur.hints & 0x01 != 0;
                        rc = self.sh.balance_nonroot(parent, i_idx, ip == 1, bulk);
                    }
                }
                self.sh.pager.extra_mut(page).ovfl.clear();
                self.sh.release(page);
                cur.i_page -= 1;
                cur.page = cur.ap_page[cur.i_page as usize].take();
            }
            if rc.is_err() {
                break;
            }
        }
        rc
    }
}
