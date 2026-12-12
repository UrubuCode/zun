//! Tier 0 / Tier 1 equivalence for module-scope bindings that no longer read
//! through the realm store.
//!
//! A module-scope `let`/`const` read inside a function used to lower to
//! `globalGet`, a builtin call keyed by a string. Sema now replaces that with
//! one of two things the typed translator lowers directly: the literal itself
//! (a binding nothing assigns to) or `ldsfld`/`stsfld` on a static of the
//! synthetic `<Module>` type (a binding whose every assignment is provably a
//! number). Both are new ways for a method to *become* JIT-eligible, so each
//! one has to produce the same answer in both tiers -- including the case the
//! realm store used to cover for: a read before anything wrote the slot.

mod common;
use common::*;

#[test]
fn a_folded_module_binding_agrees_across_tiers() {
    // `LIMIT` and `STEP` are read-only, so every read is the literal and the
    // loop is plain arithmetic in both tiers.
    assert_string_call_equivalent(
        "let LIMIT = 6;\n\
         let STEP = 1.5;\n\
         function probe(): int {\n\
           let total: number = 0;\n\
           let i: number = 0;\n\
           while (i < LIMIT) { total = total + i * STEP; i = i + 1; }\n\
           return total as int;\n\
         }\n\
         probe();",
        "probe",
        &[],
        CallRet::Int,
    );
}

#[test]
fn a_folded_boolean_module_binding_agrees_across_tiers() {
    assert_string_call_equivalent(
        "let DOUBLE = true;\n\
         function probe(): int {\n\
           let total: number = 0;\n\
           let i: number = 0;\n\
           while (i < 8) { total = total + (DOUBLE ? i * 2 : i); i = i + 1; }\n\
           return total as int;\n\
         }\n\
         probe();",
        "probe",
        &[],
        CallRet::Int,
    );
}

#[test]
fn a_static_field_module_binding_agrees_across_tiers() {
    // `SEED` is written from inside the function, so it lives in a `<Module>`
    // static: the loop body is `ldsfld` / `stsfld` rather than a pair of
    // builtin calls. The store inside the loop is what makes this a read of a
    // value the *same* method wrote, in both tiers.
    assert_string_call_equivalent(
        "let SEED = 2.0;\n\
         function probe(): int {\n\
           SEED = 2.0;\n\
           let total: number = 0;\n\
           let i: number = 0;\n\
           while (i < 8) { SEED = SEED * 1.5; total = total + Math.floor(SEED); i = i + 1; }\n\
           return total as int;\n\
         }\n\
         probe();",
        "probe",
        &[],
        CallRet::Int,
    );
}

/// An unwritten numeric static read before anything initialises it. This is
/// deliberately **not** an equivalence assertion, because the two tiers do not
/// agree and the disagreement is older and wider than module bindings:
///
///   Tier 0 finds nothing in the heap's static table and pushes `Value::Void`,
///   so `SEED + 1` is 0;
///   Tier 1 reads the slot as the `f64` 0.0, so `SEED + 1` is 1.
///
/// Verified on this change to happen identically for a plain class static
/// (`class Holder { static seed: number = 2.0 }` read before its initializer
/// runs), so the unannotated module static is a new way to *reach* it, not its
/// cause. Node throws a ReferenceError and answers neither.
///
/// Pinned with both answers spelled out: an `assert_string_call_equivalent`
/// here would simply be red, and leaving the case untested would hide which
/// tier changed when one of them is fixed.
#[test]
fn an_unwritten_module_static_reads_zero_in_tier1_and_undefined_in_tier0() {
    let src = "let SEED = 2.0;\n\
               function bump(): void { SEED = SEED * 2; }\n\
               function probe(): int { return (SEED + 1) as int; }\n\
               bump();\n\
               probe();";
    let module = compile(src);
    let rid = module
        .tables
        .method_defs
        .iter()
        .position(|method| module.strings.get(method.name) == "probe")
        .expect("method `probe`") as u32
        + 1;

    assert_eq!(
        interp_call(&module, "probe", &[], CallRet::Int),
        Ok(CallOut::Int(0)),
        "Tier 0 reads the unwritten static as undefined"
    );

    let jit = zun_codegen::Jit::compile(&module).expect("jit compiles");
    assert!(jit.is_compiled(rid), "`probe` should be JIT-eligible:\n{src}");
    let mut heap = zun_gc::Heap::new();
    let raw = jit
        .call_packed_with_heap(rid, &[], &mut heap)
        .expect("jit call");
    assert_eq!(
        raw as u32 as i32, 1,
        "Tier 1 reads the unwritten static as the f64 0.0"
    );
}

#[test]
fn a_static_field_proved_through_a_nested_default_agrees_across_tiers() {
    // `SEED` reaches the static only because the walk enters the parameter
    // default of a function expression and a template interpolation, and finds
    // a number in both. Admitting it on an incomplete walk is how a non-number
    // would reach the `f64` slot, so the shape that *extends* the proof gets
    // its own cross-tier assertion: the loop is `ldsfld`/`stsfld` in Tier 1 and
    // the same arithmetic in Tier 0.
    assert_string_call_equivalent(
        "let SEED = 2.0;\n\
         const arm: any = (a: number = (SEED = 3.0)): number => a;\n\
         const tag: string = `${SEED = 4.0}`;\n\
         function probe(): int {\n\
           SEED = 2.0;\n\
           let total: number = 0;\n\
           let i: number = 0;\n\
           while (i < 8) { SEED = SEED + 1.5; total = total + Math.floor(SEED); i = i + 1; }\n\
           return total as int;\n\
         }\n\
         arm();\n\
         probe();",
        "probe",
        &[],
        CallRet::Int,
    );
}
