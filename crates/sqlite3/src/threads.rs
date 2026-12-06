//! Worker threads.
//!
//! Port of `threads.c`.  The sorter (`vdbesort.c`) uses up to
//! [`MAX_WORKER_THREADS`] helper threads to sort large data sets in
//! parallel.  A task may also run synchronously in the calling thread:
//! when the threading mode has no core mutexes, when creating a thread
//! fails, or when the test hook `sqlite3FaultSim(200)` asks for
//! deterministic single-threaded runs.

use crate::malloc::fault_sim;
use crate::mutex::core_mutex;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

/// `SQLITE_MAX_WORKER_THREADS`: the compile-time upper bound.
pub const MAX_WORKER_THREADS: usize = 8;
/// `SQLITE_DEFAULT_WORKER_THREADS`
pub const DEFAULT_WORKER_THREADS: usize = 0;

/// A task started by [`spawn`] (`SQLiteThread`).
#[derive(Debug)]
pub struct SqliteThread<T> {
    inner: Inner<T>,
}

#[derive(Debug)]
enum Inner<T> {
    /// The task already ran in the calling thread.
    Done(T),
    Running(JoinHandle<T>),
}

/// The worker thread panicked (`SQLITE_ERROR` from `sqlite3ThreadJoin`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThreadFailed;

impl std::fmt::Display for ThreadFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("worker thread failed")
    }
}

impl std::error::Error for ThreadFailed {}

/// `sqlite3ThreadCreate`: run `task` on a new thread, or right away in this
/// thread if threads are unavailable (see the module docs).
pub fn spawn<T, F>(task: F) -> SqliteThread<T>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    if !core_mutex() || fault_sim(200) != 0 {
        return SqliteThread {
            inner: Inner::Done(task()),
        };
    }
    // Keep the task reachable from here so it can still run inline if the
    // thread cannot be created.
    let slot = Arc::new(Mutex::new(Some(task)));
    let theirs = Arc::clone(&slot);
    let spawned = std::thread::Builder::new()
        .name("sqlite-worker".into())
        .spawn(move || {
            let task = theirs
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take()
                .expect("task taken once");
            task()
        });
    match spawned {
        Ok(h) => SqliteThread {
            inner: Inner::Running(h),
        },
        Err(_) => {
            let task = slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take()
                .expect("thread never started");
            SqliteThread {
                inner: Inner::Done(task()),
            }
        }
    }
}

impl<T> SqliteThread<T> {
    /// `sqlite3ThreadJoin`: wait for the task and return its result.
    pub fn join(self) -> Result<T, ThreadFailed> {
        match self.inner {
            Inner::Done(v) => Ok(v),
            Inner::Running(h) => h.join().map_err(|_| ThreadFailed),
        }
    }

    /// True if the task ran synchronously in the creating thread.
    pub fn ran_inline(&self) -> bool {
        matches!(self.inner, Inner::Done(_))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runs_and_joins() {
        let t = spawn(|| (1..=10).sum::<i32>());
        assert_eq!(t.join(), Ok(55));
        let t = spawn(|| -> i32 { panic!("boom") });
        assert_eq!(t.join(), Err(ThreadFailed));
    }
}
