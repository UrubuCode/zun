//! `at async f` in `Error.stack`: the functions that await the one that threw.

use zun_interp::CaptureOutput;

#[test]
fn a_stack_names_the_functions_that_wait() {
    let src = r#"
        async function inner(): Promise<any> { await null; throw new Error("boom"); }
        async function outer(): Promise<any> { await inner(); }
        class K { async m() { await Promise.all([null, outer()]); } }
        const show = (e: any) => console.log(String(e.stack).split("\n").slice(1)
            .map((line) => line.trim().replace(/ \(<anonymous>.*/, "")).join("|"));
        async function twice() {
            const shared = outer(); shared.catch(() => {});
            try { await shared; } catch (e) { show(e); }
        }
        new K().m().catch(show).then(twice);
    "#;
    let src = &zun_prelude::with_prelude(src);
    let mut diags = Vec::new();
    let ast = zun_syntax::oxc::parse_subset(src, true).expect("parses");
    let hir = zun_sema::check(src, &ast, &mut diags);
    assert!(diags.is_empty(), "sema errors: {diags:?}");
    let mut out = CaptureOutput::default();
    zun_vm::execute_with(&zun_ilgen::lower(&hir).write(), &mut out).expect("runs");
    assert_eq!(
        out.lines,
        [
            "at inner|at async outer|at async Promise.all (index 1)|at async K.m",
            // Two reactions wait for `shared`: neither is the one that called.
            "at inner|at async outer",
        ]
    );
}
