//! §10.5 "Proxy Object Internal Methods and Internal Slots".
//!
//! The layer is split the way the specification is:
//!
//! * [`invariants`] -- the pure descriptor algebra every post-trap check is
//!   stated in (`ValidateAndApplyPropertyDescriptor` with `O = undefined`).
//! * [`trap`] -- `GetMethod(handler, name)` (§7.3.11) and `Call(trap, handler,
//!   args)` (§7.3.13), including the rooting a managed call needs.
//! * [`object_ops`] -- the generic facade: one entry point per essential
//!   internal method that dispatches to the proxy method for a proxy and to
//!   the existing native for anything else.
//! * [`internal`] -- the thirteen internal methods of §10.5.1 - §10.5.13.
//! * [`integrity`] -- `SetIntegrityLevel` (§7.3.15) and `TestIntegrityLevel`
//!   (§7.3.16) spelled out over a proxy's own internal methods.
//! * [`natives`] -- the `zun:core` natives, reduced to argument decoding.
//! * [`consumers`] -- `IsArray` and `instanceof`, which must not look through a
//!   proxy to its target.
//!
//! The rule that keeps the facade from recursing for ever: every native that
//! implements an essential internal method begins by checking for a proxy and
//! delegating here, and otherwise handles only non-proxies. A proxy method
//! forwards through the facade on its **target**, which re-enters the native
//! with the target. A nested proxy therefore produces exactly the number of
//! trap calls the specification prescribes, and a chain of `n` proxies costs
//! `n` levels of re-entry, never more.

mod callable;
pub(crate) mod consumers;
mod copy;
pub(crate) mod integrity;
pub(crate) mod internal;
pub(crate) mod invariants;
mod natives;
pub(crate) mod object_ops;
pub(crate) mod trap;

use super::{Interp, RunError};

/// The three objects every internal method of §10.5 works with: the proxy
/// itself, its `[[ProxyTarget]]` and its `[[ProxyHandler]]`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ProxyParts {
    pub(crate) target: zun_gc::Obj,
    pub(crate) handler: zun_gc::Obj,
}

impl Interp<'_> {
    /// Whether `obj` is a proxy record (revoked or not).
    pub(crate) fn is_proxy(obj: zun_gc::Obj) -> bool {
        zun_gc::with_current_heap(|heap| heap.proxy_target(obj).is_some())
    }

    /// The first three steps every internal method of §10.5 shares: read the
    /// handler, and throw when `revoke()` has run (the specification states
    /// this as "if handler is null, throw a TypeError").
    pub(crate) fn proxy_parts(
        &mut self,
        proxy: zun_gc::Obj,
        trap: &str,
    ) -> Result<ProxyParts, RunError> {
        if zun_gc::with_current_heap(|heap| heap.proxy_is_revoked(proxy)) {
            return Err(self.revoked_proxy_error(trap));
        }
        let parts = zun_gc::with_current_heap(|heap| {
            Some((heap.proxy_target(proxy)?, heap.proxy_handler(proxy)?))
        });
        let Some((target, handler)) = parts else {
            return Err(RunError::BadToken);
        };
        Ok(ProxyParts { target, handler })
    }

    /// `TypeError: '<trap>' on proxy: <detail>`, the wording V8 and
    /// SpiderMonkey both use for a violated §10.5 invariant.
    pub(crate) fn proxy_invariant_error(&mut self, trap: &str, detail: &str) -> RunError {
        self.proto_type_error(&format!("'{trap}' on proxy: {detail}"))
    }
}
