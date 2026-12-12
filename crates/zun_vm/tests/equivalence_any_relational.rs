//! A relational compare (`<`, `<=`, `>`, `>=`) of one `any` against a typed `f64`
//! inside a loop-region OSR translation is a numeric tag guard plus a deopt exit.
//!
//! `AnyTag::Int` and `AnyTag::Float` take the native path: the payload becomes an
//! `f64` (`bitcast` for `Float`, `fcvt_from_sint` for `Int`) and an **ordered**
//! `fcmp` answers, which is exactly Tier 0's `Int`/`Float` x `Float` arm of
//! `stack::compare`. Every other tag hands the frame back at the `cmp` instruction
//! itself, so Tier 0 re-executes the whole instruction once --
//! `coerce_relational_operands` included, which is where ToPrimitive, BigInt
//! ordering and the Symbol TypeError live. A user `valueOf` therefore runs exactly
//! once per comparison, in Tier 0.
//!
//! Every fixture asserts the **counts**, not only the values: a loop whose body
//! never reaches native code would agree with Tier 0 for the wrong reason. Three
//! shapes make that happen, and each is avoided deliberately here:
//!
//! - OSR is entered at a **back-edge**, so the guarded compare is in the loop
//!   *body* with a typed numeric bound. `for (…; i < undefined; …)` exits before
//!   the first back-edge and proves nothing.
//! - Demotion is sticky per (method, header) after 8 deopts at a ratio of at least
//!   half, so each case is its own program.
//! - A raw `Value::Str` in an `Other` local is refused at OSR entry by
//!   `packs_into`, so a string reaches the guard through a mid-loop flip from a
//!   `string` local, never as the loop's initial state.

use std::sync::Mutex;

use zun_interp::{run_with, CaptureOutput};

/// The deopt stress mode is process-global, so the sweep runs under one lock.
static ENV_LOCK: Mutex<()> = Mutex::new(());

const STRESS: &str = "ZUN_JIT_DEOPT_STRESS";
const STRESS_ANY: &str = "ZUN_JIT_DEOPT_STRESS_ANY";

/// Sources starting with this marker go through the OXC front end (standard TS with
/// the std prelude, so `Symbol` and `BigInt` exist); the rest through the subset
/// parser.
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
/// Returns the printed lines plus the OSR transfer and deopt counts.
fn run_both(name: &str, src: &str) -> (Vec<String>, u64, u64) {
    let bytes = compile(src);
    let plain = run_plain(&bytes);
    let (hooked, transfers, deopts) = run_hooked(&bytes);
    assert_eq!(plain, hooked, "{name}: the hooked run differs from Tier 0");
    (plain.0, transfers, deopts)
}

/// The guard holds on every iteration: the loop runs native and never deopts.
fn fast_path(name: &str, src: &str, want: &[&str]) {
    // The stress sweep changes the deopt count of every run in the process.
    let _env = ENV_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let (lines, transfers, deopts) = run_both(name, src);
    assert_eq!(lines, want, "{name}: unexpected output");
    assert!(transfers > 0, "{name}: the loop never reached native code");
    assert_eq!(deopts, 0, "{name}: the guarded fast path must not deopt");
}

/// The guard fails: the loop still runs native, and hands back at the compare.
fn deopts(name: &str, src: &str, want: &[&str]) {
    // The stress sweep changes the deopt count of every run in the process.
    let _env = ENV_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let (lines, transfers, deopts) = run_both(name, src);
    assert_eq!(lines, want, "{name}: unexpected output");
    assert!(transfers > 0, "{name}: the loop never reached native code");
    assert!(deopts > 0, "{name}: the guard was expected to fail at least once");
}

/// The shape has no lowering: the loop stays interpreted, with the same result.
fn refused(name: &str, src: &str, want: &[&str]) {
    // The stress sweep changes the deopt count of every run in the process.
    let _env = ENV_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let (lines, transfers, _) = run_both(name, src);
    assert_eq!(lines, want, "{name}: unexpected output");
    assert_eq!(transfers, 0, "{name}: the loop was expected to stay interpreted");
}

