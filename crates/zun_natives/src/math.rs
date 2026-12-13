//! `zun:math` — deterministic numeric intrinsics.

use crate::{Effects, NativeArg, NativeError, NativeFn, NativeTy::*, NativeValue, Sink};

fn float_arg(args: &[NativeArg], name: &str) -> Result<f64, NativeError> {
    match args.first() {
        Some(NativeArg::Float(value)) => Ok(*value),
        Some(NativeArg::Int(value)) => Ok(*value as f64),
        _ => Err(NativeError(format!("{name}: expected a number"))),
    }
}

fn abs(args: &[NativeArg], _: &mut dyn Sink) -> Result<NativeValue, NativeError> {
    Ok(NativeValue::Float(float_arg(args, "abs")?.abs()))
}

fn sqrt(args: &[NativeArg], _: &mut dyn Sink) -> Result<NativeValue, NativeError> {
    Ok(NativeValue::Float(float_arg(args, "sqrt")?.sqrt()))
}

fn cbrt(args: &[NativeArg], _: &mut dyn Sink) -> Result<NativeValue, NativeError> {
    Ok(NativeValue::Float(float_arg(args, "cbrt")?.cbrt()))
}

fn sign(args: &[NativeArg], _: &mut dyn Sink) -> Result<NativeValue, NativeError> {
    let value = float_arg(args, "sign")?;
    let result = if value.is_nan() || value == 0.0 {
        value
    } else if value.is_sign_positive() {
        1.0
    } else {
        -1.0
    };
    Ok(NativeValue::Float(result))
}

/// `Math.min` of two numbers: NaN propagates, `-0` is smaller than `+0`.
pub fn js_min(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else if a == 0.0 && b == 0.0 {
        if a.is_sign_negative() {
            a
        } else {
            b
        }
    } else if a < b {
        a
    } else {
        b
    }
}

/// `Math.max` of two numbers: NaN propagates, `+0` is larger than `-0`.
pub fn js_max(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else if a == 0.0 && b == 0.0 {
        if a.is_sign_positive() {
            a
        } else {
            b
        }
    } else if a > b {
        a
    } else {
        b
    }
}

/// `Math.random()`: a uniform value in `[0, 1)` from a per-thread xorshift64*
/// generator seeded from the clock (not cryptographic, like the specification).
///
/// The engine's only source of randomness. Tier 1 does not reimplement it:
/// `zun_jit_math_random` calls this function, so both tiers draw from the same
/// per-thread stream and the generator stays defined in exactly one place.
pub fn js_random() -> f64 {
    use std::cell::Cell;
    thread_local! {
        static STATE: Cell<u64> = const { Cell::new(0) };
    }
    STATE.with(|state| {
        let mut x = state.get();
        if x == 0 {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0x9E37_79B9_7F4A_7C15, |d| d.as_nanos() as u64);
            x = nanos | 1;
        }
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        state.set(x);
        let bits = x.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 11;
        bits as f64 / (1u64 << 53) as f64
    })
}

/// `Math.f16round`: round to the nearest IEEE half-precision value (ties to
/// even), widened back to a double.
fn f16_round(x: f64) -> f64 {
    if x.is_nan() || x.is_infinite() || x == 0.0 {
        return x;
    }
    let magnitude = x.abs();
    // Past the largest half (65504) plus half an ulp, the value rounds to infinity.
    if magnitude >= 65520.0 {
        return f64::INFINITY.copysign(x);
    }
    // Subnormal halves share the quantum 2^-24; a normal half keeps 10 fraction bits.
    let exponent = (magnitude.log2().floor() as i32).max(-14);
    let quantum = 2f64.powi(exponent - 10);
    (magnitude / quantum).round_ties_even() * quantum * x.signum()
}

