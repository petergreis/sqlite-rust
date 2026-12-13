//! `ext/misc/fuzzer.c`: the virtual table `fuzzer(RULES-TABLE)`.  For
//! `word MATCH W` it yields W and the words W can be rewritten to by the
//! rules (ruleset, from, to, cost) of the table, in order of total cost
//! (`distance`), each word once, cheapest first.
//!
//! C keeps its stems in linked lists and a hash table; here they live in
//! a vector and are referred to by index, and the lists are vectors (the
//! merges and the order of equal costs are C's).

use std::collections::{HashSet, VecDeque};
use std::sync::Arc;

use sqlite3::connection::Connection;
use sqlite3::error::ErrorCode;
use sqlite3::printf::{mprintf, Arg};
use sqlite3::utf::Encoding;
use sqlite3::vdbe::func::FuncContext;
use sqlite3::vdbe::mem::Mem;
use sqlite3::vdbe::Step;
use sqlite3::vtab::{
    config, constraint_op as op, CreateKind, IndexInfo, Module, VTab, VTabCursor, VtabError,
    VtabResult,
};

/// `FUZZER_MX_LENGTH`
const MX_LENGTH: usize = 50;
/// `FUZZER_MX_RULEID`
const MX_RULEID: i64 = 2_147_483_647;
/// `FUZZER_MX_COST`
const MX_COST: i32 = 1000;
/// `FUZZER_MX_OUTPUT_LENGTH`
const MX_OUTPUT_LENGTH: i32 = 100;
/// `FUZZER_NQUEUE`
const NQUEUE: usize = 20;

/// Text up to its first NUL.
fn cstr(z: &[u8]) -> &[u8] {
    &z[..z.iter().position(|&c| c == 0).unwrap_or(z.len())]
}

/// `fuzzer_rule`
struct Rule {
    from: Vec<u8>,
    to: Vec<u8>,
    cost: i32,
    ruleset: i32,
}

/// A rule: the cursor's null rule (applied first) or one of the table's,
/// by its place in order of cost.
#[derive(Clone, Copy, PartialEq, Eq)]
enum RuleRef {
    Null,
    At(usize),
}

/// `fuzzer_stem`
struct Stem {
    /// `zBasis`
    basis: Vec<u8>,
    /// `pRule`
    rule: Option<RuleRef>,
    /// `rBaseCost`
    base_cost: i32,
    /// `rCostX`
    cost_x: i32,
    /// `n`: where `rule` applies (-1: nowhere yet).
    n: i32,
}

struct Fuzzer;

/// `fuzzer_vtab`
struct Table(Arc<Vec<Rule>>);

/// `fuzzer_cursor`
struct Cursor {
    rules: Arc<Vec<Rule>>,
    i_rowid: i64,
    /// `rLimit`
    limit: i32,
    stems: Vec<Stem>,
    /// `pStem`
    stem: Option<usize>,
    /// `aQueue`: lists in order of cost.
    queue: [VecDeque<usize>; NQUEUE],
    /// `mxQueue`
    mx_queue: usize,
    i_ruleset: i32,
    /// `apHash`: the words of every stem made.
    seen: HashSet<Vec<u8>>,
}

/// `fuzzerDequote`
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
        match z.get(i) {
            Some(&c) => out.push(c),
            None => break,
        }
        i += 1;
    }
    cstr(&out).to_vec()
}

/// `fuzzerMergeRules` (and `fuzzerMergeStems`): merge two lists in order
/// of `cost`, `a` first on a tie.
fn merge<T: Copy>(a: &[T], b: &[T], cost: impl Fn(T) -> i32) -> Vec<T> {
    let mut out = Vec::with_capacity(a.len() + b.len());
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        if cost(a[i]) <= cost(b[j]) {
            out.push(a[i]);
            i += 1;
        } else {
            out.push(b[j]);
            j += 1;
        }
    }
    out.extend_from_slice(&a[i..]);
    out.extend_from_slice(&b[j..]);
    out
}

