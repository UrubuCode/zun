//! Integral loop-counter promotion (`zun_sema::loop_counters`): a `number`
//! counter that provably only holds exact integers counts in an integer slot --
//! the narrowest width its range proof allows;
//! everything that cannot be proven keeps f64 semantics.

use zun_interp::CaptureOutput;
use zun_sema::hir::{self, Stmt, Ty};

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

/// The checked type of the counter of every `for` in `function f`, in source order.
fn counter_types(src: &str) -> Vec<Ty> {
    fn collect(stmts: &[Stmt], locals: &[Ty], out: &mut Vec<Ty>) {
        for s in stmts {
            match s {
                Stmt::For { init, body, .. } => {
                    if let Some(init) = init {
                        if let Stmt::Let { slot, .. } | Stmt::BoxedLet { slot, .. } = &**init {
                            out.push(locals[*slot as usize]);
                        }
                    }
                    collect(body, locals, out);
                }
                Stmt::If {
                    then_body,
                    else_body,
                    ..
                } => {
                    collect(then_body, locals, out);
                    collect(else_body, locals, out);
                }
                Stmt::Group(body) | Stmt::While { body, .. } | Stmt::DoWhile { body, .. } => {
                    collect(body, locals, out)
                }
                _ => {}
            }
        }
    }
    let hir = check(src);
    let f = hir.functions.iter().find(|f| f.name == "f").expect("function f");
    let mut out = Vec::new();
    collect(&f.body, &f.locals, &mut out);
    out
}

const I64: Ty = Ty::Int(hir::IntKind::I64);
const I32: Ty = Ty::Int(hir::IntKind::I32);

#[test]
fn literal_bound_loop_is_promoted_and_runs() {
    let src = "function f(): number { let n = 0; for (let i: number = 0; i < 10; i = i + 1) { n = n + i; } return n; }\n\
               function main() { print(f()); }";
    assert_eq!(counter_types(src), [I32]);
    assert_eq!(run(src), ["45"]);
}

#[test]
fn array_length_bound_and_nested_loops_are_promoted() {
    let src = "function f(): number { let a: number[] = [1, 2, 3, 4]; let n = 0;\n\
               for (let i: number = 0; i < a.length; i = i + 1) {\n\
                 for (let j: number = 0; j < i; j = j + 1) { n = n + a[j] * i; } }\n\
               return n; }\n\
               function main() { print(f()); }";
    assert_eq!(counter_types(src), [I64, I64]);
    // i=1: 1*1; i=2: (1+2)*2; i=3: (1+2+3)*3
    assert_eq!(run(src), ["25"]);
}

#[test]
fn countdown_loop_is_promoted() {
    let src = "function f(): number { let n = 0; for (let i: number = 10; i >= 0; i = i - 2) { n = n + i; } return n; }\n\
               function main() { print(f()); }";
    assert_eq!(counter_types(src), [I32]);
    assert_eq!(run(src), ["30"]);
}

#[test]
fn non_integral_bound_keeps_f64_semantics() {
    let src = "function f(): number { let n = 0; for (let i: number = 0; i < 3.5; i = i + 1) { n = n + 1; } return n; }\n\
               function main() { print(f()); }";
    assert_eq!(counter_types(src), [Ty::F64]);
    // i = 0, 1, 2, 3 are all below 3.5: an integer bound of 3 would run 3 times.
    assert_eq!(run(src), ["4"]);
}

#[test]
fn number_parameter_bound_is_never_trusted() {
    let src = "function f(b: number): number { let n = 0; for (let i: number = 0; i < b; i = i + 1) { n = n + 1; } return n; }\n\
               function main() { print(f(3.5)); print(f(2)); print(f(0 / 0)); }";
    assert_eq!(counter_types(src), [Ty::F64]);
    assert_eq!(run(src), ["4", "2", "0"]);
}

#[test]
fn nan_bound_never_runs_the_body() {
    let src = "function f(): number { let n = 0; for (let i: number = 0; i < 0 / 0; i = i + 1) { n = n + 1; } return n; }\n\
               function main() { print(f()); }";
    assert_eq!(counter_types(src), [Ty::F64]);
    assert_eq!(run(src), ["0"]);
}

#[test]
fn closure_captured_counter_bails() {
    let src = "function f(): number { let n = 0; for (let i: number = 0; i < 3; i = i + 1) { const g = () => i; n = n + g(); } return n; }\n\
               function main() { print(f()); }";
    assert!(
        !counter_types(src).contains(&I64),
        "a captured counter must not be promoted"
    );
    assert_eq!(run(src), ["3"]);
}

#[test]
fn counter_assigned_in_body_bails() {
    let src = "function f(): number { let n = 0; for (let i: number = 0; i < 10; i = i + 1) { i = i + 1; n = n + 1; } return n; }\n\
               function main() { print(f()); }";
    assert_eq!(counter_types(src), [Ty::F64]);
    assert_eq!(run(src), ["5"]);
}

