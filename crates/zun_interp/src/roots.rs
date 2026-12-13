//! Interpreter frame root extraction for the managed heap.

use super::value::Value;
use super::RootLink;

/// Run a full, non-moving collection with precise roots: the current frame, the
/// linked caller chain, the interpreter's side tables, and every active native
/// root scope and [`zun_gc::Rooted`] guard.
pub(super) fn collect(
    types: &zun_types::TypeSystem,
    stack: &[Value],
    locals: &[Value],
    parent: Option<&RootLink>,
    extra_roots: &[zun_gc::Obj],
) -> usize {
    let mut roots: Vec<zun_gc::Obj> = Vec::new();
    roots.extend_from_slice(extra_roots);
    collect_frame_roots(stack, locals, &mut roots);
    if let Some(link) = parent {
        unsafe { link.append_roots(&mut roots) };
    }
    zun_gc::append_native_roots(&mut roots);
    let ref_fn = |type_rid: u32| types.reference_slots(type_rid);
    // SAFETY: roots contains every live interpreter reference at this safepoint.
    zun_gc::with_current_heap_mut(|heap| unsafe { heap.collect(&roots, &ref_fn) })
}

/// Run an evacuating minor collection for an explicitly stopped interpreter
/// chain.  Unlike `collect_young`, this path rewrites the current activation,
/// every linked caller, and the external roots in the same relocation
/// callback.  It is kept separate from the normal policy until all callers
/// can provide the complete side-table root contract.
pub(super) fn collect_young_evacuating(
    types: &zun_types::TypeSystem,
    stack: &mut [Value],
    locals: &mut [Value],
    parent: Option<&RootLink>,
    extra_roots: &[zun_gc::Obj],
    rewrite_external: &mut dyn FnMut(&zun_gc::RelocationMap),
) -> usize {
    let mut roots = Vec::new();
    roots.extend_from_slice(extra_roots);
    collect_frame_roots(stack, locals, &mut roots);
    if let Some(link) = parent {
        unsafe { link.append_roots(&mut roots) };
    }
    zun_gc::append_native_roots(&mut roots);
    let ref_fn = |type_rid: u32| types.reference_slots(type_rid);
    zun_gc::with_current_heap_mut(|heap| unsafe {
        heap.collect_young_evacuating(&mut roots, &ref_fn, &mut |relocation| {
            let _ = Value::rewrite_managed_references(stack, relocation);
            let _ = Value::rewrite_managed_references(locals, relocation);
            if let Some(link) = parent {
                let _ = link.rewrite_managed_references(relocation);
            }
            rewrite_external(relocation);
        })
    })
}

/// Run a full collection and compact the heap while the current activation's
/// value storage is exclusively borrowed by the interpreter. Caller frames
/// are intentionally excluded; nested execution remains on mark/sweep until
/// its owned frame chain can be rewritten as one unit.
pub(super) fn collect_and_compact_current(
    types: &zun_types::TypeSystem,
    stack: &mut [Value],
    locals: &mut [Value],
    extra_roots: &[zun_gc::Obj],
    rewrite_external: &mut dyn FnMut(&zun_gc::RelocationMap),
) -> usize {
    let mut roots = Vec::new();
    roots.extend_from_slice(extra_roots);
    collect_frame_roots(stack, locals, &mut roots);
    // Every sibling collector reports the registry's guards; this one used to
    // skip them, so an object held only by a `Rooted` or `RootArray` (a parked
    // caller chain across a JIT bridge, a native's local) was swept, and the
    // compaction then rewrote registry slots that no longer named a live object.
    zun_gc::append_native_roots(&mut roots);
    let ref_fn = |type_rid: u32| types.reference_slots(type_rid);
    let mut rewritten = 0;
    zun_gc::with_current_heap_mut(|heap| unsafe {
        let result =
            heap.collect_and_compact_with_relocation(&mut roots, &ref_fn, &mut |relocation| {
                rewritten += Value::rewrite_managed_references(stack, relocation);
                rewritten += Value::rewrite_managed_references(locals, relocation);
                rewrite_external(relocation);
            });
        result.reclaimed_objects + rewritten
    })
}

/// The managed address a frame value holds, if any: which carriers are frame
/// roots.
fn managed_address(value: &Value) -> Option<usize> {
    match value {
        Value::Object(object) => Some(object.addr() as usize),
        Value::Any(any) => any.as_object(),
        Value::Function(handle) => handle.environment(),
        _ => None,
    }
}

/// Add object references found in a frame's stack and locals to `roots`.
pub(crate) fn collect_frame_roots(stack: &[Value], locals: &[Value], roots: &mut Vec<zun_gc::Obj>) {
    for value in stack.iter().chain(locals.iter()) {
        if let Some(address) = managed_address(value) {
            roots.push(unsafe { zun_gc::Obj::from_addr(address as *mut u64) });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::collect_frame_roots;
    use crate::value::Value;

    #[test]
    fn object_tagged_any_values_are_frame_roots() {
        let mut roots = Vec::new();
        collect_frame_roots(
            &[Value::Any(zun_core::Any::object(0x1000))],
            &[],
            &mut roots,
        );
        assert_eq!(roots.len(), 1);
        assert_eq!(roots[0].addr() as usize, 0x1000);
    }
}

#[cfg(test)]
mod parked_chain_tests {
    use crate::state::RootLink;
    use crate::value::Value;

    fn obj(address: usize) -> zun_gc::Obj {
        // SAFETY: the address is only compared, never dereferenced.
        unsafe { zun_gc::Obj::from_addr(address as *mut u64) }
    }

    fn address(value: &Value) -> usize {
        match value {
            Value::Object(object) => object.addr() as usize,
            Value::Any(any) => any.as_object().expect("an object"),
            _ => panic!("not a reference"),
        }
    }

    #[test]
    fn a_chain_reached_from_two_calls_is_reported_and_relocated_once() {
        let mut outer = [Value::Object(obj(0x1000)), Value::Void];
        let mut inner = [Value::Any(zun_core::Any::object(0x2000))];
        let caller = RootLink {
            stack: &mut [],
            locals: &mut outer,
            parent: None,
            marks: Default::default(),
        };
        let callee = RootLink {
            stack: &mut inner,
            locals: &mut [],
            parent: Some(&caller),
            marks: Default::default(),
        };
        // SAFETY: the values are not touched while the scopes live.
        let scopes = unsafe { (caller.park(), callee.park()) };
        for _ in 0..2 {
            let mut roots = Vec::new();
            zun_gc::append_native_roots(&mut roots);
            let mut seen: Vec<usize> = roots.iter().map(|root| root.addr() as usize).collect();
            seen.sort_unstable();
            assert_eq!(seen, [0x1000, 0x2000], "each collection sees each value once");
        }
        // The first object moves to where the second was.
        let mut relocation = zun_gc::RelocationMap::new();
        relocation.insert_addresses(0x1000, 0x2000);
        relocation.insert_addresses(0x2000, 0x3000);
        unsafe {
            zun_gc::rewrite_native_roots(&relocation);
            callee.rewrite_managed_references(&relocation);
        }
        drop(scopes);
        assert_eq!(address(&outer[0]), 0x2000);
        assert_eq!(address(&inner[0]), 0x3000);
    }
}
