import * as NS from 'nsmod';
import dflt from 'dmod';
import { named, orig as renamed } from 'nmod';
import eq = require('eqmod');
const req = require('rmod');
const { destr } = require('dsmod');
export const exported: any[] = [];
export class ExpCls {}
export function expFn() {}
class Cls {}
function modFn() {}
let modLet = 0;
var modVar: any[] = [];
enum En { A }
namespace Nsp { export let v = 1; }
declare const c: boolean;
if (c) { var blockVar: any[] = []; }
function i1() { NS.push(1); }
function i2() { dflt.set(1, 1); }
function i3() { named.push(1); renamed.push(1); }
function i4() { eq.push(1); }
function i5() { req.set(1, 1); }
function i6() { destr.push(1); }
function i7() { exported.push(1); (ExpCls as any).n = 1; (expFn as any).n = 1; }
function i8() { (Cls as any).n = 1; (modFn as any).n = 1; modLet++; modVar.push(1); }
function i9() { (En as any).B = 2; (Nsp as any).v = 2; }
function i10() { blockVar.push(1); }
function i11_local_require() { const fs = require('fs'); fs.patched = 1; }
async function i12_dynamic() { const m: any = await import('x'); m.patched = 1; }
modLet = 5;
modVar.push(2);
exported.push(3);
