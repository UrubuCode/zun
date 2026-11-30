//! Interp/JIT equivalence for exception regions in compiled code: `catch (e)`,
//! typed catches, `finally`, nesting, `rethrow`, a throw out of a compiled callee,
//! and collections while an exception is pending or bound. Each program runs on
//! Tier 0 alone and again with the bridged JIT compiling at the first call; the
//! output must be identical, and the named methods must really be compiled (a method
//! that silently stayed on Tier 0 would prove nothing).
//!
//! They live in `zun_vm` rather than `zun_codegen/tests` because the pending-exception
//! channel exists only with the bridge (`zun_vm::jit_bridge`), which `zun_codegen`
//! cannot link without a dependency cycle.

use zun_interp::value::Value;
use zun_interp::{CaptureOutput, RunError};

use crate::jit_bridge::{bridge_config, BridgeScope};

type Outcome = (Vec<String>, Option<String>);

fn outcome(out: CaptureOutput, result: Result<Value, RunError>) -> Outcome {
    (out.lines, result.err().map(|error| error.to_string()))
}

/// Run `module` on Tier 0 alone, then with the bridged JIT at threshold 1. Returns both
/// outcomes and, for each name, whether that method was compiled in the JIT run.
fn run_tiers(module: &zun_module::Module, compiled: &[&str]) -> (Outcome, Outcome, Vec<bool>) {
    let loaded = crate::load(&module.write()).expect("loads");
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
    let defined = compiled
        .iter()
        .map(|name| {
            let rid = loaded
                .tables
                .method_defs
                .iter()
                .position(|m| loaded.strings.get(m.name) == *name)
                .unwrap_or_else(|| panic!("no method {name}")) as u32
                + 1;
            hook.jit_is_defined(rid)
        })
        .collect();
    (plain, jitted, defined)
}

/// The shared assertion: same output and error on both tiers, `expected` as the output
/// (so two wrong tiers cannot agree), and every method in `compiled` really compiled.
fn assert_equivalent(src: &str, compiled: &[&str], expected: &[&str]) {
    let module = zun_compiler::compile_with_oxc(src, true).expect("compiles");
    check_equivalent(src, module, compiled, expected);
}

/// The same, after giving the named catch clauses a declared class. Source cannot do
/// it: the OXC adapter lowers every catch as a catch-all, so a typed catch exists only
/// in a module built or rewritten by hand. `retypes` lists, per method, the class of
/// each catch handler in table order (`""` leaves a catch-all).
fn assert_equivalent_typed(
    src: &str,
    retypes: &[(&str, &[&str])],
    compiled: &[&str],
    expected: &[&str],
) {
    let mut module = zun_compiler::compile_with_oxc(src, true).expect("compiles");
    for (method, classes) in retypes {
        retype_catches(&mut module, method, classes);
    }
    check_equivalent(src, module, compiled, expected);
}

/// Rewrite `method`'s body so that its catch handlers (in table order) catch the named
/// classes.
fn retype_catches(module: &mut zun_module::Module, method: &str, classes: &[&str]) {
    use zun_metadata::{TableKind, Token};
    let index = module
        .tables
        .method_defs
        .iter()
        .position(|m| module.strings.get(m.name) == method)
        .unwrap_or_else(|| panic!("no method {method}"));
    let body = zun_module::read_body(&module.code, module.tables.method_defs[index].body_offset)
        .expect("body");
    let mut handlers = body.handlers.clone();
    let mut next = 0;
    for handler in handlers.iter_mut().filter(|h| h.kind == zun_module::HandlerKind::Catch) {
        let class = classes.get(next).copied().unwrap_or("");
        next += 1;
        if class.is_empty() {
            continue;
        }
        let rid = module
            .tables
            .type_defs
            .iter()
            .position(|t| module.strings.get(t.name) == class)
            .unwrap_or_else(|| panic!("no class {class}")) as u32
            + 1;
        handler.catch_type = Some(Token::new(TableKind::TypeDef, rid));
    }
    let (param_count, local_count, returns_value, return_kind) =
        (body.param_count, body.local_count, body.returns_value, body.return_kind);
    let (local_kinds, code) = (body.local_kinds.to_vec(), body.code.to_vec());
    let offset = zun_module::write_body_with_handlers(
        &mut module.code,
        param_count,
        local_count,
        returns_value,
        return_kind,
        &local_kinds,
        &code,
        &handlers,
    );
    module.tables.method_defs[index].body_offset = offset;
}

fn check_equivalent(src: &str, module: zun_module::Module, compiled: &[&str], expected: &[&str]) {
    let (plain, jitted, defined) = run_tiers(&module, compiled);
    assert_eq!(plain.1, None, "Tier 0 failed:\n{src}");
    assert_eq!(plain, jitted, "tiers disagree for:\n{src}");
    assert_eq!(plain.0, expected, "unexpected output for:\n{src}");
    for (name, defined) in compiled.iter().zip(defined) {
        assert!(defined, "{name} stayed on Tier 0 in:\n{src}");
    }
}

