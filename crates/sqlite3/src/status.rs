//! Global status counters (`sqlite3_status`).
//!
//! Port of the process-wide half of `status.c`.  The per-connection half
//! (`sqlite3_db_status`) needs the connection object and comes later.
//!
//! In C each counter is guarded by either the memory-allocator mutex or the
//! page-cache mutex.  Here one mutex covers all ten, since every update is
//! a couple of integer operations.

use std::sync::Mutex;

/// The counters (`SQLITE_STATUS_*`).  The discriminants match C.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum StatusOp {
    MemoryUsed = 0,
    PagecacheUsed = 1,
    PagecacheOverflow = 2,
    /// Not used since SQLite 3.21.
    ScratchUsed = 3,
    /// Not used since SQLite 3.21.
    ScratchOverflow = 4,
    MallocSize = 5,
    ParserStack = 6,
    PagecacheSize = 7,
    /// Not used since SQLite 3.21.
    ScratchSize = 8,
    MallocCount = 9,
}

impl StatusOp {
    /// Convert a C `SQLITE_STATUS_*` value.
    pub fn from_code(op: i32) -> Option<Self> {
        use StatusOp::*;
        Some(match op {
            0 => MemoryUsed,
            1 => PagecacheUsed,
            2 => PagecacheOverflow,
            3 => ScratchUsed,
            4 => ScratchOverflow,
            5 => MallocSize,
            6 => ParserStack,
            7 => PagecacheSize,
            8 => ScratchSize,
            9 => MallocCount,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Copy)]
struct Stat {
    now: [i64; 10],
    max: [i64; 10],
}

static STAT: Mutex<Stat> = Mutex::new(Stat {
    now: [0; 10],
    max: [0; 10],
});

fn stat() -> std::sync::MutexGuard<'static, Stat> {
    STAT.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// `sqlite3StatusValue`: the current value.
pub fn value(op: StatusOp) -> i64 {
    stat().now[op as usize]
}

/// `sqlite3StatusUp`: add `n` (which may be negative) and raise the
/// high-water mark if needed.
pub fn up(op: StatusOp, n: i64) {
    let mut s = stat();
    let i = op as usize;
    s.now[i] += n;
    if s.now[i] > s.max[i] {
        s.max[i] = s.now[i];
    }
}

/// `sqlite3StatusDown`: subtract `n`; the high-water mark is unchanged.
pub fn down(op: StatusOp, n: i64) {
    debug_assert!(n >= 0);
    stat().now[op as usize] -= n;
}

/// `sqlite3StatusHighwater`: raise the high-water mark to `x` if larger.
/// Only for `MallocSize`, `PagecacheSize` and `ParserStack`, which record a
/// largest request rather than a running total.
pub fn highwater(op: StatusOp, x: i64) {
    debug_assert!(matches!(
        op,
        StatusOp::MallocSize | StatusOp::PagecacheSize | StatusOp::ParserStack
    ));
    let mut s = stat();
    let i = op as usize;
    if x > s.max[i] {
        s.max[i] = x;
    }
}

/// `sqlite3_status64`: the current value and high-water mark.  With
/// `reset`, the high-water mark is then set to the current value.
pub fn status64(op: StatusOp, reset: bool) -> (i64, i64) {
    let mut s = stat();
    let i = op as usize;
    let r = (s.now[i], s.max[i]);
    if reset {
        s.max[i] = s.now[i];
    }
    r
}

/// `sqlite3_status`: [`status64`] truncated to `i32`, as C does.
pub fn status(op: StatusOp, reset: bool) -> (i32, i32) {
    let (c, h) = status64(op, reset);
    (c as i32, h as i32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counters_and_highwater() {
        // ParserStack is not touched by anything else in this crate yet.
        let op = StatusOp::ParserStack;
        let (base, _) = status64(op, true);
        up(op, 10);
        up(op, 5);
        down(op, 12);
        assert_eq!(status64(op, false), (base + 3, base + 15));
        highwater(op, base + 100);
        assert_eq!(status64(op, true), (base + 3, base + 100));
        assert_eq!(status64(op, false), (base + 3, base + 3));
        down(op, 3);
        assert_eq!(StatusOp::from_code(9), Some(StatusOp::MallocCount));
        assert_eq!(StatusOp::from_code(10), None);
    }
}
