//! `fts3_aux.c`: the `fts4aux` virtual table, which shows the terms of the
//! index of an FTS table and their counts.

use std::sync::{Arc, Mutex};

use super::main::lock_table;
use super::table::*;
use super::write::{
    MultiSegReader, SEGCURSOR_ALL, SEGMENT_IGNORE_EMPTY, SEGMENT_REQUIRE_POS, SEGMENT_SCAN,
    SegFilter,
};
use crate::connection::Connection;
use crate::error::ErrorCode;
use crate::utf::Encoding;
use crate::vdbe::Mem;
use crate::vdbe::func::FuncContext;
use crate::vdbe::mem::datatype;
use crate::vtab::{
    CreateKind, IndexInfo, Module, VTab, VTabCursor, VtabError, VtabResult, constraint_op as op,
};

/// `FTS3_AUX_SCHEMA`
const SCHEMA: &str = "CREATE TABLE x(term, col, documents, occurrences, languageid HIDDEN)";

const EQ_CONSTRAINT: i32 = 1;
const GE_CONSTRAINT: i32 = 2;
const LE_CONSTRAINT: i32 = 4;

/// The `fts4aux` module.
pub struct AuxModule;

impl std::fmt::Debug for AuxModule {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuxModule").finish_non_exhaustive()
    }
}

/// `fts3auxConnectMethod`
fn connect(db: &mut Connection, argv: &[Vec<u8>]) -> VtabResult<Box<dyn VTab>> {
    let bad = || VtabError::error("invalid arguments to fts4aux constructor");
    if argv.len() != 4 && argv.len() != 5 {
        return Err(bad());
    }
    let (z_db, z_fts3) = if argv.len() == 5 {
        if argv[1].len() == 4 && argv[1].eq_ignore_ascii_case(b"temp") {
            (&argv[3], &argv[4])
        } else {
            return Err(bad());
        }
    } else {
        (&argv[1], &argv[3])
    };
    let rc = db.declare_vtab(SCHEMA);
    if rc != ErrorCode::OK {
        return Err(VtabError::code(rc));
    }
    let name = super::doclist::dequote(z_fts3);
    let zdb = &z_db[..z_db.iter().position(|&c| c == 0).unwrap_or(z_db.len())];
    Ok(Box::new(AuxTable {
        t: Arc::new(Mutex::new(Fts3Table::bare(zdb, &name))),
    }))
}

impl Module for AuxModule {
    fn connect(&self, db: &mut Connection, args: &[Vec<u8>]) -> VtabResult<Box<dyn VTab>> {
        connect(db, args)
    }

    fn create_kind(&self) -> CreateKind {
        CreateKind::Eponymous
    }
}

/// An `fts4aux` table.
pub struct AuxTable {
    t: Arc<Mutex<Fts3Table>>,
}

impl std::fmt::Debug for AuxTable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuxTable").finish_non_exhaustive()
    }
}

impl VTab for AuxTable {
    /// `fts3auxBestIndexMethod`
    fn best_index(&mut self, info: &mut IndexInfo) -> VtabResult<()> {
        let mut i_eq = None;
        let mut i_ge = None;
        let mut i_le = None;
        let mut i_langid = None;
        let mut i_next = 1;
        if info.order_by.len() == 1 && info.order_by[0].i_column == 0 && !info.order_by[0].desc {
            info.order_by_consumed = true;
        }
        for i in 0..info.constraints.len() {
            let c = info.constraints[i];
            let binary = info
                .collation(i)
                .is_some_and(|z| z.eq_ignore_ascii_case(b"binary"));
            if c.usable && binary {
                if c.i_column == 0 {
                    match c.op {
                        op::EQ => i_eq = Some(i),
                        op::LT | op::LE => i_le = Some(i),
                        op::GT | op::GE => i_ge = Some(i),
                        _ => {}
                    }
                }
                if c.i_column == 4 && c.op == op::EQ {
                    i_langid = Some(i);
                }
            }
        }
        if let Some(i) = i_eq {
            info.idx_num = EQ_CONSTRAINT;
            info.usage[i].argv_index = i_next;
            i_next += 1;
            info.estimated_cost = 5.0;
        } else {
            info.idx_num = 0;
            info.estimated_cost = 20000.0;
            if let Some(i) = i_ge {
                info.idx_num += GE_CONSTRAINT;
                info.usage[i].argv_index = i_next;
                i_next += 1;
                info.estimated_cost /= 2.0;
            }
            if let Some(i) = i_le {
                info.idx_num += LE_CONSTRAINT;
                info.usage[i].argv_index = i_next;
                i_next += 1;
                info.estimated_cost /= 2.0;
            }
        }
        if let Some(i) = i_langid {
            info.usage[i].argv_index = i_next;
            info.estimated_cost -= 1.0;
        }
        Ok(())
    }

