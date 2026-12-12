//! The in-memory schema: tables, columns, indexes, foreign keys and
//! triggers (`Table`, `Column`, `Index`, `FKey`, `Trigger`, `TriggerStep`
//! and `Schema` of `sqliteInt.h`), and the lookups of `build.c` and
//! `callback.c` over them.
//!
//! C links these objects with pointers.  Here the schema owns its tables
//! (in [`Schema::tbl_hash`]) and triggers; a table owns its indexes and
//! foreign keys; the other links are names: an index's table, a table's
//! triggers, the foreign keys that refer to a table.  The hash tables are
//! [`Hash`](struct@crate::hash::Hash), C's own, so they iterate in C's order.

use crate::hash::Hash;
pub use crate::util::strings::str_ihash;
use crate::util::strings::{str_icmp, strnicmp};
use crate::vdbe::mem::aff;

use super::ast::*;

/// The page number of a b-tree root (`Pgno`).
pub type Pgno = u32;
/// A logarithmic estimate (`LogEst`).
pub type LogEst = i16;

/// `TF_*`: table flags.
pub mod tf {
    #![allow(missing_docs)]
    pub const READONLY: u32 = 0x0000_0001;
    pub const HAS_HIDDEN: u32 = 0x0000_0002;
    pub const HAS_PRIMARY_KEY: u32 = 0x0000_0004;
    pub const AUTOINCREMENT: u32 = 0x0000_0008;
    pub const HAS_STAT1: u32 = 0x0000_0010;
    pub const HAS_VIRTUAL: u32 = 0x0000_0020;
    pub const HAS_STORED: u32 = 0x0000_0040;
    pub const HAS_GENERATED: u32 = 0x0000_0060;
    pub const WITHOUT_ROWID: u32 = 0x0000_0080;
    pub const MAYBE_REANALYZE: u32 = 0x0000_0100;
    pub const NO_VISIBLE_ROWID: u32 = 0x0000_0200;
    pub const OOO_HIDDEN: u32 = 0x0000_0400;
    pub const HAS_NOT_NULL: u32 = 0x0000_0800;
    pub const SHADOW: u32 = 0x0000_1000;
    pub const HAS_STAT4: u32 = 0x0000_2000;
    pub const EPHEMERAL: u32 = 0x0000_4000;
    pub const EPONYMOUS: u32 = 0x0000_8000;
    pub const STRICT: u32 = 0x0001_0000;
    pub const IMPOSTER: u32 = 0x0002_0000;
}

/// `COLFLAG_*`: column flags.
pub mod colflag {
    #![allow(missing_docs)]
    pub const PRIMKEY: u16 = 0x0001;
    pub const HIDDEN: u16 = 0x0002;
    pub const HASTYPE: u16 = 0x0004;
    pub const UNIQUE: u16 = 0x0008;
    pub const SORTERREF: u16 = 0x0010;
    pub const VIRTUAL: u16 = 0x0020;
    pub const STORED: u16 = 0x0040;
    pub const NOTAVAIL: u16 = 0x0080;
    pub const BUSY: u16 = 0x0100;
    pub const HASCOLL: u16 = 0x0200;
    pub const NOEXPAND: u16 = 0x0400;
    pub const GENERATED: u16 = 0x0060;
    pub const NOINSERT: u16 = 0x0062;
}

/// `COLTYPE_*`: the standard column types (STRICT tables).
pub mod coltype {
    #![allow(missing_docs)]
    pub const CUSTOM: u8 = 0;
    pub const ANY: u8 = 1;
    pub const BLOB: u8 = 2;
    pub const INT: u8 = 3;
    pub const INTEGER: u8 = 4;
    pub const REAL: u8 = 5;
    pub const TEXT: u8 = 6;
}

/// `sqlite3StdType`: the names of the standard types (`COLTYPE_ANY` on).
pub const STD_TYPE: [&[u8]; 6] = [b"ANY", b"BLOB", b"INT", b"INTEGER", b"REAL", b"TEXT"];
/// `sqlite3StdTypeAffinity`
pub const STD_TYPE_AFFINITY: [u8; 6] = [
    aff::NUMERIC,
    aff::BLOB,
    aff::INTEGER,
    aff::INTEGER,
    aff::REAL,
    aff::TEXT,
];

/// `TABTYP_*`
pub mod tabtyp {
    #![allow(missing_docs)]
    pub const NORM: u8 = 0;
    pub const VTAB: u8 = 1;
    pub const VIEW: u8 = 2;
}

