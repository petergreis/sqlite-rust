//! `ext/misc/spellfix.c`: the `spellfix1` virtual table (a vocabulary
//! searched by spelling and sound) and its functions: `editdist3()` (edit
//! distance with costs from a table), `spellfix1_editdist()`,
//! `spellfix1_translit()`, `spellfix1_phonehash()` and
//! `spellfix1_scriptcode()`.
//!
//! Matches are sorted by score with a stable sort, as glibc's `qsort()`
//! (a merge sort) does.

mod translit;

use std::sync::{Arc, Mutex, MutexGuard};

use sqlite3::connection::Connection;
use sqlite3::error::ErrorCode;
use sqlite3::printf::{mprintf, Arg};
use sqlite3::sql::callback::DETERMINISTIC;
use sqlite3::utf::Encoding;
use sqlite3::vdbe::func::{ConnFnResult, FuncContext, FuncImpl};
use sqlite3::vdbe::mem::{datatype, Mem};
use sqlite3::vdbe::{Statement, Step};
use sqlite3::vtab::{
    config, constraint_op as op, CreateKind, IndexInfo, Module, VTab, VTabCursor, VtabError,
    VtabResult,
};

use translit::TRANSLIT;

const CCLASS_SILENT: u8 = 0;
const CCLASS_VOWEL: u8 = 1;
const CCLASS_B: u8 = 2;
const CCLASS_R: u8 = 7;
const CCLASS_L: u8 = 6;
const CCLASS_Y: u8 = 9;
const CCLASS_DIGIT: u8 = 10;
const CCLASS_SPACE: u8 = 11;
const CCLASS_OTHER: u8 = 12;

/// `midClass`
const MID_CLASS: [u8; 128] = [
    12, 12, 12, 12, 12, 12, 12, 12, 12, 11, 12, 12, 11, 11, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12,
    12, 12, 12, 12, 12, 12, 12, 12, 11, 12, 12, 12, 12, 12, 12, 0, 12, 12, 12, 12, 12, 12, 12, 12,
    10, 10, 10, 10, 10, 10, 10, 10, 10, 10, 12, 12, 12, 12, 12, 12, 12, 1, 2, 3, 4, 1, 2, 3, 0, 1,
    3, 3, 6, 8, 8, 1, 2, 3, 7, 3, 4, 1, 2, 2, 3, 1, 3, 12, 12, 12, 12, 12, 12, 1, 2, 3, 4, 1, 2, 3,
    0, 1, 3, 3, 6, 8, 8, 1, 2, 3, 7, 3, 4, 1, 2, 2, 3, 1, 3, 12, 12, 12, 12, 12,
];
/// `initClass`
const INIT_CLASS: [u8; 128] = [
    12, 12, 12, 12, 12, 12, 12, 12, 12, 11, 12, 12, 11, 11, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12,
    12, 12, 12, 12, 12, 12, 12, 12, 11, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12,
    10, 10, 10, 10, 10, 10, 10, 10, 10, 10, 12, 12, 12, 12, 12, 12, 12, 1, 2, 3, 4, 1, 2, 3, 0, 1,
    3, 3, 6, 8, 8, 1, 2, 3, 7, 3, 4, 1, 2, 2, 3, 9, 3, 12, 12, 12, 12, 12, 12, 1, 2, 3, 4, 1, 2, 3,
    0, 1, 3, 3, 6, 8, 8, 1, 2, 3, 7, 3, 4, 1, 2, 2, 3, 9, 3, 12, 12, 12, 12, 12,
];

/// `className`: the symbol of each character class.
const CLASS_NAME: &[u8; 13] = b".ABCDHLRMY9 ?";

/// Text up to its first NUL (what C's string functions see).
fn cstr(z: &[u8]) -> &[u8] {
    &z[..z.iter().position(|&c| c == 0).unwrap_or(z.len())]
}

/// C's `strncmp()` of the first `n` bytes of `a` and `b` (past their ends,
/// NULs).
fn strncmp(a: &[u8], b: &[u8], n: usize) -> i32 {
    for k in 0..n {
        let (ca, cb) = (
            a.get(k).copied().unwrap_or(0),
            b.get(k).copied().unwrap_or(0),
        );
        if ca != cb {
            return i32::from(ca) - i32::from(cb);
        }
        if ca == 0 {
            return 0;
        }
    }
    0
}

/// C's `isspace()`
fn is_space(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r')
}

/// `phoneticHash`
fn phonetic_hash(z_in: &[u8]) -> Vec<u8> {
    let mut z = z_in;
    let mut out: Vec<u8> = Vec::new();
    let mut c_prev: u8 = 0x77;
    let mut c_prev_x: u8 = 0x77;
    let mut class = &INIT_CLASS;
    if z.len() > 2 && matches!(z[0], b'g' | b'k') && z[1] == b'n' {
        z = &z[1..];
    }
    let n = z.len();
    for i in 0..n {
        let c = z[i];
        if i + 1 < n {
            if c == b'w' && z[i + 1] == b'r' {
                continue;
            }
            if c == b'd' && (z[i + 1] == b'j' || z[i + 1] == b'g') {
                continue;
            }
            if i + 2 < n && c == b't' && z[i + 1] == b'c' && z[i + 2] == b'h' {
                continue;
            }
        }
        let c = class[usize::from(c & 0x7f)];
        if c == CCLASS_SPACE {
            continue;
        }
        if c == CCLASS_OTHER && c_prev != CCLASS_DIGIT {
            continue;
        }
        class = &MID_CLASS;
        if c == CCLASS_VOWEL && (c_prev_x == CCLASS_R || c_prev_x == CCLASS_L) {
            continue;
        }
        if (c == CCLASS_R || c == CCLASS_L) && c_prev_x == CCLASS_VOWEL {
            out.pop();
        }
        c_prev = c;
        if c == CCLASS_SILENT {
            continue;
        }
        c_prev_x = c;
        let c = CLASS_NAME[usize::from(c)];
        if out.last() != Some(&c) {
            out.push(c);
        }
    }
    out
}

/// `phoneticHashSqlFunc`
fn phonetic_hash_func(ctx: &mut FuncContext<'_>, args: &mut [Mem]) {
    if let Some(z) = args[0].value_text(Encoding::Utf8) {
        let h = phonetic_hash(z);
        ctx.result_text(cstr(&h));
    }
}

/// `characterClass`
fn character_class(c_prev: u8, c: u8) -> u8 {
    if c_prev == 0 {
        INIT_CLASS[usize::from(c & 0x7f)]
    } else {
        MID_CLASS[usize::from(c & 0x7f)]
    }
}

/// `insertOrDeleteCost`
fn insert_or_delete_cost(c_prev: u8, c: u8, c_next: u8) -> i32 {
    let class_c = character_class(c_prev, c);
    if class_c == CCLASS_SILENT {
        return 1;
    }
    if c_prev == c {
        return 10;
    }
    if class_c == CCLASS_VOWEL && (c_prev == b'r' || c_next == b'r') {
        return 20;
    }
    let class_cprev = character_class(c_prev, c_prev);
    if class_c == class_cprev {
        if class_c == CCLASS_VOWEL {
            return 15;
        }
        return 50;
    }
    100
}

/// `FINAL_INS_COST_DIV`
const FINAL_INS_COST_DIV: i32 = 4;

