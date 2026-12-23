//! §10.5 "Proxy Object Internal Methods and Internal Slots".
//!
//! For each of the thirteen internal methods: the trap-less forward, the trap
//! taking over, and one case per "throw a TypeError" sentence of the post-trap
//! invariant checks. Plus the trap lookup itself (§7.3.11 GetMethod), which is
//! an ordinary property read on the handler and so sees a trap on its
//! prototype, an accessor trap, and a handler that is itself a proxy.

mod common;
use common::*;

/// Run `user` with the std prelude and return the printed lines.
fn lines(user: &str) -> Vec<String> {
    run_with_std(user)
}

/// `attempt(label, thunk)` prints `<label>=throw:<name>` for whatever the
/// thunk throws, and `<label>=ok:<value>` when it does not throw.
const ATTEMPT: &str = r#"function attempt(label: string, body: () => any): void {
    try { console.log(label + "=ok:" + String(body())); }
    catch (e: any) { console.log(label + "=throw:" + e.name); }
}
"#;

/// Run `body` with [`ATTEMPT`] in scope.
fn attempting(body: &str) -> Vec<String> {
    let mut src = String::from(ATTEMPT);
    src.push_str(body);
    run_with_std(&src)
}

// ---------------------------------------------------------------------------
// §7.3.11 GetMethod: how the trap itself is found on the handler
// ---------------------------------------------------------------------------

#[test]
fn a_trap_inherited_from_the_handlers_prototype_is_used() {
    // `Heap::proxy_trap` read the handler's own function slot, so a handler
    // that inherited its traps behaved as if it had none.
    let out = lines(
        r#"const base: any = { get(t: any, k: any): any { return "proto:" + String(k); } };
        const handler: any = Object.create(base);
        const p: any = new Proxy({}, handler);
        console.log(p.x);"#,
    );
    assert_eq!(out, ["proto:x"]);
}

#[test]
fn an_accessor_trap_is_re_read_for_every_operation() {
    // GetMethod is an ordinary `[[Get]]`, so a handler may serve its trap from
    // a getter and hand out a different function each time.
    let out = lines(
        r#"const handler: any = {};
        let calls = 0;
        Object.defineProperty(handler, "get", {
            get(): any {
                calls = calls + 1;
                const seen = calls;
                return function (t: any, k: any): any { return "n" + String(seen); };
            },
            configurable: true,
        });
        const p: any = new Proxy({}, handler);
        console.log(p.a);
        console.log(p.b);
        console.log(calls);"#,
    );
    assert_eq!(out, ["n1", "n2", "2"]);
}

#[test]
fn a_handler_that_is_itself_a_proxy_serves_the_trap() {
    let out = lines(
        r#"const inner: any = { get(t: any, k: any): any { return "inner:" + String(k); } };
        const handler: any = new Proxy({}, {
            get(t: any, k: any): any { return inner.get; },
        });
        const p: any = new Proxy({}, handler);
        console.log(p.z);"#,
    );
    assert_eq!(out, ["inner:z"]);
}

#[test]
fn a_non_callable_trap_is_a_type_error() {
    // The old lookup ignored a non-callable trap and forwarded to the target.
    let out = attempting(
        r#"const p: any = new Proxy({ x: 1 }, { get: 1 });
        attempt("get", () => p.x);
        const q: any = new Proxy({}, { has: "no" });
        attempt("has", () => "x" in q);"#,
    );
    assert_eq!(out, ["get=throw:TypeError", "has=throw:TypeError"]);
}

#[test]
fn a_trap_set_to_undefined_or_null_forwards_to_the_target() {
    let out = lines(
        r#"const p: any = new Proxy({ x: 7 }, { get: undefined, has: null });
        console.log(p.x);
        console.log("x" in p);"#,
    );
    assert_eq!(out, ["7", "true"]);
}

// ---------------------------------------------------------------------------
// §10.5.1 [[GetPrototypeOf]]
// ---------------------------------------------------------------------------

#[test]
fn get_prototype_of_forwards_and_traps() {
    let out = lines(
        r#"const proto: any = { tag: "P" };
        const target: any = Object.create(proto);
        const forward: any = new Proxy(target, {});
        console.log(Object.getPrototypeOf(forward) === proto);
        const other: any = { tag: "O" };
        const p: any = new Proxy({}, { getPrototypeOf(t: any): any { return other; } });
        console.log(Object.getPrototypeOf(p) === other);
        const n: any = new Proxy({}, { getPrototypeOf(t: any): any { return null; } });
        console.log(Object.getPrototypeOf(n) === null);"#,
    );
    assert_eq!(out, ["true", "true", "true"]);
}

#[test]
fn get_prototype_of_invalid_non_object_result() {
    let out = attempting(
        r#"const p: any = new Proxy({}, { getPrototypeOf(t: any): any { return 5; } });
        attempt("proto", () => Object.getPrototypeOf(p));"#,
    );
    assert_eq!(out, ["proto=throw:TypeError"]);
}

#[test]
fn get_prototype_of_invalid_for_a_non_extensible_target() {
    let out = attempting(
        r#"const target: any = {};
        Object.preventExtensions(target);
        const p: any = new Proxy(target, { getPrototypeOf(t: any): any { return { a: 1 }; } });
        attempt("proto", () => Object.getPrototypeOf(p));"#,
    );
    assert_eq!(out, ["proto=throw:TypeError"]);
}

// ---------------------------------------------------------------------------
// §10.5.2 [[SetPrototypeOf]]
// ---------------------------------------------------------------------------

#[test]
fn set_prototype_of_forwards_and_traps() {
    let out = lines(
        r#"const target: any = {};
        const proto: any = { tag: "P" };
        const forward: any = new Proxy(target, {});
        Object.setPrototypeOf(forward, proto);
        console.log(Object.getPrototypeOf(target) === proto);
        const p: any = new Proxy({}, { setPrototypeOf(t: any, v: any): boolean { return false; } });
        console.log(Reflect.setPrototypeOf(p, { a: 1 }));"#,
    );
    assert_eq!(out, ["true", "false"]);
}

#[test]
fn set_prototype_of_invalid_for_a_non_extensible_target() {
    let out = attempting(
        r#"const target: any = {};
        Object.preventExtensions(target);
        const p: any = new Proxy(target, {
            setPrototypeOf(t: any, v: any): boolean { return true; },
        });
        attempt("setproto", () => Reflect.setPrototypeOf(p, { a: 1 }));"#,
    );
    assert_eq!(out, ["setproto=throw:TypeError"]);
}

// ---------------------------------------------------------------------------
// §10.5.3 [[IsExtensible]]
// ---------------------------------------------------------------------------

#[test]
fn is_extensible_forwards_and_traps() {
    let out = lines(
        r#"const forward: any = new Proxy({}, {});
        console.log(Object.isExtensible(forward));
        const target: any = {};
        Object.preventExtensions(target);
        const locked: any = new Proxy(target, {});
        console.log(Object.isExtensible(locked));
        // A truish non-boolean is ToBoolean'd, and `true` agrees with the
        // extensible target, so the answer is `true`.
        const p: any = new Proxy({}, { isExtensible(t: any): any { return "yes"; } });
        console.log(Object.isExtensible(p));"#,
    );
    assert_eq!(out, ["true", "false", "true"]);
}

