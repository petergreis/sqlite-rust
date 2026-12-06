//! Mutexes with SQLite's semantics.
//!
//! Port of `mutex.c`, `mutex_unix.c`/`mutex_w32.c` and `mutex_noop.c`.
//! SQLite's mutex API differs from `std::sync::Mutex` in ways the rest of
//! the engine depends on, so this module provides it on top of `std`:
//!
//! * Explicit `enter`/`leave` calls (as well as an RAII guard), because the
//!   engine takes and releases some mutexes in different functions.
//! * Recursive mutexes (`SQLITE_MUTEX_RECURSIVE`), used for database
//!   connections.
//! * `held`/`notheld` checks, used in debug assertions.
//! * Twelve process-wide static mutexes (`SQLITE_MUTEX_STATIC_*`).
//! * The threading mode (`SQLITE_CONFIG_SINGLETHREAD`, `MULTITHREAD`,
//!   `SERIALIZED`).  In single-thread mode the core gets no mutexes at all
//!   (`sqlite3MutexAlloc` returns NULL) and the application API gets no-op
//!   mutexes.
//!
//! Misuse that is undefined behaviour in C is caught: re-entering a fast
//! (non-recursive) mutex from the thread that holds it, which would
//! deadlock, panics instead; so does leaving a mutex this thread does not
//! hold.

use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, ThreadId};

/// Kind of a dynamically allocated mutex.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum MutexKind {
    /// `SQLITE_MUTEX_FAST`: not recursive.
    Fast = 0,
    /// `SQLITE_MUTEX_RECURSIVE`
    Recursive = 1,
}

/// The static mutexes (`SQLITE_MUTEX_STATIC_*`).  Discriminants match C.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum StaticMutex {
    /// `SQLITE_MUTEX_STATIC_MAIN` (formerly `_MASTER`)
    Main = 2,
    /// `SQLITE_MUTEX_STATIC_MEM`: the memory allocator.
    Mem = 3,
    /// `SQLITE_MUTEX_STATIC_OPEN`: `sqlite3BtreeOpen`.
    Open = 4,
    /// `SQLITE_MUTEX_STATIC_PRNG`: `sqlite3_randomness`.
    Prng = 5,
    /// `SQLITE_MUTEX_STATIC_LRU`: the page cache LRU list.
    Lru = 6,
    /// `SQLITE_MUTEX_STATIC_PMEM`: `sqlite3PageMalloc`.
    Pmem = 7,
    /// `SQLITE_MUTEX_STATIC_APP1`
    App1 = 8,
    /// `SQLITE_MUTEX_STATIC_APP2`
    App2 = 9,
    /// `SQLITE_MUTEX_STATIC_APP3`
    App3 = 10,
    /// `SQLITE_MUTEX_STATIC_VFS1`
    Vfs1 = 11,
    /// `SQLITE_MUTEX_STATIC_VFS2`
    Vfs2 = 12,
    /// `SQLITE_MUTEX_STATIC_VFS3`
    Vfs3 = 13,
}

impl StaticMutex {
    /// Convert a C `SQLITE_MUTEX_STATIC_*` value.
    pub fn from_code(id: i32) -> Option<Self> {
        use StaticMutex::*;
        Some(match id {
            2 => Main,
            3 => Mem,
            4 => Open,
            5 => Prng,
            6 => Lru,
            7 => Pmem,
            8 => App1,
            9 => App2,
            10 => App3,
            11 => Vfs1,
            12 => Vfs2,
            13 => Vfs3,
            _ => return None,
        })
    }
}

/// The threading mode (`SQLITE_CONFIG_SINGLETHREAD` etc.).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThreadingMode {
    /// No mutexes at all; only one thread may use SQLite.
    SingleThread,
    /// Core mutexes, but each connection must be used by one thread at a
    /// time (`bCoreMutex` on, `bFullMutex` off).
    MultiThread,
    /// Everything is serialized; connections may be shared (the default,
    /// `SQLITE_THREADSAFE=1`).
    Serialized,
}

static MODE: Mutex<ThreadingMode> = Mutex::new(ThreadingMode::Serialized);

/// Set the threading mode.  As in C this must happen before SQLite is
/// initialized; mutexes allocated earlier keep their behaviour.
pub fn set_threading_mode(m: ThreadingMode) {
    *MODE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = m;
}

