//! PRAGMA (`pragma.c`: `sqlite3Pragma` and its helpers).
//!
//! Many pragmas act when they are compiled (they set a connection or pager
//! setting, or read one into the program as a constant); the rest generate
//! code.  The b-tree and pager settings are read from the database's
//! b-tree, or from the settings that stand in for it in the golden tests
//! (`Db::stand_in`).

use super::ast::oe;
use super::ast::Token;
use super::build::{code_verify_named_schema, find_index, find_table, locate_table, two_part_name};
use super::parse::Parse;
use super::pragma_tab::{flg, typ, PragmaName, PRAGMAS, PRAG_CNAME};
use super::schema::{colflag, column_type};
use super::select::name_from_token;
use crate::connection::{flags, limit, Db, DBFLAG_ENCODING_FIXED};
use crate::error::ErrorCode;
use crate::sql::ast::TabRef;
use crate::sql::schema::{tf, Table};
use crate::util::bstr::bstr;
use crate::util::num::{atoi, dec_or_hex_to_i64, get_int32, AtoiStatus};
use crate::util::strings::str_icmp;
use crate::vdbe::opcodes::op;
use crate::vdbe::program::P4;

/// `PAGER_LOCKINGMODE_QUERY`
const LOCKINGMODE_QUERY: i32 = -1;
/// `PAGER_LOCKINGMODE_EXCLUSIVE`
const LOCKINGMODE_EXCLUSIVE: i32 = 1;
/// `PAGER_JOURNALMODE_QUERY`
const JOURNALMODE_QUERY: i32 = -1;
/// `PAGER_JOURNALMODE_OFF`
const JOURNALMODE_OFF: i32 = 2;
/// `SQLITE_DEFAULT_CACHE_SIZE`
const DEFAULT_CACHE_SIZE: i32 = -2000;
/// `SQLITE_MAX_DB`
const MAX_DB: i32 = 12;
/// `SQLITE_MAX_MMAP_SIZE` (Linux and macOS, 64-bit)
const MAX_MMAP_SIZE: i64 = 0x7fff_0000;
/// `SQLITE_INTEGRITY_CHECK_ERROR_MAX`
const INTEGRITY_CHECK_ERROR_MAX: i32 = 100;
/// `PAGER_SYNCHRONOUS_MASK`
const SYNCHRONOUS_MASK: i32 = 0x07;

/// `getSafetyLevel`: a safety level (0 off, 1 normal, 2 full, 3 extra)
/// from a number or a word; `dflt` if it is neither.  With `omit_full`,
/// only the words for 0 and 1 count.
fn get_safety_level(z: &[u8], omit_full: bool, dflt: u8) -> u8 {
    const WORDS: [(&[u8], u8); 8] = [
        (b"on", 1),
        (b"no", 0),
        (b"off", 0),
        (b"false", 0),
        (b"yes", 1),
        (b"true", 1),
        (b"extra", 3),
        (b"full", 2),
    ];
    if z.first().is_some_and(u8::is_ascii_digit) {
        return u8::from(atoi(z) != 0);
    }
    for (w, v) in WORDS {
        if w.len() == z.len() && str_icmp(w, z) == 0 && (!omit_full || v <= 1) {
            return v;
        }
    }
    dflt
}

/// `sqlite3GetBoolean`
pub fn get_boolean(z: &[u8], dflt: u8) -> bool {
    get_safety_level(z, true, dflt) != 0
}

/// `getLockingMode`
fn get_locking_mode(z: Option<&[u8]>) -> i32 {
    if let Some(z) = z {
        if str_icmp(z, b"exclusive") == 0 {
            return LOCKINGMODE_EXCLUSIVE;
        }
        if str_icmp(z, b"normal") == 0 {
            return 0;
        }
    }
    LOCKINGMODE_QUERY
}

/// `getAutoVacuum`: 0 none, 1 full, 2 incremental.
fn get_auto_vacuum(z: &[u8]) -> i32 {
    if str_icmp(z, b"none") == 0 {
        return 0;
    }
    if str_icmp(z, b"full") == 0 {
        return 1;
    }
    if str_icmp(z, b"incremental") == 0 {
        return 2;
    }
    let i = atoi(z);
    if (0..=2).contains(&i) {
        i
    } else {
        0
    }
}

/// `getTempStore`: 0 default, 1 file, 2 memory.
fn get_temp_store(z: &[u8]) -> u8 {
    match z.first() {
        Some(c @ b'0'..=b'2') => c - b'0',
        _ if str_icmp(z, b"file") == 0 => 1,
        _ if str_icmp(z, b"memory") == 0 => 2,
        _ => 0,
    }
}

/// `sqlite3JournalModename`
pub fn journal_mode_name(e_mode: i32) -> Option<&'static str> {
    ["delete", "persist", "off", "truncate", "memory", "wal"]
        .get(usize::try_from(e_mode).ok()?)
        .copied()
}

/// `actionName`
fn action_name(action: u8) -> &'static str {
    match action {
        oe::SET_NULL => "SET NULL",
        oe::SET_DFLT => "SET DEFAULT",
        oe::CASCADE => "CASCADE",
        oe::RESTRICT => "RESTRICT",
        _ => "NO ACTION",
    }
}

/// The pragmas only `SQLITE_DEBUG` builds have (`lock_status` also
/// comes with `SQLITE_TEST`).
/// The pragmas of builds for other platforms or with extensions this
/// port does not have (`data_store_directory`: Windows;
/// `lock_proxy_file`: `SQLITE_ENABLE_LOCKING_STYLE`;
/// `activate_extensions`: `SQLITE_ENABLE_CEROD`).
const ABSENT: [&str; 3] = [
    "activate_extensions",
    "data_store_directory",
    "lock_proxy_file",
];

const DEBUG_ONLY: [&str; 9] = [
    "lock_status",
    "parser_trace",
    "sql_trace",
    "stats",
    "vdbe_addoptrace",
    "vdbe_debug",
    "vdbe_eqp",
    "vdbe_listing",
    "vdbe_trace",
];

/// Whether this build has the pragma: the debug-only ones only for the
/// `SQLITE_DEBUG`-like setting the code tests use.
fn pragma_present(pr: &PragmaName, debug: bool) -> bool {
    !ABSENT.contains(&pr.name) && (debug || !DEBUG_ONLY.contains(&pr.name))
}

/// `pragmaLocate`
pub(super) fn pragma_locate(name: &[u8], debug: bool) -> Option<&'static PragmaName> {
    PRAGMAS
        .binary_search_by(|p| str_icmp(p.name.as_bytes(), name).cmp(&0))
        .ok()
        .map(|i| &PRAGMAS[i])
        .filter(|pr| pragma_present(pr, debug))
}

/// `sqlite3PreferredTableName`
fn preferred_table_name(name: &[u8]) -> &[u8] {
    if str_icmp(name, b"sqlite_master") == 0 {
        b"sqlite_schema"
    } else if str_icmp(name, b"sqlite_temp_master") == 0 {
        b"sqlite_temp_schema"
    } else {
        name
    }
}

/// `setPragmaResultColumnNames`
fn set_result_column_names(p: &mut Parse, pragma: &PragmaName) {
    let n = pragma.n_cname;
    let v = p.vdbe();
    v.set_num_cols(if n == 0 { 1 } else { u16::from(n) });
    if n == 0 {
        v.set_col_name(0, 0, pragma.name.as_bytes().to_vec());
    } else {
        for i in 0..usize::from(n) {
            let name = PRAG_CNAME[usize::from(pragma.i_cname) + i];
            v.set_col_name(i, 0, name.as_bytes().to_vec());
        }
    }
}

/// `returnSingleInt`
fn return_single_int(p: &mut Parse, value: i64) {
    let v = p.vdbe();
    v.add_int64(1, value);
    v.add_op2(op::RESULT_ROW, 1, 1);
}

/// `returnSingleText`
fn return_single_text(p: &mut Parse, value: Option<&[u8]>) {
    if let Some(z) = value {
        let v = p.vdbe();
        v.add_op4(op::STRING8, 0, 1, 0, P4::Str(z.to_vec()));
        v.add_op2(op::RESULT_ROW, 1, 1);
    }
}

/// A value for [`multi_load`].
enum Ml {
    /// `s`: a string, or NULL.
    S(Option<Vec<u8>>),
    /// `i`: an integer.
    I(i32),
}

/// `sqlite3VdbeMultiLoad`: load `vals` into registers from `dest` on, and
/// make them a result row unless `no_row` (C's `X` at the end).
fn multi_load(p: &mut Parse, dest: i32, vals: Vec<Ml>, no_row: bool) {
    let n = vals.len() as i32;
    let v = p.vdbe();
    for (i, x) in vals.into_iter().enumerate() {
        let r = dest + i as i32;
        match x {
            Ml::S(Some(z)) => {
                v.add_op4(op::STRING8, 0, r, 0, P4::Str(z));
            }
            Ml::S(None) => {
                v.add_op2(op::NULL, 0, r);
            }
            Ml::I(k) => {
                v.add_op2(op::INTEGER, k, r);
            }
        }
    }
    if !no_row {
        v.add_op2(op::RESULT_ROW, dest, n);
    }
}

/// `sqlite3BtreeGetPageSize`
fn bt_page_size(d: &Db) -> i32 {
    d.bt.as_ref()
        .map_or(d.stand_in.page_size, |b| b.page_size() as i32)
}

/// `sqlite3BtreeSecureDelete`
fn bt_secure_delete(d: &mut Db, new_flag: i32) -> i32 {
    match d.bt.as_mut() {
        Some(b) => b.secure_delete(new_flag),
        None => {
            if new_flag >= 0 {
                d.stand_in.secure_delete = new_flag;
            }
            d.stand_in.secure_delete
        }
    }
}

/// `sqlite3PagerLockingMode`
fn pager_locking_mode(d: &mut Db, mode: i32) -> i32 {
    match d.bt.as_mut() {
        Some(b) => b.pager_mut().locking_mode(mode),
        None => {
            if mode >= 0 && !d.stand_in.fixed_locking {
                d.stand_in.locking_mode = mode;
            }
            d.stand_in.locking_mode
        }
    }
}

