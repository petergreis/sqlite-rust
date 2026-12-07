//! The b-tree write path against C, byte for byte.
//!
//! `tools/golden/btree_write_golden.c` runs random scripts directly on
//! C's b-tree (inserts and deletes in tables and indexes, overwrites,
//! overflow chains, seeks, a second cursor that must survive changes,
//! create/clear/drop table, incremental vacuum, meta values, statement
//! savepoints, commits and rollbacks) over page sizes 512 to 65536, with
//! reserved bytes, all three auto-vacuum modes and secure delete.  It
//! prints each operation, its result, and after every commit the size and
//! hash of the database file.  This test replays the operations and must
//! print the same lines: the files Rust writes are identical to C's.

#![cfg(unix)]

mod btree_common;

use std::fmt::Write as _;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use btree_common::{build_record, fnv, fnv_add, gen_bytes, unpack, TestKey, TestKeyInfo};
use sqlite3::btree::{self, bts, Btree, BtreePayload, CursorId, DbConfig, KeyInfo};
use sqlite3::error::{ErrorCode, Result};
use sqlite3::os::{vfs_find, FileName, OpenFlags};
use sqlite3::pager::{SAVEPOINT_RELEASE, SAVEPOINT_ROLLBACK};

fn code<T>(r: &Result<T>) -> i32 {
    match r {
        Ok(_) => 0,
        Err(e) => e.0,
    }
}

/// The generator of the bulk operations (`lrnd` in the C harness).
struct Lrnd(u64);
impl Lrnd {
    fn new(seed: u32) -> Lrnd {
        Lrnd((u64::from(seed) << 1) | 1)
    }
    fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as u32
    }
}

struct Run {
    bt: Btree,
    db: PathBuf,
    out: String,
    reader: Option<CursorId>,
    scn: String,
    n_commit: usize,
    page_size: i32,
}

impl Run {
    fn cursor(&mut self, root: u32, int_key: bool, wr: bool) -> CursorId {
        let ki: Option<Arc<dyn KeyInfo>> = if int_key {
            None
        } else {
            Some(Arc::new(TestKeyInfo))
        };
        self.bt
            .cursor(root, if wr { btree::WRCSR } else { 0 }, ki)
            .unwrap()
    }

    fn close_reader(&mut self) {
        if let Some(c) = self.reader.take() {
            self.bt.close_cursor(c);
        }
    }

    fn print_key(&mut self, c: CursorId, int_key: bool) {
        if self.bt.eof(c) {
            self.out.push_str(" eof");
        } else if int_key {
            write!(self.out, " k={}", self.bt.integer_key(c)).unwrap();
        } else {
            let n = self.bt.payload_size(c);
            let mut a = vec![0u8; n as usize];
            let h = match self.bt.payload(c, 0, &mut a) {
                Ok(()) => fnv(&a),
                Err(_) => 0,
            };
            write!(self.out, " k={h:016x}").unwrap();
        }
    }

    fn print_file(&mut self) {
        match std::fs::read(&self.db) {
            Ok(a) => {
                if let Ok(d) = std::env::var("BTW_DUMP") {
                    let p = format!("{d}/r-{}-{}.db", self.scn, self.n_commit);
                    std::fs::write(p, &a).unwrap();
                }
                self.n_commit += 1;
                write!(self.out, " f={}:{:016x}", a.len(), fnv(&a)).unwrap()
            }
            Err(_) => self.out.push_str(" f=-"),
        }
    }

    /// `fillTable`
    fn fill(&mut self, root: u32, int_key: bool, n: i64, seed0: u32, ps: i32) -> Result<()> {
        let c = self.cursor(root, int_key, true);
        let mut g = Lrnd::new(seed0);
        let ps = ps as u32;
        let mut rc = Ok(());
        let mut i = 0;
        while i < n && rc.is_ok() {
            let (r1, r2, r3) = (g.next(), g.next(), g.next());
            if int_key {
                let n_data = if r3 % 10 == 0 {
                    ps + r2 % (2 * ps)
                } else {
                    r2 % (ps / 2)
                };
                let data = gen_bytes(r3, n_data as usize);
                let x = BtreePayload {
                    key: None,
                    n_key: i64::from(r1 % 100_000),
                    data: &data,
                    n_zero: 0,
                };
                rc = self.bt.insert(c, &x, 0, 0, None);
            } else {
                let blen = if r3 % 10 == 0 {
                    ps / 2 + r2 % ps
                } else {
                    r2 % (ps / 3)
                };
                let key = build_record(i64::from(r1 % 1000), blen as usize, r3 % 100_000);
                let x = BtreePayload {
                    key: Some(&key),
                    n_key: key.len() as i64,
                    data: &[],
                    n_zero: 0,
                };
                rc = self.bt.insert(c, &x, 0, 0, None);
            }
            i += 1;
        }
        self.bt.close_cursor(c);
        rc
    }

