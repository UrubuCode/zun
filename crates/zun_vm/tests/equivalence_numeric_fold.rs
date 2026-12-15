//! Tier 0 / Tier 1 equivalence for `any` arithmetic folded to `f64` arithmetic.
//!
//! `zun_sema::numeric_fold` rewrites `addAny(box x, box y)` (and the coercion,
//! comparison and loose-equality forms over two boxed `number`s) to the plain
//! `f64` operation, so the IL changes: the loop that used to bridge a builtin per
//! iteration is now straight-line `f64` code. Both tiers must answer exactly what
//! the unfolded program answered.
//!
//! Every program is therefore run four ways -- folded and unfolded (the
//! `ZUN_NO_NUMERIC_FOLD` switch), each in Tier 0 and on the OSR host -- and all
//! four must print the same lines, which must also be the node answer written
//! next to each fixture. The folded loop must reach native code with no deopt,
//! and the two modules must differ, so a fold that silently stopped happening
//! cannot pass for an agreement.

use std::sync::Mutex;

use zun_interp::{run_with, CaptureOutput};

/// The kill switch is process-global, so the cases run under one lock.
static ENV_LOCK: Mutex<()> = Mutex::new(());

const SWITCH: &str = "ZUN_NO_NUMERIC_FOLD";

fn compile(src: &str, folded: bool) -> Vec<u8> {
    if folded {
        std::env::remove_var(SWITCH);
    } else {
        std::env::set_var(SWITCH, "1");
    }
    let mut diags = Vec::new();
    let ast = zun_syntax::oxc::parse_subset(src, true)
        .unwrap_or_else(|errors| panic!("parse errors: {errors:?}"));
    let hir = zun_sema::check(src, &ast, &mut diags);
    std::env::remove_var(SWITCH);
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

/// Run `src` folded and unfolded, in both tiers, and check the answer.
fn agrees(name: &str, src: &str, want: &[&str]) {
    let _env = ENV_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let folded = compile(src, true);
    let unfolded = compile(src, false);
    assert_ne!(folded, unfolded, "{name}: the fold did not change the IL");
    let tier0_folded = run_plain(&folded);
    let tier0_unfolded = run_plain(&unfolded);
    let (hooked_folded, transfers, deopts) = run_hooked(&folded);
    let (hooked_unfolded, _, _) = run_hooked(&unfolded);
    assert_eq!(tier0_unfolded.0, want, "{name}: the unfolded program is not the node answer");
    assert_eq!(tier0_folded, tier0_unfolded, "{name}: folded Tier 0 differs from unfolded");
    assert_eq!(hooked_folded, tier0_folded, "{name}: folded Tier 1 differs from Tier 0");
    assert_eq!(hooked_unfolded, tier0_unfolded, "{name}: unfolded Tier 1 differs from Tier 0");
    assert!(transfers > 0, "{name}: the folded loop never reached native code");
    assert_eq!(deopts, 0, "{name}: the folded loop must not deopt");
}

// Each program runs its operation in a loop with a typed `number` bound, so the
// back-edge is reached and OSR is entered.

/// Rounding: ten additions of `0.1` accumulate the node error (`0.9999999999999999`).
#[test]
fn a_repeated_sum_rounds_exactly_like_node() {
    agrees(
        "repeated_add",
        "function main() { let s = 0; let a = 0.1; let i = 0; let n = 10; \
         while (i < n) { s = ((s as any) + (a as any)) as number; i = i + 1; } \
         print(s); }",
        &["0.9999999999999999"],
    );
}

/// `0.1 + 0.2` stays a double, and an integer-valued sum stays a double.
#[test]
fn point_one_plus_point_two_is_not_integer_arithmetic() {
    agrees(
        "point_one",
        "function main() { let a = 0.1; let b = 0.2; let r = 0; let k = 0; let i = 0; let n = 40; \
         while (i < n) { r = ((a as any) + (b as any)) as number; k = ((i as any) + (1 as any)) as number; i = i + 1; } \
         print(r); print(k); }",
        &["0.30000000000000004", "40"],
    );
}

/// `-0` is kept: `-0 + -0` is `-0` (`1 / r` is `-Infinity`), `0 + -0` is `0`.
#[test]
fn signed_zero_survives_the_fold() {
    agrees(
        "signed_zero",
        "function main() { let z = 0; let nz = -z; let r = 1; let q = 1; let i = 0; let n = 40; \
         while (i < n) { r = ((nz as any) + (nz as any)) as number; q = ((z as any) + (nz as any)) as number; i = i + 1; } \
         print(1 / r); print(1 / q); }",
        &["-Infinity", "Infinity"],
    );
}

/// `NaN` propagates, and every comparison against it is false except `!=`.
#[test]
fn nan_compares_and_propagates_like_node() {
    agrees(
        "nan",
        "function main() { let z = 0; let nan = z / z; let one = 1; let c = 0; let s = 0; let i = 0; let n = 40; \
         while (i < n) { \
           if ((nan as any) < (one as any)) { c = c + 1; } \
           if ((nan as any) <= (one as any)) { c = c + 1; } \
           if ((one as any) > (nan as any)) { c = c + 1; } \
           if ((nan as any) === (nan as any)) { c = c + 1; } \
           if ((nan as any) == (nan as any)) { c = c + 1; } \
           s = ((nan as any) + (one as any)) as number; \
           i = i + 1; } \
         print(c); print(s); }",
        &["0", "NaN"],
    );
}

/// Overflow to `Infinity`, and `Infinity - Infinity`.
#[test]
fn overflow_and_infinity_match_node() {
    agrees(
        "infinity",
        "function main() { let m = 1.7976931348623157e308; let z = 0; let inf = 1 / z; let r = 0; let d = 0; let i = 0; let n = 40; \
         while (i < n) { r = ((m as any) + (m as any)) as number; d = ((inf as any) - (inf as any)) as number; i = i + 1; } \
         print(r); print(d); }",
        &["Infinity", "NaN"],
    );
}

/// All eight comparison forms over asymmetric operands (`z` is `3.25`, `x` is
/// `7.5`): a swapped operand flips half of the counters.
#[test]
fn every_comparison_form_agrees() {
    agrees(
        "comparisons",
        "function main() { let x = 7.5; let z = 3.25; let n = 40; let i = 0; \
         let c0 = 0; let c1 = 0; let c2 = 0; let c3 = 0; let c4 = 0; let c5 = 0; let c6 = 0; let c7 = 0; \
         while (i < n) { \
           if ((z as any) < (x as any)) { c0 = c0 + 1; } if ((x as any) < (z as any)) { c1 = c1 + 1; } \
           if ((z as any) <= (x as any)) { c2 = c2 + 1; } if ((x as any) >= (z as any)) { c3 = c3 + 1; } \
           if ((z as any) === (z as any)) { c4 = c4 + 1; } if ((z as any) !== (x as any)) { c5 = c5 + 1; } \
           if ((z as any) == (x as any)) { c6 = c6 + 1; } if ((z as any) != (z as any)) { c7 = c7 + 1; } \
           i = i + 1; } \
         print(c0); print(c1); print(c2); print(c3); print(c4); print(c5); print(c6); print(c7); }",
        &["40", "0", "40", "40", "40", "40", "0", "0"],
    );
}

/// `-`, `/` and `%` through `any` coerce each operand; the fold removes the call.
#[test]
fn subtraction_division_and_remainder_agree() {
    agrees(
        "sub_div_rem",
        "function main() { let a = 7.5; let b = 2.5; let s = 0; let d = 0; let r = 0; let i = 0; let n = 40; \
         while (i < n) { s = ((a as any) - (b as any)) as number; d = ((a as any) / (b as any)) as number; \
           r = ((a as any) % (b as any)) as number; i = i + 1; } \
         print(s); print(d); print(r); }",
        &["5", "3", "0"],
    );
}
