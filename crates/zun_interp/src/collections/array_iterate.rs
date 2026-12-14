//! Array iteration/reduce/sort/splice/flat/fill bulk native methods (hot).
//!
//! Extracted verbatim from the `call_managed_collection_inner` dispatch;
//! each arm routes here by its unique native method name.

use super::*;

impl<'a> Interp<'a> {
    #[inline]
    #[allow(clippy::neg_cmp_op_on_partial_ord)] // !(x > 0.0) preserves JS sort NaN semantics
    pub(super) fn col_array_iterate(
        &mut self,
        name: &str,
        args: &[Value],
    ) -> Result<Value, RunError> {
        match name {
            "arrayForEach" | "arrayMap" | "arrayFilter" | "arrayFind" | "arrayFindIndex"
            | "arraySome" | "arrayEvery" => {
                let source =
                    object(args.first().ok_or(RunError::BadToken)?).ok_or(RunError::BadToken)?;
                let callback = match args.get(1).ok_or(RunError::BadToken)? {
                    other => super::callback_handle(other).ok_or(RunError::BadToken)?,
                };
                let length = zun_gc::with_current_heap(|heap| heap.array_len(source))
                    .ok_or(RunError::BadToken)?;
                // A fresh result array is needed only for `map`/`filter`.
                let result = if name == "arrayMap" {
                    zun_gc::with_current_heap_mut(|heap| heap.alloc_array(length))
                } else if name == "arrayFilter" {
                    zun_gc::with_current_heap_mut(|heap| heap.alloc_array(0))
                } else {
                    source
                };
                // Root both the source and the result across callback re-entry;
                // a GC during `invoke_callback` may relocate either, so every
                // access reads the (possibly rewritten) addresses back out.
                // `invoke_callback` re-enters managed code and can evacuate the source, the
                // result and the callback's closure environment, so each is held in a guard
                // and read back through `get()` after every call.
                zun_gc::root!(source = source);
                zun_gc::root!(result = result);
                zun_gc::root!(callback = callback);
                // `filter` and `find` use the element again after the callback; an element
                // is an `Any` (not a rooted carrier), so it rides in a one-slot array that
                // is.
                let keeps_element = matches!(name, "arrayFilter" | "arrayFind");
                let holder = if keeps_element {
                    zun_gc::with_current_heap_mut(|heap| heap.alloc_array(1))
                } else {
                    source.get()
                };
                zun_gc::root!(holder = holder);
                for index in 0..length {
                    // `find`/`findIndex` visit holes as `undefined`; every other
                    // method skips holes and indices past a shrunken array.
                    let visits_holes = matches!(name, "arrayFind" | "arrayFindIndex");
                    let raw_element = self.array_element_value(source.get(), index)?;
                    let element = match raw_element {
                        Some(element) if !(element.is_hole() && !visits_holes) => element,
                        _ if visits_holes => zun_core::Any::void(),
                        _ => {
                            if name == "arrayMap" {
                                zun_gc::with_current_heap_mut(|heap| {
                                    heap.array_set(result.get(), index, zun_core::Any::hole())
                                });
                            }
                            continue;
                        }
                    };
                    let element = if element.is_hole() {
                        zun_core::Any::void()
                    } else {
                        element
                    };
                    if keeps_element {
                        zun_gc::with_current_heap_mut(|heap| {
                            heap.array_set(holder.get(), 0, element)
                        });
                    }
                    let callback_args = vec![
                        Value::Any(element),
                        Value::Any(zun_core::Any::float(index as f64)),
                        Value::Any(zun_core::Any::object(source.get().addr() as usize)),
                    ];
                    let produced = self.invoke_callback(callback.get(), callback_args)?;
                    let element = if keeps_element {
                        zun_gc::with_current_heap(|heap| heap.array_get(holder.get(), 0))
                            .ok_or(RunError::BadToken)?
                    } else {
                        element
                    };
                    match name {
                        "arrayForEach" => {}
                        "arrayMap" => {
                            let boxed =
                                zun_gc::with_current_heap_mut(|heap| produced.box_any(heap))
                                    .ok_or(RunError::BadToken)?;
                            zun_gc::with_current_heap_mut(|heap| {
                                heap.array_set(result.get(), index, boxed)
                            });
                        }
                        "arrayFilter" => {
                            let keep = zun_gc::with_current_heap(|heap| is_truthy(&produced, heap));
                            if keep {
                                let boxed = zun_gc::with_current_heap_mut(|heap| {
                                    Value::Any(element).box_any(heap)
                                })
                                .ok_or(RunError::BadToken)?;
                                zun_gc::with_current_heap_mut(|heap| {
                                    heap.array_push(result.get(), boxed)
                                });
                            }
                        }
                        "arrayFind" => {
                            if zun_gc::with_current_heap(|heap| is_truthy(&produced, heap)) {
                                // Return the concrete element value (unboxed),
                                // matching ordinary element access.
                                return zun_gc::with_current_heap(|heap| {
                                    Value::unbox_any(element, heap)
                                })
                                .ok_or(RunError::BadToken);
                            }
                        }
                        "arrayFindIndex" => {
                            if zun_gc::with_current_heap(|heap| is_truthy(&produced, heap)) {
                                return Ok(Value::Int(index as i64, zun_il::NumKind::I32));
                            }
                        }
                        "arraySome" => {
                            if zun_gc::with_current_heap(|heap| is_truthy(&produced, heap)) {
                                return Ok(Value::Bool(true));
                            }
                        }
                        "arrayEvery" => {
                            if !zun_gc::with_current_heap(|heap| is_truthy(&produced, heap)) {
                                return Ok(Value::Bool(false));
                            }
                        }
                        _ => unreachable!(),
                    }
                }
                match name {
                    "arrayForEach" => Ok(Value::Void),
                    "arrayMap" | "arrayFilter" => Ok(Value::Object(result.get())),
                    "arrayFind" => Ok(Value::Void),
                    "arrayFindIndex" => Ok(Value::Int(-1, zun_il::NumKind::I32)),
                    "arraySome" => Ok(Value::Bool(false)),
                    "arrayEvery" => Ok(Value::Bool(true)),
                    _ => unreachable!(),
                }
            }
            "arrayReduce" | "arrayReduceRight" => {
                let source =
                    object(args.first().ok_or(RunError::BadToken)?).ok_or(RunError::BadToken)?;
                let callback = match args.get(1).ok_or(RunError::BadToken)? {
                    other => super::callback_handle(other).ok_or(RunError::BadToken)?,
                };
                let initial = args.get(2).ok_or(RunError::BadToken)?.clone();
                let length = zun_gc::with_current_heap(|heap| heap.array_len(source))
                    .ok_or(RunError::BadToken)?;
                // Hold the accumulator inside a one-slot GC array so it survives
                // callback re-entry regardless of whether it is an object.
                let accumulator = zun_gc::with_current_heap_mut(|heap| {
                    let holder = heap.alloc_array(1);
                    if let Some(boxed) = initial.box_any_cell(heap) {
                        heap.array_set(holder, 0, boxed);
                    }
                    holder
                });
                // Every callback can evacuate all three, so reads go through the guards.
                zun_gc::root!(source = source);
                zun_gc::root!(accumulator = accumulator);
                zun_gc::root!(callback = callback);
                for step in 0..length {
                    let index = if name == "arrayReduce" {
                        step
                    } else {
                        length - 1 - step
                    };
                    // Holes (and indices deleted or truncated meanwhile) are skipped.
                    let Some(element) = self.array_element_value(source.get(), index)? else {
                        continue;
                    };
                    if element.is_hole() {
                        continue;
                    }
                    let acc =
                        zun_gc::with_current_heap(|heap| heap.array_get(accumulator.get(), 0))
                            .ok_or(RunError::BadToken)?;
                    let callback_args = vec![
                        Value::Any(acc),
                        Value::Any(element),
                        Value::Any(zun_core::Any::float(index as f64)),
                        Value::Any(zun_core::Any::object(source.get().addr() as usize)),
                    ];
                    let next = self.invoke_callback(callback.get(), callback_args)?;
                    let boxed = zun_gc::with_current_heap_mut(|heap| next.box_any_cell(heap))
                        .ok_or(RunError::BadToken)?;
                    zun_gc::with_current_heap_mut(|heap| {
                        heap.array_set(accumulator.get(), 0, boxed)
                    });
                }
                let result = zun_gc::with_current_heap(|heap| heap.array_get(accumulator.get(), 0))
                    .ok_or(RunError::BadToken)?;
                // Unbox to the concrete accumulator value so the result matches
                // the representation an in-source reducer would have returned.
                zun_gc::with_current_heap(|heap| Value::unbox_any(result, heap))
                    .ok_or(RunError::BadToken)
            }
            "arraySortBy" | "arraySortDefault" => {
                let source =
                    object(args.first().ok_or(RunError::BadToken)?).ok_or(RunError::BadToken)?;
                let comparator = if name == "arraySortBy" {
                    match args.get(1).ok_or(RunError::BadToken)? {
                        Value::Function(handle) => Some(*handle),
                        Value::Void => None,
                        Value::Any(a) if a.tag() == zun_core::AnyTag::Void => None,
                        _ => return Err(RunError::BadToken),
                    }
                } else {
                    None
                };
                zun_gc::root!(source = source);
                self.sort_array_elements(source.get(), comparator, false)?;
                Ok(Value::Object(source.get()))
            }
            "arrayJoin" => {
                let source =
                    object(args.first().ok_or(RunError::BadToken)?).ok_or(RunError::BadToken)?;
                let separator = match args.get(1).ok_or(RunError::BadToken)? {
                    Value::Str(text) => text.to_string(),
                    _ => return Err(RunError::BadToken),
                };
                let joined = self.array_join_dyn(source, &separator)?.unwrap_or_default();
                Ok(Value::Str(zun_core::wtf16::normalize(joined).into()))
            }
            "arrayShift" => {
                let source =
                    object(args.first().ok_or(RunError::BadToken)?).ok_or(RunError::BadToken)?;
                let removed = zun_gc::with_current_heap_mut(|heap| {
                    if heap.array_len(source).unwrap_or(0) == 0 {
                        None
                    } else {
                        heap.array_remove(source, 0)
                            .and_then(|value| Value::unbox_any(value, heap))
                    }
                });
                Ok(removed.unwrap_or(Value::Void))
            }
            "arrayUnshift" => {
                let source =
                    object(args.first().ok_or(RunError::BadToken)?).ok_or(RunError::BadToken)?;
                // `unshift(a, b)` puts every argument first, in order.
                let length = zun_gc::with_current_heap_mut(|heap| -> Result<usize, RunError> {
                    for value in args[1..].iter().rev() {
                        let boxed = value.box_any_cell(heap).ok_or(RunError::BadToken)?;
                        heap.array_insert(source, 0, boxed);
                    }
                    Ok(heap.array_len(source).unwrap_or(0))
                })?;
                Ok(Value::Int(length as i64, zun_il::NumKind::U64))
            }
            "arraySplice" => {
                let source =
                    object(args.first().ok_or(RunError::BadToken)?).ok_or(RunError::BadToken)?;
                let start = match args.get(1).ok_or(RunError::BadToken)? {
                    Value::Int(value, _) => *value as usize,
                    _ => return Err(RunError::BadToken),
                };
                let delete_count = match args.get(2).ok_or(RunError::BadToken)? {
                    Value::Int(value, _) => *value as usize,
                    _ => return Err(RunError::BadToken),
                };
                let removed = zun_gc::with_current_heap_mut(|heap| {
                    let length = heap.array_len(source).unwrap_or(0);
                    let start = start.min(length);
                    let delete_count = delete_count.min(length - start);
                    let result = heap.alloc_array(delete_count);
                    for offset in 0..delete_count {
                        // Elements shift down on each removal, so the removal
                        // index stays `start`.
                        if let Some(element) = heap.array_remove(source, start) {
                            heap.array_set(result, offset, element);
                        }
                    }
                    result
                });
                Ok(Value::Object(removed))
            }
            "arrayAt" => {
                // ECMAScript relative indexing: a negative index counts from the
                // end; an out-of-range index yields `undefined`.
                let source =
                    object(args.first().ok_or(RunError::BadToken)?).ok_or(RunError::BadToken)?;
                let length = zun_gc::with_current_heap(|heap| heap.array_len(source))
                    .ok_or(RunError::BadToken)?;
                let raw = self.dyn_to_number(args.get(1).unwrap_or(&Value::Void))?;
                let mut index = raw.trunc();
                if index < 0.0 {
                    index += length as f64;
                }
                if index < 0.0 || index >= length as f64 {
                    return Ok(Value::Void);
                }
                let element =
                    zun_gc::with_current_heap(|heap| heap.array_get(source, index as usize))
                        .ok_or(RunError::BadToken)?;
                zun_gc::with_current_heap(|heap| Value::unbox_any(element, heap))
                    .ok_or(RunError::BadToken)
            }
            "arrayFindLast" | "arrayFindLastIndex" => {
                let source =
                    object(args.first().ok_or(RunError::BadToken)?).ok_or(RunError::BadToken)?;
                let callback = match args.get(1).ok_or(RunError::BadToken)? {
                    other => super::callback_handle(other).ok_or(RunError::BadToken)?,
                };
                let length = zun_gc::with_current_heap(|heap| heap.array_len(source))
                    .ok_or(RunError::BadToken)?;
                // The callback can evacuate the array and its own closure environment, and
                // `element` is read again after it, so it rides in a rooted one-slot array.
                zun_gc::root!(source = source);
                zun_gc::root!(callback = callback);
                let holder = zun_gc::with_current_heap_mut(|heap| heap.alloc_array(1));
                zun_gc::root!(holder = holder);
                let mut step = length;
                while step > 0 {
                    step -= 1;
                    let index = step;
                    let element =
                        zun_gc::with_current_heap(|heap| heap.array_get(source.get(), index))
                            .ok_or(RunError::BadToken)?;
                    zun_gc::with_current_heap_mut(|heap| heap.array_set(holder.get(), 0, element));
                    let callback_args = vec![
                        Value::Any(element),
                        Value::Any(zun_core::Any::float(index as f64)),
                        Value::Any(zun_core::Any::object(source.get().addr() as usize)),
                    ];
                    let produced = self.invoke_callback(callback.get(), callback_args)?;
                    let element = zun_gc::with_current_heap(|heap| heap.array_get(holder.get(), 0))
                        .ok_or(RunError::BadToken)?;
                    if zun_gc::with_current_heap(|heap| is_truthy(&produced, heap)) {
                        if name == "arrayFindLast" {
                            return zun_gc::with_current_heap(|heap| {
                                Value::unbox_any(element, heap)
                            })
                            .ok_or(RunError::BadToken);
                        }
                        return Ok(Value::Int(index as i64, zun_il::NumKind::I32));
                    }
                }
                if name == "arrayFindLast" {
                    Ok(Value::Void)
                } else {
                    Ok(Value::Int(-1, zun_il::NumKind::I32))
                }
            }
            "arrayFlat" => {
                let source =
                    object(args.first().ok_or(RunError::BadToken)?).ok_or(RunError::BadToken)?;
                // `flat()` flattens one level; `flat(undefined)` is the same.
                let depth_raw = match args.get(1) {
                    Some(value) if !matches!(unbox_arg(value)?, Value::Void) => {
                        self.dyn_to_number(value)?
                    }
                    _ => 1.0,
                };
                let depth = if depth_raw.is_nan() || depth_raw < 0.0 {
                    0
                } else {
                    depth_raw.trunc() as i64
                };
                // No callback re-entry: the whole flatten runs inside one heap
                // borrow, so no GC can relocate the arrays mid-build.
                let result = zun_gc::with_current_heap_mut(|heap| {
                    fn flatten(
                        heap: &mut zun_gc::Heap,
                        src: zun_gc::Obj,
                        depth: i64,
                        out: zun_gc::Obj,
                    ) {
                        let length = heap.array_len(src).unwrap_or(0);
                        for index in 0..length {
                            let Some(element) = heap.array_get(src, index) else {
                                continue;
                            };
                            if element.is_hole() {
                                continue;
                            }
                            let child = (depth > 0)
                                .then(|| element.as_object())
                                .flatten()
                                .map(|addr| unsafe { zun_gc::Obj::from_addr(addr as *mut u64) })
                                .filter(|obj| heap.array_len(*obj).is_some());
                            match child {
                                Some(child) => flatten(heap, child, depth - 1, out),
                                None => {
                                    heap.array_push(out, element);
                                }
                            }
                        }
                    }
                    let out = heap.alloc_array(0);
                    flatten(heap, source, depth, out);
                    out
                });
                Ok(Value::Object(result))
            }
            "arrayFlatMap" => {
                let source =
                    object(args.first().ok_or(RunError::BadToken)?).ok_or(RunError::BadToken)?;
                let callback = match args.get(1).ok_or(RunError::BadToken)? {
                    other => super::callback_handle(other).ok_or(RunError::BadToken)?,
                };
                let length = zun_gc::with_current_heap(|heap| heap.array_len(source))
                    .ok_or(RunError::BadToken)?;
                let result = zun_gc::with_current_heap_mut(|heap| heap.alloc_array(0));
                // The callback can evacuate all three; reads go through the guards.
                zun_gc::root!(source = source);
                zun_gc::root!(result = result);
                zun_gc::root!(callback = callback);
                for index in 0..length {
                    let element =
                        zun_gc::with_current_heap(|heap| heap.array_get(source.get(), index))
                            .ok_or(RunError::BadToken)?;
                    // A hole is not visited: `[1, , 2].flatMap(f)` calls `f` twice.
                    if element.is_hole() {
                        continue;
                    }
                    let callback_args = vec![
                        Value::Any(element),
                        Value::Any(zun_core::Any::float(index as f64)),
                        Value::Any(zun_core::Any::object(source.get().addr() as usize)),
                    ];
                    let produced = self.invoke_callback(callback.get(), callback_args)?;
                    let boxed = zun_gc::with_current_heap_mut(|heap| produced.box_any(heap))
                        .ok_or(RunError::BadToken)?;
                    // Flatten one level: a returned array has its elements spread.
                    zun_gc::with_current_heap_mut(|heap| {
                        let child = boxed
                            .as_object()
                            .map(|addr| unsafe { zun_gc::Obj::from_addr(addr as *mut u64) })
                            .filter(|obj| heap.array_len(*obj).is_some());
                        match child {
                            Some(child) => {
                                let child_len = heap.array_len(child).unwrap_or(0);
                                for inner in 0..child_len {
                                    if let Some(entry) = heap.array_get(child, inner) {
                                        heap.array_push(result.get(), entry);
                                    }
                                }
                            }
                            None => {
                                heap.array_push(result.get(), boxed);
                            }
                        }
                    });
                }
                Ok(Value::Object(result.get()))
            }
            "arrayGroup" | "arrayGroupToMap" => {
                let source =
                    object(args.first().ok_or(RunError::BadToken)?).ok_or(RunError::BadToken)?;
                let callback = match args.get(1).ok_or(RunError::BadToken)? {
                    other => super::callback_handle(other).ok_or(RunError::BadToken)?,
                };
                let to_map = name == "arrayGroupToMap";
                let length = zun_gc::with_current_heap(|heap| heap.array_len(source))
                    .ok_or(RunError::BadToken)?;
                let result = zun_gc::with_current_heap_mut(|heap| {
                    if to_map {
                        heap.alloc_map()
                    } else {
                        heap.alloc_dynamic()
                    }
                });
                // The callback can evacuate all three, and `element` is pushed into its
                // bucket after the call, so it rides in a rooted one-slot array.
                zun_gc::root!(source = source);
                zun_gc::root!(result = result);
                zun_gc::root!(callback = callback);
                let holder = zun_gc::with_current_heap_mut(|heap| heap.alloc_array(1));
                zun_gc::root!(holder = holder);
                for index in 0..length {
                    let element =
                        zun_gc::with_current_heap(|heap| heap.array_get(source.get(), index))
                            .ok_or(RunError::BadToken)?;
                    zun_gc::with_current_heap_mut(|heap| heap.array_set(holder.get(), 0, element));
                    let callback_args = vec![
                        Value::Any(element),
                        Value::Any(zun_core::Any::float(index as f64)),
                        Value::Any(zun_core::Any::object(source.get().addr() as usize)),
                    ];
                    let produced = self.invoke_callback(callback.get(), callback_args)?;
                    let element = zun_gc::with_current_heap(|heap| heap.array_get(holder.get(), 0))
                        .ok_or(RunError::BadToken)?;
                    let key_text = if to_map {
                        None
                    } else {
                        Some(unbox_arg(&produced)?.display())
                    };
                    let boxed = zun_gc::with_current_heap_mut(|heap| produced.box_any(heap))
                        .ok_or(RunError::BadToken)?;
                    zun_gc::with_current_heap_mut(|heap| {
                        let existing = match &key_text {
                            Some(key) => heap.dynamic_get(result.get(), key),
                            None => heap.map_get(result.get(), boxed),
                        };
                        let bucket = existing
                            .and_then(|any| any.as_object())
                            .map(|addr| unsafe { zun_gc::Obj::from_addr(addr as *mut u64) });
                        let bucket = match bucket {
                            Some(bucket) => bucket,
                            None => {
                                let bucket = heap.alloc_array(0);
                                let any = zun_core::Any::object(bucket.addr() as usize);
                                match &key_text {
                                    Some(key) => {
                                        heap.dynamic_set(result.get(), key.clone(), any);
                                    }
                                    None => {
                                        heap.map_insert(result.get(), boxed, any);
                                    }
                                }
                                bucket
                            }
                        };
                        heap.array_push(bucket, element);
                    });
                }
                if to_map {
                    Ok(Value::Any(zun_core::Any::object(
                        result.get().addr() as usize
                    )))
                } else {
                    Ok(Value::Object(result.get()))
                }
            }
            "arrayKeys" | "arrayValues" | "arrayEntries" => {
                let source =
                    object(args.first().ok_or(RunError::BadToken)?).ok_or(RunError::BadToken)?;
                let mode = match name {
                    "arrayKeys" => 1,
                    "arrayValues" => 0,
                    _ => 2,
                };
                let result = zun_gc::with_current_heap_mut(|heap| {
                    heap.alloc_array_iterator_mode(source, mode)
                })
                .ok_or(RunError::BadToken)?;
                Ok(Value::Object(result))
            }
            "arrayFill" | "arrayCopyWithin" => {
                // `fill(value, start, end)` / `copyWithin(target, start, end)`; an
                // undefined bound takes its default, negatives count from the end.
                let source =
                    object(args.first().ok_or(RunError::BadToken)?).ok_or(RunError::BadToken)?;
                self.guard_array(source, crate::integrity::ArrayOp::Add)
                    .map_err(|_| RunError::Native("TypeError: Cannot assign to read only property of object '[object Array]'".into()))?;
                let length = zun_gc::with_current_heap(|heap| heap.array_len(source)).unwrap_or(0);
                let len_f = length as f64;
                let bound = |value: &Value, default: f64| -> f64 {
                    let raw = match value {
                        Value::Int(n, _) => *n as f64,
                        Value::Float(n, _) => *n,
                        Value::Void => return default,
                        Value::Bool(b) => f64::from(u8::from(*b)),
                        Value::Null => 0.0,
                        Value::Str(text) => text.trim().parse::<f64>().unwrap_or(0.0),
                        _ => 0.0,
                    };
                    let integer = if raw.is_nan() { 0.0 } else { raw.trunc() };
                    if integer < 0.0 {
                        (len_f + integer).max(0.0)
                    } else {
                        integer.min(len_f)
                    }
                };
                let a1 = unbox_arg(args.get(1).ok_or(RunError::BadToken)?)?;
                let a2 = unbox_arg(args.get(2).ok_or(RunError::BadToken)?)?;
                let a3 = unbox_arg(args.get(3).ok_or(RunError::BadToken)?)?;
                if name == "arrayFill" {
                    let start = bound(&a2, 0.0) as usize;
                    let end = bound(&a3, len_f) as usize;
                    let boxed = zun_gc::with_current_heap_mut(|heap| a1.box_any(heap))
                        .ok_or(RunError::BadToken)?;
                    zun_gc::with_current_heap_mut(|heap| {
                        for index in start..end {
                            heap.array_set(source, index, boxed);
                        }
                    });
                } else {
                    let to = bound(&a1, 0.0) as usize;
                    let from = bound(&a2, 0.0) as usize;
                    let end = bound(&a3, len_f) as usize;
                    let count = end.saturating_sub(from).min(length - to);
                    zun_gc::with_current_heap_mut(|heap| {
                        let copied: Vec<zun_core::Any> = (0..count)
                            .map(|offset| {
                                heap.array_get(source, from + offset)
                                    .unwrap_or_else(zun_core::Any::void)
                            })
                            .collect();
                        for (offset, value) in copied.into_iter().enumerate() {
                            heap.array_set(source, to + offset, value);
                        }
                    });
                }
                Ok(Value::Object(source))
            }
            "methodCallSpread" => {
                // `(recv.method as any)(...args)` on a dynamic receiver: array
                // methods dispatch by name; a dynamic object calls its own function
                // property with itself as `this`.
                let receiver = unbox_arg(args.first().ok_or(RunError::BadToken)?)?;
                let method = match unbox_arg(args.get(1).ok_or(RunError::BadToken)?)? {
                    Value::Str(text) => text.to_string(),
                    _ => return Err(RunError::BadToken),
                };
                let list = args.get(2).ok_or(RunError::BadToken)?.clone();
                // An array takes its argument-list natives for the two methods
                // whose argument count matters.
                if let Some(target) = object(&receiver) {
                    let is_array =
                        zun_gc::with_current_heap(|heap| heap.array_len(target).is_some());
                    let native = match method.as_str() {
                        "slice" if is_array => Some("arraySliceArgs"),
                        "splice" if is_array => Some("arraySpliceArgs"),
                        _ => None,
                    };
                    if let Some(native) = native {
                        return self.call_managed_collection(native, &[Value::Object(target), list]);
                    }
                }
                // Everything else is the dynamic member call `recv.method(a, b)`
                // with the list's elements as its arguments: class instances,
                // plain objects, views, strings and `undefined` receivers all
                // answer exactly what the unspread call answers.
                let list = object(&list).ok_or(RunError::BadToken)?;
                let mut call = vec![args[0].clone(), Value::Str(method.into())];
                zun_gc::with_current_heap(|heap| {
                    for index in 0..heap.array_len(list).unwrap_or(0) {
                        let element = heap
                            .array_get(list, index)
                            .filter(|any| !any.is_hole())
                            .unwrap_or_else(zun_core::Any::void);
                        call.push(Value::Any(element));
                    }
                });
                self.call_managed_collection("dynamicCall6", &call)
            }
            _ => Err(RunError::BadToken),
        }
    }
}

