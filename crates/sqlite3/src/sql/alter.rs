//! ALTER TABLE (`alter.c`): the code generators.  Each rewrites the
//! `CREATE` statements kept in `sqlite_schema` with nested UPDATEs that call
//! the internal functions `sqlite_rename_table()`, `sqlite_drop_column()`
//! and the rest; those functions run when the program does, and come with
//! the SQL functions in Phase 7.

use super::ast::*;
use super::build::{
    change_cookie, check_object_name, find_index, find_table, locate_table_item, nested_parse,
};
use super::parse::Parse;
use super::resolve::{is_rowid, ncf, resolve_self_reference};
use super::schema::{colflag, tf, Table, TableKind};
use super::select::name_from_token;
use super::tk;
use crate::btree::meta;
use crate::parse::token::Tk;
use crate::parse::tokenize::get_token;
use crate::printf::Arg;
use crate::util::bstr::bstr;
use crate::util::ctype::{is_quote, is_space};
use crate::util::strings::strnicmp;
use crate::vdbe::exec::OPFLAG_SAVEPOSITION;
use crate::vdbe::mem::aff;
use crate::vdbe::opcodes::op;

/// `INITFLAG_AlterRename`
const INITFLAG_ALTER_RENAME: u16 = 0x0001;
/// `INITFLAG_AlterDrop`
const INITFLAG_ALTER_DROP: u16 = 0x0002;
/// `INITFLAG_AlterAdd`
const INITFLAG_ALTER_ADD: u16 = 0x0003;
/// `INITFLAG_AlterDropCons`
const INITFLAG_ALTER_DROP_CONS: u16 = 0x0004;

/// The table `item` names, with its database, cloned out of the schema.
fn locate(p: &mut Parse, item: &SrcItem) -> Option<(usize, Table)> {
    let (d, name) = locate_table_item(p, 0, item)?;
    let t = p.db.dbs[d].schema.tbl_hash.find(&name)?.clone();
    Some((d, t))
}

/// `isAlterableTable`: system tables may not be altered.  True on error.
/// (Eponymous and read-only shadow tables come with Phase 8.)
fn is_alterable_table(p: &mut Parse, tab: &Table) -> bool {
    if strnicmp(Some(&tab.name), Some(b"sqlite_"), 7) == 0 {
        p.error_msg(format!("table {} may not be altered", bstr(&tab.name)));
        return true;
    }
    false
}

/// `renameTestSchema`: code a check that the schemas of `z_db` and (unless
/// `b_temp`) TEMP still parse.
fn rename_test_schema(p: &mut Parse, z_db: &[u8], b_temp: bool, z_when: &str, b_no_dqs: bool) {
    p.col_names_set = true;
    nested_parse(
        p,
        "SELECT 1 FROM \"%w\".sqlite_master WHERE name NOT LIKE 'sqliteX_%%' ESCAPE 'X' AND sql NOT LIKE 'create virtual%%' AND sqlite_rename_test(%Q, sql, type, name, %d, %Q, %d)=NULL ",
        &[
            Arg::from(z_db),
            Arg::from(z_db),
            Arg::Int(i64::from(b_temp)),
            Arg::from(z_when),
            Arg::Int(i64::from(b_no_dqs)),
        ],
    );
    if !b_temp {
        nested_parse(
            p,
            "SELECT 1 FROM temp.sqlite_master WHERE name NOT LIKE 'sqliteX_%%' ESCAPE 'X' AND sql NOT LIKE 'create virtual%%' AND sqlite_rename_test(%Q, sql, type, name, 1, %Q, %d)=NULL ",
            &[
                Arg::from(z_db),
                Arg::from(z_when),
                Arg::Int(i64::from(b_no_dqs)),
            ],
        );
    }
}

