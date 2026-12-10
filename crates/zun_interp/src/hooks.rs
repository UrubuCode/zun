use super::Value;

pub trait CallHook {
    fn try_call(&self, method_rid: u32, args: &[Value]) -> Option<Value>;

    /// A thrown exception left pending by the most recent [`Self::try_call`]
    /// whose compiled body unwound (e.g. a JIT method that propagated a throw
    /// out of a bridged call). The interpreter consults this right after a
    /// successful `try_call` and, if `Some`, routes it as a thrown value instead
    /// of using the returned result. The default has no pending channel.
    fn take_pending_exception(&self) -> Option<Value> {
        None
    }

    /// An uncatchable run error left pending by the most recent compiled call or
    /// loop (Tier 0 would have failed the run at that point, for instance an
    /// `unbox.any; conv` of a `true`). Consulted before [`Self::take_pending_exception`];
    /// if `Some`, the interpreter fails the run with it instead of using the result.
    fn take_pending_fault(&self) -> Option<super::RunError> {
        None
    }

    /// Try a host-provided external call identified by module and export.
    /// Returning `None` preserves the ordinary module-loader path.
    fn try_call_external(
        &self,
        _module: &str,
        _name: &str,
        _args: &[Value],
    ) -> Option<Result<Value, super::RunError>> {
        None
    }

    /// Typed variant used by native hosts. The default preserves compatibility
    /// with hooks that only need the module/export name and runtime values.
    fn try_call_external_typed(
        &self,
        module: &str,
        name: &str,
        _signature: &[u8],
        args: &[Value],
    ) -> Option<Result<Value, super::RunError>> {
        self.try_call_external(module, name, args)
    }

    /// Append managed references retained by a tiering backend to the
    /// interpreter's precise root set.
    fn append_roots(&self, _roots: &mut Vec<zun_gc::Obj>) {}

    /// Append the string-table handles retained by a tiering backend to the
    /// string sweep's roots.
    fn append_string_roots(&self, _out: &mut Vec<u32>) {}

    /// Rewrite managed references retained by deferred tiering state after a
    /// compacting collection. Implementations that retain no managed
    /// references can keep the default no-op.
    fn rewrite_managed_roots(&self, _relocation: &zun_gc::RelocationMap) {}

    fn on_backedge(&self, _method_rid: u32, _target_pc: usize) {}

    /// Try to run the remaining iterations of the loop headed at `header_pc`
    /// natively (loop on-stack replacement). On success the loop has run,
    /// `locals` has been OVERWRITTEN in place with the post-loop values, and
    /// `Some(resume_pc)` (an IL byte offset) is returned; the interpreter
    /// continues from there. Only valid to call when the operand stack is empty.
    /// `Some(usize::MAX)` is not a pc: the loop left by throwing, and the
    /// exception is available from [`CallHook::take_pending_exception`].
    ///
    /// `stack` is the interpreter's operand stack for this frame. Contract: it is
    /// EMPTY on entry. On `Some(pc)` it is either still empty (a normal loop exit,
    /// or `usize::MAX`) or holds the operand stack the interpreter needs at `pc`,
    /// bottom-first (a deoptimisation: native code could not continue and asks the
    /// interpreter to re-execute the instruction at `pc`). Implementations must
    /// push only AFTER the native call has returned: while the frame is parked the
    /// stack is not part of the roots handed to a nested collection.
    /// The default returns `None`, which keeps the interpreter looping.
    fn try_loop_osr(
        &self,
        _method_rid: u32,
        _header_pc: usize,
        _locals: &mut [Value],
        _stack: &mut Vec<Value>,
    ) -> Option<usize> {
        None
    }

    /// Whether the loop headed at `header_pc` is already known never to run
    /// natively, so [`CallHook::try_loop_osr`] would answer `None` without
    /// doing anything. Lets the interpreter skip the setup it does for an OSR
    /// attempt on every back-edge of such a loop. The default knows nothing.
    fn osr_loop_declined(&self, _method_rid: u32, _header_pc: usize) -> bool {
        false
    }
}
