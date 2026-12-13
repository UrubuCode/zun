//! Tier 0 / Tier 1 equivalence for a class field typed from its initializer.
//!
//! `class P { x = 1 }` used to leave `x` at `Ty::Any`, whose slot kind byte is
//! 14 (`FIELD_ANY`, the heap's `any_fields` side table). That byte decodes to
//! `JitKind::Other`, which `zun_codegen::eligible::field_jit_ok` refuses, so a
//! loop reading such a field stayed on Tier 0 while `x: number = 1` compiled.
//! `zun_sema::literal_field_ty` now gives the unannotated field the type its
//! number literal implies, which is a new way for a region to *become*
//! JIT-eligible: every fixture below therefore has to answer the same in both
//! tiers, and the same as node.
//!
//! Three kinds of fixture:
//!
//! - `compiles` — the loop reaches native code (`transfers > 0`) and agrees
//!   with Tier 0. These are the ones the change exists for, and
//!   `the_dynamic_slot_is_what_kept_the_loop_interpreted` pins the control:
//!   the same program with `x: any = 1` reaches native code **not at all**.
//! - `refused` — `literal_field_ty` or the fixpoint declined the field, so the
//!   loop stays interpreted (`transfers == 0`) and the program keeps the answer
//!   it had before the change. The refusal is the soundness argument, not a
//!   missed optimisation, so it is asserted rather than inferred from the
//!   answer being right.
//! - `agrees` — a value observation that needs the std prelude (`delete`,
//!   `Object.defineProperty`, `structuredClone`). **Measured on this harness:
//!   a program compiled through the OXC front end with the prelude reports zero
//!   OSR transfers even for a plain numeric loop**, so these assert that the
//!   hooked and plain runs agree and nothing about which tier ran. The tier
//!   claim rests on the subset-parser fixtures above, which is why the ones
//!   that carry it are written that way.
//!
//! Every expected value was run through node on the same program. Two are
//! **not** node's answer and say so at the fixture: `delete o.x` and
//! `Object.defineProperty(o, "x", …)` do not reach a typed instance slot in Zun
//! at all. Both were measured before this change, with the annotated spelling
//! *and* the unannotated one, and answer identically there; they are pinned so
//! the change is shown not to move them.

use zun_interp::{run_with, CaptureOutput};

/// Sources starting with this marker go through the OXC front end (standard TS
/// with the std prelude, so `Object.defineProperty` and `structuredClone`
/// exist); the rest through the subset parser, whose modules are small enough
/// for the OSR hook to engage.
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

/// The field got a lowerable kind: the loop runs native, and both tiers agree
/// with node.
fn compiles(name: &str, src: &str, want: &[&str]) {
    let (lines, transfers, deopts) = run_both(name, src);
    assert_eq!(lines, want, "{name}: unexpected output");
    assert!(
        transfers > 0,
        "{name}: the loop never reached native code -- an inferred numeric \
         field is what this change makes lowerable"
    );
    assert_eq!(deopts, 0, "{name}: the loop must not deopt");
}

/// The inference was refused: the loop stays on Tier 0 and the answer is
/// unchanged.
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

/// A 3000-iteration loop over `expr`, inside `main` so the body is a method the
/// OSR hook can enter: the module top level runs interpreted, so a hot loop
/// there would measure Tier 0 whatever the field's kind (`bench/README.md`).
/// `decls` goes at module scope, `setup` inside `main` before the loop.
fn hot_loop(decls: &str, setup: &str, expr: &str) -> String {
    format!(
        "{decls}\n\
         function main() {{\n\
           {setup}\n\
           let a = 0;\n\
           let i = 0;\n\
           let n = 3000;\n\
           while (i < n) {{ a = a + {expr}; i = i + 1; }}\n\
           print(a);\n\
         }}"
    )
}

// ---------------------------------------------------------------------------
// The field the change exists for, and its control.
// ---------------------------------------------------------------------------

/// `x = 1` reads as an `f64` slot, so the loop compiles. node: `3000`.
#[test]
fn an_inferred_number_field_read_in_a_hot_loop_compiles() {
    compiles(
        "inferred number field",
        &hot_loop("class P { x = 1; }", "const o = new P();", "o.x"),
        &["3000"],
    );
}

