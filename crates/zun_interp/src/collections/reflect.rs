//! Reflect reflection and collection/symbol membership native methods.
//!
//! Extracted verbatim from the `call_managed_collection_inner` dispatch;
//! each arm routes here by its unique native method name.

use super::*;

impl<'a> Interp<'a> {
    pub(super) fn col_reflect(&mut self, name: &str, args: &[Value]) -> Result<Value, RunError> {
        match name {
            "collectionHas" => {
                // `key in collection`: prototype members of Map / Set / the weak
                // collections plus the Object.prototype members they inherit.
                let object =
                    object(args.first().ok_or(RunError::BadToken)?).ok_or(RunError::BadToken)?;
                let name = match args.get(1).ok_or(RunError::BadToken)? {
                    Value::Str(name) => name.to_string(),
                    _ => return Ok(Value::Bool(false)),
                };
                let (is_map, is_set) = zun_gc::with_current_heap(|heap| {
                    (
                        heap.map_len(object).is_some(),
                        heap.set_len(object).is_some(),
                    )
                });
                let own: &[&str] = if is_map {
                    &[
                        "size", "get", "set", "has", "delete", "clear", "forEach", "keys",
                        "values", "entries",
                    ]
                } else if is_set {
                    &[
                        "size",
                        "add",
                        "has",
                        "delete",
                        "clear",
                        "forEach",
                        "keys",
                        "values",
                        "entries",
                        "union",
                        "intersection",
                        "difference",
                        "symmetricDifference",
                        "isSubsetOf",
                        "isSupersetOf",
                        "isDisjointFrom",
                    ]
                } else {
                    &["get", "set", "add", "has", "delete"]
                };
                let inherited = [
                    "constructor",
                    "toString",
                    "toLocaleString",
                    "valueOf",
                    "hasOwnProperty",
                    "isPrototypeOf",
                    "propertyIsEnumerable",
                    "__proto__",
                    "__defineGetter__",
                    "__defineSetter__",
                    "__lookupGetter__",
                    "__lookupSetter__",
                ];
                let hit = own.contains(&name.as_str())
                    || inherited.contains(&name.as_str())
                    || zun_gc::with_current_heap(|heap| heap.dynamic_has(object, &name));
                Ok(Value::Bool(hit))
            }
            "symbolHas" => {
                // `sym in obj`: an own or inherited symbol-keyed property.
                let symbol = match unbox_arg(args.get(1).ok_or(RunError::BadToken)?)? {
                    Value::Any(any) => any.as_symbol().ok_or(RunError::BadToken)?,
                    _ => return Err(RunError::BadToken),
                };
                let mut cursor = object(args.first().ok_or(RunError::BadToken)?);
                if cursor.is_none() {
                    return Err(RunError::Native(
                        "TypeError: Cannot use 'in' operator to search in a non-object".into(),
                    ));
                }
                // A proxy's `has` trap receives the symbol itself as the key,
                // so `sym in proxy` consults it rather than walking the proxy
                // object, which has no properties of its own.
                if let Some(proxy) = cursor {
                    if let Some(answer) = self.proxy_symbol_key_op(proxy, symbol, false)? {
                        return Ok(Value::Bool(answer));
                    }
                }
                let mut depth = 0;
                while let Some(current) = cursor {
                    let found = zun_gc::with_current_heap(|heap| {
                        heap.dynamic_get_symbol(current, symbol).is_some()
                            || heap.dynamic_get_symbol_function(current, symbol).is_some()
                            || heap.dynamic_symbol_getter(current, symbol).is_some()
                    || heap.dynamic_symbol_setter(current, symbol).is_some()
                    });
                    if found {
                        return Ok(Value::Bool(true));
                    }
                    cursor = self.symbol_has_step(current);
                    depth += 1;
                    if depth > 64 {
                        break;
                    }
                }
                Ok(Value::Bool(false))
            }
            "reflectHas" => {
                // A proxy answers through `[[HasProperty]]` (§10.5.7), which
                // is what `key in proxy` consults. The chain walk below reads
                // the proxy object itself, which owns nothing.
                if let Some(target) = args.first().and_then(object) {
                    if Self::is_proxy(target) {
                        let raw = args.get(1).unwrap_or(&Value::Void);
                        let key = match crate::property_ops::prop_key(raw) {
                            Some(key) => key,
                            None => {
                                let other = unbox_arg(raw)?;
                                crate::property_ops::PropKey::Str(self.dyn_to_string(&other)?)
                            }
                        };
                        return Ok(Value::Bool(self.proxy_has_property(target, &key)?));
                    }
                }
                // `stack` is an own property of an error, which its class
                // declares as an accessor: deleted, nothing inherits it.
                if let (Some(target), Some(Ok(Value::Str(key)))) =
                    (args.first().and_then(object), args.get(1).map(unbox_arg))
                {
                    if key.as_ref() == "stack"
                        && zun_gc::with_current_heap(|heap| heap.field_is_deleted(target, "stack"))
                        && self.is_error_instance(target)
                    {
                        return Ok(Value::Bool(false));
                    }
                }
                // A symbol key: walk the prototype chain for an own or
                // inherited symbol-keyed property, mirroring `symbolHas`.
                if let Some(crate::property_ops::PropKey::Sym(symbol)) =
                    args.get(1).and_then(crate::property_ops::prop_key)
                {
                    let mut cursor = object(args.first().ok_or(RunError::BadToken)?);
                    let mut depth = 0;
                    while let Some(current) = cursor {
                        let found = zun_gc::with_current_heap(|heap| {
                            heap.dynamic_get_symbol(current, symbol).is_some()
                                || heap.dynamic_get_symbol_function(current, symbol).is_some()
                                || heap.dynamic_symbol_getter(current, symbol).is_some()
                    || heap.dynamic_symbol_setter(current, symbol).is_some()
                        });
                        if found {
                            return Ok(Value::Bool(true));
                        }
                        cursor = self.symbol_has_step(current);
                        depth += 1;
                        if depth > 64 {
                            break;
                        }
                    }
                    return Ok(Value::Bool(false));
                }
                if let Some(token) = args.first().and_then(Self::class_token_of) {
                    if let Some(Value::Str(key)) = args.get(1) {
                        let bag = Self::class_expando_bag(token);
                        // Own: a script-stored property (data, method or accessor),
                        // a declared static, or a built-in constructor member.
                        // Inherited: what `Function.prototype` and
                        // `Object.prototype` supply to every constructor.
                        let found = zun_gc::with_current_heap(|heap| heap.dynamic_has_own(bag, key))
                            || self
                                .user_class_rid(token)
                                .is_some_and(|rid| self.class_has_own(rid, key))
                            || (self.user_class_rid(token).is_none()
                                && self.builtin_ctor_own_descriptor(token, key).is_some())
                            // A namespace is not callable, so `Function.prototype`
                            // is not in its chain and it inherits only what
                            // `Object.prototype` supplies.
                            || (matches!(key.as_ref(), "apply" | "bind" | "call")
                                && !self.descriptor_is_namespace(token))
                            || key.as_ref() == "constructor"
                            || crate::object_proto_mode(key).is_some();
                        return Ok(Value::Bool(found));
                    }
                }
                // A function value owns `name` and `length`, a `prototype` when it
                // is a constructor, its expando properties and (for the
                // coercion constructors) their constants; `Function.prototype`
                // and `Object.prototype` supply the rest.
                if let Some(Ok(Value::Function(handle))) = args.first().map(unbox_arg) {
                    if let Some(Ok(Value::Str(key))) = args.get(1).map(unbox_arg) {
                        let bag = crate::function_expando_bag(handle);
                        // §15.4.4: a concise method, accessor or static method
                        // is no constructor and has no `prototype`; a generator
                        // method does.
                        //
                        // "Is a generator" is the same two-part test
                        // `ensure_function_prototype` uses, and must stay that
                        // way: `is_generator_function` alone answers false for
                        // a class generator method, which made
                        // `'prototype' in C.prototype.g` false while
                        // `C.prototype.g.prototype` was correctly an object.
                        let generator = self.is_generator_function(handle)
                            || (handle.builtin_method().is_none()
                                && self.method_yields(handle.method_rid()));
                        let class_method = handle.builtin_method().is_none()
                            && !generator
                            && self.module.tables.type_defs.iter().any(|def| {
                                (def.method_start..def.method_end).contains(&handle.method_rid())
                            });
                        let constructor = self.coerce_ctor_name(handle).is_some()
                            || (handle.builtin_method().is_none()
                                && !handle.is_bound()
                                && handle.generator_method().is_none()
                                && !class_method
                                && !self
                                    .module
                                    .tables
                                    .method_defs
                                    .get((handle.method_rid() as usize).wrapping_sub(1))
                                    .is_some_and(|m| self.module.strings.get(m.name).starts_with('<')));
                        let hit = matches!(key.as_ref(), "name" | "length")
                            || (key.as_ref() == "prototype" && constructor)
                            || self.coerce_ctor_constant(handle, &key).is_some()
                            || self.coerce_ctor_static_kind(handle, &key).is_some()
                            || [
                                "apply", "bind", "call", "constructor", "toString", "toLocaleString",
                                "valueOf", "hasOwnProperty", "isPrototypeOf", "propertyIsEnumerable",
                                "__proto__",
                            ]
                            .contains(&key.as_ref())
                            || zun_gc::with_current_heap(|heap| heap.dynamic_has_own(bag, &key));
                        return Ok(Value::Bool(hit));
                    }
                }
                let object = object(args.first().ok_or(RunError::BadToken)?).ok_or_else(|| {
                    RunError::Native(
                        "TypeError: Cannot use 'in' operator to search in a non-object".into(),
                    )
                })?;
                if let Ok(key) = unbox_arg(args.get(1).ok_or(RunError::BadToken)?) {
                    if let Some(hit) = self.typed_view_has(object, &key) {
                        return Ok(Value::Bool(hit));
                    }
                }
                // A buffer or a `DataView` has its members from its built-in
                // prototype: accessors, then methods.
                if let Ok(Value::Str(key)) = unbox_arg(args.get(1).ok_or(RunError::BadToken)?) {
                    let accessors: &[&str] = zun_gc::with_current_heap(|heap| {
                        if heap.data_view_len(object).is_some() {
                            &["buffer", "byteLength", "byteOffset"][..]
                        } else if heap.buffer_len(object).is_some() {
                            &["byteLength", "maxByteLength", "resizable", "detached"][..]
                        } else {
                            &[]
                        }
                    });
                    if !accessors.is_empty()
                        && (accessors.contains(&&*key) || self.inherits_builtin_member(object, &key))
                    {
                        return Ok(Value::Bool(true));
                    }
                }
                // `ToPropertyKey`: a non-string, non-symbol key is coerced to its
                // string spelling, so `Reflect.has(o, undefined)` asks for
                // `"undefined"` rather than failing. `prop_key` already covers
                // the string and numeric forms; the other primitives spell
                // themselves.
                let key_arg = args.get(1).ok_or(RunError::BadToken)?;
                let owned = match crate::property_ops::prop_key(key_arg) {
                    Some(crate::property_ops::PropKey::Str(text)) => text,
                    _ => match unbox_arg(key_arg) {
                        Ok(Value::Void) => "undefined".to_string(),
                        Ok(Value::Null) => "null".to_string(),
                        Ok(Value::Bool(flag)) => flag.to_string(),
                        _ => return Err(RunError::BadToken),
                    },
                };
                let name = &owned;
                // An array answers for its elements (holes are absent) and `length`.
                if zun_gc::with_current_heap(|heap| heap.array_len(object).is_some()) {
                    let in_array = self.call_managed_collection("arrayHas", args)?;
                    // A method installed on the array lives in its function slot.
                    let own_named = zun_gc::with_current_heap(|heap| {
                        heap.dynamic_has(object, name)
                            || heap.dynamic_get_function(object, name).is_some()
                    });
                    if matches!(in_array, Value::Bool(true)) || !own_named {
                        // A native-backed subclass instance also answers for
                        // the members its class prototype chain supplies.
                        if matches!(in_array, Value::Bool(false))
                            && (Self::native_chain_has(object, name)
                                || self.inherits_builtin_member(object, name))
                        {
                            return Ok(Value::Bool(true));
                        }
                        return Ok(in_array);
                    }
                    return Ok(Value::Bool(true));
                }
                if Self::native_chain_has(object, name) {
                    return Ok(Value::Bool(true));
                }
                // A dynamic object answers for its whole prototype chain. A typed
                // instance carrying an expando table is not one: its declared
                // members answer below, after its own expandos.
                if zun_gc::with_current_heap(|heap| {
                    heap.is_dynamic_object(object) && !heap.is_instance_bag(object)
                }) {
                    let walked = self.call_managed_collection("chainHas", args)?;
                    if matches!(walked, Value::Bool(false))
                        && self.inherits_builtin_member(object, name)
                    {
                        return Ok(Value::Bool(true));
                    }
                    return Ok(walked);
                }
                let dynamic_hit =
                    zun_gc::with_current_heap(|heap| heap.dynamic_has_own(object, name));
                if dynamic_hit {
                    return Ok(Value::Bool(true));
                }
                // A typed class instance: own fields, then methods / accessors
                // inherited through its class chain, then `constructor`.
                let typed = zun_gc::with_current_heap(|heap| {
                    (!heap.is_dynamic_object(object) || heap.is_instance_bag(object))
                        && heap.array_len(object).is_none()
                        && object.has_typed_layout()
                });
                if typed {
                    let name = name.to_string();
                    if name == "constructor" {
                        return Ok(Value::Bool(true));
                    }
                    if self
                        .object_own_entries_impl(object, false)?
                        .iter()
                        .any(|(key, _)| key == &name)
                    {
                        return Ok(Value::Bool(true));
                    }
                    if self.error_hidden_own(object).iter().any(|(key, _)| key == &name) {
                        return Ok(Value::Bool(true));
                    }
                    // Every instance inherits the `Object.prototype` members.
                    let found = self.instance_method_rid(object, &name).is_some()
                        || self
                            .instance_method_rid(object, &format!("get_{name}"))
                            .is_some()
                        || crate::object_proto_mode(&name).is_some()
                        || self.inherits_builtin_member(object, &name);
                    return Ok(Value::Bool(found));
                }
                // A `Map`, `Set`, `Date` and the like keep no property
                // table: what they have, their prototype chain supplies
                // (§10.1.7 [[HasProperty]] walks it).
                if self.inherits_builtin_member(object, name) {
                    return Ok(Value::Bool(true));
                }
                let sized = zun_gc::with_current_heap(|heap| {
                    heap.map_len(object).is_some() || heap.set_len(object).is_some()
                });
                let built_in = zun_gc::with_current_heap(|heap| {
                    super::builtin_constructor_name(heap, object).is_some()
                });
                Ok(Value::Bool(
                    built_in
                        && !self.chain_ends_at_null(object)
                        && ((sized && name == "size")
                            || name == "constructor"
                            || crate::object_proto_mode(name).is_some()),
                ))
            }
            "reflectDelete" => {
                // A proxy answers through `[[Delete]]` (§10.5.10).
                if let Some(target) = args.first().and_then(object) {
                    if Self::is_proxy(target) {
                        let raw = args.get(1).unwrap_or(&Value::Void);
                        let key = match crate::property_ops::prop_key(raw) {
                            Some(key) => key,
                            None => {
                                let other = unbox_arg(raw)?;
                                crate::property_ops::PropKey::Str(self.dyn_to_string(&other)?)
                            }
                        };
                        return Ok(Value::Bool(self.proxy_delete(target, &key)?));
                    }
                }
                // A constant a constructor owns (`Number.EPSILON`) is
                // non-configurable, so deleting it reports `false`. `Number`
                // read as a value is the coercion helper, which stands for
                // the constructor.
                if let (Some(Ok(target)), Some(Ok(Value::Str(key)))) =
                    (args.first().map(unbox_arg), args.get(1).map(unbox_arg))
                {
                    if let Some(handle) = super::callback_handle(&target) {
                        if self.coerce_ctor_constant(handle, &key).is_some() {
                            return Ok(Value::Bool(false));
                        }
                    }
                }
                // A symbol key: a symbol-keyed data property is configurable,
                // so deletion always reports success; remove it from the
                // object's symbol store when present.
                if let Some(crate::property_ops::PropKey::Sym(symbol)) =
                    args.get(1).and_then(crate::property_ops::prop_key)
                {
                    if let Some(target) = object(args.first().ok_or(RunError::BadToken)?) {
                        Self::note_symbol_replaced(target);
                        zun_gc::with_current_heap_mut(|heap| {
                            heap.dynamic_delete_symbol(target, symbol)
                        });
                    }
                    return Ok(Value::Bool(true));
                }
                // The indices and `length` of a `String` wrapper are
                // non-configurable.
                if let (Some(target), Some(Ok(Value::Str(key)))) =
                    (args.first().and_then(object), args.get(1).map(unbox_arg))
                {
                    if self.string_wrapper_owns(target, &key) {
                        return Ok(Value::Bool(false));
                    }
                }
                if let Some(token) = args.first().and_then(Self::class_token_of) {
                    if let Some(Value::Str(key)) = args.get(1) {
                        // §15.7.14 makes a class's `prototype` non-configurable,
                        // so the delete is refused rather than reported done.
                        if key.as_ref() == "prototype" {
                            return Ok(Value::Bool(false));
                        }
                        let bag = Self::class_expando_bag(token);
                        if zun_gc::with_current_heap(|heap| heap.dynamic_has_own(bag, key)) {
                            return Ok(Value::Bool(zun_gc::with_current_heap_mut(|heap| {
                                heap.dynamic_delete(bag, key)
                            })));
                        }
                    }
                }
                if let Ok(Value::Any(descriptor)) = unbox_arg(args.first().ok_or(RunError::BadToken)?)
                {
                    if let Some(rid) = descriptor
                        .as_class_descriptor()
                        .and_then(|t| self.user_class_rid(t))
                    {
                        if let Ok(Value::Str(key)) = unbox_arg(args.get(1).ok_or(RunError::BadToken)?)
                        {
                            return Ok(Value::Bool(self.class_delete_own(rid, &key)));
                        }
                    }
                }
                // A boxed string (modelled as the primitive): its indices and
                // `length` are non-configurable, any other key is deletable.
                if let Ok(Value::Str(text)) = unbox_arg(args.first().ok_or(RunError::BadToken)?) {
                    if let Ok(Value::Str(key)) = unbox_arg(args.get(1).ok_or(RunError::BadToken)?) {
                        let index = key.parse::<usize>().ok().filter(|i| i.to_string() == *key);
                        let fixed = key.as_ref() == "length"
                            || index.is_some_and(|i| i < zun_core::wtf16::len16(&text));
                        return Ok(Value::Bool(!fixed));
                    }
                }
                // A function's own `name`/`length` are configurable, `prototype`
                // is not. This used to answer `key != "prototype"` and delete
                // nothing, so `hasOwnProperty(f, "name")` still said `true`
                // afterwards; the deletion is recorded as a tombstone now.
                if let Ok(Value::Function(handle)) =
                    unbox_arg(args.first().ok_or(RunError::BadToken)?)
                {
                    if let Ok(Value::Str(key)) = unbox_arg(args.get(1).ok_or(RunError::BadToken)?) {
                        return Ok(Value::Bool(Self::delete_function_property(handle, &key)));
                    }
                }
                let object =
                    object(args.first().ok_or(RunError::BadToken)?).ok_or(RunError::BadToken)?;
                let name: zun_core::ZStr = match args.get(1).ok_or(RunError::BadToken)? {
                    Value::Str(name) => name.clone(),
                    other => match crate::property_ops::prop_key(other) {
                        Some(crate::property_ops::PropKey::Str(text)) => text.as_str().into(),
                        _ => return Err(RunError::BadToken),
                    },
                };
                let name = &name;
                // A Proxy answers through `[[Delete]]` (§10.5.10), invariants
                // included.
                let object = object;
                if Self::is_proxy(object) {
                    let key = crate::property_ops::PropKey::Str(name.to_string());
                    return Ok(Value::Bool(self.proxy_delete(object, &key)?));
                }
                if name.as_ref() == "name" && self.error_delete_assigned_name(object) {
                    return Ok(Value::Bool(true));
                }
                // Typed array elements cannot be deleted.
                if let Some(deleted) = self.typed_view_delete(object, &Value::Str(name.clone())) {
                    return Ok(Value::Bool(deleted));
                }
                // Arrays: an in-range index becomes a hole (unless sealed/frozen),
                // `length` is non-configurable, anything else is a plain key.
                if let Some(len) = zun_gc::with_current_heap(|heap| heap.array_len(object)) {
                    if name.as_ref() == "length" {
                        return Ok(Value::Bool(false));
                    }
                    if let Ok(index) = name.parse::<usize>() {
                        if index >= len {
                            return Ok(Value::Bool(true));
                        }
                        return Ok(Value::Bool(zun_gc::with_current_heap_mut(|heap| {
                            if heap.array_integrity(object) < 2
                                && !heap.array_index_is_pinned(object, index)
                            {
                                heap.array_set(object, index, zun_core::Any::hole());
                                true
                            } else {
                                false
                            }
                        })));
                    }
                }
                // A sealed or frozen array refuses to delete an existing element.
                if let Ok(index) = name.parse::<usize>() {
                    let verdict = zun_gc::with_current_heap(|heap| {
                        heap.array_len(object)
                            .map(|len| index >= len || heap.array_integrity(object) < 2)
                    });
                    if verdict == Some(false) {
                        return Ok(Value::Bool(false));
                    }
                }
                if !self.member_can_delete(object, name) {
                    return Ok(Value::Bool(false));
                }
                if self.delete_declared_member(object, name)? {
                    return Ok(Value::Bool(true));
                }
                Ok(Value::Bool(zun_gc::with_current_heap_mut(|heap| {
                    // Deleting an absent key succeeds; a non-configurable one is refused.
                    if heap.dynamic_can_delete(object, name) {
                        heap.dynamic_delete(object, name);
                        true
                    } else {
                        false
                    }
                })))
            }
            "deleteStrict" => {
                if let (Some(target), Some(key)) = (args.first().and_then(object), args.get(1)) {
                    if self.typed_view_delete(target, key) == Some(false) {
                        return Err(self.view_error(
                            "TypeError",
                            "Cannot delete a typed array element",
                        ));
                    }
                }
                self.delete_strict(args)
            }
            "reflectSetReceiver" => self.reflect_set_receiver(args),
            "reflectGetReceiver" => self.reflect_get_receiver(args),
            "reflectRequireObject" => {
                // `Reflect.*` on a primitive target is a TypeError. A string is
                // one: `Object("s")` builds a `StringObject`, so a boxed string
                // arrives as an object and the primitive no longer has to be
                // let through to stand in for it.
                let first = unbox_arg(args.first().ok_or(RunError::BadToken)?)?;
                let primitive = match &first {
                    Value::Int(..) | Value::Float(..) | Value::Bool(_)
                    | Value::Null | Value::Void | Value::Str(_) => true,
                    Value::Any(any) => matches!(any.tag(), zun_core::AnyTag::Symbol),
                    // A BigInt is a primitive too, though it lives on the heap.
                    Value::Object(object) => {
                        zun_gc::with_current_heap(|heap| heap.bigint_value(*object).is_some())
                    }
                    _ => false,
                };
                if primitive {
                    let method = match args.get(1).map(unbox_arg) {
                        Some(Ok(Value::Str(method))) => method.to_string(),
                        _ => "method".to_owned(),
                    };
                    return Err(RunError::Native(format!(
                        "TypeError: Reflect.{method} called on non-object"
                    )));
                }
                Ok(args[0].clone())
            }
            "reflectSet" => {
                // `Reflect.set(target, key, value)` returns a boolean success,
                // respecting writability (existing own data property) and
                // extensibility (adding a new property). Non-object targets and
                // failed stores return `false` rather than throwing.
                // A boxed string (modelled as the primitive) accepts new keys but its
                // indices and `length` are read-only.
                if let Ok(Value::Str(text)) = unbox_arg(args.first().ok_or(RunError::BadToken)?) {
                    if let Ok(Value::Str(key)) = unbox_arg(args.get(1).ok_or(RunError::BadToken)?) {
                        let index = key.parse::<usize>().ok().filter(|i| i.to_string() == *key);
                        let fixed = key.as_ref() == "length"
                            || index.is_some_and(|i| i < zun_core::wtf16::len16(&text));
                        return Ok(Value::Bool(!fixed));
                    }
                }
                self.reflect_set(args)
            }
            "reflectConstructNew" => {
                if let Some(result) = self.reflect_construct_with_proxy(args)? {
                    return Ok(result);
                }
                if let Some(Value::Function(handle)) =
                    args.first().and_then(|arg| unbox_arg(arg).ok())
                {
                    let array = object(args.get(1).ok_or(RunError::BadToken)?)
                        .ok_or(RunError::BadToken)?;
                    let values = self.read_array_values(array)?;
                    if let Some(ctor) = self.coerce_ctor_name(handle) {
                        return self.construct_coerce_wrapper(handle, ctor, values);
                    }
                    let proto_source = match args.get(2).map(unbox_arg) {
                        Some(Ok(Value::Function(target))) => target,
                        _ => handle,
                    };
                    if !self.function_is_constructor(proto_source) || !self.function_is_constructor(handle) {
                        return Err(RunError::Native("TypeError: value is not a constructor".into()));
                    }
                    // A *class* NewTarget cannot be a `proto_source` -- it is
                    // not a function value -- so it is carried separately and
                    // the body reads it through `new.target`.
                    let class_new_target = args
                        .get(2)
                        .filter(|value| Self::class_token_of(value).is_some())
                        .cloned();
                    return self.construct_ordinary_function(
                        handle,
                        proto_source,
                        values,
                        class_new_target,
                    );
                }
                let token = args
                    .first()
                    .and_then(Self::class_token_of)
                    .ok_or_else(|| RunError::Native("TypeError: value is not a constructor".into()))?;
                // The newTarget must itself be a constructor. The class path
                // never checked it, so `Reflect.construct(Base, [], () => 1)`
                // built an instance instead of refusing.
                if let Some(new_target) = args.get(2) {
                    let nullish = matches!(
                        unbox_arg(new_target),
                        Ok(Value::Void) | Ok(Value::Null)
                    );
                    // A constructor owns a `prototype` -- an arrow, a method
                    // shorthand and an async function do not -- or is bound
                    // (`F.bind(null)` keeps F's construct behaviour).
                    let constructor = Self::class_token_of(new_target).is_some()
                        || matches!(unbox_arg(new_target), Ok(Value::Function(handle))
                            if handle.is_bound() || self.function_owns_prototype(handle));
                    if !nullish && !constructor {
                        return Err(RunError::Native(
                            "TypeError: Reflect.construct: Argument 3 is not a constructor".into(),
                        ));
                    }
                }
                let array =
                    object(args.get(1).ok_or(RunError::BadToken)?).ok_or(RunError::BadToken)?;
                let values = self.read_array_values(array)?;
                // `Reflect.construct(Map|Set, args, UserSubclass)`: build a real
                // instance of the subclass (it owns the native storage and the
                // subclass methods) instead of a raw collection with a swapped
                // prototype.
                //
                // This is not what the spec says, and the difference is
                // measured: §28.1.2 runs *Map*'s [[Construct]], which does
                // OrdinaryCreateFromConstructor(newTarget, "%Map.prototype%")
                // and takes only `newTarget.prototype` from the subclass, so
                // the subclass's field initializers never run and
                // `"tag" in rc` is false. Zun answers true.
                //
                // Removing this shortcut was tried: the prototype-swap path
                // leaves a raw native Map, and the prelude models a Map
                // subclass with a private `#inner` field, so `rc.first()`
                // (which calls `this.keys()`) then throws "Cannot read private
                // member #inner from an object whose class did not declare
                // it". That took the fixture from 2 differing lines to dying
                // at line 35.
                //
                // The honest fix is to allocate with the subclass's shape --
                // so `#inner` exists -- while skipping its field initializers
                // and constructor body, which is a third construction mode
                // this code does not have. `unset_fields.rs` in sema suggests
                // the "declared but unset" state needed for `in` to answer
                // false already exists to build on.
                if self.user_class_rid(token).is_none() {
                    if let Some(sub) = args
                        .get(2)
                        .and_then(Self::class_token_of)
                        .and_then(|t| self.user_class_rid(t))
                    {
                        // A native-backed base (`Array`, a buffer) is the
                        // opposite case: the native value *is* the instance, so
                        // it falls through to the prototype swap below.
                        if let Some(wanted) = Self::builtin_ctor_global_name(token)
                            .filter(|name| !zun_natives::NATIVE_CARRIER_BASES.contains(name))
                        {
                            let base_name = format!("__Builtin{wanted}");
                            if self.class_chain_has_name(sub, &base_name) {
                                let built = self.construct_class_from_descriptor(
                                    zun_natives::USER_CLASS_FLAG | sub,
                                    values,
                                )?;
                                // §28.1.2 runs *Map*'s [[Construct]], which
                                // takes only the newTarget's prototype from the
                                // subclass: the subclass's own fields are never
                                // installed, so `"tag" in rc` is false while
                                // `rc.first()` still works off `MyMap.prototype`.
                                //
                                // The subclass is still constructed, because a
                                // raw native Map lacks the private `#inner` the
                                // prelude gives a Map subclass, and its methods
                                // then throw (measured: that route took this
                                // fixture from 2 differing lines to dying at
                                // line 35). Its own declared fields are marked
                                // deleted afterwards instead.
                                //
                                // Residual divergence: a field *initializer*
                                // with a side effect still runs, where the spec
                                // never evaluates it.
                                if let Value::Object(object) = built {
                                    let range =
                                        self.type_field_range(zun_metadata::Token::new(
                                            zun_metadata::TableKind::TypeDef,
                                            sub,
                                        ));
                                    if let Ok((start, count)) = range {
                                        let names: Vec<String> = (0..count as u32)
                                            .filter_map(|at| {
                                                let def = self
                                                    .module
                                                    .tables
                                                    .field_defs
                                                    .get((start + at) as usize)?;
                                                (!def.is_static).then(|| {
                                                    self.module.strings.get(def.name).to_string()
                                                })
                                            })
                                            .collect();
                                        zun_gc::with_current_heap_mut(|heap| {
                                            for name in &names {
                                                heap.delete_field(object, name);
                                            }
                                        });
                                    }
                                }
                                return Ok(built);
                            }
                        }
                    }
                }
                let built = if self.user_class_rid(token).is_some() || self.error_family_rid(token).is_some() {
                    // The third argument has to reach the body: the prototype
                    // swap below happens after the constructor has run, so
                    // `new.target` inside it would otherwise be the target.
                    match args.get(2).cloned() {
                        Some(new_target)
                            if !matches!(
                                unbox_arg(&new_target),
                                Ok(Value::Void) | Ok(Value::Null)
                            ) =>
                        {
                            self.construct_class_with_new_target(token, values, new_target)?
                        }
                        _ => self.construct_class_from_descriptor(token, values)?,
                    }
                } else {
                    match self.construct_builtin_descriptor(token, array, values) {
                        Some(built) => built?,
                        None => {
                            return Err(RunError::Native(
                                "TypeError: value is not a constructor".into(),
                            ))
                        }
                    }
                };
                // The result inherits `newTarget.prototype` when that is an object.
                let new_target = args.get(2).cloned().unwrap_or(Value::Void);
                let proto: Option<zun_gc::Obj> = match Self::class_token_of(&new_target) {
                    Some(t) => match self.user_class_rid(t) {
                        Some(rid) => Some(self.class_prototype_object(rid)),
                        None => self
                            .error_family_rid(t)
                            .map(|rid| self.class_prototype_object(rid)),
                    },
                    None => match unbox_arg(&new_target) {
                        Ok(Value::Function(handle)) => {
                            self.ensure_function_prototype(handle);
                            Self::function_prototype_property(handle)
                        }
                        _ => None,
                    },
                };
                // A newTarget whose `prototype` is not an object gives the
                // result `Object.prototype`, not the target's own prototype.
                // ... but only for an ordinary constructor. A builtin falls back
                // to its *own* intrinsic prototype instead, which is what
                // leaving the link alone already does.
                let ordinary = self.user_class_rid(token).is_some();
                let proto = match (&proto, &new_target) {
                    (None, target)
                        if ordinary
                            && !matches!(
                                unbox_arg(target),
                                Ok(Value::Void) | Ok(Value::Null)
                            ) =>
                    {
                        Some(Self::object_prototype_singleton())
                    }
                    _ => proto,
                };
                if let (Some(proto), Some(result)) = (proto, object(&built)) {
                    zun_gc::with_current_heap_mut(|heap| {
                        heap.ensure_instance_bag(result);
                        heap.dynamic_set_prototype(
                            result,
                            Some(zun_core::Any::object(proto.addr() as usize)),
                        )
                    });
                }
                Ok(built)
            }
            "reflectConstruct" => {
                // A proxy answers through `[[Construct]]` (§10.5.13); the
                // class-token path below cannot see one, so
                // `Reflect.construct(proxy, args)` reported "value is not a
                // constructor".
                if let Some(proxy) = args.first().and_then(object) {
                    if Self::is_proxy(proxy) {
                        return self.col_proxy("proxyConstruct", args);
                    }
                }
                if let Ok(Value::Function(handle)) =
                    unbox_arg(args.first().ok_or(RunError::BadToken)?)
                {
                    let array = object(args.get(1).ok_or(RunError::BadToken)?)
                        .ok_or(RunError::BadToken)?;
                    let values = self.read_array_values(array)?;
                    if let Some(ctor) = self.coerce_ctor_name(handle) {
                        return self.construct_coerce_wrapper(handle, ctor, values);
                    }
                    // A constructor owns a `prototype` or is bound: a platform
                    // function value such as `parseInt` has neither, and used
                    // to construct an object.
                    if !self.function_is_constructor(handle)
                        || !(handle.is_bound() || self.function_owns_prototype(handle))
                    {
                        return Err(RunError::Native("TypeError: value is not a constructor".into()));
                    }
                    return self.construct_ordinary_function(handle, handle, values, None);
                }
                let token = match args.first().and_then(Self::class_token_of) {
                    Some(token) => token,
                    None => {
                        return match self
                            .new_error_object("TypeError", "value is not a constructor")
                        {
                            Some(object) => Err(RunError::Thrown(Value::Object(object))),
                            None => Err(RunError::BadToken),
                        };
                    }
                };
                let array =
                    object(args.get(1).ok_or(RunError::BadToken)?).ok_or(RunError::BadToken)?;
                let values = self.read_array_values(array)?;
                if token & zun_natives::USER_CLASS_FLAG == 0
                    && self.error_family_rid(token).is_none()
                {
                    if let Some(built) = self.construct_builtin_descriptor(token, array, values.clone())
                    {
                        return built;
                    }
                }
                self.construct_class_from_descriptor(token, values)
            }
            _ => Err(RunError::BadToken),
        }
    }
}

