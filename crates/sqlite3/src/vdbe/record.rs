//! The record format: serial types, building records (`OP_MakeRecord`),
//! unpacking them (`sqlite3VdbeRecordUnpack`), and comparing a record
//! with an unpacked key (`sqlite3VdbeRecordCompare` and its fast paths),
//! from `vdbeaux.c` and `vdbe.c`.
//!
//! A record is a header (its own size, then one serial type per field,
//! all varints) followed by the field values.  Serial types: 0 NULL,
//! 1..6 big-endian integers of 1, 2, 3, 4, 6 and 8 bytes, 7 an IEEE
//! double, 8 and 9 the integers 0 and 1, 10 and 11 reserved, then
//! `12+2n` a blob and `13+2n` text of `n` bytes.

use std::sync::Arc;

use super::mem::{self, flags as mf, int_float_compare, mem_compare, CollSeq, Mem};
use crate::error::{ErrorCode, Result};
use crate::utf::Encoding;
use crate::util::varint::{get_varint32, put_varint, varint_len};

/// `KEYINFO_ORDER_DESC`: the column sorts in descending order.
pub const KEYINFO_ORDER_DESC: u8 = 0x01;
/// `KEYINFO_ORDER_BIGNULL`: NULLs sort as large values.
pub const KEYINFO_ORDER_BIGNULL: u8 = 0x02;

/// `sqlite3SmallTypeSizes`: the content size of serial types below 128.
pub const SMALL_TYPE_SIZES: [u8; 128] = [
    0, 1, 2, 3, 4, 6, 8, 8, 0, 0, 0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9,
    10, 10, 11, 11, 12, 12, 13, 13, 14, 14, 15, 15, 16, 16, 17, 17, 18, 18, 19, 19, 20, 20, 21, 21,
    22, 22, 23, 23, 24, 24, 25, 25, 26, 26, 27, 27, 28, 28, 29, 29, 30, 30, 31, 31, 32, 32, 33, 33,
    34, 34, 35, 35, 36, 36, 37, 37, 38, 38, 39, 39, 40, 40, 41, 41, 42, 42, 43, 43, 44, 44, 45, 45,
    46, 46, 47, 47, 48, 48, 49, 49, 50, 50, 51, 51, 52, 52, 53, 53, 54, 54, 55, 55, 56, 56, 57, 57,
];

/// `sqlite3VdbeSerialTypeLen`
pub fn serial_type_len(t: u32) -> u32 {
    if t >= 128 {
        (t - 12) / 2
    } else {
        u32::from(SMALL_TYPE_SIZES[t as usize])
    }
}

#[inline]
fn rd(a: &[u8], i: usize) -> u8 {
    a.get(i).copied().unwrap_or(0)
}

/// `sqlite3Get8byte` (bytes past the end read as zero).
fn get8(a: &[u8], at: usize) -> u64 {
    let mut v = 0u64;
    for k in 0..8 {
        v = (v << 8) | u64::from(rd(a, at + k));
    }
    v
}

/// The integer of serial type 1..6 (`ONE_BYTE_INT` ... `sqlite3Get8byte`).
#[inline]
fn decode_int(t: u32, a: &[u8], at: usize) -> i64 {
    let n = SMALL_TYPE_SIZES[t as usize] as usize;
    // All in range: big-endian, sign-extended, without per-byte checks.
    if let Some(b) = a.get(at..at + n) {
        return match n {
            1 => i64::from(b[0] as i8),
            2 => i64::from(i16::from_be_bytes([b[0], b[1]])),
            3 => (i64::from(b[0] as i8) << 16) | (i64::from(b[1]) << 8) | i64::from(b[2]),
            4 => i64::from(i32::from_be_bytes([b[0], b[1], b[2], b[3]])),
            6 => {
                (i64::from(i16::from_be_bytes([b[0], b[1]])) << 32)
                    | i64::from(u32::from_be_bytes([b[2], b[3], b[4], b[5]]))
            }
            _ => i64::from_be_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]),
        };
    }
    let mut v: i64 = if rd(a, at) & 0x80 != 0 { -1 } else { 0 };
    for k in 0..n {
        v = (v << 8) | i64::from(rd(a, at + k));
    }
    v
}

