//! Copying one database into another page by page (`backup.c`): the
//! engine of `sqlite3_backup_step` and `sqlite3BtreeCopyFile`, the last
//! step of VACUUM.

use super::{trans, Btree};
use crate::error::{ErrorCode, Result};
use crate::pager::{self, journal_mode, PENDING_BYTE};
use crate::pcache::Pgno;

/// The progress of a backup (the copying part of `sqlite3_backup`).
#[derive(Debug, Clone)]
pub struct BackupState {
    /// `iNext`: the next source page to copy.
    pub i_next: Pgno,
    /// `bDestLocked`: the destination's write transaction is open.
    pub dest_locked: bool,
    /// `iDestSchema`: the destination's schema cookie at the start.
    pub i_dest_schema: u32,
    /// `nRemaining`
    pub n_remaining: Pgno,
    /// `nPagecount`
    pub n_pagecount: Pgno,
}

impl Default for BackupState {
    fn default() -> Self {
        BackupState {
            i_next: 1,
            dest_locked: false,
            i_dest_schema: 0,
            n_remaining: 0,
            n_pagecount: 0,
        }
    }
}

/// The outcome of a [`backup_step`] that did not fail.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackupStep {
    /// Pages remain to be copied.
    More,
    /// The copy is complete and committed (`SQLITE_DONE`).
    Done,
}

/// `backupOnePage`: copy source page `i_src_pg` (its bytes `src`) into
/// the destination page or pages it covers.
fn backup_one_page(
    dest: &mut Btree,
    i_src_pg: Pgno,
    src: &[u8],
    src_last_page: Pgno,
    update: bool,
) -> Result<()> {
    let n_src = src.len() as i64;
    let n_dest = i64::from(dest.page_size());
    let n_copy = n_src.min(n_dest) as usize;
    let i_end = i64::from(i_src_pg) * n_src;
    let lck = dest.sh.pager.lck_pgno();
    let mut i_off = i_end - n_src;
    while i_off < i_end {
        let i_dest = (i_off / n_dest) as Pgno + 1;
        if i_dest != lck {
            let pg = dest.sh.pager.get(i_dest, 0)?;
            let rc = dest.sh.pager.write(pg);
            if rc.is_ok() {
                let from = (i_off % n_src) as usize;
                let to = (i_off % n_dest) as usize;
                let d = dest.sh.pager.data_mut(pg);
                d[to..to + n_copy].copy_from_slice(&src[from..from + n_copy]);
                if i_off == 0 && !update {
                    d[28..32].copy_from_slice(&src_last_page.to_be_bytes());
                }
                dest.sh.pager.extra_mut(pg).is_init = false;
            }
            dest.sh.pager.unref(pg);
            rc?;
        }
        i_off += n_dest;
    }
    Ok(())
}

/// `backupTruncateFile`: shrink the file to `size` bytes if larger.
fn truncate_file(dest: &mut Btree, size: i64) -> Result<()> {
    let Some(f) = dest.sh.pager.file() else {
        return Ok(());
    };
    let cur = f.file_size()?;
    if cur > size {
        f.truncate(size)?;
    }
    Ok(())
}

/// `sqlite3_backup_step`'s copying: copy up to `n_page` pages (all if
/// negative) of `src` into `dest`.  `has_dest_db` is false for
/// `sqlite3BtreeCopyFile` (C's null `pDestDb`).  On completion the
/// destination transaction is committed; the caller resets the
/// destination connection's schemas.
pub fn backup_step(
    src: &mut Btree,
    dest: &mut Btree,
    st: &mut BackupState,
    n_page: i32,
    has_dest_db: bool,
) -> Result<BackupStep> {
    let mut rc: Result<()> = if has_dest_db && src.sh.in_transaction == trans::WRITE {
        Err(ErrorCode::BUSY)
    } else {
        Ok(())
    };
    let mut close_trans = false;
    if rc.is_ok() && src.txn_state() == trans::NONE {
        rc = src.begin_trans(0).map(|_| ());
        close_trans = true;
    }
    if !st.dest_locked && rc.is_ok() {
        // setDestPgsz: errors other than out-of-memory are ignored.
        let _ = dest.set_page_size(src.page_size() as i32, 0, false);
    }
    if rc.is_ok() && !st.dest_locked {
        match dest.begin_trans(2) {
            Ok(cookie) => {
                st.i_dest_schema = cookie;
                st.dest_locked = true;
            }
            Err(e) => rc = Err(e),
        }
    }
    let (mut pgsz_src, mut pgsz_dest, mut dest_mode) = (0i64, 0i64, 0u8);
    if rc.is_ok() {
        pgsz_src = i64::from(src.page_size());
        pgsz_dest = i64::from(dest.page_size());
        dest_mode = dest.sh.pager.journal_mode();
        if (dest_mode == journal_mode::WAL || dest.sh.pager.is_memdb()) && pgsz_src != pgsz_dest {
            rc = Err(ErrorCode::READONLY);
        }
    }
    let mut n_src_page = src.last_page();
    let mut done = false;
    if rc.is_ok() {
        let lck = src.sh.pager.lck_pgno();
        let mut ii = 0;
        while (n_page < 0 || ii < n_page) && st.i_next <= n_src_page && rc.is_ok() {
            let i_src_pg = st.i_next;
            if i_src_pg != lck {
                match src.sh.pager.get(i_src_pg, pager::GET_READONLY) {
                    Ok(pg) => {
                        let data = src.sh.pager.data(pg).to_vec();
                        src.sh.pager.unref(pg);
                        rc = backup_one_page(dest, i_src_pg, &data, n_src_page, false);
                    }
                    Err(e) => rc = Err(e),
                }
            }
            st.i_next += 1;
            ii += 1;
        }
        if rc.is_ok() {
            st.n_pagecount = n_src_page;
            st.n_remaining = (n_src_page + 1).saturating_sub(st.i_next);
            done = st.i_next > n_src_page;
        }
    }
    if rc.is_ok() && done {
        rc = finish_copy(
            src,
            dest,
            st,
            &mut n_src_page,
            pgsz_src,
            pgsz_dest,
            dest_mode,
        );
    }
    if close_trans {
        let _ = src.commit_phase_one(None);
        let _ = src.commit_phase_two(false);
    }
    rc.map(|()| {
        if done {
            BackupStep::Done
        } else {
            BackupStep::More
        }
    })
}

