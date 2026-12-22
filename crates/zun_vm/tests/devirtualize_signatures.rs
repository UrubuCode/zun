//! `zun_sema::devirtualize` may only rewrite a `callvirt` to a `call` when the
//! override's signature matches the statically resolved method's.
//!
//! `callvirt` adapts arity at run time; `call` does not, and the verifier pops
//! exactly the callee's parameter count. Devirtualising `base.a(x)` to an
//! override declared `a(x, y?)` therefore leaves the site one operand short
//! and the method fails verification with `StackUnderflow` instead of merely
//! running slower. That shipped in `3e4eaa8e` and
//! `tests/classes/overrides-with-other-parameters` caught it.

use zun_interp::CaptureOutput;

fn run(src: &str) -> Vec<String> {
    let mut diags = Vec::new();
    let ast = zun_syntax::oxc::parse_subset(src, true)
        .unwrap_or_else(|errors| panic!("parse errors: {errors:?}"));
    let hir = zun_sema::check(src, &ast, &mut diags);
    assert!(diags.is_empty(), "sema errors: {diags:?}");
    let module = zun_ilgen::lower(&hir);
    let loaded = zun_vm::load(&module.write()).unwrap();
    let mut out = CaptureOutput::default();
    zun_interp::run_with(&loaded, &mut out, None).unwrap();
    out.lines
}

#[test]
fn an_override_that_adds_an_optional_parameter_stays_virtual() {
    let src = "class A { a(x: number): number { return x; } }\n\
               class B extends A { a(x: number, y?: number): number { return x + (y ?? 0); } }\n\
               function main() { const y: A = new B(); print(y.a(1)); }";
    assert_eq!(run(src), ["1"]);
}

#[test]
fn an_override_that_takes_fewer_parameters_stays_virtual() {
    let src = "class A { a(x: number, y: number): number { return x + y; } }\n\
               class B extends A { a(x: number): number { return x; } }\n\
               function main() { const y: A = new B(); print(y.a(1, 2)); }";
    assert_eq!(run(src), ["1"]);
}

#[test]
fn an_override_with_a_different_parameter_type_stays_virtual() {
    let src = "class A { a(x: number): string { return \"n\"; } }\n\
               class B extends A { a(x: any): string { return \"a\"; } }\n\
               function main() { const y: A = new B(); print(y.a(1)); }";
    assert_eq!(run(src), ["a"]);
}

#[test]
fn an_override_with_the_same_signature_is_still_devirtualised() {
    // The case the pass exists for must keep working.
    let src = "class A { a(x: number): number { return x; } }\n\
               class B extends A { a(x: number): number { return x + 1; } }\n\
               function main() { const y: A = new B(); print(y.a(1)); }";
    assert_eq!(run(src), ["2"]);
}

#[test]
fn a_class_with_no_override_is_still_devirtualised() {
    let src = "class A { a(x: number): number { return x * 3; } }\n\
               function main() { const y: A = new A(); print(y.a(2)); }";
    assert_eq!(run(src), ["6"]);
}