/// `sqlite3VdbeSerialGet7`: a double; a NaN reads as NULL (returns true).
fn serial_get7(a: &[u8], at: usize, m: &mut Mem) -> bool {
    let x = get8(a, at);
    let r = f64::from_bits(x);
    m.r = r;
    if r.is_nan() {
        m.flags = mf::NULL;
        return true;
    }
    m.flags = mf::REAL;
    false
}

/// `sqlite3VdbeSerialGet`: the value of serial type `t` at `a[at..]`.
pub fn serial_get(a: &[u8], at: usize, t: u32, enc: Encoding) -> Mem {
    let mut m = Mem::null();
    serial_get_into(a, at, t, enc, &mut m);
    m
}

/// [`serial_get`] into `m`, reusing its buffer.
#[inline]
pub fn serial_get_into(a: &[u8], at: usize, t: u32, enc: Encoding, m: &mut Mem) {
    m.reset();
    m.enc = enc;
    match t {
        10 => {
            m.flags = mf::NULL | mf::ZERO;
            m.n_zero = 0;
        }
        0 | 11 => m.flags = mf::NULL,
        1..=6 => {
            m.i = decode_int(t, a, at);
            m.flags = mf::INT;
        }
        7 => {
            serial_get7(a, at, m);
        }
        8 | 9 => {
            m.i = i64::from(t - 8);
            m.flags = mf::INT;
        }
        _ => {
            let n = ((t - 12) / 2) as usize;
            let end = (at + n).min(a.len());
            m.z.extend_from_slice(&a[at.min(end)..end]);
            m.z.resize(n, 0);
            m.flags = if t & 1 == 1 {
                mf::STR | mf::EPHEM
            } else {
                mf::BLOB | mf::EPHEM
            };
        }
    }
}

/// `OP_MakeRecord`: apply `affinity` (one character per field, as many as
/// given) to `fields`, then encode them as a record.  A trailing
/// `MEM_Zero` blob stays unexpanded (the result has `MEM_Zero`).
pub fn make_record(
    fields: &mut [Mem],
    affinity: Option<&[u8]>,
    file_format: u8,
    enc: Encoding,
) -> Result<Mem> {
    let mut r = Mem::null();
    make_record_into(fields, affinity, file_format, enc, &mut r)?;
    Ok(r)
}

