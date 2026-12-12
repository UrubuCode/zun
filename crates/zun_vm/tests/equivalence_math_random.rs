//! `Math.random()` has a Tier 1 descriptor row, so a loop that draws from it is
//! compiled instead of refused.
//!
//! The native (`mathLate:randomNumber`) declares an `f64` result, but without a
//! row it reached Tier 1 only through the generic builtin bridge, whose result is
//! an `any` whatever the native declares — so `a += Math.random()` met `add.f64`
//! with an `any` operand and the whole loop region stayed interpreted.
//!
//! Nothing here can assert a value: the result is not reproducible, and that is
//! deliberate — `zun_jit_math_random` calls `zun_natives::js_random`, the same
//! per-thread generator Tier 0 uses, rather than drawing from a second one. So
//! these fixtures assert the properties that *are* invariant, and print only
//! those, which is what lets the Tier 0 and the compiled run be compared at all:
//!
//! - every draw is in `[0, 1)`, in both tiers;
//! - the mean of a few thousand draws is near 0.5, so the compiled path is not
//!   answering with a constant or with the payload of an uninitialised register;
//! - consecutive draws differ, so the generator is advancing on the native path
//!   and the two tiers are not each holding their own state;
//! - the loop actually reaches native code (`transfers > 0`), which is the whole
//!   point of the change — a fixture that stayed on Tier 0 would agree with Tier 0
//!   for the wrong reason.

use zun_interp::{run_with, CaptureOutput};

fn compile(src: &str) -> Vec<u8> {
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

/// Run `src` in Tier 0 and on the bridged host; the printed properties must be
/// identical. Returns them plus the OSR transfer and deopt counts.
fn run_both(name: &str, src: &str) -> (Vec<String>, u64, u64) {
    let bytes = compile(src);
    let plain = run_plain(&bytes);
    let (hooked, transfers, deopts) = run_hooked(&bytes);
    assert_eq!(plain, hooked, "{name}: the hooked run differs from Tier 0");
    (plain.0, transfers, deopts)
}

/// Every draw of a 4000-iteration loop, reduced to three properties:
///
/// * `out_of_range` — draws below 0 or at/above 1. Must be 0.
/// * `mean_ok` — whether the mean falls in (0.35, 0.65). For 4000 uniform draws
///   that is not a close call; a constant, a zero or a NaN fails it.
/// * `changes` — draws differing from the previous one, the first counted against
///   a `-1` sentinel. Must be 4000: the generator advances once per call on the
///   native path too, so no two consecutive draws are equal.
const DRAWS: &str = "function main() { \
     let n = 4000; let i = 0; let out_of_range = 0; let changes = 0; \
     let sum = 0.0; let previous = 0.0 - 1.0; \
     while (i < n) { \
       let r = Math.random(); \
       if (r < 0.0) { out_of_range = out_of_range + 1; } \
       if (r >= 1.0) { out_of_range = out_of_range + 1; } \
       if (r !== previous) { changes = changes + 1; } \
       previous = r; sum = sum + r; i = i + 1; } \
     print(out_of_range); print(changes); \
     let mean = sum / 4000.0; \
     if (mean > 0.35) { if (mean < 0.65) { print(1); } else { print(0); } } else { print(0); } }";

/// The bench's own shape: `a += Math.random()`, the sum truncated with `| 0`. The
/// `add.f64` consumer is what the bridged `any` result used to refuse. 4000 draws
/// of a mean near 0.5 put the truncated sum near 2000 (the standard deviation is
/// about 18, so the 1700-2300 band is never a close call), and `| 0` makes the
/// band check an integer comparison in both tiers.
const ACCUMULATE: &str = "function main() { \
     let n = 4000; let i = 0; let a = 0.0; \
     while (i < n) { a = a + Math.random(); i = i + 1; } \
     let total = a | 0; \
     if (total > 1700) { if (total < 2300) { print(1); } else { print(0); } } else { print(0); } }";

/// `Math.random()` once per iteration, compared against a typed bound: the draw
/// has to be an `f64` slot for `cmp.lt` to take its typed arm. Roughly a quarter
/// of 4000 draws fall below 0.25; the band is wide enough that a correct run
/// cannot miss it (the standard deviation is about 27).
const COMPARED: &str = "function main() { \
     let n = 4000; let i = 0; let below = 0; \
     while (i < n) { if (Math.random() < 0.25) { below = below + 1; } i = i + 1; } \
     if (below > 800) { if (below < 1200) { print(1); } else { print(0); } } else { print(0); } }";

#[test]
fn every_draw_is_in_range_and_the_generator_advances_in_both_tiers() {
    let (lines, transfers, deopts) = run_both("draws", DRAWS);
    assert_eq!(
        lines,
        ["0", "4000", "1"],
        "draws: a draw left [0, 1), the generator repeated, or the mean is off"
    );
    assert!(transfers > 0, "draws: the loop never reached native code");
    assert_eq!(deopts, 0, "draws: the compiled loop must not deopt");
}

#[test]
fn accumulating_draws_is_compiled_and_agrees_with_tier_0() {
    let (lines, transfers, deopts) = run_both("accumulate", ACCUMULATE);
    assert_eq!(lines, ["1"], "accumulate: the sum is outside the band");
    assert!(
        transfers > 0,
        "accumulate: the loop never reached native code, which is the regression \
         this test exists for"
    );
    assert_eq!(deopts, 0, "accumulate: the compiled loop must not deopt");
}

#[test]
fn a_draw_compared_against_a_typed_bound_is_compiled() {
    let (lines, transfers, deopts) = run_both("compared", COMPARED);
    assert_eq!(lines, ["1"], "compared: the tail proportion is outside the band");
    assert!(transfers > 0, "compared: the loop never reached native code");
    assert_eq!(deopts, 0, "compared: the compiled loop must not deopt");
}