type Err = (ErrorCode, Option<Vec<u8>>);

/// `fuzzerLoadRules`: the rules of `db.data`, in order of cost.
fn load_rules(
    db: &mut Connection,
    class: &[u8],
    z_db: &[u8],
    data: &[u8],
) -> Result<Vec<Rule>, Err> {
    let sql =
        mprintf(b"SELECT * FROM %Q.%Q", &[Arg::from(z_db), Arg::from(data)]).unwrap_or_default();
    let msg = |z: &[u8]| {
        let mut m = class.to_vec();
        m.extend_from_slice(b": ");
        m.extend_from_slice(z);
        Some(m)
    };
    let mut st = match db.prepare_v2(&sql) {
        Ok((Some(st), _)) => st,
        Ok((None, _)) => return Ok(Vec::new()),
        Err(rc) => return Err((rc, msg(&db.errmsg()))),
    };
    let mut head: Vec<Rule> = Vec::new();
    let mut r = Ok(());
    let n_col = st.column_count();
    if n_col != 4 {
        let m = format!(
            "{} has {n_col} columns, expected 4",
            String::from_utf8_lossy(data)
        );
        r = Err((ErrorCode::ERROR, msg(m.as_bytes())));
    } else {
        while r.is_ok() {
            match st.step(db) {
                Ok(Step::Row) => {}
                _ => break,
            }
            // fuzzerLoadOneRule
            let ruleset = st.column_int64(db, 0);
            let from = cstr(&st.column_text(db, 1).unwrap_or_default()).to_vec();
            let to = cstr(&st.column_text(db, 2).unwrap_or_default()).to_vec();
            let cost = st.column_int(db, 3);
            if from == to {
                continue;
            }
            if cost <= 0 || cost > MX_COST {
                r = Err((
                    ErrorCode::ERROR,
                    msg(format!("cost must be between 1 and {MX_COST}").as_bytes()),
                ));
            } else if from.len() > MX_LENGTH || to.len() > MX_LENGTH {
                r = Err((
                    ErrorCode::ERROR,
                    msg(format!("maximum string length is {MX_LENGTH}").as_bytes()),
                ));
            } else if !(0..=MX_RULEID).contains(&ruleset) {
                r = Err((
                    ErrorCode::ERROR,
                    msg(format!("ruleset must be between 0 and {MX_RULEID}").as_bytes()),
                ));
            } else {
                head.push(Rule {
                    from,
                    to,
                    cost,
                    ruleset: ruleset as i32,
                });
            }
        }
    }
    let rc2 = st.finalize(db);
    r?;
    if rc2 != ErrorCode::OK {
        return Err((rc2, None));
    }
    // C's list has the rules newest first; sort it as C does.
    let cost = |i: usize| head[i].cost;
    let mut a: [Vec<usize>; 15] = Default::default();
    for x in (0..head.len()).rev() {
        let mut px = vec![x];
        let mut i = 0;
        while !a[i].is_empty() && i < 14 {
            px = merge(&a[i], &px, cost);
            a[i].clear();
            i += 1;
        }
        a[i] = merge(&a[i], &px, cost);
    }
    let mut px = std::mem::take(&mut a[0]);
    for ai in &a[1..] {
        px = merge(ai, &px, cost);
    }
    let mut slots: Vec<Option<Rule>> = head.into_iter().map(Some).collect();
    Ok(px
        .into_iter()
        .map(|i| slots[i].take().expect("each rule once"))
        .collect())
}

