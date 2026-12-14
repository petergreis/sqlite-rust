//! The grammar's actions (the rule actions of `parse.y`) and the parse
//! loop (`sqlite3RunParser`).
//!
//! Each reduction is matched by its rule number, which the tables in
//! [`crate::parse::tables`] (generated from C's `parse.c`) fix; the rule's
//! text is beside each arm, and `tests/golden_tree.rs` checks the numbers
//! against the tables.  Rules from 348 on have no action: their left-hand
//! side takes the value of the first symbol on the right, as Lemon's
//! does.
//!
//! The actions build the parse trees.  Those that would go on to generate
//! code (`sqlite3Select`, `sqlite3Insert`, the DDL of `build.c`,
//! transactions, PRAGMA, ...) are not ported yet: they print the trees
//! they would hand on to [`Parse::tree_trace`], when it is set, and drop
//! them.

use crate::connection::limit;
use crate::error::ErrorCode;
use crate::parse::lemon::{self, Actions, Driver, Entry, Parser};
use crate::parse::{TokenizeError, TokenizeOptions};
use crate::util::bstr::bstr;
use crate::util::ctype::is_digit;
use crate::util::num::get_int32;
use crate::util::strings::str_icmp;

use super::ast::*;
use super::build;
use super::expr::*;
use super::parse::Parse;
use super::schema::{idxtype, TriggerStep};
use super::select::*;
use super::tk;
use super::treeview::TreeView;
use super::trigger;
use super::window::*;

/// `TF_WithoutRowid`
const TF_WITHOUT_ROWID: i32 = 0x0000_0080;
/// `TF_NoVisibleRowid`
const TF_NO_VISIBLE_ROWID: i32 = 0x0000_0200;
/// `TF_Strict`
const TF_STRICT: i32 = 0x0001_0000;

/// The value of a grammar symbol (`YYMINORTYPE`).
#[derive(Debug, Default)]
pub enum Minor {
    /// No value (a symbol whose value is never used).
    #[default]
    None,
    /// `yy0`: a token.
    Tok(Token),
    /// `yy144`, `yy391`, `yy462`: an integer, flags or code.
    Int(i32),
    /// `yy168`: a position in the SQL text (`scanpt`).
    Ptr(usize),
    /// `yy454`
    Expr(PExpr),
    /// `yy14`
    List(Option<Box<ExprList>>),
    /// `yy555`
    Select(Option<Box<Select>>),
    /// `yy203`
    Src(Option<Box<SrcList>>),
    /// `yy132`
    Ids(Option<Box<IdList>>),
    /// `yy59`
    With(Option<Box<With>>),
    /// `yy67`
    Cte(Option<Box<Cte>>),
    /// `yy211`
    Win(Option<Box<Window>>),
    /// `yy269`
    OnUsing(OnOrUsing),
    /// `yy122`
    Upsert(Option<Box<Upsert>>),
    /// `yy286`: a trigger's event and its UPDATE OF columns.
    TrigEvent(i32, Option<Box<IdList>>),
    /// `yy383`: a foreign key action, and the bits it sets.
    RefArg(i32, i32),
    /// `yy509`: a frame bound and its offset.
    Frame(i32, PExpr),
    /// `yy427`: a trigger's program (`None` steps were not made: there
    /// was an error, or the schema is not being read).
    Steps(Vec<TriggerStep>),
    /// A trigger step, if one was made.
    Step(Option<TriggerStep>),
}

macro_rules! taker {
    ($name:ident, $variant:ident, $t:ty) => {
        fn $name(&mut self) -> $t {
            match std::mem::take(self) {
                Minor::$variant(x) => x,
                other => panic!(
                    concat!("grammar: not ", stringify!($variant), ": {:?}"),
                    other
                ),
            }
        }
    };
}

impl Minor {
    taker!(expr, Expr, PExpr);
    taker!(list, List, Option<Box<ExprList>>);
    taker!(select, Select, Option<Box<Select>>);
    taker!(src, Src, Option<Box<SrcList>>);
    taker!(ids, Ids, Option<Box<IdList>>);
    taker!(with, With, Option<Box<With>>);
    taker!(cte, Cte, Option<Box<Cte>>);
    taker!(win, Win, Option<Box<Window>>);
    taker!(on_using, OnUsing, OnOrUsing);
    taker!(upsert, Upsert, Option<Box<Upsert>>);
    taker!(steps, Steps, Vec<TriggerStep>);
    taker!(step, Step, Option<TriggerStep>);

    fn tok(&self) -> Token {
        match self {
            Minor::Tok(t) => *t,
            other => panic!("grammar: not a token: {other:?}"),
        }
    }

    fn int(&self) -> i32 {
        match self {
            Minor::Int(i) => *i,
            other => panic!("grammar: not an integer: {other:?}"),
        }
    }

    fn ptr(&self) -> usize {
        match self {
            Minor::Ptr(z) => *z,
            other => panic!("grammar: not a position: {other:?}"),
        }
    }

    fn frame(&mut self) -> (i32, PExpr) {
        match std::mem::take(self) {
            Minor::Frame(t, e) => (t, e),
            other => panic!("grammar: not a frame bound: {other:?}"),
        }
    }
}

/// The grammar's actions over a parse context.
#[derive(Debug)]
pub struct Grammar<'p, 'a> {
    /// The parse context (`%extra_context`).
    pub p: &'p mut Parse<'a>,
}

fn no_token() -> Token {
    Token { z: None, n: 0 }
}

/// The major code of entry `e`, as a `TK_*` code.
fn major(e: &Entry<Minor>) -> u8 {
    e.major as u8
}

impl<'p, 'a> Grammar<'p, 'a> {
    /// Whether the CREATE actions build their objects: while a schema is
    /// read, or when code is generated.
    fn builds(&self) -> bool {
        self.p.init_busy() || self.p.code_select || self.p.e_parse_mode != 0
    }

    /// `IN_RENAME_OBJECT && A`: map the name of the FROM item `s` made
    /// to the token `t`.
    fn map_src_name(&mut self, s: &Option<Box<SrcList>>, t: &Token) {
        if self.p.in_rename_object() {
            if let Some(s) = s {
                let k = crate::sql::rename::key_opt_name(&s.a[0].z_name);
                self.p.rename_token_map(k, t);
            }
        }
    }

    /// Print `f`'s trees under "#rule N", if tree tracing is on.
    fn dump(&mut self, rule: u16, f: impl FnOnce(&Parse, &mut TreeView)) {
        if self.p.tree_trace.is_none() {
            return;
        }
        let mut tv = TreeView::new();
        tv.raw(format!("#rule {rule}\n").as_bytes());
        f(self.p, &mut tv);
        let out = tv.into_bytes();
        if let Some(t) = &mut self.p.tree_trace {
            t.extend_from_slice(&out);
        }
    }

    /// The start of `sqlite3Select` for "cmd ::= select" (while
    /// [`Parse::resolve_trace`] is on): read the schemas, then expand and
    /// resolve the SELECT, and print it under "#resolve".
    fn resolve(&mut self, s: Option<&mut Select>) {
        let fixed = self.p.db.m_db_flags & crate::connection::DBFLAG_ENCODING_FIXED != 0;
        if !fixed && super::prepare::read_schema(self.p) != crate::error::ErrorCode::OK {
            return;
        }
        let Some(s) = s else { return };
        if self.p.n_err > 0 {
            return;
        }
        super::select_prep::select_prep(self.p, s, &mut Vec::new());
        if self.p.n_err > 0 {
            return;
        }
        let mut tv = TreeView::new();
        tv.set_tables(self.p.db);
        tv.raw(b"#resolve\n");
        tv.select(Some(s), false);
        let out = tv.into_bytes();
        if let Some(t) = &mut self.p.resolve_trace {
            t.extend_from_slice(&out);
        }
    }

    /// `parserSyntaxError`
    fn syntax_error_at(&mut self, t: &Token) {
        let text = bstr(self.p.text(t));
        self.p.error_msg(format!("near \"{text}\": syntax error"));
    }

    /// `disableLookaside`
    fn disable_lookaside(&mut self) {
        self.p.disable_lookaside += 1;
        self.p.is_create = true;
    }
}

fn th_expr(tv: &mut TreeView, e: Option<&Expr>) {
    match e {
        None => tv.raw(b"(null)\n"),
        Some(e) => tv.expr(Some(e), false),
    }
}

fn th_list(tv: &mut TreeView, l: Option<&ExprList>) {
    match l {
        None => tv.raw(b"(null)\n"),
        Some(l) => tv.expr_list(Some(l), false, ""),
    }
}

fn th_src(tv: &mut TreeView, s: Option<&SrcList>) {
    match s {
        None => tv.raw(b"(null)\n"),
        Some(s) => tv.show_src_list(Some(s)),
    }
}

fn th_ids(tv: &mut TreeView, l: Option<&IdList>) {
    match l {
        None => tv.raw(b"(null)\n"),
        Some(l) => tv.id_list(Some(l), false, ""),
    }
}

fn th_upsert(tv: &mut TreeView, u: Option<&Upsert>) {
    match u {
        None => tv.raw(b"(null)\n"),
        Some(u) => tv.upsert(Some(u), false),
    }
}

fn th_returning(p: &Parse, tv: &mut TreeView) {
    if p.b_returning {
        tv.raw(b"RETURNING\n");
        th_list(tv, p.returning.as_deref());
    }
}

/// The WITH clause in scope for an INSERT, UPDATE or DELETE (C's
/// `pParse->pWith`), and whether it has an outer one.
fn with_of<'x>(p: &'x Parse) -> Option<(&'x With, bool)> {
    p.with.last().map(|w| (w, p.with.len() > 1))
}

impl<'p, 'a> Actions for Grammar<'p, 'a> {
    type Minor = Minor;

