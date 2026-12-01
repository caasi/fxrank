# Spec 031 — Scope-aware binding resolution, Rust frontend (#78)

Status: **Implemented on branch `feat/078-rust-scope-impl`, measured on 2026-12-02.** Issue: #78 (Rust step, step 3 of #88). Measured code:
`main` at `25bf1db`, before the implementation.

Related:
- `docs/scope-aware-binding-resolution-guideline.md` — the shared model. Its Rust text says that a
  closure shares its parent unit. That text is older than #83.
- #83 (merged) — a nested `fn` and a closure are each their own unit. #84 — gives a closure the
  bindings of its enclosing function.
- #88 — owner decision of 2026-12-01: a false negative (FN) is worse than a false positive (FP).
- #89 — known FN fixtures. A value alias is not part of #78.

## 1. Problem

`crates/fxrank-lang-rust/src/detect/mutation.rs` classifies a write by the name of its base. It
looks for the name in flat sets (`mut_params`, `shared_refs`, `let_mut`, `locals`) and in the
file-level `statics` set. The walker adds names to the sets during the walk and never removes them.
Thus a name stays bound after the end of its block, and one name has only one fact. The `statics`
set holds only top-level `static` items. A `static` in a block or in an inline `mod` is not in it.

## 2. How each number was measured

Three builds of the `fxrank` binary, Rust frontend only:

- **base** — `main` at `25bf1db`. `~/.cargo/bin/fxrank` gives the same result on each fixture.
- **spike** — base plus a throwaway patch that does the decisions in section 5. The patch is not in
  the repository. Its size: `mutation.rs` +215 −149, `functions.rs` +35, `detect/mod.rs` +8 −1.
- **strict** — the spike without decision D2.

```bash
fxrank scan <fixture.rs>                           # one fixture, sections 3 and 6
fxrank scan <corpus> --no-resolve --include-tests  # effect lists, section 4
cargo test -p fxrank-lang-rust                     # 56 + 77 + 8 tests
ast-grep scan --rule <rules.yml> <corpus>          # syntax counts, section 4
```

An effect list is one line for each effect: path, line, column, unit, kind, class, evidence.
"Changed effects" is the `comm` difference of two sorted lists.

Corpora (`--include-tests`, parsed files / units):

| Corpus | Commit or version | Files | Units |
|---|---|---|---|
| fxrank `crates/` | `25bf1db` | 79 | 2,503 |
| ripgrep | `3fce3b5` | 110 | 3,345 |
| agent-browser | `0207911` | 87 | 6,439 |
| registry (`~/.cargo/registry/src`, 530 crate versions) | — | 12,994 | 201,501 |

No other repository under `~/GitHub` has more than one Rust file.

## 3. Measured behavior today

Kinds: `local` = `local.mutation` class 1. `param` = `param.mutation` class 3, discounted to 1.
`global` = `global.mutation` class 6. `captured` = `hidden.mutation` class 3, subreason
`captured-binding`. `interior` = `hidden.mutation` class 3, subreason `interior-mut`. `none` = no
mutation effect.

