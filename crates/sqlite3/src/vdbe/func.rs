//! Calling SQL functions from programs: the function implementations a
//! [`FuncDef`] carries and the context they run
//! in (C's `sqlite3_context` and the `sqlite3_result_*`,
//! `sqlite3_aggregate_context` and `sqlite3_*_auxdata` routines of
//! `vdbeapi.c`).
//!
//! A function gets its arguments as the registers themselves (`&mut
//! [Mem]`), as C's `argv` points at them: reading an argument as text
//! converts the register, as `sqlite3_value_text` does.

use std::any::Any;
use std::fmt;
use std::sync::Arc;

use super::mem::{CollSeq, Mem, MemObject, flags as mf};
use super::program::FuncDef;
use crate::error::ErrorCode;
use crate::utf::Encoding;

/// A scalar function (`xSFunc`).
pub type ScalarFn = dyn Fn(&mut FuncContext<'_>, &mut [Mem]) + Send + Sync;

/// An aggregate function (`xStep`, `xFinal`, and for window functions
/// `xValue` and `xInverse`).
pub trait AggregateFunction: Send + Sync {
    /// `xStep`: add a row.
    fn step(&self, ctx: &mut FuncContext<'_>, args: &mut [Mem]);
    /// `xFinal`: the result, after the last row.
    fn finalize(&self, ctx: &mut FuncContext<'_>);
    /// `xValue`: the current result of a window function.
    fn value(&self, ctx: &mut FuncContext<'_>) {
        let _ = ctx;
    }
    /// `xInverse`: remove a row from a window function's frame.
    fn inverse(&self, ctx: &mut FuncContext<'_>, args: &mut [Mem]) {
        let _ = (ctx, args);
    }
}

/// What a function does.
#[derive(Clone, Default)]
pub enum FuncImpl {
    /// No implementation (a definition that only names the function, as
    /// in `EXPLAIN` listings built by hand).
    #[default]
    None,
    /// A scalar function.
    Scalar(Arc<ScalarFn>),
    /// An aggregate or window function.
    Aggregate(Arc<dyn AggregateFunction>),
    /// An internal function that needs the connection itself
    /// (`sqlite_attach()`, `sqlite_detach()`, ALTER TABLE's
    /// `sqlite_rename_table()` ...): it gets the connection and the
    /// arguments, and returns its result or fails with a code and a
    /// message.
    Connection(Arc<ConnectionFn>),
}

/// What a [`FuncImpl::Connection`] function returns: its result, or an
/// error code and message.
pub type ConnFnResult = Result<Mem, (ErrorCode, Vec<u8>)>;

/// The implementation of a [`FuncImpl::Connection`] function.
pub type ConnectionFn =
    dyn Fn(&mut crate::connection::Connection, &mut [Mem]) -> ConnFnResult + Send + Sync;

impl PartialEq for FuncImpl {
    /// The same implementation object.
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (FuncImpl::None, FuncImpl::None) => true,
            (FuncImpl::Scalar(a), FuncImpl::Scalar(b)) => {
                Arc::as_ptr(a).cast::<()>() == Arc::as_ptr(b).cast::<()>()
            }
            (FuncImpl::Connection(a), FuncImpl::Connection(b)) => {
                Arc::as_ptr(a).cast::<()>() == Arc::as_ptr(b).cast::<()>()
            }
            (FuncImpl::Aggregate(a), FuncImpl::Aggregate(b)) => {
                Arc::as_ptr(a).cast::<()>() == Arc::as_ptr(b).cast::<()>()
            }
            _ => false,
        }
    }
}

impl Eq for FuncImpl {}

impl fmt::Debug for FuncImpl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            FuncImpl::None => "None",
            FuncImpl::Scalar(_) => "Scalar",
            FuncImpl::Aggregate(_) => "Aggregate",
            FuncImpl::Connection(_) => "Connection",
        })
    }
}

/// The state of an aggregate between rows (C: the bytes of
/// `sqlite3_aggregate_context`).  Any `Clone + Debug + Send + Sync` type
/// is one.
pub trait AggState: Any + Send + Sync + fmt::Debug {
    /// A copy, for when the register is copied.
    fn clone_box(&self) -> Box<dyn AggState>;
    /// For downcasting.
    fn as_any_mut(&mut self) -> &mut dyn Any;
}

