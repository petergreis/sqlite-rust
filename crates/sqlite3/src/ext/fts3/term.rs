//! `fts3_term.c` (test builds): the `fts4term` virtual table, which lists
//! every entry of the index of an FTS table.

use std::sync::{Arc, Mutex};

use super::main::lock_table;
use super::table::*;
use super::write::{
    MultiSegReader, SegFilter, SEGCURSOR_ALL, SEGMENT_IGNORE_EMPTY, SEGMENT_REQUIRE_POS,
    SEGMENT_SCAN,
};
use crate::connection::Connection;
use crate::error::ErrorCode;
use crate::vdbe::func::FuncContext;
use crate::vdbe::Mem;
use crate::vtab::{CreateKind, IndexInfo, Module, VTab, VTabCursor, VtabError, VtabResult};

/// `FTS3_TERMS_SCHEMA`
const SCHEMA: &str = "CREATE TABLE x(term, docid, col, pos)";

/// The `fts4term` module.
pub struct TermModule;

impl std::fmt::Debug for TermModule {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TermModule").finish_non_exhaustive()
    }
}

impl Module for TermModule {
    /// `fts3termConnectMethod`
    fn connect(&self, db: &mut Connection, argv: &[Vec<u8>]) -> VtabResult<Box<dyn VTab>> {
        let mut argc = argv.len();
        let mut i_index = 0;
        if argc == 5 {
            i_index = super::write::atoi(&argv[4]);
            argc -= 1;
        }
        if argc != 4 {
            return Err(VtabError::error(
                "wrong number of arguments to fts4term constructor",
            ));
        }
        let rc = db.declare_vtab(SCHEMA);
        if rc != ErrorCode::OK {
            return Err(VtabError::code(rc));
        }
        let name = super::doclist::dequote(&argv[3]);
        let zdb = &argv[1][..argv[1]
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(argv[1].len())];
        let mut t = Fts3Table::bare(zdb, &name);
        t.index = (0..=i_index.max(0)).map(|_| Index::default()).collect();
        Ok(Box::new(TermTable {
            i_index,
            t: Arc::new(Mutex::new(t)),
        }))
    }

    fn create_kind(&self) -> CreateKind {
        CreateKind::Eponymous
    }
}

/// An `fts4term` table.
pub struct TermTable {
    i_index: i32,
    t: Arc<Mutex<Fts3Table>>,
}

impl std::fmt::Debug for TermTable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TermTable").finish_non_exhaustive()
    }
}

impl VTab for TermTable {
    /// `fts3termBestIndexMethod`
    fn best_index(&mut self, info: &mut IndexInfo) -> VtabResult<()> {
        if !info.order_by.is_empty() {
            let all = info
                .order_by
                .iter()
                .enumerate()
                .all(|(i, o)| o.i_column == i as i32 && !o.desc);
            if all {
                info.order_by_consumed = true;
            }
        }
        Ok(())
    }

    fn open(&mut self) -> VtabResult<Box<dyn VTabCursor>> {
        Ok(Box::new(TermCursor {
            t: self.t.clone(),
            i_index: self.i_index,
            csr: MultiSegReader::default(),
            is_eof: false,
            next: None,
            rowid: 0,
            docid: 0,
            i_col: 0,
            i_pos: 0,
        }))
    }

    fn disconnect(&mut self, db: &mut Connection) {
        if let Ok(mut t) = lock_table(&self.t) {
            t.finalize_all(db);
        }
    }
}

/// An `fts4term` cursor.
pub struct TermCursor {
    t: Arc<Mutex<Fts3Table>>,
    i_index: i32,
    csr: MultiSegReader,
    is_eof: bool,
    /// `pNext` (`None`: no doclist yet)
    next: Option<usize>,
    rowid: i64,
    docid: i64,
    i_col: i32,
    i_pos: i32,
}

impl std::fmt::Debug for TermCursor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TermCursor").finish_non_exhaustive()
    }
}

