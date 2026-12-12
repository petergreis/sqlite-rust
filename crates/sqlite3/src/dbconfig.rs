//! `sqlite3_db_config` and `sqlite3_limit` (`main.c`).

use crate::connection::{flags, limit, Connection};
use crate::error::ErrorCode;

/// The `SQLITE_DBCONFIG_*` options.
pub mod op {
    #![allow(missing_docs)]
    pub const MAINDBNAME: i32 = 1000;
    pub const LOOKASIDE: i32 = 1001;
    pub const ENABLE_FKEY: i32 = 1002;
    pub const ENABLE_TRIGGER: i32 = 1003;
    pub const ENABLE_FTS3_TOKENIZER: i32 = 1004;
    pub const ENABLE_LOAD_EXTENSION: i32 = 1005;
    pub const NO_CKPT_ON_CLOSE: i32 = 1006;
    pub const ENABLE_QPSG: i32 = 1007;
    pub const TRIGGER_EQP: i32 = 1008;
    pub const RESET_DATABASE: i32 = 1009;
    pub const DEFENSIVE: i32 = 1010;
    pub const WRITABLE_SCHEMA: i32 = 1011;
    pub const LEGACY_ALTER_TABLE: i32 = 1012;
    pub const DQS_DML: i32 = 1013;
    pub const DQS_DDL: i32 = 1014;
    pub const ENABLE_VIEW: i32 = 1015;
    pub const LEGACY_FILE_FORMAT: i32 = 1016;
    pub const TRUSTED_SCHEMA: i32 = 1017;
    pub const STMT_SCANSTATUS: i32 = 1018;
    pub const REVERSE_SCANORDER: i32 = 1019;
    pub const ENABLE_ATTACH_CREATE: i32 = 1020;
    pub const ENABLE_ATTACH_WRITE: i32 = 1021;
    pub const ENABLE_COMMENTS: i32 = 1022;
    pub const FP_DIGITS: i32 = 1023;
}

/// The connection flag (or flags) behind each on/off option (`aFlagOp`).
const FLAG_OPS: [(i32, u64); 21] = [
    (op::ENABLE_FKEY, flags::FOREIGN_KEYS),
    (op::ENABLE_TRIGGER, flags::ENABLE_TRIGGER),
    (op::ENABLE_VIEW, flags::ENABLE_VIEW),
    (op::ENABLE_FTS3_TOKENIZER, 0x0040_0000),
    (op::ENABLE_LOAD_EXTENSION, 0x0001_0000),
    (op::NO_CKPT_ON_CLOSE, flags::NO_CKPT_ON_CLOSE),
    (op::ENABLE_QPSG, 0x0080_0000),
    (op::TRIGGER_EQP, flags::TRIGGER_EQP),
    (op::RESET_DATABASE, flags::RESET_DATABASE),
    (op::DEFENSIVE, flags::DEFENSIVE),
    (
        op::WRITABLE_SCHEMA,
        flags::WRITE_SCHEMA | flags::NO_SCHEMA_ERROR,
    ),
    (op::LEGACY_ALTER_TABLE, flags::LEGACY_ALTER),
    (op::DQS_DDL, flags::DQS_DDL),
    (op::DQS_DML, flags::DQS_DML),
    (op::LEGACY_FILE_FORMAT, flags::LEGACY_FILE_FMT),
    (op::TRUSTED_SCHEMA, flags::TRUSTED_SCHEMA),
    (op::STMT_SCANSTATUS, 0x0000_0400),
    (op::REVERSE_SCANORDER, flags::REVERSE_ORDER),
    (op::ENABLE_ATTACH_CREATE, flags::ATTACH_CREATE),
    (op::ENABLE_ATTACH_WRITE, flags::ATTACH_WRITE),
    (op::ENABLE_COMMENTS, flags::COMMENTS),
];

impl Connection {
    /// `sqlite3_db_config` for an on/off option (`SQLITE_DBCONFIG_ENABLE_FKEY`,
    /// ...) or `SQLITE_DBCONFIG_FP_DIGITS`: set it to `arg` (for an on/off
    /// option, a negative `arg` leaves it as it is; for FP_DIGITS, a value
    /// outside 4..=23 does) and return its value.  `SQLITE_ERROR` for an
    /// unknown option.
    pub fn db_config(&mut self, op: i32, arg: i32) -> Result<i32, ErrorCode> {
        if op == op::FP_DIGITS {
            if arg > 3 && arg < 24 {
                self.n_fp_digit = arg as u8;
            }
            return Ok(i32::from(self.n_fp_digit));
        }
        if op == op::LOOKASIDE {
            // (There is no lookaside allocator: setupLookaside with no
            // memory succeeds.)
            return Ok(0);
        }
        let Some(&(_, mask)) = FLAG_OPS.iter().find(|(o, _)| *o == op) else {
            return Err(ErrorCode::ERROR);
        };
        let old = self.flags;
        if arg > 0 {
            self.flags |= mask;
        } else if arg == 0 {
            self.flags &= !mask;
        }
        if old != self.flags {
            self.expire_prepared_statements(0);
        }
        Ok(i32::from(self.flags & mask != 0))
    }

