use crate::check::{
    check, check_with_externals, check_with_externals_core_gated, ExternalFunction,
};
use crate::hir;
use crate::Ty;
use zun_common::Diagnostic;
use zun_syntax::oxc::parse_subset;

fn check_src(src: &str) -> (hir::Program, Vec<Diagnostic>) {
    let mut diags = Vec::new();
    let ast = parse_subset(src, true).expect("oxc parse");
    let hir = check(src, &ast, &mut diags);
    (hir, diags)
}

fn check_ok(src: &str) -> hir::Program {
    let (hir, diags) = check_src(src);
    assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
    hir
}

/// Check with Phase 3b monomorphic specialization enabled (the compile path).
fn check_specialized_ok(src: &str) -> hir::Program {
    let mut diags = Vec::new();
    let ast = parse_subset(src, true).expect("oxc parse");
    let hir = crate::check::check_specialized(src, &ast, &mut diags);
    assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
    hir
}

fn first_error(src: &str) -> String {
    let (_, diags) = check_src(src);
    assert!(!diags.is_empty(), "expected a diagnostic");
    diags[0].message.clone()
}

#[test]
fn checks_typed_function_and_finds_main() {
    let hir = check_ok(
        "function add(a: number, b: number): number { return a + b; }\n\
             function main() { print(add(2, 3)); }",
    );
    // `add` and `main`, plus the synthetic module initializer appended last
    // for any executable module (PLAN §3.1).
    assert_eq!(hir.functions.len(), 3);
    assert_eq!(hir.main, Some(1));
    assert_eq!(hir.module_init, Some(2));
    let add = &hir.functions[0];
    assert_eq!(add.param_count, 2);
    assert_eq!(add.return_ty, Ty::F64);
}

#[test]
fn default_extended_string_import_rebinds_the_frozen_string_type() {
    let src = "import String from \"extended-string\"; function main(value: String): String { return value.toUpperCase().reverse(); }";
    let mut diagnostics = Vec::new();
    let ast = parse_subset(src, true).expect("oxc parse");
    let hir = check_with_externals(src, &ast, &mut diagnostics, &[]);
    assert!(
        diagnostics.is_empty(),
        "unexpected diagnostics: {diagnostics:?}"
    );
    assert_eq!(hir.functions[0].locals[0], Ty::String);
    assert_eq!(hir.functions[0].return_ty, Ty::String);
}

#[test]
fn rebound_string_exposes_frozen_floor_extensions() {
    let src = "import String from \"extended-string\"; function main(value: String, needle: String): boolean { let size: u64 = value.length(); let upper: String = value.toUpperCase(); let lower: String = value.toLowerCase(); let trimmed: String = value.trim(); if (size == 0) { return upper == lower; } return value.includes(needle) || trimmed == value; }";
    let mut diagnostics = Vec::new();
    let ast = parse_subset(src, true).expect("oxc parse");
    let hir = check_with_externals(src, &ast, &mut diagnostics, &[]);
    assert!(
        diagnostics.is_empty(),
        "unexpected diagnostics: {diagnostics:?}"
    );
    assert!(hir.functions.iter().any(|function| function.name == "main"));
}

#[test]
fn rejects_static_method_calls_through_instances() {
    let message = first_error(
            "class Math { static add(left: number, right: number): number { return left + right; } } function main(): number { let value = new Math(); return value.add(1.0, 2.0); }",
        );
    assert!(
        message.contains("must be called through its class"),
        "{message}"
    );
}

#[test]
fn accepts_static_fields() {
    let (_, diagnostics) = check_src(
        "class Math { static answer: number; } function main(): number { return Math.answer; }",
    );
    assert!(
        diagnostics.is_empty(),
        "unexpected diagnostics: {diagnostics:?}"
    );
}

#[test]
fn rejects_private_field_access_from_a_derived_type() {
    let (_, diagnostics) = check_src(
            "class Base { #value: number; } class Derived extends Base { read(): number { return this.#value; } } function main(): number { return 0.0; }",
        );
    assert!(
        diagnostics
            .iter()
            .any(|diagnostic| diagnostic.message.contains("private field")),
        "expected private-field diagnostic, got {diagnostics:?}"
    );
}

#[test]
fn async_source_with_await_builds_a_state_machine_plan() {
    let (hir, diagnostics) =
        check_src("async function main(): Promise { let p = new Promise((res: any) => {}); await p; return p; }");
    assert!(
        diagnostics.is_empty(),
        "unexpected diagnostics: {diagnostics:?}"
    );
    assert_eq!(hir.functions[0].async_plan.as_ref().unwrap().await_count, 1);
}

#[test]
fn async_without_await_uses_the_synchronous_promise_path() {
    let hir = check_ok("async function main(): Promise { return new Promise((res: any) => {}); }");
    assert!(hir.functions[0].is_async);
    assert_eq!(hir.functions[0].async_plan.as_ref().unwrap().await_count, 0);
}

#[test]
fn import_call_is_a_promise_and_counts_as_no_await_by_itself() {
    let hir = check_ok("async function main(): Promise { return import(\"lib\"); }");
    assert_eq!(hir.functions[0].async_plan.as_ref().unwrap().await_count, 0);
}

#[test]
fn import_call_requires_a_string_specifier() {
    let message = first_error("async function main(): Promise { return import(1); }");
    assert!(message.contains("specifier must be a string"), "{message}");
}

#[test]
fn async_functions_require_a_promise_return_type() {
    let message = first_error("async function main(): int { return 1; }");
    assert!(message.contains("Promise return type"), "{message}");
}

#[test]
fn async_plan_counts_await_states_before_lowering() {
    let (hir, diagnostics) = check_src(
            "async function main(): Promise { let first = await new Promise((res: any) => {}); let second = await new Promise((res: any) => {}); return new Promise((res: any) => {}); }",
        );
    assert!(
        diagnostics.is_empty(),
        "unexpected diagnostics: {diagnostics:?}"
    );
    let plan = hir.functions[0].async_plan.as_ref().expect("async plan");
    assert_eq!(plan.await_count, 2);
    assert_eq!(plan.state_count, 3);
    assert_eq!(plan.hoisted_locals, vec![0, 1]);
}

#[test]
fn generator_plan_counts_yields_and_hoists_locals() {
    let (hir, diagnostics) = check_src(
        "function* main(): int { let value: int = 1; yield value; yield value + 1; return value; }",
    );
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    let plan = hir.functions[0]
        .generator_plan
        .as_ref()
        .expect("generator plan");
    assert_eq!(plan.yield_count, 2);
    assert_eq!(plan.state_count, 3);
    assert_eq!(plan.hoisted_locals, vec![0]);
}

#[test]
fn async_await_is_rejected_inside_handlers() {
    // Async functions are coroutines now, so `await` is valid inside catch and
    // finally handlers (it used to be rejected).
    check_ok(
            "async function main(): Promise { try { return new Promise((res: any) => {}); } catch (e: any) { await new Promise((res: any) => {}); return new Promise((res: any) => {}); } }",
        );
    check_ok(
            "async function main(): Promise { try { return new Promise((res: any) => {}); } finally { await new Promise((res: any) => {}); } }",
        );
}

#[test]
fn yield_is_rejected_outside_generator_functions() {
    // OXC, the single front-end, rejects a `yield` outside a generator body at
    // parse time, so the error surfaces as a parse diagnostic rather than a
    // checker one.
    let errors = parse_subset("function main(): int { return yield 1; }", true)
        .expect_err("yield outside a generator must be rejected");
    assert!(
        errors.iter().any(|message| message.contains("yield")),
        "{errors:?}"
    );
}

#[test]
fn generator_declarations_are_accepted_by_the_checker() {
    let (_, diagnostics) = check_src("function* main(): int { yield 1; return 0; }");
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
}

#[test]
fn generator_call_lowers_to_iterator_creation() {
    let (hir, diagnostics) = check_src(
        "function* values(): int { yield 1; return 0; } function main(): any { return values(); }",
    );
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    assert!(matches!(
        hir.functions[1].body.last(),
        Some(hir::Stmt::Return(Some(expr)))
            if matches!(expr.kind, hir::ExprKind::GeneratorCall { .. })
    ));
}

#[test]
fn await_requires_a_promise_operand() {
    // `await` accepts any operand (a non-Promise resumes on the next tick), so
    // `await 1` type-checks; the result type is `any`.
    check_ok("async function main(): Promise { await 1; return new Promise((res: any) => {}); }");
}

#[test]
fn let_infers_type_from_initializer() {
    let hir = check_ok("function f() { let x = 1; let s = \"hi\"; }");
    assert_eq!(hir.functions[0].locals, vec![Ty::F64, Ty::String]);
}

#[test]
fn shadowing_gets_a_fresh_slot() {
    let hir = check_ok("function f() { let x = 1; if (x > 0) { let x = \"inner\"; print(x); } }");
    assert_eq!(hir.functions[0].locals, vec![Ty::F64, Ty::String]);
}

#[test]
fn forward_calls_resolve() {
    check_ok("function main() { helper(); } function helper() {}");
}

#[test]
fn plus_concatenates_strings() {
    let hir = check_ok("function f(): string { return \"a\" + \"b\"; }");
    assert_eq!(hir.functions[0].return_ty, Ty::String);
}

#[test]
fn string_plus_number_is_concatenation_not_an_error() {
    // JS/TS `+` concatenates when either operand is a string: `1 + "a"`
    // coerces the number and yields a string, so it compiles cleanly.
    check_ok("function f() { let x = 1 + \"a\"; }");
}

#[test]
fn closure_rest_parameters_are_accepted() {
    check_ok("function main() { let collect = function(...values: any) { return values; }; }");
}

#[test]
fn condition_accepts_any_truthy_value() {
    // JS evaluates any value for truthiness; a numeric condition is valid
    // and coerced by the branch opcodes at run time.
    check_ok("function f() { if (1) {} }");
}

#[test]
fn unknown_variable_diagnoses() {
    // An undeclared identifier is a run-time ReferenceError (it may sit in dead
    // code), so it type-checks and lowers to a dynamic global read.
    check_ok("function f() { print(y); }");
}

#[test]
fn wrong_argument_type_diagnoses() {
    let msg = first_error("function g(n: number) {} function f() { g(\"s\"); }");
    assert!(msg.contains("does not match"), "{msg}");
}

#[test]
fn wrong_return_type_diagnoses() {
    assert!(first_error("function f(): number { return \"s\"; }").contains("does not match"));
}

#[test]
fn default_parameter_type_is_checked() {
    let msg = first_error("function f(value: number = \"bad\"): number { return value; }");
    assert!(msg.contains("default expression type"), "{msg}");
}

#[test]
fn a_parameter_may_follow_a_default_parameter() {
    check_ok("function f(first: number = 1.0, second: number): number { return second; }");
}

#[test]
fn a_spread_the_typed_lowering_rejects_is_called_by_value() {
    check_ok("function main() { let xs: any[] = [1, 2]; Math.max(...xs, 3); }");
}

#[test]
fn inner_scope_names_do_not_leak() {
    // `inner` is out of scope after the block: the read no longer binds the
    // local (a fresh slot is not allocated for it) and becomes a run-time
    // global read (ReferenceError) instead of a compile error.
    let hir = check_ok("function f(x: boolean) { if (x) { let inner = 1; } print(inner); }");
    assert_eq!(hir.functions[0].locals, vec![Ty::Boolean, Ty::F64]);
}

