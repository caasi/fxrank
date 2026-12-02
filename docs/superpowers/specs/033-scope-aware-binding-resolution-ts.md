# Spec 033 — Scope-aware binding resolution, TS/JS frontend (#78)

Status: **Implemented on branch `feat/078-ts-scope`, measured on 2026-12-02.** Issue: #78 (TS
step, the last frontend; step 3 of #88). Measured code: `main` at `a0e2976`, before the
implementation.

Related:
- `docs/scope-aware-binding-resolution-guideline.md` — the shared model.
- Spec 031 — the Rust step, in the same evidence-first form.
- #84 — the capture environment of a closure. #88 — owner decision of 2026-12-01: a false
  negative (FN) is worse than a false positive (FP).

## 1. Problem

`crates/fxrank-lang-ts/src/detect/mutation.rs` classified a write by the name of its base. It
looked the name up in two flat sets, `params` and `locals`, and filled `locals` only when the
walk reached a `const`/`let`/`var` declarator. Thus a block binding stayed bound after its block,
a use before a hoisted `var` or function declaration did not match it, function and class
declarations and `catch` params were never locals, and a closure (its own unit) did not see the
bindings of the function around it.

## 2. How each number was measured

- **fxrank:** `fxrank scan <file> --no-resolve`, built from `a0e2976` (before) and from this
  branch (after).
- **Oracle for "correct":** the TypeScript 5.9.3 checker resolves the base of each mutation
  effect to its declaration, mapped to the `BindingOrigin` table of the guideline.
- **Second oracle:** a 120-line program runs `swc_ecma_transforms_base::resolver` 44.0.3 and
  reports the declaration of each base.
- **Language checks:** `node --check` (v24.22.1) and `tsc` 5.9.3.
- **Corpora:** town-zero, alt-gov, breathing-taipei, caasih.net, teleirc, agent-browser,
  dom-plan and Tmd-TS, scanned with `--no-resolve --include-tests`. Vendored files (caasih.net
  `lib/`, `src/ld25/lib`, `src/ld26/js/jaws.js`, the two `bundle.js`, agent-browser
  `installHook.js`) are counted apart from own code.

The spike files were in the scratch directory of the session and are not in the repository.

## 3. Measured behavior

Kinds: `local` = `local.mutation` class 1, `param` = `param.mutation` class 3, `global` =
`global.mutation` class 6, `captured` = `hidden.mutation` class 3 with subreason
`captured-binding`, `none` = no mutation effect. Fixtures: `crates/fxrank-lang-ts/tests/fixtures/scope/`.

| Shape | Before | After | Fixture |
|---|---|---|---|
| Block `let`/`const`, `for…of` or `if` binding, then a write to the outer binding of that name | `local` | the outer binding (`global`, `param`, or `none` for a namespace import) | `shadow.ts` b7*, `ambient.ts` d6 |
| Write before a hoisted `var`, or before a `let` (TDZ) | `captured`, or `global` for a module name | `local` | `forms.ts` a2, `shadow.ts` b6, b6b, b9, `imports_js.js` j2 |
| Function or class declared in the body, `catch` param, name of a named function expression | `captured`, or `global` for a module name | `local` | `forms.ts` a3, a3b, a5, a5b, a7, `self`; `shadow.ts` b10, b11 |
| Write to `enum`, `namespace`, `import x = require()`, or a `var` in a top-level block | `captured` | `global` | `imports.ts` i4, i9, i10 |
| Closure writes a binding of its enclosing function that has the name of a module binding or import | `global` | `captured` | `closure.ts` c1, c2, c4 |
| Same, with the name of a namespace import or of `localStorage` | `none` (FN) | `captured` | `closure.ts` c3, c5 |
| `var` that names a param again (`var opts = opts \|\| {}`) | `local` | `param` | `misc2.js` m1 |
| A file whose only module binding is an `export default` class, or a `var` in a top-level block | `global` for the class, `captured` for the `var` | `global` | `module_scope_default.ts`, `module_scope_var.js` |
| `const` in a class static block, in a function or in `<module>` | `local` | `local` | `static_block.ts` |
| `enum` or `namespace` declared in a function (`tsc` rejects the `namespace`, TS1235) | `captured` | `local` | `fn_enum.ts` |
| `<module>` writes a `let` of a nested `namespace` body | `local` | `local` | `namespace_nested.ts` |
| `<module>` writes a top-level function or class (`F.prototype.x = 1`) | `global` | `global` (decision D3) | `misc2.js` |

Language checks: an `import` inside a function body is a SyntaxError, so the Python-style
cross-function import collision cannot occur in JS. `tsc` rejects a use before `let` (TS2448), but
`node --check` accepts it. No JS rule removes the shadowing shapes, as rustc E0530 does for Rust.

## 4. Real code

Changed mutation effects, before → after, all repositories (own code):

| Repository | Effects | Change |
|---|---|---|
| teleirc `src/config.js` | 5 | `var` in a top-level block: `captured` → `global` |
| teleirc `src/config.js`, `test/tg-util.spec.js` | 3 | enclosing binding with a module name: `global` → `captured` |
| breathing-taipei `scripts/validate.ts:70` | 1 | module-level block `const road` hides the top-level `road`: `global` → `captured` |
| caasih.net `src/ld28-post/js/main.js:12`, `strokes/shower/shower.js:35` | 2 | function declaration in a body: `captured` → `local` |

