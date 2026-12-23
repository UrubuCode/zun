//! `new.target` inside a class constructor is the receiver's own class, not a
//! property the program can rewrite.
//!
//! Sema used to lower `new.target` to `box(this).constructor.__classDesc`: two
//! `DynamicGet`s through the prototype chain, so `C.prototype.constructor` was
//! the engine's record of it and any program could assign it. node v25.9.0 and
//! Bun answer `true` / `"function"` for the two reproducers below; Zun answered
//! `false` and `"number"` -- and `typeof new.target` cannot be `"number"` in
//! JavaScript, so the second read had found the forged `__classDesc` key on the
//! program's own object.
//!
//! It is now one native read of the receiver's header rid
//! (`newTarget.newTargetClass`), the fact the engine already stores and no
//! program can write.
//!
//! The `new.target` paths that do not go through this lowering (a plain
//! function with and without `new`, a derived constructor, an arrow inside a
//! constructor) are pinned here too, since a lowering that answered `undefined`
//! everywhere would satisfy the reproducers and break the language.

mod common;
use common::*;

#[test]
fn reassigning_the_prototype_constructor_does_not_move_new_target() {
    // node: `true`, `false`. Zun answered `false`, `true` before the change:
    // the reassigned `constructor` was read as the instantiated class.
    let out = run_with_std(
        r#"class A { seen: any = null; constructor() { this.seen = new.target; } }
        class B {}
        function main() {
            (A.prototype as any).constructor = B;
            print((new A().seen as any) === (A as any));
            print((new A().seen as any) === (B as any));
        }"#,
    );
    assert_eq!(out, ["true", "false"]);
}

#[test]
fn a_forged_class_descriptor_key_is_not_a_new_target() {
    // The worst shape: the program's own object carries the key the second read
    // looked for, so `new.target` became a number. node: `"function"`, `true`.
    // Zun answered `"number"`, `false`.
    let out = run_with_std(
        r#"class C { t: any = null; constructor() { this.t = new.target; } }
        function main() {
            (C.prototype as any).constructor = { __classDesc: 5 } as any;
            print(typeof (new C().t as any));
            print((new C().t as any) === (C as any));
        }"#,
    );
    assert_eq!(out, ["function", "true"]);
}

#[test]
fn an_untouched_constructor_still_sees_its_own_class() {
    // The regression floor: the common case was already right and must stay so.
    // node: `true`, `false`.
    let out = run_with_std(
        r#"class D { t: any = null; constructor() { this.t = new.target; } }
        class Other {}
        function main() {
            print((new D().t as any) === (D as any));
            print((new D().t as any) === (Other as any));
        }"#,
    );
    assert_eq!(out, ["true", "false"]);
}

#[test]
fn a_derived_constructor_sees_the_most_derived_class() {
    // `new.target` is not the class whose constructor body is running: through a
    // `super(...)` chain the base constructor still sees the derived class. The
    // header rid carries that because the instance is allocated for the derived
    // class. node: `true`, `false`, `true`.
    let out = run_with_std(
        r#"class Base { t: any = null; constructor() { this.t = new.target; } }
        class Derived extends Base {}
        function main() {
            print(((new Derived() as any).t as any) === (Derived as any));
            print(((new Derived() as any).t as any) === (Base as any));
            print((new Base().t as any) === (Base as any));
        }"#,
    );
    assert_eq!(out, ["true", "false", "true"]);
}

#[test]
fn an_arrow_inside_a_constructor_inherits_new_target() {
    // The arrow reads `this` through its capture, which is what let it inherit
    // `new.target`; the native takes the same captured receiver. node: `true`.
    let out = run_with_std(
        r#"class Arrowed { t: any = null; constructor() { this.t = (() => new.target)(); } }
        function main() {
            print((new Arrowed().t as any) === (Arrowed as any));
        }"#,
    );
    assert_eq!(out, ["true"]);
}

#[test]
fn a_plain_function_keeps_its_own_new_target_path() {
    // A plain function does not use this lowering at all (the parser routes it
    // through `__zunTakeNewTarget`); pinned so the change is seen not to have
    // touched it. node: `undefined`, then `"function"`.
    let out = run_with_std(
        r#"function plain() { return new.target; }
        function main() {
            print(String((plain as any)()));
            print(typeof new (plain as any)());
        }"#,
    );
    assert_eq!(out, ["undefined", "function"]);
}

#[test]
fn reflect_construct_without_an_explicit_new_target_is_the_target() {
    // node: `true`. `Reflect.construct(D, [])` leaves newTarget defaulted to
    // the target, which is what the header rid says.
    let out = run_with_std(
        r#"class D { t: any = null; constructor() { this.t = new.target; } }
        function main() {
            print(((Reflect.construct(D, []) as any).t as any) === (D as any));
        }"#,
    );
    assert_eq!(out, ["true"]);
}

#[test]
fn reflect_construct_with_an_explicit_new_target_reports_it() {
    // This was pinned as a known divergence -- Zun answered `true`, `false`
    // where node answers `false`, `true` -- because `reflectConstructNew` ran
    // the constructor body and only *then* relinked the result's prototype, so
    // the body never saw the explicit newTarget.
    //
    // §13.3.12 reads the running context's [[NewTarget]], so it is recorded on
    // the instance before the body runs. Only a NewTarget that differs from the
    // class is stored; otherwise the header type id already is NewTarget, which
    // costs nothing on the typed path.
    let out = run_with_std(
        r#"class P { t: any = null; constructor() { this.t = new.target; } }
        class Q extends P {}
        function main() {
            let r = Reflect.construct(P, [], Q) as any;
            print((r.t as any) === (P as any));
            print((r.t as any) === (Q as any));
        }"#,
    );
    assert_eq!(out, ["false", "true"]);
}

#[test]
fn an_explicit_new_target_is_still_readable_after_construction() {
    // It lives on the instance, not in the frame: an arrow created in the
    // constructor and called afterwards still reads it.
    let out = run_with_std(
        r#"class P { f: any = null; constructor() { this.f = () => new.target; } }
        class Q extends P {}
        function main() {
            let r = Reflect.construct(P, [], Q) as any;
            print(((r.f as any)() as any) === (Q as any));
            print(((new P().f as any)() as any) === (P as any));
        }"#,
    );
    assert_eq!(out, ["true", "true"]);
}

#[test]
fn a_function_can_be_the_new_target_of_a_class() {
    let out = run_with_std(
        r#"class P { t: any = null; constructor() { this.t = new.target; } }
        function F() {}
        function main() {
            let r = Reflect.construct(P, [], F as any) as any;
            print((r.t as any) === (F as any));
        }"#,
    );
    assert_eq!(out, ["true"]);
}

#[test]
fn an_error_subclass_constructor_sees_its_own_class() {
    // The error family gets its descriptor off the realm global rather than the
    // plain `USER_CLASS_FLAG | rid`, so it is the case that proves the native
    // uses `canonical_class_descriptor` and not the raw rid. node: `true`.
    let out = run_with_std(
        r#"class MyError extends Error { t: any = null; constructor() { super("x"); this.t = new.target; } }
        function main() {
            print(((new MyError() as any).t as any) === (MyError as any));
        }"#,
    );
    assert_eq!(out, ["true"]);
}
