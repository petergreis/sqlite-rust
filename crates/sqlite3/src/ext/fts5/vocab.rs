//! `fts5_vocab.c`: the `fts5vocab` virtual-table module, which lists the
//! terms of an FTS5 table's index.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use super::config::{dequote, DETAIL_COLUMNS, DETAIL_FULL, DETAIL_NONE};
use super::index::{query, Fts5Iter, Structure};
use super::main::Table;
use super::{fast_get_varint32, mprintf, pos2column, pos2offset, poslist_next64, Fts5Global};
use crate::connection::Connection;
use crate::error::ErrorCode;
use crate::printf::Arg;
use crate::utf::Encoding;
use crate::util::strings::str_icmp;
use crate::vdbe::api::Statement;
use crate::vdbe::exec::Step;
use crate::vdbe::func::FuncContext;
use crate::vdbe::mem::datatype;
use crate::vdbe::Mem;
use crate::vtab::{
    constraint_op as op, IndexInfo, Module, VTab, VTabCursor, VtabError, VtabResult,
};

const VOCAB_COL: i32 = 0;
const VOCAB_ROW: i32 = 1;
const VOCAB_INSTANCE: i32 = 2;

const TERM_EQ: i32 = 0x0100;
const TERM_GE: i32 = 0x0200;
const TERM_LE: i32 = 0x0400;
const COLUSED_MASK: i32 = 0xFF;

/// The `fts5vocab` module.
struct VocabModule(Arc<Fts5Global>);

impl Module for VocabModule {
    fn connect(&self, db: &mut Connection, args: &[Vec<u8>]) -> VtabResult<Box<dyn VTab>> {
        init_vtab(&self.0, db, args)
    }
}

/// `fts5VocabInitVtab`
fn init_vtab(
    global: &Arc<Fts5Global>,
    db: &mut Connection,
    argv: &[Vec<u8>],
) -> VtabResult<Box<dyn VTab>> {
    let b_db = argv.len() == 6 && argv[1] == b"temp";
    if argv.len() != 5 && !b_db {
        return Err(VtabError::error("wrong number of vtable arguments"));
    }
    let z_db = if b_db { &argv[3] } else { &argv[1] };
    let z_tab = if b_db { &argv[4] } else { &argv[3] };
    let z_type = if b_db { &argv[5] } else { &argv[4] };
    // fts5VocabTableType
    let copy = dequote(z_type);
    let e_type = if str_icmp(&copy, b"col") == 0 {
        VOCAB_COL
    } else if str_icmp(&copy, b"row") == 0 {
        VOCAB_ROW
    } else if str_icmp(&copy, b"instance") == 0 {
        VOCAB_INSTANCE
    } else {
        return Err(VtabError::error(mprintf(
            b"fts5vocab: unknown table type: %Q",
            &[Arg::from(&copy[..])],
        )));
    };
    let schema = [
        "CREATE TABlE vocab(term, col, doc, cnt)",
        "CREATE TABlE vocab(term, doc, cnt)",
        "CREATE TABlE vocab(term, doc, col, offset)",
    ];
    let rc = db.declare_vtab(schema[e_type as usize]);
    if rc != ErrorCode::OK {
        return Err(VtabError::new(rc, db.errmsg()));
    }
    Ok(Box::new(VocabTable {
        global: global.clone(),
        z_tbl: dequote(z_tab),
        z_db: dequote(z_db),
        e_type,
        busy: Arc::new(AtomicBool::new(false)),
    }))
}

/// `Fts5VocabTable`
struct VocabTable {
    global: Arc<Fts5Global>,
    z_tbl: Vec<u8>,
    z_db: Vec<u8>,
    e_type: i32,
    busy: Arc<AtomicBool>,
}

