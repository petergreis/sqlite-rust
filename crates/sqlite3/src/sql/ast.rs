//! Parse trees (`sqliteInt.h`): [`Expr`], [`ExprList`], [`IdList`],
//! [`SrcList`], [`Select`], [`With`], [`Window`], [`Upsert`] and their
//! flags.
//!
//! The trees own their children (`Box`).  C's back links are left out
//! until the code that walks them is ported: `Select.pNext` (the next
//! SELECT of a compound, the reverse of `prior`), `Window.ppThis` and
//! `Window.pOwner`, and `With.pOuter` (the enclosing WITH, kept by the
//! parse context instead).  References to schema objects (`Expr.y.pTab`,
//! `SrcItem.pSTab`, `Window.pWFunc`) come with the schema in step 3.

/// `EP_*`: [`Expr::flags`].
pub mod ep {
    #![allow(missing_docs)]
    pub const OUTER_ON: u32 = 0x000001;
    pub const INNER_ON: u32 = 0x000002;
    pub const DISTINCT: u32 = 0x000004;
    pub const HAS_FUNC: u32 = 0x000008;
    pub const AGG: u32 = 0x000010;
    pub const FIXED_COL: u32 = 0x000020;
    pub const VAR_SELECT: u32 = 0x000040;
    pub const DBL_QUOTED: u32 = 0x000080;
    pub const INFIX_FUNC: u32 = 0x000100;
    pub const COLLATE: u32 = 0x000200;
    pub const COMMUTED: u32 = 0x000400;
    pub const INT_VALUE: u32 = 0x000800;
    pub const X_IS_SELECT: u32 = 0x001000;
    pub const SKIP: u32 = 0x002000;
    pub const REDUCED: u32 = 0x004000;
    pub const WIN: u32 = 0x008000;
    pub const TOKEN_ONLY: u32 = 0x010000;
    pub const FULL_SIZE: u32 = 0x020000;
    pub const IF_NULL_ROW: u32 = 0x040000;
    pub const UNLIKELY: u32 = 0x080000;
    pub const CONST_FUNC: u32 = 0x100000;
    pub const CAN_BE_NULL: u32 = 0x200000;
    pub const SUBQUERY: u32 = 0x400000;
    pub const LEAF: u32 = 0x800000;
    pub const WIN_FUNC: u32 = 0x1000000;
    pub const SUBRTN: u32 = 0x2000000;
    pub const QUOTED: u32 = 0x4000000;
    pub const STATIC: u32 = 0x8000000;
    pub const IS_TRUE: u32 = 0x10000000;
    pub const IS_FALSE: u32 = 0x20000000;
    pub const FROM_DDL: u32 = 0x40000000;
    pub const SUBT_ARG: u32 = 0x80000000;
    /// `EP_Propagate`: what a parent takes from its children.
    pub const PROPAGATE: u32 = COLLATE | SUBQUERY | HAS_FUNC;
    /// `EP_NoReduce` (in `vva_flags`)
    pub const VVA_NO_REDUCE: u8 = 0x01;
    /// `EP_Immutable` (in `vva_flags`)
    pub const VVA_IMMUTABLE: u8 = 0x02;
}

/// `SF_*`: [`Select::sel_flags`].
pub mod sf {
    #![allow(missing_docs)]
    pub const DISTINCT: u32 = 0x0000001;
    pub const ALL: u32 = 0x0000002;
    pub const RESOLVED: u32 = 0x0000004;
    pub const AGGREGATE: u32 = 0x0000008;
    pub const HAS_AGG: u32 = 0x0000010;
    pub const CLONED_RHS_IN: u32 = 0x0000020;
    pub const EXPANDED: u32 = 0x0000040;
    pub const HAS_TYPE_INFO: u32 = 0x0000080;
    pub const COMPOUND: u32 = 0x0000100;
    pub const VALUES: u32 = 0x0000200;
    pub const MULTI_VALUE: u32 = 0x0000400;
    pub const NESTED_FROM: u32 = 0x0000800;
    pub const MIN_MAX_AGG: u32 = 0x0001000;
    pub const RECURSIVE: u32 = 0x0002000;
    pub const FIXED_LIMIT: u32 = 0x0004000;
    pub const CONVERTED: u32 = 0x0010000;
    pub const INCLUDE_HIDDEN: u32 = 0x0020000;
    pub const COMPLEX_RESULT: u32 = 0x0040000;
    pub const WHERE_BEGIN: u32 = 0x0080000;
    pub const WIN_REWRITE: u32 = 0x0100000;
    pub const VIEW: u32 = 0x0200000;
    pub const UF_SRC_CHECK: u32 = 0x0800000;
    pub const PUSH_DOWN: u32 = 0x1000000;
    pub const MULTI_PART: u32 = 0x2000000;
    pub const COPY_CTE: u32 = 0x4000000;
    pub const ORDER_BY_REQD: u32 = 0x8000000;
    pub const UPDATE_FROM: u32 = 0x10000000;
    pub const CORRELATED: u32 = 0x20000000;
    pub const ON_TO_WHERE: u32 = 0x40000000;
}

