//! Variable-length integers and fixed-width big-endian integers.
//!
//! Port of `sqlite3PutVarint`, `sqlite3GetVarint`, `sqlite3GetVarint32`,
//! `sqlite3VarintLen`, `sqlite3Get4byte` and `sqlite3Put4byte` from `util.c`.
//! This is part of the database file format, so the byte layout must match
//! the C library exactly.
//!
//! ```text
//!  KEY:  A = 0xxxxxxx    7 bits of data and one flag bit
//!        B = 1xxxxxxx    7 bits of data and one flag bit
//!        C = xxxxxxxx    8 bits of data
//!
//!   7 bits - A
//!  14 bits - BA
//!  21 bits - BBA
//!  ...
//!  56 bits - BBBBBBBA
//!  64 bits - BBBBBBBBC
//! ```
//!
//! The C readers trust the buffer to hold a complete varint.  These readers
//! treat bytes past the end of the slice as zero, so a truncated or corrupt
//! buffer gives a wrong value instead of an out-of-bounds read.

/// Largest number of bytes a varint can occupy.
pub const MAX_VARINT_LEN: usize = 9;

#[inline]
fn at(p: &[u8], i: usize) -> u8 {
    p.get(i).copied().unwrap_or(0)
}

/// `sqlite3PutVarint`: write `v` to the front of `p` and return the number
/// of bytes written (1 to 9).
///
/// # Panics
/// If `p` is shorter than the encoding (see [`varint_len`]).
pub fn put_varint(p: &mut [u8], v: u64) -> usize {
    if v <= 0x7f {
        p[0] = (v & 0x7f) as u8;
        return 1;
    }
    if v <= 0x3fff {
        p[0] = (((v >> 7) & 0x7f) | 0x80) as u8;
        p[1] = (v & 0x7f) as u8;
        return 2;
    }
    put_varint64(p, v)
}

fn put_varint64(p: &mut [u8], mut v: u64) -> usize {
    if v & (0xff00_0000u64 << 32) != 0 {
        p[8] = v as u8;
        v >>= 8;
        for i in (0..8).rev() {
            p[i] = ((v & 0x7f) | 0x80) as u8;
            v >>= 7;
        }
        return 9;
    }
    let mut buf = [0u8; 10];
    let mut n = 0;
    loop {
        buf[n] = ((v & 0x7f) | 0x80) as u8;
        n += 1;
        v >>= 7;
        if v == 0 {
            break;
        }
    }
    buf[0] &= 0x7f;
    debug_assert!(n <= 9);
    for (i, b) in buf[..n].iter().rev().enumerate() {
        p[i] = *b;
    }
    n
}

/// Encode `v` into a new buffer; returns the buffer and the encoded length.
pub fn encode_varint(v: u64) -> ([u8; MAX_VARINT_LEN], usize) {
    let mut buf = [0u8; MAX_VARINT_LEN];
    let n = put_varint(&mut buf, v);
    (buf, n)
}

/// Append the varint encoding of `v` to `out`.
pub fn push_varint(out: &mut Vec<u8>, v: u64) -> usize {
    let (buf, n) = encode_varint(v);
    out.extend_from_slice(&buf[..n]);
    n
}

/// `sqlite3GetVarint`: decode the varint at the front of `p`.  Returns the
/// value and the number of bytes read (1 to 9).
pub fn get_varint(p: &[u8]) -> (u64, usize) {
    let mut v: u64 = 0;
    for i in 0..8 {
        let b = at(p, i);
        v = (v << 7) | u64::from(b & 0x7f);
        if b < 0x80 {
            return (v, i + 1);
        }
    }
    v = (v << 8) | u64::from(at(p, 8));
    (v, 9)
}

/// `sqlite3VarintValue`: the value of the varint at the front of `p`,
/// reinterpreted as signed.
pub fn varint_value(p: &[u8]) -> i64 {
    get_varint(p).0 as i64
}

