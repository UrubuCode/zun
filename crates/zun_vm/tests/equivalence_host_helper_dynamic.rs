//! Tier 0 / Tier 1 equivalence across the **generic host-helper call path**.
//!
//! An opcode the code generator does not open-code used to be simply absent from
//! `zun_codegen::eligible`'s allowlist, and one such opcode anywhere in a method
//! pinned the whole method to Tier 0 — 21 of the 102 opcodes in the master table
//! did. `zun_il::Opcode::host_helper` adds a column saying which runtime helper
//! implements an opcode and whether calling it may collect or throw, and
//! `zun_codegen::translate::host_helper` turns that row into a lowering. This is
//! the CLR's arrangement (`inc/jithelpers.h`, 278 rows): compile every method and
//! call a helper for what you do not open-code.
//!
//! The one enabled row is `realm.global`. It allocates on first use, so the
//! call is a GC safepoint and the result is a managed reference the frame holds;
//! that is what the fixtures below are really testing. `new.dynamic` has a
//! working helper and deliberately no row: see the fixture at the bottom for the
//! measurement that decided it.
//!
//! Fixture kinds follow `equivalence_scalar_object_literals`:
//!
//! - `compiles` — the loop reaches native code (`transfers > 0`) and agrees with
//!   Tier 0. Asserting `transfers > 0` is what stops a fixture from silently
//!   measuring Tier 0 twice and calling it equivalence.
//! - `refused` — the loop stays interpreted (`transfers == 0`) and keeps its
//!   answer. Used here for the control that records what still blocks closures.
//!
//! Measured with the release CLI on the build machine: the `realm.global` loop
//! goes from `[jit] ... stays interpreted: opcode not lowered: RealmGlobal` to
//! compiled, 216-220 ms down to 191-195 ms over 200 000 iterations, and
//! `ZUN_JIT_TRACE` no longer names `MakeClosure` for any of these programs.

use zun_interp::{run_with, CaptureOutput};

/// Sources starting with this marker go through the OXC front end (standard TS
/// with the std prelude); the rest through the subset parser, whose modules are
/// small enough for the OSR hook to engage. Needed for anything that catches a
/// built-in error: without the prelude there is no `TypeError` *object* to
/// throw, so a bad member access leaves the run as a fault that no `catch`
/// claims — in **either** tier.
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

/// Strip the one-level `Run(..)` wrapper the hosted entry point adds, so a
/// program that *ends in an error* can be compared across the two runners at
/// all. Without this the two spell the identical failure differently
/// (`SourceFrame { .. }` against `Run(SourceFrame { .. })`) and every erroring
/// fixture fails on the wrapper rather than on the engine.
fn unwrap_error(text: &str) -> String {
    text.strip_prefix("Run(")
        .and_then(|rest| rest.strip_suffix(')'))
        .unwrap_or(text)
        .to_string()
}

fn run_plain(bytes: &[u8]) -> Outcome {
    let module = zun_vm::load(bytes).unwrap();
    let mut out = CaptureOutput::default();
    let result = run_with(&module, &mut out, None)
        .map(|_| ())
        .map_err(|e| unwrap_error(&format!("{e:?}")));
    (out.lines, result)
}

fn run_hooked(bytes: &[u8]) -> (Outcome, u64, u64) {
    let mut out = CaptureOutput::default();
    let (result, transfers, deopts) = match zun_vm::execute_with_osr_counts(bytes, &mut out, 2) {
        Ok((_, transfers, deopts)) => (Ok(()), transfers, deopts),
        Err(e) => (Err(unwrap_error(&format!("{e:?}"))), 0, 0),
    };
    ((out.lines, result), transfers, deopts)
}

/// Run `src` in Tier 0 and on the bridged host; the outcomes must be identical.
fn run_both(name: &str, src: &str) -> (Vec<String>, u64, u64) {
    let bytes = compile(src);
    let plain = run_plain(&bytes);
    let (hooked, transfers, deopts) = run_hooked(&bytes);
    assert_eq!(plain, hooked, "{name}: the hooked run differs from Tier 0");
    (plain.0, transfers, deopts)
}

