//! Well-known symbols as protocol hooks: `Symbol.species` validation, iterator
//! hook errors, `IsRegExp`, the `RegExp` symbol methods and
//! `Symbol.unscopables`. Expected lines are Node's output.

mod common;

use common::run_oxc;

// §7.3.24 SpeciesConstructor must throw a TypeError when @@species is neither
// nullish nor a constructor; Zun silently uses Array. The expectation below is
// Node's and is correct -- the behaviour is simply not implemented, so this test
// is the specification of that gap, not an outdated assertion.
#[ignore = "@@species is not validated yet; see the comment above"]
#[test]
fn species_must_be_a_constructor() {
    let out = run_oxc(
        r#"function species(value: any): string {
            class Custom extends Array<number> {
                static get [Symbol.species]() { return value; }
            }
            try {
                const r = (Custom.from([1, 2]) as any).map((x: number) => x);
                return r instanceof Custom ? "Custom" : "Array";
            } catch (e: any) { return e.constructor.name; }
        }
        console.log([species(undefined), species(null), species(42), species({}),
            species(() => 1), species(Map)].join(","));"#,
    );
    assert_eq!(out, ["Array,Array,TypeError,TypeError,TypeError,TypeError"]);
}

#[test]
fn iterator_hook_is_read_once_and_its_errors_propagate() {
    let out = run_oxc(
        r#"function hooked(consume: (v: any) => any, hook: any): string {
            const o: any = { length: 1, 0: "a" };
            Object.defineProperty(o, Symbol.iterator, hook);
            try { return String(consume(o)); } catch (e: any) { return e.constructor.name; }
        }
        const thrower = { get() { throw new RangeError("g"); } };
        console.log(hooked((v) => Array.from(v), { value: null }));
        console.log(hooked((v) => Array.from(v), thrower));
        console.log(hooked((v) => Object.fromEntries(v), thrower));
        const m: any = new Map([["a", 1]]);
        m[Symbol.iterator] = undefined;
        try { console.log([...m].length); } catch (e: any) { console.log(e.constructor.name); }
        delete m[Symbol.iterator];
        console.log([...m].length);"#,
    );
    assert_eq!(out, ["a", "RangeError", "RangeError", "TypeError", "1"]);
}

// Pins the §22.2.6 RegExp symbol-method behaviour for an inherited override
// and an uncoerced receiver. Node's output; not yet matched by Zun.
#[ignore = "inherited RegExp symbol-method overrides are not honoured yet"]
#[test]
fn regexp_hooks_honour_inheritance_overrides_and_the_receiver() {
    let out = run_oxc(
        r#"try { console.log("abc".includes(Object.create({ [Symbol.match]: true }))); }
        catch (e: any) { console.log(e.constructor.name); }
        const hook: any = {
            [Symbol.replace](s: any) { return typeof s; },
            [Symbol.search](s: any) { return typeof s; },
        };
        console.log(String.prototype.replace.call(1 as any, hook, "x") + ","
            + String.prototype.search.call(1 as any, hook));
        const shadow: any = /-/g;
        shadow[Symbol.replace] = function () { return "R"; };
        shadow[Symbol.search] = function () { return -9; };
        console.log("a-b".replace(shadow, "+") + "," + "a-b".replaceAll(shadow, "+") + ","
            + "a-b".search(shadow));
        for (const s of [Symbol.match, Symbol.matchAll, Symbol.replace, Symbol.search, Symbol.split]) {
            const f: any = (RegExp.prototype as any)[s];
            console.log(f.name + ":" + f.length);
        }"#,
    );
    assert_eq!(
        out,
        [
            "TypeError",
            "number,number",
            "R,R,-9",
            "[Symbol.match]:1",
            "[Symbol.matchAll]:1",
            "[Symbol.replace]:2",
            "[Symbol.search]:1",
            "[Symbol.split]:2",
        ]
    );
}

#[test]
fn arrays_and_array_subclasses_inherit_unscopables() {
    let out = run_oxc(
        r#"const u: any = (Array.prototype as any)[Symbol.unscopables];
        class SubArr extends Array<number> {}
        console.log((([] as any)[Symbol.unscopables] === u) + ","
            + ((SubArr.prototype as any)[Symbol.unscopables] === u));"#,
    );
    assert_eq!(out, ["true,true"]);
}
