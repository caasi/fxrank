//! Mutation detection + the containment discount — FxRank's flagship detector.
//!
//! The thesis: a *declared* `&mut` mutation is visible and bounded at the call
//! site, so it is **discounted** (the caller already sees the channel). A
//! `&self` method that mutates through interior mutability (`RefCell`, `Cell`,
//! atomics, `Mutex`) is **hidden** from the signature, so it scores *higher* —
//! the anti-Goodhart inversion this whole project argues for.
//!
//! We cannot see types here, so write-through detection is heuristic. The walker
//! keeps a stack of lexical scopes (spec 031, #78): the signature seeds the root
//! scope, and each block, `for` body, `if`/`while` (with its condition) and
//! `match` arm opens a scope that ends with it. A write site is classified by
//! the *nearest binding* of the base ident of its place expression:
//!
//! - a `&mut T` param → `param.mutation`, `Discount::MutParam` (down 2).
//! - `self` and `&mut self` → `param.mutation`, `Discount::MutSelf` (down 1).
//! - an interior-mutability mutator (`borrow_mut`, `set`, …) on a shared `&T`
//!   param or `&self` → `hidden.mutation` (class 3, hidden, no discount).
//! - a `mut` local, a by-value `mut` param, or `mut self` → `local.mutation`
//!   (class 1, exact).
//! - a `static` item of an enclosing block, or (no binding) a name in the
//!   `statics` set → `global.mutation` (class 6, heuristic — written by
//!   assignment, a mutating method, or an interior-mutability mutator like
//!   `.store()` on an atomic static).
//! - no binding, and the base (other than `self`) resolves through the
//!   `use`-table → `global.mutation` (class 6, heuristic; near-vacuous in Rust —
//!   a `use` names a type/fn path).
//! - no binding at all (other than `self`) → `hidden.mutation` (class 3, hidden,
//!   subreason `captured-binding` — a captured/opaque write).
//!
//! The discount is *cancelled* when the write sits inside an `unsafe` block (or
//! an `unsafe fn`): an `&mut` reborrow under `unsafe` may alias, so the channel
//! is no longer trustworthy.

use crate::imports::ImportTable;
use fxrank_core::confidence::detection_confidence;
use fxrank_core::effect::{Effect, EffectKind, Tier};
use fxrank_core::score::{Discount, apply_discount, weight_for_class};
use std::collections::HashSet;
use syn::spanned::Spanned;
use syn::visit::Visit;

/// Detect mutation effects in `body`, seeding binding sets from `sig`.
///
/// `statics` holds the real `static` item names that the unit can name but its
/// body does not declare: file-level ones, and those of the blocks and inline
/// `mod` around a nested unit (spec 031 D4, D5). `imports` is the `use`-table.
/// Both feed `record_write`'s base-resolution cascade.
pub fn detect<'a>(
    body: &crate::functions::FnBodyOwned,
    sig: &crate::functions::FnSig,
    statics: &'a HashSet<String>,
    imports: &'a ImportTable,
) -> Vec<Effect> {
    let mut walker = MutationWalker::seed(sig, statics, imports);
    body.walk_with(&mut walker);
    walker.effects
}

/// What one name denotes at the current walk position.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Binding {
    /// A `&mut T` param.
    MutParam,
    /// A shared `&T` param.
    SharedParam,
    /// A pattern binding (`let`, `for`, `if let`, `while let`, `match` arm,
    /// by-value param); `true` when it can be written directly (`mut`).
    Local(bool),
    /// A block-level `static` item (spec 031 D3).
    Static,
}

