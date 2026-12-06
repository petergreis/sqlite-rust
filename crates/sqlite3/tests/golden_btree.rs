//! The b-tree read path against C.
//!
//! `tools/golden/btree_golden.c` (built against the amalgamation) walks
//! every b-tree of the databases in `tests/data/btree/` with C cursors and
//! records what each call returns in `tests/data/btree.txt`.  This test
//! makes the same calls in the same order through [`Btree`] and must print
//! the same lines.
//!
//! Index seeks need record comparison, which belongs to the VDBE (a later
//! phase).  The test brings its own comparator that follows
//! `sqlite3VdbeRecordCompareWithSkip` for the value types the databases
//! hold, with no collating sequences (BINARY), as the C harness's KeyInfo
//! has.

#![cfg(unix)]

use std::fmt::Write as _;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use sqlite3::btree::{self, Btree, CursorId, DbConfig, KeyInfo, UnpackedKey};
use sqlite3::error::{ErrorCode, Result};
use sqlite3::os::{vfs_find, FileName, OpenFlags};
use sqlite3::util::varint::{get_varint32, varint_len};

// ---------------------------------------------------------------------------
// A record comparator (the VDBE's job in the real library)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum Val {
    Null,
    Int(i64),
    Real(f64),
    Text(Vec<u8>),
    Blob(Vec<u8>),
}

fn serial_len(t: u32) -> usize {
    match t {
        0 | 8..=11 => 0,
        1 => 1,
        2 => 2,
        3 => 3,
        4 => 4,
        5 => 6,
        6 | 7 => 8,
        n => ((n - 12) / 2) as usize,
    }
}

fn byte(a: &[u8], i: usize) -> u8 {
    a.get(i).copied().unwrap_or(0)
}

fn decode_int(t: u32, a: &[u8], d: usize) -> i64 {
    let n = match t {
        8 => return 0,
        9 => return 1,
        1..=4 => t as usize,
        5 => 6,
        _ => 8,
    };
    let mut v: i64 = if byte(a, d) & 0x80 != 0 { -1 } else { 0 };
    for i in 0..n {
        v = (v << 8) | i64::from(byte(a, d + i));
    }
    v
}

fn decode_real(a: &[u8], d: usize) -> f64 {
    let mut b = [0u8; 8];
    for (i, x) in b.iter_mut().enumerate() {
        *x = byte(a, d + i);
    }
    f64::from_be_bytes(b)
}

fn int_float_cmp(i: i64, r: f64) -> i32 {
    // sqlite3IntFloatCompare (enough for the test data)
    if r.is_nan() {
        return 1;
    }
    let x = i as f64;
    if x < r {
        -1
    } else if x > r {
        1
    } else {
        0
    }
}

/// `sqlite3VdbeRecordUnpack`, keeping at most `max` fields.
fn unpack(a: &[u8], max: usize) -> Vec<Val> {
    let mut out = Vec::new();
    let (sz_hdr, mut idx) = get_varint32(a);
    let sz_hdr = sz_hdr as usize;
    let mut d = sz_hdr;
    while idx < sz_hdr && d <= a.len() {
        let (t, n) = get_varint32(&a[idx.min(a.len())..]);
        idx += n;
        let len = serial_len(t);
        let v = match t {
            0 | 10 | 11 => Val::Null,
            7 => Val::Real(decode_real(a, d)),
            1..=9 => Val::Int(decode_int(t, a, d)),
            _ => {
                let s = a.get(d..(d + len).min(a.len())).unwrap_or(&[]).to_vec();
                if t & 1 == 1 {
                    Val::Text(s)
                } else {
                    Val::Blob(s)
                }
            }
        };
        out.push(v);
        d += len;
        if out.len() >= max {
            break;
        }
    }
    out
}

struct TestKey {
    vals: Vec<Val>,
    n_field: usize,
    default_rc: i32,
    err: ErrorCode,
}

