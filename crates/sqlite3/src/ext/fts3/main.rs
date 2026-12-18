//! The `fts3` and `fts4` virtual-table modules (the first half of
//! `fts3.c`): making and connecting tables, planning, cursors, and the
//! transaction methods.
//!
//! A table's state (`Fts3Table`) is shared (`Arc<Mutex<..>>`) between
//! the table object and its cursors, and a cursor's state
//! (`CursorState`) between the cursor object and the auxiliary
//! functions, which get it through the hidden column (C's `fts3cursor`
//! pointer).  A method holds the table's lock while it works; a method
//! reached again through SQL the table runs (C's `bLock`) finds it held
//! and fails as C does.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use super::Fts3Global;
use super::eval::{CursorState, DOCID_SEARCH, FULLSCAN_SEARCH, FULLTEXT_SEARCH};
use super::expr::{self, ParseArgs, ParseError};
use super::table::*;
use crate::connection::Connection;
use crate::error::ErrorCode;
use crate::printf::Arg;
use crate::utf::Encoding;
use crate::util::strings::str_icmp;
use crate::vdbe::Mem;
use crate::vdbe::func::{FuncContext, FuncImpl};
use crate::vdbe::mem::datatype;
use crate::vtab::{
    IndexInfo, Module, VTab, VTabCursor, VtabError, VtabResult, config, constraint_op as op,
    scan_flag,
};

// `idxNum` bits (`FTS3_HAVE_*`).
const HAVE_LANGID: i32 = 0x0001_0000;
const HAVE_DOCID_GE: i32 = 0x0002_0000;
const HAVE_DOCID_LE: i32 = 0x0004_0000;

/// The `fts3` and `fts4` modules.
pub struct Fts3Module {
    pub(crate) global: Arc<Fts3Global>,
}

impl std::fmt::Debug for Fts3Module {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Fts3Module").finish_non_exhaustive()
    }
}

/// Lock a table, or fail as a method reached again through SQL does.
pub(crate) fn lock_table(t: &Mutex<Fts3Table>) -> Result<MutexGuard<'_, Fts3Table>, ErrorCode> {
    match t.try_lock() {
        Ok(g) => Ok(g),
        Err(std::sync::TryLockError::Poisoned(p)) => Ok(p.into_inner()),
        Err(std::sync::TryLockError::WouldBlock) => Err(ErrorCode::ERROR),
    }
}

/// Lock a cursor.
pub(crate) fn lock_cursor(
    c: &Mutex<CursorState>,
) -> Result<MutexGuard<'_, CursorState>, ErrorCode> {
    match c.try_lock() {
        Ok(g) => Ok(g),
        Err(std::sync::TryLockError::Poisoned(p)) => Ok(p.into_inner()),
        Err(std::sync::TryLockError::WouldBlock) => Err(ErrorCode::ERROR),
    }
}

fn verr(code: ErrorCode) -> VtabError {
    VtabError::code(code)
}

fn vres<T>(r: R<T>) -> VtabResult<T> {
    r.map_err(verr)
}

/// `fts3IsSpecialColumn`: for "key=value", the length of the key and the
/// (dequoted) value.
fn is_special_column(z: &[u8]) -> Option<(usize, Vec<u8>)> {
    let eq = z.iter().position(|&c| c == b'=')?;
    Some((eq, super::doclist::dequote(&z[eq + 1..])))
}

/// `fts3QuoteId`
fn quote_id(z: &[u8]) -> Vec<u8> {
    let mut out = vec![b'"'];
    for &c in z {
        if c == b'"' {
            out.push(b'"');
        }
        out.push(c);
    }
    out.push(b'"');
    out
}

/// `fts3ReadExprList`
fn read_exprlist(t: &Fts3Table, func: Option<&[u8]>) -> Vec<u8> {
    let mut z = Vec::new();
    if t.content_tbl.is_none() {
        let f = func.map(quote_id).unwrap_or_default();
        z.extend_from_slice(b"docid");
        for (i, c) in t.cols.iter().enumerate() {
            z.extend(mprintf(
                b",%s(x.'c%d%q')",
                &[Arg::from(&f[..]), Arg::Int(i as i64), Arg::from(&c[..])],
            ));
        }
        if t.languageid.is_some() {
            z.extend(mprintf(b", x.%Q", &[Arg::from(&b"langid"[..])]));
        }
    } else {
        z.extend_from_slice(b"rowid");
        for c in &t.cols {
            z.extend(mprintf(b", x.'%q'", &[Arg::from(&c[..])]));
        }
        if let Some(l) = &t.languageid {
            z.extend(mprintf(b", x.%Q", &[Arg::from(&l[..])]));
        }
    }
    let (tbl, sfx): (&[u8], &[u8]) = match &t.content_tbl {
        Some(c) => (c, b""),
        None => (&t.name, b"_content"),
    };
    z.extend(mprintf(
        b" FROM '%q'.'%q%s' AS x",
        &[Arg::from(&t.db_name[..]), Arg::from(tbl), Arg::from(sfx)],
    ));
    z
}

/// `fts3WriteExprList`
fn write_exprlist(t: &Fts3Table, func: Option<&[u8]>) -> Vec<u8> {
    let f = func.map(quote_id).unwrap_or_default();
    let mut z = b"?".to_vec();
    for _ in &t.cols {
        z.push(b',');
        z.extend_from_slice(&f);
        z.extend_from_slice(b"(?)");
    }
    if t.languageid.is_some() {
        z.extend_from_slice(b", ?");
    }
    z
}

/// `fts3GobbleInt`
fn gobble_int(z: &[u8], p: &mut usize) -> Option<i32> {
    let mut n = 0;
    let k = expr::read_int(&z[*p..], &mut n);
    if n > 10_000_000 {
        n = 0;
    }
    if k == 0 {
        return None;
    }
    *p += k.max(0) as usize;
    Some(n)
}

