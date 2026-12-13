//! Port of `carray.c` (`SQLITE_ENABLE_CARRAY`): the table-valued function
//! `carray()`, whose rows are the elements of an array the application
//! binds to its first argument with [`carray_bind`].
//!
//! C's `carray(P, N, T)` reads N elements of type T from a raw pointer.
//! The port has no raw pointers in SQL: the array is always a
//! [`CarrayData`] the statement owns a reference to, bound as a pointer
//! value of type "carray-bind" ([`carray_bind`]) or "carray" (whose
//! count and type arguments then only limit and check it).

use std::sync::Arc;

use crate::connection::Connection;
use crate::error::ErrorCode;
use crate::utf::Encoding;
use crate::vdbe::api::Statement;
use crate::vdbe::func::FuncContext;
use crate::vdbe::Mem;
use crate::vtab::{
    constraint_op, CreateKind, IndexInfo, Module, VTab, VTabCursor, VtabError, VtabResult,
};

/// The elements of a carray, by type (`CARRAY_INT32` ... `CARRAY_BLOB`).
#[derive(Debug, Clone, PartialEq)]
pub enum CarrayData {
    /// `CARRAY_INT32`
    Int32(Vec<i32>),
    /// `CARRAY_INT64`
    Int64(Vec<i64>),
    /// `CARRAY_DOUBLE`
    Double(Vec<f64>),
    /// `CARRAY_TEXT` (`None` for a NULL pointer, read as NULL)
    Text(Vec<Option<Vec<u8>>>),
    /// `CARRAY_BLOB`
    Blob(Vec<Vec<u8>>),
}

/// `azCarrayType`: the type names of the three-argument form, in the
/// order of the `CARRAY_*` codes.
const TYPE_NAMES: [&str; 5] = ["int32", "int64", "double", "char*", "struct iovec"];

impl CarrayData {
    /// The `CARRAY_*` code.
    pub fn type_code(&self) -> i32 {
        match self {
            CarrayData::Int32(_) => 0,
            CarrayData::Int64(_) => 1,
            CarrayData::Double(_) => 2,
            CarrayData::Text(_) => 3,
            CarrayData::Blob(_) => 4,
        }
    }

    /// The number of elements.
    pub fn len(&self) -> usize {
        match self {
            CarrayData::Int32(a) => a.len(),
            CarrayData::Int64(a) => a.len(),
            CarrayData::Double(a) => a.len(),
            CarrayData::Text(a) => a.len(),
            CarrayData::Blob(a) => a.len(),
        }
    }

    /// Whether there are no elements.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// `sqlite3_carray_bind`: bind `data` to parameter `idx` of `st` for the
/// one-argument `carray()`.  `flags` is the `CARRAY_*` code C's caller
/// gives; anything but 0 to 4 is `SQLITE_ERROR`.
pub fn carray_bind(
    st: &mut Statement,
    db: &mut Connection,
    idx: i32,
    data: CarrayData,
    flags: i32,
) -> ErrorCode {
    if !(0..=4).contains(&flags) {
        return ErrorCode::ERROR;
    }
    st.bind_pointer(db, idx, Arc::new(data), "carray-bind")
}

/// `carrayModule`
#[derive(Debug)]
struct CarrayModule;

/// `sqlite3_vtab` of carray (nothing of its own).
#[derive(Debug)]
struct CarrayTab;

/// `carray_cursor`
struct CarrayCursor {
    /// `iRowid`
    rowid: i64,
    /// `pPtr`
    data: Option<Arc<CarrayData>>,
    /// `iCnt`
    count: i64,
    /// `eType`
    e_type: usize,
}

/// `CARRAY_COLUMN_*`
const COL_POINTER: i32 = 1;
const COL_COUNT: i32 = 2;
const COL_CTYPE: i32 = 3;

impl Module for CarrayModule {
    /// `carrayConnect`
    fn connect(&self, db: &mut Connection, _args: &[Vec<u8>]) -> VtabResult<Box<dyn VTab>> {
        let rc = db.declare_vtab("CREATE TABLE x(value,pointer hidden,count hidden,ctype hidden)");
        if rc != ErrorCode::OK {
            return Err(VtabError::new(rc, db.errmsg()));
        }
        Ok(Box::new(CarrayTab))
    }