| # | Shape | Today (base) | Correct |
|---|---|---|---|
| 1 | Write to a `mut` binding of `for`, `if let`, `while let`, `match` arm, `let else` | `local` | `local` |
| 2 | Closure param: `\|mut x: Vec<_>\|`, `\|b: &mut Vec<_>\|`, `\|c: &Cell<_>\|`, `\|v\|` | `local`, `param`, `interior`, `none`, on the closure unit | same, but `\|v\|` needs types |
| 3 | Nested `fn helper(v: &mut Vec<i32>)` writes `v` | `param` on `helper` | `param` |
| 4 | Nested `fn` writes a name that is a file `static` and also a local of the outer `fn` | `global` on the nested `fn` | `global` |
| 5 | Closure writes a `mut` local of the enclosing `fn` | `captured` on the closure unit | #84 decides |
| 6 | Write after a closure whose param has the name of a file `static` | `global` | `global` |
| 7 | Nested `fn helper(mut x: Vec<i32>) { x.push(1) }` | `none` | `local` |
| 8 | `fn f(mut v: Vec<i32>) { v.push(1) }`, `fn h(mut n: usize) { n += 1 }`, `fn m(mut self) { self.x = 1 }` | `none` | `local` |
| 9 | `&mut` param `buf`, block `{ let mut buf = …; buf.push(1) }` | `param` | `local` |
| 10 | `&mut` param `buf`, then `let buf = …; buf.push(1)` (binding not `mut`) | `param` | `param` (see D2) |
| 11 | `let mut x; x.push(1); let x = freeze(x); x.push(2)` | `local`, `local` | `local`, `local` (see D2) |
| 12 | `&S` param `r`, then `let r = other(); r.borrow_mut()` | `interior` | `none` |
| 13 | File `static HITS`, then `let HITS = …; HITS.store(1)` | `global` | `none` |
| 14 | File `static CACHE`. `{ let mut CACHE = …; }` then `CACHE.insert(2)` | `local` | `global` |
| 15 | Same as 14, but the block binding is not `mut` | `none` | `global` |
| 16 | Same as 14 with a `match` arm, `for`, `if let`, `while let`, or let-chain binding | `local` | `global` |
| 17 | `if let Some(mut CACHE) = o { … } else { CACHE.insert(3) }`, and the `else` of `let else` | `local` | `global` |
| 18 | `let mut CACHE = { CACHE.insert(1); … };` (write in the initializer) | `local` | `global` |
| 19 | Closure: arm `Some(group) if … => {}`, then `_ => { group = Some(x) }` for a captured `group` | `none` | `captured` |
| 20 | Block `static HITS: AtomicUsize`, then `HITS.store(1)` in the same `fn` | `none` | `global` |
| 21 | Block `static mut BUF`, then `BUF.push(1)` | `captured` | `global` |
| 22 | Row 20 with the write before the `static` item | `none` | `global` |
| 23 | Nested `fn` or closure writes a block `static` of the enclosing `fn` | `none` | `global` |
| 24 | `mod m { static HITS; fn g() { HITS.store(1) } }` | `none` (`captured` for `BUF.push`) | `global` |
| 25 | Closure writes a captured local that has the name of a file `static` or of a `use` import (only the import form compiles, E0530) | `global` on the closure unit | #84 decides |
| 26 | Closure writes a captured `&RefCell` param with `.replace`. Closure in a method writes `self.n` | `none` | #84 decides |
| 27 | `for x in v.iter_mut() { x.push(1) }`, `let w = &mut *v; w.push(1)` | `none` | a later issue |
| 28 | Block `use other::EXT; EXT.insert(1)`. Block or top-level `const N`, then `N.push(1)` | `captured` | `global` for `use`, `none` for `const` |
| 29 | Local with the name of a file `static`, read as a bare path | `ambient.read` from `detect/calls.rs` | `none` |

More facts:

- **E0530.** rustc rejects a `let`, param, closure param or `match` binding with the name of a
  `static` in scope ("let bindings cannot shadow statics"). Thus rows 13 to 18 and the static form of
  row 25 cannot occur in code that compiles, and the corpus count of 0 for that shape in section 4 is a rule of the
  language. The mechanism does not look at the kind of the outer name, so the same rows with the
  name of a `use` import are reachable. Fixture `d2_import_block` is that form of row 14.

- **Let-chains.** syn 2.0.118 parses `if let Some(a) = x && let Some(b) = y {}`. The condition is
  `Expr::Binary(&&)` with two `Expr::Let` operands. `syn::visit` reaches the operands from left to
  right, then the body, then the `else`. The same holds for `while` and for a `match` guard. Source:
  a syn program with `syn = "=2.0.118"`. Today a write to a let-chain binding is `local`.
