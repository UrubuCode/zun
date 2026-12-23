//! A boxed string reaching a native intrinsic renders as its text.
//!
//! `to_native_arg` can only lend text it does not have to fetch from the heap,
//! so a `Value::Any` carrying a string used to arrive at the intrinsic as an
//! opaque carrier and print as `[any:String]`. The arguments are now owned by
//! the caller before the borrow is taken.

use zun_interp::CaptureOutput;

fn run(user: &str) -> Vec<String> {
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

#[test]
fn print_renders_a_concatenation_that_went_through_any() {
    let out = run(r#"function main() {
        print("x" + true);
        print("n=" + 1);
        print(true + "y");
    }"#);
    assert_eq!(out, vec!["xtrue", "n=1", "truey"]);
}

#[test]
fn print_renders_a_string_held_in_an_any_local() {
    let out = run(r#"function main() {
        let boxed: any = "hello";
        print(boxed);
    }"#);
    assert_eq!(out, vec!["hello"]);
}

#[test]
fn a_boxed_string_still_reaches_a_string_intrinsic() {
    let out = run(r#"function main() {
        let boxed: any = "hello";
        print(("" + boxed).length);
    }"#);
    assert_eq!(out, vec!["5"]);
}
