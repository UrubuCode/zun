//! Unary `+` across both tiers.
//!
//! `+x` has no operator of its own: `zun_syntax` desugars it to `(x as any) - 0`,
//! and the checker then wraps the `any` side in `numberCoerceStrict`, the strict
//! ECMAScript ToNumber (a TypeError for a BigInt or a Symbol, `valueOf` for an
//! object). So every fixture here is really a test of that native and of the one
//! shape Tier 1 lowers it on.
//!
//! Tier 1 lowers the call as the identity **only** when the operand is a carrier
//! the region itself produced by `box.any` from a slot of kind exactly
//! `Num(F64)` — see `zun_codegen::translate::any::emit_number_coerce_strict`.
//!
//! For every other shape the answer is still Tier 0's, and that is the
//! soundness argument. **How it is reached changed on 2026-12-20**, and the
//! fixtures below record both halves:
//!
//! - In a whole-method translation there is nowhere to deopt to, so the shape
//!   has no lowering and the method stays interpreted. That is still a refusal.
//! - In a **loop region** there is an OSR exit, so the lowering guards on
//!   `AnyTag::Float` and leaves for Tier 0 on any other tag. The loop therefore
//!   enters native code, the guard fires, and the ping-pong policy
//!   (`DEOPT_DEMOTION_MIN_DEOPTS`) demotes it after a bounded number of wasted
//!   round trips. The answer is unchanged; what used to be asserted as
//!   `osr_transfers == 0` is now asserted as "the guard fired and the waste was
//!   bounded".
//!
//! The guard is what let the `obj_literal` row of `bench/dotnet` reach native
//! code at all: a dynamic property read produces a carrier whose tag no region
//! can know statically, and refusing it kept a whole loop on Tier 0.
//!
//! Each fixture puts the `+` inside a loop whose bound is a **typed** `number`,
//! so the back-edge is reached and OSR engages even when the coerced value is the
//! odd one; a loop bounded by the odd value would exit first and prove nothing.
//!
//! The last two fixtures attack the restriction directly. An `f64`-typed slot can
//! hold a non-number in **Tier 0** — one `as any` at a call site reaches a
//! `number` parameter with an object — and `+x` must still call its `valueOf` and
//! still throw for a BigInt or a Symbol. Tier 1 never sees that state
//! (`jit_hook::packs_into` refuses to enter compiled code when a referenced
//! slot's representation disagrees with its kind), which is exactly why the
//! elision is sound; these pin both halves of that sentence.
//!
//! Every expected value was checked against node on the same program.

use zun_interp::{run_with, CaptureOutput};

/// Sources starting with this marker go through the OXC front end (standard TS
/// with the std prelude, so `Symbol` and `BigInt` exist); the rest through the
/// subset parser.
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

/// The coercion is elided: the loop runs native and never deopts.
fn fast_path(name: &str, src: &str, want: &[&str]) {
    let (lines, transfers, deopts) = run_both(name, src);
    assert_eq!(lines, want, "{name}: unexpected output");
    assert!(transfers > 0, "{name}: the loop never reached native code");
    assert_eq!(deopts, 0, "{name}: the elided coercion must not deopt");
}

/// The tag guard has no fast path for this operand, so the loop enters native
/// code, the guard fires, and the ping-pong policy demotes it. The answer is
/// Tier 0's — `run_both` has already asserted that — and what this pins is that
/// the waste is bounded rather than a per-iteration round trip.
fn guarded_then_demoted(name: &str, src: &str, want: &[&str]) {
    let (lines, transfers, deopts) = run_both(name, src);
    assert_eq!(lines, want, "{name}: unexpected output");
    assert!(deopts > 0, "{name}: the tag guard was expected to fire");
    // The policy demotes at `DEOPT_DEMOTION_MIN_DEOPTS` deopts when they are at
    // least half the transfers, which is this shape exactly: every entry
    // deopts. Twice the minimum is slack for the ratio test, not a target.
    let bound = 2 * zun_vm::DEOPT_DEMOTION_MIN_DEOPTS;
    assert!(
        transfers <= bound,
        "{name}: {transfers} transfers is past the {bound} the ping-pong policy should allow, \
         so the loop is re-entering instead of being demoted"
    );
}

// `refused` is gone with its last caller. Every operand shape in this file now
// reaches native code and leaves through the tag guard: the string cases were
// the last two, and they were refused only because `packs_into` would not put a
// string in an `any` slot. That restriction went when the string handle table
// became collected; see `jit_hook::packs_into`. What a shape *answers* is still
// asserted on every fixture, by `run_both`, which is the part that was ever
// load-bearing.

// ---------------------------------------------------------------------------
// Elided: the operand is a `box.any` of an exact `f64`.
// ---------------------------------------------------------------------------

/// `+7.5`: the operand is a `const.f64`, which `produces_f64` admits.
const NUMBER_LITERAL: &str = "function main() { let n = 40; let a = 0.0; let i = 0; \
     while (i < n) { a = a + (+7.5); i = i + 1; } print(a); }";

