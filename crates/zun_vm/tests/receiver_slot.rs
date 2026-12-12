//! A function that reads `this` has a hidden receiver slot. Every way of
//! calling it must fill that slot, never with the first real argument.

use zun_interp::CaptureOutput;

/// Compile `src` to a module, serialize it, run it, and return output lines.
fn run_source(src: &str) -> Vec<String> {
    let mut diags = Vec::new();
    let ast = zun_syntax::oxc::parse_subset(src, true)
        .unwrap_or_else(|errors| panic!("parse errors: {errors:?}"));
    let hir = zun_sema::check(src, &ast, &mut diags);
    assert!(diags.is_empty(), "sema errors: {diags:?}");
    let module = zun_ilgen::lower(&hir);
    let bytes = module.write();
    let mut out = CaptureOutput::default();
    zun_vm::execute_with(&bytes, &mut out).expect("program should run");
    out.lines
}

const DECL: &str = "function decl(a?: any, b?: any): any {\n\
    return String(a) + \"|\" + String(b) + \"|\" + String(this === undefined);\n\
 }\n";

fn run_with_decl(body: &str) -> Vec<String> {
    run_source(&format!("{DECL}function main() {{\n{body}\n}}"))
}

#[test]
fn declaration_called_by_value_keeps_its_arguments() {
    let out = run_with_decl(
        "let v: any = decl;\n\
         let xs: any[] = [1, 2];\n\
         print(String(decl(1, 2)));\n\
         print(String(v(1, 2)));\n\
         print(String(v(...xs)));\n\
         print(String(v.call(undefined, 1, 2)));\n\
         print(String(v.apply(undefined, xs)));\n\
         print(String(v.bind(undefined)(1, 2)));",
    );
    assert_eq!(out, vec!["1|2|true"; 6]);
}

#[test]
fn typed_spread_call_passes_one_receiver_only() {
    let out = run_with_decl(
        "let xs: any[] = [1, 2];\n\
         let f = decl;\n\
         print(String(decl(...xs)));\n\
         print(String(f(...xs)));",
    );
    assert_eq!(out, ["1|2|true", "1|2|true"]);
}

#[test]
fn declaration_stored_on_an_object_receives_the_object() {
    let out = run_source(
        "function meth(a?: any, b?: any): any {\n\
            return String(this.tag) + \"|\" + String(a) + \"|\" + String(b);\n\
         }\n\
         function main() {\n\
            let m: any = { tag: \"M\" };\n\
            m.f = meth;\n\
            print(String(m.f(1, 2)));\n\
         }",
    );
    assert_eq!(out, ["M|1|2"]);
}

#[test]
fn array_callbacks_that_read_this_receive_the_element_first() {
    let out = run_with_decl(
        "let v: any = decl;\n\
         let ex: any = function (a: any, i: any): any { return a + \":\" + i + \":\" + (this === undefined); };\n\
         let xs: any[] = [\"A\", \"B\"];\n\
         print(xs.map(v).join());\n\
         print(xs.map(ex).join());\n\
         xs.forEach(function (a: any, i: any) { print(String(a + \":\" + i + \":\" + (this === undefined))); });",
    );
    assert_eq!(out, ["A|0|true,B|1|true", "A:0:true,B:1:true", "A:0:true", "B:1:true"]);
}

#[test]
fn rest_callbacks_receive_every_argument() {
    let out = run_source(
        "function rest(...a: any[]): any { return a.length; }\n\
         class C { tag: string = \"c\"; log(...a: any[]): void { print(String(this.tag + a.length)); } }\n\
         function main() {\n\
            let xs: any[] = [5, 6];\n\
            let r: any = rest;\n\
            print(xs.map(r).join());\n\
            let t: any = function (...a: any[]): any { let me: any = this; return a.length; };\n\
            print(xs.map(t).join());\n\
            let c = new C();\n\
            let g: any = (c.log as any).bind(c);\n\
            xs.forEach(g);\n\
         }",
    );
    assert_eq!(out, ["3,3", "3,3", "c3", "c3"]);
}

#[test]
fn host_callbacks_that_read_this_receive_their_arguments() {
    let out = run_source(
        "function main() {\n\
            let f: any = function (x: any): any { let t: any = this; print(String(\"got \" + x)); };\n\
            let r: any = function (...a: any[]): any { let t: any = this; print(String(\"rest \" + a.length + \" \" + a[0])); };\n\
            Promise.resolve(1).then(f);\n\
            Promise.resolve(2).then(r);\n\
            setTimeout(f, 0, 3);\n\
         }",
    );
    assert_eq!(out, ["got 1", "rest 1 2", "got 3"]);
}

#[test]
fn json_callbacks_receive_the_holder() {
    let out = run_source(&zun_prelude::with_prelude(
        "function replacer(k: any, v: any): any { return k === \"a\" ? this.b : v; }\n\
         function main() {\n\
            print(String(JSON.stringify({ a: 1, b: 2 }, replacer)));\n\
         }",
    ));
    assert_eq!(out, ["{\"a\":2,\"b\":2}"]);
}

/// A callee that answers a function: boxing the result into `any` used to drop
/// the callable and hand back `undefined`.
#[test]
fn call_and_apply_return_a_function_result() {
    let out = run_source(
        "function main() {\n\
            let h: any = function (): any { return function (): any { return 7; }; };\n\
            let o: any = { h: h };\n\
            print(typeof h());\n\
            print(typeof h.call({}));\n\
            print(typeof h.apply({}, []));\n\
            print(typeof o.h());\n\
            print(String(h.call({})()));\n\
         }",
    );
    assert_eq!(out, ["function", "function", "function", "function", "7"]);
}

/// The receiver must not be inferred from how many arguments were passed.
#[test]
fn a_missing_argument_is_not_replaced_by_the_receiver() {
    let out = run_source(&zun_prelude::with_prelude(
        "function pair(e?: any, r?: any): any { return String(e) + \",\" + String(r); }\n\
         function main() {\n\
            let f: any = (e: any, r: any) => String(e) + \",\" + String(r);\n\
            let d: any = pair;\n\
            print(String(Reflect.apply(f, undefined, [\"E\"])));\n\
            print(String(Reflect.apply(f, { q: 1 }, [\"E\"])));\n\
            print(String(Reflect.apply(d, { q: 1 }, [\"E\"])));\n\
            print(String(f.apply({ q: 1 }, [\"E\"])));\n\
            print(String(f.bind({ q: 1 })(\"E\")));\n\
            print(String(f.bind({ q: 1 }, \"E\")()));\n\
         }",
    ));
    assert_eq!(out, vec!["E,undefined"; 6]);
}

#[test]
fn typeof_this_is_read_at_run_time() {
    let out = run_source(
        "function main() {\n\
            let f: any = function (): any { return typeof this; };\n\
            print(String(f()));\n\
            print(String(f.call(\"s\")));\n\
            print(String(f.call({})));\n\
         }",
    );
    assert_eq!(out, ["undefined", "string", "object"]);
}