    fn create_kind(&self) -> CreateKind {
        CreateKind::EponymousOnly
    }
}

impl VTab for CarrayTab {
    /// `carrayBestIndex`: `idxNum` 1 for `pointer=`, 2 with `count=` too,
    /// 3 with `ctype=` too; 0 (an empty table) without `pointer=`.
    fn best_index(&mut self, p: &mut IndexInfo) -> VtabResult<()> {
        let (mut ptr, mut cnt, mut ctype) = (None, None, None);
        let mut seen = 0u32;
        for (i, c) in p.constraints.iter().enumerate() {
            if c.op != constraint_op::EQ {
                continue;
            }
            if (0..32).contains(&c.i_column) {
                seen |= 1 << c.i_column;
            }
            if !c.usable {
                continue;
            }
            match c.i_column {
                COL_POINTER => ptr = Some(i),
                COL_COUNT => cnt = Some(i),
                COL_CTYPE => ctype = Some(i),
                _ => {}
            }
        }
        if let Some(i) = ptr {
            p.usage[i].argv_index = 1;
            p.usage[i].omit = true;
            p.estimated_cost = 1.0;
            p.estimated_rows = 100;
            p.idx_num = 1;
            if let Some(i) = cnt {
                p.usage[i].argv_index = 2;
                p.usage[i].omit = true;
                p.idx_num = 2;
                if let Some(i) = ctype {
                    p.usage[i].argv_index = 3;
                    p.usage[i].omit = true;
                    p.idx_num = 3;
                } else if seen & (1 << COL_CTYPE) != 0 {
                    // The three-argument form needs all three.
                    return Err(VtabError::code(ErrorCode::CONSTRAINT));
                }
            } else if seen & (1 << COL_COUNT) != 0 {
                // The two-argument form needs both.
                return Err(VtabError::code(ErrorCode::CONSTRAINT));
            }
        } else {
            p.estimated_cost = 2_147_483_647.0;
            p.estimated_rows = 2_147_483_647;
            p.idx_num = 0;
        }
        Ok(())
    }

    /// `carrayOpen`
    fn open(&mut self) -> VtabResult<Box<dyn VTabCursor>> {
        Ok(Box::new(CarrayCursor {
            rowid: 0,
            data: None,
            count: 0,
            e_type: 0,
        }))
    }
}

/// The array of a pointer value of type `ptype`.
fn pointer_data(m: &Mem, ptype: &str) -> Option<Arc<CarrayData>> {
    m.value_pointer(ptype)
        .and_then(|p| p.downcast::<CarrayData>().ok())
}

impl VTabCursor for CarrayCursor {
    /// `carrayFilter`
    fn filter(
        &mut self,
        _db: &mut Connection,
        idx_num: i32,
        _idx_str: Option<&[u8]>,
        args: &mut [Mem],
    ) -> VtabResult<()> {
        self.data = None;
        self.count = 0;
        match idx_num {
            1 => {
                if let Some(d) = args.first().and_then(|a| pointer_data(a, "carray-bind")) {
                    self.count = d.len() as i64;
                    self.e_type = d.type_code() as usize;
                    self.data = Some(d);
                }
            }
            2 | 3 => {
                self.data = args.first().and_then(|a| pointer_data(a, "carray"));
                if let Some(d) = &self.data {
                    // (No more than there are: C would read past the end.)
                    self.count = args
                        .get_mut(1)
                        .map_or(0, |a| a.int_value())
                        .min(d.len() as i64);
                    self.e_type = d.type_code() as usize;
                }
                if idx_num == 3 {
                    let z = args
                        .get_mut(2)
                        .and_then(|a| a.value_text(Encoding::Utf8).map(<[u8]>::to_vec));
                    let i = TYPE_NAMES.iter().position(|t| {
                        z.as_deref()
                            .is_some_and(|z| crate::util::strings::str_icmp(z, t.as_bytes()) == 0)
                    });
                    match i {
                        Some(i) => self.e_type = i,
                        None => {
                            let q = crate::printf::mprintf_internal(
                                i64::MAX,
                                b"unknown datatype: %Q",
                                &[crate::printf::Arg::Str(z.as_deref())],
                            )
                            .unwrap_or_default();
                            return Err(VtabError::error(q));
                        }
                    }
                }
            }
            _ => {}
        }
        self.rowid = 1;
        Ok(())
    }

    fn next(&mut self, _db: &mut Connection) -> VtabResult<()> {
        self.rowid += 1;
        Ok(())
    }

    fn eof(&self) -> bool {
        self.rowid > self.count
    }

    /// `carrayColumn`
    fn column(
        &mut self,
        _db: &mut Connection,
        ctx: &mut FuncContext<'_>,
        i: i32,
    ) -> VtabResult<()> {
        match i {
            COL_POINTER => {}
            COL_COUNT => ctx.result_int(self.count),
            COL_CTYPE => ctx.result_text(TYPE_NAMES[self.e_type].as_bytes()),
            _ => {
                let k = (self.rowid - 1) as usize;
                match self.data.as_deref() {
                    Some(CarrayData::Int32(a)) => ctx.result_int(i64::from(a[k])),
                    Some(CarrayData::Int64(a)) => ctx.result_int(a[k]),
                    Some(CarrayData::Double(a)) => ctx.result_double(a[k]),
                    Some(CarrayData::Text(a)) => match &a[k] {
                        Some(z) => ctx.result_text(z),
                        None => ctx.result_null(),
                    },
                    Some(CarrayData::Blob(a)) => ctx.result_blob(&a[k]),
                    None => {}
                }
            }
        }
        Ok(())
    }

    fn rowid(&mut self, _db: &mut Connection) -> VtabResult<i64> {
        Ok(self.rowid)
    }
}

/// `sqlite3CarrayRegister`: the module, made when `carray` is first named.
pub fn register(db: &mut Connection) -> Option<Arc<crate::vtab::ModuleEntry>> {
    db.create_module("carray", Some(Arc::new(CarrayModule)));
    db.modules.find(b"carray").cloned()
}
