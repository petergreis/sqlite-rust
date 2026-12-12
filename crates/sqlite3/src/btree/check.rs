//! `sqlite3BtreeIntegrityCheck` and its helpers (`checkTreePage`,
//! `checkList`, `checkPtrmap`, `checkRef`, the coverage heap).
//!
//! The messages are C's, word for word, so `PRAGMA integrity_check` will
//! report exactly what C reports.

use super::*;

/// What [`Btree::integrity_check`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IntegrityReport {
    /// `sCheck.rc`: `SQLITE_NOMEM` or `SQLITE_INTERRUPT` if the check could
    /// not finish; otherwise OK, whatever problems were found.
    pub rc: Result<()>,
    /// The number of problems found (`*pnErr`).
    pub n_err: i32,
    /// The problems, one per line (`*pzOut`); `None` if there were none.
    pub msg: Option<String>,
    /// The number of entries in each b-tree checked (`aCnt`).
    pub n_row: Vec<i64>,
}

/// `IntegrityCk`
struct Ck {
    n_ck_page: Pgno,
    pg_ref: Vec<u8>,
    mx_err: i32,
    n_err: i32,
    rc: Result<()>,
    msg: String,
    has_msg: bool,
    /// `zPfx` with `v0`, `v1`, `v2`.
    pfx: Option<&'static str>,
    v0: u32,
    v1: u32,
    v2: u32,
    n_above: i32,
    n_row: i64,
    heap: Vec<u32>,
}

/// Expand C's `%u` prefixes: each `%u` takes the next of `v0`, `v1`, `v2`.
fn expand_prefix(fmt: &str, v: [u32; 3]) -> String {
    let mut out = String::new();
    let mut k = 0;
    let mut rest = fmt;
    while let Some(i) = rest.find("%u") {
        out.push_str(&rest[..i]);
        out.push_str(&v[k.min(2)].to_string());
        k += 1;
        rest = &rest[i + 2..];
    }
    out.push_str(rest);
    out
}

impl Ck {
    /// `checkAppendMsg`
    fn append(&mut self, text: String) {
        if self.mx_err == 0 {
            return;
        }
        self.mx_err -= 1;
        self.n_err += 1;
        if self.has_msg {
            self.msg.push('\n');
        }
        if let Some(p) = self.pfx {
            self.msg
                .push_str(&expand_prefix(p, [self.v0, self.v1, self.v2]));
        }
        self.msg.push_str(&text);
        self.has_msg = true;
    }

    fn get_ref(&self, pg: Pgno) -> bool {
        self.pg_ref[(pg / 8) as usize] & (1 << (pg & 7)) != 0
    }

    fn set_ref(&mut self, pg: Pgno) {
        self.pg_ref[(pg / 8) as usize] |= 1 << (pg & 7);
    }

    /// `checkRef`: true if the page cannot be used (and says why).
    fn check_ref(&mut self, pg: Pgno) -> bool {
        if pg > self.n_ck_page || pg == 0 {
            self.append(format!("invalid page number {pg}"));
            return true;
        }
        if self.get_ref(pg) {
            self.append(format!("2nd reference to page {pg}"));
            return true;
        }
        self.set_ref(pg);
        false
    }
}

/// `btreeHeapInsert`
fn heap_insert(h: &mut [u32], x: u32) {
    h[0] += 1;
    let mut i = h[0] as usize;
    h[i] = x;
    loop {
        let j = i / 2;
        if j == 0 || h[j] <= h[i] {
            break;
        }
        h.swap(i, j);
        i = j;
    }
}

/// `btreeHeapPull`
fn heap_pull(h: &mut [u32]) -> Option<u32> {
    let x = h[0] as usize;
    if x == 0 {
        return None;
    }
    let out = h[1];
    h[1] = h[x];
    h[x] = 0xffff_ffff;
    h[0] -= 1;
    let mut i = 1;
    loop {
        let mut j = i * 2;
        if j > h[0] as usize {
            break;
        }
        if h[j] > h[j + 1] {
            j += 1;
        }
        if h[i] < h[j] {
            break;
        }
        h.swap(i, j);
        i = j;
    }
    Some(out)
}

impl Btree {
    /// `checkPtrmap`
    fn check_ptrmap(&mut self, ck: &mut Ck, child: Pgno, e_type: u8, parent: Pgno) {
        match self.sh.ptrmap_get(child) {
            Err(_) => ck.append(format!("Failed to read ptrmap key={child}")),
            Ok((t, p)) => {
                if t != e_type || p != parent {
                    ck.append(format!(
                        "Bad ptr map entry key={child} expected=({e_type},{parent}) got=({t},{p})"
                    ));
                }
            }
        }
    }