impl VTab for VocabTable {
    /// `fts5VocabBestIndexMethod`
    fn best_index(&mut self, info: &mut IndexInfo) -> VtabResult<()> {
        let (mut eq, mut ge, mut le) = (None, None, None);
        let mut idx_num = (info.col_used as i32) & COLUSED_MASK;
        let mut n_arg = 0;
        for i in 0..info.constraints.len() {
            let p = info.constraints[i];
            if !p.usable {
                continue;
            }
            let binary = info
                .collation(i)
                .is_some_and(|c| str_icmp(c, b"binary") == 0);
            if p.i_column == 0 && binary {
                match p.op {
                    op::EQ => eq = Some(i),
                    op::LE | op::LT => le = Some(i),
                    op::GE | op::GT => ge = Some(i),
                    _ => {}
                }
            }
        }
        if let Some(i) = eq {
            idx_num |= TERM_EQ;
            n_arg += 1;
            info.usage[i].argv_index = n_arg;
            info.estimated_cost = 100.0;
        } else {
            info.estimated_cost = 1_000_000.0;
            if let Some(i) = ge {
                idx_num |= TERM_GE;
                n_arg += 1;
                info.usage[i].argv_index = n_arg;
                info.estimated_cost /= 2.0;
            }
            if let Some(i) = le {
                idx_num |= TERM_LE;
                n_arg += 1;
                info.usage[i].argv_index = n_arg;
                info.estimated_cost /= 2.0;
            }
        }
        if info.order_by.len() == 1 && info.order_by[0].i_column == 0 && !info.order_by[0].desc {
            info.order_by_consumed = true;
        }
        info.idx_num = idx_num;
        Ok(())
    }

    /// `fts5VocabOpenMethod`; the work that needs the connection is done
    /// by the first `xFilter`.
    fn open(&mut self) -> VtabResult<Box<dyn VTabCursor>> {
        Ok(Box::new(VocabCursor {
            global: self.global.clone(),
            z_tbl: self.z_tbl.clone(),
            z_db: self.z_db.clone(),
            e_type: self.e_type,
            busy: self.busy.clone(),
            opened: false,
            stmt: None,
            fts5: None,
            b_eof: false,
            iter: None,
            structure: None,
            le_term: None,
            col_used: 0,
            i_col: 0,
            cnt: Vec::new(),
            doc: Vec::new(),
            rowid: 0,
            term: Vec::new(),
            inst_pos: 0,
            inst_off: 0,
        }))
    }
}

/// `Fts5VocabCursor`
struct VocabCursor {
    global: Arc<Fts5Global>,
    z_tbl: Vec<u8>,
    z_db: Vec<u8>,
    e_type: i32,
    busy: Arc<AtomicBool>,
    opened: bool,
    stmt: Option<Statement>,
    /// `pFts5`
    fts5: Option<Arc<Table>>,
    b_eof: bool,
    iter: Option<Fts5Iter>,
    structure: Option<Arc<Structure>>,
    /// `zLeTerm` (`nLeTerm` < 0: none).
    le_term: Option<Vec<u8>>,
    col_used: i32,
    i_col: usize,
    cnt: Vec<i64>,
    doc: Vec<i64>,
    rowid: i64,
    term: Vec<u8>,
    inst_pos: i64,
    inst_off: usize,
}

impl VocabCursor {
    fn table(&self) -> &Arc<Table> {
        self.fts5.as_ref().expect("an fts5 table")
    }