/// The current threading mode.
pub fn threading_mode() -> ThreadingMode {
    *MODE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// `sqlite3GlobalConfig.bCoreMutex`
pub fn core_mutex() -> bool {
    threading_mode() != ThreadingMode::SingleThread
}

/// `sqlite3GlobalConfig.bFullMutex`
pub fn full_mutex() -> bool {
    threading_mode() == ThreadingMode::Serialized
}

#[derive(Debug)]
struct Owner {
    owner: Option<ThreadId>,
    n_ref: u32,
}

/// A mutex with SQLite's API (`sqlite3_mutex`).
#[derive(Debug)]
pub struct SqliteMutex {
    recursive: bool,
    /// `mutex_noop.c`: every operation succeeds and does nothing.
    noop: bool,
    state: Mutex<Owner>,
    cv: Condvar,
}

impl SqliteMutex {
    const fn new_const(recursive: bool, noop: bool) -> Self {
        SqliteMutex {
            recursive,
            noop,
            state: Mutex::new(Owner {
                owner: None,
                n_ref: 0,
            }),
            cv: Condvar::new(),
        }
    }

    /// A new mutex of the given kind.
    pub fn new(kind: MutexKind) -> Self {
        Self::new_const(kind == MutexKind::Recursive, false)
    }

    /// A no-op mutex (`mutex_noop.c`).
    pub fn noop() -> Self {
        Self::new_const(false, true)
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, Owner> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// `sqlite3_mutex_enter`: wait for and take the mutex.
    ///
    /// # Panics
    /// If this is a fast mutex already held by this thread (a deadlock in
    /// C).
    pub fn enter(&self) {
        if self.noop {
            return;
        }
        let me = thread::current().id();
        let mut st = self.lock_state();
        loop {
            match st.owner {
                None => {
                    st.owner = Some(me);
                    st.n_ref = 1;
                    return;
                }
                Some(o) if o == me => {
                    assert!(
                        self.recursive,
                        "non-recursive SQLite mutex entered twice by the same thread"
                    );
                    st.n_ref += 1;
                    return;
                }
                Some(_) => {
                    st = self
                        .cv
                        .wait(st)
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                }
            }
        }
    }

    /// `sqlite3_mutex_try`: take the mutex if that can be done without
    /// waiting.  Returns false (`SQLITE_BUSY`) otherwise; a fast mutex held
    /// by this thread is busy too.
    pub fn try_enter(&self) -> bool {
        if self.noop {
            return true;
        }
        let me = thread::current().id();
        let mut st = self.lock_state();
        match st.owner {
            None => {
                st.owner = Some(me);
                st.n_ref = 1;
                true
            }
            Some(o) if o == me && self.recursive => {
                st.n_ref += 1;
                true
            }
            Some(_) => false,
        }
    }

    /// `sqlite3_mutex_leave`: release one level of ownership.
    ///
    /// # Panics
    /// If this thread does not hold the mutex.
    pub fn leave(&self) {
        if self.noop {
            return;
        }
        let me = thread::current().id();
        let mut st = self.lock_state();
        assert_eq!(
            st.owner,
            Some(me),
            "SQLite mutex left by a thread that does not hold it"
        );
        st.n_ref -= 1;
        if st.n_ref == 0 {
            st.owner = None;
            drop(st);
            self.cv.notify_one();
        }
    }

    /// `sqlite3_mutex_held`: does this thread hold the mutex?  Always true
    /// for a no-op mutex.
    pub fn held(&self) -> bool {
        self.noop || self.lock_state().owner == Some(thread::current().id())
    }

    /// `sqlite3_mutex_notheld`: is the mutex not held by this thread?
    /// Always true for a no-op mutex.
    pub fn notheld(&self) -> bool {
        self.noop || self.lock_state().owner != Some(thread::current().id())
    }

    /// Enter the mutex and leave it when the guard is dropped.
    pub fn lock(&self) -> SqliteMutexGuard<'_> {
        self.enter();
        SqliteMutexGuard { m: self }
    }

    /// True for a recursive mutex.
    pub fn is_recursive(&self) -> bool {
        self.recursive
    }
}

/// Leaves a [`SqliteMutex`] when dropped.
#[derive(Debug)]
pub struct SqliteMutexGuard<'a> {
    m: &'a SqliteMutex,
}

impl Drop for SqliteMutexGuard<'_> {
    fn drop(&mut self) {
        self.m.leave();
    }
}

