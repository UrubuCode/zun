//! JIT runtime thunks for dynamic arrays, dates, Math, Number and class statics.
//!
//! These `extern "C"` symbols are linked into generated native code by address
//! (see `Jit::build_*_builder` in `lib.rs`). Signatures, visibility and
//! attributes are the FFI contract and must not change.

use crate::JitAnyAbi;

#[inline]
pub extern "C" fn zun_jit_date_year(millis: i64) -> i32 {
    zun_core::DateValue::from_millis(millis)
        .utc_date()
        .unwrap()
        .0
}

/// Read a GC-owned array length without allocating or collecting.
/// Mutating and allocating array operations remain Tier 0 until JIT stack-map
/// and write-barrier support is available.
#[inline]
pub extern "C" fn zun_jit_array_length(address: i64) -> i64 {
    let object = unsafe { zun_gc::Obj::from_addr(address as *mut u64) };
    zun_gc::with_current_heap(|heap| heap.array_len(object).map(|len| len as i64).unwrap_or(-1))
}

/// Allocate an empty managed array without triggering collection.
#[inline]
pub extern "C" fn zun_jit_array_new(length: i64) -> i64 {
    if length < 0 {
        return 0;
    }
    zun_gc::with_current_heap_mut(|heap| heap.alloc_array(length as usize).addr() as i64)
}

/// The runtime-owned safepoint poll flag (CoreCLR's `g_TrapReturningThreads`).
///
/// Every compiled loop back-edge loads this word and calls [`zun_jit_osr_poll`]
/// only when it is non-zero. Whatever needs to interrupt or redirect running
/// compiled code (deopt, tiering, a future thread scheduler) sets it with
/// [`request_backedge_poll`]; the poll helper is the single place that reacts.
pub static ZUN_JIT_POLL_FLAG: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Number of times a compiled loop took the poll slow path (diagnostics, tests).
static POLL_HITS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Ask every running compiled loop to enter [`zun_jit_osr_poll`] at its next
/// back-edge.
pub fn request_backedge_poll() {
    ZUN_JIT_POLL_FLAG.store(1, std::sync::atomic::Ordering::SeqCst);
}

/// How many times a compiled back-edge has observed the poll flag.
pub fn backedge_poll_hits() -> u64 {
    POLL_HITS.load(std::sync::atomic::Ordering::Relaxed)
}

/// Cold path of a Tier 1 loop back-edge, reached only when the poll flag is set.
///
/// Frame replacement is intentionally not performed here yet; this is the
/// placeholder for deopt, tier transfer and cooperative scheduling. It consumes
/// the request so the loop returns to the flag-test-only fast path.
#[inline(never)]
pub extern "C" fn zun_jit_osr_poll() {
    POLL_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    ZUN_JIT_POLL_FLAG.store(0, std::sync::atomic::Ordering::SeqCst);
}

/// Read a numeric dynamic array element without allocating or collecting.
///
/// This helper is intentionally limited to numeric `Any` values. Array
/// mutation, allocation, and reference-valued elements remain Tier 0 until
/// their managed ABI and write-barrier contracts are lowered.
#[inline]
pub extern "C" fn zun_jit_array_load_f64(address: i64, index: i64) -> f64 {
    if index < 0 {
        return f64::NAN;
    }
    let object = unsafe { zun_gc::Obj::from_addr(address as *mut u64) };
    zun_gc::with_current_heap(|heap| {
        heap.array_get(object, index as usize)
            .and_then(|value| {
                value
                    .as_float()
                    .or_else(|| value.as_int().map(|value| value as f64))
            })
            .unwrap_or(f64::NAN)
    })
}

/// Read an unsigned 64-bit array element for the narrow typed-array ABI.
#[inline]
pub extern "C" fn zun_jit_array_load_u64(address: i64, index: i64) -> i64 {
    if index < 0 {
        return 0;
    }
    let object = unsafe { zun_gc::Obj::from_addr(address as *mut u64) };
    zun_gc::with_current_heap(|heap| {
        heap.array_get(object, index as usize)
            .and_then(|value| value.as_int())
            .unwrap_or(0)
    })
}

