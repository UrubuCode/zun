//! C ABI allocation entry points used by generated native code.

use super::{
    append_native_roots, current_heap_ptr, with_active_stack_map_registry,
    with_current_heap_mut, Heap, SafepointCollection, SuspendedFrameScope,
};

/// Allocate through a raw `Heap` pointer for the `newobj` runtime call.
///
/// # Safety
/// `heap` must be a valid pointer to a live `Heap`.
pub unsafe extern "C" fn zun_gc_alloc(
    heap: *mut Heap,
    type_rid: u32,
    field_count: usize,
) -> *mut u64 {
    // SAFETY: the caller guarantees `heap` is a live Heap.
    let heap = unsafe { &mut *heap };
    heap.alloc(type_rid, zun_core::RuntimeKind::TypedInstance, field_count).addr()
}

/// Allocate through the thread's current heap for JIT `newobj` calls.
///
/// `caller_sp` is the compiled caller's stack pointer immediately before this
/// call and `caller_fp` its frame pointer. Both are read by the caller's code
/// (a register move each), so the fast path pays nothing for them; the slow path
/// publishes them as the activation's innermost compiled frame, and the
/// collection walks the frame-pointer chain from there to scan every compiled
/// caller, not only this one.
///
/// # Safety
/// A current heap must be registered via `HeapScope`.
pub unsafe extern "C" fn zun_rt_alloc(
    type_rid: u32,
    field_count: usize,
    caller_sp: usize,
    caller_fp: usize,
) -> *mut u64 {
    // Fast path: one thread-local lookup. Allocation count is a coarse fallback
    // cadence; the nursery budget is the actual generational trigger. Large
    // objects can exhaust that budget in a single call, so do not wait for the
    // count-based cadence in that case. Publishing the safepoint (in the slow
    // path) is only needed when a collection can actually run.
    //
    // Nothing is called here except in tail position, and both callees are
    // `extern "C"`, which cannot unwind into this function. The collecting path
    // used to be this function's own body, and its frame (eight saved
    // registers, 296 bytes of locals, an unwind-state store) was set up and torn
    // down around every allocation that never collected.
    if let Some(heap) = current_heap_ptr() {
        // SAFETY: `HeapScope` keeps the registered heap valid on this thread.
        let due = {
            let heap = unsafe { &mut *heap };
            heap.collection_due()
        };
        if !due {
            return unsafe { alloc_typed_instance(heap, type_rid, field_count) };
        }
    }
    unsafe { zun_rt_alloc_collecting(type_rid, field_count, caller_sp, caller_fp) }
}

/// The allocation itself, as a call that cannot unwind into its caller.
///
/// # Safety
/// `heap` must be a valid pointer to a live `Heap`.
#[inline(never)]
unsafe extern "C" fn alloc_typed_instance(
    heap: *mut Heap,
    type_rid: u32,
    field_count: usize,
) -> *mut u64 {
    // SAFETY: the caller guarantees `heap` is a live Heap.
    let heap = unsafe { &mut *heap };
    heap.alloc(type_rid, zun_core::RuntimeKind::TypedInstance, field_count).addr()
}

