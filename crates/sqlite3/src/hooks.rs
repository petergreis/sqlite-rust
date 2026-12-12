//! The connection's callbacks: the busy handler and timeout, the commit,
//! rollback and update hooks and the progress handler.
//!
//! Port of `main.c`'s `sqlite3_busy_handler`, `sqlite3_busy_timeout`
//! (with `sqliteDefaultBusyCallback` and `sqlite3InvokeBusyHandler`),
//! `sqlite3_commit_hook`, `sqlite3_rollback_hook`, `sqlite3_update_hook`
//! and `sqlite3_progress_handler`.  Where C passes a `void*` argument, the
//! Rust callbacks are closures that capture what they need; setting a hook
//! returns the one it replaces (C returns its argument).
//!
//! The callbacks do not get the connection: as in C, they must not use it
//! (C says the results are undefined; Rust's borrows rule it out).

use std::sync::{Arc, Mutex};

use crate::connection::Connection;
use crate::os::Vfs;

/// `SQLITE_DELETE`, the update hook's code for a deleted row.
pub const DELETE: i32 = 9;
/// `SQLITE_INSERT`
pub const INSERT: i32 = 18;
/// `SQLITE_UPDATE`
pub const UPDATE: i32 = 23;

/// `sqlite3_busy_handler`'s callback: given how many times the lock was
/// found busy so far, whether to try again.
pub type BusyFn = dyn FnMut(i32) -> bool + Send;
/// `sqlite3_commit_hook`'s callback: `true` turns the commit into a
/// rollback (`SQLITE_CONSTRAINT_COMMITHOOK`).
pub type CommitFn = dyn FnMut() -> bool + Send;
/// `sqlite3_rollback_hook`'s callback.
pub type RollbackFn = dyn FnMut() + Send;
/// `sqlite3_update_hook`'s callback: the change ([`INSERT`], [`UPDATE`]
/// or [`DELETE`]), the database's and the table's names, and the rowid.
pub type UpdateFn = dyn FnMut(i32, &str, &str, i64) + Send;
/// `sqlite3_progress_handler`'s callback: `true` interrupts the statement.
pub type ProgressFn = dyn FnMut() -> bool + Send;

/// A callback held by the connection.
pub struct Hook<T: ?Sized>(pub Box<T>);

impl<T: ?Sized> std::fmt::Debug for Hook<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Hook")
    }
}

/// What the connection does when a lock is busy (`db->busyHandler`).
#[derive(Default)]
enum BusyKind {
    /// No handler: `SQLITE_BUSY` at once.
    #[default]
    None,
    /// `sqliteDefaultBusyCallback`: sleep, up to this many milliseconds in
    /// all.
    Timeout(i32),
    /// The application's handler.
    User(Box<BusyFn>),
}

/// The connection's busy handler, shared with its b-trees (C's
/// `BusyHandler`).
#[derive(Default)]
pub struct BusyState {
    kind: BusyKind,
    /// `nBusy`: the calls so far for this lock, or -1 once the handler
    /// gave up.
    n_busy: i32,
}

impl std::fmt::Debug for BusyState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BusyState")
            .field("n_busy", &self.n_busy)
            .finish()
    }
}

/// The delays of `sqliteDefaultBusyCallback`, in milliseconds.
const DELAYS: [i32; 12] = [1, 2, 5, 10, 15, 20, 25, 25, 25, 50, 50, 100];
/// Their running totals.
const TOTALS: [i32; 12] = [0, 1, 3, 8, 18, 33, 53, 78, 103, 128, 178, 228];

/// `sqliteDefaultBusyCallback`: how long to sleep before try `count`
/// (milliseconds), or `None` once `tmout` is used up.
pub fn default_busy_delay(count: i32, tmout: i32) -> Option<i32> {
    let n = DELAYS.len() as i32;
    let (mut delay, prior) = if count < n {
        (DELAYS[count as usize], TOTALS[count as usize])
    } else {
        let d = DELAYS[DELAYS.len() - 1];
        (d, TOTALS[TOTALS.len() - 1] + d * (count - (n - 1)))
    };
    if prior + delay > tmout {
        delay = tmout - prior;
        if delay <= 0 {
            return None;
        }
    }
    Some(delay)
}

impl BusyState {
    /// `sqlite3InvokeBusyHandler`
    fn invoke(&mut self, vfs: &Arc<dyn Vfs>) -> bool {
        if self.n_busy < 0 {
            return false;
        }
        let rc = match &mut self.kind {
            BusyKind::None => return false,
            BusyKind::Timeout(ms) => match default_busy_delay(self.n_busy, *ms) {
                Some(d) => {
                    vfs.sleep(d * 1000);
                    true
                }
                None => false,
            },
            BusyKind::User(f) => f(self.n_busy),
        };
        if rc {
            self.n_busy += 1;
        } else {
            self.n_busy = -1;
        }
        rc
    }
}

