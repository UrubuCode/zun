//! The `zun_jit_*` thunks an ahead-of-time (AOT) executable can call.
//!
//! An AOT object is linked by a real linker against the `zun_vm` static
//! library, so every host symbol it references must exist there under its
//! plain C name. The in-process JIT needs no such thing: it registers function
//! addresses with `builder.symbol(..)`. A thunk is therefore callable from AOT
//! code only if it is defined here, inside [`aot_thunks!`], which does two
//! things at once so they cannot drift apart:
//!
//! * puts `#[no_mangle]` on the function, so the symbol survives into the
//!   staticlib under its own name; and
//! * records the name in [`AOT_THUNKS`], which `compile_object` consults: a
//!   method whose lowering imports any other `zun_jit_*` symbol is left on the
//!   Tier 0 fallback instead of producing an object that cannot link.
//!
//! **Only a thunk that never touches the managed heap belongs here.** An AOT
//! executable runs its native code with no `HeapScope` installed (`zun_rt_init`
//! is empty), so a thunk that reaches `zun_gc::with_current_heap*` would panic
//! across the `extern "C"` boundary and abort the process. Arithmetic, date
//! and number helpers qualify; allocation, array, map, string and static-field
//! thunks do not, and stay in the other modules.
//!
//! `any_to_number` is the one exception worth naming: its `String` arm reads
//! the heap. AOT code cannot hold a string `any` today, because every way to
//! build one (a literal, a string-returning call) goes through a heap thunk that
//! is not exported, so those methods stay on Tier 0. If that ever changes this
//! arm must stop reading the heap first.

