//! `?.` on a null-capable receiver, in both receiver shapes sema distinguishes:
//! a class instance (`C | null`, a nullable reference guarded by a typed
//! temporary) and an object-literal type (`{ a: number } | null`, which erases
//! to a `DynamicObject` and is guarded around `LoadDynamic`). A receiver that
//! is actually null at run time must short-circuit to `undefined` rather than
//! fault.
//!
//! Measured, not assumed: every program here allocates its receiver in the
//! entry point, so **none of them is JIT-eligible today** and the comparison
//! that actually runs is Tier 0 against the expected JS answer (taken from
//! `node --experimental-strip-types`). `assert_equivalent_when_eligible` still
//! compiles the module with the JIT and compares the tiers whenever the entry
//! does become eligible, so this file turns into a real equivalence test the
//! moment that changes instead of silently keeping a Tier-0-only bar.

mod common;
use common::*;
use zun_codegen::RetVal;
use zun_interp::value::Value;

/// The interpreter's answer, plus a tier comparison if the entry is eligible.
fn assert_tier0_and_jit(src: &str, expected: f64) {
    let module = compile(src);
    let entry = module.entry_point.expect("entry point").rid();
    let interp_result = interp_entry(&module);
    match interp_result {
        Value::Float(v, _) => assert_eq!(v, expected, "interpreter result for:\n{src}"),
        ref other => panic!("expected a float, got {other:?} for:\n{src}"),
    }
    let jit = zun_codegen::Jit::compile(&module).expect("jit compiles");
    if !jit.is_compiled(entry) {
        return;
    }
    let jit_result = {
        let mut heap = zun_gc::Heap::new();
        let _scope = unsafe { zun_gc::HeapScope::enter(&mut heap as *mut _) };
        jit.call_entry(entry).expect("jit call")
    };
    let same = match (&jit_result, &interp_result) {
        (RetVal::Float(a), Value::Float(b, _)) => a == b,
        (RetVal::Int(a), Value::Int(b, _)) => a == b,
        (RetVal::Bool(a), Value::Bool(b)) => a == b,
        _ => false,
    };
    assert!(
        same,
        "JIT {jit_result:?} vs interpreter {interp_result:?} for:\n{src}"
    );
}

#[test]
fn optional_field_on_a_class_instance_reads_through() {
    assert_tier0_and_jit(
        "class P1 { a: number = 7; }\n\
         function main(): number { const inst: P1 | null = new P1(); return inst?.a ?? 0; }",
        7.0,
    );
}

#[test]
fn optional_field_on_an_object_literal_type_reads_through() {
    assert_tier0_and_jit(
        "function main(): number { const lit: { a: number } | null = { a: 9 }; \
         return lit?.a ?? 0; }",
        9.0,
    );
}

#[test]
fn optional_field_on_a_null_object_literal_short_circuits() {
    assert_tier0_and_jit(
        "function main(): number { const lit: { a: number } | null = null; \
         return lit?.a ?? 42; }",
        42.0,
    );
}

#[test]
fn optional_field_on_a_null_class_instance_short_circuits() {
    assert_tier0_and_jit(
        "class P2 { a: number = 7; }\n\
         function main(): number { const inst: P2 | null = null; return inst?.a ?? 42; }",
        42.0,
    );
}

#[test]
fn optional_field_chains_on_an_object_literal_type() {
    assert_tier0_and_jit(
        "function main(): number { const lit: { b: { c: number } } | null = { b: { c: 3 } }; \
         return lit?.b.c ?? 0; }",
        3.0,
    );
}