#[test]
fn is_extensible_invalid_when_it_disagrees_with_the_target() {
    let out = attempting(
        r#"const p: any = new Proxy({}, { isExtensible(t: any): boolean { return false; } });
        attempt("ext", () => Object.isExtensible(p));"#,
    );
    assert_eq!(out, ["ext=throw:TypeError"]);
}

// ---------------------------------------------------------------------------
// §10.5.4 [[PreventExtensions]]
// ---------------------------------------------------------------------------

#[test]
fn prevent_extensions_forwards_and_traps() {
    let out = lines(
        r#"const target: any = {};
        const forward: any = new Proxy(target, {});
        Object.preventExtensions(forward);
        console.log(Object.isExtensible(target));
        const other: any = {};
        const p: any = new Proxy(other, {
            preventExtensions(t: any): boolean { Object.preventExtensions(t); return true; },
        });
        console.log(Reflect.preventExtensions(p));
        const q: any = new Proxy({}, { preventExtensions(t: any): boolean { return false; } });
        console.log(Reflect.preventExtensions(q));"#,
    );
    assert_eq!(out, ["false", "true", "false"]);
}

#[test]
fn prevent_extensions_invalid_when_the_target_stays_extensible() {
    let out = attempting(
        r#"const p: any = new Proxy({}, { preventExtensions(t: any): boolean { return true; } });
        attempt("prevent", () => Reflect.preventExtensions(p));"#,
    );
    assert_eq!(out, ["prevent=throw:TypeError"]);
}

#[test]
fn object_prevent_extensions_throws_where_reflect_reports_false() {
    // §20.1.2.19 vs §28.1.11: the `Object` static answers the object and
    // throws on a false answer; the `Reflect` one answers the boolean.
    let out = attempting(
        r#"const handler: any = { preventExtensions(t: any): boolean { return false; } };
        const a: any = new Proxy({}, handler);
        const b: any = new Proxy({}, handler);
        attempt("reflect", () => Reflect.preventExtensions(a));
        attempt("object", () => Object.preventExtensions(b));"#,
    );
    assert_eq!(out, ["reflect=ok:false", "object=throw:TypeError"]);
}

// ---------------------------------------------------------------------------
// §10.5.5 [[GetOwnProperty]]
// ---------------------------------------------------------------------------

#[test]
fn get_own_property_forwards_and_traps() {
    let out = lines(
        r#"const forward: any = new Proxy({ k: 3 }, {});
        const d1: any = Object.getOwnPropertyDescriptor(forward, "k");
        console.log(d1.value, d1.writable, d1.enumerable, d1.configurable);
        const p: any = new Proxy({}, {
            getOwnPropertyDescriptor(t: any, k: any): any {
                return { value: 42, configurable: true };
            },
        });
        const d2: any = Object.getOwnPropertyDescriptor(p, "x");
        // CompletePropertyDescriptor fills the attributes the trap left out.
        console.log(d2.value, d2.writable, d2.enumerable, d2.configurable);"#,
    );
    assert_eq!(out, ["3 true true true", "42 false false true"]);
}

#[test]
fn get_own_property_invalid_non_object_result() {
    let out = attempting(
        r#"const p: any = new Proxy({}, {
            getOwnPropertyDescriptor(t: any, k: any): any { return 1; },
        });
        attempt("gopd", () => Object.getOwnPropertyDescriptor(p, "x"));"#,
    );
    assert_eq!(out, ["gopd=throw:TypeError"]);
}

#[test]
fn get_own_property_invalid_hiding_a_non_configurable_key() {
    let out = attempting(
        r#"const target: any = {};
        Object.defineProperty(target, "k", { value: 1, configurable: false });
        const p: any = new Proxy(target, {
            getOwnPropertyDescriptor(t: any, k: any): any { return undefined; },
        });
        attempt("gopd", () => Object.getOwnPropertyDescriptor(p, "k"));"#,
    );
    assert_eq!(out, ["gopd=throw:TypeError"]);
}

#[test]
fn get_own_property_invalid_hiding_a_key_of_a_non_extensible_target() {
    let out = attempting(
        r#"const target: any = { k: 1 };
        Object.preventExtensions(target);
        const p: any = new Proxy(target, {
            getOwnPropertyDescriptor(t: any, k: any): any { return undefined; },
        });
        attempt("gopd", () => Object.getOwnPropertyDescriptor(p, "k"));"#,
    );
    assert_eq!(out, ["gopd=throw:TypeError"]);
}

#[test]
fn get_own_property_invalid_inventing_a_non_configurable_key() {
    let out = attempting(
        r#"const p: any = new Proxy({}, {
            getOwnPropertyDescriptor(t: any, k: any): any {
                return { value: 1, configurable: false };
            },
        });
        attempt("gopd", () => Object.getOwnPropertyDescriptor(p, "x"));"#,
    );
    assert_eq!(out, ["gopd=throw:TypeError"]);
}

#[test]
fn get_own_property_invalid_incompatible_descriptor() {
    // The target's `k` is non-configurable and non-writable, so a trap that
    // reports a different value is not a compatible descriptor.
    let out = attempting(
        r#"const target: any = {};
        Object.defineProperty(target, "k", {
            value: 1, writable: false, enumerable: true, configurable: false,
        });
        const p: any = new Proxy(target, {
            getOwnPropertyDescriptor(t: any, k: any): any {
                return { value: 2, writable: false, enumerable: true, configurable: false };
            },
        });
        attempt("gopd", () => Object.getOwnPropertyDescriptor(p, "k"));"#,
    );
    assert_eq!(out, ["gopd=throw:TypeError"]);
}

#[test]
fn get_own_property_invalid_non_writable_for_a_writable_target_key() {
    let out = attempting(
        r#"const target: any = {};
        Object.defineProperty(target, "k", {
            value: 1, writable: true, enumerable: true, configurable: false,
        });
        const p: any = new Proxy(target, {
            getOwnPropertyDescriptor(t: any, k: any): any {
                return { value: 1, writable: false, enumerable: true, configurable: false };
            },
        });
        attempt("gopd", () => Object.getOwnPropertyDescriptor(p, "k"));"#,
    );
    assert_eq!(out, ["gopd=throw:TypeError"]);
}

// ---------------------------------------------------------------------------
// §10.5.6 [[DefineOwnProperty]]
// ---------------------------------------------------------------------------

#[test]
fn define_own_property_forwards_and_traps() {
    let out = lines(
        r#"const target: any = {};
        const forward: any = new Proxy(target, {});
        Object.defineProperty(forward, "k", { value: 5, configurable: true });
        console.log(target.k);
        const seen: string[] = [];
        const p: any = new Proxy({}, {
            defineProperty(t: any, k: any, d: any): boolean {
                seen.push(String(k) + ":" + String(d.value));
                return true;
            },
        });
        console.log(Reflect.defineProperty(p, "x", { value: 9, configurable: true }));
        console.log(seen.join("|"));
        const q: any = new Proxy({}, {
            defineProperty(t: any, k: any, d: any): boolean { return false; },
        });
        console.log(Reflect.defineProperty(q, "x", { value: 1 }));"#,
    );
    assert_eq!(out, ["5", "true", "x:9", "false"]);
}