/// `fts3PrefixParameter`: the prefix lengths of the indexes ("prefix=").
fn prefix_parameter(z: Option<&[u8]>) -> Option<Vec<i32>> {
    let mut out = vec![0];
    let Some(z) = z else { return Some(out) };
    let z = &z[..z.iter().position(|&c| c == 0).unwrap_or(z.len())];
    if z.is_empty() {
        return Some(out);
    }
    let n_index = 2 + z.iter().filter(|&&c| c == b',').count();
    let mut p = 0;
    for _ in 1..n_index {
        let n = gobble_int(z, &mut p)?;
        if n != 0 {
            out.push(n);
        }
        p += 1;
    }
    Some(out)
}

/// `fts3ContentColumns`: the column names of the content table.
fn content_columns(
    db: &mut Connection,
    z_db: &[u8],
    tbl: &[u8],
) -> Result<Vec<Vec<u8>>, VtabError> {
    let sql = mprintf(b"SELECT * FROM %Q.%Q", &[Arg::from(z_db), Arg::from(tbl)]);
    match db.prepare_legacy(&sql) {
        Ok((Some(st), _)) => {
            let n = st.column_count();
            let cols = (0..n)
                .map(|i| st.column_name(i).unwrap_or_default())
                .collect();
            st.finalize(db);
            Ok(cols)
        }
        Ok((None, _)) => Ok(Vec::new()),
        Err(rc) => Err(VtabError::new(rc, db.errmsg())),
    }
}

/// `fts3DatabasePageSize`
fn database_page_size(db: &mut Connection, z_db: &[u8]) -> R<i32> {
    let sql = mprintf(b"PRAGMA %Q.page_size", &[Arg::from(z_db)]);
    match db.prepare_legacy(&sql) {
        Ok((Some(mut st), _)) => {
            step(&mut st, db);
            let n = st.column_int(db, 0);
            ok(st.finalize(db))?;
            Ok(n)
        }
        Ok((None, _)) => Ok(0),
        Err(ErrorCode::AUTH) => Ok(1024),
        Err(e) => Err(e),
    }
}

/// `fts3InitVtab`
fn init_vtab(
    g: &Arc<Fts3Global>,
    db: &mut Connection,
    argv: &[Vec<u8>],
    is_create: bool,
) -> VtabResult<Box<dyn VTab>> {
    let is_fts4 = argv[0].get(3) == Some(&b'4');
    let mut cols: Vec<Vec<u8>> = Vec::new();
    let mut tokenizer = None;
    let mut b_no_docsize = false;
    let mut b_desc_idx = false;
    let mut prefix: Option<Vec<u8>> = None;
    let mut compress: Option<Vec<u8>> = None;
    let mut uncompress: Option<Vec<u8>> = None;
    let mut content: Option<Vec<u8>> = None;
    let mut languageid: Option<Vec<u8>> = None;
    let mut not_indexed: Vec<Option<Vec<u8>>> = Vec::new();
    let mut err: Option<VtabError> = None;
    let ci = |a: &[u8], b: &[u8]| a.len() == b.len() && a.eq_ignore_ascii_case(b);
    for z in &argv[3..] {
        if err.is_some() {
            break;
        }
        let z = &z[..];
        if tokenizer.is_none()
            && z.len() > 8
            && z[..8].eq_ignore_ascii_case(b"tokenize")
            && !super::is_id_char(z[8])
        {
            match g.init_tokenizer(&z[9..]) {
                Ok(t) => tokenizer = Some(t),
                Err((rc, msg)) => err = Some(VtabError::new(rc, msg)),
            }
        } else if let Some((n_key, val)) = is_fts4.then(|| is_special_column(z)).flatten() {
            let key = &z[..n_key];
            if ci(key, b"matchinfo") {
                if !ci(&val, b"fts3") {
                    let mut m = b"unrecognized matchinfo: ".to_vec();
                    m.extend_from_slice(&val);
                    err = Some(VtabError::error(m));
                }
                b_no_docsize = true;
            } else if ci(key, b"prefix") {
                prefix = Some(val);
            } else if ci(key, b"compress") {
                compress = Some(val);
            } else if ci(key, b"uncompress") {
                uncompress = Some(val);
            } else if ci(key, b"order") {
                if !ci(&val, b"asc") && !ci(&val, b"desc") {
                    let mut m = b"unrecognized order: ".to_vec();
                    m.extend_from_slice(&val);
                    err = Some(VtabError::error(m));
                }
                b_desc_idx = matches!(val.first(), Some(b'd' | b'D'));
            } else if ci(key, b"content") {
                content = Some(val);
            } else if ci(key, b"languageid") {
                languageid = Some(val);
            } else if ci(key, b"notindexed") {
                not_indexed.push(Some(val));
            } else {
                let mut m = b"unrecognized parameter: ".to_vec();
                m.extend_from_slice(z);
                err = Some(VtabError::error(m));
            }
        } else {
            cols.push(z.to_vec());
        }
    }
    if err.is_none() {
        if let Some(c) = &content {
            compress = None;
            uncompress = None;
            if cols.is_empty() {
                match content_columns(db, &argv[1], c) {
                    Ok(cc) => {
                        cols = cc;
                        if let Some(l) = &languageid {
                            if let Some(j) = cols.iter().position(|x| str_icmp(l, x) == 0) {
                                cols.remove(j);
                            }
                        }
                    }
                    Err(e) => err = Some(e),
                }
            }
        }
    }
    if let Some(e) = err {
        return Err(e);
    }
    if cols.is_empty() {
        cols.push(b"content".to_vec());
    }
    let (module, tokenizer) = match tokenizer {
        Some(t) => t,
        None => g
            .init_tokenizer(b"simple")
            .map_err(|(rc, m)| VtabError::new(rc, m))?,
    };
    let Some(prefixes) = prefix_parameter(prefix.as_deref()) else {
        let mut m = b"error parsing prefix parameter: ".to_vec();
        m.extend_from_slice(prefix.as_deref().unwrap_or(b""));
        return Err(VtabError::error(m));
    };
    // The column names: the first token of each argument, dequoted.
    let cols: Vec<Vec<u8>> = cols
        .iter()
        .map(|c| match super::next_token(c, 0) {
            Some((s, n)) => super::doclist::dequote(&c[s..s + n]),
            None => Vec::new(),
        })
        .collect();
    let n_col = cols.len();
    let mut not_idx = vec![false; n_col];
    for (i, c) in cols.iter().enumerate() {
        let c = &c[..c.iter().position(|&x| x == 0).unwrap_or(c.len())];
        for z in not_indexed.iter_mut() {
            if let Some(zn) = z {
                if zn.len() == c.len() && zn.eq_ignore_ascii_case(c) {
                    not_idx[i] = true;
                    *z = None;
                }
            }
        }
    }
    let mut err = None;
    for z in not_indexed.iter().flatten() {
        let mut m = b"no such column: ".to_vec();
        m.extend_from_slice(z);
        err = Some(VtabError::error(m));
    }
    if err.is_none() && compress.is_none() != uncompress.is_none() {
        let miss = if compress.is_none() {
            "compress"
        } else {
            "uncompress"
        };
        err = Some(VtabError::error(format!(
            "missing {miss} parameter in fts4 constructor"
        )));
    }
    let mut t = Fts3Table {
        db_name: argv[1].clone(),
        name: argv[2].clone(),
        cols,
        not_indexed: not_idx,
        module,
        tokenizer,
        content_tbl: content,
        languageid,
        n_autoincrmerge: 0xff,
        n_leaf_add: 0,
        b_lock: 0,
        stmts: (0..40).map(|_| None).collect(),
        seek_stmt: None,
        read_exprlist: Vec::new(),
        write_exprlist: Vec::new(),
        n_node_size: 0,
        b_fts4: is_fts4,
        b_has_stat: u8::from(is_fts4),
        b_has_docsize: is_fts4 && !b_no_docsize,
        b_desc_idx,
        b_ignore_savepoint: false,
        n_pgsz: 0,
        segments: None,
        i_savepoint: 0,
        index: prefixes
            .iter()
            .map(|&n| Index {
                n_prefix: n,
                pending: HashMap::new(),
            })
            .collect(),
        n_max_pending_data: MAX_PENDING_DATA,
        n_pending_data: 0,
        i_prev_docid: 0,
        i_prev_langid: 0,
        b_prev_delete: false,
        b_no_incr_doclist: false,
        n_merge_count: MERGE_COUNT,
    };
    t.read_exprlist = read_exprlist(&t, uncompress.as_deref());
    t.write_exprlist = write_exprlist(&t, compress.as_deref());
    if let Some(e) = err {
        return Err(e);
    }
    let mut rc = ErrorCode::OK;
    if is_create {
        rc = create_tables(&mut t, db);
    }
    if !is_fts4 && !is_create {
        t.b_has_stat = 2;
    }
    if rc == ErrorCode::OK {
        match database_page_size(db, &t.db_name) {
            Ok(n) => t.n_pgsz = n,
            Err(e) => rc = e,
        }
    }
    t.n_node_size = t.n_pgsz - 35;
    if rc == ErrorCode::OK {
        rc = declare_vtab(&t, db);
    }
    if rc != ErrorCode::OK {
        return Err(VtabError::code(rc));
    }
    Ok(Box::new(Fts3Vtab {
        t: Arc::new(Mutex::new(t)),
    }))
}

