//! The LALR(1) parser engine: Lemon's driver (`tool/lempar.c`) for the
//! tables in [`tables`](super::tables).
//!
//! The grammar's actions are supplied by an [`Actions`] implementation:
//! the engine shifts tokens, and on each reduction hands the action the
//! right-hand side's values and takes back the left-hand side's.  As in
//! SQLite's build, there is no error recovery (`YYNOERRORRECOVERY`): a
//! syntax error is reported once and the token dropped.  The stack grows
//! as C's does (from 50 entries, to twice the size plus 100, up to the
//! limit the actions give), and the trace (`sqlite3ParserTrace`) prints the
//! same lines as C's.

use std::fmt::Write as _;

use super::tables::*;

/// One entry of the parser stack (`yyStackEntry`).
#[derive(Debug)]
pub struct Entry<M> {
    /// `stateno`: the state, or a pending reduce.
    pub stateno: u16,
    /// `major`: the symbol (token or nonterminal code).
    pub major: u16,
    /// `minor`: its value.
    pub minor: M,
}

/// What the grammar does (the `%`-directives and rule actions of
/// `parse.y`).
pub trait Actions {
    /// The value of a symbol (`YYMINORTYPE`).
    type Minor: Default;

    /// Reduce by `rule`: `rhs` holds the right-hand side's entries (empty
    /// for an empty rule) and `lookahead` the token that caused the
    /// reduction.  Returns the value of the left-hand side.
    fn reduce(
        &mut self,
        rule: u16,
        rhs: &mut [Entry<Self::Minor>],
        lookahead: &Self::Minor,
    ) -> Self::Minor;

    /// `%syntax_error`: `major` cannot follow what came before.
    fn syntax_error(&mut self, major: u16, minor: &Self::Minor);

    /// `%stack_overflow`
    fn stack_overflow(&mut self);

    /// `%stack_size_limit`: the most entries the stack may have.
    fn stack_size_limit(&self) -> usize;
}

/// A parser (`yyParser`).
#[derive(Debug)]
pub struct Parser<M> {
    /// `yystack`, up to `yytos`.
    stack: Vec<Entry<M>>,
    /// The entries the stack has room for (C's allocation).
    cap: usize,
    /// The trace prompt and output, when tracing (`yyTraceFILE`).
    trace: Option<(String, String)>,
}

impl<M: Default> Parser<M> {
    /// `ParseInit`
    pub fn new() -> Parser<M> {
        Parser {
            stack: vec![Entry {
                stateno: 0,
                major: 0,
                minor: M::default(),
            }],
            cap: usize::from(YYSTACKDEPTH),
            trace: None,
        }
    }

    /// `ParseTrace`: trace to a string, each line starting with `prompt`.
    pub fn set_trace(&mut self, prompt: &str) {
        self.trace = Some((prompt.to_string(), String::new()));
    }

    /// The trace written so far (emptied).
    pub fn take_trace(&mut self) -> String {
        match &mut self.trace {
            Some((_, s)) => std::mem::take(s),
            None => String::new(),
        }
    }

    fn tr(&mut self, f: impl FnOnce(&str, &mut String)) {
        if let Some((p, s)) = &mut self.trace {
            f(p, s);
        }
    }

    /// `yyGrowStack`: false if the stack cannot grow.
    fn grow(&mut self, limit: usize) -> bool {
        let old = self.cap;
        let mut new = old * 2 + 100;
        if new > limit {
            new = limit;
            if new <= old {
                return false;
            }
        }
        self.cap = new;
        self.tr(|p, s| {
            let _ = writeln!(s, "{p}Stack grows from {old} to {new} entries.");
        });
        true
    }

    /// `yyStackOverflow`
    fn overflow<A: Actions<Minor = M>>(&mut self, a: &mut A) {
        self.tr(|p, s| {
            let _ = writeln!(s, "{p}Stack Overflow!");
        });
        while self.stack.len() > 1 {
            self.pop();
        }
        a.stack_overflow();
    }

    /// `yy_pop_parser_stack`
    fn pop(&mut self) {
        let e = self.stack.pop().expect("not the bottom entry");
        self.tr(|p, s| {
            let _ = writeln!(s, "{p}Popping {}", YY_TOKEN_NAME[usize::from(e.major)]);
        });
    }

