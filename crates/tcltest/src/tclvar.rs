//! `register_tclvar_module` (`src/test_tclvar.c`): the "tclvar" virtual
//! table of the interpreter's global variables, whose TCL work is done by
//! procs of `testapi.tcl`.  The twin of `tools/tcltest/tclvar.c`.

use sqlite3::connection::Connection;
use sqlite3::error::ErrorCode;
use sqlite3::utf::Encoding;
use sqlite3::vdbe::func::FuncContext;
use sqlite3::vdbe::mem::{datatype, Mem};
use sqlite3::vtab::{
    constraint_op as op, CreateKind, IndexInfo, Module, VTab, VTabCursor, VtabError, VtabResult,
};

use crate::{call_back_lent, s, Frame};

/// A call of TCL proc `proc` (`op` "call" or "lcall"): the fields after
/// "ret", without their tags.
fn tv_call(
    lent: Option<(usize, &mut Connection)>,
    op: &str,
    proc_: &str,
    args: &[&[u8]],
) -> Option<Vec<Vec<u8>>> {
    let mut f: Frame = vec![s("tcl"), s(op), s(proc_)];
    f.extend(args.iter().map(|a| a.to_vec()));
    match call_back_lent(f, lent, None) {
        Some(r) if r.first().map(Vec::as_slice) == Some(b"ret") => Some(
            r[1..]
                .iter()
                .map(|v| v[1.min(v.len())..].to_vec())
                .collect(),
        ),
        _ => None,
    }
}

/// The text of a value, `None` for NULL (`sqlite3_value_text`).
fn text(m: &mut Mem) -> Option<Vec<u8>> {
    m.value_text(Encoding::Utf8).map(<[u8]>::to_vec)
}

pub(crate) struct TclvarModule {
    pub(crate) h: usize,
}

impl Module for TclvarModule {
    fn connect(&self, db: &mut Connection, _args: &[Vec<u8>]) -> VtabResult<Box<dyn VTab>> {
        db.declare_vtab(
            "CREATE TABLE x(  name TEXT,  arrayname TEXT,  value TEXT,  \
             fullname TEXT PRIMARY KEY) WITHOUT ROWID",
        );
        Ok(Box::new(TclvarTab { h: self.h }))
    }

    /// (xCreate is xConnect: eponymous too.)
    fn create_kind(&self) -> CreateKind {
        CreateKind::Eponymous
    }
}

struct TclvarTab {
    h: usize,
}

/// `tclvarSetOmit`
fn set_omit() -> bool {
    tv_call(None, "call", "::harness_tclvar_setomit", &[])
        .and_then(|r| r.first().cloned())
        .is_some_and(|v| v == b"1")
}

/// Set (or with `None`, unset) a variable.
fn tv_set(h: usize, db: &mut Connection, name: &[u8], value: Option<&[u8]>) {
    match value {
        Some(v) => tv_call(Some((h, db)), "call", "::harness_tclvar_set", &[name, v]),
        None => tv_call(Some((h, db)), "call", "::harness_tclvar_unset", &[name]),
    };
}

impl VTab for TclvarTab {
    /// `tclvarBestIndex`
    fn best_index(&mut self, info: &mut IndexInfo) -> VtabResult<()> {
        let mut z: Vec<u8> = Vec::new();
        let mut i_str = 0;
        for ii in 0..info.constraints.len() {
            let c = info.constraints[ii];
            if !c.usable {
                continue;
            }
            let (k, omit_kind) = match (c.op, c.i_column) {
                (op::EQ, 0) => (b'e', Some(false)),
                (op::MATCH, 0) => (b'm', Some(true)),
                (op::GLOB, 2) => (b'g', None),
                (op::REGEXP, 2) => (b'r', None),
                (op::LIKE, 2) => (b'l', None),
                _ => continue,
            };
            if !z.contains(&k) {
                z.push(k);
                i_str += 1;
                info.usage[ii].argv_index = i_str;
                info.usage[ii].omit = omit_kind.unwrap_or_else(set_omit);
            }
        }
        info.idx_str = Some(z);
        Ok(())
    }

    fn open(&mut self) -> VtabResult<Box<dyn VTabCursor>> {
        Ok(Box::new(TclvarCursor {
            h: self.h,
            rows: Vec::new(),
            i_row: 0,
        }))
    }

