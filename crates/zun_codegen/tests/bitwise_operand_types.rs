//! ToInt32 / ToUint32 coercion of bitwise operands, by operand type.
//!
//! The `fmod`-based coercion exists for an `f64` operand. An integer-typed
//! operand (or an exact conversion from a <=32-bit integer, or a literal) skips
//! it and narrows with `conv`. Both paths must produce the JS result, and Tier 0
//! and Tier 1 must agree on each. Expected values are computed by a reference
//! ToInt32 below; `tests/numeric/int32-uint32-bitwise.ts` and
//! `tests/numeric/bitwise-operand-types.ts` pin the same results against Node.

mod common;
use common::*;

use zun_codegen::RetVal;
use zun_interp::value::Value;

/// ECMAScript ToInt32 (also valid as the low 32 bits for ToUint32).
fn to_i32(x: f64) -> i32 {
    if !x.is_finite() {
        return 0;
    }
    (x.trunc() % 4294967296.0) as i64 as i32
}

fn js_op(op: &str, a: f64, b: f64) -> f64 {
    match op {
        "&" => (to_i32(a) & to_i32(b)) as f64,
        "|" => (to_i32(a) | to_i32(b)) as f64,
        "^" => (to_i32(a) ^ to_i32(b)) as f64,
        "<<" => to_i32(a).wrapping_shl(to_i32(b) as u32 & 31) as f64,
        ">>" => (to_i32(a) >> (to_i32(b) as u32 & 31)) as f64,
        ">>>" => ((to_i32(a) as u32) >> (to_i32(b) as u32 & 31)) as f64,
        _ => unreachable!(),
    }
}

/// Run `main` on both tiers, require agreement, and return the shared number.
fn run_both(src: &str) -> f64 {
    let module = compile(src);
    let entry = module.entry_point.expect("entry point").rid();
    let jit = zun_codegen::Jit::compile(&module).expect("jit compiles");
    assert!(jit.is_compiled(entry), "entry must be JIT-eligible:\n{src}");
    let jit_result = jit.call_entry(entry).expect("jit call");
    let interp_result = interp_entry(&module);
    match (jit_result, interp_result) {
        (RetVal::Float(a), Value::Float(b, _)) => {
            assert!(a == b || (a.is_nan() && b.is_nan()), "JIT {a} vs interp {b}:\n{src}");
            a
        }
        (a, b) => panic!("unexpected results JIT {a:?} vs interp {b:?}:\n{src}"),
    }
}

const OPS: [&str; 6] = ["&", "|", "^", "<<", ">>", ">>>"];

/// Operand sources: (declaration of `x`, the number it holds, an expression for
/// `x` as a `number`).
fn operands() -> Vec<(&'static str, f64, &'static str)> {
    vec![
        // f64 operand: the fmod path.
        ("let x: number = -1;", -1.0, "x"),
        ("let x: number = 4294967295;", 4294967295.0, "x"),
        ("let x: number = NaN;", f64::NAN, "x"),
        ("let x: number = Infinity;", f64::INFINITY, "x"),
        ("let x: number = -Infinity;", f64::NEG_INFINITY, "x"),
        ("let x: number = 1e21;", 1e21, "x"),
        ("let x: number = 9007199254740993;", 9007199254740992.0, "x"),
        ("let x: number = 3.9;", 3.9, "x"),
        // <=32-bit integer converted to number: the peeled path.
        ("let n: int = -5; let x: number = n as number;", -5.0, "(n as number)"),
        ("let n: int = -1; let x: number = n as number;", -1.0, "(n as number)"),
        ("let n: i8 = -128; let x: number = n as number;", -128.0, "(n as number)"),
        ("let n: u32 = 4294967295; let x: number = n as number;", 4294967295.0, "(n as number)"),
        // 64-bit integer converted to number: not peeled, still fmod.
        ("let n: i64 = 5000000000; let x: number = n as number;", 5000000000.0, "(n as number)"),
        ("let n: i64 = -5000000001; let x: number = n as number;", -5000000001.0, "(n as number)"),
        ("let n: i64 = 9007199254740993; let x: number = n as number;", 9007199254740992.0, "(n as number)"),
    ]
}

#[test]
fn binary_operators_match_js_for_every_operand_kind() {
    for (decl, value, expr) in operands() {
        for op in OPS {
            for (rhs_src, rhs) in [("3", 3.0), ("-7", -7.0), ("255", 255.0), ("4294967297", 4294967297.0), ("0", 0.0)] {
                // The operand on the left, then on the right.
                let left = format!("function main(): number {{ {decl} return {expr} {op} {rhs_src}; }}");
                assert_eq!(run_both(&left), js_op(op, value, rhs), "{decl} x {op} {rhs_src}");
                let right = format!("function main(): number {{ {decl} return {rhs_src} {op} {expr}; }}");
                assert_eq!(run_both(&right), js_op(op, rhs, value), "{decl} {rhs_src} {op} x");
            }
        }
    }
}

#[test]
fn unary_not_matches_js_for_every_operand_kind() {
    for (decl, value, expr) in operands() {
        let src = format!("function main(): number {{ {decl} return ~{expr}; }}");
        assert_eq!(run_both(&src), !to_i32(value) as f64, "~ {decl}");
    }
}

#[test]
fn the_f64_edges_the_fmod_exists_for() {
    let cases = [
        ("(-1) >>> 0", 4294967295.0),
        ("NaN | 0", 0.0),
        ("Infinity | 0", 0.0),
        ("-Infinity >>> 0", 0.0),
        ("9223372036854775808 | 0", 0.0),
        ("1e21 | 0", -559939584.0),
        ("9007199254740993 & 255", 0.0),
    ];
    for (expr, expected) in cases {
        let src = format!("function main(): number {{ return {expr}; }}");
        assert_eq!(run_both(&src), expected, "{expr}");
    }
}
