//! `for (const x of numbers)` over a `: number[]` is compiled natively: the array
//! iterator builtins have a Tier 1 lowering and the binding's numeric reads are
//! typed. Both tiers must agree, including where the annotation is advisory (a
//! hole reads as `undefined`) and where the length changes while iterating.
mod common;
use common::*;

use zun_interp::value::Value;

/// Source text shared by the programs: a numeric `for-of` and its consumers.
const HELPERS: &str = "\
function sumOf(a: number[]): number { let s = 0; for (const x of a) { s += x; } return s; }\n\
function scaled(a: number[]): number { let s = 0; for (const x of a) { s = s + x * 2 - 1; } return s; }\n\
function above(a: number[], limit: number): number { let n = 0; for (const x of a) { if (x > limit) { n = n + 1; } } return n; }\n\
function undefinedCount(a: number[]): number { let n = 0; for (const x of a) { if (x === undefined) { n = n + 1; } } return n; }\n\
function growing(a: number[]): number { let s = 0; let pushed = 0; for (const x of a) { s += x; if (pushed < 3) { a.push(10); pushed = pushed + 1; } } return s; }\n\
function shrinking(a: number[]): number { let s = 0; for (const x of a) { s += x; a.pop(); } return s; }\n\
function nanFlag(a: number[]): number { let s = 0; for (const x of a) { s += x; } if (s !== s) { return 1; } return 0; }\n\
function five(): number[] { let a: number[] = []; a.push(1); a.push(2); a.push(3); a.push(4); a.push(5); return a; }\n\
function three(): number[] { let a: number[] = []; a.push(1); a.push(2); a.push(3); return a; }\n\
function six(): number[] { let a: number[] = []; a.push(1); a.push(2); a.push(3); a.push(4); a.push(5); a.push(6); return a; }\n\
function empty(): number[] { let a: number[] = []; return a; }\n";

fn rid(module: &zun_module::Module, name: &str) -> u32 {
    module
        .tables
        .method_defs
        .iter()
        .position(|method| module.strings.get(method.name) == name)
        .unwrap_or_else(|| panic!("method `{name}` not found")) as u32
        + 1
}

/// `assert_equivalent` for an entry that allocates: the compiled entry needs a heap.
/// Also requires every `for-of` helper the entry reaches to have been compiled.
fn assert_entry_equivalent(src: &str) {
    let module = compile(src);
    let entry = module.entry_point.expect("entry point").rid();
    let jit = zun_codegen::Jit::compile(&module).expect("jit compiles");
    assert!(jit.is_compiled(entry), "entry should be JIT-eligible:\n{src}");
    let mut heap = zun_gc::Heap::new();
    let compiled = jit.call_entry_with_heap(entry, &mut heap).expect("jit call");
    let interpreted = interp_entry(&module);
    match (&compiled, &interpreted) {
        (zun_codegen::RetVal::Float(a), Value::Float(b, _)) => {
            assert!(a == b, "JIT {a} vs interpreter {b} for:\n{src}")
        }
        other => panic!("unexpected results {other:?} for:\n{src}"),
    }
}

fn program(main_body: &str) -> String {
    format!("{HELPERS}function main(): number {{ {main_body} }}")
}

#[test]
fn for_of_sum_is_jit_equivalent() {
    assert_entry_equivalent(&program(
        "return sumOf(five());",
    ));
}

#[test]
fn for_of_scaled_and_compared_reads_are_jit_equivalent() {
    assert_entry_equivalent(&program(
        "return scaled(five()) * 100 + above(five(), 2);",
    ));
}

#[test]
fn for_of_over_an_empty_array_is_jit_equivalent() {
    assert_entry_equivalent(&program("return sumOf(empty()) + above(empty(), 0);"));
}

