//! Port of `dbstat.c`: the `dbstat` virtual table, which reports the
//! space used by every page of each table and index of a database (or,
//! with `aggregate=TRUE`, by each b-tree as a whole).
//!
//! The pages are read from the pager and decoded here; the b-trees to
//! visit come from a query of the schema table on the same connection.

use std::sync::Arc;

use crate::connection::Connection;
use crate::error::ErrorCode;
use crate::os::FileControl;
use crate::printf::{Arg, mprintf_internal};
use crate::util::varint::{get_varint, get_varint32};
use crate::vdbe::Mem;
use crate::vdbe::api::Statement;
use crate::vdbe::exec::Step;
use crate::vdbe::func::FuncContext;
use crate::vtab::{
    CreateKind, IndexInfo, Module, VTab, VTabCursor, VtabError, VtabResult, config, constraint_op,
    scan_flag,
};

/// `DBSTAT_PAGE_PADDING_BYTES`: zeros after each page copy, so a corrupt
/// page cannot make the decoder read past the buffer.
const PAGE_PADDING: usize = 256;

/// `zDbstatSchema`
const SCHEMA: &str = "CREATE TABLE x( name       TEXT, path       TEXT, pageno     INTEGER, \
pagetype   TEXT, ncell      INTEGER, payload    INTEGER, unused     INTEGER, mx_payload INTEGER, \
pgoffset   INTEGER, pgsize     INTEGER, schema     TEXT HIDDEN, aggregate  BOOLEAN HIDDEN)";

/// The deepest b-tree a cursor follows (`ArraySize(StatCursor.aPage)`).
const MAX_DEPTH: usize = 32;

/// `ZIPVFS_CTRL_OFFSET_AND_SIZE`: the file control a ZIPVFS answers with a
/// page's place and size in the file.
const FCNTL_ZIPVFS_OFFSET_AND_SIZE: i32 = 230440;

/// The `dbstat` module (`sqlite3DbstatRegister`).
#[derive(Debug)]
struct DbstatModule;

/// `StatTable`
#[derive(Debug)]
struct StatTable {
    /// `iDb`: the database to analyze unless `schema=` says otherwise.
    i_db: usize,
}

/// `StatCell`: the size of one cell of a b-tree page.
#[derive(Debug, Default, Clone)]
struct StatCell {
    /// `nLocal`: bytes of payload on the page.
    n_local: i32,
    /// `iChildPg`: the child page (0 on a leaf).
    child: u32,
    /// `aOvfl`: the overflow pages.
    ovfl: Vec<u32>,
    /// `nLastOvfl`: bytes of payload on the last overflow page.
    n_last_ovfl: i32,
    /// `iOvfl`: the next of `ovfl` to report.
    i_ovfl: usize,
}

/// `StatPage`: one page on the path from the root to the current page.
#[derive(Debug, Default)]
struct StatPage {
    /// `iPgno`
    pgno: u32,
    /// `aPg`: a copy of the page, with [`PAGE_PADDING`] zeros after it.
    pg: Vec<u8>,
    /// `iCell`: the current cell.
    i_cell: i32,
    /// `zPath`
    path: Option<String>,
    /// `flags`: the page's flags byte (0 if it is corrupt).
    flags: u8,
    /// `nCell`
    n_cell: i32,
    /// `nUnused`
    n_unused: i32,
    /// `aCell`
    cells: Vec<StatCell>,
    /// `iRightChildPg`
    right_child: u32,
    /// `nMxPayload`
    n_mx_payload: i32,
}

impl StatPage {
    /// `statClearCells`
    fn clear_cells(&mut self) {
        self.cells.clear();
        self.n_cell = 0;
    }

    /// `statClearPage`: forget all but the page buffer.
    fn clear(&mut self) {
        let pg = std::mem::take(&mut self.pg);
        *self = StatPage {
            pg,
            ..StatPage::default()
        };
    }
}

/// `StatCursor`
struct StatCursor {
    /// `pStmt`: the b-trees to visit.
    stmt: Option<Statement>,
    /// `isEof`
    is_eof: bool,
    /// `isAgg`: one row per b-tree.
    is_agg: bool,
    /// `iDb`
    i_db: usize,
    /// `aPage`: the pages on the path to the current page.
    pages: Vec<StatPage>,
    /// `iPage`: the current entry of `pages` (-1 before a b-tree).
    i_page: i32,
    /// The values of the row.
    pageno: u32,
    name: Option<Vec<u8>>,
    path: Option<String>,
    pagetype: &'static str,
    n_page: i64,
    n_cell: i64,
    n_mx_payload: i64,
    n_unused: i64,
    n_payload: i64,
    offset: i64,
    sz_page: i64,
}

