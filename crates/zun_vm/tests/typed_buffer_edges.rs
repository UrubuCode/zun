//! Edges of `ArrayBuffer`, `DataView` and typed arrays where the typed and the
//! dynamic paths used to diverge from ECMAScript: error classes, function
//! identities, string conversion, element keys, 64-bit index reads and live
//! iterators.

use zun_interp::CaptureOutput;

fn out(user: &str) -> Vec<String> {
    let src = zun_prelude::with_prelude(&format!(
        "const t = function (f: () => any): string {{
            try {{ return String(f()); }} catch (e: any) {{ return \"throw:\" + e.constructor.name; }}
        }};
        {user}"
    ));
    let mut diags = Vec::new();
    let ast = zun_syntax::oxc::parse_subset(&src, true)
        .unwrap_or_else(|errors| panic!("parse errors: {errors:?}"));
    let hir = zun_sema::check(&src, &ast, &mut diags);
    assert!(diags.is_empty(), "sema errors: {diags:?}");
    let module = zun_ilgen::lower(&hir);
    let bytes = module.write();
    let mut out = CaptureOutput::default();
    zun_vm::execute_with(&bytes, &mut out).expect("program should run");
    out.lines
}

#[test]
fn array_buffer_length_errors_are_range_errors() {
    assert_eq!(
        out(r#"console.log(t(() => new ArrayBuffer(8, { maxByteLength: 4 })));
        console.log(t(() => new ArrayBuffer(0, { maxByteLength: -1 })));
        const rb = new ArrayBuffer(4, { maxByteLength: 8 });
        console.log(t(() => rb.resize(9)), t(() => rb.resize(-1)), rb.byteLength);
        console.log(t(() => new ArrayBuffer(4).transfer(-1)), new ArrayBuffer(4).transfer().byteLength);
        const capped = new ArrayBuffer(2, { maxByteLength: 4 });
        console.log(t(() => capped.transfer(5)), capped.detached);"#),
        [
            "throw:RangeError",
            "throw:RangeError",
            "throw:RangeError throw:RangeError 4",
            "throw:RangeError 4",
            "throw:RangeError false",
        ]
    );
}

#[test]
fn a_detached_data_view_throws_a_type_error() {
    assert_eq!(
        out(r#"const buffer = new ArrayBuffer(4);
        const view = new DataView(buffer);
        buffer.transfer();
        console.log(t(() => view.getUint8(0)), t(() => view.byteLength), t(() => view.byteOffset));"#),
        ["throw:TypeError throw:TypeError throw:TypeError"]
    );
}

#[test]
fn typed_array_shares_to_string_and_iterator_functions() {
    assert_eq!(
        out(r#"const ta = new Uint8Array([3, 1, 2]);
        console.log(Uint8Array.prototype.toString === Array.prototype.toString);
        console.log(ta[Symbol.iterator] === ta.values);"#),
        ["true", "true"]
    );
}

#[test]
fn a_typed_array_converts_to_its_joined_elements() {
    assert_eq!(
        out(r#"const ta = new Uint8Array([3, 1, 2]);
        console.log(String(ta));
        console.log(`${ta}`);
        console.log("x" + ta);"#),
        ["3,1,2", "3,1,2", "x3,1,2"]
    );
}

#[test]
fn element_keys_follow_the_integer_indexed_rules() {
    assert_eq!(
        out(r#"const n = new Uint8Array(2);
        console.log(t(() => { Object.defineProperty(n, "1", { value: 7 }); return n[1]; }));
        console.log(t(() => Object.defineProperty(n, "0", { value: 1, writable: false })));
        console.log(t(() => Object.defineProperty(n, "9", { value: 1 })));
        console.log(Reflect.deleteProperty(n, "0"), Reflect.deleteProperty(n, "9"));
        const tagged: any = new Uint8Array([1]);
        tagged.tag = "x";
        console.log(Reflect.ownKeys(tagged).join("|"));
        const keys: string[] = [];
        for (const k in tagged) keys.push(k);
        console.log(keys.join("|"));"#),
        [
            "7",
            "throw:TypeError",
            "throw:TypeError",
            "false true",
            "0|tag",
            "0|tag",
        ]
    );
}

#[test]
fn a_64_bit_index_read_is_a_bigint() {
    assert_eq!(
        out(r#"const u = new BigUint64Array(2);
        u[0] = -1n;
        console.log(String(u[0]) + "," + String(u[1]), typeof u[0]);
        const s = new BigInt64Array(1);
        s[0] += 5n;
        s[0]++;
        console.log(String(s[0]), String(u[9]));"#),
        ["18446744073709551615,0 bigint", "6 undefined"]
    );
}

#[test]
fn typed_array_iterators_read_live_elements() {
    assert_eq!(
        out(r#"const a = new Uint8Array([1, 2, 3]);
        const seen: number[] = [];
        for (const v of a) { seen.push(v); a[2] = 9; }
        console.log(seen.join(","));
        const b: any = new Uint8Array([1, 2]);
        const it = b.values();
        b[0] = 8;
        console.log(it.next().value);
        const big = new BigInt64Array([1n, 2n]);
        console.log(Array.from(big.entries()).map((p: any) => p[0] + ":" + typeof p[1]).join(","));"#),
        ["1,2,9", "8", "0:bigint,1:bigint"]
    );
}

#[test]
fn an_own_iterator_shadows_the_built_in_one() {
    assert_eq!(
        out(r#"console.log(t(() => { const a: any = new Uint8Array([1, 2]); a[Symbol.iterator] = undefined; return Array.from(a).join(","); }));
        console.log(t(() => { const a: any = new Uint8Array([1, 2]); a[Symbol.iterator] = undefined; return [...a].join(","); }));
        console.log(t(() => { const a: any = new Uint8Array([1, 2]); a[Symbol.iterator] = function* () { yield 42; }; return [...a].join(",") + "/" + Array.from(a).join(","); }));"#),
        ["1,2", "throw:TypeError", "42/42"]
    );
}

#[test]
fn iterating_a_detached_typed_array_throws() {
    assert_eq!(
        out(r#"const buffer = new ArrayBuffer(2);
        const a = new Uint8Array(buffer);
        const it = a[Symbol.iterator]();
        it.next();
        buffer.transfer();
        console.log(t(() => it.next()));
        console.log(t(() => Array.from(a)));
        console.log(t(() => { for (const v of a) {} return "no throw"; }));"#),
        ["throw:TypeError", "throw:TypeError", "throw:TypeError"]
    );
}
