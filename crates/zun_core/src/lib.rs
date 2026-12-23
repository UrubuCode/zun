//! Frozen contracts shared by the Zun runtime and its standard-library intrinsics.
//!
//! This crate deliberately has no dependency on the interpreter, compiler, or
//! heap implementation. It is the small Rust equivalent of the runtime-owned
//! portion of `System.Private.CoreLib`.

mod any_value;
mod arrays;
mod bigint;
mod byte_buffer;
mod collection_iterators;
pub mod compression;
mod date_value;
mod dynamic_object;
mod error_value;
mod function_handle;
mod ids;
mod module_bound_class;
mod module_bound_function;
mod ordered_map;
mod promise_value;
mod regexp;
pub mod float_rem;
pub mod serde;
pub mod string_ops;
mod string_number;
mod symbols;
mod typed_elements;
#[path = "views.rs"]
mod views;
pub mod wtf16;
mod zstr;

pub use any_value::{Any, AnyTag, ANY_ALIGN, ANY_PAYLOAD_OFFSET, ANY_SIZE, ANY_TAG_OFFSET};
pub use arrays::{
    ArrayIterator, ArrayStorage, ElementRefusal, ELEMENT_HIDDEN, ELEMENT_PINNED, ELEMENT_READ_ONLY,
};
pub use bigint::BigInt;
pub use byte_buffer::{ByteBuffer, ByteSlice, ByteSliceMut, Bytes, BytesMut};
pub use collection_iterators::{MapIterator, SetIterator};
pub use date_value::DateValue;
pub use dynamic_object::{array_index, DynamicObject, PropertyDescriptor};
pub use error_value::ErrorValue;
pub use function_handle::{
    FunctionHandle, FUNCTION_HANDLE_ALIGN, FUNCTION_HANDLE_ENVIRONMENT_OFFSET,
    FUNCTION_HANDLE_IDENTITY_OFFSET, FUNCTION_HANDLE_SIZE,
};
pub use ids::{CoreTypeId, IntrinsicId, RuntimeKind, BUILTIN_BASE};
pub use module_bound_class::ModuleBoundClass;
pub use module_bound_function::ModuleBoundFunction;
pub use ordered_map::OrderedMap;
pub use promise_value::{ManagedPromise, ManagedPromiseState};
pub use regexp::{
    byte_of_utf16, expand_substitution, ordered_flags, EngineKind, MatchFull, RegexError,
    RegexValue,
};
pub use string_number::js_string_to_number;
pub use symbols::{SymbolId, SymbolRegistry, WellKnownSymbol};
pub use typed_elements::{Half, NOT_AN_INDEX, clamp_to_u8, same, number_to_index, to_int_wrapping};
pub use views::ByteView;
pub use views::DataView;
pub use views::TypedArrayView;
pub use views::TypedElement;
pub use zstr::{flattened_bytes, ZStr, NODE_BYTES, ROPE_MIN_BYTES};

/// Size of one raw object slot in bytes.
pub const SLOT_SIZE: usize = 8;

/// Number of slots reserved before an object's first field.
pub const OBJECT_HEADER_SLOTS: usize = 2;

// ---------------------------------------------------------------------------
// The header word: what the object is, and how big it is
//
// Slot 0 is one 64-bit word. Its low half is the type id (a `TypeDef` rid, or
// `BUILTIN_BASE + kind` for a built-in), which is what `Obj::type_rid` has
// always read. Its high half was unused, and now carries the object's body
// size: the field count and the inline payload length.
//
// Why there and not in the `Record` beside the object, where they used to
// live: an allocation is a pointer bump plus one header store, and everything
// written *beside* the object is a second cache line touched per allocation
// and a second structure to keep in step. The size belongs to the object for
// the same reason CoreCLR's method table does -- it makes the object
// self-describing, so a region of them can be walked linearly without
// consulting a table, and it halves `Record`.
//
// Both halves of the high word are 16 bits. That is exactly enough and not
// generous: an object must fit in one heap chunk (`CHUNK_SLOTS`, 64Ki slots),
// so the header plus the body is at most 65536 slots and neither part can
// reach 65536 on its own. `object_header` asserts it rather than truncating.
// ---------------------------------------------------------------------------

/// Largest field count or payload length the header word can hold.
pub const MAX_HEADER_BODY_SLOTS: usize = u16::MAX as usize;

