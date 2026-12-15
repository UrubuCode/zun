//! The shared fast path for a call through a plain function value.
//!
//! A call through a function value used to pay a pile of small fixed costs
//! before it reached the callee: two `Vec`s for the arguments, two heap
//! borrows to unbox the callee, a proxy probe, a constructor probe, a
//! `@this` name fetch, a full body read to learn the arity, a rest-signature
//! blob lookup and a hash lookup for `yield`. For a callee that is a plain
//! function none of those can change the outcome, and the per-method facts
//! among them are cached in [`crate::prepared::PreparedMethod`].
//!
//! The path does not replicate the call: it builds the argument vector once
//! and hands it to the same `dispatch_outcome` -> `call_inner` route the
//! general path ends in, so `CALL_ARGC_*`, rest packing and `any` coercion stay
//! in one place. It declines (returns `None`) instead of guessing whenever the
//! callee is not provably plain; see [`Interp::plain_callee`].

use super::*;

/// How many calls took the fast path on this thread, so a test can tell a call
/// that took it from one that was merely answered correctly.
#[cfg(test)]
thread_local! {
    pub(crate) static TAKEN: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl Interp<'_> {
    /// Peek the callee of a `call.indirect` of `argument_count` arguments and,
    /// when it is a plain function whose arity equals the call's argument
    /// count, take it: pop the arguments and the callee, prepend the closure
    /// environment, and dispatch. `None` leaves the stack untouched for the
    /// general path.
    ///
    /// The arity must match exactly. A call that omits an argument keeps the
    /// `null` sentinel (typed) or `undefined` (dynamic) its prologue tests
    /// for only on the general path, and a surplus argument is adapted there;
    /// the fast path never pads or truncates.
    #[allow(clippy::too_many_arguments)]
    #[inline(always)]
    pub(super) fn op_call_indirect_plain(
        &mut self,
        stack: &mut Vec<Value>,
        pc: &mut usize,
        locals: &mut Vec<Value>,
        body: &zun_module::MethodBody<'_>,
        token: zun_metadata::Token,
        argument_count: usize,
        next: usize,
        size: usize,
        method_rid: u32,
        parent: Option<&RootLink>,
    ) -> Option<Result<ArmFlow, RunError>> {
        if !self.fast_indirect {
            return None;
        }
        let at = stack.len().checked_sub(argument_count + 1)?;
        let Value::Function(handle) = stack[at] else {
            return None;
        };
        // A concrete token is a monomorphism assertion the general path
        // enforces (and reports); leave a mismatch to it.
        if token.rid() != 0 && handle.method_rid() != token.rid() {
            return None;
        }
        let callee = self.plain_callee(handle)?;
        let hidden = usize::from(handle.environment().is_some());
        if callee.body.param_count as usize != argument_count + hidden {
            return None;
        }
        drop(callee);
        #[cfg(test)]
        TAKEN.with(|taken| taken.set(taken.get() + 1));

        let mut call_args = Vec::with_capacity(argument_count + hidden);
        if let Some(address) = handle.environment() {
            // SAFETY: a closure handle's environment is a live managed object.
            call_args.push(Value::Object(unsafe {
                zun_gc::Obj::from_addr(address as *mut u64)
            }));
        }
        call_args.extend(stack.drain(at + 1..));
        stack.pop();
        let link = RootLink {
            stack: std::ptr::from_mut(stack.as_mut_slice()),
            locals: std::ptr::from_mut(locals.as_mut_slice()),
            parent,
            marks: Default::default(),
        };
        let result = match self.dispatch_outcome(handle.method_rid(), call_args, Some(&link)) {
            ExecutionOutcome::Complete(value) => value,
            ExecutionOutcome::Thrown(exception) => {
                if self.route_exception(body, stack, pc, next - size, &exception) {
                    return Some(Ok(ArmFlow::Continue));
                }
                return Some(Err(RunError::Thrown(exception)));
            }
            ExecutionOutcome::Fault(error) => return Some(Err(error)),
            ExecutionOutcome::Suspended(frame) => {
                return Some(Err(self.propagate_suspended(
                    frame,
                    ExecutionFrame::snapshot(method_rid, *pc, stack, locals),
                )));
            }
        };
        push(stack, result);
        Some(Ok(ArmFlow::Next))
    }
}
