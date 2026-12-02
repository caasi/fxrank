# Effect-scoring guideline (descriptive)

This guideline gives the rules that turn detected effects into a score, for every frontend:
which effects a discount can lower, how sites are counted, which unit gets an effect, how sure
a detection is, and the two containment discounts. The arithmetic is in `fxrank-core`
(`score.rs`, `confidence.rs`, `effect.rs`). This guideline describes what each frontend feeds
into it. The code and its tests are the record of behavior. Each rule names the test that pins
it, or says that no test pins it yet.

## 1. World effects and state effects

- **A world effect** changes or reads something outside the program: `net.fs.db`,
  `process.control`, `env.write`, `concurrency`, `time.read`, `random`, `env.read`, `panic`.
  No containment discount (§5) applies to a world effect.
- **A state effect** is a mutation: `local.mutation`, `param.mutation`, `this.mutation`,
  `hidden.mutation`, `global.mutation`. A containment discount (§5) can lower only a state
  effect, and only through its `discounted_to` field.
- **Other kinds.** `state.transition` (React state in TS/JS) is a contained state effect. It
  gets no boundary discount, because it has no signature boundary.
  `logging`, `ambient.read`, `unknown.macro` and `external.unresolved` are neither world nor
  state effects. No containment discount applies to them.
- The base class of each kind is `EffectKind::base_class` in `crates/fxrank-core/src/effect.rs`.
  To add a kind, add it there, with its `wire()` string.

Note: the world-effect list is written in code only once, as `world_effect` in
`crates/fxrank-lang-ts/src/detect/mod.rs`. `fxrank-core` has no such predicate.

## 2. Occurrence counting

- Each syntactic site is one effect. Three `print` calls are three `logging` effects.
- A site in a loop is one effect. The scan does not unroll a loop.
- Effects of the same kind are not merged. `own_score` damps them instead: the largest weight
  counts in full, and each other weight counts at 0.5.

Pinned by: `snapshot_logging_soup_and_one_io` (`crates/fxrank-lang-rust/tests/snapshots.rs`).
No test pins the loop rule.

## 3. Which unit gets an effect

The function-unit rule (each nested function is its own unit, and its effects stay in it) is
in `adding-a-language-frontend.md` §3, row *Function-unit granularity*. Two more rules decide
where an effect that is inside an expression goes:

- **A pure construct that runs its parts at once does not hide them.** The detector goes into
  the parts, and the effect goes to the enclosing unit. Python examples: an f-string
  (`f"{datetime.now()}"`), a list, set or dict comprehension, and a `with` item
  (`with open(p) as f`).
- **A lazy construct charges only the part that runs at once.** A Python generator expression
  `(f(x) for x in xs)` runs only its outermost iterable when it is made. That iterable goes to
  the enclosing unit. The element and the `if` filter run later, and they have no unit of their
  own, so no unit gets their effects.

- **A default argument runs where its definition runs.** Python: the default of a nested
  `def` goes to the enclosing unit, and a top-level default goes to the `<module>` unit. But if
  the file has no other top-level statement, the scan emits no `<module>` unit, and no unit gets
  the effect of a top-level default. TS/JS
  today detects no effect in a default parameter: `function f(x = Math.random())` scans with no
  effect.

For a new language, find its pure constructs that run at once and its lazy constructs, and
apply the same two rules.

Pinned by: `def_header_defaults_charge_to_enclosing_scope`,
`fstring_format_spec_walk_expr_charges_effects` and
`count_awaits_genexp_if_and_nested_for_are_lazy_outermost_iterable_is_eager` (await counting
only), both in `crates/fxrank-lang-python/src/detect/mod.rs`, and
`snapshot_match_walrus_comprehension` (`crates/fxrank-lang-python/tests/snapshots.rs`), which
charges a call in a list comprehension to the enclosing unit. No test pins the `with` rule or
the generator rule for effects.

## 4. Detectability tier and confidence

- **Tier.** Each effect and risk has a tier: `exact`, `path` or `heuristic`. A signal that
  needs type or flow information is `heuristic`. Do not give such a signal `exact`.
- **Detection confidence** in Rust, TS/JS and Python = the tier base × the penalties
  (`detection_confidence` in `crates/fxrank-core/src/confidence.rs`):

  | Tier | Base |
  |---|---|
  | `exact` | 1.0 |
  | `path` | 0.9 |
  | `heuristic` | 0.6 |

  | Penalty | Factor | Set by |
  |---|---|---|
  | `shadowed_path` | × 0.9 | A `path`-tier call in a file that the scan cannot fully see. Rust: the file has a glob import. TS: the file has a dynamic import. Python: the file imports `importlib`, or imports `__import__` with `from … import`. |
  | `unresolved_call` | × 0.8 | No frontend. The cross-file fold in `fxrank-core` sets it on each `external.unresolved` effect (`fold.rs`). |

- **Function confidence** = the minimum over the detection confidences, and 1.0 when there are
  none. The frontend can add more values to that minimum. Rust, TS/JS and Python add 0.8 when
  the unit has an `await`. Python also adds 0.8 when the unit has a decorator that is not on its
  known-pure list.
