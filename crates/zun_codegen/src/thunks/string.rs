//! JIT runtime thunks for string operations.
//!
//! These `extern "C"` symbols are linked into generated native code by address
//! (see `Jit::build_*_builder` in `lib.rs`). Signatures, visibility and
//! attributes are the FFI contract and must not change.

/// Read the UTF-16 length of an interned string handle without allocation.
#[inline]
pub extern "C" fn zun_jit_string_length(handle: i64) -> i64 {
    zun_gc::with_current_heap(|heap| {
        heap.try_string(handle as u32)
            .map(|value| value.len16() as i64)
            .unwrap_or(-1)
    })
}

/// Intern JIT-owned UTF-8 literal bytes and return the stable managed handle.
#[inline]
pub extern "C" fn zun_jit_string_literal(bytes: i64, len: i64) -> i64 {
    if bytes == 0 || len < 0 {
        return 0;
    }
    let bytes = unsafe { std::slice::from_raw_parts(bytes as *const u8, len as usize) };
    let value = String::from_utf8_lossy(bytes);
    zun_gc::with_current_heap_mut(|heap| {
        heap.intern_string_for_compiled(std::rc::Rc::from(value.as_ref())).into()
    })
}

/// Compare two interned UTF-16 strings without allocating.
#[inline]
pub extern "C" fn zun_jit_string_contains(value: i64, needle: i64) -> i32 {
    zun_gc::with_current_heap(|heap| {
        let Some(value) = heap.try_string(value as u32) else {
            return 0;
        };
        let Some(needle) = heap.try_string(needle as u32) else {
            return 0;
        };
        i32::from(value.contains(needle.as_ref()))
    })
}

/// Read one UTF-16 code unit from an interned string without allocation.
#[inline]
pub extern "C" fn zun_jit_string_char_code_at(handle: i64, index: i64) -> i32 {
    zun_gc::with_current_heap(|heap| {
        heap.try_string(handle as u32)
            .and_then(|value| usize::try_from(index).ok().and_then(|index| value.unit_at(index)))
            .map(|code| code as i32)
            .unwrap_or(-1)
    })
}

/// `charCodeAtNum`: the code unit at a JS `number` index, `NaN` when out of range.
/// Same `unit_at_number` the native uses; never allocates, never throws.
#[inline]
pub extern "C" fn zun_jit_string_char_code_at_num(handle: i64, index: f64) -> f64 {
    zun_gc::with_current_heap(|heap| {
        heap.try_string(handle as u32)
            .and_then(|value| zun_core::string_ops::unit_at_number(value, index))
            .map_or(f64::NAN, f64::from)
    })
}

#[inline]
pub extern "C" fn zun_jit_string_starts_with(value: i64, prefix: i64) -> i32 {
    zun_gc::with_current_heap(|heap| {
        let Some(value) = heap.try_string(value as u32) else {
            return 0;
        };
        let Some(prefix) = heap.try_string(prefix as u32) else {
            return 0;
        };
        i32::from(value.starts_with(prefix.as_ref()))
    })
}

#[inline]
pub extern "C" fn zun_jit_string_ends_with(value: i64, suffix: i64) -> i32 {
    zun_gc::with_current_heap(|heap| {
        let Some(value) = heap.try_string(value as u32) else {
            return 0;
        };
        let Some(suffix) = heap.try_string(suffix as u32) else {
            return 0;
        };
        i32::from(value.ends_with(suffix.as_ref()))
    })
}

#[inline]
pub extern "C" fn zun_jit_string_index_of(value: i64, needle: i64) -> i32 {
    zun_gc::with_current_heap(|heap| {
        let Some(value) = heap.try_string(value as u32) else {
            return -1;
        };
        let Some(needle) = heap.try_string(needle as u32) else {
            return -1;
        };
        let value_units: Vec<u16> = zun_core::wtf16::encode(value).collect();
        let needle_units: Vec<u16> = zun_core::wtf16::encode(needle).collect();
        zun_core::string_ops::find_from(&value_units, &needle_units, 0)
            .map(|index| index as i32)
            .unwrap_or(-1)
    })
}

#[inline]
pub extern "C" fn zun_jit_string_last_index_of(value: i64, needle: i64) -> i32 {
    zun_gc::with_current_heap(|heap| {
        let Some(value) = heap.try_string(value as u32) else {
            return -1;
        };
        let Some(needle) = heap.try_string(needle as u32) else {
            return -1;
        };
        let value_units: Vec<u16> = zun_core::wtf16::encode(value).collect();
        let needle_units: Vec<u16> = zun_core::wtf16::encode(needle).collect();
        zun_core::string_ops::last_index_from(&value_units, &needle_units, value_units.len())
            .map(|index| index as i32)
            .unwrap_or(-1)
    })
}