/// A big-endian 2-byte number at `i` (0 past the end).
fn get2(a: &[u8], i: usize) -> i32 {
    match a.get(i..i + 2) {
        Some(b) => i32::from(b[0]) << 8 | i32::from(b[1]),
        None => 0,
    }
}

/// A big-endian 4-byte number at `i` (0 past the end).
fn get4(a: &[u8], i: usize) -> u32 {
    match a.get(i..i + 4) {
        Some(b) => u32::from_be_bytes([b[0], b[1], b[2], b[3]]),
        None => 0,
    }
}

/// `getLocalPayload`: the bytes of a cell's payload kept on its page.
fn local_payload(n_usable: i32, flags: u8, n_total: i64) -> i32 {
    let n_min = (n_usable - 12) * 32 / 255 - 23;
    let n_max = if flags == 0x0D {
        n_usable - 35
    } else {
        (n_usable - 12) * 64 / 255 - 23
    };
    let modulus = i64::from(n_usable - 4);
    let n_local = if modulus > 0 {
        i64::from(n_min) + (n_total - i64::from(n_min)) % modulus
    } else {
        i64::from(n_min)
    };
    if n_local > i64::from(n_max) {
        n_min
    } else {
        n_local as i32
    }
}

/// The b-tree of database `i_db`, if it is open.
fn btree(db: &mut Connection, i_db: usize) -> VtabResult<&mut crate::btree::Btree> {
    db.dbs
        .get_mut(i_db)
        .and_then(|d| d.bt.as_mut())
        .ok_or_else(|| VtabError::code(ErrorCode::ERROR))
}

/// `statGetPage`: copy page `pgno` into `p`.
fn get_page(db: &mut Connection, i_db: usize, pgno: u32, p: &mut StatPage) -> ErrorCode {
    let Ok(bt) = btree(db, i_db) else {
        return ErrorCode::ERROR;
    };
    let pgsz = bt.page_size() as usize;
    if p.pg.len() != pgsz + PAGE_PADDING {
        p.pg = vec![0; pgsz + PAGE_PADDING];
    }
    let pager = bt.pager_mut();
    match pager.get(pgno, 0) {
        Ok(id) => {
            let data = pager.data(id);
            let n = pgsz.min(data.len());
            p.pg[..n].copy_from_slice(&data[..n]);
            pager.unref(id);
            ErrorCode::OK
        }
        Err(rc) => rc,
    }
}

