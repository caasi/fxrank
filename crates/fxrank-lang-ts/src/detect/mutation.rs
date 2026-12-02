//! Mutation detection with escape analysis — the swc analog of
//! `fxrank-lang-rust`'s `detect/mutation.rs`.
//!
//! JavaScript/TypeScript has no `&mut` to read containment off the signature, so
//! the discount story is recovered by *escape analysis*: each write site is
//! classified by where its base binding lives, and that decides whether the
//! mutation is *contained* (visible and bounded — a body-local, or a
//! constructor initialising its own `this`) or *escaping* (a param the caller
//! shares, a captured outer binding, a real `this` field write on a method, or a
//! global).
//!
//! Each binding has an identity `(sym, ctxt)` from swc's resolver pass (#78, see
//! `functions::resolve_bindings`), so two same-name bindings in different scopes
//! differ. The walker seeds `params` from the signature. Then it walks the body
//! twice: the first walk collects `locals` (every binding that the body declares,
//! also hoisted `var` and function declarations), and the second walk classifies
//! each write by the identity of its **base ident**:
//!
//! | base `b`                                   | kind             | class | contained | hidden |
//! |--------------------------------------------|------------------|-------|-----------|--------|
//! | `this` in a constructor                    | `local.mutation` | 1     | **yes**   | no     |
//! | `this` in a normal method                  | `this.mutation`  | 3     | no        | no     |
//! | `b` ∈ params                               | `param.mutation` | 3     | no        | no     |
//! | `b` ∈ body-declared locals                 | `local.mutation` | 1     | **yes**   | no     |
//! | `b` declared by an enclosing function/block | `hidden.mutation`| 3  | no        | **yes**|
//! | `globalThis`/`window`/imported/module binding | `global.mutation`| 6  | no     | no     |
//! | otherwise (an ambient, undeclared name)    | `hidden.mutation`| 3     | no        | **yes**|
//!
//! Note: `globalThis`, `window`, imported bindings, and **module top-level
//! bindings** are recognised as `global.mutation`; other host globals
//! (`document`, `navigator`, …) currently fall through to `hidden.mutation`
//! (full DOM coverage is a deferred Milestone-B item).
//!
//! The `contained` bool is returned alongside each `Effect`; the boundary
//! discount is its sole consumer. Per spec 003 Deferred #3 (issue #29) a write
//! whose base is a **module top-level binding** (`module_bindings`) is escalated
//! to `global.mutation` (class 6) — the "module var used for cross-component
//! communication" anti-pattern — while a genuinely captured enclosing-function
//! local stays `hidden.mutation` (class 3). The binding identity decides: a
//! local, a param or an enclosing binding that has the name of a module binding
//! is not the module binding.
//!
//! Write sites we recognise: `=` and compound assignments (`AssignExpr`),
//! `++`/`--` (`UpdateExpr`), the `delete` unary operator (`UnaryExpr`), and
//! mutating method calls (`xs.push(…)`, `m.set(…)`, …) where the receiver's
//! base is taken as written.

use fxrank_core::confidence::detection_confidence;
use fxrank_core::effect::{Effect, EffectKind, Tier};
use fxrank_core::score::weight_for_class;
use std::collections::HashSet;
use swc_ecma_ast::{
    AssignExpr, AssignOp, AssignTarget, BindingIdent, Callee, Expr, Id, Ident, MemberExpr,
    MemberProp, ObjectPatProp, Pat, SimpleAssignTarget, UnaryExpr, UnaryOp, UpdateExpr,
    VarDeclarator,
};
use swc_ecma_visit::{Visit, VisitWith};

use crate::functions::{FnBodyOwned, FnSig};
use crate::imports::{ImportTable, ImportTarget, ModuleBindings};
use crate::source::SpanLines;

/// Detect mutation effects in `body`, classifying each write by escape analysis.
///
/// Returns `(Effect, contained)` pairs: the bool is the boundary-containment
/// signal Task 9's discount consumes.
pub fn detect(
    body: &FnBodyOwned,
    sig: &FnSig,
    is_constructor: bool,
    lines: &SpanLines,
    imports: &ImportTable,
    module_bindings: &ModuleBindings,
) -> Vec<(Effect, bool)> {
    detect_with_refs(
        body,
        sig,
        is_constructor,
        lines,
        imports,
        module_bindings,
        &HashSet::new(),
    )
}

/// Like [`detect`], but pre-seeds the walker's `ref_bindings` with `extra_refs`.
///
/// This is the inheritance path (Task 9): when an inline hook callback is
/// absorbed into its owning component, a write to `r.current` inside the
/// callback refers to a `const r = useRef(…)` declared in the *component* body,
/// not the callback's own scope. Pre-seeding the component's ref-binding names
/// lets that write still classify as `ref-cell-write` (`hidden.mutation`).
pub fn detect_with_refs(
    body: &FnBodyOwned,
    sig: &FnSig,
    is_constructor: bool,
    lines: &SpanLines,
    imports: &ImportTable,
    module_bindings: &ModuleBindings,
    extra_refs: &HashSet<String>,
) -> Vec<(Effect, bool)> {
    let mut walker = MutationWalker::seed(sig, is_constructor, lines, imports, module_bindings);
    // Two walks with one visitor, so the declarations are collected in exactly
    // the scope that the classifying walk enters (#78). JS hoists `var` and
    // function declarations, and a use before a `let` refers to it (TDZ), so all
    // declarations must be known before the first write is classified.
    walker.collecting = true;
    body.walk_with(&mut walker);
    walker.collecting = false;
    walker.ref_bindings.extend(extra_refs.iter().cloned());
    body.walk_with(&mut walker);
    walker.effects
}

struct MutationWalker<'a> {
    /// Bindings of the signature's parameter patterns, as `(sym, ctxt)` (#78).
    params: HashSet<Id>,
    /// Every binding that the body declares, as `(sym, ctxt)`, filled by the
    /// collecting walk (see [`MutationWalker::declare`]). The context is scope-qualified (see
    /// `functions::resolve_bindings`), so a block binding does not match a
    /// same-name use after its block, and a use before a hoisted `var` or
    /// function declaration still matches it.
    locals: HashSet<Id>,
    /// Idents bound to `useRef(...)` calls (`const r = useRef(0)` → `r`).
    /// Writes to `r.current` are `HiddenMutation` class 3 (ref-cell semantic),
    /// not the `LocalMutation` class 1 that `locals` would produce.
    ref_bindings: HashSet<String>,
    /// True when this unit is a class constructor (so `this.x = …` is local init).
    is_constructor: bool,
    lines: &'a SpanLines,
    imports: &'a ImportTable,
    /// Names introduced by the module's top-level declarations. A captured
    /// write whose base is one of these is module-shared state, escalated to
    /// `global.mutation` (class 6) rather than the `hidden.mutation` catch-all.
    module_bindings: &'a ModuleBindings,
    effects: Vec<(Effect, bool)>,
    /// True in the first walk: collect `locals`, record no write.
    collecting: bool,
}

