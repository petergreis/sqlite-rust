//! INSERT (`insert.c`): `sqlite3Insert`, the constraint checks and the
//! row insertion that UPDATE uses too, the transfer optimization and
//! AUTOINCREMENT.
//!
//! Not yet: virtual tables (Phase 8).

use super::ast::{ep, oe, sf, Expr, IdList, Select, SrcItem, SrcList, TabRef, Upsert};
use super::codegen::JUMPIFNULL;
use super::delete::{
    begin_write_operation, code_change_count, generate_row_delete, generate_row_index_delete,
    is_read_only, multi_write, open_table_and_indices, src_list_lookup,
};
use super::exprcode::{
    code_generated_column, expr_code, expr_code_copy, expr_code_factorable, expr_code_target,
    if_false_dup, if_true, owner_to_schema,
};
use super::parse::Parse;
use super::resolve::{NameCtx, Resolver};
use super::schema::{colflag, coltype, tf, Index, Table, XN_EXPR, XN_ROWID};
use super::schema::{TRIGGER_AFTER, TRIGGER_BEFORE};
use super::selectcode::{select_code, srt, SelectDest};
use super::tk;
use super::trigger_code::{code_row_trigger, triggers_exist};
use super::where_::{ONEPASS_OFF, ONEPASS_SINGLE};
use crate::connection::flags as cflags;
use crate::error::ErrorCode;
use crate::util::bstr::bstr;
use crate::vdbe::exec::{
    OPFLAG_APPEND, OPFLAG_BULKCSR, OPFLAG_LASTROWID, OPFLAG_NCHANGE, OPFLAG_PREFORMAT,
    OPFLAG_SAVEPOSITION, OPFLAG_USESEEKRESULT,
};
use crate::vdbe::mem::aff;
use crate::vdbe::opcodes::op;
use crate::vdbe::program::{OpTemplate, SchemaObject, P4};
use std::sync::Arc;

/// `P5_ConstraintNotNull`
const P5_CONSTRAINT_NOT_NULL: u16 = 1;
/// `P5_ConstraintUnique`
const P5_CONSTRAINT_UNIQUE: u16 = 2;
/// `P5_ConstraintCheck`
const P5_CONSTRAINT_CHECK: u16 = 3;

/// An AUTOINCREMENT table the statement writes (`AutoincInfo`).
#[derive(Debug, Clone)]
pub struct AutoincInfo {
    /// `pTab`: the table's name.
    pub tab: Vec<u8>,
    /// `iDb`
    pub i_db: usize,
    /// `regCtr`: the register of the largest rowid.
    pub reg_ctr: i32,
}

/// `P4_TABLE` for `tab`.
pub fn p4_table(tab: &Table) -> P4 {
    P4::Table(Arc::new(SchemaObject {
        name: String::from_utf8_lossy(&tab.name).into_owned(),
        has_rowid: tab.has_rowid(),
        cols: tab
            .cols
            .iter()
            .map(|c| crate::vdbe::program::SchemaColumn {
                name: c.name.clone(),
                affinity: c.affinity,
                e_ctype: c.e_ctype,
                col_flags: c.col_flags,
            })
            .collect(),
        ..Default::default()
    }))
}

/// `P4_INDEX` for index `ix` of table `tab`.
pub fn p4_index(ix: &super::schema::Index, tab: &Table) -> P4 {
    let mut expr_mask = 0u64;
    for (i, &c) in ix
        .ai_column
        .iter()
        .take(ix.n_column.min(64) as usize)
        .enumerate()
    {
        if c == super::schema::XN_EXPR
            || (c >= 0 && tab.cols[c as usize].col_flags & super::schema::colflag::VIRTUAL != 0)
        {
            expr_mask |= 1u64 << i;
        }
    }
    P4::Index(Arc::new(SchemaObject {
        name: String::from_utf8_lossy(&ix.name).into_owned(),
        has_rowid: tab.has_rowid(),
        cols: Vec::new(),
        n_column: ix.n_column,
        expr_mask,
    }))
}

/// `%S`: a FROM term's alias, or its name.
fn item_name(it: &SrcItem) -> String {
    match &it.z_alias {
        Some(a) => bstr(a).to_string(),
        None => bstr(&super::select::src_item_name(it)).to_string(),
    }
}

/// `sqlite3TableAffinityStr`: the affinities of the stored columns, less
/// trailing BLOB (and NONE) ones.
pub fn table_affinity_str(tab: &Table) -> Vec<u8> {
    let mut z: Vec<u8> = tab
        .cols
        .iter()
        .filter(|c| c.col_flags & colflag::VIRTUAL == 0)
        .map(|c| c.affinity)
        .collect();
    while z.last().is_some_and(|&a| a <= aff::BLOB) {
        z.pop();
    }
    z
}

/// `sqlite3TableAffinity`: applies the column affinities (or the type
/// checks of a STRICT table) to the registers from `i_reg`, or (if
/// `i_reg` is 0) to the record the last instruction, an `OP_MakeRecord`,
/// makes.
pub fn table_affinity(p: &mut Parse, tab: &Table, i_reg: i32) {
    if tab.tab_flags & tf::STRICT != 0 {
        if i_reg == 0 {
            p.vdbe().append_p4(p4_table(tab));
            let o = p.vdbe().get_last_op();
            o.opcode = op::TYPE_CHECK;
            let (p1, p2, p3) = (o.p1, o.p2, o.p3);
            o.p3 = 0;
            p.vdbe().add_op3(op::MAKE_RECORD, p1, p2, p3);
        } else {
            p.vdbe()
                .add_op2(op::TYPE_CHECK, i_reg, i32::from(tab.n_nv_col));
            p.vdbe().append_p4(p4_table(tab));
        }
        return;
    }
    let z = table_affinity_str(tab);
    if !z.is_empty() {
        let n = z.len() as i32;
        if i_reg != 0 {
            p.vdbe().add_op4(op::AFFINITY, i_reg, n, 0, P4::Str(z));
        } else {
            p.vdbe().change_p4(-1, P4::Str(z));
        }
    }
}

/// `readsTable`: whether the program so far opens `tab` (or one of its
/// indexes) of database `i_db` for reading.
fn reads_table(p: &mut Parse, i_db: usize, tab: &Table) -> bool {
    let vt = if tab.is_virtual() {
        super::vtab::get_vtable(p.db, tab)
    } else {
        None
    };
    let end = p.current_addr();
    for i in 1..end {
        let o = p.vdbe().get_op(i);
        if let (Some(vt), crate::vdbe::program::P4::Vtab(x)) = (&vt, &o.p4) {
            if o.opcode == op::V_OPEN && std::sync::Arc::ptr_eq(vt, x) {
                return true;
            }
        }
        if o.opcode == op::OPEN_READ && o.p3 == i_db as i32 {
            let tnum = o.p2 as u32;
            if tnum == tab.tnum || tab.indexes.iter().any(|x| x.tnum == tnum) {
                return true;
            }
        }
    }
    false
}

/// Whether `e` refers to a column of `notavail` (`exprColumnFlagUnion`
/// for `COLFLAG_NOTAVAIL`).
fn refers_to_notavail(notavail: &[i32], e: &Expr) -> bool {
    struct W<'x> {
        notavail: &'x [i32],
        hit: bool,
    }
    impl super::walker::Walker for W<'_> {
        fn expr(&mut self, e: &mut Expr) -> super::walker::Wrc {
            if e.op == tk::COLUMN
                && e.i_column >= 0
                && self.notavail.contains(&i32::from(e.i_column))
            {
                self.hit = true;
            }
            super::walker::Wrc::Continue
        }
    }
    let mut c = e.clone();
    let mut w = W {
        notavail,
        hit: false,
    };
    super::walker::walk_expr(&mut w, Some(&mut c));
    w.hit
}

/// `sqlite3ComputeGeneratedColumns`: computes the generated columns of
/// the row in the registers from `i_reg_store`.
pub fn compute_generated_columns(p: &mut Parse, i_reg_store: i32, tab: &Table) {
    table_affinity(p, tab, i_reg_store);
    if tab.tab_flags & tf::HAS_STORED != 0 {
        let o = p.vdbe().get_last_op();
        if o.opcode == op::AFFINITY {
            if let P4::Str(z) = &mut o.p4 {
                let mut jj = 0;
                for c in &tab.cols {
                    if jj >= z.len() {
                        break;
                    }
                    if c.col_flags & colflag::VIRTUAL != 0 {
                        continue;
                    }
                    if c.col_flags & colflag::STORED != 0 {
                        z[jj] = aff::NONE;
                    }
                    jj += 1;
                }
            }
        } else if o.opcode == op::TYPE_CHECK {
            o.p3 = 1;
        }
    }
    for (i, c) in tab.cols.iter().enumerate() {
        if c.col_flags & colflag::GENERATED != 0 {
            let key = (tab.name.clone(), i as i32);
            if !p.gen_notavail.contains(&key) {
                p.gen_notavail.push(key);
            }
        }
    }
    p.i_self_tab = -i_reg_store;
    let mut redo: Option<usize>;
    loop {
        let mut progress = false;
        redo = None;
        for i in 0..tab.cols.len() {
            let key = (tab.name.clone(), i as i32);
            if !p.gen_notavail.contains(&key) {
                continue;
            }
            let notavail: Vec<i32> = p
                .gen_notavail
                .iter()
                .filter(|k| k.0 == tab.name)
                .map(|k| k.1)
                .collect();
            let blocked = tab
                .column_expr(i)
                .is_some_and(|e| refers_to_notavail(&notavail, e));
            if blocked {
                redo = Some(i);
                continue;
            }
            progress = true;
            let x = i32::from(tab.column_to_storage(i as i16)) + i_reg_store;
            code_generated_column(p, tab, i, x);
            p.gen_notavail.retain(|k| *k != key);
        }
        if redo.is_none() || !progress {
            break;
        }
    }
    if let Some(i) = redo {
        p.error_msg(format!(
            "generated column loop on \"{}\"",
            bstr(&tab.cols[i].name)
        ));
    }
    p.i_self_tab = 0;
}

