//! Compares the pager and WAL with C, step by step, byte for byte.
//!
//! `tools/golden/pager_golden.c` drives the real C pager (through the Unix
//! VFS) with random transaction scripts: reads, writes, commits,
//! rollbacks, savepoints, truncation, cache spills, checkpoints, in every
//! journal mode, and "crashes" whose copy is then recovered by a new pager.
//! After each step it records the result, the pager state, the database
//! size and a hash of the database, journal and WAL files.  This test runs
//! the same scripts on the Rust pager and requires identical results and
//! identical files.
//!
//! The PRNG is seeded the same way on both sides so that journal nonces
//! and WAL salts match.  The PRNG is process-wide, so this is its own test
//! binary with a single test.

mod common;
use std::path::{Path, PathBuf};

use common::{data_path, Mismatches};
use sqlite3::error::ErrorCode;
use sqlite3::os::{set_prng_seed, vfs_find, FileName, OpenFlags};
use sqlite3::pager::{journal_mode, pager_flags, Pager, SAVEPOINT_RELEASE};
use sqlite3::pcache::PageId;

fn fnv(a: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in a {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

fn file_state(label: &str, p: &Path) -> String {
    match std::fs::read(p) {
        Ok(a) => format!(" {label}={}:{:016x}", a.len(), fnv(&a)),
        // Windows: another handle holds an exclusive lock on bytes of the
        // file (the WAL index's locks are in the -shm file itself), and
        // reads across them fail.  C's harness ran on Unix, where locks
        // are advisory.
        Err(e) if e.raw_os_error() == Some(33) => format!(" {label}=locked"),
        Err(_) => format!(" {label}=-"),
    }
}

/// The state line equals C's, but for files the port could not read
/// because they were locked (Windows), whose contents are not compared.
fn same_state(got: &str, want: &str) -> bool {
    if got == want {
        return true;
    }
    let (g, w): (Vec<&str>, Vec<&str>) = (got.split(' ').collect(), want.split(' ').collect());
    g.len() == w.len()
        && g.iter().zip(&w).all(|(a, b)| {
            a == b
                || a.strip_suffix("=locked")
                    .is_some_and(|l| b.split_once('=').is_some_and(|(k, v)| k == l && v != "-"))
        })
}

struct Files {
    db: PathBuf,
    j: PathBuf,
    w: PathBuf,
    s: PathBuf,
    c: PathBuf,
    cj: PathBuf,
    cw: PathBuf,
    cs: PathBuf,
}

fn rc_of(r: &Result<(), ErrorCode>) -> i32 {
    match r {
        Ok(()) => 0,
        Err(e) => e.0,
    }
}

fn state(f: &Files, p: Option<&Pager>, rc: i32) -> String {
    let (st, n) = p.map_or((-1, 0), |p| (i32::from(p.state()), p.page_count()));
    format!(
        "rc={rc} st={st} n={n}{}{}{}{}",
        file_state("db", &f.db),
        file_state("j", &f.j),
        file_state("w", &f.w),
        file_state("s", &f.s)
    )
}

fn fill_pattern(a: &mut [u8], off: usize, len: usize, seed: u32) {
    let mut x = seed.wrapping_mul(2654435761).wrapping_add(1);
    for b in &mut a[off..off + len] {
        x = x.wrapping_mul(1103515245).wrapping_add(12345);
        *b = (x >> 16) as u8;
    }
}

fn open_pager(path: &Path, sz: u32, no_psow: bool) -> Result<Pager, ErrorCode> {
    let vfs = vfs_find(None).unwrap();
    let mut name = FileName::new(path.as_os_str().as_encoded_bytes());
    let mut flags = OpenFlags::READWRITE | OpenFlags::CREATE | OpenFlags::MAIN_DB;
    if no_psow {
        name = name.with_param(*b"psow", *b"0");
        flags |= OpenFlags::URI;
    }
    let mut p = Pager::open(vfs, Some(&name), 16, 0, flags)?;
    let mut s = sz;
    p.set_page_size(&mut s, -1)?;
    Ok(p)
}

fn copy_file(from: &Path, to: &Path) {
    let _ = std::fs::remove_file(to);
    if let Ok(a) = std::fs::read(from) {
        std::fs::write(to, a).unwrap();
    }
}

/// `crashCheck` of the harness.
fn crash_check(f: &Files, sz: u32, wal: bool, no_psow: bool) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    let mut n = 0;
    let mut p = None;
    let mut rc = match open_pager(&f.c, sz, no_psow) {
        Ok(x) => {
            p = Some(x);
            Ok(())
        }
        Err(e) => Err(e),
    };
    if let (Ok(()), Some(p)) = (&rc, p.as_mut()) {
        if wal {
            p.set_journal_mode(i32::from(journal_mode::WAL));
        }
    }
    if rc.is_ok() {
        rc = p.as_mut().unwrap().shared_lock();
    }
    if rc.is_ok() {
        let p = p.as_mut().unwrap();
        let pg1 = p.get(1, 0);
        rc = pg1.map(|_| ());
        n = p.page_count();
        let mut i = 1;
        while rc.is_ok() && i <= n {
            if i != p.lck_pgno() {
                match p.get(i, 0) {
                    Ok(pg) => {
                        for &b in p.data(pg) {
                            h ^= u64::from(b);
                            h = h.wrapping_mul(0x100000001b3);
                        }
                        p.unref(pg);
                    }
                    Err(e) => rc = Err(e),
                }
            }
            i += 1;
        }
        if let Ok(pg) = pg1 {
            p.unref_page_one(pg);
        }
    }
    let mut out = format!("rc={} n={n} content={h:016x}", rc_of(&rc));
    if let Some(p) = p {
        let _ = p.close(true);
    }
    out.push_str(&file_state("db", &f.c));
    out.push_str(&file_state("j", &f.cj));
    out.push_str(&file_state("w", &f.cw));
    out
}

#[test]
fn pager_matches_c() {
    let dir = std::env::temp_dir().join(format!("sqlite-rs-golden-pager-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let dir = dir.canonicalize().unwrap();
    let f = Files {
        db: dir.join("p.db"),
        j: dir.join("p.db-journal"),
        w: dir.join("p.db-wal"),
        s: dir.join("p.db-shm"),
        c: dir.join("c.db"),
        cj: dir.join("c.db-journal"),
        cw: dir.join("c.db-wal"),
        cs: dir.join("c.db-shm"),
    };
    set_prng_seed(0x5eed);

    let text = std::fs::read_to_string(data_path("pager.txt")).expect("tests/data/pager.txt");
    let mut m = Mismatches::default();
    let mut p: Option<Pager> = None;
    let mut pg1: Option<PageId> = None;
    let mut sz = 0u32;
    let mut jm = 0u8;
    let mut no_psow = false;
    let mut n_sp = 0usize;
    let mut diverged = false;

    for (ln, line) in text.lines().enumerate() {
        if line.starts_with("# ") {
            if let Some(old) = p.take() {
                drop(old);
            }
            pg1 = None;
            n_sp = 0;
            diverged = false;
            for x in [&f.db, &f.j, &f.w, &f.s] {
                let _ = std::fs::remove_file(x);
            }
            sqlite3::random::randomness(&mut []);
            continue;
        }
        if diverged {
            continue;
        }
        let fields: Vec<&str> = line.split('\t').collect();
        let op: Vec<&str> = fields[0].split(' ').collect();
        // "crash" lines have no result column.
        let (want_res, want_state) = if fields.len() == 2 {
            ("-", fields[1])
        } else {
            (fields[1], fields[2])
        };
        let num = |i: usize| op[i].parse::<i64>().unwrap();
        let mut res = String::from("-");
        let rc: i32;
        match op[0] {
            "open" => {
                sz = num(1) as u32;
                jm = num(2) as u8;
                no_psow = num(6) != 0;
                let r = open_pager(&f.db, sz, no_psow);
                rc = match r {
                    Ok(mut x) => {
                        x.set_cache_size(num(3) as i32);
                        x.set_flags(num(4) as u32 | pager_flags::CACHESPILL);
                        x.locking_mode(num(5) as i32);
                        if jm != journal_mode::WAL {
                            x.set_journal_mode(i32::from(jm));
                        }
                        p = Some(x);
                        0
                    }
                    Err(e) => e.0,
                };
            }
            "walopen" => {
                let pp = p.as_mut().unwrap();
                let mut r = pp.shared_lock();
                if r.is_ok() {
                    match pp.get(1, 0) {
                        Ok(g) => {
                            r = pp.open_wal_mode(None).map(|_| ());
                            pp.unref_page_one(g);
                        }
                        Err(e) => r = Err(e),
                    }
                }
                rc = rc_of(&r);
            }
            "read" => {
                let pp = p.as_mut().unwrap();
                let mut r = pp.shared_lock();
                if r.is_ok() {
                    match pp.get(1, 0) {
                        Ok(g) => pg1 = Some(g),
                        Err(e) => r = Err(e),
                    }
                }
                rc = rc_of(&r);
            }
            "get" => {
                let pp = p.as_mut().unwrap();
                match pp.get(num(1) as u32, 0) {
                    Ok(g) => {
                        res = format!("{:016x}", fnv(pp.data(g)));
                        pp.unref(g);
                        rc = 0;
                    }
                    Err(e) => rc = e.0,
                }
            }
            "begin" => {
                rc = rc_of(&p.as_mut().unwrap().begin(num(1) != 0, false));
            }
            "write" => {
                let pp = p.as_mut().unwrap();
                let (pgno, off, len, seed) = (
                    num(1) as u32,
                    num(2) as usize,
                    num(3) as usize,
                    num(4) as u32,
                );
                let r = pp.get(pgno, 0).and_then(|g| {
                    let w = pp.write(g);
                    if w.is_ok() {
                        fill_pattern(pp.data_mut(g), off, len, seed);
                    }
                    pp.unref(g);
                    w
                });
                rc = rc_of(&r);
            }
            "commit" => {
                let pp = p.as_mut().unwrap();
                let r = pp
                    .commit_phase_one(None, false)
                    .and_then(|()| pp.commit_phase_two());
                n_sp = 0;
                rc = rc_of(&r);
            }
            "rollback" => {
                n_sp = 0;
                rc = rc_of(&p.as_mut().unwrap().rollback());
            }
            "savepoint" => {
                let r = p.as_mut().unwrap().open_savepoint(n_sp + 1);
                if r.is_ok() {
                    n_sp += 1;
                }
                rc = rc_of(&r);
            }
            "spop" => {
                let (o, i) = (num(1) as i32, num(2) as i32);
                let r = p.as_mut().unwrap().savepoint(o, i);
                n_sp = if o == SAVEPOINT_RELEASE {
                    i as usize
                } else {
                    i as usize + 1
                };
                rc = rc_of(&r);
            }
            "truncate" => {
                let pp = p.as_mut().unwrap();
                let r = pp.write(pg1.unwrap());
                if r.is_ok() {
                    pp.truncate_image(num(1) as u32);
                }
                rc = rc_of(&r);
            }
            "end" => {
                p.as_mut().unwrap().unref_page_one(pg1.take().unwrap());
                rc = 0;
            }
            "crash" => {
                copy_file(&f.db, &f.c);
                copy_file(&f.j, &f.cj);
                copy_file(&f.w, &f.cw);
                let _ = std::fs::remove_file(&f.cs);
                let got = crash_check(&f, sz, jm == journal_mode::WAL, no_psow);
                m.check(same_state(&got, want_state), || {
                    format!("line {}: {line}\n   rust: crash\t{got}", ln + 1)
                });
                if !same_state(&got, want_state) {
                    diverged = true;
                }
                continue;
            }
            "checkpoint" => {
                let (r, a, b) = p.as_mut().unwrap().checkpoint(num(1) as i32);
                res = format!("{a} {b}");
                rc = rc_of(&r);
            }
            "flush" => {
                rc = rc_of(&p.as_mut().unwrap().flush());
            }
            "cachesize" => {
                p.as_mut().unwrap().set_cache_size(num(1) as i32);
                rc = 0;
            }
            "close" => {
                if let Some(pg) = pg1.take() {
                    p.as_mut().unwrap().unref_page_one(pg);
                }
                let r = p.take().unwrap().close(true);
                rc = rc_of(&r);
            }
            o => panic!("unknown op {o}"),
        }
        let st = state(&f, p.as_ref(), rc);
        let ok = res == want_res && same_state(&st, want_state);
        m.check(ok, || {
            format!("line {}: {line}\n   rust: {res}\t{st}", ln + 1)
        });
        if !ok {
            diverged = true;
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    m.finish("pager");
}
