//! Virtual tables (`sqlite3_create_module`, `sqlite3_declare_vtab`, CREATE
//! VIRTUAL TABLE, table-valued functions, and what the planner offers
//! `xBestIndex`).  The expected output is what the C library gives with
//! the same two modules (`tools/golden/api_vtab.c`).

use std::sync::{Arc, Mutex};

use sqlite3::connection::Connection;
use sqlite3::error::ErrorCode;
use sqlite3::vdbe::func::{FuncContext, FuncImpl, ScalarFn};
use sqlite3::vdbe::Mem;
use sqlite3::vtab::{
    constraint_op as cop, scan_flag, CreateKind, IndexInfo, Module, VTab, VTabCursor, VtabError,
    VtabResult,
};

type Out = Arc<Mutex<Vec<String>>>;

fn push(out: &Out, s: impl Into<String>) {
    out.lock().unwrap().push(s.into());
}

fn run(db: &mut Connection, out: &Out, sql: &str) {
    push(out, format!("> {sql}"));
    let o2 = out.clone();
    let r = db.exec(
        sql.as_bytes(),
        Some(&mut |row: &[Option<Vec<u8>>], _n: &[Vec<u8>]| {
            push(
                &o2,
                row.iter()
                    .map(|c| {
                        c.as_ref()
                            .map_or("NULL".to_string(), |v| String::from_utf8_lossy(v).into())
                    })
                    .collect::<Vec<_>>()
                    .join("|"),
            );
            true
        }),
    );
    if let Err((_, m)) = r {
        let code = db.extended_errcode().0;
        push(out, format!("ERR {code} {}", String::from_utf8_lossy(&m)));
    }
}

fn text(m: &mut Mem) -> String {
    m.value_text(sqlite3::utf::Encoding::Utf8)
        .map_or("NULL".to_string(), |z| String::from_utf8_lossy(z).into())
}

// ---- tab ----

struct TabModule(Out);

impl TabModule {
    fn new_table(
        &self,
        db: &mut Connection,
        args: &[Vec<u8>],
        what: &str,
    ) -> VtabResult<Box<dyn VTab>> {
        let mut s = what.to_string();
        for a in args {
            s.push(' ');
            s.push_str(&String::from_utf8_lossy(a));
        }
        push(&self.0, s);
        if args.len() > 3 && args[3] == b"fail" {
            return Err(VtabError::error("tab: told to fail"));
        }
        if args.len() > 3 && args[3] == b"nodecl" {
            return Ok(Box::new(Tab(self.0.clone())));
        }
        let rc = db.declare_vtab("CREATE TABLE x(a INTEGER, b INTEGER, c TEXT)");
        if rc != ErrorCode::OK {
            return Err(VtabError::code(rc));
        }
        Ok(Box::new(Tab(self.0.clone())))
    }
}

impl Module for TabModule {
    fn connect(&self, db: &mut Connection, args: &[Vec<u8>]) -> VtabResult<Box<dyn VTab>> {
        self.new_table(db, args, "connect")
    }
    fn create(&self, db: &mut Connection, args: &[Vec<u8>]) -> VtabResult<Box<dyn VTab>> {
        self.new_table(db, args, "create")
    }
}

struct Tab(Out);

