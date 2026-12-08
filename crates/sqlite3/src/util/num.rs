//! Conversions between text and numbers.
//!
//! Port of `sqlite3AtoF`, `sqlite3Atoi64`, `sqlite3DecOrHexToI64`,
//! `sqlite3GetInt32`, `sqlite3Atoi`, `sqlite3GetUInt32`, `sqlite3FpDecode`,
//! `sqlite3Int64ToText` and the 64-bit overflow-checked arithmetic helpers
//! from `util.c`.
//!
//! The floating-point routines are bit-for-bit ports.  SQLite does not use
//! the C library's `strtod`/`printf` here.  It has its own algorithm
//! (adapted from Russ Cox's fpfmt) whose rounding is part of SQLite's
//! observable behaviour, so `str::parse::<f64>` cannot stand in for it.
//!
//! As elsewhere in this crate, input strings are byte slices whose end acts
//! as the C NUL terminator.

use super::ctype::{hex_to_int, is_digit, is_space, is_xdigit};
use super::strings::at;
use crate::utf::Encoding;

const LARGEST_INT64: i64 = i64::MAX;
/// `SMALLEST_INT64`
pub const SMALLEST_INT64: i64 = i64::MIN;
const LARGEST_UINT64: u64 = u64::MAX;

/// `sqlite3IsNaN`
#[inline]
pub fn is_nan(x: f64) -> bool {
    x.is_nan()
}

/// `sqlite3IsOverflow`: true for infinities and NaN.
#[inline]
pub fn is_overflow(x: f64) -> bool {
    !x.is_finite()
}

// ---------------------------------------------------------------------------
// Extended-precision helpers
// ---------------------------------------------------------------------------

/// `sqlite3Multiply128`: returns (high 64 bits, low 64 bits) of `a*b`.
#[inline]
fn multiply128(a: u64, b: u64) -> (u64, u64) {
    let r = u128::from(a) * u128::from(b);
    ((r >> 64) as u64, r as u64)
}

/// `sqlite3Multiply160`: `A = (a<<32)+a_lo` is a 96-bit integer.  Returns
/// the upper 64 bits of `A*b` and the next 32 bits below them.
#[inline]
fn multiply160(a: u64, a_lo: u32, b: u64) -> (u64, u32) {
    let mut r = u128::from(a) * u128::from(b);
    r += (u128::from(a_lo) * u128::from(b)) >> 32;
    ((r >> 64) as u64, ((r >> 32) & 0xffff_ffff) as u32)
}

const POWERSOF10_FIRST: i32 = -348;
const POWERSOF10_LAST: i32 = 347;

#[rustfmt::skip]
static A_BASE: [u64; 27] = [
    0x8000000000000000, /*  0: 1.0e+0 << 63 */
    0xa000000000000000, /*  1: 1.0e+1 << 60 */
    0xc800000000000000, /*  2: 1.0e+2 << 57 */
    0xfa00000000000000, /*  3: 1.0e+3 << 54 */
    0x9c40000000000000, /*  4: 1.0e+4 << 50 */
    0xc350000000000000, /*  5: 1.0e+5 << 47 */
    0xf424000000000000, /*  6: 1.0e+6 << 44 */
    0x9896800000000000, /*  7: 1.0e+7 << 40 */
    0xbebc200000000000, /*  8: 1.0e+8 << 37 */
    0xee6b280000000000, /*  9: 1.0e+9 << 34 */
    0x9502f90000000000, /* 10: 1.0e+10 << 30 */
    0xba43b74000000000, /* 11: 1.0e+11 << 27 */
    0xe8d4a51000000000, /* 12: 1.0e+12 << 24 */
    0x9184e72a00000000, /* 13: 1.0e+13 << 20 */
    0xb5e620f480000000, /* 14: 1.0e+14 << 17 */
    0xe35fa931a0000000, /* 15: 1.0e+15 << 14 */
    0x8e1bc9bf04000000, /* 16: 1.0e+16 << 10 */
    0xb1a2bc2ec5000000, /* 17: 1.0e+17 << 7 */
    0xde0b6b3a76400000, /* 18: 1.0e+18 << 4 */
    0x8ac7230489e80000, /* 19: 1.0e+19 >> 0 */
    0xad78ebc5ac620000, /* 20: 1.0e+20 >> 3 */
    0xd8d726b7177a8000, /* 21: 1.0e+21 >> 6 */
    0x878678326eac9000, /* 22: 1.0e+22 >> 10 */
    0xa968163f0a57b400, /* 23: 1.0e+23 >> 13 */
    0xd3c21bcecceda100, /* 24: 1.0e+24 >> 16 */
    0x84595161401484a0, /* 25: 1.0e+25 >> 20 */
    0xa56fa5b99019a5c8, /* 26: 1.0e+26 >> 23 */
];

