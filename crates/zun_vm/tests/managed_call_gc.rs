//! Managed-to-managed calls under the `Tail` calling convention keep GC references
//! rooted, including calls whose arguments spill to the stack (more integer-class
//! arguments than the convention has registers). A callee that allocates enough to
//! collect while its callers hold object arguments in their frames must leave every
//! caller's references intact and relocated. Run the file with `ZUN_GC_STRESS=1` too
//! (read once at start-up) to collect at every allocation.

use zun_interp::{run_with, CaptureOutput};

fn run_plain(bytes: &[u8]) -> Vec<String> {
    let module = zun_vm::load(bytes).unwrap();
    let mut out = CaptureOutput::default();
    run_with(&module, &mut out, None).expect("tier 0 runs");
    out.lines
}

fn run_jitted(bytes: &[u8]) -> Vec<String> {
    let mut out = CaptureOutput::default();
    zun_vm::execute_with_osr_counts(bytes, &mut out, 2).expect("jit runs");
    out.lines
}

fn check(src: &str, expected: &[&str]) {
    let bytes = zun_compiler::compile_with_oxc(src, true)
        .expect("compiles")
        .write();
    let plain = run_plain(&bytes);
    assert_eq!(plain, expected, "tier 0");
    assert_eq!(run_jitted(&bytes), expected, "jit");
}

#[test]
fn stack_passed_object_arguments_survive_a_collection_in_the_callee() {
    // Ten reference/integer-class arguments: more than the convention's argument
    // registers, so the trailing ones travel on the stack. The innermost callee
    // allocates in a loop; every frame reads its objects again afterwards.
    let src = "class P { v: number = 0; }\n\
        function leaf(a: P, b: P, c: P, d: P, e: P, f: P, g: P, h: P, i: P, j: P, n: number): number {\n\
          let t = 0;\n\
          for (let k = 0; k < n; k++) { const q = new P(); q.v = k; t = t + q.v; }\n\
          return t + a.v + b.v + c.v + d.v + e.v + f.v + g.v + h.v + i.v + j.v;\n\
        }\n\
        function mid(a: P, b: P, c: P, d: P, e: P, f: P, g: P, h: P, i: P, j: P, n: number): number {\n\
          const x = leaf(a, b, c, d, e, f, g, h, i, j, n);\n\
          return x + a.v + j.v + b.v * 2 + i.v * 3;\n\
        }\n\
        function top(n: number): number {\n\
          const a = new P(); a.v = 1; const b = new P(); b.v = 2; const c = new P(); c.v = 3;\n\
          const d = new P(); d.v = 4; const e = new P(); e.v = 5; const f = new P(); f.v = 6;\n\
          const g = new P(); g.v = 7; const h = new P(); h.v = 8; const i = new P(); i.v = 9;\n\
          const j = new P(); j.v = 10;\n\
          const r = mid(a, b, c, d, e, f, g, h, i, j, n);\n\
          return r + a.v + j.v + g.v;\n\
        }\n\
        for (let r = 0; r < 4; r++) { console.log(top(2000)); }";
    // leaf: 1999000 + 55; mid adds 1 + 10 + 4 + 27 = 42; top adds 1 + 10 + 7 = 18.
    check(src, &["1999115"; 4]);
}

#[test]
fn stack_passed_float_and_mixed_arguments_are_read_back_correctly() {
    // Eleven doubles (the convention has eight float registers) plus integers, in a
    // recursion, so a wrong argument slot or a callee-pops mismatch shows as a
    // wrong sum or a crash.
    let src = "function sum(a: number, b: number, c: number, d: number, e: number, f: number,\n\
          g: number, h: number, i: number, j: number, k: number, depth: number): number {\n\
          if (depth == 0) { return a + b * 2 + c * 3 + d * 4 + e * 5 + f * 6 + g * 7 + h * 8 + i * 9 + j * 10 + k * 11; }\n\
          return sum(b, c, d, e, f, g, h, i, j, k, a + 0.5, depth - 1) + depth;\n\
        }\n\
        for (let r = 0; r < 4; r++) { console.log(sum(1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 25)); }";
    let bytes = zun_compiler::compile_with_oxc(src, true)
        .expect("compiles")
        .write();
    let plain = run_plain(&bytes);
    assert_eq!(plain.len(), 4);
    assert_eq!(run_jitted(&bytes), plain);
}

#[test]
fn a_deep_recursion_with_live_references_in_every_frame_is_walked_whole() {
    let src = "class P { v: number = 0; }\n\
        function down(p: P, q: P, depth: number): number {\n\
          if (depth == 0) { let t = 0; for (let k = 0; k < 3000; k++) { const z = new P(); z.v = k; t = t + z.v; } return t; }\n\
          const s = down(q, p, depth - 1);\n\
          return s + p.v + q.v;\n\
        }\n\
        const p = new P(); p.v = 3; const q = new P(); q.v = 4;\n\
        for (let r = 0; r < 4; r++) { console.log(down(p, q, 60)); }";
    // 3000-sum = 4498500; each of 60 frames adds 7.
    check(src, &["4498920"; 4]);
}