struct MutationWalker<'a> {
    /// Lexical scopes, innermost last. `scopes[0]` holds the params of the unit.
    /// A scope keeps every binding in order, so a `let` that rebinds a name
    /// hides the earlier binding without losing it (rule D2 still sees it).
    scopes: Vec<Vec<(String, Binding)>>,
    /// True when the receiver is `&mut self`.
    mut_self: bool,
    /// True when the receiver is `&self`.
    shared_self: bool,
    /// True when the receiver is a by-value `mut self` (spec 031 D6).
    mut_value_self: bool,
    /// Nesting depth of enclosing `unsafe { }` blocks.
    unsafe_depth: usize,
    /// True for the whole body when the fn itself is `unsafe`.
    unsafe_fn: bool,
    /// Real `static` item names from outside the body (see [`detect`]).
    statics: &'a HashSet<String>,
    /// The `use`-table, for resolving a write base through an import.
    imports: &'a ImportTable,
    effects: Vec<Effect>,
}

impl<'a> MutationWalker<'a> {
    fn seed(
        sig: &crate::functions::FnSig,
        statics: &'a HashSet<String>,
        imports: &'a ImportTable,
    ) -> Self {
        let mut w = MutationWalker {
            scopes: vec![Vec::new()],
            mut_self: false,
            shared_self: false,
            mut_value_self: false,
            unsafe_depth: 0,
            unsafe_fn: sig.unsafety,
            statics,
            imports,
            effects: Vec::new(),
        };
        if let Some(recv) = &sig.receiver {
            let is_mut = recv.mutability.is_some();
            // `&self` / `&mut self` both have `reference = Some`.
            if recv.reference.is_some() {
                w.mut_self = is_mut;
                w.shared_self = !is_mut;
            } else {
                w.mut_value_self = is_mut;
            }
        }
        for pat in &sig.inputs {
            let (inner, ty) = match pat {
                syn::Pat::Type(pt) => (&*pt.pat, Some(&*pt.ty)),
                other => (other, None),
            };
            let mut bindings = Vec::new();
            collect_pat_bindings(inner, &mut bindings);
            for (name, is_mut) in bindings {
                let b = match ty {
                    Some(syn::Type::Reference(r)) if r.mutability.is_some() => Binding::MutParam,
                    Some(syn::Type::Reference(_)) => Binding::SharedParam,
                    // A by-value param is a local of the unit: the caller's
                    // value moved in, so a write to it is contained.
                    _ => Binding::Local(is_mut),
                };
                w.bind(name, b);
            }
        }
        w
    }

    fn bind(&mut self, name: String, b: Binding) {
        self.scopes
            .last_mut()
            .expect("the root scope is never popped")
            .push((name, b));
    }

    fn bind_pat(&mut self, pat: &syn::Pat) {
        let mut bindings = Vec::new();
        collect_pat_bindings(pat, &mut bindings);
        for (name, is_mut) in bindings {
            self.bind(name, Binding::Local(is_mut));
        }
    }

    /// Walk `f` inside a new scope that ends when `f` returns.
    fn scoped(&mut self, f: impl FnOnce(&mut Self)) {
        self.scopes.push(Vec::new());
        f(self);
        self.scopes.pop();
    }

    /// Every visible binding of `name`, nearest first.
    fn visible<'s>(&'s self, name: &'s str) -> impl Iterator<Item = Binding> + 's {
        self.scopes
            .iter()
            .rev()
            .flat_map(|s| s.iter().rev())
            .filter(move |(n, _)| n == name)
            .map(|(_, b)| *b)
    }

    /// The binding that classifies a write to `name` (spec 031 D2). Rust rejects
    /// a direct write to a binding that is not `mut`, so such a write goes
    /// through a reference that the binding holds — usually a reborrow of the
    /// same-name `&mut` param or `mut` local that it hides. That binding
    /// classifies the write; without one, the nearest binding does.
    fn resolve_write(&self, name: &str) -> Option<Binding> {
        let nearest = self.visible(name).next()?;
        if nearest != Binding::Local(false) {
            return Some(nearest);
        }
        self.visible(name)
            .find(|b| matches!(b, Binding::MutParam | Binding::Local(true)))
            .or(Some(nearest))
    }

