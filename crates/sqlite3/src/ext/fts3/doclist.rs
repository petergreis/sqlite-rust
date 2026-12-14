//! Varints, position lists and doclists (`fts3.c`): the reading,
//! copying and merging the evaluation of queries does.
//!
//! C works with pointers into buffers it pads with zeros, and reads into
//! the padding at the end of a list.  Here a list is a slice and a
//! position an index; [`rd`] reads a zero past the end, as the padding
//! would give.

use crate::error::ErrorCode;

/// `FTS3_VARINT_MAX`
pub const VARINT_MAX: usize = 10;
/// `FTS3_BUFFER_PADDING`
pub const BUFFER_PADDING: usize = 8;
/// `POS_COLUMN`
pub const POS_COLUMN: u8 = 1;
/// `POS_END`
pub const POS_END: u8 = 0;
/// `POSITION_LIST_END`
pub const POSITION_LIST_END: i64 = i64::MAX;

/// The byte at `i` of `a`, or 0 past its end (C's padding).
#[inline]
pub fn rd(a: &[u8], i: usize) -> u8 {
    a.get(i).copied().unwrap_or(0)
}

/// `sqlite3Fts3PutVarint`: append `v`; its size.
pub fn put_varint(out: &mut Vec<u8>, v: i64) -> usize {
    let mut vu = v as u64;
    let start = out.len();
    loop {
        out.push(((vu & 0x7f) | 0x80) as u8);
        vu >>= 7;
        if vu == 0 {
            break;
        }
    }
    let last = out.len() - 1;
    out[last] &= 0x7f;
    out.len() - start
}

/// `sqlite3Fts3GetVarintU`: the varint at `i`, and its size.
pub fn get_varint_u(a: &[u8], i: usize) -> (u64, usize) {
    let mut p = i;
    let mut b: u64 = 0;
    let mut shift = 0;
    // (The first four bytes as C's GETVARINT steps, then up to 64 bits.)
    while shift <= 63 {
        let c = u64::from(rd(a, p));
        p += 1;
        b = b.wrapping_add((c & 0x7f) << shift);
        if c & 0x80 == 0 {
            break;
        }
        shift += 7;
    }
    (b, p - i)
}

/// `sqlite3Fts3GetVarint`
pub fn get_varint(a: &[u8], i: usize) -> (i64, usize) {
    let (v, n) = get_varint_u(a, i);
    (v as i64, n)
}

/// `sqlite3Fts3GetVarintBounded`: as [`get_varint`], with the bytes from
/// `end` on read as zero.
pub fn get_varint_bounded(a: &[u8], i: usize, end: usize) -> (i64, usize) {
    let mut p = i;
    let mut b: u64 = 0;
    let mut shift = 0;
    while shift <= 63 {
        let c = if p < end { u64::from(rd(a, p)) } else { 0 };
        p += 1;
        b = b.wrapping_add((c & 0x7f) << shift);
        if c & 0x80 == 0 {
            break;
        }
        shift += 7;
    }
    (b as i64, p - i)
}

/// `sqlite3Fts3GetVarint32` (and the `fts3GetVarint32` macro): a varint
/// of at most 5 bytes, as an `int`.
pub fn get_varint32(a: &[u8], i: usize) -> (i32, usize) {
    let mut v: u32 = u32::from(rd(a, i));
    if v & 0x80 == 0 {
        return (v as i32, 1);
    }
    v &= 0x7f;
    let b1 = u32::from(rd(a, i + 1));
    v |= b1 << 7;
    if v & 0x4000 == 0 {
        return (v as i32, 2);
    }
    v &= 0x3FFF;
    let b2 = u32::from(rd(a, i + 2));
    v |= b2 << 14;
    if v & 0x20_0000 == 0 {
        return (v as i32, 3);
    }
    v &= 0x1F_FFFF;
    let b3 = u32::from(rd(a, i + 3));
    v |= b3 << 21;
    if v & 0x1000_0000 == 0 {
        return (v as i32, 4);
    }
    v &= 0x0FFF_FFFF;
    let r = v | ((u32::from(rd(a, i + 4)) & 0x07) << 28);
    (r as i32, 5)
}

/// `sqlite3Fts3VarintLen`
pub fn varint_len(v: u64) -> usize {
    let mut v = v;
    let mut i = 0;
    loop {
        i += 1;
        v >>= 7;
        if v == 0 {
            return i;
        }
    }
}