impl VTab for Tab {
    fn best_index(&mut self, p: &mut IndexInfo) -> VtabResult<()> {
        let mut s = "BI".to_string();
        for c in &p.constraints {
            s.push_str(&format!(
                " {}:{}{}",
                c.i_column,
                c.op,
                if c.usable { "u" } else { "" }
            ));
        }
        for o in &p.order_by {
            s.push_str(&format!(
                " ob{}{}",
                o.i_column,
                if o.desc { "d" } else { "a" }
            ));
        }
        s.push_str(&format!(" d{}", p.distinct()));
        push(&self.0, s);
        let mut argv = 0;
        let mut idx = 0;
        let n = p.constraints.len();
        let rules: [(i32, i32, u8, bool); 4] = [
            (1, 0, cop::EQ, true),
            (2, 1, cop::EQ, false),
            (8, 0, cop::GT, true),
            (4, -2, cop::LIMIT, false),
        ];
        for (bit, col, op, omit) in rules {
            for i in 0..n {
                let c = p.constraints[i];
                if c.usable && c.op == op && (col == -2 || c.i_column == col) && idx & bit == 0 {
                    argv += 1;
                    p.usage[i].argv_index = argv;
                    p.usage[i].omit = omit;
                    idx |= bit;
                }
            }
        }
        if idx & 1 != 0 {
            p.estimated_cost = 1.0;
            p.estimated_rows = 1;
            p.idx_flags = scan_flag::UNIQUE;
        } else if idx & 2 != 0 {
            p.estimated_cost = 10.0;
            p.estimated_rows = 2;
        } else if idx & 8 != 0 {
            p.estimated_cost = 50.0;
            p.estimated_rows = 5;
        } else {
            p.estimated_cost = 100.0;
            p.estimated_rows = 10;
        }
        if p.order_by.len() == 1 && p.order_by[0].i_column == 0 && !p.order_by[0].desc {
            p.order_by_consumed = true;
        }
        p.idx_num = idx;
        p.idx_str = Some(format!("i{idx}").into_bytes());
        Ok(())
    }
    fn open(&mut self) -> VtabResult<Box<dyn VTabCursor>> {
        Ok(Box::new(TabCur {
            out: self.0.clone(),
            i: 0,
            last: 0,
            idx: 0,
            b: 0,
            gt: 0,
            lim: -1,
            n: 0,
        }))
    }
    fn destroy(&mut self, _db: &mut Connection) -> VtabResult<()> {
        push(&self.0, "destroy");
        Ok(())
    }
}

struct TabCur {
    out: Out,
    i: i64,
    last: i64,
    idx: i32,
    b: i64,
    gt: i64,
    lim: i64,
    n: i64,
}

fn tab_b(i: i64) -> i64 {
    (i * 7) % 5
}

impl TabCur {
    fn matches(&self) -> bool {
        !(self.idx & 2 != 0 && tab_b(self.i) != self.b || self.idx & 8 != 0 && self.i <= self.gt)
    }
    fn skip(&mut self) {
        while self.i <= self.last && !self.matches() {
            self.i += 1;
        }
    }
}

impl VTabCursor for TabCur {
    fn filter(
        &mut self,
        _db: &mut Connection,
        idx: i32,
        s: Option<&[u8]>,
        args: &mut [Mem],
    ) -> VtabResult<()> {
        let mut l = format!(
            "F {idx} {}",
            s.map_or("-".to_string(), |z| String::from_utf8_lossy(z).into())
        );
        for a in args.iter_mut() {
            l.push(' ');
            l.push_str(&text(a));
        }
        push(&self.out, l);
        let mut k = 0;
        self.idx = idx;
        self.i = 1;
        self.last = 10;
        self.n = 0;
        self.lim = -1;
        if idx & 1 != 0 {
            let a = args[k].int_value();
            k += 1;
            self.i = a;
            self.last = a;
            if !(1..=10).contains(&a) {
                self.i = 11;
            }
        }
        if idx & 2 != 0 {
            self.b = args[k].int_value();
            k += 1;
        }
        if idx & 8 != 0 {
            self.gt = args[k].int_value();
            k += 1;
        }
        if idx & 4 != 0 {
            self.lim = args[k].int_value();
        }
        self.skip();
        if self.lim == 0 {
            self.i = 11;
        }
        Ok(())
    }
    fn next(&mut self, _db: &mut Connection) -> VtabResult<()> {
        self.i += 1;
        self.n += 1;
        self.skip();
        if self.lim >= 0 && self.n >= self.lim {
            self.i = 11;
        }
        Ok(())
    }
    fn eof(&self) -> bool {
        self.i > self.last
    }
    fn column(
        &mut self,
        _db: &mut Connection,
        ctx: &mut FuncContext<'_>,
        i: i32,
    ) -> VtabResult<()> {
        match i {
            0 => ctx.result_int(self.i),
            1 => ctx.result_int(tab_b(self.i)),
            _ => ctx.result_text(format!("r{}", self.i).as_bytes()),
        }
        Ok(())
    }
    fn rowid(&mut self, _db: &mut Connection) -> VtabResult<i64> {
        Ok(self.i)
    }
}

// ---- seq ----

struct SeqModule(Out);