/// Compose an object's header word. The one place the encoding is written;
/// `header_type_id`, `header_field_count` and `header_payload_slots` are the
/// only readers.
/// The bound is a `debug_assert`: this runs on every allocation, and the
/// allocator's own "an object fits in one chunk" assertion already refuses
/// anything this could truncate.
#[inline]
pub const fn object_header(type_id: u32, field_count: usize, payload_slots: usize) -> u64 {
    debug_assert!(
        field_count <= MAX_HEADER_BODY_SLOTS && payload_slots <= MAX_HEADER_BODY_SLOTS,
        "object body does not fit the header word"
    );
    (type_id as u64) | ((field_count as u64) << 32) | ((payload_slots as u64) << 48)
}

/// The type id in a header word: a `TypeDef` rid, or `BUILTIN_BASE + kind`.
#[inline]
pub const fn header_type_id(header: u64) -> u32 {
    header as u32
}

/// The field count in a header word.
#[inline]
pub const fn header_field_count(header: u64) -> usize {
    ((header >> 32) & 0xffff) as usize
}

/// The inline payload length, in slots, in a header word.
#[inline]
pub const fn header_payload_slots(header: u64) -> usize {
    (header >> 48) as usize
}

/// Total slots an object with this header occupies: header, fields, payload.
#[inline]
pub const fn header_total_slots(header: u64) -> usize {
    OBJECT_HEADER_SLOTS + header_field_count(header) + header_payload_slots(header)
}

// ---------------------------------------------------------------------------
// Variable-size objects with an inline payload
//
// This is CoreCLR's `ArrayBase` shape (`vm/object.h:435-452`): the component
// count sits immediately after the header and the elements follow it inline,
// which is what lets `Object::GetSize` (`vm/object.inl:33-47`) size an object
// from the object alone.
//
// THE RULE (the array stage depends on it): a payload-bearing kind has a
// FIXED field layout, and the word that says how long the payload is lives at
// a FIXED slot, so the object's size is derivable from the object itself with
// no table consulted. `ArrayBuffer` has `field_count == 0`, its length word at
// slot `OBJECT_HEADER_SLOTS` (2) and its payload bytes from slot 3 on. A kind
// that wants a field layout *and* a payload puts the length word first among
// the fields, never after a variable region.
//
// The payload is never traced and never rewritten on relocation: it holds
// bytes, not references. The collector copies it only because it copies the
// object's total slot count.
// ---------------------------------------------------------------------------

// --- Managed array: the dense prefix, reachable from the object ------------
//
// An array's elements live in `ArrayStorage`, which the heap keeps in a side
// table keyed by the object's address. Reaching them therefore cost a hash
// lookup *per element*, measured at 3.31 ns of the 8.51 ns an element read
// took, and it made an inlined read impossible: the JIT cannot emit a hash
// probe, so every read was an `extern "C"` call (a further 5.14 ns). See
// "Measured attribution" in `bench/README.md`.
//
// So the object carries a **cache of the dense prefix** in two payload slots:
// its length and a pointer to its first element. This follows the payload rule
// above -- the words are bytes, never traced, never rewritten -- and it is
// only a cache: `ArrayStorage` remains the owner, and the sparse tail, the
// length past the prefix and every other property are unaffected.
//
// Two facts make the pointer safe to hold:
//
//   - A collection moves the *object* and re-keys the side table, which moves
//     the `ArrayStorage` struct. It does not move the `Vec`'s heap buffer, so
//     the cached pointer stays valid; the slots travel inside the object.
//   - The buffer address changes only when the `Vec` reallocates, which only
//     the mutating `Heap::array_*` operations can cause. Each re-syncs the two
//     slots, and `Heap::verify_array_caches` checks every array against its
//     storage so a missed path fails a test rather than corrupting memory.

/// Slot holding the length of a managed array's dense prefix.
pub const ARRAY_ELEMENTS_LEN_SLOT: usize = OBJECT_HEADER_SLOTS;

/// Slot holding the address of a managed array's first dense element, or 0
/// when the prefix is empty. Elements are [`Any`] carriers, so element `i`
/// sits at `ptr + i * ANY_SIZE`.
pub const ARRAY_ELEMENTS_PTR_SLOT: usize = OBJECT_HEADER_SLOTS + 1;