/// `sqlite3Fts3Dequote`: remove the quotes of `z` (`[`, `'`, `"` or
/// `` ` ``), if it has some; stops at the first NUL as C.
pub fn dequote(z: &[u8]) -> Vec<u8> {
    let n = z.iter().position(|&c| c == 0).unwrap_or(z.len());
    let z = &z[..n];
    let Some(&q0) = z.first() else {
        return Vec::new();
    };
    if !matches!(q0, b'[' | b'\'' | b'"' | b'`') {
        return z.to_vec();
    }
    let quote = if q0 == b'[' { b']' } else { q0 };
    let mut out = Vec::with_capacity(n);
    let mut i = 1;
    while i < z.len() {
        if z[i] == quote {
            if rd(z, i + 1) != quote {
                break;
            }
            out.push(quote);
            i += 2;
        } else {
            out.push(z[i]);
            i += 1;
        }
    }
    out
}

/// `fts3GetDeltaVarint`: add the varint at `*p` to `*v`.
pub fn get_delta_varint(a: &[u8], p: &mut usize, v: &mut i64) {
    let (d, n) = get_varint(a, *p);
    *p += n;
    *v = v.wrapping_add(d);
}

/// `fts3PutDeltaVarint`: append `v - *prev` (never a negative delta).
pub fn put_delta_varint(out: &mut Vec<u8>, prev: &mut i64, v: i64) {
    if v.wrapping_sub(*prev) >= 0 {
        put_varint(out, v.wrapping_sub(*prev));
        *prev = v;
    }
}

/// `fts3PoslistCopy`: move `*p` past the position list there (and its
/// 0x00), copying it to `out` if given.
pub fn poslist_copy(out: Option<&mut Vec<u8>>, a: &[u8], p: &mut usize) {
    let start = *p;
    let mut e = *p;
    let mut c = 0u8;
    while rd(a, e) | c != 0 {
        c = rd(a, e) & 0x80;
        e += 1;
    }
    e += 1;
    if let Some(o) = out {
        copy_range(o, a, start, e);
    }
    *p = e;
}

/// `fts3ColumnlistCopy`: move `*p` past the column list there (to its
/// 0x00 or 0x01), copying it to `out` if given.
pub fn columnlist_copy(out: Option<&mut Vec<u8>>, a: &[u8], p: &mut usize) {
    let start = *p;
    let mut e = *p;
    let mut c = 0u8;
    while 0xFE & (rd(a, e) | c) != 0 {
        c = rd(a, e) & 0x80;
        e += 1;
    }
    if let Some(o) = out {
        copy_range(o, a, start, e);
    }
    *p = e;
}

/// Append `a[s..e]`, with zeros for the bytes past the end of `a`.
pub fn copy_range(out: &mut Vec<u8>, a: &[u8], s: usize, e: usize) {
    let have = e.min(a.len());
    if s < have {
        out.extend_from_slice(&a[s..have]);
    }
    for _ in have.max(s)..e {
        out.push(0);
    }
}

/// `fts3ReadNextPos`
pub fn read_next_pos(a: &[u8], p: &mut usize, v: &mut i64) {
    if rd(a, *p) & 0xFE != 0 {
        let (d, n) = get_varint32(a, *p);
        *p += n;
        *v = v.wrapping_add(i64::from(d)).wrapping_sub(2);
    } else {
        *v = POSITION_LIST_END;
    }
}

/// `fts3PutColNumber`: append a column marker for `i_col` (nothing for
/// column 0); its size.
pub fn put_col_number(out: &mut Vec<u8>, i_col: i32) -> usize {
    if i_col == 0 {
        return 0;
    }
    out.push(0x01);
    1 + put_varint(out, i64::from(i_col))
}

