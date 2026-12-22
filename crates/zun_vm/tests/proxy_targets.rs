//! What `new Proxy` accepts when the target's static type says nothing, and the
//! `Proxy` constructor as a value.

use zun_interp::CaptureOutput;

fn run_source(user: &str) -> Vec<String> {
    let src = zun_prelude::with_prelude(user);
    let mut diags = Vec::new();
    let ast = zun_syntax::oxc::parse_subset(&src, true)
        .unwrap_or_else(|errors| panic!("parse errors: {errors:?}"));
    let hir = zun_sema::check(&src, &ast, &mut diags);
    assert!(diags.is_empty(), "sema errors: {diags:?}");
    let bytes = zun_ilgen::lower(&hir).write();
    let mut out = CaptureOutput::default();
    zun_vm::execute_with(&bytes, &mut out).expect("program should run");
    out.lines
}

/// Proxy the `any` value `target` (declared by `setup`) and read a property
/// through the `get` trap.
fn get_through_proxy_of(setup: &str) -> Vec<String> {
    run_source(&format!(
        r#"{setup}
        const handler: any = {{ get(t: any, k: any): any {{ return "trapped:" + k; }} }};
        const p = new Proxy(target, handler);
        console.log(p.hello);"#
    ))
}

#[test]
fn proxy_over_any_function_declaration() {
    let out = get_through_proxy_of("function f() {} const target: any = f;");
    assert_eq!(out, ["trapped:hello"]);
}

#[test]
fn proxy_over_any_function_expression() {
    let out = get_through_proxy_of("const target: any = function () {};");
    assert_eq!(out, ["trapped:hello"]);
}

#[test]
fn proxy_over_any_arrow() {
    let out = get_through_proxy_of("const target: any = () => 1;");
    assert_eq!(out, ["trapped:hello"]);
}

#[test]
fn proxy_over_any_method_read_off_an_object() {
    let out = get_through_proxy_of(
        r#"const host: any = { m() { return 1; } };
        const target: any = host.m;"#,
    );
    assert_eq!(out, ["trapped:hello"]);
}

#[test]
fn proxy_over_any_bound_function() {
    let out = get_through_proxy_of("function f() {} const target: any = f.bind(null);");
    assert_eq!(out, ["trapped:hello"]);
}

#[test]
fn proxy_over_any_class_expression() {
    let out = get_through_proxy_of("const target: any = class {};");
    assert_eq!(out, ["trapped:hello"]);
}

#[test]
fn proxy_over_any_class_declaration() {
    let out = get_through_proxy_of("class C {} const target: any = C;");
    assert_eq!(out, ["trapped:hello"]);
}

#[test]
fn proxy_of_a_primitive_is_a_type_error() {
    let out = run_source(
        r#"function attempt(build: () => any): void {
            try { build(); console.log("built"); }
            catch (e: any) { console.log(e.name); }
        }
        attempt(() => new Proxy(1 as any, {}));
        attempt(() => new Proxy({}, 1 as any));
        attempt(() => new Proxy(null as any, {}));
        attempt(() => new (Proxy as any)({}));"#,
    );
    assert_eq!(out, ["TypeError", "TypeError", "TypeError", "TypeError"]);
}

#[test]
fn reflect_construct_builds_a_proxy() {
    let out = run_source(
        r#"const handler: any = { get(t: any, k: any): any { return "trapped:" + k; } };
        const p: any = Reflect.construct(Proxy as any, [{}, handler, "ignored"]);
        console.log(p.hello);
        const q: any = new (Proxy as any)({}, handler);
        console.log(q.other);"#,
    );
    assert_eq!(out, ["trapped:hello", "trapped:other"]);
}

#[test]
fn proxy_constructor_owns_revocable() {
    let out = run_source(
        r#"console.log(Object.getOwnPropertyNames(Proxy).join("|"));
        console.log(Proxy.revocable.name + "," + Proxy.revocable.length);
        try { new (Proxy.revocable as any)({}, {}); console.log("built"); }
        catch (e: any) { console.log(e.name); }"#,
    );
    assert_eq!(out, ["length|name|revocable", "revocable,2", "TypeError"]);
}

#[test]
fn revocable_as_a_value_builds_a_proxy_over_an_any_function() {
    let out = run_source(
        r#"const make: any = Proxy.revocable;
        const target: any = function () {};
        const handler: any = { get(t: any, k: any): any { return "trapped:" + k; } };
        const made: any = make(target, handler);
        console.log(made.proxy.hello);"#,
    );
    assert_eq!(out, ["trapped:hello"]);
}