impl Module for SeqModule {
    fn connect(&self, db: &mut Connection, args: &[Vec<u8>]) -> VtabResult<Box<dyn VTab>> {
        push(&self.0, format!("seq connect {}", args.len()));
        db.declare_vtab("CREATE TABLE x(value, start hidden, stop HIDDEN)");
        Ok(Box::new(Seq(self.0.clone())))
    }
    fn create_kind(&self) -> CreateKind {
        CreateKind::EponymousOnly
    }
}

struct Seq(Out);

impl VTab for Seq {
    fn best_index(&mut self, p: &mut IndexInfo) -> VtabResult<()> {
        let mut s = "SBI".to_string();
        for c in &p.constraints {
            s.push_str(&format!(
                " {}:{}{}",
                c.i_column,
                c.op,
                if c.usable { "u" } else { "" }
            ));
        }
        push(&self.0, s);
        let mut argv = 0;
        let mut idx = 0;
        for (bit, col) in [(1, 1), (2, 2)] {
            for i in 0..p.constraints.len() {
                let c = p.constraints[i];
                if c.op == cop::EQ && c.i_column == col {
                    if !c.usable {
                        return Err(VtabError::code(ErrorCode::CONSTRAINT));
                    }
                    argv += 1;
                    p.usage[i].argv_index = argv;
                    p.usage[i].omit = true;
                    idx |= bit;
                    break;
                }
            }
        }
        p.idx_num = idx;
        p.estimated_cost = if idx != 0 { 10.0 } else { 1000.0 };
        p.estimated_rows = if idx != 0 { 5 } else { 100 };
        Ok(())
    }
    fn open(&mut self) -> VtabResult<Box<dyn VTabCursor>> {
        Ok(Box::new(SeqCur {
            out: self.0.clone(),
            v: 0,
            start: 0,
            stop: 0,
        }))
    }
}

struct SeqCur {
    out: Out,
    v: i64,
    start: i64,
    stop: i64,
}

impl VTabCursor for SeqCur {
    fn filter(
        &mut self,
        _db: &mut Connection,
        idx: i32,
        _s: Option<&[u8]>,
        args: &mut [Mem],
    ) -> VtabResult<()> {
        let mut k = 0;
        self.start = 1;
        self.stop = 5;
        if idx & 1 != 0 {
            self.start = args[k].int_value();
            k += 1;
        }
        if idx & 2 != 0 {
            self.stop = args[k].int_value();
        }
        self.v = self.start;
        push(&self.out, format!("SF {idx} {} {}", self.start, self.stop));
        Ok(())
    }
    fn next(&mut self, _db: &mut Connection) -> VtabResult<()> {
        self.v += 1;
        Ok(())
    }
    fn eof(&self) -> bool {
        self.v > self.stop
    }
    fn column(
        &mut self,
        _db: &mut Connection,
        ctx: &mut FuncContext<'_>,
        i: i32,
    ) -> VtabResult<()> {
        ctx.result_int(match i {
            0 => self.v,
            1 => self.start,
            _ => self.stop,
        });
        Ok(())
    }
    fn rowid(&mut self, _db: &mut Connection) -> VtabResult<i64> {
        Ok(self.v)
    }
}

// ---- kv ----

#[derive(Clone, Default)]
struct KvRow {
    id: i64,
    k: String,
    v: String,
}

struct KvModule(Out);

impl Module for KvModule {
    fn connect(&self, db: &mut Connection, args: &[Vec<u8>]) -> VtabResult<Box<dyn VTab>> {
        let name = String::from_utf8_lossy(&args[2]).into_owned();
        push(&self.0, format!("kv new {name}"));
        db.declare_vtab("CREATE TABLE x(k, v)");
        db.vtab_config(sqlite3::vtab::config::CONSTRAINT_SUPPORT, 1);
        Ok(Box::new(Kv {
            out: self.0.clone(),
            name,
            d: Arc::new(Mutex::new(Vec::new())),
            snap: vec![Vec::new(); 10],
        }))
    }
    fn create_kind(&self) -> CreateKind {
        CreateKind::Eponymous
    }
    fn shadow_name(&self, suffix: &[u8]) -> Option<bool> {
        Some(suffix == b"data")
    }
}

struct Kv {
    out: Out,
    name: String,
    d: Arc<Mutex<Vec<KvRow>>>,
    snap: Vec<Vec<KvRow>>,
}

