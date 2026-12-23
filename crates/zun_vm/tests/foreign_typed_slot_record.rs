//! A typed field slot keeps a coercion and records the foreign value beside it.
//!
//! TypeScript types are erased at run time, so JS may put `null` in a field
//! declared `age: number`. The slot is eight machine bytes of `f64` and has no
//! encoding for it. Until now every route refused the store: the typed `stfld`
//! threw, and the dynamic route reported it unhandled and let the write land on
//! an **expando** beside the slot — which listed the field twice in
//! `Object.keys`, was never invalidated by a later typed store, and left the
//! typed read answering the old value.
//!
//! What happens now (`zun_interp::value`):
//!
//! 1. the slot takes the kind's own coercion — ToNumber for a float (`null` is
//!    0, `undefined` is NaN), ToBoolean for a boolean, ToString for a string;
//! 2. the foreign value is recorded in the heap's `any_fields` side table,
//!    keyed by `(owner, slot)` exactly as an `any` field's value is;
//! 3. a **by-name** read (`(u as any).age`, `Object.keys`, `JSON.stringify`,
//!    a structured clone, a decorator's `access.get`) answers the recorded
//!    value, but only while the slot still holds that store's coercion, so a
//!    later typed store makes the record stale without the compiled store
//!    paying anything;
//! 4. a **typed** read keeps answering the coercion, in both tiers. That is
//!    deliberate: a compiled typed read loads an SSA value of a static kind and
//!    there is no general deopt, so a Tier 0 typed read that consulted the
//!    record would break interp/JIT equivalence. It is the same commitment a
//!    typed local or parameter already makes (`zun_sema::literal_field_ty`).
//!
//! Integer slots are **not** part of this: widening an `i32`'s arithmetic to
//! doubles because of one distant `as any` write is the thing this engine
//! exists not to do, so they keep their `TypeError`
//! (`typed_int_slot_refusal.rs`).
//!
//! Every fixture runs interpreted and JIT-bridged and the two must agree; each
//! names node's answer where Zun's differs.

use zun_interp::{run_with, CaptureOutput};

/// Standard TS through the OXC front end: these programs need classes with
/// constructors, `try`/`catch` and arrow functions.
const OXC: &str = "//oxc\n";

fn compile(src: &str) -> Vec<u8> {
    zun_compiler::compile_with_oxc(src, true)
        .expect("compiles")
        .write()
}

/// What a run observably did: its printed lines and how it ended.
type Outcome = (Vec<String>, Result<(), String>);

fn run_plain(bytes: &[u8]) -> Outcome {
    let module = zun_vm::load(bytes).unwrap();
    let mut out = CaptureOutput::default();
    let result = run_with(&module, &mut out, None)
        .map(|_| ())
        .map_err(|e| format!("{e:?}"));
    (out.lines, result)
}

fn run_hooked(bytes: &[u8]) -> Outcome {
    let mut out = CaptureOutput::default();
    let result = match zun_vm::execute_with(bytes, &mut out) {
        Ok(_) => Ok(()),
        Err(e) => Err(format!("{e:?}")),
    };
    (out.lines, result)
}

/// Run `src` interpreted and with the JIT bridged; both must agree and print
/// `want`, and the program must not fail.
fn agrees(name: &str, src: &str, want: &[&str]) {
    let bytes = compile(src);
    let plain = run_plain(&bytes);
    let hooked = run_hooked(&bytes);
    assert_eq!(plain, hooked, "{name}: the JIT run differs from Tier 0");
    assert_eq!(plain.1, Ok(()), "{name}: the program must not fail");
    assert_eq!(plain.0, want, "{name}: unexpected output");
}

/// `class User` with both fields assigned by the constructor, which is what
/// keeps `age` an unboxed `f64` slot rather than letting
/// `zun_sema::unset_fields` widen it. If a fixture below reports `null` where
/// it expects the coercion, the slot was widened and the fixture no longer
/// tests what it says it does.
const USER: &str = "class User {\n\
                    name: string;\n\
                    age: number;\n\
                    constructor(name: string, age: number) { this.name = name; this.age = age; }\n\
                    }\n";

// ---------------------------------------------------------------------------
// The coercion, the record, and the single key.
// ---------------------------------------------------------------------------

/// **The case this change exists for.** A foreign `null` in a `number` slot:
/// the by-name read answers `null`, the typed read answers the coercion, and
/// the field is listed exactly once.
///
/// node answers `null` to *both* reads (it has one read, not two) and otherwise
/// agrees line for line.
#[test]
fn a_foreign_null_into_a_number_field_is_recorded_and_listed_once() {
    agrees(
        "foreign null into a number field",
        &format!(
            "{OXC}{USER}\
             const u = new User(\"Bob\", 30);\n\
             (u as any).age = null;\n\
             console.log(\"by-name=\" + String((u as any).age));\n\
             console.log(\"typed=\" + String(u.age));\n\
             console.log(\"keys=\" + Object.keys(u).join(\",\"));\n\
             console.log(\"values=\" + Object.values(u).join(\",\"));\n\
             console.log(\"json=\" + JSON.stringify(u));\n"
        ),
        &[
            "by-name=null",
            // node: `null`. The slot is committed to ToNumber(null).
            "typed=0",
            // The duplicate `age` an expando used to add is gone.
            "keys=name,age",
            "values=Bob,",
            "json={\"name\":\"Bob\",\"age\":null}",
        ],
    );
}

