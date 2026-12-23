//! Function `name` / `length` metadata: accessor names, and the two properties
//! being configurable (ECMA-262 20.2.4).

mod common;

use common::run_oxc;

#[test]
fn an_accessor_is_named_with_its_prefix_and_is_not_a_constructor() {
    let out = run_oxc(
        "const o: any = { get width(): number { return 1; }, set width(v: number) { void v; } };\n\
         const d: any = Object.getOwnPropertyDescriptor(o, 'width');\n\
         console.log(d.get.name);\n\
         console.log(d.set.name);\n\
         const getter: any = d.get;\n\
         try { new getter(); console.log('constructed'); }\n\
         catch (e: any) { console.log(e.constructor.name); }\n\
         console.log(Object.prototype.hasOwnProperty.call(getter, 'prototype'));",
    );
    assert_eq!(out, ["get width", "set width", "TypeError", "false"]);
}

#[test]
fn a_redefined_name_and_length_are_read_back() {
    let out = run_oxc(
        "function redefinable(a: number): number { return a; }\n\
         Object.defineProperty(redefinable, 'name', { value: 'given-a-new-name' });\n\
         Object.defineProperty(redefinable, 'length', { value: 7 });\n\
         console.log(redefinable.name);\n\
         console.log(redefinable.length);\n\
         function odd(): void {}\n\
         Object.defineProperty(odd, 'name', { value: 123 });\n\
         console.log(JSON.stringify([odd.name, typeof odd.name]));\n\
         function loosened(): void {}\n\
         Object.defineProperty(loosened, 'name', { value: 'start', writable: true, configurable: true });\n\
         console.log(JSON.stringify([Reflect.set(loosened, 'name', 'changed'), loosened.name]));",
    );
    assert_eq!(
        out,
        ["given-a-new-name", "7", "[123,\"number\"]", "[true,\"changed\"]"]
    );
}

#[test]
fn a_deleted_name_and_length_are_inherited() {
    let out = run_oxc(
        "function deletable(a: number): number { return a; }\n\
         console.log(Reflect.deleteProperty(deletable, 'name'));\n\
         console.log(Object.prototype.hasOwnProperty.call(deletable, 'name'));\n\
         console.log(JSON.stringify(deletable.name));\n\
         console.log(Reflect.deleteProperty(deletable, 'length'));\n\
         console.log(deletable.length);\n\
         console.log(JSON.stringify(Object.getOwnPropertyNames(deletable)));",
    );
    assert_eq!(out, ["true", "false", "\"\"", "true", "0", "[\"prototype\"]"]);
}
