//! Global status counters (`sqlite3_status`).
//!
//! Port of `status.c`: the process-wide counters, and the per-connection
//! ones (`sqlite3_db_status`, [`crate::connection::Connection::db_status`]).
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

/// The `SQLITE_DBSTATUS_*` codes.
pub mod dbstatus {
    pub const LOOKASIDE_USED: i32 = 0;
    pub const CACHE_USED: i32 = 1;
    pub const SCHEMA_USED: i32 = 2;
    pub const STMT_USED: i32 = 3;
    pub const LOOKASIDE_HIT: i32 = 4;
    pub const LOOKASIDE_MISS_SIZE: i32 = 5;
    pub const LOOKASIDE_MISS_FULL: i32 = 6;
    pub const CACHE_HIT: i32 = 7;
    pub const CACHE_MISS: i32 = 8;
    pub const CACHE_WRITE: i32 = 9;
    pub const DEFERRED_FKS: i32 = 10;
    pub const CACHE_USED_SHARED: i32 = 11;
    pub const CACHE_SPILL: i32 = 12;
    pub const TEMPBUF_SPILL: i32 = 13;
}

impl crate::connection::Connection {
    /// `sqlite3_db_status`: the current value and the highwater mark of
    /// counter `op` (resetting it if `reset`), or `SQLITE_ERROR` for an
    /// unknown one.
    ///
    /// The port has no lookaside allocator and does not account memory
    /// per connection, so the `LOOKASIDE_*` counters and the memory
    /// measures (`CACHE_USED`, `CACHE_USED_SHARED`, `SCHEMA_USED`,
    /// `STMT_USED`) are zero.
    pub fn db_status(
        &mut self,
        op: i32,
        reset: bool,
    ) -> Result<(i64, i64), crate::error::ErrorCode> {
        use dbstatus as d;
        let pager_stat = |db: &mut Self, which: usize, dbs: std::ops::Range<usize>| {
            let mut n = 0u64;
            for i in dbs {
                if let Some(bt) = db.dbs.get_mut(i).and_then(|x| x.bt.as_mut()) {
                    n = n.wrapping_add(bt.pager_mut().cache_stat(which, reset));
                }
            }
            n as i64
        };
        Ok(match op {
            d::LOOKASIDE_USED
            | d::CACHE_USED
            | d::SCHEMA_USED
            | d::STMT_USED
            | d::LOOKASIDE_HIT
            | d::LOOKASIDE_MISS_SIZE
            | d::LOOKASIDE_MISS_FULL
            | d::CACHE_USED_SHARED => (0, 0),
            d::CACHE_HIT | d::CACHE_MISS | d::CACHE_WRITE | d::CACHE_SPILL => {
                // (The pager's counters: hit, miss, write, spill.)
                let which = if op == d::CACHE_SPILL {
                    3
                } else {
                    (op - d::CACHE_HIT) as usize
                };
                let n = self.dbs.len();
                (pager_stat(self, which, 0..n), 0)
            }
            d::TEMPBUF_SPILL => {
                let mut n = pager_stat(self, 2, 1..2);
                if let Some(bt) = self.dbs.get(1).and_then(|x| x.bt.as_ref()) {
                    n = n.wrapping_mul(i64::from(bt.page_size()));
                }
                n = n.wrapping_add(self.n_spill as i64);
                if reset {
                    self.n_spill = 0;
                }
                (n, 0)
            }
            d::DEFERRED_FKS => (
                i64::from(self.n_deferred_imm_cons > 0 || self.n_deferred_cons > 0),
                0,
            ),
            _ => return Err(crate::error::ErrorCode::ERROR),
        })
    }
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