/// `SQLITE_IDXTYPE_*`
pub mod idxtype {
    #![allow(missing_docs)]
    pub const APPDEF: u8 = 0;
    pub const UNIQUE: u8 = 1;
    pub const PRIMARYKEY: u8 = 2;
    pub const IPK: u8 = 3;
}

/// `XN_ROWID`: an index column that is the rowid.
pub const XN_ROWID: i16 = -1;
/// `XN_EXPR`: an index column that is an expression.
pub const XN_EXPR: i16 = -2;

/// `TRIGGER_BEFORE`
pub const TRIGGER_BEFORE: u8 = 1;
/// `TRIGGER_AFTER`
pub const TRIGGER_AFTER: u8 = 2;

/// `sqlite3StrBINARY`
pub const BINARY: &[u8] = b"BINARY";

/// `DB_*`: schema flags.
pub mod db_flag {
    #![allow(missing_docs)]
    pub const SCHEMA_LOADED: u16 = 0x0001;
    pub const UNRESET_VIEWS: u16 = 0x0002;
    pub const RESET_WANTED: u16 = 0x0008;
}

/// A column (`Column`).  C keeps the name, type and collation in one
/// string; `COLFLAG_HASTYPE` and `COLFLAG_HASCOLL` say which of
/// [`Column::type_`] and [`Column::coll`] are set.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Column {
    /// `zCnName`
    pub name: Vec<u8>,
    /// The declared type (with `COLFLAG_HASTYPE`).
    pub type_: Option<Vec<u8>>,
    /// The collation (with `COLFLAG_HASCOLL`).
    pub coll: Option<Vec<u8>>,
    /// `notNull`: an `OE_*` code.
    pub not_null: u8,
    /// `eCType`: a `COLTYPE_*` code.
    pub e_ctype: u8,
    /// `affinity`
    pub affinity: u8,
    /// `szEst`
    pub sz_est: u8,
    /// `hName`
    pub h_name: u8,
    /// `iDflt`: 1-based index into the table's DEFAULT list; 0 for none.
    pub i_dflt: u16,
    /// `colFlags`
    pub col_flags: u16,
}

/// A foreign key (`FKey`), owned by its child table.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FKey {
    /// `pFrom`: the child table (the one with the REFERENCES clause).
    pub from: Vec<u8>,
    /// `zTo`: the parent table.
    pub to: Vec<u8>,
    /// `aCol`: (`iFrom`, `zCol`) for each column.
    pub cols: Vec<(i32, Option<Vec<u8>>)>,
    /// `isDeferred`
    pub is_deferred: u8,
    /// `aAction`: ON DELETE and ON UPDATE.
    pub actions: [u8; 2],
}

/// An index (`Index`), owned by its table.  The arrays are as long as C
/// allocates them; `n_column` of them are in use (`aiRowLogEst`:
/// `n_key_col + 1`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Index {
    /// `zName`
    pub name: Vec<u8>,
    /// `aiColumn`
    pub ai_column: Vec<i16>,
    /// `aiRowLogEst`
    pub ai_row_log_est: Vec<LogEst>,
    /// `pTable`: the name of the table.
    pub table: Vec<u8>,
    /// `zColAff`
    pub col_aff: Option<Vec<u8>>,
    /// `aSortOrder`
    pub sort_order: Vec<u8>,
    /// `azColl`
    pub coll: Vec<Vec<u8>>,
    /// Which of `azColl` are C's `sqlite3StrBINARY` (the default, which
    /// key information leaves out).
    pub coll_dflt: Vec<bool>,
    /// `pPartIdxWhere`
    pub part_idx_where: Option<Box<Expr>>,
    /// `aColExpr`
    pub col_expr: Option<Box<ExprList>>,
    /// `tnum`
    pub tnum: Pgno,
    /// `szIdxRow`
    pub sz_idx_row: LogEst,
    /// `nKeyCol`
    pub n_key_col: u16,
    /// `nColumn`
    pub n_column: u16,
    /// `onError`
    pub on_error: u8,
    /// `idxType`
    pub idx_type: u8,
    /// `bUnordered`
    pub b_unordered: bool,
    /// `uniqNotNull`
    pub uniq_not_null: bool,
    /// `isResized`
    pub is_resized: bool,
    /// `isCovering`
    pub is_covering: bool,
    /// `noSkipScan`
    pub no_skip_scan: bool,
    /// `hasStat1`
    pub has_stat1: bool,
    /// `bNoQuery`
    pub b_no_query: bool,
    /// `bAscKeyBug`
    pub b_asc_key_bug: bool,
    /// `bHasVCol`
    pub b_has_vcol: bool,
    /// `bHasExpr`
    pub b_has_expr: bool,
    /// `colNotIdxed`
    pub col_not_idxed: u64,
    /// `pSchema`: the database.
    pub i_db: usize,
}

