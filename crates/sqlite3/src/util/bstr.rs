//! Byte strings inside `format!`.
//!
//! C's messages carry names and SQL text byte for byte, and a damaged
//! schema can hold bytes that are not UTF-8.  [`bstr`] stands for such
//! bytes in a `String` built with `format!` (as a placeholder kept for the
//! current thread), and [`resolve`] turns the string into bytes with the
//! placeholders put back.  `Parse::error_msg` resolves its message.

use std::cell::RefCell;

thread_local! {
    static HELD: RefCell<Vec<Vec<u8>>> = const { RefCell::new(Vec::new()) };
}

const OPEN: char = '\u{1}';
const CLOSE: char = '\u{2}';

/// A placeholder for the bytes `z`, to be put back by [`resolve`].
pub fn bstr(z: &[u8]) -> String {
    if let Ok(s) = std::str::from_utf8(z) {
        if !s.contains([OPEN, CLOSE]) {
            return s.to_string();
        }
    }
    HELD.with(|h| {
        let mut h = h.borrow_mut();
        h.push(z.to_vec());
        format!("{OPEN}{}{CLOSE}", h.len() - 1)
    })
}

/// The bytes of `s`, with the placeholders of [`bstr`] put back.  Every
/// placeholder made so far on this thread is forgotten.
pub fn resolve(s: &str) -> Vec<u8> {
    let held = HELD.with(|h| std::mem::take(&mut *h.borrow_mut()));
    let b = s.as_bytes();
    if held.is_empty() {
        return b.to_vec();
    }
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == OPEN as u8 {
            if let Some(len) = b[i..].iter().position(|&c| c == CLOSE as u8) {
                let k = std::str::from_utf8(&b[i + 1..i + len])
                    .ok()
                    .and_then(|d| d.parse::<usize>().ok());
                if let Some(z) = k.and_then(|k| held.get(k)) {
                    out.extend_from_slice(z);
                    i += len + 1;
                    continue;
                }
            }
        }
        out.push(b[i]);
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let s = format!("near \"{}\": {}", bstr(b"a\xffb"), bstr(b"ok"));
        assert_eq!(resolve(&s), b"near \"a\xffb\": ok".to_vec());
        assert_eq!(resolve("plain"), b"plain".to_vec());
    }
}
