//! The online backup API (`backup.c`: `sqlite3_backup_init`, `_step`,
//! `_finish`, `_remaining`, `_pagecount`).
//!
//! C's backup object points at both connections; here the connections are
//! passed to each call.  The page copying is [`crate::btree::backup`].
//! While a backup runs, the source pager tells it of the pages that change
//! after they were copied (`sqlite3BackupUpdate`): C copies them at once,
//! the port at the start of the next step, which the destination (locked
//! by the backup's write transaction) cannot tell apart.  A change made
//! through another connection makes the backup start again
//! (`sqlite3BackupRestart`), as in C.

use std::sync::{Arc, Mutex};

use crate::btree::backup::{backup_apply_updates, backup_step, BackupState, BackupStep};
use crate::btree::trans;
use crate::connection::Connection;
use crate::error::ErrorCode;
use crate::pager::{BackupLink, BackupProgress};

/// An online backup (`sqlite3_backup`).
#[derive(Debug)]
pub struct Backup {
    /// `zDestDb`
    dest_name: String,
    /// The source database (its index in the source connection).
    src_i_db: usize,
    /// `pDest`: the destination database, once it is locked.
    dest_i_db: Option<usize>,
    /// The copying state.
    st: BackupState,
    /// What the source pager shares with the backup.
    link: BackupLink,
    /// `isAttached`
    attached: bool,
    /// `rc`
    rc: ErrorCode,
}

/// `isFatalError`
fn is_fatal(rc: ErrorCode) -> bool {
    rc != ErrorCode::OK && rc != ErrorCode::BUSY && rc != ErrorCode::LOCKED
}

/// `findBtree`: the index of database `z_db` of `db` (opening TEMP if it
/// is named), or an error left in `err_db`'s error state.
fn find_btree(err_db: Option<&mut Connection>, db: &mut Connection, z_db: &str) -> Option<usize> {
    let i = crate::sql::build::find_db_name(db, z_db.as_bytes());
    if i == Some(1) {
        let mut p = crate::sql::parse::Parse::new(db, b"");
        if crate::sql::build::open_temp_database(&mut p) {
            let rc = p.rc;
            let m = p.z_err_msg.take().unwrap_or_default();
            drop(p);
            match err_db {
                Some(e) => e.error_with_msg(rc, &m),
                None => db.error_with_msg(rc, &m),
            }
            return None;
        }
    }
    let Some(i) = i else {
        let m = format!("unknown database {z_db}");
        match err_db {
            Some(e) => e.error_with_msg(ErrorCode::ERROR, m.as_bytes()),
            None => db.error_with_msg(ErrorCode::ERROR, m.as_bytes()),
        }
        return None;
    };
    db.dbs[i].bt.is_some().then_some(i)
}

impl Backup {
    /// `sqlite3_backup_init`: back database `src_name` of `src` up into
    /// database `dest_name` of `dest`.  `None` on error, which is left in
    /// `dest`'s error state.
    pub fn init(
        dest: &mut Connection,
        dest_name: &str,
        src: &mut Connection,
        src_name: &str,
    ) -> Option<Backup> {
        let i_dest = find_btree(None, dest, dest_name);
        let i_src = find_btree(Some(dest), src, src_name)?;
        let i_dest = i_dest?;
        // checkReadTransaction
        if dest.dbs[i_dest]
            .bt
            .as_ref()
            .is_some_and(|b| b.txn_state() != trans::NONE)
        {
            dest.error_with_msg(ErrorCode::ERROR, b"destination database is in use");
            return None;
        }
        if let Some(bt) = src.dbs[i_src].bt.as_mut() {
            bt.n_backup += 1;
        }
        Some(Backup {
            dest_name: dest_name.to_string(),
            src_i_db: i_src,
            dest_i_db: None,
            st: BackupState::default(),
            link: Arc::new(Mutex::new(BackupProgress {
                i_next: 1,
                ..Default::default()
            })),
            attached: false,
            rc: ErrorCode::OK,
        })
    }

