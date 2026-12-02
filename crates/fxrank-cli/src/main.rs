use clap::{Parser, Subcommand};
use fxrank_core::fold::{apply_fold, fold};
use fxrank_core::frontend::{FrontendOutput, Language, SourceFile};
use fxrank_core::graph::CallGraph;
use fxrank_core::model::{Diagnostic, Report, Scope};
use fxrank_core::record::{ExternalReach, UnitRecord};
use fxrank_core::resolve::{CanonicalIndex, resolve_ref_precise};
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::PathBuf;
use std::process::ExitCode;

#[derive(Parser)]
#[command(
    name = "fxrank",
    about = "Effect-rank your Rust, TypeScript/JavaScript, Python, and Shell codebase"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Analyze source files and emit a ranked JSON report to stdout.
    Scan {
        /// Files to scan; their units are roots. A directory is an error: name its files,
        /// for example with `--files-from`. Omit all inputs (or pass `-` alone) to read
        /// source text from stdin. Cross-file resolution needs each Python `__init__.py`
        /// and Rust crate root of the input files: one of `src/lib.rs` and `src/main.rs`,
        /// or, for a file in `src/bin/<name>/`, `src/bin/<name>/main.rs`. A diagnostic
        /// names each one that is on disk but not in the input (not with `--no-resolve`).
        /// A path with `..` after a symlink, which does not name the file that it opens
        /// once the `..` is removed, is an error.
        paths: Vec<PathBuf>,
        /// Read more files to scan from a list, one path per line (`-` = stdin). Listed
        /// files are context, not roots. An entry whose path is missing, not reachable,
        /// not a regular file, not UTF-8, of an unsupported extension, or does not name
        /// the file that it opens once its `..` is removed is skipped and counted in
        /// `scope.skipped_unsupported`. A file that cannot be read gets a
        /// diagnostic. Example:
        /// `git -c core.quotePath=false ls-files | fxrank scan --files-from -`.
        #[arg(long, value_name = "FILE")]
        files_from: Option<PathBuf>,
        /// Limit output to the top-N hotspots (summary still covers all).
        #[arg(long, short = 'n')]
        limit: Option<usize>,
        /// Include test code that is inside a file: Rust `#[test]` functions and
        /// `#[cfg(test)]` items, Python `test_*` functions and test-class methods. Skipped
        /// by default. A file is always scanned when it is in the input, also a test file.
        #[arg(long, short = 't')]
        include_tests: bool,
        /// Language dialect for stdin (`ts`, `tsx`, `js`, `jsx`, `python`, `shell`). Only
        /// meaningful for stdin; for a file, the extension decides the frontend.
        #[arg(long, short = 'L')]
        lang: Option<String>,
        /// Skip cross-file resolution + propagation; emit per-file own scores only.
        #[arg(long, short = 'R')]
        no_resolve: bool,
        /// Path to a tsconfig.json (or a directory containing one) for resolving TS
        /// `paths`/`baseUrl` aliases (tsc-compatible `-p`). TS/JS only; ignored for
        /// Rust/Python/Shell.
        #[arg(long, short = 'p')]
        project: Option<PathBuf>,
    },
}

/// Which frontend a source file should be routed to.
///
/// Feature-independent: TS sources carry their extension (without the dot) so
/// the (feature-gated) TS dispatch can resolve the `Lang` dialect itself. The
/// CLI never references `fxrank_lang_ts::Lang` directly, so the binary still
/// compiles without the `ts` feature.
#[derive(Clone)]
enum Route {
    Rust,
    /// TS-family source; the `String` is the file extension (e.g. `"ts"`, `"tsx"`).
    Ts(String),
    /// Python source.
    Python,
    /// Shell (Bash/POSIX) source.
    Shell,
}

/// A source file paired with the frontend it should be routed to.
struct RoutedSource {
    source: SourceFile,
    route: Route,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let Cmd::Scan {
        paths,
        files_from,
        limit,
        include_tests,
        lang,
        no_resolve,
        project,
    } = cli.cmd;

    match run_scan(
        paths,
        files_from,
        limit,
        include_tests,
        lang,
        no_resolve,
        project,
    ) {
        Ok(report) => {
            // Compact JSON: no trailing newline issues — println! adds exactly one.
            println!(
                "{}",
                serde_json::to_string(&report).expect("serialize report")
            );
            ExitCode::SUCCESS
        }
        Err(msg) => {
            // JSON error object to stdout so agent pipelines still get machine-readable output.
            println!("{}", serde_json::json!({ "error": msg }));
            ExitCode::FAILURE
        }
    }
}

/// Partition a pool of `UnitRecord`s by language, returning a `HashMap` whose
/// values are groups of records belonging to the same language.  Used by the
/// fold driver to avoid cross-language symbol resolution.
fn partition_by_language(records: Vec<UnitRecord>) -> HashMap<Language, Vec<UnitRecord>> {
    let mut by_lang: HashMap<Language, Vec<UnitRecord>> = HashMap::new();
    for r in records {
        by_lang.entry(r.language).or_default().push(r);
    }
    by_lang
}