/// The control for the fixture above, and the whole reason for this change: the
/// same loop over a field spelled `x: any = 1` -- which is the kind an
/// unannotated field had -- never reaches native code, while `x: number = 1`
/// always did. Three programs, one difference.
#[test]
fn the_dynamic_slot_is_what_kept_the_loop_interpreted() {
    let program = |field: &str| hot_loop(field, "const o = new P();", "o.x");
    refused(
        "x: any = 1",
        &program("class P { x: any = 1; }"),
        &["3000"],
    );
    compiles(
        "x: number = 1",
        &program("class P { x: number = 1; }"),
        &["3000"],
    );
    compiles("x = 1", &program("class P { x = 1; }"), &["3000"]);
}

/// A float literal is as much a `number` as an integer one; `x = 1.5` was among
/// the refusals before this change. node: `4500`.
#[test]
fn an_inferred_float_field_read_in_a_hot_loop_compiles() {
    compiles(
        "inferred float field",
        &hot_loop("class P { x = 1.5; }", "const o = new P();", "o.x"),
        &["4500"],
    );
}

/// A subclass that does **not** redeclare the field shares the base's slot, so
/// the inference stands and the loop compiles through the derived class.
/// node: `3000`.
#[test]
fn an_inferred_field_of_an_extended_class_compiles() {
    compiles(
        "extended, not redeclared",
        &hot_loop(
            "class A { p = 1; }\nclass B extends A { }",
            "const o = new B();",
            "o.p",
        ),
        &["3000"],
    );
}

/// The store side: `stfld` into the inferred slot, inside the compiled loop.
/// node: `4501500`.
#[test]
fn an_inferred_field_written_a_number_in_the_loop_compiles() {
    compiles(
        "written a number",
        &hot_loop(
            "class P { x = 0; }",
            "const o = new P();",
            "(o.x = i + 1)",
        ),
        &["4501500"],
    );
}

/// A constructor writing the field a number keeps the inference, which is what
/// says the proof is about the value's type and not about where it is written.
/// node: `15000`.
#[test]
fn a_constructor_writing_a_number_keeps_the_inference() {
    compiles(
        "constructor writes a number",
        &hot_loop(
            "class P { x = 1; constructor(v: number) { this.x = v; } }",
            "const o = new P(5);",
            "o.x",
        ),
        &["15000"],
    );
}

// ---------------------------------------------------------------------------
// Refusals. Each keeps the pre-change answer.
// ---------------------------------------------------------------------------

/// A write of a string refuses the field through `check_impl`'s fixpoint: the
/// next pass declares it `any`, as it was before the change, so the slot holds
/// the string and the loop stays on Tier 0. node: `3000` then `text`.
#[test]
fn an_inferred_field_written_another_type_is_refused() {
    refused(
        "written a string",
        &format!(
            "{}\nfunction main() {{ const o = new P(); let a = 0; let i = 0; let n = 3000;\n\
             while (i < n) {{ a = a + o.x; i = i + 1; }} print(a); o.x = \"text\"; print(o.x); }}",
            "class P { x = 1; }"
        ),
        &["3000", "text"],
    );
}

/// `null` in the slot would become `0`, so it refuses the field the same way an
/// inferred `let` refuses it. The value itself is observed in
/// `a_refused_field_keeps_the_answer_node_gives`, where the prelude's formatting
/// can be compared with node's. node: `3000`.
#[test]
fn an_inferred_field_written_null_is_refused() {
    refused(
        "written null",
        &format!(
            "{}\nfunction main() {{ const o = new P(); let a = 0; let i = 0; let n = 3000;\n\
             while (i < n) {{ a = a + o.x; i = i + 1; }} print(a); o.x = null; }}",
            "class P { x = 1; }"
        ),
        &["3000"],
    );
}

/// A subclass redeclaring the field with another type shares the base's slot
/// (`full_fields` reuses it) while keeping its own `FieldDef` and kind byte.
/// One slot cannot be two kinds, so **both** declarations keep the dynamic
/// slot. node: `3000` then `two`.
#[test]
fn an_inferred_field_a_subclass_redeclares_is_refused() {
    refused(
        "redeclared by a subclass",
        &format!(
            "{}\nfunction main() {{ const b = new B(); const o = new A();\n\
             let a = 0; let i = 0; let n = 3000;\n\
             while (i < n) {{ a = a + o.p; i = i + 1; }} print(a); print(b.p); }}",
            "class A { p = 1; }\nclass B extends A { p = \"two\"; }"
        ),
        &["3000", "two"],
    );
}

