//! The interpreter's runtime value model.
//!
//! Phase 1 is typed, so values are a small closed set: numbers (f64, as in JS),
//! booleans, strings, and a void/undefined marker for calls that return nothing.
//! This is the interpreter's own representation; the eventual object model and
//! GC heap (`zun_gc`) are separate concerns.

/// A runtime value.
#[derive(Debug, Clone)]
pub enum Value {
    /// An explicitly dynamic tagged value.
    Any(zun_core::Any),
    /// An integer, stored in an i64 with its exact kind (width + signedness).
    Int(i64, zun_il::NumKind),
    /// A float, stored in an f64 with its kind (`F32` values are kept rounded
    /// to single precision).
    Float(f64, zun_il::NumKind),
    /// A boolean.
    Bool(bool),
    /// An immutable string. `ZStr` keeps cloning a value cheap.
    Str(zun_core::ZStr),
    /// A reference to an object in the runtime [`Heap`](zun_gc::Heap). Reference
    /// semantics (shared, mutable) come from the shared raw pointer.
    Object(zun_gc::Obj),
    /// A callable method plus its optional captured environment.
    Function(zun_core::FunctionHandle),
    /// The absence of a value (a void call's result).
    Void,
    /// An explicit JavaScript `null` value.
    Null,
}

impl Value {
    /// Rewrite this value's managed references after a moving collection.
    ///
    /// The interpreter owns the actual frame storage, so callers must invoke
    /// this while execution is stopped and while the relocation map is valid.
    pub fn rewrite_managed_reference(&mut self, relocation: &zun_gc::RelocationMap) -> bool {
        match self {
            Value::Object(object) => {
                let old = object.addr() as usize;
                let new = relocation.relocate_address(old);
                if old == new {
                    false
                } else {
                    *object = unsafe { zun_gc::Obj::from_addr(new as *mut u64) };
                    true
                }
            }
            Value::Any(any) if any.as_object().is_some() => {
                let old = any.as_object().expect("object Any payload");
                let new = relocation.relocate_address(old);
                if old == new {
                    false
                } else {
                    *any = any.map_object_address(|_| new);
                    true
                }
            }
            Value::Function(handle) => {
                let Some(old) = handle.environment() else {
                    return false;
                };
                let new = relocation.relocate_address(old);
                if old == new {
                    false
                } else {
                    *handle = handle.relocate_environment(Some(new));
                    true
                }
            }
            _ => false,
        }
    }

    /// Rewrite every managed reference in an owned interpreter value slice.
    pub fn rewrite_managed_references(
        values: &mut [Value],
        relocation: &zun_gc::RelocationMap,
    ) -> usize {
        values
            .iter_mut()
            .map(|value| usize::from(value.rewrite_managed_reference(relocation)))
            .sum()
    }

    /// Box a typed value into the runtime's explicit dynamic representation.
    pub fn box_any(&self, heap: &mut zun_gc::Heap) -> Option<zun_core::Any> {
        match self {
            Value::Int(value, _) => Some(zun_core::Any::int(*value)),
            Value::Float(value, _) => Some(zun_core::Any::float(*value)),
            Value::Bool(value) => Some(zun_core::Any::bool(*value)),
            Value::Object(object) => Some(zun_core::Any::object(object.addr() as usize)),
            // Function values are kept out of Any so their environment stays
            // visible to precise managed-root handling.
            Value::Function(_) => None,
            Value::Str(value) => Some(zun_core::Any::string(heap.intern_string(value.clone()))),
            Value::Void => Some(zun_core::Any::void()),
            Value::Null => Some(zun_core::Any::null()),
            Value::Any(value) => Some(*value),
        }
    }

    /// Like [`Value::box_any`], but a callable is wrapped in a function cell (a
    /// dynamic object standing for it) so collections (`Set<fn>`, `Map` values)
    /// can hold it. Unboxing a cell yields the function again.
    pub fn box_any_cell(&self, heap: &mut zun_gc::Heap) -> Option<zun_core::Any> {
        match self {
            Value::Function(handle) => Some(zun_core::Any::object(
                heap.function_cell(*handle).addr() as usize,
            )),
            other => other.box_any(heap),
        }
    }

