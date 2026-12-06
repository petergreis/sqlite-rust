//! Memory accounting, heap limits and out-of-memory simulation.
//!
//! Port of `malloc.c`, the default allocator's size rules from `mem1.c`,
//! the benign-failure hooks of `fault.c` and the fault injector of
//! `test_malloc.c`.
//!
//! In C every allocation goes through `sqlite3Malloc`, which keeps the
//! `sqlite3_memory_used()` total, enforces the soft and hard heap limits
//! and can fail with `SQLITE_NOMEM`.  Rust code allocates through the
//! global allocator, and a library cannot replace that.  So this module
//! provides an *accounting* layer instead: SQLite's large or long-lived
//! buffers (page cache, journal and sorter buffers, ...) are [`MemBuf`]s,
//! which charge their size against the same counters, obey the same limits
//! and can fail the same way.  Small, short-lived Rust allocations are not
//! counted.
//!
//! Consequences, by design:
//!
//! * `sqlite3_memory_used()` reports the accounted buffers, not every byte.
//!   Tests that check exact C numbers have to be adapted.
//! * Lookaside (per-connection slot allocator, `sqlite3DbMallocRaw` fast
//!   path) is not ported: Rust's allocator makes it unnecessary, and its
//!   statistics depend on the exact allocation sequence of the C engine.
//!   `SQLITE_DBSTATUS_LOOKASIDE_*` will report zero.
//! * Out-of-memory can still happen where SQLite expects it: through the
//!   hard heap limit (`PRAGMA hard_heap_limit`), the allocation-size limit,
//!   and the fault injector used by the malloc-failure tests.
//!
//! The fault injector is per thread (C's is global), so tests running in
//! parallel do not interfere with each other.

use crate::status::{self, StatusOp};
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

/// `SQLITE_MAX_ALLOCATION_SIZE`: requests larger than this fail.
pub const MAX_ALLOCATION_SIZE: u64 = 2_147_483_391;

/// `SQLITE_MAX_MEMORY`: default hard heap limit (0 means none).
pub const DEFAULT_HARD_LIMIT: i64 = 0;

/// The allocation failed (`SQLITE_NOMEM`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NoMem;

impl std::fmt::Display for NoMem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("out of memory")
    }
}

impl std::error::Error for NoMem {}

/// A hook taking and returning a C `int` (release-memory and fault-sim
/// callbacks).
pub type IntHook = fn(i32) -> i32;

/// `ROUND8`, which is also `xRoundup` and `xSize` of the default allocator
/// (`mem1.c` built without `malloc_usable_size`).
#[inline]
pub fn roundup(n: u64) -> u64 {
    (n + 7) & !7
}

/// `mem0`: the limits.
#[derive(Debug)]
struct Mem0 {
    /// `alarmThreshold`: the soft heap limit (0: none).
    alarm_threshold: i64,
    /// `hardLimit` (0: none).
    hard_limit: i64,
}

static MEM0: Mutex<Mem0> = Mutex::new(Mem0 {
    alarm_threshold: DEFAULT_HARD_LIMIT,
    hard_limit: DEFAULT_HARD_LIMIT,
});
static NEARLY_FULL: AtomicBool = AtomicBool::new(false);
/// `sqlite3GlobalConfig.bMemstat` (`SQLITE_CONFIG_MEMSTATUS`), on by
/// default (`SQLITE_DEFAULT_MEMSTATUS`).
static MEMSTAT: AtomicBool = AtomicBool::new(true);
/// What `sqlite3_release_memory()` calls; the page cache registers itself
/// when built with memory management.
static RELEASER: Mutex<Option<IntHook>> = Mutex::new(None);

fn mem0() -> std::sync::MutexGuard<'static, Mem0> {
    MEM0.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// `sqlite3_release_memory`: try to free `n` bytes of cache.  Without
/// `SQLITE_ENABLE_MEMORY_MANAGEMENT` (the default) this does nothing and
/// returns 0.
pub fn release_memory(n: i32) -> i32 {
    let f = *RELEASER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    f.map_or(0, |f| f(n))
}

/// Install the function behind [`release_memory`] (the page cache does
/// this when memory management is enabled).
pub fn set_releaser(f: Option<IntHook>) {
    *RELEASER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = f;
}