/// `autoIncBegin`: the register of the largest rowid of an
/// AUTOINCREMENT table (0 if `tab` is not one).
fn autoinc_begin(p: &mut Parse, i_db: usize, tab: &Table) -> i32 {
    if tab.tab_flags & tf::AUTOINCREMENT == 0 || super::build::in_vacuum(p.db) {
        return 0;
    }
    let ok =
        seq_table(p, i_db).is_some_and(|s| s.has_rowid() && !s.is_virtual() && s.cols.len() == 2);
    if !ok {
        p.n_err += 1;
        p.rc = ErrorCode::CORRUPT_SEQUENCE;
        return 0;
    }
    if let Some(a) = p.ainc.iter().find(|a| a.tab == tab.name && a.i_db == i_db) {
        return a.reg_ctr;
    }
    // (The registers are the top-level program's.)
    let top = if p.sub_depth > 0 {
        &mut p.top_n_mem
    } else {
        &mut p.n_mem
    };
    *top += 2;
    let reg_ctr = *top;
    *top += 2;
    p.ainc.insert(
        0,
        AutoincInfo {
            tab: tab.name.clone(),
            i_db,
            reg_ctr,
        },
    );
    reg_ctr
}

/// The `sqlite_sequence` table of database `i_db`.
fn seq_table(p: &Parse, i_db: usize) -> Option<Table> {
    let name = p.db.dbs[i_db].schema.seq_tab.clone()?;
    p.db.located_table(i_db, &name).cloned()
}

/// `sqlite3AutoincrementBegin`: reads the largest rowids of the
/// AUTOINCREMENT tables from `sqlite_sequence` (in the start-up code).
pub fn autoincrement_begin(p: &mut Parse) {
    const AUTO_INC: [OpTemplate; 12] = [
        OpTemplate {
            opcode: op::NULL,
            p1: 0,
            p2: 0,
            p3: 0,
        },
        OpTemplate {
            opcode: op::REWIND,
            p1: 0,
            p2: 10,
            p3: 0,
        },
        OpTemplate {
            opcode: op::COLUMN,
            p1: 0,
            p2: 0,
            p3: 0,
        },
        OpTemplate {
            opcode: op::NE,
            p1: 0,
            p2: 9,
            p3: 0,
        },
        OpTemplate {
            opcode: op::ROWID,
            p1: 0,
            p2: 0,
            p3: 0,
        },
        OpTemplate {
            opcode: op::COLUMN,
            p1: 0,
            p2: 1,
            p3: 0,
        },
        OpTemplate {
            opcode: op::ADD_IMM,
            p1: 0,
            p2: 0,
            p3: 0,
        },
        OpTemplate {
            opcode: op::COPY,
            p1: 0,
            p2: 0,
            p3: 0,
        },
        OpTemplate {
            opcode: op::GOTO,
            p1: 0,
            p2: 11,
            p3: 0,
        },
        OpTemplate {
            opcode: op::NEXT,
            p1: 0,
            p2: 2,
            p3: 0,
        },
        OpTemplate {
            opcode: op::INTEGER,
            p1: 0,
            p2: 0,
            p3: 0,
        },
        OpTemplate {
            opcode: op::CLOSE,
            p1: 0,
            p2: 0,
            p3: 0,
        },
    ];
    for a in p.ainc.clone() {
        let Some(seq) = seq_table(p, a.i_db) else {
            break;
        };
        let mem = a.reg_ctr;
        p.open_table(0, a.i_db, &seq, op::OPEN_READ);
        let name = String::from_utf8_lossy(&a.tab).into_owned();
        p.vdbe().load_string(mem - 1, &name);
        let v = p.vdbe();
        let b = v.add_op_list(&AUTO_INC);
        v.get_op(b).p2 = mem;
        v.get_op(b).p3 = mem + 2;
        v.get_op(b + 2).p3 = mem;
        v.get_op(b + 3).p1 = mem - 1;
        v.get_op(b + 3).p3 = mem;
        v.get_op(b + 3).p5 = u16::from(JUMPIFNULL as u8);
        v.get_op(b + 4).p2 = mem + 1;
        v.get_op(b + 5).p3 = mem;
        v.get_op(b + 6).p1 = mem;
        v.get_op(b + 7).p2 = mem + 2;
        v.get_op(b + 7).p1 = mem;
        v.get_op(b + 10).p2 = mem;
        if p.n_tab == 0 {
            p.n_tab = 1;
        }
    }
}

/// `autoIncStep`
fn autoinc_step(p: &mut Parse, mem: i32, reg_rowid: i32) {
    if mem > 0 {
        p.vdbe().add_op2(op::MEM_MAX, mem, reg_rowid);
    }
}

/// `sqlite3AutoincrementEnd`: writes the largest rowids back to
/// `sqlite_sequence`.
pub fn autoincrement_end(p: &mut Parse) {
    const AUTO_INC_END: [OpTemplate; 5] = [
        OpTemplate {
            opcode: op::NOT_NULL,
            p1: 0,
            p2: 2,
            p3: 0,
        },
        OpTemplate {
            opcode: op::NEW_ROWID,
            p1: 0,
            p2: 0,
            p3: 0,
        },
        OpTemplate {
            opcode: op::MAKE_RECORD,
            p1: 0,
            p2: 2,
            p3: 0,
        },
        OpTemplate {
            opcode: op::INSERT,
            p1: 0,
            p2: 0,
            p3: 0,
        },
        OpTemplate {
            opcode: op::CLOSE,
            p1: 0,
            p2: 0,
            p3: 0,
        },
    ];
    for a in p.ainc.clone() {
        let Some(seq) = seq_table(p, a.i_db) else {
            break;
        };
        let mem = a.reg_ctr;
        let i_rec = p.get_temp_reg();
        let here = p.current_addr();
        p.vdbe().add_op3(op::LE, mem + 2, here + 7, mem);
        p.open_table(0, a.i_db, &seq, op::OPEN_WRITE);
        let v = p.vdbe();
        let b = v.add_op_list(&AUTO_INC_END);
        v.get_op(b).p1 = mem + 1;
        v.get_op(b + 1).p2 = mem + 1;
        v.get_op(b + 2).p1 = mem - 1;
        v.get_op(b + 2).p3 = i_rec;
        v.get_op(b + 3).p2 = i_rec;
        v.get_op(b + 3).p3 = mem + 1;
        v.get_op(b + 3).p5 = OPFLAG_APPEND;
        p.release_temp_reg(i_rec);
    }
}

/// Whether foreign keys are on and `tab` is the parent of some.
fn fk_references(p: &Parse, tab: &Table) -> bool {
    p.db.dbs[tab.i_db]
        .schema
        .fkey_hash
        .find(&tab.name)
        .is_some_and(|v| !v.is_empty())
}

/// `sqlite3VdbeVerifyAbortable`: SQLITE_DEBUG builds (which the golden
/// listings come from) mark the instructions that may abort.
pub fn verify_abortable(p: &mut Parse, on_error: u8) {
    // (sqlite3VdbeVerifyAbortable only exists in SQLITE_DEBUG builds.)
    if on_error == oe::ABORT && p.explain_always {
        p.vdbe().add_op0(op::ABORTABLE);
    }
}

/// `sqlite3HaltConstraint`
pub fn halt_constraint(p: &mut Parse, err: ErrorCode, on_error: u8, msg: Vec<u8>, p5: u16) {
    if on_error == oe::ABORT {
        p.may_abort();
    }
    p.vdbe()
        .add_op4(op::HALT, err.0, i32::from(on_error), 0, P4::Str(msg));
    p.vdbe().change_p5(p5);
}

/// `sqlite3UniqueConstraint`
pub fn unique_constraint(p: &mut Parse, on_error: u8, tab: &Table, ix: &Index) {
    let mut msg = Vec::new();
    if ix.col_expr.is_some() {
        msg.extend_from_slice(b"index '");
        for &c in &ix.name {
            msg.push(c);
            if c == b'\'' {
                msg.push(c);
            }
        }
        msg.push(b'\'');
    } else {
        for j in 0..usize::from(ix.n_key_col) {
            if j > 0 {
                msg.extend_from_slice(b", ");
            }
            msg.extend_from_slice(&tab.name);
            msg.push(b'.');
            msg.extend_from_slice(&tab.cols[ix.ai_column[j] as usize].name);
        }
    }
    let err = if ix.is_primary_key() {
        ErrorCode::CONSTRAINT_PRIMARYKEY
    } else {
        ErrorCode::CONSTRAINT_UNIQUE
    };
    halt_constraint(p, err, on_error, msg, P5_CONSTRAINT_UNIQUE);
}

/// `sqlite3RowidConstraint`
pub fn rowid_constraint(p: &mut Parse, on_error: u8, tab: &Table) {
    let mut msg = tab.name.clone();
    msg.push(b'.');
    let err = if tab.i_pkey >= 0 {
        msg.extend_from_slice(&tab.cols[tab.i_pkey as usize].name);
        ErrorCode::CONSTRAINT_PRIMARYKEY
    } else {
        msg.extend_from_slice(b"rowid");
        ErrorCode::CONSTRAINT_ROWID
    };
    halt_constraint(p, err, on_error, msg, P5_CONSTRAINT_UNIQUE);
}