/// `renameFixQuotes`: code the change of double-quoted strings in the
/// schemas to single-quoted ones.
fn rename_fix_quotes(p: &mut Parse, z_db: &[u8], b_temp: bool) {
    nested_parse(
        p,
        "UPDATE \"%w\".sqlite_master SET sql = sqlite_rename_quotefix(%Q, sql)WHERE name NOT LIKE 'sqliteX_%%' ESCAPE 'X' AND sql NOT LIKE 'create virtual%%'",
        &[Arg::from(z_db), Arg::from(z_db)],
    );
    if !b_temp {
        nested_parse(
            p,
            "UPDATE temp.sqlite_master SET sql = sqlite_rename_quotefix('temp', sql)WHERE name NOT LIKE 'sqliteX_%%' ESCAPE 'X' AND sql NOT LIKE 'create virtual%%'",
            &[],
        );
    }
}

/// `renameReloadSchema`: code the reading of database `i_db`'s schema (and
/// TEMP's) again.
fn rename_reload_schema(p: &mut Parse, i_db: usize, p5: u16) {
    if p.v.is_none() {
        return;
    }
    change_cookie(p, i_db);
    let n_db = p.db.dbs.len();
    let v = p.vdbe();
    v.add_parse_schema_op(i_db as i32, None, p5, n_db);
    if i_db != 1 {
        v.add_parse_schema_op(1, None, p5, n_db);
    }
}

/// `sqlite3AlterRenameTable`: ALTER TABLE `src` RENAME TO `name`.
pub fn rename_table(p: &mut Parse, src: &SrcList, name: &Token) {
    let Some((i_db, tab)) = locate(p, &src.a[0]) else {
        return;
    };
    let z_db = p.db.dbs[i_db].name.clone().into_bytes();
    let Some(z_name) = name_from_token(p, Some(name)) else {
        return;
    };
    // (sqlite3IsShadowTableOf: shadow tables come with Phase 8.)
    if find_table(p.db, &z_name, Some(&z_db)).is_some()
        || find_index(p.db, &z_name, Some(&z_db)).is_some()
    {
        p.error_msg(format!(
            "there is already another table or index with this name: {}",
            bstr(&z_name)
        ));
        return;
    }
    if is_alterable_table(p, &tab) || check_object_name(p, &z_name, b"table", &z_name) {
        return;
    }
    if tab.is_view() {
        p.error_msg(format!("view {} may not be altered", bstr(&tab.name)));
        return;
    }
    // (Virtual tables, and their xRename, come with Phase 8.)
    if tab.is_virtual() {
        p.not_yet("ALTER TABLE of a virtual table");
        return;
    }
    p.vdbe();
    p.may_abort();
    let z_tab = tab.name.clone();
    let n_tab_name = crate::utf::utf8_char_len(&z_tab, None);
    nested_parse(
        p,
        "UPDATE \"%w\".sqlite_master SET sql = sqlite_rename_table(%Q, type, name, sql, %Q, %Q, %d) WHERE (type!='index' OR tbl_name=%Q COLLATE nocase)AND   name NOT LIKE 'sqliteX_%%' ESCAPE 'X'",
        &[
            Arg::from(&z_db[..]),
            Arg::from(&z_db[..]),
            Arg::from(&z_tab[..]),
            Arg::from(&z_name[..]),
            Arg::Int(i64::from(i_db == 1)),
            Arg::from(&z_tab[..]),
        ],
    );
    nested_parse(
        p,
        "UPDATE %Q.sqlite_master SET tbl_name = %Q, name = CASE WHEN type='table' THEN %Q WHEN name LIKE 'sqliteX_autoindex%%' ESCAPE 'X'      AND type='index' THEN 'sqlite_autoindex_' || %Q || substr(name,%d+18) ELSE name END WHERE tbl_name=%Q COLLATE nocase AND (type='table' OR type='index' OR type='trigger');",
        &[
            Arg::from(&z_db[..]),
            Arg::from(&z_name[..]),
            Arg::from(&z_name[..]),
            Arg::from(&z_name[..]),
            Arg::Int(n_tab_name as i64),
            Arg::from(&z_tab[..]),
        ],
    );
    if find_table(p.db, b"sqlite_sequence", Some(&z_db)).is_some() {
        nested_parse(
            p,
            "UPDATE \"%w\".sqlite_sequence set name = %Q WHERE name = %Q",
            &[
                Arg::from(&z_db[..]),
                Arg::from(&z_name[..]),
                Arg::from(&z_tab[..]),
            ],
        );
    }
    if i_db != 1 {
        nested_parse(
            p,
            "UPDATE sqlite_temp_schema SET sql = sqlite_rename_table(%Q, type, name, sql, %Q, %Q, 1), tbl_name = CASE WHEN tbl_name=%Q COLLATE nocase AND   sqlite_rename_test(%Q, sql, type, name, 1, 'after rename', 0) THEN %Q ELSE tbl_name END WHERE type IN ('view', 'trigger')",
            &[
                Arg::from(&z_db[..]),
                Arg::from(&z_tab[..]),
                Arg::from(&z_name[..]),
                Arg::from(&z_tab[..]),
                Arg::from(&z_db[..]),
                Arg::from(&z_name[..]),
            ],
        );
    }
    rename_reload_schema(p, i_db, INITFLAG_ALTER_RENAME);
    rename_test_schema(p, &z_db, i_db == 1, "after rename", false);
}

