//! `fts5_unicode2.c`: case folding, diacritic removal and the general
//! categories, for the `unicode61` and `trigram` tokenizers.

use super::unicode_tables::{BLOCK, DATA, DIA, DIA_CHAR, FOLD_ENTRY, FOLD_OFF, MAP};

/// `fts5_remove_diacritic`
fn remove_diacritic(c: i32, b_complex: bool) -> i32 {
    let key = ((c as u32) << 3) | 0x7;
    let mut i_res = 0usize;
    let (mut lo, mut hi) = (0i32, DIA.len() as i32 - 1);
    while hi >= lo {
        let t = (hi + lo) / 2;
        if key >= u32::from(DIA[t as usize]) {
            i_res = t as usize;
            lo = t + 1;
        } else {
            hi = t - 1;
        }
    }
    if !b_complex && DIA_CHAR[i_res] & 0x80 != 0 {
        return c;
    }
    let d = i32::from(DIA[i_res]);
    if c > (d >> 3) + (d & 0x07) {
        c
    } else {
        i32::from(DIA_CHAR[i_res] & 0x7f)
    }
}

/// `sqlite3Fts5UnicodeIsdiacritic`
pub(super) fn is_diacritic(c: i32) -> bool {
    let mask0: u32 = 0x0802_9FDF;
    let mask1: u32 = 0x0003_61F8;
    if !(768..=817).contains(&c) {
        return false;
    }
    if c < 768 + 32 {
        mask0 & (1u32 << (c - 768)) != 0
    } else {
        mask1 & (1u32 << (c - 768 - 32)) != 0
    }
}

/// `sqlite3Fts5UnicodeFold`: the folded (lower case) form of `c`, without
/// diacritics if `remove_diacritic` is 1 (simple) or 2 (complex too).
pub(super) fn fold(c: i32, e_remove: i32) -> i32 {
    let mut ret = c;
    if c < 128 {
        if (b'A' as i32..=b'Z' as i32).contains(&c) {
            ret = c + 32;
        }
    } else if c < 65536 {
        let (mut lo, mut hi) = (0i32, FOLD_ENTRY.len() as i32 - 1);
        let mut i_res = -1i32;
        while hi >= lo {
            let t = (hi + lo) / 2;
            if c - i32::from(FOLD_ENTRY[t as usize].0) >= 0 {
                i_res = t;
                lo = t + 1;
            } else {
                hi = t - 1;
            }
        }
        let (code, flags, n_range) = FOLD_ENTRY[i_res as usize];
        let (code, flags) = (i32::from(code), i32::from(flags));
        if c < code + i32::from(n_range) && 0 == (0x01 & flags & (code ^ c)) {
            ret = (c + i32::from(FOLD_OFF[(flags >> 1) as usize])) & 0xFFFF;
        }
        if e_remove != 0 {
            ret = remove_diacritic(ret, e_remove == 2);
        }
    } else if (66560..66600).contains(&c) {
        ret = c + 40;
    }
    ret
}

/// `sqlite3Fts5UnicodeCatParse`: set the entries of `a` for a category
/// name such as `L*` or `Nd`; true for an unknown name.
pub(super) fn cat_parse(z: &[u8], a: &mut [u8; 32]) -> bool {
    let c1 = z.get(1).copied().unwrap_or(0);
    a[0] = 1;
    let set: &[(u8, &[usize])] = match z.first().copied().unwrap_or(0) {
        b'C' => &[
            (b'c', &[1]),
            (b'f', &[2]),
            (b'n', &[3]),
            (b's', &[4]),
            (b'o', &[31]),
            (b'*', &[1, 2, 3, 4, 31]),
        ],
        b'L' => &[
            (b'l', &[5]),
            (b'm', &[6]),
            (b'o', &[7]),
            (b't', &[8]),
            (b'u', &[9]),
            (b'C', &[30]),
            (b'*', &[5, 6, 7, 8, 9, 30]),
        ],
        b'M' => &[
            (b'c', &[10]),
            (b'e', &[11]),
            (b'n', &[12]),
            (b'*', &[10, 11, 12]),
        ],
        b'N' => &[
            (b'd', &[13]),
            (b'l', &[14]),
            (b'o', &[15]),
            (b'*', &[13, 14, 15]),
        ],
        b'P' => &[
            (b'c', &[16]),
            (b'd', &[17]),
            (b'e', &[18]),
            (b'f', &[19]),
            (b'i', &[20]),
            (b'o', &[21]),
            (b's', &[22]),
            (b'*', &[16, 17, 18, 19, 20, 21, 22]),
        ],
        b'S' => &[
            (b'c', &[23]),
            (b'k', &[24]),
            (b'm', &[25]),
            (b'o', &[26]),
            (b'*', &[23, 24, 25, 26]),
        ],
        b'Z' => &[
            (b'l', &[27]),
            (b'p', &[28]),
            (b's', &[29]),
            (b'*', &[27, 28, 29]),
        ],
        _ => return true,
    };
    match set.iter().find(|(k, _)| *k == c1) {
        Some((_, idx)) => {
            for &i in *idx {
                a[i] = 1;
            }
            false
        }
        None => true,
    }
}

/// `sqlite3Fts5UnicodeCategory`
pub(super) fn category(code: u32) -> usize {
    if code >= (1 << 20) {
        return 0;
    }
    let mut lo = i32::from(BLOCK[(code >> 16) as usize]);
    let mut hi = i32::from(BLOCK[1 + (code >> 16) as usize]);
    let key = (code & 0xFFFF) as u16;
    let mut i_res = -1i32;
    while hi > lo {
        let t = (hi + lo) / 2;
        if key >= MAP[t as usize] {
            i_res = t;
            lo = t + 1;
        } else {
            hi = t;
        }
    }
    if i_res < 0 {
        return 0;
    }
    let r = i_res as usize;
    if u32::from(key) >= u32::from(MAP[r]) + u32::from(DATA[r] >> 5) {
        return 0;
    }
    let ret = usize::from(DATA[r] & 0x1F);
    if ret != 30 {
        return ret;
    }
    if (key - MAP[r]) & 0x01 != 0 {
        5
    } else {
        9
    }
}

/// `sqlite3Fts5UnicodeAscii`: which ASCII characters are token
/// characters, given the categories that are.
pub(super) fn ascii(a_cat: &[u8; 32], a_ascii: &mut [u8; 128]) {
    let mut i = 0usize;
    let mut tbl = 0usize;
    while i < 128 {
        let b_token = a_cat[usize::from(DATA[tbl] & 0x1F)];
        let n = usize::from(DATA[tbl] >> 5) + i;
        while i < 128 && i < n {
            a_ascii[i] = b_token;
            i += 1;
        }
        tbl += 1;
    }
    a_ascii[0] = 0;
}
