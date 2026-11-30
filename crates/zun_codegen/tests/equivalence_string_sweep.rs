//! Compiled loops that create strings (concat, substring, compare, charCodeAt)
//! agree with the interpreter while the string table is swept at every
//! interning, and the table stays bounded.

mod common;

use zun_codegen::RetVal;
use zun_interp::value::Value;

/// Run `main` natively on a heap that sweeps at every interning; return the
/// number result and the heap's string statistics.
fn run_compiled(src: &str, stress: bool) -> (f64, usize, usize, u64) {
    let module = common::compile(src);
    let entry = module.entry_point.expect("entry point").rid();
    let jit = zun_codegen::Jit::compile(&module).expect("jit compiles");
    assert!(jit.is_compiled(entry), "entry should be JIT-eligible:\n{src}");
    let mut heap = zun_gc::Heap::new();
    heap.set_stress_strings(stress);
    heap.set_verify_strings(true);
    let result = jit.call_entry_with_heap(entry, &mut heap).expect("jit call");
    let RetVal::Float(value) = result else {
        panic!("unexpected result {result:?}");
    };
    (
        value,
        heap.string_table_len(),
        heap.string_live_count(),
        heap.string_sweep_count(),
    )
}

fn run_interpreted(src: &str) -> f64 {
    match common::interp_entry(&common::compile(src)) {
        Value::Float(value, _) => value,
        other => panic!("unexpected interpreter result {other:?}"),
    }
}

fn assert_same_under_sweeps(src: &str) {
    if !zun_gc::Heap::string_sweep_supported() {
        return;
    }
    let expected = run_interpreted(src);
    let (stressed, _, _, sweeps) = run_compiled(src, true);
    assert_eq!(stressed, expected, "stressed JIT vs interpreter for:\n{src}");
    assert!(sweeps > 0, "no sweep ran for:\n{src}");
    let (plain, ..) = run_compiled(src, false);
    assert_eq!(plain, expected, "JIT vs interpreter for:\n{src}");
}

#[test]
fn concat_and_substring_in_a_whole_method_loop() {
    assert_same_under_sweeps(
        "function work(n: number): number { \
           let s: string = \"\"; let total: number = 0; let i: number = 0; \
           while (i < n) { \
             s = s + \"ab\"; \
             if (s.length > 20) { s = s.substring(5, 12); } \
             total = total + s.length; \
             i = i + 1; \
           } \
           return total; \
         } \
         function main(): number { return work(3000); }",
    );
}

#[test]
fn charcodeat_and_compare_on_swept_strings() {
    assert_same_under_sweeps(
        "function work(n: number): number { \
           let keep: string = \"kept across sweeps\"; \
           let first: number = 2; let last: number = 5; \
           let total: number = 0; let i: number = 0; \
           while (i < n) { \
             let t: string = keep + \"#\" + \"x\"; \
             total = total + t.charCodeAt(first) + t.charCodeAt(last); \
             if (t.startsWith(\"kept\")) { total = total + 1; } \
             if (t === \"kept across sweeps#x\") { total = total + 2; } \
             i = i + 1; \
           } \
           return total; \
         } \
         function main(): number { return work(2500); }",
    );
}

#[test]
fn a_string_held_by_a_field_survives_compiled_sweeps() {
    assert_same_under_sweeps(
        "class Box { label: string; constructor(label: string) { this.label = label; } } \
         function work(n: number): number { \
           let box: Box = new Box(\"field text\"); let total: number = 0; let i: number = 0; \
           while (i < n) { \
             let t: string = \"tmp\" + \"value\" + \"here\"; \
             total = total + t.length; \
             i = i + 1; \
           } \
           return total + box.label.length; \
         } \
         function main(): number { return work(2000); }",
    );
}

#[test]
fn a_compiled_loop_of_temporaries_keeps_the_table_bounded() {
    if !zun_gc::Heap::string_sweep_supported() {
        return;
    }
    let src = "function work(n: number): number { \
           let total: number = 0; let i: number = 0; \
           while (i < n) { \
             let t: string = \"temporary \" + \"string \" + \"value\"; \
             total = total + t.length; \
             i = i + 1; \
           } \
           return total; \
         } \
         function main(): number { return work(2000000); }";
    let (value, slots, live, sweeps) = run_compiled(src, false);
    eprintln!("compiled churn: result {value} slots {slots} live {live} sweeps {sweeps}");
    assert_eq!(value, run_interpreted(src));
    assert!(sweeps > 0);
    assert!(slots < 500_000, "the table grew to {slots} slots");
}
