//! The statement interface on hand-made programs: what the C comparison
//! (`golden_vdbe_api.rs`) cannot show — an upstream bug fixed in the port,
//! and the Rust-side pointer values.

use std::sync::Arc;

use sqlite3::connection::{Connection, Preparer, PreparerHook};
use sqlite3::error::ErrorCode;
use sqlite3::utf::Encoding;
use sqlite3::vdbe::api::{prep, stmtstatus, Statement};
use sqlite3::vdbe::opcodes::op;
use sqlite3::vdbe::{ReadyParams, Step, Vdbe};

/// `SELECT ?1`
fn select_param() -> Vdbe {
    let mut v = Vdbe::new(); // starts with OP_Init
    v.ops[0].p2 = 1;
    v.add_op2(op::VARIABLE, 1, 1);
    v.add_op2(op::RESULT_ROW, 1, 1);
    v.add_op0(op::HALT);
    v.make_ready(ReadyParams {
        n_mem: 1,
        n_var: 1,
        ..Default::default()
    });
    v.set_num_cols(1);
    v.set_col_name(0, 0, "?1");
    v.set_sql(b"SELECT ?1", prep::SAVESQL);
    v
}

/// Prepares `SELECT ?1` again, or fails as an interrupted parse does.
struct Again {
    fail: bool,
}

impl Preparer for Again {
    fn prepare(
        &self,
        db: &mut Connection,
        _sql: &[u8],
        _flags: u8,
        old: Option<&Vdbe>,
    ) -> Result<Vdbe, ErrorCode> {
        if self.fail {
            db.error_with_msg(ErrorCode::INTERRUPT, "interrupted");
            return Err(ErrorCode::INTERRUPT);
        }
        let mut v = select_param();
        if let Some(o) = old {
            if o.list_mode != 0 {
                v.make_ready(ReadyParams {
                    n_mem: 1,
                    n_var: 1,
                    explain: o.list_mode,
                    ..Default::default()
                });
            }
        }
        db.error_clear();
        Ok(v)
    }
}

fn conn(fail: bool) -> Connection {
    let mut db = Connection::new(Encoding::Utf8);
    db.preparer = Some(PreparerHook(Arc::new(Again { fail })));
    db
}

#[test]
fn failed_explain_keeps_the_statement_as_it_was() {
    // C leaves EXPLAIN mode set on the 2-register program and the next
    // step writes registers 1..8 of the listing.
    let mut db = conn(true);
    let mut st = Statement::new(select_param(), &db);
    assert_eq!(st.explain(&mut db, 1), ErrorCode::INTERRUPT);
    assert_eq!(st.isexplain(), 0);
    assert_eq!(st.column_count(), 1);
    assert_eq!(st.bind_int64(&mut db, 1, 7), ErrorCode::OK);
    assert_eq!(st.step(&mut db), Ok(Step::Row));
    assert_eq!(st.column_int64(&mut db, 0), 7);
    assert_eq!(st.finalize(&mut db), ErrorCode::OK);
}

#[test]
fn explain_prepares_again_with_room_for_the_listing() {
    let mut db = conn(false);
    let mut st = Statement::new(select_param(), &db);
    assert_eq!(st.explain(&mut db, 1), ErrorCode::OK);
    assert_eq!((st.isexplain(), st.column_count()), (1, 8));
    assert_eq!(st.column_name(1).as_deref(), Some(&b"opcode"[..]));
    let mut ops = Vec::new();
    while st.step(&mut db) == Ok(Step::Row) {
        ops.push(st.column_text(&mut db, 1).unwrap());
    }
    assert_eq!(ops, [&b"Init"[..], b"Variable", b"ResultRow", b"Halt"]);
    assert_eq!(st.explain(&mut db, 0), ErrorCode::BUSY);
    st.reset(&mut db);
    assert_eq!(st.explain(&mut db, 0), ErrorCode::OK);
    assert_eq!(st.column_name(0).as_deref(), Some(&b"?1"[..]));
    assert_eq!(st.status(stmtstatus::REPREPARE, false), 1);
    st.finalize(&mut db);
}

#[test]
fn expired_statements_prepare_again_keeping_bindings() {
    let mut db = conn(false);
    let mut st = Statement::new(select_param(), &db);
    st.bind_text(&mut db, 1, b"kiwi");
    db.expire_prepared_statements(0);
    assert_eq!(st.expired(&db), 1);
    assert_eq!(st.step(&mut db), Ok(Step::Row));
    assert_eq!(st.column_text(&mut db, 0).as_deref(), Some(&b"kiwi"[..]));
    assert_eq!(st.status(stmtstatus::REPREPARE, false), 1);
    assert_eq!(st.expired(&db), 0);
    st.finalize(&mut db);

    // A legacy statement reports SQLITE_ERROR, and the real code on reset.
    let mut v = select_param();
    v.set_sql(b"SELECT ?1", 0);
    let mut st = Statement::new(v, &db);
    db.expire_prepared_statements(1);
    assert_eq!(st.step(&mut db), Err(ErrorCode::ERROR));
    assert_eq!(st.reset(&mut db), ErrorCode::SCHEMA);
    st.finalize(&mut db);
}

#[test]
fn pointers_pass_through_sql_by_type_name() {
    let mut db = conn(false);
    let mut st = Statement::new(select_param(), &db);
    st.bind_pointer(&mut db, 1, Arc::new(42i64), "pv");
    assert_eq!(st.step(&mut db), Ok(Step::Row));
    assert_eq!(st.column_type(&mut db, 0), 5); // SQL sees NULL
    let v = st.column_value(&mut db, 0);
    let p = v.value_pointer("pv").expect("the pointer");
    assert_eq!(p.downcast_ref::<i64>(), Some(&42));
    assert!(v.value_pointer("other").is_none());
    // A copy made with sqlite3_value_dup is a plain NULL.
    assert!(v.value_dup().value_pointer("pv").is_none());
    st.finalize(&mut db);
}

