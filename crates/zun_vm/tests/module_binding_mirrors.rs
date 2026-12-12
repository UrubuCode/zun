//! A top-level binding is mirrored to the realm store only when the program's
//! own functions can see it. Sharing its name with a local of some prelude
//! function must not cost it a store per assignment.

/// The disassembly-level HIR of `<main>` for `src` compiled with the prelude.
fn main_hir(src: &str) -> String {
    let src = &zun_prelude::with_prelude(src);
    let mut diags = Vec::new();
    let ast = zun_syntax::oxc::parse_subset(src, true).expect("parses");
    let hir = zun_sema::check(src, &ast, &mut diags);
    assert!(diags.is_empty(), "sema errors: {diags:?}");
    let main = hir
        .functions
        .iter()
        .find(|function| function.name == "<main>")
        .expect("module body");
    format!("{:?}", main.body)
}

/// `sum`, `i`, `count` and `out` are all locals of prelude functions.
#[test]
fn a_name_the_prelude_uses_locally_is_not_mirrored() {
    for name in ["sum", "count", "out", "result"] {
        let hir = main_hir(&format!(
            "let {name} = 0; for (let k = 0; k < 3; k++) {{ {name} = {name} + k; }}"
        ));
        assert!(
            !hir.contains(&format!("String(\"{name}\")")),
            "`{name}` is stored by name: {hir}"
        );
    }
}

#[test]
fn a_name_the_program_reads_in_a_function_is_mirrored() {
    let hir = main_hir("let sum = 0; function show() { return sum; } sum = 1; show();");
    assert!(hir.contains("String(\"sum\")"), "{hir}");
}