#[test]
fn define_own_property_invalid_on_a_non_extensible_target() {
    let out = attempting(
        r#"const target: any = {};
        Object.preventExtensions(target);
        const p: any = new Proxy(target, {
            defineProperty(t: any, k: any, d: any): boolean { return true; },
        });
        attempt("define", () => Reflect.defineProperty(p, "x", { value: 1 }));"#,
    );
    assert_eq!(out, ["define=throw:TypeError"]);
}

#[test]
fn define_own_property_invalid_inventing_a_non_configurable_key() {
    let out = attempting(
        r#"const p: any = new Proxy({}, {
            defineProperty(t: any, k: any, d: any): boolean { return true; },
        });
        attempt("define", () =>
            Reflect.defineProperty(p, "x", { value: 1, configurable: false }));"#,
    );
    assert_eq!(out, ["define=throw:TypeError"]);
}

#[test]
fn define_own_property_invalid_locking_a_configurable_target_key() {
    let out = attempting(
        r#"const target: any = { k: 1 };
        const p: any = new Proxy(target, {
            defineProperty(t: any, k: any, d: any): boolean { return true; },
        });
        attempt("define", () =>
            Reflect.defineProperty(p, "k", { value: 1, configurable: false }));"#,
    );
    assert_eq!(out, ["define=throw:TypeError"]);
}

#[test]
fn define_own_property_invalid_making_a_locked_writable_key_non_writable() {
    let out = attempting(
        r#"const target: any = {};
        Object.defineProperty(target, "k", {
            value: 1, writable: true, enumerable: true, configurable: false,
        });
        const p: any = new Proxy(target, {
            defineProperty(t: any, k: any, d: any): boolean { return true; },
        });
        attempt("define", () => Reflect.defineProperty(p, "k", { writable: false }));"#,
    );
    assert_eq!(out, ["define=throw:TypeError"]);
}

// ---------------------------------------------------------------------------
// §10.5.7 [[HasProperty]]
// ---------------------------------------------------------------------------

#[test]
fn has_property_forwards_and_traps() {
    let out = lines(
        r#"const forward: any = new Proxy({ k: 1 }, {});
        console.log("k" in forward);
        console.log("nope" in forward);
        const p: any = new Proxy({}, { has(t: any, k: any): any { return "truthy"; } });
        console.log("anything" in p);"#,
    );
    assert_eq!(out, ["true", "false", "true"]);
}

#[test]
fn has_property_invalid_hiding_a_non_configurable_key() {
    let out = attempting(
        r#"const target: any = {};
        Object.defineProperty(target, "k", { value: 1, configurable: false });
        const p: any = new Proxy(target, { has(t: any, k: any): boolean { return false; } });
        attempt("has", () => "k" in p);"#,
    );
    assert_eq!(out, ["has=throw:TypeError"]);
}

#[test]
fn has_property_invalid_hiding_a_key_of_a_non_extensible_target() {
    let out = attempting(
        r#"const target: any = { k: 1 };
        Object.preventExtensions(target);
        const p: any = new Proxy(target, { has(t: any, k: any): boolean { return false; } });
        attempt("has", () => "k" in p);"#,
    );
    assert_eq!(out, ["has=throw:TypeError"]);
}

// ---------------------------------------------------------------------------
// §10.5.8 [[Get]]
// ---------------------------------------------------------------------------

#[test]
fn get_forwards_and_traps_and_keeps_the_receiver() {
    let out = lines(
        r#"const forward: any = new Proxy({ k: 4 }, {});
        console.log(forward.k);
        let seen: any = null;
        const p: any = new Proxy({}, {
            get(t: any, k: any, r: any): any { seen = r; return "trapped"; },
        });
        console.log(p.a);
        console.log(seen === p);
        // `Reflect.get` passes the receiver it was given through to the trap.
        const other: any = { tag: 1 };
        let got: any = null;
        const q: any = new Proxy({}, {
            get(t: any, k: any, r: any): any { got = r; return 1; },
        });
        console.log(Reflect.get(q, "k", other));
        console.log(got === other);"#,
    );
    assert_eq!(out, ["4", "trapped", "true", "1", "true"]);
}

#[test]
fn get_invalid_for_a_frozen_data_property_of_the_target() {
    let out = attempting(
        r#"const target: any = {};
        Object.defineProperty(target, "k", {
            value: 1, writable: false, enumerable: true, configurable: false,
        });
        const p: any = new Proxy(target, { get(t: any, k: any): any { return 2; } });
        attempt("get", () => p.k);"#,
    );
    assert_eq!(out, ["get=throw:TypeError"]);
}

#[test]
fn get_invalid_for_a_getterless_accessor_of_the_target() {
    let out = attempting(
        r#"const target: any = {};
        Object.defineProperty(target, "k", {
            set(v: any): void {}, enumerable: true, configurable: false,
        });
        const p: any = new Proxy(target, { get(t: any, k: any): any { return 2; } });
        attempt("get", () => p.k);"#,
    );
    assert_eq!(out, ["get=throw:TypeError"]);
}

// ---------------------------------------------------------------------------
// §10.5.9 [[Set]]
// ---------------------------------------------------------------------------

#[test]
fn set_forwards_and_traps_and_reflect_set_reaches_the_trap() {
    // `Reflect.set(proxy, "k", v)` with a *string* key used to skip the trap
    // entirely and report `true` without writing anything.
    let out = lines(
        r#"const target: any = {};
        const forward: any = new Proxy(target, {});
        forward.k = 3;
        console.log(target.k);
        const seen: string[] = [];
        const p: any = new Proxy({}, {
            set(t: any, k: any, v: any, r: any): boolean {
                seen.push(String(k) + "=" + String(v));
                return true;
            },
        });
        console.log(Reflect.set(p, "k", 1));
        p.other = 2;
        console.log(seen.join("|"));
        const q: any = new Proxy({}, { set(t: any, k: any, v: any): boolean { return false; } });
        console.log(Reflect.set(q, "k", 1));"#,
    );
    assert_eq!(out, ["3", "true", "k=1|other=2", "false"]);
}

#[test]
fn set_invalid_for_a_frozen_data_property_of_the_target() {
    let out = attempting(
        r#"const target: any = {};
        Object.defineProperty(target, "k", {
            value: 1, writable: false, enumerable: true, configurable: false,
        });
        const p: any = new Proxy(target, {
            set(t: any, k: any, v: any): boolean { return true; },
        });
        attempt("set", () => Reflect.set(p, "k", 2));"#,
    );
    assert_eq!(out, ["set=throw:TypeError"]);
}

#[test]
fn set_invalid_for_a_setterless_accessor_of_the_target() {
    let out = attempting(
        r#"const target: any = {};
        Object.defineProperty(target, "k", {
            get(): any { return 1; }, enumerable: true, configurable: false,
        });
        const p: any = new Proxy(target, {
            set(t: any, k: any, v: any): boolean { return true; },
        });
        attempt("set", () => Reflect.set(p, "k", 2));"#,
    );
    assert_eq!(out, ["set=throw:TypeError"]);
}