impl Index {
    /// `IsPrimaryKeyIndex`
    pub fn is_primary_key(&self) -> bool {
        self.idx_type == idxtype::PRIMARYKEY
    }

    /// `IsUniqueIndex`
    pub fn is_unique(&self) -> bool {
        self.on_error != super::ast::oe::NONE
    }
}

/// What kind of table, and what goes with it (`Table.u`).
#[derive(Debug, Clone, PartialEq)]
pub enum TableKind {
    /// An ordinary table (`u.tab`).
    Ordinary {
        /// `addColOffset`
        add_col_offset: i32,
        /// `pFKey`, oldest first (C's list is newest first).
        fkeys: Vec<FKey>,
        /// `pDfltList`: DEFAULT values and generated-column expressions.
        dflt: Option<Box<ExprList>>,
    },
    /// A view (`u.view`).
    View {
        /// `pSelect`
        select: Option<Box<Select>>,
    },
    /// A virtual table (`u.vtab`).
    Virtual {
        /// `azArg`: module, schema, table, then the arguments.
        args: Vec<Vec<u8>>,
    },
}

impl Default for TableKind {
    fn default() -> TableKind {
        TableKind::Ordinary {
            add_col_offset: 0,
            fkeys: Vec::new(),
            dflt: None,
        }
    }
}

/// A table or view (`Table`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Table {
    /// `zName`
    pub name: Vec<u8>,
    /// `aCol`
    pub cols: Vec<Column>,
    /// `pIndex`, in C's list order.
    pub indexes: Vec<Index>,
    /// `zColAff`
    pub col_aff: Option<Vec<u8>>,
    /// `pCheck`: CHECK constraints; for a view, its column names.
    pub check: Option<Box<ExprList>>,
    /// `tnum`
    pub tnum: Pgno,
    /// `nTabRef`
    pub n_tab_ref: u32,
    /// `tabFlags`
    pub tab_flags: u32,
    /// `iPKey`
    pub i_pkey: i16,
    /// `nNVCol`
    pub n_nv_col: i16,
    /// `nRowLogEst`
    pub n_row_log_est: LogEst,
    /// `szTabRow`
    pub sz_tab_row: LogEst,
    /// `keyConf`
    pub key_conf: u8,
    /// `eTabType` and `u`
    pub kind: TableKind,
    /// `pTrigger`: the names of its triggers, in C's list order (newest
    /// first).
    pub triggers: Vec<Vec<u8>>,
    /// `pSchema`: the database.
    pub i_db: usize,
    /// `aHx`
    pub a_hx: [u8; 16],
    /// `nCol < 0`: a view whose columns are being worked out (to catch a
    /// view defined in terms of itself).
    pub n_col_busy: bool,
}

impl Table {
    /// `nCol`
    pub fn n_col(&self) -> usize {
        self.cols.len()
    }

    /// `eTabType`
    pub fn e_tab_type(&self) -> u8 {
        match self.kind {
            TableKind::Ordinary { .. } => tabtyp::NORM,
            TableKind::View { .. } => tabtyp::VIEW,
            TableKind::Virtual { .. } => tabtyp::VTAB,
        }
    }

    /// `IsOrdinaryTable`
    pub fn is_ordinary(&self) -> bool {
        matches!(self.kind, TableKind::Ordinary { .. })
    }

    /// `IsView`
    pub fn is_view(&self) -> bool {
        matches!(self.kind, TableKind::View { .. })
    }

    /// `IsVirtual`
    pub fn is_virtual(&self) -> bool {
        matches!(self.kind, TableKind::Virtual { .. })
    }

    /// `HasRowid`
    pub fn has_rowid(&self) -> bool {
        self.tab_flags & tf::WITHOUT_ROWID == 0
    }

    /// `VisibleRowid`
    pub fn visible_rowid(&self) -> bool {
        self.tab_flags & tf::NO_VISIBLE_ROWID == 0
    }

    /// `u.tab.pDfltList`
    pub fn dflt_list(&self) -> Option<&ExprList> {
        match &self.kind {
            TableKind::Ordinary { dflt, .. } => dflt.as_deref(),
            _ => None,
        }
    }

