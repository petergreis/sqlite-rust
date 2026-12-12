//! The date and time functions (`date.c`): `julianday()`, `unixepoch()`,
//! `date()`, `time()`, `datetime()`, `strftime()`, `timediff()` and
//! `current_date`/`current_time`/`current_timestamp`.
//!
//! Times are Julian day numbers in milliseconds (`iJD`), as in C, and each
//! function works on a `DateTime` that knows which of its forms (Julian
//! day, year-month-day, hour-minute-second) are valid.

use crate::printf::{Arg, StrAccum};
use crate::util::ctype::{is_digit, is_space};
use crate::util::num::atof;
use crate::util::strings::{str_icmp, strnicmp};
use crate::vdbe::func::FuncContext;
use crate::vdbe::mem::Mem;

/// `DateTime`
#[derive(Debug, Clone, Copy, Default)]
struct DateTime {
    /// `iJD`: milliseconds since the Julian epoch.
    i_jd: i64,
    y: i32,
    mo: i32,
    d: i32,
    h: i32,
    mi: i32,
    /// `tz`: minutes east of UTC.
    tz: i32,
    s: f64,
    valid_jd: bool,
    valid_ymd: bool,
    valid_hms: bool,
    /// `nFloor`: days a too-large day of the month spilled over.
    n_floor: i32,
    /// `rawS`: `s` holds a number not yet interpreted.
    raw_s: bool,
    is_error: bool,
    use_subsec: bool,
    is_utc: bool,
    is_local: bool,
}

/// The byte at `i`, or 0 past the end (C's terminator).
fn at(z: &[u8], i: usize) -> u8 {
    z.get(i).copied().unwrap_or(0)
}

/// `getDigits`: read fields described by `fmt` (4 characters each: the
/// number of digits, the minimum, a letter for the maximum and the
/// separator after it).  How many fields were read, and their values.
fn get_digits(z: &[u8], fmt: &[u8]) -> (usize, [i32; 3]) {
    const MX: [i32; 6] = [12, 14, 24, 31, 59, 14712];
    let mut vals = [0i32; 3];
    let mut cnt = 0;
    let (mut zi, mut fi) = (0usize, 0usize);
    loop {
        let n = fmt[fi] - b'0';
        let min = i32::from(fmt[fi + 1] - b'0');
        let max = MX[usize::from(fmt[fi + 2] - b'a')];
        let next_c = at(fmt, fi + 3);
        let mut val = 0i32;
        for _ in 0..n {
            let c = at(z, zi);
            if !is_digit(c) {
                return (cnt, vals);
            }
            val = val * 10 + i32::from(c - b'0');
            zi += 1;
        }
        if val < min || val > max || (next_c != 0 && next_c != at(z, zi)) {
            return (cnt, vals);
        }
        vals[cnt] = val;
        zi += 1;
        cnt += 1;
        fi += 4;
        if next_c == 0 {
            return (cnt, vals);
        }
    }
}

/// `parseTimezone`: an optional `[+-]HH:MM` or `Z`.  True on error.
fn parse_timezone(z: &[u8], p: &mut DateTime) -> bool {
    let mut i = 0;
    while is_space(at(z, i)) {
        i += 1;
    }
    p.tz = 0;
    let c = at(z, i);
    let sgn = match c {
        b'-' => -1,
        b'+' => 1,
        b'Z' | b'z' => {
            i += 1;
            p.is_local = false;
            p.is_utc = true;
            while is_space(at(z, i)) {
                i += 1;
            }
            return at(z, i) != 0;
        }
        _ => return c != 0,
    };
    i += 1;
    let (n, v) = get_digits(&z[i.min(z.len())..], b"20b:20e");
    if n != 2 {
        return true;
    }
    i += 5;
    p.tz = sgn * (v[1] + v[0] * 60);
    if p.tz == 0 {
        p.is_local = false;
        p.is_utc = true;
    }
    while is_space(at(z, i)) {
        i += 1;
    }
    at(z, i) != 0
}

/// `parseHhMmSs`: `HH:MM[:SS[.FFF]]` and a time zone.  True on error.
fn parse_hh_mm_ss(z: &[u8], p: &mut DateTime) -> bool {
    let (n, v) = get_digits(z, b"20c:20e");
    if n != 2 {
        return true;
    }
    let (h, m) = (v[0], v[1]);
    let mut i = 5;
    let mut s = 0;
    let mut ms = 0.0f64;
    if at(z, i) == b':' {
        i += 1;
        let (n, v) = get_digits(&z[i.min(z.len())..], b"20e");
        if n != 1 {
            return true;
        }
        s = v[0];
        i += 2;
        if at(z, i) == b'.' && is_digit(at(z, i + 1)) {
            let mut scale = 1.0f64;
            i += 1;
            while is_digit(at(z, i)) {
                ms = ms * 10.0 + f64::from(at(z, i) - b'0');
                scale *= 10.0;
                i += 1;
            }
            ms /= scale;
            if ms > 0.999 {
                ms = 0.999;
            }
        }
    }
    if h == 24 && (m != 0 || s != 0 || ms != 0.0) {
        return true;
    }
    p.valid_jd = false;
    p.raw_s = false;
    p.valid_hms = true;
    p.h = h;
    p.mi = m;
    p.s = f64::from(s) + ms;
    parse_timezone(&z[i.min(z.len())..], p)
}

