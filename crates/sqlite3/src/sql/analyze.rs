//! Loading `sqlite_stat1` into the schema (`sqlite3AnalysisLoad` in
//! `analyze.c`).  ANALYZE itself comes with the code generator.

use crate::connection::Connection;
use crate::util::logest::log_est;
use crate::util::num::atoi;
use crate::util::strings::str_icmp;

use super::build::{default_row_est, find_table_db};
use super::schema::{tf, Index, LogEst, Table};

/// The words after the numbers of a stat1 row (`decodeIntArray`'s tail).
#[derive(Debug, Default)]
struct Extras {
    b_unordered: bool,
    no_skip_scan: bool,
    sz_idx_row: Option<LogEst>,
}

/// `decodeIntArray`: up to `out.len()` numbers of `z` into `out` (as
/// estimates), and the words after them.
fn decode_int_array(z: &[u8], out: &mut [LogEst], sz_idx_row: LogEst) -> (Extras, LogEst) {
    let at = |i: usize| z.get(i).copied().unwrap_or(0);
    let mut i = 0;
    let mut k = 0;
    while at(i) != 0 && k < out.len() {
        let mut v: u64 = 0;
        while at(i).is_ascii_digit() {
            v = v.wrapping_mul(10).wrapping_add(u64::from(at(i) - b'0'));
            i += 1;
        }
        out[k] = log_est(v);
        k += 1;
        if at(i) == b' ' {
            i += 1;
        }
    }
    let mut x = Extras::default();
    let mut sz = sz_idx_row;
    while at(i) != 0 {
        let rest = &z[i..];
        if rest.starts_with(b"unordered") {
            x.b_unordered = true;
        } else if rest.starts_with(b"sz=") && rest.get(3).is_some_and(u8::is_ascii_digit) {
            let end = rest.iter().position(|&c| c == 0).unwrap_or(rest.len());
            let n = atoi(&rest[3..end]).max(2);
            sz = log_est(n as u64);
            x.sz_idx_row = Some(sz);
        } else if rest.starts_with(b"noskipscan") {
            x.no_skip_scan = true;
        }
        while at(i) != 0 && at(i) != b' ' {
            i += 1;
        }
        while at(i) == b' ' {
            i += 1;
        }
    }
    (x, sz)
}

/// `analysisLoader`: one row (tbl, idx, stat) of `sqlite_stat1`.
fn load_row(db: &mut Connection, z_db: &[u8], row: &[Option<Vec<u8>>; 3]) {
    let (Some(tbl), Some(stat)) = (&row[0], &row[2]) else {
        return;
    };
    let cstr = |v: &[u8]| -> Vec<u8> { v.iter().take_while(|&&c| c != 0).copied().collect() };
    let (tbl, stat) = (cstr(tbl), cstr(stat));
    let Some((i_db, t)) = find_table_db(db, &tbl, Some(z_db)) else {
        return;
    };
    let tname = t.name.clone();
    // Which index: none, the PRIMARY KEY (named like the table), or by name.
    let idx: Option<(usize, Vec<u8>)> = match &row[1] {
        None => None,
        Some(i) => {
            let i = cstr(i);
            if str_icmp(&tbl, &i) == 0 {
                t.primary_key_index()
                    .map(|k| (i_db, t.indexes[k].name.clone()))
            } else {
                super::build::find_index(db, &i, Some(z_db)).map(|(d, _, x)| (d, x.name.clone()))
            }
        }
    };
    match idx {
        Some((d, name)) => {
            let sch = &mut db.dbs[d].schema;
            let Some(x) = sch.find_index_mut(&name) else {
                return;
            };
            let n = usize::from(x.n_key_col) + 1;
            let (extras, sz) = decode_int_array(&stat, &mut x.ai_row_log_est[..n], x.sz_idx_row);
            x.b_unordered = extras.b_unordered;
            x.no_skip_scan = extras.no_skip_scan;
            x.sz_idx_row = sz;
            x.has_stat1 = true;
            let (partial, est0, table) = (
                x.part_idx_where.is_some(),
                x.ai_row_log_est[0],
                x.table.clone(),
            );
            if !partial {
                if let Some(t) = sch.tbl_hash.find_mut(&table) {
                    t.n_row_log_est = est0;
                    t.tab_flags |= tf::HAS_STAT1;
                }
            }
        }
        None => {
            let t = db.dbs[i_db]
                .schema
                .tbl_hash
                .find_mut(&tname)
                .expect("the table");
            let mut est = [t.n_row_log_est];
            let (_, sz) = decode_int_array(&stat, &mut est, t.sz_tab_row);
            t.n_row_log_est = est[0];
            t.sz_tab_row = sz;
            t.tab_flags |= tf::HAS_STAT1;
        }
    }
}

/// `sqlite3AnalysisLoad`: the estimates of database `i_db`'s tables and
/// indexes from `stat1` (the rows of its `sqlite_stat1`, if it has one),
/// defaults where there are none.  `stat1` reads the rows when there
/// is such a table.
pub fn analysis_load(
    db: &mut Connection,
    i_db: usize,
    stat1: impl FnOnce(&mut Connection, usize) -> Vec<[Option<Vec<u8>>; 3]>,
) {
    let sch = &mut db.dbs[i_db].schema;
    let names: Vec<Vec<u8>> = sch.tbl_hash.keys().map(<[u8]>::to_vec).collect();
    for n in &names {
        let t = sch.tbl_hash.find_mut(n).expect("a table");
        t.tab_flags &= !tf::HAS_STAT1;
        for x in &mut t.indexes {
            x.has_stat1 = false;
        }
    }
    let z_db = db.dbs[i_db].name.clone().into_bytes();
    let has_stat1 =
        super::build::find_table(db, b"sqlite_stat1", Some(&z_db)).is_some_and(Table::is_ordinary);
    if has_stat1 {
        for row in &stat1(db, i_db) {
            load_row(db, &z_db, row);
        }
    }
    let sch = &mut db.dbs[i_db].schema;
    let mut idx: Vec<Vec<u8>> = Vec::new();
    for (_, t) in sch.idx_hash.iter() {
        if !idx.contains(t) {
            idx.push(t.clone());
        }
    }
    for tn in idx {
        let Some(t) = sch.tbl_hash.find_mut(&tn) else {
            continue;
        };
        let mut est = t.n_row_log_est;
        for x in t.indexes.iter_mut().filter(|x: &&mut Index| !x.has_stat1) {
            default_row_est(x, &mut est);
        }
        t.n_row_log_est = est;
    }
}