    /// `u.tab.pFKey`, oldest first.
    pub fn fkeys(&self) -> &[FKey] {
        match &self.kind {
            TableKind::Ordinary { fkeys, .. } => fkeys,
            _ => &[],
        }
    }

    /// `sqlite3ColumnIndex`: the column called `name` (any case).
    pub fn column_index(&self, name: &[u8]) -> Option<usize> {
        let h = str_ihash(name);
        let i = usize::from(self.a_hx[usize::from(h) % 16]);
        if let Some(c) = self.cols.get(i) {
            if c.h_name == h && str_icmp(&c.name, name) == 0 {
                return Some(i);
            }
        }
        self.cols
            .iter()
            .position(|c| c.h_name == h && str_icmp(&c.name, name) == 0)
    }

    /// `sqlite3ColumnExpr`: the DEFAULT (or generated-column) expression
    /// of column `i`.
    pub fn column_expr(&self, i: usize) -> Option<&Expr> {
        let c = &self.cols[i];
        if c.i_dflt == 0 {
            return None;
        }
        self.dflt_list()?
            .a
            .get(usize::from(c.i_dflt) - 1)?
            .expr
            .as_deref()
    }

    /// `sqlite3PrimaryKeyIndex`
    pub fn primary_key_index(&self) -> Option<usize> {
        self.indexes.iter().position(Index::is_primary_key)
    }

    /// `sqlite3TableColumnToStorage`
    pub fn column_to_storage(&self, i_col: i16) -> i16 {
        if self.tab_flags & tf::HAS_VIRTUAL == 0 || i_col < 0 {
            return i_col;
        }
        let i = i_col as usize;
        let n = self.cols[..i]
            .iter()
            .filter(|c| c.col_flags & colflag::VIRTUAL == 0)
            .count() as i16;
        if self.cols[i].col_flags & colflag::VIRTUAL != 0 {
            self.n_nv_col + i_col - n
        } else {
            n
        }
    }
}

/// `sqlite3ColumnColl`
pub fn column_coll(c: &Column) -> Option<&[u8]> {
    if c.col_flags & colflag::HASCOLL == 0 {
        return None;
    }
    c.coll.as_deref()
}

/// `sqlite3ColumnType`: the declared type, the standard type, or `dflt`.
pub fn column_type<'c>(c: &'c Column, dflt: &'c [u8]) -> &'c [u8] {
    if c.col_flags & colflag::HASTYPE != 0 {
        c.type_.as_deref().unwrap_or_default()
    } else if c.e_ctype != 0 {
        STD_TYPE[usize::from(c.e_ctype) - 1]
    } else {
        dflt
    }
}

/// `sqlite3TableColumnToIndex`
pub fn table_column_to_index(idx: &Index, i_col: i16) -> Option<usize> {
    idx.ai_column[..usize::from(idx.n_column)]
        .iter()
        .position(|&c| c == i_col)
}

/// `sqlite3AffinityType`: the affinity of a declared type, and (for a
/// column) its size estimate.
pub fn affinity_type(z: &[u8], col: Option<&mut Column>) -> u8 {
    let mut h: u32 = 0;
    let mut a = aff::NUMERIC;
    let mut z_char: Option<usize> = None;
    let mut i = 0;
    while i < z.len() && z[i] != 0 {
        h = (h << 8).wrapping_add(u32::from(z[i].to_ascii_lowercase()));
        i += 1;
        let k = |s: &[u8; 4]| u32::from_be_bytes(*s);
        if h == k(b"char") {
            a = aff::TEXT;
            z_char = Some(i);
        } else if h == k(b"clob") || h == k(b"text") {
            a = aff::TEXT;
        } else if h == k(b"blob") && (a == aff::NUMERIC || a == aff::REAL) {
            a = aff::BLOB;
            if z.get(i) == Some(&b'(') {
                z_char = Some(i);
            }
        } else if (h == k(b"real") || h == k(b"floa") || h == k(b"doub")) && a == aff::NUMERIC {
            a = aff::REAL;
        } else if h & 0x00ff_ffff
            == (u32::from(b'i') << 16) + (u32::from(b'n') << 8) + u32::from(b't')
        {
            a = aff::INTEGER;
            break;
        }
    }
    if let Some(col) = col {
        let mut v: i32 = 0;
        if a < aff::NUMERIC {
            match z_char {
                Some(mut j) => {
                    while j < z.len() && z[j] != 0 {
                        if z[j].is_ascii_digit() {
                            v = crate::util::num::get_int32(&z[j..]).unwrap_or(0);
                            break;
                        }
                        j += 1;
                    }
                }
                None => v = 16,
            }
        }
        v = v / 4 + 1;
        col.sz_est = v.min(255) as u8;
    }
    a
}