/// `statDecodePage`: the cells, the unused space and the children of the
/// page in `p` (marked corrupt, `flags` 0, if it does not parse).
fn decode_page(db: &mut Connection, i_db: usize, p: &mut StatPage) -> ErrorCode {
    let (sz_page, n_usable) = match btree(db, i_db) {
        Ok(bt) => (
            bt.page_size() as i32,
            bt.page_size() as i32 - bt.reserve() as i32,
        ),
        Err(_) => return ErrorCode::ERROR,
    };
    let hdr = if p.pgno == 1 { 100 } else { 0 };
    let a = &p.pg;
    p.flags = a.get(hdr).copied().unwrap_or(0);
    let corrupt = |p: &mut StatPage| {
        p.flags = 0;
        p.clear_cells();
        ErrorCode::OK
    };
    let (is_leaf, mut n_hdr) = match p.flags {
        0x0A | 0x0D => (true, 8),
        0x05 | 0x02 => (false, 12),
        _ => return corrupt(p),
    };
    if p.pgno == 1 {
        n_hdr += 100;
    }
    p.n_cell = get2(a, hdr + 3);
    p.n_mx_payload = 0;
    let mut n_unused = get2(a, hdr + 5) - n_hdr - 2 * p.n_cell;
    n_unused += i32::from(a.get(hdr + 7).copied().unwrap_or(0));
    let mut off = get2(a, hdr + 1);
    while off != 0 {
        if off >= sz_page {
            return corrupt(p);
        }
        n_unused += get2(a, off as usize + 2);
        let next = get2(a, off as usize);
        if next < off + 4 && next > 0 {
            return corrupt(p);
        }
        off = next;
    }
    p.n_unused = n_unused;
    p.right_child = if is_leaf { 0 } else { get4(a, hdr + 8) };

    let mut cells = Vec::with_capacity(p.n_cell.max(0) as usize);
    for i in 0..p.n_cell.max(0) {
        let mut cell = StatCell::default();
        let mut off = get2(&p.pg, (n_hdr + i * 2) as usize);
        if off < n_hdr || off >= sz_page {
            return corrupt(p);
        }
        if !is_leaf {
            cell.child = get4(&p.pg, off as usize);
            off += 4;
        }
        if p.flags != 0x05 {
            // (A table interior node has no payload.)
            let (n_payload, n) = get_varint32(p.pg.get(off as usize..).unwrap_or(&[]));
            off += n as i32;
            if p.flags == 0x0D {
                let (_, n) = get_varint(p.pg.get(off as usize..).unwrap_or(&[]));
                off += n as i32;
            }
            if n_payload as i64 > i64::from(p.n_mx_payload) {
                p.n_mx_payload = n_payload as i32;
            }
            let n_local = local_payload(n_usable, p.flags, i64::from(n_payload));
            if n_local < 0 {
                return corrupt(p);
            }
            cell.n_local = n_local;
            if n_payload > n_local as u32 {
                let rest = n_payload - n_local as u32;
                let per = (n_usable - 4) as u32;
                let n_ovfl = rest.div_ceil(per);
                if off + n_local + 4 > n_usable || n_payload > 0x7fff_ffff {
                    return corrupt(p);
                }
                cell.n_last_ovfl = (rest - (n_ovfl - 1) * per) as i32;
                cell.ovfl = Vec::with_capacity(n_ovfl as usize);
                cell.ovfl.push(get4(&p.pg, (off + n_local) as usize));
                for j in 1..n_ovfl as usize {
                    let prev = cell.ovfl[j - 1];
                    let Ok(bt) = btree(db, i_db) else {
                        return ErrorCode::ERROR;
                    };
                    let pager = bt.pager_mut();
                    match pager.get(prev, 0) {
                        Ok(id) => {
                            cell.ovfl.push(get4(pager.data(id), 0));
                            pager.unref(id);
                        }
                        Err(rc) => {
                            p.cells = cells;
                            return rc;
                        }
                    }
                }
            }
        }
        cells.push(cell);
    }
    p.cells = cells;
    ErrorCode::OK
}

impl StatCursor {
    /// `statResetCsr`
    fn reset(&mut self, db: &mut Connection) {
        for p in &mut self.pages {
            *p = StatPage::default();
        }
        if let Some(st) = self.stmt.as_mut() {
            st.reset(db);
        }
        self.i_page = 0;
        self.path = None;
        self.is_eof = false;
    }

    /// `statResetCounts`
    fn reset_counts(&mut self) {
        self.n_cell = 0;
        self.n_mx_payload = 0;
        self.n_unused = 0;
        self.n_payload = 0;
        self.sz_page = 0;
        self.n_page = 0;
    }

    /// `statSizeAndOffset`: the place of page `pageno` in the file, and
    /// its size added to `sz_page`.
    fn size_and_offset(&mut self, db: &mut Connection) {
        let Ok(bt) = btree(db, self.i_db) else {
            return;
        };
        let pgsz = i64::from(bt.page_size());
        // (A ZIPVFS answers this; any other file does not.)
        let mut fc = FileControl::Other {
            op: FCNTL_ZIPVFS_OFFSET_AND_SIZE,
            arg: i64::from(self.pageno),
        };
        let _ = bt.pager_mut().file_control(&mut fc);
        self.sz_page += pgsz;
        self.offset = self.sz_page * (i64::from(self.pageno) - 1);
    }

    /// The stepping statement's current b-tree name.
    fn stmt_name(&mut self, db: &mut Connection) -> Option<Vec<u8>> {
        self.stmt.as_mut().and_then(|st| st.column_text(db, 0))
    }

    /// The end of the b-trees: reset the statement.
    fn finish(&mut self, db: &mut Connection) -> VtabResult<()> {
        self.is_eof = true;
        let rc = self.stmt.as_mut().map_or(ErrorCode::OK, |st| st.reset(db));
        if rc != ErrorCode::OK {
            return Err(VtabError::code(rc));
        }
        Ok(())
    }