/// [`make_record`] into `out` (not one of `fields`), reusing its buffer.
pub fn make_record_into(
    fields: &mut [Mem],
    affinity: Option<&[u8]>,
    file_format: u8,
    enc: Encoding,
    out: &mut Mem,
) -> Result<()> {
    if let Some(a) = affinity {
        for (m, &af) in fields.iter_mut().zip(a.iter().take_while(|&&c| c != 0)) {
            m.apply_affinity(af, enc);
            if af == mem::aff::REAL && m.flags & mf::INT != 0 {
                m.flags |= mf::INT_REAL;
                m.flags &= !mf::INT;
            }
        }
    }
    let mut n_data: u64 = 0;
    let mut n_hdr: i64 = 0;
    let mut n_zero: i64 = 0;
    // The serial types (on the stack for the usual few fields).
    let mut types_stack = [0u32; 32];
    let mut types_heap = Vec::new();
    let types: &mut [u32] = if fields.len() <= types_stack.len() {
        &mut types_stack[..fields.len()]
    } else {
        types_heap.resize(fields.len(), 0);
        &mut types_heap
    };
    for k in (0..fields.len()).rev() {
        let m = &mut fields[k];
        let t;
        if m.flags & mf::NULL != 0 {
            t = if m.flags & mf::ZERO != 0 { 10 } else { 0 };
            n_hdr += 1;
        } else if m.flags & (mf::INT | mf::INT_REAL) != 0 {
            let i = m.i;
            let uu: u64 = if i < 0 { !i as u64 } else { i as u64 };
            n_hdr += 1;
            if uu <= 127 {
                if (i & 1) == i && file_format >= 4 {
                    t = 8 + uu as u32;
                } else {
                    n_data += 1;
                    t = 1;
                }
            } else if uu <= 32767 {
                n_data += 2;
                t = 2;
            } else if uu <= 8_388_607 {
                n_data += 3;
                t = 3;
            } else if uu <= 2_147_483_647 {
                n_data += 4;
                t = 4;
            } else if uu <= 140_737_488_355_327 {
                n_data += 6;
                t = 5;
            } else {
                n_data += 8;
                if m.flags & mf::INT_REAL != 0 {
                    m.r = m.i as f64;
                    m.flags &= !mf::INT_REAL;
                    m.flags |= mf::REAL;
                    t = 7;
                } else {
                    t = 6;
                }
            }
        } else if m.flags & mf::REAL != 0 {
            n_hdr += 1;
            n_data += 8;
            t = 7;
        } else {
            let mut len = m.z.len() as u64;
            let mut st = (len as u32) * 2 + 12 + u32::from(m.flags & mf::STR != 0);
            if m.flags & mf::ZERO != 0 {
                st += (m.n_zero as u32) * 2;
                if n_data != 0 {
                    m.expand_blob();
                    len = m.z.len() as u64;
                } else {
                    n_zero += i64::from(m.n_zero);
                }
            }
            n_data += len;
            n_hdr += varint_len(u64::from(st)) as i64;
            t = st;
        }
        types[k] = t;
    }
    if n_hdr <= 126 {
        n_hdr += 1;
    } else {
        let n_varint = varint_len(n_hdr as u64) as i64;
        n_hdr += n_varint;
        if n_varint < varint_len(n_hdr as u64) as i64 {
            n_hdr += 1;
        }
    }
    let n_byte = n_hdr as u64 + n_data;
    if n_byte as i64 + n_zero > mem::MAX_LENGTH {
        return Err(ErrorCode::TOOBIG);
    }
    // (As Mem::from_blob would give it.)
    out.reset();
    out.flags = mf::BLOB;
    let z = &mut out.z;
    z.reserve(n_byte as usize);
    let mut tmp = [0u8; 9];
    let k = put_varint(&mut tmp, n_hdr as u64);
    z.extend_from_slice(&tmp[..k]);
    for &t in types.iter() {
        let k = put_varint(&mut tmp, u64::from(t));
        z.extend_from_slice(&tmp[..k]);
    }
    for (m, &t) in fields.iter().zip(types.iter()) {
        if t <= 7 {
            if t != 0 {
                let v: u64 = if t == 7 { m.r.to_bits() } else { m.i as u64 };
                let len = SMALL_TYPE_SIZES[t as usize] as usize;
                z.extend_from_slice(&v.to_be_bytes()[8 - len..]);
            }
        } else if t >= 12 {
            z.extend_from_slice(&m.z);
        }
    }
    if n_zero != 0 {
        out.n_zero = n_zero as i32;
        out.flags |= mf::ZERO;
    }
    Ok(())
}

/// `KeyInfo`: how the fields of an index key compare.
#[derive(Debug, Clone)]
pub struct KeyInfo {
    /// `enc`: the text encoding of the database.
    pub enc: Encoding,
    /// `nKeyField`: the number of key fields (not counting the rowid).
    pub n_key_field: u16,
    /// `nAllField`: all fields, including extras such as the rowid.
    pub n_all_field: u16,
    /// `aColl`: the collation of each field (`None` is BINARY).
    pub coll: Vec<Option<Arc<CollSeq>>>,
    /// `aSortFlags`: `KEYINFO_ORDER_*` bits of each field.
    pub sort_flags: Vec<u8>,
}

impl KeyInfo {
    /// `sqlite3KeyInfoAlloc(db, n, x)`: `n` key fields and `x` more, all
    /// BINARY and ascending.
    pub fn new(enc: Encoding, n_key_field: u16, n_extra: u16) -> KeyInfo {
        let n_all = n_key_field + n_extra;
        KeyInfo {
            enc,
            n_key_field,
            n_all_field: n_all,
            coll: vec![None; n_all as usize],
            sort_flags: vec![0; n_all as usize],
        }
    }
}

/// Which comparison `sqlite3VdbeFindCompare` chose.
#[derive(Debug, Clone, PartialEq)]
enum Fast {
    General,
    Int(i64),
    Str(Vec<u8>),
}

/// `UnpackedRecord`: a key broken into values, to compare with records.
#[derive(Debug, Clone)]
pub struct UnpackedRecord {
    /// `pKeyInfo`
    pub key_info: Arc<KeyInfo>,
    /// `aMem`: the values (`n_field` of them are used).
    pub mem: Vec<Mem>,
    /// `nField`: how many values take part.
    pub n_field: u16,
    /// `default_rc`: the result when all fields compare equal.
    pub default_rc: i8,
    /// `errCode`: set when a record is corrupt.
    pub err_code: ErrorCode,
    /// `eqSeen`: a comparison found all fields equal.
    pub eq_seen: bool,
    r1: i8,
    r2: i8,
    fast: Fast,
}

