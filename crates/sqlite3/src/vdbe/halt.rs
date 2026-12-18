//! Ending a statement: `sqlite3VdbeHalt` and what it calls (vdbeaux.c):
//! closing cursors, committing or rolling back the transaction or the
//! statement transaction, and the multi-file commit through a
//! super-journal.

use super::cursor::{BtSrc, CurKind};
use super::exec::oe;
use super::mem::Mem;
use super::program::{State, Vdbe};
use crate::btree::trans;
use crate::connection::{Connection, DBFLAG_SCHEMA_CHANGE, flags};
use crate::error::{ErrorCode, Result};
use crate::os::{AccessCheck, FileName, IoCap, OpenFlags, SyncFlags};
use crate::pager::journal_mode;

/// `PAGER_SYNCHRONOUS_OFF`
const PAGER_SYNCHRONOUS_OFF: u8 = 1;

/// `SAVEPOINT_BEGIN`
pub const SAVEPOINT_BEGIN: i32 = 0;
/// `SAVEPOINT_RELEASE`
pub const SAVEPOINT_RELEASE: i32 = 1;
/// `SAVEPOINT_ROLLBACK`
pub const SAVEPOINT_ROLLBACK: i32 = 2;

impl Vdbe {
    /// `sqlite3VdbeFreeCursor`: close cursor `i`.
    pub fn free_cursor(&mut self, i: usize, db: &mut Connection) {
        let Some(mut c) = self.cursors.get_mut(i).and_then(Option::take) else {
            return;
        };
        if self.cursor_pool.len() < 16 {
            self.cursor_pool.push((
                std::mem::take(&mut c.a_type),
                std::mem::take(&mut c.a_offset),
            ));
        }
        if let CurKind::Vtab(k) = c.kind {
            self.close_vcursor(k, db);
            return;
        }
        if let CurKind::Sorter(k) = c.kind {
            // sqlite3VdbeSorterClose
            if let Some(s) = self.sorters[k].take() {
                db.n_spill += s.n_spill;
            }
            return;
        }
        if let CurKind::Btree { src, cur } = c.kind {
            match src {
                BtSrc::Db(d) => {
                    if let Some(bt) = db.dbs[d].bt.as_mut() {
                        bt.close_cursor(cur);
                    }
                }
                BtSrc::Eph(k) => {
                    let slot = &mut self.ephemerals[k];
                    if let Some(e) = slot.as_mut() {
                        e.bt.close_cursor(cur);
                        e.refs -= 1;
                        if e.refs == 0 {
                            // BTREE_SINGLE: the b-tree closes with its last cursor.
                            if let Some(e) = slot.take() {
                                let _ = e.bt.close();
                            }
                        }
                    }
                }
            }
        }
    }

    /// `closeAllCursors`: close every cursor and release the registers.
    pub fn close_all_cursors(&mut self, db: &mut Connection) {
        self.unwind_frames(db);
        for i in 0..self.cursors.len() {
            self.free_cursor(i, db);
        }
        for m in &mut self.mem {
            *m = Mem::undefined();
        }
        self.aux_data.clear();
    }

    /// `vdbeFkError`
    fn fk_error(&mut self) -> ErrorCode {
        self.rc = ErrorCode::CONSTRAINT_FOREIGNKEY;
        self.error_action = oe::ABORT;
        self.set_error("FOREIGN KEY constraint failed");
        ErrorCode::CONSTRAINT_FOREIGNKEY
    }

    /// `sqlite3VdbeCheckFkImmediate`
    pub fn check_fk_immediate(&mut self) -> ErrorCode {
        if self.n_fk_constraint == 0 {
            ErrorCode::OK
        } else {
            self.fk_error()
        }
    }

    /// `sqlite3VdbeCheckFkDeferred`
    pub fn check_fk_deferred(&mut self, db: &Connection) -> ErrorCode {
        if db.n_deferred_cons + db.n_deferred_imm_cons == 0 {
            ErrorCode::OK
        } else {
            self.fk_error()
        }
    }

