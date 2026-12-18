//! A transaction over several database files gets a super-journal named
//! after the main database (`vdbeCommit`), except when the main database
//! is in memory: then each file commits on its own, as in C.  (The port
//! used to name a super-journal ":memory:-mj...", an invalid file name on
//! Windows.)

use std::sync::{Arc, Mutex};

use sqlite3::connection::Connection;
use sqlite3::error::Result;
use sqlite3::os::{AccessCheck, FileName, OpenFlags, Vfs, VfsFile, vfs_find, vfs_register};

/// The default VFS, noting every name opened or checked.
struct Recorder {
    inner: Arc<dyn Vfs>,
    names: Mutex<Vec<String>>,
}

impl Recorder {
    fn note(&self, n: &[u8]) {
        self.names
            .lock()
            .unwrap()
            .push(String::from_utf8_lossy(n).into_owned());
    }
}

impl Vfs for Recorder {
    fn name(&self) -> &str {
        "recorder"
    }
    fn max_pathname(&self) -> usize {
        self.inner.max_pathname()
    }
    fn open(
        &self,
        name: Option<&FileName>,
        flags: OpenFlags,
    ) -> Result<(Box<dyn VfsFile>, OpenFlags)> {
        if let Some(n) = name {
            self.note(&n.path);
        }
        self.inner.open(name, flags)
    }
    fn delete(&self, path: &[u8], dir_sync: bool) -> Result<()> {
        self.inner.delete(path, dir_sync)
    }
    fn access(&self, path: &[u8], check: AccessCheck) -> Result<bool> {
        self.note(path);
        self.inner.access(path, check)
    }
    fn full_pathname(&self, path: &[u8]) -> Result<(Vec<u8>, bool)> {
        self.inner.full_pathname(path)
    }
    fn randomness(&self, buf: &mut [u8]) -> usize {
        self.inner.randomness(buf)
    }
    fn sleep(&self, micros: i32) -> i32 {
        self.inner.sleep(micros)
    }
    fn current_time_i64(&self) -> Result<i64> {
        self.inner.current_time_i64()
    }
}

fn exec(db: &mut Connection, sql: &str) {
    db.exec(sql.as_bytes(), None)
        .map_err(|(e, m)| (e, String::from_utf8_lossy(&m).into_owned()))
        .unwrap();
}

#[test]
fn in_memory_main_has_no_super_journal() {
    let dir = std::env::temp_dir().join(format!("super-journal-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let a = dir.join("a.db").to_string_lossy().into_owned();
    let b = dir.join("b.db").to_string_lossy().into_owned();
    let rec = Arc::new(Recorder {
        inner: vfs_find(None).unwrap(),
        names: Mutex::new(Vec::new()),
    });
    vfs_register(Arc::clone(&rec) as Arc<dyn Vfs>, false);
    let flags = OpenFlags::READWRITE | OpenFlags::CREATE;
    let mut db = Connection::open_v2(":memory:", flags, Some("recorder")).unwrap();
    exec(&mut db, &format!("ATTACH '{a}' AS a; ATTACH '{b}' AS b;"));
    exec(
        &mut db,
        "CREATE TABLE a.t(x); CREATE TABLE b.t(x);
         BEGIN; INSERT INTO a.t VALUES(1); INSERT INTO b.t VALUES(2); COMMIT;",
    );
    let t = db
        .get_table(b"SELECT (SELECT x FROM a.t) + (SELECT x FROM b.t)")
        .unwrap();
    assert_eq!(t.values[1].as_deref(), Some(&b"3"[..]));
    db.close();
    let seen = rec.names.lock().unwrap().clone();
    assert!(!seen.iter().any(|n| n.contains("-mj")), "{seen:?}");
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(names, ["a.db", "b.db"]);
    std::fs::remove_dir_all(&dir).unwrap();
}