impl UnpackedRecord {
    /// `sqlite3VdbeAllocUnpackedRecord`
    pub fn new(key_info: Arc<KeyInfo>) -> UnpackedRecord {
        let n = key_info.n_key_field + 1;
        UnpackedRecord {
            mem: vec![Mem::null(); n as usize],
            n_field: n,
            key_info,
            default_rc: 0,
            err_code: ErrorCode::OK,
            eq_seen: false,
            r1: -1,
            r2: 1,
            fast: Fast::General,
        }
    }

    /// A search key made of `values` (C points `aMem` at registers), of
    /// which the first `n_field` take part.
    pub fn from_mems(
        key_info: Arc<KeyInfo>,
        values: Vec<Mem>,
        n_field: u16,
        default_rc: i8,
    ) -> UnpackedRecord {
        UnpackedRecord {
            mem: values,
            n_field,
            key_info,
            default_rc,
            err_code: ErrorCode::OK,
            eq_seen: false,
            r1: -1,
            r2: 1,
            fast: Fast::General,
        }
    }

    /// A new record holding `key` unpacked.
    pub fn from_record(key_info: Arc<KeyInfo>, key: &[u8]) -> UnpackedRecord {
        let mut p = UnpackedRecord::new(key_info);
        p.unpack(key);
        p
    }

    /// `sqlite3VdbeRecordUnpack`: unpack `key`, keeping at most the
    /// current `n_field` values (C does not reset `n_field` first).
    pub fn unpack(&mut self, a: &[u8]) {
        self.default_rc = 0;
        let n_key = a.len() as u32;
        let (sz_hdr, k) = get_varint32(a);
        let mut idx = k as u32;
        let mut d = sz_hdr;
        let mut u: u16 = 0;
        let enc = self.key_info.enc;
        let limit = self.n_field;
        if self.mem.len() < limit as usize {
            self.mem.resize(limit as usize, Mem::null());
        }
        let mut last = 0usize;
        while idx < sz_hdr && d <= n_key {
            let (t, k) = get_varint32(&a[(idx as usize).min(a.len())..]);
            idx += k as u32;
            serial_get_into(a, d as usize, t, enc, &mut self.mem[u as usize]);
            last = u as usize;
            d = d.wrapping_add(serial_type_len(t));
            u += 1;
            if u >= limit {
                break;
            }
        }
        if d > n_key && u > 0 {
            self.mem[last].set_null();
        }
        self.n_field = u;
    }

    /// `sqlite3VdbeFindCompare`: pick the comparison for this key (a fast
    /// path for a leading integer or BINARY string).
    pub fn find_compare(&mut self) {
        self.fast = Fast::General;
        if self.key_info.n_all_field <= 13 {
            let f0 = self.mem[0].flags;
            let sf0 = self.key_info.sort_flags.first().copied().unwrap_or(0);
            if sf0 != 0 {
                if sf0 & KEYINFO_ORDER_BIGNULL != 0 {
                    return;
                }
                self.r1 = 1;
                self.r2 = -1;
            } else {
                self.r1 = -1;
                self.r2 = 1;
            }
            if f0 & mf::INT != 0 {
                self.fast = Fast::Int(self.mem[0].i);
                return;
            }
            let binary = self
                .key_info
                .coll
                .first()
                .map_or(true, |c| c.as_ref().map_or(true, |c| c.is_binary));
            if f0 & (mf::REAL | mf::INT_REAL | mf::NULL | mf::BLOB) == 0 && binary {
                self.fast = Fast::Str(self.mem[0].z.clone());
            }
        }
    }

    /// The comparison `find_compare` chose (`xRecordCompare`): negative if
    /// the record `key` is smaller than this key, positive if larger.
    pub fn compare(&mut self, key: &[u8]) -> i32 {
        match self.fast {
            Fast::General => self.compare_with_skip(key, false),
            Fast::Int(v) => self.compare_int(key, v),
            Fast::Str(_) => {
                let f = std::mem::replace(&mut self.fast, Fast::General);
                let Fast::Str(s) = &f else {
                    unreachable!("matched")
                };
                let r = self.compare_string(key, s);
                self.fast = f;
                r
            }
        }
    }

