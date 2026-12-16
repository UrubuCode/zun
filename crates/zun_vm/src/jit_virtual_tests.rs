//! A compiled `callvirt` whose vtable slot holds no code. Virtual slots are assigned by
//! method name across the whole module, so an unrelated class's uncompilable `step`
//! used to make every `step` caller stay on Tier 0. Now the call site tests the slot:
//! compiled code is called as before, a null slot has the interpreter run the
//! receiver's own implementation (`zun_jit_call_virtual`).
//!
//! Each program runs on Tier 0 alone and again with the bridged JIT compiling at the
//! first call. The output must be identical, and the methods named by the test must
//! really be compiled or really not (a caller that silently stayed on Tier 0 would
//! prove nothing). They live in `zun_vm` because the bridge exists only here.

use zun_interp::value::Value;
use zun_interp::{CaptureOutput, RunError};

use crate::jit_bridge::{bridge_config, take_pending_fault, zun_jit_call_virtual, BridgeScope};

type Outcome = (Vec<String>, Option<String>);

/// The rid of method `name` declared by class `owner` (`""`: a top-level function).
fn method_rid(module: &zun_module::Module, owner: &str, name: &str) -> u32 {
    let named = |rid: u32| module.strings.get(module.tables.method_defs[rid as usize - 1].name) == name;
    let found = if owner.is_empty() {
        (1..=module.tables.method_defs.len() as u32).find(|&rid| named(rid))
    } else {
        module
            .tables
            .type_defs
            .iter()
            .find(|ty| module.strings.get(ty.name) == owner)
            .and_then(|ty| (ty.method_start..ty.method_end).find(|&rid| named(rid)))
    };
    found.unwrap_or_else(|| panic!("no method {owner}.{name}"))
}

/// Run `src` on Tier 0, then with the bridged JIT. Returns both outcomes and whether
/// each `(class, method)` in `probe` was compiled in the JIT run.
fn run_tiers(src: &str, probe: &[(&str, &str)]) -> (Outcome, Outcome, Vec<bool>) {
    let module = zun_compiler::compile_with_oxc(src, true).expect("compiles");
    let loaded = crate::load(&module.write()).expect("loads");
    let outcome = |out: CaptureOutput, result: Result<Value, RunError>| {
        (out.lines, result.err().map(|error| error.to_string()))
    };
    let mut plain = CaptureOutput::default();
    let plain_result = zun_interp::run_with(&loaded, &mut plain, None);
    let plain = outcome(plain, plain_result.map(|_| Value::Void));

    let jit = unsafe { zun_codegen::Jit::new_bridged(&loaded, bridge_config()) }.expect("jit");
    let hook = crate::JitHook::with_threshold(jit, &loaded, 1);
    let mut out = CaptureOutput::default();
    let result = {
        let _bridge = BridgeScope::enter(&loaded, None, &mut out);
        zun_interp::run_with(&loaded, &mut out, Some(&hook))
    };
    let jitted = outcome(out, result.map(|_| Value::Void));
    let defined = probe
        .iter()
        .map(|(owner, name)| hook.jit_is_defined(method_rid(&loaded, owner, name)))
        .collect();
    (plain, jitted, defined)
}

/// `Good.step` compiles; `Bad.step` (a string field written from a concatenation) does
/// not, and shares `step`'s slot with it.
const COLLISION: &str = "class Good { v: number = 2; step(i: number): number { return i + this.v; } }\n\
    class Bad { s: string = ''; step(i: number): number { this.s = 'k' + i; return i + 100; } }\n";

/// The caller compiles although an unrelated same-named method does not, and answers
/// as Tier 0 does.
#[test]
fn a_caller_compiles_beside_an_uncompilable_same_named_method() {
    let src = format!(
        "{COLLISION}\
        function run(g: Good, n: number): number {{ let a = 0; for (let k = 0; k < n; k++) {{ a = a + g.step(k); }} return a; }}\n\
        for (let r = 0; r < 3; r++) {{ console.log(run(new Good(), 50)); }}\n\
        console.log(new Bad().step(1));"
    );
    let (plain, jitted, defined) = run_tiers(&src, &[("", "run"), ("Good", "step"), ("Bad", "step")]);
    assert_eq!(plain.1, None, "{plain:?}");
    assert_eq!(plain.0, vec!["1325", "1325", "1325", "101"]);
    assert_eq!(plain, jitted);
    assert_eq!(defined, [true, true, false], "run and Good.step compile, Bad.step does not");
}

