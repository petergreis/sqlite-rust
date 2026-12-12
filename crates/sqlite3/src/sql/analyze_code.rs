//! ANALYZE (`analyze.c`: `sqlite3Analyze` and the code it generates).
//!
//! The default build has no `SQLITE_ENABLE_STAT4`, so only
//! `sqlite_stat1` is filled; `sqlite_stat4` and `sqlite_stat3`, when they
//! exist, are cleared.  The three functions the program calls,
//! `stat_init()`, `stat_push()` and `stat_get()`, gather the statistics
//! when it runs; they come with the SQL functions (Phase 7).

use std::sync::Arc;

use super::build::{
    find_db_name, find_index, find_table, locate_table, nested_parse, two_part_name,
};
use super::parse::Parse;
use super::schema::{Index, Table};
use super::select::name_from_token;
use crate::error::ErrorCode;
use crate::printf::Arg;
use crate::util::strings::strnicmp;
use crate::vdbe::exec::{OPFLAG_APPEND, OPFLAG_P2ISREG};
use crate::vdbe::func::FuncImpl;
use crate::vdbe::opcodes::op;
use crate::vdbe::program::{FuncDef, P4};

use super::ast::Token;

/// `SQLITE_Stat4`: the optimization flag of STAT4 statistics.
const OPT_STAT4: u32 = 0x0000_0800;
/// `SQLITE_NULLEQ`
const NULLEQ: u16 = 0x80;

/// A function the ANALYZE program calls (`statInitFuncdef` and friends).
fn stat_func(name: &str, n_arg: i16) -> Arc<FuncDef> {
    let imp: FuncImpl = match name {
        "stat_init" => FuncImpl::Scalar(Arc::new(stat_init)),
        "stat_push" => FuncImpl::Scalar(Arc::new(stat_push)),
        _ => FuncImpl::Scalar(Arc::new(stat_get)),
    };
    Arc::new(FuncDef {
        name: name.to_string(),
        n_arg,
        func_flags: 1, // SQLITE_UTF8
        imp,
    })
}

/// `StatAccum` (without STAT4): the rows of an index scanned so far, and
/// for each column, how many times it differed from the row before.
#[derive(Debug)]
struct StatAccum {
    n_est: u64,
    n_row: u64,
    n_limit: i32,
    n_col: i32,
    n_key_col: i32,
    n_skip_ahead: u8,
    an_dlt: Vec<u64>,
}

/// The pointer type of the `stat_init()` value.
const STAT_PTR: &str = "StatAccum";

/// The accumulator `stat_init()` made, from the register holding it.
fn stat_of(m: &crate::vdbe::Mem) -> Option<Arc<std::sync::Mutex<StatAccum>>> {
    m.value_pointer(STAT_PTR)?
        .downcast::<std::sync::Mutex<StatAccum>>()
        .ok()
}

/// `statInit`: `stat_init(N, K, EST, LIMIT)`.
fn stat_init(ctx: &mut crate::vdbe::func::FuncContext<'_>, argv: &mut [crate::vdbe::Mem]) {
    let n_col = argv[0].int_value() as i32;
    let p = StatAccum {
        n_key_col: argv[1].int_value() as i32,
        n_est: argv[2].int_value() as u64,
        n_row: 0,
        n_limit: argv[3].int_value() as i32,
        n_col,
        n_skip_ahead: 0,
        an_dlt: vec![0; n_col.max(0) as usize],
    };
    ctx.result_pointer(Arc::new(std::sync::Mutex::new(p)), STAT_PTR);
}

/// `statPush`: `stat_push(P, C)`, the next row, whose first column to
/// differ from the row before is C.
fn stat_push(ctx: &mut crate::vdbe::func::FuncContext<'_>, argv: &mut [crate::vdbe::Mem]) {
    let Some(s) = stat_of(&argv[0]) else { return };
    let i_chng = argv[1].int_value() as i32;
    let mut p = s.lock().expect("the accumulator");
    if p.n_row != 0 {
        for i in i_chng.max(0)..p.n_col {
            p.an_dlt[i as usize] += 1;
        }
    }
    p.n_row += 1;
    if p.n_limit != 0 && p.n_row > p.n_limit as u64 * (u64::from(p.n_skip_ahead) + 1) {
        p.n_skip_ahead += 1;
        let v = i64::from(p.an_dlt[0] > 0);
        drop(p);
        ctx.result_int(v);
    }
}

