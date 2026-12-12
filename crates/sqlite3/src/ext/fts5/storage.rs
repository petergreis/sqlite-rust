//! `fts5_storage.c`: the shadow tables other than the index (`%_content`,
//! `%_docsize`, `%_config`), and writing rows: content, sizes, totals
//! and index entries together.

use super::config::{
    decode_locale_value, Fts5Config, CONTENT_EXTERNAL, CONTENT_NONE, CONTENT_NORMAL,
    CONTENT_UNINDEXED, CURRENT_VERSION, DETAIL_COLUMNS, DETAIL_FULL, DETAIL_NONE,
};
use super::index::{Fts5Index, Ix};
use super::{mprintf, Termset, TOKENIZE_DOCUMENT, TOKEN_COLOCATED};
use crate::connection::Connection;
use crate::error::ErrorCode;
use crate::printf::Arg;
use crate::vdbe::api::{prep, Statement};
use crate::vdbe::exec::Step;
use crate::vdbe::mem::datatype;
use crate::vdbe::Mem;

/// `FTS5_MAX_TOKEN_SIZE`
const MAX_TOKEN_SIZE: usize = 32768;

/// The statements of `fts5StorageGetStmt`.
pub(crate) mod stmt {
    pub(crate) const SCAN_ASC: usize = 0;
    pub(crate) const SCAN_DESC: usize = 1;
    pub(crate) const LOOKUP: usize = 2;
    pub(crate) const LOOKUP2: usize = 3;
    pub(crate) const INSERT_CONTENT: usize = 4;
    pub(crate) const REPLACE_CONTENT: usize = 5;
    pub(crate) const DELETE_CONTENT: usize = 6;
    pub(crate) const REPLACE_DOCSIZE: usize = 7;
    pub(crate) const DELETE_DOCSIZE: usize = 8;
    pub(crate) const LOOKUP_DOCSIZE: usize = 9;
    pub(crate) const REPLACE_CONFIG: usize = 10;
    pub(crate) const SCAN: usize = 11;
}

/// `Fts5Storage`
#[derive(Default)]
pub(crate) struct Fts5Storage {
    b_totals_valid: bool,
    n_total_row: i64,
    total_size: Vec<i64>,
    /// `pSavedRow`: the `LOOKUP2` statement, on the row being deleted.
    saved_row: Option<Statement>,
    stmts: [Option<Statement>; 12],
}

impl std::fmt::Debug for Fts5Storage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Fts5Storage").finish_non_exhaustive()
    }
}

fn step(s: &mut Statement, db: &mut Connection) -> ErrorCode {
    match s.step(db) {
        Ok(Step::Row) => ErrorCode::ROW,
        Ok(Step::Done) => ErrorCode::DONE,
        Err(e) => e,
    }
}

/// `fts5ExecPrintf` (the SQL already formatted).
fn exec(db: &mut Connection, sql: &[u8]) -> Result<(), (ErrorCode, Vec<u8>)> {
    db.exec(sql, None)
}

fn exec_rc(db: &mut Connection, sql: &[u8]) -> ErrorCode {
    match exec(db, sql) {
        Ok(()) => ErrorCode::OK,
        Err((rc, _)) => rc,
    }
}

/// `sqlite3Fts5CreateTable`: create the shadow table `%_<post>`; the error
/// carries C's message.
pub(crate) fn create_table(
    cfg: &Fts5Config,
    db: &mut Connection,
    post: &[u8],
    defn: &[u8],
    without: bool,
) -> Result<(), (ErrorCode, Option<Vec<u8>>)> {
    let sql = mprintf(
        b"CREATE TABLE %Q.'%q_%q'(%s)%s",
        &[
            Arg::from(&cfg.z_db[..]),
            Arg::from(&cfg.z_name[..]),
            Arg::from(post),
            Arg::from(defn),
            Arg::from(if without { &b" WITHOUT ROWID"[..] } else { b"" }),
        ],
    );
    match exec(db, &sql) {
        Ok(()) => Ok(()),
        Err((rc, msg)) => {
            let m = mprintf(
                b"fts5: error creating shadow table %q_%s: %s",
                &[
                    Arg::from(&cfg.z_name[..]),
                    Arg::from(post),
                    Arg::from(&msg[..]),
                ],
            );
            Err((rc, Some(m)))
        }
    }
}

/// `sqlite3Fts5DropAll`
pub(crate) fn drop_all(cfg: &Fts5Config, db: &mut Connection) -> ErrorCode {
    let a = |s: &[u8]| mprintf(s, &[Arg::from(&cfg.z_db[..]), Arg::from(&cfg.z_name[..])]);
    let mut sql = a(b"DROP TABLE IF EXISTS %Q.'%q_data';");
    sql.extend(a(b"DROP TABLE IF EXISTS %Q.'%q_idx';"));
    sql.extend(a(b"DROP TABLE IF EXISTS %Q.'%q_config';"));
    let mut rc = exec_rc(db, &sql);
    if rc == ErrorCode::OK && cfg.b_columnsize {
        rc = exec_rc(db, &a(b"DROP TABLE IF EXISTS %Q.'%q_docsize';"));
    }
    if rc == ErrorCode::OK && cfg.e_content == CONTENT_NORMAL {
        rc = exec_rc(db, &a(b"DROP TABLE IF EXISTS %Q.'%q_content';"));
    }
    rc
}

/// `fts5StorageDecodeSizeArray`: false if the blob holds exactly `n`
/// sizes.
fn decode_size_array(a_col: &mut [i32], blob: &[u8]) -> bool {
    let mut off = 0;
    for c in a_col.iter_mut() {
        if off >= blob.len() {
            return true;
        }
        let (v, k) = super::get_varint32(&blob[off..]);
        *c = v as i32;
        off += k;
    }
    off != blob.len()
}

