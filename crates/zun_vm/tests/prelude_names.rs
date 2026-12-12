//! The prelude is compiled with the program, but the names of its functions
//! are its own: a program may declare a variable or a function called `max`
//! without meeting the prelude's, and without changing what the prelude calls.

use zun_interp::CaptureOutput;

fn run_source(src: &str) -> Vec<String> {
    let src = &zun_prelude::with_prelude(src);
    let mut diags = Vec::new();
    let ast = zun_syntax::oxc::parse_subset(src, true).expect("parses");
    let hir = zun_sema::check(src, &ast, &mut diags);
    assert!(diags.is_empty(), "sema errors: {diags:?}");
    let mut out = CaptureOutput::default();
    zun_vm::execute_with(&zun_ilgen::lower(&hir).write(), &mut out).expect("program should run");
    out.lines
}

/// The plain (not `__zun…`) functions the prelude declares.
fn prelude_functions() -> Vec<String> {
    let combined = zun_prelude::with_prelude("");
    combined
        .lines()
        .filter_map(|line| line.strip_prefix("function "))
        .filter_map(|rest| rest.split(['(', '<']).next())
        .map(|name| name.trim().to_string())
        .filter(|name| !name.starts_with("__"))
        .collect()
}

#[test]
fn a_top_level_constant_hides_the_prelude_function() {
    let names = prelude_functions();
    assert!(names.iter().any(|name| name == "max"), "{names:?}");
    for name in names {
        let out = run_source(&format!(
            "const {name} = 3; function go() {{ return {name} + 1; }} \
             console.log(go(), {name}, (() => {name} * 2)());"
        ));
        assert_eq!(out, ["4 3 6"], "`{name}`");
    }
}

#[test]
fn a_function_hides_the_prelude_function() {
    for name in prelude_functions() {
        let out = run_source(&format!(
            "function {name}(a: any) {{ return \"u\" + a; }} \
             const g = () => {name}(2); console.log({name}(1), g());"
        ));
        assert_eq!(out, ["u1 u2"], "`{name}`");
    }
}

/// Built-ins the checker lowers by name (`LOWERED_BY_NAME` in `zun_sema`).
const LOWERED_BY_NAME: [&str; 12] = [
    "Array", "Atomics", "BigInt", "FinalizationRegistry", "JSON", "Map", "RegExp", "Set",
    "WeakMap", "WeakRef", "WeakSet", "crypto",
];

#[test]
fn a_class_hides_the_prelude_class() {
    let combined = zun_prelude::with_prelude("");
    let names: Vec<&str> = combined
        .lines()
        .filter_map(|line| line.strip_prefix("class "))
        .filter_map(|rest| rest.split([' ', '<', '{']).next())
        .filter(|name| !name.starts_with("__") && !LOWERED_BY_NAME.contains(name))
        .collect();
    assert!(names.contains(&"Event"), "{names:?}");
    for name in names {
        let out = run_source(&format!(
            "class {name} {{ zz = 4; hi() {{ return this.zz; }} }} \
             function go() {{ return new {name}().hi(); }} console.log(go(), new {name}().zz); \
             try {{ (undefined as any).q; }} catch (e: any) {{ console.log(e.name); }}"
        ));
        assert_eq!(out, ["4 4", "TypeError"], "`{name}`");
    }
}

#[test]
fn a_class_named_like_an_intrinsic_is_refused() {
    // `class Array` is how a program adds methods to arrays.
    for name in LOWERED_BY_NAME.into_iter().filter(|name| *name != "Array") {
        let src = zun_prelude::with_prelude(&format!("class {name} {{ zz = 4; }}"));
        let mut diags = Vec::new();
        let ast = zun_syntax::oxc::parse_subset(&src, true).expect("parses");
        zun_sema::check(&src, &ast, &mut diags);
        assert!(
            diags.iter().any(|d| d.message.contains("is not supported")),
            "`{name}`: {diags:?}"
        );
    }
}