    /// `statNext`
    fn advance(&mut self, db: &mut Connection) -> VtabResult<()> {
        self.path = None;
        loop {
            // (statNextRestart)
            let mut rc;
            if self.i_page < 0 {
                // Start on the next b-tree.
                self.reset_counts();
                let step = match self.stmt.as_mut() {
                    Some(st) => st.step(db),
                    None => Ok(Step::Done),
                };
                if !matches!(step, Ok(Step::Row)) {
                    return self.finish(db);
                }
                let root = self.stmt.as_mut().map_or(0, |st| st.column_int64(db, 1)) as u32;
                let n_page = btree(db, self.i_db)?.pager().page_count();
                if n_page == 0 {
                    return self.finish(db);
                }
                rc = get_page(db, self.i_db, root, &mut self.pages[0]);
                self.pages[0].pgno = root;
                self.pages[0].i_cell = 0;
                if !self.is_agg {
                    self.pages[0].path = Some("/".to_string());
                }
                self.i_page = 0;
                self.n_page = 1;
            } else {
                // Go on with the b-tree begun.
                let ip = self.i_page as usize;
                if !self.is_agg {
                    self.reset_counts();
                }
                loop {
                    let p = &self.pages[ip];
                    if p.i_cell >= p.n_cell {
                        break;
                    }
                    let ic = p.i_cell as usize;
                    while self.pages[ip].cells[ic].i_ovfl < self.pages[ip].cells[ic].ovfl.len() {
                        let n_usable = {
                            let bt = btree(db, self.i_db)?;
                            i64::from(bt.page_size()) - i64::from(bt.reserve())
                        };
                        let cell = &self.pages[ip].cells[ic];
                        let i_ovfl = cell.i_ovfl;
                        let last = i_ovfl + 1 == cell.ovfl.len();
                        let n_last = i64::from(cell.n_last_ovfl);
                        self.n_page += 1;
                        self.pageno = cell.ovfl[i_ovfl];
                        self.size_and_offset(db);
                        if !last {
                            self.n_payload += n_usable - 4;
                        } else {
                            self.n_payload += n_last;
                            self.n_unused += n_usable - 4 - n_last;
                        }
                        self.pages[ip].cells[ic].i_ovfl += 1;
                        if !self.is_agg {
                            self.name = self.stmt_name(db);
                            self.pagetype = "overflow";
                            let p = &self.pages[ip];
                            self.path = Some(format!(
                                "{}{:03x}+{:06x}",
                                p.path.as_deref().unwrap_or(""),
                                p.i_cell,
                                i_ovfl
                            ));
                            return Ok(());
                        }
                    }
                    if self.pages[ip].right_child != 0 {
                        break;
                    }
                    self.pages[ip].i_cell += 1;
                }
                let p = &self.pages[ip];
                if p.right_child == 0 || p.i_cell > p.n_cell {
                    self.pages[ip].clear();
                    self.i_page -= 1;
                    if self.is_agg && self.i_page < 0 {
                        // The whole b-tree is measured.
                        return Ok(());
                    }
                    continue;
                }
                self.i_page += 1;
                if self.i_page as usize >= MAX_DEPTH {
                    self.reset(db);
                    return Err(VtabError::code(ErrorCode::CORRUPT));
                }
                let child = if p.i_cell == p.n_cell {
                    p.right_child
                } else {
                    p.cells[p.i_cell as usize].child
                };
                let path = p.path.clone();
                let i_cell = p.i_cell;
                let mut next = std::mem::take(&mut self.pages[ip + 1]);
                next.pgno = child;
                rc = get_page(db, self.i_db, child, &mut next);
                self.n_page += 1;
                next.i_cell = 0;
                if !self.is_agg {
                    next.path = Some(format!("{}{:03x}/", path.as_deref().unwrap_or(""), i_cell));
                }
                self.pages[ip + 1] = next;
                self.pages[ip].i_cell += 1;
            }

            // The row of the current page.
            if rc == ErrorCode::OK {
                let ip = self.i_page as usize;
                self.name = self.stmt_name(db);
                self.pageno = self.pages[ip].pgno;
                let mut page = std::mem::take(&mut self.pages[ip]);
                rc = decode_page(db, self.i_db, &mut page);
                self.pages[ip] = page;
                if rc == ErrorCode::OK {
                    self.size_and_offset(db);
                    let p = &self.pages[ip];
                    self.pagetype = match p.flags {
                        0x05 | 0x02 => "internal",
                        0x0D | 0x0A => "leaf",
                        _ => "corrupted",
                    };
                    self.n_cell += i64::from(p.n_cell);
                    self.n_unused += i64::from(p.n_unused);
                    if i64::from(p.n_mx_payload) > self.n_mx_payload {
                        self.n_mx_payload = i64::from(p.n_mx_payload);
                    }
                    if !self.is_agg {
                        self.path = p.path.clone();
                    }
                    let n_payload: i64 = p.cells.iter().map(|c| i64::from(c.n_local)).sum();
                    self.n_payload += n_payload;
                    if self.is_agg {
                        continue;
                    }
                }
            }
            if rc != ErrorCode::OK {
                return Err(VtabError::code(rc));
            }
            return Ok(());
        }
    }
}