#[rustfmt::skip]
static A_SCALE: [u64; 26] = [
    0x8049a4ac0c5811ae, /*  0: 1.0e-351 << 1229 */
    0xcf42894a5dce35ea, /*  1: 1.0e-324 << 1140 */
    0xa76c582338ed2621, /*  2: 1.0e-297 << 1050 */
    0x873e4f75e2224e68, /*  3: 1.0e-270 << 960 */
    0xda7f5bf590966848, /*  4: 1.0e-243 << 871 */
    0xb080392cc4349dec, /*  5: 1.0e-216 << 781 */
    0x8e938662882af53e, /*  6: 1.0e-189 << 691 */
    0xe65829b3046b0afa, /*  7: 1.0e-162 << 602 */
    0xba121a4650e4ddeb, /*  8: 1.0e-135 << 512 */
    0x964e858c91ba2655, /*  9: 1.0e-108 << 422 */
    0xf2d56790ab41c2a2, /* 10: 1.0e-81 << 333 */
    0xc428d05aa4751e4c, /* 11: 1.0e-54 << 243 */
    0x9e74d1b791e07e48, /* 12: 1.0e-27 << 153 */
    0xcccccccccccccccc, /* 13: 1.0e-1 << 67 (special case) */
    0xcecb8f27f4200f3a, /* 14: 1.0e+27 >> 26 */
    0xa70c3c40a64e6c51, /* 15: 1.0e+54 >> 116 */
    0x86f0ac99b4e8dafd, /* 16: 1.0e+81 >> 206 */
    0xda01ee641a708de9, /* 17: 1.0e+108 >> 295 */
    0xb01ae745b101e9e4, /* 18: 1.0e+135 >> 385 */
    0x8e41ade9fbebc27d, /* 19: 1.0e+162 >> 475 */
    0xe5d3ef282a242e81, /* 20: 1.0e+189 >> 564 */
    0xb9a74a0637ce2ee1, /* 21: 1.0e+216 >> 654 */
    0x95f83d0a1fb69cd9, /* 22: 1.0e+243 >> 744 */
    0xf24a01a73cf2dccf, /* 23: 1.0e+270 >> 833 */
    0xc3b8358109e84f07, /* 24: 1.0e+297 >> 923 */
    0x9e19db92b4e31ba9, /* 25: 1.0e+324 >> 1013 */
];

#[rustfmt::skip]
static A_SCALE_LO: [u32; 26] = [
    0x205b896d, 0x52064cad, 0xaf2af2b8, 0x5a7744a7, 0xaf39a475, 0xbd8d794e,
    0x547eb47b, 0x0cb4a5a3, 0x92f34d62, 0x3a6a07f9, 0xfae27299, 0xaa97e14c,
    0x775ea265, 0xcccccccc, 0x00000000, 0x999090b6, 0x69a028bb, 0xe80e6f48,
    0x5ec05dd0, 0x14588f14, 0x8f1668c9, 0x6d953e2c, 0x4abdaf10, 0xbc633b39,
    0x0a862f81, 0x6c07a2c2,
];

/// `powerOfTen`: the most significant 64 bits of 10^p, plus the next 32.
fn power_of_ten(p: i32) -> (u64, u32) {
    debug_assert!((POWERSOF10_FIRST..=POWERSOF10_LAST).contains(&p));
    let (g, n);
    if p < 0 {
        if p == -1 {
            return (A_SCALE[13], A_SCALE_LO[13]);
        }
        let mut gg = p / 27;
        let mut nn = p % 27;
        if nn != 0 {
            gg -= 1;
            nn += 27;
        }
        g = gg;
        n = nn;
    } else if p < 27 {
        return (A_BASE[p as usize], 0);
    } else {
        g = p / 27;
        n = p % 27;
    }
    let idx = (g + 13) as usize;
    let s = A_SCALE[idx];
    if n == 0 {
        return (s, A_SCALE_LO[idx]);
    }
    let (mut x, mut lo) = multiply160(s, A_SCALE_LO[idx], A_BASE[n as usize]);
    if x & (1u64 << 63) == 0 {
        x = (x << 1) | u64::from((lo >> 31) & 1);
        lo = (lo << 1) | 1;
    }
    (x, lo)
}

