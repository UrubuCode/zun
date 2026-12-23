//! §10.5.1 - §10.5.13: the internal methods of a Proxy exotic object.
//!
//! Each method follows the specification's step order, because the order in
//! which the traps and the target's own internal methods are called is
//! observable. Every "throw a TypeError" sentence of the post-trap invariant
//! checks is spelled out here; the descriptor algebra they are stated in is
//! [`super::invariants`].
//!
//! A trap call runs managed code, so the proxy, its target and its handler are
//! rooted across every one of them and read back from their guards afterwards.

use super::invariants::{is_compatible, SameFields};
use super::object_ops::{key_value, normalize_proto};
use super::trap::{RootedValue, TrapCallee};
use crate::collections::{is_truthy, object, same_value, unbox_arg};
use crate::property_ops::{Desc, PropKey};
use crate::value::Value;
use crate::{Interp, RunError};

/// Whether a value is an object (a function included) or `null` -- the two
/// shapes a `[[GetPrototypeOf]]` answer may take.
fn is_object_or_null(value: &Value) -> bool {
    matches!(value, Value::Null | Value::Function(_)) || object(value).is_some()
}

/// Whether a value is an object: the check §10.5.5 and §10.5.13 make on a
/// trap result.
fn is_object(value: &Value) -> bool {
    matches!(value, Value::Function(_)) || object(value).is_some()
}

/// `SameValue` over two values as a native receives them.
///
/// [`same_value`] compares two `Any` carriers by payload kind and answers
/// `false` for two plain object carriers, so both sides are unboxed to their
/// concrete value first -- which is what every other caller of it does through
/// `unbox_arg`.
fn same_value_of(left: &Value, right: &Value) -> bool {
    let left = unbox_arg(left).unwrap_or_else(|_| left.clone());
    let right = unbox_arg(right).unwrap_or_else(|_| right.clone());
    same_value(&left, &right)
}