impl<'a> Interp<'a> {
    /// The object stored in a function's `prototype` property, if any. A
    /// missing or primitive value yields `None`.
    /// `Reflect.construct(target, args, newTarget)` (§28.1.2) where the target
    /// or the `newTarget` is a proxy. `Ok(None)` when neither is.
    fn reflect_construct_with_proxy(&mut self, args: &[Value]) -> Result<Option<Value>, RunError> {
        let proxy_in = |value: Option<&Value>| {
            value.and_then(object).filter(|found| {
                zun_gc::with_current_heap(|heap| {
                    heap.proxy_target(*found).is_some() || heap.proxy_is_revoked(*found)
                })
            })
        };
        let target_proxy = proxy_in(args.first());
        let new_target_proxy = proxy_in(args.get(2));
        if target_proxy.is_none() && new_target_proxy.is_none() {
            return Ok(None);
        }
        use crate::property_ops::PropKey;
        // Steps 1 and 3: both have to be constructors before anything runs.
        if let Some(proxy) = new_target_proxy {
            if !zun_gc::with_current_heap(|heap| heap.proxy_is_constructor(proxy)) {
                return Err(self.proto_type_error("value is not a constructor"));
            }
        }
        let new_target = args.get(2).ok_or(RunError::BadToken)?;
        let new_target = unbox_arg(new_target).unwrap_or_else(|_| new_target.clone());
        if target_proxy.is_some() {
            if let Value::Function(handle) = &new_target {
                if !self.function_is_constructor(*handle) {
                    return Err(self.proto_type_error("value is not a constructor"));
                }
            }
            return self
                .col_proxy("proxyConstruct", &[args[0].clone(), args[1].clone(), new_target])
                .map(Some);
        }
        // An ordinary target with a proxy `newTarget`: the instance takes
        // `newTarget.prototype`, read through the `get` trap.
        let Some(proxy) = new_target_proxy else {
            return Ok(None);
        };
        zun_gc::root!(proxy = proxy);
        let array = object(args.get(1).ok_or(RunError::BadToken)?).ok_or(RunError::BadToken)?;
        let values = self.read_array_values(array)?;
        let target = unbox_arg(&args[0]).unwrap_or_else(|_| args[0].clone());
        if let Value::Function(handle) = target {
            if !self.function_is_constructor(handle) {
                return Err(self.proto_type_error("value is not a constructor"));
            }
            let key = PropKey::Str("prototype".to_owned());
            let found = self.proxy_get(proxy.get(), &key, Value::Object(proxy.get()))?;
            let prototype = object(&found);
            zun_gc::root!(prototype = prototype);
            return self
                .construct_ordinary_function_with(
                    handle,
                    handle,
                    values,
                    Some(Value::Object(proxy.get())),
                    Some(prototype.get()),
                )
                .map(Some);
        }
        let token = Self::class_token_of(&target)
            .ok_or_else(|| RunError::Native("TypeError: value is not a constructor".into()))?;
        let built =
            self.construct_class_with_new_target(token, values, Value::Object(proxy.get()))?;
        let built = crate::collections::proxy::trap::RootedValue::new(built);
        let key = PropKey::Str("prototype".to_owned());
        let found = self.proxy_get(proxy.get(), &key, Value::Object(proxy.get()))?;
        if let (Some(prototype), Some(result)) = (object(&found), object(&built.get())) {
            zun_gc::with_current_heap_mut(|heap| {
                heap.ensure_instance_bag(result);
                heap.dynamic_set_prototype(
                    result,
                    Some(zun_core::Any::object(prototype.addr() as usize)),
                )
            });
        }
        Ok(Some(built.get()))
    }

