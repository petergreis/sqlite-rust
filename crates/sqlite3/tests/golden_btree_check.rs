//! The integrity check, and reading damaged files, against C.
//!
//! `tools/golden/btree_check_golden.c` damages copies of the test
//! databases in `tests/data/btree/` (byte flips, page-header fields, cell
//! pointers, pages copied over others, stray child and overflow pointers,
//! the freelist head, zeroed runs), then runs C's integrity check (full and
//! partial) and walks every b-tree with a cursor.  This test damages the
//! files the same way and must report the same messages, counts and error
//! codes, without panicking on any of them.

#![cfg(unix)]

mod btree_common;

use std::fmt::Write as _;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::sync::Arc;

use btree_common::TestKeyInfo;
use sqlite3::btree::{Btree, DbConfig, KeyInfo};
use sqlite3::os::{vfs_find, FileName, OpenFlags};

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

/// `damage` in the C harness.
fn damage(a: &mut [u8], ps: usize, g: &mut Rng, out: &mut String) {
    let n_page = (a.len() / ps) as u32;
    let kind = g.n(7);
    let pg = 1 + g.n(n_page) as usize;
    let base = (pg - 1) * ps;
    let hdr = if pg == 1 { 100 } else { 0 };
    write!(out, "damage {kind} page {pg}").unwrap();
    match kind {
        0 => {
            let m = 1 + g.n(3);
            for _ in 0..m {
                let mut o = g.n(ps as u32) as usize;
                let x = 1 + g.n(255);
                if pg == 1 && o < 100 {
                    o += 100;
                }
                a[base + o] ^= x as u8;
                write!(out, " x{o}^{x}").unwrap();
            }
        }
        1 => {
            let o = hdr + 1 + g.n(7) as usize;
            let x = g.n(256);
            a[base + o] = x as u8;
            write!(out, " h{o}={x}").unwrap();
        }
        2 => {
            let p = &mut a[base..base + ps];
            let n_cell = (usize::from(p[hdr + 3]) << 8) | usize::from(p[hdr + 4]);
            let mut o = hdr + 8 + if p[hdr] == 2 || p[hdr] == 5 { 4 } else { 0 };
            if n_cell > 0 {
                let i = g.n(n_cell as u32) as usize;
                let x = g.n(ps as u32);
                o += 2 * i;
                if o + 1 < ps {
                    p[o] = (x >> 8) as u8;
                    p[o + 1] = x as u8;
                }
                write!(out, " c{o}={x}").unwrap();
            }
        }
        3 => {
            let src = 1 + g.n(n_page) as usize;
            if src != pg && pg != 1 {
                let s = a[(src - 1) * ps..src * ps].to_vec();
                a[base..base + ps].copy_from_slice(&s);
                if src == 1 {
                    a[base..base + 100].fill(0);
                }
                write!(out, " copy{src}").unwrap();
            }
        }
        4 => {
            let mut o = g.n(ps as u32 - 4) as usize;
            let x = g.n(n_page + 3);
            if pg == 1 && o < 100 {
                o += 100;
            }
            a[base + o..base + o + 4].copy_from_slice(&x.to_be_bytes());
            write!(out, " p{o}={x}").unwrap();
        }
        5 => {
            let o = [32, 36, 52, 64][g.n(4) as usize];
            let x = g.n(n_page + 3);
            a[o..o + 4].copy_from_slice(&x.to_be_bytes());
            write!(out, " f{o}={x}").unwrap();
        }
        _ => {
            let mut o = g.n(ps as u32) as usize;
            let mut m = 1 + g.n(64) as usize;
            if pg == 1 && o < 100 {
                o += 100;
            }
            if o + m > ps {
                m = ps - o;
            }
            a[base + o..base + o + m].fill(0);
            write!(out, " z{o}+{m}").unwrap();
        }
    }
    out.push('\n');
}

fn print_check(bt: &mut Btree, roots: &[u32], out: &mut String) {
    let r = bt.integrity_check(roots, 100);
    let rc = match r.rc {
        Ok(()) => 0,
        Err(e) => e.0,
    };
    write!(out, "check {rc} {}", r.n_err).unwrap();
    for n in &r.n_row {
        write!(out, " {n}").unwrap();
    }
    out.push('\n');
    if let Some(m) = r.msg {
        for l in m.split('\n') {
            writeln!(out, "| {l}").unwrap();
        }
    }
}

