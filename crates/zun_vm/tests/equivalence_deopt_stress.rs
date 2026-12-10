//! Deopt stress equivalence (stage D1a): a loop-region OSR function can hand the
//! frame back to Tier 0 at an arbitrary instruction boundary, together with the
//! operand stack, and Tier 0 re-executes that instruction. The only trigger in this
//! stage is the test-only `ZUN_JIT_DEOPT_STRESS=N` mode, which forces the exit at
//! the N-th instruction of every loop region. Sweeping N must never change a
//! result.
//!
//! The env var is process-global and read on every region translation, so the
//! sweeps run serialised under one lock. Cross it with the GC stress by running the
//! file with `ZUN_GC_STRESS=1` (that knob is read once at start-up, so it cannot be
//! toggled inside the process).

use std::sync::Mutex;

use zun_interp::{run_with, CaptureOutput};

static ENV_LOCK: Mutex<()> = Mutex::new(());

const STRESS: &str = "ZUN_JIT_DEOPT_STRESS";
const STRESS_ANY: &str = "ZUN_JIT_DEOPT_STRESS_ANY";

/// Sweep the forced-deopt boundary over this many instructions of a region.
const SWEEP: usize = 72;

/// Sources starting with this marker go through the OXC front end (standard TS with the
/// std prelude, so `Error` exists); the rest through the subset parser.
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

/// What a run observably did: its printed lines and how it ended (an uncaught
/// error counts, so a throw that escapes the program is compared too).
type Outcome = (Vec<String>, Result<(), String>);

fn run_plain(bytes: &[u8]) -> Outcome {
    let module = zun_vm::load(bytes).unwrap();
    let mut out = CaptureOutput::default();
    let result = run_with(&module, &mut out, None)
        .map(|_| ())
        .map_err(|e| format!("{e:?}"));
    (out.lines, result)
}

/// Outcome of a run on the real (bridged) host with a low hotness threshold, plus
/// its loop-OSR transfer and deopt counts.
fn run_hooked(bytes: &[u8]) -> (Outcome, u64, u64) {
    let mut out = CaptureOutput::default();
    let (result, transfers, deopts) = match zun_vm::execute_with_osr_counts(bytes, &mut out, 2) {
        Ok((_, transfers, deopts)) => (Ok(()), transfers, deopts),
        Err(e) => (Err(format!("{e:?}")), 0, 0),
    };
    ((out.lines, result), transfers, deopts)
}

struct Sweep {
    boundaries_with_deopt: usize,
    deopts: u64,
}

/// Run `src` plain, hooked without a deopt, then hooked with a deopt forced at each
/// boundary `0..SWEEP`; every outcome must equal the plain interpreter's.
fn sweep(name: &str, src: &str, any_slots: bool) -> Sweep {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bytes = compile(src);
    let plain = run_plain(&bytes);

    std::env::remove_var(STRESS);
    std::env::remove_var(STRESS_ANY);
    let (baseline, transfers, deopts) = run_hooked(&bytes);
    assert_eq!(plain, baseline, "{name}: the no-deopt hooked run differs");
    assert!(transfers > 0, "{name}: the loop must reach native code");
    assert_eq!(deopts, 0, "{name}: no deopt without the stress mode");

    if any_slots {
        std::env::set_var(STRESS_ANY, "1");
    }
    let mut result = Sweep {
        boundaries_with_deopt: 0,
        deopts: 0,
    };
    for at in 0..SWEEP {
        std::env::set_var(STRESS, at.to_string());
        let (outcome, _, deopts) = run_hooked(&bytes);
        std::env::remove_var(STRESS);
        assert_eq!(
            plain, outcome,
            "{name}: a deopt forced at instruction {at} of the region changed the result"
        );
        if deopts > 0 {
            result.boundaries_with_deopt += 1;
            result.deopts += deopts;
        }
    }
    std::env::remove_var(STRESS_ANY);
    assert!(
        result.deopts > 0,
        "{name}: the sweep never produced a deopt, so it proved nothing"
    );
    result
}