impl Module for Fuzzer {
    /// `fuzzerConnect`
    fn connect(&self, db: &mut Connection, args: &[Vec<u8>]) -> VtabResult<Box<dyn VTab>> {
        let class = cstr(&args[0]).to_vec();
        if args.len() != 4 {
            let mut m = class;
            m.extend_from_slice(b": wrong number of CREATE VIRTUAL TABLE arguments");
            return Err(VtabError::new(ErrorCode::ERROR, m));
        }
        let tab = dequote(cstr(&args[3]));
        let rules = match load_rules(db, &class, cstr(&args[1]), &tab) {
            Ok(r) => r,
            Err((rc, Some(m))) => return Err(VtabError::new(rc, m)),
            Err((rc, None)) => return Err(VtabError::code(rc)),
        };
        let rc = db.declare_vtab("CREATE TABLE x(word,distance,ruleset)");
        if rc != ErrorCode::OK {
            return Err(VtabError::code(rc));
        }
        db.vtab_config(config::INNOCUOUS, 0);
        Ok(Box::new(Table(Arc::new(rules))))
    }
    fn create_kind(&self) -> CreateKind {
        CreateKind::Eponymous
    }
}

impl VTab for Table {
    /// `fuzzerBestIndex`
    fn best_index(&mut self, p: &mut IndexInfo) -> VtabResult<()> {
        let mut plan = 0;
        let (mut dist_term, mut ruleset_term) = (0, 0);
        let mut seen_match = false;
        let mut cost = 1e12f64;
        for i in 0..p.constraints.len() {
            let c = &p.constraints[i];
            if c.i_column == 0 && c.op == op::MATCH {
                seen_match = true;
            }
            if !c.usable {
                continue;
            }
            if plan & 1 == 0 && c.i_column == 0 && c.op == op::MATCH {
                plan |= 1;
                p.usage[i].argv_index = 1;
                p.usage[i].omit = true;
                cost /= 1e6;
            }
            if plan & 2 == 0 && c.i_column == 1 && matches!(c.op, op::LT | op::LE) {
                plan |= 2;
                dist_term = i;
                cost /= 10.0;
            }
            if plan & 4 == 0 && c.i_column == 2 && c.op == op::EQ {
                plan |= 4;
                p.usage[i].omit = true;
                ruleset_term = i;
                cost /= 10.0;
            }
        }
        if plan & 2 != 0 {
            p.usage[dist_term].argv_index = 1 + i32::from(plan & 1 != 0);
        }
        if plan & 4 != 0 {
            p.usage[ruleset_term].argv_index =
                1 + i32::from(plan & 1 != 0) + i32::from(plan & 2 != 0);
        }
        p.idx_num = plan;
        if p.order_by.len() == 1 && p.order_by[0].i_column == 1 && !p.order_by[0].desc {
            p.order_by_consumed = true;
        }
        if seen_match && plan & 1 == 0 {
            cost = 1e99;
        }
        p.estimated_cost = cost;
        Ok(())
    }

    fn open(&mut self) -> VtabResult<Box<dyn VTabCursor>> {
        Ok(Box::new(Cursor {
            rules: self.0.clone(),
            i_rowid: 0,
            limit: 0,
            stems: Vec::new(),
            stem: None,
            queue: Default::default(),
            mx_queue: 0,
            i_ruleset: 0,
            seen: HashSet::new(),
        }))
    }
}

impl Cursor {
    /// (from, to, cost, ruleset) of a rule; the null rule is empty, free
    /// and of ruleset 0.
    fn rule(&self, r: RuleRef) -> (&[u8], &[u8], i32, i32) {
        match r {
            RuleRef::Null => (b"", b"", 0, 0),
            RuleRef::At(i) => {
                let r = &self.rules[i];
                (&r.from, &r.to, r.cost, r.ruleset)
            }
        }
    }

    /// `pRule->pNext`
    fn next_rule(&self, r: RuleRef) -> Option<RuleRef> {
        let i = match r {
            RuleRef::Null => 0,
            RuleRef::At(i) => i + 1,
        };
        (i < self.rules.len()).then_some(RuleRef::At(i))
    }

    /// `fuzzerSkipRule`
    fn skip_rule(&self, r: Option<RuleRef>, n_basis: i32) -> bool {
        let Some(r) = r else { return false };
        let (from, to, _, ruleset) = self.rule(r);
        ruleset != self.i_ruleset
            || n_basis + to.len() as i32 - from.len() as i32 > MX_OUTPUT_LENGTH
    }