/// `Math.<name>.apply(null, values)`: variadic `min`/`max`/`hypot` fold over
/// all values; fixed-arity functions use the leading values (missing = NaN).
/// Returns `None` for an unknown function name.
pub fn apply_math(name: &str, values: &[f64]) -> Option<f64> {
    match name {
        "min" => return Some(values.iter().fold(f64::INFINITY, |acc, &v| js_min(acc, v))),
        "max" => {
            return Some(
                values
                    .iter()
                    .fold(f64::NEG_INFINITY, |acc, &v| js_max(acc, v)),
            )
        }
        "hypot" => {
            if values.iter().any(|v| v.is_infinite()) {
                return Some(f64::INFINITY);
            }
            if values.iter().any(|v| v.is_nan()) {
                return Some(f64::NAN);
            }
            let max = values.iter().fold(0.0f64, |acc, v| acc.max(v.abs()));
            if max == 0.0 {
                return Some(0.0);
            }
            // Scaled Kahan summation, as in V8's MathHypot.
            let mut sum = 0.0f64;
            let mut compensation = 0.0f64;
            for v in values {
                let n = v.abs() / max;
                let summand = n * n - compensation;
                let preliminary = sum + summand;
                compensation = (preliminary - sum) - summand;
                sum = preliminary;
            }
            return Some(sum.sqrt() * max);
        }
        _ => {}
    }
    match name {
        "random" => return Some(js_random()),
        "f16round" => return Some(f16_round(values.first().copied().unwrap_or(f64::NAN))),
        _ => {}
    }
    let native_name = if name == "abs" {
        "abs".to_string()
    } else {
        format!("{name}Number")
    };
    let (_, native) = crate::resolve("math", &native_name)?;
    let mut args: Vec<NativeArg> = Vec::new();
    for i in 0..native.params.len() {
        args.push(NativeArg::Float(values.get(i).copied().unwrap_or(f64::NAN)));
    }
    struct NullSink;
    impl Sink for NullSink {
        fn println(&mut self, _line: &str) {}
    }
    match (native.imp)(&args, &mut NullSink) {
        Ok(NativeValue::Float(v)) => Some(v),
        _ => None,
    }
}

fn min(args: &[NativeArg], _: &mut dyn Sink) -> Result<NativeValue, NativeError> {
    let left = float_arg(args, "min")?;
    let right = match args.get(1) {
        Some(NativeArg::Float(value)) => *value,
        Some(NativeArg::Int(value)) => *value as f64,
        _ => return Err(NativeError("min: expected two numbers".to_string())),
    };
    Ok(NativeValue::Float(js_min(left, right)))
}

fn max(args: &[NativeArg], _: &mut dyn Sink) -> Result<NativeValue, NativeError> {
    let left = float_arg(args, "max")?;
    let right = match args.get(1) {
        Some(NativeArg::Float(value)) => *value,
        Some(NativeArg::Int(value)) => *value as f64,
        _ => return Err(NativeError("max: expected two numbers".to_string())),
    };
    Ok(NativeValue::Float(js_max(left, right)))
}

fn receiver_value(args: &[NativeArg], _: &mut dyn Sink) -> Result<NativeValue, NativeError> {
    match args.get(1) {
        Some(NativeArg::Float(value)) => Ok(NativeValue::Float(*value)),
        Some(NativeArg::Int(value)) => Ok(NativeValue::Float(*value as f64)),
        _ => Err(NativeError(
            "receiverValue: expected a numeric value".to_string(),
        )),
    }
}

fn unary_float(
    args: &[NativeArg],
    name: &str,
    operation: fn(f64) -> f64,
) -> Result<NativeValue, NativeError> {
    let value = match args.first() {
        Some(NativeArg::Float(value)) => *value,
        Some(NativeArg::Int(value)) => *value as f64,
        _ => return Err(NativeError(format!("{name}: expected a number"))),
    };
    Ok(NativeValue::Float(operation(value)))
}

fn floor(args: &[NativeArg], _: &mut dyn Sink) -> Result<NativeValue, NativeError> {
    unary_float(args, "floor", f64::floor)
}

