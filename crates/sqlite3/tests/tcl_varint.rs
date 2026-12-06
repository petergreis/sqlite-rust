//! Port of `test/varint.test`, which runs `btree_varint_test` from
//! `src/test3.c` over a grid of start values, multipliers and increments.

use sqlite3::util::varint::{get_varint, get_varint32, put_varint};

/// `btree_varint_test START MULTIPLIER COUNT INCREMENT`: write `count`
/// values and check that they read back, including through the 32-bit
/// reader when they fit.  The arithmetic wraps as the C `u64` does.
fn btree_varint_test(start: u32, mult: u32, count: u32, incr: u32) -> Result<(), String> {
    let mut v = u64::from(start).wrapping_mul(u64::from(mult));
    let mut buf = [0u8; 100];
    for _ in 0..count {
        let n1 = put_varint(&mut buf, v);
        if !(1..=9).contains(&n1) {
            return Err(format!(
                "putVarint returned {n1} - should be between 1 and 9"
            ));
        }
        let (out, n2) = get_varint(&buf);
        if n1 != n2 {
            return Err(format!(
                "putVarint returned {n1} and getVarint returned {n2}"
            ));
        }
        if v != out {
            return Err(format!("Wrote {v:#018x} and got back {out:#018x}"));
        }
        if v & 0xffff_ffff == v {
            let (out32, n3) = get_varint32(&buf);
            if n1 != n3 {
                return Err(format!(
                    "putVarint returned {n1} and GetVarint32 returned {n3}"
                ));
            }
            if v != u64::from(out32) {
                return Err(format!(
                    "Wrote {v:#018x} and got back {out32:#018x} from GetVarint32"
                ));
            }
        }
        v = v.wrapping_add(u64::from(incr));
    }
    Ok(())
}

#[test]
fn varint_1() {
    let mut cnt = 0;
    for start in [0u32, 100, 10000, 1000000, 0x10000000] {
        for mult in [
            1u32, 0x10, 0x100, 0x1000, 0x10000, 0x100000, 0x1000000, 0x10000000,
        ] {
            for incr in [1u32, 500, 10000, 50000000] {
                cnt += 1;
                if let Err(e) = btree_varint_test(start, mult, 5000, incr) {
                    panic!("varint-1.{cnt}: {e}");
                }
            }
        }
    }
    assert_eq!(cnt, 160);
}