/// A step of a trigger's program (`TriggerStep`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TriggerStep {
    /// `op`: `TK_DELETE`, `TK_UPDATE`, `TK_INSERT` or `TK_SELECT`.
    pub op: u8,
    /// `orconf`
    pub orconf: u8,
    /// `pSelect`
    pub select: Option<Box<Select>>,
    /// `pSrc`
    pub src: Option<Box<SrcList>>,
    /// `pWhere`
    pub where_: Option<Box<Expr>>,
    /// `pExprList`
    pub expr_list: Option<Box<ExprList>>,
    /// `pIdList`
    pub id_list: Option<Box<IdList>>,
    /// `pUpsert`
    pub upsert: Option<Box<Upsert>>,
    /// `zSpan`
    pub span: Option<Vec<u8>>,
}

/// A trigger (`Trigger`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Trigger {
    /// `zName`
    pub name: Vec<u8>,
    /// `table`
    pub table: Vec<u8>,
    /// `op`
    pub op: u8,
    /// `tr_tm`: `TRIGGER_BEFORE` or `TRIGGER_AFTER`.
    pub tr_tm: u8,
    /// `bReturning`
    pub b_returning: bool,
    /// `pWhen`
    pub when: Option<Box<Expr>>,
    /// `pColumns`
    pub columns: Option<Box<IdList>>,
    /// `pSchema`: the database of the trigger.
    pub i_db: usize,
    /// `pTabSchema`: the database of its table.
    pub i_tab_db: usize,
    /// `step_list`
    pub steps: Vec<TriggerStep>,
    /// For the action of a foreign key (C's unnamed trigger on the `FKey`,
    /// `apTrigger`): its identity.
    pub fk_key: Option<Vec<u8>>,
}

/// The objects of one database's schema (`Schema`, less the scalars that
/// live on [`crate::connection::Db`]).
#[derive(Debug, Default)]
pub struct Schema {
    /// `tblHash`
    pub tbl_hash: Hash<Table>,
    /// `idxHash`: index name to the name of its table.
    pub idx_hash: Hash<Vec<u8>>,
    /// `trigHash`
    pub trig_hash: Hash<Trigger>,
    /// `fkeyHash`: parent table name to the foreign keys that refer to
    /// it, newest first (C's `pNextTo` chain), each as the child table and
    /// its position in that table's [`Table::fkeys`].
    pub fkey_hash: Hash<Vec<(Vec<u8>, usize)>>,
    /// `pSeqTab`: the name of `sqlite_sequence`, once it exists.
    pub seq_tab: Option<Vec<u8>>,
    /// `enc`
    pub enc: u8,
    /// `schemaFlags`
    pub schema_flags: u16,
    /// `u.vtab.p` of the virtual tables: the connected ones, by name.
    pub vtabs: Hash<std::sync::Arc<crate::vtab::VTable>>,
}

impl Schema {
    /// `sqlite3SchemaClear` (the objects; see `Db::schema_clear`).
    pub fn clear(&mut self) {
        self.trig_hash.clear();
        self.idx_hash.clear();
        self.tbl_hash.clear();
        self.fkey_hash.clear();
        self.seq_tab = None;
        self.vtabs.clear();
    }

    /// The index called `name` (`sqlite3HashFind(&idxHash, name)`), and
    /// its table.
    pub fn find_index(&self, name: &[u8]) -> Option<(&Table, &Index)> {
        let t = self.tbl_hash.find(self.idx_hash.find(name)?)?;
        let i = t.indexes.iter().find(|i| str_icmp(&i.name, name) == 0)?;
        Some((t, i))
    }

    /// Like [`Schema::find_index`], for changing the index.
    pub fn find_index_mut(&mut self, name: &[u8]) -> Option<&mut Index> {
        let tn = self.idx_hash.find(name)?.clone();
        let t = self.tbl_hash.find_mut(&tn)?;
        t.indexes.iter_mut().find(|i| str_icmp(&i.name, name) == 0)
    }
}

/// Whether `z` starts with `sqlite_` (any case).
pub fn is_sqlite_name(z: &[u8]) -> bool {
    strnicmp(Some(z), Some(b"sqlite_"), 7) == 0
}