#[test]
fn errors_and_ranges() {
    let mut db = conn(false);
    let mut st = Statement::new(select_param(), &db);
    assert_eq!(st.bind_int(&mut db, 2, 1), ErrorCode::RANGE);
    assert_eq!(db.errcode(), ErrorCode::RANGE);
    assert_eq!(db.errmsg(), b"column index out of range");
    assert_eq!(st.step(&mut db), Ok(Step::Row));
    assert_eq!(st.bind_null(&mut db, 1), ErrorCode::MISUSE);
    assert_eq!(st.column_int(&mut db, 3), 0);
    assert_eq!(db.errcode(), ErrorCode::RANGE);
    assert_eq!(st.step(&mut db), Ok(Step::Done));
    assert_eq!(db.errmsg(), b"no more rows available");
    assert_eq!(
        db.errmsg16(),
        "no more rows available"
            .encode_utf16()
            .flat_map(u16::to_ne_bytes)
            .collect::<Vec<u8>>()
    );
    assert_eq!(st.finalize(&mut db), ErrorCode::OK);
}

#[test]
fn preparing_again_keeps_what_expires_the_statement() {
    // `SELECT ?1` whose plan depended on ?1; the new program does not say
    // so, but the handle keeps the old mask (sqlite3VdbeSwap).
    let mut db = conn(false);
    let mut v = select_param();
    v.reprepare_on_bind(1, false);
    let mut st = Statement::new(v, &db);
    db.expire_prepared_statements(0);
    assert_eq!(st.step(&mut db), Ok(Step::Row));
    assert_eq!(st.vdbe().expmask, 1);
    st.reset(&mut db);
    assert_eq!(st.bind_int64(&mut db, 1, 5), ErrorCode::OK);
    assert_eq!(st.expired(&db), 1);
    st.reset(&mut db);
    // Clearing the bindings expires it too.
    assert_eq!(st.step(&mut db), Ok(Step::Row));
    st.reset(&mut db);
    assert_eq!(st.expired(&db), 0);
    st.clear_bindings(&db);
    assert_eq!(st.expired(&db), 1);
    st.finalize(&mut db);
}

#[test]
fn small_integer_parameters_expire_only_across_zero_and_one() {
    let mut db = conn(false);
    let mut v = select_param();
    v.reprepare_on_bind(1, true);
    let mut st = Statement::new(v, &db);
    let expires = |st: &mut Statement,
                   db: &mut Connection,
                   bind: &dyn Fn(&mut Statement, &mut Connection)| {
        bind(st, db);
        let e = st.expired(db) != 0;
        st.vdbe_mut().expired = 0;
        e
    };
    assert!(!expires(&mut st, &mut db, &|s, d| {
        s.bind_int64(d, 1, 7);
    }));
    assert!(!expires(&mut st, &mut db, &|s, d| {
        s.bind_int64(d, 1, 9);
    }));
    assert!(expires(&mut st, &mut db, &|s, d| {
        s.bind_int64(d, 1, 1);
    }));
    assert!(!expires(&mut st, &mut db, &|s, d| {
        s.bind_int64(d, 1, 0);
    }));
    // Replacing 0 or 1 with anything else expires; replacing 7 does not.
    assert!(expires(&mut st, &mut db, &|s, d| {
        s.bind_text(d, 1, b"x");
    }));
    assert!(!expires(&mut st, &mut db, &|s, d| {
        s.bind_int64(d, 1, 7);
    }));
    assert!(!expires(&mut st, &mut db, &|s, d| {
        s.bind_text(d, 1, b"x");
    }));
    assert!(!expires(&mut st, &mut db, &|s, d| {
        s.bind_int64(d, 1, 9);
    }));
    st.finalize(&mut db);

    // Without the small-integer rule, any other value expires, including
    // an integer over a non-integer that happens to hold the same number.
    let mut v = select_param();
    v.reprepare_on_bind(1, false);
    let mut st = Statement::new(v, &db);
    st.bind_double(&mut db, 1, 3.0);
    st.vdbe_mut().expired = 0;
    st.bind_int64(&mut db, 1, 3);
    assert_eq!(st.expired(&db), 1);
    st.finalize(&mut db);
}

#[test]
fn blobs_read_as_text_in_the_database_encoding() {
    let mut db = Connection::new(Encoding::Utf16le);
    db.preparer = Some(PreparerHook(Arc::new(Again { fail: false })));
    let mut st = Statement::new(select_param(), &db);
    st.bind_blob(&mut db, 1, &[0x41, 0x00, 0xe9, 0x00]); // "Aé" in UTF-16le
    assert_eq!(st.step(&mut db), Ok(Step::Row));
    assert_eq!(st.column_text(&mut db, 0).as_deref(), Some("Aé".as_bytes()));
    st.finalize(&mut db);
}

#[test]
fn a_copied_pointer_has_no_subtype() {
    let mut db = conn(false);
    let mut st = Statement::new(select_param(), &db);
    st.bind_pointer(&mut db, 1, Arc::new(1u8), "pv");
    assert_eq!(st.step(&mut db), Ok(Step::Row));
    let v = st.column_value(&mut db, 0);
    assert_eq!(v.value_subtype(), u32::from(b'p'));
    assert_eq!(v.value_dup().value_subtype(), 0);
    st.finalize(&mut db);
}