// ---------------------------------------------------------------------------
// §10.5.10 [[Delete]]
// ---------------------------------------------------------------------------

#[test]
fn delete_forwards_and_traps() {
    let out = lines(
        r#"const target: any = { k: 1 };
        const forward: any = new Proxy(target, {});
        console.log(Reflect.deleteProperty(forward, "k"));
        console.log(String(target.k));
        const seen: string[] = [];
        const p: any = new Proxy({}, {
            deleteProperty(t: any, k: any): boolean { seen.push(String(k)); return true; },
        });
        console.log(Reflect.deleteProperty(p, "x"));
        console.log(seen.join("|"));
        const q: any = new Proxy({}, { deleteProperty(t: any, k: any): boolean { return false; } });
        console.log(Reflect.deleteProperty(q, "x"));"#,
    );
    assert_eq!(out, ["true", "undefined", "true", "x", "false"]);
}

#[test]
fn delete_invalid_for_a_non_configurable_key_of_the_target() {
    let out = attempting(
        r#"const target: any = {};
        Object.defineProperty(target, "k", { value: 1, configurable: false });
        const p: any = new Proxy(target, {
            deleteProperty(t: any, k: any): boolean { return true; },
        });
        attempt("delete", () => Reflect.deleteProperty(p, "k"));"#,
    );
    assert_eq!(out, ["delete=throw:TypeError"]);
}

#[test]
fn delete_invalid_for_a_key_of_a_non_extensible_target() {
    let out = attempting(
        r#"const target: any = { k: 1 };
        Object.preventExtensions(target);
        const p: any = new Proxy(target, {
            deleteProperty(t: any, k: any): boolean { return true; },
        });
        attempt("delete", () => Reflect.deleteProperty(p, "k"));"#,
    );
    assert_eq!(out, ["delete=throw:TypeError"]);
}

// ---------------------------------------------------------------------------
// §10.5.11 [[OwnPropertyKeys]]
// ---------------------------------------------------------------------------

#[test]
fn own_property_keys_forwards_and_traps() {
    let out = lines(
        r#"const forward: any = new Proxy({ a: 1, b: 2 }, {});
        console.log(Reflect.ownKeys(forward).join(","));
        const p: any = new Proxy({}, { ownKeys(t: any): any { return ["x", "y"]; } });
        console.log(Reflect.ownKeys(p).join(","));"#,
    );
    assert_eq!(out, ["a,b", "x,y"]);
}

#[test]
fn own_property_keys_invalid_duplicate_entries() {
    let out = attempting(
        r#"const p: any = new Proxy({}, { ownKeys(t: any): any { return ["a", "a"]; } });
        attempt("keys", () => Reflect.ownKeys(p).join(","));"#,
    );
    assert_eq!(out, ["keys=throw:TypeError"]);
}

#[test]
fn own_property_keys_invalid_dropping_a_non_configurable_key() {
    let out = attempting(
        r#"const target: any = {};
        Object.defineProperty(target, "k", { value: 1, configurable: false });
        const p: any = new Proxy(target, { ownKeys(t: any): any { return []; } });
        attempt("keys", () => Reflect.ownKeys(p).join(","));"#,
    );
    assert_eq!(out, ["keys=throw:TypeError"]);
}

#[test]
fn own_property_keys_invalid_for_a_non_extensible_target() {
    let out = attempting(
        r#"const target: any = { a: 1 };
        Object.preventExtensions(target);
        // Dropping a configurable key of a non-extensible target is refused...
        const dropper: any = new Proxy(target, { ownKeys(t: any): any { return []; } });
        attempt("drop", () => Reflect.ownKeys(dropper).join(","));
        // ...and so is inventing one.
        const inventor: any = new Proxy(target, {
            ownKeys(t: any): any { return ["a", "b"]; },
        });
        attempt("invent", () => Reflect.ownKeys(inventor).join(","));"#,
    );
    assert_eq!(out, ["drop=throw:TypeError", "invent=throw:TypeError"]);
}

// ---------------------------------------------------------------------------
// §10.5.12 [[Call]] and §10.5.13 [[Construct]]
// ---------------------------------------------------------------------------

#[test]
fn call_forwards_and_traps() {
    let out = lines(
        r#"function base(a: number, b: number): number { return a + b; }
        const forward: any = new Proxy(base, {});
        console.log(forward(1, 2));
        const log: string[] = [];
        const p: any = new Proxy(base, {
            apply(t: any, thisArg: any, args: any): any {
                log.push(String(Array.isArray(args)) + ":" + String(args.length));
                return 99;
            },
        });
        console.log(p(4, 5));
        console.log(Reflect.apply(p, null, [1]));
        console.log(log.join("|"));"#,
    );
    assert_eq!(out, ["3", "99", "99", "true:2|true:1"]);
}

#[test]
fn call_on_a_proxy_over_a_non_callable_is_a_type_error() {
    // The `apply` trap is not even looked up: a proxy has `[[Call]]` only when
    // its target had one when the proxy was created (§10.5.14 step 6).
    let out = attempting(
        r#"let reached = "no";
        const p: any = new Proxy({}, {
            apply(t: any, thisArg: any, args: any): any { reached = "yes"; return 1; },
        });
        attempt("call", () => p());
        console.log(reached);"#,
    );
    assert_eq!(out, ["call=throw:TypeError", "no"]);
}

#[test]
fn construct_forwards_and_traps() {
    let out = lines(
        r#"class Base { n: number; constructor(n: number) { this.n = n; } }
        const forward: any = new Proxy(Base, {});
        const built: any = new forward(3);
        console.log(built.n);
        const log: string[] = [];
        let target: any = null;
        const p: any = new Proxy(Base, {
            construct(t: any, args: any, nt: any): any {
                log.push(String(args.length));
                target = nt;
                return { n: 7 };
            },
        });
        const made: any = new p(1, 2);
        console.log(made.n);
        console.log(log.join("|"));
        console.log(target === p);"#,
    );
    assert_eq!(out, ["3", "7", "2", "true"]);
}

#[test]
fn construct_invalid_non_object_result() {
    let out = attempting(
        r#"class Base { n: number; constructor(n: number) { this.n = n; } }
        const num: any = new Proxy(Base, {
            construct(t: any, args: any, nt: any): any { return 5; },
        });
        attempt("number", () => new num(1));
        const undef: any = new Proxy(Base, {
            construct(t: any, args: any, nt: any): any { return undefined; },
        });
        attempt("undefined", () => new undef(1));"#,
    );
    assert_eq!(out, ["number=throw:TypeError", "undefined=throw:TypeError"]);
}

#[test]
fn construct_on_a_proxy_over_a_non_constructor_is_a_type_error() {
    // An arrow is callable but not constructible, so the trap never runs
    // (§10.5.14 step 7).
    let out = attempting(
        r#"let reached = "no";
        const arrow: any = () => 1;
        const p: any = new Proxy(arrow, {
            construct(t: any, args: any, nt: any): any { reached = "yes"; return { a: 1 }; },
        });
        attempt("new", () => new p());
        console.log(reached);"#,
    );
    assert_eq!(out, ["new=throw:TypeError", "no"]);
}