/// `sqlite3PagerJournalSizeLimit`
fn pager_journal_size_limit(d: &mut Db, limit: i64) -> i64 {
    match d.bt.as_mut() {
        Some(b) => b.pager_mut().journal_size_limit(limit),
        None => {
            if limit >= -1 {
                d.stand_in.journal_size_limit = limit;
            }
            d.stand_in.journal_size_limit
        }
    }
}

/// `sqlite3BtreeGetAutoVacuum`
fn bt_auto_vacuum(d: &Db) -> i32 {
    d.bt.as_ref()
        .map_or(d.stand_in.auto_vacuum, |b| i32::from(b.auto_vacuum()))
}

/// `sqlite3BtreeSetSpillSize`
fn bt_set_spill_size(d: &mut Db, mx_page: i32) -> i32 {
    match d.bt.as_mut() {
        Some(b) => b.set_spill_size(mx_page),
        None => {
            if mx_page != 0 {
                d.stand_in.spill_size = mx_page;
            }
            d.stand_in.spill_size
        }
    }
}

/// `setAllPagerFlags`: give each pager the safety level and the flags
/// that concern it.
fn set_all_pager_flags(p: &mut Parse) {
    if !p.db.auto_commit {
        return;
    }
    let f = p.db.flags & (flags::FULL_FSYNC | flags::CKPT_FULL_FSYNC | flags::CACHE_SPILL);
    for d in &mut p.db.dbs {
        let level = d.safety_level;
        if let Some(b) = d.bt.as_mut() {
            b.set_pager_flags(u32::from(level) | f as u32);
        }
    }
}

