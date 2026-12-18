//! Application-defined functions and collations: `sqlite3_create_*`,
//! `sqlite3_context`, `sqlite3_value` and `sqlite3_result_*`.

use std::ffi::{c_char, c_double, c_int, c_void};
use std::ptr;
use std::sync::Arc;

use port::error::ErrorCode;
use port::utf::Encoding;
use port::vdbe::func::{AggregateFunction, FuncContext, FuncImpl};
use port::vdbe::mem::Mem;

use crate::{
    SQLITE_MISUSE, bytes, conn, cstr, destroy, guard, sqlite3, sqlite3_destructor, sqlite3_int64,
    sqlite3_uint64,
};

/// A function's call context (`sqlite3_context*`): valid during the call.
pub struct sqlite3_context {
    ctx: *mut FuncContext<'static>,
    user: *mut c_void,
    db: *mut sqlite3,
}

/// An argument of a function (`sqlite3_value*`): valid during the call.
pub struct sqlite3_value {
    mem: *mut Mem,
    /// The text or blob last returned for it.
    bytes: Vec<u8>,
}

/// The application's data for a function or collation, destroyed (by its
/// `xDestroy`) when the last definition using it goes.
struct UserData {
    p: *mut c_void,
    destroy: Option<unsafe extern "C" fn(*mut c_void)>,
}

// SAFETY: the pointer is the application's, handed back only to its own
// callbacks (as C SQLite does, from whatever thread uses the connection).
unsafe impl Send for UserData {}
// SAFETY: as above; the port never dereferences it.
unsafe impl Sync for UserData {}

impl Drop for UserData {
    fn drop(&mut self) {
        if let Some(d) = self.destroy {
            // SAFETY: the application's destructor for its own data.
            unsafe { d(self.p) };
        }
    }
}

/// A connection handle's address, for `sqlite3_context_db_handle`.
#[derive(Clone, Copy)]
struct DbPtr(*mut sqlite3);
// SAFETY: only handed back to the application, as C does.
unsafe impl Send for DbPtr {}
// SAFETY: as above.
unsafe impl Sync for DbPtr {}

/// `xFunc` and `xStep`/`xInverse`
type XFunc = unsafe extern "C" fn(*mut sqlite3_context, c_int, *mut *mut sqlite3_value);
/// `xFinal` and `xValue`
type XFinal = unsafe extern "C" fn(*mut sqlite3_context);

