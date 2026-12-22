//! End-to-end equivalence for live loop OSR (module-JIT slice 4): a hot
//! numeric loop must produce identical output whether it runs purely in the
//! interpreter or is transferred to native code mid-loop.

use zun_interp::{run_with, CaptureOutput};

fn load(src: &str) -> zun_module::Module {
    let mut diags = Vec::new();
    let ast = zun_syntax::oxc::parse_subset(src, true)
        .unwrap_or_else(|errors| panic!("parse errors: {errors:?}"));
    let hir = zun_sema::check(src, &ast, &mut diags);
    assert!(diags.is_empty(), "sema errors: {diags:?}");
    let module = zun_ilgen::lower(&hir);
    zun_vm::load(&module.write()).unwrap()
}

/// Returns (plain output, hooked output, osr transfers).
fn run_both(src: &str, threshold: u32) -> (Vec<String>, Vec<String>, u64) {
    let module = load(src);
    let mut plain = CaptureOutput::default();
    run_with(&module, &mut plain, None).unwrap();

    let jit = zun_codegen::Jit::new(&module).unwrap();
    let hook = zun_vm::JitHook::with_threshold(jit, &module, threshold);
    let mut hooked = CaptureOutput::default();
    run_with(&module, &mut hooked, Some(&hook)).unwrap();
    (plain.lines, hooked.lines, hook.osr_transfers())
}

#[test]
fn top_level_hot_loop_transfers_and_matches() {
    let src = "function main() { let sum = 0; let i = 0; while (i < 1000) { sum = sum + i; i = i + 1; } print(sum); }";
    let (plain, hooked, transfers) = run_both(src, 2);
    assert_eq!(plain, ["499500"]);
    assert_eq!(plain, hooked);
    assert!(transfers > 0, "loop OSR must have fired");
}

#[test]
fn function_hot_loop_transfers_and_matches() {
    let src = "function run(n: number): number { let sum = 0; let i = 0; while (i < n) { sum = sum + i * 2; i = i + 1; } print(sum); return sum; }\n\
               function main() { print(run(500)); }";
    let (plain, hooked, transfers) = run_both(src, 2);
    assert_eq!(plain, hooked);
    assert!(transfers > 0, "loop OSR must have fired");
}

#[test]
fn loop_that_is_already_done_on_entry_matches() {
    let src = "function main() { let i = 0; let k = 0; while (i < 3) { i = i + 1; } while (k < 0) { k = k + 1; } print(i); print(k); }";
    let (plain, hooked, _) = run_both(src, 1);
    assert_eq!(plain, hooked);
}

#[test]
fn oxc_module_top_level_for_loop_matches() {
    let src = "let sum = 0; for (let i = 0; i < 2000; i++) { sum += i; } console.log(sum);";
    let module = zun_compiler::compile_with_oxc(src, true).expect("compiles");
    let module = zun_vm::load(&module.write()).unwrap();
    let mut plain = CaptureOutput::default();
    run_with(&module, &mut plain, None).unwrap();

    let jit = zun_codegen::Jit::new(&module).unwrap();
    let hook = zun_vm::JitHook::with_threshold(jit, &module, 2);
    let mut hooked = CaptureOutput::default();
    run_with(&module, &mut hooked, Some(&hook)).unwrap();
    assert_eq!(plain.lines, hooked.lines);
    assert_eq!(plain.lines, ["1999000"]);
    assert!(hook.osr_transfers() > 0, "loop OSR must have fired");
}

// ---- Object / array input locals -------------------------------------------
//
// Object/array LOCALS are OSR-eligible, but a loop that ALLOCATES every
// iteration (`new P()` / array literal in the body) is deliberately kept
// interpreted: the native nursery fills and evacuates as often as the
// interpreter would, so the transfer regresses rather than helps. These tests
// cover the useful case — an object/array created BEFORE the loop and read
// inside it — where the input local is rooted across the native loop.

const P: &str = "class P { x: number = 0; y: number = 0; dist(): number { return this.x * this.x + this.y * this.y; } }\n";

#[test]
fn input_object_local_read_in_loop_matches() {
    // `p` is created before the loop and only read inside it (no allocation in
    // the body), so the loop OSRs with an Object input local.
    let src = format!(
        "{P}function main() {{ const p = new P(); p.x = 3; p.y = 4; let acc = 0; let i = 0; while (i < 100000) {{ acc = acc + p.dist(); i = i + 1; }} print(acc); print(p.dist()); }}"
    );
    let (plain, hooked, transfers) = run_both(&src, 2);
    assert_eq!(plain, hooked);
    assert!(transfers > 0, "object-input loop OSR must have fired");
}