impl Module for DbstatModule {
    /// `statConnect`
    fn connect(&self, db: &mut Connection, args: &[Vec<u8>]) -> VtabResult<Box<dyn VTab>> {
        let i_db = match args.get(3) {
            Some(a) => {
                let name = crate::util::strings::dequoted(a);
                match super::build::find_db_name(db, &name) {
                    Some(i) => i,
                    None => {
                        return Err(VtabError::error(format!(
                            "no such database: {}",
                            String::from_utf8_lossy(a)
                        )));
                    }
                }
            }
            None => 0,
        };
        db.vtab_config(config::DIRECTONLY, 0);
        let rc = db.declare_vtab(SCHEMA);
        if rc != ErrorCode::OK {
            return Err(VtabError::new(rc, db.errmsg()));
        }
        Ok(Box::new(StatTable { i_db }))
    }

    fn create_kind(&self) -> CreateKind {
        CreateKind::Eponymous
    }
}

impl VTab for StatTable {
    /// `statBestIndex`: `idxNum` bit 0x01 for `schema=?`, 0x02 for
    /// `name=?`, 0x04 for `aggregate=?`, 0x08 when the rows come in the
    /// order asked for.
    fn best_index(&mut self, p: &mut IndexInfo) -> VtabResult<()> {
        let (mut i_schema, mut i_name, mut i_agg) = (None, None, None);
        for (i, c) in p.constraints.iter().enumerate() {
            if c.op != constraint_op::EQ {
                continue;
            }
            if !c.usable {
                // (dbstat is always the right-most table of a join.)
                return Err(VtabError::code(ErrorCode::CONSTRAINT));
            }
            match c.i_column {
                0 => i_name = Some(i),
                10 => i_schema = Some(i),
                11 => i_agg = Some(i),
                _ => {}
            }
        }
        let mut n = 0;
        if let Some(i) = i_schema {
            n += 1;
            p.usage[i].argv_index = n;
            p.usage[i].omit = true;
            p.idx_num |= 0x01;
        }
        if let Some(i) = i_name {
            n += 1;
            p.usage[i].argv_index = n;
            p.idx_num |= 0x02;
        }
        if let Some(i) = i_agg {
            n += 1;
            p.usage[i].argv_index = n;
            p.idx_num |= 0x04;
        }
        p.estimated_cost = 1.0;
        let ob = &p.order_by;
        if (ob.len() == 1 && ob[0].i_column == 0 && !ob[0].desc)
            || (ob.len() == 2
                && ob[0].i_column == 0
                && !ob[0].desc
                && ob[1].i_column == 1
                && !ob[1].desc)
        {
            p.order_by_consumed = true;
            p.idx_num |= 0x08;
        }
        p.idx_flags |= scan_flag::HEX;
        Ok(())
    }

    /// `statOpen`
    fn open(&mut self) -> VtabResult<Box<dyn VTabCursor>> {
        Ok(Box::new(StatCursor {
            stmt: None,
            is_eof: false,
            is_agg: false,
            i_db: self.i_db,
            pages: (0..MAX_DEPTH).map(|_| StatPage::default()).collect(),
            i_page: 0,
            pageno: 0,
            name: None,
            path: None,
            pagetype: "",
            n_page: 0,
            n_cell: 0,
            n_mx_payload: 0,
            n_unused: 0,
            n_payload: 0,
            offset: 0,
            sz_page: 0,
        }))
    }
}