    /// True when this write site sits inside an unsafe context.
    fn unsafe_enclosed(&self) -> bool {
        self.unsafe_depth > 0 || self.unsafe_fn
    }

    /// Emit a `param.mutation` for a write whose base is a `&mut` channel.
    fn push_param_mutation(
        &mut self,
        discount: Discount,
        line: usize,
        col: usize,
        evidence: String,
    ) {
        let unsafe_enclosed = self.unsafe_enclosed();
        let discounted = apply_discount(3, discount, unsafe_enclosed);
        let reason = match discount {
            Discount::MutSelf => "&mut self",
            _ => "explicit &mut param, caller-visible",
        };
        self.effects.push(Effect {
            kind: EffectKind::ParamMutation,
            class: 3,
            discounted_to: Some(discounted),
            weight: weight_for_class(discounted),
            line,
            col,
            // The binding is exact, but the write-through is a heuristic.
            tier: Tier::Heuristic,
            hidden: false,
            contained: false,
            evidence,
            discount: Some(reason.to_string()),
            subreason: None,
            confidence: detection_confidence(Tier::Heuristic, false, false),
        });
    }

    /// Emit a plain class-N mutation effect (hidden/local/global): no discount.
    #[allow(clippy::too_many_arguments)]
    fn push_plain(
        &mut self,
        kind: EffectKind,
        tier: Tier,
        hidden: bool,
        line: usize,
        col: usize,
        evidence: String,
        subreason: Option<&str>,
    ) {
        let class = kind.base_class();
        // A body-local write is bounded by the function; all other effects
        // (param/global/hidden mutation, IO, etc.) escape to the caller.
        let contained = matches!(kind, EffectKind::LocalMutation);
        self.effects.push(Effect {
            kind,
            class,
            discounted_to: None,
            weight: weight_for_class(class),
            line,
            col,
            tier,
            hidden,
            contained,
            evidence,
            discount: None,
            subreason: subreason.map(str::to_string),
            confidence: detection_confidence(tier, false, false),
        });
    }

    /// Classify a write to a place expression by its base ident.
    fn record_write(&mut self, place: &syn::Expr, line: usize, col: usize) {
        let Some(base) = base_ident(place) else {
            return;
        };
        // `self` never reaches the lookups below: a misattributed nested-receiver
        // write (`self.0 += 1` in a nested `impl` method) would otherwise resolve
        // through a `use m::{self, …}` import or fall to `captured-binding`.
        if base == "self" {
            if self.mut_self {
                self.push_param_mutation(
                    Discount::MutSelf,
                    line,
                    col,
                    "write to &mut self".to_string(),
                );
            } else if self.mut_value_self {
                self.push_plain(
                    EffectKind::LocalMutation,
                    Tier::Exact,
                    false,
                    line,
                    col,
                    "write to local self".to_string(),
                    None,
                );
            }
            return;
        }
        match self.resolve_write(&base) {
            Some(Binding::MutParam) => self.push_param_mutation(
                Discount::MutParam,
                line,
                col,
                format!("write to &mut {base}"),
            ),
            Some(Binding::Local(true)) => self.push_plain(
                EffectKind::LocalMutation,
                Tier::Exact,
                false,
                line,
                col,
                format!("write to local {base}"),
                None,
            ),
            // A shared `&T` param or a binding that is not `mut`: no write
            // channel that the syntax shows (write-through FN, spec 031 row 27).
            Some(Binding::SharedParam | Binding::Local(false)) => {}
            // F2: a `static` item — direct/compound assignment, or a mutating
            // method like `STATIC_VEC.push`. Class-4 module-private downgrade
            // DEFERRED per spec — always class 6.
            Some(Binding::Static) => self.push_plain(
                EffectKind::GlobalMutation,
                Tier::Heuristic,
                false,
                line,
                col,
                format!("write to global {base}"),
                None,
            ),
            None if self.statics.contains(&base) => self.push_plain(
                EffectKind::GlobalMutation,
                Tier::Heuristic,
                false,
                line,
                col,
                format!("write to global {base}"),
                None,
            ),
            // 008-F5: the base resolves through the `use`-table — module-external
            // ambient state. Near-vacuous for Rust; kept for TS/Python symmetry.
            None if self.imports.resolve(&base).is_some() => self.push_plain(
                EffectKind::GlobalMutation,
                Tier::Heuristic,
                false,
                line,
                col,
                format!("write to imported {base}"),
                None,
            ),
            // 008-F1: no binding at all — a write to a captured/unresolved outer
            // binding, hidden from this signature. TS parity.
            None => self.push_plain(
                EffectKind::HiddenMutation,
                Tier::Heuristic,
                true,
                line,
                col,
                format!("write to captured binding {base}"),
                Some("captured-binding"),
            ),
        }
    }
}