impl<T: Any + Send + Sync + fmt::Debug + Clone> AggState for T {
    fn clone_box(&self) -> Box<dyn AggState> {
        Box::new(self.clone())
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

impl Clone for Box<dyn AggState> {
    fn clone(&self) -> Self {
        (**self).clone_box()
    }
}

/// A register's aggregate state (`MEM_Agg`) and its function (`u.pDef`).
/// As in C, a state that is released before `xFinal` ran
/// (`vdbeMemClear` calling `sqlite3VdbeMemFinalize`) has it run then,
/// its result thrown away: only for functions that are not built in,
/// whose `xFinal` may do more than compute a result.
#[derive(Debug)]
pub struct AggHolder {
    pub(crate) state: Option<Box<dyn AggState>>,
    /// `u.pDef`, until `xFinal` has run.
    pub(crate) func: Option<Arc<crate::vdbe::program::FuncDef>>,
    pub(crate) enc: Encoding,
}

impl Clone for AggHolder {
    /// (A copy does not run `xFinal` again.)
    fn clone(&self) -> Self {
        AggHolder {
            state: self.state.clone(),
            func: None,
            enc: self.enc,
        }
    }
}

impl Drop for AggHolder {
    fn drop(&mut self) {
        let (Some(f), Some(state)) = (self.func.take(), self.state.take()) else {
            return;
        };
        if f.func_flags & crate::sql::expr::func::BUILTIN != 0 {
            return;
        }
        let FuncImpl::Aggregate(a) = &f.imp else {
            return;
        };
        let mut acc = Mem::null();
        acc.flags = mf::AGG;
        acc.obj = Some(Box::new(MemObject::Agg(AggHolder {
            state: Some(state),
            func: None,
            enc: self.enc,
        })));
        let mut out = Mem::null();
        let mut ctx = FuncContext {
            out: &mut out,
            acc: Some(&mut acc),
            func: &f,
            enc: self.enc,
            limit: i64::from(i32::MAX),
            is_error: 0,
            skip_flag: false,
            coll: None,
            i_op: 0,
            aux: None,
            db: None,
            current_time: None,
            pure: None,
        };
        a.finalize(&mut ctx);
    }
}

/// An `AuxData`: data a function keeps for one of its arguments while the
/// statement runs (`sqlite3_set_auxdata`).
#[derive(Debug)]
pub struct AuxData {
    /// `iAuxOp`: the instruction of the call.
    pub i_op: i32,
    /// `iAuxArg`: the argument (negative: shared by the statement).
    pub i_arg: i32,
    /// `pAux` (dropped where C calls `xDeleteAux`).
    pub data: Box<dyn Any + Send>,
}

/// `sqlite3VdbeDeleteAuxData`: drop the aux data of instruction `i_op`
/// (all of it if `i_op` is negative), except for arguments whose bit is
/// set in `mask` (constant arguments).
pub fn delete_aux_data(list: &mut Vec<AuxData>, i_op: i32, mask: i32) {
    list.retain(|a| {
        let delete = i_op < 0
            || (a.i_op == i_op && a.i_arg >= 0 && (a.i_arg > 31 || mask & (1i32 << a.i_arg) == 0));
        !delete
    });
}

/// `sqlite3_context`: what a function call can see and set.
pub struct FuncContext<'a> {
    /// `pOut`: the result.
    pub(crate) out: &'a mut Mem,
    /// `pMem`: the aggregate's accumulator.
    pub(crate) acc: Option<&'a mut Mem>,
    /// `pFunc`
    pub(crate) func: &'a FuncDef,
    /// `enc`
    pub(crate) enc: Encoding,
    /// `SQLITE_LIMIT_LENGTH`
    pub(crate) limit: i64,
    /// `isError`: 0, an error code, or -1 (no error, but delete the aux
    /// data of non-constant arguments).
    pub(crate) is_error: i32,
    /// `skipFlag`
    pub(crate) skip_flag: bool,
    /// The collating sequence of a preceding `OP_CollSeq`.
    pub(crate) coll: Option<Arc<CollSeq>>,
    /// `iOp`
    pub(crate) i_op: i32,
    /// `pVdbe->pAuxData`
    pub(crate) aux: Option<&'a mut Vec<AuxData>>,
    /// `sqlite3_context_db_handle`: the connection, where there is one.
    pub(crate) db: Option<&'a crate::connection::Connection>,
    /// `pVdbe->iCurrentTime`
    pub(crate) current_time: Option<&'a mut i64>,
    /// P5 of the `OP_PureFunc` making the call (`NC_IsCheck`, ...), or
    /// `None` for `OP_Function`.
    pub(crate) pure: Option<u16>,
}

impl fmt::Debug for FuncContext<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FuncContext")
            .field("func", &self.func.name)
            .field("is_error", &self.is_error)
            .finish()
    }
}

impl<'a> FuncContext<'a> {
    /// The function being called (`sqlite3_user_data` and friends read it).
    pub fn func(&self) -> &FuncDef {
        self.func
    }

    /// `sqlite3_context_db_handle`: the connection running the function.
    pub fn db(&self) -> Option<&crate::connection::Connection> {
        self.db
    }

