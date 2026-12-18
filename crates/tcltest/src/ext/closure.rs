//! `ext/misc/closure.c` (registered only when built with `SQLITE_TEST`):
//! the virtual table `transitive_closure(tablename=, idcolumn=,
//! parentcolumn=)`: for `root=X`, X and every node below it in the tree
//! the table describes, with its depth, in order of id.

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;

use sqlite3::connection::Connection;
use sqlite3::error::ErrorCode;
use sqlite3::printf::{Arg, mprintf};
use sqlite3::utf::Encoding;
use sqlite3::vdbe::Step;
use sqlite3::vdbe::func::FuncContext;
use sqlite3::vdbe::mem::{Mem, datatype};
use sqlite3::vtab::{
    CreateKind, IndexInfo, Module, VTab, VTabCursor, VtabError, VtabResult, constraint_op as op,
};

const COL_ID: i32 = 0;
const COL_DEPTH: i32 = 1;
const COL_ROOT: i32 = 2;
const COL_TABLENAME: i32 = 3;
const COL_IDCOLUMN: i32 = 4;
const COL_PARENTCOLUMN: i32 = 5;

/// Text up to its first NUL (what C's string functions see).
fn cstr(z: &[u8]) -> &[u8] {
    &z[..z.iter().position(|&c| c == 0).unwrap_or(z.len())]
}

/// `closureDequote`
fn dequote(z: &[u8]) -> Vec<u8> {
    let q = match z.first() {
        Some(b'[') => b']',
        Some(&q @ (b'\'' | b'"' | b'`')) => q,
        _ => return z.to_vec(),
    };
    let mut out = Vec::new();
    let mut i = 1;
    while i < z.len() {
        if z[i] == q {
            i += 1;
        }
        // (C copies the terminator when a quote ends the text.)
        match z.get(i) {
            Some(&c) => out.push(c),
            None => break,
        }
        i += 1;
    }
    cstr(&out).to_vec()
}

/// `closureValueOfKey`: the value of `key = value` in `z`.
fn value_of_key<'a>(key: &[u8], z: &'a [u8]) -> Option<&'a [u8]> {
    if z.len() < key.len() + 1 || !z.starts_with(key) {
        return None;
    }
    // (C's isspace(): also \v and \f.)
    let sp = |c: u8| matches!(c, b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r');
    let mut i = key.len();
    while i < z.len() && sp(z[i]) {
        i += 1;
    }
    if z.get(i) != Some(&b'=') {
        return None;
    }
    i += 1;
    while i < z.len() && sp(z[i]) {
        i += 1;
    }
    Some(&z[i..])
}

/// `closure_vtab`: the defaults of the hidden columns.
#[derive(Clone, Default)]
struct Names {
    table: Option<Vec<u8>>,
    id_column: Option<Vec<u8>>,
    parent_column: Option<Vec<u8>>,
}

struct Closure;
struct Table(Arc<Names>);

/// `closure_cursor`
struct Cursor {
    vtab: Arc<Names>,
    /// The cursor's own names (from the WHERE clause), if any.
    names: Names,
    /// The closure: (id, generation), in order of id.
    rows: Vec<(i64, i64)>,
    pos: usize,
}

impl Module for Closure {
    /// `closureConnect`
    fn connect(&self, db: &mut Connection, args: &[Vec<u8>]) -> VtabResult<Box<dyn VTab>> {
        let mut n = Names::default();
        let tab = cstr(&args[2]);
        for a in &args[3..] {
            let a = cstr(a);
            if let Some(v) = value_of_key(b"tablename", a) {
                let v = dequote(v);
                if v.eq_ignore_ascii_case(tab) {
                    return Err(VtabError::new(
                        ErrorCode::ERROR,
                        "self-referential closure table",
                    ));
                }
                n.table = Some(v);
            } else if let Some(v) = value_of_key(b"idcolumn", a) {
                n.id_column = Some(dequote(v));
            } else if let Some(v) = value_of_key(b"parentcolumn", a) {
                n.parent_column = Some(dequote(v));
            } else {
                let mut m = b"unrecognized argument: [".to_vec();
                m.extend_from_slice(a);
                m.extend_from_slice(b"]\n");
                return Err(VtabError::new(ErrorCode::ERROR, m));
            }
        }
        let rc = db.declare_vtab(
            "CREATE TABLE x(id,depth,root HIDDEN,tablename HIDDEN,idcolumn HIDDEN,parentcolumn HIDDEN)",
        );
        if rc != ErrorCode::OK {
            return Err(VtabError::code(rc));
        }
        Ok(Box::new(Table(Arc::new(n))))
    }
    fn create_kind(&self) -> CreateKind {
        CreateKind::Eponymous
    }
}

