//! `sqlite3demo_superlock` (test_superlock.c): lock a database, also
//! against WAL readers, writers and checkpointers, through a connection of
//! its own.  The busy handler calls [::harness_superlock_busy ID N].

use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::Arc;

use sqlite3::connection::Connection;
use sqlite3::error::ErrorCode;
use sqlite3::os::{OpenFlags, ShmLockOp, SHM_NLOCK};

use crate::{int, s, send, serve_until_ret, Lent};

/// `Superlock`: the connection holding the lock, and whether its database
/// is in WAL mode.
pub(crate) struct Superlock {
    db: Connection,
    wal: bool,
}

/// `SuperlockBusy` and `superlock_busy`: N counts every call of this
/// superlock.
#[derive(Clone)]
struct Busy {
    id: i64,
    n: Arc<AtomicI32>,
}

impl Busy {
    fn call(&self) -> bool {
        if self.id == 0 {
            return false;
        }
        let n = self.n.fetch_add(1, Ordering::Relaxed);
        send(vec![
            s("tcl"),
            s("call"),
            s("::harness_superlock_busy"),
            int(self.id),
            int(i64::from(n)),
        ]);
        let mut lent: Lent<'_> = None;
        match serve_until_ret(&mut lent) {
            Some(r) if r.first().map(Vec::as_slice) == Some(b"ret") && r.len() > 1 => {
                std::str::from_utf8(&r[1][1.min(r[1].len())..])
                    .ok()
                    .and_then(|x| x.parse::<i64>().ok())
                    .unwrap_or(0)
                    != 0
            }
            _ => false,
        }
    }
}

/// `superlockShmLock`
fn shm_lock(db: &mut Connection, idx: usize, n: usize, busy: &Busy) -> ErrorCode {
    loop {
        let rc = db
            .with_db_file(Some(b"main"), |f| {
                match f.shm_lock(idx, n, ShmLockOp::LockExclusive) {
                    Ok(()) => ErrorCode::OK,
                    Err(e) => e,
                }
            })
            .unwrap_or(ErrorCode::ERROR);
        if rc != ErrorCode::BUSY || !busy.call() {
            return rc;
        }
    }
}

/// `superlockWalLock`
fn wal_lock(db: &mut Connection, busy: &Busy) -> ErrorCode {
    let rc = shm_lock(db, 2, 1, busy);
    if rc != ErrorCode::OK {
        return rc;
    }
    let rc = db
        .with_db_file(Some(b"main"), |f| match f.shm_map(0, 32 * 1024, 1) {
            Ok(m) => {
                if let Some(r) = m.region {
                    r.write_bytes(0, &[0u8; 32]);
                }
                ErrorCode::OK
            }
            Err(e) => e,
        })
        .unwrap_or(ErrorCode::ERROR);
    if rc != ErrorCode::OK {
        return rc;
    }
    shm_lock(db, 3, SHM_NLOCK - 3, busy)
}

impl Superlock {
    /// `sqlite3demo_superunlock`
    pub(crate) fn unlock(mut self) {
        if self.wal {
            let _ = self.db.with_db_file(Some(b"main"), |f| {
                let _ = f.shm_lock(2, 1, ShmLockOp::UnlockExclusive);
                let _ = f.shm_lock(3, SHM_NLOCK - 3, ShmLockOp::UnlockExclusive);
            });
        }
        let _ = self.db.close();
    }
}

/// `sqlite3demo_superlock`: the lock, or the error code.
pub(crate) fn superlock(
    path: &str,
    vfs: Option<&str>,
    busy_id: i64,
) -> Result<Superlock, ErrorCode> {
    let busy = Busy {
        id: busy_id,
        n: Arc::new(AtomicI32::new(0)),
    };
    let db = Connection::open_v2(path, OpenFlags::READWRITE | OpenFlags::CREATE, vfs)
        .map_err(|(rc, _)| rc)?;
    let mut lock = Superlock { db, wal: false };
    let b = busy.clone();
    lock.db
        .busy_handler(Some(Box::new(move |_n: i32| b.call())));
    let mut rc = match lock.db.exec(b"BEGIN EXCLUSIVE", None) {
        Ok(()) => ErrorCode::OK,
        Err((rc, _)) => rc,
    };
    if rc == ErrorCode::OK {
        // superlockIsWal
        rc = match lock.db.get_table(b"PRAGMA main.journal_mode") {
            Ok(t) => {
                lock.wal = t
                    .values
                    .get(t.n_column)
                    .and_then(|v| v.as_deref())
                    .is_some_and(|z| z.eq_ignore_ascii_case(b"wal"));
                ErrorCode::OK
            }
            Err((rc, _)) => rc,
        };
        if rc == ErrorCode::OK && lock.wal {
            rc = match lock.db.exec(b"COMMIT", None) {
                Ok(()) => ErrorCode::OK,
                Err((rc, _)) => rc,
            };
            if rc == ErrorCode::OK {
                rc = wal_lock(&mut lock.db, &busy);
            }
        }
    }
    if rc != ErrorCode::OK {
        lock.unlock();
        return Err(rc);
    }
    Ok(lock)
}