    /// Unbox a dynamic value, rejecting invalid tags or stale string handles.
    pub fn unbox_any(any: zun_core::Any, heap: &zun_gc::Heap) -> Option<Self> {
        match any.tag() {
            zun_core::AnyTag::Int => any
                .as_int()
                .map(|value| Value::Int(value, zun_il::NumKind::I64)),
            zun_core::AnyTag::Float => any
                .as_float()
                .map(|value| Value::Float(value, zun_il::NumKind::F64)),
            zun_core::AnyTag::Bool => any.as_bool().map(Value::Bool),
            zun_core::AnyTag::Object => {
                any.as_object()
                    .filter(|address| *address != 0)
                    .map(|address| {
                        let object = unsafe { zun_gc::Obj::from_addr(address as *mut u64) };
                        match heap.function_of_cell(object) {
                            Some(function) => Value::Function(function),
                            None => Value::Object(object),
                        }
                    })
            }
            zun_core::AnyTag::String => any
                .as_string()
                .and_then(|handle| heap.try_string(handle).cloned())
                .map(Value::Str),
            zun_core::AnyTag::Null => Some(Value::Null),
            zun_core::AnyTag::Void => Some(Value::Void),
            // An opaque class descriptor is an immediate carried as-is; it has
            // no primitive Value projection, so it stays wrapped as `Any`.
            zun_core::AnyTag::ClassDescriptor => Some(Value::Any(any)),
            // A Symbol value is an immediate (a `SymbolId`) carried as-is.
            zun_core::AnyTag::Symbol => Some(Value::Any(any)),
        }
    }

    /// Interpret the value as a number.
    ///
    /// A float is returned as is (the only arm on the hot path). Anything else
    /// goes through the ToNumber the typed arithmetic opcodes already use
    /// ([`crate::stack::to_number`]): the verifier and sema type the slot as a
    /// number, but an out-of-range typed-array read yields `Void` and a single
    /// `as any` can put a string there, and valid user code must not abort the
    /// engine. `Void` is NaN, matching `convert` in `stack.rs`.
    pub fn as_number(&self) -> f64 {
        match self {
            Value::Float(n, _) => *n,
            other => crate::stack::to_number(other),
        }
    }

    /// The float kind of a float value (defaults to F64 for non-floats).
    pub fn float_kind(&self) -> zun_il::NumKind {
        match self {
            Value::Float(_, k) => *k,
            _ => zun_il::NumKind::F64,
        }
    }

    /// Interpret the value as an integer (i64 container), or panic.
    pub fn as_int(&self) -> i64 {
        match self {
            Value::Int(n, _) => *n,
            other => panic!("expected int, found {other:?}"),
        }
    }

    /// The integer kind of an int value (defaults to I32 for non-ints).
    pub fn int_kind(&self) -> zun_il::NumKind {
        match self {
            Value::Int(_, k) => *k,
            _ => zun_il::NumKind::I32,
        }
    }

    /// Interpret the value as a boolean, or panic (see [`Value::as_number`]).
    pub fn as_bool(&self) -> bool {
        match self {
            Value::Bool(b) => *b,
            other => panic!("expected bool, found {other:?}"),
        }
    }

    /// Interpret the value as a string, or panic (see [`Value::as_number`]).
    pub fn as_str(&self) -> &str {
        match self {
            Value::Str(s) => s,
            other => panic!("expected string, found {other:?}"),
        }
    }

    /// Render the value the way `print` should show it.
    pub fn display(&self) -> String {
        match self {
            Value::Float(n, _) => format_number(*n),
            Value::Int(n, _) => n.to_string(),
            Value::Bool(b) => b.to_string(),
            Value::Str(s) => s.to_string(),
            Value::Object(_) => "[object]".to_string(),
            Value::Function(_) => "[function]".to_string(),
            Value::Void => "undefined".to_string(),
            Value::Null => "null".to_string(),
            Value::Any(_) => "[any]".to_string(),
        }
    }

