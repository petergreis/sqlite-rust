//! `ext/misc/wholenumber.c`: the virtual table `wholenumber`, whose rows
//! are the integers from 1 to 4294967295, with the bounds of a query on
//! `value` used.

use std::sync::Arc;

use sqlite3::connection::Connection;
use sqlite3::error::ErrorCode;
use sqlite3::vdbe::func::FuncContext;
use sqlite3::vdbe::mem::Mem;
use sqlite3::vtab::{
    CreateKind, IndexInfo, Module, VTab, VTabCursor, VtabResult, config, constraint_op as op,
};

struct WholeNumber;

impl Module for WholeNumber {
    /// `wholenumberConnect`
    fn connect(&self, db: &mut Connection, _args: &[Vec<u8>]) -> VtabResult<Box<dyn VTab>> {
        db.declare_vtab("CREATE TABLE x(value)");
        db.vtab_config(config::INNOCUOUS, 0);
        Ok(Box::new(Table))
    }

    fn create_kind(&self) -> CreateKind {
        CreateKind::Eponymous
    }
}

struct Table;

impl VTab for Table {
    /// `wholenumberBestIndex`
    fn best_index(&mut self, info: &mut IndexInfo) -> VtabResult<()> {
        let mut idx_num = 0;
        let mut lt_idx = None;
        let mut gt_idx = None;
        for (i, c) in info.constraints.iter().enumerate() {
            if !c.usable {
                continue;
            }
            if idx_num & 3 == 0 && c.op == op::GT {
                idx_num |= 1;
                lt_idx = Some(i);
            }
            if idx_num & 3 == 0 && c.op == op::GE {
                idx_num |= 2;
                lt_idx = Some(i);
            }
            if idx_num & 12 == 0 && c.op == op::LT {
                idx_num |= 4;
                gt_idx = Some(i);
            }
            if idx_num & 12 == 0 && c.op == op::LE {
                idx_num |= 8;
                gt_idx = Some(i);
            }
        }
        info.idx_num = idx_num;
        let mut argv_idx = 1;
        if let Some(i) = lt_idx {
            info.usage[i].argv_index = argv_idx;
            info.usage[i].omit = true;
            argv_idx += 1;
        }
        if let Some(i) = gt_idx {
            info.usage[i].argv_index = argv_idx;
            info.usage[i].omit = true;
        }
        if info.order_by.len() == 1 && !info.order_by[0].desc {
            info.order_by_consumed = true;
        }
        info.estimated_cost = if idx_num & 12 == 0 {
            1e99
        } else if idx_num & 3 == 0 {
            5.0
        } else {
            1.0
        };
        Ok(())
    }

    fn open(&mut self) -> VtabResult<Box<dyn VTabCursor>> {
        Ok(Box::new(Cursor { value: 0, max: 0 }))
    }
}

struct Cursor {
    value: i64,
    max: i64,
}

impl VTabCursor for Cursor {
    /// `wholenumberFilter`
    fn filter(
        &mut self,
        _db: &mut Connection,
        idx_num: i32,
        _idx_str: Option<&[u8]>,
        args: &mut [Mem],
    ) -> VtabResult<()> {
        self.value = 1;
        self.max = 0xffff_ffff;
        let mut i = 0;
        if idx_num & 3 != 0 {
            let mut v = args[0].int_value();
            if v <= self.max && idx_num & 1 != 0 {
                v += 1;
            }
            if v > self.value && v <= self.max {
                self.value = v;
            }
            i += 1;
        }
        if idx_num & 12 != 0 {
            let mut v = args[i].int_value();
            if v > 0 && (idx_num >> 2) & 1 != 0 {
                v -= 1;
            }
            if v >= self.value && v < self.max {
                self.max = v;
            }
        }
        Ok(())
    }

    fn next(&mut self, _db: &mut Connection) -> VtabResult<()> {
        self.value += 1;
        Ok(())
    }

    fn eof(&self) -> bool {
        self.value > self.max || self.value == 0
    }

    fn column(
        &mut self,
        _db: &mut Connection,
        ctx: &mut FuncContext<'_>,
        _i: i32,
    ) -> VtabResult<()> {
        ctx.result_int(self.value);
        Ok(())
    }

    fn rowid(&mut self, _db: &mut Connection) -> VtabResult<i64> {
        Ok(self.value)
    }
}

/// `sqlite3_wholenumber_init`
pub(super) fn init(db: &mut Connection) -> ErrorCode {
    db.create_module("wholenumber", Some(Arc::new(WholeNumber)))
}