/// `JT_*`: join types (`SrcItem.fg.jointype`).
pub mod jt {
    #![allow(missing_docs)]
    pub const INNER: u8 = 0x01;
    pub const CROSS: u8 = 0x02;
    pub const NATURAL: u8 = 0x04;
    pub const LEFT: u8 = 0x08;
    pub const RIGHT: u8 = 0x10;
    pub const OUTER: u8 = 0x20;
    pub const LTORJ: u8 = 0x40;
    pub const ERROR: u8 = 0x80;
}

/// `OE_*`: conflict resolution.
pub mod oe {
    #![allow(missing_docs)]
    pub const NONE: u8 = 0;
    pub const ROLLBACK: u8 = 1;
    pub const ABORT: u8 = 2;
    pub const FAIL: u8 = 3;
    pub const IGNORE: u8 = 4;
    pub const REPLACE: u8 = 5;
    pub const UPDATE: u8 = 6;
    pub const RESTRICT: u8 = 7;
    pub const SET_NULL: u8 = 8;
    pub const SET_DFLT: u8 = 9;
    pub const CASCADE: u8 = 10;
    pub const DEFAULT: u8 = 11;
}

/// `ENAME_*`: what [`ExprListItem::z_ename`] is.
pub mod ename {
    #![allow(missing_docs)]
    pub const NAME: u8 = 0;
    pub const SPAN: u8 = 1;
    pub const TAB: u8 = 2;
    pub const ROWID: u8 = 3;
}

/// `M10d_*`: a CTE's MATERIALIZED hint.
pub mod m10d {
    #![allow(missing_docs)]
    pub const YES: u8 = 0;
    pub const ANY: u8 = 1;
    pub const NO: u8 = 2;
}

/// `SQLITE_SO_*` and `KEYINFO_ORDER_*`: sort order bits.
pub mod so {
    #![allow(missing_docs)]
    pub const ASC: i32 = 0;
    pub const DESC: i32 = 1;
    pub const UNDEFINED: i32 = -1;
    pub const KEYINFO_ORDER_DESC: u8 = 0x01;
    pub const KEYINFO_ORDER_BIGNULL: u8 = 0x02;
}

/// `NC_*`: name-context flags (some are stored in `Expr.op2`).
pub mod nc {
    #![allow(missing_docs)]
    pub const ALLOW_AGG: u32 = 0x000001;
    pub const PART_IDX: u32 = 0x000002;
    pub const IS_CHECK: u32 = 0x000004;
    pub const GEN_COL: u32 = 0x000008;
    pub const HAS_AGG: u32 = 0x000010;
    pub const IDX_EXPR: u32 = 0x000020;
    pub const SELF_REF: u32 = 0x00002e;
    pub const SUBQUERY: u32 = 0x000040;
    pub const UE_LIST: u32 = 0x000080;
    pub const U_AGG_INFO: u32 = 0x000100;
    pub const U_UPSERT: u32 = 0x000200;
    pub const U_BASE_REG: u32 = 0x000400;
    pub const MIN_MAX_AGG: u32 = 0x001000;
    pub const ALLOW_WIN: u32 = 0x004000;
    pub const HAS_WIN: u32 = 0x008000;
    pub const IS_DDL: u32 = 0x010000;
    pub const IN_AGG_FUNC: u32 = 0x020000;
    pub const FROM_DDL: u32 = 0x040000;
    pub const NO_SELECT: u32 = 0x080000;
    pub const WHERE: u32 = 0x100000;
    pub const ORDER_AGG: u32 = 0x8000000;
}

