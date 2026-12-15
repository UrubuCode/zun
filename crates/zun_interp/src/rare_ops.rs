//! Rare opcode arms (throw/rethrow/cast/import) extracted from the Tier 0
//! dispatch loop. Each method mirrors exactly one `match instr.opcode` arm
//! from [`Interp::call_inner`].

use super::*;
use crate::throw_native_arm;
use zun_il::Instruction;

/// The error a failed `castclass` raises. Tier 0's arm and Tier 1's host entry
/// both read this one string, so the two tiers cannot word the error differently.
pub(crate) const CAST_CLASS_FAILURE: &str =
    "TypeError: Cannot access a private member on an object whose class did not declare it";

impl Interp<'_> {
    /// What `castclass <target_rid>` leaves for an already-unboxed `value`: the
    /// value itself when it is `null` or an instance of the class (or of a
    /// subclass), `None` when the cast fails. The one definition of the check,
    /// shared by Tier 0's arm and the JIT's cold path.
    pub(crate) fn cast_class_outcome(&self, value: Value, target_rid: u32) -> Option<Value> {
        match value {
            Value::Null => Some(Value::Null),
            Value::Object(object) if self.types.is_assignable(object.typedef_rid(), target_rid) => {
                Some(Value::Object(object))
            }
            _ => None,
        }
    }

    #[inline(always)]
    pub(super) fn op_throw(
        &mut self,
        stack: &mut Vec<Value>,
        pc: &mut usize,
        body: &zun_module::MethodBody<'_>,
        size: usize,
    ) -> Result<ArmFlow, RunError> {
        let exception = pop(stack)?;
        let throw_pc = *pc - size;
        let handler = body
            .handlers
            .iter()
            .filter(|handler| {
                handler.try_start as usize <= throw_pc && throw_pc < handler.try_end as usize
            })
            .filter(|handler| match handler.kind {
                zun_module::HandlerKind::Finally => true,
                zun_module::HandlerKind::Catch => match (handler.catch_type, &exception) {
                    (Some(token), Value::Object(object)) => {
                        self.types.is_assignable(object.typedef_rid(), token.rid())
                    }
                    (None, _) => true,
                    _ => false,
                },
            })
            .min_by_key(|handler| handler.try_end - handler.try_start);
        if let Some(handler) = handler {
            stack.clear();
            push(stack, exception);
            *pc = handler.handler_start as usize;
        } else {
            return Err(RunError::Thrown(exception));
        }
        Ok(ArmFlow::Next)
    }

    #[inline(always)]
    pub(super) fn op_rethrow(
        &mut self,
        stack: &mut Vec<Value>,
        pc: &mut usize,
        body: &zun_module::MethodBody<'_>,
        next: usize,
        size: usize,
    ) -> Result<ArmFlow, RunError> {
        let exception = pop(stack)?;
        if self.route_exception(body, stack, pc, next - size, &exception) {
            return Ok(ArmFlow::Continue);
        }
        Err(RunError::Thrown(exception))
    }

    #[inline(always)]
    pub(super) fn op_cast_class(
        &mut self,
        mut stack: &mut Vec<Value>,
        mut pc: &mut usize,
        body: &zun_module::MethodBody<'_>,
        instr: Instruction,
        next: usize,
        size: usize,
    ) -> Result<ArmFlow, RunError> {
        let token = match instr.operand {
            Operand::Token(token) if token.table() == Some(zun_metadata::TableKind::TypeDef) => {
                token
            }
            _ => return Err(RunError::BadToken),
        };
        let value = pop(stack)?;
        let value = if let Value::Any(any) = value {
            zun_gc::with_current_heap(|heap| value::Value::unbox_any(any, heap))
                .ok_or(RunError::BadToken)?
        } else {
            value
        };
        match self.cast_class_outcome(value, token.rid()) {
            Some(cast) => push(stack, cast),
            // A receiver of the wrong class (a private-brand
            // mismatch, or a bad downcast) is a catchable TypeError.
            None => {
                throw_native_arm!(self, body, stack, pc, next - size, CAST_CLASS_FAILURE.to_string());
            }
        }
        Ok(ArmFlow::Next)
    }

    #[inline(always)]
    pub(super) fn op_import_dynamic(
        &mut self,
        stack: &mut Vec<Value>,
    ) -> Result<ArmFlow, RunError> {
        let specifier = match pop(stack)? {
            Value::Str(specifier) => specifier,
            _ => return Err(RunError::BadToken),
        };
        let promise = namespace::zun_dynamic_import(self.loader, &specifier)?;
        // The heap only marks the promise: what waits for it is told here.
        let Value::Object(object) = promise else {
            return Err(RunError::BadToken);
        };
        if zun_gc::with_current_heap(|heap| heap.promise_error(object).is_some()) {
            let message = format!("Cannot find module '{specifier}'");
            let error = self.make_error_value("Error", &message);
            let rejected = zun_gc::with_current_heap_mut(|heap| heap.alloc_promise());
            if let Some(Value::Object(error)) = error {
                zun_gc::with_current_heap_mut(|heap| {
                    let code = zun_core::Any::string(heap.intern_string("ERR_MODULE_NOT_FOUND"));
                    heap.ensure_instance_bag(error);
                    heap.dynamic_set(error, "code".to_owned(), code);
                });
                let reason = zun_core::Any::object(error.addr() as usize);
                self.settle_promise_reject_value(rejected, reason, message);
            } else {
                // A module compiled without the prelude has no `Error`.
                self.settle_promise_reject(rejected, message);
            }
            push(stack, Value::Object(rejected));
            return Ok(ArmFlow::Next);
        }
        push(stack, promise);
        Ok(ArmFlow::Next)
    }
}
