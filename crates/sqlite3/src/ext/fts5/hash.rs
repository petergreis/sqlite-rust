//! `fts5_hash.c`: the in-memory table of terms and doclists that collects
//! a transaction's writes before they are flushed to a new segment.

use super::config::{DETAIL_FULL, DETAIL_NONE};
use super::{put_varint, varint_len};

/// `sizeof(Fts5HashEntry)` on a 64-bit build: counted into the memory
/// used, as C counts it, so that the table fills (and is flushed) at the
/// same point.
const ENTRY_HDR: usize = 48;

/// `Fts5HashEntry`
#[derive(Debug)]
struct Entry {
    /// `fts5EntryKey`: the index byte, then the term.
    key: Vec<u8>,
    /// The doclist (C's bytes after the key).
    data: Vec<u8>,
    /// `iSzPoslist`: where in `data` the size of the current position
    /// list goes (0 for none: C's offset is never 0 when set).
    i_sz_poslist: Option<usize>,
    b_del: bool,
    b_content: bool,
    i_col: i16,
    i_pos: i32,
    i_rowid: i64,
}

impl Entry {
    /// C's `nData`: the size of the entry, header and key included.
    fn n_data(&self) -> usize {
        ENTRY_HDR + self.key.len() + self.data.len()
    }
}

/// `Fts5Hash`
#[derive(Debug)]
pub(crate) struct Fts5Hash {
    e_detail: i32,
    /// The entries (C's chains of `aSlot`, here a map by key).
    entries: std::collections::HashMap<Vec<u8>, Entry>,
    /// `pScan`: the keys of a scan, in order, and the position in them.
    scan: Vec<Vec<u8>>,
    scan_pos: usize,
}

/// `fts5HashAddPoslistSize`: complete the size of the last position list
/// of `p`, in `buf` (the entry's own data, or a copy of it at `base`).
/// Returns how many bytes were added.
fn add_poslist_size(e_detail: i32, p: &Entry, buf: &mut Vec<u8>, base: usize) -> usize {
    let Some(isz) = p.i_sz_poslist else {
        return 0;
    };
    let n0 = buf.len();
    if e_detail == DETAIL_NONE {
        if p.b_del {
            buf.push(0x00);
            if p.b_content {
                buf.push(0x00);
            }
        }
    } else {
        let n_sz = buf.len() - (base + isz) - 1;
        let n_pos = (n_sz * 2 + usize::from(p.b_del)) as u32;
        if n_pos <= 127 {
            buf[base + isz] = n_pos as u8;
        } else {
            let n_byte = varint_len(n_pos);
            let mut v = [0u8; 9];
            let k = put_varint(&mut v, u64::from(n_pos));
            debug_assert_eq!(k, n_byte);
            buf.splice(base + isz..base + isz + 1, v[..k].iter().copied());
        }
    }
    buf.len() - n0
}

impl Fts5Hash {
    /// `sqlite3Fts5HashNew`
    pub(crate) fn new(e_detail: i32) -> Fts5Hash {
        Fts5Hash {
            e_detail,
            entries: std::collections::HashMap::new(),
            scan: Vec::new(),
            scan_pos: 0,
        }
    }

    /// `sqlite3Fts5HashClear`
    pub(crate) fn clear(&mut self) {
        self.entries.clear();
        self.scan.clear();
        self.scan_pos = 0;
    }

    /// `sqlite3Fts5HashIsEmpty`
    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// `fts5HashAddPoslistSize` on an entry itself.
    fn finish_poslist(e_detail: i32, p: &mut Entry) {
        let mut data = std::mem::take(&mut p.data);
        add_poslist_size(e_detail, p, &mut data, 0);
        p.data = data;
        p.i_sz_poslist = None;
        p.b_del = false;
        p.b_content = false;
    }

