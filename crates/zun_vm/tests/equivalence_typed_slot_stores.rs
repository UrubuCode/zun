//! Tier 0 / Tier 1 equivalence for what a typed class-field slot admits.
//!
//! A typed slot has a machine representation, so a value reaching it from
//! dynamic code either fits that representation or does not. Two slot families
//! used to answer "does not fit" by **aborting the engine**: an integer slot
//! reached `Value::as_int` and a reference slot reached `Value::as_object`,
//! both of which panic. `(c as any).n = 5` on `class C { n: i32 = 1 }` --
//! ordinary code, a correct value, no exotic cast -- killed the process.
//!
//! `zun_interp::value::slot_fit` is now the single decision, and it is applied
//! on the **unboxed** value so every route agrees:
//!
//! | slot | the value it takes |
//! |---|---|
//! | integer | an integral number inside the slot's own range, stored exactly |
//! | reference | an object, or `null`/`undefined` as the null reference |
//!
//! Everything else in those two families is a `TypeError`, as `CastClass`
//! already raises for a reference of the wrong class. node stores the value as
//! itself (it has no typed slots), so the fixtures below that assert a
//! `TypeError` say so at the fixture and name node's answer; matching node
//! would mean widening the slot, which is a layout decision.
//!
//! Slot families this file does **not** touch, because their behaviour is
//! shipped and belongs to its own change: a float slot coerces through
//! ToNumber (a string becomes `NaN`), a boolean slot collapses every non-`true`
//! value to `false`, and a string slot coerces through ToString on the dynamic
//! route.
//!
//! `null`/`undefined` into an unboxed slot was the fourth of those and is since
//! its own change: the slot takes the kind's own coercion on every route and
//! the foreign value is recorded beside it, so a by-name read answers `null`
//! and the typed read answers the coercion. Integer slots were deliberately
//! left out of it and keep the `TypeError` this file asserts. See
//! `foreign_typed_slot_record.rs`.
//!
//! The last two fixtures carry the cross-tier claim: a hot loop whose store
//! goes through `stdyn`, which Tier 1 lowers to `zun_jit_dyn_access` and the
//! host answers on the interpreter's own arms. Both the accepted store and the
//! refusal are observed with the loop running natively.

use zun_interp::{run_with, CaptureOutput};

/// Sources starting with this marker go through the OXC front end (standard TS
/// with the std prelude, so `try`/`catch` and `Object.freeze` exist); the rest
/// through the subset parser, whose modules are small enough for the OSR hook
/// to engage. Measured on this harness: an OXC program reports zero OSR
/// transfers even for a plain numeric loop, so only subset fixtures can carry
/// a claim about which tier ran.
const OXC: &str = "//oxc\n";

fn compile(src: &str) -> Vec<u8> {
    if src.starts_with(OXC) {
        return zun_compiler::compile_with_oxc(src, true)
            .expect("compiles")
            .write();
    }
    let mut diags = Vec::new();
    let ast = zun_syntax::oxc::parse_subset(src, true)
        .unwrap_or_else(|errors| panic!("parse errors: {errors:?}"));
    let hir = zun_sema::check(src, &ast, &mut diags);
    assert!(diags.is_empty(), "sema errors: {diags:?}");
    zun_ilgen::lower(&hir).write()
}

/// What a run observably did: its printed lines and how it ended.
type Outcome = (Vec<String>, Result<(), String>);

/// A failure reduced to its cause.
///
/// The two entry points wrap a failure in different error enums, and they
/// attribute it to different frames -- Tier 0 names the method that raised,
/// the hooked run names the one that entered compiled code. Both are about the
/// harness and the frame bookkeeping, not about what the slot decided, so this
/// file compares causes.
fn failure(text: String) -> String {
    let start = text.find("cause: ").map(|at| at + "cause: ".len());
    match (start, text.find(", method:")) {
        (Some(start), Some(end)) if start < end => text[start..end].to_owned(),
        _ => text,
    }
}

