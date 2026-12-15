//! Tier 0 / Tier 1 equivalence for the widened HIR inliner.
//!
//! `zun_sema::inline` now accepts a non-trivial argument (a call, arithmetic, a
//! property read) when the inlined program evaluates it exactly once and in the
//! same order as the call did, and it re-runs over callees that became call-free.
//! Each hazard is a program whose answer changes if the inliner gets it wrong:
//! a side-effecting argument used zero, one and two times, a throwing argument,
//! a conditionally read parameter, recursion and a getter.
//!
//! Every program is run four ways -- widened and original (`ZUN_NO_EXTRA_INLINE`),
//! each in Tier 0 and on the OSR host -- and all four must print the node answer
//! written next to the program. A case that is expected to inline must change the
//! module; a case the inliner must refuse must leave it byte-identical, so a
//! silently disabled pass or an over-eager one cannot pass for an agreement.

use std::sync::Mutex;

use zun_interp::{run_with, CaptureOutput};

/// The kill switch is process-global, so the cases run under one lock.
static ENV_LOCK: Mutex<()> = Mutex::new(());

const SWITCH: &str = "ZUN_NO_EXTRA_INLINE";

fn compile(src: &str, widened: bool) -> Vec<u8> {
    if widened {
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

fn agrees(name: &str, src: &str, want: &[&str], inlines: bool) {
    agrees_with(name, src, want, inlines, true);
}

/// `inlines`: the widened pass must change the module; otherwise it must not.
/// `native`: the loop must also reach native code (a `try` region does not).
fn agrees_with(name: &str, src: &str, want: &[&str], inlines: bool, native: bool) {
    let _env = ENV_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let widened = compile(src, true);
    let original = compile(src, false);
    assert_eq!(
        widened != original,
        inlines,
        "{name}: the widened inliner {} the IL",
        if inlines { "did not change" } else { "changed" },
    );
    let tier0_widened = run_plain(&widened);
    let tier0_original = run_plain(&original);
    let (hooked_widened, transfers, deopts) = run_hooked(&widened);
    let (hooked_original, _, _) = run_hooked(&original);
    assert_eq!(tier0_original.0, want, "{name}: the original program is not the node answer ({:?})", tier0_original.1);
    assert_eq!(tier0_widened, tier0_original, "{name}: widened Tier 0 differs from original");
    assert_eq!(hooked_widened, tier0_widened, "{name}: widened Tier 1 differs from Tier 0");
    assert_eq!(hooked_original, tier0_original, "{name}: original Tier 1 differs from Tier 0");
    if native {
        assert!(transfers > 0, "{name}: the loop never reached native code");
        assert_eq!(deopts, 0, "{name}: the loop must not deopt");
    }
}

/// Shared prelude: a counter whose reads reveal evaluation order and count.
const TICK: &str = "class C { n: number = 0; } \
                    function tick(c: C): number { c.n = c.n + 1; return c.n; } \
                    function boom(c: C): number { throw 1; } ";

fn program(callee: &str, setup: &str, body: &str) -> String {
    format!(
        "{TICK}{callee} function main(): void {{ let c = new C(); {setup} let i = 0; let acc = 0; \
         while (i < 40) {{ {body} i = i + 1; }} print(acc); print(c.n); }}"
    )
}

/// Two side-effecting arguments, read in order: inlined, order kept (`k - (k + 1)`).
#[test]
fn effectful_arguments_read_in_order_inline() {
    agrees(
        "in_order",
        &program("function sub(a: number, b: number): number { return a - b; }", "", "acc = acc + sub(tick(c), tick(c));"),
        &["-40", "80"],
        true,
    );
}

/// The body reads its parameters in reverse: swapping would flip the sign.
#[test]
fn effectful_arguments_read_out_of_order_are_refused() {
    agrees(
        "reversed",
        &program("function rsub(a: number, b: number): number { return b - a; }", "", "acc = acc + rsub(tick(c), tick(c));"),
        &["40", "80"],
        false,
    );
}

/// An unused leading parameter keeps its effect (`n` still reaches 80).
#[test]
fn an_unused_effectful_argument_still_runs_once() {
    agrees(
        "unused_leading",
        &program("function second(a: number, b: number): number { return b * 2; }", "", "acc = acc + second(tick(c), tick(c));"),
        &["3280", "80"],
        true,
    );
}

/// A trailing unused parameter has nothing to carry its effect: refused.
#[test]
fn an_unused_trailing_effectful_argument_is_refused() {
    agrees(
        "unused_trailing",
        &program("function firstOnly(a: number, b: number): number { return a + 1; }", "", "acc = acc + firstOnly(1, tick(c));"),
        &["80", "40"],
        false,
    );
}

/// A parameter read twice must not evaluate its argument twice.
#[test]
fn an_argument_read_twice_is_evaluated_once() {
    agrees(
        "read_twice",
        &program("function sq(a: number): number { return a * a; }", "", "acc = acc + sq(tick(c));"),
        &["22140", "40"],
        false,
    );
}

/// Both branch arguments are evaluated by the call even though one is chosen.
#[test]
fn conditionally_read_arguments_are_refused() {
    agrees(
        "conditional",
        &program(
            "function pick(c: boolean, a: number, b: number): number { return c ? a : b; }",
            "", "acc = acc + pick(true, tick(c), tick(c));",
        ),
        &["1600", "80"],
        false,
    );
}

/// `a && b` evaluates `b`'s argument at the call, short circuit or not.
#[test]
fn a_short_circuited_argument_still_runs() {
    agrees(
        "short_circuit",
        &program(
            "function andd(a: boolean, b: boolean): boolean { return a && b; }",
            "", "if (andd(i < 20, tick(c) > 0)) { acc = acc + 1; }",
        ),
        &["20", "40"],
        false,
    );
}

/// A throwing first argument throws before the second is evaluated, as in node.
#[test]
fn a_throwing_argument_throws_at_the_same_point() {
    agrees_with(
        "throwing",
        &program(
            "function sub(a: number, b: number): number { return a - b; }",
            "", "try { acc = acc + sub(boom(c), tick(c)); } catch (e) { acc = acc - 1; }",
        ),
        &["-40", "0"],
        true,
        false,
    );
}

/// Pure arithmetic arguments inline too, and so does the nested call chain.
#[test]
fn nested_tiny_calls_inline_over_arithmetic_arguments() {
    agrees(
        "nested",
        &program(
            "function sq(a: number): number { return a * a; } \
             function norm(a: number, b: number): number { return sq(a) + sq(b); } \
             function sub(a: number, b: number): number { return a - b; }",
            "", "let x = 2; let y = 3; acc = acc + norm(x, y) + sub(x * y, x + y);",
        ),
        &["560", "0"],
        true,
    );
}

/// Recursion, direct and mutual, is never inlined and still terminates.
#[test]
fn recursion_is_left_alone() {
    agrees(
        "recursion",
        &program(
            "function ev(k: number): boolean { return k === 0 ? true : od(k - 1); } \
             function od(k: number): boolean { return k === 0 ? false : ev(k - 1); } \
             function fact(k: number): number { return k <= 1 ? 1 : k * fact(k - 1); }",
            "", "acc = acc + fact(5) + (ev(10) ? 1 : 0);",
        ),
        &["4840", "0"],
        false,
    );
}

/// A getter is a class member: refused, not folded into a field read.
#[test]
fn a_getter_shaped_call_is_left_alone() {
    agrees(
        "getter",
        &program(
            "class P { x: number = 3; getX(): number { return this.x; } }",
            "let p = new P();",
            "acc = acc + p.getX();",
        ),
        &["120", "0"],
        false,
    );
}
