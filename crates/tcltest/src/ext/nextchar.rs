//! `ext/misc/nextchar.c`: `next_char(PREFIX, TABLE, COLUMN [, WHERE [,
//! COLLATION]])`, the characters that follow PREFIX in the values of
//! COLUMN of TABLE, as one string (for completion).

use std::sync::Arc;

use sqlite3::connection::Connection;
use sqlite3::error::ErrorCode;
use sqlite3::printf::{Arg, mprintf};
use sqlite3::utf::Encoding;
use sqlite3::vdbe::Step;
use sqlite3::vdbe::func::{ConnFnResult, FuncImpl};
use sqlite3::vdbe::mem::Mem;

/// `writeUtf8`
fn write_utf8(out: &mut Vec<u8>, c: u32) {
    if c < 0x80 {
        out.push((c & 0xff) as u8);
    } else if c < 0x800 {
        out.extend_from_slice(&[0xC0 + ((c >> 6) & 0x1F) as u8, 0x80 + (c & 0x3F) as u8]);
    } else if c < 0x10000 {
        out.extend_from_slice(&[
            0xE0 + ((c >> 12) & 0x0F) as u8,
            0x80 + ((c >> 6) & 0x3F) as u8,
            0x80 + (c & 0x3F) as u8,
        ]);
    } else {
        out.extend_from_slice(&[
            0xF0 + ((c >> 18) & 0x07) as u8,
            0x80 + ((c >> 12) & 0x3F) as u8,
            0x80 + ((c >> 6) & 0x3F) as u8,
            0x80 + (c & 0x3F) as u8,
        ]);
    }
}

/// `readUtf8`: the first character of `z` (C reads up to its NUL).
fn read_utf8(z: &[u8]) -> u32 {
    const VALID_BITS: [u8; 64] = [
        0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x0e,
        0x0f, 0x10, 0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17, 0x18, 0x19, 0x1a, 0x1b, 0x1c, 0x1d,
        0x1e, 0x1f, 0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c,
        0x0d, 0x0e, 0x0f, 0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x00, 0x01, 0x02, 0x03,
        0x00, 0x01, 0x00, 0x00,
    ];
    let c = u32::from(z.first().copied().unwrap_or(0));
    if c < 0xc0 {
        return c;
    }
    let mut c = u32::from(VALID_BITS[(c - 0xc0) as usize]);
    let mut n = 1;
    while n < z.len() && z[n] & 0xc0 == 0x80 {
        c = c.wrapping_shl(6).wrapping_add(u32::from(0x3f & z[n]));
        n += 1;
    }
    if c < 0x80 || (c & 0xFFFF_F800) == 0xD800 || (c & 0xFFFF_FFFE) == 0xFFFE {
        c = 0xFFFD;
    }
    c
}

/// Text up to its first NUL.
fn cstr(z: &[u8]) -> &[u8] {
    &z[..z.iter().position(|&c| c == 0).unwrap_or(z.len())]
}

/// `nextCharFunc`
fn next_char(db: &mut Connection, args: &mut [Mem]) -> ConnFnResult {
    let text = |m: &mut Mem| m.value_text(Encoding::Utf8).map(<[u8]>::to_vec);
    let table = text(&mut args[1]);
    let field = text(&mut args[2]);
    let prefix = text(&mut args[0]);
    let (Some(table), Some(field), Some(prefix)) = (table, field, prefix) else {
        return Ok(Mem::null());
    };
    let (table, field) = (cstr(&table).to_vec(), cstr(&field).to_vec());
    let where_clause = match args.get_mut(3).and_then(text) {
        Some(w) if !cstr(&w).is_empty() => {
            mprintf(b"AND (%s)", &[Arg::from(cstr(&w))]).unwrap_or_default()
        }
        _ => Vec::new(),
    };
    let coll = match args.get_mut(4).and_then(text) {
        Some(c) if !cstr(&c).is_empty() => {
            mprintf(b"collate \"%w\"", &[Arg::from(cstr(&c))]).unwrap_or_default()
        }
        _ => Vec::new(),
    };
    fn a(z: &[u8]) -> Arg<'_> {
        Arg::Str(Some(z))
    }
    let sql = mprintf(
        b"SELECT %s FROM %s WHERE %s>=(?1 || ?2) %s   AND %s<=(?1 || char(1114111)) %s   %s ORDER BY 1 %s ASC LIMIT 1",
        &[a(&field), a(&table), a(&field), a(&coll), a(&field), a(&coll), a(&where_clause), a(&coll)],
    )
    .unwrap_or_default();
    let mut st = match db.prepare_v2(&sql) {
        Ok((Some(st), _)) => st,
        Ok((None, _)) => return Ok(Mem::null()),
        Err(_) => return Err((ErrorCode::ERROR, db.errmsg())),
    };
    // findNextChars
    let mut found: Vec<u32> = Vec::new();
    let mut c_prev: u32 = 0;
    loop {
        st.bind_text(db, 1, &prefix);
        let mut z_prev = Vec::new();
        write_utf8(&mut z_prev, c_prev.wrapping_add(1));
        st.bind_text(db, 2, &z_prev);
        match st.step(db) {
            Ok(Step::Row) => {}
            Ok(_) => {
                st.reset(db);
                break;
            }
            // (C notes the error, and returns what it has found.)
            Err(_) => break,
        }
        let out = st.column_text(db, 0).unwrap_or_default();
        if out.len() <= prefix.len() {
            st.reset(db);
            continue;
        }
        let c_next = read_utf8(cstr(&out[prefix.len()..]));
        st.reset(db);
        if !found.contains(&c_next) {
            found.push(c_next);
        }
        c_prev = c_next;
    }
    st.finalize(db);
    let mut res = Vec::new();
    for c in found {
        write_utf8(&mut res, c);
    }
    Ok(Mem::from_text(&res, Encoding::Utf8))
}

/// `sqlite3_nextchar_init`
pub(super) fn init(db: &mut Connection) -> ErrorCode {
    for n in 3..=5 {
        let f = FuncImpl::Connection(Arc::new(next_char));
        let rc = db.create_connection_function_flags("next_char", n, 1, f);
        if rc != ErrorCode::OK {
            return rc;
        }
    }
    ErrorCode::OK
}