/// `sqlite3ErrorIfNotEmpty`: code an error `z_err` if table `z_tab` of
/// `z_db` has rows.
fn error_if_not_empty(p: &mut Parse, z_db: &[u8], z_tab: &[u8], z_err: &str) {
    nested_parse(
        p,
        "SELECT raise(ABORT,%Q) FROM \"%w\".\"%w\"",
        &[Arg::from(z_err), Arg::from(z_db), Arg::from(z_tab)],
    );
}

/// `isRowidAlias`: `z_col` may not be "rowid" (or another of its names) in
/// a table with a rowid.  True on error.
fn is_rowid_alias(p: &mut Parse, tab: &Table, z_col: &[u8], z_op: &str) -> bool {
    if tab.has_rowid() && is_rowid(z_col) {
        p.error_msg(format!("cannot {z_op} rowid alias: {}", bstr(z_col)));
        return true;
    }
    false
}

/// `sqlite3AlterBeginAddColumn`: after ALTER TABLE `src` ADD, put a copy of
/// the table, named `sqlite_altertab_` and its name, in `p.new_table` for
/// the column definition to extend.
pub fn begin_add_column(p: &mut Parse, src: &SrcList) {
    let Some((i_db, tab)) = locate(p, &src.a[0]) else {
        return;
    };
    if tab.is_virtual() {
        p.error_msg("virtual tables may not be altered");
        return;
    }
    if tab.is_view() {
        p.error_msg("Cannot add a column to a view");
        return;
    }
    if is_alterable_table(p, &tab) {
        return;
    }
    p.may_abort();
    let mut name = b"sqlite_altertab_".to_vec();
    name.extend_from_slice(&tab.name);
    let cols = tab
        .cols
        .iter()
        .map(|c| {
            let mut c = c.clone();
            c.h_name = crate::util::strings::str_ihash(&c.name);
            c
        })
        .collect();
    let (dflt, add_col_offset) = match &tab.kind {
        TableKind::Ordinary {
            dflt,
            add_col_offset,
            ..
        } => (
            dflt.as_deref()
                .map(|l| super::expr::list_dup_flags(l, false)),
            *add_col_offset,
        ),
        _ => (None, 0),
    };
    // (A table made zeroed, as C's: no flags, and iPKey 0.)
    let t = Table {
        name,
        cols,
        n_tab_ref: 1,
        i_db,
        kind: TableKind::Ordinary {
            add_col_offset,
            fkeys: Vec::new(),
            dflt,
        },
        ..Default::default()
    };
    p.new_table = Some(Box::new(t));
}