/// `undefined` takes the other half of ToNumber, and the record still answers
/// `undefined` by name. node: `undefined` for both reads.
#[test]
fn a_foreign_undefined_into_a_number_field_coerces_to_nan() {
    agrees(
        "foreign undefined into a number field",
        &format!(
            "{OXC}{USER}\
             const u = new User(\"Bob\", 30);\n\
             (u as any).age = undefined;\n\
             console.log(\"by-name=\" + String((u as any).age));\n\
             console.log(\"typed=\" + String(u.age));\n\
             console.log(\"keys=\" + Object.keys(u).join(\",\"));\n"
        ),
        &["by-name=undefined", "typed=NaN", "keys=name,age"],
    );
}

/// The regression in `tests/classes/class-mixins-builtins-and-heritage.ts`,
/// reduced: a mixin chain constructs the base through `Reflect.construct`, the
/// base constructor stores a `null` into `age`, and `validate()` reads every
/// own value back by name. It died on line 2 of 59 before this.
#[test]
fn a_mixin_chain_sees_the_null_its_base_constructor_stored() {
    agrees(
        "mixin chain over a null field",
        &format!(
            "{OXC}{USER}\
             function Validatable(Base: any): any {{\n\
               return class extends Base {{\n\
                 validate(): boolean {{\n\
                   return Object.values(this as any).every((v: any) => v !== null && v !== undefined);\n\
                 }}\n\
               }};\n\
             }}\n\
             class RichUser extends Validatable(User) {{}}\n\
             const alice: any = new RichUser(\"Alice\", 30);\n\
             const bob: any = new RichUser(\"Bob\", null as any);\n\
             console.log(\"validate=\" + alice.validate());\n\
             console.log(\"validate-null=\" + bob.validate());\n\
             console.log(\"keys=\" + Object.keys(bob).join(\",\"));\n"
        ),
        &["validate=true", "validate-null=false", "keys=name,age"],
    );
}

// ---------------------------------------------------------------------------
// Invalidation: the record is checked against the slot, never cleared by hand.
// ---------------------------------------------------------------------------

/// A later typed store makes the record stale, because the slot no longer holds
/// the coercion the record was written with. The store happens inside a
/// function called past the tier-up threshold (2), so the JIT run performs it as
/// a raw store with no knowledge of the record — which is exactly the property
/// the value check buys.
#[test]
fn a_later_typed_store_invalidates_the_record() {
    agrees(
        "a later typed store invalidates the record",
        &format!(
            "{OXC}{USER}\
             function setAge(u: User, v: number): void {{ u.age = v; }}\n\
             const u = new User(\"Bob\", 30);\n\
             (u as any).age = null;\n\
             console.log(\"recorded=\" + String((u as any).age));\n\
             setAge(u, 1);\n\
             setAge(u, 2);\n\
             setAge(u, 3);\n\
             setAge(u, 42);\n\
             console.log(\"after=\" + String((u as any).age) + \"|\" + String(u.age));\n\
             (u as any).age = null;\n\
             console.log(\"again=\" + String((u as any).age));\n"
        ),
        &["recorded=null", "after=42|42", "again=null"],
    );
}

/// **A divergence from node, pinned rather than endorsed.** The record is
/// validated by comparing the slot against the coercion, so a later typed store
/// of *exactly* that coercion leaves it live. node answers `0` here.
///
/// Closing it would mean dropping the record on every typed store, which a
/// compiled raw store cannot do — so Tier 0 alone would do it and the two tiers
/// would stop agreeing. The divergence is the price of the equivalence.
#[test]
fn a_typed_store_of_the_coerced_value_does_not_invalidate_the_record() {
    agrees(
        "a typed store of the coerced value",
        &format!(
            "{OXC}{USER}\
             const u = new User(\"Bob\", 30);\n\
             (u as any).age = null;\n\
             u.age = 0;\n\
             console.log(\"by-name=\" + String((u as any).age));\n\
             console.log(\"typed=\" + String(u.age));\n"
        ),
        // node: `by-name=0`.
        &["by-name=null", "typed=0"],
    );
}

// ---------------------------------------------------------------------------
// The other coercing kinds, and the one that refuses.
// ---------------------------------------------------------------------------