    /// `yyTraceShift`
    fn trace_shift(&mut self, new_state: u16, tag: &str) {
        let major = self.stack.last().expect("an entry").major;
        self.tr(|p, s| {
            let name = YY_TOKEN_NAME[usize::from(major)];
            if new_state < YYNSTATE {
                let _ = writeln!(s, "{p}{tag} '{name}', go to state {new_state}");
            } else {
                // (C prints this as an int: the accept action, below the
                // reduce actions, shows as a negative rule.)
                let _ = writeln!(
                    s,
                    "{p}{tag} '{name}', pending reduce {}",
                    i32::from(new_state) - i32::from(YY_MIN_REDUCE)
                );
            }
        });
    }

    /// `yy_shift`
    fn shift<A: Actions<Minor = M>>(
        &mut self,
        a: &mut A,
        mut new_state: u16,
        major: u16,
        minor: M,
    ) {
        if self.stack.len() + 1 > self.cap && !self.grow(a.stack_size_limit()) {
            self.overflow(a);
            return;
        }
        if new_state > YY_MAX_SHIFT {
            new_state += YY_MIN_REDUCE - YY_MIN_SHIFTREDUCE;
        }
        self.stack.push(Entry {
            stateno: new_state,
            major,
            minor,
        });
        self.trace_shift(new_state, "Shift");
    }

    /// `yy_reduce`: reduce by `rule` and shift the left-hand side.
    fn reduce<A: Actions<Minor = M>>(&mut self, a: &mut A, rule: u16, lookahead: &M) -> u16 {
        let n = (-YY_RULE_INFO_NRHS[usize::from(rule)]) as usize;
        let at = self.stack.len() - n;
        let lhs_minor = a.reduce(rule, &mut self.stack[at..], lookahead);
        self.stack.truncate(at);
        let goto = YY_RULE_INFO_LHS[usize::from(rule)];
        let act = find_reduce_action(self.stack.last().expect("an entry").stateno, goto);
        self.stack.push(Entry {
            stateno: act,
            major: goto,
            minor: lhs_minor,
        });
        self.trace_shift(act, "... then shift");
        act
    }

    /// `Parse`: feed one token (0 for the end of input).
    pub fn parse<A: Actions<Minor = M>>(&mut self, a: &mut A, major: u16, minor: M) {
        let mut act = self.stack.last().expect("an entry").stateno;
        self.tr(|p, s| {
            let name = YY_TOKEN_NAME[usize::from(major)];
            if act < YY_MIN_REDUCE {
                let _ = writeln!(s, "{p}Input '{name}' in state {act}");
            } else {
                let _ = writeln!(
                    s,
                    "{p}Input '{name}' with pending reduce {}",
                    act - YY_MIN_REDUCE
                );
            }
        });
        let mut minor = Some(minor);
        loop {
            act = self.find_shift_action(major, act);
            if act >= YY_MIN_REDUCE {
                let rule = act - YY_MIN_REDUCE;
                let nrhs = YY_RULE_INFO_NRHS[usize::from(rule)];
                let back = if nrhs != 0 {
                    Some(self.stack[self.stack.len() - 1 - (-nrhs) as usize].stateno)
                } else {
                    None
                };
                self.tr(|p, s| {
                    let name = YY_RULE_NAME[usize::from(rule)];
                    let ext = if rule < YYNRULE_WITH_ACTION {
                        ""
                    } else {
                        " without external action"
                    };
                    match back {
                        Some(b) => {
                            let _ = writeln!(
                                s,
                                "{p}Reduce {rule} [{name}]{ext}, pop back to state {b}."
                            );
                        }
                        None => {
                            let _ = writeln!(s, "{p}Reduce {rule} [{name}]{ext}.");
                        }
                    }
                });
                if nrhs == 0 && self.stack.len() >= self.cap && !self.grow(a.stack_size_limit()) {
                    self.overflow(a);
                    break;
                }
                let la = minor.as_ref().expect("the lookahead");
                act = self.reduce(a, rule, la);
            } else if act <= YY_MAX_SHIFTREDUCE {
                self.shift(a, act, major, minor.take().expect("the token"));
                break;
            } else if act == YY_ACCEPT_ACTION {
                self.stack.pop();
                self.tr(|p, s| {
                    let _ = writeln!(s, "{p}Accept!");
                });
                return;
            } else {
                // YY_ERROR_ACTION, with YYNOERRORRECOVERY.
                self.tr(|p, s| {
                    let _ = writeln!(s, "{p}Syntax Error!");
                });
                a.syntax_error(major, minor.as_ref().expect("the token"));
                break;
            }
        }
        if self.trace.is_some() {
            let names: Vec<&str> = self.stack[1..]
                .iter()
                .map(|e| YY_TOKEN_NAME[usize::from(e.major)])
                .collect();
            // (C prints the "[" before the first entry, so an empty stack
            // shows as "Stack=]".)
            let open = if names.is_empty() { "" } else { "[" };
            self.tr(|p, s| {
                let _ = writeln!(s, "{p}Return. Stack={open}{}]", names.join(" "));
            });
        }
    }