/// An accessor of the field's name anywhere in the chain is a second member of
/// that name, and the write path picks between slot and setter by name.
/// node: `3000`.
#[test]
fn an_inferred_field_an_accessor_shadows_is_refused() {
    refused(
        "accessor of the same name",
        &hot_loop(
            "class A { p = 1; }\nclass B extends A { get p(): any { return 42; } }",
            "const o = new A();",
            "o.p",
        ),
        &["3000"],
    );
}

/// A method of the class read as a *value* can be called with any receiver, and
/// then `this.x` is that receiver's property of the name rather than a slot.
/// Measured before this change with the annotated spelling: a borrowed method
/// reading a typed field answers `NaN` where node answers the property
/// (`docs/refactor-findings.md`). node: `3000`.
#[test]
fn a_class_whose_method_is_read_as_a_value_is_refused() {
    refused(
        "method read as a value",
        &hot_loop(
            "class P { x = 1; m(): number { return this.x; } }",
            "const o = new P(); const borrowed: any = o.m;",
            "o.x",
        ),
        &["3000"],
    );
}

/// The same borrowing spelled through the prototype, which is how
/// `Function.prototype.call.bind(C.prototype.m)` and
/// `Object.create(C.prototype)` reach a foreign receiver. node: `3000`.
#[test]
fn a_class_whose_prototype_is_mentioned_is_refused() {
    refused(
        "prototype mentioned",
        &hot_loop(
            "class P { x = 1; m(): number { return this.x; } }",
            "const o = new P(); const borrowed: any = P.prototype.m;",
            "o.x",
        ),
        &["3000"],
    );
}

/// A program that generates code can write the field by name at run time, and
/// no pass can see that write, so every inferred field in it is refused. The
/// `eval` is never reached: the refusal is about the program *containing* one,
/// since reachability is exactly what a static walk cannot answer. node: `3000`.
#[test]
fn a_program_that_calls_eval_refuses_every_inferred_field() {
    refused(
        "eval in the program",
        &hot_loop(
            "class P { x = 1; }\nfunction generate(code: string): any { return eval(code); }",
            "const o = new P();",
            "o.x",
        ),
        &["3000"],
    );
}

/// A `#private` field keeps the dynamic slot unconditionally: it has no name to
/// fall back to, so a method of the class running on a foreign receiver reads
/// the raw bytes of that receiver's slot. Measured before this change with
/// `#v: number`, which answers `1.060997897e-314` where `#v: any` throws
/// (`docs/refactor-findings.md`).
///
/// Not a `refused` fixture: the loop here holds a *call*, and a call is
/// lowerable whatever the callee's fields are, so the loop reaches native code
/// either way. The refusal itself is pinned in `zun_sema`'s
/// `a_static_or_private_field_stays_dynamic`; what is asserted here is that the
/// two tiers still agree. node: `3000`.
#[test]
fn a_private_field_read_agrees_across_tiers() {
    agrees(
        "private field",
        &hot_loop(
            "class P { #x = 1; read(): number { return this.#x; } }",
            "const o = new P();",
            "o.read()",
        ),
        &["3000"],
    );
}

// ---------------------------------------------------------------------------
// The dynamic routes into the slot, pinned against the annotated spelling.
// ---------------------------------------------------------------------------

/// A store through an `any` alias, which is where the two spellings now part.
///
/// The unannotated field is **refused** by that store (the value is not
/// provably a number), so the slot stays dynamic and the program answers what
/// node answers. The annotated one is the user's own representation request and
/// is unchanged: it coerces, and `x: number = 1` has always answered `NaN`
/// here, as `let x = 1; x = (v as any)` does.
///
/// Asserting both in one fixture is what keeps the difference deliberate: if a
/// later change made the unannotated field coerce again, this is the line that
/// fails.
#[test]
fn a_store_through_an_any_alias_refuses_only_the_inferred_field() {
    let src = "//oxc\nclass P { x = 1; }\n\
               const o = new P();\n\
               const alias: any = o;\n\
               alias.x = \"text\";\n\
               console.log(o.x, typeof o.x);\n";
    agrees("any alias store", src, &["text string"]);

    let annotated = src.replace("x = 1;", "x: number = 1;");
    agrees("any alias store, annotated", &annotated, &["NaN number"]);
}

