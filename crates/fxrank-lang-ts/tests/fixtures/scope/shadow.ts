import * as NS from 'nsmod';
import dflt from 'dmod';
import { named } from 'nmod';
const CACHE = new Map();
declare const xs: any[]; declare const c: boolean;
function b1_param_shadows_ns(NS: any[]) { NS.push(1); }
function b2_local_shadows_ns() { const NS: any[] = []; NS.push(1); }
function b3_param_shadows_module(CACHE: Map<any, any>) { CACHE.set(1, 1); }
function b4_block_local_shadows_module() { { const CACHE = new Map(); CACHE.set(1, 1); } }
function b6_var_after_write() { CACHE = new Map(); var CACHE: any; }
function b6b_var_after_method() { CACHE.set(1, 1); var CACHE = new Map(); }
function b7_block_leak_module() { { const CACHE = new Map(); CACHE.set(1, 1); } CACHE.set(2, 2); }
function b7b_block_leak_ns() { { const NS: any[] = []; NS.push(1); } NS.push(2); }
function b7c_for_of_leak() { for (const CACHE of xs) { CACHE.push(1); } CACHE.set(2, 2); }
function b7d_block_leak_param(out: any[]) { { const out: any[] = []; out.push(1); } out.push(2); }
function b7e_if_leak() { if (c) { let dflt: any[] = []; dflt.push(1); } else { dflt.set(1, 1); } }
function b7f_named_leak() { { const named: any[] = []; } named.push(1); }
function b9_tdz_let_after() { CACHE.set(1, 1); let CACHE = new Map(); }
function b10_catch_shadows_module() { try { } catch (CACHE: any) { CACHE.push(1); } }
function b11_fn_decl_shadows_module() { function CACHE() {} (CACHE as any).n = 1; }
function b12_closure_param_shadows_module() { xs.forEach((CACHE) => { CACHE.push(1); }); }