impl<'a> MutationWalker<'a> {
    fn seed(
        sig: &FnSig,
        is_constructor: bool,
        lines: &'a SpanLines,
        imports: &'a ImportTable,
        module_bindings: &'a ModuleBindings,
    ) -> Self {
        let mut params = HashSet::new();
        for pat in &sig.params {
            for_each_pat_ident(pat, &mut |id| {
                params.insert(id.to_id());
            });
        }
        MutationWalker {
            params,
            locals: sig.self_binding.iter().cloned().collect(),
            ref_bindings: HashSet::new(),
            is_constructor,
            lines,
            imports,
            module_bindings,
            effects: Vec::new(),
            collecting: false,
        }
    }

    /// In the collecting walk, add a declared binding to `locals`.
    fn declare(&mut self, id: &Ident) {
        if self.collecting {
            self.locals.insert(id.to_id());
        }
    }

    /// Like [`Self::declare`], for a class, `enum` or `namespace` name. The name
    /// of a top-level one is a module binding, so the `<module>` unit keeps its
    /// writes `global.mutation` (spec 033 D3). Only `<module>` walks top-level
    /// declarations.
    fn declare_type_like(&mut self, id: &Ident) {
        if !self.module_bindings.is_top_level(&id.to_id()) {
            self.declare(id);
        }
    }

    /// Classify a write to a place expression by its base ident and emit.
    ///
    /// `verb` describes the write for the evidence string (`"write to"` for an
    /// assignment, `".push on"` for a mutating-method call).
    ///
    /// `is_direct_init` is `true` **only** for a plain `=` `AssignExpr`
    /// (`AssignOp::Assign`). Compound assignments (`+=`, `-=`, …), update
    /// expressions (`++`/`--`), `delete`, and mutating-method receivers all pass
    /// `false`. This is the sole gate for the constructor field-init containment
    /// discount — the verb string is NOT used for this decision.
    fn record_write(
        &mut self,
        place: &Expr,
        line: usize,
        col: usize,
        verb: &str,
        is_direct_init: bool,
    ) {
        if self.collecting {
            return;
        }
        let Some(base) = write_base(place) else {
            return;
        };
        // A ref binding (`const r = useRef(...)`) only qualifies as a ref-cell
        // write when the place targets `.current` (e.g. `r.current = 5`).
        // A bare reassignment of the binding itself (`r = makeRef()`) is NOT a
        // ref-cell write — it is a normal local mutation and must not be dropped.
        //
        // Guard: if `base` is a *parameter of this function*, do NOT treat it as
        // a ref-cell write even when the name matches a component's ref binding
        // (inherited via `detect_with_refs` / `extra_refs`). A callback param that
        // shadows a component's ref name is a normal param write — param shadow
        // wins over inherited ref binding. A genuine useRef binding is always a
        // `const/let r = useRef()` declarator (a local), never a param, so this
        // guard does not affect the component's own-body path.
        let is_ref_cell = match &base {
            Base::Binding(id) => {
                self.ref_bindings.contains(id.0.as_ref())
                    && !self.params.contains(id)
                    && has_current_in_chain(place)
            }
            Base::This => false,
        };
        let c = if is_ref_cell {
            // Ref-cell write: hidden mutation class 3, not contained.
            Classification::new(
                EffectKind::HiddenMutation,
                3,
                false,
                true,
                Tier::Heuristic,
                "ref cell",
            )
            .with_subreason("ref-cell-write")
        } else {
            self.classify(&base, place, is_direct_init)
        };
        let effect = Effect {
            kind: c.kind,
            class: c.class,
            discounted_to: None,
            weight: weight_for_class(c.class),
            line,
            col,
            tier: c.tier,
            hidden: c.hidden,
            contained: false,
            evidence: format!("{verb} {} {}", c.role, place_repr(place)),
            discount: None,
            subreason: c.subreason.map(String::from),
            confidence: detection_confidence(c.tier, false, false),
        };
        self.effects.push((effect, c.contained));
    }

    /// The escape-classification table: map a write's base ident to its effect
    /// kind, severity class, `contained` flag, `hidden` flag, tier, and an
    /// evidence role-word.
    ///
    /// Note: the `ref_bindings` case is intentionally NOT handled here. Ref-cell
    /// detection requires the full place expression (to check for `.current`), so
    /// it is handled in `record_write` before `classify` is called. By the time
    /// `classify` sees a ref-binding base, either it was a `.current` write (and
    /// `record_write` already emitted the ref-cell effect and returned) or it was a
    /// bare reassignment of the binding itself (e.g. `r = makeRef()`) and should
    /// fall through to normal classification here — `r` is in `locals`, so it
    /// becomes `local.mutation` class 1.
    fn classify(&self, base: &Base, place: &Expr, is_direct_init: bool) -> Classification {
        use EffectKind::*;
        let id = match base {
            Base::Binding(id) => id,
            Base::This => return self.classify_this(place, is_direct_init),
        };
        let name = id.0.as_ref();
        // A param first: `function f(o) { var o = o || {}; }` declares one binding
        // in JS (the `var` names the param again), and the caller shares it.
        if self.params.contains(id) {
            Classification::new(ParamMutation, 3, false, false, Tier::Heuristic, "param")
        } else if self.locals.contains(id) {
            Classification::new(LocalMutation, 1, true, false, Tier::Exact, "local")
        } else if self.module_bindings.is_enclosed(id) {
            // A binding of an enclosing function or block, written from a nested
            // unit (#78). Its name can match a module binding or an import; the
            // binding identity says it is the enclosing one, so it is captured.
            captured()
        } else if name == "globalThis"
            || name == "window"
            || self.imports.resolve(name).is_some()
            || self.module_bindings.contains(name)
            || self.module_bindings.is_top_level(id)
        {
            // A host global (`globalThis`/`window`), an imported binding, or a
            // write to a MODULE top-level binding — module-shared state used for
            // cross-component communication (issue #29). Checked AFTER
            // locals/params, so a function-scoped binding that shadows a module
            // name still wins. The binding identity also catches the module
            // bindings that the name list misses (#78): `enum`, `namespace`,
            // `import x = require()`, and a `var` hoisted out of a top-level block.
            Classification::new(GlobalMutation, 6, false, false, Tier::Heuristic, "global")
        } else {
            // No binding in the file: an ambient name (`document`, `process`, an
            // undeclared global). Hidden from the signature, not module-shared.
            captured()
        }
    }

    /// The `this` rows of the escape-classification table.
    fn classify_this(&self, place: &Expr, is_direct_init: bool) -> Classification {
        use EffectKind::*;
        if self.is_constructor && is_direct_init && direct_this_field(place) {
            // A DIRECT plain-`=` field-init `this.<ident> = …` — honest, bounded
            // local init. Compound assigns, updates, delete, and method receivers
            // are NOT direct inits and escape to this.mutation.
            Classification::new(LocalMutation, 1, true, false, Tier::Heuristic, "ctor this")
        } else {
            // Normal method, OR a constructor write that is NOT a direct field-init
            // (compound `+=`, update `++`, delete, method receiver `this.xs.push`,
            // subscript `this[i]`, deeper chain `this.a.b`) — escapes, not contained.
            Classification::new(ThisMutation, 3, false, false, Tier::Heuristic, "this field")
        }
    }