    /// Interpret the value as an object reference, or panic (see
    /// [`Value::as_number`]).
    pub fn as_object(&self) -> zun_gc::Obj {
        match self {
            Value::Object(o) => *o,
            // A dynamic-get yields `Any`, so an object read back out of a
            // dynamic property (e.g. the nested object in `{ a: { b } }.a.b`)
            // arrives wrapped. Unwrap an object-tagged `Any` to its reference.
            Value::Any(any) => match any.as_object() {
                Some(address) => unsafe { zun_gc::Obj::from_addr(address as *mut u64) },
                None => panic!("expected object, found {self:?}"),
            },
            other => panic!("expected object, found {other:?}"),
        }
    }
}

/// The object a typed field access addresses, or `None` when the receiver is
/// not one.
///
/// `as_object` panics in that case, which aborted the engine on an ordinary
/// JS mistake: a class method reached with no receiver (`[x].map(inst.m)`,
/// where the callback's `thisArg` is `undefined`) reads `this.field` and node
/// answers `TypeError: Cannot read properties of undefined`. The caller turns
/// a `None` into that TypeError.
pub fn field_receiver(value: &Value) -> Option<zun_gc::Obj> {
    match value {
        Value::Object(object) => Some(*object),
        Value::Any(any) => any
            .as_object()
            .filter(|address| *address != 0)
            .map(|address| unsafe { zun_gc::Obj::from_addr(address as *mut u64) }),
        _ => None,
    }
}

/// Field value-type code for an object reference (beyond the `JitKind` codes).
pub const FIELD_OBJECT: u8 = 11;
/// Field value-type code for an array reference. Like [`FIELD_OBJECT`] it
/// holds a managed address in the slot, so it is traced, rewritten and
/// write-barriered as a reference (`JitKind::Array`).
pub const FIELD_ARRAY: u8 = 13;
/// Field value-type code for a string reference.
pub const FIELD_STRING: u8 = 12;
/// Field value-type code for a dynamically-typed (`any`) field. An `Any` is 16
/// bytes and does not fit the 8-byte field slot, so it is carried in the heap's
/// `any_fields` side table (box/unbox), keyed by owner address and slot. The
/// byte is appended after the existing kinds so stored kind bytes stay stable.
pub const FIELD_ANY: u8 = 14;

/// Read a field from an object, consulting the `any_fields` side table for
/// `FIELD_ANY` slots and the inline slot otherwise. An absent `any` field is
/// `undefined` (`Value::Void`); a stored `Any` is unboxed to its concrete value
/// (mirroring array-element reads).
/// Restore a static field value's exact numeric width after a round trip
/// through the `Any` store, which collapses every integer to `I64` and every
/// float to `F64`. The stored bits/value are unchanged; only the `NumKind` tag
/// is set back to the field's declared kind. Non-numeric values pass through.
pub fn retag_static_numeric(value: Value, kind: u8) -> Value {
    use zun_il::{JitKind, NumKind};
    match (value, JitKind::from_byte(kind)) {
        (Value::Int(bits, _), JitKind::Num(n)) if n.int_parts().is_some() => Value::Int(bits, n),
        (Value::Float(f, _), JitKind::Num(n @ (NumKind::F32 | NumKind::F64))) => Value::Float(f, n),
        (other, _) => other,
    }
}

pub fn load_field(kind: u8, obj: zun_gc::Obj, slot: usize, heap: &zun_gc::Heap) -> Value {
    if kind == FIELD_ANY {
        return match heap.load_any_field(obj, slot) {
            Some(any) => Value::unbox_any(any, heap).unwrap_or(Value::Void),
            None => Value::Void,
        };
    }
    decode_field(kind, obj.field(slot), heap)
}

