//! Virtual tables: the interface a module implements (C's
//! `sqlite3_module`, `sqlite3_vtab` and `sqlite3_vtab_cursor`), the
//! `sqlite3_index_info` the planner hands to `xBestIndex`, and the
//! per-connection objects that tie a virtual table of the schema to its
//! module (`Module`, `VTable`, `VtabCtx` of `vtab.c`).
//!
//! A module is registered on a connection with
//! [`Connection::create_module`].  Where C's module is a table of function
//! pointers, some of them optional, the port's is three traits: a
//! [`Module`] makes [`VTab`]s, and a [`VTab`] opens [`VTabCursor`]s.  The
//! optional methods have defaults that behave as C does when the pointer
//! is NULL.  The methods that may run SQL are given the connection.

use std::sync::{Arc, Mutex, MutexGuard};

use crate::connection::Connection;
use crate::error::ErrorCode;
use crate::vdbe::func::{FuncContext, FuncImpl};
use crate::vdbe::mem::Mem;

/// `SQLITE_INDEX_CONSTRAINT_*`: the operator of an
/// [`IndexConstraint`].
pub mod constraint_op {
    /// `SQLITE_INDEX_CONSTRAINT_EQ`
    pub const EQ: u8 = 2;
    /// `SQLITE_INDEX_CONSTRAINT_GT`
    pub const GT: u8 = 4;
    /// `SQLITE_INDEX_CONSTRAINT_LE`
    pub const LE: u8 = 8;
    /// `SQLITE_INDEX_CONSTRAINT_LT`
    pub const LT: u8 = 16;
    /// `SQLITE_INDEX_CONSTRAINT_GE`
    pub const GE: u8 = 32;
    /// `SQLITE_INDEX_CONSTRAINT_MATCH`
    pub const MATCH: u8 = 64;
    /// `SQLITE_INDEX_CONSTRAINT_LIKE`
    pub const LIKE: u8 = 65;
    /// `SQLITE_INDEX_CONSTRAINT_GLOB`
    pub const GLOB: u8 = 66;
    /// `SQLITE_INDEX_CONSTRAINT_REGEXP`
    pub const REGEXP: u8 = 67;
    /// `SQLITE_INDEX_CONSTRAINT_NE`
    pub const NE: u8 = 68;
    /// `SQLITE_INDEX_CONSTRAINT_ISNOT`
    pub const ISNOT: u8 = 69;
    /// `SQLITE_INDEX_CONSTRAINT_ISNOTNULL`
    pub const ISNOTNULL: u8 = 70;
    /// `SQLITE_INDEX_CONSTRAINT_ISNULL`
    pub const ISNULL: u8 = 71;
    /// `SQLITE_INDEX_CONSTRAINT_IS`
    pub const IS: u8 = 72;
    /// `SQLITE_INDEX_CONSTRAINT_LIMIT`
    pub const LIMIT: u8 = 73;
    /// `SQLITE_INDEX_CONSTRAINT_OFFSET`
    pub const OFFSET: u8 = 74;
    /// `SQLITE_INDEX_CONSTRAINT_FUNCTION`: the least value
    /// [`super::VTab::find_function`] may give to make a function a
    /// constraint.
    pub const FUNCTION: u8 = 150;
}

/// `SQLITE_INDEX_SCAN_*`: bits of [`IndexInfo::idx_flags`].
pub mod scan_flag {
    /// `SQLITE_INDEX_SCAN_UNIQUE`: the scan visits at most one row.
    pub const UNIQUE: i32 = 0x0001;
    /// `SQLITE_INDEX_SCAN_HEX`: show `idxNum` in hex in query plans.
    pub const HEX: i32 = 0x0002;
}

/// `SQLITE_VTAB_*`: the options of [`Connection::vtab_config`].
pub mod config {
    /// `SQLITE_VTAB_CONSTRAINT_SUPPORT`
    pub const CONSTRAINT_SUPPORT: i32 = 1;
    /// `SQLITE_VTAB_INNOCUOUS`
    pub const INNOCUOUS: i32 = 2;
    /// `SQLITE_VTAB_DIRECTONLY`
    pub const DIRECTONLY: i32 = 3;
    /// `SQLITE_VTAB_USES_ALL_SCHEMAS`
    pub const USES_ALL_SCHEMAS: i32 = 4;
}

