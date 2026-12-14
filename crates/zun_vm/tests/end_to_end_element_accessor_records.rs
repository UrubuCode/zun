//! An array element survives a stored object that looks like the engine's
//! element accessor record.
//!
//! `Object.defineProperty(arr, "3", { get })` stores a one-slot *accessor
//! record* in the element slot (the getter under its `"v"` key), and every
//! element reader recognised that record by the string property `__elemAcc`.
//! So a program's own object carrying that key was taken for a record, and the
//! readers asked it for a getter it did not have, producing `undefined`:
//! `JSON.stringify([{__elemAcc: true, v: 5}])` answered `[null]` where node
//! v25.9.0 and Bun answer `[{"__elemAcc":true,"v":5}]`, and
//! `arr.map(x => x)` the same. Direct indexing (`arr[0]`) was already right,
//! which is how the element readers were identified as the mistaken ones.
//!
//! The marker is now a nameless internal slot on `DynamicObject`
//! (`element_accessor`, reached through `Heap::alloc_element_accessor_record` /
//! `dynamic_is_element_accessor`), which no program can produce. Renaming was
//! not an option: JS has computed keys, so no string key is unreachable.
//!
//! The accessor path itself is still exercised here, since a marker the readers
//! never find would pass the corruption tests by never reading an accessor.

mod common;
use common::*;

#[test]
fn an_array_element_carrying_the_record_key_is_read_as_itself() {
    // node: `[{"__elemAcc":true,"v":5}]` for both. The map result is compared by
    // identity too: the reader must hand back the very object, not a getter's
    // answer. Zun answered `[null]` for both before the change.
    let out = run_with_std(
        r#"function main() {
            let arr = [{ __elemAcc: true, v: 5 } as any] as any[];
            print(JSON.stringify(arr) as string);
            print(JSON.stringify(arr.map((x: any) => x)) as string);
            print((arr.map((x: any) => x)[0] as any) === (arr[0] as any));
        }"#,
    );
    assert_eq!(
        out,
        [
            "[{\"__elemAcc\":true,\"v\":5}]",
            "[{\"__elemAcc\":true,\"v\":5}]",
            "true"
        ]
    );
}

#[test]
fn direct_indexing_of_such_an_element_was_already_right_and_stays_right() {
    // The regression floor on the other side: indexing never consulted the
    // marker, and it must keep answering the object. node:
    // `{"__elemAcc":true,"v":5}`, then `5`.
    let out = run_with_std(
        r#"function main() {
            let arr = [{ __elemAcc: true, v: 5 } as any] as any[];
            print(JSON.stringify(arr[0]) as string);
            print((arr[0] as any).v as number);
        }"#,
    );
    assert_eq!(out, ["{\"__elemAcc\":true,\"v\":5}", "5"]);
}

#[test]
fn the_record_key_holding_a_non_boolean_is_not_a_record_either() {
    // The old readers never looked at the value, only at the key's presence, so
    // any payload triggered them. node:
    // `[{"__elemAcc":"no","v":"kept"},{"__elemAcc":0}]`.
    let out = run_with_std(
        r#"function main() {
            let arr = [{ __elemAcc: "no", v: "kept" } as any, { __elemAcc: 0 } as any] as any[];
            print(JSON.stringify(arr) as string);
            print(JSON.stringify(arr.filter(() => true)) as string);
        }"#,
    );
    let expected = "[{\"__elemAcc\":\"no\",\"v\":\"kept\"},{\"__elemAcc\":0}]";
    assert_eq!(out, [expected, expected]);
}

#[test]
fn an_object_whose_only_key_is_the_record_key_is_still_the_object() {
    // The worst shape for a name-keyed marker: the program's object is
    // indistinguishable from the old record by every property it has. node:
    // `[{"__elemAcc":1}]`.
    let out = run_with_std(
        r#"function main() {
            let arr = [{ __elemAcc: 1 } as any] as any[];
            print(JSON.stringify(arr) as string);
            print(JSON.stringify(arr.slice()) as string);
        }"#,
    );
    assert_eq!(out, ["[{\"__elemAcc\":1}]", "[{\"__elemAcc\":1}]"]);
}