    /// `sqlite3VdbeCloseStatement`: release or roll back the statement
    /// transaction.
    pub fn close_statement(&mut self, db: &mut Connection, e_op: i32) -> ErrorCode {
        if db.n_statement == 0 || self.i_statement == 0 {
            return ErrorCode::OK;
        }
        let mut rc = ErrorCode::OK;
        let i_savepoint = self.i_statement - 1;
        for d in &mut db.dbs {
            if let Some(bt) = d.bt.as_mut() {
                let mut rc2 = Ok(());
                if e_op == SAVEPOINT_ROLLBACK {
                    rc2 = bt.savepoint(SAVEPOINT_ROLLBACK, i_savepoint);
                }
                if rc2.is_ok() {
                    rc2 = bt.savepoint(SAVEPOINT_RELEASE, i_savepoint);
                }
                if rc == ErrorCode::OK {
                    if let Err(e) = rc2 {
                        rc = e;
                    }
                }
            }
        }
        db.n_statement -= 1;
        self.i_statement = 0;
        if rc == ErrorCode::OK {
            let mut r = Ok(());
            if e_op == SAVEPOINT_ROLLBACK {
                r = crate::sql::vtab::savepoint(db, SAVEPOINT_ROLLBACK, i_savepoint);
            }
            if r.is_ok() {
                r = crate::sql::vtab::savepoint(db, SAVEPOINT_RELEASE, i_savepoint);
            }
            if let Err(e) = r {
                rc = e.code;
            }
        }
        if e_op == SAVEPOINT_ROLLBACK {
            db.n_deferred_cons = self.n_stmt_def_cons;
            db.n_deferred_imm_cons = self.n_stmt_def_imm_cons;
        }
        rc
    }

