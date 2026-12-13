//! `ext/misc/eval.c`: the SQL function `eval(SQL, SEP)`, which runs `SQL`
//! and returns the values of its rows joined by `SEP` (a space by
//! default).

use std::cell::Cell;
use std::sync::Arc;

use sqlite3::connection::Connection;
use sqlite3::error::ErrorCode;
use sqlite3::sql::callback::DIRECTONLY;
use sqlite3::utf::Encoding;
use sqlite3::vdbe::func::{ConnFnResult, FuncImpl};
use sqlite3::vdbe::mem::Mem;

thread_local! {
    /// The depth of eval() calls ("eval-extension-depth", kept as client
    /// data on the connection in C).
    static DEPTH: Cell<i32> = const { Cell::new(0) };
}

/// `sqlEvalFunc`
fn eval(db: &mut Connection, args: &mut [Mem]) -> ConnFnResult {
    let Some(sql) = args[0].value_text(Encoding::Utf8).map(<[u8]>::to_vec) else {
        return Ok(Mem::null());
    };
    let sep = if args.len() > 1 {
        match args[1].value_text(Encoding::Utf8) {
            Some(s) => s.to_vec(),
            None => return Ok(Mem::null()),
        }
    } else {
        b" ".to_vec()
    };
    let prior = DEPTH.with(Cell::get);
    let depth = prior + 1;
    if depth > 4 {
        return Err((ErrorCode::ERROR, b"eval() nested too deep".to_vec()));
    }
    DEPTH.with(|d| d.set(depth));
    let mut out: Vec<u8> = Vec::new();
    // (C's buffer: NULL, a NULL result, until a value is written.)
    let mut any = false;
    let mut cb = |vals: &[Option<Vec<u8>>], _names: &[Vec<u8>]| {
        for v in vals {
            any = true;
            // (As C: no separator while nothing has been written.)
            if !out.is_empty() {
                out.extend_from_slice(&sep);
            }
            out.extend_from_slice(v.as_deref().unwrap_or_default());
        }
        true
    };
    let r = db.exec(&sql, Some(&mut cb));
    DEPTH.with(|d| d.set(prior));
    match r {
        Err((_, m)) => Err((ErrorCode::ERROR, m)),
        Ok(()) if !any => Ok(Mem::null()),
        Ok(()) => Ok(Mem::from_text(&out, Encoding::Utf8)),
    }
}

/// `sqlite3_eval_init`
pub(super) fn init(db: &mut Connection) -> ErrorCode {
    let flags = 1 | DIRECTONLY;
    let f = || FuncImpl::Connection(Arc::new(eval));
    let rc = db.create_connection_function_flags("eval", 1, flags, f());
    if rc != ErrorCode::OK {
        return rc;
    }
    db.create_connection_function_flags("eval", 2, flags, f())
}