impl VTab for Table {
    /// `closureBestIndex`
    fn best_index(&mut self, p: &mut IndexInfo) -> VtabResult<()> {
        let mut plan = 0i32;
        let mut idx = 1;
        let mut cost = 10_000_000.0f64;
        for i in 0..p.constraints.len() {
            let c = &p.constraints[i];
            if !c.usable {
                continue;
            }
            let (col, o) = (c.i_column, c.op);
            if plan & 1 == 0 && col == COL_ROOT && o == op::EQ {
                plan |= 1;
                p.usage[i].argv_index = 1;
                p.usage[i].omit = true;
                cost /= 100.0;
            }
            if plan & 0xf0 == 0 && col == COL_DEPTH && matches!(o, op::LT | op::LE | op::EQ) {
                plan |= idx << 4;
                idx += 1;
                p.usage[i].argv_index = idx;
                if o == op::LT {
                    plan |= 2;
                }
                cost /= 5.0;
            }
            if plan & 0xf00 == 0 && col == COL_TABLENAME && o == op::EQ {
                plan |= idx << 8;
                idx += 1;
                p.usage[i].argv_index = idx;
                p.usage[i].omit = true;
                cost /= 5.0;
            }
            if plan & 0xf000 == 0 && col == COL_IDCOLUMN && o == op::EQ {
                plan |= idx << 12;
                idx += 1;
                p.usage[i].argv_index = idx;
                p.usage[i].omit = true;
            }
            if plan & 0xf0000 == 0 && col == COL_PARENTCOLUMN && o == op::EQ {
                plan |= idx << 16;
                idx += 1;
                p.usage[i].argv_index = idx;
                p.usage[i].omit = true;
            }
        }
        let n = &self.0;
        if (n.table.is_none() && plan & 0xf00 == 0)
            || (n.id_column.is_none() && plan & 0xf000 == 0)
            || (n.parent_column.is_none() && plan & 0xf0000 == 0)
        {
            plan = 0;
        }
        if plan & 1 == 0 {
            cost *= 1e30;
            for u in &mut p.usage {
                u.argv_index = 0;
            }
            plan = 0;
        }
        p.idx_num = plan;
        if p.order_by.len() == 1 && p.order_by[0].i_column == COL_ID && !p.order_by[0].desc {
            p.order_by_consumed = true;
        }
        p.estimated_cost = cost;
        Ok(())
    }

    fn open(&mut self) -> VtabResult<Box<dyn VTabCursor>> {
        Ok(Box::new(Cursor {
            vtab: self.0.clone(),
            names: Names::default(),
            rows: Vec::new(),
            pos: 0,
        }))
    }
}

