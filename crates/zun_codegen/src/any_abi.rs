//! Two-word carrier used when managed `Any` values cross the JIT boundary.

use zun_il::JitKind;

/// Native layout of the two-word managed `Any` carrier, derived from
/// [`zun_core::Any`] (whose fields are private to `zun_core`) rather than restated.
pub const TAG_OFFSET: i32 = zun_core::ANY_TAG_OFFSET as i32;
pub const PAYLOAD_OFFSET: i32 = zun_core::ANY_PAYLOAD_OFFSET as i32;
pub const CARRIER_SIZE: u32 = zun_core::ANY_SIZE as u32;
pub const CARRIER_ALIGN_SHIFT: u8 = zun_core::ANY_ALIGN.trailing_zeros() as u8;

/// Bytes per machine word of the carrier and of the dynamic-access buffer.
const WORD_BYTES: usize = 8;
/// Words per carrier: tag word, then payload word.
pub const CARRIER_WORDS: usize = CARRIER_SIZE as usize / WORD_BYTES;

// Compiled code moves the carrier as two full 8-byte words and the Rust boundary
// uses `JitAnyAbi`; every view must agree with `Any`'s real layout, or the build
// breaks here instead of corrupting memory.
const _: () = {
    assert!(zun_core::ANY_ALIGN.is_power_of_two());
    assert!(TAG_OFFSET as usize == core::mem::offset_of!(JitAnyAbi, tag));
    assert!(PAYLOAD_OFFSET as usize == core::mem::offset_of!(JitAnyAbi, payload));
    assert!(CARRIER_SIZE as usize == core::mem::size_of::<JitAnyAbi>());
    assert!(1usize << CARRIER_ALIGN_SHIFT == core::mem::align_of::<JitAnyAbi>());
    // The tag travels as a full word, so the payload starts one word after it.
    assert!(PAYLOAD_OFFSET == TAG_OFFSET + WORD_BYTES as i32);
    assert!(CARRIER_SIZE as usize == 2 * WORD_BYTES);
};

/// Word layout of the `zun_jit_dyn_access` buffer: receiver, value and result, each
/// an `Any` carrier (tag word, payload word). The emitter (`translate::dynamic`) and
/// the host reader (`zun_vm::jit_bridge`) both index through these.
pub const DYN_BUF_RECEIVER_WORD: usize = 0;
pub const DYN_BUF_VALUE_WORD: usize = DYN_BUF_RECEIVER_WORD + CARRIER_WORDS;
pub const DYN_BUF_RESULT_WORD: usize = DYN_BUF_VALUE_WORD + CARRIER_WORDS;
pub const DYN_BUF_WORDS: usize = 6;

// The parts and the total cannot drift apart.
const _: () = {
    assert!(DYN_BUF_RECEIVER_WORD == 0);
    assert!(DYN_BUF_RESULT_WORD + CARRIER_WORDS == DYN_BUF_WORDS);
};

/// Word layout of the `zun_jit_call_builtin` buffer: one `(kind, tag, payload)`
/// triple per operand, then the result as an `Any` carrier (tag word, payload
/// word). `kind` is the operand's [`JitKind::to_byte`] code, so the host rebuilds
/// the very `Value` the interpreter would have had on its stack: a typed operand
/// carries its raw bits in `payload` (and `0` in `tag`), an `any` operand carries
/// its carrier words (and `kind` is `JitKind::Other`'s byte). The emitter
/// (`translate::builtins`) and the host reader (`zun_vm::jit_bridge`) both index
/// through these.
pub const BUILTIN_ARG_WORDS: usize = 3;
pub const BUILTIN_ARG_KIND_WORD: usize = 0;
pub const BUILTIN_ARG_TAG_WORD: usize = 1;
pub const BUILTIN_ARG_PAYLOAD_WORD: usize = 2;

/// Word index of operand `index`'s triple.
pub const fn builtin_arg_word(index: usize) -> usize {
    index * BUILTIN_ARG_WORDS
}

/// Word index of the result carrier of a call with `argc` operands.
pub const fn builtin_result_word(argc: usize) -> usize {
    argc * BUILTIN_ARG_WORDS
}