macro_rules! aot_thunks {
    (
        $(
            $(#[$meta:meta])*
            pub extern "C" fn $name:ident($($arg:ident : $ty:ty),* $(,)?) -> $ret:ty $body:block
        )*
    ) => {
        $(
            $(#[$meta])*
            #[no_mangle]
            pub extern "C" fn $name($($arg: $ty),*) -> $ret $body
        )*

        /// Every thunk an AOT object may reference; see the module docs.
        pub const AOT_THUNKS: &[&str] = &[$(stringify!($name)),*];
    };
}

aot_thunks! {
pub extern "C" fn zun_jit_date_year(millis: i64) -> i32 {
    zun_core::DateValue::from_millis(millis)
        .utc_date()
        .unwrap()
        .0
}
pub extern "C" fn zun_jit_date_is_valid(millis: i64) -> i32 {
    zun_core::DateValue::from_millis(millis).millis().is_some() as i32
}
pub extern "C" fn zun_jit_date_month(millis: i64) -> i32 {
    zun_core::DateValue::from_millis(millis)
        .utc_date()
        .unwrap()
        .1 as i32
}
pub extern "C" fn zun_jit_date_day(millis: i64) -> i32 {
    zun_core::DateValue::from_millis(millis)
        .utc_date()
        .unwrap()
        .2 as i32
}
pub extern "C" fn zun_jit_date_hour(millis: i64) -> i32 {
    zun_core::DateValue::from_millis(millis)
        .utc_time()
        .unwrap()
        .0 as i32
}
pub extern "C" fn zun_jit_date_minute(millis: i64) -> i32 {
    zun_core::DateValue::from_millis(millis)
        .utc_time()
        .unwrap()
        .1 as i32
}
pub extern "C" fn zun_jit_date_second(millis: i64) -> i32 {
    zun_core::DateValue::from_millis(millis)
        .utc_time()
        .unwrap()
        .2 as i32
}
pub extern "C" fn zun_jit_date_millisecond(millis: i64) -> i32 {
    zun_core::DateValue::from_millis(millis)
        .utc_time()
        .unwrap()
        .3 as i32
}
pub extern "C" fn zun_jit_date_weekday(millis: i64) -> i32 {
    zun_core::DateValue::from_millis(millis).weekday().unwrap() as i32
}
pub extern "C" fn zun_jit_date_day_of_year(millis: i64) -> i32 {
    zun_core::DateValue::from_millis(millis).ordinal().unwrap() as i32
}

pub extern "C" fn zun_jit_math_abs(value: f64) -> f64 {
    value.abs()
}
pub extern "C" fn zun_jit_math_sqrt(value: f64) -> f64 {
    value.sqrt()
}
pub extern "C" fn zun_jit_math_cbrt(value: f64) -> f64 {
    value.cbrt()
}
pub extern "C" fn zun_jit_math_sign(value: f64) -> f64 {
    if value.is_nan() || value == 0.0 {
        value
    } else if value.is_sign_positive() {
        1.0
    } else {
        -1.0
    }
}
pub extern "C" fn zun_jit_math_floor(value: f64) -> f64 {
    value.floor()
}
pub extern "C" fn zun_jit_math_ceil(value: f64) -> f64 {
    value.ceil()
}
pub extern "C" fn zun_jit_math_round(value: f64) -> f64 {
    value.round()
}
pub extern "C" fn zun_jit_math_trunc(value: f64) -> f64 {
    value.trunc()
}
pub extern "C" fn zun_jit_math_sin(value: f64) -> f64 {
    value.sin()
}
pub extern "C" fn zun_jit_math_cos(value: f64) -> f64 {
    value.cos()
}
pub extern "C" fn zun_jit_math_exp(value: f64) -> f64 {
    value.exp()
}
pub extern "C" fn zun_jit_math_log(value: f64) -> f64 {
    value.ln()
}
pub extern "C" fn zun_jit_math_log10(value: f64) -> f64 {
    value.log10()
}
pub extern "C" fn zun_jit_math_log2(value: f64) -> f64 {
    value.log2()
}
pub extern "C" fn zun_jit_math_expm1(value: f64) -> f64 {
    value.exp_m1()
}
pub extern "C" fn zun_jit_math_log1p(value: f64) -> f64 {
    value.ln_1p()
}
pub extern "C" fn zun_jit_math_sinh(value: f64) -> f64 {
    value.sinh()
}
pub extern "C" fn zun_jit_math_cosh(value: f64) -> f64 {
    value.cosh()
}
pub extern "C" fn zun_jit_math_tanh(value: f64) -> f64 {
    value.tanh()
}
pub extern "C" fn zun_jit_math_asinh(value: f64) -> f64 {
    value.asinh()
}
pub extern "C" fn zun_jit_math_acosh(value: f64) -> f64 {
    value.acosh()
}
pub extern "C" fn zun_jit_math_atanh(value: f64) -> f64 {
    value.atanh()
}
pub extern "C" fn zun_jit_math_tan(value: f64) -> f64 {
    value.tan()
}
pub extern "C" fn zun_jit_math_min(left: f64, right: f64) -> f64 {
    left.min(right)
}
pub extern "C" fn zun_jit_math_max(left: f64, right: f64) -> f64 {
    left.max(right)
}
pub extern "C" fn zun_jit_math_pow(left: f64, right: f64) -> f64 {
    left.powf(right)
}
pub extern "C" fn zun_jit_math_atan2(left: f64, right: f64) -> f64 {
    left.atan2(right)
}
pub extern "C" fn zun_jit_math_hypot(left: f64, right: f64) -> f64 {
    left.hypot(right)
}
/// `Math.random()`: a float in `[0, 1)`.
///
/// Calls Tier 0's generator rather than drawing from a second one, so the two
/// tiers share one per-thread stream and the source of randomness has exactly
/// one definition (`zun_natives::js_random`). It reads a thread-local counter
/// and no managed memory, so it belongs here.
pub extern "C" fn zun_jit_math_random() -> f64 {
    zun_natives::js_random()
}
pub extern "C" fn zun_jit_math_fmod(left: f64, right: f64) -> f64 {
    // The same `js_rem` the Tier 0 `RemF64` arm calls, so the tiers cannot
    // drift: `fmod` semantics, including `fmod(finite, ±inf) == finite` and NaN
    // for a zero divisor, with an exact fast path for a power-of-two divisor.
    // A Cranelift inline (`a - b*trunc(a/b)`) is wrong in general, which is why
    // the lowering still calls out to here; see `zun_core::float_rem` for why
    // the fast path is exact and for what it measured.
    zun_core::float_rem::js_rem(left, right)
}
pub extern "C" fn zun_jit_number_is_finite(value: f64) -> i32 {
    value.is_finite() as i32
}
pub extern "C" fn zun_jit_number_is_nan(value: f64) -> i32 {
    value.is_nan() as i32
}
pub extern "C" fn zun_jit_number_is_negative_zero(value: f64) -> i32 {
    (value == 0.0 && value.is_sign_negative()) as i32
}
pub extern "C" fn zun_jit_number_is_safe_integer(value: f64) -> i32 {
    (value.is_finite() && value.fract() == 0.0 && value.abs() <= 9_007_199_254_740_991.0) as i32
}
/// ECMAScript ToNumber of an `any` carrier given as its `(tag, payload)` words,
/// for the tags the compiled `unbox.any; conv` fast path does not handle inline.
/// The same coercion as Tier 0's `stack::to_number` over the unboxed value:
/// `Bool` is `0`/`1`, `String` goes through `zun_core::js_string_to_number`,
/// `Null` is `0`, and every other tag (objects, symbols, class descriptors) is
/// `NaN`. Never allocates and never throws.
pub extern "C" fn zun_jit_any_to_number(tag: i64, payload: i64) -> f64 {
    match zun_core::AnyTag::from_raw(tag as u8) {
        Some(zun_core::AnyTag::Int) => payload as f64,
        Some(zun_core::AnyTag::Float) => f64::from_bits(payload as u64),
        Some(zun_core::AnyTag::Bool) => f64::from(u8::from(payload != 0)),
        Some(zun_core::AnyTag::Null) => 0.0,
        Some(zun_core::AnyTag::String) => zun_gc::with_current_heap(|heap| {
            heap.try_string(payload as u32)
                .map_or(f64::NAN, |text| zun_core::js_string_to_number(text.as_str()))
        }),
        _ => f64::NAN,
    }
}
}

#[cfg(test)]
mod tests {
    /// An AOT executable installs no heap, so a thunk defined here that reaches the
    /// heap would abort the process at run time instead of failing to link. The one
    /// allowed reader is `zun_jit_any_to_number`'s `String` arm (see the module docs).
    #[test]
    fn only_any_to_number_reads_the_heap() {
        let source = include_str!("aot.rs");
        let needle = concat!("with_current", "_heap");
        // Only the thunk definitions count: not the module docs, not this test.
        let definitions = source.split("\naot_thunks! {").nth(1).expect("macro invocation");
        let before_tests = definitions.split("#[cfg(test)]").next().expect("definitions");
        assert_eq!(
            before_tests.matches(needle).count(),
            1,
            "a thunk in aot.rs touches the managed heap, which an AOT executable does not have"
        );
    }

    /// There is one source of randomness in the engine, and Tier 1 calls it. A
    /// thunk of its own -- a time-seeded or hand-rolled generator -- would make
    /// the two tiers draw from separate streams, and substituting a weaker source
    /// is a standing project rule rather than a preference. So the body is pinned.
    #[test]
    fn the_random_thunk_calls_the_one_generator() {
        let source = include_str!("aot.rs");
        let body = source
            .split("pub extern \"C\" fn zun_jit_math_random() -> f64 {")
            .nth(1)
            .expect("the thunk is defined")
            .split('}')
            .next()
            .expect("the thunk has a body");
        assert_eq!(
            body.trim(),
            "zun_natives::js_random()",
            "zun_jit_math_random must call the one generator, not reimplement it"
        );
    }
}