/// `fts3CreateTables`
fn create_tables(t: &mut Fts3Table, db: &mut Connection) -> ErrorCode {
    let mut rc = ErrorCode::OK;
    let dbn = &t.db_name[..];
    let nm = &t.name[..];
    if t.content_tbl.is_none() {
        let mut cols = b"docid INTEGER PRIMARY KEY".to_vec();
        for (i, c) in t.cols.iter().enumerate() {
            cols.extend(mprintf(
                b", 'c%d%q'",
                &[Arg::Int(i as i64), Arg::from(&c[..])],
            ));
        }
        if t.languageid.is_some() {
            cols.extend_from_slice(b", langid");
        }
        let sql = mprintf(
            b"CREATE TABLE %Q.'%q_content'(%s)",
            &[Arg::from(dbn), Arg::from(nm), Arg::from(&cols[..])],
        );
        db_exec(&mut rc, db, &sql);
    }
    let sql = mprintf(
        b"CREATE TABLE %Q.'%q_segments'(blockid INTEGER PRIMARY KEY, block BLOB);",
        &[Arg::from(dbn), Arg::from(nm)],
    );
    db_exec(&mut rc, db, &sql);
    let sql = mprintf(
        b"CREATE TABLE %Q.'%q_segdir'(level INTEGER,idx INTEGER,start_block INTEGER,leaves_end_block INTEGER,end_block INTEGER,root BLOB,PRIMARY KEY(level, idx));",
        &[Arg::from(dbn), Arg::from(nm)],
    );
    db_exec(&mut rc, db, &sql);
    if t.b_has_docsize {
        let sql = mprintf(
            b"CREATE TABLE %Q.'%q_docsize'(docid INTEGER PRIMARY KEY, size BLOB);",
            &[Arg::from(dbn), Arg::from(nm)],
        );
        db_exec(&mut rc, db, &sql);
    }
    if t.b_has_stat != 0 {
        let mut w = W { t, db };
        w.create_stat_table(&mut rc);
    }
    rc
}