pub extern "C" fn zun_jit_array_load_i32(address: i64, index: i64) -> i32 {
    let object = unsafe { zun_gc::Obj::from_addr(address as *mut u64) };
    zun_gc::with_current_heap(|heap| {
        heap.array_get(object, index as usize)
            .and_then(|value| value.as_int())
            .map(|value| value as i32)
            .unwrap_or_default()
    })
}

/// Read a boolean dynamic-array element as the narrow i32 JIT boolean ABI.
#[inline]
pub extern "C" fn zun_jit_array_load_bool(address: i64, index: i64) -> i32 {
    if index < 0 {
        return 0;
    }
    let object = unsafe { zun_gc::Obj::from_addr(address as *mut u64) };
    zun_gc::with_current_heap(|heap| {
        heap.array_get(object, index as usize)
            .and_then(|value| value.as_bool())
            .unwrap_or(false) as i32
    })
}

/// Read an object-valued dynamic array element through the managed pointer ABI.
#[inline]
pub extern "C" fn zun_jit_array_load_object(address: i64, index: i64) -> i64 {
    if index < 0 {
        return 0;
    }
    let object = unsafe { zun_gc::Obj::from_addr(address as *mut u64) };
    zun_gc::with_current_heap(|heap| {
        heap.array_get(object, index as usize)
            .and_then(|value| value.as_object())
            .unwrap_or(0) as i64
    })
}

/// Store one element the way Tier 0's `StoreArray` does: a write at or past the
/// end extends the array and leaves the gap as holes (JS semantics), instead of
/// being refused. Every typed store thunk funnels through here so the compiled
/// store cannot disagree with the interpreter about the array's length.
///
/// A negative index is refused (Tier 0 treats it as malformed IL). Integrity
/// (`freeze`/`seal`) is not consulted here: Tier 0 raises a `TypeError`, which
/// this channel cannot signal, and `eligible::may_raise_unsignalled` keeps such a
/// store out of any protected region.
#[inline]
fn store_element(address: i64, index: i64, value: zun_core::Any) -> i32 {
    if index < 0 {
        return 0;
    }
    let object = unsafe { zun_gc::Obj::from_addr(address as *mut u64) };
    let index = index as usize;
    // An in-range write is the common case and costs one lookup; only a write at
    // or past the end pays for the extension, kept out of line.
    zun_gc::with_current_heap_mut(|heap| {
        if heap.array_set(object, index, value).is_some() {
            1
        } else {
            store_element_extending(heap, object, index, value)
        }
    })
}

/// The write the array's current length refused: extend, fill the gap with holes,
/// then store, exactly as Tier 0's `StoreArray` does.
#[cold]
#[inline(never)]
fn store_element_extending(
    heap: &mut zun_gc::Heap,
    object: zun_gc::Obj,
    index: usize,
    value: zun_core::Any,
) -> i32 {
    let Some(len) = heap.array_len(object) else {
        return 0;
    };
    if index >= len {
        heap.array_resize(object, index + 1);
        for gap in len..index {
            heap.array_set(object, gap, zun_core::Any::hole());
        }
    }
    heap.array_set(object, index, value).is_some() as i32
}

/// Store a numeric array element without allocating or collecting.
#[inline]
pub extern "C" fn zun_jit_array_store_f64(address: i64, index: i64, value: f64) -> i32 {
    store_element(address, index, zun_core::Any::float(value))
}

/// Store an unsigned 64-bit array element for the narrow typed-array ABI.
#[inline]
pub extern "C" fn zun_jit_array_store_u64(address: i64, index: i64, value: i64) -> i32 {
    store_element(address, index, zun_core::Any::int(value))
}

pub extern "C" fn zun_jit_array_store_i32(address: i64, index: i64, value: i32) -> i32 {
    store_element(address, index, zun_core::Any::int(value as i64))
}

/// Store a boolean dynamic-array element through the narrow i32 JIT ABI.
#[inline]
pub extern "C" fn zun_jit_array_store_bool(address: i64, index: i64, value: i32) -> i32 {
    store_element(address, index, zun_core::Any::bool(value != 0))
}