    /// `sqlite3StmtCurrentTime`: the time ("now") of this step of the
    /// statement, in milliseconds since the Julian epoch; 0 if the VFS
    /// cannot say.
    pub fn stmt_current_time(&mut self) -> i64 {
        let vfs = self.db.map(|d| d.vfs.clone());
        let mut local = 0i64;
        let t = self.current_time.as_deref_mut().unwrap_or(&mut local);
        if *t == 0 {
            // sqlite3OsCurrentTimeInt64 (or a test's fixed time).
            let vfs = vfs.or_else(|| crate::os::vfs_find(None));
            *t = crate::os::test_current_time()
                .or_else(|| vfs.and_then(|v| v.current_time_i64().ok()))
                .unwrap_or(0);
        }
        *t
    }

    /// `sqlite3NotPureFunc`: true unless the function is called where it
    /// must be deterministic (a CHECK constraint, a generated column or an
    /// index), when the call fails.
    pub fn not_pure_func(&mut self) -> bool {
        let Some(p5) = self.pure else { return true };
        let what = if p5 & 0x0004 != 0 {
            "a CHECK constraint"
        } else if p5 & 0x0008 != 0 {
            "a generated column"
        } else {
            "an index"
        };
        let msg = format!("non-deterministic use of {}() in {what}", self.func.name);
        self.result_error(msg.as_bytes());
        false
    }

    /// `SQLITE_LIMIT_LENGTH`: the longest string or blob a result may be.
    pub fn limit_length(&self) -> i64 {
        self.limit
    }

    /// The text encoding of results (`ENC(db)`).
    pub fn encoding(&self) -> Encoding {
        self.enc
    }

    /// `sqlite3GetFuncCollSeq`: the collating sequence for functions that
    /// need one.
    pub fn coll_seq(&self) -> Option<&Arc<CollSeq>> {
        self.coll.as_ref()
    }

    /// `sqlite3SkipAccumulatorLoad`: this row does not change the result
    /// (min/max), so the registers loaded with it need not be updated.
    pub fn skip_accumulator_load(&mut self) {
        self.is_error = -1;
        self.skip_flag = true;
    }

    /// `sqlite3_vtab_nochange`: in a virtual table's `xColumn` during an
    /// UPDATE, whether the column is one the UPDATE does not change (so
    /// the table may leave the result unset).
    pub fn vtab_nochange(&self) -> bool {
        let f = self.out.flags;
        f & (super::mem::flags::NULL | super::mem::flags::ZERO)
            == (super::mem::flags::NULL | super::mem::flags::ZERO)
    }

    /// `sqlite3_result_null`
    pub fn result_null(&mut self) {
        self.out.set_null();
    }

    /// `sqlite3_result_int64`
    pub fn result_int(&mut self, v: i64) {
        self.out.set_null();
        self.out.set_int(v);
    }

    /// `sqlite3_result_double`
    pub fn result_double(&mut self, v: f64) {
        self.out.set_double(v);
    }

    /// `sqlite3_result_text`: UTF-8 text, stored in the database encoding.
    pub fn result_text(&mut self, z: &[u8]) {
        self.set_str_or_error(z, Some(Encoding::Utf8));
    }

    /// `sqlite3_result_text16le` and friends: text in `enc`.
    pub fn result_text_enc(&mut self, z: &[u8], enc: Encoding) {
        self.set_str_or_error(z, Some(enc));
    }

    /// `sqlite3_result_blob`
    pub fn result_blob(&mut self, z: &[u8]) {
        self.set_str_or_error(z, None);
    }

    /// `sqlite3_result_zeroblob64`
    pub fn result_zeroblob(&mut self, n: u64) {
        if n as i64 > self.limit || n > i32::MAX as u64 {
            self.result_error_toobig();
        } else {
            self.out.set_zero_blob(n as i32);
        }
    }

    /// `sqlite3_test_control(SQLITE_TESTCTRL_RESULT_INTREAL)`
    /// (`sqlite3ResultIntReal`): make an integer result an integer that
    /// claims to be a real (`MEM_IntReal`), for testing.
    pub fn result_intreal(&mut self) {
        if self.out.flags & mf::INT != 0 {
            self.out.flags = (self.out.flags & !mf::INT) | mf::INT_REAL;
        }
    }

    /// `sqlite3_result_value`: a copy of `v`.
    pub fn result_value(&mut self, v: &Mem) {
        let mut m = v.clone();
        m.obj = None;
        if m.flags & mf::AGG != 0 {
            m = Mem::null();
        }
        *self.out = m;
        self.out.change_encoding(self.enc);
        if self.out.too_big(self.limit) {
            self.result_error_toobig();
        }
    }