impl UnpackedKey for TestKey {
    fn compare(&mut self, a: &[u8]) -> i32 {
        let n_key = a.len();
        let (sz_hdr, mut idx1) = get_varint32(a);
        let sz_hdr = sz_hdr as usize;
        let mut d1 = sz_hdr;
        if d1 > n_key {
            self.err = ErrorCode::CORRUPT;
            return 0;
        }
        let mut i = 0;
        loop {
            let (st, _) = get_varint32(&a[idx1.min(n_key)..]);
            let rc = match &self.vals[i] {
                Val::Int(r) => {
                    if st >= 10 {
                        if st == 10 {
                            -1
                        } else {
                            1
                        }
                    } else if st == 0 {
                        -1
                    } else if st == 7 {
                        -int_float_cmp(*r, decode_real(a, d1))
                    } else {
                        let l = decode_int(st, a, d1);
                        (l > *r) as i32 - (l < *r) as i32
                    }
                }
                Val::Real(r) => {
                    if st >= 10 {
                        if st == 10 {
                            -1
                        } else {
                            1
                        }
                    } else if st == 0 {
                        -1
                    } else if st == 7 {
                        let l = decode_real(a, d1);
                        if l.is_nan() || l < *r {
                            -1
                        } else if l > *r {
                            1
                        } else {
                            0
                        }
                    } else {
                        int_float_cmp(decode_int(st, a, d1), *r)
                    }
                }
                Val::Text(t) => {
                    if st < 12 {
                        -1
                    } else if st & 1 == 0 {
                        1
                    } else {
                        let n = ((st - 12) / 2) as usize;
                        if d1 + n > n_key || i >= 20 {
                            self.err = ErrorCode::CORRUPT;
                            return 0;
                        }
                        match a[d1..d1 + n].cmp(&t[..]) {
                            std::cmp::Ordering::Less => -1,
                            std::cmp::Ordering::Greater => 1,
                            std::cmp::Ordering::Equal => 0,
                        }
                    }
                }
                Val::Blob(b) => {
                    if st < 12 || st & 1 == 1 {
                        -1
                    } else {
                        let n = ((st - 12) / 2) as usize;
                        if d1 + n > n_key {
                            self.err = ErrorCode::CORRUPT;
                            return 0;
                        }
                        match a[d1..d1 + n].cmp(&b[..]) {
                            std::cmp::Ordering::Less => -1,
                            std::cmp::Ordering::Greater => 1,
                            std::cmp::Ordering::Equal => 0,
                        }
                    }
                }
                Val::Null => {
                    let st1 = u32::from(byte(a, idx1));
                    if st1 == 0 || st1 == 10 || (st1 == 7 && decode_real(a, d1).is_nan()) {
                        0
                    } else {
                        1
                    }
                }
            };
            if rc != 0 {
                return rc;
            }
            i += 1;
            if i == self.n_field {
                break;
            }
            d1 += serial_len(st);
            if d1 > n_key {
                break;
            }
            idx1 += varint_len(u64::from(st));
            if idx1 >= sz_hdr {
                break;
            }
        }
        self.default_rc
    }
    fn err_code(&self) -> ErrorCode {
        self.err
    }
    fn clear_err(&mut self) {
        self.err = ErrorCode::OK;
    }
}

/// `sqlite3KeyInfoAlloc(db, 20, 0)`: 20 key fields, BINARY collation.
struct TestKeyInfo;

impl KeyInfo for TestKeyInfo {
    fn unpack(&self, key: &[u8]) -> Result<Box<dyn UnpackedKey>> {
        let vals = unpack(key, 21);
        if vals.is_empty() || vals.len() > 20 {
            return Err(ErrorCode::CORRUPT);
        }
        Ok(Box::new(TestKey {
            n_field: vals.len(),
            vals,
            default_rc: 0,
            err: ErrorCode::OK,
        }))
    }
}

// ---------------------------------------------------------------------------
// The walk
// ---------------------------------------------------------------------------

struct Rng(u64);
impl Rng {
    fn rnd(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as u32
    }
    fn n(&mut self, n: u32) -> u32 {
        self.rnd() % n
    }
}

fn fnv(a: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in a {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x100_0000_01b3);
    }
    h
}

fn code<T>(r: &Result<T>) -> i32 {
    match r {
        Ok(_) => 0,
        Err(e) => e.0,
    }
}

struct Walker {
    bt: Btree,
    out: String,
    rng: Rng,
    keys: Vec<i64>,
    recs: Vec<Vec<u8>>,
}