    pub(super) fn function_prototype_property(handle: zun_core::FunctionHandle) -> Option<zun_gc::Obj> {
        let bag = crate::function_expando_bag(handle);
        zun_gc::with_current_heap(|heap| heap.dynamic_get(bag, "prototype"))
            .and_then(|a| a.as_object())
            .map(|address| unsafe { zun_gc::Obj::from_addr(address as *mut u64) })
    }

    /// `[[Construct]]` for an ordinary (non-class) function: allocate a fresh
    /// object inheriting `proto_source.prototype` (falling back to
    /// `Object.prototype`), call `handle` with it as `this`, and return the
    /// call's result when it is an object, else the fresh object.
    /// Whether `handle` can be the target of `new`. A class member (method,
    /// accessor, static method) and a generator are not constructors; a plain
    /// function, which owns no class membership, is.
    pub(crate) fn function_is_constructor(&self, handle: zun_core::FunctionHandle) -> bool {
        if handle.builtin_method().is_some() || handle.generator_method().is_some() {
            return false;
        }
        if handle.is_bound() {
            return true;
        }
        // A generator function is not a constructor. There is no metadata flag
        // for one, so this asks whether the body yields -- needed once a
        // `Ty::Function` callee began reaching this path, since `new (g as
        // any)()` otherwise built an object where node throws.
        if self.method_yields(handle.method_rid())
            || self.is_async_function(handle)
            || self.is_generator_function(handle)
        {
            return false;
        }
        let rid = handle.method_rid();
        let owned_by_class = self
            .module
            .tables
            .type_defs
            .iter()
            .any(|def| rid >= def.method_start && rid < def.method_end);
        // A built-in function global (`eval`) is callable but not a constructor.
        if self.native_global_function_name(handle).is_some() {
            return false;
        }
        if owned_by_class {
            return false;
        }
        let Some(method) = self
            .module
            .tables
            .method_defs
            .get((rid as usize).wrapping_sub(1))
        else {
            return true;
        };
        let Ok(body) = read_body(&self.module.code, method.body_offset) else {
            return true;
        };
        let mut offset = 0;
        while offset < body.code.len() {
            let Ok((instruction, size)) = decode_one(&body.code[offset..]) else {
                break;
            };
            if instruction.opcode == Opcode::Yield {
                return false;
            }
            offset += size;
        }
        true
    }