/// Store an object-valued dynamic array element and apply the write barrier.
/// A null reference is stored as `null`, as Tier 0 boxes it, not skipped.
#[inline]
pub extern "C" fn zun_jit_array_store_object(address: i64, index: i64, value: i64) -> i32 {
    if value == 0 {
        return store_element(address, index, zun_core::Any::null());
    }
    store_element(address, index, zun_core::Any::object(value as usize))
}

/// Store a managed object field and run the generational write barrier.
///
/// The body is only the cases the two addresses settle, and it calls nothing
/// except in tail position. That is deliberate and load-bearing: this is an
/// `extern "C"` function, so a single call in it that may unwind makes the
/// compiler guard the whole function (a frame pointer, an unwind-state store
/// and six saved registers on every store, taken or not), and a call that is
/// not a tail call keeps those registers saved for its sake. Both out-of-line
/// continuations are therefore `extern "C"` themselves (such a call cannot
/// unwind into its caller) and are reached by a jump.
#[inline]
pub extern "C" fn zun_jit_store_ref(address: i64, slot: i64, value: i64) -> i32 {
    if slot < 0 {
        return 0;
    }
    let Some(heap) = zun_gc::current_heap_ptr() else {
        return store_ref_general(address, slot, value);
    };
    let owner = unsafe { zun_gc::Obj::from_addr(address as *mut u64) };
    // SAFETY: `HeapScope` keeps the registered heap valid on this thread. The
    // shared borrow ends on this line, before an arm below takes `&mut` from
    // the same pointer.
    let need = unsafe { &*heap }.barrier_need(owner, value as u64);
    match need {
        zun_gc::BarrierNeed::Nothing => {
            owner.set_field(slot as usize, value as u64);
            1
        }
        zun_gc::BarrierNeed::RememberOwner => {
            owner.set_field(slot as usize, value as u64);
            store_ref_remember(heap, address)
        }
        zun_gc::BarrierNeed::Unknown => store_ref_general(address, slot, value),
    }
}

/// An old owner just received a young child: remember the owner.
#[inline(never)]
extern "C" fn store_ref_remember(heap: *mut zun_gc::Heap, address: i64) -> i32 {
    let owner = unsafe { zun_gc::Obj::from_addr(address as *mut u64) };
    // SAFETY: the caller read `heap` from the live `HeapScope` of this thread.
    unsafe { &mut *heap }.remember_old_owner(owner);
    1
}

/// The store whatever the heap's shape: no heap registered (which panics, as
/// it always has), the record barrier, or a barrier switch not read yet.
#[cold]
#[inline(never)]
extern "C" fn store_ref_general(address: i64, slot: i64, value: i64) -> i32 {
    let owner = unsafe { zun_gc::Obj::from_addr(address as *mut u64) };
    zun_gc::with_current_heap_mut(|heap| {
        heap.store_field(owner, slot as usize, value as u64, true);
        1
    })
}

/// Pop a numeric array element without allocating or collecting.
#[inline]
pub extern "C" fn zun_jit_array_pop_f64(address: i64) -> f64 {
    let object = unsafe { zun_gc::Obj::from_addr(address as *mut u64) };
    zun_gc::with_current_heap_mut(|heap| {
        heap.array_pop(object)
            .and_then(|value| {
                value
                    .as_float()
                    .or_else(|| value.as_int().map(|value| value as f64))
            })
            .unwrap_or(f64::NAN)
    })
}

/// Append a numeric array element and return the new length.
#[inline]
pub extern "C" fn zun_jit_array_push_f64(address: i64, value: f64) -> i64 {
    let object = unsafe { zun_gc::Obj::from_addr(address as *mut u64) };
    zun_gc::with_current_heap_mut(|heap| {
        heap.array_push(object, zun_core::Any::float(value))
            .map(|length| length as i64)
            .unwrap_or(-1)
    })
}

#[inline]
pub extern "C" fn zun_jit_array_pop_u64(address: i64) -> i64 {
    let object = unsafe { zun_gc::Obj::from_addr(address as *mut u64) };
    zun_gc::with_current_heap_mut(|heap| {
        heap.array_pop(object)
            .and_then(|value| value.as_int())
            .unwrap_or(0)
    })
}

