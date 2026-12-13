//! CREATE TABLE, CREATE INDEX and CREATE VIEW made into schema objects
//! (`build.c`), and the lookups of tables, indexes and databases.
//!
//! So far these run while a schema is read (`db->init.busy`): they build
//! the objects and link them into the schema.  What C does besides when a
//! CREATE statement runs (code to write `sqlite_schema`, make b-trees and
//! fill indexes; authorization) comes with the code generator; those
//! branches are marked.

use crate::btree::{meta, BLOBKEY, INTKEY};
use crate::connection::{
    flags, limit, Connection, DBFLAG_PREFER_BUILTIN, DBFLAG_SCHEMA_CHANGE, DBFLAG_SCHEMA_KNOWN_OK,
    DBFLAG_VACUUM,
};
use crate::error::ErrorCode;
use crate::printf::{mprintf_internal, Arg};
use crate::util::bstr::bstr;
use crate::util::ctype::is_space;
use crate::util::logest::log_est;
use crate::util::strings::{dequote, dequote_token, str_icmp, strnicmp};
use crate::vdbe::exec::{OPFLAG_APPEND, OPFLAG_BULKCSR, OPFLAG_P2ISREG, OPFLAG_USESEEKRESULT};
use crate::vdbe::mem::aff;
use crate::vdbe::opcodes::op;
use crate::vdbe::program::P4;

use super::ast::*;
use super::attach::DbFixer;
use super::expr::{
    check_length, expr_alloc, expr_dup_flags, is_constant_or_function, list_append, list_dup_flags,
    p_expr, select_dup, set_name, set_sort_order, span_dup, PExpr,
};
use super::parse::Parse;
use super::resolve::{ncf, resolve_self_reference};
use super::schema::*;
use super::select::name_from_token;
use super::tk;
use super::walker::{walk_expr_list, Walker, Wrc};

/// The name of the schema table of database `i_db` (`SCHEMA_TABLE`).
pub fn schema_table(i_db: usize) -> &'static [u8] {
    if i_db == 1 {
        b"sqlite_temp_master"
    } else {
        b"sqlite_master"
    }
}

/// `sqlite3FindDbName`
pub fn find_db_name(db: &Connection, name: &[u8]) -> Option<usize> {
    for i in (0..db.dbs.len()).rev() {
        if str_icmp(db.dbs[i].name.as_bytes(), name) == 0 {
            return Some(i);
        }
        if i == 0 && str_icmp(b"main", name) == 0 {
            return Some(0);
        }
    }
    None
}

/// The key under which [`find_table`] finds `name` in database `i`, with
/// C's aliases for the schema tables.
fn table_in<'d>(db: &'d Connection, i: usize, name: &[u8], aliases: bool) -> Option<&'d Table> {
    let h = &db.dbs.get(i)?.schema.tbl_hash;
    if let Some(t) = h.find(name) {
        return Some(t);
    }
    if !aliases || !is_sqlite_name(name) {
        return None;
    }
    let rest = &name[7..];
    if i == 1 {
        if str_icmp(rest, b"temp_schema") == 0
            || str_icmp(rest, b"schema") == 0
            || str_icmp(rest, b"master") == 0
        {
            return h.find(b"sqlite_temp_master");
        }
    } else if str_icmp(rest, b"schema") == 0 {
        return h.find(b"sqlite_master");
    }
    None
}

/// `sqlite3FindTable`: the table `name` in database `z_db` (any database,
/// TEMP first, when `None`).
pub fn find_table<'d>(db: &'d Connection, name: &[u8], z_db: Option<&[u8]>) -> Option<&'d Table> {
    find_table_db(db, name, z_db).map(|(_, t)| t)
}

/// [`find_table`], with the database it is in.
pub fn find_table_db<'d>(
    db: &'d Connection,
    name: &[u8],
    z_db: Option<&[u8]>,
) -> Option<(usize, &'d Table)> {
    match z_db {
        Some(d) => {
            let i = match db
                .dbs
                .iter()
                .position(|x| str_icmp(d, x.name.as_bytes()) == 0)
            {
                Some(i) => i,
                None if str_icmp(d, b"main") == 0 => 0,
                None => return None,
            };
            table_in(db, i, name, true).map(|t| (i, t))
        }
        None => {
            if let Some(t) = table_in(db, 1, name, false) {
                return Some((1, t));
            }
            if let Some(t) = table_in(db, 0, name, false) {
                return Some((0, t));
            }
            for i in 2..db.dbs.len() {
                if let Some(t) = table_in(db, i, name, false) {
                    return Some((i, t));
                }
            }
            if is_sqlite_name(name) {
                let rest = &name[7..];
                if str_icmp(rest, b"schema") == 0 {
                    return table_in(db, 0, b"sqlite_master", false).map(|t| (0, t));
                }
                if str_icmp(rest, b"temp_schema") == 0 {
                    return table_in(db, 1, b"sqlite_temp_master", false).map(|t| (1, t));
                }
            }
            None
        }
    }
}

/// `sqlite3FindIndex`: the index `name` (TEMP before main) and its
/// database.
pub fn find_index<'d>(
    db: &'d Connection,
    name: &[u8],
    z_db: Option<&[u8]>,
) -> Option<(usize, &'d Table, &'d Index)> {
    for i in 0..db.dbs.len() {
        let j = if i < 2 { i ^ 1 } else { i };
        if let Some(d) = z_db {
            if !db_is_named(db, j, d) {
                continue;
            }
        }
        if let Some((t, x)) = db.dbs[j].schema.find_index(name) {
            return Some((j, t, x));
        }
    }
    None
}

/// `sqlite3DbIsNamed`
fn db_is_named(db: &Connection, i: usize, name: &[u8]) -> bool {
    str_icmp(db.dbs[i].name.as_bytes(), name) == 0 || (i == 0 && str_icmp(b"main", name) == 0)
}

/// `sqlite3TwoPartName`: the database of `name1[.name2]`, and the
/// unqualified name.
pub fn two_part_name(p: &mut Parse, n1: &Token, n2: &Token) -> Option<(usize, Token)> {
    if n2.n > 0 {
        if p.init_busy() {
            p.error_msg("corrupt database");
            return None;
        }
        let name = name_from_token(p, Some(n1)).unwrap_or_default();
        match find_db_name(p.db, &name) {
            Some(i) => Some((i, *n2)),
            None => {
                let t = bstr(p.text(n1));
                p.error_msg(format!("unknown database {t}"));
                None
            }
        }
    } else {
        Some((p.db.init.i_db, *n1))
    }
}

/// `sqlite3WritableSchema`
pub fn writable_schema(db: &Connection) -> bool {
    db.flags & (flags::WRITE_SCHEMA | flags::DEFENSIVE) == flags::WRITE_SCHEMA
}

/// `sqlite3CheckObjectName`: while a schema is read, the object must be
/// the one its row says; otherwise its name may not start with
/// "sqlite_".  True on error.
pub fn check_object_name(p: &mut Parse, name: &[u8], z_type: &[u8], tbl: &[u8]) -> bool {
    if writable_schema(p.db) || p.db.init.imposter_table != 0 {
        return false;
    }
    if p.init_busy() {
        let az = &p.db.init.az_init;
        let ne = |a: &Option<Vec<u8>>, b: &[u8]| a.as_deref().map_or(true, |a| str_icmp(a, b) != 0);
        if ne(&az[0], z_type) || ne(&az[1], name) || ne(&az[2], tbl) {
            p.error_msg(""); // corruptSchema() supplies the message
            return true;
        }
    } else if (p.nested == 0 && is_sqlite_name(name))
        || (super::vtab::read_only_shadow_tables(p.db) && shadow_table_name(p.db, name))
    {
        p.error_msg(format!(
            "object name reserved for internal use: {}",
            bstr(name)
        ));
        return true;
    }
    false
}

/// `sqlite3ShadowTableName`: whether `name` is a shadow table of a
/// virtual table.
pub fn shadow_table_name(db: &Connection, name: &[u8]) -> bool {
    let Some(tail) = name.iter().rposition(|&c| c == b'_') else {
        return false;
    };
    let Some(t) = find_table(db, &name[..tail], None) else {
        return false;
    };
    t.is_virtual() && super::vtab::is_shadow_table_of(db, t, name)
}

/// `sqlite3StartTable`: begin a table or view (`p.new_table`).
pub fn start_table(
    p: &mut Parse,
    n1: &Token,
    n2: &Token,
    is_temp: bool,
    is_view: bool,
    is_virtual: bool,
    no_err: bool,
) {
    let (i_db, name, name_tok);
    if p.init_busy() && p.db.init.new_tnum == 1 {
        // The schema table itself.
        i_db = p.db.init.i_db;
        name = schema_table(i_db).to_vec();
        name_tok = *n1;
    } else {
        let Some((mut d, t)) = two_part_name(p, n1, n2) else {
            return;
        };
        if is_temp && n2.n > 0 && d != 1 {
            p.error_msg("temporary table name must be unqualified");
            return;
        }
        if is_temp {
            d = 1;
        }
        i_db = d;
        match name_from_token(p, Some(&t)) {
            Some(n) => name = n,
            None => {
                p.s_name_token = t;
                return;
            }
        }
        if p.in_rename_object() {
            p.rename_token_map(super::rename::key_name(&name), &t);
        }
        name_tok = t;
    }
    p.s_name_token = name_tok;
    let z_type: &[u8] = if is_view { b"view" } else { b"table" };
    if check_object_name(p, &name, z_type, &name) {
        p.check_schema = true;
        return;
    }
    let z_db = p.db.dbs[i_db].name.clone().into_bytes();
    {
        use super::auth::{action, denied, schema_table_name};
        let is_temp = is_temp || i_db == 1;
        if denied(
            p,
            action::INSERT,
            Some(schema_table_name(usize::from(is_temp))),
            None,
            Some(&z_db),
        ) {
            return;
        }
        let code = match (is_temp, is_view) {
            (false, false) => action::CREATE_TABLE,
            (true, false) => action::CREATE_TEMP_TABLE,
            (false, true) => action::CREATE_VIEW,
            (true, true) => action::CREATE_TEMP_VIEW,
        };
        if !is_virtual && denied(p, code, Some(&name), None, Some(&z_db)) {
            return;
        }
    }
    // (A rename or vtab-declaring parse makes no such checks.)
    let special = p.e_parse_mode != 0;
    if !special && super::prepare::read_schema(p) != ErrorCode::OK {
        p.check_schema = true;
        return;
    }
    if let Some(t) = find_table(p.db, &name, Some(&z_db)).filter(|_| !special) {
        if !no_err {
            let what = if t.is_view() { "view" } else { "table" };
            let n = bstr(p.text(&name_tok));
            p.error_msg(format!("{what} {n} already exists"));
        }
        if no_err {
            p.code_verify_schema(i_db);
            force_not_read_only(p);
        }
        p.check_schema = true;
        return;
    }
    if !special && find_index(p.db, &name, Some(&z_db)).is_some() {
        p.error_msg(format!("there is already an index named {}", bstr(&name)));
        p.check_schema = true;
        return;
    }
    let mut t = Table {
        name,
        i_pkey: -1,
        i_db,
        n_tab_ref: 1,
        n_row_log_est: 200,
        ..Default::default()
    };
    if !p.init_busy() {
        start_table_code(p, i_db, is_view, is_virtual);
    } else if p.db.init.imposter_table != 0 {
        t.tab_flags |= tf::IMPOSTER;
        if p.db.init.imposter_table >= 2 {
            t.tab_flags |= tf::READONLY;
        }
    }
    p.new_table = Some(Box::new(t));
}

/// The code `sqlite3StartTable` generates: set the file format and text
/// encoding of a new database, make the table's b-tree, and reserve its
/// row in `sqlite_schema` (filled in by [`end_table`]).
fn start_table_code(p: &mut Parse, i_db: usize, is_view: bool, is_virtual: bool) {
    /// An `OP_Record` encoding of a row of 5 NULLs.
    const NULL_ROW: [u8; 6] = [6, 0, 0, 0, 0, 0];
    super::delete::begin_write_operation(p, true, i_db);
    if is_virtual {
        p.vdbe().add_op0(op::V_BEGIN);
    }
    let reg1 = p.n_mem + 1;
    let reg2 = p.n_mem + 2;
    let reg3 = p.n_mem + 3;
    p.n_mem += 3;
    p.cr_reg_rowid = reg1;
    p.cr_reg_root = reg2;
    let d = i_db as i32;
    let file_format = if p.db.flags & flags::LEGACY_FILE_FMT != 0 {
        1
    } else {
        MAX_FILE_FORMAT
    };
    let enc = p.db.enc as i32;
    let v = p.vdbe();
    v.add_op3(op::READ_COOKIE, d, reg3, meta::FILE_FORMAT as i32);
    v.uses_btree(i_db);
    let addr1 = v.add_op1(op::IF, reg3);
    v.add_op3(op::SET_COOKIE, d, meta::FILE_FORMAT as i32, file_format);
    v.add_op3(op::SET_COOKIE, d, meta::TEXT_ENCODING as i32, enc);
    v.jump_here(addr1);
    if is_view || is_virtual {
        v.add_op2(op::INTEGER, 0, reg2);
    } else {
        p.cr_addr_cr_tab = v.add_op3(op::CREATE_BTREE, d, reg2, INTKEY as i32);
    }
    open_schema_table(p, i_db);
    let v = p.vdbe();
    v.add_op2(op::NEW_ROWID, 0, reg1);
    v.add_op4(op::BLOB, 6, reg3, 0, P4::Str(NULL_ROW.to_vec()));
    v.add_op3(op::INSERT, 0, reg3, reg1);
    v.change_p5(OPFLAG_APPEND);
    v.add_op0(op::CLOSE);
}