/// `datetimeError`
fn datetime_error(p: &mut DateTime) {
    *p = DateTime {
        is_error: true,
        ..Default::default()
    };
}

/// `computeJD`: the Julian day from the year, month, day and time.
fn compute_jd(p: &mut DateTime) {
    if p.valid_jd {
        return;
    }
    let (mut y, mut m, mut d);
    if p.valid_ymd {
        y = p.y;
        m = p.mo;
        d = p.d;
    } else {
        y = 2000;
        m = 1;
        d = 1;
        if p.valid_hms && p.h == 24 {
            p.h = 0;
            d = 2;
        }
    }
    if !(-4713..=9999).contains(&y) || p.raw_s {
        datetime_error(p);
        return;
    }
    if m <= 2 {
        y -= 1;
        m += 12;
    }
    let a = (y + 4800) / 100;
    let b = 38 - a + (a / 4);
    let x1 = 36525 * (y + 4716) / 100;
    let x2 = 306_001 * (m + 1) / 10000;
    p.i_jd = ((f64::from(x1 + x2 + d + b) - 1524.5) * 86_400_000.0) as i64;
    p.valid_jd = true;
    if p.valid_hms {
        p.i_jd +=
            i64::from(p.h) * 3_600_000 + i64::from(p.mi) * 60000 + (p.s * 1000.0 + 0.5) as i64;
        if p.tz != 0 {
            p.i_jd -= i64::from(p.tz) * 60000;
            p.valid_ymd = false;
            p.valid_hms = false;
            p.tz = 0;
            p.is_utc = true;
            p.is_local = false;
        }
    }
}

/// `daysOfMonth`
fn days_of_month(y: i32, m: i32) -> i32 {
    if (1i32 << m) & 0x15aa != 0 {
        31
    } else if m != 2 {
        30
    } else if y % 4 == 0 && (y % 100 != 0 || y % 400 == 0) {
        29
    } else {
        28
    }
}

/// `computeFloor`
fn compute_floor(p: &mut DateTime) {
    let mx = days_of_month(p.y, p.mo);
    p.n_floor = if p.d > mx { p.d - mx } else { 0 };
}

/// `parseYyyyMmDd`: `[-]YYYY-MM-DD` and an optional time.  True on error.
fn parse_yyyy_mm_dd(z: &[u8], p: &mut DateTime) -> bool {
    let (z, neg) = if at(z, 0) == b'-' {
        (&z[1..], true)
    } else {
        (z, false)
    };
    let (n, v) = get_digits(z, b"40f-21a-21d");
    if n != 3 {
        return true;
    }
    let (mut y, mut m, mut d) = (v[0], v[1], v[2]);
    let mut i = 10;
    while is_space(at(z, i)) || at(z, i) == b'T' {
        i += 1;
    }
    let rest = &z[i.min(z.len())..];
    if !parse_hh_mm_ss(rest, p) {
        if p.h == 24 {
            let mx = days_of_month(y, m);
            p.h = 0;
            d += 1;
            if d > mx {
                d -= mx;
                m += 1;
                if m > 12 {
                    m = 1;
                    y += 1;
                }
            }
        }
    } else if at(rest, 0) == 0 {
        p.valid_hms = false;
    } else {
        return true;
    }
    p.valid_jd = false;
    p.valid_ymd = true;
    p.y = if neg { -y } else { y };
    p.mo = m;
    p.d = d;
    compute_floor(p);
    if p.tz != 0 {
        compute_jd(p);
    }
    false
}

/// `setDateTimeToCurrent`: "now".  True on error.
fn set_to_current(ctx: &mut FuncContext<'_>, p: &mut DateTime) -> bool {
    p.i_jd = ctx.stmt_current_time();
    if p.i_jd > 0 {
        p.valid_jd = true;
        p.is_utc = true;
        p.is_local = false;
        clear_ymd_hms_tz(p);
        false
    } else {
        true
    }
}

/// `setRawDateNumber`
fn set_raw_date_number(p: &mut DateTime, r: f64) {
    p.s = r;
    p.raw_s = true;
    if (0.0..5_373_484.5).contains(&r) {
        p.i_jd = (r * 86_400_000.0 + 0.5) as i64;
        p.valid_jd = true;
    }
}

/// `parseDateOrTime`: a date, a time, "now", a number or "subsec".  True on
/// error.
fn parse_date_or_time(ctx: &mut FuncContext<'_>, z: &[u8], p: &mut DateTime) -> bool {
    if !parse_yyyy_mm_dd(z, p) {
        return false;
    }
    if !parse_hh_mm_ss(z, p) {
        return false;
    }
    if str_icmp(z, b"now") == 0 && ctx.not_pure_func() {
        return set_to_current(ctx, p);
    }
    let r = atof(z);
    if r.rc > 0 {
        set_raw_date_number(p, r.value);
        return false;
    }
    if (str_icmp(z, b"subsec") == 0 || str_icmp(z, b"subsecond") == 0) && ctx.not_pure_func() {
        p.use_subsec = true;
        return set_to_current(ctx, p);
    }
    true
}

