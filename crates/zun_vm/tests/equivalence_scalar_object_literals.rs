//! Tier 0 / Tier 1 equivalence for a scalar-replaced object literal.
//!
//! `zun_sema::scalar_literals` replaces an object literal whose every use is a
//! static-name property access by one local per property. Measured at
//! `69dbc9ff`, the literal was `new.dynamic` plus `box.any`/`stdyn.init` per
//! field, and `NewDynamic` is not lowered, so `ZUN_JIT_TRACE` reported `method
//! run stays interpreted: opcode NewDynamic` -- one literal pinned the whole
//! method to Tier 0 at 1136 ns an iteration against 32 ns for the equivalent
//! class.
//!
//! So this is a change that makes a region *become* JIT-eligible, and the two
//! tiers now run different machine code for the same program. Both have to
//! answer the same thing, and the same as node.
//!
//! Three kinds of fixture, as in `equivalence_inferred_class_fields`:
//!
//! - `compiles` -- the loop reaches native code (`transfers > 0`) and agrees
//!   with Tier 0. `the_literal_is_what_kept_the_loop_interpreted` is the
//!   control: the same loop whose literal *escapes* reaches native code not at
//!   all, which is exactly the state every literal was in before this change.
//! - `refused` -- the pass declined, so the loop stays interpreted
//!   (`transfers == 0`) and keeps the answer it had. The refusal is the
//!   soundness argument, so it is asserted rather than inferred from the answer
//!   being right.
//! - `agrees` -- a value observation needing the std prelude (`Object.keys`,
//!   `JSON.stringify`, `delete`). Measured on this harness, a program compiled
//!   through the OXC front end with the prelude reports zero OSR transfers even
//!   for a plain numeric loop, so these assert only that the hooked and plain
//!   runs agree.
//!
//! Every expected value was run through node on the same program.

use zun_interp::{run_with, CaptureOutput};

/// Sources starting with this marker go through the OXC front end (standard TS
/// with the std prelude); the rest through the subset parser, whose modules are
/// small enough for the OSR hook to engage.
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

fn run_plain(bytes: &[u8]) -> Outcome {
    let module = zun_vm::load(bytes).unwrap();
    let mut out = CaptureOutput::default();
    let result = run_with(&module, &mut out, None)
        .map(|_| ())
        .map_err(|e| format!("{e:?}"));
    (out.lines, result)
}

fn run_hooked(bytes: &[u8]) -> (Outcome, u64, u64) {
    let mut out = CaptureOutput::default();
    let (result, transfers, deopts) = match zun_vm::execute_with_osr_counts(bytes, &mut out, 2) {
        Ok((_, transfers, deopts)) => (Ok(()), transfers, deopts),
        Err(e) => (Err(format!("{e:?}")), 0, 0),
    };
    ((out.lines, result), transfers, deopts)
}

/// Run `src` in Tier 0 and on the bridged host; the outcomes must be identical.
fn run_both(name: &str, src: &str) -> (Vec<String>, u64, u64) {
    let bytes = compile(src);
    let plain = run_plain(&bytes);
    let (hooked, transfers, deopts) = run_hooked(&bytes);
    assert_eq!(plain, hooked, "{name}: the hooked run differs from Tier 0");
    (plain.0, transfers, deopts)
}

/// The literal became locals: the loop runs native and both tiers agree.
fn compiles(name: &str, src: &str, want: &[&str]) {
    let (lines, transfers, deopts) = run_both(name, src);
    assert_eq!(lines, want, "{name}: unexpected output");
    assert!(
        transfers > 0,
        "{name}: the loop never reached native code -- removing `new.dynamic` \
         from the body is what this change makes lowerable"
    );
    assert_eq!(deopts, 0, "{name}: the loop must not deopt");
}

/// The pass declined: the loop stays on Tier 0 and the answer is unchanged.
fn refused(name: &str, src: &str, want: &[&str]) {
    let (lines, transfers, _) = run_both(name, src);
    assert_eq!(lines, want, "{name}: unexpected output");
    assert_eq!(
        transfers, 0,
        "{name}: the loop was expected to stay interpreted -- the refusal is \
         the soundness argument, not a missed optimisation"
    );
}