    fn writable(&self) -> bool {
        true
    }

    /// `tclvarUpdate`
    fn update(&mut self, db: &mut Connection, args: &mut [Mem]) -> VtabResult<i64> {
        let h = self.h;
        if args.len() == 1 {
            let z = text(&mut args[0]).unwrap_or_default();
            tv_set(h, db, &z, None);
            return Ok(0);
        }
        if args[0].value_type() == datatype::NULL {
            let value = text(&mut args[4]);
            if args[5].value_type() != datatype::TEXT {
                return Err(VtabError::error("the 'fullname' column must be TEXT"));
            }
            let name = text(&mut args[5]).unwrap_or_default();
            tv_set(h, db, &name, value.as_deref());
            return Ok(0);
        }
        if args[0].value_type() == datatype::TEXT && args[1].value_type() == datatype::TEXT {
            let old = text(&mut args[0]).unwrap_or_default();
            let new = text(&mut args[1]).unwrap_or_default();
            let value = text(&mut args[4]);
            if old != new || value.is_none() {
                tv_set(h, db, &old, None);
            }
            if let Some(v) = &value {
                tv_set(h, db, &new, Some(v));
            }
            return Ok(0);
        }
        Err(VtabError::new(
            ErrorCode::ERROR,
            "prohibited TCL variable change",
        ))
    }
}

struct TclvarCursor {
    h: usize,
    /// Triples: name, has-element ("0"/"1"), element.
    rows: Vec<Vec<u8>>,
    i_row: usize,
}

impl TclvarCursor {
    fn field(&self, k: usize) -> &[u8] {
        &self.rows[self.i_row * 3 + k]
    }
}

impl VTabCursor for TclvarCursor {
    /// `tclvarFilter`
    fn filter(
        &mut self,
        db: &mut Connection,
        _idx_num: i32,
        idx_str: Option<&[u8]>,
        args: &mut [Mem],
    ) -> VtabResult<()> {
        let mut az: [Vec<u8>; 5] = Default::default();
        for (i, &c) in idx_str.unwrap_or_default().iter().enumerate() {
            let z = args.get_mut(i).and_then(text).unwrap_or_default();
            match c {
                b'e' => az[0] = z,
                b'm' => az[1] = z,
                b'g' => az[2] = z,
                b'r' => az[3] = z,
                b'l' => az[4] = z,
                _ => {}
            }
        }
        let a: Vec<&[u8]> = az.iter().map(Vec::as_slice).collect();
        self.rows =
            tv_call(Some((self.h, db)), "lcall", "::harness_tclvar_filter", &a).unwrap_or_default();
        self.i_row = 0;
        Ok(())
    }

    fn next(&mut self, _db: &mut Connection) -> VtabResult<()> {
        self.i_row += 1;
        Ok(())
    }

    fn eof(&self) -> bool {
        self.i_row * 3 >= self.rows.len()
    }

    /// `tclvarColumn`
    fn column(&mut self, db: &mut Connection, ctx: &mut FuncContext<'_>, i: i32) -> VtabResult<()> {
        let z1 = self.field(0).to_vec();
        let b_elem = self.field(1) == b"1";
        let z2 = if b_elem {
            self.field(2).to_vec()
        } else {
            Vec::new()
        };
        let cut = |z: &[u8]| z[..z.iter().position(|&c| c == 0).unwrap_or(z.len())].to_vec();
        match i {
            0 => ctx.result_text(&cut(&z1)),
            1 => ctx.result_text(&cut(&z2)),
            2 => {
                if let Some(r) = tv_call(
                    Some((self.h, db)),
                    "call",
                    "::harness_tclvar_value",
                    &[&z1, &z2],
                ) {
                    if let Some(v) = r.first() {
                        ctx.result_text(&cut(v));
                    }
                }
            }
            _ => {
                if b_elem {
                    let mut z = cut(&z1);
                    z.push(b'(');
                    z.extend_from_slice(&cut(&z2));
                    z.push(b')');
                    ctx.result_text(&z);
                } else {
                    ctx.result_text(&cut(&z1));
                }
            }
        }
        Ok(())
    }

    fn rowid(&mut self, _db: &mut Connection) -> VtabResult<i64> {
        Ok(0)
    }
}
