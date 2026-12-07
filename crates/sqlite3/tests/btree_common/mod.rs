//! Helpers shared by the b-tree tests: a record comparator standing in for
//! the VDBE's, and deterministic test data.

#![allow(dead_code)]

use sqlite3::btree::{KeyInfo, UnpackedKey};
use sqlite3::error::{ErrorCode, Result};
use sqlite3::util::varint::{get_varint32, put_varint, varint_len};

// ---------------------------------------------------------------------------
// A record comparator (the VDBE's job in the real library)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub enum Val {
    Null,
    Int(i64),
    Real(f64),
    Text(Vec<u8>),
    Blob(Vec<u8>),
}

fn serial_len(t: u32) -> usize {
    match t {
        0 | 8..=11 => 0,
        1 => 1,
        2 => 2,
        3 => 3,
        4 => 4,
        5 => 6,
        6 | 7 => 8,
        n => ((n - 12) / 2) as usize,
    }
}

fn byte(a: &[u8], i: usize) -> u8 {
    a.get(i).copied().unwrap_or(0)
}

fn decode_int(t: u32, a: &[u8], d: usize) -> i64 {
    let n = match t {
        8 => return 0,
        9 => return 1,
        1..=4 => t as usize,
        5 => 6,
        _ => 8,
    };
    let mut v: i64 = if byte(a, d) & 0x80 != 0 { -1 } else { 0 };
    for i in 0..n {
        v = (v << 8) | i64::from(byte(a, d + i));
    }
    v
}

fn decode_real(a: &[u8], d: usize) -> f64 {
    let mut b = [0u8; 8];
    for (i, x) in b.iter_mut().enumerate() {
        *x = byte(a, d + i);
    }
    f64::from_be_bytes(b)
}

fn int_float_cmp(i: i64, r: f64) -> i32 {
    // sqlite3IntFloatCompare (enough for the test data)
    if r.is_nan() {
        return 1;
    }
    let x = i as f64;
    if x < r {
        -1
    } else if x > r {
        1
    } else {
        0
    }
}

/// `sqlite3VdbeRecordUnpack`, keeping at most `max` fields.
pub fn unpack(a: &[u8], max: usize) -> Vec<Val> {
    let mut out = Vec::new();
    let (sz_hdr, mut idx) = get_varint32(a);
    let sz_hdr = sz_hdr as usize;
    let mut d = sz_hdr;
    while idx < sz_hdr && d <= a.len() {
        let (t, n) = get_varint32(&a[idx.min(a.len())..]);
        idx += n;
        let len = serial_len(t);
        let v = match t {
            0 | 10 | 11 => Val::Null,
            7 => Val::Real(decode_real(a, d)),
            1..=9 => Val::Int(decode_int(t, a, d)),
            _ => {
                let s = a.get(d..(d + len).min(a.len())).unwrap_or(&[]).to_vec();
                if t & 1 == 1 {
                    Val::Text(s)
                } else {
                    Val::Blob(s)
                }
            }
        };
        out.push(v);
        d += len;
        if out.len() >= max {
            break;
        }
    }
    out
}

pub struct TestKey {
    pub vals: Vec<Val>,
    pub n_field: usize,
    pub default_rc: i32,
    pub err: ErrorCode,
}