pub extern "C" fn zun_jit_array_pop_i32(address: i64) -> i32 {
    let object = unsafe { zun_gc::Obj::from_addr(address as *mut u64) };
    zun_gc::with_current_heap_mut(|heap| {
        heap.array_pop(object)
            .and_then(|value| value.as_int())
            .unwrap_or_default() as i32
    })
}

#[inline]
pub extern "C" fn zun_jit_array_push_u64(address: i64, value: i64) -> i64 {
    let object = unsafe { zun_gc::Obj::from_addr(address as *mut u64) };
    zun_gc::with_current_heap_mut(|heap| {
        heap.array_push(object, zun_core::Any::int(value))
            .map(|length| length as i64)
            .unwrap_or(-1)
    })
}

pub extern "C" fn zun_jit_array_push_i32(address: i64, value: i32) -> i64 {
    let object = unsafe { zun_gc::Obj::from_addr(address as *mut u64) };
    zun_gc::with_current_heap_mut(|heap| {
        heap.array_push(object, zun_core::Any::int(value as i64))
            .map(|length| length as i64)
            .unwrap_or(-1)
    })
}

#[inline]
pub extern "C" fn zun_jit_array_pop_bool(address: i64) -> i32 {
    let object = unsafe { zun_gc::Obj::from_addr(address as *mut u64) };
    zun_gc::with_current_heap_mut(|heap| {
        heap.array_pop(object)
            .and_then(|value| value.as_bool())
            .unwrap_or(false) as i32
    })
}

#[inline]
pub extern "C" fn zun_jit_array_push_bool(address: i64, value: i32) -> i64 {
    let object = unsafe { zun_gc::Obj::from_addr(address as *mut u64) };
    zun_gc::with_current_heap_mut(|heap| {
        heap.array_push(object, zun_core::Any::bool(value != 0))
            .map(|length| length as i64)
            .unwrap_or(-1)
    })
}

#[inline]
pub extern "C" fn zun_jit_array_pop_object(address: i64) -> i64 {
    let object = unsafe { zun_gc::Obj::from_addr(address as *mut u64) };
    zun_gc::with_current_heap_mut(|heap| {
        heap.array_pop(object)
            .and_then(|value| value.as_object())
            .unwrap_or(0) as i64
    })
}

#[inline]
pub extern "C" fn zun_jit_array_push_object(address: i64, value: i64) -> i64 {
    let object = unsafe { zun_gc::Obj::from_addr(address as *mut u64) };
    let child = unsafe { zun_gc::Obj::from_addr(value as *mut u64) };
    zun_gc::with_current_heap_mut(|heap| {
        heap.array_push(object, zun_core::Any::object(child.addr() as usize))
            .map(|length| length as i64)
            .unwrap_or(-1)
    })
}

/// Copy one dynamic array element into the stable two-word JIT carrier.
///
/// The out-parameter ABI is intentional: it keeps `tag` and `payload`
/// independently addressable until Cranelift has a managed aggregate type and
/// precise reference metadata for dynamic values. The helper does not allocate
/// or collect, so the caller may safely keep the array reference live across
/// the call.
#[inline]
#[allow(clippy::missing_safety_doc)] // JIT thunk ABI; safety is the module-wide JIT calling contract
pub unsafe extern "C" fn zun_jit_array_load_any(
    address: i64,
    index: i64,
    out: *mut JitAnyAbi,
) -> i32 {
    if out.is_null() || index < 0 {
        return 0;
    }
    let object = unsafe { zun_gc::Obj::from_addr(address as *mut u64) };
    let Some(value) = zun_gc::with_current_heap(|heap| heap.array_get(object, index as usize))
    else {
        return 0;
    };
    unsafe { out.write(JitAnyAbi::from_any(value)) };
    1
}