/// `fts3DeclareVtab`
fn declare_vtab(t: &Fts3Table, db: &mut Connection) -> ErrorCode {
    let lid: &[u8] = t.languageid.as_deref().unwrap_or(b"__langid");
    db.vtab_config(config::CONSTRAINT_SUPPORT, 1);
    db.vtab_config(config::INNOCUOUS, 0);
    let mut cols = Vec::new();
    for c in &t.cols {
        cols.extend(mprintf(b"%Q, ", &[Arg::from(&c[..])]));
    }
    let sql = mprintf(
        b"CREATE TABLE x(%s %Q HIDDEN, docid HIDDEN, %Q HIDDEN)",
        &[Arg::from(&cols[..]), Arg::from(&t.name[..]), Arg::from(lid)],
    );
    db.declare_vtab(&String::from_utf8_lossy(&sql))
}

impl Module for Fts3Module {
    fn connect(&self, db: &mut Connection, args: &[Vec<u8>]) -> VtabResult<Box<dyn VTab>> {
        init_vtab(&self.global, db, args, false)
    }

    fn create(&self, db: &mut Connection, args: &[Vec<u8>]) -> VtabResult<Box<dyn VTab>> {
        init_vtab(&self.global, db, args, true)
    }

    /// `fts3ShadowName`
    fn shadow_name(&self, suffix: &[u8]) -> Option<bool> {
        Some(
            [&b"content"[..], b"docsize", b"segdir", b"segments", b"stat"]
                .iter()
                .any(|n| str_icmp(suffix, n) == 0),
        )
    }

    fn has_update(&self) -> Option<bool> {
        Some(true)
    }
}

/// An `fts3` or `fts4` table.
pub struct Fts3Vtab {
    t: Arc<Mutex<Fts3Table>>,
}

impl std::fmt::Debug for Fts3Vtab {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Fts3Vtab").finish_non_exhaustive()
    }
}

impl Fts3Vtab {
    fn lock(&self) -> VtabResult<MutexGuard<'_, Fts3Table>> {
        lock_table(&self.t).map_err(verr)
    }
}

/// `fts3SetHasStat`
fn set_has_stat(w: &mut W<'_>) -> R<()> {
    if w.t.b_has_stat == 2 {
        let tbl = format!("{}_stat", String::from_utf8_lossy(&w.t.name));
        let zdb = String::from_utf8_lossy(&w.t.db_name).into_owned();
        let res = w.db.table_column_metadata(Some(&zdb), &tbl, None);
        w.t.b_has_stat = u8::from(res.is_ok());
    }
    Ok(())
}

impl VTab for Fts3Vtab {
    /// `fts3BestIndexMethod`
    fn best_index(&mut self, info: &mut IndexInfo) -> VtabResult<()> {
        let t = self.lock().map_err(|_| verr(ErrorCode::ERROR))?;
        if t.b_lock != 0 {
            return Err(verr(ErrorCode::ERROR));
        }
        let n_col = t.cols.len() as i32;
        let mut i_cons: Option<usize> = None;
        let mut i_langid_cons = None;
        let mut i_docid_ge = None;
        let mut i_docid_le = None;
        info.idx_num = FULLSCAN_SEARCH;
        info.estimated_cost = 5_000_000.0;
        for (i, c) in info.constraints.clone().iter().enumerate() {
            if !c.usable {
                if c.op == op::MATCH {
                    info.idx_num = FULLSCAN_SEARCH;
                    info.estimated_cost = 1e50;
                    info.estimated_rows = 1i64 << 50;
                    return Ok(());
                }
                continue;
            }
            let b_docid = c.i_column < 0 || c.i_column == n_col + 1;
            if i_cons.is_none() && c.op == op::EQ && b_docid {
                info.idx_num = DOCID_SEARCH;
                info.estimated_cost = 1.0;
                i_cons = Some(i);
            }
            if c.op == op::MATCH && c.i_column >= 0 && c.i_column <= n_col {
                info.idx_num = FULLTEXT_SEARCH + c.i_column;
                info.estimated_cost = 2.0;
                i_cons = Some(i);
            }
            if c.op == op::EQ && c.i_column == n_col + 2 {
                i_langid_cons = Some(i);
            }
            if b_docid {
                match c.op {
                    op::GE | op::GT => i_docid_ge = Some(i),
                    op::LE | op::LT => i_docid_le = Some(i),
                    _ => {}
                }
            }
        }
        if info.idx_num == DOCID_SEARCH {
            info.idx_flags |= scan_flag::UNIQUE;
        }
        let mut i_idx = 1;
        if let Some(i) = i_cons {
            info.usage[i].argv_index = i_idx;
            info.usage[i].omit = true;
            i_idx += 1;
        }
        if let Some(i) = i_langid_cons {
            info.idx_num |= HAVE_LANGID;
            info.usage[i].argv_index = i_idx;
            i_idx += 1;
        }
        if let Some(i) = i_docid_ge {
            info.idx_num |= HAVE_DOCID_GE;
            info.usage[i].argv_index = i_idx;
            i_idx += 1;
        }
        if let Some(i) = i_docid_le {
            info.idx_num |= HAVE_DOCID_LE;
            info.usage[i].argv_index = i_idx;
        }
        if info.order_by.len() == 1 {
            let o = info.order_by[0];
            if o.i_column < 0 || o.i_column == n_col + 1 {
                info.idx_str = Some(if o.desc {
                    b"DESC".to_vec()
                } else {
                    b"ASC".to_vec()
                });
                info.order_by_consumed = true;
            }
        }
        Ok(())
    }

    /// `fts3OpenMethod`
    fn open(&mut self) -> VtabResult<Box<dyn VTabCursor>> {
        Ok(Box::new(Fts3Cursor {
            s: Arc::new(Mutex::new(CursorState::new(self.t.clone()))),
        }))
    }

    /// `fts3DisconnectMethod`
    fn disconnect(&mut self, db: &mut Connection) {
        if let Ok(mut t) = self.lock() {
            for s in t.stmts.iter_mut() {
                if let Some(st) = s.take() {
                    st.finalize(db);
                }
            }
            if let Some(st) = t.seek_stmt.take() {
                st.finalize(db);
            }
            if let Some(b) = t.segments.take() {
                b.close(db);
            }
        }
    }