/// `substituteCost`
fn substitute_cost(c_prev: u8, c_from: u8, c_to: u8) -> i32 {
    if c_from == c_to {
        return 0;
    }
    if c_from == (c_to ^ 0x20) && c_to.is_ascii_alphabetic() {
        return 0;
    }
    let class_from = character_class(c_prev, c_from);
    let class_to = character_class(c_prev, c_to);
    if class_from == class_to {
        return 40;
    }
    if (CCLASS_B..=CCLASS_Y).contains(&class_from) && (CCLASS_B..=CCLASS_Y).contains(&class_to) {
        return 75;
    }
    100
}

/// `editdist1`: the cost of turning `a` into `b` (both up to a NUL), and
/// for a pattern ending in `*` the bytes of `b` its prefix matched; or -1
/// (NULL), -2 (not ASCII) or -4 (too long).
fn editdist1(a: Option<&[u8]>, b: Option<&[u8]>, mut pn_match: Option<&mut i32>) -> i32 {
    let (Some(a), Some(b)) = (a, b) else {
        return -1;
    };
    let (mut a, mut b) = (cstr(a), cstr(b));
    let mut dc: u8 = 0;
    let mut n_match = 0;
    while !a.is_empty() && !b.is_empty() && a[0] == b[0] {
        dc = a[0];
        a = &a[1..];
        b = &b[1..];
        n_match += 1;
    }
    if let Some(p) = pn_match.as_deref_mut() {
        *p = n_match;
    }
    if a.is_empty() && b.is_empty() {
        return 0;
    }
    if a.iter().any(|&c| c & 0x80 != 0) {
        return -2;
    }
    if a.len() >= 100_000 {
        return -4;
    }
    if b.iter().any(|&c| c & 0x80 != 0) {
        return -2;
    }
    if b.len() >= 100_000 {
        return -4;
    }
    let at = |z: &[u8], i: usize| z.get(i).copied().unwrap_or(0);
    let (n_a, n_b) = (a.len(), b.len());
    if n_a == 0 {
        let mut prev = dc;
        let mut res = 0;
        for x in 0..n_b {
            res += insert_or_delete_cost(prev, b[x], at(b, x + 1)) / FINAL_INS_COST_DIV;
            prev = b[x];
        }
        return res;
    }
    if n_b == 0 {
        let mut prev = dc;
        let mut res = 0;
        for x in 0..n_a {
            res += insert_or_delete_cost(prev, a[x], at(a, x + 1));
            prev = a[x];
        }
        return res;
    }
    if a == b"*" {
        return 0;
    }
    let mut m = vec![0i32; n_b + 1];
    let mut cx = vec![0u8; n_b + 1];
    cx[0] = dc;
    let mut c_bprev = dc;
    for xb in 1..=n_b {
        let c_b = b[xb - 1];
        cx[xb] = c_b;
        m[xb] = m[xb - 1] + insert_or_delete_cost(c_bprev, c_b, at(b, xb));
        c_bprev = c_b;
    }
    let mut c_aprev = dc;
    let mut c_a = 0u8;
    for xa in 1..=n_a {
        let last_a = xa == n_a;
        c_a = a[xa - 1];
        let c_anext = at(a, xa);
        if c_a == b'*' && last_a {
            break;
        }
        let mut d = m[0];
        m[0] = d + insert_or_delete_cost(c_aprev, c_a, c_anext);
        for xb in 1..=n_b {
            let c_b = b[xb - 1];
            let c_bnext = at(b, xb);
            let mut ins = insert_or_delete_cost(cx[xb - 1], c_b, c_bnext);
            if last_a {
                ins /= FINAL_INS_COST_DIV;
            }
            let del = insert_or_delete_cost(cx[xb], c_a, c_bnext);
            let sub = substitute_cost(cx[xb - 1], c_a, c_b);
            let mut total = ins + m[xb - 1];
            let mut ncx = c_b;
            if del + m[xb] < total {
                total = del + m[xb];
                ncx = c_a;
            }
            if sub + d < total {
                total = sub + d;
            }
            d = m[xb];
            m[xb] = total;
            cx[xb] = ncx;
        }
        c_aprev = c_a;
    }
    if c_a == b'*' {
        let mut res = m[1];
        for (xb, &v) in m.iter().enumerate().skip(1) {
            if v < res {
                res = v;
                if let Some(p) = pn_match.as_deref_mut() {
                    *p = xb as i32 + n_match;
                }
            }
        }
        res
    } else {
        m[n_b]
    }
}

/// `editdistSqlFunc`: `spellfix1_editdist(A, B)`
fn editdist_func(ctx: &mut FuncContext<'_>, args: &mut [Mem]) {
    let a = args[0].value_text(Encoding::Utf8).map(<[u8]>::to_vec);
    let b = args[1].value_text(Encoding::Utf8).map(<[u8]>::to_vec);
    match editdist1(a.as_deref(), b.as_deref(), None) {
        -3 => ctx.result_error_nomem(),
        -4 => ctx.result_error_toobig(),
        -2 => ctx.result_error(b"non-ASCII input to editdist()"),
        r if r < 0 => ctx.result_error(b"NULL input to editdist()"),
        r => ctx.result_int(i64::from(r)),
    }
}

// ---------------------------------------------------------------------
// editdist3: edit distance with configurable costs.
// ---------------------------------------------------------------------

/// `EditDist3Cost`
#[derive(Clone)]
struct Cost {
    from: Vec<u8>,
    to: Vec<u8>,
    cost: u16,
}

impl Cost {
    /// `a[i]`: the FROM bytes then the TO bytes (0 past them).
    fn a(&self, i: usize) -> u8 {
        if i < self.from.len() {
            self.from[i]
        } else {
            self.to.get(i - self.from.len()).copied().unwrap_or(0)
        }
    }
}

/// `EditDist3Lang`
#[derive(Clone)]
struct Lang {
    i_lang: i32,
    ins_cost: i32,
    del_cost: i32,
    sub_cost: i32,
    /// In order of FROM.
    costs: Vec<Cost>,
}

/// `editDist3Lang`: the default costs.
fn default_lang() -> Lang {
    Lang {
        i_lang: 0,
        ins_cost: 100,
        del_cost: 100,
        sub_cost: 150,
        costs: Vec::new(),
    }
}

/// `EditDist3Config`
#[derive(Clone, Default)]
struct Config {
    langs: Vec<Lang>,
}

impl Config {
    /// `editDist3FindLang`
    fn find_lang(&self, i_lang: i32) -> Lang {
        self.langs
            .iter()
            .find(|l| l.i_lang == i_lang)
            .cloned()
            .unwrap_or_else(default_lang)
    }
}

/// `editDist3CostCompare`
fn cost_compare(a: &Cost, b: &Cost) -> i32 {
    let n = a.from.len().min(b.from.len());
    let rc = strncmp(&a.from, &b.from, n);
    if rc != 0 {
        rc
    } else {
        a.from.len() as i32 - b.from.len() as i32
    }
}

/// `editDist3CostMerge`
fn cost_merge(a: Vec<Cost>, b: Vec<Cost>) -> Vec<Cost> {
    let mut out = Vec::with_capacity(a.len() + b.len());
    let (mut a, mut b) = (a.into_iter().peekable(), b.into_iter().peekable());
    while let (Some(x), Some(y)) = (a.peek(), b.peek()) {
        if cost_compare(x, y) <= 0 {
            out.extend(a.next());
        } else {
            out.extend(b.next());
        }
    }
    out.extend(a);
    out.extend(b);
    out
}