fn vs(m: &mut Mem) -> String {
    if m.nochange() {
        "~".to_string()
    } else {
        text(m)
    }
}

impl VTab for Kv {
    fn best_index(&mut self, p: &mut IndexInfo) -> VtabResult<()> {
        let mut s = "KBI".to_string();
        for c in &p.constraints {
            s.push_str(&format!(
                " {}:{}{}",
                c.i_column,
                c.op,
                if c.usable { "u" } else { "" }
            ));
        }
        push(&self.out, s);
        let mut idx = 0;
        for i in 0..p.constraints.len() {
            let c = p.constraints[i];
            if !c.usable {
                continue;
            }
            let pick = if c.i_column == -1 && c.op == cop::EQ && idx == 0 {
                1
            } else if c.i_column == 1 && c.op == cop::MATCH && idx == 0 {
                2
            } else if c.i_column == 1 && c.op == 150 && idx == 0 {
                4
            } else {
                0
            };
            if pick != 0 {
                p.usage[i].argv_index = 1;
                p.usage[i].omit = true;
                idx = pick;
            }
        }
        p.idx_num = idx;
        p.estimated_cost = if idx == 1 {
            1.0
        } else if idx != 0 {
            10.0
        } else {
            100.0
        };
        p.estimated_rows = if idx == 1 { 1 } else { 10 };
        if idx == 1 {
            p.idx_flags = scan_flag::UNIQUE;
        }
        Ok(())
    }
    fn open(&mut self) -> VtabResult<Box<dyn VTabCursor>> {
        Ok(Box::new(KvCur {
            out: self.out.clone(),
            d: self.d.clone(),
            i: 0,
            idx: 0,
            rid: 0,
            arg: String::new(),
        }))
    }
    fn writable(&self) -> bool {
        true
    }
    fn update(&mut self, db: &mut Connection, a: &mut [Mem]) -> VtabResult<i64> {
        let oc = db.vtab_on_conflict();
        let mut s = format!("KU {} oc={oc}", a.len());
        for m in a.iter_mut() {
            s.push(' ');
            s.push_str(&vs(m));
        }
        push(&self.out, s);
        let mut d = self.d.lock().unwrap();
        let find = |d: &Vec<KvRow>, id: i64| d.iter().position(|r| r.id == id);
        if a.len() == 1 {
            if let Some(j) = find(&d, a[0].int_value()) {
                d.remove(j);
            }
            return Ok(0);
        }
        let id = if a[1].value_type() == 5 {
            d.iter().map(|r| r.id).max().unwrap_or(0) + 1
        } else {
            a[1].int_value()
        };
        let mut old = if a[0].value_type() == 5 {
            None
        } else {
            find(&d, a[0].int_value())
        };
        if let Some(ex) = find(&d, id).filter(|&e| Some(e) != old) {
            if oc == 5 {
                d.remove(ex);
                if let Some(o) = old.as_mut() {
                    if *o > ex {
                        *o -= 1;
                    }
                }
            } else {
                return Err(VtabError::new(
                    ErrorCode::CONSTRAINT,
                    format!("kv: duplicate rowid {id}"),
                ));
            }
        }
        let j = match old {
            Some(o) => o,
            None => {
                d.push(KvRow::default());
                d.len() - 1
            }
        };
        d[j].id = id;
        if !a[2].nochange() {
            d[j].k = vs(&mut a[2]);
        }
        if !a[3].nochange() {
            d[j].v = vs(&mut a[3]);
        }
        Ok(id)
    }
    fn transactional(&self) -> bool {
        true
    }
    fn begin(&mut self, _db: &mut Connection) -> VtabResult<()> {
        push(&self.out, format!("K begin {}", self.name));
        self.snap[0] = self.d.lock().unwrap().clone();
        Ok(())
    }
    fn sync(&mut self, _db: &mut Connection) -> VtabResult<()> {
        push(&self.out, format!("K sync {}", self.name));
        Ok(())
    }
    fn commit(&mut self, _db: &mut Connection) -> VtabResult<()> {
        push(&self.out, format!("K commit {}", self.name));
        Ok(())
    }
    fn rollback(&mut self, _db: &mut Connection) -> VtabResult<()> {
        push(&self.out, format!("K rollback {}", self.name));
        *self.d.lock().unwrap() = self.snap[0].clone();
        Ok(())
    }
    fn savepoint(&mut self, _db: &mut Connection, i: i32) -> VtabResult<()> {
        push(&self.out, format!("K savepoint {i}"));
        if i < 9 {
            self.snap[i as usize + 1] = self.d.lock().unwrap().clone();
        }
        Ok(())
    }
    fn release(&mut self, _db: &mut Connection, i: i32) -> VtabResult<()> {
        push(&self.out, format!("K release {i}"));
        Ok(())
    }
    fn rollback_to(&mut self, _db: &mut Connection, i: i32) -> VtabResult<()> {
        push(&self.out, format!("K rollbackto {i}"));
        if i < 9 {
            *self.d.lock().unwrap() = self.snap[i as usize + 1].clone();
        }
        Ok(())
    }
    fn find_function(&self, n: i32, name: &[u8]) -> Option<(i32, FuncImpl)> {
        push(
            &self.out,
            format!("K find {} {n}", String::from_utf8_lossy(name)),
        );
        if name == b"match" && n == 2 {
            let f: Arc<ScalarFn> = Arc::new(|ctx: &mut FuncContext<'_>, a: &mut [Mem]| {
                let y = text(&mut a[0]);
                let x = text(&mut a[1]);
                ctx.result_int(i64::from(x.contains(&y)));
            });
            return Some((1, FuncImpl::Scalar(f)));
        }
        if name == b"instr" && n == 2 {
            let f: Arc<ScalarFn> = Arc::new(|ctx: &mut FuncContext<'_>, a: &mut [Mem]| {
                let x = text(&mut a[0]);
                let y = text(&mut a[1]);
                ctx.result_int(if x.contains(&y) { 100 } else { 0 });
            });
            return Some((150, FuncImpl::Scalar(f)));
        }
        None
    }
    fn renamable(&self) -> bool {
        true
    }
    fn rename(&mut self, _db: &mut Connection, new_name: &[u8]) -> VtabResult<()> {
        let n = String::from_utf8_lossy(new_name).into_owned();
        push(&self.out, format!("K rename {} -> {n}", self.name));
        self.name = n;
        Ok(())
    }
    fn has_integrity(&self) -> bool {
        true
    }
    fn integrity(
        &mut self,
        _db: &mut Connection,
        schema: &[u8],
        table: &[u8],
        flags: i32,
    ) -> Option<VtabResult<Option<Vec<u8>>>> {
        let (s, t) = (
            String::from_utf8_lossy(schema),
            String::from_utf8_lossy(table),
        );
        push(&self.out, format!("K integrity {s} {t} {flags}"));
        Some(Ok(
            (t == "bad").then(|| format!("kv: {t} is bad").into_bytes())
        ))
    }
}

