//! The ranked output over the committed fixtures is the product, so it is pinned
//! here. A reviewer reads the snapshot diff and sees which function moved and by
//! how much. Do not snapshot `crates/`: it changes with every source edit.

use assert_cmd::Command;
use std::path::Path;

/// Every file under `dir`, relative to `root`, sorted. This is the list that
/// `git ls-files <dir>` gives a user.
fn list_files(root: &Path, dir: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![root.join(dir)];
    while let Some(d) = stack.pop() {
        for entry in std::fs::read_dir(&d).expect("read fixture dir") {
            let path = entry.expect("dir entry").path();
            if path.is_dir() {
                stack.push(path);
            } else {
                let rel = path.strip_prefix(root).expect("under root");
                out.push(rel.to_string_lossy().into_owned());
            }
        }
    }
    out.sort();
    out
}

/// Scan the fixture files as a user does from the workspace root, with the list on stdin.
fn scan_snapshot(name: &str, dir: &str, extra: &[&str]) {
    let root = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."));
    let list = list_files(root, dir).join("\n");
    let output = Command::cargo_bin("fxrank")
        .expect("binary exists")
        .current_dir(root)
        .args(["scan", "--files-from", "-"])
        .args(extra)
        .write_stdin(list)
        .output()
        .expect("process ran");
    assert!(output.status.success(), "scan {name} failed");
    let json: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("scan output is JSON");
    // Pretty-printed so that a diff shows one field per line. serde_json sorts
    // object keys; the values and the hotspot order are the tool's own.
    let pretty = serde_json::to_string_pretty(&json).expect("re-serialize");
    // The output paths are absolute. Without the root of this checkout, the snapshot is
    // the same on each machine.
    let prefix = format!("{}/", root.canonicalize().expect("root").display());
    let pretty = pretty.replace(&prefix, "");
    insta::assert_snapshot!(format!("dogfood_{name}"), pretty);
}

#[test]
fn rust_fixtures() {
    scan_snapshot("rust", "crates/fxrank-lang-rust/tests/fixtures", &[]);
}

#[test]
fn ts_fixtures() {
    scan_snapshot("ts", "crates/fxrank-lang-ts/tests/fixtures", &[]);
}

#[test]
fn python_fixtures() {
    scan_snapshot("python", "crates/fxrank-lang-python/tests/fixtures", &[]);
}

#[test]
fn shell_fixtures() {
    scan_snapshot("shell", "crates/fxrank-lang-shell/tests/fixtures", &[]);
}