    /// `fts3DestroyMethod`
    fn destroy(&mut self, db: &mut Connection) -> VtabResult<()> {
        let (dbn, nm, has_content) = {
            let t = self.lock()?;
            (t.db_name.clone(), t.name.clone(), t.content_tbl.is_some())
        };
        let mut rc = ErrorCode::OK;
        let sql = mprintf(
            b"DROP TABLE IF EXISTS %Q.'%q_segments';DROP TABLE IF EXISTS %Q.'%q_segdir';DROP TABLE IF EXISTS %Q.'%q_docsize';DROP TABLE IF EXISTS %Q.'%q_stat';%s DROP TABLE IF EXISTS %Q.'%q_content';",
            &[
                Arg::from(&dbn[..]),
                Arg::from(&nm[..]),
                Arg::from(&dbn[..]),
                Arg::from(&nm[..]),
                Arg::from(&dbn[..]),
                Arg::from(&nm[..]),
                Arg::from(&dbn[..]),
                Arg::from(&nm[..]),
                Arg::from(if has_content { &b"--"[..] } else { b"" }),
                Arg::from(&dbn[..]),
                Arg::from(&nm[..]),
            ],
        );
        db_exec(&mut rc, db, &sql);
        if rc != ErrorCode::OK {
            return Err(verr(rc));
        }
        self.disconnect(db);
        Ok(())
    }

    fn writable(&self) -> bool {
        true
    }

    /// `fts3UpdateMethod`
    fn update(&mut self, db: &mut Connection, args: &mut [Mem]) -> VtabResult<i64> {
        let mut t = self.lock()?;
        let mut w = W { t: &mut t, db };
        vres(w.update(args))
    }

    fn transactional(&self) -> bool {
        true
    }

    /// `fts3BeginMethod`
    fn begin(&mut self, db: &mut Connection) -> VtabResult<()> {
        let mut t = self.lock()?;
        t.n_leaf_add = 0;
        let mut w = W { t: &mut t, db };
        vres(set_has_stat(&mut w))
    }

    /// `fts3SyncMethod`
    fn sync(&mut self, db: &mut Connection) -> VtabResult<()> {
        const MIN_MERGE: u32 = 64;
        let mut t = self.lock()?;
        let last = db.last_insert_rowid();
        let mut w = W { t: &mut t, db };
        let mut r = w.pending_terms_flush();
        if r.is_ok()
            && w.t.n_leaf_add > MIN_MERGE / 16
            && w.t.n_autoincrmerge != 0
            && w.t.n_autoincrmerge != 0xff
        {
            let mx = match w.max_level() {
                Ok(m) => m,
                Err(e) => {
                    r = Err(e);
                    0
                }
            };
            let mut a = (w.t.n_leaf_add as i32).wrapping_mul(mx);
            a += a / 2;
            if a > MIN_MERGE as i32 {
                let n = w.t.n_autoincrmerge;
                r = w.incrmerge(a, n);
            }
        }
        w.segments_close();
        w.db.set_last_insert_rowid(last);
        vres(r)
    }

    /// `fts3CommitMethod`
    fn commit(&mut self, _db: &mut Connection) -> VtabResult<()> {
        Ok(())
    }

    /// `fts3RollbackMethod`
    fn rollback(&mut self, db: &mut Connection) -> VtabResult<()> {
        let mut t = self.lock()?;
        let mut w = W { t: &mut t, db };
        w.pending_terms_clear();
        Ok(())
    }

    /// `fts3SavepointMethod`: flush the pending terms.  C does it by
    /// running `INSERT INTO t(t) VALUES('flush')`, which would reach this
    /// table's methods again; the flush is called directly instead, and
    /// the statement's effects on the connection are copied.
    fn savepoint(&mut self, db: &mut Connection, i: i32) -> VtabResult<()> {
        let mut t = self.lock()?;
        if !t.b_ignore_savepoint {
            let mut r = Ok(());
            if !t.index[0].pending.is_empty() {
                t.b_ignore_savepoint = true;
                let mut w = W { t: &mut t, db };
                r = w.pending_terms_flush();
                w.segments_close();
                t.b_ignore_savepoint = false;
                // What the INSERT statement C runs leaves behind: the
                // rowid of the insert (0) and its one change.
                if r.is_ok() {
                    db.set_last_insert_rowid(0);
                    db.set_changes(1);
                } else {
                    db.set_changes(0);
                }
            }
            if r.is_ok() {
                t.i_savepoint = i + 1;
            }
            return vres(r);
        }
        Ok(())
    }

    /// `fts3ReleaseMethod`
    fn release(&mut self, _db: &mut Connection, i: i32) -> VtabResult<()> {
        let mut t = self.lock()?;
        t.i_savepoint = i;
        Ok(())
    }

    /// `fts3RollbackToMethod`
    fn rollback_to(&mut self, db: &mut Connection, i: i32) -> VtabResult<()> {
        let mut t = self.lock()?;
        if i < t.i_savepoint {
            let mut w = W { t: &mut t, db };
            w.pending_terms_clear();
        }
        Ok(())
    }

    /// `fts3FindFunctionMethod`
    fn find_function(&self, _n_arg: i32, name: &[u8]) -> Option<(i32, FuncImpl)> {
        let f: fn(&mut Connection, &mut [Mem]) -> crate::vdbe::func::ConnFnResult = match name {
            b"snippet" => snippet_func,
            b"offsets" => offsets_func,
            b"optimize" => optimize_func,
            b"matchinfo" => matchinfo_func,
            _ => return None,
        };
        Some((1, FuncImpl::Connection(Arc::new(f))))
    }

    fn renamable(&self) -> bool {
        true
    }