// ---------------------------------------------------------------------------
// Sources. Each is a whole program with the guarded compare in the loop body and
// a typed `number` bound, so the back-edge is reached and OSR is entered.
// ---------------------------------------------------------------------------

/// `x` is an `any` holding `7.5`; the compare is `i < x` in the body.
const FLOAT_FAST: &str = "function main() { let x: any = 7.5; let n = 40; let a = 0; let i = 0; \
     while (i < n) { if (i < x) { a = a + 1; } i = i + 1; } print(a); }";

/// `x` is an `any` boxed from an `i64`, so its tag is `Int`, not `Float`.
const INT_FAST: &str = "function main() { let k: i64 = 5; let x: any = k; let n = 40; let a = 0; let i = 0; \
     while (i < n) { if (i < x) { a = a + 1; } i = i + 1; } print(a); }";

/// All four operators with the `any` on each side, over asymmetric non-NaN values
/// (`x` is 7.5, `z` is 3.25). A swapped `fcmp` operand flips four of the eight
/// counters, and two guarded compares already share this one loop.
const OPERATOR_MATRIX: &str =
    "function main() { let x: any = 7.5; let z = 3.25; let n = 40; let i = 0; \
     let c0 = 0; let c1 = 0; let c2 = 0; let c3 = 0; let c4 = 0; let c5 = 0; let c6 = 0; let c7 = 0; \
     while (i < n) { \
       if (z < x) { c0 = c0 + 1; } if (x < z) { c1 = c1 + 1; } \
       if (z <= x) { c2 = c2 + 1; } if (x <= z) { c3 = c3 + 1; } \
       if (z > x) { c4 = c4 + 1; } if (x > z) { c5 = c5 + 1; } \
       if (z >= x) { c6 = c6 + 1; } if (x >= z) { c7 = c7 + 1; } \
       i = i + 1; } \
     print(c0); print(c1); print(c2); print(c3); print(c4); print(c5); print(c6); print(c7); }";

/// A `Float`-tagged NaN: all four operators are false on both sides. Catches `>=`
/// built as `!(<)` and any unordered condition code.
const NAN_MATRIX: &str =
    "function main() { let x: any = 0.0 / 0.0; let z = 1.0; let n = 40; let i = 0; \
     let c0 = 0; let c1 = 0; let c2 = 0; let c3 = 0; let c4 = 0; let c5 = 0; let c6 = 0; let c7 = 0; \
     while (i < n) { \
       if (z < x) { c0 = c0 + 1; } if (x < z) { c1 = c1 + 1; } \
       if (z <= x) { c2 = c2 + 1; } if (x <= z) { c3 = c3 + 1; } \
       if (z > x) { c4 = c4 + 1; } if (x > z) { c5 = c5 + 1; } \
       if (z >= x) { c6 = c6 + 1; } if (x >= z) { c7 = c7 + 1; } \
       i = i + 1; } \
     print(c0); print(c1); print(c2); print(c3); print(c4); print(c5); print(c6); print(c7); }";

/// `0 < -0` is false and `0 <= -0` is true; +/-Infinity order normally.
const ZERO_AND_INFINITY: &str =
    "function main() { let x: any = -0.0; let p: any = 1.0 / 0.0; let m: any = -1.0 / 0.0; \
     let z = 0.0; let n = 40; let i = 0; \
     let c0 = 0; let c1 = 0; let c2 = 0; let c3 = 0; \
     while (i < n) { \
       if (z < x) { c0 = c0 + 1; } if (z <= x) { c1 = c1 + 1; } \
       if (z < p) { c2 = c2 + 1; } if (z < m) { c3 = c3 + 1; } \
       i = i + 1; } \
     print(c0); print(c1); print(c2); print(c3); }";

