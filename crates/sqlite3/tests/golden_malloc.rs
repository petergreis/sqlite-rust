//! Compares the `malloc.c` port with the C code: memory accounting and the
//! soft and hard heap limits, step by step over random scenarios.
//!
//! The counters and limits are process-wide, so this file is its own test
//! binary with a single test.

mod common;
use common::{records, Mismatches};
use sqlite3::malloc::{hard_heap_limit64, heap_nearly_full, soft_heap_limit64, Charge};
use sqlite3::status::{status64, StatusOp};

#[test]
fn heap_accounting_matches_c() {
    let mut m = Mismatches::default();
    let mut live: Vec<Charge> = Vec::new();
    // Set when Rust's live allocations no longer line up with C's; the
    // rest of that scenario is skipped (it has already been reported).
    let mut diverged = false;
    for (i, r) in records("malloc.txt").into_iter().enumerate() {
        let step = i + 1;
        match r[0].as_str() {
            "begin" => {
                assert!(live.is_empty());
                diverged = false;
                continue;
            }
            "end" => {
                live.clear();
                hard_heap_limit64(0);
                soft_heap_limit64(0);
                status64(StatusOp::MemoryUsed, true);
                status64(StatusOp::MallocSize, true);
                continue;
            }
            _ if diverged => continue,
            _ => {}
        }
        let bar = r.iter().position(|x| x == "|").expect("separator");
        let (op, state) = (&r[..bar], &r[bar + 1..]);
        if matches!(op[0].as_str(), "F" | "R") && op[1].parse::<usize>().unwrap() >= live.len() {
            diverged = true;
            m.check(false, || {
                format!(
                    "line {step}: {op:?} refers to an allocation that failed in Rust but not in C"
                )
            });
            continue;
        }
        let ok = match op[0].as_str() {
            "M" => {
                let n: i64 = op[1].parse().unwrap();
                let want: i32 = op[2].parse().unwrap();
                let c = Charge::new(n as u64);
                let got = i32::from(c.is_ok());
                if let Ok(c) = c {
                    if live.len() < 64 {
                        live.push(c);
                    }
                }
                got == want
            }
            "F" => {
                live.swap_remove(op[1].parse().unwrap());
                true
            }
            "R" => {
                let i: usize = op[1].parse().unwrap();
                let n: u64 = op[2].parse().unwrap();
                let want: i32 = op[3].parse().unwrap();
                i32::from(live[i].resize(n).is_ok()) == want
            }
            "S" => soft_heap_limit64(op[1].parse().unwrap()) == op[2].parse::<i64>().unwrap(),
            "H" => hard_heap_limit64(op[1].parse().unwrap()) == op[2].parse::<i64>().unwrap(),
            other => panic!("unknown op {other}"),
        };
        let (cur, hw) = status64(StatusOp::MemoryUsed, false);
        let nf = i32::from(heap_nearly_full());
        let want: Vec<i64> = state.iter().map(|x| x.parse().unwrap()).collect();
        m.check(ok && [cur, hw, i64::from(nf)] == want[..], || {
            format!("line {step}: {op:?} -> ok={ok} used={cur} highwater={hw} nearly_full={nf}; C: {state:?}")
        });
    }
    m.finish("malloc accounting");
}