impl Interp<'_> {
    /// Build a managed array holding `values`, for the `apply` / `construct`
    /// traps and for `CreateListFromArrayLike` in reverse.
    pub(crate) fn proxy_values_array(&mut self, values: &[Value]) -> zun_gc::Obj {
        let array = zun_gc::with_current_heap_mut(|heap| heap.alloc_array(values.len()));
        zun_gc::root!(array = array);
        for (index, value) in values.iter().enumerate() {
            // Boxing a function allocates its cell, which can move the array.
            let boxed = zun_gc::with_current_heap_mut(|heap| value.box_any_cell(heap))
                .unwrap_or_else(zun_core::Any::null);
            zun_gc::with_current_heap_mut(|heap| {
                let _ = heap.array_set(array.get(), index, boxed);
            });
        }
        array.get()
    }

    /// The `SameValue` answers §10.1.6.2 needs about two descriptors.
    fn descriptor_same_fields(left: &Desc, right: &Desc) -> SameFields {
        SameFields {
            value: same_value_of(&left.value_as(), &right.value_as()),
            get: left.get == right.get,
            set: left.set == right.set,
        }
    }

    /// CompletePropertyDescriptor (§6.2.6.6) applied in place to a descriptor
    /// object this layer owns (the fresh copy `normalize_descriptor` built).
    fn complete_descriptor_object(descriptor: zun_gc::Obj) -> zun_gc::Obj {
        let shape = Desc::parse(descriptor).shape();
        let full = shape.complete();
        zun_gc::with_current_heap_mut(|heap| {
            if full.has_value && !shape.has_value {
                heap.dynamic_set(descriptor, "value".to_owned(), zun_core::Any::void());
            }
            if full.has_writable && !shape.has_writable {
                heap.dynamic_set(
                    descriptor,
                    "writable".to_owned(),
                    zun_core::Any::bool(full.writable),
                );
            }
            if full.has_get && !shape.has_get {
                heap.dynamic_set(descriptor, "get".to_owned(), zun_core::Any::void());
            }
            if full.has_set && !shape.has_set {
                heap.dynamic_set(descriptor, "set".to_owned(), zun_core::Any::void());
            }
            if !shape.has_enumerable {
                heap.dynamic_set(
                    descriptor,
                    "enumerable".to_owned(),
                    zun_core::Any::bool(full.enumerable),
                );
            }
            if !shape.has_configurable {
                heap.dynamic_set(
                    descriptor,
                    "configurable".to_owned(),
                    zun_core::Any::bool(full.configurable),
                );
            }
        });
        descriptor
    }

    // -- §10.5.1 [[GetPrototypeOf]] ----------------------------------------

    pub(crate) fn proxy_get_prototype_of(
        &mut self,
        proxy: zun_gc::Obj,
    ) -> Result<Value, RunError> {
        const TRAP: &str = "getPrototypeOf";
        let parts = self.proxy_parts(proxy, TRAP)?;
        zun_gc::root!(target = parts.target);
        zun_gc::root!(handler = parts.handler);
        let Some(callee) = self.proxy_trap_method(parts, TRAP)? else {
            return self.op_get_prototype_of(target.get());
        };
        self.proxy_prototype_from_trap(callee, handler.get(), target.get())
    }

    /// Steps 7 to 12 of §10.5.1, for a `getPrototypeOf` trap already looked up:
    /// call it and check its answer against the target.
    pub(crate) fn proxy_prototype_from_trap(
        &mut self,
        callee: TrapCallee,
        handler: zun_gc::Obj,
        target: zun_gc::Obj,
    ) -> Result<Value, RunError> {
        const TRAP: &str = "getPrototypeOf";
        zun_gc::root!(target = target);
        let answer =
            self.call_proxy_trap(callee, handler, vec![Value::Object(target.get())])?;
        // §10.5.1 step 8: only an Object or `null` is admitted. Checked before
        // normalising, which reads `undefined` as `null`.
        let undefined = matches!(unbox_arg(&answer), Ok(Value::Void));
        let answer = normalize_proto(answer);
        if undefined || !is_object_or_null(&answer) {
            return Err(self
                .proxy_invariant_error(TRAP, "trap returned neither object nor null"));
        }
        let answer = RootedValue::new(answer);
        if self.op_is_extensible(target.get())? {
            return Ok(answer.get());
        }
        let actual = self.op_get_prototype_of(target.get())?;
        let answer = answer.get();
        if !same_value_of(&answer, &actual) {
            return Err(self.proxy_invariant_error(
                TRAP,
                "proxy target is non-extensible but the trap did not return its actual prototype",
            ));
        }
        Ok(answer)
    }

    // -- §10.5.2 [[SetPrototypeOf]] ----------------------------------------

    pub(crate) fn proxy_set_prototype_of(
        &mut self,
        proxy: zun_gc::Obj,
        prototype: Value,
    ) -> Result<bool, RunError> {
        const TRAP: &str = "setPrototypeOf";
        let parts = self.proxy_parts(proxy, TRAP)?;
        zun_gc::root!(target = parts.target);
        zun_gc::root!(handler = parts.handler);
        let Some(callee) = self.proxy_trap_method(parts, TRAP)? else {
            return self.op_set_prototype_of(target.get(), prototype);
        };
        let prototype = RootedValue::new(prototype);
        let answer = self.call_proxy_trap(
            callee,
            handler.get(),
            vec![Value::Object(target.get()), prototype.get()],
        )?;
        if !zun_gc::with_current_heap(|heap| is_truthy(&answer, heap)) {
            return Ok(false);
        }
        if self.op_is_extensible(target.get())? {
            return Ok(true);
        }
        let actual = self.op_get_prototype_of(target.get())?;
        if !same_value_of(&normalize_proto(prototype.get()), &actual) {
            return Err(self.proxy_invariant_error(
                TRAP,
                "proxy target is non-extensible but the trap accepted a different prototype",
            ));
        }
        Ok(true)
    }

    // -- §10.5.3 [[IsExtensible]] ------------------------------------------

    pub(crate) fn proxy_is_extensible(&mut self, proxy: zun_gc::Obj) -> Result<bool, RunError> {
        const TRAP: &str = "isExtensible";
        let parts = self.proxy_parts(proxy, TRAP)?;
        zun_gc::root!(target = parts.target);
        zun_gc::root!(handler = parts.handler);
        let Some(callee) = self.proxy_trap_method(parts, TRAP)? else {
            return self.op_is_extensible(target.get());
        };
        let answer = self.call_proxy_trap(
            callee,
            handler.get(),
            vec![Value::Object(target.get())],
        )?;
        let answer = zun_gc::with_current_heap(|heap| is_truthy(&answer, heap));
        if answer != self.op_is_extensible(target.get())? {
            return Err(self.proxy_invariant_error(
                TRAP,
                "trap result does not reflect extensibility of proxy target",
            ));
        }
        Ok(answer)
    }

    // -- §10.5.4 [[PreventExtensions]] -------------------------------------

    pub(crate) fn proxy_prevent_extensions(
        &mut self,
        proxy: zun_gc::Obj,
    ) -> Result<bool, RunError> {
        const TRAP: &str = "preventExtensions";
        let parts = self.proxy_parts(proxy, TRAP)?;
        zun_gc::root!(target = parts.target);
        zun_gc::root!(handler = parts.handler);
        let Some(callee) = self.proxy_trap_method(parts, TRAP)? else {
            return self.op_prevent_extensions(target.get());
        };
        let answer = self.call_proxy_trap(
            callee,
            handler.get(),
            vec![Value::Object(target.get())],
        )?;
        let answer = zun_gc::with_current_heap(|heap| is_truthy(&answer, heap));
        if answer && self.op_is_extensible(target.get())? {
            return Err(self.proxy_invariant_error(
                TRAP,
                "trap returned truish but the proxy target is extensible",
            ));
        }
        Ok(answer)
    }

    // -- §10.5.5 [[GetOwnProperty]] ----------------------------------------

    pub(crate) fn proxy_get_own_property(
        &mut self,
        proxy: zun_gc::Obj,
        key: &PropKey,
    ) -> Result<Option<zun_gc::Obj>, RunError> {
        const TRAP: &str = "getOwnPropertyDescriptor";
        let parts = self.proxy_parts(proxy, TRAP)?;
        zun_gc::root!(target = parts.target);
        zun_gc::root!(handler = parts.handler);
        let Some(callee) = self.proxy_trap_method(parts, TRAP)? else {
            return self.op_get_own_property(target.get(), key);
        };
        let answer = self.call_proxy_trap(
            callee,
            handler.get(),
            vec![Value::Object(target.get()), key_value(key)],
        )?;
        let concrete = unbox_arg(&answer).unwrap_or_else(|_| answer.clone());
        let nullish = match &concrete {
            Value::Void | Value::Null => true,
            Value::Any(any) => matches!(
                any.tag(),
                zun_core::AnyTag::Void | zun_core::AnyTag::Null
            ),
            _ => false,
        };
        // Step 8: only an Object or `undefined` is admitted. A function is an
        // object, and `descriptor_object` resolves it to the bag its own
        // properties live in.
        let trap_object = match nullish {
            true => None,
            false => match crate::property_ops::descriptor_object(&concrete) {
                Some(found) => Some(found),
                None => {
                    return Err(self.proxy_invariant_error(
                        TRAP,
                        "trap returned neither object nor undefined",
                    ))
                }
            },
        };
        // Reading the target's own property runs managed code, so the trap's
        // answer is rooted across it.
        zun_gc::root!(trap_object = trap_object);
        let existing = self.op_get_own_property(target.get(), key)?;
        let Some(trap_object) = trap_object.get() else {
            // Step 9: the trap says the property does not exist.
            let Some(existing) = existing else {
                return Ok(None);
            };
            let shape = Desc::parse(existing).shape();
            if shape.has_configurable && !shape.configurable {
                return Err(self.proxy_invariant_error(
                    TRAP,
                    "trap reported a non-configurable own property of the target as non-existent",
                ));
            }
            if !self.op_is_extensible(target.get())? {
                return Err(self.proxy_invariant_error(
                    TRAP,
                    "trap reported an own property of a non-extensible target as non-existent",
                ));
            }
            return Ok(None);
        };
        zun_gc::root!(existing = existing);
        zun_gc::root!(trap_object = trap_object);
        let extensible = self.op_is_extensible(target.get())?;
        let result = self.normalize_descriptor(trap_object.get())?;
        let result = Self::complete_descriptor_object(result);
        zun_gc::root!(result = result);
        let result_desc = Desc::parse(result.get());
        let result_shape = result_desc.shape();
        let target_desc = existing.get().map(Desc::parse);
        let target_shape = target_desc.as_ref().map(Desc::shape);
        let same = match &target_desc {
            Some(found) => Self::descriptor_same_fields(&result_desc, found),
            None => SameFields::default(),
        };
        if !is_compatible(extensible, &result_shape, target_shape.as_ref(), same) {
            return Err(self.proxy_invariant_error(
                TRAP,
                "trap returned a descriptor incompatible with the target's own property",
            ));
        }
        if result_shape.has_configurable && !result_shape.configurable {
            let target_configurable = target_shape.map(|shape| shape.configurable);
            if target_configurable != Some(false) {
                return Err(self.proxy_invariant_error(
                    TRAP,
                    "trap reported a non-configurable descriptor for a property that is \
                     configurable (or missing) on the target",
                ));
            }
            if result_shape.has_writable && !result_shape.writable {
                let target_writable = target_shape.map(|shape| shape.writable);
                if target_writable == Some(true) {
                    return Err(self.proxy_invariant_error(
                        TRAP,
                        "trap reported a non-configurable non-writable descriptor for a \
                         writable property of the target",
                    ));
                }
            }
        }
        Ok(Some(result.get()))
    }

    // -- §10.5.6 [[DefineOwnProperty]] -------------------------------------

    pub(crate) fn proxy_define_own_property(
        &mut self,
        proxy: zun_gc::Obj,
        key: &PropKey,
        descriptor: zun_gc::Obj,
    ) -> Result<bool, RunError> {
        const TRAP: &str = "defineProperty";
        let parts = self.proxy_parts(proxy, TRAP)?;
        zun_gc::root!(target = parts.target);
        zun_gc::root!(handler = parts.handler);
        zun_gc::root!(descriptor = descriptor);
        let Some(callee) = self.proxy_trap_method(parts, TRAP)? else {
            return self.op_define_own_property(target.get(), key, descriptor.get());
        };
        // FromPropertyDescriptor(ToPropertyDescriptor(descObj)): the trap sees
        // a fresh plain descriptor, never the caller's object.
        let normalized = self.normalize_descriptor(descriptor.get())?;
        zun_gc::root!(normalized = normalized);
        let answer = self.call_proxy_trap(
            callee,
            handler.get(),
            vec![
                Value::Object(target.get()),
                key_value(key),
                Value::Object(normalized.get()),
            ],
        )?;
        if !zun_gc::with_current_heap(|heap| is_truthy(&answer, heap)) {
            return Ok(false);
        }
        let existing = self.op_get_own_property(target.get(), key)?;
        zun_gc::root!(existing = existing);
        let extensible = self.op_is_extensible(target.get())?;
        let desc = Desc::parse(normalized.get());
        let shape = desc.shape();
        let setting_config_false = shape.has_configurable && !shape.configurable;
        let Some(found) = existing.get() else {
            if !extensible {
                return Err(self.proxy_invariant_error(
                    TRAP,
                    "trap accepted a new property on a non-extensible target",
                ));
            }
            if setting_config_false {
                return Err(self.proxy_invariant_error(
                    TRAP,
                    "trap accepted a non-configurable property the target does not have",
                ));
            }
            return Ok(true);
        };
        let target_desc = Desc::parse(found);
        let target_shape = target_desc.shape();
        let same = Self::descriptor_same_fields(&desc, &target_desc);
        if !is_compatible(extensible, &shape, Some(&target_shape), same) {
            return Err(self.proxy_invariant_error(
                TRAP,
                "trap accepted a descriptor incompatible with the target's own property",
            ));
        }
        if setting_config_false && target_shape.configurable {
            return Err(self.proxy_invariant_error(
                TRAP,
                "trap accepted making a configurable property of the target non-configurable",
            ));
        }
        if target_shape.is_data()
            && !target_shape.configurable
            && target_shape.writable
            && shape.has_writable
            && !shape.writable
        {
            return Err(self.proxy_invariant_error(
                TRAP,
                "trap accepted making a non-configurable writable property non-writable",
            ));
        }
        Ok(true)
    }

    // -- §10.5.7 [[HasProperty]] -------------------------------------------

    pub(crate) fn proxy_has_property(
        &mut self,
        proxy: zun_gc::Obj,
        key: &PropKey,
    ) -> Result<bool, RunError> {
        const TRAP: &str = "has";
        let parts = self.proxy_parts(proxy, TRAP)?;
        zun_gc::root!(target = parts.target);
        zun_gc::root!(handler = parts.handler);
        let Some(callee) = self.proxy_trap_method(parts, TRAP)? else {
            return self.op_has_property(target.get(), key);
        };
        let answer = self.call_proxy_trap(
            callee,
            handler.get(),
            vec![Value::Object(target.get()), key_value(key)],
        )?;
        let answer = zun_gc::with_current_heap(|heap| is_truthy(&answer, heap));
        if !answer {
            let existing = self.op_get_own_property(target.get(), key)?;
            if let Some(found) = existing {
                let shape = Desc::parse(found).shape();
                if shape.has_configurable && !shape.configurable {
                    return Err(self.proxy_invariant_error(
                        TRAP,
                        "trap returned falsish for a non-configurable own property of the target",
                    ));
                }
                if !self.op_is_extensible(target.get())? {
                    return Err(self.proxy_invariant_error(
                        TRAP,
                        "trap returned falsish for an own property of a non-extensible target",
                    ));
                }
            }
        }
        Ok(answer)
    }

    // -- §10.5.8 [[Get]] ---------------------------------------------------

    pub(crate) fn proxy_get(
        &mut self,
        proxy: zun_gc::Obj,
        key: &PropKey,
        receiver: Value,
    ) -> Result<Value, RunError> {
        const TRAP: &str = "get";
        let parts = self.proxy_parts(proxy, TRAP)?;
        zun_gc::root!(target = parts.target);
        zun_gc::root!(handler = parts.handler);
        let Some(callee) = self.proxy_trap_method(parts, TRAP)? else {
            return self.proxy_forward_get(target.get(), key, receiver);
        };
        let answer = RootedValue::new(self.call_proxy_trap(
            callee,
            handler.get(),
            vec![Value::Object(target.get()), key_value(key), receiver],
        )?);
        let Some(found) = self.op_get_own_property(target.get(), key)? else {
            return Ok(answer.get());
        };
        let answer = answer.get();
        let desc = Desc::parse(found);
        let shape = desc.shape();
        if shape.has_configurable && !shape.configurable {
            if shape.is_data() && !shape.writable && !same_value_of(&answer, &desc.value_as()) {
                return Err(self.proxy_invariant_error(
                    TRAP,
                    "trap returned a different value for a non-writable, non-configurable own \
                     property of the target",
                ));
            }
            if shape.is_accessor() && desc.get.is_none() {
                let undefined = matches!(unbox_arg(&answer), Ok(Value::Void) | Ok(Value::Null));
                if !undefined {
                    return Err(self.proxy_invariant_error(
                        TRAP,
                        "trap returned a value for a non-configurable accessor property of the \
                         target that has no getter",
                    ));
                }
            }
        }
        Ok(answer)
    }

    /// A trap-less `[[Get]]` forwarded to the target: a nested proxy runs its
    /// own `[[Get]]`, an array exposes `length` and its elements, everything
    /// else is an ordinary member read.
    fn proxy_forward_get(
        &mut self,
        target: zun_gc::Obj,
        key: &PropKey,
        receiver: Value,
    ) -> Result<Value, RunError> {
        if Self::is_proxy(target) {
            // Through the facade, so a nested proxy runs its own `[[Get]]`.
            return self.op_get(target, key, receiver);
        }
        let name = match key {
            PropKey::Sym(symbol) => {
                let stored =
                    zun_gc::with_current_heap(|heap| heap.dynamic_get_symbol(target, *symbol));
                return Ok(stored.map(Value::Any).unwrap_or(Value::Void));
            }
            PropKey::Str(name) => name.as_str(),
        };
        // A class record keeps none of its statics in a property table: its
        // `[[GetOwnProperty]]` is what names them (§15.7.14).
        let (mut target, mut receiver) = (target, receiver);
        let is_class = zun_gc::with_current_heap(|heap| {
            heap.dynamic_class_descriptor(target).is_some()
        });
        if is_class {
            zun_gc::root!(record = target);
            let rooted = RootedValue::new(receiver);
            let own = self.op_get_own_property(record.get(), key)?;
            (target, receiver) = (record.get(), rooted.get());
            if let Some(found) = own {
                let desc = Desc::parse(found);
                if !desc.shape().is_accessor() {
                    return Ok(match desc.value_as() {
                        Value::Any(any) => zun_gc::with_current_heap(|heap| {
                            Value::unbox_any(any, heap).unwrap_or(Value::Any(any))
                        }),
                        other => other,
                    });
                }
                let Some(getter) = desc.get else {
                    return Ok(Value::Void);
                };
                let args = self.with_this_value(getter, receiver, Vec::new());
                return self.invoke_function_value(getter, args);
            }
        }
        // §10.5.8 step 6 is `target.[[Get]](P, Receiver)`: an accessor runs
        // with the receiver, and a function's own properties are not in the
        // record that carries it.
        if let Some(handle) = zun_gc::with_current_heap(|heap| heap.boxed_function(target)) {
            if let Some(found) = self.proxy_function_member(handle, name) {
                return Ok(found);
            }
        }
        if object(&receiver) != Some(target) {
            if let Some(getter) = Self::forwarded_getter(target, name) {
                let args = self.with_this_value(getter, receiver, Vec::new());
                return self.invoke_function_value(getter, args);
            }
        }
        // §10.4.5.4: a typed array answers its own numeric keys.
        if let Some(len) = crate::typed_arrays::element_len(target) {
            if let Some(index) = name.parse::<usize>().ok().filter(|i| i.to_string() == name) {
                let element = (index < len)
                    .then(|| crate::typed_arrays::read_element(target, index))
                    .flatten();
                return Ok(element.unwrap_or(Value::Void));
            }
        }
        let array = zun_gc::with_current_heap(|heap| {
            heap.array_len(target).map(|len| {
                if name == "length" {
                    Some(Value::Float(len as f64, zun_il::NumKind::F64))
                } else if let Some(index) =
                    name.parse::<usize>().ok().filter(|i| i.to_string() == name)
                {
                    Some(
                        heap.array_get(target, index)
                            .filter(|any| !any.is_hole())
                            .and_then(|any| Value::unbox_any(any, heap))
                            .unwrap_or(Value::Void),
                    )
                } else {
                    None
                }
            })
        });
        if let Some(Some(value)) = array {
            return Ok(value);
        }
        // §10.4.3.5 StringGetOwnProperty: a String wrapper owns its code units
        // and `length`, which no property table lists.
        if self.string_wrapper_owns(target, name) {
            let text = self.string_wrapper_text(target).unwrap_or_default();
            if name == "length" {
                let length = zun_core::wtf16::len16(&text) as f64;
                return Ok(Value::Float(length, zun_il::NumKind::F64));
            }
            let unit = name
                .parse::<usize>()
                .ok()
                .and_then(|at| zun_core::wtf16::encode(&text).nth(at));
            return Ok(unit.map_or(Value::Void, |unit| {
                Value::Str(zun_core::wtf16::from_units(&[unit]).into())
            }));
        }
        if let Some(Value::Any(any)) =
            zun_gc::with_current_heap(|heap| heap.dynamic_get(target, name).map(Value::Any))
        {
            return Ok(zun_gc::with_current_heap(|heap| {
                Value::unbox_any(any, heap).unwrap_or(Value::Void)
            }));
        }
        let found = self.dynamic_member_get(target, name)?;
        // §10.1.8.1 step 3: a function inherits these from
        // `Function.prototype`, which the record carrying it does not list.
        if matches!(found, Value::Void)
            && matches!(name, "call" | "apply" | "bind")
            && zun_gc::with_current_heap(|heap| heap.boxed_function(target).is_some())
        {
            return Ok(self.function_prototype_member(name).unwrap_or(found));
        }
        Ok(found)
    }

    /// `prototype`, `name`, `length` and script-defined properties of a
    /// function target, or `None` when the function has no such property.
    fn proxy_function_member(
        &mut self,
        handle: zun_core::FunctionHandle,
        name: &str,
    ) -> Option<Value> {
        if name == "prototype" {
            self.ensure_function_prototype(handle);
        }
        let bag = crate::function_expando_bag(handle);
        let own = zun_gc::with_current_heap(|heap| {
            heap.dynamic_get_function(bag, name)
                .map(Value::Function)
                .or_else(|| {
                    heap.dynamic_get(bag, name)
                        .and_then(|any| Value::unbox_any(any, heap))
                })
        });
        if own.is_some() {
            return own;
        }
        if name == "prototype" {
            return Self::function_prototype_property(handle).map(Value::Object);
        }
        if (name == "name" || name == "length") && !Self::function_meta_deleted(handle, name) {
            return self.function_meta(handle, name);
        }
        None
    }

    /// The getter a read of `name` on the ordinary object `target` would run:
    /// the first holder on its prototype chain has an accessor there.
    fn forwarded_getter(target: zun_gc::Obj, name: &str) -> Option<zun_core::FunctionHandle> {
        let root = Self::object_prototype_singleton();
        zun_gc::with_current_heap(|heap| {
            if !heap.is_dynamic_object(target)
                || heap.is_instance_bag(target)
                || heap.array_len(target).is_some()
            {
                return None;
            }
            let mut current = target;
            for _ in 0..256 {
                if let Some(getter) = heap.dynamic_accessor_getter(current, name) {
                    return Some(getter);
                }
                if heap.dynamic_has_own(current, name) {
                    return None;
                }
                current = match heap.dynamic_prototype(current) {
                    Some(link) => {
                        let address = link.as_object()?;
                        unsafe { zun_gc::Obj::from_addr(address as *mut u64) }
                    }
                    // No explicit link: `Object.prototype`.
                    None if current != root => root,
                    None => return None,
                };
                if heap.proxy_target(current).is_some() {
                    return None;
                }
            }
            None
        })
    }

    /// Whether a trap-less `[[Set]]` on `target` can go through the generic
    /// `OrdinarySet`: a plain dynamic object or an array. A function or class
    /// record and a typed instance keep the direct store below, because their
    /// properties are not all reachable through `defineProperty`.
    fn forwards_ordinary_set(target: zun_gc::Obj) -> bool {
        zun_gc::with_current_heap(|heap| {
            heap.array_len(target).is_some()
                || heap.typed_array_element(target).is_some()
                || (heap.is_dynamic_object(target)
                    && !heap.is_instance_bag(target)
                    && heap.boxed_function(target).is_none()
                    && heap.dynamic_class_descriptor(target).is_none())
        })
    }

    /// A trap-less `[[Set]]` forwarded to the target.
    fn proxy_forward_set(
        &mut self,
        target: zun_gc::Obj,
        key: &PropKey,
        value: Value,
        receiver: Value,
    ) -> Result<bool, RunError> {
        if Self::is_proxy(target) {
            // Through the facade, so a nested proxy runs its own `[[Set]]`.
            return self.op_set(target, key, value, receiver);
        }
        // §10.5.9 step 6 is `target.[[Set]](P, V, Receiver)`: with a receiver
        // other than the target, `OrdinarySet` asks the *receiver* for
        // `[[GetOwnProperty]]` and `[[DefineOwnProperty]]`, so the proxy's own
        // traps for those run.
        if object(&receiver) != Some(target) && Self::forwards_ordinary_set(target) {
            return self.op_set(target, key, value, receiver);
        }
        // §10.1.9.2: a typed instance (a class instance, a primitive wrapper)
        // has no property table until its first expando, so the direct store
        // below would drop the write. `Reflect.set` creates the table and
        // honours declared fields.
        let typed_instance = zun_gc::with_current_heap(|heap| {
            (!heap.is_dynamic_object(target) || heap.is_instance_bag(target))
                && heap.array_len(target).is_none()
                && heap.boxed_function(target).is_none()
                && target.has_typed_layout()
        });
        if typed_instance {
            let answer =
                self.reflect_set(&[Value::Object(target), key_value(key), value])?;
            return Ok(zun_gc::with_current_heap(|heap| is_truthy(&answer, heap)));
        }
        match key {
            PropKey::Sym(symbol) => {
                if let Some(any) = zun_gc::with_current_heap_mut(|heap| value.box_any(heap)) {
                    zun_gc::with_current_heap_mut(|heap| {
                        heap.dynamic_set_symbol(target, *symbol, any)
                    });
                }
                Ok(true)
            }
            PropKey::Str(name) => {
                if zun_gc::with_current_heap(|heap| heap.array_len(target).is_some()) {
                    let key_value = Value::Str(name.clone().into());
                    self.reflect_set(&[Value::Object(target), key_value, value])?;
                    return Ok(true);
                }
                if let Some(any) = zun_gc::with_current_heap_mut(|heap| value.box_any(heap)) {
                    zun_gc::with_current_heap_mut(|heap| {
                        heap.dynamic_set(target, name.clone(), any);
                    });
                }
                Ok(true)
            }
        }
    }

    // -- §10.5.9 [[Set]] ---------------------------------------------------

    pub(crate) fn proxy_set(
        &mut self,
        proxy: zun_gc::Obj,
        key: &PropKey,
        value: Value,
        receiver: Value,
    ) -> Result<bool, RunError> {
        const TRAP: &str = "set";
        let parts = self.proxy_parts(proxy, TRAP)?;
        zun_gc::root!(target = parts.target);
        zun_gc::root!(handler = parts.handler);
        let Some(callee) = self.proxy_trap_method(parts, TRAP)? else {
            return self.proxy_forward_set(target.get(), key, value, receiver);
        };
        let value = RootedValue::new(value);
        let answer = self.call_proxy_trap(
            callee,
            handler.get(),
            vec![
                Value::Object(target.get()),
                key_value(key),
                value.get(),
                receiver,
            ],
        )?;
        if !zun_gc::with_current_heap(|heap| is_truthy(&answer, heap)) {
            return Ok(false);
        }
        let Some(found) = self.op_get_own_property(target.get(), key)? else {
            return Ok(true);
        };
        let value = value.get();
        let desc = Desc::parse(found);
        let shape = desc.shape();
        if shape.has_configurable && !shape.configurable {
            if shape.is_data() && !shape.writable && !same_value_of(&value, &desc.value_as()) {
                return Err(self.proxy_invariant_error(
                    TRAP,
                    "trap returned truish for a non-writable, non-configurable own property of \
                     the target",
                ));
            }
            if shape.is_accessor() && desc.set.is_none() {
                return Err(self.proxy_invariant_error(
                    TRAP,
                    "trap returned truish for a non-configurable accessor property of the target \
                     that has no setter",
                ));
            }
        }
        Ok(true)
    }

    // -- §10.5.10 [[Delete]] -----------------------------------------------

    pub(crate) fn proxy_delete(
        &mut self,
        proxy: zun_gc::Obj,
        key: &PropKey,
    ) -> Result<bool, RunError> {
        const TRAP: &str = "deleteProperty";
        let parts = self.proxy_parts(proxy, TRAP)?;
        zun_gc::root!(target = parts.target);
        zun_gc::root!(handler = parts.handler);
        let Some(callee) = self.proxy_trap_method(parts, TRAP)? else {
            return self.op_delete(target.get(), key);
        };
        let answer = self.call_proxy_trap(
            callee,
            handler.get(),
            vec![Value::Object(target.get()), key_value(key)],
        )?;
        if !zun_gc::with_current_heap(|heap| is_truthy(&answer, heap)) {
            return Ok(false);
        }
        let Some(found) = self.op_get_own_property(target.get(), key)? else {
            return Ok(true);
        };
        let shape = Desc::parse(found).shape();
        if shape.has_configurable && !shape.configurable {
            return Err(self.proxy_invariant_error(
                TRAP,
                "trap returned truish for a non-configurable own property of the target",
            ));
        }
        if !self.op_is_extensible(target.get())? {
            return Err(self.proxy_invariant_error(
                TRAP,
                "trap returned truish for an own property of a non-extensible target",
            ));
        }
        Ok(true)
    }

    // -- §10.5.11 [[OwnPropertyKeys]] --------------------------------------

    pub(crate) fn proxy_own_property_keys(
        &mut self,
        proxy: zun_gc::Obj,
    ) -> Result<Vec<PropKey>, RunError> {
        const TRAP: &str = "ownKeys";
        let parts = self.proxy_parts(proxy, TRAP)?;
        zun_gc::root!(target = parts.target);
        zun_gc::root!(handler = parts.handler);
        let Some(callee) = self.proxy_trap_method(parts, TRAP)? else {
            return self.op_own_property_keys(target.get());
        };
        let answer = self.call_proxy_trap(
            callee,
            handler.get(),
            vec![Value::Object(target.get())],
        )?;
        let keys = self.proxy_key_list(&answer)?;
        // Step 9: the trap result may not repeat a key.
        for (index, key) in keys.iter().enumerate() {
            if keys[..index].iter().any(|seen| same_prop_key(seen, key)) {
                return Err(self.proxy_invariant_error(TRAP, "trap returned duplicate entries"));
            }
        }
        let extensible = self.op_is_extensible(target.get())?;
        let target_keys = self.op_own_property_keys(target.get())?;
        let mut configurable: Vec<PropKey> = Vec::new();
        let mut non_configurable: Vec<PropKey> = Vec::new();
        for key in target_keys {
            let found = self.op_get_own_property(target.get(), &key)?;
            let locked = found.is_some_and(|descriptor| {
                let shape = Desc::parse(descriptor).shape();
                shape.has_configurable && !shape.configurable
            });
            if locked {
                non_configurable.push(key);
            } else {
                configurable.push(key);
            }
        }
        if extensible && non_configurable.is_empty() {
            return Ok(keys);
        }
        let mut unchecked: Vec<PropKey> = keys.clone();
        for key in &non_configurable {
            match unchecked.iter().position(|seen| same_prop_key(seen, key)) {
                Some(at) => {
                    unchecked.remove(at);
                }
                None => {
                    return Err(self.proxy_invariant_error(
                        TRAP,
                        &format!(
                            "trap result did not include {}",
                            describe_prop_key(key)
                        ),
                    ))
                }
            }
        }
        if extensible {
            return Ok(keys);
        }
        for key in &configurable {
            match unchecked.iter().position(|seen| same_prop_key(seen, key)) {
                Some(at) => {
                    unchecked.remove(at);
                }
                None => {
                    return Err(self.proxy_invariant_error(
                        TRAP,
                        &format!(
                            "trap result did not include {}",
                            describe_prop_key(key)
                        ),
                    ))
                }
            }
        }
        if !unchecked.is_empty() {
            return Err(self.proxy_invariant_error(
                TRAP,
                "trap returned extra keys for a non-extensible target",
            ));
        }
        Ok(keys)
    }

    /// `CreateListFromArrayLike(trapResult, « String, Symbol »)` (§7.3.18).
    fn proxy_key_list(&mut self, answer: &Value) -> Result<Vec<PropKey>, RunError> {
        let Some(array) = object(answer) else {
            return Err(self.proto_type_error("proxy ownKeys trap result is not a list"));
        };
        let Some(count) = zun_gc::with_current_heap(|heap| heap.array_len(array)) else {
            return Err(self.proto_type_error("proxy ownKeys trap result is not a list"));
        };
        let decoded: Vec<Option<PropKey>> = zun_gc::with_current_heap(|heap| {
            (0..count)
                .map(|index| {
                    heap.array_get(array, index)
                        .and_then(|entry| super::object_ops::prop_key_of_any(entry, heap))
                })
                .collect()
        });
        let mut keys = Vec::with_capacity(decoded.len());
        for entry in decoded {
            match entry {
                Some(key) => keys.push(key),
                None => {
                    return Err(self.proto_type_error(
                        "proxy ownKeys trap result entry is not a string or symbol",
                    ))
                }
            }
        }
        Ok(keys)
    }

    // -- §10.5.12 [[Call]] -------------------------------------------------

    pub(crate) fn proxy_call(
        &mut self,
        proxy: zun_gc::Obj,
        this_argument: Value,
        arguments: Vec<Value>,
    ) -> Result<Value, RunError> {
        zun_gc::root!(proxy = proxy);
        let array = self.proxy_values_array(&arguments);
        self.proxy_call_array(proxy.get(), this_argument, array)
    }

    /// `[[Call]]` with the arguments already in a managed array, which is what
    /// every call site but a callable trap has.
    pub(crate) fn proxy_call_array(
        &mut self,
        proxy: zun_gc::Obj,
        this_argument: Value,
        array: zun_gc::Obj,
    ) -> Result<Value, RunError> {
        const TRAP: &str = "apply";
        let parts = self.proxy_parts(proxy, TRAP)?;
        zun_gc::root!(target = parts.target);
        zun_gc::root!(handler = parts.handler);
        zun_gc::root!(array = array);
        let Some(callee) = self.proxy_trap_method(parts, TRAP)? else {
            return self.proxy_forward_call(target.get(), this_argument, array.get());
        };
        self.call_proxy_trap(
            callee,
            handler.get(),
            vec![
                Value::Object(target.get()),
                this_argument,
                Value::Object(array.get()),
            ],
        )
    }

    /// `Call(target, thisArgument, argumentsList)` for a proxy with no `apply`
    /// trap.
    fn proxy_forward_call(
        &mut self,
        target: zun_gc::Obj,
        this_argument: Value,
        array: zun_gc::Obj,
    ) -> Result<Value, RunError> {
        // A proxy over another proxy forwards to that proxy's own `[[Call]]`.
        if Self::is_proxy(target) {
            return self.proxy_call_array(target, this_argument, array);
        }
        let Some(handle) = zun_gc::with_current_heap(|heap| heap.boxed_function(target)) else {
            return Err(self.proto_type_error("proxy target is not a function"));
        };
        zun_gc::root!(array = array);
        let mut spread = self.read_array_values(array.get())?;
        // §10.5.12 step 6 is `Call(target, thisArgument, argumentsList)`.
        if self.handle_takes_this(handle) {
            spread.insert(0, this_argument);
        }
        let result = self.invoke_function_value(handle, spread)?;
        let boxed = zun_gc::with_current_heap_mut(|heap| result.box_any_cell(heap))
            .unwrap_or_else(zun_core::Any::null);
        Ok(Value::Any(boxed))
    }

    // -- §10.5.13 [[Construct]] --------------------------------------------

    /// `[[Construct]]` with the arguments already in a managed array, which is
    /// the shape every construct path in the interpreter carries them in.
    pub(crate) fn proxy_construct_array(
        &mut self,
        proxy: zun_gc::Obj,
        array: zun_gc::Obj,
        new_target: Value,
    ) -> Result<Value, RunError> {
        const TRAP: &str = "construct";
        let parts = self.proxy_parts(proxy, TRAP)?;
        zun_gc::root!(target = parts.target);
        zun_gc::root!(handler = parts.handler);
        zun_gc::root!(array = array);
        let Some(callee) = self.proxy_trap_method(parts, TRAP)? else {
            return self.proxy_forward_construct(target.get(), array.get(), new_target);
        };
        // The trap's `target` is the target as script wrote it: a class value
        // is its descriptor, not the record the heap keeps it in.
        let target_value = zun_gc::with_current_heap(|heap| {
            match heap.dynamic_class_descriptor(target.get()) {
                Some(descriptor) => Value::Any(descriptor),
                None => Value::Object(target.get()),
            }
        });
        let answer = self.call_proxy_trap(
            callee,
            handler.get(),
            vec![target_value, Value::Object(array.get()), new_target],
        )?;
        let concrete = unbox_arg(&answer).unwrap_or_else(|_| answer.clone());
        if !is_object(&concrete) {
            return Err(self
                .proxy_invariant_error(TRAP, "trap returned non-object"));
        }
        Ok(answer)
    }

    /// `Construct(target, argumentsList, newTarget)` for a proxy with no
    /// `construct` trap.
    fn proxy_forward_construct(
        &mut self,
        target: zun_gc::Obj,
        array: zun_gc::Obj,
        new_target: Value,
    ) -> Result<Value, RunError> {
        if Self::is_proxy(target) {
            return self.proxy_construct_array(target, array, new_target);
        }
        let descriptor =
            zun_gc::with_current_heap(|heap| heap.dynamic_class_descriptor(target));
        if let Some(descriptor) = descriptor {
            // A function `newTarget` (`super()` in a class over the proxy)
            // gives the instance its `prototype`, as `Reflect.construct` does.
            if matches!(unbox_arg(&new_target), Ok(Value::Function(_))) {
                return self.col_reflect(
                    "reflectConstructNew",
                    &[Value::Any(descriptor), Value::Object(array), new_target],
                );
            }
            let token = descriptor.as_class_descriptor().ok_or(RunError::BadToken)?;
            let values = self.read_array_values(array)?;
            return self.construct_class_from_descriptor(token, values);
        }
        let handle = zun_gc::with_current_heap(|heap| heap.boxed_function(target));
        let Some(handle) = handle else {
            return Err(self.proto_type_error("value is not a constructor"));
        };
        // §10.4.1.2: a bound function constructs its target with the bound
        // arguments in front; the bound `this` is discarded.
        if handle.is_bound() {
            let values = self.read_array_values(array)?;
            if let Some((token, mut bound)) = Self::bound_class(handle) {
                bound.extend(values);
                return self.construct_class_from_descriptor(token, bound);
            }
            let (handle, mut values) = self.unwrap_bound_chain(handle, values)?;
            if self.handle_takes_this(handle) && !values.is_empty() {
                values.remove(0);
            }
            return self.construct_ordinary_function(handle, handle, values, None);
        }
        // §10.1.13 GetPrototypeFromConstructor: the instance's prototype is
        // `newTarget.[[Get]]("prototype")`, which for a proxy `newTarget` is
        // observable through its `get` trap.
        if let Some(proxy) = object(&new_target).filter(|found| Self::is_proxy(*found)) {
            zun_gc::root!(array = array);
            zun_gc::root!(proxy = proxy);
            let key = PropKey::Str("prototype".to_owned());
            let receiver = Value::Object(proxy.get());
            let found = self.proxy_get(proxy.get(), &key, receiver)?;
            // Anything but an object leaves `Object.prototype`.
            let prototype = object(&found);
            zun_gc::root!(prototype = prototype);
            let values = self.read_array_values(array.get())?;
            return self.construct_ordinary_function_with(
                handle,
                handle,
                values,
                Some(Value::Object(proxy.get())),
                Some(prototype.get()),
            );
        }
        let values = self.read_array_values(array)?;
        // A function `newTarget` other than the target supplies the prototype
        // and is what `new.target` reads.
        let proto_source = match unbox_arg(&new_target) {
            Ok(Value::Function(named)) => named,
            _ => handle,
        };
        self.construct_ordinary_function(handle, proto_source, values, None)
    }
}

/// Two property keys name the same property.
fn same_prop_key(left: &PropKey, right: &PropKey) -> bool {
    match (left, right) {
        (PropKey::Str(left), PropKey::Str(right)) => left == right,
        (PropKey::Sym(left), PropKey::Sym(right)) => left == right,
        _ => false,
    }
}

/// A property key as an invariant message names it.
fn describe_prop_key(key: &PropKey) -> String {
    match key {
        PropKey::Str(text) => format!("'{text}'"),
        PropKey::Sym(_) => "a symbol key".to_owned(),
    }
}
