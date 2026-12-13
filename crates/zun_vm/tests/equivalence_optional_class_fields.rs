//! Tier 0 / Tier 1 equivalence for a class field declared with `?`.
//!
//! `class C { a?: number; constructor(a?: number) { this.a = a; } }` is
//! strict-clean, idiomatic TypeScript. `new C()` threw
//! `TypeError: Cannot store undefined in the typed field 'a'` where node
//! answers `undefined`, because the `?` never left the front end:
//! `zun_syntax::ast::ClassField` carried no optionality flag, so `a?: number`
//! and `a: number` produced the same AST and the field kept a typed float
//! slot, which has no representative for an absent value.
//!
//! The flag now reaches `zun_sema::Checker::widen_for_absent`, the decision
//! `T | null` already went through:
//!
//! | optional field | slot |
//! |---|---|
//! | `a?: C` for a class `C` | a typed, null-capable reference |
//! | every other `a?: T` | dynamic (`Ty::Any`) |
//!
//! The reference row carries a deliberate divergence, the same one
//! `tests/classes/null-array-slot-consumers.ts` records: an unassigned
//! reference slot decodes as `null`, where node and Bun answer `undefined`.
//! Each fixture below names node's answer.
//!
//! Every fixture runs on Tier 0 and on the bridged host and requires identical
//! outcomes. The derived-class pair is the shape that matters most: with a
//! single declaration `zun_sema::unset_fields::may_be_unset` widens the slot
//! regardless, so only the pair proves the `?` itself.

use zun_interp::{run_with, CaptureOutput};

/// These fixtures use class-field `?`, type annotations and `try`/`catch`, so
/// they all go through the OXC front end with the std prelude.
const OXC: &str = "//oxc\n";

fn compile(src: &str) -> Vec<u8> {
    zun_compiler::compile_with_oxc(src, true)
        .expect("compiles")
        .write()
}

/// What a run observably did: its printed lines and how it ended.
type Outcome = (Vec<String>, Result<(), String>);

/// A failure reduced to its cause: the two entry points wrap it in different
/// error enums and attribute it to different frames.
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

fn run_hooked(bytes: &[u8]) -> Outcome {
    let mut out = CaptureOutput::default();
    let result = match zun_vm::execute_with_osr_counts(bytes, &mut out, 2) {
        Ok(_) => Ok(()),
        Err(e) => Err(failure(format!("{e:?}"))),
    };
    (out.lines, result)
}

/// Both tiers agree and print `want`.
fn agrees(name: &str, src: &str, want: &[&str]) {
    let bytes = compile(src);
    let plain = run_plain(&bytes);
    let hooked = run_hooked(&bytes);
    assert_eq!(plain, hooked, "{name}: the hooked run differs from Tier 0");
    assert_eq!(plain.1, Ok(()), "{name}: the program must not fail");
    assert_eq!(plain.0, want, "{name}: unexpected output");
}

/// **The case the change exists for.** node prints the same three lines.
#[test]
fn an_optional_field_takes_an_absent_constructor_argument() {
    agrees(
        "optional field from an optional parameter",
        &format!(
            "{OXC}class C {{ a?: number; constructor(a?: number) {{ this.a = a; }} }}\n\
             console.log(String(new C().a));\n\
             const d = new C(5);\n\
             console.log(String(d.a));\n\
             d.a = undefined;\n\
             console.log(String(d.a));\n"
        ),
        &["undefined", "5", "undefined"],
    );
}

/// An initializer does not make the slot typed again: `a?: number = 1` starts
/// at `1` and still admits `undefined`. Before the fix the first line printed
/// `1` and the store threw. node: `1`, `undefined`.
#[test]
fn an_optional_field_with_an_initializer_still_admits_undefined() {
    agrees(
        "optional field with an initializer",
        &format!(
            "{OXC}class C {{ a?: number = 1; }}\n\
             const c = new C();\n\
             console.log(String(c.a));\n\
             c.a = undefined;\n\
             console.log(String(c.a));\n"
        ),
        &["1", "undefined"],
    );
}

