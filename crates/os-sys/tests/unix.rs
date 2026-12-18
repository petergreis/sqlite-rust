//! Tests for the Unix system calls.
//!
//! Locks only conflict between processes, so most tests start a second
//! process.  The test binary re-runs itself with the `child_helper` test
//! selected and an environment variable that says what to do.  The child
//! prints `READY` once it holds its lock or has written its data, then
//! waits until the parent closes its stdin.
//!
//! The interoperability tests use C SQLite through Python's `sqlite3`
//! module.  They are skipped (with a message) if `python3` is not
//! available.
#![cfg(unix)]

use sqlite3_os_sys::lock::{LockKind, get_lock, set_lock};
use sqlite3_os_sys::lock_bytes::*;
use sqlite3_os_sys::shm::SharedMapping;
use sqlite3_os_sys::sync::full_fsync;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::os::fd::AsFd;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::Ordering;

fn temp_file(name: &str, len: u64) -> (PathBuf, File) {
    let dir = std::env::temp_dir().join(format!("os-sys-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(name);
    let f = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(&path)
        .unwrap();
    f.set_len(len).unwrap();
    (path, f)
}

/// A running helper process that holds something until dropped.
struct Helper {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: Option<BufReader<std::process::ChildStdout>>,
}

impl Helper {
    fn wait_ready(mut child: Child) -> Helper {
        let stdin = child.stdin.take();
        let mut out = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        while out.read_line(&mut line).unwrap_or(0) > 0 {
            if line.contains("READY") {
                return Helper {
                    child,
                    stdin,
                    stdout: Some(out),
                };
            }
            if line.contains("FAILED") || line.contains("panicked") {
                break;
            }
            line.clear();
        }
        let status = child.wait().unwrap();
        panic!("helper exited before becoming ready: {status}");
    }

    fn pid(&self) -> i32 {
        self.child.id() as i32
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        drop(self.stdin.take());
        // Drain the helper's remaining output so it never writes to a
        // closed pipe.
        if let Some(mut out) = self.stdout.take() {
            let _ = std::io::copy(&mut out, &mut std::io::sink());
        }
        let _ = self.child.wait();
    }
}

/// Start this test binary as a helper doing `task` with `args`.
fn spawn_helper(task: &str, args: &[String]) -> Helper {
    let child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "child_helper", "--nocapture", "--test-threads=1"])
        .env("OS_SYS_HELPER", format!("{task}|{}", args.join("|")))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    Helper::wait_ready(child)
}

/// The helper side.  A no-op in a normal test run.
#[test]
fn child_helper() {
    let Ok(spec) = std::env::var("OS_SYS_HELPER") else {
        return;
    };
    let parts: Vec<&str> = spec.split('|').collect();
    // Keep the file open while waiting: closing it would drop the locks.
    let _keep: Box<dyn std::any::Any> = match parts[0] {
        "lock" => {
            let f = OpenOptions::new()
                .read(true)
                .write(true)
                .open(parts[1])
                .unwrap();
            let kind = if parts[2] == "w" {
                LockKind::Write
            } else {
                LockKind::Read
            };
            let start: u64 = parts[3].parse().unwrap();
            let len: u64 = parts[4].parse().unwrap();
            assert!(
                set_lock(f.as_fd(), kind, start, len).unwrap(),
                "helper could not lock"
            );
            Box::new(f)
        }
        "shm" => {
            let f = OpenOptions::new()
                .read(true)
                .write(true)
                .open(parts[1])
                .unwrap();
            let m = SharedMapping::map(&f, 0, 32768, true).unwrap();
            m.store_u32(
                parts[2].parse().unwrap(),
                parts[3].parse().unwrap(),
                Ordering::SeqCst,
            );
            Box::new((f, m))
        }
        other => panic!("unknown helper task {other}"),
    };
    println!("READY");
    std::io::stdout().flush().unwrap();
    let mut s = String::new();
    while std::io::stdin().read_line(&mut s).unwrap_or(0) > 0 {}
}

