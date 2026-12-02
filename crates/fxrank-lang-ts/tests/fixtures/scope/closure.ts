import * as NS from 'nsmod';
import { named } from 'nmod';
const CACHE = new Map();
declare const xs: any[];
function c1_outer_local_named_like_module() { const CACHE: any[] = []; return () => { CACHE.push(1); }; }
function c2_outer_param_named_like_module(CACHE: any[]) { return () => { CACHE.push(1); }; }
function c3_outer_local_named_like_ns() { const NS: any[] = []; return () => { NS.push(1); }; }
function c4_outer_param_named_like_import(named: any[]) { return () => { named.push(1); }; }
function c5_outer_local_named_like_storage() { const localStorage: any[] = []; return () => { localStorage.push(1); }; }
function c6_nested_fn_captures(out: any[]) { function inner() { out.push(1); } inner(); }
function c7_g() { const CACHE = require('x'); return CACHE; }
function c7_f() { CACHE.set(1, 1); }
function c8_outer() { let n = 0; return () => { n++; }; }