/// `SQLITE_MAX_FILE_FORMAT`
const MAX_FILE_FORMAT: i32 = 4;

/// `sqlite3RefillIndex`: fill index `ix` of `tab` from the table's rows
/// (through a sorter).  `mem_root_page` is the register with the root page
/// of a new index, or negative for an existing one, which is cleared
/// first.
pub fn refill_index(p: &mut Parse, tab: &Table, ix: &Index, mem_root_page: i32) {
    let z_db = p.db.dbs[ix.i_db].name.clone().into_bytes();
    if super::auth::denied(
        p,
        super::auth::action::REINDEX,
        Some(&ix.name),
        None,
        Some(&z_db),
    ) {
        return;
    }
    let i_tab = p.n_tab;
    let i_idx = p.n_tab + 1;
    p.n_tab += 2;
    let i_db = ix.i_db;
    p.table_lock(i_db, tab.tnum, true, &tab.name);
    p.vdbe();
    let tnum = if mem_root_page >= 0 {
        mem_root_page
    } else {
        ix.tnum as i32
    };
    let key = p.key_info_of_index(ix).map(std::sync::Arc::new);
    let i_sorter = p.n_tab;
    p.n_tab += 1;
    p.vdbe()
        .add_op3(op::SORTER_OPEN, i_sorter, 0, i32::from(ix.n_key_col));
    if let Some(k) = &key {
        p.vdbe().append_p4(P4::KeyInfo(k.clone()));
    }
    p.open_table(i_tab, i_db, tab, op::OPEN_READ);
    let addr1 = p.vdbe().add_op2(op::REWIND, i_tab, 0);
    let reg_record = p.get_temp_reg();
    super::delete::multi_write(p);
    let (_, part_label) =
        super::delete::generate_index_key(p, tab, ix, i_tab, reg_record, false, true, None, 0);
    p.vdbe().add_op2(op::SORTER_INSERT, i_sorter, reg_record);
    super::delete::resolve_part_idx_label(p, part_label);
    p.vdbe().add_op2(op::NEXT, i_tab, addr1 + 1);
    p.vdbe().jump_here(addr1);
    if mem_root_page < 0 {
        p.vdbe().add_op2(op::CLEAR, tnum, i_db as i32);
    }
    p.vdbe().add_op3(op::OPEN_WRITE, i_idx, tnum, i_db as i32);
    if let Some(k) = &key {
        p.vdbe().append_p4(P4::KeyInfo(k.clone()));
    }
    let p5 = OPFLAG_BULKCSR
        | if mem_root_page >= 0 {
            OPFLAG_P2ISREG
        } else {
            0
        };
    p.vdbe().change_p5(p5);
    let addr1 = p.vdbe().add_op2(op::SORTER_SORT, i_sorter, 0);
    let addr2;
    if ix.on_error != oe::NONE {
        let j2 = p.vdbe().add_op2(op::GOTO, 0, 1);
        addr2 = p.current_addr();
        super::insert::verify_abortable(p, oe::ABORT);
        p.vdbe().add_op4_int(
            op::SORTER_COMPARE,
            i_sorter,
            j2,
            reg_record,
            i32::from(ix.n_key_col),
        );
        super::insert::unique_constraint(p, oe::ABORT, tab, ix);
        p.vdbe().jump_here(j2);
    } else {
        p.may_abort();
        addr2 = p.current_addr();
    }
    p.vdbe()
        .add_op3(op::SORTER_DATA, i_sorter, reg_record, i_idx);
    if !ix.b_asc_key_bug {
        p.vdbe().add_op1(op::SEEK_END, i_idx);
    }
    p.vdbe().add_op2(op::IDX_INSERT, i_idx, reg_record);
    p.vdbe().change_p5(OPFLAG_USESEEKRESULT);
    p.release_temp_reg(reg_record);
    let v = p.vdbe();
    v.add_op2(op::SORTER_NEXT, i_sorter, addr2);
    v.jump_here(addr1);
    v.add_op1(op::CLOSE, i_tab);
    v.add_op1(op::CLOSE, i_idx);
    v.add_op1(op::CLOSE, i_sorter);
}

/// `sqlite3CodeVerifyNamedSchema`: check the schema cookie of database
/// `z_db`, or of every database with a b-tree when `None`.
pub fn code_verify_named_schema(p: &mut Parse, z_db: Option<&[u8]>) {
    for i in 0..p.db.dbs.len() {
        let d = &p.db.dbs[i];
        if d.has_bt() && z_db.map_or(true, |z| str_icmp(z, d.name.as_bytes()) == 0) {
            p.code_verify_schema(i);
        }
    }
}

/// `destroyRootPage`: erase b-tree `i_table` of database `i_db`, and fix
/// the root page of whatever table auto-vacuum moves into its place.
fn destroy_root_page(p: &mut Parse, i_table: u32, i_db: usize) {
    p.vdbe();
    let r1 = p.get_temp_reg();
    if i_table < 2 {
        p.error_msg("corrupt schema");
    }
    p.vdbe()
        .add_op3(op::DESTROY, i_table as i32, r1, i_db as i32);
    p.may_abort();
    let db_name = p.db.dbs[i_db].name.clone();
    nested_parse(
        p,
        "UPDATE %Q.sqlite_master SET rootpage=%d WHERE #%d AND rootpage=#%d",
        &[
            Arg::from(db_name.as_str()),
            Arg::from(i_table),
            Arg::from(r1),
            Arg::from(r1),
        ],
    );
    p.release_temp_reg(r1);
}

/// `destroyTable`: erase the b-trees of `tab` and its indexes, largest
/// root page first (so that auto-vacuum moves none still to be erased).
fn destroy_table(p: &mut Parse, tab: &Table) {
    let i_tab = tab.tnum;
    let mut i_destroyed = 0u32;
    loop {
        let mut i_largest = 0u32;
        if i_destroyed == 0 || i_tab < i_destroyed {
            i_largest = i_tab;
        }
        for x in &tab.indexes {
            let i_idx = x.tnum;
            if (i_destroyed == 0 || i_idx < i_destroyed) && i_idx > i_largest {
                i_largest = i_idx;
            }
        }
        if i_largest == 0 {
            return;
        }
        destroy_root_page(p, i_largest, tab.i_db);
        i_destroyed = i_largest;
    }
}

/// `sqlite3ClearStatTables`: delete the statistics of a table or index
/// (`z_type` "tbl" or "idx") dropped.
fn clear_stat_tables(p: &mut Parse, i_db: usize, z_type: &str, name: &[u8]) {
    let db_name = p.db.dbs[i_db].name.clone();
    for i in 1..=4 {
        let z_tab = format!("sqlite_stat{i}");
        if find_table(p.db, z_tab.as_bytes(), Some(db_name.as_bytes())).is_some() {
            nested_parse(
                p,
                "DELETE FROM %Q.%s WHERE %s=%Q",
                &[
                    Arg::from(db_name.as_str()),
                    Arg::from(z_tab.as_str()),
                    Arg::from(z_type),
                    Arg::from(name),
                ],
            );
        }
    }
}

/// `sqlite3CodeDropTable`
pub fn code_drop_table(p: &mut Parse, tab: &Table, i_db: usize, is_view: bool) {
    p.vdbe();
    super::delete::begin_write_operation(p, true, i_db);
    if tab.is_virtual() {
        p.vdbe().add_op0(op::V_BEGIN);
    }
    for trig in super::trigger_code::trigger_list(p, tab) {
        if trig.b_returning {
            continue;
        }
        super::trigger::drop_trigger_ptr(p, &trig);
    }
    let db_name = p.db.dbs[i_db].name.clone();
    if tab.tab_flags & tf::AUTOINCREMENT != 0 {
        nested_parse(
            p,
            "DELETE FROM %Q.sqlite_sequence WHERE name=%Q",
            &[Arg::from(db_name.as_str()), Arg::from(&tab.name[..])],
        );
    }
    nested_parse(
        p,
        "DELETE FROM %Q.sqlite_master WHERE tbl_name=%Q and type!='trigger'",
        &[Arg::from(db_name.as_str()), Arg::from(&tab.name[..])],
    );
    if !is_view && !tab.is_virtual() {
        destroy_table(p, tab);
    }
    if tab.is_virtual() {
        p.vdbe()
            .add_op4(op::V_DESTROY, i_db as i32, 0, 0, P4::Str(tab.name.clone()));
        p.may_abort();
    }
    p.vdbe()
        .add_op4(op::DROP_TABLE, i_db as i32, 0, 0, P4::Str(tab.name.clone()));
    change_cookie(p, i_db);
}

/// `tableMayNotBeDropped`
fn table_may_not_be_dropped(db: &Connection, tab: &Table) -> bool {
    if strnicmp(Some(&tab.name), Some(b"sqlite_"), 7) == 0 {
        let rest = &tab.name[7..];
        if strnicmp(Some(rest), Some(b"stat"), 4) == 0
            || strnicmp(Some(rest), Some(b"parameters"), 10) == 0
        {
            return false;
        }
        return true;
    }
    if tab.tab_flags & tf::SHADOW != 0 && super::vtab::read_only_shadow_tables(db) {
        return true;
    }
    tab.tab_flags & tf::EPONYMOUS != 0
}

/// `sqlite3DropTable`: DROP TABLE (or DROP VIEW, `is_view`) `name`.
pub fn drop_table(p: &mut Parse, name: &SrcList, is_view: bool, no_err: bool) {
    if super::prepare::read_schema(p) != ErrorCode::OK {
        return;
    }
    let saved = p.suppress_err;
    if no_err {
        p.suppress_err = true;
    }
    let found = locate_table_item(p, if is_view { LOCATE_VIEW } else { 0 }, &name.a[0]);
    p.suppress_err = saved;
    let Some((i_db, tname)) = found else {
        if no_err {
            let z_db = match &name.a[0].u4 {
                SrcU4::Database(d) => Some(d.clone()),
                _ => None,
            };
            code_verify_named_schema(p, z_db.as_deref());
            force_not_read_only(p);
        }
        return;
    };
    // An eponymous virtual table found for a database that does not have
    // the name (C's pEpoTab), not main's table of the same name.
    let epo = i_db == 0
        && match &name.a[0].u4 {
            SrcU4::Database(d) => find_db_name(p.db, d) != Some(0),
            _ => false,
        }
        && p.db.epo_tabs.find(&tname).is_some();
    if epo {
        let tab = p.db.epo_tabs.find(&tname).expect("the table").clone();
        if table_may_not_be_dropped(p.db, &tab) {
            p.error_msg(format!("table {} may not be dropped", bstr(&tab.name)));
        }
        return;
    }
    let tab = p.db.located_table(i_db, &tname).expect("the table").clone();
    if tab.is_virtual() {
        let tref = TabRef::Schema {
            i_db,
            name: tname.clone(),
        };
        if super::select_prep::view_get_column_names(p, &tref) {
            return;
        }
    }
    let tab = p.db.located_table(i_db, &tname).expect("the table").clone();
    {
        use super::auth::{action, denied, schema_table_name};
        let z_db = p.db.dbs[i_db].name.clone().into_bytes();
        if denied(
            p,
            action::DELETE,
            Some(schema_table_name(i_db)),
            None,
            Some(&z_db),
        ) {
            return;
        }
        let mut arg2 = None;
        let code = match (is_view, i_db == 1) {
            (true, true) => action::DROP_TEMP_VIEW,
            (true, false) => action::DROP_VIEW,
            _ if tab.is_virtual() => {
                arg2 = super::vtab::get_vtable(p.db, &tab).map(|v| v.module.name.clone());
                action::DROP_VTABLE
            }
            (false, true) => action::DROP_TEMP_TABLE,
            (false, false) => action::DROP_TABLE,
        };
        if denied(p, code, Some(&tab.name), arg2.as_deref(), Some(&z_db))
            || denied(p, action::DELETE, Some(&tab.name), None, Some(&z_db))
        {
            return;
        }
    }
    if table_may_not_be_dropped(p.db, &tab) {
        p.error_msg(format!("table {} may not be dropped", bstr(&tab.name)));
        return;
    }
    if is_view && !tab.is_view() {
        p.error_msg(format!(
            "use DROP TABLE to delete table {}",
            bstr(&tab.name)
        ));
        return;
    }
    if !is_view && tab.is_view() {
        p.error_msg(format!("use DROP VIEW to delete view {}", bstr(&tab.name)));
        return;
    }
    p.vdbe();
    super::delete::begin_write_operation(p, true, i_db);
    if !is_view {
        clear_stat_tables(p, i_db, "tbl", &tab.name);
        super::fkey::fk_drop_table(p, name, &tab);
    }
    code_drop_table(p, &tab, i_db, is_view);
}