/// floor(log2(10^p))
#[inline]
fn pwr10to2(p: i32) -> i32 {
    (p * 108_853) >> 15
}

/// floor(log10(2^p))
#[inline]
fn pwr2to10(p: i32) -> i32 {
    (p * 78_913) >> 18
}

/// `sqlite3Fp2Convert10`: given `r == m * 2^e` with the top bit of `m` set,
/// return `(d, p)` with `r ~= d * 10^p` and `d` having `n` significant
/// digits.
fn fp2_convert10(m: u64, e: i32, n: i32) -> (u64, i32) {
    debug_assert!((1..=18).contains(&n));
    let p = n - 1 - pwr2to10(e + 63);
    let (h, _d1) = multiply128(m, power_of_ten(p).0);
    let d = if n == 18 {
        let h = h >> (-(e + pwr10to2(p) + 2));
        (h + ((h << 1) & 2)) >> 1
    } else {
        h >> (-(e + pwr10to2(p) + 1))
    };
    (d, -p)
}

/// `sqlite3Fp10Convert2`: the IEEE 754 double closest to `d * 10^p`.
fn fp10_convert2(d: u64, p: i32) -> f64 {
    if p < POWERSOF10_FIRST {
        return 0.0;
    }
    if p > POWERSOF10_LAST {
        return f64::INFINITY;
    }
    let b = 64 - d.leading_zeros() as i32;
    let lp = pwr10to2(p);
    let mut e = 53 - b - lp;
    if e > 1074 {
        if e >= 1130 {
            return 0.0;
        }
        e = 1074;
    }
    let s = -(e - (64 - b) + lp + 3);
    let (mut pwr10h, mut pwr10l) = power_of_ten(p);
    if pwr10l != 0 {
        pwr10h = pwr10h.wrapping_add(1);
        pwr10l = !pwr10l;
    }
    let x = d << (64 - b);
    let (mut hi, lo) = multiply128(x, pwr10h);
    let mid1 = (lo >> 32) as u32;
    let mut sticky: u64 = 1;
    if hi & ((1u64 << s) - 1) == 0 {
        let mid2 = (multiply128(x, u64::from(pwr10l) << 32).0 >> 32) as u32;
        sticky = u64::from(mid1.wrapping_sub(mid2) > 1);
        hi -= u64::from(mid1 < mid2);
    }
    let mut u = (hi >> s) | sticky;
    let adj = i32::from(u >= (1u64 << 55) - 2);
    if adj != 0 {
        u = (u >> adj) | (u & 1);
        e -= adj;
    }
    let mut m = (u + 1 + ((u >> 2) & 1)) >> 2;
    if e <= -972 {
        return f64::INFINITY;
    }
    if m & (1u64 << 52) != 0 {
        m = (m & !(1u64 << 52)) | ((1075 - e) as u64) << 52;
    }
    f64::from_bits(m)
}

// ---------------------------------------------------------------------------
// Text -> floating point
// ---------------------------------------------------------------------------

/// The result of [`atof`] (`sqlite3AtoF`).
///
/// `rc` is the C return code, kept because callers test its bits:
///
/// * `rc > 0`: the whole input (ignoring surrounding whitespace) is a number.
/// * `rc <= 0`: empty input, or extra text after the number.  `rc < 0`
///   means some prefix of the input is a number.
/// * bit 0: some prefix is a valid number
/// * bit 1: the input has a decimal point or exponent (it is not an integer)
/// * bit 2: the value is exactly zero, not an underflow
/// * bit 3: more than about 19 significant digits were given
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AtoF {
    pub value: f64,
    pub rc: i32,
}

impl AtoF {
    /// The whole input is a valid number.
    pub fn is_number(&self) -> bool {
        self.rc > 0
    }
    /// Some prefix of the input is a valid number.
    pub fn has_numeric_prefix(&self) -> bool {
        self.rc & 1 != 0
    }
    /// The number has a decimal point or an exponent.
    pub fn is_real(&self) -> bool {
        self.rc & 2 != 0
    }
    /// The value is exactly 0.0.
    pub fn is_exact_zero(&self) -> bool {
        self.rc & 4 != 0
    }
    /// The input had more significant digits than could be used.
    pub fn is_excess_digits(&self) -> bool {
        self.rc & 8 != 0
    }
}

