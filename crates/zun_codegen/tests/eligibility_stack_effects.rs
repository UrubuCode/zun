//! `producer_of` attributes each operand to the instruction that pushed it by
//! counting stack depth. A wrong stack effect for `stfld` (which leaves the stored
//! value) shifts that attribution, and an `any` operand is then taken for a typed
//! one.
mod common;
use common::*;

fn rid(module: &zun_module::Module, name: &str) -> u32 {
    module
        .tables
        .method_defs
        .iter()
        .position(|method| module.strings.get(method.name) == name)
        .unwrap_or_else(|| panic!("method `{name}` not found")) as u32
        + 1
}

fn assert_any_to_typed_param_is_declined(src: &str, method: &str) {
    let module = compile(src);
    let rid = rid(&module, method);
    let rejections = zun_codegen::method_rejections(&module, true, true);
    let why = rejections
        .get(&rid)
        .unwrap_or_else(|| panic!("`{method}` passes an `any` to a typed parameter but was accepted"));
    assert!(
        why.contains("an any value passed to a typed parameter"),
        "declined for the wrong reason: {why}"
    );
}

/// Control: with nothing between the `any` and the call the rule fires.
#[test]
fn control_any_into_a_typed_parameter_is_declined() {
    assert_any_to_typed_param_is_declined(
        "function f(a: number, b: any): number { return a; }\n\
         function h(o: any): number { return f(o.s, 1); }\n\
         function main(): number { return 0; }",
        "h",
    );
}

/// `[lddyn, ldloc, const, stfld]` leaves `[any, value]`: `stfld` pushes the value.
#[test]
fn an_any_argument_below_a_store_field_result_is_still_an_any() {
    assert_any_to_typed_param_is_declined(
        "class P { x: number = 0; }\n\
         function f(a: number, b: any): number { return a; }\n\
         function h(o: any, p: P): number { return f(o.s, p.x = 5); }\n\
         function main(): number { return 0; }",
        "h",
    );
}
