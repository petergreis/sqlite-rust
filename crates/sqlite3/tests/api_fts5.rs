//! The FTS5 extension (`ext/fts5`): the SQL scripts in `data/fts5`, then
//! an auxiliary function that calls each function of the extension API
//! and a tokenizer that adds synonyms.  The expected output is what the C
//! library gives with `tools/golden/api_fts5.c`.

use std::sync::{Arc, Mutex};

use sqlite3::connection::Connection;
use sqlite3::error::ErrorCode;
use sqlite3::ext::fts5::{
    self, AuxFunction, AuxResult, Fts5Context, Fts5Global, TOKEN_COLOCATED, TOKENIZE_QUERY,
    TokenFn, Tokenizer, TokenizerModule,
};
use sqlite3::utf::Encoding;
use sqlite3::vdbe::Mem;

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

fn script(out: &Out, name: &str, text: &str) {
    let mut db = Connection::open_default(":memory:").unwrap();
    fts5::init(&mut db).unwrap();
    push(out, format!("## {name}"));
    for line in text.lines() {
        let l = line.trim_end_matches(';');
        if !l.is_empty() {
            run(&mut db, out, l);
        }
    }
}

/// `probe(t, ...)`: a description of the row from every API function.
struct Probe;

impl AuxFunction for Probe {
    fn call(&self, api: &mut Fts5Context<'_>, args: &mut [Mem]) -> AuxResult {
        let mut b = String::new();
        let e = |b: &mut String, rc: ErrorCode| b.push_str(&format!("E{}", rc.0));
        let n_row = api.row_count().unwrap_or_else(|rc| {
            e(&mut b, rc);
            0
        });
        let n_tok = api.column_total_size(-1).unwrap_or_else(|rc| {
            e(&mut b, rc);
            0
        });
        let rowid = api.rowid();
        b.push_str(&format!(
            "r{rowid} c{} rows{n_row} tok{n_tok}",
            api.column_count()
        ));
        for i in 0..api.phrase_count() {
            let sz = api.phrase_size(i);
            b.push_str(&format!(" p{i}:{sz}"));
            for t in 0..sz {
                match api.query_token(i, t) {
                    Ok(z) => b.push_str(&format!("={}", String::from_utf8_lossy(&z))),
                    Err(rc) => e(&mut b, rc),
                }
            }
            let mut hits = 0;
            let rc = api.query_phrase(i, &mut |_| {
                hits += 1;
                ErrorCode::OK
            });
            if rc != ErrorCode::OK {
                e(&mut b, rc);
            }
            b.push_str(&format!(" hits{hits}"));
            match api.phrase_first(i) {
                Ok((mut it, mut c, mut o)) => {
                    while c >= 0 {
                        b.push_str(&format!(" ({c},{o})"));
                        api.phrase_next(&mut it, &mut c, &mut o);
                    }
                }
                Err(rc) => e(&mut b, rc),
            }
            match api.phrase_first_column(i) {
                Ok((mut it, mut c)) => {
                    while c >= 0 {
                        b.push_str(&format!(" [{c}]"));
                        api.phrase_next_column(&mut it, &mut c);
                    }
                }
                Err(rc) => e(&mut b, rc),
            }
        }
        let ni = api.inst_count().unwrap_or_else(|rc| {
            e(&mut b, rc);
            0
        });
        b.push_str(&format!(" inst{ni}"));
        for k in 0..ni {
            match api.inst(k) {
                Ok((ip, ic, io)) => {
                    b.push_str(&format!(" {ip}/{ic}/{io}"));
                    match api.inst_token(k, 0) {
                        Ok(z) => b.push_str(&format!(
                            ":{}",
                            String::from_utf8_lossy(&z.unwrap_or_default())
                        )),
                        Err(rc) => e(&mut b, rc),
                    }
                }
                Err(rc) => e(&mut b, rc),
            }
        }
        let past = api.inst(ni).err().unwrap_or(ErrorCode::OK);
        b.push_str(&format!(" past{}", past.0));
        for i in 0..api.column_count() {
            let s = api.column_size(i).unwrap_or_else(|rc| {
                e(&mut b, rc);
                0
            });
            b.push_str(&format!(" sz{s}"));
            match api.column_text(i) {
                Ok(Some(z)) => {
                    b.push_str(&format!(" '{}'", String::from_utf8_lossy(&z)));
                    let mut nt = 0;
                    api.tokenize(&z, None, &mut |_, _, _, _| {
                        nt += 1;
                        ErrorCode::OK
                    });
                    b.push_str(&format!(" ntok{nt}"));
                }
                Ok(None) => b.push_str(" null"),
                Err(rc) => e(&mut b, rc),
            }
        }
        let all = api.column_size(-1).unwrap_or(0);
        b.push_str(&format!(" all{all}"));
        let bad = api.column_size(99).err().unwrap_or(ErrorCode::OK);
        b.push_str(&format!(" bad{}", bad.0));
        let n = match api.auxdata().and_then(|d| d.downcast_mut::<i32>()) {
            Some(n) => {
                *n += 1;
                *n
            }
            None => {
                api.set_auxdata(Box::new(1i32));
                1
            }
        };
        b.push_str(&format!(" call{n}"));
        for a in args.iter_mut() {
            let t = a
                .value_text(Encoding::Utf8)
                .map_or("NULL".to_string(), |t| String::from_utf8_lossy(t).into());
            b.push_str(&format!(" arg{t}"));
        }
        Ok(Mem::from_text(b.as_bytes(), Encoding::Utf8))
    }
}

/// The "syn" tokenizer: lower-case ASCII words; "colour" also gives
/// "color", and in queries "big" also gives "large"; with the argument
/// "upper", tokens are upper case instead.
struct Syn {
    upper: bool,
}