/// `sqlite3AtoF`: convert UTF-8 text to a double.
///
/// Accepted forms, with optional leading and trailing whitespace:
/// `[+-]digits[E[+-]digits]`, `[+-]digits.[digits][E[+-]digits]` and
/// `[+-].digits[E[+-]digits]`.
pub fn atof(input: &[u8]) -> AtoF {
    let z = input;
    let mut i = 0usize;
    let mut neg = false;
    let mut s: u64 = 0;
    let mut d: i32 = 0;
    let mut m_state: i32 = 0;

    let digit = |i: usize| -> Option<u64> {
        let c = at(z, i);
        c.is_ascii_digit().then(|| u64::from(c - b'0'))
    };

    // Leading whitespace and sign.  Mirrors the gotos in the C code.
    let mut have_int = false;
    loop {
        if digit(i).is_some() {
            have_int = true;
            break;
        }
        match at(z, i) {
            b'-' => {
                neg = true;
                i += 1;
                have_int = digit(i).is_some();
                break;
            }
            b'+' => {
                i += 1;
                have_int = digit(i).is_some();
                break;
            }
            c if is_space(c) => {
                while is_space(at(z, i)) {
                    i += 1;
                }
            }
            _ => break,
        }
    }

    if have_int {
        m_state = 1;
        s = digit(i).unwrap_or(0);
        i += 1;
        while let Some(v) = digit(i) {
            s = s * 10 + v;
            i += 1;
            if s >= (LARGEST_UINT64 - 9) / 10 {
                m_state = 9;
                while is_digit(at(z, i)) {
                    i += 1;
                    d += 1;
                }
                break;
            }
        }
    }

    // Decimal point.
    if at(z, i) == b'.' {
        i += 1;
        if is_digit(at(z, i)) {
            m_state |= 1;
            loop {
                if s < (LARGEST_UINT64 - 9) / 10 {
                    s = s * 10 + u64::from(at(z, i) - b'0');
                    d -= 1;
                } else {
                    m_state = 11;
                }
                i += 1;
                if !is_digit(at(z, i)) {
                    break;
                }
            }
        } else if m_state == 0 {
            return AtoF { value: 0.0, rc: 0 };
        }
        m_state |= 2;
    } else if m_state == 0 {
        return AtoF { value: 0.0, rc: 0 };
    }

    // Exponent.
    if matches!(at(z, i), b'e' | b'E') {
        i += 1;
        let esign = if at(z, i) == b'-' {
            i += 1;
            -1
        } else {
            if at(z, i) == b'+' {
                i += 1;
            }
            1
        };
        if let Some(v) = digit(i) {
            let mut exp = v as i32;
            i += 1;
            m_state |= 2;
            while let Some(v) = digit(i) {
                exp = if exp < 10000 {
                    exp * 10 + v as i32
                } else {
                    10000
                };
                i += 1;
            }
            d += esign * exp;
        } else {
            // Leave z[i] at 'e', '+' or '-' so the result reports extra text.
            i -= 1;
        }
    }

    let mut value = if s == 0 {
        m_state |= 4;
        0.0
    } else {
        fp10_convert2(s, d)
    };
    if neg {
        value = -value;
    }
    debug_assert!(!value.is_nan());

    if at(z, i) == 0 {
        return AtoF { value, rc: m_state };
    }
    if is_space(at(z, i)) {
        while is_space(at(z, i)) {
            i += 1;
        }
        if at(z, i) == 0 {
            return AtoF { value, rc: m_state };
        }
    }
    AtoF {
        value,
        rc: (0xffff_fff0u32 as i32) | m_state,
    }
}

// ---------------------------------------------------------------------------
// Text -> integer
// ---------------------------------------------------------------------------

/// The result code of [`atoi64`] and [`dec_or_hex_to_i64`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AtoiStatus {
    /// (-1) No prefix of the input looks like an integer.
    NotANumber,
    /// (0) Converted; fits in a signed 64-bit integer.
    Ok,
    /// (1) Extra non-space text after the integer.
    ExtraText,
    /// (2) Too large for a signed 64-bit integer, or malformed.
    Overflow,
    /// (3) Exactly 9223372036854775808, which fits only when negated.
    TwoPow63,
}

impl AtoiStatus {
    /// The C return code.
    pub fn code(self) -> i32 {
        match self {
            Self::NotANumber => -1,
            Self::Ok => 0,
            Self::ExtraText => 1,
            Self::Overflow => 2,
            Self::TwoPow63 => 3,
        }
    }
    fn from_code(c: i32) -> Self {
        match c {
            -1 => Self::NotANumber,
            0 => Self::Ok,
            1 => Self::ExtraText,
            2 => Self::Overflow,
            _ => Self::TwoPow63,
        }
    }
}