    /// Leave `target` for the function about to be entered. It is kept where
    /// the collector relocates it, and addressed by call depth: a function that
    /// does not read `new.target` must not leave it for one it calls.
    fn set_new_target(&mut self, target: zun_core::FunctionHandle) {
        self.set_new_target_value(Value::Function(target));
    }

    /// Like [`Self::set_new_target`] for a NewTarget that is not a function
    /// value -- a class named by `Reflect.construct(ordinary, args, Klass)`.
    /// A class rides the data lane of the same key; a function the function
    /// lane, since a function does not box into `Any`.
    fn set_new_target_value(&mut self, target: Value) {
        self.constructing_at = Some(self.call_stack.len());
        zun_gc::with_current_heap_mut(|heap| {
            let statics = heap.statics_object();
            heap.dynamic_delete(statics, "__newTarget");
            match target {
                Value::Function(handle) => {
                    heap.dynamic_set_function(statics, "__newTarget", handle);
                }
                other => {
                    if let Some(any) = other.box_any(heap) {
                        heap.dynamic_set(statics, "__newTarget".to_owned(), any);
                    }
                }
            }
        });
    }

    /// `new.target` of the function just entered.
    pub(crate) fn take_new_target(&mut self) -> Value {
        let depth = self.call_stack.len();
        if self.constructing_at.take().map(|at| at + 1) != Some(depth) {
            return Value::Void;
        }
        zun_gc::with_current_heap_mut(|heap| {
            let statics = heap.statics_object();
            heap.dynamic_get_function(statics, "__newTarget")
                .map(Value::Function)
                .or_else(|| heap.dynamic_get(statics, "__newTarget").map(Value::Any))
        })
        .unwrap_or(Value::Void)
    }

