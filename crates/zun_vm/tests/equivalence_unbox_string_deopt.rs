//! `unbox.any <String>` inside a loop-region OSR translation is a tag check with a
//! deopt exit (stage D2). A matching tag stays native; any other tag hands the
//! `unbox.any` back to Tier 0, which re-executes it and so behaves exactly as the
//! interpreter does (including its failure in the consumer).
//!
//! The compiler emits `unbox.any <String>` only when it reads a captured `string`
//! out of a closure environment, so every program here reads a captured string in a
//! loop inside an immediately-invoked arrow function (a named `const f = () => ...` closure
//! binds itself and keeps a function-valued local, which stops its loop from entering
//! OSR). A `string` parameter reached through an `any`
//! value can hold a number (TypeScript does not check it), which is how the guard is
//! made to fail.

use zun_interp::{run_with, CaptureOutput};
use zun_vm::OsrLoopReport;

struct Outcome {
    lines: Vec<String>,
    error: Option<String>,
}

fn run_plain(bytes: &[u8]) -> Outcome {
    let module = zun_vm::load(bytes).unwrap();
    let mut out = CaptureOutput::default();
    let error = run_with(&module, &mut out, None).err().map(|e| e.to_string());
    Outcome { lines: out.lines, error }
}

fn run_hooked(bytes: &[u8]) -> (Outcome, Vec<OsrLoopReport>) {
    let mut out = CaptureOutput::default();
    match zun_vm::execute_with_osr_loop_report(bytes, &mut out, 2) {
        Ok((_, loops)) => (Outcome { lines: out.lines, error: None }, loops),
        Err(e) => (Outcome { lines: out.lines, error: Some(e.to_string()) }, Vec::new()),
    }
}

/// Compile `src`, run it in Tier 0 and with the OSR hook, and require the same
/// output and the same failure (the hooked error carries a `VmError` prefix).
/// Returns Tier 0's failure and the hooked run's loop reports.
fn check(src: &str) -> (Option<String>, Vec<OsrLoopReport>) {
    let bytes = zun_compiler::compile_with_oxc(src, true).expect("compiles").write();
    let plain = run_plain(&bytes);
    let (hooked, loops) = run_hooked(&bytes);
    assert_eq!(plain.lines, hooked.lines, "the hooked output differs from Tier 0's");
    match (&plain.error, &hooked.error) {
        (None, None) => {}
        (Some(p), Some(h)) => assert!(h.ends_with(p.as_str()), "{h} vs {p}"),
        other => panic!("one tier failed and the other did not: {other:?}"),
    }
    (plain.error, loops)
}

fn totals(loops: &[OsrLoopReport]) -> (u64, u64) {
    let sum = |f: fn(&OsrLoopReport) -> usize| loops.iter().map(|l| f(l) as u64).sum();
    (sum(|l| l.stats.transfers as _), sum(|l| l.stats.deopts as _))
}

/// A closure whose loop reads the captured string `s` every iteration.
const PRELUDE: &str = "function g(s: string, n: number): number {
      return (() => { let t = 0; for (let k = 0; k < n; k++) { t = t + s.length; } return t; })();
    }
    let tot = 0;
    for (let i = 0; i < 6; i++) { tot = tot + g('abcd', 4000); }
    console.log('warm', tot);";

#[test]
fn a_string_unbox_that_matches_stays_on_the_native_hot_path() {
    let (error, loops) = check(PRELUDE);
    assert_eq!(error, None);
    let (transfers, deopts) = totals(&loops);
    assert!(transfers > 0, "the loop must reach native code: {loops:?}");
    assert_eq!(deopts, 0, "a matching tag must never deopt: {loops:?}");
}

#[test]
fn a_string_unbox_that_meets_a_number_fails_exactly_like_tier0() {
    // The guard fails inside the compiled loop; Tier 0 re-executes the `unbox.any`
    // and fails in `.length` as it always did (uncatchable, no `after`).
    let src = format!(
        "{PRELUDE}
        const bad: any = 7;
        console.log('bad', g(bad, 4000));
        console.log('after');"
    );
    let (error, _) = check(&src);
    assert!(error.is_some_and(|e| e.contains("length: expected a string")));
}

#[test]
fn a_string_unbox_that_meets_a_non_string_and_does_not_fail_still_matches_tier0() {
    // A consumer that never faults: the outputs are compared line for line, and
    // the guard must have fired.
    let src = "function h(s: string, n: number): number {
          return (() => { let c = 0; for (let k = 0; k < n; k++) { if (s === 'zz') { c = c + 2; } else { c = c + 1; } } return c; })();
        }
        let t = 0;
        for (let i = 0; i < 6; i++) { t = t + h('s', 4000); }
        console.log('warm', t);
        const num: any = 3;
        console.log('num', h(num, 4000));
        const nul: any = null;
        console.log('null', h(nul, 4000));
        console.log('again', h('s', 4000));";
    let (error, loops) = check(src);
    assert_eq!(error, None);
    let (transfers, deopts) = totals(&loops);
    assert!(transfers > 0, "{loops:?}");
    assert!(deopts > 0, "the guard must have fired at least once: {loops:?}");
}