fn run_plain(bytes: &[u8]) -> Outcome {
    let module = zun_vm::load(bytes).unwrap();
    let mut out = CaptureOutput::default();
    let result = run_with(&module, &mut out, None)
        .map(|_| ())
        .map_err(|e| failure(format!("{e:?}")));
    (out.lines, result)
}

fn run_hooked(bytes: &[u8]) -> (Outcome, u64) {
    let mut out = CaptureOutput::default();
    let (result, transfers) = match zun_vm::execute_with_osr_counts(bytes, &mut out, 2) {
        Ok((_, transfers, _)) => (Ok(()), transfers),
        Err(e) => (Err(failure(format!("{e:?}"))), 0),
    };
    ((out.lines, result), transfers)
}

/// Run `src` in Tier 0 and on the bridged host; the outcomes must be identical.
fn run_both(name: &str, src: &str) -> (Outcome, u64) {
    let bytes = compile(src);
    let plain = run_plain(&bytes);
    let (hooked, transfers) = run_hooked(&bytes);
    assert_eq!(plain, hooked, "{name}: the hooked run differs from Tier 0");
    (plain, transfers)
}

/// Both tiers agree and print `want`; no claim about which tier ran.
fn agrees(name: &str, src: &str, want: &[&str]) {
    let ((lines, result), _) = run_both(name, src);
    assert_eq!(result, Ok(()), "{name}: the program must not fail");
    assert_eq!(lines, want, "{name}: unexpected output");
}

/// A class with one field of the given declaration, a dynamic alias of an
/// instance, and one `try`-guarded write through that alias. Prints the
/// outcome of the write, then what the typed read sees.
fn write_through_an_alias(field: &str, written: &str) -> String {
    format!(
        "{OXC}class C {{ {field} }}\n\
         class D {{ tag = 7; }}\n\
         const o = new C();\n\
         const alias: any = o;\n\
         try {{ alias.n = {written}; console.log(\"stored\"); }}\n\
         catch (e: any) {{ console.log(\"refused \" + e.name); }}\n\
         console.log(String(o.n) + \"|\" + typeof o.n);\n"
    )
}

// ---------------------------------------------------------------------------
// An integer slot. `class C { n: i32 = 1 }`.
// ---------------------------------------------------------------------------

/// **The case the change exists for.** `5` is a correct `i32`, and storing it
/// used to panic in `as_int` ("expected int, found Float(5.0, F64)") because a
/// number literal is carried as a `Float` in Tier 0. node: `5|number`.
#[test]
fn an_integral_number_is_stored_exactly_in_an_integer_slot() {
    agrees(
        "integral number into i32",
        &write_through_an_alias("n: i32 = 1;", "5"),
        &["stored", "5|number"],
    );
}

/// Every integer width takes its own exact values, and the sign is kept.
/// node prints the same line.
#[test]
fn every_integer_width_takes_an_integral_number() {
    agrees(
        "integral numbers into every width",
        &format!(
            "{OXC}class C {{ a: i8 = 0; b: u8 = 0; c: i16 = 0; d: u32 = 0; e: i64 = 0; }}\n\
             const o = new C();\n\
             const alias: any = o;\n\
             alias.a = -128; alias.b = 255; alias.c = -32768;\n\
             alias.d = 4294967295; alias.e = -9007199254740991;\n\
             console.log(o.a + \"|\" + o.b + \"|\" + o.c + \"|\" + o.d + \"|\" + o.e);\n"
        ),
        &["-128|255|-32768|4294967295|-9007199254740991"],
    );
}

/// A fraction has no exact representative in an integer slot. Truncating it
/// silently would make the field disagree with the value the program wrote,
/// with nothing to show for it. node: `5.5|number`.
#[test]
fn a_fractional_number_is_refused_by_an_integer_slot() {
    agrees(
        "fraction into i32",
        &write_through_an_alias("n: i32 = 1;", "5.5"),
        &["refused TypeError", "1|number"],
    );
}

