//! `ext/misc/csv.c` (as testfixture builds it, with `SQLITE_TEST`): the
//! virtual table `csv(filename=FILE | data=TEXT, schema=, columns=N,
//! header=BOOL, testflags=N)` over RFC 4180 CSV text, and `csv_wr`, the
//! same with an `xUpdate` that says the table is read-only.

use std::sync::Arc;

use sqlite3::connection::{limit, Connection};
use sqlite3::error::ErrorCode;
use sqlite3::vdbe::func::FuncContext;
use sqlite3::vdbe::mem::Mem;
use sqlite3::vtab::{
    config, constraint_op as op, CreateKind, IndexInfo, Module, VTab, VTabCursor, VtabError,
    VtabResult,
};

/// C's `EOF`
const EOF: i32 = -1;
/// `CSV_MXERR`
const MXERR: usize = 200;
/// `CSVTEST_FIDX`
const TEST_FIDX: u32 = 1;

/// `CsvReader`
#[derive(Default)]
struct Reader {
    /// `zIn`: all the text (a file is read whole when opened).
    input: Vec<u8>,
    /// `iIn`
    i_in: usize,
    /// `z`, `n`: the field read; `None` while nothing was ever stored.
    z: Option<Vec<u8>>,
    /// `nLine`
    n_line: i64,
    /// `bNotFirst`
    not_first: bool,
    /// `cTerm` (as a C `char`)
    c_term: i32,
    /// `zErr`
    err: String,
}

/// C's `isspace` in the C locale.
fn is_space(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r')
}

/// `(char)c`, as an `int` again.
fn as_char(c: i32) -> i32 {
    i32::from(c as u8 as i8)
}

impl Reader {
    /// `csv_errmsg`: at most `CSV_MXERR`-1 bytes.
    fn errmsg(&mut self, m: String) {
        let mut m = m.into_bytes();
        m.truncate(MXERR - 1);
        self.err = String::from_utf8_lossy(&m).into_owned();
    }

    /// `csv_reader_open`
    fn open(&mut self, filename: Option<&[u8]>, data: Option<&[u8]>) -> bool {
        match filename {
            Some(f) => match std::fs::read(String::from_utf8_lossy(f).as_ref()) {
                Ok(d) => self.input = d,
                Err(_) => {
                    *self = Reader::default();
                    self.errmsg(format!(
                        "cannot open '{}' for reading",
                        String::from_utf8_lossy(f)
                    ));
                    return false;
                }
            },
            None => {
                let d = data.unwrap_or_default();
                let n = d.iter().position(|&c| c == 0).unwrap_or(d.len());
                self.input = d[..n].to_vec();
            }
        }
        true
    }

    /// `csv_getc`
    fn getc(&mut self) -> i32 {
        match self.input.get(self.i_in) {
            Some(&c) => {
                self.i_in += 1;
                i32::from(c)
            }
            None => EOF,
        }
    }

    /// `csv_append`
    fn append(&mut self, c: i32) {
        self.z.get_or_insert_with(Vec::new).push(c as u8);
    }

    /// `csv_read_one_field`: the next field (`None` at the end, or before
    /// anything was stored).
    fn read_one_field(&mut self) -> Option<Vec<u8>> {
        if let Some(z) = &mut self.z {
            z.clear();
        }
        let mut c = self.getc();
        if c == EOF {
            self.c_term = EOF;
            return None;
        }
        if c == i32::from(b'"') {
            let (mut pc, mut ppc) = (0, 0);
            let start_line = self.n_line;
            let q = i32::from(b'"');
            loop {
                c = self.getc();
                if c <= q || pc == q {
                    if c == i32::from(b'\n') {
                        self.n_line += 1;
                    }
                    if c == q && pc == q {
                        pc = 0;
                        continue;
                    }
                    if (c == i32::from(b',') && pc == q)
                        || (c == i32::from(b'\n') && pc == q)
                        || (c == i32::from(b'\n') && pc == i32::from(b'\r') && ppc == q)
                        || (c == EOF && pc == q)
                    {
                        if let Some(z) = &mut self.z {
                            while let Some(last) = z.pop() {
                                if last == b'"' {
                                    break;
                                }
                            }
                        }
                        self.c_term = as_char(c);
                        break;
                    }
                    if pc == q && c != i32::from(b'\r') {
                        self.errmsg(format!(
                            "line {}: unescaped \" character",
                            self.n_line as i32
                        ));
                        break;
                    }
                    if c == EOF {
                        self.errmsg(format!(
                            "line {}: unterminated \"-quoted field\n",
                            start_line as i32
                        ));
                        self.c_term = as_char(c);
                        break;
                    }
                }
                self.append(c);
                ppc = pc;
                pc = c;
            }
        } else {
            // A UTF-8 byte-order mark before the first field is skipped.
            if c & 0xff == 0xef && !self.not_first {
                self.append(c);
                c = self.getc();
                if c & 0xff == 0xbb {
                    self.append(c);
                    c = self.getc();
                    if c & 0xff == 0xbf {
                        self.not_first = true;
                        if let Some(z) = &mut self.z {
                            z.clear();
                        }
                        return self.read_one_field();
                    }
                }
            }
            while c > i32::from(b',') || (c != EOF && c != i32::from(b',') && c != i32::from(b'\n'))
            {
                self.append(c);
                c = self.getc();
            }
            if c == i32::from(b'\n') {
                self.n_line += 1;
                if let Some(z) = &mut self.z {
                    if z.last() == Some(&b'\r') {
                        z.pop();
                    }
                }
            }
            self.c_term = as_char(c);
        }
        self.not_first = true;
        self.z.clone()
    }
}