/// A `#private` optional field, reached through the methods that own it.
/// node prints the same three lines.
#[test]
fn a_private_optional_field_admits_undefined() {
    agrees(
        "private optional field",
        &format!(
            "{OXC}class C {{\n\
               #a?: number;\n\
               put(v?: number) {{ this.#a = v; }}\n\
               get() {{ return this.#a; }}\n\
             }}\n\
             const c = new C();\n\
             console.log(String(c.get()));\n\
             c.put(3); console.log(String(c.get()));\n\
             c.put(); console.log(String(c.get()));\n"
        ),
        &["undefined", "3", "undefined"],
    );
}

/// The shape that proves the `?` and not `may_be_unset`: a derived class
/// redeclaring an optional field its base also declares. With one declaration
/// the widening heuristic already fires; with the pair, Zun used to read the
/// base's typed float slot and print `0`, then throw on the store. node:
/// `undefined`, `undefined`.
#[test]
fn an_optional_field_redeclared_over_a_base_declaration_is_still_optional() {
    agrees(
        "derived optional field over a base declaration",
        &format!(
            "{OXC}class B {{ a?: number; }}\n\
             class C extends B {{ a?: number; }}\n\
             const c = new C();\n\
             console.log(String(c.a));\n\
             c.a = undefined;\n\
             console.log(String(c.a));\n"
        ),
        &["undefined", "undefined"],
    );
}

/// `a?: D` for a class `D` keeps a **typed reference** slot, so the store is
/// accepted and the unassigned read decodes as the null reference.
///
/// This is the one deliberate divergence of the change: node prints
/// `undefined|undefined` for the first line, where Zun prints `null|object`.
/// Matching node would mean giving up the typed reference layout for every
/// optional field of class type, which is the same trade `C | null` already
/// settled the other way. `== null`, which both runtimes answer `true`, is
/// what `tests/classes/optional-field-slots.ts` compares instead.
#[test]
fn an_optional_reference_field_keeps_a_typed_slot_and_reads_back_null() {
    agrees(
        "optional reference field",
        &format!(
            "{OXC}class D {{ tag = 7; }}\n\
             class C {{ r?: D; constructor(r?: D) {{ this.r = r; }} }}\n\
             const absent = new C().r;\n\
             console.log(String(absent) + \"|\" + typeof absent);\n\
             console.log(String(new C().r == null));\n\
             console.log(String(new C(new D()).r!.tag));\n"
        ),
        &["null|object", "true", "7"],
    );
}

/// The neighbouring spellings, unchanged by this stage and recorded so a later
/// change to the widening heuristic cannot move them silently: `declare a?: T`
/// emits no slot, and `b!: T` (definite assignment) is widened by
/// `may_be_unset` because nothing assigns it. node prints the same line.
#[test]
fn declare_and_definite_assignment_already_read_back_absent() {
    agrees(
        "declare and definite assignment",
        &format!(
            "{OXC}class C {{ declare a?: number; b!: number; }}\n\
             const c = new C();\n\
             console.log(String(c.a) + \"|\" + String(c.b));\n"
        ),
        &["undefined|undefined"],
    );
}

/// An optional **method** is a method, not a slot: `m?(): string` was never
/// affected, and is pinned here because it shares the `?` spelling.
///
/// The call is guarded rather than written `c.m!()` or `c.m?.()`, both of
/// which fail on this engine for reasons unrelated to `?` -- they fail the
/// same way on a non-optional method, with a bogus arity diagnostic and a
/// verifier `StackUnderflow` respectively. Recorded in
/// `docs/refactor-findings.md`.
#[test]
fn an_optional_method_is_still_a_method() {
    agrees(
        "optional method",
        &format!(
            "{OXC}class C {{ m?(): string {{ return \"called\"; }} }}\n\
             const c = new C();\n\
             console.log(typeof c.m);\n\
             console.log(c.m ? c.m() : \"absent\");\n"
        ),
        &["function", "called"],
    );
}