    /// The part of `fts5VocabOpenMethod` that runs SQL.
    fn do_open(&mut self, db: &mut Connection) -> VtabResult<()> {
        if self.busy.load(Ordering::Relaxed) {
            return Err(VtabError::error(mprintf(
                b"recursive definition for %s.%s",
                &[Arg::from(&self.z_db[..]), Arg::from(&self.z_tbl[..])],
            )));
        }
        let sql = mprintf(
            b"SELECT t.%Q FROM %Q.%Q AS t WHERE t.%Q MATCH '*id'",
            &[
                Arg::from(&self.z_tbl[..]),
                Arg::from(&self.z_db[..]),
                Arg::from(&self.z_tbl[..]),
                Arg::from(&self.z_tbl[..]),
            ],
        );
        let mut rc = ErrorCode::OK;
        let mut stmt = match db.prepare_v2(&sql) {
            Ok((s, _)) => s,
            Err(e) => {
                if e != ErrorCode::ERROR {
                    rc = e;
                }
                None
            }
        };
        self.busy.store(true, Ordering::Relaxed);
        let mut fts5 = None;
        if let Some(s) = stmt.as_mut() {
            if let Ok(Step::Row) = s.step(db) {
                let id = s.column_int64(db, 0);
                fts5 = self.global.table_from_csrid(id);
            }
        }
        self.busy.store(false, Ordering::Relaxed);
        if rc == ErrorCode::OK {
            match &fts5 {
                None => {
                    rc = stmt.take().map_or(ErrorCode::OK, |s| s.finalize(db));
                    if rc == ErrorCode::OK {
                        return Err(VtabError::error(mprintf(
                            b"no such fts5 table: %s.%s",
                            &[Arg::from(&self.z_db[..]), Arg::from(&self.z_tbl[..])],
                        )));
                    }
                }
                Some(t) => {
                    let mut g = t.lock().map_err(VtabError::code)?;
                    rc = t.flush_to_disk(&mut g, db);
                }
            }
        }
        if rc != ErrorCode::OK {
            if let Some(s) = stmt {
                s.finalize(db);
            }
            return Err(VtabError::code(rc));
        }
        let n_col = fts5.as_ref().map_or(0, |t| t.cols.len());
        self.cnt = vec![0; n_col];
        self.doc = vec![0; n_col];
        self.fts5 = fts5;
        self.stmt = stmt;
        Ok(())
    }

    /// `fts5VocabResetCursor`
    fn reset(&mut self, db: &mut Connection) {
        self.rowid = 0;
        if let Some(it) = self.iter.take() {
            if let Ok(mut g) = self.table().lock() {
                g.ix(db).iter_close(it);
            }
        }
        self.structure = None;
        self.le_term = None;
        self.b_eof = false;
        self.i_col = 0;
        self.inst_pos = 0;
        self.inst_off = 0;
        self.col_used = 0;
        self.cnt.fill(0);
        self.doc.fill(0);
    }

    /// Whether `term` is past the upper bound.
    fn past_le(&self, term: &[u8]) -> bool {
        if let Some(le) = &self.le_term {
            let n = term.len().min(le.len());
            let c = le[..n].cmp(&term[..n]);
            if c == std::cmp::Ordering::Less
                || (c == std::cmp::Ordering::Equal && le.len() < term.len())
            {
                return true;
            }
        }
        false
    }

    /// `fts5VocabInstanceNewTerm`
    fn instance_new_term(&mut self) {
        let it = self.iter.as_ref().expect("an iterator");
        if it.base.b_eof {
            self.b_eof = true;
        } else {
            let term = iter_term(it).to_vec();
            if self.past_le(&term) {
                self.b_eof = true;
            }
            self.term = term;
        }
    }

    /// `fts5VocabInstanceNext`
    fn instance_next(&mut self, db: &mut Connection) -> ErrorCode {
        let t = self.table().clone();
        let e_detail = t.e_detail;
        let mut rc = ErrorCode::OK;
        loop {
            if e_detail != DETAIL_NONE {
                let it = self.iter.as_ref().expect("an iterator");
                if !poslist_next64(it.base.poslist(), &mut self.inst_off, &mut self.inst_pos) {
                    break;
                }
            }
            self.inst_pos = 0;
            self.inst_off = 0;
            {
                let mut g = match t.lock() {
                    Ok(g) => g,
                    Err(e) => return e,
                };
                rc = g
                    .ix(db)
                    .iter_next_scan(self.iter.as_mut().expect("an iterator"));
            }
            if rc == ErrorCode::OK {
                self.instance_new_term();
                if self.b_eof || e_detail == DETAIL_NONE {
                    break;
                }
            }
            if rc != ErrorCode::OK {
                self.b_eof = true;
                break;
            }
        }
        rc
    }