/// Store a value into an object field, routing `FIELD_ANY` slots through the
/// `any_fields` side table (boxing the value to an `Any`) and other kinds
/// through the inline slot with the usual reference write-barrier.
pub fn store_field(
    kind: u8,
    obj: zun_gc::Obj,
    slot: usize,
    value: &Value,
    heap: &mut zun_gc::Heap,
) {
    if kind == FIELD_ANY {
        if let Some(any) = value.box_any_cell(heap) {
            heap.store_any_field(obj, slot, any);
        }
        return;
    }
    // A typed slot takes the value a dynamic carrier holds, not the carrier:
    // the dynamic store path (`instance_member_set`) already unboxes, while
    // this one did not, so a top-level `const` number reaching a class field
    // **aborted the engine** with `expected float, found Any(tag: Float)`
    // (issue #130). Unboxing here keeps the two store paths in step.
    let unboxed = match value {
        Value::Any(any) => zun_gc::with_current_heap(|h| Value::unbox_any(*any, h)),
        _ => None,
    };
    let value = unboxed.as_ref().unwrap_or(value);
    let raw = encode_field(kind, value, heap);
    // An array field is a managed reference too, so it needs the old-to-young
    // write barrier as much as an object field does.
    let is_reference = kind == FIELD_OBJECT || kind == FIELD_ARRAY;
    heap.store_field(obj, slot, raw, is_reference);
}

/// Decode a raw field slot into a [`Value`], given the field's value-type code
/// (from `FieldDef.kind`) and the heap (for string handles).
pub fn decode_field(kind: u8, slot: u64, heap: &zun_gc::Heap) -> Value {
    use zun_il::{JitKind, NumKind};
    match kind {
        // A zero slot is the null reference (a `C | null` field, or a default). It
        // must never become `Value::Object`: that would be an object at address 0.
        FIELD_OBJECT if slot == 0 => Value::Null,
        FIELD_OBJECT => Value::Object(unsafe { zun_gc::Obj::from_addr(slot as *mut u64) }),
        FIELD_STRING => Value::Str(heap.string(slot as u32).clone()),
        _ => match JitKind::from_byte(kind) {
            JitKind::Num(NumKind::F64) => Value::Float(f64::from_bits(slot), NumKind::F64),
            JitKind::Num(NumKind::F32) => {
                Value::Float(f32::from_bits(slot as u32) as f64, NumKind::F32)
            }
            JitKind::Num(n) => Value::Int(slot as i64, n),
            JitKind::Bool => Value::Bool(slot != 0),
            JitKind::Object | JitKind::Array if slot == 0 => Value::Null,
            JitKind::Object | JitKind::Array => {
                Value::Object(unsafe { zun_gc::Obj::from_addr(slot as *mut u64) })
            }
            JitKind::String => Value::Str(heap.string(slot as u32).clone()),
            // Function-typed fields are not stored inline (the compiler keeps
            // them off this path); the JIT uses `Function` only for transient
            // operands. Treated as void here for exhaustiveness/safety.
            JitKind::Function | JitKind::Other => Value::Void,
        },
    }
}

