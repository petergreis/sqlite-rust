//! Trigger sub-programs (`VdbeFrame`, `sqlite3VdbeFrameRestore`).
//!
//! `OP_Program` runs a trigger or foreign-key action program in a new
//! frame: the statement's instructions, registers and cursors are set
//! aside (the [`Frame`] keeps them) and the sub-program's take their place
//! until its `OP_Halt` returns.  As in C, the sub-program's registers live
//! between runs in the register named by the calling `OP_Program`'s P3
//! (a [`MemObject::Frame`]), so a trigger fired for each row reuses them.

use super::cursor::VdbeCursor;
use super::mem::{flags as mf, Mem, MemObject};
use super::program::{Op, Vdbe};
use crate::connection::Connection;

/// A frame of a running sub-program: what `OP_Program` set aside.
#[derive(Debug)]
pub struct Frame {
    /// `aOp`: the caller's instructions.
    pub ops: Vec<Op>,
    /// `aMem`: the caller's registers.
    pub mem: Vec<Mem>,
    /// `apCsr`: the caller's cursors.
    pub cursors: Vec<Option<VdbeCursor>>,
    /// `pc`: the address of the calling `OP_Program`.
    pub pc: usize,
    /// `token`: which trigger (for the recursive-trigger check).
    pub token: usize,
    /// `lastRowid`: the connection's last rowid when the frame began.
    pub last_rowid: i64,
    /// `nChange`: the caller's change count.
    pub n_change: i64,
    /// `nDbChange`: the connection's change count.
    pub n_db_change: i64,
    /// `aOnce`: the `OP_Once` flags of the sub-program in this frame.
    pub once: Vec<u8>,
    /// `pAuxData`: the caller's function aux data.
    pub aux_data: Vec<super::func::AuxData>,
}

impl Vdbe {
    /// `sqlite3VdbeFrameRestore`: close the sub-program's cursors and
    /// return to the caller of `frame`.  The sub-program's registers go
    /// back into the caller's register for them.  Returns the address of
    /// the calling `OP_Program`.
    pub(crate) fn frame_restore(&mut self, frame: Frame, db: &mut Connection) -> usize {
        for i in 0..self.cursors.len() {
            self.free_cursor(i, db);
        }
        let child_mem = std::mem::replace(&mut self.mem, frame.mem);
        self.ops = frame.ops;
        self.cursors = frame.cursors;
        db.last_rowid = frame.last_rowid;
        self.n_change = frame.n_change;
        db.n_change = frame.n_db_change;
        // sqlite3VdbeDeleteAuxData(.., -1, 0), then the caller's.
        self.aux_data = frame.aux_data;
        let rt = self.ops[frame.pc].p3 as usize;
        if let Some(MemObject::Frame(m)) = self.mem[rt].obj.as_deref_mut() {
            *m = child_mem;
        }
        frame.pc
    }

    /// The part of `closeAllCursors` for frames: close the cursors of
    /// every running sub-program and return to the statement's own
    /// program.
    pub(crate) fn unwind_frames(&mut self, db: &mut Connection) {
        if self.frames.is_empty() {
            return;
        }
        // Cursors of the frames between the innermost and the root (C
        // closes them when the frames are deleted).
        while self.frames.len() > 1 {
            let f = self.frames.pop().expect("more than one");
            let pc = self.frame_restore(f, db);
            let _ = pc;
        }
        let root = self.frames.pop().expect("one");
        self.frame_restore(root, db);
    }
}

/// The registers of a sub-program, taken out of the caller's register
/// `rt` (made there the first time, with `n` undefined registers).
pub(crate) fn take_frame_registers(rt: &mut Mem, n: usize) -> Vec<Mem> {
    if rt.flags & mf::BLOB != 0 {
        if let Some(MemObject::Frame(m)) = rt.obj.as_deref_mut() {
            return std::mem::take(m);
        }
    }
    *rt = Mem::null();
    rt.flags = mf::BLOB | mf::DYN;
    rt.obj = Some(Box::new(MemObject::Frame(Vec::new())));
    vec![Mem::undefined(); n]
}
