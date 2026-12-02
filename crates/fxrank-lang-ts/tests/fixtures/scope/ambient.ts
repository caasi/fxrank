declare const document: any; declare const process: any;
function d1_storage() { localStorage.clear(); sessionStorage.removeItem('k'); indexedDB.deleteDatabase('d'); }
function d1b_storage_qualified() { window.localStorage.clear(); globalThis.sessionStorage.clear(); }
function d2_window_write() { (window as any).x = 1; (globalThis as any).arr.push(1); }
function d3_document_write() { document.title = 'x'; }
function d4_process_env_write() { process.env.X = '1'; }
function d5_local_storage_shadow() { const localStorage = new Map(); localStorage.clear(); }
function d6_block_storage_leak() { { const sessionStorage = new Map(); sessionStorage.clear(); } sessionStorage.clear(); }
function d7_param_storage(localStorage: Map<any, any>) { localStorage.clear(); }
function d8_unknown_free_name() { (someUndeclaredThing as any).x = 1; }
declare const someUndeclaredThing: any;