/// Encode a [`Value`] into a raw field slot for the field's value-type code,
/// interning strings into the heap as needed.
/// Whether storing `value` into a field of this `kind` has no representation.
///
/// A numeric or boolean field is a raw slot: `null` and `undefined` do not fit
/// in it, and `encode_field` used to reach `as_number` and **abort the
/// engine** -- `class U { age: number }` with `new U(null as any)` panicked at
/// `value.rs:157`. A reference field already has the null encoding, so this
/// only concerns the unboxed kinds.
///
/// Coercing instead (ToNumber: `null` to 0, `undefined` to NaN) was rejected
/// deliberately: node keeps the field `null`, so a coerced 0 would make
/// `v !== null` answer the opposite of node with no sign of it. Matching node
/// would mean widening the slot, which is a layout decision; failing loudly is
/// the honest behaviour until then.
pub fn unboxed_field_rejects(kind: u8, value: &Value) -> bool {
    use zun_il::JitKind;
    // A **string** slot rejects every non-string, not only `null`/`undefined`.
    // Its `_ => 0` fallback means intern id 0, so `class K { s: string }` with
    // `new (K as any)(7).s` answered the unrelated live string `"Math"` where
    // node answers `7` -- a silent wrong answer that also hands back another
    // value's bytes. Reachable from ordinary JS through `any`, and seen four
    // times in one conformance run before being traced to this line.
    let string_slot =
        kind == FIELD_STRING || matches!(JitKind::from_byte(kind), JitKind::String);
    if string_slot {
        return !matches!(value, Value::Str(_));
    }
    if !matches!(value, Value::Null | Value::Void) {
        return false;
    }
    // Only a *reference* field has a null encoding. A string field does not:
    // its `_ => 0` fallback meant intern id 0, so `class S { s: string }` with
    // `new S(null as any)` answered the unrelated string `"Math"` -- a silent
    // wrong answer that also leaks another value's bytes, the same signature as
    // the `Reflect.construct` typed-field hole.
    if kind == FIELD_OBJECT {
        return false;
    }
    if kind == FIELD_STRING {
        return true;
    }
    matches!(
        JitKind::from_byte(kind),
        JitKind::Num(_) | JitKind::Bool | JitKind::String
    )
}

pub fn encode_field(kind: u8, v: &Value, heap: &mut zun_gc::Heap) -> u64 {
    use zun_il::{JitKind, NumKind};
    match kind {
        // A `null`/`undefined` default (a class field typed as a reference
        // that its constructor assigns later) is the null reference.
        FIELD_OBJECT if matches!(v, Value::Null | Value::Void) => 0,
        FIELD_OBJECT => v.as_object().addr() as u64,
        FIELD_STRING => match v {
            Value::Str(s) => heap.intern_string(s.clone()) as u64,
            _ => 0,
        },
        _ => match JitKind::from_byte(kind) {
            JitKind::Num(NumKind::F64) => v.as_number().to_bits(),
            JitKind::Num(NumKind::F32) => (v.as_number() as f32).to_bits() as u64,
            JitKind::Num(_) => v.as_int() as u64,
            JitKind::Bool => matches!(v, Value::Bool(true)) as u64,
            JitKind::Object | JitKind::Array if matches!(v, Value::Null | Value::Void) => 0,
            JitKind::Object | JitKind::Array => v.as_object().addr() as u64,
            JitKind::String => match v {
                Value::Str(s) => heap.intern_string(s.clone()) as u64,
                _ => 0,
            },
            JitKind::Function | JitKind::Other => 0,
        },
    }
}

/// Wrap an i64 into the value range of `kind` (two's-complement for signed,
/// modular for unsigned), returning the canonical i64 representative.
pub fn wrap_int(v: i64, kind: zun_il::NumKind) -> i64 {
    let (bits, signed) = kind.int_parts().expect("int kind");
    if bits == 64 {
        return v;
    }
    let mask = (1i128 << bits) - 1;
    let m = (v as i128) & mask;
    if signed && (m & (1i128 << (bits - 1))) != 0 {
        (m - (1i128 << bits)) as i64
    } else {
        m as i64
    }
}

/// Round an f64 to `kind`'s precision (a no-op for F64, single-precision for F32).
pub fn round_float(v: f64, kind: zun_il::NumKind) -> f64 {
    match kind {
        zun_il::NumKind::F32 => v as f32 as f64,
        _ => v,
    }
}