/// `SQLITE_VTABRISK_*`
pub mod risk {
    /// `SQLITE_VTABRISK_Low`
    pub const LOW: u8 = 0;
    /// `SQLITE_VTABRISK_Normal`
    pub const NORMAL: u8 = 1;
    /// `SQLITE_VTABRISK_High`
    pub const HIGH: u8 = 2;
}

/// A failed virtual-table method: its result code and, where it set one,
/// the message it left in `zErrMsg`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VtabError {
    /// The result code.
    pub code: ErrorCode,
    /// The message (`sqlite3_vtab.zErrMsg`), if any.
    pub msg: Option<Vec<u8>>,
}

impl VtabError {
    /// A failure with code `code` and no message.
    pub fn code(code: ErrorCode) -> VtabError {
        VtabError { code, msg: None }
    }

    /// A failure with code `code` and message `msg`.
    pub fn new(code: ErrorCode, msg: impl Into<Vec<u8>>) -> VtabError {
        VtabError {
            code,
            msg: Some(msg.into()),
        }
    }

    /// An `SQLITE_ERROR` with message `msg`.
    pub fn error(msg: impl Into<Vec<u8>>) -> VtabError {
        VtabError::new(ErrorCode::ERROR, msg)
    }
}

/// What a virtual-table method returns.
pub type VtabResult<T> = Result<T, VtabError>;

/// How CREATE VIRTUAL TABLE and the eponymous table of a module relate
/// (which of C's `xCreate` and `xConnect` a module has).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CreateKind {
    /// `xCreate` differs from `xConnect`: tables are made with CREATE
    /// VIRTUAL TABLE, and there is no eponymous table.
    Separate,
    /// `xCreate == xConnect`: the module also has an eponymous table.
    Eponymous,
    /// `xCreate == NULL`: only the eponymous table; CREATE VIRTUAL TABLE
    /// fails.
    EponymousOnly,
}

/// A virtual-table module (`sqlite3_module`'s `xCreate`, `xConnect` and
/// `xShadowName`).
pub trait Module: Send + Sync {
    /// `xConnect`: the virtual table of `args` (the module name, the
    /// database name, the table name, then the arguments of CREATE
    /// VIRTUAL TABLE).  It must call [`Connection::declare_vtab`].
    fn connect(&self, db: &mut Connection, args: &[Vec<u8>]) -> VtabResult<Box<dyn VTab>>;

    /// `xCreate`: as [`Module::connect`], for a table being made by
    /// CREATE VIRTUAL TABLE (by default, `connect`).
    fn create(&self, db: &mut Connection, args: &[Vec<u8>]) -> VtabResult<Box<dyn VTab>> {
        self.connect(db, args)
    }

    /// Which of `xCreate` and `xConnect` the module has.
    fn create_kind(&self) -> CreateKind {
        CreateKind::Separate
    }

    /// `xShadowName`: whether a table called `<vtab>_<suffix>` is a shadow
    /// table of the module's tables.  `None`: the module has no
    /// `xShadowName`.
    fn shadow_name(&self, suffix: &[u8]) -> Option<bool> {
        let _ = suffix;
        None
    }

    /// Whether the module's tables have `xUpdate`, if the module knows
    /// before a table exists (C's `pModule->xUpdate!=0`, which
    /// [`Connection::declare_vtab`] checks: a writable WITHOUT ROWID
    /// table needs a one-column PRIMARY KEY).  `None`: the table's
    /// [`VTab::writable`] is checked once it is made.
    fn has_update(&self) -> Option<bool> {
        None
    }
}

/// A virtual table (`sqlite3_vtab` and the module methods that take one).
pub trait VTab: Send {
    /// `xBestIndex`
    fn best_index(&mut self, info: &mut IndexInfo) -> VtabResult<()>;

    /// `xBestIndex`, for a table that needs the connection there (to run
    /// SQL while the statement is being planned); by default
    /// [`VTab::best_index`].
    fn best_index_db(&mut self, db: &mut Connection, info: &mut IndexInfo) -> VtabResult<()> {
        let _ = db;
        self.best_index(info)
    }

    /// `xOpen`
    fn open(&mut self) -> VtabResult<Box<dyn VTabCursor>>;

    /// `xDisconnect` while the connection is closing: the object is about
    /// to be dropped, and `db` may still be used (by default, nothing).
    fn disconnect(&mut self, db: &mut Connection) {
        let _ = db;
    }

