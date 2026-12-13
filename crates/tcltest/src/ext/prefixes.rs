//! `ext/misc/prefixes.c`: the table-valued function `prefixes(S)`, whose
//! rows are S and each shorter prefix of it, and `prefix_length(A, B)`,
//! the characters A and B have in common at the start.

use std::sync::Arc;

use sqlite3::connection::Connection;
use sqlite3::error::ErrorCode;
use sqlite3::utf::Encoding;
use sqlite3::vdbe::func::{FuncContext, FuncImpl};
use sqlite3::vdbe::mem::Mem;
use sqlite3::vtab::{
    config, constraint_op as op, CreateKind, IndexInfo, Module, VTab, VTabCursor, VtabError,
    VtabResult,
};

struct Prefixes;
struct Table;

/// `prefixes_cursor`
struct Cursor {
    rowid: i64,
    s: Option<Vec<u8>>,
}

impl Module for Prefixes {
    /// `prefixesConnect`
    fn connect(&self, db: &mut Connection, _args: &[Vec<u8>]) -> VtabResult<Box<dyn VTab>> {
        let rc = db.declare_vtab("CREATE TABLE prefixes(prefix TEXT, original_string TEXT HIDDEN)");
        if rc != ErrorCode::OK {
            return Err(VtabError::code(rc));
        }
        db.vtab_config(config::INNOCUOUS, 0);
        Ok(Box::new(Table))
    }
    fn create_kind(&self) -> CreateKind {
        CreateKind::EponymousOnly
    }
}

impl VTab for Table {
    /// `prefixesBestIndex`
    fn best_index(&mut self, p: &mut IndexInfo) -> VtabResult<()> {
        let found = p
            .constraints
            .iter()
            .position(|c| c.i_column == 1 && c.op == op::EQ && c.usable);
        if let Some(i) = found {
            p.usage[i].argv_index = 1;
            p.usage[i].omit = true;
            p.estimated_cost = 10.0;
            p.estimated_rows = 10;
        } else {
            p.estimated_cost = 1_000_000_000.0;
            p.estimated_rows = 1_000_000_000;
        }
        Ok(())
    }
    fn open(&mut self) -> VtabResult<Box<dyn VTabCursor>> {
        Ok(Box::new(Cursor { rowid: 0, s: None }))
    }
}

impl Cursor {
    fn n(&self) -> i64 {
        self.s.as_ref().map_or(0, |s| s.len() as i64)
    }
}

impl VTabCursor for Cursor {
    /// `prefixesFilter`
    fn filter(
        &mut self,
        _db: &mut Connection,
        _n: i32,
        _s: Option<&[u8]>,
        args: &mut [Mem],
    ) -> VtabResult<()> {
        self.s = match args.first_mut() {
            Some(a) => {
                // (mprintf("%s"): up to the first NUL; NULL gives "".)
                let z = a.value_text(Encoding::Utf8).unwrap_or_default();
                let n = z.iter().position(|&c| c == 0).unwrap_or(z.len());
                Some(z[..n].to_vec())
            }
            None => None,
        };
        self.rowid = 0;
        Ok(())
    }
    fn next(&mut self, _db: &mut Connection) -> VtabResult<()> {
        self.rowid += 1;
        Ok(())
    }
    fn eof(&self) -> bool {
        self.rowid > self.n()
    }
    /// `prefixesColumn`
    fn column(
        &mut self,
        _db: &mut Connection,
        ctx: &mut FuncContext<'_>,
        i: i32,
    ) -> VtabResult<()> {
        let s = self.s.clone().unwrap_or_default();
        if i == 0 {
            let n = (self.n() - self.rowid).max(0) as usize;
            ctx.result_text(&s[..n]);
        } else if self.s.is_some() {
            ctx.result_text(&s);
        } else {
            ctx.result_null();
        }
        Ok(())
    }
    fn rowid(&mut self, _db: &mut Connection) -> VtabResult<i64> {
        Ok(self.rowid)
    }
}

/// `prefixLengthFunc`
fn prefix_length(ctx: &mut FuncContext<'_>, args: &mut [Mem]) {
    let l = args[0].value_text(Encoding::Utf8).map(<[u8]>::to_vec);
    let r = args[1].value_text(Encoding::Utf8).map(<[u8]>::to_vec);
    let (Some(l), Some(r)) = (l, r) else {
        ctx.result_int(0);
        return;
    };
    let at = |z: &[u8], i: usize| z.get(i).copied().unwrap_or(0);
    let n = l.len().max(r.len());
    let mut ret = 0i64;
    let mut i = 0;
    while i < n {
        if at(&l, i) == 0 || at(&l, i) != at(&r, i) {
            break;
        }
        if at(&l, i) & 0xC0 != 0x80 {
            ret += 1;
        }
        i += 1;
    }
    if at(&l, i) & 0xC0 == 0x80 {
        ret -= 1;
    }
    ctx.result_int(ret);
}

/// `sqlite3_prefixes_init`
pub(super) fn init(db: &mut Connection) -> ErrorCode {
    let rc = db.create_module("prefixes", Some(Arc::new(Prefixes)));
    if rc != ErrorCode::OK {
        return rc;
    }
    match db.create_function(
        "prefix_length",
        2,
        1,
        FuncImpl::Scalar(Arc::new(prefix_length)),
        false,
    ) {
        Ok(()) => ErrorCode::OK,
        Err(rc) => rc,
    }
}