/// `<kind>ArrayGetAny`: copy one typed-array element into the dynamic carrier.
///
/// The element is read by `Heap::typed_array_get_any`, the same function Tier 0's
/// `<kind>ArrayGetAny` runs, so both tiers box it identically. A read outside
/// the view (or of a non-view) writes nothing and answers 0: the caller seeds
/// the carrier as `undefined`. Like [`zun_jit_array_load_any`] it neither
/// allocates nor collects, so the view reference may stay live across the call.
#[inline]
#[allow(clippy::missing_safety_doc)] // JIT thunk ABI; safety is the module-wide JIT calling contract
pub unsafe extern "C" fn zun_jit_typed_array_get_any(
    address: i64,
    index: i64,
    out: *mut JitAnyAbi,
) -> i32 {
    if out.is_null() || index < 0 {
        return 0;
    }
    let object = unsafe { zun_gc::Obj::from_addr(address as *mut u64) };
    let Some(value) =
        zun_gc::with_current_heap(|heap| heap.typed_array_get_any(object, index as usize))
    else {
        return 0;
    };
    unsafe { out.write(JitAnyAbi::from_any(value)) };
    1
}

/// Store a dynamic two-word carrier into an array element.
///
/// The raw parts are validated before entering managed storage. This keeps
/// the dynamic ABI explicit while leaving aggregate stack lowering gated.
#[inline]
pub extern "C" fn zun_jit_array_store_any(address: i64, index: i64, tag: u64, payload: u64) -> i32 {
    let Some(value) = zun_core::Any::from_raw_parts(tag as u8, payload) else {
        return 0;
    };
    store_element(address, index, value)
}
#[inline]
pub extern "C" fn zun_jit_date_is_valid(millis: i64) -> i32 {
    zun_core::DateValue::from_millis(millis).millis().is_some() as i32
}
#[inline]
pub extern "C" fn zun_jit_date_month(millis: i64) -> i32 {
    zun_core::DateValue::from_millis(millis)
        .utc_date()
        .unwrap()
        .1 as i32
}
#[inline]
pub extern "C" fn zun_jit_date_day(millis: i64) -> i32 {
    zun_core::DateValue::from_millis(millis)
        .utc_date()
        .unwrap()
        .2 as i32
}
#[inline]
pub extern "C" fn zun_jit_date_hour(millis: i64) -> i32 {
    zun_core::DateValue::from_millis(millis)
        .utc_time()
        .unwrap()
        .0 as i32
}
#[inline]
pub extern "C" fn zun_jit_date_minute(millis: i64) -> i32 {
    zun_core::DateValue::from_millis(millis)
        .utc_time()
        .unwrap()
        .1 as i32
}
#[inline]
pub extern "C" fn zun_jit_date_second(millis: i64) -> i32 {
    zun_core::DateValue::from_millis(millis)
        .utc_time()
        .unwrap()
        .2 as i32
}
#[inline]
pub extern "C" fn zun_jit_date_millisecond(millis: i64) -> i32 {
    zun_core::DateValue::from_millis(millis)
        .utc_time()
        .unwrap()
        .3 as i32
}
#[inline]
pub extern "C" fn zun_jit_date_weekday(millis: i64) -> i32 {
    zun_core::DateValue::from_millis(millis).weekday().unwrap() as i32
}
#[inline]
pub extern "C" fn zun_jit_date_day_of_year(millis: i64) -> i32 {
    zun_core::DateValue::from_millis(millis).ordinal().unwrap() as i32
}