    // (Rule numbers are listed one by one, with their rules beside them.)
    #[allow(clippy::manual_range_patterns)]
    fn reduce(&mut self, rule: u16, r: &mut [Entry<Minor>], la: &Minor) -> Minor {
        match rule {
            0 /* explain ::= EXPLAIN */ => {
                self.p.explain = 1;
                Minor::None
            }
            1 /* explain ::= EXPLAIN QUERY PLAN */ => {
                self.p.explain = 2;
                Minor::None
            }
            2 /* cmdx ::= cmd */ => {
                // sqlite3FinishCoding
                // (sqlite3FinishCoding makes the program if nothing has yet,
                // unless a schema is being read.)
                if self.p.code_select {
                    self.p.finish_coding();
                } else if self.p.n_err == 0 && self.p.nested == 0 {
                    self.p.done = true;
                }
                Minor::None
            }
            4 /* transtype ::= */ => Minor::Int(i32::from(tk::DEFERRED)),
            5 | 6 | 7 /* transtype ::= DEFERRED|IMMEDIATE|EXCLUSIVE */
            | 328 /* range_or_rows ::= RANGE|ROWS|GROUPS */ => Minor::Int(i32::from(major(&r[0]))),
            3 /* cmd ::= BEGIN transtype trans_opt */ => {
                if self.p.code_select {
                    super::trans::begin_transaction(self.p, r[1].minor.int() as u8);
                }
                Minor::None
            }
            8 | 9 /* cmd ::= COMMIT|END|ROLLBACK trans_opt */ => {
                if self.p.code_select {
                    super::trans::end_transaction(self.p, major(&r[0]));
                }
                Minor::None
            }
            10 /* cmd ::= SAVEPOINT nm */ => {
                if self.p.code_select {
                    let t = r[1].minor.tok();
                    super::trans::savepoint(self.p, super::trans::SAVEPOINT_BEGIN, &t);
                }
                Minor::None
            }
            11 /* cmd ::= RELEASE savepoint_opt nm */ => {
                if self.p.code_select {
                    let t = r[2].minor.tok();
                    super::trans::savepoint(self.p, super::trans::SAVEPOINT_RELEASE, &t);
                }
                Minor::None
            }
            12 /* cmd ::= ROLLBACK trans_opt TO savepoint_opt nm */ => {
                if self.p.code_select {
                    let t = r[4].minor.tok();
                    super::trans::savepoint(self.p, super::trans::SAVEPOINT_ROLLBACK, &t);
                }
                Minor::None
            }
            253 /* cmd ::= PRAGMA nm dbnm */
            | 254 /* cmd ::= PRAGMA nm dbnm EQ nmnum */
            | 255 /* cmd ::= PRAGMA nm dbnm LP nmnum RP */
            | 256 /* cmd ::= PRAGMA nm dbnm EQ minus_num */
            | 257 /* cmd ::= PRAGMA nm dbnm LP minus_num RP */ => {
                if self.p.code_select {
                    let (x, z) = (r[1].minor.tok(), r[2].minor.tok());
                    let y = (rule > 253).then(|| r[4].minor.tok());
                    super::pragma::pragma(self.p, &x, &z, y.as_ref(), rule >= 256);
                }
                Minor::None
            }
            293 /* cmd ::= alter_add carglist */ => {
                if self.p.code_select {
                    let mut y = r[0].minor.tok();
                    let last = self.p.s_last_token;
                    y.n = last.z.unwrap_or(0) - y.z.unwrap_or(0) + last.n;
                    super::alter::finish_add_column(self.p, &y);
                }
                Minor::None
            }
            295 /* cmd ::= ALTER TABLE fullname DROP kwcolumn_opt nm */ => {
                if let Some(s) = r[2].minor.src() {
                    if self.p.code_select {
                        super::alter::drop_column(self.p, &s, &r[5].minor.tok());
                    }
                }
                Minor::None
            }
            296 /* cmd ::= ALTER TABLE fullname RENAME kwcolumn_opt nm TO nm */ => {
                if let Some(s) = r[2].minor.src() {
                    if self.p.code_select {
                        let (y, z) = (r[5].minor.tok(), r[7].minor.tok());
                        super::alter::rename_column(self.p, &s, &y, &z);
                    }
                }
                Minor::None
            }
            297 /* cmd ::= ALTER TABLE fullname DROP CONSTRAINT nm */ => {
                if let Some(s) = r[2].minor.src() {
                    if self.p.code_select {
                        super::alter::drop_constraint(self.p, &s, Some(&r[5].minor.tok()), None);
                    }
                }
                Minor::None
            }
            298 /* cmd ::= ALTER TABLE fullname ALTER kwcolumn_opt nm DROP NOT NULL */ => {
                if let Some(s) = r[2].minor.src() {
                    if self.p.code_select {
                        super::alter::drop_constraint(self.p, &s, None, Some(&r[5].minor.tok()));
                    }
                }
                Minor::None
            }
            299 /* cmd ::= ALTER TABLE fullname ALTER kwcolumn_opt nm SET NOT NULL onconf */ => {
                if let Some(s) = r[2].minor.src() {
                    if self.p.code_select {
                        let (y, z) = (r[5].minor.tok(), r[7].minor.tok());
                        super::alter::set_not_null(self.p, &s, &y, &z);
                    }
                }
                Minor::None
            }
            302 /* cmd ::= create_vtab */ => {
                if self.builds() {
                    super::vtab::finish_parse(self.p, None);
                }
                Minor::None
            }
            303 /* cmd ::= create_vtab LP vtabarglist RP */ => {
                if self.builds() {
                    super::vtab::finish_parse(self.p, Some(&r[3].minor.tok()));
                }
                Minor::None
            }
            304 /* create_vtab ::= createkw VIRTUAL TABLE ifnotexists nm dbnm USING nm */ => {
                if self.builds() {
                    let e = r[3].minor.int() != 0;
                    let (x, y, z) = (r[4].minor.tok(), r[5].minor.tok(), r[7].minor.tok());
                    super::vtab::begin_parse(self.p, &x, &y, &z, e);
                }
                Minor::None
            }
            305 /* vtabarg ::= */ => {
                if self.builds() {
                    super::vtab::arg_init(self.p);
                }
                Minor::None
            }
            306 /* vtabargtoken ::= ANY */ | 308 /* lp ::= LP */ => {
                if self.builds() {
                    super::vtab::arg_extend(self.p, &r[0].minor.tok());
                }
                Minor::None
            }
            307 /* vtabargtoken ::= lp anylist RP */ => {
                if self.builds() {
                    super::vtab::arg_extend(self.p, &r[2].minor.tok());
                }
                Minor::None
            }
            13 /* create_table ::= createkw temp TABLE ifnotexists nm dbnm */ => {
                if self.builds() {
                    let (t, e) = (r[1].minor.int() != 0, r[3].minor.int() != 0);
                    build::start_table(self.p, &r[4].minor.tok(), &r[5].minor.tok(), t, false, false, e);
                }
                Minor::None
            }
            14 /* createkw ::= CREATE */ => {
                self.disable_lookaside();
                Minor::Tok(r[0].minor.tok())
            }
            19 /* create_table_args ::= LP columnlist conslist_opt RP table_option_set */ => {
                if self.builds() {
                    let (x, e, f) = (r[2].minor.tok(), r[3].minor.tok(), r[4].minor.int());
                    build::end_table(self.p, Some(x), Some(e), f as u32, None);
                }
                Minor::None
            }
            25 /* columnname ::= nm typetoken */ => {
                let a = r[0].minor.tok();
                if self.builds() {
                    build::add_column(self.p, a, r[1].minor.tok());
                }
                Minor::Tok(a)
            }
            32 | 67 /* ccons/tcons ::= CONSTRAINT nm */ => {
                if self.builds() {
                    self.p.constraint_name = r[1].minor.tok();
                }
                Minor::None
            }
            38 /* ccons ::= NOT NULL onconf */ => {
                if self.builds() {
                    build::add_not_null(self.p, r[2].minor.int() as u8);
                }
                Minor::None
            }
            39 /* ccons ::= PRIMARY KEY sortorder onconf autoinc */ => {
                if self.builds() {
                    let (z, rr, i) = (r[2].minor.int(), r[3].minor.int(), r[4].minor.int());
                    build::add_primary_key(self.p, None, rr as u8, i != 0, z);
                }
                Minor::None
            }
            40 /* ccons ::= UNIQUE onconf */ => {
                if self.builds() {
                    let rr = r[1].minor.int() as u8;
                    build::create_index(
                        self.p, None, None, None, None, rr, None, None, 0, false, idxtype::UNIQUE,
                    );
                }
                Minor::None
            }
            43 /* ccons ::= defer_subclause */ => {
                if self.builds() {
                    build::defer_foreign_key(self.p, r[0].minor.int());
                }
                Minor::None
            }
            44 /* ccons ::= COLLATE ID|STRING */ => {
                if self.builds() {
                    build::add_collate_type(self.p, &r[1].minor.tok());
                }
                Minor::None
            }
            66 /* tconscomma ::= COMMA */ => {
                if self.builds() {
                    self.p.constraint_name.n = 0;
                }
                Minor::None
            }
            260 /* cmd ::= createkw trigger_decl BEGIN trigger_cmd_list END */ => {
                let steps = r[3].minor.steps();
                if self.builds() {
                    let (a, z) = (r[1].minor.tok(), r[4].minor.tok());
                    let start = a.z.unwrap_or(0);
                    let all = Token::new(start, z.z.unwrap_or(0) + z.n - start);
                    trigger::finish_trigger(self.p, steps, all);
                } else {
                    self.p.new_trigger = None;
                }
                Minor::None
            }
            270 /* trigger_cmd_list ::= trigger_cmd_list trigger_cmd SEMI */ => {
                let mut l = r[0].minor.steps();
                l.extend(r[1].minor.step());
                Minor::Steps(l)
            }
            271 /* trigger_cmd_list ::= trigger_cmd SEMI */ => {
                Minor::Steps(r[0].minor.step().into_iter().collect())
            }
            15 | 18 | 47 | 62 | 72 | 81 | 100 | 246 /* empty flags */ => Minor::Int(0),
            16 /* ifnotexists ::= IF NOT EXISTS */ => Minor::Int(1),
            17 /* temp ::= TEMP */ => Minor::Int(i32::from(!self.p.init_busy())),
            20 /* create_table_args ::= AS select */ => {
                let mut s = r[1].minor.select();
                self.dump(rule, |_, tv| tv.select(s.as_deref(), false));
                if self.builds() {
                    build::end_table(self.p, None, None, 0, s.as_deref_mut());
                }
                Minor::None
            }
            21 /* table_option_set ::= */ => Minor::Int(0),
            22 /* table_option_set ::= table_option_set COMMA table_option */ => {
                Minor::Int(r[0].minor.int() | r[2].minor.int())
            }
            23 /* table_option ::= WITHOUT nm */ => {
                let t = r[1].minor.tok();
                if t.n == 5 && str_icmp(self.p.text(&t), b"rowid") == 0 {
                    Minor::Int(TF_WITHOUT_ROWID | TF_NO_VISIBLE_ROWID)
                } else {
                    self.unknown_table_option(&t);
                    Minor::Int(0)
                }
            }
            24 /* table_option ::= nm */ => {
                let t = r[0].minor.tok();
                if t.n == 6 && str_icmp(self.p.text(&t), b"strict") == 0 {
                    Minor::Int(TF_STRICT)
                } else {
                    self.unknown_table_option(&t);
                    Minor::Int(0)
                }
            }
            26 | 65 | 106 /* typetoken ::=, conslist_opt ::=, as ::= */ => Minor::Tok(no_token()),
            27 /* typetoken ::= typename LP signed RP */ => {
                Minor::Tok(span_to(r[0].minor.tok(), r[3].minor.tok()))
            }
            28 /* typetoken ::= typename LP signed COMMA signed RP */ => {
                Minor::Tok(span_to(r[0].minor.tok(), r[5].minor.tok()))
            }
            29 /* typename ::= typename ID|STRING */ => {
                Minor::Tok(span_to(r[0].minor.tok(), r[1].minor.tok()))
            }
            30 /* scanpt ::= */ => Minor::Ptr(la.tok().z.unwrap_or(0)),
            31 /* scantok ::= */ => Minor::Tok(la.tok()),
            33 /* ccons ::= DEFAULT scantok term */ => {
                let e = r[2].minor.expr();
                self.dump(rule, |_, tv| th_expr(tv, e.as_deref()));
                if self.builds() {
                    let a = r[1].minor.tok();
                    let z = a.z.unwrap_or(0);
                    build::add_default_value(self.p, e, z, z + a.n);
                }
                Minor::None
            }
            34 /* ccons ::= DEFAULT LP expr RP */ => {
                let e = r[2].minor.expr();
                self.dump(rule, |_, tv| th_expr(tv, e.as_deref()));
                if self.builds() {
                    let (a, z) = (r[1].minor.tok(), r[3].minor.tok());
                    build::add_default_value(self.p, e, a.z.unwrap_or(0) + 1, z.z.unwrap_or(0));
                }
                Minor::None
            }
            41 /* ccons ::= CHECK LP expr RP */ | 70 /* tcons ::= CHECK LP expr RP onconf */ => {
                let e = r[2].minor.expr();
                self.dump(rule, |_, tv| th_expr(tv, e.as_deref()));
                if self.builds() {
                    let (a, b) = (r[1].minor.tok(), r[3].minor.tok());
                    build::add_check_constraint(self.p, e, a.z.unwrap_or(0), b.z.unwrap_or(0));
                }
                Minor::None
            }
            35 /* ccons ::= DEFAULT PLUS scantok term */ => {
                let e = r[3].minor.expr();
                self.dump(rule, |_, tv| th_expr(tv, e.as_deref()));
                if self.builds() {
                    let (a, z) = (r[1].minor.tok(), r[2].minor.tok());
                    build::add_default_value(self.p, e, a.z.unwrap_or(0), z.z.unwrap_or(0) + z.n);
                }
                Minor::None
            }
            36 /* ccons ::= DEFAULT MINUS scantok term */ => {
                let e = r[3].minor.expr();
                let e = p_expr(self.p, tk::UMINUS, e, None);
                self.dump(rule, |_, tv| th_expr(tv, Some(&e)));
                if self.builds() {
                    let (a, z) = (r[1].minor.tok(), r[2].minor.tok());
                    build::add_default_value(self.p, Some(e), a.z.unwrap_or(0), z.z.unwrap_or(0) + z.n);
                }
                Minor::None
            }
            37 /* ccons ::= DEFAULT scantok ID|INDEXED */ => {
                let x = r[2].minor.tok();
                let mut e = token_expr(self.p, tk::STRING, &x);
                id_to_true_false(&mut e);
                self.dump(rule, |_, tv| th_expr(tv, Some(&e)));
                if self.builds() {
                    let z = x.z.unwrap_or(0);
                    build::add_default_value(self.p, Some(e), z, z + x.n);
                }
                Minor::None
            }
            42 /* ccons ::= REFERENCES nm eidlist_opt refargs */ => {
                let l = r[2].minor.list();
                self.dump(rule, |_, tv| th_list(tv, l.as_deref()));
                if self.builds() {
                    let (t, a) = (r[1].minor.tok(), r[3].minor.int());
                    build::create_foreign_key(self.p, None, &t, l, a);
                }
                Minor::None
            }
            45 /* generated ::= LP expr RP */ | 46 /* generated ::= LP expr RP ID */ => {
                let e = r[1].minor.expr();
                self.dump(rule, |_, tv| th_expr(tv, e.as_deref()));
                if self.builds() {
                    let ty = (rule == 46).then(|| r[3].minor.tok());
                    build::add_generated(self.p, e, ty.as_ref());
                }
                Minor::None
            }
            48 /* autoinc ::= AUTOINCR */ => Minor::Int(1),
            49 /* refargs ::= */ => Minor::Int(i32::from(oe::NONE) * 0x0101),
            50 /* refargs ::= refargs refarg */ => {
                let a = r[0].minor.int();
                match r[1].minor {
                    Minor::RefArg(value, mask) => Minor::Int((a & !mask) | value),
                    ref other => panic!("grammar: not a refarg: {other:?}"),
                }
            }
            51 /* refarg ::= MATCH nm */ | 52 /* refarg ::= ON INSERT refact */ => {
                Minor::RefArg(0, 0)
            }
            53 /* refarg ::= ON DELETE refact */ => Minor::RefArg(r[2].minor.int(), 0x0000ff),
            54 /* refarg ::= ON UPDATE refact */ => Minor::RefArg(r[2].minor.int() << 8, 0x00ff00),
            55 /* refact ::= SET NULL */ => Minor::Int(i32::from(oe::SET_NULL)),
            56 /* refact ::= SET DEFAULT */ => Minor::Int(i32::from(oe::SET_DFLT)),
            57 /* refact ::= CASCADE */ => Minor::Int(i32::from(oe::CASCADE)),
            58 /* refact ::= RESTRICT */ => Minor::Int(i32::from(oe::RESTRICT)),
            59 /* refact ::= NO ACTION */ => Minor::Int(i32::from(oe::NONE)),
            60 /* defer_subclause ::= NOT DEFERRABLE init_deferred_pred_opt */ => Minor::Int(0),
            61 /* defer_subclause ::= DEFERRABLE init_deferred_pred_opt */
            | 76 /* orconf ::= OR resolvetype */
            | 173 /* insert_cmd ::= INSERT orconf */ => Minor::Int(r[1].minor.int()),
            63 /* init_deferred_pred_opt ::= INITIALLY DEFERRED */
            | 80 /* ifexists ::= IF EXISTS */
            | 219 /* between_op ::= NOT BETWEEN */
            | 222 /* in_op ::= NOT IN */
            | 247 /* collate ::= COLLATE ID|STRING */ => Minor::Int(1),
            64 /* init_deferred_pred_opt ::= INITIALLY IMMEDIATE */ => Minor::Int(0),
            68 /* tcons ::= PRIMARY KEY LP sortlist autoinc RP onconf */ => {
                let l = r[3].minor.list();
                self.dump(rule, |_, tv| th_list(tv, l.as_deref()));
                if self.builds() {
                    let (i, rr) = (r[4].minor.int(), r[6].minor.int());
                    build::add_primary_key(self.p, l, rr as u8, i != 0, 0);
                }
                Minor::None
            }
            69 /* tcons ::= UNIQUE LP sortlist RP onconf */ => {
                let l = r[2].minor.list();
                self.dump(rule, |_, tv| th_list(tv, l.as_deref()));
                if self.builds() {
                    let rr = r[4].minor.int() as u8;
                    build::create_index(
                        self.p, None, None, None, l, rr, None, None, 0, false, idxtype::UNIQUE,
                    );
                }
                Minor::None
            }
            71 /* tcons ::= FOREIGN KEY LP eidlist RP REFERENCES nm eidlist_opt refargs
                  defer_subclause_opt */ => {
                let (a, b) = (r[3].minor.list(), r[7].minor.list());
                self.dump(rule, |_, tv| {
                    th_list(tv, a.as_deref());
                    th_list(tv, b.as_deref());
                });
                if self.builds() {
                    let (t, f, d) = (r[6].minor.tok(), r[8].minor.int(), r[9].minor.int());
                    build::create_foreign_key(self.p, a, &t, b, f);
                    build::defer_foreign_key(self.p, d);
                }
                Minor::None
            }
            73 | 75 /* onconf ::=, orconf ::= */ => Minor::Int(i32::from(oe::DEFAULT)),
            74 /* onconf ::= ON CONFLICT resolvetype */ => Minor::Int(r[2].minor.int()),
            77 /* resolvetype ::= IGNORE */ => Minor::Int(i32::from(oe::IGNORE)),
            78 /* resolvetype ::= REPLACE */ | 174 /* insert_cmd ::= REPLACE */ => {
                Minor::Int(i32::from(oe::REPLACE))
            }
            79 /* cmd ::= DROP TABLE ifexists fullname */
            | 83 /* cmd ::= DROP VIEW ifexists fullname */
            | 248 /* cmd ::= DROP INDEX ifexists fullname */
            | 283 /* cmd ::= DROP TRIGGER ifexists fullname */ => {
                let s = r[3].minor.src();
                self.dump(rule, |_, tv| th_src(tv, s.as_deref()));
                if self.p.code_select {
                    if let Some(s) = s {
                        let e = r[2].minor.int() != 0;
                        match rule {
                            79 | 83 => build::drop_table(self.p, &s, rule == 83, e),
                            248 => build::drop_index(self.p, &s, e),
                            _ => trigger::drop_trigger(self.p, &s, e),
                        }
                    }
                }
                Minor::None
            }
            82 /* cmd ::= createkw temp VIEW ifnotexists nm dbnm eidlist_opt AS select */ => {
                let (l, s) = (r[6].minor.list(), r[8].minor.select());
                self.dump(rule, |_, tv| {
                    th_list(tv, l.as_deref());
                    tv.select(s.as_deref(), false);
                });
                if self.builds() {
                    let (x, y, z) = (r[0].minor.tok(), r[4].minor.tok(), r[5].minor.tok());
                    let (t, e) = (r[1].minor.int() != 0, r[3].minor.int() != 0);
                    build::create_view(self.p, &x, &y, &z, l, s, t, e);
                }
                Minor::None
            }
            84 /* cmd ::= select */ => {
                let mut s = r[0].minor.select();
                self.dump(rule, |_, tv| tv.select(s.as_deref(), false));
                if self.p.resolve_trace.is_some() {
                    self.resolve(s.as_deref_mut());
                } else if self.p.code_select {
                    let fixed = self.p.db.m_db_flags & crate::connection::DBFLAG_ENCODING_FIXED != 0;
                    if fixed || super::prepare::read_schema(self.p) == crate::error::ErrorCode::OK {
                        if let Some(s) = s.as_deref_mut() {
                            let mut dest = super::selectcode::SelectDest::new(super::selectcode::srt::OUTPUT, 0);
                            super::selectcode::select_code(self.p, s, &mut dest);
                        }
                    }
                }
                Minor::None
            }
            85 /* select ::= WITH wqlist selectnowith */ => {
                let (w, s) = (r[1].minor.with(), r[2].minor.select());
                Minor::Select(attach_with_to_select(self.p, s, w))
            }
            86 /* select ::= WITH RECURSIVE wqlist selectnowith */ => {
                let (w, s) = (r[2].minor.with(), r[3].minor.select());
                Minor::Select(attach_with_to_select(self.p, s, w))
            }
            87 /* select ::= selectnowith */ => {
                let mut s = r[0].minor.select();
                if let Some(s) = &mut s {
                    double_link_select(self.p, s);
                }
                Minor::Select(s)
            }
            88 /* selectnowith ::= selectnowith multiselect_op oneselect */ => {
                let lhs = r[0].minor.select();
                let op = r[1].minor.int() as u8;
                let mut rhs = r[2].minor.select();
                if let Some(mut s) = rhs.take() {
                    if s.prior.is_some() {
                        double_link_select(self.p, &mut s);
                        let from = append_from_term(
                            self.p,
                            None,
                            None,
                            None,
                            &no_token(),
                            Some(s),
                            OnOrUsing::None,
                        );
                        rhs = Some(select_new(self.p, None, from, None, None, None, None, 0, None));
                    } else {
                        rhs = Some(s);
                    }
                }
                match rhs {
                    Some(mut s) => {
                        s.op = op;
                        let mut lhs = lhs;
                        if let Some(l) = &mut lhs {
                            l.sel_flags &= !sf::MULTI_VALUE;
                        }
                        s.prior = lhs;
                        s.sel_flags &= !sf::MULTI_VALUE;
                        if op != tk::ALL {
                            self.p.has_compound = true;
                        }
                        Minor::Select(Some(s))
                    }
                    None => Minor::Select(None),
                }
            }
            89 /* multiselect_op ::= UNION */ | 91 /* multiselect_op ::= EXCEPT|INTERSECT */ => {
                Minor::Int(i32::from(major(&r[0])))
            }
            90 /* multiselect_op ::= UNION ALL */ => Minor::Int(i32::from(tk::ALL)),
            92 /* oneselect ::= SELECT distinct selcollist from where_opt groupby_opt
                  having_opt orderby_opt limit_opt */ => {
                let distinct = r[1].minor.int() as u32;
                let s = select_new(
                    self.p,
                    r[2].minor.list(),
                    r[3].minor.src(),
                    r[4].minor.expr(),
                    r[5].minor.list(),
                    r[6].minor.expr(),
                    r[7].minor.list(),
                    distinct,
                    r[8].minor.expr(),
                );
                Minor::Select(Some(s))
            }
            93 /* oneselect ::= SELECT distinct selcollist from where_opt groupby_opt
                  having_opt window_clause orderby_opt limit_opt */ => {
                let distinct = r[1].minor.int() as u32;
                let mut s = select_new(
                    self.p,
                    r[2].minor.list(),
                    r[3].minor.src(),
                    r[4].minor.expr(),
                    r[5].minor.list(),
                    r[6].minor.expr(),
                    r[8].minor.list(),
                    distinct,
                    r[9].minor.expr(),
                );
                s.win_defn = r[7].minor.win();
                Minor::Select(Some(s))
            }
            94 /* values ::= VALUES LP nexprlist RP */ => {
                let l = r[2].minor.list();
                let s = select_new(self.p, l, None, None, None, None, None, sf::VALUES, None);
                Minor::Select(Some(s))
            }
            95 /* oneselect ::= mvalues */ => {
                let mut s = r[0].minor.select();
                if let Some(s) = &mut s {
                    multi_values_end(self.p, s);
                }
                Minor::Select(s)
            }
            96 /* mvalues ::= values COMMA LP nexprlist RP */
            | 97 /* mvalues ::= mvalues COMMA LP nexprlist RP */ => {
                let left = r[0].minor.select();
                let row = r[3].minor.list();
                Minor::Select(left.map(|l| multi_values(self.p, l, row)))
            }
            98 /* distinct ::= DISTINCT */ => Minor::Int(sf::DISTINCT as i32),
            99 /* distinct ::= ALL */ => Minor::Int(sf::ALL as i32),
            101 | 134 | 144 | 234 | 237 | 242 /* empty lists */ => Minor::List(None),
            102 /* selcollist ::= sclp scanpt expr scanpt as */ => {
                let mut l = list_append(r[0].minor.list(), r[2].minor.expr());
                let alias = r[4].minor.tok();
                if alias.n > 0 {
                    set_name(self.p, Some(&mut l), &alias, true);
                }
                set_span(self.p, Some(&mut l), r[1].minor.ptr(), r[3].minor.ptr());
                Minor::List(Some(l))
            }
            103 /* selcollist ::= sclp scanpt STAR */ => {
                let mut e = expr(tk::ASTERISK, None);
                e.w = r[2].minor.tok().z.unwrap_or(0) as i32;
                Minor::List(Some(list_append(r[0].minor.list(), Some(e))))
            }
            104 /* selcollist ::= sclp scanpt nm DOT STAR */ => {
                let mut right = p_expr(self.p, tk::ASTERISK, None, None);
                right.w = r[4].minor.tok().z.unwrap_or(0) as i32;
                let left = token_expr(self.p, tk::ID, &r[2].minor.tok());
                let dot = p_expr(self.p, tk::DOT, Some(left), Some(right));
                Minor::List(Some(list_append(r[0].minor.list(), Some(dot))))
            }
            105 /* as ::= AS nm */ | 117 /* dbnm ::= DOT nm */
            | 258 /* plus_num ::= PLUS INTEGER|FLOAT */
            | 259 /* minus_num ::= MINUS INTEGER|FLOAT */ => Minor::Tok(r[1].minor.tok()),
            107 | 110 /* from ::=, stl_prefix ::= */ => Minor::Src(None),
            108 /* from ::= FROM seltablist */ => {
                let mut s = r[1].minor.src();
                shift_join_type(s.as_deref_mut());
                Minor::Src(s)
            }
            109 /* stl_prefix ::= seltablist joinop */ => {
                let mut s = r[0].minor.src();
                let j = r[1].minor.int() as u8;
                if let Some(it) = s.as_mut().and_then(|s| s.a.last_mut()) {
                    it.fg.jointype = j;
                }
                Minor::Src(s)
            }
            111 /* seltablist ::= stl_prefix nm dbnm as on_using */ => {
                let (nm, db, alias) = (r[1].minor.tok(), r[2].minor.tok(), r[3].minor.tok());
                let s = append_from_term(
                    self.p,
                    r[0].minor.src(),
                    Some(&nm),
                    Some(&db),
                    &alias,
                    None,
                    r[4].minor.on_using(),
                );
                Minor::Src(s)
            }
            112 /* seltablist ::= stl_prefix nm dbnm as indexed_by on_using */ => {
                let (nm, db, alias) = (r[1].minor.tok(), r[2].minor.tok(), r[3].minor.tok());
                let mut s = append_from_term(
                    self.p,
                    r[0].minor.src(),
                    Some(&nm),
                    Some(&db),
                    &alias,
                    None,
                    r[5].minor.on_using(),
                );
                indexed_by(self.p, s.as_deref_mut(), &r[4].minor.tok());
                Minor::Src(s)
            }
            113 /* seltablist ::= stl_prefix nm dbnm LP exprlist RP as on_using */ => {
                let (nm, db, alias) = (r[1].minor.tok(), r[2].minor.tok(), r[6].minor.tok());
                let mut s = append_from_term(
                    self.p,
                    r[0].minor.src(),
                    Some(&nm),
                    Some(&db),
                    &alias,
                    None,
                    r[7].minor.on_using(),
                );
                func_args(s.as_deref_mut(), r[4].minor.list());
                Minor::Src(s)
            }
            114 /* seltablist ::= stl_prefix LP select RP as on_using */ => {
                let alias = r[4].minor.tok();
                let s = append_from_term(
                    self.p,
                    r[0].minor.src(),
                    None,
                    None,
                    &alias,
                    r[2].minor.select(),
                    r[5].minor.on_using(),
                );
                Minor::Src(s)
            }
            115 /* seltablist ::= stl_prefix LP seltablist RP as on_using */ => {
                let a = r[0].minor.src();
                let f = r[2].minor.src();
                let alias = r[4].minor.tok();
                let n = r[5].minor.on_using();
                Minor::Src(self.nested_from(a, f, &alias, n))
            }
            116 | 131 /* dbnm ::=, indexed_opt ::= */ => Minor::Tok(no_token()),
            118 /* fullname ::= nm */ | 120 /* xfullname ::= nm */ => {
                let t = r[0].minor.tok();
                let s = src_list_append(self.p, None, Some(&t), None);
                self.map_src_name(&s, &t);
                Minor::Src(s)
            }
            119 /* fullname ::= nm DOT nm */ | 121 /* xfullname ::= nm DOT nm */ => {
                let (a, b) = (r[0].minor.tok(), r[2].minor.tok());
                let s = src_list_append(self.p, None, Some(&a), Some(&b));
                self.map_src_name(&s, &b);
                Minor::Src(s)
            }
            122 /* xfullname ::= nm AS nm */ => {
                let (a, z) = (r[0].minor.tok(), r[2].minor.tok());
                let mut s = src_list_append(self.p, None, Some(&a), None);
                if self.p.in_rename_object() {
                    self.map_src_name(&s, &a);
                } else if let Some(s) = &mut s {
                    s.a[0].z_alias = name_from_token(self.p, Some(&z));
                }
                Minor::Src(s)
            }
            123 /* xfullname ::= nm DOT nm AS nm */ => {
                let (a, b, z) = (r[0].minor.tok(), r[2].minor.tok(), r[4].minor.tok());
                let mut s = src_list_append(self.p, None, Some(&a), Some(&b));
                if self.p.in_rename_object() {
                    self.map_src_name(&s, &b);
                } else if let Some(s) = &mut s {
                    s.a[0].z_alias = name_from_token(self.p, Some(&z));
                }
                Minor::Src(s)
            }
            124 /* joinop ::= COMMA|JOIN */ => Minor::Int(i32::from(jt::INNER)),
            125 /* joinop ::= JOIN_KW JOIN */ => {
                let a = r[0].minor.tok();
                Minor::Int(i32::from(join_type(self.p, &a, None, None)))
            }
            126 /* joinop ::= JOIN_KW nm JOIN */ => {
                let (a, b) = (r[0].minor.tok(), r[1].minor.tok());
                Minor::Int(i32::from(join_type(self.p, &a, Some(&b), None)))
            }
            127 /* joinop ::= JOIN_KW nm nm JOIN */ => {
                let (a, b, c) = (r[0].minor.tok(), r[1].minor.tok(), r[2].minor.tok());
                Minor::Int(i32::from(join_type(self.p, &a, Some(&b), Some(&c))))
            }
            128 /* on_using ::= ON expr */ => {
                Minor::OnUsing(r[1].minor.expr().map_or(OnOrUsing::None, OnOrUsing::On))
            }
            129 /* on_using ::= USING LP idlist RP */ => {
                Minor::OnUsing(r[2].minor.ids().map_or(OnOrUsing::None, OnOrUsing::Using))
            }
            130 /* on_using ::= */ => Minor::OnUsing(OnOrUsing::None),
            132 /* indexed_by ::= INDEXED BY nm */ => Minor::Tok(r[2].minor.tok()),
            133 /* indexed_by ::= NOT INDEXED */ => Minor::Tok(Token { z: None, n: 1 }),
            135 /* orderby_opt ::= ORDER BY sortlist */
            | 145 /* groupby_opt ::= GROUP BY nexprlist */ => Minor::List(r[2].minor.list()),
            136 /* sortlist ::= sortlist COMMA expr sortorder nulls */ => {
                let mut l = list_append(r[0].minor.list(), r[2].minor.expr());
                set_sort_order(Some(&mut l), r[3].minor.int(), r[4].minor.int());
                Minor::List(Some(l))
            }
            137 /* sortlist ::= expr sortorder nulls */ => {
                let mut l = list_append(None, r[0].minor.expr());
                set_sort_order(Some(&mut l), r[1].minor.int(), r[2].minor.int());
                Minor::List(Some(l))
            }
            138 /* sortorder ::= ASC */ => Minor::Int(so::ASC),
            139 /* sortorder ::= DESC */ => Minor::Int(so::DESC),
            140 | 143 /* sortorder ::=, nulls ::= */ => Minor::Int(so::UNDEFINED),
            141 /* nulls ::= NULLS FIRST */ => Minor::Int(so::ASC),
            142 /* nulls ::= NULLS LAST */ => Minor::Int(so::DESC),
            146 | 148 | 153 | 155 | 232 | 233 | 252 /* empty expressions */ => Minor::Expr(None),
            147 /* having_opt ::= HAVING expr */
            | 154 /* where_opt ::= WHERE expr */
            | 156 /* where_opt_ret ::= WHERE expr */
            | 231 /* case_else ::= ELSE expr */
            | 251 /* vinto ::= INTO expr */ => Minor::Expr(r[1].minor.expr()),
            149 /* limit_opt ::= LIMIT expr */ => {
                let e = r[1].minor.expr();
                Minor::Expr(Some(p_expr(self.p, tk::LIMIT, e, None)))
            }
            150 /* limit_opt ::= LIMIT expr OFFSET expr */ => {
                let (a, b) = (r[1].minor.expr(), r[3].minor.expr());
                Minor::Expr(Some(p_expr(self.p, tk::LIMIT, a, b)))
            }
            151 /* limit_opt ::= LIMIT expr COMMA expr */ => {
                let (a, b) = (r[1].minor.expr(), r[3].minor.expr());
                Minor::Expr(Some(p_expr(self.p, tk::LIMIT, b, a)))
            }
            152 /* cmd ::= with DELETE FROM xfullname indexed_opt where_opt_ret */ => {

                let mut s = r[3].minor.src();
                indexed_by(self.p, s.as_deref_mut(), &r[4].minor.tok());
                let w = r[5].minor.expr();
                self.dump(rule, |p, tv| {
                    tv.delete(with_of(p), s.as_deref(), w.as_deref());
                    th_returning(p, tv);
                });
                if self.p.code_select && self.p.resolve_trace.is_none() {
                    let fixed = self.p.db.m_db_flags & crate::connection::DBFLAG_ENCODING_FIXED != 0;
                    if fixed || super::prepare::read_schema(self.p) == crate::error::ErrorCode::OK {
                        super::delete::delete_from(self.p, s, w);
                    }
                }
                Minor::None
            }
            157 /* where_opt_ret ::= RETURNING selcollist */ => {
                add_returning(self.p, r[1].minor.list());
                Minor::Expr(None)
            }
            158 /* where_opt_ret ::= WHERE expr RETURNING selcollist */ => {
                add_returning(self.p, r[3].minor.list());
                Minor::Expr(r[1].minor.expr())
            }
            159 /* cmd ::= with UPDATE orconf xfullname indexed_opt SET setlist from
                   where_opt_ret */ => {
                let mut s = r[3].minor.src();
                indexed_by(self.p, s.as_deref_mut(), &r[4].minor.tok());
                let set = r[6].minor.list();
                check_length(self.p, set.as_deref(), "set list");
                if let Some(from) = r[7].minor.src() {
                    let from = if from.a.len() > 1 {
                        let sub = select_new(
                            self.p,
                            None,
                            Some(from),
                            None,
                            None,
                            None,
                            None,
                            sf::NESTED_FROM,
                            None,
                        );
                        append_from_term(self.p, None, None, None, &no_token(), Some(sub), OnOrUsing::None)
                    } else {
                        Some(from)
                    };
                    s = s.map(|s| append_list(self.p, s, from));
                }
                let w = r[8].minor.expr();
                let on_error = r[2].minor.int() as u8;
                self.dump(rule, |p, tv| {
                    tv.update(with_of(p), s.as_deref(), set.as_deref(), w.as_deref(), on_error);
                    th_returning(p, tv);
                });
                if self.p.code_select && self.p.resolve_trace.is_none() {
                    let fixed = self.p.db.m_db_flags & crate::connection::DBFLAG_ENCODING_FIXED != 0;
                    if fixed || super::prepare::read_schema(self.p) == crate::error::ErrorCode::OK {
                        super::update::update(self.p, s, set, w, on_error, None);
                    }
                }
                Minor::None
            }
            160 /* setlist ::= setlist COMMA nm EQ expr */ => {
                let mut l = list_append(r[0].minor.list(), r[4].minor.expr());
                set_name(self.p, Some(&mut l), &r[2].minor.tok(), true);
                Minor::List(Some(l))
            }
            161 /* setlist ::= setlist COMMA LP idlist RP EQ expr */ => {
                let (l, ids, e) = (r[0].minor.list(), r[3].minor.ids(), r[6].minor.expr());
                Minor::List(append_vector(self.p, l, ids, e))
            }
            162 /* setlist ::= nm EQ expr */ => {
                let mut l = list_append(None, r[2].minor.expr());
                set_name(self.p, Some(&mut l), &r[0].minor.tok(), true);
                Minor::List(Some(l))
            }
            163 /* setlist ::= LP idlist RP EQ expr */ => {
                let (ids, e) = (r[1].minor.ids(), r[4].minor.expr());
                Minor::List(append_vector(self.p, None, ids, e))
            }
            164 /* cmd ::= with insert_cmd INTO xfullname idlist_opt select upsert */ => {
                let on_error = r[1].minor.int() as u8;
                let (s, cols, sel, up) =
                    (r[3].minor.src(), r[4].minor.ids(), r[5].minor.select(), r[6].minor.upsert());
                self.dump(rule, |p, tv| {
                    tv.insert(
                        with_of(p),
                        s.as_deref(),
                        cols.as_deref(),
                        sel.as_deref(),
                        on_error,
                        up.as_deref(),
                    );
                    th_returning(p, tv);
                });
                if self.p.code_select && self.p.resolve_trace.is_none() {
                    let fixed = self.p.db.m_db_flags & crate::connection::DBFLAG_ENCODING_FIXED != 0;
                    if fixed || super::prepare::read_schema(self.p) == crate::error::ErrorCode::OK {
                        super::insert::insert(self.p, s, sel, cols, on_error, up);
                    }
                }
                Minor::None
            }
            165 /* cmd ::= with insert_cmd INTO xfullname idlist_opt DEFAULT VALUES
                   returning */ => {
                let on_error = r[1].minor.int() as u8;
                let (s, cols) = (r[3].minor.src(), r[4].minor.ids());
                self.dump(rule, |p, tv| {
                    tv.insert(with_of(p), s.as_deref(), cols.as_deref(), None, on_error, None);
                    th_returning(p, tv);
                });
                if self.p.code_select && self.p.resolve_trace.is_none() {
                    let fixed = self.p.db.m_db_flags & crate::connection::DBFLAG_ENCODING_FIXED != 0;
                    if fixed || super::prepare::read_schema(self.p) == crate::error::ErrorCode::OK {
                        super::insert::insert(self.p, s, None, cols, on_error, None);
                    }
                }
                Minor::None
            }
            166 /* upsert ::= */ => Minor::Upsert(None),
            167 /* upsert ::= RETURNING selcollist */ => {
                add_returning(self.p, r[1].minor.list());
                Minor::Upsert(None)
            }
            168 /* upsert ::= ON CONFLICT LP sortlist RP where_opt DO UPDATE SET setlist
                   where_opt upsert */ => Minor::Upsert(Some(upsert_new(
                r[3].minor.list(),
                r[5].minor.expr(),
                r[9].minor.list(),
                r[10].minor.expr(),
                r[11].minor.upsert(),
            ))),
            169 /* upsert ::= ON CONFLICT LP sortlist RP where_opt DO NOTHING upsert */ => {
                Minor::Upsert(Some(upsert_new(
                    r[3].minor.list(),
                    r[5].minor.expr(),
                    None,
                    None,
                    r[8].minor.upsert(),
                )))
            }
            170 /* upsert ::= ON CONFLICT DO NOTHING returning */ => {
                Minor::Upsert(Some(upsert_new(None, None, None, None, None)))
            }
            171 /* upsert ::= ON CONFLICT DO UPDATE SET setlist where_opt returning */ => {
                Minor::Upsert(Some(upsert_new(
                    None,
                    None,
                    r[5].minor.list(),
                    r[6].minor.expr(),
                    None,
                )))
            }
            172 /* returning ::= RETURNING selcollist */ => {
                add_returning(self.p, r[1].minor.list());
                Minor::None
            }
            175 /* idlist_opt ::= */ => Minor::Ids(None),
            176 /* idlist_opt ::= LP idlist RP */ => Minor::Ids(r[1].minor.ids()),
            177 /* idlist ::= idlist COMMA nm */ => {
                let l = r[0].minor.ids();
                Minor::Ids(Some(id_list_append(self.p, l, &r[2].minor.tok())))
            }
            178 /* idlist ::= nm */ => Minor::Ids(Some(id_list_append(self.p, None, &r[0].minor.tok()))),
            179 /* expr ::= LP expr RP */ => Minor::Expr(r[1].minor.expr()),
            180 /* expr ::= ID|INDEXED|JOIN_KW */ => {
                Minor::Expr(Some(token_expr(self.p, tk::ID, &r[0].minor.tok())))
            }
            181 /* expr ::= nm DOT nm */ => {
                let t1 = token_expr(self.p, tk::ID, &r[0].minor.tok());
                let t2 = token_expr(self.p, tk::ID, &r[2].minor.tok());
                Minor::Expr(Some(p_expr(self.p, tk::DOT, Some(t1), Some(t2))))
            }
            182 /* expr ::= nm DOT nm DOT nm */ => {
                let t1 = token_expr(self.p, tk::ID, &r[0].minor.tok());
                let t2 = token_expr(self.p, tk::ID, &r[2].minor.tok());
                let t3 = token_expr(self.p, tk::ID, &r[4].minor.tok());
                let t4 = p_expr(self.p, tk::DOT, Some(t2), Some(t3));
                if self.p.in_rename_object() {
                    self.p.rename_token_remap(0, crate::sql::rename::key_expr(&t1));
                }
                Minor::Expr(Some(p_expr(self.p, tk::DOT, Some(t1), Some(t4))))
            }
            183 /* term ::= NULL|FLOAT|BLOB */ | 184 /* term ::= STRING */
            | 347 /* term ::= QNUMBER */ => {
                let mut e = token_expr(self.p, major(&r[0]), &r[0].minor.tok());
                if rule == 347 {
                    dequote_number(self.p, &mut e);
                }
                Minor::Expr(Some(e))
            }
            185 /* term ::= INTEGER */ => {
                let t = r[0].minor.tok();
                let text = self.p.text(&t);
                let mut e = match get_int32(text) {
                    None => expr_alloc(tk::INTEGER, Some(text), false),
                    Some(v) => expr_int32(v),
                };
                e.w = t.z.unwrap_or(0) as i32;
                Minor::Expr(Some(e))
            }
            186 /* expr ::= VARIABLE */ => {
                let t = r[0].minor.tok();
                let z = self.p.text(&t).to_vec();
                if !(z.first() == Some(&b'#') && z.get(1).is_some_and(|&c| is_digit(c))) {
                    let mut e = token_expr(self.p, tk::VARIABLE, &t);
                    assign_var_number(self.p, &mut e, t.n);
                    Minor::Expr(Some(e))
                } else if self.p.nested == 0 {
                    self.syntax_error_at(&t);
                    Minor::Expr(None)
                } else {
                    let mut e = p_expr(self.p, tk::REGISTER, None, None);
                    e.i_table = get_int32(&z[1..]).unwrap_or(0);
                    Minor::Expr(Some(e))
                }
            }
            187 /* expr ::= expr COLLATE ID|STRING */ => {
                let e = r[0].minor.expr();
                let c = r[2].minor.tok();
                Minor::Expr(e.map(|e| add_collate_token(self.p, e, &c, true)))
            }
            188 /* expr ::= CAST LP expr AS typetoken RP */ => {
                let t = r[4].minor.tok();
                let mut e = expr_alloc(tk::CAST, Some(self.p.text(&t)), true);
                attach_subtrees(&mut e, r[2].minor.expr(), None);
                Minor::Expr(Some(e))
            }
            189 /* expr ::= ID|INDEXED|JOIN_KW LP distinct exprlist RP */ => {
                let d = r[2].minor.int() as u32;
                let e = expr_function(self.p, r[3].minor.list(), &r[0].minor.tok(), d);
                Minor::Expr(Some(e))
            }
            190 /* expr ::= ID|INDEXED|JOIN_KW LP distinct exprlist ORDER BY sortlist RP */ => {
                let d = r[2].minor.int() as u32;
                let mut e = expr_function(self.p, r[3].minor.list(), &r[0].minor.tok(), d);
                if let Some(ob) = r[6].minor.list() {
                    add_function_order_by(self.p, Some(&mut e), ob);
                }
                Minor::Expr(Some(e))
            }
            191 /* expr ::= ID|INDEXED|JOIN_KW LP STAR RP */ => {
                Minor::Expr(Some(expr_function(self.p, None, &r[0].minor.tok(), 0)))
            }
            192 /* expr ::= ID|INDEXED|JOIN_KW LP distinct exprlist RP filter_over */ => {
                let d = r[2].minor.int() as u32;
                let mut e = expr_function(self.p, r[3].minor.list(), &r[0].minor.tok(), d);
                window_attach(self.p, Some(&mut e), r[5].minor.win());
                Minor::Expr(Some(e))
            }
            193 /* expr ::= ID|INDEXED|JOIN_KW LP distinct exprlist ORDER BY sortlist RP
                   filter_over */ => {
                let d = r[2].minor.int() as u32;
                let mut e = expr_function(self.p, r[3].minor.list(), &r[0].minor.tok(), d);
                window_attach(self.p, Some(&mut e), r[8].minor.win());
                if let Some(ob) = r[6].minor.list() {
                    add_function_order_by(self.p, Some(&mut e), ob);
                }
                Minor::Expr(Some(e))
            }
            194 /* expr ::= ID|INDEXED|JOIN_KW LP STAR RP filter_over */ => {
                let mut e = expr_function(self.p, None, &r[0].minor.tok(), 0);
                window_attach(self.p, Some(&mut e), r[4].minor.win());
                Minor::Expr(Some(e))
            }
            195 /* term ::= CTIME_KW */ => {
                Minor::Expr(Some(expr_function(self.p, None, &r[0].minor.tok(), 0)))
            }
            196 /* expr ::= LP nexprlist COMMA expr RP */ => {
                let l = list_append(r[1].minor.list(), r[3].minor.expr());
                let mut e = p_expr(self.p, tk::VECTOR, None, None);
                e.flags |= list_propagated_flags(&l);
                e.x = ExprX::List(l);
                Minor::Expr(Some(e))
            }
            197 /* expr ::= expr AND expr */ => {
                let (a, b) = (r[0].minor.expr(), r[2].minor.expr());
                Minor::Expr(expr_and(self.p, a, b))
            }
            198..=204 /* expr ::= expr OP expr */ => {
                let op = major(&r[1]);
                let (a, b) = (r[0].minor.expr(), r[2].minor.expr());
                Minor::Expr(Some(p_expr(self.p, op, a, b)))
            }
            205 /* likeop ::= NOT LIKE_KW|MATCH */ => {
                let mut t = r[1].minor.tok();
                t.n |= 0x8000_0000;
                Minor::Tok(t)
            }
            206 /* expr ::= expr likeop expr */ => {
                let mut op = r[1].minor.tok();
                let not = op.n & 0x8000_0000 != 0;
                op.n &= 0x7fff_ffff;
                let l = list_append(None, r[2].minor.expr());
                let l = list_append(Some(l), r[0].minor.expr());
                Minor::Expr(Some(self.like(l, &op, not)))
            }
            207 /* expr ::= expr likeop expr ESCAPE expr */ => {
                let mut op = r[1].minor.tok();
                let not = op.n & 0x8000_0000 != 0;
                op.n &= 0x7fff_ffff;
                let l = list_append(None, r[2].minor.expr());
                let l = list_append(Some(l), r[0].minor.expr());
                let l = list_append(Some(l), r[4].minor.expr());
                Minor::Expr(Some(self.like(l, &op, not)))
            }
            208 /* expr ::= expr ISNULL|NOTNULL */ => {
                let op = major(&r[1]);
                Minor::Expr(r[0].minor.expr().map(|e| p_expr_is_null(self.p, op, e)))
            }
            209 /* expr ::= expr NOT NULL */ => {
                Minor::Expr(r[0].minor.expr().map(|e| p_expr_is_null(self.p, tk::NOTNULL, e)))
            }
            210 /* expr ::= expr IS expr */ => self.is(tk::IS, r, 0, 2),
            211 /* expr ::= expr IS NOT expr */ => self.is(tk::ISNOT, r, 0, 3),
            212 /* expr ::= expr IS NOT DISTINCT FROM expr */ => self.is(tk::IS, r, 0, 5),
            213 /* expr ::= expr IS DISTINCT FROM expr */ => self.is(tk::ISNOT, r, 0, 4),
            214 /* expr ::= NOT expr */ | 215 /* expr ::= BITNOT expr */ => {
                let op = major(&r[0]);
                let e = r[1].minor.expr();
                Minor::Expr(Some(p_expr(self.p, op, e, None)))
            }
            216 /* expr ::= PLUS|MINUS expr */ => {
                let op = major(&r[0]) + (tk::UPLUS - tk::PLUS);
                match r[1].minor.expr() {
                    Some(mut e) if e.op == tk::UPLUS => {
                        e.op = op;
                        Minor::Expr(Some(e))
                    }
                    e => Minor::Expr(Some(p_expr(self.p, op, e, None))),
                }
            }
            217 /* expr ::= expr PTR expr */ => {
                let l = list_append(None, r[0].minor.expr());
                let l = list_append(Some(l), r[2].minor.expr());
                let e = expr_function(self.p, Some(l), &r[1].minor.tok(), 0);
                Minor::Expr(Some(e))
            }
            218 /* between_op ::= BETWEEN */ | 221 /* in_op ::= IN */ => Minor::Int(0),
            220 /* expr ::= expr between_op expr AND expr */ => {
                let l = list_append(None, r[2].minor.expr());
                let l = list_append(Some(l), r[4].minor.expr());
                let mut e = p_expr(self.p, tk::BETWEEN, r[0].minor.expr(), None);
                e.x = ExprX::List(l);
                set_height_and_flags(self.p, &mut e);
                Minor::Expr(Some(self.maybe_not(e, r[1].minor.int())))
            }
            223 /* expr ::= expr in_op LP exprlist RP */ => {
                let a = r[0].minor.expr().expect("an IN operand");
                let not = r[1].minor.int();
                let y = r[3].minor.list();
                Minor::Expr(Some(self.in_list(a, not, y)))
            }
            224 /* expr ::= LP select RP */ => {
                let mut e = p_expr(self.p, tk::SELECT, None, None);
                if let Some(s) = r[1].minor.select() {
                    add_select(self.p, &mut e, s);
                }
                Minor::Expr(Some(e))
            }
            225 /* expr ::= expr in_op LP select RP */ => {
                let mut e = p_expr(self.p, tk::IN, r[0].minor.expr(), None);
                if let Some(s) = r[3].minor.select() {
                    add_select(self.p, &mut e, s);
                }
                Minor::Expr(Some(self.maybe_not(e, r[1].minor.int())))
            }
            226 /* expr ::= expr in_op nm dbnm paren_exprlist */ => {
                let (nm, db) = (r[2].minor.tok(), r[3].minor.tok());
                let src = src_list_append(self.p, None, Some(&nm), Some(&db));
                let mut sel = select_new(self.p, None, src, None, None, None, None, 0, None);
                if let Some(args) = r[4].minor.list() {
                    func_args(sel.src.as_deref_mut(), Some(args));
                }
                let mut e = p_expr(self.p, tk::IN, r[0].minor.expr(), None);
                add_select(self.p, &mut e, sel);
                Minor::Expr(Some(self.maybe_not(e, r[1].minor.int())))
            }
            227 /* expr ::= EXISTS LP select RP */ => {
                let mut e = p_expr(self.p, tk::EXISTS, None, None);
                if let Some(s) = r[2].minor.select() {
                    add_select(self.p, &mut e, s);
                }
                Minor::Expr(Some(e))
            }
            228 /* expr ::= CASE case_operand case_exprlist case_else END */ => {
                let mut e = p_expr(self.p, tk::CASE, r[1].minor.expr(), None);
                let l = r[2].minor.list();
                let l = match r[3].minor.expr() {
                    Some(x) => Some(list_append(l, Some(x))),
                    None => l,
                };
                if let Some(l) = l {
                    e.x = ExprX::List(l);
                }
                set_height_and_flags(self.p, &mut e);
                Minor::Expr(Some(e))
            }
            229 /* case_exprlist ::= case_exprlist WHEN expr THEN expr */ => {
                let l = list_append(r[0].minor.list(), r[2].minor.expr());
                Minor::List(Some(list_append(Some(l), r[4].minor.expr())))
            }
            230 /* case_exprlist ::= WHEN expr THEN expr */ => {
                let l = list_append(None, r[1].minor.expr());
                Minor::List(Some(list_append(Some(l), r[3].minor.expr())))
            }
            235 /* nexprlist ::= nexprlist COMMA expr */ => {
                Minor::List(Some(list_append(r[0].minor.list(), r[2].minor.expr())))
            }
            236 /* nexprlist ::= expr */ => Minor::List(Some(list_append(None, r[0].minor.expr()))),
            238 /* paren_exprlist ::= LP exprlist RP */
            | 243 /* eidlist_opt ::= LP eidlist RP */ => Minor::List(r[1].minor.list()),
            239 /* cmd ::= createkw uniqueflag INDEX ifnotexists nm dbnm ON nm LP sortlist RP
                   where_opt */ => {
                let (l, w) = (r[9].minor.list(), r[11].minor.expr());
                self.dump(rule, |_, tv| {
                    th_list(tv, l.as_deref());
                    th_expr(tv, w.as_deref());
                });
                if self.builds() {
                    let (s, x, d, y) = (r[0].minor.tok(), r[4].minor.tok(), r[5].minor.tok(), r[7].minor.tok());
                    let (u, ne) = (r[1].minor.int() as u8, r[3].minor.int() != 0);
                    let src = src_list_append(self.p, None, Some(&y), None);
                    build::create_index(
                        self.p, Some(&x), Some(&d), src, l, u, Some(&s), w, so::ASC, ne, idxtype::APPDEF,
                    );
                    if self.p.in_rename_object() {
                        if let Some(ix) = self.p.new_index.first() {
                            let k = crate::sql::rename::key_name(&ix.name);
                            self.p.rename_token_map(k, &y);
                        }
                    }
                }
                Minor::None
            }
            240 /* uniqueflag ::= UNIQUE */ | 281 /* raisetype ::= ABORT */ => {
                Minor::Int(i32::from(oe::ABORT))
            }
            241 /* uniqueflag ::= */ => Minor::Int(i32::from(oe::NONE)),
            244 /* eidlist ::= eidlist COMMA nm collate sortorder */ => {
                let prior = r[0].minor.list();
                let (t, c, s) = (r[2].minor.tok(), r[3].minor.int(), r[4].minor.int());
                Minor::List(Some(add_expr_id_list_term(self.p, prior, &t, c != 0, s)))
            }
            245 /* eidlist ::= nm collate sortorder */ => {
                let (t, c, s) = (r[0].minor.tok(), r[1].minor.int(), r[2].minor.int());
                Minor::List(Some(add_expr_id_list_term(self.p, None, &t, c != 0, s)))
            }
            249 /* cmd ::= VACUUM vinto */ => {
                let e = r[1].minor.expr();
                self.dump(rule, |_, tv| th_expr(tv, e.as_deref()));
                if self.p.code_select {
                    super::vacuum::vacuum(self.p, None, e);
                }
                Minor::None
            }
            250 /* cmd ::= VACUUM nm vinto */ => {
                let e = r[2].minor.expr();
                self.dump(rule, |_, tv| th_expr(tv, e.as_deref()));
                if self.p.code_select {
                    let t = r[1].minor.tok();
                    super::vacuum::vacuum(self.p, Some(&t), e);
                }
                Minor::None
            }
            290 /* cmd ::= ANALYZE */ => {
                if self.p.code_select {
                    super::analyze_code::analyze(self.p, None, None);
                }
                Minor::None
            }
            291 /* cmd ::= ANALYZE nm dbnm */ => {
                if self.p.code_select {
                    let (a, b) = (r[1].minor.tok(), r[2].minor.tok());
                    super::analyze_code::analyze(self.p, Some(&a), Some(&b));
                }
                Minor::None
            }
            288 /* cmd ::= REINDEX */ => {
                if self.p.code_select {
                    build::reindex(self.p, None, None);
                }
                Minor::None
            }
            289 /* cmd ::= REINDEX nm dbnm */ => {
                if self.p.code_select {
                    let (a, b) = (r[1].minor.tok(), r[2].minor.tok());
                    build::reindex(self.p, Some(&a), Some(&b));
                }
                Minor::None
            }
            261 /* trigger_decl ::= temp TRIGGER ifnotexists nm dbnm trigger_time
                   trigger_event ON fullname foreach_clause when_clause */ => {
                let (nm, db) = (r[3].minor.tok(), r[4].minor.tok());
                let (op, ev) = match std::mem::take(&mut r[6].minor) {
                    Minor::TrigEvent(a, b) => (a, b),
                    other => panic!("grammar: not a trigger event: {other:?}"),
                };
                let (s, w) = (r[8].minor.src(), r[10].minor.expr());
                self.dump(rule, |_, tv| {
                    th_ids(tv, ev.as_deref());
                    th_src(tv, s.as_deref());
                    th_expr(tv, w.as_deref());
                });
                if self.builds() {
                    let (t, ne, c) = (r[0].minor.int() != 0, r[2].minor.int() != 0, r[5].minor.int());
                    trigger::begin_trigger(self.p, &nm, &db, c as u8, op as u8, ev, s, w, t, ne);
                } else {
                    // (Outside a schema read the CREATE is only parsed.)
                    self.p.new_trigger = Some(Box::default());
                }
                self.p.is_create = false;
                Minor::Tok(if db.n == 0 { nm } else { db })
            }
            262 /* trigger_time ::= BEFORE|AFTER */ => Minor::Int(i32::from(major(&r[0]))),
            263 /* trigger_time ::= INSTEAD OF */ => Minor::Int(i32::from(tk::INSTEAD)),
            264 /* trigger_time ::= */ => Minor::Int(i32::from(tk::BEFORE)),
            265 /* trigger_event ::= DELETE|INSERT */ | 266 /* trigger_event ::= UPDATE */ => {
                Minor::TrigEvent(i32::from(major(&r[0])), None)
            }
            267 /* trigger_event ::= UPDATE OF idlist */ => {
                Minor::TrigEvent(i32::from(tk::UPDATE), r[2].minor.ids())
            }
            268 | 286 /* when_clause ::=, key_opt ::= */ => Minor::Expr(None),
            269 /* when_clause ::= WHEN expr */ | 287 /* key_opt ::= KEY expr */ => {
                Minor::Expr(r[1].minor.expr())
            }
            272 /* tridxby ::= INDEXED BY nm */ => {
                self.p.error_msg(
                    "the INDEXED BY clause is not allowed on UPDATE or DELETE statements \
                     within triggers",
                );
                Minor::None
            }
            273 /* tridxby ::= NOT INDEXED */ => {
                self.p.error_msg(
                    "the NOT INDEXED clause is not allowed on UPDATE or DELETE statements \
                     within triggers",
                );
                Minor::None
            }
            274 /* trigger_cmd ::= UPDATE orconf xfullname tridxby SET setlist from where_opt
                   scanpt */ => {
                let (s, l, f, w) =
                    (r[2].minor.src(), r[5].minor.list(), r[6].minor.src(), r[7].minor.expr());
                self.dump(rule, |_, tv| {
                    th_src(tv, s.as_deref());
                    th_list(tv, l.as_deref());
                    th_src(tv, f.as_deref());
                    th_expr(tv, w.as_deref());
                });
                if self.builds() {
                    let (b, rr, e) = (r[0].minor.tok(), r[1].minor.int() as u8, r[8].minor.ptr());
                    let st = trigger::update_step(self.p, s, f, l, w, rr, b.z.unwrap_or(0), e);
                    return Minor::Step(st);
                }
                // sqlite3TriggerUpdateStep makes the FROM clause a subquery,
                // which takes a SELECT number.
                if self.p.n_err == 0 && f.is_some() {
                    self.p.n_select += 1;
                }
                Minor::Step(None)
            }
            275 /* trigger_cmd ::= scanpt insert_cmd INTO xfullname idlist_opt select upsert
                   scanpt */ => {
                let (s, ids, sel, up) =
                    (r[3].minor.src(), r[4].minor.ids(), r[5].minor.select(), r[6].minor.upsert());
                self.dump(rule, |_, tv| {
                    th_src(tv, s.as_deref());
                    th_ids(tv, ids.as_deref());
                    tv.select(sel.as_deref(), false);
                    th_upsert(tv, up.as_deref());
                });
                if self.builds() {
                    let (b, rr, z) = (r[0].minor.ptr(), r[1].minor.int() as u8, r[7].minor.ptr());
                    return Minor::Step(trigger::insert_step(self.p, s, ids, sel, rr, up, b, z));
                }
                Minor::Step(None)
            }
            276 /* trigger_cmd ::= DELETE FROM xfullname tridxby where_opt scanpt */ => {
                let (s, w) = (r[2].minor.src(), r[4].minor.expr());
                self.dump(rule, |_, tv| {
                    th_src(tv, s.as_deref());
                    th_expr(tv, w.as_deref());
                });
                if self.builds() {
                    let (b, e) = (r[0].minor.tok(), r[5].minor.ptr());
                    return Minor::Step(trigger::delete_step(self.p, s, w, b.z.unwrap_or(0), e));
                }
                Minor::Step(None)
            }
            277 /* trigger_cmd ::= scanpt select scanpt */ => {
                let s = r[1].minor.select();
                self.dump(rule, |_, tv| tv.select(s.as_deref(), false));
                if self.builds() {
                    let (b, e) = (r[0].minor.ptr(), r[2].minor.ptr());
                    return Minor::Step(Some(trigger::select_step(self.p, s, b, e)));
                }
                Minor::Step(None)
            }
            278 /* expr ::= RAISE LP IGNORE RP */ => {
                let mut e = p_expr(self.p, tk::RAISE, None, None);
                e.aff_expr = oe::IGNORE;
                Minor::Expr(Some(e))
            }
            279 /* expr ::= RAISE LP raisetype COMMA expr RP */ => {
                let mut e = p_expr(self.p, tk::RAISE, r[4].minor.expr(), None);
                e.aff_expr = r[2].minor.int() as u8;
                Minor::Expr(Some(e))
            }
            280 /* raisetype ::= ROLLBACK */ => Minor::Int(i32::from(oe::ROLLBACK)),
            282 /* raisetype ::= FAIL */ => Minor::Int(i32::from(oe::FAIL)),
            284 /* cmd ::= ATTACH database_kw_opt expr AS expr key_opt */ => {
                let (a, b, c) = (r[2].minor.expr(), r[4].minor.expr(), r[5].minor.expr());
                self.dump(rule, |_, tv| {
                    th_expr(tv, a.as_deref());
                    th_expr(tv, b.as_deref());
                    th_expr(tv, c.as_deref());
                });
                if self.p.code_select {
                    super::attach::attach(self.p, a, b, c);
                }
                Minor::None
            }
            285 /* cmd ::= DETACH database_kw_opt expr */ => {
                let e = r[2].minor.expr();
                self.dump(rule, |_, tv| th_expr(tv, e.as_deref()));
                if self.p.code_select {
                    super::attach::detach(self.p, e);
                }
                Minor::None
            }
            292 /* cmd ::= ALTER TABLE fullname RENAME TO nm */ => {
                let s = r[2].minor.src();
                self.dump(rule, |_, tv| th_src(tv, s.as_deref()));
                if let (Some(s), true) = (s, self.p.code_select) {
                    super::alter::rename_table(self.p, &s, &r[5].minor.tok());
                }
                Minor::None
            }
            294 /* alter_add ::= ALTER TABLE fullname ADD kwcolumn_opt nm typetoken */ => {
                let s = r[2].minor.src();
                self.dump(rule, |_, tv| th_src(tv, s.as_deref()));
                self.disable_lookaside();
                let y = r[5].minor.tok();
                if let (Some(s), true) = (s, self.p.code_select) {
                    super::alter::begin_add_column(self.p, &s);
                    build::add_column(self.p, y, r[6].minor.tok());
                }
                Minor::Tok(y)
            }
            300 /* cmd ::= ALTER TABLE fullname ADD CONSTRAINT nm CHECK LP expr RP onconf */ => {
                let (s, e) = (r[2].minor.src(), r[8].minor.expr());
                self.dump(rule, |_, tv| {
                    th_src(tv, s.as_deref());
                    th_expr(tv, e.as_deref());
                });
                if let (Some(s), true) = (s, self.p.code_select) {
                    let (y, z, a, b) = (r[4].minor.tok(), r[5].minor.tok(), r[7].minor.tok(), r[9].minor.tok());
                    let (az, bz) = (a.z.unwrap_or(0), b.z.unwrap_or(0));
                    super::alter::add_constraint(self.p, &s, &y, Some(&z), (az + 1, bz - az - 1), e);
                }
                Minor::None
            }
            301 /* cmd ::= ALTER TABLE fullname ADD CHECK LP expr RP onconf */ => {
                let (s, e) = (r[2].minor.src(), r[6].minor.expr());
                self.dump(rule, |_, tv| {
                    th_src(tv, s.as_deref());
                    th_expr(tv, e.as_deref());
                });
                if let (Some(s), true) = (s, self.p.code_select) {
                    let (y, a, b) = (r[4].minor.tok(), r[5].minor.tok(), r[7].minor.tok());
                    let (az, bz) = (a.z.unwrap_or(0), b.z.unwrap_or(0));
                    super::alter::add_constraint(self.p, &s, &y, None, (az + 1, bz - az - 1), e);
                }
                Minor::None
            }
            309 /* with ::= WITH wqlist */ => {
                with_push(self.p, r[1].minor.with());
                Minor::None
            }
            310 /* with ::= WITH RECURSIVE wqlist */ => {
                with_push(self.p, r[2].minor.with());
                Minor::None
            }
            311 /* wqas ::= AS */ => Minor::Int(i32::from(m10d::ANY)),
            312 /* wqas ::= AS MATERIALIZED */ => Minor::Int(i32::from(m10d::YES)),
            313 /* wqas ::= AS NOT MATERIALIZED */ => Minor::Int(i32::from(m10d::NO)),
            314 /* wqitem ::= withnm eidlist_opt wqas LP select RP */ => {
                let name = r[0].minor.tok();
                let (cols, m) = (r[1].minor.list(), r[2].minor.int() as u8);
                let sel = r[4].minor.select();
                Minor::Cte(Some(cte_new(self.p, &name, cols, sel, m)))
            }
            315 /* withnm ::= nm */ => {
                self.p.b_has_with = true;
                Minor::Tok(r[0].minor.tok())
            }
            316 /* wqlist ::= wqitem */ => {
                let c = r[0].minor.cte();
                Minor::With(c.map(|c| with_add(self.p, None, *c)))
            }
            317 /* wqlist ::= wqlist COMMA wqitem */ => {
                let w = r[0].minor.with();
                match r[2].minor.cte() {
                    Some(c) => Minor::With(Some(with_add(self.p, w, *c))),
                    None => Minor::With(w),
                }
            }
            318 /* windowdefn_list ::= windowdefn_list COMMA windowdefn */ => {
                let list = r[0].minor.win();
                match r[2].minor.win() {
                    Some(mut y) => {
                        window_chain(self.p, &mut y, list.as_deref());
                        y.next_win = list;
                        Minor::Win(Some(y))
                    }
                    None => Minor::Win(list),
                }
            }
            319 /* windowdefn ::= nm AS LP window RP */ => {
                let name = r[0].minor.tok();
                let mut w = r[3].minor.win();
                if let Some(w) = &mut w {
                    w.z_name = self.p.token_str(&name);
                }
                Minor::Win(w)
            }
            320 /* window ::= PARTITION BY nexprlist orderby_opt frame_opt */ => {
                let (pt, ob, f) = (r[2].minor.list(), r[3].minor.list(), r[4].minor.win());
                Minor::Win(window_assemble(self.p, f, pt, ob, None))
            }
            321 /* window ::= nm PARTITION BY nexprlist orderby_opt frame_opt */ => {
                let base = r[0].minor.tok();
                let (pt, ob, f) = (r[3].minor.list(), r[4].minor.list(), r[5].minor.win());
                Minor::Win(window_assemble(self.p, f, pt, ob, Some(&base)))
            }
            322 /* window ::= ORDER BY sortlist frame_opt */ => {
                let (ob, f) = (r[2].minor.list(), r[3].minor.win());
                Minor::Win(window_assemble(self.p, f, None, ob, None))
            }
            323 /* window ::= nm ORDER BY sortlist frame_opt */ => {
                let base = r[0].minor.tok();
                let (ob, f) = (r[3].minor.list(), r[4].minor.win());
                Minor::Win(window_assemble(self.p, f, None, ob, Some(&base)))
            }
            324 /* window ::= nm frame_opt */ => {
                let base = r[0].minor.tok();
                let f = r[1].minor.win();
                Minor::Win(window_assemble(self.p, f, None, None, Some(&base)))
            }
            325 /* frame_opt ::= */ => Minor::Win(window_alloc(
                self.p,
                0,
                tk::UNBOUNDED,
                None,
                tk::CURRENT,
                None,
                0,
            )),
            326 /* frame_opt ::= range_or_rows frame_bound_s frame_exclude_opt */ => {
                let t = r[0].minor.int() as u8;
                let (st, se) = r[1].minor.frame();
                let x = r[2].minor.int() as u8;
                Minor::Win(window_alloc(self.p, t, st as u8, se, tk::CURRENT, None, x))
            }
            327 /* frame_opt ::= range_or_rows BETWEEN frame_bound_s AND frame_bound_e
                   frame_exclude_opt */ => {
                let t = r[0].minor.int() as u8;
                let (st, se) = r[2].minor.frame();
                let (et, ee) = r[4].minor.frame();
                let x = r[5].minor.int() as u8;
                Minor::Win(window_alloc(self.p, t, st as u8, se, et as u8, ee, x))
            }
            330 /* frame_bound_s ::= UNBOUNDED PRECEDING */
            | 332 /* frame_bound_e ::= UNBOUNDED FOLLOWING */
            | 334 /* frame_bound ::= CURRENT ROW */ => Minor::Frame(i32::from(major(&r[0])), None),
            333 /* frame_bound ::= expr PRECEDING|FOLLOWING */ => {
                Minor::Frame(i32::from(major(&r[1])), r[0].minor.expr())
            }
            335 /* frame_exclude_opt ::= */ => Minor::Int(0),
            336 /* frame_exclude_opt ::= EXCLUDE frame_exclude */ => Minor::Int(r[1].minor.int()),
            337 /* frame_exclude ::= NO OTHERS */ | 338 /* frame_exclude ::= CURRENT ROW */
            | 339 /* frame_exclude ::= GROUP|TIES */ => Minor::Int(i32::from(major(&r[0]))),
            340 /* window_clause ::= WINDOW windowdefn_list */ => Minor::Win(r[1].minor.win()),
            341 /* filter_over ::= filter_clause over_clause */ => {
                let f = r[0].minor.expr();
                let mut w = r[1].minor.win();
                if let Some(w) = &mut w {
                    w.filter = f;
                }
                Minor::Win(w)
            }
            343 /* filter_over ::= filter_clause */ => Minor::Win(Some(Box::new(Window {
                e_frm_type: tk::FILTER,
                filter: r[0].minor.expr(),
                ..Default::default()
            }))),
            344 /* over_clause ::= OVER LP window RP */ => Minor::Win(r[2].minor.win()),
            345 /* over_clause ::= OVER nm */ => {
                let t = r[1].minor.tok();
                Minor::Win(Some(Box::new(Window {
                    z_name: self.p.token_str(&t),
                    ..Default::default()
                })))
            }
            346 /* filter_clause ::= FILTER LP WHERE expr RP */ => Minor::Expr(r[3].minor.expr()),
            // 329, 331 (frame_bound_[se] ::= frame_bound), 342 (filter_over ::=
            // over_clause) and the rules without actions: the value of the
            // first symbol.
            _ => r.first_mut().map(|e| std::mem::take(&mut e.minor)).unwrap_or_default(),
        }
    }