/// `INT_464269060799999`: the last millisecond of 9999-12-31.
const MAX_JD: i64 = 464_269_060_799_999;

/// `validJulianDay`
fn valid_julian_day(i_jd: i64) -> bool {
    (0..=MAX_JD).contains(&i_jd)
}

/// `computeYMD`: the year, month and day from the Julian day.
fn compute_ymd(p: &mut DateTime) {
    if p.valid_ymd {
        return;
    }
    if !p.valid_jd {
        p.y = 2000;
        p.mo = 1;
        p.d = 1;
    } else if !valid_julian_day(p.i_jd) {
        datetime_error(p);
        return;
    } else {
        let z = ((p.i_jd + 43_200_000) / 86_400_000) as i32;
        let alpha = ((f64::from(z) + 32044.75) / 36524.25) as i32 - 52;
        let a = z + 1 + alpha - ((alpha + 100) / 4) + 25;
        let b = a + 1524;
        let c = ((f64::from(b) - 122.1) / 365.25) as i32;
        let d = (36525 * (c & 32767)) / 100;
        let e = (f64::from(b - d) / 30.6001) as i32;
        let x1 = (30.6001 * f64::from(e)) as i32;
        p.d = b - d - x1;
        p.mo = if e < 14 { e - 1 } else { e - 13 };
        p.y = if p.mo > 2 { c - 4716 } else { c - 4715 };
    }
    p.valid_ymd = true;
}

/// `computeHMS`: the time of day from the Julian day.
fn compute_hms(p: &mut DateTime) {
    if p.valid_hms {
        return;
    }
    compute_jd(p);
    let day_ms = ((p.i_jd + 43_200_000) % 86_400_000) as i32;
    p.s = f64::from(day_ms % 60000) / 1000.0;
    let day_min = day_ms / 60000;
    p.mi = day_min % 60;
    p.h = day_min / 60;
    p.raw_s = false;
    p.valid_hms = true;
}

/// `computeYMD_HMS`
fn compute_ymd_hms(p: &mut DateTime) {
    compute_ymd(p);
    compute_hms(p);
}

/// `clearYMD_HMS_TZ`
fn clear_ymd_hms_tz(p: &mut DateTime) {
    p.valid_ymd = false;
    p.valid_hms = false;
    p.tz = 0;
}

/// `toLocaltime`: convert to local time.  True on error (the result
/// error is set).
fn to_localtime(p: &mut DateTime, ctx: &mut FuncContext<'_>) -> bool {
    compute_jd(p);
    let (t, year_diff);
    if p.i_jd < 2_108_667_600 * 100_000 || p.i_jd > 2_130_141_456 * 100_000 {
        // Out of the range the system's time_t is sure to handle: use a
        // year with the same calendar between 2000 and 2003.
        let mut x = *p;
        compute_ymd_hms(&mut x);
        year_diff = (2000 + x.y % 4) - x.y;
        x.y += year_diff;
        x.valid_jd = false;
        compute_jd(&mut x);
        t = x.i_jd / 1000 - 21_086_676 * 10000;
    } else {
        year_diff = 0;
        t = p.i_jd / 1000 - 21_086_676 * 10000;
    }
    let Some(tm) = crate::os::localtime(t) else {
        ctx.result_error(b"local time unavailable");
        return true;
    };
    p.y = tm.year + 1900 - year_diff;
    p.mo = tm.mon + 1;
    p.d = tm.mday;
    p.h = tm.hour;
    p.mi = tm.min;
    p.s = f64::from(tm.sec) + (p.i_jd % 1000) as f64 * 0.001;
    p.valid_ymd = true;
    p.valid_hms = true;
    p.valid_jd = false;
    p.raw_s = false;
    p.tz = 0;
    p.is_error = false;
    false
}

/// `aXformType`: the units of "+N unit" modifiers, their limits and their
/// lengths in seconds.
const XFORM: [(&[u8], f32, f32); 6] = [
    (b"second", 4.6427e14, 1.0),
    (b"minute", 7.7379e12, 60.0),
    (b"hour", 1.2897e11, 3600.0),
    (b"day", 5_373_485.0, 86400.0),
    (b"month", 176_546.0, 2_592_000.0),
    (b"year", 14713.0, 31_536_000.0),
];

/// `autoAdjustDate`: the "auto" modifier.
fn auto_adjust_date(p: &mut DateTime) {
    if !p.raw_s || p.valid_jd {
        p.raw_s = false;
    } else if p.s >= -21_086_676.0 * 10000.0 && p.s <= 25_340_230.0 * 10000.0 + 799.0 {
        let r = p.s * 1000.0 + 210_866_760_000_000.0;
        clear_ymd_hms_tz(p);
        p.i_jd = (r + 0.5) as i64;
        p.valid_jd = true;
        p.raw_s = false;
    }
}