    /// `checkList`: walk a freelist (`is_free_list`) or an overflow chain
    /// of `n` pages starting at `i_page`.
    fn check_list(&mut self, ck: &mut Ck, is_free_list: bool, mut i_page: Pgno, mut n: u32) {
        let expected = n;
        let n_err_at_start = ck.n_err;
        while i_page != 0 && ck.mx_err != 0 {
            if ck.check_ref(i_page) {
                break;
            }
            n = n.wrapping_sub(1);
            let pg = match self.sh.pager.get(i_page, 0) {
                Ok(p) => p,
                Err(_) => {
                    ck.append(format!("failed to get page {i_page}"));
                    break;
                }
            };
            let d = self.sh.pager.data(pg).to_vec();
            if is_free_list {
                let cnt = get4(&d, 4);
                if self.sh.auto_vacuum {
                    self.check_ptrmap(ck, i_page, ptrmap::FREEPAGE, 0);
                }
                if cnt > self.sh.params.usable_size / 4 - 2 {
                    ck.append(format!("freelist leaf count too big on page {i_page}"));
                    n = n.wrapping_sub(1);
                } else {
                    for i in 0..cnt as usize {
                        let free = get4(&d, 8 + i * 4);
                        if self.sh.auto_vacuum {
                            self.check_ptrmap(ck, free, ptrmap::FREEPAGE, 0);
                        }
                        ck.check_ref(free);
                    }
                    n = n.wrapping_sub(cnt);
                }
            } else if self.sh.auto_vacuum && n > 0 {
                let i = get4(&d, 0);
                self.check_ptrmap(ck, i, ptrmap::OVERFLOW2, i_page);
            }
            i_page = get4(&d, 0);
            self.sh.pager.unref(pg);
        }
        if n != 0 && n_err_at_start == ck.n_err {
            ck.append(format!(
                "{} is {} but should be {}",
                if is_free_list {
                    "size"
                } else {
                    "overflow list length"
                },
                expected.wrapping_sub(n),
                expected
            ));
        }
    }

