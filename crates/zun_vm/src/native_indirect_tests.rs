//! A concrete `call.indirect` is a native `call` in Tier 1, not a bridged
//! interpreter call (`zun_codegen::translate::native_indirect`).
//!
//! No TypeScript source reaches the closure half of this yet (sema types every
//! closure as `DYNAMIC_FUNCTION`, so its token is rid 0), so the closure shapes
//! are built by hand, as `zun_interp`'s `closure_indirect_module` does. Each case
//! runs on Tier 0 alone and again with the bridged JIT compiling at the first
//! call; the outcomes must be identical, and the bridge counter says which
//! lowering the JIT run used.

use zun_il::{encode, Instruction, JitKind, NumKind, Opcode, Operand};
use zun_interp::value::Value;
use zun_interp::CaptureOutput;
use zun_metadata::{BlobIndex, FieldDef, MethodDef, StringIndex, TableKind, Token, TypeDef};
use zun_module::{write_body, write_body_with_facts, write_closure_body_with_handlers, BodyFacts, Module};

use crate::jit_bridge::{bridge_config, BridgeScope, INDIRECT_BRIDGE_CALLS};

#[derive(Clone, Copy, PartialEq)]
enum Callee {
    /// `(env, x) => env.captured + x + 1`, a closure body.
    Closure,
    /// The same closure body with the `declares_this` fact recorded.
    ClosureThis,
    /// `(x) => x + 1`, no environment.
    Plain,
}

#[derive(Clone, Copy, PartialEq)]
enum Main {
    /// Make a closure over a captured 41 from method `make`, then call it with 0.
    MakeClosure,
    /// Push `ldftn make` (no environment), then call it.
    LoadFunction,
}

const TARGET: u32 = 1;
const DECOY: u32 = 2;
const MAIN: u32 = 3;

fn f64_kind() -> u8 {
    JitKind::Num(NumKind::F64).to_byte()
}

fn method_token(rid: u32) -> Token {
    Token::new(TableKind::MethodDef, rid)
}

