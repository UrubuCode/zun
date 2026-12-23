//! A machine-integer field refuses a value that has no representative in it.
//!
//! This was a cross-runtime conformance fixture
//! (`tests/classes/int-field-foreign-write.ts`) whose own header said it
//! "diverges by design". It did not belong there: `i32` is not a TypeScript
//! type, so Node and Bun erase the annotation and run a *different program* —
//! one with an untyped field that accepts the string. `tests/README.md`
//! excludes fixtures that cannot produce a comparable result across all three
//! runtimes, and that is exactly this case.
//!
//! The behaviour itself is deliberate and worth pinning, so it lives here:
//! widening an `i32` would change its arithmetic to doubles for the whole
//! program because of one distant `as any` write.
//!
//! It also used to abort the engine ("expected int, found Str" in
//! `Value::as_int`); the catchable refusal is what replaced that.

mod common;

use common::run_oxc;

#[test]
fn a_string_written_through_any_into_an_int_field_is_a_type_error() {
    let out = run_oxc(
        "class Counter { n: i32 = 1; }\n\
         const counter = new Counter();\n\
         try { (counter as any).n = 'text'; console.log('write=ok'); }\n\
         catch (e: any) { console.log('write!' + e.name); }\n\
         console.log('read=' + String(counter.n) + '|' + typeof counter.n);\n\
         console.log('plus=' + String(counter.n + 1));\n\
         console.log('json=' + JSON.stringify(counter));",
    );
    // The slot keeps its exact integer, and the engine stays up.
    assert_eq!(
        out,
        [
            "write!TypeError",
            "read=1|number",
            "plus=2",
            "json={\"n\":1}"
        ]
    );
}

#[test]
fn a_number_field_coerces_the_same_write_instead_of_refusing_it() {
    // The contrast that shows the refusal is a *machine-type* rule: a `number`
    // slot does not throw.
    //
    // **This is a divergence from node and Bun**, which store the string. It is
    // pinned, not endorsed: the slot takes `NaN`, so the value is neither the
    // string nor a refusal. Measured, not predicted -- an earlier note in this
    // file claimed such a field widens to `any`, and it does not.
    let out = run_oxc(
        "class Holder { n: number = 1; }\n\
         const h = new Holder();\n\
         (h as any).n = 'text';\n\
         console.log(String(h.n) + '|' + typeof h.n);",
    );
    assert_eq!(out, ["NaN|number"]);
}
