//! The generic facade: one entry point per essential internal method.
//!
//! Each one is a thin adapter over the native that already implements the
//! operation, so ordinary objects are not reimplemented here. The natives
//! themselves begin by checking for a proxy and delegating to [`super::
//! internal`]; a proxy internal method forwards through this facade on its
//! **target**, which re-enters the native with the target. That is what makes
//! a nested proxy produce two `getOwnPropertyDescriptor` trap calls where the
//! specification says two.

use crate::collections::{is_truthy, object, unbox_arg};
use crate::property_ops::PropKey;
use crate::value::Value;
use crate::{Interp, RunError};

/// A property key as the natives spell it in an argument list.
pub(crate) fn key_value(key: &PropKey) -> Value {
    match key {
        PropKey::Str(text) => Value::Str(text.clone().into()),
        PropKey::Sym(symbol) => Value::Any(zun_core::Any::symbol(*symbol)),
    }
}

/// A `[[GetPrototypeOf]]` answer reduced to its two shapes: an object, or
/// `null`. `undefined` and a missing link both read as `null`, so the
/// `SameValue` comparisons of §10.5.1 and §10.5.2 compare like with like.
pub(crate) fn normalize_proto(value: Value) -> Value {
    match &value {
        Value::Void | Value::Null => Value::Null,
        Value::Any(any) => match any.tag() {
            zun_core::AnyTag::Void | zun_core::AnyTag::Null => Value::Null,
            _ => value,
        },
        _ => value,
    }
}

