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
