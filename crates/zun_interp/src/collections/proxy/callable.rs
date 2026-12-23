//! A callable proxy met by the parts of the language that expect a function:
//! `instanceof` (§13.10.2, §7.3.22) with a proxy on the right, and the
//! `Function.prototype` methods (§20.2.3) a proxy inherits from its target.

use super::consumers::ProxyOperandProto;
use super::trap::{RootedValue, TrapCallee};
use crate::collections::{is_truthy, object, unbox_arg};
use crate::property_ops::{PropKey, BUILTIN_FN_HAS_INSTANCE, BUILTIN_PROXY_FORWARD};
use crate::value::Value;
use crate::{Interp, RunError};

impl Interp<'_> {
    /// `value instanceof proxy` (§13.10.2 InstanceofOperator).
    pub(crate) fn proxy_has_instance(
        &mut self,
        value: Value,
        proxy: zun_gc::Obj,
    ) -> Result<Value, RunError> {
        zun_gc::root!(proxy = proxy);
        let value = RootedValue::new(value);
        // Step 2: GetMethod(C, @@hasInstance), seen by the `get` trap.
        let key = PropKey::Sym(zun_core::WellKnownSymbol::HasInstance.id());
        let hook = self.proxy_get(proxy.get(), &key, Value::Object(proxy.get()))?;
        let hook = unbox_arg(&hook).unwrap_or(hook);
        let callee = match &hook {
            Value::Void | Value::Null => None,
            // `Function.prototype[@@hasInstance]` is OrdinaryHasInstance.
            Value::Function(handle) if handle.builtin_method() == Some(BUILTIN_FN_HAS_INSTANCE) => {
                None
            }
            Value::Function(handle) => Some(TrapCallee::Handle(*handle)),
            other => match object(other).filter(|found| {
                zun_gc::with_current_heap(|heap| heap.proxy_is_callable(*found))
            }) {
                Some(found) => Some(TrapCallee::Proxy(found)),
                None => {
                    return Err(
                        self.proto_type_error("Symbol(Symbol.hasInstance) is not a function")
                    )
                }
            },
        };
        if let Some(callee) = callee {
            let result = self.call_proxy_trap(callee, proxy.get(), vec![value.get()])?;
            let truthy = zun_gc::with_current_heap(|heap| is_truthy(&result, heap));
            return Ok(Value::Bool(truthy));
        }
        // Step 4: without a hook the right operand has to be callable.
        if !zun_gc::with_current_heap(|heap| heap.proxy_is_callable(proxy.get())) {
            return Err(self.proto_type_error("Right-hand side of 'instanceof' is not callable"));
        }
        self.proxy_ordinary_has_instance(proxy.get(), value.get())
    }

    /// `OrdinaryHasInstance(C, O)` (§7.3.22) for a proxy `C`.
    pub(crate) fn proxy_ordinary_has_instance(
        &mut self,
        proxy: zun_gc::Obj,
        value: Value,
    ) -> Result<Value, RunError> {
        if !zun_gc::with_current_heap(|heap| heap.proxy_is_callable(proxy)) {
            return Ok(Value::Bool(false));
        }
        let Some(current) = unbox_arg(&value).ok().as_ref().and_then(object) else {
            return Ok(Value::Bool(false));
        };
        zun_gc::root!(proxy = proxy);
        zun_gc::root!(current = current);
        // Step 4: `Get(C, "prototype")`.
        let key = PropKey::Str("prototype".to_owned());
        let found = self.proxy_get(proxy.get(), &key, Value::Object(proxy.get()))?;
        let prototype = object(&found);
        zun_gc::root!(prototype = prototype);
        // A proxy over a class: an instance of a typed class is recognised by
        // the class hierarchy, as `instanceof` on the class itself does.
        let mut root = proxy.get();
        while let Some(target) = zun_gc::with_current_heap(|heap| heap.proxy_target(root)) {
            root = target;
        }
        let rid = zun_gc::with_current_heap(|heap| heap.dynamic_class_descriptor(root))
            .and_then(|descriptor| descriptor.as_class_descriptor())
            .and_then(|token| self.user_class_rid(token));
        if let Some(rid) = rid {
            let own = self.class_prototype_object(rid);
            if prototype.get().map_or(true, |found| found.addr() == own.addr()) {
                return self.call_managed_collection(
                    "instanceofClass",
                    &[
                        Value::Object(current.get()),
                        Value::Int(i64::from(rid), zun_il::NumKind::I32),
                    ],
                );
            }
        }
        let inherited = prototype
            .get()
            .or_else(|| self.bound_class_inherited_prototype(root));
        let Some(wanted) = inherited else {
            return Err(self.proto_type_error(
                "Function has non-object prototype in instanceof check",
            ));
        };
        zun_gc::root!(wanted = wanted);
        // Step 6 walks `O.[[GetPrototypeOf]]()`, which a proxy `O` traps.
        let mut start = current.get();
        if Self::is_proxy(start) {
            match self.proxy_instanceof_operand(start)? {
                ProxyOperandProto::Target(target) => start = target,
                ProxyOperandProto::Link(link) => {
                    let Some(link) = object(&link) else {
                        return Ok(Value::Bool(false));
                    };
                    if link.addr() == wanted.get().addr() {
                        return Ok(Value::Bool(true));
                    }
                    start = link;
                }
            }
        }
        Ok(Value::Bool(self.proto_chain_contains(start, wanted.get())?))
    }

    /// `Get(B, "prototype")` where `B` is a bound class: it owns no
    /// `prototype`, but its `[[Prototype]]` is the class's base (§10.4.1.3
    /// BoundFunctionCreate), so the read finds the base's.
    fn bound_class_inherited_prototype(&self, target: zun_gc::Obj) -> Option<zun_gc::Obj> {
        let handle = zun_gc::with_current_heap(|heap| heap.boxed_function(target))?;
        let rid = self.user_class_rid(Self::bound_target_class(handle)?)?;
        let def = self.module.tables.type_defs.get((rid as usize).wrapping_sub(1))?;
        (def.base.table() == Some(zun_metadata::TableKind::TypeDef) && !def.base.is_null())
            .then(|| self.class_prototype_object(def.base.rid()))
    }

    /// `proxy.call(..)`, `proxy.apply(..)` and `proxy.bind(..)` where the read
    /// found the realm's own `Function.prototype` method. `operands` are the
    /// arguments of that method. `Ok(None)` for anything else, which is called
    /// as an ordinary method.
    pub(crate) fn proxy_function_method(
        &mut self,
        proxy: zun_gc::Obj,
        member: &str,
        callee: zun_core::FunctionHandle,
        operands: &[Value],
    ) -> Result<Option<Value>, RunError> {
        let inherited = callee
            .builtin_method()
            .and_then(crate::intrinsic_meta::prototype_method_at)
            .is_some_and(|(class, name, _)| class == "Function" && name == member);
        if !inherited
            || !matches!(member, "call" | "apply" | "bind")
            || !zun_gc::with_current_heap(|heap| heap.proxy_is_callable(proxy))
        {
            return Ok(None);
        }
        zun_gc::root!(proxy = proxy);
        let mut values = Vec::with_capacity(operands.len());
        for operand in operands {
            values.push(unbox_arg(operand)?);
        }
        let mut values = values.into_iter();
        let this_argument = values.next().unwrap_or(Value::Void);
        let result = match member {
            "call" => self.proxy_call(proxy.get(), this_argument, values.collect())?,
            "apply" => {
                // §20.2.3.1: a nullish list applies no arguments.
                let arguments = match values.next() {
                    None | Some(Value::Void) | Some(Value::Null) => Vec::new(),
                    Some(list) => {
                        let this_argument = RootedValue::new(this_argument.clone());
                        let boxed = self.proto_box(list);
                        let array =
                            self.call_managed_collection("arrayFromArgumentList", &[boxed])?;
                        let arguments = match object(&array) {
                            Some(array) => self.read_array_values(array)?,
                            None => Vec::new(),
                        };
                        return self
                            .proxy_call(proxy.get(), this_argument.get(), arguments)
                            .map(Some);
                    }
                };
                self.proxy_call(proxy.get(), this_argument, arguments)?
            }
            // §20.2.3.2: the bound function's target is a function value that
            // performs the proxy's `[[Call]]`.
            _ => {
                let mut bound = vec![this_argument];
                bound.extend(values);
                let array = zun_gc::with_current_heap_mut(|heap| heap.alloc_array(bound.len()));
                zun_gc::root!(array = array);
                for (index, value) in bound.iter().enumerate() {
                    let boxed = zun_gc::with_current_heap_mut(|heap| value.box_any_cell(heap))
                        .unwrap_or_else(zun_core::Any::void);
                    zun_gc::with_current_heap_mut(|heap| {
                        let _ = heap.array_set(array.get(), index, boxed);
                    });
                }
                let forward = zun_core::FunctionHandle::new_builtin_method_with_env(
                    BUILTIN_PROXY_FORWARD,
                    proxy.get().addr() as usize,
                );
                let bound = self.call_managed_collection(
                    "functionBind",
                    &[Value::Function(forward), Value::Object(array.get())],
                )?;
                self.call_managed_collection("functionBox", &[bound])?
            }
        };
        Ok(Some(result))
    }
}