const P: &str = "class P { x: number = 0; y: number = 0; dist(): number { return this.x * this.x + this.y * this.y; } }\n";

fn corpus() -> Vec<(&'static str, String)> {
    vec![
        (
            "integer sum with a branch",
            "function main() { let sum = 0; let i = 0; \
               while (i < 3000) { if (i % 3 === 0) { sum = sum + i; } else { sum = sum - 1; } i = i + 1; } \
               print(sum); }"
                .to_string(),
        ),
        (
            "float arithmetic",
            "function main() { let x = 0.5; let i = 0; \
               while (i < 4000) { x = x * 1.0001 + i / 7.0 - x / 3.0; i = i + 1; } print(x); }"
                .to_string(),
        ),
        (
            "string locals",
            "function main() { \
               let s: string = \"\"; let total: number = 0; let i: number = 0; \
               while (i < 3000) { \
                 s = s + \"ab\"; \
                 if (s.length > 24) { s = s.substring(7, 15); } \
                 total = total + s.length + s.charCodeAt(0); \
                 if (s === \"abababab\") { total = total + 1; } \
                 i = i + 1; \
               } \
               print(total); print(s); }"
                .to_string(),
        ),
        (
            "object field loads and a method call",
            format!(
                "{P}function main() {{ const p = new P(); p.x = 3; p.y = 4; let acc = 0; let i = 0; \
                   while (i < 3000) {{ acc = acc + p.dist() + p.x; p.y = p.y + 1; i = i + 1; }} \
                   print(acc); print(p.y); }}"
            ),
        ),
        (
            "array length and reads",
            "function main() { let acc = 0; let i = 0; const a: number[] = [1, 2, 3, 4]; \
               while (i < 3000) { acc = acc + a.length + a[i % 4]; i = i + 1; } \
               print(acc); print(a[3]); }"
                .to_string(),
        ),
        (
            "calls with arguments on the stack",
            "function step(a: number, b: number): number { return a * 2 + b; } \
             function main() { let acc = 0; let i = 0; \
               while (i < 3000) { acc = step(acc % 1000, i) + step(i, 1); i = i + 1; } \
               print(acc); }"
                .to_string(),
        ),
        (
            // The loop runs (and deopts) first; the continuation then throws inside a
            // `try` of the same frame. A handler overlapping the region itself is
            // refused by the region rules, so the `try` follows the loop.
            "the continuation throws inside a same-frame try",
            "class E { m: number = 1; } function main() { let acc = 0; let i = 0; \
               while (i < 3000) { acc = acc + i * 2; i = i + 1; } \
               try { if (acc > 10) { throw new E(); } print(\"no\"); } catch (e) { print(\"caught\"); print(acc); } \
               print(\"done\"); }"
                .to_string(),
        ),
        (
            "any elements read through the loop",
            "function main() { const a: any[] = [\"a\", 5, true, \"lit\", 7.5]; let n = 0; let i = 0; let last: any = 0; \
               while (i < 3000) { const v: any = a[i % 5]; if (v === 5) { n = n + 1; } last = v; i = i + 1; } \
               print(n); print(String(last)); }"
                .to_string(),
        ),
    ]
}

#[test]
fn a_forced_deopt_at_any_boundary_never_changes_the_result() {
    for (name, src) in corpus() {
        let result = sweep(name, &src, false);
        eprintln!(
            "[deopt sweep] {name}: {} of {SWEEP} boundaries deopted, {} deopt runs",
            result.boundaries_with_deopt, result.deopts
        );
    }
}

/// Opt-in sites whose stack holds an `any` slot. Recorded debt: Tier 0 pushes a
/// `Value::Any` or a raw value for such an operand depending on the producing path,
/// and the host rebuilds `Value::Any` only. This run measures whether that matters.
#[test]
fn a_forced_deopt_with_any_slots_on_the_stack_is_measured() {
    for (name, src) in corpus() {
        let result = sweep(name, &src, true);
        eprintln!(
            "[deopt sweep, any slots allowed] {name}: {} of {SWEEP} boundaries deopted",
            result.boundaries_with_deopt
        );
    }
}