// ---------------------------------------------------------------------------
// Nesting and revocation
// ---------------------------------------------------------------------------

#[test]
fn a_nested_proxy_calls_the_inner_trap_the_number_of_times_the_spec_says() {
    // The outer `[[GetOwnProperty]]` runs its trap once; the trap forwards to
    // the inner proxy (one inner call); then the outer invariant check reads
    // `target.[[GetOwnProperty]]`, which is the inner proxy again.
    let out = lines(
        r#"const log: string[] = [];
        const inner: any = new Proxy({ k: 1 }, {
            getOwnPropertyDescriptor(t: any, k: any): any {
                log.push("inner:" + String(k));
                return Reflect.getOwnPropertyDescriptor(t, k);
            },
        });
        const outer: any = new Proxy(inner, {
            getOwnPropertyDescriptor(t: any, k: any): any {
                log.push("outer:" + String(k));
                return Reflect.getOwnPropertyDescriptor(t, k);
            },
        });
        const d: any = Object.getOwnPropertyDescriptor(outer, "k");
        console.log(d.value);
        console.log(log.join("|"));"#,
    );
    assert_eq!(out, ["1", "outer:k|inner:k|inner:k"]);
}

#[test]
fn a_revoked_proxy_keeps_its_call_brand() {
    // `revoke()` swaps in an empty target, so callability had to be recorded
    // at creation: `typeof` stays `"function"` and the call reports the
    // revocation rather than "not a function".
    let out = attempting(
        r#"function base(): number { return 1; }
        const r: any = Proxy.revocable(base, {});
        console.log(typeof r.proxy);
        r.revoke();
        console.log(typeof r.proxy);
        attempt("call", () => r.proxy());
        attempt("get", () => r.proxy.x);"#,
    );
    assert_eq!(
        out,
        [
            "function",
            "function",
            "call=throw:TypeError",
            "get=throw:TypeError"
        ]
    );
}

// ---------------------------------------------------------------------------
// Consumers of the internal methods: assignment, IsArray, instanceof, a call
// ---------------------------------------------------------------------------

#[test]
fn a_refused_assignment_throws_where_reflect_set_answers_false() {
    let out = attempting(
        r#"const target: any = { a: 1 };
        const p: any = new Proxy(target, { set(t: any, k: any, v: any): boolean { return false; } });
        console.log(Reflect.set(p, "a", 2));
        attempt("named", () => { p.a = 3; return "stored"; });
        const sym: any = Symbol("s");
        attempt("symbol", () => { p[sym] = 4; return "stored"; });
        const child: any = Object.create(p);
        attempt("inherited", () => { child.z = 5; return "stored"; });
        const typed = new Proxy(target, { set(t: any, k: any, v: any): boolean { return false; } });
        attempt("typed", () => { typed.a = 6; return "stored"; });
        console.log(target.a);"#,
    );
    assert_eq!(
        out,
        [
            "false",
            "named=throw:TypeError",
            "symbol=throw:TypeError",
            "inherited=throw:TypeError",
            "typed=throw:TypeError",
            "1"
        ]
    );
}

#[test]
fn is_array_and_instanceof_refuse_a_revoked_proxy() {
    let out = attempting(
        r#"const list: any = Proxy.revocable([1], {});
        const plain: any = Proxy.revocable({}, {});
        const outer: any = new Proxy(list.proxy, {});
        attempt("isArray_before", () => Array.isArray(outer));
        attempt("instanceof_before", () => outer instanceof Array);
        list.revoke();
        plain.revoke();
        attempt("isArray", () => Array.isArray(list.proxy));
        attempt("isArray_outer", () => Array.isArray(outer));
        attempt("instanceof", () => plain.proxy instanceof Object);"#,
    );
    assert_eq!(
        out,
        [
            "isArray_before=ok:true",
            "instanceof_before=ok:true",
            "isArray=throw:TypeError",
            "isArray_outer=throw:TypeError",
            "instanceof=throw:TypeError"
        ]
    );
}

#[test]
fn a_trap_that_revokes_completes_and_the_next_operation_throws() {
    // §10.5.12 reads the handler and the target once, before the call.
    let out = attempting(
        r#"const call: any = Proxy.revocable(function (x: number) { return x * 2; }, {
            apply(t: any, thisArg: any, args: any): any {
                call.revoke();
                return Reflect.apply(t, thisArg, args) + 1;
            },
        });
        attempt("apply", () => call.proxy(10));
        attempt("apply_again", () => call.proxy(10));
        const proto: any = Proxy.revocable({}, {
            getPrototypeOf(t: any): any { proto.revoke(); return Reflect.getPrototypeOf(t); },
        });
        attempt("getProto", () => proto.proxy instanceof Object);
        attempt("getProto_again", () => proto.proxy instanceof Object);"#,
    );
    assert_eq!(
        out,
        [
            "apply=ok:21",
            "apply_again=throw:TypeError",
            "getProto=ok:true",
            "getProto_again=throw:TypeError"
        ]
    );
}

// ---------------------------------------------------------------------------
// §7.3.15 / §7.3.16 integrity levels over a proxy
// ---------------------------------------------------------------------------

#[test]
fn integrity_levels_run_over_the_proxys_own_internal_methods() {
    // `Object.isFrozen` / `isSealed` answered `true` for every proxy, and
    // `freeze` / `seal` froze the proxy record rather than the target.
    let out = lines(
        r#"const target: any = { a: 1 };
        const p: any = new Proxy(target, {});
        console.log(Object.isFrozen(p), Object.isSealed(p));
        Object.freeze(p);
        console.log(Object.isFrozen(p), Object.isSealed(p));
        console.log(Object.isExtensible(target));"#,
    );
    assert_eq!(out, ["false false", "true true", "false"]);
}

#[test]
fn set_integrity_level_runs_the_traps_in_specification_order() {
    let out = lines(
        r#"const log: string[] = [];
        const target: any = { a: 1 };
        const p: any = new Proxy(target, {
            preventExtensions(t: any): boolean {
                log.push("prevent");
                return Reflect.preventExtensions(t);
            },
            ownKeys(t: any): any { log.push("ownKeys"); return Reflect.ownKeys(t); },
            getOwnPropertyDescriptor(t: any, k: any): any {
                log.push("gopd:" + String(k));
                return Reflect.getOwnPropertyDescriptor(t, k);
            },
            defineProperty(t: any, k: any, d: any): boolean {
                log.push("define:" + String(k));
                return Reflect.defineProperty(t, k, d);
            },
        });
        Object.freeze(p);
        console.log(log.join("|"));"#,
    );
    // §7.3.15: PreventExtensions, OwnPropertyKeys, then per key
    // GetOwnProperty and DefineOwnProperty. The invariant checks read the
    // *target* back, not the proxy, so they add no trap calls.
    assert_eq!(out, ["prevent|ownKeys|gopd:a|define:a"]);
}

#[test]
fn a_class_instance_handler_receives_itself_as_this() {
    let out = lines(
        r#"class Handler {
            get(_t: any, k: any): string { return "class:" + String(k); }
        }
        const p: any = new Proxy({ a: 1 }, new Handler() as any);
        console.log(p.a);"#,
    );
    assert_eq!(out, ["class:a"]);
}