/// `sqlite3DropIndex`
pub fn drop_index(p: &mut Parse, name: &SrcList, if_exists: bool) {
    if super::prepare::read_schema(p) != ErrorCode::OK {
        return;
    }
    let it = &name.a[0];
    let z_db = match &it.u4 {
        SrcU4::Database(d) => Some(d.clone()),
        _ => None,
    };
    let iname = it.z_name.clone().unwrap_or_default();
    let found = find_index(p.db, &iname, z_db.as_deref())
        .map(|(d, t, x)| (d, x.name.clone(), x.idx_type, x.tnum, t.name.clone()));
    let Some((i_db, xname, idx_type, tnum, tab_name)) = found else {
        if !if_exists {
            let n = super::select::src_item_name(it);
            p.error_msg(format!("no such index: {}", bstr(&n)));
        } else {
            code_verify_named_schema(p, z_db.as_deref());
            force_not_read_only(p);
        }
        p.check_schema = true;
        return;
    };
    if idx_type != idxtype::APPDEF {
        p.error_msg("index associated with UNIQUE or PRIMARY KEY constraint cannot be dropped");
        return;
    }
    {
        use super::auth::{action, denied, schema_table_name};
        let z_db = p.db.dbs[i_db].name.clone().into_bytes();
        if denied(
            p,
            action::DELETE,
            Some(schema_table_name(i_db)),
            None,
            Some(&z_db),
        ) {
            return;
        }
        let code = if i_db == 1 {
            action::DROP_TEMP_INDEX
        } else {
            action::DROP_INDEX
        };
        if denied(p, code, Some(&xname), Some(&tab_name), Some(&z_db)) {
            return;
        }
    }
    p.vdbe();
    super::delete::begin_write_operation(p, true, i_db);
    let db_name = p.db.dbs[i_db].name.clone();
    nested_parse(
        p,
        "DELETE FROM %Q.sqlite_master WHERE name=%Q AND type='index'",
        &[Arg::from(db_name.as_str()), Arg::from(&xname[..])],
    );
    clear_stat_tables(p, i_db, "idx", &xname);
    change_cookie(p, i_db);
    destroy_root_page(p, tnum, i_db);
    p.vdbe()
        .add_op4(op::DROP_INDEX, i_db as i32, 0, 0, P4::Str(xname));
}

/// `collationMatch`: whether a column of `ix` uses collation `z_coll`.
fn collation_match(z_coll: &[u8], ix: &Index) -> bool {
    ix.coll[..usize::from(ix.n_column)]
        .iter()
        .any(|z| str_icmp(z, z_coll) == 0)
}

/// `sqlite3Reindex`: REINDEX (every index), REINDEX `collation`, REINDEX
/// `[db.]index`, REINDEX `[db.]table`, or REINDEX EXPRESSIONS.
pub fn reindex(p: &mut Parse, n1: Option<&Token>, n2: Option<&Token>) {
    if super::prepare::read_schema(p) != ErrorCode::OK {
        return;
    }
    let mut b_all = false;
    let mut b_match = false;
    let mut z: Vec<u8> = Vec::new();
    let mut z_db: Option<Vec<u8>> = None;
    let mut i_re_db: Option<usize> = None;
    match (n1, n2) {
        (None, _) => {
            b_match = true;
            b_all = true;
        }
        (Some(a), b) if b.map_or(true, |b| b.z.is_none()) => {
            let Some(n) = name_from_token(p, Some(a)) else {
                return;
            };
            z = n;
        }
        (Some(a), Some(b)) => {
            let Some((d, t)) = two_part_name(p, a, b) else {
                return;
            };
            let Some(n) = name_from_token(p, Some(&t)) else {
                return;
            };
            z = n;
            i_re_db = Some(d);
            z_db = Some(p.db.dbs[d].name.clone().into_bytes());
        }
        _ => unreachable!("a name"),
    }
    let mut is_expr_idx = false;
    let mut z_coll: Option<Vec<u8>> = None;
    let mut re_tab: Option<(usize, Vec<u8>)> = None;
    let mut re_index: Option<(usize, Vec<u8>)> = None;
    if !b_all {
        if z_db.is_none() && str_icmp(&z, b"expressions") == 0 {
            is_expr_idx = true;
            b_match = true;
        }
        // (sqlite3FindCollSeq: any entry, even one with no function.)
        if z_db.is_none() && p.db.colls.find(&z).is_some() {
            z_coll = Some(z.clone());
            b_match = true;
        }
        if z_coll.is_none() {
            if let Some((d, t)) = find_table_db(p.db, &z, z_db.as_deref()) {
                re_tab = Some((d, t.name.clone()));
                b_match = true;
            }
            if let Some((d, _, x)) = find_index(p.db, &z, z_db.as_deref()) {
                re_index = Some((d, x.name.clone()));
                b_match = true;
            }
        }
    }
    if !b_match {
        p.error_msg("unable to identify the object to be reindexed");
        return;
    }
    for i_db in 0..p.db.dbs.len() {
        if i_re_db.is_some_and(|d| d != i_db) {
            continue;
        }
        let tabs: Vec<Table> = p.db.dbs[i_db]
            .schema
            .tbl_hash
            .iter()
            .map(|(_, t)| t.clone())
            .collect();
        for tab in &tabs {
            if tab.is_virtual() {
                continue;
            }
            for ix in &tab.indexes {
                let this_tab = re_tab
                    .as_ref()
                    .is_some_and(|(d, n)| *d == i_db && *n == tab.name);
                let this_idx = re_index
                    .as_ref()
                    .is_some_and(|(d, n)| *d == i_db && *n == ix.name);
                if b_all
                    || this_tab
                    || this_idx
                    || (is_expr_idx && ix.b_has_expr)
                    || z_coll.as_deref().is_some_and(|c| collation_match(c, ix))
                {
                    super::delete::begin_write_operation(p, false, i_db);
                    refill_index(p, tab, ix, -1);
                }
            }
        }
    }
}

/// `sqlite3OpenTempDatabase`: open the TEMP database if it is not open.
/// True on error.
///
/// (Opening a b-tree comes with the public API in Phase 7.  Until then a
/// connection whose schemas the golden tests gave as rows gets a stand-in
/// TEMP b-tree, with the settings of C's new in-memory TEMP database.)
pub fn open_temp_database(p: &mut Parse) -> bool {
    if p.db.dbs.len() < 2 || p.db.dbs[1].has_bt() {
        return false;
    }
    if p.db.dbs.iter().any(|d| d.bt_stand_in) {
        let d = &mut p.db.dbs[1];
        d.bt_stand_in = true;
        d.stand_in = crate::connection::PagerSettings {
            page_size: 4096,
            secure_delete: d.stand_in.secure_delete,
            locking_mode: 1,
            journal_size_limit: -1,
            auto_vacuum: 0,
            spill_size: 483,
            mmap: (ErrorCode::NOTFOUND.0, 0),
            fixed_locking: true,
            page_size_fixed: false,
        };
        return false;
    }
    if p.explain != 0 {
        return false;
    }
    let mut cfg = crate::open::db_config(p.db, 1);
    cfg.is_temp_schema = true;
    let flags = crate::os::OpenFlags::READWRITE
        | crate::os::OpenFlags::CREATE
        | crate::os::OpenFlags::EXCLUSIVE
        | crate::os::OpenFlags::DELETEONCLOSE
        | crate::os::OpenFlags::TEMP_DB;
    match crate::btree::Btree::open(p.db.vfs.clone(), None, cfg, 0, flags) {
        Ok(mut bt) => {
            bt.set_busy_handler(Some(p.db.btree_busy_handler()));
            if bt.set_page_size(p.db.next_pagesize, 0, false) == Err(ErrorCode::NOMEM) {
                p.db.dbs[1].bt = Some(bt);
                p.error_msg("out of memory");
                p.rc = ErrorCode::NOMEM;
                return true;
            }
            p.db.dbs[1].bt = Some(bt);
            false
        }
        Err(rc) => {
            p.error_msg("unable to open a temporary database file for storing temporary tables");
            p.rc = rc;
            true
        }
    }
}

/// `sqlite3ForceNotReadOnly`: an `OP_JournalMode` query, so that
/// `sqlite3_stmt_readonly()` says false for a CREATE ... IF NOT EXISTS of
/// an object that exists.
fn force_not_read_only(p: &mut Parse) {
    p.n_mem += 1;
    let reg = p.n_mem;
    let v = p.vdbe();
    v.add_op3(op::JOURNAL_MODE, 0, reg, PAGER_JOURNALMODE_QUERY);
    v.uses_btree(0);
}

/// `PAGER_JOURNALMODE_QUERY`
const PAGER_JOURNALMODE_QUERY: i32 = -1;

/// `sqlite3OpenSchemaTable`: open `sqlite_schema` of database `i_db` for
/// writing, on cursor 0.
pub fn open_schema_table(p: &mut Parse, i_db: usize) {
    p.table_lock(i_db, SCHEMA_ROOT, true, LEGACY_SCHEMA_TABLE);
    p.vdbe()
        .add_op4_int(op::OPEN_WRITE, 0, SCHEMA_ROOT as i32, i_db as i32, 5);
    if p.n_tab == 0 {
        p.n_tab = 1;
    }
}

/// `SCHEMA_ROOT`: the root page of `sqlite_schema`.
pub const SCHEMA_ROOT: u32 = 1;
/// `LEGACY_SCHEMA_TABLE`
pub const LEGACY_SCHEMA_TABLE: &[u8] = b"sqlite_master";

/// `sqlite3ChangeCookie`: code a change of database `i_db`'s schema cookie
/// (so that other connections reread the schema).
pub fn change_cookie(p: &mut Parse, i_db: usize) {
    let cookie = (1 + p.db.dbs[i_db].schema_cookie as u32) as i32;
    p.vdbe().add_op3(
        op::SET_COOKIE,
        i_db as i32,
        meta::SCHEMA_VERSION as i32,
        cookie,
    );
}