/// A string slot takes ToString, which is what makes concatenation match node
/// (`"null!"`, `"undefined!"`). It used to take intern handle 0 — some
/// unrelated live string — for `null`, and the empty string for `undefined`.
#[test]
fn a_string_field_takes_to_string_and_records_the_nullish_value() {
    agrees(
        "nullish into a string field",
        &format!(
            "{OXC}class S {{ s: string = \"x\"; }}\n\
             const a = new S();\n\
             (a as any).s = null;\n\
             console.log(\"a-by-name=\" + String((a as any).s) + \" concat=\" + (a.s + \"!\"));\n\
             const b = new S();\n\
             (b as any).s = undefined;\n\
             console.log(\"b-by-name=\" + String((b as any).s) + \" concat=\" + (b.s + \"!\"));\n\
             console.log(\"keys=\" + Object.keys(a).join(\",\") + \" json=\" + JSON.stringify(a));\n"
        ),
        &[
            "a-by-name=null concat=null!",
            "b-by-name=undefined concat=undefined!",
            "keys=s json={\"s\":null}",
        ],
    );
}

/// A boolean slot takes ToBoolean, which is `false` for both nullish values, so
/// the record is the only thing that tells them apart.
#[test]
fn a_boolean_field_takes_to_boolean_and_records_the_nullish_value() {
    agrees(
        "nullish into a boolean field",
        &format!(
            "{OXC}class B {{ flag: boolean = true; }}\n\
             const a = new B();\n\
             (a as any).flag = null;\n\
             const b = new B();\n\
             (b as any).flag = undefined;\n\
             console.log(\"a=\" + String((a as any).flag) + \"|\" + String(a.flag));\n\
             console.log(\"b=\" + String((b as any).flag) + \"|\" + String(b.flag));\n"
        ),
        &["a=null|false", "b=undefined|false"],
    );
}

/// An integer slot still refuses: no coercion, a catchable `TypeError`, and the
/// slot keeps its exact value. The contrast that shows the coercion is a
/// *machine-type* rule and not a blanket one.
#[test]
fn an_integer_field_still_refuses_a_foreign_nullish_store() {
    agrees(
        "nullish into an integer field",
        &format!(
            "{OXC}class C {{ n: i32 = 1; }}\n\
             const c = new C();\n\
             try {{ (c as any).n = null; console.log(\"write=ok\"); }}\n\
             catch (e: any) {{ console.log(\"write!\" + e.name); }}\n\
             try {{ (c as any).n = undefined; console.log(\"write2=ok\"); }}\n\
             catch (e: any) {{ console.log(\"write2!\" + e.name); }}\n\
             console.log(\"read=\" + String(c.n) + \"|\" + String((c as any).n));\n\
             console.log(\"json=\" + JSON.stringify(c));\n"
        ),
        &[
            "write!TypeError",
            "write2!TypeError",
            "read=1|1",
            "json={\"n\":1}",
        ],
    );
}

// ---------------------------------------------------------------------------
// Equivalence on the route that exposes a pre-existing tier drift.
// ---------------------------------------------------------------------------

/// **Expected to fail, and wanted anyway.** Tier 0's `unbox.any` passes the raw
/// value through (`zun_interp::lib`, the `UnboxAny` arm) while Tier 1 coerces a
/// number at the unbox (`zun_codegen::translate::any`). So for
/// `const n: number = xs[0]` with a `null` element:
///
/// * Tier 0 binds `n` to `null`, the typed store records it, and the by-name
///   read answers `null` — which is node's answer;
/// * Tier 1 binds `n` to `0.0` before the store ever happens, so there is
///   nothing to record and the by-name read answers `0`.
///
/// The drift predates this change (Tier 0 used to *throw* on that store, which
/// was a different disagreement, not an agreement). The coercion at Tier 1's
/// unbox is not removable: the SSA slot has a static kind and there is no
/// general deopt, so closing this means either coercing at Tier 0's unbox too —
/// which loses node's answer on both tiers — or refusing to compile the method.
/// Recorded here so the decision is taken deliberately.
#[test]
#[ignore = "pre-existing tier drift: Tier 1 coerces at unbox.any, Tier 0 does not"]
fn an_unboxed_null_through_a_typed_local_agrees_across_tiers() {
    agrees(
        "unbox.any of a null through a typed local",
        &format!(
            "{OXC}{USER}\
             function store(u: User, xs: any[]): void {{\n\
               const n: number = xs[0];\n\
               u.age = n;\n\
             }}\n\
             const xs: any[] = [null];\n\
             for (let i = 0; i < 4; i = i + 1) {{\n\
               const u = new User(\"Bob\", 30);\n\
               store(u, xs);\n\
               console.log(\"i\" + i + \"=\" + String((u as any).age) + \"|\" + String(u.age));\n\
             }}\n"
        ),
        &[
            "i0=null|0",
            "i1=null|0",
            "i2=null|0",
            "i3=null|0",
        ],
    );
}