#[test]
fn promoted_and_unpromoted_loops_agree_on_a_non_trivial_accumulator() {
    let src = "function promoted(): number { let s = 0; for (let i: number = 0; i < 100000; i = i + 1) { s = s + i * 0.5 + i / 3 - (i % 7); } return s; }\n\
               function unproven(b: number): number { let s = 0; for (let i: number = 0; i < b; i = i + 1) { s = s + i * 0.5 + i / 3 - (i % 7); } return s; }\n\
               function main() { print(promoted()); print(unproven(100000)); }";
    let lines = run(src);
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0], lines[1], "promotion must not change a single bit");
    let mut expected = 0.0f64;
    for i in 0..100000 {
        let i = i as f64;
        expected = expected + i * 0.5 + i / 3.0 - (i % 7.0);
    }
    assert_eq!(lines[0], format!("{expected}"));
}

/// The width is the narrowest the proof allows, and the boundary is exact: a
/// counter that can reach 2^31 must stay 64-bit, because an `i32` step would
/// wrap there. Types only -- these loops are not run.
#[test]
fn the_width_boundary_is_two_to_the_thirty_first() {
    let under = "function f(): number { let n = 0;\n\
                 for (let i: number = 0; i < 2147483646; i = i + 1) { n = n + 1; } return n; }\n\
                 function main() { print(f()); }";
    assert_eq!(counter_types(under), [I32]);
    let over = "function f(): number { let n = 0;\n\
                for (let i: number = 0; i < 2147483647; i = i + 1) { n = n + 1; } return n; }\n\
                function main() { print(f()); }";
    assert_eq!(counter_types(over), [I64]);
}

// --- the index peel ---------------------------------------------------------
//
// A promoted counter used as an array index used to be converted back to `f64`
// and handed to `numberToIndex`, which converted it straight back: promotion
// made indexing *slower* than leaving the counter alone. `wrap_expr` now peels
// both sides off, but only when the counter provably cannot be negative,
// because `a[-1]` is a named property lookup and `numberToIndex` is what says
// so.

#[test]
fn an_upward_counter_indexes_without_converting() {
    let src = "function f(): number { let a: number[] = [10, 20, 30]; let n = 0;\n\
               for (let i: number = 0; i < 3; i = i + 1) { n = n + a[i]; } return n; }\n\
               function main() { print(f()); }";
    assert_eq!(counter_types(src), [I32]);
    assert_eq!(run(src), ["60"]);
}

#[test]
fn a_counter_that_starts_negative_still_goes_through_number_to_index() {
    // `a[-2]` and `a[-1]` are `undefined`, so the sum is NaN. Handing the raw
    // integer to the element read instead would be a different lookup, and the
    // peel must not apply here. The counter is still promoted; only the index
    // conversion stays.
    let src = "function f(): number { let a: number[] = [10, 20, 30]; let n = 0;\n\
               for (let i: number = -2; i < 3; i = i + 1) { n = n + a[i]; } return n; }\n\
               function main() { print(f()); }";
    assert_eq!(counter_types(src), [I32]);
    assert_eq!(run(src), ["NaN"]);
}

#[test]
fn a_downward_counter_still_goes_through_number_to_index() {
    // Counting down from a non-negative start never goes below the bound here,
    // but the proof `wrap_expr` uses is `start >= 0 && step > 0`, so this one
    // keeps the conversion. Asserted so the rule is pinned rather than
    // incidental: a later relaxation must come with its own argument.
    let src = "function f(): number { let a: number[] = [10, 20, 30]; let n = 0;\n\
               for (let i: number = 2; i >= 0; i = i - 1) { n = n + a[i]; } return n; }\n\
               function main() { print(f()); }";
    assert_eq!(counter_types(src), [I32]);
    assert_eq!(run(src), ["60"]);
}

#[test]
fn a_peeled_counter_is_still_a_number_everywhere_else() {
    // The peel replaces one `numberToIndex` call, not every read: the same
    // counter added to a float must still convert.
    let src = "function f(): number { let a: number[] = [10, 20, 30]; let n = 0.5;\n\
               for (let i: number = 0; i < 3; i = i + 1) { n = n + a[i] + i; } return n; }\n\
               function main() { print(f()); }";
    assert_eq!(counter_types(src), [I32]);
    assert_eq!(run(src), ["63.5"]);
}

#[test]
fn a_counter_indexing_past_the_end_still_reads_undefined() {
    let src = "function f(): number { let a: number[] = [10, 20]; let n = 0;\n\
               for (let i: number = 0; i < 4; i = i + 1) { n = n + a[i]; } return n; }\n\
               function main() { print(f()); }";
    assert_eq!(counter_types(src), [I32]);
    assert_eq!(run(src), ["NaN"]);
}
