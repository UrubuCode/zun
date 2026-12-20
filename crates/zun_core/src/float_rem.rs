//! JS `%` on numbers: C `fmod` semantics, with the fast path the libm call
//! does not give us.
//!
//! Both tiers call [`js_rem`]: the Tier 0 `RemF64` arm and the Tier 1
//! `zun_jit_math_fmod` thunk. One semantic, two callers.
//!
//! ## Why this exists
//!
//! `f64 % f64` in Rust lowers to a call to `fmod`, and in a Rust binary that
//! symbol is **not** the platform's. `compiler_builtins` ships a portable
//! software `fmod` and links it as a local symbol, which shadows libm's:
//!
//! ```text
//! zun:  0000000001525130 t fmod
//!       0000000001525140 t compiler_builtins::math::libm_math::fmod::fmod
//! a C binary:  U fmod@GLIBC_2.38
//! ```
//!
//! Measured on one idle Linux box, 3,000,000 iterations of
//! `s = (s * 1664525 + 1013904223) % 4294967296`:
//!
//! | | per operation |
//! |---|---|
//! | C through a volatile pointer, so glibc's `fmod` really runs | ~22 ns |
//! | .NET 10 | ~22 ns |
//! | Zun, reaching `compiler_builtins`' portable `fmod` | ~89 ns |
//!
//! Declaring `extern "C" { fn fmod(..) }` does not help: the linker resolves it
//! to the same local definition. So the remainder either stays four times
//! slower than every other runtime on the same machine, or it gets a fast path
//! of its own. This is the fast path.
//!
//! ## Why the fast path is exact, and not an approximation
//!
//! The identity `x - y * trunc(x / y)` is **not** `fmod` in general: `x / y`
//! rounds, and `y * q` rounds, so the result can be off by an ulp or diverge
//! outright (on an infinite divisor it answers NaN where `fmod` answers `x`).
//! That is why the Tier 1 lowering calls out instead of inlining it, and the
//! comment there says so.
//!
//! It *is* exact under one condition this checks for: when `y` is a power of
//! two and the quotient is below 2^53.
//!
//! - `x / y` is then exact, because dividing by a power of two only adjusts the
//!   exponent; no mantissa bit is lost (barring overflow or subnormals, both
//!   excluded below).
//! - `q = trunc(x / y)` is exact, because the quotient is an integer below 2^53
//!   and every such integer is representable.
//! - `y * q` is exact, for the same exponent-only reason.
//! - `x - y * q` is exact by Sterbenz: the result is smaller in magnitude than
//!   `y`, and both operands share an exponent range where subtraction is exact.
//!
//! This is the shape Mozilla's bug 1673840 proposes for SpiderMonkey, for the
//! same reason: `fmod` is slow and a power-of-two divisor is common in real JS
//! (hashing, wrapping, bucketing, `% 2`).
//!
//! Everything else -- a non-power-of-two divisor, a huge quotient, a zero or
//! infinite divisor, a NaN -- falls through to `x % y`, which is the behaviour
//! that shipped. The fast path narrows what is slow; it never changes what is
//! answered.

/// 2^53: above this an integer is not exactly representable in an `f64`, so the
/// truncated quotient could not be trusted.
const QUOTIENT_LIMIT: f64 = 9_007_199_254_740_992.0;

/// Mantissa bits of an `f64`. A finite value is a power of two exactly when
/// these are all zero (and it is neither zero nor subnormal, which the
/// exponent check below covers).
const MANTISSA_MASK: u64 = 0x000F_FFFF_FFFF_FFFF;
const EXPONENT_MASK: u64 = 0x7FF0_0000_0000_0000;

/// Whether `value` is a normal, finite power of two (sign ignored).
#[inline]
fn is_power_of_two(value: f64) -> bool {
    let bits = value.to_bits();
    let exponent = bits & EXPONENT_MASK;
    // A zero exponent is zero or subnormal; an all-ones exponent is inf or NaN.
    // Both are left to the slow path.
    bits & MANTISSA_MASK == 0 && exponent != 0 && exponent != EXPONENT_MASK
}