/// `SQLITE_CONFIG_MEMSTATUS`: turn accounting (and so the heap limits) on
/// or off.
pub fn set_memstat(on: bool) {
    MEMSTAT.store(on, Ordering::SeqCst);
}

/// Is accounting on?
pub fn memstat() -> bool {
    MEMSTAT.load(Ordering::SeqCst)
}

/// `sqlite3_soft_heap_limit64`: set the soft heap limit; returns the old
/// one.  A negative `n` only queries.  With a hard limit set, the soft
/// limit cannot be disabled or raised above it.
pub fn soft_heap_limit64(n: i64) -> i64 {
    let mut m = mem0();
    let prior = m.alarm_threshold;
    if n < 0 {
        return prior;
    }
    let mut n = n;
    if m.hard_limit > 0 && (n > m.hard_limit || n == 0) {
        n = m.hard_limit;
    }
    m.alarm_threshold = n;
    let used = status::value(StatusOp::MemoryUsed);
    NEARLY_FULL.store(n > 0 && n <= used, Ordering::SeqCst);
    drop(m);
    let excess = memory_used() - n;
    if excess > 0 {
        release_memory((excess & 0x7fff_ffff) as i32);
    }
    prior
}

/// `sqlite3_soft_heap_limit` (deprecated form; negative means 0).
pub fn soft_heap_limit(n: i32) {
    soft_heap_limit64(i64::from(n.max(0)));
}

/// `sqlite3_hard_heap_limit64`: set the hard heap limit; returns the old
/// one.  A negative `n` only queries.  Setting it also lowers (or enables)
/// the soft limit to match.
pub fn hard_heap_limit64(n: i64) -> i64 {
    let mut m = mem0();
    let prior = m.hard_limit;
    if n >= 0 {
        m.hard_limit = n;
        if n < m.alarm_threshold || m.alarm_threshold == 0 {
            m.alarm_threshold = n;
        }
    }
    prior
}

/// `sqlite3HeapNearlyFull`: is usage close to the soft limit?
pub fn heap_nearly_full() -> bool {
    NEARLY_FULL.load(Ordering::SeqCst)
}

/// `sqlite3_memory_used`
pub fn memory_used() -> i64 {
    status::status64(StatusOp::MemoryUsed, false).0
}

/// `sqlite3_memory_highwater`
pub fn memory_highwater(reset: bool) -> i64 {
    status::status64(StatusOp::MemoryUsed, reset).1
}

/// `sqlite3MallocEnd` / restart: reset the limits to their defaults.
pub fn reset_limits() {
    let mut m = mem0();
    m.alarm_threshold = DEFAULT_HARD_LIMIT;
    m.hard_limit = DEFAULT_HARD_LIMIT;
    NEARLY_FULL.store(false, Ordering::SeqCst);
}

/// The limit checks of `mallocWithAlarm` (and of `sqlite3Realloc` when
/// `is_realloc`) for `n_full` more bytes, then the fault injector, then
/// the counters.  As in C, the allocator mutex is held throughout, except
/// around the call to [`release_memory`].  Returns false if the allocation
/// must fail.
fn account(n_full: i64, is_realloc: bool, count: bool) -> bool {
    let mut m = mem0();
    if is_realloc || m.alarm_threshold > 0 {
        let used = status::value(StatusOp::MemoryUsed);
        if used >= m.alarm_threshold - n_full {
            if !is_realloc {
                NEARLY_FULL.store(true, Ordering::SeqCst);
            }
            // sqlite3MallocAlarm: release cache with the mutex dropped.
            if m.alarm_threshold > 0 {
                drop(m);
                release_memory(n_full as i32);
                m = mem0();
            }
            if m.hard_limit > 0 {
                // malloc re-reads the usage; realloc uses the earlier value.
                let used = if is_realloc {
                    used
                } else {
                    status::value(StatusOp::MemoryUsed)
                };
                if used >= m.hard_limit - n_full {
                    return false;
                }
            }
        } else if !is_realloc {
            NEARLY_FULL.store(false, Ordering::SeqCst);
        }
    }
    if faultsim_step() {
        return false;
    }
    status::up(StatusOp::MemoryUsed, n_full);
    if count {
        status::up(StatusOp::MallocCount, 1);
    }
    drop(m);
    true
}