const HIERARCHY: &str = "class Animal { step(i: number): number { return i + 3; } }\n\
    class Slow extends Animal { s: string = ''; step(i: number): number { this.s = 'k' + i; return i + 7; } }\n\
    class Quick extends Animal { step(i: number): number { return i + 11; } }\n";

/// The receiver's own implementation is the uncompiled one: the compiled caller's slot
/// load finds no code and the cold path runs it on the interpreter. All three receivers
/// go through the one compiled call site, so both paths are taken and rejoin.
#[test]
fn a_null_slot_runs_the_receivers_own_implementation_through_the_interpreter() {
    let src = format!(
        "{HIERARCHY}\
        function run(a: Animal, n: number): number {{ let t = 0; for (let k = 0; k < n; k++) {{ t = t + a.step(k); }} return t; }}\n\
        for (let r = 0; r < 3; r++) {{\n\
          console.log(run(new Animal(), 10), run(new Slow(), 10), run(new Quick(), 10));\n\
        }}"
    );
    let (plain, jitted, defined) = run_tiers(
        &src,
        &[("", "run"), ("Animal", "step"), ("Quick", "step"), ("Slow", "step")],
    );
    assert_eq!(plain.1, None, "{plain:?}");
    assert_eq!(plain.0, vec!["75 115 155"; 3]);
    assert_eq!(plain, jitted);
    assert_eq!(defined, [true, true, true, false], "Slow.step is the uncompiled implementation");
}

/// Every implementation compiled: the hot path alone, no bridge.
#[test]
fn a_virtual_call_with_every_implementation_compiled_takes_the_hot_path() {
    let src = "class Animal { step(i: number): number { return i + 3; } }\n\
        class Quick extends Animal { step(i: number): number { return i + 11; } }\n\
        function run(a: Animal, n: number): number { let t = 0; for (let k = 0; k < n; k++) { t = t + a.step(k); } return t; }\n\
        for (let r = 0; r < 3; r++) { console.log(run(new Animal(), 10), run(new Quick(), 10)); }";
    let (plain, jitted, defined) =
        run_tiers(src, &[("", "run"), ("Animal", "step"), ("Quick", "step")]);
    assert_eq!(plain.1, None, "{plain:?}");
    assert_eq!(plain.0, vec!["75 155"; 3]);
    assert_eq!(plain, jitted);
    assert_eq!(defined, [true, true, true]);
}

const THROWING: &str = "class Boom { code: number = 7; }\n\
    class Animal { step(i: number): number { return i + 3; } }\n\
    class Slow extends Animal { s: string = ''; m: number = 0; step(i: number): number {\n\
        this.s = 'k' + i; if (this.m == 1 && i == 3) { throw new Boom(); } if (this.m == 2 && i == 3) { throw 'raw'; } return i + 7; } }\n\
    function slow(m: number): Slow { const s = new Slow(); s.m = m; return s; }\n\
    function run(a: Animal, n: number): number { let t = 0; for (let k = 0; k < n; k++) { t = t + a.step(k); } return t; }\n";

/// A bridged virtual callee that throws: the throw leaves the compiled caller and the
/// interpreter's `catch` sees the same value, for an object and for a non-object.
#[test]
fn a_throw_from_a_bridged_virtual_callee_propagates_as_in_tier0() {
    let src = format!(
        "{THROWING}\
        for (let r = 0; r < 3; r++) {{\n\
          console.log(run(slow(1), 3), run(new Animal(), 10));\n\
          try {{ run(slow(1), 10); }} catch (e) {{ console.log('caught object', (e as Boom).code); }}\n\
          try {{ run(slow(1), 3); console.log('no throw'); }} catch (e) {{ console.log('unexpected'); }}\n\
          try {{ run(slow(2), 10); }} catch (e) {{ console.log('caught', e); }}\n\
        }}"
    );
    let (plain, jitted, defined) = run_tiers(&src, &[("", "run"), ("Slow", "step")]);
    assert_eq!(plain.1, None, "{plain:?}");
    assert!(plain.0.iter().any(|l| l == "caught object 7"), "{plain:?}");
    assert!(plain.0.iter().any(|l| l == "caught raw"), "{plain:?}");
    assert_eq!(plain, jitted);
    assert_eq!(defined, [true, false]);
}