    /// `fts3RenameMethod`
    fn rename(&mut self, db: &mut Connection, new_name: &[u8]) -> VtabResult<()> {
        let mut t = self.lock()?;
        let mut w = W { t: &mut t, db };
        let mut rc = rc_of(&set_has_stat(&mut w));
        if rc == ErrorCode::OK {
            rc = rc_of(&w.pending_terms_flush());
        }
        w.t.b_ignore_savepoint = true;
        let dbn = w.t.db_name.clone();
        let nm = w.t.name.clone();
        let args = |sfx: &[u8]| -> Vec<u8> {
            let mut f = b"ALTER TABLE %Q.'%q_".to_vec();
            f.extend_from_slice(sfx);
            f.extend_from_slice(b"'  RENAME TO '%q_");
            f.extend_from_slice(sfx);
            f.extend_from_slice(b"';");
            mprintf(
                &f,
                &[Arg::from(&dbn[..]), Arg::from(&nm[..]), Arg::from(new_name)],
            )
        };
        if w.t.content_tbl.is_none() {
            db_exec(&mut rc, w.db, &args(b"content"));
        }
        if w.t.b_has_docsize {
            db_exec(&mut rc, w.db, &args(b"docsize"));
        }
        if w.t.b_has_stat != 0 {
            db_exec(&mut rc, w.db, &args(b"stat"));
        }
        let sql = mprintf(
            b"ALTER TABLE %Q.'%q_segments' RENAME TO '%q_segments';",
            &[Arg::from(&dbn[..]), Arg::from(&nm[..]), Arg::from(new_name)],
        );
        db_exec(&mut rc, w.db, &sql);
        let sql = mprintf(
            b"ALTER TABLE %Q.'%q_segdir'   RENAME TO '%q_segdir';",
            &[Arg::from(&dbn[..]), Arg::from(&nm[..]), Arg::from(new_name)],
        );
        db_exec(&mut rc, w.db, &sql);
        w.t.b_ignore_savepoint = false;
        if rc == ErrorCode::OK {
            w.t.name = new_name.to_vec();
            for s in w.t.stmts.iter_mut() {
                if let Some(st) = s.take() {
                    st.finalize(w.db);
                }
            }
        }
        vres(ok(rc))
    }

    fn has_integrity(&self) -> bool {
        true
    }

    /// `fts3IntegrityMethod`
    fn integrity(
        &mut self,
        db: &mut Connection,
        schema: &[u8],
        table: &[u8],
        _flags: i32,
    ) -> Option<VtabResult<Option<Vec<u8>>>> {
        let mut t = match self.lock() {
            Ok(t) => t,
            Err(e) => return Some(Err(e)),
        };
        let mut w = W { t: &mut t, db };
        let r = w.integrity_check();
        w.segments_close();
        let v = if w.t.b_fts4 { 4 } else { 3 };
        let s = String::from_utf8_lossy(schema);
        let tb = String::from_utf8_lossy(table);
        Some(match r {
            Err(rc) if rc == ErrorCode::ERROR || rc.primary() == ErrorCode::CORRUPT => Ok(Some(
                format!(
                    "unable to validate the inverted index for FTS{v} table {s}.{tb}: {}",
                    rc.errstr()
                )
                .into_bytes(),
            )),
            Err(rc) => Err(verr(rc)),
            Ok(false) => Ok(Some(
                format!("malformed inverted index for FTS{v} table {s}.{tb}").into_bytes(),
            )),
            Ok(true) => Ok(None),
        })
    }
}

/// An `fts3` or `fts4` cursor.
pub struct Fts3Cursor {
    s: Arc<Mutex<CursorState>>,
}

impl std::fmt::Debug for Fts3Cursor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Fts3Cursor").finish_non_exhaustive()
    }
}

/// `fts3DocidRange`
fn docid_range(v: Option<&mut Mem>, default: i64) -> i64 {
    if let Some(v) = v {
        if v.value_numeric_type() == datatype::INTEGER {
            return v.int_value();
        }
    }
    default
}