    /// `purgeTable`
    fn purge(&mut self, root: u32, int_key: bool, m: i64, r: i64, sp: bool) -> (Result<()>, i64) {
        let c = self.cursor(root, int_key, true);
        let mut n_del = 0i64;
        let mut i = 0i64;
        let mut rc = self.bt.first(c).map(|_| ());
        while rc.is_ok() && !self.bt.eof(c) {
            let this = i;
            i += 1;
            if this % m == r {
                if sp {
                    rc = self.bt.delete(c, btree::SAVEPOSITION);
                    if rc.is_ok() {
                        n_del += 1;
                        rc = self.bt.next(c);
                    }
                } else {
                    rc = self.bt.delete(c, 0);
                    if rc.is_err() {
                        break;
                    }
                    n_del += 1;
                    rc = self.bt.first(c).map(|_| ());
                    let mut j = 0;
                    while j < i - n_del && rc.is_ok() && !self.bt.eof(c) {
                        rc = self.bt.next(c);
                        j += 1;
                    }
                }
            } else {
                rc = self.bt.next(c);
            }
        }
        if rc == Err(ErrorCode::DONE) {
            rc = Ok(());
        }
        self.bt.close_cursor(c);
        (rc, n_del)
    }

    fn scan(&mut self, root: u32, int_key: bool) {
        let c = self.cursor(root, int_key, false);
        let mut n = 0i64;
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        let mut rc = code(&self.bt.first(c));
        while rc == 0 && !self.bt.eof(c) {
            let sz = self.bt.payload_size(c);
            if int_key {
                h = fnv_add(h, &self.bt.integer_key(c).to_le_bytes());
            }
            let mut a = vec![0u8; sz as usize];
            let r = self.bt.payload(c, 0, &mut a);
            if let Err(e) = r {
                rc = e.0;
                break;
            }
            h = fnv_add(h, &a);
            n += 1;
            rc = code(&self.bt.next(c));
        }
        if rc == ErrorCode::DONE.0 {
            rc = 0;
        }
        writeln!(self.out, "\t{rc} {n} {h:016x}").unwrap();
        self.bt.close_cursor(c);
    }