#[inline]
pub extern "C" fn zun_jit_string_count(value: i64, needle: i64) -> i32 {
    zun_gc::with_current_heap(|heap| {
        let Some(value) = heap.try_string(value as u32) else {
            return 0;
        };
        let Some(needle) = heap.try_string(needle as u32) else {
            return 0;
        };
        let value_units: Vec<u16> = zun_core::wtf16::encode(value).collect();
        let needle_units: Vec<u16> = zun_core::wtf16::encode(needle).collect();
        zun_core::string_ops::count_units(&value_units, &needle_units) as i32
    })
}

#[inline]
pub extern "C" fn zun_jit_string_compare(left: i64, right: i64) -> i32 {
    zun_gc::with_current_heap(|heap| {
        let Some(left) = heap.try_string(left as u32) else {
            return 0;
        };
        let Some(right) = heap.try_string(right as u32) else {
            return 0;
        };
        if left.as_str() < right.as_str() {
            -1
        } else if left.as_str() > right.as_str() {
            1
        } else {
            0
        }
    })
}

#[inline]
pub extern "C" fn zun_jit_string_concat(left: i64, right: i64) -> i64 {
    zun_gc::with_current_heap_mut(|heap| {
        let Some(left) = heap.try_string(left as u32).cloned() else {
            return 0;
        };
        let Some(right) = heap.try_string(right as u32).cloned() else {
            return 0;
        };
        // The same join the interpreter's `concat` performs (a lone high and a lone
        // low surrogate meet as one scalar), with one copy of each operand.
        // (`ZStr::concat` is also what the interpreter uses: a long result is a
        // rope node, with no copy.)
        heap.intern_string_for_compiled(left.concat(&right)).into()
    })
}

#[inline]
pub extern "C" fn zun_jit_string_substring(handle: i64, start: i64, end: i64) -> i64 {
    if start < 0 || end < 0 {
        return 0;
    }
    zun_gc::with_current_heap_mut(|heap| {
        let Some(value) = heap.try_string(handle as u32).cloned() else {
            return 0;
        };
        let units: Vec<u16> = zun_core::wtf16::encode(&value).collect();
        let result = zun_core::wtf16::from_units(zun_core::string_ops::substring_units(
            &units,
            start as usize,
            end as usize,
        ));
        heap.intern_string_for_compiled(std::rc::Rc::from(result)).into()
    })
}

/// Trim Unicode whitespace from an interned string handle and return a new
/// managed string handle.
#[inline]
pub extern "C" fn zun_jit_string_trim(handle: i64) -> i64 {
    zun_gc::with_current_heap_mut(|heap| {
        let Some(value) = heap.try_string(handle as u32).cloned() else {
            return 0;
        };
        heap.intern_string_for_compiled(std::rc::Rc::from(zun_core::wtf16::js_trim(&value)))
            .into()
    })
}

#[inline]
pub extern "C" fn zun_jit_string_trim_start(handle: i64) -> i64 {
    zun_gc::with_current_heap_mut(|heap| {
        let Some(value) = heap.try_string(handle as u32).cloned() else {
            return 0;
        };
        heap.intern_string_for_compiled(std::rc::Rc::from(zun_core::wtf16::js_trim_start(&value)))
            .into()
    })
}

#[inline]
pub extern "C" fn zun_jit_string_trim_end(handle: i64) -> i64 {
    zun_gc::with_current_heap_mut(|heap| {
        let Some(value) = heap.try_string(handle as u32).cloned() else {
            return 0;
        };
        heap.intern_string_for_compiled(std::rc::Rc::from(zun_core::wtf16::js_trim_end(&value)))
            .into()
    })
}

#[inline]
pub extern "C" fn zun_jit_string_to_lower_case(handle: i64) -> i64 {
    zun_gc::with_current_heap_mut(|heap| {
        let Some(value) = heap.try_string(handle as u32).cloned() else {
            return 0;
        };
        heap.intern_string_for_compiled(std::rc::Rc::from(value.to_lowercase()))
            .into()
    })
}

#[inline]
pub extern "C" fn zun_jit_string_to_upper_case(handle: i64) -> i64 {
    zun_gc::with_current_heap_mut(|heap| {
        let Some(value) = heap.try_string(handle as u32).cloned() else {
            return 0;
        };
        heap.intern_string_for_compiled(std::rc::Rc::from(value.to_uppercase()))
            .into()
    })
}

// `repeat` has no thunk: Tier 0 throws a RangeError when the result would
// exceed `zun_core::string_ops::REPEAT_MAX`, and a thunk cannot raise it, so
// eligibility rejects `repeat` and such methods stay on the interpreter.

#[inline]
pub extern "C" fn zun_jit_string_reverse(handle: i64) -> i64 {
    zun_gc::with_current_heap_mut(|heap| {
        let Some(value) = heap.try_string(handle as u32).cloned() else {
            return 0;
        };
        let mut units: Vec<u16> = zun_core::wtf16::encode(&value).collect();
        units.reverse();
        heap.intern_string_for_compiled(std::rc::Rc::from(zun_core::wtf16::from_units(&units)))
            .into()
    })
}