/// Call `f` with a C context and C values made for `ctx` and `args`.
fn call_c(
    ctx: &mut FuncContext<'_>,
    args: &mut [Mem],
    user: &UserData,
    db: DbPtr,
    f: impl FnOnce(*mut sqlite3_context, c_int, *mut *mut sqlite3_value),
) {
    let mut vals: Vec<sqlite3_value> = args
        .iter_mut()
        .map(|m| sqlite3_value {
            mem: m,
            bytes: Vec::new(),
        })
        .collect();
    let mut ptrs: Vec<*mut sqlite3_value> = vals.iter_mut().map(|v| v as *mut _).collect();
    let mut c = sqlite3_context {
        ctx: (ctx as *mut FuncContext<'_>).cast::<FuncContext<'static>>(),
        user: user.p,
        db: db.0,
    };
    f(&mut c, ptrs.len() as c_int, ptrs.as_mut_ptr());
    drop(vals);
}

/// The C callbacks of an aggregate or window function.
struct CAggregate {
    step: XFunc,
    finalize: XFinal,
    value: Option<XFinal>,
    inverse: Option<XFunc>,
    user: Arc<UserData>,
    db: DbPtr,
}

impl AggregateFunction for CAggregate {
    fn step(&self, ctx: &mut FuncContext<'_>, args: &mut [Mem]) {
        let f = self.step;
        // SAFETY: the application's callback with a context and values
        // that live until it returns.
        call_c(ctx, args, &self.user, self.db, |c, n, v| unsafe {
            f(c, n, v)
        });
    }
    fn finalize(&self, ctx: &mut FuncContext<'_>) {
        let f = self.finalize;
        // SAFETY: as above.
        call_c(ctx, &mut [], &self.user, self.db, |c, _, _| unsafe { f(c) });
    }
    fn value(&self, ctx: &mut FuncContext<'_>) {
        if let Some(f) = self.value {
            // SAFETY: as above.
            call_c(ctx, &mut [], &self.user, self.db, |c, _, _| unsafe { f(c) });
        }
    }
    fn inverse(&self, ctx: &mut FuncContext<'_>, args: &mut [Mem]) {
        if let Some(f) = self.inverse {
            // SAFETY: as above.
            call_c(ctx, args, &self.user, self.db, |c, n, v| unsafe {
                f(c, n, v)
            });
        }
    }
}

/// The definition behind the `sqlite3_create_*function*` calls.
///
/// # Safety
/// `db` is null or a live handle; `name` NUL-terminated.
#[allow(clippy::too_many_arguments)]
unsafe fn create(
    db: *mut sqlite3,
    name: *const c_char,
    n_arg: c_int,
    e_text_rep: c_int,
    p_app: *mut c_void,
    x_func: Option<XFunc>,
    x_step: Option<XFunc>,
    x_final: Option<XFinal>,
    x_value: Option<XFinal>,
    x_inverse: Option<XFunc>,
    x_destroy: Option<unsafe extern "C" fn(*mut c_void)>,
    window: bool,
) -> c_int {
    // From here on the data belongs to the definition: dropping the last
    // copy (also on error, as in C) calls `xDestroy`.
    let user = Arc::new(UserData {
        p: p_app,
        destroy: x_destroy,
    });
    // SAFETY: null or a live handle, as the C API requires.
    let Some(c) = (unsafe { conn(db) }) else {
        return SQLITE_MISUSE;
    };
    // SAFETY: NUL-terminated, as the C API requires.
    let Some(name) = (unsafe { cstr(name) }) else {
        return SQLITE_MISUSE;
    };
    let name = String::from_utf8_lossy(name).into_owned();
    let dbp = DbPtr(db);
    let imp = match (x_func, x_step, x_final) {
        (Some(f), None, None) if !window => {
            let u = Arc::clone(&user);
            FuncImpl::Scalar(Arc::new(
                move |ctx: &mut FuncContext<'_>, args: &mut [Mem]| {
                    // SAFETY: the application's callback with a context and
                    // values that live until it returns.
                    call_c(ctx, args, &u, dbp, |c, n, v| unsafe { f(c, n, v) });
                },
            ))
        }
        (None, Some(s), Some(fin)) => {
            if window && (x_value.is_none() || x_inverse.is_none()) {
                return SQLITE_MISUSE;
            }
            FuncImpl::Aggregate(Arc::new(CAggregate {
                step: s,
                finalize: fin,
                value: x_value,
                inverse: x_inverse,
                user: Arc::clone(&user),
                db: dbp,
            }))
        }
        (None, None, None) => FuncImpl::None,
        _ => return SQLITE_MISUSE,
    };
    drop(user);
    guard(crate::SQLITE_INTERNAL, || {
        match c.create_function(&name, n_arg, e_text_rep as u32, imp, window) {
            Ok(()) => crate::SQLITE_OK,
            Err(e) => e.0,
        }
    })
}

/// `sqlite3_create_function`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_create_function(
    db: *mut sqlite3,
    name: *const c_char,
    n_arg: c_int,
    e_text_rep: c_int,
    p_app: *mut c_void,
    x_func: Option<XFunc>,
    x_step: Option<XFunc>,
    x_final: Option<XFinal>,
) -> c_int {
    // SAFETY: forwarded.
    unsafe {
        create(
            db, name, n_arg, e_text_rep, p_app, x_func, x_step, x_final, None, None, None, false,
        )
    }
}

/// `sqlite3_create_function_v2`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_create_function_v2(
    db: *mut sqlite3,
    name: *const c_char,
    n_arg: c_int,
    e_text_rep: c_int,
    p_app: *mut c_void,
    x_func: Option<XFunc>,
    x_step: Option<XFunc>,
    x_final: Option<XFinal>,
    x_destroy: Option<unsafe extern "C" fn(*mut c_void)>,
) -> c_int {
    // SAFETY: forwarded.
    unsafe {
        create(
            db, name, n_arg, e_text_rep, p_app, x_func, x_step, x_final, None, None, x_destroy,
            false,
        )
    }
}