Town-zero, alt-gov, dom-plan and Tmd-TS: 0 changes. Vendored code: about 650 changes, most of
them function declarations in a body (down to `local`) and `var` that names a param again (up
to `param`). A scan of fxrank's own `crates/` gives byte-identical output. Scan time grew by
0 to 9%, at most 31 ms (caasih.net: 0.770 s → 0.801 s). Each time is the best of 5 runs of
`fxrank scan . --no-resolve --include-tests`.

## 5. Decisions

**D1. Use swc's `resolver` pass, not a hand-written stack or tree.** `functions::parse_module`
runs `swc_ecma_transforms_base::resolver` (44.0.3) once per file. Each `Ident` then carries a
`SyntaxContext`, and `(sym, ctxt)` is the binding identity.

- Evidence: on 23,394 mutation bases of all corpora, swc and the TypeScript checker name the
  same declaration for 23,393 (the one difference is in minified vendored code). The pass applies
  the JS rules for hoisting, TDZ, blocks, `catch` and function names, which a hand stack must
  write again.
- Why not the Rust stack (spec 031 D1): a closure is the most common nested unit in TS (1,178 in
  town-zero), and the closure rows (c1 to c5) need resolution across the unit boundary.
- Cost: 8 new packages in `Cargo.lock`: 7 new crates and a third version of `hashbrown`. No
  package that `main` has changes version. Version 44.0.3 matches the pinned `swc_ecma_ast`
  25.0.0 and `swc_ecma_parser` 41.1.1.

**D2. A closure write to a binding of an enclosing function or block is `captured`,** also when
the name matches a module binding or an import. `ModuleBindings` holds every binding that the
file declares; a base declared below the module scope and not by the unit itself is enclosing.
This closes two FNs (c3, c5). The Rust frontend keeps `global` for the same shape until #84.

**D3. The `<module>` unit keeps `global` for a write to a top-level function, class, `enum` or
`namespace`.** The walker keeps the name of a top-level class, `enum` or `namespace` out of the
unit's own bindings. It finds a top-level name by identity (D6). A class or namespace body is
still walked. A later issue can decide this split (5 effects in own code).

**D4. A `var` that names a param again is the param.** Params are checked before locals.

**D5. Function, class, `enum` and `namespace` declarations, `catch` params and the name of a
named function expression are locals of the unit.** The walker walks the body two times. The
first walk collects every binding that the body declares, and the second walk classifies the
writes. One visitor does both walks, so the two walks have the same scope: they stop at
functions, arrows and constructors, and they enter class bodies (field initializers, static
blocks) and namespace bodies. Review rounds 1 and 2 found two places where a separate collector
stopped before the walker did. `FnSig.self_binding` carries the name of a named function
expression. Only `enum` is valid TS in a function: `tsc` rejects a `namespace` there (TS1235).
swc parses it, so `fn_enum.ts` keeps that line as a parser case.

**D6. A module-scope binding is found by identity.** `ModuleBindings::is_top_level` compares the
context with the context of the module scope, so `enum`, `namespace`, `import x = require()` and a
`var` in a top-level block are `global`. The context of the module scope comes from the resolver
pass itself (`functions::parse_module_scoped` returns it as `ModuleScope`). Review round 1 showed
that inferring it from the first top-level declaration fails for a file whose only module binding
is an `export default` class or a `var` in a block.

## 6. Acceptance test

`crates/fxrank-lang-ts/tests/scope.rs` scans each file of `tests/fixtures/scope/` on its own and
snapshots every effect of every function. The first commit records the behavior of `main`. Each
later commit is one labelled delta and changes only its own rows:

1. Compat: the resolver pass runs; no output changes.
2. Delta 1: a block binding ends with its block (D1).
3. Delta 2: module-scope bindings by identity (D6).
4. Delta 3: hoisted and declared bindings are locals (D5, D3). It comes after delta 2, because
   the `<module>` unit finds a top-level class, `enum` or `namespace` name by identity.
5. Delta 4: enclosing bindings are captured (D2).
6. Delta 5: a `var` that names a param again is the param (D4).

All other tests and snapshots of the crate stay unchanged in each commit. The review of the
branch added five fixture files (`module_scope_default.ts`, `module_scope_var.js`,
`static_block.ts`, `fn_enum.ts`, `namespace_nested.ts`) for shapes that an earlier version got
wrong; they are pinned in the first commit with the others.

## 7. Non-goals

- The call side (`detect/calls.rs`, `detect/refs.rs`) keeps name lookup. In own code, 0 of
  15,146 calls through an import name resolve to another binding. Fixtures `calls.ts` k1, k3, k4
  keep the known FPs (a param or local that hides an import name still gives `net.fs.db`).
- React `extra_refs` keeps name lookup: a `useEffect` callback local that hides the component's
  `useRef` binding still gives `ref-cell-write` (`misc.tsx`). No corpus has this shape.
- Closures that capture a large value and keep it alive (space leaks) are not a mutation effect.
  The owner deferred that question.
- Writes that fxrank does not emit (destructuring assignment targets, writes through an alias).

## 8. Open questions

- **Q1.** Should the `<module>` unit treat a write to a top-level function or class as `local`,
  as it does for a top-level `var`/`let`/`const` (D3)? A later issue.
- **Q2.** Should the call side move onto the binding identity? The corpus count above says no
  need now.