/// `sqlite3ExprReferencesUpdatedColumn`: whether `e` (a CHECK
/// constraint) refers to a column that changes (`ai_chng[i] >= 0`), or
/// to the rowid if `chng_rowid`.
pub fn expr_references_updated_column(e: &Expr, ai_chng: &[i32], chng_rowid: bool) -> bool {
    struct W<'a> {
        ai: &'a [i32],
        code: u8,
    }
    impl super::walker::Walker for W<'_> {
        fn expr(&mut self, e: &mut Expr) -> super::walker::Wrc {
            if e.op == tk::COLUMN {
                if e.i_column >= 0 {
                    if self.ai[e.i_column as usize] >= 0 {
                        self.code |= 0x01;
                    }
                } else {
                    self.code |= 0x02;
                }
            }
            super::walker::Wrc::Continue
        }
    }
    let mut c = e.clone();
    let mut w = W {
        ai: ai_chng,
        code: 0,
    };
    super::walker::walk_expr(&mut w, Some(&mut c));
    if !chng_rowid {
        w.code &= !0x02;
    }
    w.code != 0
}

/// Codes the default value of column `i` of `tab` into `target`
/// (`sqlite3ExprCodeFactorable(sqlite3ColumnExprAuth(...))`); with no
/// default, a NULL.
fn code_column_default(p: &mut Parse, tab: &Table, i: usize, target: i32) {
    let mut e = match super::auth::column_expr_auth(p, tab, i) {
        Some(e) => e,
        // (C codes the missing expression as a NULL, which is constant.)
        None => Expr::new(tk::NULL),
    };
    expr_code_factorable(p, &mut e, target);
}

/// What `sqlite3GenerateConstraintChecks` needs to know of the statement.
#[derive(Debug)]
pub struct ConstraintChecks<'x> {
    /// `aRegIdx`: the register of each index's record (0: unchanged),
    /// then that of the table's record.
    pub reg_idx: &'x [i32],
    /// `iDataCur`
    pub i_data_cur: i32,
    /// `iIdxCur`
    pub i_idx_cur: i32,
    /// `regNewData`: the new rowid, then the new columns.
    pub reg_new_data: i32,
    /// `regOldData`: the old rowid and columns (0 for an INSERT).
    pub reg_old_data: i32,
    /// `pkChng`: the rowid or PRIMARY KEY may change.
    pub pk_chng: bool,
    /// `overrideError`
    pub override_error: u8,
    /// `ignoreDest`
    pub ignore_dest: i32,
    /// `aiChng`: for an UPDATE, which columns change.
    pub ai_chng: Option<&'x [i32]>,
    /// `pUpsert`: the ON CONFLICT clauses.
    pub upsert: Option<&'x super::upsert::UpsertCtx>,
}