/// A `try`/`catch` around the virtual call in the compiled caller is still refused:
/// the protected-region rule keeps a method whose region reaches a callee that is not
/// compiled (and so may throw a non-object) on Tier 0. Unchanged by the null-slot
/// bridge; the outputs still agree.
#[test]
fn a_catch_around_a_bridged_virtual_call_stays_on_tier0_and_agrees() {
    let src = format!(
        "{THROWING}\
        function guarded(a: Animal, n: number): number {{ try {{ return run(a, n); }} catch (e) {{ return -1; }} }}\n\
        for (let r = 0; r < 3; r++) {{ console.log(guarded(slow(1), 10), guarded(new Animal(), 10)); }}"
    );
    let (plain, jitted, defined) = run_tiers(&src, &[("", "guarded")]);
    assert_eq!(plain.1, None, "{plain:?}");
    assert_eq!(plain.0, vec!["-1 75"; 3]);
    assert_eq!(plain, jitted);
    assert_eq!(defined, [false]);
}

/// The bridged callee allocates enough to collect while the compiled caller holds the
/// receiver and an object argument. Both are read after the call, so they must be in
/// the stack map and be found again at their new addresses. Run with `ZUN_GC_STRESS=1`
/// too (the gate does), which collects at every allocation.
#[test]
fn a_collection_inside_a_bridged_virtual_callee_keeps_the_caller_frame_alive() {
    let src = "class P { v: number = 0; }\n\
        class Animal { w: number = 1; step(p: P, i: number): number { return i + p.v; } }\n\
        class Churn extends Animal { s: string = ''; \n\
          step(p: P, i: number): number { this.s = 'k' + i; let t = 0;\n\
            for (let j = 0; j < 3000; j++) { const q = new P(); q.v = j; t = t + q.v; } return t + p.v + this.w; } }\n\
        function run(a: Animal, p: P, n: number): number { let acc = 0;\n\
          for (let k = 0; k < n; k++) { acc = acc + a.step(p, k); } return acc + p.v + a.w; }\n\
        const p = new P(); p.v = 5;\n\
        for (let r = 0; r < 3; r++) { console.log(run(new Churn(), p, 4), run(new Animal(), p, 4)); }";
    let (plain, jitted, defined) = run_tiers(src, &[("", "run"), ("Churn", "step")]);
    assert_eq!(plain.1, None, "{plain:?}");
    // Churn: 4 * (4_498_500 + 5 + 1) + (5 + 1); Animal: (0+1+2+3) + 4 * 5 + 5 + 1.
    assert_eq!(plain.0, vec!["17994030 32"; 3]);
    assert_eq!(plain, jitted);
    assert_eq!(defined, [true, false]);
}

/// A receiver whose implementation of the slot takes a different number of arguments
/// than the static callee is not called with the static callee's frame: the helper
/// raises an error through the fault channel instead.
#[test]
fn a_target_with_a_different_arity_is_an_error_not_a_call() {
    let src = "class A { step(i: number): number { return i; } }\n\
        class B { step(i: number, j: number): number { return i + j; } }\n\
        function main(): number { return 0; }";
    let module = zun_compiler::compile_with_oxc(src, true).expect("compiles");
    let loaded = crate::load(&module.write()).expect("loads");
    let (a, b) = (method_rid(&loaded, "A", "step"), method_rid(&loaded, "B", "step"));
    let mut out = CaptureOutput::default();
    let _bridge = BridgeScope::enter(&loaded, None, &mut out);
    let packed = [0u64; 2];
    let result = zun_jit_call_virtual(a as i64, b as i64, packed.as_ptr(), 2, 0, 0);
    assert_eq!(result, 0);
    let fault = take_pending_fault().expect("an arity mismatch parks a fault");
    assert!(fault.to_string().contains("takes 3"), "{fault}");
    // No implementation at all is the interpreter's own failure for an unresolved slot.
    assert_eq!(zun_jit_call_virtual(a as i64, 0, packed.as_ptr(), 2, 0, 0), 0);
    assert!(matches!(take_pending_fault(), Some(RunError::BadToken)));
}