/// `compare2pow63`: compare the 19 digits at `z[0], z[incr], ...` with
/// "9223372036854775808".
fn compare2pow63(z: &[u8], incr: usize) -> i32 {
    const POW63: &[u8; 18] = b"922337203685477580";
    let mut c = 0i32;
    let mut i = 0;
    while c == 0 && i < 18 {
        c = (i32::from(at(z, i * incr)) - i32::from(POW63[i])) * 10;
        i += 1;
    }
    if c == 0 {
        c = i32::from(at(z, 18 * incr)) - i32::from(b'8');
    }
    c
}

/// `sqlite3Atoi64`: convert decimal text in the given encoding to an `i64`.
/// Hexadecimal is not accepted.  The input does not need a terminator.
///
/// On overflow the value saturates to `i64::MAX` or `i64::MIN`.
pub fn atoi64(input: &[u8], enc: Encoding) -> (i64, AtoiStatus) {
    let mut length = input.len();
    let incr;
    let mut non_num = false;
    let mut start = 0usize;
    let end;
    if enc == Encoding::Utf8 {
        incr = 1;
        end = length;
    } else {
        incr = 2;
        length &= !1;
        let mut i = 3 - enc as usize;
        while i < length && input[i] == 0 {
            i += 2;
        }
        non_num = i < length;
        end = i ^ 1;
        start += (enc as usize) & 1;
    }
    let z = |k: usize| -> u8 {
        if k < end {
            input[k]
        } else {
            0
        }
    };
    let mut p = start;
    while p < end && is_space(z(p)) {
        p += incr;
    }
    let mut neg = false;
    if p < end {
        if z(p) == b'-' {
            neg = true;
            p += incr;
        } else if z(p) == b'+' {
            p += incr;
        }
    }
    let z_start = p;
    while p < end && z(p) == b'0' {
        p += incr;
    }
    let mut u: u64 = 0;
    let mut i = 0usize;
    while p + i < end {
        let c = z(p + i).wrapping_sub(b'0');
        if c > 9 {
            break;
        }
        u = u.wrapping_mul(10).wrapping_add(u64::from(c));
        i += incr;
    }
    let mut num = if u > LARGEST_INT64 as u64 {
        if neg {
            SMALLEST_INT64
        } else {
            LARGEST_INT64
        }
    } else if neg {
        -(u as i64)
    } else {
        u as i64
    };
    let mut rc = 0;
    if i == 0 && z_start == p {
        rc = -1;
    } else if non_num {
        rc = 1;
    } else if p + i < end {
        let mut jj = i;
        loop {
            if !is_space(z(p + jj)) {
                rc = 1;
                break;
            }
            jj += incr;
            if p + jj >= end {
                break;
            }
        }
    }
    if i < 19 * incr {
        debug_assert!(u <= LARGEST_INT64 as u64);
        return (num, AtoiStatus::from_code(rc));
    }
    // 19 or more digits: compare against 9223372036854775808.
    let j = if i > 19 * incr {
        1
    } else {
        compare2pow63(input.get(p..).unwrap_or(&[]), incr)
    };
    if j < 0 {
        return (num, AtoiStatus::from_code(rc));
    }
    num = if neg { SMALLEST_INT64 } else { LARGEST_INT64 };
    if j > 0 {
        (num, AtoiStatus::Overflow)
    } else if neg {
        (num, AtoiStatus::from_code(rc))
    } else {
        (num, AtoiStatus::TwoPow63)
    }
}

/// `sqlite3DecOrHexToI64`: convert a decimal or `0x` hexadecimal UTF-8
/// integer literal.  Never returns [`AtoiStatus::NotANumber`] for hex input.
pub fn dec_or_hex_to_i64(z: &[u8]) -> (i64, AtoiStatus) {
    if at(z, 0) == b'0' && matches!(at(z, 1), b'x' | b'X') {
        let mut i = 2;
        while at(z, i) == b'0' {
            i += 1;
        }
        let mut k = i;
        let mut u: u64 = 0;
        while is_xdigit(at(z, k)) {
            u = u
                .wrapping_mul(16)
                .wrapping_add(u64::from(hex_to_int(at(z, k))));
            k += 1;
        }
        let v = u as i64;
        if k - i > 16 {
            return (v, AtoiStatus::Overflow);
        }
        if at(z, k) != 0 {
            return (v, AtoiStatus::ExtraText);
        }
        (v, AtoiStatus::Ok)
    } else {
        // n = strspn(z, "+- \n\t0123456789"), plus one more byte if not at end.
        let mut n = z
            .iter()
            .take_while(|&&c| c != 0 && b"+- \n\t0123456789".contains(&c))
            .count();
        if at(z, n) != 0 {
            n += 1;
        }
        atoi64(&z[..n.min(z.len())], Encoding::Utf8)
    }
}