/// `csv_skip_whitespace`
fn skip_ws(z: &[u8]) -> &[u8] {
    let n = z.iter().take_while(|&&c| is_space(c)).count();
    &z[n..]
}

/// `csv_parameter`: the value of "TAG = VALUE", if `z` is that.
fn parameter<'a>(tag: &[u8], z: &'a [u8]) -> Option<&'a [u8]> {
    let z = skip_ws(z);
    if !z.starts_with(tag) {
        return None;
    }
    let z = skip_ws(&z[tag.len()..]);
    if z.first() != Some(&b'=') {
        return None;
    }
    Some(skip_ws(&z[1..]))
}

/// `csv_dequote`
fn dequote(z: &[u8]) -> Vec<u8> {
    let q = match z.first() {
        Some(&q @ (b'\'' | b'"')) => q,
        _ => return z.to_vec(),
    };
    let n = z.len();
    if n < 2 || z[n - 1] != q {
        return z.to_vec();
    }
    let mut out = Vec::new();
    let mut i = 1;
    while i < n - 1 {
        if z[i] == q && z[i + 1] == q {
            i += 1;
        }
        out.push(z[i]);
        i += 1;
    }
    out
}

/// `csv_boolean`
fn boolean(z: &[u8]) -> Option<bool> {
    let eq = |a: &str| z.eq_ignore_ascii_case(a.as_bytes());
    if eq("yes") || eq("on") || eq("true") || z == b"1" {
        Some(true)
    } else if eq("no") || eq("off") || eq("false") || z == b"0" {
        Some(false)
    } else {
        None
    }
}

/// `csv_boolean_parameter`: "TAG = BOOLEAN" or just "TAG".
fn boolean_parameter(tag: &[u8], z: &[u8]) -> Option<bool> {
    let z = skip_ws(z);
    if !z.starts_with(tag) {
        return None;
    }
    let z = skip_ws(&z[tag.len()..]);
    if z.is_empty() {
        return Some(true);
    }
    if z[0] != b'=' {
        return None;
    }
    boolean(skip_ws(&z[1..]))
}

/// C's `atoi`
fn atoi(z: &[u8]) -> i64 {
    let z = skip_ws(z);
    let (neg, d) = match z.first() {
        Some(b'-') => (true, &z[1..]),
        Some(b'+') => (false, &z[1..]),
        _ => (false, z),
    };
    let n = d
        .iter()
        .take_while(|c| c.is_ascii_digit())
        .fold(0i64, |a, &c| {
            a.wrapping_mul(10).wrapping_add(i64::from(c - b'0'))
        });
    if neg {
        -n
    } else {
        n
    }
}

/// `%w`: double the double quotes; NULL is "(NULL)".
fn quote_w(z: Option<&[u8]>) -> String {
    match z {
        Some(z) => {
            let n = z.iter().position(|&c| c == 0).unwrap_or(z.len());
            String::from_utf8_lossy(&z[..n]).replace('"', "\"\"")
        }
        None => "(NULL)".to_string(),
    }
}

/// `CsvModule`, or `CsvModuleFauxWrite` (`csv_wr`).
struct Csv {
    faux_write: bool,
}

/// `CsvTable`
struct Table {
    filename: Option<Vec<u8>>,
    data: Option<Vec<u8>>,
    /// `iStart`: where the rows start.
    start: usize,
    n_col: usize,
    tst_flags: u32,
    faux_write: bool,
}

/// `CsvCursor`
struct Cursor {
    rdr: Reader,
    values: Vec<Option<Vec<u8>>>,
    rowid: i64,
    n_col: usize,
    start: usize,
}