impl Fts3Cursor {
    fn with<T>(
        &mut self,
        db: &mut Connection,
        f: impl FnOnce(&mut CursorState, &mut W<'_>) -> VtabResult<T>,
    ) -> VtabResult<T> {
        let mut c = lock_cursor(&self.s).map_err(verr)?;
        let table = c.table.clone();
        let mut t = lock_table(&table).map_err(verr)?;
        let mut w = W { t: &mut t, db };
        f(&mut c, &mut w)
    }

    /// `fts3NextMethod`
    fn next_inner(c: &mut CursorState, w: &mut W<'_>) -> R<()> {
        if c.e_search == DOCID_SEARCH || c.e_search == FULLSCAN_SEARCH {
            w.t.b_lock += 1;
            let st = c.stmt.as_mut().expect("stmt");
            let r = if step(st, w.db) != ErrorCode::ROW {
                c.is_eof = true;
                ok(st.reset(w.db))
            } else {
                c.i_prev_id = st.column_int64(w.db, 0);
                Ok(())
            };
            w.t.b_lock -= 1;
            r
        } else {
            w.eval_next(c)
        }
    }
}

impl Fts3Cursor {
    /// `fts3NextMethod`, and the clearing of a cursor at EOF that C's
    /// `fts3EofMethod` does.
    fn next_and_clear(c: &mut CursorState, w: &mut W<'_>) -> VtabResult<()> {
        let r = Fts3Cursor::next_inner(c, w);
        if r.is_ok() && c.is_eof {
            w.clear_cursor(c);
            c.is_eof = true;
        }
        vres(r)
    }
}

impl VTabCursor for Fts3Cursor {
    /// `fts3FilterMethod`
    fn filter(
        &mut self,
        db: &mut Connection,
        idx_num: i32,
        idx_str: Option<&[u8]>,
        args: &mut [Mem],
    ) -> VtabResult<()> {
        let idx_str = idx_str.map(<[u8]>::to_vec);
        self.with(db, |c, w| {
            if w.t.b_lock != 0 {
                return Err(verr(ErrorCode::ERROR));
            }
            let e_search = idx_num & 0xFFFF;
            let mut it = args.iter_mut();
            let cons = if e_search != FULLSCAN_SEARCH {
                it.next()
            } else {
                None
            };
            let langid = if idx_num & HAVE_LANGID != 0 {
                it.next()
            } else {
                None
            };
            let ge = if idx_num & HAVE_DOCID_GE != 0 {
                it.next()
            } else {
                None
            };
            let le = if idx_num & HAVE_DOCID_LE != 0 {
                it.next()
            } else {
                None
            };
            w.clear_cursor(c);
            let has_ge = ge.is_some();
            let has_le = le.is_some();
            c.i_min_docid = docid_range(ge, i64::MIN);
            c.i_max_docid = docid_range(le, i64::MAX);
            c.b_desc = match &idx_str {
                Some(s) => s.first() == Some(&b'D'),
                None => w.t.b_desc_idx,
            };
            c.e_search = e_search;
            let mut cons_val = None;
            if e_search != DOCID_SEARCH && e_search != FULLSCAN_SEARCH {
                let i_col = e_search - FULLTEXT_SEARCH;
                let cons = cons.expect("constraint");
                let q = cons.value_text(Encoding::Utf8).map(<[u8]>::to_vec);
                c.i_langid = 0;
                if let Some(l) = langid {
                    c.i_langid = l.int_value() as i32;
                }
                if let Some(q) = q {
                    // (C passes the length -1: the text up to a NUL.)
                    let q = &q[..q.iter().position(|&x| x == 0).unwrap_or(q.len())];
                    let t = &*w.t;
                    let a = ParseArgs {
                        module: &*t.module,
                        tokenizer: &*t.tokenizer,
                        i_langid: c.i_langid,
                        cols: &t.cols,
                        b_fts4: t.b_fts4,
                        i_default_col: i_col,
                    };
                    match expr::parse(&a, q) {
                        Ok(e) => c.expr = if e.root.is_some() { Some(e) } else { None },
                        Err(ParseError::Code(rc)) => return Err(verr(rc)),
                        Err(ParseError::Msg(m)) => return Err(VtabError::error(m)),
                    }
                }
                let r = w.eval_start(c);
                w.segments_close();
                vres(r)?;
                c.i_prev_id = 0;
            } else {
                cons_val = cons.map(|m| m.clone());
            }
            if e_search == FULLSCAN_SEARCH {
                let rl = w.t.read_exprlist.clone();
                let dir: &[u8] = if c.b_desc { b"DESC" } else { b"ASC" };
                let sql = if has_ge || has_le {
                    mprintf(
                        b"SELECT %s WHERE rowid BETWEEN %lld AND %lld ORDER BY rowid %s",
                        &[
                            Arg::from(&rl[..]),
                            Arg::Int(c.i_min_docid),
                            Arg::Int(c.i_max_docid),
                            Arg::from(dir),
                        ],
                    )
                } else {
                    mprintf(
                        b"SELECT %s ORDER BY rowid %s",
                        &[Arg::from(&rl[..]), Arg::from(dir)],
                    )
                };
                w.t.b_lock += 1;
                let r = prepare_stmt(w.db, &sql, true, true);
                w.t.b_lock -= 1;
                c.stmt = Some(vres(r)?);
            } else if e_search == DOCID_SEARCH {
                vres(w.cursor_seek_stmt(c))?;
                let st = c.stmt.as_mut().expect("stmt");
                let v = cons_val.unwrap_or_default();
                vres(ok(st.bind_value(w.db, 1, &v)))?;
            }
            Fts3Cursor::next_and_clear(c, w)
        })
    }

    /// `fts3NextMethod`
    fn next(&mut self, db: &mut Connection) -> VtabResult<()> {
        self.with(db, Fts3Cursor::next_and_clear)
    }

    /// `fts3EofMethod`
    fn eof(&self) -> bool {
        match self.s.try_lock() {
            Ok(c) => c.is_eof,
            Err(_) => true,
        }
    }

    /// `fts3ColumnMethod`
    fn column(&mut self, db: &mut Connection, ctx: &mut FuncContext<'_>, i: i32) -> VtabResult<()> {
        let arc = self.s.clone();
        self.with(db, |c, w| {
            let n_col = w.t.cols.len() as i32;
            let mut i_col = i;
            match i - n_col {
                0 => {
                    ctx.result_pointer(arc, "fts3cursor");
                    return Ok(());
                }
                1 => {
                    ctx.result_int(c.i_prev_id);
                    return Ok(());
                }
                2 => {
                    if c.expr.is_some() {
                        ctx.result_int(i64::from(c.i_langid));
                        return Ok(());
                    } else if w.t.languageid.is_none() {
                        ctx.result_int(0);
                        return Ok(());
                    }
                    i_col = n_col;
                }
                _ => {}
            }
            vres(w.cursor_seek(c))?;
            let st = c.stmt.as_mut().expect("stmt");
            if st.data_count() - 1 > i_col {
                let v = st.column_value(w.db, i_col + 1);
                ctx.result_value(&v);
            }
            Ok(())
        })
    }

    /// `fts3RowidMethod`
    fn rowid(&mut self, _db: &mut Connection) -> VtabResult<i64> {
        let c = lock_cursor(&self.s).map_err(verr)?;
        Ok(c.i_prev_id)
    }

