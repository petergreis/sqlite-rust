//! Memory-mapped I/O (`PRAGMA mmap_size`): the Unix VFS's mapping of the
//! database file and the pager's mapped pages.  The same queries give the
//! same results with and without it, as the database grows and shrinks and
//! another connection changes it; the VFS hands out mapped pages only
//! within the limit, and keeps the mapping while any is referenced.
#![cfg(unix)]

use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;

use sqlite3::connection::Connection;
use sqlite3::os::{FileControl, FileName, OpenFlags, vfs_find};

fn tmpdir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("sqlite-rs-mmap-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn query(db: &mut Connection, sql: &str) -> Vec<String> {
    let mut out = Vec::new();
    let r = db.exec(
        sql.as_bytes(),
        Some(&mut |row: &[Option<Vec<u8>>], _n: &[Vec<u8>]| {
            for c in row {
                out.push(
                    c.as_ref()
                        .map_or("NULL".into(), |v| String::from_utf8_lossy(v).into()),
                );
            }
            true
        }),
    );
    if let Err((rc, m)) = r {
        panic!("{sql}: {} {}", rc.0, String::from_utf8_lossy(&m));
    }
    out
}

fn workload(path: &str, mmap: i64) -> Vec<String> {
    let _ = std::fs::remove_file(path);
    let _ = std::fs::remove_file(format!("{path}-wal"));
    let mut db = Connection::open_default(path).unwrap();
    let mut other = Connection::open_default(path).unwrap();
    let mut out = Vec::new();
    for d in [&mut db, &mut other] {
        query(d, &format!("PRAGMA mmap_size={mmap}"));
    }
    out.extend(query(&mut db, "PRAGMA mmap_size"));
    query(
        &mut db,
        "CREATE TABLE t(a INTEGER PRIMARY KEY, b TEXT);
         WITH s(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM s WHERE i<2000)
         INSERT INTO t SELECT i, printf('%.*c', 300 + i % 200, 'x') FROM s;
         CREATE INDEX tb ON t(b);",
    );
    out.extend(query(&mut db, "SELECT count(*), sum(length(b)) FROM t"));
    // Another connection reads, then changes the database.
    out.extend(query(&mut other, "SELECT count(*) FROM t WHERE a % 7 = 0"));
    query(
        &mut other,
        "DELETE FROM t WHERE a > 1500; UPDATE t SET b = 'y' WHERE a < 100",
    );
    out.extend(query(&mut db, "SELECT count(*), sum(length(b)) FROM t"));
    // Grow, shrink.
    query(
        &mut db,
        "WITH s(i) AS (SELECT 3000 UNION ALL SELECT i+1 FROM s WHERE i<5000)
         INSERT INTO t SELECT i, hex(randomblob(100)) FROM s",
    );
    out.extend(query(&mut db, "SELECT count(*) FROM t"));
    query(&mut db, "DELETE FROM t WHERE a > 200; VACUUM");
    out.extend(query(
        &mut other,
        "SELECT count(*), sum(length(b)) FROM t; PRAGMA integrity_check",
    ));
    // WAL mode: pages in the log are read from it, the rest mapped.
    out.extend(query(&mut db, "PRAGMA journal_mode=WAL"));
    query(&mut other, "UPDATE t SET b = 'w' WHERE a % 3 = 0");
    out.extend(query(
        &mut db,
        "SELECT count(*), sum(length(b)) FROM t WHERE b = 'w'",
    ));
    query(&mut db, "PRAGMA wal_checkpoint");
    out.extend(query(
        &mut other,
        "SELECT count(*) FROM t; PRAGMA integrity_check",
    ));
    out
}

#[test]
fn same_results_with_and_without_mapping() {
    let d = tmpdir("results");
    let p = d.join("t.db");
    let p = p.to_str().unwrap();
    let plain = workload(p, 0);
    let mapped = workload(p, 1 << 30);
    assert_eq!(plain[0], "0");
    assert_eq!(mapped[0], "1073741824");
    assert_eq!(plain[1..], mapped[1..]);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn vfs_fetch_follows_the_limit() {
    let d = tmpdir("vfs");
    let p = d.join("v.db");
    std::fs::write(&p, vec![7u8; 8192]).unwrap();
    let vfs = vfs_find(Some("unix")).unwrap();
    let flags = OpenFlags(0x2 | 0x100);
    let (mut f, _) = vfs
        .open(Some(&FileName::new(p.as_os_str().as_bytes())), flags)
        .unwrap();
    // No limit: nothing is mapped.
    assert_eq!(f.fetch(0, 1024).unwrap(), None);
    let mut fc = FileControl::MmapSize(4096);
    f.file_control(&mut fc).unwrap();
    // The mapping covers 4096 bytes: a page fits with 256 bytes to spare
    // only below 3840.
    assert_eq!(f.fetch(0, 1024).unwrap(), Some(vec![7u8; 1024]));
    assert_eq!(f.fetch(3072, 1024).unwrap(), None);
    // While a page is out, the limit does not change.
    let mut fc = FileControl::MmapSize(8192);
    f.file_control(&mut fc).unwrap();
    assert_eq!(fc, FileControl::MmapSize(4096));
    let mut fc = FileControl::MmapSize(-1);
    f.file_control(&mut fc).unwrap();
    assert_eq!(fc, FileControl::MmapSize(4096));
    f.unfetch(0, true).unwrap();
    let mut fc = FileControl::MmapSize(8192);
    f.file_control(&mut fc).unwrap();
    // Writes show through the mapping; reads come from it.
    f.write(&[1, 2, 3], 100).unwrap();
    let mut b = [0u8; 4];
    f.read(&mut b, 99).unwrap();
    assert_eq!(b, [7, 1, 2, 3]);
    let page = f.fetch(1024, 1024).unwrap().unwrap();
    assert_eq!(&page[..4], &[7, 7, 7, 7]);
    f.unfetch(1024, true).unwrap();
    // Truncating shortens the mapping's usable part.
    f.truncate(2048).unwrap();
    assert_eq!(f.fetch(1024, 1024).unwrap(), None);
    drop(f);
    let _ = std::fs::remove_dir_all(&d);
}
