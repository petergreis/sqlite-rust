//! `Fts3Table`: the state of an FTS3/FTS4 table, its prepared statements
//! (`fts3SqlStmt` of `fts3_write.c`) and the helpers that run SQL.

use std::collections::HashMap;
use std::sync::Arc;

use super::tokenizer::{Tokenizer, TokenizerModule};
use crate::connection::Connection;
use crate::error::ErrorCode;
use crate::printf::Arg;
use crate::vdbe::api::{prep, Statement};
use crate::vdbe::blob::Blob;
use crate::vdbe::exec::Step;
use crate::vdbe::Mem;

/// What most functions here return.
pub(crate) type R<T> = Result<T, ErrorCode>;

/// `FTS3_SEGDIR_MAXLEVEL`
pub(crate) const SEGDIR_MAXLEVEL: i64 = 1024;
/// `FTS3_MERGE_COUNT`
pub(crate) const MERGE_COUNT: i32 = 16;
/// `FTS3_MAX_PENDING_DATA`
pub(crate) const MAX_PENDING_DATA: i32 = 1024 * 1024;
/// `sizeof(Fts3HashElem)` on a 64-bit host, which C counts in the size of
/// the pending terms (and which decides when they are flushed).
pub(crate) const HASH_ELEM_SIZE: i32 = 40;

/// `PendingList`: a doclist being built in memory.
#[derive(Debug, Clone, Default)]
pub(crate) struct PendingList {
    /// `aData[0..nData]` (C keeps a zero byte after it, which is not
    /// stored here).
    pub data: Vec<u8>,
    pub i_last_docid: i64,
    pub i_last_col: i64,
    pub i_last_pos: i64,
}

impl PendingList {
    /// `nData`
    pub(crate) fn n_data(&self) -> usize {
        self.data.len()
    }
}

/// `struct Fts3Index`
#[derive(Debug, Default)]
pub(crate) struct Index {
    /// `nPrefix`
    pub n_prefix: i32,
    /// `hPending`
    pub pending: HashMap<Vec<u8>, PendingList>,
}

/// `Fts3Table`
pub(crate) struct Fts3Table {
    /// `zDb`
    pub db_name: Vec<u8>,
    /// `zName`
    pub name: Vec<u8>,
    /// `azColumn`
    pub cols: Vec<Vec<u8>>,
    /// `abNotindexed`
    pub not_indexed: Vec<bool>,
    /// The module of `pTokenizer`.
    pub module: Arc<dyn TokenizerModule>,
    /// `pTokenizer`
    pub tokenizer: Box<dyn Tokenizer>,
    /// `zContentTbl`
    pub content_tbl: Option<Vec<u8>>,
    /// `zLanguageid`
    pub languageid: Option<Vec<u8>>,
    /// `nAutoincrmerge`
    pub n_autoincrmerge: i32,
    /// `nLeafAdd`
    pub n_leaf_add: u32,
    /// `bLock`
    pub b_lock: i32,
    /// `aStmt`
    pub stmts: Vec<Option<Statement>>,
    /// `pSeekStmt`
    pub seek_stmt: Option<Statement>,
    /// `zReadExprlist`
    pub read_exprlist: Vec<u8>,
    /// `zWriteExprlist`
    pub write_exprlist: Vec<u8>,
    /// `nNodeSize`
    pub n_node_size: i32,
    /// `bFts4`
    pub b_fts4: bool,
    /// `bHasStat` (2: not known)
    pub b_has_stat: u8,
    /// `bHasDocsize`
    pub b_has_docsize: bool,
    /// `bDescIdx`
    pub b_desc_idx: bool,
    /// `bIgnoreSavepoint`
    pub b_ignore_savepoint: bool,
    /// `nPgsz`
    pub n_pgsz: i32,
    /// `pSegments`
    pub segments: Option<Blob>,
    /// `iSavepoint`
    pub i_savepoint: i32,
    /// `aIndex`
    pub index: Vec<Index>,
    /// `nMaxPendingData`
    pub n_max_pending_data: i32,
    /// `nPendingData`
    pub n_pending_data: i32,
    /// `iPrevDocid`
    pub i_prev_docid: i64,
    /// `iPrevLangid`
    pub i_prev_langid: i32,
    /// `bPrevDelete`
    pub b_prev_delete: bool,
    /// `bNoIncrDoclist`
    pub b_no_incr_doclist: bool,
    /// `nMergeCount`
    pub n_merge_count: i32,
}

impl std::fmt::Debug for Fts3Table {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Fts3Table")
            .field("name", &String::from_utf8_lossy(&self.name))
            .finish_non_exhaustive()
    }
}

