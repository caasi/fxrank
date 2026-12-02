//! Collect function units from a parsed swc `Module`.
//!
//! A "function unit" is any node with a concrete body that detectors can walk:
//! - Function declarations (`function foo() {}`)
//! - Function expressions (`const x = function () {}`)
//! - Arrow functions (`const f = () => {}`, `[1].map(x => x)`)
//! - Class methods, getters, and setters (`class C { m() {} get g() {} }`)
//! - Object-literal methods, getters, and setters (`{ m() {}, get g() {} }`)
//!
//! This is the swc analog of `fxrank-lang-rust`'s `functions::collect`. Each
//! [`FnUnit`] owns the data later detector tasks need (signature + body), so the
//! `SourceMap` and `Module` can be dropped after collection. Because swc's
//! `Function` (params: `Vec<Param>`, body: `Option<BlockStmt>`) and `ArrowExpr`
//! (params: `Vec<Pat>`, body: `BlockStmtOrExpr`) differ, we normalize both into
//! a small owned representation: [`FnSig`] (params as `Vec<Pat>` + return
//! annotation) and [`FnBodyOwned`] (a statement block *or* a bare expression).
//!
//! **Nested functions are their own units.** The collector recurses via
//! `visit_children_with`, so a function defined inside another function yields a
//! separate `FnUnit`; child effects are never rolled into the parent.
//!
//! **Symbol naming.** Declarations and class/object members use their own name
//! (`foo`, `C.method`, `C.get g`, `C.set g`, `C.constructor`). Arrows take the
//! binding name when assigned directly to a `const`/`let`/`var` declarator
//! (`const f = () => {}` -> `f`); otherwise they fall back to `<arrow@L{line}C{col}>`
//! (inline callbacks such as `[1].map(x => x)`). Anonymous function expressions
//! use `<fn@L{line}C{col}>` as their positional fallback.

use swc_common::{DUMMY_SP, SyntaxContext};
use swc_ecma_ast::{
    ArrowExpr, BlockStmtOrExpr, Class, ClassDecl, ClassMethod, Constructor, Decl, DefaultDecl,
    Expr, ExprStmt, FnDecl, FnExpr, Function, GetterProp, Ident, MethodKind, MethodProp, Module,
    ModuleDecl, ModuleItem, ParamOrTsParamProp, Pat, PrivateMethod, PropName, SetterProp, Stmt,
    TsTypeAnn, VarDeclarator,
};
use swc_ecma_visit::{Visit, VisitWith};

use crate::source::SpanLines;

/// A normalized, owned function signature.
///
/// `params` is the parameter pattern list with both forms unified: a
/// `Function`'s `Vec<Param>` is mapped to each `Param.pat`, and an `ArrowExpr`'s
/// `Vec<Pat>` is taken as-is. `return_type` is the optional TS return annotation
/// (used by coverage and mutation-seeding tasks). Setters expose their single
/// parameter through `params` too.
#[derive(Clone, Default)]
pub struct FnSig {
    /// Parameter patterns (normalized across function forms).
    pub params: Vec<Pat>,
    /// The TypeScript return-type annotation, if present.
    pub return_type: Option<TsTypeAnn>,
    /// The name of a named function expression (`function self() {}`). JS binds
    /// it inside the function's own scope, so the body can write it (#78).
    pub self_binding: Option<swc_ecma_ast::Id>,
}

/// The owned body of a function unit.
///
/// A block carries its statements; an arrow with an expression body carries that
/// single expression. Detectors walk whichever variant is present.
#[derive(Clone)]
pub enum FnBodyOwned {
    /// A `{ ... }` block (function declarations, methods, block-bodied arrows).
    /// `None`-bodied functions (ambient/overload signatures) yield an empty Vec.
    Block(Vec<Stmt>),
    /// A bare expression body, e.g. the `x` in `x => x`.
    Expr(Box<Expr>),
}