#[test]
fn allocating_loop_transfers_and_matches() {
    // A loop that allocates each iteration used to be refused by OSR, because
    // in November 2026 the transfer measured ~2x *slower*: the native nursery
    // filled as fast as the interpreter's and the evacuating native collection
    // cost more than the native loop saved.
    //
    // Re-measured 2026-12-19, after the bump nursery and after `NewObj` and the
    // call arms stopped allocating Rust-side, interleaved in both orders:
    // `bench/methods` 1,990 ms gated against 181 ms transferred (-91%), and the
    // two workloads the gate was written for do not pay for it --
    // `bench/gcchurn` -1.4% over six alternating pairs and `bench/alloc_obj`
    // inside its noise. So the refusal is gone, and this test is its inverse.
    let src = format!(
        "{P}function main() {{ let acc = 0; let i = 0; while (i < 2000) {{ const p = new P(); p.x = i; acc = acc + p.x; i = i + 1; }} print(acc); }}"
    );
    let (plain, hooked, transfers) = run_both(&src, 2);
    assert_eq!(plain, hooked);
    assert!(transfers > 0, "an allocating loop must now transfer");
}

#[test]
fn input_array_local_survives_loop_and_is_read_after() {
    let src = "function main() { let acc = 0; let i = 0; const a: number[] = [1, 2, 3]; while (i < 50000) { acc = acc + a.length; i = i + 1; } print(acc); print(a[0]); print(a[2]); }";
    let (plain, hooked, transfers) = run_both(src, 2);
    assert_eq!(plain, hooked);
    assert!(transfers > 0, "array-local loop OSR must have fired");
}