impl Walker {
    fn payload(&mut self, c: CursorId) -> (u32, Result<Vec<u8>>) {
        let n = self.bt.payload_size(c);
        let mut a = vec![0u8; n as usize];
        let r = self.bt.payload(c, 0, &mut a);
        (n, r.map(|()| a))
    }

    fn print_entry(&mut self, c: CursorId, int_key: bool, n: usize) {
        let (n_payload, r) = self.payload(c);
        let n_local = self.bt.payload_fetch(c).len();
        let h = r.as_ref().map(|a| fnv(a)).unwrap_or(0);
        let off = self.bt.offset(c);
        if int_key {
            let k = self.bt.integer_key(c);
            write!(self.out, "e {k} {n_payload} {h:016x} {off} {n_local}").unwrap();
        } else {
            write!(self.out, "e {n_payload} {h:016x} {off} {n_local}").unwrap();
        }
        if let Err(e) = &r {
            write!(self.out, " rc={}", e.0).unwrap();
        }
        if n % 37 == 0 {
            write!(self.out, " est={}", self.bt.row_count_est(c)).unwrap();
        }
        self.out.push('\n');
        self.keys
            .push(if int_key { self.bt.integer_key(c) } else { 0 });
        self.recs
            .push(r.unwrap_or_else(|_| vec![0; n_payload as usize]));
    }

    fn print_at(&mut self, c: CursorId, int_key: bool) {
        if self.bt.eof(c) {
            self.out.push_str(" eof");
        } else if int_key {
            write!(self.out, " at={}", self.bt.integer_key(c)).unwrap();
        } else {
            let (_, r) = self.payload(c);
            let h = r.map(|a| fnv(&a)).unwrap_or(0);
            write!(self.out, " at={h:016x}").unwrap();
        }
    }

    fn next_after(&mut self, c: CursorId, int_key: bool) {
        let r = self.bt.next(c);
        write!(self.out, " next={}", code(&r)).unwrap();
        self.print_at(c, int_key);
        self.out.push('\n');
    }

