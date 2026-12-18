//! The C library's `acosh`, `asinh` and `atanh`.
//!
//! The math SQL functions (`SQLITE_ENABLE_MATH_FUNCTIONS`) call libm.  For
//! most of them Rust's `f64` methods call the same libm functions, but
//! Rust computes `acosh`, `asinh` and `atanh` itself, with results that can
//! differ from libm's in the last bit; these call libm.

unsafe extern "C" {
    #[link_name = "acosh"]
    fn c_acosh(x: f64) -> f64;
    #[link_name = "asinh"]
    fn c_asinh(x: f64) -> f64;
    #[link_name = "atanh"]
    fn c_atanh(x: f64) -> f64;
}

/// libm's `acosh`.
pub fn acosh(x: f64) -> f64 {
    // SAFETY: a pure function of its argument, defined for every f64.
    unsafe { c_acosh(x) }
}

/// libm's `asinh`.
pub fn asinh(x: f64) -> f64 {
    // SAFETY: as for `acosh`.
    unsafe { c_asinh(x) }
}

/// libm's `atanh`.
pub fn atanh(x: f64) -> f64 {
    // SAFETY: as for `acosh`.
    unsafe { c_atanh(x) }
}

#[cfg(test)]
mod tests {
    #[test]
    fn values() {
        assert_eq!(super::acosh(1.0), 0.0);
        assert!((super::asinh(1.0) - 0.881_373_587_019_543).abs() < 1e-15);
        assert!(super::atanh(2.0).is_nan());
    }
}
