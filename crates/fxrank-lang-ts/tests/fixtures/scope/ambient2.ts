function d3_document_write() { document.title = 'x'; }
function d4_process_env_write() { process.env.X = '1'; }
function d8_unknown_free_name() { someUndeclaredThing.x = 1; }
function d9_navigator() { navigator.clipboard.writeText('x'); (navigator as any).foo = 1; }