/// A loop in a method that is only OSR-compiled (held off whole-method Tier 1 by the harness) runs
/// natively when the virtual call's static callee is compiled, although another method of
/// the same name is not, and answers as Tier 0 does. The receiver here is the sibling's
/// class (a null slot, so the cold path) in half of the runs.
#[test]
fn an_osr_loop_with_a_virtual_call_beside_an_uncompilable_sibling_runs_natively() {
    let src = format!(
        "{HIERARCHY}\
        function run(a: Animal, n: number): number {{ let t = 0; for (let k = 0; k < n; k++) {{ t = t + a.step(k); }} return t; }}\n\
        for (let r = 0; r < 4; r++) {{ console.log(run(new Animal(), 300), run(new Slow(), 300)); }}"
    );
    let module = zun_compiler::compile_with_oxc(&src, true).expect("compiles");
    let loaded = crate::load(&module.write()).expect("loads");
    let mut plain = CaptureOutput::default();
    zun_interp::run_with(&loaded, &mut plain, None).expect("tier 0 runs");
    let run_rid = method_rid(&loaded, "", "run");
    let held_off: std::collections::HashSet<u32> = [run_rid].into();
    assert!(!zun_codegen::eligible_methods_bridged_excluding(&loaded, true, &held_off).contains(&run_rid));
    let jit = unsafe { zun_codegen::Jit::new_bridged_excluding(&loaded, bridge_config(), &held_off) }.expect("jit");
    let hook = crate::JitHook::with_threshold(jit, &loaded, 2);
    let mut out = CaptureOutput::default();
    {
        let _bridge = BridgeScope::enter(&loaded, None, &mut out);
        zun_interp::run_with(&loaded, &mut out, Some(&hook)).expect("jit runs");
    }
    assert_eq!(plain.lines, vec!["45750 46950"; 4]);
    assert_eq!(plain.lines, out.lines);
    assert!(!hook.jit_is_defined(run_rid), "run is held off whole-method Tier 1");
    let loops: Vec<_> = hook.osr_loop_report().into_iter().filter(|l| l.method_rid == run_rid).collect();
    assert!(loops.iter().map(|l| l.stats.transfers).sum::<u64>() > 0, "run's own loop must have run natively: {loops:?}");
    assert!(loops.iter().all(|l| l.stats.deopts == 0 && !l.demoted), "{loops:?}");
}

/// A microtask queued by a callee the compiled caller reaches through the bridge
/// joins the program's own queue: it runs after the script, in order, exactly as on
/// Tier 0 - not at the end of the bridged call, as a nested interpreter with a
/// scheduler of its own drained it.
#[test]
fn a_microtask_queued_by_a_bridged_direct_callee_runs_after_the_script() {
    let src = "function sched(tag: number): number { queueMicrotask(() => { console.log('micro ' + tag); }); return 1; }\n\
        function hot(tag: number): number { let s = 0; for (let i = 0; i < 20; i++) { s = s + 1; } return s + sched(tag); }\n\
        for (let k = 0; k < 4; k++) { console.log('after ' + hot(k)); }\n\
        console.log('end');";
    let (plain, jitted, defined) = run_tiers(src, &[("", "hot"), ("", "sched")]);
    assert_eq!(plain.1, None, "{plain:?}");
    assert_eq!(
        plain.0,
        ["after 21", "after 21", "after 21", "after 21", "end", "micro 0", "micro 1", "micro 2", "micro 3"]
    );
    assert_eq!(plain, jitted);
    assert_eq!(defined, [true, false], "hot compiles, sched is the bridged callee");
}

/// The same through the virtual cold path: the receiver's own override is not
/// compiled and queues a microtask.
#[test]
fn a_microtask_queued_by_a_bridged_virtual_callee_runs_after_the_script() {
    let src = format!(
        "{HIERARCHY}\
        class Queuer extends Animal {{ step(i: number): number {{ queueMicrotask(() => {{ console.log('micro ' + i); }}); return i; }} }}\n\
        function run(a: Animal, n: number): number {{ let t = 0; for (let k = 0; k < n; k++) {{ t = t + a.step(k); }} return t; }}\n\
        for (let r = 0; r < 3; r++) {{ console.log('run', run(new Queuer(), 3), run(new Quick(), 3)); }}\n\
        console.log('end');"
    );
    let (plain, jitted, defined) = run_tiers(&src, &[("", "run"), ("Queuer", "step"), ("Quick", "step")]);
    assert_eq!(plain.1, None, "{plain:?}");
    let mut expected = vec!["run 3 36"; 3].into_iter().map(String::from).collect::<Vec<_>>();
    expected.push("end".into());
    expected.extend(["micro 0", "micro 1", "micro 2"].repeat(3).into_iter().map(String::from));
    assert_eq!(plain.0, expected);
    assert_eq!(plain, jitted);
    assert_eq!(defined, [true, false, true], "Queuer.step is the uncompiled implementation");
}

