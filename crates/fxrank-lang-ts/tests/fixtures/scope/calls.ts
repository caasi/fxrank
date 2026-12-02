import { readFileSync } from 'node:fs';
import * as fs from 'node:fs';
function k1_param_shadows_named_fs_import(readFileSync: (p: string) => string) { return readFileSync('x'); }
function k2_param_shadows_ns_fs_import(fs: any) { return fs.writeFileSync('x', 'y'); }
function k3_block_leak_call() { { const readFileSync = (p: string) => p; readFileSync('a'); } return readFileSync('b'); }
function k4_local_fetch_shadow() { const fetch = (u: string) => u; return fetch('x'); }