fn walk_all(bt: &mut Btree, roots: &[(u32, bool)], out: &mut String) {
    for &(root, int_key) in roots {
        let ki: Option<Arc<dyn KeyInfo>> = if int_key {
            None
        } else {
            Some(Arc::new(TestKeyInfo))
        };
        let mut n = 0;
        let rc = match bt.cursor(root, 0, ki) {
            Err(e) => e.0,
            Ok(c) => {
                let mut rc = match bt.first(c) {
                    Ok(_) => 0,
                    Err(e) => e.0,
                };
                while rc == 0 && !bt.eof(c) && n < 100_000 {
                    let sz = bt.payload_size(c);
                    let mut a = vec![0u8; sz as usize];
                    if let Err(e) = bt.payload(c, 0, &mut a) {
                        rc = e.0;
                        break;
                    }
                    n += 1;
                    rc = match bt.next(c) {
                        Ok(()) => 0,
                        Err(e) => e.0,
                    };
                }
                bt.close_cursor(c);
                rc
            }
        };
        writeln!(out, "walk {root} {rc} {n}").unwrap();
    }
}

#[test]
fn integrity_check_and_damaged_files_match_c() {
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data");
    let golden = std::fs::read_to_string(data.join("btree_check.txt")).unwrap();
    let dir = std::env::temp_dir().join(format!("sqlite-rs-btc-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let copy = dir.join("c.db");

    // Split into one section per database.
    let mut sections: Vec<(String, String)> = Vec::new();
    for l in golden.lines() {
        if l.starts_with("db ") {
            sections.push((l.to_owned(), String::new()));
        }
        let s = &mut sections.last_mut().unwrap().1;
        s.push_str(l);
        s.push('\n');
    }
    assert_eq!(sections.len(), 7);
    for (head, expected) in &sections {
        let mut f = head.split(' ');
        f.next();
        let name = f.next().unwrap();
        let ps: usize = f.next().unwrap().trim_start_matches("ps=").parse().unwrap();
        let roots: Vec<(u32, bool)> = f
            .map(|x| {
                let (r, k) = x.split_once(':').unwrap();
                (r.parse().unwrap(), k == "1")
            })
            .collect();
        let root_list: Vec<u32> = roots.iter().map(|r| r.0).collect();
        let n_var = expected
            .lines()
            .filter(|l| l.starts_with("variant "))
            .count();
        let orig = std::fs::read(data.join("btree").join(name)).unwrap();
        let mut g = Rng(0x9E37_79B9_7F4A_7C15 ^ orig.len() as u64);
        let mut out = format!("{head}\n");
        for v in 0..n_var {
            let mut a = orig.clone();
            writeln!(out, "variant {v}").unwrap();
            let nd = 1 + g.n(3);
            for _ in 0..nd {
                damage(&mut a, ps, &mut g, &mut out);
            }
            std::fs::write(&copy, &a).unwrap();
            let _ = std::fs::remove_file(dir.join("c.db-wal"));
            let mut bt = Btree::open(
                vfs_find(None).unwrap(),
                Some(&FileName::new(copy.as_os_str().as_bytes())),
                DbConfig::default(),
                0,
                OpenFlags::READWRITE | OpenFlags::MAIN_DB,
            )
            .unwrap();
            let r = bt.begin_trans(0);
            writeln!(out, "begin {}", r.as_ref().map_or_else(|e| e.0, |_| 0)).unwrap();
            if r.is_ok() {
                print_check(&mut bt, &root_list, &mut out);
                let part = [0, root_list[if root_list.len() > 1 { 1 } else { 0 }]];
                print_check(&mut bt, &part, &mut out);
                walk_all(&mut bt, &roots, &mut out);
                let _ = bt.commit();
            }
            drop(bt);
        }
        if out != *expected {
            for (n, (g, e)) in out.lines().zip(expected.lines()).enumerate() {
                assert_eq!(g, e, "{name}: first difference at line {}", n + 1);
            }
            assert_eq!(out.lines().count(), expected.lines().count(), "{name}");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}