    /// `xDestroy`: the table is being dropped (by default, nothing more
    /// than `xDisconnect`, the dropping of the object).
    fn destroy(&mut self, db: &mut Connection) -> VtabResult<()> {
        let _ = db;
        Ok(())
    }

    /// Whether the table has `xUpdate` (is writable).
    fn writable(&self) -> bool {
        false
    }

    /// `xUpdate`: `args` as in C (the old rowid, the new rowid, then the
    /// new column values).  The rowid of an inserted row is returned.
    fn update(&mut self, db: &mut Connection, args: &mut [Mem]) -> VtabResult<i64> {
        let _ = (db, args);
        Err(VtabError::code(ErrorCode::READONLY))
    }

    /// Whether the table has `xBegin` (takes part in transactions).
    fn transactional(&self) -> bool {
        false
    }

    /// `xBegin`
    fn begin(&mut self, db: &mut Connection) -> VtabResult<()> {
        let _ = db;
        Ok(())
    }

    /// `xSync`
    fn sync(&mut self, db: &mut Connection) -> VtabResult<()> {
        let _ = db;
        Ok(())
    }

    /// `xCommit`
    fn commit(&mut self, db: &mut Connection) -> VtabResult<()> {
        let _ = db;
        Ok(())
    }

    /// `xRollback`
    fn rollback(&mut self, db: &mut Connection) -> VtabResult<()> {
        let _ = db;
        Ok(())
    }

    /// `xSavepoint`
    fn savepoint(&mut self, db: &mut Connection, i: i32) -> VtabResult<()> {
        let _ = (db, i);
        Ok(())
    }

    /// `xRelease`
    fn release(&mut self, db: &mut Connection, i: i32) -> VtabResult<()> {
        let _ = (db, i);
        Ok(())
    }

    /// `xRollbackTo`
    fn rollback_to(&mut self, db: &mut Connection, i: i32) -> VtabResult<()> {
        let _ = (db, i);
        Ok(())
    }

    /// `xFindFunction`: an implementation of function `name` (lower case)
    /// of `n_arg` arguments, whose first argument is a column of this
    /// table, to use in place of the ordinary one; with 1, or
    /// [`constraint_op::FUNCTION`] or more to make the function a
    /// constraint `xBestIndex` sees.
    fn find_function(&self, n_arg: i32, name: &[u8]) -> Option<(i32, FuncImpl)> {
        let _ = (n_arg, name);
        None
    }

    /// Whether the table has `xRename`.
    fn renamable(&self) -> bool {
        false
    }

    /// `xRename`
    fn rename(&mut self, db: &mut Connection, new_name: &[u8]) -> VtabResult<()> {
        let _ = (db, new_name);
        Ok(())
    }

    /// Whether the table has `xIntegrity`.
    fn has_integrity(&self) -> bool {
        false
    }

    /// `xIntegrity`: `None` if the table has none; else a problem found,
    /// if any.
    fn integrity(
        &mut self,
        db: &mut Connection,
        schema: &[u8],
        table: &[u8],
        flags: i32,
    ) -> Option<VtabResult<Option<Vec<u8>>>> {
        let _ = (db, schema, table, flags);
        None
    }
}

/// A cursor on a virtual table (`sqlite3_vtab_cursor` and the module
/// methods that take one).
pub trait VTabCursor: Send {
    /// `xFilter`
    fn filter(
        &mut self,
        db: &mut Connection,
        idx_num: i32,
        idx_str: Option<&[u8]>,
        args: &mut [Mem],
    ) -> VtabResult<()>;

    /// `xNext`
    fn next(&mut self, db: &mut Connection) -> VtabResult<()>;

    /// `xEof`
    fn eof(&self) -> bool;

