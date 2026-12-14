//! A program's own object is never the engine's function box.
//!
//! A callable has no `Any` tag, so every function that rides an `Any` lane (an
//! array element, a dynamic call argument, a `Set`/`Map` entry) is wrapped in a
//! hidden dynamic object. That box used to be marked by the string property
//! `__boxedFn`, and the canonical cell by `"\0fn"`, and every reader treated
//! anything carrying one as the function it held. Measured against node v25.9.0
//! on the pre-change binary:
//!
//! ```text
//!   const o: any = {}; o.__boxedFn = function () { return 1; };
//!   typeof o                       Zun "function"   node "object"
//!
//!   class K { v: number = 1 } const k: any = new K();
//!   k.__boxedFn = function () {}; k.v    Zun undefined   node 1
//!
//!   faux["\u0000fn"] = () => 7; wm.set(key, faux);
//!   wm.get(key) === faux           Zun false        node true
//! ```
//!
//! Ordinary JavaScript: no cast, no exotic receiver. The NUL prefix on the
//! canonical key bought nothing, since JS has computed keys and no string is
//! unreachable. The callable now lives in a nameless internal slot on
//! `DynamicObject` (`boxed_function`), which no program can produce, with a
//! second slot (`canonical_cell`) keeping the identity cell apart from the
//! boxes an array or a call mints per value.
//!
//! The boxing path itself is exercised here too: a marker the readers never
//! find would pass every corruption check by never boxing at all.

mod common;
use common::*;

#[test]
fn a_plain_object_carrying_the_box_key_is_not_a_function() {
    // node: `object`, and the sibling property still reads back. The old
    // encoding answered `function`.
    let out = run_with_std(
        r#"function main() {
            let o = {} as any;
            o.__boxedFn = function () { return 1; };
            o.real = 3;
            print(typeof o);
            print(o.real as number);
        }"#,
    );
    assert_eq!(out, ["object", "3"]);
}

#[test]
fn a_typed_instance_carrying_the_box_key_keeps_its_fields() {
    // The worst shape: recognising the instance as a box also cost it every
    // dynamic field read, because a box is not a plain property holder. The
    // *typed* read `k.v` was always right, which is how the dynamic readers
    // were identified as the mistaken ones. node: `object`, `1`.
    let out = run_with_std(
        r#"class K { v: number = 1; }
        function main() {
            let k = new K() as any;
            k.__boxedFn = function () { return 2; };
            print(typeof k);
            print(k.v as number);
        }"#,
    );
    assert_eq!(out, ["object", "1"]);
}

#[test]
fn a_plain_object_carrying_the_canonical_cell_key_is_not_a_function() {
    // `"\0fn"` needs a computed key, which `__boxedFn` did not, but it is the
    // same defect: a NUL prefix is cosmetic. node: `object`, `3`.
    let out = run_with_std(
        r#"function main() {
            let faux = {} as any;
            faux["\u0000fn"] = function () { return 7; };
            faux.real = 3;
            print(typeof faux);
            print(faux.real as number);
        }"#,
    );
    assert_eq!(out, ["object", "3"]);
}

#[test]
fn a_weak_map_returns_a_stored_object_carrying_the_cell_key() {
    // The reproducer that opened this stage: the stored object came back as the
    // callable it carried. node: `true`, `object`.
    let out = run_with_std(
        r#"function main() {
            let m = new WeakMap();
            let key = {};
            let faux = {} as any;
            faux["\u0000fn"] = function () { return 7; };
            m.set(key, faux);
            let got = m.get(key) as any;
            print(got === faux);
            print(typeof got);
        }"#,
    );
    assert_eq!(out, ["true", "object"]);
}

#[test]
fn a_function_carried_through_an_array_is_still_called_and_still_itself() {
    // The boxing path: a function stored in an `any` array is boxed on the way
    // in and unboxed on the way out, keeping one identity. node: `1`, `true`,
    // `function`.
    let out = run_with_std(
        r#"function main() {
            let f = function () { return 1; };
            let xs = [f] as any[];
            let g = xs[0] as any;
            print(g() as number);
            print(g === f);
            print(typeof g);
        }"#,
    );
    assert_eq!(out, ["1", "true", "function"]);
}

#[test]
fn a_callable_keeps_one_identity_in_a_set_and_a_map() {
    // What the canonical cell is for: a `Set`/`Map` entry is filed under the
    // identity cell of the callable, so a second lookup has to find the same
    // one. Indexing a carried box as an identity would break exactly this.
    // node: `true`, `true`, `v`.
    let out = run_with_std(
        r#"function main() {
            let f = function () { return 1; };
            let s = new Set();
            s.add(f);
            print(s.has(f));
            print(s.has(f));
            let m = new Map();
            m.set(f, "v");
            print(m.get(f) as string);
        }"#,
    );
    assert_eq!(out, ["true", "true", "v"]);
}

#[test]
fn a_boxed_function_survives_a_collection_with_its_environment() {
    // The callable moved out of a function-slot property and into a typed slot,
    // so the box's handle is a new GC edge: its captured environment is a
    // managed address that a moving collection rewrites. Untraced, the
    // environment is reclaimed; unrewritten, the box names freed storage.
    // Allocation here is what forces the collection. node: `true`, `7`, `true`.
    let out = run_with_std(
        r#"function main() {
            let captured = 7;
            let f = function () { return captured; };
            let xs = [f] as any[];
            let sink = 0;
            for (let i = 0; i < 20000; i = i + 1) {
                let junk = { a: i, b: i + 1 } as any;
                sink = sink + (junk.a as number);
            }
            print(sink > 0);
            let g = xs[0] as any;
            print(g() as number);
            print(g === f);
        }"#,
    );
    assert_eq!(out, ["true", "7", "true"]);
}