/// `fts3PoslistMerge`: the union of the position lists at `*p1` and `*p2`.
pub fn poslist_merge(
    out: &mut Vec<u8>,
    a1: &[u8],
    p1: &mut usize,
    a2: &[u8],
    p2: &mut usize,
) -> Result<(), ErrorCode> {
    while rd(a1, *p1) != 0 || rd(a2, *p2) != 0 {
        let c1 = col_at(a1, *p1)?;
        let c2 = col_at(a2, *p2)?;
        if c1 == c2 {
            let mut i1 = 0i64;
            let mut i2 = 0i64;
            let mut prev = 0i64;
            let n = put_col_number(out, c1);
            *p1 += n;
            *p2 += n;
            get_delta_varint(a1, p1, &mut i1);
            get_delta_varint(a2, p2, &mut i2);
            if i1 < 2 || i2 < 2 {
                break;
            }
            loop {
                put_delta_varint(out, &mut prev, i1.min(i2));
                prev -= 2;
                if i1 == i2 {
                    read_next_pos(a1, p1, &mut i1);
                    read_next_pos(a2, p2, &mut i2);
                } else if i1 < i2 {
                    read_next_pos(a1, p1, &mut i1);
                } else {
                    read_next_pos(a2, p2, &mut i2);
                }
                if i1 == POSITION_LIST_END && i2 == POSITION_LIST_END {
                    break;
                }
            }
        } else if c1 < c2 {
            *p1 += put_col_number(out, c1);
            columnlist_copy(Some(out), a1, p1);
        } else {
            *p2 += put_col_number(out, c2);
            columnlist_copy(Some(out), a2, p2);
        }
    }
    out.push(POS_END);
    *p1 += 1;
    *p2 += 1;
    Ok(())
}

/// The column of the column list at `p` (`0x7fffffff` at the end of the
/// position list); a corrupt column marker is an error.
fn col_at(a: &[u8], p: usize) -> Result<i32, ErrorCode> {
    match rd(a, p) {
        POS_COLUMN => {
            let (c, _) = get_varint32(a, p + 1);
            if c == 0 {
                return Err(ErrorCode::CORRUPT_VTAB);
            }
            Ok(c)
        }
        POS_END => Ok(0x7fff_ffff),
        _ => Ok(0),
    }
}

#[allow(clippy::too_many_arguments)]
/// `fts3PoslistPhraseMerge`: the positions of the list at `*p2` that are
/// `n_token` (exactly, with `is_exact`, or at most) after one at `*p1`
/// (or of `*p1`, with `save_left`), appended to `out`.  False if there
/// are none (and nothing is appended).
pub fn poslist_phrase_merge(
    out: &mut Vec<u8>,
    n_token: i32,
    save_left: bool,
    is_exact: bool,
    a1: &[u8],
    pp1: &mut usize,
    a2: &[u8],
    pp2: &mut usize,
) -> bool {
    let start = out.len();
    let mut p1 = *pp1;
    let mut p2 = *pp2;
    let mut col1 = 0i32;
    let mut col2 = 0i32;
    let n_token = i64::from(n_token);
    if rd(a1, p1) == POS_COLUMN {
        p1 += 1;
        let (c, n) = get_varint32(a1, p1);
        p1 += n;
        col1 = c;
        if col1 == 0 {
            return false;
        }
    }
    if rd(a2, p2) == POS_COLUMN {
        p2 += 1;
        let (c, n) = get_varint32(a2, p2);
        p2 += n;
        col2 = c;
        if col2 == 0 {
            return false;
        }
    }
    loop {
        if col1 == col2 {
            let mut save = Some(out.len());
            let mut prev = 0i64;
            let mut pos1 = 0i64;
            let mut pos2 = 0i64;
            if col1 != 0 {
                out.push(POS_COLUMN);
                put_varint(out, i64::from(col1));
            }
            get_delta_varint(a1, &mut p1, &mut pos1);
            pos1 -= 2;
            get_delta_varint(a2, &mut p2, &mut pos2);
            pos2 -= 2;
            if pos1 < 0 || pos2 < 0 {
                break;
            }
            loop {
                if pos2 == pos1 + n_token || (!is_exact && pos2 > pos1 && pos2 <= pos1 + n_token) {
                    let v = if save_left { pos1 } else { pos2 };
                    put_delta_varint(out, &mut prev, v + 2);
                    prev -= 2;
                    save = None;
                }
                if (!save_left && pos2 <= pos1 + n_token) || pos2 <= pos1 {
                    if rd(a2, p2) & 0xFE == 0 {
                        break;
                    }
                    get_delta_varint(a2, &mut p2, &mut pos2);
                    pos2 -= 2;
                } else {
                    if rd(a1, p1) & 0xFE == 0 {
                        break;
                    }
                    get_delta_varint(a1, &mut p1, &mut pos1);
                    pos1 -= 2;
                }
            }
            if let Some(s) = save {
                out.truncate(s);
            }
            columnlist_copy(None, a1, &mut p1);
            columnlist_copy(None, a2, &mut p2);
            if rd(a1, p1) == 0 || rd(a2, p2) == 0 {
                break;
            }
            p1 += 1;
            let (c, n) = get_varint32(a1, p1);
            p1 += n;
            col1 = c;
            p2 += 1;
            let (c, n) = get_varint32(a2, p2);
            p2 += n;
            col2 = c;
        } else if col1 < col2 {
            columnlist_copy(None, a1, &mut p1);
            if rd(a1, p1) == 0 {
                break;
            }
            p1 += 1;
            let (c, n) = get_varint32(a1, p1);
            p1 += n;
            col1 = c;
        } else {
            columnlist_copy(None, a2, &mut p2);
            if rd(a2, p2) == 0 {
                break;
            }
            p2 += 1;
            let (c, n) = get_varint32(a2, p2);
            p2 += n;
            col2 = c;
        }
    }
    poslist_copy(None, a2, &mut p2);
    poslist_copy(None, a1, &mut p1);
    *pp1 = p1;
    *pp2 = p2;
    if out.len() == start {
        return false;
    }
    out.push(0x00);
    true
}