impl FnBodyOwned {
    /// Drive a swc `Visit` over this body (block stmts or the single expr).
    pub fn walk_with<V: swc_ecma_visit::Visit>(&self, v: &mut V) {
        use swc_ecma_visit::VisitWith;
        match self {
            FnBodyOwned::Block(stmts) => {
                for s in stmts {
                    s.visit_with(v);
                }
            }
            FnBodyOwned::Expr(e) => e.visit_with(v),
        }
    }
}

/// A concrete function unit — a named (or positionally-named) node with a body
/// that can be analysed for effects. `sig` and `body` are owned clones so
/// detectors can walk them after the source `Module` is dropped.
pub struct FnUnit {
    /// Display symbol: `foo`, `f`, `C.method`, `C.get g`, `C.set g`,
    /// `C.constructor`, or `<arrow@L{line}C{col}>`.
    pub symbol: String,
    /// Collision-resistant id: `path:line:col:symbol` (col is the 1-based char column).
    pub id: String,
    /// Source file path (as passed in).
    pub path: String,
    /// 1-based line number of the function's name / node span.
    pub line: usize,
    /// 1-based character column of the function's name / node span.
    /// Task 9 reads this directly; do not recover it by splitting `id` (both
    /// `path` and `symbol` can contain `:`).
    pub col: usize,
    /// Whether this function is `async`.
    pub is_async: bool,
    /// Whether this is a class constructor. Task 8's mutation detector uses
    /// this to distinguish contained `this.x = …` (constructor — local init)
    /// from escaping `this.x = …` (normal method — `this.mutation`).
    pub is_constructor: bool,
    /// Normalized signature (params + return annotation).
    pub sig: FnSig,
    /// Owned body for detectors to walk.
    pub body: FnBodyOwned,
}

/// Parse `src` as `lang` into a swc `Module`, keeping the `SourceMap` alive.
///
/// swc spans are bare `BytePos` offsets; resolving them to line numbers needs
/// the `SourceMap` that parsed the file. Returning the `cm` alongside the
/// `Module` lets callers build a [`SpanLines`] and resolve every node's line
/// (the syn frontend gets this for free via `span().start().line`, but swc does
/// not). `parse_and_collect` and detector tests both build on this.
pub fn parse_module(
    src: &str,
    path: &str,
    lang: crate::source::Lang,
) -> Result<
    (
        swc_ecma_ast::Module,
        swc_common::sync::Lrc<swc_common::SourceMap>,
    ),
    swc_ecma_parser::error::Error,
> {
    parse_module_scoped(src, path, lang).map(|(module, cm, _)| (module, cm))
}

/// The scope of the module itself, as the resolver pass names it: the
/// `SyntaxContext` of every module-scope binding (#78). Only
/// [`parse_module_scoped`] makes one, from the parse of the same module.
#[derive(Clone, Copy, Debug)]
pub struct ModuleScope(pub(crate) SyntaxContext);

/// [`parse_module`], plus the [`ModuleScope`] that `imports::module_bindings` needs.
#[allow(clippy::type_complexity)]
pub fn parse_module_scoped(
    src: &str,
    path: &str,
    lang: crate::source::Lang,
) -> Result<
    (
        swc_ecma_ast::Module,
        swc_common::sync::Lrc<swc_common::SourceMap>,
        ModuleScope,
    ),
    swc_ecma_parser::error::Error,
> {
    use swc_common::{FileName, SourceMap, sync::Lrc};
    use swc_ecma_parser::{Parser, StringInput, lexer::Lexer};

    let cm: Lrc<SourceMap> = Default::default();
    let fm = cm.new_source_file(FileName::Custom(path.into()).into(), src.to_string());
    let lexer = Lexer::new(
        lang.syntax(),
        Default::default(),
        StringInput::from(&*fm),
        None,
    );
    let mut parser = Parser::new_from(lexer);
    let mut module = parser.parse_module()?;
    let scope = resolve_bindings(&mut module, lang);
    Ok((module, cm, scope))
}

