//! VACUUM (`vacuum.c`: `sqlite3Vacuum`, the code generator's part; the
//! `OP_Vacuum` it codes runs `sqlite3RunVacuum`, which comes with the
//! public API, Phase 7).

use super::ast::{Expr, Token};
use super::parse::Parse;
use crate::vdbe::opcodes::op;

/// `sqlite3Vacuum`: VACUUM, of database `nm` if given, INTO `into` if given.
pub fn vacuum(p: &mut Parse, nm: Option<&Token>, into: Option<Box<Expr>>) {
    p.vdbe();
    if p.n_err > 0 {
        return;
    }
    let mut i_db = 0;
    if let Some(t) = nm {
        match super::build::two_part_name(p, t, t) {
            Some((d, _)) => i_db = d,
            None => return,
        }
    }
    if i_db != 1 {
        let mut i_into_reg = 0;
        if let Some(mut e) = into {
            if !super::resolve::resolve_self_reference(p, None, 0, Some(&mut e), None) {
                p.n_mem += 1;
                i_into_reg = p.n_mem;
                super::exprcode::expr_code(p, &mut e, i_into_reg);
            }
        }
        let v = p.vdbe();
        v.add_op2(op::VACUUM, i_db as i32, i_into_reg);
        v.uses_btree(i_db);
    }
}
