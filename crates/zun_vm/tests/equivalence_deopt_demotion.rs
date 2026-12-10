//! Deopt demotion (ping-pong guard): a loop whose OSR runs keep ending in a deopt is
//! demoted to `Rejected` and stays interpreted, per loop, by ratio. Driven on the real
//! bridged host with `ZUN_JIT_DEOPT_STRESS`, which forces a deopt at a chosen
//! instruction of every loop region long enough to contain it.
//!
//! The env var is process-global, so every test runs under one lock.

use std::sync::Mutex;

use zun_interp::{run_with, CaptureOutput};
use zun_vm::{OsrLoopReport, DEOPT_DEMOTION_MIN_DEOPTS};

static ENV_LOCK: Mutex<()> = Mutex::new(());
const STRESS: &str = "ZUN_JIT_DEOPT_STRESS";

fn compile(src: &str) -> Vec<u8> {
    let mut diags = Vec::new();
    let ast = zun_syntax::oxc::parse_subset(src, true)
        .unwrap_or_else(|errors| panic!("parse errors: {errors:?}"));
    let hir = zun_sema::check(src, &ast, &mut diags);
    assert!(diags.is_empty(), "sema errors: {diags:?}");
    zun_ilgen::lower(&hir).write()
}

fn run_plain(bytes: &[u8]) -> Vec<String> {
    let module = zun_vm::load(bytes).unwrap();
    let mut out = CaptureOutput::default();
    run_with(&module, &mut out, None).expect("plain run");
    out.lines
}

fn run_hooked(bytes: &[u8]) -> (Vec<String>, Vec<OsrLoopReport>) {
    let mut out = CaptureOutput::default();
    let (_, mut loops) =
        zun_vm::execute_with_osr_loop_report(bytes, &mut out, 2).expect("hooked run");
    loops.sort_by_key(|l| (l.method_rid, l.header_pc));
    (out.lines, loops)
}

/// Tiny loop: its region is too short to contain a late stress boundary.
const SHORT: &str = "while (i < 3000) { a = a + i; i = i + 1; } print(a);";
/// Long loop: many instructions, so a mid-range stress boundary lands inside it.
const LONG: &str = "\
    while (j < 3000) { s = s + j; s = s + 1; s = s - 2; s = s + j; s = s + 3; s = s - j; \
      s = s + 5; s = s - 4; s = s + 7; s = s - 6; s = s + 9; s = s - 8; j = j + 1; } print(s);";

/// Run `src` plain and hooked with the stress boundary `at` (or none); the printed
/// output must match, and the hooked run's per-loop reports are returned.
fn check(src: &str, at: Option<usize>) -> Vec<OsrLoopReport> {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bytes = compile(src);
    let plain = run_plain(&bytes);
    match at {
        Some(n) => std::env::set_var(STRESS, n.to_string()),
        None => std::env::remove_var(STRESS),
    }
    let (lines, loops) = run_hooked(&bytes);
    std::env::remove_var(STRESS);
    assert_eq!(plain, lines, "the hooked output differs from the interpreter's");
    assert!(!plain.is_empty(), "the program must print something");
    loops
}

fn one_loop_program() -> String {
    format!("function main() {{ let s = 0; let j = 0; {LONG} }}")
}

fn two_loop_program() -> String {
    format!("function main() {{ let a = 0; let i = 0; let s = 0; let j = 0; {SHORT} {LONG} }}")
}

#[test]
fn a_loop_that_deopts_on_every_entry_is_demoted_after_k_round_trips() {
    let loops = check(&one_loop_program(), Some(0));
    assert_eq!(loops.len(), 1, "{loops:?}");
    let l = loops[0];
    assert!(l.demoted, "{l:?}");
    // Bounded extra work: exactly K wasted round trips, then it stays interpreted
    // (the loop runs 3000 iterations, so without demotion this would be ~3000).
    assert_eq!(l.stats.deopts, DEOPT_DEMOTION_MIN_DEOPTS, "{l:?}");
    assert_eq!(l.stats.transfers, DEOPT_DEMOTION_MIN_DEOPTS, "{l:?}");
}

#[test]
fn a_loop_that_does_not_deopt_is_never_demoted_and_reaches_native_code() {
    let loops = check(&one_loop_program(), None);
    assert_eq!(loops.len(), 1, "{loops:?}");
    let l = loops[0];
    assert!(!l.demoted, "{l:?}");
    assert_eq!(l.stats.deopts, 0, "{l:?}");
    assert!(l.stats.transfers > 0, "the loop must reach native code: {l:?}");
}

#[test]
fn demotion_is_per_loop_not_global() {
    // Boundary 30 lies inside the long loop's region but past the short one's.
    let loops = check(&two_loop_program(), Some(30));
    assert_eq!(loops.len(), 2, "{loops:?}");
    let (short, long) = (loops[0], loops[1]);
    assert!(short.header_pc < long.header_pc, "{loops:?}");
    assert!(long.demoted, "the deopting loop must be demoted: {long:?}");
    assert_eq!(long.stats.deopts, DEOPT_DEMOTION_MIN_DEOPTS, "{long:?}");
    assert!(!short.demoted, "the other loop must not be demoted: {short:?}");
    assert_eq!(short.stats.deopts, 0, "{short:?}");
    assert!(short.stats.transfers > 0, "the other loop must reach native code: {short:?}");
}