impl Csv {
    /// `csvtabConnect`
    fn connect_csv(&self, db: &mut Connection, args: &[Vec<u8>]) -> Result<Box<dyn VTab>, Reader> {
        let mut rdr = Reader::default();
        let mut header: Option<bool> = None;
        let mut tst_flags = 0u32;
        let mut n_col: i64 = -99;
        let names: [&[u8]; 3] = [b"filename", b"data", b"schema"];
        let mut values: [Option<Vec<u8>>; 3] = [None, None, None];
        for z in args.iter().skip(3) {
            let mut matched = false;
            for (j, name) in names.iter().enumerate() {
                if let Some(v) = parameter(name, z) {
                    matched = true;
                    rdr.err.clear();
                    if values[j].is_some() {
                        rdr.errmsg(format!(
                            "more than one '{}' parameter",
                            String::from_utf8_lossy(name)
                        ));
                        return Err(rdr);
                    }
                    // (csv_trim_whitespace() trims nothing: it starts at the
                    // terminator.)
                    let n = v.iter().position(|&c| c == 0).unwrap_or(v.len());
                    values[j] = Some(dequote(&v[..n]));
                    break;
                }
            }
            if matched {
                continue;
            }
            if let Some(b) = boolean_parameter(b"header", z) {
                if header.is_some() {
                    rdr.errmsg("more than one 'header' parameter".to_string());
                    return Err(rdr);
                }
                header = Some(b);
            } else if let Some(v) = parameter(b"testflags", z) {
                tst_flags = atoi(v) as u32;
            } else if let Some(v) = parameter(b"columns", z) {
                if n_col > 0 {
                    rdr.errmsg("more than one 'columns' parameter".to_string());
                    return Err(rdr);
                }
                n_col = i64::from(atoi(v) as i32);
                let mx = i64::from(db.limit(limit::COLUMN));
                if n_col <= 0 {
                    rdr.errmsg("column= value must be positive".to_string());
                    return Err(rdr);
                } else if n_col > mx {
                    rdr.errmsg(format!("column= value too big, max {mx}"));
                    return Err(rdr);
                }
            } else {
                rdr.errmsg(format!("bad parameter: '{}'", String::from_utf8_lossy(z)));
                return Err(rdr);
            }
        }
        let [filename, data, schema] = values;
        if filename.is_none() == data.is_none() {
            rdr.errmsg("must specify either filename= or data= but not both".to_string());
            return Err(rdr);
        }
        let b_header = header.map_or(-1, i32::from);
        if (n_col <= 0 || b_header == 1) && !rdr.open(filename.as_deref(), data.as_deref()) {
            return Err(rdr);
        }
        let table_cols;
        let schema = match schema {
            None => {
                let mut s = String::from("CREATE TABLE x(");
                let mut sep = "";
                let mut i_col: i64 = 0;
                if n_col < 0 && b_header < 1 {
                    n_col = 0;
                    loop {
                        rdr.read_one_field();
                        n_col += 1;
                        if rdr.c_term != i32::from(b',') {
                            break;
                        }
                    }
                }
                if n_col > 0 && b_header < 1 {
                    for i in 0..n_col {
                        s.push_str(&format!("{sep}c{i} TEXT"));
                        sep = ",";
                    }
                } else {
                    loop {
                        let z = rdr.read_one_field();
                        if (n_col > 0 && i_col < n_col) || (n_col < 0 && b_header != 0) {
                            s.push_str(&format!("{sep}\"{}\" TEXT", quote_w(z.as_deref())));
                            sep = ",";
                            i_col += 1;
                        }
                        if rdr.c_term != i32::from(b',') {
                            break;
                        }
                    }
                    if n_col < 0 {
                        n_col = i_col;
                    } else {
                        while i_col < n_col {
                            i_col += 1;
                            s.push_str(&format!("{sep}c{i_col} TEXT"));
                            sep = ",";
                        }
                    }
                }
                table_cols = n_col;
                s.push(')');
                s
            }
            Some(sc) => {
                if n_col < 0 {
                    let mut n = 0;
                    loop {
                        rdr.read_one_field();
                        n += 1;
                        if rdr.c_term != i32::from(b',') {
                            break;
                        }
                    }
                    table_cols = n;
                } else {
                    table_cols = n_col;
                }
                String::from_utf8_lossy(&sc).into_owned()
            }
        };
        let start = if b_header == 1 { rdr.i_in } else { 0 };
        let rc = db.declare_vtab(&schema);
        if rc != ErrorCode::OK {
            let mut r = Reader::default();
            let msg = String::from_utf8_lossy(&db.errmsg()).into_owned();
            r.errmsg(format!("bad schema: '{schema}' - {msg}"));
            return Err(r);
        }
        db.vtab_config(config::DIRECTONLY, 0);
        Ok(Box::new(Table {
            filename,
            data,
            start,
            n_col: table_cols.max(0) as usize,
            tst_flags,
            faux_write: self.faux_write,
        }))
    }
}

