use assert_cmd::Command;
use std::io::Write;
use tempfile::TempDir;

fn fxrank() -> Command {
    Command::cargo_bin("fxrank").expect("binary exists")
}

/// A `--files-from -` list of every file under `dir` (recursive, sorted).
fn file_list(dir: &std::path::Path) -> String {
    fn walk(d: &std::path::Path, out: &mut Vec<String>) {
        for e in std::fs::read_dir(d).expect("read dir") {
            let p = e.expect("entry").path();
            if p.is_dir() {
                walk(&p, out);
            } else {
                out.push(p.to_string_lossy().into_owned());
            }
        }
    }
    let mut files = Vec::new();
    walk(dir, &mut files);
    files.sort();
    files.join("\n")
}

/// Helper: run `fxrank scan` with the given stdin text, assert success, and
/// return the parsed JSON value.
fn scan_stdin(input: &str) -> serde_json::Value {
    let output = fxrank()
        .arg("scan")
        .write_stdin(input)
        .output()
        .expect("process ran");
    assert!(
        output.status.success(),
        "exit was not 0; stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("utf-8 stdout");
    // Compact JSON = exactly one non-empty line
    let lines: Vec<&str> = stdout.lines().filter(|l| !l.trim().is_empty()).collect();
    assert_eq!(
        lines.len(),
        1,
        "expected exactly one JSON line, got: {stdout:?}"
    );
    serde_json::from_str(lines[0]).expect("valid JSON")
}

// ── Test 1: stdin with a Rust function → one JSON line containing "hotspots" ──

#[test]
fn stdin_produces_one_line_json_with_hotspots() {
    let json = scan_stdin("fn my_fn() { println!(\"x\"); }");
    assert!(
        json.get("hotspots").is_some(),
        "missing 'hotspots' key in: {json}"
    );
}

// ── Test 2: stdin → scope.input is ["stdin"] ──

#[test]
fn stdin_scope_input_is_stdin() {
    let json = scan_stdin("fn f() {}");
    assert_eq!(
        json["scope"]["input"],
        serde_json::json!(["stdin"]),
        "scope.input should be [\"stdin\"]"
    );
}

// ── Test 3: scan <file> → JSON with a hotspot for the function ──

#[test]
fn file_path_produces_hotspot_for_function() {
    let mut tmp = std::env::temp_dir();
    tmp.push("fxrank_test_file.rs");
    {
        let mut f = std::fs::File::create(&tmp).expect("create temp file");
        writeln!(f, "fn my_fn() {{ println!(\"hello\"); }}").expect("write");
    }

    let output = fxrank()
        .arg("scan")
        .arg(&tmp)
        .output()
        .expect("process ran");

    std::fs::remove_file(&tmp).ok();

    assert!(
        output.status.success(),
        "exit was not 0; stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("utf-8");
    let lines: Vec<&str> = stdout.lines().filter(|l| !l.trim().is_empty()).collect();
    assert_eq!(lines.len(), 1, "expected one JSON line");
    let json: serde_json::Value = serde_json::from_str(lines[0]).expect("valid JSON");
    assert!(
        json["hotspots"].is_array(),
        "missing hotspots array: {json}"
    );
    // The function should appear as a hotspot
    let hotspots = json["hotspots"].as_array().unwrap();
    assert!(
        !hotspots.is_empty(),
        "expected at least one hotspot for fn my_fn()"
    );
}

// ── Test 4: a directory path is an error ──

#[test]
fn a_directory_argument_is_an_error_that_names_the_file_list_form() {
    let dir = TempDir::new().expect("tempdir");
    std::fs::write(dir.path().join("a.rs"), "fn a() {}\n").unwrap();
    let output = fxrank()
        .arg("scan")
        .arg(dir.path())
        .output()
        .expect("process ran");
    assert!(!output.status.success());
    let json: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("error output is JSON");
    let msg = json["error"].as_str().expect("error string");
    assert!(msg.contains("is a directory"), "{msg}");
    assert!(msg.contains("--files-from -"), "{msg}");
    // Without it, git puts a path outside ASCII in quotes, and the list skips that path.
    assert!(msg.contains("core.quotePath=false"), "{msg}");
}

#[cfg(unix)]
#[test]
fn a_named_path_that_is_not_a_file_or_a_directory_is_not_called_a_directory() {
    // `/dev/null` stands in for a FIFO such as `<(cat a.rs)`.
    let output = fxrank()
        .args(["scan", "/dev/null"])
        .output()
        .expect("process ran");
    assert!(!output.status.success());
    let json: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("error output is JSON");
    let msg = json["error"].as_str().expect("error string");
    assert!(msg.contains("not a regular file"), "{msg}");
    assert!(!msg.contains("directory"), "{msg}");
}

// ── Test 5: non-existent path → non-zero exit + JSON error object ──

#[test]
fn nonexistent_path_exits_nonzero_with_json_error() {
    let output = fxrank()
        .arg("scan")
        .arg("/nonexistent/path/that/does/not/exist.rs")
        .output()
        .expect("process ran");

    assert!(
        !output.status.success(),
        "expected non-zero exit for missing path"
    );
    // Error object goes to stdout so agents can parse it
    let stdout = String::from_utf8(output.stdout).expect("utf-8");
    assert!(
        !stdout.trim().is_empty(),
        "expected JSON error on stdout, got nothing"
    );
    let json: serde_json::Value =
        serde_json::from_str(stdout.trim()).expect("expected JSON error object");
    assert!(
        json.get("error").is_some(),
        "expected 'error' key in JSON: {json}"
    );
}

// ── Test 7: dogfood — scan the fxrank crates themselves ──

#[test]
fn dogfoods_the_fxrank_crates() {
    // CARGO_MANIFEST_DIR is crates/fxrank-cli, so ".." is crates/
    let crates_dir = concat!(env!("CARGO_MANIFEST_DIR"), "/..");
    let output = fxrank()
        .arg("scan")
        .args(["--files-from", "-"])
        .write_stdin(file_list(std::path::Path::new(crates_dir)))
        .output()
        .expect("process ran");

    assert!(
        output.status.success(),
        "fxrank scan over own crates/ failed; stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("utf-8 stdout");
    let json: serde_json::Value =
        serde_json::from_str(stdout.trim()).expect("fxrank output should be valid JSON");
    let hotspots = json["hotspots"]
        .as_array()
        .expect("hotspots should be an array");
    assert!(
        !hotspots.is_empty(),
        "fxrank should find hotspots in its own crates, got empty array"
    );
}

// ── Test 9: --include-tests flag controls test-code skipping ──

#[test]
fn scan_skips_tests_by_default_and_include_tests_keeps_them() {
    let mut tmp = std::env::temp_dir();
    tmp.push(format!("fxrank_skip_tests_{}_a.rs", std::process::id()));
    {
        let mut f = std::fs::File::create(&tmp).expect("create temp file");
        f.write_all(
            b"fn prod() { let _ = std::fs::read(\"a\"); }\n\
              #[cfg(test)] mod tests { #[test] fn t() { let _ = std::fs::read(\"b\"); } }",
        )
        .expect("write");
    }

    // default: test module is skipped; skipped_tests >= 1; symbol "t" not in hotspots
    let out = fxrank()
        .arg("scan")
        .arg(&tmp)
        .output()
        .expect("process ran");
    std::fs::remove_file(&tmp).ok();

    assert!(
        out.status.success(),
        "exit non-zero; stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8(out.stdout).expect("utf-8");
    let j: serde_json::Value = serde_json::from_str(stdout.trim()).expect("valid JSON");
    assert!(
        j["scope"]["skipped_tests"].as_u64().unwrap_or(0) >= 1,
        "expected skipped_tests >= 1 by default, got: {j}"
    );
    assert!(
        !j["hotspots"]
            .as_array()
            .unwrap()
            .iter()
            .any(|h| h["symbol"] == "t"),
        "test fn 't' should not appear in hotspots by default"
    );

    // --include-tests: test fn is included; skipped_tests == 0; symbol "t" in hotspots
    let mut tmp2 = std::env::temp_dir();
    tmp2.push(format!("fxrank_skip_tests_{}_b.rs", std::process::id()));
    {
        let mut f = std::fs::File::create(&tmp2).expect("create temp file");
        f.write_all(
            b"fn prod() { let _ = std::fs::read(\"a\"); }\n\
              #[cfg(test)] mod tests { #[test] fn t() { let _ = std::fs::read(\"b\"); } }",
        )
        .expect("write");
    }

    let out2 = fxrank()
        .arg("scan")
        .arg(&tmp2)
        .arg("--include-tests")
        .output()
        .expect("process ran");
    std::fs::remove_file(&tmp2).ok();

    assert!(
        out2.status.success(),
        "exit non-zero with --include-tests; stderr: {}",
        String::from_utf8_lossy(&out2.stderr)
    );
    let stdout2 = String::from_utf8(out2.stdout).expect("utf-8");
    let j2: serde_json::Value = serde_json::from_str(stdout2.trim()).expect("valid JSON");
    assert_eq!(
        j2["scope"]["skipped_tests"].as_u64(),
        Some(0),
        "expected skipped_tests == 0 with --include-tests, got: {j2}"
    );
    assert!(
        j2["hotspots"]
            .as_array()
            .unwrap()
            .iter()
            .any(|h| h["symbol"] == "t"),
        "test fn 't' should appear in hotspots with --include-tests"
    );
}

// ── Test 10: stdin with --lang ts → TS frontend, one function counted ──

#[test]
fn cli_scans_ts_fragment_from_stdin() {
    use assert_cmd::Command;
    let mut cmd = Command::cargo_bin("fxrank").unwrap();
    let assert = cmd
        .args(["scan", "--lang", "ts", "-"])
        .write_stdin("function f(): void {}\n")
        .assert()
        .success();
    let json: serde_json::Value = serde_json::from_slice(&assert.get_output().stdout).unwrap();
    assert_eq!(json["scope"]["functions"], 1);
}

// ── Test 12 (Task 7): TS async fn with fetch → hotspot with max_class 7 ──

#[test]
fn cli_ts_async_fetch_yields_class7_hotspot() {
    let src = "async function load(): Promise<string> {\n\
               const r = await fetch('https://x');\n\
               console.log('done');\n\
               return r.text();\n\
               }\n";
    let mut cmd = Command::cargo_bin("fxrank").unwrap();
    let assert = cmd
        .args(["scan", "--lang", "ts", "-"])
        .write_stdin(src)
        .assert()
        .success();
    let json: serde_json::Value =
        serde_json::from_slice(&assert.get_output().stdout).expect("valid JSON");
    let hotspots = json["hotspots"].as_array().expect("hotspots array");
    let load = hotspots
        .iter()
        .find(|h| h["symbol"].as_str() == Some("load"))
        .expect("hotspot for 'load' not found");
    assert_eq!(
        load["max_class"].as_u64(),
        Some(7),
        "load() should have max_class 7 (net.fs.db from fetch)"
    );
    assert!(
        load["own_score"].as_f64().unwrap_or(0.0) >= 21.0,
        "own_score should be >= 21.0 (weight_for_class(7) == 21)"
    );
    assert_eq!(
        load["async_boundary"].as_bool(),
        Some(true),
        "load() should be an async boundary"
    );
    let effects = load["effects"].as_array().expect("effects array");
    assert!(
        !effects.is_empty(),
        "load() should have detected effects, got none"
    );
}

// ── Test 11: stdin WITHOUT --lang stays Rust (back-compat) ──

#[test]
fn cli_stdin_without_lang_is_rust() {
    // A Rust fn body parses as Rust; the same text is not valid TS, so if the
    // back-compat default ever flipped to TS this would error or miscount.
    let json = scan_stdin("fn r() { println!(\"x\"); }");
    assert_eq!(
        json["scope"]["functions"], 1,
        "stdin without --lang should parse as Rust"
    );
    assert!(
        json.get("hotspots").is_some(),
        "missing 'hotspots' key in: {json}"
    );
}

// ── Test 13: --lang on a real path → error (only valid for stdin) ──

#[test]
fn lang_flag_on_file_path_is_rejected() {
    let mut tmp = std::env::temp_dir();
    tmp.push(format!("fxrank_lang_on_path_{}.rs", std::process::id()));
    std::fs::write(&tmp, "fn f() {}").expect("write temp file");

    let output = fxrank()
        .args(["scan", "--lang", "ts"])
        .arg(&tmp)
        .output()
        .expect("process ran");

    std::fs::remove_file(&tmp).ok();

    assert!(
        !output.status.success(),
        "expected non-zero exit when --lang is combined with a file path"
    );
    let stdout = String::from_utf8(output.stdout).expect("utf-8");
    let json: serde_json::Value =
        serde_json::from_str(stdout.trim()).expect("expected JSON error object on stdout");
    let error_msg = json["error"].as_str().unwrap_or("");
    assert!(
        error_msg.contains("--lang is only valid when reading from stdin"),
        "error message should mention stdin restriction; got: {error_msg:?}"
    );
}

#[test]
fn lang_flag_on_directory_path_is_rejected() {
    let dir = std::env::temp_dir().join(format!("fxrank_lang_on_dir_{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create dir");

    let output = fxrank()
        .args(["scan", "--lang", "ts"])
        .arg(&dir)
        .output()
        .expect("process ran");

    std::fs::remove_dir_all(&dir).ok();

    assert!(
        !output.status.success(),
        "expected non-zero exit when --lang is combined with a directory path"
    );
    let stdout = String::from_utf8(output.stdout).expect("utf-8");
    let json: serde_json::Value =
        serde_json::from_str(stdout.trim()).expect("expected JSON error object on stdout");
    let error_msg = json["error"].as_str().unwrap_or("");
    assert!(
        error_msg.contains("--lang is only valid when reading from stdin"),
        "error message should mention stdin restriction; got: {error_msg:?}"
    );
}

// ── Test 6: --limit 1 on ≥2 functions → hotspots length 1, summary over all ──

#[test]
fn limit_truncates_hotspots_but_summary_covers_all() {
    // Two distinct functions so we can verify summary.functions reflects both
    let src = r#"
fn alpha() { println!("a"); }
fn beta()  { println!("b"); }
"#;
    let mut tmp = std::env::temp_dir();
    tmp.push("fxrank_test_limit.rs");
    {
        let mut f = std::fs::File::create(&tmp).expect("create");
        f.write_all(src.as_bytes()).expect("write");
    }

    let output = fxrank()
        .arg("scan")
        .arg(&tmp)
        .arg("--limit")
        .arg("1")
        .output()
        .expect("process ran");

    std::fs::remove_file(&tmp).ok();

    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("utf-8");
    let lines: Vec<&str> = stdout.lines().filter(|l| !l.trim().is_empty()).collect();
    assert_eq!(lines.len(), 1);
    let json: serde_json::Value = serde_json::from_str(lines[0]).expect("valid JSON");

    let hotspots = json["hotspots"].as_array().expect("hotspots array");
    assert_eq!(hotspots.len(), 1, "limit 1 should give exactly 1 hotspot");

    // scope.functions should reflect the total parsed (≥ 2)
    let functions_count = json["scope"]["functions"].as_u64().unwrap_or(0);
    assert!(
        functions_count >= 2,
        "scope.functions should be ≥ 2 (all functions), got {functions_count}"
    );
}

// ── Task 12: scan --lang python - → hotspot for the function ──

#[test]
fn scans_python_stdin_fragment() {
    let mut cmd = Command::cargo_bin("fxrank").unwrap();
    cmd.args(["scan", "--lang", "python", "-"])
        .write_stdin("def f():\n    pass\n")
        .assert()
        .success()
        // Report has scope/summary/hotspots/diagnostics (model.rs) — NO "language" field
        .stdout(predicates::str::contains("\"hotspots\""))
        .stdout(predicates::str::contains("\"symbol\":\"f\""));
}

// ── Task 3 (Plan 5): --project/-p flag wires tsconfig paths into the TS frontend ──

/// With `--project <dir>`, an `@/`-imported callee's effect is inherited by the caller.
/// Without `--project`, the same `@/` import is opaque (FirstPartyOutOfScope reach).
#[test]
#[cfg(feature = "ts")]
fn project_flag_resolves_ts_alias_import() {
    let tmp = TempDir::new().expect("tmp");
    let root = tmp.path();

    // src/helper.ts — does fetch() (net.fs.db, class 7)
    let src = root.join("src");
    std::fs::create_dir_all(&src).expect("mkdir src");
    std::fs::write(
        src.join("helper.ts"),
        "export function helper() { fetch('x'); }\n",
    )
    .expect("write helper.ts");

    // src/caller.ts — imports helper via @/ alias
    std::fs::write(
        src.join("caller.ts"),
        "import { helper } from '@/helper';\nexport function caller() { helper(); }\n",
    )
    .expect("write caller.ts");

    // tsconfig.json at root: @/* → ./src/*
    std::fs::write(
        root.join("tsconfig.json"),
        r#"{"compilerOptions":{"paths":{"@/*":["./src/*"]}}}"#,
    )
    .expect("write tsconfig.json");

    // --- WITH --project: alias resolves → caller inherits helper's class-7 IO ---
    let out_with = fxrank()
        .arg("scan")
        .args(["--files-from", "-"])
        .write_stdin(file_list(root))
        .arg("--project")
        .arg(root)
        .output()
        .expect("ran");
    assert!(
        out_with.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out_with.stderr)
    );
    let j_with: serde_json::Value = serde_json::from_slice(&out_with.stdout).expect("valid JSON");

    let caller_with = j_with["hotspots"]
        .as_array()
        .expect("hotspots array")
        .iter()
        .find(|h| h["symbol"].as_str() == Some("caller"))
        .expect("caller hotspot present")
        .clone();

    // With --project, caller should inherit helper's class-7 IO via propagation.
    // At minimum: no FirstPartyOutOfScope reach for @/helper (it resolved).
    let reaches_with = caller_with["external_reaches"].as_array();
    let opaque_alias = reaches_with.map(|rs| {
        rs.iter().any(|r| {
            r["specifier"]
                .as_str()
                .map(|s| s.starts_with('@'))
                .unwrap_or(false)
        })
    });
    assert!(
        !opaque_alias.unwrap_or(false),
        "with --project, @/helper must NOT appear as an opaque external reach; \
         caller hotspot: {caller_with}"
    );
    // And caller.propagated_max_class should reflect helper's class 7.
    assert_eq!(
        caller_with["propagated_max_class"].as_u64(),
        Some(7),
        "with --project, caller must inherit helper's class-7 IO via propagation; \
         caller hotspot: {caller_with}"
    );

    // --- WITHOUT --project: alias stays opaque → caller does NOT inherit class-7 IO ---
    let out_no = fxrank()
        .arg("scan")
        .args(["--files-from", "-"])
        .write_stdin(file_list(root))
        .output()
        .expect("ran");
    assert!(
        out_no.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out_no.stderr)
    );
    let j_no: serde_json::Value = serde_json::from_slice(&out_no.stdout).expect("valid JSON");

    let caller_no = j_no["hotspots"]
        .as_array()
        .expect("hotspots array")
        .iter()
        .find(|h| h["symbol"].as_str() == Some("caller"))
        .expect("caller hotspot present")
        .clone();

    // Without --project, @/helper stays unresolved → propagated_max_class stays at own (< 7).
    assert!(
        caller_no["propagated_max_class"].as_u64().unwrap_or(99) < 7,
        "without --project, caller must NOT inherit helper's class-7 IO \
         (alias unresolved); caller hotspot: {caller_no}"
    );
}

/// --project accepts a file path (tsconfig.json) directly, not just a directory.
#[test]
#[cfg(feature = "ts")]
fn project_flag_accepts_tsconfig_file_path() {
    let tmp = TempDir::new().expect("tmp");
    let root = tmp.path();

    let src = root.join("src");
    std::fs::create_dir_all(&src).expect("mkdir src");
    std::fs::write(
        src.join("helper.ts"),
        "export function helper() { fetch('x'); }\n",
    )
    .expect("write helper.ts");
    std::fs::write(
        src.join("caller.ts"),
        "import { helper } from '@/helper';\nexport function caller() { helper(); }\n",
    )
    .expect("write caller.ts");

    let tsconfig_path = root.join("tsconfig.json");
    std::fs::write(
        &tsconfig_path,
        r#"{"compilerOptions":{"paths":{"@/*":["./src/*"]}}}"#,
    )
    .expect("write tsconfig.json");

    // Pass the FILE path to --project (not just the dir)
    let out = fxrank()
        .arg("scan")
        .args(["--files-from", "-"])
        .write_stdin(file_list(root))
        .arg("-p") // short form
        .arg(&tsconfig_path)
        .output()
        .expect("ran");
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let j: serde_json::Value = serde_json::from_slice(&out.stdout).expect("valid JSON");
    let caller = j["hotspots"]
        .as_array()
        .expect("hotspots array")
        .iter()
        .find(|h| h["symbol"].as_str() == Some("caller"))
        .expect("caller hotspot present")
        .clone();
    assert_eq!(
        caller["propagated_max_class"].as_u64(),
        Some(7),
        "--project with explicit tsconfig.json file path must resolve aliases; \
         caller hotspot: {caller}"
    );
}

/// A bad tsconfig path → load error surfaces as a diagnostic (NOT a panic/exit failure).
/// Also verifies Bug 2 fix: scope.parsed == scope.files (the tsconfig error must NOT
/// decrement the parsed-source count; it is a config error, not a source parse failure).
#[test]
fn project_flag_bad_path_is_diagnostic_not_failure() {
    let tmp = TempDir::new().expect("tmp");
    let root = tmp.path();
    // A real TS file so there's something to scan
    std::fs::write(root.join("app.ts"), "export function app() { return 1; }\n")
        .expect("write app.ts");

    let out = fxrank()
        .arg("scan")
        .args(["--files-from", "-"])
        .write_stdin(file_list(root))
        .arg("--project")
        .arg("/nonexistent/tsconfig.json")
        .output()
        .expect("ran");
    // Must not crash — exit 0 with a diagnostic surfaced in the JSON.
    assert!(
        out.status.success(),
        "bad --project path must not cause non-zero exit; stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let j: serde_json::Value = serde_json::from_slice(&out.stdout).expect("valid JSON");
    // A diagnostic (parsed=false) must be present mentioning the failed tsconfig load.
    let diags = j["diagnostics"].as_array().expect("diagnostics array");
    assert!(
        !diags.is_empty(),
        "bad --project must produce a diagnostic; got: {j}"
    );
    // Bug 2 fix: the tsconfig load error must NOT reduce scope.parsed.
    // scope.parsed counts only scanned-source parse failures, never config-file errors.
    let files = j["scope"]["files"].as_u64().expect("scope.files");
    let parsed = j["scope"]["parsed"].as_u64().expect("scope.parsed");
    assert_eq!(
        parsed, files,
        "scope.parsed must equal scope.files — the tsconfig error must not decrement \
         the parsed-source count; files={files} parsed={parsed}; got: {j}"
    );
}

// ── Task 2 (#41): cross-dialect resolution — .tsx imports .ts, one module_map ──

/// A .tsx component importing a .ts util that does fetch. Before #41 the .tsx
/// and .ts landed in separate dialect module_maps → the import was opaque.
#[test]
#[cfg(feature = "ts")]
fn cross_dialect_tsx_imports_ts_resolves_via_cli() {
    // A .tsx component importing a .ts util that does fetch. Before #41 the .tsx
    // and .ts landed in separate dialect module_maps → the import was opaque.
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("app.tsx"),
        "import { load } from './util';\n\
         export function App() { load(); return (<div/>); }\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("util.ts"),
        "export function load() { return fetch('/u'); }\n",
    )
    .unwrap();

    let out = assert_cmd::Command::cargo_bin("fxrank")
        .unwrap()
        .arg("scan")
        .args(["--files-from", "-"])
        .write_stdin(file_list(dir.path()))
        .output()
        .unwrap();
    assert!(out.status.success());
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    // App (in app.tsx) must inherit util.ts's net effect across the dialect boundary:
    // its propagated_max_class reaches the net/fs/db class (7), not its own-body class.
    let app = report["hotspots"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["symbol"] == "App")
        .expect("App hotspot present");
    assert_eq!(
        app["propagated_max_class"].as_u64(),
        Some(7),
        ".tsx App must inherit .ts util's net effect across dialects"
    );
}

/// Regression for the fallback dialect: stdin has path "stdin" (no extension),
/// so its dialect must come from --lang via dispatch_ts's fallback_lang.
#[test]
#[cfg(feature = "ts")]
fn stdin_lang_tsx_still_parses() {
    // Regression for the fallback dialect: stdin has path "stdin" (no extension),
    // so its dialect must come from --lang via dispatch_ts's fallback_lang.
    let out = assert_cmd::Command::cargo_bin("fxrank")
        .unwrap()
        .args(["scan", "--lang", "tsx", "-"])
        .write_stdin("export function load() { return (<div/>); }\n")
        .output()
        .unwrap();
    assert!(out.status.success());
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    // No parse diagnostic for the stdin source → it parsed as Tsx.
    let diags = report["diagnostics"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(
        diags
            .iter()
            .all(|d| d["parsed"] != serde_json::json!(false)),
        "stdin --lang tsx must parse (no parse-failure diagnostic): {diags:?}"
    );
}

/// Bug 1 fix: --project on a Python-only (or Rust-only) scan must NOT emit a
/// tsconfig diagnostic even when the path is invalid.  The flag is documented
/// TS/JS-only; tsconfig loading must be skipped when there are no TS sources.
#[test]
fn project_flag_no_ts_sources_emits_no_tsconfig_diagnostic() {
    let tmp = TempDir::new().expect("tmp");
    let root = tmp.path();
    // Only a Python file — no TS sources
    std::fs::write(root.join("app.py"), "def f():\n    pass\n").expect("write app.py");

    let out = fxrank()
        .arg("scan")
        .args(["--files-from", "-"])
        .write_stdin(file_list(root))
        .arg("--project")
        .arg("/nonexistent/tsconfig.json")
        .output()
        .expect("ran");
    assert!(
        out.status.success(),
        "Python-only scan with bad --project must exit 0; stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let j: serde_json::Value = serde_json::from_slice(&out.stdout).expect("valid JSON");
    // No tsconfig diagnostic must appear — there are no TS files, so the flag is a no-op.
    let diags = j["diagnostics"].as_array().expect("diagnostics array");
    assert!(
        diags.is_empty(),
        "Python-only scan must NOT emit a tsconfig diagnostic when --project is given \
         but no TS files are present; got diagnostics: {diags:?}"
    );
}

// ── File-list input: positional files and `--files-from` ──

/// A two-file Rust project: `caller` in one file calls `helper`, which does IO, in the other.
fn write_two_file_project() -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    std::fs::write(
        dir.path().join("caller.rs"),
        "fn caller() {\n    helper();\n}\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("helper.rs"),
        "fn helper() {\n    std::fs::write(\"/tmp/x\", b\"y\").unwrap();\n}\n",
    )
    .unwrap();
    dir
}

/// Runs `fxrank scan <args>` in `dir` with `stdin`, asserts success, returns the JSON.
fn scan_in(dir: &std::path::Path, args: &[&str], stdin: &str) -> serde_json::Value {
    let output = fxrank()
        .current_dir(dir)
        .arg("scan")
        .args(args)
        .write_stdin(stdin)
        .output()
        .expect("process ran");
    let stdout = String::from_utf8(output.stdout).expect("utf-8 stdout");
    assert!(output.status.success(), "scan {args:?} failed: {stdout}");
    serde_json::from_str(stdout.trim()).expect("valid JSON")
}

/// The output path of `rel` under `dir`: the absolute path with no symlink.
fn abs(dir: &std::path::Path, rel: &str) -> String {
    let dir = dir.canonicalize().expect("canonical dir");
    dir.join(rel).to_string_lossy().into_owned()
}

fn hotspot<'a>(json: &'a serde_json::Value, symbol: &str) -> &'a serde_json::Value {
    json["hotspots"]
        .as_array()
        .expect("hotspots array")
        .iter()
        .find(|h| h["symbol"] == symbol)
        .unwrap_or_else(|| panic!("no hotspot {symbol} in {json}"))
}

#[test]
fn positional_files_resolve_across_each_other_and_are_roots() {
    let dir = write_two_file_project();
    let json = scan_in(dir.path(), &["caller.rs", "helper.rs"], "");
    let caller = hotspot(&json, "caller");
    assert_eq!(
        caller["propagated_max_class"], 7,
        "caller inherits helper's IO"
    );
    assert_eq!(caller["root"], true, "a positional file is a root");
    assert_eq!(
        json["scope"]["input"],
        serde_json::json!(["caller.rs", "helper.rs"])
    );
}

#[test]
fn files_from_list_resolves_across_files_as_context() {
    let dir = write_two_file_project();
    std::fs::write(dir.path().join("list.txt"), "caller.rs\n./helper.rs\n").unwrap();
    let json = scan_in(dir.path(), &["--files-from", "list.txt"], "");
    let caller = hotspot(&json, "caller");
    assert_eq!(
        caller["propagated_max_class"], 7,
        "caller inherits helper's IO"
    );
    assert_eq!(
        caller["root"], false,
        "a listed file is context, not a root"
    );
    assert_eq!(
        hotspot(&json, "helper")["path"],
        abs(dir.path(), "helper.rs")
    );
}

#[test]
fn a_path_named_two_ways_is_one_file_with_one_output_path() {
    let dir = write_two_file_project();
    std::fs::create_dir(dir.path().join("sub")).unwrap();
    std::fs::write(
        dir.path().join("sub/x.rs"),
        "fn x() {\n    std::fs::remove_file(\"/tmp/x\").unwrap();\n}\n",
    )
    .unwrap();
    let json = scan_in(
        dir.path(),
        &[".//caller.rs", "--files-from", "-"],
        "././helper.rs\nhelper.rs\nsub/./x.rs\nsub//x.rs\n",
    );
    assert_eq!(json["scope"]["files"], 3, "{json}");
    assert_eq!(
        hotspot(&json, "caller")["path"],
        abs(dir.path(), "caller.rs")
    );
    assert_eq!(hotspot(&json, "caller")["root"], true);
    assert_eq!(
        hotspot(&json, "helper")["path"],
        abs(dir.path(), "helper.rs")
    );
    assert_eq!(hotspot(&json, "x")["path"], abs(dir.path(), "sub/x.rs"));
}

#[cfg(unix)]
#[test]
fn a_file_named_through_a_symlink_or_a_parent_directory_is_one_file() {
    let dir = write_two_file_project();
    std::fs::create_dir(dir.path().join("sub")).unwrap();
    std::os::unix::fs::symlink(dir.path(), dir.path().join("link")).unwrap();
    let json = scan_in(
        &dir.path().join("sub"),
        &["../caller.rs", "--files-from", "-"],
        "../link/caller.rs\n../link/helper.rs\n../helper.rs\n",
    );
    assert_eq!(json["scope"]["files"], 2, "{json}");
    assert_eq!(
        hotspot(&json, "caller")["path"],
        abs(dir.path(), "caller.rs")
    );
    assert_eq!(hotspot(&json, "caller")["root"], true);
    assert_eq!(hotspot(&json, "caller")["propagated_max_class"], 7);
}

/// The module path of a Python file starts at the outermost package, also when the
/// scan runs inside that package and the paths do not name it.
#[test]
fn a_scan_inside_a_python_package_resolves_its_relative_imports() {
    let dir = TempDir::new().expect("tempdir");
    let pkg = dir.path().join("pkg");
    std::fs::create_dir(&pkg).unwrap();
    std::fs::write(pkg.join("__init__.py"), "").unwrap();
    std::fs::write(pkg.join("a.py"), "from .b import f\n\ndef g():\n    f()\n").unwrap();
    std::fs::write(
        pkg.join("b.py"),
        "import os\n\ndef f():\n    os.remove(\"x\")\n",
    )
    .unwrap();
    let json = scan_in(&pkg, &["--files-from", "-"], "__init__.py\na.py\nb.py\n");
    assert_eq!(hotspot(&json, "g")["propagated_max_class"], 7, "{json}");
}

/// A scan inside `src/` also names the crate root that is missing from the input.
#[test]
fn a_scan_inside_src_names_the_missing_crate_root() {
    let dir = TempDir::new().expect("tempdir");
    let src = dir.path().join("src");
    std::fs::create_dir(&src).unwrap();
    std::fs::write(src.join("lib.rs"), "mod a;\n").unwrap();
    std::fs::write(src.join("a.rs"), "fn f() {}\n").unwrap();
    let json = scan_in(&src, &["a.rs"], "");
    assert_eq!(missing_paths(&json), vec![abs(&src, "lib.rs")]);
}

#[test]
fn a_crlf_list_with_dot_slash_entries_scans_each_file_one_time() {
    let dir = write_two_file_project();
    let json = scan_in(
        dir.path(),
        &["--files-from", "-"],
        "caller.rs\r\n./caller.rs\r\nhelper.rs\r\n",
    );
    assert_eq!(json["scope"]["files"], 2, "{json}");
    assert_eq!(json["scope"]["skipped_unsupported"], 0, "{json}");
    assert_eq!(hotspot(&json, "caller")["propagated_max_class"], 7);
}

#[test]
fn a_file_named_two_times_is_scanned_one_time() {
    let dir = write_two_file_project();
    let json = scan_in(dir.path(), &["caller.rs", "caller.rs", "helper.rs"], "");
    assert_eq!(json["scope"]["files"], 2, "{json}");
    assert_eq!(json["scope"]["functions"], 2, "{json}");
}

#[test]
fn a_named_file_with_an_unsupported_extension_is_an_error() {
    let dir = TempDir::new().expect("tempdir");
    std::fs::write(dir.path().join("Cargo.toml"), "[package]\n").unwrap();
    let output = fxrank()
        .current_dir(dir.path())
        .args(["scan", "Cargo.toml"])
        .output()
        .expect("process ran");
    assert!(!output.status.success());
    let json: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("error output is JSON");
    let msg = json["error"].as_str().expect("error string");
    assert!(msg.contains("unsupported file extension"), "{msg}");
}

#[test]
fn the_output_does_not_depend_on_the_order_of_the_list() {
    let dir = write_two_file_project();
    let p = dir.path();
    std::fs::create_dir_all(p.join("pkg")).unwrap();
    std::fs::write(p.join("pkg/__init__.py"), "").unwrap();
    std::fs::write(
        p.join("pkg/a.py"),
        "import os\n\ndef f(p):\n    os.remove(p)\n",
    )
    .unwrap();
    std::fs::write(p.join("pkg/b.py"), "def g(x):\n    return eval(x)\n").unwrap();
    let files = ["caller.rs", "helper.rs", "pkg/a.py", "pkg/b.py"];
    let forward = scan_in(p, &["--files-from", "-"], &files.join("\n"));
    let mut reversed = files;
    reversed.reverse();
    let backward = scan_in(p, &["--files-from", "-"], &reversed.join("\n"));
    assert_eq!(forward, backward);
    // `pkg/__init__.py` is not in the list, so the output has a diagnostic.
    assert_eq!(
        missing_paths(&forward),
        vec![abs(dir.path(), "pkg/__init__.py")]
    );
}

#[test]
fn an_empty_list_or_a_list_with_nothing_to_scan_is_not_an_error() {
    let dir = write_two_file_project();
    std::fs::write(dir.path().join("Cargo.toml"), "[package]\n").unwrap();
    for list in ["", "\n", "Cargo.toml\nmissing.rs\n"] {
        let json = scan_in(dir.path(), &["--files-from", "-"], list);
        assert_eq!(json["scope"]["files"], 0, "{list:?}: {json}");
    }
}

#[test]
fn a_list_line_that_is_not_utf_8_is_skipped_and_counted() {
    let dir = write_two_file_project();
    // git prints a file name as raw bytes when `core.quotePath` is false.
    // Two different lines that are not UTF-8, and one of them two times.
    let list = b"caller.rs\nsrc/\xff.rs\nsrc/\xfe.rs\nsrc/\xff.rs\nhelper.rs\n".to_vec();
    let output = fxrank()
        .current_dir(dir.path())
        .args(["scan", "--files-from", "-"])
        .write_stdin(list)
        .output()
        .expect("process ran");
    let stdout = String::from_utf8(output.stdout).expect("utf-8 stdout");
    assert!(output.status.success(), "{stdout}");
    let json: serde_json::Value = serde_json::from_str(stdout.trim()).expect("valid JSON");
    assert_eq!(json["scope"]["files"], 2, "{json}");
    assert_eq!(json["scope"]["skipped_unsupported"], 2, "{json}");
    assert_eq!(hotspot(&json, "caller")["propagated_max_class"], 7);
}

#[test]
fn files_from_stdin_reads_the_list() {
    let dir = write_two_file_project();
    let json = scan_in(dir.path(), &["--files-from", "-"], "caller.rs\nhelper.rs\n");
    assert_eq!(hotspot(&json, "caller")["propagated_max_class"], 7);
}

#[test]
fn positional_and_listed_files_mix_and_a_positional_file_stays_a_root() {
    let dir = write_two_file_project();
    std::fs::write(dir.path().join("list.txt"), "caller.rs\nhelper.rs\n").unwrap();
    let json = scan_in(dir.path(), &["caller.rs", "--files-from", "list.txt"], "");
    assert_eq!(
        json["scope"]["files"], 2,
        "a file named twice is scanned once"
    );
    assert_eq!(hotspot(&json, "caller")["root"], true);
    assert_eq!(hotspot(&json, "helper")["root"], false);
}

#[test]
fn files_from_skips_and_counts_entries_it_cannot_scan() {
    let dir = write_two_file_project();
    std::fs::create_dir(dir.path().join("sub")).unwrap();
    std::fs::write(dir.path().join("Cargo.toml"), "[package]\n").unwrap();
    std::fs::write(
        dir.path().join("list.txt"),
        "caller.rs\nCargo.toml\nmissing.rs\nsub\n\nhelper.rs\n./Cargo.toml\n./missing.rs\n",
    )
    .unwrap();
    let json = scan_in(dir.path(), &["--files-from", "list.txt"], "");
    assert_eq!(json["scope"]["files"], 2);
    // An unsupported extension, a missing path and a directory: 3. The empty line is not an
    // entry, and an entry that occurs two times is counted one time.
    assert_eq!(json["scope"]["skipped_unsupported"], 3);
    assert_eq!(hotspot(&json, "caller")["propagated_max_class"], 7);
}

#[test]
fn source_on_stdin_and_a_list_on_stdin_is_an_error() {
    let output = fxrank()
        .args(["scan", "-", "--files-from", "-"])
        .write_stdin("")
        .output()
        .expect("process ran");
    assert!(!output.status.success());
}

/// A file is scanned because the caller named it. A file name or a directory that looks
/// like a test (`test_*.py`, `*.test.ts`, `*_test.sh`, `tests/`) does not hide it.
#[test]
fn a_named_file_with_a_test_like_name_is_scanned() {
    let dir = TempDir::new().expect("tempdir");
    std::fs::create_dir(dir.path().join("tests")).unwrap();
    std::fs::write(
        dir.path().join("tests/test_a.py"),
        "import os\ndef py_rm(p):\n    os.remove(p)\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("a.test.ts"),
        "export function tsRm(u: string) { return fetch(u); }\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("a_test.sh"),
        "sh_rm() {\n  rm -rf \"$1\"\n}\n",
    )
    .unwrap();
    let json = scan_in(
        dir.path(),
        &["tests/test_a.py", "a.test.ts", "a_test.sh"],
        "",
    );
    for symbol in ["py_rm", "tsRm", "sh_rm"] {
        assert!(
            hotspot(&json, symbol)["max_class"].as_u64().unwrap() >= 5,
            "{symbol}"
        );
    }
    assert_eq!(json["scope"]["skipped_tests"], 0);
}

/// The diagnostics whose message says that a file is missing from the input.
fn missing_paths(json: &serde_json::Value) -> Vec<String> {
    let mut v: Vec<String> = json["diagnostics"]
        .as_array()
        .expect("diagnostics array")
        .iter()
        .filter(|d| {
            d["error"]
                .as_str()
                .unwrap_or("")
                .contains("not in the input")
        })
        .map(|d| d["path"].as_str().unwrap().to_owned())
        .collect();
    v.sort();
    v
}

/// Cross-file resolution of a Python package needs its `__init__.py` files, and of a
/// Rust crate its `src/lib.rs` or `src/main.rs`. Without them it fails with no sign, so
/// the scan names each one that is on disk but not in the input.
#[test]
fn a_package_or_crate_root_missing_from_the_input_is_a_diagnostic() {
    let dir = TempDir::new().expect("tempdir");
    let p = dir.path();
    std::fs::create_dir_all(p.join("pkg/sub")).unwrap();
    std::fs::write(p.join("pkg/__init__.py"), "").unwrap();
    std::fs::write(p.join("pkg/sub/__init__.py"), "").unwrap();
    std::fs::write(p.join("pkg/sub/a.py"), "def f():\n    pass\n").unwrap();
    std::fs::create_dir_all(p.join("krate/src")).unwrap();
    std::fs::write(p.join("krate/src/lib.rs"), "mod util;\n").unwrap();
    std::fs::write(p.join("krate/src/util.rs"), "fn g() {}\n").unwrap();

    let partial = scan_in(p, &["pkg/sub/a.py", "krate/src/util.rs"], "");
    assert_eq!(
        missing_paths(&partial),
        vec![
            abs(p, "krate/src/lib.rs"),
            abs(p, "pkg/__init__.py"),
            abs(p, "pkg/sub/__init__.py")
        ]
    );

    let whole = scan_in(
        p,
        &["--files-from", "-"],
        "pkg/__init__.py\npkg/sub/__init__.py\npkg/sub/a.py\nkrate/src/lib.rs\nkrate/src/util.rs\n",
    );
    assert!(missing_paths(&whole).is_empty(), "{whole}");
}

#[test]
fn one_crate_root_in_the_input_is_enough() {
    let dir = TempDir::new().expect("tempdir");
    let p = dir.path();
    std::fs::create_dir_all(p.join("krate/src/bin")).unwrap();
    std::fs::write(p.join("krate/src/lib.rs"), "mod util;\n").unwrap();
    std::fs::write(p.join("krate/src/main.rs"), "fn main() {}\n").unwrap();
    std::fs::write(p.join("krate/src/util.rs"), "fn g() {}\n").unwrap();
    std::fs::write(p.join("krate/src/bin/tool.rs"), "fn main() {}\n").unwrap();
    let json = scan_in(p, &["krate/src/lib.rs", "krate/src/util.rs"], "");
    assert!(missing_paths(&json).is_empty(), "{json}");
    // A `src/bin/` file is a crate root itself.
    let json = scan_in(p, &["krate/src/bin/tool.rs"], "");
    assert!(missing_paths(&json).is_empty(), "{json}");
}

/// `git ls-files` at the root of a crate gives `src/...` paths, with no directory in front.
#[test]
fn a_bin_file_is_its_own_crate_when_the_path_starts_at_src() {
    let dir = TempDir::new().expect("tempdir");
    let p = dir.path();
    std::fs::create_dir_all(p.join("src/bin")).unwrap();
    std::fs::write(
        p.join("src/lib.rs"),
        "pub fn helper() {\n    std::fs::write(\"/tmp/x\", b\"y\").unwrap();\n}\n",
    )
    .unwrap();
    std::fs::write(
        p.join("src/bin/tool.rs"),
        "fn helper() {}\nfn main() {\n    crate::helper();\n}\n",
    )
    .unwrap();
    let json = scan_in(p, &["--files-from", "-"], "src/lib.rs\nsrc/bin/tool.rs\n");
    let main = json["hotspots"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["path"] == abs(p, "src/bin/tool.rs") && h["symbol"] == "main")
        .expect("main of tool.rs");
    // In the bin crate, `crate::helper` is the pure helper of tool.rs, not the one of lib.rs.
    assert!(main["propagated_max_class"].as_u64() < Some(7), "{main}");
}

#[test]
fn a_bin_directory_resolves_its_modules_when_the_path_starts_at_src() {
    let dir = TempDir::new().expect("tempdir");
    let p = dir.path();
    std::fs::create_dir_all(p.join("src/bin/tool")).unwrap();
    std::fs::write(p.join("src/lib.rs"), "\n").unwrap();
    std::fs::write(
        p.join("src/bin/tool/main.rs"),
        "mod util;\nfn main() {\n    crate::util::wipe();\n}\n",
    )
    .unwrap();
    std::fs::write(
        p.join("src/bin/tool/util.rs"),
        "pub fn wipe() {\n    std::fs::remove_file(\"/tmp/x\").unwrap();\n}\n",
    )
    .unwrap();
    let json = scan_in(
        p,
        &["--files-from", "-"],
        "src/lib.rs\nsrc/bin/tool/main.rs\nsrc/bin/tool/util.rs\n",
    );
    assert_eq!(hotspot(&json, "main")["propagated_max_class"], 7, "{json}");
}

#[test]
fn a_file_of_a_bin_directory_names_the_main_rs_of_that_directory() {
    let dir = TempDir::new().expect("tempdir");
    let p = dir.path();
    std::fs::create_dir_all(p.join("krate/src/bin/tool")).unwrap();
    std::fs::write(p.join("krate/src/lib.rs"), "\n").unwrap();
    std::fs::write(
        p.join("krate/src/bin/tool/main.rs"),
        "mod util;\nfn main() {}\n",
    )
    .unwrap();
    std::fs::write(p.join("krate/src/bin/tool/util.rs"), "fn g() {}\n").unwrap();
    // `src/bin/tool/main.rs` is the crate root of `util.rs`, not `src/lib.rs`.
    let json = scan_in(p, &["krate/src/bin/tool/util.rs"], "");
    assert_eq!(
        missing_paths(&json),
        vec![abs(p, "krate/src/bin/tool/main.rs")]
    );
    let json = scan_in(
        p,
        &["krate/src/bin/tool/main.rs", "krate/src/bin/tool/util.rs"],
        "",
    );
    assert!(missing_paths(&json).is_empty(), "{json}");
}

/// A crate whose `lib.rs` is next to its `Cargo.toml` (no `src/`) is a crate, also when a
/// directory above it is named `src`, as in a checkout under `~/src/`.
#[test]
fn a_crate_without_src_is_a_crate_also_under_a_directory_named_src() {
    let dir = TempDir::new().expect("tempdir");
    let p = dir.path();
    std::fs::create_dir_all(p.join("src/proj")).unwrap();
    std::fs::write(
        p.join("src/proj/Cargo.toml"),
        "[package]\nname = \"proj\"\n",
    )
    .unwrap();
    std::fs::write(p.join("src/proj/lib.rs"), "mod a;\nmod b;\n").unwrap();
    std::fs::write(
        p.join("src/proj/a.rs"),
        "pub fn f() {\n    crate::b::h();\n}\npub fn h() {}\n",
    )
    .unwrap();
    std::fs::write(
        p.join("src/proj/b.rs"),
        "pub fn h() {\n    std::fs::write(\"/tmp/x\", b\"y\").unwrap();\n}\n",
    )
    .unwrap();
    let json = scan_in(
        p,
        &["--files-from", "-"],
        "src/proj/lib.rs\nsrc/proj/a.rs\nsrc/proj/b.rs\n",
    );
    assert_eq!(hotspot(&json, "f")["propagated_max_class"], 7, "{json}");
}

/// The module maps hold absolute paths, so a `--project` path relative to the current
/// directory must give the same aliases as the absolute path. Through a symlink, the
/// project and the files must be named the same way.
#[cfg(unix)]
#[test]
fn a_relative_or_symlinked_project_path_resolves_ts_aliases() {
    let dir = TempDir::new().expect("tempdir");
    let root = dir.path().join("proj");
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(
        root.join("src/helper.ts"),
        "export function helper() { fetch('x'); }\n",
    )
    .unwrap();
    std::fs::write(
        root.join("src/caller.ts"),
        "import { helper } from '@/helper';\nexport function caller() { helper(); }\n",
    )
    .unwrap();
    std::fs::write(
        root.join("tsconfig.json"),
        r#"{"compilerOptions":{"paths":{"@/*":["./src/*"]}}}"#,
    )
    .unwrap();
    std::os::unix::fs::symlink(&root, dir.path().join("link")).unwrap();
    let link = dir.path().join("link");
    let cases = [
        (root.as_path(), ".", "src/caller.ts\nsrc/helper.ts\n"),
        (
            root.as_path(),
            "tsconfig.json",
            "src/caller.ts\nsrc/helper.ts\n",
        ),
        (
            dir.path(),
            link.to_str().unwrap(),
            "link/src/caller.ts\nlink/src/helper.ts\n",
        ),
    ];
    for (cwd, project, list) in cases {
        let json = scan_in(cwd, &["--files-from", "-", "--project", project], list);
        assert_eq!(
            hotspot(&json, "caller")["propagated_max_class"],
            7,
            "--project {project}: {json}"
        );
    }
}

/// tsc reads the aliases from the directory of the `--project` path as given, also when
/// that `tsconfig.json` is a symlink to a file in another directory.
#[cfg(unix)]
#[test]
fn a_symlinked_tsconfig_file_resolves_aliases_from_its_own_directory() {
    let dir = TempDir::new().expect("tempdir");
    let root = dir.path().join("proj");
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::create_dir(dir.path().join("shared")).unwrap();
    std::fs::write(
        dir.path().join("shared/tsconfig.json"),
        r#"{"compilerOptions":{"paths":{"@/*":["./src/*"]}}}"#,
    )
    .unwrap();
    std::os::unix::fs::symlink("../shared/tsconfig.json", root.join("tsconfig.json")).unwrap();
    std::fs::write(
        root.join("src/helper.ts"),
        "export function helper() { fetch('x'); }\n",
    )
    .unwrap();
    std::fs::write(
        root.join("src/caller.ts"),
        "import { helper } from '@/helper';\nexport function caller() { helper(); }\n",
    )
    .unwrap();
    let json = scan_in(
        &root,
        &["--files-from", "-", "--project", "tsconfig.json"],
        "src/caller.ts\nsrc/helper.ts\n",
    );
    assert_eq!(
        hotspot(&json, "caller")["propagated_max_class"],
        7,
        "{json}"
    );
}

#[test]
fn a_project_path_that_cannot_be_read_is_absolute_in_its_diagnostic() {
    let dir = TempDir::new().expect("tempdir");
    std::fs::write(dir.path().join("app.ts"), "export function app() {}\n").unwrap();
    let json = scan_in(
        dir.path(),
        &["app.ts", "--project", "./nope/tsconfig.json"],
        "",
    );
    let paths: Vec<&str> = json["diagnostics"]
        .as_array()
        .expect("diagnostics array")
        .iter()
        .map(|d| d["path"].as_str().unwrap())
        .collect();
    assert_eq!(paths, vec![abs(dir.path(), "nope/tsconfig.json")], "{json}");
}

/// A file in the input that cannot be read gets its read error, and not also the advice
/// to add it to the input.
#[test]
fn an_input_root_that_cannot_be_read_is_not_called_missing() {
    let dir = TempDir::new().expect("tempdir");
    let p = dir.path();
    std::fs::create_dir(p.join("pkg")).unwrap();
    std::fs::write(p.join("pkg/__init__.py"), b"\xff\n").unwrap();
    std::fs::write(p.join("pkg/a.py"), "def f():\n    pass\n").unwrap();
    let json = scan_in(p, &["--files-from", "-"], "pkg/__init__.py\npkg/a.py\n");
    let init = abs(p, "pkg/__init__.py");
    let diags: Vec<&serde_json::Value> = json["diagnostics"]
        .as_array()
        .expect("diagnostics array")
        .iter()
        .filter(|d| d["path"] == init.as_str())
        .collect();
    assert_eq!(diags.len(), 1, "{json}");
    assert_eq!(json["scope"]["files"], 2, "{json}");
    assert_eq!(json["scope"]["parsed"], 1, "{json}");
}

/// The hint of the directory error is a command that an agent can run as it is: git
/// must not read a directory name that starts with `-` as an option.
#[test]
fn the_directory_hint_ends_the_git_options_before_the_directory() {
    let dir = TempDir::new().expect("tempdir");
    std::fs::create_dir(dir.path().join("-x")).unwrap();
    let output = fxrank()
        .current_dir(dir.path())
        .args(["scan", "--", "-x"])
        .output()
        .expect("process ran");
    let stdout = String::from_utf8(output.stdout).expect("utf-8 stdout");
    assert!(stdout.contains("ls-files -- -x | fxrank"), "{stdout}");
}

/// The hint of the directory error is a command that an agent can run as it is.
#[test]
fn the_directory_hint_quotes_a_directory_name_for_the_shell() {
    let dir = TempDir::new().expect("tempdir");
    std::fs::create_dir(dir.path().join("my src")).unwrap();
    let output = fxrank()
        .current_dir(dir.path())
        .args(["scan", "my src"])
        .output()
        .expect("process ran");
    let stdout = String::from_utf8(output.stdout).expect("utf-8 stdout");
    assert!(
        stdout.contains("ls-files -- 'my src' | fxrank scan --files-from -"),
        "{stdout}"
    );
}

/// The output path is a JSON string, so a named file whose path is not UTF-8 is an
/// error, as a missing named file is. Two such names must not become one file.
#[cfg(target_os = "linux")]
#[test]
fn a_named_file_whose_path_is_not_utf_8_is_an_error() {
    use std::os::unix::ffi::OsStrExt;
    let dir = TempDir::new().expect("tempdir");
    let name = std::ffi::OsStr::from_bytes(b"a\xff.rs");
    std::fs::write(dir.path().join(name), "fn f() {}\n").unwrap();
    let output = fxrank()
        .current_dir(dir.path())
        .arg("scan")
        .arg(name)
        .output()
        .expect("process ran");
    let stdout = String::from_utf8(output.stdout).expect("utf-8 stdout");
    assert!(!output.status.success(), "{stdout}");
    assert!(stdout.contains("not UTF-8"), "{stdout}");
}

/// A file of a src-less crate is not in a `src/` of its crate, so a `lib.rs` in a
/// directory named `src` above the crate is not its crate root.
#[test]
fn a_src_less_crate_under_src_does_not_ask_for_a_lib_rs_above_it() {
    let dir = TempDir::new().expect("tempdir");
    let p = dir.path();
    std::fs::create_dir_all(p.join("src/proj")).unwrap();
    std::fs::write(p.join("src/lib.rs"), "\n").unwrap();
    std::fs::write(
        p.join("src/proj/Cargo.toml"),
        "[package]\nname = \"proj\"\n",
    )
    .unwrap();
    std::fs::write(p.join("src/proj/lib.rs"), "mod a;\n").unwrap();
    std::fs::write(p.join("src/proj/a.rs"), "fn f() {}\n").unwrap();
    let json = scan_in(p, &["src/proj/lib.rs", "src/proj/a.rs"], "");
    assert!(missing_paths(&json).is_empty(), "{json}");
}

/// The output path is the name of the file, so a symlink with a UTF-8 name to a path that
/// is not UTF-8 is scanned under its own name.
#[cfg(target_os = "linux")]
#[test]
fn a_listed_symlink_to_a_path_that_is_not_utf_8_is_scanned_under_its_name() {
    use std::os::unix::ffi::OsStrExt;
    let dir = TempDir::new().expect("tempdir");
    let p = dir.path();
    let bad = p.join(std::ffi::OsStr::from_bytes(b"bad\xff"));
    std::fs::create_dir(&bad).unwrap();
    std::fs::write(bad.join("a.rs"), "fn f() {}\n").unwrap();
    std::os::unix::fs::symlink(bad.join("a.rs"), p.join("l1.rs")).unwrap();
    let json = scan_in(p, &["--files-from", "-"], "l1.rs\n");
    assert_eq!(json["scope"]["files"], 1, "{json}");
    assert_eq!(hotspot(&json, "f")["path"], abs(p, "l1.rs"), "{json}");
}

/// The name of a file decides its language, as the frontends read it, also for a symlink
/// to a file with no extension. The order of the list does not change how a file is
/// parsed.
#[cfg(unix)]
#[test]
fn the_name_of_a_symlink_decides_its_language() {
    let dir = TempDir::new().expect("tempdir");
    let p = dir.path();
    std::fs::write(p.join("plain.ts"), "export function g(): void {}\n").unwrap();
    std::fs::write(
        p.join("view"),
        "export function View() { return <div />; }\n",
    )
    .unwrap();
    std::os::unix::fs::symlink(p.join("view"), p.join("view.tsx")).unwrap();
    for list in ["plain.ts\nview.tsx\n", "view.tsx\nplain.ts\n"] {
        let json = scan_in(p, &["--files-from", "-"], list);
        assert_eq!(json["scope"]["skipped_unsupported"], 0, "{json}");
        assert_eq!(json["scope"]["parsed"], 2, "{json}");
        assert!(json["diagnostics"].as_array().unwrap().is_empty(), "{json}");
    }
    // A name with no extension is an error, also when its target has one.
    std::os::unix::fs::symlink(p.join("plain.ts"), p.join("plain")).unwrap();
    let output = fxrank()
        .current_dir(p)
        .args(["scan", "plain"])
        .output()
        .expect("process ran");
    let stdout = String::from_utf8(output.stdout).expect("utf-8 stdout");
    assert!(
        stdout.contains("unsupported file extension: plain\""),
        "{stdout}"
    );
}

/// `--no-resolve` makes no cross-file links, so no file is missing for them.
#[test]
fn no_resolve_asks_for_no_missing_root() {
    let dir = TempDir::new().expect("tempdir");
    let p = dir.path();
    std::fs::create_dir(p.join("pkg")).unwrap();
    std::fs::write(p.join("pkg/__init__.py"), "").unwrap();
    std::fs::write(p.join("pkg/a.py"), "def f():\n    pass\n").unwrap();
    let json = scan_in(p, &["--no-resolve", "pkg/a.py"], "");
    assert!(missing_paths(&json).is_empty(), "{json}");
}

/// A list entry that cannot be resolved (here ENOTDIR) is one entry when it is listed two
/// times, as a missing entry is.
#[test]
fn a_repeated_entry_that_cannot_be_resolved_counts_one_time() {
    let dir = TempDir::new().expect("tempdir");
    std::fs::write(dir.path().join("a.rs"), "fn f() {}\n").unwrap();
    let json = scan_in(
        dir.path(),
        &["--files-from", "-"],
        "a.rs/x.rs\n./a.rs/x.rs\n",
    );
    assert_eq!(json["scope"]["skipped_unsupported"], 1, "{json}");
}

/// git reads a pathspec that starts with `:` as magic (`:(exclude)x`), and `*`, `?`
/// and `[` as glob characters. So the hint names such a directory as a literal pathspec.
#[test]
fn the_directory_hint_names_a_special_name_as_a_literal_pathspec() {
    let dir = TempDir::new().expect("tempdir");
    for (name, hint) in [
        (":x", "ls-files -- ':(literal):x' | fxrank"),
        ("cra*", "ls-files -- ':(literal)cra*' | fxrank"),
    ] {
        std::fs::create_dir(dir.path().join(name)).unwrap();
        let output = fxrank()
            .current_dir(dir.path())
            .args(["scan", name])
            .output()
            .expect("process ran");
        let stdout = String::from_utf8(output.stdout).expect("utf-8 stdout");
        assert!(stdout.contains(hint), "{stdout}");
    }
}

/// A module file keeps its place in the crate where it is named, also when it is a
/// symlink to a file outside the crate, as rustc reads it.
#[cfg(unix)]
#[test]
fn a_symlinked_module_file_keeps_its_place_in_the_crate() {
    let dir = TempDir::new().expect("tempdir");
    let p = dir.path();
    std::fs::create_dir_all(p.join("c/src")).unwrap();
    std::fs::create_dir(p.join("shared")).unwrap();
    std::fs::write(p.join("c/Cargo.toml"), "[package]\nname = \"c\"\n").unwrap();
    std::fs::write(
        p.join("shared/foo.rs"),
        "pub fn w() {\n    std::fs::write(\"/tmp/x\", b\"y\").unwrap();\n}\n",
    )
    .unwrap();
    std::fs::write(
        p.join("c/src/lib.rs"),
        "mod foo;\npub fn a() {\n    crate::foo::w();\n}\n",
    )
    .unwrap();
    std::os::unix::fs::symlink("../../shared/foo.rs", p.join("c/src/foo.rs")).unwrap();
    let json = scan_in(p, &["--files-from", "-"], "c/src/lib.rs\nc/src/foo.rs\n");
    assert_eq!(hotspot(&json, "a")["propagated_max_class"], 7, "{json}");
    assert_eq!(
        hotspot(&json, "w")["path"],
        abs(p, "c/src/foo.rs"),
        "{json}"
    );
}

/// A crate root that is a symlink is in the input under the name it is listed by, so the
/// scan does not ask for it.
#[cfg(unix)]
#[test]
fn a_symlinked_crate_root_in_the_input_is_not_called_missing() {
    let dir = TempDir::new().expect("tempdir");
    let p = dir.path();
    std::fs::create_dir_all(p.join("c/src")).unwrap();
    std::fs::create_dir(p.join("shared")).unwrap();
    std::fs::write(p.join("c/Cargo.toml"), "[package]\nname = \"c\"\n").unwrap();
    std::fs::write(p.join("shared/lib.rs"), "mod a;\n").unwrap();
    std::fs::write(p.join("c/src/a.rs"), "pub fn f() {}\n").unwrap();
    std::os::unix::fs::symlink("../../shared/lib.rs", p.join("c/src/lib.rs")).unwrap();
    let json = scan_in(p, &["--files-from", "-"], "c/src/lib.rs\nc/src/a.rs\n");
    assert!(missing_paths(&json).is_empty(), "{json}");
}

/// A skipped entry does not take the place of a later name of the same file: the file is
/// scanned in each list order. `git ls-files` sorts `bin/deploy` (a symlink with no
/// extension) before `scripts/deploy.sh`.
#[cfg(unix)]
#[test]
fn a_skipped_entry_does_not_hide_a_later_name_of_the_same_file() {
    let dir = TempDir::new().expect("tempdir");
    let p = dir.path();
    std::fs::create_dir(p.join("bin")).unwrap();
    std::fs::create_dir(p.join("scripts")).unwrap();
    std::fs::write(
        p.join("scripts/deploy.sh"),
        "deploy() {\n  rm -rf /tmp/x\n}\n",
    )
    .unwrap();
    std::os::unix::fs::symlink("../scripts/deploy.sh", p.join("bin/deploy")).unwrap();
    std::fs::write(p.join("x.rs"), "fn f() {}\n").unwrap();
    for list in [
        "bin/deploy\nscripts/deploy.sh\nmissing/../x.rs\nx.rs\n",
        "x.rs\nmissing/../x.rs\nscripts/deploy.sh\nbin/deploy\n",
    ] {
        let json = scan_in(p, &["--files-from", "-"], list);
        assert_eq!(json["scope"]["files"], 2, "{list}: {json}");
        assert_eq!(json["scope"]["skipped_unsupported"], 2, "{list}: {json}");
    }
}
/// A named path under a directory without search permission exists, so the error gives
/// the real cause, not "path not found".
#[cfg(unix)]
#[test]
fn a_named_path_that_cannot_be_reached_is_not_called_not_found() {
    use std::os::unix::fs::PermissionsExt;
    let dir = TempDir::new().expect("tempdir");
    let locked = dir.path().join("locked");
    std::fs::create_dir(&locked).unwrap();
    std::fs::write(locked.join("a.rs"), "fn f() {}\n").unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    let output = fxrank()
        .current_dir(dir.path())
        .args(["scan", "locked/a.rs"])
        .output()
        .expect("process ran");
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(!output.status.success());
    let text = String::from_utf8_lossy(&output.stdout).into_owned()
        + &String::from_utf8_lossy(&output.stderr);
    assert!(!text.contains("path not found"), "{text}");
    assert!(text.contains("ermission denied"), "{text}");
}

/// After a symlink, `..` goes up from the real directory, but the path text loses it.
/// Such a path names a different file, so it is not scanned under that name, and it
/// does not hide the file that the name gives.
#[cfg(unix)]
#[test]
fn a_path_whose_name_is_another_file_after_dot_dot_is_skipped() {
    let dir = TempDir::new().expect("tempdir");
    let p = dir.path();
    std::fs::create_dir_all(p.join("t/deep")).unwrap();
    std::fs::write(p.join("t/x.rs"), "fn wrong() {}\n").unwrap();
    std::fs::write(
        p.join("x.rs"),
        "fn r() { std::fs::write(\"a\", \"b\").unwrap(); }\n",
    )
    .unwrap();
    std::os::unix::fs::symlink("t/deep", p.join("link")).unwrap();
    for list in ["link/../x.rs\nx.rs\n", "x.rs\nlink/../x.rs\n"] {
        let json = scan_in(p, &["--files-from", "-"], list);
        assert_eq!(json["scope"]["files"], 1, "{list}: {json}");
        assert_eq!(json["scope"]["skipped_unsupported"], 1, "{list}: {json}");
        assert_eq!(
            hotspot(&json, "r")["path"],
            abs(p, "x.rs"),
            "{list}: {json}"
        );
    }
    let output = fxrank()
        .current_dir(p)
        .args(["scan", "link/../x.rs"])
        .output()
        .expect("process ran");
    assert!(!output.status.success());
    let text = String::from_utf8_lossy(&output.stdout).into_owned()
        + &String::from_utf8_lossy(&output.stderr);
    assert!(text.contains("link/../x.rs"), "{text}");
}

/// The same rule when the name without `..` gives no file: the path still does not name
/// the file that it opens.
#[cfg(unix)]
#[test]
fn a_path_whose_name_is_no_file_after_dot_dot_is_skipped() {
    let dir = TempDir::new().expect("tempdir");
    let p = dir.path();
    std::fs::create_dir_all(p.join("t/deep")).unwrap();
    std::fs::write(p.join("t/x.rs"), "fn opened() {}\n").unwrap();
    std::os::unix::fs::symlink("t/deep", p.join("link")).unwrap();
    let json = scan_in(p, &["--files-from", "-"], "link/../x.rs\n");
    assert_eq!(json["scope"]["files"], 0, "{json}");
    assert_eq!(json["scope"]["skipped_unsupported"], 1, "{json}");
    let output = fxrank()
        .current_dir(p)
        .args(["scan", "link/../x.rs"])
        .output()
        .expect("process ran");
    assert!(!output.status.success());
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(
        text.contains("link/../x.rs does not name the file that it opens"),
        "{text}"
    );
}