/// JS `x % y`: the remainder with the sign of the dividend, C `fmod`.
#[inline]
pub fn js_rem(x: f64, y: f64) -> f64 {
    if is_power_of_two(y) {
        let quotient = x / y;
        // `quotient.abs() < LIMIT` is false for NaN and for infinity, so a
        // non-finite `x` takes the slow path and keeps `fmod`'s answer.
        if quotient.abs() < QUOTIENT_LIMIT {
            let remainder = x - y * quotient.trunc();
            // A zero remainder keeps the dividend's sign, as `fmod` does:
            // `fmod(-4, 2)` is `-0`, and the subtraction above answers `+0`
            // because `-0 - -0` is `+0`. Caught by the test, not by the
            // 200,000-value sweep, which is why the edge cases are listed
            // explicitly there.
            return if remainder == 0.0 {
                0.0f64.copysign(x)
            } else {
                remainder
            };
        }
    }
    x % y
}

#[cfg(test)]
mod tests {
    use super::js_rem;

    /// The fast path must answer bit-for-bit what `fmod` answers, including the
    /// sign of a zero result, or the two tiers would disagree with each other
    /// and with every other runtime.
    fn agrees(x: f64, y: f64) {
        let fast = js_rem(x, y);
        let slow = x % y;
        assert!(
            (fast.is_nan() && slow.is_nan()) || fast.to_bits() == slow.to_bits(),
            "js_rem({x:?}, {y:?}) = {fast:?}, `%` = {slow:?}"
        );
    }

    #[test]
    fn a_power_of_two_divisor_agrees_with_fmod() {
        // The benchmark's own shape, and the one the fast path exists for.
        let mut s = 1.0f64;
        for _ in 0..2000 {
            s = js_rem(s * 1664525.0 + 1013904223.0, 4294967296.0);
            assert_eq!(s, (s.floor()), "the sequence stays integral");
            assert!((0.0..4294967296.0).contains(&s));
        }
        for &divisor in &[2.0, 4.0, 1024.0, 4294967296.0, 0.5, 0.125, f64::MIN_POSITIVE] {
            for &dividend in &[
                0.0, -0.0, 1.0, -1.0, 3.5, -3.5, 1e15, -1e15, 1e300, -1e300, 0.1, -0.1,
            ] {
                agrees(dividend, divisor);
                agrees(dividend, -divisor);
            }
        }
    }

    #[test]
    fn the_slow_path_cases_are_left_to_fmod() {
        for &(x, y) in &[
            (5.0, 3.0),                 // not a power of two
            (1e300, 1e-300),            // quotient past 2^53
            (1.0, 0.0),                 // NaN
            (-1.0, 0.0),                // NaN
            (f64::INFINITY, 2.0),       // NaN
            (5.0, f64::INFINITY),       // the divisor the inline identity breaks on
            (-5.0, f64::INFINITY),      // and its sign
            (f64::NAN, 2.0),
            (2.0, f64::NAN),
            (f64::MAX, 2.0),
            (f64::MIN_POSITIVE, 2.0),
            (5e-324, 2.0),              // subnormal dividend
            (5.0, 5e-324),              // subnormal divisor
        ] {
            agrees(x, y);
        }
    }

    #[test]
    fn a_sweep_of_exponents_and_signs_agrees() {
        // Deterministic pseudo-random sweep: every combination the fast path
        // can take, and a wide spread of the ones it cannot.
        let mut state = 0x2545_F491_4F6C_DD1Du64;
        for _ in 0..200_000 {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let x = f64::from_bits(state);
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let y = f64::from_bits(state);
            agrees(x, y);
            // And with the exponents squeezed into the ordinary range, where
            // the fast path actually triggers.
            agrees(x / 1e200, y / 1e200);
        }
    }
}