/// Give each binding a scope-qualified identity (#78): swc's own `resolver` pass
/// writes a `SyntaxContext` into every `Ident`, so `(sym, ctxt)` names one binding.
/// Two same-name bindings in different scopes get different contexts, and a use
/// gets the context of the binding it refers to, with JS hoisting and block rules.
///
/// The marks live only for this call: detectors compare contexts for equality and
/// never read the hygiene data, so no `GLOBALS` is needed after parsing. The
/// returned context is the one the pass gives to module-scope bindings; it is
/// taken from the pass, not inferred from the declarations, because a module can
/// bind only through forms such as `export default class` or a `var` in a block.
fn resolve_bindings(module: &mut swc_ecma_ast::Module, lang: crate::source::Lang) -> ModuleScope {
    use swc_common::{GLOBALS, Globals, Mark};
    use swc_ecma_visit::VisitMutWith;
    GLOBALS.set(&Globals::new(), || {
        let unresolved = Mark::new();
        let top_level = Mark::new();
        let typescript = lang.syntax().typescript();
        module.visit_mut_with(&mut swc_ecma_transforms_base::resolver(
            unresolved, top_level, typescript,
        ));
        ModuleScope(SyntaxContext::empty().apply_mark(top_level))
    })
}

/// Parse `src` as `lang` and collect its function units.
///
/// A convenience entry point that owns the swc parse plumbing (build a
/// `SourceMap`, lex, parse a module, resolve lines) and returns the units plus
/// any parse error. Detector and integration tests use this so they don't have
/// to repeat the parser setup. Internally it calls [`parse_module`] and then
/// drops the `Module`/`SourceMap` after collecting (each `FnUnit` owns its data).
pub fn parse_and_collect(
    src: &str,
    path: &str,
    lang: crate::source::Lang,
) -> Result<Vec<FnUnit>, swc_ecma_parser::error::Error> {
    let (module, cm) = parse_module(src, path, lang)?;
    let lines = SpanLines::new(cm);
    Ok(collect(&module, path, &lines))
}

/// Collect all function units from a parsed module at `path`.
///
/// `lines` resolves spans to 1-based line numbers (built from the same
/// `SourceMap` that parsed the module).
pub fn collect(module: &swc_ecma_ast::Module, path: &str, lines: &SpanLines) -> Vec<FnUnit> {
    let mut collector = Collector {
        path,
        lines,
        class_name: None,
        pending_name: None,
        units: Vec::new(),
    };
    module.visit_with(&mut collector);
    collector.units
}

