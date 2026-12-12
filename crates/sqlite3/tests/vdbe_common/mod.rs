//! What the VDBE golden tests share: reading the programs the C
//! harnesses print, printing values as they do, and the test functions
//! they register.
#![allow(dead_code)]

use std::fmt::Write as _;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use sqlite3::btree::{Btree, DbConfig};
use sqlite3::error::ErrorCode;
use sqlite3::os::{FileName, OpenFlags};
use sqlite3::utf::Encoding;
use sqlite3::vdbe::func::{AggregateFunction, FuncContext, FuncImpl};
use sqlite3::vdbe::mem::datatype;
use sqlite3::vdbe::mem::{flags as mf, CollSeq, Mem};
use sqlite3::vdbe::program::{FuncCtx, FuncDef, SchemaObject, SubProgram, SubRef, SubrtnSig};
use sqlite3::vdbe::record::KeyInfo;
use sqlite3::vdbe::{Op, ReadyParams, Vdbe, P4};
use std::collections::HashMap;
use std::collections::VecDeque;
use std::sync::Mutex;

use sqlite3::connection::{Connection, Preparer};
use sqlite3::vdbe::opcodes::op;

pub fn unhex(s: &str) -> Vec<u8> {
    if s == "-" || s == "N" {
        return Vec::new();
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

pub fn hex(a: &[u8]) -> String {
    if a.is_empty() {
        return "-".into();
    }
    a.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn fnv(a: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in a {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

pub fn coll(name: &str, enc: Encoding) -> Option<Arc<CollSeq>> {
    match name {
        "-" => None,
        "BINARY" => Some(Arc::new(CollSeq::binary(enc))),
        "NOCASE" => Some(Arc::new(CollSeq::nocase())),
        "RTRIM" => Some(Arc::new(CollSeq::rtrim())),
        x => panic!("collation {x}"),
    }
}

pub fn parse_op(f: &[&str], enc: Encoding, subs: &HashMap<i32, Arc<SubProgram>>) -> Op {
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
            cols: Vec::new(),
            ..Default::default()
        })),
        "index" => P4::Index(Arc::new(SchemaObject {
            name: f[7].into(),
            has_rowid: true,
            cols: Vec::new(),
            ..Default::default()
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

pub fn value(f: &[&str], enc: Encoding) -> (Mem, usize) {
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

pub fn pm(m: &Mem, out: &mut String) {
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
pub fn cstr(z: &[u8]) -> &[u8] {
    &z[..z.iter().position(|&b| b == 0).unwrap_or(z.len())]
}

pub fn half(c: &mut FuncContext<'_>, a: &mut [Mem]) {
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

pub fn tag(c: &mut FuncContext<'_>, a: &mut [Mem]) {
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

pub fn errf(c: &mut FuncContext<'_>, a: &mut [Mem]) {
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

pub fn aux(c: &mut FuncContext<'_>, _a: &mut [Mem]) {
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
pub struct ISum {
    sum: i64,
    n: i64,
}

pub struct ISumFn;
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
pub struct Cat(Option<Vec<u8>>);

pub struct CatFn;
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

pub struct AerrFn;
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
pub fn test_func(name: &str, n_arg: i32) -> Arc<FuncDef> {
    let imp = match name {
        "half" => FuncImpl::Scalar(Arc::new(half)),
        "tag" => FuncImpl::Scalar(Arc::new(tag)),
        "errf" => FuncImpl::Scalar(Arc::new(errf)),
        "aux" => FuncImpl::Scalar(Arc::new(aux)),
        "isum" => FuncImpl::Aggregate(Arc::new(ISumFn)),
        "cat" => FuncImpl::Aggregate(Arc::new(CatFn)),
        "aerr" => FuncImpl::Aggregate(Arc::new(AerrFn)),
        "ptrv" => FuncImpl::Scalar(Arc::new(ptrv)),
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
pub struct Template {
    pub ops: Vec<Op>,
    /// The trigger programs the statement owns.
    pub programs: Vec<Arc<SubProgram>>,
    pub params: ReadyParams,
    pub change_cnt_on: bool,
}

impl Template {
    pub fn prepare(&self) -> Vdbe {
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

pub fn open(path: &Path) -> Btree {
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

pub fn tmpdir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("sqlite-rs-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d.canonicalize().unwrap()
}

/// `ptrv(x)`: the integer behind a pointer of type "pv" bound to `x`, or
/// NULL.
fn ptrv(c: &mut FuncContext<'_>, a: &mut [Mem]) {
    match a[0]
        .value_pointer("pv")
        .and_then(|p| p.downcast_ref::<i64>().copied())
    {
        Some(v) => c.result_int(v),
        None => c.result_null(),
    }
}

// ---- Statements as the C harnesses prepare them ----

/// What C's compiler recorded on a statement besides its instructions.
#[derive(Default)]
pub struct Info {
    explain: u8,
    n_res_column: u16,
    n_res_alloc: u16,
    expmask: u32,
    smimask: u32,
    have_eqp: bool,
    read_only: bool,
    is_reader: bool,
    names: Vec<(usize, Vec<u8>)>,
    vars: Vec<(i32, Vec<u8>)>,
}

/// A program as C printed it.
pub struct Prepared {
    pub t: Template,
    pub info: Info,
}

/// Read a program block (`sub`*, `info`, `name`*, `var`*, `ready`, `op`*)
/// starting at `lines[*i]`, echoing it.
pub fn read_program(lines: &[&str], i: &mut usize, enc: Encoding, out: &mut String) -> Prepared {
    let mut subs: HashMap<i32, Arc<SubProgram>> = HashMap::new();
    // The trigger programs: make them all first (they can call each other),
    // then read each body.
    let mut j = *i;
    while lines[j].starts_with("sub ") {
        let g: Vec<&str> = lines[j].split(' ').collect();
        let (id, tok): (i32, usize) = (g[1].parse().unwrap(), g[4].parse().unwrap());
        subs.insert(id, Arc::new(SubProgram::new(tok + 1)));
        j += 1 + g[5].parse::<usize>().unwrap();
    }
    let mut info = Info::default();
    loop {
        let l = lines[*i];
        *i += 1;
        out.push_str(l);
        out.push('\n');
        let f: Vec<&str> = l.split(' ').collect();
        let n = |k: usize| f[k].parse::<i64>().unwrap();
        match f[0] {
            "sub" => {
                let mut ops = Vec::new();
                for _ in 0..n(5) {
                    let o: Vec<&str> = lines[*i].split(' ').collect();
                    ops.push(parse_op(&o, enc, &subs));
                    out.push_str(lines[*i]);
                    out.push('\n');
                    *i += 1;
                }
                subs[&(n(1) as i32)].set_body(ops, n(2) as i32, n(3) as i32);
            }
            "info" => {
                info.explain = n(1) as u8;
                info.n_res_column = n(2) as u16;
                info.n_res_alloc = n(3) as u16;
                info.expmask = n(4) as u32;
                info.smimask = n(5) as u32;
                info.have_eqp = n(6) != 0;
                info.read_only = n(7) != 0;
                info.is_reader = n(8) != 0;
            }
            "name" => info.names.push((n(1) as usize, unhex(f[2]))),
            "var" => info.vars.push((n(1) as i32, unhex(f[2]))),
            "ready" => {
                let mut ops = Vec::new();
                for _ in 0..n(4) {
                    let o: Vec<&str> = lines[*i].split(' ').collect();
                    ops.push(parse_op(&o, enc, &subs));
                    out.push_str(lines[*i]);
                    out.push('\n');
                    *i += 1;
                }
                let params = ReadyParams {
                    n_mem: n(1) as i32,
                    n_tab: n(2) as i32,
                    n_var: n(3) as i32,
                    uses_stmt_journal: n(6) != 0,
                    explain: info.explain,
                    ..Default::default()
                };
                let t = Template {
                    ops,
                    programs: subs.into_values().collect(),
                    params,
                    change_cnt_on: n(5) != 0,
                };
                return Prepared { t, info };
            }
            x => panic!("program line {x}"),
        }
    }
}

/// The compiler stand-in: hands out the programs C printed, in order.
#[derive(Default)]
pub struct QueuePreparer {
    pub q: Mutex<VecDeque<Prepared>>,
}

impl Preparer for QueuePreparer {
    fn prepare(
        &self,
        db: &mut Connection,
        sql: &[u8],
        prep_flags: u8,
        _old: Option<&Vdbe>,
    ) -> Result<Vdbe, ErrorCode> {
        // sqlite3RunParser: the interrupt flag is cleared when no statement
        // runs, and stops the parse otherwise.
        if db.n_vdbe_active == 0 {
            db.interrupt.clear();
        }
        if db.interrupt.is_interrupted() {
            db.error_with_msg(ErrorCode::INTERRUPT, "interrupted");
            return Err(db.api_exit(ErrorCode::INTERRUPT));
        }
        let p = self
            .q
            .lock()
            .unwrap()
            .pop_front()
            .expect("C prepared a program");
        let mut v = p.t.prepare();
        v.comments = false; // C is built without SQLITE_ENABLE_EXPLAIN_COMMENTS
        let i = &p.info;
        assert_eq!(v.list_mode, i.explain);
        v.n_res_alloc = i.n_res_alloc;
        v.n_res_column = i.n_res_column;
        v.col_names = vec![None; usize::from(i.n_res_alloc) * 5];
        for (k, z) in &i.names {
            v.col_names[*k] = Some(z.clone());
        }
        v.var_names = i.vars.clone();
        v.set_sql(sql, prep_flags);
        v.expmask = i.expmask;
        v.smimask = i.smimask;
        v.have_eqp_ops = i.have_eqp;
        assert_eq!((v.read_only, v.is_reader), (i.read_only, i.is_reader));
        // Loading the schema (sqlite3Init reads every database's): the
        // program checks the cookie and generation the compiler saw.
        for d in &mut db.dbs {
            d.schema_loaded = true;
        }
        for o in &v.ops {
            if o.opcode == op::TRANSACTION && o.p5 != 0 {
                let d = &mut db.dbs[o.p1 as usize];
                d.schema_cookie = o.p3;
                if let P4::Int32(g) = o.p4 {
                    d.generation = g;
                }
            }
        }
        db.error_clear();
        Ok(v)
    }
}

pub fn hexo(z: Option<&[u8]>) -> String {
    match z {
        None => "N".into(),
        Some(z) => hex(z),
    }
}

pub fn err(db: &Connection, out: &mut String) {
    writeln!(
        out,
        "> err {} {} {} {}",
        db.errcode().0,
        db.extended_errcode().0,
        db.error_offset(),
        hex(&db.errmsg())
    )
    .unwrap();
}

/// Programs that a call is about to prepare again (printed after the
/// call's line): queue them.
pub fn queue_reprepared(
    lines: &[&str],
    i: &mut usize,
    enc: Encoding,
    out: &mut String,
    pre: &QueuePreparer,
) {
    while *i < lines.len() && lines[*i].starts_with("reprepared ") {
        out.push_str(lines[*i]);
        out.push('\n');
        *i += 1;
        let p = read_program(lines, i, enc, out);
        pre.q.lock().unwrap().push_back(p);
    }
}

/// Panic at the first line where `out` differs from C's.
pub fn first_diff(out: &str, lines: &[&str]) {
    for (k, (a, b)) in out.lines().zip(lines.iter()).enumerate() {
        if a != *b {
            let from = k.saturating_sub(15);
            panic!(
                "line {}: got\n  {}\nexpected\n  {}\ncontext:\n{}",
                k + 1,
                a,
                b,
                lines[from..k].join("\n")
            );
        }
    }
}

/// A database entry as C's connection has it once the schema is read: the
/// harnesses' databases are file format 4 (the port's `Db::new`, like C's
/// fresh schema, says 0 until the schema is read).
pub fn db_as_read(name: &str, bt: Option<Btree>) -> sqlite3::connection::Db {
    let mut d = sqlite3::connection::Db::new(name, bt);
    d.file_format = 4;
    d
}