    pub(super) fn construct_ordinary_function(
        &mut self,
        handle: zun_core::FunctionHandle,
        proto_source: zun_core::FunctionHandle,
        values: Vec<Value>,
        new_target: Option<Value>,
    ) -> Result<Value, RunError> {
        self.construct_ordinary_function_with(handle, proto_source, values, new_target, None)
    }

    /// [`Self::construct_ordinary_function`] for a caller that has already read
    /// `newTarget.prototype`: `Some(None)` when that was not an object.
    pub(super) fn construct_ordinary_function_with(
        &mut self,
        handle: zun_core::FunctionHandle,
        proto_source: zun_core::FunctionHandle,
        values: Vec<Value>,
        new_target: Option<Value>,
        prototype: Option<Option<zun_gc::Obj>>,
    ) -> Result<Value, RunError> {
        // A bound class constructs the class (§10.4.1.2). `proto_source` differs
        // from `handle` only for a `Reflect.construct` naming a `new.target`.
        // §10.1.14: a class named as NewTarget supplies the prototype itself.
        let class_proto = new_target
            .as_ref()
            .and_then(Self::class_token_of)
            .and_then(|t| self.user_class_rid(t).or_else(|| self.error_family_rid(t)))
            .map(|rid| self.class_prototype_object(rid));
        // Materialising a function's prototype below allocates and can move it.
        zun_gc::root!(class_proto = class_proto);
        if let Some((token, mut bound)) = Self::bound_class(handle) {
            bound.extend(values);
            let new_target = match new_target {
                Some(class) => class,
                None if proto_source != handle => Value::Function(proto_source),
                None => return self.construct_class_from_descriptor(token, bound),
            };
            // §10.4.1.2 / §28.1.2: the instance inherits
            // `NewTarget.prototype`, not the bound class's own.
            let inherited = match prototype.flatten().or(class_proto.get()) {
                Some(proto) => Some(proto),
                None if proto_source != handle => {
                    self.ensure_function_prototype(proto_source);
                    Self::function_prototype_property(proto_source)
                }
                None => None,
            };
            // Constructing allocates and can move the prototype.
            zun_gc::root!(inherited = inherited);
            let built = self.construct_class_with_new_target(token, bound, new_target)?;
            if let (Some(proto), Some(result)) = (inherited.get(), object(&built)) {
                zun_gc::with_current_heap_mut(|heap| {
                    heap.ensure_instance_bag(result);
                    heap.dynamic_set_prototype(
                        result,
                        Some(zun_core::Any::object(proto.addr() as usize)),
                    )
                });
            }
            return Ok(built);
        }
        // An arrow function and an object-literal method shorthand are not
        // constructible: both own no `prototype`, and `new` on either is a
        // TypeError in JS. Upstream's `018e5d3d` taught
        // `ensure_function_prototype` to withhold the `prototype` from them;
        // this is the other half, and it is the long-open "constructibility
        // flag" item -- without it `new ({ m() {} }).m()` ran the method body
        // and answered an object.
        if self.is_arrow_closure(handle) || self.is_method_closure(handle) {
            return Err(self.proto_type_error("value is not a constructor"));
        }
        // The `prototype` is created lazily; a later read must see the object
        // this instance inherits, so materialise it before inheriting.
        self.ensure_function_prototype(proto_source);
        let explicit = prototype.is_some() || class_proto.get().is_some();
        zun_gc::root!(given = prototype.flatten().or(class_proto.get()));
        let fresh = zun_gc::with_current_heap_mut(|heap| heap.alloc_dynamic());
        // The call below re-enters managed code, which can collect and move it.
        zun_gc::root!(fresh = fresh);
        let root = Self::object_prototype_singleton();
        let inherited = if explicit {
            given.get()
        } else {
            Self::function_prototype_property(proto_source)
        };
        if let Some(proto) = inherited {
            if proto.addr() != root.addr() {
                zun_gc::with_current_heap_mut(|heap| {
                    heap.dynamic_set_prototype(
                        fresh.get(),
                        Some(zun_core::Any::object(proto.addr() as usize)),
                    )
                });
            }
        }
        let call_args = self.with_this_arg(handle, fresh.get(), values);
        match new_target {
            // `Reflect.construct(ordinary, args, Klass)`: a class is not a
            // `Value::Function`, so the caller could not pass it as
            // `proto_source` and the body read the target itself.
            Some(value) => self.set_new_target_value(value),
            None => self.set_new_target(proto_source),
        }
        let result = self.invoke_function_value(handle, call_args);
        self.constructing_at = None;
        let result = result?;
        // `[[Construct]]`: "if Type(result) is Object, return result" -- and a
        // *function* is an Object, so `function Maker() { return Point }` with
        // `new Maker()` answers `Point`, not the fresh instance. Only
        // `Value::Object` was honoured here, so a returned function or class
        // value was silently discarded and `new (new Maker())(5, 6)` then
        // failed with "value is not a constructor". A returned primitive,
        // `null` or `undefined` is ignored, which already worked.
        if matches!(result, Value::Function(_)) {
            return Ok(result);
        }
        if let Value::Any(any) = &result {
            if any.as_class_descriptor().is_some() {
                return Ok(result);
            }
        }
        let built = object(&result).unwrap_or_else(|| fresh.get());
        let boxed = zun_gc::with_current_heap_mut(|heap| Value::Object(built).box_any(heap))
            .unwrap_or_else(zun_core::Any::null);
        Ok(Value::Any(boxed))
    }
}

