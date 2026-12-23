//! Error sites from `tests/classes-errors/runtime-error-sites.ts`: what the
//! engine itself raises, and where it must not.

mod common;

use common::run_oxc;

/// Run `body` after a `probe` that prints the outcome of `f` as the fixture does.
fn probed(body: &str) -> Vec<String> {
    run_oxc(&format!(
        "function probe(f: () => any): string {{\n\
         try {{ return 'ok:' + String(f()); }} catch (e: any) {{ return e.constructor.name; }}\n\
         }}\n{body}"
    ))
}

#[test]
fn array_from_refuses_only_nullish() {
    let out = probed(
        "console.log(probe(() => Array.from(null as any)));\n\
         console.log(probe(() => Array.from(undefined as any)));\n\
         console.log(probe(() => Array.from(5 as any).length));\n\
         console.log(probe(() => Array.from(true as any).length));\n\
         console.log(probe(() => Array.from(Symbol('s') as any).length));\n\
         console.log(probe(() => Array.from(1n as any).length));",
    );
    assert_eq!(out, ["TypeError", "TypeError", "ok:0", "ok:0", "ok:0", "ok:0"]);
}

#[test]
fn a_symbol_is_refused_by_the_uri_and_escape_globals() {
    let out = probed(
        "console.log(probe(() => encodeURIComponent(Symbol('s') as any)));\n\
         console.log(probe(() => decodeURIComponent(Symbol('s') as any)));\n\
         console.log(probe(() => encodeURI(Symbol('s') as any)));\n\
         console.log(probe(() => decodeURI(Symbol('s') as any)));\n\
         console.log(probe(() => escape(Symbol('s') as any)));\n\
         console.log(probe(() => unescape(Symbol('s') as any)));\n\
         console.log(probe(() => encodeURIComponent(1 as any)));",
    );
    assert_eq!(
        out,
        ["TypeError", "TypeError", "TypeError", "TypeError", "TypeError", "TypeError", "ok:1"]
    );
}

#[test]
fn in_finds_a_symbol_key_on_a_built_in_prototype() {
    let out = probed(
        "console.log(probe(() => Symbol.iterator in ([] as any)));\n\
         console.log(probe(() => Reflect.has([] as any, Symbol.iterator)));\n\
         console.log(probe(() => Symbol.iterator in ({} as any)));\n\
         console.log(probe(() => Symbol.iterator in (Object.create(null) as any)));",
    );
    assert_eq!(out, ["ok:true", "ok:true", "ok:false", "ok:false"]);
}

#[test]
fn a_closure_parameter_default_cannot_read_a_later_parameter() {
    let out = probed(
        "{\n\
         function forward(a: any = b as any, b: any = 2): string { return String(a) + ',' + String(b); }\n\
         console.log(probe(() => forward()));\n\
         console.log(probe(() => forward(1)));\n\
         function backward(a: any = 1, b: any = a + 1): string { return a + ',' + b; }\n\
         console.log(probe(() => backward()));\n\
         }",
    );
    assert_eq!(out, ["ReferenceError", "ok:1,2", "ok:1,2"]);
}

#[test]
fn new_on_a_global_function_is_a_type_error() {
    let out = probed(
        "console.log(probe(() => new (parseInt as any)('1')));\n\
         console.log(probe(() => new (isNaN as any)(1)));\n\
         console.log(probe(() => new (NeverDeclared as any)()));",
    );
    assert_eq!(out, ["TypeError", "TypeError", "ReferenceError"]);
}

#[test]
fn a_closure_cannot_write_a_let_before_its_declaration() {
    let out = probed(
        "console.log(probe(() => {\n\
         const w = probe(() => { later = 5; return 'wrote'; });\n\
         let later = 1;\n\
         return w + '/final:' + later;\n\
         }));\n\
         console.log(probe(() => {\n\
         const set = () => { after = 5; };\n\
         let after = 1;\n\
         set();\n\
         return after;\n\
         }));",
    );
    assert_eq!(out, ["ok:ReferenceError/final:1", "ok:5"]);
}

#[test]
fn a_bound_class_constructs_and_refuses_a_call() {
    let out = probed(
        "class Klass {}\n\
         class Base { sum: number; constructor(a: number, b: number) { this.sum = a * 10 + b; } }\n\
         class Derived extends Base {}\n\
         console.log(probe(() => typeof new ((Klass as any).bind(null))()));\n\
         console.log(probe(() => (Klass as any).bind(null)()));\n\
         const D: any = (Derived as any).bind(null, 4);\n\
         console.log(probe(() => new D(2).sum));\n\
         console.log(probe(() => new D(2) instanceof Derived));\n\
         console.log(probe(() => new D(2) instanceof D));\n\
         console.log(probe(() => D.name));\n\
         console.log(probe(() => Reflect.construct(D, [3]).sum));",
    );
    assert_eq!(
        out,
        ["ok:object", "TypeError", "ok:42", "ok:true", "ok:true", "ok:bound Derived", "ok:43"]
    );
}