/// Slot holding the length a managed array *reports* — its `length` property,
/// which for an `arguments` object is the fixed own property rather than the
/// backing array's live length.
///
/// Not the dense-prefix length above: a sparse array's `length` is larger, and
/// an `arguments` object's is independent of both. This is what
/// `ArrayStorage::reported_len` answers, and the one definition the
/// interpreter's `ArrayLength`, the `zun_jit_array_length` thunk and compiled
/// code all read.
pub const ARRAY_LENGTH_SLOT: usize = OBJECT_HEADER_SLOTS + 2;

/// Payload slots a managed array reserves for the three words above.
pub const ARRAY_ELEMENTS_PAYLOAD_SLOTS: usize = 3;

/// Slot holding an `ArrayBuffer`'s length word.
pub const ARRAY_BUFFER_LENGTH_SLOT: usize = OBJECT_HEADER_SLOTS;

/// First slot of an inline `ArrayBuffer`'s payload bytes.
pub const ARRAY_BUFFER_PAYLOAD_SLOT: usize = OBJECT_HEADER_SLOTS + 1;

/// The length word's low 56 bits are the byte length. The top byte carries the
/// per-buffer flags that a side-table `ByteBuffer` keeps in its own fields, so a
/// fixed-length buffer needs no table entry at all.
pub const ARRAY_BUFFER_LENGTH_MASK: u64 = (1 << 56) - 1;

/// The buffer's bytes are NOT inline: it is resizable and lives in the heap's
/// side table (an inline payload cannot grow in place). The word carries no
/// length in this case.
pub const ARRAY_BUFFER_SIDE_TABLE: u64 = 1 << 63;

/// An inline buffer whose bytes were moved out by `transfer`. Its length reads
/// as 0 and every access fails, as ES2024 requires. The payload slots stay
/// allocated: an object cannot shrink in place.
pub const ARRAY_BUFFER_DETACHED: u64 = 1 << 62;

/// An inline buffer branded as a `SharedArrayBuffer`.
pub const ARRAY_BUFFER_SHARED: u64 = 1 << 61;

/// Largest fixed-length buffer stored inline. A larger one takes the side-table
/// path: an inline payload is copied by every promotion and compaction, and
/// must fit a heap chunk.
pub const ARRAY_BUFFER_INLINE_MAX_BYTES: usize = 8 * 1024;

/// Payload slots (length word included) for an inline buffer of `len` bytes.
pub const fn array_buffer_payload_slots(len: usize) -> usize {
    1 + len.div_ceil(SLOT_SIZE)
}

/// Convert an object field slot to its byte offset in the frozen layout.
pub const fn field_offset(slot: usize) -> usize {
    (OBJECT_HEADER_SLOTS + slot) * SLOT_SIZE
}