/// `sqlite3_create_window_function`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_create_window_function(
    db: *mut sqlite3,
    name: *const c_char,
    n_arg: c_int,
    e_text_rep: c_int,
    p_app: *mut c_void,
    x_step: Option<XFunc>,
    x_final: Option<XFinal>,
    x_value: Option<XFinal>,
    x_inverse: Option<XFunc>,
    x_destroy: Option<unsafe extern "C" fn(*mut c_void)>,
) -> c_int {
    // SAFETY: forwarded.
    unsafe {
        create(
            db, name, n_arg, e_text_rep, p_app, None, x_step, x_final, x_value, x_inverse,
            x_destroy, true,
        )
    }
}

/// `sqlite3_create_collation_v2`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_create_collation_v2(
    db: *mut sqlite3,
    name: *const c_char,
    e_text_rep: c_int,
    p_arg: *mut c_void,
    x_compare: Option<
        unsafe extern "C" fn(*mut c_void, c_int, *const c_void, c_int, *const c_void) -> c_int,
    >,
    x_destroy: Option<unsafe extern "C" fn(*mut c_void)>,
) -> c_int {
    let user = Arc::new(UserData {
        p: p_arg,
        destroy: x_destroy,
    });
    // SAFETY: null or a live handle, as the C API requires.
    let Some(c) = (unsafe { conn(db) }) else {
        return SQLITE_MISUSE;
    };
    // SAFETY: NUL-terminated, as the C API requires.
    let Some(name) = (unsafe { cstr(name) }) else {
        return SQLITE_MISUSE;
    };
    let name = String::from_utf8_lossy(name).into_owned();
    let cmp = x_compare.map(|f| -> port::vdbe::mem::CollFn {
        let u = Arc::clone(&user);
        Box::new(move |a: &[u8], b: &[u8]| {
            // SAFETY: the application's comparison, given both strings
            // with their lengths.
            unsafe {
                f(
                    u.p,
                    a.len() as c_int,
                    a.as_ptr().cast(),
                    b.len() as c_int,
                    b.as_ptr().cast(),
                )
            }
        })
    });
    drop(user);
    guard(crate::SQLITE_INTERNAL, || {
        match c.create_collation(&name, e_text_rep as u32, cmp) {
            Ok(()) => crate::SQLITE_OK,
            Err(e) => e.0,
        }
    })
}

/// `sqlite3_create_collation`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_create_collation(
    db: *mut sqlite3,
    name: *const c_char,
    e_text_rep: c_int,
    p_arg: *mut c_void,
    x_compare: Option<
        unsafe extern "C" fn(*mut c_void, c_int, *const c_void, c_int, *const c_void) -> c_int,
    >,
) -> c_int {
    // SAFETY: forwarded.
    unsafe { sqlite3_create_collation_v2(db, name, e_text_rep, p_arg, x_compare, None) }
}

// ---------------------------------------------------------------------------
// The context
// ---------------------------------------------------------------------------

/// The function context behind a C context.
///
/// # Safety
/// `c` is null or the context of a call in progress.
unsafe fn fctx<'a>(c: *mut sqlite3_context) -> Option<&'a mut FuncContext<'static>> {
    if c.is_null() {
        return None;
    }
    // SAFETY: a context made by `call_c`, valid while its call runs.
    Some(unsafe { &mut *(*c).ctx })
}

/// `sqlite3_user_data`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_user_data(c: *mut sqlite3_context) -> *mut c_void {
    if c.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: the context of a call in progress.
    unsafe { (*c).user }
}

/// `sqlite3_context_db_handle`: the connection may be read only through
/// the context while the function runs.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_context_db_handle(c: *mut sqlite3_context) -> *mut sqlite3 {
    if c.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: the context of a call in progress.
    unsafe { (*c).db }
}

/// The state of a C aggregate: zeroed bytes, as C's.
#[derive(Debug, Clone, Default)]
struct AggBytes(Vec<u64>);