/// `editDist3CostSort`: `list` is C's linked list (newest first).
fn cost_sort(list: Vec<Cost>) -> Vec<Cost> {
    let mut ap: Vec<Vec<Cost>> = vec![Vec::new(); 2];
    let mut mx = 0;
    for c in list {
        let mut p = vec![c];
        let mut i = 0;
        while !ap[i].is_empty() {
            p = cost_merge(std::mem::take(&mut ap[i]), p);
            i += 1;
        }
        ap[i] = p;
        if i > mx {
            mx = i;
            if ap.len() <= i + 1 {
                ap.resize(i + 2, Vec::new());
            }
        }
    }
    let mut p = Vec::new();
    for a in ap.into_iter().take(mx + 1) {
        if !a.is_empty() {
            p = cost_merge(p, a);
        }
    }
    p
}

/// `editDist3ConfigLoad`: the costs of table `table`.  On error the
/// configuration is left empty if it was cleared.
fn config_load(
    cfg: &mut Config,
    db: &mut Connection,
    table: Option<&[u8]>,
) -> Result<(), ErrorCode> {
    let sql = mprintf(
        b"SELECT iLang, cFrom, cTo, iCost FROM \"%w\" WHERE iLang>=0 ORDER BY iLang",
        &[Arg::Str(table.map(cstr))],
    )
    .unwrap_or_default();
    let mut st = match db.prepare_v2(&sql) {
        Ok((Some(st), _)) => st,
        Ok((None, _)) => return Ok(()),
        Err(rc) => return Err(rc),
    };
    cfg.langs.clear();
    let mut lists: Vec<Vec<Cost>> = Vec::new();
    let mut i_lang_prev = -9999;
    while let Ok(Step::Row) = st.step(db) {
        let i_lang = st.column_int(db, 0);
        let from = st.column_text(db, 1).unwrap_or_default();
        let to = st.column_text(db, 2).unwrap_or_default();
        let i_cost = st.column_int(db, 3);
        if from.len() > 100 || to.len() > 100 || !(0..10000).contains(&i_cost) {
            continue;
        }
        if cfg.langs.is_empty() || i_lang != i_lang_prev {
            cfg.langs.push(Lang {
                i_lang,
                ..default_lang()
            });
            lists.push(Vec::new());
            i_lang_prev = i_lang;
        }
        let lang = cfg.langs.last_mut().expect("a language");
        if from.len() == 1 && from[0] == b'?' && to.is_empty() {
            lang.del_cost = i_cost;
        } else if from.is_empty() && to.len() == 1 && to[0] == b'?' {
            lang.ins_cost = i_cost;
        } else if from.len() == 1 && to.len() == 1 && from[0] == b'?' && to[0] == b'?' {
            lang.sub_cost = i_cost;
        } else {
            lists.last_mut().expect("a list").push(Cost {
                from,
                to,
                cost: i_cost as u16,
            });
        }
    }
    let rc = st.finalize(db);
    if rc != ErrorCode::OK {
        return Err(rc);
    }
    for (lang, mut list) in cfg.langs.iter_mut().zip(lists) {
        list.reverse();
        lang.costs = cost_sort(list);
    }
    Ok(())
}

/// `utf8Len`
fn utf8_len(c: u8, n: usize) -> usize {
    let len = if c <= 0x7f {
        1
    } else if c & 0xe0 == 0xc0 {
        2
    } else if c & 0xf0 == 0xe0 {
        3
    } else {
        4
    };
    len.min(n)
}

/// `matchTo`
fn match_to(p: &Cost, z: &[u8]) -> bool {
    if p.a(p.from.len()) != z[0] {
        return false;
    }
    if p.to.len() > z.len() {
        return false;
    }
    strncmp(&p.to, z, p.to.len()) == 0
}

/// `matchFrom`
fn match_from(p: &Cost, z: &[u8]) -> bool {
    if !p.from.is_empty() {
        if p.from[0] != z[0] {
            return false;
        }
        if strncmp(&p.from, z, p.from.len()) != 0 {
            return false;
        }
    }
    true
}

/// `EditDist3From`
#[derive(Default, Clone)]
struct FromChar {
    n_byte: usize,
    /// Costs (by index) of substitutions here.
    subst: Vec<usize>,
    /// Costs (by index) of deletions here.
    del: Vec<usize>,
}

/// `EditDist3FromString`
struct FromString {
    z: Vec<u8>,
    is_prefix: bool,
    a: Vec<FromChar>,
}

impl FromString {
    /// `editDist3FromStringNew`
    fn new(lang: &Lang, z: &[u8]) -> FromString {
        let mut z = z.to_vec();
        let mut is_prefix = false;
        if z.last() == Some(&b'*') {
            is_prefix = true;
            z.pop();
        }
        let n = z.len();
        let mut a = vec![FromChar::default(); n];
        for i in 0..n {
            a[i].n_byte = utf8_len(z[i], n - i);
            for (k, p) in lang.costs.iter().enumerate() {
                if i + p.from.len() > n || !match_from(p, &z[i..]) {
                    continue;
                }
                if p.to.is_empty() {
                    a[i].del.push(k);
                } else {
                    a[i].subst.push(k);
                }
            }
        }
        FromString { z, is_prefix, a }
    }

    /// `matchFromTo`
    fn match_from_to(&self, n1: usize, z2: &[u8]) -> bool {
        let b1 = self.a[n1].n_byte;
        if b1 > z2.len() {
            return false;
        }
        if self.z[n1] != z2[0] {
            return false;
        }
        strncmp(&self.z[n1..], z2, b1) == 0
    }
}

/// `updateCost`
fn update_cost(m: &mut [u32], i: usize, j: usize, cost: i32) {
    let b = m[j].wrapping_add(cost as u32);
    if b < m[i] {
        m[i] = b;
    }
}