fn ceil(args: &[NativeArg], _: &mut dyn Sink) -> Result<NativeValue, NativeError> {
    unary_float(args, "ceil", f64::ceil)
}

/// `Math.round`: halves go toward +Infinity, and a zero result keeps the sign
/// of the input. Deliberately not `floor(x + 0.5)`: for `0.49999999999999994`
/// the addition rounds up to exactly `1.0`, where JS answers 0. Taking the
/// fractional part keeps the comparison exact.
pub fn js_round(x: f64) -> f64 {
    let truncated = x.floor();
    // NaN and the infinities fall out of this untouched.
    let rounded = if x - truncated >= 0.5 {
        truncated + 1.0
    } else {
        truncated
    };
    if rounded == 0.0 {
        // -0.4 rounds to -0, not +0; +0 and -0 pass through unchanged.
        0.0f64.copysign(x)
    } else {
        rounded
    }
}

fn round(args: &[NativeArg], _: &mut dyn Sink) -> Result<NativeValue, NativeError> {
    unary_float(args, "round", js_round)
}

fn trunc(args: &[NativeArg], _: &mut dyn Sink) -> Result<NativeValue, NativeError> {
    unary_float(args, "trunc", f64::trunc)
}

fn pow(args: &[NativeArg], _: &mut dyn Sink) -> Result<NativeValue, NativeError> {
    let base = float_arg(args, "pow")?;
    let exponent = match args.get(1) {
        Some(NativeArg::Float(value)) => *value,
        Some(NativeArg::Int(value)) => *value as f64,
        _ => return Err(NativeError("pow: expected two numbers".to_string())),
    };
    // ECMAScript Number::exponentiate differs from IEEE `pow` at the edges:
    // a NaN exponent is NaN even for base 1, and |base| == 1 with an infinite
    // exponent is NaN.
    if exponent.is_nan() || (base.abs() == 1.0 && exponent.is_infinite()) {
        return Ok(NativeValue::Float(f64::NAN));
    }
    Ok(NativeValue::Float(base.powf(exponent)))
}

/// ECMAScript ToInt32 of a double (wraps modulo 2^32; NaN/Infinity give 0).
pub fn to_int32(value: f64) -> i32 {
    if !value.is_finite() {
        return 0;
    }
    let wrapped = value.trunc().rem_euclid(4294967296.0);
    (wrapped as u64 as u32) as i32
}

fn imul(args: &[NativeArg], _: &mut dyn Sink) -> Result<NativeValue, NativeError> {
    let a = float_arg(args, "imul")?;
    let b = match args.get(1) {
        Some(NativeArg::Float(value)) => *value,
        Some(NativeArg::Int(value)) => *value as f64,
        _ => return Err(NativeError("imul: expected two numbers".to_string())),
    };
    Ok(NativeValue::Float(
        to_int32(a).wrapping_mul(to_int32(b)) as f64
    ))
}

fn clz32(args: &[NativeArg], _: &mut dyn Sink) -> Result<NativeValue, NativeError> {
    let value = float_arg(args, "clz32")?;
    Ok(NativeValue::Float(
        (to_int32(value) as u32).leading_zeros() as f64
    ))
}

fn sin(args: &[NativeArg], _: &mut dyn Sink) -> Result<NativeValue, NativeError> {
    unary_float(args, "sin", f64::sin)
}

fn cos(args: &[NativeArg], _: &mut dyn Sink) -> Result<NativeValue, NativeError> {
    unary_float(args, "cos", f64::cos)
}

fn exp(args: &[NativeArg], _: &mut dyn Sink) -> Result<NativeValue, NativeError> {
    unary_float(args, "exp", f64::exp)
}

fn log(args: &[NativeArg], _: &mut dyn Sink) -> Result<NativeValue, NativeError> {
    unary_float(args, "log", f64::ln)
}

fn log10(args: &[NativeArg], _: &mut dyn Sink) -> Result<NativeValue, NativeError> {
    unary_float(args, "log10", f64::log10)
}