/// `zun_rt_alloc` once a collection is due (the cadence has already been
/// advanced by the caller), or with no heap registered, which panics here.
///
/// # Safety
/// As [`zun_rt_alloc`].
#[cold]
#[inline(never)]
unsafe extern "C" fn zun_rt_alloc_collecting(
    type_rid: u32,
    field_count: usize,
    caller_sp: usize,
    caller_fp: usize,
) -> *mut u64 {
    let has_activation = with_active_stack_map_registry(|registry| registry.is_some());
    if !has_activation {
        return with_current_heap_mut(|heap| heap.alloc(type_rid, zun_core::RuntimeKind::TypedInstance, field_count).addr());
    }
    // The JIT has already stopped at this call site. Publish its frame (the
    // exact safepoint plus the frame pointer that anchors the chain of compiled
    // callers) while the slow path runs, so a collection consumes the registered
    // stack maps of every compiled frame.
    let _frame = unsafe { SuspendedFrameScope::enter_at_call(caller_sp, caller_fp) };
    with_current_heap_mut(|heap| {
        // The layout table is moved out for the collection rather than
        // cloned, and its slot lists are shared, so a layout lookup during
        // marking or rewriting is a reference-count bump, not an allocation.
        let layouts = std::mem::take(&mut heap.reference_slots);
        let empty: std::rc::Rc<[usize]> = std::rc::Rc::from(Vec::new());
        let ref_slots = |rid: u32| layouts.get(&rid).cloned().unwrap_or_else(|| empty.clone());
        // SAFETY: the published frames and all registered roots remain stopped
        // and valid for this allocation slow path.
        let reclaimed = unsafe {
            match heap.next_collection() {
                SafepointCollection::Compacting => {
                    heap.collect_and_compact_with_registered_native_frames(
                        &mut Vec::new(),
                        &ref_slots,
                    )
                    .reclaimed_objects
                }
                SafepointCollection::Full => {
                    // The backstop: collect the whole heap without moving it,
                    // and copy the live set only if the sweep left enough free
                    // storage behind to pay for the copy. Compacting here
                    // unconditionally cost ~130 ms per compaction (debug build,
                    // 100 000 tenured objects) to reclaim nothing, because a
                    // steady state that promotes nothing fragments nothing.
                    let mut roots = Vec::new();
                    append_native_roots(&mut roots);
                    let reclaimed = heap.collect(&roots, &ref_slots);
                    let compacted = heap.compaction_warranted();
                    if compacted {
                        // The marks from the collection above are still current,
                        // so this compacts without marking the heap twice.
                        heap.compact_with_registered_native_frames(&mut Vec::new(), &ref_slots);
                    } else {
                        // A non-moving full collection promotes the nursery
                        // survivors where they stand and leaves the nursery
                        // pinned; the evacuation releases it at once, so old
                        // objects do not sit at nursery addresses for a whole
                        // epoch of record-path write barriers.
                        let mut roots = Vec::new();
                        append_native_roots(&mut roots);
                        heap.collect_young_evacuating(&mut roots, &ref_slots, &mut |_| {});
                    }
                    heap.note_backstop_collection(compacted);
                    reclaimed
                }
                SafepointCollection::Young => {
                    // The compiled frames' references come with the native roots.
                    let mut roots = Vec::new();
                    append_native_roots(&mut roots);
                    heap.collect_young_evacuating(&mut roots, &ref_slots, &mut |_| {})
                }
            }
        };
        heap.note_collection_outcome(reclaimed);
        heap.reference_slots = layouts;
        heap.alloc(type_rid, zun_core::RuntimeKind::TypedInstance, field_count).addr()
    })
}

#[cfg(test)]
mod tests {
    use super::super::{ActiveStackMapScope, Heap, HeapScope, NativeStackMap, StackMapRegistry};

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn return_pc_before_call_reads_return_address_from_pre_call_stack_pointer() {
        let mut call_frame = [0usize; 1];
        call_frame[0] = 0x1234_5678;
        let pre_call_sp = unsafe { call_frame.as_mut_ptr().add(1) as usize };

        let pc = unsafe { crate::return_pc_before_call(pre_call_sp) };

        assert_eq!(pc, call_frame[0]);
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn jit_allocation_helper_collects_using_the_registered_stack_map() {
        let mut heap = Heap::new();
        let live = heap.alloc(1, crate::RuntimeKind::TypedInstance, 0);
        let return_pc = 0x4321usize;
        let mut native_frame = [return_pc, live.addr() as usize];
        let caller_sp = unsafe { native_frame.as_mut_ptr().add(1) as usize };

        let mut registry = StackMapRegistry::new();
        registry.replace([NativeStackMap {
            pc: return_pc,
            span: 1,
            reference_slots: vec![0],
        }]);
        let _registry_scope = unsafe { ActiveStackMapScope::enter(&registry) };
        let _heap_scope = unsafe { HeapScope::enter(&mut heap) };

        for _ in 0..140_000 {
            unsafe { super::zun_rt_alloc(2, 0, caller_sp, 0) };
        }

        // 16-byte objects spend the 32 KiB nursery budget every 2048
        // allocations, so 140 000 of them run some 68 young collections: past
        // the 64th, which is the backstop (this test promotes almost nothing).
        // The backstop collects the whole heap and then moves the survivors,
        // either by compacting or by evacuating the pinned nursery, so the
        // stack-map slot rather than the stale `Obj` is the authoritative root
        // either way.
        assert!(heap.addr_index.contains(native_frame[1]));
    }
}