impl TermCursor {
    /// `fts3termNextMethod`
    fn next_inner(&mut self, w: &mut W<'_>) -> R<()> {
        self.rowid += 1;
        let a_end = self.csr.n_doclist.saturating_sub(1);
        if self.next.map_or(true, |p| p >= a_end) {
            if !w.seg_reader_step(&mut self.csr)? {
                self.is_eof = true;
                return Ok(());
            }
            self.i_col = 0;
            self.i_pos = 0;
            let (d, k) = super::doclist::get_varint(&self.csr.doclist, 0);
            self.docid = d;
            self.next = Some(k);
        }
        let a = &self.csr.doclist;
        let mut p = self.next.unwrap_or(0);
        let (mut v, k) = super::doclist::get_varint(a, p);
        p += k;
        if v == 0 {
            let (d, k) = super::doclist::get_varint(a, p);
            p += k;
            self.docid = self.docid.wrapping_add(d);
            let (x, k) = super::doclist::get_varint(a, p);
            p += k;
            v = x;
            self.i_col = 0;
            self.i_pos = 0;
        }
        if v == 1 {
            let (c, k) = super::doclist::get_varint(a, p);
            p += k;
            self.i_col = self.i_col.wrapping_add(c as i32);
            self.i_pos = 0;
            let (x, k) = super::doclist::get_varint(a, p);
            p += k;
            v = x;
        }
        self.i_pos = self.i_pos.wrapping_add((v - 2) as i32);
        self.next = Some(p);
        Ok(())
    }

    fn with(
        &mut self,
        db: &mut Connection,
        f: impl FnOnce(&mut TermCursor, &mut W<'_>) -> R<()>,
    ) -> VtabResult<()> {
        let table = self.t.clone();
        let mut t = lock_table(&table).map_err(VtabError::code)?;
        let mut w = W { t: &mut t, db };
        f(self, &mut w).map_err(VtabError::code)
    }
}

impl VTabCursor for TermCursor {
    /// `fts3termFilterMethod`
    fn filter(
        &mut self,
        db: &mut Connection,
        _idx_num: i32,
        _idx_str: Option<&[u8]>,
        _args: &mut [Mem],
    ) -> VtabResult<()> {
        self.with(db, |c, w| {
            c.is_eof = false;
            c.next = None;
            c.rowid = 0;
            c.docid = 0;
            c.i_col = 0;
            c.i_pos = 0;
            let (csr, r) = w.seg_reader_cursor(0, c.i_index, SEGCURSOR_ALL, None, false, true);
            c.csr = csr;
            r?;
            w.seg_reader_start(
                &mut c.csr,
                SegFilter {
                    term: None,
                    i_col: 0,
                    flags: SEGMENT_REQUIRE_POS | SEGMENT_IGNORE_EMPTY | SEGMENT_SCAN,
                },
            )?;
            c.next_inner(w)
        })
    }

    fn next(&mut self, db: &mut Connection) -> VtabResult<()> {
        self.with(db, |c, w| c.next_inner(w))
    }

    fn eof(&self) -> bool {
        self.is_eof
    }

    fn column(
        &mut self,
        _db: &mut Connection,
        ctx: &mut FuncContext<'_>,
        i: i32,
    ) -> VtabResult<()> {
        match i {
            0 => ctx.result_text(&self.csr.term),
            1 => ctx.result_int(self.docid),
            2 => ctx.result_int(i64::from(self.i_col)),
            _ => ctx.result_int(i64::from(self.i_pos)),
        }
        Ok(())
    }

    fn rowid(&mut self, _db: &mut Connection) -> VtabResult<i64> {
        Ok(self.rowid)
    }

    fn close(&mut self, db: &mut Connection) {
        let _ = self.with(db, |_, w| {
            w.segments_close();
            Ok(())
        });
    }
}

/// `sqlite3Fts3InitTerm`
pub(crate) fn init(db: &mut Connection) -> Result<(), ErrorCode> {
    match db.create_module("fts4term", Some(Arc::new(TermModule))) {
        ErrorCode::OK => Ok(()),
        rc => Err(rc),
    }
}