/// Total words of the buffer of a call with `argc` operands.
pub const fn builtin_buf_words(argc: usize) -> usize {
    builtin_result_word(argc) + CARRIER_WORDS
}

/// Byte offset of a buffer word.
pub const fn dyn_buf_byte(word: usize) -> i32 {
    (word * WORD_BYTES) as i32
}

/// Number of machine words occupied by one logical JIT argument.
#[inline]
pub const fn abi_word_count(kind: JitKind) -> usize {
    if matches!(kind, JitKind::Other) {
        2
    } else {
        1
    }
}

/// Whether a kind's packed word is the address of a GC-managed heap object that
/// must be rooted (via `zun_gc::Obj::from_addr`) while native code runs.
///
/// This is the single source of truth for "is this `JitKind` a GC reference" in
/// the Rust entry points (`call_packed*`, `call_osr*`). Per kind:
/// - `Object`, `Array`: heap object addresses, moved/freed by the collector.
/// - `String`: an index into the append-only `Heap::strings` table, which is
///   neither collected nor moved, so no rooting is needed.
/// - `Function`: a one-word method rid (closures are excluded by eligibility).
/// - `Num`, `Bool`: scalars.
/// - `Other`: the two-word `Any` carrier, handled by [`collect_native_roots`]; its
///   payload is a reference only under `zun_core::AnyTag::MANAGED_REFERENCE`.
///
/// When adding a `JitKind`, decide it here; the match is deliberately exhaustive.
#[inline]
pub const fn is_gc_reference(kind: JitKind) -> bool {
    match kind {
        JitKind::Object | JitKind::Array => true,
        JitKind::Num(_)
        | JitKind::Bool
        | JitKind::String
        | JitKind::Function
        | JitKind::Other => false,
    }
}

/// Collect the GC roots held by packed argument words for a native call.
///
/// With `carrier_any == true`, `words` use the ABI layout (`Other` occupies two
/// words, see [`abi_word_count`]) and an `Any` carrier with an invalid tag is
/// rejected with [`crate::JitError::InvalidAnyTag`]; an `Object`-tagged carrier
/// contributes its payload. With `carrier_any == false` every kind occupies one
/// word (`call_packed`, which refuses `Other`) and `Other` carries nothing. The OSR
/// entries pass `true`: an `any` local is two words there as well.
/// Null (zero) addresses are never rooted.
pub(crate) fn collect_native_roots(
    kinds: &[JitKind],
    words: &[u64],
    carrier_any: bool,
) -> Result<Vec<zun_gc::Obj>, crate::JitError> {
    let mut roots = Vec::new();
    walk_native_roots(kinds, words, carrier_any, &mut |object| roots.push(object))?;
    Ok(roots)
}

/// The same walk, writing managed **addresses** into storage the caller owns.
///
/// This is what a per-call entry point uses: `RootArray::from_addresses` hands
/// it recycled storage and the walk fills it, so rooting the arguments of a hot
/// call allocates nothing. Addresses are what the registry stores anyway.
pub(crate) fn push_native_root_addresses(
    kinds: &[JitKind],
    words: &[u64],
    carrier_any: bool,
    out: &mut Vec<usize>,
) -> Result<(), crate::JitError> {
    walk_native_roots(kinds, words, carrier_any, &mut |object| {
        out.push(object.addr() as usize)
    })
}

/// Report every managed reference the packed words carry, in order.
fn walk_native_roots(
    kinds: &[JitKind],
    words: &[u64],
    carrier_any: bool,
    report: &mut impl FnMut(zun_gc::Obj),
) -> Result<(), crate::JitError> {
    let mut cursor = 0usize;
    for &kind in kinds {
        let Some(&word) = words.get(cursor) else {
            break;
        };
        if is_gc_reference(kind) {
            if word != 0 {
                report(unsafe { zun_gc::Obj::from_addr(word as *mut u64) });
            }
        } else if carrier_any && matches!(kind, JitKind::Other) {
            let payload = words.get(cursor + 1).copied().unwrap_or(0);
            let carrier = JitAnyAbi::from_raw_words(word, payload);
            if carrier.into_any().is_none() {
                return Err(crate::JitError::InvalidAnyTag(word));
            }
            if let Some(object) = carrier.managed_root() {
                report(object);
            }
        }
        cursor += if carrier_any { abi_word_count(kind) } else { 1 };
    }
    Ok(())
}

