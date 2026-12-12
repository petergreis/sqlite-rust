//! Collating sequences and application-defined functions on a connection.
//!
//! Port of the collation half of `callback.c` (`sqlite3FindCollSeq`,
//! `sqlite3GetCollSeq`, `synthCollSeq`, `callCollNeeded`) and of
//! `main.c`'s `createCollation`, `sqlite3_create_collation_v2`,
//! `sqlite3_collation_needed` and `sqlite3CreateFunc`
//! (`sqlite3_create_function_v2`, `sqlite3_create_window_function`).
//!
//! C keeps, for each collation name, three `CollSeq` slots, one per text
//! encoding.  A slot without a comparison function is a placeholder (made
//! while a schema names a collation nobody registered yet); one copied
//! from another encoding's slot (`synthCollSeq`) keeps that encoding, and
//! its text is converted before each comparison.

use std::sync::Arc;

use crate::connection::{Connection, UserFunc};
use crate::error::ErrorCode;
use crate::utf::Encoding;
use crate::util::strings::str_icmp;
use crate::vdbe::func::FuncImpl;
use crate::vdbe::mem::CollSeq;
use crate::vdbe::program::FuncDef;

/// One collation name's three slots (`db->aCollSeq`'s `CollSeq[3]`),
/// indexed by encoding - 1.
#[derive(Debug, Clone, Default)]
pub struct CollEntry {
    /// `zName` as first registered.
    pub name: Vec<u8>,
    /// The UTF-8, UTF-16LE and UTF-16BE versions.
    pub slots: [Option<Arc<CollSeq>>; 3],
}

/// `sqlite3_collation_needed`'s callback: called with the connection, its
/// text encoding and the name of a collation it lacks, so that it may
/// register one.
pub type CollNeededFn = dyn Fn(&mut Connection, Encoding, &[u8]) + Send + Sync;

/// The connection's [`CollNeededFn`].
#[derive(Clone)]
pub struct CollNeeded(pub Arc<CollNeededFn>);

impl std::fmt::Debug for CollNeeded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CollNeeded")
    }
}

/// `SQLITE_UTF16`: UTF-16 in the machine's byte order.
pub const UTF16: u32 = 4;
/// `SQLITE_ANY`: a function registered for all three encodings.
pub const ANY: u32 = 5;
/// `SQLITE_UTF16_ALIGNED`
pub const UTF16_ALIGNED: u32 = 8;
/// `SQLITE_DETERMINISTIC`
pub const DETERMINISTIC: u32 = 0x0000_0800;
/// `SQLITE_DIRECTONLY`
pub const DIRECTONLY: u32 = 0x0008_0000;
/// `SQLITE_SUBTYPE`
pub const SUBTYPE: u32 = 0x0010_0000;
/// `SQLITE_INNOCUOUS`
pub const INNOCUOUS: u32 = 0x0020_0000;
/// `SQLITE_RESULT_SUBTYPE`
pub const RESULT_SUBTYPE: u32 = 0x0100_0000;
/// `SQLITE_SELFORDER1`
pub const SELFORDER1: u32 = 0x0200_0000;
/// `SQLITE_MAX_FUNCTION_ARG`
pub const MAX_FUNCTION_ARG: i32 = 1000;

fn enc_of(e: u8) -> Encoding {
    match e {
        2 => Encoding::Utf16le,
        3 => Encoding::Utf16be,
        _ => Encoding::Utf8,
    }
}

/// The built-in collations every connection starts with, registered as
/// `openDatabase` does (so the name hash holds them in C's order).
pub fn register_builtin_collations(db: &mut Connection) {
    for e in [Encoding::Utf8, Encoding::Utf16be, Encoding::Utf16le] {
        db.colls_put(b"BINARY", e, Arc::new(CollSeq::binary(e)));
    }
    db.colls_put(b"NOCASE", Encoding::Utf8, Arc::new(CollSeq::nocase()));
    db.colls_put(b"RTRIM", Encoding::Utf8, Arc::new(CollSeq::rtrim()));
}

impl Connection {
    fn colls_put(&mut self, name: &[u8], enc: Encoding, c: Arc<CollSeq>) {
        let e = self.colls_entry(name);
        e.slots[enc as usize - 1] = Some(c);
    }

    /// `findCollSeqEntry` with `create`: the entry for `name`, made if
    /// need be.
    fn colls_entry(&mut self, name: &[u8]) -> &mut CollEntry {
        if self.colls.find(name).is_none() {
            self.colls.insert(
                name,
                CollEntry {
                    name: name.to_vec(),
                    slots: Default::default(),
                },
            );
        }
        self.colls.find_mut(name).expect("just inserted")
    }

    /// `sqlite3FindCollSeq` (without creating): the collation `name` in
    /// `enc`, if registered (or synthesized) for that encoding.
    pub fn find_coll_seq(&self, enc: Encoding, name: &[u8]) -> Option<Arc<CollSeq>> {
        self.colls.find(name)?.slots[enc as usize - 1].clone()
    }