/// `sqlite3GetInt32`: parse a decimal or hex integer that fits in 32 bits.
/// Trailing non-numeric text is ignored.
pub fn get_int32(z: &[u8]) -> Option<i32> {
    let mut p = 0;
    let mut neg = false;
    if at(z, 0) == b'-' {
        neg = true;
        p = 1;
    } else if at(z, 0) == b'+' {
        p = 1;
    } else if at(z, 0) == b'0' && matches!(at(z, 1), b'x' | b'X') && is_xdigit(at(z, 2)) {
        p = 2;
        while at(z, p) == b'0' {
            p += 1;
        }
        let mut u: u32 = 0;
        let mut i = 0;
        while i < 8 && is_xdigit(at(z, p + i)) {
            u = u * 16 + u32::from(hex_to_int(at(z, p + i)));
            i += 1;
        }
        return if u & 0x8000_0000 == 0 && !is_xdigit(at(z, p + i)) {
            Some(u as i32)
        } else {
            None
        };
    }
    if !is_digit(at(z, p)) {
        return None;
    }
    while at(z, p) == b'0' {
        p += 1;
    }
    let mut v: i64 = 0;
    let mut i = 0;
    while i < 11 && at(z, p + i).is_ascii_digit() {
        v = v * 10 + i64::from(at(z, p + i) - b'0');
        i += 1;
    }
    if i > 10 {
        return None;
    }
    if v - i64::from(neg) > 2_147_483_647 {
        return None;
    }
    if neg {
        v = -v;
    }
    Some(v as i32)
}

/// `sqlite3Atoi`: [`get_int32`], or 0 if the text is not such an integer.
pub fn atoi(z: &[u8]) -> i32 {
    get_int32(z).unwrap_or(0)
}

/// `sqlite3GetUInt32`: parse a decimal `u32`; the whole input must be
/// digits.
pub fn get_uint32(z: &[u8]) -> Option<u32> {
    let mut v: u64 = 0;
    let mut i = 0;
    while is_digit(at(z, i)) {
        v = v * 10 + u64::from(at(z, i) - b'0');
        if v > 4_294_967_295 {
            return None;
        }
        i += 1;
    }
    if i == 0 || at(z, i) != 0 {
        return None;
    }
    Some(v as u32)
}

// ---------------------------------------------------------------------------
// Numbers -> text
// ---------------------------------------------------------------------------

/// `sqlite3Int64ToText`
pub fn int64_to_text(v: i64) -> String {
    v.to_string()
}

/// A decoded floating-point value (`FpDecode`, used by `printf.c`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FpDecode {
    /// `b'+'` or `b'-'`.
    pub sign: u8,
    /// 0 for a finite value, 1 for infinity, 2 for NaN.
    pub is_special: u8,
    /// Significant digits as ASCII, with no trailing zeros.
    pub digits: Vec<u8>,
    /// Position of the decimal point: the value is `0.DIGITS * 10^i_dp`.
    pub i_dp: i32,
}

