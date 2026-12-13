//! `ext/misc/remember.c`: `remember(V, PTR)` returns V and stores it in
//! the 64-bit integer PTR points to.  The port has no raw pointers in SQL,
//! so nothing is ever stored: V comes back.

use std::sync::Arc;

use sqlite3::connection::Connection;
use sqlite3::error::ErrorCode;
use sqlite3::vdbe::func::{FuncContext, FuncImpl};
use sqlite3::vdbe::mem::Mem;

/// `rememberFunc`
fn remember(ctx: &mut FuncContext<'_>, args: &mut [Mem]) {
    ctx.result_int(args[0].int_value());
}

/// `sqlite3_remember_init`
pub(super) fn init(db: &mut Connection) -> ErrorCode {
    match db.create_function(
        "remember",
        2,
        1,
        FuncImpl::Scalar(Arc::new(remember)),
        false,
    ) {
        Ok(()) => ErrorCode::OK,
        Err(rc) => rc,
    }
}