/// An accounted allocation (C: a block returned by `sqlite3Malloc`).
/// Dropping it gives the bytes back, like `sqlite3_free`.
#[derive(Debug)]
pub struct Charge {
    /// `sqlite3MallocSize`: the rounded size.
    size: i64,
    /// Whether the size was added to the counters (accounting was on).
    counted: bool,
}

impl Charge {
    /// `sqlite3Malloc(n)`: charge for `n` bytes.  Fails for 0 bytes, for
    /// more than [`MAX_ALLOCATION_SIZE`], when the hard heap limit would be
    /// exceeded, or when the fault injector says so.
    pub fn new(n: u64) -> Result<Charge, NoMem> {
        if n == 0 || n > MAX_ALLOCATION_SIZE {
            return Err(NoMem);
        }
        let n_full = roundup(n) as i64;
        if !memstat() {
            return if faultsim_step() {
                Err(NoMem)
            } else {
                Ok(Charge {
                    size: n_full,
                    counted: false,
                })
            };
        }
        status::highwater(StatusOp::MallocSize, n as i64);
        if !account(n_full, false, true) {
            return Err(NoMem);
        }
        Ok(Charge {
            size: n_full,
            counted: true,
        })
    }

    /// `sqlite3MallocSize`: the rounded size of the allocation.
    pub fn size(&self) -> i64 {
        self.size
    }

    /// `sqlite3Realloc` to `n` bytes.  On failure the charge is unchanged.
    /// (Resizing to 0 frees in C; here drop the `Charge` instead.)
    pub fn resize(&mut self, n: u64) -> Result<(), NoMem> {
        if n == 0 || n > MAX_ALLOCATION_SIZE {
            return Err(NoMem);
        }
        let n_new = roundup(n) as i64;
        if n_new == self.size {
            return Ok(()); // C keeps the same block without calling xRealloc
        }
        if !self.counted {
            if faultsim_step() {
                return Err(NoMem);
            }
            self.size = n_new;
            return Ok(());
        }
        status::highwater(StatusOp::MallocSize, n as i64);
        let n_diff = n_new - self.size;
        if n_diff > 0 {
            if !account(n_diff, true, false) {
                return Err(NoMem);
            }
        } else {
            if faultsim_step() {
                return Err(NoMem);
            }
            status::down(StatusOp::MemoryUsed, -n_diff);
        }
        self.size = n_new;
        Ok(())
    }
}

impl Drop for Charge {
    fn drop(&mut self) {
        if self.counted {
            status::down(StatusOp::MemoryUsed, self.size);
            status::down(StatusOp::MallocCount, 1);
        }
    }
}

/// A zero-filled byte buffer whose size counts toward `sqlite3_memory_used`
/// and the heap limits (`sqlite3MallocZero` + `sqlite3_free`).
#[derive(Debug)]
pub struct MemBuf {
    data: Vec<u8>,
    charge: Charge,
}

impl MemBuf {
    /// A zeroed buffer of `n` bytes (`sqlite3MallocZero`).
    pub fn zeroed(n: usize) -> Result<MemBuf, NoMem> {
        let charge = Charge::new(n as u64)?;
        Ok(MemBuf {
            data: vec![0; n],
            charge,
        })
    }

    /// Change the size (`sqlite3Realloc`); new bytes are zero.  On failure
    /// the buffer is unchanged.
    pub fn resize(&mut self, n: usize) -> Result<(), NoMem> {
        self.charge.resize(n as u64)?;
        self.data.resize(n, 0);
        Ok(())
    }

    /// Bytes charged for this buffer (`sqlite3MallocSize`).
    pub fn charged(&self) -> i64 {
        self.charge.size()
    }
}

impl std::ops::Deref for MemBuf {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        &self.data
    }
}

impl std::ops::DerefMut for MemBuf {
    fn deref_mut(&mut self) -> &mut [u8] {
        &mut self.data
    }
}

// ---------------------------------------------------------------------------
// Out-of-memory simulation (test_malloc.c and fault.c)
// ---------------------------------------------------------------------------

/// `struct MemFault`
#[derive(Debug, Default, Clone)]
struct MemFault {
    countdown: i32,
    repeat: i32,
    n_benign: i32,
    n_fail: i32,
    n_ok_before: i32,
    n_ok_after: i32,
    enable: bool,
    benign_depth: i32,
}

