//! String-building loops build rope nodes (a concatenation of 128 bytes or more
//! is not copied); the compiled code, the interpreter and node must agree on
//! every observable result, with reads that flatten in the middle of the loop,
//! with the string table swept at every interning, and with a surrogate pair
//! assembled across what would otherwise be a rope boundary.
//!
//! The expected numbers were produced by running the same programs under node.

mod common;

use zun_codegen::RetVal;
use zun_interp::value::Value;

const PROGRAMS: &str = r#"
function last(s: string, back: number): number {
  let at: number = s.length - back;
  return s.charCodeAt(at);
}
function plus(n: number): number {
  let s: string = ""; let i: number = 0; let total: number = 0;
  while (i < n) {
    s = s + "ab";
    if (i % 500 === 0) { total = total + last(s, 1); total = total + s.length; }
    i = i + 1;
  }
  total = total + s.length;
  total = total + last(s, s.length) * 7;
  total = total + last(s, 2);
  return total;
}
function plus_equals(n: number): number {
  let s: string = "start-"; let i: number = 0; let total: number = 0;
  while (i < n) {
    s += "xy";
    s += "z";
    if (i % 400 === 0) { total = total + s.charCodeAt(i); total = total + s.length; }
    i = i + 1;
  }
  total = total + s.length;
  total = total + last(s, 1);
  return total;
}
function template(n: number): number {
  let s: string = "t"; let i: number = 0; let total: number = 0;
  while (i < n) {
    s = `${s}-c`;
    if (i % 300 === 0) { total = total + last(s, 1); total = total + s.length; }
    i = i + 1;
  }
  total = total + s.length;
  total = total + last(s, s.length - 1);
  return total;
}
function concat_method(n: number): number {
  let s: string = ""; let i: number = 0; let total: number = 0;
  while (i < n) {
    s = s.concat("qr");
    if (i % 700 === 0) { total = total + last(s, 2); total = total + s.length; }
    i = i + 1;
  }
  total = total + s.length;
  return total;
}
function both_sides(n: number): number {
  let left: string = ""; let right: string = ""; let i: number = 0; let total: number = 0;
  while (i < n) {
    left = left + "m";
    right = "m" + right;
    i = i + 1;
  }
  if (left === right) { total = total + 1; }
  const joined: string = left + right;
  total = total + joined.length;
  total = total + joined.charCodeAt(i) * 3;
  return total;
}
function surrogates(n: number): number {
  let s: string = ""; let i: number = 0; let total: number = 0;
  while (i < 150) { s = s + "pad"; i = i + 1; }
  i = 0;
  while (i < n) {
    s = s + "\uD83D";
    s = s + "\uDE00";
    s = s + "k";
    i = i + 1;
  }
  let a: number = 450;
  let b: number = s.length - 4;
  total = total + s.length;
  total = total + s.codePointAt(a);
  total = total + s.codePointAt(b);
  return total;
}
function shared(n: number): number {
  let base: string = ""; let i: number = 0; let total: number = 0;
  while (i < n) { base = base + "0123456789"; i = i + 1; }
  const a: string = base + "A";
  const b: string = base + "B";
  const c: string = a + b;
  let five: number = 5; let mid: number = base.length;
  total = total + a.length;
  total = total + b.length;
  total = total + c.length;
  total = total + c.charCodeAt(mid);
  total = total + last(c, 1);
  total = total + base.charCodeAt(five);
  return total;
}
"#;

fn run_interpreted(src: &str) -> f64 {
    match common::interp_entry(&common::compile(src)) {
        Value::Float(value, _) => value,
        other => panic!("unexpected interpreter result {other:?}"),
    }
}

fn run_compiled(src: &str, stress: bool) -> f64 {
    let module = common::compile(src);
    let entry = module.entry_point.expect("entry point").rid();
    let jit = zun_codegen::Jit::compile(&module).expect("jit compiles");
    assert!(jit.is_compiled(entry), "entry should be JIT-eligible:\n{src}");
    let mut heap = zun_gc::Heap::new();
    heap.set_stress_strings(stress);
    heap.set_verify_strings(true);
    let RetVal::Float(value) = jit.call_entry_with_heap(entry, &mut heap).expect("jit call") else {
        panic!("unexpected result type");
    };
    value
}

fn check(call: &str, node_expected: f64) {
    check_with(call, node_expected, true);
}

fn check_with(call: &str, node_expected: f64, compiled: bool) {
    let src = format!("{PROGRAMS}\nfunction main(): number {{ return {call}; }}");
    assert_eq!(run_interpreted(&src), node_expected, "interpreter vs node: {call}");
    if !compiled {
        return;
    }
    assert_eq!(run_compiled(&src, false), node_expected, "JIT vs node: {call}");
    if zun_gc::Heap::string_sweep_supported() {
        assert_eq!(run_compiled(&src, true), node_expected, "swept JIT vs node: {call}");
    }
}

#[test]
fn plus_in_a_compiled_loop_with_reads_in_the_middle() {
    check("plus(6000)", 79976.0);
}

#[test]
fn plus_equals_in_a_compiled_loop() {
    check("plus_equals(5000)", 110412.0);
}

#[test]
fn template_literal_in_a_compiled_loop() {
    check("template(5000)", 93380.0);
}

#[test]
fn string_concat_method_in_a_compiled_loop() {
    check("concat_method(5000)", 50120.0);
}

#[test]
fn left_and_right_leaning_ropes_compare_equal() {
    check("both_sides(3000)", 6328.0);
}

#[test]
fn a_surrogate_pair_completed_by_a_concatenation_merges() {
    // A lone-surrogate literal is not JIT-eligible, so this one runs in the
    // interpreter only (the compiled thunk calls the same `ZStr::concat`).
    check_with("surrogates(2000)", 135069.0, false);
}

#[test]
fn ropes_sharing_a_flattened_base_stay_correct() {
    check("shared(500)", 20188.0);
}
