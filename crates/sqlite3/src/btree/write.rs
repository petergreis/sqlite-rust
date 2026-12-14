//! The b-tree write path, part 1: free space on a page, page allocation
//! and the freelist, the pointer map, building cells, and the public
//! operations (insert, delete, create/clear/drop table, commit,
//! savepoints, auto-vacuum).
//!
//! Balancing is in [`super::balance`].

use super::*;
use crate::bitvec::Bitvec;
use crate::util::varint::put_varint;

/// `BTALLOC_ANY`: allocate any free page.
pub(super) const BTALLOC_ANY: u8 = 0;
/// `BTALLOC_EXACT`: allocate exactly the page `nearby`.
pub(super) const BTALLOC_EXACT: u8 = 1;
/// `BTALLOC_LE`: allocate any free page `<= nearby`.
pub(super) const BTALLOC_LE: u8 = 2;

/// `BTREE_SAVEPOSITION`: insert/delete flag, keep the cursor near the row.
pub const SAVEPOSITION: u8 = 0x02;
/// `BTREE_AUXDELETE`: delete flag, not the primary delete.
pub const AUXDELETE: u8 = 0x04;
/// `BTREE_APPEND`: insert flag, the row is likely at the end.
pub const APPEND: u8 = 0x08;
/// `BTREE_PREFORMAT`: insert flag, the cell was built by
/// [`Btree::transfer_row`].
pub const PREFORMAT: u8 = 0x80;

/// `BtreePayload`: what [`Btree::insert`] stores.  Table b-trees use
/// `n_key` (the rowid), `data` and `n_zero` (zero bytes appended to the
/// data); index b-trees use `key` (the whole record) with `n_key` its
/// length.
#[derive(Debug, Clone, Copy, Default)]
pub struct BtreePayload<'a> {
    /// `pKey`: the record of an index entry.
    pub key: Option<&'a [u8]>,
    /// `nKey`: the rowid (table) or the length of `key` (index).
    pub n_key: i64,
    /// `pData`: the row's content (table).
    pub data: &'a [u8],
    /// `nZero`: extra zero bytes after `data`.
    pub n_zero: i32,
}

// ---------------------------------------------------------------------------
// Free space on a page (functions of the page alone)
// ---------------------------------------------------------------------------

/// `defragmentPage`: move all cells to the end of the page so the free
/// space is one block.  When there are at most `n_max_frag` fragmented
/// bytes and at most two free blocks, only the first free block is
/// squeezed out.
pub(super) fn defragment_page(m: &mut MemPage, d: &mut [u8], n_max_frag: i32) -> Result<()> {
    let hdr = m.hdr_offset as usize;
    let cell_offset = m.cell_offset as usize;
    let n_cell = m.n_cell as usize;
    let i_cell_first = cell_offset + 2 * n_cell;
    let usable = m.bt.usable_size as usize;
    let cbrk: usize;
    'quick: {
        if i32::from(d[hdr + 7]) <= n_max_frag {
            let i_free = get2(d, hdr + 1) as usize;
            if i_free > usable - 4 {
                return Err(ErrorCode::CORRUPT);
            }
            if i_free != 0 {
                let i_free2 = get2(d, i_free) as usize;
                if i_free2 > usable - 4 {
                    return Err(ErrorCode::CORRUPT);
                }
                if i_free2 == 0 || (d[i_free2] == 0 && d[i_free2 + 1] == 0) {
                    let mut sz2 = 0usize;
                    let mut sz = get2(d, i_free + 2) as usize;
                    let top = get2(d, hdr + 5) as usize;
                    if top >= i_free {
                        return Err(ErrorCode::CORRUPT);
                    }
                    if i_free2 != 0 {
                        if i_free + sz > i_free2 {
                            return Err(ErrorCode::CORRUPT);
                        }
                        sz2 = get2(d, i_free2 + 2) as usize;
                        if i_free2 + sz2 > usable {
                            return Err(ErrorCode::CORRUPT);
                        }
                        d.copy_within(i_free + sz..i_free2, i_free + sz + sz2);
                        sz += sz2;
                    } else if i_free + sz > usable {
                        return Err(ErrorCode::CORRUPT);
                    }
                    let c = top + sz;
                    d.copy_within(top..i_free, c);
                    let mut a = cell_offset;
                    while a < i_cell_first {
                        let pc = get2(d, a) as usize;
                        if pc < i_free {
                            put2(d, a, (pc + sz) as u32);
                        } else if pc < i_free2 {
                            put2(d, a, (pc + sz2) as u32);
                        }
                        a += 2;
                    }
                    cbrk = c;
                    break 'quick;
                }
            }
        }
        let mut c = usable;
        let i_cell_last = usable - 4;
        let i_cell_start = get2(d, hdr + 5) as usize;
        if n_cell > 0 {
            let temp = d[..usable].to_vec();
            for i in 0..n_cell {
                let a = cell_offset + i * 2;
                let pc = get2(d, a) as usize;
                if pc > i_cell_last {
                    return Err(ErrorCode::CORRUPT);
                }
                let size = m.cell_size_ptr(&temp, pc) as usize;
                if size > c || c - size < i_cell_start || pc + size > usable {
                    return Err(ErrorCode::CORRUPT);
                }
                c -= size;
                put2(d, a, c as u32);
                d[c..c + size].copy_from_slice(&temp[pc..pc + size]);
            }
        }
        d[hdr + 7] = 0;
        cbrk = c;
    }
    if i64::from(d[hdr + 7]) + cbrk as i64 - i_cell_first as i64 != i64::from(m.n_free) {
        return Err(ErrorCode::CORRUPT);
    }
    put2(d, hdr + 5, cbrk as u32);
    d[hdr + 1] = 0;
    d[hdr + 2] = 0;
    d[i_cell_first..cbrk].fill(0);
    Ok(())
}

/// `pageFindSlot`: find a free block of at least `n_byte` bytes and take
/// them from it.  `Ok(None)` if there is none.
pub(super) fn page_find_slot(m: &MemPage, d: &mut [u8], n_byte: i32) -> Result<Option<usize>> {
    let hdr = m.hdr_offset as usize;
    let mut i_addr = hdr + 1;
    let mut pc = get2(d, i_addr) as i32;
    let max_pc = m.bt.usable_size as i32 - n_byte;
    while pc <= max_pc {
        let size = get2(d, pc as usize + 2) as i32;
        let x = size - n_byte;
        if x >= 0 {
            if x < 4 {
                if d[hdr + 7] > 57 {
                    return Ok(None);
                }
                d.copy_within(pc as usize..pc as usize + 2, i_addr);
                d[hdr + 7] = d[hdr + 7].wrapping_add(x as u8);
                return Ok(Some(pc as usize));
            } else if x + pc > max_pc {
                return Err(ErrorCode::CORRUPT);
            } else {
                put2(d, pc as usize + 2, x as u32);
            }
            return Ok(Some((pc + x) as usize));
        }
        i_addr = pc as usize;
        pc = get2(d, pc as usize) as i32;
        if pc <= i_addr as i32 {
            if pc != 0 {
                return Err(ErrorCode::CORRUPT);
            }
            return Ok(None);
        }
    }
    if pc > max_pc + n_byte - 4 {
        return Err(ErrorCode::CORRUPT);
    }
    Ok(None)
}

/// `allocateSpace`: room for `n_byte` bytes of cell content; returns its
/// offset.  The caller has checked that `n_free` is enough.
pub(super) fn allocate_space(m: &mut MemPage, d: &mut [u8], n_byte: i32) -> Result<usize> {
    let hdr = m.hdr_offset as usize;
    let gap = i32::from(m.cell_offset) + 2 * i32::from(m.n_cell);
    let mut top = get2(d, hdr + 5) as i32;
    if gap > top {
        if top == 0 && m.bt.usable_size == 65536 {
            top = 65536;
        } else {
            return Err(ErrorCode::CORRUPT);
        }
    } else if top > m.bt.usable_size as i32 {
        return Err(ErrorCode::CORRUPT);
    }
    if (d[hdr + 2] != 0 || d[hdr + 1] != 0) && gap + 2 <= top {
        if let Some(g2) = page_find_slot(m, d, n_byte)? {
            if g2 as i32 <= gap {
                return Err(ErrorCode::CORRUPT);
            }
            return Ok(g2);
        }
    }
    if gap + 2 + n_byte > top {
        defragment_page(m, d, 4.min(m.n_free - (2 + n_byte)))?;
        top = get2_not_zero(d, hdr + 5) as i32;
    }
    top -= n_byte;
    put2(d, hdr + 5, top as u32);
    Ok(top as usize)
}

/// `freeSpace`: return `size` bytes at `start` to the page's free list,
/// merging with neighbouring free blocks.
pub(super) fn free_space(
    m: &mut MemPage,
    d: &mut [u8],
    start: i32,
    size: i32,
    bts_flags: u16,
) -> Result<()> {
    let hdr = m.hdr_offset as usize;
    let usable = m.bt.usable_size as i32;
    let mut i_start = start;
    let mut i_size = size;
    let orig = size;
    let mut i_end = i_start + i_size;
    let mut i_ptr = hdr as i32 + 1;
    let mut i_free_blk: i32;
    let mut n_frag: i32 = 0;
    if d[i_ptr as usize + 1] == 0 && d[i_ptr as usize] == 0 {
        i_free_blk = 0;
    } else {
        loop {
            i_free_blk = get2(d, i_ptr as usize) as i32;
            if i_free_blk >= i_start {
                break;
            }
            if i_free_blk <= i_ptr {
                if i_free_blk == 0 {
                    break;
                }
                return Err(ErrorCode::CORRUPT);
            }
            i_ptr = i_free_blk;
        }
        if i_free_blk > usable - 4 {
            return Err(ErrorCode::CORRUPT);
        }
        if i_free_blk != 0 && i_end + 3 >= i_free_blk {
            n_frag = i_free_blk - i_end;
            if i_end > i_free_blk {
                return Err(ErrorCode::CORRUPT);
            }
            i_end = i_free_blk + get2(d, i_free_blk as usize + 2) as i32;
            if i_end > usable {
                return Err(ErrorCode::CORRUPT);
            }
            i_size = i_end - i_start;
            i_free_blk = get2(d, i_free_blk as usize) as i32;
        }
        if i_ptr > hdr as i32 + 1 {
            let i_ptr_end = i_ptr + get2(d, i_ptr as usize + 2) as i32;
            if i_ptr_end + 3 >= i_start {
                if i_ptr_end > i_start {
                    return Err(ErrorCode::CORRUPT);
                }
                n_frag += i_start - i_ptr_end;
                i_size = i_end - i_ptr;
                i_start = i_ptr;
            }
        }
        if n_frag > i32::from(d[hdr + 7]) {
            return Err(ErrorCode::CORRUPT);
        }
        d[hdr + 7] -= n_frag as u8;
    }
    let x = get2(d, hdr + 5) as i32;
    if bts_flags & bts::FAST_SECURE != 0 {
        d[i_start as usize..(i_start + i_size) as usize].fill(0);
    }
    if i_start <= x {
        if i_start < x {
            return Err(ErrorCode::CORRUPT);
        }
        if i_ptr != hdr as i32 + 1 {
            return Err(ErrorCode::CORRUPT);
        }
        put2(d, hdr + 1, i_free_blk as u32);
        put2(d, hdr + 5, i_end as u32);
    } else {
        put2(d, i_ptr as usize, i_start as u32);
        put2(d, i_start as usize, i_free_blk as u32);
        put2(d, i_start as usize + 2, i_size as u16 as u32);
    }
    m.n_free += orig;
    Ok(())
}