/// `+x` on a `number` local.
const F64_LOCAL: &str = "function main() { let x = 7.5; let n = 40; let a = 0.0; let i = 0; \
     while (i < n) { a = a + (+x); i = i + 1; } print(a); }";

/// The benchmark's own shape: the loop counter coerced and the sum truncated.
/// 0 + 1 + … + 39 = 780.
const LOOP_COUNTER: &str = "function main() { let n = 40; let a = 0; let i = 0; \
     while (i < n) { a = (a + (+i)) | 0; i = i + 1; } print(a); }";

// ---------------------------------------------------------------------------
// Refused: the operand is not a `box.any` of an exact `f64`, either because
// ToNumber of it is a parse, a `valueOf` call or a throw -- none of which is the
// identity -- or because its slot is an integer width the elision declines to
// reason about. The region stays on Tier 0 and the native runs.
// ---------------------------------------------------------------------------

/// An `i64` slot. Tier 0's native hands back the integer widened to a double,
/// which is the same number — but the elision is restricted to `Num(F64)` so the
/// lowering never has to reason about a width, and this pins that restriction.
const I64_LOCAL: &str = "function main() { let k: i64 = 7; let n = 40; let a = 0.0; let i = 0; \
     while (i < n) { a = a + (+k); i = i + 1; } print(a); }";

/// `+undefined` is `NaN`, so the sum is `NaN`.
const UNDEFINED: &str = "function main() { let x: any = undefined; let n = 40; let a = 0.0; let i = 0; \
     while (i < n) { a = a + (+x); i = i + 1; } print(a); }";

/// `+null` is `+0`.
const NULL: &str = "function main() { let x: any = 1.0; x = null; let n = 40; let a = 0.0; let i = 0; \
     while (i < n) { a = a + (+x); i = i + 1; } print(a); }";

/// `+true` is 1 and `+false` is 0.
const TRUE: &str = "function main() { let x: any = true; let n = 40; let a = 0.0; let i = 0; \
     while (i < n) { a = a + (+x); i = i + 1; } print(a); }";

const FALSE: &str = "function main() { let x: any = false; let n = 40; let a = 0.0; let i = 0; \
     while (i < n) { a = a + (+x); i = i + 1; } print(a); }";

/// A numeric string, with the surrounding whitespace ECMAScript ToNumber trims:
/// 40 x 12.5 = 500.
const NUMERIC_STRING: &str =
    "function main() { let x: any = \"  12.5  \"; let n = 40; let a = 0.0; let i = 0; \
     while (i < n) { a = a + (+x); i = i + 1; } print(a); }";

/// A non-numeric string is `NaN` (not 0, and not a throw).
const NON_NUMERIC_STRING: &str =
    "function main() { let x: any = \"abc\"; let n = 40; let a = 0.0; let i = 0; \
     while (i < n) { a = a + (+x); i = i + 1; } print(a); }";

/// An object with a counting `valueOf`: 20 iterations, so `valueOf` must run
/// exactly 20 times -- once per evaluation of `+x`, neither skipped nor doubled.
/// 20 x 7 = 140.
const COUNTING_VALUEOF: &str = "//oxc\nclass V { c: number = 0; valueOf(): number { this.c = this.c + 1; return 7.0; } }\n\
     function main() { const v = new V(); let x: any = v; let n = 20; let a = 0.0; let i = 0; \
     while (i < n) { a = a + (+x); i = i + 1; } print(a); print(v.c); }";

/// `+Symbol()` is a TypeError. The loop region admits no exception handler, so
/// the `try` is in the caller and the flip happens once the loop is already warm
/// -- a throw on the first iteration would never reach a back-edge. `1` is
/// printed only for a `TypeError`, so a `RangeError` or a bare host error fails.
const SYMBOL: &str = "//oxc\nfunction inner(): number { let x: any = 1.0; let n = 400; let a = 0.0; let i = 0; \
     while (i < n) { if (i === 100) { x = Symbol(\"s\"); } a = a + (+x); i = i + 1; } return a; } \
     function main() { try { print(inner()); } \
     catch (e) { if ((e as any) instanceof TypeError) { print(1); } else { print(0); } } }";

/// `+10n` is a TypeError too.
const BIGINT: &str = "//oxc\nfunction inner(): number { let x: any = 1.0; let n = 400; let a = 0.0; let i = 0; \
     while (i < n) { if (i === 100) { x = BigInt(10); } a = a + (+x); i = i + 1; } return a; } \
     function main() { try { print(inner()); } \
     catch (e) { if ((e as any) instanceof TypeError) { print(1); } else { print(0); } } }";

// ---------------------------------------------------------------------------
// The falsified slot: a `number` parameter reached through an `any` call.
// ---------------------------------------------------------------------------