/// The loop runs native and both tiers agree.
fn compiles(name: &str, src: &str, want: &[&str]) {
    let (lines, transfers, deopts) = run_both(name, src);
    assert_eq!(lines, want, "{name}: unexpected output");
    assert!(
        transfers > 0,
        "{name}: the loop never reached native code -- without a transfer this \
         fixture compares Tier 0 with Tier 0 and proves nothing"
    );
    assert_eq!(deopts, 0, "{name}: the loop must not deopt");
}

/// The loop stays on Tier 0 and the answer is unchanged.
fn refused(name: &str, src: &str, want: &[&str]) {
    let (lines, transfers, _) = run_both(name, src);
    assert_eq!(lines, want, "{name}: unexpected output");
    assert_eq!(
        transfers, 0,
        "{name}: the loop was expected to stay interpreted -- the refusal is \
         the soundness argument, not a missed optimisation"
    );
}

/// Both runs agree and the answer is the one measured; no claim about tiers.
/// Used where the prelude is needed (see [`OXC`]), which this harness cannot
/// observe transfers through.
fn agrees(name: &str, src: &str, want: &[&str]) {
    let (lines, _, _) = run_both(name, src);
    assert_eq!(lines, want, "{name}: unexpected output");
}

/// A loop inside a function, so the OSR hook can enter it: the module top level
/// runs interpreted, so a hot loop there measures Tier 0 whatever it lowers to
/// (`bench/README.md`).
fn hot_loop(body: &str) -> String {
    format!(
        "function main() {{\n\
           let a = 0;\n\
           let i = 0;\n\
           let n = 3000;\n\
           while (i < n) {{ {body} i = i + 1; }}\n\
           print(a);\n\
         }}"
    )
}

// ---------------------------------------------------------------------------
// `realm.global` — the one enabled row.
// ---------------------------------------------------------------------------

/// `globalThis` read in a loop: the loop reaches native code, where before it
/// reported `[jit] ... stays interpreted: opcode not lowered: RealmGlobal`.
///
/// Measured on the release build, 200 000 iterations: 216-220 ms refused
/// against 191-195 ms compiled.
///
/// This fixture also exists because `realm.global` caught a real bug. The first
/// version of the table made the call site's arguments conditional on `may_gc`:
/// with the row declared `may_gc: false` and its thunk still taking
/// `(caller_sp, caller_fp)`, the call passed no arguments, the thunk published a
/// frame at two garbage registers, and `zun run` **segfaulted**. The helper ABI
/// is now one fixed shape for every row.
#[test]
fn the_realm_global_in_a_hot_loop_compiles() {
    compiles(
        "realm.global in a loop",
        &hot_loop("const g = globalThis; g.counter = i; a = a + g.counter;"),
        &["4498500"],
    );
}

// ---------------------------------------------------------------------------
// GC: the helper result is a managed reference the frame holds.
// ---------------------------------------------------------------------------

/// The stack-map test. The helper's result is held in a local across a typed
/// allocation (`new P()`, which goes through `zun_rt_alloc` and so runs the
/// collection cadence) and is then used again. If the result were not declared
/// `declare_value_needs_stack_map`, a compacting collection would move the
/// object and the frame would keep reading the address it had before the move.
///
/// 30 000 typed allocations interleaved with the reads: well past the nursery
/// budget, so real collections happen inside the loop. Run the file with
/// `ZUN_GC_STRESS=1` (read once at start-up) to collect at *every* allocation
/// and `ZUN_GC_VERIFY=1` to check the heap after each one; both were run against
/// the release CLI on this program and on the whole file.
///
/// `agrees`, not `compiles`, and the reason is the harness rather than the
/// engine: **a program that declares a class reports zero OSR transfers here**,
/// whatever its loop lowers to. Measured both ways — the release CLI compiles
/// this method (`ZUN_JIT_TRACE` prints no decline for it, and the answer is
/// 449985000), yet `execute_with_osr_counts` returns `transfers == 0`, in the
/// `build(30000)` form and in this `main` form alike. Asserting `compiles` would
/// therefore fail on a program that does compile. The tier claim for the helper
/// is carried by [`the_realm_global_in_a_hot_loop_compiles`], which holds the
/// same helper result across the same two bridged calls per iteration — each of
/// them a safepoint — with `transfers > 0`.
#[test]
fn a_helper_result_survives_a_moving_collection() {
    let src = "class P { v: number = 0; }\n\
        function main() {\n\
          let a = 0;\n\
          let i = 0;\n\
          let n = 30000;\n\
          while (i < n) {\n\
            const g = globalThis;\n\
            const q = new P();\n\
            q.v = i;\n\
            g.tag = i;\n\
            a = a + g.tag;\n\
            i = i + 1;\n\
          }\n\
          print(a);\n\
        }";
    // Sum of 0..29999.
    agrees("helper result across a collection", src, &["449985000"]);
}