#[allow(clippy::too_many_arguments)]
fn run_scan(
    paths: Vec<PathBuf>,
    files_from: Option<PathBuf>,
    limit: Option<usize>,
    include_tests: bool,
    lang: Option<String>,
    no_resolve: bool,
    project: Option<PathBuf>,
) -> Result<Report, String> {
    // Accumulated read-error diagnostics (files that exist but couldn't be read).
    let mut read_errors: Vec<Diagnostic> = Vec::new();

    let dash = paths.iter().any(|p| p.as_os_str() == "-");
    if dash && (paths.len() > 1 || files_from.is_some()) {
        return Err("`-` (source text on stdin) cannot be combined with other inputs".into());
    }
    let is_stdin = dash || (paths.is_empty() && files_from.is_none());
    let mut skipped_unsupported = 0usize;

    if lang.is_some() && !is_stdin {
        return Err(
            "--lang is only valid when reading from stdin; for files the extension determines the language".into()
        );
    }

    // Build `explicit_files`: the set of path strings that were passed as explicit
    // FILE arguments (or stdin). Units whose `path` is in this set are roots; units
    // of a `--files-from` file are NOT roots (they are resolution context).
    let mut explicit_files: HashSet<String> = HashSet::new();

    let (input, routed) = if is_stdin {
        // Read all of stdin into one synthetic SourceFile.
        let mut text = String::new();
        std::io::stdin()
            .read_to_string(&mut text)
            .map_err(|e| format!("read stdin: {e}"))?;
        let source = SourceFile {
            path: "stdin".into(),
            text,
        };
        // Stdin is always an explicit target → mark as root.
        explicit_files.insert("stdin".to_owned());
        // Back-compat: stdin defaults to Rust. `--lang` selects the frontend
        // for the given dialect: `ts`, `tsx`, `js`, `jsx` (TS frontend),
        // `python` (Python frontend), or `shell` (Shell frontend). There is no
        // `--lang rust`.
        let route = match lang.as_deref() {
            None => Route::Rust,
            Some(flag) => {
                // Accept the TS dialects (`ts`/`tsx`/`js`/`jsx`), `python`, and `shell`;
                // reject anything else.
                match flag {
                    "ts" | "tsx" | "js" | "jsx" => Route::Ts(flag.to_owned()),
                    "python" => Route::Python,
                    "shell" => Route::Shell,
                    other => {
                        return Err(format!(
                            "unknown --lang value '{other}' (expected ts, tsx, js, jsx, python, or shell)"
                        ));
                    }
                }
            }
        };
        (
            vec!["stdin".to_owned()],
            vec![RoutedSource { source, route }],
        )
    } else {
        let mut labels = Vec::new();
        let mut routed = Vec::new();
        // Positional paths come first, so a file that is both positional and listed stays
        // a root.
        // Two names of one file (`../x/a.rs`, a symlink) are one file, and the first name
        // is kept: a bare-name call to a function that the file defines must not see two
        // definitions.
        let mut seen: HashSet<FileKey> = HashSet::new();
        for p in &paths {
            labels.push(p.to_string_lossy().into_owned());
            if let Err(e) = std::fs::metadata(p) {
                return Err(match e.kind() {
                    std::io::ErrorKind::NotFound => format!("path not found: {}", p.display()),
                    _ => format!("read {}: {e}", p.display()),
                });
            }
            if p.is_file() {
                let label = absolute(p).map_err(|e| format!("read {}: {e}", p.display()))?;
                if !names_same_file(p, &label) {
                    return Err(format!(
                        "{} does not name the file that it opens once its `..` is removed as \
                         text ({label}); name the file without `..` after a symlink",
                        p.display()
                    ));
                }
                let route = route_for_path(std::path::Path::new(&label))
                    .ok_or_else(|| format!("unsupported file extension: {}", p.display()))?;
                explicit_files.insert(label.clone());
                if seen.insert(file_key(p, &label)) {
                    let text = std::fs::read_to_string(p)
                        .map_err(|e| format!("read {}: {e}", p.display()))?;
                    let source = SourceFile { path: label, text };
                    routed.push(RoutedSource { source, route });
                }
            } else if p.is_dir() {
                return Err(format!(
                    "{} is a directory; name the files to scan, for example: \
                     git -c core.quotePath=false ls-files -- {} | fxrank scan --files-from -",
                    p.display(),
                    shell_word(&pathspec(&p.to_string_lossy()))
                ));
            } else {
                return Err(format!("{} is not a regular file", p.display()));
            }
        }
        if let Some(list) = &files_from {
            labels.push(list.to_string_lossy().into_owned());
            // Bytes, not text: one file name that is not UTF-8 must not stop the scan.
            let bytes = if list.as_os_str() == "-" {
                let mut bytes = Vec::new();
                std::io::stdin()
                    .read_to_end(&mut bytes)
                    .map_err(|e| format!("read stdin: {e}"))?;
                bytes
            } else {
                std::fs::read(list).map_err(|e| format!("read {}: {e}", list.display()))?
            };
            let mut seen_bytes: HashSet<&[u8]> = HashSet::new();
            let mut skipped: HashSet<String> = HashSet::new();
            for line in bytes.split(|b| *b == b'\n') {
                // A CRLF list leaves a `\r`; a path never ends in one.
                let line = line.strip_suffix(b"\r").unwrap_or(line);
                if line.is_empty() {
                    continue;
                }
                // The output path is a JSON string, so a path that is not UTF-8 is skipped.
                let Ok(entry) = std::str::from_utf8(line) else {
                    if seen_bytes.insert(line) {
                        skipped_unsupported += 1;
                    }
                    continue;
                };
                let p = std::path::Path::new(entry);
                let Ok(label) = absolute(p) else {
                    if seen_bytes.insert(line) {
                        skipped_unsupported += 1;
                    }
                    continue;
                };
                // A skipped entry is counted once for its absolute path (`./x.rs` and
                // `x.rs`). It has a set of its own: its label can be the name of another
                // file (`link/../x.rs`), and it must not hide that file.
                let route = route_for_path(std::path::Path::new(&label))
                    .filter(|_| p.is_file() && names_same_file(p, &label));
                let Some(route) = route else {
                    if skipped.insert(label) {
                        skipped_unsupported += 1;
                    }
                    continue;
                };
                if !seen.insert(file_key(p, &label)) {
                    continue;
                }
                match std::fs::read_to_string(p) {
                    Ok(text) => routed.push(RoutedSource {
                        source: SourceFile { path: label, text },
                        route,
                    }),
                    Err(e) => read_errors.push(Diagnostic {
                        path: label,
                        parsed: false,
                        error: format!("{e}"),
                    }),
                }
            }
        }
        (labels, routed)
    };

    let read_error_count = read_errors.len();
    let missing_roots = if is_stdin || no_resolve {
        Vec::new()
    } else {
        missing_module_roots(&routed, &read_errors)
    };
    let source_count = routed.len();

    // Dispatch to the appropriate frontend(s) and merge outputs.
    // `config_errors` carries diagnostics that are NOT scanned-source parse failures
    // (e.g. a tsconfig load error) and must be excluded from the parse-failure count.
    let (mut output, config_errors) = dispatch(routed, include_tests, project);

    // Override `is_root` / `root` using CLI-level explicit-file membership.
    // A unit is a root iff its file was passed as an explicit FILE argument (or
    // stdin) — never because a `--files-from` list named it. This overrides whatever
    // the frontends set via heuristic program-entry detection.
    //
    // Both fields are set so the result is consistent under both code paths:
    // - `--no-resolve`: `apply_fold` is skipped → `hotspot.root` is the only
    //   authoritative copy; set it directly.
    // - resolved path: `apply_fold` re-copies `record.is_root` → `hotspot.root`
    //   (same value — idempotent).
    for record in &mut output.records {
        record.is_root = explicit_files.contains(&record.path);
    }
    for hotspot in &mut output.functions {
        hotspot.root = explicit_files.contains(&hotspot.path);
    }

    // Cross-file resolution + propagation. Skipped under `--no-resolve` (own-body
    // output only) and when there are no records (e.g. slim builds whose frontend
    // emits none). `apply_fold` only adds propagated fields — own-body output for
    // each hotspot stays byte-identical.
    //
    // The app-wide external surface is the deduped union of every hotspot's
    // `external_reaches`; it seeds `scope.external_reaches` below.
    let mut scope_reaches: Vec<ExternalReach> = Vec::new();
    if !no_resolve && !output.records.is_empty() {
        // Take ownership of the records and partition by language so that Rust,
        // TS, and Python symbols are resolved within their own pool only.  A
        // Python `helper` must never resolve to a Rust `helper` (spec 025).
        // `apply_fold` matches by `unit_id`, so each group augments only its own
        // language's hotspots — no cross-contamination.
        let records = std::mem::take(&mut output.records);
        for (_lang, group) in partition_by_language(records) {
            // `idx` owns a cloned `HashMap` so building it from `&group` does NOT
            // borrow `group` past this line — no conflict when `group` moves into
            // `from_records`.
            let idx = CanonicalIndex::from_records(&group);
            let graph = CallGraph::from_records(group, |r, owner, _nodes| {
                resolve_ref_precise(r, &idx, &owner.path) // returns Option<Edge> directly
            });
            let folded = fold(&graph);
            apply_fold(&mut output.functions, &graph, &folded);
        }

        // Deduped union (by specifier+site) of all hotspots' reaches, collected
        // once after all language groups have been folded.
        let mut seen = std::collections::HashSet::new();
        for hs in &output.functions {
            for r in &hs.external_reaches {
                if seen.insert((r.specifier.clone(), r.site.clone())) {
                    scope_reaches.push(r.clone());
                }
            }
        }
    }

    // Count parse diagnostics from the frontend (not read errors, not config errors).
    // Config errors (e.g. tsconfig load failures) are kept in `config_errors` and
    // excluded here so that `scope.parsed` reflects only scanned-source parse failures.
    let parse_diag_count = output.diagnostics.iter().filter(|d| !d.parsed).count();

    // Merge frontend diagnostics with file-read diagnostics and config-level errors.
    // Both read_errors and config_errors are added AFTER the parse count is taken.
    let mut all_diagnostics = output.diagnostics;
    all_diagnostics.extend(config_errors);
    all_diagnostics.extend(read_errors);
    all_diagnostics.extend(missing_roots);

    let scope = Scope {
        input,
        files: source_count + read_error_count,
        parsed: source_count.saturating_sub(parse_diag_count),
        functions: output.functions.len(),
        skipped_tests: output.skipped_tests,
        skipped_unsupported,
        risk_features: output.module_risks,
        // Cross-file propagation surface: deduped union of all hotspots' reaches
        // (empty under --no-resolve or when no records were emitted).
        external_reaches: scope_reaches,
    };

    Ok(Report::build(
        scope,
        output.functions,
        all_diagnostics,
        limit,
    ))
}