/// `sqlite3AlterFinishAddColumn`: code ALTER TABLE ADD COLUMN, whose
/// definition is `col_def`, once `p.new_table` has the new column.
pub fn finish_add_column(p: &mut Parse, col_def: &Token) {
    if p.n_err > 0 {
        return;
    }
    let Some(new) = p.new_table.as_deref().cloned() else {
        return;
    };
    let i_db = new.i_db;
    let z_db = p.db.dbs[i_db].name.clone().into_bytes();
    let z_tab = new.name[16..].to_vec();
    let i_col = new.cols.len() - 1;
    let col = new.cols[i_col].clone();
    let mut dflt = new.column_expr(i_col).cloned();
    let tab = find_table(p.db, &z_tab, Some(&z_db))
        .cloned()
        .expect("the table altered");
    if col.col_flags & colflag::PRIMKEY != 0 {
        p.error_msg("Cannot add a PRIMARY KEY column");
        return;
    }
    if !new.indexes.is_empty() {
        p.error_msg("Cannot add a UNIQUE column");
        return;
    }
    if is_rowid_alias(p, &tab, &col.name, "add") {
        return;
    }
    if col.col_flags & colflag::GENERATED == 0 {
        if dflt
            .as_ref()
            .is_some_and(|d| d.left.as_deref().is_some_and(|l| l.op == tk::NULL))
        {
            dflt = None;
        }
        if p.db.flags & crate::connection::flags::FOREIGN_KEYS != 0
            && !new.fkeys().is_empty()
            && dflt.is_some()
        {
            error_if_not_empty(
                p,
                &z_db,
                &z_tab,
                "Cannot add a REFERENCES column with non-NULL default value",
            );
        }
        if col.not_null != 0 && dflt.is_none() {
            error_if_not_empty(
                p,
                &z_db,
                &z_tab,
                "Cannot add a NOT NULL column with default value NULL",
            );
        }
        if let Some(d) = &dflt {
            if super::exprcode::value_from_expr_top(d, crate::utf::Encoding::Utf8, aff::BLOB)
                .is_none()
            {
                error_if_not_empty(
                    p,
                    &z_db,
                    &z_tab,
                    "Cannot add a column with non-constant default",
                );
            }
        }
    } else if col.col_flags & colflag::STORED != 0 {
        error_if_not_empty(p, &z_db, &z_tab, "cannot add a STORED column");
    }
    // Modify the CREATE TABLE statement.
    let mut z_col = p.text(col_def).to_vec();
    if let Some(n) = z_col.iter().position(|&c| c == 0) {
        z_col.truncate(n);
    }
    while z_col.len() > 1 && matches!(z_col.last(), Some(&c) if c == b';' || is_space(c)) {
        z_col.pop();
    }
    let off = match &new.kind {
        TableKind::Ordinary { add_col_offset, .. } => *add_col_offset,
        _ => 0,
    };
    nested_parse(
        p,
        "UPDATE \"%w\".sqlite_master SET sql = printf('%%.%ds, ',sql) || %Q || substr(sql,1+length(printf('%%.%ds',sql))) WHERE type = 'table' AND name = %Q",
        &[
            Arg::from(&z_db[..]),
            Arg::Int(i64::from(off)),
            Arg::from(&z_col[..]),
            Arg::Int(i64::from(off)),
            Arg::from(&z_tab[..]),
        ],
    );
    p.vdbe();
    let r1 = p.get_temp_reg();
    let v = p.vdbe();
    v.add_op3(op::READ_COOKIE, i_db as i32, r1, meta::FILE_FORMAT as i32);
    v.uses_btree(i_db);
    v.add_op2(op::ADD_IMM, r1, -2);
    let a = v.current_addr();
    v.add_op2(op::IF_POS, r1, a + 2);
    v.add_op3(op::SET_COOKIE, i_db as i32, meta::FILE_FORMAT as i32, 3);
    p.release_temp_reg(r1);
    rename_reload_schema(p, i_db, INITFLAG_ALTER_ADD);
    if new.check.is_some()
        || (col.not_null != 0 && col.col_flags & colflag::GENERATED != 0)
        || tab.tab_flags & tf::STRICT != 0
    {
        p.col_names_set = true;
        // (The check reads the eponymous virtual table
        // pragma_quick_check, which comes with Phase 8.)
        p.not_yet("ALTER TABLE ADD COLUMN checked by pragma_quick_check");
    }
}

