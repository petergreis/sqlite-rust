//! The "intarray" virtual table of testfixture (`src/test_intarray.c`): a
//! table over an array of integers the test binds.  The twin of
//! `tools/tcltest/intarray.c`.

use std::sync::{Arc, Mutex, PoisonError};

use sqlite3::connection::Connection;
use sqlite3::error::ErrorCode;
use sqlite3::printf::{mprintf, Arg};
use sqlite3::vdbe::func::FuncContext;
use sqlite3::vdbe::mem::Mem;
use sqlite3::vtab::{CreateKind, IndexInfo, Module, VTab, VTabCursor, VtabError, VtabResult};

/// `sqlite3_intarray`: the array, shared with the test's handle.
pub(crate) type IntArray = Arc<Mutex<Vec<i64>>>;

struct IntarrayModule(IntArray);

impl Module for IntarrayModule {
    /// `intarrayCreate`
    fn connect(&self, db: &mut Connection, _args: &[Vec<u8>]) -> VtabResult<Box<dyn VTab>> {
        let rc = db.declare_vtab("CREATE TABLE x(value INTEGER PRIMARY KEY)");
        if rc != ErrorCode::OK {
            return Err(VtabError::new(rc, Vec::new()));
        }
        Ok(Box::new(IntarrayTab(Arc::clone(&self.0))))
    }

    /// (xCreate is xConnect.)
    fn create_kind(&self) -> CreateKind {
        CreateKind::Eponymous
    }
}

struct IntarrayTab(IntArray);

impl VTab for IntarrayTab {
    fn best_index(&mut self, _info: &mut IndexInfo) -> VtabResult<()> {
        Ok(())
    }

    fn open(&mut self) -> VtabResult<Box<dyn VTabCursor>> {
        Ok(Box::new(IntarrayCursor {
            a: Arc::clone(&self.0),
            i: 0,
        }))
    }
}

struct IntarrayCursor {
    a: IntArray,
    i: i64,
}

impl IntarrayCursor {
    fn len(&self) -> i64 {
        self.a.lock().unwrap_or_else(PoisonError::into_inner).len() as i64
    }
}

impl VTabCursor for IntarrayCursor {
    fn filter(
        &mut self,
        _db: &mut Connection,
        _idx_num: i32,
        _idx_str: Option<&[u8]>,
        _args: &mut [Mem],
    ) -> VtabResult<()> {
        self.i = 0;
        Ok(())
    }

    fn next(&mut self, _db: &mut Connection) -> VtabResult<()> {
        self.i += 1;
        Ok(())
    }

    fn eof(&self) -> bool {
        self.i >= self.len()
    }

    fn column(
        &mut self,
        _db: &mut Connection,
        ctx: &mut FuncContext<'_>,
        _i: i32,
    ) -> VtabResult<()> {
        let a = self.a.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(&v) = usize::try_from(self.i).ok().and_then(|i| a.get(i)) {
            ctx.result_int(v);
        }
        Ok(())
    }

    fn rowid(&mut self, _db: &mut Connection) -> VtabResult<i64> {
        Ok(self.i)
    }
}

/// `sqlite3_intarray_create`: the module NAME over a new array, and the
/// table temp.NAME of it.
pub(crate) fn create(db: &mut Connection, name: &[u8]) -> Result<IntArray, ErrorCode> {
    let a: IntArray = Arc::new(Mutex::new(Vec::new()));
    let zname = String::from_utf8_lossy(name).into_owned();
    let rc = db.create_module(&zname, Some(Arc::new(IntarrayModule(Arc::clone(&a)))));
    if rc != ErrorCode::OK {
        return Err(rc);
    }
    let sql = mprintf(
        b"CREATE VIRTUAL TABLE temp.%Q USING %Q",
        &[Arg::Str(Some(name)), Arg::Str(Some(name))],
    )
    .unwrap_or_default();
    match db.exec(&sql, None) {
        Ok(()) => Ok(a),
        Err((rc, _)) => Err(rc),
    }
}