/// `sqlite3GenerateConstraintChecks` (no UPSERT, no replace triggers
/// yet).  Returns whether a REPLACE may delete rows.
#[allow(clippy::too_many_lines)]
pub fn generate_constraint_checks(p: &mut Parse, tab: &Table, c: &ConstraintChecks<'_>) -> bool {
    let is_update = c.reg_old_data != 0;
    let reg_new_data = c.reg_new_data;
    let reg_old_data = c.reg_old_data;
    let mut override_error = c.override_error;
    let n_col = tab.cols.len();
    let (pk, n_pk_field): (Option<&Index>, i32) = if tab.has_rowid() {
        (None, 1)
    } else {
        let k = &tab.indexes[tab.primary_key_index().expect("a primary key")];
        (Some(k), i32::from(k.n_key_col))
    };
    let mut seen_replace = false;
    let mut b_affinity_done = false;

    // NOT NULL constraints.
    if tab.tab_flags & tf::HAS_NOT_NULL != 0 {
        let mut b2nd = false;
        let mut n_seen_replace = 0;
        let mut n_generated = 0;
        loop {
            for i in 0..n_col {
                let col = &tab.cols[i];
                let mut on_error = col.not_null;
                if on_error == oe::NONE {
                    continue;
                }
                if i as i32 == i32::from(tab.i_pkey) {
                    continue;
                }
                let is_generated = col.col_flags & colflag::GENERATED != 0;
                if is_generated && !b2nd {
                    n_generated += 1;
                    continue;
                }
                if c.ai_chng.is_some_and(|a| a[i] < 0) && !is_generated {
                    continue;
                }
                if override_error != oe::DEFAULT {
                    on_error = override_error;
                } else if on_error == oe::DEFAULT {
                    on_error = oe::ABORT;
                }
                if on_error == oe::REPLACE {
                    if b2nd || col.i_dflt == 0 {
                        on_error = oe::ABORT;
                    }
                } else if b2nd && !is_generated {
                    continue;
                }
                let i_reg = i32::from(tab.column_to_storage(i as i16)) + reg_new_data + 1;
                match on_error {
                    oe::REPLACE => {
                        let a1 = p.vdbe().add_op1(op::NOT_NULL, i_reg);
                        n_seen_replace += 1;
                        let e = super::auth::column_expr_auth(p, tab, i)
                            .unwrap_or_else(|| Expr::new(tk::NULL));
                        expr_code_copy(p, &e, i_reg);
                        p.vdbe().jump_here(a1);
                    }
                    oe::ABORT | oe::ROLLBACK | oe::FAIL => {
                        if on_error == oe::ABORT {
                            p.may_abort();
                        }
                        let mut msg = tab.name.clone();
                        msg.push(b'.');
                        msg.extend_from_slice(&col.name);
                        p.vdbe().add_op3(
                            op::HALT_IF_NULL,
                            ErrorCode::CONSTRAINT_NOTNULL.0,
                            i32::from(on_error),
                            i_reg,
                        );
                        p.vdbe().append_p4(P4::Str(msg));
                        p.vdbe().change_p5(P5_CONSTRAINT_NOT_NULL);
                    }
                    _ => {
                        p.vdbe().add_op2(op::IS_NULL, i_reg, c.ignore_dest);
                    }
                }
            }
            if n_generated == 0 && n_seen_replace == 0 {
                break;
            }
            if b2nd {
                break;
            }
            b2nd = true;
            if n_seen_replace > 0 && tab.tab_flags & tf::HAS_GENERATED != 0 {
                compute_generated_columns(p, reg_new_data + 1, tab);
            }
        }
    }

    // CHECK constraints.
    if let Some(checks) = tab.check.as_deref() {
        if p.db.flags & cflags::IGNORE_CHECKS == 0 {
            p.i_self_tab = -(reg_new_data + 1);
            let mut on_error = if override_error != oe::DEFAULT {
                override_error
            } else {
                oe::ABORT
            };
            for it in &checks.a {
                let Some(e) = it.expr.as_deref() else {
                    continue;
                };
                if let Some(a) = c.ai_chng {
                    if !expr_references_updated_column(e, a, c.pk_chng) {
                        continue;
                    }
                }
                if !b_affinity_done {
                    table_affinity(p, tab, reg_new_data + 1);
                    b_affinity_done = true;
                }
                let all_ok = p.make_label();
                verify_abortable(p, on_error);
                let mut copy = e.clone();
                owner_to_schema(&mut copy, tab);
                p.owner_tabs.push(tab.clone());
                if_true(p, &mut copy, all_ok, JUMPIFNULL);
                p.owner_tabs.pop();
                if on_error == oe::IGNORE {
                    p.vdbe().goto(c.ignore_dest);
                } else {
                    if on_error == oe::REPLACE {
                        on_error = oe::ABORT;
                    }
                    let name = it.z_ename.clone().unwrap_or_default();
                    halt_constraint(
                        p,
                        ErrorCode::CONSTRAINT_CHECK,
                        on_error,
                        name,
                        P5_CONSTRAINT_CHECK,
                    );
                }
                p.resolve_label(all_ok);
            }
            p.i_self_tab = 0;
        }
    }

    // The order of the unique indexes: those an ON CONFLICT clause names
    // first, in the clauses' order.
    let mut upsert = c.upsert;
    let mut order: Vec<usize> = (0..tab.indexes.len()).collect();
    if let Some(u) = upsert {
        if u.clauses[0].target.is_none() {
            if !u.clauses[0].is_do_update {
                override_error = oe::IGNORE;
                upsert = None;
            } else {
                override_error = oe::UPDATE;
            }
        } else if !tab.indexes.is_empty() {
            let n_idx = tab.indexes.len();
            let mut used = vec![false; n_idx];
            order.clear();
            for (i, cl) in u.clauses.iter().enumerate() {
                if cl.target.is_none() {
                    break;
                }
                let Some(jj) = u.idx[i] else { continue };
                if used[jj] {
                    continue;
                }
                used[jj] = true;
                order.push(jj);
            }
            for (jj, &b) in used.iter().enumerate() {
                if !b {
                    order.push(jj);
                }
            }
        }
    }
    let mut upsert_clause: Option<usize> = None;
    let mut upsert_ipk_delay = 0;
    let mut upsert_ipk_return = 0;

    // Can a REPLACE fire DELETE triggers or foreign key actions?
    let mut del_trig: Vec<super::schema::Trigger> = Vec::new();
    let mut reg_trig_cnt = 0;
    let mut lbl_recheck_ok = 0;
    let mut addr_recheck = 0;
    let mut n_replace_trig = 0;
    if p.db.flags & (cflags::REC_TRIGGERS | cflags::FOREIGN_KEYS) != 0 {
        if p.db.flags & cflags::REC_TRIGGERS != 0 {
            del_trig = triggers_exist(p, tab, tk::DELETE, None).0;
        }
        let mut trig = !del_trig.is_empty() || super::fkey::fk_required(p, tab, None, false) > 0;
        if trig
            && override_error != oe::REPLACE
            && (override_error != oe::DEFAULT
                || ((!c.pk_chng || pk.is_some() || tab.key_conf != oe::REPLACE)
                    && !tab.indexes.iter().any(|x| x.on_error == oe::REPLACE)))
        {
            trig = false;
        }
        if trig {
            p.n_mem += 1;
            reg_trig_cnt = p.n_mem;
            p.vdbe().add_op2(op::INTEGER, 0, reg_trig_cnt);
            p.comment("trigger count");
            lbl_recheck_ok = p.make_label();
            addr_recheck = lbl_recheck_ok;
        }
    }

    // The rowid must not exist already.
    let mut ipk_top = 0;
    let mut ipk_bottom = 0;
    if c.pk_chng && pk.is_none() {
        let addr_rowid_ok = p.make_label();
        let mut on_error = tab.key_conf;
        if override_error != oe::DEFAULT {
            on_error = override_error;
        } else if on_error == oe::DEFAULT {
            on_error = oe::ABORT;
        }
        if let Some(u) = upsert {
            upsert_clause = u.of_index(0, None);
            if let Some(k) = upsert_clause {
                on_error = if u.clauses[k].is_do_update {
                    oe::UPDATE
                } else {
                    oe::IGNORE
                };
            }
            if upsert_clause != Some(0) {
                upsert_ipk_delay = p.vdbe().add_op0(op::GOTO);
            }
        }
        if on_error == oe::REPLACE && on_error != override_error && !tab.indexes.is_empty() {
            if upsert_ipk_delay != 0 {
                ipk_top = upsert_ipk_delay + 1;
                upsert_ipk_delay = 0;
            } else {
                ipk_top = p.vdbe().add_op0(op::GOTO) + 1;
            }
            p.comment("defer IPK REPLACE until last");
        }
        if is_update {
            p.vdbe()
                .add_op3(op::EQ, reg_new_data, addr_rowid_ok, reg_old_data);
            p.vdbe()
                .change_p5(u16::from(super::codegen::SQLITE_NOTNULL));
        }
        p.noop_comment("uniqueness check for ROWID");
        verify_abortable(p, on_error);
        p.vdbe()
            .add_op3(op::NOT_EXISTS, c.i_data_cur, addr_rowid_ok, reg_new_data);
        match on_error {
            oe::REPLACE => {
                if reg_trig_cnt != 0 {
                    multi_write(p);
                    generate_row_delete(
                        p,
                        tab,
                        &del_trig,
                        c.i_data_cur,
                        c.i_idx_cur,
                        reg_new_data,
                        1,
                        false,
                        oe::REPLACE,
                        ONEPASS_SINGLE,
                        -1,
                    );
                    p.vdbe().add_op2(op::ADD_IMM, reg_trig_cnt, 1);
                    n_replace_trig += 1;
                } else if !tab.indexes.is_empty() {
                    multi_write(p);
                    generate_row_index_delete(p, tab, c.i_data_cur, c.i_idx_cur, None, -1);
                }
                seen_replace = true;
            }
            oe::UPDATE => {
                super::upsert::do_update(p, upsert.expect("an UPSERT"), tab, None, c.i_data_cur);
                p.vdbe().goto(c.ignore_dest);
            }
            oe::IGNORE => {
                p.vdbe().goto(c.ignore_dest);
            }
            oe::ROLLBACK | oe::ABORT | oe::FAIL => rowid_constraint(p, on_error, tab),
            _ => rowid_constraint(p, oe::ABORT, tab),
        }
        p.resolve_label(addr_rowid_ok);
        if ipk_top != 0 {
            ipk_bottom = p.vdbe().add_op0(op::GOTO);
            p.vdbe().jump_here(ipk_top - 1);
        } else if upsert.is_some() && upsert_clause != Some(0) {
            upsert_ipk_return = p.vdbe().add_op0(op::GOTO);
        }
    }

    // UNIQUE and PRIMARY KEY constraints.
    for &ix in &order {
        let idx = &tab.indexes[ix];
        let reg = c.reg_idx[ix];
        if reg == 0 {
            continue;
        }
        if let Some(u) = upsert {
            upsert_clause = u.of_index(0, Some(ix));
            if upsert_ipk_delay != 0 && upsert_clause == Some(0) {
                p.vdbe().jump_here(upsert_ipk_delay);
            }
        }
        let addr_unique_ok = p.make_label();
        if !b_affinity_done {
            table_affinity(p, tab, reg_new_data + 1);
            b_affinity_done = true;
        }
        p.noop_comment(format!("prep index {}", bstr(&idx.name)));
        let i_this_cur = c.i_idx_cur + ix as i32;
        if let Some(w) = idx.part_idx_where.as_deref() {
            p.vdbe().add_op2(op::NULL, 0, reg);
            p.i_self_tab = -(reg_new_data + 1);
            let mut w = w.clone();
            owner_to_schema(&mut w, tab);
            p.owner_tabs.push(tab.clone());
            if_false_dup(p, &w, addr_unique_ok, JUMPIFNULL);
            p.owner_tabs.pop();
            p.i_self_tab = 0;
        }
        let reg_idx = reg + 1;
        for i in 0..usize::from(idx.n_column) {
            let i_field = idx.ai_column[i];
            if i_field == XN_EXPR {
                p.i_self_tab = -(reg_new_data + 1);
                let mut e = idx
                    .col_expr
                    .as_deref()
                    .and_then(|l| l.a[i].expr.as_deref())
                    .cloned()
                    .expect("an index expression");
                owner_to_schema(&mut e, tab);
                p.owner_tabs.push(tab.clone());
                expr_code_copy(p, &e, reg_idx + i as i32);
                p.owner_tabs.pop();
                p.i_self_tab = 0;
                p.comment(format!("{} column {i}", bstr(&idx.name)));
            } else if i_field == XN_ROWID || i_field == tab.i_pkey {
                p.vdbe()
                    .add_op2(op::INT_COPY, reg_new_data, reg_idx + i as i32);
                p.comment("rowid");
            } else {
                let x = i32::from(tab.column_to_storage(i_field)) + reg_new_data + 1;
                p.vdbe().add_op2(op::S_COPY, x, reg_idx + i as i32);
                p.comment(tab.cols[i_field as usize].name.clone());
            }
        }
        p.vdbe()
            .add_op3(op::MAKE_RECORD, reg_idx, i32::from(idx.n_column), reg);
        p.comment(format!("for {}", bstr(&idx.name)));
        let is_pk = pk.is_some_and(|k| std::ptr::eq(k, idx));
        if is_update && is_pk && !c.pk_chng {
            p.resolve_label(addr_unique_ok);
            continue;
        }
        let mut on_error = idx.on_error;
        if on_error == oe::NONE {
            p.resolve_label(addr_unique_ok);
            continue;
        }
        if override_error != oe::DEFAULT {
            on_error = override_error;
        } else if on_error == oe::DEFAULT {
            on_error = oe::ABORT;
        }
        if let (Some(k), Some(u)) = (upsert_clause, upsert) {
            on_error = if u.clauses[k].is_do_update {
                oe::UPDATE
            } else {
                oe::IGNORE
            };
        }
        // Collision detection may be left out.
        if ix == 0
            && tab.indexes.len() == 1
            && is_pk
            && on_error == oe::REPLACE
            && (p.db.flags & cflags::REC_TRIGGERS == 0
                || triggers_exist(p, tab, tk::DELETE, None).0.is_empty())
            && (p.db.flags & cflags::FOREIGN_KEYS == 0
                || (tab.fkeys().is_empty() && !fk_references(p, tab)))
        {
            p.resolve_label(addr_unique_ok);
            continue;
        }
        verify_abortable(p, on_error);
        let addr_conflict_ck = p.vdbe().add_op4_int(
            op::NO_CONFLICT,
            i_this_cur,
            addr_unique_ok,
            reg_idx,
            i32::from(idx.n_key_col),
        );
        let reg_r = if is_pk {
            reg_idx
        } else {
            p.get_temp_range(n_pk_field)
        };
        if is_update || on_error == oe::REPLACE {
            if tab.has_rowid() {
                p.vdbe().add_op2(op::IDX_ROWID, i_this_cur, reg_r);
                if is_update {
                    p.vdbe()
                        .add_op3(op::EQ, reg_r, addr_unique_ok, reg_old_data);
                    p.vdbe()
                        .change_p5(u16::from(super::codegen::SQLITE_NOTNULL));
                }
            } else {
                let k = pk.expect("a primary key");
                if !is_pk {
                    for i in 0..usize::from(k.n_key_col) {
                        let x = super::where_::table_column_to_index(
                            tab,
                            idx,
                            i32::from(k.ai_column[i]),
                        );
                        p.vdbe()
                            .add_op3(op::COLUMN, i_this_cur, x, reg_r + i as i32);
                        p.comment(format!(
                            "{}.{}",
                            bstr(&tab.name),
                            bstr(&tab.cols[k.ai_column[i] as usize].name)
                        ));
                    }
                }
                if is_update {
                    let mut addr_jump = p.current_addr() + i32::from(k.n_key_col);
                    let mut opc = op::NE;
                    let reg_cmp = if idx.is_primary_key() { reg_idx } else { reg_r };
                    for i in 0..usize::from(k.n_key_col) {
                        let coll = {
                            let e = p.db.enc;
                            super::codegen::coll_seq(p.db, &k.coll[i], e)
                        };
                        if i == usize::from(k.n_key_col) - 1 {
                            addr_jump = addr_unique_ok;
                            opc = op::EQ;
                        }
                        let x = i32::from(tab.column_to_storage(k.ai_column[i]));
                        p.vdbe().add_op4(
                            opc,
                            reg_old_data + 1 + x,
                            addr_jump,
                            reg_cmp + i as i32,
                            P4::CollSeq(coll),
                        );
                        p.vdbe()
                            .change_p5(u16::from(super::codegen::SQLITE_NOTNULL));
                    }
                }
            }
        }
        let n_conflict_ck = p.current_addr() - addr_conflict_ck;
        match on_error {
            oe::ROLLBACK | oe::ABORT | oe::FAIL => unique_constraint(p, on_error, tab, idx),
            oe::UPDATE => {
                super::upsert::do_update(
                    p,
                    upsert.expect("an UPSERT"),
                    tab,
                    Some(ix),
                    c.i_idx_cur + ix as i32,
                );
                p.vdbe().goto(c.ignore_dest);
            }
            oe::IGNORE => {
                p.vdbe().goto(c.ignore_dest);
            }
            _ => {
                if reg_trig_cnt != 0 {
                    multi_write(p);
                    n_replace_trig += 1;
                }
                if !del_trig.is_empty() && is_update {
                    p.vdbe().add_op1(op::CURSOR_LOCK, c.i_data_cur);
                }
                generate_row_delete(
                    p,
                    tab,
                    &del_trig,
                    c.i_data_cur,
                    c.i_idx_cur,
                    reg_r,
                    n_pk_field,
                    false,
                    oe::REPLACE,
                    if is_pk { ONEPASS_SINGLE } else { ONEPASS_OFF },
                    i_this_cur,
                );
                if !del_trig.is_empty() && is_update {
                    p.vdbe().add_op1(op::CURSOR_UNLOCK, c.i_data_cur);
                }
                seen_replace = true;
            }
        }
        if reg_trig_cnt != 0 {
            p.vdbe().add_op2(op::ADD_IMM, reg_trig_cnt, 1);
            let addr_bypass = p.vdbe().add_op0(op::GOTO);
            p.comment("bypass recheck");
            p.resolve_label(lbl_recheck_ok);
            lbl_recheck_ok = p.make_label();
            if idx.part_idx_where.is_some() {
                p.vdbe().add_op2(op::IS_NULL, reg_idx - 1, lbl_recheck_ok);
            }
            // The conflict check again, jumping to lbl_recheck_ok.
            for a in addr_conflict_ck..addr_conflict_ck + n_conflict_ck {
                let x = p.vdbe().get_op(a).clone();
                if x.opcode != op::IDX_ROWID || is_update {
                    let p2 = if crate::vdbe::opcodes::opcode_property(x.opcode)
                        & crate::vdbe::opcodes::OPFLG_JUMP
                        != 0
                    {
                        lbl_recheck_ok
                    } else {
                        x.p2
                    };
                    p.vdbe().add_op4(x.opcode, x.p1, p2, x.p3, x.p4.clone());
                    p.vdbe().change_p5(x.p5);
                }
            }
            unique_constraint(p, oe::ABORT, tab, idx);
            p.vdbe().jump_here(addr_bypass);
        }
        p.resolve_label(addr_unique_ok);
        if reg_r != reg_idx {
            p.release_temp_range(reg_r, n_pk_field);
        }
        if let (Some(k), Some(u)) = (upsert_clause, upsert) {
            if upsert_ipk_return != 0 && u.next_is_ipk(k) {
                p.vdbe().goto(upsert_ipk_delay + 1);
                p.vdbe().jump_here(upsert_ipk_return);
                upsert_ipk_return = 0;
            }
        }
    }
    let ix = tab.indexes.len();

    if ipk_top != 0 {
        p.vdbe().goto(ipk_top);
        p.comment("Do IPK REPLACE");
        p.vdbe().jump_here(ipk_bottom);
    }
    if n_replace_trig > 0 {
        p.vdbe().add_op2(op::IF_NOT, reg_trig_cnt, lbl_recheck_ok);
        if pk.is_none() {
            if is_update {
                p.vdbe()
                    .add_op3(op::EQ, reg_new_data, addr_recheck, reg_old_data);
                p.vdbe()
                    .change_p5(u16::from(super::codegen::SQLITE_NOTNULL));
            }
            p.vdbe()
                .add_op3(op::NOT_EXISTS, c.i_data_cur, addr_recheck, reg_new_data);
            rowid_constraint(p, oe::ABORT, tab);
        } else {
            p.vdbe().goto(addr_recheck);
        }
    }
    if reg_trig_cnt != 0 {
        p.resolve_label(lbl_recheck_ok);
    }

    // The table record.
    if tab.has_rowid() {
        let reg_rec = c.reg_idx[ix];
        p.vdbe().add_op3(
            op::MAKE_RECORD,
            reg_new_data + 1,
            i32::from(tab.n_nv_col),
            reg_rec,
        );
        if !b_affinity_done {
            table_affinity(p, tab, 0);
        }
    }
    seen_replace
}