/// The `SQLITE_DONE` half of `sqlite3_backup_step`: bump the schema
/// cookie, size the destination and commit it.
fn finish_copy(
    src: &mut Btree,
    dest: &mut Btree,
    st: &BackupState,
    n_src_page: &mut Pgno,
    pgsz_src: i64,
    pgsz_dest: i64,
    dest_mode: u8,
) -> Result<()> {
    if *n_src_page == 0 {
        dest.new_db()?;
        *n_src_page = 1;
    }
    dest.update_meta(1, st.i_dest_schema.wrapping_add(1))?;
    if dest_mode == journal_mode::WAL {
        dest.set_version(2)?;
    }
    let n_src = i64::from(*n_src_page);
    let lck_dest = i64::from(dest.sh.pager.lck_pgno());
    let n_dest_truncate = if pgsz_src < pgsz_dest {
        let ratio = pgsz_dest / pgsz_src;
        let mut n = (n_src + ratio - 1) / ratio;
        if n == lck_dest {
            n -= 1;
        }
        n
    } else {
        n_src * (pgsz_src / pgsz_dest)
    };
    if pgsz_src < pgsz_dest {
        // The destination pages are larger: journal every page past the
        // new end, commit, then write the pages that straddle the
        // pending-byte page directly and truncate the file.
        let i_size = pgsz_src * n_src;
        let n_dst_page = dest.sh.pager.page_count();
        let mut i_pg = n_dest_truncate as Pgno;
        while i_pg <= n_dst_page {
            if i64::from(i_pg) != lck_dest {
                let pg = dest.sh.pager.get(i_pg, 0)?;
                let r = dest.sh.pager.write(pg);
                dest.sh.pager.unref(pg);
                r?;
            }
            i_pg += 1;
        }
        dest.sh.pager.commit_phase_one(None, true)?;
        let i_end = (PENDING_BYTE + pgsz_dest).min(i_size);
        let mut i_off = PENDING_BYTE + pgsz_src;
        while i_off < i_end {
            let i_src_pg = (i_off / pgsz_src) as Pgno + 1;
            let pg = src.sh.pager.get(i_src_pg, 0)?;
            let data = src.sh.pager.data(pg).to_vec();
            src.sh.pager.unref(pg);
            if let Some(f) = dest.sh.pager.file() {
                f.write(&data, i_off)?;
            }
            i_off += pgsz_src;
        }
        truncate_file(dest, i_size)?;
        dest.sh.pager.sync(None)?;
    } else {
        dest.sh.pager.truncate_image(n_dest_truncate as Pgno);
        dest.sh.pager.commit_phase_one(None, false)?;
    }
    dest.commit_phase_two(false)
}

impl Btree {
    /// `sqlite3BtreeCopyFile`: overwrite this b-tree (in a write
    /// transaction) with the contents of `from`.
    pub fn copy_file(&mut self, from: &mut Btree) -> Result<()> {
        let mut st = BackupState::default();
        let rc = backup_step(from, self, &mut st, 0x7FFF_FFFF, false);
        // sqlite3_backup_finish: a transaction still open on the
        // destination is rolled back (before the cache is cleared, which
        // drops the page 1 the rollback fetched again).
        let _ = self.rollback(ErrorCode::OK, false);
        match rc {
            Ok(_) => {
                self.sh.bts_flags &= !super::bts::PAGESIZE_FIXED;
                Ok(())
            }
            Err(e) => {
                self.sh.pager.clear_cache();
                Err(e)
            }
        }
    }
}

/// `backupUpdate`'s copying, deferred: write the source pages that changed
/// after they were copied (`updates`) into `dest`.  `src_last_page` is the
/// source's size in pages.
pub fn backup_apply_updates(
    dest: &mut Btree,
    updates: &[(Pgno, Vec<u8>)],
    src_last_page: Pgno,
) -> Result<()> {
    for (pgno, data) in updates {
        backup_one_page(dest, *pgno, data, src_last_page, true)?;
    }
    Ok(())
}