/// Collect `(ident, is_mut)` for every binding introduced by a pattern,
/// recursing through tuple / struct / tuple-struct / slice / reference /
/// or / paren / type patterns.
fn collect_pat_bindings(pat: &syn::Pat, out: &mut Vec<(String, bool)>) {
    match pat {
        syn::Pat::Ident(pi) => {
            out.push((pi.ident.to_string(), pi.mutability.is_some()));
            if let Some((_, sub)) = &pi.subpat {
                collect_pat_bindings(sub, out);
            }
        }
        syn::Pat::Tuple(t) => {
            for p in &t.elems {
                collect_pat_bindings(p, out);
            }
        }
        syn::Pat::TupleStruct(t) => {
            for p in &t.elems {
                collect_pat_bindings(p, out);
            }
        }
        syn::Pat::Struct(s) => {
            for f in &s.fields {
                collect_pat_bindings(&f.pat, out);
            }
        }
        syn::Pat::Slice(s) => {
            for p in &s.elems {
                collect_pat_bindings(p, out);
            }
        }
        syn::Pat::Reference(r) => collect_pat_bindings(&r.pat, out),
        syn::Pat::Or(o) => {
            for p in &o.cases {
                collect_pat_bindings(p, out);
            }
        }
        syn::Pat::Paren(p) => collect_pat_bindings(&p.pat, out),
        syn::Pat::Type(t) => collect_pat_bindings(&t.pat, out),
        _ => {}
    }
}

/// Mutating methods whose receiver-base we treat as a write target.
/// Conservative collection-mutation set; receiver type is unknown, so heuristic.
fn is_mutating_method(name: &str) -> bool {
    matches!(
        name,
        "push" | "insert" | "clear" | "extend" | "remove" | "pop" | "append" | "truncate"
    )
}

// Every binding form is bound here (#55: a binding that is not bound falls to
// the `captured-binding` FP). Known Milestone-A FN (plan 032): an UNTYPED closure
// param (`|v| v.push(1)`) is a `Local(false)` — its type is unknown, so it cannot
// be a `&mut` param, and the write emits nothing. Needs type inference.
impl<'a, 'ast> Visit<'ast> for MutationWalker<'a> {
    fn visit_block(&mut self, node: &'ast syn::Block) {
        self.scoped(|w| {
            // An item is visible in its whole block, also before its position.
            for stmt in &node.stmts {
                if let syn::Stmt::Item(syn::Item::Static(s)) = stmt {
                    w.bind(s.ident.to_string(), Binding::Static);
                }
            }
            syn::visit::visit_block(w, node);
        });
    }

    fn visit_local(&mut self, node: &'ast syn::Local) {
        // The initializer and the `else` block do not see the new binding.
        if let Some(init) = &node.init {
            self.visit_expr(&init.expr);
            if let Some((_, diverge)) = &init.diverge {
                self.visit_expr(diverge);
            }
        }
        self.bind_pat(&node.pat);
    }

