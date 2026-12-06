//! The Rust pager and C SQLite on the same real database files: each rolls
//! back the other's hot journals, and in WAL mode they read each other's
//! commits concurrently through the shared wal-index.
//!
//! C SQLite is reached through Python's `sqlite3` module; the tests are
//! skipped when it is not available.
#![cfg(unix)]

use std::io::{BufRead, BufReader, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use sqlite3::os::{vfs_find, FileName, OpenFlags};
use sqlite3::pager::Pager;

fn python_ok() -> bool {
    let ok = Command::new("python3")
        .args(["-c", "import sqlite3"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        eprintln!("skipping: python3 with sqlite3 is not available");
    }
    ok
}

fn tmpdir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("sqlite-rs-pgi-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d.canonicalize().unwrap()
}

fn py(script: &str, db: &Path) -> String {
    let out = Command::new("python3")
        .args(["-c", script, db.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "python failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

struct Holder(Child);
impl Holder {
    fn start(script: &str, db: &Path) -> Holder {
        let mut c = Command::new("python3")
            .args(["-c", script, db.to_str().unwrap()])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(c.stdout.as_mut().unwrap())
            .read_line(&mut line)
            .unwrap();
        assert_eq!(line.trim(), "READY");
        Holder(c)
    }
    /// Tell the script to continue and read its next line.
    fn step(&mut self) -> String {
        self.0.stdin.as_mut().unwrap().write_all(b"x\n").unwrap();
        self.0.stdin.as_mut().unwrap().flush().unwrap();
        let mut line = String::new();
        BufReader::new(self.0.stdout.as_mut().unwrap())
            .read_line(&mut line)
            .unwrap();
        line.trim().to_owned()
    }
}
impl Drop for Holder {
    fn drop(&mut self) {
        let _ = self.0.stdin.take();
        let _ = self.0.wait();
    }
}

fn open(path: &Path) -> Pager {
    let vfs = vfs_find(None).unwrap();
    let mut p = Pager::open(
        vfs,
        Some(&FileName::new(path.as_os_str().as_bytes())),
        16,
        0,
        OpenFlags::READWRITE | OpenFlags::CREATE | OpenFlags::MAIN_DB,
    )
    .unwrap();
    // Use the page size stored in the database header (b-tree's job).
    let hdr = p.read_file_header(100).unwrap();
    if &hdr[..16] == b"SQLite format 3\0" {
        let raw = u32::from(u16::from_be_bytes([hdr[16], hdr[17]]));
        let mut sz = if raw == 1 { 65536 } else { raw };
        p.set_page_size(&mut sz, -1).unwrap();
    }
    p
}

/// Start a read transaction and return page 1, switching to WAL mode
/// when the header says so (as `lockBtree` does).
fn begin_read(p: &mut Pager) -> sqlite3::pcache::PageId {
    loop {
        p.shared_lock().unwrap();
        let pg1 = p.get(1, 0).unwrap();
        if p.data(pg1)[18] == 2 && !p.has_wal() {
            p.open_wal_mode(None).unwrap();
            p.unref_page_one(pg1);
            continue;
        }
        return pg1;
    }
}

/// Every page as the pager sees it, concatenated (the logical database).
fn logical_content(p: &mut Pager) -> Vec<u8> {
    let pg1 = begin_read(p);
    let n = p.page_count();
    let mut out = Vec::new();
    for i in 1..=n {
        let g = p.get(i, 0).unwrap();
        out.extend_from_slice(p.data(g));
        p.unref(g);
    }
    p.unref_page_one(pg1);
    out
}

/// Replace `from` with `to` (same length) wherever it occurs in the
/// database, inside one write transaction.  Returns how many pages
/// changed.
fn replace_bytes(p: &mut Pager, from: &[u8], to: &[u8], commit: bool) -> usize {
    assert_eq!(from.len(), to.len());
    let pg1 = begin_read(p);
    p.begin(false, false).unwrap();
    let mut changed = 0;
    for i in 1..=p.page_count() {
        let g = p.get(i, 0).unwrap();
        if let Some(pos) = p.data(g).windows(from.len()).position(|w| w == from) {
            p.write(g).unwrap();
            p.data_mut(g)[pos..pos + to.len()].copy_from_slice(to);
            changed += 1;
        }
        p.unref(g);
    }
    if commit {
        p.commit_phase_one(None, false).unwrap();
        p.commit_phase_two().unwrap();
        p.unref_page_one(pg1);
    }
    // Otherwise the transaction stays open (the caller simulates a crash).
    changed
}

const MAKE_DB: &str = r#"
import sqlite3, sys
c = sqlite3.connect(sys.argv[1], isolation_level=None)
c.execute("PRAGMA page_size=1024")
c.execute("CREATE TABLE t(a INTEGER PRIMARY KEY, b TEXT)")
c.execute("BEGIN")
for i in range(400):
    c.execute("INSERT INTO t(b) VALUES(?)", ("row-%05d-" % i + "x"*60,))
c.execute("COMMIT")
print("ok")
"#;

const CHECK: &str = r#"
import sqlite3, sys
c = sqlite3.connect(sys.argv[1])
print(c.execute("PRAGMA integrity_check").fetchone()[0],
      c.execute("SELECT count(*) FROM t").fetchone()[0],
      c.execute("SELECT count(*) FROM t WHERE b GLOB 'ROW-*'").fetchone()[0])
"#;

#[test]
fn c_reads_rust_commit_and_rolls_back_rust_hot_journal() {
    if !python_ok() {
        return;
    }
    let d = tmpdir("rj");
    let db = d.join("a.db");
    assert_eq!(py(MAKE_DB, &db), "ok");

    // A committed change through the Rust pager is visible to C.
    let mut p = open(&db);
    // (Stale copies in free space after page splits may change too.)
    assert!(replace_bytes(&mut p, b"row-00007-", b"ROW-00007-", true) >= 1);
    drop(p);
    assert_eq!(py(CHECK, &db), "ok 400 1");

    // A crash in the middle of a Rust transaction: the database file has
    // already been overwritten (small cache, so pages were spilled), and
    // the journal is hot.  C must roll it back to the committed state.
    let before = std::fs::read(&db).unwrap();
    let mut p = open(&db);
    p.set_cache_size(2);
    let n = replace_bytes(&mut p, b"row-", b"ROW-", false);
    assert!(n > 10);
    p.flush().unwrap();
    let crash = d.join("crash.db");
    std::fs::copy(&db, &crash).unwrap();
    std::fs::copy(d.join("a.db-journal"), d.join("crash.db-journal")).unwrap();
    assert_ne!(std::fs::read(&crash).unwrap(), before, "pages were spilled");
    p.rollback().unwrap();
    drop(p);
    assert_eq!(py(CHECK, &crash), "ok 400 1");
    assert_eq!(
        std::fs::read(&crash).unwrap(),
        before,
        "C restored the exact bytes"
    );
    assert!(!d.join("crash.db-journal").exists());
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn rust_rolls_back_c_hot_journal() {
    if !python_ok() {
        return;
    }
    let d = tmpdir("cj");
    let db = d.join("b.db");
    assert_eq!(py(MAKE_DB, &db), "ok");
    let before = std::fs::read(&db).unwrap();
    // C changes every row with a tiny cache (so it spills to the database
    // file) and dies without committing.
    let out = py(
        r#"
import sqlite3, sys, os
c = sqlite3.connect(sys.argv[1], isolation_level=None)
c.execute("PRAGMA cache_size=2")
c.execute("BEGIN")
c.execute("UPDATE t SET b=upper(b)")
sys.stdout.write("spilled\n"); sys.stdout.flush()
os._exit(0)
"#,
        &db,
    );
    assert_eq!(out, "spilled");
    assert!(d.join("b.db-journal").exists());
    assert_ne!(std::fs::read(&db).unwrap(), before);

    // The Rust pager finds the hot journal and rolls it back.
    let mut p = open(&db);
    let content = logical_content(&mut p);
    drop(p);
    assert_eq!(content, before);
    assert_eq!(std::fs::read(&db).unwrap(), before);
    assert!(!d.join("b.db-journal").exists());
    assert_eq!(py(CHECK, &db), "ok 400 0");
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn wal_shared_between_c_and_rust() {
    if !python_ok() {
        return;
    }
    let d = tmpdir("wal");
    let db = d.join("w.db");
    assert_eq!(py(MAKE_DB, &db), "ok");
    // C switches to WAL, commits a change, and keeps a reader open on that
    // snapshot while Rust writes.
    let mut c = Holder::start(
        r#"
import sqlite3, sys
c = sqlite3.connect(sys.argv[1], isolation_level=None)
c.execute("PRAGMA journal_mode=WAL")
c.execute("UPDATE t SET b='row-00001-wal' || substr(b, 14) WHERE a=2")
c.execute("BEGIN")
c.execute("SELECT count(*) FROM t").fetchone()
print("READY", flush=True)
sys.stdin.readline()
print(c.execute("SELECT count(*) FROM t WHERE b GLOB 'ROW-*'").fetchone()[0], flush=True)
c.execute("COMMIT")
sys.stdin.readline()
print(c.execute("SELECT count(*) FROM t WHERE b GLOB 'ROW-*'").fetchone()[0], flush=True)
sys.stdin.readline()
print(c.execute("PRAGMA wal_checkpoint(TRUNCATE)").fetchone(), flush=True)
"#,
        &db,
    );
    // Rust sees C's WAL commit...
    let mut p = open(&db);
    let content = logical_content(&mut p);
    assert!(content.windows(13).any(|w| w == b"row-00001-wal"));
    assert!(p.has_wal());
    // ...and commits its own change into the WAL.
    assert!(replace_bytes(&mut p, b"row-00009-", b"ROW-00009-", true) >= 1);
    // C's open read transaction still sees its old snapshot; a new one
    // sees the Rust commit.
    assert_eq!(c.step(), "0");
    assert_eq!(c.step(), "1");
    // C has ended its read transaction, so the whole WAL can be
    // checkpointed.
    let (rc, n_log, n_ckpt) = p.checkpoint(sqlite3::wal::CHECKPOINT_PASSIVE);
    rc.unwrap();
    assert!(n_log > 0);
    assert_eq!(n_log, n_ckpt);
    // C truncates the WAL; Rust's next read transaction notices.
    assert_eq!(c.step(), "(0, 0, 0)");
    drop(c);
    let after = logical_content(&mut p);
    assert!(after.windows(10).any(|w| w == b"ROW-00009-"));
    p.close(true).unwrap();
    assert_eq!(py(CHECK, &db), "ok 400 1");
    assert!(
        !d.join("w.db-wal").exists(),
        "the last connection removed the WAL"
    );
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn checkpoint_respects_c_reader() {
    if !python_ok() {
        return;
    }
    let d = tmpdir("ckpt");
    let db = d.join("k.db");
    assert_eq!(py(MAKE_DB, &db), "ok");
    py(
        r#"
import sqlite3, sys
c = sqlite3.connect(sys.argv[1], isolation_level=None)
c.execute("PRAGMA journal_mode=WAL")
c.execute("PRAGMA wal_autocheckpoint=0")
c.execute("UPDATE t SET b=b||'!' WHERE a=1")
print("ok")
"#,
        &db,
    );
    let mut p = open(&db);
    let _ = logical_content(&mut p); // opens the WAL
                                     // Some frames that are not checkpointed yet, so that C's reader gets
                                     // a read mark in the middle of the WAL (not read-lock 0).
    replace_bytes(&mut p, b"row-00050-", b"ROW-00050-", true);
    // C pins the current snapshot.
    let mut c = Holder::start(
        r#"
import sqlite3, sys
c = sqlite3.connect(sys.argv[1], isolation_level=None)
c.execute("BEGIN")
c.execute("SELECT count(*) FROM t").fetchone()
print("READY", flush=True)
sys.stdin.readline()
c.execute("COMMIT")
print("done", flush=True)
"#,
        &db,
    );
    // Rust commits more; the checkpoint must stop at C's read mark.
    replace_bytes(&mut p, b"row-00100-", b"ROW-00100-", true);
    replace_bytes(&mut p, b"row-00200-", b"ROW-00200-", true);
    let (rc, n_log, n_ckpt) = p.checkpoint(sqlite3::wal::CHECKPOINT_PASSIVE);
    rc.unwrap();
    assert!(
        n_ckpt < n_log,
        "checkpoint went past a reader: {n_ckpt} of {n_log}"
    );
    // A RESTART checkpoint cannot finish either.
    let (rc, _, _) = p.checkpoint(sqlite3::wal::CHECKPOINT_RESTART);
    assert_eq!(rc, Err(sqlite3::error::ErrorCode::BUSY));
    assert_eq!(c.step(), "done");
    drop(c);
    let (rc, n_log, n_ckpt) = p.checkpoint(sqlite3::wal::CHECKPOINT_PASSIVE);
    rc.unwrap();
    assert_eq!(n_log, n_ckpt);
    p.close(true).unwrap();
    assert_eq!(py(CHECK, &db), "ok 400 3");
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn write_after_concurrent_commit_is_busy_snapshot() {
    if !python_ok() {
        return;
    }
    let d = tmpdir("snap");
    let db = d.join("s.db");
    assert_eq!(py(MAKE_DB, &db), "ok");
    let mut c = Holder::start(
        r#"
import sqlite3, sys
c = sqlite3.connect(sys.argv[1], isolation_level=None)
c.execute("PRAGMA journal_mode=WAL")
print("READY", flush=True)
sys.stdin.readline()
c.execute("UPDATE t SET b=b||'!' WHERE a=3")
print("committed", flush=True)
sys.stdin.readline()
"#,
        &db,
    );
    let mut p = open(&db);
    let pg1 = begin_read(&mut p);
    assert_eq!(c.step(), "committed");
    // Our snapshot is older than the newest commit: no write transaction.
    assert_eq!(
        p.begin(false, false),
        Err(sqlite3::error::ErrorCode::BUSY_SNAPSHOT)
    );
    p.unref_page_one(pg1);
    // A new read transaction can write.
    let pg1 = begin_read(&mut p);
    p.begin(false, false).unwrap();
    p.rollback().unwrap();
    p.unref_page_one(pg1);
    drop(c);
    drop(p);
    std::fs::remove_dir_all(d).unwrap();
}
