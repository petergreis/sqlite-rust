//! `fts3_tokenize_vtab.c`: the `fts3tokenize` virtual table, which shows
//! the tokens a tokenizer makes of its input.
//!
//! C's cursor holds the tokenizer's cursor between calls; here the input
//! is tokenized when the cursor is filtered, and the tokens (and the
//! error, if the tokenizer fails) are handed out one per row.

use std::sync::Arc;

use super::Fts3Global;
use super::tokenizer::{Tokenizer, TokenizerModule};
use crate::connection::Connection;
use crate::error::ErrorCode;
use crate::utf::Encoding;
use crate::vdbe::Mem;
use crate::vdbe::func::FuncContext;
use crate::vtab::{
    CreateKind, IndexInfo, Module, VTab, VTabCursor, VtabError, VtabResult, constraint_op as op,
};

/// `FTS3_TOK_SCHEMA`
const SCHEMA: &str = "CREATE TABLE x(input, token, start, end, position)";

/// The `fts3tokenize` module.
pub struct TokModule {
    global: Arc<Fts3Global>,
}

impl std::fmt::Debug for TokModule {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TokModule").finish_non_exhaustive()
    }
}

impl Module for TokModule {
    /// `fts3tokConnectMethod`
    fn connect(&self, db: &mut Connection, argv: &[Vec<u8>]) -> VtabResult<Box<dyn VTab>> {
        let rc = db.declare_vtab(SCHEMA);
        if rc != ErrorCode::OK {
            return Err(VtabError::code(rc));
        }
        let args: Vec<Vec<u8>> = argv[3..]
            .iter()
            .map(|a| super::doclist::dequote(a))
            .collect();
        let name: &[u8] = args.first().map_or(b"simple", |a| &a[..]);
        let Some(m) = self.global.find(name) else {
            let mut msg = b"unknown tokenizer: ".to_vec();
            msg.extend_from_slice(name);
            return Err(VtabError::error(msg));
        };
        let targs = if args.len() > 1 { &args[1..] } else { &[][..] };
        let tok = m.create(targs).map_err(VtabError::code)?;
        Ok(Box::new(TokTable {
            _module: m,
            tok: Arc::from(tok),
        }))
    }

    fn create_kind(&self) -> CreateKind {
        CreateKind::Eponymous
    }
}

/// An `fts3tokenize` table.
pub struct TokTable {
    _module: Arc<dyn TokenizerModule>,
    tok: Arc<dyn Tokenizer>,
}

impl std::fmt::Debug for TokTable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TokTable").finish_non_exhaustive()
    }
}

impl VTab for TokTable {
    /// `fts3tokBestIndexMethod`
    fn best_index(&mut self, info: &mut IndexInfo) -> VtabResult<()> {
        for i in 0..info.constraints.len() {
            let c = info.constraints[i];
            if c.usable && c.i_column == 0 && c.op == op::EQ {
                info.idx_num = 1;
                info.usage[i].argv_index = 1;
                info.usage[i].omit = true;
                info.estimated_cost = 1.0;
                return Ok(());
            }
        }
        info.idx_num = 0;
        Ok(())
    }

    fn open(&mut self) -> VtabResult<Box<dyn VTabCursor>> {
        Ok(Box::new(TokCursor {
            tok: self.tok.clone(),
            input: Vec::new(),
            tokens: Vec::new(),
            next: 0,
            current: None,
            rowid: 0,
        }))
    }
}

/// A token: its text, start, end and position.
type Tok = (Vec<u8>, i32, i32, i32);

/// An `fts3tokenize` cursor.
pub struct TokCursor {
    tok: Arc<dyn Tokenizer>,
    /// `zInput`
    input: Vec<u8>,
    /// The tokens of the input, and how the tokenizer ended (an error, or
    /// `Ok(None)`).
    tokens: Vec<Result<Option<Tok>, ErrorCode>>,
    next: usize,
    /// The row: `zToken` and the rest (`None`: EOF).
    current: Option<Tok>,
    /// `iRowid`
    rowid: i32,
}

impl std::fmt::Debug for TokCursor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TokCursor").finish_non_exhaustive()
    }
}

impl TokCursor {
    /// `fts3tokResetCursor`
    fn reset(&mut self) {
        self.input.clear();
        self.tokens.clear();
        self.next = 0;
        self.current = None;
        self.rowid = 0;
    }

    /// `fts3tokNextMethod`
    fn next_inner(&mut self) -> VtabResult<()> {
        self.rowid += 1;
        let r = self.tokens.get(self.next).cloned().unwrap_or(Ok(None));
        self.next += 1;
        match r {
            Ok(Some(t)) => {
                self.current = Some(t);
                Ok(())
            }
            Ok(None) => {
                self.reset();
                Ok(())
            }
            Err(e) => {
                self.reset();
                Err(VtabError::code(e))
            }
        }
    }
}

impl VTabCursor for TokCursor {
    /// `fts3tokFilterMethod`
    fn filter(
        &mut self,
        _db: &mut Connection,
        idx_num: i32,
        _idx_str: Option<&[u8]>,
        args: &mut [Mem],
    ) -> VtabResult<()> {
        self.reset();
        if idx_num != 1 {
            return Err(VtabError::code(ErrorCode::ERROR));
        }
        self.input = args[0]
            .value_text(Encoding::Utf8)
            .map(<[u8]>::to_vec)
            .unwrap_or_default();
        let tok = self.tok.clone();
        let mut c = tok.open(&self.input).map_err(VtabError::code)?;
        loop {
            match c.next() {
                Ok(Some(t)) => self
                    .tokens
                    .push(Ok(Some((t.text.to_vec(), t.start, t.end, t.pos)))),
                Ok(None) => {
                    self.tokens.push(Ok(None));
                    break;
                }
                Err(e) => {
                    self.tokens.push(Err(e));
                    break;
                }
            }
        }
        drop(c);
        self.next_inner()
    }

    fn next(&mut self, _db: &mut Connection) -> VtabResult<()> {
        self.next_inner()
    }

    fn eof(&self) -> bool {
        self.current.is_none()
    }

    /// `fts3tokColumnMethod`
    fn column(
        &mut self,
        _db: &mut Connection,
        ctx: &mut FuncContext<'_>,
        i: i32,
    ) -> VtabResult<()> {
        let (tok, start, end, pos) = self.current.clone().unwrap_or_default();
        match i {
            0 => {
                let z = &self.input[..self
                    .input
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(self.input.len())];
                ctx.result_text(z);
            }
            1 => ctx.result_text(&tok),
            2 => ctx.result_int(i64::from(start)),
            3 => ctx.result_int(i64::from(end)),
            _ => ctx.result_int(i64::from(pos)),
        }
        Ok(())
    }

    fn rowid(&mut self, _db: &mut Connection) -> VtabResult<i64> {
        Ok(i64::from(self.rowid))
    }
}

/// `sqlite3Fts3InitTok`
pub(crate) fn init(db: &mut Connection, g: &Arc<Fts3Global>) -> Result<(), ErrorCode> {
    match db.create_module(
        "fts3tokenize",
        Some(Arc::new(TokModule { global: g.clone() })),
    ) {
        ErrorCode::OK => Ok(()),
        rc => Err(rc),
    }
}