    /// Replay one operation line (without its result) and append the full
    /// line with Rust's result to `out`.
    fn op(&mut self, line: &str) {
        let mut f = line.split(' ');
        let name = f.next().unwrap();
        let args: Vec<&str> = f.collect();
        let n = |i: usize| -> i64 { args[i].parse().unwrap() };
        self.out.push_str(line);
        match name {
            "h" => {
                match self.bt.debug_page_hash() {
                    Ok((n, h)) => writeln!(self.out, " {n} {h:016x}").unwrap(),
                    Err(_) => self.out.push_str(" err\n"),
                }
                // `line` was "h"; the arguments are the result.
                let l = self.out.len();
                let _ = l;
            }
            "begin" => {
                let r = self.bt.begin_trans(1);
                writeln!(self.out, "\t{}", code(&r)).unwrap();
            }
            "commit" => {
                self.close_reader();
                let r = self.bt.commit();
                write!(self.out, "\t{}", code(&r)).unwrap();
                self.print_file();
                self.out.push('\n');
            }
            "rollback" => {
                self.close_reader();
                let r = self.bt.rollback(ErrorCode::OK, false);
                writeln!(self.out, "\t{}", code(&r)).unwrap();
            }
            "create" => {
                let t = n(0);
                let r = self.bt.create_table(if t == 1 {
                    btree::INTKEY
                } else {
                    btree::BLOBKEY
                });
                writeln!(
                    self.out,
                    "\t{} {}",
                    code(&r),
                    r.as_ref().copied().unwrap_or(0)
                )
                .unwrap();
            }
            "ins" => {
                let root = n(0) as u32;
                let rowid = n(1);
                let n_data = n(2) as usize;
                let n_zero = n(3) as i32;
                let seed = n(4) as u32;
                let flags = n(5) as u8;
                let data = gen_bytes(seed, n_data);
                let c = self.cursor(root, true, true);
                let mut seek = 0;
                if args.len() > 6 {
                    seek = self.bt.table_moveto(c, rowid, false).unwrap_or(0);
                    // The seek result is part of the operation line.
                    assert_eq!(seek, n(6) as i32, "seek result for {line}");
                }
                let x = BtreePayload {
                    key: None,
                    n_key: rowid,
                    data: &data,
                    n_zero,
                };
                let r = self.bt.insert(c, &x, flags, seek, None);
                writeln!(self.out, "\t{}", code(&r)).unwrap();
                self.bt.close_cursor(c);
            }
            "fill" => {
                self.close_reader();
                let ps = self.page_size;
                let r = self.fill(n(0) as u32, n(1) == 1, n(2), n(3) as u32, ps);
                writeln!(self.out, "\t{}", code(&r)).unwrap();
            }
            "purge" => {
                self.close_reader();
                let (r, nd) = self.purge(n(0) as u32, n(1) == 1, n(2), n(3), n(4) == 1);
                writeln!(self.out, "\t{} {nd}", code(&r)).unwrap();
            }
            "ovw" => {
                let root = n(0) as u32;
                let rowid = n(1);
                let seed = n(2) as u32;
                let z = n(3) == 1;
                let c = self.cursor(root, true, true);
                let r = self.bt.table_moveto(c, rowid, false);
                let res = r.as_ref().copied().unwrap_or(0);
                write!(self.out, "\t{} {res}", code(&r)).unwrap();
                if r.is_ok() && res == 0 {
                    let sz = self.bt.payload_size(c) as usize;
                    let n_zero = if z { sz / 3 } else { 0 };
                    let data = gen_bytes(seed, sz);
                    let x = BtreePayload {
                        key: None,
                        n_key: rowid,
                        data: &data[..sz - n_zero],
                        n_zero: n_zero as i32,
                    };
                    let r = self.bt.insert(c, &x, 0, 0, None);
                    write!(self.out, " {}", code(&r)).unwrap();
                }
                self.out.push('\n');
                self.bt.close_cursor(c);
            }
            "ovwi" => {
                let root = n(0) as u32;
                let c = self.cursor(root, false, true);
                let mut vals = unpack(&build_record(n(1), 0, 0), 21);
                vals.truncate(3);
                let mut key = TestKey {
                    vals,
                    n_field: 1,
                    default_rc: -1,
                    err: ErrorCode::OK,
                };
                let r = self.bt.index_moveto(c, &mut key);
                let mut rc: Result<()> = r.as_ref().map(|_| ()).map_err(|e| *e);
                write!(self.out, "\t{}", code(&r)).unwrap();
                if rc.is_ok() && r.unwrap() < 0 {
                    rc = self.bt.next(c);
                }
                if rc.is_ok() && !self.bt.eof(c) {
                    let sz = self.bt.payload_size(c);
                    let mut a = vec![0u8; sz as usize];
                    rc = self.bt.payload(c, 0, &mut a);
                    if rc.is_ok() {
                        let x = BtreePayload {
                            key: Some(&a),
                            n_key: sz as i64,
                            data: &[],
                            n_zero: 0,
                        };
                        rc = self.bt.insert(c, &x, 0, 0, None);
                    }
                    write!(self.out, " {sz} {}", code(&rc)).unwrap();
                }
                self.out.push('\n');
                self.bt.close_cursor(c);
            }
            "insp" => {
                let root = n(0) as u32;
                let rowid = n(1);
                let data = gen_bytes(n(3) as u32, n(2) as usize);
                let c = self.cursor(root, true, true);
                let r = self.bt.table_moveto(c, rowid, false);
                let res = r.as_ref().copied().unwrap_or(0);
                let mut rc = r.map(|_| ());
                if rc.is_ok() {
                    let x = BtreePayload {
                        key: None,
                        n_key: rowid,
                        data: &data,
                        n_zero: 0,
                    };
                    rc = self.bt.insert(c, &x, btree::SAVEPOSITION, res, None);
                }
                write!(self.out, "\t{res} {}", code(&rc)).unwrap();
                if rc.is_ok() {
                    let r = self.bt.next(c);
                    write!(self.out, " next={}", code(&r)).unwrap();
                    self.print_key(c, true);
                }
                self.out.push('\n');
                self.bt.close_cursor(c);
            }
            "del2" => {
                let root = n(0) as u32;
                let rowid = n(1);
                let rowid2 = n(2);
                let data = gen_bytes(n(4) as u32, n(3) as usize);
                let a = self.cursor(root, true, true);
                let b = self.cursor(root, true, true);
                let r = self.bt.table_moveto(a, rowid, false);
                let res = r.as_ref().copied().unwrap_or(0);
                write!(self.out, "\t{} {res}", code(&r)).unwrap();
                if r.is_ok() && res == 0 {
                    let x = BtreePayload {
                        key: None,
                        n_key: rowid2,
                        data: &data,
                        n_zero: 0,
                    };
                    let r = self.bt.insert(b, &x, 0, 0, None);
                    write!(self.out, " {} st={}", code(&r), self.bt.cursor_state(a)).unwrap();
                    if r.is_ok() {
                        let r = self.bt.delete(a, 0);
                        write!(self.out, " {}", code(&r)).unwrap();
                    }
                }
                self.out.push('\n');
                self.bt.close_cursor(b);
                self.bt.close_cursor(a);
            }
            "blob" => {
                let root = n(0) as u32;
                let seed = n(2) as u32;
                let inv = n(3) == 1;
                let (r1, r2) = (n(4) as u32, n(5) as u32);
                let c = self.cursor(root, true, true);
                let r = self.bt.table_moveto(c, n(1), false);
                write!(
                    self.out,
                    "\t{} {}",
                    code(&r),
                    r.as_ref().copied().unwrap_or(0)
                )
                .unwrap();
                if r.is_ok() && !self.bt.eof(c) {
                    let sz = self.bt.payload_size(c);
                    let rowid = self.bt.integer_key(c);
                    write!(self.out, " @{rowid}").unwrap();
                    if sz > 0 {
                        let off = r1 % sz;
                        let amt = 1 + r2 % (sz - off);
                        self.bt.incrblob_cursor(c);
                        if inv {
                            let o = self.cursor(root, true, true);
                            let d = gen_bytes(seed, 3);
                            let x = BtreePayload {
                                key: None,
                                n_key: rowid,
                                data: &d,
                                n_zero: 0,
                            };
                            let r = self.bt.insert(o, &x, 0, 0, None);
                            write!(self.out, " i{}", code(&r)).unwrap();
                            self.bt.close_cursor(o);
                        }
                        let d = gen_bytes(seed, amt as usize);
                        let r = self.bt.put_data(c, off, &d);
                        write!(self.out, " {off} {amt} {}", code(&r)).unwrap();
                        if r.is_ok() {
                            let mut a = vec![0u8; sz as usize];
                            let r = self.bt.payload(c, 0, &mut a);
                            write!(self.out, " {} {:016x}", code(&r), fnv(&a)).unwrap();
                        }
                    }
                }
                self.out.push('\n');
                self.bt.close_cursor(c);
            }
            "xfer" => {
                self.close_reader();
                let (ra, rb) = (n(0) as u32, n(1) as u32);
                let int_key = n(2) == 1;
                let n_max = n(3);
                let delta = n(4);
                let src = self.cursor(ra, int_key, false);
                let dst = self.cursor(rb, int_key, true);
                let mut cnt = 0;
                let mut rc: Result<()> = self.bt.first(src).map(|_| ());
                while rc.is_ok() && !self.bt.eof(src) && cnt < n_max {
                    let step: Result<()> = (|| {
                        if int_key {
                            let key = self.bt.integer_key(src) + delta;
                            let loc = self.bt.table_moveto(dst, key, false)?;
                            self.bt.transfer_row(dst, None, src, key)?;
                            let x = BtreePayload {
                                key: None,
                                n_key: key,
                                data: &[],
                                n_zero: 0,
                            };
                            self.bt.insert(dst, &x, btree::PREFORMAT, loc, None)
                        } else {
                            let sz = self.bt.payload_size(src);
                            let mut a = vec![0u8; sz as usize];
                            self.bt.payload(src, 0, &mut a)?;
                            let mut k = TestKeyInfo.unpack(&a)?;
                            let loc = self.bt.index_moveto(dst, k.as_mut())?;
                            self.bt.transfer_row(dst, None, src, 0)?;
                            let x = BtreePayload {
                                key: Some(&a),
                                n_key: sz as i64,
                                data: &[],
                                n_zero: 0,
                            };
                            self.bt.insert(dst, &x, btree::PREFORMAT, loc, None)
                        }
                    })();
                    rc = step;
                    if rc.is_err() {
                        break;
                    }
                    cnt += 1;
                    rc = self.bt.next(src);
                }
                if rc == Err(ErrorCode::DONE) {
                    rc = Ok(());
                }
                writeln!(self.out, "\t{} {cnt}", code(&rc)).unwrap();
                self.bt.close_cursor(dst);
                self.bt.close_cursor(src);
            }
            "insi" => {
                let root = n(0) as u32;
                let key = build_record(n(1), n(2) as usize, n(3) as u32);
                let flags = n(4) as u8;
                let c = self.cursor(root, false, true);
                if n(5) == 1 {
                    self.bt.cursor_hint_flags(c, 1);
                }
                let x = BtreePayload {
                    key: Some(&key),
                    n_key: key.len() as i64,
                    data: &[],
                    n_zero: 0,
                };
                let r = self.bt.insert(c, &x, flags, 0, None);
                writeln!(self.out, "\t{}", code(&r)).unwrap();
                self.bt.close_cursor(c);
            }
            "del" => {
                let root = n(0) as u32;
                let flags = n(2) as u8;
                let c = self.cursor(root, true, true);
                let r = self.bt.table_moveto(c, n(1), false);
                let res = r.as_ref().copied().unwrap_or(0);
                write!(self.out, "\t{} {res}", code(&r)).unwrap();
                if r.is_ok() && res == 0 {
                    let r = self.bt.delete(c, flags);
                    write!(self.out, " {}", code(&r)).unwrap();
                    if r.is_ok() && flags != 0 {
                        let r = self.bt.next(c);
                        write!(self.out, " next={}", code(&r)).unwrap();
                        self.print_key(c, true);
                    }
                }
                self.out.push('\n');
                self.bt.close_cursor(c);
            }
            "deli" => {
                let root = n(0) as u32;
                let flags = n(2) as u8;
                let c = self.cursor(root, false, true);
                let mut vals = unpack(&build_record(n(1), 0, 0), 21);
                vals.truncate(3);
                let mut key = TestKey {
                    vals,
                    n_field: 1,
                    default_rc: -1,
                    err: ErrorCode::OK,
                };
                let r = self.bt.index_moveto(c, &mut key);
                let mut rc = code(&r);
                write!(self.out, "\t{rc}").unwrap();
                if rc == 0 && r.unwrap() < 0 {
                    rc = code(&self.bt.next(c));
                    write!(self.out, " n={rc}").unwrap();
                }
                if rc == 0 && !self.bt.eof(c) {
                    self.print_key(c, false);
                    let r = self.bt.delete(c, flags);
                    write!(self.out, " {}", code(&r)).unwrap();
                    if r.is_ok() && flags != 0 {
                        let r = self.bt.next(c);
                        write!(self.out, " next={}", code(&r)).unwrap();
                        self.print_key(c, false);
                    }
                }
                self.out.push('\n');
                self.bt.close_cursor(c);
            }
            "scan" => {
                self.scan(n(0) as u32, n(1) == 1);
            }
            "rdseek" => {
                self.close_reader();
                let c = self.cursor(n(0) as u32, true, false);
                self.reader = Some(c);
                let r = self.bt.table_moveto(c, n(1), false);
                write!(
                    self.out,
                    "\t{} {}",
                    code(&r),
                    r.as_ref().copied().unwrap_or(0)
                )
                .unwrap();
                self.print_key(c, true);
                self.out.push('\n');
            }
            "rdnext" => {
                let c = self.reader.expect("reader");
                let r = self.bt.next(c);
                let rc = code(&r);
                write!(self.out, "\t{rc}").unwrap();
                if rc == 0 || rc == ErrorCode::DONE.0 {
                    self.print_key(c, true);
                }
                self.out.push('\n');
            }
            "clear" => {
                self.close_reader();
                let mut nc = 0i64;
                let r = self.bt.clear_table(n(0) as u32, Some(&mut nc));
                writeln!(self.out, "\t{} {nc}", code(&r)).unwrap();
            }
            "drop" => {
                self.close_reader();
                let r = self.bt.drop_table(n(0) as u32);
                let moved = r.as_ref().copied().unwrap_or(0);
                writeln!(self.out, "\t{} {moved}", code(&r)).unwrap();
            }
            "incr" => {
                self.close_reader();
                let r = self.bt.incr_vacuum();
                writeln!(self.out, "\t{}", code(&r)).unwrap();
            }
            "meta" => {
                let r = self.bt.update_meta(n(0) as usize, n(1) as u32);
                writeln!(self.out, "\t{}", code(&r)).unwrap();
            }
            "spopen" => {
                let r = self.bt.begin_stmt(n(0) as usize);
                writeln!(self.out, "\t{}", code(&r)).unwrap();
            }
            "sprelease" | "sprollback" => {
                self.close_reader();
                let op = if name == "sprelease" {
                    SAVEPOINT_RELEASE
                } else {
                    SAVEPOINT_ROLLBACK
                };
                let r = self.bt.savepoint(op, n(0) as i32);
                writeln!(self.out, "\t{}", code(&r)).unwrap();
            }
            _ => panic!("unknown operation {line}"),
        }
    }
}

