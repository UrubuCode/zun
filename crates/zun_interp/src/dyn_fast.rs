//! Inline fast paths for a named read or write of an own data property of a
//! plain object, ahead of the general `LoadDynamic` / `StoreDynamic` arms.
//!
//! The general arms answer a name by asking, in order, whether the receiver is
//! a function, a Proxy, a built-in iterator, a generator, a typed view, a
//! RegExp, a class descriptor, a primitive ... and only then consult the
//! object's own property table. For an own data property of a plain object the
//! table is the whole answer, so these paths ask it first and fall back to the
//! general arm for everything else -- an absent key, an accessor, a frozen or
//! non-writable key, an exotic receiver, a name some exotic receiver
//! intercepts. A fast path never answers differently from the general arm; it
//! only declines.
//!
//! Neither path runs managed code or allocates a managed object that a
//! collection could move, so neither needs the published activation the general
//! arm sets up for a getter, setter or `valueOf`.

use super::*;
use zun_il::Instruction;

/// The heap object a named access lands on when the receiver is a plain
/// object reference: a direct object, or an `any` carrying one. Typed class
/// instances (a non-zero type id) keep their declared members in a fixed
/// layout and resolve getters by name, so they stay on the general path.
fn plain_receiver(value: &Value) -> Option<zun_gc::Obj> {
    let object = match value {
        Value::Object(object) => *object,
        Value::Any(any) => {
            let address = any.as_object().filter(|address| *address != 0)?;
            // SAFETY: an `Any` object payload is the address of a live heap object.
            unsafe { zun_gc::Obj::from_addr(address as *mut u64) }
        }
        _ => return None,
    };
    (!object.has_typed_layout()).then_some(object)
}

/// Whether `name` may be answered from the property table alone. Some names
/// are intercepted by the receiver's kind before the table is consulted
/// (`length` of an array or `arguments`, `size` of a Map or Set, `next` of a
/// generator or iterator, `constructor`, the iterator-helper methods, an
/// integer index of a string wrapper), so they never take a fast path.
fn is_table_only_name(name: &str) -> bool {
    if name.as_bytes().first().is_none_or(u8::is_ascii_digit) {
        return false;
    }
    !matches!(
        name,
        "constructor"
            | "length"
            | "size"
            | "callee"
            | "next"
            | "return"
            | "throw"
            | "lastIndex"
            | "__proto__"
    ) && crate::collections::iterator_helpers::iter_helper_index(name).is_none()
}

impl Interp<'_> {
    /// `LoadDynamic` of an own data property of a plain object. Replaces the
    /// receiver on top of `stack` with the value and answers `true`, or
    /// touches nothing and answers `false`.
    pub(super) fn try_load_dynamic_fast(&self, stack: &mut [Value], instr: &Instruction) -> bool {
        let Ok(name) = self.dynamic_name(&instr.operand) else {
            return false;
        };
        let Some(top) = stack.last_mut() else {
            return false;
        };
        let Some(object) = plain_receiver(top) else {
            return false;
        };
        if !is_table_only_name(name) {
            return false;
        }
        match zun_gc::with_current_heap(|heap| heap.dynamic_plain_own(object, name)) {
            Some(any) => {
                *top = Value::Any(any);
                true
            }
            None => false,
        }
    }

    /// `StoreDynamic` of a non-function value over an existing own data
    /// property of a plain object. Leaves the stored value in place of the
    /// receiver and the value, as the general arm does, and answers `true`, or
    /// touches nothing and answers `false`.
    pub(super) fn try_store_dynamic_fast(&self, stack: &mut Vec<Value>, instr: &Instruction) -> bool {
        let Ok(name) = self.dynamic_name(&instr.operand) else {
            return false;
        };
        let [.., receiver, value] = stack.as_slice() else {
            return false;
        };
        if matches!(value, Value::Function(_)) {
            return false;
        }
        let Some(object) = plain_receiver(receiver) else {
            return false;
        };
        if !is_table_only_name(name) {
            return false;
        }
        let stored = zun_gc::with_current_heap_mut(|heap| {
            heap.dynamic_plain_store_existing(object, name, |heap| value.box_any(heap))
        });
        if !stored {
            return false;
        }
        let Some(value) = stack.pop() else {
            return false;
        };
        if let Some(slot) = stack.last_mut() {
            *slot = value;
        }
        true
    }
}