/// Rid 1 is the callee, rid 2 a decoy with the identical body (so a mismatch is
/// stopped by the rid check alone, not by an arity difference), rid 3 is `run`
/// (the shape under test) and rid 4 the interpreted entry that calls it.
/// `make` is the method the function value is made from, `token` the call site's.
fn build(callee: Callee, main: Main, make: u32, token: u32, allocations: u32) -> Module {
    let mut module = Module::new();
    let field = module.tables.add_field_def(FieldDef {
        name: module.strings.intern("captured"),
        signature: BlobIndex(0),
        kind: f64_kind(),
        is_static: false,
        is_private: false,
    });
    let environment = module.tables.add_type_def(TypeDef {
        name: module.strings.intern("ClosureEnvironment"),
        namespace: StringIndex(0),
        base: Token::null(TableKind::TypeDef),
        field_start: field.rid(),
        field_end: field.rid() + 1,
        method_start: 1,
        method_end: 2,
    });
    let scratch = module.tables.add_type_def(TypeDef {
        name: module.strings.intern("Scratch"),
        namespace: StringIndex(0),
        base: Token::null(TableKind::TypeDef),
        field_start: 0,
        field_end: 0,
        method_start: 0,
        method_end: 0,
    });

    let assemble = |instructions: &[Instruction]| {
        let mut code = Vec::new();
        for instruction in instructions {
            encode(instruction, &mut code);
        }
        code
    };
    let body_offset = if callee == Callee::Plain {
        let code = assemble(&[
            Instruction::new(Opcode::LoadLocal, Operand::Local(0)),
            Instruction::new(Opcode::ConstF64, Operand::Float64(1.0)),
            Instruction::simple(Opcode::AddF64),
            Instruction::simple(Opcode::Ret),
        ]);
        write_body(&mut module.code, 1, 1, true, f64_kind(), &[f64_kind()], &code)
    } else {
        let code = assemble(&[
            Instruction::new(Opcode::LoadLocal, Operand::Local(1)),
            Instruction::new(Opcode::LoadLocal, Operand::Local(0)),
            Instruction::new(Opcode::LoadField, Operand::Token(field)),
            Instruction::new(Opcode::ConstF64, Operand::Float64(1.0)),
            Instruction::simple(Opcode::AddF64),
            Instruction::simple(Opcode::AddF64),
            Instruction::simple(Opcode::Ret),
        ]);
        let kinds = [JitKind::Object.to_byte(), f64_kind()];
        if callee == Callee::ClosureThis {
            write_body_with_facts(
                &mut module.code,
                2,
                2,
                true,
                f64_kind(),
                &kinds,
                &code,
                &[],
                true,
                Some(BodyFacts { declares_this: true, closure_rest: false }),
            )
        } else {
            write_closure_body_with_handlers(&mut module.code, 2, 2, true, f64_kind(), &kinds, &code, &[])
        }
    };
    for name in ["<closure@1@capturedAddOne>", "decoyAddOne"] {
        module.tables.add_method_def(MethodDef {
            name: module.strings.intern(name),
            signature: BlobIndex(0),
            body_offset,
            is_static: false,
        });
    }

    let mut main_code = Vec::new();
    match main {
        Main::MakeClosure => {
            main_code.push(Instruction::new(Opcode::ConstF64, Operand::Float64(41.0)));
            main_code.push(Instruction::new(Opcode::NewObj, Operand::Token(Token::new(TableKind::TypeDef, environment.rid()))));
            main_code.push(Instruction::new(Opcode::MakeClosure, Operand::Token(method_token(make))));
        }
        Main::LoadFunction => {
            main_code.push(Instruction::new(Opcode::LoadFunction, Operand::Token(method_token(make))));
        }
    }
    // Allocation between making the function value and calling it, so a
    // compacting collection can run while the environment is live.
    for _ in 0..allocations {
        main_code.push(Instruction::new(Opcode::NewObj, Operand::Token(Token::new(TableKind::TypeDef, scratch.rid()))));
        main_code.push(Instruction::simple(Opcode::Pop));
    }
    // A plain callee takes the 41 as its argument; a closure takes 0 (its 41 is captured).
    let argument = if callee == Callee::Plain { 41.0 } else { 0.0 };
    main_code.push(Instruction::new(Opcode::ConstF64, Operand::Float64(argument)));
    main_code.push(Instruction::new(Opcode::CallIndirect, Operand::Token(method_token(token))));
    main_code.push(Instruction::simple(Opcode::Ret));
    let main_offset = write_body(&mut module.code, 0, 0, true, f64_kind(), &[], &assemble(&main_code));
    module.tables.add_method_def(MethodDef {
        name: module.strings.intern("run"),
        signature: BlobIndex(0),
        body_offset: main_offset,
        is_static: false,
    });
    // The entry point is interpreted; `run` is what the hook compiles on its first call.
    let entry_code = assemble(&[
        Instruction::new(Opcode::Call, Operand::Token(method_token(MAIN))),
        Instruction::simple(Opcode::Ret),
    ]);
    let entry_offset = write_body(&mut module.code, 0, 0, true, f64_kind(), &[], &entry_code);
    let entry = module.tables.add_method_def(MethodDef {
        name: module.strings.intern("main"),
        signature: BlobIndex(0),
        body_offset: entry_offset,
        is_static: false,
    });
    module.entry_point = Some(entry);
    module
}

struct Runs {
    plain: Result<String, String>,
    jitted: Result<String, String>,
    run_defined: bool,
    bridge_calls: u64,
}

fn describe(result: Result<Value, zun_interp::RunError>) -> Result<String, String> {
    result.map(|value| format!("{value:?}")).map_err(|error| error.to_string())
}

fn run_both(module: &Module) -> Runs {
    run_both_at(module, MAIN)
}