const PRELUDE: &str = "class Boom { code: number = 7; }\n\
                       class SubBoom extends Boom { }\n\
                       class Other { }\n\
                       class Counter { v: number = 0; }\n";

fn program(body: &str) -> String {
    format!("{PRELUDE}{body}")
}

#[test]
fn a_catch_all_catches_an_explicit_throw() {
    let src = program(
        "function f(n: number): number { try { if (n > 2) { throw new Boom(); } return n; } catch (e) { return -1; } }\n\
         let t = 0; for (let i = 0; i < 6; i++) { t += f(i); } console.log(t);",
    );
    // 0 + 1 + 2 + (-1 * 3)
    assert_equivalent(&src, &["f"], &["0"]);
}

#[test]
fn a_catch_all_binds_the_exception_as_an_any_value() {
    let src = program(
        "function f(n: number): number { try { if (n > 2) { throw new SubBoom(); } return n; } catch (e) { const kept: any = e; if (kept === null) { return -50; } return 7; } }\n\
         let t = 0; for (let i = 0; i < 6; i++) { t += f(i); } console.log(t);",
    );
    // 0 + 1 + 2 + 7 * 3
    assert_equivalent(&src, &["f"], &["24"]);
}

#[test]
fn a_finally_runs_on_the_normal_and_the_throwing_path() {
    let src = program(
        "function f(c: Counter, n: number): number { try { if (n > 2) { throw new Boom(); } c.v += 1; } finally { c.v += 10; } return c.v; }\n\
         const c = new Counter(); let t = 0;\n\
         for (let i = 0; i < 5; i++) { try { t += f(c, i); } catch (e) { t += 1000; } }\n\
         console.log(t, c.v);",
    );
    // i = 0,1,2: c.v 11, 22, 33 => 66; i = 3,4: c.v 43, 53, and 1000 each
    assert_equivalent(&src, &["f"], &["2066 53"]);
}

#[test]
fn a_throw_out_of_a_compiled_callee_reaches_the_callers_catch() {
    let src = program(
        "function inner(n: number): number { if (n > 1) { throw new Boom(); } return n; }\n\
         function outer(n: number): number { try { return inner(n) + 1; } catch (e) { return 100; } }\n\
         let t = 0; for (let i = 0; i < 4; i++) { t += outer(i); } console.log(t);",
    );
    // 1 + 2 + 100 + 100
    assert_equivalent(&src, &["inner", "outer"], &["203"]);
}

#[test]
fn nested_try_finally_inside_try_catch_unwinds_in_order() {
    let src = program(
        "function f(c: Counter, n: number): number {\n\
           try { try { if (n > 1) { throw new Boom(); } c.v += 1; } finally { c.v += 10; } c.v += 100; }\n\
           catch (e) { c.v += 1000; }\n\
           return c.v; }\n\
         const c = new Counter(); let t = 0;\n\
         for (let i = 0; i < 4; i++) { t += f(c, i); } console.log(t, c.v);",
    );
    // i=0: 111; i=1: 222; i=2: 1232; i=3: 2242. sum 3807
    assert_equivalent(&src, &["f"], &["3807 2242"]);
}

#[test]
fn a_throw_inside_a_catch_body_runs_the_enclosing_finally_and_escapes() {
    let src = program(
        "function f(c: Counter, n: number): number {\n\
           try { try { throw new Boom(); } catch (e) { c.v += 1; throw new Other(); } } finally { c.v += 10; }\n\
           return n; }\n\
         const c = new Counter(); let t = 0;\n\
         for (let i = 0; i < 3; i++) { try { f(c, i); } catch (e) { t += 1; } }\n\
         console.log(t, c.v);",
    );
    assert_equivalent(&src, &["f"], &["3 33"]);
}

#[test]
fn a_typed_catch_takes_a_subclass_and_a_mismatch_falls_to_the_outer_handler() {
    let src = program(
        "function f(n: number): number {\n\
           try { try { if (n == 1) { throw new SubBoom(); } if (n == 2) { throw new Boom(); } return 0; }\n\
                 catch (e) { return 10; } }\n\
           catch (e) { return 20; } }\n\
         function g(n: number): number { try { throw new SubBoom(); } catch (e) { return n; } }\n\
         console.log(f(0) + f(1) + f(2) + g(5));",
    );
    // inner catches SubBoom only, outer catches Boom and its subclasses:
    // f: 0 + 10 + 20; g catches a SubBoom with a catch of its base class: 5
    assert_equivalent_typed(
        &src,
        &[("f", &["SubBoom", "Boom"]), ("g", &["Boom"])],
        &["f", "g"],
        &["35"],
    );
}