/// `editDist3Core`: the distance, and the characters of `z2` matched;
/// or -2 if too long.
fn editdist3_core(f: &FromString, z2: &[u8], lang: &Lang) -> (i32, i32) {
    let n2 = z2.len();
    let fn_ = f.z.len();
    if n2 > 10000 || fn_ > 10000 {
        return (-2, 0);
    }
    // The insertion costs at each byte of the TO string.
    let mut a2: Vec<(usize, Vec<usize>)> = Vec::with_capacity(n2);
    for i2 in 0..n2 {
        let mut ins = Vec::new();
        for (k, p) in lang.costs.iter().enumerate() {
            if !p.from.is_empty() {
                break;
            }
            if i2 + p.to.len() > n2 {
                continue;
            }
            // (C compares these as signed chars.)
            if (p.a(0) as i8) > (z2[i2] as i8) {
                break;
            }
            if !match_to(p, &z2[i2..]) {
                continue;
            }
            ins.push(k);
        }
        a2.push((utf8_len(z2[i2], n2 - i2), ins));
    }
    let sz_row = fn_ + 1;
    let mut m = vec![0x0101_0101u32; (n2 + 1) * sz_row];
    m[0] = 0;
    let mut i1 = 0;
    while i1 < fn_ {
        let b1 = f.a[i1].n_byte;
        update_cost(&mut m, i1 + b1, i1, lang.del_cost);
        for &k in &f.a[i1].del {
            let p = &lang.costs[k];
            update_cost(&mut m, i1 + p.from.len(), i1, i32::from(p.cost));
        }
        i1 += b1;
    }
    let mut i2 = 0;
    while i2 < n2 {
        let b2 = a2[i2].0;
        let rx = sz_row * (i2 + b2);
        let rxp = sz_row * i2;
        update_cost(&mut m, rx, rxp, lang.ins_cost);
        for &k in &a2[i2].1 {
            let p = &lang.costs[k];
            update_cost(&mut m, sz_row * (i2 + p.to.len()), rxp, i32::from(p.cost));
        }
        let mut i1 = 0;
        while i1 < fn_ {
            let b1 = f.a[i1].n_byte;
            let cxp = rx + i1;
            let cx = cxp + b1;
            let cxd = rxp + i1;
            let cxu = cxd + b1;
            update_cost(&mut m, cx, cxp, lang.del_cost);
            for &k in &f.a[i1].del {
                let p = &lang.costs[k];
                update_cost(&mut m, cxp + p.from.len(), cxp, i32::from(p.cost));
            }
            update_cost(&mut m, cx, cxu, lang.ins_cost);
            if f.match_from_to(i1, &z2[i2..]) {
                update_cost(&mut m, cx, cxd, 0);
            }
            update_cost(&mut m, cx, cxd, lang.sub_cost);
            for &k in &f.a[i1].subst {
                let p = &lang.costs[k];
                if match_to(p, &z2[i2..]) {
                    update_cost(
                        &mut m,
                        cxd + p.from.len() + sz_row * p.to.len(),
                        cxd,
                        i32::from(p.cost),
                    );
                }
            }
            i1 += b1;
        }
        i2 += b2;
    }
    let mut res = m[sz_row * (n2 + 1) - 1] as i32;
    let mut n = n2;
    if f.is_prefix {
        for i2 in 1..=n2 {
            let b = m[sz_row * i2 - 1] as i32;
            if b <= res {
                res = b;
                n = i2 - 1;
            }
        }
    }
    let n_extra = z2[..n].iter().filter(|&&c| c & 0xc0 == 0x80).count();
    (res, (n - n_extra) as i32)
}

/// `editDist3SqlFunc`: `editdist3(TABLE)` loads the costs; `editdist3(A,
/// B [, LANG])` is the distance from A to B.
fn editdist3_func(cfg: &Mutex<Config>, db: &mut Connection, args: &mut [Mem]) -> ConnFnResult {
    let mut cfg = cfg
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if args.len() == 1 {
        let t = args[0].value_text(Encoding::Utf8).map(<[u8]>::to_vec);
        return match config_load(&mut cfg, db, t.as_deref()) {
            Ok(()) => Ok(Mem::null()),
            Err(rc) => Err((rc, rc.errstr().as_bytes().to_vec())),
        };
    }
    let a = args[0].value_text(Encoding::Utf8).map(<[u8]>::to_vec);
    let b = args[1]
        .value_text(Encoding::Utf8)
        .map(<[u8]>::to_vec)
        .unwrap_or_default();
    let i_lang = if args.len() == 3 {
        args[2].int_value() as i32
    } else {
        0
    };
    let lang = cfg.find_lang(i_lang);
    let Some(a) = a else {
        return Err((ErrorCode::NOMEM, b"out of memory".to_vec()));
    };
    let from = FromString::new(&lang, &a);
    match editdist3_core(&from, &b, &lang).0 {
        -2 => Err((ErrorCode::TOOBIG, b"string or blob too big".to_vec())),
        d => Ok(Mem::from_int(i64::from(d))),
    }
}

// ---------------------------------------------------------------------
// Transliteration
// ---------------------------------------------------------------------

/// `sqlite3Utf8Trans1`
const UTF8_TRANS1: [u8; 64] = [
    0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x0e, 0x0f,
    0x10, 0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17, 0x18, 0x19, 0x1a, 0x1b, 0x1c, 0x1d, 0x1e, 0x1f,
    0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x0e, 0x0f,
    0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x00, 0x01, 0x02, 0x03, 0x00, 0x01, 0x00, 0x00,
];

/// `utf8Read`: the first character of `z` and its size.
fn utf8_read(z: &[u8]) -> (i32, usize) {
    if z.is_empty() {
        return (0, 0);
    }
    let mut c = i32::from(z[0]);
    let mut i = 1;
    if c >= 0xc0 {
        c = i32::from(UTF8_TRANS1[(c - 0xc0) as usize]);
        while i < z.len() && z[i] & 0xc0 == 0x80 {
            c = (c << 6) + i32::from(0x3f & z[i]);
            i += 1;
        }
    }
    (c, i)
}

/// `utf8Charlen`
fn utf8_charlen(z: &[u8]) -> i32 {
    let mut i = 0;
    let mut n = 0;
    while i < z.len() {
        i += utf8_read(&z[i..]).1;
        n += 1;
    }
    n
}

/// The transliteration of character `c`.
fn find_translit(c: i32) -> Option<&'static [u8; 4]> {
    let c = u16::try_from(c).ok()?;
    TRANSLIT
        .binary_search_by_key(&c, |t| t.0)
        .ok()
        .map(|i| &TRANSLIT[i].1)
}

/// `transliterate`: `z` in ASCII (up to a NUL, as C's result).
fn transliterate(z: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(z.len());
    let mut z = z;
    while !z.is_empty() {
        let (c, sz) = utf8_read(z);
        z = &z[sz..];
        if c <= 127 {
            out.push(c as u8);
        } else if let Some(t) = find_translit(c) {
            out.push(t[0]);
            for &x in &t[1..] {
                if x == 0 {
                    break;
                }
                out.push(x);
            }
        } else {
            out.push(b'?');
        }
    }
    cstr(&out).to_vec()
}

/// `translen_to_charlen`
fn translen_to_charlen(z: &[u8], n_trans: i32) -> i32 {
    let (mut i, mut n_out, mut n_char) = (0, 0, 0);
    while i < z.len() && n_out < n_trans {
        let (c, sz) = utf8_read(&z[i..]);
        i += sz;
        n_out += 1;
        if c >= 128 {
            if let Some(t) = find_translit(c) {
                n_out += t[1..].iter().take_while(|&&x| x != 0).count() as i32;
            }
        }
        n_char += 1;
    }
    n_char
}

/// `transliterateSqlFunc`: `spellfix1_translit(X)`
fn translit_func(ctx: &mut FuncContext<'_>, args: &mut [Mem]) {
    let z = args[0]
        .value_text(Encoding::Utf8)
        .map(<[u8]>::to_vec)
        .unwrap_or_default();
    ctx.result_text(&transliterate(&z));
}

/// `scriptCodeSqlFunc`: `spellfix1_scriptcode(X)`
fn scriptcode_func(ctx: &mut FuncContext<'_>, args: &mut [Mem]) {
    const LATIN: i32 = 1;
    const CYRILLIC: i32 = 2;
    const GREEK: i32 = 4;
    const HEBREW: i32 = 8;
    const ARABIC: i32 = 16;
    let z = args[0]
        .value_text(Encoding::Utf8)
        .map(<[u8]>::to_vec)
        .unwrap_or_default();
    let mut z = &z[..];
    let mut mask = 0;
    let mut seen_digit = false;
    while !z.is_empty() {
        let (c, sz) = utf8_read(z);
        z = &z[sz..];
        if c < 0x02af {
            if c >= 0x80 || MID_CLASS[(c & 0x7f) as usize] < CCLASS_DIGIT {
                mask |= LATIN;
            } else if (i32::from(b'0')..=i32::from(b'9')).contains(&c) {
                seen_digit = true;
            }
        } else if (0x0400..=0x04ff).contains(&c) {
            mask |= CYRILLIC;
        } else if (0x0386..=0x03ce).contains(&c) {
            mask |= GREEK;
        } else if (0x0590..=0x05ff).contains(&c) {
            mask |= HEBREW;
        } else if (0x0600..=0x06ff).contains(&c) {
            mask |= ARABIC;
        }
    }
    if mask == 0 && seen_digit {
        mask = LATIN;
    }
    let res = match mask {
        0 => 999,
        LATIN => 215,
        CYRILLIC => 220,
        GREEK => 200,
        HEBREW => 125,
        ARABIC => 160,
        _ => 998,
    };
    ctx.result_int(res);
}

