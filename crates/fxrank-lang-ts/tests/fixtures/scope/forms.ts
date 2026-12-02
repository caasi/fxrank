declare const xs: any[]; declare const o: any; declare const c: boolean;
function a1_let_const() { const ys: any[] = []; ys.push(1); let n = 0; n++; }
function a2_var_before_decl() { n = 1; var n: number; }
function a2b_var_in_block_used_after() { if (c) { var ys: any[] = []; } ys.push(1); }
function a3_fn_decl_in_body() { function h() {} h.count = 1; }
function a3b_fn_decl_used_before() { h.count = 1; function h() {} }
function a4_param(p: any[]) { p.push(1); }
function a4b_destructured({ q }: any, [r]: any[], s: any[] = [], ...rest: any[]) { q.push(1); r.push(1); s.push(1); rest.push(1); }
function a5_catch() { try { } catch (e: any) { e.seen = true; } }
function a5b_catch_destructured() { try { } catch ({ err }: any) { err.seen = true; } }
function a6_for_of() { for (const x of xs) { x.seen = 1; } }
function a6b_for_in() { for (const k in o) { k.length; } for (let i = 0; i < 3; i++) { } }
function a6c_for_of_let_write() { for (let x of xs) { x = 1; } }
function a6d_for_of_bare_target(y: any) { for (y of xs) { } }
function a7_class_in_body() { class K {} (K as any).count = 1; }
function a8_closure_param() { xs.forEach((x) => { x.seen = 1; }); }
function a8b_closure_captures_local() { const acc: any[] = []; xs.forEach((x) => { acc.push(x); }); }
function a8c_closure_captures_param(out: any[]) { xs.forEach((x) => { out.push(x); }); }
function a8d_fn_expr_name() { const g = function self() { (self as any).n = 1; }; g(); }
class A9 { m() { xs.forEach(() => { this.n = 1; }); } n = 0; }
