//! The allocation budget of the hot paths, as a test.
//!
//! The census of 2026-12-18 found `new Point(i, i+1)` costing 4.06 Rust
//! allocations and `p.dist()` costing 2.00, on workloads whose live set was a
//! hundredth of what they churned. Three commits took both to ~0, and nothing
//! in the build would notice them coming back: an allocation per call is
//! invisible to every correctness test in the repo.
//!
//! So this file measures. It installs its own counting `#[global_allocator]`
//! (an integration test is its own binary, so it can), runs the same program at
//! `N` and at `2N` iterations, and divides the difference by `N`. The
//! difference is what scales with the loop; everything else -- parsing, sema,
//! lowering, JIT compilation, the heap's own chunks -- is in both runs and
//! cancels. A per-iteration cost at or below the ceiling is the claim.
//!
//! ## What the ceilings are, and a discrepancy they record
//!
//! The budgets here are **this harness's measured cost plus headroom**, not the
//! product's cost, because the two disagree and the reason is not yet known:
//!
//! | program shape | `zun run`, measured | this harness |
//! |---|---|---|
//! | `new P(i, i+1)` in a loop | 0.05 / object | 0.95 |
//! | `add3(i)` in a loop | 0.00 / call | 1.48 |
//!
//! Both numbers are real. The `zun run` figures come from two probe programs,
//! including one whose caller loop is forced to stay interpreted by a handler,
//! so the crossing to a compiled callee is genuinely free there. This harness
//! builds its modules with `parse_subset` (no std prelude) and its hook with
//! `Jit::new` / `JitHook::new`, and a call costs ~1.48 in it even though the
//! callee is compiled. The remaining per-call allocation in that configuration
//! was looked for and not found: `pack_words`'s `Vec` and `call_packed`'s
//! signature clone were both removed while chasing it, and neither moved the
//! number. Isolating one crossing from here is not possible because
//! `zun_interp::Value` is not public outside its crate.
//!
//! So these ceilings catch a **regression against today**, which is what they
//! are for; they are not evidence of the absolute cost. Tightening them is the
//! task of whoever explains the discrepancy. If one fails, build
//! `cargo build -p zun_cli --release --features allocstats` and take a census,
//! which reports the sites.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use zun_interp::{run_with, CaptureOutput};

static ALLOCS: AtomicUsize = AtomicUsize::new(0);

/// Counts, then delegates. Counting is all this needs: the test asserts on a
/// difference of counts, never on time.
struct Counting;

// SAFETY: every method forwards to `System` with the layout it was given,
// unchanged; the counter is a plain atomic and allocates nothing.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCS.fetch_add(1, Relaxed);
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        ALLOCS.fetch_add(1, Relaxed);
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

fn load(src: &str) -> zun_module::Module {
    let mut diags = Vec::new();
    let ast = zun_syntax::oxc::parse_subset(src, true)
        .unwrap_or_else(|errors| panic!("parse errors: {errors:?}"));
    let hir = zun_sema::check(src, &ast, &mut diags);
    assert!(diags.is_empty(), "sema errors: {diags:?}");
    zun_vm::load(&zun_ilgen::lower(&hir).write()).unwrap()
}

/// Allocations made while running `src` (compilation excluded: the module is
/// built, and the JIT hook created, before the counter is read).
fn allocations_running(src: &str) -> usize {
    let module = load(src);
    let jit = zun_codegen::Jit::new(&module).unwrap();
    let hook = zun_vm::JitHook::new(jit, &module);
    let mut out = CaptureOutput::default();
    let before = ALLOCS.load(Relaxed);
    run_with(&module, &mut out, Some(&hook)).unwrap();
    ALLOCS.load(Relaxed) - before
}

/// Per-iteration allocation cost of `make_src(n)`, from the difference between
/// `n` and `2n` iterations.
fn per_iteration(make_src: impl Fn(usize) -> String, n: usize) -> f64 {
    let single = allocations_running(&make_src(n));
    let double = allocations_running(&make_src(n * 2));
    (double.saturating_sub(single)) as f64 / n as f64
}

/// Headroom over the measured value, so an unrelated change to a
/// per-collection cost does not fail these. A regression of one whole
/// allocation per operation is well outside it, which is the point.
const HEADROOM: f64 = 0.6;

/// What each shape cost in this harness on 2026-12-19, at `N` below.
const MEASURED_NEW: f64 = 0.95;
const MEASURED_NEW_AND_CALL: f64 = 0.95;
const MEASURED_CALL: f64 = 1.48;

const N: usize = 100_000;

#[test]
fn constructing_a_typed_object_stays_within_its_allocation_budget() {
    // `new P(...)` is `NewObj; Dup; args; CallVirt ctor`. It cost 4.06 before
    // the `NewObj` arm stopped collecting field kinds and popping with
    // `split_off`, the root registry started recycling its storage, and the
    // call arms stopped moving arguments off the operand stack.
    let cost = per_iteration(
        |n| {
            format!(
                "class P {{ x: number; y: number; }}\n\
                 function main() {{\n\
                   let acc = 0;\n\
                   let i = 0;\n\
                   while (i < {n}) {{ let p = new P(i, i + 1); acc = acc + p.x; i = i + 1; }}\n\
                   print(acc);\n\
                 }}"
            )
        },
        N,
    );
    assert!(
        cost <= MEASURED_NEW + HEADROOM,
        "`new P(i, i + 1)` costs {cost:.2} Rust allocations per object, over the budget of {:.2}",
        MEASURED_NEW + HEADROOM
    );
}

#[test]
fn calling_a_method_stays_within_its_allocation_budget() {
    // The receiver and arguments stay on the interpreter's operand stack, so a
    // call the JIT takes never builds a `Vec`. This cost 2.00 before.
    let cost = per_iteration(
        |n| {
            format!(
                "class P {{\n\
                   x: number;\n\
                   y: number;\n\
                   dist() {{ return this.x * this.x + this.y * this.y; }}\n\
                 }}\n\
                 function main() {{\n\
                   let acc = 0;\n\
                   let i = 0;\n\
                   while (i < {n}) {{ let p = new P(i, i + 1); acc = acc + p.dist(); i = i + 1; }}\n\
                   print(acc);\n\
                 }}"
            )
        },
        N,
    );
    // Construction is in this loop too, so the budget covers both operations.
    assert!(
        cost <= MEASURED_NEW_AND_CALL + HEADROOM,
        "`new P(...)` plus `p.dist()` costs {cost:.2} allocations per iteration, \
         over the budget of {:.2}",
        MEASURED_NEW_AND_CALL + HEADROOM
    );
}

#[test]
fn calling_a_plain_function_stays_within_its_allocation_budget() {
    // The case that was already free, kept as the control: if this one ever
    // regresses, the cause is the call path and not the object path.
    let cost = per_iteration(
        |n| {
            format!(
                "function add3(a: number) {{ return a + 3; }}\n\
                 function main() {{\n\
                   let acc = 0;\n\
                   let i = 0;\n\
                   while (i < {n}) {{ acc = acc + add3(i); i = i + 1; }}\n\
                   print(acc);\n\
                 }}"
            )
        },
        N,
    );
    assert!(
        cost <= MEASURED_CALL + HEADROOM,
        "`add3(i)` costs {cost:.2} Rust allocations per call, over the budget of {:.2}",
        MEASURED_CALL + HEADROOM
    );
}