/// `isRealTable`: `iOp` (0 rename columns, 1 drop column, 2 edit
/// constraints) is not for views or virtual tables.  True on error.
fn is_real_table(p: &mut Parse, tab: &Table, i_op: usize) -> bool {
    let z_type = if tab.is_virtual() {
        "virtual table"
    } else if tab.is_view() {
        "view"
    } else {
        return false;
    };
    const MSG: [&str; 3] = [
        "rename columns of",
        "drop column from",
        "edit constraints of",
    ];
    p.error_msg(format!(
        "cannot {} {z_type} \"{}\"",
        MSG[i_op],
        bstr(&tab.name)
    ));
    true
}

/// `sqlite3AlterRenameColumn`: ALTER TABLE `src` RENAME COLUMN `old` TO
/// `new`.
pub fn rename_column(p: &mut Parse, src: &SrcList, old: &Token, new: &Token) {
    let Some((i_schema, tab)) = locate(p, &src.a[0]) else {
        return;
    };
    if is_alterable_table(p, &tab) || is_real_table(p, &tab, 0) {
        return;
    }
    let z_db = p.db.dbs[i_schema].name.clone().into_bytes();
    let Some(z_old) = name_from_token(p, Some(old)) else {
        return;
    };
    let Some(i_col) = tab.column_index(&z_old) else {
        let t = p.text(old).to_vec();
        p.error_msg(format!("no such column: \"{}\"", bstr(&t)));
        return;
    };
    rename_test_schema(p, &z_db, i_schema == 1, "", false);
    rename_fix_quotes(p, &z_db, i_schema == 1);
    p.may_abort();
    let Some(z_new) = name_from_token(p, Some(new)) else {
        return;
    };
    if is_rowid_alias(p, &tab, &z_old, "rename from")
        || is_rowid_alias(p, &tab, &z_new, "rename to")
    {
        return;
    }
    // (C's sqlite3Isquote() is its character-class bit, 0x80, not 1.)
    let b_quote = if is_quote(p.text(new)[0]) { 0x80 } else { 0 };
    nested_parse(
        p,
        "UPDATE \"%w\".sqlite_master SET sql = sqlite_rename_column(sql, type, name, %Q, %Q, %d, %Q, %d, %d) WHERE name NOT LIKE 'sqliteX_%%' ESCAPE 'X'  AND (type != 'index' OR tbl_name = %Q)",
        &[
            Arg::from(&z_db[..]),
            Arg::from(&z_db[..]),
            Arg::from(&tab.name[..]),
            Arg::Int(i_col as i64),
            Arg::from(&z_new[..]),
            Arg::Int(b_quote),
            Arg::Int(i64::from(i_schema == 1)),
            Arg::from(&tab.name[..]),
        ],
    );
    nested_parse(
        p,
        "UPDATE temp.sqlite_master SET sql = sqlite_rename_column(sql, type, name, %Q, %Q, %d, %Q, %d, 1) WHERE type IN ('trigger', 'view')",
        &[
            Arg::from(&z_db[..]),
            Arg::from(&tab.name[..]),
            Arg::Int(i_col as i64),
            Arg::from(&z_new[..]),
            Arg::Int(b_quote),
        ],
    );
    rename_reload_schema(p, i_schema, INITFLAG_ALTER_RENAME);
    rename_test_schema(p, &z_db, i_schema == 1, "after rename", true);
}