    /// `sqlite3VdbeRecordCompareWithSkip`.  With `skip` the first field
    /// is taken as equal.
    pub fn compare_with_skip(&mut self, a: &[u8], skip: bool) -> i32 {
        self.compare_with_skip_n(a, a.len(), skip)
    }

    /// [`compare_with_skip`](Self::compare_with_skip) of the record
    /// `a[..n_key1]`, where, as in C, header bytes are read from `a` even
    /// past `n_key1` (a corrupt record's header can claim more).
    fn compare_with_skip_n(&mut self, a: &[u8], n_key1: usize, skip: bool) -> i32 {
        let n_key1 = n_key1 as u32;
        let mut i: usize;
        let mut idx1: u32;
        let sz_hdr1: u32;
        let mut d1: u32;
        if skip {
            let mut s1 = u32::from(rd(a, 1));
            if s1 < 0x80 {
                idx1 = 2;
            } else {
                let (v, k) = get_varint32(&a[1.min(a.len())..]);
                s1 = v;
                idx1 = 1 + k as u32;
            }
            sz_hdr1 = u32::from(rd(a, 0));
            d1 = sz_hdr1 + serial_type_len(s1);
            i = 1;
        } else {
            let h = u32::from(rd(a, 0));
            if h < 0x80 {
                sz_hdr1 = h;
                idx1 = 1;
            } else {
                let (v, k) = get_varint32(a);
                sz_hdr1 = v;
                idx1 = k as u32;
            }
            d1 = sz_hdr1;
            i = 0;
        }
        if d1 > n_key1 {
            self.err_code = ErrorCode::CORRUPT;
            return 0;
        }
        let ki = self.key_info.clone();
        loop {
            let rhs = &self.mem[i];
            let mut rc: i32 = 0;
            let serial: u32;
            if rhs.flags & (mf::INT | mf::INT_REAL) != 0 {
                serial = u32::from(rd(a, idx1 as usize));
                if serial >= 10 {
                    rc = if serial == 10 { -1 } else { 1 };
                } else if serial == 0 {
                    rc = -1;
                } else if serial == 7 {
                    let mut m1 = Mem::null();
                    serial_get7(a, d1 as usize, &mut m1);
                    rc = -int_float_compare(rhs.i, m1.r);
                } else {
                    let lhs = if serial <= 6 {
                        decode_int(serial, a, d1 as usize)
                    } else {
                        i64::from(serial) - 8
                    };
                    let rv = rhs.i;
                    rc = (lhs > rv) as i32 - (lhs < rv) as i32;
                }
            } else if rhs.flags & mf::REAL != 0 {
                serial = u32::from(rd(a, idx1 as usize));
                if serial >= 10 {
                    rc = if serial == 10 { -1 } else { 1 };
                } else if serial == 0 {
                    rc = -1;
                } else if serial == 7 {
                    let mut m1 = Mem::null();
                    if serial_get7(a, d1 as usize, &mut m1) || m1.r < rhs.r {
                        rc = -1;
                    } else if m1.r > rhs.r {
                        rc = 1;
                    }
                } else {
                    let m1 = serial_get(a, d1 as usize, serial, ki.enc);
                    rc = int_float_compare(m1.i, rhs.r);
                }
            } else if rhs.flags & mf::STR != 0 {
                serial = get_varint32(&a[(idx1 as usize).min(a.len())..]).0;
                if serial < 12 {
                    rc = -1;
                } else if serial & 1 == 0 {
                    rc = 1;
                } else {
                    let n = (serial - 12) / 2;
                    if d1 + n > n_key1 || ki.n_all_field as usize <= i {
                        self.err_code = ErrorCode::CORRUPT;
                        return 0;
                    }
                    let lhs = &a[d1 as usize..(d1 + n) as usize];
                    match ki.coll.get(i).and_then(Option::as_ref) {
                        Some(c) => {
                            let mut m1 = Mem::from_text(&[], ki.enc);
                            m1.z = lhs.to_vec();
                            m1.flags = mf::STR;
                            rc = mem::compare_mem_string(&m1, rhs, c);
                        }
                        None => {
                            rc = byte_cmp(lhs, &rhs.z);
                        }
                    }
                }
            } else if rhs.flags & mf::BLOB != 0 {
                serial = get_varint32(&a[(idx1 as usize).min(a.len())..]).0;
                if serial < 12 || serial & 1 == 1 {
                    rc = -1;
                } else {
                    let n = (serial - 12) / 2;
                    if d1 + n > n_key1 {
                        self.err_code = ErrorCode::CORRUPT;
                        return 0;
                    }
                    let lhs = &a[d1 as usize..(d1 + n) as usize];
                    if rhs.flags & mf::ZERO != 0 {
                        if !lhs.iter().all(|&c| c == 0) {
                            rc = 1;
                        } else {
                            rc = (i64::from(n) - i64::from(rhs.n_zero)).clamp(-1, 1) as i32;
                        }
                    } else {
                        rc = byte_cmp(lhs, &rhs.z);
                    }
                }
            } else {
                serial = u32::from(rd(a, idx1 as usize));
                let mut m1 = Mem::null();
                if !(serial == 0
                    || serial == 10
                    || (serial == 7 && serial_get7(a, d1 as usize, &mut m1)))
                {
                    rc = 1;
                }
            }
            if rc != 0 {
                let sf = ki.sort_flags.get(i).copied().unwrap_or(0);
                if sf != 0
                    && (sf & KEYINFO_ORDER_BIGNULL == 0
                        || (sf & KEYINFO_ORDER_DESC != 0)
                            != (serial == 0 || rhs.flags & mf::NULL != 0))
                {
                    rc = -rc;
                }
                return rc;
            }
            i += 1;
            if i == self.n_field as usize {
                break;
            }
            d1 = d1.wrapping_add(serial_type_len(serial));
            if d1 > n_key1 {
                break;
            }
            idx1 += varint_len(u64::from(serial)) as u32;
            if idx1 >= sz_hdr1 {
                self.err_code = ErrorCode::CORRUPT;
                return 0;
            }
        }
        self.eq_seen = true;
        i32::from(self.default_rc)
    }

