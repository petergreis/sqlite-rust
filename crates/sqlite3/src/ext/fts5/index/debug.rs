//! The debugging aids of `fts5_index.c` (built in C with `SQLITE_TEST` or
//! `SQLITE_FTS5_DEBUG`): what `fts5_decode()` and the `fts5_structure`
//! table show of the records of a `%_data` table.

use super::{
    AVERAGES_ROWID, DATA_DLI_B, DATA_HEIGHT_B, DATA_ID_B, DATA_PAGE_B, DATA_ZERO_PADDING, DlidxLvl,
    Fts5Data, Structure, at, get_u16, get_u32, get_u64, gv, gv32,
};
use crate::error::ErrorCode;

/// `FTS5_CORRUPT`
const CORRUPT: ErrorCode = ErrorCode::CORRUPT_VTAB;

/// `fts5DecodeRowid`: (tombstone, segid, dlidx, height, pgno).
fn decode_rowid(mut r: i64) -> (bool, i32, bool, i32, i32) {
    let pgno = (r & ((1i64 << DATA_PAGE_B) - 1)) as i32;
    r >>= DATA_PAGE_B;
    let height = (r & ((1i64 << DATA_HEIGHT_B) - 1)) as i32;
    r >>= DATA_HEIGHT_B;
    let dlidx = r & 1 != 0;
    r >>= DATA_DLI_B;
    let segid = (r & ((1i64 << DATA_ID_B) - 1)) as i32;
    r >>= DATA_ID_B;
    (r & 1 != 0, segid, dlidx, height, pgno)
}

/// `fts5DebugRowid`
fn debug_rowid(s: &mut Vec<u8>, key: i64) {
    let (tomb, segid, dlidx, height, pgno) = decode_rowid(key);
    if segid == 0 {
        if key == AVERAGES_ROWID {
            s.extend_from_slice(b"{averages} ");
        } else {
            s.extend_from_slice(b"{structure}");
        }
    } else {
        s.extend_from_slice(
            format!(
                "{{{}{}segid={segid} h={height} pgno={pgno}}}",
                if dlidx { "dlidx " } else { "" },
                if tomb { "tombstone " } else { "" },
            )
            .as_bytes(),
        );
    }
}

/// `fts5DebugStructure`
fn debug_structure(s: &mut Vec<u8>, p: &Structure) {
    for (i_lvl, lvl) in p.levels.iter().enumerate() {
        s.extend_from_slice(
            format!(
                " {{lvl={i_lvl} nMerge={} nSeg={}",
                lvl.n_merge,
                lvl.segs.len()
            )
            .as_bytes(),
        );
        for sg in &lvl.segs {
            s.extend_from_slice(
                format!(
                    " {{id={} leaves={}..{}",
                    sg.i_segid, sg.pgno_first, sg.pgno_last
                )
                .as_bytes(),
            );
            if sg.i_origin1 as i64 > 0 {
                s.extend_from_slice(
                    format!(" origin={}..{}", sg.i_origin1 as i64, sg.i_origin2 as i64).as_bytes(),
                );
            }
            s.push(b'}');
        }
        s.push(b'}');
    }
}

/// `fts5DecodePoslist`: the varints of `a[i..i+n]`; the bytes read.
fn decode_poslist(s: &mut Vec<u8>, a: &[u8], i: usize, n: isize) -> usize {
    let mut off = 0usize;
    while (off as isize) < n {
        let (v, k) = gv32(a, i + off);
        off += k;
        s.extend_from_slice(format!(" {v}").as_bytes());
    }
    off
}

/// `fts5DecodeDoclist`
fn decode_doclist(s: &mut Vec<u8>, a: &[u8], i: usize, n: isize) -> usize {
    let mut docid: i64 = 0;
    let mut off = 0usize;
    if n > 0 {
        let (v, k) = gv(a, i);
        off = k;
        docid = v as i64;
        s.extend_from_slice(format!(" id={docid}").as_bytes());
    }
    while (off as isize) < n {
        let (k, n_pos, b_del) = super::iter::get_poslist_size(a, i + off);
        off += k;
        s.extend_from_slice(format!(" nPos={n_pos}{}", if b_del { "*" } else { "" }).as_bytes());
        off += decode_poslist(s, a, i + off, (n - off as isize).min(n_pos as isize));
        if (off as isize) < n {
            let (v, k) = gv(a, i + off);
            off += k;
            docid = docid.wrapping_add(v as i64);
            s.extend_from_slice(format!(" id={docid}").as_bytes());
        }
    }
    off
}

