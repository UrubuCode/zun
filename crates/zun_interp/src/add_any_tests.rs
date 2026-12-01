//! `+` over `any` operands: the numeric fast path answers exactly what the
//! general arm answers, and every operand that is not a plain number still
//! reaches the general arm (ToPrimitive, `valueOf`, concatenation, BigInt).

use super::*;
use crate::collections::add_any::{self, FORCE_GENERAL_ADD};

/// Run `main` and return what it printed. With `force_general` the numeric fast
/// path declines everything, so the same program runs through the general arm.
fn run_lines(source: &str, force_general: bool) -> Vec<String> {
    let module = zun_compiler::compile(source).expect("compile the program");
    FORCE_GENERAL_ADD.with(|flag| flag.set(force_general));
    let mut output = CaptureOutput::default();
    let result = run(&module, &mut output);
    FORCE_GENERAL_ADD.with(|flag| flag.set(false));
    result.expect("run the program");
    output.lines
}

/// Run `source` on both paths, require identical output, and return it.
fn run_both(source: &str) -> Vec<String> {
    let fast = run_lines(source, false);
    let general = run_lines(source, true);
    assert_eq!(fast, general, "the fast path answered differently from the general arm");
    fast
}

const SHOW: &str = "function show(v: any): string { \
    if (Object.is(v, -0)) { return \"-0\"; } \
    return typeof v + \":\" + String(v); }";

#[test]
fn numeric_operands_answer_what_the_general_arm_answers() {
    let source = format!(
        "{SHOW} function main() {{ \
            const a: any = 2.5; const b: any = 4; \
            const ia: any = 7 as int; const ib: any = 5 as int; \
            const nz: any = -0; const pz: any = 0; \
            const nan: any = NaN; const inf: any = Infinity; const ninf: any = -Infinity; \
            const big: any = 9007199254740993 as i64; const one: any = 1 as i64; \
            const huge: any = 9223372036854775807 as i64; \
            print(show(ia + ib)); \
            print(show(a + b)); \
            print(show(ia + a)); \
            print(show(a + ib)); \
            print(show(nz + nz)); \
            print(show(nz + pz)); \
            print(show(nan + one)); \
            print(show(inf + ninf)); \
            print(show(inf + inf)); \
            print(show(ninf + one)); \
            print(show(big + one)); \
            print(show(huge + one)); \
            print(show(huge + huge)); \
        }}"
    );
    let lines = run_both(&source);
    assert_eq!(
        lines,
        [
            "number:12",
            "number:6.5",
            "number:9.5",
            "number:7.5",
            "-0",
            "number:0",
            "number:NaN",
            "number:NaN",
            "number:Infinity",
            "number:-Infinity",
            "number:9007199254740992",
            "number:9223372036854776000",
            "number:18446744073709552000",
        ]
    );
}

#[test]
fn the_sum_is_an_f64_float_whatever_the_operand_kinds() {
    use zun_il::NumKind;
    let mut heap = zun_gc::Heap::new();
    let _scope = unsafe { zun_gc::HeapScope::enter(&mut heap as *mut _) };
    let operands = [
        (Value::Int(5, NumKind::U8), Value::Float(1.5, NumKind::F32)),
        (Value::Int(-3, NumKind::I32), Value::Int(4, NumKind::I64)),
        (Value::Float(0.25, NumKind::F32), Value::Float(0.5, NumKind::F64)),
        (
            Value::Any(zun_core::Any::int(1 << 60)),
            Value::Int(1, NumKind::U64),
        ),
        (
            Value::Float(-0.0, NumKind::F64),
            Value::Any(zun_core::Any::float(-0.0)),
        ),
    ];
    for (left, right) in operands {
        let args = [left.clone(), right.clone()];
        let answered = add_any::try_numeric_add(&args).expect("two numbers must not decline");
        let Value::Any(any) = answered else {
            panic!("the sum must be an any");
        };
        let expected = match (&left, &right) {
            (Value::Int(a, _), Value::Float(b, _)) => *a as f64 + *b,
            (Value::Int(a, _), Value::Int(b, _)) => *a as f64 + *b as f64,
            (Value::Float(a, _), Value::Float(b, _)) => *a + *b,
            (Value::Any(a), Value::Int(b, _)) => a.as_int().unwrap() as f64 + *b as f64,
            (Value::Float(a, _), Value::Any(b)) => *a + b.as_float().unwrap(),
            _ => unreachable!(),
        };
        // The answer is a float, bit for bit what the shared helper builds.
        assert_eq!(any.tag(), zun_core::AnyTag::Float);
        assert_eq!(any.as_float().unwrap().to_bits(), expected.to_bits());
        let Value::Float(helper, kind) = add_any::add_numbers(expected, 0.0) else {
            panic!("the helper must build a float");
        };
        assert_eq!(kind, NumKind::F64);
        assert_eq!(helper.to_bits(), (expected + 0.0).to_bits());
    }
}

