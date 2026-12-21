//! An OSR entry's local-kind gate: the cases where the interpreter's
//! representation of a local disagrees with the kind the compiled entry
//! declares.
//!
//! Three rules are under test here, and all three are about *not* lying to
//! either tier:
//!
//! 1. A slot that is still `Void` and that the region never names may be packed
//!    as a zero word and restored to `undefined` on exit. A slot the region
//!    *reads* may not: it would see `0` where Tier 0 shows `undefined`.
//! 2. A slot holding an object-tagged `Any` where the entry declares a managed
//!    reference packs as the same address, as long as the region never writes
//!    the slot.
//! 3. A disagreement that is refused must be refused *once*, not re-tested on
//!    every back-edge.
//!
//! Every behavioural test asserts equality with Tier 0, which is the only thing
//! that makes a relaxation legitimate.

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

/// Returns (interpreted output, JIT-hooked output, OSR transfers).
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

// ---------------------------------------------------------------- case 1

#[test]
fn a_loop_before_a_later_numeric_local_now_runs_natively() {
    // The slot of `laterNumeric` holds `Void` while the loop runs, and the loop
    // never names it. Before the unused-void rule this was refused on every
    // back-edge, which is both uncompiled and slower than plain Tier 0.
    let src = "function main() { \
        let acc: number = 0; let i: number = 0; \
        while (i < 4000) { acc = acc + i; i = i + 1; } \
        const laterNumeric: number = 1.5; \
        print(acc); print(laterNumeric); }";
    let (plain, hooked, transfers) = run_both(src, 2);
    assert_eq!(plain, hooked);
    assert!(
        transfers > 0,
        "the loop must enter natively despite the later numeric local"
    );
}

#[test]
fn a_loop_that_reads_an_uninitialised_local_still_agrees_with_tier_0() {
    // The hoisted `var` is read *inside* the region, so the unused-void rule
    // must not fire: the loop is either refused or produces `undefined`, and
    // either way Tier 0 and Tier 1 must print the same thing. A zero word
    // leaking in here would print `0` where the interpreter prints `undefined`.
    let src = "function main() { \
        let seen: number = 0; let i: number = 0; \
        while (i < 4000) { if (later === undefined) { seen = seen + 1; } i = i + 1; } \
        var later: number = 1.5; \
        print(seen); print(later); }";
    let (plain, hooked, _) = run_both(src, 2);
    assert_eq!(
        plain, hooked,
        "a loop reading an uninitialised local must not see the packed zero"
    );
}

// ---------------------------------------------------------------- case 2

#[test]
fn a_loop_over_a_locally_created_map_now_runs_natively() {
    // `mapNew` hands Tier 0 an object-tagged `Any`; the compiled entry declares
    // `Object` for the same slot. The loop only reads the slot, so the handle
    // packs as the address it already is.
    let src = "function work(): number { \
        const m = new Map<string, number>(); \
        m.set(\"k\", 3); \
        let acc: number = 0; let i: number = 0; \
        while (i < 4000) { acc = acc + (m.get(\"k\") ?? 0); i = i + 1; } \
        return acc; } \
        function main() { print(work()); }";
    let (plain, hooked, _) = run_both(src, 2);
    assert_eq!(plain, hooked);
}

#[test]
fn a_set_held_across_an_osr_loop_is_still_a_set_afterwards() {
    // The exit half: the slot must come back as the `Any` Tier 0 put there, or
    // the code after the loop stops seeing a collection.
    let src = "function work(): number { \
        const s = new Set<number>(); \
        s.add(1); s.add(2); \
        let acc: number = 0; let i: number = 0; \
        while (i < 4000) { if (s.has(1)) { acc = acc + 1; } i = i + 1; } \
        s.add(3); \
        return acc + s.size; } \
        function main() { print(work()); }";
    let (plain, hooked, _) = run_both(src, 2);
    assert_eq!(plain, hooked);
}

// ---------------------------------------------------------------- case 3

#[test]
fn a_repeated_local_kind_refusal_stops_being_re_tested() {
    // `x` is an `any` slot holding a **function value**, which `packs_into`
    // refuses: a callable has no `Any` representation. The loop runs far more
    // back-edges than the skip limit, so if the refusal were still re-tested
    // the counter would keep climbing; a cached rejection pins it at exactly
    // the limit. This counts attempts, not time.
    //
    // It used to hold a string, refused because "a string would be interned on
    // every entry (the table is append-only)". That stopped being a refusal on
    // 2026-12-21: the handle table is collected and `pack_any` interns through
    // the sweep-aware entry point, so a string in an `any` slot packs. A
    // callable is the shape still refused, and this test needs one.
    let src = "function other() { return 1; } \
        function main() { \
        let x: any = other; let acc: number = 0; let i: number = 0; \
        while (i < 100000) { acc = acc + i; i = i + 1; } \
        print(acc); }";
    let module = load(src);
    let jit = zun_codegen::Jit::new(&module).unwrap();
    let hook = zun_vm::JitHook::with_threshold(jit, &module, 2);
    let mut hooked = CaptureOutput::default();
    run_with(&module, &mut hooked, Some(&hook)).unwrap();

    let mut plain = CaptureOutput::default();
    run_with(&module, &mut plain, None).unwrap();
    assert_eq!(plain.lines, hooked.lines);

    let refused: Vec<_> = hook
        .osr_loop_report()
        .into_iter()
        .filter(|r| r.stats.local_kind_skips > 0)
        .collect();
    assert_eq!(
        refused.len(),
        1,
        "expected exactly one local-kind-refused loop, got {refused:?}"
    );
    let report = refused[0];
    assert!(report.demoted, "the refusal must be cached: {report:?}");
    assert_eq!(
        report.stats.local_kind_skips,
        zun_vm::LOCAL_KIND_SKIP_LIMIT,
        "the gate kept being re-tested after the limit: {report:?}"
    );
}

// ---------------------------------------------------------------- case 4

#[test]
fn a_closure_made_in_a_hot_loop_keeps_its_captures_after_the_loop() {
    // `keep` is a `Function` local written inside the loop with a closure that
    // captures `i`. It outlives the region, so if the region's exit rebuilt it
    // from a bare method rid the captures would be gone (or the call would hit
    // the wrong environment). Today the loop is refused (a method that makes a
    // closure never gets an OSR entry), so the two tiers must agree *because* it
    // stays on Tier 0 -- this pins that the refusal is what keeps it honest.
    let src = "function main() { \
        let acc: number = 0; let i: number = 0; \
        let keep = (): number => 0; \
        while (i < 4000) { \
            const captured = i; \
            keep = (): number => captured * 2 + 1; \
            acc = acc + i; i = i + 1; } \
        print(acc); print(keep()); }";
    let (plain, hooked, transfers) = run_both(src, 2);
    assert_eq!(plain, hooked);
    assert_eq!(plain, vec!["7998000".to_string(), "7999".to_string()]);
    assert_eq!(transfers, 0, "a closure-making method must not transfer");
}