/// `sqlite3CompleteInsertion`: inserts the index records and the row.
#[allow(clippy::too_many_arguments)]
pub fn complete_insertion(
    p: &mut Parse,
    tab: &Table,
    i_data_cur: i32,
    i_idx_cur: i32,
    reg_new_data: i32,
    reg_idx: &[i32],
    update_flags: u16,
    append_bias: bool,
    use_seek_result: bool,
) {
    let mut i = 0;
    for (k, ix) in tab.indexes.iter().enumerate() {
        i = k + 1;
        if reg_idx[k] == 0 {
            continue;
        }
        if ix.part_idx_where.is_some() || (update_flags != 0 && ix.b_has_expr) {
            let here = p.current_addr();
            p.vdbe().add_op2(op::IS_NULL, reg_idx[k], here + 2);
        }
        let mut pik = if use_seek_result {
            OPFLAG_USESEEKRESULT
        } else {
            0
        };
        if ix.is_primary_key() && !tab.has_rowid() {
            pik |= OPFLAG_NCHANGE;
            pik |= update_flags & OPFLAG_SAVEPOSITION;
        }
        let n = if ix.uniq_not_null {
            ix.n_key_col
        } else {
            ix.n_column
        };
        p.vdbe().add_op4_int(
            op::IDX_INSERT,
            i_idx_cur + k as i32,
            reg_idx[k],
            reg_idx[k] + 1,
            i32::from(n),
        );
        p.vdbe().change_p5(pik);
    }
    if !tab.has_rowid() {
        return;
    }
    let mut pik = if p.nested > 0 {
        0
    } else {
        OPFLAG_NCHANGE
            | if update_flags != 0 {
                update_flags
            } else {
                OPFLAG_LASTROWID
            }
    };
    if append_bias {
        pik |= OPFLAG_APPEND;
    }
    if use_seek_result {
        pik |= OPFLAG_USESEEKRESULT;
    }
    p.vdbe()
        .add_op3(op::INSERT, i_data_cur, reg_idx[i], reg_new_data);
    if p.nested == 0 {
        p.vdbe().append_p4(p4_table(tab));
    }
    p.vdbe().change_p5(pik);
}

/// `xferCompatibleIndex`
fn xfer_compatible_index(dest: &Index, src: &Index) -> bool {
    use super::exprinfo::expr_compare;
    if dest.n_key_col != src.n_key_col || dest.n_column != src.n_column {
        return false;
    }
    if dest.on_error != src.on_error {
        return false;
    }
    for i in 0..usize::from(src.n_key_col) {
        if src.ai_column[i] != dest.ai_column[i] {
            return false;
        }
        if src.ai_column[i] == XN_EXPR {
            let a = src.col_expr.as_deref().and_then(|l| l.a[i].expr.as_deref());
            let b = dest
                .col_expr
                .as_deref()
                .and_then(|l| l.a[i].expr.as_deref());
            if expr_compare(a, b, -1) != 0 {
                return false;
            }
        }
        if src.sort_order[i] != dest.sort_order[i] {
            return false;
        }
        if crate::util::strings::str_icmp(&src.coll[i], &dest.coll[i]) != 0 {
            return false;
        }
    }
    expr_compare(
        src.part_idx_where.as_deref(),
        dest.part_idx_where.as_deref(),
        -1,
    ) == 0
}

/// `xferCompatibleCheck`
fn xfer_compatible_check(dest: &Table, src: &Table) -> bool {
    if super::exprinfo::expr_list_compare(src.check.as_deref(), dest.check.as_deref(), -1) != 0 {
        return false;
    }
    if dest.i_pkey < 0 {
        struct W(bool);
        impl super::walker::Walker for W {
            fn expr(&mut self, e: &mut Expr) -> super::walker::Wrc {
                if e.op == tk::COLUMN && e.i_column < 0 {
                    self.0 = true;
                    super::walker::Wrc::Abort
                } else {
                    super::walker::Wrc::Continue
                }
            }
        }
        let mut w = W(false);
        if let Some(l) = dest.check.as_deref() {
            let mut l = l.clone();
            super::walker::walk_expr_list(&mut w, Some(&mut l));
        }
        if w.0 {
            return false;
        }
    }
    true
}

/// The text of a column's DEFAULT (`u.zToken` of its `TK_SPAN`).
fn default_token(tab: &Table, i: usize) -> Option<Option<Vec<u8>>> {
    tab.column_expr(i).map(|e| e.token.clone())
}