/// An object that several nodes of a tree point at, as C's pointers do
/// (`Table` of a subquery, shared by the FROM item and the columns that
/// refer to it; a CTE's `CteUse`).  Cloning shares it.
#[derive(Default)]
pub struct Shared<T>(pub std::sync::Arc<std::sync::Mutex<T>>);

impl<T> Shared<T> {
    /// A new object.
    pub fn new(x: T) -> Self {
        Shared(std::sync::Arc::new(std::sync::Mutex::new(x)))
    }

    /// The object, to read or change.
    pub fn lock(&self) -> std::sync::MutexGuard<'_, T> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Whether `self` and `other` are the same object.
    pub fn same(&self, other: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.0, &other.0)
    }
}

impl<T> Clone for Shared<T> {
    fn clone(&self) -> Self {
        Shared(std::sync::Arc::clone(&self.0))
    }
}

impl<T> PartialEq for Shared<T> {
    fn eq(&self, other: &Self) -> bool {
        self.same(other)
    }
}

impl<T: std::fmt::Debug> std::fmt::Debug for Shared<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.0.try_lock() {
            Ok(x) => x.fmt(f),
            Err(_) => f.write_str("Shared(<in use>)"),
        }
    }
}

/// The table a FROM item or a column reference is about (`pSTab`,
/// `y.pTab`).
#[derive(Debug, Clone, PartialEq)]
pub enum TabRef {
    /// The table that holds the expression (CHECK constraints, generated
    /// columns, index expressions): code finds it through that table.
    Owner,
    /// A table of a schema, by database and name.
    Schema {
        /// The database.
        i_db: usize,
        /// The table's name.
        name: Vec<u8>,
    },
    /// A table made for a subquery, a CTE or a view's result set
    /// (`TF_Ephemeral`).
    Eph(Shared<crate::sql::schema::Table>),
}

/// How a CTE is used (`CteUse`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CteUse {
    /// `nUse`: FROM items that refer to the CTE.
    pub n_use: i32,
    /// `eM10d`
    pub e_m10d: u8,
    /// `addrM9e`: the start of the subroutine that materializes the CTE.
    pub addr_m9e: i32,
    /// `regRtn`: the return address register of that subroutine.
    pub reg_rtn: i32,
    /// `iCur`: the ephemeral table that holds the materialization.
    pub i_cur: i32,
    /// `nRowEst`: the estimated number of rows.
    pub n_row_est: i16,
}

impl Default for Window {
    fn default() -> Self {
        Window {
            z_name: None,
            z_base: None,
            partition: None,
            order_by: None,
            e_frm_type: 0,
            e_start: 0,
            e_end: 0,
            b_implicit_frame: false,
            e_exclude: 0,
            start: None,
            end: None,
            next_win: None,
            filter: None,
            b_expr_args: false,
            id: new_window_id(),
            reg_result: 0,
            w_func: None,
        }
    }
}

/// Where window objects get their identities (`Window::id`).
static NEXT_WINDOW_ID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);

/// A new window identity.
pub fn new_window_id() -> u32 {
    NEXT_WINDOW_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// A token: where it is in the SQL text (`Token`).  `z` is `None` for C's
/// null pointer.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Token {
    /// Byte offset of the text (`z`).
    pub z: Option<usize>,
    /// Its length (`n`).
    pub n: usize,
}

impl Token {
    /// A token at `z` of `n` bytes.
    pub fn new(z: usize, n: usize) -> Token {
        Token { z: Some(z), n }
    }
}

/// What `Expr.x` holds.
#[derive(Debug, Clone, Default, PartialEq)]
pub enum ExprX {
    /// Neither.
    #[default]
    None,
    /// `x.pList`
    List(Box<ExprList>),
    /// `x.pSelect` (with `EP_xIsSelect`)
    Select(Box<Select>),
}