    /// `sqlite3_db_config(SQLITE_DBCONFIG_MAINDBNAME)`: the name the main
    /// database goes by.
    pub fn set_main_db_name(&mut self, name: &str) {
        self.dbs[0].name = name.to_string();
    }

    /// `sqlite3_limit`: limit `id` (`SQLITE_LIMIT_*`) set to `new_limit`
    /// (at most its hard limit; a negative one leaves it); the old value,
    /// or -1 for an unknown limit.
    pub fn limit_api(&mut self, id: i32, new_limit: i32) -> i32 {
        let Ok(i) = usize::try_from(id) else {
            return -1;
        };
        if i >= limit::N {
            return -1;
        }
        self.set_limit(i, new_limit)
    }
}

impl Connection {
    /// `sqlite3DbNameToBtree`: the index of database `z_db_name` (`None`:
    /// main), if it is open.
    fn db_name_to_index(&self, z_db_name: Option<&str>) -> Option<usize> {
        let i = match z_db_name {
            Some(z) => crate::sql::build::find_db_name(self, z.as_bytes())?,
            None => 0,
        };
        self.dbs[i].bt.is_some().then_some(i)
    }

    /// `sqlite3_changes64`: the rows the last INSERT, UPDATE or DELETE
    /// changed.
    pub fn changes(&self) -> i64 {
        self.n_change
    }

    /// `sqlite3_total_changes64`: the rows changed since the connection
    /// opened.
    pub fn total_changes(&self) -> i64 {
        self.n_total_change
    }

    /// `sqlite3_last_insert_rowid`
    pub fn last_insert_rowid(&self) -> i64 {
        self.last_rowid
    }

    /// `sqlite3_set_last_insert_rowid`
    pub fn set_last_insert_rowid(&mut self, rowid: i64) {
        self.last_rowid = rowid;
    }

    /// `sqlite3_get_autocommit`: whether no transaction is open.
    pub fn get_autocommit(&self) -> bool {
        self.auto_commit
    }

    /// `sqlite3_db_filename`: the full path of database `z_db_name`
    /// (`None`: main); empty for an in-memory or temporary one.  `None` if
    /// there is no such database.
    pub fn db_filename(&self, z_db_name: Option<&str>) -> Option<Vec<u8>> {
        let i = self.db_name_to_index(z_db_name)?;
        let pager = self.dbs[i].bt.as_ref()?.pager();
        Some(if pager.is_mem_db() || pager.vfs().name() == "memdb" {
            Vec::new()
        } else {
            pager.filename().path.clone()
        })
    }

    /// The URI parameters of database `z_db_name`'s file name
    /// (`sqlite3_uri_parameter` on `sqlite3_db_filename`).
    pub fn db_uri_parameter(&self, z_db_name: Option<&str>, key: &str) -> Option<Vec<u8>> {
        let i = self.db_name_to_index(z_db_name)?;
        let pager = self.dbs[i].bt.as_ref()?.pager();
        pager
            .filename()
            .uri_parameter(key.as_bytes())
            .map(<[u8]>::to_vec)
    }

    /// `sqlite3_db_readonly`: 1 if database `z_db_name` is read-only, 0 if
    /// not, -1 if there is no such database.
    pub fn db_readonly(&self, z_db_name: Option<&str>) -> i32 {
        match self.db_name_to_index(z_db_name) {
            Some(i) => i32::from(self.dbs[i].bt.as_ref().is_some_and(|b| b.is_readonly())),
            None => -1,
        }
    }

    /// `sqlite3_db_name`: the name of database `n` (0 is main, 1 temp).
    pub fn db_name(&self, n: i32) -> Option<&str> {
        usize::try_from(n)
            .ok()
            .and_then(|n| self.dbs.get(n))
            .map(|d| d.name.as_str())
    }

    /// `sqlite3_txn_state`: the transaction state (`SQLITE_TXN_NONE`,
    /// `_READ`, `_WRITE`) of database `z_schema`, or the highest of all
    /// (`None`); -1 for no such database.
    pub fn txn_state(&self, z_schema: Option<&str>) -> i32 {
        let (from, to) = match z_schema {
            Some(z) => match crate::sql::build::find_db_name(self, z.as_bytes()) {
                Some(i) => (i, i),
                None => return -1,
            },
            None => (0, self.dbs.len() - 1),
        };
        (from..=to)
            .map(|i| {
                self.dbs[i]
                    .bt
                    .as_ref()
                    .map_or(0, |b| i32::from(b.txn_state()))
            })
            .max()
            .unwrap_or(-1)
    }