    fn visit_expr_for_loop(&mut self, node: &'ast syn::ExprForLoop) {
        self.visit_expr(&node.expr);
        self.scoped(|w| {
            w.bind_pat(&node.pat);
            w.visit_block(&node.body);
        });
    }

    // A `let` in the condition (also in a let-chain) binds for the later
    // operands and the body, not for the `else` branch.
    fn visit_expr_if(&mut self, node: &'ast syn::ExprIf) {
        self.scoped(|w| {
            w.visit_expr(&node.cond);
            w.visit_block(&node.then_branch);
        });
        if let Some((_, els)) = &node.else_branch {
            self.visit_expr(els);
        }
    }

    fn visit_expr_while(&mut self, node: &'ast syn::ExprWhile) {
        self.scoped(|w| {
            w.visit_expr(&node.cond);
            w.visit_block(&node.body);
        });
    }

    fn visit_expr_let(&mut self, node: &'ast syn::ExprLet) {
        self.visit_expr(&node.expr);
        self.bind_pat(&node.pat);
    }

    // An arm's bindings are visible in its guard and its body only.
    fn visit_arm(&mut self, node: &'ast syn::Arm) {
        self.scoped(|w| {
            w.bind_pat(&node.pat);
            if let Some((_, guard)) = &node.guard {
                w.visit_expr(guard);
            }
            w.visit_expr(&node.body);
        });
    }

    // Nested-unit boundary (#83): a nested item and a closure are each their own
    // unit, so stop the parent walk here (no default recursion). The closure's own
    // unit binds its params from its `FnSig`. F5: a closure in an `unsafe fn`
    // loses the enclosing unsafe context — accepted, edition-dependent FN delta.
    fn visit_item(&mut self, _n: &'ast syn::Item) {
        // nested-unit boundary (#83): stop — this item is its own unit
    }
    fn visit_expr_closure(&mut self, _n: &'ast syn::ExprClosure) {
        // nested-unit boundary (#83): stop — this closure is its own unit
    }

    fn visit_expr_unsafe(&mut self, node: &'ast syn::ExprUnsafe) {
        self.unsafe_depth += 1;
        syn::visit::visit_expr_unsafe(self, node);
        self.unsafe_depth -= 1;
    }

    fn visit_expr_assign(&mut self, node: &'ast syn::ExprAssign) {
        let loc = node.span().start();
        let line = loc.line;
        let col = loc.column + 1;
        self.record_write(&node.left, line, col);
        syn::visit::visit_expr_assign(self, node);
    }

    fn visit_expr_binary(&mut self, node: &'ast syn::ExprBinary) {
        // Compound assignment (`+=`, `-=`, …) is a Binary node, not Assign.
        if is_assign_op(&node.op) {
            let loc = node.span().start();
            let line = loc.line;
            let col = loc.column + 1;
            self.record_write(&node.left, line, col);
        }
        syn::visit::visit_expr_binary(self, node);
    }