/// C-ABI representation of [`zun_core::Any`].
///
/// The tag and payload are intentionally separate machine words. Keeping this
/// carrier explicit prevents the typed JIT from treating the 16-byte dynamic
/// value as a single `i64` and losing object-reference metadata.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JitAnyAbi {
    /// Stable [`zun_core::AnyTag`] discriminant in the low byte.
    pub tag: u64,
    /// Payload word (integer bits, string handle, or managed address).
    pub payload: u64,
}

impl JitAnyAbi {
    /// Return the carrier as the two machine words used by the JIT boundary.
    pub const fn raw_words(self) -> (u64, u64) {
        (self.tag, self.payload)
    }

    /// Reconstruct a carrier from its two machine words without validating the
    /// dynamic tag. Validation remains available through [`into_any`].
    pub const fn from_raw_words(tag: u64, payload: u64) -> Self {
        Self { tag, payload }
    }

    /// Encode a runtime `Any` value for a native call boundary.
    pub const fn from_any(value: zun_core::Any) -> Self {
        let (tag, payload) = value.raw_parts();
        Self {
            tag: tag as u64,
            payload,
        }
    }

    /// Validate and decode a carrier returned by native/JIT code.
    pub const fn into_any(self) -> Option<zun_core::Any> {
        zun_core::Any::from_raw_parts(self.tag as u8, self.payload)
    }

    /// Whether the tag word names a managed-reference payload. Derived from
    /// [`zun_core::AnyTag::is_managed_reference`], the single definition the
    /// emitted `bits | obj` split also uses.
    pub fn is_managed_reference(self) -> bool {
        u8::try_from(self.tag)
            .ok()
            .and_then(zun_core::AnyTag::from_raw)
            .is_some_and(zun_core::AnyTag::is_managed_reference)
    }

    /// Append the payload as a GC root when this carrier contains an object.
    /// The tag must be inspected before the payload is interpreted as an
    /// address; integers, strings, and null are not managed object pointers.
    pub fn append_managed_root(self, roots: &mut Vec<zun_gc::Obj>) {
        roots.extend(self.managed_root());
    }

    /// The managed reference this carrier holds, if it holds one. The form a
    /// caller that is not collecting into a `Vec` uses.
    pub fn managed_root(self) -> Option<zun_gc::Obj> {
        (self.is_managed_reference() && self.payload != 0)
            .then(|| unsafe { zun_gc::Obj::from_addr(self.payload as *mut u64) })
    }