#[inline]
pub extern "C" fn zun_jit_math_abs(value: f64) -> f64 {
    value.abs()
}
#[inline]
pub extern "C" fn zun_jit_math_sqrt(value: f64) -> f64 {
    value.sqrt()
}
#[inline]
pub extern "C" fn zun_jit_math_cbrt(value: f64) -> f64 {
    value.cbrt()
}
#[inline]
pub extern "C" fn zun_jit_math_sign(value: f64) -> f64 {
    if value.is_nan() || value == 0.0 {
        value
    } else if value.is_sign_positive() {
        1.0
    } else {
        -1.0
    }
}
#[inline]
pub extern "C" fn zun_jit_math_floor(value: f64) -> f64 {
    value.floor()
}
#[inline]
pub extern "C" fn zun_jit_math_ceil(value: f64) -> f64 {
    value.ceil()
}
#[inline]
pub extern "C" fn zun_jit_math_round(value: f64) -> f64 {
    value.round()
}
#[inline]
pub extern "C" fn zun_jit_math_trunc(value: f64) -> f64 {
    value.trunc()
}
#[inline]
pub extern "C" fn zun_jit_math_sin(value: f64) -> f64 {
    value.sin()
}
#[inline]
pub extern "C" fn zun_jit_math_cos(value: f64) -> f64 {
    value.cos()
}
#[inline]
pub extern "C" fn zun_jit_math_exp(value: f64) -> f64 {
    value.exp()
}
#[inline]
pub extern "C" fn zun_jit_math_log(value: f64) -> f64 {
    value.ln()
}
#[inline]
pub extern "C" fn zun_jit_math_log10(value: f64) -> f64 {
    value.log10()
}
#[inline]
pub extern "C" fn zun_jit_math_log2(value: f64) -> f64 {
    value.log2()
}
#[inline]
pub extern "C" fn zun_jit_math_expm1(value: f64) -> f64 {
    value.exp_m1()
}
#[inline]
pub extern "C" fn zun_jit_math_log1p(value: f64) -> f64 {
    value.ln_1p()
}
#[inline]
pub extern "C" fn zun_jit_math_sinh(value: f64) -> f64 {
    value.sinh()
}
#[inline]
pub extern "C" fn zun_jit_math_cosh(value: f64) -> f64 {
    value.cosh()
}
#[inline]
pub extern "C" fn zun_jit_math_tanh(value: f64) -> f64 {
    value.tanh()
}
#[inline]
pub extern "C" fn zun_jit_math_asinh(value: f64) -> f64 {
    value.asinh()
}
#[inline]
pub extern "C" fn zun_jit_math_acosh(value: f64) -> f64 {
    value.acosh()
}
#[inline]
pub extern "C" fn zun_jit_math_atanh(value: f64) -> f64 {
    value.atanh()
}
#[inline]
pub extern "C" fn zun_jit_math_tan(value: f64) -> f64 {
    value.tan()
}
#[inline]
pub extern "C" fn zun_jit_math_min(left: f64, right: f64) -> f64 {
    left.min(right)
}
#[inline]
pub extern "C" fn zun_jit_math_max(left: f64, right: f64) -> f64 {
    left.max(right)
}
#[inline]
pub extern "C" fn zun_jit_math_pow(left: f64, right: f64) -> f64 {
    left.powf(right)
}
#[inline]
pub extern "C" fn zun_jit_math_atan2(left: f64, right: f64) -> f64 {
    left.atan2(right)
}
#[inline]
pub extern "C" fn zun_jit_math_hypot(left: f64, right: f64) -> f64 {
    left.hypot(right)
}
/// Read a class-static field as a raw i64, matching the field-slot encoding that
/// [`crate::shim::unpack_arg`] decodes (f64/f32 as bits, ints sign/zero handled by
/// the caller, object as address, string as handle). The `kind` is the field's
/// `JitKind` byte. Reads the shared heap statics store, so it sees interpreter
/// writes and vice versa.
#[inline]
pub extern "C" fn zun_jit_static_get(owner: i64, field: i64, kind: i64) -> i64 {
    use zun_il::{JitKind, NumKind};
    zun_gc::with_current_heap(|heap| {
        let any = heap.static_get(owner as u32, field as u32);
        match JitKind::from_byte(kind as u8) {
            JitKind::Num(NumKind::F64) => {
                any.and_then(|a| a.as_float()).unwrap_or(0.0).to_bits() as i64
            }
            JitKind::Num(NumKind::F32) => {
                (any.and_then(|a| a.as_float()).unwrap_or(0.0) as f32).to_bits() as i64
            }
            JitKind::Num(_) => any.and_then(|a| a.as_int()).unwrap_or(0),
            JitKind::Bool => any.and_then(|a| a.as_bool()).unwrap_or(false) as i64,
            JitKind::Object | JitKind::Array => any.and_then(|a| a.as_object()).unwrap_or(0) as i64,
            JitKind::String => any.and_then(|a| a.as_string()).unwrap_or(0) as i64,
            JitKind::Function | JitKind::Other => 0,
        }
    })
}