/// `Int`-tagged payloads on the full 64-bit word: negative, exactly 2^31, 2^53 + 1,
/// and a `u64` past `i64::MAX`. Tier 0 unboxes an `Int` tag as a signed `i64` and
/// converts with `as f64`, so `fcvt_from_sint` is the matching instruction even for
/// the wrapped `u64` (both tiers read it as -1).
const INT_PAYLOAD_EDGES: &str =
    "function main() { let k: i64 = 9007199254740992; k = k + 1; let big: u64 = 0; big = big - 1; \
     let neg: i64 = 0 - 5; let at31: i64 = 2147483648; \
     let xk: any = k; let xb: any = big; let xn: any = neg; let x31: any = at31; \
     let z = 2147483648.0; let n = 40; let i = 0; \
     let c0 = 0; let c1 = 0; let c2 = 0; let c3 = 0; \
     while (i < n) { \
       if (z < xk) { c0 = c0 + 1; } if (z <= x31) { c1 = c1 + 1; } \
       if (xn < z) { c2 = c2 + 1; } if (z < xb) { c3 = c3 + 1; } \
       i = i + 1; } \
     print(c0); print(c1); print(c2); print(c3); }";

/// The compare runs with a non-empty residual stack below its operands (the
/// partially evaluated `a + …`).
const RESIDUAL_STACK: &str =
    "function main() { let x: any = 7.5; let n = 40; let a = 0; let i = 0; \
     while (i < n) { a = a + (i < x ? 1.0 : 2.0); i = i + 1; } print(a); }";

/// The `do … while` form: the guarded compare is in the body, the bound typed.
const DO_WHILE: &str = "function main() { let x: any = 7.5; let n = 40; let a = 0; let i = 0; \
     do { if (i < x) { a = a + 1; } i = i + 1; } while (i < n); print(a); }";

/// Another `any` sits on the operand stack *below* the two operands (the first
/// argument of `g`). The deopt-site argument -- "Tier 0 re-executes this one
/// instruction" -- does not cover a slot whose consumer is some later instruction,
/// so the translator refuses the loop. The eligibility mirror cannot see the
/// operand stack, so this refusal is a late one, like the `unbox.any` string guard's.
const ANY_BELOW: &str = "function g(p: any, q: boolean): number { return q ? 1.0 : 2.0; } \
     function main() { let y: any = 1.0; let x: any = 7.5; let n = 40; let a = 0; let i = 0; \
     while (i < n) { a = a + g(y, i < x); i = i + 1; } print(a); }";

/// Same shape with a typed `number` below the operands instead of an `any`: the
/// control that shows `ANY_BELOW` is refused for the residual slot and not because
/// of `g`.
const NUMBER_BELOW: &str = "function g(p: number, q: boolean): number { return q ? 1.0 : 2.0; } \
     function main() { let y = 1.0; let x: any = 7.5; let n = 40; let a = 0; let i = 0; \
     while (i < n) { a = a + g(y, i < x); i = i + 1; } print(a); }";

/// A literal `undefined` operand would fail the guard on every iteration, so the
/// lowering is declined rather than emitting a loop that only ever deopts.
const LITERAL_UNDEFINED: &str = "function main() { let n = 40; let a = 0; let i = 0; \
     while (i < n) { if (i < undefined) { a = a + 1; } i = i + 1; } print(a); }";

/// `x` flips from a number to a numeric string mid-loop, with `a` and `i` already
/// advanced: the deopt carries live locals back. Both orders of the operands are
/// exercised after the flip.
const FLIP_TO_STRING: &str =
    "function main() { let s = \"7\"; let x: any = 3.0; let n = 400; let a = 0; let b = 0; let i = 0; \
     while (i < n) { if (i === 100) { x = s; } if (i < x) { a = a + 1; } if (x < i) { b = b + 1; } i = i + 1; } \
     print(a); print(b); }";

const FLIP_TO_UNDEFINED: &str =
    "function main() { let x: any = 1.0; x = undefined; let n = 40; let a = 0; let i = 0; \
     while (i < n) { if (i < x) { a = a + 1; } i = i + 1; } print(a); }";

const NULL_ANY: &str = "function main() { let x: any = 1.0; x = null; let n = 40; let a = 0; let i = 0; \
     while (i < n) { if (i < x) { a = a + 1; } i = i + 1; } print(a); }";

const BOOL_ANY: &str = "function main() { let x: any = true; let n = 40; let a = 0; let i = 0; \
     while (i < n) { if (i < x) { a = a + 1; } i = i + 1; } print(a); }";

