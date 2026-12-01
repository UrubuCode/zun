//! The numeric core of `+` over `any` operands.
//!
//! `addAny` runs ToPrimitive on both operands and then either concatenates or
//! adds. When both operands are already numbers none of that machinery can
//! change the answer, so [`try_numeric_add`] answers it directly. It is a
//! declining fast path in the sense of `dyn_fast`: it never answers differently
//! from the general arm, it only declines -- for anything that is not plainly a
//! pair of numeric primitives it returns `None` and the general arm runs
//! untouched (strings, objects, symbols, BigInts, booleans, `null`,
//! `undefined`, a wrong argument count).
//!
//! The arithmetic is shared, not copied: both paths evaluate [`add_numbers`] and
//! hand its result to [`box_sum`], so the result's representation (always an
//! `F64` float, never an int) and the boxing cannot drift apart.

use crate::value::Value;

#[cfg(test)]
thread_local! {
    /// Test seam: when set, [`try_numeric_add`] always declines, so a test can
    /// run the same program through the general arm and compare.
    pub(crate) static FORCE_GENERAL_ADD: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
}

/// The sum of two already-converted numbers, as the value `addAny` answers
/// before boxing. A JS number is a double, so the sum is an `F64` float whatever
/// representation (int or float, whatever `NumKind`) the operands arrived in.
pub(crate) fn add_numbers(left: f64, right: f64) -> Value {
    Value::Float(left + right, zun_il::NumKind::F64)
}

/// Box the result of `addAny` (a sum or a concatenation) into the `any` the
/// opcode pushes.
pub(crate) fn box_sum(result: Value) -> Value {
    let boxed = zun_gc::with_current_heap_mut(|heap| result.box_any(heap))
        .unwrap_or_else(zun_core::Any::void);
    Value::Any(boxed)
}

/// The number a numeric primitive converts to, or `None` for anything that is
/// not a number. An int widens with `as f64`, exactly as `dyn_to_number` does.
fn numeric_operand(value: &Value) -> Option<f64> {
    match value {
        Value::Float(number, _) => Some(*number),
        Value::Int(number, _) => Some(*number as f64),
        Value::Any(any) => match any.tag() {
            zun_core::AnyTag::Int => any.as_int().map(|number| number as f64),
            zun_core::AnyTag::Float => any.as_float(),
            _ => None,
        },
        _ => None,
    }
}

/// `left + right` when both operands are numeric primitives; `None` (decline)
/// otherwise.
pub(crate) fn try_numeric_add(args: &[Value]) -> Option<Value> {
    #[cfg(test)]
    if FORCE_GENERAL_ADD.with(std::cell::Cell::get) {
        return None;
    }
    let [left, right] = args else {
        return None;
    };
    let (left, right) = (numeric_operand(left)?, numeric_operand(right)?);
    Some(box_sum(add_numbers(left, right)))
}