/// Format a number using JS-like rules: integers print without a trailing `.0`.
fn format_number(n: f64) -> String {
    zun_natives::format_float(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    use zun_il::NumKind;

    #[test]
    fn integers_print_without_decimal() {
        assert_eq!(Value::Float(42.0, NumKind::F64).display(), "42");
        assert_eq!(Value::Int(-7, NumKind::I32).display(), "-7");
    }

    #[test]
    fn fractions_keep_their_decimal() {
        assert_eq!(Value::Float(3.5, NumKind::F64).display(), "3.5");
    }

    #[test]
    fn wrap_unsigned_and_signed() {
        assert_eq!(wrap_int(256, NumKind::U8), 0);
        assert_eq!(wrap_int(255, NumKind::U8), 255);
        assert_eq!(wrap_int(128, NumKind::I8), -128);
        assert_eq!(wrap_int(-1, NumKind::U8), 255);
    }

    #[test]
    fn other_values_display() {
        assert_eq!(Value::Bool(true).display(), "true");
        assert_eq!(Value::Str("hi".into()).display(), "hi");
        assert_eq!(Value::Void.display(), "undefined");
    }

    #[test]
    fn function_values_keep_their_handle_without_dynamic_boxing() {
        let value = Value::Function(zun_core::FunctionHandle::new(4, Some(0x2000)));
        assert_eq!(value.display(), "[function]");
        let mut heap = zun_gc::Heap::new();
        assert!(value.box_any(&mut heap).is_none());
    }

    #[test]
    fn any_box_and_unbox_roundtrip() {
        let mut heap = zun_gc::Heap::new();
        for value in [
            Value::Int(7, NumKind::I32),
            Value::Float(2.5, NumKind::F64),
            Value::Bool(true),
        ] {
            let any = value.box_any(&mut heap).expect("boxable");
            assert!(Value::unbox_any(any, &heap).is_some());
        }
        let value = Value::Str("hello".into());
        let any = value.box_any(&mut heap).expect("boxable");
        assert!(
            matches!(Value::unbox_any(any, &heap), Some(Value::Str(text)) if &*text == "hello")
        );
        let boxed = Value::Void.box_any(&mut heap).expect("void has an Any tag");
        assert!(matches!(Value::unbox_any(boxed, &heap), Some(Value::Void)));
    }

    #[test]
    fn interned_string_field_roundtrips_through_the_string_abi() {
        let mut heap = zun_gc::Heap::new();
        let value = Value::Str("zun".into());
        let slot = encode_field(FIELD_STRING, &value, &mut heap);
        assert!(matches!(
            decode_field(FIELD_STRING, slot, &heap),
            Value::Str(text) if &*text == "zun"
        ));
    }

    #[test]
    fn moving_collection_rewrites_owned_value_references() {
        let old = unsafe { zun_gc::Obj::from_addr(0x1000usize as *mut u64) };
        let new = unsafe { zun_gc::Obj::from_addr(0x2000usize as *mut u64) };
        let mut relocation = zun_gc::RelocationMap::new();
        relocation.insert(old, new);
        relocation.insert_addresses(0x3000, 0x4000);

        let mut values = vec![
            Value::Object(old),
            Value::Any(zun_core::Any::object(0x1000)),
            Value::Function(zun_core::FunctionHandle::new(7, Some(0x3000))),
            Value::Int(1, zun_il::NumKind::I32),
        ];
        assert_eq!(
            Value::rewrite_managed_references(&mut values, &relocation),
            3
        );
        assert!(matches!(values[0], Value::Object(object) if object.addr() as usize == 0x2000));
        assert!(matches!(values[1], Value::Any(any) if any.as_object() == Some(0x2000)));
        assert!(
            matches!(values[2], Value::Function(handle) if handle.environment() == Some(0x4000))
        );
        assert!(matches!(values[3], Value::Int(1, zun_il::NumKind::I32)));
    }
}

#[cfg(test)]
mod as_number_tests {
    use super::Value;

    #[test]
    fn a_non_float_reads_as_its_to_number_instead_of_panicking() {
        assert!(Value::Void.as_number().is_nan());
        assert!(Value::Str("abc".into()).as_number().is_nan());
        assert_eq!(Value::Str("8".into()).as_number(), 8.0);
        assert_eq!(Value::Null.as_number(), 0.0);
        assert_eq!(Value::Bool(true).as_number(), 1.0);
    }
}
