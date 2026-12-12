//! Virtual tables (`sqlite3_create_module`, `sqlite3_declare_vtab`, CREATE
//! VIRTUAL TABLE, table-valued functions, and what the planner offers
//! `xBestIndex`).  The expected output is what the C library gives with
//! the same two modules (`tools/golden/api_vtab.c`).

use std::sync::{Arc, Mutex};

use sqlite3::connection::Connection;
use sqlite3::error::ErrorCode;
use sqlite3::vdbe::func::FuncContext;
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
