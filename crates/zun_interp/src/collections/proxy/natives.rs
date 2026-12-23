//! The `zun:core` proxy natives.
//!
//! Each arm decodes its arguments and hands the operation to the internal
//! method of §10.5 that answers it ([`super::internal`]); the semantics live
//! there, never here.

use crate::collections::{any, object, unbox_arg, unbox_function_box};
use crate::property_ops::{prop_key, PropKey};
use crate::value::Value;
use crate::{Interp, RunError};

impl<'a> Interp<'a> {
    pub(crate) fn col_proxy(&mut self, name: &str, args: &[Value]) -> Result<Value, RunError> {
        match name {
            // `proxyNewCallable` is the same operation: whether the target is
            // callable is a property of the value, decided here at run time.
            "proxyNew" | "proxyNewCallable" => {
                let (target, handler) = self.proxy_operands(args)?;
                zun_gc::root!(target = target);
                zun_gc::root!(handler = handler);
                let (callable, constructor) = self.proxy_brand_of(target.get());
                let proxy = zun_gc::with_current_heap_mut(|heap| {
                    heap.alloc_proxy_branded(target.get(), handler.get(), callable, constructor)
                });
                Ok(Value::Object(proxy))
            }
            "proxyRevocable" => {
                let (target, handler) = self.proxy_operands(args)?;
                // Keep-alive: `alloc_proxy`/`alloc_dynamic` allocate while the target and handler
                // are still being read.
                zun_gc::root!(target = target);
                zun_gc::root!(handler = handler);
                let (callable, constructor) = self.proxy_brand_of(target.get());
                let result = zun_gc::with_current_heap_mut(|heap| {
                    let proxy = heap.alloc_proxy_branded(
                        target.get(),
                        handler.get(),
                        callable,
                        constructor,
                    );
                    let result = heap.alloc_dynamic();
                    heap.dynamic_set(
                        result,
                        "proxy",
                        zun_core::Any::object(proxy.addr() as usize),
                    );
                    heap.dynamic_set_function(
                        result,
                        "revoke".to_owned(),
                        zun_core::FunctionHandle::new_builtin_method_with_env(
                            crate::property_ops::BUILTIN_PROXY_REVOKE,
                            proxy.addr() as usize,
                        ),
                    );
                    result
                });
                Ok(Value::Object(result))
            }
            "proxyGet" => {
                let (proxy, key) = self.proxy_key_operands(args)?;
                let result = self.proxy_get(proxy, &key, Value::Object(proxy))?;
                Ok(Value::Any(any(&result).unwrap_or_else(zun_core::Any::null)))
            }
            // The lowering of an assignment to a statically typed proxy, so a
            // refused `[[Set]]` throws here (§6.2.5.6). `Reflect.set` reports
            // the refusal and does not come through this native.
            "proxySet" => {
                let (proxy, key) = self.proxy_key_operands(args)?;
                let value =
                    any(args.get(2).ok_or(RunError::BadToken)?).ok_or(RunError::BadToken)?;
                if !self.proxy_set(proxy, &key, Value::Any(value), Value::Object(proxy))? {
                    let label = match &key {
                        PropKey::Str(name) => name.as_str(),
                        PropKey::Sym(_) => "Symbol()",
                    };
                    return Err(self.proxy_invariant_error(
                        "set",
                        &format!("trap returned falsish for property '{label}'"),
                    ));
                }
                Ok(Value::Bool(true))
            }
            "proxyHas" => {
                let (proxy, key) = self.proxy_key_operands(args)?;
                Ok(Value::Bool(self.proxy_has_property(proxy, &key)?))
            }
            "proxyDelete" => {
                let (proxy, key) = self.proxy_key_operands(args)?;
                Ok(Value::Bool(self.proxy_delete(proxy, &key)?))
            }
            "proxyApply" => {
                // `proxy(...args)` / `Reflect.apply(proxy, thisArg, args)`.
                let proxy =
                    object(args.first().ok_or(RunError::BadToken)?).ok_or(RunError::BadToken)?;
                let this_arg = args.get(1).ok_or(RunError::BadToken)?.clone();
                let array =
                    object(args.get(2).ok_or(RunError::BadToken)?).ok_or(RunError::BadToken)?;
                if !zun_gc::with_current_heap(|heap| heap.proxy_is_callable(proxy)) {
                    return Err(self.proto_type_error("proxy target is not a function"));
                }
                let result = self.proxy_call_array(proxy, this_arg, array)?;
                let boxed = zun_gc::with_current_heap_mut(|heap| result.box_any_cell(heap))
                    .unwrap_or_else(zun_core::Any::null);
                Ok(Value::Any(boxed))
            }
            "proxyConstruct" => {
                // `new value(...args)` for a value only known at run time: a
                // class descriptor, an ordinary function, or a proxy.
                // A builtin buffer constructor value (`new ctor(...)` with a
                // typed array / ArrayBuffer / DataView descriptor in `ctor`).
                if let Some(token) = args.first().and_then(Self::class_token_of) {
                    // A namespace is not a constructor: `new Math()` and
                    // `new JSON()` built `[object Math]` / `[object Object]`
                    // where node throws a TypeError. The prelude models a
                    // namespace as a class of statics, so it reached the class
                    // construct path like any other descriptor.
                    if self.descriptor_is_namespace(token) {
                        return Err(self.proto_type_error("value is not a constructor"));
                    }
                    if token & zun_natives::USER_CLASS_FLAG == 0 {
                        let array = object(args.get(1).ok_or(RunError::BadToken)?)
                            .ok_or(RunError::BadToken)?;
                        let values = self.read_array_values(array)?;
                        if let Some(result) = self.construct_builtin_buffer(token, &values) {
                            let built = result?;
                            let boxed = zun_gc::with_current_heap_mut(|heap| built.box_any(heap))
                                .unwrap_or_else(zun_core::Any::null);
                            return Ok(Value::Any(boxed));
                        }
                    }
                    // Any other class value held in a dynamic local (`const C: any
                    // = SomeClass; new C()`) constructs exactly as
                    // `Reflect.construct(C, args)` does.
                    return self.col_reflect("reflectConstruct", args);
                }
                // An ordinary function value: `[[Construct]]` through its
                // `prototype` (same path as `Reflect.construct(fn, args)`).
                // A function read out of an array or a property arrives in its
                // `functionBox` wrapper (functions do not box into `Any`).
                let callee = args.first().and_then(|arg| unbox_arg(arg).ok()).map(|value| {
                    zun_gc::with_current_heap(|heap| unbox_function_box(value, heap))
                });
                if let Some(Value::Function(handle)) = callee {
                    let array = object(args.get(1).ok_or(RunError::BadToken)?)
                        .ok_or(RunError::BadToken)?;
                    let values = self.read_array_values(array)?;
                    if self.coerce_ctor_name(handle).is_none()
                        && !self.function_is_constructor(handle)
                    {
                        return Err(RunError::Native(
                            "TypeError: value is not a constructor".into(),
                        ));
                    }
                    // A bound function is a constructor only when its target
                    // is one: binding an arrow (or a method shorthand) does
                    // not make it constructible.
                    //
                    // The unwrap's result used to be discarded (`let (target,
                    // _)`), validating the target and then constructing the
                    // *bound* handle with unprepended arguments. A bound
                    // function's `[[Construct]]` discards the `thisArg` that
                    // `bind` captured and constructs the target with the bound
                    // arguments in front, so `new (C.bind(null, 5))()` has to
                    // build an instance of `C`; before this the target ran with
                    // `this` bound to `null` and the first field store threw
                    // `Cannot set properties of null`. The prototype comes from
                    // the target too.
                    // A bound *class* carries its descriptor, not a constructor
                    // method: unwrapping the bound chain below would hand the
                    // class-call path a plain function and throw.
                    if let Some((token, mut bound)) = Self::bound_class(handle) {
                        bound.extend(values);
                        return self.construct_class_from_descriptor(token, bound);
                    }
                    let (handle, values) = if handle.is_bound() {
                        let (target, prepended) = self.unwrap_bound_chain(handle, values)?;
                        if self.is_arrow_closure(target)
                            || self.is_method_closure(target)
                            || self.method_yields(target.method_rid())
                        {
                            return Err(self.proto_type_error("value is not a constructor"));
                        }
                        // `unwrap_bound_chain` serves the *call* path, where the
                        // bound `thisArg` occupies the receiver slot, so it comes
                        // back as the first value. Construction supplies its own
                        // fresh receiver, so that leading entry is dropped --
                        // keeping it made the target read the `thisArg` as its
                        // first parameter (`a` was `null`, not `5`).
                        let mut rest = prepended;
                        if !rest.is_empty() {
                            rest.remove(0);
                        }
                        // A bound **class**: the target is its constructor
                        // method, and that has to be constructed through the
                        // class descriptor so the instance gets the class's
                        // typed layout. Run as an ordinary function it got a
                        // plain dynamic object and the first field store threw.
                        let rid = target.method_rid();
                        let owner = self
                            .module
                            .tables
                            .type_defs
                            .iter()
                            .position(|def| rid >= def.method_start && rid < def.method_end);
                        if let Some(index) = owner {
                            let token =
                                zun_natives::USER_CLASS_FLAG | (index as u32 + 1);
                            return self.construct_class_from_descriptor(token, rest);
                        }
                        (target, rest)
                    } else {
                        (handle, values)
                    };
                    return self.construct_ordinary_function(handle, handle, values, None);
                }
                let proxy = args.first().and_then(object);
                let proxy = match proxy {
                    Some(found) if Self::is_proxy(found) => found,
                    _ => {
                        return Err(RunError::Native(
                            "TypeError: value is not a constructor".into(),
                        ))
                    }
                };
                // §10.5.14 step 7: a proxy has `[[Construct]]` only when its
                // target had one when the proxy was made. A proxy over an
                // arrow, a method shorthand or a generator is callable but not
                // constructible, and the `construct` trap never runs for it.
                if !zun_gc::with_current_heap(|heap| heap.proxy_is_constructor(proxy)) {
                    return Err(self.proto_type_error("value is not a constructor"));
                }
                let array =
                    object(args.get(1).ok_or(RunError::BadToken)?).ok_or(RunError::BadToken)?;
                // `new proxy(...)` passes the proxy itself as `newTarget`; a
                // third argument (from `Reflect.construct`) overrides it.
                let new_target = match args.get(2) {
                    Some(explicit) if !matches!(explicit, Value::Void) => explicit.clone(),
                    _ => Value::Object(proxy),
                };
                self.proxy_construct_array(proxy, array, new_target)
            }
            _ => Err(RunError::BadToken),
        }
    }

