//! Running VDBE programs against database files, against C (Phase 5
//! step 3b).
//!
//! `tools/golden/vdbe_db_golden.c` builds a database and an attached one
//! with SQL, prints both files, prepares about 100 statement templates
//! (queries over tables and indexes, joins, DISTINCT, IN subqueries,
//! tables with triggers and foreign keys,
//! inserts, upserts, updates, deletes, RETURNING, the transfer
//! optimisation, overflow rows, BEGIN/COMMIT/ROLLBACK, savepoints, pragmas)
//! and prints their programs, then makes 300 executions with random bound
//! values, printing the rows or error, the statement counters, the change
//! counters, the autocommit state and, outside a transaction, a hash of
//! each database file.  Some statements are held part-way through
//! (`hold`, `more`, `release`) while others run, and some scenarios make
//! sorts spill to temporary files.  This test writes the
//! same files, opens them with the port's b-tree, loads the programs into
//! [`Vdbe`]s, makes the same executions and must print the same, so the
//! files stay byte for byte the same as C's.
//!
//! Debugging aids: `VDG_STOP=N` stops after execution N and copies the
//! files to `VDG_DIR` (the C harness takes the same `VDG_STOP`);
//! `VDG_TRACE` prints the attached database's transaction state.

use std::fmt::Write as _;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use sqlite3::btree::{Btree, DbConfig};
use sqlite3::connection::{Connection, Db};
use sqlite3::error::ErrorCode;
use sqlite3::os::{FileName, OpenFlags};
use sqlite3::utf::Encoding;
use sqlite3::vdbe::func::{AggregateFunction, FuncContext, FuncImpl};
use sqlite3::vdbe::mem::datatype;
use sqlite3::vdbe::mem::{flags as mf, CollSeq, Mem};
use sqlite3::vdbe::program::{FuncCtx, FuncDef, SchemaObject, SubProgram, SubRef, SubrtnSig};
use sqlite3::vdbe::record::KeyInfo;
use sqlite3::vdbe::{Op, ReadyParams, Step, Vdbe, P4};
use std::collections::HashMap;

