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
use crate::error::ErrorCode;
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
/// `sqlite3_commit_hook`'s callback, given the connection (which it may
/// read, as C's may through its own pointer): `true` turns the commit
/// into a rollback (`SQLITE_CONSTRAINT_COMMITHOOK`).
pub type CommitFn = dyn FnMut(&mut Connection) -> bool + Send;
/// `sqlite3_rollback_hook`'s callback, given the connection.
pub type RollbackFn = dyn FnMut(&mut Connection) + Send;
/// `sqlite3_update_hook`'s callback: the connection, the change
/// ([`INSERT`], [`UPDATE`] or [`DELETE`]), the database's and the table's
/// names, and the rowid.
pub type UpdateFn = dyn FnMut(&mut Connection, i32, &str, &str, i64) + Send;
/// `sqlite3_progress_handler`'s callback, given the connection: `true`
/// interrupts the statement.
pub type ProgressFn = dyn FnMut(&mut Connection) -> bool + Send;
/// `sqlite3_wal_hook`'s callback: called after a transaction commits in
/// WAL mode with the connection, the database's name and the frames in
/// its log; an error code other than `SQLITE_OK` fails the statement.
pub type WalFn = dyn FnMut(&mut Connection, &str, i32) -> ErrorCode + Send;

/// `SQLITE_CHECKPOINT_NOOP`
pub const CHECKPOINT_NOOP: i32 = -1;
/// `SQLITE_CHECKPOINT_PASSIVE`
pub const CHECKPOINT_PASSIVE: i32 = 0;
/// `SQLITE_CHECKPOINT_TRUNCATE`
pub const CHECKPOINT_TRUNCATE: i32 = 3;
/// `SQLITE_MAX_DB`: "every database" to [`Connection::checkpoint`].
pub const MAX_DB: usize = 12;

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
        self.hook_gen += 1;
        std::mem::replace(&mut self.commit_cb, f.map(Hook)).map(|h| h.0)
    }

    /// `sqlite3_rollback_hook`: call `f` after each rollback; returns the
    /// hook it replaces.
    pub fn rollback_hook(&mut self, f: Option<Box<RollbackFn>>) -> Option<Box<RollbackFn>> {
        self.hook_gen += 1;
        std::mem::replace(&mut self.rollback_cb, f.map(Hook)).map(|h| h.0)
    }

    /// `sqlite3_update_hook`: call `f` for each row a statement inserts,
    /// updates or deletes in a rowid table; returns the hook it replaces.
    pub fn update_hook(&mut self, f: Option<Box<UpdateFn>>) -> Option<Box<UpdateFn>> {
        self.hook_gen += 1;
        std::mem::replace(&mut self.update_cb, f.map(Hook)).map(|h| h.0)
    }

    /// `sqlite3_progress_handler`: call `f` about every `n_ops` virtual
    /// machine instructions (`n_ops` 0 or less removes it).
    pub fn progress_handler(&mut self, n_ops: i32, f: Option<Box<ProgressFn>>) {
        self.hook_gen += 1;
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
        // (The hook is taken out while it runs, so it can have the
        // connection; it goes back unless it was replaced meanwhile.)
        let before = self.hook_gen;
        let Some(mut h) = self.progress_cb.take() else {
            return false;
        };
        let r = (h.0)(self);
        if self.hook_gen == before {
            self.progress_cb = Some(h);
        }
        r
    }

    /// Call the commit hook: whether it turns the commit into a rollback.
    pub(crate) fn call_commit_hook(&mut self) -> bool {
        let before = self.hook_gen;
        let Some(mut h) = self.commit_cb.take() else {
            return false;
        };
        let r = (h.0)(self);
        if self.hook_gen == before {
            self.commit_cb = Some(h);
        }
        r
    }

    /// Call the rollback hook.
    pub(crate) fn call_rollback_hook(&mut self) {
        let before = self.hook_gen;
        if let Some(mut h) = self.rollback_cb.take() {
            (h.0)(self);
            if self.hook_gen == before {
                self.rollback_cb = Some(h);
            }
        }
    }

    /// Call the update hook for `rowid` of `table` in database `i_db`.
    pub(crate) fn call_update_hook(&mut self, op: i32, i_db: usize, table: &str, rowid: i64) {
        let before = self.hook_gen;
        if let Some(mut h) = self.update_cb.take() {
            let z_db = self.dbs.get(i_db).map_or(String::new(), |d| d.name.clone());
            (h.0)(self, op, &z_db, table, rowid);
            if self.hook_gen == before {
                self.update_cb = Some(h);
            }
        }
    }

    /// `sqlite3_wal_hook`: call `f` after each commit in WAL mode; returns
    /// the hook it replaces.  Replaces the automatic checkpoint too.
    pub fn wal_hook(&mut self, f: Option<Box<WalFn>>) -> Option<Box<WalFn>> {
        self.wal_autocheckpoint = 0;
        std::mem::replace(&mut self.wal_cb, f.map(Hook)).map(|h| h.0)
    }

    /// `sqlite3_wal_autocheckpoint`: checkpoint a database once its log
    /// has `n_frame` frames after a commit (`sqlite3WalDefaultHook`); 0 or
    /// less turns that off.
    pub fn wal_autocheckpoint(&mut self, n_frame: i32) {
        self.wal_cb = None;
        self.wal_autocheckpoint = n_frame.max(0);
    }

    /// `doWalCallbacks`: after a statement commits, the WAL hook for each
    /// database whose log grew.
    pub(crate) fn do_wal_callbacks(&mut self) -> ErrorCode {
        let mut rc = ErrorCode::OK;
        for i in 0..self.dbs.len() {
            let n = match self.dbs[i].bt.as_mut() {
                Some(bt) => bt.pager_mut().wal_callback(),
                None => continue,
            };
            if n <= 0 || rc != ErrorCode::OK {
                continue;
            }
            let name = self.dbs[i].name.clone();
            if let Some(mut h) = self.wal_cb.take() {
                rc = (h.0)(self, &name, n);
                // (Unless the hook set another one meanwhile.)
                if self.wal_cb.is_none() && self.wal_autocheckpoint == 0 {
                    self.wal_cb = Some(h);
                }
            } else if self.wal_autocheckpoint > 0 && n >= self.wal_autocheckpoint {
                // sqlite3WalDefaultHook
                let _ = self.wal_checkpoint_v2(Some(&name), CHECKPOINT_PASSIVE);
            }
        }
        rc
    }

    /// `sqlite3Checkpoint`: checkpoint database `i_db`, or every one
    /// ([`MAX_DB`]).  Returns the outcome (`SQLITE_BUSY` if one could not
    /// finish), and the frames in the first one's log and checkpointed.
    pub fn checkpoint(&mut self, i_db: usize, mode: i32) -> (Result<(), ErrorCode>, i32, i32) {
        let (mut n_log, mut n_ckpt) = (-1, -1);
        let mut busy = false;
        let mut first = true;
        for i in 0..self.dbs.len() {
            if i != i_db && i_db != MAX_DB {
                continue;
            }
            self.sync_btree_config(i);
            if let Some(bt) = self.dbs[i].bt.as_mut() {
                let (r, l, c) = bt.checkpoint(mode);
                if first {
                    n_log = l;
                    n_ckpt = c;
                }
                match r {
                    Err(ErrorCode::BUSY) => busy = true,
                    Err(e) => return (Err(e), n_log, n_ckpt),
                    Ok(()) => {}
                }
            }
            first = false;
        }
        let r = if busy { Err(ErrorCode::BUSY) } else { Ok(()) };
        (r, n_log, n_ckpt)
    }

    /// `sqlite3_wal_checkpoint_v2`: checkpoint database `z_db` (every
    /// database if `None` or empty) in `mode` (`SQLITE_CHECKPOINT_*`).
    /// Returns the result code, the frames in the log and the frames
    /// checkpointed (-1 when unknown).
    pub fn wal_checkpoint_v2(&mut self, z_db: Option<&str>, mode: i32) -> (ErrorCode, i32, i32) {
        if !(CHECKPOINT_NOOP..=CHECKPOINT_TRUNCATE).contains(&mode) {
            return (ErrorCode::MISUSE, -1, -1);
        }
        let i_db = match z_db.filter(|z| !z.is_empty()) {
            Some(z) => crate::sql::build::find_db_name(self, z.as_bytes()),
            None => Some(MAX_DB),
        };
        let (rc, n_log, n_ckpt) = match i_db {
            None => {
                let z = z_db.unwrap_or_default();
                self.error_with_msg(ErrorCode::ERROR, format!("unknown database: {z}"));
                (ErrorCode::ERROR, -1, -1)
            }
            Some(i) => {
                self.reset_busy_count();
                let (r, l, c) = self.checkpoint(i, mode);
                let rc = r.err().unwrap_or(ErrorCode::OK);
                self.error(rc);
                (rc, l, c)
            }
        };
        let rc = self.api_exit(rc);
        if self.n_vdbe_active == 0 {
            self.interrupt.clear();
        }
        (rc, n_log, n_ckpt)
    }

    /// `sqlite3_wal_checkpoint`: a passive checkpoint of `z_db`.
    pub fn wal_checkpoint(&mut self, z_db: Option<&str>) -> ErrorCode {
        self.wal_checkpoint_v2(z_db, CHECKPOINT_PASSIVE).0
    }
}