#[test]
fn a_throw_with_no_matching_handler_leaves_the_frame_pending() {
    let src = program(
        "function f(n: number): number { try { throw new Other(); } catch (e) { return 1; } }\n\
         let t = 0; for (let i = 0; i < 3; i++) { try { t += f(i); } catch (e) { t += 5; } } console.log(t);",
    );
    // f's catch is for Boom: an Other escapes it and the caller's catch-all takes it.
    assert_equivalent_typed(&src, &[("f", &["Boom"])], &["f"], &["15"]);
}

#[test]
fn break_and_continue_through_a_finally_in_a_loop() {
    let src = program(
        "function f(c: Counter, n: number): number {\n\
           for (let i = 0; i < n; i++) {\n\
             try { if (i == 1) { continue; } if (i == 3) { break; } c.v += 1; } finally { c.v += 10; } }\n\
           return c.v; }\n\
         const c = new Counter(); console.log(f(c, 6), c.v);",
    );
    // i=0: 11; i=1: +10; i=2: +11; i=3: +10 then break
    assert_equivalent(&src, &["f"], &["42 42"]);
}

#[test]
fn a_throw_in_a_loop_allocating_in_the_handler_survives_collections() {
    // The handler allocates every iteration, so collections run with the exception
    // bound to the catch local and (through `inner`) pending in the slot.
    let src = program(
        "function inner(n: number): number { if (n % 3 == 0) { throw new Boom(); } return n; }\n\
         function f(n: number): number {\n\
           let t = 0;\n\
           for (let i = 0; i < n; i++) {\n\
             try { t += inner(i); } catch (e) { const c = new Counter(); const kept: any = e; if (kept === null) { t += 1000000; } c.v = 7; t += c.v; } finally { const d = new Counter(); d.v = 1; t += d.v; } }\n\
           return t; }\n\
         console.log(f(3000));",
    );
    let module = zun_compiler::compile_with_oxc(&src, true).expect("compiles");
    let (plain, jitted, defined) = run_tiers(&module, &["inner", "f"]);
    assert_eq!(plain, jitted);
    assert_eq!(plain.1, None);
    assert!(defined.iter().all(|d| *d), "inner and f must both be compiled");
    // i % 3 == 0 adds 7; otherwise adds i; every iteration adds 1.
    let expected: i64 = (0..3000).map(|i| if i % 3 == 0 { 7 } else { i }).sum::<i64>() + 3000;
    assert_eq!(plain.0, [expected.to_string()]);
}

#[test]
fn a_return_inside_a_finally_leaves_an_unreachable_rethrow() {
    // The `finally` handler ends in `rethrow`, which the `return` before it makes
    // unreachable: compiled code must still be well formed, and give Tier 0's answer.
    let src = program(
        "function f(n: number): number { for (let i = 0; i < 3; i++) { try { if (n > 1) { break; } } finally { return n + 100; } } return 0; }\n\
         console.log(f(0) + f(1) + f(2));",
    );
    assert_equivalent(&src, &["f"], &["303"]);
}

#[test]
fn a_throw_of_something_that_is_not_a_fresh_object_stays_equivalent() {
    // `throw "text"` and a rethrow of the catch variable cannot cross the object-only
    // pending channel, so these methods stay on Tier 0; the answer must not change.
    let src = program(
        "function f(n: number): number { try { if (n > 0) { throw 'text'; } return 0; } catch (e) { return 5; } }\n\
         function g(n: number): number { try { try { throw new Boom(); } catch (e) { throw e; } } catch (e2) { return n; } }\n\
         console.log(f(1), g(4));",
    );
    let module = zun_compiler::compile_with_oxc(&src, true).expect("compiles");
    let (plain, jitted, _) = run_tiers(&module, &[]);
    assert_eq!(plain, jitted);
    assert_eq!(plain.0, ["5 4"]);
}

/// The catch match has two implementations that must agree: Tier 0's
/// `TypeSystem::is_assignable` and the JIT's shared `zun_module::type_is_caught`.
/// Compare them on every (thrown, caught) pair of a hierarchy with a diamond-free
/// chain, siblings and an unrelated class.
#[test]
fn the_interpreters_catch_match_agrees_with_the_jits() {
    let src = program(
        "class Mid extends SubBoom { }\n\
         class Leaf extends Mid { }\n\
         class Sib extends Boom { }\n\
         function main(): number { return 0; }",
    );
    let module = zun_compiler::compile_with_oxc(&src, true).expect("compiles");
    let loaded = crate::load(&module.write()).expect("loads");
    let types = zun_types::TypeSystem::from_module(&loaded).expect("type system");
    let count = loaded.tables.type_defs.len() as u32;
    assert!(count >= 7, "the hierarchy must be present");
    for thrown in 1..=count {
        for caught in 1..=count {
            assert_eq!(
                types.is_assignable(thrown, caught),
                zun_module::type_is_caught(&loaded, thrown, caught),
                "type {thrown} thrown against a catch of {caught}"
            );
        }
    }
}
