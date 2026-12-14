//! A `WeakMap` value survives a stored object that looks like the engine's box.
//!
//! The ephemeron floor under `WeakMap` holds object -> object, so a stored
//! value that is not an object is boxed into a hidden dynamic object. That box
//! used to be marked by the string property `__wmv`, and `get` unwrapped
//! **anything** carrying that key -- including the program's own object. node
//! v25.9.0 and Bun return the stored object in every case below; Zun returned
//! the value of the `__wmv` property instead, so
//! `wm.set(k, {__wmv: 42, real: 1})` read back as `42`: silent data corruption
//! from ordinary JavaScript, with no cast and no exotic receiver.
//!
//! The box is now marked by a nameless internal slot on `DynamicObject`
//! (`weak_value`), which no program can produce: JS has computed keys, so no
//! string key is unreachable -- the sibling `"\0fn"` function-cell key is
//! forgeable by `p["\0fn"] = fn` for exactly that reason.
//!
//! The boxing path itself is still exercised here (a stored number, string and
//! `undefined` must round-trip), since a marker the reader never finds would
//! pass the corruption tests by never boxing at all.

mod common;
use common::*;

#[test]
fn a_stored_object_carrying_the_box_key_reads_back_as_itself() {
    // node: `true`, `1`. The identity is what matters: `get` must return the
    // very object `set` was given, not the value of one of its properties.
    let out = run_with_std(
        r#"function main() {
            let m = new WeakMap();
            let k = {};
            let v = { __wmv: 42, real: 1 } as any;
            m.set(k, v);
            let got = m.get(k) as any;
            print(got === v);
            print(got.real as number);
        }"#,
    );
    assert_eq!(out, ["true", "1"]);
}

#[test]
fn a_stored_object_whose_only_key_is_the_box_key_reads_back_as_itself() {
    // The worst shape for a name-keyed marker: the user's object is
    // indistinguishable from the old box by every property it has. node: `true`.
    let out = run_with_std(
        r#"function main() {
            let m = new WeakMap();
            let k = {};
            let v = { __wmv: 1 } as any;
            m.set(k, v);
            print((m.get(k) as any) === v);
        }"#,
    );
    assert_eq!(out, ["true"]);
}

#[test]
fn a_box_key_holding_an_object_does_not_unwrap_one_level() {
    // The old reader returned the *inner* object here, so `got === v` was false
    // while `got === v.__wmv` was true -- a wrong object rather than a wrong
    // primitive. node: `true`, `false`.
    let out = run_with_std(
        r#"function main() {
            let m = new WeakMap();
            let k = {};
            let inner = { deep: 7 } as any;
            let v = { __wmv: inner } as any;
            m.set(k, v);
            let got = m.get(k) as any;
            print(got === v);
            print(got === inner);
        }"#,
    );
    assert_eq!(out, ["true", "false"]);
}

#[test]
fn has_and_delete_are_keyed_by_identity_not_by_the_stored_value() {
    // `has`/`delete` never read the value, so they were already correct; the
    // fixture pins that the box change did not move them. node: all `true`,
    // then `false`.
    let out = run_with_std(
        r#"function main() {
            let m = new WeakMap();
            let k = {};
            m.set(k, { __wmv: 42 } as any);
            print(m.has(k));
            print(m.delete(k));
            print(m.has(k));
        }"#,
    );
    assert_eq!(out, ["true", "true", "false"]);
}

#[test]
fn a_weak_set_member_carrying_the_box_key_is_found_and_removed() {
    // A `WeakSet` keys each member to itself and never boxes a value, so it was
    // never exposed to the collision; measured before the change, it already
    // answered as node does. node: `true`, `true`, `false`.
    let out = run_with_std(
        r#"function main() {
            let s = new WeakSet();
            let m = { __wmv: 5 } as any;
            s.add(m);
            print(s.has(m));
            print(s.delete(m));
            print(s.has(m));
        }"#,
    );
    assert_eq!(out, ["true", "true", "false"]);
}

#[test]
fn a_primitive_weak_map_value_still_round_trips_through_the_box() {
    // The box still has to work: a number, a string and `undefined` are stored
    // through it. A stored `undefined` is indistinguishable from an absent key
    // by `get` alone, so `has` is printed beside it. node: `42`, `hello`,
    // `true`.
    let out = run_with_std(
        r#"function main() {
            let m = new WeakMap();
            let a = {};
            let b = {};
            let c = {};
            m.set(a, 42);
            m.set(b, "hello");
            m.set(c, undefined);
            print(m.get(a) as number);
            print(m.get(b) as string);
            print(m.has(c));
        }"#,
    );
    assert_eq!(out, ["42", "hello", "true"]);
}

#[test]
fn a_boxed_weak_map_value_survives_a_collection_while_its_key_is_live() {
    // The payload moved out of a property and into a typed slot, so the box's
    // strong out-edge is now a new GC edge: untraced, a stored string handle is
    // swept out of the string table and a stored object is reclaimed while the
    // live key still reaches the box. Allocation here is what forces the
    // collection the edge has to survive.
    let out = run_with_std(
        r#"function main() {
            let m = new WeakMap();
            let key = {};
            m.set(key, "payload");
            let sink = 0;
            for (let i = 0; i < 20000; i = i + 1) {
                let junk = { a: i, b: i + 1 } as any;
                sink = sink + (junk.a as number);
            }
            print(sink > 0);
            print(m.get(key) as string);
        }"#,
    );
    assert_eq!(out, ["true", "payload"]);
}
