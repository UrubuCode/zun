//! Class construction, decorator, and instanceof native methods.
//!
//! Extracted verbatim from the `call_managed_collection_inner` dispatch;
//! each arm routes here by its unique native method name.

use super::proxy::consumers::ProxyOperandProto;
use super::*;

impl<'a> Interp<'a> {
    pub(super) fn col_class_decorator(
        &mut self,
        name: &str,
        args: &[Value],
    ) -> Result<Value, RunError> {
        match name {
            "dynamicConstruct" => {
                // `new ns.C(...args)`: construct a class export of a dynamically
                // imported namespace. `(namespace, className, argsArray, member)`.
                let namespace = args.first().ok_or(RunError::BadToken)?.clone();
                let name = match args.get(1).ok_or(RunError::BadToken)? {
                    Value::Str(name) => name.clone(),
                    _ => return Err(RunError::BadToken),
                };
                // The base is only known to be dynamic at compile time. Unless it
                // really is a namespace exporting `name`, this is an ordinary
                // `new obj.member(...)`: construct through the member value the
                // call site already read, exactly as `new (obj.member)(...)`.
                let exports_class = object(&namespace).is_some_and(|base| {
                    zun_gc::with_current_heap(|heap| {
                        heap.dynamic_get_module_class(base, &name).is_some()
                    })
                });
                if !exports_class {
                    let member = args.get(3).ok_or(RunError::BadToken)?.clone();
                    let list = args.get(2).ok_or(RunError::BadToken)?.clone();
                    return self.call_managed_collection("proxyConstruct", &[member, list]);
                }
                let namespace = match object(&namespace) {
                    Some(base) => Value::Object(base),
                    None => namespace,
                };
                let array =
                    object(args.get(2).ok_or(RunError::BadToken)?).ok_or(RunError::BadToken)?;
                let values = self.read_array_values(array)?;
                let loader = self.loader.ok_or(RunError::BadToken)?;
                let result = crate::namespace::construct_namespace_class(
                    loader,
                    &namespace,
                    &name,
                    values,
                    &mut *self.output,
                )?;
                // The snapshot object lives on the current heap, so box it as an
                // object `Any` for the dynamic call site.
                let boxed = zun_gc::with_current_heap_mut(|heap| result.box_any(heap))
                    .unwrap_or_else(zun_core::Any::null);
                Ok(Value::Any(boxed))
            }
            "dynamicSetFunction" => {
                let object =
                    object(args.first().ok_or(RunError::BadToken)?).ok_or(RunError::BadToken)?;
                let name = match args.get(1).ok_or(RunError::BadToken)? {
                    Value::Str(name) => name.clone(),
                    _ => return Err(RunError::BadToken),
                };
                let function = match args.get(2).ok_or(RunError::BadToken)? {
                    Value::Function(function) => *function,
                    _ => return Err(RunError::BadToken),
                };
                zun_gc::with_current_heap_mut(|heap| {
                    heap.dynamic_set_function(object, name.to_string(), function);
                });
                Ok(Value::Void)
            }
            "decoratorAddInitializer" => {
                let function = match args.first().ok_or(RunError::BadToken)? {
                    Value::Function(function) => *function,
                    _ => return Err(RunError::BadToken),
                };
                self.decorator_initializers.push(function);
                Ok(Value::Void)
            }
            "decoratorRunInitializers" => {
                // Run only the batch queued so far (a callback that registers
                // more initializers cannot extend it), popping one at a time so
                // the not-yet-run tail stays in the rooted queue.
                let batch = self.decorator_initializers.len();
                // Walk the current batch by index instead of `remove(0)`, which
                // would shift the whole queue per initializer (O(N²)). The
                // unprocessed tail stays in the rooted queue throughout.
                for index in 0..batch {
                    let Some(function) = self.decorator_initializers.get(index).copied() else {
                        break;
                    };
                    if let Err(error) =
                        self.invoke_function_value(function, vec![Value::Any(zun_core::Any::null())])
                    {
                        // The already-run prefix is gone, as with `pop_front`;
                        // initializers a callback queued stay for the next drain.
                        self.decorator_initializers.drain(..index + 1);
                        return Err(error);
                    }
                }
                let processed = batch.min(self.decorator_initializers.len());
                self.decorator_initializers.drain(..processed);
                Ok(Value::Void)
            }
            "classBox" => {
                let token = match args.first().ok_or(RunError::BadToken)? {
                    Value::Any(any) => any.as_class_descriptor().ok_or(RunError::BadToken)?,
                    _ => return Err(RunError::BadToken),
                };
                let record = zun_gc::with_current_heap_mut(|heap| heap.alloc_class_record(token));
                Ok(Value::Object(record))
            }
            "applyDecorator" => {
                // `applyDecorator(decoratorFn, value, context)` — invoke a
                // decorator-factory result (a function value) with
                // `(value, context)` at class-definition time, discarding the
                // return. Backs decorator factories `@dec(args)`.
                let function = match args.first().ok_or(RunError::BadToken)? {
                    Value::Function(function) => *function,
                    _ => return Err(RunError::BadToken),
                };
                let value = args.get(1).ok_or(RunError::BadToken)?.clone();
                let context = args.get(2).ok_or(RunError::BadToken)?.clone();
                self.invoke_function_value(function, vec![value, context])?;
                Ok(Value::Void)
            }
            "classSetSymbolFunction" => {
                // `classSetSymbolFunction(classRid, symbol, fn)` — attach a
                // method under a Symbol key to a typed class's per-type side
                // table (the typed-class analogue of
                // `dynamicSetSymbolFunction`).
                let class_rid = match args.first().ok_or(RunError::BadToken)? {
                    Value::Int(value, _) => *value as u32,
                    Value::Float(value, _) => *value as u32,
                    _ => return Err(RunError::BadToken),
                };
                let symbol = match args.get(1).ok_or(RunError::BadToken)? {
                    Value::Any(any) => any.as_symbol().ok_or(RunError::BadToken)?,
                    _ => return Err(RunError::BadToken),
                };
                let function = match args.get(2).ok_or(RunError::BadToken)? {
                    Value::Function(function) => *function,
                    _ => return Err(RunError::BadToken),
                };
                self.class_symbol_methods
                    .insert((class_rid, symbol.get()), function);
                // An instance symbol method is also a property of the class
                // prototype object (`C.prototype[Symbol.iterator]`).
                let instance_method = self
                    .module
                    .tables
                    .method_defs
                    .get((function.method_rid() as usize).wrapping_sub(1))
                    .is_some_and(|method| {
                        !method.is_static || self.method_declares_this(function.method_rid())
                    });
                if instance_method && !function.is_bound() && function.builtin_method().is_none() {
                    let proto = self.class_prototype_object(class_rid);
                    zun_gc::with_current_heap_mut(|heap| {
                        heap.dynamic_set_symbol_method(proto, symbol, function);
                    });
                }
                // Subclasses inherit the symbol method unless they declare their own.
                let count = self.module.tables.type_defs.len() as u32;
                for rid in 1..=count {
                    if rid == class_rid {
                        continue;
                    }
                    let mut cursor = rid;
                    let mut hops = 0;
                    while hops < 64 {
                        hops += 1;
                        let Some(def) = self.module.tables.type_defs.get(cursor as usize - 1)
                        else {
                            break;
                        };
                        if def.base.is_null()
                            || def.base.table() != Some(zun_metadata::TableKind::TypeDef)
                        {
                            break;
                        }
                        cursor = def.base.rid();
                        if cursor == class_rid {
                            self.class_symbol_methods
                                .entry((rid, symbol.get()))
                                .or_insert(function);
                            break;
                        }
                    }
                }
                Ok(Value::Void)
            }
            "classSetSymbolGetter" => {
                // An instance `get [Symbol.x]()`: an own, non-enumerable accessor
                // property of the class prototype object, so it is reported by
                // `getOwnPropertyDescriptor` / `getOwnPropertySymbols` and found by
                // a prototype-chain read (`Object.prototype.toString`, `obj[sym]`).
                let class_rid = match args.first().ok_or(RunError::BadToken)? {
                    Value::Int(value, _) => *value as u32,
                    Value::Float(value, _) => *value as u32,
                    _ => return Err(RunError::BadToken),
                };
                let symbol = match args.get(1).ok_or(RunError::BadToken)? {
                    Value::Any(any) => any.as_symbol().ok_or(RunError::BadToken)?,
                    _ => return Err(RunError::BadToken),
                };
                let function = match args.get(2).ok_or(RunError::BadToken)? {
                    Value::Function(function) => *function,
                    _ => return Err(RunError::BadToken),
                };
                let proto = self.class_prototype_object(class_rid);
                zun_gc::with_current_heap_mut(|heap| {
                    heap.dynamic_define_symbol(proto, symbol, zun_core::Any::void(), false);
                    heap.dynamic_set_symbol_getter(proto, symbol, function);
                });
                Ok(Value::Void)
            }
            "classSetMethod" => {
                let class_rid = match args.first().ok_or(RunError::BadToken)? {
                    Value::Int(value, _) => *value as u32,
                    Value::Float(value, _) => *value as u32,
                    _ => return Err(RunError::BadToken),
                };
                let name = match args.get(1).ok_or(RunError::BadToken)? {
                    Value::Str(name) => name.to_string(),
                    _ => return Err(RunError::BadToken),
                };
                let function = match args.get(2).ok_or(RunError::BadToken)? {
                    Value::Function(function) => *function,
                    _ => return Err(RunError::BadToken),
                };
                self.class_named_methods
                    .entry(class_rid)
                    .or_default()
                    .insert(name, function);
                Ok(Value::Void)
            }
            "classSetFieldDefault" => {
                let as_u32 = |value: &Value| match value {
                    Value::Int(value, _) => Ok(*value as u32),
                    Value::Float(value, _) => Ok(*value as u32),
                    _ => Err(RunError::BadToken),
                };
                let class_rid = as_u32(args.first().ok_or(RunError::BadToken)?)?;
                let slot = as_u32(args.get(1).ok_or(RunError::BadToken)?)?;
                let value = unbox_arg(args.get(2).ok_or(RunError::BadToken)?)?;
                self.class_field_defaults.insert((class_rid, slot), value);
                Ok(Value::Void)
            }
            "dynamicSetSymbolFunction" => {
                // Attach a method under a Symbol key (e.g.
                // `C[Symbol.hasInstance]`). The symbol arrives as an immediate
                // `Any`; the function value goes into the dedicated
                // symbol-function slot since functions are not boxable `Any`.
                let object =
                    object(args.first().ok_or(RunError::BadToken)?).ok_or(RunError::BadToken)?;
                let function = match args.get(2).ok_or(RunError::BadToken)? {
                    Value::Function(function) => *function,
                    _ => return Err(RunError::BadToken),
                };
                let symbol = match args.get(1).ok_or(RunError::BadToken)? {
                    Value::Any(any) => any.as_symbol(),
                    _ => None,
                };
                let key_name = match symbol {
                    Some(symbol) => zun_gc::with_current_heap_mut(|heap| {
                        heap.dynamic_set_symbol_function(object, symbol, function);
                        heap.symbol_description(symbol)
                            .map_or(String::new(), |description| format!("[{description}]"))
                    }),
                    None => {
                        // A runtime key that is not a symbol names an ordinary method.
                        let name = self.dyn_to_string(&args[1])?;
                        zun_gc::with_current_heap_mut(|heap| {
                            heap.dynamic_set_function(object, name.clone(), function);
                        });
                        name
                    }
                };
                self.name_anonymous_function(function, &key_name);
                Ok(Value::Void)
            }
            "instanceofBuiltin" => {
                let ctor = match args.get(1).ok_or(RunError::BadToken)? {
                    Value::Str(name) => name.to_string(),
                    _ => return Err(RunError::BadToken),
                };
                let mut operand = unbox_arg(args.first().ok_or(RunError::BadToken)?)?;
                // OrdinaryHasInstance walks `[[GetPrototypeOf]]`, which a
                // revoked proxy refuses and a trap answers. With no trap the
                // chain is the target's, so the target stands in below.
                if let Value::Object(proxy) = operand {
                    if Self::is_proxy(proxy) {
                        match self.proxy_instanceof_operand(proxy)? {
                            ProxyOperandProto::Target(target) => operand = Value::Object(target),
                            ProxyOperandProto::Link(link) => {
                                let found = self.chain_reaches_builtin(link, &ctor)?;
                                return Ok(Value::Bool(found));
                            }
                        }
                    }
                }
                let found = match operand {
                    Value::Function(_) => ctor == "Function" || ctor == "Object",
                    // A class value is a function object (§15.7.14): its chain
                    // reaches `%Function.prototype%` and so `%Object.prototype%`.
                    // A namespace (`JSON`, `Atomics`) is not callable, so only
                    // the `Object` link holds for it.
                    Value::Any(any)
                        if any
                            .as_class_descriptor()
                            .is_some_and(|token| !self.descriptor_is_namespace(token)) =>
                    {
                        ctor == "Function" || ctor == "Object"
                    }
                    Value::Any(any) if any.as_class_descriptor().is_some() => ctor == "Object",
                    // A primitive, though carried on the heap.
                    Value::Object(obj)
                        if zun_gc::with_current_heap(|heap| heap.bigint_value(obj).is_some()) =>
                    {
                        false
                    }
                    // A `Buffer` is a byte view with the Node brand; a plain
                    // `Uint8Array` is not one.
                    Value::Object(obj) if ctor == "Buffer" => {
                        zun_gc::with_current_heap(|heap| heap.is_node_buffer(obj))
                    }
                    // A BigInt object is an instance of `BigInt`.
                    Value::Object(obj) if ctor == "BigInt" && self.is_bigint_wrapper(obj) => true,
                    Value::Object(obj)
                        if ctor == "Symbol" && self.is_wrapper_object(obj, "SymbolObject") =>
                    {
                        true
                    }
                    Value::Object(obj) => {
                        let direct = zun_gc::with_current_heap(|heap| {
                            builtin_constructor_name(heap, obj).map(|name| name == ctor)
                        });
                        match direct {
                            // Everything but a chain cut by an explicit `null`.
                            _ if ctor == "Object" => zun_gc::with_current_heap(|heap| {
                                !heap.is_dynamic_object(obj)
                                    || heap.is_instance_bag(obj)
                                    || super::inherits_object_prototype(heap, obj)
                            }),
                            // The native brand normally implies the chain: an
                            // ordinary `new Map()` carries no explicit
                            // prototype link and `getPrototypeOf` answers
                            // `Map.prototype` from the brand itself.
                            //
                            // But §7.3.22 OrdinaryHasInstance asks the *chain*,
                            // and `Reflect.construct(Map, [], Alien)` gives a
                            // real Map linked to `Alien.prototype`, which does
                            // not reach `Map.prototype`. There the brand must
                            // not win. So an explicit link is followed; only
                            // its absence falls back to the brand.
                            Some(true) => {
                                let link =
                                    zun_gc::with_current_heap(|heap| heap.dynamic_prototype(obj));
                                match link {
                                    Some(link) => {
                                        self.chain_reaches_builtin(Value::Any(link), &ctor)?
                                    }
                                    None => true,
                                }
                            }
                            _ => {
                                // A user subclass of a built-in extends its
                                // `__Builtin<Name>` wrapper base.
                                let wrapper = format!("__Builtin{ctor}");
                                let mut rid = obj.typedef_rid();
                                let mut hit = false;
                                while rid >= 1 {
                                    let Some(def) =
                                        self.module.tables.type_defs.get(rid as usize - 1)
                                    else {
                                        break;
                                    };
                                    if self.module.strings.get(def.name) == wrapper {
                                        hit = true;
                                        break;
                                    }
                                    rid = if def.base.is_null() {
                                        0
                                    } else {
                                        def.base.rid()
                                    };
                                }
                                hit
                            }
                        }
                    }
                    _ => false,
                };
                Ok(Value::Bool(found))
            }
            "instanceofDynamic" => {
                // `value instanceof C` where `C` is a dynamic object. If `C`
                // carries a `[Symbol.hasInstance]` method, call it with `value`
                // and return `ToBoolean` of the result; otherwise a dynamic
                // object has no class identity, so the answer is `false`.
                let value = args.first().ok_or(RunError::BadToken)?.clone();
                // A class descriptor held in an `any` variable: a user (or prelude)
                // class answers through the runtime class hierarchy.
                if let Ok(Value::Any(descriptor)) =
                    unbox_arg(args.get(1).ok_or(RunError::BadToken)?)
                {
                    if let Some(rid) = descriptor
                        .as_class_descriptor()
                        .and_then(|t| self.user_class_rid(t))
                    {
                        return self.call_managed_collection(
                            "instanceofClass",
                            &[value, Value::Int(rid as i64, zun_il::NumKind::I32)],
                        );
                    }
                    // A realm base-type descriptor: resolve its global name, then the
                    // class of that name (or the built-in constructor check).
                    if let Some(token) = descriptor.as_class_descriptor() {
                        if !self.builtin_ctor_has_prototype(token) {
                            return Err(RunError::Native(
                                "TypeError: Function has non-object prototype 'undefined' in instanceof check"
                                    .into(),
                            ));
                        }
                        let class_name = zun_gc::with_current_heap_mut(|heap| {
                            crate::intrinsic_meta::builtin_class_name_in(heap, token)
                        });
                        if let Some(class_name) = class_name {
                            let rid = self.type_rid_of(&class_name);
                            if let Some(rid) = rid {
                                return self.call_managed_collection(
                                    "instanceofClass",
                                    &[value, Value::Int(rid as i64, zun_il::NumKind::I32)],
                                );
                            }
                            return self.call_managed_collection(
                                "instanceofBuiltin",
                                &[value, Value::Str(class_name.into())],
                            );
                        }
                        return Ok(Value::Bool(false));
                    }
                }
                if let Ok(Value::Function(handle)) =
                    unbox_arg(args.get(1).ok_or(RunError::BadToken)?)
                {
                    // A bound function has no own `prototype`, and
                    // `instanceof` follows `[[BoundTargetFunction]]`: the test
                    // is against the target. Without this,
                    // `new B() instanceof B` was false where node says true,
                    // even though `instanceof` the target already worked.
                    let handle = if handle.is_bound() {
                        self.unwrap_bound_chain(handle, Vec::new())?.0
                    } else {
                        handle
                    };
                    // A bound function has no own `prototype`, and
                    // `instanceof` follows `[[BoundTargetFunction]]`: the test
                    // is against the target. Without this,
                    // `new B() instanceof B` was false where node says true,
                    // even though `instanceof` the target already worked.
                    let handle = if handle.is_bound() {
                        self.unwrap_bound_chain(handle, Vec::new())?.0
                    } else {
                        handle
                    };
                    // `String`, `Number` and `Boolean` read as values are their
                    // coercion functions; their objects are of wrapper classes,
                    // or of a class extending the built-in.
                    if let Some(name) = self.coerce_ctor_name(handle) {
                        if let Some(rid) = self.type_rid_of(&format!("{name}Object")) {
                            let of_wrapper = self.call_managed_collection(
                                "instanceofClass",
                                &[value.clone(), Value::Int(i64::from(rid), zun_il::NumKind::I32)],
                            )?;
                            if matches!(of_wrapper, Value::Bool(true)) {
                                return Ok(of_wrapper);
                            }
                        }
                        return self.call_managed_collection(
                            "instanceofBuiltin",
                            &[value, Value::Str(name.into())],
                        );
                    }
                    // A function's own `[Symbol.hasInstance]` decides membership
                    // before the prototype-chain walk.
                    let bag = crate::function_expando_bag(handle);
                    let hook = zun_gc::with_current_heap(|heap| {
                        heap.dynamic_get_symbol_function(
                            bag,
                            zun_core::WellKnownSymbol::HasInstance.id(),
                        )
                    });
                    if let Some(hook) = hook {
                        let call_args = self.with_this_value(hook, Value::Function(handle), vec![value]);
                        let result = self.invoke_function_value(hook, call_args)?;
                        return Ok(Value::Bool(zun_gc::with_current_heap(|heap| {
                            is_truthy(&result, heap)
                        })));
                    }
                    // §13.10.2 reads the hook with GetMethod (§7.3.11), which
                    // throws when the value is neither undefined/null nor
                    // callable. A non-callable one is not in the *function*
                    // lane of the bag, so the read above misses it and the
                    // operator silently fell through to the chain walk.
                    let bad_hook = zun_gc::with_current_heap(|heap| {
                        heap.dynamic_get_symbol(bag, zun_core::WellKnownSymbol::HasInstance.id())
                            .is_some_and(|any| {
                                !matches!(
                                    any.tag(),
                                    zun_core::AnyTag::Void | zun_core::AnyTag::Null
                                )
                            })
                    });
                    if bad_hook {
                        return Err(RunError::Native(
                            "TypeError: Symbol(Symbol.hasInstance) is not a function".into(),
                        ));
                    }
                    return Ok(Value::Bool(self.function_instanceof(&value, handle)?));
                }
                let rhs = object(args.get(1).ok_or(RunError::BadToken)?).ok_or_else(|| {
                    RunError::Native(
                        "TypeError: Right-hand side of 'instanceof' is not callable".into(),
                    )
                })?;
                // The `Iterator` namespace (its `prototype` is `%Iterator.prototype%`):
                // an object inheriting that prototype is an instance, and so is a
                // subclass instance deriving from the `__BuiltinIterator` wrapper.
                let iterator_proto = Self::iterator_prototype_object(0).addr() as usize;
                let rhs_is_iterator = zun_gc::with_current_heap(|heap| {
                    heap.dynamic_get(rhs, "prototype")
                        .and_then(|any| any.as_object())
                        .is_some_and(|address| address as usize == iterator_proto)
                });
                if rhs_is_iterator {
                    if let Value::Object(candidate) = &value {
                        if self.iter_inherits_proto(*candidate) {
                            return Ok(Value::Bool(true));
                        }
                    }
                    return self.call_managed_collection(
                        "instanceofBuiltin",
                        &[value, Value::Str("Iterator".into())],
                    );
                }
                // A constructor record (`Error`, `Array` ... read through `any`): the
                // class it names decides membership.
                let (record_desc, record_name) = zun_gc::with_current_heap(|heap| {
                    (
                        heap.dynamic_class_descriptor(rhs),
                        heap.dynamic_get(rhs, "name").and_then(|any| {
                            match Value::unbox_any(any, heap) {
                                Some(Value::Str(text)) => Some(text.to_string()),
                                _ => None,
                            }
                        }),
                    )
                });
                if let Some(rid) = record_desc
                    .and_then(|d| d.as_class_descriptor())
                    .and_then(|t| self.user_class_rid(t))
                {
                    return self.call_managed_collection(
                        "instanceofClass",
                        &[value, Value::Int(rid as i64, zun_il::NumKind::I32)],
                    );
                }
                if let Some(name) = record_name {
                    if matches!(
                        name.as_str(),
                        "Array"
                            | "Map"
                            | "Set"
                            | "Promise"
                            | "RegExp"
                            | "Object"
                            | "Function"
                            | "Date"
                    ) {
                        return self.call_managed_collection(
                            "instanceofBuiltin",
                            &[value, Value::Str(name.into())],
                        );
                    }
                }
                // The hook is an ordinary property read: an inherited one (a
                // prototype of `rhs` carrying `[Symbol.hasInstance]`) counts too.
                let handler = zun_gc::with_current_heap(|heap| {
                    let symbol = zun_core::WellKnownSymbol::HasInstance.id();
                    let mut current = Some(rhs);
                    let mut found = None;
                    for _ in 0..256 {
                        let Some(holder) = current else { break };
                        if let Some(hook) = heap.dynamic_get_symbol_function(holder, symbol) {
                            found = Some(hook);
                            break;
                        }
                        current = heap
                            .dynamic_prototype(holder)
                            .and_then(|any| any.as_object())
                            .map(|address| unsafe { zun_gc::Obj::from_addr(address as *mut u64) });
                    }
                    found
                });
                let found = match handler {
                    Some(handle) => {
                        let call_args = self.with_this_arg(handle, rhs, vec![value]);
                        let result = self.invoke_function_value(handle, call_args)?;
                        zun_gc::with_current_heap(|heap| is_truthy(&result, heap))
                    }
                    // No `[Symbol.hasInstance]` anywhere on the chain and the
                    // dynamic object is not callable: `instanceof` refuses it.
                    None => {
                        return Err(RunError::Native(
                            "TypeError: Right-hand side of 'instanceof' is not callable".into(),
                        ))
                    }
                };
                Ok(Value::Bool(found))
            }
            _ => Err(RunError::BadToken),
        }
    }
}

impl Interp<'_> {
    /// SetFunctionName for a function defined under a computed key, whose name
    /// is known only now. One that has a name keeps it.
    fn name_anonymous_function(&mut self, function: zun_core::FunctionHandle, name: &str) {
        if function.is_bound() || function.builtin_method().is_some() {
            return;
        }
        let own = self.function_meta(function, "name");
        if matches!(&own, Some(Value::Str(own)) if !own.is_empty()) {
            return;
        }
        let bag = crate::function_expando_bag(function);
        zun_gc::with_current_heap_mut(|heap| {
            if !heap.dynamic_has_own(bag, "name") {
                let name = zun_core::Any::string(heap.intern_string(name));
                heap.dynamic_define_data(bag, "name", name, false, false, true);
            }
        });
    }
}
