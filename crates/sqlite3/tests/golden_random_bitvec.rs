//! Compares the PRNG (`random.c`) and the Bitvec self-test (`bitvec.c`)
//! with output from the C code.

mod common;
use common::{hex, records};
use sqlite3::bitvec::builtin_test;
use sqlite3::random::Prng;

/// The harness seeds the C generator with bytes `i*7+3`.  The stream must
/// match byte for byte, including the reset (a length-0 request).
#[test]
fn prng_stream_matches_c() {
    let mut seed = [0u8; 44];
    for (i, b) in seed.iter_mut().enumerate() {
        *b = (i * 7 + 3) as u8;
    }
    let mut prng = Prng::from_seed(&seed);
    for r in records("random.txt") {
        let n: usize = r[0].parse().unwrap();
        if n == 0 {
            prng = Prng::from_seed(&seed);
            continue;
        }
        let mut buf = vec![0u8; n];
        prng.fill(&mut buf);
        assert_eq!(hex(&buf), r[1], "request of {n} bytes");
    }
}

#[test]
fn bitvec_builtin_test_matches_c() {
    let mut prng = Prng::from_seed(&[42u8; 44]);
    for line in records("bitvec.txt") {
        let line = line.join(" ");
        let parts: Vec<&str> = line.split('|').collect();
        let sz: i32 = parts[0].parse().unwrap();
        let mut prog: Vec<i32> = parts[1].split(' ').map(|x| x.parse().unwrap()).collect();
        let want: i32 = parts[2].parse().unwrap();
        let got = builtin_test(sz, &mut prog, || prng.next_u32());
        assert_eq!(got, want, "program {line}");
    }
}