// ---------------------------------------------------------------------
// The spellfix1 virtual table
// ---------------------------------------------------------------------

/// `SPELLFIX_MX_HASH`
const MX_HASH: usize = 32;

const COL_WORD: i32 = 0;
const COL_RANK: i32 = 1;
const COL_DISTANCE: i32 = 2;
const COL_LANGID: i32 = 3;
const COL_SCORE: i32 = 4;
const COL_MATCHLEN: i32 = 5;
const COL_PHONEHASH: i32 = 6;
const COL_TOP: i32 = 7;
const COL_SCOPE: i32 = 8;
const COL_SRCHCNT: i32 = 9;
const COL_SOUNDSLIKE: i32 = 10;
const COL_COMMAND: i32 = 11;

const IDX_MATCH: i32 = 0x01;
const IDX_LANGID: i32 = 0x02;
const IDX_TOP: i32 = 0x04;
const IDX_SCOPE: i32 = 0x08;
const IDX_DISTLT: i32 = 0x10;
const IDX_DISTLE: i32 = 0x20;
const IDX_ROWID: i32 = 0x40;
const IDX_DIST: i32 = 0x30;

/// `spellfix1_vtab` (what the cursors share with the table).
struct Shared {
    db_name: Vec<u8>,
    table_name: Vec<u8>,
    /// `zCostTable`
    cost_table: Option<Vec<u8>>,
    /// `pConfig3`: the costs, once loaded.
    config3: Option<Config>,
}