/// `dropCell`: remove cell `idx` (of size `sz`) from the page.
pub(super) fn drop_cell(
    m: &mut MemPage,
    d: &mut [u8],
    idx: usize,
    sz: i32,
    bts_flags: u16,
) -> Result<()> {
    let ptr = m.cell_offset as usize + 2 * idx;
    let pc = get2(d, ptr) as i32;
    let hdr = m.hdr_offset as usize;
    if pc + sz > m.bt.usable_size as i32 {
        return Err(ErrorCode::CORRUPT);
    }
    free_space(m, d, pc, sz, bts_flags)?;
    m.n_cell -= 1;
    if m.n_cell == 0 {
        d[hdr + 1..hdr + 5].fill(0);
        d[hdr + 7] = 0;
        put2(d, hdr + 5, m.bt.usable_size);
        m.n_free =
            m.bt.usable_size as i32 - i32::from(m.hdr_offset) - i32::from(m.child_ptr_size) - 8;
    } else {
        let n = 2 * (m.n_cell as usize - idx);
        d.copy_within(ptr + 2..ptr + 2 + n, ptr);
        put2(d, hdr + 3, u32::from(m.n_cell));
        m.n_free += 2;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Pages, the freelist and the pointer map
// ---------------------------------------------------------------------------

impl Shared {
    /// A page's header and content, for changing.
    pub(super) fn page(&mut self, id: PageId) -> (&mut MemPage, &mut [u8]) {
        let ps = self.params.page_size as usize;
        let Page { data, extra, .. } = self.pager.page_mut(id);
        (extra, &mut data[..ps])
    }

    /// The content of a page, for changing (the page must be writable).
    pub(super) fn data_mut(&mut self, id: PageId) -> &mut [u8] {
        self.page(id).1
    }

    /// `btreeGetUnusedPage`
    pub(super) fn get_unused_page(&mut self, pgno: Pgno, flags: u32) -> Result<PageId> {
        let id = self.get_page(pgno, flags)?;
        if self.pager.page_ref_count(id) > 1 {
            self.release(id);
            return Err(ErrorCode::CORRUPT);
        }
        self.pager.extra_mut(id).is_init = false;
        Ok(id)
    }

    /// `btreePageLookup`
    pub(super) fn page_lookup(&mut self, pgno: Pgno) -> Option<PageId> {
        let id = self.pager.lookup(pgno)?;
        self.page_from_db_page(id, pgno);
        Some(id)
    }

    /// `btreeSetHasContent`
    fn set_has_content(&mut self, pgno: Pgno) {
        let n = self.n_page;
        let bv = self.has_content.get_or_insert_with(|| Bitvec::new(n));
        if pgno <= bv.size() {
            bv.set(pgno);
        }
    }

    /// `btreeGetHasContent`
    fn get_has_content(&self, pgno: Pgno) -> bool {
        self.has_content
            .as_ref()
            .is_some_and(|p| pgno > p.size() || p.test(pgno))
    }

    /// `ptrmapPut`: record in the pointer map that page `key` is of type
    /// `e_type` with parent `parent`.  Does nothing if `rc` is already an
    /// error.
    pub(super) fn ptrmap_put(&mut self, rc: &mut Result<()>, key: Pgno, e_type: u8, parent: Pgno) {
        if rc.is_err() {
            return;
        }
        if key == 0 {
            *rc = Err(ErrorCode::CORRUPT);
            return;
        }
        let i_ptrmap = self.ptrmap_pageno(key);
        let id = match self.pager.get(i_ptrmap, 0) {
            Ok(id) => id,
            Err(e) => {
                *rc = Err(e);
                return;
            }
        };
        if self.pager.extra(id).is_init {
            *rc = Err(ErrorCode::CORRUPT);
        } else {
            let offset = 5 * (i64::from(key) - i64::from(i_ptrmap) - 1);
            if offset < 0 {
                *rc = Err(ErrorCode::CORRUPT);
            } else {
                let off = offset as usize;
                let d = self.pager.data(id);
                if rd(d, off) != e_type || get4(d, off + 1) != parent {
                    *rc = self.pager.write(id);
                    if rc.is_ok() {
                        let d = self.data_mut(id);
                        d[off] = e_type;
                        put4(d, off + 1, parent);
                    }
                }
            }
        }
        self.pager.unref(id);
    }

    /// `ptrmapPutOvflPtr`: if `cell` (parsed as a cell of `m`) spills to
    /// overflow pages, record its first overflow page in the pointer map.
    /// `cell` runs from the cell to the end of the buffer holding it.
    pub(super) fn ptrmap_put_ovfl_ptr(&mut self, rc: &mut Result<()>, m: &MemPage, cell: &[u8]) {
        if rc.is_err() {
            return;
        }
        let info = m.parse_cell(cell, 0);
        if u32::from(info.n_local) < info.n_payload {
            if info.n_local as usize > cell.len() {
                *rc = Err(ErrorCode::CORRUPT);
                return;
            }
            let ovfl = get4(cell, (info.n_size as usize).wrapping_sub(4));
            self.ptrmap_put(rc, ovfl, ptrmap::OVERFLOW1, m.pgno);
        }
    }

    /// `ptrmapPutOvflPtr` for cell `i` of page `id`.
    pub(super) fn ptrmap_put_ovfl_ptr_cell(&mut self, rc: &mut Result<()>, id: PageId, i: usize) {
        if rc.is_err() {
            return;
        }
        let m = self.mem(id).clone();
        let d = self.data(id);
        let c = m.find_cell(d, i);
        let cell = d[c.min(d.len())..].to_vec();
        self.ptrmap_put_ovfl_ptr(rc, &m, &cell);
    }

    /// `getOverflowPage`: the page after overflow page `ovfl`, and the
    /// page itself if `want_page` (it is not fetched when the pointer
    /// map gives the answer).
    pub(super) fn get_overflow_page(
        &mut self,
        ovfl: Pgno,
        want_page: bool,
    ) -> Result<(Option<PageId>, Pgno)> {
        if self.auto_vacuum {
            let mut guess = ovfl + 1;
            while self.ptrmap_pageno(guess) == guess || guess == self.pending_byte_page() {
                guess += 1;
            }
            if guess <= self.n_page {
                let (e, pg) = self.ptrmap_get(guess)?;
                if e == ptrmap::OVERFLOW2 && pg == ovfl {
                    return Ok((None, guess));
                }
            }
        }
        let flags = if want_page { 0 } else { pager::GET_READONLY };
        let id = self.get_page(ovfl, flags)?;
        let next = get4(self.pager.data(id), 0);
        if want_page {
            Ok((Some(id), next))
        } else {
            self.release(id);
            Ok((None, next))
        }
    }

    /// `allocateBtreePage`: a new page for the b-tree, from the freelist
    /// if it has one (`nearby` and `e_mode` say which) or else from the
    /// end of the file.  The page is returned writable.
    pub(super) fn allocate_btree_page(
        &mut self,
        nearby: Pgno,
        e_mode: u8,
    ) -> Result<(PageId, Pgno)> {
        let p1 = self.page1.expect("page 1");
        let mx_page = self.n_page;
        let n = get4(self.data(p1), 36);
        if n >= mx_page {
            return Err(ErrorCode::CORRUPT);
        }
        if n > 0 {
            let mut search_list = false;
            if e_mode == BTALLOC_EXACT {
                if nearby <= mx_page {
                    let (e, _) = self.ptrmap_get(nearby)?;
                    if e == ptrmap::FREEPAGE {
                        search_list = true;
                    }
                }
            } else if e_mode == BTALLOC_LE {
                search_list = true;
            }
            self.pager.write(p1)?;
            put4(self.data_mut(p1), 36, n - 1);
            let mut trunk = None;
            let mut prev = None;
            let mut out = None;
            let rc = self.allocate_from_freelist(
                n,
                nearby,
                e_mode,
                search_list,
                &mut trunk,
                &mut prev,
                &mut out,
            );
            if let Some(t) = trunk {
                self.release(t);
            }
            if let Some(p) = prev {
                self.release(p);
            }
            rc?;
            Ok(out.expect("allocated page"))
        } else {
            let no_content = if !self.do_truncate {
                pager::GET_NOCONTENT
            } else {
                0
            };
            self.pager.write(p1)?;
            self.n_page += 1;
            if self.n_page == self.pending_byte_page() {
                self.n_page += 1;
            }
            if self.auto_vacuum && self.ptrmap_pageno(self.n_page) == self.n_page {
                let pg = self.get_unused_page(self.n_page, no_content)?;
                let r = self.pager.write(pg);
                self.release(pg);
                r?;
                self.n_page += 1;
                if self.n_page == self.pending_byte_page() {
                    self.n_page += 1;
                }
            }
            let n_page = self.n_page;
            put4(self.data_mut(p1), 28, n_page);
            let pg = self.get_unused_page(n_page, no_content)?;
            if let Err(e) = self.pager.write(pg) {
                self.release(pg);
                return Err(e);
            }
            Ok((pg, n_page))
        }
    }

    /// The freelist search of `allocateBtreePage`.  `trunk` and `prev`
    /// are released by the caller (C's `end_allocate_page`).
    #[allow(clippy::too_many_arguments)]
    fn allocate_from_freelist(
        &mut self,
        n: u32,
        nearby: Pgno,
        e_mode: u8,
        mut search_list: bool,
        trunk: &mut Option<PageId>,
        prev: &mut Option<PageId>,
        out: &mut Option<(PageId, Pgno)>,
    ) -> Result<()> {
        let p1 = self.page1.expect("page 1");
        let mx_page = self.n_page;
        let usable = self.params.usable_size;
        let mut n_search: u32 = 0;
        loop {
            *prev = trunk.take();
            let i_trunk = match *prev {
                Some(pt) => get4(self.data(pt), 0),
                None => get4(self.data(p1), 32),
            };
            let s = n_search;
            n_search += 1;
            let t = if i_trunk > mx_page || s > n {
                return Err(ErrorCode::CORRUPT);
            } else {
                self.get_unused_page(i_trunk, 0)?
            };
            *trunk = Some(t);
            let k = get4(self.data(t), 4);
            if k == 0 && !search_list {
                self.pager.write(t)?;
                let mut x = [0u8; 4];
                x.copy_from_slice(&self.data(t)[0..4]);
                self.data_mut(p1)[32..36].copy_from_slice(&x);
                *out = Some((t, i_trunk));
                *trunk = None;
            } else if k > usable / 4 - 2 {
                return Err(ErrorCode::CORRUPT);
            } else if search_list
                && (nearby == i_trunk || (i_trunk < nearby && e_mode == BTALLOC_LE))
            {
                search_list = false;
                self.pager.write(t)?;
                let mut x = [0u8; 4];
                x.copy_from_slice(&self.data(t)[0..4]);
                if k == 0 {
                    match *prev {
                        None => self.data_mut(p1)[32..36].copy_from_slice(&x),
                        Some(pt) => {
                            self.pager.write(pt)?;
                            self.data_mut(pt)[0..4].copy_from_slice(&x);
                        }
                    }
                } else {
                    let i_new_trunk = get4(self.data(t), 8);
                    if i_new_trunk > mx_page {
                        return Err(ErrorCode::CORRUPT);
                    }
                    let nt = self.get_unused_page(i_new_trunk, 0)?;
                    if let Err(e) = self.pager.write(nt) {
                        self.release(nt);
                        return Err(e);
                    }
                    let list = self.data(t)[12..12 + (k as usize - 1) * 4].to_vec();
                    let d = self.data_mut(nt);
                    d[0..4].copy_from_slice(&x);
                    put4(d, 4, k - 1);
                    d[8..8 + list.len()].copy_from_slice(&list);
                    self.release(nt);
                    match *prev {
                        None => put4(self.data_mut(p1), 32, i_new_trunk),
                        Some(pt) => {
                            self.pager.write(pt)?;
                            put4(self.data_mut(pt), 0, i_new_trunk);
                        }
                    }
                }
                *out = Some((t, i_trunk));
                *trunk = None;
            } else if k > 0 {
                let d = self.data(t);
                let mut closest: u32 = 0;
                if nearby > 0 {
                    if e_mode == BTALLOC_LE {
                        for i in 0..k {
                            if get4(d, 8 + i as usize * 4) <= nearby {
                                closest = i;
                                break;
                            }
                        }
                    } else {
                        let abs = |v: u32| -> i32 {
                            let x = v as i32;
                            if x == i32::MIN {
                                i32::MAX
                            } else {
                                x.abs()
                            }
                        };
                        let mut dist = abs(get4(d, 8).wrapping_sub(nearby));
                        for i in 1..k {
                            let d2 = abs(get4(d, 8 + i as usize * 4).wrapping_sub(nearby));
                            if d2 < dist {
                                closest = i;
                                dist = d2;
                            }
                        }
                    }
                }
                let i_page = get4(d, 8 + closest as usize * 4);
                if i_page > mx_page || i_page < 2 {
                    return Err(ErrorCode::CORRUPT);
                }
                if !search_list || (i_page == nearby || (i_page < nearby && e_mode == BTALLOC_LE)) {
                    self.pager.write(t)?;
                    let d = self.data_mut(t);
                    if closest < k - 1 {
                        let src = 4 + k as usize * 4;
                        d.copy_within(src..src + 4, 8 + closest as usize * 4);
                    }
                    put4(d, 4, k - 1);
                    let no_content = if !self.get_has_content(i_page) {
                        pager::GET_NOCONTENT
                    } else {
                        0
                    };
                    let pg = self.get_unused_page(i_page, no_content)?;
                    if let Err(e) = self.pager.write(pg) {
                        self.release(pg);
                        return Err(e);
                    }
                    *out = Some((pg, i_page));
                    search_list = false;
                }
            }
            if let Some(p) = prev.take() {
                self.release(p);
            }
            if !search_list {
                return Ok(());
            }
        }
    }

    /// `freePage2`: put page `i_page` (whose handle is `mem_page`, if the
    /// caller holds it) on the freelist.
    pub(super) fn free_page2(&mut self, mem_page: Option<PageId>, i_page: Pgno) -> Result<()> {
        if i_page < 2 || i_page > self.n_page {
            return Err(ErrorCode::CORRUPT);
        }
        let mut page = match mem_page {
            Some(id) => {
                self.pager.add_ref(id);
                Some(id)
            }
            None => self.page_lookup(i_page),
        };
        let mut trunk = None;
        let rc = self.free_page2_inner(&mut page, &mut trunk, i_page);
        if let Some(p) = page {
            self.pager.extra_mut(p).is_init = false;
            self.release(p);
        }
        if let Some(t) = trunk {
            self.release(t);
        }
        rc
    }

    fn free_page2_inner(
        &mut self,
        page: &mut Option<PageId>,
        trunk: &mut Option<PageId>,
        i_page: Pgno,
    ) -> Result<()> {
        let p1 = self.page1.expect("page 1");
        self.pager.write(p1)?;
        let n_free = get4(self.data(p1), 36);
        put4(self.data_mut(p1), 36, n_free + 1);
        if self.bts_flags & bts::SECURE_DELETE != 0 {
            if page.is_none() {
                *page = Some(self.get_page(i_page, 0)?);
            }
            let p = page.expect("page");
            self.pager.write(p)?;
            self.data_mut(p).fill(0);
        }
        if self.auto_vacuum {
            let mut rc = Ok(());
            self.ptrmap_put(&mut rc, i_page, ptrmap::FREEPAGE, 0);
            rc?;
        }
        let mut i_trunk = 0;
        if n_free != 0 {
            i_trunk = get4(self.data(p1), 32);
            if i_trunk > self.n_page {
                return Err(ErrorCode::CORRUPT);
            }
            let t = self.get_page(i_trunk, 0)?;
            *trunk = Some(t);
            let n_leaf = get4(self.data(t), 4);
            let usable = self.params.usable_size;
            if n_leaf > usable / 4 - 2 {
                return Err(ErrorCode::CORRUPT);
            }
            if n_leaf < usable / 4 - 8 {
                self.pager.write(t)?;
                let d = self.data_mut(t);
                put4(d, 4, n_leaf + 1);
                put4(d, 8 + n_leaf as usize * 4, i_page);
                if let Some(p) = *page {
                    if self.bts_flags & bts::SECURE_DELETE == 0 {
                        self.pager.dont_write(p);
                    }
                }
                self.set_has_content(i_page);
                return Ok(());
            }
        }
        if page.is_none() {
            *page = Some(self.get_page(i_page, 0)?);
        }
        let p = page.expect("page");
        self.pager.write(p)?;
        let d = self.data_mut(p);
        put4(d, 0, i_trunk);
        put4(d, 4, 0);
        put4(self.data_mut(p1), 32, i_page);
        Ok(())
    }

    /// `freePage`
    pub(super) fn free_page(&mut self, rc: &mut Result<()>, id: PageId) {
        if rc.is_ok() {
            let pgno = self.mem(id).pgno;
            *rc = self.free_page2(Some(id), pgno);
        }
    }

    /// `clearCellOverflow`: free the overflow pages of the cell at offset
    /// `cell` of page `id`.
    pub(super) fn clear_cell_overflow(
        &mut self,
        id: PageId,
        cell: usize,
        info: &CellInfo,
    ) -> Result<()> {
        if cell + info.n_size as usize > self.params.page_size as usize {
            return Err(ErrorCode::CORRUPT);
        }
        let mut ovfl = get4(self.data(id), cell + info.n_size as usize - 4);
        let ovfl_size = self.params.usable_size - 4;
        let mut n_ovfl = (info
            .n_payload
            .wrapping_sub(u32::from(info.n_local))
            .wrapping_add(ovfl_size)
            .wrapping_sub(1))
            / ovfl_size;
        while n_ovfl > 0 {
            n_ovfl -= 1;
            if ovfl < 2 || ovfl > self.n_page {
                return Err(ErrorCode::CORRUPT);
            }
            let mut next = 0;
            let mut p = None;
            if n_ovfl != 0 {
                let (pg, nx) = self.get_overflow_page(ovfl, true)?;
                p = pg;
                next = nx;
            }
            if p.is_none() {
                p = self.page_lookup(ovfl);
            }
            let rc = match p {
                Some(pg) if self.pager.page_ref_count(pg) != 1 => Err(ErrorCode::CORRUPT),
                _ => self.free_page2(p, ovfl),
            };
            if let Some(pg) = p {
                self.pager.unref(pg);
            }
            rc?;
            ovfl = next;
        }
        Ok(())
    }

    /// `BTREE_CLEAR_CELL`: parse the cell at `cell` and free its overflow
    /// chain.
    pub(super) fn clear_cell(&mut self, id: PageId, cell: usize) -> Result<CellInfo> {
        let info = self.mem(id).parse_cell(self.data(id), cell);
        if u32::from(info.n_local) != info.n_payload {
            self.clear_cell_overflow(id, cell, &info)?;
        }
        Ok(info)
    }

    /// `fillInCell`: build in `cell` the cell for `x` on page `id`,
    /// writing any overflow pages.  Returns the cell's size.
    pub(super) fn fill_in_cell(
        &mut self,
        id: PageId,
        cell: &mut [u8],
        x: &BtreePayload<'_>,
    ) -> Result<usize> {
        let m = self.mem(id).clone();
        let mut n_header = m.child_ptr_size as usize;
        let mut n_payload: i64;
        let src: &[u8];
        let mut n_src: i64;
        if m.int_key {
            n_payload = x.data.len() as i64 + i64::from(x.n_zero);
            src = x.data;
            n_src = x.data.len() as i64;
            n_header += put_varint(&mut cell[n_header..], n_payload as u32 as u64);
            n_header += put_varint(&mut cell[n_header..], x.n_key as u64);
        } else {
            n_payload = x.n_key;
            n_src = x.n_key;
            src = x.key.unwrap_or(&[]);
            n_header += put_varint(&mut cell[n_header..], n_payload as u32 as u64);
        }
        if n_payload <= i64::from(m.max_local) {
            let mut n = n_header + n_payload as usize;
            if n < 4 {
                n = 4;
                cell[n_header + n_payload as usize] = 0;
            }
            let ns = n_src as usize;
            cell[n_header..n_header + ns].copy_from_slice(&src[..ns]);
            cell[n_header + ns..n_header + n_payload as usize].fill(0);
            return Ok(n);
        }
        let mn = i64::from(m.min_local);
        let mut n = mn + (n_payload - mn) % (i64::from(self.params.usable_size) - 4);
        if n > i64::from(m.max_local) {
            n = mn;
        }
        let mut space_left = n;
        let size = n as usize + n_header + 4;

        /// Where the next bytes go: into `cell` or into an overflow page.
        #[derive(Clone, Copy)]
        enum Loc {
            Cell(usize),
            Page(PageId, usize),
        }
        let mut prior = Loc::Cell(n_header + n as usize);
        let mut dest = Loc::Cell(n_header);
        let mut to_release: Option<PageId> = None;
        let mut pgno_ovfl: Pgno = 0;
        let mut src_pos = 0usize;
        loop {
            let mut n = n_payload.min(space_left);
            {
                let out: &mut [u8] = match dest {
                    Loc::Cell(o) => &mut cell[o..o + n as usize],
                    Loc::Page(p, o) => &mut self.data_mut(p)[o..o + n as usize],
                };
                if n_src >= n {
                    out.copy_from_slice(&src[src_pos..src_pos + n as usize]);
                } else if n_src > 0 {
                    n = n_src;
                    out[..n as usize].copy_from_slice(&src[src_pos..src_pos + n as usize]);
                } else {
                    out.fill(0);
                }
            }
            n_payload -= n;
            if n_payload <= 0 {
                break;
            }
            dest = match dest {
                Loc::Cell(o) => Loc::Cell(o + n as usize),
                Loc::Page(p, o) => Loc::Page(p, o + n as usize),
            };
            src_pos += n.max(0) as usize;
            n_src -= n;
            space_left -= n;
            if space_left == 0 {
                let pgno_ptrmap = pgno_ovfl;
                if self.auto_vacuum {
                    loop {
                        pgno_ovfl += 1;
                        if !(self.ptrmap_pageno(pgno_ovfl) == pgno_ovfl
                            || pgno_ovfl == self.pending_byte_page())
                        {
                            break;
                        }
                    }
                }
                let (ovfl_page, new_pgno) = match self.allocate_btree_page(pgno_ovfl, BTALLOC_ANY) {
                    Ok(x) => x,
                    Err(e) => {
                        if let Some(r) = to_release {
                            self.release(r);
                        }
                        return Err(e);
                    }
                };
                pgno_ovfl = new_pgno;
                if self.auto_vacuum {
                    let mut rc = Ok(());
                    let t = if pgno_ptrmap != 0 {
                        ptrmap::OVERFLOW2
                    } else {
                        ptrmap::OVERFLOW1
                    };
                    self.ptrmap_put(&mut rc, pgno_ovfl, t, pgno_ptrmap);
                    if let Err(e) = rc {
                        self.release(ovfl_page);
                        if let Some(r) = to_release {
                            self.release(r);
                        }
                        return Err(e);
                    }
                }
                match prior {
                    Loc::Cell(o) => put4(cell, o, pgno_ovfl),
                    Loc::Page(p, o) => put4(self.data_mut(p), o, pgno_ovfl),
                }
                if let Some(r) = to_release {
                    self.release(r);
                }
                to_release = Some(ovfl_page);
                prior = Loc::Page(ovfl_page, 0);
                put4(self.data_mut(ovfl_page), 0, 0);
                dest = Loc::Page(ovfl_page, 4);
                space_left = i64::from(self.params.usable_size) - 4;
            }
        }
        if let Some(r) = to_release {
            self.release(r);
        }
        Ok(size)
    }

    /// `insertCell`: insert `cell` (`sz` bytes, child pointer `i_child`)
    /// as cell `i` of page `id`, or record it as an overflow cell if the
    /// page is full.
    pub(super) fn insert_cell(
        &mut self,
        id: PageId,
        i: usize,
        cell: &[u8],
        sz: usize,
        i_child: Pgno,
    ) -> Result<()> {
        let m = self.mem(id);
        if !m.ovfl.is_empty() || sz as i32 + 2 > m.n_free {
            let mut c = cell[..sz].to_vec();
            put4(&mut c, 0, i_child);
            self.pager.extra_mut(id).ovfl.push((i as u16, c));
            return Ok(());
        }
        self.pager.write(id)?;
        let (m, d) = self.page(id);
        let idx = allocate_space(m, d, sz as i32)?;
        m.n_free -= i32::from((2 + sz) as u16);
        d[idx + 4..idx + sz].copy_from_slice(&cell[4..sz]);
        put4(d, idx, i_child);
        insert_ptr(m, d, i, idx);
        if self.auto_vacuum {
            let mut rc = Ok(());
            let m = self.mem(id).clone();
            self.ptrmap_put_ovfl_ptr(&mut rc, &m, cell);
            rc?;
        }
        Ok(())
    }

    /// `insertCellFast`: as [`insert_cell`](Self::insert_cell) for a leaf
    /// cell (no child pointer).
    pub(super) fn insert_cell_fast(
        &mut self,
        id: PageId,
        i: usize,
        cell: &[u8],
        sz: usize,
    ) -> Result<()> {
        if sz as i32 + 2 > self.mem(id).n_free {
            self.pager
                .extra_mut(id)
                .ovfl
                .push((i as u16, cell[..sz].to_vec()));
            return Ok(());
        }
        self.pager.write(id)?;
        let (m, d) = self.page(id);
        let idx = allocate_space(m, d, sz as i32)?;
        m.n_free -= i32::from((2 + sz) as u16);
        d[idx..idx + sz].copy_from_slice(&cell[..sz]);
        insert_ptr(m, d, i, idx);
        if self.auto_vacuum {
            let mut rc = Ok(());
            let m = self.mem(id).clone();
            self.ptrmap_put_ovfl_ptr(&mut rc, &m, cell);
            rc?;
        }
        Ok(())
    }

    /// `setChildPtrmaps`: point the pointer-map entries of every child
    /// and overflow chain of page `id` at it.
    pub(super) fn set_child_ptrmaps(&mut self, id: PageId) -> Result<()> {
        if !self.mem(id).is_init {
            let Page { data, extra, .. } = self.pager.page_mut(id);
            extra.init(data)?;
        }
        let m = self.mem(id).clone();
        let pgno = m.pgno;
        let mut rc = Ok(());
        for i in 0..m.n_cell as usize {
            self.ptrmap_put_ovfl_ptr_cell(&mut rc, id, i);
            if !m.leaf {
                let d = self.data(id);
                let child = get4(d, m.find_cell(d, i));
                self.ptrmap_put(&mut rc, child, ptrmap::BTREE, pgno);
            }
        }
        if !m.leaf {
            let child = get4(self.data(id), m.hdr_offset as usize + 8);
            self.ptrmap_put(&mut rc, child, ptrmap::BTREE, pgno);
        }
        rc
    }

    /// `modifyPagePointer`: in page `id`, change the pointer to `from`
    /// (of type `e_type`) to point to `to`.
    fn modify_page_pointer(&mut self, id: PageId, from: Pgno, to: Pgno, e_type: u8) -> Result<()> {
        if e_type == ptrmap::OVERFLOW2 {
            let d = self.data_mut(id);
            if get4(d, 0) != from {
                return Err(ErrorCode::CORRUPT);
            }
            put4(d, 0, to);
            return Ok(());
        }
        if !self.mem(id).is_init {
            let Page { data, extra, .. } = self.pager.page_mut(id);
            extra.init(data)?;
        }
        let usable = self.params.usable_size as usize;
        let (m, d) = self.page(id);
        let n_cell = m.n_cell as usize;
        let mut i = 0;
        while i < n_cell {
            let c = m.find_cell(d, i);
            if e_type == ptrmap::OVERFLOW1 {
                let info = m.parse_cell(d, c);
                if u32::from(info.n_local) < info.n_payload {
                    if c + info.n_size as usize > usable {
                        return Err(ErrorCode::CORRUPT);
                    }
                    let o = c + info.n_size as usize - 4;
                    if from == get4(d, o) {
                        put4(d, o, to);
                        break;
                    }
                }
            } else {
                if c + 4 > usable {
                    return Err(ErrorCode::CORRUPT);
                }
                if get4(d, c) == from {
                    put4(d, c, to);
                    break;
                }
            }
            i += 1;
        }
        if i == n_cell {
            let o = m.hdr_offset as usize + 8;
            if e_type != ptrmap::BTREE || get4(d, o) != from {
                return Err(ErrorCode::CORRUPT);
            }
            put4(d, o, to);
        }
        Ok(())
    }

    /// `relocatePage`: move page `id` (of type `e_type`, pointed to from
    /// `i_ptr_page`) to `i_free_page`.
    pub(super) fn relocate_page(
        &mut self,
        id: PageId,
        e_type: u8,
        i_ptr_page: Pgno,
        i_free_page: Pgno,
        is_commit: bool,
    ) -> Result<()> {
        let i_db_page = self.mem(id).pgno;
        if i_db_page < 3 {
            return Err(ErrorCode::CORRUPT);
        }
        self.pager.move_page(id, i_free_page, is_commit)?;
        self.pager.extra_mut(id).pgno = i_free_page;
        if e_type == ptrmap::BTREE || e_type == ptrmap::ROOTPAGE {
            self.set_child_ptrmaps(id)?;
        } else {
            let next = get4(self.data(id), 0);
            if next != 0 {
                let mut rc = Ok(());
                self.ptrmap_put(&mut rc, next, ptrmap::OVERFLOW2, i_free_page);
                rc?;
            }
        }
        if e_type != ptrmap::ROOTPAGE {
            let pp = self.get_page(i_ptr_page, 0)?;
            if let Err(e) = self.pager.write(pp) {
                self.release(pp);
                return Err(e);
            }
            let r = self.modify_page_pointer(pp, i_db_page, i_free_page, e_type);
            self.release(pp);
            r?;
            let mut rc = Ok(());
            self.ptrmap_put(&mut rc, i_free_page, e_type, i_ptr_page);
            rc?;
        }
        Ok(())
    }

    /// `incrVacuumStep`: move the last page of the file (`i_last_pg`) into
    /// a free slot, or drop it if it is free.  `Err(SQLITE_DONE)` when
    /// the freelist is empty.
    pub(super) fn incr_vacuum_step(
        &mut self,
        n_fin: Pgno,
        i_last_pg: Pgno,
        commit: bool,
    ) -> Result<()> {
        let mut i_last_pg = i_last_pg;
        if !(self.ptrmap_pageno(i_last_pg) == i_last_pg) && i_last_pg != self.pending_byte_page() {
            let p1 = self.page1.expect("page 1");
            let n_free_list = get4(self.data(p1), 36);
            if n_free_list == 0 {
                return Err(ErrorCode::DONE);
            }
            let (e_type, i_ptr_page) = self.ptrmap_get(i_last_pg)?;
            if e_type == ptrmap::ROOTPAGE {
                return Err(ErrorCode::CORRUPT);
            }
            if e_type == ptrmap::FREEPAGE {
                if !commit {
                    let (pg, _) = self.allocate_btree_page(i_last_pg, BTALLOC_EXACT)?;
                    self.release(pg);
                }
            } else {
                let last = self.get_page(i_last_pg, 0)?;
                let (e_mode, i_near) = if commit {
                    (BTALLOC_ANY, 0)
                } else {
                    (BTALLOC_LE, n_fin)
                };
                let mut i_free_pg;
                loop {
                    let db_size = self.n_page;
                    let (pg, ifp) = match self.allocate_btree_page(i_near, e_mode) {
                        Ok(x) => x,
                        Err(e) => {
                            self.release(last);
                            return Err(e);
                        }
                    };
                    i_free_pg = ifp;
                    self.release(pg);
                    if i_free_pg > db_size {
                        self.release(last);
                        return Err(ErrorCode::CORRUPT);
                    }
                    if !(commit && i_free_pg > n_fin) {
                        break;
                    }
                }
                let r = self.relocate_page(last, e_type, i_ptr_page, i_free_pg, commit);
                self.release(last);
                r?;
            }
        }
        if !commit {
            loop {
                i_last_pg -= 1;
                if !(i_last_pg == self.pending_byte_page()
                    || self.ptrmap_pageno(i_last_pg) == i_last_pg)
                {
                    break;
                }
            }
            self.do_truncate = true;
            self.n_page = i_last_pg;
        }
        Ok(())
    }

    /// `finalDbSize`: the size of the file after an auto-vacuum that
    /// frees `n_free` of its `n_orig` pages.
    pub(super) fn final_db_size(&self, n_orig: Pgno, n_free: Pgno) -> Pgno {
        let n_entry = self.params.usable_size / 5;
        let n_ptrmap = (n_free
            .wrapping_sub(n_orig)
            .wrapping_add(self.ptrmap_pageno(n_orig))
            .wrapping_add(n_entry))
            / n_entry;
        let mut n_fin = n_orig.wrapping_sub(n_free).wrapping_sub(n_ptrmap);
        let pbp = self.pending_byte_page();
        if n_orig > pbp && n_fin < pbp {
            n_fin = n_fin.wrapping_sub(1);
        }
        while self.ptrmap_pageno(n_fin) == n_fin || n_fin == pbp {
            n_fin = n_fin.wrapping_sub(1);
        }
        n_fin
    }
}

/// Add a cell pointer for a cell at `idx` as entry `i` of the page.
fn insert_ptr(m: &mut MemPage, d: &mut [u8], i: usize, idx: usize) {
    let p = m.cell_offset as usize + i * 2;
    let n = 2 * (m.n_cell as usize - i);
    d.copy_within(p..p + n, p + 2);
    put2(d, p, idx as u32);
    m.n_cell += 1;
    let h = m.hdr_offset as usize;
    d[h + 4] = d[h + 4].wrapping_add(1);
    if d[h + 4] == 0 {
        d[h + 3] = d[h + 3].wrapping_add(1);
    }
}

// ---------------------------------------------------------------------------
// Public operations
// ---------------------------------------------------------------------------

impl Btree {
    /// Run `f` with cursor `c` taken out of the arena, so the b-tree can
    /// reach every other cursor while it changes the tree.
    fn with_cursor<R>(&mut self, c: CursorId, f: impl FnOnce(&mut Btree, &mut BtCursor) -> R) -> R {
        let mut cur = self.cursors[c.0 as usize].take().expect("closed cursor");
        let r = f(self, &mut cur);
        self.cursors[c.0 as usize] = Some(cur);
        r
    }

    /// `saveAllCursors(pBt, root, cur)` for a cursor out of the arena.
    fn save_all_cursors_except(&mut self, root: Pgno, cur: &mut BtCursor) -> Result<()> {
        let others = self
            .cursors
            .iter()
            .flatten()
            .any(|x| root == 0 || x.pgno_root == root);
        if !others {
            cur.cur_flags &= !btcf::MULTIPLE;
            return Ok(());
        }
        self.save_all_cursors(root, None)
    }

    /// `invalidateAllOverflowCache`
    fn invalidate_all_overflow_cache(&mut self) {
        for c in self.cursors.iter_mut().flatten() {
            c.cur_flags &= !btcf::VALID_OVFL;
        }
    }

    /// `sqlite3BtreeInsert`: insert `x` (or overwrite the entry with the
    /// same key).  `seek_result` is the result of a seek the caller has
    /// just done with this cursor for this key (0 if none), and
    /// `unpacked`, for an index, the key already unpacked (`aMem`).
    /// `flags`: [`APPEND`], [`SAVEPOSITION`].
    pub fn insert(
        &mut self,
        c: CursorId,
        x: &BtreePayload<'_>,
        flags: u8,
        seek_result: i32,
        unpacked: Option<&mut dyn UnpackedKey>,
    ) -> Result<()> {
        self.with_cursor(c, |bt, cur| {
            bt.insert_inner(cur, x, flags, seek_result, unpacked)
        })
    }

    fn insert_inner(
        &mut self,
        cur: &mut BtCursor,
        x: &BtreePayload<'_>,
        flags: u8,
        seek_result: i32,
        unpacked: Option<&mut dyn UnpackedKey>,
    ) -> Result<()> {
        let mut loc = seek_result;
        if cur.cur_flags & btcf::MULTIPLE != 0 {
            self.save_all_cursors_except(cur.pgno_root, cur)?;
            if loc != 0 && cur.i_page < 0 {
                return Err(ErrorCode::CORRUPT);
            }
        }
        if cur.e_state >= REQUIRESEEK {
            match move_to_root(&mut self.sh, cur) {
                Ok(()) => {}
                Err(e) if e == ErrorCode::EMPTY => {}
                Err(e) => return Err(e),
            }
        }
        let append = flags & APPEND != 0;
        if cur.key_info.is_none() {
            if self.has_incrblob_cur {
                self.invalidate_incrblob_cursors(cur.pgno_root, x.n_key, false);
            }
            if cur.cur_flags & btcf::VALID_NKEY != 0 && x.n_key == cur.info.n_key {
                if cur.info.n_size != 0
                    && i64::from(cur.info.n_payload) == x.data.len() as i64 + i64::from(x.n_zero)
                {
                    return self.overwrite_cell(cur, x);
                }
            } else if loc == 0 {
                loc = table_moveto(&mut self.sh, cur, x.n_key, append)?;
            }
        } else {
            if loc == 0 && flags & SAVEPOSITION == 0 {
                loc = match unpacked {
                    Some(k) => index_moveto(&mut self.sh, cur, k)?,
                    None => btree_moveto(&mut self.sh, cur, x.key, x.n_key, append)?,
                };
            }
            if loc == 0 {
                get_cell_info(&self.sh, cur);
                if cur.info.n_key == x.n_key {
                    let x2 = BtreePayload {
                        key: None,
                        n_key: x.n_key,
                        data: &x.key.unwrap_or(&[])[..x.n_key as usize],
                        n_zero: 0,
                    };
                    return self.overwrite_cell(cur, &x2);
                }
            }
        }
        let page = cur.cur_page();
        if self.sh.mem(page).n_free < 0 {
            if cur.e_state > INVALID {
                return Err(ErrorCode::CORRUPT);
            }
            self.sh.compute_free_space(page)?;
        }
        let ps = self.sh.params.page_size as usize;
        let mut new_cell = self.sh.tmp_space.take().unwrap_or_else(|| vec![0u8; ps]);
        let r = if flags & PREFORMAT != 0 {
            // The cell is already in the scratch buffer (transfer_row).
            let mut sz = self.sh.n_preformat_size as usize;
            if sz < 4 {
                sz = 4;
                new_cell[3] = 0;
            }
            let m = self.sh.mem(page).clone();
            let mut rc = Ok(());
            if self.sh.auto_vacuum && sz > m.max_local as usize {
                let info = m.parse_cell(&new_cell, 0);
                if info.n_payload != u32::from(info.n_local) {
                    let ovfl = get4(&new_cell, sz - 4);
                    self.sh.ptrmap_put(&mut rc, ovfl, ptrmap::OVERFLOW1, m.pgno);
                }
            }
            rc.map(|()| sz)
        } else {
            self.sh.fill_in_cell(page, &mut new_cell, x)
        };
        let sz_new = match r {
            Ok(n) => n,
            Err(e) => {
                self.sh.tmp_space = Some(new_cell);
                return Err(e);
            }
        };
        let r = self.insert_cell_step(cur, page, &mut new_cell, sz_new, loc, x, flags);
        self.sh.tmp_space = Some(new_cell);
        r
    }

    /// The rest of `sqlite3BtreeInsert`, with the new cell built.
    #[allow(clippy::too_many_arguments)]
    fn insert_cell_step(
        &mut self,
        cur: &mut BtCursor,
        page: PageId,
        new_cell: &mut [u8],
        sz_new: usize,
        loc: i32,
        x: &BtreePayload<'_>,
        flags: u8,
    ) -> Result<()> {
        let mut idx = cur.ix as usize;
        cur.info.n_size = 0;
        if loc == 0 {
            if idx >= self.sh.mem(page).n_cell as usize {
                return Err(ErrorCode::CORRUPT);
            }
            self.sh.pager.write(page)?;
            let m = self.sh.mem(page).clone();
            let old = m.find_cell(self.sh.data(page), idx);
            if !m.leaf {
                let d = self.sh.data(page);
                new_cell[..4].copy_from_slice(&d[old..old + 4]);
            }
            let info = m.parse_cell(self.sh.data(page), old);
            let r = if u32::from(info.n_local) != info.n_payload {
                self.sh.clear_cell_overflow(page, old, &info)
            } else {
                Ok(())
            };
            cur.cur_flags &= !btcf::VALID_OVFL;
            if info.n_size as usize == sz_new
                && u32::from(info.n_local) == info.n_payload
                && (!self.sh.auto_vacuum || sz_new < m.min_local as usize)
            {
                if old < m.hdr_offset as usize + 10 {
                    return Err(ErrorCode::CORRUPT);
                }
                if old + sz_new > self.sh.params.page_size as usize {
                    return Err(ErrorCode::CORRUPT);
                }
                self.sh.data_mut(page)[old..old + sz_new].copy_from_slice(&new_cell[..sz_new]);
                return Ok(());
            }
            r?;
            let bts_flags = self.sh.bts_flags;
            let (m, d) = self.sh.page(page);
            drop_cell(m, d, idx, i32::from(info.n_size), bts_flags)?;
        } else if loc < 0 && self.sh.mem(page).n_cell > 0 {
            cur.ix += 1;
            idx = cur.ix as usize;
            cur.cur_flags &= !(btcf::VALID_NKEY | btcf::VALID_OVFL);
        }
        self.sh.insert_cell_fast(page, idx, new_cell, sz_new)?;
        let mut rc = Ok(());
        if !self.sh.mem(page).ovfl.is_empty() {
            cur.cur_flags &= !(btcf::VALID_NKEY | btcf::VALID_OVFL);
            rc = self.balance(cur);
            let p = cur.cur_page();
            self.sh.pager.extra_mut(p).ovfl.clear();
            cur.e_state = INVALID;
            if flags & SAVEPOSITION != 0 && rc.is_ok() {
                release_all_cursor_pages(&mut self.sh, cur);
                if cur.key_info.is_some() {
                    cur.key = Some(x.key.unwrap_or(&[])[..x.n_key as usize].to_vec());
                }
                cur.e_state = REQUIRESEEK;
                cur.n_key = x.n_key;
            }
        }
        rc
    }

    /// `btreeOverwriteContent`: write `x`'s bytes `i_offset..i_offset+i_amt`
    /// over `dest` on page `id`, only if they differ.
    fn overwrite_content(
        &mut self,
        id: PageId,
        dest: usize,
        x: &BtreePayload<'_>,
        i_offset: i32,
        i_amt: i32,
    ) -> Result<()> {
        let n_data = x.data.len() as i32 - i_offset;
        let mut i_amt = i_amt;
        if n_data <= 0 {
            let d = self.sh.data(id);
            let mut i = 0;
            while i < i_amt && d[dest + i as usize] == 0 {
                i += 1;
            }
            if i < i_amt {
                self.sh.pager.write(id)?;
                self.sh.data_mut(id)[dest + i as usize..dest + i_amt as usize].fill(0);
            }
        } else {
            if n_data < i_amt {
                self.overwrite_content(
                    id,
                    dest + n_data as usize,
                    x,
                    i_offset + n_data,
                    i_amt - n_data,
                )?;
                i_amt = n_data;
            }
            let src = &x.data[i_offset as usize..(i_offset + i_amt) as usize];
            if self.sh.data(id)[dest..dest + i_amt as usize] != *src {
                self.sh.pager.write(id)?;
                self.sh.data_mut(id)[dest..dest + i_amt as usize].copy_from_slice(src);
            }
        }
        Ok(())
    }

    /// `btreeOverwriteCell`: the new row has the same size as the old:
    /// write it over the old one in place.
    fn overwrite_cell(&mut self, cur: &mut BtCursor, x: &BtreePayload<'_>) -> Result<()> {
        let n_total = x.data.len() as i32 + x.n_zero;
        let page = cur.cur_page();
        let m = self.sh.mem(page).clone();
        let pl = cur.info.payload;
        if pl + cur.info.n_local as usize > self.sh.params.page_size as usize
            || pl < m.cell_offset as usize
        {
            return Err(ErrorCode::CORRUPT);
        }
        let n_local = i32::from(cur.info.n_local);
        if n_local == n_total {
            return self.overwrite_content(page, pl, x, 0, n_local);
        }
        // btreeOverwriteOverflowCell
        self.overwrite_content(page, pl, x, 0, n_local)?;
        let mut i_offset = n_local;
        let mut ovfl_pgno = get4(self.sh.data(page), pl + n_local as usize);
        let mut ovfl_page_size = self.sh.params.usable_size as i32 - 4;
        loop {
            let p = self.sh.get_page(ovfl_pgno, 0)?;
            let rc = if self.sh.pager.page_ref_count(p) != 1 || self.sh.mem(p).is_init {
                Err(ErrorCode::CORRUPT)
            } else {
                if i_offset + ovfl_page_size < n_total {
                    ovfl_pgno = get4(self.sh.data(p), 0);
                } else {
                    ovfl_page_size = n_total - i_offset;
                }
                self.overwrite_content(p, 4, x, i_offset, ovfl_page_size)
            };
            self.sh.pager.unref(p);
            rc?;
            i_offset += ovfl_page_size;
            if i_offset >= n_total {
                return Ok(());
            }
        }
    }

    /// `sqlite3BtreeDelete`: delete the entry the cursor points to.
    /// `flags`: [`SAVEPOSITION`] (leave the cursor so that Next/Previous
    /// continue from the deleted entry), [`AUXDELETE`].
    pub fn delete(&mut self, c: CursorId, flags: u8) -> Result<()> {
        self.with_cursor(c, |bt, cur| bt.delete_inner(cur, flags))
    }

    fn delete_inner(&mut self, cur: &mut BtCursor, flags: u8) -> Result<()> {
        if cur.e_state != VALID {
            if cur.e_state >= REQUIRESEEK {
                btree_restore_cursor_position(&mut self.sh, cur)?;
                if cur.e_state != VALID {
                    return Ok(());
                }
            } else {
                return Err(ErrorCode::CORRUPT);
            }
        }
        let i_cell_depth = cur.i_page;
        let i_cell_idx = cur.ix as usize;
        let page = cur.cur_page();
        let usable = self.sh.params.usable_size as i32;
        if self.sh.mem(page).n_cell as usize <= i_cell_idx {
            return Err(ErrorCode::CORRUPT);
        }
        let cell = {
            let m = self.sh.mem(page);
            m.find_cell(self.sh.data(page), i_cell_idx)
        };
        if self.sh.mem(page).n_free < 0 && self.sh.compute_free_space(page).is_err() {
            return Err(ErrorCode::CORRUPT);
        }
        let m = self.sh.mem(page).clone();
        if cell < m.cell_offset as usize + 2 * m.n_cell as usize {
            return Err(ErrorCode::CORRUPT);
        }
        let mut b_preserve = u8::from(flags & SAVEPOSITION != 0);
        if b_preserve != 0 {
            let csz = i32::from(m.cell_size_ptr(self.sh.data(page), cell));
            if !m.leaf || m.n_free + csz + 2 > usable * 2 / 3 || m.n_cell == 1 {
                save_cursor_key(&mut self.sh, cur)?;
            } else {
                b_preserve = 2;
            }
        }
        if !m.leaf {
            previous(&mut self.sh, cur)?;
        }
        if cur.cur_flags & btcf::MULTIPLE != 0 {
            self.save_all_cursors_except(cur.pgno_root, cur)?;
        }
        if cur.key_info.is_none() && self.has_incrblob_cur {
            self.invalidate_incrblob_cursors(cur.pgno_root, cur.info.n_key, false);
        }
        self.sh.pager.write(page)?;
        let info = self.sh.clear_cell(page, cell)?;
        let bts_flags = self.sh.bts_flags;
        {
            let (m, d) = self.sh.page(page);
            drop_cell(m, d, i_cell_idx, i32::from(info.n_size), bts_flags)?;
        }
        if !m.leaf {
            // Replace the deleted interior cell with the last cell of the
            // leaf before it.
            let leaf = cur.cur_page();
            if self.sh.mem(leaf).n_free < 0 {
                self.sh.compute_free_space(leaf)?;
            }
            let n = if (i_cell_depth as i32) < cur.i_page as i32 - 1 {
                self.sh
                    .mem(cur.ap_page[i_cell_depth as usize + 1].expect("page"))
                    .pgno
            } else {
                self.sh.mem(leaf).pgno
            };
            let lm = self.sh.mem(leaf).clone();
            let ld = self.sh.data(leaf);
            let lcell = lm.find_cell(ld, lm.n_cell as usize - 1);
            if lcell < 4 {
                return Err(ErrorCode::CORRUPT);
            }
            let n_cell = lm.cell_size_ptr(ld, lcell) as usize;
            let sz = n_cell + 4 - usize::from(ld[lcell] == 2);
            let tmp = ld[lcell - 4..(lcell - 4 + sz).min(ld.len())].to_vec();
            let mut rc = self.sh.pager.write(leaf);
            if rc.is_ok() {
                // insertCell copies an overflowing cell into pTmpSpace
                // (the scratch buffer), which later cells inherit bytes
                // from.
                let pm = self.sh.mem(page);
                if !pm.ovfl.is_empty() || sz as i32 + 2 > pm.n_free {
                    if let Some(t) = self.sh.tmp_space.as_mut() {
                        let k = sz.min(t.len()).min(tmp.len());
                        t[..k].copy_from_slice(&tmp[..k]);
                        put4(t, 0, n);
                    }
                }
                rc = self.sh.insert_cell(page, i_cell_idx, &tmp, sz, n);
            }
            if rc.is_ok() {
                let (m, d) = self.sh.page(leaf);
                let last = m.n_cell as usize - 1;
                rc = drop_cell(m, d, last, n_cell as i32, bts_flags);
            }
            rc?;
        }
        let mut rc = if self.sh.mem(cur.cur_page()).n_free * 3 <= usable * 2 {
            Ok(())
        } else {
            self.balance(cur)
        };
        if rc.is_ok() && cur.i_page > i_cell_depth {
            let p = cur.page.take().expect("page");
            self.sh.release(p);
            cur.i_page -= 1;
            while cur.i_page > i_cell_depth {
                if let Some(p) = cur.ap_page[cur.i_page as usize].take() {
                    self.sh.release(p);
                }
                cur.i_page -= 1;
            }
            cur.page = cur.ap_page[cur.i_page as usize].take();
            rc = self.balance(cur);
        }
        if rc.is_ok() {
            if b_preserve > 1 {
                cur.e_state = SKIPNEXT;
                let n = self.sh.mem(page).n_cell;
                if i_cell_idx >= n as usize {
                    cur.skip_next = -1;
                    cur.ix = n.wrapping_sub(1);
                } else {
                    cur.skip_next = 1;
                }
            } else {
                rc = move_to_root(&mut self.sh, cur);
                if b_preserve != 0 {
                    release_all_cursor_pages(&mut self.sh, cur);
                    cur.e_state = REQUIRESEEK;
                }
                if rc == Err(ErrorCode::EMPTY) {
                    rc = Ok(());
                }
            }
        }
        rc
    }

    /// `sqlite3BtreeUpdateMeta`
    pub fn update_meta(&mut self, idx: usize, value: u32) -> Result<()> {
        let p1 = self
            .sh
            .page1
            .expect("update_meta needs a write transaction");
        self.sh.pager.write(p1)?;
        put4(self.sh.data_mut(p1), 36 + idx * 4, value);
        if idx == meta::INCR_VACUUM {
            self.sh.incr_vacuum = value as u8 != 0;
        }
        Ok(())
    }

    /// `sqlite3BtreeCreateTable`: a new, empty b-tree; returns its root
    /// page.  `flags`: [`INTKEY`] for a table, [`BLOBKEY`] for an index.
    pub fn create_table(&mut self, flags: u32) -> Result<Pgno> {
        let (root, pgno_root) = if self.sh.auto_vacuum {
            self.invalidate_all_overflow_cache();
            let mut pgno_root = self.get_meta(meta::LARGEST_ROOT_PAGE);
            if pgno_root > self.sh.n_page {
                return Err(ErrorCode::CORRUPT);
            }
            pgno_root += 1;
            while pgno_root == self.sh.ptrmap_pageno(pgno_root)
                || pgno_root == self.sh.pending_byte_page()
            {
                pgno_root += 1;
            }
            let (pg_move, pgno_move) = self.sh.allocate_btree_page(pgno_root, BTALLOC_EXACT)?;
            let root = if pgno_move != pgno_root {
                let r = self.save_all_cursors(0, None);
                self.sh.release(pg_move);
                r?;
                let root = self.sh.get_page(pgno_root, 0)?;
                let (e_type, i_ptr_page) = match self.sh.ptrmap_get(pgno_root) {
                    Ok((e, p)) if e == ptrmap::ROOTPAGE || e == ptrmap::FREEPAGE => {
                        self.sh.release(root);
                        let _ = p;
                        return Err(ErrorCode::CORRUPT);
                    }
                    Ok(x) => x,
                    Err(e) => {
                        self.sh.release(root);
                        return Err(e);
                    }
                };
                let r = self
                    .sh
                    .relocate_page(root, e_type, i_ptr_page, pgno_move, false);
                self.sh.release(root);
                r?;
                let root = self.sh.get_page(pgno_root, 0)?;
                if let Err(e) = self.sh.pager.write(root) {
                    self.sh.release(root);
                    return Err(e);
                }
                root
            } else {
                pg_move
            };
            let mut rc = Ok(());
            self.sh.ptrmap_put(&mut rc, pgno_root, ptrmap::ROOTPAGE, 0);
            if let Err(e) = rc {
                self.sh.release(root);
                return Err(e);
            }
            if let Err(e) = self.update_meta(meta::LARGEST_ROOT_PAGE, pgno_root) {
                self.sh.release(root);
                return Err(e);
            }
            (root, pgno_root)
        } else {
            self.sh.allocate_btree_page(1, BTALLOC_ANY)?
        };
        let ptf = if flags & INTKEY != 0 {
            PTF_INTKEY | PTF_LEAFDATA | PTF_LEAF
        } else {
            PTF_ZERODATA | PTF_LEAF
        };
        self.sh.zero_page(root, ptf);
        self.sh.pager.unref(root);
        Ok(pgno_root)
    }

    /// `clearDatabasePage`
    fn clear_database_page(
        &mut self,
        pgno: Pgno,
        free_page_flag: i32,
        n_change: &mut Option<&mut i64>,
    ) -> Result<()> {
        if pgno > self.sh.n_page {
            return Err(ErrorCode::CORRUPT);
        }
        if (free_page_flag >> 1) as usize > BTCURSOR_MAX_DEPTH {
            return Err(ErrorCode::CORRUPT);
        }
        let page = self.sh.get_and_init_page(pgno, 0)?;
        let r = self.clear_database_page_inner(page, pgno, free_page_flag, n_change);
        self.sh.release(page);
        r
    }

    fn clear_database_page_inner(
        &mut self,
        page: PageId,
        pgno: Pgno,
        free_page_flag: i32,
        n_change: &mut Option<&mut i64>,
    ) -> Result<()> {
        if self.sh.open_flags & SINGLE == 0
            && self.sh.pager.page_ref_count(page) != 1 + i64::from(pgno == 1)
        {
            return Err(ErrorCode::CORRUPT);
        }
        let m = self.sh.mem(page).clone();
        let hdr = m.hdr_offset as usize;
        let mut i = 0;
        while i < self.sh.mem(page).n_cell as usize {
            let cell = m.find_cell(self.sh.data(page), i);
            if !m.leaf {
                let child = get4(self.sh.data(page), cell);
                self.clear_database_page(child, (free_page_flag + 2) | 1, n_change)?;
            }
            self.sh.clear_cell(page, cell)?;
            i += 1;
        }
        let mut count = true;
        if !m.leaf {
            let child = get4(self.sh.data(page), hdr + 8);
            self.clear_database_page(child, (free_page_flag + 2) | 1, n_change)?;
            if m.int_key {
                count = false;
            }
        }
        if count {
            if let Some(n) = n_change.as_mut() {
                **n += i64::from(self.sh.mem(page).n_cell);
            }
        }
        if free_page_flag & 1 != 0 {
            let mut rc = Ok(());
            self.sh.free_page(&mut rc, page);
            rc
        } else {
            self.sh.pager.write(page)?;
            let flags = self.sh.data(page)[hdr] | PTF_LEAF;
            self.sh.zero_page(page, flags);
            Ok(())
        }
    }

    /// `sqlite3BtreeClearTable`: delete every entry of b-tree `i_table`.
    /// Adds the number of rows deleted to `n_change`.
    pub fn clear_table(&mut self, i_table: Pgno, n_change: Option<&mut i64>) -> Result<()> {
        self.save_all_cursors(i_table, None)?;
        if self.has_incrblob_cur {
            self.invalidate_incrblob_cursors(i_table, 0, true);
        }
        let mut n = n_change;
        self.clear_database_page(i_table, 0, &mut n)
    }

    /// `sqlite3BtreeClearTableOfCursor`
    pub fn clear_table_of_cursor(&mut self, c: CursorId) -> Result<()> {
        let root = self.cur(c).pgno_root;
        self.clear_table(root, None)
    }

    /// `sqlite3BtreeDropTable`: delete b-tree `i_table` and free its pages.
    /// In an auto-vacuum database the b-tree with the largest root page is
    /// moved into the freed root; its old root page number is returned
    /// (0 if nothing moved).
    pub fn drop_table(&mut self, i_table: Pgno) -> Result<Pgno> {
        if i_table > self.sh.n_page {
            return Err(ErrorCode::CORRUPT);
        }
        self.clear_table(i_table, None)?;
        let page = self.sh.get_page(i_table, 0)?;
        let mut moved = 0;
        if self.sh.auto_vacuum {
            let mut max_root = self.get_meta(meta::LARGEST_ROOT_PAGE);
            if i_table == max_root {
                let mut rc = Ok(());
                self.sh.free_page(&mut rc, page);
                self.sh.release(page);
                rc?;
            } else {
                self.sh.release(page);
                let mv = self.sh.get_page(max_root, 0)?;
                let r = self
                    .sh
                    .relocate_page(mv, ptrmap::ROOTPAGE, 0, i_table, false);
                self.sh.release(mv);
                r?;
                let mut rc;
                match self.sh.get_page(max_root, 0) {
                    Ok(mv) => {
                        rc = self.sh.pager.write(mv);
                        self.sh.free_page(&mut rc, mv);
                        self.sh.release(mv);
                    }
                    Err(e) => rc = Err(e),
                }
                rc?;
                moved = max_root;
            }
            max_root -= 1;
            while max_root == self.sh.pending_byte_page()
                || self.sh.ptrmap_pageno(max_root) == max_root
            {
                max_root -= 1;
            }
            self.update_meta(meta::LARGEST_ROOT_PAGE, max_root)?;
        } else {
            let mut rc = Ok(());
            self.sh.free_page(&mut rc, page);
            self.sh.release(page);
            rc?;
        }
        Ok(moved)
    }

    /// `autoVacuumCommit`: in full auto-vacuum mode, move pages from the
    /// end of the file into free slots and truncate.
    fn auto_vacuum_commit(&mut self) -> Result<()> {
        self.invalidate_all_overflow_cache();
        if self.sh.incr_vacuum {
            return Ok(());
        }
        let n_orig = self.sh.n_page;
        if self.sh.ptrmap_pageno(n_orig) == n_orig || n_orig == self.sh.pending_byte_page() {
            return Err(ErrorCode::CORRUPT);
        }
        let p1 = self.sh.page1.expect("page 1");
        let n_free = get4(self.sh.data(p1), 36);
        let n_vac = match &self.db.autovac_pages {
            Some((cb, name)) => {
                let n = (cb.0)(name, n_orig, n_free, self.sh.params.page_size).min(n_free);
                if n == 0 {
                    return Ok(());
                }
                n
            }
            None => n_free,
        };
        let n_fin = self.sh.final_db_size(n_orig, n_vac);
        if n_fin > n_orig {
            return Err(ErrorCode::CORRUPT);
        }
        let mut rc = Ok(());
        if n_fin < n_orig {
            rc = self.save_all_cursors(0, None);
        }
        let mut i_free = n_orig;
        while i_free > n_fin && rc.is_ok() {
            rc = self.sh.incr_vacuum_step(n_fin, i_free, n_vac == n_free);
            i_free -= 1;
        }
        if (rc.is_ok() || rc == Err(ErrorCode::DONE)) && n_free > 0 {
            rc = self.sh.pager.write(p1);
            let d = self.sh.data_mut(p1);
            if n_vac == n_free {
                put4(d, 32, 0);
                put4(d, 36, 0);
            }
            put4(d, 28, n_fin);
            self.sh.do_truncate = true;
            self.sh.n_page = n_fin;
        }
        if rc.is_err() {
            let _ = self.sh.pager.rollback();
        }
        rc
    }

    /// `sqlite3BtreeIncrVacuum`: one step of incremental vacuum.
    /// `Err(SQLITE_DONE)` when there is nothing left to do.
    pub fn incr_vacuum(&mut self) -> Result<()> {
        if !self.sh.auto_vacuum {
            return Err(ErrorCode::DONE);
        }
        let n_orig = self.sh.n_page;
        let p1 = self.sh.page1.expect("page 1");
        let n_free = get4(self.sh.data(p1), 36);
        let n_fin = self.sh.final_db_size(n_orig, n_free);
        if n_orig < n_fin || n_free >= n_orig {
            return Err(ErrorCode::CORRUPT);
        }
        if n_free == 0 {
            return Err(ErrorCode::DONE);
        }
        self.save_all_cursors(0, None)?;
        self.invalidate_all_overflow_cache();
        self.sh.incr_vacuum_step(n_fin, n_orig, false)?;
        self.sh.pager.write(p1)?;
        let n = self.sh.n_page;
        put4(self.sh.data_mut(p1), 28, n);
        Ok(())
    }

    /// `sqlite3BtreeCommitPhaseOne`: auto-vacuum, then write the journal
    /// and the database (the pager's phase one).
    pub fn commit_phase_one(&mut self, super_journal: Option<&[u8]>) -> Result<()> {
        if self.in_trans == trans::WRITE {
            if self.sh.auto_vacuum {
                self.auto_vacuum_commit()?;
            }
            if self.sh.do_truncate {
                let n = self.sh.n_page;
                self.sh.pager.truncate_image(n);
            }
            self.sh.pager.commit_phase_one(super_journal, false)?;
        }
        Ok(())
    }

    /// `sqlite3BtreeCommit`
    pub fn commit(&mut self) -> Result<()> {
        self.commit_phase_one(None)?;
        self.commit_phase_two(false)
    }

    /// For tests: the number of pages and an FNV-1a hash of every page (but
    /// the pending-byte page) as the pager holds it.
    #[doc(hidden)]
    pub fn debug_page_hash(&mut self) -> Result<(Pgno, u64)> {
        let n = self.sh.n_page;
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for i in 1..=n {
            if i == self.sh.pending_byte_page() {
                continue;
            }
            let id = self.sh.pager.get(i, 0)?;
            let ps = self.sh.params.page_size as usize;
            for &b in &self.sh.pager.data(id)[..ps] {
                h ^= u64::from(b);
                h = h.wrapping_mul(0x100_0000_01b3);
            }
            self.sh.pager.unref(id);
        }
        Ok((n, h))
    }

    /// `sqlite3BtreeBeginStmt`: open statement savepoint `i`.
    pub fn begin_stmt(&mut self, i: usize) -> Result<()> {
        self.sh.pager.open_savepoint(i)
    }

    /// `sqlite3BtreeSavepoint`: release or roll back savepoint `i`
    /// (`op` is [`pager::SAVEPOINT_RELEASE`] or
    /// [`pager::SAVEPOINT_ROLLBACK`]; `i` -1 rolls back the whole
    /// transaction's changes).
    pub fn savepoint(&mut self, op: i32, i: i32) -> Result<()> {
        if self.in_trans != trans::WRITE {
            return Ok(());
        }
        if op == pager::SAVEPOINT_ROLLBACK {
            self.save_all_cursors(0, None)?;
        }
        self.sh.pager.savepoint(op, i)?;
        if i < 0 && self.sh.bts_flags & bts::INITIALLY_EMPTY != 0 {
            self.sh.n_page = 0;
        }
        let rc = self.sh.new_database();
        // btreeSetNPage
        let p1 = self.sh.page1.expect("page 1");
        let mut n = get4(self.sh.data(p1), 28);
        if n == 0 {
            n = self.sh.pager.page_count();
        }
        self.sh.n_page = n;
        rc
    }
}

// ---------------------------------------------------------------------------
// Incremental blob I/O, row transfer and the remaining small API
// ---------------------------------------------------------------------------

impl Btree {
    /// `invalidateIncrblobCursors`: blob cursors on row `i_row` of table
    /// `root` (or on any row, if `is_clear_table`) become invalid.
    fn invalidate_incrblob_cursors(&mut self, root: Pgno, i_row: i64, is_clear_table: bool) {
        self.has_incrblob_cur = false;
        for p in self.cursors.iter_mut().flatten() {
            if p.cur_flags & btcf::INCRBLOB != 0 {
                self.has_incrblob_cur = true;
                if p.pgno_root == root && (is_clear_table || p.info.n_key == i_row) {
                    p.e_state = INVALID;
                }
            }
        }
    }

    /// `sqlite3BtreeIncrblobCursor`: mark `c` as a cursor for incremental
    /// blob I/O; changing its row from another cursor invalidates it.
    pub fn incrblob_cursor(&mut self, c: CursorId) {
        self.parts(c).1.cur_flags |= btcf::INCRBLOB;
        self.has_incrblob_cur = true;
    }

    /// `sqlite3BtreePutData`: overwrite `data.len()` bytes of the payload
    /// at `offset` (incremental blob write; the size cannot change).
    pub fn put_data(&mut self, c: CursorId, offset: u32, data: &[u8]) -> Result<()> {
        self.with_cursor(c, |bt, cur| {
            restore_cursor_position(&mut bt.sh, cur)?;
            if cur.e_state != VALID {
                return Err(ErrorCode::ABORT);
            }
            let _ = bt.save_all_cursors_except(cur.pgno_root, cur);
            if cur.cur_flags & btcf::WRITE_FLAG == 0 {
                return Err(ErrorCode::READONLY);
            }
            access_payload_op(&mut bt.sh, cur, offset, PayloadOp::Write(data))
        })
    }

    /// `sqlite3BtreeTransferRow`: copy the row `src` points to into the
    /// scratch buffer as a cell for `dest` (rowid `i_key` for a table),
    /// writing new overflow pages for it.  Follow with
    /// [`insert`](Self::insert) on `dest` with [`PREFORMAT`].  `src` may
    /// belong to another b-tree (`src_bt`), or be `None` for a cursor of
    /// this one.
    pub fn transfer_row(
        &mut self,
        dest: CursorId,
        src_bt: Option<&mut Btree>,
        src: CursorId,
        i_key: i64,
    ) -> Result<()> {
        // The source cell: header and local payload, then its overflow
        // chain, read from the source b-tree.
        let mut src_bt = src_bt;
        let (n_payload, local, first_ovfl, src_usable) = {
            let sb: &mut Btree = match src_bt.as_deref_mut() {
                Some(b) => b,
                None => self,
            };
            let (sh, cur) = sb.parts(src);
            get_cell_info(sh, cur);
            let id = cur.cur_page();
            let d = sh.data(id);
            let pl = cur.info.payload;
            let n_in = cur.info.n_local as usize;
            if pl + n_in > d.len() {
                return Err(ErrorCode::CORRUPT);
            }
            let n_payload = cur.info.n_payload;
            let mut first = 0;
            if n_payload as usize > n_in {
                if pl + n_in + 4 > d.len() {
                    return Err(ErrorCode::CORRUPT);
                }
                first = get4(d, pl + n_in);
            }
            (
                n_payload,
                d[pl..pl + n_in].to_vec(),
                first,
                sh.params.usable_size,
            )
        };
        let dest_page = self.parts(dest).1.cur_page();
        let dest_int_key = self.parts(dest).1.key_info.is_none();
        let ps = self.sh.params.page_size as usize;
        let mut out = self.sh.tmp_space.take().unwrap_or_else(|| vec![0u8; ps]);
        let r = self.transfer_row_inner(
            src_bt,
            &mut out,
            dest_page,
            dest_int_key,
            i_key,
            n_payload,
            &local,
            first_ovfl,
            src_usable,
        );
        self.sh.tmp_space = Some(out);
        r
    }

    #[allow(clippy::too_many_arguments)]
    fn transfer_row_inner(
        &mut self,
        mut src_bt: Option<&mut Btree>,
        out_buf: &mut [u8],
        dest_page: PageId,
        dest_int_key: bool,
        i_key: i64,
        n_payload: u32,
        local: &[u8],
        mut ovfl_in: Pgno,
        src_usable: u32,
    ) -> Result<()> {
        let mut o = if n_payload < 0x80 {
            out_buf[0] = n_payload as u8;
            1
        } else {
            put_varint(out_buf, u64::from(n_payload))
        };
        if dest_int_key {
            o += put_varint(&mut out_buf[o..], i_key as u64);
        }
        let dm = self.sh.mem(dest_page).clone();
        let mut n_in = local.len() as u32;
        let mut n_rem = n_payload;
        if n_in == n_rem && n_in < u32::from(dm.max_local) {
            out_buf[o..o + n_in as usize].copy_from_slice(local);
            self.sh.n_preformat_size = n_in as i32 + o as i32;
            return Ok(());
        }
        let mut n_out = dm.payload_to_local(i64::from(n_payload)) as u32;
        self.sh.n_preformat_size = n_out as i32 + o as i32;
        /// Where output goes: the scratch buffer or an overflow page.
        #[derive(Clone, Copy)]
        enum Loc {
            Buf(usize),
            Page(PageId, usize),
        }
        let mut pgno_out: Option<Loc> = None;
        if n_out < n_payload {
            pgno_out = Some(Loc::Buf(o + n_out as usize));
            self.sh.n_preformat_size += 4;
        }
        let mut a_out = Loc::Buf(o);
        let mut in_page: Option<PageId> = None;
        let mut in_data: Vec<u8> = local.to_vec();
        let mut in_off = 0usize;
        let mut page_out: Option<PageId> = None;
        let mut rc = Ok(());
        loop {
            n_rem -= n_out;
            loop {
                if n_in > 0 {
                    let n_copy = n_out.min(n_in) as usize;
                    let src = in_data[in_off..in_off + n_copy].to_vec();
                    match a_out {
                        Loc::Buf(x) => out_buf[x..x + n_copy].copy_from_slice(&src),
                        Loc::Page(p, x) => self.sh.data_mut(p)[x..x + n_copy].copy_from_slice(&src),
                    }
                    n_out -= n_copy as u32;
                    n_in -= n_copy as u32;
                    a_out = match a_out {
                        Loc::Buf(x) => Loc::Buf(x + n_copy),
                        Loc::Page(p, x) => Loc::Page(p, x + n_copy),
                    };
                    in_off += n_copy;
                }
                if n_out > 0 {
                    // The source's pages come from the source's pager.
                    let sp = match src_bt.as_deref_mut() {
                        Some(b) => &mut b.sh.pager,
                        None => &mut self.sh.pager,
                    };
                    if let Some(p) = in_page.take() {
                        sp.unref(p);
                    }
                    match sp.get(ovfl_in, pager::GET_READONLY) {
                        Ok(p) => {
                            in_page = Some(p);
                            in_data = sp.data(p).to_vec();
                            ovfl_in = get4(&in_data, 0);
                            in_off = 4;
                            n_in = src_usable - 4;
                        }
                        Err(e) => rc = Err(e),
                    }
                }
                if !(rc.is_ok() && n_out > 0) {
                    break;
                }
            }
            if rc.is_ok() && n_rem > 0 {
                if let Some(po) = pgno_out {
                    let mut pgno_new = 0;
                    let mut new = None;
                    match self.sh.allocate_btree_page(0, BTALLOC_ANY) {
                        Ok((p, n)) => {
                            new = Some(p);
                            pgno_new = n;
                        }
                        Err(e) => rc = Err(e),
                    }
                    match po {
                        Loc::Buf(x) => put4(out_buf, x, pgno_new),
                        Loc::Page(p, x) => put4(self.sh.data_mut(p), x, pgno_new),
                    }
                    if self.sh.auto_vacuum {
                        if let Some(prev) = page_out {
                            let pp = self.sh.mem(prev).pgno;
                            self.sh.ptrmap_put(&mut rc, pgno_new, ptrmap::OVERFLOW2, pp);
                        }
                    }
                    if let Some(prev) = page_out.take() {
                        self.sh.release(prev);
                    }
                    page_out = new;
                    if let Some(p) = page_out {
                        put4(self.sh.data_mut(p), 0, 0);
                        pgno_out = Some(Loc::Page(p, 0));
                        a_out = Loc::Page(p, 4);
                        n_out = (self.sh.params.usable_size - 4).min(n_rem);
                    }
                }
            }
            if !(n_rem > 0 && rc.is_ok()) {
                break;
            }
        }
        if let Some(p) = page_out {
            self.sh.release(p);
        }
        if let Some(p) = in_page {
            match src_bt {
                Some(b) => b.sh.pager.unref(p),
                None => self.sh.pager.unref(p),
            }
        }
        rc
    }

    /// `sqlite3BtreeSetVersion`: set the file-format bytes (18 and 19 of
    /// the header) to `version` (1 legacy, 2 WAL).
    pub fn set_version(&mut self, version: u8) -> Result<()> {
        self.sh.bts_flags &= !bts::NO_WAL;
        if version == 1 {
            self.sh.bts_flags |= bts::NO_WAL;
        }
        let mut rc = self.begin_trans(0).map(|_| ());
        if rc.is_ok() {
            let p1 = self.sh.page1.expect("page 1");
            let d = self.sh.data(p1);
            if d[18] != version || d[19] != version {
                rc = self.begin_trans(2).map(|_| ());
                if rc.is_ok() {
                    rc = self.sh.pager.write(p1);
                    if rc.is_ok() {
                        let d = self.sh.data_mut(p1);
                        d[18] = version;
                        d[19] = version;
                    }
                }
            }
        }
        self.sh.bts_flags &= !bts::NO_WAL;
        rc
    }

    /// `sqlite3BtreeNewDb`: reformat page 1 as an empty database.
    pub fn new_db(&mut self) -> Result<()> {
        self.sh.n_page = 0;
        self.sh.new_database()
    }

    /// `sqlite3BtreeSecureDelete`: `new_flag` 0 off, 1 on, 2 fast; a
    /// negative value only queries.  Returns the setting.
    pub fn secure_delete(&mut self, new_flag: i32) -> i32 {
        if new_flag >= 0 {
            self.sh.bts_flags &= !bts::FAST_SECURE;
            self.sh.bts_flags |= (bts::SECURE_DELETE as i32 * new_flag) as u16;
        }
        i32::from((self.sh.bts_flags & bts::FAST_SECURE) / bts::SECURE_DELETE)
    }

    /// `sqlite3BtreeMaxPageCount`
    pub fn max_page_count(&mut self, mx_page: Pgno) -> Pgno {
        self.sh.pager.max_page_count(mx_page)
    }

    /// `sqlite3BtreeCheckpoint`: checkpoint the WAL.  Returns the frames
    /// in the log and the frames checkpointed.
    pub fn checkpoint(&mut self, mode: i32) -> (Result<()>, i32, i32) {
        if self.sh.in_transaction != trans::NONE {
            return (Err(ErrorCode::LOCKED), -1, -1);
        }
        let interrupt = self.db.interrupt.clone();
        self.sh.pager.checkpoint_interruptible(mode, interrupt)
    }

    /// `sqlite3BtreeIsReadonly`
    pub fn is_readonly(&self) -> bool {
        self.sh.bts_flags & bts::READ_ONLY != 0
    }

    /// `sqlite3BtreeIsInBackup`
    pub fn is_in_backup(&self) -> bool {
        self.n_backup != 0
    }

    /// `sqlite3BtreeClearCache`: drop unused pages from the cache.
    pub fn clear_cache(&mut self) {
        if self.sh.in_transaction == trans::NONE {
            self.sh.pager.clear_cache();
        }
    }

    /// `sqlite3BtreeConnectionCount`: connections sharing this b-tree
    /// (always 1: there is no shared cache).
    pub fn connection_count(&self) -> i32 {
        1
    }
}
