//! The parse context (`Parse` in `sqliteInt.h`): what the grammar actions
//! and, later, the code generators share while one statement is compiled.

use crate::connection::Connection;
use crate::error::ErrorCode;
use crate::util::vlist::VList;

use super::ast::{ExprList, Token, With};
use super::schema::{Table, Trigger};

/// `SQLITE_VNBMC`: how many 64-bit words cache which variable numbers
/// have names.
const VNBMC: usize = 2;

/// The state of one compilation (`Parse`).
#[derive(Debug)]
pub struct Parse<'a> {
    /// `db`
    pub db: &'a mut Connection,
    /// The SQL text the tokens point into (`zTail` at the start).
    pub sql: &'a [u8],
    /// `zErrMsg`
    pub z_err_msg: Option<Vec<u8>>,
    /// `rc`
    pub rc: ErrorCode,
    /// `nErr`
    pub n_err: i32,
    /// `nested`: parsing SQL made by `sqlite3NestedParse`.
    pub nested: u8,
    /// `explain`: 1 for EXPLAIN, 2 for EXPLAIN QUERY PLAN.
    pub explain: u8,
    /// `nSelect`: the last `selId` handed out.
    pub n_select: u32,
    /// `nVar`: the largest parameter number used.
    pub n_var: i32,
    /// `pVList`: the names of named parameters.
    pub v_list: VList,
    /// `aVnbmc`: which parameter numbers below 128 have names.
    a_vnbmc: [u64; VNBMC],
    /// `pWith`: the WITH clauses in scope, innermost last (C links them
    /// through `With.pOuter`).
    pub with: Vec<With>,
    /// `bReturning` and `u1.d.pReturning->pReturnEL`: the RETURNING list.
    pub returning: Option<Box<ExprList>>,
    /// `sLastToken`: the token being parsed.
    pub s_last_token: Token,
    /// `isCreate`/`disableLookaside`: inside a CREATE statement.
    pub disable_lookaside: u32,
    /// Set by the grammar's `cmdx ::= cmd` action: the statement is complete
    /// (C's `pParse->rc == SQLITE_DONE` after `sqlite3FinishCoding`).
    pub done: bool,
    /// `bReturning`
    pub b_returning: bool,
    /// `hasCompound`: there is a compound SELECT other than UNION ALL.
    pub has_compound: bool,
    /// `bHasWith`: there is a WITH clause.
    pub b_has_with: bool,
    /// `pNewTrigger`: the trigger a CREATE TRIGGER is building.
    pub new_trigger: Option<Box<Trigger>>,
    /// `pNewTable`: the table a CREATE TABLE or VIEW is building.
    pub new_table: Option<Box<Table>>,
    /// `u1.cr.constraintName`
    pub constraint_name: Token,
    /// `sNameToken`: the name of the object a CREATE makes.
    pub s_name_token: Token,
    /// `iPkSortOrder`: ASC or DESC of an INTEGER PRIMARY KEY.
    pub i_pk_sort_order: u8,
    /// `nHeight`: the depth of the expressions being resolved.
    pub n_height: i32,
    /// `checkSchema`: an error may come from an out-of-date schema.
    pub check_schema: bool,
    /// `isCreate` (C's debug builds): a CREATE statement's `createkw`.
    pub is_create: bool,
    /// The trees the grammar actions hand on, printed as C's tree viewer
    /// prints them (see `tools/golden/tree_patch.py`), when not `None`.
    /// The code generators that would take them are not ported yet.
    pub tree_trace: Option<Vec<u8>>,
    /// The offset of the last token given to the parser (`sLastToken`).
    pub last_token: Option<usize>,
    /// `db->suppressErr`: errors are counted by the caller, not recorded.
    pub suppress_err: bool,
    /// `nTab`: cursors handed out.
    pub n_tab: i32,
    /// `nNestSel`: how deep subqueries and views are nested.
    pub n_nest_sel: i32,
    /// `bHasExists`: there is an EXISTS subquery.
    pub b_has_exists: bool,
    /// When not `None`, "cmd ::= select" expands and resolves its SELECT
    /// and prints it here (see `tools/golden/resolve_patch.py`); the code
    /// generator that would do so is not ported yet.
    pub resolve_trace: Option<Vec<u8>>,
}

impl<'a> Parse<'a> {
    /// `sqlite3ParseObjectInit`
    pub fn new(db: &'a mut Connection, sql: &'a [u8]) -> Parse<'a> {
        Parse {
            db,
            sql,
            z_err_msg: None,
            rc: ErrorCode::OK,
            n_err: 0,
            nested: 0,
            explain: 0,
            n_select: 0,
            n_var: 0,
            v_list: VList::new(),
            a_vnbmc: [0; VNBMC],
            with: Vec::new(),
            returning: None,
            s_last_token: Token::default(),
            disable_lookaside: 0,
            done: false,
            b_returning: false,
            has_compound: false,
            b_has_with: false,
            new_trigger: None,
            new_table: None,
            constraint_name: Token::default(),
            s_name_token: Token::default(),
            i_pk_sort_order: 0,
            n_height: 0,
            check_schema: false,
            is_create: false,
            tree_trace: None,
            last_token: None,
            suppress_err: false,
            n_tab: 0,
            n_nest_sel: 0,
            b_has_exists: false,
            resolve_trace: None,
        }
    }

    /// The text of token `t`.
    pub fn text(&self, t: &Token) -> &'a [u8] {
        match t.z {
            Some(z) => &self.sql[z..z + t.n],
            None => &[],
        }
    }

    /// `sqlite3DbStrNDup` of a token's text (`None` for a null token).
    pub fn token_str(&self, t: &Token) -> Option<Vec<u8>> {
        t.z.map(|_| self.text(t).to_vec())
    }

    /// `sqlite3ErrorMsg`: record an error (the first nErr is kept counting;
    /// the message is the last one).
    pub fn error_msg(&mut self, msg: impl AsRef<str>) {
        if self.suppress_err {
            return;
        }
        self.n_err += 1;
        // (Names and SQL text in the message go in byte for byte.)
        self.z_err_msg = Some(crate::util::bstr::resolve(msg.as_ref()));
        self.rc = ErrorCode::ERROR;
        self.with.clear();
    }

    /// [`Parse::error_msg`] with a message already in bytes.
    pub fn error_msg_bytes(&mut self, msg: Vec<u8>) {
        if self.suppress_err {
            return;
        }
        self.n_err += 1;
        self.z_err_msg = Some(msg);
        self.rc = ErrorCode::ERROR;
        self.with.clear();
    }

    /// `db->init.busy`: whether a schema is being read.
    pub fn init_busy(&self) -> bool {
        self.db.init.busy != 0
    }

    /// `db->aLimit[i]`
    pub fn limit(&self, i: usize) -> i32 {
        self.db.limit(i)
    }

    /// Whether parameter `x` (below 128) is known to have a name.
    pub(crate) fn vnbmc_has(&self, x: i32) -> Option<bool> {
        let x = x as usize;
        (x < VNBMC * 64).then(|| self.a_vnbmc[x >> 6] & (1u64 << (x & 63)) != 0)
    }

    pub(crate) fn vnbmc_set(&mut self, x: i32) {
        let x = x as usize;
        if x < VNBMC * 64 {
            self.a_vnbmc[x >> 6] |= 1u64 << (x & 63);
        }
    }
}
