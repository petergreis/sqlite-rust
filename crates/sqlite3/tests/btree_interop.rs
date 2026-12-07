//! The b-tree read path against files that C SQLite (through Python's
//! `sqlite3` module) changes between our read transactions.

#![cfg(unix)]

use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use sqlite3::btree::{cursor_state, Btree, DbConfig};
use sqlite3::error::ErrorCode;
use sqlite3::os::{vfs_find, FileName, OpenFlags};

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
    let d = std::env::temp_dir().join(format!("sqlite-rs-bti-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d.canonicalize().unwrap()
}

fn py(script: &str, db: &Path) {
    let out = Command::new("python3")
        .args(["-c", script, db.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "python failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn open(path: &Path) -> Btree {
    Btree::open(
        vfs_find(None).unwrap(),
        Some(&FileName::new(path.as_os_str().as_bytes())),
        DbConfig::default(),
        0,
        OpenFlags::READWRITE | OpenFlags::MAIN_DB,
    )
    .unwrap()
}

/// A saved cursor whose row another connection deletes: restoring lands
/// next to it (`CURSOR_SKIPNEXT`), and Next/Previous continue from the
/// gap as they would from the deleted row.
fn skipnext_case(journal_mode: &str) {
    if !python_ok() {
        return;
    }
    let dir = tmpdir(journal_mode);
    let db = dir.join("t.db");
    py(
        &format!(
            "import sqlite3,sys\n\
             c=sqlite3.connect(sys.argv[1])\n\
             c.execute('PRAGMA page_size=1024')\n\
             c.execute('PRAGMA journal_mode={journal_mode}')\n\
             c.execute('CREATE TABLE t(a INTEGER PRIMARY KEY, b)')\n\
             c.executemany('INSERT INTO t VALUES(?,?)', [(i, 'x'*(i%40)) for i in range(1,301)])\n\
             c.commit()\n"
        ),
        &db,
    );
    let mut bt = open(&db);
    for (target, step_next, want) in [
        (150i64, true, 151i64),
        (151, false, 149),
        (1, true, 2),
        (300, false, 299),
    ] {
        bt.begin_trans(0).unwrap();
        let c = bt.cursor(2, 0, None).unwrap();
        assert_eq!(bt.table_moveto(c, target, false).unwrap(), 0);
        bt.save_cursor_position(c).unwrap();
        assert_eq!(bt.cursor_state(c), cursor_state::REQUIRESEEK);
        bt.commit_phase_two(false).unwrap();

        py(
            &format!(
                "import sqlite3,sys\n\
                 c=sqlite3.connect(sys.argv[1])\n\
                 c.execute('DELETE FROM t WHERE a={target}')\n\
                 c.commit()\n"
            ),
            &db,
        );

        bt.begin_trans(0).unwrap();
        assert!(bt.cursor_restore(c).unwrap(), "the row is gone");
        assert_eq!(bt.cursor_state(c), cursor_state::SKIPNEXT);
        let r = if step_next {
            bt.next(c)
        } else {
            bt.previous(c)
        };
        match r {
            Ok(()) => assert_eq!(bt.integer_key(c), want),
            Err(e) => panic!("{e:?}"),
        }
        bt.close_cursor(c);
        bt.commit_phase_two(false).unwrap();
    }
    // Rows 1 and 300 are gone; stepping off the end still reports DONE.
    bt.begin_trans(0).unwrap();
    let c = bt.cursor(2, 0, None).unwrap();
    assert!(!bt.last(c).unwrap());
    assert_eq!(bt.integer_key(c), 299);
    assert_eq!(bt.next(c), Err(ErrorCode::DONE));
    assert_eq!(bt.count(c).unwrap(), 296);
    bt.close_cursor(c);
    bt.commit_phase_two(false).unwrap();
    bt.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn restore_after_delete_rollback_journal() {
    skipnext_case("delete");
}

#[test]
fn restore_after_delete_wal() {
    skipnext_case("wal");
}

/// The page cache survives between read transactions only while the file
/// is unchanged; a change made by C is seen by the next transaction.
#[test]
fn sees_changes_between_transactions() {
    if !python_ok() {
        return;
    }
    let dir = tmpdir("chg");
    let db = dir.join("t.db");
    py(
        "import sqlite3,sys\n\
         c=sqlite3.connect(sys.argv[1])\n\
         c.execute('CREATE TABLE t(a INTEGER PRIMARY KEY, b)')\n\
         c.executemany('INSERT INTO t VALUES(?,?)', [(i, 'y'*100) for i in range(1,501)])\n\
         c.commit()\n",
        &db,
    );
    let mut bt = open(&db);
    let v1 = bt.begin_trans(0).unwrap();
    let c = bt.cursor(2, 0, None).unwrap();
    assert_eq!(bt.count(c).unwrap(), 500);
    bt.close_cursor(c);
    bt.commit_phase_two(false).unwrap();
    py(
        "import sqlite3,sys\n\
         c=sqlite3.connect(sys.argv[1])\n\
         c.execute('INSERT INTO t SELECT a+1000, b FROM t')\n\
         c.execute('CREATE TABLE u(x)')\n\
         c.commit()\n",
        &db,
    );
    let v2 = bt.begin_trans(0).unwrap();
    assert_eq!(v2, v1 + 1, "schema cookie");
    let c = bt.cursor(2, 0, None).unwrap();
    assert_eq!(bt.count(c).unwrap(), 1000);
    assert!(!bt.last(c).unwrap());
    assert_eq!(bt.integer_key(c), 1500);
    bt.close_cursor(c);
    bt.commit_phase_two(false).unwrap();
    bt.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// Rust writes, C checks
// ---------------------------------------------------------------------------

mod btree_common;

use btree_common::gen_bytes;
use sqlite3::btree::{meta, BtreePayload};
use sqlite3::util::varint::put_varint;
use std::sync::Arc;

/// A record value for [`record`].
enum V<'a> {
    Null,
    Int(i64),
    Text(&'a str),
    Blob(&'a [u8]),
}

/// The record format (`sqlite3VdbeSerialPut` and friends) for test rows.
fn record(vals: &[V<'_>]) -> Vec<u8> {
    let mut types = Vec::new();
    let mut body = Vec::new();
    let mut t = [0u8; 9];
    for v in vals {
        let st: u64 = match v {
            V::Null => 0,
            V::Int(0) => 8,
            V::Int(1) => 9,
            V::Int(i) => {
                body.extend_from_slice(&i.to_be_bytes());
                6
            }
            V::Text(s) => {
                body.extend_from_slice(s.as_bytes());
                13 + 2 * s.len() as u64
            }
            V::Blob(b) => {
                body.extend_from_slice(b);
                12 + 2 * b.len() as u64
            }
        };
        let n = put_varint(&mut t, st);
        types.extend_from_slice(&t[..n]);
    }
    // Header size includes itself (one byte for these small headers).
    let mut out = vec![(types.len() + 1) as u8];
    out.extend_from_slice(&types);
    out.extend_from_slice(&body);
    out
}

fn python_out(script: &str, db: &Path) -> String {
    let out = Command::new("python3")
        .args(["-c", script, db.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "python failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn word(i: u32) -> String {
    let b = gen_bytes(i, 3 + (i % 20) as usize);
    b.iter().map(|x| (b'a' + x % 26) as char).collect()
}

/// Build `t(a INTEGER PRIMARY KEY, b TEXT, c BLOB)` with index `ti(b)`
/// through the b-tree alone, with inserts, overwrites and deletes, and
/// return the rowids that remain.
fn build_sql_db(path: &Path, page_size: i32, auto_vacuum: u8) -> Vec<i64> {
    let mut bt = Btree::open(
        vfs_find(None).unwrap(),
        Some(&FileName::new(path.as_os_str().as_bytes())),
        DbConfig::default(),
        0,
        OpenFlags::READWRITE | OpenFlags::CREATE | OpenFlags::MAIN_DB,
    )
    .unwrap();
    bt.set_page_size(page_size, 0, false).unwrap();
    bt.set_auto_vacuum(auto_vacuum).unwrap();
    bt.begin_trans(1).unwrap();
    let t_root = bt.create_table(sqlite3::btree::INTKEY).unwrap();
    let i_root = bt.create_table(sqlite3::btree::BLOBKEY).unwrap();
    let schema = bt.cursor(1, sqlite3::btree::WRCSR, None).unwrap();
    for (rowid, rec) in [
        (
            1,
            record(&[
                V::Text("table"),
                V::Text("t"),
                V::Text("t"),
                V::Int(i64::from(t_root)),
                V::Text("CREATE TABLE t(a INTEGER PRIMARY KEY, b TEXT, c BLOB)"),
            ]),
        ),
        (
            2,
            record(&[
                V::Text("index"),
                V::Text("ti"),
                V::Text("t"),
                V::Int(i64::from(i_root)),
                V::Text("CREATE INDEX ti ON t(b)"),
            ]),
        ),
    ] {
        let x = BtreePayload {
            key: None,
            n_key: rowid,
            data: &rec,
            n_zero: 0,
        };
        bt.insert(schema, &x, 0, 0, None).unwrap();
    }
    bt.close_cursor(schema);
    bt.update_meta(meta::SCHEMA_VERSION, 1).unwrap();
    bt.update_meta(meta::FILE_FORMAT, 4).unwrap();
    bt.update_meta(meta::TEXT_ENCODING, 1).unwrap();
    bt.commit().unwrap();

    let ki: Arc<dyn sqlite3::btree::KeyInfo> = Arc::new(btree_common::TestKeyInfo);
    let mut rows: std::collections::BTreeMap<i64, String> = Default::default();
    let mut n = 0u32;
    for round in 0..6 {
        bt.begin_trans(1).unwrap();
        let tc = bt.cursor(t_root, sqlite3::btree::WRCSR, None).unwrap();
        let ic = bt
            .cursor(i_root, sqlite3::btree::WRCSR, Some(ki.clone()))
            .unwrap();
        // Insert (and overwrite) rows in a scattered order.
        for _ in 0..400 {
            n += 1;
            let rowid = i64::from((n * 7919) % 3001);
            if let Some(old) = rows.get(&rowid) {
                // Remove the old index entry first, as SQL would.
                let key = record(&[V::Text(old), V::Int(rowid)]);
                let mut k = ki.unpack(&key).unwrap();
                assert_eq!(bt.index_moveto(ic, k.as_mut()).unwrap(), 0);
                bt.delete(ic, 0).unwrap();
            }
            let b = word(n);
            let blob = gen_bytes(
                n,
                if n % 13 == 0 {
                    3000 + (n as usize % 5000)
                } else {
                    n as usize % 200
                },
            );
            let rec = record(&[V::Null, V::Text(&b), V::Blob(&blob)]);
            let x = BtreePayload {
                key: None,
                n_key: rowid,
                data: &rec,
                n_zero: 0,
            };
            bt.insert(tc, &x, 0, 0, None).unwrap();
            let key = record(&[V::Text(&b), V::Int(rowid)]);
            let x = BtreePayload {
                key: Some(&key),
                n_key: key.len() as i64,
                data: &[],
                n_zero: 0,
            };
            bt.insert(ic, &x, 0, 0, None).unwrap();
            rows.insert(rowid, b);
        }
        // Delete every third row of some rounds.
        if round % 2 == 1 {
            let victims: Vec<i64> = rows
                .keys()
                .copied()
                .filter(|r| r % 3 == round % 3)
                .collect();
            for rowid in victims {
                let b = rows.remove(&rowid).unwrap();
                assert_eq!(bt.table_moveto(tc, rowid, false).unwrap(), 0);
                bt.delete(tc, 0).unwrap();
                let key = record(&[V::Text(&b), V::Int(rowid)]);
                let mut k = ki.unpack(&key).unwrap();
                assert_eq!(bt.index_moveto(ic, k.as_mut()).unwrap(), 0);
                bt.delete(ic, 0).unwrap();
            }
        }
        bt.close_cursor(tc);
        bt.close_cursor(ic);
        bt.commit().unwrap();
    }
    bt.close().unwrap();
    rows.keys().copied().collect()
}

fn rust_written_db_passes_c_checks(page_size: i32, auto_vacuum: u8, tag: &str) {
    if !python_ok() {
        return;
    }
    let dir = tmpdir(tag);
    let db = dir.join("r.db");
    let rowids = build_sql_db(&db, page_size, auto_vacuum);
    let out = python_out(
        "import sqlite3,sys\n\
         c=sqlite3.connect(sys.argv[1])\n\
         print(c.execute('PRAGMA integrity_check').fetchall())\n\
         print(c.execute('PRAGMA page_size').fetchone()[0], c.execute('PRAGMA auto_vacuum').fetchone()[0])\n\
         print(c.execute('SELECT count(*) FROM t').fetchone()[0])\n\
         print(c.execute('SELECT group_concat(a) FROM (SELECT a FROM t ORDER BY a)').fetchone()[0])\n\
         print(c.execute(\"SELECT count(*) FROM t INDEXED BY ti WHERE b>='m'\").fetchone()[0], \
               c.execute(\"SELECT count(*) FROM t NOT INDEXED WHERE b>='m'\").fetchone()[0])\n",
        &db,
    );
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines[0], "[('ok',)]", "integrity_check");
    assert_eq!(lines[1], format!("{page_size} {auto_vacuum}"));
    assert_eq!(lines[2], rowids.len().to_string());
    let want: Vec<String> = rowids.iter().map(i64::to_string).collect();
    assert_eq!(lines[3], want.join(","));
    let mut it = lines[4].split(' ');
    assert_eq!(it.next(), it.next(), "index and table agree");

    // C changes the file with SQL; Rust reads the result.
    python_out(
        "import sqlite3,sys\n\
         c=sqlite3.connect(sys.argv[1])\n\
         c.execute('DELETE FROM t WHERE a%2=0')\n\
         c.execute(\"INSERT INTO t(b,c) SELECT b||'x', zeroblob(2000) FROM t\")\n\
         c.commit()\n\
         if c.execute('PRAGMA auto_vacuum').fetchone()[0]==2: c.execute('PRAGMA incremental_vacuum')\n\
         c.commit()\n",
        &db,
    );
    let got = python_out(
        "import sqlite3,sys\nc=sqlite3.connect(sys.argv[1])\n\
         print(c.execute('SELECT count(*) FROM t').fetchone()[0], \
               c.execute(\"SELECT rootpage FROM sqlite_schema WHERE name='t'\").fetchone()[0])\n",
        &db,
    );
    let mut it = got.split_whitespace().map(|x| x.parse::<i64>().unwrap());
    let (expect, root) = (it.next().unwrap(), it.next().unwrap() as u32);
    let mut bt = open(&db);
    bt.begin_trans(0).unwrap();
    let c = bt.cursor(root, 0, None).unwrap();
    assert_eq!(bt.count(c).unwrap(), expect);
    bt.close_cursor(c);
    bt.commit_phase_two(false).unwrap();
    bt.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn rust_written_db_passes_integrity_check() {
    rust_written_db_passes_c_checks(4096, 0, "w4096");
}

#[test]
fn rust_written_db_passes_integrity_check_small_pages_auto_vacuum() {
    rust_written_db_passes_c_checks(512, 1, "w512av");
}

#[test]
fn rust_written_db_passes_integrity_check_incremental_vacuum() {
    rust_written_db_passes_c_checks(1024, 2, "w1024iv");
}
