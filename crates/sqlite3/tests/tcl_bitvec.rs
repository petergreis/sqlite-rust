//! Port of `test/bitvec.test`.
//!
//! The TCL tests call `sqlite3BitvecBuiltinTest`; here that is
//! [`builtin_test`].  Each program is documented on that function.
//!
//! Not ported: bitvec-3.* inject `malloc()` failures with
//! `sqlite3_memdebug_fail`.  Rust aborts on allocation failure, so the
//! Bitvec has no out-of-memory path to test.

use sqlite3::bitvec::builtin_test;
use sqlite3::random::Prng;

fn run(sz: i32, prog: &[i32]) -> i32 {
    let mut prng = Prng::from_seed(&[0x5a; 44]);
    let mut p = prog.to_vec();
    builtin_test(sz, &mut p, || prng.next_u32())
}

/// Opcode 5 sets a bit in the reference array only, so the check must
/// report that bit.
#[test]
fn bitvec_1_0() {
    assert_eq!(run(400, &[5, 1, 1, 1, 0]), 1, "bitvec-1.0.1");
    assert_eq!(run(400, &[5, 1, 234, 1, 0]), 234, "bitvec-1.0.2");
}

/// Set every bit, or every 7th, of sets of growing size.
#[test]
fn bitvec_1_1_to_1_8() {
    for (name, sz, step) in [
        ("1.1", 400, 1),
        ("1.2", 4000, 1),
        ("1.3", 40000, 1),
        ("1.4", 400000, 1),
        ("1.5", 400, 7),
        ("1.6", 4000, 7),
        ("1.7", 40000, 7),
        ("1.8", 400000, 7),
    ] {
        assert_eq!(run(sz, &[1, sz, 1, step, 0]), 0, "bitvec-{name}");
    }
}

/// Set then clear.
#[test]
fn bitvec_1_9_to_1_18() {
    let cases: &[(&str, i32, &[i32])] = &[
        ("1.9", 400, &[1, 400, 1, 1, 2, 400, 1, 1, 0]),
        ("1.10", 4000, &[1, 4000, 1, 1, 2, 4000, 1, 1, 0]),
        ("1.11", 40000, &[1, 40000, 1, 1, 2, 40000, 1, 1, 0]),
        ("1.12", 400000, &[1, 400000, 1, 1, 2, 400000, 1, 1, 0]),
        ("1.13", 400, &[1, 400, 1, 1, 2, 400, 1, 7, 0]),
        ("1.15", 4000, &[1, 4000, 1, 1, 2, 4000, 1, 7, 0]),
        ("1.16", 40000, &[1, 40000, 1, 1, 2, 40000, 1, 77, 0]),
        ("1.17", 400000, &[1, 400000, 1, 1, 2, 400000, 1, 777, 0]),
        ("1.18", 400000, &[1, 5000, 100000, 1, 2, 400000, 1, 37, 0]),
    ];
    for (name, sz, prog) in cases {
        assert_eq!(run(*sz, prog), 0, "bitvec-{name}");
    }
}

/// Values that collide in the hash table (the hash has 124 slots).
#[test]
fn bitvec_1_20() {
    for start in 1..=8 {
        for incr in [124, 125] {
            assert_eq!(
                run(5000, &[1, 60, start, incr, 2, 5000, 1, 1, 0]),
                0,
                "bitvec-1.20.{start}.{incr}"
            );
        }
    }
}

/// bitvec-1.30.big_and_slow
#[test]
fn bitvec_1_30_big_and_slow() {
    assert_eq!(
        run(17_000_000, &[1, 17_000_000, 1, 1, 2, 17_000_000, 1, 1, 0]),
        0
    );
}

/// Random sets and clears.
#[test]
fn bitvec_2() {
    assert_eq!(run(4000, &[3, 2000, 4, 2000, 0]), 0, "bitvec-2.1");
    assert_eq!(
        run(
            4000,
            &[
                3, 1000, 4, 1000, 3, 1000, 4, 1000, 3, 1000, 4, 1000, 3, 1000, 4, 1000, 3, 1000, 4,
                1000, 3, 1000, 4, 1000, 0
            ]
        ),
        0,
        "bitvec-2.2"
    );
    assert_eq!(run(400000, &[3, 10, 0]), 0, "bitvec-2.3");
    assert_eq!(run(4000, &[3, 10, 2, 4000, 1, 1, 0]), 0, "bitvec-2.4");
    assert_eq!(run(5000, &[3, 20, 2, 5000, 1, 1, 0]), 0, "bitvec-2.5");
    assert_eq!(run(50000, &[3, 60, 2, 50000, 1, 1, 0]), 0, "bitvec-2.6");
    assert_eq!(
        run(
            5000,
            &[1, 25, 121, 125, 1, 50, 121, 125, 2, 25, 121, 125, 0]
        ),
        0,
        "bitvec-2.7"
    );
}