/// `sqlite3AlterDropColumn`: ALTER TABLE `src` DROP COLUMN `name`.
pub fn drop_column(p: &mut Parse, src: &SrcList, name: &Token) {
    let Some((i_db, tab)) = locate(p, &src.a[0]) else {
        return;
    };
    if is_alterable_table(p, &tab) || is_real_table(p, &tab, 1) {
        return;
    }
    let Some(z_col) = name_from_token(p, Some(name)) else {
        return;
    };
    let Some(i_col) = tab.column_index(&z_col) else {
        let t = p.text(name).to_vec();
        p.error_msg(format!("no such column: \"{}\"", bstr(&t)));
        return;
    };
    if is_rowid_alias(p, &tab, &z_col, "drop") {
        return;
    }
    let cf = tab.cols[i_col].col_flags;
    if cf & (colflag::PRIMKEY | colflag::UNIQUE) != 0 {
        let what = if cf & colflag::PRIMKEY != 0 {
            "PRIMARY KEY"
        } else {
            "UNIQUE"
        };
        p.error_msg(format!("cannot drop {what} column: \"{}\"", bstr(&z_col)));
        return;
    }
    if tab.cols.len() <= 1 {
        p.error_msg(format!(
            "cannot drop column \"{}\": no other columns exist",
            bstr(&z_col)
        ));
        return;
    }
    let z_db = p.db.dbs[i_db].name.clone().into_bytes();
    rename_test_schema(p, &z_db, i_db == 1, "", false);
    rename_fix_quotes(p, &z_db, i_db == 1);
    nested_parse(
        p,
        "UPDATE \"%w\".sqlite_master SET sql = sqlite_drop_column(%d, sql, %d) WHERE (type=='table' AND tbl_name=%Q COLLATE nocase)",
        &[
            Arg::from(&z_db[..]),
            Arg::Int(i_db as i64),
            Arg::Int(i_col as i64),
            Arg::from(&tab.name[..]),
        ],
    );
    rename_reload_schema(p, i_db, INITFLAG_ALTER_DROP);
    rename_test_schema(p, &z_db, i_db == 1, "after drop column", true);
    // Edit the rows of the table.
    if p.n_err == 0 && cf & colflag::VIRTUAL == 0 {
        let i_cur = p.n_tab;
        p.n_tab += 1;
        p.open_table(i_cur, i_db, &tab, op::OPEN_WRITE);
        let addr = p.vdbe().add_op1(op::REWIND, i_cur);
        p.n_mem += 1;
        let reg = p.n_mem;
        let mut pk = None;
        let mut n_field = 0i32;
        if tab.has_rowid() {
            p.vdbe().add_op2(op::ROWID, i_cur, reg);
            p.n_mem += tab.cols.len() as i32;
        } else {
            let x = tab.indexes[tab.primary_key_index().expect("a primary key")].clone();
            p.n_mem += i32::from(x.n_column);
            for i in 0..i32::from(x.n_key_col) {
                p.vdbe().add_op3(op::COLUMN, i_cur, i, reg + i + 1);
            }
            n_field = i32::from(x.n_key_col);
            pk = Some(x);
        }
        p.n_mem += 1;
        let reg_rec = p.n_mem;
        for i in 0..tab.cols.len() {
            if i == i_col || tab.cols[i].col_flags & colflag::VIRTUAL != 0 {
                continue;
            }
            let reg_out = if let Some(x) = &pk {
                let pos = |c: usize| {
                    super::schema::table_column_to_index(x, c as i16).map_or(-1, |k| k as i32)
                };
                let (i_pos, i_col_pos) = (pos(i), pos(i_col));
                if i_pos < i32::from(x.n_key_col) {
                    continue;
                }
                reg + 1 + i_pos - i32::from(i_pos > i_col_pos)
            } else {
                reg + 1 + n_field
            };
            if i as i16 == tab.i_pkey {
                p.vdbe().add_op2(op::NULL, 0, reg_out);
            } else {
                // (A REAL column is read as NUMERIC, so that a value stored
                // as an integer stays one.)
                let mut t = tab.clone();
                if t.cols[i].affinity == aff::REAL {
                    t.cols[i].affinity = aff::NUMERIC;
                }
                super::exprcode::code_get_column_of_table(p, &t, i_cur, i as i32, reg_out);
            }
            n_field += 1;
        }
        if n_field == 0 {
            p.n_mem += 1;
            p.vdbe().add_op2(op::NULL, 0, reg + 1);
            n_field = 1;
        }
        let v = p.vdbe();
        v.add_op3(op::MAKE_RECORD, reg + 1, n_field, reg_rec);
        if let Some(x) = &pk {
            v.add_op4_int(
                op::IDX_INSERT,
                i_cur,
                reg_rec,
                reg + 1,
                i32::from(x.n_key_col),
            );
        } else {
            v.add_op3(op::INSERT, i_cur, reg_rec, reg);
        }
        v.change_p5(OPFLAG_SAVEPOSITION);
        v.add_op2(op::NEXT, i_cur, addr + 1);
        v.jump_here(addr);
    }
}

