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

#[test]
fn an_array_length_value_is_coerced_or_a_range_error() {
    let out = attempt(
        "const a: any = [1, 2, 3];\n\
         console.log(t(() => Object.defineProperty(a, 'length', { value: 1.5 })));\n\
         console.log(t(() => Reflect.defineProperty(a, 'length', { value: -1 })));\n\
         console.log(a.length);\n\
         a.length = '1';\n\
         console.log(a.length, JSON.stringify(a));",
    );
    // §10.4.2.4 steps 3-5.
    assert_eq!(out, ["RangeError", "RangeError", "3", "1 [1]"]);
}

#[test]
fn a_non_writable_length_leaves_the_elements_writable() {
    let out = attempt(
        "const a: any = [0, 1];\n\
         Object.defineProperty(a, 'length', { value: 1, writable: false });\n\
         console.log(Reflect.set(a, 0, 'y'), a[0], Reflect.set(a, 1, 'x'), a.length);\n\
         console.log(t(() => a.push(9)), t(() => a.pop()), t(() => { a[3] = 1; }));\n\
         console.log(Reflect.defineProperty(a, 'length', { writable: true }));\n\
         console.log(Reflect.defineProperty(a, 'length', { value: 1, writable: false }));\n\
         console.log(Reflect.defineProperty([1], 'length', { enumerable: true }));",
    );
    assert_eq!(
        out,
        [
            "true y false 1",
            "TypeError TypeError TypeError",
            "false",
            "true",
            "false"
        ]
    );
}

#[test]
fn an_array_element_keeps_its_attributes() {
    let out = attempt(
        "const a: any = [1, 2, 3];\n\
         Object.defineProperty(a, '0', { writable: false });\n\
         console.log(Reflect.set(a, 0, 9), t(() => { a[0] = 9; }), a[0]);\n\
         Object.defineProperty(a, '1', { enumerable: false });\n\
         const seen: string[] = [];\n\
         for (const k in a) seen.push(k);\n\
         console.log(Object.keys(a).join(), seen.join(), a.join(), JSON.stringify(a), a.length);\n\
         Object.defineProperty(a, '2', { configurable: false });\n\
         console.log(Reflect.defineProperty(a, '2', { configurable: true }));\n\
         console.log(Reflect.defineProperty(a, '2', { enumerable: false }));\n\
         Object.defineProperty(a, '4', { value: 5 });\n\
         const d: any = Object.getOwnPropertyDescriptor(a, '4');\n\
         console.log([d.value, d.writable, d.enumerable, d.configurable].join('|'), a.length);",
    );
    // §10.1.6.3: an attribute a new property's descriptor omits is false.
    assert_eq!(
        out,
        [
            "false TypeError 1",
            "0,2 0,2 1,2,3 [1,2,3] 3",
            "false",
            "false",
            "5|false|false|false 5"
        ]
    );
}

#[test]
fn a_number_past_the_last_array_index_reads_a_named_property() {
    let out = attempt(
        "const a: any = [];\n\
         a[4294967295] = 'beyond';\n\
         console.log(a.length, Object.keys(a).join(), a[4294967295], a['4294967295']);",
    );
    // §10.4.2: 2^32 - 2 is the largest array index.
    assert_eq!(out, ["0 4294967295 beyond beyond"]);
}