// The shape of a rest-parameter helper (`for (...) passed.push(args[i])` over
// `any[]` locals): the loop region returns a resume PC, which says nothing
// about the element kind of the arrays it touches, so heterogeneous `any`
// elements must come through the native loop unchanged.
#[test]
fn any_array_copy_loop_keeps_heterogeneous_elements() {
    let src = "function spread(args: any[]): any[] { const passed: any[] = []; const count = args.length; for (let i = 0; i < count; i++) passed.push(args[i]); return passed; }
               function main() { const out = spread([\"a\", \"b\", 5, true, \"lit\"]); let i = 0; while (i < out.length) { print(String(out[i])); i = i + 1; } }";
    let (plain, hooked, _) = run_both(src, 2);
    assert_eq!(plain, ["a", "b", "5", "true", "lit"]);
    assert_eq!(plain, hooked);
}

/// A compiled callee must see its arguments **rewritten in place and exactly
/// once** when a collection moves them. The interpreted caller keeps them on
/// its own operand stack now, so the caller link covers `stack[..base]` and the
/// argument slice covers the rest; the two must stay disjoint, because a
/// relocation pass de-duplicates per link and overlapping links would relocate
/// the same address twice. Allocating inside the callee is what forces the
/// move, and reading both objects after it is what proves the rewrite.
#[test]
fn a_moving_collection_rewrites_a_compiled_callee_arguments_once() {
    let src = "class P { v: number; }\n\
               function sum2(a: P, b: P) {\n\
                 let filler = 0;\n\
                 let i = 0;\n\
                 while (i < 400) { let junk = new P(i); filler = filler + junk.v; i = i + 1; }\n\
                 return a.v + b.v + filler - filler;\n\
               }\n\
               function main() {\n\
                 let total = 0;\n\
                 let k = 0;\n\
                 while (k < 60) {\n\
                   let x = new P(k);\n\
                   let y = new P(k + 1);\n\
                   total = total + sum2(x, y);\n\
                   k = k + 1;\n\
                 }\n\
                 print(total);\n\
               }";
    let (plain, hooked, _) = run_both(src, 2);
    assert_eq!(plain, hooked, "Tier 0 and the hooked run must agree");
    assert_eq!(plain, ["3600"]);
}

/// A compiled callee that throws must land in the interpreted caller's handler
/// with the operand stack at the depth the handler recorded. The arguments are
/// popped by `stack.truncate(base)` immediately after the native attempt
/// returns and before any routing; doing it later left the handler resuming on
/// a stack that still carried them, and the *next* call read a stale slot.
#[test]
fn a_throw_out_of_a_compiled_callee_leaves_the_caller_stack_at_handler_depth() {
    let src = "function risky(n: number) { if (n > 0) { throw n; } return 100; }\n\
               function main() {\n\
                 let caught = 0;\n\
                 let i = 0;\n\
                 while (i < 20) {\n\
                   try { caught = caught + risky(i); } catch (e) { caught = caught + 1; }\n\
                   i = i + 1;\n\
                 }\n\
                 print(caught);\n\
               }";
    let (plain, hooked, _) = run_both(src, 2);
    assert_eq!(plain, hooked);
    // i = 0 returns 100; i = 1..19 throw and add 1 each.
    assert_eq!(plain, ["119"]);
}

/// The native attempt must happen **at most once per call**. A decline is not
/// free: it advances the method's tiering counter, so attempting twice would
/// compile the callee a call earlier than the threshold says. The callee here
/// is called exactly as many times as the threshold, which must be enough and
/// not one more than enough.
#[test]
fn a_declined_native_attempt_advances_the_tiering_counter_once() {
    let src = "function once(n: number) { return n + 1; }\n\
               function main() { let s = 0; let i = 0; while (i < 3) { s = s + once(i); i = i + 1; } print(s); }";
    let module = load(src);
    let once_rid = (1..=module.tables.method_defs.len() as u32)
        .find(|&rid| {
            module
                .strings
                .get(module.tables.method_defs[rid as usize - 1].name)
                == "once"
        })
        .expect("the `once` method exists");

    // Threshold 3 and exactly 3 calls: the method leaves Tier 0 on the third.
    let jit = zun_codegen::Jit::new(&module).unwrap();
    let hook = zun_vm::JitHook::with_threshold(jit, &module, 3);
    let mut out = CaptureOutput::default();
    run_with(&module, &mut out, Some(&hook)).unwrap();
    assert_eq!(out.lines, ["6"]);
    assert!(
        hook.jit_is_defined(once_rid),
        "three calls at threshold 3 must compile the callee"
    );

    // Threshold 4 and the same 3 calls: one short, so it must NOT compile. If
    // the arm attempted the hook twice per call, six attempts would pass 4 and
    // this would compile.
    let jit = zun_codegen::Jit::new(&module).unwrap();
    let hook = zun_vm::JitHook::with_threshold(jit, &module, 4);
    let mut out = CaptureOutput::default();
    run_with(&module, &mut out, Some(&hook)).unwrap();
    assert_eq!(out.lines, ["6"]);
    assert!(
        !hook.jit_is_defined(once_rid),
        "three calls at threshold 4 must leave the callee interpreted; \
         compiling it means the call arm attempted the hook more than once"
    );
}

/// A loop that ends by `return` must not be demoted as a ping-pong.
///
/// A `ret` inside an OSR region leaves through the deopt machinery, because
/// the entry was reached mid-method and Tier 0 owns the method's return. The
/// ping-pong policy counts a deopt as wasted work and demotes after eight, so
/// without `OsrDeoptSite::leaves_loop` a function that returns from its loop
/// was demoted on its eighth call and ran interpreted for the rest of the
/// program. Measured on a 2,500,000-iteration loop: 37 ms per call for calls
/// 0-7, then 810 ms. This pins the counting, not the time: a demoted loop is
/// reported, and reporting none is the claim.
#[test]
fn a_loop_that_returns_is_not_demoted_as_a_ping_pong() {
    // `trail` keeps the method itself off Tier 1 (a dynamic member access it
    // cannot lower), so the loop can only reach native code through OSR --
    // which is the path that registers the `ret` deopt site.
    let src = "function find(n: number, stop: number): number { \
                 const trail: any = { seen: 0 }; \
                 let s: number = 0; \
                 let i: number = 0; \
                 while (i < n) { \
                   if (i == stop) { return s; } \
                   s = s + i; i = i + 1; \
                 } \
                 print(trail.seen); \
                 return s; } \
               function main() { \
                 let total: number = 0; let r: number = 0; \
                 while (r < 12) { total = total + find(400, 300); r = r + 1; } \
                 print(total); }";
    let module = load(src);
    let jit = zun_codegen::Jit::new(&module).unwrap();
    let hook = zun_vm::JitHook::with_threshold(jit, &module, 2);
    let mut hooked = CaptureOutput::default();
    run_with(&module, &mut hooked, Some(&hook)).unwrap();

    let mut plain = CaptureOutput::default();
    run_with(&module, &mut plain, None).unwrap();
    assert_eq!(plain.lines, hooked.lines, "the answer must not change");

    let demoted: Vec<_> = hook
        .osr_loop_report()
        .into_iter()
        .filter(|report| report.demoted)
        .collect();
    assert!(
        demoted.is_empty(),
        "a loop whose exit is a `return` was demoted as a ping-pong: {demoted:?}"
    );
}


/// The same operation outside a protected region stays compilable: the gate is
/// about a handler that would stop catching, not about the operation.
#[test]
fn an_array_length_loop_outside_a_try_still_compiles() {
    let src = "function main() { let n = 0; let i = 0;\n\
               while (i < 1000) { const a = new Array(2); n = n + a.length; i = i + 1; }\n\
               print(n); }";
    let (plain, hooked, transfers) = run_both(src, 2);
    assert_eq!(plain, ["2000"]);
    assert_eq!(plain, hooked);
    assert!(transfers > 0, "the region must still be compiled");
}