/// Past the slot's width there is no representative either: wrapping `3e10`
/// into an `i32` would answer `-1294967296`, which is not a value the program
/// ever mentioned. node: `30000000000|number`.
#[test]
fn an_out_of_range_number_is_refused_by_an_integer_slot() {
    agrees(
        "out-of-range number into i32",
        &write_through_an_alias("n: i32 = 1;", "30000000000"),
        &["refused TypeError", "1|number"],
    );
}

/// `NaN` and the infinities are numbers with no integer representative.
/// node: `NaN|number` and `Infinity|number`.
#[test]
fn nan_and_infinity_are_refused_by_an_integer_slot() {
    agrees(
        "NaN into i32",
        &write_through_an_alias("n: i32 = 1;", "NaN"),
        &["refused TypeError", "1|number"],
    );
    agrees(
        "Infinity into i32",
        &write_through_an_alias("n: i32 = 1;", "Infinity"),
        &["refused TypeError", "1|number"],
    );
}

/// A string in an integer slot is what the engine used to die on in the
/// conformance suite (`tests/classes/int-field-foreign-write.ts`). node stores
/// the string: `text|string`.
#[test]
fn a_string_is_refused_by_an_integer_slot() {
    agrees(
        "string into i32",
        &write_through_an_alias("n: i32 = 1;", "\"text\""),
        &["refused TypeError", "1|number"],
    );
}

/// A boolean is not a number, and `true` becoming `1` would be a coercion the
/// slot's type does not name. node: `true|boolean`.
#[test]
fn a_boolean_is_refused_by_an_integer_slot() {
    agrees(
        "boolean into i32",
        &write_through_an_alias("n: i32 = 1;", "true"),
        &["refused TypeError", "1|number"],
    );
}

/// An object has no integer representative at all; its address is not its
/// value. node: `[object Object]|object`.
#[test]
fn an_object_is_refused_by_an_integer_slot() {
    agrees(
        "object into i32",
        &write_through_an_alias("n: i32 = 1;", "new D()"),
        &["refused TypeError", "1|number"],
    );
}

// ---------------------------------------------------------------------------
// A reference slot. `class C { n: D | null = null }`.
// ---------------------------------------------------------------------------

/// A reference slot holds a managed address, so an object of any class fits it:
/// the slot is not brand-checked on the dynamic route. node prints the same.
#[test]
fn an_object_is_stored_in_a_reference_slot() {
    agrees(
        "object into a reference slot",
        &format!(
            "{OXC}class D {{ tag = 7; }}\n\
             class C {{ n: D | null = null; }}\n\
             const o = new C();\n\
             const alias: any = o;\n\
             alias.n = new D();\n\
             console.log(o.n === null ? \"null\" : String((o.n as D).tag));\n"
        ),
        &["7"],
    );
}

/// A string has no managed address, and `as_object` aborted the engine on it
/// ("expected object, found Str"). node stores the string: `text|string`.
#[test]
fn a_string_is_refused_by_a_reference_slot() {
    agrees(
        "string into a reference slot",
        &write_through_an_alias("n: D | null = null;", "\"text\""),
        &["refused TypeError", "null|object"],
    );
}

/// Same for a number and a boolean. node: `5|number` and `true|boolean`.
#[test]
fn a_number_or_a_boolean_is_refused_by_a_reference_slot() {
    agrees(
        "number into a reference slot",
        &write_through_an_alias("n: D | null = null;", "5"),
        &["refused TypeError", "null|object"],
    );
    agrees(
        "boolean into a reference slot",
        &write_through_an_alias("n: D | null = null;", "true"),
        &["refused TypeError", "null|object"],
    );
}

// ---------------------------------------------------------------------------
// The cross-tier claim: the same decision through `zun_jit_dyn_access`.
// ---------------------------------------------------------------------------