/// The static mutexes, indexed by `StaticMutex as usize - 2`.  Like the
/// pthreads implementation's statics, they are not recursive.
static STATICS: [SqliteMutex; 12] = [
    SqliteMutex::new_const(false, false),
    SqliteMutex::new_const(false, false),
    SqliteMutex::new_const(false, false),
    SqliteMutex::new_const(false, false),
    SqliteMutex::new_const(false, false),
    SqliteMutex::new_const(false, false),
    SqliteMutex::new_const(false, false),
    SqliteMutex::new_const(false, false),
    SqliteMutex::new_const(false, false),
    SqliteMutex::new_const(false, false),
    SqliteMutex::new_const(false, false),
    SqliteMutex::new_const(false, false),
];
static NOOP_STATIC: SqliteMutex = SqliteMutex::new_const(false, true);

/// `sqlite3MutexAlloc` for a static mutex: `None` in single-thread mode.
pub fn static_mutex(id: StaticMutex) -> Option<&'static SqliteMutex> {
    core_mutex().then(|| &STATICS[id as usize - 2])
}

/// `sqlite3MutexAlloc` for a dynamic mutex: `None` in single-thread mode.
pub fn alloc(kind: MutexKind) -> Option<Arc<SqliteMutex>> {
    core_mutex().then(|| Arc::new(SqliteMutex::new(kind)))
}

/// `sqlite3_mutex_alloc` (the application API): never fails; in
/// single-thread mode the mutex is a no-op.
pub fn api_alloc(kind: MutexKind) -> Arc<SqliteMutex> {
    Arc::new(if core_mutex() {
        SqliteMutex::new(kind)
    } else {
        SqliteMutex::noop()
    })
}

/// `sqlite3_mutex_alloc` for a static mutex (the application API).
pub fn api_static(id: StaticMutex) -> &'static SqliteMutex {
    if core_mutex() {
        &STATICS[id as usize - 2]
    } else {
        &NOOP_STATIC
    }
}

/// `sqlite3_mutex_enter` on a possibly-NULL mutex: NULL is a no-op.
pub fn enter(m: Option<&SqliteMutex>) {
    if let Some(m) = m {
        m.enter();
    }
}

/// `sqlite3_mutex_leave` on a possibly-NULL mutex.
pub fn leave(m: Option<&SqliteMutex>) {
    if let Some(m) = m {
        m.leave();
    }
}

/// `sqlite3_mutex_held` on a possibly-NULL mutex: true for NULL.
pub fn held(m: Option<&SqliteMutex>) -> bool {
    m.map_or(true, SqliteMutex::held)
}

/// `sqlite3_mutex_notheld` on a possibly-NULL mutex: true for NULL.
pub fn notheld(m: Option<&SqliteMutex>) -> bool {
    m.map_or(true, SqliteMutex::notheld)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recursive_and_fast() {
        let r = SqliteMutex::new(MutexKind::Recursive);
        r.enter();
        r.enter();
        assert!(r.try_enter());
        assert!(r.held());
        r.leave();
        r.leave();
        r.leave();
        assert!(r.notheld());

        let f = SqliteMutex::new(MutexKind::Fast);
        f.enter();
        assert!(!f.try_enter(), "a fast mutex is busy even for its owner");
        f.leave();
        assert!(f.try_enter());
        f.leave();
    }

    #[test]
    #[should_panic(expected = "entered twice")]
    fn fast_reentry_panics_instead_of_deadlocking() {
        let f = SqliteMutex::new(MutexKind::Fast);
        f.enter();
        f.enter();
    }

    #[test]
    fn excludes_other_threads() {
        let m = Arc::new(SqliteMutex::new(MutexKind::Recursive));
        let counter = Arc::new(Mutex::new(0u64));
        let handles: Vec<_> = (0..4)
            .map(|_| {
                let (m, c) = (Arc::clone(&m), Arc::clone(&counter));
                thread::spawn(move || {
                    for _ in 0..1000 {
                        let _g = m.lock();
                        assert!(
                            !m.try_enter() || {
                                m.leave();
                                true
                            }
                        );
                        let v = *c.lock().unwrap();
                        *c.lock().unwrap() = v + 1;
                    }
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
        assert_eq!(*counter.lock().unwrap(), 4000);
    }

    #[test]
    fn null_and_noop_mutexes() {
        enter(None);
        leave(None);
        assert!(held(None) && notheld(None));
        let n = SqliteMutex::noop();
        n.enter();
        n.enter();
        assert!(n.held() && n.notheld());
        n.leave();
    }

    #[test]
    fn statics_are_shared() {
        let a = api_static(StaticMutex::App1) as *const _;
        let b = api_static(StaticMutex::App1) as *const _;
        assert_eq!(a, b);
        assert_ne!(a, api_static(StaticMutex::App2) as *const _);
        assert_eq!(StaticMutex::from_code(13), Some(StaticMutex::Vfs3));
    }
}