struct KvCur {
    out: Out,
    d: Arc<Mutex<Vec<KvRow>>>,
    i: usize,
    idx: i32,
    rid: i64,
    arg: String,
}

impl KvCur {
    fn ok(&self) -> bool {
        let d = self.d.lock().unwrap();
        let r = &d[self.i];
        match self.idx {
            1 => r.id == self.rid,
            2 | 4 => r.v.contains(&self.arg),
            _ => true,
        }
    }
    fn skip(&mut self) {
        while self.i < self.d.lock().unwrap().len() && !self.ok() {
            self.i += 1;
        }
    }
}

impl VTabCursor for KvCur {
    fn filter(
        &mut self,
        _db: &mut Connection,
        idx: i32,
        _s: Option<&[u8]>,
        args: &mut [Mem],
    ) -> VtabResult<()> {
        self.idx = idx;
        self.i = 0;
        if idx == 1 {
            self.rid = args[0].int_value();
        }
        if idx == 2 || idx == 4 {
            self.arg = text(&mut args[0]);
        }
        push(&self.out, format!("KF {idx}"));
        self.skip();
        Ok(())
    }
    fn next(&mut self, _db: &mut Connection) -> VtabResult<()> {
        self.i += 1;
        self.skip();
        Ok(())
    }
    fn eof(&self) -> bool {
        self.i >= self.d.lock().unwrap().len()
    }
    fn column(
        &mut self,
        _db: &mut Connection,
        ctx: &mut FuncContext<'_>,
        i: i32,
    ) -> VtabResult<()> {
        if ctx.vtab_nochange() {
            push(&self.out, format!("KC nochange {i}"));
            return Ok(());
        }
        let d = self.d.lock().unwrap();
        let r = &d[self.i];
        ctx.result_text(if i == 0 {
            r.k.as_bytes()
        } else {
            r.v.as_bytes()
        });
        Ok(())
    }
    fn rowid(&mut self, _db: &mut Connection) -> VtabResult<i64> {
        Ok(self.d.lock().unwrap()[self.i].id)
    }
}