    fn syntax_error(&mut self, _major: u16, minor: &Minor) {
        let t = minor.tok();
        let at_end =
            t.z.map_or(true, |z| self.p.sql.get(z).map_or(true, |&c| c == 0));
        if at_end {
            self.p.error_msg("incomplete input");
        } else {
            self.syntax_error_at(&t);
        }
    }

    fn stack_overflow(&mut self) {
        if self.p.n_err == 0 {
            self.p.error_msg("Recursion limit");
        }
    }

    fn stack_size_limit(&self) -> usize {
        self.p.limit(limit::PARSER_DEPTH).max(0) as usize
    }
}

/// Typename tokens grow to take in what follows (`typetoken ::= typename
/// LP signed RP` and the like): `a` extended to the end of `b`.
fn span_to(a: Token, b: Token) -> Token {
    match (a.z, b.z) {
        (Some(za), Some(zb)) => Token {
            z: Some(za),
            n: zb + b.n - za,
        },
        _ => a,
    }
}

/// `EP_Propagate` of the expressions of a list.
fn list_propagated_flags(l: &ExprList) -> u32 {
    l.a.iter()
        .map(|it| it.expr.as_ref().map_or(0, |e| e.flags & ep::PROPAGATE))
        .fold(0, |a, b| a | b)
}