#[test]
fn class_fields_and_new_check() {
    let hir = check_ok(
        "class Point { x: number; y: number; }\n\
             function main() { let p = new Point(1, 2); print(p.x); }",
    );
    assert_eq!(hir.classes.len(), 1);
    assert_eq!(hir.classes[0].fields.len(), 2);
}

#[test]
fn field_type_flows_through_access() {
    // `p.x` is a number, so it can feed arithmetic.
    check_ok(
        "class Box { v: number; }\n\
             function main() { let b = new Box(3); let y = b.v + 1; print(y); }",
    );
}

#[test]
fn unknown_field_diagnoses() {
    let msg = first_error(
        "class Point { x: number; }\n\
             function main() { let p = new Point(1); print(p.z); }",
    );
    assert!(msg.contains("no field"), "{msg}");
}

#[test]
fn field_assignment_type_checked() {
    let msg = first_error(
        "class Box { v: number; }\n\
             function main() { let b = new Box(1); b.v = \"s\"; }",
    );
    assert!(msg.contains("cannot assign"), "{msg}");
}

#[test]
fn methods_check_and_this_resolves_fields() {
    let hir = check_ok(
        "class Counter {\n\
                n: number;\n\
                inc() { this.n = this.n + 1; }\n\
                get(): number { return this.n; }\n\
             }\n\
             function main() {\n\
                let c = new Counter(0);\n\
                c.inc(); c.inc();\n\
                print(c.get());\n\
             }",
    );
    // 1 top-level function + 2 methods + the synthetic module initializer
    // appended last for any executable module (PLAN §3.1).
    assert_eq!(hir.functions.len(), 4);
    assert_eq!(hir.module_init, Some(3));
}

#[test]
fn method_with_params_checks_arity() {
    let msg = first_error(
        "class Adder { base: number; add(x: number): number { return this.base + x; } }\n\
             function main() { let a = new Adder(10); print(a.add()); }",
    );
    assert!(msg.contains("argument(s)"), "{msg}");
}

#[test]
fn unknown_method_diagnoses() {
    let msg = first_error(
        "class C { x: number; }\n\
             function main() { let c = new C(1); c.nope(); }",
    );
    assert!(msg.contains("no method"), "{msg}");
}

#[test]
fn inherited_fields_and_methods_resolve() {
    check_ok(
        "class Animal { legs: number; describe(): number { return this.legs; } }\n\
             class Dog extends Animal { tailLen: number; }\n\
             function main() {\n\
                let d = new Dog(4, 20);\n\
                print(d.describe());\n\
                print(d.tailLen);\n\
             }",
    );
}

#[test]
fn subclass_is_assignable_to_base() {
    check_ok(
        "class Shape { sides: number; }\n\
             class Square extends Shape { size: number; }\n\
             function area(s: Shape): number { return s.sides; }\n\
             function main() { let sq = new Square(4, 10); print(area(sq)); }",
    );
}

#[test]
fn base_is_not_assignable_to_subclass() {
    let msg = first_error(
        "class Shape { sides: number; }\n\
             class Square extends Shape { size: number; }\n\
             function f(sq: Square) {}\n\
             function main() { let s = new Shape(4); f(s); }",
    );
    assert!(msg.contains("does not match"), "{msg}");
}

#[test]
fn unknown_base_class_diagnoses() {
    let msg = first_error("class Dog extends Missing { n: number; }");
    assert!(msg.contains("unknown base class"), "{msg}");
}

#[test]
fn class_typed_field_references_another_class() {
    check_ok(
        "class Inner { n: number; }\n\
             class Outer { inner: Inner; }\n\
             function main() { let i = new Inner(5); let o = new Outer(i); print(o.inner.n); }",
    );
}

#[test]
fn int_and_float_are_distinct() {
    let hir = check_ok("function main() { let a: int = 1; let b: float = 1.0; let c = 2; }");
    // a:int, b:float(Number), c defaults to Number.
    assert_eq!(hir.functions[0].locals, vec![Ty::INT, Ty::F64, Ty::F64]);
}

#[test]
fn int_arithmetic_stays_int() {
    let hir = check_ok("function f(): int { let x: int = 10; return x * 2 + 5; }");
    assert_eq!(hir.functions[0].return_ty, Ty::INT);
}

#[test]
fn mixing_int_and_float_is_an_error() {
    let msg = first_error("function f() { let x: int = 1; let y: float = 2.0; let z = x + y; }");
    assert!(
        msg.contains("cannot add") || msg.contains("matching"),
        "{msg}"
    );
}

#[test]
fn non_integral_literal_not_coerced_to_int() {
    let msg = first_error("function f() { let x: int = 1.5; }");
    assert!(msg.contains("does not match"), "{msg}");
}

#[test]
fn int_param_accepts_integer_literal() {
    check_ok(
        "function inc(n: int): int { return n + 1; }\n\
             function main() { print(inc(41)); }",
    );
}

#[test]
fn any_is_an_explicit_dynamic_type() {
    let hir = check_ok("function identity(value: any): any { return value; }");
    assert_eq!(hir.functions[0].param_count, 1);
    assert_eq!(hir.functions[0].return_ty, Ty::Any);
}

#[test]
fn any_can_be_explicitly_converted_to_string() {
    let hir = check_ok(
        "function main(): string { let value: any = box_any(1); return value as string; }",
    );
    assert_eq!(hir.functions[0].return_ty, Ty::String);
}

#[test]
fn array_is_a_managed_core_type() {
    let hir = check_ok("function identity(values: Array): Array { return values; }");
    assert_eq!(hir.functions[0].locals, vec![Ty::Array]);
    assert_eq!(hir.functions[0].return_ty, Ty::Array);
}

#[test]
fn array_constructor_checks_integer_length() {
    let hir = check_ok("function main(): Array { return new Array(2); }");
    assert_eq!(hir.functions[0].return_ty, Ty::Array);
}

#[test]
fn rejects_incompatible_named_function_callback() {
    let msg = first_error(
        "function takes_text(value: string): number { return 1.0; }\n\
             function apply(f: takes_text, value: number): number { return f(value); }",
    );
    assert!(msg.contains("does not match"), "{msg}");
}

#[test]
fn rejects_named_function_callback_with_incompatible_return() {
    let msg = first_error(
        "function returns_text(value: number): string { return \"value\"; }\n\
             function apply(f: returns_text, value: number): number { return f(value); }",
    );
    assert!(
        msg.contains("return type") || msg.contains("does not match"),
        "{msg}"
    );
}

#[test]
fn any_arithmetic_is_allowed_and_coerces_at_runtime() {
    // JS/TS: a dynamic (`any`) operand participates in arithmetic (coerced
    // at run time), yielding `any`. It is no longer a static error.
    check_ok("function f(value: any) { let result = value - 1; }");
}

#[test]
fn dynamic_property_builtins_are_type_checked() {
    let hir = check_ok(
        "function main(): any {\n\
                let object = dynamic_new();\n\
                dynamic_set(object, \"answer\", box_any(41));\n\
                return dynamic_get(object, \"answer\");\n\
             }",
    );
    assert_eq!(hir.functions[0].return_ty, Ty::Any);
    assert_eq!(hir.functions[0].locals, vec![Ty::DynamicObject]);
}

#[test]
fn checks_external_function_call_from_linker_signature() {
    let source = "import { answer } from \"core\"; function main(): int { return answer(41); }";
    let mut diagnostics = Vec::new();
    let ast = parse_subset(source, true).expect("oxc parse");
    let hir = check_with_externals(
        source,
        &ast,
        &mut diagnostics,
        &[ExternalFunction {
            module: "core".into(),
            name: "answer".into(),
            params: vec![Ty::INT],
            return_ty: Ty::INT,
        }],
    );
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    let hir::Stmt::Return(Some(expr)) = &hir.functions[0].body[0] else {
        panic!("expected return statement")
    };
    assert!(matches!(
        expr.kind,
        hir::ExprKind::ExternalCall { ref module, ref name, .. }
            if module == "core" && name == "answer"
    ));
    assert_eq!(expr.ty, Ty::INT);
}

#[test]
fn oxc_array_expression_lowers_to_an_array_literal() {
    let source = "function main() { let a = [1, 2, 3]; }";
    let ast = parse_subset(source, true).unwrap();
    let mut diagnostics = Vec::new();
    let hir = check(source, &ast, &mut diagnostics);
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    let hir::Stmt::Let { init, .. } = &hir.functions[0].body[0] else {
        panic!("expected let statement");
    };
    assert_eq!(init.ty, Ty::Array);
    assert!(matches!(
        &init.kind,
        hir::ExprKind::ArrayLiteral { elements } if elements.len() == 3
    ));
}

#[test]
fn oxc_array_spread_and_holes_now_parse() {
    use zun_syntax::ast::{ArrayElement, Expr, Stmt};
    let program = parse_subset(
        "function main() { let b = [0]; let a = [...b, , 3]; }",
        true,
    )
    .expect("spread and holes parse");
    let Stmt::Let {
        init: Expr::ArrayLiteral { elements, .. },
        ..
    } = &program.functions[0].body.statements[1]
    else {
        panic!("expected array literal");
    };
    assert_eq!(elements.len(), 3);
    assert!(matches!(elements[0], ArrayElement::Spread(_)));
    assert!(matches!(elements[1], ArrayElement::Hole));
    assert!(matches!(elements[2], ArrayElement::Expr(_)));
}

#[test]
fn namespace_import_member_call_lowers_to_static_native_call() {
    let source =
        "import { math } from 'zun:core'; function main(): number { return math.sqrt(9.0); }";
    let mut diagnostics = Vec::new();
    let ast = parse_subset(source, true).unwrap();
    let hir = check_with_externals(source, &ast, &mut diagnostics, &[]);
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    let hir::Stmt::Return(Some(expr)) = &hir.functions[0].body[0] else {
        panic!("expected return statement")
    };
    assert!(
        matches!(expr.kind, hir::ExprKind::CallBuiltin { id, .. } if id == zun_natives::resolve("math", "sqrt").unwrap().0)
    );
    assert_eq!(expr.ty, Ty::F64);
}

#[test]
fn namespace_import_member_call_lowers_to_static_external_call() {
    let source = "import * as math from 'pkg'; function main(): int { return math.answer(41); }";
    let mut diagnostics = Vec::new();
    let ast = parse_subset(source, true).unwrap();
    let hir = check_with_externals(
        source,
        &ast,
        &mut diagnostics,
        &[ExternalFunction {
            module: "pkg".into(),
            name: "answer".into(),
            params: vec![Ty::INT],
            return_ty: Ty::INT,
        }],
    );
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    let hir::Stmt::Return(Some(expr)) = &hir.functions[0].body[0] else {
        panic!("expected return statement")
    };
    assert!(
        matches!(expr.kind, hir::ExprKind::ExternalCall { ref module, ref name, .. } if module == "pkg" && name == "answer")
    );
}

#[test]
fn computed_literal_field_uses_the_frozen_instance_slot() {
    let hir = check_ok(
        r#"class Point { x: int; } function main(): int { let p = new Point(7); return p["x"]; }"#,
    );
    let hir::Stmt::Return(Some(expr)) = &hir.functions[0].body[1] else {
        panic!("expected return statement")
    };
    assert!(matches!(expr.kind, hir::ExprKind::FieldGet { .. }));
    assert_eq!(expr.ty, Ty::INT);
}

#[test]
fn computed_any_member_uses_dynamic_value_lookup() {
    let hir = check_ok(
        r#"function main(): any { let object = dynamic_new(); let key = "x"; return object[key]; }"#,
    );
    let hir::Stmt::Return(Some(expr)) = &hir.functions[0].body[2] else {
        panic!("expected return statement")
    };
    assert!(matches!(expr.kind, hir::ExprKind::DynamicGetValue { .. }));
}