/// `fts5DecodeRowidList`
fn decode_rowid_list(s: &mut Vec<u8>, a: &[u8], start: usize, n: isize) {
    let mut i = 0isize;
    let mut rowid: i64 = 0;
    while i < n {
        let (v, k) = gv(a, start + i as usize);
        i += k as isize;
        rowid = rowid.wrapping_add(v as i64);
        let mut app = "";
        if i < n && at(a, start + i as usize) == 0 {
            i += 1;
            if i < n && at(a, start + i as usize) == 0 {
                i += 1;
                app = "+";
            } else {
                app = "*";
            }
        }
        s.extend_from_slice(format!(" {rowid}{app}").as_bytes());
    }
}

/// `fts5BufferAppendTerm`: NULs as `\0`.
fn append_term(s: &mut Vec<u8>, term: &[u8]) {
    for &c in term {
        if c == 0 {
            s.extend_from_slice(b"\\0");
        } else {
            s.push(c);
        }
    }
}

/// `fts5DecodeFunction`: `fts5_decode(ROWID, BLOB)` (`detail_none` for
/// `fts5_decode_none()`).
pub(crate) fn decode(rowid: i64, blob: &[u8], detail_none: bool) -> Result<Vec<u8>, ErrorCode> {
    let n = blob.len();
    let mut a = blob.to_vec();
    a.resize(n + DATA_ZERO_PADDING, 0);
    let mut s = Vec::new();
    let (tomb, segid, dlidx, _height, pgno) = decode_rowid(rowid);
    debug_rowid(&mut s, rowid);
    if dlidx {
        let mut lvl = DlidxLvl {
            data: Some(Fts5Data {
                p: a.clone(),
                nn: n,
                sz_leaf: 0,
            }),
            i_leaf_pgno: pgno,
            ..DlidxLvl::default()
        };
        lvl.next();
        while !lvl.b_eof {
            s.extend_from_slice(format!(" {}({})", lvl.i_leaf_pgno, lvl.i_rowid).as_bytes());
            lvl.next();
        }
    } else if tomb {
        let n_elem = get_u32(&a[4..]);
        let sz_key = if at(blob, 0) == 4 || at(blob, 0) == 8 {
            usize::from(at(blob, 0))
        } else {
            8
        };
        let n_slot = (n as isize - 8) / sz_key as isize;
        s.extend_from_slice(format!(" nElem={}", n_elem as i32).as_bytes());
        if at(blob, 1) != 0 {
            s.extend_from_slice(b" 0");
        }
        for ii in 0..n_slot.max(0) as usize {
            let off = 8 + ii * sz_key;
            let raw = &a[off.min(a.len())..];
            let v = if sz_key == 4 {
                u64::from(get_u32(raw))
            } else {
                get_u64(raw)
            };
            if v != 0 {
                s.extend_from_slice(format!(" {}", v as i64).as_bytes());
            }
        }
    } else if segid == 0 {
        if rowid == AVERAGES_ROWID {
            // fts5DecodeAverages
            let mut i = 0;
            let mut space = "";
            while i < n {
                let (v, k) = gv(&a, i);
                i += k;
                s.extend_from_slice(format!("{space}{}", v as i32).as_bytes());
                space = " ";
            }
        } else {
            // fts5DecodeStructure
            let (_, p) = Structure::decode(&a, n)?;
            debug_structure(&mut s, &p);
        }
    } else if detail_none {
        let sz_leaf = usize::from(get_u16(&a[2..]));
        let mut i_pgidx = sz_leaf;
        let mut term: Vec<u8> = Vec::new();
        let mut n_keep = 0usize;
        let mut i_term_off: isize;
        if sz_leaf < n {
            let (v, k) = gv32(&a, i_pgidx);
            i_pgidx += k;
            i_term_off = v as isize;
        } else {
            i_term_off = sz_leaf as isize;
        }
        decode_rowid_list(&mut s, &a, 4, i_term_off - 4);
        let mut i_off = i_term_off;
        while i_off < sz_leaf as isize {
            let (n_append, k) = gv32(&a, i_off as usize);
            i_off += k as isize;
            term.truncate(n_keep);
            let st = i_off as usize;
            let end = (st + n_append.max(0) as usize).min(a.len());
            term.extend_from_slice(&a[st.min(end)..end]);
            s.extend_from_slice(b" term=");
            append_term(&mut s, &term);
            i_off += n_append as isize;
            if i_pgidx < n {
                let (v, k) = gv32(&a, i_pgidx);
                i_pgidx += k;
                i_term_off += v as isize;
            } else {
                i_term_off = sz_leaf as isize;
            }
            if i_term_off > sz_leaf as isize {
                return Err(CORRUPT);
            }
            decode_rowid_list(&mut s, &a, i_off.max(0) as usize, i_term_off - i_off);
            i_off = i_term_off;
            if i_off < sz_leaf as isize {
                let (v, k) = gv32(&a, i_off as usize);
                i_off += k as isize;
                n_keep = v.max(0) as usize;
            }
        }
    } else {
        if n < 4 {
            return Ok(b"corrupt".to_vec());
        }
        let i_rowid_off = usize::from(get_u16(&a));
        let sz_leaf = usize::from(get_u16(&a[2..]));
        let mut i_pgidx = sz_leaf;
        let mut i_term_off = 0usize;
        if i_pgidx < n {
            i_term_off = gv32(&a, i_pgidx).0 as usize;
        } else if i_pgidx > n {
            return Err(CORRUPT);
        }
        let i_off = if i_rowid_off != 0 {
            i_rowid_off
        } else if i_term_off != 0 {
            i_term_off
        } else {
            sz_leaf
        };
        if i_off > n {
            return Err(CORRUPT);
        }
        decode_poslist(&mut s, &a, 4, i_off as isize - 4);
        let n_doclist =
            (if i_term_off != 0 { i_term_off } else { sz_leaf }) as isize - i_off as isize;
        if n_doclist + i_off as isize > n as isize {
            return Err(CORRUPT);
        }
        decode_doclist(&mut s, &a, i_off, n_doclist);
        let mut term: Vec<u8> = Vec::new();
        let mut i_pgidx_prev = 0usize;
        while i_pgidx < n {
            let b_first = i_pgidx == sz_leaf;
            let (v, k) = gv32(&a, i_pgidx);
            i_pgidx += k;
            i_pgidx_prev = i_pgidx_prev.wrapping_add(v as usize);
            let mut i_off = i_pgidx_prev;
            let i_end = if i_pgidx < n {
                i_pgidx_prev.wrapping_add(gv32(&a, i_pgidx).0 as usize)
            } else {
                sz_leaf
            };
            if i_end > sz_leaf {
                return Err(CORRUPT);
            }
            if !b_first {
                let (v, k) = gv32(&a, i_off);
                i_off += k;
                if v as isize > term.len() as isize {
                    return Err(CORRUPT);
                }
                term.truncate(v.max(0) as usize);
            }
            let (n_byte, k) = gv32(&a, i_off);
            i_off += k;
            if i_off as isize + n_byte as isize > n as isize {
                return Err(CORRUPT);
            }
            term.extend_from_slice(&a[i_off..i_off + n_byte.max(0) as usize]);
            i_off += n_byte.max(0) as usize;
            s.extend_from_slice(b" term=");
            append_term(&mut s, &term);
            let _ = decode_doclist(&mut s, &a, i_off, i_end as isize - i_off as isize);
        }
    }
    Ok(s)
}