/// `alterFindCol`: the column `col` of `tab`.
fn alter_find_col(p: &mut Parse, tab: &Table, col: &Token) -> Option<usize> {
    let z = name_from_token(p, Some(col))?;
    let i = tab.column_index(&z);
    if i.is_none() {
        p.error_msg(format!("no such column: {}", bstr(&z)));
    }
    i
}

/// `alterFindTable`: the table `src` names, if its constraints may be
/// edited.
fn alter_find_table(p: &mut Parse, src: &SrcList) -> Option<(usize, Table)> {
    let (i_db, tab) = locate(p, &src.a[0])?;
    if is_real_table(p, &tab, 2) || is_alterable_table(p, &tab) {
        return None;
    }
    Some((i_db, tab))
}

/// `sqlite3AlterDropConstraint`: ALTER TABLE `src` DROP CONSTRAINT `cons`,
/// or (with `col`) ALTER COLUMN `col` DROP NOT NULL.
pub fn drop_constraint(p: &mut Parse, src: &SrcList, cons: Option<&Token>, col: Option<&Token>) {
    let Some((i_db, tab)) = alter_find_table(p, src) else {
        return;
    };
    let z_db = p.db.dbs[i_db].name.clone().into_bytes();
    let z_arg = if let Some(c) = cons {
        let z = name_from_token(p, Some(c));
        crate::printf::mprintf_internal(i64::MAX, b"%Q", &[Arg::Str(z.as_deref())])
            .unwrap_or_default()
    } else {
        let Some(i) = alter_find_col(p, &tab, col.expect("a column")) else {
            return;
        };
        i.to_string().into_bytes()
    };
    nested_parse(
        p,
        "UPDATE \"%w\".sqlite_master SET sql = sqlite_drop_constraint(sql, %s) WHERE type='table' AND tbl_name=%Q COLLATE nocase",
        &[
            Arg::from(&z_db[..]),
            Arg::from(&z_arg[..]),
            Arg::from(&tab.name[..]),
        ],
    );
    rename_reload_schema(p, i_db, INITFLAG_ALTER_DROP_CONS);
}

/// `alterRtrimConstraint`: the length of the constraint text `cons`,
/// without the spaces and `--` comments that end it.
fn alter_rtrim_constraint(cons: &[u8]) -> usize {
    let end = cons.iter().position(|&c| c == 0).unwrap_or(cons.len());
    let z = &cons[..end];
    let (mut off, mut i_end) = (0, 0);
    while off < z.len() {
        let (n, t) = get_token(&z[off..]);
        if t == Tk::Illegal {
            break;
        }
        if t != Tk::Space && (t != Tk::Comment || z[off] != b'-') {
            i_end = off + n;
        }
        off += n;
    }
    i_end
}

/// The text of the constraint that starts at `first` and ends before the
/// last token read.
fn constraint_text(p: &Parse, first: &Token) -> Vec<u8> {
    let start = first.z.unwrap_or(0);
    let end = p.s_last_token.z.unwrap_or(p.sql.len()).max(start);
    let cons = &p.sql[start..end];
    cons[..alter_rtrim_constraint(cons)].to_vec()
}