    fn visit_expr_method_call(&mut self, node: &'ast syn::ExprMethodCall) {
        let method = node.method.to_string();
        let loc = node.span().start();
        let line = loc.line;
        let col = loc.column + 1;
        if is_interior_mutator(&method) {
            let base = base_ident(&node.receiver);
            // Spec 031 D7: the nearest binding decides, so a local that hides a
            // `&T` param stops the effect. (A binding cannot hide a `static`:
            // rustc rejects it, E0530.)
            let bound = base.as_deref().and_then(|b| self.visible(b).next());
            let is_static = bound == Some(Binding::Static)
                || (bound.is_none() && base.as_deref().is_some_and(|b| self.statics.contains(b)));
            if bound == Some(Binding::SharedParam)
                || (self.shared_self && base.as_deref() == Some("self"))
            {
                // Hidden mutation through a shared `&` base (`&T` param, or `self`
                // when the receiver is `&self`). Checked FIRST so the anti-Goodhart
                // `&self` interior-mut case stays `hidden`.
                let base = base.expect("checked Some above");
                self.push_plain(
                    EffectKind::HiddenMutation,
                    Tier::Heuristic,
                    true,
                    line,
                    col,
                    format!(".{method} on shared &{base}"),
                    Some("interior-mut"),
                );
            } else if is_static {
                // F2: the receiver base is a file-level static written via an
                // interior-mutability mutator (`.store()`/`.swap()`/`.fetch_*` on an
                // atomic, `.set()` on a Cell/OnceLock, `.borrow_mut()` on a RefCell)
                // → global.mutation, class 6. (Mutex/RwLock `.lock()` is NOT in
                // is_interior_mutator and is not caught — see the task note.)
                let base = base.expect("checked Some above");
                self.push_plain(
                    EffectKind::GlobalMutation,
                    Tier::Heuristic,
                    false,
                    line,
                    col,
                    format!("interior write to global {base} via .{method}"),
                    None,
                );
            }
        } else if is_mutating_method(&method) {
            self.record_write(&node.receiver, line, col);
        }
        syn::visit::visit_expr_method_call(self, node);
    }
}

/// Interior-mutability mutators: a write hidden behind a shared `&` reference
/// (`RefCell`, `Cell`, atomics, `Mutex`). Receiver type is unknown → heuristic.
fn is_interior_mutator(name: &str) -> bool {
    matches!(name, "borrow_mut" | "set" | "replace" | "store" | "swap")
        || name.starts_with("fetch_")
}

/// True for compound-assignment operators (`+=`, `-=`, `*=`, …).
fn is_assign_op(op: &syn::BinOp) -> bool {
    use syn::BinOp::*;
    matches!(
        op,
        AddAssign(_)
            | SubAssign(_)
            | MulAssign(_)
            | DivAssign(_)
            | RemAssign(_)
            | BitXorAssign(_)
            | BitAndAssign(_)
            | BitOrAssign(_)
            | ShlAssign(_)
            | ShrAssign(_)
    )
}