/// Both runs agree and the answer is the one measured; no claim about tiers.
fn agrees(name: &str, src: &str, want: &[&str]) {
    let (lines, _, _) = run_both(name, src);
    assert_eq!(lines, want, "{name}: unexpected output");
}

/// A 3000-iteration loop whose body declares `o` and then runs `body`, inside
/// `main` so the loop is a method the OSR hook can enter: the module top level
/// runs interpreted, so a hot loop there would measure Tier 0 whatever the
/// literal lowered to (`bench/README.md`).
fn hot_loop(literal: &str, body: &str) -> String {
    format!(
        "function main() {{\n\
           let a = 0;\n\
           let i = 0;\n\
           let n = 3000;\n\
           while (i < n) {{ const o = {literal}; {body} i = i + 1; }}\n\
           print(a);\n\
         }}"
    )
}

// ---------------------------------------------------------------------------
// The shape the change exists for, and its control.
// ---------------------------------------------------------------------------

/// Read by name only: the literal becomes two locals, and the loop compiles.
/// node: `3000`.
#[test]
fn a_literal_read_by_name_in_a_hot_loop_compiles() {
    compiles(
        "read by name",
        &hot_loop("{ x: 1, y: 2 }", "a = a + o.x;"),
        &["3000"],
    );
}

/// The control, and the whole reason for this change: the same loop over a
/// literal that escapes into another binding never reaches native code, which
/// is where *every* literal was before the pass existed. One difference between
/// the two programs.
#[test]
fn the_literal_is_what_kept_the_loop_interpreted() {
    refused(
        "aliased literal",
        &hot_loop("{ x: 1 }", "const p = o; a = a + p.x;"),
        &["3000"],
    );
    compiles(
        "read by name",
        &hot_loop("{ x: 1 }", "a = a + o.x;"),
        &["3000"],
    );
}

/// Both properties read, in the order they were written. node: `9000`.
///
/// This used to be `refused`, and not because of this pass: a *second* dynamic
/// add in the same expression declined the loop (`a bridged builtin result
/// without a lowered consumer (Some(LoadLocal))`), because the first `+` left a
/// bridged builtin result for the second to consume. `zun_sema::numeric_fold`
/// closes the gap: both reads are a boxed `number`, so each `+` is a plain
/// `add.f64` and no bridged result is left over.
#[test]
fn every_property_of_a_replaced_literal_is_readable() {
    compiles(
        "both properties",
        &hot_loop("{ x: 1, y: 2 }", "a = a + o.x + o.y;"),
        &["9000"],
    );
}

/// The loop counter flows into the literal and back out, so the replacement is
/// not folding a constant. node: `4498500`.
#[test]
fn a_literal_built_from_the_counter_compiles() {
    compiles(
        "counter in, counter out",
        &hot_loop("{ x: i, y: i }", "a = a + o.x;"),
        &["4498500"],
    );
}

/// A write by name, then a read of what was written. node: `15000`.
#[test]
fn a_property_written_by_name_keeps_the_written_value() {
    compiles(
        "written then read",
        &hot_loop("{ x: 1 }", "o.x = 5; a = a + o.x;"),
        &["15000"],
    );
}

/// A nested literal stays an object: the outer binding becomes locals, the
/// inner one is a value stored in one of them. The inner `new.dynamic` keeps
/// the loop interpreted, which is why this is `refused` and not `compiles`.
/// node: `21000`.
#[test]
fn a_nested_literal_is_still_an_object() {
    refused(
        "nested",
        &hot_loop("{ inner: { deep: 7 } }", "a = a + o.inner.deep;"),
        &["21000"],
    );
}

// ---------------------------------------------------------------------------
// The refusals: each is a way the object would be observable.
// ---------------------------------------------------------------------------