/// `sqlite3AlterSetNotNull`: ALTER TABLE `src` ALTER COLUMN `col` SET NOT
/// NULL, whose constraint starts at `first`.
pub fn set_not_null(p: &mut Parse, src: &SrcList, col: &Token, first: &Token) {
    let Some((i_db, tab)) = alter_find_table(p, src) else {
        return;
    };
    let Some(i_col) = alter_find_col(p, &tab, col) else {
        return;
    };
    let z_db = p.db.dbs[i_db].name.clone().into_bytes();
    let cons = constraint_text(p, first);
    let col_text = p.text(col).to_vec();
    nested_parse(
        p,
        "SELECT sqlite_fail('constraint failed', %d) FROM %Q.%Q AS x WHERE x.%.*s IS NULL",
        &[
            Arg::Int(i64::from(crate::error::ErrorCode::CONSTRAINT.0)),
            Arg::from(&z_db[..]),
            Arg::from(&tab.name[..]),
            Arg::Int(col_text.len() as i64),
            Arg::from(&col_text[..]),
        ],
    );
    nested_parse(
        p,
        "UPDATE \"%w\".sqlite_master SET sql = sqlite_add_constraint(sqlite_drop_constraint(sql, %d), %.*Q, %d) WHERE type='table' AND tbl_name=%Q COLLATE nocase",
        &[
            Arg::from(&z_db[..]),
            Arg::Int(i_col as i64),
            Arg::Int(cons.len() as i64),
            Arg::from(&cons[..]),
            Arg::Int(i_col as i64),
            Arg::from(&tab.name[..]),
        ],
    );
    rename_reload_schema(p, i_db, INITFLAG_ALTER_DROP_CONS);
}

/// `sqlite3AlterAddConstraint`: ALTER TABLE `src` ADD [CONSTRAINT `name`]
/// CHECK(`expr`), whose constraint starts at `first` and whose
/// expression's text is `z_expr`.
pub fn add_constraint(
    p: &mut Parse,
    src: &SrcList,
    first: &Token,
    name: Option<&Token>,
    z_expr: (usize, usize),
    mut expr: Option<Box<Expr>>,
) {
    let Some((i_db, tab)) = alter_find_table(p, src) else {
        return;
    };
    if resolve_self_reference(p, Some(&tab), ncf::IS_CHECK, expr.as_deref_mut(), None) {
        return;
    }
    drop(expr);
    let z_db = p.db.dbs[i_db].name.clone().into_bytes();
    if let Some(n) = name {
        let z_name = name_from_token(p, Some(n));
        nested_parse(
            p,
            "SELECT sqlite_fail('constraint %q already exists', %d) FROM \"%w\".sqlite_master WHERE type='table' AND tbl_name=%Q COLLATE nocase AND sqlite_find_constraint(sql, %Q)",
            &[
                Arg::Str(z_name.as_deref()),
                Arg::Int(i64::from(crate::error::ErrorCode::ERROR.0)),
                Arg::from(&z_db[..]),
                Arg::from(&tab.name[..]),
                Arg::Str(z_name.as_deref()),
            ],
        );
    }
    let e_text = p.sql[z_expr.0..z_expr.0 + z_expr.1].to_vec();
    nested_parse(
        p,
        "SELECT sqlite_fail('constraint failed', %d) FROM %Q.%Q WHERE (%.*s) IS FALSE",
        &[
            Arg::Int(i64::from(crate::error::ErrorCode::CONSTRAINT.0)),
            Arg::from(&z_db[..]),
            Arg::from(&tab.name[..]),
            Arg::Int(e_text.len() as i64),
            Arg::from(&e_text[..]),
        ],
    );
    let cons = constraint_text(p, first);
    nested_parse(
        p,
        "UPDATE \"%w\".sqlite_master SET sql = sqlite_add_constraint(sql, %.*Q, -1) WHERE type='table' AND tbl_name=%Q COLLATE nocase",
        &[
            Arg::from(&z_db[..]),
            Arg::Int(cons.len() as i64),
            Arg::from(&cons[..]),
            Arg::from(&tab.name[..]),
        ],
    );
    rename_reload_schema(p, i_db, INITFLAG_ALTER_DROP_CONS);
}
