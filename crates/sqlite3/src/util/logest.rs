//! Logarithmic estimates for the query planner.
//!
//! Port of `sqlite3LogEstAdd`, `sqlite3LogEst`, `sqlite3LogEstFromDouble`
//! and `sqlite3LogEstToInt` from `util.c`.
//!
//! A `LogEst` is roughly `10 * log2(x)`: 0 means 1, 10 means 2, 33 means
//! about 10, and so on.  The planner uses them to add and multiply row
//! counts cheaply.

/// `LogEst` (a signed 16-bit number in C).
pub type LogEst = i16;

/// `sqlite3LogEstAdd`: approximate `LogEst` of the sum of two values.
pub fn log_est_add(a: LogEst, b: LogEst) -> LogEst {
    #[rustfmt::skip]
    static X: [u8; 32] = [
        10, 10,                         /* 0,1 */
         9, 9,                          /* 2,3 */
         8, 8,                          /* 4,5 */
         7, 7, 7,                       /* 6,7,8 */
         6, 6, 6,                       /* 9,10,11 */
         5, 5, 5,                       /* 12-14 */
         4, 4, 4, 4,                    /* 15-18 */
         3, 3, 3, 3, 3, 3,              /* 19-24 */
         2, 2, 2, 2, 2, 2, 2,           /* 25-31 */
    ];
    let (hi, lo) = if a >= b { (a, b) } else { (b, a) };
    let (hi32, lo32) = (i32::from(hi), i32::from(lo));
    if hi32 > lo32 + 49 {
        return hi;
    }
    if hi32 > lo32 + 31 {
        return hi + 1;
    }
    hi + LogEst::from(X[(hi32 - lo32) as usize])
}

/// `sqlite3LogEst`: approximately `10 * log2(x)`.
pub fn log_est(x: u64) -> LogEst {
    static A: [LogEst; 8] = [0, 2, 3, 5, 6, 7, 8, 9];
    let mut x = x;
    let mut y: LogEst = 40;
    if x < 8 {
        if x < 2 {
            return 0;
        }
        while x < 8 {
            y -= 10;
            x <<= 1;
        }
    } else {
        let i = 60 - x.leading_zeros() as i32;
        y += (i * 10) as LogEst;
        x >>= i;
    }
    A[(x & 7) as usize] + y - 10
}

/// `sqlite3LogEstFromDouble`
pub fn log_est_from_double(x: f64) -> LogEst {
    if x <= 1.0 {
        return 0;
    }
    if x <= 2_000_000_000.0 {
        return log_est(x as u64);
    }
    let a = x.to_bits();
    let e = (a >> 52) as i64 - 1022;
    (e * 10) as LogEst
}

/// `sqlite3LogEstToInt`: convert back to an integer estimate.
pub fn log_est_to_int(x: LogEst) -> u64 {
    // C stores x%10 in a u64, so a negative remainder wraps; keep that.
    let mut n = i64::from(x % 10) as u64;
    let x = i32::from(x / 10);
    if n >= 5 {
        n = n.wrapping_sub(2);
    } else if n >= 1 {
        n -= 1;
    }
    if x > 60 {
        return i64::MAX as u64;
    }
    let n = n.wrapping_add(8);
    if x >= 3 {
        n << (x - 3)
    } else {
        n.checked_shr((3 - x) as u32).unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_values() {
        assert_eq!(log_est(1), 0);
        assert_eq!(log_est(2), 10);
        assert_eq!(log_est(10), 33);
        assert_eq!(log_est(100), 66);
        assert_eq!(log_est(1_000_000), 199);
        assert_eq!(log_est_to_int(0), 1);
        assert_eq!(log_est_to_int(10), 2);
        assert_eq!(log_est_to_int(33), 10);
        assert_eq!(log_est_add(10, 10), 20);
        assert_eq!(log_est_add(100, 0), 100);
    }
}