    /// `true` when `id` is a binding of this unit (a local or a param).
    fn is_own(&self, id: &Ident) -> bool {
        let id = id.to_id();
        self.locals.contains(&id) || self.params.contains(&id)
    }

    /// #50: `true` when `expr` is a bare identifier (modulo paren / TS wrappers)
    /// that is a **namespace import** (`import * as V`) and is not shadowed by a
    /// closer binding. An ES module namespace object is immutable, so a method
    /// call on it is never a mutation of the receiver. Only namespace imports
    /// qualify: a `default` / `named` import — or a CommonJS `const v =
    /// require(...)` (recorded as `Default`) — binds a possibly-mutable object, so
    /// `v.push(x)` keeps its `global.mutation` signal. The shadow guard mirrors
    /// `classify`'s locals/params-before-imports precedence, so a param/local that
    /// shadows the import name still classifies normally instead of being dropped.
    fn is_bare_namespace_import(&self, expr: &Expr) -> bool {
        matches!(
            strip_place_wrappers(expr),
            Expr::Ident(id)
                if self.module_bindings.is_top_level(&id.to_id())
                    && matches!(self.imports.import_target(&id.sym), Some(ImportTarget::Namespace))
        )
    }

    /// #55/D4: `true` when `expr` is an ambient web-storage global that the call
    /// detector already classifies as `net.fs.db`, so a mutating-method call on it
    /// is not a mutation of it and must not emit a captured-binding hidden.mutation.
    /// Recognizes both the bare form (`sessionStorage`, modulo shadowing by a
    /// closer local/param so a param of the same name keeps its real mutation) and
    /// the `window.`/`globalThis.`-qualified form — the read side canonicalizes the
    /// alias away (`calls.rs::strip_global_object_prefix`), so the mutation side
    /// must match it or `window.sessionStorage.clear()` double-emits a spurious
    /// `global.mutation` (base collapses to `window`).
    fn is_web_global_receiver(&self, expr: &Expr) -> bool {
        match strip_place_wrappers(expr) {
            // bare `sessionStorage` — shadow-aware.
            Expr::Ident(id) => {
                is_web_storage_name(&id.sym)
                    && !self.is_own(id)
                    && !self.module_bindings.is_enclosed(&id.to_id())
            }
            // `window.sessionStorage` / `globalThis.indexedDB` — the alias is not
            // shadow-checked, matching the read-side canonicalization.
            Expr::Member(MemberExpr {
                obj,
                prop: MemberProp::Ident(prop),
                ..
            }) => {
                is_web_storage_name(&prop.sym)
                    && matches!(
                        strip_place_wrappers(obj),
                        Expr::Ident(o) if matches!(o.sym.as_ref(), "window" | "globalThis")
                    )
            }
            _ => false,
        }
    }
}

/// The captured-binding row of the escape-classification table.
fn captured() -> Classification {
    Classification::new(
        EffectKind::HiddenMutation,
        3,
        false,
        true,
        Tier::Heuristic,
        "captured",
    )
    .with_subreason("captured-binding")
}

/// The ambient web-storage global names the call detector owns (see `detect/calls.rs`).
fn is_web_storage_name(name: &str) -> bool {
    matches!(name, "localStorage" | "sessionStorage" | "indexedDB")
}

/// The result of escape-classifying a write's base ident.
struct Classification {
    kind: EffectKind,
    class: u8,
    contained: bool,
    hidden: bool,
    tier: Tier,
    /// Role word for the evidence string (`"local"`, `"param"`, …).
    role: &'static str,
    /// Optional sub-reason threaded into the emitted `Effect.subreason`.
    subreason: Option<&'static str>,
}

impl Classification {
    fn new(
        kind: EffectKind,
        class: u8,
        contained: bool,
        hidden: bool,
        tier: Tier,
        role: &'static str,
    ) -> Self {
        Classification {
            kind,
            class,
            contained,
            hidden,
            tier,
            role,
            subreason: None,
        }
    }

    fn with_subreason(mut self, s: &'static str) -> Self {
        self.subreason = Some(s);
        self
    }
}

impl Visit for MutationWalker<'_> {
    fn visit_var_declarator(&mut self, node: &VarDeclarator) {
        if self.collecting {
            for_each_pat_ident(&node.name, &mut |id| self.declare(id));
        } else if let Some(init) = &node.init
            && is_use_ref_call(init)
        {
            // Record the bound ident(s) of a `useRef(...)` call as ref bindings,
            // so `.current` writes are classified correctly. This stays in walk
            // order: a `.current` write before the `useRef` is not a ref cell.
            collect_pat_bindings(&node.name, &mut self.ref_bindings);
        }
        node.visit_children_with(self);
    }

    fn visit_catch_clause(&mut self, node: &swc_ecma_ast::CatchClause) {
        if let Some(param) = &node.param {
            for_each_pat_ident(param, &mut |id| self.declare(id));
        }
        node.visit_children_with(self);
    }

    fn visit_fn_decl(&mut self, node: &swc_ecma_ast::FnDecl) {
        self.declare(&node.ident);
        node.visit_children_with(self);
    }

    fn visit_class_decl(&mut self, node: &swc_ecma_ast::ClassDecl) {
        self.declare_type_like(&node.ident);
        node.visit_children_with(self);
    }

    fn visit_ts_enum_decl(&mut self, node: &swc_ecma_ast::TsEnumDecl) {
        self.declare_type_like(&node.id);
        node.visit_children_with(self);
    }

    fn visit_ts_module_decl(&mut self, node: &swc_ecma_ast::TsModuleDecl) {
        if let swc_ecma_ast::TsModuleName::Ident(id) = &node.id {
            self.declare_type_like(id);
        }
        node.visit_children_with(self);
    }

    fn visit_assign_expr(&mut self, node: &AssignExpr) {
        // Both plain `=` and compound (`+=`, `-=`, …) ops are writes.
        // Only plain `=` qualifies as a direct field-init for the ctor discount.
        let is_direct_init = node.op == AssignOp::Assign;
        // The collecting walk skips the clone of the target.
        if !self.collecting
            && let Some(base) = assign_target_base(&node.left)
        {
            let (line, col) = self.lines.line_col(node.span);
            self.record_write(&base, line, col, "write to", is_direct_init);
        }
        node.visit_children_with(self);
    }

    fn visit_update_expr(&mut self, node: &UpdateExpr) {
        // `x++` / `--y` write to `node.arg` — never a direct field-init.
        let (line, col) = self.lines.line_col(node.span);
        self.record_write(&node.arg, line, col, "update", false);
        node.visit_children_with(self);
    }

    fn visit_unary_expr(&mut self, node: &UnaryExpr) {
        // `delete obj.key` writes to (deletes a property of) the operand's base
        // — never a direct field-init.
        if node.op == UnaryOp::Delete {
            let (line, col) = self.lines.line_col(node.span);
            self.record_write(&node.arg, line, col, "delete on", false);
        }
        node.visit_children_with(self);
    }

    fn visit_call_expr(&mut self, node: &swc_ecma_ast::CallExpr) {
        // A mutating method call (`xs.push(…)`) writes to the receiver's base
        // — never a direct field-init.
        if !self.collecting
            && let Callee::Expr(callee) = &node.callee
            && let Expr::Member(MemberExpr { obj, prop, .. }) = callee.as_ref()
            && let MemberProp::Ident(method) = prop
            && is_mutating_method(&method.sym)
            // #50: a method call whose receiver is a bare **namespace import**
            // (`import * as V; V.add()`) is a call on an immutable ES module
            // namespace, not a mutation of it — the effect belongs to the callee.
            // Only namespace imports are suppressed; a module-level binding
            // (`m.set()`, indistinguishable from the #29 module-shared case), a
            // default/named/`require` import (a possibly-mutable object), and deeper
            // member receivers all still record a write.
            && !self.is_bare_namespace_import(obj)
            // #55/D4: same principle for the ambient web-storage globals whose IO
            // the call detector already owns (`sessionStorage.clear()` → net.fs.db
            // there). A mutating call on one is a call on the global, not a
            // mutation of it — don't also emit a spurious captured-binding
            // hidden.mutation.
            && !self.is_web_global_receiver(obj)
        {
            let (line, col) = self.lines.line_col(node.span);
            self.record_write(obj, line, col, &format!(".{} on", method.sym), false);
        }
        node.visit_children_with(self);
    }

    // A nested function, arrow or constructor is its own unit. A class body
    // (field initializers, static blocks) and a namespace body are walked with
    // this unit, so their declarations are locals of this unit.
    fn visit_arrow_expr(&mut self, _n: &swc_ecma_ast::ArrowExpr) {}
    fn visit_function(&mut self, _n: &swc_ecma_ast::Function) {}
    fn visit_constructor(&mut self, _n: &swc_ecma_ast::Constructor) {}
}

