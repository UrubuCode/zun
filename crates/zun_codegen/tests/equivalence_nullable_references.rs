//! A class reference may be `null` (`C | null`): `null` is the zero handle, a
//! compare against it is a pointer compare, and a null-terminated walk compiles.
//! Each program must give the same answer in both tiers.

mod common;
use common::*;
use zun_codegen::RetVal;
use zun_interp::value::Value;

/// `assert_equivalent` with a heap installed, since these programs allocate.
fn assert_equivalent(src: &str) {
    let module = compile(src);
    let entry = module.entry_point.expect("entry point").rid();
    let jit = zun_codegen::Jit::compile(&module).expect("jit compiles");
    assert!(jit.is_compiled(entry), "entry should be JIT-eligible:
{src}");
    let jit_result = {
        let mut heap = zun_gc::Heap::new();
        let _scope = unsafe { zun_gc::HeapScope::enter(&mut heap as *mut _) };
        jit.call_entry(entry).expect("jit call")
    };
    let interp_result = interp_entry(&module);
    let same = match (&jit_result, &interp_result) {
        (RetVal::Float(a), Value::Float(b, _)) => a == b,
        (RetVal::Int(a), Value::Int(b, _)) => a == b,
        (RetVal::Bool(a), Value::Bool(b)) => a == b,
        _ => false,
    };
    assert!(same, "JIT {jit_result:?} vs interpreter {interp_result:?} for:
{src}");
}

const NODE: &str = "class Node1 { v: number = 0; next: Node1 | null = null; }\n";

#[test]
fn null_terminated_walk_matches() {
    assert_equivalent(&format!(
        "{NODE}\
         function walk(head: Node1 | null): number {{ let s: number = 0; let p: Node1 | null = head; \
             while (p !== null) {{ s = s + p.v; p = p.next; }} return s; }}\n\
         function main(): number {{ let a = new Node1(); a.v = 1.0; let b = new Node1(); b.v = 20.0; \
             b.next = a; let c = new Node1(); c.v = 300.0; c.next = b; return walk(c); }}"
    ));
}

#[test]
fn walk_of_null_is_zero() {
    assert_equivalent(&format!(
        "{NODE}\
         function walk(head: Node1 | null): number {{ let s: number = 0; let p: Node1 | null = head; \
             while (p !== null) {{ s = s + p.v; p = p.next; }} return s; }}\n\
         function main(): number {{ return walk(null); }}"
    ));
}

#[test]
fn null_compares_in_both_senses() {
    assert_equivalent(&format!(
        "{NODE}\
         function isNull(p: Node1 | null): number {{ if (p === null) {{ return 1.0; }} return 0.0; }}\n\
         function notNull(p: Node1 | null): number {{ if (p !== null) {{ return 1.0; }} return 0.0; }}\n\
         function main(): number {{ let a = new Node1(); \
             return isNull(null) * 1000.0 + isNull(a) * 100.0 + notNull(null) * 10.0 + notNull(a); }}"
    ));
}

#[test]
fn storing_and_returning_null() {
    assert_equivalent(&format!(
        "{NODE}\
         function none(): Node1 | null {{ return null; }}\n\
         function main(): number {{ let a = new Node1(); a.v = 5.0; a.next = a; a.next = null; \
             let q: Node1 | null = none(); if (q === null && a.next === null) {{ return a.v; }} return 0.0; }}"
    ));
}

#[test]
fn a_subclass_is_stored_in_a_nullable_field() {
    assert_equivalent(
        "class Animal { legs: number = 4.0; next: Animal | null = null; }\n\
         class Bird extends Animal { }\n\
         function main(): number { let a = new Animal(); let b = new Bird(); b.legs = 2.0; a.next = b; \
             let p: Animal | null = a.next; if (p !== null) { return p.legs; } return 0.0; }",
    );
}

/// A shape the backend cannot lower must end up interpreted, with the right
/// answer. Eligibility alone does not establish that: it is an
/// over-approximation, and the refusal lives one layer down, in translation.
/// `ensure_compiled` is therefore the question to ask — it attempts the body,
/// caches the failure and leaves the method undefined, which is what makes the
/// VM keep running it in Tier 0 (every `ensure_compiled` call site there
/// discards the error and gates dispatch on `is_defined`).
fn assert_falls_back_to_the_interpreter(src: &str, expected: f64) {
    let module = compile(src);
    let entry = module.entry_point.expect("entry point").rid();
    let mut jit = zun_codegen::Jit::new(&module).expect("jit builds");
    let _ = jit.ensure_compiled(&module, entry);
    assert!(
        jit.is_failed(entry),
        "translation should have refused the body, detail: {:?}",
        jit.failure_detail(entry)
    );
    assert!(
        !jit.is_defined(entry) && !jit.is_compiled(entry),
        "a refused body must not be dispatchable"
    );
    match interp_entry(&module) {
        Value::Float(got, _) => assert_eq!(got, expected, "interpreted answer"),
        other => panic!("expected a float, got {other:?}"),
    }
}

/// `null` is the zero handle only for a class reference: a defaulted numeric
/// parameter uses a null sentinel in a slot the JIT types as `f64`, so the
/// omitted-argument compare cannot be lowered and the method stays in Tier 0.
#[test]
fn a_null_that_is_not_a_class_reference_stays_interpreted() {
    assert_falls_back_to_the_interpreter(
        "function add(value: number = 2.0): number { return value; }\n\
         function main(): number { return add(); }",
        2.0,
    );
}

/// Method rid by name (rids are 1-based method-table positions).
fn method_rid(module: &zun_module::Module, name: &str) -> u32 {
    module
        .tables
        .method_defs
        .iter()
        .position(|m| module.strings.get(m.name) == name)
        .map(|i| i as u32 + 1)
        .unwrap_or_else(|| panic!("no method {name}"))
}

/// `assert_equivalent` for a program whose listed methods must be compiled and
/// that allocates enough, under the smallest nursery, to force many moving
/// collections while compiled frames are suspended in calls.
fn assert_collecting_equivalent(src: &str, compiled: &[&str]) {
    let module = compile(src);
    let entry = module.entry_point.expect("entry point").rid();
    let jit = zun_codegen::Jit::compile(&module).expect("jit compiles");
    for name in compiled.iter().chain(&["main"]) {
        assert!(jit.is_compiled(method_rid(&module, name)), "{name} must be compiled:\n{src}");
    }
    let mut heap = zun_gc::Heap::new();
    let jit_result = jit.call_entry_with_heap(entry, &mut heap).expect("jit call");
    let interp_result = interp_entry(&module);
    let same = match (&jit_result, &interp_result) {
        (RetVal::Float(a), Value::Float(b, _)) => a == b,
        (RetVal::Int(a), Value::Int(b, _)) => a == b,
        _ => false,
    };
    assert!(same, "JIT {jit_result:?} vs interpreter {interp_result:?} for:\n{src}");
}

/// A recursive build holds `t` across two allocating calls, and a recursive sum
/// reads the result back: every collection must rewrite the references that the
/// outer frames hold, not only the innermost one.
#[test]
fn a_recursive_tree_build_and_sum_survive_moving_collections() {
    assert_collecting_equivalent(
        "class T { v: number = 0; left: T | null = null; right: T | null = null; }\n\
         function build(d: number): T | null { if (d === 0.0) { return null; } \
             let t = new T(); t.v = d; t.left = build(d - 1.0); t.right = build(d - 1.0); return t; }\n\
         function sum(t: T | null): number { if (t === null) { return 0.0; } \
             return t.v + sum(t.left) + sum(t.right); }\n\
         function main(): number { let total = 0.0; let i = 0.0; \
             while (i < 40.0) { total = total + sum(build(10.0)); i = i + 1.0; } return total; }",
        &["build", "sum"],
    );
}

/// A -> B -> C where only C allocates, and A and B each hold a different live
/// reference across the call: both outer frames must be scanned.
#[test]
fn a_three_deep_chain_keeps_each_frames_references_alive() {
    assert_collecting_equivalent(
        "class P { a: number = 0; b: number = 0; }\n\
         function c(x: number): number { let p = new P(); p.a = x; let q = new P(); q.b = x + 1.0; return p.a + q.b; }\n\
         function b(x: number): number { let kb = new P(); kb.a = x * 3.0; kb.b = 7.0; \
             let r = c(x); let j = new P(); j.a = r; return kb.a + kb.b + j.a; }\n\
         function a(x: number): number { let ka = new P(); ka.a = x; ka.b = x * 2.0; \
             let r = b(x); return ka.a + ka.b + r; }\n\
         function main(): number { let t = 0.0; let i = 0.0; \
             while (i < 30000.0) { t = t + a(i); i = i + 1.0; } return t; }",
        &["a", "b", "c"],
    );
}

/// The same shape without the allocation compiles: a recursive sum only reads.
#[test]
fn a_recursive_read_over_a_tree_compiles() {
    let module = compile(
        "class T { v: number = 0; left: T | null = null; right: T | null = null; }\n\
         function sum(t: T | null): number { if (t === null) { return 0.0; } return t.v + sum(t.left) + sum(t.right); }\n\
         function main(): number { let a = new T(); a.v = 1.0; let b = new T(); b.v = 2.0; a.left = b; return sum(a); }",
    );
    let rid = module
        .tables
        .method_defs
        .iter()
        .position(|m| module.strings.get(m.name) == "sum")
        .map(|i| i as u32 + 1)
        .unwrap();
    let jit = zun_codegen::Jit::new(&module).expect("jit builds");
    assert!(jit.is_compiled(rid));
}

/// Callers with more parameters than fit in registers pass the rest on the stack,
/// which moves the callee's frame relative to the caller's stack pointer at the
/// call. The outer frame's references must still be found.
#[test]
fn a_caller_with_stack_arguments_keeps_its_references_alive() {
    assert_collecting_equivalent(
        "class P { a: number = 0; b: number = 0; }\n\
         function leaf(x: number, p: P, a1: number, a2: number, a3: number, a4: number, a5: number, \
             a6: number, a7: number, a8: number, a9: number): number { \
             let q = new P(); q.a = x; return q.a + p.a + a1 + a2 + a3 + a4 + a5 + a6 + a7 + a8 + a9; }\n\
         function mid(x: number, p: P, q: P): number { \
             let r = leaf(x, p, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0); \
             let s = new P(); s.a = r; return s.a + p.a + q.b; }\n\
         function top(x: number): number { let p = new P(); p.a = x; let q = new P(); q.b = x * 2.0; \
             let r = mid(x, p, q); return r + p.a + q.b; }\n\
         function main(): number { let t = 0.0; let i = 0.0; \
             while (i < 20000.0) { t = t + top(i); i = i + 1.0; } return t; }",
        &["leaf", "mid", "top"],
    );
}

// A `const.null` is accepted by what consumes it, not by what follows it: a field
// or a parameter of class type takes it wherever it sits among number arguments.

#[test]
fn newobj_nulls_before_numbers_compile() {
    assert_equivalent(
        "class Pair { left: Pair | null = null; right: Pair | null = null; v: number = 0; }\n\
         function make(): Pair { return new Pair(); }\n\
         function main(): number { const p = make(); p.v = 5.0; \
             if (p.left === null && p.right === null) { return p.v + 1.0; } return 0.0; }",
    );
}

#[test]
fn newobj_nulls_between_numbers_compile() {
    assert_equivalent(
        "class Mid { a: number = 1; left: Mid | null = null; b: number = 2; right: Mid | null = null; c: number = 3; }\n\
         function make(): Mid { return new Mid(); }\n\
         function main(): number { const m = make(); \
             if (m.left === null && m.right === null) { return m.a + m.b * 10.0 + m.c * 100.0; } return 0.0; }",
    );
}

#[test]
fn newobj_nulls_after_numbers_compile() {
    assert_equivalent(
        "class Tail { v: number = 4; w: number = 8; left: Tail | null = null; right: Tail | null = null; }\n\
         function make(): Tail { return new Tail(); }\n\
         function main(): number { const t = make(); \
             if (t.left === null && t.right === null) { return t.v + t.w; } return 0.0; }",
    );
}

#[test]
fn a_tree_node_in_its_natural_field_order_builds_natively() {
    assert_equivalent(
        "class Node { left: Node | null = null; right: Node | null = null; v: number = 0; }\n\
         function build(d: number): Node | null { if (d == 0) { return null; } \
             const n = new Node(); n.v = d; n.left = build(d - 1); n.right = build(d - 1); return n; }\n\
         function sum(n: Node | null): number { if (n === null) { return 0; } return n.v + sum(n.left) + sum(n.right); }\n\
         function main(): number { return sum(build(6)); }",
    );
}

#[test]
fn direct_call_nulls_around_number_arguments_compile() {
    assert_equivalent(
        "class Cell { v: number = 0; }\n\
         function both(l: Cell | null, v: number, r: Cell | null): number { \
             let s: number = v; if (l === null) { s = s + 10.0; } if (r === null) { s = s + 100.0; } return s; }\n\
         function lead(l: Cell | null, a: number, b: number): number { if (l === null) { return a + b; } return 0.0; }\n\
         function trail(a: number, b: number, r: Cell | null): number { if (r === null) { return a * b; } return 0.0; }\n\
         function main(): number { return both(null, 1.0, null) + lead(null, 2.0, 3.0) + trail(4.0, 5.0, null); }",
    );
}

/// A null that lands in a number parameter must not be compiled as a zero
/// handle: the caller is refused at translation and the answer is still 2.0.
#[test]
fn a_null_in_a_number_parameter_position_stays_interpreted() {
    assert_falls_back_to_the_interpreter(
        "class Cell { v: number = 0; }\n\
         function pick(l: Cell | null, d: number = 2.0): number { if (l === null) { return d; } return 0.0; }\n\
         function main(): number { return pick(null); }",
        2.0,
    );
}