fn lock(m: &Mutex<Shared>) -> MutexGuard<'_, Shared> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// `spellfix1DbExec`
fn db_exec(db: &mut Connection, fmt: &[u8], args: &[Arg<'_>]) -> Result<(), ErrorCode> {
    let sql = mprintf(fmt, args).unwrap_or_default();
    db.exec(&sql, None).map_err(|(rc, _)| rc)
}

/// `spellfix1Dequote`
fn spellfix_dequote(z: &[u8]) -> Vec<u8> {
    let z = cstr(z);
    let start = z.iter().take_while(|&&c| is_space(c)).count();
    let mut out = z[start..].to_vec();
    while out.last().is_some_and(|&c| is_space(c)) {
        out.pop();
    }
    let Some(&c) = out.first() else { return out };
    if c == b'\'' || c == b'"' {
        let mut r = Vec::new();
        let mut i = 1;
        while i < out.len() {
            r.push(out[i]);
            if out[i] == c {
                if out.get(i + 1) == Some(&c) {
                    i += 1;
                } else {
                    r.pop();
                    return r;
                }
            }
            i += 1;
        }
        return r;
    }
    out
}

struct Spellfix;

struct Table(Arc<Mutex<Shared>>);

/// `spellfix1_row`
#[derive(Clone, Default)]
struct Row {
    rowid: i64,
    word: Vec<u8>,
    rank: i32,
    distance: i32,
    score: i32,
    matchlen: i32,
    hash: Vec<u8>,
}

/// `spellfix1_cursor`
struct Cursor {
    vtab: Arc<Mutex<Shared>>,
    /// `zPattern`
    pattern: Option<Vec<u8>>,
    idx_num: i32,
    /// `a` (its length is `nRow`), and `nAlloc`.
    rows: Vec<Row>,
    n_alloc: usize,
    /// `iRow` (-1 on a full scan with a row).
    i_row: i64,
    i_lang: i32,
    i_top: i32,
    i_scope: i32,
    n_search: i32,
    /// `pFullScan`
    full_scan: Option<Statement>,
}

impl Spellfix {
    /// `spellfix1Init`
    fn init(
        &self,
        db: &mut Connection,
        args: &[Vec<u8>],
        is_create: bool,
    ) -> VtabResult<Box<dyn VTab>> {
        let db_name = cstr(&args[1]).to_vec();
        let table_name = cstr(&args[2]).to_vec();
        db.vtab_config(config::INNOCUOUS, 0);
        let rc = db.declare_vtab(
            "CREATE TABLE x(word,rank,distance,langid, score, matchlen, phonehash HIDDEN, \
top HIDDEN, scope HIDDEN, srchcnt HIDDEN, soundslike HIDDEN, command HIDDEN)",
        );
        if rc != ErrorCode::OK {
            return Err(VtabError::code(rc));
        }
        if is_create {
            let (d, t) = (Arg::from(&db_name[..]), Arg::from(&table_name[..]));
            db_exec(
                db,
                b"CREATE TABLE IF NOT EXISTS \"%w\".\"%w_vocab\"(\n  id INTEGER PRIMARY KEY,\n  rank INT,\n  \
langid INT,\n  word TEXT,\n  k1 TEXT,\n  k2 TEXT\n);\n",
                &[d, t],
            )
            .map_err(VtabError::code)?;
            let (d, t) = (Arg::from(&db_name[..]), Arg::from(&table_name[..]));
            db_exec(
                db,
                b"CREATE INDEX IF NOT EXISTS \"%w\".\"%w_vocab_index_langid_k2\" ON \"%w_vocab\"(langid,k2);",
                &[d, t, Arg::from(&table_name[..])],
            )
            .map_err(VtabError::code)?;
        }
        let mut cost_table = None;
        for a in &args[3..] {
            let a = cstr(a);
            if a.starts_with(b"edit_cost_table=") && cost_table.is_none() {
                cost_table = Some(spellfix_dequote(&a[16..]));
                continue;
            }
            let mut m = b"bad argument to spellfix1(): \"".to_vec();
            m.extend_from_slice(a);
            m.push(b'"');
            return Err(VtabError::new(ErrorCode::ERROR, m));
        }
        Ok(Box::new(Table(Arc::new(Mutex::new(Shared {
            db_name,
            table_name,
            cost_table,
            config3: None,
        })))))
    }
}

impl Module for Spellfix {
    fn connect(&self, db: &mut Connection, args: &[Vec<u8>]) -> VtabResult<Box<dyn VTab>> {
        self.init(db, args, false)
    }
    fn create(&self, db: &mut Connection, args: &[Vec<u8>]) -> VtabResult<Box<dyn VTab>> {
        self.init(db, args, true)
    }
    fn create_kind(&self) -> CreateKind {
        CreateKind::Separate
    }
}

impl VTab for Table {
    /// `spellfix1BestIndex`
    fn best_index(&mut self, p: &mut IndexInfo) -> VtabResult<()> {
        let mut plan = 0;
        let (mut lang_t, mut top_t, mut scope_t, mut dist_t, mut rowid_t) = (0, 0, 0, 0, 0);
        for i in 0..p.constraints.len() {
            let c = &p.constraints[i];
            if !c.usable {
                continue;
            }
            let (col, o) = (c.i_column, c.op);
            if plan & IDX_MATCH == 0 && col == COL_WORD && o == op::MATCH {
                plan |= IDX_MATCH;
                p.usage[i].argv_index = 1;
                p.usage[i].omit = true;
            }
            if plan & IDX_LANGID == 0 && col == COL_LANGID && o == op::EQ {
                plan |= IDX_LANGID;
                lang_t = i;
            }
            if plan & IDX_TOP == 0 && col == COL_TOP && o == op::EQ {
                plan |= IDX_TOP;
                top_t = i;
            }
            if plan & IDX_SCOPE == 0 && col == COL_SCOPE && o == op::EQ {
                plan |= IDX_SCOPE;
                scope_t = i;
            }
            if plan & IDX_DIST == 0 && col == COL_DISTANCE && matches!(o, op::LT | op::LE) {
                plan |= if o == op::LT { IDX_DISTLT } else { IDX_DISTLE };
                dist_t = i;
            }
            if plan & IDX_ROWID == 0 && col < 0 && o == op::EQ {
                plan |= IDX_ROWID;
                rowid_t = i;
            }
        }
        if plan & IDX_MATCH != 0 {
            let mut idx = 2;
            p.idx_num = plan;
            if p.order_by.len() == 1 && p.order_by[0].i_column == COL_SCORE && !p.order_by[0].desc {
                p.order_by_consumed = true;
            }
            for (bit, t) in [
                (IDX_LANGID, lang_t),
                (IDX_TOP, top_t),
                (IDX_SCOPE, scope_t),
                (IDX_DIST, dist_t),
            ] {
                if plan & bit != 0 {
                    p.usage[t].argv_index = idx;
                    idx += 1;
                    p.usage[t].omit = true;
                }
            }
            p.estimated_cost = 1e5;
        } else if plan & IDX_ROWID != 0 {
            p.idx_num = IDX_ROWID;
            p.usage[rowid_t].argv_index = 1;
            p.usage[rowid_t].omit = true;
            p.estimated_cost = 5.0;
        } else {
            p.idx_num = 0;
            p.estimated_cost = 1e50;
        }
        Ok(())
    }

    fn open(&mut self) -> VtabResult<Box<dyn VTabCursor>> {
        Ok(Box::new(Cursor {
            vtab: self.0.clone(),
            pattern: None,
            idx_num: 0,
            rows: Vec::new(),
            n_alloc: 0,
            i_row: 0,
            i_lang: 0,
            i_top: 0,
            i_scope: 0,
            n_search: 0,
            full_scan: None,
        }))
    }

    /// `spellfix1Destroy`
    fn destroy(&mut self, db: &mut Connection) -> VtabResult<()> {
        let s = lock(&self.0);
        let (d, t) = (s.db_name.clone(), s.table_name.clone());
        drop(s);
        db_exec(
            db,
            b"DROP TABLE IF EXISTS \"%w\".\"%w_vocab\"",
            &[Arg::from(&d[..]), Arg::from(&t[..])],
        )
        .map_err(VtabError::code)
    }

    fn writable(&self) -> bool {
        true
    }

    /// `spellfix1Update`
    fn update(&mut self, db: &mut Connection, argv: &mut [Mem]) -> VtabResult<i64> {
        let mut s = lock(&self.0);
        let (dn, tn) = (s.db_name.clone(), s.table_name.clone());
        let (d, t) = (Arg::from(&dn[..]), Arg::from(&tn[..]));
        if argv.len() == 1 {
            let rowid = argv[0].int_value();
            drop(s);
            db_exec(
                db,
                b"DELETE FROM \"%w\".\"%w_vocab\"  WHERE id=%lld",
                &[d, t, Arg::Int(rowid)],
            )
            .map_err(VtabError::code)?;
            return Ok(rowid);
        }
        let arg = |i: i32| (i + 2) as usize;
        let word = argv[arg(COL_WORD)]
            .value_text(Encoding::Utf8)
            .map(<[u8]>::to_vec);
        let i_lang = argv[arg(COL_LANGID)].int_value() as i32;
        let mut i_rank = argv[arg(COL_RANK)].int_value() as i32;
        let soundslike = argv[arg(COL_SOUNDSLIKE)]
            .value_text(Encoding::Utf8)
            .map(<[u8]>::to_vec);
        // spellfix1GetConflict ("FAIL" is done as "ABORT")
        let conflict: &[u8] = match db.vtab_on_conflict() {
            1 => b"ROLLBACK",
            2 => b"IGNORE",
            5 => b"REPLACE",
            _ => b"ABORT",
        };
        let Some(word) = word else {
            let cmd = argv[arg(COL_COMMAND)]
                .value_text(Encoding::Utf8)
                .map(|z| cstr(z).to_vec());
            let Some(cmd) = cmd else {
                let m = format!(
                    "NOT NULL constraint failed: {}.word",
                    String::from_utf8_lossy(&tn)
                );
                return Err(VtabError::new(ErrorCode::CONSTRAINT_NOTNULL, m));
            };
            if cmd == b"reset" {
                s.config3 = None;
                return Ok(0);
            }
            if cmd.starts_with(b"edit_cost_table=") {
                s.config3 = None;
                let c = spellfix_dequote(&cmd[16..]);
                s.cost_table = (!c.is_empty() && !c.eq_ignore_ascii_case(b"null")).then_some(c);
                return Ok(0);
            }
            let m = mprintf(
                b"unknown value for %s.command: \"%w\"",
                &[Arg::from(&tn[..]), Arg::from(&cmd[..])],
            )
            .unwrap_or_default();
            return Err(VtabError::new(ErrorCode::ERROR, m));
        };
        drop(s);
        if i_rank < 1 {
            i_rank = 1;
        }
        let mut k1 = transliterate(soundslike.as_deref().unwrap_or(&word));
        k1.make_ascii_lowercase();
        let k2 = phonetic_hash(&k1);
        let w = cstr(&word);
        if argv[0].value_type() == datatype::NULL {
            if argv[1].value_type() == datatype::NULL {
                db_exec(
                    db,
                    b"INSERT INTO \"%w\".\"%w_vocab\"(rank,langid,word,k1,k2) VALUES(%d,%d,%Q,nullif(%Q,%Q),%Q)",
                    &[d, t, Arg::Int(i_rank.into()), Arg::Int(i_lang.into()), Arg::from(w), Arg::from(&k1[..]), Arg::from(w), Arg::from(&k2[..])],
                )
                .map_err(VtabError::code)?;
            } else {
                let new_rowid = argv[1].int_value();
                db_exec(
                    db,
                    b"INSERT OR %s INTO \"%w\".\"%w_vocab\"(id,rank,langid,word,k1,k2) VALUES(%lld,%d,%d,%Q,nullif(%Q,%Q),%Q)",
                    &[
                        Arg::from(conflict),
                        d,
                        t,
                        Arg::Int(new_rowid),
                        Arg::Int(i_rank.into()),
                        Arg::Int(i_lang.into()),
                        Arg::from(w),
                        Arg::from(&k1[..]),
                        Arg::from(w),
                        Arg::from(&k2[..]),
                    ],
                )
                .map_err(VtabError::code)?;
            }
            Ok(db.last_insert_rowid())
        } else {
            let rowid = argv[0].int_value();
            let new_rowid = argv[1].int_value();
            db_exec(
                db,
                b"UPDATE OR %s \"%w\".\"%w_vocab\" SET id=%lld, rank=%d, langid=%d, word=%Q, k1=nullif(%Q,%Q), k2=%Q WHERE id=%lld",
                &[
                    Arg::from(conflict),
                    d,
                    t,
                    Arg::Int(new_rowid),
                    Arg::Int(i_rank.into()),
                    Arg::Int(i_lang.into()),
                    Arg::from(w),
                    Arg::from(&k1[..]),
                    Arg::from(w),
                    Arg::from(&k2[..]),
                    Arg::Int(rowid),
                ],
            )
            .map_err(VtabError::code)?;
            Ok(new_rowid)
        }
    }

    fn renamable(&self) -> bool {
        true
    }

    /// `spellfix1Rename`
    fn rename(&mut self, db: &mut Connection, new_name: &[u8]) -> VtabResult<()> {
        let mut s = lock(&self.0);
        let (dn, tn) = (s.db_name.clone(), s.table_name.clone());
        let new_name = cstr(new_name).to_vec();
        db_exec(
            db,
            b"ALTER TABLE \"%w\".\"%w_vocab\" RENAME TO \"%w_vocab\"",
            &[
                Arg::from(&dn[..]),
                Arg::from(&tn[..]),
                Arg::from(&new_name[..]),
            ],
        )
        .map_err(VtabError::code)?;
        s.table_name = new_name;
        Ok(())
    }
}

/// `spellfix1Score`
fn score(distance: i32, mut rank: i32) -> i32 {
    let mut log2 = 0;
    while rank > 0 {
        log2 += 1;
        rank >>= 1;
    }
    distance + 32 - log2
}

/// `MatchQuery`
struct MatchQuery<'a> {
    pattern: &'a [u8],
    match_str3: Option<&'a FromString>,
    lang: Option<&'a Lang>,
    scope: i32,
    max_dist: i32,
    rc: ErrorCode,
}

