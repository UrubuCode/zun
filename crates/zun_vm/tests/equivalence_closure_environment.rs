//! Tier 0 / Tier 1 equivalence for the typed closure capture environment.
//!
//! A closure's environment used to be a string-keyed `DynamicObject`
//! (`new.dynamic`, then `dup` + `box.any` + `stdyn $captureN` + `pop` per
//! capture); it is now a typed instance of a class shared by every closure with
//! the same ordered slot-kind vector, built with one `newobj`. Measured on the
//! build VM, `alloc_dynamic` — a heap allocation plus an insert into the heap's
//! `dynamic_objects` side table — was ~2.9 µs of the ~3.5 µs a closure cost with
//! **zero** captures, against ~0.6 µs for a Tier 0 `newobj`.
//!
//! Two hazards make this a correctness test and not only a speed one:
//!
//! 1. **Definite assignment.** An unboxed slot has no encoding for `undefined`
//!    and keeps the kind's own coercion instead (`value::foreign_slot_coercion`:
//!    NaN for a float), where the dictionary stored the `undefined` itself — and
//!    a capture is read back through a *typed* `ldfld`, which is committed to
//!    that coercion in both tiers. A typed parameter the caller omitted keeps
//!    the absent sentinel, so `(mk as any)()` reads its `number` capture back as
//!    `undefined` — which is node's answer too. Such a capture must get an `any`
//!    slot. This is the fixture that would have caught the regression (a
//!    TypeError when `newobj` still refused such a store, `NaN` now).
//! 2. **Not every capture kind can be a field.** A `Function` field decodes to
//!    `Void` and a function value cannot box to `Any` either, so a closure with
//!    a `Function`-typed by-value capture keeps the dictionary environment,
//!    all or nothing. Both representations coexist in one module and a nested
//!    creation reads the parent in the parent's representation.
//!
//! This stage does **not** make a closure-creating method Tier 1 eligible:
//! `zun_codegen::eligible::function_value_call_ok` refuses a rid-0
//! `CallIndirect` for whole methods as well as for loop regions. The fixtures
//! still run on both paths, so that stays a measurement rather than an
//! assumption, and the day eligibility opens up they already cover it.

use zun_interp::{run_with, CaptureOutput};

/// Standard TS through the OXC front end.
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

/// Run `src` interpreted and with the JIT bridged; both must agree, succeed and
/// print `want`.
fn agrees(name: &str, src: &str, want: &[&str]) {
    let bytes = compile(src);
    let plain = run_plain(&bytes);
    let hooked = run_hooked(&bytes);
    assert_eq!(plain.0, hooked.0, "{name}: the JIT run printed differently");
    assert_eq!(plain.1, hooked.1, "{name}: the JIT run ended differently");
    assert_eq!(plain.1, Ok(()), "{name}: the program must not fail");
    assert_eq!(plain.0, want, "{name}: unexpected output");
}

// ---------------------------------------------------------------------------
// Hazard 1: definite assignment.
// ---------------------------------------------------------------------------

/// **The case the definite-assignment analysis exists for.** An unboxed `f64`
/// slot would make `newobj` throw here; node prints `undefined`.
#[test]
fn an_omitted_typed_parameter_captured_by_value_still_reads_undefined() {
    agrees(
        "omitted parameter by value",
        &format!(
            "{OXC}function mk(k: number): () => number {{ return () => k; }}\n\
             const loose: any = mk;\n\
             console.log(String(loose()()));\n\
             console.log(String(mk(7)()));\n"
        ),
        &["undefined", "7"],
    );
}

/// The same binding mutated, so it is captured by cell. The cell's own field is
/// `any`, so the sentinel survives and the arithmetic is node's `NaN`.
#[test]
fn an_omitted_typed_parameter_captured_by_cell_still_reads_nan() {
    agrees(
        "omitted parameter by cell",
        &format!(
            "{OXC}function mk(k: number): () => number {{ k = k + 1; return () => k; }}\n\
             const loose: any = mk;\n\
             console.log(String(loose()()));\n\
             console.log(String(mk(7)()));\n"
        ),
        &["NaN", "8"],
    );
}

