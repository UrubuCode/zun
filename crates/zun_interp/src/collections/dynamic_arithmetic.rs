//! Arithmetic over `any` operands that may hold BigInts.
//!
//! The compiler emits `dynamicArithmetic` only where a BigInt is plausible (see
//! `zun_sema`'s `check/dynamic_arithmetic.rs`); every other dynamic operator
//! converts to `number` inline.

use super::bigint::bigint_operation;
use super::*;

/// What ToNumeric answers.
enum Numeric {
    Number(f64),
    Big(zun_core::BigInt),
}

fn number_operation(operator: &str, left: f64, right: f64) -> Result<f64, RunError> {
    let int = zun_natives::to_int32;
    let shift = |count: f64| int(count) as u32 & 31;
    Ok(match operator {
        "-" => left - right,
        "*" => left * right,
        "/" => left / right,
        "%" => left % right,
        "**" => zun_natives::apply_math("pow", &[left, right]).ok_or(RunError::BadToken)?,
        "&" => f64::from(int(left) & int(right)),
        "|" => f64::from(int(left) | int(right)),
        "^" => f64::from(int(left) ^ int(right)),
        "<<" => f64::from(int(left) << shift(right)),
        ">>" => f64::from(int(left) >> shift(right)),
        ">>>" => f64::from(int(left) as u32 >> shift(right)),
        _ => return Err(RunError::BadToken),
    })
}

impl Interp<'_> {
    /// ECMAScript ToNumber, which refuses a BigInt and a symbol.
    pub(crate) fn strict_number(&mut self, value: Value) -> Result<f64, RunError> {
        match value {
            Value::Float(number, _) => Ok(number),
            Value::Int(number, _) => Ok(number as f64),
            value => match self.call_managed_collection("numberCoerceStrict", &[value])? {
                Value::Float(number, _) => Ok(number),
                _ => Err(RunError::BadToken),
            },
        }
    }

    /// ECMAScript ToNumeric.
    fn to_numeric(&mut self, value: &Value) -> Result<Numeric, RunError> {
        let mut operand = value.clone();
        if let Value::Object(object) = unbox_arg(value)? {
            let big = |object| zun_gc::with_current_heap(|heap| heap.bigint_value(object).cloned());
            if let Some(big) = big(object) {
                return Ok(Numeric::Big(big));
            }
            if let Some(held) = self.bigint_wrapper_payload(object)? {
                return big(held).map(Numeric::Big).ok_or(RunError::BadToken);
            }
            if let Some(primitive) = self.ordinary_to_primitive(object, "number")? {
                if let Value::Object(object) = unbox_arg(&primitive)? {
                    if let Some(big) = big(object) {
                        return Ok(Numeric::Big(big));
                    }
                }
                operand = primitive;
            }
        }
        self.strict_number(operand).map(Numeric::Number)
    }

    pub(super) fn dynamic_arithmetic(&mut self, args: &[Value]) -> Result<Value, RunError> {
        let [Value::Str(operator), left, right] = args else {
            return Err(RunError::BadToken);
        };
        let left = self.to_numeric(left)?;
        let one = || zun_core::BigInt::from_u64(1);
        let result = match (operator.as_ref(), left) {
            ("numeric", value) => value,
            ("neg", Numeric::Number(number)) => Numeric::Number(-number),
            ("neg", Numeric::Big(big)) => Numeric::Big(big.neg()),
            ("~", Numeric::Number(number)) => {
                Numeric::Number(f64::from(!zun_natives::to_int32(number)))
            }
            ("~", Numeric::Big(big)) => Numeric::Big(big.bitnot()),
            ("++", Numeric::Number(number)) => Numeric::Number(number + 1.0),
            ("++", Numeric::Big(big)) => Numeric::Big(big.add(&one())),
            ("--", Numeric::Number(number)) => Numeric::Number(number - 1.0),
            ("--", Numeric::Big(big)) => Numeric::Big(big.sub(&one())),
            (operator, left) => match (left, self.to_numeric(right)?) {
                (Numeric::Number(left), Numeric::Number(right)) => {
                    Numeric::Number(number_operation(operator, left, right)?)
                }
                (Numeric::Big(left), Numeric::Big(right)) => {
                    let name = match operator {
                        "-" => "bigIntSub",
                        "*" => "bigIntMul",
                        "/" => "bigIntDiv",
                        "%" => "bigIntRem",
                        "**" => "bigIntPow",
                        "&" => "bigIntAnd",
                        "|" => "bigIntOr",
                        "^" => "bigIntXor",
                        "<<" => "bigIntShl",
                        ">>" => "bigIntShr",
                        ">>>" => "bigIntUshr",
                        _ => return Err(RunError::BadToken),
                    };
                    Numeric::Big(bigint_operation(name, &left, &right)?)
                }
                _ => {
                    return Err(RunError::Native(
                        "TypeError: Cannot mix BigInt and other types, use explicit conversions"
                            .into(),
                    ))
                }
            },
        };
        Ok(match result {
            Numeric::Number(number) => {
                add_any::box_sum(Value::Float(number, zun_il::NumKind::F64))
            }
            Numeric::Big(big) => {
                let object = zun_gc::with_current_heap_mut(|heap| heap.alloc_bigint(big));
                add_any::box_sum(Value::Object(object))
            }
        })
    }
}