#[test]
fn initialized_class_field_fills_an_omitted_constructor_slot() {
    let source = "class Point { x: number = 5; } function main(): number { return new Point().x; }";
    let mut diagnostics = Vec::new();
    let ast = parse_subset(source, true).unwrap();
    let hir = check_with_externals(source, &ast, &mut diagnostics, &[]);
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    let hir::Stmt::Return(Some(expr)) = &hir.functions[0].body[0] else {
        panic!("expected return statement")
    };
    let hir::ExprKind::FieldGet { object, .. } = &expr.kind else {
        panic!("expected field access")
    };
    assert!(matches!(object.kind, hir::ExprKind::New { ref args, .. } if args.len() == 1));
}

#[test]
fn error_does_not_cascade() {
    // The bad initializer is reported once; the addition that uses `x` must
    // not pile on extra diagnostics.
    let (_, diags) = check_src("function f() { let x: number = \"s\"; let z = x + 1; }");
    assert_eq!(diags.len(), 1, "{diags:?}");
}

#[test]
fn core_import_is_gated_for_untrusted_libraries() {
    let src = "import { eprintln } from \"zun:core\";\nfunction main(): void { eprintln(\"x\"); }";
    let ast = parse_subset(src, true).expect("oxc parse");

    // Allowed (internal/module code): no diagnostic.
    let mut ok = Vec::new();
    let _ = check_with_externals_core_gated(src, &ast, &mut ok, &[], true);
    assert!(
        ok.is_empty(),
        "core import should be allowed when gated open: {ok:?}"
    );

    // Denied (untrusted library): a diagnostic naming zun:core.
    let mut denied = Vec::new();
    let _ = check_with_externals_core_gated(src, &ast, &mut denied, &[], false);
    assert!(
        denied
            .iter()
            .any(|d| d.message.contains("zun:core") && d.message.contains("not permitted")),
        "core import should be rejected when gated closed: {denied:?}"
    );
}

#[test]
fn extern_method_requires_an_explicit_intrinsic_binding() {
    let (_, diagnostics) =
        check_src("class Service { extern missing(): int; }\nfunction main(): int { return 0; }");
    assert!(
        diagnostics.iter().any(|diagnostic| diagnostic
            .message
            .contains("must be bound to an imported intrinsic")),
        "{diagnostics:?}"
    );
}

#[test]
fn typed_array_single_any_arg_is_checked_once() {
    // Regression: `new <TypedArray>(x)` with a single non-numeric, non-array
    // (`any`-typed) argument must check that argument exactly once. The
    // single-arg numeric/array probe falls through for such an argument, and
    // the arg must NOT be re-checked by the tracking-view path. `take()` with a
    // missing argument emits one arg-count diagnostic per check, so a second
    // check would double it.
    let src = "function take(flag: int): any { return flag; } \
               function main(): void { let v: any = new Uint8Array(take()); }";
    let (_, diags) = check_src(src);
    let arg_count_errors = diags
        .iter()
        .filter(|d| d.message.contains("expects 1 to 1 argument"))
        .count();
    assert_eq!(
        arg_count_errors, 1,
        "the single argument must be checked exactly once: {diags:?}"
    );
}

/// Collect every direct-call target index found anywhere in a function body.
fn call_targets(stmts: &[hir::Stmt], out: &mut Vec<hir::FuncIndex>) {
    fn expr(e: &hir::Expr, out: &mut Vec<hir::FuncIndex>) {
        use hir::ExprKind::*;
        match &e.kind {
            Call { func, args } => {
                out.push(*func);
                for a in args {
                    expr(a, out);
                }
            }
            Binary { lhs, rhs, .. } => {
                expr(lhs, out);
                expr(rhs, out);
            }
            CallBuiltin { args, .. } => {
                for a in args {
                    expr(a, out);
                }
            }
            Sequence { effect, value } => {
                expr(effect, out);
                expr(value, out);
            }
            Convert { value } | BoxAny { value } | Assign { value, .. } => expr(value, out),
            Unary { operand, .. } => expr(operand, out),
            _ => {}
        }
    }
    fn stmt(s: &hir::Stmt, out: &mut Vec<hir::FuncIndex>) {
        match s {
            hir::Stmt::Let { init, .. } | hir::Stmt::BoxedLet { init, .. } => expr(init, out),
            hir::Stmt::Expr(e) => expr(e, out),
            hir::Stmt::Return(Some(e)) | hir::Stmt::Throw(e) => expr(e, out),
            hir::Stmt::Group(ss) => ss.iter().for_each(|s| stmt(s, out)),
            hir::Stmt::If {
                cond,
                then_body,
                else_body,
            } => {
                expr(cond, out);
                call_targets(then_body, out);
                call_targets(else_body, out);
            }
            hir::Stmt::While { cond, body } | hir::Stmt::DoWhile { body, cond } => {
                expr(cond, out);
                call_targets(body, out);
            }
            _ => {}
        }
    }
    for s in stmts {
        stmt(s, out);
    }
}

#[test]
fn emits_and_routes_a_monomorphic_specialization() {
    // `sq` has an `any` parameter but a concrete (`number`) return and is only
    // ever called with `number` arguments, so Phase 3b must synthesize a typed
    // `sq$mono$number` specialization and route both call sites to it, while the
    // generic `sq` stays present and unchanged (param still `any`).
    let hir = check_specialized_ok(
        "function sq(x: any): number { return x * x; } \
         function main(): void { const a = 2; print(sq(a)); print(sq(3)); }",
    );

    let generic = hir
        .functions
        .iter()
        .position(|f| f.name == "sq")
        .expect("generic sq present");
    assert_eq!(
        hir.functions[generic].locals[0],
        Ty::Any,
        "generic stays `any`"
    );

    let spec = hir
        .functions
        .iter()
        .position(|f| f.name == "sq$mono$number")
        .expect("specialization emitted");
    assert_eq!(
        hir.functions[spec].locals[0],
        Ty::F64,
        "specialized param is number"
    );
    assert_eq!(hir.functions[spec].return_ty, Ty::F64);

    // The caller (`main`) must target the specialization, never the generic.
    let main = hir.main.expect("main present") as usize;
    let mut targets = Vec::new();
    call_targets(&hir.functions[main].body, &mut targets);
    // The routed call may then be consumed by tiny-function inlining. The
    // specialization's presence is asserted above; its use is asserted below as
    // the absence of the generic, which is the property that matters: a typed
    // site must never pay the `any` path, called or inlined.
    assert!(
        !targets.contains(&(generic as hir::FuncIndex)),
        "no call site still targets the generic: {targets:?}",
    );
}

#[test]
fn emits_an_any_return_specialization_with_a_reboxed_return() {
    // `id` has an `any` parameter and an inferred `any` return, and is only ever
    // called with a `number`. Phase 3 widening must emit a typed `id$mono$number`
    // whose parameter is `number` but whose return keeps the generic's `any`
    // ABI. The generic (an `any` parameter) hands the caller a boxed `Any`; the
    // typed specialization computes a raw `f64`, so the re-box wraps the return
    // in `BoxAny`, reproducing the byte-identical `Any` the generic returns.
    //
    // (An arithmetic body such as `x * 2` does *not* exercise the re-box: a
    // dynamic multiply already yields a raw `f64` in both the generic and the
    // specialization, so the representations match without boxing. Returning the
    // dynamic parameter itself is the case that genuinely differs.)
    let hir = check_specialized_ok(
        "function id(x) { return x; } \
         function main(): void { print(id(3)); }",
    );

    let spec = hir
        .functions
        .iter()
        .find(|f| f.name == "id$mono$number")
        .expect("any-return specialization emitted");
    assert_eq!(spec.locals[0], Ty::F64, "specialized param is number");
    assert_eq!(
        spec.return_ty,
        Ty::Any,
        "specialization keeps the generic's `any` return ABI",
    );

    // The single return must hand back a boxed `Any` (an f64 wrapped in
    // `BoxAny`), exactly the representation the generic's dynamic body produces.
    let hir::Stmt::Return(Some(value)) = spec
        .body
        .iter()
        .rev()
        .find(|s| matches!(s, hir::Stmt::Return(_)))
        .expect("specialization returns a value")
    else {
        unreachable!()
    };
    assert_eq!(value.ty, Ty::Any, "the returned value is boxed to `Any`");
    let hir::ExprKind::BoxAny { value: inner } = &value.kind else {
        panic!(
            "expected the return to be re-boxed via BoxAny, got {:?}",
            value.kind
        );
    };
    assert_eq!(inner.ty, Ty::F64, "the boxed concrete result is an f64");
}

#[test]
fn does_not_specialize_a_polymorphic_function() {
    // Disagreeing call sites keep the function generic: no specialization.
    let hir = check_specialized_ok(
        "function echo(x: any): any { return x; } \
         function main(): void { print(echo(1)); print(echo(\"s\")); }",
    );
    assert!(
        hir.functions.iter().all(|f| !f.name.contains("$mono$")),
        "a polymorphic function must not be specialized",
    );
}

// ----------------------------------------------------------------------------
// Phase 3 partial specialization (ZUN_PARTIAL_SPEC / check_specialized_partial)
// ----------------------------------------------------------------------------

/// Check with partial specialization forced on (deterministic, env-independent).
fn check_specialized_partial_ok(src: &str) -> hir::Program {
    let mut diags = Vec::new();
    let ast = parse_subset(src, true).expect("oxc parse");
    let hir = crate::check::check_specialized_partial(src, &ast, &mut diags);
    assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
    hir
}

/// Whether any function in the program is a `$mono$` specialization of `name`.
fn has_specialization_of(hir: &hir::Program, name: &str) -> bool {
    let prefix = format!("{name}$mono$");
    hir.functions.iter().any(|f| f.name.starts_with(&prefix))
}

#[test]
fn partial_off_by_default_keeps_a_mixed_any_function_generic() {
    // `g` is called once with a concrete `number` and once with an `any`. With
    // partial specialization OFF (the default compile path), the single `any`
    // site bails the whole function (BailReason::AnyArgument): no twin.
    let hir = check_specialized_ok(
        "function g(x: any): number { return x + 1; } \
         function main(): void { const a = 2; print(g(a)); const d: any = a; print(g(d)); }",
    );
    assert!(
        !has_specialization_of(&hir, "g"),
        "with the flag off, a mixed any/concrete function must stay generic",
    );
}

#[test]
fn partial_specializes_a_mixed_any_function_and_routes_only_concrete_sites() {
    // Same source, partial ON: `g` is specialized at `number`, the concrete
    // site `g(a)` routes to the typed twin, and the `any` site `g(d)` keeps
    // calling the generic fallback. This is the core of "any becomes the
    // expensive exception": the dynamic caller pays, the typed caller does not.
    let hir = check_specialized_partial_ok(
        "function g(x: any): number { return x + 1; } \
         function main(): void { const a = 2; print(g(a)); const d: any = a; print(g(d)); }",
    );

    let generic = hir
        .functions
        .iter()
        .position(|f| f.name == "g")
        .expect("generic g present");
    assert_eq!(
        hir.functions[generic].locals[0],
        Ty::Any,
        "generic stays `any`",
    );

    let spec = hir
        .functions
        .iter()
        .position(|f| f.name == "g$mono$number")
        .expect("partial specialization emitted");
    assert_eq!(
        hir.functions[spec].locals[0],
        Ty::F64,
        "typed twin is number"
    );

    let main = hir.main.expect("main present") as usize;
    let mut targets = Vec::new();
    call_targets(&hir.functions[main].body, &mut targets);
    // Tiny-function inlining may consume the routed call to the twin, so the
    // property checked is sharper than "routes to the twin": the generic is
    // reached exactly once, by the `any` site, and never by the concrete one.
    assert_eq!(
        targets.iter().filter(|t| **t == generic as hir::FuncIndex).count(),
        1,
        "only the `any` site reaches the generic: {targets:?}",
    );
}