/// `sqlite3_aggregate_context`: `n` zeroed bytes kept across the calls of
/// one aggregate (null for `n <= 0` before the first `n > 0` call).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_aggregate_context(
    c: *mut sqlite3_context,
    n: c_int,
) -> *mut c_void {
    // SAFETY: the context of a call in progress.
    let Some(ctx) = (unsafe { fctx(c) }) else {
        return ptr::null_mut();
    };
    if n <= 0 {
        return ctx
            .existing_aggregate_context::<AggBytes>()
            .map_or(ptr::null_mut(), |a| a.0.as_mut_ptr().cast());
    }
    let a = ctx.aggregate_context::<AggBytes>();
    if a.0.is_empty() {
        a.0 = vec![0; (n as usize).div_ceil(8)];
    }
    a.0.as_mut_ptr().cast()
}

/// `sqlite3_result_null`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_result_null(c: *mut sqlite3_context) {
    // SAFETY: the context of a call in progress.
    if let Some(ctx) = unsafe { fctx(c) } {
        ctx.result_null();
    }
}

/// `sqlite3_result_int`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_result_int(c: *mut sqlite3_context, v: c_int) {
    // SAFETY: the context of a call in progress.
    if let Some(ctx) = unsafe { fctx(c) } {
        ctx.result_int(i64::from(v));
    }
}

/// `sqlite3_result_int64`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_result_int64(c: *mut sqlite3_context, v: sqlite3_int64) {
    // SAFETY: the context of a call in progress.
    if let Some(ctx) = unsafe { fctx(c) } {
        ctx.result_int(v);
    }
}

/// `sqlite3_result_double`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_result_double(c: *mut sqlite3_context, v: c_double) {
    // SAFETY: the context of a call in progress.
    if let Some(ctx) = unsafe { fctx(c) } {
        ctx.result_double(v);
    }
}

/// `sqlite3_result_text`: `n` negative reads up to the NUL.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_result_text(
    c: *mut sqlite3_context,
    z: *const c_char,
    n: c_int,
    d: sqlite3_destructor,
) {
    // SAFETY: `n` bytes or a NUL-terminated string, as the C API requires.
    let data = unsafe { bytes(z.cast(), i64::from(n)) };
    // SAFETY: the context of a call in progress.
    if let Some(ctx) = unsafe { fctx(c) } {
        match data {
            Some(b) => ctx.result_text(b),
            None => ctx.result_null(),
        }
    }
    // SAFETY: the application's destructor for its data, copied above.
    unsafe { destroy(d, z.cast()) };
}

/// `sqlite3_result_blob`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_result_blob(
    c: *mut sqlite3_context,
    z: *const c_void,
    n: c_int,
    d: sqlite3_destructor,
) {
    // SAFETY: `n` readable bytes, as the C API requires.
    let data = unsafe { bytes(z, i64::from(n.max(0))) };
    // SAFETY: the context of a call in progress.
    if let Some(ctx) = unsafe { fctx(c) } {
        match data {
            Some(b) => ctx.result_blob(b),
            None => ctx.result_null(),
        }
    }
    // SAFETY: the application's destructor for its data, copied above.
    unsafe { destroy(d, z) };
}

/// `sqlite3_result_zeroblob`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_result_zeroblob(c: *mut sqlite3_context, n: c_int) {
    // SAFETY: the context of a call in progress.
    if let Some(ctx) = unsafe { fctx(c) } {
        ctx.result_zeroblob(n.max(0) as u64);
    }
}

/// `sqlite3_result_zeroblob64`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_result_zeroblob64(
    c: *mut sqlite3_context,
    n: sqlite3_uint64,
) -> c_int {
    // SAFETY: the context of a call in progress.
    if let Some(ctx) = unsafe { fctx(c) } {
        ctx.result_zeroblob(n);
    }
    crate::SQLITE_OK
}

/// `sqlite3_result_value`: a copy of `v`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_result_value(c: *mut sqlite3_context, v: *mut sqlite3_value) {
    // SAFETY: the context of a call in progress.
    let Some(ctx) = (unsafe { fctx(c) }) else {
        return;
    };
    // SAFETY: an argument of a call in progress.
    match unsafe { mem(v) } {
        Some(m) => ctx.result_value(m),
        None => ctx.result_null(),
    }
}

