//! `ext/misc/stmtrand.c`: `stmtrand(SEED)`, a pseudo-random sequence that
//! starts again (from SEED) in every statement.

use std::sync::Arc;

use sqlite3::connection::Connection;
use sqlite3::error::ErrorCode;
use sqlite3::vdbe::func::{FuncContext, FuncImpl};
use sqlite3::vdbe::mem::Mem;

/// `STMTRAND_KEY`: the statement-wide auxiliary data slot.
const KEY: i32 = -4_418_371;

/// `Stmtrand`
struct State {
    x: u32,
    y: u32,
}

/// `stmtrandFunc`
fn stmtrand(ctx: &mut FuncContext<'_>, args: &mut [Mem]) {
    if ctx.get_auxdata(KEY).is_none() {
        let seed = args.first_mut().map_or(0, |a| a.int_value() as i32 as u32);
        ctx.set_auxdata(
            KEY,
            Box::new(State {
                x: seed | 1,
                y: seed,
            }),
        );
    }
    let Some(p) = ctx.get_auxdata(KEY).and_then(|a| a.downcast_mut::<State>()) else {
        ctx.result_error_nomem();
        return;
    };
    p.x = (p.x >> 1) ^ ((1u32.wrapping_add(!(p.x & 1))) & 0xd000_0001);
    p.y = p.y.wrapping_mul(1_103_515_245).wrapping_add(12345);
    let v = ((p.x ^ p.y) & 0x7fff_ffff) as i64;
    ctx.result_int(v);
}

/// `sqlite3_stmtrand_init`
pub(super) fn init(db: &mut Connection) -> ErrorCode {
    for n in [1, 0] {
        if let Err(rc) = db.create_function(
            "stmtrand",
            n,
            1,
            FuncImpl::Scalar(Arc::new(stmtrand)),
            false,
        ) {
            return rc;
        }
    }
    ErrorCode::OK
}