    /// `fts5VocabNextMethod`
    fn next_inner(&mut self, db: &mut Connection) -> ErrorCode {
        let t = self.table().clone();
        let n_col = t.cols.len();
        {
            let g = match t.lock() {
                Ok(g) => g,
                Err(e) => return e,
            };
            let rc = g.index.structure_test(&self.structure);
            if rc != ErrorCode::OK {
                return rc;
            }
        }
        self.rowid += 1;
        if self.e_type == VOCAB_INSTANCE {
            return self.instance_next(db);
        }
        if self.e_type == VOCAB_COL {
            self.i_col += 1;
            while self.i_col < n_col {
                if self.doc[self.i_col] != 0 {
                    break;
                }
                self.i_col += 1;
            }
        }
        let mut rc = ErrorCode::OK;
        if self.e_type != VOCAB_COL || self.i_col >= n_col {
            let it = self.iter.as_ref().expect("an iterator");
            if it.base.b_eof {
                self.b_eof = true;
            } else {
                let term = iter_term(it).to_vec();
                if self.past_le(&term) {
                    self.b_eof = true;
                    return ErrorCode::OK;
                }
                self.term = term;
                self.cnt.fill(0);
                self.doc.fill(0);
                self.i_col = 0;
                while rc == ErrorCode::OK {
                    let e_detail = t.e_detail;
                    let it = self.iter.as_ref().expect("an iterator");
                    let pos = it.base.poslist();
                    let n_pos = pos.len();
                    let mut i_pos = 0i64;
                    let mut i_off = 0usize;
                    if self.e_type == VOCAB_ROW {
                        if e_detail == DETAIL_FULL && (self.col_used & 0x04) != 0 {
                            let mut p = 0usize;
                            while p < n_pos {
                                let ii = fast_get_varint32(pos, &mut p);
                                if ii == 1 {
                                    fast_get_varint32(pos, &mut p);
                                } else {
                                    self.cnt[0] += 1;
                                }
                            }
                        }
                        self.doc[0] += 1;
                    } else if e_detail == DETAIL_FULL {
                        let mut i_col = -1;
                        while !poslist_next64(pos, &mut i_off, &mut i_pos) {
                            let ii = pos2column(i_pos);
                            if i_col != ii {
                                if ii as usize >= n_col {
                                    rc = ErrorCode::CORRUPT_VTAB;
                                    break;
                                }
                                self.doc[ii as usize] += 1;
                                i_col = ii;
                            }
                            self.cnt[ii as usize] += 1;
                        }
                    } else if e_detail == DETAIL_COLUMNS {
                        while !poslist_next64(pos, &mut i_off, &mut i_pos) {
                            if i_pos < 0 || i_pos as usize >= n_col {
                                rc = ErrorCode::CORRUPT_VTAB;
                                break;
                            }
                            self.doc[i_pos as usize] += 1;
                        }
                    } else {
                        self.doc[0] += 1;
                    }
                    if rc == ErrorCode::OK {
                        let mut g = match t.lock() {
                            Ok(g) => g,
                            Err(e) => return e,
                        };
                        rc = g
                            .ix(db)
                            .iter_next_scan(self.iter.as_mut().expect("an iterator"));
                    }
                    if rc == ErrorCode::OK {
                        let it = self.iter.as_ref().expect("an iterator");
                        if iter_term(it) != &self.term[..] {
                            break;
                        }
                        if it.base.b_eof {
                            break;
                        }
                    }
                }
            }
        }
        if rc == ErrorCode::OK && !self.b_eof && self.e_type == VOCAB_COL {
            while self.i_col < n_col && self.doc[self.i_col] == 0 {
                self.i_col += 1;
            }
            if self.i_col == n_col {
                rc = ErrorCode::CORRUPT_VTAB;
            }
        }
        rc
    }
}

/// `sqlite3Fts5IterTerm`: the term, without its index byte.
fn iter_term(it: &Fts5Iter) -> &[u8] {
    let t = it.term();
    if t.is_empty() {
        t
    } else {
        &t[1..]
    }
}

/// `fts5VocabValueText`: the text of a TEXT value.
fn value_text(v: &mut Mem) -> Option<Vec<u8>> {
    if v.value_type() == datatype::TEXT {
        v.value_text(Encoding::Utf8).map(<[u8]>::to_vec)
    } else {
        None
    }
}

