// Spec 031 (#78): the acceptance test of scope-aware binding resolution.
// One line per function of tests/fixtures/scope.rs, in source order, with its
// mutation effects in walk order. Each delta commit may change only its rows.

use fxrank_core::frontend::{Frontend, SourceFile};
use fxrank_lang_rust::RustFrontend;

#[test]
fn scope_fixtures() {
    let path = format!("{}/tests/fixtures/scope.rs", env!("CARGO_MANIFEST_DIR"));
    let text = std::fs::read_to_string(&path).expect("scope.rs fixture exists");
    let out = RustFrontend::default().analyze(&[SourceFile {
        path: "scope.rs".into(),
        text,
    }]);
    let mut fns: Vec<_> = out.functions.iter().collect();
    fns.sort_by_key(|f| f.line);
    let lines: Vec<String> = fns
        .iter()
        .map(|f| {
            let effects: Vec<String> = f
                .effects
                .iter()
                .filter(|e| e.kind.wire().ends_with(".mutation"))
                .map(|e| {
                    let sub = e
                        .subreason
                        .as_deref()
                        .map(|s| format!(" [{s}]"))
                        .unwrap_or_default();
                    format!("{} c{}{sub} ({})", e.kind.wire(), e.class, e.evidence)
                })
                .collect();
            let shown = if effects.is_empty() {
                "none".to_string()
            } else {
                effects.join("; ")
            };
            format!("{}: {shown}", f.symbol)
        })
        .collect();
    insta::assert_snapshot!(lines.join("\n"));
}