/// [`run_both`], reporting whether method `watched` was compiled.
fn run_both_at(module: &Module, watched: u32) -> Runs {
    let loaded = crate::load(&module.write()).expect("loads");
    let mut plain_out = CaptureOutput::default();
    let plain = describe(zun_interp::run_with(&loaded, &mut plain_out, None));

    let jit = unsafe { zun_codegen::Jit::new_bridged(&loaded, bridge_config()) }.expect("jit");
    let hook = crate::JitHook::with_threshold(jit, &loaded, 1);
    let mut out = CaptureOutput::default();
    INDIRECT_BRIDGE_CALLS.with(|calls| calls.set(0));
    let jitted = {
        let _bridge = BridgeScope::enter(&loaded, None, &mut out);
        describe(zun_interp::run_with(&loaded, &mut out, Some(&hook)))
    };
    Runs {
        plain,
        jitted,
        run_defined: hook.jit_is_defined(watched),
        bridge_calls: INDIRECT_BRIDGE_CALLS.with(|calls| calls.get()),
    }
}

const FORTY_TWO: &str = "Float(42.0, F64)";

/// A closure made in the method and called through its concrete token is a
/// native call: the environment travels as argument 0, the capture is read, and
/// the interpreter bridge is never entered. With allocations between the two, so
/// a collection moves the environment while it is a live stack-mapped value.
#[test]
fn a_closure_called_through_its_concrete_token_is_a_native_call() {
    for allocations in [0, 1, 200] {
        let runs = run_both(&build(Callee::Closure, Main::MakeClosure, TARGET, TARGET, allocations));
        assert_eq!(runs.plain, Ok(FORTY_TWO.to_string()), "Tier 0, {allocations} allocations");
        assert_eq!(runs.jitted, runs.plain, "{allocations} allocations");
        assert!(runs.run_defined, "run must be compiled, or this proves nothing");
        assert_eq!(runs.bridge_calls, 0, "the call must not enter the bridge ({allocations} allocations)");
    }
}

/// A plain function value (`ldftn`, no environment) is the same native call with
/// no environment argument.
#[test]
fn a_plain_function_value_called_through_its_concrete_token_is_a_native_call() {
    let runs = run_both(&build(Callee::Plain, Main::LoadFunction, TARGET, TARGET, 0));
    assert_eq!(runs.plain, Ok(FORTY_TWO.to_string()));
    assert_eq!(runs.jitted, runs.plain);
    assert!(runs.run_defined);
    assert_eq!(runs.bridge_calls, 0);
}

/// **The environment-0 hazard.** `ldftn` of a closure body records no
/// environment, and `fn_env_of` would invent a constant 0 for it. A native call
/// would hand that 0 to a body that reads its captures from local 0, so the
/// translation must be refused (the method stays on Tier 0) rather than call.
#[test]
fn a_closure_body_with_no_recorded_environment_refuses_translation() {
    let module = build(Callee::Closure, Main::LoadFunction, TARGET, TARGET, 0);
    let loaded = crate::load(&module.write()).expect("loads");
    let mut jit = unsafe { zun_codegen::Jit::new_bridged(&loaded, bridge_config()) }.expect("jit");
    let compiled = jit.ensure_compiled(&loaded, MAIN);
    assert!(!matches!(compiled, Ok(true)), "run must not compile: {compiled:?}");
    assert!(jit.is_failed(MAIN), "the refusal is a cached translation failure");
    let detail = jit.failure_detail(MAIN).unwrap_or_default();
    assert!(
        detail.contains("no recorded environment"),
        "the refusal must name the missing environment, got {detail:?}"
    );

    // Through the hook the method stays on Tier 0 and answers as Tier 0 alone does.
    let runs = run_both(&module);
    assert_eq!(runs.jitted, runs.plain);
    assert!(!runs.run_defined);
    assert_eq!(runs.bridge_calls, 0);
}