impl Cursor {
    /// `spellfix1ResetCursor`
    fn reset(&mut self, db: &mut Connection) {
        self.rows.clear();
        self.i_row = 0;
        self.n_search = 0;
        if let Some(st) = self.full_scan.take() {
            st.finalize(db);
        }
    }

    /// `spellfix1RunQuery`
    fn run_query(
        &mut self,
        db: &mut Connection,
        st: &mut Statement,
        p: &mut MatchQuery<'_>,
        query: &[u8],
    ) {
        if p.rc != ErrorCode::OK {
            return;
        }
        let mut class = phonetic_hash(query);
        // (strlen(): the hash has no NULs but may be cut by one in C.)
        class.truncate(cstr(&class).len());
        if class.len() > MX_HASH - 2 {
            class.truncate(MX_HASH - 2);
        }
        let n_class = class.len() as i32;
        let mut scope = p.scope;
        if n_class <= scope {
            scope = if n_class > 2 { n_class - 1 } else { n_class };
        }
        let scope = scope as usize;
        // (memcpy() of iScope bytes from the hash and its terminator.)
        let mut hash1 = class.clone();
        hash1.resize(scope.max(hash1.len()), 0);
        hash1.truncate(scope);
        let hash1 = cstr(&hash1).to_vec();
        let mut hash2 = hash1.clone();
        hash2.push(b'Z');
        st.bind_text(db, 1, &hash1);
        st.bind_text(db, 2, &hash2);
        let (mut worst, mut idx_worst) = (0, 0usize);
        while let Ok(Step::Row) = st.step(db) {
            let mut matchlen = -1;
            let rank = st.column_int(db, 2);
            let dist = if let (Some(m3), Some(lang)) = (p.match_str3, p.lang) {
                let w = st.column_text(db, 1).unwrap_or_default();
                let (d, n) = editdist3_core(m3, &w, lang);
                matchlen = n;
                d
            } else {
                let Some(k1) = st.column_text(db, 3) else {
                    continue;
                };
                editdist1(Some(p.pattern), Some(&k1), None)
            };
            if dist < 0 {
                p.rc = if dist == -4 {
                    ErrorCode::TOOBIG
                } else {
                    ErrorCode::NOMEM
                };
                break;
            }
            self.n_search += 1;
            if p.max_dist >= 0 {
                if dist > p.max_dist {
                    continue;
                }
                if self.rows.len() >= self.n_alloc && self.idx_num & IDX_TOP == 0 {
                    self.n_alloc = self.n_alloc * 2 + 10;
                }
            }
            let sc = score(dist, rank);
            let idx = if self.rows.len() < self.n_alloc {
                self.rows.push(Row::default());
                self.rows.len() - 1
            } else if sc < worst {
                idx_worst
            } else {
                continue;
            };
            let word = st
                .column_text(db, 1)
                .map(|z| cstr(&z).to_vec())
                .unwrap_or_default();
            self.rows[idx] = Row {
                rowid: st.column_int64(db, 0),
                word,
                rank,
                distance: dist,
                score: sc,
                matchlen,
                hash: hash1.clone(),
            };
            if self.rows.len() == self.n_alloc {
                worst = self.rows[0].score;
                idx_worst = 0;
                for (i, r) in self.rows.iter().enumerate().skip(1) {
                    if worst < r.score {
                        worst = r.score;
                        idx_worst = i;
                    }
                }
            }
        }
        let rc = st.reset(db);
        if rc != ErrorCode::OK {
            p.rc = rc;
        }
    }

    /// `spellfix1FilterForMatch`
    fn filter_for_match(&mut self, db: &mut Connection, argv: &mut [Mem]) -> VtabResult<()> {
        let idx_num = self.idx_num;
        let vtab = self.vtab.clone();
        let mut s = lock(&vtab);
        if s.cost_table.is_some() && s.config3.is_none() {
            let mut cfg = Config::default();
            let t = s.cost_table.clone();
            let r = config_load(&mut cfg, db, t.as_deref());
            s.config3 = Some(cfg);
            r.map_err(VtabError::code)?;
        }
        let mut limit = 20;
        let mut i_lang = 0;
        let mut x_scope = 3;
        let mut max_dist = -1;
        let mut idx = 1;
        if idx_num & 2 != 0 {
            i_lang = argv[idx].int_value() as i32;
            idx += 1;
        }
        if idx_num & 4 != 0 {
            limit = (argv[idx].int_value() as i32).max(1);
            idx += 1;
        }
        if idx_num & 8 != 0 {
            x_scope = (argv[idx].int_value() as i32).clamp(1, MX_HASH as i32 - 2);
            idx += 1;
        }
        if idx_num & (16 | 32) != 0 {
            max_dist = argv[idx].int_value() as i32;
            if idx_num & 16 != 0 {
                max_dist -= 1;
            }
            max_dist = max_dist.max(0);
        }
        self.reset(db);
        self.n_alloc = limit as usize;
        let Some(match_this) = argv[0].value_text(Encoding::Utf8).map(<[u8]>::to_vec) else {
            return Ok(());
        };
        let lang = s.config3.as_ref().map(|c| c.find_lang(i_lang));
        drop(s);
        let match_str3 = lang.as_ref().map(|l| FromString::new(l, cstr(&match_this)));
        let pattern = transliterate(&match_this);
        self.pattern = Some(pattern.clone());
        let mut n_pattern = pattern.len();
        if pattern.last() == Some(&b'*') {
            n_pattern -= 1;
        }
        let s = lock(&vtab);
        let sql = mprintf(
            b"SELECT id, word, rank, coalesce(k1,word)  FROM \"%w\".\"%w_vocab\" WHERE langid=%d AND k2>=?1 AND k2<?2",
            &[Arg::from(&s.db_name[..]), Arg::from(&s.table_name[..]), Arg::Int(i_lang.into())],
        )
        .unwrap_or_default();
        drop(s);
        let prep = db.prepare_v2(&sql);
        self.i_lang = i_lang;
        let mut x = MatchQuery {
            pattern: &pattern,
            match_str3: match_str3.as_ref(),
            lang: lang.as_ref(),
            scope: x_scope,
            max_dist,
            rc: ErrorCode::OK,
        };
        match prep {
            Ok((Some(mut st), _)) => {
                self.run_query(db, &mut st, &mut x, &pattern[..n_pattern]);
                st.finalize(db);
            }
            Ok((None, _)) => {}
            Err(rc) => x.rc = rc,
        }
        self.rows.sort_by_key(|r| r.score);
        self.i_top = limit;
        // (C sets iScope from its own local, always 3.)
        self.i_scope = 3;
        if x.rc != ErrorCode::OK {
            return Err(VtabError::code(x.rc));
        }
        Ok(())
    }

