//! Index keys built by C, searched by Rust.
//!
//! Python's `sqlite3` module (the C library) builds a table with an index
//! on `(a COLLATE NOCASE, b DESC)` in a UTF-8 and a UTF-16 database.  The
//! Rust b-tree then scans the index, which must come out in the order
//! Python computes independently, and seeks it with [`UnpackedRecord`]
//! keys the way `OP_SeekGE` and `OP_SeekGT` do: every seek must land on
//! the entry Python predicts.

use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;

use sqlite3::btree::{Btree, DbConfig};
use sqlite3::os::{vfs_find, FileName, OpenFlags};
use sqlite3::utf::Encoding;
use sqlite3::vdbe::mem::{CollSeq, Mem};
use sqlite3::vdbe::record::{KeyInfo, SharedKeyInfo, UnpackedRecord, KEYINFO_ORDER_DESC};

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
    let d = std::env::temp_dir().join(format!("sqlite-rs-vix-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d.canonicalize().unwrap()
}

/// Builds the database and prints the index root, the entries in index
/// order (`e a b rowid`, `a` as hex or `N` for NULL) and the probes with
/// the rowid each seek should land on (`p a b ge gt`, -1 for none).
const SCRIPT: &str = r#"
import sqlite3, sys, random
path, enc = sys.argv[1], sys.argv[2]
random.seed(7)
db = sqlite3.connect(path)
db.execute("PRAGMA encoding='%s'" % enc)
db.execute("PRAGMA page_size=1024")
db.execute("CREATE TABLE t(a TEXT, b INT, c)")
db.execute("CREATE INDEX i ON t(a COLLATE NOCASE, b DESC)")
def word():
    if random.random() < 0.05: return None
    return ''.join(random.choice('abAB') for _ in range(random.randint(1, 4))) + random.choice(['', '', 'x' * 30])
rows = []
for r in range(1, 3001):
    a, b = word(), random.randint(-3, 3)
    rows.append((r, a, b))
    db.execute("INSERT INTO t(rowid, a, b, c) VALUES(?,?,?,?)", (r, a, b, 'pad' * random.randint(0, 20)))
db.commit()
root = db.execute("SELECT rootpage FROM sqlite_master WHERE name='i'").fetchone()[0]
print("root", root)
def k(a, b): return (0, '', -b) if a is None else (1, a.lower(), -b)
def h(a): return 'N' if a is None else a.encode().hex()
order = sorted(rows, key=lambda x: (k(x[1], x[2]), x[0]))
for r, a, b in order: print("e", h(a), b, r)
for _ in range(1500):
    a, b = word(), random.randint(-4, 4)
    pk = k(a, b)
    ge = next((x[0] for x in order if k(x[1], x[2]) >= pk), -1)
    gt = next((x[0] for x in order if k(x[1], x[2]) > pk), -1)
    print("p", h(a), b, ge, gt)
"#;

fn text_mem(hex: &str, enc: Encoding) -> Mem {
    if hex == "N" {
        return Mem::null();
    }
    let z: Vec<u8> = (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect();
    let mut m = Mem::from_text(&z, Encoding::Utf8);
    m.change_encoding(enc);
    m
}

fn rowid_of(bt: &mut Btree, c: sqlite3::btree::CursorId, ki: &Arc<KeyInfo>) -> i64 {
    if bt.eof(c) {
        return -1;
    }
    let n = bt.payload_size(c);
    let mut buf = vec![0u8; n as usize];
    bt.payload(c, 0, &mut buf).unwrap();
    let r = UnpackedRecord::from_record(ki.clone(), &buf);
    r.mem[2].i
}

/// `sqlite3BtreeNext`, where `SQLITE_DONE` means the end of the index.
fn advance(bt: &mut Btree, c: sqlite3::btree::CursorId) {
    match bt.next(c) {
        Ok(()) | Err(sqlite3::error::ErrorCode::DONE) => {}
        Err(e) => panic!("{e:?}"),
    }
}

fn case(enc_name: &str, enc: Encoding) {
    if !python_ok() {
        return;
    }
    let dir = tmpdir(enc_name);
    let db = dir.join("t.db");
    let out = Command::new("python3")
        .args(["-c", SCRIPT, db.to_str().unwrap(), enc_name])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "python failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8(out.stdout).unwrap();

    let mut ki = KeyInfo::new(enc, 2, 1);
    ki.coll[0] = Some(Arc::new(CollSeq::nocase()));
    ki.sort_flags[1] = KEYINFO_ORDER_DESC;
    let ki = Arc::new(ki);

    let mut bt = Btree::open(
        vfs_find(None).unwrap(),
        Some(&FileName::new(db.as_os_str().as_bytes())),
        DbConfig::default(),
        0,
        OpenFlags::READWRITE | OpenFlags::MAIN_DB,
    )
    .unwrap();
    bt.begin_trans(0).unwrap();
    let mut lines = text.lines();
    let root: u32 = lines
        .next()
        .unwrap()
        .strip_prefix("root ")
        .unwrap()
        .parse()
        .unwrap();
    let c = bt
        .cursor(root, 0, Some(Arc::new(SharedKeyInfo(ki.clone()))))
        .unwrap();

    // The scan, in index order.
    let mut empty = bt.first(c).unwrap();
    let (mut n_entries, mut n_probes) = (0, 0);
    for l in lines {
        let f: Vec<&str> = l.split(' ').collect();
        match f[0] {
            "e" => {
                assert!(!empty, "index ended early");
                let want: i64 = f[3].parse().unwrap();
                assert_eq!(rowid_of(&mut bt, c, &ki), want, "entry {n_entries}");
                advance(&mut bt, c);
                empty = bt.eof(c);
                n_entries += 1;
            }
            "p" => {
                assert!(
                    n_probes > 0 || bt.eof(c),
                    "index has more entries than expected"
                );
                for (dflt, want) in [(1i8, f[3]), (-1, f[4])] {
                    // OP_SeekGE (equal entries sort after the key) and
                    // OP_SeekGT (equal entries sort before it).
                    let mut key = UnpackedRecord::new(ki.clone());
                    key.mem[0] = text_mem(f[1], enc);
                    key.mem[1] = Mem::from_int(f[2].parse().unwrap());
                    key.n_field = 2;
                    key.default_rc = dflt;
                    let res = bt.index_moveto(c, &mut key).unwrap();
                    if res < 0 && !bt.eof(c) {
                        advance(&mut bt, c);
                    }
                    let want: i64 = want.parse().unwrap();
                    assert_eq!(
                        rowid_of(&mut bt, c, &ki),
                        want,
                        "probe {l} default_rc {dflt}"
                    );
                }
                n_probes += 1;
            }
            x => panic!("{x}"),
        }
    }
    assert_eq!((n_entries, n_probes), (3000, 1500));
    bt.close_cursor(c);
    bt.commit().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn index_seek_utf8() {
    case("UTF-8", Encoding::Utf8);
}

#[test]
fn index_seek_utf16le() {
    case("UTF-16le", Encoding::Utf16le);
}

#[test]
fn index_seek_utf16be() {
    case("UTF-16be", Encoding::Utf16be);
}