/// Reconstruct the base place expression of an `AssignTarget`.
///
/// `Simple(Ident)` → the bound ident; `Simple(Member)` → recurse into the
/// member object via `base_ident`. TS-wrapper targets (`TsAs`, `TsNonNull`,
/// `TsSatisfies`, `TsTypeAssertion`) unwrap their inner expression and resolve
/// the base via `base_ident`, symmetric with the `Expr::Ts*` arms there.
/// Destructuring targets (`[a] = …`, `{a} = …`) are best-effort `None`.
fn assign_target_base(target: &AssignTarget) -> Option<Expr> {
    match target {
        AssignTarget::Simple(SimpleAssignTarget::Ident(BindingIdent { id, .. })) => {
            Some(Expr::Ident(id.clone()))
        }
        AssignTarget::Simple(SimpleAssignTarget::Member(m)) => Some(Expr::Member(m.clone())),
        AssignTarget::Simple(SimpleAssignTarget::Paren(p)) => Some((*p.expr).clone()),
        // TS-only wrappers: unwrap the inner expression, symmetric with the
        // `Expr::Ts*` arms in `base_ident`.
        AssignTarget::Simple(SimpleAssignTarget::TsAs(e)) => Some((*e.expr).clone()),
        AssignTarget::Simple(SimpleAssignTarget::TsNonNull(e)) => Some((*e.expr).clone()),
        AssignTarget::Simple(SimpleAssignTarget::TsSatisfies(e)) => Some((*e.expr).clone()),
        AssignTarget::Simple(SimpleAssignTarget::TsTypeAssertion(e)) => Some((*e.expr).clone()),
        _ => None,
    }
}

/// The base of a write: `this`, or a binding as `(sym, ctxt)`.
enum Base {
    This,
    Binding(Id),
}

/// The base of a place expression, with the binding identity of an ident base.
/// Sees through the same wrappers as [`base_ident`].
fn write_base(expr: &Expr) -> Option<Base> {
    match expr {
        Expr::Ident(id) => Some(Base::Binding(id.to_id())),
        Expr::This(_) => Some(Base::This),
        Expr::Member(m) => write_base(&m.obj),
        Expr::Paren(p) => write_base(&p.expr),
        Expr::TsAs(e) => write_base(&e.expr),
        Expr::TsNonNull(e) => write_base(&e.expr),
        Expr::TsTypeAssertion(e) => write_base(&e.expr),
        Expr::TsSatisfies(e) => write_base(&e.expr),
        _ => None,
    }
}

/// Resolve the base ident of a place expression.
///
/// `u.dirty` → `u` (recurse into the member object); `xs[i]` → `xs`;
/// `this.v` → `this`; `(p)` → recurse. Mirrors the Rust `base_ident`.
fn base_ident(expr: &Expr) -> Option<String> {
    match expr {
        Expr::Ident(id) => Some(id.sym.to_string()),
        Expr::This(_) => Some("this".to_string()),
        Expr::Member(m) => base_ident(&m.obj),
        Expr::Paren(p) => base_ident(&p.expr),
        // See through TS-only wrappers: `(globalThis as any).z`, `x!.y`, etc.
        Expr::TsAs(e) => base_ident(&e.expr),
        Expr::TsNonNull(e) => base_ident(&e.expr),
        Expr::TsTypeAssertion(e) => base_ident(&e.expr),
        Expr::TsSatisfies(e) => base_ident(&e.expr),
        _ => None,
    }
}

/// Render a write's place expression as a readable path for evidence — `this.dirty`,
/// `this.a.b`, `this.#priv`, `xs[…]`. Unlike `base_ident` (which collapses to the base binding for
/// classification), this keeps the property chain, so the evidence names the field
/// actually written rather than just the base `this`/binding (#56).
fn place_repr(expr: &Expr) -> String {
    match expr {
        Expr::Ident(id) => id.sym.to_string(),
        Expr::This(_) => "this".to_string(),
        Expr::Paren(p) => place_repr(&p.expr),
        Expr::Member(m) => {
            let obj = place_repr(&m.obj);
            match &m.prop {
                MemberProp::Ident(p) => format!("{obj}.{}", p.sym),
                MemberProp::Computed(_) => format!("{obj}[…]"),
                MemberProp::PrivateName(p) => format!("{obj}.#{}", p.name),
            }
        }
        // See through the same TS-only wrappers as `base_ident`.
        Expr::TsAs(e) => place_repr(&e.expr),
        Expr::TsNonNull(e) => place_repr(&e.expr),
        Expr::TsTypeAssertion(e) => place_repr(&e.expr),
        Expr::TsSatisfies(e) => place_repr(&e.expr),
        // Fall back to the base ident for shapes we don't render specially.
        _ => base_ident(expr).unwrap_or_else(|| "?".to_string()),
    }
}

/// `true` iff `place` is a DIRECT named-field place off bare `this` — `this.x`
/// or `this.#x` (a private field init is still a direct field init). The only
/// constructor write shape that stays a contained `local.mutation` (F4). A
/// computed `this[i]`, a method-call receiver (`this.xs.push`), or a deeper
/// chain (`this.a.b`) all return `false` and escape to `this.mutation`.
fn direct_this_field(place: &Expr) -> bool {
    match place {
        Expr::Member(m) => {
            // A *named* field place — `this.x` (Ident) or `this.#x` (PrivateName) —
            // is a direct field-init. A computed `this[i]` (Computed) is a member-chain
            // write, not a field-init, and escapes. (Match `&m.prop` by reference.)
            if !matches!(&m.prop, MemberProp::Ident(_) | MemberProp::PrivateName(_)) {
                return false;
            }
            matches!(strip_place_wrappers(&m.obj), Expr::This(_))
        }
        Expr::Paren(p) => direct_this_field(&p.expr),
        Expr::TsAs(e) => direct_this_field(&e.expr),
        Expr::TsNonNull(e) => direct_this_field(&e.expr),
        Expr::TsTypeAssertion(e) => direct_this_field(&e.expr),
        Expr::TsSatisfies(e) => direct_this_field(&e.expr),
        _ => false,
    }
}

