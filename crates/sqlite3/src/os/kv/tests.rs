//! The kvvfs encodings and an in-memory store.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use super::*;

#[test]
fn encode_decode() {
    let data = [0u8, 0, 0, 1, 0xab, 0, 0xff];
    let e = encode(&data);
    assert_eq!(e, b"d01ABbFF");
    let mut out = [9u8; 7];
    assert_eq!(decode(&e, &mut out), Some(7));
    assert_eq!(out, data);
    // A run of 27 zeros: 27 = 1 + 1*26, "bb".
    assert_eq!(encode(&[0u8; 27]), b"bb");
    // Too long for the output, odd hex digits: malformed.
    assert_eq!(decode(b"0102", &mut [0u8; 1]), None);
    assert_eq!(decode(b"010", &mut [0u8; 4]), None);
    assert_eq!(decode(b"z", &mut [0u8; 4]), None);
}

#[test]
fn strtoll_bases() {
    assert_eq!(strtoll(b"12288"), 12288);
    assert_eq!(strtoll(b"  -42x"), -42);
    assert_eq!(strtoll(b"0x1F"), 31);
    assert_eq!(strtoll(b"017"), 15);
    assert_eq!(strtoll(b""), 0);
}

#[test]
fn record_names() {
    assert_eq!(make_key("local", "sz"), "kvvfs-local-sz");
    assert_eq!(
        make_key("session", "1234567890123"),
        "kvvfs-session-1234567890123"
    );
    assert_eq!(
        make_key("session", "12345678901234567890").len(),
        KEY_SIZE - 1
    );
    assert_eq!(
        magic_filename(":localStorage:"),
        Some("file:local?vfs=kvvfs")
    );
    assert_eq!(magic_filename(":memory:"), None);
}

/// A store in memory.
#[derive(Default)]
struct MemStore(Mutex<HashMap<(String, String), Vec<u8>>>);

impl KvStore for MemStore {
    fn read(&self, class: &str, key: &str, max: usize) -> Option<Vec<u8>> {
        let m = self.0.lock().unwrap();
        let mut v = m.get(&(class.to_owned(), key.to_owned()))?.clone();
        v.truncate(max);
        Some(v)
    }
    fn size(&self, class: &str, key: &str) -> Option<usize> {
        self.0
            .lock()
            .unwrap()
            .get(&(class.to_owned(), key.to_owned()))
            .map(Vec::len)
    }
    fn write(&self, class: &str, key: &str, data: &[u8]) -> bool {
        self.0
            .lock()
            .unwrap()
            .insert((class.to_owned(), key.to_owned()), data.to_vec());
        true
    }
    fn delete(&self, class: &str, key: &str) {
        self.0
            .lock()
            .unwrap()
            .remove(&(class.to_owned(), key.to_owned()));
    }
}

#[test]
fn journal_round_trip() {
    let store = Arc::new(MemStore::default());
    let vfs = KvVfs::new(store.clone());
    let (mut j, _) = vfs
        .open(
            Some(&FileName::new(&b"local-journal"[..])),
            OpenFlags::MAIN_JOURNAL,
        )
        .unwrap();
    j.write(&[1, 2, 3, 0, 0, 0, 0, 9], 0).unwrap();
    j.write(&[7], 12).unwrap();
    assert_eq!(j.file_size().unwrap(), 13);
    j.sync(SyncFlags::NORMAL).unwrap();
    // 13 = "n", then the encoding (with 4 zeros, "e").
    assert_eq!(store.read("local", "jrnl", 100).unwrap(), b"n 010203e09e07");
    assert!(vfs.access(b"local-journal", AccessCheck::Exists).unwrap());
    // A new handle reads it back from the record.
    let (mut j2, _) = vfs
        .open(
            Some(&FileName::new(&b"local-journal"[..])),
            OpenFlags::MAIN_JOURNAL,
        )
        .unwrap();
    let mut buf = [0u8; 13];
    j2.read(&mut buf, 0).unwrap();
    assert_eq!(buf, [1, 2, 3, 0, 0, 0, 0, 9, 0, 0, 0, 0, 7]);
    assert_eq!(j2.read(&mut [0u8; 2], 12), Err(ErrorCode::IOERR_SHORT_READ));
    vfs.delete(b"local-journal", false).unwrap();
    assert!(!vfs.access(b"local-journal", AccessCheck::Exists).unwrap());
    assert!(
        vfs.open(Some(&FileName::new(&b"x"[..])), OpenFlags::MAIN_DB)
            .is_err()
    );
}
