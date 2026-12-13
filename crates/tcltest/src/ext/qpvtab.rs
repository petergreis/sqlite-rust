//! `ext/misc/qpvtab.c`: the virtual table `qpvtab`, whose rows are what
//! `xBestIndex` was given (constraints, ORDER BY, `sqlite3_vtab_distinct`,
//! flags, columns used), for testing the query planner.

use std::sync::Arc;

use sqlite3::connection::Connection;
use sqlite3::error::ErrorCode;
use sqlite3::printf::{mprintf, Arg};
use sqlite3::utf::Encoding;
use sqlite3::vdbe::func::FuncContext;
use sqlite3::vdbe::mem::{datatype, Mem};
use sqlite3::vtab::{
    constraint_op as op, CreateKind, IndexInfo, Module, VTab, VTabCursor, VtabError, VtabResult,
};

/// `azColname`
const COLNAME: [&str; 13] = [
    "vn", "ix", "cn", "op", "ux", "rhs", "a", "b", "c", "d", "e", "flags", "",
];

const VN: i32 = 0;
const IX: i32 = 1;
const OP: i32 = 3;
const UX: i32 = 4;
const RHS: i32 = 5;
const A: i32 = 6;
const E: i32 = 10;
const FLAGS: i32 = 11;
const NONE: i32 = 12;

struct Qpvtab;
struct Table;

/// `qpvtab_cursor`
struct Cursor {
    rowid: i64,
    data: Vec<u8>,
    flags: i32,
}

impl Module for Qpvtab {
    /// `qpvtabConnect`
    fn connect(&self, db: &mut Connection, _args: &[Vec<u8>]) -> VtabResult<Box<dyn VTab>> {
        let rc = db.declare_vtab(
            "CREATE TABLE x( vn TEXT, ix INT, cn TEXT, op INT, ux BOOLEAN, rhs TEXT, \
             a, b, c, d, e, flags INT HIDDEN)",
        );
        if rc != ErrorCode::OK {
            return Err(VtabError::code(rc));
        }
        Ok(Box::new(Table))
    }
    fn create_kind(&self) -> CreateKind {
        CreateKind::EponymousOnly
    }
}

/// `qpvtabStrAppendValue`
fn append_value(out: &mut Vec<u8>, v: &Mem) {
    let mut v = v.clone();
    match v.value_type() {
        datatype::NULL => out.extend_from_slice(b"NULL"),
        datatype::INTEGER => out.extend_from_slice(v.int_value().to_string().as_bytes()),
        datatype::FLOAT => {
            out.extend(mprintf(b"%!f", &[Arg::Double(v.real_value())]).unwrap_or_default());
        }
        datatype::TEXT => {
            let a = v.value_text(Encoding::Utf8).unwrap_or_default().to_vec();
            out.push(b'\'');
            for &c in a.iter().take_while(|&&c| c != 0) {
                let c = if c == b'\n' { b' ' } else { c };
                out.push(c);
                if c == b'\'' {
                    out.push(c);
                }
            }
            out.push(b'\'');
        }
        _ => {
            let a = v.value_blob().unwrap_or_default().to_vec();
            out.extend_from_slice(b"x'");
            for c in a {
                out.extend_from_slice(format!("{c:02x}").as_bytes());
            }
            out.push(b'\'');
        }
    }
}

fn colname(i: i32) -> &'static str {
    if i >= 0 {
        COLNAME.get(i as usize).copied().unwrap_or("")
    } else {
        "rowid"
    }
}