/// Build a synthetic `FnUnit` representing the module's top-level initialisation
/// code — the "import-time" effects that run when the file is first loaded.
///
/// Collects all top-level executable statements:
/// - `ModuleItem::Stmt(stmt)` — bare statements (`fetch(...)`, `let x = ...`,
///   expression statements, etc.).
/// - `ModuleItem::ModuleDecl(ExportDecl(Decl::Var(...)))` — `export const/let`
///   declarations whose initialisers may be effectful calls (e.g.
///   `export const client = createClient()`). The entire `var` declaration is
///   turned into a `Stmt::Decl(Decl::Var(...))` so that call-detectors walking
///   the body see the initialiser expression.
///
/// Import declarations (`import x from '...'`) are `ModuleDecl` items that carry
/// no runtime execution effect on their own and are deliberately excluded.
///
/// The body is `FnBodyOwned::Block(<collected stmts>)`. Because the TS detectors
/// have own-body semantics (they do NOT recurse into nested `function`/arrow
/// bodies), scoring this unit captures exactly the import-time effects — nested
/// function definitions inside the module are their own units and are not
/// double-counted.
///
/// Returns `None` when the module has no top-level executable statements (e.g. a
/// module that consists solely of imports and function/class declarations) — the
/// caller uses this to avoid allocating an empty unit.
pub fn module_init_unit(module: &Module, path: &str) -> Option<FnUnit> {
    let mut stmts: Vec<Stmt> = Vec::new();

    for item in &module.body {
        match item {
            // Bare executable statement at module level (expression statements,
            // variable declarations, etc.).
            //
            // Function DECLARATIONS are defined at module load but their bodies
            // do NOT execute at import time:
            //   `function f() { fetch("x"); }` — body runs only when called.
            // Skipping them avoids a false `<module>` when the only top-level
            // item is a function whose body has effects.  The ≥1-effect guard
            // downstream catches the case anyway, but an accurate early-None is
            // cheaper and self-documenting.
            //
            // Class DECLARATIONS are intentionally NOT skipped here: a bare
            // `class C { static x = fetch() }` runs its static field initialisers
            // at import time and IS executable.  The class-walker stops at method
            // bodies, so only static-init effects are attributed to `<module>`.
            // A class with no static effectful inits produces an empty `stmts`
            // body and is dropped by the ≥1-effect guard.
            //
            // `export class C { static x = fetch() }` comes through the
            // `ExportDecl(Decl::Class)` arm below (already handled correctly).
            ModuleItem::Stmt(Stmt::Decl(Decl::Fn(_))) => {
                // Function declaration: body does not run at import time — skip.
            }
            ModuleItem::Stmt(stmt) => {
                stmts.push(stmt.clone());
            }
            // `export const/let/var x = expr` — the initialiser can have effects.
            // Re-wrap as a `Stmt::Decl(Decl::Var(...))` so the call-walker sees
            // the initialiser expressions when it walks the synthetic body.
            ModuleItem::ModuleDecl(ModuleDecl::ExportDecl(export)) => {
                match &export.decl {
                    Decl::Var(v) => {
                        stmts.push(Stmt::Decl(Decl::Var(Box::new((**v).clone()))));
                    }
                    // `export class Foo { static x = expr; static { ... } }` —
                    // static field initialisers and static blocks run at import
                    // time and must be captured. Re-wrap as a `Stmt::Decl` so the
                    // call-walker (which stops at `visit_function` / `visit_arrow_expr`
                    // / `visit_constructor`) visits the static-init expressions and
                    // static-block bodies without descending into method bodies.
                    Decl::Class(c) => {
                        stmts.push(Stmt::Decl(Decl::Class(c.clone())));
                    }
                    _ => {}
                }
            }
            // `export default class Foo { static x = expr }` — same reasoning.
            // `ClassExpr` may or may not have an ident; synthesise a dummy ident
            // (`<default>` at DUMMY_SP) for anonymous classes so that `ClassDecl`
            // (which requires an `Ident`) can be constructed.
            ModuleItem::ModuleDecl(ModuleDecl::ExportDefaultDecl(export)) => {
                if let DefaultDecl::Class(c_expr) = &export.decl {
                    let ident = c_expr.ident.clone().unwrap_or_else(|| {
                        Ident::new("<default>".into(), DUMMY_SP, SyntaxContext::empty())
                    });
                    let class_decl = ClassDecl {
                        ident,
                        declare: false,
                        class: c_expr.class.clone(),
                    };
                    stmts.push(Stmt::Decl(Decl::Class(class_decl)));
                }
            }
            // `export default <expr>` — the expression is evaluated at import
            // time and may have effects (e.g. `export default fetch("x")`,
            // `export default createClient()`). Wrap it as a bare expression
            // statement so the call-walker sees it. The downstream ≥1-effect
            // guard drops pure cases (e.g. `export default 42`).
            // Note: `export default function` / `export default class` are
            // handled as `ExportDefaultDecl` above, not here.
            ModuleItem::ModuleDecl(ModuleDecl::ExportDefaultExpr(export)) => {
                stmts.push(Stmt::Expr(ExprStmt {
                    span: DUMMY_SP,
                    expr: export.expr.clone(),
                }));
            }
            // All other module declarations (import, export *, re-exports,
            // type/interface aliases, etc.) carry no own-body runtime effect.
            _ => {}
        }
    }

    if stmts.is_empty() {
        return None;
    }

    let symbol = "<module>".to_string();
    let id = format!("{path}:1:1:<module>");
    Some(FnUnit {
        symbol,
        id,
        path: path.to_string(),
        line: 1,
        col: 1,
        is_async: false,
        is_constructor: false,
        sig: FnSig::default(),
        body: FnBodyOwned::Block(stmts),
    })
}

