//! Compares the `utf.c` port with output from the C code.

mod common;
use common::{hex, records, unhex, Mismatches};
use sqlite3::utf::{translate, utf16_byte_len, utf8_char_len, utf8_read, Encoding};

#[test]
fn utf_matches_c() {
    let mut m = Mismatches::default();
    for r in records("utf.txt") {
        let input = unhex(&r[1]);
        if r[0] == "u8" {
            let le = translate(&input, Encoding::Utf8, Encoding::Utf16le);
            let be = translate(&input, Encoding::Utf8, Encoding::Utf16be);
            m.check(hex(&le) == r[2], || {
                format!("utf8->16le({}) = {}, C gives {}", r[1], hex(&le), r[2])
            });
            m.check(hex(&be) == r[3], || {
                format!("utf8->16be({}) = {}, C gives {}", r[1], hex(&be), r[3])
            });
            let n: usize = r[4].parse().unwrap();
            m.check(utf8_char_len(&input, None) == n, || {
                format!("utf8_char_len({}) differs", r[1])
            });
            let k: usize = r[5].parse().unwrap();
            let nk: usize = r[6].parse().unwrap();
            m.check(utf8_char_len(&input, Some(k)) == nk, || {
                format!("utf8_char_len({}, {k}) differs", r[1])
            });
            // Characters read one at a time with sqlite3Utf8Read.
            let mut pos = 0;
            let mut chars = String::new();
            while pos < input.len() && input[pos] != 0 && chars.len() < 400 {
                chars.push_str(&format!("{:x},", utf8_read(&input, &mut pos)));
            }
            if chars.is_empty() {
                chars.push('-');
            }
            m.check(chars == r[7], || {
                format!("utf8_read({}) = {chars}, C gives {}", r[1], r[7])
            });
        } else {
            let from_le = translate(&input, Encoding::Utf16le, Encoding::Utf8);
            let from_be = translate(&input, Encoding::Utf16be, Encoding::Utf8);
            m.check(hex(&from_le) == r[2], || {
                format!("utf16le->8({}) = {}, C gives {}", r[1], hex(&from_le), r[2])
            });
            m.check(hex(&from_be) == r[3], || {
                format!("utf16be->8({}) = {}, C gives {}", r[1], hex(&from_be), r[3])
            });
            let k: usize = r[4].parse().unwrap();
            let want: usize = r[5].parse().unwrap();
            let got = if input.is_empty() {
                0
            } else {
                utf16_byte_len(&input, k, Encoding::Utf16le)
            };
            m.check(got == want, || {
                format!("utf16_byte_len({}, {k}) = {got}, C gives {want}", r[1])
            });
        }
    }
    m.finish("UTF conversions");
}
