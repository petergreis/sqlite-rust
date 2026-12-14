//! The local time zone (`localtime_r`), for the `localtime` and `utc`
//! modifiers of the date and time functions.

/// The broken-down time `localtime_r` gives (the fields of `struct tm`
/// SQLite reads).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LocalTime {
    /// `tm_year`: years since 1900.
    pub year: i32,
    /// `tm_mon`: 0 to 11.
    pub mon: i32,
    /// `tm_mday`: 1 to 31.
    pub mday: i32,
    /// `tm_hour`
    pub hour: i32,
    /// `tm_min`
    pub min: i32,
    /// `tm_sec`
    pub sec: i32,
}

/// `localtime_r(&t, &tm)`: the local time of `t` seconds since 1970, or
/// `None` if the system cannot say (`osLocaltime` failing).
#[cfg(unix)]
pub fn localtime(t: i64) -> Option<LocalTime> {
    let t: libc::time_t = libc::time_t::try_from(t).ok()?;
    // SAFETY: a zeroed `struct tm` is a valid value of the C struct (all
    // integers, and a null `tm_zone` pointer on the systems that have it).
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: both pointers refer to live locals of the right types;
    // localtime_r is the reentrant form and writes only into `tm`.
    let r = unsafe { libc::localtime_r(&t, &mut tm) };
    if r.is_null() {
        return None;
    }
    Some(LocalTime {
        year: tm.tm_year,
        mon: tm.tm_mon,
        mday: tm.tm_mday,
        hour: tm.tm_hour,
        min: tm.tm_min,
        sec: tm.tm_sec,
    })
}

#[cfg(all(test, unix))]
mod tests {
    #[test]
    fn epoch_is_1970_or_1969() {
        let t = super::localtime(0).unwrap();
        assert!(t.year == 70 || t.year == 69, "{t:?}");
    }
}