fn append_vector(
    p: &mut Parse,
    l: Option<Box<ExprList>>,
    ids: Option<Box<IdList>>,
    e: PExpr,
) -> Option<Box<ExprList>> {
    match ids {
        Some(ids) => list_append_vector(p, l, *ids, e),
        None => l,
    }
}

impl<'p, 'a> Grammar<'p, 'a> {
    fn unknown_table_option(&mut self, t: &Token) {
        let z = bstr(self.p.text(t));
        self.p.error_msg(format!("unknown table option: {z}"));
    }

    fn is(&mut self, op: u8, r: &mut [Entry<Minor>], a: usize, b: usize) -> Minor {
        let (x, y) = (r[a].minor.expr(), r[b].minor.expr());
        match (x, y) {
            (Some(x), Some(y)) => Minor::Expr(Some(p_expr_is(self.p, op, x, y))),
            (x, y) => Minor::Expr(Some(p_expr(self.p, op, x, y))),
        }
    }

    fn maybe_not(&mut self, e: Box<Expr>, not: i32) -> Box<Expr> {
        if not != 0 {
            p_expr(self.p, tk::NOT, Some(e), None)
        } else {
            e
        }
    }

    /// `expr likeop expr [ESCAPE expr]`: a call of `like()`, `glob()`, ...
    fn like(&mut self, l: Box<ExprList>, op: &Token, not: bool) -> Box<Expr> {
        let e = expr_function(self.p, Some(l), op, 0);
        let mut e = if not {
            p_expr(self.p, tk::NOT, Some(e), None)
        } else {
            e
        };
        e.flags |= ep::INFIX_FUNC;
        e
    }