/// `fts3PoslistNearMerge`: the positions of either list that are within
/// `n_right` tokens after, or `n_left` before, one of the other.
pub fn poslist_near_merge(
    out: &mut Vec<u8>,
    n_right: i32,
    n_left: i32,
    a1: &[u8],
    pp1: &mut usize,
    a2: &[u8],
    pp2: &mut usize,
) -> bool {
    let (p1, p2) = (*pp1, *pp2);
    let mut t1 = Vec::new();
    poslist_phrase_merge(&mut t1, n_right, false, false, a1, pp1, a2, pp2);
    *pp1 = p1;
    *pp2 = p2;
    let mut t2 = Vec::new();
    poslist_phrase_merge(&mut t2, n_left, true, false, a2, pp2, a1, pp1);
    // (The temporary lists are followed by zeros in C's buffer.)
    t1.extend_from_slice(&[0; BUFFER_PADDING]);
    t2.extend_from_slice(&[0; BUFFER_PADDING]);
    let (n1, n2) = (t1.len() - BUFFER_PADDING, t2.len() - BUFFER_PADDING);
    if n1 > 0 && n2 > 0 {
        let (mut q1, mut q2) = (0, 0);
        let _ = poslist_merge(out, &t1, &mut q1, &t2, &mut q2);
    } else if n1 > 0 {
        let mut q = 0;
        poslist_copy(Some(out), &t1, &mut q);
    } else if n2 > 0 {
        let mut q = 0;
        poslist_copy(Some(out), &t2, &mut q);
    } else {
        return false;
    }
    true
}

/// `fts3GetDeltaVarint3`: the next docid of a doclist (`None` past
/// `end`).
pub fn get_delta_varint3(a: &[u8], p: &mut Option<usize>, end: usize, desc: bool, v: &mut i64) {
    let Some(q) = *p else {
        return;
    };
    if q >= end {
        *p = None;
    } else {
        let (d, n) = get_varint_u(a, q);
        *p = Some(q + n);
        *v = if desc {
            (*v as u64).wrapping_sub(d) as i64
        } else {
            (*v as u64).wrapping_add(d) as i64
        };
    }
}

/// `fts3PutDeltaVarint3`
pub fn put_delta_varint3(out: &mut Vec<u8>, desc: bool, prev: &mut i64, first: &mut bool, v: i64) {
    let w = if !desc || !*first {
        (v as u64).wrapping_sub(*prev as u64)
    } else {
        (*prev as u64).wrapping_sub(v as u64)
    };
    put_varint(out, w as i64);
    *prev = v;
    *first = true;
}

/// `DOCID_CMP`
pub fn docid_cmp(desc: bool, i1: i64, i2: i64) -> i64 {
    let c = match i1.cmp(&i2) {
        std::cmp::Ordering::Greater => 1,
        std::cmp::Ordering::Equal => 0,
        std::cmp::Ordering::Less => -1,
    };
    if desc {
        -c
    } else {
        c
    }
}