impl VTab for Table {
    /// `qpvtabBestIndex`: the rows to return go in `idxStr`.
    fn best_index(&mut self, p: &mut IndexInfo) -> VtabResult<()> {
        let mut s = format!("nConstraint,{},,,,\n", p.constraints.len()).into_bytes();
        for i in 0..p.constraints.len() {
            let c = p.constraints[i];
            let mut col = c.i_column;
            if col == FLAGS && c.usable {
                let v = p.rhs_value(i).ok().map(|m| m.clone().int_value() as i32);
                if let Some(v) = v {
                    p.idx_num = v;
                    if v & 0x002 != 0 {
                        p.order_by_consumed = true;
                    }
                }
            }
            if c.op == op::LIMIT || c.op == op::OFFSET {
                col = NONE;
            }
            s.extend_from_slice(
                format!(
                    "aConstraint,{},{},{},{},",
                    i,
                    colname(col),
                    c.op,
                    i32::from(c.usable)
                )
                .as_bytes(),
            );
            if let Ok(v) = p.rhs_value(i) {
                append_value(&mut s, v);
            }
            s.push(b'\n');
        }
        let mut k = 0;
        for i in 0..p.constraints.len() {
            let c = p.constraints[i];
            let mut col = c.i_column;
            if c.op == op::LIMIT || c.op == op::OFFSET {
                col = NONE;
            }
            if col >= A && c.usable {
                k += 1;
                p.usage[i].argv_index = k;
                if col <= FLAGS || p.idx_num & 0x004 != 0 {
                    p.usage[i].omit = true;
                }
            }
        }
        s.extend_from_slice(format!("nOrderBy,{},,,,\n", p.order_by.len()).as_bytes());
        for (i, o) in p.order_by.iter().enumerate() {
            s.extend_from_slice(
                format!(
                    "aOrderBy,{},{},{},,\n",
                    i,
                    colname(o.i_column),
                    i32::from(o.desc)
                )
                .as_bytes(),
            );
        }
        s.extend_from_slice(format!("sqlite3_vtab_distinct,{},,,,\n", p.distinct()).as_bytes());
        s.extend_from_slice(format!("idxFlags,{},,,,\n", p.idx_flags).as_bytes());
        s.extend_from_slice(format!("colUsed,{},,,,\n", p.col_used as i32).as_bytes());
        p.estimated_cost = 10.0;
        p.estimated_rows = 10;
        s.extend_from_slice(format!("idxNum,{},,,,\n", p.idx_num).as_bytes());
        s.extend_from_slice(
            format!("orderByConsumed,{},,,,\n", i32::from(p.order_by_consumed)).as_bytes(),
        );
        p.idx_str = Some(s);
        Ok(())
    }
    fn open(&mut self) -> VtabResult<Box<dyn VTabCursor>> {
        Ok(Box::new(Cursor {
            rowid: 0,
            data: Vec::new(),
            flags: 0,
        }))
    }
}

/// C's `atoi`
fn atoi(z: &[u8]) -> i64 {
    let n = z
        .iter()
        .take_while(|&&c| c == b' ' || (9..=13).contains(&c))
        .count();
    let z = &z[n..];
    let (neg, d) = match z.first() {
        Some(b'-') => (true, &z[1..]),
        Some(b'+') => (false, &z[1..]),
        _ => (false, z),
    };
    let v = d
        .iter()
        .take_while(|c| c.is_ascii_digit())
        .fold(0i64, |a, &c| {
            a.wrapping_mul(10).wrapping_add(i64::from(c - b'0'))
        });
    i64::from(if neg { -v } else { v } as i32)
}

impl VTabCursor for Cursor {
    /// `qpvtabFilter`
    fn filter(
        &mut self,
        _db: &mut Connection,
        n: i32,
        s: Option<&[u8]>,
        _a: &mut [Mem],
    ) -> VtabResult<()> {
        self.rowid = 0;
        let s = s.unwrap_or_default();
        let len = s.iter().position(|&c| c == 0).unwrap_or(s.len());
        self.data = s[..len].to_vec();
        self.flags = n;
        Ok(())
    }
    /// `qpvtabNext`: the next line.
    fn next(&mut self, _db: &mut Connection) -> VtabResult<()> {
        let r = self.rowid as usize;
        if r < self.data.len() {
            // (C would run off the end without a newline; every line has
            // one.)
            self.rowid = match self.data[r..].iter().position(|&c| c == b'\n') {
                Some(k) => (r + k + 1) as i64,
                None => self.data.len() as i64,
            };
        }
        Ok(())
    }
    fn eof(&self) -> bool {
        self.rowid as usize >= self.data.len()
    }
    /// `qpvtabColumn`
    fn column(
        &mut self,
        _db: &mut Connection,
        ctx: &mut FuncContext<'_>,
        i: i32,
    ) -> VtabResult<()> {
        let r = self.rowid as usize;
        if (VN..=RHS).contains(&i) && r < self.data.len() {
            let mut z = r;
            let mut j = VN;
            let mut end;
            loop {
                let sep = if j == RHS { b'\n' } else { b',' };
                end = self.data[z..].iter().position(|&c| c == sep).map(|k| z + k);
                match end {
                    Some(e) if j != i => {
                        z = e + 1;
                        j += 1;
                    }
                    _ => break,
                }
            }
            match end {
                Some(e) if e == z => ctx.result_null(),
                _ if i == IX || i == OP || i == UX => ctx.result_int(atoi(&self.data[z..])),
                Some(e) => ctx.result_text(&self.data[z..e]),
                None => ctx.result_text(&self.data[z..]),
            }
        } else if (A..=E).contains(&i) {
            if self.flags & 0x001 != 0 {
                ctx.result_int(i64::from(i - A + 1));
            } else {
                ctx.result_text(&[b'a' + (i - A) as u8]);
            }
        } else if i == FLAGS {
            ctx.result_int(i64::from(self.flags));
        }
        Ok(())
    }
    fn rowid(&mut self, _db: &mut Connection) -> VtabResult<i64> {
        Ok(self.rowid)
    }
}

/// `sqlite3_qpvtab_init`
pub(super) fn init(db: &mut Connection) -> ErrorCode {
    db.create_module("qpvtab", Some(Arc::new(Qpvtab)))
}