/// The month or year arithmetic of "+N months" and "+YYYY-MM-DD":
/// normalize `p.mo` into 1..=12.
fn normalize_month(p: &mut DateTime) {
    let x = if p.mo > 0 {
        (p.mo - 1) / 12
    } else {
        (p.mo - 12) / 12
    };
    p.y += x;
    p.mo -= x * 12;
}

/// `parseModifier`: apply modifier `z` (argument `idx`).  True on error.
#[allow(clippy::too_many_lines)]
fn parse_modifier(ctx: &mut FuncContext<'_>, z: &[u8], p: &mut DateTime, idx: usize) -> bool {
    let mut rc = true;
    match at(z, 0).to_ascii_lowercase() {
        b'a' => {
            if str_icmp(z, b"auto") == 0 {
                if idx > 1 {
                    return true;
                }
                auto_adjust_date(p);
                rc = false;
            }
        }
        b'c' => {
            if str_icmp(z, b"ceiling") == 0 {
                compute_jd(p);
                clear_ymd_hms_tz(p);
                rc = false;
                p.n_floor = 0;
            }
        }
        b'e' => {
            if strnicmp(Some(z), Some(b"end of "), 7) != 0 {
                return true;
            }
            if !p.valid_jd && !p.valid_ymd && !p.valid_hms {
                return true;
            }
            let z = &z[7..];
            compute_ymd(p);
            p.valid_hms = true;
            p.h = 23;
            p.mi = 59;
            p.s = 59.999;
            p.raw_s = false;
            p.tz = 0;
            p.valid_jd = false;
            if str_icmp(z, b"month") == 0 {
                p.d = 1;
                p.mo += 1;
                if p.mo > 12 {
                    p.y += 1;
                    p.mo = 1;
                }
                compute_floor(p);
                compute_jd(p);
                p.i_jd -= i64::from(p.n_floor + 1) * 86_400_000;
                clear_ymd_hms_tz(p);
                rc = false;
            } else if str_icmp(z, b"year") == 0 {
                p.mo = 12;
                p.d = 31;
                rc = false;
            } else if str_icmp(z, b"day") == 0 {
                rc = false;
            }
        }
        b'f' => {
            if str_icmp(z, b"floor") == 0 {
                compute_jd(p);
                p.i_jd -= i64::from(p.n_floor) * 86_400_000;
                clear_ymd_hms_tz(p);
                rc = false;
            }
        }
        b'j' => {
            if str_icmp(z, b"julianday") == 0 {
                if idx > 1 {
                    return true;
                }
                if p.valid_jd && p.raw_s {
                    rc = false;
                    p.raw_s = false;
                }
            }
        }
        b'l' => {
            if str_icmp(z, b"localtime") == 0 && ctx.not_pure_func() {
                rc = if p.is_local {
                    false
                } else {
                    to_localtime(p, ctx)
                };
                p.is_utc = false;
                p.is_local = true;
            }
        }
        b'u' => {
            if str_icmp(z, b"unixepoch") == 0 && p.raw_s {
                if idx > 1 {
                    return true;
                }
                let r = p.s * 1000.0 + 210_866_760_000_000.0;
                if (0.0..464_269_060_800_000.0).contains(&r) {
                    clear_ymd_hms_tz(p);
                    p.i_jd = (r + 0.5) as i64;
                    p.valid_jd = true;
                    p.raw_s = false;
                    rc = false;
                }
            } else if str_icmp(z, b"utc") == 0 && ctx.not_pure_func() {
                if !p.is_utc {
                    compute_jd(p);
                    let orig = p.i_jd;
                    let mut guess = orig;
                    let mut err = 0i64;
                    let mut cnt = 0;
                    loop {
                        let mut new = DateTime::default();
                        guess -= err;
                        new.i_jd = guess;
                        new.valid_jd = true;
                        if to_localtime(&mut new, ctx) {
                            return true;
                        }
                        compute_jd(&mut new);
                        err = new.i_jd - orig;
                        let go_on = err != 0 && cnt < 3;
                        cnt += 1;
                        if !go_on {
                            break;
                        }
                    }
                    *p = DateTime {
                        i_jd: guess,
                        valid_jd: true,
                        is_utc: true,
                        ..Default::default()
                    };
                }
                rc = false;
            }
        }
        b'w' => {
            if strnicmp(Some(z), Some(b"weekday "), 8) == 0 {
                let r = atof(&z[8..]);
                if r.rc > 0 && (-6.0..=6.0).contains(&r.value) {
                    let n = r.value as i32;
                    if crate::vdbe::mem::real_same_as_int(r.value, i64::from(n)) {
                        compute_ymd_hms(p);
                        p.tz = 0;
                        p.valid_jd = false;
                        compute_jd(p);
                        let mut zd = ((p.i_jd + 129_600_000) / 86_400_000) % 7;
                        let n = i64::from(n.abs());
                        if zd != n {
                            if zd > n {
                                zd -= 7;
                            }
                            p.i_jd += (n - zd) * 86_400_000;
                            if z[8..].contains(&b'-') {
                                p.i_jd -= 7 * 86_400_000;
                            }
                        }
                        clear_ymd_hms_tz(p);
                        rc = false;
                    }
                }
            }
        }
        b's' => {
            if strnicmp(Some(z), Some(b"start of "), 9) != 0 {
                if str_icmp(z, b"subsec") == 0 || str_icmp(z, b"subsecond") == 0 {
                    p.use_subsec = true;
                    rc = false;
                }
                return rc;
            }
            if !p.valid_jd && !p.valid_ymd && !p.valid_hms {
                return true;
            }
            let z = &z[9..];
            compute_ymd(p);
            p.valid_hms = true;
            p.h = 0;
            p.mi = 0;
            p.s = 0.0;
            p.raw_s = false;
            p.tz = 0;
            p.valid_jd = false;
            if str_icmp(z, b"month") == 0 {
                p.d = 1;
                rc = false;
            } else if str_icmp(z, b"year") == 0 {
                p.mo = 1;
                p.d = 1;
                rc = false;
            } else if str_icmp(z, b"day") == 0 {
                rc = false;
            }
        }
        b'+' | b'-' | b'0'..=b'9' => return parse_numeric_modifier(z, p),
        _ => {}
    }
    rc
}

