//! The virtual-table part of the query planner (`allocateIndexInfo`,
//! `whereLoopAddVirtualOne` and `whereLoopAddVirtual` of `where.c`).

use crate::util::logest::{log_est, log_est_from_double};
use crate::vtab::{constraint_op as cop, scan_flag, IndexConstraint, IndexInfo, IndexOrderBy};

use super::ast::*;
use super::schema::column_coll;
use super::tk;
use super::where_::{
    constraint_compatible_with_outer_join, Planner, TermRef, WhereLoop, WhereOrSet,
};
use super::whereint::{maskbit, term, wo, ws, Bitmask, WhereClause, WhereTerm};

/// `SQLITE_BIG_DBL`
const BIG_DBL: f64 = 1e99;

/// `ALLBITS`
const ALLBITS: Bitmask = !0;

/// What a virtual-table loop scans with (`WhereLoop.u.vtab`).
#[derive(Debug, Clone, Default)]
pub struct VtabLoop {
    /// `idxNum`
    pub idx_num: i32,
    /// `idxStr`
    pub idx_str: Option<Vec<u8>>,
    /// `isOrdered`
    pub is_ordered: i8,
    /// `omitMask`
    pub omit_mask: u16,
    /// `bOmitOffset`
    pub b_omit_offset: bool,
    /// `bIdxNumHex`
    pub b_idx_num_hex: bool,
    /// `mHandleIn`
    pub m_handle_in: u32,
}

/// `termFromWhereClause`: term `i` counting through the clause and the
/// ones outside it.
fn term_ref(chain: &[&WhereClause], mut i: usize) -> Option<TermRef> {
    for (c, wc) in chain.iter().enumerate() {
        if i < wc.a.len() {
            return Some(TermRef {
                c: c as u8,
                i: i as u16,
            });
        }
        i -= wc.a.len();
    }
    None
}

fn term_at<'a>(chain: &[&'a WhereClause], r: TermRef) -> &'a WhereTerm {
    &chain[usize::from(r.c)].a[usize::from(r.i)]
}

/// `isLimitTerm`
fn is_limit_term(t: &WhereTerm) -> bool {
    t.e_match_op >= cop::LIMIT && t.e_match_op <= cop::OFFSET
}

/// `allConstraintsUsed`
fn all_constraints_used(info: &IndexInfo, n: usize) -> bool {
    info.usage[..n].iter().all(|u| u.argv_index > 0)
}