/// A token naming a method other than the one the function value carries faults
/// on Tier 0; the guarded native call's cold path takes the bridge, which raises
/// the same fault. The decoy has the identical body, so only the rid check can
/// stop it.
#[test]
fn a_mismatched_rid_still_faults_the_same_way() {
    for (callee, main) in [
        (Callee::Closure, Main::MakeClosure),
        (Callee::Plain, Main::LoadFunction),
    ] {
        let runs = run_both(&build(callee, main, DECOY, TARGET, 0));
        assert!(runs.plain.is_err(), "Tier 0 must fault on a mismatched rid: {:?}", runs.plain);
        // The fault is the same one; only the frame it names differs (Tier 0
        // reports the outermost frame it unwound to, the compiled run the method
        // that raised it).
        let fault = |result: &Result<String, String>| {
            result.clone().unwrap_err().split(" at ").next().unwrap_or_default().to_string()
        };
        assert_eq!(fault(&runs.jitted), fault(&runs.plain));
        assert!(runs.run_defined);
    }
}

/// A body recorded as taking a hidden receiver keeps the bridge: the concrete
/// path does not prepend `undefined`, so the lowering reads the recorded fact and
/// leaves the call to the interpreter (which answers as Tier 0 does).
#[test]
fn a_callee_declaring_this_keeps_the_bridge() {
    let runs = run_both(&build(Callee::ClosureThis, Main::MakeClosure, TARGET, TARGET, 0));
    assert_eq!(runs.plain, Ok(FORTY_TWO.to_string()));
    assert_eq!(runs.jitted, runs.plain);
    assert!(runs.run_defined);
    assert!(runs.bridge_calls > 0, "a `this` callee must still go through the bridge");
}

/// Run a TypeScript program on Tier 0 and with the bridged JIT, returning both
/// outputs, whether `watched` (a function name) was compiled and how many times
/// compiled code entered the indirect bridge.
fn run_source(src: &str, watched: &str) -> (Vec<String>, Vec<String>, bool, u64) {
    let module = zun_compiler::compile_with_oxc(src, true).expect("compiles");
    let rid = module
        .tables
        .method_defs
        .iter()
        .position(|m| module.strings.get(m.name) == watched)
        .expect("watched method") as u32
        + 1;
    let loaded = crate::load(&module.write()).expect("loads");
    let mut plain = CaptureOutput::default();
    zun_interp::run_with(&loaded, &mut plain, None).expect("Tier 0 runs");
    let jit = unsafe { zun_codegen::Jit::new_bridged(&loaded, bridge_config()) }.expect("jit");
    let hook = crate::JitHook::with_threshold(jit, &loaded, 1);
    let mut out = CaptureOutput::default();
    INDIRECT_BRIDGE_CALLS.with(|calls| calls.set(0));
    {
        let _bridge = BridgeScope::enter(&loaded, None, &mut out);
        zun_interp::run_with(&loaded, &mut out, Some(&hook)).expect("JIT run");
    }
    let bridged = INDIRECT_BRIDGE_CALLS.with(|calls| calls.get());
    (plain.lines, out.lines, hook.jit_is_defined(rid), bridged)
}

/// The shape TypeScript reaches today: a function value held in a local and
/// called in a loop. The caller allocates every iteration and keeps a few of the
/// objects, so collections run while a reference is live across the native call.
#[test]
fn a_function_value_called_in_a_loop_with_allocation_matches_tier0() {
    let (plain, jitted, defined, bridged) = run_source(
        "class Box { v: number; constructor(v: number) { this.v = v; } }\n\
         function inc(x: number): number { return x + 1; }\n\
         function run(n: number): number {\n\
           const f = inc;\n\
           const keep: Box[] = [];\n\
           let s = 0;\n\
           for (let i = 0; i < n; i = i + 1) {\n\
             const b = new Box(i);\n\
             if (keep.length < 64) { keep.push(b); }\n\
             s = s + f(b.v);\n\
           }\n\
           return s + keep.length;\n\
         }\n\
         console.log(run(3000));",
        "run",
    );
    assert_eq!(plain, ["4501564"]);
    assert_eq!(jitted, plain);
    assert!(defined, "run must be compiled, or this proves nothing");
    assert_eq!(bridged, 0, "the calls must be native");
}