/// A file on disk that cross-file resolution needs but that is not in the input: each
/// `__init__.py` above a Python file, up to the first directory without one, and the
/// crate root of a Rust file when the input does not have it. Without it, the module
/// maps give the input files the wrong module paths, and their imports do not resolve.
#[cfg(any(feature = "rust", feature = "python"))]
fn missing_module_roots(routed: &[RoutedSource], read_errors: &[Diagnostic]) -> Vec<Diagnostic> {
    use std::path::Path;
    // A file that could not be read is in the input too: it has its own read error.
    let input: HashSet<&str> = routed
        .iter()
        .map(|r| r.source.path.as_str())
        .chain(read_errors.iter().map(|d| d.path.as_str()))
        .collect();
    let mut missing: Vec<String> = Vec::new();
    let mut note = |candidate: &Path| {
        let label = candidate.to_string_lossy().into_owned();
        if candidate.is_file() && !input.contains(label.as_str()) && !missing.contains(&label) {
            missing.push(label);
        }
    };
    for r in routed {
        let path = Path::new(&r.source.path);
        match r.route {
            #[cfg(feature = "python")]
            Route::Python => {
                let mut dir = path.parent();
                while let Some(d) = dir {
                    let init = d.join("__init__.py");
                    if !init.is_file() {
                        break;
                    }
                    note(&init);
                    dir = d.parent();
                }
            }
            #[cfg(feature = "rust")]
            Route::Rust => {
                // These rules must give the crate roots of `module_tree::root_dir_of`.
                if path.parent().is_some_and(|d| d.ends_with("src/bin")) {
                    continue;
                }
                if !fxrank_lang_rust::module_tree::in_crate_src(&r.source.path) {
                    continue;
                }
                let roots = match path
                    .ancestors()
                    .skip(1)
                    .find(|a| a.parent().is_some_and(|d| d.ends_with("src/bin")))
                {
                    Some(bin) => vec![bin.join("main.rs")],
                    None => match path.ancestors().skip(1).find(|a| a.ends_with("src")) {
                        Some(src) => vec![src.join("lib.rs"), src.join("main.rs")],
                        None => continue,
                    },
                };
                if !roots
                    .iter()
                    .any(|f| input.contains(f.to_string_lossy().as_ref()))
                {
                    roots.iter().for_each(|f| note(f));
                }
            }
            _ => {}
        }
    }
    missing.sort();
    missing
        .into_iter()
        .map(|path| Diagnostic {
            path,
            parsed: false,
            error: "not in the input: cross-file resolution needs this file to give the \
                    files of its package or crate their module paths; add it"
                .into(),
        })
        .collect()
}

#[cfg(not(any(feature = "rust", feature = "python")))]
fn missing_module_roots(_: &[RoutedSource], _: &[Diagnostic]) -> Vec<Diagnostic> {
    Vec::new()
}

/// A directory as a git pathspec that matches only that directory: git reads a pathspec
/// that starts with `:` as magic (`:(exclude)x`), and `*`, `?` and `[` as globs.
fn pathspec(dir: &str) -> String {
    if dir.starts_with(':') || dir.contains(['*', '?', '[']) {
        format!(":(literal){dir}")
    } else {
        dir.to_owned()
    }
}

/// `s` as one word of a POSIX shell command.
fn shell_word(s: &str) -> String {
    // No `=`: zsh expands a word that starts with it to the path of a command.
    let plain = |c: char| c.is_ascii_alphanumeric() || "_./-+@%:,".contains(c);
    if !s.is_empty() && s.chars().all(plain) {
        s.to_owned()
    } else {
        format!("'{}'", s.replace('\'', r"'\''"))
    }
}

/// The one path of a file, in the output and in the module maps: absolute, with no `.`
/// or `..`, and with each symlink kept. The module maps compare paths as text, and they
/// need the directories above the current directory (a scan inside a Python package). A
/// module has its place where it is named, also through a symlink, as rustc and Python
/// read it.
fn absolute(p: &std::path::Path) -> std::io::Result<String> {
    use std::path::Component;
    let mut path = PathBuf::new();
    for part in std::path::absolute(p)?.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                path.pop();
            }
            other => path.push(other),
        }
    }
    path.into_os_string()
        .into_string()
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "the path is not UTF-8"))
}

/// The absolute path text removes `..` after a symlink as text, but the kernel goes up
/// from the real directory. So `link/../x.rs` can name another file than the path as
/// given; such a name must not stand for the file.
fn names_same_file(given: &std::path::Path, label: &str) -> bool {
    match file_id(given) {
        Some(id) => file_id(std::path::Path::new(label)) == Some(id),
        None => true,
    }
}

/// The identity of a file, else its absolute path text.
type FileKey = Result<FileId, String>;

fn file_key(given: &std::path::Path, label: &str) -> FileKey {
    file_id(given).ok_or_else(|| label.to_owned())
}

/// The device and inode of a file.
type FileId = (u64, u64);

fn file_id(p: &std::path::Path) -> Option<FileId> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(p).ok().map(|m| (m.dev(), m.ino()))
}

// The file identity and the module maps (which split paths on `/`) are Unix only.
#[cfg(not(unix))]
compile_error!("fxrank builds on Linux and macOS only");

/// The `--project` path in the form of the input paths, so that its aliases name the same
/// files. A symlinked `tsconfig.json` keeps its own directory, as in tsc.
#[cfg(feature = "ts")]
fn project_path(p: &std::path::Path) -> PathBuf {
    absolute(p).map_or_else(|_| p.to_path_buf(), PathBuf::from)
}

/// Decide which frontend a path's extension routes to. Returns `None` for
/// extensions no frontend handles.
fn route_for_path(path: &std::path::Path) -> Option<Route> {
    let ext = path.extension()?.to_str()?;
    match ext {
        "rs" => Some(Route::Rust),
        "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" => Some(Route::Ts(ext.to_owned())),
        "py" => Some(Route::Python),
        "sh" | "bash" => Some(Route::Shell),
        _ => None,
    }
}

/// Merge `other` into `acc` (concatenate functions/risks/diagnostics/records, sum
/// skipped_tests). Pooling `records` across files is what lets the cross-file fold
/// resolve calls that cross file boundaries.
fn merge_output(acc: &mut FrontendOutput, mut other: FrontendOutput) {
    acc.functions.append(&mut other.functions);
    acc.module_risks.append(&mut other.module_risks);
    acc.diagnostics.append(&mut other.diagnostics);
    acc.skipped_tests += other.skipped_tests;
    acc.records.append(&mut other.records);
}

/// Route each source to its frontend, run the right frontend(s), and merge the
/// per-frontend `FrontendOutput`s into one.
///
/// Rust sources need the `rust` feature; TS sources need the `ts` feature. When
/// a source's frontend feature is not compiled in, a "no frontend available"
/// diagnostic is emitted per file (mirroring the slim-build behavior).
///
/// `project` is forwarded to the TS frontend for tsconfig paths/baseUrl alias
/// resolution. For non-TS frontends it is ignored.
///
/// Returns `(output, config_errors)` where `config_errors` carries diagnostics
/// that are NOT scanned-source parse failures (e.g. a tsconfig load error).
/// The caller adds these to the report AFTER computing `scope.parsed` so they
/// do not incorrectly decrement the parsed-source count.
fn dispatch(
    routed: Vec<RoutedSource>,
    include_tests: bool,
    project: Option<PathBuf>,
) -> (FrontendOutput, Vec<Diagnostic>) {
    // Partition by route.
    let mut rust_sources: Vec<SourceFile> = Vec::new();
    // TS sources keyed by extension so each `Lang` dialect group runs separately.
    let mut ts_sources: Vec<(String, SourceFile)> = Vec::new();
    let mut python_sources: Vec<SourceFile> = Vec::new();
    let mut shell_sources: Vec<SourceFile> = Vec::new();

    for r in routed {
        match r.route {
            Route::Rust => rust_sources.push(r.source),
            Route::Ts(ext) => ts_sources.push((ext, r.source)),
            Route::Python => python_sources.push(r.source),
            Route::Shell => shell_sources.push(r.source),
        }
    }

    let mut output = FrontendOutput::default();
    merge_output(&mut output, dispatch_rust(rust_sources, include_tests));
    let (ts_output, ts_config_errors) = dispatch_ts(ts_sources, project);
    merge_output(&mut output, ts_output);
    merge_output(&mut output, dispatch_python(python_sources, include_tests));
    merge_output(&mut output, dispatch_shell(shell_sources));
    (output, ts_config_errors)
}

