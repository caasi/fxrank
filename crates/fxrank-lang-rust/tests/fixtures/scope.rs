// Spec 031 (#78): one function for each row of the acceptance test.
// The code must parse; it does not have to compile.
// Prefixes: c_ = compat (must not change), k_ = known limit, d1_..d5_ = deltas.
//
// rustc rejects a binding with the name of a static in scope (E0530), so the
// rows that hide CACHE or FILE_HITS cannot occur in code that compiles. They
// pin the mechanism, which does not look at the kind of the outer name. The
// d2_import_* rows give the same shape with a `use` name, which compiles.

use other::headers;
static CACHE: Registry = Registry::new();
static FILE_HITS: AtomicUsize = AtomicUsize::new(0);

// ── compat ──────────────────────────────────────────────────────────────────

fn c_for(xs: Vec<Vec<i32>>) { for mut x in xs { x.push(1); } }
fn c_if_let(o: Option<Vec<i32>>) { if let Some(mut x) = o { x.push(1); } }
fn c_while_let(it: Iter) { while let Some(mut x) = it.next() { x.push(1); } }
fn c_match(r: Result<Vec<i32>, ()>) { match r { Ok(mut x) => x.push(1), Err(_) => {} } }
fn c_let_else(o: Option<Vec<i32>>) { let Some(mut x) = o else { return }; x.push(1); }

fn c_closure_params() {
    let c_by_value = |mut x: Vec<i32>| x.push(1);
    let c_mut_ref = |b: &mut Vec<i32>| b.push(1);
    let c_shared = |c: &Cell<i32>| c.set(1);
    let c_untyped = |v| v.push(1);
}

fn c_letchain(x: Option<Vec<i32>>, y: Option<Vec<i32>>) {
    if let Some(mut a) = x && let Some(mut b) = y { a.push(1); b.push(2); }
}

fn c_static_then_local() {
    CACHE.insert(1);
    let mut CACHE = Registry::new();
    CACHE.insert(2);
}

fn c_closure_param_static() {
    let c_param_static = |mut CACHE: Registry| { CACHE.insert(1); };
    CACHE.insert(2);
}

fn c_nested_fn_outer() {
    let mut CACHE = Registry::new();
    fn c_nested_mut_param(v: &mut Vec<i32>) { v.push(1); }
    fn c_nested_sees_static() { CACHE.insert(1); }
    CACHE.insert(2);
}

fn c_capture() {
    let mut v = vec![];
    let c_capturing = || v.push(1);
}

fn c_refcell_local() {
    let x = RefCell::new(1);
    x.borrow_mut();
}

fn c_rebind(v: Vec<i32>) {
    let mut x = v;
    x.push(1);
    let x = freeze(x);
    x.push(2);
}

fn c_ref_rebind(buf: &mut Vec<i32>) {
    let buf = buf.clone();
    buf.push(1);
}

// ── known limits ────────────────────────────────────────────────────────────

fn k_capture_static() {
    let mut CACHE = Registry::new();
    let k_capture_static_closure = || CACHE.insert(1); // global: known FP, #84
}

fn k_capture_shared(cell: &RefCell<i32>) {
    let k_capture_shared_closure = || cell.replace(1); // none: known FN, #84
}

fn k_write_through(v: &mut Vec<Vec<i32>>) {
    for x in v.iter_mut() { x.push(1); } // none: known FN, later issue
    let w = &mut *v;
    w.push(vec![]);
}

fn k_block_use_const() {
    use other::EXT;
    EXT.insert(1); // captured: non-goal
    const N: Vec<i32> = Vec::new();
    N.push(1);
}

// ── delta 1: shadowing ──────────────────────────────────────────────────────

fn d1_local_hides_param(buf: &mut Vec<i32>) {
    { let mut buf = Vec::new(); buf.push(1); }
    buf.push(2);
}

fn d1_local_hides_shared(r: &S) {
    let r = other();
    r.borrow_mut();
}

fn d1_local_hides_static() {
    let FILE_HITS = other();
    FILE_HITS.store(1, Ordering::Relaxed);
}

// ── delta 2: end of scope ───────────────────────────────────────────────────