/// `sqlite3Pragma`: PRAGMA `[id1.]id2` (`id2` empty when there is no
/// schema), with `value` if given (after a minus sign, `minus`).
#[allow(clippy::too_many_lines)]
pub fn pragma(p: &mut Parse, id1: &Token, id2: &Token, value: Option<&Token>, minus: bool) {
    p.vdbe().run_only_once();
    p.n_mem = 2;
    let Some((i_db, id)) = two_part_name(p, id1, id2) else {
        return;
    };
    if i_db == 1 && super::build::open_temp_database(p) {
        return;
    }
    let Some(z_left) = name_from_token(p, Some(&id)) else {
        return;
    };
    let z_right: Option<Vec<u8>> = match value {
        Some(t) if minus => {
            let mut z = b"-".to_vec();
            z.extend_from_slice(p.text(t));
            Some(z)
        }
        Some(t) => name_from_token(p, Some(t)),
        None => None,
    };
    let z_db: Option<Vec<u8>> = (id2.n > 0).then(|| p.db.dbs[i_db].name.clone().into_bytes());
    if super::auth::denied(
        p,
        super::auth::action::PRAGMA,
        Some(&z_left),
        z_right.as_deref(),
        z_db.as_deref(),
    ) {
        return;
    }
    // Send SQLITE_FCNTL_PRAGMA to the database file (of "main" unless a
    // schema was named): a VFS may handle the pragma itself.
    let i_fcntl = if id2.n > 0 { i_db } else { 0 };
    let mut fc = crate::os::FileControl::Pragma {
        name: z_left.clone(),
        value: z_right.clone(),
        result: None,
    };
    let rc = match p.db.dbs.get_mut(i_fcntl).and_then(|d| d.bt.as_mut()) {
        Some(bt) => bt.pager_mut().file_control(&mut fc),
        // No file to ask (a schema without a btree, as the code-golden
        // test builds): nothing handles the pragma.
        None => Err(ErrorCode::NOTFOUND),
    };
    let crate::os::FileControl::Pragma { result, .. } = fc else {
        unreachable!()
    };
    match rc {
        Ok(()) => {
            let v = p.vdbe();
            v.set_num_cols(1);
            v.set_col_name(0, 0, result.clone().unwrap_or_default());
            return_single_text(p, result.as_deref());
            return;
        }
        Err(e) if e != ErrorCode::NOTFOUND => {
            if let Some(m) = result {
                p.error_msg(String::from_utf8_lossy(&m));
            }
            p.n_err += 1;
            p.rc = e;
            return;
        }
        Err(_) => {}
    }
    let Some(pragma) = pragma_locate(&z_left, p.explain_always) else {
        return;
    };
    if pragma.flags & flg::NEED_SCHEMA != 0 && super::prepare::read_schema(p) != ErrorCode::OK {
        return;
    }
    if pragma.flags & flg::NO_COLUMNS == 0
        && (pragma.flags & flg::NO_COLUMNS1 == 0 || z_right.is_none())
    {
        set_result_column_names(p, pragma);
    }
    let zr = z_right.as_deref();
    let d = i_db as i32;
    match pragma.typ {
        typ::DEFAULT_CACHE_SIZE => {
            p.vdbe().uses_btree(i_db);
            match zr {
                None => {
                    p.n_mem += 2;
                    let v = p.vdbe();
                    let a = v.current_addr();
                    v.add_op2(op::TRANSACTION, d, 0);
                    v.add_op3(
                        op::READ_COOKIE,
                        d,
                        1,
                        crate::btree::meta::DEFAULT_CACHE_SIZE as i32,
                    );
                    v.add_op2(op::IF_POS, 1, a + 8);
                    v.add_op2(op::INTEGER, 0, 2);
                    v.add_op3(op::SUBTRACT, 1, 2, 1);
                    v.add_op2(op::IF_POS, 1, a + 8);
                    v.add_op2(op::INTEGER, DEFAULT_CACHE_SIZE, 1);
                    v.add_op0(op::NOOP);
                    v.add_op2(op::RESULT_ROW, 1, 1);
                }
                Some(z) => {
                    let size = atoi(z).wrapping_abs();
                    super::delete::begin_write_operation(p, false, i_db);
                    p.vdbe().add_op3(
                        op::SET_COOKIE,
                        d,
                        crate::btree::meta::DEFAULT_CACHE_SIZE as i32,
                        size,
                    );
                    let db = &mut p.db.dbs[i_db];
                    db.cache_size = size;
                    if let Some(b) = db.bt.as_mut() {
                        b.set_cache_size(size);
                    }
                }
            }
        }
        typ::PAGE_SIZE => match zr {
            None => {
                let size = bt_page_size(&p.db.dbs[i_db]);
                return_single_int(p, i64::from(size));
            }
            Some(z) => {
                p.db.next_pagesize = atoi(z);
                let n = p.db.next_pagesize;
                if let Some(b) = p.db.dbs[i_db].bt.as_mut() {
                    let _ = b.set_page_size(n, 0, false);
                }
            }
        },
        typ::SECURE_DELETE => {
            let mut b = -1;
            if let Some(z) = zr {
                b = if str_icmp(z, b"fast") == 0 {
                    2
                } else {
                    i32::from(get_boolean(z, 0))
                };
            }
            if id2.n == 0 && b >= 0 {
                for db in &mut p.db.dbs {
                    if db.has_bt() {
                        bt_secure_delete(db, b);
                    }
                }
            }
            let r = bt_secure_delete(&mut p.db.dbs[i_db], b);
            return_single_int(p, i64::from(r));
        }
        typ::PAGE_COUNT => {
            p.code_verify_schema(i_db);
            p.n_mem += 1;
            let i_reg = p.n_mem;
            if z_left[0].eq_ignore_ascii_case(&b'p') {
                p.vdbe().add_op2(op::PAGECOUNT, d, i_reg);
            } else {
                let mut x: i64 = 0;
                if let Some(z) = zr {
                    let (v, st) = dec_or_hex_to_i64(z);
                    if st == AtoiStatus::Ok {
                        x = v.clamp(0, 0xffff_fffe);
                    }
                }
                p.vdbe().add_op3(op::MAX_PGCNT, d, i_reg, x as i32);
            }
            p.vdbe().add_op2(op::RESULT_ROW, i_reg, 1);
        }
        typ::LOCKING_MODE => {
            let mut e_mode = get_locking_mode(zr);
            if id2.n == 0 && e_mode == LOCKINGMODE_QUERY {
                e_mode = i32::from(p.db.dflt_lock_mode);
            } else {
                if id2.n == 0 {
                    for ii in 2..p.db.dbs.len() {
                        pager_locking_mode(&mut p.db.dbs[ii], e_mode);
                    }
                    p.db.dflt_lock_mode = e_mode as u8;
                }
                e_mode = pager_locking_mode(&mut p.db.dbs[i_db], e_mode);
            }
            let z: &[u8] = if e_mode == LOCKINGMODE_EXCLUSIVE {
                b"exclusive"
            } else {
                b"normal"
            };
            return_single_text(p, Some(z));
        }
        typ::JOURNAL_MODE => {
            let mut e_mode;
            match zr {
                None => e_mode = JOURNALMODE_QUERY,
                Some(z) => {
                    e_mode = JOURNALMODE_QUERY;
                    for m in 0..6 {
                        let name = journal_mode_name(m).expect("a mode");
                        if crate::util::strings::strnicmp(
                            Some(z),
                            Some(name.as_bytes()),
                            z.len() as i32,
                        ) == 0
                        {
                            e_mode = m;
                            break;
                        }
                    }
                    if e_mode == JOURNALMODE_OFF && p.db.flags & flags::DEFENSIVE != 0 {
                        e_mode = JOURNALMODE_QUERY;
                    }
                }
            }
            let (mut i_db, mut all) = (i_db, id2.n == 0);
            if e_mode == JOURNALMODE_QUERY && id2.n == 0 {
                i_db = 0;
                all = false;
            }
            for ii in (0..p.db.dbs.len()).rev() {
                if p.db.dbs[ii].has_bt() && (ii == i_db || all) {
                    let v = p.vdbe();
                    v.uses_btree(ii);
                    v.add_op3(op::JOURNAL_MODE, ii as i32, 1, e_mode);
                }
            }
            p.vdbe().add_op2(op::RESULT_ROW, 1, 1);
        }
        typ::JOURNAL_SIZE_LIMIT => {
            let mut i_limit: i64 = -2;
            if let Some(z) = zr {
                i_limit = dec_or_hex_to_i64(z).0;
                if i_limit < -1 {
                    i_limit = -1;
                }
            }
            let r = pager_journal_size_limit(&mut p.db.dbs[i_db], i_limit);
            return_single_int(p, r);
        }
        typ::AUTO_VACUUM => match zr {
            None => {
                let r = bt_auto_vacuum(&p.db.dbs[i_db]);
                return_single_int(p, i64::from(r));
            }
            Some(z) => {
                let e_auto = get_auto_vacuum(z);
                p.db.next_autovac = e_auto as i8;
                let ok = match p.db.dbs[i_db].bt.as_mut() {
                    Some(b) => b.set_auto_vacuum(e_auto as u8).is_ok(),
                    // (sqlite3BtreeSetAutoVacuum on a stand-in b-tree:
                    // SQLITE_READONLY once the page size is fixed and
                    // auto-vacuum would be turned on or off.)
                    None => {
                        let s = &mut p.db.dbs[i_db].stand_in;
                        if s.page_size_fixed && (s.auto_vacuum != 0) != (e_auto != 0) {
                            false
                        } else {
                            s.auto_vacuum = e_auto;
                            true
                        }
                    }
                };
                if ok && (e_auto == 1 || e_auto == 2) {
                    let v = p.vdbe();
                    let i_addr = v.current_addr();
                    v.add_op2(op::TRANSACTION, d, 1);
                    v.add_op3(
                        op::READ_COOKIE,
                        d,
                        1,
                        crate::btree::meta::LARGEST_ROOT_PAGE as i32,
                    );
                    v.add_op2(op::IF, 1, i_addr + 4);
                    v.add_op2(op::HALT, 0, i32::from(oe::ABORT));
                    v.add_op3(
                        op::SET_COOKIE,
                        d,
                        crate::btree::meta::INCR_VACUUM as i32,
                        e_auto - 1,
                    );
                    v.uses_btree(i_db);
                }
            }
        },
        typ::INCREMENTAL_VACUUM => {
            let mut i_limit = zr.and_then(get_int32).unwrap_or(0);
            if i_limit <= 0 {
                i_limit = 0x7fff_ffff;
            }
            super::delete::begin_write_operation(p, false, i_db);
            let v = p.vdbe();
            v.add_op2(op::INTEGER, i_limit, 1);
            let addr = v.add_op1(op::INCR_VACUUM, d);
            v.add_op1(op::RESULT_ROW, 1);
            v.add_op2(op::ADD_IMM, 1, -1);
            v.add_op2(op::IF_POS, 1, addr);
            v.jump_here(addr);
        }
        typ::CACHE_SIZE => match zr {
            None => {
                let c = p.db.dbs[i_db].cache_size;
                return_single_int(p, i64::from(c));
            }
            Some(z) => {
                let size = atoi(z);
                let db = &mut p.db.dbs[i_db];
                db.cache_size = size;
                if let Some(b) = db.bt.as_mut() {
                    b.set_cache_size(size);
                }
            }
        },
        typ::CACHE_SPILL => match zr {
            None => {
                let r = if p.db.flags & flags::CACHE_SPILL == 0 {
                    0
                } else {
                    bt_set_spill_size(&mut p.db.dbs[i_db], 0)
                };
                return_single_int(p, i64::from(r));
            }
            Some(z) => {
                let mut size = 1;
                if let Some(n) = get_int32(z) {
                    size = n;
                    bt_set_spill_size(&mut p.db.dbs[i_db], size);
                }
                if get_boolean(z, u8::from(size != 0)) {
                    p.db.flags |= flags::CACHE_SPILL;
                } else {
                    p.db.flags &= !flags::CACHE_SPILL;
                }
                set_all_pager_flags(p);
            }
        },
        typ::MMAP_SIZE => {
            if let Some(z) = zr {
                let mut sz = dec_or_hex_to_i64(z).0;
                if sz < 0 {
                    sz = 0; // sqlite3GlobalConfig.szMmap
                }
                if id2.n == 0 {
                    p.db.sz_mmap = sz;
                }
                for ii in (0..p.db.dbs.len()).rev() {
                    let db = &mut p.db.dbs[ii];
                    if db.has_bt() && (ii == i_db || id2.n == 0) {
                        match db.bt.as_mut() {
                            Some(b) => b.set_mmap_limit(sz),
                            None => {
                                if db.stand_in.mmap.0 == ErrorCode::OK.0 {
                                    db.stand_in.mmap.1 = sz.min(MAX_MMAP_SIZE);
                                }
                            }
                        }
                    }
                }
            }
            // sqlite3_file_control(SQLITE_FCNTL_MMAP_SIZE) with -1: the
            // current size, or SQLITE_NOTFOUND (an in-memory database).
            let (rc, sz) = match p.db.dbs[i_db].bt.as_mut() {
                Some(bt) => {
                    let mut op = crate::os::FileControl::MmapSize(-1);
                    match bt.pager_mut().file_control(&mut op) {
                        Ok(()) => match op {
                            crate::os::FileControl::MmapSize(v) => (ErrorCode::OK.0, v),
                            _ => (ErrorCode::OK.0, 0),
                        },
                        Err(e) => (e.0, 0),
                    }
                }
                None => p.db.dbs[i_db].stand_in.mmap,
            };
            if rc == ErrorCode::OK.0 {
                return_single_int(p, sz);
            } else if rc != ErrorCode::NOTFOUND.0 {
                p.n_err += 1;
                p.rc = ErrorCode(rc);
            }
        }
        typ::TEMP_STORE => match zr {
            None => {
                let t = p.db.temp_store;
                return_single_int(p, i64::from(t));
            }
            Some(z) => change_temp_storage(p, z),
        },
        typ::SYNCHRONOUS => match zr {
            None => {
                let s = i64::from(p.db.dbs[i_db].safety_level) - 1;
                return_single_int(p, s);
            }
            Some(z) => {
                if !p.db.auto_commit {
                    p.error_msg("Safety level may not be changed inside a transaction");
                } else if i_db != 1 {
                    let mut level = if z.first().is_some_and(u8::is_ascii_digit) {
                        atoi(z)
                    } else {
                        i32::from(get_safety_level(z, false, 1))
                    };
                    level = (level + 1) & SYNCHRONOUS_MASK;
                    if level == 0 {
                        level = 1;
                    }
                    p.db.dbs[i_db].safety_level = level as u8;
                    set_all_pager_flags(p);
                }
            }
        },
        typ::FLAG => match zr {
            None => {
                set_result_column_names(p, pragma);
                let r = p.db.flags & pragma.arg != 0;
                return_single_int(p, i64::from(r));
            }
            Some(z) => {
                let mut mask = pragma.arg;
                if !p.db.auto_commit {
                    mask &= !flags::FOREIGN_KEYS;
                }
                if get_boolean(z, 0) {
                    if mask & flags::WRITE_SCHEMA == 0 || p.db.flags & flags::DEFENSIVE == 0 {
                        p.db.flags |= mask;
                    }
                } else {
                    p.db.flags &= !mask;
                    if mask == flags::DEFER_FKS {
                        p.db.n_deferred_imm_cons = 0;
                        p.db.n_deferred_cons = 0;
                    }
                    if mask & flags::WRITE_SCHEMA != 0 && str_icmp(z, b"reset") == 0 {
                        p.db.reset_all_schemas();
                    }
                }
                p.vdbe().add_op0(op::EXPIRE);
                set_all_pager_flags(p);
            }
        },
        typ::TABLE_INFO => {
            if let Some(z) = zr {
                table_info(p, pragma, z, z_db.as_deref());
            }
        }
        typ::STATS => {
            p.n_mem = 5;
            p.code_verify_schema(i_db);
            let tabs: Vec<_> = p.db.dbs[i_db]
                .schema
                .tbl_hash
                .iter()
                .map(|(_, t)| t.clone())
                .collect();
            for t in &tabs {
                multi_load(
                    p,
                    1,
                    vec![
                        Ml::S(Some(preferred_table_name(&t.name).to_vec())),
                        Ml::S(None),
                        Ml::I(i32::from(t.sz_tab_row)),
                        Ml::I(i32::from(t.n_row_log_est)),
                        Ml::I(t.tab_flags as i32),
                    ],
                    false,
                );
                for x in &t.indexes {
                    multi_load(
                        p,
                        2,
                        vec![
                            Ml::S(Some(x.name.clone())),
                            Ml::I(i32::from(x.sz_idx_row)),
                            Ml::I(i32::from(x.ai_row_log_est[0])),
                            Ml::I(i32::from(x.has_stat1)),
                        ],
                        true,
                    );
                    p.vdbe().add_op2(op::RESULT_ROW, 1, 5);
                }
            }
        }
        typ::INDEX_INFO => {
            if let Some(z) = zr {
                index_info(p, pragma, z, z_db.as_deref());
            }
        }
        typ::INDEX_LIST => {
            if let Some(z) = zr {
                let found = find_table(p.db, z, z_db.as_deref()).cloned();
                if let Some(t) = found {
                    p.n_mem = 5;
                    p.code_verify_schema(t.i_db);
                    for (i, x) in t.indexes.iter().enumerate() {
                        let origin: &[u8] = match x.idx_type {
                            1 => b"u",
                            2 => b"pk",
                            _ => b"c",
                        };
                        multi_load(
                            p,
                            1,
                            vec![
                                Ml::I(i as i32),
                                Ml::S(Some(x.name.clone())),
                                Ml::I(i32::from(x.on_error != oe::NONE)),
                                Ml::S(Some(origin.to_vec())),
                                Ml::I(i32::from(x.part_idx_where.is_some())),
                            ],
                            false,
                        );
                    }
                }
            }
        }
        typ::PRAGMA_LIST => {
            let debug = p.explain_always;
            for pr in PRAGMAS.iter().filter(|pr| pragma_present(pr, debug)) {
                multi_load(p, 1, vec![Ml::S(Some(pr.name.as_bytes().to_vec()))], false);
            }
        }
        typ::FOREIGN_KEY_LIST => {
            if let Some(z) = zr {
                let found = find_table(p.db, z, z_db.as_deref()).cloned();
                if let Some(t) = found.filter(|t| t.is_ordinary() && !t.fkeys().is_empty()) {
                    p.n_mem = 8;
                    p.code_verify_schema(t.i_db);
                    // (C's list is newest first; the port keeps them oldest
                    // first.)
                    for (i, fk) in t.fkeys().iter().rev().enumerate() {
                        for (j, (i_from, z_col)) in fk.cols.iter().enumerate() {
                            multi_load(
                                p,
                                1,
                                vec![
                                    Ml::I(i as i32),
                                    Ml::I(j as i32),
                                    Ml::S(Some(fk.to.clone())),
                                    Ml::S(Some(t.cols[*i_from as usize].name.clone())),
                                    Ml::S(z_col.clone()),
                                    Ml::S(Some(action_name(fk.actions[1]).as_bytes().to_vec())),
                                    Ml::S(Some(action_name(fk.actions[0]).as_bytes().to_vec())),
                                    Ml::S(Some(b"NONE".to_vec())),
                                ],
                                false,
                            );
                        }
                    }
                }
            }
        }
        typ::CASE_SENSITIVE_LIKE => {
            if let Some(z) = zr {
                let on = get_boolean(z, 0);
                p.db.case_sensitive_like = on;
                p.db.register_like_functions(on);
            }
        }
        typ::ENCODING => match zr {
            None => {
                if super::prepare::read_schema(p) != ErrorCode::OK {
                    return;
                }
                let name: &[u8] = match p.db.enc as u8 {
                    2 => b"UTF-16le",
                    3 => b"UTF-16be",
                    _ => b"UTF-8",
                };
                return_single_text(p, Some(name));
            }
            Some(z) => {
                if p.db.m_db_flags & DBFLAG_ENCODING_FIXED == 0 {
                    const NAMES: [(&[u8], u8); 8] = [
                        (b"UTF8", 1),
                        (b"UTF-8", 1),
                        (b"UTF-16le", 2),
                        (b"UTF-16be", 3),
                        (b"UTF16le", 2),
                        (b"UTF16be", 3),
                        (b"UTF-16", 0),
                        (b"UTF16", 0),
                    ];
                    match NAMES.iter().find(|(n, _)| str_icmp(n, z) == 0) {
                        Some((_, e)) => {
                            // SQLITE_UTF16NATIVE is little-endian here.
                            let enc = if *e == 0 { 2 } else { *e };
                            p.db.dbs[0].schema.enc = enc;
                            p.db.set_text_encoding(enc);
                        }
                        None => {
                            p.error_msg(format!("unsupported encoding: {}", bstr(z)));
                        }
                    }
                }
            }
        },
        typ::HEADER_VALUE => {
            let i_cookie = pragma.arg as i32;
            p.vdbe().uses_btree(i_db);
            match zr {
                Some(z) if pragma.flags & flg::READ_ONLY == 0 => {
                    let defensive = p.db.flags & flags::DEFENSIVE != 0;
                    let v = p.vdbe();
                    v.add_op2(op::TRANSACTION, d, 1);
                    let a = v.add_op3(op::SET_COOKIE, d, i_cookie, atoi(z));
                    v.change_p5(1);
                    if i_cookie == crate::btree::meta::SCHEMA_VERSION as i32 && defensive {
                        v.change_opcode(a, op::NOOP);
                    }
                }
                _ => {
                    let v = p.vdbe();
                    v.add_op2(op::TRANSACTION, d, 0);
                    v.add_op3(op::READ_COOKIE, d, 1, i_cookie);
                    v.add_op2(op::RESULT_ROW, 1, 1);
                    v.reusable();
                }
            }
        }
        typ::WAL_CHECKPOINT => {
            let i_bt = if id2.z.is_some() { d } else { MAX_DB };
            let mut e_mode = 0; // SQLITE_CHECKPOINT_PASSIVE
            if let Some(z) = zr {
                for (name, m) in [
                    (&b"full"[..], 1),
                    (b"restart", 2),
                    (b"truncate", 3),
                    (b"noop", -1),
                ] {
                    if str_icmp(z, name) == 0 {
                        e_mode = m;
                        break;
                    }
                }
            }
            p.n_mem = 3;
            let v = p.vdbe();
            v.add_op3(op::CHECKPOINT, i_bt, e_mode, 1);
            v.add_op2(op::RESULT_ROW, 1, 3);
        }
        typ::WAL_AUTOCHECKPOINT => {
            if let Some(z) = zr {
                let n = atoi(z);
                p.db.wal_autocheckpoint(n);
            }
            let n = p.db.wal_autocheckpoint;
            return_single_int(p, i64::from(n));
        }
        typ::SHRINK_MEMORY => {
            // (sqlite3_db_release_memory: each pager lets go of the pages
            // it can.)
            for db in &mut p.db.dbs {
                if let Some(b) = db.bt.as_mut() {
                    b.pager_mut().shrink();
                }
            }
        }
        typ::SOFT_HEAP_LIMIT => {
            if let Some(z) = zr {
                let (n, st) = dec_or_hex_to_i64(z);
                if st == AtoiStatus::Ok {
                    crate::malloc::soft_heap_limit64(n);
                }
            }
            let n = crate::malloc::soft_heap_limit64(-1);
            return_single_int(p, n);
        }
        typ::HARD_HEAP_LIMIT => {
            if let Some(z) = zr {
                let (n, st) = dec_or_hex_to_i64(z);
                if st == AtoiStatus::Ok {
                    let prior = crate::malloc::hard_heap_limit64(-1);
                    if n > 0 && (prior == 0 || prior > n) {
                        crate::malloc::hard_heap_limit64(n);
                    }
                }
            }
            let n = crate::malloc::hard_heap_limit64(-1);
            return_single_int(p, n);
        }
        typ::THREADS => {
            if let Some(z) = zr {
                let (n, st) = dec_or_hex_to_i64(z);
                if st == AtoiStatus::Ok && n >= 0 {
                    p.db.set_limit(limit::WORKER_THREADS, (n & 0x7fff_ffff) as i32);
                }
            }
            let n = p.limit(limit::WORKER_THREADS);
            return_single_int(p, i64::from(n));
        }
        typ::ANALYSIS_LIMIT => {
            if let Some(z) = zr {
                let (n, st) = dec_or_hex_to_i64(z);
                if st == AtoiStatus::Ok && n >= 0 {
                    p.db.n_analysis_limit = (n & 0x7fff_ffff) as i32;
                }
            }
            let n = p.db.n_analysis_limit;
            return_single_int(p, i64::from(n));
        }
        typ::BUSY_TIMEOUT => {
            if let Some(n) = zr.and_then(get_int32) {
                p.db.set_busy_timeout(n);
            }
            let n = p.db.busy_timeout;
            return_single_int(p, i64::from(n));
        }
        typ::FOREIGN_KEY_CHECK => foreign_key_check(p, i_db, zr, z_db.as_deref()),
        typ::INTEGRITY_CHECK => {
            let quick = z_left[0].eq_ignore_ascii_case(&b'q');
            let i_db = if id2.z.is_none() { None } else { Some(i_db) };
            let mut mx_err = INTEGRITY_CHECK_ERROR_MAX;
            let mut obj_tab: Option<super::schema::Table> = None;
            if let Some(z) = zr {
                let raw = value.map(|t| p.text(t).to_vec()).unwrap_or_default();
                match get_int32(&raw) {
                    Some(n) => {
                        mx_err = if n <= 0 { INTEGRITY_CHECK_ERROR_MAX } else { n };
                    }
                    None => {
                        let zdb = i_db.map(|d| p.db.dbs[d].name.clone().into_bytes());
                        if let Some((d, name)) = locate_table(p, 0, z, zdb.as_deref()) {
                            obj_tab = p.db.located_table(d, &name).cloned();
                        }
                    }
                }
            }
            integrity_check(p, quick, i_db, mx_err, obj_tab.as_ref());
        }
        typ::DATABASE_LIST => {
            p.n_mem = 3;
            for i in 0..p.db.dbs.len() {
                let Some(bt) = p.db.dbs[i].bt.as_ref() else {
                    continue;
                };
                // (sqlite3BtreeGetFilename: "" for an in-memory database.)
                let file = if bt.pager().is_memdb() {
                    Vec::new()
                } else {
                    bt.pager().filename().path.clone()
                };
                let name = p.db.dbs[i].name.clone().into_bytes();
                multi_load(
                    p,
                    1,
                    vec![Ml::I(i as i32), Ml::S(Some(name)), Ml::S(Some(file))],
                    false,
                );
            }
        }
        typ::TABLE_LIST => table_list(p, z_db.as_deref(), zr),
        typ::COLLATION_LIST => {
            p.n_mem = 2;
            for (i, n) in p.db.collation_names().into_iter().enumerate() {
                multi_load(p, 1, vec![Ml::I(i as i32), Ml::S(Some(n))], false);
            }
        }
        typ::FUNCTION_LIST => function_list(p),
        typ::MODULE_LIST => {
            p.n_mem = 1;
            let names: Vec<Vec<u8>> = p.db.modules.iter().map(|(_, m)| m.name.clone()).collect();
            for n in names {
                multi_load(p, 1, vec![Ml::S(Some(n))], false);
            }
        }
        typ::COMPILE_OPTIONS => {
            if zr.is_none() {
                p.n_mem = 1;
                for o in super::func::compile_options() {
                    multi_load(p, 1, vec![Ml::S(Some(o.as_bytes().to_vec()))], false);
                }
            }
        }
        typ::TEMP_STORE_DIRECTORY => match zr {
            None => {
                let d = crate::os::temp_directory();
                return_single_text(p, d.as_deref());
            }
            Some(z) => {
                if !z.is_empty() {
                    let ok =
                        p.db.vfs
                            .access(z, crate::os::AccessCheck::ReadWrite)
                            .unwrap_or(false);
                    if !ok {
                        p.error_msg("not a writable directory");
                        return;
                    }
                }
                // (SQLITE_TEMP_STORE is 1.)
                if p.db.temp_store <= 1 {
                    invalidate_temp_storage(p);
                }
                crate::os::set_temp_directory((!z.is_empty()).then(|| z.to_vec()));
            }
        },
        typ::OPTIMIZE => optimize(p, i_db, z_db.is_some(), zr),
        _ => {
            p.not_yet("PRAGMA");
        }
    }
}