/// A refused field keeps node's answer on every route into it, which is the
/// point of refusing: the string, the `null` and the `Object.assign` all land in
/// the slot as themselves.
#[test]
fn a_refused_field_keeps_the_answer_node_gives() {
    agrees(
        "refused field writes",
        "//oxc\nclass P { x = 1; }\n\
         const a = new P(); a.x = \"text\";\n\
         const b = new P(); b.x = null;\n\
         const c = new P(); c.x = undefined;\n\
         console.log(typeof a.x, a.x, typeof b.x, b.x, typeof c.x, c.x);\n",
        &["string text object null undefined undefined"],
    );
}

/// `delete o.x` on a typed instance does not clear the slot in either
/// spelling. Node answers `true undefined`; Zun answers `true 1` with the
/// annotation, and without it both before and after this change.
#[test]
fn delete_does_not_reach_a_typed_slot_in_either_spelling() {
    let src = "//oxc\nclass P { x = 1; }\n\
               const o = new P();\n\
               console.log(delete (o as any).x, o.x);\n";
    agrees("delete", src, &["true 1"]);

    let annotated = src.replace("x = 1;", "x: number = 1;");
    agrees("delete, annotated", &annotated, &["true 1"]);
}

/// `Object.defineProperty` likewise does not redefine a typed instance slot.
/// Node answers `9`; Zun answers `1` in both spellings, before and after.
#[test]
fn define_property_does_not_reach_a_typed_slot_in_either_spelling() {
    let src = "//oxc\nclass P { x = 1; }\n\
               const o = new P();\n\
               Object.defineProperty(o, \"x\", { value: 9, writable: true });\n\
               console.log(o.x);\n";
    agrees("defineProperty", src, &["1"]);

    let annotated = src.replace("x = 1;", "x: number = 1;");
    agrees("defineProperty, annotated", &annotated, &["1"]);
}

/// Reads that go round the slot — `JSON.stringify`, `Object.keys`,
/// `structuredClone`, spread — are unaffected by its kind and agree with node.
#[test]
fn reads_through_the_object_surface_agree_with_node() {
    agrees(
        "object surface",
        "//oxc\nclass P { x = 1; }\n\
         const o = new P();\n\
         console.log(JSON.stringify(o), Object.keys(o).join(\",\"), \
           JSON.stringify(structuredClone(o)), JSON.stringify({ ...o }));\n",
        &["{\"x\":1} x {\"x\":1} {\"x\":1}"],
    );
}

// ---------------------------------------------------------------------------
// One fixture per contradiction rule: the field is refused, the loop is back on
// Tier 0, and the value is node's.
// ---------------------------------------------------------------------------

/// A hot loop over `o.x` followed by `after`, which is the write that refuses
/// the field. The loop is what carries the tier claim (`refused` asserts zero
/// OSR transfers); `after` is what the refusal is about, so it runs once, after
/// the measurement.
fn loop_then(decls: &str, setup: &str, after: &str) -> String {
    format!(
        "{decls}\n\
         function main() {{\n\
           {setup}\n\
           let a = 0;\n\
           let i = 0;\n\
           let n = 3000;\n\
           while (i < n) {{ a = a + o.x; i = i + 1; }}\n\
           print(a);\n\
           {after}\n\
         }}"
    )
}

/// Rule 1, and the regression the rule exists for: a write at a typed site
/// whose value is typed `any`. There is no cast in this program -- an untyped
/// constructor parameter is ordinary code -- and taking the write for a number
/// answered `NaN` where node answers the string. node: `15000` then `text`.
#[test]
fn a_field_written_an_any_valued_argument_is_refused() {
    refused(
        "any-valued constructor write",
        &loop_then(
            "class P { x = 1; constructor(v: any) { this.x = v; } }",
            "const o = new P(5); const feed: any = \"text\"; const q = new P(feed);",
            "print(q.x);",
        ),
        &["15000", "text"],
    );
}