/// `statGet`: `stat_get(P)`, the `sqlite_stat1.stat` text.
fn stat_get(ctx: &mut crate::vdbe::func::FuncContext<'_>, argv: &mut [crate::vdbe::Mem]) {
    let Some(s) = stat_of(&argv[0]) else { return };
    let p = s.lock().expect("the accumulator");
    let mut z = format!(
        "{}",
        if p.n_skip_ahead != 0 {
            p.n_est
        } else {
            p.n_row
        }
    );
    for i in 0..p.n_key_col.max(0) as usize {
        let n_distinct = p.an_dlt[i] + 1;
        let mut v = p.n_row.div_ceil(n_distinct);
        if v == 2 && p.n_row * 10 <= n_distinct * 11 {
            v = 1;
        }
        z.push_str(&format!(" {v}"));
    }
    drop(p);
    ctx.result_text(z.as_bytes());
}

/// `sqlite3TouchRegister`: make sure registers up to `i_reg` are handed
/// out.
fn touch_register(p: &mut Parse, i_reg: i32) {
    if p.n_mem < i_reg {
        p.n_mem = i_reg;
    }
}

/// `openStatTable`: make `sqlite_stat1` if it does not exist, clear the
/// statistics tables (only the rows of table or index `z_where`, of kind
/// `z_where_type`, when given), and open `sqlite_stat1` on `i_stat_cur`.
fn open_stat_table(
    p: &mut Parse,
    i_db: usize,
    i_stat_cur: i32,
    z_where: Option<&[u8]>,
    z_where_type: &str,
) {
    const TABLES: [(&str, Option<&str>); 3] = [
        ("sqlite_stat1", Some("tbl,idx,stat")),
        ("sqlite_stat4", None),
        ("sqlite_stat3", None),
    ];
    const N_TO_OPEN: usize = 1;
    p.vdbe();
    let db_name = p.db.dbs[i_db].name.clone();
    let mut a_root = [0i32; 3];
    let mut a_create = [0u16; 3];
    for (i, (z_tab, z_cols)) in TABLES.iter().enumerate() {
        let found = find_table(p.db, z_tab.as_bytes(), Some(db_name.as_bytes())).map(|t| t.tnum);
        match found {
            None => {
                if i < N_TO_OPEN {
                    nested_parse(
                        p,
                        "CREATE TABLE %Q.%s(%s)",
                        &[
                            Arg::from(db_name.as_str()),
                            Arg::from(*z_tab),
                            Arg::from(z_cols.unwrap_or_default()),
                        ],
                    );
                    a_root[i] = p.cr_reg_root;
                    a_create[i] = OPFLAG_P2ISREG;
                }
            }
            Some(tnum) => {
                a_root[i] = tnum as i32;
                p.table_lock(i_db, tnum, true, z_tab.as_bytes());
                if let Some(w) = z_where {
                    nested_parse(
                        p,
                        "DELETE FROM %Q.%s WHERE %s=%Q",
                        &[
                            Arg::from(db_name.as_str()),
                            Arg::from(*z_tab),
                            Arg::from(z_where_type),
                            Arg::from(w),
                        ],
                    );
                } else {
                    p.vdbe().add_op2(op::CLEAR, a_root[i], i_db as i32);
                }
            }
        }
    }
    for i in 0..N_TO_OPEN {
        let v = p.vdbe();
        v.add_op4_int(
            op::OPEN_WRITE,
            i_stat_cur + i as i32,
            a_root[i],
            i_db as i32,
            3,
        );
        v.change_p5(a_create[i]);
        v.comment(TABLES[i].0.as_bytes().to_vec());
    }
}