    /// `sqlite3Fts5HashWrite`: add a token at (`i_rowid`, `i_col`,
    /// `i_pos`) to the doclist of `b_byte` + `token` (a negative `i_col`
    /// marks a delete).  `n_byte` counts the memory used.
    pub(crate) fn write(
        &mut self,
        i_rowid: i64,
        i_col: i32,
        mut i_pos: i32,
        b_byte: u8,
        token: &[u8],
        n_byte: &mut i64,
    ) {
        let e_detail = self.e_detail;
        let mut b_new = e_detail == DETAIL_FULL;
        let mut key = Vec::with_capacity(token.len() + 1);
        key.push(b_byte);
        key.extend_from_slice(token);
        let mut n_incr: i64 = 0;
        let p = match self.entries.get_mut(&key) {
            Some(p) => {
                n_incr -= p.n_data() as i64;
                p
            }
            None => {
                let mut e = Entry {
                    key: key.clone(),
                    data: Vec::with_capacity(64),
                    i_sz_poslist: None,
                    b_del: false,
                    b_content: false,
                    i_col: 0,
                    i_pos: 0,
                    i_rowid,
                };
                super::append_varint(&mut e.data, i_rowid);
                e.i_sz_poslist = Some(e.data.len());
                if e_detail != DETAIL_NONE {
                    e.data.push(0);
                    e.i_col = if e_detail == DETAIL_FULL { 0 } else { -1 };
                }
                self.entries.entry(key).or_insert(e)
            }
        };
        if i_rowid != p.i_rowid {
            let diff = (i_rowid as u64).wrapping_sub(p.i_rowid as u64);
            Self::finish_poslist(e_detail, p);
            crate::util::varint::push_varint(&mut p.data, diff);
            p.i_rowid = i_rowid;
            b_new = true;
            p.i_sz_poslist = Some(p.data.len());
            if e_detail != DETAIL_NONE {
                p.data.push(0);
                p.i_col = if e_detail == DETAIL_FULL { 0 } else { -1 };
                p.i_pos = 0;
            }
        }
        if i_col >= 0 {
            if e_detail == DETAIL_NONE {
                p.b_content = true;
            } else {
                if i_col != i32::from(p.i_col) {
                    if e_detail == DETAIL_FULL {
                        p.data.push(0x01);
                        super::append_varint(&mut p.data, i64::from(i_col));
                        p.i_col = i_col as i16;
                        p.i_pos = 0;
                    } else {
                        b_new = true;
                        i_pos = i_col;
                        p.i_col = i_col as i16;
                    }
                }
                if b_new {
                    super::append_varint(&mut p.data, i64::from(i_pos - p.i_pos + 2));
                    p.i_pos = i_pos;
                }
            }
        } else {
            p.b_del = true;
        }
        n_incr += p.n_data() as i64;
        *n_byte += n_incr;
    }

    /// `sqlite3Fts5HashQuery`: a copy of the doclist of `term` (index byte
    /// first), after `n_pre` zero bytes for the caller, or `None`.
    pub(crate) fn query(&self, n_pre: usize, term: &[u8]) -> Option<Vec<u8>> {
        let p = self.entries.get(term)?;
        let mut out = vec![0u8; n_pre];
        out.extend_from_slice(&p.data);
        add_poslist_size(self.e_detail, p, &mut out, n_pre);
        Some(out)
    }

    /// `sqlite3Fts5HashScanInit` (`fts5HashEntrySort`): scan the terms
    /// that start with `prefix` (all for `None`), in order.
    pub(crate) fn scan_init(&mut self, prefix: Option<&[u8]>) {
        let mut keys: Vec<Vec<u8>> = self
            .entries
            .keys()
            .filter(|k| prefix.map_or(true, |t| k.len() >= t.len() && k[..t.len()] == *t))
            .cloned()
            .collect();
        keys.sort();
        self.scan = keys;
        self.scan_pos = 0;
    }

    /// `sqlite3Fts5HashScanNext`
    pub(crate) fn scan_next(&mut self) {
        self.scan_pos += 1;
    }

    /// `sqlite3Fts5HashScanEof`
    pub(crate) fn scan_eof(&self) -> bool {
        self.scan_pos >= self.scan.len()
    }

    /// `sqlite3Fts5HashScanEntry`: the key and doclist of the current entry
    /// (its last position list completed).
    pub(crate) fn scan_entry(&mut self) -> Option<(Vec<u8>, Vec<u8>)> {
        let key = self.scan.get(self.scan_pos)?.clone();
        let e_detail = self.e_detail;
        let p = self.entries.get_mut(&key)?;
        Self::finish_poslist(e_detail, p);
        Some((key, p.data.clone()))
    }
}