/// What `Expr.y` holds.
#[derive(Debug, Clone, Default, PartialEq)]
pub enum ExprY {
    /// Nothing.
    #[default]
    None,
    /// `y.pWin` (with `EP_WinFunc`)
    Win(Box<Window>),
    /// `y.sub` (with `EP_Subrtn`)
    Sub {
        /// `iAddr`
        i_addr: i32,
        /// `regReturn`
        reg_return: i32,
    },
    /// `y.nReg`
    NReg(i32),
    /// `y.pTab` (`TK_COLUMN` and the like): set by name resolution.
    Tab(TabRef),
}

/// An expression node (`Expr`).
#[derive(Debug, Clone, PartialEq)]
pub struct Expr {
    /// `op`: a `TK_*` code.
    pub op: u8,
    /// `affExpr`
    pub aff_expr: u8,
    /// `op2`
    pub op2: u8,
    /// `vvaFlags` (C's debug builds only; their tree output shows them).
    pub vva_flags: u8,
    /// `flags`: `EP_*`.
    pub flags: u32,
    /// `u.zToken`, unless `EP_IntValue`.
    pub token: Option<Vec<u8>>,
    /// `u.iValue`, with `EP_IntValue`.
    pub i_value: i32,
    /// `pLeft`
    pub left: Option<Box<Expr>>,
    /// `pRight`
    pub right: Option<Box<Expr>>,
    /// `x`
    pub x: ExprX,
    /// `nHeight`
    pub n_height: i32,
    /// `iTable`
    pub i_table: i32,
    /// `iColumn`
    pub i_column: i16,
    /// `iAgg`
    pub i_agg: i16,
    /// `pAggInfo`: the aggregate context this node belongs to, as an index
    /// into `Parse::agg_infos` plus one (0 for none).
    pub agg: u16,
    /// `w.iJoin` / `w.iOfst`
    pub w: i32,
    /// `y`
    pub y: ExprY,
}

impl Expr {
    /// A node with opcode `op` and nothing else (C's zeroed `Expr` with
    /// `iAgg` -1).
    pub fn new(op: u8) -> Expr {
        Expr {
            op,
            aff_expr: 0,
            op2: 0,
            vva_flags: 0,
            flags: 0,
            token: None,
            i_value: 0,
            left: None,
            right: None,
            x: ExprX::None,
            n_height: 0,
            i_table: 0,
            i_column: 0,
            i_agg: -1,
            agg: 0,
            w: 0,
            y: ExprY::None,
        }
    }

    /// `ExprHasProperty`
    pub fn has(&self, f: u32) -> bool {
        self.flags & f != 0
    }

    /// The expression list of `x`, if any.
    pub fn list(&self) -> Option<&ExprList> {
        match &self.x {
            ExprX::List(l) => Some(l),
            _ => None,
        }
    }

    /// The SELECT of `x`, if any.
    pub fn select(&self) -> Option<&Select> {
        match &self.x {
            ExprX::Select(s) => Some(s),
            _ => None,
        }
    }

    /// The window of a window function (`y.pWin`).
    pub fn win(&self) -> Option<&Window> {
        match &self.y {
            ExprY::Win(w) => Some(w),
            _ => None,
        }
    }
}

/// One item of an [`ExprList`] (`ExprList_item`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ExprListItem {
    /// `pExpr`
    pub expr: Option<Box<Expr>>,
    /// `zEName`
    pub z_ename: Option<Vec<u8>>,
    /// `fg.sortFlags`
    pub sort_flags: u8,
    /// `fg.eEName`
    pub e_ename: u8,
    /// `fg.done`
    pub done: bool,
    /// `fg.reusable`
    pub reusable: bool,
    /// `fg.bSorterRef`
    pub b_sorter_ref: bool,
    /// `fg.bNulls`
    pub b_nulls: bool,
    /// `fg.bUsed`
    pub b_used: bool,
    /// `fg.bUsingTerm`
    pub b_using_term: bool,
    /// `fg.bNoExpand`
    pub b_no_expand: bool,
    /// `u.x.iOrderByCol`
    pub i_order_by_col: u16,
    /// `u.x.iAlias`
    pub i_alias: u16,
    /// `u.iConstExprReg`
    pub i_const_expr_reg: i32,
}

impl ExprListItem {
    /// A copy of everything but the expression.
    pub fn clone_without_expr(&self) -> ExprListItem {
        ExprListItem {
            expr: None,
            z_ename: self.z_ename.clone(),
            ..*self
        }
    }
}