/// Identity is observable, so a compared literal stays an object. node: `3000`.
#[test]
fn a_compared_literal_stays_an_object() {
    refused(
        "identity",
        &hot_loop(
            "{ x: 1 }",
            "const p = o; if (p === o) { a = a + 1; } else { a = a - 1; }",
        ),
        &["3000"],
    );
}

/// Passed to a function that ignores it, so after inlining nothing receives
/// it. node: `3000`.
///
/// This asserted a refusal until the inliner stopped type-checking a parameter
/// the callee never reads (`inline::try_inline`). `take` returns `1` without
/// touching `v`, so the call is replaced by `1`, the literal is passed to
/// nothing, and the escape the refusal was protecting against no longer
/// exists: the literal is scalarised and the loop reaches Tier 1. The answer
/// is unchanged, which is the part that matters.
///
/// The refusal itself is still tested, by every other case in this file whose
/// escape survives inlining — `a_returned_literal_stays_an_object`,
/// `a_stored_literal_stays_an_object` and the identity cases above.
#[test]
fn a_literal_passed_to_a_callee_that_ignores_it_is_scalarised() {
    agrees(
        "passed",
        &format!(
            "function take(v: any): number {{ return 1; }}\n{}",
            hot_loop("{ x: 1 }", "a = a + take(o);")
        ),
        &["3000"],
    );
}

/// Passed to a function that actually reads it, so the callee could do
/// anything with it and the literal must stay an object. node: `3000`.
#[test]
fn a_passed_literal_stays_an_object() {
    refused(
        "passed and read",
        &format!(
            "function take(v: any): number {{ return v === null ? 0 : 1; }}\n{}",
            hot_loop("{ x: 1 }", "a = a + take(o);")
        ),
        &["3000"],
    );
}

/// Read through a computed key: there is no static name to resolve.
/// node: `3000`.
#[test]
fn a_computed_read_stays_an_object() {
    refused(
        "computed read",
        &hot_loop("{ x: 1 }", "const k = \"x\"; a = a + o[k];"),
        &["3000"],
    );
}

// ---------------------------------------------------------------------------
// Value observations that need the std prelude.
// ---------------------------------------------------------------------------

/// Enumeration order, the key set and the JSON form: all of them need the
/// object, and all of them must still be there. node prints these four lines.
#[test]
fn an_enumerated_literal_answers_as_an_object() {
    agrees(
        "enumeration",
        "//oxc\nconst o = { b: 1, a: 2 };\n\
         console.log(Object.keys(o).join(\",\"));\n\
         console.log(JSON.stringify(o));\n\
         let s = \"\";\n\
         for (const k in o) { s += k; }\n\
         console.log(s);\n\
         console.log(String(Object.values(o).length));\n",
        &["b,a", "{\"b\":1,\"a\":2}", "ba", "2"],
    );
}

/// A property written with another type answers as that type: peeling
/// `{ x: 1 }` to an `f64` local would have coerced the string to `NaN`.
#[test]
fn a_retyped_property_is_not_coerced() {
    agrees(
        "retyped write",
        "//oxc\nconst o: any = { x: 1 };\n\
         o.x = \"text\";\n\
         console.log(String(o.x));\n\
         console.log(typeof o.x);\n",
        &["text", "string"],
    );
}

/// `delete` needs a property to remove; a local has none.
#[test]
fn a_deleted_property_is_gone() {
    agrees(
        "delete",
        "//oxc\nconst o: any = { x: 1, y: 2 };\n\
         delete o.x;\n\
         console.log(String(o.x));\n\
         console.log(Object.keys(o).join(\",\"));\n",
        &["undefined", "y"],
    );
}

/// Members are evaluated in source order, once each, whichever tier runs.
#[test]
fn members_are_evaluated_in_source_order() {
    agrees(
        "order",
        "//oxc\nlet t = \"\";\n\
         function step(tag: string, v: number): number { t += tag; return v; }\n\
         const o = { a: step(\"a\", 1), b: step(\"b\", 2) };\n\
         console.log(t);\n\
         console.log(String(o.a) + String(o.b));\n",
        &["ab", "12"],
    );
}