fn log2(args: &[NativeArg], _: &mut dyn Sink) -> Result<NativeValue, NativeError> {
    unary_float(args, "log2", f64::log2)
}

fn expm1(args: &[NativeArg], _: &mut dyn Sink) -> Result<NativeValue, NativeError> {
    unary_float(args, "expm1", f64::exp_m1)
}

fn log1p(args: &[NativeArg], _: &mut dyn Sink) -> Result<NativeValue, NativeError> {
    unary_float(args, "log1p", f64::ln_1p)
}

fn sinh(args: &[NativeArg], _: &mut dyn Sink) -> Result<NativeValue, NativeError> {
    unary_float(args, "sinh", f64::sinh)
}

fn cosh(args: &[NativeArg], _: &mut dyn Sink) -> Result<NativeValue, NativeError> {
    unary_float(args, "cosh", f64::cosh)
}

fn tanh(args: &[NativeArg], _: &mut dyn Sink) -> Result<NativeValue, NativeError> {
    unary_float(args, "tanh", f64::tanh)
}

fn asinh(args: &[NativeArg], _: &mut dyn Sink) -> Result<NativeValue, NativeError> {
    unary_float(args, "asinh", f64::asinh)
}

fn acosh(args: &[NativeArg], _: &mut dyn Sink) -> Result<NativeValue, NativeError> {
    unary_float(args, "acosh", f64::acosh)
}

fn atanh(args: &[NativeArg], _: &mut dyn Sink) -> Result<NativeValue, NativeError> {
    unary_float(args, "atanh", fdlibm_atanh)
}

/// fdlibm `atanh`: computed on `|x|` and sign-restored, so it is exactly odd
/// (Rust's `f64::atanh` is not symmetric for negative inputs).
fn fdlibm_atanh(x: f64) -> f64 {
    let a = x.abs();
    let value = if a < 0.5 {
        let t = a + a;
        0.5 * (t + t * a / (1.0 - a)).ln_1p()
    } else {
        0.5 * ((a + a) / (1.0 - a)).ln_1p()
    };
    if a > 1.0 || x.is_nan() {
        return f64::NAN;
    }
    if a == 1.0 {
        return f64::INFINITY.copysign(x);
    }
    value.copysign(x)
}

fn asin(args: &[NativeArg], _: &mut dyn Sink) -> Result<NativeValue, NativeError> {
    unary_float(args, "asin", f64::asin)
}

fn acos(args: &[NativeArg], _: &mut dyn Sink) -> Result<NativeValue, NativeError> {
    unary_float(args, "acos", f64::acos)
}

fn atan(args: &[NativeArg], _: &mut dyn Sink) -> Result<NativeValue, NativeError> {
    unary_float(args, "atan", f64::atan)
}

fn fround(args: &[NativeArg], _: &mut dyn Sink) -> Result<NativeValue, NativeError> {
    unary_float(args, "fround", |x| x as f32 as f64)
}

fn tan(args: &[NativeArg], _: &mut dyn Sink) -> Result<NativeValue, NativeError> {
    unary_float(args, "tan", f64::tan)
}

fn atan2(args: &[NativeArg], _: &mut dyn Sink) -> Result<NativeValue, NativeError> {
    let y = float_arg(args, "atan2")?;
    let x = match args.get(1) {
        Some(NativeArg::Float(value)) => *value,
        Some(NativeArg::Int(value)) => *value as f64,
        _ => return Err(NativeError("atan2: expected two numbers".to_string())),
    };
    Ok(NativeValue::Float(y.atan2(x)))
}

fn hypot(args: &[NativeArg], _: &mut dyn Sink) -> Result<NativeValue, NativeError> {
    let left = float_arg(args, "hypot")?;
    let right = match args.get(1) {
        Some(NativeArg::Float(value)) => *value,
        Some(NativeArg::Int(value)) => *value as f64,
        _ => return Err(NativeError("hypot: expected two numbers".to_string())),
    };
    Ok(NativeValue::Float(
        apply_math("hypot", &[left, right]).unwrap_or(f64::NAN),
    ))
}