    /// `xColumn`: column `i` of the row, set with `ctx`'s `result_*`.
    fn column(&mut self, db: &mut Connection, ctx: &mut FuncContext<'_>, i: i32) -> VtabResult<()>;

    /// `xRowid`
    fn rowid(&mut self, db: &mut Connection) -> VtabResult<i64>;

    /// `xClose`, with the connection (the object is dropped afterwards).
    fn close(&mut self, db: &mut Connection) {
        let _ = db;
    }
}

/// `sqlite3_index_constraint`
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct IndexConstraint {
    /// `iColumn`: the column, or -1 for the rowid.
    pub i_column: i32,
    /// `op`: a [`constraint_op`].
    pub op: u8,
    /// `usable`
    pub usable: bool,
    /// `iTermOffset`
    pub(crate) i_term_offset: i32,
}

/// `sqlite3_index_orderby`
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct IndexOrderBy {
    /// `iColumn`
    pub i_column: i32,
    /// `desc`
    pub desc: bool,
}

/// `sqlite3_index_constraint_usage`
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ConstraintUsage {
    /// `argvIndex`: which argument of `xFilter` (from 1) gets the
    /// constraint's right-hand side; 0 for none.
    pub argv_index: i32,
    /// `omit`
    pub omit: bool,
}

/// `sqlite3_index_info`, and the planner's `HiddenIndexInfo`.
#[derive(Debug, Clone, Default)]
pub struct IndexInfo {
    /// `aConstraint`
    pub constraints: Vec<IndexConstraint>,
    /// `aOrderBy`
    pub order_by: Vec<IndexOrderBy>,
    /// `aConstraintUsage`
    pub usage: Vec<ConstraintUsage>,
    /// `idxNum`
    pub idx_num: i32,
    /// `idxStr`
    pub idx_str: Option<Vec<u8>>,
    /// `orderByConsumed`
    pub order_by_consumed: bool,
    /// `estimatedCost`
    pub estimated_cost: f64,
    /// `estimatedRows`
    pub estimated_rows: i64,
    /// `idxFlags`: [`scan_flag`] bits.
    pub idx_flags: i32,
    /// `colUsed`
    pub col_used: u64,
    /// The collating sequence of each constraint (for
    /// `sqlite3_vtab_collation`).
    pub(crate) colls: Vec<Vec<u8>>,
    /// The right-hand side value of each constraint, where it is known
    /// (for `sqlite3_vtab_rhs_value`).
    pub(crate) rhs: Vec<Option<Mem>>,
    /// `eDistinct`
    pub(crate) e_distinct: i32,
    /// `mIn`
    pub(crate) m_in: u32,
    /// `mHandleIn`
    pub(crate) m_handle_in: u32,
}

impl IndexInfo {
    /// `sqlite3_vtab_collation`: the collating sequence of constraint
    /// `i`.
    pub fn collation(&self, i: usize) -> Option<&[u8]> {
        self.colls.get(i).map(|c| &c[..])
    }

    /// `sqlite3_vtab_in`: whether constraint `i` is an `IN` operator.
    /// With `handle` 1, `xFilter` is to get the whole list of values in
    /// one call (read with [`in_values`]); with 0, one value per call (the
    /// default); with a negative `handle`, the choice is left as it is.
    pub fn in_(&mut self, i: usize, handle: i32) -> bool {
        let m = if i < 32 { 1u32 << i } else { 0 };
        if m & self.m_in != 0 {
            if handle == 0 {
                self.m_handle_in &= !m;
            } else if handle > 0 {
                self.m_handle_in |= m;
            }
            return true;
        }
        false
    }

    /// `sqlite3_vtab_rhs_value`: the right-hand side of constraint `i`,
    /// where it is known while planning.
    pub fn rhs_value(&self, i: usize) -> Result<&Mem, ErrorCode> {
        match self.rhs.get(i) {
            None => Err(ErrorCode::MISUSE),
            Some(None) => Err(ErrorCode::NOTFOUND),
            Some(Some(m)) => Ok(m),
        }
    }

    /// `sqlite3_vtab_distinct`
    pub fn distinct(&self) -> i32 {
        self.e_distinct
    }
}

/// A registered module (C's `Module`).
pub struct ModuleEntry {
    /// `zName`
    pub name: Vec<u8>,
    /// `pModule` and `pAux`
    pub module: Arc<dyn Module>,
}

impl std::fmt::Debug for ModuleEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ModuleEntry")
            .field("name", &String::from_utf8_lossy(&self.name))
            .finish()
    }
}