fn d2_block() {
    { let mut CACHE = Registry::new(); CACHE.insert(1); }
    CACHE.insert(2);
}

fn d2_block_not_mut() {
    { let CACHE = 1; }
    CACHE.insert(2);
}

fn d2_arm(r: Result<Registry, ()>) {
    match r { Ok(mut CACHE) => { CACHE.insert(1); } Err(_) => { CACHE.insert(2); } }
    CACHE.insert(3);
}

fn d2_for(xs: Vec<Registry>) {
    for mut CACHE in xs { CACHE.insert(1); }
    CACHE.insert(2);
}

fn d2_while_let(it: Iter) {
    while let Some(mut CACHE) = it.next() { CACHE.insert(1); }
    CACHE.insert(2);
}

fn d2_if_let_else(o: Option<Registry>) {
    if let Some(mut CACHE) = o { CACHE.insert(1); } else { CACHE.insert(3); }
    CACHE.insert(2);
}

fn d2_let_else(o: Option<Registry>) {
    let Some(mut CACHE) = o else { CACHE.insert(3); return };
    CACHE.insert(1);
}

fn d2_letchain(x: Option<Registry>, y: bool) {
    if y && let Some(mut CACHE) = x { CACHE.insert(1); }
    CACHE.insert(2);
}

fn d2_let_init() {
    let mut CACHE = { CACHE.insert(1); Registry::new() };
    CACHE.insert(2);
}

fn d2_import_block() {
    { let mut headers = Vec::new(); headers.push(1); }
    headers.push(2);
}

fn d2_arm_capture(xs: Vec<u32>) {
    let mut group = None;
    let d2_arm_capture_closure = |x| match group {
        Some(group) if group == x => {}
        _ => { group = Some(x); }
    };
}

// ── delta 3: block-level static ─────────────────────────────────────────────

fn d3_block_static() {
    static HITS: AtomicUsize = AtomicUsize::new(0);
    HITS.store(1, Ordering::Relaxed);
}

fn d3_block_static_mut() {
    static mut BUF: Vec<i32> = Vec::new();
    unsafe { BUF.push(1); }
}

fn d3_static_after_use() {
    LATE.store(1, Ordering::Relaxed);
    static LATE: AtomicUsize = AtomicUsize::new(0);
}

fn d3_nested_unit_outer() {
    static OUTER_HITS: AtomicUsize = AtomicUsize::new(0);
    fn d3_nested_helper() { OUTER_HITS.store(1, Ordering::Relaxed); }
    let d3_nested_closure = || OUTER_HITS.store(2, Ordering::Relaxed);
}

// ── delta 4: inline mod static ──────────────────────────────────────────────

mod d4 {
    static MOD_HITS: AtomicUsize = AtomicUsize::new(0);
    static mut MOD_BUF: Vec<i32> = Vec::new();
    fn d4_mod_static() {
        MOD_HITS.store(1, Ordering::Relaxed);
        unsafe { MOD_BUF.push(1); }
    }
}

// A child `mod` does not see the items of its parent `mod` or of the block that
// holds it (rustc: E0425), so `HITS` and `BLOCK_HITS` are not those statics.
mod d4_parent {
    static HITS: AtomicUsize = AtomicUsize::new(0);
    mod child {
        struct HITS;
        fn d4_child_mod() { HITS.store(1); }
    }
}
fn d4_block_with_mod() {
    static BLOCK_HITS: AtomicUsize = AtomicUsize::new(0);
    mod in_block {
        fn d4_mod_in_block() { BLOCK_HITS.store(1, Ordering::Relaxed); }
    }
}

// ── delta 5: by-value mut param ─────────────────────────────────────────────

fn d5_value_param(mut v: Vec<i32>) { v.push(1); }
fn d5_value_param_op(mut n: usize) { n += 1; }
fn d5_value_param_not_mut(v: Vec<i32>) { v.push(1); }
struct S5;
impl S5 {
    fn d5_mut_self(mut self) { self.x = 1; }
}
fn d5_nested_outer() {
    fn d5_nested_value_param(mut x: Vec<i32>) { x.push(1); }
}
