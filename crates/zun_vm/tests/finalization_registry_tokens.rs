//! `FinalizationRegistry.prototype.register` unregister-token validation.
//!
//! ECMA-262 §26.2.3.2 step 5: a token that cannot be held weakly is a
//! TypeError unless it is `undefined`. An omitted token used to be synthesised
//! as `null` in sema, which made it indistinguishable from an explicit `null`
//! and forced the run time to accept both.

mod common;

use common::run_oxc;

fn register(token: &str) -> Vec<String> {
    run_oxc(&format!(
        "const fr = new FinalizationRegistry((_h: any) => {{}});\n\
         const target: any = {{}};\n\
         try {{ fr.register(target, 'held'{token}); console.log('ok'); }}\n\
         catch (e: any) {{ console.log(e.constructor.name); }}"
    ))
}

#[test]
fn a_token_that_cannot_be_held_weakly_is_rejected() {
    assert_eq!(register(", 1"), ["TypeError"]);
    assert_eq!(register(", 'tok'"), ["TypeError"]);
    assert_eq!(register(", null"), ["TypeError"]);
    assert_eq!(register(", true"), ["TypeError"]);
    assert_eq!(register(", Symbol.for('k')"), ["TypeError"]);
}

#[test]
fn an_omitted_or_undefined_token_is_accepted() {
    assert_eq!(register(""), ["ok"]);
    assert_eq!(register(", undefined"), ["ok"]);
}

#[test]
fn a_holdable_token_is_accepted() {
    assert_eq!(register(", {}"), ["ok"]);
    assert_eq!(register(", Symbol('u')"), ["ok"]);
    assert_eq!(register(", (() => {})"), ["ok"]);
}

#[test]
fn reflect_accepts_a_registry_and_a_promise_as_targets() {
    let out = run_oxc(
        "const fr = new FinalizationRegistry((_h: any) => {});\n\
         console.log(Reflect.ownKeys(fr).length);\n\
         console.log(Reflect.ownKeys(Promise.resolve(1)).length);",
    );
    assert_eq!(out, ["0", "0"]);
}