- **Tests and dogfood.** With the spike, all 141 tests of `fxrank-lang-rust` pass with zero
  snapshot changes. `fxrank scan crates/` gives byte-identical output for base and spike (`cmp`).
- **`captured-binding` today.** `fxrank scan crates/` has 11. Nine are a closure that writes a `mut`
  local of its enclosing `fn`. Two are fixtures with a name that has no binding. ripgrep has 34 and
  agent-browser has 5 (with tests). All are on closure units. The spike changes none of these. They
  are the work of #84.

## 4. Corpus counts

Syntax counts (`ast-grep`, without `target/` and `tests/fixtures/`):

| Shape | fxrank | ripgrep | agent-browser | registry |
|---|---|---|---|---|
| Top-level `static` | 1 | 7 | 9 | 708 |
| Block-level `static` | 3 | 9 | 6 | 644 |
| `static` in an inline `mod` | 0 | 0 | 0 | 148 |
| Block-level `const` / `use` / `fn` | 0 / 117 / 16 | 17 / 119 / 24 | 40 / 131 / 6 | 2,788 / 4,102 / 2,395 |
| By-value `mut` param / `mut self` (declarations) | 5 / 1 | 48 / 10 | 26 / 2 | 3,287 / 1,718 |
| Closure | 898 | 368 | 2,839 | 30,026 |

Binding shapes (a counter in the spike walker, one count for each binding):

| Shape | fxrank | ripgrep | agent-browser | registry |
|---|---|---|---|---|
| A binding hides a binding of the same name with a different `mut` | 0 | 28 | 92 | 3,680 |
| A local hides a `&mut` param | 0 | 2 | 2 | 6,994 |
| A local hides a `&T` param | 2 | 48 | 46 | 2,948 |
| A binding has the name of a file `static` | 0 | 0 | 0 | 0 |

In the registry, 6,404 of the 6,994 are two names in generated code (`__ast_path`, `formatter`).

Changed effects, base to spike:

| Change | fxrank | ripgrep | agent-browser | registry |
|---|---|---|---|---|
| Mutation effects in base (all / `global`) | 660 / 31 | 915 / 4 | 2,265 / 10 | 39,760 / 115 |
| `none` or `captured` → `global`: block `static`, same unit (rows 20 to 22) | 0 | 1 | 1 | 67 + 1 |
| `none` or `captured` → `global`: block `static`, nested unit (row 23) | 0 | 0 | 0 | 66 + 17 |
| `none` or `captured` → `global`: `static` in an inline `mod` (row 24) | 0 | 0 | 0 | 15 + 5 |
| `param` → `local` (row 9) | 0 | 0 | 0 | 24 |
| `none` → `captured` (row 19) | 0 | 0 | 0 | 5 |
| `interior` → `none` (row 12, one `str::replace`) | 0 | 0 | 0 | 1 |
| `local` → `none` (see D2) | 0 | 0 | 0 | 24 |
| `none` → `local`: by-value `mut` param (row 8) | 2 | 13 | 3 | 1,110 |

Rows 13 to 18 changed no effect in any corpus. No binding in the four corpora has the name of a file
`static`.

Changed effects, base to strict (without D2): the registry loses 23 `param` effects and 240 `local`
effects. agent-browser loses 1 `param` effect (`cli/src/mcp.rs:4081`, `if let Some(data) =
data.as_object_mut()`).

Writes that are silent today and stay silent (row 27 and its relatives):

| Base of the write | fxrank | ripgrep | agent-browser | registry |
|---|---|---|---|---|
| A local that is not `mut` | 11 | 11 | 317 | 4,289 |
| A `&T` param (not an interior mutator) | 2 | 16 | 0 | 459 |
| A by-value param that is not `mut` | 0 | 0 | 0 | 588 |

## 5. Decisions