// Negative soundness gates: even with partial ON, a function that is unsafe to
// specialize statically must stay generic (no `$mono$` twin). Each mixes a
// concrete site with an `any` site so that, absent the soundness bail, partial
// would otherwise specialize it.

#[test]
fn partial_does_not_specialize_a_function_read_as_a_value() {
    let hir = check_specialized_partial_ok(
        "function f(x: any): number { return x + 1; } \
         function sink(cb: any): void { } \
         function main(): void { const a = 2; sink(f); print(f(a)); const d: any = a; print(f(d)); }",
    );
    assert!(
        !has_specialization_of(&hir, "f"),
        "a function whose value is read must stay generic (dynamic callee possible)",
    );
}

#[test]
fn partial_does_not_specialize_a_function_captured_by_a_closure() {
    let hir = check_specialized_partial_ok(
        "function f(x: any): number { return x + 1; } \
         function main(): void { const a = 2; const grab = () => f; print(f(a)); const d: any = a; print(f(d)); }",
    );
    assert!(
        !has_specialization_of(&hir, "f"),
        "a function captured by a closure must stay generic",
    );
}

#[test]
fn partial_cannot_reach_a_reassigned_function_declaration() {
    // Reassignment hazard, discharged at the root: a top-level `function`
    // declaration is not an assignable binding in this subset, so reassigning it
    // is a hard compile error. The dynamic-callee hazard therefore cannot arise
    // for a specialization candidate (only `function` declarations are ever
    // candidates). We assert the reassignment is rejected.
    let (_, diags) = check_src(
        "function f(x: any): number { return x + 1; } \
         function other(x: any): number { return x; } \
         function reset(): void { f = other; } \
         function main(): void { const a = 2; print(f(a)); reset(); }",
    );
    assert!(
        diags
            .iter()
            .any(|d| d.message.contains("`f`") || d.message.contains("assign")),
        "reassigning a function declaration must be a compile error: {diags:?}",
    );
}

#[test]
fn partial_does_not_specialize_a_function_that_uses_eval() {
    // `new Function(...)` is runtime code generation. Re-checking the body under
    // the concrete signature re-introduces a codegen site, which the emission
    // gate (try_specialize) detects and rolls back: the function stays generic.
    let hir = check_specialized_partial_ok(
        "function f(x: any): number { const g = new Function(\"return 1\"); return x + 1; } \
         function main(): void { const a = 2; print(f(a)); const d: any = a; print(f(d)); }",
    );
    assert!(
        !has_specialization_of(&hir, "f"),
        "a function using eval/new Function must stay generic",
    );
}

#[test]
fn partial_does_not_specialize_a_function_that_dynamically_imports() {
    // A dynamic `import()` in the body is a DynamicCodegen bail at analysis time,
    // so the function is never even a candidate.
    let hir = check_specialized_partial_ok(
        "function f(x: any): number { import(\"m\"); return x + 1; } \
         function main(): void { const a = 2; print(f(a)); const d: any = a; print(f(d)); }",
    );
    assert!(
        !has_specialization_of(&hir, "f"),
        "a function performing a dynamic import must stay generic",
    );
}

#[test]
fn partial_does_not_specialize_a_function_with_a_default_parameter() {
    let hir = check_specialized_partial_ok(
        "function f(x: any = 5): number { return x + 1; } \
         function main(): void { const a = 2; print(f(a)); const d: any = a; print(f(d)); }",
    );
    assert!(
        !has_specialization_of(&hir, "f"),
        "a function with a default/spread/rest parameter must stay generic",
    );
}

#[test]
fn same_named_classes_in_different_scopes_keep_their_display_name() {
    let hir = check_ok(
        "function f(): number { class Box { v = 1; } return new Box().v; }\n\
         function g(): number { class Box { v = 2; } return new Box().v; }\n\
         const A = class Inner { static n(): string { return Inner.name; } };\n\
         const B = class Inner { static n(): string { return Inner.name; } };\n\
         const anon1 = new (class { x = 1; })();\n\
         const anon2 = new (class { x = 2; })();\n",
    );
    let named = |name: &str| hir.classes.iter().filter(|class| class.name == name).count();
    assert_eq!(named("Box"), 2);
    assert_eq!(named("Inner"), 2);
    assert_eq!(named(""), 2);
}

#[test]
fn same_named_classes_in_one_scope_are_still_a_duplicate() {
    let message = first_error("class A {}\nclass A {}\nfunction main(): void {}\n");
    assert!(message.contains("duplicate class"), "{message}");
}

#[test]
fn closure_in_a_initializer_captures_the_variable_being_declared() {
    // `const req = get(..., () => ... req ...)`: the callback runs after the
    // initializer completes, so it must capture `req` (by cell), not resolve it
    // as an undeclared global.
    let hir = check_ok(
        "function get(cb: any): any { return cb; } \
         function f(): void { const req: any = get(() => { print(req); }); }",
    );
    let captured = hir
        .closures
        .iter()
        .any(|closure| closure.captures.iter().any(|capture| capture.name == "req"
            && capture.mode == hir::CaptureMode::ByCell));
    assert!(captured, "the closure must capture `req` by cell");
}

#[test]
fn closure_nested_in_a_callback_captures_the_callbacks_const() {
    let hir = check_ok(
        "function later(cb: any): void { cb(); } \
         function outer(cb: any): void { cb(1); } \
         function f(): void { outer((x: any) => { const r: any = { n: x }; later(() => { print(r); }); }); }",
    );
    let captured = hir
        .closures
        .iter()
        .any(|closure| closure.captures.iter().any(|capture| capture.name == "r"));
    assert!(captured, "the inner closure must capture `r`");
}

fn has_cell_capture(hir: &hir::Program, name: &str) -> bool {
    hir.closures.iter().any(|closure| {
        closure
            .captures
            .iter()
            .any(|capture| capture.name == name && capture.mode == hir::CaptureMode::ByCell)
    })
}

#[test]
fn name_only_in_a_string_comment_or_property_does_not_take_the_cell_path() {
    let hir = check_ok(
        "function get(cb: any): any { return cb; } \
         function f(): void { \
           const req: any = get(() => { /* req */ print(\"req\"); const o: any = {}; print(o.req); }); \
         }",
    );
    assert!(!has_cell_capture(&hir, "req"), "no closure may capture `req`");
}

#[test]
fn shadowing_parameter_does_not_take_the_cell_path() {
    let hir = check_ok(
        "function get(cb: any): any { return cb; } \
         function f(): void { const req: any = get((req: any) => { print(req); }); }",
    );
    assert!(!has_cell_capture(&hir, "req"), "a shadowing parameter must not capture");
}

#[test]
fn annotated_class_instance_keeps_its_type_on_the_cell_path() {
    let hir = check_ok(
        "class Server { id: number = 1; } \
         function make(cb: any): Server { return new Server(); } \
         function f(): void { const s: Server = make(() => { print(s.id); }); print(s.id); }",
    );
    assert!(has_cell_capture(&hir, "s"));
    let closure = hir
        .closures
        .iter()
        .find(|c| c.captures.iter().any(|capture| capture.name == "s"))
        .unwrap();
    assert!(matches!(
        closure.captures.iter().find(|c| c.name == "s").unwrap().ty,
        Ty::Instance(_)
    ));
}

#[test]
fn typed_array_element_is_a_number_in_arithmetic() {
    check_ok("function f(u8: Uint8Array, i: number) { let a = 0; a += u8[i]; }");
    check_ok("function f(u8: Uint8Array, i: number) { let h: u32 = 5; let x = h ^ u8[i]; }");
    check_ok("function f(u8: Uint8Array): boolean { return u8[0] > 249.5; }");
    // `findIndex` returns an index, which is a `number` like any other.
    check_ok("function f(u8: Uint8Array): number { return u8.findIndex(v => v > 99) * 1.5; }");
}

#[test]
fn typed_array_element_narrows_into_an_integer_slot() {
    let hir = check_ok("function f(u8: Uint8Array, i: number) { let b: u8 = u8[0]; }");
    let body = format!("{:?}", hir.functions[0].body);
    assert!(!body.contains("Convert"), "narrowing must drop the widening: {body}");
    // The same read in an arithmetic position keeps its widening.
    let hir = check_ok("function f(u8: Uint8Array) { let b = u8[0] + 1; }");
    let body = format!("{:?}", hir.functions[0].body);
    assert!(body.contains("Convert"), "{body}");
}

#[test]
fn string_index_of_is_a_number_in_arithmetic() {
    check_ok("function f(s: string, x: string): number { return s.indexOf(x) * 1.5; }");
    check_ok("function f(s: string, x: string): number { return s.lastIndexOf(x) / 2; }");
    check_ok("function f(s: string): number { return s.search(/a/) / 2; }");
}

#[test]
fn string_index_of_narrows_into_an_integer_slot() {
    let hir = check_ok("function f(s: string, x: string) { let i: i32 = s.indexOf(x); }");
    let body = format!("{:?}", hir.functions[0].body);
    assert!(!body.contains("Convert"), "narrowing must drop the widening: {body}");
    let hir = check_ok("function f(s: string, x: string) { let i = s.indexOf(x) / 2; }");
    let body = format!("{:?}", hir.functions[0].body);
    assert!(body.contains("Convert"), "{body}");
}

#[test]
fn collection_size_and_array_push_are_numbers_in_arithmetic() {
    check_ok("function f(m: Map<string, number>): number { return m.size / 2; }");
    check_ok("function f(s: Set<number>): number { return s.size / 2; }");
    check_ok("function f(xs: number[]): number { return xs.push(1) / 2; }");
    check_ok("function f(xs: number[]): number { return xs.push(1, 2) / 2; }");
    check_ok("function f(xs: number[]): number { return xs.unshift(1) / 2; }");
    check_ok("function f(b: Buffer): number { return b.length / 4; }");
}

#[test]
fn collection_size_narrows_into_an_integer_slot() {
    let hir = check_ok("function f(m: Map<string, number>) { let k: u64 = m.size; }");
    let body = format!("{:?}", hir.functions[0].body);
    assert!(!body.contains("Convert"), "narrowing must drop the widening: {body}");
    let hir = check_ok("function f(m: Map<string, number>) { let k = m.size / 2; }");
    let body = format!("{:?}", hir.functions[0].body);
    assert!(body.contains("Convert"), "{body}");
}

#[test]
fn array_to_spliced_accepts_a_number_bound() {
    check_ok("function f(xs: number[], n: number): number[] { return xs.toSpliced(n, 1); }");
    check_ok("function f(xs: number[], n: number): number[] { return xs.toSpliced(1, n); }");
    check_ok("function f(xs: number[]): number[] { return xs.toSpliced(1, 1); }");
}

#[test]
fn string_and_array_length_are_numbers_in_arithmetic() {
    check_ok("function f(s: string): number { return s.length / 4; }");
    check_ok("function f(xs: number[]): number { return xs.length / 8; }");
    check_ok("function f(s: string): number { return s.length() / 4; }");
    check_ok("function f(xs: number[]): number { return xs.push() / 8; }");
    // A `number` meeting `.length` needs no operator-level coercion.
    check_ok("function f(s: string, n: number): boolean { return n < s.length; }");
}

