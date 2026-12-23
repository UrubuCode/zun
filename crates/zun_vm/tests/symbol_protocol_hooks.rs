//! Well-known symbols as protocol hooks: `Symbol.species` validation, iterator
//! hook errors, `IsRegExp`, the `RegExp` symbol methods and
//! `Symbol.unscopables`. Expected lines are Node's output.

mod common;

use common::run_oxc;

// §10.4.2.3 ArraySpeciesCreate: @@species that is neither nullish nor a
// constructor is a TypeError, for a class that is a run-time value too.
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

// §22.1.3 / §22.2.6: inherited @@match, the uncoerced receiver, overrides on a
// regexp, and the names of the RegExp symbol methods.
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

// A computed-key class member writes module bindings like any method does.
#[test]
fn a_static_symbol_getter_writes_the_module_binding_the_module_reads() {
    let out = run_oxc(
        r#"let calls = 0;
        class RegSub extends RegExp {
            static get [Symbol.species]() { calls++; return RegExp; }
        }
        console.log("a1b2c".split(new RegSub("\\d", "") as any).join(","));
        console.log(calls > 0);"#,
    );
    assert_eq!(out, ["a,b,c", "true"]);
}