impl Tokenizer for Syn {
    fn tokenize(
        &mut self,
        flags: i32,
        z: &[u8],
        _locale: Option<&[u8]>,
        x: &mut TokenFn<'_>,
    ) -> ErrorCode {
        let mut i = 0;
        while i < z.len() {
            while i < z.len() && !z[i].is_ascii_alphanumeric() {
                i += 1;
            }
            let st = i;
            let mut w = Vec::new();
            while i < z.len() && z[i].is_ascii_alphanumeric() {
                if w.len() < 255 {
                    w.push(if self.upper {
                        z[i].to_ascii_uppercase()
                    } else {
                        z[i].to_ascii_lowercase()
                    });
                }
                i += 1;
            }
            if w.is_empty() {
                break;
            }
            let rc = x(0, &w, st as i32, i as i32);
            if rc != ErrorCode::OK {
                return rc;
            }
            if w == b"colour" {
                let rc = x(TOKEN_COLOCATED, b"color", st as i32, i as i32);
                if rc != ErrorCode::OK {
                    return rc;
                }
            }
            if flags & TOKENIZE_QUERY != 0 && w == b"big" {
                let rc = x(TOKEN_COLOCATED, b"large", st as i32, i as i32);
                if rc != ErrorCode::OK {
                    return rc;
                }
            }
        }
        ErrorCode::OK
    }
}

struct SynModule;

impl TokenizerModule for SynModule {
    fn create(&self, _g: &Fts5Global, args: &[Vec<u8>]) -> Result<Box<dyn Tokenizer>, ErrorCode> {
        if args.iter().any(|a| a != b"upper") {
            return Err(ErrorCode::ERROR);
        }
        Ok(Box::new(Syn {
            upper: !args.is_empty(),
        }))
    }
}

#[test]
fn fts5() {
    let out: Out = Arc::new(Mutex::new(Vec::new()));
    script(&out, "basic.sql", include_str!("data/fts5/basic.sql"));
    script(&out, "opts.sql", include_str!("data/fts5/opts.sql"));
    script(&out, "big.sql", include_str!("data/fts5/big.sql"));
    script(&out, "tok.sql", include_str!("data/fts5/tok.sql"));
    script(&out, "q.sql", include_str!("data/fts5/q.sql"));
    script(&out, "loc.sql", include_str!("data/fts5/loc.sql"));
    script(&out, "stress.sql", include_str!("data/fts5/stress.sql"));

    push(&out, "## api");
    let mut db = Connection::open_default(":memory:").unwrap();
    let g = fts5::init(&mut db).unwrap();
    let rc = g.create_function(&mut db, "probe", Arc::new(Probe));
    push(&out, format!("probe {}", rc.0));
    let rc = g.create_tokenizer("syn", Arc::new(SynModule));
    push(&out, format!("syn {}", rc.0));
    let o = &out;
    for (d, detail) in ["full", "columns", "none"].iter().enumerate() {
        for s in [
            format!("CREATE VIRTUAL TABLE t{d} USING fts5(a, b, tokenize=syn, detail={detail})"),
            format!(
                "INSERT INTO t{d} VALUES('The colour of the big sea', 'a large boat'), ('Green colour', 'big big ship'), ('nothing here', 'at all')"
            ),
            format!("SELECT rowid, probe(t{d}, 'x', 2) FROM t{d} WHERE t{d} MATCH 'color OR big'"),
            format!("SELECT rowid, probe(t{d}) FROM t{d} WHERE t{d} MATCH 'colour' ORDER BY rank"),
            format!(
                "SELECT rowid, probe(t{d}) FROM t{d} WHERE t{d} MATCH 'b:big' ORDER BY rowid DESC"
            ),
            format!("SELECT rowid, probe(t{d}) FROM t{d} WHERE t{d} MATCH 'gr*'"),
            format!(
                "SELECT rowid, highlight(t{d}, 0, '[', ']'), highlight(t{d}, 1, '[', ']') FROM t{d} WHERE t{d} MATCH 'big'"
            ),
            format!("SELECT rowid, bm25(t{d}) FROM t{d} WHERE t{d} MATCH 'colour' ORDER BY rank"),
        ] {
            run(&mut db, o, &s);
        }
    }
    for s in [
        "SELECT rowid, probe(t0) FROM t0 WHERE t0 MATCH '\"colour of\"'",
        "SELECT rowid, probe(t0) FROM t0 WHERE t0 MATCH 'NEAR(sea boat, 5)'",
        "SELECT probe(t0) FROM t0",
        "SELECT probe(1)",
        "SELECT probe(t0) FROM t0 WHERE t0 MATCH '*id'",
        "CREATE VIRTUAL TABLE u USING fts5(a, tokenize='syn upper')",
        "INSERT INTO u VALUES('Hello big World')",
        "SELECT rowid, probe(u) FROM u WHERE u MATCH 'HELLO'",
        "SELECT rowid FROM u WHERE u MATCH 'hello'",
        "CREATE VIRTUAL TABLE v USING fts5(a, tokenize='syn bad')",
        "CREATE VIRTUAL TABLE w USING fts5(a, b UNINDEXED, content='', contentless_delete=1, tokenize=syn)",
        "INSERT INTO w(rowid, a, b) VALUES(7, 'colour me big', 'u')",
        "SELECT rowid, probe(w) FROM w WHERE w MATCH 'color'",
    ] {
        run(&mut db, o, s);
    }
    drop(db);

    let got = out.lock().unwrap().clone();
    let want: Vec<String> = include_str!("data/api_fts5.expected")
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