    /// `sqlite3_db_cacheflush`: write the dirty pages of each database in
    /// a write transaction (`SQLITE_BUSY` if one could not be).
    pub fn db_cacheflush(&mut self) -> ErrorCode {
        let mut seen_busy = false;
        for d in &mut self.dbs {
            let Some(bt) = d.bt.as_mut() else { continue };
            if bt.txn_state() == crate::btree::trans::WRITE {
                match bt.pager_mut().flush() {
                    Ok(()) => {}
                    Err(ErrorCode::BUSY) => seen_busy = true,
                    Err(rc) => return rc,
                }
            }
        }
        if seen_busy {
            ErrorCode::BUSY
        } else {
            ErrorCode::OK
        }
    }

    /// `sqlite3_db_release_memory`: free the page caches' unused pages.
    pub fn db_release_memory(&mut self) {
        for d in &mut self.dbs {
            if let Some(bt) = d.bt.as_mut() {
                bt.pager_mut().shrink();
            }
        }
    }
}

/// What [`Connection::table_column_metadata`] tells of a column.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ColumnMetadata {
    /// The declared type (`None` if there is none).
    pub data_type: Option<Vec<u8>>,
    /// The collation (BINARY if none is declared).
    pub coll_seq: Vec<u8>,
    /// Whether it has a NOT NULL constraint.
    pub not_null: bool,
    /// Whether it is part of the PRIMARY KEY.
    pub primary_key: bool,
    /// Whether it is the AUTOINCREMENT rowid.
    pub autoinc: bool,
}

impl Connection {
    /// `sqlite3_table_column_metadata`: what is declared of column
    /// `z_column` of table `z_table` in database `z_db` (`None`: the first
    /// that has it); with no column, whether the table exists (the rowid's
    /// metadata).  On error the code (the message is the connection's).
    pub fn table_column_metadata(
        &mut self,
        z_db: Option<&str>,
        z_table: &str,
        z_column: Option<&str>,
    ) -> Result<ColumnMetadata, ErrorCode> {
        use crate::sql::schema::{colflag, column_coll, column_type, tf};
        let mut out = Err(None);
        let rc = match crate::sql::prepare::init(self) {
            Err((rc, m)) => {
                out = Err(m);
                rc
            }
            Ok(()) => {
                let tab = crate::sql::build::find_table(
                    self,
                    z_table.as_bytes(),
                    z_db.map(str::as_bytes),
                )
                .filter(|t| !t.is_view());
                if let Some(t) = tab {
                    let col = match z_column {
                        None => Some(None),
                        Some(c) => match t.column_index(c.as_bytes()) {
                            Some(i) => Some(Some(i)),
                            None if t.has_rowid()
                                && crate::sql::resolve::is_rowid(c.as_bytes()) =>
                            {
                                Some(usize::try_from(t.i_pkey).ok())
                            }
                            None => None,
                        },
                    };
                    if let Some(col) = col {
                        let mut md = ColumnMetadata::default();
                        match col {
                            Some(i) => {
                                let c = &t.cols[i];
                                let ty = column_type(c, b"");
                                md.data_type = (!ty.is_empty()).then(|| ty.to_vec());
                                md.coll_seq =
                                    column_coll(c).map(<[u8]>::to_vec).unwrap_or_default();
                                md.not_null = c.not_null != 0;
                                md.primary_key = c.col_flags & colflag::PRIMKEY != 0;
                                md.autoinc = i64::from(t.i_pkey) == i as i64
                                    && t.tab_flags & tf::AUTOINCREMENT != 0;
                            }
                            None => {
                                md.data_type = Some(b"INTEGER".to_vec());
                                md.primary_key = true;
                            }
                        }
                        if md.coll_seq.is_empty() {
                            md.coll_seq = b"BINARY".to_vec();
                        }
                        out = Ok(md);
                    }
                }
                ErrorCode::OK
            }
        };
        match out {
            Ok(md) => {
                self.error(ErrorCode::OK);
                Ok(md)
            }
            Err(m) => {
                let (rc, m) = if rc == ErrorCode::OK {
                    (
                        ErrorCode::ERROR,
                        Some(
                            format!(
                                "no such table column: {z_table}.{}",
                                z_column.unwrap_or("(null)")
                            )
                            .into_bytes(),
                        ),
                    )
                } else {
                    (rc, m)
                };
                match m {
                    Some(m) => self.error_with_msg(rc, &m),
                    None => self.error(rc),
                }
                Err(self.api_exit(rc))
            }
        }
    }
}
