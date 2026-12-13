//! The `String.prototype` methods that read a position or a part of a string,
//! answered on the [`ZStr`] itself.
//!
//! The natives receive a `&str`, and the general dynamic path encodes the whole
//! receiver to UTF-16 first, so either costs the length of the string for one
//! character near its start. A `ZStr` finds its code units by itself. This
//! declines, with `None`, for a method it does not know and an argument that
//! needs a conversion running script code.

use crate::value::Value;
use zun_core::string_ops::{
    at_index, clamp_index, code_point_at, index_of, integer_or_infinity, occurs_at, relative_index,
    unit_range,
};
use zun_core::ZStr;

pub(crate) enum Answer {
    Text(ZStr),
    Number(f64),
    Bool(bool),
    Undefined,
}

/// An index argument: `omitted` for a missing one or `undefined`.
fn index(value: Option<&Value>, omitted: f64) -> Option<f64> {
    match value {
        None | Some(Value::Void) => Some(omitted),
        Some(Value::Float(number, _)) => Some(integer_or_infinity(*number)),
        Some(Value::Int(number, _)) => Some(*number as f64),
        Some(_) => None,
    }
}

fn search(value: Option<&Value>) -> Option<&ZStr> {
    match value {
        Some(Value::Str(text)) => Some(text),
        _ => None,
    }
}

/// The code unit after the one at `at`.
fn unit_after(text: &ZStr, at: f64) -> Option<u16> {
    text.unit_at(at as usize + 1)
}

/// `text.name(...args)`, `args` unboxed.
pub(crate) fn call(text: &ZStr, name: &str, args: &[Value]) -> Option<Answer> {
    let length = text.len16();
    let end = length as f64;
    let (first, second) = (args.first(), args.get(1));
    let unit = |at: f64| (at >= 0.0 && at < end).then(|| text.unit_at(at as usize)).flatten();
    Some(match name {
        "charCodeAt" => Answer::Number(unit(index(first, 0.0)?).map_or(f64::NAN, f64::from)),
        "codePointAt" => match unit(index(first, 0.0)?) {
            Some(unit) => {
                let next = unit_after(text, index(first, 0.0)?);
                let point = code_point_at(&[unit, next.unwrap_or(0)], 0);
                Answer::Number(f64::from(point.unwrap_or(u32::from(unit))))
            }
            None => Answer::Undefined,
        },
        "charAt" => {
            let at = index(first, 0.0)?;
            let start = clamp_index(at, length);
            let stop = if unit(at).is_some() { start + 1 } else { start };
            Answer::Text(unit_range(text, start, stop))
        }
        "at" => match at_index(length, index(first, 0.0)?) {
            Some(at) => Answer::Text(unit_range(text, at, at + 1)),
            None => Answer::Undefined,
        },
        "substring" => {
            let start = clamp_index(index(first, 0.0)?, length);
            let stop = clamp_index(index(second, end)?, length);
            Answer::Text(unit_range(text, start.min(stop), start.max(stop)))
        }
        "slice" => {
            let start = relative_index(index(first, 0.0)?, length);
            let stop = relative_index(index(second, end)?, length);
            Answer::Text(unit_range(text, start, stop))
        }
        "indexOf" => {
            let from = clamp_index(index(second, 0.0)?, length);
            Answer::Number(index_of(text, search(first)?, from).map_or(-1.0, |at| at as f64))
        }
        "includes" => {
            let from = clamp_index(index(second, 0.0)?, length);
            Answer::Bool(index_of(text, search(first)?, from).is_some())
        }
        "startsWith" => {
            let from = clamp_index(index(second, 0.0)?, length);
            Answer::Bool(occurs_at(text, search(first)?, from))
        }
        "endsWith" => {
            let stop = clamp_index(index(second, end)?, length);
            let needle = search(first)?;
            let start = stop.checked_sub(needle.len16());
            Answer::Bool(start.is_some_and(|start| occurs_at(text, needle, start)))
        }
        _ => return None,
    })
}