struct Collector<'a> {
    path: &'a str,
    lines: &'a SpanLines,
    /// Name of the enclosing class, threaded while walking class members.
    class_name: Option<String>,
    /// Binding name for an arrow/fn-expr that is the direct `init` of the
    /// declarator currently being walked. Consumed by the next
    /// `visit_arrow_expr` / `visit_fn_expr`.
    pending_name: Option<String>,
    units: Vec<FnUnit>,
}

impl Collector<'_> {
    fn push(
        &mut self,
        symbol: String,
        // `(line, col)` is one source coordinate, kept as a single param so the
        // 1-based line and column always travel together (and to stay under
        // clippy's `too_many_arguments` threshold).
        (line, col): (usize, usize),
        is_async: bool,
        is_constructor: bool,
        sig: FnSig,
        body: FnBodyOwned,
    ) {
        let id = format!("{}:{}:{}:{}", self.path, line, col, symbol);
        self.units.push(FnUnit {
            symbol,
            id,
            path: self.path.to_string(),
            line,
            col,
            is_async,
            is_constructor,
            sig,
            body,
        });
    }
}

/// Map a `Function`'s `Vec<Param>` to a `Vec<Pat>`.
fn params_of_function(f: &Function) -> Vec<Pat> {
    f.params.iter().map(|p| p.pat.clone()).collect()
}

/// Build a `FnBodyOwned` from a `Function` body (`None` -> empty block).
fn body_of_function(f: &Function) -> FnBodyOwned {
    match &f.body {
        Some(block) => FnBodyOwned::Block(block.stmts.clone()),
        None => FnBodyOwned::Block(Vec::new()),
    }
}

/// Unwrap an optional boxed `TsTypeAnn` into an owned clone.
fn return_type_of(rt: &Option<Box<TsTypeAnn>>) -> Option<TsTypeAnn> {
    rt.as_ref().map(|t| (**t).clone())
}

/// Extract a method/property name from a `PropName`. Computed keys (`[expr]`)
/// fall back to `"<computed>"`.
fn prop_name(key: &PropName) -> String {
    match key {
        PropName::Ident(i) => i.sym.to_string(),
        // `Wtf8Atom` has no `Display`; `to_atom_lossy()` produces a UTF-8 `Atom`
        // (borrowing if already valid UTF-8, reallocating only for lone surrogates).
        PropName::Str(s) => s.value.to_atom_lossy().to_string(),
        PropName::Num(n) => n.value.to_string(),
        PropName::BigInt(b) => b.value.to_string(),
        PropName::Computed(_) => "<computed>".to_string(),
    }
}

/// Returns `true` when `init` is a `memo(…)` / `forwardRef(…)` call whose
/// **first argument** is an arrow or function expression.
///
/// This guard is load-bearing: only the first argument is the component body.
/// `memo(x, () => …)` (comparison function as second arg) must NOT mis-bind.
/// Nested wrappers (`memo(forwardRef(fn))`) are a documented Milestone-A miss —
/// the outer name is not attributed to the doubly-wrapped inner function.
///
/// For the **member form** (`X.memo(…)` / `X.forwardRef(…)`), only the receiver
/// `React` is recognized (i.e. `React.memo` / `React.forwardRef`). An arbitrary
/// `foo.memo(…)` is NOT treated as a React wrapper — only the `React` namespace
/// identifier is allowed as the object. The bare-ident form (`memo(…)` /
/// `forwardRef(…)`) remains unrestricted, since imports can bring those names
/// directly into scope.
fn react_wrapped_inner(init: Option<&Expr>) -> bool {
    let Some(Expr::Call(call)) = init else {
        return false;
    };
    let callee_name = match &call.callee {
        swc_ecma_ast::Callee::Expr(e) => match e.as_ref() {
            Expr::Ident(i) => Some(i.sym.to_string()),
            // Only React.memo / React.forwardRef — not arbitrary X.memo.
            Expr::Member(m) => {
                let receiver_is_react = matches!(
                    m.obj.as_ref(),
                    Expr::Ident(obj) if obj.sym.as_ref() == "React"
                );
                if receiver_is_react {
                    match &m.prop {
                        swc_ecma_ast::MemberProp::Ident(i) => Some(i.sym.to_string()),
                        _ => None,
                    }
                } else {
                    None
                }
            }
            _ => None,
        },
        _ => None,
    };
    matches!(callee_name.as_deref(), Some("memo") | Some("forwardRef"))
        && matches!(
            call.args.first().map(|a| a.expr.as_ref()),
            Some(Expr::Arrow(_)) | Some(Expr::Fn(_))
        )
}