impl<'a> Interp<'a> {
    /// `value instanceof fn` for an ordinary function: whether `fn.prototype`
    /// appears on the dynamic prototype chain of `value`.
    pub(crate) fn function_instanceof(
        &mut self,
        value: &Value,
        handle: zun_core::FunctionHandle,
    ) -> Result<bool, RunError> {
        self.ensure_function_prototype(handle);
        // OrdinaryHasInstance refuses a callable whose `prototype` is not an
        // object -- an arrow function, a method, a generator`s shorthand -- and
        // does not simply answer false.
        let Some(target) = Self::function_prototype_property(handle) else {
            return Err(RunError::Native(
                "TypeError: Function has non-object prototype 'undefined' in instanceof check"
                    .into(),
            ));
        };
        let Some(current) = unbox_arg(value).ok().as_ref().and_then(object) else {
            return Ok(false);
        };
        self.proto_chain_contains(current, target)
    }
}

impl<'a> Interp<'a> {
    /// `[[Construct]]` of the `String` / `Number` / `Boolean` constructors
    /// reached as the coercion function value `handle`: coerce the first
    /// argument through that function (the specified ToString / ToNumber /
    /// ToBoolean, with the specified no-argument default) and box it in the
    /// prelude wrapper class `new String(x)` builds, so the result carries
    /// `valueOf` and `toString` exactly like the lowered `new` form.
    pub(super) fn construct_coerce_wrapper(
        &mut self,
        handle: zun_core::FunctionHandle,
        ctor: &str,
        values: Vec<Value>,
    ) -> Result<Value, RunError> {
        let token = self
            .wrapper_class_token(ctor)
            .ok_or_else(|| RunError::Native("TypeError: value is not a constructor".into()))?;
        let primitive = match values.into_iter().next() {
            Some(first) => {
                let boxed = zun_gc::with_current_heap_mut(|heap| first.box_any(heap))
                    .unwrap_or_else(zun_core::Any::null);
                self.invoke_function_value(handle, vec![Value::Any(boxed)])?
            }
            None => match ctor {
                "Number" => Value::Float(0.0, zun_il::NumKind::F64),
                "Boolean" => Value::Bool(false),
                _ => Value::Str("".into()),
            },
        };
        let primitive = match unbox_arg(&primitive) {
            Ok(value) => value,
            Err(_) => primitive,
        };
        self.instantiate_with_fields(token, vec![primitive])
    }
}