// The statements of `fts3SqlStmt` (`SQL_*`).
pub(crate) const SQL_DELETE_CONTENT: usize = 0;
pub(crate) const SQL_IS_EMPTY: usize = 1;
pub(crate) const SQL_DELETE_ALL_CONTENT: usize = 2;
pub(crate) const SQL_DELETE_ALL_SEGMENTS: usize = 3;
pub(crate) const SQL_DELETE_ALL_SEGDIR: usize = 4;
pub(crate) const SQL_DELETE_ALL_DOCSIZE: usize = 5;
pub(crate) const SQL_DELETE_ALL_STAT: usize = 6;
pub(crate) const SQL_SELECT_CONTENT_BY_ROWID: usize = 7;
pub(crate) const SQL_NEXT_SEGMENT_INDEX: usize = 8;
pub(crate) const SQL_INSERT_SEGMENTS: usize = 9;
pub(crate) const SQL_NEXT_SEGMENTS_ID: usize = 10;
pub(crate) const SQL_INSERT_SEGDIR: usize = 11;
pub(crate) const SQL_SELECT_LEVEL: usize = 12;
pub(crate) const SQL_SELECT_LEVEL_RANGE: usize = 13;
pub(crate) const SQL_SELECT_SEGDIR_MAX_LEVEL: usize = 15;
pub(crate) const SQL_DELETE_SEGDIR_LEVEL: usize = 16;
pub(crate) const SQL_DELETE_SEGMENTS_RANGE: usize = 17;
pub(crate) const SQL_CONTENT_INSERT: usize = 18;
pub(crate) const SQL_DELETE_DOCSIZE: usize = 19;
pub(crate) const SQL_REPLACE_DOCSIZE: usize = 20;
pub(crate) const SQL_SELECT_DOCSIZE: usize = 21;
pub(crate) const SQL_SELECT_STAT: usize = 22;
pub(crate) const SQL_REPLACE_STAT: usize = 23;
pub(crate) const SQL_DELETE_SEGDIR_RANGE: usize = 26;
pub(crate) const SQL_SELECT_ALL_LANGID: usize = 27;
pub(crate) const SQL_FIND_MERGE_LEVEL: usize = 28;
pub(crate) const SQL_MAX_LEAF_NODE_ESTIMATE: usize = 29;
pub(crate) const SQL_DELETE_SEGDIR_ENTRY: usize = 30;
pub(crate) const SQL_SHIFT_SEGDIR_ENTRY: usize = 31;
pub(crate) const SQL_SELECT_SEGDIR: usize = 32;
pub(crate) const SQL_CHOMP_SEGDIR: usize = 33;
pub(crate) const SQL_SEGMENT_IS_APPENDABLE: usize = 34;
pub(crate) const SQL_SELECT_INDEXES: usize = 35;
pub(crate) const SQL_SELECT_MXLEVEL: usize = 36;
pub(crate) const SQL_SELECT_LEVEL_RANGE2: usize = 37;
pub(crate) const SQL_UPDATE_LEVEL_IDX: usize = 38;
pub(crate) const SQL_UPDATE_LEVEL: usize = 39;