    /// `sqlite3_result_pointer`: a value only functions can read back
    /// (`sqlite3_value_pointer` with the same `ptype`).
    pub fn result_pointer(&mut self, value: Arc<dyn Any + Send + Sync>, ptype: &str) {
        self.out.set_pointer(value, ptype);
    }

    /// `sqlite3_result_subtype`
    pub fn result_subtype(&mut self, t: u32) {
        self.out.e_subtype = (t & 0xff) as u8;
        self.out.flags |= mf::SUBTYPE;
    }

    /// `setResultStrOrError`
    fn set_str_or_error(&mut self, z: &[u8], enc: Option<Encoding>) {
        if z.len() as i64 > self.limit {
            self.result_error_toobig();
            return;
        }
        self.out.set_str(z, enc);
        self.out.change_encoding(self.enc);
        if self.out.too_big(self.limit) {
            self.result_error_toobig();
        }
    }

    /// `sqlite3_result_error`: fail the statement with `msg` (UTF-8).
    pub fn result_error(&mut self, msg: &[u8]) {
        self.is_error = ErrorCode::ERROR.0;
        self.out.set_str(msg, Some(Encoding::Utf8));
    }

    /// `sqlite3_result_error_code`: fail with `code`.  The message is the
    /// code's text unless a result or message is already set.
    pub fn result_error_code(&mut self, code: ErrorCode) {
        self.is_error = if code.0 != 0 { code.0 } else { -1 };
        if self.out.flags & mf::NULL != 0 {
            self.set_str_or_error(code.errstr().as_bytes(), Some(Encoding::Utf8));
        }
    }

    /// `sqlite3_result_error_toobig`
    pub fn result_error_toobig(&mut self) {
        self.is_error = ErrorCode::TOOBIG.0;
        self.out
            .set_str(b"string or blob too big", Some(Encoding::Utf8));
    }

    /// `sqlite3_result_error_nomem`
    pub fn result_error_nomem(&mut self) {
        self.out.set_null();
        self.is_error = ErrorCode::NOMEM.0;
    }

    /// `sqlite3_aggregate_context` with a non-zero size: the aggregate's
    /// state, made (as `T::default()`, C: zeroed bytes) on the first call.
    pub fn aggregate_context<T: AggState + Default>(&mut self) -> &mut T {
        let func = self.func;
        let enc = self.enc;
        let acc = self.acc.as_deref_mut().expect("an aggregate function");
        let fresh =
            acc.flags & mf::AGG == 0 || !matches!(acc.obj.as_deref(), Some(MemObject::Agg(_)));
        if fresh {
            *acc = Mem::null();
            acc.flags = mf::AGG;
            acc.obj = Some(Box::new(MemObject::Agg(AggHolder {
                state: Some(Box::new(T::default())),
                func: (func.func_flags & crate::sql::expr::func::BUILTIN == 0)
                    .then(|| Arc::new(func.clone())),
                enc,
            })));
        }
        match acc.obj.as_deref_mut() {
            Some(MemObject::Agg(h)) => h
                .state
                .as_deref_mut()
                .expect("a state")
                .as_any_mut()
                .downcast_mut::<T>()
                .expect("the same state type each call"),
            _ => unreachable!("set above"),
        }
    }

    /// `sqlite3_aggregate_context(ctx, 0)`: the state, if a step made one.
    pub fn existing_aggregate_context<T: AggState>(&mut self) -> Option<&mut T> {
        let acc = self.acc.as_deref_mut()?;
        if acc.flags & mf::AGG == 0 {
            return None;
        }
        match acc.obj.as_deref_mut() {
            Some(MemObject::Agg(h)) => h.state.as_deref_mut()?.as_any_mut().downcast_mut::<T>(),
            _ => None,
        }
    }

    /// `sqlite3_get_auxdata`
    pub fn get_auxdata(&mut self, i_arg: i32) -> Option<&mut (dyn Any + Send)> {
        let i_op = self.i_op;
        let list = self.aux.as_deref_mut()?;
        list.iter_mut()
            .find(|a| a.i_arg == i_arg && (a.i_op == i_op || i_arg < 0))
            .map(|a| &mut *a.data)
    }

    /// `sqlite3_set_auxdata`
    pub fn set_auxdata(&mut self, i_arg: i32, data: Box<dyn Any + Send>) {
        let i_op = self.i_op;
        let Some(list) = self.aux.as_deref_mut() else {
            return;
        };
        if let Some(a) = list
            .iter_mut()
            .find(|a| a.i_arg == i_arg && (a.i_op == i_op || i_arg < 0))
        {
            a.data = data;
        } else {
            list.insert(0, AuxData { i_op, i_arg, data });
            if self.is_error == 0 {
                self.is_error = -1;
            }
        }
    }
}