    /// `fuzzerRender`: the word of stem `s`.
    fn render(&self, s: usize) -> Vec<u8> {
        let st = &self.stems[s];
        match st.rule {
            Some(r) if st.n >= 0 => {
                let (from, to, _, _) = self.rule(r);
                let n = st.n as usize;
                let mut z = st.basis[..n].to_vec();
                z.extend_from_slice(to);
                z.extend_from_slice(&st.basis[n + from.len()..]);
                z
            }
            _ => st.basis.clone(),
        }
    }

    /// `fuzzerSeen`
    fn is_seen(&self, s: usize) -> bool {
        self.seen.contains(&self.render(s))
    }

    /// `fuzzerCost`
    fn cost(&mut self, s: usize) -> i32 {
        let r = self.stems[s].rule.map_or(0, |r| self.rule(r).2);
        let st = &mut self.stems[s];
        st.cost_x = st.base_cost + r;
        st.cost_x
    }

    /// `fuzzerAdvance`: move stem `s` to its next new word (true), or
    /// find it has none left (false).
    fn advance(&mut self, s: usize) -> bool {
        while let Some(r) = self.stems[s].rule {
            let n_basis = self.stems[s].basis.len() as i32;
            let n_from = self.rule(r).0.len() as i32;
            while self.stems[s].n < n_basis - n_from {
                self.stems[s].n += 1;
                let n = self.stems[s].n as usize;
                let hit =
                    n_from == 0 || &self.stems[s].basis[n..n + n_from as usize] == self.rule(r).0;
                if hit && !self.is_seen(s) {
                    self.cost(s);
                    return true;
                }
            }
            self.stems[s].n = -1;
            let mut next = self.next_rule(r);
            while self.skip_rule(next, n_basis) {
                next = next.and_then(|r| self.next_rule(r));
            }
            self.stems[s].rule = next;
            if next.is_some() && self.cost(s) > self.limit {
                self.stems[s].rule = None;
            }
        }
        false
    }

    /// `fuzzerMergeStems`
    fn merge_stems(&self, a: &VecDeque<usize>, b: &VecDeque<usize>) -> VecDeque<usize> {
        let (a, b): (Vec<usize>, Vec<usize>) =
            (a.iter().copied().collect(), b.iter().copied().collect());
        merge(&a, &b, |i| self.stems[i].cost_x).into()
    }

    /// `fuzzerLowestCostStem`
    fn lowest_cost_stem(&mut self) -> Option<usize> {
        if self.stem.is_none() {
            let mut best: Option<(usize, usize)> = None;
            for i in 0..=self.mx_queue {
                let Some(&x) = self.queue[i].front() else {
                    continue;
                };
                if best.map_or(true, |(b, _)| self.stems[b].cost_x > self.stems[x].cost_x) {
                    best = Some((x, i));
                }
            }
            if let Some((b, i)) = best {
                self.queue[i].pop_front();
                self.stem = Some(b);
            }
        }
        self.stem
    }

    /// `fuzzerInsert`
    fn insert(&mut self, mut new: usize) -> Option<usize> {
        if let Some(x) = self.stem {
            if self.stems[x].cost_x > self.stems[new].cost_x {
                self.stem = Some(new);
                new = x;
            }
        }
        let mut px: VecDeque<usize> = VecDeque::from([new]);
        let mut i = 0;
        while i <= self.mx_queue {
            if self.queue[i].is_empty() {
                self.queue[i] = px;
                px = VecDeque::new();
                break;
            }
            px = self.merge_stems(&px, &self.queue[i]);
            self.queue[i].clear();
            i += 1;
        }
        if i > self.mx_queue {
            if i < NQUEUE {
                self.mx_queue = i;
                self.queue[i] = px;
            } else {
                let last = std::mem::take(&mut self.queue[NQUEUE - 1]);
                self.queue[NQUEUE - 1] = self.merge_stems(&px, &last);
            }
        }
        self.lowest_cost_stem()
    }

