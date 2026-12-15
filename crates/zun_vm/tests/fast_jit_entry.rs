//! The interpreter-to-compiled-code entry answers the same with the fast per-rid
//! record on and off, for every argument shape it marshals. Run this file with and
//! without `ZUN_NO_FAST_JIT_ENTRY=1` (read once at hook construction): both pass.
//!
//! The programs call a hot function through a function value so each call crosses
//! the boundary from Tier 0, which is the path the record serves. A method whose
//! translation is refused is called alongside, repeatedly, to pin that a failed
//! compile never leaves an entry that is later jumped to.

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
    assert_eq!(run_plain(&bytes), expected, "tier 0");
    assert_eq!(run_jitted(&bytes), expected, "jit");
}

#[test]
fn a_scalar_function_called_through_a_value() {
    check(
        "function inc(x: number): number { return x + 1; }\n\
         const f = inc; let s = 0;\n\
         for (let i = 0; i < 200; i = i + 1) { s = s + f(i); }\n\
         console.log(s);",
        &["20100"],
    );
}

#[test]
fn object_arguments_and_results_cross_the_boundary() {
    check(
        "class P { v: number = 0; }\n\
         function bump(p: P, by: number): P { const q = new P(); q.v = p.v + by; return q; }\n\
         const f = bump; let p = new P();\n\
         for (let i = 0; i < 300; i = i + 1) { p = f(p, 1); }\n\
         console.log(p.v);",
        &["300"],
    );
}

#[test]
fn a_closure_environment_is_an_object_argument() {
    check(
        "function mk(k: number): (x: number) => number { return (x: number) => x + k; }\n\
         let s = 0;\n\
         for (let i = 0; i < 300; i = i + 1) { s = s + mk(i)(1); }\n\
         console.log(s);",
        &["45150"],
    );
}

#[test]
fn a_string_and_a_bool_argument_cross_the_boundary() {
    check(
        "function pick(flag: boolean, s: string): string { return flag ? s : \"no\"; }\n\
         const f = pick; let n = 0;\n\
         for (let i = 0; i < 300; i = i + 1) { if (f(i % 2 === 0, \"yes\") === \"yes\") { n = n + 1; } }\n\
         console.log(n);",
        &["150"],
    );
}

#[test]
fn a_method_whose_translation_is_refused_keeps_answering_correctly() {
    // `pick` takes a defaulted number after a nullable class reference: the backend
    // refuses the body, so it must stay interpreted however hot it gets, while
    // `plain` (which compiles) is interleaved with it.
    check(
        "class Cell { v: number = 0; }\n\
         function pick(l: Cell | null, d: number = 2.0): number { if (l === null) { return d; } return l.v; }\n\
         function plain(x: number): number { return x * 2; }\n\
         const g = pick; const h = plain;\n\
         let s = 0;\n\
         for (let i = 0; i < 300; i = i + 1) { s = s + g(null) + h(i); }\n\
         console.log(s);",
        &["90300"],
    );
}