    /// `sqlite3VdbeHalt`: finish the statement, committing or rolling back
    /// as its result and the autocommit state say.  Returns
    /// `SQLITE_BUSY` if a commit could not get its locks (the statement
    /// can be retried), else `SQLITE_OK`.
    pub fn halt(&mut self, db: &mut Connection) -> ErrorCode {
        if self.state != State::Run {
            return ErrorCode::OK;
        }
        self.close_all_cursors(db);
        if self.is_reader {
            let mut e_statement_op = 0;
            let (mrc, is_special) = if self.rc != ErrorCode::OK {
                let m = self.rc.0 & 0xff;
                (
                    m,
                    m == ErrorCode::NOMEM.0
                        || m == ErrorCode::IOERR.0
                        || m == ErrorCode::INTERRUPT.0
                        || m == ErrorCode::FULL.0,
                )
            } else {
                (0, false)
            };
            if is_special && (!self.read_only || mrc != ErrorCode::INTERRUPT.0) {
                if (mrc == ErrorCode::NOMEM.0 || mrc == ErrorCode::FULL.0) && self.uses_stmt_journal
                {
                    e_statement_op = SAVEPOINT_ROLLBACK;
                } else {
                    db.rollback_all(ErrorCode::ABORT_ROLLBACK);
                    db.close_savepoints();
                    db.auto_commit = true;
                    self.n_change = 0;
                }
            }
            let ok_or_fail =
                self.rc == ErrorCode::OK || (self.error_action == oe::FAIL && !is_special);
            if ok_or_fail {
                let _ = self.check_fk_immediate();
            }
            if db.v_trans.is_some()
                && db.auto_commit
                && db.n_vdbe_write == i32::from(!self.read_only)
            {
                if self.rc == ErrorCode::OK || (self.error_action == oe::FAIL && !is_special) {
                    let mut rc = self.check_fk_deferred(db);
                    if rc != ErrorCode::OK {
                        rc = ErrorCode::CONSTRAINT_FOREIGNKEY;
                    } else if db.flags & flags::CORRUPT_RD_ONLY != 0 {
                        rc = ErrorCode::CORRUPT;
                        db.flags &= !flags::CORRUPT_RD_ONLY;
                    } else {
                        rc = match vdbe_commit(db, &mut self.err_msg) {
                            Ok(()) => ErrorCode::OK,
                            Err(e) => e,
                        };
                    }
                    if rc.0 & 0xff == ErrorCode::BUSY.0 && self.read_only {
                        return ErrorCode::BUSY;
                    } else if rc != ErrorCode::OK {
                        db.system_error(rc);
                        self.rc = rc;
                        db.rollback_all(ErrorCode::OK);
                        self.n_change = 0;
                    } else {
                        db.n_deferred_cons = 0;
                        db.n_deferred_imm_cons = 0;
                        db.flags &= !flags::DEFER_FKS;
                        // sqlite3CommitInternalChanges
                        db.m_db_flags &= !DBFLAG_SCHEMA_CHANGE;
                    }
                } else if self.rc == ErrorCode::SCHEMA && db.n_vdbe_active > 1 {
                    self.n_change = 0;
                } else {
                    db.rollback_all(ErrorCode::OK);
                    self.n_change = 0;
                }
                db.n_statement = 0;
            } else if e_statement_op == 0 {
                if self.rc == ErrorCode::OK || self.error_action == oe::FAIL {
                    e_statement_op = SAVEPOINT_RELEASE;
                } else if self.error_action == oe::ABORT {
                    e_statement_op = SAVEPOINT_ROLLBACK;
                } else {
                    db.rollback_all(ErrorCode::ABORT_ROLLBACK);
                    db.close_savepoints();
                    db.auto_commit = true;
                    self.n_change = 0;
                }
            }
            if e_statement_op != 0 {
                let rc = self.close_statement(db, e_statement_op);
                if rc != ErrorCode::OK {
                    if self.rc == ErrorCode::OK || self.rc.0 & 0xff == ErrorCode::CONSTRAINT.0 {
                        self.rc = rc;
                        self.err_msg = None;
                    }
                    db.rollback_all(ErrorCode::ABORT_ROLLBACK);
                    db.close_savepoints();
                    db.auto_commit = true;
                    self.n_change = 0;
                }
            }
            if self.change_cnt_on {
                if e_statement_op != SAVEPOINT_ROLLBACK {
                    db.set_changes(self.n_change);
                } else {
                    db.set_changes(0);
                }
                self.n_change = 0;
            }
        }
        db.n_vdbe_active -= 1;
        if !self.read_only {
            db.n_vdbe_write -= 1;
        }
        if self.is_reader {
            db.n_vdbe_read -= 1;
        }
        self.state = State::Halt;
        if self.rc == ErrorCode::BUSY {
            ErrorCode::BUSY
        } else {
            ErrorCode::OK
        }
    }
}