    /// `fuzzerNewStem`
    fn new_stem(&mut self, word: Vec<u8>, base_cost: i32) -> usize {
        let n_basis = word.len() as i32;
        let mut r = Some(RuleRef::Null).and_then(|r| self.next_rule(r));
        while self.skip_rule(r, n_basis) {
            r = r.and_then(|r| self.next_rule(r));
        }
        self.seen.insert(word.clone());
        self.stems.push(Stem {
            basis: word,
            rule: r,
            base_cost,
            cost_x: base_cost,
            n: -1,
        });
        self.stems.len() - 1
    }

    /// `fuzzerClearCursor`
    fn clear(&mut self) {
        self.stems.clear();
        self.stem = None;
        self.queue = Default::default();
        self.mx_queue = 0;
        self.seen.clear();
        self.limit = 0;
    }
}

impl VTabCursor for Cursor {
    /// `fuzzerFilter`
    fn filter(
        &mut self,
        _db: &mut Connection,
        idx_num: i32,
        _s: Option<&[u8]>,
        args: &mut [Mem],
    ) -> VtabResult<()> {
        self.clear();
        self.limit = i32::MAX;
        let mut idx = 0;
        let mut word = Vec::new();
        if idx_num & 1 != 0 {
            word = args[0]
                .value_text(Encoding::Utf8)
                .map(|z| cstr(z).to_vec())
                .unwrap_or_default();
            idx += 1;
        }
        if idx_num & 2 != 0 {
            self.limit = args[idx].int_value() as i32;
            idx += 1;
        }
        if idx_num & 4 != 0 {
            self.i_ruleset = args[idx].int_value() as i32;
        }
        self.i_rowid = 1;
        if (word.len() as i32) < MX_OUTPUT_LENGTH {
            let s = self.new_stem(word, 0);
            self.stems[s].rule = Some(RuleRef::Null);
            self.stems[s].n = self.stems[s].basis.len() as i32;
            self.stem = Some(s);
        } else {
            self.limit = 0;
        }
        Ok(())
    }

    /// `fuzzerNext`
    fn next(&mut self, _db: &mut Connection) -> VtabResult<()> {
        self.i_rowid += 1;
        let Some(s) = self.stem else {
            self.limit = 0;
            return Ok(());
        };
        if self.stems[s].cost_x > 0 {
            let word = self.render(s);
            let cost = self.stems[s].cost_x;
            let new = self.new_stem(word, cost);
            if self.advance(new) && self.insert(new) == Some(new) {
                return Ok(());
            }
        }
        while let Some(s) = self.stem {
            if self.advance(s) {
                self.stem = None;
                let s = self.insert(s).expect("a stem was inserted");
                if self.is_seen(s) {
                    continue;
                }
                return Ok(());
            }
            self.stem = None;
            if let Some(s) = self.lowest_cost_stem() {
                if !self.is_seen(s) {
                    return Ok(());
                }
            }
        }
        self.limit = 0;
        Ok(())
    }

    fn eof(&self) -> bool {
        self.limit <= 0
    }

    /// `fuzzerColumn`
    fn column(
        &mut self,
        _db: &mut Connection,
        ctx: &mut FuncContext<'_>,
        i: i32,
    ) -> VtabResult<()> {
        let Some(s) = self.stem else { return Ok(()) };
        match i {
            0 => {
                let z = self.render(s);
                ctx.result_text(&z);
            }
            1 => ctx.result_int(i64::from(self.stems[s].cost_x)),
            _ => {}
        }
        Ok(())
    }

    fn rowid(&mut self, _db: &mut Connection) -> VtabResult<i64> {
        Ok(self.i_rowid)
    }
}

/// `sqlite3_fuzzer_init`
pub(super) fn init(db: &mut Connection) -> ErrorCode {
    db.create_module("fuzzer", Some(Arc::new(Fuzzer)))
}