impl Visit for Collector<'_> {
    fn visit_fn_decl(&mut self, node: &FnDecl) {
        let symbol = node.ident.sym.to_string();
        let (line, col) = self.lines.line_col(node.ident.span);
        let f = &node.function;
        let sig = FnSig {
            params: params_of_function(f),
            return_type: return_type_of(&f.return_type),
            ..FnSig::default()
        };
        self.push(
            symbol,
            (line, col),
            f.is_async,
            false,
            sig,
            body_of_function(f),
        );
        // Recurse into the body so nested functions become their own units.
        node.visit_children_with(self);
    }

    fn visit_fn_expr(&mut self, node: &FnExpr) {
        let f = &node.function;
        // Prefer the function expression's own name, then the binding name, then
        // a positional fallback.
        let (line, col) = self.lines.line_col(f.span);
        let symbol = node
            .ident
            .as_ref()
            .map(|i| i.sym.to_string())
            .or_else(|| self.pending_name.take())
            .unwrap_or_else(|| format!("<fn@L{line}C{col}>"));
        let sig = FnSig {
            params: params_of_function(f),
            return_type: return_type_of(&f.return_type),
            self_binding: node.ident.as_ref().map(Ident::to_id),
        };
        self.push(
            symbol,
            (line, col),
            f.is_async,
            false,
            sig,
            body_of_function(f),
        );
        node.visit_children_with(self);
    }

    fn visit_arrow_expr(&mut self, node: &ArrowExpr) {
        let (line, col) = self.lines.line_col(node.span);
        let symbol = self
            .pending_name
            .take()
            .unwrap_or_else(|| format!("<arrow@L{line}C{col}>"));
        let sig = FnSig {
            params: node.params.clone(),
            return_type: return_type_of(&node.return_type),
            ..FnSig::default()
        };
        let body = match &*node.body {
            BlockStmtOrExpr::BlockStmt(block) => FnBodyOwned::Block(block.stmts.clone()),
            BlockStmtOrExpr::Expr(expr) => FnBodyOwned::Expr(expr.clone()),
        };
        self.push(symbol, (line, col), node.is_async, false, sig, body);
        node.visit_children_with(self);
    }

    fn visit_var_declarator(&mut self, node: &VarDeclarator) {
        // When `const f = () => {}` / `const f = function () {}`, hand the
        // binding name to the arrow/fn-expr we're about to walk.
        //
        // Also handle `const C = memo(fn)` / `const C = forwardRef(arrow)`:
        // the inner function is the first argument, and it is the next
        // arrow/fn-expr visited during `node.visit_children_with(self)`, so
        // setting `pending_name` here delivers the outer binding to it.
        // `react_wrapped_inner` guards that only arg-0 arrow/fn shapes qualify,
        // so a stray `memo(x, () => …)` comparison-function arg is not mis-bound.
        let name = match &node.name {
            Pat::Ident(b) => Some(b.id.sym.to_string()),
            _ => None,
        };
        let directly_callable = matches!(
            node.init.as_deref(),
            Some(Expr::Arrow(_)) | Some(Expr::Fn(_))
        ) || react_wrapped_inner(node.init.as_deref());
        if directly_callable {
            self.pending_name = name;
        }
        node.visit_children_with(self);
        // Clear in case it wasn't consumed (defensive; the matched child always
        // consumes it via `.take()`).
        self.pending_name = None;
    }

    fn visit_class(&mut self, node: &Class) {
        // The class name is set by `visit_class_decl` / `visit_class_expr`
        // before delegating here; default to "<class>" for anonymous classes.
        let class = self
            .class_name
            .clone()
            .unwrap_or_else(|| "<class>".to_string());

        // Class methods are collected here — not via an overridden
        // `visit_class_method` — because the `Visit` trait gives
        // `visit_class_method` no class-name context. The subsequent
        // `node.visit_children_with(self)` recurses into member BODIES (to
        // catch nested arrows/fn-exprs inside method bodies) and does NOT
        // re-emit the method units: the default `visit_class_method` never
        // calls `visit_fn_decl`/`visit_fn_expr`, so there is no double-emit.
        for member in &node.body {
            match member {
                swc_ecma_ast::ClassMember::Constructor(c) => self.collect_constructor(&class, c),
                swc_ecma_ast::ClassMember::Method(m) => self.collect_class_method(&class, m),
                swc_ecma_ast::ClassMember::PrivateMethod(m) => {
                    self.collect_private_method(&class, m)
                }
                _ => {}
            }
        }

        // Walk children (member bodies, computed keys, nested classes) so nested
        // functions are collected. We clear `class_name` so it doesn't leak into
        // unrelated nested scopes; nested classes re-establish it themselves.
        let saved = self.class_name.take();
        node.visit_children_with(self);
        self.class_name = saved;
    }

    fn visit_class_decl(&mut self, node: &swc_ecma_ast::ClassDecl) {
        let saved = self.class_name.replace(node.ident.sym.to_string());
        node.class.visit_with(self);
        self.class_name = saved;
    }

    fn visit_class_expr(&mut self, node: &swc_ecma_ast::ClassExpr) {
        let name = node
            .ident
            .as_ref()
            .map(|i| i.sym.to_string())
            .or_else(|| self.pending_name.take());
        let saved = std::mem::replace(&mut self.class_name, name);
        node.class.visit_with(self);
        self.class_name = saved;
    }

    fn visit_decl(&mut self, node: &Decl) {
        // Default impl, retained explicitly so the dispatch above is visible.
        node.visit_children_with(self);
    }

    fn visit_method_prop(&mut self, node: &MethodProp) {
        let f = &node.function;
        let (line, col) = self.lines.line_col(f.span);
        let symbol = prop_name(&node.key);
        let sig = FnSig {
            params: params_of_function(f),
            return_type: return_type_of(&f.return_type),
            ..FnSig::default()
        };
        self.push(
            symbol,
            (line, col),
            f.is_async,
            false,
            sig,
            body_of_function(f),
        );
        node.visit_children_with(self);
    }

    fn visit_getter_prop(&mut self, node: &GetterProp) {
        let (line, col) = self.lines.line_col(node.span);
        let symbol = format!("get {}", prop_name(&node.key));
        let sig = FnSig {
            params: Vec::new(),
            return_type: return_type_of(&node.type_ann),
            ..FnSig::default()
        };
        let body = match &node.body {
            Some(block) => FnBodyOwned::Block(block.stmts.clone()),
            None => FnBodyOwned::Block(Vec::new()),
        };
        self.push(symbol, (line, col), false, false, sig, body);
        node.visit_children_with(self);
    }

    fn visit_setter_prop(&mut self, node: &SetterProp) {
        let (line, col) = self.lines.line_col(node.span);
        let symbol = format!("set {}", prop_name(&node.key));
        let sig = FnSig {
            params: vec![(*node.param).clone()],
            return_type: None,
            ..FnSig::default()
        };
        let body = match &node.body {
            Some(block) => FnBodyOwned::Block(block.stmts.clone()),
            None => FnBodyOwned::Block(Vec::new()),
        };
        self.push(symbol, (line, col), false, false, sig, body);
        node.visit_children_with(self);
    }
}