    fn walk_tree(&mut self, root: u32, int_key: bool) {
        let ki: Option<Arc<dyn KeyInfo>> = if int_key {
            None
        } else {
            Some(Arc::new(TestKeyInfo))
        };
        let c = match self.bt.cursor(root, 0, ki) {
            Ok(c) => c,
            Err(e) => {
                writeln!(self.out, "tree {root} {} {}", int_key as i32, e.0).unwrap();
                return;
            }
        };
        writeln!(self.out, "tree {root} {} 0", int_key as i32).unwrap();
        self.keys.clear();
        self.recs.clear();

        // Forward.
        let r = self.bt.first(c);
        writeln!(
            self.out,
            "first {} {}",
            code(&r),
            r.as_ref().map_or(0, |&e| e as i32)
        )
        .unwrap();
        let mut rc = code(&r);
        let mut n = 0;
        while rc == 0 && !self.bt.eof(c) {
            self.print_entry(c, int_key, n);
            n += 1;
            rc = code(&self.bt.next(c));
        }
        writeln!(self.out, "end {rc}").unwrap();

        // Backward.
        let r = self.bt.last(c);
        writeln!(
            self.out,
            "last {} {}",
            code(&r),
            r.as_ref().map_or(0, |&e| e as i32)
        )
        .unwrap();
        let mut rc = code(&r);
        let mut n = 0;
        while rc == 0 && !self.bt.eof(c) {
            if n % 5 == 0 {
                self.out.push('p');
                self.print_at(c, int_key);
                self.out.push('\n');
            }
            n += 1;
            rc = code(&self.bt.previous(c));
        }
        writeln!(self.out, "end {rc} {n}").unwrap();

        let r = self.bt.count(c);
        writeln!(
            self.out,
            "count {} {}",
            code(&r),
            r.as_ref().copied().unwrap_or(-1)
        )
        .unwrap();

        // Seeks.
        let n_key = self.keys.len();
        if int_key {
            let extra = [0i64, 1, -2, i64::MAX, i64::MIN, 1_000_000, 4_294_967_295];
            for i in 0..n_key + extra.len() {
                let k = if i < n_key {
                    if i % 3 != 0 {
                        continue;
                    }
                    self.keys[i]
                } else {
                    extra[i - n_key]
                };
                for d in -1i64..=1 {
                    if (d < 0 && k == i64::MIN) || (d > 0 && k == i64::MAX) {
                        continue;
                    }
                    let kk = k + d;
                    let id = i as i64 + d;
                    let bias = id & 1 == 1;
                    let r = self.bt.table_moveto(c, kk, bias);
                    write!(
                        self.out,
                        "s {kk} {} {} {}",
                        bias as i32,
                        code(&r),
                        r.as_ref().copied().unwrap_or(0)
                    )
                    .unwrap();
                    self.print_at(c, int_key);
                    if id % 4 == 0 {
                        self.next_after(c, int_key);
                    } else {
                        self.out.push('\n');
                    }
                }
            }
        } else if n_key > 0 {
            for i in (0..n_key).step_by(2) {
                for mode in 0..4 {
                    let mut vals = unpack(&self.recs[i], 21);
                    let mut key_n = vals.len();
                    let mut default_rc = 0;
                    match mode {
                        1 => {
                            key_n = 1;
                            default_rc = -1;
                        }
                        2 => {
                            key_n = 1;
                            default_rc = 1;
                        }
                        3 => default_rc = 1,
                        _ => {}
                    }
                    vals.truncate(vals.len().max(1));
                    let mut key = TestKey {
                        vals,
                        n_field: key_n,
                        default_rc,
                        err: ErrorCode::OK,
                    };
                    let r = self.bt.index_moveto(c, &mut key);
                    write!(
                        self.out,
                        "x {i} {mode} {} {}",
                        code(&r),
                        r.as_ref().copied().unwrap_or(0).signum()
                    )
                    .unwrap();
                    self.print_at(c, int_key);
                    if (i + mode) % 3 == 0 {
                        self.next_after(c, int_key);
                    } else {
                        self.out.push('\n');
                    }
                }
            }
        }

        // Save and restore.
        let mut i = 0;
        while i < n_key {
            let mut rc = code(&self.bt.first(c));
            let mut j = 0;
            while j < i && rc == 0 {
                rc = code(&self.bt.next(c));
                j += 1;
            }
            if rc == 0 {
                rc = code(&self.bt.save_cursor_position(c));
            }
            write!(self.out, "r {i} {rc} st={}", self.bt.cursor_state(c)).unwrap();
            if rc == 0 {
                let r = self.bt.cursor_restore(c);
                let diff = match &r {
                    Ok(d) => *d as i32,
                    Err(_) => 1,
                };
                write!(
                    self.out,
                    " {} {diff} st={} skip={}",
                    code(&r),
                    self.bt.cursor_state(c),
                    self.bt.cursor_skip_next(c)
                )
                .unwrap();
                self.print_at(c, int_key);
            }
            self.next_after(c, int_key);
            i += 1 + n_key / 7;
        }

        // Partial reads through overflow chains.
        let mut rc = code(&self.bt.first(c));
        let mut n = 0;
        while rc == 0 && !self.bt.eof(c) {
            let n_payload = self.bt.payload_size(c);
            let n_local = self.bt.payload_fetch(c).len() as u32;
            if n_payload > n_local {
                for k in 0..4 {
                    let mut off = self.rng.n(n_payload);
                    let mut amt = self.rng.n(n_payload - off) + 1;
                    if k == 3 {
                        off = n_payload - 1;
                        amt = 1;
                    }
                    let mut a = vec![0u8; amt as usize];
                    let r = self.bt.payload(c, off, &mut a);
                    let h = if r.is_ok() { fnv(&a) } else { 0 };
                    writeln!(self.out, "o {n} {off} {amt} {} {h:016x}", code(&r)).unwrap();
                }
            }
            n += 1;
            rc = code(&self.bt.next(c));
        }
        self.bt.close_cursor(c);
    }
}

fn data_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data")
}

