//! Opening and closing connections, and running SQL through them (the core
//! of `main.c`, `prepare.c`'s `sqlite3_prepare*` and `legacy.c`'s
//! `sqlite3_exec`).

use std::sync::Arc;

use crate::btree::{Btree, DbConfig};
use crate::connection::{Connection, PreparerHook, flags};
use crate::error::ErrorCode;
use crate::os::{FileName, OpenFlags};
use crate::sql::prepare::{SqlPreparer, prepare};
use crate::utf::Encoding;
use crate::vdbe::api::prep;
use crate::vdbe::{Statement, Step};

/// The callback of [`Connection::exec`]: a row's values as text (`None`
/// for NULL) and the column names; false stops the call.
pub type ExecCallback<'a> = dyn FnMut(&[Option<Vec<u8>>], &[Vec<u8>]) -> bool + 'a;

/// `SQLITE_DEFAULT_SYNCHRONOUS`
const DEFAULT_SYNCHRONOUS: u8 = 2;
/// `PAGER_SYNCHRONOUS_OFF`
const PAGER_SYNCHRONOUS_OFF: u8 = 1;

/// The connection flags a new connection has (`openDatabase`).
pub const DEFAULT_FLAGS: u64 = flags::SHORT_COL_NAMES
    | flags::ENABLE_TRIGGER
    | flags::ENABLE_VIEW
    | flags::CACHE_SPILL
    | flags::ATTACH_CREATE
    | flags::ATTACH_WRITE
    | flags::COMMENTS
    | flags::TRUSTED_SCHEMA
    | flags::DQS_DML
    | flags::DQS_DDL
    | flags::AUTO_INDEX;

/// The b-tree's view of the connection, for database `i_db`.
pub fn db_config(db: &Connection, i_db: usize) -> DbConfig {
    DbConfig {
        cell_size_check: db.flags & flags::CELL_SIZE_CK != 0,
        reset_database: db.flags & flags::RESET_DATABASE != 0,
        writable_schema: crate::sql::build::writable_schema(db),
        pager_flags: (db.flags & 0x38) as u32,
        n_savepoint: db.n_savepoint.max(0) as usize,
        other_readers: db.n_vdbe_read > 1,
        mmap_size: db.sz_mmap,
        safety_level: db.dbs.get(i_db).map_or(0, |d| d.safety_level),
        sync_set: false,
        is_temp_schema: i_db == 1,
        // (sqlite3TempInMemory with SQLITE_TEMP_STORE 1: only PRAGMA
        // temp_store=MEMORY keeps TEMP in memory.)
        temp_in_memory: db.temp_store == 2,
        no_ckpt_on_close: db.flags & flags::NO_CKPT_ON_CLOSE != 0,
        interrupt: Some(db.interrupt.clone()),
        autovac_pages: db.autovac_pages.clone().map(|c| {
            (
                c,
                db.dbs
                    .get(i_db)
                    .map(|d| d.name.as_bytes().to_vec())
                    .unwrap_or_default(),
            )
        }),
    }
}

/// The values a URI parameter may take and the open flags they set, the
/// flags it controls, the highest it may set, and its name.
type UriMode = (&'static [(&'static [u8], u32)], u32, u32, &'static str);

