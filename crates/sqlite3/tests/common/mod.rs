//! Helpers for reading the golden data files in `tests/data`.
//!
//! Those files hold the results of the original C functions for a large set
//! of inputs.  `tools/golden/run.sh` regenerates them.
#![allow(dead_code)]

use std::path::PathBuf;

/// Path of a file in `tests/data`.
pub fn data_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("data")
        .join(name)
}

/// The non-comment lines of a data file, split on spaces.
pub fn records(name: &str) -> Vec<Vec<String>> {
    let text = std::fs::read_to_string(data_path(name))
        .unwrap_or_else(|e| panic!("cannot read {name}: {e}; run tools/golden/run.sh"));
    text.lines()
        .filter(|l| !l.starts_with('#') && !l.is_empty())
        .map(|l| l.split(' ').map(str::to_owned).collect())
        .collect()
}

/// Decode a hex field; `-` is the empty string.
pub fn unhex(s: &str) -> Vec<u8> {
    if s == "-" {
        return Vec::new();
    }
    assert!(s.len() % 2 == 0, "odd hex field {s:?}");
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("bad hex"))
        .collect()
}

/// Encode bytes as hex; the empty string is `-`.
pub fn hex(b: &[u8]) -> String {
    if b.is_empty() {
        return "-".into();
    }
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Show possibly-binary text readably in failure messages.
pub fn show(b: &[u8]) -> String {
    format!("{:?}", String::from_utf8_lossy(b))
}

/// Collects mismatches and reports the first few, so one failing run shows
/// the shape of the problem rather than only the first case.
#[derive(Default)]
pub struct Mismatches {
    pub total: usize,
    pub failed: Vec<String>,
}

impl Mismatches {
    pub fn check(&mut self, ok: bool, msg: impl FnOnce() -> String) {
        self.total += 1;
        if !ok {
            self.failed.push(msg());
        }
    }

    pub fn finish(self, what: &str) {
        if !self.failed.is_empty() {
            let shown: Vec<_> = self.failed.iter().take(15).cloned().collect();
            panic!(
                "{what}: {} of {} cases differ from C. First ones:\n{}",
                self.failed.len(),
                self.total,
                shown.join("\n")
            );
        }
        assert!(self.total > 0, "{what}: no cases were read");
    }
}