impl Planner<'_, '_, '_> {
    /// `allocateIndexInfo`: the `sqlite3_index_info` for the virtual table
    /// of the loop `new` is for, and `mNoOmit`.
    fn allocate_index_info(
        &mut self,
        chain: &[&WhereClause],
        m_unusable: Bitmask,
        i_src: usize,
    ) -> (IndexInfo, u16) {
        let ctx = self.ctx;
        let src = &ctx.src.a[i_src];
        let tab = &ctx.tabs[i_src];
        // Which terms are usable at all.
        let mut ok = Vec::new();
        for wc in chain {
            for t in &wc.a {
                t.clear_flags(term::OK);
                if t.left_cursor != src.i_cursor
                    || t.prereq_right & m_unusable != 0
                    || t.e_operator & !wo::EQUIV == 0
                    || t.flags() & term::VNULL != 0
                {
                    ok.push(false);
                    continue;
                }
                if src.fg.jointype & (jt::LEFT | jt::LTORJ | jt::RIGHT) != 0
                    && !constraint_compatible_with_outer_join(t, src.i_cursor, src.fg.jointype)
                {
                    ok.push(false);
                    continue;
                }
                t.set_flags(term::OK);
                ok.push(true);
            }
        }
        // The ORDER BY, if the table can do all of it.
        let mut n_order_by = 0;
        let mut e_distinct = 0;
        if let Some(ob) = ctx.order_by.as_deref() {
            let n = ob.a.len();
            let mut i = 0;
            while i < n {
                let it = &ob.a[i];
                let e = it.expr.as_deref().expect("an ORDER BY term");
                let mut ec = e.clone();
                if super::expr::is_constant(None, &mut ec) {
                    i += 1;
                    continue;
                }
                if it.sort_flags & crate::vdbe::record::KEYINFO_ORDER_BIGNULL != 0 {
                    break;
                }
                if e.op == tk::COLUMN && e.i_table == src.i_cursor {
                    i += 1;
                    continue;
                }
                if e.op == tk::COLLATE {
                    if let Some(e2) = e
                        .left
                        .as_deref()
                        .filter(|e2| e2.op == tk::COLUMN && e2.i_table == src.i_cursor)
                    {
                        if e2.i_column < 0 {
                            i += 1;
                            continue;
                        }
                        let z_coll = tab
                            .cols
                            .get(e2.i_column as usize)
                            .and_then(column_coll)
                            .unwrap_or(b"BINARY");
                        if crate::util::strings::str_icmp(e.token.as_deref().unwrap_or(b""), z_coll)
                            == 0
                        {
                            i += 1;
                            continue;
                        }
                    }
                }
                break;
            }
            if i == n {
                use super::selectcode::wf;
                let b_sort_by_group = i32::from(ctx.wctrl & wf::SORTBYGROUP != 0);
                n_order_by = n;
                if ctx.wctrl & wf::DISTINCTBY != 0 && !src.fg.rowid_used {
                    e_distinct = 2 + b_sort_by_group;
                } else if ctx.wctrl & wf::GROUPBY != 0 {
                    e_distinct = 1 - b_sort_by_group;
                } else if ctx.wctrl & wf::WANT_DISTINCT != 0 {
                    e_distinct = 3;
                }
            }
        }
        let mut info = IndexInfo {
            col_used: src.col_used,
            e_distinct,
            ..Default::default()
        };
        if !tab.has_rowid() {
            if let Some(pk) = tab.indexes.iter().find(|x| x.is_primary_key()) {
                for &c in pk.ai_column.iter().take(usize::from(pk.n_key_col)) {
                    let c = i32::from(c).min(63);
                    info.col_used |= maskbit(c);
                }
            }
        }
        let mut m_no_omit: u16 = 0;
        let enc = self.p.db.enc;
        let mut i = 0;
        for wc in chain {
            for t in &wc.a {
                let i_term = i;
                i += 1;
                if !ok[i_term] {
                    continue;
                }
                let j = info.constraints.len();
                let mut op_ = t.e_operator & wo::ALL;
                if op_ == wo::IN {
                    if t.flags() & term::SLICE == 0 && j < 32 {
                        info.m_in |= 1u32 << j;
                    }
                    op_ = wo::EQ;
                }
                let cop_ = if op_ == wo::AUX {
                    t.e_match_op
                } else if op_ & (wo::ISNULL | wo::IS) != 0 {
                    if op_ == wo::ISNULL {
                        cop::ISNULL
                    } else {
                        cop::IS
                    }
                } else {
                    let mut c = op_ as u8;
                    if op_ & (wo::LT | wo::LE | wo::GT | wo::GE) != 0
                        && t.expr
                            .right
                            .as_deref()
                            .is_some_and(super::exprcode::is_vector)
                    {
                        if j < 16 {
                            m_no_omit |= 1 << j;
                        }
                        if op_ == wo::LT {
                            c = wo::LE as u8;
                        }
                        if op_ == wo::GT {
                            c = wo::GE as u8;
                        }
                    }
                    c
                };
                info.constraints.push(IndexConstraint {
                    i_column: t.left_column,
                    op: cop_,
                    usable: false,
                    i_term_offset: i_term as i32,
                });
                let coll = if t.expr.left.is_some() {
                    super::exprcode::expr_compare_coll(self.p, &t.expr)
                        .map_or_else(|| b"BINARY".to_vec(), |c| c.name.as_bytes().to_vec())
                } else {
                    b"BINARY".to_vec()
                };
                info.colls.push(coll);
                let rhs = t.expr.right.as_deref().and_then(|r| {
                    super::exprcode::value_from_expr_top(r, enc, crate::vdbe::mem::aff::BLOB)
                });
                info.rhs.push(rhs);
            }
        }
        info.usage = vec![Default::default(); info.constraints.len()];
        if let Some(ob) = ctx.order_by.as_deref() {
            for it in ob.a.iter().take(n_order_by) {
                let e = it.expr.as_deref().expect("an ORDER BY term");
                let mut ec = e.clone();
                if super::expr::is_constant(None, &mut ec) {
                    continue;
                }
                let i_column = if e.op == tk::COLLATE {
                    e.left.as_deref().map_or(e.i_column, |l| l.i_column)
                } else {
                    e.i_column
                };
                info.order_by.push(IndexOrderBy {
                    i_column: i32::from(i_column),
                    desc: it.sort_flags & crate::vdbe::record::KEYINFO_ORDER_DESC != 0,
                });
            }
        }
        (info, m_no_omit)
    }

    /// `vtabBestIndex`: the `xBestIndex` of the table of FROM item
    /// `i_src`.  `Err(true)` for `SQLITE_CONSTRAINT`, `Err(false)` for
    /// another error (recorded).
    fn vtab_best_index(&mut self, i_src: usize, info: &mut IndexInfo) -> Result<(), bool> {
        let tab = &self.ctx.tabs[i_src];
        let Some(vt) = super::vtab::get_vtable(self.p.db, tab) else {
            self.p.error_msg(format!(
                "no such table: {}",
                crate::util::bstr::bstr(&tab.name)
            ));
            return Err(false);
        };
        let db = &mut *self.p.db;
        db.n_schema_lock += 1;
        let r = vt.lock().and_then(|mut v| v.best_index_db(db, info));
        db.n_schema_lock -= 1;
        if vt.b_all_schemas {
            uses_all_schemas(self.p);
        }
        match r {
            Ok(()) => Ok(()),
            Err(e) if e.code == crate::error::ErrorCode::CONSTRAINT => Err(true),
            Err(e) => {
                match e.msg {
                    Some(m) => self.p.error_msg_bytes(m),
                    None => self.p.error_msg(e.code.errstr()),
                }
                Err(false)
            }
        }
    }

    /// `whereLoopAddVirtualOne`: offer `xBestIndex` the constraints usable
    /// with the tables `m_usable` and without the operators `m_exclude`,
    /// and add the loop it chooses.  False on error; `b_in` set if the
    /// plan uses an `IN`; `retry_limit` (where given) set if the plan must
    /// be made again without LIMIT and OFFSET.
    #[allow(clippy::too_many_arguments)]
    fn add_virtual_one(
        &mut self,
        chain: &[&WhereClause],
        or_set: Option<&mut WhereOrSet>,
        new: &mut WhereLoop,
        m_prereq: Bitmask,
        m_usable: Bitmask,
        m_exclude: u16,
        info: &mut IndexInfo,
        m_no_omit: u16,
        b_in: &mut bool,
        retry_limit: Option<&mut bool>,
    ) -> bool {
        let i_src = usize::from(new.i_tab);
        *b_in = false;
        new.prereq = m_prereq;
        let n_constraint = info.constraints.len();
        for c in &mut info.constraints {
            let t = term_at(
                chain,
                term_ref(chain, c.i_term_offset as usize).expect("a term"),
            );
            c.usable = (t.prereq_right & m_usable) == t.prereq_right
                && t.e_operator & m_exclude == 0
                && (retry_limit.is_some() || !is_limit_term(t));
        }
        for u in &mut info.usage {
            *u = Default::default();
        }
        info.idx_str = None;
        info.idx_num = 0;
        info.order_by_consumed = false;
        info.estimated_cost = BIG_DBL / 2.0;
        info.estimated_rows = 25;
        info.idx_flags = 0;
        info.m_handle_in = 0;
        match self.vtab_best_index(i_src, info) {
            Ok(()) => {}
            Err(true) => return true,
            Err(false) => return false,
        }
        let tab_name = self.ctx.tabs[i_src].name.clone();
        let malfunction = |p: &mut super::parse::Parse| {
            p.error_msg(format!(
                "{}.xBestIndex malfunction",
                crate::util::bstr::bstr(&tab_name)
            ));
            false
        };
        let mut l_term: Vec<Option<TermRef>> = vec![None; n_constraint];
        let mut mx_term: i32 = -1;
        let mut vl = VtabLoop::default();
        for i in 0..n_constraint {
            let i_term = info.usage[i].argv_index - 1;
            if i_term < 0 {
                continue;
            }
            let j = info.constraints[i].i_term_offset;
            let r = if j >= 0 {
                term_ref(chain, j as usize)
            } else {
                None
            };
            let Some(r) = r.filter(|_| {
                (i_term as usize) < n_constraint
                    && l_term[i_term as usize].is_none()
                    && info.constraints[i].usable
            }) else {
                return malfunction(self.p);
            };
            let t = term_at(chain, r);
            new.prereq |= t.prereq_right;
            l_term[i_term as usize] = Some(r);
            mx_term = mx_term.max(i_term);
            if info.usage[i].omit {
                if i < 16 && (1 << i) & m_no_omit == 0 {
                    vl.omit_mask |= 1 << i_term;
                }
                if t.e_match_op == cop::OFFSET {
                    vl.b_omit_offset = true;
                }
            }
            if i < 32 && (1u32 << i) & info.m_handle_in != 0 {
                vl.m_handle_in |= 1u32 << i_term;
            } else if t.e_operator & wo::IN != 0 {
                info.order_by_consumed = false;
                info.idx_flags &= !scan_flag::UNIQUE;
                *b_in = true;
            }
            if is_limit_term(t) && (*b_in || !all_constraints_used(info, i)) {
                if let Some(r) = retry_limit {
                    *r = true;
                }
                return true;
            }
        }
        l_term.truncate((mx_term + 1) as usize);
        if l_term.iter().any(Option::is_none) {
            return malfunction(self.p);
        }
        new.l_term = l_term;
        vl.idx_num = info.idx_num;
        vl.idx_str = info.idx_str.take();
        vl.is_ordered = if info.order_by_consumed {
            info.order_by.len() as i8
        } else {
            0
        };
        vl.b_idx_num_hex = info.idx_flags & scan_flag::HEX != 0;
        new.vtab = Some(Box::new(vl));
        new.r_setup = 0;
        new.r_run = log_est_from_double(info.estimated_cost);
        new.n_out = log_est(info.estimated_rows.max(0) as u64);
        if info.idx_flags & scan_flag::UNIQUE != 0 {
            new.add_flags(ws::ONEROW);
        } else {
            new.set_flags(new.flags() & !ws::ONEROW);
        }
        let ok = self.insert(new, or_set);
        new.vtab = None;
        ok
    }

    /// `whereLoopAddVirtual`: add the loops of the virtual table of `new`.
    pub(super) fn add_virtual(
        &mut self,
        chain: &[&WhereClause],
        mut or_set: Option<&mut WhereOrSet>,
        new: &mut WhereLoop,
        m_prereq: Bitmask,
        m_unusable: Bitmask,
    ) -> bool {
        let i_src = usize::from(new.i_tab);
        let (mut info, m_no_omit) = self.allocate_index_info(chain, m_unusable, i_src);
        new.r_setup = 0;
        new.set_flags(ws::VIRTUALTABLE);
        new.l_term.clear();
        new.index = super::where_::IdxRef::None;
        let n_constraint = info.constraints.len();
        let mut b_in = false;
        let mut b_retry = false;
        let mut ok = self.add_virtual_one(
            chain,
            or_set.as_deref_mut(),
            new,
            m_prereq,
            ALLBITS,
            0,
            &mut info,
            m_no_omit,
            &mut b_in,
            Some(&mut b_retry),
        );
        if b_retry {
            ok = self.add_virtual_one(
                chain,
                or_set.as_deref_mut(),
                new,
                m_prereq,
                ALLBITS,
                0,
                &mut info,
                m_no_omit,
                &mut b_in,
                None,
            );
        }
        let m_best = new.prereq & !m_prereq;
        if ok && (m_best != 0 || b_in) {
            let mut seen_zero = false;
            let mut seen_zero_no_in = false;
            let mut m_prev: Bitmask = 0;
            let mut m_best_no_in: Bitmask = 0;
            if b_in {
                ok = self.add_virtual_one(
                    chain,
                    or_set.as_deref_mut(),
                    new,
                    m_prereq,
                    ALLBITS,
                    wo::IN,
                    &mut info,
                    m_no_omit,
                    &mut b_in,
                    None,
                );
                m_best_no_in = new.prereq & !m_prereq;
                if m_best_no_in == 0 {
                    seen_zero = true;
                    seen_zero_no_in = true;
                }
            }
            while ok {
                let mut m_next = ALLBITS;
                for c in info.constraints.iter().take(n_constraint) {
                    let r = term_ref(chain, c.i_term_offset as usize).expect("a term");
                    let m_this = term_at(chain, r).prereq_right & !m_prereq;
                    if m_this > m_prev && m_this < m_next {
                        m_next = m_this;
                    }
                }
                m_prev = m_next;
                if m_next == ALLBITS {
                    break;
                }
                if m_next == m_best || m_next == m_best_no_in {
                    continue;
                }
                ok = self.add_virtual_one(
                    chain,
                    or_set.as_deref_mut(),
                    new,
                    m_prereq,
                    m_next | m_prereq,
                    0,
                    &mut info,
                    m_no_omit,
                    &mut b_in,
                    None,
                );
                if new.prereq == m_prereq {
                    seen_zero = true;
                    if !b_in {
                        seen_zero_no_in = true;
                    }
                }
            }
            if ok && !seen_zero {
                ok = self.add_virtual_one(
                    chain,
                    or_set.as_deref_mut(),
                    new,
                    m_prereq,
                    m_prereq,
                    0,
                    &mut info,
                    m_no_omit,
                    &mut b_in,
                    None,
                );
                if !b_in {
                    seen_zero_no_in = true;
                }
            }
            if ok && !seen_zero_no_in {
                ok = self.add_virtual_one(
                    chain,
                    or_set,
                    new,
                    m_prereq,
                    m_prereq,
                    wo::IN,
                    &mut info,
                    m_no_omit,
                    &mut b_in,
                    None,
                );
            }
        }
        ok && self.p.n_err == 0
    }
}

/// `sqlite3VtabUsesAllSchemas`
pub fn uses_all_schemas(p: &mut super::parse::Parse) {
    let n_db = p.db.dbs.len();
    for i in 0..n_db {
        p.code_verify_schema(i);
    }
    if p.write_mask != 0 {
        for i in 0..n_db {
            super::delete::begin_write_operation(p, false, i);
        }
    }
}