/// `sqlite3GetVarint32` together with the `getVarint32` macro: decode a
/// varint, saturating to `0xffff_ffff` if the value does not fit in 32 bits.
pub fn get_varint32(p: &[u8]) -> (u32, usize) {
    let b0 = at(p, 0);
    if b0 < 0x80 {
        return (u32::from(b0), 1);
    }
    let b1 = at(p, 1);
    if b1 & 0x80 == 0 {
        return ((u32::from(b0 & 0x7f) << 7) | u32::from(b1), 2);
    }
    let b2 = at(p, 2);
    if b2 & 0x80 == 0 {
        return (
            (u32::from(b0 & 0x7f) << 14) | (u32::from(b1 & 0x7f) << 7) | u32::from(b2),
            3,
        );
    }
    let (v64, n) = get_varint(p);
    (u32::try_from(v64).unwrap_or(u32::MAX), n)
}

/// `sqlite3VarintLen`: the number of bytes needed to store `v`.
///
/// This keeps a quirk of the C code: it counts 7-bit groups, so a value of
/// 2^63 or more reports 10, although [`put_varint`] writes 9.
pub fn varint_len(mut v: u64) -> usize {
    let mut i = 1;
    loop {
        v >>= 7;
        if v == 0 {
            return i;
        }
        i += 1;
    }
}

/// `sqlite3Get4byte`: read a big-endian `u32`.
///
/// # Panics
/// If `p` is shorter than 4 bytes.
#[inline]
pub fn get4byte(p: &[u8]) -> u32 {
    u32::from_be_bytes([p[0], p[1], p[2], p[3]])
}

/// `sqlite3Put4byte`: write a big-endian `u32`.
///
/// # Panics
/// If `p` is shorter than 4 bytes.
#[inline]
pub fn put4byte(p: &mut [u8], v: u32) {
    p[..4].copy_from_slice(&v.to_be_bytes());
}

/// `sqlite3Get8byte`: read a big-endian `u64`.
///
/// # Panics
/// If `p` is shorter than 8 bytes.
#[inline]
pub fn get8byte(p: &[u8]) -> u64 {
    let mut b = [0u8; 8];
    b.copy_from_slice(&p[..8]);
    u64::from_be_bytes(b)
}

/// Write a big-endian `u64`.
///
/// # Panics
/// If `p` is shorter than 8 bytes.
#[inline]
pub fn put8byte(p: &mut [u8], v: u64) {
    p[..8].copy_from_slice(&v.to_be_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_values() {
        assert_eq!(encode_varint(0).1, 1);
        assert_eq!(&encode_varint(0x7f).0[..1], &[0x7f]);
        assert_eq!(&encode_varint(0x80).0[..2], &[0x81, 0x00]);
        assert_eq!(&encode_varint(0x3fff).0[..2], &[0xff, 0x7f]);
        assert_eq!(&encode_varint(0x4000).0[..3], &[0x81, 0x80, 0x00]);
    }

    #[test]
    fn nine_byte_form() {
        let (b, n) = encode_varint(u64::MAX);
        assert_eq!(n, 9);
        assert_eq!(b, [0xff; 9]);
        assert_eq!(get_varint(&b), (u64::MAX, 9));
    }

    #[test]
    fn truncated_input_reads_zeros() {
        assert_eq!(get_varint(&[0x81]), (0x80, 2));
        assert_eq!(get_varint(&[]), (0, 1));
    }

    #[test]
    fn fixed_width() {
        let mut b = [0u8; 8];
        put4byte(&mut b, 0x0102_0304);
        assert_eq!(&b[..4], &[1, 2, 3, 4]);
        assert_eq!(get4byte(&b), 0x0102_0304);
        put8byte(&mut b, 0x0102_0304_0506_0708);
        assert_eq!(get8byte(&b), 0x0102_0304_0506_0708);
    }
}
