//! The Windows VFS against the real Win32 API (Windows only).
//!
//! The VFS logic is tested on every platform against a simulated Win32
//! file system (`os::win` unit tests); these tests check the real calls in
//! `sqlite3-os-sys` underneath it: files, locks, deletion, temporary
//! files, the WAL index (file mappings) and local time.
#![cfg(windows)]

use std::path::PathBuf;

use sqlite3::connection::Connection;
use sqlite3::error::ErrorCode;
use sqlite3::os::{AccessCheck, FileName, LockLevel, OpenFlags, SyncFlags, vfs_find};

fn scratch(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("sqlite-rs-win-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn utf8(p: &std::path::Path) -> String {
    p.to_str().expect("UTF-8 temp path").to_owned()
}

fn query(db: &mut Connection, sql: &str) -> Vec<String> {
    let t = db.get_table(sql.as_bytes()).expect("query");
    t.values[t.n_column..]
        .iter()
        .map(|v| String::from_utf8_lossy(v.as_deref().unwrap_or(b"NULL")).into_owned())
        .collect()
}

fn exec(db: &mut Connection, sql: &str) -> Result<(), ErrorCode> {
    db.exec(sql.as_bytes(), None).map_err(|(e, _)| e)
}

const RWC: OpenFlags = OpenFlags(OpenFlags::READWRITE.0 | OpenFlags::CREATE.0);

#[test]
fn builtin_vfses() {
    for n in [
        "win32",
        "win32-longpath",
        "win32-none",
        "win32-longpath-none",
    ] {
        assert!(vfs_find(Some(n)).is_some(), "{n}");
    }
    assert_eq!(vfs_find(None).unwrap().name(), "win32");
}

#[test]
fn files_and_locks() {
    let d = scratch("files");
    let path = utf8(&d.join("a.db"));
    let vfs = vfs_find(None).unwrap();
    let flags = RWC | OpenFlags::MAIN_DB;
    let name = FileName::new(path.as_bytes());
    let (mut a, _) = vfs.open(Some(&name), flags).unwrap();
    let (mut b, _) = vfs.open(Some(&name), flags).unwrap();
    a.write(b"0123456789", 0).unwrap();
    a.sync(SyncFlags::NORMAL).unwrap();
    let mut buf = [0u8; 4];
    b.read(&mut buf, 3).unwrap();
    assert_eq!(&buf, b"3456");
    assert_eq!(b.read(&mut buf, 8), Err(ErrorCode::IOERR_SHORT_READ));
    assert_eq!(&buf, b"89\0\0");
    assert_eq!(b.file_size().unwrap(), 10);

    a.lock(LockLevel::Shared).unwrap();
    b.lock(LockLevel::Shared).unwrap();
    a.lock(LockLevel::Reserved).unwrap();
    assert!(b.check_reserved_lock().unwrap());
    assert_eq!(b.lock(LockLevel::Reserved), Err(ErrorCode::BUSY));
    assert_eq!(a.lock(LockLevel::Exclusive), Err(ErrorCode::BUSY));
    b.unlock(LockLevel::None).unwrap();
    a.lock(LockLevel::Exclusive).unwrap();
    assert_eq!(b.lock(LockLevel::Shared), Err(ErrorCode::BUSY));
    a.unlock(LockLevel::None).unwrap();
    b.lock(LockLevel::Shared).unwrap();
    b.unlock(LockLevel::None).unwrap();

    a.truncate(4).unwrap();
    assert_eq!(b.file_size().unwrap(), 4);
    drop(a);
    drop(b);
    assert!(vfs.access(path.as_bytes(), AccessCheck::Exists).unwrap());
    vfs.delete(path.as_bytes(), false).unwrap();
    assert!(!d.join("a.db").exists());
    assert_eq!(
        vfs.delete(path.as_bytes(), false),
        Err(ErrorCode::IOERR_DELETE_NOENT)
    );
    let full = vfs.full_pathname(b"rel.db").unwrap().0;
    assert!(
        full.ends_with(b"\\rel.db"),
        "{}",
        String::from_utf8_lossy(&full)
    );
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn temp_file_deleted_on_close() {
    let vfs = vfs_find(None).unwrap();
    let flags = RWC | OpenFlags::EXCLUSIVE | OpenFlags::DELETEONCLOSE | OpenFlags::TEMP_JOURNAL;
    let (mut f, _) = vfs.open(None, flags).unwrap();
    f.write(&[7u8; 5000], 0).unwrap();
    let mut b = [0u8; 10];
    f.read(&mut b, 4990).unwrap();
    assert_eq!(b, [7u8; 10]);
}

#[test]
fn sql_journal_and_wal() {
    let d = scratch("sql");
    let path = utf8(&d.join("t.db"));
    let mut db = Connection::open(&path, RWC).unwrap();
    exec(&mut db, "CREATE TABLE t(a INTEGER PRIMARY KEY, b); BEGIN;").unwrap();
    for i in 0..300 {
        exec(
            &mut db,
            &format!("INSERT INTO t VALUES({i}, randomblob(300))"),
        )
        .unwrap();
    }
    exec(&mut db, "COMMIT; BEGIN; DELETE FROM t; ROLLBACK;").unwrap();
    assert_eq!(query(&mut db, "SELECT count(*) FROM t"), ["300"]);

    assert_eq!(query(&mut db, "PRAGMA journal_mode=WAL"), ["wal"]);
    exec(&mut db, "INSERT INTO t VALUES(1000, 'w')").unwrap();
    let mut db2 = Connection::open(&path, RWC).unwrap();
    exec(&mut db2, "BEGIN; SELECT count(*) FROM t;").unwrap();
    exec(&mut db, "INSERT INTO t VALUES(1001, 'w')").unwrap();
    assert_eq!(query(&mut db2, "SELECT count(*) FROM t"), ["301"]);
    exec(&mut db2, "COMMIT").unwrap();
    assert_eq!(query(&mut db2, "SELECT count(*) FROM t"), ["302"]);
    assert_eq!(query(&mut db2, "PRAGMA integrity_check"), ["ok"]);
    assert_eq!(db2.close(), ErrorCode::OK);
    assert_eq!(db.close(), ErrorCode::OK);
    assert!(!d.join("t.db-wal").exists());
    assert!(!d.join("t.db-shm").exists());
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn localtime_works() {
    let mut db = Connection::open(":memory:", RWC).unwrap();
    let r = query(
        &mut db,
        "SELECT datetime('2024-06-01 12:00:00','localtime') IS NOT NULL",
    );
    assert_eq!(r, ["1"]);
}

#[test]
fn sql_memory_mapped() {
    let d = scratch("mmap");
    let path = utf8(&d.join("m.db"));
    let mut db = Connection::open(&path, RWC).unwrap();
    let mut db2 = Connection::open(&path, RWC).unwrap();
    for c in [&mut db, &mut db2] {
        exec(c, "PRAGMA mmap_size=268435456").unwrap();
    }
    assert_eq!(query(&mut db, "PRAGMA mmap_size"), ["268435456"]);
    exec(
        &mut db,
        "CREATE TABLE t(a INTEGER PRIMARY KEY, b);
         WITH s(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM s WHERE i<2000)
         INSERT INTO t SELECT i, printf('%.*c', 300 + i % 200, 'x') FROM s;",
    )
    .unwrap();
    assert_eq!(query(&mut db2, "SELECT count(*) FROM t"), ["2000"]);
    exec(&mut db2, "DELETE FROM t WHERE a > 500").unwrap();
    assert_eq!(query(&mut db, "SELECT count(*) FROM t"), ["500"]);
    // VACUUM shrinks the file while the other connection has it mapped.
    exec(&mut db, "VACUUM").unwrap();
    assert_eq!(query(&mut db2, "SELECT count(*) FROM t"), ["500"]);
    assert_eq!(query(&mut db2, "PRAGMA integrity_check"), ["ok"]);
    assert_eq!(query(&mut db, "PRAGMA journal_mode=WAL"), ["wal"]);
    exec(&mut db, "INSERT INTO t VALUES(5000, 'w')").unwrap();
    assert_eq!(query(&mut db2, "SELECT count(*) FROM t"), ["501"]);
    assert_eq!(db2.close(), ErrorCode::OK);
    assert_eq!(db.close(), ErrorCode::OK);
    std::fs::remove_dir_all(d).unwrap();
}