/// `plus` holds the `+x` loop itself, and ten ordinary **typed** calls make that
/// loop hot, so the elided region exists and has run before the odd value
/// arrives. The warm-up call has to be the typed one: a dynamic call hands a
/// `number` parameter a `Value::Any`, which `packs_into` refuses on its own, so
/// a dynamically-called `plus` would never enter Tier 1 and the fixture would
/// prove nothing.
///
/// `plus` is then called, through an `any`, with an object whose `valueOf`
/// returns 42: the compiled entry must decline (`packs_into` sees an object in a
/// `Num(F64)` slot) and Tier 0 must run `valueOf` once per iteration -- 40 x 42 =
/// 1680, with a count of 40.
///
/// This is the fixture that fails if the coercion is elided anywhere the operand
/// is not provably a float: a sema-level peel of the box, or an elision without
/// the representation guard, answers `NaN` with a count of 0, because the typed
/// `sub.f64` arm turns every object into `NaN` and calls no `valueOf`. Node, and
/// Tier 0, answer 1680/40.
const FALSIFIED_VALUEOF: &str = "//oxc\nclass V { c: number = 0; valueOf(): number { this.c = this.c + 1; return 42.0; } }\n\
     function plus(x: number): number { let a = 0.0; let n = 40; let i = 0; \
     while (i < n) { a = a + (+x); i = i + 1; } return a; }\n\
     function main() { let total = 0.0; let k = 0; \
     while (k < 10) { total = total + plus(1.0); k = k + 1; } \
     const f: any = plus; const v = new V(); const odd: number = f(v); \
     print(total); print(odd); print(v.c); }";

/// The same warmed-up `plus`, then a BigInt and a Symbol through the `any` call:
/// both must throw a TypeError, not answer `NaN`.
const FALSIFIED_THROWS: &str = "//oxc\nfunction plus(x: number): number { let a = 0.0; let n = 40; let i = 0; \
     while (i < n) { a = a + (+x); i = i + 1; } return a; }\n\
     function main() { let total = 0.0; let k = 0; \
     while (k < 10) { total = total + plus(1.0); k = k + 1; } \
     const f: any = plus; let caught = 0; \
     try { total = total + f(BigInt(10)); } catch (e) { caught = caught + 1; } \
     try { total = total + f(Symbol(\"s\")); } catch (e) { caught = caught + 1; } \
     print(total); print(caught); }";

// ---------------------------------------------------------------------------

#[test]
fn a_number_literal_coerces_natively() {
    fast_path("number literal", NUMBER_LITERAL, &["300"]);
}

#[test]
fn an_f64_local_coerces_natively() {
    fast_path("f64 local", F64_LOCAL, &["300"]);
}

#[test]
fn the_loop_counter_shape_coerces_natively() {
    fast_path("loop counter", LOOP_COUNTER, &["780"]);
}

#[test]
fn an_integer_slot_is_refused_rather_than_widened() {
    guarded_then_demoted("i64 local", I64_LOCAL, &["280"]);
}

#[test]
fn undefined_is_nan_in_both_tiers() {
    guarded_then_demoted("undefined", UNDEFINED, &["NaN"]);
}

#[test]
fn null_is_zero_in_both_tiers() {
    guarded_then_demoted("null", NULL, &["0"]);
}

#[test]
fn booleans_coerce_to_one_and_zero_in_both_tiers() {
    guarded_then_demoted("true", TRUE, &["40"]);
    guarded_then_demoted("false", FALSE, &["0"]);
}

#[test]
fn a_numeric_string_parses_in_both_tiers() {
    guarded_then_demoted("numeric string", NUMERIC_STRING, &["500"]);
}

#[test]
fn a_non_numeric_string_is_nan_in_both_tiers() {
    guarded_then_demoted("non-numeric string", NON_NUMERIC_STRING, &["NaN"]);
}

#[test]
fn an_object_value_of_runs_exactly_once_per_evaluation_in_both_tiers() {
    let (lines, _, _) = run_both("counting valueOf", COUNTING_VALUEOF);
    assert_eq!(
        lines,
        ["140", "20"],
        "counting valueOf: the sum or the call count is wrong"
    );
}

#[test]
fn a_symbol_throws_a_type_error_in_both_tiers() {
    let (lines, _, _) = run_both("symbol", SYMBOL);
    assert_eq!(lines, ["1"], "symbol: expected a TypeError");
}

#[test]
fn a_bigint_throws_a_type_error_in_both_tiers() {
    let (lines, _, _) = run_both("bigint", BIGINT);
    assert_eq!(lines, ["1"], "bigint: expected a TypeError");
}

#[test]
fn a_falsified_f64_parameter_still_calls_value_of() {
    let (lines, transfers, _) = run_both("falsified valueOf", FALSIFIED_VALUEOF);
    assert!(
        transfers > 0,
        "falsified valueOf: the `+x` loop inside `plus` never reached native code, \
         so the fixture never put the elision in force"
    );
    assert_eq!(
        lines,
        ["400", "1680", "40"],
        "falsified valueOf: `+x` on a `number` slot holding an object must run its \
         `valueOf` once per evaluation, as node does"
    );
}

#[test]
fn a_falsified_f64_parameter_still_throws_for_a_bigint_and_a_symbol() {
    let (lines, transfers, _) = run_both("falsified throws", FALSIFIED_THROWS);
    assert!(
        transfers > 0,
        "falsified throws: the `+x` loop inside `plus` never reached native code"
    );
    assert_eq!(
        lines,
        ["400", "2"],
        "falsified throws: both a BigInt and a Symbol must raise a TypeError"
    );
}