    /// `vdbeRecordCompareInt`
    fn compare_int(&mut self, a: &[u8], v: i64) -> i32 {
        self.compare_int_in(a, a.len(), v)
    }

    /// `vdbeRecordCompareInt` on the record `buf[..n]` (see
    /// [`compare_in`](crate::btree::UnpackedKey::compare_in)).
    fn compare_int_in(&mut self, buf: &[u8], n: usize, v: i64) -> i32 {
        let base = (rd(buf, 0) & 0x3f) as usize;
        let t = rd(buf, 1);
        let lhs: i64 = if (1..=6).contains(&t) {
            const SHIFT: [u32; 7] = [0, 56, 48, 40, 32, 16, 0];
            (get8(buf, base) as i64) >> SHIFT[t as usize]
        } else if t == 8 || t == 9 {
            i64::from(t) - 8
        } else {
            return self.compare_with_skip_n(buf, n, false);
        };
        if v > lhs {
            i32::from(self.r1)
        } else if v < lhs {
            i32::from(self.r2)
        } else if self.n_field > 1 {
            self.compare_with_skip_n(buf, n, true)
        } else {
            self.eq_seen = true;
            i32::from(self.default_rc)
        }
    }

    /// `vdbeRecordCompareString`
    fn compare_string(&mut self, a: &[u8], s: &[u8]) -> i32 {
        self.compare_string_in(a, a.len(), s)
    }

    /// `vdbeRecordCompareString` on the record `a[..n]` (bytes read past
    /// `n` as C does, see [`compare_with_skip_n`](Self::compare_with_skip_n)).
    fn compare_string_in(&mut self, a: &[u8], n: usize, s: &[u8]) -> i32 {
        let mut t: i32 = i32::from(rd(a, 1) as i8);
        loop {
            if t < 12 {
                if t < 0 {
                    t = get_varint32(&a[1.min(a.len())..]).0 as i32;
                    if t >= 12 {
                        continue;
                    }
                }
                return i32::from(self.r1);
            }
            break;
        }
        if t & 1 == 0 {
            return i32::from(self.r2);
        }
        let sz_hdr = rd(a, 0) as usize;
        let n_str = ((t - 12) / 2) as usize;
        if sz_hdr + n_str > n {
            self.err_code = ErrorCode::CORRUPT;
            return 0;
        }
        let n_cmp = s.len().min(n_str);
        match a[sz_hdr..sz_hdr + n_cmp].cmp(&s[..n_cmp]) {
            std::cmp::Ordering::Greater => i32::from(self.r2),
            std::cmp::Ordering::Less => i32::from(self.r1),
            std::cmp::Ordering::Equal => {
                let res = n_str as i64 - s.len() as i64;
                if res == 0 {
                    if self.n_field > 1 {
                        self.compare_with_skip_n(a, n, true)
                    } else {
                        self.eq_seen = true;
                        i32::from(self.default_rc)
                    }
                } else if res > 0 {
                    i32::from(self.r2)
                } else {
                    i32::from(self.r1)
                }
            }
        }
    }
}