/// Strip `Paren` / TS-only wrappers to reach the underlying receiver, mirroring
/// what `base_ident` sees through.
fn strip_place_wrappers(expr: &Expr) -> &Expr {
    match expr {
        Expr::Paren(p) => strip_place_wrappers(&p.expr),
        Expr::TsAs(e) => strip_place_wrappers(&e.expr),
        Expr::TsNonNull(e) => strip_place_wrappers(&e.expr),
        Expr::TsTypeAssertion(e) => strip_place_wrappers(&e.expr),
        Expr::TsSatisfies(e) => strip_place_wrappers(&e.expr),
        other => other,
    }
}

/// Collect every binding ident introduced by a pattern into `out`.
///
/// Handles `Ident`, array/object destructuring, defaults (`= v`), and rest
/// (`...rest`). Best-effort for nested destructuring (the same spirit as the
/// Rust `collect_pat_bindings`).
pub(crate) fn collect_pat_bindings(pat: &Pat, out: &mut HashSet<String>) {
    for_each_pat_ident(pat, &mut |id| {
        out.insert(id.sym.to_string());
    });
}

/// Call `f` with every binding ident that a pattern introduces (the walk of
/// [`collect_pat_bindings`], keeping the ident so its context is available).
pub(crate) fn for_each_pat_ident(pat: &Pat, f: &mut impl FnMut(&Ident)) {
    match pat {
        Pat::Ident(b) => f(&b.id),
        Pat::Array(a) => {
            for elem in a.elems.iter().flatten() {
                for_each_pat_ident(elem, f);
            }
        }
        Pat::Object(o) => {
            for prop in &o.props {
                match prop {
                    ObjectPatProp::KeyValue(kv) => for_each_pat_ident(&kv.value, f),
                    ObjectPatProp::Assign(a) => f(&a.key.id),
                    ObjectPatProp::Rest(r) => for_each_pat_ident(&r.arg, f),
                }
            }
        }
        Pat::Assign(a) => for_each_pat_ident(&a.left, f),
        Pat::Rest(r) => for_each_pat_ident(&r.arg, f),
        _ => {}
    }
}

/// Mutating methods whose receiver-base we treat as written. Receiver type is
/// unknown, so this is conservative (collection / Map / Set mutators).
fn is_mutating_method(name: &str) -> bool {
    matches!(
        name,
        "push"
            | "pop"
            | "shift"
            | "unshift"
            | "splice"
            | "sort"
            | "reverse"
            | "fill"
            | "copyWithin"
            | "set"
            | "add"
            | "delete"
            | "clear"
    )
}

/// Return `true` when `expr` is a direct `useRef(...)` call (or `React.useRef(...)`).
///
/// Recognises both the bare form (`useRef(0)`) and the qualified form
/// (`React.useRef(0)`). The member form is restricted to a receiver ident
/// of exactly `React` — `foo.useRef(...)` does NOT qualify. Does not require
/// any imports — callee is matched syntactically.
pub(crate) fn is_use_ref_call(expr: &Expr) -> bool {
    let call = match expr {
        Expr::Call(c) => c,
        _ => return false,
    };
    match &call.callee {
        Callee::Expr(callee_expr) => match callee_expr.as_ref() {
            // bare `useRef(...)`
            Expr::Ident(id) => id.sym.as_ref() == "useRef",
            // qualified `React.useRef(...)` — receiver MUST be the ident `React`
            Expr::Member(MemberExpr { obj, prop, .. }) => {
                matches!(prop, MemberProp::Ident(id) if id.sym.as_ref() == "useRef")
                    && matches!(obj.as_ref(), Expr::Ident(id) if id.sym.as_ref() == "React")
            }
            _ => false,
        },
        _ => false,
    }
}