/// The modifiers that start with a number or a sign: "+N unit",
/// "+YYYY-MM-DD[ HH:MM[:SS]]" and "+HH:MM[:SS]".  True on error.
fn parse_numeric_modifier(z: &[u8], p: &mut DateTime) -> bool {
    let z0 = at(z, 0);
    let mut n = 1usize;
    while at(z, n) != 0 {
        let c = at(z, n);
        if c == b':' || is_space(c) {
            break;
        }
        if c == b'-' {
            if n == 5 && get_digits(&z[1..], b"40f").0 == 1 {
                break;
            }
            if n == 6 && get_digits(&z[1..], b"50f").0 == 1 {
                break;
            }
        }
        n += 1;
    }
    let r = atof(&z[..n.min(z.len())]);
    if r.rc <= 0 {
        return true;
    }
    let mut r = r.value;
    let mut z = z;
    let mut z2_off = 0usize; // z2 = &z[z2_off]
    let mut n2 = n;
    if at(z, n) == b'-' {
        if z0 != b'+' && z0 != b'-' {
            return true;
        }
        let v;
        if n == 5 {
            let (c, vv) = get_digits(&z[1..], b"40f-20a-20d");
            if c != 3 {
                return true;
            }
            v = vv;
        } else {
            let (c, vv) = get_digits(&z[1..], b"50f-20a-20d");
            if c != 3 {
                return true;
            }
            v = vv;
            z = &z[1..];
        }
        let (y, m, mut d) = (v[0], v[1], v[2]);
        if m >= 12 || d >= 31 {
            return true;
        }
        compute_ymd_hms(p);
        p.valid_jd = false;
        if z0 == b'-' {
            p.y -= y;
            p.mo -= m;
            d = -d;
        } else {
            p.y += y;
            p.mo += m;
        }
        normalize_month(p);
        compute_floor(p);
        compute_jd(p);
        p.valid_hms = false;
        p.valid_ymd = false;
        p.i_jd += i64::from(d) * 86_400_000;
        if at(z, 11) == 0 {
            return false;
        }
        if is_space(at(z, 11)) && get_digits(&z[12.min(z.len())..], b"20c:20e").0 == 2 {
            z2_off = 12;
            n2 = 2;
        } else {
            return true;
        }
    }
    let z2 = &z[z2_off.min(z.len())..];
    if at(z2, n2) == b':' {
        let z2 = if is_digit(at(z2, 0)) { z2 } else { &z2[1..] };
        let mut tx = DateTime::default();
        if parse_hh_mm_ss(z2, &mut tx) {
            return true;
        }
        compute_jd(&mut tx);
        tx.i_jd -= 43_200_000;
        let day = tx.i_jd / 86_400_000;
        tx.i_jd -= day * 86_400_000;
        if z0 == b'-' {
            tx.i_jd = -tx.i_jd;
        }
        compute_jd(p);
        clear_ymd_hms_tz(p);
        p.i_jd += tx.i_jd;
        return false;
    }
    // "+N unit"
    let mut i = n;
    while is_space(at(z, i)) {
        i += 1;
    }
    let unit = &z[i.min(z.len())..];
    let unit = &unit[..unit.iter().position(|&c| c == 0).unwrap_or(unit.len())];
    let mut nu = unit.len();
    if !(3..=10).contains(&nu) {
        return true;
    }
    if unit[nu - 1].eq_ignore_ascii_case(&b's') {
        nu -= 1;
    }
    compute_jd(p);
    let rounder = if r < 0.0 { -0.5 } else { 0.5 };
    p.n_floor = 0;
    let mut rc = true;
    for (k, (name, limit, xform)) in XFORM.iter().enumerate() {
        let limit = f64::from(*limit);
        if name.len() == nu
            && strnicmp(Some(name), Some(unit), nu as i32) == 0
            && r > -limit
            && r < limit
        {
            match k {
                4 => {
                    compute_ymd_hms(p);
                    p.mo += r as i32;
                    normalize_month(p);
                    compute_floor(p);
                    p.valid_jd = false;
                    r -= f64::from(r as i32);
                }
                5 => {
                    let y = r as i32;
                    compute_ymd_hms(p);
                    p.y += y;
                    compute_floor(p);
                    p.valid_jd = false;
                    r -= f64::from(r as i32);
                }
                _ => {}
            }
            compute_jd(p);
            p.i_jd += (r * 1000.0 * f64::from(*xform) + rounder) as i64;
            rc = false;
            break;
        }
    }
    clear_ymd_hms_tz(p);
    rc
}