    /// `(proxy, key)` as every keyed proxy native spells them.
    fn proxy_key_operands(
        &mut self,
        args: &[Value],
    ) -> Result<(zun_gc::Obj, PropKey), RunError> {
        let proxy = object(args.first().ok_or(RunError::BadToken)?).ok_or(RunError::BadToken)?;
        let key = prop_key(args.get(1).ok_or(RunError::BadToken)?).ok_or(RunError::BadToken)?;
        Ok((proxy, key))
    }

    /// The `[[Call]]` / `[[Construct]]` brand a new proxy takes from its
    /// target (§10.5.14 steps 6 and 7), decided once at creation so `typeof`
    /// and the entry checks keep working after `revoke()`.
    fn proxy_brand_of(&mut self, target: zun_gc::Obj) -> (bool, bool) {
        if Self::is_proxy(target) {
            return zun_gc::with_current_heap(|heap| {
                (
                    heap.proxy_is_callable(target),
                    heap.proxy_is_constructor(target),
                )
            });
        }
        if let Some(handle) = zun_gc::with_current_heap(|heap| heap.boxed_function(target)) {
            // `function_is_constructor` deliberately does not reject an arrow
            // (that rejection lives in the construct path), but §10.5.14 step 7
            // decides the brand once, at creation, so it has to reject one
            // here: `new new Proxy(() => 1, {construct(){…}})()` must be a
            // TypeError and must not reach the trap.
            // A bound function is a constructor only when its target is one
            // (§10.4.1.3), and a method shorthand has no `[[Construct]]`
            // (§15.4.4).
            let plain = if handle.is_bound() && Self::bound_class(handle).is_none() {
                self.unwrap_bound_chain(handle, Vec::new())
                    .map_or(handle, |(target, _)| target)
            } else {
                handle
            };
            let constructor = !self.is_arrow_closure(plain)
                && !self.is_method_closure(plain)
                && (self.function_is_constructor(plain) || self.coerce_ctor_name(plain).is_some());
            return (true, constructor);
        }
        if let Some(descriptor) =
            zun_gc::with_current_heap(|heap| heap.dynamic_class_descriptor(target))
        {
            let namespace = descriptor
                .as_class_descriptor()
                .is_some_and(|token| self.descriptor_is_namespace(token));
            return (true, !namespace);
        }
        (false, false)
    }
}