/// The SQL of each statement (`azSql` of `fts3SqlStmt`).
const AZ_SQL: [&str; 40] = [
    "DELETE FROM %Q.'%q_content' WHERE rowid = ?",
    "SELECT NOT EXISTS(SELECT docid FROM %Q.'%q_content' WHERE rowid!=?)",
    "DELETE FROM %Q.'%q_content'",
    "DELETE FROM %Q.'%q_segments'",
    "DELETE FROM %Q.'%q_segdir'",
    "DELETE FROM %Q.'%q_docsize'",
    "DELETE FROM %Q.'%q_stat'",
    "SELECT %s WHERE rowid=?",
    "SELECT (SELECT max(idx) FROM %Q.'%q_segdir' WHERE level = ?) + 1",
    "REPLACE INTO %Q.'%q_segments'(blockid, block) VALUES(?, ?)",
    "SELECT coalesce((SELECT max(blockid) FROM %Q.'%q_segments') + 1, 1)",
    "REPLACE INTO %Q.'%q_segdir' VALUES(?,?,?,?,?,?)",
    "SELECT idx, start_block, leaves_end_block, end_block, root FROM %Q.'%q_segdir' WHERE level = ? ORDER BY idx ASC",
    "SELECT idx, start_block, leaves_end_block, end_block, root FROM %Q.'%q_segdir' WHERE level BETWEEN ? AND ?ORDER BY level DESC, idx ASC",
    "SELECT count(*) FROM %Q.'%q_segdir' WHERE level = ?",
    "SELECT max(level) FROM %Q.'%q_segdir' WHERE level BETWEEN ? AND ?",
    "DELETE FROM %Q.'%q_segdir' WHERE level = ?",
    "DELETE FROM %Q.'%q_segments' WHERE blockid BETWEEN ? AND ?",
    "INSERT INTO %Q.'%q_content' VALUES(%s)",
    "DELETE FROM %Q.'%q_docsize' WHERE docid = ?",
    "REPLACE INTO %Q.'%q_docsize' VALUES(?,?)",
    "SELECT size FROM %Q.'%q_docsize' WHERE docid=?",
    "SELECT value FROM %Q.'%q_stat' WHERE id=?",
    "REPLACE INTO %Q.'%q_stat' VALUES(?,?)",
    "",
    "",
    "DELETE FROM %Q.'%q_segdir' WHERE level BETWEEN ? AND ?",
    "SELECT ? UNION SELECT level / (1024 * ?) FROM %Q.'%q_segdir'",
    "SELECT level, count(*) AS cnt FROM %Q.'%q_segdir'   GROUP BY level HAVING cnt>=?  ORDER BY (level %% 1024) ASC, 2 DESC LIMIT 1",
    "SELECT 2 * total(1 + leaves_end_block - start_block)   FROM (SELECT * FROM %Q.'%q_segdir'         WHERE level = ? ORDER BY idx ASC LIMIT ?  )",
    "DELETE FROM %Q.'%q_segdir' WHERE level = ? AND idx = ?",
    "UPDATE %Q.'%q_segdir' SET idx = ? WHERE level=? AND idx=?",
    "SELECT idx, start_block, leaves_end_block, end_block, root FROM %Q.'%q_segdir' WHERE level = ? AND idx = ?",
    "UPDATE %Q.'%q_segdir' SET start_block = ?, root = ?WHERE level = ? AND idx = ?",
    "SELECT 1 FROM %Q.'%q_segments' WHERE blockid=? AND block IS NULL",
    "SELECT idx FROM %Q.'%q_segdir' WHERE level=? ORDER BY 1 ASC",
    "SELECT max( level %% 1024 ) FROM %Q.'%q_segdir'",
    "SELECT level, idx, end_block FROM %Q.'%q_segdir' WHERE level BETWEEN ? AND ? ORDER BY level DESC, idx ASC",
    "UPDATE OR FAIL %Q.'%q_segdir' SET level=-1,idx=? WHERE level=? AND idx=?",
    "UPDATE OR FAIL %Q.'%q_segdir' SET level=? WHERE level=-1",
];

/// `sqlite3_mprintf` for the FTS3 code.
pub(crate) fn mprintf(fmt: &[u8], args: &[Arg<'_>]) -> Vec<u8> {
    crate::printf::mprintf_internal(i64::MAX, fmt, args).unwrap_or_default()
}

/// Step a statement: `SQLITE_ROW`, `SQLITE_DONE` or an error code.
pub(crate) fn step(s: &mut Statement, db: &mut Connection) -> ErrorCode {
    match s.step(db) {
        Ok(Step::Row) => ErrorCode::ROW,
        Ok(Step::Done) => ErrorCode::DONE,
        Err(e) => e,
    }
}

/// `sqlite3Fts3PrepareStmt`
pub(crate) fn prepare_stmt(
    db: &mut Connection,
    sql: &[u8],
    persist: bool,
    allow_vtab: bool,
) -> R<Statement> {
    let mut f = prep::FROM_DDL;
    if !allow_vtab {
        f |= prep::NO_VTAB;
    }
    if persist {
        f |= prep::PERSISTENT;
    }
    match db.prepare_v3(sql, f) {
        Ok((Some(st), _)) => Ok(st),
        Ok((None, _)) => Err(ErrorCode::ERROR),
        Err(e) => Err(e),
    }
}

/// `fts3DbExec`: run `sql`; the code (the message is the connection's).
pub(crate) fn db_exec(rc: &mut ErrorCode, db: &mut Connection, sql: &[u8]) {
    if *rc != ErrorCode::OK {
        return;
    }
    *rc = match db.exec(sql, None) {
        Ok(()) => ErrorCode::OK,
        Err((e, _)) => e,
    };
}

/// A table and the connection: what most of `fts3_write.c` works on.
pub(crate) struct W<'a> {
    pub t: &'a mut Fts3Table,
    pub db: &'a mut Connection,
}