#[test]
fn reflection_over_such_an_object_reports_the_key_like_any_other() {
    // The marker never was a property to hide, and must not become one: the key
    // is an ordinary own enumerable string key. node: `["__elemAcc","v"]`,
    // `{"__elemAcc":true,"v":5}`.
    let out = run_with_std(
        r#"function main() {
            let plain = { __elemAcc: true, v: 5 } as any;
            print(JSON.stringify(Object.keys(plain)) as string);
            print(JSON.stringify({ ...plain } as any) as string);
        }"#,
    );
    assert_eq!(
        out,
        [
            "[\"__elemAcc\",\"v\"]",
            "{\"__elemAcc\":true,\"v\":5}"
        ]
    );
}

#[test]
fn a_sparse_array_holding_such_an_object_keeps_its_holes() {
    // A hole serializes as `null` exactly like the mistaken element used to, so
    // the two answers are told apart only by printing both. node:
    // `[null,null,{"__elemAcc":true,"v":9}]`, `3`, `false`, `true`.
    let out = run_with_std(
        r#"function main() {
            let sparse = [] as any[];
            sparse[2] = { __elemAcc: true, v: 9 } as any;
            print(JSON.stringify(sparse) as string);
            print(sparse.length);
            print(0 in sparse);
            print(2 in sparse);
        }"#,
    );
    assert_eq!(
        out,
        [
            "[null,null,{\"__elemAcc\":true,\"v\":9}]",
            "3",
            "false",
            "true"
        ]
    );
}

#[test]
fn an_accessor_defined_on_an_index_still_reads_through_its_getter() {
    // The path the marker exists for. A marker the readers never find would
    // pass every test above by never reading an accessor at all, so this is the
    // half that proves the slot is actually set and seen. node: `42`,
    // `[1,42,3]`, `[1,42,3]`.
    let out = run_with_std(
        r#"function main() {
            let arr = [1, 2, 3] as any[];
            Object.defineProperty(arr, "1", { get: () => 42, enumerable: true, configurable: true });
            print(arr[1] as number);
            print(JSON.stringify(arr.map((x: any) => x)) as string);
            print(JSON.stringify(arr) as string);
        }"#,
    );
    assert_eq!(out, ["42", "[1,42,3]", "[1,42,3]"]);
}

#[test]
fn a_setter_only_index_reads_as_undefined() {
    // The other half of the accessor path: a record with no getter reads as
    // `undefined` rather than as the record object. node: `undefined`.
    let out = run_with_std(
        r#"function main() {
            let arr = [1] as any[];
            Object.defineProperty(arr, "0", {
                set: (value: any) => {},
                configurable: true,
            });
            print(String(arr[0]));
        }"#,
    );
    assert_eq!(out, ["undefined"]);
}

#[test]
fn writing_an_accessor_index_through_a_plain_store_is_a_separate_pre_existing_gap() {
    // **A known divergence, untouched by this stage.** The plain index store
    // never consulted the marker under either encoding: it overwrites the
    // record. node v25.9.0 throws `TypeError: Cannot set property 1 of [object
    // Array] which has only a getter` for the getter-only index, and for a
    // setter-only index calls the setter (`w` -> `11`, the element still
    // `undefined`). Zun stores `99` and `11` over the records instead.
    //
    // Measured after this stage's change and reasoned to predate it (the five
    // `__elemAcc` sites were all readers in the iteration, typed-array and JSON
    // paths, none of them the store). Pinned so the stage that fixes the store
    // sees this fail.
    let out = run_with_std(
        r#"function main() {
            let a = [1, 2, 3] as any[];
            Object.defineProperty(a, "1", { get: () => 42, configurable: true });
            a[1] = 99;
            print(String(a[1]));
            let b = [1] as any[];
            let w = 0;
            Object.defineProperty(b, "0", { set: (v: any) => { w = v as number; }, configurable: true });
            b[0] = 11;
            print(w);
            print(String(b[0]));
        }"#,
    );
    assert_eq!(out, ["99", "0", "11"]);
}