fn scenario(dir: &Path, header: &str, lines: &[&str]) -> String {
    let db = dir.join("w.db");
    let _ = std::fs::remove_file(&db);
    let _ = std::fs::remove_file(dir.join("w.db-journal"));
    let mut it = header
        .split(' ')
        .skip(2)
        .map(|kv| kv.split('=').nth(1).unwrap().parse::<i32>().unwrap());
    let (ps, res, av, sd) = (
        it.next().unwrap(),
        it.next().unwrap(),
        it.next().unwrap(),
        it.next().unwrap(),
    );
    let mut bt = Btree::open(
        vfs_find(None).unwrap(),
        Some(&FileName::new(db.as_os_str().as_bytes())),
        DbConfig::default(),
        0,
        OpenFlags::READWRITE | OpenFlags::CREATE | OpenFlags::MAIN_DB,
    )
    .unwrap();
    let _ = bt.set_page_size(ps, res, false);
    let _ = bt.set_auto_vacuum(av as u8);
    if sd == 1 {
        bt.set_bts_flags(bts::SECURE_DELETE, bts::FAST_SECURE);
    } else if sd == 2 {
        bt.set_bts_flags(bts::OVERWRITE, 0);
    }
    let mut run = Run {
        bt,
        db,
        out: format!("{header}\n"),
        reader: None,
        scn: header.split(' ').nth(1).unwrap().to_owned(),
        n_commit: 0,
        page_size: ps,
    };
    for l in lines {
        let op = if l.starts_with("h ") {
            "h"
        } else {
            l.split('\t').next().unwrap()
        };
        run.op(op);
    }
    run.close_reader();
    let Run { bt, out, .. } = run;
    bt.close().unwrap();
    out
}

#[test]
fn btree_write_path_matches_c() {
    let golden = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/btree_write.txt"),
    )
    .unwrap();
    let dir = std::env::temp_dir().join(format!("sqlite-rs-btw-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let all: Vec<&str> = golden.lines().collect();
    let mut i = 0;
    let mut n_scn = 0;
    while i < all.len() {
        let header = all[i];
        assert!(header.starts_with("# "), "{header}");
        let mut j = i + 1;
        while j < all.len() && !all[j].starts_with("# ") {
            j += 1;
        }
        let expected: String = all[i..j].iter().map(|l| format!("{l}\n")).collect();
        let got = scenario(&dir, header, &all[i + 1..j]);
        if got != expected {
            for (n, (g, e)) in got.lines().zip(expected.lines()).enumerate() {
                assert_eq!(g, e, "{header}: first difference at line {}", n + 1);
            }
            assert_eq!(got.lines().count(), expected.lines().count(), "{header}");
        }
        n_scn += 1;
        i = j;
    }
    assert!(n_scn >= 100);
    let _ = std::fs::remove_dir_all(&dir);
}