/// `xferOptimization`: `INSERT INTO t1 SELECT * FROM t2` copies the
/// records.  True if it was coded (and the INSERT is done).
#[allow(clippy::too_many_lines)]
fn xfer_optimization(
    p: &mut Parse,
    dest: &Table,
    s: &Select,
    on_error: u8,
    i_db_dest: usize,
) -> bool {
    if !p.with.is_empty() || s.with.is_some() {
        return false;
    }
    if dest.is_virtual() {
        return false;
    }
    let mut on_error = on_error;
    if on_error == oe::DEFAULT {
        if dest.i_pkey >= 0 {
            on_error = dest.key_conf;
        }
        if on_error == oe::DEFAULT {
            on_error = oe::ABORT;
        }
    }
    let Some(src_list) = s.src.as_deref() else {
        return false;
    };
    if src_list.a.len() != 1 || src_list.a[0].fg.is_subquery {
        return false;
    }
    if s.where_.is_some()
        || s.order_by.is_some()
        || s.group_by.is_some()
        || s.limit.is_some()
        || s.prior.is_some()
        || s.sel_flags & sf::DISTINCT != 0
    {
        return false;
    }
    let Some(el) = s.e_list.as_deref() else {
        return false;
    };
    if el.a.len() != 1
        || el.a[0]
            .expr
            .as_deref()
            .map_or(true, |e| e.op != tk::ASTERISK)
    {
        return false;
    }
    let item = src_list.a[0].clone();
    let Some((i_db_src, name)) = super::build::locate_table_item(p, 0, &item) else {
        return false;
    };
    let Some(src) = p.db.dbs[i_db_src].schema.tbl_hash.find(&name).cloned() else {
        return false;
    };
    if src.tnum == dest.tnum && i_db_src == i_db_dest {
        return false;
    }
    if dest.has_rowid() != src.has_rowid() || !src.is_ordinary() {
        return false;
    }
    if dest.cols.len() != src.cols.len() || dest.i_pkey != src.i_pkey {
        return false;
    }
    if dest.tab_flags & tf::STRICT != 0 {
        if src.tab_flags & tf::STRICT == 0 {
            return false;
        }
        for (d, s) in dest.cols.iter().zip(&src.cols) {
            let (dt, st) = (d.e_ctype, s.e_ctype);
            if dt == coltype::ANY
                || dt == st
                || (dt == coltype::INT && st == coltype::INTEGER)
                || (dt == coltype::INTEGER && st == coltype::INT)
            {
                continue;
            }
            return false;
        }
    }
    for i in 0..dest.cols.len() {
        let (dc, sc) = (&dest.cols[i], &src.cols[i]);
        if dc.col_flags & colflag::GENERATED != sc.col_flags & colflag::GENERATED {
            return false;
        }
        if dc.col_flags & colflag::GENERATED != 0
            && super::exprinfo::expr_compare(src.column_expr(i), dest.column_expr(i), -1) != 0
        {
            return false;
        }
        if dc.affinity != sc.affinity {
            return false;
        }
        let dcoll = super::schema::column_coll(dc).unwrap_or(b"BINARY");
        let scoll = super::schema::column_coll(sc).unwrap_or(b"BINARY");
        if crate::util::strings::str_icmp(dcoll, scoll) != 0 {
            return false;
        }
        if dc.not_null != 0 && sc.not_null == 0 {
            return false;
        }
        if dc.col_flags & colflag::GENERATED == 0
            && i > 0
            && default_token(dest, i) != default_token(&src, i)
        {
            return false;
        }
    }
    let mut dest_has_unique = false;
    for di in &dest.indexes {
        if di.is_unique() {
            dest_has_unique = true;
        }
        let Some(si) = src.indexes.iter().find(|si| xfer_compatible_index(di, si)) else {
            return false;
        };
        if si.tnum == di.tnum && i_db_src == i_db_dest {
            return false;
        }
    }
    if dest.check.is_some() && !super::build::in_vacuum(p.db) && !xfer_compatible_check(dest, &src)
    {
        return false;
    }
    if p.db.flags & cflags::FOREIGN_KEYS != 0 && !dest.fkeys().is_empty() {
        return false;
    }
    if p.db.flags & cflags::COUNT_ROWS != 0 {
        return false;
    }
    if p.db.auth_cb.is_some() {
        use super::auth::{action, auth_read_col, denied};
        if denied(p, action::SELECT, None, None, None) {
            return false;
        }
        for c in &src.cols {
            if auth_read_col(p, &src.name, &c.name, i_db_src) != super::auth::OK {
                return false;
            }
        }
    }

    // The transfer.
    let vacuum = super::build::in_vacuum(p.db);
    p.code_verify_schema(i_db_src);
    let i_src = p.n_tab;
    let i_dest = p.n_tab + 1;
    p.n_tab += 2;
    let reg_autoinc = autoinc_begin(p, i_db_dest, dest);
    let reg_data = p.get_temp_reg();
    p.vdbe().add_op2(op::NULL, 0, reg_data);
    let reg_rowid = p.get_temp_reg();
    p.open_table(i_dest, i_db_dest, dest, op::OPEN_WRITE);
    let mut empty_dest_test = 0;
    let mut empty_src_test = 0;
    let mut addr1;
    if !vacuum
        && ((dest.i_pkey < 0 && !dest.indexes.is_empty())
            || dest_has_unique
            || (on_error != oe::ABORT && on_error != oe::ROLLBACK))
    {
        addr1 = p.vdbe().add_op2(op::REWIND, i_dest, 0);
        empty_dest_test = p.vdbe().add_op0(op::GOTO);
        p.vdbe().jump_here(addr1);
    }
    if src.has_rowid() {
        p.open_table(i_src, i_db_src, &src, op::OPEN_READ);
        empty_src_test = p.vdbe().add_op2(op::REWIND, i_src, 0);
        if dest.i_pkey >= 0 {
            addr1 = p.vdbe().add_op2(op::ROWID, i_src, reg_rowid);
            if !vacuum {
                verify_abortable(p, on_error);
                let addr2 = p.vdbe().add_op3(op::NOT_EXISTS, i_dest, 0, reg_rowid);
                rowid_constraint(p, on_error, dest);
                p.vdbe().jump_here(addr2);
            }
            autoinc_step(p, reg_autoinc, reg_rowid);
        } else if dest.indexes.is_empty()
            && p.db.m_db_flags & crate::connection::DBFLAG_VACUUM_INTO == 0
        {
            addr1 = p.vdbe().add_op2(op::NEW_ROWID, i_dest, reg_rowid);
        } else {
            addr1 = p.vdbe().add_op2(op::ROWID, i_src, reg_rowid);
        }
        let ins_flags = if vacuum {
            p.vdbe().add_op1(op::SEEK_END, i_dest);
            OPFLAG_APPEND | OPFLAG_USESEEKRESULT | OPFLAG_PREFORMAT
        } else {
            OPFLAG_NCHANGE | OPFLAG_LASTROWID | OPFLAG_APPEND | OPFLAG_PREFORMAT
        };
        p.vdbe().add_op3(op::ROW_CELL, i_dest, i_src, reg_rowid);
        p.vdbe().add_op3(op::INSERT, i_dest, reg_data, reg_rowid);
        if !vacuum {
            p.vdbe().change_p4(-1, p4_table(dest));
        }
        p.vdbe().change_p5(ins_flags);
        p.vdbe().add_op2(op::NEXT, i_src, addr1);
        p.vdbe().add_op2(op::CLOSE, i_src, 0);
        p.vdbe().add_op2(op::CLOSE, i_dest, 0);
    } else {
        p.table_lock(i_db_dest, dest.tnum, true, &dest.name);
        p.table_lock(i_db_src, src.tnum, false, &src.name);
    }
    for di in &dest.indexes {
        let mut idx_ins_flags = 0;
        let si = src
            .indexes
            .iter()
            .find(|si| xfer_compatible_index(di, si))
            .expect("a compatible index")
            .clone();
        p.vdbe()
            .add_op3(op::OPEN_READ, i_src, si.tnum as i32, i_db_src as i32);
        p.set_p4_key_info(&si);
        p.comment(si.name.clone());
        p.vdbe()
            .add_op3(op::OPEN_WRITE, i_dest, di.tnum as i32, i_db_dest as i32);
        p.set_p4_key_info(di);
        p.vdbe().change_p5(OPFLAG_BULKCSR);
        p.comment(di.name.clone());
        addr1 = p.vdbe().add_op2(op::REWIND, i_src, 0);
        if vacuum {
            let all_binary = (0..usize::from(si.n_column))
                .all(|i| crate::util::strings::str_icmp(b"BINARY", &si.coll[i]) == 0);
            if all_binary {
                idx_ins_flags = OPFLAG_USESEEKRESULT | OPFLAG_PREFORMAT;
                p.vdbe().add_op1(op::SEEK_END, i_dest);
                p.vdbe().add_op2(op::ROW_CELL, i_dest, i_src);
            }
        } else if !src.has_rowid() && di.is_primary_key() {
            idx_ins_flags |= OPFLAG_NCHANGE;
        }
        if idx_ins_flags != OPFLAG_USESEEKRESULT | OPFLAG_PREFORMAT {
            p.vdbe().add_op3(op::ROW_DATA, i_src, reg_data, 1);
        }
        p.vdbe().add_op2(op::IDX_INSERT, i_dest, reg_data);
        p.vdbe().change_p5(idx_ins_flags | OPFLAG_APPEND);
        p.vdbe().add_op2(op::NEXT, i_src, addr1 + 1);
        p.vdbe().jump_here(addr1);
        p.vdbe().add_op2(op::CLOSE, i_src, 0);
        p.vdbe().add_op2(op::CLOSE, i_dest, 0);
    }
    if empty_src_test != 0 {
        p.vdbe().jump_here(empty_src_test);
    }
    p.release_temp_reg(reg_rowid);
    p.release_temp_reg(reg_data);
    if empty_dest_test != 0 {
        autoincrement_end(p);
        p.vdbe().add_op2(op::HALT, 0, 0);
        p.vdbe().jump_here(empty_dest_test);
        p.vdbe().add_op2(op::CLOSE, i_dest, 0);
        false
    } else {
        true
    }
}