/// A BigInt orders by exact mathematical value, never through a rounded `number`,
/// which only `coerce_relational_operands` does -- so it must deopt.
const BIGINT_ANY: &str = "//oxc\nfunction main() { let x: any = BigInt(7); let n = 20; let a = 0; let i = 0; \
     while (i < n) { if (i < x) { a = a + 1; } i = i + 1; } print(a); }";

/// A counting `valueOf`: the guard is pure, so the deopt must not run it, and Tier 0
/// must run it exactly once per comparison. 20 iterations, so 20 calls.
const COUNTING_VALUEOF: &str = "//oxc\nclass V { c: number = 0; valueOf(): number { this.c = this.c + 1; return 7.0; } }\n\
     function main() { const v = new V(); let x: any = v; let n = 20; let a = 0; let i = 0; \
     while (i < n) { if (i < x) { a = a + 1; } i = i + 1; } print(a); print(v.c); }";

/// `x` flips to an object with a `valueOf` and then back to a number.
const FLIP_OBJECT_AND_BACK: &str = "//oxc\nfunction main() { const o = { valueOf(): number { return 1000.0; } }; \
     let x: any = 3.0; let n = 400; let a = 0; let i = 0; \
     while (i < n) { if (i === 100) { x = o; } if (i === 300) { x = 7.0; } if (i < x) { a = a + 1; } i = i + 1; } print(a); }";

/// A Symbol operand makes Tier 0 throw a TypeError. The loop region refuses an
/// exception handler, so the `try` is in the caller; the flip happens once the loop
/// is already native, because a throw on the first iteration would never reach a
/// back-edge.
const FLIP_TO_SYMBOL: &str = "//oxc\nfunction inner(): number { const s: any = Symbol(\"s\"); let x: any = 3.0; \
     let n = 400; let a = 0; let i = 0; \
     while (i < n) { if (i === 100) { x = s; } if (i < x) { a = a + 1; } i = i + 1; } return a; } \
     function main() { try { print(inner()); } catch (e) { print(\"caught\"); } }";

// ---------------------------------------------------------------------------
// Fast path: the tag guard holds, nothing deopts.
// ---------------------------------------------------------------------------

#[test]
fn a_float_tagged_any_compares_natively() {
    fast_path("float", FLOAT_FAST, &["8"]);
}

#[test]
fn an_int_tagged_any_compares_natively() {
    fast_path("int", INT_FAST, &["5"]);
}

#[test]
fn all_four_operators_answer_with_the_any_on_either_side() {
    fast_path(
        "operator matrix",
        OPERATOR_MATRIX,
        &["40", "0", "40", "0", "0", "40", "0", "40"],
    );
}

#[test]
fn a_nan_any_is_false_for_all_four_operators() {
    fast_path(
        "nan",
        NAN_MATRIX,
        &["0", "0", "0", "0", "0", "0", "0", "0"],
    );
}

#[test]
fn signed_zero_and_infinity_order_as_ieee_says() {
    fast_path("zero and infinity", ZERO_AND_INFINITY, &["0", "40", "40", "0"]);
}

#[test]
fn an_int_tagged_payload_converts_on_the_full_word() {
    fast_path("int payload edges", INT_PAYLOAD_EDGES, &["40", "40", "40", "0"]);
}

#[test]
fn a_guarded_compare_works_with_a_non_empty_residual_stack() {
    fast_path("residual stack", RESIDUAL_STACK, &["72"]);
}

#[test]
fn a_do_while_loop_takes_the_guarded_path() {
    fast_path("do while", DO_WHILE, &["8"]);
}

// ---------------------------------------------------------------------------
// Refused shapes: the loop stays interpreted and the result is unchanged.
// ---------------------------------------------------------------------------

#[test]
fn an_any_below_the_operands_refuses_the_loop() {
    refused("any below the operands", ANY_BELOW, &["72"]);
    // The control: with a number in that slot the same loop is admitted, so the
    // refusal above is about the residual `any` and not about `g`.
    fast_path("number below the operands", NUMBER_BELOW, &["72"]);
}

