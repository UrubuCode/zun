//! `GetMethod(handler, name)` (§7.3.11) and the call that follows (§7.3.13).
//!
//! The previous lookup was `Heap::proxy_trap`, an own-function-slot read on
//! the handler. That missed a trap inherited from the handler's prototype, a
//! trap served by an accessor, a handler that is itself a proxy, and a
//! callable proxy used as a trap; and where the specification throws for a
//! non-callable trap it silently forwarded to the target. The lookup here
//! reads the handler with the generic [`Interp::dynamic_member_get`], which
//! already handles all of those.

use super::ProxyParts;
use crate::collections::{object, unbox_arg};
use crate::value::Value;
use crate::{Interp, RunError};

/// What a trap lookup found on the handler.
#[derive(Clone, Copy, Debug)]
pub(crate) enum TrapCallee {
    /// An ordinary function value.
    Handle(zun_core::FunctionHandle),
    /// A callable proxy standing in for the trap: calling it has to run that
    /// proxy's own `[[Call]]`, not the function its target carries.
    Proxy(zun_gc::Obj),
}

/// One value whose managed object is kept alive, and re-read at its current
/// address, across a managed call.
///
/// The post-trap invariant checks of §10.5 compare a trap's answer with the
/// target's own property *after* calling into the target's internal methods,
/// which runs managed code: without this the comparison would read the answer
/// at the address it had before the collector moved it.
pub(crate) struct RootedValue {
    value: Value,
    root: Option<zun_gc::RootArray>,
}

impl RootedValue {
    pub(crate) fn new(value: Value) -> Self {
        let root = object(&value).map(|found| zun_gc::RootArray::from_objects([found]));
        Self { value, root }
    }

    pub(crate) fn get(&self) -> Value {
        match self.root.as_ref().and_then(|root| root.get(0)) {
            Some(found) => match &self.value {
                Value::Object(_) => Value::Object(found),
                _ => Value::Any(zun_core::Any::object(found.addr() as usize)),
            },
            None => self.value.clone(),
        }
    }
}

/// The arguments of one trap call, with every managed object they carry
/// registered as a GC root.
///
/// A trap runs managed code, and allocating the argument array for a callable
/// proxy trap can collect on its own, so the objects are re-read at their
/// current addresses in [`TrapArgs::take`] rather than passed at the address
/// they had when the list was built.
struct TrapArgs {
    values: Vec<Value>,
    /// `(index into values, slot in roots)` for every entry carrying an object.
    slots: Vec<(usize, usize)>,
    roots: Option<zun_gc::RootArray>,
}

impl TrapArgs {
    fn new(values: Vec<Value>) -> Self {
        let mut slots = Vec::new();
        let roots = zun_gc::RootArray::from_addresses(|storage| {
            for (index, value) in values.iter().enumerate() {
                if let Some(found) = object(value) {
                    slots.push((index, storage.len()));
                    storage.push(found.addr() as usize);
                }
            }
        });
        Self {
            values,
            slots,
            roots,
        }
    }

    fn take(mut self) -> Vec<Value> {
        let Some(roots) = self.roots.as_ref() else {
            return self.values;
        };
        for &(index, slot) in &self.slots {
            let Some(found) = roots.get(slot) else {
                continue;
            };
            self.values[index] = match &self.values[index] {
                Value::Object(_) => Value::Object(found),
                _ => Value::Any(zun_core::Any::object(found.addr() as usize)),
            };
        }
        self.values
    }
}

impl Interp<'_> {
    /// `GetMethod(handler, trap)` for a proxy (§10.5, step 5 of every internal
    /// method).
    ///
    /// `Ok(None)` means the handler does not define the trap and the operation
    /// forwards to the target. A trap that is present but not callable is a
    /// `TypeError`, where the old lookup forwarded silently.
    pub(crate) fn proxy_trap_method(
        &mut self,
        parts: ProxyParts,
        trap: &str,
    ) -> Result<Option<TrapCallee>, RunError> {
        // Reading the handler runs managed code (an accessor trap, a handler
        // that is itself a proxy), so the handler is read back from the guard.
        zun_gc::root!(handler = parts.handler);
        let found = self.dynamic_member_get(handler.get(), trap)?;
        let concrete = unbox_arg(&found).unwrap_or_else(|_| found.clone());
        if Self::is_nullish(&concrete) {
            return Ok(None);
        }
        match self.trap_callee(&concrete) {
            Some(callee) => Ok(Some(callee)),
            None => Err(self.proto_type_error(&format!("{trap} is not a function"))),
        }
    }

    /// `undefined` or `null`: §7.3.11 step 3 treats both as "no method".
    fn is_nullish(value: &Value) -> bool {
        match value {
            Value::Void | Value::Null => true,
            Value::Any(any) => matches!(
                any.tag(),
                zun_core::AnyTag::Void | zun_core::AnyTag::Null
            ),
            _ => false,
        }
    }

    /// The callable a trap value stands for, if it is callable at all.
    fn trap_callee(&self, value: &Value) -> Option<TrapCallee> {
        if let Value::Function(handle) = value {
            return Some(TrapCallee::Handle(*handle));
        }
        let found = object(value)?;
        if let Some(handle) = zun_gc::with_current_heap(|heap| heap.boxed_function(found)) {
            return Some(TrapCallee::Handle(handle));
        }
        // A callable proxy is a function too.
        if Self::is_proxy(found) && zun_gc::with_current_heap(|heap| heap.proxy_is_callable(found))
        {
            return Some(TrapCallee::Proxy(found));
        }
        None
    }

    /// `Call(trap, handler, args)` (§7.3.13): the handler is the trap's `this`.
    pub(crate) fn call_proxy_trap(
        &mut self,
        callee: TrapCallee,
        handler: zun_gc::Obj,
        args: Vec<Value>,
    ) -> Result<Value, RunError> {
        zun_gc::root!(handler = handler);
        let rooted = TrapArgs::new(args);
        match callee {
            TrapCallee::Handle(handle) => {
                let mut args = rooted.take();
                // §7.3.13: the handler is `this`. A trap that is a class
                // method (`new Handler()` as the handler) takes its receiver
                // as a hidden first parameter; without it every operand
                // shifts one place.
                let call_args = if self.handle_takes_this(handle) {
                    args.insert(0, Value::Object(handler.get()));
                    args
                } else {
                    self.with_this_arg(handle, handler.get(), args)
                };
                self.invoke_function_value(handle, call_args)
            }
            TrapCallee::Proxy(proxy) => {
                zun_gc::root!(proxy = proxy);
                let args = rooted.take();
                self.proxy_call(proxy.get(), Value::Object(handler.get()), args)
            }
        }
    }
}
