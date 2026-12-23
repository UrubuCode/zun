//! `%TypedArray%.prototype` validates its receiver and behaves the same for a
//! statically typed view as for one reached through `any`: both run the same
//! kernel, so both raise the same errors.

use zun_interp::CaptureOutput;

fn run_source(user: &str) -> Vec<String> {
    let src = zun_prelude::with_prelude(user);
    let mut diags = Vec::new();
    let ast = zun_syntax::oxc::parse_subset(&src, true)
        .unwrap_or_else(|errors| panic!("parse errors: {errors:?}"));
    assert!(diags.is_empty(), "parse errors: {diags:?}");
    let hir = zun_sema::check(&src, &ast, &mut diags);
    assert!(diags.is_empty(), "sema errors: {diags:?}");
    let module = zun_ilgen::lower(&hir);
    let bytes = module.write();
    let mut out = CaptureOutput::default();
    zun_vm::execute_with(&bytes, &mut out).expect("program should run");
    out.lines
}

/// Calls `call` on a view whose buffer has been transferred away.
fn on_detached(kind: &str, receiver_type: &str, call: &str) -> Vec<String> {
    run_source(&format!(
        "function main() {{
            let buffer = new ArrayBuffer(8);
            let view = new {kind}(buffer);
            {receiver_type}
            buffer.transfer();
            try {{
                receiver.{call};
                print(\"no throw\");
            }} catch (e: any) {{
                print(String(e.constructor.name) + \": \" + String(e.message));
            }}
        }}"
    ))
}

fn assert_detached_parity(method: &str, call: &str) {
    let expected = vec![format!(
        "TypeError: Cannot perform %TypedArray%.prototype.{method} on a detached ArrayBuffer"
    )];
    for kind in ["Int32Array", "Uint8Array"] {
        let typed = on_detached(kind, "let receiver = view;", call);
        let dynamic = on_detached(kind, "let receiver: any = view;", call);
        assert_eq!(typed, expected, "{kind} typed `{call}`");
        assert_eq!(dynamic, expected, "{kind} any `{call}`");
    }
}

#[test]
fn detached_set() {
    assert_detached_parity("set", "set([1])");
}

#[test]
fn detached_slice() {
    assert_detached_parity("slice", "slice(0)");
}

#[test]
fn detached_subarray() {
    assert_detached_parity("subarray", "subarray(0)");
}

#[test]
fn detached_fill() {
    assert_detached_parity("fill", "fill(0)");
}

#[test]
fn detached_sort() {
    assert_detached_parity("sort", "sort()");
}

#[test]
fn detached_index_of() {
    assert_detached_parity("indexOf", "indexOf(1)");
}

#[test]
fn detached_join() {
    assert_detached_parity("join", "join(\",\")");
}

#[test]
fn detached_at() {
    assert_detached_parity("at", "at(0)");
}

#[test]
fn detached_copy_within() {
    assert_detached_parity("copyWithin", "copyWithin(0, 1)");
}

#[test]
fn detached_to_sorted() {
    assert_detached_parity("toSorted", "toSorted()");
}

#[test]
fn set_returns_undefined() {
    let out = run_source(
        "function main() {
            let view = new Uint8Array(2);
            print(String(view.set([1])));
            let dynamic: any = view;
            print(String(dynamic.set([1])));
        }",
    );
    assert_eq!(out, vec!["undefined", "undefined"]);
}

#[test]
fn set_past_the_end_is_a_range_error() {
    let out = run_source(
        "function main() {
            let view = new Uint8Array(3);
            try {
                view.set([1, 2], 2);
                print(\"no throw\");
            } catch (e: any) {
                print(String(e.constructor.name));
            }
            let dynamic: any = view;
            try {
                dynamic.set([1, 2], 2);
                print(\"no throw\");
            } catch (e: any) {
                print(String(e.constructor.name));
            }
        }",
    );
    assert_eq!(out, vec!["RangeError", "RangeError"]);
}

#[test]
fn fill_converts_its_value_once() {
    let out = run_source(
        "function main() {
            let calls = 0;
            const value: any = { valueOf: () => { calls = calls + 1; return 7; } };
            let bytes = new Uint8Array(4);
            bytes.fill(value);
            print(calls);
            print(bytes.join(\",\"));
            let words = new Int32Array(3);
            words.fill(value);
            print(calls);
            print(words.join(\",\"));
        }",
    );
    assert_eq!(out, vec!["1", "7,7,7,7", "2", "7,7,7"]);
}

#[test]
fn big_uint64_join_prints_unsigned() {
    let out = run_source(
        "function main() {
            let view = new BigUint64Array(1);
            let dynamic: any = view;
            dynamic[0] = -1n;
            print(view.join(\",\"));
            print(String(dynamic.join(\",\")));
        }",
    );
    assert_eq!(out, vec!["18446744073709551615", "18446744073709551615"]);
}

#[test]
fn typed_search_still_finds_numbers() {
    let out = run_source(
        "function main() {
            let bytes = new Uint8Array(3);
            bytes.set([3, 1, 2]);
            print(bytes.indexOf(1));
            print(bytes.lastIndexOf(2));
            print(bytes.includes(3));
            let words = Int32Array.of(5, 6, 7);
            print(words.indexOf(7));
            print(words.includes(8));
        }",
    );
    assert_eq!(out, vec!["1", "2", "true", "2", "false"]);
}
