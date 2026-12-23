//! A 64-bit typed-array read at JS index syntax is a BigInt in both tiers,
//! while the `.get(i)` method keeps the native integer.

mod common;
use common::*;
use zun_codegen::RetVal;
use zun_interp::value::Value;

/// Tier 0 must answer `expected`; where the entry point is JIT-eligible, Tier 1
/// must too.
fn assert_entry(src: &str, expected: i64) {
    let module = compile(src);
    let entry = module.entry_point.expect("entry point").rid();
    match interp_entry(&module) {
        Value::Int(value, _) => assert_eq!(value, expected, "interpreter: {src}"),
        other => panic!("unexpected interpreter result {other:?} for {src}"),
    }
    let jit = zun_codegen::Jit::compile(&module).expect("jit compiles");
    if !jit.is_compiled(entry) {
        return;
    }
    let mut heap = zun_gc::Heap::new();
    let _scope = unsafe { zun_gc::HeapScope::enter(&mut heap as *mut _) };
    match jit.call_entry(entry).expect("jit call") {
        RetVal::Int(value) => assert_eq!(value, expected, "jit: {src}"),
        other => panic!("unexpected jit result {other:?} for {src}"),
    }
}

#[test]
fn a_u64_index_read_keeps_its_unsignedness() {
    assert_entry(
        "function main(): int {
            const view = new BigUint64Array(1);
            view[0] = -1n;
            if (view[0] === 18446744073709551615n) { return 1; }
            return 0;
        }",
        1,
    );
}

#[test]
fn an_i64_index_read_is_a_bigint_in_a_callee() {
    assert_entry(
        "function read(view: BigInt64Array, at: int): bigint { return view[at]; }
        function main(): int {
            const view = new BigInt64Array(2);
            view[1] = -5n;
            if (read(view, 1) === -5n) { return 1; }
            return 0;
        }",
        1,
    );
}

#[test]
fn the_get_method_stays_a_native_integer() {
    assert_entry(
        "function main(): int {
            const view = new BigInt64Array(1);
            view.set(0, 7);
            const value: i64 = view.get(0);
            if (value === 7) { return 1; }
            return 0;
        }",
        1,
    );
}