/// `sqlite3_result_error`: `n` negative reads up to the NUL.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_result_error(c: *mut sqlite3_context, z: *const c_char, n: c_int) {
    // SAFETY: `n` bytes or a NUL-terminated string, as the C API requires.
    let msg = unsafe { bytes(z.cast(), i64::from(n)) }.unwrap_or(b"");
    // SAFETY: the context of a call in progress.
    if let Some(ctx) = unsafe { fctx(c) } {
        ctx.result_error(msg);
    }
}

/// `sqlite3_result_error_code`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_result_error_code(c: *mut sqlite3_context, code: c_int) {
    // SAFETY: the context of a call in progress.
    if let Some(ctx) = unsafe { fctx(c) } {
        ctx.result_error_code(ErrorCode(code));
    }
}

/// `sqlite3_result_error_toobig`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_result_error_toobig(c: *mut sqlite3_context) {
    // SAFETY: the context of a call in progress.
    if let Some(ctx) = unsafe { fctx(c) } {
        ctx.result_error_toobig();
    }
}

/// `sqlite3_result_error_nomem`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_result_error_nomem(c: *mut sqlite3_context) {
    // SAFETY: the context of a call in progress.
    if let Some(ctx) = unsafe { fctx(c) } {
        ctx.result_error_nomem();
    }
}

// ---------------------------------------------------------------------------
// Values
// ---------------------------------------------------------------------------

/// The value behind a C value.
///
/// # Safety
/// `v` is null or an argument of a call in progress.
unsafe fn mem<'a>(v: *mut sqlite3_value) -> Option<&'a mut Mem> {
    if v.is_null() {
        return None;
    }
    // SAFETY: a value made by `call_c`, whose `Mem` lives until the call
    // returns.
    Some(unsafe { &mut *(*v).mem })
}

/// `sqlite3_value_type`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_value_type(v: *mut sqlite3_value) -> c_int {
    // SAFETY: an argument of a call in progress.
    unsafe { mem(v) }.map_or(5, |m| m.value_type())
}

/// `sqlite3_value_int`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_value_int(v: *mut sqlite3_value) -> c_int {
    // SAFETY: an argument of a call in progress.
    unsafe { mem(v) }.map_or(0, |m| m.int_value() as c_int)
}

/// `sqlite3_value_int64`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_value_int64(v: *mut sqlite3_value) -> sqlite3_int64 {
    // SAFETY: an argument of a call in progress.
    unsafe { mem(v) }.map_or(0, |m| m.int_value())
}

/// `sqlite3_value_double`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_value_double(v: *mut sqlite3_value) -> c_double {
    // SAFETY: an argument of a call in progress.
    unsafe { mem(v) }.map_or(0.0, |m| m.real_value())
}

/// `sqlite3_value_bytes`
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_value_bytes(v: *mut sqlite3_value) -> c_int {
    // SAFETY: an argument of a call in progress.
    unsafe { mem(v) }.map_or(0, |m| m.value_bytes(Encoding::Utf8))
}

/// `sqlite3_value_text`: valid until the function returns.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_value_text(v: *mut sqlite3_value) -> *const u8 {
    // SAFETY: an argument of a call in progress.
    let Some(m) = (unsafe { mem(v) }) else {
        return ptr::null();
    };
    let Some(t) = m.value_text(Encoding::Utf8).map(<[u8]>::to_vec) else {
        return ptr::null();
    };
    // SAFETY: as above; the value is not otherwise borrowed now.
    let b = unsafe { &mut (*v).bytes };
    crate::keep(b, &t).cast()
}

/// `sqlite3_value_blob`: valid until the function returns.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_value_blob(v: *mut sqlite3_value) -> *const c_void {
    // SAFETY: an argument of a call in progress.
    let Some(m) = (unsafe { mem(v) }) else {
        return ptr::null();
    };
    let Some(t) = m.value_blob().map(<[u8]>::to_vec) else {
        return ptr::null();
    };
    // SAFETY: as above; the value is not otherwise borrowed now.
    let b = unsafe { &mut (*v).bytes };
    crate::keep(b, &t).cast()
}