/// `sqlite3FpDecode`: decode `r` into significant decimal digits.
///
/// If `i_round <= 0`, round to `-i_round` digits after the decimal point,
/// but to at most `mx_round` significant digits.  If `i_round > 0`, round
/// to `min(i_round, mx_round)` significant digits.
pub fn fp_decode(r: f64, i_round: i32, mx_round: i32) -> FpDecode {
    debug_assert!(mx_round > 0);
    let mut r = r;
    let sign;
    if r < 0.0 {
        sign = b'-';
        r = -r;
    } else if r == 0.0 {
        return FpDecode {
            sign: b'+',
            is_special: 0,
            digits: b"0".to_vec(),
            i_dp: 1,
        };
    } else {
        sign = b'+';
    }
    let bits = r.to_bits();
    let mut e = ((bits >> 52) & 0x7ff) as i32;
    if e == 0x7ff {
        // NaN has its sign cleared by the r<0.0 test above failing.
        let is_special = 1 + u8::from(bits != 0x7ff0_0000_0000_0000);
        return FpDecode {
            sign,
            is_special,
            digits: Vec::new(),
            i_dp: 0,
        };
    }
    let mut v = bits & 0x000f_ffff_ffff_ffff;
    if e == 0 {
        let nn = v.leading_zeros() as i32;
        v <<= nn;
        e = -1074 - nn;
    } else {
        v = (v << 11) | (1u64 << 63);
        e -= 1086;
    }
    let nd = if i_round <= 0 || i_round >= 18 {
        18
    } else {
        i_round + 1
    };
    let (v, exp) = fp2_convert10(v, e, nd);
    debug_assert!(v > 0);

    // zBuf holds one spare slot in front for a carry digit.
    const U64_DIGITS: usize = 20;
    let text = v.to_string().into_bytes();
    let mut buf = [b'0'; U64_DIGITS + 1];
    let mut i = U64_DIGITS - text.len();
    buf[i..U64_DIGITS].copy_from_slice(&text);
    let mut n = text.len() as i32;
    let mut i_dp = n + exp;
    let mut i_round = i_round;
    if i_round <= 0 {
        i_round = i_dp - i_round;
        if i_round == 0 && buf[i] >= b'5' {
            i_round = 1;
            i -= 1;
            buf[i] = b'0';
            n += 1;
            i_dp += 1;
        }
    }
    let mut z = i; // index of first digit
    if i_round > 0 && (i_round < n || n > mx_round) {
        if i_round > mx_round {
            i_round = mx_round;
        }
        let zd = |k: i32| buf[z + k as usize];
        if i_round == 17 {
            // With the "!" flag ("%!.17g") try a shorter precision if it
            // still round-trips: 49.47 rather than 49.469999999999999.
            if zd(15) == b'9' && zd(14) == b'9' {
                let mut jj = 14;
                while jj > 0 && zd(jj - 1) == b'9' {
                    jj -= 1;
                }
                let v2 = if jj == 0 {
                    1
                } else {
                    let mut v2 = u64::from(zd(0) - b'0');
                    for kk in 1..jj {
                        v2 = v2 * 10 + u64::from(zd(kk) - b'0');
                    }
                    v2 + 1
                };
                if r == fp10_convert2(v2, exp + n - jj) {
                    i_round = jj + 1;
                }
            } else if i_dp >= n || (zd(15) == b'0' && zd(14) == b'0' && zd(13) == b'0') {
                debug_assert!(zd(0) != b'0');
                let mut jj = 13;
                while zd(jj - 1) == b'0' {
                    jj -= 1;
                }
                let mut v2 = u64::from(zd(0) - b'0');
                for kk in 1..jj {
                    v2 = v2 * 10 + u64::from(zd(kk) - b'0');
                }
                if r == fp10_convert2(v2, exp + n - jj) {
                    i_round = jj + 1;
                }
            }
        }
        n = i_round;
        if buf[z + i_round as usize] >= b'5' {
            let mut j = i_round - 1;
            loop {
                let k = z + j as usize;
                buf[k] += 1;
                if buf[k] <= b'9' {
                    break;
                }
                buf[k] = b'0';
                if j == 0 {
                    z -= 1;
                    buf[z] = b'1';
                    n += 1;
                    i_dp += 1;
                    break;
                }
                j -= 1;
            }
        }
    }
    debug_assert!(n > 0);
    while buf[z + n as usize - 1] == b'0' {
        n -= 1;
        debug_assert!(n > 0);
    }
    FpDecode {
        sign,
        is_special: 0,
        digits: buf[z..z + n as usize].to_vec(),
        i_dp,
    }
}

// ---------------------------------------------------------------------------
// Overflow-checked arithmetic
// ---------------------------------------------------------------------------

/// `sqlite3AddInt64`: `a + b`, or `None` on overflow.
#[inline]
pub fn add_int64(a: i64, b: i64) -> Option<i64> {
    a.checked_add(b)
}

/// `sqlite3SubInt64`: `a - b`, or `None` on overflow.
#[inline]
pub fn sub_int64(a: i64, b: i64) -> Option<i64> {
    a.checked_sub(b)
}

/// `sqlite3MulInt64`: `a * b`, or `None` on overflow.
#[inline]
pub fn mul_int64(a: i64, b: i64) -> Option<i64> {
    a.checked_mul(b)
}