impl Interp<'_> {
    /// `O.[[GetPrototypeOf]]()`.
    pub(crate) fn op_get_prototype_of(&mut self, obj: zun_gc::Obj) -> Result<Value, RunError> {
        let found =
            self.call_managed_collection("objectGetPrototypeOf", &[Value::Object(obj)])?;
        Ok(normalize_proto(found))
    }

    /// `O.[[SetPrototypeOf]](V)`.
    pub(crate) fn op_set_prototype_of(
        &mut self,
        obj: zun_gc::Obj,
        prototype: Value,
    ) -> Result<bool, RunError> {
        let answer = self
            .call_managed_collection("reflectSetPrototypeOf", &[Value::Object(obj), prototype])?;
        Ok(zun_gc::with_current_heap(|heap| is_truthy(&answer, heap)))
    }

    /// `O.[[IsExtensible]]()`.
    pub(crate) fn op_is_extensible(&mut self, obj: zun_gc::Obj) -> Result<bool, RunError> {
        let answer = self.call_managed_collection("objectIsExtensible", &[Value::Object(obj)])?;
        Ok(zun_gc::with_current_heap(|heap| is_truthy(&answer, heap)))
    }

    /// `O.[[PreventExtensions]]()`.
    pub(crate) fn op_prevent_extensions(&mut self, obj: zun_gc::Obj) -> Result<bool, RunError> {
        let answer =
            self.call_managed_collection("reflectPreventExtensions", &[Value::Object(obj)])?;
        Ok(zun_gc::with_current_heap(|heap| is_truthy(&answer, heap)))
    }

    /// `O.[[GetOwnProperty]](P)`, as the descriptor object the natives build,
    /// or `None` for `undefined`.
    pub(crate) fn op_get_own_property(
        &mut self,
        obj: zun_gc::Obj,
        key: &PropKey,
    ) -> Result<Option<zun_gc::Obj>, RunError> {
        let found = self.call_managed_collection(
            "objectGetOwnPropertyDescriptor",
            &[Value::Object(obj), key_value(key)],
        )?;
        Ok(match unbox_arg(&found) {
            Ok(Value::Void) | Ok(Value::Null) | Err(_) => None,
            Ok(other) => object(&other),
        })
    }

    /// `O.[[DefineOwnProperty]](P, Desc)`.
    pub(crate) fn op_define_own_property(
        &mut self,
        obj: zun_gc::Obj,
        key: &PropKey,
        descriptor: zun_gc::Obj,
    ) -> Result<bool, RunError> {
        let answer = self.call_managed_collection(
            "reflectDefineProperty",
            &[Value::Object(obj), key_value(key), Value::Object(descriptor)],
        )?;
        Ok(zun_gc::with_current_heap(|heap| is_truthy(&answer, heap)))
    }

    /// `O.[[HasProperty]](P)`.
    pub(crate) fn op_has_property(
        &mut self,
        obj: zun_gc::Obj,
        key: &PropKey,
    ) -> Result<bool, RunError> {
        let answer = self
            .call_managed_collection("reflectHas", &[Value::Object(obj), key_value(key)])?;
        Ok(zun_gc::with_current_heap(|heap| is_truthy(&answer, heap)))
    }

    /// `O.[[Get]](P, Receiver)`.
    pub(crate) fn op_get(
        &mut self,
        obj: zun_gc::Obj,
        key: &PropKey,
        receiver: Value,
    ) -> Result<Value, RunError> {
        self.call_managed_collection(
            "reflectGetReceiver",
            &[Value::Object(obj), key_value(key), receiver],
        )
    }

    /// `O.[[Set]](P, V, Receiver)`.
    pub(crate) fn op_set(
        &mut self,
        obj: zun_gc::Obj,
        key: &PropKey,
        value: Value,
        receiver: Value,
    ) -> Result<bool, RunError> {
        let answer = self.call_managed_collection(
            "reflectSetReceiver",
            &[Value::Object(obj), key_value(key), value, receiver],
        )?;
        Ok(zun_gc::with_current_heap(|heap| is_truthy(&answer, heap)))
    }

    /// `O.[[Delete]](P)`.
    pub(crate) fn op_delete(
        &mut self,
        obj: zun_gc::Obj,
        key: &PropKey,
    ) -> Result<bool, RunError> {
        let answer = self
            .call_managed_collection("reflectDelete", &[Value::Object(obj), key_value(key)])?;
        Ok(zun_gc::with_current_heap(|heap| is_truthy(&answer, heap)))
    }

    /// A key list as the managed array the reflection natives answer with.
    pub(crate) fn prop_keys_array(&mut self, keys: &[PropKey]) -> zun_gc::Obj {
        let array = zun_gc::with_current_heap_mut(|heap| heap.alloc_array(keys.len()));
        zun_gc::root!(array = array);
        for (index, key) in keys.iter().enumerate() {
            // Boxing a string allocates, which can move the array.
            let boxed = zun_gc::with_current_heap_mut(|heap| match key {
                PropKey::Str(text) => Value::Str(text.clone().into()).box_any(heap),
                PropKey::Sym(symbol) => Some(zun_core::Any::symbol(*symbol)),
            })
            .unwrap_or_else(zun_core::Any::null);
            zun_gc::with_current_heap_mut(|heap| {
                let _ = heap.array_set(array.get(), index, boxed);
            });
        }
        array.get()
    }

    /// `O.[[OwnPropertyKeys]]()`.
    pub(crate) fn op_own_property_keys(
        &mut self,
        obj: zun_gc::Obj,
    ) -> Result<Vec<PropKey>, RunError> {
        let answer = self.call_managed_collection("reflectOwnKeys", &[Value::Object(obj)])?;
        let Some(array) = object(&answer) else {
            return Ok(Vec::new());
        };
        Ok(zun_gc::with_current_heap(|heap| {
            let count = heap.array_len(array).unwrap_or(0);
            (0..count)
                .filter_map(|index| heap.array_get(array, index))
                .filter_map(|entry| prop_key_of_any(entry, heap))
                .collect()
        }))
    }
}

/// A property key carried as a boxed `Any`: a string or a symbol. A number, a
/// boolean or an object is **not** a property key -- `CreateListFromArrayLike`
/// with the property-key element types rejects it (§7.3.18).
pub(crate) fn prop_key_of_any(any: zun_core::Any, heap: &zun_gc::Heap) -> Option<PropKey> {
    if let Some(symbol) = any.as_symbol() {
        return Some(PropKey::Sym(symbol));
    }
    match Value::unbox_any(any, heap)? {
        Value::Str(text) => Some(PropKey::Str(text.to_string())),
        _ => None,
    }
}
