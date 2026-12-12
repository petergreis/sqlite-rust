//! Replay logs recorded with `tools/tcltest/server.c` on the port:
//! `tclreplay LOG...` runs each in `/tmp/sqlite-tcltest/<name>` and prints
//! how far it matched.

fn main() {
    for path in std::env::args().skip(1) {
        let name = std::path::Path::new(&path)
            .file_stem()
            .map(|s| s.to_string_lossy().trim_end_matches(".log").to_string())
            .unwrap_or_default();
        let data = std::fs::read(&path).expect("read the log");
        let data = if path.ends_with(".gz") {
            tcltest::inflate::gunzip(&data).expect("gunzip")
        } else {
            data
        };
        let r = tcltest::replay_in_dir(&name, &data);
        match r.mismatch {
            None => println!("{name}: ok ({} frames)", r.total),
            Some(m) => println!("{name}: {}/{} frames, {m}", r.matched, r.total),
        }
    }
}