#[test]
fn virtual_tables() {
    let out: Out = Arc::new(Mutex::new(Vec::new()));
    let tab: Arc<dyn Module> = Arc::new(TabModule(out.clone()));
    let seq: Arc<dyn Module> = Arc::new(SeqModule(out.clone()));
    let mut db = Connection::open_default(":memory:").unwrap();
    db.create_module("tab", Some(tab.clone()));
    db.create_module("seq", Some(seq.clone()));
    for s in [
        "CREATE VIRTUAL TABLE t1 USING tab(x, 'y z', (1,2))",
        "SELECT * FROM t1",
        "SELECT * FROM t1 WHERE a=3",
        "SELECT a,c FROM t1 WHERE b=2 ORDER BY a",
        "SELECT a FROM t1 WHERE a>7",
        "SELECT a FROM t1 WHERE a IN (2,5,9)",
        "SELECT a FROM t1 ORDER BY a DESC LIMIT 3",
        "SELECT a FROM t1 LIMIT 3",
        "SELECT a FROM t1 LIMIT 2 OFFSET 3",
        "SELECT a FROM t1 WHERE c='r4' LIMIT 3",
        "SELECT rowid, a FROM t1 WHERE rowid=4",
        "SELECT a FROM t1 WHERE b!=3 AND c IS NOT NULL",
        "SELECT a FROM t1 WHERE c LIKE 'r1%' AND b IS NOT 4",
        "SELECT a FROM t1 WHERE c MATCH 'x'",
        "SELECT x.a, y.a FROM t1 x, t1 y WHERE x.a=y.b AND x.a<3",
        "SELECT DISTINCT b FROM t1",
        "SELECT b, count(*) FROM t1 GROUP BY b",
        "SELECT count(*) FROM t1 WHERE a=99",
        "SELECT * FROM seq",
        "SELECT * FROM seq(2,4)",
        "SELECT value, start FROM seq(3)",
        "SELECT * FROM seq(1,2,3)",
        "SELECT * FROM t1(1)",
        "SELECT s.value, t1.c FROM seq(1,3) s JOIN t1 ON t1.a=s.value",
        "SELECT t1.a, s.value FROM t1, seq(t1.b, 2) s WHERE t1.a<4",
        "SELECT * FROM seq WHERE stop=2",
        "SELECT sql FROM sqlite_master",
        "PRAGMA table_info(t1)",
        "PRAGMA table_xinfo(seq)",
        "EXPLAIN QUERY PLAN SELECT * FROM t1 WHERE a=3",
        "EXPLAIN QUERY PLAN SELECT * FROM t1 x, seq(x.a)",
        "CREATE VIRTUAL TABLE t2 USING nosuch",
        "CREATE VIRTUAL TABLE seq2 USING seq",
        "CREATE VIRTUAL TABLE t4 USING tab(fail)",
        "CREATE VIRTUAL TABLE t5 USING tab(nodecl)",
        "SELECT name FROM sqlite_master",
        "CREATE INDEX i ON t1(a)",
        "CREATE TRIGGER tr AFTER INSERT ON t1 BEGIN SELECT 1; END",
        "INSERT INTO t1 VALUES(1,2,3)",
        "CREATE VIRTUAL TABLE t1 USING tab",
        "CREATE VIRTUAL TABLE IF NOT EXISTS t1 USING tab",
        "CREATE VIRTUAL TABLE temp.t3 USING tab",
        "SELECT count(*) FROM t3",
        "DROP TABLE seq",
        "DROP TABLE t1",
        "SELECT * FROM t1",
        "SELECT name FROM sqlite_master",
    ] {
        run(&mut db, &out, s);
    }
    drop(db);
    let dir = std::env::temp_dir().join(format!("api_vtab_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("v.db");
    let path = path.to_str().unwrap();
    let mut db = Connection::open_default(path).unwrap();
    db.create_module("tab", Some(tab.clone()));
    run(
        &mut db,
        &out,
        "CREATE TABLE n(x); CREATE VIRTUAL TABLE v USING tab(1)",
    );
    drop(db);
    let mut db = Connection::open_default(path).unwrap();
    run(&mut db, &out, "SELECT count(*) FROM n");
    run(&mut db, &out, "SELECT count(*) FROM v");
    db.create_module("tab", Some(tab.clone()));
    run(&mut db, &out, "SELECT a FROM v WHERE a=2");
    run(&mut db, &out, "SELECT a FROM v WHERE a=3");
    db.create_module("tab", None);
    run(&mut db, &out, "SELECT a FROM v WHERE a=2");
    run(&mut db, &out, "DROP TABLE v");
    db.create_module("tab", Some(tab.clone()));
    run(&mut db, &out, "DROP TABLE v");
    run(&mut db, &out, "SELECT name FROM sqlite_master");
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
    let mut db = Connection::open_default(":memory:").unwrap();
    let kv: Arc<dyn Module> = Arc::new(KvModule(out.clone()));
    db.create_module("kv", Some(kv));
    for s in [
        "CREATE VIRTUAL TABLE w USING kv",
        "INSERT INTO w VALUES('a','apple'),('b','banana')",
        "INSERT INTO w(rowid,k,v) VALUES(10,'c','cherry')",
        "SELECT rowid,* FROM w",
        "UPDATE w SET v='avocado' WHERE rowid=1",
        "UPDATE w SET k=upper(k)",
        "UPDATE w SET rowid=rowid+100 WHERE k='C'",
        "SELECT rowid,* FROM w",
        "DELETE FROM w WHERE rowid=2",
        "INSERT INTO w(rowid,k,v) VALUES(110,'d','dup')",
        "INSERT OR REPLACE INTO w(rowid,k,v) VALUES(110,'d','date')",
        "INSERT OR IGNORE INTO w(rowid,k,v) VALUES(110,'e','x')",
        "INSERT OR FAIL INTO w(rowid,k,v) VALUES(111,'f','x'),(110,'e','x')",
        "SELECT rowid,* FROM w",
        "BEGIN; INSERT INTO w VALUES('f','fig'); SAVEPOINT s1; INSERT INTO w VALUES('g','grape'); ROLLBACK TO s1; RELEASE s1; COMMIT",
        "SELECT rowid,* FROM w",
        "BEGIN; DELETE FROM w; ROLLBACK",
        "SELECT count(*) FROM w",
        "SELECT k FROM w WHERE v MATCH 'an'",
        "SELECT k, v MATCH 'a' FROM w",
        "SELECT k FROM w WHERE instr(v,'ig')",
        "SELECT k, instr(v,'a') FROM w",
        "UPDATE w SET k='z' FROM (SELECT 1 AS one) AS o WHERE w.rowid=1",
        "SELECT rowid,* FROM w",
        "INSERT INTO w VALUES(1,2) ON CONFLICT DO NOTHING",
        "ALTER TABLE w RENAME TO w2",
        "SELECT k FROM w2",
        "CREATE TABLE w2_data(x); CREATE TABLE w2_other(x)",
        "PRAGMA table_list",
        "PRAGMA integrity_check",
        "CREATE VIRTUAL TABLE bad USING kv",
        "PRAGMA quick_check",
        "ALTER TABLE w2 ADD COLUMN z",
        "PRAGMA module_list",
        "DROP TABLE w2",
        "SELECT name FROM sqlite_master",
    ] {
        run(&mut db, &out, s);
    }
    drop(db);

    let got = out.lock().unwrap().clone();
    let want: Vec<String> = include_str!("data/api_vtab.expected")
        .lines()
        .map(String::from)
        .collect();
    for (i, (g, w)) in got.iter().zip(want.iter()).enumerate() {
        assert_eq!(
            g,
            w,
            "line {} differs\n{}",
            i + 1,
            got[i.saturating_sub(8)..=i].join("\n")
        );
    }
    assert_eq!(got.len(), want.len(), "{}", got.join("\n"));
}
