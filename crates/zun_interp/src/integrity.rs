//! Strict-mode integrity checks for arrays and dynamic objects.
//!
//! ES modules are strict, so a refused store/delete/mutation throws a
//! `TypeError` instead of failing silently. Natives report the failure as
//! `RunError::Native("TypeError: ...")`, which the call sites turn into a
//! catchable thrown error object.

use super::collections::object;
use super::errors::RunError;
use super::value::Value;
use super::Interp;

/// What a mutator needs from an array.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum ArrayOp {
    /// Grows the array (push/unshift/insert): refused once non-extensible.
    Add,
    /// Shrinks the array (pop/shift/delete): refused once sealed.
    Remove,
    /// Overwrites existing elements (sort/reverse/index store): refused once frozen.
    Write,
}

/// Array integrity levels (see `ArrayStorage::integrity`).
pub(crate) const LEVEL_NON_EXTENSIBLE: u8 = 1;
pub(crate) const LEVEL_SEALED: u8 = 2;
pub(crate) const LEVEL_FROZEN: u8 = 3;

/// The `TypeError` a refused write to an existing property reports.
///
/// One spelling for every store path. Node names the receiver's constructor
/// here (`#<F>` for an instance of `F`); the engine says `#<Object>`
/// everywhere, so this keeps the routes in step rather than fixing one of them.
pub(crate) fn read_only_store_message(name: &str) -> String {
    format!("TypeError: Cannot assign to read only property '{name}' of object '#<Object>'")
}

/// Why a plain assignment to the named (non-index) own property `name` of
/// `object` is refused, as the `TypeError` message, or `None` when the store
/// may proceed. One answer for every store path (`o.k = v`, `o[k] = v`, a
/// data or a function value): an accessor without a setter, a read-only
/// property, or a new key on a non-extensible, sealed or frozen object. An
/// array carries its integrity level outside its property table, so its level
/// is consulted too.
pub(crate) fn named_store_refusal(
    heap: &zun_gc::Heap,
    object: zun_gc::Obj,
    name: &str,
) -> Option<String> {
    if heap.dynamic_is_accessor(object, name) {
        return heap.dynamic_accessor_setter(object, name).is_none().then(|| {
            format!("TypeError: Cannot set property {name} of #<Object> which has only a getter")
        });
    }
    let exists = heap.dynamic_has_own(object, name);
    let level = if heap.array_len(object).is_some() {
        heap.array_integrity(object)
    } else {
        0
    };
    let refused = !heap.dynamic_can_set(object, name)
        || if exists {
            level >= LEVEL_FROZEN
        } else {
            level >= LEVEL_NON_EXTENSIBLE
        };
    if !refused {
        return None;
    }
    Some(if exists {
        read_only_store_message(name)
    } else {
        format!("TypeError: Cannot add property {name}, object is not extensible")
    })
}

/// Give `object` a property table when it has none, so an own property or an
/// integrity level can be recorded on it: a typed class instance keeps its
/// declared fields in the fixed layout and gains an expando table; a Map, Set,
/// RegExp ... gains a plain one. An array is left alone (its elements and its
/// integrity level live in the array storage; it gains a table on its first
/// named store).
pub(crate) fn ensure_property_table(heap: &mut zun_gc::Heap, object: zun_gc::Obj) {
    if heap.is_dynamic_object(object)
        || heap.array_len(object).is_some()
        || heap.proxy_target(object).is_some()
    {
        return;
    }
    if object.has_typed_layout() {
        heap.ensure_instance_bag(object);
    } else {
        heap.ensure_dynamic_entry(object);
    }
}

/// The `TypeError` message when `level` forbids `op`, or `None` if allowed.
pub(crate) fn array_refusal(level: u8, op: ArrayOp) -> Option<&'static str> {
    match op {
        ArrayOp::Add if level >= LEVEL_NON_EXTENSIBLE => {
            Some("TypeError: Cannot add property, object is not extensible")
        }
        ArrayOp::Remove if level >= LEVEL_SEALED => {
            Some("TypeError: Cannot delete property of [object Array]")
        }
        ArrayOp::Write if level >= LEVEL_FROZEN => {
            Some("TypeError: Cannot assign to read only property of object '[object Array]'")
        }
        _ => None,
    }
}

/// The `TypeError` of a refused store to a non-writable array `length`.
pub(crate) const LENGTH_READ_ONLY: &str =
    "TypeError: Cannot assign to read only property 'length' of object '[object Array]'";

/// The `TypeError` message of a refused element write.
pub(crate) fn element_refusal_message(refusal: zun_core::ElementRefusal) -> &'static str {
    let (level, op) = match refusal {
        zun_core::ElementRefusal::ReadOnly => (LEVEL_FROZEN, ArrayOp::Write),
        zun_core::ElementRefusal::NotExtensible => (LEVEL_NON_EXTENSIBLE, ArrayOp::Add),
    };
    array_refusal(level, op).unwrap_or(LENGTH_READ_ONLY)
}