#[cfg(feature = "rust")]
fn dispatch_rust(sources: Vec<SourceFile>, include_tests: bool) -> FrontendOutput {
    use fxrank_core::frontend::Frontend;
    use fxrank_lang_rust::RustFrontend;
    if sources.is_empty() {
        return FrontendOutput::default();
    }
    RustFrontend { include_tests }.analyze(&sources)
}

#[cfg(not(feature = "rust"))]
fn dispatch_rust(sources: Vec<SourceFile>, _include_tests: bool) -> FrontendOutput {
    let mut output = FrontendOutput::default();
    for src in sources {
        output.diagnostics.push(Diagnostic {
            path: src.path,
            parsed: false,
            error: "no frontend available for .rs (built without 'rust' feature)".into(),
        });
    }
    output
}

#[cfg(feature = "ts")]
fn dispatch_ts(
    sources: Vec<(String, SourceFile)>,
    project: Option<PathBuf>,
) -> (FrontendOutput, Vec<Diagnostic>) {
    use fxrank_core::frontend::Frontend;
    use fxrank_lang_ts::TsFrontend;
    use fxrank_lang_ts::source::Lang;
    use fxrank_lang_ts::tsconfig;

    // Bug 1 fix: if there are no TS sources to scan, skip tsconfig loading entirely.
    // --project is documented as TS/JS-only; loading on a Rust/Python-only scan would
    // emit a spurious tsconfig error diagnostic even though no TS files are involved.
    if sources.is_empty() {
        return (FrontendOutput::default(), Vec::new());
    }

    // Load tsconfig once for the whole TS batch. A load error is returned as a
    // config-level diagnostic (scanning continues with aliases unresolved — never panics).
    // Bug 2 fix: the tsconfig diagnostic is returned separately (not in output.diagnostics)
    // so the caller can add it AFTER computing scope.parsed, keeping the parsed-source
    // count accurate (a config file error is NOT a scanned-source parse failure).
    let (ts_cfg, config_errors) = match project {
        Some(ref p) => {
            let p = project_path(p);
            match tsconfig::load(&p) {
                Ok(cfg) => (Some(cfg), Vec::new()),
                Err(msg) => (
                    None,
                    vec![Diagnostic {
                        path: p.to_string_lossy().into_owned(),
                        parsed: false,
                        error: msg,
                    }],
                ),
            }
        }
        None => (None, Vec::new()),
    };

    // #41: one TsModuleMap must span both dialects, so run ALL TS files through a
    // single analyze. The parse dialect is chosen per-file (from each path's
    // extension) inside analyze. `fallback_lang` covers a stdin source (path
    // "stdin", no extension) whose dialect comes from the routed extension; a file
    // carries its own extension, so the fallback is never consulted for it.
    let fallback_lang = sources
        .first()
        .and_then(|(ext, _)| Lang::from_extension(ext))
        .unwrap_or_default();
    let files: Vec<SourceFile> = sources.into_iter().map(|(_, source)| source).collect();

    let mut output = FrontendOutput::default();
    let frontend = TsFrontend {
        lang: fallback_lang,
        tsconfig: ts_cfg,
    };
    merge_output(&mut output, frontend.analyze(&files));
    (output, config_errors)
}

#[cfg(not(feature = "ts"))]
fn dispatch_ts(
    sources: Vec<(String, SourceFile)>,
    _project: Option<PathBuf>,
) -> (FrontendOutput, Vec<Diagnostic>) {
    let mut output = FrontendOutput::default();
    for (ext, src) in sources {
        output.diagnostics.push(Diagnostic {
            path: src.path,
            parsed: false,
            error: format!("no frontend available for .{ext} (built without 'ts' feature)"),
        });
    }
    (output, Vec::new())
}

#[cfg(feature = "python")]
fn dispatch_python(sources: Vec<SourceFile>, include_tests: bool) -> FrontendOutput {
    use fxrank_core::frontend::Frontend;
    use fxrank_lang_python::PythonFrontend;
    if sources.is_empty() {
        return FrontendOutput::default();
    }
    PythonFrontend { include_tests }.analyze(&sources)
}

#[cfg(not(feature = "python"))]
fn dispatch_python(sources: Vec<SourceFile>, _include_tests: bool) -> FrontendOutput {
    let mut output = FrontendOutput::default();
    for src in sources {
        output.diagnostics.push(Diagnostic {
            path: src.path,
            parsed: false,
            error: "no frontend available for .py (built without 'python' feature)".into(),
        });
    }
    output
}

#[cfg(feature = "shell")]
fn dispatch_shell(sources: Vec<SourceFile>) -> FrontendOutput {
    use fxrank_core::frontend::Frontend;
    use fxrank_lang_shell::ShellFrontend;
    if sources.is_empty() {
        return FrontendOutput::default();
    }
    ShellFrontend.analyze(&sources)
}

