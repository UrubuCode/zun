//! Tiny free-function inlining (`zun_sema::inline`): a call to a one-`return`
//! free function with literal/local arguments is replaced by the callee's
//! expression, so the IL has no `call` for that site. Every veto is pinned by
//! a program that still runs correctly with the call left in place.

use zun_interp::CaptureOutput;
use zun_sema::hir;

fn check(src: &str) -> hir::Program {
    let mut diags = Vec::new();
    let ast = zun_syntax::oxc::parse_subset(src, true)
        .unwrap_or_else(|errors| panic!("parse errors: {errors:?}"));
    let hir = zun_sema::check(src, &ast, &mut diags);
    assert!(diags.is_empty(), "sema errors: {diags:?}");
    hir
}

fn run(src: &str) -> Vec<String> {
    let module = zun_ilgen::lower(&check(src));
    let mut out = CaptureOutput::default();
    zun_vm::execute_with(&module.write(), &mut out).expect("program should run");
    out.lines
}

/// The number of plain `call` instructions in the IL body of `function name`.
fn calls_in(src: &str, name: &str) -> usize {
    let module = zun_ilgen::lower(&check(src));
    let method = module
        .tables
        .method_defs
        .iter()
        .find(|m| module.strings.get(m.name) == name)
        .unwrap_or_else(|| panic!("no function {name}"));
    let body = zun_module::read_body(&module.code, method.body_offset).expect("body");
    zun_il::disassemble(body.code)
        .expect("disassembly")
        .lines()
        .filter(|l| l.split_once(": ").is_some_and(|(_, ins)| ins == "call" || ins.starts_with("call ")))
        .count()
}

#[test]
fn tiny_free_function_is_inlined_and_runs() {
    let src = "function add3(x: number): number { return x + 3; }\n\
               function f(a: number): number { return add3(a) * 2; }\n\
               function main() { print(f(4)); }";
    assert_eq!(calls_in(src, "f"), 0);
    assert_eq!(run(src), ["14"]);
}

#[test]
fn literal_argument_is_inlined() {
    let src = "function add3(x: number): number { return x + 3; }\n\
               function f(): number { return add3(10); }\n\
               function main() { print(f()); }";
    assert_eq!(calls_in(src, "f"), 0);
    assert_eq!(run(src), ["13"]);
}

#[test]
fn argument_used_twice_is_right() {
    let src = "function dbl(x: number): number { return x + x; }\n\
               function f(a: number): number { return dbl(a) + dbl(a + 1 - 1); }\n\
               function main() { print(f(7)); }";
    // `dbl(a)` is inlined; `dbl(a + 1 - 1)` has a non-trivial argument and stays.
    assert_eq!(calls_in(src, "f"), 1);
    assert_eq!(run(src), ["28"]);
}

#[test]
fn argument_modified_by_the_surrounding_expression() {
    let src = "function dbl(x: number): number { return x + x; }\n\
               function f(): number { let x: number = 1; let y: number = dbl(x) + (x = 10); return y; }\n\
               function g(): number { let x: number = 1; let y: number = (x = 10) + dbl(x); return y; }\n\
               function main() { print(f()); print(g()); }";
    assert_eq!(calls_in(src, "f"), 0);
    assert_eq!(calls_in(src, "g"), 0);
    // dbl(1) + 10, then 10 + dbl(10).
    assert_eq!(run(src), ["12", "30"]);
}

#[test]
fn inlined_call_in_a_loop_runs() {
    let src = "function add3(x: number): number { return x + 3; }\n\
               function f(): number { let s: number = 0; for (let i: number = 0; i < 10; i = i + 1) { s = add3(s); } return s; }\n\
               function main() { print(f()); }";
    assert_eq!(calls_in(src, "f"), 0);
    assert_eq!(run(src), ["30"]);
}

/// A program where `f` calls `callee` once with a local; the call must stay.
fn assert_call_stays(decls: &str, call: &str, expected: &str) {
    let src = format!(
        "{decls}\nfunction f(a: number): number {{ return {call}; }}\nfunction main() {{ print(f(5)); }}"
    );
    assert_eq!(calls_in(&src, "f"), 1, "the call must not be inlined:\n{src}");
    assert_eq!(run(&src), [expected]);
}

#[test]
fn recursive_callee_bails() {
    assert_call_stays(
        "function fact(n: number): number { return n <= 1 ? 1 : n * fact(n - 1); }",
        "fact(a)",
        "120",
    );
}

#[test]
fn try_catch_callee_bails() {
    assert_call_stays(
        "function g(x: number): number { try { return x + 1; } catch (e) { return 0; } }",
        "g(a)",
        "6",
    );
}

#[test]
fn two_statement_callee_bails() {
    assert_call_stays(
        "function g(x: number): number { let y: number = x + 1; return y; }",
        "g(a)",
        "6",
    );
}

#[test]
fn default_parameter_callee_bails() {
    assert_call_stays(
        "function g(x: number, y: number = 2): number { return x + y; }",
        "g(a, 1)",
        "6",
    );
}

#[test]
fn rest_parameter_callee_bails() {
    let src = "function g(...xs: number[]): number { return xs.length; }\n\
               function f(a: number): number { return g(a, a); }\n\
               function main() { print(f(5)); }";
    assert_eq!(run(src), ["2"]);
}

#[test]
fn argument_that_is_a_call_bails() {
    // The inner call is inlined (local argument); the outer then has a
    // compound argument and stays: exactly one call remains.
    let src = "function add3(x: number): number { return x + 3; }\n\
               function f(a: number): number { return add3(add3(a)); }\n\
               function main() { print(f(5)); }";
    assert_eq!(calls_in(src, "f"), 1);
    assert_eq!(run(src), ["11"]);
}

#[test]
fn captured_variable_callee_bails() {
    let src = "let g: number = 100;\n\
               function addg(x: number): number { return x + g; }\n\
               function f(a: number): number { return addg(a); }\n\
               g = 200;
\n               print(f(5));";
    assert_eq!(calls_in(src, "f"), 1);
    assert_eq!(run(src), ["205"]);
}

#[test]
fn oversized_callee_bails() {
    // Nine leaves and eight `+` nodes: 17 nodes, one over the limit.
    assert_call_stays(
        "function big(x: number): number { return x + x + x + x + x + x + x + x + x; }",
        "big(a)",
        "45",
    );
}

#[test]
fn callee_at_the_size_limit_is_inlined() {
    // Eight leaves and seven `+` nodes: 15 nodes.
    let src = "function big(x: number): number { return x + x + x + x + x + x + x + x; }\n\
               function f(a: number): number { return big(a); }\n\
               function main() { print(f(5)); }";
    assert_eq!(calls_in(src, "f"), 0);
    assert_eq!(run(src), ["40"]);
}
