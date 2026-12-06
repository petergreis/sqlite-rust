//! Compares the iteration order of the `hash.c` port with the C code after
//! random sequences of inserts and removes.

mod common;
use common::{records, Mismatches};
use sqlite3::hash::Hash;

#[test]
fn hash_order_matches_c() {
    let mut m = Mismatches::default();
    for r in records("hash.txt") {
        assert_eq!((r[0].as_str(), r[2].as_str()), ("ops", "order"));
        let mut h: Hash<i32> = Hash::new();
        for (k, op) in r[1].split(',').filter(|s| !s.is_empty()).enumerate() {
            let key = &op.as_bytes()[1..];
            if op.starts_with('-') {
                h.remove(key);
            } else {
                h.insert(key, k as i32 + 1);
            }
        }
        let mut got: String = h
            .iter()
            .map(|(k, v)| format!("{}={v},", String::from_utf8_lossy(k)))
            .collect();
        if got.is_empty() {
            got.push('-');
        }
        m.check(got == r[3], || {
            format!("ops {}\n  rust  {got}\n  C     {}", r[1], r[3])
        });
    }
    m.finish("Hash iteration order");
}