/// `sqlite3VdbeLoadString`
fn load_string(p: &mut Parse, reg: i32, z: &[u8]) {
    p.vdbe()
        .add_op4(op::STRING8, 0, reg, 0, P4::Str(z.to_vec()));
}

/// `analyzeOneTable`: the code that gathers the statistics of the indexes
/// of `tab` (only `only_idx` if given) into `sqlite_stat1`.
#[allow(clippy::too_many_lines)]
fn analyze_one_table(
    p: &mut Parse,
    tab: &Table,
    only_idx: Option<&Index>,
    i_stat_cur: i32,
    i_mem: i32,
    i_tab: i32,
) {
    let mut i_mem = i_mem;
    let mut i_tab = i_tab;
    let mut next = || {
        i_mem += 1;
        i_mem - 1
    };
    let reg_new_rowid = next();
    let reg_stat = next();
    let reg_chng = next();
    let reg_rowid = next();
    let reg_temp = next();
    let reg_temp2 = next();
    let reg_tabname = next();
    let reg_idxname = next();
    let reg_stat1 = next();
    let reg_prev = i_mem;
    touch_register(p, i_mem);
    p.vdbe();
    if !tab.is_ordinary() {
        return;
    }
    // sqlite3_strlike("sqlite\_%", zName, '\')
    if strnicmp(Some(&tab.name), Some(b"sqlite_"), 7) == 0 {
        return;
    }
    let i_db = tab.i_db;
    let z_db = p.db.dbs[i_db].name.clone().into_bytes();
    if super::auth::auth_check(
        p,
        super::auth::action::ANALYZE,
        Some(&tab.name),
        None,
        Some(&z_db),
    ) != super::auth::OK
    {
        return;
    }
    p.table_lock(i_db, tab.tnum, false, &tab.name);
    let i_tab_cur = i_tab;
    let i_idx_cur = i_tab + 1;
    i_tab += 2;
    p.n_tab = p.n_tab.max(i_tab);
    p.open_table(i_tab_cur, i_db, tab, op::OPEN_READ);
    load_string(p, reg_tabname, &tab.name);
    let mut need_table_cnt = true;
    let stat4_off = i32::from(p.db.db_opt_flags & OPT_STAT4 != 0);
    let n_limit = p.db.n_analysis_limit;
    for ix in &tab.indexes {
        if only_idx.is_some_and(|o| o.name != ix.name) {
            continue;
        }
        if ix.part_idx_where.is_none() {
            need_table_cnt = false;
        }
        let (n_col, z_idx_name, n_col_test) = if !tab.has_rowid() && ix.is_primary_key() {
            let n = i32::from(ix.n_key_col);
            (n, tab.name.clone(), n - 1)
        } else {
            let n = i32::from(ix.n_column);
            let t = if ix.uniq_not_null {
                i32::from(ix.n_key_col) - 1
            } else {
                n - 1
            };
            (n, ix.name.clone(), t)
        };
        load_string(p, reg_idxname, &z_idx_name);
        let c = format!(
            "Analysis for {}.{}",
            crate::util::bstr::bstr(&tab.name),
            crate::util::bstr::bstr(&z_idx_name)
        );
        p.vdbe().comment(c.into_bytes());
        touch_register(p, reg_prev + n_col_test);
        p.vdbe()
            .add_op3(op::OPEN_READ, i_idx_cur, ix.tnum as i32, i_db as i32);
        p.set_p4_key_info(ix);
        p.vdbe().comment(ix.name.clone());
        let v = p.vdbe();
        v.add_op2(op::INTEGER, n_limit, reg_temp2);
        v.add_op2(op::INTEGER, n_col, reg_stat + 1);
        v.add_op2(op::INTEGER, i32::from(ix.n_key_col), reg_rowid);
        v.add_op3(op::COUNT, i_idx_cur, reg_temp, stat4_off);
        v.add_function_call(0, reg_stat + 1, reg_stat, 4, stat_func("stat_init", 4), 0);
        let mut addr_goto_end = v.add_op1(op::REWIND, i_idx_cur);
        v.add_op2(op::INTEGER, 0, reg_chng);
        let mut addr_next_row = v.current_addr();
        if n_col_test > 0 {
            let end_distinct_test = p.make_label();
            p.vdbe().add_op0(op::GOTO);
            addr_next_row = p.current_addr();
            if n_col_test == 1 && ix.n_key_col == 1 && ix.on_error != super::ast::oe::NONE {
                p.vdbe().add_op2(op::NOT_NULL, reg_prev, end_distinct_test);
            }
            let mut goto_chng = Vec::with_capacity(n_col_test as usize);
            for i in 0..n_col_test {
                let coll = {
                    let e = p.db.enc;
                    super::codegen::coll_seq(p.db, &ix.coll[i as usize], e)
                };
                let v = p.vdbe();
                v.add_op2(op::INTEGER, i, reg_chng);
                v.add_op3(op::COLUMN, i_idx_cur, i, reg_temp);
                comment_index_column(p, tab, ix, i as usize);
                let v = p.vdbe();
                goto_chng.push(v.add_op4(op::NE, reg_temp, 0, reg_prev + i, P4::CollSeq(coll)));
                v.change_p5(NULLEQ);
            }
            let v = p.vdbe();
            v.add_op2(op::INTEGER, n_col_test, reg_chng);
            v.add_op2(op::GOTO, 0, end_distinct_test);
            v.jump_here(addr_next_row - 1);
            for i in 0..n_col_test {
                p.vdbe().jump_here(goto_chng[i as usize]);
                p.vdbe().add_op3(op::COLUMN, i_idx_cur, i, reg_prev + i);
                comment_index_column(p, tab, ix, i as usize);
            }
            p.resolve_label(end_distinct_test);
        }
        let v = p.vdbe();
        v.add_function_call(1, reg_stat, reg_temp, 2, stat_func("stat_push", 2), 0);
        if n_limit != 0 {
            let j1 = v.add_op1(op::IS_NULL, reg_temp);
            let j2 = v.add_op1(op::IF, reg_temp);
            let j3 = v.add_op4_int(op::SEEK_GT, i_idx_cur, 0, reg_prev, 1);
            v.jump_here(j1);
            v.add_op2(op::NEXT, i_idx_cur, addr_next_row);
            v.jump_here(j2);
            v.jump_here(j3);
        } else {
            v.add_op2(op::NEXT, i_idx_cur, addr_next_row);
        }
        if ix.part_idx_where.is_some() {
            v.jump_here(addr_goto_end);
            addr_goto_end = 0;
        }
        // callStatGet(STAT_GET_STAT1)
        v.add_function_call(0, reg_stat, reg_stat1, 1, stat_func("stat_get", 1), 0);
        v.add_op4(
            op::MAKE_RECORD,
            reg_tabname,
            3,
            reg_temp,
            P4::Str(b"BBB".to_vec()),
        );
        v.add_op2(op::NEW_ROWID, i_stat_cur, reg_new_rowid);
        v.add_op3(op::INSERT, i_stat_cur, reg_temp, reg_new_rowid);
        v.change_p5(OPFLAG_APPEND);
        if addr_goto_end != 0 {
            v.jump_here(addr_goto_end);
        }
    }
    if only_idx.is_none() && need_table_cnt {
        let v = p.vdbe();
        v.comment(tab.name.clone());
        v.add_op2(op::COUNT, i_tab_cur, reg_stat1);
        let j_zero_rows = v.add_op1(op::IF_NOT, reg_stat1);
        v.add_op2(op::NULL, 0, reg_idxname);
        v.add_op4(
            op::MAKE_RECORD,
            reg_tabname,
            3,
            reg_temp,
            P4::Str(b"BBB".to_vec()),
        );
        v.add_op2(op::NEW_ROWID, i_stat_cur, reg_new_rowid);
        v.add_op3(op::INSERT, i_stat_cur, reg_temp, reg_new_rowid);
        v.change_p5(OPFLAG_APPEND);
        v.jump_here(j_zero_rows);
    }
}