/// `emit_param_cells` builds a captured parameter's cell *before* the
/// default-value prologue replaces the sentinel, so the cell is written while
/// the slot is still absent.
#[test]
fn a_defaulted_captured_parameter_applies_its_default_through_the_cell() {
    agrees(
        "defaulted captured parameter",
        &format!(
            "{OXC}function mk(k: number = 4): () => number {{ k = k + 1; return () => k; }}\n\
             const loose: any = mk;\n\
             console.log(String(loose()()));\n\
             console.log(String(mk(10)()));\n"
        ),
        &["5", "11"],
    );
}

/// A closure written above the declaration it reads: the binding is a forward
/// cell holding the uninitialized mark until the declaration runs.
#[test]
fn a_forward_capture_reads_the_value_its_declaration_stores() {
    agrees(
        "forward capture",
        &format!(
            "{OXC}function f(): number {{\n\
             \x20 const read = () => w;\n\
             \x20 const w: number = 5;\n\
             \x20 return read();\n\
             }}\n\
             console.log(String(f()));\n"
        ),
        &["5"],
    );
}

// ---------------------------------------------------------------------------
// Hazard 2: a capture kind that cannot be a field.
// ---------------------------------------------------------------------------

/// A capture annotated with an arrow type is *not* `Ty::Function`, so it takes
/// an ordinary `any` slot — which carries a callable because `Value::box_any`
/// wraps a function value in a function cell that `unbox_any` recovers. This is
/// the shape that proves it, and the nested closure captures the callable's
/// holder in turn.
#[test]
fn a_callable_in_an_any_slot_is_still_callable() {
    agrees(
        "callable in an any slot",
        &format!(
            "{OXC}function higher(f: (x: number) => number): () => number {{\n\
             \x20 const inner = (): number => f(2) + 1;\n\
             \x20 return (): number => inner() + 1;\n\
             }}\n\
             console.log(String(higher((x: number) => x * 10)()));\n"
        ),
        &["22"],
    );
}

/// The `Function` spelling *is* `Ty::Function`, and that closure keeps the
/// dictionary environment all or nothing. Both representations have to coexist
/// in one module, with the typed closure here reading a dictionary parent.
#[test]
fn a_function_typed_capture_keeps_working_beside_typed_environments() {
    agrees(
        "Function-typed capture",
        &format!(
            "{OXC}function higher(f: Function): () => number {{\n\
             \x20 const inner = (): number => (f(2) as number) + 1;\n\
             \x20 return (): number => inner() + 1;\n\
             }}\n\
             console.log(String(higher((x: number) => x * 10)()));\n"
        ),
        &["22"],
    );
}

/// The two environment representations coexisting in one module, both hot. A
/// closure with a literal `Function` capture keeps the dictionary environment and
/// reads it with `lddyn`; the one beside it is a typed class instance read with
/// `ldfld`. The call count is far past the JIT threshold, so Tier 1 attempts each
/// body and anything that confused the two representations -- a shared local-0
/// kind, a plan looked up by the wrong closure index -- would be a wrong answer
/// here rather than a slow one.
#[test]
fn a_hot_function_typed_capture_closure_answers_the_same_on_both_tiers() {
    agrees(
        "hot Function-typed capture",
        &format!(
            "{OXC}function dyn_env(f: Function, k: number): () => number {{\n\
             \x20 return (): number => (f(k) as number) + k;\n\
             }}\n\
             function typed_env(k: number): () => number {{ return () => k + 1; }}\n\
             let total: number = 0;\n\
             for (let i: number = 0; i < 3000; i = i + 1) {{\n\
             \x20 total = total + dyn_env((x: number) => x * 2, i)() + typed_env(i)();\n\
             }}\n\
             console.log(String(total));\n"
        ),
        // sum over i of (2i + i) + (i + 1) = 4i + 1, for i in 0..3000: 17997000.
        &["17997000"],
    );
}

// ---------------------------------------------------------------------------
// The representations themselves.
// ---------------------------------------------------------------------------