/// A 4000-iteration loop whose body stores `i` into the typed slot through a
/// dynamic alias, so the store is a `stdyn` the JIT lowers to the
/// `zun_jit_dyn_access` host call. `tail` runs after the loop, once, on
/// whichever tier the loop left behind.
///
/// Everything is local to `main`: an `any` **parameter** has the local kind the
/// OSR gate refuses, so moving the alias into a parameter leaves the loop
/// interpreted and the fixture proving nothing (measured). There is no
/// `try`/`catch` for the same reason -- an exception region gates OSR off.
fn hot_dynamic_store(tail: &str) -> String {
    format!(
        "class C {{ n: i32 = 1; }}\n\
         function main() {{\n\
           let o = new C();\n\
           let alias: any = o;\n\
           let i = 0;\n\
           while (i < 4000) {{ alias.n = i; i = i + 1; }}\n\
           print(o.n);\n\
           {tail}\n\
         }}"
    )
}

/// With the loop running natively, an integral number still lands in the slot
/// exactly, and Tier 1 answers what Tier 0 answers.
#[test]
fn a_native_loop_stores_an_integral_number_through_the_dyn_access_host_call() {
    let ((lines, result), transfers) =
        run_both("native dyn store", &hot_dynamic_store("print(o.n + 1);"));
    assert_eq!(result, Ok(()), "the program must not fail");
    assert_eq!(lines, ["3999", "4000"], "unexpected output");
    assert!(
        transfers > 0,
        "the loop never reached native code, so this fixture proves nothing \
         about Tier 1"
    );
}

/// The refusal crosses the tier boundary unchanged: the store that does not fit
/// raises the same `TypeError` through the same host call in both tiers, and
/// the slot keeps the value the loop left in it, so a refused store is not a
/// partial one.
///
/// `execute_with_osr_counts` reports no counts for a program that fails, so the
/// tier claim here rests on the fixture above, whose loop is the identical
/// prefix of this program.
#[test]
fn a_native_loop_refuses_a_string_through_the_dyn_access_host_call() {
    let ((lines, result), _) = run_both(
        "native dyn refusal",
        &hot_dynamic_store("alias.n = \"text\";\nprint(0 - 2);"),
    );
    assert_eq!(
        lines, ["3999"],
        "the write after the loop must throw instead of printing"
    );
    let cause = result.expect_err("the refused store must fail the program");
    assert_eq!(
        cause,
        "Native(\"TypeError: Cannot store a string in the typed field `n`\")",
        "unexpected failure"
    );
}

/// A **frozen** instance refuses a write to a declared field reached through
/// its fixed slot, as it already did through the by-name route and as node does
/// in a module's strict code. The slot kept the old value, so the refusal is
/// not a partial store.
#[test]
fn a_frozen_instance_refuses_a_write_to_a_declared_field() {
    agrees(
        "frozen typed store",
        "//oxc\nclass F { x = 1; }\nconst f = new F();\nObject.freeze(f);\n\
         try { f.x = 5; console.log(\"stored\"); } \
         catch (e) { console.log(\"refused\"); }\nconsole.log(String(f.x));\n",
        &["refused", "1"],
    );
}

/// A **sealed** instance takes it. Sealing forbids adding and removing keys,
/// not writing the ones already there, and a declared field is always already
/// there -- node prints `stored` and `5`.
///
/// This is the fixture that refutes the two predicates tried before
/// `can_set_existing`: `dynamic_is_frozen` and `named_store_refusal` both read
/// a sealed typed instance as refusing, because the property table they
/// consult is empty (the declared fields live in the fixed layout), and this
/// program threw under each of them.
#[test]
fn a_sealed_instance_takes_a_write_to_a_declared_field() {
    agrees(
        "sealed typed store",
        "//oxc\nclass S { x = 1; }\nconst s = new S();\nObject.seal(s);\n\
         try { s.x = 5; console.log(\"stored\"); } \
         catch (e) { console.log(\"refused\"); }\nconsole.log(String(s.x));\n",
        &["stored", "5"],
    );
}