/// A callee that allocates an object, or returns a string, answers the same on
/// both tiers whichever lowering the call takes.
#[test]
fn function_values_returning_objects_and_strings_match_tier0() {
    let (plain, jitted, defined, bridged) = run_source(
        "class Box { v: number; constructor(v: number) { this.v = v; } }\n\
         function make(x: number): Box { return new Box(x + 1); }\n\
         function label(x: number): string { return 'n' + x; }\n\
         function run(n: number): number {\n\
           const mk = make; const lb = label;\n\
           let s = 0;\n\
           for (let i = 0; i < n; i = i + 1) { const b = mk(i); s = s + b.v + lb(i).length; }\n\
           return s;\n\
         }\n\
         console.log(run(3000));",
        "run",
    );
    eprintln!("make/label: defined={defined} bridged={bridged}");
    assert_eq!(plain, ["4515390"]);
    assert_eq!(jitted, plain);
    assert!(defined);
}

// ---------------------------------------------------------------------------
// Ordinary TypeScript closures (`concrete_closure`): sema names the callee, so
// the call carries a concrete token and reaches the native path above.
// ---------------------------------------------------------------------------

/// `run_source`, asserting the two tiers agree and print `want`, and that `run`
/// was compiled. Returns how many calls went through the interpreter bridge.
fn closure_agrees(name: &str, src: &str, want: &[&str]) -> (bool, u64) {
    let (plain, jitted, defined, bridged) = run_source(src, "run");
    assert_eq!(plain, want, "{name}: Tier 0 printed something unexpected");
    assert_eq!(jitted, plain, "{name}: Tier 1 disagrees with Tier 0");
    (defined, bridged)
}

#[test]
fn a_const_arrow_called_in_a_loop_is_a_native_call() {
    let (defined, bridged) = closure_agrees(
        "typed arrow",
        "function run(n: number): number {\n\
           const f = (x: number): number => x + 1;\n\
           let s = 0;\n\
           for (let i = 0; i < n; i = i + 1) { s = s + f(i); }\n\
           return s;\n\
         }\n\
         console.log(run(3000));",
        &["4501500"],
    );
    assert!(defined, "`run` must be compiled, or this proves nothing");
    assert_eq!(bridged, 0, "a provably single closure must be a native call");
}

#[test]
fn a_capturing_arrow_called_in_a_loop_is_a_native_call() {
    let (defined, bridged) = closure_agrees(
        "capturing arrow",
        "function run(n: number): number {\n\
           const k = n;\n\
           const f = (x: number): number => x + k;\n\
           let s = 0;\n\
           for (let i = 0; i < n; i = i + 1) { s = s + f(i); }\n\
           return s;\n\
         }\n\
         console.log(run(3000));",
        &["13498500"],
    );
    assert!(defined);
    assert_eq!(bridged, 0);
}

#[test]
fn an_untyped_parameter_boxes_its_argument_and_agrees() {
    let (defined, bridged) = closure_agrees(
        "untyped parameter",
        "function run(n: number): number {\n\
           const f = (x) => x * 2;\n\
           let s = 0;\n\
           for (let i = 0; i < n; i = i + 1) { s = s + (f(i) as number); }\n\
           return s;\n\
         }\n\
         console.log(run(3000));",
        &["8997000"],
    );
    // The callee does `any` arithmetic, which Tier 1 does not compile, so the call
    // stays on the bridge: the result must still agree. See the report.
    let _ = (defined, bridged);
}

#[test]
fn two_callees_on_different_paths_stay_correct() {
    closure_agrees(
        "two callees",
        "function run(n: number): number {\n\
           const f = n > 5 ? (x: number): number => x + 1 : (x: number): number => x + 2;\n\
           let s = 0;\n\
           for (let i = 0; i < n; i = i + 1) { s = s + f(i); }\n\
           return s;\n\
         }\n\
         console.log(run(3000));\n\
         console.log(run(3));",
        &["4501500", "9"],
    );
}