**D1. One scope stack for each unit, inside `MutationWalker`. No scope tree for the file.** The
walker pushes a scope at each block, `for` body, `if` or `while` with its condition, and `match`
arm. It pops the scope at the end. A `let` binds after the walker visits its initializer and its
`else` block. The nearest binding of a name classifies the write. If no scope has the name, the
`statics` set and the `use` table decide, as they do today.

- Evidence: the spike does this in one file. All 141 tests pass with zero snapshot changes, and the
  dogfood output is byte-identical. Thus a separate compat step with flat sets is not necessary.
- The let-chain needs no special code. The `if` scope holds the condition and the body, and syn
  visits the operands in order (section 3).
- A file tree and a stack give a different result for one fixture only: row 25. The stack keeps
  `global` (an FP of today). A tree gives `captured`. The registry has 2 effects of the import form of row 25, in one file
  (`hyper-1.8.1/src/proto/h1/role.rs:2979, 3022`: a captured `headers` with the name of the import
  `use crate::headers;`, so the evidence is "write to imported headers"), and 4 candidate closures
  of 30,026. The static form cannot compile (E0530). The other three corpora have none. #84 hands the enclosing bindings to a closure, and that work corrects row 25.
- Not measured: Fable did not build the file tree. Its result for row 25 comes from its design,
  not from a run.

**D2. A binding that is not `mut` does not hide a `&mut` param or a `mut` local of the same name.**
Rust rejects a direct write to a binding that is not `mut`. Thus such a write goes through a
reference that the binding holds. The nearest enclosing writable binding of the same name classifies
the write. This rule is for the write path only. The interior-mutator path uses the nearest binding.

- Evidence: without D2, 24 `param` effects and 240 `local` effects go away (section 4). The sites
  that Fable read are real writes, for example `for (acc, s) in acc.iter_mut() { *acc ^= s }`.
- Cost: 24 `local` effects (class 1, contained) still go away in the registry. At each site, a
  binding that is not `mut` has the name of an earlier `mut` local whose block ended. These writes
  join the 4,289 silent writes of the same shape.

**D3. A block-level `static` is a global at any depth.** At the start of a block, the walker binds
each `static` item of that block. Thus a use before the item resolves to it.

- Evidence: 68 changed effects in the registry, one in ripgrep (`crates/ignore/src/lib.rs:531`), one
  in agent-browser (`cli/src/doctor/helpers.rs:98`). 67 of the 68 were `none`, not `captured`.

**D4. A nested unit gets the `static` names of its enclosing blocks.** `functions::Collector` keeps
the `static` names of each block that it is in. Each `FnUnit` gets a copy of that list.
`detect::gather` adds the list to the `statics` set of that unit.

- Evidence: 83 changed effects in the registry. This is more than D3 gives.
- Limit: a `let` of the enclosing `fn` that hides such a `static` is not seen from a closure. rustc
  rejects that `let` (E0530, section 3), so the limit cannot occur in code that compiles. No
  corpus has this shape.

**D5. A unit in an inline `mod` gets the `static` names of that `mod`.** The mechanism is that of
D4.

- Evidence: 20 changed effects in the registry. D3 to D5 together change the `global.mutation` count
  of the registry from 115 to 286.
- Limit: a top-level `static` stays visible in an inline `mod`, as it is today.

**D6. A write to a by-value `mut` param is `local.mutation`.** This is also the rule for a nested
`fn` and for `mut self`.

- Evidence: a closure param `|mut x|` already gives `local` (row 2). A named `fn` gives `none` (rows
  7 and 8). The FN rule of #88 applies. The count is in section 4. All 141 tests pass with this
  change. The dogfood scan gets 2 effects (`fxrank-core/src/model.rs:254`,
  `fxrank-lang-shell/src/detect/calls.rs:413`), and its summary does not change.
- The implementation also covers `mut self`: the dogfood scan gets a third effect
  (`fxrank-lang-ts/src/detect/mutation.rs:365`, `Classification::with_subreason`).
- Not measured: the rank of the top hotspots of ripgrep and agent-browser before and after.