/// `memcmp`'s sign on the common prefix, then the length difference.
fn byte_cmp(a: &[u8], b: &[u8]) -> i32 {
    let n = a.len().min(b.len());
    match a[..n].cmp(&b[..n]) {
        std::cmp::Ordering::Less => -1,
        std::cmp::Ordering::Greater => 1,
        std::cmp::Ordering::Equal => (a.len() as i64 - b.len() as i64).clamp(-1, 1) as i32,
    }
}

/// `sqlite3VdbeIdxRowid` on the bytes of an index record: its last field,
/// the rowid.
pub fn idx_rowid(m: &[u8]) -> Result<i64> {
    let (sz_hdr, _) = get_varint32(m);
    if sz_hdr < 3 || sz_hdr as usize > m.len() {
        return Err(ErrorCode::CORRUPT);
    }
    let (t, _) = get_varint32(&m[sz_hdr as usize - 1..]);
    if !(1..=9).contains(&t) || t == 7 {
        return Err(ErrorCode::CORRUPT);
    }
    let len = SMALL_TYPE_SIZES[t as usize] as usize;
    if m.len() < sz_hdr as usize + len {
        return Err(ErrorCode::CORRUPT);
    }
    Ok(serial_get(m, m.len() - len, t, Encoding::Utf8).i)
}

/// Comparison of whole values in key order (used by the sorter):
/// `sqlite3MemCompare` with the key's collation and sort flags.
pub fn compare_field(ki: &KeyInfo, i: usize, a: &Mem, b: &Mem) -> i32 {
    let coll = ki.coll.get(i).and_then(|c| c.as_deref());
    let mut rc = mem_compare(a, b, coll);
    let sf = ki.sort_flags.get(i).copied().unwrap_or(0);
    if rc != 0 {
        if sf & KEYINFO_ORDER_BIGNULL != 0 && (a.flags & mf::NULL != 0 || b.flags & mf::NULL != 0) {
            rc = -rc;
        }
        if sf & KEYINFO_ORDER_DESC != 0 {
            rc = -rc;
        }
    }
    rc
}

impl crate::btree::UnpackedKey for UnpackedRecord {
    fn begin_search(&mut self) {
        self.find_compare();
    }
    fn compare(&mut self, key: &[u8]) -> i32 {
        UnpackedRecord::compare(self, key)
    }
    fn compare_in(&mut self, buf: &[u8], n: usize) -> i32 {
        let n = n.min(buf.len());
        match self.fast {
            // vdbeRecordCompareInt reads the integer where the header size
            // byte (masked to 6 bits) says, even past a corrupt record.
            Fast::Int(v) => self.compare_int_in(buf, n, v),
            Fast::Str(_) => {
                // (The string is taken out while it is compared: no copy.)
                let f = std::mem::replace(&mut self.fast, Fast::General);
                let Fast::Str(s) = &f else {
                    unreachable!("matched")
                };
                let r = self.compare_string_in(buf, n, s);
                self.fast = f;
                r
            }
            Fast::General => self.compare_with_skip_n(buf, n, false),
        }
    }
    fn err_code(&self) -> ErrorCode {
        self.err_code
    }
    fn clear_err(&mut self) {
        self.err_code = ErrorCode::OK;
    }
}

/// A [`KeyInfo`] shared by the cursors of an index.
#[derive(Debug, Clone)]
pub struct SharedKeyInfo(pub Arc<KeyInfo>);

impl crate::btree::KeyInfo for SharedKeyInfo {
    fn unpack(&self, key: &[u8]) -> Result<Box<dyn crate::btree::UnpackedKey>> {
        // btreeMoveto
        let r = UnpackedRecord::from_record(self.0.clone(), key);
        if r.n_field == 0 || r.n_field > self.0.n_all_field {
            return Err(ErrorCode::CORRUPT);
        }
        Ok(Box::new(r))
    }
}