#[test]
fn extra_proxy_constructor_arguments_are_evaluated_and_ignored() {
    let out = lines(
        r#"let extras = 0;
        const p: any = new (Proxy as any)({ a: 1 }, {}, (extras = extras + 1));
        console.log(p.a, extras);"#,
    );
    assert_eq!(out, ["1 1"]);
}

#[test]
fn a_get_prototype_of_trap_answering_undefined_throws() {
    let out = attempting(
        r#"attempt("undef", () =>
            Object.getPrototypeOf(new Proxy({}, { getPrototypeOf(): any { return undefined; } })));"#,
    );
    assert_eq!(out, ["undef=throw:TypeError"]);
}

#[test]
fn a_trapless_set_asks_the_proxy_for_the_receivers_property() {
    let out = lines(
        r#"const log: string[] = [];
        const p: any = new Proxy({ a: 1 } as any, {
            getOwnPropertyDescriptor(t: any, k: any): any {
                log.push("gopd:" + String(k));
                return Reflect.getOwnPropertyDescriptor(t, k);
            },
            defineProperty(t: any, k: any, d: any): boolean {
                log.push("define:" + String(k));
                return Reflect.defineProperty(t, k, d);
            },
        });
        console.log(Reflect.set(p, "a", 9), p.a);
        console.log(log.join("|"));"#,
    );
    assert_eq!(out, ["true 9", "gopd:a|define:a"]);
}

#[test]
fn a_set_reaching_a_proxy_prototype_runs_its_trap_with_the_child() {
    let out = lines(
        r#"let seen = "none";
        const proto: any = new Proxy({} as any, {
            set(t: any, k: any, v: any, r: any): boolean {
                seen = String(k) + ":" + String(r === child);
                return true;
            },
        });
        const child: any = Object.create(proto);
        console.log(Reflect.set(child, "fresh", 1), seen);
        console.log(Object.getOwnPropertyNames(child).length);"#,
    );
    assert_eq!(out, ["true fresh:true", "0"]);
}

#[test]
fn for_in_reads_a_proxy_prototype_through_its_traps() {
    let out = lines(
        r#"const log: string[] = [];
        const proto: any = new Proxy({ inherited: 1 } as any, {
            ownKeys(t: any): any { log.push("ownKeys"); return Reflect.ownKeys(t); },
            getPrototypeOf(t: any): any { log.push("getProto"); return Reflect.getPrototypeOf(t); },
            getOwnPropertyDescriptor(t: any, k: any): any {
                log.push("gopd:" + String(k));
                return Reflect.getOwnPropertyDescriptor(t, k);
            },
            has(t: any, k: any): boolean { log.push("has"); return Reflect.has(t, k); },
        });
        const child: any = Object.create(proto);
        child.own = 2;
        const names: string[] = [];
        for (const k in child) names.push(k);
        console.log(names.join("|"));
        console.log(log.join(","));"#,
    );
    assert_eq!(out, ["own|inherited", "ownKeys,getProto,gopd:inherited"]);
}

#[test]
fn index_reads_length_and_name_go_through_a_proxy() {
    let out = lines(
        r#"const p: any = new Proxy([10, 20] as any, {});
        console.log(p[1], JSON.stringify(new Proxy(p, {})));
        function nested(x: number): number { return x + 1; }
        const f: any = new Proxy(new Proxy(nested as any, {}), {});
        console.log(f.name, f.length);
        console.log(([] as any[]).concat(new Proxy(p, {}) as any).join("/"));
        console.log(Object.prototype.toString.call(new Proxy(p, {})));"#,
    );
    assert_eq!(out, ["20 [10,20]", "nested 1", "10/20", "[object Array]"]);
}

#[test]
fn forwarding_construct_reads_the_prototype_from_the_proxy() {
    let out = lines(
        r#"const log: string[] = [];
        function C(this: any) { this.v = 1; }
        const P: any = new Proxy(C as any, {
            get(t: any, k: any, r: any): any { log.push(String(k)); return Reflect.get(t, k, r); },
        });
        const made: any = new P();
        console.log(made.v, made instanceof (C as any));
        console.log(log[0]);"#,
    );
    assert_eq!(out, ["1 true", "prototype"]);
}

// ---------------------------------------------------------------------------
// Generic array algorithms over a proxy, and element attributes behind one
// ---------------------------------------------------------------------------

/// A proxy over `[10, 20]` that records its `get` and `has` traps.
const WATCHED: &str = r#"const log: string[] = [];
const p: any = new Proxy([10, 20] as any, {
    get(t: any, k: any, r: any): any { log.push("get:" + String(k)); return Reflect.get(t, k, r); },
    has(t: any, k: any): boolean { log.push("has:" + String(k)); return Reflect.has(t, k); },
});
"#;

fn watching(body: &str) -> Vec<String> {
    let mut src = String::from(WATCHED);
    src.push_str(body);
    run_with_std(&src)
}

#[test]
fn borrowed_searches_test_each_index_of_a_proxy_before_reading_it() {
    let out = watching(
        r#"console.log(Array.prototype.indexOf.call(p, 20), log.join(","));
        log.length = 0;
        console.log(Array.prototype.lastIndexOf.call(p, 10), log.join(","));
        log.length = 0;
        console.log(Array.prototype.includes.call(p, 99), log.join(","));"#,
    );
    assert_eq!(
        out,
        [
            "1 get:length,has:0,get:0,has:1,get:1",
            "0 get:length,has:1,get:1,has:0,get:0",
            "false get:length,get:0,get:1",
        ]
    );
}

#[test]
fn for_of_and_spread_walk_a_proxy_over_an_array_live() {
    let out = watching(
        r#"const seen: any[] = [];
        for (const v of p) seen.push(v);
        console.log(seen.join("/"), log.join(","));
        log.length = 0;
        console.log([...(p as number[])].join("/"), log.join(","));"#,
    );
    let trace = "10/20 get:Symbol(Symbol.iterator),get:length,get:0,get:length,get:1,get:length";
    assert_eq!(out, [trace, trace]);
}

#[test]
fn leaving_for_of_over_a_proxy_early_calls_no_return() {
    let out = watching(
        r#"for (const v of p) break;
        console.log(log.join(","));"#,
    );
    assert_eq!(out, ["get:Symbol(Symbol.iterator),get:length,get:0"]);
}

#[test]
fn a_non_configurable_element_stops_a_length_shrink() {
    let out = lines(
        r#"const a: any = [1, 2, 3];
        Object.defineProperty(a, "1", { configurable: false });
        console.log(Reflect.set(new Proxy(a, {}), "length", 0), a.length, a.join("/"));
        console.log(Reflect.deleteProperty(a, "1"));
        console.log(Object.getOwnPropertyDescriptor(a, "1")!.configurable);
        console.log(Reflect.defineProperty(a, "length", { value: 0 }), a.length);"#,
    );
    assert_eq!(out, ["false 2 1/2", "false", "false", "false 2"]);
}