/// The shared zero-field `<env0>`, which covers 54% of the closures in `tests/`.
#[test]
fn a_capture_less_closure_answers_the_same_on_both_tiers() {
    agrees(
        "capture-less closure",
        &format!(
            "{OXC}function mk(): () => number {{ return () => 11; }}\n\
             let total: number = 0;\n\
             for (let i: number = 0; i < 1000; i = i + 1) {{ total = total + mk()(); }}\n\
             console.log(String(total));\n"
        ),
        &["11000"],
    );
}

/// One slot of each kind, definitely assigned, so each may be unboxed. The
/// point is that an unboxed slot decodes to the static type with no carrier.
#[test]
fn every_definitely_assigned_slot_kind_round_trips() {
    agrees(
        "every slot kind",
        &format!(
            "{OXC}function mk(): () => string {{\n\
             \x20 const n: number = 3;\n\
             \x20 const s: string = \"s\";\n\
             \x20 const b: boolean = true;\n\
             \x20 const a: number[] = [1, 2];\n\
             \x20 const o: any = {{ v: 9 }};\n\
             \x20 return () => n + \"/\" + s + \"/\" + b + \"/\" + a[1] + \"/\" + o.v;\n\
             }}\n\
             console.log(mk()());\n"
        ),
        &["3/s/true/2/9"],
    );
}

/// A by-cell capture is a reference slot in the environment, and the cell is
/// shared: writes through either closure are seen by both.
#[test]
fn two_closures_over_one_cell_share_the_binding() {
    agrees(
        "shared cell",
        &format!(
            "{OXC}function counter(): [() => void, () => number] {{\n\
             \x20 let n: number = 0;\n\
             \x20 return [() => {{ n = n + 1; }}, () => n];\n\
             }}\n\
             const pair = counter();\n\
             pair[0]();\n\
             pair[0]();\n\
             console.log(String(pair[1]()));\n"
        ),
        &["2"],
    );
}

/// An inherited capture copies the parent's slot, by value and by cell, and
/// parent and child agree on the slot kind without a second analysis.
#[test]
fn an_inherited_capture_reads_the_parent_environment() {
    agrees(
        "inherited capture",
        &format!(
            "{OXC}function nested(a: number, b: string): () => string {{\n\
             \x20 let count: number = 0;\n\
             \x20 const middle = (): (() => string) => {{\n\
             \x20   count = count + 1;\n\
             \x20   return (): string => b + a + count;\n\
             \x20 }};\n\
             \x20 const first = middle();\n\
             \x20 middle();\n\
             \x20 return first;\n\
             }}\n\
             console.log(nested(1, \"x\")());\n"
        ),
        &["x12"],
    );
}

/// A `for` loop's per-iteration binding moves the captured variable into a
/// fresh cell before each update, so each closure keeps its own value. That
/// renewal is a `CellNew` node now instead of a `$value` object literal.
#[test]
fn per_iteration_loop_cells_keep_one_value_each() {
    agrees(
        "per-iteration cells",
        &format!(
            "{OXC}const fs: (() => number)[] = [];\n\
             for (let i: number = 0; i < 4; i = i + 1) {{ fs.push(() => i); }}\n\
             let shown: string = \"\";\n\
             for (let j: number = 0; j < fs.length; j = j + 1) {{ shown = shown + fs[j](); }}\n\
             console.log(shown);\n"
        ),
        &["0123"],
    );
}

/// An environment that holds the only reference to an object has to be traced:
/// the collector reaches it through `TypeSystem::reference_slots_by_type`, and
/// a closure's environment is a root via
/// `Heap::collect_with_function_roots`. Allocating inside the loop is what makes
/// a collection actually happen here.
#[test]
fn an_object_reachable_only_through_an_environment_survives_collection() {
    agrees(
        "traced environment slot",
        &format!(
            "{OXC}function mk(i: number): () => number {{\n\
             \x20 const held: any = {{ v: i }};\n\
             \x20 return (): number => held.v as number;\n\
             }}\n\
             let last: () => number = mk(0);\n\
             let sum: number = 0;\n\
             for (let i: number = 0; i < 4000; i = i + 1) {{\n\
             \x20 const f = mk(i);\n\
             \x20 if (i % 1000 === 0) {{ sum = sum + f(); }}\n\
             \x20 last = f;\n\
             }}\n\
             console.log(String(sum) + \" \" + String(last()));\n"
        ),
        &["6000 3999"],
    );
}