impl Interp<'_> {
    /// Whether the value at `left` of `work` may stay ahead of the one at
    /// `right`: the comparator does not put the right one first, or the default
    /// order (code units of ToString) does not put it after.
    fn sorts_before(
        &mut self,
        work: zun_gc::Obj,
        comparator: Option<zun_core::FunctionHandle>,
        keys: Option<&[Vec<u16>]>,
        left: usize,
        right: usize,
    ) -> Result<bool, RunError> {
        if let Some(keys) = keys {
            return Ok(keys[left] <= keys[right]);
        }
        zun_gc::root!(work = work);
        let read = |work: zun_gc::Obj, index: usize| {
            zun_gc::with_current_heap(|heap| heap.array_get(work, index)).ok_or(RunError::BadToken)
        };
        let (a, b) = (read(work.get(), left)?, read(work.get(), right)?);
        if let Some(handle) = comparator {
            let outcome = self.invoke_callback(handle, vec![Value::Any(b), Value::Any(a)])?;
            // A `NaN` counts as `0`. The right value goes first, as in V8 and
            // JavaScriptCore: a comparator that answers a boolean (`a > b`)
            // then leaves the order alone there and here.
            return Ok(!(self.strict_number(outcome)? < 0.0));
        }
        let a = self.dyn_to_string(&Value::Any(a))?;
        // `toString` may have run user code: re-read the right side.
        let b = self.dyn_to_string(&Value::Any(read(work.get(), right)?))?;
        Ok(a.encode_utf16().le(b.encode_utf16()))
    }

    /// SortIndexedProperties over the array `target`, in place.
    ///
    /// The specification sorts only the values that are present and not
    /// `undefined`: the comparator never sees `undefined`, which goes after
    /// every sorted value, and holes go after that (`holes_become_undefined`
    /// is `toSorted`, whose result has no holes). The default order compares
    /// ToString of each value, which runs a user `toString`.
    ///
    /// `sort` and `toSorted` each carried a copy of an insertion sort that
    /// handed `undefined` and holes to the comparator and compared objects by
    /// a stringification that ignored their `toString`.
    pub(crate) fn sort_array_elements(
        &mut self,
        target: zun_gc::Obj,
        comparator: Option<zun_core::FunctionHandle>,
        holes_become_undefined: bool,
    ) -> Result<(), RunError> {
        let length = zun_gc::with_current_heap(|heap| heap.array_len(target))
            .ok_or(RunError::BadToken)?;
        // The comparator and `toString` re-enter managed code and can move
        // everything: the values being sorted live in a rooted scratch array.
        zun_gc::root!(target = target);
        zun_gc::root!(comparator = comparator);
        let work = zun_gc::with_current_heap_mut(|heap| heap.alloc_array(0));
        zun_gc::root!(work = work);
        let mut undefined_count = 0usize;
        let mut hole_count = 0usize;
        for index in 0..length {
            // `array_element_value` runs the getter of an index defined as an
            // accessor, so each element is read exactly once.
            match self.array_element_value(target.get(), index)? {
                Some(any) if any.is_hole() => hole_count += 1,
                Some(any) if any.tag() == zun_core::AnyTag::Void => undefined_count += 1,
                Some(any) => {
                    zun_gc::with_current_heap_mut(|heap| heap.array_push(work.get(), any));
                }
                None => hole_count += 1,
            }
        }
        let count = length - undefined_count - hole_count;
        // The default order converts each value to a string. Without an object
        // among them no `toString` can run, so it is done once per value.
        let keys: Option<Vec<Vec<u16>>> = if comparator.get().is_some() {
            None
        } else {
            let values: Vec<zun_core::Any> = zun_gc::with_current_heap(|heap| {
                (0..count).filter_map(|index| heap.array_get(work.get(), index)).collect()
            });
            values
                .iter()
                .all(|value| {
                    matches!(
                        value.tag(),
                        zun_core::AnyTag::Int | zun_core::AnyTag::Float | zun_core::AnyTag::String
                    )
                })
                .then(|| {
                    values
                        .iter()
                        .map(|&value| {
                            let text = self.dyn_to_string(&Value::Any(value))?;
                            Ok(text.encode_utf16().collect())
                        })
                        .collect::<Result<_, RunError>>()
                })
                .transpose()?
        };
        // A stable merge sort of the positions in `work`, which stays as it is
        // while comparisons run. Neighbouring runs already in order are kept
        // after one comparison, so a sorted array takes one per element.
        let mut order: Vec<usize> = (0..count).collect();
        let mut merged: Vec<usize> = Vec::with_capacity(count);
        let mut width = 1;
        while width < count {
            for start in (0..count).step_by(2 * width) {
                let middle = (start + width).min(count);
                let end = (start + 2 * width).min(count);
                if middle == end
                    || self.sorts_before(
                        work.get(),
                        comparator.get(),
                        keys.as_deref(),
                        order[middle - 1],
                        order[middle],
                    )?
                {
                    continue;
                }
                merged.clear();
                let (mut left, mut right) = (start, middle);
                while left < middle && right < end {
                    let (a, b) = (order[left], order[right]);
                    if self.sorts_before(work.get(), comparator.get(), keys.as_deref(), a, b)? {
                        merged.push(a);
                        left += 1;
                    } else {
                        merged.push(b);
                        right += 1;
                    }
                }
                merged.extend_from_slice(&order[left..middle]);
                // What is left of the right run is already in place.
                order[start..start + merged.len()].copy_from_slice(&merged);
            }
            width *= 2;
        }
        for index in 0..length {
            let value = zun_gc::with_current_heap(|heap| {
                if index < count {
                    heap.array_get(work.get(), order[index]).unwrap_or_else(zun_core::Any::void)
                } else if index < count + undefined_count || holes_become_undefined {
                    zun_core::Any::void()
                } else {
                    zun_core::Any::hole()
                }
            });
            // An accessor element is written through its setter and keeps its
            // slot; any other element is stored.
            let setter = zun_gc::with_current_heap(|heap| {
                let record = heap
                    .array_get(target.get(), index)
                    .and_then(|slot| slot.as_object())
                    .map(|addr| unsafe { zun_gc::Obj::from_addr(addr as *mut u64) })
                    .filter(|record| heap.dynamic_is_element_accessor(*record))?;
                Some(heap.dynamic_accessor_setter(record, "v"))
            });
            match setter {
                Some(Some(setter)) => {
                    let args = self.with_this_arg(setter, target.get(), vec![Value::Any(value)]);
                    self.invoke_function_value(setter, args)?;
                }
                Some(None) => {}
                None => {
                    zun_gc::with_current_heap_mut(|heap| {
                        heap.array_set(target.get(), index, value);
                    });
                }
            }
        }
        Ok(())
    }
}