/// `sqlite3NestedParse`: compile `fmt` (formatted as `sqlite3MPrintf`
/// would) into the program being made, as part of this statement.
pub fn nested_parse(p: &mut Parse, fmt: &str, args: &[Arg<'_>]) {
    if p.n_err > 0 || p.e_parse_mode != 0 {
        return;
    }
    let max = i64::from(p.limit(limit::LENGTH));
    let Some(sql) = mprintf_internal(max, fmt.as_bytes(), args) else {
        p.rc = ErrorCode::TOOBIG;
        p.n_err += 1;
        return;
    };
    p.nested += 1;
    let tail = p.take_tail(std::rc::Rc::from(sql.as_slice()));
    let saved_flags = p.db.m_db_flags;
    p.db.m_db_flags |= DBFLAG_PREFER_BUILTIN;
    super::grammar::run_parser(p);
    p.db.m_db_flags = saved_flags;
    p.restore_tail(tail);
    p.nested -= 1;
}

/// `sqlite3AddColumn`
pub fn add_column(p: &mut Parse, name: Token, ty: Token) {
    let Some(t) = p.new_table.as_deref() else {
        return;
    };
    if t.n_col() as i64 + 1 > i64::from(p.limit(limit::COLUMN)) {
        let n = bstr(&t.name);
        p.error_msg(format!("too many columns on {n}"));
        return;
    }
    let sql = p.sql.clone();
    let text = |t: &Token| -> &[u8] { t.z.map_or(&[][..], |z| &sql[z..z + t.n]) };
    let rename = p.in_rename_object();
    let mut s_name: &[u8] = if rename {
        text(&name)
    } else {
        dequote_token(text(&name))
    };
    let mut s_type: &[u8] = text(&ty);
    // GENERATED ALWAYS may have been taken for part of the type.
    if s_type.len() >= 16 && strnicmp(Some(&s_type[s_type.len() - 6..]), Some(b"always"), 6) == 0 {
        s_type = &s_type[..s_type.len() - 6];
        while !s_type.is_empty() && is_space(s_type[s_type.len() - 1]) {
            s_type = &s_type[..s_type.len() - 1];
        }
        if s_type.len() >= 9
            && strnicmp(Some(&s_type[s_type.len() - 9..]), Some(b"generated"), 9) == 0
        {
            s_type = &s_type[..s_type.len() - 9];
            while !s_type.is_empty() && is_space(s_type[s_type.len() - 1]) {
                s_type = &s_type[..s_type.len() - 1];
            }
        }
    }
    let mut e_type = coltype::CUSTOM;
    let mut sz_est = 1u8;
    let mut affinity = aff::BLOB;
    if s_type.len() >= 3 {
        s_type = dequote_token(s_type);
        for (i, st) in STD_TYPE.iter().enumerate() {
            if s_type.len() == st.len() && strnicmp(Some(s_type), Some(st), st.len() as i32) == 0 {
                s_type = &[];
                e_type = i as u8 + 1;
                affinity = STD_TYPE_AFFINITY[i];
                if affinity <= aff::TEXT {
                    sz_est = 5;
                }
                break;
            }
        }
    }
    // (A NUL ends the name, as in C's string.)
    let s_name: &[u8] = {
        let end = s_name.iter().position(|&c| c == 0).unwrap_or(s_name.len());
        s_name = &s_name[..end];
        s_name
    };
    let z = dequote(s_name).unwrap_or_else(|| s_name.to_vec());
    let t = p.new_table.as_deref().expect("the new table");
    if t.n_col() > 0 && t.column_index(&z).is_some() {
        p.error_msg(format!("duplicate column name: {}", bstr(&z)));
        return;
    }
    let mut col = Column {
        h_name: str_ihash(&z),
        name: z,
        ..Default::default()
    };
    if rename {
        // (C maps the token as given, without the dequoting.)
        let mut tok = name;
        if let Some(z0) = tok.z {
            let raw = &p.sql[z0..z0 + tok.n];
            let n = raw.iter().position(|&c| c == 0).unwrap_or(raw.len());
            tok.n = n;
        }
        p.rename_token_map(super::rename::key_name(&col.name), &tok);
    }
    let t = p.new_table.as_deref_mut().expect("the new table");
    let i = t.cols.len();
    t.cols.push(Column::default());
    if s_type.is_empty() {
        col.affinity = affinity;
        col.e_ctype = e_type;
        col.sz_est = sz_est;
    } else {
        let end = s_type.iter().position(|&c| c == 0).unwrap_or(s_type.len());
        let ty = &s_type[..end];
        let ty = dequote(ty).unwrap_or_else(|| ty.to_vec());
        col.affinity = affinity_type(&ty, Some(&mut col));
        col.type_ = Some(ty);
        col.col_flags |= colflag::HASTYPE;
    }
    t.cols[i] = col;
    // (sqlite3ColumnPropertiesFromName: `__hidden__` columns are hidden
    // only in SQLITE_ENABLE_HIDDEN_COLUMNS builds, which the port is not.)
    if i <= 0xff {
        let h = usize::from(t.cols[i].h_name) % 16;
        t.a_hx[h] = i as u8;
    }
    t.n_nv_col += 1;
    p.constraint_name.n = 0;
}

/// `sqlite3AddNotNull`
pub fn add_not_null(p: &mut Parse, on_error: u8) {
    let Some(t) = p.new_table.as_deref_mut() else {
        return;
    };
    let Some(i) = t.cols.len().checked_sub(1) else {
        return;
    };
    t.cols[i].not_null = on_error;
    t.tab_flags |= tf::HAS_NOT_NULL;
    if t.cols[i].col_flags & colflag::UNIQUE != 0 {
        for x in &mut t.indexes {
            if x.ai_column[0] as usize == i {
                x.uniq_not_null = true;
            }
        }
    }
}

/// `sqlite3ColumnSetExpr`: column `i`'s DEFAULT (or generated) expression.
pub fn column_set_expr(t: &mut Table, i: usize, e: PExpr) {
    let i_dflt = t.cols[i].i_dflt;
    let TableKind::Ordinary { dflt, .. } = &mut t.kind else {
        return;
    };
    if i_dflt == 0
        || dflt
            .as_ref()
            .map_or(true, |l| l.a.len() < usize::from(i_dflt))
    {
        t.cols[i].i_dflt = dflt.as_ref().map_or(1, |l| l.a.len() as u16 + 1);
        *dflt = Some(list_append(dflt.take(), e));
    } else {
        dflt.as_mut().expect("the list").a[usize::from(i_dflt) - 1].expr = e;
    }
}

/// `sqlite3AddDefaultValue`: `e`, written from `start` to `end`.
pub fn add_default_value(p: &mut Parse, e: PExpr, start: usize, end: usize) {
    let is_init = p.init_busy() && p.db.init.i_db != 1;
    let Some(t) = p.new_table.as_deref() else {
        return;
    };
    let i = t.n_col() - 1;
    let Some(mut e) = e else { return };
    if !is_constant_or_function(&mut e, is_init) {
        let n = bstr(&t.cols[i].name);
        p.error_msg(format!("default value of column [{n}] is not constant"));
    } else if t.cols[i].col_flags & colflag::GENERATED != 0 {
        p.error_msg("cannot use DEFAULT on a generated column");
    } else {
        let mut x = Expr::new(tk::SPAN);
        x.i_agg = 0;
        x.token = Some(span_dup(&p.sql, start, end));
        x.flags = ep::SKIP;
        x.left = Some(e);
        let d = expr_dup_flags(Some(&x), true);
        let t = p.new_table.as_deref_mut().expect("the new table");
        column_set_expr(t, i, d);
        e = x.left.take().expect("the default");
        // Reject unauthorized functions from DEFAULT clauses.
        if p.db.init.busy == 0 && p.db.auth_cb.is_some() {
            super::auth::func_auth(p, &e);
        }
    }
    if p.in_rename_object() {
        super::rename::expr_unmap(p, Some(&mut e));
    }
}

/// `sqlite3StringToId`
fn string_to_id(e: &mut Expr) {
    if e.op == tk::STRING {
        e.op = tk::ID;
    } else if e.op == tk::COLLATE {
        if let Some(l) = e.left.as_deref_mut().filter(|l| l.op == tk::STRING) {
            l.op = tk::ID;
        }
    }
}

/// `sqlite3ExprSkipCollate`
pub fn skip_collate(e: &Expr) -> &Expr {
    if e.has(ep::SKIP) && e.op == tk::COLLATE {
        if let Some(l) = e.left.as_deref() {
            return skip_collate(l);
        }
    }
    e
}

/// `sqlite3ExprSkipCollate`, for changing the node.
pub fn skip_collate_mut(e: &mut Expr) -> &mut Expr {
    if e.has(ep::SKIP) && e.op == tk::COLLATE && e.left.is_some() {
        return skip_collate_mut(e.left.as_deref_mut().expect("an operand"));
    }
    e
}

/// `makeColumnPartOfPrimaryKey`
fn make_column_part_of_pk(p: &mut Parse, i: usize) {
    let t = p.new_table.as_deref_mut().expect("the new table");
    t.cols[i].col_flags |= colflag::PRIMKEY;
    if t.cols[i].col_flags & colflag::GENERATED != 0 {
        p.error_msg("generated columns cannot be part of the PRIMARY KEY");
    }
}

/// `sqlite3HasExplicitNulls`: NULLS FIRST/LAST is refused here.
pub fn has_explicit_nulls(p: &mut Parse, l: Option<&ExprList>) -> bool {
    if let Some(l) = l {
        for it in &l.a {
            if it.b_nulls {
                let sf = it.sort_flags;
                let w = if sf == 0 || sf == 3 { "FIRST" } else { "LAST" };
                p.error_msg(format!("unsupported use of NULLS {w}"));
                return true;
            }
        }
    }
    false
}

/// `sqlite3AddPrimaryKey`
pub fn add_primary_key(
    p: &mut Parse,
    mut list: Option<Box<ExprList>>,
    on_error: u8,
    auto_inc: bool,
    sort_order: i32,
) {
    let Some(t) = p.new_table.as_deref_mut() else {
        return;
    };
    if t.tab_flags & tf::HAS_PRIMARY_KEY != 0 {
        let n = bstr(&t.name);
        p.error_msg(format!("table \"{n}\" has more than one primary key"));
        return;
    }
    t.tab_flags |= tf::HAS_PRIMARY_KEY;
    let mut i_col: Option<usize> = None;
    let n_term;
    match list.as_deref_mut() {
        None => {
            let i = t.n_col() - 1;
            i_col = Some(i);
            make_column_part_of_pk(p, i);
            n_term = 1;
        }
        Some(l) => {
            n_term = l.a.len();
            for it in &mut l.a {
                let ce = skip_collate_mut(it.expr.as_deref_mut().expect("a column"));
                string_to_id(ce);
                if ce.op == tk::ID {
                    let t = p.new_table.as_deref().expect("the new table");
                    if let Some(j) = t.column_index(ce.token.as_deref().unwrap_or_default()) {
                        i_col = Some(j);
                        make_column_part_of_pk(p, j);
                    }
                }
            }
        }
    }
    let t = p.new_table.as_deref().expect("the new table");
    let col_is_integer = i_col.is_some_and(|i| t.cols[i].e_ctype == coltype::INTEGER);
    if n_term == 1 && col_is_integer && sort_order != so::DESC && p.in_rename_object() {
        if let Some(e) = list.as_deref().and_then(|l| l.a[0].expr.as_deref()) {
            let from = super::rename::key_expr(skip_collate(e));
            let to = super::rename::key_ipkey(t);
            p.rename_token_remap(to, from);
        }
    }
    let t = p.new_table.as_deref_mut().expect("the new table");
    if n_term == 1 && col_is_integer && sort_order != so::DESC {
        t.i_pkey = i_col.expect("a column") as i16;
        t.key_conf = on_error;
        if auto_inc {
            t.tab_flags |= tf::AUTOINCREMENT;
        }
        if let Some(l) = &list {
            p.i_pk_sort_order = l.a[0].sort_flags;
        }
        has_explicit_nulls(p, list.as_deref());
    } else if auto_inc {
        p.error_msg("AUTOINCREMENT is only allowed on an INTEGER PRIMARY KEY");
    } else {
        create_index(
            p,
            None,
            None,
            None,
            list,
            on_error,
            None,
            None,
            sort_order,
            false,
            idxtype::PRIMARYKEY,
        );
    }
}

/// `sqlite3AddCheckConstraint`: `e`, between the parentheses at `start`
/// and `end`.
pub fn add_check_constraint(p: &mut Parse, e: PExpr, start: usize, end: usize) {
    if p.new_table.is_none() || p.e_parse_mode == super::parse::parse_mode::DECLARE_VTAB {
        return;
    }
    // (A read-only database keeps no CHECK constraints: C asks the b-tree;
    // the databases read here are not read-only.)
    let name = if p.constraint_name.n > 0 {
        p.constraint_name
    } else {
        let sql = p.sql.clone();
        let mut s = start + 1;
        while s < sql.len() && is_space(sql[s]) {
            s += 1;
        }
        let mut e_ = end;
        while e_ > s && is_space(sql[e_ - 1]) {
            e_ -= 1;
        }
        Token::new(s, e_ - s)
    };
    let t = p.new_table.as_deref_mut().expect("the new table");
    let mut l = list_append(t.check.take(), e);
    set_name(p, Some(&mut l), &name, true);
    p.new_table.as_deref_mut().expect("the new table").check = Some(l);
}

/// `sqlite3LocateCollSeq`: whether collation `name` is known (while a
/// schema is read, any name is accepted, and noted).
pub fn locate_coll_seq(p: &mut Parse, name: &[u8]) -> bool {
    if p.init_busy() {
        p.db.declare_coll_seq(name);
        return true;
    }
    get_coll_seq(p, name).is_some()
}

/// `sqlite3GetCollSeq`: the collation `name` in the database's encoding,
/// or an error (`SQLITE_ERROR_MISSING_COLLSEQ`).
pub fn get_coll_seq(
    p: &mut Parse,
    name: &[u8],
) -> Option<std::sync::Arc<crate::vdbe::mem::CollSeq>> {
    let enc = p.db.enc;
    let c = p.db.get_coll_seq(enc, name);
    if c.is_none() {
        super::exprinfo::no_such_collation(p, name);
    }
    c
}

/// `sqlite3AddCollateType`
pub fn add_collate_type(p: &mut Parse, tok: &Token) {
    if p.new_table.is_none() || p.in_rename_object() {
        return;
    }
    let Some(z) = name_from_token(p, Some(tok)) else {
        return;
    };
    if locate_coll_seq(p, &z) {
        let t = p.new_table.as_deref_mut().expect("the new table");
        let i = t.n_col() - 1;
        t.cols[i].coll = Some(z.clone());
        t.cols[i].col_flags |= colflag::HASCOLL;
        for x in &mut t.indexes {
            if x.ai_column[0] as usize == i {
                x.coll[0] = z.clone();
                if let Some(d) = x.coll_dflt.first_mut() {
                    *d = false;
                }
            }
        }
    }
}

/// `sqlite3AddGenerated`
pub fn add_generated(p: &mut Parse, e: PExpr, ty: Option<&Token>) {
    let Some(t) = p.new_table.as_deref() else {
        return;
    };
    if p.e_parse_mode == super::parse::parse_mode::DECLARE_VTAB {
        p.error_msg("virtual tables cannot use computed columns");
        return;
    }
    let i = t.n_col() - 1;
    let mut e_type = colflag::VIRTUAL;
    let mut error = t.cols[i].i_dflt > 0;
    if !error {
        if let Some(ty) = ty {
            let z = p.text(ty);
            if ty.n == 7 && strnicmp(Some(b"virtual"), Some(z), 7) == 0 {
            } else if ty.n == 6 && strnicmp(Some(b"stored"), Some(z), 6) == 0 {
                e_type = colflag::STORED;
            } else {
                error = true;
            }
        }
    }
    if error {
        let n = bstr(&t.cols[i].name);
        p.error_msg(format!("error in generated column \"{n}\""));
        return;
    }
    let t = p.new_table.as_deref_mut().expect("the new table");
    if e_type == colflag::VIRTUAL {
        t.n_nv_col -= 1;
    }
    t.cols[i].col_flags |= e_type;
    t.tab_flags |= u32::from(e_type);
    if t.cols[i].col_flags & colflag::PRIMKEY != 0 {
        make_column_part_of_pk(p, i);
    }
    let mut e = e;
    if e.as_ref().is_some_and(|x| x.op == tk::ID) {
        e = Some(p_expr(p, tk::UPLUS, e, None));
    }
    let t = p.new_table.as_deref_mut().expect("the new table");
    if let Some(x) = e.as_deref_mut() {
        if x.op != tk::RAISE {
            x.aff_expr = t.cols[i].affinity;
        }
    }
    column_set_expr(t, i, e);
}

/// `sqlite3CreateForeignKey`: `from` (the last column when `None`)
/// references `to(to_cols)`.
pub fn create_foreign_key(
    p: &mut Parse,
    from: Option<Box<ExprList>>,
    to: &Token,
    to_cols: Option<Box<ExprList>>,
    flags_: i32,
) {
    let Some(t) = p.new_table.as_deref() else {
        return;
    };
    if p.e_parse_mode == super::parse::parse_mode::DECLARE_VTAB {
        return;
    }
    let n_col = match &from {
        None => {
            if let Some(tc) = &to_cols {
                if tc.a.len() != 1 {
                    let c = bstr(&t.cols[t.n_col() - 1].name);
                    let tn = bstr(p.text(to));
                    p.error_msg(format!(
                        "foreign key on {c} should reference only one column of table {tn}"
                    ));
                    return;
                }
            }
            1
        }
        Some(f) => {
            if to_cols.as_ref().is_some_and(|tc| tc.a.len() != f.a.len()) {
                p.error_msg(
                    "number of columns in foreign key does not match the number of columns in \
                     the referenced table",
                );
                return;
            }
            f.a.len()
        }
    };
    let raw = p.text(to);
    let z_to = dequote(raw).unwrap_or_else(|| raw.to_vec());
    let mut cols: Vec<(i32, Option<Vec<u8>>)> = Vec::with_capacity(n_col);
    match &from {
        None => cols.push((t.n_col() as i32 - 1, None)),
        Some(f) => {
            for it in &f.a {
                let name = it.z_ename.as_deref().unwrap_or_default();
                match t.cols.iter().position(|c| str_icmp(&c.name, name) == 0) {
                    Some(j) => cols.push((j as i32, None)),
                    None => {
                        p.error_msg(format!(
                            "unknown column \"{}\" in foreign key definition",
                            bstr(name)
                        ));
                        return;
                    }
                }
            }
        }
    }
    if let Some(tc) = &to_cols {
        for (i, it) in tc.a.iter().take(n_col).enumerate() {
            cols[i].1 = Some(it.z_ename.clone().unwrap_or_default());
        }
    }
    let fk = FKey {
        from: t.name.clone(),
        to: z_to.clone(),
        cols,
        is_deferred: 0,
        actions: [(flags_ & 0xff) as u8, ((flags_ >> 8) & 0xff) as u8],
    };
    if p.in_rename_object() {
        use super::rename::{key_name, key_opt_name};
        p.rename_token_map(key_name(&fk.to), to);
        if let Some(f) = &from {
            for (i, it) in f.a.iter().enumerate() {
                let to_key = &fk.cols[i] as *const (i32, Option<Vec<u8>>) as usize;
                p.rename_token_remap(to_key, key_opt_name(&it.z_ename));
            }
        }
        if let Some(tc) = &to_cols {
            for (i, it) in tc.a.iter().take(n_col).enumerate() {
                p.rename_token_remap(key_opt_name(&fk.cols[i].1), key_opt_name(&it.z_ename));
            }
        }
    }
    let t = p.new_table.as_deref().expect("the new table");
    let i_db = t.i_db;
    let from_name = t.name.clone();
    let t = p.new_table.as_deref_mut().expect("the new table");
    let TableKind::Ordinary { fkeys, .. } = &mut t.kind else {
        return;
    };
    let pos = fkeys.len();
    fkeys.push(fk);
    let h = &mut p.db.dbs[i_db].schema.fkey_hash;
    let mut chain = h.find(&z_to).cloned().unwrap_or_default();
    chain.insert(0, (from_name, pos));
    h.insert(&z_to, chain);
}

/// `sqlite3DeferForeignKey`
pub fn defer_foreign_key(p: &mut Parse, is_deferred: i32) {
    let Some(t) = p.new_table.as_deref_mut() else {
        return;
    };
    let TableKind::Ordinary { fkeys, .. } = &mut t.kind else {
        return;
    };
    if let Some(f) = fkeys.last_mut() {
        f.is_deferred = is_deferred as u8;
    }
}

/// `sqlite3FkDelete`'s part for the schema: forget the foreign keys of
/// table `t` (not linked into the schema) in `fkeyHash`.
pub fn fkey_unlink(db: &mut Connection, t: &Table) {
    let h = &mut db.dbs[t.i_db].schema.fkey_hash;
    for (pos, fk) in t.fkeys().iter().enumerate().rev() {
        let Some(chain) = h.find_mut(&fk.to) else {
            continue;
        };
        let Some(k) = chain
            .iter()
            .position(|(n, i)| *i == pos && str_icmp(n, &t.name) == 0)
        else {
            continue;
        };
        if k > 0 {
            chain.remove(k);
        } else {
            chain.remove(0);
            if chain.is_empty() {
                h.remove(&fk.to);
            }
        }
    }
}

/// `estimateTableWidth`
fn estimate_table_width(t: &mut Table) {
    let mut w: u64 = t.cols.iter().map(|c| u64::from(c.sz_est)).sum();
    if t.i_pkey < 0 {
        w += 1;
    }
    t.sz_tab_row = log_est(w * 4);
}

/// `estimateIndexWidth`
fn estimate_index_width(x: &mut Index, cols: &[Column]) {
    let w: u64 = x.ai_column[..usize::from(x.n_column)]
        .iter()
        .map(|&c| {
            if c < 0 {
                1
            } else {
                u64::from(cols[c as usize].sz_est)
            }
        })
        .sum();
    x.sz_idx_row = log_est(w * 4);
}

/// `hasColumn`
fn has_column(ai: &[i16], x: i16) -> bool {
    ai.contains(&x)
}

/// `isDupColumn`: whether column `i_col` of `pk` is among the first
/// `n_key` of `idx`.
fn is_dup_column(idx: &Index, n_key: usize, pk: &Index, i_col: usize) -> bool {
    let j = pk.ai_column[i_col];
    (0..n_key).any(|i| idx.ai_column[i] == j && str_icmp(&idx.coll[i], &pk.coll[i_col]) == 0)
}

/// `resizeIndexObject`
fn resize_index(x: &mut Index, n: usize) {
    let nc = usize::from(x.n_column);
    if nc >= n {
        return;
    }
    x.coll.truncate(nc);
    x.coll.resize(n, Vec::new());
    x.coll_dflt.truncate(nc);
    x.coll_dflt.resize(n, true);
    let nk = usize::from(x.n_key_col) + 1;
    x.ai_row_log_est.truncate(nk);
    x.ai_row_log_est.resize(n, 0);
    x.ai_column.truncate(nc);
    x.ai_column.resize(n, 0);
    x.sort_order.truncate(nc);
    x.sort_order.resize(n, 0);
    x.n_column = n as u16;
    x.is_resized = true;
}

/// `recomputeColumnsNotIndexed`
fn recompute_columns_not_indexed(x: &mut Index, cols: &[Column]) {
    let mut m: u64 = 0;
    for &c in x.ai_column[..usize::from(x.n_column)].iter().rev() {
        if c >= 0 && cols[c as usize].col_flags & colflag::VIRTUAL == 0 && c < 63 {
            m |= 1u64 << c;
        }
    }
    x.col_not_idxed = !m;
}

/// `sqlite3DefaultRowEst`
pub fn default_row_est(x: &mut Index, tab_row_log_est: &mut LogEst) {
    const A_VAL: [LogEst; 5] = [33, 32, 30, 28, 26];
    let nk = usize::from(x.n_key_col);
    let n_copy = A_VAL.len().min(nk);
    let mut v = *tab_row_log_est;
    if v < 99 {
        *tab_row_log_est = 99;
        v = 99;
    }
    if x.part_idx_where.is_some() {
        v -= 10;
    }
    x.ai_row_log_est[0] = v;
    x.ai_row_log_est[1..=n_copy].copy_from_slice(&A_VAL[..n_copy]);
    for i in n_copy + 1..=nk {
        x.ai_row_log_est[i] = 23;
    }
    if x.is_unique() {
        x.ai_row_log_est[nk] = 0;
    }
}

/// `sqlite3AllocateIndexObject`: an index of `n_col` columns.
fn allocate_index(n_col: usize) -> Index {
    Index {
        ai_column: vec![0; n_col],
        ai_row_log_est: vec![0; n_col + 1],
        sort_order: vec![0; n_col],
        coll: vec![Vec::new(); n_col],
        coll_dflt: vec![true; n_col],
        n_column: n_col as u16,
        n_key_col: n_col.saturating_sub(1) as u16,
        ..Default::default()
    }
}

/// `markExprListImmutable`
struct MarkImmutable;

impl Walker for MarkImmutable {
    fn expr(&mut self, e: &mut Expr) -> Wrc {
        e.vva_flags |= ep::VVA_IMMUTABLE;
        Wrc::Continue
    }

    /// (`sqlite3SelectWalkNoop`)
    fn select(&mut self, _s: &mut Select) -> Option<Wrc> {
        Some(Wrc::Continue)
    }
}

/// `sqlite3EndTable`: finish the new table (`cons`: the comma before the
/// table constraints; `end`: the closing parenthesis).
pub fn end_table(
    p: &mut Parse,
    cons: Option<Token>,
    end: Option<Token>,
    tab_opts: u32,
    mut select: Option<&mut Select>,
) {
    if end.is_none() && select.is_none() {
        return;
    }
    let Some(mut t) = p.new_table.take() else {
        return;
    };
    if select.is_none() && shadow_table_name(p.db, &t.name) {
        t.tab_flags |= tf::SHADOW;
    }
    if p.init_busy() {
        if select.is_some() || (!t.is_ordinary() && p.db.init.new_tnum != 0) {
            p.error_msg("");
            p.new_table = Some(t);
            return;
        }
        t.tnum = p.db.init.new_tnum;
        if t.tnum == 1 {
            t.tab_flags |= tf::READONLY;
        }
    }
    if tab_opts & tf::STRICT != 0 {
        t.tab_flags |= tf::STRICT;
        for ii in 0..t.cols.len() {
            let c = &t.cols[ii];
            if c.e_ctype == coltype::CUSTOM {
                let (tn, cn) = (bstr(&t.name), bstr(&c.name));
                let msg = if c.col_flags & colflag::HASTYPE != 0 {
                    format!(
                        "unknown datatype for {tn}.{cn}: \"{}\"",
                        bstr(column_type(c, b""))
                    )
                } else {
                    format!("missing datatype for {tn}.{cn}")
                };
                p.error_msg(msg);
                p.new_table = Some(t);
                return;
            } else if c.e_ctype == coltype::ANY {
                t.cols[ii].affinity = aff::BLOB;
            }
            let c = &t.cols[ii];
            if c.col_flags & colflag::PRIMKEY != 0
                && t.i_pkey != ii as i16
                && c.not_null == oe::NONE
            {
                t.cols[ii].not_null = oe::ABORT;
                t.tab_flags |= tf::HAS_NOT_NULL;
            }
        }
    }
    if tab_opts & tf::WITHOUT_ROWID != 0 {
        if t.tab_flags & tf::AUTOINCREMENT != 0 {
            p.error_msg("AUTOINCREMENT not allowed on WITHOUT ROWID tables");
            p.new_table = Some(t);
            return;
        }
        if t.tab_flags & tf::HAS_PRIMARY_KEY == 0 {
            let n = bstr(&t.name);
            p.error_msg(format!("PRIMARY KEY missing on table {n}"));
            p.new_table = Some(t);
            return;
        }
        t.tab_flags |= tf::WITHOUT_ROWID | tf::NO_VISIBLE_ROWID;
        p.new_table = Some(t);
        convert_to_without_rowid(p);
        t = p.new_table.take().expect("the new table");
    }
    if t.check.is_some() {
        let mut chk = t.check.take();
        resolve_self_reference(p, Some(&t), ncf::IS_CHECK, None, chk.as_deref_mut());
        if p.n_err > 0 {
            chk = None;
        } else if let Some(l) = chk.as_deref_mut() {
            walk_expr_list(&mut MarkImmutable, Some(l));
        }
        t.check = chk;
    }
    if t.tab_flags & tf::HAS_GENERATED != 0 {
        let mut n_ng = 0;
        for ii in 0..t.cols.len() {
            if t.cols[ii].col_flags & colflag::GENERATED != 0 {
                let i_dflt = usize::from(t.cols[ii].i_dflt);
                let mut x = match &mut t.kind {
                    TableKind::Ordinary { dflt: Some(l), .. } if i_dflt > 0 => {
                        l.a.get_mut(i_dflt - 1).and_then(|it| it.expr.take())
                    }
                    _ => None,
                };
                let err = resolve_self_reference(p, Some(&t), ncf::GEN_COL, x.as_deref_mut(), None);
                if let TableKind::Ordinary { dflt: Some(l), .. } = &mut t.kind {
                    if i_dflt > 0 {
                        l.a[i_dflt - 1].expr = x;
                    }
                }
                if err {
                    column_set_expr(&mut t, ii, Some(expr_alloc(tk::NULL, None, false)));
                }
            } else {
                n_ng += 1;
            }
        }
        if n_ng == 0 {
            p.error_msg("must have at least one non-generated column");
            p.new_table = Some(t);
            return;
        }
    }
    estimate_table_width(&mut t);
    let cols = t.cols.clone();
    for x in &mut t.indexes {
        estimate_index_width(x, &cols);
    }
    if !p.init_busy() {
        end_table_code(p, &mut t, select.as_deref_mut(), tab_opts, end);
        if p.n_err > 0 && select.is_some() {
            p.new_table = Some(t);
            return;
        }
    }
    if select.is_none() && t.is_ordinary() {
        let c = match cons {
            Some(c) if c.z.is_some() => c,
            _ => end.expect("the end"),
        };
        let off = 13 + c.z.unwrap_or(0) as i32 - p.s_name_token.z.unwrap_or(0) as i32;
        if let TableKind::Ordinary { add_col_offset, .. } = &mut t.kind {
            *add_col_offset = off;
        }
    }
    if p.init_busy() {
        let i_db = t.i_db;
        let name = t.name.clone();
        let is_seq = t.name == b"sqlite_sequence";
        let sch = &mut p.db.dbs[i_db].schema;
        sch.tbl_hash.insert(&name, *t);
        p.db.m_db_flags |= DBFLAG_SCHEMA_CHANGE;
        if is_seq {
            p.db.dbs[i_db].schema.seq_tab = Some(name);
        }
    } else {
        p.new_table = Some(t);
    }
}

/// The code `sqlite3EndTable` generates outside a schema read: fill a
/// CREATE TABLE ... AS SELECT's table, write the row reserved by
/// [`start_table`] in `sqlite_schema`, make `sqlite_sequence` if needed,
/// and reparse the schema.
fn end_table_code(
    p: &mut Parse,
    t: &mut Table,
    select: Option<&mut Select>,
    tab_opts: u32,
    end: Option<Token>,
) {
    let i_db = t.i_db;
    p.vdbe().add_op1(op::CLOSE, 0);
    let (z_type, z_type2) = if t.is_ordinary() {
        ("table", "TABLE")
    } else {
        ("view", "VIEW")
    };
    let has_select = select.is_some();
    if let Some(s) = select {
        if p.e_parse_mode != 0 {
            p.rc = ErrorCode::ERROR;
            p.n_err += 1;
            return;
        }
        let i_csr = p.n_tab;
        p.n_tab += 1;
        let reg_yield = p.n_mem + 1;
        let reg_rec = p.n_mem + 2;
        let reg_rowid = p.n_mem + 3;
        p.n_mem += 3;
        p.may_abort();
        let reg_root = p.cr_reg_root;
        let v = p.vdbe();
        v.add_op3(op::OPEN_WRITE, i_csr, reg_root, i_db as i32);
        v.change_p5(OPFLAG_P2ISREG);
        let addr_top = v.current_addr() + 1;
        v.add_op3(op::INIT_COROUTINE, reg_yield, 0, addr_top);
        if p.n_err > 0 {
            return;
        }
        let Some(sel_tab) = super::select_prep::result_set_of_select(p, s, aff::BLOB) else {
            return;
        };
        t.cols = sel_tab.cols;
        t.n_nv_col = t.cols.len() as i16;
        let mut dest =
            super::selectcode::SelectDest::new(super::selectcode::srt::COROUTINE, reg_yield);
        super::selectcode::select_code(p, s, &mut dest);
        if p.n_err > 0 {
            return;
        }
        p.vdbe().end_coroutine(reg_yield);
        p.clear_temp_reg_cache();
        p.vdbe().jump_here(addr_top - 1);
        let addr_ins_loop = p.vdbe().add_op1(op::YIELD, dest.i_sd_parm);
        p.vdbe()
            .add_op3(op::MAKE_RECORD, dest.i_sdst, dest.n_sdst, reg_rec);
        super::insert::table_affinity(p, t, 0);
        let v = p.vdbe();
        v.add_op2(op::NEW_ROWID, i_csr, reg_rowid);
        v.add_op3(op::INSERT, i_csr, reg_rec, reg_rowid);
        v.add_op2(op::GOTO, 0, addr_ins_loop);
        v.jump_here(addr_ins_loop);
        v.add_op1(op::CLOSE, i_csr);
    }
    let stmt: Vec<u8> = if has_select {
        create_table_stmt(t)
    } else {
        let end2 = if tab_opts != 0 {
            p.s_last_token
        } else {
            end.expect("the end")
        };
        let start = p.s_name_token.z.unwrap_or(0);
        let e = end2.z.unwrap_or(0);
        let mut n = e - start;
        if p.sql.get(e) != Some(&b';') {
            n += end2.n;
        }
        let mut z = format!("CREATE {z_type2} ").into_bytes();
        z.extend_from_slice(&p.sql[start..start + n]);
        z
    };
    let db_name = p.db.dbs[i_db].name.clone();
    let (reg_root, reg_rowid) = (p.cr_reg_root, p.cr_reg_rowid);
    let name = t.name.clone();
    nested_parse(
        p,
        "UPDATE %Q.sqlite_master SET type='%s', name=%Q, tbl_name=%Q, rootpage=#%d, sql=%Q WHERE rowid=#%d",
        &[
            Arg::from(db_name.as_str()),
            Arg::from(z_type),
            Arg::from(&name[..]),
            Arg::from(&name[..]),
            Arg::from(reg_root),
            Arg::from(&stmt[..]),
            Arg::from(reg_rowid),
        ],
    );
    change_cookie(p, i_db);
    if t.tab_flags & tf::AUTOINCREMENT != 0 && p.db.dbs[i_db].schema.seq_tab.is_none() {
        nested_parse(
            p,
            "CREATE TABLE %Q.sqlite_sequence(name,seq)",
            &[Arg::from(db_name.as_str())],
        );
    }
    let w = mprintf_internal(
        i64::MAX,
        b"tbl_name='%q' AND type!='trigger'",
        &[Arg::from(&name[..])],
    )
    .unwrap_or_default();
    let n_db = p.db.dbs.len();
    p.vdbe()
        .add_parse_schema_op(i_db as i32, Some(&String::from_utf8_lossy(&w)), 0, n_db);
    if t.tab_flags & tf::HAS_GENERATED != 0 {
        let q = mprintf_internal(
            i64::MAX,
            b"SELECT*FROM\"%w\".\"%w\"",
            &[Arg::from(db_name.as_str()), Arg::from(&name[..])],
        )
        .unwrap_or_default();
        p.vdbe().add_op4(op::SQL_EXEC, 0x0001, 0, 0, P4::Str(q));
    }
}

/// `identPut`: append identifier `z`, in double quotes unless it is made
/// of letters, digits and underscores, does not start with a digit and is
/// not a keyword.
fn ident_put(out: &mut Vec<u8>, z: &[u8]) {
    let j = z
        .iter()
        .position(|&c| !(c.is_ascii_alphanumeric() || c == b'_'))
        .unwrap_or(z.len());
    let need_quote = z.first().is_some_and(u8::is_ascii_digit)
        || crate::parse::keywords::keyword_code(&z[..j]) != crate::parse::Tk::Id
        || j < z.len()
        || j == 0;
    if need_quote {
        out.push(b'"');
    }
    for &c in z {
        out.push(c);
        if c == b'"' {
            out.push(b'"');
        }
    }
    if need_quote {
        out.push(b'"');
    }
}

/// `createTableStmt`: the CREATE TABLE statement recorded for a CREATE
/// TABLE ... AS SELECT.
fn create_table_stmt(t: &Table) -> Vec<u8> {
    let ident_len = |z: &[u8]| z.iter().filter(|&&c| c == b'"').count() + z.len() + 2;
    let mut n: usize = t.cols.iter().map(|c| ident_len(&c.name) + 5).sum();
    n += ident_len(&t.name);
    let (mut sep, sep2, end): (&[u8], &[u8], &[u8]) = if n < 50 {
        (b"", b",", b")")
    } else {
        (b"\n  ", b",\n  ", b"\n)")
    };
    let mut z = b"CREATE TABLE ".to_vec();
    ident_put(&mut z, &t.name);
    z.push(b'(');
    for c in &t.cols {
        z.extend_from_slice(sep);
        sep = sep2;
        ident_put(&mut z, &c.name);
        let ty: &[u8] = match c.affinity {
            aff::TEXT => b" TEXT",
            aff::NUMERIC | aff::FLEXNUM => b" NUM",
            aff::INTEGER => b" INT",
            aff::REAL => b" REAL",
            _ => b"",
        };
        z.extend_from_slice(ty);
    }
    z.extend_from_slice(end);
    z
}

/// `convertToWithoutRowidTable`
fn convert_to_without_rowid(p: &mut Parse) {
    let imposter = p.db.init.imposter_table != 0;
    let addr_cr_tab = p.cr_addr_cr_tab;
    if addr_cr_tab != 0 {
        if let Some(v) = p.v.as_deref_mut() {
            v.change_p3(addr_cr_tab, BLOBKEY as i32);
        }
    }
    let t = p.new_table.as_deref_mut().expect("the new table");
    if !imposter {
        for c in &mut t.cols {
            if c.col_flags & colflag::PRIMKEY != 0 && c.not_null == oe::NONE {
                c.not_null = oe::ABORT;
            }
        }
        t.tab_flags |= tf::HAS_NOT_NULL;
    }
    let pk_pos;
    if t.i_pkey >= 0 {
        let name = t.cols[t.i_pkey as usize].name.clone();
        let mut l = list_append(None, Some(expr_alloc(tk::ID, Some(&name), false)));
        l.a[0].sort_flags = p.i_pk_sort_order;
        let key_conf = t.key_conf;
        if p.e_parse_mode >= super::parse::parse_mode::RENAME {
            let to = super::rename::key_expr(l.a[0].expr.as_deref().expect("the column"));
            let from = super::rename::key_ipkey(t);
            if let Some(r) = p.rename.iter_mut().find(|r| r.p == from) {
                r.p = to;
            }
        }
        let t = p.new_table.as_deref_mut().expect("the new table");
        t.i_pkey = -1;
        create_index(
            p,
            None,
            None,
            None,
            Some(l),
            key_conf,
            None,
            None,
            0,
            false,
            idxtype::PRIMARYKEY,
        );
        let t = p.new_table.as_deref_mut().expect("the new table");
        if p.n_err > 0 {
            t.tab_flags &= !tf::WITHOUT_ROWID;
            return;
        }
        match t.primary_key_index() {
            Some(i) => pk_pos = i,
            None => return,
        }
    } else {
        let Some(i) = t.primary_key_index() else {
            return;
        };
        pk_pos = i;
        let pk = &mut t.indexes[i];
        let mut j = 1;
        for i in 1..usize::from(pk.n_key_col) {
            if is_dup_column(pk, j, pk, i) {
                pk.n_column -= 1;
            } else {
                pk.coll[j] = pk.coll[i].clone();
                let d = pk.coll_dflt.get(i).copied().unwrap_or(true);
                if let Some(x) = pk.coll_dflt.get_mut(j) {
                    *x = d;
                }
                pk.sort_order[j] = pk.sort_order[i];
                pk.ai_column[j] = pk.ai_column[i];
                j += 1;
            }
        }
        pk.n_key_col = j as u16;
    }
    let t = p.new_table.as_deref_mut().expect("the new table");
    {
        let pk = &mut t.indexes[pk_pos];
        pk.is_covering = true;
        if !imposter {
            pk.uniq_not_null = true;
        }
        pk.n_column = pk.n_key_col;
        // The PRIMARY KEY's own b-tree is the table's: skip the code that
        // would have made it.
        if pk.tnum > 0 {
            if let Some(v) = p.v.as_deref_mut() {
                v.change_opcode(pk.tnum as i32, op::GOTO);
            }
        }
        pk.tnum = t.tnum;
    }
    let pk = t.indexes[pk_pos].clone();
    let n_pk = usize::from(pk.n_key_col);
    for (k, x) in t.indexes.iter_mut().enumerate() {
        if k == pk_pos || x.is_primary_key() {
            continue;
        }
        let nk = usize::from(x.n_key_col);
        let n = (0..n_pk).filter(|&i| !is_dup_column(x, nk, &pk, i)).count();
        if n == 0 {
            x.n_column = x.n_key_col;
            continue;
        }
        resize_index(x, nk + n);
        let mut j = nk;
        for i in 0..n_pk {
            if !is_dup_column(x, nk, &pk, i) {
                x.ai_column[j] = pk.ai_column[i];
                x.coll[j] = pk.coll[i].clone();
                x.coll_dflt[j] = pk.coll_dflt.get(i).copied().unwrap_or(true);
                if pk.sort_order[i] != 0 {
                    x.b_asc_key_bug = true;
                }
                j += 1;
            }
        }
    }
    let n_extra = (0..t.cols.len())
        .filter(|&i| {
            !has_column(&pk.ai_column[..n_pk], i as i16)
                && t.cols[i].col_flags & colflag::VIRTUAL == 0
        })
        .count();
    let cols = t.cols.clone();
    let pk = &mut t.indexes[pk_pos];
    resize_index(pk, n_pk + n_extra);
    let mut j = n_pk;
    for (i, c) in cols.iter().enumerate() {
        if !has_column(&pk.ai_column[..j], i as i16) && c.col_flags & colflag::VIRTUAL == 0 {
            pk.ai_column[j] = i as i16;
            pk.coll[j] = column_coll(c).unwrap_or(BINARY).to_vec();
            pk.coll_dflt[j] = column_coll(c).is_none();
            j += 1;
        }
    }
    recompute_columns_not_indexed(pk, &cols);
}

/// Which table an index is for.
enum IdxTarget {
    /// `pParse->pNewTable`
    New,
    /// A table of the schema: its database and name.
    Schema(usize, Vec<u8>),
}

fn target_table<'t>(p: &'t mut Parse, tgt: &IdxTarget) -> Option<&'t mut Table> {
    match tgt {
        IdxTarget::New => p.new_table.as_deref_mut(),
        IdxTarget::Schema(i, n) => p.db.dbs[*i].schema.tbl_hash.find_mut(n),
    }
}