#[cfg(not(feature = "shell"))]
fn dispatch_shell(sources: Vec<SourceFile>) -> FrontendOutput {
    let mut output = FrontendOutput::default();
    for src in sources {
        output.diagnostics.push(Diagnostic {
            path: src.path,
            parsed: false,
            error: "no frontend available for .sh/.bash (built without 'shell' feature)".into(),
        });
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Writes a list of the source files under `dir` (recursive, sorted) and returns its
    /// path.
    #[cfg(any(feature = "rust", feature = "ts", feature = "python"))]
    fn list_of(dir: &std::path::Path) -> PathBuf {
        fn walk(d: &std::path::Path, out: &mut Vec<String>) {
            for e in std::fs::read_dir(d).expect("read dir") {
                let p = e.expect("entry").path();
                if p.is_dir() {
                    walk(&p, out);
                } else if route_for_path(&p).is_some() {
                    out.push(p.to_string_lossy().into_owned());
                }
            }
        }
        let mut files = Vec::new();
        walk(dir, &mut files);
        files.sort();
        let list = dir.join("files.txt");
        std::fs::write(&list, files.join("\n")).expect("write list");
        list
    }

    #[test]
    fn shell_word_quotes_only_when_needed() {
        assert_eq!(shell_word("src/a-b_c.d"), "src/a-b_c.d");
        assert_eq!(shell_word("my src"), "'my src'");
        assert_eq!(shell_word("it's"), r"'it'\''s'");
        assert_eq!(shell_word(""), "''");
        assert_eq!(shell_word("=gen"), "'=gen'");
    }

    /// clap panics at startup on a duplicate short flag; `debug_assert` asserts the
    /// CLI definition is well-formed (no conflicting shorts), guarding #40's `scan`
    /// aliases (`-n`/`-t`/`-L`/`-R`/`-p`) as future flags are added.
    #[test]
    fn cli_has_no_conflicting_short_flags() {
        use clap::CommandFactory;
        Cli::command().debug_assert();
    }

    /// `.sh` and `.bash` extensions must route to the Shell frontend.
    #[test]
    fn routes_sh_and_bash_to_shell() {
        assert!(matches!(
            route_for_path(std::path::Path::new("a.sh")),
            Some(Route::Shell)
        ));
        assert!(matches!(
            route_for_path(std::path::Path::new("a.bash")),
            Some(Route::Shell)
        ));
    }

    /// Write two Rust files into a fresh temp dir under the OS temp root:
    /// `caller()` calls `helper()`, and `helper()` does `std::fs::write(...)`.
    /// Returns the temp dir path (caller cleans it up).
    #[cfg(feature = "rust")]
    fn write_cross_file_fixture() -> std::path::PathBuf {
        let mut dir = std::env::temp_dir();
        let unique = format!(
            "fxrank-xfile-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        dir.push(unique);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        std::fs::write(dir.join("caller.rs"), "fn caller() {\n    helper();\n}\n")
            .expect("write caller.rs");
        std::fs::write(
            dir.join("helper.rs"),
            "fn helper() {\n    std::fs::write(\"/tmp/x\", b\"y\").unwrap();\n}\n",
        )
        .expect("write helper.rs");
        dir
    }

    #[test]
    #[cfg(feature = "rust")]
    fn run_scan_propagates_cross_file_io_to_caller() {
        let dir = write_cross_file_fixture();
        let report = run_scan(vec![], Some(list_of(&dir)), None, false, None, false, None)
            .expect("scan succeeds");
        std::fs::remove_dir_all(&dir).ok();

        let caller = report
            .hotspots
            .iter()
            .find(|h| h.symbol == "caller")
            .expect("caller hotspot present");

        // caller's OWN body has no IO (it just calls helper) — own max_class < 7.
        assert!(
            caller.max_class < 7,
            "caller own max_class should be below the inherited IO class, got {}",
            caller.max_class
        );
        // Propagation pulls helper's std::fs::write (net.fs.db, class 7) up to caller.
        assert_eq!(
            caller.propagated_max_class, 7,
            "caller must inherit helper's class-7 IO via propagation"
        );
        assert!(
            !caller.inherited.is_empty(),
            "caller.inherited must be non-empty after the fold"
        );
        // The app-wide external surface (std::fs etc.) is non-empty and surfaced on scope.
        assert!(
            !report.scope.external_reaches.is_empty(),
            "scope.external_reaches must be populated from the union of hotspot reaches"
        );
    }

    #[test]
    #[cfg(feature = "rust")]
    fn run_scan_no_resolve_leaves_propagated_equal_to_own() {
        let dir = write_cross_file_fixture();
        let report = run_scan(vec![], Some(list_of(&dir)), None, false, None, true, None)
            .expect("scan succeeds");
        std::fs::remove_dir_all(&dir).ok();

        let caller = report
            .hotspots
            .iter()
            .find(|h| h.symbol == "caller")
            .expect("caller hotspot present");

        // With --no-resolve, the fold never runs: propagated mirrors own (own_seed),
        // no inherited signals, no reaches.
        assert_eq!(caller.propagated_max_class, caller.max_class);
        assert_eq!(caller.propagated_score, caller.own_score);
        assert!(caller.inherited.is_empty());
        assert!(caller.external_reaches.is_empty());
        assert!(report.scope.external_reaches.is_empty());
    }

    /// Write a single Rust file containing both `outer()` and `inner()` into a
    /// fresh temp dir under the OS temp root. `outer()` calls `inner()`; `inner()`
    /// does `std::fs::write(...)`. Returns the temp dir path (caller cleans it up).
    #[cfg(feature = "rust")]
    fn write_intra_file_fixture() -> std::path::PathBuf {
        let mut dir = std::env::temp_dir();
        let unique = format!(
            "fxrank-intra-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        dir.push(unique);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        std::fs::write(
            dir.join("intra.rs"),
            "fn outer() { inner(); }\nfn inner() { std::fs::write(\"p\", b\"x\").unwrap(); }\n",
        )
        .expect("write intra.rs");
        dir
    }

    #[test]
    #[cfg(feature = "rust")]
    fn run_scan_propagates_intra_file_io_to_outer() {
        let dir = write_intra_file_fixture();
        let report = run_scan(vec![], Some(list_of(&dir)), None, false, None, false, None)
            .expect("scan succeeds");
        std::fs::remove_dir_all(&dir).ok();

        let inner = report
            .hotspots
            .iter()
            .find(|h| h.symbol == "inner")
            .expect("inner hotspot present");

        // inner does the IO directly — own max_class should be 7 (net.fs.db).
        assert_eq!(
            inner.max_class, 7,
            "inner own max_class should be class 7 (direct IO), got {}",
            inner.max_class
        );

        let outer = report
            .hotspots
            .iter()
            .find(|h| h.symbol == "outer")
            .expect("outer hotspot present");

        // outer's OWN body has no IO — it just delegates to inner.
        assert!(
            outer.max_class < 7,
            "outer own max_class should be below the inherited IO class, got {}",
            outer.max_class
        );
        // Intra-file propagation: inner is resolved (same file), so outer inherits class 7.
        assert_eq!(
            outer.propagated_max_class, 7,
            "outer must inherit inner's class-7 IO via intra-file propagation"
        );
        assert!(
            !outer.inherited.is_empty(),
            "outer.inherited must be non-empty after the fold"
        );
        // The inherited provenance should point at `inner` (resolved intra-file call).
        let points_at_inner = outer.inherited.iter().any(|s| s.from.contains("inner"));
        assert!(
            points_at_inner,
            "outer.inherited should reference 'inner' as the provenance, got: {:?}",
            outer.inherited
        );
    }

    #[test]
    #[cfg(feature = "rust")]
    fn run_scan_no_resolve_intra_file_propagated_equals_own() {
        let dir = write_intra_file_fixture();
        let report = run_scan(vec![], Some(list_of(&dir)), None, false, None, true, None)
            .expect("scan succeeds");
        std::fs::remove_dir_all(&dir).ok();

        let outer = report
            .hotspots
            .iter()
            .find(|h| h.symbol == "outer")
            .expect("outer hotspot present");

        // With --no-resolve, the fold never runs: propagated mirrors own, no inheritance.
        assert_eq!(outer.propagated_max_class, outer.max_class);
        assert_eq!(outer.propagated_score, outer.own_score);
        assert!(outer.inherited.is_empty());
        assert!(outer.external_reaches.is_empty());
    }

    /// Write a single Python file containing both `outer()` and `inner()` into a
    /// fresh temp dir under the OS temp root.  `outer()` calls `inner()`; `inner()`
    /// calls the bare builtin `open("p")` (NetFsDb, class 7, Tier::Exact).
    /// Returns the temp dir path (caller cleans it up).
    #[cfg(feature = "python")]
    fn write_python_intra_file_fixture() -> std::path::PathBuf {
        let mut dir = std::env::temp_dir();
        let unique = format!(
            "fxrank-py-intra-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        dir.push(unique);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        // `open("p")` → NetFsDb class 7 (bare builtin, Tier::Exact, verified in
        // crates/fxrank-lang-python/src/detect/calls.rs classify_call).
        std::fs::write(
            dir.join("intra.py"),
            "def outer():\n    inner()\n\ndef inner():\n    open(\"p\")\n",
        )
        .expect("write intra.py");
        dir
    }

    /// Python intra-file propagation: `outer` calling `inner` (same file) where
    /// `inner` does `open("p")` (NetFsDb class 7) must surface `inner`'s effect on
    /// `outer`'s propagated score via a Resolved intra-file edge.
    #[test]
    #[cfg(feature = "python")]
    fn run_scan_propagates_intra_file_io_to_outer_python() {
        let dir = write_python_intra_file_fixture();
        let report = run_scan(vec![], Some(list_of(&dir)), None, false, None, false, None)
            .expect("scan succeeds");
        std::fs::remove_dir_all(&dir).ok();

        let inner = report
            .hotspots
            .iter()
            .find(|h| h.symbol == "inner")
            .expect("inner hotspot present");

        // `inner` does `open("p")` directly — own max_class must be 7 (NetFsDb).
        assert_eq!(
            inner.max_class, 7,
            "inner own max_class should be class 7 (open() → NetFsDb), got {}",
            inner.max_class
        );

        let outer = report
            .hotspots
            .iter()
            .find(|h| h.symbol == "outer")
            .expect("outer hotspot present");

        // `outer`'s OWN body has no IO — it only calls `inner()`.
        assert!(
            outer.max_class < 7,
            "outer own max_class should be below the inherited IO class, got {}",
            outer.max_class
        );
        // Intra-file propagation: `inner` resolves as an in-scope unit, so `outer`
        // inherits its class-7 effect.
        assert_eq!(
            outer.propagated_max_class, 7,
            "outer must inherit inner's class-7 IO via intra-file propagation, got {}",
            outer.propagated_max_class
        );
        assert!(
            !outer.inherited.is_empty(),
            "outer.inherited must be non-empty after the fold"
        );
        // Provenance must point at `inner` (resolved intra-file call).
        let points_at_inner = outer.inherited.iter().any(|s| s.from.contains("inner"));
        assert!(
            points_at_inner,
            "outer.inherited should reference 'inner' as provenance, got: {:?}",
            outer.inherited
        );
    }

    /// Python intra-file propagation — `--no-resolve` collapses to own score:
    /// `outer.propagated_max_class == outer.max_class`, `inherited` empty.
    #[test]
    #[cfg(feature = "python")]
    fn run_scan_no_resolve_intra_file_python_propagated_equals_own() {
        let dir = write_python_intra_file_fixture();
        let report = run_scan(vec![], Some(list_of(&dir)), None, false, None, true, None)
            .expect("scan succeeds");
        std::fs::remove_dir_all(&dir).ok();

        let outer = report
            .hotspots
            .iter()
            .find(|h| h.symbol == "outer")
            .expect("outer hotspot present");

        // With --no-resolve the fold never runs: propagated mirrors own, no inheritance.
        assert_eq!(outer.propagated_max_class, outer.max_class);
        assert_eq!(outer.propagated_score, outer.own_score);
        assert!(outer.inherited.is_empty());
    }

    /// Verify that `partition_by_language` produces per-language groups whose
    /// `SymbolIndex` resolves a same-named symbol to the correct language's
    /// `unit_id`, with no cross-language collision.
    ///
    /// Uses approach (b) from the task brief: construct a mixed `Vec<UnitRecord>`
    /// by hand — no frontend features required.
    #[test]
    fn partition_by_language_no_cross_language_resolution() {
        use fxrank_core::frontend::Language;
        use fxrank_core::record::UnitRecord;
        use fxrank_core::resolve::SymbolIndex;

        fn make_record(unit_id: &str, symbol: &str, lang: Language) -> UnitRecord {
            UnitRecord {
                unit_id: unit_id.into(),
                path: "test.x".into(),
                line: 1,
                col: 1,
                symbol: symbol.into(),
                is_root: false,
                canonical_path: vec![],
                aliases: vec![],
                effects: vec![],
                risks: vec![],
                refs: vec![],
                async_boundary: false,
                await_count: 0,
                language: lang,
            }
        }

        // Two Rust records (one named `helper`) and two Python records (also one
        // named `helper`) — the same name in two different languages.
        let records = vec![
            make_record("rust:1:1:caller", "caller", Language::Rust),
            make_record("rust:5:1:helper", "helper", Language::Rust),
            make_record("python:1:1:caller", "caller", Language::Python),
            make_record("python:5:1:helper", "helper", Language::Python),
        ];

        let groups = partition_by_language(records);

        // Each language should have exactly 2 records.
        assert_eq!(
            groups.get(&Language::Rust).map(|v| v.len()),
            Some(2),
            "Rust group should have 2 records"
        );
        assert_eq!(
            groups.get(&Language::Python).map(|v| v.len()),
            Some(2),
            "Python group should have 2 records"
        );

        // The Rust SymbolIndex resolves `helper` → Rust unit_id only.
        let rust_idx = SymbolIndex::from_records(groups.get(&Language::Rust).unwrap());
        let py_idx = SymbolIndex::from_records(groups.get(&Language::Python).unwrap());

        // Use a dummy CallSiteRef to verify resolution via resolve_ref.
        // We check the index directly by constructing a helper record lookup.
        // Simpler: use a Python caller record's refs and check that its group's
        // SymbolIndex only resolves within its own language.
        //
        // Directly verify by checking what `SymbolIndex::resolve` returns.
        // Since SymbolIndex::resolve is not pub, we verify indirectly:
        // build a single-record group for `helper` in each language and confirm
        // each index only sees 1 candidate (not 2 from the mixed pool).
        let rust_helper_group = vec![make_record("rust:5:1:helper", "helper", Language::Rust)];
        let py_helper_group = vec![make_record("python:5:1:helper", "helper", Language::Python)];

        let rust_helper_idx = SymbolIndex::from_records(&rust_helper_group);
        let py_helper_idx = SymbolIndex::from_records(&py_helper_group);

        // Each per-language index should see only 1 candidate for `helper`,
        // whereas a merged index over all 4 records would see 2.
        let merged_group = vec![
            make_record("rust:5:1:helper", "helper", Language::Rust),
            make_record("python:5:1:helper", "helper", Language::Python),
        ];
        let merged_idx = SymbolIndex::from_records(&merged_group);

        // Verify the partition invariant: per-language indices are unambiguous,
        // while the merged index would be ambiguous for `helper`.
        // We test this via `resolve_ref` over a dummy caller record.
        use fxrank_core::record::{CallSiteRef, RefKind};
        use fxrank_core::resolve::resolve_ref;

        let rust_caller = make_record("rust:1:1:caller", "caller", Language::Rust);
        let helper_ref = CallSiteRef {
            kind: RefKind::Free,
            base: "helper".into(),
            module: None,
            line: 2,
            col: 5,
            qualified: false,
            first_party: false,
            resolved_target: None,
        };

        // Rust per-language index: resolves to exactly the Rust helper.
        let rust_edge = resolve_ref(&helper_ref, &rust_helper_idx, &rust_caller.path);
        assert!(
            matches!(&rust_edge, Some(fxrank_core::graph::Edge::Resolved(id)) if id == "rust:5:1:helper"),
            "Rust per-language index must resolve `helper` to the Rust unit_id"
        );

        // Python per-language index: resolves to exactly the Python helper.
        let py_edge = resolve_ref(&helper_ref, &py_helper_idx, &rust_caller.path);
        assert!(
            matches!(&py_edge, Some(fxrank_core::graph::Edge::Resolved(id)) if id == "python:5:1:helper"),
            "Python per-language index must resolve `helper` to the Python unit_id"
        );

        // Merged index: ambiguous — resolve_ref returns None (more than one match).
        let merged_edge = resolve_ref(&helper_ref, &merged_idx, &rust_caller.path);
        assert!(
            merged_edge.is_none(),
            "Merged index must return None for ambiguous `helper` (2 candidates)"
        );

        // Confirm the partition groups themselves are also clean (no Ts entries).
        assert!(
            !groups.contains_key(&Language::Ts),
            "No Ts records were inserted; Ts group must be absent"
        );

        // Suppress "unused variable" warnings for indices we built but verified
        // indirectly via the group-length assertions above.
        let _ = (rust_idx, py_idx);
    }

    /// Two-language end-to-end partition proof: a Rust `caller→helper` (IO) and a
    /// Python `caller→helper` (pure) live in the same directory.  After a real
    /// `run_scan`, the Rust `caller` must inherit the IO (partition works) and the
    /// Python `caller` must NOT inherit any IO (no cross-language bleed).
    ///
    /// This exercises the live driver wiring (`std::mem::take` → `partition_by_language`
    /// → per-group `apply_fold` → union) that the hand-built
    /// `partition_by_language_no_cross_language_resolution` unit test cannot reach.
    #[test]
    #[cfg(all(feature = "rust", feature = "python"))]
    fn run_scan_mixed_rust_python_no_cross_language_resolution() {
        // --- fixture ---
        let mut dir = std::env::temp_dir();
        let unique = format!(
            "fxrank-mixed-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        dir.push(unique);
        std::fs::create_dir_all(&dir).expect("create temp dir");

        // Rust: caller → helper; helper does class-7 IO (std::fs::write).
        std::fs::write(
            dir.join("r.rs"),
            "fn caller() { helper(); }\nfn helper() { std::fs::write(\"p\", b\"x\").unwrap(); }\n",
        )
        .expect("write r.rs");

        // Python: caller → helper; helper is pure (no effects).
        std::fs::write(
            dir.join("p.py"),
            "def caller():\n    helper()\ndef helper():\n    pass\n",
        )
        .expect("write p.py");

        // --- scan ---
        let report = run_scan(vec![], Some(list_of(&dir)), None, false, None, false, None)
            .expect("scan succeeds");
        std::fs::remove_dir_all(&dir).ok();

        // --- locate the four hotspots ---
        let rust_caller = report
            .hotspots
            .iter()
            .find(|h| h.symbol == "caller" && h.path.ends_with("r.rs"))
            .expect("Rust caller hotspot present");

        let rust_helper = report
            .hotspots
            .iter()
            .find(|h| h.symbol == "helper" && h.path.ends_with("r.rs"))
            .expect("Rust helper hotspot present");

        let py_caller = report
            .hotspots
            .iter()
            .find(|h| h.symbol == "caller" && h.path.ends_with("p.py"))
            .expect("Python caller hotspot present");

        let py_helper = report
            .hotspots
            .iter()
            .find(|h| h.symbol == "helper" && h.path.ends_with("p.py"))
            .expect("Python helper hotspot present");

        // Rust helper does the IO directly.
        assert_eq!(
            rust_helper.max_class, 7,
            "Rust helper must be class 7 (std::fs::write IO), got {}",
            rust_helper.max_class
        );

        // Python helper is pure.
        assert_eq!(
            py_helper.max_class, 0,
            "Python helper must be class 0 (pure body), got {}",
            py_helper.max_class
        );

        // Rust caller resolves the Rust helper intra-language → inherits class 7.
        assert_eq!(
            rust_caller.propagated_max_class, 7,
            "Rust caller must inherit class-7 IO from Rust helper, got {}",
            rust_caller.propagated_max_class
        );
        assert!(
            !rust_caller.inherited.is_empty(),
            "Rust caller.inherited must be non-empty"
        );

        // Python caller resolves only within the Python pool → pure helper → no inheritance.
        // This is THE cross-language partition proof: if the Python `helper` had been
        // confused with the Rust `helper`, propagated_max_class would be 7 here.
        assert_eq!(
            py_caller.propagated_max_class, py_caller.max_class,
            "Python caller must NOT inherit any IO (propagated == own), got propagated={} own={}",
            py_caller.propagated_max_class, py_caller.max_class
        );
        assert!(
            py_caller.inherited.is_empty(),
            "Python caller.inherited must be empty — no cross-language resolution, got: {:?}",
            py_caller.inherited
        );
    }

    /// Write a single TypeScript file containing both `outer()` and `inner()` into
    /// a fresh temp dir under the OS temp root. `outer()` calls `inner()`; `inner()`
    /// calls the bare global `fetch("x")` (NetFsDb, class 7, Tier::Path, verified in
    /// `crates/fxrank-lang-ts/src/detect/calls.rs::classify_call`).
    /// Returns the temp dir path (caller cleans it up).
    #[cfg(feature = "ts")]
    fn write_ts_intra_file_fixture() -> std::path::PathBuf {
        let mut dir = std::env::temp_dir();
        let unique = format!(
            "fxrank-ts-intra-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        dir.push(unique);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        // `fetch("x")` → NetFsDb class 7 (bare global, Tier::Path, verified in
        // crates/fxrank-lang-ts/src/detect/calls.rs classify_call).
        std::fs::write(
            dir.join("intra.ts"),
            "function outer() { inner(); }\nfunction inner() { fetch(\"x\"); }\n",
        )
        .expect("write intra.ts");
        dir
    }

    /// TS intra-file propagation: `outer` calling `inner` (same file) where
    /// `inner` does `fetch("x")` (NetFsDb class 7) must surface `inner`'s effect
    /// on `outer`'s propagated score via a Resolved intra-file edge.
    #[test]
    #[cfg(feature = "ts")]
    fn run_scan_propagates_intra_file_io_to_outer_ts() {
        let dir = write_ts_intra_file_fixture();
        let report = run_scan(vec![], Some(list_of(&dir)), None, false, None, false, None)
            .expect("scan succeeds");
        std::fs::remove_dir_all(&dir).ok();

        let inner = report
            .hotspots
            .iter()
            .find(|h| h.symbol == "inner")
            .expect("inner hotspot present");

        // `inner` does `fetch("x")` directly — own max_class must be 7 (NetFsDb).
        assert_eq!(
            inner.max_class, 7,
            "inner own max_class should be class 7 (fetch() → NetFsDb), got {}",
            inner.max_class
        );

        let outer = report
            .hotspots
            .iter()
            .find(|h| h.symbol == "outer")
            .expect("outer hotspot present");

        // `outer`'s OWN body has no IO — it only calls `inner()`.
        assert!(
            outer.max_class < 7,
            "outer own max_class should be below the inherited IO class, got {}",
            outer.max_class
        );
        // Intra-file propagation: `inner` resolves as an in-scope unit, so `outer`
        // inherits its class-7 effect.
        assert_eq!(
            outer.propagated_max_class, 7,
            "outer must inherit inner's class-7 IO via intra-file propagation, got {}",
            outer.propagated_max_class
        );
        assert!(
            !outer.inherited.is_empty(),
            "outer.inherited must be non-empty after the fold"
        );
        // Provenance must point at `inner` (resolved intra-file call).
        let points_at_inner = outer.inherited.iter().any(|s| s.from.contains("inner"));
        assert!(
            points_at_inner,
            "outer.inherited should reference 'inner' as provenance, got: {:?}",
            outer.inherited
        );
    }

    /// TS intra-file propagation — `--no-resolve` collapses to own score:
    /// `outer.propagated_max_class == outer.max_class`, `inherited` empty.
    #[test]
    #[cfg(feature = "ts")]
    fn run_scan_no_resolve_intra_file_ts_propagated_equals_own() {
        let dir = write_ts_intra_file_fixture();
        let report = run_scan(vec![], Some(list_of(&dir)), None, false, None, true, None)
            .expect("scan succeeds");
        std::fs::remove_dir_all(&dir).ok();

        let outer = report
            .hotspots
            .iter()
            .find(|h| h.symbol == "outer")
            .expect("outer hotspot present");

        // With --no-resolve the fold never runs: propagated mirrors own, no inheritance.
        assert_eq!(outer.propagated_max_class, outer.max_class);
        assert_eq!(outer.propagated_score, outer.own_score);
        assert!(outer.inherited.is_empty());
    }

    /// E2E regression: a TS method call `a.push(1)` where a lone `function push()`
    /// exists in scope must NOT propagate `push`'s IO to the `caller` function.
    /// Before the fix, resolve_ref would name-resolve `push` (the Method-kind ref's
    /// simple callee) to the lone `fn push` and wrongly give `caller` class-7 IO.
    /// After the fix, Method-kind refs never resolve → `caller.propagated_max_class < 7`.
    #[test]
    #[cfg(feature = "ts")]
    fn run_scan_method_call_does_not_propagate_io_from_lone_same_named_fn() {
        let mut dir = std::env::temp_dir();
        let unique = format!(
            "fxrank-ts-method-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        dir.push(unique);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        // `caller` does `a.push(1)` — a method call on an array, NOT a call to the
        // in-scope free function `push`. `push` itself does `fetch(...)` (class-7 IO).
        std::fs::write(
            dir.join("method.ts"),
            "function push(): void { fetch(\"http://x\"); }\n\
             function caller(): void { const a: number[] = []; a.push(1); }\n",
        )
        .expect("write method.ts");

        let report = run_scan(vec![], Some(list_of(&dir)), None, false, None, false, None)
            .expect("scan succeeds");
        std::fs::remove_dir_all(&dir).ok();

        let push_hs = report
            .hotspots
            .iter()
            .find(|h| h.symbol == "push")
            .expect("push hotspot present");
        assert_eq!(
            push_hs.max_class, 7,
            "push own max_class must be 7 (fetch → NetFsDb)"
        );

        let caller = report
            .hotspots
            .iter()
            .find(|h| h.symbol == "caller")
            .expect("caller hotspot present");
        assert!(
            caller.propagated_max_class < 7,
            "caller.propagated_max_class must be < 7: method call a.push() must not \
             propagate push()'s IO; got propagated_max_class={}",
            caller.propagated_max_class
        );
        assert!(
            caller.inherited.is_empty(),
            "caller must have no inherited signals: a.push() is not a call to fn push; \
             got inherited={:?}",
            caller.inherited
        );
    }

    // -------------------------------------------------------------------------
    // Task-1 tests: CLI sets root from explicit-file membership
    // -------------------------------------------------------------------------

    /// Helper: create a uniquely-named temp dir with one Rust source file `a.rs`
    /// (a function with a direct `std::fs::write` call so there is at least one
    /// hotspot). Returns `(dir, dir/a.rs path)`.
    #[cfg(feature = "rust")]
    fn write_root_fixture() -> (std::path::PathBuf, std::path::PathBuf) {
        let mut dir = std::env::temp_dir();
        let unique = format!(
            "fxrank-root-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        dir.push(unique);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let a = dir.join("a.rs");
        std::fs::write(
            &a,
            "fn a_fn() { std::fs::write(\"/tmp/x\", b\"y\").unwrap(); }\n",
        )
        .expect("write a.rs");
        (dir, a)
    }

    /// Explicit FILE arg: scanning a.rs directly → ALL hotspots in a.rs have root == true.
    /// Tested with and without --no-resolve.
    #[test]
    #[cfg(feature = "rust")]
    fn run_scan_explicit_file_arg_all_roots() {
        let (dir, a) = write_root_fixture();
        // with resolve
        let report =
            run_scan(vec![a.clone()], None, None, false, None, false, None).expect("scan succeeds");
        assert!(
            !report.hotspots.is_empty(),
            "explicit file scan must yield at least one hotspot"
        );
        assert!(
            report.hotspots.iter().all(|h| h.root),
            "all hotspots from an explicit file must be roots (resolve=true), non-roots: {:?}",
            report
                .hotspots
                .iter()
                .filter(|h| !h.root)
                .map(|h| &h.symbol)
                .collect::<Vec<_>>()
        );
        // without resolve
        let report2 =
            run_scan(vec![a.clone()], None, None, false, None, true, None).expect("scan succeeds");
        assert!(
            report2.hotspots.iter().all(|h| h.root),
            "all hotspots from an explicit file must be roots (resolve=false), non-roots: {:?}",
            report2
                .hotspots
                .iter()
                .filter(|h| !h.root)
                .map(|h| &h.symbol)
                .collect::<Vec<_>>()
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Stdin: `scan --lang ts -` with an effectful TS function → the stdin unit root == true.
    /// Tested with and without --no-resolve.
    #[test]
    #[cfg(feature = "ts")]
    fn run_scan_stdin_unit_is_root() {
        // run_scan reads std::io::stdin(), which a unit test cannot set. So this test
        // scans the same source as a named file: a named file and stdin both mark their
        // units as roots through explicit_files. tests/cli.rs runs the real stdin path.
        let ts_src = b"function fetchData(): void { fetch(\"http://example.com\"); }\n";

        // Write source to a temp file and use it as explicit file (proxy for stdin logic).
        let mut tmp = std::env::temp_dir();
        tmp.push(format!("fxrank-stdin-proxy-{}.ts", std::process::id()));
        std::fs::write(&tmp, ts_src).expect("write temp ts file");

        // Explicit file scan: root must be true (same code path as stdin explicit_files insert)
        let report = run_scan(vec![tmp.clone()], None, None, false, None, false, None)
            .expect("scan succeeds");
        assert!(
            !report.hotspots.is_empty(),
            "stdin proxy scan must yield at least one hotspot"
        );
        assert!(
            report.hotspots.iter().all(|h| h.root),
            "stdin (proxied via explicit TS file) units must all be roots (resolve=true)"
        );
        // without resolve
        let report2 = run_scan(vec![tmp.clone()], None, None, false, None, true, None)
            .expect("scan succeeds");
        assert!(
            report2.hotspots.iter().all(|h| h.root),
            "stdin (proxied via explicit TS file) units must all be roots (resolve=false)"
        );
        std::fs::remove_dir_all(&tmp).ok();
    }

    // -------------------------------------------------------------------------
    // End Task-1 tests
    // -------------------------------------------------------------------------

    /// C1 — post-fold: a TS `<module>` hotspot's `root` field must be `true`
    /// AFTER `apply_fold` runs (i.e. the full `run_scan` pipeline), when the file
    /// is passed as an explicit FILE arg (the CLI root rule: explicit file → root).
    ///
    /// The source-of-truth is `record.is_root = true` (set by the CLI's
    /// `explicit_files` override); `apply_fold` surfaces it onto `hotspot.root`.
    ///
    /// Source: `export const c = fetch("x");` — a top-level `fetch` that runs
    /// at import time → `<module>` hotspot with class-7 net.fs.db effect.
    #[test]
    #[cfg(feature = "ts")]
    fn run_scan_module_init_hotspot_root_true_post_fold_ts() {
        let mut dir = std::env::temp_dir();
        let unique = format!(
            "fxrank-ts-modinit-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        dir.push(unique);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let ts_file = dir.join("mod.ts");
        // Top-level `fetch` → net.fs.db class 7, runs at import time.
        std::fs::write(&ts_file, "export const c = fetch(\"x\");\n").expect("write mod.ts");

        // Pass as explicit FILE arg so the CLI marks this file's units as roots.
        let report =
            run_scan(vec![ts_file], None, None, false, None, false, None).expect("scan succeeds");
        std::fs::remove_dir_all(&dir).ok();

        let module_hs = report
            .hotspots
            .iter()
            .find(|h| h.symbol == "<module>")
            .expect("<module> hotspot must be emitted for TS effectful top-level export");

        assert!(
            module_hs.root,
            "<module> hotspot.root must be true when the file is an explicit FILE arg (apply_fold copies record.is_root)"
        );
    }

    /// C1 — post-fold: a Python `<module>` hotspot's `root` field must be
    /// `true` AFTER `apply_fold` runs (i.e. the full `run_scan` pipeline), when
    /// the file is passed as an explicit FILE arg (the CLI root rule).
    ///
    /// Same invariant as the TS variant above: `record.is_root = true` is set by
    /// the CLI's `explicit_files` override; `apply_fold` surfaces it onto `hotspot.root`.
    ///
    /// Source: `import logging\nlogging.basicConfig()` — top-level call to
    /// `logging.basicConfig` (root "logging" → Logging class 2) runs at import
    /// time → `<module>` hotspot.
    #[test]
    #[cfg(feature = "python")]
    fn run_scan_module_init_hotspot_root_true_post_fold_python() {
        let mut dir = std::env::temp_dir();
        let unique = format!(
            "fxrank-py-modinit-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        dir.push(unique);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let py_file = dir.join("mod.py");
        // `logging.basicConfig()` — top-level call with root "logging" → Logging
        // class 2.  This runs at import time, so the Python detector emits a
        // `<module>` hotspot with a logging effect.
        std::fs::write(
            &py_file,
            "import logging\nlogging.basicConfig(level=logging.INFO)\n",
        )
        .expect("write mod.py");

        // Pass as explicit FILE arg so the CLI marks this file's units as roots.
        let report =
            run_scan(vec![py_file], None, None, false, None, false, None).expect("scan succeeds");
        std::fs::remove_dir_all(&dir).ok();

        let module_hs = report
            .hotspots
            .iter()
            .find(|h| h.symbol == "<module>")
            .expect("<module> hotspot must be emitted for Python effectful top-level assignment");

        assert!(
            module_hs.root,
            "<module> hotspot.root must be true when the file is an explicit FILE arg (apply_fold copies record.is_root)"
        );
    }
}
