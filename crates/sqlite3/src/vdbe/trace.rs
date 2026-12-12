//! Statement tracing.
//!
//! Port of `vdbetrace.c` (`sqlite3VdbeExpandSql`, behind
//! `sqlite3_expanded_sql` and the legacy trace hook) and of `main.c`'s
//! `sqlite3_trace_v2`, `sqlite3_trace` and `sqlite3_profile`.  The
//! callbacks get the event and, where C passes the statement, a
//! [`TraceStmt`] from which its SQL and expanded SQL can be had.

use super::mem::flags as mf;
use super::program::Vdbe;
use crate::connection::Connection;
use crate::parse::{get_token, Tk};
use crate::printf::{Arg, StrAccum};
use crate::utf::Encoding;

/// `SQLITE_TRACE_STMT`
pub const TRACE_STMT: u32 = 0x01;
/// `SQLITE_TRACE_PROFILE`
pub const TRACE_PROFILE: u32 = 0x02;
/// `SQLITE_TRACE_ROW`
pub const TRACE_ROW: u32 = 0x04;
/// `SQLITE_TRACE_CLOSE`
pub const TRACE_CLOSE: u32 = 0x08;
/// `SQLITE_TRACE_LEGACY`: `sqlite3_trace`'s callback is set.
pub const TRACE_LEGACY: u32 = 0x40;
/// `SQLITE_TRACE_XPROFILE`: `sqlite3_profile`'s callback is set.
pub const TRACE_XPROFILE: u32 = 0x80;
/// `SQLITE_TRACE_NONLEGACY_MASK`
const TRACE_NONLEGACY_MASK: u32 = 0x0f;

/// A statement as a trace callback sees it.
#[derive(Debug, Clone, Copy)]
pub struct TraceStmt<'a> {
    v: &'a Vdbe,
    nested: bool,
    limit_length: i32,
    enc: Encoding,
}

impl<'a> TraceStmt<'a> {
    pub(crate) fn new(v: &'a Vdbe, db: &Connection) -> TraceStmt<'a> {
        TraceStmt {
            v,
            nested: db.n_vdbe_exec > 1,
            limit_length: db.limit(crate::connection::limit::LENGTH),
            enc: db.enc,
        }
    }

    /// `sqlite3_sql`
    pub fn sql(&self) -> Option<&'a [u8]> {
        self.v.sql.as_deref()
    }

    /// `sqlite3_expanded_sql`: the SQL with each parameter replaced by its
    /// bound value.
    pub fn expanded_sql(&self) -> Option<Vec<u8>> {
        let sql = self.sql()?;
        Some(expand(
            self.v,
            sql,
            self.nested,
            self.limit_length,
            self.enc,
        ))
    }
}

/// What a `sqlite3_trace_v2` callback is told.
#[derive(Debug, Clone, Copy)]
pub enum TraceEvent<'a> {
    /// `SQLITE_TRACE_STMT`: a statement (or trigger) starts running; the
    /// text is the statement's SQL, or a `-- ` comment such as
    /// `-- TRIGGER name`.
    Stmt(TraceStmt<'a>, &'a [u8]),
    /// `SQLITE_TRACE_PROFILE`: a statement finished, after so many
    /// nanoseconds.
    Profile(TraceStmt<'a>, i64),
    /// `SQLITE_TRACE_ROW`: a statement produced a row.
    Row(TraceStmt<'a>),
    /// `SQLITE_TRACE_CLOSE`: the connection is closing.
    Close,
}

/// `sqlite3_trace_v2`'s callback.
pub type TraceFn = dyn FnMut(TraceEvent<'_>) + Send;
/// `sqlite3_trace`'s callback: the expanded SQL of each statement run.
pub type LegacyTraceFn = dyn FnMut(&[u8]) + Send;
/// `sqlite3_profile`'s callback: a statement's SQL and nanoseconds.
pub type ProfileFn = dyn FnMut(&[u8], i64) + Send;

/// The connection's trace callback (`db->trace`, a union in C).
pub enum TraceCb {
    /// `xV2`
    V2(Box<TraceFn>),
    /// `xLegacy`
    Legacy(Box<LegacyTraceFn>),
}

impl std::fmt::Debug for TraceCb {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            TraceCb::V2(_) => "TraceCb::V2",
            TraceCb::Legacy(_) => "TraceCb::Legacy",
        })
    }
}

/// `findNextHostParameter`: the bytes before the next parameter, and the
/// parameter's length (0 if there is none).
fn find_next_host_parameter(z: &[u8]) -> (usize, usize) {
    let mut total = 0;
    let mut rest = z;
    while rest.first().is_some_and(|&c| c != 0) {
        let (n, tk) = get_token(rest);
        if n == 0 {
            break;
        }
        if tk == Tk::Variable {
            return (total, n);
        }
        total += n;
        rest = &rest[n..];
    }
    (total, 0)
}