#[test]
fn a_non_numeric_operand_declines() {
    let mut heap = zun_gc::Heap::new();
    let _scope = unsafe { zun_gc::HeapScope::enter(&mut heap as *mut _) };
    let one = Value::Int(1, zun_il::NumKind::I64);
    for other in [
        Value::Str("x".into()),
        Value::Null,
        Value::Void,
        Value::Bool(true),
        Value::Any(zun_core::Any::null()),
        Value::Any(zun_core::Any::void()),
        Value::Any(zun_core::Any::bool(true)),
        Value::Any(zun_core::Any::object(0)),
    ] {
        assert!(add_any::try_numeric_add(&[one.clone(), other.clone()]).is_none());
        assert!(add_any::try_numeric_add(&[other, one.clone()]).is_none());
    }
    assert!(add_any::try_numeric_add(&[one.clone()]).is_none());
    assert!(add_any::try_numeric_add(&[one.clone(), one.clone(), one]).is_none());
}

#[test]
fn a_declined_operand_still_reaches_the_general_arm() {
    let source = format!(
        "{SHOW} function main() {{ \
            const one: any = 1; \
            const s: any = \"x\"; const o: any = {{}}; const arr: any = []; \
            const nul: any = null; const und: any = undefined; const t: any = true; \
            const b1: any = 1n; const b2: any = 2n; \
            print(show(one + s)); \
            print(show(one + o)); \
            print(show(one + arr)); \
            print(show(one + nul)); \
            print(show(one + und)); \
            print(show(one + t)); \
            print(show(b1 + b2)); \
            print(show(s + one)); \
            print(show(arr + one)); \
        }}"
    );
    let lines = run_both(&source);
    assert_eq!(
        lines,
        [
            "string:1x",
            "string:1[object Object]",
            "string:1",
            "number:1",
            "number:NaN",
            "number:2",
            "bigint:3",
            "string:x1",
            "string:1",
        ]
    );
}

#[test]
fn value_of_runs_exactly_once_per_object_operand() {
    let source = format!(
        "{SHOW} function main() {{ \
            let calls = 0; \
            const one: any = 1; \
            const o: any = {{ valueOf() {{ calls = calls + 1; return 5; }} }}; \
            print(show(one + o)); \
            print(String(calls)); \
            print(show(o + one)); \
            print(String(calls)); \
            print(show(o + o)); \
            print(String(calls)); \
        }}"
    );
    let lines = run_both(&source);
    assert_eq!(
        lines,
        ["number:6", "1", "number:6", "2", "number:10", "4"]
    );
}

#[test]
fn a_loop_of_numeric_adds_agrees_on_both_paths() {
    let source = "function main() { \
        const o: any = { s: 3, t: 0.5 }; \
        let acc: any = 0; \
        let i = 0; \
        while (i < 200) { acc = acc + o.s; acc = acc + o.t; i = i + 1; } \
        print(String(acc)); \
    }";
    assert_eq!(run_both(source), ["700"]);
}