    /// `spellfix1FilterForFullScan`
    fn filter_for_full_scan(&mut self, db: &mut Connection, argv: &mut [Mem]) -> VtabResult<()> {
        self.reset(db);
        let s = lock(&self.vtab);
        let w: &[u8] = if self.idx_num & 64 != 0 {
            b" WHERE rowid=?"
        } else {
            b""
        };
        let sql = mprintf(
            b"SELECT word, rank, NULL, langid, id FROM \"%w\".\"%w_vocab\"%s",
            &[
                Arg::from(&s.db_name[..]),
                Arg::from(&s.table_name[..]),
                Arg::from(w),
            ],
        )
        .unwrap_or_default();
        drop(s);
        self.rows.clear();
        self.i_row = 0;
        let mut st = match db.prepare_v2(&sql) {
            Ok((Some(st), _)) => st,
            Ok((None, _)) => return Ok(()),
            Err(rc) => return Err(VtabError::code(rc)),
        };
        if self.idx_num & 64 != 0 {
            let rc = st.bind_value(db, 1, &argv[0]);
            if rc != ErrorCode::OK {
                self.full_scan = Some(st);
                return Err(VtabError::code(rc));
            }
        }
        let r = st.step(db);
        self.full_scan = Some(st);
        match r {
            Ok(Step::Row) => {
                self.i_row = -1;
                Ok(())
            }
            Ok(_) => Ok(()),
            Err(rc) => Err(VtabError::code(rc)),
        }
    }

    fn row(&self) -> &Row {
        &self.rows[self.i_row as usize]
    }
}

impl VTabCursor for Cursor {
    /// `spellfix1Filter`
    fn filter(
        &mut self,
        db: &mut Connection,
        idx_num: i32,
        _s: Option<&[u8]>,
        args: &mut [Mem],
    ) -> VtabResult<()> {
        self.idx_num = idx_num;
        if idx_num & 1 != 0 {
            self.filter_for_match(db, args)
        } else {
            self.filter_for_full_scan(db, args)
        }
    }

    /// `spellfix1Next`
    fn next(&mut self, db: &mut Connection) -> VtabResult<()> {
        let n_row = self.rows.len() as i64;
        if self.i_row < n_row {
            if let Some(st) = self.full_scan.as_mut() {
                match st.step(db) {
                    Ok(Step::Row) => {}
                    Ok(_) => self.i_row = n_row,
                    Err(rc) => {
                        self.i_row = n_row;
                        return Err(VtabError::code(rc));
                    }
                }
            } else {
                self.i_row += 1;
            }
        }
        Ok(())
    }

    fn eof(&self) -> bool {
        self.i_row >= self.rows.len() as i64
    }

    /// `spellfix1Column`
    fn column(&mut self, db: &mut Connection, ctx: &mut FuncContext<'_>, i: i32) -> VtabResult<()> {
        if let Some(st) = self.full_scan.as_mut() {
            if i <= COL_LANGID {
                let v = st.column_value(db, i);
                ctx.result_value(&v);
            }
            return Ok(());
        }
        match i {
            COL_WORD => {
                let w = self.row().word.clone();
                ctx.result_text(&w);
            }
            COL_RANK => ctx.result_int(self.row().rank.into()),
            COL_DISTANCE => ctx.result_int(self.row().distance.into()),
            COL_LANGID => ctx.result_int(self.i_lang.into()),
            COL_SCORE => ctx.result_int(self.row().score.into()),
            COL_MATCHLEN => {
                let mut matchlen = self.row().matchlen;
                if matchlen < 0 {
                    let pattern = self.pattern.clone().unwrap_or_default();
                    let word = self.row().word.clone();
                    if pattern.last() == Some(&b'*') {
                        let t = transliterate(&word);
                        let res = editdist1(Some(&pattern), Some(&t), Some(&mut matchlen));
                        if res < 0 {
                            return Err(VtabError::code(if res == -4 {
                                ErrorCode::TOOBIG
                            } else {
                                ErrorCode::NOMEM
                            }));
                        }
                        matchlen = translen_to_charlen(&word, matchlen);
                    } else {
                        matchlen = utf8_charlen(&word);
                    }
                }
                ctx.result_int(matchlen.into());
            }
            COL_PHONEHASH => {
                let h = self.row().hash.clone();
                ctx.result_text(&h);
            }
            COL_TOP => ctx.result_int(self.i_top.into()),
            COL_SCOPE => ctx.result_int(self.i_scope.into()),
            COL_SRCHCNT => ctx.result_int(self.n_search.into()),
            _ => {}
        }
        Ok(())
    }

    /// `spellfix1Rowid`
    fn rowid(&mut self, db: &mut Connection) -> VtabResult<i64> {
        if let Some(st) = self.full_scan.as_mut() {
            return Ok(st.column_int64(db, 4));
        }
        Ok(self.row().rowid)
    }

    /// `spellfix1Close`
    fn close(&mut self, db: &mut Connection) {
        self.reset(db);
    }
}

/// `sqlite3_spellfix_init` (`spellfix1Register`)
pub(super) fn init(db: &mut Connection) -> ErrorCode {
    let flags = 1 | DETERMINISTIC;
    type F = fn(&mut FuncContext<'_>, &mut [Mem]);
    let funcs: [(&str, i32, F); 4] = [
        ("spellfix1_translit", 1, translit_func),
        ("spellfix1_editdist", 2, editdist_func),
        ("spellfix1_phonehash", 1, phonetic_hash_func),
        ("spellfix1_scriptcode", 1, scriptcode_func),
    ];
    for (name, n, f) in funcs {
        if let Err(rc) = db.create_function(name, n, flags, FuncImpl::Scalar(Arc::new(f)), false) {
            return rc;
        }
    }
    let rc = db.create_module("spellfix1", Some(Arc::new(Spellfix)));
    if rc != ErrorCode::OK {
        return rc;
    }
    // editDist3Install: one configuration for the three forms.
    let cfg = Arc::new(Mutex::new(Config::default()));
    for n in [2, 3, 1] {
        let c = cfg.clone();
        let f = FuncImpl::Connection(Arc::new(move |db: &mut Connection, a: &mut [Mem]| {
            editdist3_func(&c, db, a)
        }));
        let rc = db.create_connection_function_flags("editdist3", n, flags, f);
        if rc != ErrorCode::OK {
            return rc;
        }
    }
    ErrorCode::OK
}
