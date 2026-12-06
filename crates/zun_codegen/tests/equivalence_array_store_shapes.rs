//! Array stores and local array construction must not depend on the method's
//! return kind. Each fixture names a helper whose shape the old return-kind
//! rule refused (`void`, a non-f64 scalar, or a local array with a scalar
//! result) and checks two things: the helper really compiles, and the compiled
//! entry agrees with the interpreter. The growth cases write past the end of an
//! empty array, which Tier 0 extends and a thunk that refuses would lose.
mod common;
use common::*;
use zun_codegen::RetVal;
use zun_interp::value::Value;

fn method_rid(module: &zun_module::Module, name: &str) -> u32 {
    module
        .tables
        .method_defs
        .iter()
        .position(|method| module.strings.get(method.name) == name)
        .map(|index| index as u32 + 1)
        .unwrap_or_else(|| panic!("method {name}"))
}

/// The helper compiles (no refusal for it), then the whole program agrees. The
/// compiled entry runs on its own heap, since every array helper needs one.
fn assert_compiles_and_agrees(src: &str, helper: &str) {
    let module = compile(src);
    let jit = zun_codegen::Jit::compile(&module).expect("jit compiles");
    let reasons = zun_codegen::method_rejections(&module, true, false);
    let helper_rid = method_rid(&module, helper);
    assert!(
        jit.is_compiled(helper_rid),
        "{helper} must be JIT-eligible, refused as {:?}:\n{src}",
        reasons.get(&helper_rid)
    );
    let entry = module.entry_point.expect("entry point").rid();
    assert!(
        jit.is_compiled(entry),
        "entry must be JIT-eligible, refused as {:?}:\n{src}",
        reasons.get(&entry)
    );
    let mut heap = zun_gc::Heap::new();
    let got = jit
        .call_entry_with_heap(entry, &mut heap)
        .unwrap_or_else(|error| panic!("compiled entry failed: {error:?}"));
    let expected = interp_entry(&module);
    let same = match (&got, &expected) {
        (RetVal::Float(a), Value::Float(b, _)) => a == b,
        (RetVal::Int(a), Value::Int(b, _)) => a == b,
        (RetVal::Bool(a), Value::Bool(b)) => a == b,
        _ => false,
    };
    assert!(same, "JIT {got:?} vs interpreter {expected:?} for:\n{src}");
}

#[test]
fn void_function_storing_into_an_array_compiles_and_agrees() {
    // Past-the-end stores: the array starts empty and the helper extends it.
    assert_compiles_and_agrees(
        "function fill(a: number[], n: number): void { for (let i = 0; i < n; i++) { a[i] = i * 2; } }\n\
         function main(): number { const a: number[] = []; fill(a, 10); return a.length; }",
        "fill",
    );
    assert_compiles_and_agrees(
        "function fill(a: number[], n: number): void { for (let i = 0; i < n; i++) { a[i] = i * 2; } }\n\
         function main(): number { const a: number[] = []; fill(a, 10); return a[9] + a[3]; }",
        "fill",
    );
}

#[test]
fn void_store_into_a_presized_array_compiles_and_agrees() {
    assert_compiles_and_agrees(
        "function fill(a: number[], n: number): void { for (let i = 0; i < n; i++) { a[i & 3] = i; } }\n\
         function main(): number { const a: number[] = [0, 0, 0, 0]; fill(a, 10); return a[0] + a[1] + a[2] + a[3]; }",
        "fill",
    );
}

#[test]
fn store_with_a_non_f64_scalar_return_compiles_and_agrees() {
    assert_compiles_and_agrees(
        "function fill(a: number[], n: number): boolean { for (let i = 0; i < n; i++) { a[i] = i; } return n > 3; }\n\
         function main(): number { const a: number[] = []; const ok = fill(a, 8); if (ok) { return a[7] + a[2]; } return 0; }",
        "fill",
    );
}

#[test]
fn store_with_a_bool_value_compiles_and_agrees() {
    assert_compiles_and_agrees(
        "function mark(a: boolean[], n: number): void { for (let i = 0; i < n; i++) { a[i] = i > 2; } }\n\
         function main(): number { const a: boolean[] = []; mark(a, 6); return a.length; }",
        "mark",
    );
}

#[test]
fn local_array_built_by_push_with_a_scalar_result_compiles_and_agrees() {
    assert_compiles_and_agrees(
        "function total(n: number): number { const b: number[] = []; for (let i = 0; i < n; i++) { b.push(i * 3); } return b.length; }\n\
         function main(): number { return total(12); }",
        "total",
    );
}

#[test]
fn local_array_filled_by_stores_with_a_scalar_result_compiles_and_agrees() {
    assert_compiles_and_agrees(
        "function build(n: number): number { const b: number[] = []; for (let i = 0; i < n; i++) { b[i] = i + 1; } return b.length; }\n\
         function main(): number { return build(9); }",
        "build",
    );
}
