//! The C interface from C: `tests/c/capi_test.c`, compiled against
//! `include/sqlite3.h` and linked with this crate's shared library, must
//! print what it prints when linked with C SQLite
//! (`tests/data/capi.expected`, made by `tools/capi/record.sh`).
//!
//! Needs a C compiler (`$CC`, else `cc`); Unix only.

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::Command;

/// The directory holding the library: the parent of the test's `deps/`.
fn lib_dir() -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    exe.parent().and_then(Path::parent).unwrap().to_path_buf()
}

/// Build the C library (`cargo test` builds only the Rust library of this
/// crate, not its static and shared libraries), with the test's profile,
/// into the same target directory.
fn build_c_library(libs: &Path) {
    let mut cmd = Command::new(env!("CARGO"));
    cmd.args(["build", "--quiet", "-p", "sqlite3-capi"]);
    if libs.file_name().is_some_and(|n| n == "release") {
        cmd.arg("--release");
    }
    if let Some(target) = libs.parent() {
        cmd.env("CARGO_TARGET_DIR", target);
    }
    let st = cmd.status().expect("running cargo");
    assert!(st.success(), "cargo build -p sqlite3-capi failed");
}

#[test]
fn c_program_matches_c_sqlite() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let libs = lib_dir();
    build_c_library(&libs);
    let tmp = std::env::temp_dir().join(format!("capi-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(tmp.join("d")).unwrap();
    let exe = tmp.join("capi_test");
    let cc = std::env::var("CC").unwrap_or_else(|_| "cc".into());
    let out = Command::new(&cc)
        .arg("-Wall")
        .arg("-Werror")
        .arg("-I")
        .arg(root.join("include"))
        .arg("-o")
        .arg(&exe)
        .arg(root.join("tests/c/capi_test.c"))
        .arg("-L")
        .arg(&libs)
        .arg("-lsqlite3_capi")
        .arg(format!("-Wl,-rpath,{}", libs.display()))
        .output()
        .expect("a C compiler (set CC)");
    assert!(
        out.status.success(),
        "compiling the C test failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let run = Command::new(&exe).arg(tmp.join("d")).output().unwrap();
    assert!(
        run.status.success(),
        "the C test failed:\n{}",
        String::from_utf8_lossy(&run.stderr)
    );
    let got = String::from_utf8_lossy(&run.stdout).into_owned();
    let want = std::fs::read_to_string(root.join("tests/data/capi.expected")).unwrap();
    let _ = std::fs::remove_dir_all(&tmp);
    if got != want {
        let (g, w): (Vec<&str>, Vec<&str>) = (got.lines().collect(), want.lines().collect());
        let i = g
            .iter()
            .zip(&w)
            .position(|(a, b)| a != b)
            .unwrap_or(g.len().min(w.len()));
        panic!(
            "first difference at line {}:\n  port: {:?}\n     C: {:?}",
            i + 1,
            g.get(i),
            w.get(i)
        );
    }
}