impl VTabCursor for Cursor {
    /// `closureFilter`: the closure, breadth first.
    fn filter(
        &mut self,
        db: &mut Connection,
        idx_num: i32,
        _s: Option<&[u8]>,
        args: &mut [Mem],
    ) -> VtabResult<()> {
        self.names = Names::default();
        self.rows.clear();
        self.pos = 0;
        if idx_num & 1 == 0 {
            return Ok(());
        }
        let root = args[0].int_value();
        let mut mx_gen: i64 = 999_999_999;
        if idx_num & 0xf0 != 0 {
            mx_gen = args[((idx_num >> 4) & 0xf) as usize].int_value();
            if idx_num & 2 != 0 {
                mx_gen = mx_gen.wrapping_sub(1);
            }
        }
        let mut text =
            |shift: i32, own: &mut Option<Vec<u8>>, default: &Option<Vec<u8>>| -> Option<Vec<u8>> {
                if idx_num & (0xf << shift) != 0 {
                    let v = args[((idx_num >> shift) & 0xf) as usize]
                        .value_text(Encoding::Utf8)
                        .map(|z| cstr(z).to_vec());
                    // (mprintf("%s", NULL) is "".)
                    *own = Some(v.clone().unwrap_or_default());
                    v
                } else {
                    default.clone()
                }
            };
        let tn = text(8, &mut self.names.table, &self.vtab.table);
        let ic = text(12, &mut self.names.id_column, &self.vtab.id_column);
        let pc = text(16, &mut self.names.parent_column, &self.vtab.parent_column);
        fn s(z: &Option<Vec<u8>>) -> Arg<'_> {
            Arg::Str(z.as_deref())
        }
        let sql = mprintf(
            b"SELECT \"%w\".\"%w\" FROM \"%w\" WHERE \"%w\".\"%w\"=?1",
            &[s(&tn), s(&ic), s(&tn), s(&tn), s(&pc)],
        )
        .unwrap_or_default();
        let mut st = match db.prepare_v2(&sql) {
            Ok((Some(st), _)) => st,
            Ok((None, _)) => return Ok(()),
            Err(rc) => return Err(VtabError::new(rc, db.errmsg())),
        };
        let mut tree: BTreeMap<i64, i64> = BTreeMap::new();
        let mut queue = VecDeque::new();
        tree.insert(root, 0);
        queue.push_back((root, 0i64));
        while let Some((id, depth)) = queue.pop_front() {
            if depth >= mx_gen {
                continue;
            }
            st.bind_int64(db, 1, id);
            while let Ok(Step::Row) = st.step(db) {
                if st.column_type(db, 0) == datatype::INTEGER {
                    let new = st.column_int64(db, 0);
                    if let std::collections::btree_map::Entry::Vacant(e) = tree.entry(new) {
                        e.insert(depth + 1);
                        queue.push_back((new, depth + 1));
                    }
                }
            }
            st.reset(db);
        }
        st.finalize(db);
        self.rows = tree.into_iter().collect();
        Ok(())
    }

    fn next(&mut self, _db: &mut Connection) -> VtabResult<()> {
        self.pos += 1;
        Ok(())
    }

    fn eof(&self) -> bool {
        self.pos >= self.rows.len()
    }

    /// `closureColumn`
    fn column(
        &mut self,
        _db: &mut Connection,
        ctx: &mut FuncContext<'_>,
        i: i32,
    ) -> VtabResult<()> {
        let (id, depth) = self.rows[self.pos];
        let pick = |own: &Option<Vec<u8>>, default: &Option<Vec<u8>>| {
            own.clone().or_else(|| default.clone())
        };
        let text = match i {
            COL_ID => {
                ctx.result_int(id);
                return Ok(());
            }
            COL_DEPTH => {
                ctx.result_int(depth);
                return Ok(());
            }
            COL_TABLENAME => pick(&self.names.table, &self.vtab.table),
            COL_IDCOLUMN => pick(&self.names.id_column, &self.vtab.id_column),
            COL_PARENTCOLUMN => pick(&self.names.parent_column, &self.vtab.parent_column),
            _ => None,
        };
        if let Some(z) = text {
            ctx.result_text(&z);
        }
        Ok(())
    }

    fn rowid(&mut self, _db: &mut Connection) -> VtabResult<i64> {
        Ok(self.rows[self.pos].0)
    }
}

/// `sqlite3_closure_init`
pub(super) fn init(db: &mut Connection) -> ErrorCode {
    db.create_module("transitive_closure", Some(Arc::new(Closure)))
}