/// A list of expressions (`ExprList`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ExprList {
    /// `a[0..nExpr]`
    pub a: Vec<ExprListItem>,
}

/// A list of identifiers (`IdList`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct IdList {
    /// `a[].zName`
    pub a: Vec<Option<Vec<u8>>>,
}

/// `SrcItem.u1`
#[derive(Debug, Clone, Default, PartialEq)]
pub enum SrcU1 {
    /// Nothing.
    #[default]
    None,
    /// `zIndexedBy` (with `fg.isIndexedBy`)
    IndexedBy(Vec<u8>),
    /// `pFuncArg` (with `fg.isTabFunc`; `None` for no arguments)
    FuncArg(Option<Box<ExprList>>),
    /// `nRow` (for a multi-row VALUES)
    NRow(u32),
}

/// `SrcItem.u3`: the ON or USING clause.
#[derive(Debug, Clone, Default, PartialEq)]
pub enum OnOrUsing {
    /// Neither.
    #[default]
    None,
    /// `pOn`
    On(Box<Expr>),
    /// `pUsing` (with `fg.isUsing`)
    Using(Box<IdList>),
}

/// A subquery in a FROM clause (`Subquery`).
#[derive(Debug, Clone, PartialEq)]
pub struct Subquery {
    /// `pSelect`
    pub select: Box<Select>,
    /// `addrFillSub`
    pub addr_fill_sub: i32,
    /// `regReturn`
    pub reg_return: i32,
    /// `regResult`
    pub reg_result: i32,
}

/// `SrcItem.u4`
#[derive(Debug, Clone, Default, PartialEq)]
pub enum SrcU4 {
    /// Nothing.
    #[default]
    None,
    /// `zDatabase`: the schema name as written.
    Database(Vec<u8>),
    /// `pSubq` (with `fg.isSubquery`)
    Subq(Box<Subquery>),
    /// `pSchema` (with `fg.fixedSchema`): the database index.
    Schema(usize),
}

/// The flags of a [`SrcItem`] (`SrcItem.fg`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[allow(missing_docs)]
pub struct SrcItemFlags {
    pub jointype: u8,
    pub not_indexed: bool,
    pub is_indexed_by: bool,
    pub is_subquery: bool,
    pub is_tab_func: bool,
    pub is_correlated: bool,
    pub is_materialized: bool,
    pub via_coroutine: bool,
    pub is_recursive: bool,
    pub from_ddl: bool,
    pub is_cte: bool,
    pub not_cte: bool,
    pub is_using: bool,
    pub is_on: bool,
    pub is_synth_using: bool,
    pub is_nested_from: bool,
    pub rowid_used: bool,
    pub fixed_schema: bool,
    pub had_schema: bool,
    pub from_exists: bool,
}

/// One item of a FROM clause (`SrcItem`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SrcItem {
    /// `zName`
    pub z_name: Option<Vec<u8>>,
    /// `zAlias`
    pub z_alias: Option<Vec<u8>>,
    /// `fg`
    pub fg: SrcItemFlags,
    /// `iCursor`
    pub i_cursor: i32,
    /// `colUsed`
    pub col_used: u64,
    /// `u1`
    pub u1: SrcU1,
    /// `u3`
    pub u3: OnOrUsing,
    /// `u4`
    pub u4: SrcU4,
    /// `pSTab`: set when the FROM clause is expanded.
    pub tab: Option<TabRef>,
    /// `u2.pCteUse` (with `fg.isCte`)
    pub cte_use: Option<Shared<CteUse>>,
}

/// A FROM clause (`SrcList`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SrcList {
    /// `a[0..nSrc]`
    pub a: Vec<SrcItem>,
    /// `nAlloc`: C's allocated slots (its tree output tests for zero).
    pub n_alloc: u32,
}