    /// `expr in_op LP exprlist RP`
    fn in_list(&mut self, mut a: Box<Expr>, not: i32, y: Option<Box<ExprList>>) -> Box<Expr> {
        let Some(mut y) = y else {
            // x IN () is false, and x NOT IN () true, unless x has a function
            // (which might be an aggregate).
            let mut b = expr(tk::STRING, Some(if not != 0 { b"true" } else { b"false" }));
            id_to_true_false(&mut b);
            return if !a.has(ep::HAS_FUNC) {
                if self.p.in_rename_object() {
                    crate::sql::rename::expr_unmap(self.p, Some(&mut a));
                }
                b
            } else {
                p_expr(
                    self.p,
                    if not != 0 { tk::OR } else { tk::AND },
                    Some(b),
                    Some(a),
                )
            };
        };
        let n = y.a.len();
        let rhs_const = n == 1 && {
            let rhs = y.a[0].expr.as_mut().expect("an expression");
            is_constant(Some(self.p), rhs)
        };
        let rhs_op = y.a[0].expr.as_ref().map_or(0, |e| e.op);
        let a = if rhs_const && rhs_op != tk::COLLATE && a.op != tk::VECTOR {
            let rhs = y.a[0].expr.take();
            let rhs = p_expr(self.p, tk::UPLUS, rhs, None);
            p_expr(self.p, tk::EQ, Some(a), Some(rhs))
        } else if n == 1 && rhs_op == tk::SELECT {
            let mut e = p_expr(self.p, tk::IN, Some(a), None);
            let rhs = y.a[0].expr.as_mut().expect("an expression");
            if let ExprX::Select(s) = std::mem::take(&mut rhs.x) {
                add_select(self.p, &mut e, s);
            }
            e
        } else {
            let mut e = p_expr(self.p, tk::IN, Some(a), None);
            let left_vector = e
                .left
                .as_ref()
                .filter(|l| l.op == tk::VECTOR)
                .map(|l| vector_size(l));
            match left_vector {
                Some(n_expr) => {
                    if let Some(mut s) = expr_list_to_values(self.p, n_expr, *y) {
                        double_link_select(self.p, &mut s);
                        add_select(self.p, &mut e, s);
                    }
                }
                None => {
                    e.x = ExprX::List(y);
                    set_height_and_flags(self.p, &mut e);
                }
            }
            e
        };
        self.maybe_not(a, not)
    }