    /// `fts3CloseMethod`
    fn close(&mut self, db: &mut Connection) {
        let _ = self.with(db, |c, w| {
            w.clear_cursor(c);
            Ok(())
        });
    }
}

// ---------------------------------------------------------------------------
// Auxiliary functions
// ---------------------------------------------------------------------------

/// `fts3FunctionArg`: the cursor the first argument points to.
fn function_arg(name: &str, v: &Mem) -> Result<Arc<Mutex<CursorState>>, (ErrorCode, Vec<u8>)> {
    v.value_pointer("fts3cursor")
        .and_then(|p| p.downcast::<Mutex<CursorState>>().ok())
        .ok_or_else(|| {
            (
                ErrorCode::ERROR,
                format!("illegal first argument to {name}").into_bytes(),
            )
        })
}

/// Run `f` on the cursor of the first argument and its table.
fn with_cursor(
    name: &str,
    db: &mut Connection,
    args: &mut [Mem],
    f: impl FnOnce(&mut CursorState, &mut W<'_>, &mut [Mem]) -> crate::vdbe::func::ConnFnResult,
) -> crate::vdbe::func::ConnFnResult {
    let arc = function_arg(name, &args[0])?;
    let mut c = lock_cursor(&arc).map_err(|e| (e, e.errstr().as_bytes().to_vec()))?;
    let table = c.table.clone();
    let mut t = lock_table(&table).map_err(|e| (e, e.errstr().as_bytes().to_vec()))?;
    let mut w = W { t: &mut t, db };
    f(&mut c, &mut w, args)
}

/// An error result with no message of its own (`sqlite3_result_error_code`).
pub(crate) fn code_err(rc: ErrorCode) -> (ErrorCode, Vec<u8>) {
    (rc, rc.errstr().as_bytes().to_vec())
}

/// `fts3SnippetFunc`
fn snippet_func(db: &mut Connection, args: &mut [Mem]) -> crate::vdbe::func::ConnFnResult {
    if args.len() > 6 {
        return Err((
            ErrorCode::ERROR,
            b"wrong number of arguments to function snippet()".to_vec(),
        ));
    }
    with_cursor("snippet", db, args, |c, w, args| {
        let n_val = args.len();
        let mut start: Option<Vec<u8>> = Some(b"<b>".to_vec());
        let mut end: Option<Vec<u8>> = Some(b"</b>".to_vec());
        let mut ellipsis: Option<Vec<u8>> = Some(b"<b>...</b>".to_vec());
        let mut i_col: i64 = -1;
        let mut n_token: i64 = 15;
        if n_val >= 6 {
            n_token = args[5].int_value();
        }
        if n_val >= 5 {
            i_col = args[4].int_value();
        }
        if n_val >= 4 {
            ellipsis = args[3].value_text(Encoding::Utf8).map(<[u8]>::to_vec);
        }
        if n_val >= 3 {
            end = args[2].value_text(Encoding::Utf8).map(<[u8]>::to_vec);
        }
        if n_val >= 2 {
            start = args[1].value_text(Encoding::Utf8).map(<[u8]>::to_vec);
        }
        let (Some(start), Some(end), Some(ellipsis)) = (start, end, ellipsis) else {
            return Err(code_err(ErrorCode::NOMEM));
        };
        if n_token == 0 || i_col >= w.t.cols.len() as i64 {
            return Ok(Mem::from_text(b"", Encoding::Utf8));
        }
        w.cursor_seek(c).map_err(code_err)?;
        let i_col = if i_col < 0 { -1 } else { i_col };
        let n_token = n_token.clamp(-64, 64);
        super::snippet::snippet(c, w, &start, &end, &ellipsis, i_col as i32, n_token as i32)
    })
}

/// `fts3OffsetsFunc`
fn offsets_func(db: &mut Connection, args: &mut [Mem]) -> crate::vdbe::func::ConnFnResult {
    with_cursor("offsets", db, args, |c, w, _| {
        w.cursor_seek(c).map_err(code_err)?;
        super::snippet::offsets(c, w)
    })
}

/// `fts3OptimizeFunc` and `sqlite3Fts3Optimize`.  The table is not
/// locked while the SAVEPOINT statements run, as they reach its
/// savepoint methods.
fn optimize_func(db: &mut Connection, args: &mut [Mem]) -> crate::vdbe::func::ConnFnResult {
    let arc = function_arg("optimize", &args[0])?;
    let table = lock_cursor(&arc).map_err(code_err)?.table.clone();
    let exec = |db: &mut Connection, sql: &[u8]| match db.exec(sql, None) {
        Ok(()) => Ok(()),
        Err((e, _)) => Err(e),
    };
    let mut r = exec(db, b"SAVEPOINT fts3");
    if r.is_ok() {
        r = match lock_table(&table) {
            Ok(mut t) => {
                let mut w = W { t: &mut t, db };
                w.do_optimize(true)
            }
            Err(e) => Err(e),
        };
        if matches!(r, Ok(()) | Err(ErrorCode::DONE)) {
            if let Err(e) = exec(db, b"RELEASE fts3") {
                r = Err(e);
            }
        } else {
            let _ = exec(db, b"ROLLBACK TO fts3");
            let _ = exec(db, b"RELEASE fts3");
        }
    }
    if let Ok(mut t) = lock_table(&table) {
        let mut w = W { t: &mut t, db };
        w.segments_close();
    }
    match r {
        Ok(()) => Ok(Mem::from_text(b"Index optimized", Encoding::Utf8)),
        Err(ErrorCode::DONE) => Ok(Mem::from_text(b"Index already optimal", Encoding::Utf8)),
        Err(rc) => Err(code_err(rc)),
    }
}

/// `fts3MatchinfoFunc`
fn matchinfo_func(db: &mut Connection, args: &mut [Mem]) -> crate::vdbe::func::ConnFnResult {
    with_cursor("matchinfo", db, args, |c, w, args| {
        let arg = if args.len() > 1 {
            args[1].value_text(Encoding::Utf8).map(<[u8]>::to_vec)
        } else {
            None
        };
        super::snippet::matchinfo(c, w, arg.as_deref())
    })
}