impl VTabCursor for StatCursor {
    /// `statFilter`
    fn filter(
        &mut self,
        db: &mut Connection,
        idx_num: i32,
        _idx_str: Option<&[u8]>,
        args: &mut [Mem],
    ) -> VtabResult<()> {
        self.reset(db);
        if let Some(st) = self.stmt.take() {
            st.finalize(db);
        }
        let mut args = args.iter_mut();
        let i_db_tab = self.i_db;
        if idx_num & 0x01 != 0 {
            let z = args
                .next()
                .and_then(|a| a.value_text(crate::utf::Encoding::Utf8).map(<[u8]>::to_vec))
                .unwrap_or_default();
            match super::build::find_db_name(db, &z) {
                Some(i) => self.i_db = i,
                None => {
                    self.i_db = 0;
                    self.is_eof = true;
                    return Ok(());
                }
            }
        } else {
            self.i_db = i_db_tab;
        }
        let name = if idx_num & 0x02 != 0 {
            args.next()
                .and_then(|a| a.value_text(crate::utf::Encoding::Utf8).map(<[u8]>::to_vec))
        } else {
            None
        };
        self.is_agg = idx_num & 0x04 != 0 && args.next().is_some_and(|a| a.real_value() != 0.0);
        let schema = db
            .dbs
            .get(self.i_db)
            .map(|d| d.name.clone())
            .unwrap_or_default();
        let mut sql = mprintf_internal(
            i64::MAX,
            b"SELECT * FROM (SELECT 'sqlite_schema' AS name,1 AS rootpage,'table' AS type \
UNION ALL SELECT name,rootpage,type FROM \"%w\".sqlite_schema WHERE rootpage!=0)",
            &[Arg::from(schema.as_bytes())],
        )
        .unwrap_or_default();
        if let Some(z) = &name {
            sql.extend(
                mprintf_internal(i64::MAX, b"WHERE name=%Q", &[Arg::from(&z[..])])
                    .unwrap_or_default(),
            );
        }
        if idx_num & 0x08 != 0 {
            sql.extend_from_slice(b" ORDER BY name");
        }
        match db.prepare_v2(&sql) {
            Ok((st, _)) => self.stmt = st,
            Err(rc) => return Err(VtabError::new(rc, db.errmsg())),
        }
        self.i_page = -1;
        self.advance(db)
    }

    fn next(&mut self, db: &mut Connection) -> VtabResult<()> {
        self.advance(db)
    }

    fn eof(&self) -> bool {
        self.is_eof
    }

    /// `statColumn`
    fn column(&mut self, db: &mut Connection, ctx: &mut FuncContext<'_>, i: i32) -> VtabResult<()> {
        match i {
            0 => match &self.name {
                Some(z) => ctx.result_text(z),
                None => ctx.result_null(),
            },
            1 => {
                if !self.is_agg {
                    match &self.path {
                        Some(z) => ctx.result_text(z.as_bytes()),
                        None => ctx.result_null(),
                    }
                }
            }
            2 => ctx.result_int(if self.is_agg {
                self.n_page
            } else {
                i64::from(self.pageno)
            }),
            3 => {
                if !self.is_agg {
                    ctx.result_text(self.pagetype.as_bytes());
                }
            }
            4 => ctx.result_int(self.n_cell),
            5 => ctx.result_int(self.n_payload),
            6 => ctx.result_int(self.n_unused),
            7 => ctx.result_int(self.n_mx_payload),
            8 => {
                if !self.is_agg {
                    ctx.result_int(self.offset);
                }
            }
            9 => ctx.result_int(self.sz_page),
            10 => {
                let z = db
                    .dbs
                    .get(self.i_db)
                    .map(|d| d.name.clone())
                    .unwrap_or_default();
                ctx.result_text(z.as_bytes());
            }
            _ => ctx.result_int(i64::from(self.is_agg)),
        }
        Ok(())
    }

    /// `statRowid`
    fn rowid(&mut self, _db: &mut Connection) -> VtabResult<i64> {
        Ok(i64::from(self.pageno))
    }

    /// `statClose`
    fn close(&mut self, db: &mut Connection) {
        self.reset(db);
        if let Some(st) = self.stmt.take() {
            st.finalize(db);
        }
    }
}

/// `sqlite3DbstatRegister`: add the `dbstat` module to `db` (which a
/// build with `SQLITE_ENABLE_DBSTAT_VTAB` does for every connection; as
/// with FTS5 and R-Tree, the application calls this).
pub fn register(db: &mut Connection) -> ErrorCode {
    db.create_module("dbstat", Some(Arc::new(DbstatModule)))
}