#[test]
fn a_typed_array_with_an_expando_keeps_its_element_descriptors() {
    let out = lines(
        r#"const ta: any = new Uint8Array([10, 20]);
        ta.note = "N";
        const p: any = new Proxy(ta, {});
        console.log(Object.getOwnPropertyDescriptor(ta, "1")!.value);
        console.log(JSON.stringify(p));"#,
    );
    assert_eq!(out, ["20", "{\"0\":10,\"1\":20,\"note\":\"N\"}"]);
}

// ---------------------------------------------------------------------------
// Copies, `instanceof` and callable proxies
// ---------------------------------------------------------------------------

#[test]
fn copying_a_proxy_asks_for_its_keys_once() {
    let out = lines(
        r#"const log: string[] = [];
        const target: any = { a: 1 };
        const sym = Symbol("s");
        target[sym] = 2;
        Object.defineProperty(target, "hidden", { value: 3, enumerable: false, configurable: true });
        const p: any = new Proxy(target, {
            ownKeys(t: any): any { log.push("ownKeys"); return Reflect.ownKeys(t); },
            getOwnPropertyDescriptor(t: any, k: any): any { log.push("gopd:" + String(k)); return Reflect.getOwnPropertyDescriptor(t, k); },
            get(t: any, k: any, r: any): any { log.push("get:" + String(k)); return Reflect.get(t, k, r); },
        });
        const copy: any = { ...p };
        console.log(log.join(","), copy.a, copy[sym]);
        log.length = 0;
        Object.assign({}, p);
        console.log(log.join(","));"#,
    );
    assert_eq!(out, ["ownKeys,gopd:a,get:a,gopd:hidden,gopd:Symbol(s),get:Symbol(s) 1 2", "ownKeys,gopd:a,get:a,gopd:hidden,gopd:Symbol(s),get:Symbol(s)"]);
}

#[test]
fn get_own_property_descriptors_of_a_proxy_reads_no_value() {
    let out = lines(
        r#"const log: string[] = [];
        const target: any = { a: 1 };
        const sym = Symbol("s");
        target[sym] = 2;
        Object.defineProperty(target, "hidden", { value: 3, enumerable: false, configurable: true });
        const p: any = new Proxy(target, {
            ownKeys(t: any): any { log.push("ownKeys"); return Reflect.ownKeys(t); },
            getOwnPropertyDescriptor(t: any, k: any): any { log.push("gopd:" + String(k)); return Reflect.getOwnPropertyDescriptor(t, k); },
            get(t: any, k: any, r: any): any { log.push("get:" + String(k)); return Reflect.get(t, k, r); },
        });
        const all: any = Object.getOwnPropertyDescriptors(p);
        console.log(log.join(","), all.hidden.value, all[sym].value);"#,
    );
    assert_eq!(out, ["ownKeys,gopd:a,gopd:hidden,gopd:Symbol(s) 3 2"]);
}

#[test]
fn instanceof_takes_a_proxy_on_the_right() {
    let out = lines(
        r#"function Sum(this: any): void {}
        const P: any = new Proxy(Sum, {});
        const made: any = new P();
        console.log(made instanceof P, made instanceof Sum, ({} as any) instanceof P);
        class Klass { v: number = 1; }
        const K: any = new Proxy(Klass, {});
        console.log(new Klass() instanceof K, ({} as any) instanceof K);"#,
    );
    assert_eq!(out, ["true true false", "true false"]);
}

#[test]
fn a_proxy_over_a_method_shorthand_is_not_a_constructor() {
    let out = lines(
        r#"const host = { m() { return "M"; } };
        const p: any = new Proxy(host.m, { construct() { return {}; } });
        try { new p(); console.log("constructed"); } catch (e: any) { console.log(e.name); }
        console.log(p());"#,
    );
    assert_eq!(out, ["TypeError", "M"]);
}

#[test]
fn the_apply_trap_receives_this_as_the_call_site_gave_it() {
    let out = lines(
        r#"function f(this: any): void {}
        const seen: string[] = [];
        const p: any = new Proxy(f, {
            apply(t: any, self: any, args: any): any { seen.push(self === null ? "null" : typeof self); return args.length; },
        });
        console.log(p(1, 2), p.call({}, 3), p.apply(null, [4, 5]), Reflect.apply(p, undefined, []));
        console.log(seen.join(","));"#,
    );
    assert_eq!(out, ["2 1 2 0", "undefined,object,null,undefined"]);
}

#[test]
fn a_trapless_call_forwards_this_and_bind_goes_through_the_proxy() {
    let out = lines(
        r#"function who(this: any, a: number): string { return this.name + a; }
        const p: any = new Proxy(who, {});
        console.log(p.call({ name: "c" }, 1), p.apply({ name: "a" }, [2]), p.bind({ name: "b" })(3));"#,
    );
    assert_eq!(out, ["c1 a2 b3"]);
}

#[test]
fn reflect_construct_takes_a_proxy_and_another_new_target() {
    let out = lines(
        r#"function Base(this: any): void { this.b = 1; }
        let seen = false;
        function Other(this: any): void {}
        (Other as any).prototype.marker = "OTHER";
        const p: any = new Proxy(Base, {
            construct(t: any, args: any, nt: any): any { seen = nt === Other; return Reflect.construct(t, args, nt); },
        });
        const made: any = Reflect.construct(p, [], Other);
        console.log(seen, made.b, made.marker);
        const bound: any = new Proxy((Base as any).bind(null), {});
        console.log(new bound().b);"#,
    );
    assert_eq!(out, ["true 1 OTHER", "1"]);
}