/// `sqlite3VdbeExpandSql`
fn expand(v: &Vdbe, raw: &[u8], nested: bool, limit_length: i32, enc: Encoding) -> Vec<u8> {
    let raw = &raw[..raw.iter().position(|&c| c == 0).unwrap_or(raw.len())];
    let mut out = StrAccum::new(i64::from(limit_length));
    if nested {
        let mut z = raw;
        while !z.is_empty() {
            let n = z
                .iter()
                .position(|&c| c == b'\n')
                .map_or(z.len(), |i| i + 1);
            out.append(b"-- ");
            out.append(&z[..n]);
            z = &z[n..];
        }
    } else if v.vars.is_empty() {
        out.append(raw);
    } else {
        let mut z = raw;
        let mut next_index = 1;
        while !z.is_empty() {
            let (n, n_token) = find_next_host_parameter(z);
            out.append(&z[..n]);
            z = &z[n..];
            if n_token == 0 {
                break;
            }
            let tok = &z[..n_token];
            let idx = if tok[0] == b'?' {
                if n_token > 1 {
                    let d = tok[1..].iter().take_while(|c| c.is_ascii_digit()).count();
                    crate::util::num::get_int32(&tok[1..1 + d]).unwrap_or(0)
                } else {
                    next_index
                }
            } else {
                v.var_names
                    .iter()
                    .find(|(_, name)| name.as_slice() == tok)
                    .map_or(0, |(i, _)| *i)
            };
            z = &z[n_token..];
            next_index = next_index.max(idx + 1);
            let Some(var) = usize::try_from(idx - 1).ok().and_then(|i| v.vars.get(i)) else {
                continue;
            };
            if var.flags & mf::NULL != 0 {
                out.append(b"NULL");
            } else if var.flags & (mf::INT | mf::INT_REAL) != 0 {
                out.appendf(b"%lld", &[Arg::Int(var.i)]);
            } else if var.flags & mf::REAL != 0 {
                out.appendf(b"%!.15g", &[Arg::Double(var.r)]);
            } else if var.flags & mf::STR != 0 {
                let text = if enc == Encoding::Utf8 {
                    var.z.clone()
                } else {
                    let mut c = var.clone();
                    c.value_text(Encoding::Utf8)
                        .map(<[u8]>::to_vec)
                        .unwrap_or_default()
                };
                out.appendf(
                    b"'%.*q'",
                    &[Arg::Int(text.len() as i64), Arg::Str(Some(&text))],
                );
            } else if var.flags & mf::ZERO != 0 {
                out.appendf(b"zeroblob(%d)", &[Arg::Int(i64::from(var.n_zero))]);
            } else {
                out.append(b"x'");
                for b in &var.z {
                    out.appendf(b"%02x", &[Arg::Int(i64::from(*b))]);
                }
                out.append(b"'");
            }
        }
    }
    if out.error().is_some() {
        out.reset();
    }
    out.finish().unwrap_or_default()
}

impl Connection {
    /// `sqlite3_trace_v2`: call `f` for the events in `mask`
    /// (`SQLITE_TRACE_*`); a mask of 0 or no callback turns tracing off.
    pub fn trace_v2(&mut self, mask: u32, f: Option<Box<TraceFn>>) {
        let f = if mask == 0 { None } else { f };
        self.m_trace = if f.is_none() { 0 } else { mask };
        self.trace_cb = f.map(TraceCb::V2);
    }

    /// `sqlite3_trace` (deprecated): call `f` with the expanded SQL of each
    /// statement that starts running.
    pub fn trace(&mut self, f: Option<Box<LegacyTraceFn>>) {
        self.m_trace = if f.is_some() { TRACE_LEGACY } else { 0 };
        self.trace_cb = f.map(TraceCb::Legacy);
    }

    /// `sqlite3_profile` (deprecated): call `f` with each finished
    /// statement's SQL and its running time in nanoseconds.
    pub fn profile(&mut self, f: Option<Box<ProfileFn>>) {
        self.profile_cb = f.map(crate::hooks::Hook);
        self.m_trace &= TRACE_NONLEGACY_MASK;
        if self.profile_cb.is_some() {
            self.m_trace |= TRACE_XPROFILE;
        }
    }

    /// The `SQLITE_TRACE_STMT` (or legacy) event of `OP_Init` and
    /// `OP_Trace` for `v`, whose text is `z`.
    pub(crate) fn trace_stmt(&mut self, v: &Vdbe, z: &[u8]) {
        let st = TraceStmt::new(v, self);
        if self.m_trace & TRACE_LEGACY != 0 {
            let x = expand(v, z, st.nested, st.limit_length, st.enc);
            if let Some(TraceCb::Legacy(f)) = self.trace_cb.as_mut() {
                f(&x);
            }
        } else if let Some(TraceCb::V2(f)) = self.trace_cb.as_mut() {
            if st.nested {
                let mut c = b"-- ".to_vec();
                c.extend_from_slice(z);
                f(TraceEvent::Stmt(st, &c));
            } else {
                f(TraceEvent::Stmt(st, z));
            }
        }
    }

    /// The `SQLITE_TRACE_ROW` event of `OP_ResultRow`.
    pub(crate) fn trace_row(&mut self, v: &Vdbe) {
        let st = TraceStmt::new(v, self);
        if let Some(TraceCb::V2(f)) = self.trace_cb.as_mut() {
            f(TraceEvent::Row(st));
        }
    }

    /// The `SQLITE_TRACE_CLOSE` event.
    pub(crate) fn trace_close(&mut self) {
        if self.m_trace & TRACE_CLOSE != 0 {
            if let Some(TraceCb::V2(f)) = self.trace_cb.as_mut() {
                f(TraceEvent::Close);
            }
        }
    }

    /// `invokeProfileCallback`: `v` finished after `nanos`.
    pub(crate) fn trace_profile(&mut self, v: &Vdbe, nanos: i64) {
        if let Some(f) = self.profile_cb.as_mut() {
            (f.0)(v.sql.as_deref().unwrap_or_default(), nanos);
        }
        if self.m_trace & TRACE_PROFILE != 0 {
            let st = TraceStmt::new(v, self);
            if let Some(TraceCb::V2(f)) = self.trace_cb.as_mut() {
                f(TraceEvent::Profile(st, nanos));
            }
        }
    }
}