/// `sqlite3AbsInt32`: |x|, with `i32::MIN` mapped to `i32::MAX`.
#[inline]
pub fn abs_int32(x: i32) -> i32 {
    x.checked_abs().unwrap_or(i32::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atof_basic() {
        let r = atof(b"1.5");
        assert_eq!(r.value, 1.5);
        assert_eq!(r.rc, 3);
        assert_eq!(atof(b"  -2e3  ").value, -2000.0);
        assert_eq!(atof(b"12").rc, 1);
        assert_eq!(atof(b"").rc, 0);
        assert_eq!(atof(b"abc").rc, 0);
        assert!(atof(b"12abc").rc < 0);
        assert!(atof(b"1e").rc < 0);
        assert_eq!(atof(b"0.0").rc, 1 | 2 | 4);
        assert_eq!(atof(b".5").value, 0.5);
        assert_eq!(atof(b"1e400").value, f64::INFINITY);
        assert_eq!(atof(b"1e-400").value, 0.0);
    }

    #[test]
    fn atoi64_basic() {
        let u8e = Encoding::Utf8;
        assert_eq!(atoi64(b"123", u8e), (123, AtoiStatus::Ok));
        assert_eq!(atoi64(b"  -45  ", u8e), (-45, AtoiStatus::Ok));
        assert_eq!(atoi64(b"12x", u8e), (12, AtoiStatus::ExtraText));
        assert_eq!(atoi64(b"x", u8e).1, AtoiStatus::NotANumber);
        assert_eq!(
            atoi64(b"9223372036854775807", u8e),
            (i64::MAX, AtoiStatus::Ok)
        );
        assert_eq!(
            atoi64(b"9223372036854775808", u8e),
            (i64::MAX, AtoiStatus::TwoPow63)
        );
        assert_eq!(
            atoi64(b"-9223372036854775808", u8e),
            (i64::MIN, AtoiStatus::Ok)
        );
        assert_eq!(atoi64(b"9223372036854775809", u8e).1, AtoiStatus::Overflow);
        assert_eq!(atoi64(b"99999999999999999999", u8e).1, AtoiStatus::Overflow);
    }

    #[test]
    fn atoi64_utf16() {
        let le: Vec<u8> = "  -77".encode_utf16().flat_map(u16::to_le_bytes).collect();
        assert_eq!(atoi64(&le, Encoding::Utf16le), (-77, AtoiStatus::Ok));
        let be: Vec<u8> = "1234".encode_utf16().flat_map(u16::to_be_bytes).collect();
        assert_eq!(atoi64(&be, Encoding::Utf16be), (1234, AtoiStatus::Ok));
        let bad: Vec<u8> = "12\u{263a}"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        assert_eq!(atoi64(&bad, Encoding::Utf16le), (12, AtoiStatus::ExtraText));
    }

    #[test]
    fn hex_and_int32() {
        assert_eq!(dec_or_hex_to_i64(b"0x10"), (16, AtoiStatus::Ok));
        assert_eq!(
            dec_or_hex_to_i64(b"0xffffffffffffffff"),
            (-1, AtoiStatus::Ok)
        );
        assert_eq!(
            dec_or_hex_to_i64(b"0x1ffffffffffffffff").1,
            AtoiStatus::Overflow
        );
        assert_eq!(get_int32(b"2147483647"), Some(i32::MAX));
        assert_eq!(get_int32(b"-2147483648"), Some(i32::MIN));
        assert_eq!(get_int32(b"2147483648"), None);
        assert_eq!(get_int32(b"0x7fffffff"), Some(i32::MAX));
        assert_eq!(get_int32(b"0x80000000"), None);
        assert_eq!(get_int32(b"12abc"), Some(12));
        assert_eq!(get_uint32(b"4294967295"), Some(u32::MAX));
        assert_eq!(get_uint32(b"4294967296"), None);
        assert_eq!(get_uint32(b"12a"), None);
    }

    #[test]
    fn fp_decode_basic() {
        let d = fp_decode(49.47, 17, 17);
        assert_eq!(d.digits, b"4947");
        assert_eq!(d.i_dp, 2);
        let d = fp_decode(-0.001, 15, 15);
        assert_eq!((d.sign, d.digits.as_slice(), d.i_dp), (b'-', &b"1"[..], -2));
        assert_eq!(fp_decode(f64::INFINITY, 15, 15).is_special, 1);
        assert_eq!(fp_decode(f64::NAN, 15, 15).is_special, 2);
    }

    #[test]
    fn checked_arith() {
        assert_eq!(add_int64(i64::MAX, 1), None);
        assert_eq!(sub_int64(0, i64::MIN), None);
        assert_eq!(mul_int64(-1, i64::MIN), None);
        assert_eq!(abs_int32(i32::MIN), i32::MAX);
    }
}
