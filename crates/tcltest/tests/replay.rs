//! The TCL test suite, recorded with the C library (`tools/tcltest`), replayed
//! on the port.  Each log in `logs/` must replay to its end, except those
//! in `known_differences.txt`, which must get at least as far as the
//! number of frames listed there (so a fix shows up as progress, and a
//! regression as a failure).
//!
//! A few logs read the recording machine itself (the root directory, a
//! file created at `/` as root).  With `TCLTEST_OTHER_MACHINE` set (CI
//! does), `machine_dependent.txt` adds them to the known differences, and
//! off Linux `machine_dependent_no_tmpfile.txt` those whose random values
//! depend on how temporary files are made.

use std::collections::BTreeMap;
use std::path::Path;

#[test]
fn tcl_suite() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    // (Linux has O_TMPFILE, like the machine the logs were recorded on.)
    let mut machine_lists = vec!["machine_dependent.txt"];
    if !cfg!(any(target_os = "linux", target_os = "android")) {
        machine_lists.push("machine_dependent_no_tmpfile.txt");
    }
    let machine: Vec<String> = machine_lists
        .iter()
        .map(|f| std::fs::read_to_string(root.join(f)).unwrap_or_default())
        .collect::<Vec<_>>()
        .join("\n")
        .lines()
        .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
        .filter_map(|l| l.split_whitespace().next().map(str::to_string))
        .collect();
    let mut lists = vec!["known_differences.txt"];
    if std::env::var_os("TCLTEST_OTHER_MACHINE").is_some() {
        lists.extend(machine_lists.iter().copied());
    }
    let known: BTreeMap<String, usize> = lists
        .iter()
        .map(|f| std::fs::read_to_string(root.join(f)).unwrap_or_default())
        .collect::<Vec<_>>()
        .join("\n")
        .lines()
        .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
        .filter_map(|l| {
            let mut w = l.split_whitespace();
            Some((w.next()?.to_string(), w.next()?.parse().ok()?))
        })
        .collect();
    let mut logs: Vec<_> = std::fs::read_dir(root.join("logs"))
        .expect("the logs directory")
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.to_string_lossy().ends_with(".log.gz"))
        .collect();
    logs.sort();
    let only = std::env::var("TCLTEST_ONLY").ok();
    let mut failures = Vec::new();
    let mut progress = Vec::new();
    let mut n_ok = 0;
    for path in &logs {
        let name = path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .trim_end_matches(".log.gz")
            .to_string();
        if only
            .as_ref()
            .is_some_and(|o| !o.split(',').any(|x| x == name))
        {
            continue;
        }
        let data = tcltest::inflate::gunzip(&std::fs::read(path).unwrap()).unwrap();
        let r = tcltest::replay_in_dir(&name, &data);
        match (r.mismatch, known.get(&name)) {
            (None, None) => n_ok += 1,
            (None, Some(_)) if machine.contains(&name) => n_ok += 1,
            (None, Some(_)) => {
                n_ok += 1;
                progress.push(format!(
                    "{name}: now replays to the end; remove it from known_differences.txt"
                ));
            }
            (Some(_), Some(&k)) if r.matched >= k => {
                if r.matched > k {
                    progress.push(format!("{name}: {} frames now (was {k})", r.matched));
                }
            }
            (Some(m), k) => failures.push(format!(
                "{name}: {}/{} frames{}\n  {m}",
                r.matched,
                r.total,
                k.map_or(String::new(), |k| format!(" (listed as {k})"))
            )),
        }
    }
    for p in &progress {
        println!("{p}");
    }
    println!("{n_ok} of {} logs replay to the end", logs.len());
    assert!(
        failures.is_empty(),
        "{} logs differ from C:\n{}",
        failures.len(),
        failures.join("\n")
    );
}