/// A `Proxy` target or handler before it is a record of the heap. Exactly one
/// field is set.
#[derive(Clone, Copy, Default)]
struct ProxyOperand {
    object: Option<zun_gc::Obj>,
    function: Option<zun_core::FunctionHandle>,
    class: Option<u32>,
}

impl ProxyOperand {
    /// `None` for a primitive. Allocates nothing.
    fn of(value: &Value) -> Option<Self> {
        let object = |found: zun_gc::Obj| {
            let bigint = zun_gc::with_current_heap(|heap| heap.bigint_value(found).is_some());
            (!bigint).then(|| Self {
                object: Some(found),
                ..Self::default()
            })
        };
        if let Value::Object(found) = value {
            return object(*found);
        }
        match unbox_arg(value).ok()? {
            Value::Object(found) => object(found),
            Value::Function(function) => Some(Self {
                function: Some(function),
                ..Self::default()
            }),
            // A class value unboxes to itself.
            Value::Any(any) => any.as_class_descriptor().map(|token| Self {
                class: Some(token),
                ..Self::default()
            }),
            _ => None,
        }
    }
}

impl Interp<'_> {
    /// The target and handler of `new Proxy(target, handler)` as objects of the
    /// heap: a function goes in the record that carries it as a value, a class
    /// in its class record. A primitive in either position is a `TypeError`.
    fn proxy_operands(&mut self, args: &[Value]) -> Result<(zun_gc::Obj, zun_gc::Obj), RunError> {
        let target = args.first().and_then(ProxyOperand::of);
        let handler = args.get(1).and_then(ProxyOperand::of);
        let (Some(target), Some(handler)) = (target, handler) else {
            return Err(self.proto_type_error(
                "Cannot create proxy with a non-object as target or handler",
            ));
        };
        // Boxing the target allocates, so what the handler refers to is rooted
        // across it.
        zun_gc::root!(handler_object = handler.object);
        zun_gc::root!(handler_function = handler.function);
        let target = self.proxy_record(target)?;
        zun_gc::root!(target = target);
        let handler = self.proxy_record(ProxyOperand {
            object: handler_object.get(),
            function: handler_function.get(),
            class: handler.class,
        })?;
        Ok((target.get(), handler))
    }

    fn proxy_record(&mut self, operand: ProxyOperand) -> Result<zun_gc::Obj, RunError> {
        if let Some(found) = operand.object {
            return Ok(found);
        }
        let boxed = match operand.function {
            Some(function) => {
                self.call_managed_collection("functionBox", &[Value::Function(function)])?
            }
            None => {
                let token = operand.class.ok_or(RunError::BadToken)?;
                let descriptor = Value::Any(zun_core::Any::class_descriptor(token));
                self.call_managed_collection("classBox", &[descriptor])?
            }
        };
        object(&boxed).ok_or(RunError::BadToken)
    }
}
