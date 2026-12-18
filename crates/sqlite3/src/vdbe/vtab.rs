//! The virtual-table opcodes of `vdbe.c` (`OP_VOpen`, `OP_VFilter`,
//! `OP_VColumn`, `OP_VNext`, `OP_VUpdate`, ...): what they do, as methods
//! the interpreter calls.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use crate::connection::Connection;
use crate::error::ErrorCode;
use crate::utf::Encoding;
use crate::vtab::{VTabCursor, VTable, VtabError, VtabResult};

use super::cursor::{CurKind, VdbeCursor};
use super::func::FuncContext;
use super::mem::{Mem, flags as mf};
use super::program::{FuncDef, Vdbe};

/// An open virtual-table cursor (`sqlite3_vtab_cursor` and its table).
pub struct VCursor {
    /// The module's cursor.
    pub cur: Box<dyn VTabCursor>,
    /// `pVtab`
    pub vt: Arc<VTable>,
}

impl std::fmt::Debug for VCursor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VCursor").field("vt", &self.vt).finish()
    }
}

impl Drop for VCursor {
    fn drop(&mut self) {
        self.vt.n_cursor.fetch_sub(1, Ordering::Relaxed);
    }
}

/// The function a virtual table's `xColumn` sees (`nullFunc` of
/// `OP_VColumn`).
fn null_func() -> &'static FuncDef {
    static F: std::sync::OnceLock<FuncDef> = std::sync::OnceLock::new();
    F.get_or_init(|| FuncDef {
        name: String::new(),
        n_arg: 0,
        func_flags: crate::sql::codegen::funcflag::RESULT_SUBTYPE,
        imp: super::func::FuncImpl::None,
    })
}

impl Vdbe {
    /// The virtual-table cursor of cursor `i`.
    fn vcursor(&mut self, i: usize) -> Option<&mut VCursor> {
        match self.cursors.get(i)?.as_ref()?.kind {
            CurKind::Vtab(k) => self.vcursors.get_mut(k)?.as_mut(),
            _ => None,
        }
    }

    /// `OP_VOpen`: open cursor `i` on `vt`.
    pub(crate) fn op_vopen(&mut self, i: usize, vt: &Arc<VTable>) -> VtabResult<()> {
        // A table dropped since the statement was prepared (pVtab==0).
        if vt.destroyed.load(Ordering::Relaxed) {
            return Err(VtabError::code(ErrorCode::LOCKED));
        }
        if let Some(c) = self.vcursor(i) {
            if Arc::ptr_eq(&c.vt, vt) {
                return Ok(());
            }
        }
        let cur = vt.lock()?.open()?;
        vt.n_cursor.fetch_add(1, Ordering::Relaxed);
        let vc = VCursor {
            cur,
            vt: vt.clone(),
        };
        let slot = match self.vcursors.iter().position(Option::is_none) {
            Some(k) => k,
            None => {
                self.vcursors.push(None);
                self.vcursors.len() - 1
            }
        };
        self.vcursors[slot] = Some(vc);
        self.cursors[i] = Some(VdbeCursor::new(CurKind::Vtab(slot), 0));
        Ok(())
    }

    /// `OP_VFilter`: start cursor `i` with `idx_num`, `idx_str` and the
    /// arguments in the registers after `reg`.  True at EOF.
    pub(crate) fn op_vfilter(
        &mut self,
        db: &mut Connection,
        i: usize,
        reg: usize,
        idx_str: Option<&[u8]>,
    ) -> VtabResult<bool> {
        let i_query = self.mem[reg].i as i32;
        let n_arg = self.mem[reg + 1].i.max(0) as usize;
        let Some(CurKind::Vtab(k)) = self.cursors[i].as_ref().map(|c| c.kind) else {
            return Err(VtabError::code(ErrorCode::INTERNAL));
        };
        let vc = self.vcursors[k].as_mut().expect("an open cursor");
        let args = &mut self.mem[reg + 2..reg + 2 + n_arg];
        vc.cur.filter(db, i_query, idx_str, args)?;
        let eof = vc.cur.eof();
        if let Some(c) = self.cursors[i].as_mut() {
            c.null_row = false;
        }
        Ok(eof)
    }