/// The control for rule 1: the same constructor with a parameter the checker
/// can type keeps the inference and compiles. node: `15000`.
#[test]
fn a_field_written_a_typed_argument_still_compiles() {
    compiles(
        "typed constructor write",
        &hot_loop(
            "class P { x = 1; constructor(v: number) { this.x = v; } }",
            "const o = new P(5);",
            "o.x",
        ),
        &["15000"],
    );
}

/// Rule 2: a store by name through an `any` alias, whose value is not provably
/// a number. node: `3000` then `text string`.
#[test]
fn a_field_stored_by_name_through_an_alias_is_refused() {
    refused(
        "alias store by name",
        &loop_then(
            "class P { x = 1; }",
            "const o = new P();",
            "const alias: any = o; alias.x = \"text\"; print(o.x); print(typeof o.x);",
        ),
        &["3000", "text", "string"],
    );
}

/// The control for rule 2: the same store of a number has a representation in
/// the slot, so the field keeps its type and the loop compiles. node: `3000`.
#[test]
fn a_field_stored_a_number_through_an_alias_still_compiles() {
    compiles(
        "alias store of a number",
        &hot_loop(
            "class P { x = 1; }",
            "const o = new P(); const alias: any = o; alias.x = 2;",
            "o.x",
        ),
        &["6000"],
    );
}

/// Rule 3: a computed store on an `any` receiver whose key this pass cannot
/// read refuses **every** inferred field, including one of another name: there
/// is no receiver to narrow by. node: `3000`.
#[test]
fn a_computed_store_refuses_every_inferred_field() {
    refused(
        "computed store",
        &loop_then(
            "class P { x = 1; }\nclass Q { y = 1; }",
            "const o = new P(); const q = new Q();",
            "const alias: any = q; const k: string = \"y\";\n\
             alias[k] = \"text\"; print(q.y);",
        ),
        &["3000", "text"],
    );
}

/// Rule 4: a `delete` of the field's name. The field is refused, so the loop is
/// interpreted and the property node removes is one Zun can hold.
///
/// **The value after the delete is not node's answer.** node prints
/// `true undefined`; Zun prints `true 1`, because `deleteStrict` does not reach
/// a declared instance field in either representation -- the dynamic slot the
/// refusal leaves behind is still a *declared* field. Measured before and after
/// this slice, and pinned here so a later change to the delete path is visible.
/// `tests/classes/inferred-field-foreign-writes.ts` records the divergence
/// against node directly.
#[test]
fn a_field_deleted_by_name_is_refused_but_delete_still_misses_it() {
    refused(
        "delete by name",
        &loop_then(
            "class P { x = 1; }",
            "const o = new P();",
            "const alias: any = o; print(delete alias.x); print(o.x);",
        ),
        &["3000", "true", "1"],
    );
}

/// The control for rule 4: a `delete` of another name leaves the field alone,
/// so the loop still compiles. node: `3000`.
#[test]
fn a_delete_of_another_name_still_compiles() {
    compiles(
        "delete of another name",
        &hot_loop(
            "class P { x = 1; }",
            "const o = new P(); const alias: any = o; const gone = delete alias.other;",
            "o.x",
        ),
        &["3000"],
    );
}

/// Rule 5: `Object.assign` onto a target that is not a fresh object literal.
/// node: `3000` then `text`.
#[test]
fn a_field_reached_by_object_assign_is_refused() {
    refused(
        "Object.assign onto an instance",
        &loop_then(
            "class P { x = 1; }",
            "const o = new P();",
            "const alias: any = o; Object.assign(alias, { x: \"text\" }); print(o.x);",
        ),
        &["3000", "text"],
    );
}

/// The control for rule 5, and the shape of the idiomatic copy (and of the
/// `prop Object.assign 4` benchmark row): a fresh object literal as the target
/// cannot be an instance of a user class, so it refuses nothing. node: `3000`.
#[test]
fn an_object_assign_into_a_fresh_literal_still_compiles() {
    compiles(
        "Object.assign into a literal",
        &hot_loop(
            "class P { x = 1; }",
            "const o = new P(); const alias: any = o; const copy: any = Object.assign({}, alias);",
            "o.x",
        ),
        &["3000"],
    );
}