    /// `sqlite3_backup_step`: copy up to `n_page` pages (all of them if
    /// negative).  `SQLITE_OK` (more to copy), `SQLITE_DONE`, `SQLITE_BUSY`
    /// or `SQLITE_LOCKED` (try again later), or an error.
    pub fn step(&mut self, dest: &mut Connection, src: &mut Connection, n_page: i32) -> ErrorCode {
        if is_fatal(self.rc) {
            return self.rc;
        }
        let i_dest = match self.dest_i_db {
            Some(i) => Some(i),
            None => find_btree(None, dest, &self.dest_name),
        };
        let mut rc = ErrorCode::OK;
        let Some(i_dest) = i_dest else {
            self.rc = ErrorCode::ERROR;
            return ErrorCode::ERROR;
        };
        src.sync_btree_config(self.src_i_db);
        dest.sync_btree_config(i_dest);
        let (Some(sbt), Some(dbt)) = (
            src.dbs[self.src_i_db].bt.as_mut(),
            dest.dbs[i_dest].bt.as_mut(),
        ) else {
            self.rc = ErrorCode::ERROR;
            return ErrorCode::ERROR;
        };
        // Open the source's read transaction here (backup_step would): a
        // change made through another connection shows now, and restarts
        // the backup (sqlite3BackupRestart).
        let mut close_trans = false;
        if sbt.txn_state() == trans::NONE {
            if let Err(e) = sbt.begin_trans(0) {
                self.rc = e;
                return e;
            }
            close_trans = true;
        }
        // What the source pager reported since the last step.
        let updates = {
            let mut l = self.link.lock().unwrap_or_else(|e| e.into_inner());
            self.st.i_next = l.i_next;
            std::mem::take(&mut l.updates)
        };
        if !updates.is_empty() && self.st.dest_locked {
            if let Err(e) = backup_apply_updates(dbt, &updates, sbt.last_page()) {
                rc = e;
            }
        }
        if rc == ErrorCode::OK {
            let was_locked = self.st.dest_locked;
            let r = backup_step(sbt, dbt, &mut self.st, n_page, true);
            if !was_locked && self.st.dest_locked {
                self.dest_i_db = Some(i_dest);
            }
            rc = match r {
                Ok(BackupStep::Done) => ErrorCode::DONE,
                Ok(BackupStep::More) => {
                    if !self.attached {
                        // attachBackupObject
                        sbt.pager_mut().attach_backup(self.link.clone());
                        self.attached = true;
                    }
                    ErrorCode::OK
                }
                Err(ErrorCode::IOERR_NOMEM) => ErrorCode::NOMEM,
                Err(e) => e,
            };
            if rc == ErrorCode::DONE {
                dest.reset_all_schemas();
            }
        }
        if close_trans {
            if let Some(sbt) = src.dbs[self.src_i_db].bt.as_mut() {
                let _ = sbt.commit_phase_one(None);
                let _ = sbt.commit_phase_two(false);
            }
        }
        {
            let mut l = self.link.lock().unwrap_or_else(|e| e.into_inner());
            l.i_next = self.st.i_next;
            l.fatal = is_fatal(rc) || rc == ErrorCode::DONE;
        }
        self.rc = rc;
        rc
    }

    /// `sqlite3_backup_finish`: end the backup, rolling back an unfinished
    /// copy.  The result is `SQLITE_OK` if it completed or was merely
    /// unfinished, else its error (also left in `dest`'s error state).
    pub fn finish(self, dest: &mut Connection, src: &mut Connection) -> ErrorCode {
        if let Some(bt) = src.dbs.get_mut(self.src_i_db).and_then(|d| d.bt.as_mut()) {
            bt.n_backup -= 1;
            if self.attached {
                bt.pager_mut().detach_backup(&self.link);
            }
        }
        if let Some(i) = self.dest_i_db {
            if let Some(bt) = dest.dbs.get_mut(i).and_then(|d| d.bt.as_mut()) {
                let _ = bt.rollback(ErrorCode::OK, false);
            }
        }
        let rc = if self.rc == ErrorCode::DONE {
            ErrorCode::OK
        } else {
            self.rc
        };
        dest.error(rc);
        rc
    }

    /// `sqlite3_backup_remaining`: pages left to copy, as of the last step.
    pub fn remaining(&self) -> i32 {
        self.st.n_remaining as i32
    }

    /// `sqlite3_backup_pagecount`: the source's size in pages, as of the
    /// last step.
    pub fn pagecount(&self) -> i32 {
        self.st.n_pagecount as i32
    }
}