    /// Rewrite an object payload after a moving collection.
    pub fn rewrite_managed_payload(&mut self, relocation: &zun_gc::RelocationMap) -> bool {
        if !self.is_managed_reference() || self.payload == 0 {
            return false;
        }
        let mapped = relocation.relocate_address(self.payload as usize);
        if mapped == self.payload as usize {
            return false;
        }
        self.payload = mapped as u64;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::{
        abi_word_count, JitAnyAbi, CARRIER_ALIGN_SHIFT, CARRIER_SIZE, PAYLOAD_OFFSET, TAG_OFFSET,
    };
    use zun_il::{JitKind, NumKind};

    #[test]
    fn any_carrier_width_is_two_words() {
        assert_eq!(abi_word_count(JitKind::Other), 2);
        assert_eq!(abi_word_count(JitKind::Num(NumKind::I64)), 1);
    }

    #[test]
    fn gc_reference_predicate_covers_object_and_array_only() {
        use super::is_gc_reference;
        assert!(is_gc_reference(JitKind::Object));
        assert!(is_gc_reference(JitKind::Array));
        for kind in [
            JitKind::String,
            JitKind::Function,
            JitKind::Other,
            JitKind::Bool,
            JitKind::Num(NumKind::F64),
        ] {
            assert!(!is_gc_reference(kind));
        }
    }

    #[test]
    fn root_set_includes_arrays_and_object_tagged_carriers() {
        use super::collect_native_roots;
        let kinds = [
            JitKind::Num(NumKind::I64),
            JitKind::Array,
            JitKind::String,
            JitKind::Other,
            JitKind::Object,
        ];
        let carrier = JitAnyAbi::from_any(zun_core::Any::object(0x3000));
        let words = [7, 0x1000, 0x55, carrier.tag, carrier.payload, 0x2000];
        let roots = collect_native_roots(&kinds, &words, true).unwrap();
        let addrs: Vec<usize> = roots.iter().map(|o| o.addr() as usize).collect();
        assert_eq!(addrs, vec![0x1000, 0x3000, 0x2000]);

        // One word per kind (OSR locals): `Other` carries nothing.
        let packed = [7, 0x1000, 0x55, 0, 0x2000];
        let roots = collect_native_roots(&kinds, &packed, false).unwrap();
        let addrs: Vec<usize> = roots.iter().map(|o| o.addr() as usize).collect();
        assert_eq!(addrs, vec![0x1000, 0x2000]);

        // Invalid carrier tag is an error on the carrier layout.
        let bad = [7, 0x1000, 0x55, 255, 0, 0x2000];
        assert!(matches!(
            collect_native_roots(&kinds, &bad, true),
            Err(crate::JitError::InvalidAnyTag(255))
        ));
    }

    #[test]
    fn collection_keeps_rooted_array_argument_alive() {
        use super::collect_native_roots;
        let mut heap = zun_gc::Heap::new();
        let array = heap.alloc_array(0);
        heap.array_push(array, zun_core::Any::int(41));
        heap.array_push(array, zun_core::Any::int(42));
        let garbage_a = heap.alloc(1, zun_gc::RuntimeKind::TypedInstance, 0);
        let garbage_b = heap.alloc(1, zun_gc::RuntimeKind::TypedInstance, 0);
        let _ = (garbage_a, garbage_b);
        let handle = heap.intern_string("kept");

        let kinds = [JitKind::Array, JitKind::String];
        let words = [array.addr() as u64, u64::from(handle)];
        let roots = collect_native_roots(&kinds, &words, false).unwrap();
        let _scope = zun_gc::RootArray::from_objects(roots);
        let freed = unsafe {
            heap.collect_with_native_roots(&[], &|_| std::rc::Rc::from(Vec::new()))
        };
        assert_eq!(freed, 2, "only the two unrooted objects are reclaimed");
        assert_eq!(heap.live_count(), 1);
        assert_eq!(heap.array_len(array), Some(2));
        assert_eq!(heap.array_get(array, 1), Some(zun_core::Any::int(42)));
        assert_eq!(heap.try_string(handle).map(|s| s.to_string()), Some("kept".into()));
    }

    #[test]
    fn carrier_roundtrips_any_without_collapsing_two_words() {
        assert_eq!(TAG_OFFSET, 0);
        assert_eq!(PAYLOAD_OFFSET, 8);
        assert_eq!(CARRIER_SIZE, 16);
        assert_eq!(CARRIER_ALIGN_SHIFT, 3);
        let value = zun_core::Any::object(0x1234);
        let carrier = JitAnyAbi::from_any(value);
        assert_eq!(carrier.into_any(), Some(value));
        assert_eq!(core::mem::size_of::<JitAnyAbi>(), 16);
        assert_eq!(core::mem::align_of::<JitAnyAbi>(), 8);
        assert_eq!(
            JitAnyAbi {
                tag: 255,
                payload: 0
            }
            .into_any(),
            None
        );
        let words = carrier.raw_words();
        assert_eq!(JitAnyAbi::from_raw_words(words.0, words.1), carrier);
    }

    #[test]
    fn carrier_exposes_and_rewrites_managed_object_payloads() {
        let old = 0x1000usize;
        let new = 0x2000usize;
        let mut carrier = JitAnyAbi {
            tag: zun_core::AnyTag::Object as u64,
            payload: old as u64,
        };
        let mut roots = Vec::new();
        carrier.append_managed_root(&mut roots);
        assert_eq!(roots[0].addr() as usize, old);

        let mut relocation = zun_gc::RelocationMap::new();
        relocation.insert_addresses(old, new);
        assert!(carrier.rewrite_managed_payload(&relocation));
        assert_eq!(carrier.payload, new as u64);
    }
}