impl Interp<'_> {
    /// `stdyn.init`.
    #[inline(never)]
    pub(super) fn op_init_dynamic(
        &self,
        stack: &mut Vec<Value>,
        instr: &Instruction,
    ) -> Result<(), RunError> {
        let value = stack.pop().ok_or(RunError::BadToken)?;
        let object = stack.pop().as_ref().and_then(crate::collections::object);
        let object = object.ok_or(RunError::BadToken)?;
        Self::define_literal_entry(object, self.dynamic_name(&instr.operand)?, &value)?;
        stack.push(value);
        Ok(())
    }

    /// `{ name: value }`: an own property of the new object, whatever accessor
    /// of that name the object inherits or an earlier entry gave it.
    pub(super) fn define_literal_entry(
        object: zun_gc::Obj,
        name: &str,
        value: &Value,
    ) -> Result<(), RunError> {
        zun_gc::with_current_heap_mut(|heap| {
            if heap.dynamic_is_accessor(object, name) {
                heap.dynamic_delete(object, name);
            }
            if let Value::Function(handle) = value {
                heap.dynamic_set_function(object, name.to_owned(), *handle);
            } else {
                let any = value.box_any(heap).ok_or(RunError::BadToken)?;
                heap.dynamic_assign(object, name.to_owned(), any);
            }
            Ok(())
        })
    }

    /// `{ [key]: value }` for a key that is text. Any other key is converted,
    /// and stored, as an assignment does it; `false` leaves the stack as it was.
    #[inline(never)]
    pub(super) fn try_define_computed(stack: &mut Vec<Value>) -> Result<bool, RunError> {
        let [.., object, key, value] = stack.as_slice() else {
            return Err(RunError::BadToken);
        };
        let name = match key {
            Value::Str(name) => name.clone(),
            Value::Any(any) if any.as_string().is_some() => {
                match zun_gc::with_current_heap(|heap| Value::unbox_any(*any, heap)) {
                    Some(Value::Str(name)) => name,
                    _ => return Ok(false),
                }
            }
            _ => return Ok(false),
        };
        let Some(object) = crate::collections::object(object).filter(|_| &*name != "__proto__") else {
            return Ok(false);
        };
        let value = value.clone();
        Self::define_literal_entry(object, &name, &value)?;
        stack.truncate(stack.len() - 3);
        stack.push(value);
        Ok(true)
    }
}

/// The own-data-property read of [`Interp::try_load_dynamic_fast`], for a caller
/// that has no interpreter stack to run it on (compiled code's `lddyn`): the same
/// predicates over the same heap lookup, answering `None` for everything the
/// general arm owns. It allocates nothing and touches no interpreter state.
pub(super) fn lean_load(module: &zun_module::Module, name: u32, receiver: &Value) -> Option<Value> {
    let object = plain_receiver(receiver)?;
    let name = module.strings.get(zun_metadata::StringIndex(name));
    if !is_table_only_name(name) {
        return None;
    }
    zun_gc::with_current_heap(|heap| heap.dynamic_plain_own(object, name)).map(Value::Any)
}

/// The existing-own-data-property write of [`Interp::try_store_dynamic_fast`],
/// with the same relationship to it as [`lean_load`]. `true` means the store
/// happened and the stored value is the access's result.
pub(super) fn lean_store(
    module: &zun_module::Module,
    name: u32,
    receiver: &Value,
    value: &Value,
) -> bool {
    if matches!(value, Value::Function(_)) {
        return false;
    }
    let Some(object) = plain_receiver(receiver) else {
        return false;
    };
    let name = module.strings.get(zun_metadata::StringIndex(name));
    if !is_table_only_name(name) {
        return false;
    }
    zun_gc::with_current_heap_mut(|heap| {
        heap.dynamic_plain_store_existing(object, name, |heap| value.box_any(heap))
    })
}