    /// `yy_find_shift_action`
    fn find_shift_action(&mut self, mut la: u16, stateno: u16) -> u16 {
        if stateno > YY_MAX_SHIFT {
            return stateno;
        }
        loop {
            let base = usize::from(YY_SHIFT_OFST[usize::from(stateno)]);
            let i = base + usize::from(la);
            if YY_LOOKAHEAD[i] != la {
                let fb = YY_FALLBACK.get(usize::from(la)).copied().unwrap_or(0);
                if fb != 0 {
                    self.tr(|p, s| {
                        let _ = writeln!(
                            s,
                            "{p}FALLBACK {} => {}",
                            YY_TOKEN_NAME[usize::from(la)],
                            YY_TOKEN_NAME[usize::from(fb)]
                        );
                    });
                    la = fb;
                    continue;
                }
                let j = base + usize::from(YYWILDCARD);
                if YY_LOOKAHEAD[j] == YYWILDCARD && la > 0 {
                    self.tr(|p, s| {
                        let _ = writeln!(
                            s,
                            "{p}WILDCARD {} => {}",
                            YY_TOKEN_NAME[usize::from(la)],
                            YY_TOKEN_NAME[usize::from(YYWILDCARD)]
                        );
                    });
                    return YY_ACTION[j];
                }
                return YY_DEFAULT[usize::from(stateno)];
            }
            return YY_ACTION[i];
        }
    }

    /// `ParseFinalize`: pop what is left.
    pub fn finalize(&mut self) {
        while self.stack.len() > 1 {
            self.pop();
        }
    }
}

impl<M: Default> Default for Parser<M> {
    fn default() -> Self {
        Self::new()
    }
}

/// `yy_find_reduce_action` (without `YYERRORSYMBOL`).
fn find_reduce_action(stateno: u16, la: u16) -> u16 {
    let i = i32::from(YY_REDUCE_OFST[usize::from(stateno)]) + i32::from(la);
    YY_ACTION[i as usize]
}

/// `ParseFallback`: the token `token` falls back to, or 0.
pub fn fallback(token: u16) -> u16 {
    YY_FALLBACK.get(usize::from(token)).copied().unwrap_or(0)
}

/// What [`run_parser`] needs besides the grammar's actions.
pub trait Driver: Actions {
    /// The value of a token (`Token` in C).
    fn token(&mut self, text: &[u8], offset: usize) -> Self::Minor;
    /// True when parsing must stop after the token just fed (C's
    /// `pParse->rc != SQLITE_OK`: an error, or the statement is complete).
    fn stop(&self) -> bool;
    /// The tokenizer failed (an unrecognized token, or the SQL is longer
    /// than `SQLITE_LIMIT_SQL_LENGTH`).
    fn tokenize_error(&mut self, e: super::TokenizeError);
}

/// The token loop of `sqlite3RunParser`: feed the tokens of `sql` to a
/// new parser until the actions say stop or the input ends.  Returns where
/// parsing stopped (C's `zTail`).
pub fn run_parser<A: Driver>(
    a: &mut A,
    sql: &[u8],
    opts: super::TokenizeOptions,
    parser: &mut Parser<A::Minor>,
) -> usize {
    let mut toks = super::ParserTokens::new(sql, opts);
    loop {
        match toks.next() {
            None => break,
            Some(Err(e)) => {
                a.tokenize_error(e);
                break;
            }
            Some(Ok(t)) => {
                let major = t.kind.map_or(0, |k| k as u16);
                let minor = a.token(t.text, t.offset);
                parser.parse(a, major, minor);
                if a.stop() {
                    break;
                }
            }
        }
    }
    parser.finalize();
    toks.tail()
}
