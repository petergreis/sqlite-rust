//! `ext/misc/series.c`: the table-valued function `generate_series(START,
//! STOP, STEP)`, with the bounds of a query on `value`, ORDER BY, LIMIT
//! and OFFSET applied in the generator.

use std::sync::Arc;

use sqlite3::connection::Connection;
use sqlite3::error::ErrorCode;
use sqlite3::vdbe::func::FuncContext;
use sqlite3::vdbe::mem::{datatype, Mem};
use sqlite3::vtab::{
    config, constraint_op as op, scan_flag, CreateKind, IndexInfo, Module, VTab, VTabCursor,
    VtabError, VtabResult,
};

const COLUMN_VALUE: i32 = 0;
const COLUMN_START: i32 = 1;
const COLUMN_ROWID: i32 = -1;

struct Series;

impl Module for Series {
    /// `seriesConnect`
    fn connect(&self, db: &mut Connection, _args: &[Vec<u8>]) -> VtabResult<Box<dyn VTab>> {
        let rc = db.declare_vtab("CREATE TABLE x(value,start hidden,stop hidden,step hidden)");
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

struct Table;

impl VTab for Table {
    /// `seriesBestIndex`
    fn best_index(&mut self, info: &mut IndexInfo) -> VtabResult<()> {
        let mut idx_num = 0i32;
        let mut b_start_seen = false;
        let mut unusable_mask = 0;
        let mut a_idx = [-1i32; 7];
        for (i, c) in info.constraints.iter().enumerate() {
            let i = i as i32;
            if c.op >= op::LIMIT && c.op <= op::OFFSET {
                if !c.usable {
                } else if c.op == op::LIMIT {
                    a_idx[3] = i;
                    idx_num |= 0x20;
                } else {
                    a_idx[4] = i;
                    idx_num |= 0x40;
                }
                continue;
            }
            if c.i_column < COLUMN_START {
                if (c.i_column == COLUMN_VALUE || c.i_column == COLUMN_ROWID) && c.usable {
                    match c.op {
                        op::EQ | op::IS => {
                            idx_num |= 0x0080;
                            idx_num &= !0x3300;
                            a_idx[5] = i;
                            a_idx[6] = -1;
                            b_start_seen = true;
                        }
                        op::GE if idx_num & 0x0080 == 0 => {
                            idx_num |= 0x0100;
                            idx_num &= !0x0200;
                            a_idx[5] = i;
                            b_start_seen = true;
                        }
                        op::GT if idx_num & 0x0080 == 0 => {
                            idx_num |= 0x0200;
                            idx_num &= !0x0100;
                            a_idx[5] = i;
                            b_start_seen = true;
                        }
                        op::LE if idx_num & 0x0080 == 0 => {
                            idx_num |= 0x1000;
                            idx_num &= !0x2000;
                            a_idx[6] = i;
                        }
                        op::LT if idx_num & 0x0080 == 0 => {
                            idx_num |= 0x2000;
                            idx_num &= !0x1000;
                            a_idx[6] = i;
                        }
                        _ => {}
                    }
                }
                continue;
            }
            let i_col = c.i_column - COLUMN_START;
            let i_mask = 1 << i_col;
            if i_col == 0 && c.op == op::EQ {
                b_start_seen = true;
            }
            if !c.usable {
                unusable_mask |= i_mask;
                continue;
            } else if c.op == op::EQ {
                idx_num |= i_mask;
                a_idx[i_col as usize] = i;
            }
        }
        if a_idx[3] == 0 {
            // (As C: "Ignore OFFSET if LIMIT is omitted".)
            idx_num &= !0x60;
            a_idx[4] = 0;
        }
        let mut n_arg = 0;
        for (i, &j) in a_idx.iter().enumerate() {
            if j >= 0 {
                n_arg += 1;
                info.usage[j as usize].argv_index = n_arg;
                // (!SQLITE_SERIES_CONSTRAINT_VERIFY || i>=3)
                let _ = i;
                info.usage[j as usize].omit = true;
            }
        }
        if !b_start_seen {
            return Err(VtabError::error(
                "first argument to \"generate_series()\" missing or unusable",
            ));
        }
        if unusable_mask & !idx_num != 0 {
            return Err(VtabError::code(ErrorCode::CONSTRAINT));
        }
        if idx_num & 0x03 == 0x03 {
            info.estimated_cost = f64::from(2 - i32::from(idx_num & 4 != 0));
            info.estimated_rows = 1000;
            if !info.order_by.is_empty() && info.order_by[0].i_column == 0 {
                if info.order_by[0].desc {
                    idx_num |= 0x08;
                } else {
                    idx_num |= 0x10;
                }
                info.order_by_consumed = true;
            }
        } else if idx_num & 0x21 == 0x21 {
            info.estimated_rows = 2500;
        } else {
            info.estimated_rows = 2_147_483_647;
        }
        info.idx_num = idx_num;
        info.idx_flags = scan_flag::HEX;
        Ok(())
    }

    fn open(&mut self) -> VtabResult<Box<dyn VTabCursor>> {
        Ok(Box::new(Cursor::default()))
    }
}

#[derive(Default)]
struct Cursor {
    o_base: i64,
    o_term: i64,
    o_step: i64,
    base: i64,
    term: i64,
    step: u64,
    value: i64,
    desc: bool,
    done: bool,
}

fn span64(a: i64, b: i64) -> u64 {
    (a as u64).wrapping_sub(b as u64)
}
fn add64(a: i64, b: u64) -> i64 {
    (a as u64).wrapping_add(b) as i64
}
fn sub64(a: i64, b: u64) -> i64 {
    (a as u64).wrapping_sub(b) as i64
}

/// `seriesRealToI64`
fn real_to_i64(r: f64) -> i64 {
    if r < -9_223_372_036_854_774_784.0 {
        return i64::MIN;
    }
    if r > 9_223_372_036_854_774_784.0 {
        return i64::MAX;
    }
    r as i64
}

impl Cursor {
    /// `seriesSteps`
    fn steps(&self) -> u64 {
        if self.desc {
            span64(self.base, self.term) / self.step
        } else {
            span64(self.term, self.base) / self.step
        }
    }

    fn no_rows(&mut self) {
        self.base = 0;
        self.term = 0;
        self.step = 1;
        self.desc = false;
        self.done = true;
    }

    /// `seriesFilter`, false for no rows.
    #[allow(clippy::too_many_lines)]
    fn start(&mut self, idx_num: i32, args: &mut [Mem]) -> bool {
        let mut i_arg = 0;
        let mut i_min = i64::MIN;
        let mut i_max = i64::MAX;
        let mut i_limit = 0i64;
        let mut i_offset = 0i64;
        if args.iter().any(|a| a.value_type() == datatype::NULL) {
            return false;
        }
        let mut next = |args: &mut [Mem]| {
            let v = args[i_arg].int_value();
            i_arg += 1;
            v
        };
        self.o_base = if idx_num & 0x01 != 0 { next(args) } else { 0 };
        self.o_term = if idx_num & 0x02 != 0 {
            next(args)
        } else {
            0xffff_ffff
        };
        self.o_step = if idx_num & 0x04 != 0 {
            let s = next(args);
            if s == 0 {
                1
            } else {
                s
            }
        } else {
            1
        };
        if idx_num & 0x05 == 0 && idx_num & 0x0380 != 0 {
            self.o_base = i64::MIN;
        }
        if idx_num & 0x06 == 0 && idx_num & 0x3080 != 0 {
            self.o_term = i64::MAX;
        }
        self.base = self.o_base;
        self.term = self.o_term;
        self.step = if self.o_step > 0 {
            self.o_step as u64
        } else if self.o_step > i64::MIN {
            (-self.o_step) as u64
        } else {
            (i64::MAX as u64) + 1
        };
        self.desc = self.o_step < 0;
        if !self.desc && self.base > self.term {
            return false;
        }
        if self.desc && self.base < self.term {
            return false;
        }
        if idx_num & 0x20 != 0 {
            i_limit = next(args);
            if idx_num & 0x40 != 0 {
                i_offset = next(args);
            }
        }
        if idx_num & 0x3380 != 0 {
            let mut i_arg2 = i_arg;
            if idx_num & 0x0080 != 0 {
                if args[i_arg2].value_numeric_type() == datatype::FLOAT {
                    let r = args[i_arg2].real_value();
                    if r == r.ceil() && r >= i64::MIN as f64 && r <= i64::MAX as f64 {
                        i_min = real_to_i64(r);
                        i_max = i_min;
                    } else {
                        return false;
                    }
                } else {
                    i_min = args[i_arg2].int_value();
                    i_max = i_min;
                }
            } else {
                if idx_num & 0x0300 != 0 {
                    if args[i_arg2].value_numeric_type() == datatype::FLOAT {
                        let r = args[i_arg2].real_value();
                        i_arg2 += 1;
                        if r <= i64::MIN as f64 {
                            i_min = i64::MIN;
                        } else if r > i64::MAX as f64 {
                            return false;
                        } else {
                            i_min = real_to_i64(r.ceil());
                            if idx_num & 0x0200 != 0 && r == r.ceil() {
                                if i_min == i64::MAX {
                                    return false;
                                }
                                i_min += 1;
                            }
                        }
                    } else {
                        i_min = args[i_arg2].int_value();
                        i_arg2 += 1;
                        if idx_num & 0x0200 != 0 {
                            if i_min == i64::MAX {
                                return false;
                            }
                            i_min += 1;
                        }
                    }
                }
                if idx_num & 0x3000 != 0 {
                    if args[i_arg2].value_numeric_type() == datatype::FLOAT {
                        let r = args[i_arg2].real_value();
                        if r >= i64::MAX as f64 {
                            i_max = i64::MAX;
                        } else if r <= i64::MIN as f64 {
                            return false;
                        } else {
                            i_max = real_to_i64(r.floor());
                            if idx_num & 0x2000 != 0 && r == r.floor() {
                                if i_max == i64::MIN {
                                    return false;
                                }
                                i_max -= 1;
                            }
                        }
                    } else {
                        i_max = args[i_arg2].int_value();
                        if idx_num & 0x2000 != 0 {
                            if i_max == i64::MIN {
                                return false;
                            }
                            i_max -= 1;
                        }
                    }
                }
                if i_min > i_max {
                    return false;
                }
            }
            if !self.desc {
                if self.base < i_min {
                    let span = span64(i_min, self.base);
                    self.base = add64(self.base, (span / self.step).wrapping_mul(self.step));
                    if self.base < i_min {
                        if self.base > sub64(i64::MAX, self.step) {
                            return false;
                        }
                        self.base = add64(self.base, self.step);
                    }
                }
                if self.term > i_max {
                    self.term = i_max;
                }
            } else {
                if self.base > i_max {
                    let span = span64(self.base, i_max);
                    self.base = sub64(self.base, (span / self.step).wrapping_mul(self.step));
                    if self.base > i_max {
                        if self.base < add64(i64::MIN, self.step) {
                            return false;
                        }
                        self.base = sub64(self.base, self.step);
                    }
                }
                if self.term < i_min {
                    self.term = i_min;
                }
            }
        }
        if !self.desc {
            if self.base > self.term {
                return false;
            }
            self.term = sub64(self.term, span64(self.term, self.base) % self.step);
        } else {
            if self.base < self.term {
                return false;
            }
            self.term = add64(self.term, span64(self.base, self.term) % self.step);
        }
        if (idx_num & 0x0008 != 0 && !self.desc) || (idx_num & 0x0010 != 0 && self.desc) {
            std::mem::swap(&mut self.base, &mut self.term);
            self.desc = !self.desc;
        }
        if idx_num & 0x20 != 0 {
            if i_offset > 0 {
                if self.steps() < i_offset as u64 {
                    return false;
                } else if self.desc {
                    self.base = sub64(self.base, self.step.wrapping_mul(i_offset as u64));
                } else {
                    self.base = add64(self.base, self.step.wrapping_mul(i_offset as u64));
                }
            }
            if i_limit >= 0 && self.steps() > i_limit as u64 {
                self.term = add64(self.base, ((i_limit - 1) as u64).wrapping_mul(self.step));
            }
        }
        self.value = self.base;
        self.done = false;
        true
    }
}

impl VTabCursor for Cursor {
    fn filter(
        &mut self,
        _db: &mut Connection,
        idx_num: i32,
        _idx_str: Option<&[u8]>,
        args: &mut [Mem],
    ) -> VtabResult<()> {
        if !self.start(idx_num, args) {
            self.no_rows();
        }
        Ok(())
    }

    /// `seriesNext`
    fn next(&mut self, _db: &mut Connection) -> VtabResult<()> {
        if self.value == self.term {
            self.done = true;
        } else if self.desc {
            self.value = sub64(self.value, self.step);
        } else {
            self.value = add64(self.value, self.step);
        }
        Ok(())
    }

    fn eof(&self) -> bool {
        self.done
    }

    /// `seriesColumn`
    fn column(
        &mut self,
        _db: &mut Connection,
        ctx: &mut FuncContext<'_>,
        i: i32,
    ) -> VtabResult<()> {
        let x = match i {
            1 => self.o_base,
            2 => self.o_term,
            3 => self.o_step,
            _ => self.value,
        };
        ctx.result_int(x);
        Ok(())
    }

    fn rowid(&mut self, _db: &mut Connection) -> VtabResult<i64> {
        Ok(self.value)
    }
}

/// `sqlite3_series_init`
pub(super) fn init(db: &mut Connection) -> ErrorCode {
    db.create_module("generate_series", Some(Arc::new(Series)))
}