/// The runtime-backed numeric portion of the standard library.
pub const MODULE: crate::Module = crate::Module {
    name: "math",
    functions: &[
        NativeFn {
            name: "abs",
            params: &[F64],
            ret: F64,
            effects: Effects::CANNOT_RAISE,
            imp: abs,
        },
        NativeFn {
            name: "sqrt",
            params: &[F64],
            ret: F64,
            effects: Effects::CANNOT_RAISE,
            imp: sqrt,
        },
        NativeFn {
            name: "min",
            params: &[F64, F64],
            ret: F64,
            effects: Effects::CANNOT_RAISE,
            imp: min,
        },
        NativeFn {
            name: "max",
            params: &[F64, F64],
            ret: F64,
            effects: Effects::CANNOT_RAISE,
            imp: max,
        },
        NativeFn {
            name: "sqrtNumber",
            params: &[F64],
            ret: F64,
            effects: Effects::CANNOT_RAISE,
            imp: sqrt,
        },
        NativeFn {
            name: "cbrtNumber",
            params: &[F64],
            ret: F64,
            effects: Effects::CANNOT_RAISE,
            imp: cbrt,
        },
        NativeFn {
            name: "signNumber",
            params: &[F64],
            ret: F64,
            effects: Effects::CANNOT_RAISE,
            imp: sign,
        },
        NativeFn {
            name: "minNumber",
            params: &[F64, F64],
            ret: F64,
            effects: Effects::CANNOT_RAISE,
            imp: min,
        },
        NativeFn {
            name: "maxNumber",
            params: &[F64, F64],
            ret: F64,
            effects: Effects::CANNOT_RAISE,
            imp: max,
        },
        NativeFn {
            name: "floor",
            params: &[F64],
            ret: F64,
            effects: Effects::CANNOT_RAISE,
            imp: floor,
        },
        NativeFn {
            name: "ceil",
            params: &[F64],
            ret: F64,
            effects: Effects::CANNOT_RAISE,
            imp: ceil,
        },
        NativeFn {
            name: "round",
            params: &[F64],
            ret: F64,
            effects: Effects::CANNOT_RAISE,
            imp: round,
        },
        NativeFn {
            name: "floorNumber",
            params: &[F64],
            ret: F64,
            effects: Effects::CANNOT_RAISE,
            imp: floor,
        },
        NativeFn {
            name: "ceilNumber",
            params: &[F64],
            ret: F64,
            effects: Effects::CANNOT_RAISE,
            imp: ceil,
        },
        NativeFn {
            name: "roundNumber",
            params: &[F64],
            ret: F64,
            effects: Effects::CANNOT_RAISE,
            imp: round,
        },
        NativeFn {
            name: "truncNumber",
            params: &[F64],
            ret: F64,
            effects: Effects::CANNOT_RAISE,
            imp: trunc,
        },
        NativeFn {
            name: "receiverValue",
            params: &[Opaque, F64],
            ret: F64,
            effects: Effects::DEFAULT,
            imp: receiver_value,
        },
        NativeFn {
            name: "powNumber",
            params: &[F64, F64],
            ret: F64,
            effects: Effects::CANNOT_RAISE,
            imp: pow,
        },
        NativeFn {
            name: "sinNumber",
            params: &[F64],
            ret: F64,
            effects: Effects::CANNOT_RAISE,
            imp: sin,
        },
        NativeFn {
            name: "cosNumber",
            params: &[F64],
            ret: F64,
            effects: Effects::CANNOT_RAISE,
            imp: cos,
        },
        NativeFn {
            name: "expNumber",
            params: &[F64],
            ret: F64,
            effects: Effects::CANNOT_RAISE,
            imp: exp,
        },
        NativeFn {
            name: "logNumber",
            params: &[F64],
            ret: F64,
            effects: Effects::CANNOT_RAISE,
            imp: log,
        },
        NativeFn {
            name: "log10Number",
            params: &[F64],
            ret: F64,
            effects: Effects::CANNOT_RAISE,
            imp: log10,
        },
        NativeFn {
            name: "log2Number",
            params: &[F64],
            ret: F64,
            effects: Effects::CANNOT_RAISE,
            imp: log2,
        },
        NativeFn {
            name: "expm1Number",
            params: &[F64],
            ret: F64,
            effects: Effects::CANNOT_RAISE,
            imp: expm1,
        },
        NativeFn {
            name: "log1pNumber",
            params: &[F64],
            ret: F64,
            effects: Effects::CANNOT_RAISE,
            imp: log1p,
        },
        NativeFn {
            name: "sinhNumber",
            params: &[F64],
            ret: F64,
            effects: Effects::CANNOT_RAISE,
            imp: sinh,
        },
        NativeFn {
            name: "coshNumber",
            params: &[F64],
            ret: F64,
            effects: Effects::CANNOT_RAISE,
            imp: cosh,
        },
        NativeFn {
            name: "tanhNumber",
            params: &[F64],
            ret: F64,
            effects: Effects::CANNOT_RAISE,
            imp: tanh,
        },
        NativeFn {
            name: "asinhNumber",
            params: &[F64],
            ret: F64,
            effects: Effects::CANNOT_RAISE,
            imp: asinh,
        },
        NativeFn {
            name: "acoshNumber",
            params: &[F64],
            ret: F64,
            effects: Effects::CANNOT_RAISE,
            imp: acosh,
        },
        NativeFn {
            name: "atanhNumber",
            params: &[F64],
            ret: F64,
            effects: Effects::CANNOT_RAISE,
            imp: atanh,
        },
        NativeFn {
            name: "tanNumber",
            params: &[F64],
            ret: F64,
            effects: Effects::CANNOT_RAISE,
            imp: tan,
        },
        NativeFn {
            name: "atan2Number",
            params: &[F64, F64],
            ret: F64,
            effects: Effects::CANNOT_RAISE,
            imp: atan2,
        },
        NativeFn {
            name: "hypotNumber",
            params: &[F64, F64],
            ret: F64,
            effects: Effects::CANNOT_RAISE,
            imp: hypot,
        },
        NativeFn {
            name: "imulNumber",
            params: &[F64, F64],
            ret: F64,
            effects: Effects::DEFAULT,
            imp: imul,
        },
        NativeFn {
            name: "clz32Number",
            params: &[F64],
            ret: F64,
            effects: Effects::DEFAULT,
            imp: clz32,
        },
        NativeFn {
            name: "asinNumber",
            params: &[F64],
            ret: F64,
            effects: Effects::DEFAULT,
            imp: asin,
        },
        NativeFn {
            name: "acosNumber",
            params: &[F64],
            ret: F64,
            effects: Effects::DEFAULT,
            imp: acos,
        },
        NativeFn {
            name: "atanNumber",
            params: &[F64],
            ret: F64,
            effects: Effects::DEFAULT,
            imp: atan,
        },
        NativeFn {
            name: "froundNumber",
            params: &[F64],
            ret: F64,
            effects: Effects::DEFAULT,
            imp: fround,
        },
    ],
};

/// `Math.f16round(x)` for the `mathLate` group (see `math_late.rs`: the `math`
/// group's dispatch ids are frozen, so the entry lives there and the
/// implementation stays here beside its siblings).
pub(crate) fn f16round_late(
    args: &[NativeArg],
    _: &mut dyn Sink,
) -> Result<NativeValue, NativeError> {
    unary_float(args, "f16round", f16_round)
}

/// `Math.random()` for the `mathLate` group.
pub(crate) fn random_late(
    _: &[NativeArg],
    _: &mut dyn Sink,
) -> Result<NativeValue, NativeError> {
    Ok(NativeValue::Float(js_random()))
}