impl Collector<'_> {
    fn collect_class_method(&mut self, class: &str, m: &ClassMethod) {
        let f = &m.function;
        let (line, col) = self.lines.line_col(f.span);
        let name = prop_name(&m.key);
        let symbol = match m.kind {
            MethodKind::Method => format!("{class}.{name}"),
            MethodKind::Getter => format!("{class}.get {name}"),
            MethodKind::Setter => format!("{class}.set {name}"),
        };
        let sig = FnSig {
            params: params_of_function(f),
            return_type: return_type_of(&f.return_type),
            ..FnSig::default()
        };
        self.push(
            symbol,
            (line, col),
            f.is_async,
            false,
            sig,
            body_of_function(f),
        );
    }

    fn collect_private_method(&mut self, class: &str, m: &PrivateMethod) {
        let f = &m.function;
        let (line, col) = self.lines.line_col(f.span);
        let symbol = format!("{class}.#{}", m.key.name);
        let sig = FnSig {
            params: params_of_function(f),
            return_type: return_type_of(&f.return_type),
            ..FnSig::default()
        };
        self.push(
            symbol,
            (line, col),
            f.is_async,
            false,
            sig,
            body_of_function(f),
        );
    }

    fn collect_constructor(&mut self, class: &str, c: &Constructor) {
        let (line, col) = self.lines.line_col(c.span);
        let symbol = format!("{class}.constructor");
        // Constructor params may include TS parameter properties (`public x: T`);
        // extract the underlying `Pat` from each variant.
        let params: Vec<Pat> = c
            .params
            .iter()
            .map(|p| match p {
                ParamOrTsParamProp::Param(param) => param.pat.clone(),
                ParamOrTsParamProp::TsParamProp(ts) => match &ts.param {
                    swc_ecma_ast::TsParamPropParam::Ident(b) => Pat::Ident(b.clone()),
                    swc_ecma_ast::TsParamPropParam::Assign(a) => Pat::Assign(a.clone()),
                },
            })
            .collect();
        let sig = FnSig {
            params,
            return_type: None,
            ..FnSig::default()
        };
        let body = match &c.body {
            Some(block) => FnBodyOwned::Block(block.stmts.clone()),
            None => FnBodyOwned::Block(Vec::new()),
        };
        self.push(symbol, (line, col), false, true, sig, body);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::Lang;

    #[test]
    fn memo_forwardref_take_outer_name() {
        let names: Vec<_> = parse_and_collect(
            "const C = memo(function () { return null; }); \
             const D = forwardRef((props, ref) => <input ref={ref}/>);",
            "t.tsx",
            Lang::Tsx,
        )
        .unwrap()
        .into_iter()
        .map(|u| u.symbol)
        .collect();
        assert!(names.contains(&"C".to_string()), "got {names:?}");
        assert!(names.contains(&"D".to_string()), "got {names:?}");
    }

    /// `foo.memo(fn)` — arbitrary receiver, NOT `React` — must NOT hand the outer
    /// binding name `C` to the inner function. The inner function falls back to its
    /// positional `<fn@…>` symbol.
    #[test]
    fn non_react_member_memo_does_not_rename() {
        let units = parse_and_collect(
            "const C = foo.memo(function () { return <i/>; });",
            "t.tsx",
            Lang::Tsx,
        )
        .unwrap();
        let names: Vec<_> = units.iter().map(|u| u.symbol.as_str()).collect();
        // The inner function must NOT be named "C".
        assert!(
            !names.contains(&"C"),
            "inner fn wrongly took outer binding name; got {names:?}"
        );
        // It should fall back to a positional symbol.
        assert!(
            names.iter().any(|s| s.starts_with("<fn@")),
            "expected a positional <fn@…> symbol; got {names:?}"
        );
    }

    /// `React.memo(fn)` — qualified React namespace — MUST hand the outer binding
    /// name `C` to the inner function (confirms the member form still works for the
    /// real React namespace).
    #[test]
    fn react_qualified_memo_takes_outer_name() {
        let names: Vec<_> = parse_and_collect(
            "const C = React.memo(function () { return <i/>; });",
            "t.tsx",
            Lang::Tsx,
        )
        .unwrap()
        .into_iter()
        .map(|u| u.symbol)
        .collect();
        assert!(
            names.contains(&"C".to_string()),
            "React.memo inner fn should take outer name; got {names:?}"
        );
    }
}