    /// `OP_VColumn`: column `col` of cursor `i` into register `dest`
    /// (`nochng`: `OPFLAG_NOCHNG`, for `sqlite3_vtab_nochange`).
    pub(crate) fn op_vcolumn(
        &mut self,
        db: &mut Connection,
        i: usize,
        col: i32,
        dest: usize,
        nochng: bool,
        limit: i64,
    ) -> VtabResult<()> {
        let null_row = self.cursors[i].as_ref().is_some_and(|c| c.null_row);
        if null_row {
            self.mem[dest].set_null();
            return Ok(());
        }
        let enc = db.enc;
        let mut out = std::mem::take(&mut self.mem[dest]);
        if nochng {
            out.set_null();
            out.flags = mf::NULL | mf::ZERO;
            out.n_zero = 0;
        } else {
            out.set_type_flag(mf::NULL);
        }
        let Some(vc) = self.vcursor(i) else {
            return Err(VtabError::code(ErrorCode::INTERNAL));
        };
        let mut ctx = FuncContext {
            out: &mut out,
            acc: None,
            func: null_func(),
            enc,
            limit,
            is_error: 0,
            skip_flag: false,
            coll: None,
            i_op: 0,
            aux: None,
            db: None,
            current_time: None,
            pure: None,
        };
        let r = vc.cur.column(db, &mut ctx, col);
        let is_error = ctx.is_error;
        out.change_encoding(enc);
        let r = match r {
            Err(e) => Err(e),
            Ok(()) if is_error > 0 => {
                let msg = out.value_text(Encoding::Utf8).unwrap_or_default().to_vec();
                Err(VtabError::new(ErrorCode(is_error), msg))
            }
            Ok(()) => Ok(()),
        };
        self.mem[dest] = out;
        r
    }

    /// `OP_VNext`: advance cursor `i`.  True if there is a row.
    pub(crate) fn op_vnext(&mut self, db: &mut Connection, i: usize) -> VtabResult<bool> {
        if self.cursors[i].as_ref().is_some_and(|c| c.null_row) {
            return Ok(false);
        }
        let Some(vc) = self.vcursor(i) else {
            return Err(VtabError::code(ErrorCode::INTERNAL));
        };
        vc.cur.next(db)?;
        Ok(!vc.cur.eof())
    }

    /// `OP_Rowid` on a virtual-table cursor.
    pub(crate) fn op_vrowid(&mut self, db: &mut Connection, i: usize) -> VtabResult<i64> {
        let Some(vc) = self.vcursor(i) else {
            return Err(VtabError::code(ErrorCode::INTERNAL));
        };
        vc.cur.rowid(db)
    }

    /// Closes the virtual-table cursor in slot `k`.
    pub(crate) fn close_vcursor(&mut self, k: usize, db: &mut Connection) {
        if let Some(s) = self.vcursors.get_mut(k) {
            if let Some(mut c) = s.take() {
                c.cur.close(db);
            }
        }
    }

    /// `OP_VUpdate`: `xUpdate` with the `n` registers from `reg`; the
    /// rowid it gives for an insert.
    pub(crate) fn op_vupdate(
        &mut self,
        db: &mut Connection,
        vt: &Arc<VTable>,
        reg: usize,
        n: usize,
        on_conflict: u8,
    ) -> VtabResult<i64> {
        if vt.destroyed.load(Ordering::Relaxed) {
            return Err(VtabError::code(ErrorCode::LOCKED));
        }
        let saved = db.vtab_on_conflict;
        db.vtab_on_conflict = on_conflict;
        let r = vt
            .lock()
            .and_then(|mut v| v.update(db, &mut self.mem[reg..reg + n]));
        db.vtab_on_conflict = saved;
        r
    }
}

/// The result of a virtual-table method as a register value (for
/// `OP_VCheck`).
pub(crate) fn text_mem(z: Option<Vec<u8>>) -> Mem {
    match z {
        Some(z) => Mem::from_text(&z, Encoding::Utf8),
        None => Mem::null(),
    }
}