#[test]
fn a_literal_undefined_operand_refuses_the_loop() {
    refused("literal undefined", LITERAL_UNDEFINED, &["0"]);
}

// ---------------------------------------------------------------------------
// Deopt: the guard fails and Tier 0 re-executes the whole compare.
// ---------------------------------------------------------------------------

#[test]
fn a_numeric_string_deopts_and_compares_as_tier0_does() {
    deopts("flip to a string", FLIP_TO_STRING, &["3", "396"]);
}

#[test]
fn an_undefined_any_deopts() {
    deopts("undefined", FLIP_TO_UNDEFINED, &["0"]);
}

#[test]
fn a_null_any_deopts() {
    deopts("null", NULL_ANY, &["0"]);
}

#[test]
fn a_bool_any_deopts() {
    deopts("bool", BOOL_ANY, &["1"]);
}

#[test]
fn a_bigint_any_deopts_and_orders_exactly() {
    deopts("bigint", BIGINT_ANY, &["7"]);
}

#[test]
fn a_counting_valueof_runs_exactly_once_per_comparison() {
    // 20 iterations, 20 comparisons, 20 `valueOf` calls -- the guard itself runs
    // none, and the deopt re-executes the instruction exactly once.
    deopts("counting valueOf", COUNTING_VALUEOF, &["7", "20"]);
}

#[test]
fn a_mid_loop_flip_to_an_object_and_back_deopts_with_live_locals() {
    deopts("flip to an object and back", FLIP_OBJECT_AND_BACK, &["203"]);
}

#[test]
fn a_symbol_operand_throws_the_tier0_typeerror_after_the_deopt() {
    deopts("flip to a symbol", FLIP_TO_SYMBOL, &["caught"]);
}

// ---------------------------------------------------------------------------
// Forced-deopt sweep: `ZUN_JIT_DEOPT_STRESS=N` with `ZUN_JIT_DEOPT_STRESS_ANY=1`
// hands the frame back at boundary N of the region even where the guard would have
// held, which checks the compiled fast path against Tier 0 directly (and the deopt
// site's operand-stack encoding at the compare itself, whose stack holds an `any`).
// ---------------------------------------------------------------------------

/// Boundaries swept per fixture. The longest region here (the operator matrix) is
/// about 90 instructions.
const SWEEP: usize = 100;

fn sweep(name: &str, src: &str) {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bytes = compile(src);
    let plain = run_plain(&bytes);

    std::env::remove_var(STRESS);
    std::env::remove_var(STRESS_ANY);
    let (baseline, transfers, deopts) = run_hooked(&bytes);
    assert_eq!(plain, baseline, "{name}: the no-stress hooked run differs");
    assert!(transfers > 0, "{name}: the loop never reached native code");

    std::env::set_var(STRESS_ANY, "1");
    let mut forced = 0u64;
    for at in 0..SWEEP {
        std::env::set_var(STRESS, at.to_string());
        let (outcome, _, stress_deopts) = run_hooked(&bytes);
        std::env::remove_var(STRESS);
        assert_eq!(
            plain, outcome,
            "{name}: a deopt forced at instruction {at} of the region changed the result"
        );
        forced += stress_deopts;
    }
    std::env::remove_var(STRESS_ANY);
    assert!(
        forced > deopts,
        "{name}: the sweep forced no extra deopt, so it proved nothing"
    );
}

#[test]
fn forcing_the_deopt_where_the_guard_would_hold_never_changes_the_result() {
    for (name, src) in [
        ("float", FLOAT_FAST),
        ("int", INT_FAST),
        ("operator matrix", OPERATOR_MATRIX),
        ("nan", NAN_MATRIX),
        ("zero and infinity", ZERO_AND_INFINITY),
        ("int payload edges", INT_PAYLOAD_EDGES),
        ("residual stack", RESIDUAL_STACK),
        ("do while", DO_WHILE),
        ("flip to a string", FLIP_TO_STRING),
        ("flip to an object and back", FLIP_OBJECT_AND_BACK),
    ] {
        sweep(name, src);
    }
}