#[test]
fn locks_conflict_between_processes() {
    let (path, f) = temp_file("locks.db", 0);
    let p = path.to_str().unwrap().to_owned();

    // Another process write-locks the RESERVED byte.
    let h = spawn_helper(
        "lock",
        &[p.clone(), "w".into(), RESERVED_BYTE.to_string(), "1".into()],
    );
    let c = get_lock(f.as_fd(), LockKind::Read, RESERVED_BYTE, 1)
        .unwrap()
        .expect("conflict expected");
    assert_eq!(
        (c.kind, c.pid, c.start, c.len),
        (LockKind::Write, h.pid(), RESERVED_BYTE, 1)
    );
    assert!(
        !set_lock(f.as_fd(), LockKind::Read, RESERVED_BYTE, 1).unwrap(),
        "should be busy"
    );
    // Neighbouring bytes are free: these are byte-range locks.
    assert!(
        get_lock(f.as_fd(), LockKind::Write, PENDING_BYTE, 1)
            .unwrap()
            .is_none()
    );
    assert!(set_lock(f.as_fd(), LockKind::Write, SHARED_FIRST, SHARED_SIZE).unwrap());
    assert!(set_lock(f.as_fd(), LockKind::Unlock, SHARED_FIRST, SHARED_SIZE).unwrap());
    drop(h);

    // Once the helper exits its lock is gone.
    assert!(
        get_lock(f.as_fd(), LockKind::Write, RESERVED_BYTE, 1)
            .unwrap()
            .is_none()
    );
    assert!(set_lock(f.as_fd(), LockKind::Write, RESERVED_BYTE, 1).unwrap());

    // Shared locks are compatible with each other.
    let h = spawn_helper(
        "lock",
        &[
            p,
            "r".into(),
            SHARED_FIRST.to_string(),
            SHARED_SIZE.to_string(),
        ],
    );
    assert!(set_lock(f.as_fd(), LockKind::Read, SHARED_FIRST, SHARED_SIZE).unwrap());
    let c = get_lock(f.as_fd(), LockKind::Write, SHARED_FIRST, SHARED_SIZE)
        .unwrap()
        .unwrap();
    assert_eq!((c.kind, c.pid), (LockKind::Read, h.pid()));
}

#[test]
fn locks_in_one_process_never_conflict() {
    let (path, f1) = temp_file("same-process.db", 0);
    let f2 = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .unwrap();
    assert!(set_lock(f1.as_fd(), LockKind::Write, PENDING_BYTE, 1).unwrap());
    // POSIX locks belong to the process: the second descriptor is not
    // blocked and F_GETLK does not report our own lock.
    assert!(set_lock(f2.as_fd(), LockKind::Write, PENDING_BYTE, 1).unwrap());
    assert!(
        get_lock(f2.as_fd(), LockKind::Write, PENDING_BYTE, 1)
            .unwrap()
            .is_none()
    );
}

#[test]
fn write_lock_needs_writable_descriptor() {
    let (path, _f) = temp_file("readonly.db", 0);
    let ro = File::open(&path).unwrap();
    assert!(set_lock(ro.as_fd(), LockKind::Write, PENDING_BYTE, 1).is_err());
    assert!(set_lock(ro.as_fd(), LockKind::Read, PENDING_BYTE, 1).unwrap());
}

// ---------------------------------------------------------------------------
// Interoperability with C SQLite
// ---------------------------------------------------------------------------