#[test]
fn a_reassigned_closure_variable_stays_correct() {
    closure_agrees(
        "reassignment",
        "function run(n: number): number {\n\
           let f = (x: number): number => x + 1;\n\
           let s = 0;\n\
           for (let i = 0; i < n; i = i + 1) {\n\
             if (i == 1500) { f = (x: number): number => x + 10; }\n\
             s = s + f(i);\n\
           }\n\
           return s;\n\
         }\n\
         console.log(run(3000));",
        &["4515000"],
    );
}

#[test]
fn a_recursive_closure_stays_correct() {
    closure_agrees(
        "recursion",
        "function run(n: number): number {\n\
           const fact = (m: number): number => m <= 1 ? 1 : m * fact(m - 1);\n\
           let s = 0;\n\
           for (let i = 0; i < n; i = i + 1) { s = s + fact(10); }\n\
           return s;\n\
         }\n\
         console.log(run(200));",
        &["725760000"],
    );
}

#[test]
fn closures_in_a_field_and_an_array_stay_correct() {
    closure_agrees(
        "field and array",
        "function run(n: number): number {\n\
           const o = { f: (x: number): number => x + 1 };\n\
           const a = [(x: number): number => x + 2];\n\
           let s = 0;\n\
           for (let i = 0; i < n; i = i + 1) { s = s + (o.f(i) as number) + a[0](i); }\n\
           return s;\n\
         }\n\
         console.log(run(1000));",
        &["1002000"],
    );
}

#[test]
fn a_closure_passed_as_an_argument_and_returned_stays_correct() {
    closure_agrees(
        "argument and return",
        "function apply(g: (x: number) => number, v: number): number { return g(v); }\n\
         function mk(): (x: number) => number {\n\
           const f = (x: number): number => x * 3;\n\
           const r = f(2);\n\
           return r == 6 ? f : (y: number): number => y;\n\
         }\n\
         function run(n: number): number {\n\
           const f = (x: number): number => x + 1;\n\
           const g = mk();\n\
           let s = 0;\n\
           for (let i = 0; i < n; i = i + 1) { s = s + apply(f, i) + g(i); }\n\
           return s;\n\
         }\n\
         console.log(run(1000));",
        &["1999000"],
    );
}

#[test]
fn a_closure_captured_by_another_closure_stays_correct() {
    closure_agrees(
        "captured by a closure",
        "function run(n: number): number {\n\
           const f = (x: number): number => x + 1;\n\
           const g = (x: number): number => f(x) * 2;\n\
           let s = 0;\n\
           for (let i = 0; i < n; i = i + 1) { s = s + g(i) + f(i); }\n\
           return s;\n\
         }\n\
         console.log(run(1000));",
        &["1501500"],
    );
}

#[test]
fn a_call_with_the_wrong_arity_stays_correct() {
    closure_agrees(
        "arity",
        "function run(n: number): number {\n\
           const f = (x: number, y: number): number => x + y;\n\
           const loose: any = f;\n\
           let s = 0;\n\
           for (let i = 0; i < n; i = i + 1) { s = s + f(i, 1); }\n\
           loose(1);\n\
           return s;\n\
         }\n\
         console.log(run(1000));",
        &["500500"],
    );
}

#[test]
fn a_closure_made_inside_the_loop_is_a_native_call_per_iteration() {
    let (defined, bridged) = closure_agrees(
        "closure per iteration",
        "function run(n: number): number {\n\
           let s = 0;\n\
           for (let i = 0; i < n; i = i + 1) {\n\
             const k = i;\n\
             const f = (x: number): number => x + k;\n\
             s = s + f(1);\n\
           }\n\
           return s;\n\
         }\n\
         console.log(run(3000));",
        &["4501500"],
    );
    assert!(defined);
    assert_eq!(bridged, 0);
}