fn scratch(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("sqlite-rs-btree-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// Split the golden file into one section per database.
fn sections(golden: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for line in golden.lines() {
        if let Some(name) = line.strip_prefix("db ") {
            out.push((name.to_owned(), String::new()));
        }
        let s = &mut out.last_mut().expect("golden starts with a db line").1;
        s.push_str(line);
        s.push('\n');
    }
    out
}

fn walk(dir: &Path, name: &str, golden: &str, cfg: DbConfig) -> String {
    let src = data_dir().join("btree").join(name);
    let db = dir.join(name);
    let wal = dir.join(format!("{name}-wal"));
    let _ = std::fs::remove_file(&wal);
    std::fs::copy(&src, &db).unwrap();
    let src_wal = data_dir().join("btree").join(format!("{name}-wal"));
    if src_wal.exists() {
        std::fs::copy(&src_wal, &wal).unwrap();
    }

    let roots: Vec<(u32, bool)> = golden
        .lines()
        .filter_map(|l| l.strip_prefix("root "))
        .map(|l| {
            let mut it = l.split(' ');
            (
                it.next().unwrap().parse().unwrap(),
                it.next().unwrap() == "1",
            )
        })
        .collect();

    let vfs = vfs_find(None).unwrap();
    let bt = Btree::open(
        vfs,
        Some(&FileName::new(db.as_os_str().as_bytes())),
        cfg,
        0,
        OpenFlags::READWRITE | OpenFlags::MAIN_DB,
    )
    .unwrap();
    let mut w = Walker {
        bt,
        out: String::new(),
        rng: Rng(0x9e37_79b9_7f4a_7c15),
        keys: Vec::new(),
        recs: Vec::new(),
    };
    writeln!(w.out, "db {name}").unwrap();
    for &(r, ik) in &roots {
        writeln!(w.out, "root {r} {}", ik as i32).unwrap();
    }
    let r = w.bt.begin_trans(0);
    let ps = w.bt.page_size();
    writeln!(
        w.out,
        "begin {} {} ps={ps} usable={} res={} npage={} av={}",
        code(&r),
        r.as_ref().copied().unwrap_or(0),
        w.bt.usable_size(),
        w.bt.reserve(),
        w.bt.last_page(),
        w.bt.auto_vacuum()
    )
    .unwrap();
    if r.is_err() {
        drop(w.bt);
        return w.out;
    }
    for i in 0..=8 {
        writeln!(w.out, "meta {i} {}", w.bt.get_meta(i)).unwrap();
    }
    for &(r, ik) in &roots {
        w.walk_tree(r, ik);
    }
    // Every cell of every b-tree page: the parser and the sizer agree.
    for pgno in 1..=w.bt.last_page() {
        if let Ok(v) = w.bt.debug_cell_sizes(pgno) {
            for (i, (a, b, local, to_local)) in v.iter().enumerate() {
                assert_eq!(a, b, "{name}: page {pgno} cell {i}");
                assert_eq!(i32::from(*local), *to_local, "{name}: page {pgno} cell {i}");
            }
        }
    }
    let r = w.bt.commit_phase_two(false);
    writeln!(w.out, "commit {}", code(&r)).unwrap();
    w.bt.close().unwrap();
    w.out
}

#[test]
fn btree_read_path_matches_c() {
    let golden = std::fs::read_to_string(data_dir().join("btree.txt")).unwrap();
    let dir = scratch("walk");
    let secs = sections(&golden);
    assert_eq!(secs.len(), 7);
    for (name, expected) in &secs {
        let got = walk(&dir, name, expected, DbConfig::default());
        if got != *expected {
            for (n, (g, e)) in got.lines().zip(expected.lines()).enumerate() {
                assert_eq!(g, e, "{name}: first difference at line {}", n + 1);
            }
            assert_eq!(
                got.lines().count(),
                expected.lines().count(),
                "{name}: line count"
            );
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// With `PRAGMA cell_size_check=ON` every page is checked as it is
/// loaded; the files are sound, so nothing changes.
#[test]
fn cell_size_check_accepts_sound_files() {
    let golden = std::fs::read_to_string(data_dir().join("btree.txt")).unwrap();
    let dir = scratch("csc");
    for (name, expected) in &sections(&golden) {
        let cfg = DbConfig {
            cell_size_check: true,
            ..DbConfig::default()
        };
        assert!(walk(&dir, name, expected, cfg) == *expected, "{name}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn constants_match_c() {
    assert_eq!(btree::meta::DATA_VERSION, 15);
    assert_eq!(
        btree::PTF_LEAF | btree::PTF_LEAFDATA | btree::PTF_INTKEY,
        13
    );
}