/// `fts3DoclistOrMerge`: the union of two doclists (padded).
pub fn doclist_or_merge(desc: bool, a1: &[u8], a2: &[u8]) -> Result<Vec<u8>, ErrorCode> {
    let (n1, n2) = (a1.len(), a2.len());
    let mut i1 = 0i64;
    let mut i2 = 0i64;
    let mut prev = 0i64;
    let mut first = false;
    let mut out = Vec::with_capacity(n1 + n2 + VARINT_MAX + BUFFER_PADDING);
    let mut p1 = Some(0);
    let mut p2 = Some(0);
    get_delta_varint3(a1, &mut p1, n1, false, &mut i1);
    get_delta_varint3(a2, &mut p2, n2, false, &mut i2);
    while p1.is_some() || p2.is_some() {
        let diff = docid_cmp(desc, i1, i2);
        if p1.is_some() && p2.is_some() && diff == 0 {
            put_delta_varint3(&mut out, desc, &mut prev, &mut first, i1);
            let (mut q1, mut q2) = (p1.unwrap_or(0), p2.unwrap_or(0));
            poslist_merge(&mut out, a1, &mut q1, a2, &mut q2)?;
            p1 = Some(q1);
            p2 = Some(q2);
            get_delta_varint3(a1, &mut p1, n1, desc, &mut i1);
            get_delta_varint3(a2, &mut p2, n2, desc, &mut i2);
        } else if p2.is_none() || (p1.is_some() && diff < 0) {
            put_delta_varint3(&mut out, desc, &mut prev, &mut first, i1);
            let mut q = p1.unwrap_or(0);
            poslist_copy(Some(&mut out), a1, &mut q);
            p1 = Some(q);
            get_delta_varint3(a1, &mut p1, n1, desc, &mut i1);
        } else {
            put_delta_varint3(&mut out, desc, &mut prev, &mut first, i2);
            let mut q = p2.unwrap_or(0);
            poslist_copy(Some(&mut out), a2, &mut q);
            p2 = Some(q);
            get_delta_varint3(a2, &mut p2, n2, desc, &mut i2);
        }
    }
    Ok(out)
}

/// `fts3DoclistPhraseMerge`: the documents of `right` with positions
/// `n_dist` after one of `left` in the same document (the positions of
/// `right` kept).
pub fn doclist_phrase_merge(desc: bool, n_dist: i32, left: &[u8], right: &[u8]) -> Vec<u8> {
    let (n1, n2) = (left.len(), right.len());
    let mut i1 = 0i64;
    let mut i2 = 0i64;
    let mut prev = 0i64;
    let mut first = false;
    let mut out = Vec::with_capacity(n2 + VARINT_MAX);
    let mut p1 = Some(0);
    let mut p2 = Some(0);
    get_delta_varint3(left, &mut p1, n1, false, &mut i1);
    get_delta_varint3(right, &mut p2, n2, false, &mut i2);
    while let (Some(q1), Some(q2)) = (p1, p2) {
        let diff = docid_cmp(desc, i1, i2);
        if diff == 0 {
            let save = out.len();
            let (prev_save, first_save) = (prev, first);
            put_delta_varint3(&mut out, desc, &mut prev, &mut first, i1);
            let (mut r1, mut r2) = (q1, q2);
            if !poslist_phrase_merge(&mut out, n_dist, false, true, left, &mut r1, right, &mut r2) {
                out.truncate(save);
                prev = prev_save;
                first = first_save;
            }
            p1 = Some(r1);
            p2 = Some(r2);
            get_delta_varint3(left, &mut p1, n1, desc, &mut i1);
            get_delta_varint3(right, &mut p2, n2, desc, &mut i2);
        } else if diff < 0 {
            let mut r = q1;
            poslist_copy(None, left, &mut r);
            p1 = Some(r);
            get_delta_varint3(left, &mut p1, n1, desc, &mut i1);
        } else {
            let mut r = q2;
            poslist_copy(None, right, &mut r);
            p2 = Some(r);
            get_delta_varint3(right, &mut p2, n2, desc, &mut i2);
        }
    }
    out
}

/// `sqlite3Fts3FirstFilter`: the parts of the position list of `n`
/// bytes at the start of `list` at position 0 (a `^` token), with `delta`
/// first, appended to `out`.  (A corrupt list may be read past its end,
/// into the bytes that follow it in `list`.)
pub fn first_filter(delta: i64, list: &[u8], n: usize, out: &mut Vec<u8>) {
    let end = n;
    let mut written = false;
    let mut p = 0usize;
    if rd(list, 0) != 0x01 {
        if rd(list, 0) == 0x02 {
            put_varint(out, delta);
            out.push(0x02);
            written = true;
        }
        columnlist_copy(None, list, &mut p);
    }
    while p < end {
        p += 1;
        let (col, k) = get_varint(list, p);
        p += k;
        if rd(list, p) == 0x02 {
            if !written {
                put_varint(out, delta);
                written = true;
            }
            out.push(0x01);
            put_varint(out, col);
            out.push(0x02);
        }
        columnlist_copy(None, list, &mut p);
    }
    if written {
        out.push(0x00);
    }
}