**D7. The interior-mutator path uses the nearest binding.** A local that hides a `&T` param or a
`static` stops the `interior` or `global` effect (rows 12, 13). Row 13 cannot compile (E0530,
section 3).

- Evidence: one changed effect in all corpora, and it was an FP (`input.replace(…)` on a `&str`).

## 6. Acceptance test

Path: `crates/fxrank-lang-rust/tests/fixtures/scope.rs`, one function for each row, with one
`insta` snapshot (`tests/scope.rs`). The names below are row names; the fixture functions carry
them as a prefix (for example `c_for` to `c_let_else` for `c_forms`). The file starts with `static CACHE: Registry = Registry::new();`. A fixture must
parse. It does not have to compile. Note: `fxrank scan crates/` also scans this file until #75 is
done.

**Compat gate.** These must pass before and after each delta:

1. `cargo test -p fxrank-lang-rust` reports zero snapshot changes.
2. `fxrank scan crates/` is byte-identical to the output of `main`, apart from the new fixture file
   and the three effects of D6.
3. Each row below gives the same result as today.

| Fixture | Source | Result |
|---|---|---|
| `c_forms` | `for mut x in xs { x.push(1); }`, and the `if let`, `while let`, `match` arm and `let else` forms | `local` |
| `c_closure_params` | row 2 | row 2 |
| `c_letchain` | `if let Some(mut a) = x && let Some(mut b) = y { a.push(1); b.push(2); }` | `local`, `local` |
| `c_static_then_local` | `CACHE.insert(1); let mut CACHE = Registry::new(); CACHE.insert(2);` | `global`, `local` |
| `c_closure_param_static` | `let c = \|mut CACHE: Registry\| { CACHE.insert(1); }; CACHE.insert(2);` | `local` on `c`, `global` on the `fn` |
| `c_nested_fn` | rows 3 and 4 | `param`. `global` on the nested `fn`, `local` on the outer `fn` |
| `c_capture` | `let mut v = vec![]; let c = \|\| v.push(1);` | `captured` on `c` |
| `c_refcell_local` | `let x = RefCell::new(1); x.borrow_mut();` | `none` |
| `c_rebind` | row 11 | `local`, `local` |
| `c_ref_rebind` | `fn f(buf: &mut Vec<i32>) { let buf = buf.clone(); buf.push(1); }` | `param` |
| `k_capture_static` | `let mut CACHE = Registry::new(); let c = \|\| CACHE.insert(1);` | `global` on `c` (known FP, #84) |
| `k_capture_shared` | row 26, two functions | `none` (known FN, #84) |
| `k_write_through` | row 27, two functions | `none` (known FN, later issue) |
| `k_block_use_const` | row 28 | `captured` (non-goal) |

**Labelled deltas.** Each delta is one commit that changes only its rows. Deltas 1 and 2 are
one commit, because both come from the same scope stack.

| Delta | Fixture | Source | Today | After |
|---|---|---|---|---|
| 1 shadowing (D1, D7) | `d1_local_hides_param` | `fn f(buf: &mut Vec<i32>) { { let mut buf = Vec::new(); buf.push(1); } buf.push(2); }` | `param`, `param` | `local`, `param` |
| 1 | `d1_local_hides_shared` | row 12 | `interior` | `none` |
| 1 | `d1_local_hides_static` | row 13 | `global` | `none` |
| 2 scope end (D1) | `d2_block` | `{ let mut CACHE = Registry::new(); CACHE.insert(1); } CACHE.insert(2);` | `local`, `local` | `local`, `global` |
| 2 | `d2_block_not_mut` | `{ let CACHE = 1; } CACHE.insert(2);` | `none` | `global` |
| 2 | `d2_arm` | `match r { Ok(mut CACHE) => { CACHE.insert(1); } Err(_) => { CACHE.insert(2); } } CACHE.insert(3);` | `local` ×3 | `local`, `global`, `global` |
| 2 | `d2_for`, `d2_while_let` | `for mut CACHE in xs { CACHE.insert(1); } CACHE.insert(2);`, and the `while let` form | `local`, `local` | `local`, `global` |
| 2 | `d2_if_let_else` | `if let Some(mut CACHE) = o { CACHE.insert(1); } else { CACHE.insert(3); } CACHE.insert(2);` | `local` ×3 | `local`, `global`, `global` |
| 2 | `d2_let_else` | `let Some(mut CACHE) = o else { CACHE.insert(3); return }; CACHE.insert(1);` | `local`, `local` | `global`, `local` |
| 2 | `d2_letchain` | `if y && let Some(mut CACHE) = x { CACHE.insert(1); } CACHE.insert(2);` | `local`, `local` | `local`, `global` |
| 2 | `d2_let_init` | row 18 | `local`, `local` | `global`, `local` |
| 2 | `d2_arm_capture` | `let c = \|x\| match group { Some(group) if group == x => {} _ => { group = Some(x); } };` | `none` | `captured` on the closure |
| 3 block `static` (D3, D4) | `d3_block_static` | `static HITS: AtomicUsize = AtomicUsize::new(0); HITS.store(1, Ordering::Relaxed);` | `none` | `global` |
| 3 | `d3_block_static_mut` | `static mut BUF: Vec<i32> = Vec::new(); unsafe { BUF.push(1); }` | `captured` | `global` |
| 3 | `d3_static_after_use` | `HITS.store(1, Ordering::Relaxed); static HITS: AtomicUsize = AtomicUsize::new(0);` | `none` | `global` |
| 3 | `d3_nested_unit` | `static HITS: AtomicUsize = …; fn helper() { HITS.store(1, …); } let c = \|\| HITS.store(2, …);` | `none`, `none` | `global` on `helper`, `global` on `c` |
| 4 inline `mod` (D5) | `d4_mod_static` | `mod m { static HITS: AtomicUsize = …; static mut BUF: Vec<i32> = …; fn g() { HITS.store(1, …); unsafe { BUF.push(1); } } }` | `none`, `captured` | `global`, `global` |
| 5 by-value `mut` (D6) | `d5_value_param` | row 8, three functions | `none` ×3 | `local` ×3 |
| 5 | `d5_nested_value_param` | row 7 | `none` | `local` |

The spike gave each "After" result, except `d5_mut_self`; the implementation gives that one too. The flat sets
(`mut_params`, `shared_refs`, `let_mut`, `locals`) and `seed_pat_locals` go away in the first
commit. No second set of records stays.

## 7. Non-goals

- Captured writes in a closure (rows 5, 25, 26): #84.
- A write through a reference in a binding that is not `mut` (row 27): a later issue. The count is
  in section 4.
- Block-level `use` and `const`, and top-level `const` (row 28): the spike bound the block-level
  forms, and no effect changed in any corpus.
- `ambient.read` in `detect/calls.rs` (row 29): no binding in any corpus has the name of a file
  `static` (rustc rejects it, E0530).
- `ambient.read` of a block-level or inline-`mod` `static`: `detect/calls.rs` gets the file-level
  `statics` only, so `S.load()` of a block `static S` gives no `ambient.read`, while a write to
  `S` gives `global` (D3). A known false negative, left for a later issue (owner decision,
  review round 1).
- Call references (`detect/refs.rs`, `detect/calls.rs`) keep the flat `use` table.
- No macro expansion and no type inference. An untyped closure param (`|v| v.push(1)`) stays `none`.
- `fxrank-core` and `UnitRecord` get no binding or scope type.

## 8. Open questions

- **Q1. Do the 4,289 silent writes through a local that is not `mut` need a class?** Decided for
  #78: not before #78 closes (owner decision). They are the write-through shape of row 27, for a
  later issue. The counts show the size but not the correct class for each write. A sample of 100
  sites, each read and sorted by the owner of the written value (param, local, static, unknown),
  decides it.