/// Stable identifier for a runtime intrinsic.
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn object_layout_offsets_are_stable() {
        assert_eq!(field_offset(0), 16);
        assert_eq!(field_offset(3), 40);
    }

    #[test]
    fn function_handle_keeps_code_and_environment_identity() {
        let plain = FunctionHandle::new(7, None);
        assert_eq!(plain.method_rid(), 7);
        assert_eq!(plain.environment(), None);

        let closure = FunctionHandle::new(9, Some(0x1000));
        assert_eq!(closure.method_rid(), 9);
        assert_eq!(closure.environment(), Some(0x1000));
        assert_eq!(FunctionHandle::new(9, Some(0x1000)), closure);
    }

    #[test]
    fn intrinsic_ids_are_positional() {
        assert_eq!(IntrinsicId::new(7).get(), 7);
    }

    #[test]
    fn core_type_ids_are_stable() {
        assert_eq!(CoreTypeId::Object.get(), 0);
        assert_eq!(CoreTypeId::Function.get(), 5);
        assert_eq!(CoreTypeId::new(2), Some(CoreTypeId::Number));
        assert_eq!(CoreTypeId::Promise.get(), 6);
        assert_eq!(CoreTypeId::new(6), Some(CoreTypeId::Promise));
    }

    #[test]
    fn managed_promise_is_single_assignment() {
        let mut promise = ManagedPromise::new();
        assert_eq!(promise.state(), ManagedPromiseState::Pending);
        assert!(promise.resolve(Any::object(0x1000)));
        assert_eq!(promise.state(), ManagedPromiseState::Resolved);
        assert_eq!(
            promise.result().and_then(|value| value.as_object()),
            Some(0x1000)
        );
        assert!(!promise.reject("late failure"));
    }

    #[test]
    fn any_roundtrips_each_dynamic_tag() {
        assert_eq!(Any::int(-7).as_int(), Some(-7));
        assert_eq!(Any::float(3.5).as_float(), Some(3.5));
        assert_eq!(Any::bool(true).as_bool(), Some(true));
        assert_eq!(Any::object(0x1234).as_object(), Some(0x1234));
        assert_eq!(Any::string(9).as_string(), Some(9));
        assert_eq!(Any::int(1).as_float(), None);
    }

    #[test]
    fn symbols_are_unique_but_global_keys_are_canonical() {
        let mut symbols = SymbolRegistry::new();
        let well_known = symbols.len();
        let first = symbols.create(Some("iterator"));
        let second = symbols.create(Some("iterator"));
        let global_a = symbols.for_key("iterator");
        let global_b = symbols.for_key("iterator");
        assert_ne!(first, second);
        assert_eq!(global_a, global_b);
        assert_eq!(symbols.description(first), Some("iterator"));
        assert_eq!(symbols.key_for(global_a), Some("iterator"));
        assert_eq!(symbols.key_for(first), None);
        // Well-known symbols are seeded first; the three created here follow.
        assert_eq!(symbols.len(), well_known + 3);
    }

    #[test]
    fn iterator_symbol_is_canonical_within_an_isolate() {
        let mut symbols = SymbolRegistry::new();
        let first = symbols.iterator();
        let second = symbols.iterator();
        assert_eq!(first, second);
        assert_eq!(symbols.description(first), Some("Symbol.iterator"));
    }

    #[test]
    fn dynamic_object_stores_and_replaces_properties() {
        let mut object = DynamicObject::new();
        assert!(object.is_empty());
        assert_eq!(object.set("answer", Any::int(41)), None);
        assert_eq!(object.get("answer").and_then(Any::as_int), Some(41));
        assert_eq!(
            object.set("answer", Any::int(42)).and_then(Any::as_int),
            Some(41)
        );
        assert!(object.contains("answer"));
        assert_eq!(object.remove("answer").and_then(Any::as_int), Some(42));
        assert_eq!(object.len(), 0);
    }

    #[test]
    fn dynamic_object_keeps_symbol_properties_separate_from_string_properties() {
        let mut symbols = SymbolRegistry::new();
        let iterator = symbols.iterator();
        let mut object = DynamicObject::new();
        object.set("Symbol.iterator", Any::int(1));
        object.set_symbol(iterator, Any::int(2));

        assert_eq!(object.get("Symbol.iterator").and_then(Any::as_int), Some(1));
        assert_eq!(object.get_symbol(iterator).and_then(Any::as_int), Some(2));
        assert_eq!(object.len(), 1);
    }

    #[test]
    fn dynamic_object_stores_callable_symbol_properties() {
        let mut symbols = SymbolRegistry::new();
        let iterator = symbols.iterator();
        let mut object = DynamicObject::new();
        let function = FunctionHandle::new(17, Some(0x2000));

        assert_eq!(object.set_symbol_function(iterator, function), None);
        assert_eq!(object.get_symbol_function(iterator), Some(function));
        assert_eq!(object.object_references().collect::<Vec<_>>(), vec![0x2000]);
    }

    #[test]
    fn dynamic_object_stores_callable_string_properties() {
        let mut object = DynamicObject::new();
        let function = FunctionHandle::new(18, Some(0x3000));
        assert_eq!(object.set_function("get", function), None);
        assert_eq!(object.get_function("get"), Some(function));
        assert_eq!(object.object_references().collect::<Vec<_>>(), vec![0x3000]);
    }

    #[test]
    fn array_storage_is_contiguous_and_bounds_checked() {
        let mut array = ArrayStorage::with_length(2);
        assert_eq!(array.len(), 2);
        // New slots are holes (sparse-array semantics), not integer zeros.
        assert!(array.get(0).is_some_and(Any::is_hole));
        assert!(array.set(1, Any::int(7)).is_some_and(Any::is_hole));
        assert_eq!(array.get(1).and_then(Any::as_int), Some(7));
        assert_eq!(array.get(2), None);
        assert_eq!(array.set(2, Any::int(9)), None);
        assert_eq!(array.push(Any::int(11)), 2);
        assert_eq!(array.pop().and_then(Any::as_int), Some(11));
        array.resize(4);
        assert_eq!(array.len(), 4);
        assert_eq!(array.iter().count(), 4);
        array.resize(1);
        assert_eq!(array.len(), 1);
        assert!(array.insert(1, Any::int(13)));
        assert_eq!(array.remove(1).and_then(Any::as_int), Some(13));
        assert!(!array.insert(3, Any::int(14)));
    }

    #[test]
    fn array_iterator_preserves_index_order_and_end_state() {
        let mut array = ArrayStorage::with_length(3);
        array.set(0, Any::int(10));
        array.set(1, Any::int(20));
        array.set(2, Any::int(30));
        let mut iterator = ArrayIterator::new();
        assert_eq!(iterator.next(&array).and_then(Any::as_int), Some(10));
        assert_eq!(iterator.next(&array).and_then(Any::as_int), Some(20));
        assert_eq!(iterator.next(&array).and_then(Any::as_int), Some(30));
        assert!(iterator.is_done(&array));
        assert_eq!(iterator.next(&array), None);
    }

    #[test]
    fn byte_buffer_is_contiguous_and_bounds_checked() {
        let mut buffer = ByteBuffer::new(3);
        assert_eq!(buffer.len(), 3);
        assert_eq!(buffer.get(0), Some(0));
        assert!(buffer.set(1, 0xab));
        assert_eq!(buffer.get(1), Some(0xab));
        assert!(!buffer.set(3, 1));
        assert_eq!(buffer.get(3), None);
        assert_eq!(buffer.as_slice(), &[0, 0xab, 0]);
        let mut typed = ByteBuffer::new(16);
        assert!(typed.write_u16(0, 0x1234));
        assert_eq!(typed.read_u16(0), Some(0x1234));
        assert!(typed.write_u32(2, 0xdead_beef));
        assert_eq!(typed.read_u32(2), Some(0xdead_beef));
        assert!(typed.write_f64(8, 3.5));
        assert_eq!(typed.read_f64(8), Some(3.5));
        assert!(!typed.write_u32(14, 1));
        let date = DateValue::from_millis(1_700_000_000_123);
        assert!(date.is_valid());
        assert_eq!(date.millis(), Some(1_700_000_000_123));
        assert_eq!(
            date.compare(DateValue::from_millis(1_700_000_000_124)),
            Some(std::cmp::Ordering::Less)
        );
        assert_eq!(DateValue::from_millis(0).utc_date(), Some((1970, 1, 1)));
        assert_eq!(DateValue::from_millis(0).weekday(), Some(4));
        assert_eq!(DateValue::from_millis(0).ordinal(), Some(1));
        assert_eq!(
            DateValue::from_millis(1_700_000_000_000).utc_date(),
            Some((2023, 11, 14))
        );
        assert_eq!(
            DateValue::from_millis(1_700_000_000_000).ordinal(),
            Some(318)
        );
        assert_eq!(
            DateValue::from_millis(3_723_004).utc_time(),
            Some((1, 2, 3, 4))
        );
        assert_eq!(
            DateValue::from_millis(-1).utc_time(),
            Some((23, 59, 59, 999))
        );
        assert_eq!(
            DateValue::from_millis(3_723_004).iso_datetime().as_deref(),
            Some("1970-01-01T01:02:03.004Z")
        );
        assert_eq!(
            DateValue::parse_iso_datetime("1970-01-01T01:02:03.004Z")
                .and_then(DateValue::iso_datetime)
                .as_deref(),
            Some("1970-01-01T01:02:03.004Z")
        );
        assert!(DateValue::parse_iso_datetime("1970-01-01T24:00:00.000Z").is_none());
        assert_eq!(
            DateValue::from_millis(0).iso_date().as_deref(),
            Some("1970-01-01")
        );
        assert_eq!(
            DateValue::parse_iso_date("2023-11-14")
                .and_then(DateValue::iso_date)
                .as_deref(),
            Some("2023-11-14")
        );
        assert!(DateValue::parse_iso_date("2023-02-29").is_none());
        assert!(DateValue::parse_iso_date("bad-date").is_none());
        assert_eq!(DateValue::invalid().compare(date), None);
        let view = ByteView::new(typed.len(), 2, 8).unwrap();
        assert_eq!(view.read_u32(&typed, 0), Some(0xdead_beef));
        assert!(view.write_u32(&mut typed, 4, 7));
        assert_eq!(typed.read_u32(6), Some(7));
        assert!(!view.write_u32(&mut typed, 5, 8));
        assert!(ByteView::new(typed.len(), 15, 2).is_none());
        // Two u32 elements at byte offset 4 — the length counts elements,
        // as it does in JS, so this is eight bytes rather than eight.
        let array = TypedArrayView::new(typed.len(), 4, 2, TypedElement::U32).unwrap();
        assert_eq!(array.len(), 2);
        assert_eq!(array.byte_len(), 8);
        // Asking for more elements than the buffer can hold is rejected.
        assert!(TypedArrayView::new(typed.len(), 4, 8, TypedElement::U32).is_none());
        assert!(array.write_u32(&mut typed, 1, 0xcafe));
        assert_eq!(array.read_u32(&typed, 1), Some(0xcafe));
        assert!(!array.write_u32(&mut typed, 2, 1));
        assert!(TypedArrayView::new(typed.len(), 1, 4, TypedElement::U32).is_none());
        assert!(TypedArrayView::new(typed.len(), 0, 6, TypedElement::U32).is_none());
        let bytes = TypedArrayView::new(typed.len(), 0, 4, TypedElement::U8).unwrap();
        assert!(bytes.write_u8(&mut typed, 0, 0x7f));
        assert_eq!(bytes.read_u8(&typed, 0), Some(0x7f));
        let shorts = TypedArrayView::new(typed.len(), 0, 4, TypedElement::U16).unwrap();
        assert!(shorts.write_u16(&mut typed, 1, 0xbeef));
        assert_eq!(shorts.read_u16(&typed, 1), Some(0xbeef));
        // One f64 element at byte offset 8: eight bytes, filling the rest.
        let floats = TypedArrayView::new(typed.len(), 8, 1, TypedElement::F64).unwrap();
        assert!(floats.write_f64(&mut typed, 0, 1.25));
        assert_eq!(floats.read_f64(&typed, 0), Some(1.25));
        let data = DataView::new(typed.len(), 1, 10).unwrap();
        assert!(data.set_u16(&mut typed, 1, 0x1234, true));
        assert_eq!(data.get_u16(&typed, 1, true), Some(0x1234));
        assert_eq!(data.get_u16(&typed, 1, false), Some(0x3412));
        assert!(data.set_u32(&mut typed, 3, 0xdead_beef, false));
        assert_eq!(data.get_u32(&typed, 3, false), Some(0xdead_beef));
        assert!(data.set_f64(&mut typed, 2, -3.5, true));
        assert_eq!(data.get_f64(&typed, 2, true), Some(-3.5));
        assert!(!data.set_u32(&mut typed, 7, 1, true));
    }

    #[test]
    fn ordered_map_preserves_insertion_order_and_updates_in_place() {
        let mut map = OrderedMap::new();
        let key = |candidate: Any, wanted: i64| candidate.as_int() == Some(wanted);
        assert_eq!(
            map.insert(Any::int(2), Any::int(20), 2, |k| key(k, 2)),
            None
        );
        assert_eq!(
            map.insert(Any::int(1), Any::int(10), 1, |k| key(k, 1)),
            None
        );
        assert_eq!(
            map.insert(Any::int(2), Any::int(22), 2, |k| key(k, 2))
                .and_then(Any::as_int),
            Some(20)
        );
        assert_eq!(map.get(2, |k| key(k, 2)).and_then(Any::as_int), Some(22));
        let values: Vec<i64> = map.iter().filter_map(|(_, value)| value.as_int()).collect();
        assert_eq!(values, vec![22, 10]);
        assert_eq!(
            map.remove(1, |k| key(k, 1))
                .map(|(_, value)| value.as_int()),
            Some(Some(10))
        );
        assert_eq!(map.len(), 1);
    }

    #[test]
    fn ordered_map_compacts_tombstones_without_changing_order() {
        let mut map = OrderedMap::new();
        for key in 0..12 {
            map.insert(Any::int(key), Any::int(key * 10), key as u64, |candidate| {
                candidate.as_int() == Some(key)
            });
        }
        for key in 0..10 {
            assert!(map
                .remove(key as u64, |candidate| candidate.as_int() == Some(key))
                .is_some());
        }
        map.insert(Any::int(12), Any::int(120), 12, |candidate| {
            candidate.as_int() == Some(12)
        });
        let keys: Vec<i64> = map.iter().filter_map(|(key, _)| key.as_int()).collect();
        assert_eq!(keys, vec![10, 11, 12]);
    }

    #[test]
    fn map_and_set_iterators_follow_live_insertion_order() {
        let mut map = OrderedMap::new();
        for value in 1..=3 {
            map.insert(Any::int(value), Any::int(value * 10), value as u64, |key| {
                key.as_int() == Some(value)
            });
        }
        let mut map_iterator = MapIterator::new();
        assert_eq!(
            map_iterator.next(&map).map(|(_, value)| value.as_int()),
            Some(Some(10))
        );
        assert_eq!(
            map_iterator.next(&map).map(|(_, value)| value.as_int()),
            Some(Some(20))
        );

        let mut set_iterator = SetIterator::new();
        assert_eq!(
            set_iterator.next(&map).and_then(|value| value.as_int()),
            Some(1)
        );
        assert_eq!(
            set_iterator.next(&map).and_then(|value| value.as_int()),
            Some(2)
        );
        assert_eq!(
            set_iterator.next(&map).and_then(|value| value.as_int()),
            Some(3)
        );
        assert_eq!(set_iterator.next(&map), None);
    }

    #[test]
    fn ordered_map_probes_collisions_and_reuses_deleted_slots() {
        let mut map = OrderedMap::new();
        for value in 0..6 {
            map.insert(Any::int(value), Any::int(value * 10), 1, |key| {
                key.as_int() == Some(value)
            });
        }
        assert_eq!(
            map.get(1, |key| key.as_int() == Some(4))
                .and_then(Any::as_int),
            Some(40)
        );
        assert_eq!(
            map.remove(1, |key| key.as_int() == Some(2))
                .and_then(|(_, value)| value.as_int()),
            Some(20)
        );
        map.insert(Any::int(9), Any::int(90), 1, |key| key.as_int() == Some(9));
        assert_eq!(
            map.get(1, |key| key.as_int() == Some(9))
                .and_then(Any::as_int),
            Some(90)
        );
        assert_eq!(map.len(), 6);
    }

    #[test]
    fn dynamic_object_keeps_string_keys_in_insertion_order() {
        let mut object = DynamicObject::new();
        object.set("b", Any::int(2));
        object.set("a", Any::int(1));
        object.set("c", Any::int(3));
        assert_eq!(object.keys().collect::<Vec<_>>(), ["b", "a", "c"]);
        // Overwriting keeps position.
        object.set("a", Any::int(10));
        assert_eq!(object.keys().collect::<Vec<_>>(), ["b", "a", "c"]);
        assert_eq!(object.get("a").and_then(Any::as_int), Some(10));
        // Removal preserves the order of the survivors.
        object.remove("b");
        assert_eq!(object.keys().collect::<Vec<_>>(), ["a", "c"]);
    }

    #[test]
    fn dynamic_object_freeze_rejects_adds_and_mutations() {
        let mut object = DynamicObject::new();
        object.set("a", Any::int(1));
        object.freeze();
        assert!(object.is_frozen());
        // Neither a new key nor an overwrite takes effect once frozen.
        assert_eq!(object.set("b", Any::int(2)), None);
        assert_eq!(object.set("a", Any::int(9)), None);
        assert_eq!(object.remove("a"), None);
        assert_eq!(object.keys().collect::<Vec<_>>(), ["a"]);
        assert_eq!(object.get("a").and_then(Any::as_int), Some(1));
    }

    #[test]
    fn dynamic_object_tracks_its_prototype_link() {
        let mut object = DynamicObject::new();
        assert_eq!(object.prototype(), None);
        object.set_prototype(Some(Any::object(0x2000)));
        assert_eq!(object.prototype().and_then(Any::as_object), Some(0x2000));
    }
}
