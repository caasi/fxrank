// #78 (TS step): the acceptance test of scope-aware binding resolution.
// Each file of tests/fixtures/scope/ is scanned on its own. The snapshot has
// one line per function, in source order, with every effect in walk order, so
// each delta commit shows its reclassified rows as a snapshot diff.

use fxrank_core::frontend::{Frontend, SourceFile};
use fxrank_lang_ts::TsFrontend;

#[test]
fn scope_fixtures() {
    let dir = format!("{}/tests/fixtures/scope", env!("CARGO_MANIFEST_DIR"));
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .expect("scope fixture dir exists")
        .map(|e| {
            e.expect("dir entry")
                .file_name()
                .into_string()
                .expect("utf-8 name")
        })
        .collect();
    names.sort();
    let mut out = Vec::new();
    for name in names {
        let text = std::fs::read_to_string(format!("{dir}/{name}")).expect("fixture text");
        let report = TsFrontend::default().analyze(&[SourceFile {
            path: name.clone(),
            text,
        }]);
        out.push(format!("== {name}"));
        let mut fns: Vec<_> = report.functions.iter().collect();
        fns.sort_by_key(|f| f.line);
        for f in fns {
            let effects: Vec<String> = f
                .effects
                .iter()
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
            out.push(format!("{}: {shown}", f.symbol));
        }
    }
    insta::assert_snapshot!(out.join("\n"));
}