impl<'a> Interp<'a> {
    /// The next link of `current`'s prototype chain for a symbol-keyed lookup: the
    /// class prototype object of a typed instance (where instance symbol methods
    /// and accessors live), else the dynamic prototype link.
    /// The verdict OrdinarySetWithOwnDescriptor (§10.1.9.2 step 2) reaches for
    /// a symbol key the receiver does not own: `Some(false)` when an inherited
    /// non-writable data property or a setterless accessor refuses the write,
    /// `Some(true)` when an inherited setter accepted it, `None` when nothing
    /// up the chain holds the key and the receiver may create it.
    ///
    /// The chain is walked with `Object.getPrototypeOf`, not the stored dynamic
    /// link: a native `Map` reaches `Map.prototype` only through its brand, and
    /// that is where `Map.prototype[@@toStringTag]` lives.
    pub(crate) fn inherited_symbol_set_refusal(
        &mut self,
        receiver: zun_gc::Obj,
        symbol: zun_core::SymbolId,
    ) -> Result<Option<bool>, RunError> {
        let mut current = receiver;
        for _ in 0..256 {
            let Some(parent) = self.prototype_step(current) else {
                return Ok(None);
            };
            if zun_gc::with_current_heap(|heap| heap.dynamic_has_symbol_key(parent, symbol)) {
                let (getter, setter, writable) = zun_gc::with_current_heap(|heap| {
                    (
                        heap.dynamic_symbol_getter(parent, symbol),
                        heap.dynamic_symbol_setter(parent, symbol),
                        heap.dynamic_is_symbol_writable(parent, symbol),
                    )
                });
                if getter.is_some() || setter.is_some() {
                    let Some(setter) = setter else {
                        return Ok(Some(false));
                    };
                    let args = self.with_this_arg(setter, receiver, vec![Value::Void]);
                    self.invoke_function_value(setter, args)?;
                    return Ok(Some(true));
                }
                // An inherited data property only blocks the write when it is
                // read-only; otherwise the receiver gets its own copy.
                return Ok(if writable { None } else { Some(false) });
            }
            current = parent;
        }
        Ok(None)
    }