/// `fts3GetReverseVarint`: the varint that ends just before `*pp` (moved
/// back to its first byte).
pub fn get_reverse_varint(a: &[u8], pp: &mut usize) -> i64 {
    let mut p = *pp as isize - 2;
    while p >= 0 && rd(a, p as usize) & 0x80 != 0 {
        p -= 1;
    }
    p += 1;
    *pp = p as usize;
    get_varint(a, *pp).0
}

/// `fts3ReversePoslist`: move `*pp` (just past a docid varint) back to
/// the start of the position list before it.
fn reverse_poslist(a: &[u8], pp: &mut usize) {
    let mut p = *pp as isize - 2;
    let mut c = 0u8;
    let at = |i: isize| if i >= 0 { rd(a, i as usize) } else { 0 };
    // Skip backwards past any trailing 0x00 bytes added by NearTrim().
    while p > 0 {
        c = at(p);
        p -= 1;
        if c != 0 {
            break;
        }
    }
    // Search backwards for a varint with value zero.
    while p > 0 && ((at(p) & 0x80) | c) != 0 {
        c = at(p);
        p -= 1;
    }
    if p > 0 || (c == 0 && *pp as isize > p + 2) {
        p += 2;
    }
    let mut q = p.max(0) as usize;
    while rd(a, q) & 0x80 != 0 {
        q += 1;
    }
    q += 1;
    *pp = q;
}

/// `sqlite3Fts3DoclistPrev`: step a doclist iterator backwards.  `iter`
/// is `None` before the first call (which goes to the last entry);
/// `n_list` gets the size of the position list.
pub fn doclist_prev(
    desc: bool,
    a: &[u8],
    n: usize,
    iter: &mut Option<usize>,
    docid: &mut i64,
    n_list: &mut usize,
    eof: &mut bool,
) {
    match *iter {
        None => {
            let mut id = 0i64;
            let mut next = 0usize;
            let mut p = 0usize;
            let mut mul = 1i64;
            while p < n {
                let (d, k) = get_varint(a, p);
                p += k;
                id = id.wrapping_add(mul.wrapping_mul(d));
                next = p;
                poslist_copy(None, a, &mut p);
                while p < n && rd(a, p) == 0 {
                    p += 1;
                }
                mul = if desc { -1 } else { 1 };
            }
            *n_list = n.saturating_sub(next);
            *iter = Some(next);
            *docid = id;
        }
        Some(mut p) => {
            let mul = if desc { -1i64 } else { 1 };
            let d = get_reverse_varint(a, &mut p);
            *docid = docid.wrapping_sub(mul.wrapping_mul(d));
            if p == 0 {
                *eof = true;
            } else {
                let save = p;
                reverse_poslist(a, &mut p);
                *n_list = save - p;
            }
            *iter = Some(p);
        }
    }
}

/// `sqlite3Fts3DoclistNext`: step a doclist iterator forwards (`None`
/// before the first call).
pub fn doclist_next(
    desc: bool,
    a: &[u8],
    n: usize,
    iter: &mut Option<usize>,
    docid: &mut i64,
    eof: &mut bool,
) {
    match *iter {
        None => {
            let (d, k) = get_varint(a, 0);
            *docid = d;
            *iter = Some(k);
        }
        Some(mut p) => {
            poslist_copy(None, a, &mut p);
            while p < n && rd(a, p) == 0 {
                p += 1;
            }
            if p >= n {
                *eof = true;
            } else {
                let (v, k) = get_varint(a, p);
                p += k;
                let mul = if desc { -1i64 } else { 1 };
                *docid = docid.wrapping_add(mul.wrapping_mul(v));
            }
            *iter = Some(p);
        }
    }
}

/// `fts3DoclistCountDocids`
pub fn count_docids(a: Option<&[u8]>) -> i32 {
    let mut n = 0;
    if let Some(a) = a {
        let mut p = 0usize;
        while p < a.len() {
            n += 1;
            loop {
                let c = rd(a, p);
                p += 1;
                if c & 0x80 == 0 {
                    break;
                }
            }
            poslist_copy(None, a, &mut p);
        }
    }
    n
}