/// `sqlite3Insert`
#[allow(clippy::too_many_lines)]
pub fn insert(
    p: &mut Parse,
    src: Option<Box<SrcList>>,
    select: Option<Box<Select>>,
    columns: Option<Box<IdList>>,
    on_error: u8,
    upsert: Option<Box<Upsert>>,
) {
    if p.n_err > 0 {
        return;
    }
    let Some(mut src) = src else { return };
    let mut select = select;
    let mut list = None;
    if select
        .as_deref()
        .is_some_and(|s| s.sel_flags & sf::VALUES != 0 && s.prior.is_none())
    {
        list = select.take().and_then(|mut s| s.e_list.take());
    }
    let Some(tab) = src_list_lookup(p, &mut src) else {
        return;
    };
    let i_db = tab.i_db;
    let z_db = p.db.dbs[i_db].name.clone().into_bytes();
    if super::auth::denied(
        p,
        super::auth::action::INSERT,
        Some(&tab.name),
        None,
        Some(&z_db),
    ) {
        return;
    }
    let without_rowid = !tab.has_rowid();
    let (trig, tmask) = triggers_exist(p, &tab, tk::INSERT, None);
    let is_view = tab.is_view();
    let tref = TabRef::Schema {
        i_db,
        name: tab.name.clone(),
    };
    if super::select_prep::view_get_column_names(p, &tref) {
        return;
    }
    // (A view's columns are known now.)
    let Some(tab) = super::exprinfo::with_tab(p.db, &tref, Table::clone) else {
        return;
    };
    if is_read_only(p, &tab, super::trigger_code::instead_of_possible(&trig)) {
        return;
    }
    p.vdbe();
    if p.nested == 0 {
        p.vdbe().change_cnt_on = true;
    }
    begin_write_operation(p, select.is_some() || !trig.is_empty(), i_db);
    if columns.is_none() && trig.is_empty() {
        if let Some(s) = select.as_deref() {
            if xfer_optimization(p, &tab, s, on_error, i_db) {
                if p.nested == 0 && p.trigger_tab.is_none() {
                    autoincrement_end(p);
                }
                return;
            }
        }
    }
    let reg_autoinc = autoinc_begin(p, i_db, &tab);
    let n_col = tab.cols.len();
    let mut reg_ins = p.n_mem + 1;
    let mut reg_rowid = reg_ins;
    p.n_mem += n_col as i32 + 1;
    if tab.is_virtual() {
        reg_rowid += 1;
        p.n_mem += 1;
    }
    let mut reg_data = reg_rowid + 1;
    let mut ipk_column: i32 = -1;
    let mut in_order = tab.tab_flags & (tf::OOO_HIDDEN | tf::HAS_STORED) == 0;
    let mut tab_col_map = vec![0usize; n_col];
    if let Some(cols) = columns.as_deref() {
        for (i, z) in cols.a.iter().enumerate() {
            let z = z.clone().unwrap_or_default();
            if let Some(j) = tab.column_index(&z) {
                if tab_col_map[j] == 0 {
                    tab_col_map[j] = i + 1;
                }
                if i != j {
                    in_order = false;
                }
                if j as i32 == i32::from(tab.i_pkey) {
                    ipk_column = i as i32;
                }
                if tab.cols[j].col_flags & (colflag::STORED | colflag::VIRTUAL) != 0 {
                    p.error_msg(format!(
                        "cannot INSERT into generated column \"{}\"",
                        bstr(&tab.cols[j].name)
                    ));
                    return;
                }
            } else if super::resolve::is_rowid(&z) && !without_rowid {
                ipk_column = i as i32;
                in_order = false;
            } else {
                p.error_msg(format!(
                    "table {} has no column named {}",
                    item_name(&src.a[0]),
                    bstr(&z)
                ));
                p.check_schema = true;
                return;
            }
        }
    }
    let n_column: usize;
    let mut use_temp_table = false;
    let mut src_tab = 0;
    let mut reg_from_select = 0;
    let mut reg_yield = 0;
    if let Some(s) = select.as_deref_mut() {
        // A multi-row VALUES already coded as a co-routine.
        let coroutine = match s.src.as_deref() {
            Some(l) if l.a.len() == 1 && l.a[0].fg.via_coroutine && s.prior.is_none() => {
                match &l.a[0].u4 {
                    super::ast::SrcU4::Subq(q) => Some((
                        q.reg_return,
                        q.reg_result,
                        q.select.e_list.as_ref().map_or(0, |e| e.a.len()),
                        item_name(&l.a[0]),
                    )),
                    _ => None,
                }
            }
            _ => None,
        };
        if let Some((reg_return, reg_result, n, name)) = coroutine {
            reg_yield = reg_return;
            reg_from_select = reg_result;
            n_column = n;
            p.explain_qp(false, format!("SCAN {name}"));
            if in_order && n_column == n_col {
                reg_data = reg_from_select;
                reg_rowid = reg_data - 1;
                reg_ins = reg_rowid - i32::from(tab.is_virtual());
            }
        } else {
            p.n_mem += 1;
            reg_yield = p.n_mem;
            let addr_top = p.current_addr() + 1;
            p.vdbe().add_op3(op::INIT_COROUTINE, reg_yield, 0, addr_top);
            let mut dest = SelectDest::new(srt::COROUTINE, reg_yield);
            dest.i_sdst = if in_order { reg_data } else { 0 };
            dest.n_sdst = n_col as i32;
            let rc = select_code(p, s, &mut dest);
            reg_from_select = dest.i_sdst;
            if rc || p.n_err > 0 {
                return;
            }
            p.vdbe().end_coroutine(reg_yield);
            p.clear_temp_reg_cache();
            p.vdbe().jump_here(addr_top - 1);
            n_column = s.e_list.as_ref().map_or(0, |l| l.a.len());
        }
        if !trig.is_empty() || reads_table(p, i_db, &tab) {
            use_temp_table = true;
        }
        if use_temp_table {
            src_tab = p.n_tab;
            p.n_tab += 1;
            let reg_rec = p.get_temp_reg();
            let reg_temp_rowid = p.get_temp_reg();
            p.vdbe()
                .add_op2(op::OPEN_EPHEMERAL, src_tab, n_column as i32);
            let addr_l = p.vdbe().add_op1(op::YIELD, reg_yield);
            p.vdbe()
                .add_op3(op::MAKE_RECORD, reg_from_select, n_column as i32, reg_rec);
            p.vdbe().add_op2(op::NEW_ROWID, src_tab, reg_temp_rowid);
            p.vdbe()
                .add_op3(op::INSERT, src_tab, reg_rec, reg_temp_rowid);
            p.vdbe().goto(addr_l);
            p.vdbe().jump_here(addr_l);
            p.release_temp_reg(reg_rec);
            p.release_temp_reg(reg_temp_rowid);
        }
    } else {
        src_tab = -1;
        if let Some(l) = list.as_deref_mut() {
            n_column = l.a.len();
            let mut r = Resolver {
                p,
                stack: vec![NameCtx::default()],
            };
            if r.resolve_expr_list_names(Some(l)) {
                return;
            }
        } else {
            n_column = 0;
        }
    }
    let _ = src_tab;
    if columns.is_none() && n_column > 0 {
        ipk_column = i32::from(tab.i_pkey);
        if ipk_column >= 0 && tab.tab_flags & tf::HAS_GENERATED != 0 {
            for i in (0..ipk_column as usize).rev() {
                if tab.cols[i].col_flags & colflag::GENERATED != 0 {
                    ipk_column -= 1;
                }
            }
        }
        let mut n_hidden = 0;
        if tab.tab_flags & (tf::HAS_GENERATED | tf::HAS_HIDDEN) != 0 {
            n_hidden = tab
                .cols
                .iter()
                .filter(|c| c.col_flags & colflag::NOINSERT != 0)
                .count();
        }
        if n_column != n_col - n_hidden {
            p.error_msg(format!(
                "table {} has {} columns but {} values were supplied",
                item_name(&src.a[0]),
                n_col - n_hidden,
                n_column
            ));
            return;
        }
    }
    if let Some(cols) = columns.as_deref() {
        if n_column != cols.a.len() {
            p.error_msg(format!("{} values for {} columns", n_column, cols.a.len()));
            return;
        }
    }
    let mut reg_row_count = 0;
    if p.db.flags & cflags::COUNT_ROWS != 0
        && p.nested == 0
        && p.trigger_tab.is_none()
        && !p.b_returning
    {
        p.n_mem += 1;
        reg_row_count = p.n_mem;
        p.vdbe().add_op2(op::INTEGER, 0, reg_row_count);
    }
    let (mut i_data_cur, mut i_idx_cur) = (0, 0);
    let mut reg_idx = Vec::new();
    if !is_view {
        let (n_idx, d, x) = open_table_and_indices(p, &tab, op::OPEN_WRITE, 0, -1, None);
        (i_data_cur, i_idx_cur) = (d, x);
        reg_idx.reserve(n_idx + 1);
        for ix in tab.indexes.iter().take(n_idx) {
            p.n_mem += 1;
            reg_idx.push(p.n_mem);
            p.n_mem += i32::from(ix.n_column);
        }
        p.n_mem += 1;
        reg_idx.push(p.n_mem);
    }
    let mut upsert_ctx = None;
    if let Some(u) = upsert {
        if tab.is_virtual() {
            p.error_msg(format!(
                "UPSERT not implemented for virtual table \"{}\"",
                crate::util::bstr::bstr(&tab.name)
            ));
            return;
        }
        if is_view {
            p.error_msg("cannot UPSERT a view");
            return;
        }
        if super::build::has_explicit_nulls(p, u.target.as_deref()) {
            return;
        }
        src.a[0].i_cursor = i_data_cur;
        let mut ctx = super::upsert::UpsertCtx::new(u);
        ctx.reg_data = reg_data;
        ctx.i_data_cur = i_data_cur;
        ctx.i_idx_cur = i_idx_cur;
        ctx.src = Some(src.clone());
        // (C analyzes from each clause with a target in turn; each pass
        // covers the clauses after it too, and the later passes change
        // nothing.)
        if ctx.clauses[0].target.is_some() && super::upsert::analyze_target(p, &tab, &mut ctx) {
            return;
        }
        upsert_ctx = Some(ctx);
    }
    // The top of the loop.
    let addr_ins_top;
    let addr_cont;
    if use_temp_table {
        addr_ins_top = p.vdbe().add_op1(op::REWIND, src_tab);
        addr_cont = p.current_addr();
    } else if select.is_some() {
        addr_ins_top = p.vdbe().add_op1(op::YIELD, reg_yield);
        addr_cont = addr_ins_top;
        if ipk_column >= 0 {
            p.vdbe()
                .add_op2(op::COPY, reg_from_select + ipk_column, reg_rowid);
        }
    } else {
        addr_ins_top = 0;
        addr_cont = 0;
    }
    // The columns.
    let mut n_hidden = 0;
    let mut i_reg_store = reg_data;
    #[allow(clippy::needless_range_loop)]
    for i in 0..n_col {
        let k: usize;
        if i as i32 == i32::from(tab.i_pkey) {
            p.vdbe().add_op1(op::SOFT_NULL, i_reg_store);
            i_reg_store += 1;
            continue;
        }
        let cf = tab.cols[i].col_flags;
        if cf & colflag::NOINSERT != 0 {
            n_hidden += 1;
            if cf & colflag::VIRTUAL != 0 {
                continue;
            } else if cf & colflag::STORED != 0 {
                if tmask & TRIGGER_BEFORE != 0 {
                    p.vdbe().add_op1(op::SOFT_NULL, i_reg_store);
                }
                i_reg_store += 1;
                continue;
            } else if columns.is_none() {
                code_column_default(p, &tab, i, i_reg_store);
                i_reg_store += 1;
                continue;
            }
        }
        if columns.is_some() {
            let j = tab_col_map[i];
            if j == 0 {
                code_column_default(p, &tab, i, i_reg_store);
                i_reg_store += 1;
                continue;
            }
            k = j - 1;
        } else if n_column == 0 {
            code_column_default(p, &tab, i, i_reg_store);
            i_reg_store += 1;
            continue;
        } else {
            k = i - n_hidden;
        }
        if use_temp_table {
            p.vdbe().add_op3(op::COLUMN, src_tab, k as i32, i_reg_store);
        } else if select.is_some() {
            if reg_from_select != reg_data {
                p.vdbe()
                    .add_op2(op::S_COPY, reg_from_select + k as i32, i_reg_store);
            }
        } else {
            let x = list
                .as_deref_mut()
                .and_then(|l| l.a[k].expr.as_deref_mut())
                .expect("a value");
            let y = expr_code_target(p, x, i_reg_store);
            if y != i_reg_store {
                let o = if x.has(ep::SUBQUERY) {
                    op::COPY
                } else {
                    op::S_COPY
                };
                p.vdbe().add_op2(o, y, i_reg_store);
            }
        }
        i_reg_store += 1;
    }
    let end_of_loop = p.make_label();
    if tmask & TRIGGER_BEFORE != 0 {
        let reg_cols = p.get_temp_range(n_col as i32 + 1);
        if ipk_column < 0 {
            p.vdbe().add_op2(op::INTEGER, -1, reg_cols);
        } else {
            if use_temp_table {
                p.vdbe().add_op3(op::COLUMN, src_tab, ipk_column, reg_cols);
            } else {
                let x = list
                    .as_deref_mut()
                    .and_then(|l| l.a[ipk_column as usize].expr.as_deref_mut())
                    .expect("the rowid");
                expr_code(p, x, reg_cols);
            }
            let a1 = p.vdbe().add_op1(op::NOT_NULL, reg_cols);
            p.vdbe().add_op2(op::INTEGER, -1, reg_cols);
            p.vdbe().jump_here(a1);
            p.vdbe().add_op1(op::MUST_BE_INT, reg_cols);
            p.may_abort();
        }
        p.vdbe().add_op3(
            op::COPY,
            reg_rowid + 1,
            reg_cols + 1,
            i32::from(tab.n_nv_col) - 1,
        );
        if tab.tab_flags & tf::HAS_GENERATED != 0 {
            compute_generated_columns(p, reg_cols + 1, &tab);
        }
        if !is_view {
            table_affinity(p, &tab, reg_cols + 1);
        }
        code_row_trigger(
            p,
            &trig,
            tk::INSERT,
            None,
            TRIGGER_BEFORE,
            &tab,
            reg_cols - n_col as i32 - 1,
            on_error,
            end_of_loop,
        );
        p.release_temp_range(reg_cols, n_col as i32 + 1);
    }
    if !is_view {
        if tab.is_virtual() {
            // The row that the VUpdate opcode will delete: none.
            p.vdbe().add_op2(op::NULL, 0, reg_ins);
        }
        // The rowid.
        let mut append_flag = false;
        if ipk_column >= 0 {
            if use_temp_table {
                p.vdbe().add_op3(op::COLUMN, src_tab, ipk_column, reg_rowid);
            } else if select.is_some() {
                // (Copied at the top of the loop.)
            } else {
                let ipk = list
                    .as_deref_mut()
                    .and_then(|l| l.a[ipk_column as usize].expr.as_deref_mut())
                    .expect("the rowid");
                if ipk.op == tk::NULL && !tab.is_virtual() {
                    p.vdbe()
                        .add_op3(op::NEW_ROWID, i_data_cur, reg_rowid, reg_autoinc);
                    append_flag = true;
                } else {
                    expr_code(p, ipk, reg_rowid);
                }
            }
            if !append_flag {
                if tab.is_virtual() {
                    let a1 = p.current_addr();
                    p.vdbe().add_op2(op::IS_NULL, reg_rowid, a1 + 2);
                } else {
                    let a1 = p.vdbe().add_op1(op::NOT_NULL, reg_rowid);
                    p.vdbe()
                        .add_op3(op::NEW_ROWID, i_data_cur, reg_rowid, reg_autoinc);
                    p.vdbe().jump_here(a1);
                }
                p.vdbe().add_op1(op::MUST_BE_INT, reg_rowid);
                p.may_abort();
            }
        } else if without_rowid || tab.is_virtual() {
            p.vdbe().add_op2(op::NULL, 0, reg_rowid);
        } else {
            p.vdbe()
                .add_op3(op::NEW_ROWID, i_data_cur, reg_rowid, reg_autoinc);
            append_flag = true;
        }
        autoinc_step(p, reg_autoinc, reg_rowid);
        if tab.tab_flags & tf::HAS_GENERATED != 0 {
            compute_generated_columns(p, reg_rowid + 1, &tab);
        }
        if tab.is_virtual() {
            let vt = super::vtab::get_vtable(p.db, &tab).expect("a connected table");
            super::vtab::make_writable(p, &vt);
            p.vdbe()
                .add_op4(op::V_UPDATE, 1, n_col as i32 + 2, reg_ins, P4::Vtab(vt));
            p.vdbe().change_p5(u16::from(if on_error == oe::DEFAULT {
                oe::ABORT
            } else {
                on_error
            }));
            p.may_abort();
        } else {
            let is_replace = generate_constraint_checks(
                p,
                &tab,
                &ConstraintChecks {
                    reg_idx: &reg_idx,
                    i_data_cur,
                    i_idx_cur,
                    reg_new_data: reg_ins,
                    reg_old_data: 0,
                    pk_chng: ipk_column >= 0,
                    override_error: on_error,
                    ignore_dest: end_of_loop,
                    ai_chng: None,
                    upsert: upsert_ctx.as_ref(),
                },
            );
            if p.unsupported.is_some() {
                return;
            }
            if p.db.flags & cflags::FOREIGN_KEYS != 0 {
                super::fkey::fk_check(p, &tab, 0, reg_ins, None, false);
            }
            // (bUseSeek: no REPLACE, or no trigger programs in this program.)
            let use_seek = !is_replace || !(p.sub_depth == 0 && !p.trigger_prgs.is_empty());
            complete_insertion(
                p,
                &tab,
                i_data_cur,
                i_idx_cur,
                reg_ins,
                &reg_idx,
                0,
                append_flag,
                use_seek,
            );
        }
    }
    if reg_row_count != 0 {
        p.vdbe().add_op2(op::ADD_IMM, reg_row_count, 1);
    }
    if !trig.is_empty() {
        code_row_trigger(
            p,
            &trig,
            tk::INSERT,
            None,
            TRIGGER_AFTER,
            &tab,
            reg_data - 2 - n_col as i32,
            on_error,
            end_of_loop,
        );
    }
    p.resolve_label(end_of_loop);
    if use_temp_table {
        p.vdbe().add_op2(op::NEXT, src_tab, addr_cont);
        p.vdbe().jump_here(addr_ins_top);
        p.vdbe().add_op1(op::CLOSE, src_tab);
    } else if select.is_some() {
        p.vdbe().goto(addr_cont);
        p.vdbe().jump_here(addr_ins_top);
    }
    if p.nested == 0 && p.trigger_tab.is_none() {
        autoincrement_end(p);
    }
    if reg_row_count != 0 {
        code_change_count(p, reg_row_count, "rows inserted");
    }
}