/// Resolve the base ident of a place expression.
///
/// `u.dirty` → `u` (recurse into `Field.base`); `*self.x` → `self` (unwrap the
/// deref); `b` → `b` (a single-segment path); index/method receivers recurse.
fn base_ident(expr: &syn::Expr) -> Option<String> {
    match expr {
        syn::Expr::Path(p) if p.path.segments.len() == 1 => {
            Some(p.path.segments[0].ident.to_string())
        }
        syn::Expr::Field(f) => base_ident(&f.base),
        syn::Expr::Index(i) => base_ident(&i.expr),
        syn::Expr::Unary(u) if matches!(u.op, syn::UnOp::Deref(_)) => base_ident(&u.expr),
        syn::Expr::Reference(r) => base_ident(&r.expr),
        syn::Expr::Paren(p) => base_ident(&p.expr),
        syn::Expr::MethodCall(m) => base_ident(&m.receiver),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fxrank_core::effect::EffectKind;

    /// Parse a single `fn` and return the mutation effect kinds in its body.
    fn mut_kinds(src: &str) -> Vec<EffectKind> {
        let file = syn::parse_file(src).unwrap();
        let imports = ImportTable::from_file(&file);
        let statics = HashSet::new();
        let units = crate::functions::collect(&file, "t.rs");
        let unit = units.first().expect("expected one fn");
        detect(&unit.body, &unit.sig, &statics, &imports)
            .iter()
            .map(|e| e.kind)
            .collect()
    }

    /// #78/#55: writes to `for` / `if let` / `while let` / `match`-arm bindings
    /// must classify as `local.mutation`, not the captured-binding
    /// `hidden.mutation` FP (previously only `let` seeded locals — ~76× in dogfood).
    ///
    /// The closure form (`let c = |mut x| x.push(1)`) is now its OWN unit and is
    /// asserted separately in `closure_binding_seeds_locals_on_own_unit` — the
    /// closure's by-value `mut` param is a `mut` local of the closure unit.
    #[test]
    fn binding_forms_seed_locals_not_captured() {
        let cases = [
            "fn f(v: Vec<Vec<i32>>) { for mut x in v { x.push(1); } }",
            "fn f(o: Option<Vec<i32>>) { if let Some(mut x) = o { x.push(1); } }",
            "fn f(o: Option<Vec<i32>>) { while let Some(mut x) = o { x.push(1); } }",
            "fn f(r: Result<Vec<i32>, ()>) { match r { Ok(mut x) => x.push(1), _ => {} } }",
        ];
        for src in cases {
            let kinds = mut_kinds(src);
            assert!(
                !kinds.contains(&EffectKind::HiddenMutation),
                "binding form must not be captured hidden.mutation; src={src:?} got {kinds:?}"
            );
            assert!(
                kinds.contains(&EffectKind::LocalMutation),
                "the mutation should be local.mutation; src={src:?} got {kinds:?}"
            );
        }
    }

    /// A closure with a by-value `mut` param (`let c = |mut x: Vec<i32>| x.push(1)`)
    /// is its own unit (Task 2). Its by-value `mut` param is a `mut` local,
    /// so the write classifies as `local.mutation` on the closure
    /// unit — NOT the captured-binding `hidden.mutation` FP. Assert on the closure
    /// unit directly (the enclosing `f` transiently double-counts until Task 4).
    #[test]
    fn closure_binding_seeds_locals_on_own_unit() {
        let src = "fn f() { let c = |mut x: Vec<i32>| x.push(1); let _ = c; }";
        let file = syn::parse_file(src).unwrap();
        let imports = ImportTable::from_file(&file);
        let statics = HashSet::new();
        let units = crate::functions::collect(&file, "t.rs");
        let closure = units
            .iter()
            .find(|u| u.symbol == "c")
            .expect("closure must be collected as its own unit");
        assert_eq!(closure.symbol, "c", "let-bound closure adopts `c`");
        let kinds: Vec<EffectKind> = detect(&closure.body, &closure.sig, &statics, &imports)
            .iter()
            .map(|e| e.kind)
            .collect();
        assert!(
            !kinds.contains(&EffectKind::HiddenMutation),
            "closure by-value mut must not be captured hidden.mutation; got {kinds:?}"
        );
        assert!(
            kinds.contains(&EffectKind::LocalMutation),
            "the closure mutation should be local.mutation; got {kinds:?}"
        );
    }

    /// A closure with a TYPED `&mut` param (`|x: &mut Vec<i32>| x.push(1)`) must
    /// bind `x` as a `&mut` param (exactly like a typed named-fn param), so the
    /// write emits `param.mutation` — NOT silently nothing (an earlier version
    /// ignored the `Pat::Type` type of a closure param).
    #[test]
    fn closure_typed_mut_ref_param_emits_param_mutation() {
        let src = "fn f(v: &mut Vec<i32>) { let c = |x: &mut Vec<i32>| { x.push(1); }; c(v); }";
        let file = syn::parse_file(src).unwrap();
        let imports = ImportTable::from_file(&file);
        let statics = HashSet::new();
        let units = crate::functions::collect(&file, "t.rs");
        let closure = units
            .iter()
            .find(|u| u.symbol == "c")
            .expect("closure must be collected as its own unit");
        assert_eq!(closure.symbol, "c", "let-bound closure adopts `c`");
        let kinds: Vec<EffectKind> = detect(&closure.body, &closure.sig, &statics, &imports)
            .iter()
            .map(|e| e.kind)
            .collect();
        assert!(
            kinds.contains(&EffectKind::ParamMutation),
            "a typed &mut closure param mutation must be param.mutation; got {kinds:?}"
        );
    }
}