fn python_with_sqlite() -> bool {
    let ok = Command::new("python3")
        .args(["-c", "import sqlite3"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        eprintln!("skipping: python3 with the sqlite3 module is not available");
    }
    ok
}

fn python(script: &str, db: &Path) -> Command {
    let mut c = Command::new("python3");
    c.args(["-c", script, db.to_str().unwrap()]);
    c
}

/// C SQLite holding an EXCLUSIVE lock (rollback-journal mode) must show up
/// as write locks on the exact bytes this crate's constants name.
#[test]
fn sees_locks_taken_by_c_sqlite() {
    if !python_with_sqlite() {
        return;
    }
    let (path, _) = temp_file("interop-c-holds.db", 0);
    let script = r#"
import sqlite3, sys
c = sqlite3.connect(sys.argv[1], isolation_level=None)
c.execute("PRAGMA journal_mode=DELETE")
c.execute("CREATE TABLE IF NOT EXISTS t(x)")
c.execute("BEGIN EXCLUSIVE")
c.execute("INSERT INTO t VALUES(1)")
print("READY", flush=True)
sys.stdin.read()
"#;
    let child = python(script, &path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let h = Helper::wait_ready(child);
    let f = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .unwrap();
    for (what, start, len) in [
        ("RESERVED", RESERVED_BYTE, 1),
        ("PENDING", PENDING_BYTE, 1),
        ("SHARED range", SHARED_FIRST, SHARED_SIZE),
    ] {
        let c = get_lock(f.as_fd(), LockKind::Read, start, len)
            .unwrap()
            .unwrap_or_else(|| panic!("C SQLite holds no lock on the {what} byte(s)"));
        assert_eq!((c.kind, c.pid), (LockKind::Write, h.pid()), "{what}");
    }
    assert!(!set_lock(f.as_fd(), LockKind::Read, SHARED_FIRST, SHARED_SIZE).unwrap());
}

/// A shared-range write lock taken here must make C SQLite report
/// "database is locked".
#[test]
fn c_sqlite_sees_our_locks() {
    if !python_with_sqlite() {
        return;
    }
    let (path, _) = temp_file("interop-rust-holds.db", 0);
    let setup = r#"
import sqlite3, sys
c = sqlite3.connect(sys.argv[1]); c.execute("CREATE TABLE t(x)"); c.commit()
"#;
    assert!(python(setup, &path).status().unwrap().success());
    let probe = r#"
import sqlite3, sys
try:
    sqlite3.connect(sys.argv[1], timeout=0).execute("SELECT count(*) FROM t").fetchall()
    print("OK")
except sqlite3.OperationalError as e:
    print(e)
"#;
    let run_probe = || String::from_utf8(python(probe, &path).output().unwrap().stdout).unwrap();
    assert_eq!(run_probe().trim(), "OK");

    let f = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .unwrap();
    assert!(set_lock(f.as_fd(), LockKind::Write, PENDING_BYTE, 1).unwrap());
    assert!(set_lock(f.as_fd(), LockKind::Write, SHARED_FIRST, SHARED_SIZE).unwrap());
    assert_eq!(run_probe().trim(), "database is locked");

    assert!(set_lock(f.as_fd(), LockKind::Unlock, 0, 0).unwrap());
    assert_eq!(run_probe().trim(), "OK");
}

// ---------------------------------------------------------------------------
// Shared memory and sync
// ---------------------------------------------------------------------------

#[test]
fn shared_memory_is_shared_between_processes() {
    let (path, f) = temp_file("wal-index-shm", 32768);
    let m = SharedMapping::map(&f, 0, 32768, true).unwrap();
    assert_eq!(m.load_u32(64, Ordering::SeqCst), 0);
    let _h = spawn_helper(
        "shm",
        &[path.to_str().unwrap().into(), "64".into(), "3000001".into()],
    );
    assert_eq!(m.load_u32(64, Ordering::SeqCst), 3_000_001);

    // A second mapping in this process sees the same memory.
    let m2 = SharedMapping::map(&f, 0, 32768, false).unwrap();
    m.store_u16(130, 0xbeef, Ordering::SeqCst);
    assert_eq!(m2.load_u16(130, Ordering::SeqCst), 0xbeef);
    m.write_bytes(200, b"WAL index");
    let mut buf = [0u8; 9];
    m2.read_bytes(200, &mut buf);
    assert_eq!(&buf, b"WAL index");
    assert_eq!(m.compare_exchange_u32(64, 3_000_001, 7), Ok(3_000_001));
    assert_eq!(m.compare_exchange_u32(64, 3_000_001, 8), Err(7));

    // And the data reaches the file.
    drop((m, m2));
    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(&bytes[200..209], b"WAL index");
}

#[test]
fn shared_memory_checks() {
    let (_path, f) = temp_file("checks-shm", 4096);
    assert!(
        SharedMapping::map(&f, 0, 8192, true).is_err(),
        "past end of file"
    );
    assert!(
        SharedMapping::map(&f, 100, 64, true).is_err(),
        "unaligned offset"
    );
    let ro = SharedMapping::map(&f, 0, 4096, false).unwrap();
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        ro.store_u32(0, 1, Ordering::SeqCst)
    }));
    assert!(
        r.is_err(),
        "store to read-only mapping must panic, not fault"
    );
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        ro.load_u32(2, Ordering::SeqCst)
    }));
    assert!(r.is_err(), "misaligned load must panic");
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        ro.load_u32(4096, Ordering::SeqCst)
    }));
    assert!(r.is_err(), "out-of-bounds load must panic");
}

#[test]
fn fsync_variants() {
    let (_path, mut f) = temp_file("sync.db", 0);
    f.write_all(b"data").unwrap();
    full_fsync(f.as_fd(), false, false).unwrap();
    full_fsync(f.as_fd(), true, true).unwrap();
}