    /// One `Object.getPrototypeOf` step, as the brand-aware reader sees it.
    fn prototype_step(&mut self, current: zun_gc::Obj) -> Option<zun_gc::Obj> {
        if let Some(next) = self.symbol_chain_next(current) {
            return Some(next);
        }
        let boxed = Value::Object(current);
        let found = self
            .call_managed_collection("objectGetPrototypeOf", &[boxed])
            .ok()?;
        let address = match &found {
            Value::Object(obj) => Some(obj.addr() as usize),
            Value::Any(any) => any.as_object(),
            _ => None,
        }?;
        let next = unsafe { zun_gc::Obj::from_addr(address as *mut u64) };
        (next != current).then_some(next)
    }

    /// The next object `sym in obj` looks at. A built-in's prototype (an
    /// array's `Array.prototype`) is derived from the brand rather than stored,
    /// so the walk takes the `getPrototypeOf` step. A proxy further up the
    /// chain is not asked for its prototype: that would run a trap `[[HasProperty]]`
    /// never runs.
    fn symbol_has_step(&mut self, current: zun_gc::Obj) -> Option<zun_gc::Obj> {
        if Self::is_proxy(current) {
            return self.symbol_chain_next(current);
        }
        self.prototype_step(current)
    }

    pub(super) fn symbol_chain_next(&self, current: zun_gc::Obj) -> Option<zun_gc::Obj> {
        self.instance_class_prototype(current).or_else(|| {
            zun_gc::with_current_heap(|heap| heap.dynamic_prototype(current))
                .and_then(|proto| proto.as_object())
                .map(|address| unsafe { zun_gc::Obj::from_addr(address as *mut u64) })
        })
    }
}

impl Interp<'_> {
    /// Whether `object` inherits a member named `name` from the prototype of
    /// the built-in it belongs to.
    ///
    /// `"push" in []`, `"charAt" in Object("ab")` and `"get" in new Map()` are
    /// all true, and nothing in the heap records those members: they are served
    /// from the metadata tables, so a chain walk over stored properties cannot
    /// find them.
    pub(crate) fn inherits_builtin_member(&mut self, object: zun_gc::Obj, name: &str) -> bool {
        if self.chain_ends_at_null(object) {
            return false;
        }
        // `Object.prototype` owns the `__proto__` accessor, which every object
        // with a chain inherits. It is an accessor, so the method table that
        // answers `toString` and friends does not list it.
        if name == "__proto__" {
            return true;
        }
        let class = self
            .wrapper_instance_kind(object)
            .map(str::to_owned)
            .or_else(|| {
                zun_gc::with_current_heap(|heap| {
                    super::builtin_constructor_name(heap, object).map(str::to_owned)
                })
            });
        let Some(class) = class else { return false };
        // A typed array shares one prototype table under this name.
        let class = if zun_gc::with_current_heap(|heap| heap.typed_array_element(object).is_some()) {
            "TypedArray".to_owned()
        } else {
            class
        };
        if crate::intrinsic_meta::prototype_methods_of(&class)
            .iter()
            .any(|(_, method)| *method == name)
        {
            return true;
        }
        // `DataView`, `Map` and `Set` keep their methods in tables of their own.
        if class == "DataView" {
            return crate::property_ops::DATA_VIEW_METHODS.iter().any(|entry| entry.0 == name);
        }
        crate::property_ops::COLLECTION_METHODS
            .iter()
            .any(|(owner, method, ..)| *owner == class && *method == name)
    }
}
