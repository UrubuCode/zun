//! One-time preparation of a method's fixed facts (CLR `InterpMethod`).
//!
//! Everything a Tier 0 call needs that is a *property of the method* rather
//! than of the call is computed once, on the method's first call, and kept in a
//! `Vec` indexed by method rid. Before this the call path recomputed all of it
//! per call: `read_body` twice (once in the caller's `Call` arm only to learn
//! the callee's `param_count`, once in `call_inner`), each building a handler
//! `Vec`; a thread-local hash lookup plus a `memcmp` of the whole body to find
//! the decoded instructions; `strings.get(name).ends_with("@rest>")`; and a
//! `decode_one` of the first instruction to test for `async_start`.
//!
//! Measured on a method the JIT declines (so the call stays interpreted),
//! against the same loop with the callee inlined as the floor. Release, before
//! this change: 317 ns per interpreted call. Debug, with the removed work
//! re-done per call behind an env var and thrown away: 2673 ns per call with
//! it, 1520 ns without -- so 1153 ns of the debug call, 43% of it, was this
//! recomputation. See `docs/refactor-findings.md`.
//!
//! The prepared form is the existing [`Instruction`](zun_il::Instruction) plus
//! cached facts. There is deliberately no second instruction encoding: the ZIL
//! opcode set has exactly one master table.

use crate::decoded::DecodedBody;
use crate::state::Interp;
use crate::RunError;
use std::rc::Rc;
use zun_il::Opcode;
use zun_module::{read_body, MethodBody};

/// The fixed facts of one method, computed on its first call.
pub(crate) struct PreparedMethod<'a> {
    /// The parsed body header: param/local counts, local kinds, handlers, code.
    /// Kept whole because the dispatch loop and every cold arm it calls already
    /// thread `&MethodBody`; owning it here is what removes the per-call parse.
    pub(crate) body: MethodBody<'a>,
    /// The body decoded once into indexable instructions.
    pub(crate) decoded: DecodedBody,
    /// The callee is a closure with a rest parameter (`<closure@..@rest>`), so
    /// a dynamic call packs its trailing arguments into an array. Was a string
    /// heap fetch plus a suffix compare on every non-adapted call.
    pub(crate) has_rest: bool,
    /// The body begins with `async_start`, so entering it starts a coroutine.
    pub(crate) starts_with_async_start: bool,
}

impl<'a> Interp<'a> {
    /// The prepared form of `method_rid`, built on first use.
    ///
    /// `rid` 0 is not a method; it underflows to `usize::MAX` here, misses the
    /// `Vec` and is rejected by the cold path, which keeps the hit path a bounds
    /// check and a refcount bump.
    #[inline]
    pub(crate) fn prepared(&self, method_rid: u32) -> Result<Rc<PreparedMethod<'a>>, RunError> {
        if let Some(Some(found)) = self
            .prepared
            .borrow()
            .get((method_rid as usize).wrapping_sub(1))
        {
            return Ok(found.clone());
        }
        self.prepare(method_rid)
    }

    /// Build and cache the prepared form. Cold: once per method.
    #[cold]
    fn prepare(&self, method_rid: u32) -> Result<Rc<PreparedMethod<'a>>, RunError> {
        // Copied out of the field so the parsed body borrows the module for `'a`
        // rather than for this `&self`.
        let module: &'a zun_module::Module = self.module;
        let index = (method_rid as usize)
            .checked_sub(1)
            .ok_or(RunError::BadToken)?;
        let method = module
            .tables
            .method_defs
            .get(index)
            .ok_or(RunError::BadToken)?;
        if method.body_offset == u32::MAX {
            return Err(RunError::BadToken);
        }
        let body = read_body(&module.code, method.body_offset)
            .map_err(|e| RunError::Malformed(e.to_string()))?;
        let decoded = DecodedBody::build(body.code);
        let prepared = Rc::new(PreparedMethod {
            has_rest: module.strings.get(method.name).ends_with("@rest>"),
            starts_with_async_start: decoded.first_opcode() == Some(Opcode::AsyncStart),
            decoded,
            body,
        });
        let mut table = self.prepared.borrow_mut();
        if table.len() <= index {
            table.resize_with(index + 1, || None);
        }
        table[index] = Some(prepared.clone());
        Ok(prepared)
    }

    /// Drop every prepared method.
    ///
    /// `new Function` links through [`zun_module::Module::link`], which clones
    /// the live module and appends to the clone, so after it `self.module` is a
    /// *different* module: the rids it added are absent from the table (they
    /// would otherwise read as no facts at all) and the entries already in it
    /// borrow the previous, leaked module. The previous module stays alive, so
    /// an `Rc` a running frame still holds remains valid; only the table is
    /// emptied, and it refills on the next call to each method.
    pub(crate) fn forget_prepared_methods(&self) {
        self.prepared.borrow_mut().clear();
    }
}