/// A row of the `fts5_structure` table: level, segment, merge, segid,
/// leaf1, leaf2, loc1, loc2, npgtombstone, nentrytombstone, nentry.
pub(crate) type StructRow = [i64; 11];

/// The rows of `fts5_structure(BLOB)` (`fts5structFilterMethod`).
pub(crate) fn structure_rows(blob: &[u8]) -> Result<Vec<StructRow>, ErrorCode> {
    let mut a = blob.to_vec();
    a.resize(blob.len() + DATA_ZERO_PADDING, 0);
    let (_, p) = Structure::decode(&a, blob.len())?;
    let mut rows = Vec::new();
    for (i_lvl, lvl) in p.levels.iter().enumerate() {
        for (i_seg, sg) in lvl.segs.iter().enumerate() {
            rows.push([
                i_lvl as i64,
                i_seg as i64,
                i64::from((i_seg as i32) < lvl.n_merge),
                i64::from(sg.i_segid),
                i64::from(sg.pgno_first),
                i64::from(sg.pgno_last),
                sg.i_origin1 as i64,
                sg.i_origin2 as i64,
                i64::from(sg.n_pg_tombstone),
                sg.n_entry_tombstone as i64,
                sg.n_entry as i64,
            ]);
        }
    }
    Ok(rows)
}

/// `FTS5_SEGMENT_ROWID` for `fts5_rowid('segment', SEGID, PGNO)`.
pub(crate) fn segment_rowid(segid: i32, pgno: i32) -> i64 {
    super::segment_rowid(segid, pgno)
}