    /// `checkTreePage`: check the b-tree page `i_page` and everything
    /// below it.  Returns the depth of the tree (leaves are 1).  Keys
    /// must be below `max_key`; the smallest key found goes to
    /// `min_key`.
    fn check_tree_page(
        &mut self,
        ck: &mut Ck,
        i_page: Pgno,
        min_key: &mut i64,
        mut max_key: i64,
    ) -> i32 {
        if ck.mx_err == 0 {
            return 0;
        }
        if i_page == 0 {
            return 0;
        }
        if ck.check_ref(i_page) {
            return 0;
        }
        let saved = (ck.pfx, ck.v1, ck.v2);
        ck.pfx = Some("Tree %u page %u: ");
        ck.v1 = i_page;
        ck.n_above += 1;
        let mut depth: i32 = -1;
        let mut page = None;
        let mut saved_is_init = false;
        let mut do_coverage_check = true;
        'check: {
            let pg = match self.sh.get_page(i_page, 0) {
                Ok(p) => p,
                Err(e) => {
                    ck.append(format!("unable to get the page. error code={}", e.0));
                    break 'check;
                }
            };
            page = Some(pg);
            if ck.n_above > BTCURSOR_MAX_DEPTH as i32 {
                ck.append(format!("btree depth exceeds {BTCURSOR_MAX_DEPTH}"));
                break 'check;
            }
            let usable = self.sh.params.usable_size;
            {
                let Page { data, extra, .. } = self.sh.pager.page_mut(pg);
                saved_is_init = extra.is_init;
                extra.is_init = false;
                // The check turns SQLITE_CellSizeCk off while it runs.
                let csc = extra.bt.cell_size_check;
                extra.bt.cell_size_check = false;
                let r = extra.init(data);
                extra.bt.cell_size_check = csc;
                if let Err(e) = r {
                    ck.append(format!("btreeInitPage() returns error code {}", e.0));
                    break 'check;
                }
                if extra.compute_free_space(data).is_err() {
                    ck.append("free space corruption".to_owned());
                    break 'check;
                }
            }
            let m = self.sh.mem(pg).clone();
            let data = self.sh.data(pg).to_vec();
            let hdr = m.hdr_offset as usize;
            ck.pfx = Some("Tree %u page %u cell %u: ");
            let content_offset = get2_not_zero(&data, hdr + 5);
            let n_cell = get2(&data, hdr + 3) as i32;
            if m.leaf || !m.int_key {
                ck.n_row += i64::from(n_cell);
            }
            let cell_start = hdr + 12 - 4 * usize::from(m.leaf);
            let mut key_can_be_equal = true;
            if !m.leaf {
                let pgno = get4(&data, hdr + 8);
                if self.sh.auto_vacuum {
                    ck.pfx = Some("Tree %u page %u right child: ");
                    self.check_ptrmap(ck, pgno, ptrmap::BTREE, i_page);
                }
                let mk = max_key;
                depth = self.check_tree_page(ck, pgno, &mut max_key, mk);
                key_can_be_equal = false;
            } else {
                ck.heap[0] = 0;
            }
            let mut i = n_cell - 1;
            while i >= 0 && ck.mx_err != 0 {
                ck.v2 = i as u32;
                let pc = get2(&data, cell_start + 2 * i as usize);
                i -= 1;
                if pc < content_offset || pc > usable - 4 {
                    ck.append(format!(
                        "Offset {pc} out of range {content_offset}..{}",
                        usable - 4
                    ));
                    do_coverage_check = false;
                    continue;
                }
                let info = m.parse_cell(&data, pc as usize);
                if pc + u32::from(info.n_size) > usable {
                    ck.append("Extends off end of page".to_owned());
                    do_coverage_check = false;
                    continue;
                }
                if info.n_payload != 0 && rd(&data, info.payload) < 2 {
                    ck.append("Bad cell header size".to_owned());
                    do_coverage_check = false;
                    continue;
                }
                if m.int_key {
                    let bad = if key_can_be_equal {
                        info.n_key > max_key
                    } else {
                        info.n_key >= max_key
                    };
                    if bad {
                        ck.append(format!("Rowid {} out of order", info.n_key));
                    }
                    max_key = info.n_key;
                    key_can_be_equal = false;
                }
                if info.n_payload > u32::from(info.n_local) {
                    let n_page =
                        (info.n_payload - u32::from(info.n_local) + usable - 5) / (usable - 4);
                    let pgno_ovfl = get4(&data, pc as usize + info.n_size as usize - 4);
                    if self.sh.auto_vacuum {
                        self.check_ptrmap(ck, pgno_ovfl, ptrmap::OVERFLOW1, i_page);
                    }
                    self.check_list(ck, false, pgno_ovfl, n_page);
                }
                if !m.leaf {
                    let pgno = get4(&data, pc as usize);
                    if self.sh.auto_vacuum {
                        self.check_ptrmap(ck, pgno, ptrmap::BTREE, i_page);
                    }
                    let mk = max_key;
                    let d2 = self.check_tree_page(ck, pgno, &mut max_key, mk);
                    key_can_be_equal = false;
                    if d2 != depth {
                        ck.append("Child page depth differs".to_owned());
                        depth = d2;
                    }
                } else {
                    heap_insert(&mut ck.heap, (pc << 16) | (pc + u32::from(info.n_size) - 1));
                }
            }
            *min_key = max_key;
            ck.pfx = None;
            if do_coverage_check && ck.mx_err > 0 {
                if !m.leaf {
                    ck.heap[0] = 0;
                    let mut i = n_cell - 1;
                    while i >= 0 {
                        let pc = get2(&data, cell_start + i as usize * 2);
                        let size = u32::from(m.cell_size_ptr(&data, pc as usize));
                        heap_insert(&mut ck.heap, (pc << 16) | (pc + size).wrapping_sub(1));
                        i -= 1;
                    }
                }
                let mut i = get2(&data, hdr + 1);
                while i > 0 {
                    let size = get2(&data, i as usize + 2);
                    heap_insert(&mut ck.heap, (i << 16) | (i + size).wrapping_sub(1));
                    i = get2(&data, i as usize);
                }
                let mut n_frag: u32 = 0;
                let mut prev = content_offset.wrapping_sub(1);
                while let Some(x) = heap_pull(&mut ck.heap) {
                    if (prev & 0xffff) >= (x >> 16) {
                        ck.append(format!(
                            "Multiple uses for byte {} of page {i_page}",
                            x >> 16
                        ));
                        break;
                    }
                    n_frag =
                        n_frag.wrapping_add((x >> 16).wrapping_sub(prev & 0xffff).wrapping_sub(1));
                    prev = x;
                }
                n_frag = n_frag.wrapping_add(usable.wrapping_sub(prev & 0xffff).wrapping_sub(1));
                if ck.heap[0] == 0 && n_frag != u32::from(data[hdr + 7]) {
                    ck.append(format!(
                        "Fragmentation of {n_frag} bytes reported as {} on page {i_page}",
                        data[hdr + 7]
                    ));
                }
            }
        }
        if let Some(pg) = page {
            if !do_coverage_check {
                self.sh.pager.extra_mut(pg).is_init = saved_is_init;
            }
            self.sh.release(pg);
        }
        ck.pfx = saved.0;
        ck.v1 = saved.1;
        ck.v2 = saved.2;
        ck.n_above -= 1;
        depth + 1
    }

    /// `sqlite3BtreeIntegrityCheck`: check the b-trees rooted at `roots`
    /// (and, unless `roots[0]` is 0, the freelist and that every page is
    /// used exactly once), reporting at most `mx_err` problems.  Needs a
    /// read transaction.
    pub fn integrity_check(&mut self, roots: &[Pgno], mx_err: i32) -> IntegrityReport {
        let mut partial = false;
        let mut ck_freelist = true;
        if roots.first() == Some(&0) {
            partial = true;
            if roots.get(1) != Some(&1) {
                ck_freelist = false;
            }
        }
        let n_ck_page = self.sh.n_page;
        let mut ck = Ck {
            n_ck_page,
            pg_ref: vec![0u8; n_ck_page as usize / 8 + 1],
            mx_err,
            n_err: 0,
            rc: Ok(()),
            msg: String::new(),
            has_msg: false,
            pfx: None,
            v0: 0,
            v1: 0,
            v2: 0,
            n_above: 0,
            n_row: 0,
            heap: vec![0u32; self.sh.params.page_size as usize / 2],
        };
        let mut n_row = vec![0i64; roots.len()];
        if n_ck_page != 0 {
            let pbp = self.sh.pending_byte_page();
            if pbp <= n_ck_page {
                ck.set_ref(pbp);
            }
            let p1 = self.sh.page1.expect("integrity_check needs a transaction");
            if ck_freelist {
                ck.pfx = Some("Freelist: ");
                let d = self.sh.data(p1);
                let (first, n) = (get4(d, 32), get4(d, 36));
                self.check_list(&mut ck, true, first, n);
                ck.pfx = None;
            }
            if !partial {
                let d = self.sh.data(p1);
                if self.sh.auto_vacuum {
                    let mx = roots.iter().copied().max().unwrap_or(0);
                    let mx_in_hdr = get4(d, 52);
                    if mx != mx_in_hdr {
                        ck.append(format!(
                            "max rootpage ({mx}) disagrees with header ({mx_in_hdr})"
                        ));
                    }
                } else if get4(d, 64) != 0 {
                    ck.append("incremental_vacuum enabled with a max rootpage of zero".to_owned());
                }
            }
            for (i, &root) in roots.iter().enumerate() {
                if ck.mx_err == 0 {
                    break;
                }
                ck.n_row = 0;
                if root != 0 {
                    if self.sh.auto_vacuum && root > 1 && !partial {
                        self.check_ptrmap(&mut ck, root, ptrmap::ROOTPAGE, 0);
                    }
                    ck.v0 = root;
                    let mut not_used = 0;
                    self.check_tree_page(&mut ck, root, &mut not_used, i64::MAX);
                }
                n_row[i] = ck.n_row;
            }
            if !partial {
                let mut i = 1;
                while i <= n_ck_page && ck.mx_err != 0 {
                    let is_ptrmap = self.sh.ptrmap_pageno(i) == i && self.sh.auto_vacuum;
                    if !ck.get_ref(i) && !is_ptrmap {
                        ck.append(format!("Page {i}: never used"));
                    }
                    if ck.get_ref(i) && is_ptrmap {
                        ck.append(format!("Page {i}: pointer map referenced"));
                    }
                    i += 1;
                }
            }
        }
        IntegrityReport {
            rc: ck.rc,
            n_err: ck.n_err,
            msg: if ck.n_err == 0 { None } else { Some(ck.msg) },
            // (An empty database is not checked: C leaves the counts as
            // they were.)
            n_row: if n_ck_page == 0 { Vec::new() } else { n_row },
        }
    }
}