// ---------------------------------------------------------------------------
// Exceptions: a throw crossing the new boundary.
// ---------------------------------------------------------------------------

/// A throw raised while the frame holds the helper's result, caught by a handler
/// in the same frame; the result is read again *after* the catch, so a throw that
/// lost the frame's references would show. `run_both` requires the hosted run and
/// Tier 0 to print the same thing, which is the cross-tier claim.
///
/// Neither enabled helper can itself throw (`may_throw: false` on its row), so
/// what this pins is the other half: that a throw from code *around* the helper
/// call unwinds a frame holding its result correctly.
///
/// On the prelude path, and it has to be: catching a built-in error needs a
/// `TypeError` *object* to exist, and without the prelude a bad member access
/// leaves the run as a fault no `catch` claims — in **either** tier (measured:
/// the subset version of this program ends with the same uncaught
/// `TypeError: Cannot read properties of undefined` on both). The cost is that,
/// as `equivalence_scalar_object_literals` records, an OXC-compiled program
/// reports zero OSR transfers on this harness even for a plain numeric loop, so
/// this fixture asserts agreement only and makes no tier claim; the tier claim
/// for the helper lives in the two `compiles` fixtures above.
#[test]
fn a_throw_while_a_helper_result_is_live_is_caught_the_same_in_both_tiers() {
    let src = "//oxc\n\
        function main() {\n\
          let caught = 0;\n\
          let seen = 0;\n\
          let i = 0;\n\
          while (i < 3000) {\n\
            const g = globalThis;\n\
            g.x = i;\n\
            try {\n\
              const bad = g.missing.deeper;\n\
              caught = caught + 0;\n\
            } catch (e) {\n\
              caught = caught + 1;\n\
            }\n\
            seen = seen + g.x;\n\
            i = i + 1;\n\
          }\n\
          console.log(caught);\n\
          console.log(seen);\n\
        }\n\
        main();";
    // Every iteration throws (a property of `undefined`), and `g.x` is still
    // readable afterwards: 3000 catches, sum of 0..2999 read back.
    agrees("throw with a helper result live", src, &["3000", "4498500"]);
}

// ---------------------------------------------------------------------------
// `new.dynamic` — a working helper, deliberately not given a row.
// ---------------------------------------------------------------------------

/// `new.dynamic` has a helper (`zun_jit_new_dynamic`) and no table row, because
/// enabling it was measured to make this very loop **2.65x slower**: release
/// build, 2 000 000 iterations, 2612-2635 ms refused against 6887-7029 ms
/// compiled, stable over three runs each. Compiling the loop routes its
/// `stdyn`/`lddyn` through the `zun_jit_dyn_access` bridge in place of Tier 0's
/// inline `try_store_dynamic_fast` / `try_load_dynamic_fast`, which answer an own
/// data property without publishing an activation. Not the safepoint: removing
/// the helper's frame publication changed nothing (6775-6932 ms).
///
/// So this stays `refused`, and the fixture is the record of why. Re-enabling it
/// is one commented row in `zun_il::Opcode::host_helper`; this test is what
/// should be re-measured, not re-read, before that happens.
#[test]
fn a_dynamic_object_in_a_hot_loop_is_refused_on_purpose() {
    refused(
        "new.dynamic in a loop",
        &hot_loop("const o = {}; o.x = i; a = a + o.x;"),
        &["4498500"],
    );
}

