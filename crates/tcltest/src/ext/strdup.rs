//! `ext/misc/strdup.c`: `strdup(X)`, a copy of X made by the function
//! (a test of result destructors in C): a blob stays a blob, anything else
//! becomes its text up to the first NUL.

use std::sync::Arc;

use sqlite3::connection::Connection;
use sqlite3::error::ErrorCode;
use sqlite3::utf::Encoding;
use sqlite3::vdbe::func::{FuncContext, FuncImpl};
use sqlite3::vdbe::mem::{datatype, Mem};

/// `strdupfunc`
fn strdup(ctx: &mut FuncContext<'_>, args: &mut [Mem]) {
    match args[0].value_type() {
        datatype::NULL => {}
        datatype::BLOB => {
            let z = args[0].value_blob().map(<[u8]>::to_vec).unwrap_or_default();
            ctx.result_blob(&z);
        }
        _ => {
            if let Some(z) = args[0].value_text(Encoding::Utf8) {
                // (strlen())
                let n = z.iter().position(|&c| c == 0).unwrap_or(z.len());
                let z = z[..n].to_vec();
                ctx.result_text(&z);
            }
        }
    }
}

/// `sqlite3_strdup_init`
pub(super) fn init(db: &mut Connection) -> ErrorCode {
    match db.create_function("strdup", 1, 1, FuncImpl::Scalar(Arc::new(strdup)), false) {
        Ok(()) => ErrorCode::OK,
        Err(rc) => rc,
    }
}
