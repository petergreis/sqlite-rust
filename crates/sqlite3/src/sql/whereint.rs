//! The query planner's types (`whereInt.h`): WHERE clauses and their terms,
//! the cursor masks, loops, paths and levels.

use std::cell::Cell;

use super::ast::{Expr, ExprList};
use super::schema::LogEst;
use super::tk;

/// `Bitmask`: one bit per cursor of a FROM clause.
pub type Bitmask = u64;

/// `BMS`: the number of bits in a [`Bitmask`].
pub const BMS: i32 = 64;

/// `ALLBITS`
pub const ALLBITS: Bitmask = !0;

/// `MASKBIT`
pub fn maskbit(n: i32) -> Bitmask {
    1u64 << n
}

/// `XN_ROWID`: the rowid as an index column.
pub const XN_ROWID: i32 = -1;
/// `XN_EXPR`: an expression as an index column.
pub const XN_EXPR: i32 = -2;

/// `WO_*`: the operators a term can have.
pub mod wo {
    #![allow(missing_docs)]
    use super::tk;
    pub const IN: u16 = 0x0001;
    pub const EQ: u16 = 0x0002;
    pub const LT: u16 = EQ << (tk::LT - tk::EQ);
    pub const LE: u16 = EQ << (tk::LE - tk::EQ);
    pub const GT: u16 = EQ << (tk::GT - tk::EQ);
    pub const GE: u16 = EQ << (tk::GE - tk::EQ);
    pub const AUX: u16 = 0x0040;
    pub const IS: u16 = 0x0080;
    pub const ISNULL: u16 = 0x0100;
    pub const OR: u16 = 0x0200;
    pub const AND: u16 = 0x0400;
    pub const EQUIV: u16 = 0x0800;
    pub const NOOP: u16 = 0x1000;
    pub const ROWVAL: u16 = 0x2000;
    pub const ALL: u16 = 0x3fff;
    pub const SINGLE: u16 = 0x01ff;
}

/// `TERM_*`: the flags of a term.
pub mod term {
    #![allow(missing_docs)]
    pub const DYNAMIC: u16 = 0x0001;
    pub const VIRTUAL: u16 = 0x0002;
    pub const CODED: u16 = 0x0004;
    pub const COPIED: u16 = 0x0008;
    pub const ORINFO: u16 = 0x0010;
    pub const ANDINFO: u16 = 0x0020;
    pub const OK: u16 = 0x0040;
    pub const VNULL: u16 = 0x0080;
    pub const LIKEOPT: u16 = 0x0100;
    pub const LIKECOND: u16 = 0x0200;
    pub const LIKE: u16 = 0x0400;
    pub const IS: u16 = 0x0800;
    pub const VARSELECT: u16 = 0x1000;
    pub const HEURTRUTH: u16 = 0x2000;
    /// `TERM_HIGHTRUTH` is 0 without `SQLITE_ENABLE_STAT4`.
    pub const HIGHTRUTH: u16 = 0;
    pub const SLICE: u16 = 0x8000;
}

/// `WHERE_*`: the flags of a loop (`wsFlags`).
pub mod ws {
    #![allow(missing_docs)]
    pub const COLUMN_EQ: u32 = 0x0000_0001;
    pub const COLUMN_RANGE: u32 = 0x0000_0002;
    pub const COLUMN_IN: u32 = 0x0000_0004;
    pub const COLUMN_NULL: u32 = 0x0000_0008;
    pub const CONSTRAINT: u32 = 0x0000_000f;
    pub const TOP_LIMIT: u32 = 0x0000_0010;
    pub const BTM_LIMIT: u32 = 0x0000_0020;
    pub const BOTH_LIMIT: u32 = 0x0000_0030;
    pub const IDX_ONLY: u32 = 0x0000_0040;
    pub const IPK: u32 = 0x0000_0100;
    pub const INDEXED: u32 = 0x0000_0200;
    pub const VIRTUALTABLE: u32 = 0x0000_0400;
    pub const IN_ABLE: u32 = 0x0000_0800;
    pub const ONEROW: u32 = 0x0000_1000;
    pub const MULTI_OR: u32 = 0x0000_2000;
    pub const AUTO_INDEX: u32 = 0x0000_4000;
    pub const SKIPSCAN: u32 = 0x0000_8000;
    pub const UNQ_WANTED: u32 = 0x0001_0000;
    pub const PARTIALIDX: u32 = 0x0002_0000;
    pub const IN_EARLYOUT: u32 = 0x0004_0000;
    pub const BIGNULL_SORT: u32 = 0x0008_0000;
    pub const IN_SEEKSCAN: u32 = 0x0010_0000;
    pub const TRANSCONS: u32 = 0x0020_0000;
    pub const BLOOMFILTER: u32 = 0x0040_0000;
    pub const SELFCULL: u32 = 0x0080_0000;
    pub const OMIT_OFFSET: u32 = 0x0100_0000;
    pub const COROUTINE: u32 = 0x0200_0000;
    pub const EXPRIDX: u32 = 0x0400_0000;
}