    /// `sqlite3FindCollSeq` with `create`: make sure an entry for `name`
    /// exists (a placeholder while a schema is read).
    pub fn declare_coll_seq(&mut self, name: &[u8]) {
        self.colls_entry(name);
    }

    /// `sqlite3GetCollSeq` without the error: the collation `name` for
    /// text in `enc`, asking the `collation_needed` callback for it and
    /// borrowing another encoding's version (`synthCollSeq`) if need be.
    pub fn get_coll_seq(&mut self, enc: Encoding, name: &[u8]) -> Option<Arc<CollSeq>> {
        if let Some(c) = self.find_coll_seq(enc, name) {
            return Some(c);
        }
        // callCollNeeded
        if let Some(cb) = self.coll_needed.clone() {
            let e = self.enc;
            (cb.0)(self, e, name);
            if let Some(c) = self.find_coll_seq(enc, name) {
                return Some(c);
            }
        }
        // synthCollSeq (only for a name the hash knows: C's
        // sqlite3FindCollSeq without create gives no slot otherwise).
        self.colls.find(name)?;
        for e in [Encoding::Utf16be, Encoding::Utf16le, Encoding::Utf8] {
            if let Some(c) = self.find_coll_seq(e, name) {
                self.colls_put(name, enc, c.clone());
                return Some(c);
            }
        }
        None
    }

    /// The names of the collations, in the order of the name hash
    /// (`PRAGMA collation_list`).
    pub fn collation_names(&self) -> Vec<Vec<u8>> {
        self.colls.iter().map(|(_, e)| e.name.clone()).collect()
    }

    /// `sqlite3_create_collation_v2`: register (or, with `cmp` `None`,
    /// remove) the collation `name` for text in `enc` (`SQLITE_UTF8`,
    /// `SQLITE_UTF16LE`, `SQLITE_UTF16BE`, `SQLITE_UTF16` or
    /// `SQLITE_UTF16_ALIGNED`, possibly or-ed with the latter).  The
    /// function's resources are released when it is replaced or the
    /// connection closes.
    pub fn create_collation(
        &mut self,
        name: &str,
        enc: u32,
        cmp: Option<crate::vdbe::mem::CollFn>,
    ) -> Result<(), ErrorCode> {
        let rc = self.create_collation_inner(name.as_bytes(), enc, cmp);
        match rc {
            Ok(()) => {
                self.error(ErrorCode::OK);
                Ok(())
            }
            Err(rc) => Err(self.api_exit(rc)),
        }
    }

    /// `createCollation`
    fn create_collation_inner(
        &mut self,
        name: &[u8],
        enc: u32,
        cmp: Option<crate::vdbe::mem::CollFn>,
    ) -> Result<(), ErrorCode> {
        let mut enc2 = enc;
        if enc2 == UTF16 || enc2 == UTF16_ALIGNED {
            enc2 = Encoding::UTF16_NATIVE as u32;
        }
        if !(1..=3).contains(&enc2) {
            return Err(ErrorCode::MISUSE);
        }
        let e = enc_of(enc2 as u8);
        if let Some(old) = self.find_coll_seq(e, name) {
            if self.n_vdbe_active > 0 {
                self.error_with_msg(
                    ErrorCode::BUSY,
                    "unable to delete/modify collation sequence due to active statements",
                );
                return Err(ErrorCode::BUSY);
            }
            self.expire_prepared_statements(0);
            // Copies synthesized from it, and itself, go.
            if old.enc == e {
                if let Some(ent) = self.colls.find_mut(name) {
                    for s in &mut ent.slots {
                        if s.as_ref().is_some_and(|c| c.enc == old.enc) {
                            *s = None;
                        }
                    }
                }
            }
        }
        let display = {
            let ent = self.colls_entry(name);
            String::from_utf8_lossy(&ent.name).into_owned()
        };
        let slot = cmp.map(|f| {
            Arc::new(CollSeq {
                name: display,
                enc: e,
                cmp: f,
                is_binary: false,
            })
        });
        self.colls_entry(name).slots[e as usize - 1] = slot;
        Ok(())
    }

    /// `sqlite3_collation_needed`: the callback asked for a collation the
    /// connection lacks (`None` to remove it).
    pub fn collation_needed(&mut self, cb: Option<Arc<CollNeededFn>>) {
        self.coll_needed = cb.map(CollNeeded);
    }