/// `vdbeCommit`: commit every database with a transaction, through a
/// super-journal when more than one file is written.  A virtual table's
/// `xSync` that fails leaves its message in `err_msg` (the statement's,
/// as `sqlite3VtabImportErrmsg` does).
pub fn vdbe_commit(db: &mut Connection, err_msg: &mut Option<Vec<u8>>) -> Result<()> {
    // The xSync of the virtual tables written, first (it may add a
    // database to the transaction).
    if let Err(e) = crate::sql::vtab::sync(db) {
        if e.msg.is_some() {
            *err_msg = e.msg;
        }
        return Err(e.code);
    }
    // (The b-trees read `db->nVdbeRead` when their transactions end: after
    // the xSyncs, whose own statements leave their snapshot otherwise.)
    for i in 0..db.dbs.len() {
        db.sync_btree_config(i);
    }
    // aMJNeeded: which journal modes need a super-journal.
    let mj_needed = |mode: u8| {
        matches!(
            mode,
            journal_mode::DELETE | journal_mode::PERSIST | journal_mode::TRUNCATE
        )
    };
    let mut n_trans = 0;
    let mut need_xcommit = false;
    for d in &mut db.dbs {
        let safety = d.safety_level;
        if let Some(bt) = d.bt.as_mut() {
            if bt.txn_state() == trans::WRITE {
                need_xcommit = true;
                let pager = bt.pager_mut();
                if safety != PAGER_SYNCHRONOUS_OFF
                    && mj_needed(pager.journal_mode())
                    && !pager.is_memdb()
                {
                    n_trans += 1;
                }
                pager.exclusive_lock()?;
            }
        }
    }
    // If there are any write transactions at all, invoke the commit hook.
    if need_xcommit && db.call_commit_hook() {
        return Err(ErrorCode::CONSTRAINT_COMMITHOOK);
    }
    // (`sqlite3BtreeGetFilename`: empty for an in-memory database, which
    // so never gets a super-journal.)
    let main_file = db.dbs[0]
        .bt
        .as_ref()
        .filter(|bt| !bt.pager().is_mem_db())
        .map(|bt| bt.pager().filename().path.clone())
        .unwrap_or_default();
    if main_file.is_empty() || n_trans <= 1 {
        if need_xcommit {
            for d in &mut db.dbs {
                if let Some(bt) = d.bt.as_mut() {
                    if bt.txn_state() >= trans::WRITE {
                        bt.commit_phase_one(None)?;
                    }
                }
            }
        }
        for d in &mut db.dbs {
            if let Some(bt) = d.bt.as_mut() {
                if bt.txn_state() != trans::NONE {
                    bt.commit_phase_two(false)?;
                }
            }
        }
        crate::sql::vtab::commit(db);
        return Ok(());
    }

    // The complex case: a super-journal names every journal involved.
    let vfs = db.vfs.clone();
    let mut retry = 0;
    let super_name = loop {
        let mut r = [0u8; 4];
        crate::random::randomness(&mut r);
        let i_random = u32::from_le_bytes(r);
        let mut name = main_file.clone();
        name.extend_from_slice(
            format!(
                "-mj{:06X}9{:02X}",
                (i_random >> 8) & 0xff_ffff,
                i_random & 0xff
            )
            .as_bytes(),
        );
        retry += 1;
        if retry > 100 {
            let _ = vfs.delete(&name, false);
            break name;
        }
        if !vfs.access(&name, AccessCheck::Exists)? {
            break name;
        }
    };
    let (mut file, _) = vfs.open(
        Some(&FileName::new(super_name.clone())),
        OpenFlags::READWRITE | OpenFlags::CREATE | OpenFlags::EXCLUSIVE | OpenFlags::SUPER_JOURNAL,
    )?;
    let mut offset = 0i64;
    for d in &db.dbs {
        if let Some(bt) = d.bt.as_ref() {
            if bt.txn_state() == trans::WRITE {
                let j = bt.pager().journal_name();
                if j.is_empty() {
                    continue;
                }
                let mut z = j.to_vec();
                z.push(0);
                if let Err(e) = file.write(&z, offset) {
                    drop(file);
                    let _ = vfs.delete(&super_name, false);
                    return Err(e);
                }
                offset += z.len() as i64;
            }
        }
    }
    if file.device_characteristics().0 & IoCap::SEQUENTIAL.0 == 0 {
        if let Err(e) = file.sync(SyncFlags::NORMAL) {
            drop(file);
            let _ = vfs.delete(&super_name, false);
            return Err(e);
        }
    }
    for d in &mut db.dbs {
        if let Some(bt) = d.bt.as_mut() {
            bt.commit_phase_one(Some(&super_name))?;
        }
    }
    drop(file);
    vfs.delete(&super_name, true)?;
    crate::os::simulate::disable();
    for d in &mut db.dbs {
        if let Some(bt) = d.bt.as_mut() {
            let _ = bt.commit_phase_two(true);
        }
    }
    crate::os::simulate::enable();
    crate::sql::vtab::commit(db);
    Ok(())
}
