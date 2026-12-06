//! Tests of the Unix VFS (`os_unix.c` port): the lock state machine
//! between connections of one process, deferred closing of descriptors,
//! and interoperability with C SQLite in another process (through
//! Python's `sqlite3` module; those tests are skipped if it is missing).
#![cfg(unix)]

use std::io::{BufRead, BufReader, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::Ordering;

use sqlite3::error::ErrorCode;
use sqlite3::os::{vfs_find, FileControl, FileName, LockLevel, OpenFlags, ShmLockOp, Vfs, VfsFile};

fn tmpdir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("sqlite-rs-osunix-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d.canonicalize().unwrap()
}

fn fname(p: &Path) -> FileName {
    FileName::new(p.as_os_str().as_bytes())
}

const MAIN_RWC: OpenFlags = OpenFlags(0x2 | 0x4 | 0x100);

fn open_db(vfs: &dyn Vfs, p: &Path) -> Box<dyn VfsFile> {
    vfs.open(Some(&fname(p)), MAIN_RWC).unwrap().0
}

fn lock_state(f: &mut dyn VfsFile) -> LockLevel {
    let mut fc = FileControl::LockState(LockLevel::None);
    f.file_control(&mut fc).unwrap();
    match fc {
        FileControl::LockState(l) => l,
        _ => unreachable!(),
    }
}

// ---------------------------------------------------------------------------
// One process, several connections (lock1/lock2-style scenarios)
// ---------------------------------------------------------------------------

#[test]
fn lock_state_machine_between_connections() {
    let d = tmpdir("sm");
    let p = d.join("sm.db");
    let vfs = vfs_find(Some("unix")).unwrap();
    let mut a = open_db(&*vfs, &p);
    let mut b = open_db(&*vfs, &p);

    a.lock(LockLevel::Shared).unwrap();
    b.lock(LockLevel::Shared).unwrap();
    assert!(!a.check_reserved_lock().unwrap());

    a.lock(LockLevel::Reserved).unwrap();
    assert!(b.check_reserved_lock().unwrap());
    assert_eq!(b.lock(LockLevel::Reserved), Err(ErrorCode::BUSY));

    // A wants EXCLUSIVE while B still reads: BUSY, but A keeps PENDING.
    assert_eq!(a.lock(LockLevel::Exclusive), Err(ErrorCode::BUSY));
    assert_eq!(lock_state(&mut *a), LockLevel::Pending);
    // PENDING keeps new readers out.
    let mut c = open_db(&*vfs, &p);
    assert_eq!(c.lock(LockLevel::Shared), Err(ErrorCode::BUSY));

    b.unlock(LockLevel::None).unwrap();
    a.lock(LockLevel::Exclusive).unwrap();
    assert_eq!(lock_state(&mut *a), LockLevel::Exclusive);
    assert_eq!(b.lock(LockLevel::Shared), Err(ErrorCode::BUSY));

    // Downgrade to SHARED lets readers back in.
    a.unlock(LockLevel::Shared).unwrap();
    b.lock(LockLevel::Shared).unwrap();
    c.lock(LockLevel::Shared).unwrap();
    a.unlock(LockLevel::None).unwrap();
    b.unlock(LockLevel::None).unwrap();
    c.unlock(LockLevel::None).unwrap();

    // With everyone gone, one connection can go all the way up.
    a.lock(LockLevel::Shared).unwrap();
    a.lock(LockLevel::Exclusive).unwrap();
    a.unlock(LockLevel::None).unwrap();
    assert_eq!(lock_state(&mut *a), LockLevel::None);
    drop((a, b, c));
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn unix_none_never_locks() {
    let d = tmpdir("none");
    let p = d.join("n.db");
    let vfs = vfs_find(Some("unix-none")).unwrap();
    let mut a = open_db(&*vfs, &p);
    let mut b = open_db(&*vfs, &p);
    a.lock(LockLevel::Shared).unwrap();
    a.lock(LockLevel::Exclusive).unwrap();
    b.lock(LockLevel::Shared).unwrap();
    b.lock(LockLevel::Exclusive).unwrap();
    assert!(!b.check_reserved_lock().unwrap());
    assert_eq!(lock_state(&mut *a), LockLevel::None);
    std::fs::remove_dir_all(d).unwrap();
}

// ---------------------------------------------------------------------------
// C SQLite in another process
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

/// Run `script` against `db` and return what it prints.
fn py_run(script: &str, db: &Path) -> String {
    let out = python(script, db).output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

/// A Python process that holds something until dropped.
struct Holder(Child);

impl Holder {
    fn start(script: &str, db: &Path) -> Holder {
        let mut child = python(script, db)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.as_mut().unwrap())
            .read_line(&mut line)
            .unwrap();
        assert_eq!(line.trim(), "READY");
        Holder(child)
    }
}

impl Drop for Holder {
    fn drop(&mut self) {
        let _ = self.0.stdin.take().map(|mut s| s.write_all(b"x"));
        let _ = self.0.wait();
    }
}

const PROBE_READ: &str = r#"
import sqlite3, sys
try:
    sqlite3.connect(sys.argv[1], timeout=0).execute("SELECT count(*) FROM t").fetchall()
    print("OK")
except sqlite3.OperationalError as e:
    print(e)
"#;

const PROBE_WRITE: &str = r#"
import sqlite3, sys
try:
    c = sqlite3.connect(sys.argv[1], timeout=0, isolation_level=None)
    c.execute("BEGIN IMMEDIATE"); c.execute("ROLLBACK")
    print("OK")
except sqlite3.OperationalError as e:
    print(e)
"#;

fn make_table(db: &Path, journal_mode: &str) {
    let s = format!(
        r#"
import sqlite3, sys
c = sqlite3.connect(sys.argv[1], isolation_level=None)
c.execute("PRAGMA journal_mode={journal_mode}")
c.execute("CREATE TABLE t(x)")
c.execute("INSERT INTO t VALUES(1)")
print("done")
"#
    );
    assert_eq!(py_run(&s, db), "done");
}

#[test]
fn c_sqlite_sees_our_lock_levels() {
    if !python_with_sqlite() {
        return;
    }
    let d = tmpdir("c-sees");
    let p = d.join("c.db");
    make_table(&p, "DELETE");
    let vfs = vfs_find(None).unwrap();
    let mut f = open_db(&*vfs, &p);

    assert_eq!(py_run(PROBE_WRITE, &p), "OK");
    f.lock(LockLevel::Shared).unwrap();
    assert_eq!(py_run(PROBE_READ, &p), "OK");
    assert_eq!(py_run(PROBE_WRITE, &p), "OK");
    f.lock(LockLevel::Reserved).unwrap();
    assert_eq!(py_run(PROBE_READ, &p), "OK");
    assert_eq!(py_run(PROBE_WRITE, &p), "database is locked");
    f.lock(LockLevel::Exclusive).unwrap();
    assert_eq!(py_run(PROBE_READ, &p), "database is locked");
    f.unlock(LockLevel::Shared).unwrap();
    assert_eq!(py_run(PROBE_READ, &p), "OK");
    f.unlock(LockLevel::None).unwrap();
    assert_eq!(py_run(PROBE_WRITE, &p), "OK");
    drop(f);
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn we_see_c_sqlite_lock_levels() {
    if !python_with_sqlite() {
        return;
    }
    let d = tmpdir("we-see");
    let p = d.join("w.db");
    make_table(&p, "DELETE");
    let vfs = vfs_find(None).unwrap();
    let mut f = open_db(&*vfs, &p);

    {
        let _h = Holder::start(
            r#"
import sqlite3, sys
c = sqlite3.connect(sys.argv[1], isolation_level=None)
c.execute("BEGIN IMMEDIATE")
print("READY", flush=True)
sys.stdin.read(1)
"#,
            &p,
        );
        // C holds RESERVED.
        f.lock(LockLevel::Shared).unwrap();
        assert!(f.check_reserved_lock().unwrap());
        assert_eq!(f.lock(LockLevel::Reserved), Err(ErrorCode::BUSY));
        f.unlock(LockLevel::None).unwrap();
    }
    {
        let _h = Holder::start(
            r#"
import sqlite3, sys
c = sqlite3.connect(sys.argv[1], isolation_level=None)
c.execute("BEGIN EXCLUSIVE")
print("READY", flush=True)
sys.stdin.read(1)
"#,
            &p,
        );
        assert_eq!(f.lock(LockLevel::Shared), Err(ErrorCode::BUSY));
        assert_eq!(lock_state(&mut *f), LockLevel::None);
    }
    {
        let _h = Holder::start(
            r#"
import sqlite3, sys
c = sqlite3.connect(sys.argv[1], isolation_level=None)
c.execute("BEGIN")
c.execute("SELECT * FROM t").fetchall()
print("READY", flush=True)
sys.stdin.read(1)
"#,
            &p,
        );
        // C reads: we may reserve, but not take EXCLUSIVE; we stay PENDING.
        f.lock(LockLevel::Shared).unwrap();
        f.lock(LockLevel::Reserved).unwrap();
        assert_eq!(f.lock(LockLevel::Exclusive), Err(ErrorCode::BUSY));
        assert_eq!(lock_state(&mut *f), LockLevel::Pending);
    }
    // The reader is gone.
    f.lock(LockLevel::Exclusive).unwrap();
    f.unlock(LockLevel::None).unwrap();
    assert!(!f.check_reserved_lock().unwrap());
    drop(f);
    std::fs::remove_dir_all(d).unwrap();
}

/// Closing one connection must not drop the POSIX locks another
/// connection in this process holds on the same file (the fd is parked).
#[test]
fn close_defers_while_other_connection_holds_locks() {
    if !python_with_sqlite() {
        return;
    }
    let d = tmpdir("defer");
    let p = d.join("d.db");
    make_table(&p, "DELETE");
    let vfs = vfs_find(None).unwrap();
    let mut a = open_db(&*vfs, &p);
    a.lock(LockLevel::Shared).unwrap();
    a.lock(LockLevel::Reserved).unwrap();
    {
        let mut b = open_db(&*vfs, &p);
        let mut buf = [0u8; 16];
        b.read(&mut buf, 0).unwrap();
        assert_eq!(&buf, b"SQLite format 3\0");
    } // b closed here; a naive close() would release a's locks
    assert_eq!(py_run(PROBE_WRITE, &p), "database is locked");
    // A new connection reuses the parked descriptor.
    let c = open_db(&*vfs, &p);
    drop(c);
    assert_eq!(py_run(PROBE_WRITE, &p), "database is locked");
    a.unlock(LockLevel::None).unwrap();
    assert_eq!(py_run(PROBE_WRITE, &p), "OK");
    drop(a);
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn unix_excl_keeps_other_processes_out() {
    if !python_with_sqlite() {
        return;
    }
    let d = tmpdir("excl");
    let p = d.join("x.db");
    make_table(&p, "DELETE");
    let vfs = vfs_find(Some("unix-excl")).unwrap();
    let mut f = open_db(&*vfs, &p);
    assert_eq!(py_run(PROBE_READ, &p), "OK");
    f.lock(LockLevel::Shared).unwrap();
    f.unlock(LockLevel::None).unwrap();
    // The process lock stays until the file is closed.
    assert_eq!(py_run(PROBE_READ, &p), "database is locked");
    drop(f);
    assert_eq!(py_run(PROBE_READ, &p), "OK");
    std::fs::remove_dir_all(d).unwrap();
}

/// The WAL index: map C SQLite's `-shm`, read its header, and take a WAL
/// lock that C must respect.
#[test]
fn shared_memory_interop() {
    if !python_with_sqlite() {
        return;
    }
    let d = tmpdir("shm");
    let p = d.join("s.db");
    make_table(&p, "WAL");
    let _h = Holder::start(
        r#"
import sqlite3, sys
c = sqlite3.connect(sys.argv[1], isolation_level=None)
c.execute("INSERT INTO t VALUES(2)")
print("READY", flush=True)
sys.stdin.read(1)
"#,
        &p,
    );
    let vfs = vfs_find(None).unwrap();
    let mut f = open_db(&*vfs, &p);
    f.lock(LockLevel::Shared).unwrap();
    let m = f.shm_map(0, 32768, false).unwrap();
    assert!(!m.readonly);
    let r = m.region.expect("C created region 0");
    assert_eq!(r.len(), 32768);
    // WalIndexHdr.iVersion == WALINDEX_MAX_VERSION, isInit == 1, and the
    // two copies of the header agree.
    assert_eq!(r.load_u32(0, Ordering::SeqCst), 3_007_000);
    let mut h1 = [0u8; 48];
    let mut h2 = [0u8; 48];
    r.read_bytes(0, &mut h1);
    r.read_bytes(48, &mut h2);
    assert_eq!(h1[12], 1);
    assert_eq!(h1, h2);
    // A region nobody created is absent unless we extend.
    assert!(f.shm_map(5, 32768, false).unwrap().region.is_none());

    // The WAL write lock (slot 0) keeps C writers out.
    f.shm_lock(0, 1, ShmLockOp::LockExclusive).unwrap();
    assert_eq!(py_run(PROBE_WRITE, &p), "database is locked");
    f.shm_lock(0, 1, ShmLockOp::UnlockExclusive).unwrap();
    assert_eq!(py_run(PROBE_WRITE, &p), "OK");

    // Shared locks of two connections in this process are counted.
    let mut g = open_db(&*vfs, &p);
    g.lock(LockLevel::Shared).unwrap();
    let mg = g.shm_map(0, 32768, false).unwrap().region.unwrap();
    f.shm_lock(3, 1, ShmLockOp::LockShared).unwrap();
    g.shm_lock(3, 1, ShmLockOp::LockShared).unwrap();
    f.shm_lock(3, 1, ShmLockOp::UnlockShared).unwrap();
    assert_eq!(
        f.shm_lock(3, 1, ShmLockOp::LockExclusive),
        Err(ErrorCode::BUSY)
    );
    g.shm_lock(3, 1, ShmLockOp::UnlockShared).unwrap();
    f.shm_lock(3, 1, ShmLockOp::LockExclusive).unwrap();
    f.shm_lock(3, 1, ShmLockOp::UnlockExclusive).unwrap();
    // Both connections see the same memory.
    assert_eq!(mg.load_u32(0, Ordering::SeqCst), 3_007_000);

    // C is still connected, so this is shared: a close would refuse to
    // take EXCLUSIVE (unixIsSharingShmNode) ...
    let mut ext = FileControl::ExternalReader(true);
    f.file_control(&mut ext).unwrap();
    g.shm_unmap(false).unwrap();
    f.shm_unmap(false).unwrap();
    drop((f, g));
    assert!(d.join("s.db-shm").exists());
    drop(_h);
    std::fs::remove_dir_all(d).unwrap();
}

/// We create the WAL index; C, opened afterwards, must accept it as live
/// (it sees our dead-man-switch lock and does not reset the file).
#[test]
fn c_joins_our_shared_memory() {
    if !python_with_sqlite() {
        return;
    }
    let d = tmpdir("shm2");
    let p = d.join("j.db");
    make_table(&p, "WAL");
    let vfs = vfs_find(None).unwrap();
    let mut f = open_db(&*vfs, &p);
    f.lock(LockLevel::Shared).unwrap();
    let r = f.shm_map(0, 32768, true).unwrap().region.unwrap();
    // We are first: the file was truncated (to 3 bytes) and then extended.
    assert_eq!(std::fs::metadata(d.join("j.db-shm")).unwrap().len(), 32768);
    // C opens, runs a query (recovering the index into our memory), and
    // must not have truncated the file under us.
    assert_eq!(py_run(PROBE_READ, &p), "OK");
    assert_eq!(std::fs::metadata(d.join("j.db-shm")).unwrap().len(), 32768);
    assert_eq!(
        r.load_u32(0, Ordering::SeqCst),
        3_007_000,
        "C wrote the header into shared memory"
    );
    f.shm_unmap(true).unwrap();
    f.unlock(LockLevel::None).unwrap();
    drop(f);
    // The last connection asked for deletion.
    assert!(!d.join("j.db-shm").exists());
    std::fs::remove_dir_all(d).unwrap();
}

/// `unix-excl` keeps the WAL index on the heap: no `-shm` file.
#[test]
fn unix_excl_shared_memory_on_heap() {
    let d = tmpdir("excl-shm");
    let p = d.join("e.db");
    std::fs::write(&p, b"").unwrap();
    let vfs = vfs_find(Some("unix-excl")).unwrap();
    let mut f = open_db(&*vfs, &p);
    f.lock(LockLevel::Shared).unwrap();
    let r = f.shm_map(1, 32768, true).unwrap().region.unwrap();
    r.store_u32(100, 42, Ordering::SeqCst);
    let mut g = open_db(&*vfs, &p);
    let r2 = g.shm_map(1, 32768, false).unwrap().region.unwrap();
    assert_eq!(r2.load_u32(100, Ordering::SeqCst), 42);
    assert!(!d.join("e.db-shm").exists());
    g.shm_unmap(false).unwrap();
    f.shm_unmap(false).unwrap();
    drop((f, g));
    std::fs::remove_dir_all(d).unwrap();
}

/// A database written through the VFS byte by byte is readable by C.
#[test]
fn c_reads_file_copied_through_vfs() {
    if !python_with_sqlite() {
        return;
    }
    let d = tmpdir("copy");
    let src = d.join("src.db");
    make_table(&src, "DELETE");
    let bytes = std::fs::read(&src).unwrap();
    let vfs = vfs_find(None).unwrap();
    let dst = d.join("dst.db");
    let mut f = open_db(&*vfs, &dst);
    f.lock(LockLevel::Shared).unwrap();
    f.lock(LockLevel::Exclusive).unwrap();
    for (i, chunk) in bytes.chunks(4096).enumerate() {
        f.write(chunk, (i * 4096) as i64).unwrap();
    }
    f.sync(sqlite3::os::SyncFlags::FULL).unwrap();
    f.unlock(LockLevel::None).unwrap();
    drop(f);
    assert_eq!(py_run(PROBE_READ, &dst), "OK");
    std::fs::remove_dir_all(d).unwrap();
}

/// A leftover `-shm` file from a crashed process must be reset by the
/// first connection (truncated to 3 bytes), never trusted.
#[test]
fn stale_shared_memory_is_reset() {
    let d = tmpdir("stale");
    let p = d.join("st.db");
    std::fs::write(&p, b"").unwrap();
    let shm = d.join("st.db-shm");
    std::fs::write(&shm, vec![0xAB; 65536]).unwrap();
    let vfs = vfs_find(None).unwrap();
    let mut f = open_db(&*vfs, &p);
    f.lock(LockLevel::Shared).unwrap();
    assert!(f.shm_map(0, 32768, false).unwrap().region.is_none());
    assert_eq!(std::fs::metadata(&shm).unwrap().len(), 3);
    let r = f.shm_map(0, 32768, true).unwrap().region.unwrap();
    // C truncates to 3 bytes, not 0, so those survive; the rest is new.
    let mut b = [0u8; 8];
    r.read_bytes(0, &mut b);
    assert_eq!(b, [0xAB, 0xAB, 0xAB, 0, 0, 0, 0, 0]);
    f.shm_unmap(true).unwrap();
    drop(f);
    std::fs::remove_dir_all(d).unwrap();
}