/// The text of an argument, up to its first NUL.
fn text(m: &mut Mem) -> Option<Vec<u8>> {
    let z = m.value_text(crate::utf::Encoding::Utf8)?;
    Some(z[..z.iter().position(|&c| c == 0).unwrap_or(z.len())].to_vec())
}

/// `isDate`: the date the arguments describe (a time value and
/// modifiers).  `None` on error.
fn is_date(ctx: &mut FuncContext<'_>, argv: &mut [Mem]) -> Option<DateTime> {
    let mut p = DateTime::default();
    if argv.is_empty() {
        if !ctx.not_pure_func() {
            return None;
        }
        return (!set_to_current(ctx, &mut p)).then_some(p);
    }
    let t = argv[0].value_type();
    if t == 2 || t == 1 {
        set_raw_date_number(&mut p, argv[0].real_value());
    } else {
        let z = text(&mut argv[0])?;
        if parse_date_or_time(ctx, &z, &mut p) {
            return None;
        }
    }
    for (i, a) in argv.iter_mut().enumerate().skip(1) {
        let z = text(a)?;
        if parse_modifier(ctx, &z, &mut p, i) {
            return None;
        }
    }
    compute_jd(&mut p);
    if p.is_error || !valid_julian_day(p.i_jd) {
        return None;
    }
    if argv.len() == 1 && p.valid_ymd && p.d > 28 {
        p.valid_ymd = false;
    }
    Some(p)
}

/// `juliandayFunc`
pub fn julianday_func(ctx: &mut FuncContext<'_>, argv: &mut [Mem]) {
    if let Some(mut x) = is_date(ctx, argv) {
        compute_jd(&mut x);
        ctx.result_double(x.i_jd as f64 / 86_400_000.0);
    }
}

/// `unixepochFunc`
pub fn unixepoch_func(ctx: &mut FuncContext<'_>, argv: &mut [Mem]) {
    if let Some(mut x) = is_date(ctx, argv) {
        compute_jd(&mut x);
        if x.use_subsec {
            ctx.result_double((x.i_jd - 21_086_676 * 10_000_000) as f64 / 1000.0);
        } else {
            ctx.result_int(x.i_jd / 1000 - 21_086_676 * 10000);
        }
    }
}

/// The year as `datetime()` and `date()` print it: four digits, with a
/// minus sign before a negative year.
fn push_year(out: &mut Vec<u8>, y: i32) {
    if y < 0 {
        out.push(b'-');
    }
    let y = y.abs();
    for d in [1000, 100, 10, 1] {
        out.push(b'0' + ((y / d) % 10) as u8);
    }
}

fn push2(out: &mut Vec<u8>, v: i32) {
    out.push(b'0' + ((v / 10) % 10) as u8);
    out.push(b'0' + (v % 10) as u8);
}

/// The seconds as `datetime()` and `time()` print them.
fn push_seconds(out: &mut Vec<u8>, x: &DateTime) {
    if x.use_subsec {
        let s = (1000.0 * x.s + 0.5) as i32;
        out.push(b'0' + ((s / 10000) % 10) as u8);
        out.push(b'0' + ((s / 1000) % 10) as u8);
        out.push(b'.');
        out.push(b'0' + ((s / 100) % 10) as u8);
        out.push(b'0' + ((s / 10) % 10) as u8);
        out.push(b'0' + (s % 10) as u8);
    } else {
        push2(out, x.s as i32);
    }
}

/// `datetimeFunc`
pub fn datetime_func(ctx: &mut FuncContext<'_>, argv: &mut [Mem]) {
    if let Some(mut x) = is_date(ctx, argv) {
        compute_ymd_hms(&mut x);
        let mut z = Vec::with_capacity(24);
        push_year(&mut z, x.y);
        z.push(b'-');
        push2(&mut z, x.mo);
        z.push(b'-');
        push2(&mut z, x.d);
        z.push(b' ');
        push2(&mut z, x.h);
        z.push(b':');
        push2(&mut z, x.mi);
        z.push(b':');
        push_seconds(&mut z, &x);
        ctx.result_text(&z);
    }
}

/// `timeFunc`
pub fn time_func(ctx: &mut FuncContext<'_>, argv: &mut [Mem]) {
    if let Some(mut x) = is_date(ctx, argv) {
        compute_hms(&mut x);
        let mut z = Vec::with_capacity(12);
        push2(&mut z, x.h);
        z.push(b':');
        push2(&mut z, x.mi);
        z.push(b':');
        push_seconds(&mut z, &x);
        ctx.result_text(&z);
    }
}