#[test]
fn for_of_over_a_sparse_heap_array_reads_holes_as_undefined() {
    // A hole reads as `undefined`: every numeric consumer turns it into NaN, and
    // strict equality still sees `undefined`.
    let module = compile(&program("return 0;"));
    let jit = zun_codegen::Jit::compile(&module).expect("jit compiles");
    for name in ["nanFlag", "above", "undefinedCount"] {
        assert!(jit.is_compiled(rid(&module, name)), "`{name}` should be JIT-eligible");
    }
    let mut heap = zun_gc::Heap::new();
    let array = heap.alloc_array(4);
    heap.array_set(array, 0, zun_core::Any::float(1.0));
    heap.array_set(array, 3, zun_core::Any::float(4.0));
    let call = |heap: &mut zun_gc::Heap, name: &str, args: &[u64]| {
        f64::from_bits(
            jit.call_packed_with_heap(rid(&module, name), args, heap)
                .expect("jit call"),
        )
    };
    let address = array.addr() as u64;
    assert_eq!(call(&mut heap, "nanFlag", &[address]), 1.0);
    assert_eq!(call(&mut heap, "above", &[address, 0.0f64.to_bits()]), 2.0);
    assert_eq!(call(&mut heap, "undefinedCount", &[address]), 2.0);
}

#[test]
fn for_of_sees_a_growing_array_like_the_interpreter() {
    assert_entry_equivalent(&program(
        "return growing(three());",
    ));
}

#[test]
fn for_of_sees_a_shrinking_array_like_the_interpreter() {
    assert_entry_equivalent(&program(
        "return shrinking(six());",
    ));
}

#[test]
fn for_of_methods_are_compiled_and_agree_on_a_heap_array() {
    let module = compile(&program("return 0;"));
    let jit = zun_codegen::Jit::compile(&module).expect("jit compiles");
    for name in ["sumOf", "scaled", "above", "growing", "shrinking", "nanFlag"] {
        assert!(
            jit.is_compiled(rid(&module, name)),
            "`{name}` iterates a number[] and should be JIT-eligible"
        );
    }
    let sum = rid(&module, "sumOf");
    let mut heap = zun_gc::Heap::new();
    // The array is built on the heap the compiled method runs against.
    let array = heap.alloc_array(4);
    for (index, value) in [3.0, 4.0, 5.0, 6.0].into_iter().enumerate() {
        heap.array_set(array, index, zun_core::Any::float(value));
    }
    let raw = jit
        .call_packed_with_heap(sum, &[array.addr() as u64], &mut heap)
        .expect("jit call");
    assert_eq!(f64::from_bits(raw), 18.0);
}

#[test]
fn an_iterator_that_new_did_not_make_stays_on_tier_0() {
    // `zun:core` hands the natives an arbitrary object, so an `any` operand is
    // admitted only on a local that `arrayIteratorNew` alone writes.
    let module = compile(
        "import { arrayIteratorDone, arrayIteratorNext } from \"zun:core\"; \
         function drain(iterator: any): number { let n = 0; while (!arrayIteratorDone(iterator)) { arrayIteratorNext(iterator); n = n + 1; } return n; } \
         function main(): number { let values = new Array(2); values[0] = 1.0; values[1] = 2.0; return drain(values[Symbol.iterator]()); }",
    );
    let jit = zun_codegen::Jit::compile(&module).expect("jit compiles");
    assert!(
        !jit.is_compiled(rid(&module, "drain")),
        "an iterator parameter must not be admitted as an array iterator"
    );
    assert!(matches!(interp_entry(&module), Value::Float(value, _) if value == 2.0));
}



#[test]
fn a_dynamic_indirect_call_in_a_for_of_loop_stays_interpreted() {
    // The loop region was never compilable before (for-of declined at the iterator
    // builtins), so its per-instruction gate never saw a rid-0 `CallIndirect`; it must
    // refuse one exactly as whole-method eligibility does.
    let module = compile(
        "function emit(fns: Function[], v: number): number { let n = 0; for (const f of fns) { f(v); n = n + 1; } return n; }\n\
         function main(): number { return 0; }",
    );
    let emit = rid(&module, "emit");
    let mut found = false;
    for target in 0..400 {
        if let Some(why) = zun_codegen::loop_region_rejection(&module, emit, target) {
            if why.starts_with("no loop region") {
                continue;
            }
            found = true;
        } else {
            panic!("a loop with a dynamic indirect call was admitted at {target}");
        }
    }
    assert!(found, "emit has a loop region");
}