impl Module for Csv {
    fn connect(&self, db: &mut Connection, args: &[Vec<u8>]) -> VtabResult<Box<dyn VTab>> {
        self.connect_csv(db, args).map_err(|r| {
            if r.err.is_empty() {
                VtabError::code(ErrorCode::ERROR)
            } else {
                VtabError::error(r.err.into_bytes())
            }
        })
    }

    fn create_kind(&self) -> CreateKind {
        CreateKind::Separate
    }

    fn has_update(&self) -> Option<bool> {
        Some(self.faux_write)
    }
}

impl VTab for Table {
    /// `csvtabBestIndex`
    fn best_index(&mut self, p: &mut IndexInfo) -> VtabResult<()> {
        p.estimated_cost = 1_000_000.0;
        if self.tst_flags & TEST_FIDX != 0 {
            // An unrealistic plan for testing: any ==, LIKE or GLOB is
            // "used" (not omitted).  (C sets the usage of the n-th such
            // constraint by its count, not its index.)
            let mut n = 0;
            for i in 0..p.constraints.len() {
                let c = p.constraints[i];
                if !c.usable {
                    continue;
                }
                if c.op == op::EQ || c.op == op::LIKE || c.op == op::GLOB {
                    p.estimated_cost = 10.0;
                    p.usage[n].argv_index = n as i32 + 1;
                    n += 1;
                }
            }
        }
        Ok(())
    }

    /// `csvtabOpen`
    fn open(&mut self) -> VtabResult<Box<dyn VTabCursor>> {
        let mut rdr = Reader::default();
        if !rdr.open(self.filename.as_deref(), self.data.as_deref()) {
            return Err(VtabError::error(rdr.err.into_bytes()));
        }
        Ok(Box::new(Cursor {
            rdr,
            values: vec![None; self.n_col],
            rowid: 0,
            n_col: self.n_col,
            start: self.start,
        }))
    }

    fn writable(&self) -> bool {
        self.faux_write
    }
}

impl Cursor {
    /// `csvtabNext`
    fn advance(&mut self) {
        let mut i = 0;
        let mut z;
        loop {
            z = self.rdr.read_one_field();
            let Some(field) = &z else {
                break;
            };
            if i < self.n_col {
                self.values[i] = Some(field.clone());
                i += 1;
            }
            if self.rdr.c_term != i32::from(b',') {
                break;
            }
        }
        if z.is_none() && i == 0 {
            self.rowid = -1;
        } else {
            self.rowid += 1;
            for v in &mut self.values[i..] {
                *v = None;
            }
        }
    }
}

impl VTabCursor for Cursor {
    /// `csvtabFilter`
    fn filter(
        &mut self,
        _db: &mut Connection,
        _n: i32,
        _s: Option<&[u8]>,
        _a: &mut [Mem],
    ) -> VtabResult<()> {
        self.rowid = 0;
        // (The field buffer is made now, so an empty first field is not
        // taken for the end.)
        self.rdr.append(0);
        self.rdr.i_in = self.start;
        self.advance();
        Ok(())
    }

    fn next(&mut self, _db: &mut Connection) -> VtabResult<()> {
        self.advance();
        Ok(())
    }

    fn eof(&self) -> bool {
        self.rowid < 0
    }

    /// `csvtabColumn`: the text up to its first NUL.
    fn column(
        &mut self,
        _db: &mut Connection,
        ctx: &mut FuncContext<'_>,
        i: i32,
    ) -> VtabResult<()> {
        if let Some(Some(v)) = usize::try_from(i).ok().and_then(|i| self.values.get(i)) {
            let n = v.iter().position(|&c| c == 0).unwrap_or(v.len());
            ctx.result_text(&v[..n]);
        }
        Ok(())
    }

    fn rowid(&mut self, _db: &mut Connection) -> VtabResult<i64> {
        Ok(self.rowid)
    }
}

/// `sqlite3_csv_init`
pub(super) fn init(db: &mut Connection) -> ErrorCode {
    let rc = db.create_module("csv", Some(Arc::new(Csv { faux_write: false })));
    if rc != ErrorCode::OK {
        return rc;
    }
    db.create_module("csv_wr", Some(Arc::new(Csv { faux_write: true })))
}