/// `sqlite3GlobalConfig.bOpenUri` (`SQLITE_USE_URI`, 0)
static OPEN_URI_ALWAYS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// `sqlite3_config(SQLITE_CONFIG_URI, on)`: whether every file name that
/// starts "file:" is a URI, as if opened with `SQLITE_OPEN_URI`.
pub fn config_uri(on: bool) {
    OPEN_URI_ALWAYS.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// `sqlite3GlobalConfig.bUseCis` (`SQLITE_ALLOW_COVERING_INDEX_SCAN`, 1)
static USE_CIS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// `sqlite3_config(SQLITE_CONFIG_COVERING_INDEX_SCAN, on)`: may a full
/// scan read a covering index instead of the table?
pub fn config_covering_index_scan(on: bool) {
    USE_CIS.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// `sqlite3GlobalConfig.bUseCis`
pub fn covering_index_scan() -> bool {
    USE_CIS.load(std::sync::atomic::Ordering::Relaxed)
}

/// `sqlite3ParseUri`: split `uri` into the file name and its query
/// parameters, if it is a URI (`file:...`, with `SQLITE_OPEN_URI` in
/// `flags` or [`config_uri`] on), applying the `mode` and `cache` parameters to `flags`; and
/// find its VFS (`vfs=` or `default_vfs`).  On error, the code and message.
pub fn parse_uri(
    default_vfs: Option<&str>,
    uri: &[u8],
    flags: &mut u32,
) -> Result<(Arc<dyn crate::os::Vfs>, FileName), (ErrorCode, String)> {
    const OPEN_URI: u32 = 0x40;
    let mut f = *flags;
    let mut z_vfs: Option<Vec<u8>> = default_vfs.map(|v| v.as_bytes().to_vec());
    let name;
    if (f & OPEN_URI != 0 || OPEN_URI_ALWAYS.load(std::sync::atomic::Ordering::Relaxed))
        && uri.len() >= 5
        && &uri[..5] == b"file:"
    {
        f |= OPEN_URI;
        let at = |i: usize| uri.get(i).copied().unwrap_or(0);
        let mut i_in = 5;
        if at(5) == b'/' && at(6) == b'/' {
            i_in = 7;
            while at(i_in) != 0 && at(i_in) != b'/' {
                i_in += 1;
            }
            if i_in != 7 && (i_in != 16 || &uri[7..16] != b"localhost") {
                *flags = f;
                return Err((
                    ErrorCode::ERROR,
                    format!(
                        "invalid uri authority: {}",
                        String::from_utf8_lossy(&uri[7..i_in])
                    ),
                ));
            }
        }
        // The decoded text: the path, NUL, then key NUL value NUL ...
        let mut z: Vec<u8> = Vec::with_capacity(uri.len() + 8);
        let mut e_state = 0;
        while at(i_in) != 0 && at(i_in) != b'#' {
            let mut c = at(i_in);
            i_in += 1;
            if c == b'%' && at(i_in).is_ascii_hexdigit() && at(i_in + 1).is_ascii_hexdigit() {
                let hex = |b: u8| (b as char).to_digit(16).unwrap_or(0) as u8;
                let octet = (hex(at(i_in)) << 4) + hex(at(i_in + 1));
                i_in += 2;
                if octet == 0 {
                    // A %00 ends the current part.
                    loop {
                        let c = at(i_in);
                        if c == 0
                            || c == b'#'
                            || (e_state == 0 && c == b'?')
                            || (e_state == 1 && (c == b'=' || c == b'&'))
                            || (e_state == 2 && c == b'&')
                        {
                            break;
                        }
                        i_in += 1;
                    }
                    continue;
                }
                c = octet;
            } else if e_state == 1 && (c == b'&' || c == b'=') {
                if z.last() == Some(&0) {
                    // An empty key: skip to the next parameter.
                    while at(i_in) != 0 && at(i_in) != b'#' && at(i_in - 1) != b'&' {
                        i_in += 1;
                    }
                    continue;
                }
                if c == b'&' {
                    z.push(0);
                } else {
                    e_state = 2;
                }
                c = 0;
            } else if (e_state == 0 && c == b'?') || (e_state == 2 && c == b'&') {
                c = 0;
                e_state = 1;
            }
            z.push(c);
        }
        if e_state == 1 {
            z.push(0);
        }
        z.extend_from_slice(&[0, 0, 0, 0]);
        // Split it up.
        let mut parts = z.split(|&b| b == 0);
        let path = parts.next().unwrap_or_default().to_vec();
        let mut file = FileName::new(path);
        while let Some(key) = parts.next() {
            if key.is_empty() {
                break;
            }
            let val = parts.next().unwrap_or_default();
            file.params.push((key.to_vec(), val.to_vec()));
        }
        for (key, val) in &file.params {
            if key.as_slice() == b"vfs" {
                z_vfs = Some(val.clone());
                continue;
            }
            let (modes, mask, limit, what): UriMode = match key.as_slice() {
                b"cache" => (
                    &[(b"shared", 0x0002_0000), (b"private", 0x0004_0000)],
                    0x0006_0000,
                    0x0006_0000,
                    "cache",
                ),
                b"mode" => {
                    let mask = 0x01 | 0x02 | 0x04 | 0x80;
                    (
                        &[
                            (b"ro", 0x01),
                            (b"rw", 0x02),
                            (b"rwc", 0x06),
                            (b"memory", 0x80),
                        ],
                        mask,
                        mask & f,
                        "access",
                    )
                }
                _ => continue,
            };
            let Some(&(_, mode)) = modes.iter().find(|(z, _)| *z == val.as_slice()) else {
                *flags = f;
                return Err((
                    ErrorCode::ERROR,
                    format!("no such {what} mode: {}", String::from_utf8_lossy(val)),
                ));
            };
            if mode & !0x80 > limit {
                *flags = f;
                return Err((
                    ErrorCode::PERM,
                    format!("{what} mode not allowed: {}", String::from_utf8_lossy(val)),
                ));
            }
            f = (f & !mask) | mode;
        }
        name = file;
    } else {
        name = FileName::new(uri.to_vec());
        f &= !OPEN_URI;
    }
    *flags = f;
    let z_vfs = z_vfs.map(|v| String::from_utf8_lossy(&v).into_owned());
    match crate::os::vfs_find(z_vfs.as_deref()) {
        Some(v) => Ok((v, name)),
        None => Err((
            ErrorCode::ERROR,
            format!("no such vfs: {}", z_vfs.unwrap_or_default()),
        )),
    }
}

impl Connection {
    /// `sqlite3_open_v2`: open `filename` (`":memory:"` for an in-memory
    /// database, `""` for a private temporary one, or a `file:` URI with
    /// [`OpenFlags::URI`]) with `SQLITE_OPEN_*` `open_flags`.
    pub fn open(filename: &str, open_flags: OpenFlags) -> Result<Connection, (ErrorCode, String)> {
        Connection::open_v2(filename, open_flags, None)
    }

    /// `sqlite3_open_v2` with the name of the VFS to use (`None`: the
    /// default one).
    pub fn open_v2(
        filename: &str,
        open_flags: OpenFlags,
        vfs: Option<&str>,
    ) -> Result<Connection, (ErrorCode, String)> {
        let mut f = open_flags.0;
        if (1u32 << (f & 7)) & 0x46 == 0 {
            return Err((ErrorCode::MISUSE, ErrorCode::MISUSE.errstr().into()));
        }
        // (The flags only the VFS layer may give.)
        f &= !(0x0000_0008 // DELETEONCLOSE
            | 0x0000_0010 // EXCLUSIVE
            | 0x0000_0100 // MAIN_DB
            | 0x0000_0200 // TEMP_DB
            | 0x0000_0400 // TRANSIENT_DB
            | 0x0000_0800 // MAIN_JOURNAL
            | 0x0000_1000 // TEMP_JOURNAL
            | 0x0000_2000 // SUBJOURNAL
            | 0x0000_4000 // SUPER_JOURNAL
            | 0x0000_8000 // NOMUTEX
            | 0x0001_0000 // FULLMUTEX
            | 0x0008_0000); // WAL
        let mut db = Connection::new(Encoding::Utf8);
        db.flags = DEFAULT_FLAGS;
        db.open_flags = f;
        db.err_mask = if f & 0x0200_0000 != 0 { u32::MAX } else { 0xff };
        db.limits[crate::connection::limit::WORKER_THREADS] = 0;
        db.dbs[0].safety_level = DEFAULT_SYNCHRONOUS + 1;
        db.dbs[1].safety_level = PAGER_SYNCHRONOUS_OFF;
        // The magic filenames ":localStorage:" and ":sessionStorage:".
        #[cfg(all(unix, feature = "kvvfs"))]
        let filename = match crate::os::kv::magic_filename(filename) {
            Some(uri) => {
                f |= OpenFlags::URI.0;
                uri
            }
            None => filename,
        };
        let (pvfs, name) = parse_uri(vfs, filename.as_bytes(), &mut f)?;
        db.vfs = pvfs;
        // (A kvvfs database keeps its temporary files in memory.)
        if db.vfs.name().eq_ignore_ascii_case("kvvfs") {
            db.temp_store = 2;
        }
        let cfg = db_config(&db, 0);
        let bt = Btree::open(
            db.vfs.clone(),
            Some(&name),
            cfg,
            0,
            OpenFlags(f) | OpenFlags::MAIN_DB,
        );
        let bt = match bt {
            Ok(bt) => bt,
            Err(rc) => {
                let rc = if rc == ErrorCode::IOERR_NOMEM {
                    ErrorCode::NOMEM
                } else {
                    rc
                };
                return Err((rc, rc.errstr().into()));
            }
        };
        let mut bt = bt;
        bt.set_busy_handler(Some(db.btree_busy_handler()));
        db.dbs[0].bt = Some(bt);
        // sqlite3SetTextEncoding(db, SCHEMA_ENC(db)): a new schema is
        // UTF-8 until it is read.
        db.preparer = Some(PreparerHook(Arc::new(SqlPreparer)));
        db.error(ErrorCode::OK);
        // sqlite3RegisterPerConnectionBuiltinFunctions
        crate::sql::func::overload_function(&mut db, "MATCH", 2);
        Ok(db)
    }

    /// `sqlite3_open`: open `filename` for reading and writing, creating it
    /// if need be.
    pub fn open_default(filename: &str) -> Result<Connection, (ErrorCode, String)> {
        Connection::open(filename, OpenFlags::READWRITE | OpenFlags::CREATE)
    }

    /// `sqlite3_open16`: [`Connection::open_default`], and a database not
    /// read yet gets the machine's UTF-16 as its text encoding.
    pub fn open16(filename: &str) -> Result<Connection, (ErrorCode, String)> {
        let mut db = Connection::open_default(filename)?;
        if db.dbs[0].schema.schema_flags & crate::sql::schema::db_flag::SCHEMA_LOADED == 0 {
            let enc = Encoding::UTF16_NATIVE as u8;
            db.dbs[0].schema.enc = enc;
            db.set_text_encoding(enc);
        }
        Ok(db)
    }

    /// `sqlite3_prepare_v2`: compile the first statement of `sql`.  The
    /// statement (`None` if the text holds none) and the rest of the text
    /// (`pzTail`).
    pub fn prepare_v2<'s>(
        &mut self,
        sql: &'s [u8],
    ) -> Result<(Option<Statement>, &'s [u8]), ErrorCode> {
        self.prepare_v3(sql, 0)
    }

    /// `sqlite3_prepare_v3`, with `SQLITE_PREPARE_*` flags.
    pub fn prepare_v3<'s>(
        &mut self,
        sql: &'s [u8],
        prep_flags: u8,
    ) -> Result<(Option<Statement>, &'s [u8]), ErrorCode> {
        self.lock_and_prepare(sql, prep::SAVESQL | (prep_flags & prep::MASK))
    }

    /// The legacy `sqlite3_prepare`: the statement keeps no copy of its
    /// SQL, so it is not prepared again after a schema change (stepping
    /// it then fails with `SQLITE_SCHEMA`), and an error from stepping it
    /// is the generic `SQLITE_ERROR` until it is reset.
    pub fn prepare_legacy<'s>(
        &mut self,
        sql: &'s [u8],
    ) -> Result<(Option<Statement>, &'s [u8]), ErrorCode> {
        self.lock_and_prepare(sql, 0)
    }

    /// `sqlite3_prepare16_v2`: [`Connection::prepare_v2`] for UTF-16 text in
    /// the machine's byte order, which ends at the end of `sql` or at its
    /// first U+0000.  The tail is the byte offset in `sql` of the text after
    /// the statement.
    pub fn prepare16_v2(&mut self, sql: &[u8]) -> Result<(Option<Statement>, usize), ErrorCode> {
        self.prepare16(sql, prep::SAVESQL)
    }

    /// `sqlite3_prepare16_v3`, with `SQLITE_PREPARE_*` flags.
    pub fn prepare16_v3(
        &mut self,
        sql: &[u8],
        prep_flags: u8,
    ) -> Result<(Option<Statement>, usize), ErrorCode> {
        self.prepare16(sql, prep::SAVESQL | (prep_flags & prep::MASK))
    }

    /// The legacy `sqlite3_prepare16` (see [`Connection::prepare_legacy`]).
    pub fn prepare16_legacy(
        &mut self,
        sql: &[u8],
    ) -> Result<(Option<Statement>, usize), ErrorCode> {
        self.prepare16(sql, 0)
    }

    /// `sqlite3Prepare16`: convert to UTF-8, prepare, and find the tail in
    /// the UTF-16 text by counting the characters the statement took.
    fn prepare16(
        &mut self,
        sql: &[u8],
        flags: u8,
    ) -> Result<(Option<Statement>, usize), ErrorCode> {
        let enc = Encoding::UTF16_NATIVE;
        let n = sql
            .chunks_exact(2)
            .position(|u| u == [0, 0])
            .map_or(sql.len() & !1, |k| k * 2);
        let sql16 = &sql[..n];
        let sql8 = crate::utf::utf16_to_8(sql16, enc);
        let (st, tail8) = self.lock_and_prepare(&sql8, flags)?;
        let parsed = sql8.len() - tail8.len();
        let chars = crate::utf::utf8_char_len(&sql8, Some(parsed));
        Ok((st, crate::utf::utf16_byte_len(sql16, chars, enc)))
    }

    /// `sqlite3LockAndPrepare`
    fn lock_and_prepare<'s>(
        &mut self,
        sql: &'s [u8],
        flags: u8,
    ) -> Result<(Option<Statement>, &'s [u8]), ErrorCode> {
        let mut cnt = 0;
        let r = loop {
            match prepare(self, sql, flags, None) {
                Ok((v, tail)) => {
                    let st = v.map(|v| Statement::new(v, self));
                    break Ok((st, &sql[tail..]));
                }
                Err(rc) => {
                    cnt += 1;
                    if rc == ErrorCode::ERROR_RETRY && cnt <= crate::sql::prepare::MAX_PREPARE_RETRY
                    {
                        continue;
                    }
                    if rc == ErrorCode::SCHEMA && cnt == 1 {
                        self.reset_wanted_schemas();
                        continue;
                    }
                    break Err(self.api_exit(rc));
                }
            }
        };
        self.reset_busy_count();
        r
    }

    /// `sqlite3_exec`: run each statement of `sql`, giving `cb` each result
    /// row (the column values as text, and the column names); `cb` returns
    /// false to stop, which ends the call with `SQLITE_ABORT`.  On error,
    /// the code and message.
    pub fn exec(
        &mut self,
        sql: &[u8],
        mut cb: Option<&mut ExecCallback<'_>>,
    ) -> Result<(), (ErrorCode, Vec<u8>)> {
        self.error(ErrorCode::OK);
        let mut z = sql;
        let mut rc = ErrorCode::OK;
        while !z.is_empty() {
            let (st, tail) = match self.prepare_v2(z) {
                Ok(x) => x,
                Err(e) => {
                    rc = e;
                    break;
                }
            };
            let Some(mut st) = st else {
                z = tail;
                continue;
            };
            let n_col = st.column_count();
            let mut names: Option<Vec<Vec<u8>>> = None;
            let mut call_done = false;
            loop {
                match st.step(self) {
                    Ok(Step::Row) => {
                        if let Some(f) = cb.as_deref_mut() {
                            let names = names.get_or_insert_with(|| {
                                (0..n_col)
                                    .map(|i| st.column_name(i).unwrap_or_default())
                                    .collect()
                            });
                            let row: Vec<Option<Vec<u8>>> =
                                (0..n_col).map(|i| st.column_text(self, i)).collect();
                            call_done = true;
                            if !f(&row, names) {
                                let _ = st.finalize(self);
                                self.error(ErrorCode::ABORT);
                                let msg = ErrorCode::ABORT.errstr().as_bytes().to_vec();
                                return Err((ErrorCode::ABORT, msg));
                            }
                        }
                    }
                    Ok(Step::Done) => {
                        // (SQLITE_NullCallback: one call with no row.)
                        if !call_done && n_col > 0 && self.flags & flags::NULL_CALLBACK != 0 {
                            if let Some(f) = cb.as_deref_mut() {
                                let names: Vec<Vec<u8>> = (0..n_col)
                                    .map(|i| st.column_name(i).unwrap_or_default())
                                    .collect();
                                let _ = f(&[], &names);
                            }
                        }
                        rc = st.finalize(self);
                        break;
                    }
                    Err(_) => {
                        rc = st.finalize(self);
                        break;
                    }
                }
            }
            if rc != ErrorCode::OK {
                break;
            }
            z = tail;
            while let Some((&c, rest)) = z.split_first() {
                if !crate::util::ctype::is_space(c) {
                    break;
                }
                z = rest;
            }
        }
        if rc != ErrorCode::OK {
            let msg = self.errmsg();
            return Err((rc, msg));
        }
        Ok(())
    }

    /// `disconnectAllVtab`: [`crate::vtab::VTab::disconnect`] for each
    /// virtual table of the schemas, then each eponymous one.
    fn disconnect_all_vtabs(&mut self) {
        use std::sync::atomic::Ordering;
        let mut all = Vec::new();
        for d in &mut self.dbs {
            let names: Vec<Vec<u8>> = d.schema.vtabs.iter().map(|(n, _)| n.to_vec()).collect();
            for n in names {
                if let Some(v) = d.schema.vtabs.remove(&n) {
                    all.push(v);
                }
            }
        }
        let names: Vec<Vec<u8>> = self.epo_vtabs.iter().map(|(n, _)| n.to_vec()).collect();
        for n in names {
            if let Some(v) = self.epo_vtabs.remove(&n) {
                all.push(v);
            }
        }
        for v in all {
            if v.destroyed.load(Ordering::Relaxed) {
                continue;
            }
            if let Ok(mut g) = v.lock() {
                g.disconnect(self);
            }
        }
    }

    /// `sqlite3_close`: roll back what is open and close the databases.
    pub fn close(mut self) -> ErrorCode {
        self.trace_close();
        self.disconnect_all_vtabs();
        self.rollback_all(ErrorCode::OK);
        for d in &mut self.dbs {
            if let Some(bt) = d.bt.take() {
                let _ = bt.close();
            }
        }
        ErrorCode::OK
    }
}