/// An object *literal* would need `InitDynamic` as well: `{ x: 1 }` lowers to
/// `new.dynamic` + `stdyn.init`, and `InitDynamic` has neither an inline
/// lowering nor a helper. Pinned so the two reasons are not confused, and
/// because the control in `equivalence_scalar_object_literals` depends on this
/// staying refused.
#[test]
fn an_inline_initialised_literal_is_refused_for_init_dynamic_as_well() {
    refused(
        "aliased inline literal",
        &hot_loop("const o = { x: 1 }; const p = o; a = a + p.x;"),
        &["3000"],
    );
}

// ---------------------------------------------------------------------------
// The control: what a closure is *still* blocked on.
// ---------------------------------------------------------------------------

/// `mkclosure` now has a lowering (`translate/closures.rs`), so it no longer
/// appears in this program's `ZUN_JIT_TRACE`. The loop nonetheless stays
/// interpreted, for a reason that is **not** in the JIT at all:
///
/// ```text
/// [jit] loop run@0x002c stays interpreted: dynamic indirect call or call
///       returning a function: CallIndirect at 0x0042
/// ```
///
/// `zun_sema::closures` types *every* closure expression as
/// `Ty::Function(hir::DYNAMIC_FUNCTION)` — unconditionally, even for an arrow
/// that never leaves its enclosing function — so `zun_ilgen` emits
/// `call.indirect MethodDef[0]`, a rid-0 dynamic indirect call, which eligibility
/// refuses because a one-word carrier cannot pin the monomorphic rid the bridge
/// dispatches on. Measured: the loop takes 2457 ms before this change and
/// 2456 ms after it — a no-op, as the trace says. Giving a non-escaping closure
/// a concrete `Ty::Function(index)` is a sema change and the next step for this
/// workload; see `docs/refactor-findings.md`.
///
/// This fixture is here so that the day sema stops erasing, it fails and is
/// turned into a `compiles`.
///
/// **Still `refused`, deliberately, and this is not a regression.** The stage
/// that made the concrete shape *legal* landed first and on purpose: a
/// concrete-token `call.indirect` at a closure method is now a shape the IL
/// defines (`MethodBody::closure_env`, the arity table in
/// `zun_module::stack_effect`), Tier 0 executes it instead of faulting with
/// `BadToken`, and the bridge asserts the same monomorphism Tier 0 does. What
/// is still missing is the one thing this fixture observes: sema does not yet
/// *emit* a concrete type for a non-escaping closure, so the token here is
/// still rid 0 and eligibility still refuses it. Promoting this to `compiles`
/// is the escape-analysis stage, which was split off so that a wrong shape
/// would be found before an escape analysis sat on top of it.
///
/// **And the dynamic indirect call is not the only reason, which this comment
/// used to imply.** The trace above is the *loop region*'s decline; the same run
/// also prints `method run stays interpreted (2 calls): opcode NewDynamic`,
/// because the closure environment is built as a `DynamicObject` (`new.dynamic`
/// plus `box.any` + `stdyn <name>` per capture). So a concrete type alone does
/// not make this loop compile: it clears the line quoted above and leaves the
/// method declining on its environment. Measured, 2M iterations, release:
/// captured arrow 1755 ms, the same loop with a top-level function value
/// 492 ms, hand-inlined floor 93 ms — so the prize for the concrete type is
/// ~3.6x at most, and only once the environment is typed. The stage order is
/// recorded in `docs/refactor-findings.md`; promoting this fixture to
/// `compiles` needs both.
#[test]
fn a_captured_arrow_is_still_refused_for_its_dynamic_indirect_call() {
    let src = "function run(n: number, rounds: number): number {\n\
          const add = (v: number): number => v + n;\n\
          let s = 0;\n\
          for (let i = 0; i < rounds; i++) { s = s + add(i); }\n\
          return s;\n\
        }\n\
        print(run(3, 3000));";
    // 3 * 3000 + sum of 0..2999.
    refused("captured arrow", src, &["4507500"]);
}
