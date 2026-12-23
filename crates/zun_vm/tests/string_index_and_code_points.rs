//! Canonical string indices, `String.fromCodePoint` range checking, and the
//! attributes of an iterator prototype's `@@toStringTag`.

mod common;

use common::run_oxc;

#[test]
fn only_a_canonical_numeric_string_indexes_a_string() {
    let out = run_oxc(
        "const s: any = 'hello';\n\
         console.log(JSON.stringify([s['1'], s['01'], s['+1'], s['1.0'], s[' 1'], s['-0']]));",
    );
    // §10.4.3.5 goes through CanonicalNumericIndexString. Rust's integer parse
    // also accepts "01" and "+1", so `"hello"["01"]` used to answer "e".
    assert_eq!(out, ["[\"e\",null,null,null,null,null]"]);
}

#[test]
fn from_code_point_refuses_a_non_integral_code() {
    let out = run_oxc(
        "const t = (f: any) => { try { return String(f()); } catch (e: any) { return e.constructor.name; } };\n\
         console.log([t(() => String.fromCodePoint(1.5)), t(() => String.fromCodePoint(NaN)),\n\
           t(() => String.fromCodePoint(-1)), t(() => String.fromCodePoint(Infinity)),\n\
           t(() => String.fromCodePoint(0x110000))].join(','));\n\
         console.log(String.fromCodePoint(65) + ',' + String.fromCodePoint(0x1F600).length);",
    );
    // §22.1.2.2 throws RangeError unless the code is an integral Number in
    // range. Narrowing to U32 in sema truncated 1.5 to 1 first.
    assert_eq!(
        out,
        [
            "RangeError,RangeError,RangeError,RangeError,RangeError",
            "A,2"
        ]
    );
}

#[test]
fn from_char_code_still_truncates() {
    // §22.1.2.1 is ToUint16, so the truncation that `fromCodePoint` must not
    // do is exactly what `fromCharCode` must.
    let out = run_oxc("console.log(String.fromCharCode(65.9) + ',' + String.fromCharCode(65536 + 65));");
    assert_eq!(out, ["A,A"]);
}

#[test]
fn an_iterator_prototypes_tag_is_not_writable() {
    let out = run_oxc(
        "const show = (it: any) => {\n\
           const d: any = Object.getOwnPropertyDescriptor(Object.getPrototypeOf(it), Symbol.toStringTag);\n\
           return d.value + '/' + d.writable + '/' + d.enumerable + '/' + d.configurable;\n\
         };\n\
         console.log(show(''[Symbol.iterator]()));\n\
         console.log(show([][Symbol.iterator]()));\n\
         console.log(show(new Map()[Symbol.iterator]()));\n\
         console.log(show(new Set()[Symbol.iterator]()));",
    );
    // e.g. §22.1.5.1.2: `{writable: false, enumerable: false, configurable: true}`.
    assert_eq!(
        out,
        [
            "String Iterator/false/false/true",
            "Array Iterator/false/false/true",
            "Map Iterator/false/false/true",
            "Set Iterator/false/false/true"
        ]
    );
}