impl UnpackedKey for TestKey {
    fn compare(&mut self, a: &[u8]) -> i32 {
        let n_key = a.len();
        let (sz_hdr, mut idx1) = get_varint32(a);
        let sz_hdr = sz_hdr as usize;
        let mut d1 = sz_hdr;
        if d1 > n_key {
            self.err = ErrorCode::CORRUPT;
            return 0;
        }
        let mut i = 0;
        loop {
            let (st, _) = get_varint32(&a[idx1.min(n_key)..]);
            let rc = match &self.vals[i] {
                Val::Int(r) => {
                    if st >= 10 {
                        if st == 10 {
                            -1
                        } else {
                            1
                        }
                    } else if st == 0 {
                        -1
                    } else if st == 7 {
                        -int_float_cmp(*r, decode_real(a, d1))
                    } else {
                        let l = decode_int(st, a, d1);
                        (l > *r) as i32 - (l < *r) as i32
                    }
                }
                Val::Real(r) => {
                    if st >= 10 {
                        if st == 10 {
                            -1
                        } else {
                            1
                        }
                    } else if st == 0 {
                        -1
                    } else if st == 7 {
                        let l = decode_real(a, d1);
                        if l.is_nan() || l < *r {
                            -1
                        } else if l > *r {
                            1
                        } else {
                            0
                        }
                    } else {
                        int_float_cmp(decode_int(st, a, d1), *r)
                    }
                }
                Val::Text(t) => {
                    if st < 12 {
                        -1
                    } else if st & 1 == 0 {
                        1
                    } else {
                        let n = ((st - 12) / 2) as usize;
                        if d1 + n > n_key || i >= 20 {
                            self.err = ErrorCode::CORRUPT;
                            return 0;
                        }
                        match a[d1..d1 + n].cmp(&t[..]) {
                            std::cmp::Ordering::Less => -1,
                            std::cmp::Ordering::Greater => 1,
                            std::cmp::Ordering::Equal => 0,
                        }
                    }
                }
                Val::Blob(b) => {
                    if st < 12 || st & 1 == 1 {
                        -1
                    } else {
                        let n = ((st - 12) / 2) as usize;
                        if d1 + n > n_key {
                            self.err = ErrorCode::CORRUPT;
                            return 0;
                        }
                        match a[d1..d1 + n].cmp(&b[..]) {
                            std::cmp::Ordering::Less => -1,
                            std::cmp::Ordering::Greater => 1,
                            std::cmp::Ordering::Equal => 0,
                        }
                    }
                }
                Val::Null => {
                    let st1 = u32::from(byte(a, idx1));
                    if st1 == 0 || st1 == 10 || (st1 == 7 && decode_real(a, d1).is_nan()) {
                        0
                    } else {
                        1
                    }
                }
            };
            if rc != 0 {
                return rc;
            }
            i += 1;
            if i == self.n_field {
                break;
            }
            d1 += serial_len(st);
            if d1 > n_key {
                break;
            }
            idx1 += varint_len(u64::from(st));
            if idx1 >= sz_hdr {
                break;
            }
        }
        self.default_rc
    }
    fn err_code(&self) -> ErrorCode {
        self.err
    }
    fn clear_err(&mut self) {
        self.err = ErrorCode::OK;
    }
}

/// `sqlite3KeyInfoAlloc(db, 20, 0)`: 20 key fields, BINARY collation.
pub struct TestKeyInfo;

impl KeyInfo for TestKeyInfo {
    fn unpack(&self, key: &[u8]) -> Result<Box<dyn UnpackedKey>> {
        let vals = unpack(key, 21);
        if vals.is_empty() || vals.len() > 20 {
            return Err(ErrorCode::CORRUPT);
        }
        Ok(Box::new(TestKey {
            n_field: vals.len(),
            vals,
            default_rc: 0,
            err: ErrorCode::OK,
        }))
    }
}

/// Payload bytes from a seed (`genBytes` in the C harnesses).
pub fn gen_bytes(seed: u32, n: usize) -> Vec<u8> {
    let mut s = u64::from(seed).wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    (0..n)
        .map(|_| {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            (s >> 56) as u8
        })
        .collect()
}

/// The record `(a INTEGER, b BLOB(blen), seed INTEGER)` (`buildRecord`).
pub fn build_record(a: i64, blen: usize, seed: u32) -> Vec<u8> {
    let mut t = [0u8; 10];
    let nt = put_varint(&mut t, 12 + 2 * blen as u64);
    let mut out = vec![(3 + nt) as u8, 6];
    out.extend_from_slice(&t[..nt]);
    out.push(6);
    out.extend_from_slice(&a.to_be_bytes());
    out.extend_from_slice(&gen_bytes(seed, blen));
    out.extend_from_slice(&i64::from(seed).to_be_bytes());
    out
}

/// FNV-1a, 64 bits.
pub fn fnv(a: &[u8]) -> u64 {
    fnv_add(0xcbf2_9ce4_8422_2325, a)
}

/// FNV-1a over more bytes.
pub fn fnv_add(mut h: u64, a: &[u8]) -> u64 {
    for &b in a {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x100_0000_01b3);
    }
    h
}
