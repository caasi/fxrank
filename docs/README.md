# `docs/` — FxRank shared knowledge

Two tiers live here:

1. **Shared-knowledge references** (this directory's root) — the durable, cross-language
   models every frontend must agree on. They are *descriptive*: they say what the code does.
   **Read these, not the spec history.**
2. **Design records** (`docs/superpowers/specs/`, `docs/superpowers/plans/`) — the numbered
   specs and plans of earlier decisions. A spec records why a decision was made. It does not
   decide what the code must do: the code and its tests are the record of behavior. Read one
   only for the reason behind a decision, never as a how-to. When the shared knowledge
   contradicts itself or the code, report it as a finding, with the output that shows what
   the code does.

## If you are adding a new language frontend

You should be able to build a working frontend from **this README + the shared-knowledge
docs + the code**, without reading any spec. Start here:

1. **[`adding-a-language-frontend.md`](adding-a-language-frontend.md)** — the prescriptive
   authoring checklist: the trait to implement, the crate skeleton, every per-axis
   decision, wiring, and the test bar. It links out to the guidelines below at the
   points where each decision is made.
2. Then the shared models, each governing one axis you must fill a column into:
   - **[`effect-scoring-guideline.md`](effect-scoring-guideline.md)** — world vs state effects, occurrence counting, which unit gets an effect, tiers and confidence, and the two containment discounts.
   - **[`mutation-classification-guideline.md`](mutation-classification-guideline.md)** — how a write site becomes a mutation effect.
   - **[`input-and-test-code-guideline.md`](input-and-test-code-guideline.md)** — which files a scan reads, and which in-file test code it skips.
   - **[`cross-file-resolution-guideline.md`](cross-file-resolution-guideline.md)** — imports → definitions, the call graph, propagation, and the first-party/third-party boundary.
   - **[`scope-aware-binding-resolution-guideline.md`](scope-aware-binding-resolution-guideline.md)** — a name use → the binding it denotes, within a unit (feeds the mutation model). *Implemented for all three frontends: Python (plan 030), Rust (spec 031) and TS/JS (spec 033).*
3. Normative source for scores (no spec needed): `crates/fxrank-core/src/score.rs`
   (weights, discounts, `own_score`, `rank_key`) and the `EffectKind`/`RiskKind`
   vocabularies in `crates/fxrank-core/src/effect.rs`.

## Reference map

| File | Genre | Governs |
|---|---|---|
| `adding-a-language-frontend.md` | Prescriptive guide | Building a new frontend end-to-end |
| `effect-scoring-guideline.md` | Descriptive model | Effects → score inputs: counting, attribution, confidence, discounts, per language |
| `mutation-classification-guideline.md` | Descriptive model | Write-site → mutation effect, per language |
| `input-and-test-code-guideline.md` | Descriptive model | The file-list input; in-file test skip, per language |
| `cross-file-resolution-guideline.md` | Descriptive model | Cross-file resolution, call graph, propagation |
| `scope-aware-binding-resolution-guideline.md` | Descriptive model (all three frontends conform) | Intra-unit name → binding resolution, feeding the mutation model |
| `008-dogfood-deltas.md` | Historical log | One-time spec-008 before/after observation (not a live model) |

Most descriptive models share one shape — a **shared model**, a per-language
breakdown (a table in the mutation guideline; a richer structure in the cross-file
one), **Honest per-language differences (intentional)**, and **Per-frontend realization**
(headings vary slightly) — so a new language is, in each, one new column/bullet plus one
realization bullet. The input and test-code guideline is shorter: its per-language part
is one table row for each frontend.

## Candidate work (documented, not yet filed as issues)

Deferred directions kept issue-ready here so a future maintainer can open them with the
rationale intact (rather than re-deriving it):

- **Scope-aware call resolution** — the call-graph twin of #78's binding shadowing: make
  `SymbolIndex` resolution lexically-scoped so a nested unit called from within its enclosing
  scope resolves precisely instead of ambiguous-dropping against a same-named module-level unit.
  Full write-up (problem, root cause, design sketch, cross-language cost, gate) in
  **`cross-file-resolution-guideline.md` → *Deferred — scope-aware call resolution***. Gated by
  #83's nested-unit dogfood magnitude; not required to close #78.

## Design records (`docs/superpowers/`)

Numbered `NNN-*` specs and plans share a 3-digit prefix (`specs/003-*` ↔ `plans/003-*`).
Not every spec has a plan. The code (`fxrank_core::score` / `effect`) is the record of
scoring behavior. Spec 001 gives the reason for the original scoring model. The 025-series
specs cover cross-file resolution + propagation; their durable content is distilled into the
cross-file guideline above.