/// `analyzeVdbeCommentIndexWithColumnName`: name the `k`-th column of
/// `ix` in a comment.
fn comment_index_column(p: &mut Parse, tab: &Table, ix: &Index, k: usize) {
    let i = ix.ai_column[k];
    let n = crate::util::bstr::bstr(&ix.name);
    let c = if i == super::schema::XN_ROWID {
        format!("{n}.rowid")
    } else if i == super::schema::XN_EXPR {
        format!("{n}.expr({k})")
    } else {
        format!(
            "{n}.{}",
            crate::util::bstr::bstr(&tab.cols[i as usize].name)
        )
    };
    p.vdbe().comment(c.into_bytes());
}

/// `loadAnalysis`
fn load_analysis(p: &mut Parse, i_db: usize) {
    p.vdbe().add_op1(op::LOAD_ANALYSIS, i_db as i32);
}

/// `analyzeDatabase`
fn analyze_database(p: &mut Parse, i_db: usize) {
    super::delete::begin_write_operation(p, false, i_db);
    let i_stat_cur = p.n_tab;
    p.n_tab += 3;
    open_stat_table(p, i_db, i_stat_cur, None, "");
    let i_mem = p.n_mem + 1;
    let i_tab = p.n_tab;
    let tabs: Vec<Table> = p.db.dbs[i_db]
        .schema
        .tbl_hash
        .iter()
        .map(|(_, t)| t.clone())
        .collect();
    for tab in &tabs {
        analyze_one_table(p, tab, None, i_stat_cur, i_mem, i_tab);
    }
    load_analysis(p, i_db);
}