#[test]
fn array_length_narrows_into_an_integer_slot() {
    let hir = check_ok("function f(xs: number[]) { let n: u64 = xs.length; }");
    let body = format!("{:?}", hir.functions[0].body);
    assert!(!body.contains("Convert"), "narrowing must drop the widening: {body}");
    let hir = check_ok("function f(s: string) { let n: u64 = s.length; }");
    let body = format!("{:?}", hir.functions[0].body);
    assert!(!body.contains("Convert"), "narrowing must drop the widening: {body}");
    let hir = check_ok("function f(xs: number[]) { let k = xs.length / 8; }");
    let body = format!("{:?}", hir.functions[0].body);
    assert!(body.contains("Convert"), "{body}");
}

#[test]
fn length_minus_one_is_not_integer_wrapped() {
    // `xs.length - 1 < 0` is `-1 < 0` in JS; as `u64` arithmetic it would wrap.
    let hir = check_ok("function f(xs: number[]): boolean { return xs.length - 1 < 0; }");
    let body = format!("{:?}", hir.functions[0].body);
    assert!(body.contains("Convert"), "{body}");
    assert!(!body.contains("U64"), "no u64 subtraction may remain: {body}");
}

#[test]
fn length_still_indexes() {
    check_ok("function f(xs: number[]): number { return xs[xs.length - 1]; }");
}

/// The checked body of `function f(...)` as a debug string, for comparing how
/// two spellings of the same program were typed.
fn body_of(src: &str) -> String {
    let text = format!("{:?}", check_ok(src).functions[0].body);
    // Drop the source spans: two spellings of one program differ only there.
    let mut out = String::new();
    let mut rest = text.as_str();
    while let Some(at) = rest.find("span: ") {
        out.push_str(&rest[..at]);
        let tail = &rest[at + 6..];
        let end = tail.find(|c: char| !(c.is_ascii_digit() || c == '.')).unwrap_or(tail.len());
        rest = &tail[end..];
    }
    out.push_str(rest);
    out
}

#[test]
fn unannotated_numeric_array_literal_reads_as_number() {
    let annotated = body_of("function f(): number { const xs: number[] = [1, 2, 3]; return xs[1] / 2; }");
    for init in ["[1, 2, 3]", "[1.5, 2, 3]"] {
        let src = format!("function f(): number {{ const xs = {init}; return xs[1] / 2; }}");
        let inferred = body_of(&src);
        assert_eq!(inferred.replace("1.5", "1.0"), annotated, "{init}");
        assert!(inferred.contains("Convert"), "element read must be widened to f64: {inferred}");
    }
    // Numeric expressions infer too, not just literal constants.
    let from_exprs = body_of("function f(i: number): number { const xs = [i, i + 1, i * 2]; return xs[1] / 2; }");
    let annotated_exprs =
        body_of("function f(i: number): number { const xs: number[] = [i, i + 1, i * 2]; return xs[1] / 2; }");
    assert_eq!(from_exprs, annotated_exprs);
}

#[test]
fn unannotated_non_numeric_array_literal_does_not_infer() {
    let numeric = body_of("function f(): number { const xs = [1, 2]; return xs[0] / 2; }");
    for init in ["[]", "[\"a\", \"b\"]", "[1, \"a\"]", "[{ v: 1 }]", "[(x: number) => x]", "[1, ...o]", "[...o]"] {
        let src = format!(
            "function f(o: any[]): any {{ const xs = {init}; return xs[0] / 2; }}"
        );
        let body = format!("{:?}", check_ok(&src).functions[0].body);
        assert!(!body.contains("Convert"), "{init} must not infer: {body}");
        assert_ne!(body, numeric, "{init}");
    }
}

#[test]
fn unannotated_array_literal_that_is_reassigned_does_not_infer() {
    let body = body_of(
        "function f(o: any[]): any { let xs = [1, 2]; xs = o; return xs[0] / 2; }",
    );
    assert!(!body.contains("Convert"), "a reassigned local must not infer: {body}");
}

#[test]
fn unannotated_array_literal_that_escapes_or_is_mutated_does_not_infer() {
    // Every row is valid JS where the array gains a non-number element (or
    // could, through a callee), so an inferred `number[]` would be a lie.
    let escapes = [
        "xs.push(\"8\");",
        "xs.push(true);",
        "xs.fill(\"x\");",
        "xs[1] = \"9\";",
        "xs[0] = null;",
        "xs[0] += \"a\";",
        "use(xs);",
        "const ys = xs;",
        "const g = () => { xs.push(\"8\"); }; g();",
        "const g = () => xs; g();",
        "for (const v of xs) { use(v); }",
        "xs.length = 0;",
    ];
    for stmt in escapes {
        let src = format!(
            "function use(a: any): any {{ return a; }} \
             function f(): any {{ const xs = [1, 2, 3]; {stmt} return xs[0] / 2; }}"
        );
        let body = format!("{:?}", check_ok(&src).functions[1].body);
        assert!(!body.contains("Convert { value: Expr { kind: ArrayGet"), "{stmt} must block inference: {body}");
    }
    let returned = format!(
        "{:?}",
        check_ok("function f(): any { const xs = [1, 2, 3]; return xs; }").functions[0].body
    );
    assert!(!returned.contains("Convert { value: Expr { kind: ArrayGet"), "{returned}");
}

#[test]
fn unannotated_array_literal_with_read_only_uses_still_infers() {
    let body = body_of(
        "function f(n: number): number { const xs = [n, n, n, n]; let a = 0; \
         for (let i = 0; i < xs.length; i++) a += xs[i & 3]; return a / 2; }",
    );
    assert!(body.contains("Convert { value: Expr { kind: ArrayGet"), "read-only uses must still infer: {body}");
}

#[test]
fn module_level_array_literal_does_not_infer() {
    let hir = check_ok("const xs = [1, 2, 3]; function f(): any { xs.push(\"8\"); return 0; } console.log(xs[3] / 2);");
    let top = format!("{:?}", hir);
    assert!(!top.contains("Convert(ArrayGet") && !top.contains("Convert { value: Expr { kind: ArrayGet"), "{top}");
}

#[test]
fn nullish_over_a_dynamic_left_operand_is_dynamic() {
    // `??` performs no conversion: a present `o.a` keeps its own runtime type,
    // so the result is `any`, never the right operand's `f64`.
    let hir = check_ok("function f(o: any): any { return o.a ?? 0; }");
    let hir::Stmt::Return(Some(value)) = &hir.functions[0].body[0] else {
        panic!("expected a return: {:?}", hir.functions[0].body);
    };
    assert_eq!(value.ty, Ty::Any, "{value:?}");
    // Arithmetic over it is dynamic arithmetic, not an f64 operation.
    let body = body_of("function f(o: any): any { return 1 + (o.a ?? 0); }");
    assert!(!body.contains("ty: F64"), "dynamic `??` must not be typed f64: {body}");
}

#[test]
fn nullish_over_a_dynamic_left_operand_still_coerces_into_a_number_slot() {
    check_ok("function f(o: any): number { const n: number = o.a ?? 0; return n; }");
}

#[test]
fn nullish_over_a_statically_typed_left_operand_is_unchanged() {
    let hir = check_ok("function f(s: string): any { return s ?? \"z\"; }");
    let hir::Stmt::Return(Some(value)) = &hir.functions[0].body[0] else {
        panic!("expected a return");
    };
    assert_eq!(value.ty, Ty::Any, "{value:?}");
}

#[test]
fn string_at_is_dynamic_because_it_can_be_undefined() {
    // Its ABI row says `Str`, but the native yields `undefined` past the end,
    // so the call must not be typed `String`, or `typeof s.at(10)` answers
    // "string" where JavaScript answers "undefined". TypeScript types `at` as
    // `string | undefined` for the same reason.
    let hir = check_ok("function f(s: string) { let c = s.at(10); }");
    let hir::Stmt::Let { init, .. } = &hir.functions[0].body[0] else {
        panic!("expected a let: {:?}", hir.functions[0].body[0])
    };
    assert_eq!(init.ty, Ty::Any, "`at` must be dynamic: {init:?}");
    // `charAt` returns the empty string, never `undefined`, so its row is
    // honest and it stays statically typed.
    let hir = check_ok("function f(s: string) { let c = s.charAt(10); }");
    let hir::Stmt::Let { init, .. } = &hir.functions[0].body[0] else {
        panic!("expected a let: {:?}", hir.functions[0].body[0])
    };
    assert_eq!(init.ty, Ty::String, "`charAt` stays String: {init:?}");
}

// ---- typed-array element reads: `any` until a numeric consumer narrows them ----

/// The id of a `zun:buffer` / `zun:typedArrayAny` native, as the HIR debug text spells it.
fn native_id(module: &str, name: &str) -> String {
    format!("id: {}", zun_natives::resolve(module, name).expect("native").0)
}

#[test]
fn typed_array_read_is_any_until_consumed() {
    let any = native_id("typedArrayAny", "u8ArrayGetAny");
    let typed = native_id("buffer", "u8ArrayGet");
    for observed in [
        "return a[i];",
        "return typeof a[i];",
        "return a[i] === undefined;",
        "return \"x\" + a[i];",
        "return a[i] ?? 1;",
        "return [a[i]];",
        "const b = a[i]; return typeof b;",
        "const b = a[i]; return b === undefined;",
    ] {
        let body = body_of(&format!("function f(a: Uint8Array, i: number): any {{ {observed} }}"));
        assert!(body.contains(&any), "{observed} must keep the `any` read: {body}");
        assert!(!body.contains(&typed), "{observed} must not narrow: {body}");
    }
}

#[test]
fn typed_array_read_narrows_at_numeric_consumers() {
    let any = native_id("typedArrayAny", "u8ArrayGetAny");
    let typed = native_id("buffer", "u8ArrayGet");
    for consumer in [
        "return a[i] + 1;",
        "return a[i] - 1;",
        "return a[i] * 2;",
        "return a[i] < 3;",
        "return a[i] | 0;",
        "return a[i] ^ 5;",
        "return a[i] >>> 1;",
        "return -a[i];",
        "return a[i] === 2;",
        "return Math.max(a[i], 1);",
        "const b = a[i]; return b * 2;",
        "let s = 0; s += a[i]; return s;",
    ] {
        let body = body_of(&format!("function f(a: Uint8Array, i: number): any {{ {consumer} }}"));
        assert!(body.contains(&typed), "{consumer} must narrow to the typed read: {body}");
        assert!(!body.contains(&any), "{consumer} must not keep the `any` read: {body}");
    }
}

#[test]
fn typed_array_read_as_an_index_goes_through_number_to_index() {
    // A plain `conv` turns the `NaN` of an out-of-range read into index 0 and would
    // read `t[0]` for `undefined`; `numberToIndex` keeps it out of range, and the
    // access stays typed (no dynamic key).
    let any = native_id("typedArrayAny", "u8ArrayGetAny");
    let to_index = native_id("typedArrayAny", "numberToIndex");
    for src in [
        "function f(a: Uint8Array, i: number): any { const t = [10, 20, 30]; return t[a[i]]; }",
        "function f(a: Uint8Array, h: Uint32Array, i: number): any { return h[a[i]]; }",
        "function f(a: Uint8Array, h: Uint32Array, i: number): void { h[a[i]] = 1; }",
        "function f(a: Uint8Array, h: Uint32Array, i: number): any { const v = a[i]; return h[v]; }",
    ] {
        let body = body_of(src);
        assert!(body.contains(&to_index), "{src}: {body}");
        assert!(!body.contains(&any), "{src}: {body}");
        assert!(!body.contains("DynamicGetValue") && !body.contains("DynamicSetValue"), "{src}: {body}");
    }
}