    /// `stl_prefix LP seltablist RP as on_using`: a parenthesized join.
    fn nested_from(
        &mut self,
        a: Option<Box<SrcList>>,
        f: Option<Box<SrcList>>,
        alias: &Token,
        n: OnOrUsing,
    ) -> Option<Box<SrcList>> {
        if a.is_none() && alias.n == 0 && n == OnOrUsing::None {
            return f;
        }
        match f {
            Some(mut f) if f.a.len() == 1 => {
                let mut a = append_from_term(self.p, a, None, None, alias, None, n);
                if let Some(a) = &mut a {
                    let new = a.a.last_mut().expect("the new term");
                    let old = &mut f.a[0];
                    new.z_name = old.z_name.take();
                    if old.fg.is_subquery {
                        new.fg.is_subquery = true;
                        new.u4 = std::mem::take(&mut old.u4);
                        old.fg.is_subquery = false;
                        if let SrcU4::Subq(sq) = &new.u4 {
                            if sq.select.sel_flags & sf::NESTED_FROM != 0 {
                                new.fg.is_nested_from = true;
                            }
                        }
                    } else {
                        new.u4 = std::mem::take(&mut old.u4);
                    }
                    if old.fg.is_tab_func {
                        new.u1 = std::mem::take(&mut old.u1);
                        old.fg.is_tab_func = false;
                        new.fg.is_tab_func = true;
                    } else if old.fg.is_indexed_by {
                        new.u1 = std::mem::take(&mut old.u1);
                        old.fg.is_indexed_by = false;
                        new.fg.is_indexed_by = true;
                    }
                    new.fg.not_indexed = old.fg.not_indexed;
                }
                a
            }
            mut f => {
                shift_join_type(f.as_deref_mut());
                let sub = select_new(
                    self.p,
                    None,
                    f,
                    None,
                    None,
                    None,
                    None,
                    sf::NESTED_FROM,
                    None,
                );
                append_from_term(self.p, a, None, None, alias, Some(sub), n)
            }
        }
    }
}