    /// `fts3auxOpenMethod`
    fn open(&mut self) -> VtabResult<Box<dyn VTabCursor>> {
        Ok(Box::new(AuxCursor {
            t: self.t.clone(),
            csr: MultiSegReader::default(),
            stop: None,
            i_langid: 0,
            is_eof: false,
            rowid: 0,
            i_col: 0,
            stat: Vec::new(),
        }))
    }

    /// `fts3auxDisconnectMethod`
    fn disconnect(&mut self, db: &mut Connection) {
        if let Ok(mut t) = lock_table(&self.t) {
            t.finalize_all(db);
        }
    }
}

/// An `fts4aux` cursor.
pub struct AuxCursor {
    t: Arc<Mutex<Fts3Table>>,
    csr: MultiSegReader,
    /// `zStop`
    stop: Option<Vec<u8>>,
    i_langid: i32,
    is_eof: bool,
    rowid: i64,
    i_col: usize,
    /// `aStat`: (documents, occurrences) of the row's term per column, the
    /// first for all columns.
    stat: Vec<(i64, i64)>,
}

impl std::fmt::Debug for AuxCursor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuxCursor").finish_non_exhaustive()
    }
}

impl AuxCursor {
    /// `fts3auxNextMethod`
    fn next_inner(&mut self, w: &mut W<'_>) -> R<()> {
        self.rowid += 1;
        self.i_col += 1;
        while self.i_col < self.stat.len() {
            if self.stat[self.i_col].0 > 0 {
                return Ok(());
            }
            self.i_col += 1;
        }
        if !w.seg_reader_step(&mut self.csr)? {
            self.is_eof = true;
            return Ok(());
        }
        if let Some(stop) = &self.stop {
            let term = &self.csr.term;
            let n = stop.len().min(term.len());
            let mc = super::write::memcmp(&stop[..n], &term[..n]);
            if mc < 0 || (mc == 0 && term.len() > stop.len()) {
                self.is_eof = true;
                return Ok(());
            }
        }
        if self.stat.len() < 2 {
            self.stat.resize(2, (0, 0));
        }
        self.stat.iter_mut().for_each(|s| *s = (0, 0));
        let a = &self.csr.doclist;
        let n = self.csr.n_doclist;
        let mut i = 0;
        let mut i_col = 0usize;
        let mut state = 0;
        let mut rc = Ok(());
        while i < n {
            let (v, k) = super::doclist::get_varint(a, i);
            i += k;
            match state {
                0 => {
                    self.stat[0].0 += 1;
                    state = 1;
                    i_col = 0;
                }
                1 | 2 => {
                    if state == 1 {
                        if v > 1 {
                            self.stat[1].0 += 1;
                        }
                        state = 2;
                    }
                    if v == 0 {
                        state = 0;
                    } else if v == 1 {
                        state = 3;
                    } else {
                        self.stat[i_col + 1].1 += 1;
                        self.stat[0].1 += 1;
                    }
                }
                _ => {
                    if !(1..=32767).contains(&v) {
                        rc = Err(ErrorCode::CORRUPT_VTAB);
                        state = 3;
                        continue;
                    }
                    i_col = v as usize;
                    if self.stat.len() < i_col + 2 {
                        self.stat.resize(i_col + 2, (0, 0));
                    }
                    self.stat[i_col + 1].0 += 1;
                    state = 2;
                }
            }
        }
        self.i_col = 0;
        rc
    }

