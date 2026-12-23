//! `Object.defineProperty` on a function or a built-in constructor validates
//! against the property the engine actually serves.
//!
//! Those targets keep their own properties in an expando bag, and
//! `defineProperty` swapped the target for that bag before validating. A
//! metadata-served property (a function's `name`, a constructor's well-known
//! symbol) is in no bag, so validation took the "new property" branch — whose
//! defaults are all-false — and the define silently succeeded.

mod common;

use common::run_oxc;

fn attempt(body: &str) -> Vec<String> {
    run_oxc(&format!(
        "function t(f: any): string {{\n\
         try {{ f(); return 'ok'; }} catch (e: any) {{ return e.constructor.name; }}\n\
         }}\n{body}"
    ))
}

#[test]
fn a_well_known_symbol_cannot_be_redefined_to_another_value() {
    let out = attempt(
        "console.log(t(() => Object.defineProperty(Symbol, 'iterator', { value: 1 })));\n\
         console.log(Symbol.iterator.toString());\n\
         console.log(t(() => Object.defineProperty(Symbol, 'iterator', { value: Symbol.iterator })));",
    );
    // §20.4.2: a well-known symbol is non-writable and non-configurable, so
    // only a same-value redefinition is allowed. Planting `1` used to succeed
    // and made the *second* call throw.
    assert_eq!(
        out,
        ["TypeError", "Symbol(Symbol.iterator)", "ok"]
    );
}

#[test]
fn a_function_name_keeps_its_specified_attributes() {
    let out = attempt(
        "function f(a: any, b: any) { return a; }\n\
         console.log(t(() => Object.defineProperty(f, 'name', { value: 'x' })));\n\
         const d: any = Object.getOwnPropertyDescriptor(f, 'name');\n\
         console.log([d.writable, d.enumerable, d.configurable].join('|'));",
    );
    // §20.2.4.2: `{writable: false, enumerable: false, configurable: true}`.
    // The redefinition is allowed because it is configurable; what used to be
    // wrong is that the bag reported it as a brand-new all-false property.
    assert_eq!(out, ["ok", "false|false|true"]);
}

#[test]
fn an_ordinary_object_is_unaffected() {
    let out = attempt(
        "const o: any = {};\n\
         console.log(t(() => Object.defineProperty(o, 'k', { value: 1 })));\n\
         const d: any = Object.getOwnPropertyDescriptor(o, 'k');\n\
         console.log([d.value, d.writable, d.enumerable, d.configurable].join('|'));\n\
         console.log(t(() => Object.defineProperty(o, 'k', { value: 2 })));",
    );
    // An absent field still defaults to false, and a non-configurable
    // property still refuses a different value.
    assert_eq!(out, ["ok", "1|false|false|false", "TypeError"]);
}