#[test]
fn typed_array_element_local_is_f64_unless_observed() {
    let numeric = check_ok(
        "function f(a: Uint8Array, i: number): number { const b = a[i]; return b * 2 + b; }",
    );
    assert_eq!(numeric.functions[0].locals[2], Ty::F64, "{:?}", numeric.functions[0].body);
    for observed in [
        "return typeof b;",
        "return b === undefined;",
        "return b ?? 1;",
        "return \"x\" + b;",
        "return b !== b;",
        "const g = () => b; return g();",
    ] {
        let hir = check_ok(&format!(
            "function f(a: Uint8Array, i: number): any {{ const b = a[i]; {observed} }}"
        ));
        assert_eq!(hir.functions[0].locals[2], Ty::Any, "{observed}: {:?}", hir.functions[0].body);
    }
    // One observing use among numeric ones keeps the slot `any`.
    let mixed = check_ok(
        "function f(a: Uint8Array, i: number): any { const b = a[i]; const c = b * 2; return b === undefined; }",
    );
    assert_eq!(mixed.functions[0].locals[2], Ty::Any);
}

#[test]
fn typed_array_stores_keep_the_element_read_widened() {
    // The store converts `undefined` -> NaN -> 0; collapsing to the raw typed read
    // would hand the store the out-of-range placeholder it rejects.
    let body = body_of(
        "function f(a: Uint8Array, d: Uint8Array, i: number): void { d[0] = a[i]; }",
    );
    assert!(body.contains("Convert"), "{body}");
    assert!(!body.contains(&native_id("typedArrayAny", "u8ArrayGetAny")), "{body}");
}

#[test]
fn reassigned_typed_element_local_is_f64_when_every_write_is_a_number() {
    for (src, slot) in [
        (
            "function f(a: Uint8Array, n: number): number { let m = a[0]; \
             for (let i = 1; i < n; i++) { if (a[i] > m) m = a[i]; } return m; }",
            2,
        ),
        (
            "function f(a: Float64Array, n: number): number { let m = a[0]; \
             for (let i = 1; i < n; i++) { m += a[i]; m++; m = m * 2; m = 0; m = -m; } return m; }",
            2,
        ),
    ] {
        let hir = check_ok(src);
        assert_eq!(hir.functions[0].locals[slot], Ty::F64, "{src}: {:?}", hir.functions[0].body);
        let body = body_of(src);
        assert!(!body.contains(&native_id("typedArrayAny", "u8ArrayGetAny")), "{body}");
    }
}

#[test]
fn reassigned_typed_element_local_stays_any_when_a_write_is_not_provably_a_number() {
    for write in [
        "m = \"7\";",
        "m += \"x\";",
        "m = s;",
        "m = n > 1 ? 1 : 2;",
        "m = Math.max(m, 1);",
        "m = b[0];",
        "m = t[0];",
    ] {
        let src = format!(
            "function f(a: Uint8Array, n: number, s: any, b: string[], t: number[]): any {{ \
             let m = a[0]; {write} return m + 1; }}"
        );
        let hir = check_ok(&src);
        assert_eq!(hir.functions[0].locals[5], Ty::Any, "{write}: {:?}", hir.functions[0].body);
    }
    // A write that is a number does not rescue an observing use.
    let observed = check_ok(
        "function f(a: Uint8Array, n: number): any { let m = a[0]; m = a[1]; return typeof m; }",
    );
    assert_eq!(observed.functions[0].locals[2], Ty::Any);
    // A closure that captures the local keeps it `any`.
    let captured = check_ok(
        "function f(a: Uint8Array, n: number): any { let m = a[0]; m = a[1]; const g = () => m; return g(); }",
    );
    assert_eq!(captured.functions[0].locals[2], Ty::Any);
}

#[test]
fn a_conditional_over_element_reads_narrows_only_at_a_numeric_consumer() {
    let any = native_id("typedArrayAny", "u8ArrayGetAny");
    let typed = native_id("buffer", "u8ArrayGet");
    let numeric = body_of(
        "function f(a: Uint8Array, i: number): number { let s = 0; s += a[i] > 10 ? a[i] : 10; return s; }",
    );
    assert!(numeric.contains(&typed) && !numeric.contains(&any), "{numeric}");
    assert!(!numeric.contains("addAny") && !numeric.contains("BoxAny"), "{numeric}");
    // Observed, the arms stay `any`: the out-of-range arm still prints `undefined`.
    let observed = body_of(
        "function f(a: Uint8Array, i: number): any { return a[i] > 10 ? a[i] : 10; }",
    );
    assert!(observed.contains(&any), "{observed}");
    // A non-numeric arm keeps the whole conditional un-narrowed.
    let mixed = body_of(
        "function f(a: Uint8Array, i: number): any { let s = 0; s += a[i] > 10 ? a[i] : \"x\"; return s; }",
    );
    assert!(mixed.contains(&any), "{mixed}");
}

// ---------------------------------------------------------------- module bindings
//
// A module-scope `let`/`const` read inside a function lowers to `globalGet`, a
// lookup by string name on the realm global object. Two mechanisms replace it
// with something the typed translator can lower -- a constant fold and a static
// field of the synthetic `<Module>` type -- and these pin which bindings each
// one admits, and which it must refuse.

/// The lowered body of the first declared function in `src`.
fn first_function_body(src: &str) -> String {
    format!("{:?}", check_ok(src).functions[0].body)
}

#[test]
fn unannotated_literal_module_binding_folds_at_every_read() {
    // Step 1: the fold no longer asks for an annotation. A number literal is
    // `f64` and a boolean literal `boolean`, which is the whole of what the
    // annotation was proving.
    for (init, folded) in [("1023", "Number(1023.0)"), ("true", "Boolean(true)")] {
        let src = format!("function read(): any {{ return K; }}\nlet K = {init};\nread();");
        let body = first_function_body(&src);
        assert!(body.contains(folded), "`let K = {init}` must fold: {body}");
        assert!(
            !body.contains("CallBuiltin"),
            "a folded read leaves no lookup: {body}"
        );
        // The annotated spelling, which already folded, lowers identically.
        let annotated = format!(
            "function read(): any {{ return K; }}\nlet K: {} = {init};\nread();",
            if init == "true" { "boolean" } else { "number" }
        );
        assert_eq!(body, first_function_body(&annotated), "{init}");
    }
}

#[test]
fn a_module_binding_with_a_non_literal_initializer_does_not_fold() {
    for init in ["1 + 1", "\"text\"", "[1]", "{}", "null"] {
        let src = format!("function read(): any {{ return K; }}\nlet K = {init};\nread();");
        let body = first_function_body(&src);
        assert!(
            body.contains("CallBuiltin"),
            "`let K = {init}` must keep its lookup: {body}"
        );
    }
}

#[test]
fn an_assigned_module_binding_does_not_fold() {
    // The fold is only sound for a binding nothing writes, and the write may
    // sit in a function body, a top-level statement or a closure.
    for setter in [
        "function bump(): void { K = 2; }",
        "K = 2;",
        "const bump = (): void => { K = 2; };",
    ] {
        let src = format!("function read(): any {{ return K; }}\nlet K = 1;\n{setter}");
        let body = first_function_body(&src);
        assert!(
            !body.contains("Number(1.0)"),
            "`{setter}` must stop the fold: {body}"
        );
    }
}

#[test]
fn a_numerically_assigned_module_binding_gets_a_static_field() {
    // Step 2: every assignment is syntactically a number, so the binding lives
    // in an `f64` static of `<Module>`: `ldsfld` to read, `stsfld` to write.
    let hir = check_ok(
        "function read(): number { return K; }\n\
         function bump(): void { K = K * 2; }\n\
         let K = 1;\nbump();",
    );
    let read = format!("{:?}", hir.functions[0].body);
    let bump = format!("{:?}", hir.functions[1].body);
    assert!(read.contains("StaticFieldGet"), "{read}");
    assert!(bump.contains("StaticFieldSet"), "{bump}");
    let module_type = hir.classes.last().expect("the <Module> type");
    assert_eq!(module_type.name, "<Module>");
    assert_eq!(module_type.fields[0].name, "K");
    assert_eq!(module_type.fields[0].ty, Ty::F64);
    assert!(module_type.fields[0].is_static);
}

#[test]
fn a_module_binding_an_unproven_assignment_reaches_keeps_its_realm_lookup() {
    // Each of these writes something that is not provably a number, so the
    // binding keeps the dynamic realm store rather than an `f64` slot.
    for setter in [
        // A string, which `+` would concatenate rather than add.
        "function set(s: string): void { K = s; }",
        "function set(): void { K = \"text\"; }",
        "function set(s: string): void { K = K + s; }",
        // An `any`, which may be anything at all.
        "function set(v: any): void { K = v; }",
        // An array element: a number only if the array is a numeric view, and
        // nothing here says which array a module binding is written from.
        "function set(xs: any): void { K = xs[0]; }",
        // A write inside a nested closure of a function body.
        "function set(s: string): void { const inner = (): void => { K = s; }; inner(); }",
        // A write inside a parameter default -- a site the mirror scan does not
        // visit, which is why the step-2 proof walks the program itself.
        "function set(a: any = (K = \"text\")): void {}",
    ] {
        let src = format!("function read(): any {{ return K; }}\nlet K = 1;\n{setter}");
        let body = first_function_body(&src);
        assert!(
            !body.contains("StaticFieldGet") && !body.contains("Number(1.0)"),
            "`{setter}` must keep the realm lookup: {body}"
        );
        assert!(body.contains("CallBuiltin"), "`{setter}`: {body}");
    }
}

#[test]
fn a_write_in_a_class_method_parameter_default_stops_the_static_field() {
    // A method's parameter default is an expression that neither `assigned`
    // nor `top_assigned` visits -- they walk statement lists.
    // `all_assignment_markers` walks the declarations, so it sees this one.
    //
    // A class *field* initializer is not in this test because it is refused by
    // another mechanism, not by this walk: `class C { tag: any = (K = "text") }`
    // is not a diagnostic -- the store is recorded and the repeat pass declares
    // `K` itself `any` (`widened_lets`), which both unannotated mechanisms now
    // consult. `a_module_binding_widened_to_any_gets_no_numeric_static_field`
    // pins that case.
    let body = first_function_body(
        "function read(): any { return K; }\n\
         class C { tag(a: any = (K = \"text\")): void {} }\n\
         let K = 1;\nnew C().tag();",
    );
    assert!(
        !body.contains("StaticFieldGet") && !body.contains("Number(1.0)"),
        "{body}"
    );
    // The same position with a number: the walk has to *see* the write to stop
    // the fold, and once seen the write is provably numeric, so the binding is
    // admitted to the static instead. A fold here would answer 1 where node
    // answers 2, which is what makes this the load-bearing half of the test.
    let numeric = first_function_body(
        "function read(): any { return K; }\n\
         class C { tag(a: any = (K = 2)): void {} }\n\
         let K = 1;\nnew C().tag();",
    );
    assert!(!numeric.contains("Number(1.0)"), "{numeric}");
    assert!(numeric.contains("StaticFieldGet"), "{numeric}");
}

#[test]
fn a_boolean_module_binding_gets_no_unannotated_static_field() {
    // `numeric_source` proves numbers, so it cannot carry a boolean. An
    // assigned unannotated boolean binding therefore keeps its realm store;
    // one nothing assigns to has already folded.
    let body = first_function_body(
        "function read(): any { return K; }\n\
         function flip(): void { K = false; }\n\
         let K = true;\nflip();",
    );
    assert!(!body.contains("StaticFieldGet"), "{body}");
    assert!(body.contains("CallBuiltin"), "{body}");
}