fn jit_pad_string(handle: i64, target: i64, fill: i64, at_start: bool) -> i64 {
    if target < 0 {
        return 0;
    }
    zun_gc::with_current_heap_mut(|heap| {
        let Some(value) = heap.try_string(handle as u32).cloned() else {
            return 0;
        };
        let Some(fill) = heap.try_string(fill as u32).cloned() else {
            return 0;
        };
        // An empty fill leaves the receiver unchanged (same as Tier 0).
        if fill.is_empty() {
            return handle;
        }
        let units: Vec<u16> = zun_core::wtf16::encode(&value).collect();
        let target = target as usize;
        if target <= units.len() {
            return handle;
        }
        let fill_units: Vec<u16> = zun_core::wtf16::encode(&fill).collect();
        let result = zun_core::wtf16::from_units(&zun_core::string_ops::pad_units(
            &units,
            target,
            &fill_units,
            at_start,
        ));
        heap.intern_string_for_compiled(std::rc::Rc::from(result)).into()
    })
}

#[inline]
pub extern "C" fn zun_jit_string_pad_start(handle: i64, target: i64, fill: i64) -> i64 {
    jit_pad_string(handle, target, fill, true)
}

#[inline]
pub extern "C" fn zun_jit_string_pad_end(handle: i64, target: i64, fill: i64) -> i64 {
    jit_pad_string(handle, target, fill, false)
}

#[inline]
pub extern "C" fn zun_jit_string_replace(handle: i64, needle: i64, replacement: i64) -> i64 {
    zun_gc::with_current_heap_mut(|heap| {
        let Some(value) = heap.try_string(handle as u32).cloned() else {
            return 0;
        };
        let Some(needle) = heap.try_string(needle as u32).cloned() else {
            return 0;
        };
        let Some(replacement) = heap.try_string(replacement as u32).cloned() else {
            return 0;
        };
        heap.intern_string_for_compiled(std::rc::Rc::from(zun_core::string_ops::replace_first(
            &value,
            &needle,
            &replacement,
        )))
        .into()
    })
}

#[inline]
pub extern "C" fn zun_jit_string_to_int(handle: i64) -> i32 {
    zun_gc::with_current_heap(|heap| {
        heap.try_string(handle as u32)
            .and_then(|value| value.trim().parse::<i64>().ok())
            .unwrap_or(0) as i32
    })
}

#[inline]
pub extern "C" fn zun_jit_string_to_float(handle: i64) -> f64 {
    zun_gc::with_current_heap(|heap| {
        heap.try_string(handle as u32)
            .and_then(|value| value.trim().parse::<f64>().ok())
            .unwrap_or(f64::NAN)
    })
}

#[inline]
pub extern "C" fn zun_jit_string_to_boolean(handle: i64) -> i32 {
    zun_gc::with_current_heap(|heap| {
        matches!(
            heap.try_string(handle as u32).map(|value| value.trim()),
            Some("true")
        ) as i32
    })
}

/// `===` / `!==` of two strings: equal text, whatever the handles are. Handles
/// are not canonical (equal text can sit in two slots), so comparing them as
/// integers answers `false` for equal strings.
#[inline]
pub extern "C" fn zun_jit_string_equals(left: i64, right: i64) -> i32 {
    zun_gc::with_current_heap(|heap| {
        let (Some(left), Some(right)) = (heap.try_string(left as u32), heap.try_string(right as u32))
        else {
            return 0;
        };
        i32::from(left.as_str() == right.as_str())
    })
}

/// ECMAScript ToNumber of an `any` carrier given as its `(tag, payload)` words,
/// for the tags the compiled `unbox.any; conv` fast path does not handle inline.
/// The same coercion as Tier 0's `stack::to_number` over the unboxed value:
/// `Bool` is `0`/`1`, `String` goes through `zun_core::js_string_to_number`,
/// `Null` is `0`, and every other tag (objects, symbols, class descriptors) is
/// `NaN`. Never allocates and never throws.
pub extern "C" fn zun_jit_any_to_number(tag: i64, payload: i64) -> f64 {
    match zun_core::AnyTag::from_raw(tag as u8) {
        Some(zun_core::AnyTag::Int) => payload as f64,
        Some(zun_core::AnyTag::Float) => f64::from_bits(payload as u64),
        Some(zun_core::AnyTag::Bool) => f64::from(u8::from(payload != 0)),
        Some(zun_core::AnyTag::Null) => 0.0,
        Some(zun_core::AnyTag::String) => zun_gc::with_current_heap(|heap| {
            heap.try_string(payload as u32)
                .map_or(f64::NAN, |text| zun_core::js_string_to_number(text.as_str()))
        }),
        _ => f64::NAN,
    }
}
