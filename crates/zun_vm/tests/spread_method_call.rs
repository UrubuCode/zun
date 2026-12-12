//! `recv.method(...args)` inside a function body, over every receiver shape.

use zun_interp::CaptureOutput;

/// Compile `src` with the prelude, serialize it, run it, and return its output.
fn run_source(src: &str) -> Vec<String> {
    let src = &zun_prelude::with_prelude(src);
    let mut diags = Vec::new();
    let ast = zun_syntax::oxc::parse_subset(src, true)
        .unwrap_or_else(|errors| panic!("parse errors: {errors:?}"));
    let hir = zun_sema::check(src, &ast, &mut diags);
    assert!(diags.is_empty(), "sema errors: {diags:?}");
    let mut out = CaptureOutput::default();
    zun_vm::execute_with(&zun_ilgen::lower(&hir).write(), &mut out).expect("program should run");
    out.lines
}

const CLASS: &str = "class K { base: number = 10;\n\
    rest(...a: any[]): number { return a.length; }\n\
    mix(a: any, b?: any, ...r: any[]): string { return this.base + \":\" + a + \":\" + b + \":\" + r.length; }\n\
    two(a: number, b: number): number { return a * 10 + b + this.base; }\n\
    fwd(...a: any[]): string { return this.mix(...a) + \"/\" + this.mix(0, ...a); }\n\
 }\n";

#[test]
fn module_level_receiver_inside_a_function() {
    let out = run_source(&format!(
        "{CLASS}const k: K = new K();\nconst sp: any[] = [1, 2, 3];\n\
         function f(): void {{ console.log(String(k.rest(...sp)), String(k.mix(...sp))); }}\n\
         f();"
    ));
    assert_eq!(out, ["3 10:1:2:1"]);
}

#[test]
fn typed_receiver_with_fixed_parameters() {
    let out = run_source(&format!(
        "{CLASS}function f(k: K, xs: any[]): void {{\n\
            console.log(String(k.two(...xs)), String(k.mix(0, ...xs)), k.fwd(7, 8, 9));\n\
         }}\n\
         f(new K(), [4, 5]);"
    ));
    assert_eq!(out, ["55 10:0:4:1 10:7:8:1/10:0:7:2"]);
}

#[test]
fn receiver_is_evaluated_once_and_overrides_are_honoured() {
    let out = run_source(
        "class B { who(a: any, b: any): string { return \"B\" + a + b; } }\n\
         class D extends B { who(a: any, b: any): string { return \"D\" + super.who(a, b); } }\n\
         let n: number = 0;\n\
         function get(): B { n = n + 1; return new D(); }\n\
         function f(xs: any[]): void { console.log(String(get().who(...xs)), n); }\n\
         f([1, 2]);",
    );
    assert_eq!(out, ["DB12 1"]);
}

#[test]
fn array_string_and_missing_method_receivers() {
    let out = run_source(
        "const arr: any[] = [5]; const s: string = \"abc\"; const o: any = {};\n\
         function f(xs: any[]): void {\n\
            arr.push(...xs);\n\
            console.log(arr.join(), arr.slice(...xs).length, s.slice(...xs));\n\
            try { o.nope(...xs); } catch (e: any) { console.log(e.name); }\n\
         }\n\
         f([1, 2]);",
    );
    assert_eq!(out, ["5,1,2 1 b", "TypeError"]);
}

/// An omitted fixed parameter ahead of a rest parameter is `undefined`.
#[test]
fn omitted_parameter_before_a_rest_is_undefined() {
    let out = run_source(
        "class K { m(a: any, c?: any, ...r: any[]): string { return typeof c + r.length; } }\n\
         const k: any = new K();\n\
         console.log(k.m(1), k.m(...[1]), k.m(1, null));",
    );
    assert_eq!(out, ["undefined0 undefined0 object0"]);
}