/// `dateFunc`
pub fn date_func(ctx: &mut FuncContext<'_>, argv: &mut [Mem]) {
    if let Some(mut x) = is_date(ctx, argv) {
        compute_ymd(&mut x);
        let mut z = Vec::with_capacity(11);
        push_year(&mut z, x.y);
        z.push(b'-');
        push2(&mut z, x.mo);
        z.push(b'-');
        push2(&mut z, x.d);
        ctx.result_text(&z);
    }
}

/// `daysAfterJan01`
fn days_after_jan01(p: &DateTime) -> i32 {
    let mut jan01 = *p;
    jan01.valid_jd = false;
    jan01.mo = 1;
    jan01.d = 1;
    compute_jd(&mut jan01);
    ((p.i_jd - jan01.i_jd + 43_200_000) / 86_400_000) as i32
}

/// `daysAfterMonday`
fn days_after_monday(p: &DateTime) -> i32 {
    (((p.i_jd + 43_200_000) / 86_400_000) % 7) as i32
}

/// `daysAfterSunday`
fn days_after_sunday(p: &DateTime) -> i32 {
    (((p.i_jd + 129_600_000) / 86_400_000) % 7) as i32
}

/// `strftimeFunc`
pub fn strftime_func(ctx: &mut FuncContext<'_>, argv: &mut [Mem]) {
    if argv.is_empty() {
        return;
    }
    let Some(fmt) = text(&mut argv[0]) else {
        return;
    };
    let Some(mut x) = is_date(ctx, &mut argv[1..]) else {
        return;
    };
    let mut res = StrAccum::new(ctx.limit_length());
    compute_jd(&mut x);
    compute_ymd_hms(&mut x);
    let fmtd = |res: &mut StrAccum, f: &[u8], v: i64| res.appendf(f, &[Arg::Int(v)]);
    let (mut i, mut j) = (0usize, 0usize);
    while i < fmt.len() {
        if fmt[i] != b'%' {
            i += 1;
            continue;
        }
        if j < i {
            res.append(&fmt[j..i]);
        }
        i += 1;
        j = i + 1;
        let cf = at(&fmt, i);
        match cf {
            b'd' | b'e' => fmtd(
                &mut res,
                if cf == b'd' { b"%02d" } else { b"%2d" },
                x.d.into(),
            ),
            b'f' => {
                let s = x.s.min(59.999);
                res.appendf(b"%06.3f", &[Arg::Double(s)]);
            }
            b'F' => res.appendf(
                b"%04d-%02d-%02d",
                &[
                    Arg::Int(x.y.into()),
                    Arg::Int(x.mo.into()),
                    Arg::Int(x.d.into()),
                ],
            ),
            b'G' | b'g' => {
                let mut y = x;
                y.i_jd += i64::from(3 - days_after_monday(&x)) * 86_400_000;
                y.valid_ymd = false;
                compute_ymd(&mut y);
                if cf == b'g' {
                    fmtd(&mut res, b"%02d", (y.y % 100).into());
                } else {
                    fmtd(&mut res, b"%04d", y.y.into());
                }
            }
            b'H' | b'k' => fmtd(
                &mut res,
                if cf == b'H' { b"%02d" } else { b"%2d" },
                x.h.into(),
            ),
            b'I' | b'l' => {
                let mut h = x.h;
                if h > 12 {
                    h -= 12;
                }
                if h == 0 {
                    h = 12;
                }
                fmtd(
                    &mut res,
                    if cf == b'I' { b"%02d" } else { b"%2d" },
                    h.into(),
                );
            }
            b'j' => fmtd(&mut res, b"%03d", (days_after_jan01(&x) + 1).into()),
            b'J' => res.appendf(b"%.16g", &[Arg::Double(x.i_jd as f64 / 86_400_000.0)]),
            b'm' => fmtd(&mut res, b"%02d", x.mo.into()),
            b'M' => fmtd(&mut res, b"%02d", x.mi.into()),
            b'p' | b'P' => {
                let z: &[u8] = match (x.h >= 12, cf == b'p') {
                    (true, true) => b"PM",
                    (true, false) => b"pm",
                    (false, true) => b"AM",
                    (false, false) => b"am",
                };
                res.append(z);
            }
            b'R' => res.appendf(b"%02d:%02d", &[Arg::Int(x.h.into()), Arg::Int(x.mi.into())]),
            b's' => {
                if x.use_subsec {
                    res.appendf(
                        b"%.3f",
                        &[Arg::Double(
                            (x.i_jd - 21_086_676 * 10_000_000) as f64 / 1000.0,
                        )],
                    );
                } else {
                    fmtd(&mut res, b"%lld", x.i_jd / 1000 - 21_086_676 * 10000);
                }
            }
            b'S' => fmtd(&mut res, b"%02d", i64::from(x.s as i32)),
            b'T' => res.appendf(
                b"%02d:%02d:%02d",
                &[
                    Arg::Int(x.h.into()),
                    Arg::Int(x.mi.into()),
                    Arg::Int(i64::from(x.s as i32)),
                ],
            ),
            b'u' | b'w' => {
                let mut c = days_after_sunday(&x) as u8 + b'0';
                if c == b'0' && cf == b'u' {
                    c = b'7';
                }
                res.append_char(1, c);
            }
            b'U' => fmtd(
                &mut res,
                b"%02d",
                ((days_after_jan01(&x) - days_after_sunday(&x) + 7) / 7).into(),
            ),
            b'V' => {
                let mut y = x;
                y.i_jd += i64::from(3 - days_after_monday(&x)) * 86_400_000;
                y.valid_ymd = false;
                compute_ymd(&mut y);
                fmtd(&mut res, b"%02d", (days_after_jan01(&y) / 7 + 1).into());
            }
            b'W' => fmtd(
                &mut res,
                b"%02d",
                ((days_after_jan01(&x) - days_after_monday(&x) + 7) / 7).into(),
            ),
            b'Y' => fmtd(&mut res, b"%04d", x.y.into()),
            b'%' => res.append_char(1, b'%'),
            _ => return,
        }
        i += 1;
    }
    if j < i {
        res.append(&fmt[j..i.min(fmt.len())]);
    }
    match res.error() {
        Some(crate::printf::StrError::TooBig) => ctx.result_error_toobig(),
        Some(crate::printf::StrError::NoMem) => ctx.result_error_nomem(),
        None => {
            let z = res.finish().unwrap_or_default();
            ctx.result_text(&z);
        }
    }
}

