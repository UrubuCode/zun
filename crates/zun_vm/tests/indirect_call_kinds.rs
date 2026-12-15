//! A call through a function value answers the same whichever kind of value it
//! is.
//!
//! Tier 0 has a fast path for a *plain* function value (see
//! `zun_interp::call_fast`). Every other kind of callee must keep going through
//! the general path and answer correctly: a bound function, a proxy, a
//! generator function and its methods, a built-in method value, a `this`-taking
//! function, a rest-parameter function, a function box and an `any`-carried
//! callee. The expected lines are what node prints.
//!
//! Run with and without `ZUN_T0_NO_FAST_INDIRECT=1`: both must pass.

mod common;
use common::*;

fn lines(src: &str) -> Vec<String> {
    run_oxc(src)
}

#[test]
fn a_plain_function_value_is_called() {
    let out = lines(
        "function inc(x: number): number { return x + 1; }\n\
         const f = inc;\n\
         let s = 0;\n\
         for (let i = 0; i < 5; i = i + 1) { s = s + f(i); }\n\
         console.log(s);",
    );
    assert_eq!(out, ["15"]);
}

#[test]
fn a_closure_value_reads_its_capture() {
    let out = lines(
        "function make(k: number) { return (x: number) => x + k; }\n\
         const add = make(10);\n\
         console.log(add(1), add(2));",
    );
    assert_eq!(out, ["11 12"]);
}

#[test]
fn a_bound_function_is_called() {
    let out = lines(
        "function add(a: number, b: number): number { return a + b; }\n\
         const g = add.bind(null, 1);\n\
         console.log(g(2));",
    );
    assert_eq!(out, ["3"]);
}

#[test]
fn a_proxy_is_called_through_its_apply_trap() {
    let out = lines(
        "function target(a: number): number { return a + 1; }\n\
         const p: any = new Proxy(target, { apply(t: any, thisArg: any, args: any): any { return 50; } });\n\
         console.log(p(4));",
    );
    assert_eq!(out, ["50"]);
}

#[test]
fn a_proxy_without_a_trap_forwards_to_its_target() {
    let out = lines(
        "function target(a: number): number { return a + 1; }\n\
         const p: any = new Proxy(target, {});\n\
         console.log(p(4));",
    );
    assert_eq!(out, ["5"]);
}

#[test]
fn a_generator_function_value_makes_a_generator() {
    let out = lines(
        "function* g(n: number) { yield n; yield n + 1; }\n\
         const f = g;\n\
         const it = f(3);\n\
         console.log(it.next().value, it.next().value);",
    );
    assert_eq!(out, ["3 4"]);
}

#[test]
fn a_generator_method_value_resumes_the_generator() {
    let out = lines(
        "function* g() { yield 1; yield 2; }\n\
         const it = g();\n\
         const next: any = it.next;\n\
         console.log(next.call(it).value);",
    );
    assert_eq!(out, ["1"]);
}

#[test]
fn a_builtin_method_value_is_called_without_a_receiver() {
    let out = lines(
        "const m = Math.max;\n\
         console.log(m(1, 5, 3));",
    );
    assert_eq!(out, ["5"]);
}

#[test]
fn a_this_taking_function_does_not_swallow_its_first_argument() {
    let out = lines(
        "const f = function (this: any, a: number) { return a * 2; };\n\
         console.log(f(21));",
    );
    assert_eq!(out, ["42"]);
}

#[test]
fn a_rest_parameter_function_packs_its_arguments() {
    let out = lines(
        "const r = (...xs: number[]) => xs.length;\n\
         console.log(r(1, 2, 3));\n\
         const q: any = r;\n\
         console.log(q(1, 2, 3, 4));",
    );
    assert_eq!(out, ["3", "4"]);
}

#[test]
fn a_function_box_in_an_array_is_called() {
    let out = lines(
        "const fs: any[] = [(x: number) => x + 1];\n\
         const f = fs[0];\n\
         console.log(f(1));",
    );
    assert_eq!(out, ["2"]);
}

#[test]
fn an_any_carried_callee_is_called() {
    let out = lines(
        "const a: any = (x: number) => x + 1;\n\
         console.log(a(1));",
    );
    assert_eq!(out, ["2"]);
}

#[test]
fn an_omitted_default_parameter_keeps_its_sentinel() {
    // The caller passes fewer arguments than the callee declares; the default
    // prologue must still see the omitted-argument sentinel.
    let out = lines(
        "function d(a: number, b: number = 5): number { return a + b; }\n\
         const f: any = d;\n\
         console.log(f(1));\n\
         console.log(f(1, 2));",
    );
    assert_eq!(out, ["6", "3"]);
}

#[test]
fn a_surplus_argument_is_dropped() {
    let out = lines(
        "function one(a: number): number { return a + 1; }\n\
         const f: any = one;\n\
         console.log(f(1, 2, 3));",
    );
    assert_eq!(out, ["2"]);
}

#[test]
fn a_native_callback_of_each_kind_is_called() {
    // `map` reaches its callback through the native callback path, which has
    // its own plain-callee branch. Each kind must keep its own route.
    let out = lines(
        "function dbl(x: number): number { return x * 2; }\n\
         function add(a: number, b: number): number { return a + b; }\n\
         const k = 10;\n\
         console.log([1, 4, 9].map(Math.sqrt).join(','));\n\
         console.log([1, 2, 3].map(dbl).join(','));\n\
         console.log([1, 2, 3].map((x: number, i: number) => x * i).join(','));\n\
         console.log([1, 2, 3].map((x: number) => x + k).join(','));\n\
         console.log([1, 2, 3].map(add.bind(null, 100)).join(','));",
    );
    assert_eq!(out, ["1,2,3", "2,4,6", "0,2,6", "11,12,13", "101,102,103"]);
}