    fn with(
        &mut self,
        db: &mut Connection,
        f: impl FnOnce(&mut AuxCursor, &mut W<'_>) -> R<()>,
    ) -> VtabResult<()> {
        let table = self.t.clone();
        let mut t = lock_table(&table).map_err(VtabError::code)?;
        let mut w = W { t: &mut t, db };
        f(self, &mut w).map_err(VtabError::code)
    }
}

impl VTabCursor for AuxCursor {
    /// `fts3auxFilterMethod`
    fn filter(
        &mut self,
        db: &mut Connection,
        idx_num: i32,
        _idx_str: Option<&[u8]>,
        args: &mut [Mem],
    ) -> VtabResult<()> {
        self.with(db, |c, w| {
            let mut i_next = 0;
            let mut i_eq = None;
            let mut i_ge = None;
            let mut i_le = None;
            let mut is_scan = false;
            if idx_num == EQ_CONSTRAINT {
                i_eq = Some(i_next);
                i_next += 1;
            } else {
                is_scan = true;
                if idx_num & GE_CONSTRAINT != 0 {
                    i_ge = Some(i_next);
                    i_next += 1;
                }
                if idx_num & LE_CONSTRAINT != 0 {
                    i_le = Some(i_next);
                    i_next += 1;
                }
            }
            let i_langid = (i_next < args.len()).then_some(i_next);
            c.csr = MultiSegReader::default();
            c.stat.clear();
            c.stop = None;
            c.is_eof = false;
            c.rowid = 0;
            c.i_col = 0;
            let mut flags = SEGMENT_REQUIRE_POS | SEGMENT_IGNORE_EMPTY;
            if is_scan {
                flags |= SEGMENT_SCAN;
            }
            let mut term = None;
            if (i_eq.is_some() || i_ge.is_some()) && args[0].value_type() == datatype::TEXT {
                if let Some(z) = args[0].value_text(Encoding::Utf8) {
                    let z = &z[..z.iter().position(|&x| x == 0).unwrap_or(z.len())];
                    term = Some(z.to_vec());
                }
            }
            if let Some(le) = i_le {
                if args[0].value_type() == datatype::TEXT {
                    let z = args[le]
                        .value_text(Encoding::Utf8)
                        .map(<[u8]>::to_vec)
                        .unwrap_or_default();
                    let z = z[..z.iter().position(|&x| x == 0).unwrap_or(z.len())].to_vec();
                    c.stop = Some(z);
                }
            }
            let mut lang = 0;
            if let Some(i) = i_langid {
                lang = args[i].int_value() as i32;
                if lang < 0 {
                    lang = 0;
                }
            }
            c.i_langid = lang;
            let (csr, r) =
                w.seg_reader_cursor(lang, 0, SEGCURSOR_ALL, term.as_deref(), false, is_scan);
            c.csr = csr;
            r?;
            w.seg_reader_start(
                &mut c.csr,
                SegFilter {
                    term,
                    i_col: 0,
                    flags,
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

    /// `fts3auxColumnMethod`
    fn column(
        &mut self,
        _db: &mut Connection,
        ctx: &mut FuncContext<'_>,
        i: i32,
    ) -> VtabResult<()> {
        match i {
            0 => ctx.result_text(&self.csr.term),
            1 => {
                if self.i_col != 0 {
                    ctx.result_int(self.i_col as i64 - 1);
                } else {
                    ctx.result_text(b"*");
                }
            }
            2 => ctx.result_int(self.stat.get(self.i_col).map_or(0, |s| s.0)),
            3 => ctx.result_int(self.stat.get(self.i_col).map_or(0, |s| s.1)),
            _ => ctx.result_int(i64::from(self.i_langid)),
        }
        Ok(())
    }

    fn rowid(&mut self, _db: &mut Connection) -> VtabResult<i64> {
        Ok(self.rowid)
    }

    /// `fts3auxCloseMethod`
    fn close(&mut self, db: &mut Connection) {
        let _ = self.with(db, |_, w| {
            w.segments_close();
            Ok(())
        });
    }
}

/// `sqlite3Fts3InitAux`
pub(crate) fn init(db: &mut Connection) -> Result<(), ErrorCode> {
    match db.create_module("fts4aux", Some(Arc::new(AuxModule))) {
        ErrorCode::OK => Ok(()),
        rc => Err(rc),
    }
}