/// `changeTempStorage`.
fn change_temp_storage(p: &mut Parse, z: &[u8]) {
    let ts = get_temp_store(z);
    if p.db.temp_store == ts {
        return;
    }
    if !invalidate_temp_storage(p) {
        return;
    }
    p.db.temp_store = ts;
}

/// `invalidateTempStorage`: close the TEMP database (false, with an
/// error, inside a transaction).
fn invalidate_temp_storage(p: &mut Parse) -> bool {
    if p.db.dbs.get(1).is_some_and(Db::has_bt) {
        if !p.db.auto_commit
            || p.db.dbs[1]
                .bt
                .as_ref()
                .is_some_and(|b| b.txn_state() != crate::btree::trans::NONE)
        {
            p.error_msg("temporary storage cannot be changed from within a transaction");
            return false;
        }
        // (The TEMP database is closed and the schemas forgotten.)
        p.db.dbs[1].bt = None;
        p.db.dbs[1].bt_stand_in = false;
        p.db.reset_all_schemas();
    }
    true
}

/// PRAGMA table_list.
fn table_list(p: &mut Parse, z_db: Option<&[u8]>, zr: Option<&[u8]>) {
    p.n_mem = 6;
    code_verify_named_schema(p, z_db);
    for ii in 0..p.db.dbs.len() {
        if z_db.is_some_and(|z| str_icmp(z, p.db.dbs[ii].name.as_bytes()) != 0) {
            continue;
        }
        // The column counts of views: C prepares "SELECT*FROM" the first
        // table without columns, in a parse of its own (so errors do not
        // count), as many times as there are tables.  (A view that stays
        // without columns is met again each time, and those after it are
        // not reached.)
        let mut init_n_col = p.db.dbs[ii].schema.tbl_hash.iter().count();
        while init_n_col > 0 {
            init_n_col -= 1;
            let first = p.db.dbs[ii]
                .schema
                .tbl_hash
                .iter()
                .find(|(_, t)| t.cols.is_empty())
                .map(|(n, _)| n.to_vec());
            let Some(name) = first else { break };
            let saved = (p.n_err, p.rc, p.z_err_msg.take());
            let r = TabRef::Schema { i_db: ii, name };
            super::select_prep::view_get_column_names(p, &r);
            p.n_err = saved.0;
            p.rc = saved.1;
            p.z_err_msg = saved.2;
        }
        let rows: Vec<(Vec<u8>, &'static str, i32, bool, bool)> = p.db.dbs[ii]
            .schema
            .tbl_hash
            .iter()
            .filter(|(_, t)| zr.map_or(true, |z| str_icmp(z, &t.name) == 0))
            .map(|(_, t)| {
                let ty = if t.is_view() {
                    "view"
                } else if t.is_virtual() {
                    "virtual"
                } else if t.tab_flags & tf::SHADOW != 0 {
                    "shadow"
                } else {
                    "table"
                };
                (
                    preferred_table_name(&t.name).to_vec(),
                    ty,
                    t.cols.len() as i32,
                    t.tab_flags & tf::WITHOUT_ROWID != 0,
                    t.tab_flags & tf::STRICT != 0,
                )
            })
            .collect();
        let db_name = p.db.dbs[ii].name.clone().into_bytes();
        for (name, ty, n_col, wr, strict) in rows {
            multi_load(
                p,
                1,
                vec![
                    Ml::S(Some(db_name.clone())),
                    Ml::S(Some(name)),
                    Ml::S(Some(ty.as_bytes().to_vec())),
                    Ml::I(n_col),
                    Ml::I(i32::from(wr)),
                    Ml::I(i32::from(strict)),
                ],
                false,
            );
        }
    }
}

/// PRAGMA function_list: the built-in functions in the order of C's
/// registry, then the connection's own.
fn function_list(p: &mut Parse) {
    const DETERMINISTIC: u32 = 0x0000_0800;
    const DIRECTONLY: u32 = 0x0008_0000;
    const SUBTYPE: u32 = 0x0010_0000;
    const INNOCUOUS: u32 = 0x0020_0000;
    const INTERNAL: u32 = 0x0004_0000;
    let show_internal = p.db.m_db_flags & crate::connection::DBFLAG_INTERNAL_FUNC != 0;
    let mask = if show_internal {
        0xffff_ffff
    } else {
        DETERMINISTIC | DIRECTONLY | SUBTYPE | INNOCUOUS | INTERNAL
    };
    const ENC: [&str; 4] = ["", "utf8", "utf16le", "utf16be"];
    p.n_mem = 6;
    let mut rows: Vec<(String, i32, &str, &str, i32, u32)> = Vec::new();
    for &k in super::builtins::REGISTRY_ORDER {
        let b = &super::builtins::BUILTINS[usize::from(k)];
        if !b.has_func || (b.flags & INTERNAL != 0 && !show_internal) {
            continue;
        }
        let ty = if b.has_value {
            "w"
        } else if b.is_agg {
            "a"
        } else {
            "s"
        };
        rows.push((
            b.name.to_string(),
            1,
            ty,
            ENC[(b.flags & 3) as usize],
            i32::from(b.n_arg),
            (b.flags & mask) ^ INNOCUOUS,
        ));
    }
    // The connection's own in the order of C's db->aFunc: a hash of the
    // names, each made when its first function was (the list is newest
    // first), and in each name the newest first.
    let mut by_name: crate::hash::Hash<Vec<usize>> = crate::hash::Hash::new();
    for (i, uf) in p.db.funcs.iter().enumerate().rev() {
        let key = uf.def.name.as_bytes();
        match by_name.find_mut(key) {
            Some(v) => v.insert(0, i),
            None => {
                by_name.insert(key, vec![i]);
            }
        }
    }
    let order: Vec<usize> = by_name
        .iter()
        .flat_map(|(_, v)| v.iter().copied())
        .collect();
    for uf in order.into_iter().map(|i| &p.db.funcs[i]) {
        let d = &uf.def;
        if d.func_flags & INTERNAL != 0 && !show_internal {
            continue;
        }
        // (A deleted function keeps its place, with no implementation.)
        if matches!(d.imp, crate::vdbe::func::FuncImpl::None) {
            continue;
        }
        let ty = match &d.imp {
            crate::vdbe::func::FuncImpl::Aggregate(_) if uf.has_value => "w",
            crate::vdbe::func::FuncImpl::Aggregate(_) => "a",
            _ => "s",
        };
        rows.push((
            d.name.clone(),
            0,
            ty,
            ENC[(d.func_flags & 3) as usize],
            i32::from(d.n_arg),
            (d.func_flags & mask) ^ INNOCUOUS,
        ));
    }
    for (name, builtin, ty, enc, n_arg, flags) in rows {
        multi_load(
            p,
            1,
            vec![
                Ml::S(Some(name.into_bytes())),
                Ml::I(builtin),
                Ml::S(Some(ty.as_bytes().to_vec())),
                Ml::S(Some(enc.as_bytes().to_vec())),
                Ml::I(n_arg),
                Ml::I(flags as i32),
            ],
            false,
        );
    }
}

/// `SQLITE_DEFAULT_OPTIMIZE_LIMIT`
const DEFAULT_OPTIMIZE_LIMIT: i32 = 2000;

/// PRAGMA optimize: ANALYZE the tables whose statistics are missing or
/// may be out of date (or, with bit 0x01, list those ANALYZEs).
fn optimize(p: &mut Parse, i_db0: usize, has_db: bool, zr: Option<&[u8]>) {
    let op_mask: u32 = match zr {
        Some(z) => {
            let m = crate::util::num::atoi(z) as u32;
            if m & 0x02 == 0 {
                return;
            }
            m
        }
        None => 0xfffe,
    };
    let mut n_limit = if op_mask & 0x10 == 0
        || (p.db.n_analysis_limit > 0 && p.db.n_analysis_limit < DEFAULT_OPTIMIZE_LIMIT)
    {
        0
    } else {
        DEFAULT_OPTIMIZE_LIMIT
    };
    let i_tab_cur = p.n_tab;
    p.n_tab += 1;
    let i_db_last = if has_db { i_db0 } else { p.db.dbs.len() - 1 };
    let mut n_check = 0;
    let mut n_btree = 0;
    let mut i_db = i_db0;
    while i_db <= i_db_last {
        if i_db == 1 {
            i_db += 1;
            continue;
        }
        p.code_verify_schema(i_db);
        let tabs: Vec<Table> = p.db.dbs[i_db]
            .schema
            .tbl_hash
            .iter()
            .map(|(_, t)| t.clone())
            .collect();
        for t in tabs {
            if !t.is_ordinary()
                || crate::util::strings::strnicmp(Some(&t.name), Some(b"sqlite_"), 7) == 0
            {
                continue;
            }
            let mut sz_threshold = t.n_row_log_est;
            let n_index = t.indexes.len();
            if t.indexes.iter().any(|x| !x.has_stat1) {
                sz_threshold = -1;
            }
            if t.tab_flags & tf::MAYBE_REANALYZE != 0 || op_mask & 0x10000 != 0 {
                // Check for a change of size.
            } else if !t.indexes.is_empty() && sz_threshold < 0 {
                // Analyze: there are indexes without statistics.
            } else {
                continue;
            }
            n_check += 1;
            if n_check == 2 {
                super::delete::begin_write_operation(p, false, i_db);
            }
            n_btree += n_index + 1;
            p.open_table(i_tab_cur, i_db, &t, op::OPEN_READ);
            let jump = p.vdbe().current_addr() + 2 + (op_mask & 1) as i32;
            if sz_threshold >= 0 {
                const RANGE: i16 = 33;
                let lo = if sz_threshold >= RANGE {
                    sz_threshold - RANGE
                } else {
                    -1
                };
                p.vdbe().add_op4_int(
                    op::IF_SIZE_BETWEEN,
                    i_tab_cur,
                    jump,
                    i32::from(lo),
                    i32::from(sz_threshold + RANGE),
                );
            } else {
                p.vdbe().add_op2(op::REWIND, i_tab_cur, jump);
            }
            let sub = crate::printf::mprintf_internal(
                i64::MAX,
                b"ANALYZE \"%w\".\"%w\"",
                &[
                    crate::printf::Arg::from(p.db.dbs[i_db].name.as_str()),
                    crate::printf::Arg::from(&t.name[..]),
                ],
            )
            .unwrap_or_default();
            if op_mask & 0x01 != 0 {
                let r1 = p.get_temp_reg();
                let v = p.vdbe();
                v.add_op4(op::STRING8, 0, r1, 0, P4::Str(sub));
                v.add_op2(op::RESULT_ROW, r1, 1);
            } else {
                p.vdbe().add_op4(
                    op::SQL_EXEC,
                    if n_limit != 0 { 0x02 } else { 0 },
                    n_limit,
                    0,
                    P4::Str(sub),
                );
            }
        }
        i_db += 1;
    }
    p.vdbe().add_op0(op::EXPIRE);
    if n_limit > 0 && n_btree > 100 {
        n_limit = (100 * n_limit / n_btree as i32).max(100);
        let v = p.vdbe();
        let end = v.current_addr();
        for a in 0..end {
            if v.ops[a as usize].opcode == op::SQL_EXEC {
                v.ops[a as usize].p2 = n_limit;
            }
        }
    }
}

/// PRAGMA table_info and table_xinfo.
fn table_info(p: &mut Parse, pragma: &PragmaName, z: &[u8], z_db: Option<&[u8]>) {
    code_verify_named_schema(p, z_db);
    let saved = p.suppress_err;
    let found = locate_table(p, super::build::LOCATE_NOERR, z, z_db);
    p.suppress_err = saved;
    let Some((i_db, name)) = found else { return };
    p.n_mem = 7;
    let tref = super::ast::TabRef::Schema {
        i_db,
        name: name.clone(),
    };
    super::select_prep::view_get_column_names(p, &tref);
    let Some(t) = p.db.located_table(i_db, &name).cloned() else {
        return;
    };
    let pk = t.primary_key_index().map(|k| t.indexes[k].clone());
    let mut n_hidden = 0;
    for (i, c) in t.cols.iter().enumerate() {
        let mut is_hidden = 0;
        if c.col_flags & colflag::NOINSERT != 0 {
            if pragma.arg == 0 {
                n_hidden += 1;
                continue;
            }
            is_hidden = if c.col_flags & colflag::VIRTUAL != 0 {
                2
            } else if c.col_flags & colflag::STORED != 0 {
                3
            } else {
                1
            };
        }
        let k = if c.col_flags & colflag::PRIMKEY == 0 {
            0
        } else if let Some(pk) = &pk {
            let mut k = 1;
            while k <= t.cols.len() && pk.ai_column.get(k - 1).copied() != Some(i as i16) {
                k += 1;
            }
            k as i32
        } else {
            1
        };
        let dflt = if is_hidden >= 2 {
            None
        } else {
            t.column_expr(i).and_then(|e| e.token.clone())
        };
        let mut vals = vec![
            Ml::I(i as i32 - n_hidden),
            Ml::S(Some(c.name.clone())),
            Ml::S(Some(column_type(c, b"").to_vec())),
            Ml::I(i32::from(c.not_null != 0)),
            Ml::S(dflt),
            Ml::I(k),
        ];
        if pragma.arg != 0 {
            vals.push(Ml::I(is_hidden));
        }
        multi_load(p, 1, vals, false);
    }
}

/// PRAGMA index_info and index_xinfo.
fn index_info(p: &mut Parse, pragma: &PragmaName, z: &[u8], z_db: Option<&[u8]>) {
    let mut found = find_index(p.db, z, z_db).map(|(_, t, x)| (t.clone(), x.clone()));
    if found.is_none() {
        let saved = p.suppress_err;
        let loc = locate_table(p, super::build::LOCATE_NOERR, z, z_db);
        p.suppress_err = saved;
        if let Some((d, name)) = loc {
            if let Some(t) = p.db.located_table(d, &name) {
                if !t.has_rowid() {
                    if let Some(k) = t.primary_key_index() {
                        found = Some((t.clone(), t.indexes[k].clone()));
                    }
                }
            }
        }
    }
    let Some((t, x)) = found else { return };
    let mx = if pragma.arg != 0 {
        p.n_mem = 6;
        usize::from(x.n_column)
    } else {
        p.n_mem = 3;
        usize::from(x.n_key_col)
    };
    p.code_verify_schema(x.i_db);
    for i in 0..mx {
        let cnum = x.ai_column[i];
        let cname = (cnum >= 0).then(|| t.cols[cnum as usize].name.clone());
        multi_load(
            p,
            1,
            vec![Ml::I(i as i32), Ml::I(i32::from(cnum)), Ml::S(cname)],
            true,
        );
        if pragma.arg != 0 {
            multi_load(
                p,
                4,
                vec![
                    Ml::I(i32::from(x.sort_order[i])),
                    Ml::S(Some(x.coll[i].clone())),
                    Ml::I(i32::from(i < usize::from(x.n_key_col))),
                ],
                true,
            );
        }
        let n = p.n_mem;
        p.vdbe().add_op2(op::RESULT_ROW, 1, n);
    }
}

/// `sqlite3TouchRegister`
fn touch_register(p: &mut Parse, i_reg: i32) {
    if p.n_mem < i_reg {
        p.n_mem = i_reg;
    }
}

/// PRAGMA foreign_key_check: report each row of `[z_db.]z_right` (or of
/// every table of database `i_db`) whose foreign key has no parent row.
fn foreign_key_check(p: &mut Parse, i_db: usize, z_right: Option<&[u8]>, z_db: Option<&[u8]>) {
    use super::schema::Table;
    let reg_result = p.n_mem + 1;
    p.n_mem += 4;
    p.n_mem += 1;
    let reg_row = p.n_mem;
    let mut z_db: Option<Vec<u8>> = z_db.map(<[u8]>::to_vec);
    let tables: Vec<Option<Table>> = match z_right {
        Some(z) => {
            let found = locate_table(p, 0, z, z_db.as_deref());
            vec![found.and_then(|(d, n)| p.db.dbs[d].schema.tbl_hash.find(&n).cloned())]
        }
        None => p.db.dbs[i_db]
            .schema
            .tbl_hash
            .iter()
            .map(|(_, t)| Some(t.clone()))
            .collect(),
    };
    for t in tables {
        let Some(tab) = t else { continue };
        if !tab.is_ordinary() || tab.fkeys().is_empty() {
            continue;
        }
        let t_db = tab.i_db;
        z_db = Some(p.db.dbs[t_db].name.clone().into_bytes());
        p.code_verify_schema(t_db);
        p.table_lock(t_db, tab.tnum, false, &tab.name);
        touch_register(p, tab.cols.len() as i32 + reg_row);
        p.open_table(0, t_db, &tab, op::OPEN_READ);
        p.vdbe()
            .add_op4(op::STRING8, 0, reg_result, 0, P4::Str(tab.name.clone()));
        // (C's list of foreign keys is newest first.)
        let fks: Vec<_> = tab.fkeys().iter().rev().cloned().collect();
        let mut failed = false;
        let mut i = 1;
        for fk in &fks {
            let parent = find_table(p.db, &fk.to, z_db.as_deref()).cloned();
            if let Some(parent) = parent {
                p.table_lock(t_db, parent.tnum, false, &parent.name);
                match super::fkey::locate_index(p, &parent, fk, false) {
                    Ok((None, _)) => p.open_table(i, t_db, &parent, op::OPEN_READ),
                    Ok((Some(k), _)) => {
                        let ix = parent.indexes[k].clone();
                        p.vdbe()
                            .add_op3(op::OPEN_READ, i, ix.tnum as i32, t_db as i32);
                        p.set_p4_key_info(&ix);
                    }
                    Err(()) => {
                        failed = true;
                        break;
                    }
                }
            }
            i += 1;
        }
        if failed {
            break;
        }
        if p.n_tab < i {
            p.n_tab = i;
        }
        let addr_top = p.vdbe().add_op1(op::REWIND, 0);
        for (i, fk) in (1..).zip(fks.iter()) {
            let parent = find_table(p.db, &fk.to, z_db.as_deref()).cloned();
            let mut idx = None;
            let mut ai_cols: Option<Vec<i32>> = None;
            if let Some(parent) = &parent {
                if let Ok((k, cols)) = super::fkey::locate_index(p, parent, fk, true) {
                    idx = k.map(|k| parent.indexes[k].clone());
                    ai_cols = cols;
                }
            }
            let addr_ok = p.make_label();
            let n_col = fk.cols.len() as i32;
            touch_register(p, reg_row + n_col);
            for j in 0..fk.cols.len() {
                let i_col = ai_cols.as_ref().map_or(fk.cols[j].0, |a| a[j]);
                super::exprcode::code_get_column_of_table(p, &tab, 0, i_col, reg_row + j as i32);
                p.vdbe().add_op2(op::IS_NULL, reg_row + j as i32, addr_ok);
            }
            if let (Some(ix), Some(parent)) = (&idx, &parent) {
                let aff = super::where_::index_affinity_str(parent, ix);
                p.vdbe().add_op4(
                    op::AFFINITY,
                    reg_row,
                    n_col,
                    0,
                    P4::str_n(Some(&aff), n_col),
                );
                p.vdbe().add_op4_int(op::FOUND, i, addr_ok, reg_row, n_col);
            } else if parent.is_some() {
                let jmp = p.current_addr() + 2;
                p.vdbe().add_op3(op::SEEK_ROWID, i, jmp, reg_row);
                p.vdbe().add_op2(op::GOTO, 0, addr_ok);
            }
            if tab.has_rowid() {
                p.vdbe().add_op2(op::ROWID, 0, reg_result + 1);
            } else {
                p.vdbe().add_op2(op::NULL, 0, reg_result + 1);
            }
            multi_load(
                p,
                reg_result + 2,
                vec![Ml::S(Some(fk.to.clone())), Ml::I(i - 1)],
                true,
            );
            p.vdbe().add_op2(op::RESULT_ROW, reg_result, 4);
            p.resolve_label(addr_ok);
        }
        let v = p.vdbe();
        v.add_op2(op::NEXT, 0, addr_top + 1);
        v.jump_here(addr_top);
    }
}

/// `integrityCheckResultRow`: report the message in register 3, and stop
/// when no more errors may be reported.  The address of the `OP_IfPos`.
fn integrity_check_result_row(p: &mut Parse) -> i32 {
    let v = p.vdbe();
    v.add_op2(op::RESULT_ROW, 3, 1);
    let here = v.current_addr();
    let addr = v.add_op3(op::IF_POS, 1, here + 2, 1);
    v.add_op0(op::HALT);
    addr
}

/// `sqlite3VdbeLoadString`
fn load_string(p: &mut Parse, reg: i32, z: &[u8]) -> i32 {
    p.vdbe()
        .add_op4(op::STRING8, 0, reg, 0, P4::Str(z.to_vec()))
}

/// PRAGMA integrity_check and quick_check (`quick`): of database `i_db`,
/// or every database; of table `obj_tab` only, if given; at most `mx_err`
/// errors.
#[allow(clippy::too_many_lines)]
fn integrity_check(
    p: &mut Parse,
    quick: bool,
    i_db: Option<usize>,
    mx_err: i32,
    obj_tab: Option<&super::schema::Table>,
) {
    use super::schema::{coltype, Table};
    use crate::vdbe::mem::aff;
    p.n_mem = 6;
    p.vdbe().add_op2(op::INTEGER, mx_err - 1, 1);
    let skip = |t: &Table| match obj_tab {
        Some(o) => !(o.i_db == t.i_db && o.name == t.name),
        None => t.tab_flags & super::schema::tf::IMPOSTER != 0,
    };
    for i in 0..p.db.dbs.len() {
        if i_db.is_some_and(|d| d != i) {
            continue;
        }
        p.code_verify_schema(i);
        p.ok_const_factor = false;
        let tabs: Vec<Table> = p.db.dbs[i]
            .schema
            .tbl_hash
            .iter()
            .map(|(_, t)| t.clone())
            .filter(|t| !skip(t))
            .collect();
        let mut roots: Vec<u32> = Vec::new();
        if obj_tab.is_some() {
            roots.push(0);
        }
        for t in &tabs {
            if t.has_rowid() {
                roots.push(t.tnum);
            }
            for x in &t.indexes {
                roots.push(x.tnum);
            }
        }
        let cnt = roots.len() as i32;
        if cnt == i32::from(obj_tab.is_some()) {
            continue;
        }
        touch_register(p, 8 + cnt);
        p.vdbe().add_op3(op::NULL, 0, 8, 8 + cnt);
        p.clear_temp_reg_cache();
        let v = p.vdbe();
        v.add_op4(op::INTEGRITY_CK, 1, cnt, 8, P4::IntArray(roots));
        v.change_p5(i as u16);
        let addr = v.add_op1(op::IS_NULL, 2);
        let msg = format!("*** in database {} ***\n", p.db.dbs[i].name);
        let v = p.vdbe();
        v.add_op4(op::STRING8, 0, 3, 0, P4::Str(msg.into_bytes()));
        v.add_op3(op::CONCAT, 2, 3, 3);
        integrity_check_result_row(p);
        p.vdbe().jump_here(addr);
        // The number of entries of each index.
        let mut cnt = i32::from(obj_tab.is_some());
        load_string(p, 2, b"wrong # of entries in index ");
        for t in &tabs {
            let i_tab = if t.has_rowid() {
                cnt += 1;
                cnt - 1
            } else {
                cnt + t
                    .indexes
                    .iter()
                    .position(|x| x.is_primary_key())
                    .unwrap_or(0) as i32
            };
            for x in &t.indexes {
                if x.part_idx_where.is_none() {
                    let addr = p.vdbe().add_op3(op::EQ, 8 + cnt, 0, 8 + i_tab);
                    load_string(p, 4, &x.name);
                    p.vdbe().add_op3(op::CONCAT, 4, 2, 3);
                    integrity_check_result_row(p);
                    p.vdbe().jump_here(addr);
                }
                cnt += 1;
            }
        }
        // The rows and index entries of each table.
        for t in &tabs {
            if !t.is_ordinary() {
                continue;
            }
            let (pk, r2) = if quick || t.has_rowid() {
                (None, 0)
            } else {
                let pk = t.indexes[t.primary_key_index().expect("a primary key")].clone();
                let n = i32::from(pk.n_key_col);
                let r2 = p.get_temp_range(n);
                p.vdbe().add_op3(op::NULL, 1, r2, r2 + n - 1);
                (Some(pk), r2)
            };
            let (_, i_data_cur, i_idx_cur) =
                super::delete::open_table_and_indices(p, t, op::OPEN_READ, 0, 1, None);
            p.vdbe().add_op2(op::INTEGER, 0, 7);
            for j in 0..t.indexes.len() {
                p.vdbe().add_op2(op::INTEGER, 0, 8 + j as i32);
            }
            p.vdbe().add_op2(op::REWIND, i_data_cur, 0);
            let loop_top = p.vdbe().add_op2(op::ADD_IMM, 7, 1);
            let mx_col = if t.has_rowid() {
                let mut m = -1;
                for c in &t.cols {
                    if c.col_flags & colflag::VIRTUAL == 0 {
                        m += 1;
                    }
                }
                if m == i32::from(t.i_pkey) {
                    m -= 1;
                }
                m
            } else {
                let k = t.primary_key_index().expect("a primary key");
                i32::from(t.indexes[k].n_column) - 1
            };
            if mx_col >= 0 {
                let v = p.vdbe();
                v.add_op3(op::COLUMN, i_data_cur, mx_col, 3);
                v.typeof_column(3);
            }
            if !quick {
                if let Some(pk) = &pk {
                    let n = i32::from(pk.n_key_col);
                    let a1 = p.vdbe().add_op4_int(op::IDX_GT, i_data_cur, 0, r2, n);
                    p.vdbe().add_op1(op::IS_NULL, r2);
                    let msg = format!("row not in PRIMARY KEY order for {}", bstr(&t.name));
                    p.vdbe()
                        .add_op4(op::STRING8, 0, 3, 0, P4::Str(msg.into_bytes()));
                    integrity_check_result_row(p);
                    p.vdbe().jump_here(a1);
                    p.vdbe().jump_here(a1 + 1);
                    for j in 0..usize::from(pk.n_key_col) {
                        super::wherecode::load_index_column(p, t, pk, i_data_cur, j, r2 + j as i32);
                    }
                }
            }
            let strict = t.tab_flags & super::schema::tf::STRICT != 0;
            for (j, c) in t.cols.iter().enumerate() {
                if j as i16 == t.i_pkey {
                    continue;
                }
                let do_type_check = if strict {
                    c.e_ctype > coltype::ANY
                } else {
                    c.affinity > aff::BLOB
                };
                if c.not_null == 0 && !do_type_check {
                    continue;
                }
                let mut p4 = 5; // SQLITE_NULL
                let (p1, p3);
                if c.col_flags & colflag::VIRTUAL != 0 {
                    super::exprcode::code_get_column_of_table(p, t, i_data_cur, j as i32, 3);
                    p1 = -1;
                    p3 = 3;
                } else {
                    if c.i_dflt != 0 {
                        if let Some(e) = super::auth::column_expr_auth(p, t, j) {
                            if let Some(m) =
                                super::exprcode::value_from_expr(&e, p.db.enc, c.affinity)
                            {
                                p4 = m.value_type();
                            }
                        }
                    }
                    p1 = i_data_cur;
                    p3 = if t.has_rowid() {
                        i32::from(t.column_to_storage(j as i16))
                    } else {
                        let k = t.primary_key_index().expect("a primary key");
                        super::schema::table_column_to_index(&t.indexes[k], j as i16)
                            .map_or(-1, |x| x as i32)
                    };
                }
                let label_error = p.make_label();
                let label_ok = p.make_label();
                if c.not_null != 0 {
                    let jmp2 = p.vdbe().add_op4_int(op::IS_TYPE, p1, label_ok, p3, p4);
                    let jmp3 = if p1 < 0 {
                        p.vdbe().change_p5(0x0f);
                        jmp2
                    } else {
                        p.vdbe().change_p5(0x0d);
                        p.vdbe().add_op3(op::COLUMN, p1, p3, 3);
                        super::exprcode::column_default(p, t, j, 3);
                        p.vdbe().add_op2(op::NOT_NULL, 3, label_ok)
                    };
                    let msg = format!("NULL value in {}.{}", bstr(&t.name), bstr(&c.name));
                    p.vdbe()
                        .add_op4(op::STRING8, 0, 3, 0, P4::Str(msg.into_bytes()));
                    if do_type_check {
                        let v = p.vdbe();
                        v.add_op2(op::GOTO, 0, label_error);
                        v.jump_here(jmp2);
                        v.jump_here(jmp3);
                    }
                }
                if strict && do_type_check {
                    const MASK: [u16; 6] = [0x1f, 0x18, 0x11, 0x11, 0x13, 0x14];
                    p.vdbe().add_op4_int(op::IS_TYPE, p1, label_ok, p3, p4);
                    p.vdbe().change_p5(MASK[usize::from(c.e_ctype) - 1]);
                    let msg = format!(
                        "non-{} value in {}.{}",
                        bstr(super::schema::STD_TYPE[usize::from(c.e_ctype) - 1]),
                        bstr(&t.name),
                        bstr(&c.name)
                    );
                    p.vdbe()
                        .add_op4(op::STRING8, 0, 3, 0, P4::Str(msg.into_bytes()));
                } else if !strict && c.affinity == aff::TEXT {
                    p.vdbe().add_op4_int(op::IS_TYPE, p1, label_ok, p3, p4);
                    p.vdbe().change_p5(0x1c);
                    let msg = format!("NUMERIC value in {}.{}", bstr(&t.name), bstr(&c.name));
                    p.vdbe()
                        .add_op4(op::STRING8, 0, 3, 0, P4::Str(msg.into_bytes()));
                } else if !strict && c.affinity >= aff::NUMERIC {
                    p.vdbe().add_op4_int(op::IS_TYPE, p1, label_ok, p3, p4);
                    p.vdbe().change_p5(0x1b);
                    if p1 >= 0 {
                        super::exprcode::code_get_column_of_table(p, t, i_data_cur, j as i32, 3);
                    }
                    p.vdbe()
                        .add_op4(op::AFFINITY, 3, 1, 0, P4::Str(b"C".to_vec()));
                    p.vdbe().add_op4_int(op::IS_TYPE, -1, label_ok, 3, p4);
                    p.vdbe().change_p5(0x1c);
                    let msg = format!("TEXT value in {}.{}", bstr(&t.name), bstr(&c.name));
                    p.vdbe()
                        .add_op4(op::STRING8, 0, 3, 0, P4::Str(msg.into_bytes()));
                }
                p.resolve_label(label_error);
                integrity_check_result_row(p);
                p.resolve_label(label_ok);
            }
            if t.check.is_some() && p.db.flags & flags::IGNORE_CHECKS == 0 {
                let mut chk =
                    super::expr::list_dup_flags(t.check.as_deref().expect("CHECK"), false);
                let addr_ck_fault = p.make_label();
                let addr_ck_ok = p.make_label();
                p.i_self_tab = i_data_cur + 1;
                for it in &mut chk.a {
                    if let Some(e) = it.expr.as_deref_mut() {
                        super::exprcode::owner_to_schema(e, t);
                    }
                }
                p.owner_tabs.push(t.clone());
                for k in (1..chk.a.len()).rev() {
                    if let Some(e) = chk.a[k].expr.as_deref_mut() {
                        super::exprcode::if_false(p, e, addr_ck_fault, 0);
                    }
                }
                if let Some(e) = chk.a[0].expr.as_deref_mut() {
                    super::exprcode::if_true(p, e, addr_ck_ok, super::codegen::JUMPIFNULL);
                }
                p.owner_tabs.pop();
                p.resolve_label(addr_ck_fault);
                p.i_self_tab = 0;
                let msg = format!("CHECK constraint failed in {}", bstr(&t.name));
                p.vdbe()
                    .add_op4(op::STRING8, 0, 3, 0, P4::Str(msg.into_bytes()));
                integrity_check_result_row(p);
                p.resolve_label(addr_ck_ok);
            }
            if !quick {
                let mut prior: Option<super::schema::Index> = None;
                let mut r1 = -1;
                for (j, x) in t.indexes.iter().enumerate() {
                    if pk.as_ref().is_some_and(|k| k.name == x.name) {
                        continue;
                    }
                    let ck_uniq = p.make_label();
                    let (rb, jmp3) = super::delete::generate_index_key(
                        p,
                        t,
                        x,
                        i_data_cur,
                        0,
                        false,
                        true,
                        prior.as_ref(),
                        r1,
                    );
                    r1 = rb;
                    prior = Some(x.clone());
                    let jcur = i_idx_cur + j as i32;
                    p.vdbe().add_op2(op::ADD_IMM, 8 + j as i32, 1);
                    p.vdbe()
                        .add_op4_int(op::FOUND, jcur, ck_uniq, r1, i32::from(x.n_column));
                    let jmp2 = p.vdbe().add_op3(op::I_FIND_KEY, jcur, ck_uniq, r1);
                    p.vdbe().change_p4(-1, super::insert::p4_index(x, t));
                    let msg = format!(
                        "index {} stores an imprecise floating-point value for row ",
                        bstr(&x.name)
                    );
                    p.vdbe()
                        .add_op4(op::STRING8, 0, 3, 0, P4::Str(msg.into_bytes()));
                    p.vdbe().add_op3(op::CONCAT, 7, 3, 3);
                    integrity_check_result_row(p);
                    p.vdbe().add_op2(op::GOTO, 0, ck_uniq);
                    p.vdbe().jump_here(jmp2);
                    load_string(p, 3, b"row ");
                    p.vdbe().add_op3(op::CONCAT, 7, 3, 3);
                    load_string(p, 4, b" missing from index ");
                    p.vdbe().add_op3(op::CONCAT, 4, 3, 3);
                    let jmp5 = load_string(p, 4, &x.name);
                    p.vdbe().add_op3(op::CONCAT, 4, 3, 3);
                    let jmp4 = integrity_check_result_row(p);
                    p.resolve_label(ck_uniq);
                    if t.has_rowid() {
                        p.vdbe().add_op2(op::IDX_ROWID, jcur, 3);
                        let jmp7 = p
                            .vdbe()
                            .add_op3(op::EQ, 3, 0, r1 + i32::from(x.n_column) - 1);
                        load_string(p, 3, b"rowid not at end-of-record for row ");
                        p.vdbe().add_op3(op::CONCAT, 7, 3, 3);
                        load_string(p, 4, b" of index ");
                        p.vdbe().add_op2(op::GOTO, 0, jmp5 - 1);
                        p.vdbe().jump_here(jmp7);
                    }
                    let mut label6 = 0;
                    for kk in 0..usize::from(x.n_key_col) {
                        // (C compares with the pointer sqlite3StrBINARY: a
                        // collation named in the schema, even BINARY, is
                        // checked.)
                        if x.coll_dflt.get(kk).copied().unwrap_or(true) {
                            continue;
                        }
                        if label6 == 0 {
                            label6 = p.make_label();
                        }
                        p.vdbe().add_op3(op::COLUMN, jcur, kk as i32, 3);
                        p.vdbe().add_op3(op::NE, 3, label6, r1 + kk as i32);
                    }
                    if label6 != 0 {
                        let jmp6 = p.vdbe().add_op0(op::GOTO);
                        p.resolve_label(label6);
                        load_string(p, 3, b"row ");
                        p.vdbe().add_op3(op::CONCAT, 7, 3, 3);
                        load_string(p, 4, b" values differ from index ");
                        p.vdbe().add_op2(op::GOTO, 0, jmp5 - 1);
                        p.vdbe().jump_here(jmp6);
                    }
                    if x.on_error != oe::NONE {
                        let uniq_ok = p.make_label();
                        for kk in 0..usize::from(x.n_key_col) {
                            let i_col = x.ai_column[kk];
                            if i_col >= 0 && t.cols[i_col as usize].not_null != 0 {
                                continue;
                            }
                            p.vdbe().add_op2(op::IS_NULL, r1 + kk as i32, uniq_ok);
                        }
                        let jmp6 = p.vdbe().add_op1(op::NEXT, jcur);
                        p.vdbe().add_op2(op::GOTO, 0, uniq_ok);
                        p.vdbe().jump_here(jmp6);
                        p.vdbe()
                            .add_op4_int(op::IDX_GT, jcur, uniq_ok, r1, i32::from(x.n_key_col));
                        load_string(p, 3, b"non-unique entry in index ");
                        p.vdbe().add_op2(op::GOTO, 0, jmp5);
                        p.resolve_label(uniq_ok);
                    }
                    p.vdbe().jump_here(jmp4);
                    super::delete::resolve_part_idx_label(p, jmp3);
                }
            }
            let v = p.vdbe();
            v.add_op2(op::NEXT, i_data_cur, loop_top);
            v.jump_here(loop_top - 1);
            if let Some(pk) = &pk {
                p.release_temp_range(r2, i32::from(pk.n_key_col));
            }
        }
        // The xIntegrity of each virtual table.
        for t in &tabs {
            if !t.is_virtual() {
                continue;
            }
            if t.cols.is_empty() {
                let z_mod = match &t.kind {
                    super::schema::TableKind::Virtual { args } => {
                        args.first().cloned().unwrap_or_default()
                    }
                    _ => Vec::new(),
                };
                if p.db.modules.find(&z_mod).is_none() {
                    continue;
                }
            }
            let tref = super::ast::TabRef::Schema {
                i_db: i,
                name: t.name.clone(),
            };
            super::select_prep::view_get_column_names(p, &tref);
            let Some(vt) = p.db.dbs[i].schema.vtabs.find(&t.name).cloned() else {
                continue;
            };
            if !vt.lock().is_ok_and(|x| x.has_integrity()) {
                continue;
            }
            let v = p.vdbe();
            v.add_op3(op::V_CHECK, i as i32, 3, i32::from(quick));
            v.append_p4(P4::Table(std::sync::Arc::new(
                crate::vdbe::program::SchemaObject {
                    name: String::from_utf8_lossy(&t.name).into_owned(),
                    has_rowid: t.has_rowid(),
                    cols: Vec::new(),
                    ..Default::default()
                },
            )));
            let a1 = p.vdbe().add_op1(op::IS_NULL, 3);
            integrity_check_result_row(p);
            p.vdbe().jump_here(a1);
        }
    }
    let v = p.vdbe();
    let a = v.current_addr();
    v.add_op2(op::ADD_IMM, 1, 1 - mx_err);
    v.add_op2(op::IF_NOT_ZERO, 1, a + 4);
    v.add_op4(op::STRING8, 0, 3, 0, P4::Str(b"ok".to_vec()));
    v.add_op2(op::RESULT_ROW, 3, 1);
    v.add_op0(op::HALT);
    v.add_op4(
        op::STRING8,
        0,
        3,
        0,
        P4::Str(ErrorCode::CORRUPT.errstr().as_bytes().to_vec()),
    );
    v.add_op2(op::GOTO, 0, a + 3);
    let here = v.current_addr();
    v.change_p3(0, here - 2);
}