    /// `sqlite3_create_function_v2` / `sqlite3_create_window_function`:
    /// register `name` with `n_arg` arguments (-1 for any) for text in the
    /// encoding of `flags` (`SQLITE_UTF8`, ..., `SQLITE_ANY`), with the
    /// `SQLITE_DETERMINISTIC`, `SQLITE_DIRECTONLY`, `SQLITE_INNOCUOUS`,
    /// `SQLITE_SUBTYPE`, `SQLITE_RESULT_SUBTYPE` and `SQLITE_SELFORDER1`
    /// bits of `flags`.  `imp` is a scalar or aggregate implementation, or
    /// [`FuncImpl::None`] to delete the function; `window` says that an
    /// aggregate's `value` and `inverse` make it a window function.
    pub fn create_function(
        &mut self,
        name: &str,
        n_arg: i32,
        flags: u32,
        imp: FuncImpl,
        window: bool,
    ) -> Result<(), ErrorCode> {
        if matches!(imp, FuncImpl::Connection(_)) {
            return Err(self.api_exit(ErrorCode::MISUSE));
        }
        let rc = self.create_func(name, n_arg, flags, imp, window);
        match rc {
            Ok(()) => Ok(()),
            Err(rc) => Err(self.api_exit(rc)),
        }
    }

    /// A function of the library's own extensions that needs the
    /// connection ([`FuncImpl::Connection`]).
    pub fn create_connection_function(
        &mut self,
        name: &str,
        n_arg: i32,
        imp: FuncImpl,
    ) -> ErrorCode {
        self.create_connection_function_flags(name, n_arg, 1, imp)
    }

    /// [`Connection::create_connection_function`] with the flags of
    /// [`Connection::create_function`].
    pub fn create_connection_function_flags(
        &mut self,
        name: &str,
        n_arg: i32,
        flags: u32,
        imp: FuncImpl,
    ) -> ErrorCode {
        match self.create_func(name, n_arg, flags, imp, false) {
            Ok(()) => ErrorCode::OK,
            Err(rc) => self.api_exit(rc),
        }
    }

    /// `sqlite3RegisterLikeFunctions`: register `like()` with two and three
    /// arguments for this connection, case-sensitive or not (`PRAGMA
    /// case_sensitive_like`), marked `SQLITE_FUNC_LIKE` (and
    /// `SQLITE_FUNC_CASE`) for the LIKE optimization.
    pub fn register_like_functions(&mut self, case_sensitive: bool) {
        use super::expr::func::{CASE, ENCMASK, LIKE, UNSAFE};
        let flags = if case_sensitive { LIKE | CASE } else { LIKE };
        for n_arg in 2..=3 {
            let imp =
                FuncImpl::Scalar(Arc::new(super::func::like_func_with(false, case_sensitive)));
            if self.create_func("like", n_arg, 1, imp, false).is_err() {
                continue;
            }
            if let Some(u) = self.funcs.iter_mut().find(|u| {
                u.def.name == "like"
                    && i32::from(u.def.n_arg) == n_arg
                    && u.def.func_flags & ENCMASK == 1
            }) {
                let mut d = (*u.def).clone();
                d.func_flags = (d.func_flags | flags) & !UNSAFE;
                u.def = Arc::new(d);
            }
        }
    }

    /// `sqlite3CreateFunc`
    fn create_func(
        &mut self,
        name: &str,
        n_arg: i32,
        flags: u32,
        imp: FuncImpl,
        window: bool,
    ) -> Result<(), ErrorCode> {
        let deleting = matches!(imp, FuncImpl::None);
        if (window && !matches!(imp, FuncImpl::Aggregate(_)))
            || !(-1..=MAX_FUNCTION_ARG).contains(&n_arg)
            || name.len() > 255
        {
            return Err(ErrorCode::MISUSE);
        }
        let mut extra = flags
            & (DETERMINISTIC | DIRECTONLY | SUBTYPE | INNOCUOUS | RESULT_SUBTYPE | SELFORDER1);
        let mut enc = flags & (3 | ANY);
        extra ^= super::expr::func::UNSAFE;
        match enc {
            UTF16 => enc = Encoding::UTF16_NATIVE as u32,
            ANY => {
                let back = extra ^ super::expr::func::UNSAFE;
                self.create_func(name, n_arg, 1 | back, imp.clone(), window)?;
                self.create_func(name, n_arg, 2 | back, imp.clone(), window)?;
                enc = 3;
            }
            1..=3 => {}
            _ => enc = 1,
        }
        let existing = self.funcs.iter().position(|u| {
            str_icmp(u.def.name.as_bytes(), name.as_bytes()) == 0
                && i32::from(u.def.n_arg) == n_arg
                && u.def.func_flags & super::expr::func::ENCMASK == enc
        });
        match existing {
            Some(_) => {
                if self.n_vdbe_active > 0 {
                    self.error_with_msg(
                        ErrorCode::BUSY,
                        "unable to delete/modify user-function due to active statements",
                    );
                    return Err(ErrorCode::BUSY);
                }
                self.expire_prepared_statements(0);
            }
            None if deleting => return Ok(()),
            None => {}
        }
        let def = Arc::new(FuncDef {
            name: name.to_ascii_lowercase(),
            n_arg: n_arg as i16,
            func_flags: enc | extra,
            imp,
        });
        let uf = UserFunc {
            def,
            has_value: window,
        };
        match existing {
            Some(i) => self.funcs[i] = uf,
            // (C prepends to the name's chain: the newest is found first.)
            None => self.funcs.insert(0, uf),
        }
        Ok(())
    }
}