/// The storage with the index, the configuration and the connection,
/// for one call.
pub(crate) struct St<'a> {
    pub(crate) s: &'a mut Fts5Storage,
    pub(crate) p: &'a mut Fts5Index,
    pub(crate) cfg: &'a mut Fts5Config,
    pub(crate) db: &'a mut Connection,
}

impl St<'_> {
    fn ix(&mut self) -> Ix<'_> {
        Ix {
            p: self.p,
            cfg: self.cfg,
            db: self.db,
        }
    }

    /// `fts5StorageGetStmt`: prepare statement `e` if need be; it stays in
    /// the storage.
    fn get_stmt(&mut self, e: usize, want_err: bool) -> Result<(), (ErrorCode, Option<Vec<u8>>)> {
        if self.s.stmts[e].is_none() {
            let c = &*self.cfg;
            let sql = match e {
                stmt::SCAN => mprintf(
                    b"SELECT %s FROM %s AS T",
                    &[
                        Arg::from(&c.z_content_exprlist[..]),
                        Arg::from(c.z_content.as_deref().unwrap_or(b"")),
                    ],
                ),
                stmt::SCAN_ASC | stmt::SCAN_DESC => {
                    let f: &[u8] = if e == stmt::SCAN_ASC {
                        b"SELECT %s FROM %s T WHERE T.%Q >= ? AND T.%Q <= ? ORDER BY T.%Q ASC"
                    } else {
                        b"SELECT %s FROM %s T WHERE T.%Q <= ? AND T.%Q >= ? ORDER BY T.%Q DESC"
                    };
                    mprintf(
                        f,
                        &[
                            Arg::from(&c.z_content_exprlist[..]),
                            Arg::from(c.z_content.as_deref().unwrap_or(b"")),
                            Arg::from(&c.z_content_rowid[..]),
                            Arg::from(&c.z_content_rowid[..]),
                            Arg::from(&c.z_content_rowid[..]),
                        ],
                    )
                }
                stmt::LOOKUP | stmt::LOOKUP2 => mprintf(
                    b"SELECT %s FROM %s T WHERE T.%Q=?",
                    &[
                        Arg::from(&c.z_content_exprlist[..]),
                        Arg::from(c.z_content.as_deref().unwrap_or(b"")),
                        Arg::from(&c.z_content_rowid[..]),
                    ],
                ),
                stmt::INSERT_CONTENT | stmt::REPLACE_CONTENT => {
                    let mut bind = Vec::new();
                    let n_col = c.cols.len();
                    for i in 0..=n_col {
                        if i == 0 || c.e_content == CONTENT_NORMAL || c.unindexed[i - 1] {
                            if !bind.is_empty() {
                                bind.push(b',');
                            }
                            bind.extend(format!("?{}", i + 1).bytes());
                        }
                    }
                    if c.b_locale && c.e_content == CONTENT_NORMAL {
                        for i in 0..n_col {
                            if !c.unindexed[i] {
                                bind.extend(format!(",?{}", n_col + i + 2).bytes());
                            }
                        }
                    }
                    let f: &[u8] = if e == stmt::INSERT_CONTENT {
                        b"INSERT INTO %Q.'%q_content' VALUES(%s)"
                    } else {
                        b"REPLACE INTO %Q.'%q_content' VALUES(%s)"
                    };
                    mprintf(
                        f,
                        &[
                            Arg::from(&c.z_db[..]),
                            Arg::from(&c.z_name[..]),
                            Arg::from(&bind[..]),
                        ],
                    )
                }
                stmt::REPLACE_DOCSIZE => mprintf(
                    b"REPLACE INTO %Q.'%q_docsize' VALUES(?,?%s)",
                    &[
                        Arg::from(&c.z_db[..]),
                        Arg::from(&c.z_name[..]),
                        Arg::from(if c.b_contentless_delete {
                            &b",?"[..]
                        } else {
                            b""
                        }),
                    ],
                ),
                stmt::LOOKUP_DOCSIZE => mprintf(
                    b"SELECT sz%s FROM %Q.'%q_docsize' WHERE id=?",
                    &[
                        Arg::from(if c.b_contentless_delete {
                            &b",origin"[..]
                        } else {
                            b""
                        }),
                        Arg::from(&c.z_db[..]),
                        Arg::from(&c.z_name[..]),
                    ],
                ),
                _ => {
                    let f: &[u8] = match e {
                        stmt::DELETE_CONTENT => b"DELETE FROM %Q.'%q_content' WHERE id=?",
                        stmt::DELETE_DOCSIZE => b"DELETE FROM %Q.'%q_docsize' WHERE id=?",
                        _ => b"REPLACE INTO %Q.'%q_config' VALUES(?,?)",
                    };
                    mprintf(f, &[Arg::from(&c.z_db[..]), Arg::from(&c.z_name[..])])
                }
            };
            let mut f = prep::PERSISTENT;
            if e > stmt::LOOKUP2 {
                f |= prep::NO_VTAB;
            }
            self.cfg.b_lock = true;
            let r = self.db.prepare_v3(&sql, f);
            self.cfg.b_lock = false;
            match r {
                Ok((st, _)) => self.s.stmts[e] = st,
                Err(mut rc) => {
                    let msg = want_err.then(|| self.db.errmsg());
                    if rc == ErrorCode::ERROR && e > stmt::LOOKUP2 && e < stmt::SCAN {
                        rc = ErrorCode::CORRUPT;
                    }
                    return Err((rc, msg));
                }
            }
        }
        if let Some(st) = self.s.stmts[e].as_mut() {
            st.reset(self.db);
        }
        Ok(())
    }

    fn get(&mut self, e: usize) -> ErrorCode {
        match self.get_stmt(e, false) {
            Ok(()) => ErrorCode::OK,
            Err((rc, _)) => rc,
        }
    }

    /// `sqlite3Fts5StorageOpen`
    pub(crate) fn open(
        cfg: &mut Fts5Config,
        p: &mut Fts5Index,
        db: &mut Connection,
        create: bool,
    ) -> Result<Fts5Storage, (ErrorCode, Option<Vec<u8>>)> {
        let mut s = Fts5Storage {
            total_size: vec![0; cfg.cols.len()],
            ..Default::default()
        };
        if create {
            if cfg.e_content == CONTENT_NORMAL || cfg.e_content == CONTENT_UNINDEXED {
                let mut defn = b"id INTEGER PRIMARY KEY".to_vec();
                for i in 0..cfg.cols.len() {
                    if cfg.e_content == CONTENT_NORMAL || cfg.unindexed[i] {
                        defn.extend(format!(", c{i}").bytes());
                    }
                }
                if cfg.b_locale {
                    for i in 0..cfg.cols.len() {
                        if !cfg.unindexed[i] {
                            defn.extend(format!(", l{i}").bytes());
                        }
                    }
                }
                create_table(cfg, db, b"content", &defn, false)?;
            }
            if cfg.b_columnsize {
                let cols: &[u8] = if cfg.b_contentless_delete {
                    b"id INTEGER PRIMARY KEY, sz BLOB, origin INTEGER"
                } else {
                    b"id INTEGER PRIMARY KEY, sz BLOB"
                };
                create_table(cfg, db, b"docsize", cols, false)?;
            }
            create_table(cfg, db, b"config", b"k PRIMARY KEY, v", true)?;
            let rc = St {
                s: &mut s,
                p,
                cfg,
                db,
            }
            .config_value(b"version", None, CURRENT_VERSION);
            if rc != ErrorCode::OK {
                return Err((rc, None));
            }
        }
        Ok(s)
    }

    /// `sqlite3Fts5StorageClose`
    pub(crate) fn close(s: &mut Fts5Storage, db: &mut Connection) {
        for st in s.stmts.iter_mut().chain(std::iter::once(&mut s.saved_row)) {
            if let Some(st) = st.take() {
                st.finalize(db);
            }
        }
    }

    /// `sqlite3Fts5StorageRename`
    pub(crate) fn rename(&mut self, new: &[u8]) -> ErrorCode {
        let mut rc = self.sync();
        let mut one = |db: &mut Connection, cfg: &Fts5Config, tail: &[u8]| {
            if rc == ErrorCode::OK {
                let sql = mprintf(
                    b"ALTER TABLE %Q.'%q_%s' RENAME TO '%q_%s';",
                    &[
                        Arg::from(&cfg.z_db[..]),
                        Arg::from(&cfg.z_name[..]),
                        Arg::from(tail),
                        Arg::from(new),
                        Arg::from(tail),
                    ],
                );
                rc = exec_rc(db, &sql);
            }
        };
        one(self.db, self.cfg, b"data");
        one(self.db, self.cfg, b"idx");
        one(self.db, self.cfg, b"config");
        if self.cfg.b_columnsize {
            one(self.db, self.cfg, b"docsize");
        }
        if self.cfg.e_content == CONTENT_NORMAL {
            one(self.db, self.cfg, b"content");
        }
        rc
    }

    /// Tokenize `text` into the index (the callback of
    /// `fts5StorageInsertCallback`), for column `i_col` (-1 to delete).
    /// Returns the result code and the number of tokens.
    fn tokenize_into_index(&mut self, i_col: i32, text: Option<&[u8]>) -> (ErrorCode, i32) {
        let mut sz_col = 0i32;
        let p = &mut *self.p;
        let db = &mut *self.db;
        let rc = self
            .cfg
            .tokenize_with(TOKENIZE_DOCUMENT, text, &mut |cfg, tflags, tok, _, _| {
                let tok = &tok[..tok.len().min(MAX_TOKEN_SIZE)];
                if tflags & TOKEN_COLOCATED == 0 || sz_col == 0 {
                    sz_col += 1;
                }
                Ix { p, cfg, db }.write(i_col, sz_col - 1, tok)
            });
        (rc, sz_col)
    }

    /// `sqlite3Fts5StorageFindDeleteRow`
    pub(crate) fn find_delete_row(&mut self, i_del: i64) -> ErrorCode {
        let rc = self.get(stmt::LOOKUP2);
        if rc != ErrorCode::OK {
            return rc;
        }
        let mut st = self.s.stmts[stmt::LOOKUP2].take().expect("prepared");
        st.bind_int64(self.db, 1, i_del);
        if step(&mut st, self.db) != ErrorCode::ROW {
            let rc = st.reset(self.db);
            self.s.stmts[stmt::LOOKUP2] = Some(st);
            rc
        } else {
            self.s.saved_row = Some(st);
            ErrorCode::OK
        }
    }

    /// `fts5StorageDeleteFromIndex`
    fn delete_from_index(
        &mut self,
        i_del: i64,
        ap_val: Option<&mut [Mem]>,
        b_save_row: bool,
    ) -> ErrorCode {
        let mut seek: Option<(Statement, usize)> = None;
        let has_vals = ap_val.is_some();
        if !has_vals {
            if self.s.saved_row.is_some() && b_save_row {
                seek = self.s.saved_row.take().map(|s| (s, stmt::LOOKUP2));
            } else {
                let e = stmt::LOOKUP + usize::from(b_save_row);
                let rc = self.get(e);
                if rc != ErrorCode::OK {
                    return rc;
                }
                let mut st = self.s.stmts[e].take().expect("prepared");
                st.bind_int64(self.db, 1, i_del);
                if step(&mut st, self.db) != ErrorCode::ROW {
                    let rc = st.reset(self.db);
                    self.s.stmts[e] = Some(st);
                    return rc;
                }
                seek = Some((st, e));
            }
        }
        let mut vals = ap_val;
        let mut rc = ErrorCode::OK;
        let n_col = self.cfg.cols.len();
        for i_col in 1..=n_col {
            if rc != ErrorCode::OK {
                break;
            }
            if self.cfg.unindexed[i_col - 1] {
                continue;
            }
            let mut v = match (&mut seek, vals.as_deref_mut()) {
                (Some((st, _)), _) => st.column_value(self.db, i_col as i32),
                (None, Some(a)) => a[i_col - 1].clone(),
                _ => Mem::null(),
            };
            let (text, mut loc) = if self.cfg.b_locale && self.cfg.is_locale_value(&mut v) {
                match decode_locale_value(&mut v) {
                    Ok((t, l)) => (Some(t), Some(l)),
                    Err(e) => {
                        rc = e;
                        (None, None)
                    }
                }
            } else {
                let t = v.value_text(crate::utf::Encoding::Utf8).map(<[u8]>::to_vec);
                (t, None)
            };
            if rc == ErrorCode::OK && loc.is_none() && self.cfg.b_locale {
                if let Some((st, _)) = seek.as_mut() {
                    loc = st.column_text(self.db, (i_col + n_col) as i32);
                }
            }
            if rc == ErrorCode::OK {
                self.cfg.set_locale(loc.as_deref());
                let (r, sz) = self.tokenize_into_index(-1, text.as_deref());
                rc = r;
                self.s.total_size[i_col - 1] -= i64::from(sz);
                if rc == ErrorCode::OK && self.s.total_size[i_col - 1] < 0 {
                    rc = ErrorCode::CORRUPT_VTAB;
                }
                self.cfg.set_locale(None);
            }
        }
        if rc == ErrorCode::OK && self.s.n_total_row < 1 {
            rc = ErrorCode::CORRUPT_VTAB;
        } else {
            self.s.n_total_row -= 1;
        }
        if let Some((mut st, e)) = seek {
            if rc == ErrorCode::OK && b_save_row {
                self.s.saved_row = Some(st);
            } else {
                let rc2 = st.reset(self.db);
                if rc == ErrorCode::OK {
                    rc = rc2;
                }
                if self.s.stmts[e].is_none() {
                    self.s.stmts[e] = Some(st);
                } else {
                    st.finalize(self.db);
                }
            }
        }
        rc
    }

    /// `sqlite3Fts5StorageReleaseDeleteRow`
    pub(crate) fn release_delete_row(&mut self) {
        if let Some(mut st) = self.s.saved_row.take() {
            st.reset(self.db);
            if self.s.stmts[stmt::LOOKUP2].is_none() {
                self.s.stmts[stmt::LOOKUP2] = Some(st);
            } else {
                st.finalize(self.db);
            }
        }
    }

    /// `fts5StorageLoadTotals`
    fn load_totals(&mut self, b_cache: bool) -> ErrorCode {
        let mut rc = ErrorCode::OK;
        if !self.s.b_totals_valid {
            let mut n = 0;
            let mut sizes = std::mem::take(&mut self.s.total_size);
            rc = self.ix().get_averages(&mut n, &mut sizes);
            self.s.total_size = sizes;
            self.s.n_total_row = n;
            self.s.b_totals_valid = b_cache;
        }
        rc
    }

    /// `fts5StorageSaveTotals`
    fn save_totals(&mut self) -> ErrorCode {
        let mut buf = Vec::new();
        super::append_varint(&mut buf, self.s.n_total_row);
        for &t in &self.s.total_size {
            super::append_varint(&mut buf, t);
        }
        self.ix().set_averages(&buf)
    }

    /// `fts5StorageContentlessDelete`
    fn contentless_delete(&mut self, i_del: i64) -> ErrorCode {
        let mut origin = 0i64;
        let mut rc = self.load_totals(true);
        if rc != ErrorCode::OK {
            return rc;
        }
        rc = self.get(stmt::LOOKUP_DOCSIZE);
        if rc == ErrorCode::OK {
            let db = &mut *self.db;
            let n_col = self.cfg.cols.len();
            let st = self.s.stmts[stmt::LOOKUP_DOCSIZE]
                .as_mut()
                .expect("prepared");
            st.bind_int64(db, 1, i_del);
            if step(st, db) == ErrorCode::ROW {
                let blob = st.column_blob(db, 0).unwrap_or_default();
                let mut a_col = vec![0i32; n_col];
                if decode_size_array(&mut a_col, &blob) {
                    rc = ErrorCode::CORRUPT_VTAB;
                } else {
                    for (t, c) in self.s.total_size.iter_mut().zip(&a_col) {
                        *t -= i64::from(*c);
                    }
                }
                origin = i64::from(st.column_int(db, 1));
            }
            let rc2 = st.reset(db);
            if rc == ErrorCode::OK {
                rc = rc2;
            }
        }
        if rc == ErrorCode::OK && origin != 0 {
            rc = self.ix().contentless_delete(origin, i_del);
            self.s.n_total_row -= 1;
        }
        rc
    }

    /// `fts5StorageInsertDocsize`
    fn insert_docsize(&mut self, rowid: i64, buf: &[u8]) -> ErrorCode {
        if !self.cfg.b_columnsize {
            return ErrorCode::OK;
        }
        let mut rc = self.get(stmt::REPLACE_DOCSIZE);
        if rc == ErrorCode::OK {
            let db = &mut *self.db;
            self.s.stmts[stmt::REPLACE_DOCSIZE]
                .as_mut()
                .expect("p")
                .bind_int64(db, 1, rowid);
            if self.cfg.b_contentless_delete {
                let mut origin = 0;
                rc = self.ix().get_origin(&mut origin);
                let db = &mut *self.db;
                self.s.stmts[stmt::REPLACE_DOCSIZE]
                    .as_mut()
                    .expect("p")
                    .bind_int64(db, 3, origin);
            }
        }
        if rc == ErrorCode::OK {
            let db = &mut *self.db;
            let st = self.s.stmts[stmt::REPLACE_DOCSIZE].as_mut().expect("p");
            st.bind_blob(db, 2, buf);
            step(st, db);
            rc = st.reset(db);
            st.bind_null(db, 2);
        }
        rc
    }

    /// `sqlite3Fts5StorageDelete`
    pub(crate) fn delete(
        &mut self,
        i_del: i64,
        ap_val: Option<&mut [Mem]>,
        b_save_row: bool,
    ) -> ErrorCode {
        let mut rc = self.load_totals(true);
        if rc == ErrorCode::OK {
            rc = self.ix().begin_write(true, i_del);
        }
        if rc == ErrorCode::OK {
            if self.cfg.b_contentless_delete {
                rc = self.contentless_delete(i_del);
                if rc == ErrorCode::OK && b_save_row && self.cfg.e_content == CONTENT_UNINDEXED {
                    rc = self.find_delete_row(i_del);
                }
            } else {
                rc = self.delete_from_index(i_del, ap_val, b_save_row);
            }
        }
        if rc == ErrorCode::OK && self.cfg.b_columnsize {
            rc = self.get(stmt::DELETE_DOCSIZE);
            if rc == ErrorCode::OK {
                let db = &mut *self.db;
                let st = self.s.stmts[stmt::DELETE_DOCSIZE].as_mut().expect("p");
                st.bind_int64(db, 1, i_del);
                step(st, db);
                rc = st.reset(db);
            }
        }
        if self.cfg.e_content == CONTENT_NORMAL || self.cfg.e_content == CONTENT_UNINDEXED {
            if rc == ErrorCode::OK {
                rc = self.get(stmt::DELETE_CONTENT);
            }
            if rc == ErrorCode::OK {
                let db = &mut *self.db;
                let st = self.s.stmts[stmt::DELETE_CONTENT].as_mut().expect("p");
                st.bind_int64(db, 1, i_del);
                step(st, db);
                rc = st.reset(db);
            }
        }
        rc
    }

    /// `sqlite3Fts5StorageDeleteAll`
    pub(crate) fn delete_all(&mut self) -> ErrorCode {
        self.s.b_totals_valid = false;
        let c = &*self.cfg;
        let a = |s: &[u8]| mprintf(s, &[Arg::from(&c.z_db[..]), Arg::from(&c.z_name[..])]);
        let mut sql = a(b"DELETE FROM %Q.'%q_data';");
        sql.extend(a(b"DELETE FROM %Q.'%q_idx';"));
        let docsize = a(b"DELETE FROM %Q.'%q_docsize';");
        let content = a(b"DELETE FROM %Q.'%q_content';");
        let mut rc = exec_rc(self.db, &sql);
        if rc == ErrorCode::OK && self.cfg.b_columnsize {
            rc = exec_rc(self.db, &docsize);
        }
        if rc == ErrorCode::OK && self.cfg.e_content == CONTENT_UNINDEXED {
            rc = exec_rc(self.db, &content);
        }
        if rc == ErrorCode::OK {
            rc = self.ix().reinit();
        }
        if rc == ErrorCode::OK {
            rc = self.config_value(b"version", None, CURRENT_VERSION);
        }
        rc
    }

    /// `sqlite3Fts5StorageRebuild`
    pub(crate) fn rebuild(&mut self) -> ErrorCode {
        let mut rc = self.delete_all();
        if rc == ErrorCode::OK {
            rc = self.load_totals(true);
        }
        if rc == ErrorCode::OK {
            let want = self.cfg.capture_err;
            match self.get_stmt(stmt::SCAN, want) {
                Ok(()) => {}
                Err((r, m)) => {
                    if let Some(m) = m {
                        self.cfg.set_errmsg(m);
                    }
                    rc = r;
                }
            }
        }
        if rc != ErrorCode::OK {
            return rc;
        }
        let mut scan = self.s.stmts[stmt::SCAN].take().expect("prepared");
        let n_col = self.cfg.cols.len();
        while rc == ErrorCode::OK && step(&mut scan, self.db) == ErrorCode::ROW {
            let rowid = scan.column_int64(self.db, 0);
            let mut buf = Vec::new();
            rc = self.ix().begin_write(false, rowid);
            for i_col in 0..n_col {
                if rc != ErrorCode::OK {
                    break;
                }
                let mut sz = 0;
                if !self.cfg.unindexed[i_col] {
                    let mut v = scan.column_value(self.db, i_col as i32 + 1);
                    let (text, loc) = if self.cfg.e_content == CONTENT_EXTERNAL
                        && self.cfg.is_locale_value(&mut v)
                    {
                        match decode_locale_value(&mut v) {
                            Ok((t, l)) => (Some(t), Some(l)),
                            Err(e) => {
                                rc = e;
                                (None, None)
                            }
                        }
                    } else {
                        let t = v.value_text(crate::utf::Encoding::Utf8).map(<[u8]>::to_vec);
                        let l = if self.cfg.b_locale {
                            scan.column_text(self.db, (i_col + 1 + n_col) as i32)
                        } else {
                            None
                        };
                        (t, l)
                    };
                    if rc == ErrorCode::OK {
                        self.cfg.set_locale(loc.as_deref());
                        let (r, s) = self.tokenize_into_index(i_col as i32, text.as_deref());
                        rc = r;
                        sz = s;
                        self.cfg.set_locale(None);
                    }
                }
                super::append_varint(&mut buf, i64::from(sz));
                self.s.total_size[i_col] += i64::from(sz);
            }
            self.s.n_total_row += 1;
            if rc == ErrorCode::OK {
                rc = self.insert_docsize(rowid, &buf);
            }
        }
        let rc2 = scan.reset(self.db);
        self.s.stmts[stmt::SCAN] = Some(scan);
        if rc == ErrorCode::OK {
            rc = rc2;
        }
        if rc == ErrorCode::OK {
            rc = self.save_totals();
        }
        rc
    }

    /// `sqlite3Fts5StorageOptimize`
    pub(crate) fn optimize(&mut self) -> ErrorCode {
        self.ix().optimize()
    }

    /// `sqlite3Fts5StorageMerge`
    pub(crate) fn merge(&mut self, n: i32) -> ErrorCode {
        self.ix().merge_cmd(n)
    }

    /// `sqlite3Fts5StorageReset`
    pub(crate) fn reset(&mut self) -> ErrorCode {
        self.ix().reset()
    }

    /// `fts5StorageNewRowid`
    fn new_rowid(&mut self) -> Result<i64, ErrorCode> {
        if !self.cfg.b_columnsize {
            return Err(ErrorCode::MISMATCH);
        }
        let rc = self.get(stmt::REPLACE_DOCSIZE);
        if rc != ErrorCode::OK {
            return Err(rc);
        }
        let db = &mut *self.db;
        let st = self.s.stmts[stmt::REPLACE_DOCSIZE].as_mut().expect("p");
        st.bind_null(db, 1);
        st.bind_null(db, 2);
        step(st, db);
        let rc = st.reset(db);
        if rc != ErrorCode::OK {
            return Err(rc);
        }
        Ok(db.last_rowid)
    }

    /// `sqlite3Fts5StorageContentInsert`: the rowid of the new row.
    pub(crate) fn content_insert(
        &mut self,
        b_replace: bool,
        ap_val: &mut [Mem],
    ) -> Result<i64, ErrorCode> {
        let c_content = self.cfg.e_content;
        if c_content != CONTENT_NORMAL && c_content != CONTENT_UNINDEXED {
            if ap_val[1].value_type() == datatype::INTEGER {
                return Ok(ap_val[1].int_value());
            }
            return self.new_rowid();
        }
        let e = stmt::INSERT_CONTENT + usize::from(b_replace);
        let mut rc = self.get(e);
        if rc != ErrorCode::OK {
            return Err(rc);
        }
        let n_col = self.cfg.cols.len();
        let mut ins = self.s.stmts[e].take().expect("prepared");
        ins.clear_bindings(self.db);
        ins.bind_value(self.db, 1, &ap_val[1]);
        let mut i = 2;
        while rc == ErrorCode::OK && i <= n_col + 1 {
            let b_unindexed = self.cfg.unindexed[i - 2];
            if c_content == CONTENT_NORMAL || b_unindexed {
                if let (true, Some(sr)) = (ap_val[i].nochange(), self.s.saved_row.as_mut()) {
                    let v = sr.column_value(self.db, i as i32 - 1);
                    if self.cfg.b_locale && !b_unindexed {
                        let lv = sr.column_value(self.db, (n_col + i - 1) as i32);
                        ins.bind_value(self.db, (n_col + i) as i32, &lv);
                    }
                    rc = ins.bind_value(self.db, i as i32, &v);
                } else if self.cfg.is_locale_value(&mut ap_val[i]) {
                    match decode_locale_value(&mut ap_val[i]) {
                        Ok((t, l)) => {
                            ins.bind_text(self.db, i as i32, &t);
                            if !b_unindexed {
                                ins.bind_text(self.db, (n_col + i) as i32, &l);
                            }
                        }
                        Err(e2) => rc = e2,
                    }
                } else {
                    rc = ins.bind_value(self.db, i as i32, &ap_val[i]);
                }
            }
            i += 1;
        }
        if rc == ErrorCode::OK {
            step(&mut ins, self.db);
            rc = ins.reset(self.db);
        }
        self.s.stmts[e] = Some(ins);
        let r = self.db.last_rowid;
        if rc == ErrorCode::OK {
            Ok(r)
        } else {
            Err(rc)
        }
    }

    /// `sqlite3Fts5StorageIndexInsert`
    pub(crate) fn index_insert(&mut self, ap_val: &mut [Mem], rowid: i64) -> ErrorCode {
        let mut buf = Vec::new();
        let mut rc = self.load_totals(true);
        if rc == ErrorCode::OK {
            rc = self.ix().begin_write(false, rowid);
        }
        let n_col = self.cfg.cols.len();
        for i_col in 0..n_col {
            if rc != ErrorCode::OK {
                break;
            }
            let mut sz = 0;
            if !self.cfg.unindexed[i_col] {
                let mut loc: Option<Vec<u8>> = None;
                let mut v;
                if let (Some(sr), true) = (self.s.saved_row.as_mut(), ap_val[i_col + 2].nochange())
                {
                    v = sr.column_value(self.db, i_col as i32 + 1);
                    if self.cfg.e_content == CONTENT_NORMAL && self.cfg.b_locale {
                        loc = sr.column_text(self.db, (i_col + 1 + n_col) as i32);
                    }
                } else {
                    v = ap_val[i_col + 2].clone();
                }
                let text;
                if self.cfg.b_locale && self.cfg.is_locale_value(&mut v) {
                    match decode_locale_value(&mut v) {
                        Ok((t, l)) => {
                            text = Some(t);
                            loc = Some(l);
                        }
                        Err(e) => {
                            rc = e;
                            text = None;
                        }
                    }
                } else {
                    text = v.value_text(crate::utf::Encoding::Utf8).map(<[u8]>::to_vec);
                }
                if rc == ErrorCode::OK {
                    self.cfg.set_locale(loc.as_deref());
                    let (r, s) = self.tokenize_into_index(i_col as i32, text.as_deref());
                    rc = r;
                    sz = s;
                    self.cfg.set_locale(None);
                }
            }
            super::append_varint(&mut buf, i64::from(sz));
            self.s.total_size[i_col] += i64::from(sz);
        }
        self.s.n_total_row += 1;
        if rc == ErrorCode::OK {
            rc = self.insert_docsize(rowid, &buf);
        }
        rc
    }

    /// `fts5StorageCount`
    fn count(&mut self, suffix: &[u8]) -> Result<i64, ErrorCode> {
        let sql = mprintf(
            b"SELECT count(*) FROM %Q.'%q_%s'",
            &[
                Arg::from(&self.cfg.z_db[..]),
                Arg::from(&self.cfg.z_name[..]),
                Arg::from(suffix),
            ],
        );
        match self.db.prepare_v2(&sql) {
            Ok((Some(mut st), _)) => {
                let mut n = 0;
                if step(&mut st, self.db) == ErrorCode::ROW {
                    n = st.column_int64(self.db, 0);
                }
                let rc = st.finalize(self.db);
                if rc == ErrorCode::OK {
                    Ok(n)
                } else {
                    Err(rc)
                }
            }
            Ok((None, _)) => Ok(0),
            Err(rc) => Err(rc),
        }
    }

    /// `sqlite3Fts5StorageIntegrity`
    pub(crate) fn integrity(&mut self, i_arg: i32) -> ErrorCode {
        let n_col = self.cfg.cols.len();
        let mut rc = ErrorCode::OK;
        let mut total = vec![0i64; n_col];
        let mut col_size = vec![0i32; n_col];
        let mut cksum: u64 = 0;
        let b_use_cksum = self.cfg.e_content == CONTENT_NORMAL
            || (self.cfg.e_content == CONTENT_EXTERNAL && i_arg != 0);
        if b_use_cksum {
            rc = self.get(stmt::SCAN);
            if rc == ErrorCode::OK {
                let mut scan = self.s.stmts[stmt::SCAN].take().expect("prepared");
                while step(&mut scan, self.db) == ErrorCode::ROW {
                    let rowid = scan.column_int64(self.db, 0);
                    if self.cfg.b_columnsize {
                        rc = self.docsize(rowid, &mut col_size);
                    }
                    let mut termset: Option<Termset> = None;
                    if rc == ErrorCode::OK && self.cfg.e_detail == DETAIL_NONE {
                        termset = Some(Termset::default());
                    }
                    for i in 0..n_col {
                        if rc != ErrorCode::OK {
                            break;
                        }
                        if self.cfg.unindexed[i] {
                            continue;
                        }
                        let mut v = scan.column_value(self.db, i as i32 + 1);
                        let (text, loc) = if self.cfg.e_content == CONTENT_EXTERNAL
                            && self.cfg.is_locale_value(&mut v)
                        {
                            match decode_locale_value(&mut v) {
                                Ok((t, l)) => (Some(t), Some(l)),
                                Err(e) => {
                                    rc = e;
                                    (None, None)
                                }
                            }
                        } else {
                            let l = if self.cfg.e_content == CONTENT_NORMAL && self.cfg.b_locale {
                                scan.column_text(self.db, (i + 1 + n_col) as i32)
                            } else {
                                None
                            };
                            (
                                v.value_text(crate::utf::Encoding::Utf8).map(<[u8]>::to_vec),
                                l,
                            )
                        };
                        if rc == ErrorCode::OK && self.cfg.e_detail == DETAIL_COLUMNS {
                            termset = Some(Termset::default());
                        }
                        let mut sz_col = 0i32;
                        if rc == ErrorCode::OK {
                            self.cfg.set_locale(loc.as_deref());
                            let mut ts = termset.as_mut();
                            let i_col = i as i32;
                            rc = self.cfg.tokenize_with(
                                TOKENIZE_DOCUMENT,
                                text.as_deref(),
                                &mut |cfg, tflags, tok, _, _| {
                                    // fts5StorageIntegrityCallback
                                    let tok = &tok[..tok.len().min(MAX_TOKEN_SIZE)];
                                    if tflags & TOKEN_COLOCATED == 0 || sz_col == 0 {
                                        sz_col += 1;
                                    }
                                    let (i_pos, c) = match cfg.e_detail {
                                        DETAIL_FULL => (sz_col - 1, i_col),
                                        DETAIL_COLUMNS => (i_col, 0),
                                        _ => (0, 0),
                                    };
                                    let mut add = |idx: i32, t: &[u8]| {
                                        ts.as_mut().is_some_and(|ts| ts.add(idx, t))
                                    };
                                    if !add(0, tok) {
                                        cksum ^= super::index::entry_cksum(rowid, c, i_pos, 0, tok);
                                    }
                                    for (ii, &n_char) in cfg.prefix.iter().enumerate() {
                                        let nb =
                                            super::index::charlen_to_bytelen(tok, n_char as usize);
                                        if nb != 0 && !add(ii as i32 + 1, &tok[..nb]) {
                                            cksum ^= super::index::entry_cksum(
                                                rowid,
                                                c,
                                                i_pos,
                                                ii as i32 + 1,
                                                &tok[..nb],
                                            );
                                        }
                                    }
                                    ErrorCode::OK
                                },
                            );
                            self.cfg.set_locale(None);
                        }
                        if rc == ErrorCode::OK && self.cfg.b_columnsize && sz_col != col_size[i] {
                            rc = ErrorCode::CORRUPT_VTAB;
                        }
                        total[i] += i64::from(sz_col);
                        if self.cfg.e_detail == DETAIL_COLUMNS {
                            termset = None;
                        }
                    }
                    if self.cfg.e_detail != DETAIL_NONE {
                        termset = None;
                    }
                    let _ = termset;
                    if rc != ErrorCode::OK {
                        break;
                    }
                }
                let rc2 = scan.reset(self.db);
                self.s.stmts[stmt::SCAN] = Some(scan);
                if rc == ErrorCode::OK {
                    rc = rc2;
                }
            }
            if rc == ErrorCode::OK {
                rc = self.load_totals(false);
                for (i, t) in total.iter().enumerate().take(n_col) {
                    if rc == ErrorCode::OK && self.s.total_size[i] != *t {
                        rc = ErrorCode::CORRUPT_VTAB;
                    }
                }
            }
            if rc == ErrorCode::OK && self.cfg.e_content == CONTENT_NORMAL {
                match self.count(b"content") {
                    Ok(n) => {
                        if n != self.s.n_total_row {
                            rc = ErrorCode::CORRUPT_VTAB;
                        }
                    }
                    Err(e) => rc = e,
                }
            }
            if rc == ErrorCode::OK && self.cfg.b_columnsize {
                match self.count(b"docsize") {
                    Ok(n) => {
                        if n != self.s.n_total_row {
                            rc = ErrorCode::CORRUPT_VTAB;
                        }
                    }
                    Err(e) => rc = e,
                }
            }
        }
        if rc == ErrorCode::OK {
            rc = self.ix().integrity_check(cksum, b_use_cksum);
        }
        rc
    }

    /// `sqlite3Fts5StorageStmt`: lend statement `e` (a scan or lookup) to
    /// a cursor.
    pub(crate) fn take_stmt(
        &mut self,
        e: usize,
    ) -> Result<Statement, (ErrorCode, Option<Vec<u8>>)> {
        self.get_stmt(e, true)?;
        Ok(self.s.stmts[e].take().expect("prepared"))
    }

    /// `sqlite3Fts5StorageStmtRelease`
    pub(crate) fn release_stmt(&mut self, e: usize, mut st: Statement) {
        if self.s.stmts[e].is_none() {
            st.reset(self.db);
            self.s.stmts[e] = Some(st);
        } else {
            st.finalize(self.db);
        }
    }

    /// `sqlite3Fts5StorageDocsize`
    pub(crate) fn docsize(&mut self, rowid: i64, a_col: &mut [i32]) -> ErrorCode {
        let rc = self.get(stmt::LOOKUP_DOCSIZE);
        if rc != ErrorCode::OK {
            return rc;
        }
        let db = &mut *self.db;
        let st = self.s.stmts[stmt::LOOKUP_DOCSIZE].as_mut().expect("p");
        let mut corrupt = true;
        st.bind_int64(db, 1, rowid);
        if step(st, db) == ErrorCode::ROW {
            let blob = st.column_blob(db, 0).unwrap_or_default();
            if !decode_size_array(a_col, &blob) {
                corrupt = false;
            }
        }
        let rc = st.reset(db);
        if corrupt && rc == ErrorCode::OK {
            return ErrorCode::CORRUPT_VTAB;
        }
        rc
    }

    /// `sqlite3Fts5StorageSize`
    pub(crate) fn size(&mut self, i_col: i32, n_token: &mut i64) -> ErrorCode {
        let rc = self.load_totals(false);
        if rc != ErrorCode::OK {
            return rc;
        }
        *n_token = 0;
        if i_col < 0 {
            *n_token = self.s.total_size.iter().sum();
        } else if (i_col as usize) < self.cfg.cols.len() {
            *n_token = self.s.total_size[i_col as usize];
        } else {
            return ErrorCode::RANGE;
        }
        ErrorCode::OK
    }

    /// `sqlite3Fts5StorageRowCount`
    pub(crate) fn row_count(&mut self, n_row: &mut i64) -> ErrorCode {
        let rc = self.load_totals(false);
        if rc != ErrorCode::OK {
            return rc;
        }
        *n_row = self.s.n_total_row;
        if self.s.n_total_row <= 0 {
            return ErrorCode::CORRUPT_VTAB;
        }
        ErrorCode::OK
    }

    /// `sqlite3Fts5StorageSync`
    pub(crate) fn sync(&mut self) -> ErrorCode {
        let last = self.db.last_rowid;
        let mut rc = ErrorCode::OK;
        if self.s.b_totals_valid {
            rc = self.save_totals();
            if rc == ErrorCode::OK {
                self.s.b_totals_valid = false;
            }
        }
        if rc == ErrorCode::OK {
            rc = self.ix().sync();
        }
        self.db.last_rowid = last;
        rc
    }

    /// `sqlite3Fts5StorageRollback`
    pub(crate) fn rollback(&mut self) -> ErrorCode {
        self.s.b_totals_valid = false;
        self.ix().rollback()
    }

    /// `sqlite3Fts5StorageConfigValue`
    pub(crate) fn config_value(&mut self, key: &[u8], val: Option<&Mem>, i_val: i32) -> ErrorCode {
        let mut rc = self.get(stmt::REPLACE_CONFIG);
        if rc == ErrorCode::OK {
            let db = &mut *self.db;
            let st = self.s.stmts[stmt::REPLACE_CONFIG].as_mut().expect("p");
            st.bind_text(db, 1, key);
            match val {
                Some(v) => {
                    st.bind_value(db, 2, v);
                }
                None => {
                    st.bind_int(db, 2, i_val);
                }
            }
            step(st, db);
            rc = st.reset(db);
            st.bind_null(db, 1);
        }
        if rc == ErrorCode::OK && val.is_some() {
            let new = self.cfg.i_cookie + 1;
            rc = self.ix().set_cookie(new);
            if rc == ErrorCode::OK {
                self.cfg.i_cookie = new;
            }
        }
        rc
    }
}

const _: i32 = CONTENT_NONE;
