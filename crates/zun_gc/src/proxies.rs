//! Managed proxy state. Targets and handlers are strong references owned by
//! the proxy record; trap dispatch is layered above this GC floor.

use super::{Heap, Obj};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProxyRecord {
    pub target: Obj,
    pub handler: Obj,
    /// Set by `revoke()`: every operation on the proxy throws a `TypeError`.
    pub revoked: bool,
    /// Whether the target had a `[[Call]]` when the proxy was created
    /// (§10.5.14 step 6). Recorded rather than derived, because `revoke()`
    /// replaces the target: `typeof revokedCallableProxy` stays `"function"`
    /// and calling it must still reach the "revoked" `TypeError` rather than
    /// "not a function".
    pub callable: bool,
    /// Whether the target had a `[[Construct]]`, recorded for the same reason.
    pub constructor: bool,
}

impl Heap {
    /// A proxy whose callability is derived from what the heap can see of the
    /// target. The interpreter knows more (an arrow or a method shorthand is
    /// callable but not a constructor) and uses [`Heap::alloc_proxy_branded`].
    pub fn alloc_proxy(&mut self, target: Obj, handler: Obj) -> Obj {
        let (callable, constructor) = self.derived_proxy_brand(target);
        self.alloc_proxy_branded(target, handler, callable, constructor)
    }

    /// A proxy with its `[[Call]]` / `[[Construct]]` brand decided by the
    /// caller.
    pub fn alloc_proxy_branded(
        &mut self,
        target: Obj,
        handler: Obj,
        callable: bool,
        constructor: bool,
    ) -> Obj {
        let proxy = self.alloc(0, zun_core::RuntimeKind::Proxy, 0);
        self.proxies.insert(
            proxy.addr() as usize,
            ProxyRecord {
                target,
                handler,
                revoked: false,
                callable,
                constructor,
            },
        );
        self.write_barrier(proxy, target.addr() as u64);
        self.write_barrier(proxy, handler.addr() as u64);
        proxy
    }

    /// What the heap alone can tell about a target's callability: a boxed
    /// function, a class value, or the brand another proxy already carries.
    fn derived_proxy_brand(&self, target: Obj) -> (bool, bool) {
        if let Some(record) = self.proxies.get(&(target.addr() as usize)) {
            return (record.callable, record.constructor);
        }
        if self.boxed_function(target).is_some() || self.dynamic_class_descriptor(target).is_some()
        {
            return (true, true);
        }
        (false, false)
    }

    /// `revoke()`: the proxy keeps its identity but now stands over a fresh
    /// empty target and handler (no trap fires, nothing of the old target is
    /// reachable through it). The callability brand survives, because the
    /// specification keeps `[[Call]]` / `[[Construct]]` on a revoked proxy.
    pub fn proxy_revoke(&mut self, proxy: Obj) -> bool {
        let Some(&before) = self.proxies.get(&(proxy.addr() as usize)) else {
            return false;
        };
        let target = self.alloc_dynamic();
        let handler = self.alloc_dynamic();
        self.proxies.insert(
            proxy.addr() as usize,
            ProxyRecord {
                target,
                handler,
                revoked: true,
                callable: before.callable,
                constructor: before.constructor,
            },
        );
        self.write_barrier(proxy, target.addr() as u64);
        self.write_barrier(proxy, handler.addr() as u64);
        true
    }

    /// Whether the proxy has a `[[Call]]` internal method.
    pub fn proxy_is_callable(&self, proxy: Obj) -> bool {
        self.proxies
            .get(&(proxy.addr() as usize))
            .is_some_and(|record| record.callable)
    }

    /// Whether the proxy has a `[[Construct]]` internal method.
    pub fn proxy_is_constructor(&self, proxy: Obj) -> bool {
        self.proxies
            .get(&(proxy.addr() as usize))
            .is_some_and(|record| record.constructor)
    }

    /// Whether `revoke()` has run for this proxy.
    pub fn proxy_is_revoked(&self, proxy: Obj) -> bool {
        self.proxies
            .get(&(proxy.addr() as usize))
            .is_some_and(|record| record.revoked)
    }

    pub fn proxy_target(&self, proxy: Obj) -> Option<Obj> {
        self.proxies
            .get(&(proxy.addr() as usize))
            .map(|record| record.target)
    }

    pub fn proxy_handler(&self, proxy: Obj) -> Option<Obj> {
        self.proxies
            .get(&(proxy.addr() as usize))
            .map(|record| record.handler)
    }

    /// Resolve a named trap from the proxy's handler without invoking it.
    pub fn proxy_trap(&self, proxy: Obj, name: &str) -> Option<zun_core::FunctionHandle> {
        let handler = self.proxy_handler(proxy)?;
        self.dynamic_get_function(handler, name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proxy_keeps_target_and_handler_identity() {
        let mut heap = Heap::new();
        let target = heap.alloc(1, crate::RuntimeKind::TypedInstance, 0);
        let handler = heap.alloc(2, crate::RuntimeKind::TypedInstance, 0);
        let proxy = heap.alloc_proxy(target, handler);
        assert_eq!(heap.proxy_target(proxy), Some(target));
        assert_eq!(heap.proxy_handler(proxy), Some(handler));
    }

    #[test]
    fn proxy_traces_target_and_handler_as_strong_roots() {
        let mut heap = Heap::new();
        let target = heap.alloc(1, crate::RuntimeKind::TypedInstance, 0);
        let handler = heap.alloc(2, crate::RuntimeKind::TypedInstance, 0);
        let proxy = heap.alloc_proxy(target, handler);
        assert_eq!(unsafe { heap.collect(&[proxy], &|_| std::rc::Rc::from(Vec::new())) }, 0);
        assert_eq!(heap.proxy_target(proxy), Some(target));
        assert_eq!(heap.proxy_handler(proxy), Some(handler));
    }

    #[test]
    fn proxy_resolves_named_handler_trap() {
        let mut heap = Heap::new();
        let target = heap.alloc(1, crate::RuntimeKind::TypedInstance, 0);
        let handler = heap.alloc_dynamic();
        let callback = zun_core::FunctionHandle::new(19, Some(target.addr() as usize));
        heap.dynamic_set_function(handler, "get", callback);
        let proxy = heap.alloc_proxy(target, handler);
        assert_eq!(heap.proxy_trap(proxy, "get"), Some(callback));
    }
}