/// Return `true` when the place expression's member chain contains `.current`
/// at any level (e.g. `r.current` or `r.current.foo`).
fn has_current_in_chain(expr: &Expr) -> bool {
    match expr {
        Expr::Member(m) => {
            if matches!(&m.prop, MemberProp::Ident(id) if id.sym.as_ref() == "current") {
                return true;
            }
            has_current_in_chain(&m.obj)
        }
        Expr::Paren(p) => has_current_in_chain(&p.expr),
        Expr::TsAs(e) => has_current_in_chain(&e.expr),
        Expr::TsNonNull(e) => has_current_in_chain(&e.expr),
        Expr::TsTypeAssertion(e) => has_current_in_chain(&e.expr),
        Expr::TsSatisfies(e) => has_current_in_chain(&e.expr),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::functions;
    use crate::imports::ImportTable;
    use crate::source::Lang;
    use fxrank_core::effect::EffectKind;

    /// Parse `src` as JS/TS, find the function named `fn_name`, run the mutation
    /// detector, and return the `(Effect, contained)` pairs.
    fn detect_in_fn(src: &str, fn_name: &str) -> Vec<(Effect, bool)> {
        let (module, cm, scope) =
            functions::parse_module_scoped(src, "t.ts", Lang::Ts).expect("parse");
        let lines = SpanLines::new(cm);
        let imports = ImportTable::from_module(&module);
        let module_bindings = crate::imports::module_bindings(&module, scope);
        let units = functions::collect(&module, "t.ts", &lines);
        let unit = units
            .iter()
            .find(|u| u.symbol == fn_name)
            .expect("unit not found");
        detect(
            &unit.body,
            &unit.sig,
            unit.is_constructor,
            &lines,
            &imports,
            &module_bindings,
        )
    }

    /// Shorthand: parse `src`, find the first function named `C`, run detection.
    fn detect_in(src: &str) -> Vec<(Effect, bool)> {
        detect_in_fn(src, "C")
    }

    #[test]
    fn useref_current_write_is_hidden_mutation() {
        // a component body: const r = useRef(0); r.current = 5;
        let effects = detect_in("function C(){ const r = useRef(0); r.current = 5; return null; }");
        let e = effects
            .iter()
            .map(|(e, _)| e)
            .find(|e| e.kind == EffectKind::HiddenMutation)
            .expect("hidden mutation");
        assert_eq!(e.effective_class(), 3);
        assert_eq!(e.subreason.as_deref(), Some("ref-cell-write"));
        // and it must NOT be classified as a contained local:
        assert!(
            effects
                .iter()
                .all(|(e, contained)| !(*contained && e.kind == EffectKind::HiddenMutation))
        );
    }

    #[test]
    fn local_write_stays_local_mutation() {
        // a plain local write should still be LocalMutation class 1
        let effects = detect_in("function C(){ let x = 0; x = 5; }");
        let e = effects
            .iter()
            .map(|(e, _)| e)
            .find(|e| e.kind == EffectKind::LocalMutation)
            .expect("local mutation");
        assert_eq!(e.effective_class(), 1);
        assert_eq!(e.subreason, None);
    }

    #[test]
    fn non_react_member_useref_is_not_ref_binding() {
        // Fix ②: `foo.useRef(0)` is NOT a React ref binding — only bare `useRef`
        // or `React.useRef` count. A write to `r.current` after `foo.useRef` should
        // classify as a normal local-ish write, NOT a ref-cell-write HiddenMutation.
        let effects =
            detect_in("function C(){ const r = foo.useRef(0); r.current = 1; return null; }");
        // Must NOT produce a ref-cell-write.
        let ref_cell_writes: Vec<_> = effects
            .iter()
            .filter(|(e, _)| e.subreason.as_deref() == Some("ref-cell-write"))
            .collect();
        assert!(
            ref_cell_writes.is_empty(),
            "foo.useRef wrongly recognised as a React ref binding, got {ref_cell_writes:?}"
        );
        // The `r.current = 1` write should still produce some mutation effect
        // (local, since `r` is a `const`-declared local).
        let has_mutation = effects.iter().any(|(e, _)| {
            matches!(
                e.kind,
                EffectKind::LocalMutation
                    | EffectKind::HiddenMutation
                    | EffectKind::ParamMutation
                    | EffectKind::GlobalMutation
            )
        });
        assert!(
            has_mutation,
            "expected some mutation effect for r.current = 1"
        );
    }

    #[test]
    fn react_qualified_useref_still_works() {
        // Fix ②: `React.useRef(0)` MUST still be recognised as a ref binding, and
        // a subsequent `r.current = 1` MUST produce a ref-cell-write HiddenMutation.
        let effects =
            detect_in("function C(){ const r = React.useRef(0); r.current = 1; return null; }");
        let e = effects
            .iter()
            .map(|(e, _)| e)
            .find(|e| e.subreason.as_deref() == Some("ref-cell-write"))
            .expect("React.useRef should still produce a ref-cell-write");
        assert_eq!(e.effective_class(), 3);
        assert_eq!(e.kind, EffectKind::HiddenMutation);
    }

    /// Helper: parse `src`, find the function unit whose symbol starts with
    /// `sym_prefix`, and call `detect_with_refs` on it with `extra_refs`.
    fn detect_with_refs_in_fn(
        src: &str,
        sym_prefix: &str,
        extra_refs: HashSet<String>,
    ) -> Vec<(Effect, bool)> {
        let (module, cm, scope) =
            functions::parse_module_scoped(src, "t.ts", Lang::Ts).expect("parse");
        let lines = SpanLines::new(cm);
        let imports = ImportTable::from_module(&module);
        let module_bindings = crate::imports::module_bindings(&module, scope);
        let units = functions::collect(&module, "t.ts", &lines);
        let unit = units
            .iter()
            .find(|u| u.symbol.starts_with(sym_prefix))
            .unwrap_or_else(|| panic!("no unit with symbol starting with {sym_prefix:?}"));
        detect_with_refs(
            &unit.body,
            &unit.sig,
            unit.is_constructor,
            &lines,
            &imports,
            &module_bindings,
            &extra_refs,
        )
    }

    #[test]
    fn callback_param_shadowing_component_ref_is_not_ref_cell_write() {
        // Bug ⑥: a callback param `r` that shadows a component's useRef binding
        // must NOT be treated as a ref-cell write. `detect_with_refs` is called
        // with extra_refs = {"r"} (simulating the component's ref binding), but the
        // callback itself declares `r` as a parameter — so `r.current = 1` inside
        // the callback body is a param write (ParamMutation class 3), NOT a
        // HiddenMutation ref-cell-write.
        let src = "const cb = (r) => { r.current = 1; };";
        let extra_refs: HashSet<String> = ["r".to_string()].into_iter().collect();
        let effects = detect_with_refs_in_fn(src, "cb", extra_refs);
        // Must NOT produce a ref-cell-write.
        let ref_cell_writes: Vec<_> = effects
            .iter()
            .filter(|(e, _)| e.subreason.as_deref() == Some("ref-cell-write"))
            .collect();
        assert!(
            ref_cell_writes.is_empty(),
            "callback param `r` shadowing component ref wrongly classified as ref-cell-write: {ref_cell_writes:?}"
        );
        // Must produce a ParamMutation instead.
        let param_mut = effects
            .iter()
            .find(|(e, _)| e.kind == EffectKind::ParamMutation)
            .expect("expected ParamMutation for r.current = 1 where r is a param");
        assert_eq!(param_mut.0.effective_class(), 3);
    }

    #[test]
    fn bare_ref_reassign_is_local_not_dropped() {
        // Fix ①: a bare reassignment of a `useRef` binding (`r = makeRef()`) must NOT
        // be dropped. `r` is a `let`-declared local, so it should produce a LocalMutation
        // class 1 effect, not be silently discarded and not be a ref-cell-write.
        let effects = detect_in("function C(){ let r = useRef(0); r = makeRef(); return null; }");
        // Must produce at least one LocalMutation (the `r = makeRef()` write).
        let local = effects
            .iter()
            .find(|(e, _)| e.kind == EffectKind::LocalMutation)
            .expect("expected a LocalMutation for bare ref reassignment — was dropped (bug)");
        assert_eq!(local.0.effective_class(), 1);
        assert_eq!(local.0.subreason, None);
        // Must NOT produce a ref-cell-write for the bare reassignment.
        let ref_cell_writes: Vec<_> = effects
            .iter()
            .filter(|(e, _)| e.subreason.as_deref() == Some("ref-cell-write"))
            .collect();
        assert!(
            ref_cell_writes.is_empty(),
            "bare ref reassignment wrongly classified as ref-cell-write"
        );
    }

    #[test]
    fn non_current_member_write_on_ref_binding_is_not_ref_cell_write() {
        // A write to a non-`.current` member of a ref binding (`r.foo = x`) must
        // NOT produce a ref-cell-write. `has_current_in_chain` returns false for
        // `r.foo`, so it falls through to normal local-mutation classification.
        let effects = detect_in("function C(){ const r = useRef(0); r.foo = 1; return null; }");
        let ref_cell_writes: Vec<_> = effects
            .iter()
            .filter(|(e, _)| e.subreason.as_deref() == Some("ref-cell-write"))
            .collect();
        assert!(
            ref_cell_writes.is_empty(),
            "non-.current member write on ref binding wrongly classified as ref-cell-write: {ref_cell_writes:?}"
        );
    }

    #[test]
    fn ctor_direct_field_init_stays_local_mutation() {
        // F4: a DIRECT field-init `this.x = 1` in a constructor stays
        // local.mutation/1/contained (MUST NOT regress).
        let effects = detect_in_fn(
            "class C { x = 0; constructor(){ this.x = 1; } }",
            "C.constructor",
        );
        let e = effects
            .iter()
            .find(|(e, _)| e.kind == EffectKind::LocalMutation)
            .expect("direct this.x = 1 must be local.mutation");
        assert_eq!(e.0.effective_class(), 1);
        assert!(e.1, "direct field-init must be contained == true");
        assert!(
            !effects
                .iter()
                .any(|(e, _)| e.kind == EffectKind::ThisMutation),
            "direct field-init must not escape to this.mutation"
        );
    }

    #[test]
    fn ctor_method_call_on_this_escapes_to_this_mutation() {
        // F4: a mutating-method receiver on `this` (`this.items.push(1)`) is NOT a
        // direct field-init — escapes to this.mutation/3/not-contained.
        let effects = detect_in_fn(
            "class C { items = []; constructor(){ this.items.push(1); } }",
            "C.constructor",
        );
        let e = effects
            .iter()
            .find(|(e, _)| e.kind == EffectKind::ThisMutation)
            .expect("this.items.push(1) must escape to this.mutation");
        assert_eq!(e.0.effective_class(), 3);
        assert!(
            !e.1,
            "method-call receiver on this must be contained == false"
        );
        assert!(
            !effects
                .iter()
                .any(|(e, c)| *c && e.kind == EffectKind::LocalMutation),
            "method-call receiver on this must not collapse to contained local.mutation"
        );
    }

    #[test]
    fn ctor_subscript_write_on_this_escapes_to_this_mutation() {
        // F4: a subscript write on `this` (`this[i] = 1`) is a member-chain write,
        // not a direct `this.<ident>` field-init — escapes to this.mutation/3.
        let effects = detect_in_fn(
            "class C { constructor(i: number){ this[i] = 1; } }",
            "C.constructor",
        );
        let e = effects
            .iter()
            .find(|(e, _)| e.kind == EffectKind::ThisMutation)
            .expect("this[i] = 1 must escape to this.mutation");
        assert_eq!(e.0.effective_class(), 3);
        assert!(!e.1, "subscript write on this must be contained == false");
    }

    #[test]
    fn this_field_write_evidence_names_the_property() {
        // #56: the evidence must name the field actually written (`this.dirty`), not
        // collapse to the bare base `this` — a method `this.<field> = …` is this.mutation.
        let effects = detect_in_fn("class K { m(){ this.dirty = true; } }", "K.m");
        let e = effects
            .iter()
            .map(|(e, _)| e)
            .find(|e| e.kind == EffectKind::ThisMutation)
            .expect("this.dirty = true in a method must be this.mutation");
        assert!(
            e.evidence.contains("this.dirty"),
            "evidence must name the field, got: {:?}",
            e.evidence
        );

        // Private fields render their name too (review): `this.#d`, not `this.#`.
        let pe = detect_in_fn("class K { #d = 0; m(){ this.#d = 1; } }", "K.m");
        let p = pe
            .iter()
            .map(|(e, _)| e)
            .find(|e| e.kind == EffectKind::ThisMutation)
            .expect("this.#d = 1 must be this.mutation");
        assert!(
            p.evidence.contains("this.#d"),
            "private-field evidence must name the field, got: {:?}",
            p.evidence
        );
    }

    #[test]
    fn ctor_compound_assign_on_this_escapes() {
        // Copilot finding: `this.x += 1` in a constructor must escape to
        // this.mutation/3/not-contained, not stay contained as local.mutation.
        let effects = detect_in_fn(
            "class C { x = 0; constructor(){ this.x += 1; } }",
            "C.constructor",
        );
        let e = effects
            .iter()
            .find(|(e, _)| e.kind == EffectKind::ThisMutation)
            .expect("this.x += 1 must escape to this.mutation/3");
        assert_eq!(e.0.effective_class(), 3);
        assert!(!e.1, "compound assign on this must be contained == false");
        assert!(
            !effects
                .iter()
                .any(|(e, c)| *c && e.kind == EffectKind::LocalMutation),
            "compound assign on this must not stay as contained local.mutation"
        );
    }

    #[test]
    fn ctor_update_on_this_escapes() {
        // Copilot finding: `this.x++` in a constructor must escape to
        // this.mutation/3/not-contained, not stay contained as local.mutation.
        let effects = detect_in_fn(
            "class C { x = 0; constructor(){ this.x++; } }",
            "C.constructor",
        );
        let e = effects
            .iter()
            .find(|(e, _)| e.kind == EffectKind::ThisMutation)
            .expect("this.x++ must escape to this.mutation/3");
        assert_eq!(e.0.effective_class(), 3);
        assert!(!e.1, "update expr on this must be contained == false");
        assert!(
            !effects
                .iter()
                .any(|(e, c)| *c && e.kind == EffectKind::LocalMutation),
            "update expr on this must not stay as contained local.mutation"
        );
    }

    #[test]
    fn captured_binding_write_has_captured_subreason() {
        // F3: a captured ENCLOSING-FUNCTION local (`counter`, declared in `outer`,
        // mutated in nested `C`) is hidden.mutation/3 with subreason
        // "captured-binding". (Pre-#29 this used a module-level `counter`; that now
        // escalates to global.mutation, so the fixture nests the binding.)
        let effects = detect_in_fn(
            "function outer(){ let counter = 0; function C(){ counter += 1; } return C; }",
            "C",
        );
        let e = effects
            .iter()
            .find(|(e, _)| e.kind == EffectKind::HiddenMutation)
            .expect("captured write must be hidden.mutation");
        assert_eq!(e.0.effective_class(), 3);
        assert!(e.0.hidden, "captured write stays hidden == true");
        assert!(!e.1, "captured write stays contained == false");
        assert_eq!(e.0.subreason.as_deref(), Some("captured-binding"));
        assert_ne!(e.0.subreason.as_deref(), Some("ref-cell-write"));
    }

    // ── issue #29: module-level binding mutation escalates to global.mutation ──

    #[test]
    fn module_level_let_mutation_is_global() {
        // A write to a module-level `let shared` from inside a function is a write
        // to module-shared state — global.mutation (class 6), NOT hidden.mutation.
        let effects = detect_in_fn("let shared = {}; function f(){ shared.x = 1; }", "f");
        // Exactly one global.mutation, naming the var — guards against an accidental
        // pass if some unrelated global write is ever introduced.
        let globals: Vec<_> = effects
            .iter()
            .map(|(e, _)| e)
            .filter(|e| e.kind == EffectKind::GlobalMutation && e.evidence.contains("shared"))
            .collect();
        assert_eq!(
            globals.len(),
            1,
            "expected exactly one global.mutation naming `shared`"
        );
        assert_eq!(globals[0].effective_class(), 6);
        assert!(
            effects
                .iter()
                .all(|(e, _)| e.kind != EffectKind::HiddenMutation),
            "module-level write wrongly classified as hidden.mutation"
        );
    }

    #[test]
    fn module_level_const_map_mutation_is_global() {
        // Mutating a module `const`'s contents (`m.set(...)`) registers as a write
        // on the base ident `m`, a module binding -> global.mutation.
        let effects = detect_in_fn("const m = new Map(); function f(){ m.set('k', 1); }", "f");
        let e = effects
            .iter()
            .map(|(e, _)| e)
            .find(|e| e.kind == EffectKind::GlobalMutation)
            .expect("expected a global.mutation for .set on module-level `m`");
        assert_eq!(e.effective_class(), 6);
    }

    /// #50: a mutating-method CALL whose receiver is a bare imported name
    /// (a namespace import `V.add()`) is a call on an immutable ES module
    /// namespace, not a mutation of it — must NOT escalate to global.mutation.
    /// The effect, if any, belongs to the callee. The module-level-binding case
    /// (`m.set()` on a `const m = new Map()`) is intentionally NOT suppressed: it
    /// is syntactically identical to the genuine #29 module-shared mutation and
    /// unresolvable without type info, so it stays global.mutation (see the
    /// `module_level_const_map_mutation_is_global` pin).
    #[test]
    fn method_call_on_bare_imported_name_is_not_mutation() {
        // Namespace import used as a pure-math helper.
        let effects = detect_in_fn(
            "import * as V from 'vecmath'; function f(a,b){ return V.add(a,b); }",
            "f",
        );
        assert!(
            effects
                .iter()
                .all(|(e, _)| e.kind != EffectKind::GlobalMutation),
            "V.add() on a namespace import must not be GlobalMutation, got: {:?}",
            effects.iter().map(|(e, _)| e.kind).collect::<Vec<_>>()
        );

        // BOUNDARY (must stay a true positive): `.set` on a module-level Map is a
        // genuine module-shared mutation (#29) and is unaffected by the import gate.
        let kept = detect_in_fn("const m = new Map(); function g(){ m.set('k', 1); }", "g");
        assert!(
            kept.iter()
                .any(|(e, _)| e.kind == EffectKind::GlobalMutation),
            "m.set() on a module-level binding must stay GlobalMutation, got: {:?}",
            kept.iter().map(|(e, _)| e.kind).collect::<Vec<_>>()
        );
    }

    /// #50 regression (local review): the namespace-import suppression must respect
    /// `classify`'s locals/params-before-imports precedence, and must not swallow a
    /// default / named / `require` import (a possibly-mutable object).
    #[test]
    fn method_call_suppression_respects_shadowing_and_non_namespace_imports() {
        // A param shadows the namespace-import name → the param mutation must survive.
        let shadowed = detect_in_fn(
            "import * as V from 'vecmath'; function f(V) { V.push(1); }",
            "f",
        );
        assert!(
            shadowed
                .iter()
                .any(|(e, _)| e.kind == EffectKind::ParamMutation),
            "a param `V` shadowing `import * as V` must stay ParamMutation, got: {:?}",
            shadowed.iter().map(|(e, _)| e.kind).collect::<Vec<_>>()
        );

        // Default / named imports, and a CommonJS `require`, all bind a
        // possibly-mutable object → keep global.mutation (only namespace imports
        // are suppressed).
        for (label, src) in [
            (
                "default",
                "import cache from './cache'; function g() { cache.set('k', 1); }",
            ),
            (
                "named",
                "import { cache } from './cache'; function g() { cache.set('k', 1); }",
            ),
            (
                "require",
                "const cache = require('./cache'); function g() { cache.set('k', 1); }",
            ),
        ] {
            let effects = detect_in_fn(src, "g");
            assert!(
                effects
                    .iter()
                    .any(|(e, _)| e.kind == EffectKind::GlobalMutation),
                "{label}-import `cache.set()` must stay GlobalMutation, got: {:?}",
                effects.iter().map(|(e, _)| e.kind).collect::<Vec<_>>()
            );
        }
    }

    /// D4 (#55): a mutating-method call on a bare ambient web-storage global
    /// (`sessionStorage.clear()`) is a call on the global — its IO is scored by the
    /// call detector as net.fs.db — NOT a captured-binding mutation of it. The
    /// mutation walker must not double-emit a spurious hidden.mutation c3.
    #[test]
    fn mutating_call_on_web_global_is_not_a_captured_mutation() {
        for src in [
            "function f() { sessionStorage.clear(); }",
            "function f() { localStorage.clear(); }",
            // F2: the `window.`/`globalThis.`-qualified forms too — the read side
            // canonicalizes these, so the mutation side must not double-emit
            // (base collapses to `window` → spurious global.mutation otherwise).
            "function f() { window.sessionStorage.clear(); }",
            "function f() { globalThis.localStorage.clear(); }",
        ] {
            let effects = detect_in_fn(src, "f");
            assert!(
                effects
                    .iter()
                    .all(|(e, _)| e.kind != EffectKind::HiddenMutation
                        && e.kind != EffectKind::GlobalMutation),
                "web-global .clear() must not emit a spurious mutation; src={src:?} got {:?}",
                effects.iter().map(|(e, _)| e.kind).collect::<Vec<_>>()
            );
        }

        // Shadow boundary: a PARAM named `sessionStorage` is a real param mutation,
        // kept (the guard checks locals/params first, like the #50 gate).
        let shadowed = detect_in_fn(
            "function f(sessionStorage) { sessionStorage.clear(); }",
            "f",
        );
        assert!(
            shadowed
                .iter()
                .any(|(e, _)| e.kind == EffectKind::ParamMutation),
            "a param named sessionStorage must keep its ParamMutation, got {:?}",
            shadowed.iter().map(|(e, _)| e.kind).collect::<Vec<_>>()
        );
    }

    #[test]
    fn captured_enclosing_local_stays_hidden() {
        // A captured ENCLOSING-FUNCTION local (declared in an outer function,
        // mutated in a nested function) is NOT module-level — it must stay
        // hidden.mutation (class 3). Guards that we only escalated module bindings.
        // From `inner`'s perspective `acc` is a captured outer binding (not its
        // param/own-local, not a module binding).
        let effects = detect_in_fn(
            "function outer(){ let acc = {}; function inner(){ acc.x = 1; } return inner; }",
            "inner",
        );
        let e = effects
            .iter()
            .map(|(e, _)| e)
            .find(|e| e.kind == EffectKind::HiddenMutation)
            .expect("expected hidden.mutation for captured enclosing-function local `acc`");
        assert_eq!(e.effective_class(), 3);
        assert_eq!(e.subreason.as_deref(), Some("captured-binding"));
        assert!(
            effects
                .iter()
                .all(|(e, _)| e.kind != EffectKind::GlobalMutation),
            "captured enclosing-function local wrongly escalated to global.mutation"
        );
    }

    #[test]
    fn function_local_shadowing_module_binding_is_local() {
        // A module `let shared` AND a function that declares its OWN `let shared`
        // then writes it -> local.mutation (class 1): the write names the function's own
        // binding, which has a different identity from the module binding (#78).
        let effects = detect_in_fn(
            "let shared = {}; function f(){ let shared = {}; shared.x = 1; }",
            "f",
        );
        let e = effects
            .iter()
            .map(|(e, _)| e)
            .find(|e| e.kind == EffectKind::LocalMutation)
            .expect(
                "expected local.mutation — function-scoped `shared` shadows the module binding",
            );
        assert_eq!(e.effective_class(), 1);
        assert!(
            effects
                .iter()
                .all(|(e, _)| e.kind != EffectKind::GlobalMutation),
            "shadowing local wrongly escalated to global.mutation"
        );
    }
}
