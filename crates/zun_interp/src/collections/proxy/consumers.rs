//! Operations outside §10.5 that have to see a proxy as a proxy: `IsArray`
//! (§7.2.2) and `OrdinaryHasInstance` (§7.3.22) against a built-in.

use crate::collections::{is_truthy, object, unbox_arg};
use crate::property_ops::PropKey;
use crate::value::Value;
use crate::{Interp, RunError};

/// The longest array-like `concat` expands before refusing, so that a proxy
/// reporting an absurd `length` cannot exhaust memory.
const MAX_SPREAD_LENGTH: f64 = 16_777_216.0;

/// Where `instanceof` continues from when its left operand is a proxy.
pub(crate) enum ProxyOperandProto {
    /// No proxy down to here has a `getPrototypeOf` trap: the operand has the
    /// chain of this non-proxy object.
    Target(zun_gc::Obj),
    /// A trap answered this as the first link of the chain.
    Link(Value),
}

impl Interp<'_> {
    /// The built-in tag `Object.prototype.toString` gives a proxy (§20.1.3.6):
    /// `IsArray` sees through every level, `[[Call]]` is the proxy's own brand,
    /// and no other internal slot forwards. The names kept from the target are
    /// the ones whose prototype carries an `@@toStringTag` data property, which
    /// `[[Get]]` finds through the proxy.
    pub(crate) fn proxy_builtin_brand(proxy: zun_gc::Obj) -> &'static str {
        zun_gc::with_current_heap(|heap| {
            let mut root = proxy;
            while let Some(target) = heap.proxy_target(root) {
                root = target;
            }
            if heap.array_len(root).is_some() && !heap.array_is_arguments(root) {
                return "Array";
            }
            if heap.proxy_is_callable(proxy) {
                return "Function";
            }
            match crate::collections::builtin_constructor_name(heap, root) {
                Some("Map") => "Map",
                Some("Set") => "Set",
                Some("WeakMap") => "WeakMap",
                Some("WeakSet") => "WeakSet",
                Some("WeakRef") => "WeakRef",
                Some("Promise") => "Promise",
                Some("ArrayBuffer") => "ArrayBuffer",
                Some("DataView") => "DataView",
                _ => "Object",
            }
        })
    }

    /// The operand list of `concat` with every spreadable proxy replaced by the
    /// array its own internal methods describe (§23.1.3.2): `@@isConcatSpreadable`
    /// (else `IsArray`), `length`, then `[[HasProperty]]` and `[[Get]]` per index.
    pub(crate) fn proxy_concat_items(
        &mut self,
        items: zun_gc::Obj,
    ) -> Result<zun_gc::Obj, RunError> {
        let proxy_at = |items: zun_gc::Obj, index: usize| {
            zun_gc::with_current_heap(|heap| {
                let address = heap.array_get(items, index)?.as_object()?;
                // SAFETY: an object slot of a live array holds a live object.
                let found = unsafe { zun_gc::Obj::from_addr(address as *mut u64) };
                heap.proxy_target(found).map(|_| found)
            })
        };
        let count = zun_gc::with_current_heap(|heap| heap.array_len(items).unwrap_or(0));
        if !(0..count).any(|index| proxy_at(items, index).is_some()) {
            return Ok(items);
        }
        zun_gc::root!(items = items);
        let copy = zun_gc::with_current_heap_mut(|heap| heap.alloc_array(count));
        zun_gc::root!(copy = copy);
        for index in 0..count {
            zun_gc::with_current_heap_mut(|heap| {
                if let Some(item) = heap.array_get(items.get(), index) {
                    let _ = heap.array_set(copy.get(), index, item);
                }
            });
            let Some(proxy) = proxy_at(items.get(), index) else {
                continue;
            };
            zun_gc::root!(proxy = proxy);
            let symbol = zun_core::WellKnownSymbol::IsConcatSpreadable.id();
            let receiver = Value::Object(proxy.get());
            let flag = self.proxy_get(proxy.get(), &PropKey::Sym(symbol), receiver)?;
            let flag = unbox_arg(&flag).unwrap_or(flag);
            let spreadable = if matches!(flag, Value::Void) {
                self.proxy_check_is_array(&Value::Object(proxy.get()))?;
                Self::proxy_builtin_brand(proxy.get()) == "Array"
            } else {
                zun_gc::with_current_heap(|heap| is_truthy(&flag, heap))
            };
            if !spreadable {
                continue;
            }
            let receiver = Value::Object(proxy.get());
            let key = PropKey::Str("length".to_owned());
            let length = self.proxy_get(proxy.get(), &key, receiver)?;
            let length = unbox_arg(&length).unwrap_or(length);
            let length = self.to_number_value(length)?;
            if length > MAX_SPREAD_LENGTH {
                return Err(RunError::Native("RangeError: Invalid array length".into()));
            }
            // `NaN` and a negative length both convert to zero.
            let length = length as usize;
            let spread = zun_gc::with_current_heap_mut(|heap| heap.alloc_array(0));
            zun_gc::root!(spread = spread);
            for element in 0..length {
                let key = PropKey::Str(element.to_string());
                if !self.proxy_has_property(proxy.get(), &key)? {
                    zun_gc::with_current_heap_mut(|heap| {
                        heap.array_push(spread.get(), zun_core::Any::hole())
                    });
                    continue;
                }
                let receiver = Value::Object(proxy.get());
                let value = self.proxy_get(proxy.get(), &key, receiver)?;
                let value = zun_gc::with_current_heap_mut(|heap| value.box_any_cell(heap))
                    .unwrap_or_else(zun_core::Any::void);
                zun_gc::with_current_heap_mut(|heap| heap.array_push(spread.get(), value));
            }
            zun_gc::with_current_heap_mut(|heap| {
                let item = zun_core::Any::object(spread.get().addr() as usize);
                let _ = heap.array_set(copy.get(), index, item);
            });
        }
        Ok(copy.get())
    }

    /// `IsArray` step 3: a proxy is asked about its target, and a revoked one,
    /// at any depth, is a `TypeError`. The answer itself is the caller's.
    pub(crate) fn proxy_check_is_array(&mut self, value: &Value) -> Result<(), RunError> {
        let Some(mut current) = object(value) else {
            return Ok(());
        };
        while let Some((target, revoked)) = zun_gc::with_current_heap(|heap| {
            Some((heap.proxy_target(current)?, heap.proxy_is_revoked(current)))
        }) {
            if revoked {
                return Err(self.revoked_proxy_error("isArray"));
            }
            current = target;
        }
        Ok(())
    }

    /// The `[[GetPrototypeOf]]` of a proxy left operand, keeping apart the
    /// trap-less case, which the caller answers from the target itself.
    pub(crate) fn proxy_instanceof_operand(
        &mut self,
        proxy: zun_gc::Obj,
    ) -> Result<ProxyOperandProto, RunError> {
        const TRAP: &str = "getPrototypeOf";
        let parts = self.proxy_parts(proxy, TRAP)?;
        zun_gc::root!(target = parts.target);
        zun_gc::root!(handler = parts.handler);
        if let Some(callee) = self.proxy_trap_method(parts, TRAP)? {
            let link = self.proxy_prototype_from_trap(callee, handler.get(), target.get())?;
            return Ok(ProxyOperandProto::Link(link));
        }
        if Self::is_proxy(target.get()) {
            return self.proxy_instanceof_operand(target.get());
        }
        Ok(ProxyOperandProto::Target(target.get()))
    }

    /// Whether the chain that starts at `link` holds the prototype of the
    /// built-in constructor `ctor`.
    pub(crate) fn chain_reaches_builtin(
        &mut self,
        link: Value,
        ctor: &str,
    ) -> Result<bool, RunError> {
        let link = unbox_arg(&link).unwrap_or(link);
        // A function or a class as the prototype: its own chain is that of a
        // function.
        let function_link = matches!(link, Value::Function(_))
            || matches!(&link, Value::Any(any) if any.as_class_descriptor().is_some());
        if function_link {
            return Ok(ctor == "Function" || ctor == "Object");
        }
        let Some(first) = object(&link) else {
            return Ok(false);
        };
        // Creating a built-in prototype allocates.
        zun_gc::root!(first = first);
        let prototype = if ctor == "Object" {
            Self::object_prototype_singleton()
        } else {
            match self.builtin_prototype_by_name(ctor) {
                Some(found) => found,
                None => return Ok(false),
            }
        };
        if first.get().addr() == prototype.addr() {
            return Ok(true);
        }
        self.proto_chain_contains(first.get(), prototype)
    }
}
