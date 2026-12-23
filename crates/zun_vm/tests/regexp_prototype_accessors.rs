//! `RegExp.prototype` accessors (§22.2.6).
//!
//! They did not exist: instance reads of `flags`, `source` and the eight flag
//! properties worked only because the member-read path intercepts them on a
//! real regex object, so `getOwnPropertyDescriptor(RegExp.prototype, "flags")`
//! answered `undefined` and anything reflective over them failed.

mod common;

use common::run_oxc;

#[test]
fn every_flag_is_an_accessor_on_the_prototype() {
    let out = run_oxc(
        "const names = ['flags', 'source', 'hasIndices', 'global', 'ignoreCase',\n\
           'multiline', 'dotAll', 'unicode', 'unicodeSets', 'sticky'];\n\
         console.log(names.map((n: string) => {\n\
           const d: any = Object.getOwnPropertyDescriptor(RegExp.prototype, n);\n\
           return d ? (typeof d.get) + (d.set === undefined ? '' : '+set') : 'absent';\n\
         }).join(','));\n\
         const d: any = Object.getOwnPropertyDescriptor(RegExp.prototype, 'flags');\n\
         console.log([d.get.name, d.get.length, d.enumerable, d.configurable].join('|'));",
    );
    assert_eq!(
        out,
        [
            "function,function,function,function,function,function,function,function,function,function",
            "get flags|0|false|true"
        ]
    );
}

#[test]
fn the_accessors_read_a_real_regex() {
    let out = run_oxc(
        "console.log(/ab/gimsy.flags);\n\
         console.log(/a\\d/gi.source);\n\
         console.log([/a+/.global, /a+/g.global, /a/v.unicodeSets, /a/d.hasIndices].join(','));",
    );
    assert_eq!(out, ["gimsy", "a\\d", "false,true,true,true"]);
}

#[test]
fn the_flags_getter_is_generic() {
    // §22.2.6.4 reads the eight flag properties off `this` with Get and
    // ToBoolean, so any object works.
    let out = run_oxc(
        "const d: any = Object.getOwnPropertyDescriptor(RegExp.prototype, 'flags');\n\
         console.log(String(d.get.call({ global: true, sticky: true })));\n\
         console.log(String(d.get.call({ hasIndices: 1, dotAll: 'yes', unicode: {} })));\n\
         console.log(JSON.stringify(d.get.call({})));",
    );
    assert_eq!(out, ["gy", "dsu", "\"\""]);
}

#[test]
fn the_prototype_itself_answers_the_specified_defaults() {
    let out = run_oxc(
        "console.log(String((RegExp.prototype as any).source));\n\
         console.log(String((RegExp.prototype as any).global));\n\
         console.log(String((RegExp.prototype as any).flags));",
    );
    // §22.2.6.13 gives `(?:)`; RegExpHasFlag gives `undefined`; `flags` is
    // generic and so reads all-undefined to "".
    assert_eq!(out, ["(?:)", "undefined", ""]);
}

#[test]
fn a_foreign_receiver_throws() {
    let out = run_oxc(
        "const get = (n: string) => (Object.getOwnPropertyDescriptor(RegExp.prototype, n) as any).get;\n\
         for (const [n, r] of [['global', 1], ['source', {}], ['sticky', 'x']] as any[]) {\n\
           try { get(n).call(r); console.log('no-throw'); }\n\
           catch (e: any) { console.log(e.constructor.name); }\n\
         }",
    );
    assert_eq!(out, ["TypeError"; 3]);
}
