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
            // A callable has no tag: a function cell, a heap object that keeps
            // its environment alive, stands for it. Unboxing yields it again.
            Value::Function(handle) => {
                Some(zun_core::Any::object(heap.function_cell(*handle).addr() as usize))
            }
            Value::Str(value) => Some(zun_core::Any::string(heap.intern_string(value.clone()))),
            Value::Void => Some(zun_core::Any::void()),
            Value::Null => Some(zun_core::Any::null()),
            Value::Any(value) => Some(*value),
        }
    }

    /// [`Value::box_any`], at the places that were written to expect a callable.
    pub fn box_any_cell(&self, heap: &mut zun_gc::Heap) -> Option<zun_core::Any> {
        self.box_any(heap)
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

    /// Interpret the value as an integer (i64 container).
    ///
    /// Total, for the same reason [`Value::as_number`] is: the verifier types
    /// these operands as integers, but a single `as any` can put a string or a
    /// `null` there and valid user code must not abort the engine. The
    /// conversion is JS `ToInteger` on [`Value::as_number`] (NaN is 0, a
    /// fraction truncates towards zero) and saturates at the i64 ends, since
    /// `as i64` on an out-of-range float is already saturating.
    pub fn as_int(&self) -> i64 {
        match self {
            Value::Int(n, _) => *n,
            other => {
                let n = other.as_number();
                if n.is_nan() {
                    0
                } else {
                    n.trunc() as i64
                }
            }
        }
    }

    /// The integer kind of an int value (defaults to I32 for non-ints).
    pub fn int_kind(&self) -> zun_il::NumKind {
        match self {
            Value::Int(_, k) => *k,
            _ => zun_il::NumKind::I32,
        }
    }

    // `as_bool` and `as_str` used to sit here and panic on a value shape
    // ordinary code can produce. They had **no caller** in the workspace
    // (every `as_bool()` / `as_str()` hit is `Any::as_bool` or `ZStr::as_str`),
    // so they were two reachable-looking aborts guarding nothing and are gone.
    // Boolean and string operands go through `stack.rs` (`convert`, `to_number`)
    // or `collections::unbox_arg`, which are already total.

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

    /// Interpret the value as an object reference, or panic.
    ///
    /// **Not total, and it cannot be**: a reference has no in-band absent
    /// value, so there is nothing to answer for `null`. Every arm that takes a
    /// reference out of a typed slot therefore goes through
    /// [`field_receiver`] and reports a `None` as node's `TypeError`; this
    /// accessor is for operands a preceding check has already settled as an
    /// object (an awaited promise, a compiler-built rest array).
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

/// The object a typed member access addresses, or `None` when the receiver is
/// not one. The total form of [`Value::as_object`], used by the field arms and
/// by every array arm (a reference slot decodes absence as `Value::Null`, so
/// `t.xs.length` on an unassigned `xs` arrives here).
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
///
/// Defined by the format crate beside `JitKind::to_byte`, which leaves 14
/// unassigned for it, and re-exported here because this is where readers of a
/// field kind byte look for it.
pub use zun_il::FIELD_ANY;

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

/// Read a field the way a **by-name** (dynamic) access sees it: the foreign
/// value a store the slot could not represent recorded, while the slot still
/// holds that store's coercion, and [`load_field`] otherwise.
///
/// **The one place that decides it**, the way [`slot_fit`] is the one place
/// that decides a store. Every by-name consumer goes through here --
/// `instance_member_get`, the own-entries reflection behind `Object.keys` and
/// `JSON.stringify`, the structured clone, the namespace mirror, a decorator's
/// `access.get`, the thrown-error text -- so one typed slot never answers two
/// different things to two reflective readers.
///
/// Tier 0's typed `LoadField` deliberately does **not** come here. A compiled
/// typed read cannot: the loaded SSA value has a static kind and there is no
/// general deopt, so consulting the record in Tier 0 alone would break the
/// interp/JIT equivalence invariant. The typed read yields the coercion in both
/// tiers; that is the commitment a typed slot makes.
///
/// The record is validated against the slot rather than invalidated by the
/// store that supersedes it. That is what lets a JIT-compiled typed store stay
/// a raw store: it writes the slot, the slot no longer holds the coercion, and
/// the record is stale on the next read. The residual is a later typed store of
/// *exactly* the coerced value (`u.age = 0` after a foreign `null`), which
/// leaves the record live; node answers the new value there.
pub fn load_field_by_name(kind: u8, obj: zun_gc::Obj, slot: usize, heap: &zun_gc::Heap) -> Value {
    if kind != FIELD_ANY {
        if let Some(foreign) = heap
            .load_any_field(obj, slot)
            .and_then(|record| Value::unbox_any(record, heap))
            // A record is always one of these two, because they are the only
            // values a slot answers `NoRepresentation` for. Checked rather than
            // assumed: this is a shared table, and a row that is not a record
            // must fall through to the slot, not be handed out as one.
            .filter(|foreign| matches!(foreign, Value::Null | Value::Void))
        {
            if let Some(coerced) = foreign_slot_coercion(kind, &foreign) {
                if slot_holds_coercion(obj.field(slot), &coerced, heap) {
                    return foreign;
                }
            }
        }
    }
    load_field(kind, obj, slot, heap)
}

/// Whether the raw slot still holds `coerced`, the coercion a recorded foreign
/// store wrote into it.
///
/// Compared on the slot's own representation, not on [`Value`] equality: the
/// coercion of `undefined` into a float slot is NaN, which is never equal to
/// itself, and a string slot holds an intern handle whose text has to be read
/// back. `false` for anything else, which is every kind that cannot hold a
/// record in the first place.
///
/// The field kind is not a parameter: the coerced value carries it (the
/// coercion for an `f32` slot is tagged `F32`).
fn slot_holds_coercion(raw: u64, coerced: &Value, heap: &zun_gc::Heap) -> bool {
    match coerced {
        Value::Float(f, zun_il::NumKind::F32) => raw == u64::from((*f as f32).to_bits()),
        Value::Float(f, _) => raw == f.to_bits(),
        Value::Bool(b) => (raw != 0) == *b,
        Value::Str(text) => {
            heap.try_string(raw as u32).map(zun_core::ZStr::as_str) == Some(text.as_str())
        }
        _ => false,
    }
}

/// The value a typed slot of `kind` holds after a store it has no
/// representation for: the kind's own coercion of the foreign value.
///
/// Total over what reaches it. [`SlotFit::NoRepresentation`] is answered for
/// `null` and `undefined` and for nothing else, so the arms below are the
/// ECMAScript conversions of those two: ToNumber (`null` is 0, `undefined` is
/// NaN), ToBoolean (both false) and ToString (`"null"`, `"undefined"` -- which
/// is what node's `+` sees, and the reason the slot must not keep
/// [`encode_field`]'s `_ => 0`, an intern handle naming some unrelated string).
///
/// `None` for a kind that refuses instead: the machine integers, whose exact
/// width and arithmetic the whole program depends on.
pub fn foreign_slot_coercion(kind: u8, value: &Value) -> Option<Value> {
    use zun_il::{JitKind, NumKind};
    debug_assert!(
        matches!(value, Value::Null | Value::Void),
        "only `null`/`undefined` answer `SlotFit::NoRepresentation`"
    );
    match JitKind::from_byte(kind) {
        JitKind::Num(k @ (NumKind::F32 | NumKind::F64)) => {
            Some(Value::Float(round_float(value.as_number(), k), k))
        }
        JitKind::Bool => Some(Value::Bool(false)),
        // `FIELD_STRING` is `JitKind::String`'s byte, so this covers both.
        JitKind::String => {
            let text = value.display();
            Some(Value::Str(text.as_str().into()))
        }
        // An integer kind refuses. The reference kinds, a function slot and
        // `Other` never reach here: they admit `null`/`undefined` outright.
        JitKind::Num(_) | JitKind::Object | JitKind::Array | JitKind::Function | JitKind::Other => {
            None
        }
    }
}

/// Whether a typed slot refuses `value` outright -- the `TypeError` every store
/// route reports.
///
/// The complement of what [`store_field`] writes: a value the slot coerces and
/// records answers `false` here. [`SlotFit`] on its own is no longer the
/// predicate a pre-checking call site wants, because `NoRepresentation` is a
/// refusal for the integer kinds alone.
pub fn slot_refuses(kind: u8, value: &Value, heap: &zun_gc::Heap) -> bool {
    match slot_fit(kind, value, heap) {
        SlotFit::Fits => false,
        SlotFit::WrongType => true,
        // Whether the kind coerces does not depend on which of the two nullish
        // values it was offered, so the probe may name either.
        SlotFit::NoRepresentation => foreign_slot_coercion(kind, &Value::Null).is_none(),
    }
}

/// Store a value into an object field, routing `FIELD_ANY` slots through the
/// `any_fields` side table (boxing the value to an `Any`) and other kinds
/// through the inline slot with the usual reference write-barrier.
///
/// Returns whether the slot took the value. A slot that cannot represent it
/// ([`slot_fit`]) is left untouched, so **no store aborts the engine**: every
/// caller either reports the refusal as a `TypeError` or leaves the slot at its
/// previous value. The predicate used to live at three of the ten call sites,
/// and reaching any of the other seven with a wrong-typed value panicked in
/// `as_int` / `as_object`.
#[must_use]
pub fn store_field(
    kind: u8,
    obj: zun_gc::Obj,
    slot: usize,
    value: &Value,
    heap: &mut zun_gc::Heap,
) -> bool {
    if kind == FIELD_ANY {
        if let Some(any) = value.box_any_cell(heap) {
            heap.store_any_field(obj, slot, any);
        }
        return true;
    }
    // A typed slot takes the value a dynamic carrier holds, not the carrier:
    // the dynamic store path (`instance_member_set`) already unboxes, while
    // this one did not, so a top-level `const` number reaching a class field
    // **aborted the engine** with `expected float, found Any(tag: Float)`
    // (issue #130). Unboxing here keeps the two store paths in step.
    let unboxed = unbox_for_slot(value, heap);
    let value = unboxed.as_ref().unwrap_or(value);
    match slot_fit_unboxed(kind, value) {
        SlotFit::Fits => {}
        SlotFit::WrongType => return false,
        // The slot takes the kind's own coercion and records the foreign value
        // beside it, on **every** route into this function: the typed `stfld`,
        // `newobj`, the dynamic store path, a decorator, a deserialised
        // instance. An integer kind answers `false` here and keeps its
        // `TypeError`. See [`SlotFit::NoRepresentation`].
        SlotFit::NoRepresentation => return store_foreign_field(kind, obj, slot, value, heap),
    }
    let raw = encode_field(kind, value, heap);
    // An array field is a managed reference too, so it needs the old-to-young
    // write barrier as much as an object field does.
    let is_reference = kind == FIELD_OBJECT || kind == FIELD_ARRAY;
    heap.store_field(obj, slot, raw, is_reference);
    true
}

/// [`store_field`] for a value the slot has no representation for: write the
/// kind's own coercion into the slot and record the foreign value beside it.
/// `false` when the kind refuses instead (the machine integers), which is the
/// `TypeError` every store route already reports.
///
/// **Why the record may share `any_fields`.** That side table is keyed by
/// `(owner address, field slot)` and is already traced (`zun_gc::trace`),
/// relocated (`young_rewrite`, the compaction remap), swept with its owner
/// (`collection.rs`), string-traced and write-barriered -- all of it keyed by
/// address alone, never by the field's kind, so a typed slot's row is
/// indistinguishable from an `any` slot's to every GC pass. A slot has exactly
/// one kind, so one key is never both a value and a record. `store_any_field`
/// announces a first-time owner to the collector, which is what keeps a young
/// instance's row from outliving it. The recorded `Any` is in fact always
/// `null` or `undefined` (see [`SlotFit::NoRepresentation`]), so it holds no
/// managed reference at all; the machinery above is what makes that safe to
/// widen later rather than what makes it safe today.
#[must_use]
fn store_foreign_field(
    kind: u8,
    obj: zun_gc::Obj,
    slot: usize,
    value: &Value,
    heap: &mut zun_gc::Heap,
) -> bool {
    let Some(coerced) = foreign_slot_coercion(kind, value) else {
        return false;
    };
    let raw = encode_field(kind, &coerced, heap);
    // Never a reference kind: `JitKind::Object`/`Array` admit `null` outright
    // and so never arrive here, and a string slot holds an intern handle rather
    // than a managed address.
    heap.store_field(obj, slot, raw, false);
    let record = value.box_any_cell(heap).unwrap_or_else(zun_core::Any::void);
    heap.store_any_field(obj, slot, record);
    true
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

/// Whether a field slot admits a value, and how a refusal has to be reported.
///
/// See [`slot_fit`]: the two refusals are kept apart because the engine answers
/// them differently today.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SlotFit {
    /// The slot represents the value; [`store_field`] stores it.
    Fits,
    /// The value is outside the slot's type. A `TypeError` on every route, as
    /// `CastClass` already raises one for a reference of the wrong class.
    WrongType,
    /// `null`/`undefined` meeting an unboxed slot, which has no encoding for
    /// it. **The only values that reach it**: every other arm below answers
    /// `Fits` or `WrongType`, so a `NoRepresentation` always means one of those
    /// two, on every kind. [`foreign_slot_coercion`] relies on that.
    ///
    /// The slot then takes the kind's own coercion (ToNumber for a float,
    /// ToBoolean for a boolean, ToString for a string) and the foreign value is
    /// recorded beside it ([`store_field`]), so a **by-name** read can still
    /// answer what JS stored ([`load_field_by_name`]) while the typed read
    /// keeps yielding the coercion -- the same commitment a typed local or
    /// parameter makes. An **integer** kind has no coercion and refuses
    /// instead: widening its arithmetic to doubles because of one distant
    /// `as any` write is the thing this engine exists not to do.
    ///
    /// The earlier answer -- report the store as unhandled, let the write land
    /// on an expando beside the slot -- is gone: it listed the field twice in
    /// `Object.keys` and was never invalidated by a later typed store
    /// (`docs/refactor-findings.md`).
    NoRepresentation,
}

/// The value a typed slot actually sees, when that is not `value` itself: a
/// dynamic carrier contributes the value it holds, never the carrier.
///
/// `None` means `value` is already what the slot sees. An `Any` that does not
/// project onto a [`Value`] (an unresolvable handle, a zero object address)
/// becomes `Value::Void`, as it does on the dynamic store route.
fn unbox_for_slot(value: &Value, heap: &zun_gc::Heap) -> Option<Value> {
    match value {
        Value::Any(any) => Some(Value::unbox_any(*any, heap).unwrap_or(Value::Void)),
        _ => None,
    }
}

/// The value a typed slot sees, owned: [`unbox_for_slot`] or a clone. For a
/// refusal message, which must name what the slot was actually offered.
pub fn unboxed_slot_value(value: &Value, heap: &zun_gc::Heap) -> Value {
    unbox_for_slot(value, heap).unwrap_or_else(|| value.clone())
}

/// Whether a field of this `kind` admits `value`.
///
/// **The one place that decides it.** A typed slot admits exactly the values
/// its type can represent, applies the type's own representation change (an
/// `f32` rounds, an integer keeps its exact value), and refuses anything else
/// the same way on every route -- the typed `stfld`, the dynamic store path,
/// a constructor's field initialisation, a decorator, a deserialised instance.
/// Before this existed, two call sites checked `null`/`undefined` and the rest
/// reached `as_int` / `as_object` and **aborted the engine** on an ordinary
/// `(c as any).n = 5`.
///
/// The value is judged **unboxed**: the typed route used to check the still-
/// boxed carrier and unbox afterwards, which is why a dynamic value reaching a
/// typed field through a plain `i.n = v` (no cast on the receiver) still
/// aborted after the `null` case was fixed.
pub fn slot_fit(kind: u8, value: &Value, heap: &zun_gc::Heap) -> SlotFit {
    if kind == FIELD_ANY {
        return SlotFit::Fits;
    }
    let unboxed = unbox_for_slot(value, heap);
    slot_fit_unboxed(kind, unboxed.as_ref().unwrap_or(value))
}

/// [`slot_fit`] for a value that is already unboxed.
fn slot_fit_unboxed(kind: u8, value: &Value) -> SlotFit {
    use zun_il::{JitKind, NumKind};
    // An `any` slot is the explicit, costly exception: it carries every value
    // as itself, in the heap's side table.
    if kind == FIELD_ANY {
        return SlotFit::Fits;
    }
    // `FIELD_OBJECT`, `FIELD_STRING` and `FIELD_ARRAY` are the `JitKind` codes
    // 11, 12 and 13, so one match covers both spellings.
    match JitKind::from_byte(kind) {
        // A string slot holds an interned handle, and nothing but a string has
        // one. Its `_ => 0` fallback meant intern id 0, so `class K { s: string }`
        // with `new (K as any)(7).s` answered the unrelated live string `"Math"`
        // where node answers `7` -- a silent wrong answer that also handed back
        // another value's bytes.
        JitKind::String => match value {
            Value::Str(_) => SlotFit::Fits,
            Value::Null | Value::Void => SlotFit::NoRepresentation,
            _ => SlotFit::WrongType,
        },
        // A reference slot holds a managed address: `null`/`undefined` is the
        // zero address and an object is its own. A number, a string, a boolean
        // and a function value have none, and `as_object` aborted on them.
        JitKind::Object | JitKind::Array => match value {
            Value::Object(_) | Value::Null | Value::Void => SlotFit::Fits,
            _ => SlotFit::WrongType,
        },
        // A float slot takes any number, and today also coerces everything
        // else through ToNumber (a string becomes NaN). That coercion is
        // shipped behaviour and is deliberately left as it is here.
        JitKind::Num(NumKind::F32 | NumKind::F64) => match value {
            Value::Null | Value::Void => SlotFit::NoRepresentation,
            _ => SlotFit::Fits,
        },
        JitKind::Num(int) => match int_slot_value(int, value) {
            Some(_) => SlotFit::Fits,
            None => match value {
                Value::Null | Value::Void => SlotFit::NoRepresentation,
                _ => SlotFit::WrongType,
            },
        },
        // A boolean slot collapses every non-`true` value to `false` today.
        // Shipped behaviour, left as it is.
        JitKind::Bool => match value {
            Value::Null | Value::Void => SlotFit::NoRepresentation,
            _ => SlotFit::Fits,
        },
        // A function-typed field is not stored inline (the compiler keeps it
        // off this path) and `encode_field` writes 0 for it.
        JitKind::Function | JitKind::Other => SlotFit::Fits,
    }
}

/// The exact integer `value` puts in an integer slot of `kind`, or `None` when
/// it has none.
///
/// An integer slot holds one exact integer, so it admits an integral number
/// inside its own range and nothing else. A number literal is carried as a
/// `Float` in Tier 0, so `(c as any).n = 5` arrives here as `Float(5.0)` and
/// must store exactly `5`; `5.5`, `NaN`, an infinity, or a value past the
/// slot's width has no exact representative there.
///
/// An `Int` is range-checked too, even though `zun_ilgen` emits a `conv` to the
/// slot's kind before every typed `stfld` (so a typed store is always already
/// canonical): an `Int` can also arrive from a dynamic carrier, where it is
/// always tagged `I64` and may be far outside a narrow slot.
fn int_slot_value(kind: zun_il::NumKind, value: &Value) -> Option<i64> {
    let exact = match value {
        Value::Int(n, _) => *n,
        Value::Float(f, _) => {
            // `as i64` saturates on an out-of-range float, so the range is
            // checked before the cast rather than after it.
            const LIMIT: f64 = 9_223_372_036_854_775_808.0; // 2^63
            if !f.is_finite() || f.fract() != 0.0 || *f < -LIMIT || *f >= LIMIT {
                return None;
            }
            *f as i64
        }
        _ => return None,
    };
    (wrap_int(exact, kind) == exact).then_some(exact)
}

/// Encode a [`Value`] into a raw field slot for the field's value-type code,
/// interning strings into the heap as needed.
///
/// Total: a value the slot cannot represent encodes as the slot's zero. Callers
/// consult [`slot_fit`] first ([`store_field`] does), so that fallback is a
/// safety net rather than a policy.
///
/// **A string slot is the exception to "the slot's zero"**: handle 0 is some
/// unrelated live string, so a non-string interns its text instead. The foreign
/// route reaches here with the ToString coercion already applied
/// ([`foreign_slot_coercion`]); the arm below is the safety net for anything
/// that did not consult [`slot_fit`].
fn string_handle(v: &Value, heap: &mut zun_gc::Heap) -> u64 {
    match v {
        Value::Str(s) => heap.intern_string(s.clone()) as u64,
        other => heap.intern_string(other.display()) as u64,
    }
}

pub fn encode_field(kind: u8, v: &Value, heap: &mut zun_gc::Heap) -> u64 {
    use zun_il::{JitKind, NumKind};
    let address = |v: &Value| match v {
        Value::Object(object) => object.addr() as u64,
        _ => 0,
    };
    match kind {
        // A `null`/`undefined` default (a class field typed as a reference that
        // its constructor assigns later) is the null reference, address zero.
        FIELD_OBJECT => address(v),
        FIELD_STRING => string_handle(v, heap),
        _ => match JitKind::from_byte(kind) {
            JitKind::Num(NumKind::F64) => v.as_number().to_bits(),
            JitKind::Num(NumKind::F32) => (v.as_number() as f32).to_bits() as u64,
            JitKind::Num(int) => int_slot_value(int, v).unwrap_or(0) as u64,
            JitKind::Bool => matches!(v, Value::Bool(true)) as u64,
            JitKind::Object | JitKind::Array => address(v),
            JitKind::String => string_handle(v, heap),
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
    fn a_function_boxes_to_one_cell_and_unboxes_to_itself() {
        let function = zun_core::FunctionHandle::new(7, None);
        let mut heap = zun_gc::Heap::new();
        let boxed = Value::Function(function).box_any(&mut heap).expect("boxable");
        assert_eq!(Value::Function(function).box_any(&mut heap), Some(boxed));
        assert!(matches!(
            Value::unbox_any(boxed, &heap),
            Some(Value::Function(unboxed)) if unboxed == function
        ));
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
mod slot_fit_tests {
    use super::*;

    use zun_il::{JitKind, NumKind};

    fn kind(jit: JitKind) -> u8 {
        jit.to_byte()
    }

    /// The abort this exists to remove: a number literal is a `Float` in
    /// Tier 0, and an integer slot must take its exact value.
    #[test]
    fn an_integer_slot_takes_an_integral_float_exactly() {
        let slot = kind(JitKind::Num(NumKind::I32));
        assert_eq!(
            slot_fit_unboxed(slot, &Value::Float(5.0, NumKind::F64)),
            SlotFit::Fits
        );
        let mut heap = zun_gc::Heap::new();
        assert_eq!(
            encode_field(slot, &Value::Float(5.0, NumKind::F64), &mut heap),
            5
        );
    }

    /// Everything an integer slot has no exact representative for, including
    /// the widths: `200` fits a `u8`, `300` does not.
    #[test]
    fn an_integer_slot_refuses_what_it_cannot_represent_exactly() {
        let i32_slot = kind(JitKind::Num(NumKind::I32));
        for value in [
            Value::Float(5.5, NumKind::F64),
            Value::Float(f64::NAN, NumKind::F64),
            Value::Float(f64::INFINITY, NumKind::F64),
            Value::Float(3e10, NumKind::F64),
            Value::Str("text".into()),
            Value::Bool(true),
        ] {
            assert_eq!(
                slot_fit_unboxed(i32_slot, &value),
                SlotFit::WrongType,
                "{value:?}"
            );
        }
        let u8_slot = kind(JitKind::Num(NumKind::U8));
        assert_eq!(
            slot_fit_unboxed(u8_slot, &Value::Int(200, NumKind::I32)),
            SlotFit::Fits
        );
        assert_eq!(
            slot_fit_unboxed(u8_slot, &Value::Int(300, NumKind::I32)),
            SlotFit::WrongType
        );
        // `null`/`undefined` keeps the refusal it already had, which the
        // dynamic route answers by falling through to an expando.
        assert_eq!(
            slot_fit_unboxed(i32_slot, &Value::Null),
            SlotFit::NoRepresentation
        );
    }

    /// A reference slot holds a managed address: an object has one, `null` and
    /// `undefined` are the zero address, and nothing else has one.
    #[test]
    fn a_reference_slot_takes_an_object_and_the_null_reference_only() {
        let object = unsafe { zun_gc::Obj::from_addr(0x1000usize as *mut u64) };
        for slot in [FIELD_OBJECT, FIELD_ARRAY] {
            assert_eq!(slot_fit_unboxed(slot, &Value::Object(object)), SlotFit::Fits);
            assert_eq!(slot_fit_unboxed(slot, &Value::Null), SlotFit::Fits);
            assert_eq!(slot_fit_unboxed(slot, &Value::Void), SlotFit::Fits);
            for value in [
                Value::Str("text".into()),
                Value::Float(5.0, NumKind::F64),
                Value::Bool(true),
            ] {
                assert_eq!(slot_fit_unboxed(slot, &value), SlotFit::WrongType, "{value:?}");
            }
        }
    }

    /// The slot families this change deliberately leaves alone: a float slot
    /// and a boolean slot still coerce, an `any` slot takes everything.
    #[test]
    fn the_coercing_slots_are_unchanged() {
        for slot in [
            kind(JitKind::Num(NumKind::F64)),
            kind(JitKind::Num(NumKind::F32)),
            kind(JitKind::Bool),
        ] {
            assert_eq!(
                slot_fit_unboxed(slot, &Value::Str("text".into())),
                SlotFit::Fits
            );
            assert_eq!(
                slot_fit_unboxed(slot, &Value::Null),
                SlotFit::NoRepresentation
            );
        }
        for value in [
            Value::Str("text".into()),
            Value::Null,
            Value::Float(5.0, NumKind::F64),
        ] {
            assert_eq!(slot_fit_unboxed(FIELD_ANY, &value), SlotFit::Fits);
        }
    }

    /// A string slot refuses every non-string, as it already did: its encoding
    /// is an intern handle, and `_ => 0` handed back another value's bytes.
    #[test]
    fn a_string_slot_refuses_every_non_string() {
        assert_eq!(
            slot_fit_unboxed(FIELD_STRING, &Value::Str("text".into())),
            SlotFit::Fits
        );
        assert_eq!(
            slot_fit_unboxed(FIELD_STRING, &Value::Float(7.0, NumKind::F64)),
            SlotFit::WrongType
        );
        assert_eq!(
            slot_fit_unboxed(FIELD_STRING, &Value::Void),
            SlotFit::NoRepresentation
        );
    }

    /// The predicate is judged on the unboxed value, which is what made a
    /// plain `i.n = v` (no cast on the receiver) still abort: the typed route
    /// checked the carrier and unboxed afterwards.
    #[test]
    fn a_dynamic_carrier_is_judged_by_what_it_holds() {
        let mut heap = zun_gc::Heap::new();
        let int_slot = kind(JitKind::Num(NumKind::I32));
        let boxed = Value::Float(5.0, NumKind::F64)
            .box_any(&mut heap)
            .expect("boxable");
        assert_eq!(
            slot_fit(int_slot, &Value::Any(boxed), &heap),
            SlotFit::Fits
        );
        let boxed = Value::Str("text".into())
            .box_any(&mut heap)
            .expect("boxable");
        assert_eq!(
            slot_fit(int_slot, &Value::Any(boxed), &heap),
            SlotFit::WrongType
        );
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

#[cfg(test)]
mod foreign_record_tests {
    //! The coerced slot plus the recorded foreign value, at the level of the
    //! two helpers that own it: [`store_field`] writes both, and
    //! [`load_field_by_name`] is the only reader that sees the record.

    use super::*;

    use zun_il::{JitKind, NumKind};

    fn byte(jit: JitKind) -> u8 {
        jit.to_byte()
    }

    fn instance(heap: &mut zun_gc::Heap, slots: usize) -> zun_gc::Obj {
        heap.alloc(1, zun_gc::RuntimeKind::TypedInstance, slots)
    }

    /// The case the whole mechanism exists for: `user.age = null` on
    /// `age: number`.
    #[test]
    fn a_null_in_a_float_slot_coerces_the_slot_and_records_the_null() {
        let kind = byte(JitKind::Num(NumKind::F64));
        let mut heap = zun_gc::Heap::new();
        let obj = instance(&mut heap, 1);
        assert!(store_field(kind, obj, 0, &Value::Null, &mut heap));
        // The typed read is committed to ToNumber(null) ...
        assert!(matches!(load_field(kind, obj, 0, &heap), Value::Float(n, _) if n == 0.0));
        // ... and the by-name read answers what JS stored, as node does.
        assert!(matches!(load_field_by_name(kind, obj, 0, &heap), Value::Null));
    }

    /// `undefined` takes the other half of ToNumber. The record has to survive
    /// a NaN slot, which is why the staleness check compares raw bits and not
    /// [`Value`]s -- NaN is never equal to itself.
    #[test]
    fn an_undefined_in_a_float_slot_is_recorded_through_a_nan_slot() {
        let kind = byte(JitKind::Num(NumKind::F64));
        let mut heap = zun_gc::Heap::new();
        let obj = instance(&mut heap, 1);
        assert!(store_field(kind, obj, 0, &Value::Void, &mut heap));
        assert!(matches!(load_field(kind, obj, 0, &heap), Value::Float(n, _) if n.is_nan()));
        assert!(matches!(load_field_by_name(kind, obj, 0, &heap), Value::Void));
    }

    /// An `f32` slot rounds its coercion, and the check reads the slot back at
    /// single precision.
    #[test]
    fn an_f32_slot_records_through_its_own_width() {
        let kind = byte(JitKind::Num(NumKind::F32));
        let mut heap = zun_gc::Heap::new();
        let obj = instance(&mut heap, 1);
        assert!(store_field(kind, obj, 0, &Value::Void, &mut heap));
        assert!(matches!(load_field(kind, obj, 0, &heap), Value::Float(n, _) if n.is_nan()));
        assert!(matches!(load_field_by_name(kind, obj, 0, &heap), Value::Void));
    }

    /// A later typed store supersedes the record without touching it: the slot
    /// no longer holds the coercion, so the record is stale on the next read.
    /// This is what lets a JIT-compiled typed store stay a raw store.
    #[test]
    fn a_later_typed_store_makes_the_record_stale() {
        let kind = byte(JitKind::Num(NumKind::F64));
        let mut heap = zun_gc::Heap::new();
        let obj = instance(&mut heap, 1);
        assert!(store_field(kind, obj, 0, &Value::Null, &mut heap));
        assert!(store_field(kind, obj, 0, &Value::Float(42.0, NumKind::F64), &mut heap));
        assert!(matches!(load_field_by_name(kind, obj, 0, &heap), Value::Float(n, _) if n == 42.0));
    }

    /// **The residual, pinned rather than endorsed.** A typed store of exactly
    /// the coerced value leaves the record live; node answers the new value.
    /// Closing it would mean dropping the record on every typed store, which a
    /// compiled raw store cannot do -- so Tier 0 alone would, and the tiers
    /// would stop agreeing.
    #[test]
    fn a_typed_store_of_the_coerced_value_leaves_the_record_live() {
        let kind = byte(JitKind::Num(NumKind::F64));
        let mut heap = zun_gc::Heap::new();
        let obj = instance(&mut heap, 1);
        assert!(store_field(kind, obj, 0, &Value::Null, &mut heap));
        assert!(store_field(kind, obj, 0, &Value::Float(0.0, NumKind::F64), &mut heap));
        assert!(matches!(load_field_by_name(kind, obj, 0, &heap), Value::Null));
    }

    /// A string slot takes ToString, not intern handle 0 -- which was some
    /// unrelated live string and handed back another value's bytes.
    #[test]
    fn a_string_slot_takes_to_string_and_records_the_nullish_value() {
        let kind = byte(JitKind::String);
        let mut heap = zun_gc::Heap::new();
        let null_holder = instance(&mut heap, 1);
        assert!(store_field(kind, null_holder, 0, &Value::Null, &mut heap));
        assert!(matches!(load_field(kind, null_holder, 0, &heap), Value::Str(s) if s.as_str() == "null"));
        assert!(matches!(load_field_by_name(kind, null_holder, 0, &heap), Value::Null));

        let void_holder = instance(&mut heap, 1);
        assert!(store_field(kind, void_holder, 0, &Value::Void, &mut heap));
        assert!(
            matches!(load_field(kind, void_holder, 0, &heap), Value::Str(s) if s.as_str() == "undefined")
        );
        assert!(matches!(load_field_by_name(kind, void_holder, 0, &heap), Value::Void));
    }

    /// A boolean slot collapses both nullish values to `false`, so only the
    /// record tells them apart.
    #[test]
    fn a_boolean_slot_records_which_nullish_value_it_was_given() {
        let kind = byte(JitKind::Bool);
        let mut heap = zun_gc::Heap::new();
        let a = instance(&mut heap, 1);
        let b = instance(&mut heap, 1);
        assert!(store_field(kind, a, 0, &Value::Null, &mut heap));
        assert!(store_field(kind, b, 0, &Value::Void, &mut heap));
        assert!(matches!(load_field(kind, a, 0, &heap), Value::Bool(false)));
        assert!(matches!(load_field(kind, b, 0, &heap), Value::Bool(false)));
        assert!(matches!(load_field_by_name(kind, a, 0, &heap), Value::Null));
        assert!(matches!(load_field_by_name(kind, b, 0, &heap), Value::Void));
    }

    /// An integer slot refuses: no coercion, no record, and the slot keeps its
    /// value. Widening its arithmetic to doubles because of one distant
    /// `as any` write is what this engine exists not to do.
    #[test]
    fn an_integer_slot_refuses_and_leaves_the_slot_alone() {
        let kind = byte(JitKind::Num(NumKind::I32));
        let mut heap = zun_gc::Heap::new();
        let obj = instance(&mut heap, 1);
        assert!(store_field(kind, obj, 0, &Value::Int(7, NumKind::I32), &mut heap));
        assert!(!store_field(kind, obj, 0, &Value::Null, &mut heap));
        assert!(!store_field(kind, obj, 0, &Value::Void, &mut heap));
        assert!(matches!(load_field(kind, obj, 0, &heap), Value::Int(7, _)));
        assert!(matches!(load_field_by_name(kind, obj, 0, &heap), Value::Int(7, _)));
    }

    /// [`slot_refuses`] is the predicate a pre-checking call site wants:
    /// `SlotFit::NoRepresentation` is a refusal for the integer kinds alone.
    #[test]
    fn slot_refuses_separates_the_coercing_kinds_from_the_integers() {
        let heap = zun_gc::Heap::new();
        let float = byte(JitKind::Num(NumKind::F64));
        let int = byte(JitKind::Num(NumKind::I32));
        let text = byte(JitKind::String);
        let reference = byte(JitKind::Object);

        assert!(!slot_refuses(float, &Value::Null, &heap));
        assert!(!slot_refuses(text, &Value::Void, &heap));
        assert!(!slot_refuses(reference, &Value::Null, &heap));
        assert!(slot_refuses(int, &Value::Null, &heap));
        assert!(slot_refuses(int, &Value::Void, &heap));
        // A wrong-typed value is still refused by every kind that has a type.
        assert!(slot_refuses(int, &Value::Str("text".into()), &heap));
        assert!(slot_refuses(text, &Value::Float(1.0, NumKind::F64), &heap));
    }

    /// The record lives in the same side table an `any` field's value does,
    /// which is only safe because one slot has one kind: a `FIELD_ANY` slot
    /// and a typed slot of the same object never share a key.
    #[test]
    fn an_any_field_and_a_recorded_typed_field_coexist_on_one_object() {
        let float = byte(JitKind::Num(NumKind::F64));
        let mut heap = zun_gc::Heap::new();
        let obj = instance(&mut heap, 2);
        assert!(store_field(float, obj, 0, &Value::Null, &mut heap));
        assert!(store_field(
            FIELD_ANY,
            obj,
            1,
            &Value::Str("kept".into()),
            &mut heap
        ));
        assert!(matches!(load_field_by_name(float, obj, 0, &heap), Value::Null));
        assert!(
            matches!(load_field_by_name(FIELD_ANY, obj, 1, &heap), Value::Str(s) if s.as_str() == "kept")
        );
    }
}