impl W<'_> {
    /// `fts3SqlStmt` without binding: statement `e`, prepared if need be
    /// and taken out of the table (put it back with [`W::put`]).
    pub(crate) fn take(&mut self, e: usize) -> R<Statement> {
        if let Some(st) = self.t.stmts[e].take() {
            return Ok(st);
        }
        let t = &*self.t;
        let (sql, allow_vtab) = if e == SQL_CONTENT_INSERT {
            (
                mprintf(
                    AZ_SQL[e].as_bytes(),
                    &[
                        Arg::from(&t.db_name[..]),
                        Arg::from(&t.name[..]),
                        Arg::from(&t.write_exprlist[..]),
                    ],
                ),
                false,
            )
        } else if e == SQL_SELECT_CONTENT_BY_ROWID {
            (
                mprintf(AZ_SQL[e].as_bytes(), &[Arg::from(&t.read_exprlist[..])]),
                true,
            )
        } else {
            (
                mprintf(
                    AZ_SQL[e].as_bytes(),
                    &[Arg::from(&t.db_name[..]), Arg::from(&t.name[..])],
                ),
                false,
            )
        };
        prepare_stmt(self.db, &sql, true, allow_vtab)
    }

    /// Put statement `e` back in the table.
    pub(crate) fn put(&mut self, e: usize, st: Statement) {
        if self.t.stmts[e].is_none() {
            self.t.stmts[e] = Some(st);
        } else {
            st.finalize(self.db);
        }
    }

    /// `fts3SqlStmt`, binding `vals` to the parameters, and running `f`
    /// on it.
    pub(crate) fn with_stmt<T>(
        &mut self,
        e: usize,
        vals: Option<&[Mem]>,
        f: impl FnOnce(&mut Statement, &mut W<'_>) -> R<T>,
    ) -> R<T> {
        let mut st = self.take(e)?;
        let mut rc = ErrorCode::OK;
        if let Some(v) = vals {
            let n = st.bind_parameter_count();
            for i in 0..n {
                if rc != ErrorCode::OK {
                    break;
                }
                let m = v.get(i as usize).cloned().unwrap_or_default();
                rc = st.bind_value(self.db, i + 1, &m);
            }
        }
        let r = if rc == ErrorCode::OK {
            f(&mut st, self)
        } else {
            Err(rc)
        };
        self.put(e, st);
        r
    }

    /// `fts3SqlExec`
    pub(crate) fn sql_exec(&mut self, rc: &mut ErrorCode, e: usize, vals: Option<&[Mem]>) {
        if *rc != ErrorCode::OK {
            return;
        }
        *rc = match self.with_stmt(e, vals, |st, w| {
            step(st, w.db);
            ok(st.reset(w.db))
        }) {
            Ok(()) => ErrorCode::OK,
            Err(e) => e,
        };
    }

    /// `MergeCount()`
    pub(crate) fn merge_count(&self) -> i32 {
        self.t.n_merge_count
    }
}

/// An `ErrorCode` as a result.
pub(crate) fn ok(rc: ErrorCode) -> R<()> {
    if rc == ErrorCode::OK {
        Ok(())
    } else {
        Err(rc)
    }
}

/// A result as an `ErrorCode`.
pub(crate) fn rc_of<T>(r: &R<T>) -> ErrorCode {
    match r {
        Ok(_) => ErrorCode::OK,
        Err(e) => *e,
    }
}

impl Fts3Table {
    /// A table object with only a name, for reading the index of an FTS
    /// table from `fts4aux` (C's partly filled `Fts3Table`).
    pub(crate) fn bare(db_name: &[u8], name: &[u8]) -> Fts3Table {
        let module: Arc<dyn TokenizerModule> = Arc::new(super::tokenizer::SimpleModule);
        let tokenizer = module.create(&[]).expect("simple tokenizer");
        Fts3Table {
            db_name: db_name.to_vec(),
            name: name.to_vec(),
            cols: Vec::new(),
            not_indexed: Vec::new(),
            module,
            tokenizer,
            content_tbl: None,
            languageid: None,
            n_autoincrmerge: 0,
            n_leaf_add: 0,
            b_lock: 0,
            stmts: (0..40).map(|_| None).collect(),
            seek_stmt: None,
            read_exprlist: Vec::new(),
            write_exprlist: Vec::new(),
            n_node_size: 0,
            b_fts4: false,
            b_has_stat: 0,
            b_has_docsize: false,
            b_desc_idx: false,
            b_ignore_savepoint: false,
            n_pgsz: 0,
            segments: None,
            i_savepoint: 0,
            index: vec![Index::default()],
            n_max_pending_data: 0,
            n_pending_data: 0,
            i_prev_docid: 0,
            i_prev_langid: 0,
            b_prev_delete: false,
            b_no_incr_doclist: false,
            n_merge_count: 0,
        }
    }

    /// Finalize the statements and close the blob handle (on disconnect).
    pub(crate) fn finalize_all(&mut self, db: &mut Connection) {
        for s in self.stmts.iter_mut() {
            if let Some(st) = s.take() {
                st.finalize(db);
            }
        }
        if let Some(st) = self.seek_stmt.take() {
            st.finalize(db);
        }
        if let Some(b) = self.segments.take() {
            b.close(db);
        }
    }
}