/// A connected virtual table (C's `VTable`): the module's object and the
/// settings its constructor made with `sqlite3_vtab_config`.
pub struct VTable {
    /// `pMod`
    pub module: Arc<ModuleEntry>,
    /// `pVtab`
    vtab: Mutex<Box<dyn VTab>>,
    /// `bConstraint`
    pub b_constraint: bool,
    /// `bAllSchemas`
    pub b_all_schemas: bool,
    /// `eVtabRisk`
    pub e_vtab_risk: u8,
    /// `pVtab->nRef`: open cursors.
    pub n_cursor: std::sync::atomic::AtomicI32,
    /// `iSavepoint`
    pub i_savepoint: std::sync::atomic::AtomicI32,
    /// `pVtab==0`: the table was destroyed (it may still be in the
    /// transaction's list, where it is passed over).
    pub(crate) destroyed: std::sync::atomic::AtomicBool,
}

impl std::fmt::Debug for VTable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VTable")
            .field("module", &self.module)
            .field("b_constraint", &self.b_constraint)
            .field("e_vtab_risk", &self.e_vtab_risk)
            .finish()
    }
}

impl VTable {
    /// A connected table of module `module`, with the settings of `ctx`.
    pub(crate) fn new(module: Arc<ModuleEntry>, vtab: Box<dyn VTab>, ctx: &VtabCtx) -> VTable {
        VTable {
            module,
            vtab: Mutex::new(vtab),
            destroyed: std::sync::atomic::AtomicBool::new(false),
            b_constraint: ctx.b_constraint,
            b_all_schemas: ctx.b_all_schemas,
            e_vtab_risk: ctx.e_vtab_risk,
            n_cursor: std::sync::atomic::AtomicI32::new(0),
            i_savepoint: std::sync::atomic::AtomicI32::new(0),
        }
    }

    /// Whether a method of the table is running (its object is locked).
    pub fn is_busy(&self) -> bool {
        matches!(
            self.vtab.try_lock(),
            Err(std::sync::TryLockError::WouldBlock)
        )
    }

    /// The module's object, or `SQLITE_LOCKED` if a method of it is
    /// running (a method that reaches the same table again through SQL).
    pub fn lock(&self) -> VtabResult<MutexGuard<'_, Box<dyn VTab>>> {
        match self.vtab.try_lock() {
            Ok(g) => Ok(g),
            Err(std::sync::TryLockError::Poisoned(p)) => Ok(p.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) => {
                Err(VtabError::new(ErrorCode::LOCKED, "virtual table in use"))
            }
        }
    }
}

/// `VtabCtx`: a virtual-table constructor that is running.
#[derive(Debug, Clone)]
pub struct VtabCtx {
    /// The database of the table (`pTab->pSchema`).
    pub i_db: usize,
    /// The table's name (`pTab`).
    pub name: Vec<u8>,
    /// Whether the table is an eponymous one (`TF_Eponymous`).
    pub eponymous: bool,
    /// `bDeclared`
    pub b_declared: bool,
    /// The columns, flags and primary key `sqlite3_declare_vtab`
    /// declared.
    pub declared: Option<Box<crate::sql::schema::Table>>,
    /// `pVTable->bConstraint`
    pub b_constraint: bool,
    /// `pVTable->bAllSchemas`
    pub b_all_schemas: bool,
    /// `pVTable->eVtabRisk`
    pub e_vtab_risk: u8,
    /// [`Module::has_update`] of the module.
    pub module_update: Option<bool>,
}

/// The values of the right-hand side of an `IN` operator, handed whole
/// to `xFilter` (`ValueList`, made by `OP_VInitIn`): the records of the
/// ephemeral index that holds them, and the text encoding.
pub(crate) struct ValueList {
    pub(crate) records: Vec<Vec<u8>>,
    pub(crate) enc: crate::utf::Encoding,
}

/// `sqlite3_vtab_in_first` and `sqlite3_vtab_in_next`: the values of the
/// list `v` that `xFilter` got for an `IN` constraint it asked to take
/// whole (with [`IndexInfo::in_`]).  `SQLITE_ERROR` if `v` is not such a
/// list.
pub fn in_values(v: &Mem) -> Result<Vec<Mem>, ErrorCode> {
    let p = v.value_pointer("ValueList").ok_or(ErrorCode::ERROR)?;
    let l = p.downcast_ref::<ValueList>().ok_or(ErrorCode::ERROR)?;
    Ok(l.records
        .iter()
        .map(|z| {
            let (serial, n) = crate::util::varint::get_varint32(z.get(1..).unwrap_or_default());
            crate::vdbe::record::serial_get(z, 1 + n, serial, l.enc)
        })
        .collect())
}