/// Write a class-static field from a raw i64 (the [`crate::shim::pack_result`]
/// encoding), tagging the stored `Any` by the field's `JitKind` so the
/// interpreter decodes it to the right value and the GC traces object/string
/// references. Writes the shared heap statics store.
#[inline]
pub extern "C" fn zun_jit_static_set(owner: i64, field: i64, raw: i64, kind: i64) {
    use zun_il::{JitKind, NumKind};
    zun_gc::with_current_heap_mut(|heap| {
        let any = match JitKind::from_byte(kind as u8) {
            JitKind::Num(NumKind::F64) => zun_core::Any::float(f64::from_bits(raw as u64)),
            JitKind::Num(NumKind::F32) => zun_core::Any::float(f32::from_bits(raw as u32) as f64),
            JitKind::Num(_) => zun_core::Any::int(raw),
            JitKind::Bool => zun_core::Any::bool(raw != 0),
            // A zero handle is `null`, which the interpreter stores as `Any::null`.
            JitKind::Object | JitKind::Array if raw == 0 => zun_core::Any::null(),
            JitKind::Object | JitKind::Array => zun_core::Any::object(raw as usize),
            JitKind::String => zun_core::Any::string(raw as u32),
            JitKind::Function | JitKind::Other => zun_core::Any::null(),
        };
        heap.static_set(owner as u32, field as u32, any);
    });
}

#[inline]
pub extern "C" fn zun_jit_math_fmod(left: f64, right: f64) -> f64 {
    // JS `%` remainder (truncated), matching the Tier 0 `a % b`: C `fmod`
    // semantics, including `fmod(finite, ±inf) == finite` and NaN for a zero or
    // infinite divisor. A Cranelift inline (`a - b*trunc(a/b)`) would diverge on
    // an infinite divisor, so the remainder goes through this libcall.
    left % right
}
#[inline]
pub extern "C" fn zun_jit_number_is_finite(value: f64) -> i32 {
    value.is_finite() as i32
}
#[inline]
pub extern "C" fn zun_jit_number_is_nan(value: f64) -> i32 {
    value.is_nan() as i32
}
#[inline]
pub extern "C" fn zun_jit_number_is_negative_zero(value: f64) -> i32 {
    (value == 0.0 && value.is_sign_negative()) as i32
}
#[inline]
pub extern "C" fn zun_jit_number_is_safe_integer(value: f64) -> i32 {
    (value.is_finite() && value.fract() == 0.0 && value.abs() <= 9_007_199_254_740_991.0) as i32
}

/// Truthiness of an `any` whose tag is `Object`: every object is truthy except a
/// zero BigInt, and a zero address (a `null` that lost its tag) is falsy. This is
/// the `Value::Object` arm of the interpreter's `is_truthy`; the helper reads the
/// heap and never allocates or collects.
#[inline]
pub extern "C" fn zun_jit_any_object_truthy(address: i64) -> i32 {
    if address == 0 {
        return 0;
    }
    let object = unsafe { zun_gc::Obj::from_addr(address as *mut u64) };
    zun_gc::with_current_heap(|heap| {
        !heap
            .bigint_value(object)
            .map(|big| big.is_zero())
            .unwrap_or(false)
    }) as i32
}

/// Push a dynamic two-word carrier onto an array, returning the new length (or
/// `-1` for an invalid tag or receiver). The carrier is validated before it enters
/// managed storage, like [`zun_jit_array_store_any`].
#[inline]
pub extern "C" fn zun_jit_array_push_any(address: i64, tag: u64, payload: u64) -> i64 {
    let Some(value) = zun_core::Any::from_raw_parts(tag as u8, payload) else {
        return -1;
    };
    let object = unsafe { zun_gc::Obj::from_addr(address as *mut u64) };
    zun_gc::with_current_heap_mut(|heap| {
        heap.array_push(object, value)
            .map(|length| length as i64)
            .unwrap_or(-1)
    })
}