/// `analyzeTable`
fn analyze_table(p: &mut Parse, tab: &Table, only_idx: Option<&Index>) {
    let i_db = tab.i_db;
    super::delete::begin_write_operation(p, false, i_db);
    let i_stat_cur = p.n_tab;
    p.n_tab += 3;
    match only_idx {
        Some(ix) => open_stat_table(p, i_db, i_stat_cur, Some(&ix.name), "idx"),
        None => open_stat_table(p, i_db, i_stat_cur, Some(&tab.name), "tbl"),
    }
    let (m, t) = (p.n_mem + 1, p.n_tab);
    analyze_one_table(p, tab, only_idx, i_stat_cur, m, t);
    load_analysis(p, i_db);
}

/// `sqlite3Analyze`: ANALYZE, ANALYZE `database`, or ANALYZE
/// `[database.]table-or-index`.
pub fn analyze(p: &mut Parse, n1: Option<&Token>, n2: Option<&Token>) {
    if super::prepare::read_schema(p) != ErrorCode::OK {
        return;
    }
    match (n1, n2) {
        (None, _) => {
            for i in 0..p.db.dbs.len() {
                if i != 1 {
                    analyze_database(p, i);
                }
            }
        }
        (Some(a), Some(b)) => {
            let as_db = if b.n == 0 {
                name_from_token(p, Some(a)).and_then(|n| find_db_name(p.db, &n))
            } else {
                None
            };
            if let Some(i_db) = as_db {
                analyze_database(p, i_db);
            } else if let Some((i_db, t)) = two_part_name(p, a, b) {
                let z_db = (b.n > 0).then(|| p.db.dbs[i_db].name.clone().into_bytes());
                if let Some(z) = name_from_token(p, Some(&t)) {
                    let found = find_index(p.db, &z, z_db.as_deref())
                        .map(|(_, t, x)| (t.clone(), x.clone()));
                    if let Some((tab, ix)) = found {
                        analyze_table(p, &tab, Some(&ix));
                    } else if let Some((d, name)) = locate_table(p, 0, &z, z_db.as_deref()) {
                        let tab = p.db.dbs[d]
                            .schema
                            .tbl_hash
                            .find(&name)
                            .expect("the table")
                            .clone();
                        analyze_table(p, &tab, None);
                    }
                }
            }
        }
        (Some(_), None) => unreachable!("a second name"),
    }
    // (Not inside OP_SqlExec, as PRAGMA optimize runs it: that would
    // expire the statement running it.)
    if p.db.n_sql_exec == 0 {
        p.vdbe().add_op0(op::EXPIRE);
    }
}