fn unhex(s: &str) -> Vec<u8> {
    if s == "-" || s == "N" {
        return Vec::new();
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

fn hex(a: &[u8]) -> String {
    if a.is_empty() {
        return "-".into();
    }
    a.iter().map(|b| format!("{b:02x}")).collect()
}

fn fnv(a: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in a {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

fn coll(name: &str, enc: Encoding) -> Option<Arc<CollSeq>> {
    match name {
        "-" => None,
        "BINARY" => Some(Arc::new(CollSeq::binary(enc))),
        "NOCASE" => Some(Arc::new(CollSeq::nocase())),
        "RTRIM" => Some(Arc::new(CollSeq::rtrim())),
        x => panic!("collation {x}"),
    }
}

fn parse_op(f: &[&str], enc: Encoding, subs: &HashMap<i32, Arc<SubProgram>>) -> Op {
    let n = |i: usize| f[i].parse::<i32>().unwrap();
    let p4 = match f[6] {
        "none" => P4::NotUsed,
        "int" => P4::Int32(n(7)),
        "str" => {
            if f[7] == "N" {
                P4::NotUsed
            } else {
                P4::Str(unhex(f[7]))
            }
        }
        "coll" => P4::CollSeq(coll(f[7], enc).unwrap()),
        "keyinfo" => {
            let (nk, nx) = (n(7) as u16, n(8) as u16);
            let mut k = KeyInfo::new(enc, nk, nx);
            for i in 0..(nk + nx) as usize {
                let (c, s) = f[9 + i].split_once(':').unwrap();
                k.coll[i] = coll(c, enc);
                k.sort_flags[i] = s.parse().unwrap();
            }
            P4::KeyInfo(Arc::new(k))
        }
        "intarray" => P4::IntArray(
            f[8..8 + n(7) as usize]
                .iter()
                .map(|x| x.parse().unwrap())
                .collect(),
        ),
        "mem" => P4::Mem(Box::new(match f[7] {
            "null" => Mem::null(),
            "int" => Mem::from_int(f[8].parse().unwrap()),
            "real" => Mem::from_real(f64::from_bits(u64::from_str_radix(f[8], 16).unwrap())),
            "text" => Mem::from_text(&unhex(f[8]), enc),
            _ => Mem::from_blob(&unhex(f[8])),
        })),
        "table" => P4::Table(Arc::new(SchemaObject {
            name: f[7].into(),
            has_rowid: f[8] == "1",
        })),
        "index" => P4::Index(Arc::new(SchemaObject {
            name: f[7].into(),
            has_rowid: true,
        })),
        "sig" => P4::SubrtnSig(Box::new(SubrtnSig {
            sel_id: n(7),
            complete: false,
            aff: String::from_utf8(unhex(f[8])).unwrap(),
            i_table: 0,
            i_addr: 0,
            reg_return: 0,
        })),
        "program" => P4::SubProgram(SubRef::new(&subs[&n(7)])),
        "funcdef" => P4::FuncDef(test_func(f[7], n(8))),
        "funcctx" => P4::FuncCtx(Box::new(FuncCtx {
            func: test_func(f[7], n(8)),
            argc: n(9),
            i_op: n(10),
        })),
        x => panic!("p4 {x}"),
    };
    Op {
        opcode: n(1) as u8,
        p1: n(2),
        p2: n(3),
        p3: n(4),
        p4,
        p5: n(5) as u16,
        comment: None,
    }
}

fn value(f: &[&str], enc: Encoding) -> (Mem, usize) {
    let _ = enc;
    match f[0] {
        "int" => (Mem::from_int(f[1].parse().unwrap()), 2),
        "real" => (
            Mem::from_real(f64::from_bits(u64::from_str_radix(f[1], 16).unwrap())),
            2,
        ),
        "text" => (Mem::from_text(&unhex(f[1]), Encoding::Utf8), 2),
        "blob" => (Mem::from_blob(&unhex(f[1])), 2),
        "null" => (Mem::null(), 1),
        "zero" => (Mem::zeroblob(f[1].parse().unwrap()), 2),
        x => panic!("value {x}"),
    }
}

fn pm(m: &Mem, out: &mut String) {
    let f = m.flags & 0x0c3f;
    write!(out, " [{f:x}").unwrap();
    if f & (mf::INT | mf::INT_REAL) != 0 {
        write!(out, " i{}", m.i).unwrap();
    }
    if f & mf::REAL != 0 {
        write!(out, " r{:016x}", m.r.to_bits()).unwrap();
    }
    if f & (mf::STR | mf::BLOB) != 0 {
        write!(out, " z{}", hex(&m.z)).unwrap();
    }
    if f & mf::STR != 0 {
        write!(out, " e{}", m.enc as i32).unwrap();
    }
    if f & mf::ZERO != 0 {
        write!(out, " n{}", m.n_zero).unwrap();
    }
    out.push(']');
}

// ---------------------------------------------------------------------
// The test functions, as the C harness defines them.
// ---------------------------------------------------------------------

/// A C string: the bytes up to the first NUL (`%s`, `strlen`).
fn cstr(z: &[u8]) -> &[u8] {
    &z[..z.iter().position(|&b| b == 0).unwrap_or(z.len())]
}

fn half(c: &mut FuncContext<'_>, a: &mut [Mem]) {
    match a[0].value_type() {
        datatype::NULL => {}
        datatype::INTEGER | datatype::FLOAT => c.result_double(a[0].real_value() / 2.0),
        datatype::TEXT => {
            let mut z = cstr(a[0].value_text(Encoding::Utf8).unwrap_or_default()).to_vec();
            z.extend_from_slice(b"/2");
            c.result_text(&z);
        }
        _ => c.result_error_code(ErrorCode::MISMATCH),
    }
}

fn tag(c: &mut FuncContext<'_>, a: &mut [Mem]) {
    let mut z = a[0]
        .value_text(Encoding::Utf8)
        .map_or(b"null".to_vec(), |x| cstr(x).to_vec());
    z.push(b':');
    z.extend_from_slice(
        &a[1]
            .value_text(Encoding::Utf8)
            .map_or(b"null".to_vec(), |x| cstr(x).to_vec()),
    );
    c.result_text(&z);
}

fn errf(c: &mut FuncContext<'_>, a: &mut [Mem]) {
    let x = a[0].int_value();
    match x {
        13 => c.result_error(b"unlucky 13"),
        7 => c.result_error_code(ErrorCode::CONSTRAINT),
        8 => c.result_error_toobig(),
        9 => {
            c.result_text(b"nine");
            c.result_error_code(ErrorCode::CONSTRAINT);
        }
        _ => c.result_int(x.wrapping_mul(x)),
    }
}

fn aux(c: &mut FuncContext<'_>, _a: &mut [Mem]) {
    if let Some(n) = c.get_auxdata(0).and_then(|d| d.downcast_mut::<i32>()) {
        *n += 1;
        let z = format!("hit {n}");
        c.result_text(z.as_bytes());
    } else {
        c.set_auxdata(0, Box::new(0i32));
        c.result_text(b"miss");
    }
}

#[derive(Debug, Clone, Default)]
struct ISum {
    sum: i64,
    n: i64,
}

struct ISumFn;
impl AggregateFunction for ISumFn {
    fn step(&self, c: &mut FuncContext<'_>, a: &mut [Mem]) {
        let vals: Vec<Option<i64>> = a
            .iter()
            .map(|m| (m.value_type() != datatype::NULL).then(|| m.int_value()))
            .collect();
        let p = c.aggregate_context::<ISum>();
        for v in vals.into_iter().flatten() {
            p.sum = p.sum.wrapping_add(v);
            p.n += 1;
        }
    }
    fn finalize(&self, c: &mut FuncContext<'_>) {
        if let Some(p) = c.existing_aggregate_context::<ISum>() {
            if p.n != 0 {
                let v = p.sum;
                c.result_int(v);
            }
        }
    }
}

#[derive(Debug, Clone, Default)]
struct Cat(Option<Vec<u8>>);

struct CatFn;
impl AggregateFunction for CatFn {
    fn step(&self, c: &mut FuncContext<'_>, a: &mut [Mem]) {
        let x = a[0]
            .value_text(Encoding::Utf8)
            .map_or(b"-".to_vec(), |x| cstr(x).to_vec());
        let p = c.aggregate_context::<Cat>();
        let z = match p.0.take() {
            Some(mut z) => {
                z.push(b',');
                z.extend_from_slice(&x);
                z
            }
            None => x,
        };
        p.0 = Some(z);
    }
    fn inverse(&self, c: &mut FuncContext<'_>, _a: &mut [Mem]) {
        let p = c.aggregate_context::<Cat>();
        let Some(z) = p.0.as_mut() else { return };
        match z.iter().position(|&b| b == b',') {
            None => p.0 = None,
            Some(i) => {
                z.drain(..=i);
            }
        }
    }
    fn value(&self, c: &mut FuncContext<'_>) {
        if let Some(Cat(Some(z))) = c.existing_aggregate_context::<Cat>() {
            let z = z.clone();
            c.result_text(&z);
        }
    }
    fn finalize(&self, c: &mut FuncContext<'_>) {
        self.value(c);
    }
}

struct AerrFn;
impl AggregateFunction for AerrFn {
    fn step(&self, c: &mut FuncContext<'_>, a: &mut [Mem]) {
        let v = a[0].int_value();
        *c.aggregate_context::<i64>() += 1;
        if v == 13 {
            c.result_error(b"step error");
        }
    }
    fn finalize(&self, c: &mut FuncContext<'_>) {
        let n = c.existing_aggregate_context::<i64>().map_or(0, |p| *p);
        if n == 5 {
            c.result_error(b"final error");
        } else {
            c.result_int(n);
        }
    }
}

/// The test function `name` with `n_arg` arguments.
fn test_func(name: &str, n_arg: i32) -> Arc<FuncDef> {
    let imp = match name {
        "half" => FuncImpl::Scalar(Arc::new(half)),
        "tag" => FuncImpl::Scalar(Arc::new(tag)),
        "errf" => FuncImpl::Scalar(Arc::new(errf)),
        "aux" => FuncImpl::Scalar(Arc::new(aux)),
        "isum" => FuncImpl::Aggregate(Arc::new(ISumFn)),
        "cat" => FuncImpl::Aggregate(Arc::new(CatFn)),
        "aerr" => FuncImpl::Aggregate(Arc::new(AerrFn)),
        x => panic!("function {x}"),
    };
    Arc::new(FuncDef {
        name: name.into(),
        n_arg: n_arg as i16,
        func_flags: 0,
        imp,
    })
}

/// A prepared template: what `sqlite3_prepare` would make again.
struct Template {
    ops: Vec<Op>,
    /// The trigger programs the statement owns.
    programs: Vec<Arc<SubProgram>>,
    params: ReadyParams,
    change_cnt_on: bool,
}

impl Template {
    fn prepare(&self) -> Vdbe {
        let mut v = Vdbe::new();
        v.ops = self.ops.clone();
        for p in &self.programs {
            v.link_sub_program(p.clone());
        }
        v.change_cnt_on = self.change_cnt_on;
        v.make_ready(self.params);
        v
    }
}

fn open(path: &Path) -> Btree {
    let mut bt = Btree::open(
        sqlite3::os::vfs_find(None).unwrap(),
        Some(&FileName::new(path.as_os_str().as_bytes())),
        // C's connections have SQLITE_CacheSpill on by default, so a full
        // page cache spills dirty pages to the file mid-transaction.
        DbConfig {
            pager_flags: sqlite3::pager::pager_flags::CACHESPILL,
            ..DbConfig::default()
        },
        0,
        OpenFlags::READWRITE | OpenFlags::CREATE | OpenFlags::MAIN_DB,
    )
    .unwrap();
    // C's connection reads each schema when the database is opened or
    // attached: one read transaction, which leaves the b-tree's page count
    // known.  Do the same so later transactions start from the same state.
    bt.begin_trans(0).unwrap();
    bt.commit().unwrap();
    bt
}

fn tmpdir() -> PathBuf {
    let d = std::env::temp_dir().join(format!("sqlite-rs-vdb-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d.canonicalize().unwrap()
}

/// One `sqlite3_step`, printing the row, "done" or the error; true for a
/// row.  An expired statement is prepared again (with the same bindings
/// and counters, as `sqlite3Reprepare` keeps them) and stepped again, as
/// `sqlite3_step` does.
fn step_once(
    slot: &mut Option<Vdbe>,
    t: &Template,
    vals: &[Mem],
    db: &mut Connection,
    out: &mut String,
    mut count: Option<&mut RowCount>,
) -> bool {
    let mut tries = 0;
    loop {
        let v = slot.as_mut().unwrap();
        let r = v.step(db);
        if !matches!(r, Ok(Step::Row)) {
            if let Some(c) = count.as_deref() {
                if c.n > MAXROW {
                    writeln!(out, "rows {} {:016x}", c.n - MAXROW, c.hash).unwrap();
                }
            }
        }
        match r {
            Ok(Step::Row) => {
                let mut line = String::from("row");
                for m in v.row() {
                    pm(m, &mut line);
                }
                line.push('\n');
                match count.as_deref_mut() {
                    Some(c) if c.n >= MAXROW => {
                        if c.n == MAXROW {
                            c.hash = 0xcbf2_9ce4_8422_2325;
                        }
                        for b in line.bytes() {
                            c.hash ^= u64::from(b);
                            c.hash = c.hash.wrapping_mul(0x0100_0000_01b3);
                        }
                    }
                    _ => out.push_str(&line),
                }
                if let Some(c) = count.as_deref_mut() {
                    c.n += 1;
                }
                return true;
            }
            Ok(Step::Done) => {
                out.push_str("done\n");
                return false;
            }
            Err(rc) if rc == sqlite3::error::ErrorCode::SCHEMA && v.expired != 0 && tries < 50 => {
                tries += 1;
                let counters = v.counters;
                v.reset(db);
                let mut n = t.prepare();
                n.counters = counters;
                let enc = db.enc;
                for (p, m) in vals.iter().enumerate() {
                    n.bind(p + 1, m.clone(), enc);
                }
                *slot = Some(n);
            }
            Err(rc) => {
                // sqlite3_step masks with db->errMask (primary codes unless
                // extended codes are on).
                writeln!(
                    out,
                    "error {} {}",
                    rc.0 & 0xff,
                    hex(&v.api_error_message(db))
                )
                .unwrap();
                return false;
            }
        }
    }
}

/// After this many rows of an execution, C prints only how many more there
/// were and a hash of their lines.
const MAXROW: usize = 40;

/// Rows of the current execution (`nRow`, `rowHash` in the C harness).
#[derive(Default)]
struct RowCount {
    n: usize,
    hash: u64,
}

/// `sqlite3_stmt_status` of the counters C prints, resetting them.
fn status(v: &mut Vdbe, out: &mut String) {
    let c = &mut v.counters;
    writeln!(out, "status {} {} {} {} {}", c[1], c[3], c[4], c[7], c[8]).unwrap();
    for k in [1, 3, 4, 7, 8] {
        c[k] = 0;
    }
}

/// The connection's change counters and autocommit state.
fn state(db: &Connection, out: &mut String) {
    writeln!(
        out,
        "state {} {} {} {}",
        db.n_change,
        db.n_total_change,
        db.last_rowid,
        i32::from(db.auto_commit)
    )
    .unwrap();
}

/// Reset the held statement.
fn release(
    held: &mut Option<(usize, Vec<Mem>)>,
    stmts: &mut [Option<Vdbe>],
    db: &mut Connection,
    out: &mut String,
) {
    let (k, _) = held.take().expect("a held statement");
    out.push_str("release\n");
    let v = stmts[k].as_mut().unwrap();
    status(v, out);
    v.reset(db);
    state(db, out);
}

/// Skip C's output for what was just replayed (`released`: including the
/// release of the held statement that ended).
fn skip_c(lines: &[&str], i: &mut usize, released: bool) {
    let mut released = released;
    while *i < lines.len() {
        match lines[*i].split(' ').next() {
            Some("row" | "rows" | "done" | "error" | "state" | "hash" | "status") => {}
            Some("release") if released => released = false,
            _ => break,
        }
        *i += 1;
    }
}

#[test]
fn vdbe_database_programs_match_c() {
    let golden = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/vdbe_db.txt"),
    )
    .unwrap();
    let dir = tmpdir();
    let files = [dir.join("main.db"), PathBuf::new(), dir.join("aux.db")];
    let lines: Vec<&str> = golden.lines().collect();
    let mut out = String::new();
    let mut db = Connection::new(Encoding::Utf8);
    let mut templates: Vec<Option<Template>> = Vec::new();
    let mut stmts: Vec<Option<Vdbe>> = Vec::new();
    let mut i = 0;
    let mut n_exec = 0usize;
    // The statement left part-way through, with its bound values.
    let mut held: Option<(usize, Vec<Mem>)> = None;
    let mut pma_pages = sqlite3::connection::SORTER_PMASZ;
    // The trigger programs of the statement being read, by id.
    let mut subs: HashMap<i32, Arc<SubProgram>> = HashMap::new();
    let echo = |out: &mut String, l: &str| {
        out.push_str(l);
        out.push('\n');
    };
    while i < lines.len() {
        let l = lines[i];
        let f: Vec<&str> = l.split(' ').collect();
        i += 1;
        match f[0] {
            "scenario" => {
                echo(&mut out, l);
                assert!(held.is_none());
                drop(std::mem::take(&mut stmts));
                db = Connection::new(Encoding::from_code(f[2].parse().unwrap()).unwrap());
                db.sorter_pma_pages = pma_pages;
                templates.clear();
            }
            "pmasz" => {
                // SQLITE_CONFIG_PMASZ
                echo(&mut out, l);
                pma_pages = f[1].parse().unwrap();
            }
            "cache" => {
                // PRAGMA cache_size on main
                echo(&mut out, l);
                let n: i32 = f[1].parse().unwrap();
                db.dbs[0].cache_size = n;
                db.dbs[0].bt.as_mut().unwrap().set_cache_size(n);
            }
            "file" => {
                echo(&mut out, l);
                let k: usize = f[1].parse().unwrap();
                std::fs::write(&files[k], unhex(f[2])).unwrap();
                if k == 2 {
                    // Both files are written: open them as C's connection has
                    // them (main, an unopened temp, aux).
                    db.dbs = vec![
                        Db::new("main", Some(open(&files[0]))),
                        Db::new("temp", None),
                        Db::new("aux", Some(open(&files[2]))),
                    ];
                }
            }
            "sub" => {
                // The statement's trigger programs: make them all first
                // (they can call each other and themselves), then read
                // each body.
                if subs.is_empty() {
                    let mut j = i - 1;
                    while lines[j].starts_with("sub ") {
                        let g: Vec<&str> = lines[j].split(' ').collect();
                        let (id, tok): (i32, usize) =
                            (g[1].parse().unwrap(), g[4].parse().unwrap());
                        subs.insert(id, Arc::new(SubProgram::new(tok + 1)));
                        j += 1 + g[5].parse::<usize>().unwrap();
                    }
                }
                echo(&mut out, l);
                let n = |k: usize| f[k].parse::<i32>().unwrap();
                let mut ops = Vec::new();
                for _ in 0..n(5) {
                    let o: Vec<&str> = lines[i].split(' ').collect();
                    ops.push(parse_op(&o, db.enc, &subs));
                    echo(&mut out, lines[i]);
                    i += 1;
                }
                subs[&n(1)].set_body(ops, n(2), n(3));
            }
            "tdepth" => {
                // sqlite3_limit(SQLITE_LIMIT_TRIGGER_DEPTH)
                echo(&mut out, l);
                db.limits[sqlite3::connection::limit::TRIGGER_DEPTH] = f[1].parse().unwrap();
            }
            "stmt" | "skip" | "prepare" => {
                echo(&mut out, l);
                subs.clear();
                if f[0] == "stmt" {
                    templates.push(None);
                    stmts.push(None);
                }
            }
            "ready" => {
                echo(&mut out, l);
                let n = |k: usize| f[k].parse::<i32>().unwrap();
                let mut ops = Vec::new();
                for _ in 0..n(4) {
                    let o: Vec<&str> = lines[i].split(' ').collect();
                    ops.push(parse_op(&o, db.enc, &subs));
                    echo(&mut out, lines[i]);
                    i += 1;
                }
                let params = ReadyParams {
                    n_mem: n(1),
                    n_tab: n(2),
                    n_var: n(3),
                    uses_stmt_journal: n(6) != 0,
                    ..Default::default()
                };
                let t = Template {
                    ops,
                    programs: std::mem::take(&mut subs).into_values().collect(),
                    params,
                    change_cnt_on: n(5) != 0,
                };
                *stmts.last_mut().unwrap() = Some(t.prepare());
                *templates.last_mut().unwrap() = Some(t);
            }
            "schema" => {
                echo(&mut out, l);
                let k: usize = f[1].parse().unwrap();
                let d = &mut db.dbs[k];
                d.schema_cookie = f[2].parse().unwrap();
                d.generation = f[3].parse().unwrap();
                d.file_format = f[4].parse().unwrap();
            }
            "exec" | "hold" => {
                echo(&mut out, l);
                let k: usize = f[1].parse().unwrap();
                let mut vals = Vec::new();
                let mut j = 2;
                while j < f.len() {
                    let (m, used) = value(&f[j..], db.enc);
                    vals.push(m);
                    j += used;
                }
                let enc = db.enc;
                {
                    let v = stmts[k].as_mut().unwrap();
                    for (p, m) in vals.iter().enumerate() {
                        v.bind(p + 1, m.clone(), enc);
                    }
                }
                let t = templates[k].as_ref().unwrap();
                if f[0] == "hold" {
                    // Leave the statement part-way through while others run.
                    held = Some((k, vals));
                    let (_, vals) = held.as_ref().unwrap();
                    let ended = !step_once(&mut stmts[k], t, vals, &mut db, &mut out, None);
                    if ended {
                        release(&mut held, &mut stmts, &mut db, &mut out);
                    }
                    skip_c(&lines, &mut i, ended);
                    continue;
                }
                let mut count = RowCount::default();
                while step_once(&mut stmts[k], t, &vals, &mut db, &mut out, Some(&mut count)) {}
                let v = stmts[k].as_mut().unwrap();
                status(v, &mut out);
                v.reset(&mut db);
                state(&db, &mut out);
                n_exec += 1;
                if std::env::var("VDG_TRACE").is_ok() {
                    if let Some(bt) = db.dbs[2].bt.as_ref() {
                        let m = if bt.txn_state() > 0 {
                            bt.get_meta(1) as i64
                        } else {
                            -1
                        };
                        eprintln!(
                            "TRACE {} k={k} aux txn={} meta1={} ac={}",
                            n_exec,
                            bt.txn_state(),
                            m,
                            db.auto_commit
                        );
                    }
                }
                if let Ok(stop) = std::env::var("VDG_STOP") {
                    // Debugging aid (as in the C harness): stop after
                    // execution N and keep the files in VDG_DIR.
                    if stop.parse::<usize>().ok() == Some(n_exec) {
                        let to =
                            PathBuf::from(std::env::var("VDG_DIR").unwrap_or("/tmp/vdr".into()));
                        let _ = std::fs::create_dir_all(&to);
                        for k in [0usize, 2] {
                            let _ =
                                std::fs::copy(&files[k], to.join(files[k].file_name().unwrap()));
                        }
                        return;
                    }
                }
                if db.auto_commit {
                    for k in [0usize, 2] {
                        match std::fs::read(&files[k]) {
                            Ok(a) => {
                                writeln!(out, "hash {k} {} {:016x}", a.len(), fnv(&a)).unwrap()
                            }
                            Err(_) => writeln!(out, "hash {k} -1 0000000000000000").unwrap(),
                        }
                    }
                }
                skip_c(&lines, &mut i, false);
            }
            "more" => {
                echo(&mut out, l);
                let (k, vals) = held.as_ref().expect("a held statement");
                let k = *k;
                let t = templates[k].as_ref().unwrap();
                let ended = !step_once(&mut stmts[k], t, vals, &mut db, &mut out, None);
                if ended {
                    release(&mut held, &mut stmts, &mut db, &mut out);
                }
                skip_c(&lines, &mut i, ended);
            }
            "reprepare" => {
                // The C harness prepared an expired statement again (with
                // the same program, and fresh counters).
                echo(&mut out, l);
                let k: usize = f[1].parse().unwrap();
                stmts[k] = Some(templates[k].as_ref().unwrap().prepare());
            }
            "release" => {
                release(&mut held, &mut stmts, &mut db, &mut out);
                skip_c(&lines, &mut i, false);
            }
            x => panic!("unexpected line {x}"),
        }
    }
    drop(stmts);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
    if out != golden {
        for (n, (g, e)) in out.lines().zip(golden.lines()).enumerate() {
            assert_eq!(g, e, "first difference at line {}", n + 1);
        }
        assert_eq!(out.lines().count(), golden.lines().count());
    }
}