#[test]
fn a_write_inside_a_template_interpolation_is_part_of_the_proof() {
    // `` `${K = 2}` `` assigns `K` from a position no statement list visits:
    // the interpolation is an expression inside a template literal. The walk
    // used to stop at the template, so `K` folded to its literal and `read()`
    // answered 1 where node answers 2.
    //
    // Seen, the write is numeric, so the binding is admitted to the static
    // field and every read answers the written value.
    let numeric = first_function_body(
        "function read(): any { return K; }\n\
         let K = 1;\n\
         const s: string = `${K = 2}`;",
    );
    assert!(!numeric.contains("Number(1.0)"), "must not fold: {numeric}");
    assert!(numeric.contains("StaticFieldGet"), "{numeric}");
    // The same position with a non-number refuses both mechanisms.
    let text = first_function_body(
        "function read(): any { return K; }\n\
         let K = 1;\n\
         const s: string = `${K = \"text\"}`;",
    );
    assert!(
        !text.contains("Number(1.0)") && !text.contains("StaticFieldGet"),
        "{text}"
    );
    assert!(text.contains("CallBuiltin"), "{text}");
}

#[test]
fn a_write_in_a_nested_arrow_parameter_default_is_part_of_the_proof() {
    // The parameter default of a *function expression* -- an arrow here -- is
    // not in its body's statement list, and the walk's closure arm only
    // visited the body. `K` folded to 1 where node answers 2.
    let numeric = first_function_body(
        "function read(): any { return K; }\n\
         let K = 1;\n\
         const set: any = (a: any = (K = 2)): any => a;\n\
         set();",
    );
    assert!(!numeric.contains("Number(1.0)"), "must not fold: {numeric}");
    assert!(numeric.contains("StaticFieldGet"), "{numeric}");
    let text = first_function_body(
        "function read(): any { return K; }\n\
         let K = 1;\n\
         const set: any = (a: any = (K = \"text\")): any => a;\n\
         set();",
    );
    assert!(
        !text.contains("Number(1.0)") && !text.contains("StaticFieldGet"),
        "{text}"
    );
    assert!(text.contains("CallBuiltin"), "{text}");
}

#[test]
fn a_top_level_destructure_rebinding_the_name_refuses_both_mechanisms() {
    // `var K = 1; var [K] = ["text"];` declares one binding twice, so neither
    // initializer is what a read answers -- node answers `"text"`. The markers
    // are keyed by name and cannot say which declaration a write reached, so
    // the binding is refused rather than proved.
    let body = first_function_body(
        "function read(): any { return K; }\n\
         var K = 1;\n\
         var [K] = [\"text\"];",
    );
    assert!(
        !body.contains("Number(1.0)") && !body.contains("StaticFieldGet"),
        "{body}"
    );
    assert!(body.contains("CallBuiltin"), "{body}");
}

#[test]
fn a_write_inside_a_destructuring_default_is_part_of_the_proof() {
    // A pattern is not a statement list either: the default of an element or
    // of a property, and a computed key, are expressions the walk has to
    // enter. Unwalked, each of these folded `K` to 1 where node answers 2.
    //
    // The writes here are numbers on purpose. A *non-numeric* write in the
    // same position is caught by a different mechanism -- checking the default
    // records the store, and the repeat pass declares the binding `any`
    // (`a_module_binding_widened_to_any_gets_no_numeric_static_field`) -- so
    // only a numeric one could ever have been a wrong answer.
    for pattern in [
        "const [a = (K = 2)]: any = xs;",
        "const { p: b = (K = 2) }: any = o;",
        "const { [(K = 2)]: c }: any = o;",
    ] {
        let body = first_function_body(&format!(
            "function read(): any {{ return K; }}\n\
             let K = 1;\n\
             const xs: any = [];\n\
             const o: any = {{}};\n\
             {pattern}"
        ));
        assert!(!body.contains("Number(1.0)"), "`{pattern}`: {body}");
        assert!(body.contains("StaticFieldGet"), "`{pattern}`: {body}");
    }
}

#[test]
fn a_program_that_generates_code_keeps_every_binding_in_the_realm_store() {
    // `eval` and `new Function` take a string, so a write through them is
    // invisible to any walk over the AST. The same gate that keeps every realm
    // mirror refuses both unannotated mechanisms; an explicit annotation is
    // the program's own statement about the binding and still counts.
    for generator in ["eval(\"K = 2\");", "const f: any = new Function(\"return 1;\");"] {
        let body = first_function_body(&format!(
            "function read(): any {{ return K; }}\nlet K = 1;\n{generator}"
        ));
        assert!(
            !body.contains("Number(1.0)") && !body.contains("StaticFieldGet"),
            "`{generator}`: {body}"
        );
        assert!(body.contains("CallBuiltin"), "`{generator}`: {body}");
    }
}

#[test]
fn a_module_binding_widened_to_any_gets_no_numeric_static_field() {
    // A class field initializer writing the binding is *not* rejected: the
    // first pass records the store, and the repeat declares the binding `any`
    // (`widened_lets`). An `f64` static would be a second, contradicting
    // answer about the same name, so both unannotated mechanisms consult that
    // set. Node answers `"text"` for `read()` here.
    let body = first_function_body(
        "function read(): any { return K; }\n\
         class C { tag: any = (K = \"text\"); }\n\
         let K = 1;\n\
         new C();",
    );
    assert!(
        !body.contains("Number(1.0)") && !body.contains("StaticFieldGet"),
        "{body}"
    );
    assert!(body.contains("CallBuiltin"), "{body}");
}

#[test]
fn a_name_the_prelude_declares_locally_still_reaches_the_static_field() {
    // The marker walk reads the whole compiled source, prelude included, and
    // the markers are keyed by name: a prelude function with a local called
    // `count` left `DECLARED count` (and its own writes) in the same set, so
    // every user binding of that name was refused. Those are the commonest
    // names there are -- on this base the prelude declares `i` 110 times,
    // `index` 58, `out` 46, `count` 7 -- which would have left the change
    // worth little.
    //
    // The prelude cannot name a user binding, so its markers are collected
    // apart and the ones naming a user global are dropped, the same partition
    // `prelude_start` already draws for the realm mirror.
    for name in ["count", "i", "index", "out", "result", "total", "value"] {
        let src = zun_prelude::with_prelude(&format!(
            "function read(): any {{ return {name}; }}\n\
             function bump(): void {{ {name} = {name} + 1; }}\n\
             let {name} = 1;\n\
             bump();\n\
             read();"
        ));
        let body = format!("{:?}", check_ok(&src).functions[0].body);
        assert!(body.contains("StaticFieldGet"), "`{name}`: {body}");
        assert!(!body.contains("CallBuiltin"), "`{name}`: {body}");
    }
}

#[test]
fn a_specialized_function_reaches_a_module_static_field() {
    // Phase 3b re-checks a certified candidate's body to synthesize its
    // monomorphic copy, and that happens *after* the `<Module>` class is
    // built. The field layout used to be moved out into that class, so
    // `Checker::module_field` indexed an empty vector and the compile panicked
    // ("the len is 0 but the index is 0") as soon as a specialized body
    // touched a field-backed binding.
    //
    // Reachable before this change through the annotated spelling, which is
    // why both are pinned: `tests/syntax/bindings-named-like-runtime-functions`
    // is the fixture that found it, through `let count = 0` and
    // `function request(i: any)`.
    for binding in ["let count = 0;", "let count: number = 0;"] {
        let hir = check_specialized_ok(&format!(
            "{binding}\n\
             function request(i: any): void {{ count = count + 1; }}\n\
             request(1);\n\
             request(2);"
        ));
        let module_type = hir.classes.last().expect("the <Module> type");
        assert_eq!(module_type.name, "<Module>", "{binding}");
        assert_eq!(module_type.fields[0].name, "count", "{binding}");
        let stores = hir
            .functions
            .iter()
            .filter(|function| format!("{:?}", function.body).contains("StaticFieldSet"))
            .count();
        assert!(stores >= 1, "{binding}: no store reaches the static field");
    }
}

// ------------------------------------------------- class fields typed from a literal
//
// `class P { x = 1 }` used to leave `x` at `Ty::Any`, whose slot kind byte is
// the one `zun_codegen`'s `field_jit_ok` refuses. `literal_field_ty` gives it
// the type the literal implies; these pin what it admits and, one per refusal,
// what it must leave dynamic. Behaviour-level proof (both tiers, and against
// node) lives in `zun_vm/tests/equivalence_inferred_class_fields.rs`.

/// The declared type of field `field` of the first class named `class_name`.
fn field_ty(src: &str, class_name: &str, field: &str) -> Ty {
    let hir = check_ok(src);
    let class = hir
        .classes
        .iter()
        .find(|class| class.name == class_name)
        .unwrap_or_else(|| panic!("no class `{class_name}` in {src}"));
    class
        .fields
        .iter()
        .find(|candidate| candidate.name.ends_with(field) && !candidate.is_static)
        .map(|candidate| candidate.ty)
        .unwrap_or_else(|| panic!("no field `{field}` on `{class_name}`"))
}

#[test]
fn an_unannotated_number_literal_field_is_a_number() {
    for init in ["1", "1.5", "0", "1023"] {
        let src = format!("class P {{ x = {init}; }}\nconst o = new P();\no.x;");
        assert_eq!(field_ty(&src, "P", "x"), Ty::F64, "{src}");
        // The annotated spelling, which already had this type.
        let annotated = src.replace("x = ", "x: number = ");
        assert_eq!(field_ty(&annotated, "P", "x"), Ty::F64, "{annotated}");
    }
}

#[test]
fn an_unannotated_field_of_another_initializer_stays_dynamic() {
    // A string or boolean literal would be a second representation question
    // (`encode_field` collapses a non-string to the handle 0 and a non-boolean
    // to `false`); `-1` is a unary expression, not a literal.
    for init in ["\"s\"", "true", "-1", "1 + 1", "[]", "null", "{}"] {
        let src = format!("class P {{ x = {init}; }}\nconst o = new P();\no.x;");
        assert_eq!(field_ty(&src, "P", "x"), Ty::Any, "{src}");
    }
}

#[test]
fn an_explicitly_dynamic_field_stays_dynamic() {
    // `x: any = 1` resolves to the same `Ty::Any` an absent annotation does, so
    // the inference reads the annotation's span rather than its type.
    for annotation in ["any", "unknown", "object"] {
        let src = format!("class P {{ x: {annotation} = 1; }}\nconst o = new P();\no.x;");
        assert_eq!(field_ty(&src, "P", "x"), Ty::Any, "{src}");
    }
}

#[test]
fn a_static_or_private_field_stays_dynamic() {
    let statics = check_ok("class P { static x = 1; }\nP.x;");
    let class = statics.classes.iter().find(|c| c.name == "P").unwrap();
    let field = class.fields.iter().find(|f| f.is_static).unwrap();
    assert_eq!(field.ty, Ty::Any, "a static keeps the `Any` statics slot");

    let src = "class P { #x = 1; read(): any { return this.#x; } }\nnew P().read();";
    assert_eq!(field_ty(src, "P", "#x"), Ty::Any);
}

