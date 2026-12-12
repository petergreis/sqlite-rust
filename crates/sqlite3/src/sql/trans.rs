//! BEGIN, COMMIT, ROLLBACK and savepoints (`build.c`:
//! `sqlite3BeginTransaction`, `sqlite3EndTransaction`, `sqlite3Savepoint`).
//!
//! Each statement asks the authorizer (`sqlite3AuthCheck`) first.

use super::ast::Token;
use super::parse::Parse;
use super::select::name_from_token;
use super::tk;
use crate::vdbe::opcodes::op;
use crate::vdbe::program::P4;

/// `SAVEPOINT_BEGIN`
pub const SAVEPOINT_BEGIN: i32 = 0;
/// `SAVEPOINT_RELEASE`
pub const SAVEPOINT_RELEASE: i32 = 1;
/// `SAVEPOINT_ROLLBACK`
pub const SAVEPOINT_ROLLBACK: i32 = 2;

/// `sqlite3BeginTransaction`: `ty` is `TK_DEFERRED`, `TK_IMMEDIATE` or
/// `TK_EXCLUSIVE`.
pub fn begin_transaction(p: &mut Parse, ty: u8) {
    if super::auth::denied(
        p,
        super::auth::action::TRANSACTION,
        Some(b"BEGIN"),
        None,
        None,
    ) {
        return;
    }
    if ty != tk::DEFERRED {
        let n_db = p.db.dbs.len();
        for i in 0..n_db {
            let read_only = p.db.dbs[i].bt.as_ref().is_some_and(|b| b.is_readonly());
            let e_txn = if read_only {
                0
            } else if ty == tk::EXCLUSIVE {
                2
            } else {
                1
            };
            let v = p.vdbe();
            v.add_op2(op::TRANSACTION, i as i32, e_txn);
            v.uses_btree(i);
        }
    }
    p.vdbe().add_op0(op::AUTO_COMMIT);
}

/// `sqlite3EndTransaction`: `ty` is `TK_COMMIT`, `TK_END` or
/// `TK_ROLLBACK`.
pub fn end_transaction(p: &mut Parse, ty: u8) {
    let is_rollback = i32::from(ty == tk::ROLLBACK);
    let z: &[u8] = if is_rollback != 0 {
        b"ROLLBACK"
    } else {
        b"COMMIT"
    };
    if super::auth::denied(p, super::auth::action::TRANSACTION, Some(z), None, None) {
        return;
    }
    p.vdbe().add_op2(op::AUTO_COMMIT, 1, is_rollback);
}

/// `sqlite3Savepoint`: `op_` is one of the `SAVEPOINT_*` operations.
pub fn savepoint(p: &mut Parse, op_: i32, name: &Token) {
    if let Some(z) = name_from_token(p, Some(name)) {
        p.vdbe();
        let az: [&[u8]; 3] = [b"BEGIN", b"RELEASE", b"ROLLBACK"];
        if super::auth::denied(
            p,
            super::auth::action::SAVEPOINT,
            Some(az[op_ as usize]),
            Some(&z),
            None,
        ) {
            return;
        }
        p.vdbe().add_op4(op::SAVEPOINT, op_, 0, 0, P4::Str(z));
    }
}
