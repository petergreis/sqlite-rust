//! Building window trees: the constructors of `window.c` that the grammar
//! actions call.

use crate::util::bstr::bstr;
use crate::util::strings::str_icmp;

use super::ast::*;
use super::expr::{expr_alloc, is_constant, PExpr};
use super::parse::Parse;
use super::tk;

/// `SQLITE_WindowFunc`: the optimization flag that, when disabled, makes
/// every window frame `EXCLUDE NO OTHERS`.
pub const OPT_WINDOW_FUNC: u32 = 0x0000_0002;

/// `sqlite3WindowOffsetExpr`: a frame offset must be constant; anything
/// else becomes NULL (and fails later, when the window is coded).
fn offset_expr(p: &mut Parse, e: PExpr) -> PExpr {
    let mut e = e?;
    if !is_constant(None, &mut e) {
        if p.in_rename_object() {
            super::rename::expr_unmap(p, Some(&mut e));
        }
        return Some(expr_alloc(tk::NULL, None, false));
    }
    Some(e)
}

/// `sqlite3WindowAlloc`: a window frame (`e_type` 0 for the default,
/// `RANGE BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW`).
#[allow(clippy::too_many_arguments)]
pub fn window_alloc(
    p: &mut Parse,
    e_type: u8,
    e_start: u8,
    start: PExpr,
    e_end: u8,
    end: PExpr,
    e_exclude: u8,
) -> Option<Box<Window>> {
    let implicit = e_type == 0;
    let e_type = if implicit { tk::RANGE } else { e_type };
    if (e_start == tk::CURRENT && e_end == tk::PRECEDING)
        || (e_start == tk::FOLLOWING && (e_end == tk::PRECEDING || e_end == tk::CURRENT))
    {
        p.error_msg("unsupported frame specification");
        return None;
    }
    let e_exclude = if e_exclude == 0 && p.db.db_opt_flags & OPT_WINDOW_FUNC != 0 {
        tk::NO
    } else {
        e_exclude
    };
    let end = offset_expr(p, end);
    let start = offset_expr(p, start);
    Some(Box::new(Window {
        e_frm_type: e_type,
        e_start,
        e_end,
        e_exclude,
        b_implicit_frame: implicit,
        start,
        end,
        ..Default::default()
    }))
}

/// `sqlite3WindowAssemble`: add PARTITION BY, ORDER BY and the base window
/// name to a frame.
pub fn window_assemble(
    p: &Parse,
    win: Option<Box<Window>>,
    partition: Option<Box<ExprList>>,
    order_by: Option<Box<ExprList>>,
    base: Option<&Token>,
) -> Option<Box<Window>> {
    let mut w = win?;
    w.partition = partition;
    w.order_by = order_by;
    if let Some(b) = base {
        w.z_base = p.token_str(b);
    }
    Some(w)
}

/// `windowFind`: the window definition named `name` in `list`.
fn window_find<'w>(p: &mut Parse, list: Option<&'w Window>, name: &[u8]) -> Option<&'w Window> {
    let mut w = list;
    while let Some(x) = w {
        if x.z_name.as_deref().is_some_and(|n| str_icmp(n, name) == 0) {
            return Some(x);
        }
        w = x.next_win.as_deref();
    }
    p.error_msg(format!("no such window: {}", bstr(name)));
    None
}

/// `sqlite3WindowChain`: a window based on another (`OVER (w ORDER BY x)`)
/// takes its PARTITION BY and ORDER BY from the definitions in `list`.
pub fn window_chain(p: &mut Parse, win: &mut Window, list: Option<&Window>) {
    let Some(base) = win.z_base.clone() else {
        return;
    };
    let Some(exist) = window_find(p, list, &base) else {
        return;
    };
    let err = if win.partition.is_some() {
        Some("PARTITION clause")
    } else if exist.order_by.is_some() && win.order_by.is_some() {
        Some("ORDER BY clause")
    } else if !exist.b_implicit_frame {
        Some("frame specification")
    } else {
        None
    };
    match err {
        Some(e) => p.error_msg(format!("cannot override {e} of window: {}", bstr(&base))),
        None => {
            win.partition = exist.partition.clone();
            if exist.order_by.is_some() {
                win.order_by = exist.order_by.clone();
            }
            win.z_base = None;
        }
    }
}

/// `sqlite3WindowAttach`: make `e` a window function.
pub fn window_attach(p: &mut Parse, e: Option<&mut Expr>, win: Option<Box<Window>>) {
    let (Some(e), Some(win)) = (e, win) else {
        return;
    };
    let distinct = e.has(ep::DISTINCT) && win.e_frm_type != tk::FILTER;
    e.y = ExprY::Win(win);
    e.flags |= ep::WIN_FUNC | ep::FULL_SIZE;
    if distinct {
        p.error_msg("DISTINCT is not supported for window functions");
    }
}