#[test]
fn a_trapless_proxy_over_a_wrapper_reads_and_writes_it() {
    let out = lines(
        r#"const s: any = new Proxy(new String("ab"), {});
        console.log(JSON.stringify(Object.assign({}, s)), s[1], s.length);
        const n: any = new Proxy(new Number(3), {});
        Object.assign(n, { extra: "E" });
        console.log(n.extra, Object.keys(n).join("|"));"#,
    );
    // §10.4.3.5 for the string's own properties, §10.1.9.2 for the write.
    assert_eq!(out, [r#"{"0":"a","1":"b"} b 2"#, "E extra"]);
}

#[test]
fn a_proxy_over_a_bare_object_has_no_primitive_value() {
    let out = attempting(
        r#"const seen: string[] = [];
        const p: any = new Proxy(Object.create(null), {
            get(t: any, k: any, r: any): any { seen.push(String(k)); return Reflect.get(t, k, r); },
        });
        attempt("concat", () => p + "");
        console.log(seen.join(","));
        attempt("string", () => String(p));"#,
    );
    // §7.1.1.1 OrdinaryToPrimitive step 4, with no inherited `toString`.
    assert_eq!(
        out,
        [
            "concat=throw:TypeError",
            "Symbol(Symbol.toPrimitive),valueOf,toString",
            "string=throw:TypeError"
        ]
    );
}

// ---------------------------------------------------------------------------
// A proxy where a function or a class is expected
// ---------------------------------------------------------------------------

#[test]
fn a_callable_proxy_is_an_array_callback_and_binds() {
    let out = lines(
        r#"function sum(a: number, b: number): number { return a + b; }
        const double: any = new Proxy((x: number) => x * 2, {});
        const nested: any = new Proxy(double, {});
        const plain: any = new Proxy(sum, {});
        console.log([1, 2, 3].map(double as any).join("|"), [1, 2].map(nested as any).join("|"));
        console.log(plain.bind(null, 10)(5));"#,
    );
    assert_eq!(out, ["2|4|6 2|4", "15"]);
}

#[test]
fn a_class_over_a_proxy_reads_statics_through_the_get_trap() {
    let out = lines(
        r#"class Base {
            static kind = "BASE";
            static make(): string { return "made"; }
        }
        const log: string[] = [];
        const P: any = new Proxy(Base, {
            get(t: any, k: any, r: any): any { log.push(String(k)); return Reflect.get(t, k, r); },
        });
        class Derived extends P {}
        console.log((Derived as any).kind, (Derived as any).make());
        console.log(log.join(","));"#,
    );
    assert_eq!(out, ["BASE made", "prototype,kind,make"]);
}

#[test]
fn a_trapless_construct_takes_the_prototype_of_a_function_new_target() {
    let out = lines(
        r#"function Base(this: any) { this.v = 1; }
        function Other(this: any) {}
        const P: any = new Proxy(Base as any, {});
        const made: any = Reflect.construct(P, [], Other as any);
        console.log(made.v, made instanceof (Other as any), made instanceof (Base as any));"#,
    );
    assert_eq!(out, ["1 true false"]);
}

#[test]
fn instanceof_a_proxied_bound_class_uses_the_inherited_prototype() {
    let out = lines(
        r#"class Animal {}
        class Dog extends Animal {}
        const bound: any = (Dog as any).bind(null);
        console.log(new Dog() instanceof (new Proxy(bound, {}) as any));"#,
    );
    assert_eq!(out, ["true"]);
}

#[test]
fn a_typed_proxy_call_passes_undefined_as_this() {
    let out = lines(
        r#"function f(): number { return 1; }
        const p = new Proxy(f, {
            apply(t: any, thisArg: any, args: any): any { return String(thisArg); },
        });
        console.log(p());"#,
    );
    assert_eq!(out, ["undefined"]);
}

#[test]
fn object_rest_over_a_proxy_copies_through_the_traps() {
    let out = lines(
        r#"const log: string[] = [];
        const p: any = new Proxy({ a: 1, b: 2 } as any, {
            ownKeys(t: any): any { log.push("ownKeys"); return Reflect.ownKeys(t); },
            getOwnPropertyDescriptor(t: any, k: any): any {
                log.push("gopd:" + String(k));
                return Reflect.getOwnPropertyDescriptor(t, k);
            },
            get(t: any, k: any): any { log.push("get:" + String(k)); return t[k]; },
        });
        const { a, ...rest } = p;
        console.log(a, Object.keys(rest).join("+"), log.join(","));"#,
    );
    assert_eq!(out, ["1 b get:a,ownKeys,gopd:b,get:b"]);
}

#[test]
fn iterating_a_proxied_map_is_a_type_error() {
    let out = attempting(
        r#"const p: any = new Proxy(new Map<string, number>([["a", 1]]) as any, {});
        attempt("iterate", () => { let n = 0; for (const e of p) n++; return n; });"#,
    );
    assert_eq!(out, ["iterate=throw:TypeError"]);
}

#[test]
fn a_map_has_the_members_of_its_prototype_through_a_proxy() {
    let out = lines(
        r#"const p: any = new Proxy(new Map<string, number>() as any, {
            has(t: any, k: any): boolean { return Reflect.has(t, k); },
        });
        console.log("get" in p, "size" in p, "nope" in p);"#,
    );
    assert_eq!(out, ["true true false"]);
}

#[test]
fn array_destructuring_a_proxy_asserted_as_an_array_uses_its_iterator() {
    let out = lines(
        r#"const p: any = new Proxy({} as any, {
            get(t: any, k: any): any {
                if (k === Symbol.iterator) return function* () { yield "p"; yield "q"; };
                return undefined;
            },
        });
        const [x, y] = p as any[];
        console.log(x, y);"#,
    );
    assert_eq!(out, ["p q"]);
}

#[test]
fn for_in_over_a_proxy_lists_every_level_before_describing_a_key() {
    let out = lines(
        r#"const log: string[] = [];
        function level(target: any, tag: string): any {
            return new Proxy(target, {
                ownKeys(t: any): any { log.push("ownKeys" + tag); return Reflect.ownKeys(t); },
                getPrototypeOf(t: any): any { log.push("proto" + tag); return Reflect.getPrototypeOf(t); },
                getOwnPropertyDescriptor(t: any, k: any): any {
                    log.push("gopd" + tag + ":" + String(k));
                    return Reflect.getOwnPropertyDescriptor(t, k);
                },
            });
        }
        const childTarget: any = { shared: "C", own: 1 };
        Object.setPrototypeOf(childTarget, level({ shared: "P", above: 2 }, "P"));
        const child: any = level(childTarget, "C");
        log.length = 0;
        const names: string[] = [];
        for (const k in child) names.push(k);
        console.log(names.join("|"));
        console.log(log.join(","));"#,
    );
    assert_eq!(
        out,
        [
            "shared|own|above",
            "ownKeysC,protoC,ownKeysP,protoP,gopdC:shared,gopdC:own,gopdC:above,protoC,gopdP:above"
        ]
    );
}

#[test]
fn for_in_over_a_proxy_skips_hidden_symbol_and_deleted_keys() {
    let out = lines(
        r#"function names(o: any): string {
            const found: string[] = [];
            for (const k in o) found.push(k);
            return found.join("|");
        }
        const hidden: any = new Proxy({ a: 1, b: 2, [Symbol("s")]: 3 } as any, {
            getOwnPropertyDescriptor(t: any, k: any): any {
                const d: any = Reflect.getOwnPropertyDescriptor(t, k);
                if (k === "a" && d) d.enumerable = false;
                return d;
            },
        });
        console.log(names(hidden));
        const invented: any = new Proxy({} as any, {
            ownKeys(): any { return ["10", "b", "2", "a"]; },
            getOwnPropertyDescriptor(): any {
                return { value: 1, enumerable: true, configurable: true, writable: true };
            },
        });
        console.log(names(invented));
        const mutating: any = new Proxy({ a: 1, b: 2, c: 3 } as any, {});
        const visited: string[] = [];
        for (const k in mutating) {
            visited.push(k);
            Reflect.deleteProperty(mutating, "c");
        }
        console.log(visited.join("|"));"#,
    );
    assert_eq!(out, ["b", "10|b|2|a", "a|b"]);
}

#[test]
fn an_omitted_optional_array_parameter_stays_undefined_in_a_closure() {
    let out = lines(
        r#"function probe(keys?: any[]): () => string {
            return () => String(keys === undefined);
        }
        console.log(probe()(), probe([1])());"#,
    );
    assert_eq!(out, ["true false"]);
}

#[test]
fn json_reads_a_proxied_string_wrapper_by_code_unit() {
    let out = lines(r#"console.log(JSON.stringify(new Proxy(new String("hi") as any, {})));"#);
    assert_eq!(out, [r#"{"0":"h","1":"i"}"#]);
}
