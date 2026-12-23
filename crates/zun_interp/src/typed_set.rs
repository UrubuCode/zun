//! `%TypedArray%.prototype.set` (§23.2.3.26): the array-like and typed-array
//! source forms, shared by the typed and the `any` receiver paths.

use super::collections::unbox_arg;
use super::value::Value;
use super::{Interp, RunError};
use zun_gc::Obj;

impl Interp<'_> {
    /// `view.set(source, offset)`.
    pub(crate) fn typed_array_set(
        &mut self,
        view: Obj,
        source: Option<&Value>,
        offset: Option<&Value>,
    ) -> Result<(), RunError> {
        // Converting the offset runs a user `valueOf`, which can collect.
        zun_gc::root!(view = view);
        let source = source.cloned().unwrap_or(Value::Void);
        match source {
            Value::Object(source) => {
                zun_gc::root!(source = source);
                let offset = self.typed_set_offset(offset)?;
                self.validate_typed_array(view.get(), "set")?;
                if crate::typed_arrays::element_of(source.get()).is_some() {
                    self.typed_set_from_view(view.get(), source.get(), offset)
                } else if let Some(text) = self.string_wrapper_text(source.get()) {
                    self.typed_set_from_string(view.get(), &text, offset)
                } else {
                    self.typed_set_from_array_like(view.get(), source.get(), offset)
                }
            }
            primitive => {
                let offset = self.typed_set_offset(offset)?;
                self.validate_typed_array(view.get(), "set")?;
                match primitive {
                    Value::Null | Value::Void => Err(self.view_error(
                        "TypeError",
                        "Cannot convert undefined or null to object",
                    )),
                    Value::Str(text) => self.typed_set_from_string(view.get(), &text, offset),
                    // Any other primitive wraps to an object of length 0.
                    _ => self.typed_set_check_range(view.get(), 0, offset).map(|_| ()),
                }
            }
        }
    }

    /// ToIntegerOrInfinity of the target offset; a negative one is a RangeError.
    fn typed_set_offset(&mut self, offset: Option<&Value>) -> Result<f64, RunError> {
        let number = match offset {
            Some(value) => self.view_to_number(value)?,
            None => 0.0,
        };
        let number = if number.is_nan() { 0.0 } else { number.trunc() };
        if number < 0.0 {
            return Err(self.view_error("RangeError", "offset is out of bounds"));
        }
        Ok(number)
    }

    /// The RangeError for `length + offset > target length`, answering the
    /// offset as an index.
    fn typed_set_check_range(
        &mut self,
        view: Obj,
        length: usize,
        offset: f64,
    ) -> Result<usize, RunError> {
        let target = crate::typed_arrays::element_len(view).unwrap_or(0);
        if offset + length as f64 > target as f64 {
            return Err(self.view_error("RangeError", "offset is out of bounds"));
        }
        Ok(offset as usize)
    }

    fn typed_set_from_view(&mut self, view: Obj, source: Obj, offset: f64) -> Result<(), RunError> {
        self.validate_typed_array(source, "set")?;
        let length = crate::typed_arrays::element_len(source).unwrap_or(0);
        let offset = self.typed_set_check_range(view, length, offset)?;
        let bigint = |object| {
            crate::typed_arrays::element_of(object).is_some_and(|kind| {
                matches!(kind.js_name(), "BigInt64Array" | "BigUint64Array")
            })
        };
        if bigint(view) != bigint(source) {
            return Err(self.view_error(
                "TypeError",
                "Cannot mix BigInt and other types, use explicit conversions",
            ));
        }
        // Reading a BigInt element allocates. The copy is complete before the
        // first write, so overlapping views of one buffer behave.
        zun_gc::root!(view = view);
        let values = self.view_collect(source);
        for (index, value) in values.iter().enumerate() {
            self.view_write(view.get(), offset + index, value)?;
        }
        Ok(())
    }

    /// A string source is array-like over its UTF-16 code units.
    fn typed_set_from_string(&mut self, view: Obj, text: &str, offset: f64) -> Result<(), RunError> {
        let units: Vec<u16> = text.encode_utf16().collect();
        let offset = self.typed_set_check_range(view, units.len(), offset)?;
        zun_gc::root!(view = view);
        for (index, unit) in units.iter().enumerate() {
            let unit = String::from_utf16_lossy(std::slice::from_ref(unit));
            self.view_write(view.get(), offset + index, &Value::Str(unit.into()))?;
        }
        Ok(())
    }

    /// An array or array-like source: `length` is read and range-checked before
    /// any element, then each index is read and written in turn.
    fn typed_set_from_array_like(
        &mut self,
        view: Obj,
        source: Obj,
        offset: f64,
    ) -> Result<(), RunError> {
        zun_gc::root!(view = view);
        zun_gc::root!(source = source);
        let array_length = zun_gc::with_current_heap(|heap| heap.array_len(source.get()));
        let length = match array_length {
            Some(length) => length,
            None => {
                let length = self.dynamic_member_get(source.get(), "length")?;
                let length = unbox_arg(&length)?;
                let number = match length {
                    Value::Void => 0.0,
                    other => self.view_to_number(&other)?,
                };
                // ToLength: NaN and negatives are 0; `as` saturates.
                number.trunc().min(9_007_199_254_740_991.0) as usize
            }
        };
        let offset = self.typed_set_check_range(view.get(), length, offset)?;
        for index in 0..length {
            let value = if array_length.is_some() {
                match self.array_element_value(source.get(), index)? {
                    Some(any) if !any.is_hole() => unbox_arg(&Value::Any(any))?,
                    _ => Value::Void,
                }
            } else {
                self.dynamic_member_get(source.get(), &index.to_string())?
            };
            self.view_write(view.get(), offset + index, &value)?;
        }
        Ok(())
    }
}
