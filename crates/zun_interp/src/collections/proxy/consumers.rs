//! Operations outside §10.5 that have to see a proxy as a proxy: `IsArray`
//! (§7.2.2) and `OrdinaryHasInstance` (§7.3.22) against a built-in.

use crate::collections::{object, unbox_arg};
use crate::value::Value;
use crate::{Interp, RunError};

/// Where `instanceof` continues from when its left operand is a proxy.
pub(crate) enum ProxyOperandProto {
    /// No proxy down to here has a `getPrototypeOf` trap: the operand has the
    /// chain of this non-proxy object.
    Target(zun_gc::Obj),
    /// A trap answered this as the first link of the chain.
    Link(Value),
}

impl Interp<'_> {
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