/// `sqlite3CreateIndex`: an index named `n1[.n2]` on `tbl_name` (the new
/// table when `None`, for a PRIMARY KEY or UNIQUE constraint) over `list`
/// (the last column when `None`).
#[allow(clippy::too_many_arguments)]
pub fn create_index(
    p: &mut Parse,
    n1: Option<&Token>,
    n2: Option<&Token>,
    tbl_name: Option<Box<SrcList>>,
    list: Option<Box<ExprList>>,
    on_error: u8,
    start: Option<&Token>,
    pi_where: PExpr,
    sort_order: i32,
    if_not_exist: bool,
    idx_type: u8,
) {
    let mut tgt: Option<IdxTarget> = None;
    create_index_inner(
        p,
        n1,
        n2,
        tbl_name,
        list,
        on_error,
        start,
        pi_where,
        sort_order,
        if_not_exist,
        idx_type,
        &mut tgt,
    );
    // Keep the REPLACE indexes at the end of the table's list.
    if let Some(tgt) = tgt {
        if let Some(t) = target_table(p, &tgt) {
            if let Some(k) = t.indexes.iter().position(|x| x.on_error == oe::REPLACE) {
                let mut k = k;
                while k + 1 < t.indexes.len() && t.indexes[k + 1].on_error != oe::REPLACE {
                    t.indexes.swap(k, k + 1);
                    k += 1;
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn create_index_inner(
    p: &mut Parse,
    n1: Option<&Token>,
    n2: Option<&Token>,
    mut tbl_name: Option<Box<SrcList>>,
    list: Option<Box<ExprList>>,
    on_error: u8,
    start: Option<&Token>,
    mut pi_where: PExpr,
    sort_order: i32,
    if_not_exist: bool,
    idx_type: u8,
    tgt_out: &mut Option<IdxTarget>,
) {
    if p.n_err > 0 {
        return;
    }
    if p.e_parse_mode == super::parse::parse_mode::DECLARE_VTAB && idx_type != idxtype::PRIMARYKEY {
        return;
    }
    if super::prepare::read_schema(p) != ErrorCode::OK {
        return;
    }
    if has_explicit_nulls(p, list.as_deref()) {
        return;
    }
    let mut name_tok: Option<Token> = None;
    let i_db;
    let tgt;
    let mut pk: Option<Index> = None;
    if let Some(tn) = tbl_name.as_deref_mut() {
        let Some((d, t)) = two_part_name(p, n1.expect("a name"), n2.expect("a name")) else {
            return;
        };
        name_tok = Some(t);
        let mut d = d;
        if !p.init_busy() {
            let found = super::delete::src_list_lookup(p, tn);
            if n2.expect("a name").n == 0 && found.is_some_and(|t| t.i_db == 1) {
                d = 1;
            }
        }
        let raw = p.text(&t).to_vec();
        let mut fix = DbFixer::new(p, d, "index", raw);
        fix.fix_src_list(Some(tn));
        let Some((ti, tname)) = locate_table_item(p, 0, &tn.a[0]) else {
            return;
        };
        let t = p.db.dbs[ti]
            .schema
            .tbl_hash
            .find(&tname)
            .expect("the table");
        if d == 1 && ti != 1 {
            let n = bstr(&t.name);
            p.error_msg(format!(
                "cannot create a TEMP index on non-TEMP table \"{n}\""
            ));
            return;
        }
        if !t.has_rowid() {
            pk = t.primary_key_index().map(|k| t.indexes[k].clone());
        }
        i_db = d;
        tgt = IdxTarget::Schema(ti, t.name.clone());
    } else {
        let Some(t) = p.new_table.as_deref() else {
            return;
        };
        i_db = t.i_db;
        tgt = IdxTarget::New;
    }
    let tab = target_table(p, &tgt).expect("the table").clone();
    *tgt_out = Some(match &tgt {
        IdxTarget::New => IdxTarget::New,
        IdxTarget::Schema(a, b) => IdxTarget::Schema(*a, b.clone()),
    });
    if is_sqlite_name(&tab.name) && !p.init_busy() && tbl_name.is_some() {
        p.error_msg(format!("table {} may not be indexed", bstr(&tab.name)));
        return;
    }
    if tab.is_view() {
        p.error_msg("views may not be indexed");
        return;
    }
    if tab.is_virtual() {
        p.error_msg("virtual tables may not be indexed");
        return;
    }
    let z_db_name = p.db.dbs[i_db].name.clone().into_bytes();
    let z_name: Vec<u8>;
    if let Some(nt) = &name_tok {
        let Some(n) = name_from_token(p, Some(nt)) else {
            return;
        };
        if check_object_name(p, &n, b"index", &tab.name) {
            return;
        }
        if !p.in_rename_object()
            && !p.init_busy()
            && find_table(p.db, &n, Some(&z_db_name)).is_some()
        {
            p.error_msg(format!("there is already a table named {}", bstr(&n)));
            return;
        }
        if !p.in_rename_object() && find_index(p.db, &n, Some(&z_db_name)).is_some() {
            if !if_not_exist {
                p.error_msg(format!("index {} already exists", bstr(&n)));
            } else if p.init_busy() {
                p.error_msg("");
            } else {
                p.code_verify_schema(i_db);
                force_not_read_only(p);
            }
            return;
        }
        z_name = n;
    } else {
        let n = tab.indexes.len() + 1;
        let mut z = if p.e_parse_mode != 0 {
            b"sqlite_butoindex_".to_vec()
        } else {
            b"sqlite_autoindex_".to_vec()
        };
        z.extend_from_slice(&tab.name);
        z.extend_from_slice(format!("_{n}").as_bytes());
        z_name = z;
    }
    if !p.in_rename_object() {
        use super::auth::{action, denied, schema_table_name};
        if denied(
            p,
            action::INSERT,
            Some(schema_table_name(i_db)),
            None,
            Some(&z_db_name),
        ) {
            return;
        }
        let code = if i_db == 1 {
            action::CREATE_TEMP_INDEX
        } else {
            action::CREATE_INDEX
        };
        if denied(p, code, Some(&z_name), Some(&tab.name), Some(&z_db_name)) {
            return;
        }
    }
    let mut list = match list {
        None => {
            let i = tab.n_col() - 1;
            if let Some(t) = target_table(p, &tgt) {
                t.cols[i].col_flags |= colflag::UNIQUE;
            }
            let mut l = list_append(
                None,
                Some(expr_alloc(tk::ID, Some(&tab.cols[i].name), false)),
            );
            set_sort_order(Some(&mut l), sort_order, so::UNDEFINED);
            l
        }
        Some(l) => {
            check_length(p, Some(&l), "index");
            if p.n_err > 0 {
                return;
            }
            l
        }
    };
    let n_extra_col = pk.as_ref().map_or(1, |k| usize::from(k.n_key_col));
    let mut x = allocate_index(list.a.len() + n_extra_col);
    x.name = z_name;
    x.table = tab.name.clone();
    x.on_error = on_error;
    x.uniq_not_null = on_error != oe::NONE;
    x.idx_type = idx_type;
    x.i_db = i_db;
    x.n_key_col = list.a.len() as u16;
    if pi_where.is_some() {
        resolve_self_reference(p, Some(&tab), ncf::PART_IDX, pi_where.as_deref_mut(), None);
        x.part_idx_where = pi_where.take();
    }
    let sort_mask: u8 = if p.db.dbs[i_db].file_format >= 4 {
        0xff
    } else {
        0
    };
    // (In a rename parse aColExpr takes the whole list, to keep its
    // tokens.)
    let mut list_taken = p.in_rename_object();
    let mut i = 0;
    while i < usize::from(x.n_key_col) {
        let e = list.a[i].expr.as_deref_mut().expect("an index column");
        string_to_id(e);
        resolve_self_reference(p, Some(&tab), ncf::IDX_EXPR, Some(e), None);
        if p.n_err > 0 {
            return;
        }
        let e = list.a[i].expr.as_deref().expect("an index column");
        let ce = skip_collate(e);
        let j: i16;
        if ce.op != tk::COLUMN {
            if matches!(tgt, IdxTarget::New) {
                p.error_msg("expressions prohibited in PRIMARY KEY and UNIQUE constraints");
                return;
            }
            if x.col_expr.is_none() {
                list_taken = true;
            }
            j = XN_EXPR;
            x.ai_column[i] = XN_EXPR;
            x.uniq_not_null = false;
            x.b_has_expr = true;
        } else {
            let mut jj = ce.i_column;
            if jj < 0 {
                jj = tab.i_pkey;
            } else {
                let c = &tab.cols[jj as usize];
                if c.not_null == 0 {
                    x.uniq_not_null = false;
                }
                if c.col_flags & colflag::VIRTUAL != 0 {
                    x.b_has_vcol = true;
                    x.b_has_expr = true;
                }
            }
            j = jj;
            x.ai_column[i] = jj;
        }
        let z_coll: Vec<u8> = if e.op == tk::COLLATE {
            e.token.clone().unwrap_or_default()
        } else if j >= 0 {
            column_coll(&tab.cols[j as usize])
                .unwrap_or(BINARY)
                .to_vec()
        } else {
            BINARY.to_vec()
        };
        if !p.init_busy() && !locate_coll_seq(p, &z_coll) {
            return;
        }
        x.coll_dflt[i] =
            e.op != tk::COLLATE && (j < 0 || column_coll(&tab.cols[j as usize]).is_none());
        x.coll[i] = z_coll;
        x.sort_order[i] = list.a[i].sort_flags & sort_mask;
        if list_taken && x.col_expr.is_none() {
            // (aColExpr takes the list; the loop goes on reading it.)
        }
        i += 1;
    }
    if list_taken {
        x.col_expr = Some(list);
    }
    let nk = usize::from(x.n_key_col);
    let mut i = nk;
    match &pk {
        Some(k) => {
            for jj in 0..usize::from(k.n_key_col) {
                if is_dup_column(&x, nk, k, jj) {
                    x.n_column -= 1;
                } else {
                    x.ai_column[i] = k.ai_column[jj];
                    x.coll[i] = k.coll[jj].clone();
                    x.coll_dflt[i] = k.coll_dflt.get(jj).copied().unwrap_or(true);
                    x.sort_order[i] = k.sort_order[jj];
                    i += 1;
                }
            }
        }
        None => {
            x.ai_column[i] = XN_ROWID;
            x.coll[i] = BINARY.to_vec();
        }
    }
    {
        let t = target_table(p, &tgt).expect("the table");
        default_row_est(&mut x, &mut t.n_row_log_est);
    }
    let tab_now = target_table(p, &tgt).expect("the table").clone();
    if p.new_table.is_none() {
        estimate_index_width(&mut x, &tab_now.cols);
    }
    recompute_columns_not_indexed(&mut x, &tab_now.cols);
    if tbl_name.is_some() && usize::from(x.n_column) >= tab_now.n_col() {
        x.is_covering = true;
        for j in 0..tab_now.n_col() {
            if j as i16 == tab_now.i_pkey {
                continue;
            }
            if table_column_to_index(&x, j as i16).is_some() {
                continue;
            }
            x.is_covering = false;
            break;
        }
    }
    if matches!(tgt, IdxTarget::New) {
        // A PRIMARY KEY or UNIQUE constraint that repeats an earlier one
        // makes no new index.
        let t = p.new_table.as_deref_mut().expect("the new table");
        let mut found = None;
        for old in &mut t.indexes {
            if old.n_key_col != x.n_key_col {
                continue;
            }
            let same = (0..nk).all(|k| {
                old.ai_column[k] == x.ai_column[k] && str_icmp(&old.coll[k], &x.coll[k]) == 0
            });
            if same {
                let mut conflict = false;
                if old.on_error != x.on_error {
                    if !(old.on_error == oe::DEFAULT || x.on_error == oe::DEFAULT) {
                        conflict = true;
                    }
                    if old.on_error == oe::DEFAULT {
                        old.on_error = x.on_error;
                    }
                }
                if idx_type == idxtype::PRIMARYKEY {
                    old.idx_type = idx_type;
                }
                found = Some(conflict);
                break;
            }
        }
        if let Some(conflict) = found {
            if conflict {
                p.error_msg("conflicting ON CONFLICT clauses specified");
            }
            if p.in_rename_object() {
                p.new_index.insert(0, Box::new(x));
            }
            return;
        }
    }
    if p.in_rename_object() {
        // (Neither linked nor coded.)
    } else if p.init_busy() {
        if tbl_name.is_some() {
            x.tnum = p.db.init.new_tnum;
            let dup = tab_now.indexes.iter().any(|o| o.tnum == x.tnum);
            if dup {
                p.error_msg("invalid rootpage");
                p.rc = crate::error::ErrorCode::CORRUPT;
                return;
            }
        }
        let tn = tab_now.name.clone();
        p.db.dbs[i_db].schema.idx_hash.insert(&x.name.clone(), tn);
        p.db.m_db_flags |= DBFLAG_SCHEMA_CHANGE;
    } else if tab_now.has_rowid() || tbl_name.is_some() {
        p.n_mem += 1;
        let i_mem = p.n_mem;
        super::delete::begin_write_operation(p, true, i_db);
        // An OP_Noop whose address is kept in the index's root page
        // number: if this is the PRIMARY KEY of a WITHOUT ROWID table,
        // convertToWithoutRowidTable makes it a jump over this code.
        x.tnum = p.vdbe().add_op0(op::NOOP) as u32;
        p.vdbe()
            .add_op3(op::CREATE_BTREE, i_db as i32, i_mem, BLOBKEY as i32);
        let stmt: Option<Vec<u8>> = match (start, &name_tok) {
            (Some(_), Some(nt)) => {
                let nz = nt.z.unwrap_or(0);
                let last = p.s_last_token;
                let mut n = last.z.unwrap_or(0) + last.n - nz;
                if n > 0 && p.sql.get(nz + n - 1) == Some(&b';') {
                    n -= 1;
                }
                let mut z = if on_error == oe::NONE {
                    b"CREATE INDEX ".to_vec()
                } else {
                    b"CREATE UNIQUE INDEX ".to_vec()
                };
                z.extend_from_slice(&p.sql[nz..nz + n]);
                Some(z)
            }
            _ => None,
        };
        let db_name = p.db.dbs[i_db].name.clone();
        nested_parse(
            p,
            "INSERT INTO %Q.sqlite_master VALUES('index',%Q,%Q,#%d,%Q);",
            &[
                Arg::from(db_name.as_str()),
                Arg::from(&x.name[..]),
                Arg::from(&tab_now.name[..]),
                Arg::from(i_mem),
                Arg::Str(stmt.as_deref()),
            ],
        );
        if tbl_name.is_some() {
            refill_index(p, &tab_now, &x, i_mem);
            change_cookie(p, i_db);
            let w = mprintf_internal(
                i64::MAX,
                b"name='%q' AND type='index'",
                &[Arg::from(&x.name[..])],
            )
            .unwrap_or_default();
            let n_db = p.db.dbs.len();
            let v = p.vdbe();
            v.add_parse_schema_op(i_db as i32, Some(&String::from_utf8_lossy(&w)), 0, n_db);
            v.add_op2(op::EXPIRE, 0, 1);
        }
        let addr = x.tnum as i32;
        p.vdbe().jump_here(addr);
    }
    if p.init_busy() || tbl_name.is_none() {
        let t = target_table(p, &tgt).expect("the table");
        t.indexes.insert(0, x);
    } else if p.in_rename_object() {
        p.new_index.insert(0, Box::new(x));
    }
}

/// `sqlite3CreateView`
#[allow(clippy::too_many_arguments)]
pub fn create_view(
    p: &mut Parse,
    begin: &Token,
    n1: &Token,
    n2: &Token,
    mut c_names: Option<Box<ExprList>>,
    select: Option<Box<Select>>,
    is_temp: bool,
    no_err: bool,
) {
    create_view_inner(p, begin, n1, n2, &c_names, select, is_temp, no_err);
    // create_view_fail:
    if p.in_rename_object() {
        super::rename::expr_list_unmap(p, c_names.as_deref_mut());
    }
}

#[allow(clippy::too_many_arguments)]
fn create_view_inner(
    p: &mut Parse,
    begin: &Token,
    n1: &Token,
    n2: &Token,
    c_names: &Option<Box<ExprList>>,
    select: Option<Box<Select>>,
    is_temp: bool,
    no_err: bool,
) {
    if p.n_var > 0 {
        p.error_msg("parameters are not allowed in views");
        return;
    }
    start_table(p, n1, n2, is_temp, true, false, no_err);
    if p.new_table.is_none() || p.n_err > 0 {
        return;
    }
    p.new_table.as_deref_mut().expect("the new table").tab_flags |= tf::NO_VISIBLE_ROWID;
    let Some((_, name)) = two_part_name(p, n1, n2) else {
        return;
    };
    let i_db = p.new_table.as_deref().expect("the new table").i_db;
    let raw = p.text(&name).to_vec();
    let Some(mut select) = select else { return };
    let mut fix = DbFixer::new(p, i_db, "view", raw);
    if fix.fix_select(Some(&mut select)) {
        return;
    }
    select.sel_flags |= sf::VIEW;
    let dup = if p.in_rename_object() {
        // (Kept as parsed: its tokens are mapped.)
        select
    } else {
        select_dup(&select, true)
    };
    let chk = c_names.as_deref().map(|l| list_dup_flags(l, true));
    let t = p.new_table.as_deref_mut().expect("the new table");
    t.kind = TableKind::View { select: Some(dup) };
    t.check = chk;
    // The end of the statement: the last token, or the ';'.
    let sql = p.sql.clone();
    let lt = p.s_last_token;
    let mut z_end = lt.z.unwrap_or(sql.len());
    if sql.get(z_end) != Some(&b';') {
        z_end += lt.n;
    }
    let b = begin.z.unwrap_or(0);
    let mut n = z_end - b;
    while n > 0 && is_space(sql[b + n - 1]) {
        n -= 1;
    }
    let s_end = Token::new(b + n - 1, 1);
    end_table(p, None, Some(s_end), 0, None);
}

/// `LOCATE_VIEW`: say "no such view".
pub const LOCATE_VIEW: u32 = 0x01;
/// `LOCATE_NOERR`: no error when there is no such table.
pub const LOCATE_NOERR: u32 = 0x02;

/// `sqlite3LocateTable`: the table `name` of database `z_db` (any, when
/// `None`), reading the schemas first if need be; with an error in `p`
/// when there is none (unless `LOCATE_NOERR`).  Its database and name.
pub fn locate_table(
    p: &mut Parse,
    flags_: u32,
    name: &[u8],
    z_db: Option<&[u8]>,
) -> Option<(usize, Vec<u8>)> {
    if p.db.m_db_flags & DBFLAG_SCHEMA_KNOWN_OK == 0
        && super::prepare::read_schema(p) != ErrorCode::OK
    {
        return None;
    }
    let no_vtab = p.prep_flags & crate::vdbe::api::prep::NO_VTAB != 0;
    match find_table_db(p.db, name, z_db) {
        Some((i, t)) if !(t.is_virtual() && no_vtab) => return Some((i, t.name.clone())),
        Some(_) => {}
        None => {
            if !no_vtab && !p.init_busy() {
                // An eponymous virtual table.
                let mut m = p.db.modules.find(name).cloned();
                if m.is_none() && strnicmp(Some(name), Some(b"pragma_"), 7) == 0 {
                    m = super::pragma_vtab::register(p.db, name);
                }
                if m.is_none() && strnicmp(Some(name), Some(b"json"), 4) == 0 {
                    m = super::json::vtab_register(p.db, name);
                }
                if m.is_none() && str_icmp(name, b"carray") == 0 {
                    m = super::carray::register(p.db);
                }
                if let Some(m) = m {
                    if super::vtab::eponymous_table_init(p, &m) {
                        return p.db.epo_tabs.find(name).map(|t| (0, t.name.clone()));
                    }
                }
            }
            if flags_ & LOCATE_NOERR != 0 {
                return None;
            }
            p.check_schema = true;
        }
    }
    let what = if flags_ & LOCATE_VIEW != 0 {
        "no such view"
    } else {
        "no such table"
    };
    let msg = match z_db {
        Some(d) => format!("{what}: {}.{}", bstr(d), bstr(name)),
        None => format!("{what}: {}", bstr(name)),
    };
    p.error_msg(msg);
    None
}

/// `sqlite3LocateTableItem`: the table a FROM-clause term names.
pub fn locate_table_item(p: &mut Parse, flags_: u32, item: &SrcItem) -> Option<(usize, Vec<u8>)> {
    let z_db = match &item.u4 {
        SrcU4::Schema(i) => Some(p.db.dbs[*i].name.clone().into_bytes()),
        SrcU4::Database(z) if !item.fg.fixed_schema => Some(z.clone()),
        _ => None,
    };
    let name = item.z_name.clone().unwrap_or_default();
    locate_table(p, flags_, &name, z_db.as_deref())
}

/// The database of a `VACUUM` in progress (`DBFLAG_Vacuum`).
pub fn in_vacuum(db: &Connection) -> bool {
    db.m_db_flags & DBFLAG_VACUUM != 0
}

/// `sqlite3UnlinkAndDeleteTable`: forget table `name` of database `i_db`
/// (after `DROP TABLE`), with its indexes and foreign keys.
pub fn unlink_and_delete_table(db: &mut Connection, i_db: usize, name: &[u8]) {
    if let Some(t) = db.dbs[i_db].schema.tbl_hash.remove(name) {
        for x in &t.indexes {
            db.dbs[i_db].schema.idx_hash.remove(&x.name);
        }
        fkey_unlink(db, &t);
    }
    db.m_db_flags |= crate::connection::DBFLAG_SCHEMA_CHANGE;
}

/// `sqlite3UnlinkAndDeleteIndex`: forget index `name` of database `i_db`
/// (after `DROP INDEX`).
pub fn unlink_and_delete_index(db: &mut Connection, i_db: usize, name: &[u8]) {
    let s = &mut db.dbs[i_db].schema;
    if let Some(tn) = s.idx_hash.remove(name) {
        if let Some(t) = s.tbl_hash.find_mut(&tn) {
            t.indexes.retain(|x| str_icmp(&x.name, name) != 0);
        }
    }
    db.m_db_flags |= crate::connection::DBFLAG_SCHEMA_CHANGE;
}

/// `sqlite3UnlinkAndDeleteTrigger`: forget trigger `name` of database
/// `i_db` (after `DROP TRIGGER`).
pub fn unlink_and_delete_trigger(db: &mut Connection, i_db: usize, name: &[u8]) {
    if let Some(tr) = db.dbs[i_db].schema.trig_hash.remove(name) {
        if tr.i_db == tr.i_tab_db {
            if let Some(t) = db.dbs[tr.i_tab_db].schema.tbl_hash.find_mut(&tr.table) {
                t.triggers.retain(|n| str_icmp(n, name) != 0);
            }
        }
    }
    db.m_db_flags |= crate::connection::DBFLAG_SCHEMA_CHANGE;
}

/// `sqlite3RootPageMoved`: auto-vacuum moved the b-tree rooted at `from`
/// of database `i_db` to `to`.
pub fn root_page_moved(db: &mut Connection, i_db: usize, from: u32, to: u32) {
    let s = &mut db.dbs[i_db].schema;
    let names: Vec<Vec<u8>> = s.tbl_hash.iter().map(|(k, _)| k.to_vec()).collect();
    for n in names {
        let t = s.tbl_hash.find_mut(&n).expect("a table");
        if t.tnum == from {
            t.tnum = to;
        }
        for x in &mut t.indexes {
            if x.tnum == from {
                x.tnum = to;
            }
        }
    }
}