impl<'p, 'a> Driver for Grammar<'p, 'a> {
    fn token(&mut self, text: &[u8], offset: usize) -> Minor {
        self.p.last_token = Some(offset);
        self.p.s_last_token = Token::new(offset, text.len());
        Minor::Tok(Token::new(offset, text.len()))
    }

    fn stop(&self) -> bool {
        self.p.n_err > 0 || self.p.done || self.p.rc != ErrorCode::OK
    }

    fn tokenize_error(&mut self, e: TokenizeError) {
        match e {
            TokenizeError::TooBig => {
                self.p.rc = ErrorCode::TOOBIG;
                self.p.n_err += 1;
            }
            TokenizeError::Unrecognized { text, .. } => {
                let msg = format!("unrecognized token: \"{}\"", bstr(&text));
                self.p.error_msg(msg);
            }
        }
    }
}

/// `sqlite3RunParser`: parse the first statement of `p.sql`.  Returns where
/// parsing stopped (C's `zTail`).  Errors are left in `p` (`n_err`,
/// `z_err_msg`, `rc`).
pub fn run_parser(p: &mut Parse) -> usize {
    let sql = p.sql.clone();
    let opts = TokenizeOptions {
        // (SQLITE_DBCONFIG_ENABLE_COMMENTS; a schema being read may always
        // have comments.)
        allow_comments: p.db.init.busy != 0 || p.db.flags & crate::connection::flags::COMMENTS != 0,
        max_sql_length: i64::from(p.limit(limit::SQL_LENGTH)),
    };
    let mut parser = Parser::new();
    let tail = {
        let mut g = Grammar { p: &mut *p };
        lemon::run_parser(&mut g, &sql, opts, &mut parser)
    };
    if p.z_err_msg.is_some() || (p.rc != ErrorCode::OK && p.rc != ErrorCode::DONE) {
        if p.z_err_msg.is_none() {
            p.z_err_msg = Some(p.rc.errstr().as_bytes().to_vec());
        }
        if p.prep_flags & crate::vdbe::api::prep::DONT_LOG == 0 {
            // (zTail is still the start of the text.)
            let z = &sql[..sql.iter().position(|&c| c == 0).unwrap_or(sql.len())];
            crate::log::logf(
                p.rc,
                b"%s in \"%s\"",
                &[
                    crate::printf::Arg::Str(p.z_err_msg.as_deref()),
                    crate::printf::Arg::Str(Some(z)),
                ],
            );
        }
    }
    tail
}