/// A SELECT (`Select`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Select {
    /// `op`: `TK_SELECT`, `TK_UNION`, `TK_ALL`, `TK_INTERSECT`, `TK_EXCEPT`.
    pub op: u8,
    /// `nSelectRow`
    pub n_select_row: i16,
    /// `selFlags`: `SF_*`.
    pub sel_flags: u32,
    /// `iLimit`
    pub i_limit: i32,
    /// `iOffset`
    pub i_offset: i32,
    /// `selId`
    pub sel_id: u32,
    /// `pEList`
    pub e_list: Option<Box<ExprList>>,
    /// `pSrc`
    pub src: Option<Box<SrcList>>,
    /// `pWhere`
    pub where_: Option<Box<Expr>>,
    /// `pGroupBy`
    pub group_by: Option<Box<ExprList>>,
    /// `pHaving`
    pub having: Option<Box<Expr>>,
    /// `pOrderBy`
    pub order_by: Option<Box<ExprList>>,
    /// `pPrior`
    pub prior: Option<Box<Select>>,
    /// `pLimit`: a `TK_LIMIT` node (limit left, offset right).
    pub limit: Option<Box<Expr>>,
    /// `pWith`
    pub with: Option<Box<With>>,
    /// `pWin`: the window functions linked to the SELECT, first first:
    /// their identities ([`Window::id`]); the windows belong to their
    /// expressions.
    pub win: Vec<u32>,
    /// `pWinDefn`: the WINDOW clause, linked by `next_win`.
    pub win_defn: Option<Box<Window>>,
}

/// One common table expression (`Cte`).
#[derive(Debug, Clone, PartialEq)]
pub struct Cte {
    /// `zName`
    pub z_name: Vec<u8>,
    /// `pCols`
    pub cols: Option<Box<ExprList>>,
    /// `pSelect`
    pub select: Option<Box<Select>>,
    /// `zCteErr`
    pub z_cte_err: Option<&'static str>,
    /// `eM10d`
    pub e_m10d: u8,
    /// `pUse`: made when the CTE is first used.  Copies of the WITH clause
    /// on the parse context's stack share it with the tree's.
    pub p_use: Shared<Option<Shared<CteUse>>>,
}

/// A WITH clause (`With`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct With {
    /// `a[0..nCte]`
    pub a: Vec<Cte>,
    /// `bView`
    pub b_view: bool,
    /// `pOuter != 0`: the clause was pushed inside another (it then prints
    /// so).
    pub has_outer: bool,
}

/// A window, or a window definition (`Window`).  Each new one (from
/// `Default`) has an identity of its own.
#[derive(Debug, Clone, PartialEq)]
pub struct Window {
    /// `zName`
    pub z_name: Option<Vec<u8>>,
    /// `zBase`
    pub z_base: Option<Vec<u8>>,
    /// `pPartition`
    pub partition: Option<Box<ExprList>>,
    /// `pOrderBy`
    pub order_by: Option<Box<ExprList>>,
    /// `eFrmType`
    pub e_frm_type: u8,
    /// `eStart`
    pub e_start: u8,
    /// `eEnd`
    pub e_end: u8,
    /// `bImplicitFrame`
    pub b_implicit_frame: bool,
    /// `eExclude`
    pub e_exclude: u8,
    /// `pStart`
    pub start: Option<Box<Expr>>,
    /// `pEnd`
    pub end: Option<Box<Expr>>,
    /// `pNextWin`
    pub next_win: Option<Box<Window>>,
    /// `pFilter`
    pub filter: Option<Box<Expr>>,
    /// `bExprArgs`
    pub b_expr_args: bool,
    /// The window's identity (C's pointer), for [`Select::win`].
    pub id: u32,
    /// `regResult`: where the function's value is, once the SELECT that
    /// has it is rewritten for coding (copies keep it, as in C).
    pub reg_result: i32,
    /// `pWFunc`: the window function, once resolved: its name, argument
    /// count and flags.
    pub w_func: Option<(Vec<u8>, i16, u32)>,
}

/// One ON CONFLICT clause (`Upsert`), with the ones after it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Upsert {
    /// `pUpsertTarget`
    pub target: Option<Box<ExprList>>,
    /// `pUpsertTargetWhere`
    pub target_where: Option<Box<Expr>>,
    /// `pUpsertSet`
    pub set: Option<Box<ExprList>>,
    /// `pUpsertWhere`
    pub where_: Option<Box<Expr>>,
    /// `pNextUpsert`
    pub next: Option<Box<Upsert>>,
    /// `isDoUpdate`
    pub is_do_update: bool,
    /// `isDup`
    pub is_dup: bool,
}
