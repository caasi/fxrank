//! The ranked output over the committed fixtures is the product, so it is pinned
//! here. A reviewer reads the snapshot diff and sees which function moved and by
//! how much. Do not snapshot `crates/`: it changes with every source edit.

use assert_cmd::Command;

/// Scan as a user does from the workspace root, so that the `path` fields in the
/// snapshot are the same relative paths that a user sees.
fn scan_snapshot(name: &str, args: &[&str]) {
    let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
    let output = Command::cargo_bin("fxrank")
        .expect("binary exists")
        .current_dir(root)
        .arg("scan")
        .args(args)
        .output()
        .expect("process ran");
    assert!(output.status.success(), "scan {name} failed");
    let json: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("scan output is JSON");
    // Pretty-printed so that a diff shows one field per line. serde_json sorts
    // object keys; the values and the hotspot order are the tool's own.
    let pretty = serde_json::to_string_pretty(&json).expect("re-serialize");
    insta::assert_snapshot!(format!("dogfood_{name}"), pretty);
}

#[test]
fn rust_fixtures() {
    scan_snapshot("rust", &["crates/fxrank-lang-rust/tests/fixtures/"]);
}

#[test]
fn ts_fixtures() {
    scan_snapshot("ts", &["crates/fxrank-lang-ts/tests/fixtures/"]);
}

/// `--include-tests`: the Python test-skip treats every file under a `tests/`
/// directory as test code, so the default scan of these fixtures is empty.
#[test]
fn python_fixtures() {
    scan_snapshot(
        "python",
        &[
            "crates/fxrank-lang-python/tests/fixtures/",
            "--include-tests",
        ],
    );
}

#[test]
fn shell_fixtures() {
    scan_snapshot("shell", &["crates/fxrank-lang-shell/tests/fixtures/"]);
}