#[test]
fn an_inferred_field_a_write_contradicts_is_refused() {
    // Each of these makes `check_impl`'s fixpoint run again with the field
    // widened, which is the same mechanism an unannotated `let` uses.
    for write in [
        "o.x = \"text\";",
        "o.x = null;",
        "o.x = undefined;",
        "o.x = [1];",
    ] {
        let src = format!("class P {{ x = 1; }}\nconst o = new P();\n{write}");
        assert_eq!(field_ty(&src, "P", "x"), Ty::Any, "{src}");
    }
    // A write inside the constructor is the same question.
    let in_ctor = "class P { x = 1; constructor(s: string) { this.x = s; } }\nnew P(\"q\");";
    assert_eq!(field_ty(in_ctor, "P", "x"), Ty::Any);
    // A write of a number is not a contradiction.
    let numeric = "class P { x = 1; constructor(v: number) { this.x = v; } }\nnew P(2);";
    assert_eq!(field_ty(numeric, "P", "x"), Ty::F64);
}

#[test]
fn a_field_name_the_chain_declares_twice_is_refused() {
    // `full_fields` gives a redeclared field the inherited slot while each
    // class keeps its own kind byte, so one slot would have two kinds. Both
    // declarations are refused, in either direction.
    let src = "class A { p = 1; }\nclass B extends A { p = \"two\"; }\nnew B().p;";
    assert_eq!(field_ty(src, "A", "p"), Ty::Any, "{src}");

    // An accessor or method of the name is a second member of it.
    let accessor =
        "class A { p = 1; }\nclass B extends A { get p(): any { return 1; } }\nnew A().p;";
    assert_eq!(field_ty(accessor, "A", "p"), Ty::Any, "{accessor}");

    // A subclass that redeclares nothing shares the slot and keeps the type.
    let clean = "class A { p = 1; }\nclass B extends A { tag(): number { return 1; } }\nnew B().p;";
    assert_eq!(field_ty(clean, "A", "p"), Ty::F64, "{clean}");
}

#[test]
fn a_class_whose_methods_can_be_borrowed_is_refused() {
    // `C.prototype.m` and a method read as a value both put a method on a
    // receiver that is not a `C`, where `this.<field>` is the receiver's
    // property of that name rather than a slot.
    let prototype = "class P { x = 1; m(): number { return this.x; } }\n\
                     const borrowed: any = P.prototype.m;\nnew P().x;";
    assert_eq!(field_ty(prototype, "P", "x"), Ty::Any, "{prototype}");

    let extracted = "class P { x = 1; m(): number { return this.x; } }\n\
                     const o = new P();\nconst borrowed: any = o.m;\no.x;";
    assert_eq!(field_ty(extracted, "P", "x"), Ty::Any, "{extracted}");

    // Calling the method is not borrowing it.
    let called = "class P { x = 1; m(): number { return this.x; } }\n\
                  const o = new P();\no.m();\no.x;";
    assert_eq!(field_ty(called, "P", "x"), Ty::F64, "{called}");
}

#[test]
fn a_program_that_generates_code_refuses_every_inferred_field() {
    let src = "class P { x = 1; }\nconst o = new P();\nconst code = \"1\";\neval(code);";
    assert_eq!(field_ty(src, "P", "x"), Ty::Any, "{src}");
}

// ------------------------------------------- a visible write refuses the inference
//
// The rules below are the reason an inferred field can be trusted at all: the
// type is kept only while nothing the program contains could put another value
// in the slot. Each one leaves the declaration at today's `Ty::Any`.

#[test]
fn a_write_of_a_dynamic_value_at_a_typed_site_is_refused() {
    // The regression these rules exist for. No cast anywhere: an untyped
    // parameter is ordinary code, and taking its value for a number answered
    // `NaN` where node answers the string.
    let ctor = "class P { x = 1; constructor(v: any) { this.x = v; } }\nnew P(2);";
    assert_eq!(field_ty(ctor, "P", "x"), Ty::Any, "{ctor}");

    // The same write spelled outside the class, and through a dynamic local
    // whose value happens to be a number: the *type* is what is unknown.
    let outside = "class P { x = 1; }\nconst o = new P();\nconst v: any = 1;\no.x = v;";
    assert_eq!(field_ty(outside, "P", "x"), Ty::Any, "{outside}");

    // A parameter the checker can type is not a contradiction.
    let typed = "class P { x = 1; constructor(v: number) { this.x = v; } }\nnew P(2);";
    assert_eq!(field_ty(typed, "P", "x"), Ty::F64, "{typed}");
}

#[test]
fn a_dynamic_store_by_name_is_refused_unless_the_value_is_a_number() {
    let program = |store: &str| {
        format!("class P {{ x = 1; }}\nconst o = new P();\nconst alias: any = o;\n{store}")
    };
    for store in [
        "alias.x = \"text\";",
        "alias.x = null;",
        "alias.x = undefined;",
        "alias.x = [1];",
        "alias[\"x\"] = \"text\";",
    ] {
        let src = program(store);
        assert_eq!(field_ty(&src, "P", "x"), Ty::Any, "{src}");
    }
    // A number has a representation in the slot, so it is not a refusal.
    for store in ["alias.x = 2;", "alias[\"x\"] = 2;"] {
        let src = program(store);
        assert_eq!(field_ty(&src, "P", "x"), Ty::F64, "{src}");
    }
    // A store under a key the pass cannot read could reach any field, so it
    // refuses every inferred field of the program -- including one of another
    // name, which is what "no receiver to narrow by" means.
    let computed = "class P { x = 1; }\nclass Q { y = 1; }\nconst o = new P();\n\
                    const alias: any = o;\nconst k: string = \"x\";\nalias[k] = \"text\";\n\
                    new Q().y;";
    assert_eq!(field_ty(computed, "P", "x"), Ty::Any, "{computed}");
    assert_eq!(field_ty(computed, "Q", "y"), Ty::Any, "{computed}");
    // The same computed store of a number keeps both.
    let numeric = computed.replace("= \"text\"", "= 2");
    assert_eq!(field_ty(&numeric, "P", "x"), Ty::F64, "{numeric}");
}

#[test]
fn a_delete_by_the_field_name_is_refused() {
    let src = "class P { x = 1; }\nconst o = new P();\nconst alias: any = o;\ndelete alias.x;";
    assert_eq!(field_ty(src, "P", "x"), Ty::Any, "{src}");

    // A delete of another name leaves the field alone.
    let other = src.replace("delete alias.x", "delete alias.other");
    assert_eq!(field_ty(&other, "P", "x"), Ty::F64, "{other}");

    // A delete under a key the pass cannot read refuses every inferred field.
    let computed = "class P { x = 1; }\nconst o = new P();\nconst alias: any = o;\n\
                    const k: string = \"x\";\ndelete alias[k];";
    assert_eq!(field_ty(computed, "P", "x"), Ty::Any, "{computed}");
}

#[test]
fn a_reflective_write_is_refused_unless_the_target_is_a_fresh_literal() {
    let refused = [
        "Object.assign(alias, { x: \"text\" });",
        "Object.assign(alias, other);",
        "Object.defineProperty(alias, \"x\", { value: \"text\" });",
        "Object.defineProperties(alias, other);",
        "Reflect.set(alias, \"x\", \"text\");",
        "Reflect.defineProperty(alias, \"x\", { value: 1 });",
        "Reflect.deleteProperty(alias, \"x\");",
    ];
    for write in refused {
        let src = format!(
            "class P {{ x = 1; }}\nconst o = new P();\nconst alias: any = o;\n\
             const other: any = {{ x: 1 }};\n{write}"
        );
        assert_eq!(field_ty(&src, "P", "x"), Ty::Any, "{src}");
    }
    // `Object.assign({}, o)` -- the idiomatic copy -- writes a fresh object
    // that cannot be an instance of a user class, so it refuses nothing.
    let copy = "class P { x = 1; }\nconst o = new P();\nconst alias: any = o;\n\
                const copied: any = Object.assign({}, alias);\ncopied.x;";
    assert_eq!(field_ty(copy, "P", "x"), Ty::F64, "{copy}");

    // A source whose keys name another field refuses that one and not this one.
    let by_name = "class P { x = 1; }\nclass Q { y = 1; }\nconst o = new P();\n\
                   const alias: any = o;\nObject.assign(alias, { y: \"text\" });\nnew Q().y;";
    assert_eq!(field_ty(by_name, "P", "x"), Ty::F64, "{by_name}");
    assert_eq!(field_ty(by_name, "Q", "y"), Ty::Any, "{by_name}");
}

#[test]
fn any_arithmetic_over_boxed_numbers_is_plain_f64_arithmetic() {
    let add_any = native_id("collections", "addAny");
    let coerce = native_id("collections", "numberCoerceStrict");
    let loose = native_id("collections", "looseEquals");
    // Both operands are a `number` boxed to `any`: no dynamic `+`, and the
    // result consumed as a number is not boxed at all.
    let folded = body_of("function f(a: number, b: number): number { return ((a as any) + (b as any)) as number; }");
    assert!(!folded.contains(&add_any) && !folded.contains("BoxAny"), "{folded}");
    assert!(folded.contains("op: Add"), "{folded}");
    // Nested sums fold bottom-up.
    let chained = body_of(
        "function f(a: number, b: number, c: number): number { return ((a as any) + (b as any) + (c as any)) as number; }",
    );
    assert!(!chained.contains(&add_any) && !chained.contains("BoxAny"), "{chained}");
    // The other operators coerce through a call that folds away.
    let other = body_of("function f(a: number, b: number): number { return ((a as any) - (b as any)) as number; }");
    assert!(!other.contains(&coerce) && !other.contains("BoxAny"), "{other}");
    // Comparisons keep their operator, minus the boxes.
    for op in ["<", "<=", ">", ">=", "===", "!==", "==", "!="] {
        let src = format!("function f(a: number, b: number): boolean {{ return (a as any) {op} (b as any); }}");
        let body = body_of(&src);
        assert!(!body.contains("BoxAny") && !body.contains(&loose), "{op}: {body}");
    }
}

#[test]
fn any_arithmetic_that_is_not_provably_numeric_is_left_alone() {
    let add_any = native_id("collections", "addAny");
    // One operand is an `any` value: a `valueOf` object, a `Number` object and a
    // coercing string are all such values, and keep the runtime path.
    for src in [
        "function f(a: any, b: number): any { return a + (b as any); }",
        "function f(a: number, b: any): any { return (a as any) + b; }",
        "function f(a: any, b: any): any { return a + b; }",
        // A sized number keeps its kind through the box: not folded.
        "function f(a: i32, b: number): any { return (a as any) + (b as any); }",
        // A string is not a number.
        "function f(a: string, b: number): any { return (a as any) + (b as any); }",
    ] {
        assert!(body_of(src).contains(&add_any), "{src}");
    }
    let compare = body_of("function f(a: any, b: number): boolean { return a < (b as any); }");
    assert!(compare.contains("BoxAny"), "{compare}");
}

#[test]
fn mutated_function_metadata_is_read_at_run_time() {
    let main_body = |src: &str| {
        let hir = check_ok(src);
        let main = hir.main.expect("main") as usize;
        format!("{:?}", hir.functions[main].body)
    };
    let untouched = main_body("function f(): void {} function main() { print(f.name); }");
    assert!(!untouched.contains("DynamicGet"), "{untouched}");
    for mutation in [
        "Object.defineProperty(f, \"name\", { value: \"g\" });",
        "Reflect.deleteProperty(f, \"name\");",
    ] {
        let body = main_body(&format!(
            "function f(): void {{}} function main() {{ {mutation} print(f.name); }}"
        ));
        assert!(body.contains("DynamicGet"), "{mutation}: {body}");
    }
}
