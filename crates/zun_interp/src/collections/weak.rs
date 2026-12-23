//! WeakMap / WeakSet / WeakRef / FinalizationRegistry native methods.
//!
//! Extracted verbatim from the `call_managed_collection_inner` dispatch;
//! each arm routes here by its unique native method name.

use super::*;

impl<'a> Interp<'a> {
    pub(super) fn col_weak(&mut self, name: &str, args: &[Value]) -> Result<Value, RunError> {
        match name {
            "weakMapNew" => {
                let object = zun_gc::with_current_heap_mut(|heap| heap.alloc_weak_map());
                Ok(Value::Any(zun_core::Any::object(object.addr() as usize)))
            }
            "weakMapSet" => {
                let recv = args.first().ok_or(RunError::BadToken)?.clone();
                let map_object = object(&recv).ok_or(RunError::BadToken)?;
                let key = weak_key(args.get(1).ok_or(RunError::BadToken)?).ok_or_else(|| {
                    RunError::Native("TypeError: Invalid value used as weak map key".to_string())
                })?;
                let raw = args.get(2).ok_or(RunError::BadToken)?;
                // A non-object value is boxed into a hidden dynamic object so
                // the ephemeron floor (object -> object) can hold it. The box
                // is recognised by a typed slot, never by a property name.
                let value = match raw {
                    Value::Function(_) => weak_key(raw),
                    _ => object(raw),
                }
                .unwrap_or_else(|| {
                    zun_gc::with_current_heap_mut(|heap| {
                        let boxed = raw.box_any(heap).unwrap_or_else(zun_core::Any::void);
                        heap.alloc_weak_value_box(boxed)
                    })
                });
                zun_gc::with_current_heap_mut(|heap| {
                    heap.weak_map_set_object(map_object, key, value)
                });
                Ok(recv)
            }
            "weakMapGet" => {
                let map_object =
                    object(args.first().ok_or(RunError::BadToken)?).ok_or(RunError::BadToken)?;
                let Some(key) = weak_key(args.get(1).ok_or(RunError::BadToken)?) else {
                    return Ok(Value::Void);
                };
                Ok(zun_gc::with_current_heap(|heap| {
                    heap.weak_map_get_value_object(map_object, key)
                        // Only the engine's own box unwraps. The marker is a
                        // nameless internal slot, not a key: keying it as
                        // `__wmv` made `wm.get(k)` return `42` for a stored
                        // `{__wmv: 42, real: 1}` (node returns the object).
                        .map(|value| match heap.dynamic_weak_value(value) {
                            Some(inner) => Value::Any(inner),
                            None => Value::Any(zun_core::Any::object(value.addr() as usize)),
                        })
                })
                .unwrap_or(Value::Void))
            }
            "weakMapHas" => {
                let map_object =
                    object(args.first().ok_or(RunError::BadToken)?).ok_or(RunError::BadToken)?;
                let Some(key) = weak_key(args.get(1).ok_or(RunError::BadToken)?) else {
                    return Ok(Value::Bool(false));
                };
                Ok(Value::Bool(zun_gc::with_current_heap(|heap| {
                    heap.weak_map_has_object(map_object, key)
                })))
            }
            "weakMapDelete" => {
                let map_object =
                    object(args.first().ok_or(RunError::BadToken)?).ok_or(RunError::BadToken)?;
                let Some(key) = weak_key(args.get(1).ok_or(RunError::BadToken)?) else {
                    return Ok(Value::Bool(false));
                };
                Ok(Value::Bool(zun_gc::with_current_heap_mut(|heap| {
                    heap.weak_map_delete_object(map_object, key)
                })))
            }
            "weakSetNew" => {
                // A WeakSet reuses the WeakMap ephemeron floor; entries are
                // stored value-less by keying each object to itself. The brand
                // is what tells the two kinds apart.
                let object = zun_gc::with_current_heap_mut(|heap| heap.alloc_weak_set());
                Ok(Value::Any(zun_core::Any::object(object.addr() as usize)))
            }
            "weakSetAdd" => {
                let recv = args.first().ok_or(RunError::BadToken)?.clone();
                let set_object = object(&recv).ok_or(RunError::BadToken)?;
                let key = weak_key(args.get(1).ok_or(RunError::BadToken)?).ok_or_else(|| {
                    RunError::Native("TypeError: Invalid value used in weak set".to_string())
                })?;
                zun_gc::with_current_heap_mut(|heap| {
                    heap.weak_map_set_object(set_object, key, key)
                });
                Ok(recv)
            }
            "weakSetHas" => {
                let set_object =
                    object(args.first().ok_or(RunError::BadToken)?).ok_or(RunError::BadToken)?;
                let Some(key) = weak_key(args.get(1).ok_or(RunError::BadToken)?) else {
                    return Ok(Value::Bool(false));
                };
                Ok(Value::Bool(zun_gc::with_current_heap(|heap| {
                    heap.weak_map_has_object(set_object, key)
                })))
            }
            "weakSetDelete" => {
                let set_object =
                    object(args.first().ok_or(RunError::BadToken)?).ok_or(RunError::BadToken)?;
                let Some(key) = weak_key(args.get(1).ok_or(RunError::BadToken)?) else {
                    return Ok(Value::Bool(false));
                };
                Ok(Value::Bool(zun_gc::with_current_heap_mut(|heap| {
                    heap.weak_map_delete_object(set_object, key)
                })))
            }
            "weakRefNew" => {
                // A function value has no heap object of its own: the reference is
                // held through its closure environment.
                if let Value::Function(handle) = args.first().ok_or(RunError::BadToken)? {
                    let object =
                        zun_gc::with_current_heap_mut(|heap| heap.alloc_weak_ref_function(*handle));
                    return Ok(Value::Any(zun_core::Any::object(object.addr() as usize)));
                }
                let invalid = || RunError::Native("TypeError: WeakRef: invalid target".into());
                let argument = args.first().ok_or(RunError::BadToken)?;
                // An unregistered symbol is a legal target; it owns no managed storage.
                if let Value::Any(any) = argument {
                    if let Some(symbol) = any.as_symbol() {
                        if zun_gc::with_current_heap(|heap| heap.symbol_key_for(symbol).is_some()) {
                            return Err(invalid());
                        }
                        let object =
                            zun_gc::with_current_heap_mut(|heap| heap.alloc_weak_ref_symbol(symbol));
                        return Ok(Value::Any(zun_core::Any::object(object.addr() as usize)));
                    }
                }
                // Any other primitive (and a BigInt, which is a managed object here)
                // is not a valid target.
                let target = object(argument)
                    .filter(|candidate| {
                        zun_gc::with_current_heap(|heap| heap.bigint_value(*candidate).is_none())
                    })
                    .ok_or_else(invalid)?;
                // A function boxed into `any` arrives as its cell: hold the function.
                if let Some(function) = zun_gc::with_current_heap(|heap| heap.function_of_cell(target)) {
                    let object =
                        zun_gc::with_current_heap_mut(|heap| heap.alloc_weak_ref_function(function));
                    return Ok(Value::Any(zun_core::Any::object(object.addr() as usize)));
                }
                let object = zun_gc::with_current_heap_mut(|heap| heap.alloc_weak_ref(target));
                Ok(Value::Any(zun_core::Any::object(object.addr() as usize)))
            }
            "weakRefDeref" => {
                let ref_object =
                    object(args.first().ok_or(RunError::BadToken)?).ok_or(RunError::BadToken)?;
                if let Some(function) =
                    zun_gc::with_current_heap(|heap| heap.weak_ref_get_function(ref_object))
                {
                    return Ok(Value::Function(function));
                }
                if let Some(symbol) =
                    zun_gc::with_current_heap(|heap| heap.weak_ref_get_symbol(ref_object))
                {
                    return Ok(Value::Any(zun_core::Any::symbol(symbol)));
                }
                Ok(
                    zun_gc::with_current_heap(|heap| heap.weak_ref_get_object(ref_object))
                        .map(|target| Value::Any(zun_core::Any::object(target.addr() as usize)))
                        .unwrap_or(Value::Void),
                )
            }
            "finalizationRegistryNew" => {
                let cleanup = match args.first().ok_or(RunError::BadToken)? {
                    Value::Function(callback) => *callback,
                    _ => return Err(RunError::BadToken),
                };
                let object = zun_gc::with_current_heap_mut(|heap| {
                    let registry = heap.alloc(0, zun_gc::RuntimeKind::FinalizationRegistry, 0);
                    heap.finalization_registry_set_cleanup(registry, cleanup);
                    registry
                });
                Ok(Value::Object(object))
            }
            "finalizationRegister" => {
                let registry =
                    object(args.first().ok_or(RunError::BadToken)?).ok_or(RunError::BadToken)?;
                let target = args.get(1).and_then(weak_identity).ok_or_else(|| {
                    RunError::Native(
                        "TypeError: FinalizationRegistry.prototype.register: invalid target".into(),
                    )
                })?;
                if args.get(2).and_then(weak_identity) == Some(target) {
                    return Err(RunError::Native(
                        "TypeError: FinalizationRegistry.prototype.register: target and holdings must not be same"
                            .into(),
                    ));
                }
                // The held value is an arbitrary immediate `Any` carrier; box a
                // non-`any` operand into one so an object held value is traced.
                // `register(target)` holds `undefined`.
                let held = zun_gc::with_current_heap_mut(|heap| {
                    let held = args.get(2).cloned().unwrap_or(Value::Void);
                    held.box_any(heap).ok_or(RunError::BadToken)
                })?;
                // §26.2.3.2 step 5: `undefined` means the registration is
                // permanently un-unregisterable; any other value that cannot be
                // held weakly is a TypeError. `null`, a number, a string and a
                // registered symbol all reach here and must be rejected.
                let unregister_token = match args.get(3) {
                    None => None,
                    Some(value) if is_undefined(value) => None,
                    Some(value) => Some(weak_identity(value).ok_or_else(|| {
                        RunError::Native(
                            "TypeError: FinalizationRegistry.prototype.register: \
                             invalid unregister token"
                                .into(),
                        )
                    })?),
                };
                zun_gc::with_current_heap_mut(|heap| {
                    let cleanup = heap
                        .finalization_registry_cleanup(registry)
                        .ok_or(RunError::BadToken)?;
                    heap.finalization_register_identity(
                        target,
                        held,
                        cleanup,
                        unregister_token,
                        registry.addr() as usize,
                    );
                    Ok::<(), RunError>(())
                })?;
                Ok(Value::Void)
            }
            "finalizationUnregister" => {
                let registry =
                    object(args.first().ok_or(RunError::BadToken)?).ok_or(RunError::BadToken)?;
                let token = args.get(1).and_then(weak_identity).ok_or_else(|| {
                    RunError::Native("TypeError: Invalid unregisterToken".into())
                })?;
                Ok(Value::Bool(zun_gc::with_current_heap_mut(|heap| {
                    heap.finalization_unregister_identity(token, registry.addr() as usize)
                })))
            }
            _ => Err(RunError::BadToken),
        }
    }
}

/// The identity a finalization registry holds for `value`, if it has one.
/// Whether `value` is `undefined`, boxed or not.
///
/// `null` is deliberately not undefined here: §26.2.3.2 accepts only
/// `undefined` as "no token" and rejects `null` with a TypeError.
fn is_undefined(value: &Value) -> bool {
    match value {
        Value::Void => true,
        Value::Any(any) => any.tag() == zun_core::AnyTag::Void,
        _ => false,
    }
}

fn weak_identity(value: &Value) -> Option<zun_gc::WeakIdentity> {
    if let Value::Function(function) = crate::proto_methods::proto_concrete(value.clone()) {
        return Some(function.into());
    }
    weak_key(value).map(Into::into)
}