thread_local! {
    static MEMFAULT: RefCell<MemFault> = RefCell::new(MemFault::default());
}

/// `faultsimStep`: should this allocation fail?
fn faultsim_step() -> bool {
    MEMFAULT.with(|m| {
        let mut m = m.borrow_mut();
        if !m.enable {
            m.n_ok_after += 1;
            return false;
        }
        if m.countdown > 0 {
            m.countdown -= 1;
            m.n_ok_before += 1;
            return false;
        }
        m.n_fail += 1;
        if m.benign_depth > 0 {
            m.n_benign += 1;
        }
        m.repeat -= 1;
        if m.repeat <= 0 {
            m.enable = false;
        }
        true
    })
}

/// `sqlite3_memdebug_fail COUNTER -repeat N`: after `countdown` more
/// successful allocations on this thread, fail the next `repeat` of them.
/// A negative `countdown` turns injection off.  Returns the number of
/// failures, and of benign failures, since the previous call.
pub fn memdebug_fail(countdown: i32, repeat: i32) -> (i32, i32) {
    MEMFAULT.with(|m| {
        let mut m = m.borrow_mut();
        let prior = (m.n_fail, m.n_benign);
        *m = MemFault {
            countdown,
            repeat,
            enable: countdown >= 0,
            ..MemFault::default()
        };
        prior
    })
}

/// `sqlite3_memdebug_pending`: successful allocations left before the next
/// injected failure, or -1 if none is scheduled.
pub fn memdebug_pending() -> i32 {
    MEMFAULT.with(|m| {
        let m = m.borrow();
        if m.enable {
            m.countdown
        } else {
            -1
        }
    })
}

/// `sqlite3BeginBenignMalloc`: failures until the matching
/// [`end_benign_malloc`] are benign (the caller copes without reporting an
/// error).
pub fn begin_benign_malloc() {
    MEMFAULT.with(|m| m.borrow_mut().benign_depth += 1);
}

/// `sqlite3EndBenignMalloc`
pub fn end_benign_malloc() {
    MEMFAULT.with(|m| m.borrow_mut().benign_depth -= 1);
}

/// Run `f` with allocation failures counted as benign.
pub fn benign<R>(f: impl FnOnce() -> R) -> R {
    begin_benign_malloc();
    let r = f();
    end_benign_malloc();
    r
}

static FAULT_SIM: Mutex<Option<IntHook>> = Mutex::new(None);

/// `SQLITE_TESTCTRL_FAULT_INSTALL`: install the callback behind
/// [`fault_sim`].
pub fn install_fault_sim(f: Option<IntHook>) {
    *FAULT_SIM
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = f;
}

/// `sqlite3FaultSim`: ask the test callback whether to simulate fault
/// `i_test`.  Returns 0 (no fault) when none is installed.
pub fn fault_sim(i_test: i32) -> i32 {
    let f = *FAULT_SIM
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    f.map_or(0, |f| f(i_test))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn size_rules() {
        assert_eq!(roundup(1), 8);
        assert_eq!(roundup(8), 8);
        assert_eq!(roundup(13), 16);
        assert!(Charge::new(0).is_err());
        assert!(Charge::new(MAX_ALLOCATION_SIZE + 1).is_err());
    }

    #[test]
    fn fault_injection_counts_like_c() {
        memdebug_fail(2, 3);
        assert_eq!(memdebug_pending(), 2);
        assert!(Charge::new(10).is_ok());
        assert!(Charge::new(10).is_ok());
        assert_eq!(memdebug_pending(), 0);
        assert!(Charge::new(10).is_err());
        let r = benign(|| Charge::new(10));
        assert!(r.is_err());
        assert!(Charge::new(10).is_err());
        // The repeat count is used up.
        assert!(Charge::new(10).is_ok());
        assert_eq!(memdebug_pending(), -1);
        assert_eq!(memdebug_fail(-1, 1), (3, 1));
    }

    #[test]
    fn membuf_zeroed_and_resizable() {
        let mut b = MemBuf::zeroed(10).unwrap();
        assert_eq!(&b[..], &[0; 10]);
        b[3] = 7;
        b.resize(20).unwrap();
        assert_eq!(b.len(), 20);
        assert_eq!(b[3], 7);
        assert_eq!(b.charged(), 24);
    }
}