/// `ctimeFunc`: `current_time`
pub fn ctime_func(ctx: &mut FuncContext<'_>, _argv: &mut [Mem]) {
    time_func(ctx, &mut []);
}

/// `cdateFunc`: `current_date`
pub fn cdate_func(ctx: &mut FuncContext<'_>, _argv: &mut [Mem]) {
    date_func(ctx, &mut []);
}

/// `ctimestampFunc`: `current_timestamp`
pub fn ctimestamp_func(ctx: &mut FuncContext<'_>, _argv: &mut [Mem]) {
    datetime_func(ctx, &mut []);
}

/// `timediffFunc`: `timediff(A, B)`, "+YYYY-MM-DD HH:MM:SS.SSS".
pub fn timediff_func(ctx: &mut FuncContext<'_>, argv: &mut [Mem]) {
    let Some(mut d1) = is_date(ctx, &mut argv[0..1]) else {
        return;
    };
    let Some(mut d2) = is_date(ctx, &mut argv[1..2]) else {
        return;
    };
    compute_ymd_hms(&mut d1);
    compute_ymd_hms(&mut d2);
    let sign;
    let (mut y, mut m);
    if d1.i_jd >= d2.i_jd {
        sign = b'+';
        y = d1.y - d2.y;
        if y != 0 {
            d2.y = d1.y;
            d2.valid_jd = false;
            compute_jd(&mut d2);
        }
        m = d1.mo - d2.mo;
        if m < 0 {
            y -= 1;
            m += 12;
        }
        if m != 0 {
            d2.mo = d1.mo;
            d2.valid_jd = false;
            compute_jd(&mut d2);
        }
        while d1.i_jd < d2.i_jd {
            m -= 1;
            if m < 0 {
                m = 11;
                y -= 1;
            }
            d2.mo -= 1;
            if d2.mo < 1 {
                d2.mo = 12;
                d2.y -= 1;
            }
            d2.valid_jd = false;
            compute_jd(&mut d2);
        }
        d1.i_jd -= d2.i_jd;
        d1.i_jd = d1.i_jd.wrapping_add(1_486_995_408 * 100_000);
    } else {
        sign = b'-';
        y = d2.y - d1.y;
        if y != 0 {
            d2.y = d1.y;
            d2.valid_jd = false;
            compute_jd(&mut d2);
        }
        m = d2.mo - d1.mo;
        if m < 0 {
            y -= 1;
            m += 12;
        }
        if m != 0 {
            d2.mo = d1.mo;
            d2.valid_jd = false;
            compute_jd(&mut d2);
        }
        while d1.i_jd > d2.i_jd {
            m -= 1;
            if m < 0 {
                m = 11;
                y -= 1;
            }
            d2.mo += 1;
            if d2.mo > 12 {
                d2.mo = 1;
                d2.y += 1;
            }
            d2.valid_jd = false;
            compute_jd(&mut d2);
        }
        d1.i_jd = d2.i_jd - d1.i_jd;
        d1.i_jd = d1.i_jd.wrapping_add(1_486_995_408 * 100_000);
    }
    clear_ymd_hms_tz(&mut d1);
    compute_ymd_hms(&mut d1);
    let mut res = StrAccum::new(100);
    res.appendf(
        b"%c%04d-%02d-%02d %02d:%02d:%06.3f",
        &[
            Arg::Int(i64::from(sign)),
            Arg::Int(y.into()),
            Arg::Int(m.into()),
            Arg::Int((d1.d - 1).into()),
            Arg::Int(d1.h.into()),
            Arg::Int(d1.mi.into()),
            Arg::Double(d1.s),
        ],
    );
    match res.error() {
        Some(crate::printf::StrError::TooBig) => ctx.result_error_toobig(),
        Some(crate::printf::StrError::NoMem) => ctx.result_error_nomem(),
        None => {
            let z = res.finish().unwrap_or_default();
            ctx.result_text(&z);
        }
    }
}