impl Interp<'_> {
    /// Refuse a `[[Set]]` of element `index`: a non-writable element
    /// (§10.1.9.2 step 2.a), or an index the array cannot take (§10.4.2.1
    /// step 3.b). One table lookup.
    pub(crate) fn guard_element_write(
        &self,
        array: zun_gc::Obj,
        index: usize,
    ) -> Result<(), RunError> {
        match zun_gc::with_current_heap(|heap| heap.array_write_refusal(array, index)) {
            Some(refusal) => Err(RunError::Native(element_refusal_message(refusal).into())),
            None => Ok(()),
        }
    }

    /// Refuse an append: the array is non-extensible, or its `length` is
    /// non-writable.
    pub(crate) fn guard_array_append(&self, array: zun_gc::Obj) -> Result<(), RunError> {
        let (level, length_writable, _) =
            zun_gc::with_current_heap(|heap| heap.array_guard_state(array));
        if let Some(message) = array_refusal(level, ArrayOp::Add) {
            return Err(RunError::Native(message.into()));
        }
        if !length_writable {
            return Err(RunError::Native(LENGTH_READ_ONLY.into()));
        }
        Ok(())
    }

    /// Refuse a `pop` of a non-empty array: it deletes the last index and then
    /// sets `length` (§23.1.3.22).
    pub(crate) fn guard_array_pop(&self, array: zun_gc::Obj) -> Result<(), RunError> {
        let refusal = zun_gc::with_current_heap(|heap| {
            let (level, length_writable, has_attributes) = heap.array_guard_state(array);
            if let Some(message) = array_refusal(level, ArrayOp::Remove) {
                return Some(message);
            }
            if has_attributes {
                let last = heap.array_len(array).unwrap_or(0).saturating_sub(1);
                if heap.array_index_is_pinned(array, last) {
                    return array_refusal(LEVEL_SEALED, ArrayOp::Remove);
                }
            }
            (!length_writable).then_some(LENGTH_READ_ONLY)
        });
        match refusal {
            Some(message) => Err(RunError::Native(message.into())),
            None => Ok(()),
        }
    }

    /// Refuse (with a `TypeError`) a mutation `op` on `array` when its
    /// integrity level forbids it. Non-arrays pass.
    pub(crate) fn guard_array(&self, array: zun_gc::Obj, op: ArrayOp) -> Result<(), RunError> {
        let level = zun_gc::with_current_heap(|heap| heap.array_integrity(array));
        match array_refusal(level, op) {
            Some(message) => Err(RunError::Native(message.into())),
            None => Ok(()),
        }
    }

    /// Pre-dispatch guard for the array mutator natives, keyed by native name.
    pub(crate) fn guard_array_native(&self, name: &str, args: &[Value]) -> Result<(), RunError> {
        let ops: &[ArrayOp] = match name {
            "arrayShift" | "arraySplice" => &[ArrayOp::Remove],
            "arrayUnshift" => &[ArrayOp::Add],
            "arraySpliceInsert" => &[ArrayOp::Add, ArrayOp::Remove],
            "arraySortBy" | "arraySortDefault" | "arrayReverse" => &[ArrayOp::Write],
            _ => return Ok(()),
        };
        let Some(array) = args.first().and_then(object) else {
            return Ok(());
        };
        let (level, length_writable, has_attributes) =
            zun_gc::with_current_heap(|heap| heap.array_guard_state(array));
        if level == 0 && length_writable && !has_attributes {
            return Ok(());
        }
        // Each of these ends by setting `length`, or changes it.
        if !length_writable && !matches!(name, "arraySortBy" | "arraySortDefault" | "arrayReverse")
        {
            return Err(RunError::Native(LENGTH_READ_ONLY.into()));
        }
        // They move values between indices, so a non-writable element stops
        // them. Coarser than the specification, which throws only on reaching
        // that index.
        if has_attributes {
            let (read_only, last_pinned) = zun_gc::with_current_heap(|heap| {
                let read_only = heap
                    .array_present_indices(array)
                    .unwrap_or_default()
                    .into_iter()
                    .any(|index| {
                        heap.array_element_attributes(array, index) & zun_core::ELEMENT_READ_ONLY
                            != 0
                    });
                let last = heap.array_len(array).unwrap_or(0).saturating_sub(1);
                (read_only, heap.array_index_is_pinned(array, last))
            });
            if read_only {
                return Err(RunError::Native(
                    element_refusal_message(zun_core::ElementRefusal::ReadOnly).into(),
                ));
            }
            if last_pinned && name == "arrayShift" {
                return Err(RunError::Native(
                    "TypeError: Cannot delete property of [object Array]".into(),
                ));
            }
        }
        let length = zun_gc::with_current_heap(|heap| heap.array_len(array)).unwrap_or(0);
        if name == "arraySpliceInsert" {
            // Only the halves that actually do something are refused.
            let inserts = args
                .get(3)
                .and_then(object)
                .and_then(|items| zun_gc::with_current_heap(|heap| heap.array_len(items)))
                .unwrap_or(0);
            let start = match args.get(1) {
                Some(Value::Int(value, _)) => *value as usize,
                _ => 0,
            };
            if inserts > 0 {
                if let Some(message) = array_refusal(level, ArrayOp::Add) {
                    return Err(RunError::Native(message.into()));
                }
            }
            if start < length {
                if let Some(message) = array_refusal(level, ArrayOp::Remove) {
                    return Err(RunError::Native(message.into()));
                }
            }
            return Ok(());
        }
        for op in ops {
            if *op == ArrayOp::Remove && length == 0 {
                continue;
            }
            if let Some(message) = array_refusal(level, *op) {
                return Err(RunError::Native(message.into()));
            }
        }
        Ok(())
    }
}