/// The connection's busy state, shared.
pub type SharedBusy = Arc<Mutex<BusyState>>;

fn lock(b: &SharedBusy) -> std::sync::MutexGuard<'_, BusyState> {
    b.lock().unwrap_or_else(|e| e.into_inner())
}

impl Connection {
    /// The busy handler a b-tree of this connection calls
    /// (`btreeInvokeBusyHandler`).
    pub fn btree_busy_handler(&self) -> crate::btree::SharedBusyHandler {
        let b = self.busy.clone();
        let vfs = self.vfs.clone();
        Arc::new(Mutex::new(move || lock(&b).invoke(&vfs)))
    }

    /// `db->busyHandler.nBusy = 0`: a new lock is being waited for.
    pub fn reset_busy_count(&mut self) {
        lock(&self.busy).n_busy = 0;
    }

    /// `sqlite3_busy_handler`: call `f` when a lock is busy (`None`: fail
    /// with `SQLITE_BUSY` at once).  Clears any busy timeout.
    pub fn busy_handler(&mut self, f: Option<Box<BusyFn>>) {
        let mut b = lock(&self.busy);
        b.kind = f.map_or(BusyKind::None, BusyKind::User);
        b.n_busy = 0;
        drop(b);
        self.busy_timeout = 0;
    }

    /// `sqlite3_busy_timeout`: wait up to `ms` milliseconds for a busy
    /// lock, sleeping in C's steps (0 or less: no waiting).
    pub fn set_busy_timeout(&mut self, ms: i32) {
        if ms > 0 {
            let mut b = lock(&self.busy);
            b.kind = BusyKind::Timeout(ms);
            b.n_busy = 0;
            drop(b);
            self.busy_timeout = ms;
        } else {
            self.busy_handler(None);
        }
    }

    /// `sqlite3_commit_hook`: call `f` before each commit; returns the hook
    /// it replaces.
    pub fn commit_hook(&mut self, f: Option<Box<CommitFn>>) -> Option<Box<CommitFn>> {
        std::mem::replace(&mut self.commit_cb, f.map(Hook)).map(|h| h.0)
    }

    /// `sqlite3_rollback_hook`: call `f` after each rollback; returns the
    /// hook it replaces.
    pub fn rollback_hook(&mut self, f: Option<Box<RollbackFn>>) -> Option<Box<RollbackFn>> {
        std::mem::replace(&mut self.rollback_cb, f.map(Hook)).map(|h| h.0)
    }

    /// `sqlite3_update_hook`: call `f` for each row a statement inserts,
    /// updates or deletes in a rowid table; returns the hook it replaces.
    pub fn update_hook(&mut self, f: Option<Box<UpdateFn>>) -> Option<Box<UpdateFn>> {
        std::mem::replace(&mut self.update_cb, f.map(Hook)).map(|h| h.0)
    }

    /// `sqlite3_progress_handler`: call `f` about every `n_ops` virtual
    /// machine instructions (`n_ops` 0 or less removes it).
    pub fn progress_handler(&mut self, n_ops: i32, f: Option<Box<ProgressFn>>) {
        if n_ops > 0 {
            self.progress_cb = f.map(Hook);
            self.n_progress_ops = if self.progress_cb.is_some() {
                n_ops as u32
            } else {
                0
            };
        } else {
            self.progress_cb = None;
            self.n_progress_ops = 0;
        }
    }

    /// Call the progress handler (`xProgress`): whether it asks to stop.
    pub(crate) fn call_progress(&mut self) -> bool {
        match self.progress_cb.as_mut() {
            Some(h) => (h.0)(),
            None => false,
        }
    }

    /// Call the commit hook: whether it turns the commit into a rollback.
    pub(crate) fn call_commit_hook(&mut self) -> bool {
        match self.commit_cb.as_mut() {
            Some(h) => (h.0)(),
            None => false,
        }
    }

    /// Call the update hook for `rowid` of `table` in database `i_db`.
    pub(crate) fn call_update_hook(&mut self, op: i32, i_db: usize, table: &str, rowid: i64) {
        if let Some(h) = self.update_cb.as_mut() {
            let z_db = self.dbs.get(i_db).map_or("", |d| d.name.as_str());
            (h.0)(op, z_db, table, rowid);
        }
    }
}