/// A bridged callee that queues a microtask and then throws: the throw still leaves
/// as a value and the microtask runs later, as on Tier 0.
#[test]
fn a_bridged_callee_that_queues_then_throws_still_leaves_its_microtask() {
    let src = "class Boom { code: number = 7; }\n\
        function boom(tag: number): number { queueMicrotask(() => { console.log('micro ' + tag); }); throw new Boom(); }\n\
        function hot(tag: number): number { let s = 0; for (let i = 0; i < 20; i++) { s = s + 1; } return s + boom(tag); }\n\
        for (let k = 0; k < 3; k++) { try { hot(k); } catch (e) { console.log('caught ' + (e as Boom).code); } }\n\
        console.log('end');";
    let (plain, jitted, defined) = run_tiers(src, &[("", "hot"), ("", "boom")]);
    assert_eq!(plain.1, None, "{plain:?}");
    assert_eq!(
        plain.0,
        ["caught 7", "caught 7", "caught 7", "end", "micro 0", "micro 1", "micro 2"]
    );
    assert_eq!(plain, jitted);
    assert_eq!(defined, [true, false]);
}

/// The static callee itself is the uncompiled implementation: the caller still
/// compiles and every call goes through the null-slot cold path to the interpreter,
/// with the throw and the microtask semantics of the other bridged calls.
#[test]
fn a_caller_compiles_when_the_static_callee_of_its_virtual_call_is_not() {
    let src = format!(
        "{COLLISION}\
        function run(b: Bad, n: number): number {{ let t = 0; for (let k = 0; k < n; k++) {{ t = t + b.step(k); }} return t; }}\n\
        for (let r = 0; r < 3; r++) {{ console.log(run(new Bad(), 10)); }}"
    );
    let (plain, jitted, defined) = run_tiers(&src, &[("", "run"), ("Bad", "step")]);
    assert_eq!(plain.1, None, "{plain:?}");
    assert_eq!(plain.0, vec!["1045"; 3]);
    assert_eq!(plain, jitted);
    assert_eq!(defined, [true, false], "run compiles, Bad.step is bridged");
}

/// The OSR analogue of `a_caller_compiles_when_the_static_callee_of_its_virtual_call_is_not`:
/// the method around the loop is ineligible (the `castclass` after it needs the
/// exception bridge), so the loop can only run natively through an OSR entry, and
/// the static callee of the loop's `callvirt` is the uncompilable `Bad.step`.
///
/// `prepare_region_callees` used to refuse the whole region for that, which is the
/// residue the drift entry on the name-based virtual-callee gate names: the
/// whole-method rule had already been relaxed to let the static callee keep a null
/// slot, and the OSR path was left conservative. The loop now compiles and every
/// call goes through the null-slot cold path, with Tier 0's answers.
#[test]
fn an_osr_loop_compiles_when_the_static_callee_of_its_virtual_call_is_not() {
    let src = format!(
        "{COLLISION}\
        function run(b: Bad, n: number): number {{ let t = 0; for (let k = 0; k < n; k++) {{ t = t + b.step(k); }} return t; }}\n\
        for (let r = 0; r < 4; r++) {{ console.log(run(new Bad(), 300)); }}"
    );
    let module = zun_compiler::compile_with_oxc(&src, true).expect("compiles");
    let loaded = crate::load(&module.write()).expect("loads");
    let mut plain = CaptureOutput::default();
    zun_interp::run_with(&loaded, &mut plain, None).expect("tier 0 runs");
    let run_rid = method_rid(&loaded, "", "run");
    let held_off: std::collections::HashSet<u32> = [run_rid].into();
    assert!(!zun_codegen::eligible_methods_bridged_excluding(&loaded, true, &held_off).contains(&run_rid));
    let jit = unsafe { zun_codegen::Jit::new_bridged_excluding(&loaded, bridge_config(), &held_off) }.expect("jit");
    let hook = crate::JitHook::with_threshold(jit, &loaded, 2);
    let mut out = CaptureOutput::default();
    {
        let _bridge = BridgeScope::enter(&loaded, None, &mut out);
        zun_interp::run_with(&loaded, &mut out, Some(&hook)).expect("jit runs");
    }
    assert_eq!(plain.lines, vec!["74850"; 4]);
    assert_eq!(plain.lines, out.lines);
    assert!(!hook.jit_is_defined(run_rid), "run is held off whole-method Tier 1");
    assert!(!hook.jit_is_defined(method_rid(&loaded, "Bad", "step")), "Bad.step keeps a null slot");
    let loops: Vec<_> = hook.osr_loop_report().into_iter().filter(|l| l.method_rid == run_rid).collect();
    assert!(loops.iter().map(|l| l.stats.transfers).sum::<u64>() > 0, "run's own loop must have run natively: {loops:?}");
    assert!(loops.iter().all(|l| l.stats.deopts == 0 && !l.demoted), "{loops:?}");
}