- **Exceptions.** These values do not come from `detection_confidence`:
  - Rust: an `unknown.macro` effect has a fixed 0.4 (`detect/macros.rs`).
  - TS/JS: a React component that one weak signal identifies adds 0.8 to the minimum
    (`react.rs`). An effect in a React callback of unknown phase is multiplied by 0.8
    (`detect/mod.rs`).
  - Shell does not call `detection_confidence`. It sets each value directly, for example 0.9
    for a known command and 0.5 for a computed variable name. It subtracts 0.1, with a floor of
    0.1, when an operand is uncertain. The values are in `detect/calls.rs` and
    `detect/mutation.rs` of the Shell crate.
- Per-effect confidence is not serialized. Only `hotspots[].confidence` is.

Pinned by: `tier_bases_and_penalties` and `function_confidence_is_min`
(`crates/fxrank-core/src/confidence.rs`).

## 5. The two containment discounts

A containment discount is a class down-shift, never a subtraction of points. The weight of an
effect comes from its class after the discount (`Effect::sync_weight` in `effect.rs`). It applies only
to a state effect. `fxrank-core` has two containment discount functions in `score.rs`. Each
frontend uses at most one of them.

TS/JS also has a discount that is not a containment discount: `apply_conditionality_discount`
(`crates/fxrank-lang-ts/src/detect/mod.rs`). It lowers an effect in a React callback of
event phase or unknown phase by one class, with a floor of class 1. It can lower a world
effect. Pinned by: `conditionality_discount_records_rationale_at_class_1_floor`.

| | `apply_discount` | `apply_boundary_discount` |
|---|---|---|
| The proof of containment | the syntax of ownership: `&mut` param, `&mut self` | how much of the signature has explicit types |
| Shift | `&mut` param −2, `&mut self` −1 | `Full` −2, `Partial` −1, `None` 0 |
| Floor | class 1 | class 0 |
| Applies to | the mutation through the declared channel | an effect with `contained == true` only |
| Cancelled by | `unsafe` around the write | `any` poison (see below) |
| Used by | Rust | TS/JS, Python |

Shell has no signature to measure, so neither discount lowers a Shell effect. It calls
`apply_boundary_discount(_, BoundaryCoverage::None, contained)`, which never shifts. Shell
marks a `global.mutation` inside `$( )` as contained, because a subshell does not change the
parent shell.

Issue #74 records that the two floors give an inverted order between Rust and the typed
languages. Issue #73 asks for one cross-language rule for the discount.

### Signature coverage (typed languages)

- **A slot** is one parameter, plus one return slot.
- TS/JS: a constructor has no return slot.
- Python: `self` and `cls` are not slots. `*args` and `**kwargs` are one slot each. Every
  function has a return slot, `__init__` too.
- **A slot is typed** when it has an explicit annotation whose top-level type is not `any`
  (TS) or `Any` (Python). An inferred type is not typed: a syntactic scan cannot see it.
- The check is top-level only. `Array<any>` and `list[Any]` are typed slots.
- Coverage: no typed slot → `None`, some → `Partial`, all → `Full`.

### The `any` poison

| Where `any` appears | TS/JS | Python |
|---|---|---|
| A signature slot (`x: any`, `x: Any`) | The discount is void. Risk `type.escape`. | Only that slot is untyped, so the coverage is at most `Partial`. With no other typed slot it is `None`. Risk `type.escape`. |
| The body (`as any`, `: any` local; `cast(Any, …)`, `Any` local) | The discount is void. Risk `type.escape`. | The discount is void. Risk `type.escape`. |
| A non-null assertion `x!` (TS only) | Risk `type.escape`. The discount stays. | — |

Not detected (TS): `as unknown as T` and the `@ts-ignore` / `@ts-expect-error` comments
(`crates/fxrank-lang-ts/src/coverage.rs:20-25`).

Note: the TS/Python difference for a signature `any` is what the code does. No document
records whether it is intentional. A new frontend does not choose between the two rules
alone: it reports the choice to the maintainer.

### Only the first step shows today

In TS/JS and Python, every effect that gets the boundary discount today is a
`local.mutation`, class 1. With a floor of 0, `Partial` (−1) and `Full` (−2) both give class 0. So the output shows only coverage `None` against coverage
that is not `None`. The difference between `Partial` and `Full` shows only for a contained
effect of class 2 or more.

Pinned by: `discounts_shift_classes_and_clamp` and `boundary_discount_floors_contained_at_zero`
(`crates/fxrank-core/src/score.rs`), and the
`coverage.rs` tests in `crates/fxrank-lang-ts/src/` (for example
`poisoned_sets_has_any_and_voids_tier`, `constructor_all_params_typed_is_full`) and in
`crates/fxrank-lang-python/src/` (`signature_typing_any_poisons_but_unrelated_attr_any_does_not`,
`body_typing_cast_any_detected_but_unrelated_cast_not`). No test pins the TS/Python difference
for a signature `any` across the two frontends.

## Per-frontend realization

- **Rust** — `apply_discount` in the mutation detector. No `coverage.rs`.
- **TS/JS** — `coverage.rs` gives `tier` and `has_any`. `detect/mod.rs` applies
  `apply_boundary_discount` to each contained effect and emits `type.escape` when `has_any`.
- **Python** — `coverage.rs` gives `boundary`, `any_in_signature`, `any_in_body` and
  `unknown_decorator`. `detect/mod.rs::gather` sets the coverage to `None` when
  `any_in_body`, then applies `apply_boundary_discount`.
- **Shell** — no coverage. `BoundaryCoverage::None` always.