/// One step from an expression node to a child: where a term split from
/// a sub-clause came from in the expression the sub-clause was split
/// from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// `pLeft`
    Left,
    /// `pRight`
    Right,
    /// `x.pList->a[i].pExpr`
    List(u16),
}

/// The node at `path` below `e`.
pub fn node_at_mut<'e>(e: &'e mut Expr, path: &[Step]) -> &'e mut Expr {
    let mut x = e;
    for s in path {
        x = match *s {
            Step::Left => x.left.as_deref_mut().expect("a left operand"),
            Step::Right => x.right.as_deref_mut().expect("a right operand"),
            Step::List(i) => match &mut x.x {
                super::ast::ExprX::List(l) => {
                    l.a[usize::from(i)].expr.as_deref_mut().expect("an item")
                }
                _ => unreachable!("no list"),
            },
        };
    }
    x
}

/// The steps `sqlite3ExprSkipCollateAndLikely` takes from `e`.
pub fn skip_collate_and_likely_path(e: &Expr) -> Vec<Step> {
    use super::ast::ep;
    let mut path = Vec::new();
    let mut e = e;
    while e.has(ep::SKIP | ep::UNLIKELY) {
        if e.has(ep::UNLIKELY) {
            match e
                .list()
                .and_then(|l| l.a.first())
                .and_then(|i| i.expr.as_deref())
            {
                Some(x) => {
                    path.push(Step::List(0));
                    e = x;
                }
                None => break,
            }
        } else if e.op == tk::COLLATE {
            match e.left.as_deref() {
                Some(x) => {
                    path.push(Step::Left);
                    e = x;
                }
                None => break,
            }
        } else {
            break;
        }
    }
    path
}

/// A term of a WHERE clause (`WhereTerm`).
///
/// C's terms point into the expression tree; here a term owns its
/// expression.  A term split from a sub-clause (the operands of an OR, the
/// conjuncts of one of those) records where it came from (`origin`), and
/// its expression is copied back there once it has been analyzed, as C's
/// changes in place would show (`exprCommute`, for one).
#[derive(Debug, Clone)]
pub struct WhereTerm {
    /// `pExpr`
    pub expr: Box<Expr>,
    /// `truthProb`
    pub truth_prob: Cell<LogEst>,
    /// `wtFlags`
    pub wt_flags: Cell<u16>,
    /// `eOperator`
    pub e_operator: u16,
    /// `nChild`
    pub n_child: u8,
    /// `eMatchOp`
    pub e_match_op: u8,
    /// `iParent`
    pub i_parent: i32,
    /// `leftCursor`
    pub left_cursor: i32,
    /// `u.x.leftColumn`
    pub left_column: i32,
    /// `u.x.iField`
    pub i_field: i32,
    /// `u.pOrInfo->wc` or `u.pAndInfo->wc`
    pub sub: Option<Box<WhereClause>>,
    /// `u.pOrInfo->indexable`
    pub or_indexable: Bitmask,
    /// `prereqRight`
    pub prereq_right: Bitmask,
    /// `prereqAll`
    pub prereq_all: Bitmask,
    /// Where the term came from in the expression its clause was split
    /// from (terms of sub-clauses only).
    pub origin: Option<Vec<Step>>,
}

impl WhereTerm {
    /// The flags.
    pub fn flags(&self) -> u16 {
        self.wt_flags.get()
    }

    /// Sets flags.
    pub fn set_flags(&self, f: u16) {
        self.wt_flags.set(self.wt_flags.get() | f);
    }

    /// Clears flags.
    pub fn clear_flags(&self, f: u16) {
        self.wt_flags.set(self.wt_flags.get() & !f);
    }
}

/// A WHERE clause split on AND (or an OR split on OR) (`WhereClause`).
#[derive(Debug, Clone, Default)]
pub struct WhereClause {
    /// `op`: `TK_AND` or `TK_OR`.
    pub op: u8,
    /// `hasOr`
    pub has_or: bool,
    /// `nBase`: the terms that are not virtual.
    pub n_base: usize,
    /// `a[0..nTerm]`
    pub a: Vec<WhereTerm>,
}

/// `WhereMaskSet`: the cursors of a FROM clause, in mask-bit order.
#[derive(Debug, Clone, Default)]
pub struct WhereMaskSet {
    /// `bVarSelect`
    pub b_var_select: Cell<bool>,
    /// `ix[0..n]`
    pub ix: Vec<i32>,
}

impl WhereMaskSet {
    /// `sqlite3WhereGetMask`
    pub fn get_mask(&self, i_cursor: i32) -> Bitmask {
        if self.ix.first() == Some(&i_cursor) {
            return 1;
        }
        for (i, &c) in self.ix.iter().enumerate().skip(1) {
            if c == i_cursor {
                return maskbit(i as i32);
            }
        }
        0
    }

    /// `createMask`
    pub fn create_mask(&mut self, i_cursor: i32) {
        self.ix.push(i_cursor);
    }
}

/// `ExprList` with its items' expressions, for usage masks.
pub fn list_exprs(l: Option<&ExprList>) -> impl Iterator<Item = &Expr> {
    l.into_iter()
        .flat_map(|l| l.a.iter().filter_map(|i| i.expr.as_deref()))
}