impl VTabCursor for VocabCursor {
    /// `fts5VocabFilterMethod`
    fn filter(
        &mut self,
        db: &mut Connection,
        idx_num: i32,
        _idx_str: Option<&[u8]>,
        args: &mut [Mem],
    ) -> VtabResult<()> {
        if !self.opened {
            self.opened = true;
            self.do_open(db)?;
        }
        self.reset(db);
        let mut i_val = 0;
        let mut f = query::SCAN;
        let mut take = |bit: i32| -> Option<usize> {
            if idx_num & bit != 0 {
                let i = i_val;
                i_val += 1;
                if args[i].value_type() == datatype::TEXT {
                    return Some(i);
                }
            }
            None
        };
        let eq = take(TERM_EQ);
        let ge = take(TERM_GE);
        let le = take(TERM_LE);
        self.col_used = idx_num & COLUSED_MASK;
        let mut term: Vec<u8> = Vec::new();
        if let Some(i) = eq {
            term = value_text(&mut args[i]).unwrap_or_default();
            f = query::NOTOKENDATA;
        } else {
            if let Some(i) = ge {
                term = value_text(&mut args[i]).unwrap_or_default();
            }
            if let Some(i) = le {
                self.le_term = Some(value_text(&mut args[i]).unwrap_or_default());
            }
        }
        let t = self.table().clone();
        {
            let mut g = t.lock().map_err(VtabError::code)?;
            let it = g.ix(db).query(&term, f, None).map_err(VtabError::code)?;
            self.iter = Some(it);
            self.structure = g.index.structure_ref();
        }
        let mut rc = ErrorCode::OK;
        if self.e_type == VOCAB_INSTANCE {
            self.instance_new_term();
        }
        if !self.b_eof && (self.e_type != VOCAB_INSTANCE || t.e_detail != DETAIL_NONE) {
            rc = self.next_inner(db);
        }
        if rc != ErrorCode::OK {
            return Err(VtabError::code(rc));
        }
        Ok(())
    }

    fn next(&mut self, db: &mut Connection) -> VtabResult<()> {
        match self.next_inner(db) {
            ErrorCode::OK => Ok(()),
            rc => Err(VtabError::code(rc)),
        }
    }

    fn eof(&self) -> bool {
        self.b_eof
    }

    /// `fts5VocabColumnMethod`
    fn column(
        &mut self,
        _db: &mut Connection,
        ctx: &mut FuncContext<'_>,
        i: i32,
    ) -> VtabResult<()> {
        let t = self.table().clone();
        let e_detail = t.e_detail;
        let mut i_val = 0i64;
        if i == 0 {
            ctx.result_text(&self.term);
        } else if self.e_type == VOCAB_COL {
            if i == 1 {
                if e_detail != DETAIL_NONE {
                    ctx.result_text(&t.cols[self.i_col]);
                }
            } else if i == 2 {
                i_val = self.doc[self.i_col];
            } else {
                i_val = self.cnt[self.i_col];
            }
        } else if self.e_type == VOCAB_ROW {
            i_val = if i == 1 { self.doc[0] } else { self.cnt[0] };
        } else {
            match i {
                1 => ctx.result_int(self.iter.as_ref().map_or(0, |it| it.base.i_rowid)),
                2 => {
                    let ii = if e_detail == DETAIL_FULL {
                        pos2column(self.inst_pos)
                    } else if e_detail == DETAIL_COLUMNS {
                        self.inst_pos as i32
                    } else {
                        -1
                    };
                    if ii >= 0 && (ii as usize) < t.cols.len() {
                        ctx.result_text(&t.cols[ii as usize]);
                    }
                }
                _ => {
                    if e_detail == DETAIL_FULL {
                        ctx.result_int(i64::from(pos2offset(self.inst_pos)));
                    }
                }
            }
        }
        if i_val > 0 {
            ctx.result_int(i_val);
        }
        Ok(())
    }

    fn rowid(&mut self, _db: &mut Connection) -> VtabResult<i64> {
        Ok(self.rowid)
    }

    /// `fts5VocabCloseMethod`
    fn close(&mut self, db: &mut Connection) {
        if self.fts5.is_some() {
            self.reset(db);
        }
        if let Some(s) = self.stmt.take() {
            s.finalize(db);
        }
    }
}

/// `sqlite3Fts5VocabInit`
pub(crate) fn register(db: &mut Connection, g: &Arc<Fts5Global>) -> ErrorCode {
    db.create_module("fts5vocab", Some(Arc::new(VocabModule(g.clone()))))
}
