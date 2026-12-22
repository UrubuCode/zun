use super::*;

#[test]
fn alloc_sets_type_and_zeroes_fields() {
    let mut heap = Heap::new();
    let o = heap.alloc(7, crate::RuntimeKind::TypedInstance, 3);
    assert_eq!(o.type_rid(), 7);
    assert_ne!(o.identity_hash(), 0);
    assert_eq!(o.field(0), 0);
    assert_eq!(o.field(1), 0);
    assert_eq!(o.field(2), 0);
}

#[test]
fn function_environment_is_kept_as_a_gc_root() {
    let mut heap = Heap::new();
    let environment = heap.alloc(3, crate::RuntimeKind::TypedInstance, 0);
    let garbage = heap.alloc(4, crate::RuntimeKind::TypedInstance, 0);
    let function = zun_core::FunctionHandle::new(11, Some(environment.addr() as usize));

    let freed = unsafe {
        heap.collect_with_function_roots(&[], &[function], &|_| std::rc::Rc::from(Vec::new()))
    };
    assert_eq!(freed, 1);
    assert_eq!(heap.live_count(), 1);
    assert!(heap.addr_index.contains(environment.addr() as usize));
    assert!(!heap.addr_index.contains(garbage.addr() as usize));
}

#[test]
fn promise_result_keeps_managed_object_alive() {
    let mut heap = Heap::new();
    let promise = heap.alloc_promise();
    let result = heap.alloc(9, crate::RuntimeKind::TypedInstance, 0);
    assert_eq!(
        heap.promise_resolve(promise, zun_core::Any::object(result.addr() as usize)),
        Some(true)
    );
    assert_eq!(
        unsafe { heap.collect(&[promise], &|_| std::rc::Rc::from(Vec::new())) },
        0
    );
    assert_eq!(
        heap.promise_state(promise),
        Some(zun_core::ManagedPromiseState::Resolved)
    );
    assert_eq!(
        unsafe { heap.collect(&[], &|_| std::rc::Rc::from(Vec::new())) },
        2
    );
}

#[test]
fn map_uses_same_value_zero_and_preserves_entries() {
    let mut heap = Heap::new();
    let map = heap.alloc_map();
    let one = heap.intern_string("one");
    assert_eq!(
        heap.map_insert(map, zun_core::Any::int(1), zun_core::Any::string(one)),
        None
    );
    assert_eq!(
        heap.map_insert(
            map,
            zun_core::Any::float(f64::NAN),
            zun_core::Any::bool(true)
        ),
        None
    );
    assert_eq!(
        heap.map_get(map, zun_core::Any::int(1))
            .and_then(|v| v.as_string())
            .and_then(|h| heap.try_string(h))
            .map(|s| s.as_ref()),
        Some("one")
    );
    assert_eq!(
        heap.map_get(map, zun_core::Any::float(f64::NAN))
            .and_then(|v| v.as_bool()),
        Some(true)
    );
    assert_eq!(heap.map_len(map), Some(2));
    assert_eq!(
        heap.map_entries(map)
            .unwrap()
            .iter()
            .filter_map(|(key, _)| key.as_int())
            .collect::<Vec<_>>(),
        vec![1]
    );
    assert_eq!(heap.map_has(map, zun_core::Any::int(1)), Some(true));
    assert_eq!(heap.map_clear(map), Some(()));
    assert_eq!(heap.map_len(map), Some(0));
    assert_eq!(heap.map_has(map, zun_core::Any::int(1)), Some(false));
    let one = heap.intern_string("one-again");
    heap.map_insert(map, zun_core::Any::int(1), zun_core::Any::string(one));
    assert_eq!(
        heap.map_remove(map, zun_core::Any::int(1))
            .and_then(|(_, value)| value.as_string()),
        Some(one)
    );
    assert_eq!(heap.map_len(map), Some(0));
}

#[test]
fn map_traces_object_keys_and_values() {
    let mut heap = Heap::new();
    let map = heap.alloc_map();
    let key = heap.alloc(1, crate::RuntimeKind::TypedInstance, 0);
    let value = heap.alloc(2, crate::RuntimeKind::TypedInstance, 0);
    heap.map_insert(
        map,
        zun_core::Any::object(key.addr() as usize),
        zun_core::Any::object(value.addr() as usize),
    );
    let no_refs = |_: u32| std::rc::Rc::<[usize]>::from(Vec::new());
    let freed = unsafe { heap.collect(&[map], &no_refs) };
    assert_eq!(freed, 0);
    assert_eq!(heap.live_count(), 3);
}

#[test]
fn set_has_same_value_zero_and_traces_object_keys() {
    let mut heap = Heap::new();
    let set = heap.alloc_set();
    let key = heap.alloc(1, crate::RuntimeKind::TypedInstance, 0);
    assert_eq!(
        heap.set_add(set, zun_core::Any::object(key.addr() as usize)),
        Some(true)
    );
    assert_eq!(
        heap.set_add(set, zun_core::Any::object(key.addr() as usize)),
        Some(false)
    );
    assert_eq!(
        heap.set_has(set, zun_core::Any::object(key.addr() as usize)),
        Some(true)
    );
    assert_eq!(heap.set_len(set), Some(1));
    assert_eq!(
        heap.set_values(set)
            .unwrap()
            .iter()
            .filter_map(|value| value.as_object())
            .count(),
        1
    );
    assert_eq!(heap.set_clear(set), Some(()));
    assert_eq!(heap.set_len(set), Some(0));
    assert_eq!(
        heap.set_remove(set, zun_core::Any::object(key.addr() as usize)),
        Some(false)
    );
    assert_eq!(
        heap.set_has(set, zun_core::Any::object(key.addr() as usize)),
        Some(false)
    );
}

#[test]
fn symbols_are_isolate_local_heap_state() {
    let mut first = Heap::new();
    let mut second = Heap::new();
    // Each isolate seeds the well-known symbols first; a `Symbol.for` key
    // then resolves to the same stable id in every isolate.
    let well_known = first.symbol_count();
    assert_eq!(second.symbol_count(), well_known);
    let first_symbol = first.symbol_for("iterator");
    let second_symbol = second.symbol_for("iterator");
    assert_eq!(first_symbol, second_symbol);
    assert_eq!(first.symbol_description(first_symbol), Some("iterator"));
    assert_eq!(first.symbol_key_for(first_symbol), Some("iterator"));
    assert_eq!(first.symbol_count(), well_known + 1);
    assert_eq!(second.symbol_count(), well_known + 1);
    let unique = first.symbol_create(Some("iterator"));
    assert_ne!(unique, first_symbol);
    assert_eq!(first.symbol_key_for(unique), None);
}

#[test]
fn weak_reference_does_not_keep_target_alive() {
    let mut heap = Heap::new();
    let target = heap.alloc(1, crate::RuntimeKind::TypedInstance, 0);
    let weak = heap.weak_ref_new(target);
    assert_eq!(heap.weak_ref_get(weak), Some(target));
    let freed = unsafe { heap.collect(&[], &|_| std::rc::Rc::from(Vec::new())) };
    assert_eq!(freed, 1);
    assert_eq!(heap.weak_ref_get(weak), None);
}

#[test]
fn weak_ref_object_clears_once_its_target_is_collected() {
    // A managed WeakRef object dereferences to its target while the target
    // is rooted, and to nothing once a collection reclaims it.
    let mut heap = Heap::new();
    let target = heap.alloc(1, crate::RuntimeKind::TypedInstance, 0);
    let weak_ref = heap.alloc_weak_ref(target);
    assert_eq!(
        unsafe { heap.collect(&[weak_ref, target], &|_| std::rc::Rc::from(Vec::new())) },
        0
    );
    assert_eq!(heap.weak_ref_get_object(weak_ref), Some(target));
    // Drop the target root; only the WeakRef object stays rooted.
    unsafe { heap.collect(&[weak_ref], &|_| std::rc::Rc::from(Vec::new())) };
    assert_eq!(heap.weak_ref_get_object(weak_ref), None);
}

#[test]
fn weak_ref_to_a_closure_derefs_while_its_environment_is_live() {
    // A function value has no heap object: the WeakRef holds it through its
    // environment, so a live environment (and a collection) still derefs it,
    // and a collected one clears it.
    let mut heap = Heap::new();
    let environment = heap.alloc(2, crate::RuntimeKind::TypedInstance, 0);
    let function = zun_core::FunctionHandle::new(21, Some(environment.addr() as usize));
    let weak_ref = heap.alloc_weak_ref_function(function);
    assert!(heap.is_weak_ref_function(weak_ref));
    assert_eq!(heap.weak_ref_get_object(weak_ref), None);
    assert_eq!(heap.weak_ref_get_function(weak_ref), Some(function));
    assert_eq!(
        unsafe { heap.collect(&[weak_ref, environment], &|_| std::rc::Rc::from(Vec::new())) },
        0
    );
    assert_eq!(heap.weak_ref_get_function(weak_ref), Some(function));
    // Only the WeakRef stays rooted: the environment is reclaimed.
    unsafe { heap.collect(&[weak_ref], &|_| std::rc::Rc::from(Vec::new())) };
    assert_eq!(heap.weak_ref_get_function(weak_ref), None);
}

#[test]
fn weak_ref_to_a_function_without_an_environment_never_clears() {
    let mut heap = Heap::new();
    let function = zun_core::FunctionHandle::new(22, None);
    let weak_ref = heap.alloc_weak_ref_function(function);
    unsafe { heap.collect(&[weak_ref], &|_| std::rc::Rc::from(Vec::new())) };
    assert_eq!(heap.weak_ref_get_function(weak_ref), Some(function));
}

#[test]
fn relocation_rewrites_a_function_weak_ref_environment() {
    let mut heap = Heap::new();
    let environment = heap.alloc(2, crate::RuntimeKind::TypedInstance, 0);
    let function = zun_core::FunctionHandle::new(23, Some(environment.addr() as usize));
    let weak_owner = heap.alloc_weak_ref_function(function);
    let new_environment = unsafe { Obj::from_addr(0x8000 as *mut u64) };
    let new_owner = unsafe { Obj::from_addr(0x9000 as *mut u64) };
    let mut relocation = RelocationMap::new();
    relocation.insert(environment, new_environment);
    relocation.insert(weak_owner, new_owner);
    heap.rewrite_weak_references(&relocation);
    let id = heap
        .weak_ref_objects
        .get(&(new_owner.addr() as usize))
        .copied()
        .unwrap();
    assert_eq!(
        heap.weak_refs[id.0 as usize].target,
        Some(new_environment.addr() as usize)
    );
}

#[test]
fn weak_reference_observes_a_live_root() {
    let mut heap = Heap::new();
    let target = heap.alloc(1, crate::RuntimeKind::TypedInstance, 0);
    let weak = heap.weak_ref_new(target);
    assert_eq!(
        unsafe { heap.collect(&[target], &|_| std::rc::Rc::from(Vec::new())) },
        0
    );
    assert_eq!(heap.weak_ref_get(weak), Some(target));
}

#[test]
fn weak_map_promotes_value_only_when_key_is_live() {
    let mut heap = Heap::new();
    let weak_map = heap.weak_map_new();
    let key = heap.alloc(1, crate::RuntimeKind::TypedInstance, 0);
    let value = heap.alloc(2, crate::RuntimeKind::TypedInstance, 0);
    assert!(heap.weak_map_set(weak_map, key, value));
    assert_eq!(
        unsafe { heap.collect(&[key], &|_| std::rc::Rc::from(Vec::new())) },
        0
    );
    assert_eq!(heap.weak_map_get(weak_map), Some((key, value)));

    let key2 = heap.alloc(3, crate::RuntimeKind::TypedInstance, 0);
    let value2 = heap.alloc(4, crate::RuntimeKind::TypedInstance, 0);
    assert!(heap.weak_map_set(weak_map, key2, value2));
    assert_eq!(
        unsafe { heap.collect(&[key], &|_| std::rc::Rc::from(Vec::new())) },
        2
    );
    assert_eq!(heap.weak_map_get(weak_map), Some((key, value)));
}

#[test]
fn weak_map_promotion_traces_dynamic_value_children() {
    let mut heap = Heap::new();
    let weak_map = heap.weak_map_new();
    let key = heap.alloc(1, crate::RuntimeKind::TypedInstance, 0);
    let value = heap.alloc_dynamic();
    let child = heap.alloc(2, crate::RuntimeKind::TypedInstance, 0);
    heap.dynamic_set(value, "child", zun_core::Any::object(child.addr() as usize));
    heap.weak_map_set(weak_map, key, value);
    assert_eq!(
        unsafe { heap.collect(&[key], &|_| std::rc::Rc::from(Vec::new())) },
        0
    );
    assert_eq!(heap.live_count(), 3);
}

#[test]
fn weak_map_promotion_traces_the_nameless_weak_value_slot() {
    // The boxed value of a non-object `WeakMap` entry lives in a typed slot,
    // not in a property keyed `__wmv`: a program's own object carrying that key
    // was otherwise unwrapped by `get`. The slot is strong storage of the box,
    // so it has to be an out-edge like the properties beside it -- traced only
    // from the properties, an object stored by value was reclaimed while a live
    // key still reached the box.
    let mut heap = Heap::new();
    let weak_map = heap.weak_map_new();
    let key = heap.alloc(1, crate::RuntimeKind::TypedInstance, 0);
    let child = heap.alloc(2, crate::RuntimeKind::TypedInstance, 0);
    let value = heap.alloc_weak_value_box(zun_core::Any::object(child.addr() as usize));
    assert_eq!(
        heap.dynamic_weak_value(value).and_then(|any| any.as_object()),
        Some(child.addr() as usize)
    );
    heap.weak_map_set(weak_map, key, value);
    assert_eq!(
        unsafe { heap.collect(&[key], &|_| std::rc::Rc::from(Vec::new())) },
        0
    );
    assert_eq!(heap.live_count(), 3);
}

#[test]
fn a_plain_object_is_never_mistaken_for_a_weak_value_box() {
    // Whatever keys it carries, including the one the old encoding used.
    let mut heap = Heap::new();
    let object = heap.alloc_dynamic();
    heap.dynamic_set(object, "__wmv", zun_core::Any::int(42));
    assert_eq!(heap.dynamic_weak_value(object), None);
}

#[test]
fn weak_map_ephemeron_chain_promotes_transitively() {
    let mut heap = Heap::new();
    let first = heap.weak_map_new();
    let second = heap.weak_map_new();
    let root_key = heap.alloc(1, crate::RuntimeKind::TypedInstance, 0);
    let value1 = heap.alloc(2, crate::RuntimeKind::TypedInstance, 0);
    let value2 = heap.alloc(3, crate::RuntimeKind::TypedInstance, 0);
    assert!(heap.weak_map_set(first, root_key, value1));
    // `value1` is itself a key: promoting it must promote its own value.
    assert!(heap.weak_map_set(second, value1, value2));
    assert_eq!(
        unsafe { heap.collect(&[root_key], &|_| std::rc::Rc::from(Vec::new())) },
        0
    );
    assert_eq!(heap.weak_map_get(first), Some((root_key, value1)));
    assert_eq!(heap.weak_map_get(second), Some((value1, value2)));
}

#[test]
fn weak_map_ephemerons_survive_repeated_collections_only_for_live_keys() {
    let mut heap = Heap::new();
    let mut handles = Vec::new();
    let mut live_keys = Vec::new();
    for index in 0..64u32 {
        let weak_map = heap.weak_map_new();
        let key = heap.alloc(index + 1, crate::RuntimeKind::TypedInstance, 0);
        let value = heap.alloc(index + 100, crate::RuntimeKind::TypedInstance, 0);
        assert!(heap.weak_map_set(weak_map, key, value));
        if index % 2 == 0 {
            live_keys.push(key);
        }
        handles.push((weak_map, key, value));
    }

    let no_refs = |_: u32| std::rc::Rc::<[usize]>::from(Vec::new());
    for _ in 0..4 {
        unsafe { heap.collect(&live_keys, &no_refs) };
    }
    for (index, (weak_map, key, value)) in handles.into_iter().enumerate() {
        if index % 2 == 0 {
            assert_eq!(heap.weak_map_get(weak_map), Some((key, value)));
        } else {
            assert_eq!(heap.weak_map_get(weak_map), None);
        }
    }
}

#[test]
fn weak_map_stores_multiple_entries_until_collection() {
    let mut heap = Heap::new();
    let weak_map = heap.weak_map_new();
    let key_a = heap.alloc(1, crate::RuntimeKind::TypedInstance, 0);
    let value_a = heap.alloc(2, crate::RuntimeKind::TypedInstance, 0);
    let key_b = heap.alloc(3, crate::RuntimeKind::TypedInstance, 0);
    let value_b = heap.alloc(4, crate::RuntimeKind::TypedInstance, 0);
    assert!(heap.weak_map_set(weak_map, key_a, value_a));
    assert!(heap.weak_map_set(weak_map, key_b, value_b));
    let entries = heap.weak_map_entries(weak_map);
    assert_eq!(entries.len(), 2);
    assert!(entries.contains(&(key_a, value_a)));
    assert!(entries.contains(&(key_b, value_b)));
}

#[test]
fn weak_map_stress_cycles_with_collection_at_each_safepoint() {
    let mut heap = Heap::new();
    let weak_map = heap.weak_map_new();
    let mut live_keys = Vec::new();
    let mut entries = Vec::new();
    let ref_slots = |type_rid: u32| {
        if type_rid == 0 {
            std::rc::Rc::from(Vec::new())
        } else {
            std::rc::Rc::from(vec![0usize])
        }
    };

    for index in 0..32u32 {
        let key = heap.alloc(index + 1, crate::RuntimeKind::TypedInstance, 1);
        let value = heap.alloc(index + 100, crate::RuntimeKind::TypedInstance, 1);
        key.set_field(0, value.addr() as u64);
        value.set_field(0, key.addr() as u64);
        assert!(heap.weak_map_set(weak_map, key, value));
        if index % 2 == 0 {
            live_keys.push(key);
        }
        entries.push((key, value));
        unsafe { heap.collect(&live_keys, &ref_slots) };
    }

    let remaining = heap.weak_map_entries(weak_map);
    for (index, (key, value)) in entries.into_iter().enumerate() {
        if index % 2 == 0 {
            assert!(remaining.contains(&(key, value)));
        } else {
            assert!(!remaining.iter().any(|(candidate, _)| *candidate == key));
        }
    }
}

#[test]
fn weak_map_stress_cycles_survive_evacuating_minor_collection() {
    let mut heap = Heap::new();
    let weak_map = heap.alloc_weak_map();
    unsafe { heap.collect(&[weak_map], &|_| std::rc::Rc::from(Vec::new())) };
    let weak_map_id = heap
        .weak_map_objects
        .get(&(weak_map.addr() as usize))
        .copied()
        .unwrap();

    let mut roots = vec![weak_map];
    let mut live_key_indices = Vec::new();
    let mut key_values = Vec::new();
    let ref_slots = |type_rid: u32| {
        if type_rid == 0 {
            std::rc::Rc::from(Vec::new())
        } else {
            std::rc::Rc::from(vec![0usize])
        }
    };

    for index in 0..32u32 {
        let key = heap.alloc(index + 1, crate::RuntimeKind::TypedInstance, 1);
        let value = heap.alloc(index + 100, crate::RuntimeKind::TypedInstance, 1);
        key.set_field(0, value.addr() as u64);
        value.set_field(0, key.addr() as u64);
        assert!(heap.weak_map_set(weak_map_id, key, value));
        if index % 2 == 0 {
            live_key_indices.push(index as usize);
            roots.push(key);
        }
        key_values.push((key, value));
    }

    unsafe {
        heap.collect_young_evacuating(&mut roots, &ref_slots, &mut |_| {});
    }

    let entries = heap.weak_map_entries(weak_map_id);
    assert_eq!(entries.len(), live_key_indices.len());
    for index in live_key_indices {
        let key = roots[1 + index / 2];
        assert!(entries.iter().any(|(candidate, _)| *candidate == key));
    }
    assert!(key_values.iter().enumerate().any(|(index, (key, _))| {
        index % 2 == 1 && !heap.addr_index.contains(key.addr() as usize)
    }));
}

#[test]
fn finalization_queues_token_after_target_is_swept() {
    let mut heap = Heap::new();
    let target = heap.alloc(1, crate::RuntimeKind::TypedInstance, 0);
    heap.finalization_register(target, 99);
    assert!(heap.finalization_drain().is_empty());
    assert_eq!(
        unsafe { heap.collect(&[], &|_| std::rc::Rc::from(Vec::new())) },
        1
    );
    assert_eq!(heap.finalization_drain(), vec![99]);
    assert!(heap.finalization_drain().is_empty());
}

#[test]
fn finalization_queue_preserves_callback_routing_metadata() {
    let mut heap = Heap::new();
    let target = heap.alloc(1, crate::RuntimeKind::TypedInstance, 0);
    heap.finalization_register_with_callback(target, 99, 7);
    assert!(heap.finalization_drain_records().is_empty());
    unsafe { heap.collect(&[], &|_| std::rc::Rc::from(Vec::new())) };
    assert_eq!(
        heap.finalization_drain_records(),
        vec![FinalizationRecord {
            held: zun_core::Any::int(99),
            callback_id: 7,
            callback: None
        }]
    );
}

#[test]
fn finalization_queue_preserves_closure_callback_identity() {
    let mut heap = Heap::new();
    let target = heap.alloc(1, crate::RuntimeKind::TypedInstance, 0);
    let environment = heap.alloc(2, crate::RuntimeKind::TypedInstance, 0);
    let callback = zun_core::FunctionHandle::new(17, Some(environment.addr() as usize));
    heap.finalization_register_with_function(target, 100, callback);
    unsafe { heap.collect(&[], &|_| std::rc::Rc::from(Vec::new())) };
    let records = heap.finalization_drain_records();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].callback, Some(callback));
}

#[test]
fn finalization_delivers_an_object_held_value() {
    // An arbitrary (object) held value survives until delivery and is
    // carried on the drained record (NUCLEUS #16).
    let mut heap = Heap::new();
    let target = heap.alloc(1, crate::RuntimeKind::TypedInstance, 0);
    let held = heap.alloc(2, crate::RuntimeKind::TypedInstance, 0);
    let callback = zun_core::FunctionHandle::new(5, None);
    heap.finalization_register_with_held(
        target,
        zun_core::Any::object(held.addr() as usize),
        callback,
        0,
    );
    // The target has no root, so it is swept and the registration queued;
    // the held object must still be alive for the pending cleanup.
    unsafe { heap.collect(&[], &|_| std::rc::Rc::from(Vec::new())) };
    assert!(heap.addr_index.contains(held.addr() as usize));
    let records = heap.finalization_drain_records();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].held.as_object(), Some(held.addr() as usize));
}

#[test]
fn minor_collection_keeps_registered_callback_environment_alive() {
    let mut heap = Heap::new();
    let target = heap.alloc(1, crate::RuntimeKind::TypedInstance, 0);
    let environment = heap.alloc(2, crate::RuntimeKind::TypedInstance, 0);
    let callback = zun_core::FunctionHandle::new(17, Some(environment.addr() as usize));
    heap.finalization_register_with_function(target, 100, callback);
    unsafe { heap.collect(&[target], &|_| std::rc::Rc::from(Vec::new())) };
    let garbage = heap.alloc(3, crate::RuntimeKind::TypedInstance, 0);

    assert_eq!(
        unsafe { heap.collect_young(&[target], &|_| std::rc::Rc::from(Vec::new())) },
        1
    );
    assert!(heap.addr_index.contains(environment.addr() as usize));
    assert!(!heap.addr_index.contains(garbage.addr() as usize));
}

#[test]
fn finalization_unregister_cancels_before_target_is_swept() {
    let mut heap = Heap::new();
    let target = heap.alloc(1, crate::RuntimeKind::TypedInstance, 0);
    let id = heap.finalization_register(target, 99);
    assert!(heap.finalization_unregister(id));
    assert!(!heap.finalization_unregister(id));
    unsafe { heap.collect(&[], &|_| std::rc::Rc::from(Vec::new())) };
    assert!(heap.finalization_drain().is_empty());
}

#[test]
fn finalization_unregister_rejects_already_queued_registration() {
    let mut heap = Heap::new();
    let target = heap.alloc(1, crate::RuntimeKind::TypedInstance, 0);
    let id = heap.finalization_register(target, 101);
    unsafe { heap.collect(&[], &|_| std::rc::Rc::from(Vec::new())) };
    assert!(!heap.finalization_unregister(id));
    assert_eq!(heap.finalization_drain(), vec![101]);
}

#[test]
fn byte_buffers_roundtrip_through_the_heap() {
    let mut heap = Heap::new();
    let buffer = heap.alloc_buffer(4);
    assert_eq!(heap.buffer_len(buffer), Some(4));
    assert_eq!(heap.buffer_set(buffer, 2, 0xfe), Some(true));
    assert_eq!(heap.buffer_get(buffer, 2), Some(0xfe));
    assert_eq!(heap.buffer_set(buffer, 4, 1), Some(false));
    assert_eq!(
        unsafe { heap.collect(&[], &|_| std::rc::Rc::from(Vec::new())) },
        1
    );
    assert_eq!(heap.buffer_len(buffer), None);
}

#[test]
fn typed_buffer_views_roundtrip_through_the_heap() {
    let mut heap = Heap::new();
    let buffer = heap.alloc_buffer(16);
    assert_eq!(heap.buffer_write_u32(buffer, 0, 0xfeed_beef), Some(true));
    assert_eq!(heap.buffer_read_u32(buffer, 0), Some(0xfeed_beef));
    assert_eq!(heap.buffer_write_f64(buffer, 8, 2.5), Some(true));
    assert_eq!(heap.buffer_read_f64(buffer, 8), Some(2.5));
    assert_eq!(heap.buffer_write_u32(buffer, 14, 1), Some(false));
    let view = heap.buffer_view(buffer, 4, 8).unwrap();
    assert_eq!(
        heap.buffer_view_write_u32(buffer, view, 0, 0x1234),
        Some(true)
    );
    assert_eq!(heap.buffer_view_read_u32(buffer, view, 0), Some(0x1234));
    assert_eq!(heap.buffer_view_write_u32(buffer, view, 5, 1), Some(false));
    let bytes = zun_core::TypedArrayView::new(16, 0, 4, zun_core::TypedElement::U8).unwrap();
    assert_eq!(heap.buffer_view_write_u8(buffer, bytes, 0, 7), Some(true));
    assert_eq!(heap.buffer_view_read_u8(buffer, bytes, 0), Some(7));
    let shorts = zun_core::TypedArrayView::new(16, 0, 4, zun_core::TypedElement::U16).unwrap();
    assert_eq!(
        heap.buffer_view_write_u16(buffer, shorts, 1, 0xbeef),
        Some(true)
    );
    assert_eq!(heap.buffer_view_read_u16(buffer, shorts, 1), Some(0xbeef));
    let floats = zun_core::TypedArrayView::new(16, 8, 1, zun_core::TypedElement::F64).unwrap();
    assert_eq!(
        heap.buffer_view_write_f64(buffer, floats, 0, 1.5),
        Some(true)
    );
    assert_eq!(heap.buffer_view_read_f64(buffer, floats, 0), Some(1.5));
    let data = heap.data_view(buffer, 1, 10).unwrap();
    assert_eq!(
        heap.data_view_write_u16(buffer, data, 1, 0x1234, true),
        Some(true)
    );
    assert_eq!(heap.data_view_read_u16(buffer, data, 1, true), Some(0x1234));
    assert_eq!(
        heap.data_view_read_u16(buffer, data, 1, false),
        Some(0x3412)
    );
    assert_eq!(
        heap.data_view_write_u32(buffer, data, 3, 0xdead_beef, false),
        Some(true)
    );
    assert_eq!(
        heap.data_view_read_u32(buffer, data, 3, false),
        Some(0xdead_beef)
    );
    assert_eq!(
        heap.data_view_write_f64(buffer, data, 2, -3.5, true),
        Some(true)
    );
    assert_eq!(heap.data_view_read_f64(buffer, data, 2, true), Some(-3.5));
    assert_eq!(
        heap.data_view_write_u32(buffer, data, 7, 1, true),
        Some(false)
    );
}

#[test]
fn date_values_roundtrip_and_invalid_dates_do_not_compare() {
    let mut heap = Heap::new();
    let earlier = heap.alloc_date(Some(100));
    let later = heap.alloc_date(Some(200));
    let invalid = heap.alloc_date(None);
    assert_eq!(heap.date_millis(earlier), Some(100));
    assert_eq!(
        heap.date_compare(earlier, later),
        Some(std::cmp::Ordering::Less)
    );
    assert_eq!(heap.date_utc_date(earlier), Some((1970, 1, 1)));
    assert_eq!(heap.date_utc_time(earlier), Some((0, 0, 0, 100)));
    assert_eq!(heap.date_weekday(earlier), Some(4));
    assert_eq!(heap.date_ordinal(earlier), Some(1));
    assert_eq!(heap.date_iso(earlier).as_deref(), Some("1970-01-01"));
    assert_eq!(
        heap.date_iso_datetime(earlier).as_deref(),
        Some("1970-01-01T00:00:00.100Z")
    );
    assert_eq!(heap.date_set_millis(earlier, 200), Some(()));
    assert_eq!(heap.date_millis(earlier), Some(200));
    assert_eq!(heap.date_invalidate(earlier), Some(()));
    assert_eq!(heap.date_millis(earlier), None);
    assert_eq!(heap.date_millis(invalid), None);
    assert_eq!(heap.date_is_valid(invalid), Some(false));
    let now = heap.alloc_date_now();
    assert_eq!(heap.date_is_valid(now), Some(true));
    assert!(heap.date_millis(now).is_some());
    assert_eq!(heap.date_compare(earlier, invalid), None);
}

#[test]
fn error_values_roundtrip_through_the_heap() {
    let mut heap = Heap::new();
    let error = heap.alloc_error("TypeError", "bad value");
    assert_eq!(heap.error_name(error), Some("TypeError"));
    assert_eq!(heap.error_message(error), Some("bad value"));
    assert_eq!(heap.error_set_name(error, "RangeError"), Some(()));
    assert_eq!(heap.error_name(error), Some("RangeError"));
    assert_eq!(heap.error_set_message(error, "fixed"), Some(()));
    assert_eq!(heap.error_message(error), Some("fixed"));
    assert_eq!(
        unsafe { heap.collect(&[], &|_| std::rc::Rc::from(Vec::new())) },
        1
    );
    assert_eq!(heap.error_message(error), None);
}

#[test]
fn fields_read_back_what_was_written() {
    let mut heap = Heap::new();
    let o = heap.alloc(1, crate::RuntimeKind::TypedInstance, 2);
    o.set_field(0, 42);
    o.set_field(1, f64::to_bits(3.5));
    assert_eq!(o.field(0), 42);
    assert_eq!(f64::from_bits(o.field(1)), 3.5);
}

#[test]
fn addresses_stay_stable_across_many_allocations() {
    let mut heap = Heap::new();
    let first = heap.alloc(1, crate::RuntimeKind::TypedInstance, 4);
    first.set_field(0, 0xDEAD_BEEF);
    // Allocating many more objects (spanning several chunks) must not move
    // or corrupt the first object.
    let mut last = first;
    for i in 0..200_000u64 {
        last = heap.alloc(2, crate::RuntimeKind::TypedInstance, 4);
        last.set_field(0, i);
    }
    assert_eq!(first.field(0), 0xDEAD_BEEF);
    assert_eq!(first.type_rid(), 1);
    assert!(
        heap.chunk_count() > 1,
        "should have spanned multiple chunks"
    );
    assert_eq!(last.field(0), 199_999);
}

#[test]
fn nested_object_pointer_in_a_field() {
    let mut heap = Heap::new();
    let inner = heap.alloc(5, crate::RuntimeKind::TypedInstance, 1);
    inner.set_field(0, 99);
    let outer = heap.alloc(6, crate::RuntimeKind::TypedInstance, 1);
    outer.set_field(0, inner.addr() as u64);
    // Recover the inner object from the raw pointer stored in outer's field.
    let recovered = unsafe { Obj::from_addr(outer.field(0) as *mut u64) };
    assert_eq!(recovered.field(0), 99);
    assert_eq!(recovered.type_rid(), 5);
}

#[test]
fn dynamic_properties_roundtrip_through_the_heap() {
    let mut heap = Heap::new();
    let object = heap.alloc_dynamic();
    assert_eq!(object.runtime_kind(), Some(zun_core::RuntimeKind::PlainObject));
    assert_eq!(
        heap.dynamic_set(object, "answer", zun_core::Any::int(42)),
        None
    );
    assert_eq!(
        heap.dynamic_get(object, "answer")
            .and_then(zun_core::Any::as_int),
        Some(42)
    );
    assert_eq!(
        heap.dynamic_remove(object, "answer")
            .and_then(zun_core::Any::as_int),
        Some(42)
    );
}

#[test]
fn symbol_properties_roundtrip_through_the_heap() {
    let mut heap = Heap::new();
    let object = heap.alloc_dynamic();
    let iterator = heap.symbol_for("Symbol.iterator");
    assert_eq!(
        heap.dynamic_set_symbol(object, iterator, zun_core::Any::int(7)),
        None
    );
    assert_eq!(
        heap.dynamic_get_symbol(object, iterator)
            .and_then(zun_core::Any::as_int),
        Some(7)
    );
}

#[test]
fn callable_symbol_properties_keep_closure_environment_live() {
    let mut heap = Heap::new();
    let object = heap.alloc_dynamic();
    let iterator = heap.symbol_for("Symbol.iterator");
    let function = zun_core::FunctionHandle::new(17, Some(0x2000));
    assert_eq!(
        heap.dynamic_set_symbol_function(object, iterator, function),
        None
    );
    assert_eq!(
        heap.dynamic_get_symbol_function(object, iterator),
        Some(function)
    );
}

#[test]
fn dynamic_object_references_are_traced_by_collection() {
    let mut heap = Heap::new();
    let child = heap.alloc(7, crate::RuntimeKind::TypedInstance, 0);
    let dynamic = heap.alloc_dynamic();
    heap.dynamic_set(
        dynamic,
        "child",
        zun_core::Any::object(child.addr() as usize),
    );
    let unreachable = heap.alloc(8, crate::RuntimeKind::TypedInstance, 0);
    let no_refs = |_: u32| std::rc::Rc::<[usize]>::from(Vec::new());

    let freed = unsafe { heap.collect(&[dynamic], &no_refs) };
    assert_eq!(freed, 1);
    assert_eq!(heap.live_count(), 2);
    assert!(heap.dynamic_get(dynamic, "child").is_some());
    let _ = unreachable;
}

#[test]
fn array_storage_roundtrips_and_traces_object_elements() {
    let mut heap = Heap::new();
    let child = heap.alloc(7, crate::RuntimeKind::TypedInstance, 0);
    let array = heap.alloc_array(1);
    assert_eq!(heap.array_len(array), Some(1));
    assert_eq!(
        heap.array_set(array, 0, zun_core::Any::object(child.addr() as usize)),
        // A fresh array slot is a hole (sparse-array semantics), not an integer zero.
        Some(zun_core::Any::hole())
    );
    assert_eq!(
        heap.array_get(array, 0).and_then(zun_core::Any::as_object),
        Some(child.addr() as usize)
    );
    assert!(heap.array_insert(array, 1, zun_core::Any::int(9)));
    assert_eq!(
        heap.array_remove(array, 1).and_then(zun_core::Any::as_int),
        Some(9)
    );
    let unreachable = heap.alloc(8, crate::RuntimeKind::TypedInstance, 0);
    let no_refs = |_: u32| std::rc::Rc::<[usize]>::from(Vec::new());
    let freed = unsafe { heap.collect(&[array], &no_refs) };
    assert_eq!(freed, 1);
    assert_eq!(heap.live_count(), 2);
    let _ = unreachable;
}

#[test]
fn collect_frees_unreachable_and_keeps_reachable() {
    let mut heap = Heap::new();
    // a has one reference field (slot 0) pointing at b; c is unreferenced.
    let b = heap.alloc(2, crate::RuntimeKind::TypedInstance, 0);
    let a = heap.alloc(1, crate::RuntimeKind::TypedInstance, 1);
    a.set_field(0, b.addr() as u64);
    let _c = heap.alloc(3, crate::RuntimeKind::TypedInstance, 0);
    assert_eq!(heap.live_count(), 3);

    // Type 1 has a reference in slot 0; types 2 and 3 have none.
    let ref_slots = |type_rid: u32| {
        if type_rid == 1 {
            std::rc::Rc::from(vec![0usize])
        } else {
            std::rc::Rc::from(vec![])
        }
    };
    // Root set is just `a`; `a` keeps `b` alive; `c` is garbage.
    let freed = unsafe { heap.collect(&[a], &ref_slots) };
    assert_eq!(freed, 1);
    assert_eq!(heap.live_count(), 2);
}

#[test]
fn full_collection_promotes_surviving_objects() {
    let mut heap = Heap::new();
    let keep = heap.alloc(7, crate::RuntimeKind::TypedInstance, 0);
    let garbage = heap.alloc(8, crate::RuntimeKind::TypedInstance, 0);
    assert_eq!(heap.generation_counts(), (2, 0));

    let freed = unsafe { heap.collect(&[keep], &|_| std::rc::Rc::from(Vec::new())) };
    assert_eq!(freed, 1);
    assert_eq!(heap.generation_counts(), (0, 1));
    assert!(heap.addr_index.contains(keep.addr() as usize));
    assert!(!heap.addr_index.contains(garbage.addr() as usize));
}

#[test]
fn nursery_budget_tracks_bump_allocations_and_resets_after_minor_collection() {
    let mut heap = Heap::new();
    assert!(!heap.nursery_collection_due());
    let _object = heap.alloc(7, crate::RuntimeKind::TypedInstance, 2);
    assert!(!heap.nursery_collection_due());

    heap.nursery_budget = 32 * 1024;
    heap.nursery_bytes = heap.nursery_budget;
    assert!(heap.nursery_collection_due());
    unsafe { heap.collect_young(&[], &|_| std::rc::Rc::from(Vec::new())) };
    assert!(!heap.nursery_collection_due());
}

#[test]
fn write_barrier_remembers_old_objects_pointing_to_young_objects() {
    let mut heap = Heap::new();
    let old = heap.alloc(7, crate::RuntimeKind::TypedInstance, 1);
    unsafe { heap.collect(&[old], &|_| std::rc::Rc::from(Vec::new())) };
    let young = heap.alloc(8, crate::RuntimeKind::TypedInstance, 0);

    heap.store_field(old, 0, young.addr() as u64, true);
    assert_eq!(heap.remembered_set_len(), 1);

    heap.store_field(old, 0, 0, true);
    assert_eq!(heap.remembered_set_len(), 1);
}

#[test]
fn compaction_plan_reports_reclaimable_storage_without_moving_objects() {
    let mut heap = Heap::new();
    let live = heap.alloc(1, crate::RuntimeKind::TypedInstance, 2);
    let dead = heap.alloc(2, crate::RuntimeKind::TypedInstance, 3);
    let live_addr = live.addr();
    unsafe { heap.collect(&[live], &|_| std::rc::Rc::from(Vec::new())) };

    let plan = heap.compaction_plan();
    assert_eq!(plan.live_objects, 1);
    assert_eq!(plan.reclaimable_objects, 1);
    assert_eq!(plan.live_slots, zun_core::OBJECT_HEADER_SLOTS + 2);
    assert_eq!(live.addr(), live_addr);
    assert!(!heap.addr_index.contains(dead.addr() as usize));
}

#[test]
fn relocation_rewrites_reference_fields_without_moving_objects() {
    let mut heap = Heap::new();
    let owner = heap.alloc(1, crate::RuntimeKind::TypedInstance, 1);
    let owner_addr = owner.addr();
    let old_target = heap.alloc(2, crate::RuntimeKind::TypedInstance, 0);
    let new_target = heap.alloc(3, crate::RuntimeKind::TypedInstance, 0);
    heap.store_field(owner, 0, old_target.addr() as u64, true);

    let mut relocation = RelocationMap::new();
    relocation.insert(old_target, new_target);
    let rewritten = heap.rewrite_object_references(&relocation, &|type_rid| {
        if type_rid == 1 {
            std::rc::Rc::from(vec![0])
        } else {
            std::rc::Rc::from(vec![])
        }
    });

    assert_eq!(rewritten, 1);
    assert_eq!(owner.field(0), new_target.addr() as u64);
    assert_eq!(owner.addr(), owner_addr);
}

#[test]
fn relocation_coordinator_runs_heap_owned_passes() {
    let mut heap = Heap::new();
    let owner = heap.alloc(1, crate::RuntimeKind::TypedInstance, 1);
    let child = heap.alloc(2, crate::RuntimeKind::TypedInstance, 0);
    let new_owner = unsafe { Obj::from_addr(0x5000 as *mut u64) };
    let new_child = unsafe { Obj::from_addr(0x6000 as *mut u64) };
    heap.store_field(owner, 0, child.addr() as u64, true);
    let mut relocation = RelocationMap::new();
    relocation.insert(owner, new_owner);
    relocation.insert(child, new_child);

    assert_eq!(
        heap.rewrite_all_references(&relocation, &|type_rid| {
            if type_rid == 1 {
                std::rc::Rc::from(vec![0])
            } else {
                std::rc::Rc::from(vec![])
            }
        }),
        3
    );
    assert_eq!(heap.addr_index.get(new_owner.addr() as usize), Some(0));
    assert_eq!(heap.addr_index.get(new_child.addr() as usize), Some(1));
    assert_eq!(owner.field(0), new_child.addr() as u64);
}

#[test]
fn compaction_moves_live_objects_and_rewrites_interpreter_roots() {
    let mut heap = Heap::new();
    let owner = heap.alloc(1, crate::RuntimeKind::TypedInstance, 1);
    let child = heap.alloc(2, crate::RuntimeKind::TypedInstance, 0);
    let old_owner = owner.addr();
    let old_child = child.addr();
    heap.store_field(owner, 0, child.addr() as u64, true);
    let mut roots = vec![owner];

    let result = unsafe {
        heap.compact(&mut roots, &|type_rid| {
            if type_rid == 1 {
                std::rc::Rc::from(vec![0])
            } else {
                std::rc::Rc::from(vec![])
            }
        })
    };

    assert_eq!(result.moved_objects, 2);
    assert_eq!(result.rewritten_references, 1);
    assert_ne!(roots[0].addr(), old_owner);
    let new_child = roots[0].field(0) as *mut u64;
    assert_ne!(new_child, old_child);
    assert!(heap.addr_index.contains(roots[0].addr() as usize));
    assert!(heap.addr_index.contains(new_child as usize));
    assert_eq!(heap.live_count(), 2);
}

#[test]
fn compaction_callback_exposes_forwarding_map_before_release() {
    let mut heap = Heap::new();
    let object = heap.alloc(1, crate::RuntimeKind::TypedInstance, 0);
    let old_address = object.addr() as usize;
    let mut roots = vec![object];
    let mut relocated = None;

    let result = unsafe {
        heap.compact_with_relocation(&mut roots, &|_| std::rc::Rc::from(Vec::new()), &mut |map| {
            relocated = Some(map.relocate_address(old_address))
        })
    };

    assert_eq!(result.moved_objects, 1);
    assert_eq!(relocated, Some(roots[0].addr() as usize));
    assert!(relocated.is_some_and(|address| address != old_address));
}

#[test]
fn collect_and_compact_reclaims_dead_objects_before_moving_survivors() {
    let mut heap = Heap::new();
    let owner = heap.alloc(1, crate::RuntimeKind::TypedInstance, 1);
    let child = heap.alloc(2, crate::RuntimeKind::TypedInstance, 0);
    let dead = heap.alloc(3, crate::RuntimeKind::TypedInstance, 0);
    let old_child = child.addr();
    let dead_addr = dead.addr();
    heap.store_field(owner, 0, child.addr() as u64, true);
    let mut roots = vec![owner];

    let result = unsafe {
        heap.collect_and_compact(&mut roots, &|type_rid| {
            if type_rid == 1 {
                std::rc::Rc::from(vec![0])
            } else {
                std::rc::Rc::from(vec![])
            }
        })
    };

    assert_eq!(result.reclaimed_objects, 1);
    assert_eq!(result.moved_objects, 2);
    assert_eq!(heap.live_count(), 2);
    assert!(!heap.addr_index.contains(dead_addr as usize));
    assert_ne!(roots[0], owner);
    assert_ne!(roots[0].field(0) as *mut u64, old_child);
}

#[test]
fn compaction_rewrites_active_native_roots_before_releasing_chunks() {
    let mut heap = Heap::new();
    let object = heap.alloc(1, crate::RuntimeKind::TypedInstance, 0);
    let old_address = object.addr();
    let native_roots = RootArray::from_objects([object]);
    let mut roots = vec![object];

    let result = unsafe { heap.compact(&mut roots, &|_| std::rc::Rc::from(Vec::new())) };

    assert_eq!(result.moved_objects, 1);
    assert_eq!(result.rewritten_references, 1);
    assert_ne!(roots[0].addr(), old_address);
    assert_eq!(native_roots.get(0), Some(roots[0]));
}

#[test]
fn compaction_rewrites_a_stopped_native_frame_stack_map() {
    let mut heap = Heap::new();
    let object = heap.alloc(1, crate::RuntimeKind::TypedInstance, 0);
    let mut frame = [0u8; 8];
    unsafe {
        (frame.as_mut_ptr() as *mut u64).write_unaligned(object.addr() as u64);
    }
    let mut registry = StackMapRegistry::new();
    registry.replace([NativeStackMap {
        pc: 20,
        span: 1,
        reference_slots: vec![0],
    }]);
    let mut roots = vec![object];

    let result = unsafe {
        heap.compact_with_native_frame(
            &mut roots,
            &|_| std::rc::Rc::from(Vec::new()),
            &registry,
            20,
            frame.as_mut_ptr(),
        )
    };

    assert_eq!(result.moved_objects, 1);
    assert_eq!(result.rewritten_references, 1);
    assert_eq!(
        unsafe { (frame.as_ptr() as *const u64).read_unaligned() },
        roots[0].addr() as u64
    );
}

#[test]
fn compaction_rewrites_multiple_stopped_native_frames() {
    let mut heap = Heap::new();
    let object = heap.alloc(1, crate::RuntimeKind::TypedInstance, 0);
    let mut first = [0u8; 8];
    let mut second = [0u8; 8];
    unsafe {
        (first.as_mut_ptr() as *mut u64).write_unaligned(object.addr() as u64);
        (second.as_mut_ptr() as *mut u64).write_unaligned(object.addr() as u64);
    }
    let mut first_registry = StackMapRegistry::new();
    first_registry.replace([NativeStackMap {
        pc: 30,
        span: 1,
        reference_slots: vec![0],
    }]);
    let mut second_registry = StackMapRegistry::new();
    second_registry.replace([NativeStackMap {
        pc: 40,
        span: 1,
        reference_slots: vec![0],
    }]);
    let frames = [
        StoppedNativeFrame {
            registry: &first_registry,
            pc: 30,
            sp: first.as_mut_ptr(),
        },
        StoppedNativeFrame {
            registry: &second_registry,
            pc: 40,
            sp: second.as_mut_ptr(),
        },
    ];
    let mut roots = vec![object];

    let result = unsafe {
        heap.compact_with_native_frames(&mut roots, &|_| std::rc::Rc::from(Vec::new()), &frames)
    };

    assert_eq!(result.moved_objects, 1);
    assert_eq!(result.rewritten_references, 2);
    assert_eq!(
        unsafe { (first.as_ptr() as *const u64).read_unaligned() },
        roots[0].addr() as u64
    );
    assert_eq!(
        unsafe { (second.as_ptr() as *const u64).read_unaligned() },
        roots[0].addr() as u64
    );
}

#[test]
fn compaction_rewrites_registered_native_frame_stack_map() {
    let mut heap = Heap::new();
    let object = heap.alloc(1, crate::RuntimeKind::TypedInstance, 0);
    let mut frame = [0u8; 8];
    unsafe {
        (frame.as_mut_ptr() as *mut u64).write_unaligned(object.addr() as u64);
    }
    let mut registry = StackMapRegistry::new();
    registry.replace([NativeStackMap {
        pc: 50,
        span: 1,
        reference_slots: vec![0],
    }]);
    let _scope = unsafe { ActiveNativeFrameScope::enter(&registry, 50, frame.as_mut_ptr()) };
    let mut roots = vec![object];

    let result = unsafe {
        heap.compact_with_registered_native_frames(&mut roots, &|_| std::rc::Rc::from(Vec::new()))
    };

    assert_eq!(result.moved_objects, 1);
    assert_eq!(result.rewritten_references, 1);
    assert_eq!(
        unsafe { (frame.as_ptr() as *const u64).read_unaligned() },
        roots[0].addr() as u64
    );
}

#[test]
fn collection_marks_registered_native_frame_roots() {
    let mut heap = Heap::new();
    let object = heap.alloc(1, crate::RuntimeKind::TypedInstance, 0);
    let mut frame = [0u8; 8];
    unsafe {
        (frame.as_mut_ptr() as *mut u64).write_unaligned(object.addr() as u64);
    }
    let mut registry = StackMapRegistry::new();
    registry.replace([NativeStackMap {
        pc: 60,
        span: 1,
        reference_slots: vec![0],
    }]);
    let _scope = unsafe { ActiveNativeFrameScope::enter(&registry, 60, frame.as_mut_ptr()) };

    let reclaimed = unsafe {
        heap.collect_with_registered_native_frames(&[], &|_| std::rc::Rc::from(Vec::new()))
    };

    assert_eq!(reclaimed, 0);
    assert_eq!(heap.live_count(), 1);
}

#[test]
fn collect_and_compact_preserves_registered_native_frame_roots() {
    let mut heap = Heap::new();
    let object = heap.alloc(1, crate::RuntimeKind::TypedInstance, 0);
    let old_address = object.addr();
    let mut frame = [0u8; 8];
    unsafe {
        (frame.as_mut_ptr() as *mut u64).write_unaligned(old_address as u64);
    }
    let mut registry = StackMapRegistry::new();
    registry.replace([NativeStackMap {
        pc: 70,
        span: 1,
        reference_slots: vec![0],
    }]);
    let _scope = unsafe { ActiveNativeFrameScope::enter(&registry, 70, frame.as_mut_ptr()) };
    let mut roots = Vec::new();

    let result = unsafe {
        heap.collect_and_compact_with_registered_native_frames(&mut roots, &|_| {
            std::rc::Rc::from(Vec::new())
        })
    };

    assert_eq!(result.reclaimed_objects, 0);
    assert_eq!(result.moved_objects, 1);
    assert_eq!(heap.live_count(), 1);
    let moved_address = unsafe { (frame.as_ptr() as *const u64).read_unaligned() } as *mut u64;
    assert_ne!(moved_address, old_address);
    assert_eq!(
        moved_address,
        heap.records
            .iter()
            .find(|record| record.alive)
            .unwrap()
            .addr
    );
}

#[test]
fn collect_and_compact_marks_root_arrays() {
    let mut heap = Heap::new();
    let object = heap.alloc(1, crate::RuntimeKind::TypedInstance, 0);
    let old_address = object.addr();
    let roots = RootArray::from_objects([object]);
    let mut registry = StackMapRegistry::new();
    registry.replace([NativeStackMap {
        pc: 75,
        span: 1,
        reference_slots: Vec::new(),
    }]);
    let _scope = unsafe { ActiveNativeFrameScope::enter(&registry, 75, std::ptr::null_mut()) };
    let mut explicit_roots = Vec::new();

    let result = unsafe {
        heap.collect_and_compact_with_registered_native_frames(&mut explicit_roots, &|_| {
            std::rc::Rc::from(Vec::new())
        })
    };

    assert_eq!(result.reclaimed_objects, 0);
    assert_eq!(result.moved_objects, 1);
    assert_ne!(roots.get(0).expect("still rooted").addr(), old_address);
    assert_eq!(heap.live_count(), 1);
}

#[test]
fn collect_and_compact_accepts_explicit_native_frames() {
    let mut heap = Heap::new();
    let object = heap.alloc(1, crate::RuntimeKind::TypedInstance, 0);
    let old_address = object.addr();
    let mut frame = [0u8; 8];
    unsafe {
        (frame.as_mut_ptr() as *mut u64).write_unaligned(old_address as u64);
    }
    let mut registry = StackMapRegistry::new();
    registry.replace([NativeStackMap {
        pc: 80,
        span: 1,
        reference_slots: vec![0],
    }]);
    let frames = [StoppedNativeFrame {
        registry: &registry,
        pc: 80,
        sp: frame.as_mut_ptr(),
    }];

    let result = unsafe {
        heap.collect_and_compact_with_native_frames(
            &mut Vec::new(),
            &|_| std::rc::Rc::from(Vec::new()),
            &frames,
        )
    };

    assert_eq!(result.reclaimed_objects, 0);
    assert_eq!(result.moved_objects, 1);
    let moved_address = unsafe { (frame.as_ptr() as *const u64).read_unaligned() } as *mut u64;
    assert_ne!(moved_address, old_address);
}

#[test]
fn young_collection_marks_registered_native_frame_roots() {
    let mut heap = Heap::new();
    let object = heap.alloc(1, crate::RuntimeKind::TypedInstance, 0);
    let mut frame = [0u8; 8];
    unsafe {
        (frame.as_mut_ptr() as *mut u64).write_unaligned(object.addr() as u64);
    }
    let mut registry = StackMapRegistry::new();
    registry.replace([NativeStackMap {
        pc: 90,
        span: 1,
        reference_slots: vec![0],
    }]);
    let _scope = unsafe { ActiveNativeFrameScope::enter(&registry, 90, frame.as_mut_ptr()) };

    let reclaimed = unsafe {
        heap.collect_young_with_registered_native_frames(&[], &|_| std::rc::Rc::from(Vec::new()))
    };

    assert_eq!(reclaimed, 0);
    assert_eq!(heap.live_count(), 1);
}

#[test]
fn compaction_rewrites_data_view_buffer_fields_and_indexes() {
    compaction_rewrites_data_view_buffer_fields_and_indexes_for(false);
}

#[test]
fn compaction_rewrites_data_view_resizable_buffer_fields_and_indexes() {
    compaction_rewrites_data_view_buffer_fields_and_indexes_for(true);
}

/// A fixed buffer's bytes travel inline with the object; a resizable buffer's
/// side-table entry has to be re-keyed to the new address. Both must read back
/// the same bytes after the move.
fn compaction_rewrites_data_view_buffer_fields_and_indexes_for(resizable: bool) {
    let mut heap = Heap::new();
    let buffer = if resizable {
        heap.alloc_resizable_buffer(8, 16).unwrap()
    } else {
        heap.alloc_buffer(8)
    };
    heap.buffer_write_u32(buffer, 0, 0xCAFE_F00D);
    let view = heap.alloc_data_view(buffer, 0, 8).unwrap();
    let mut roots = vec![view];

    unsafe {
        heap.compact(&mut roots, &|type_rid| {
            if type_rid == 0 {
                std::rc::Rc::from(vec![0])
            } else {
                std::rc::Rc::from(vec![])
            }
        });
    }

    let moved_buffer = roots[0].field(0) as usize;
    assert_eq!(heap.buffers.contains_key(&moved_buffer), resizable);
    let moved_buffer = unsafe { Obj::from_addr(moved_buffer as *mut u64) };
    assert_eq!(heap.buffer_len(moved_buffer), Some(8));
    assert_eq!(heap.buffer_read_u32(moved_buffer, 0), Some(0xCAFE_F00D));
    assert!(heap.data_views.contains_key(&(roots[0].addr() as usize)));
}

#[test]
fn relocation_rewrites_strong_collection_references() {
    let mut heap = Heap::new();
    let array = heap.alloc_array(1);
    let map = heap.alloc_map();
    let old_target = heap.alloc(2, crate::RuntimeKind::TypedInstance, 0);
    let new_target = heap.alloc(3, crate::RuntimeKind::TypedInstance, 0);
    heap.array_set(array, 0, zun_core::Any::object(old_target.addr() as usize));
    heap.map_insert(
        map,
        zun_core::Any::object(old_target.addr() as usize),
        zun_core::Any::object(old_target.addr() as usize),
    );

    let mut relocation = RelocationMap::new();
    relocation.insert(old_target, new_target);
    assert_eq!(heap.rewrite_auxiliary_references(&relocation), 3);
    assert_eq!(
        heap.array_get(array, 0).and_then(|value| value.as_object()),
        Some(new_target.addr() as usize)
    );
    let entries = heap.map_entries(map).unwrap();
    assert_eq!(entries[0].0.as_object(), Some(new_target.addr() as usize));
    assert_eq!(entries[0].1.as_object(), Some(new_target.addr() as usize));
}

#[test]
fn relocation_rewrites_iterator_indexes_and_targets() {
    let mut heap = Heap::new();
    let old_array = heap.alloc_array(0);
    let new_array = heap.alloc_array(0);
    let iterator = heap.alloc_array_iterator(old_array).unwrap();
    let new_iterator = heap.alloc(0, crate::RuntimeKind::TypedInstance, 1);
    let mut relocation = RelocationMap::new();
    relocation.insert(old_array, new_array);
    relocation.insert(iterator, new_iterator);

    assert_eq!(heap.rewrite_iterator_references(&relocation), 2);
    assert_eq!(heap.array_iterator_done(new_iterator), Some(true));
    assert_eq!(new_iterator.field(0), new_array.addr() as u64);
    assert!(heap.array_iterator_done(iterator).is_none());
}

#[test]
fn relocation_rewrites_weak_metadata_without_promoting_it() {
    let mut heap = Heap::new();
    let weak_owner = heap.alloc_weak_map();
    let old_key = heap.alloc(1, crate::RuntimeKind::TypedInstance, 0);
    let old_value = heap.alloc(3, crate::RuntimeKind::TypedInstance, 0);
    let new_owner = unsafe { Obj::from_addr(0x5000 as *mut u64) };
    let new_key = unsafe { Obj::from_addr(0x6000 as *mut u64) };
    let new_value = unsafe { Obj::from_addr(0x7000 as *mut u64) };
    assert!(heap.weak_map_set_object(weak_owner, old_key, old_value));
    let weak_ref = heap.weak_ref_new(old_key);

    let mut relocation = RelocationMap::new();
    relocation.insert(weak_owner, new_owner);
    relocation.insert(old_key, new_key);
    relocation.insert(old_value, new_value);
    assert_eq!(heap.rewrite_weak_references(&relocation), 4);

    assert_eq!(
        heap.weak_refs[weak_ref.0 as usize].target,
        Some(new_key.addr() as usize)
    );
    let weak_map_id = heap
        .weak_map_objects
        .get(&(new_owner.addr() as usize))
        .copied()
        .unwrap();
    assert_eq!(
        heap.weak_maps[weak_map_id.0 as usize].entries,
        vec![(new_key.addr() as usize, new_value.addr() as usize)]
    );
    assert!(heap.weak_map_get_object(weak_owner).is_none());
}

#[test]
fn relocation_rewrites_promise_and_proxy_state() {
    let mut heap = Heap::new();
    let promise = heap.alloc_promise();
    let target = heap.alloc(1, crate::RuntimeKind::TypedInstance, 0);
    let handler = heap.alloc(3, crate::RuntimeKind::TypedInstance, 0);
    let proxy = heap.alloc_proxy(target, handler);
    let new_promise = unsafe { Obj::from_addr(0x5000 as *mut u64) };
    let new_target = unsafe { Obj::from_addr(0x6000 as *mut u64) };
    let new_handler = unsafe { Obj::from_addr(0x7000 as *mut u64) };
    let new_proxy = unsafe { Obj::from_addr(0x8000 as *mut u64) };
    heap.promise_resolve(promise, zun_core::Any::object(target.addr() as usize));

    let mut relocation = RelocationMap::new();
    relocation.insert(promise, new_promise);
    relocation.insert(proxy, new_proxy);
    relocation.insert(target, new_target);
    relocation.insert(handler, new_handler);
    assert_eq!(heap.rewrite_runtime_references(&relocation), 9);

    assert_eq!(
        heap.promise_result(new_promise)
            .and_then(|value| value.as_object()),
        Some(new_target.addr() as usize)
    );
    assert_eq!(heap.proxy_target(new_proxy), Some(new_target));
    assert_eq!(heap.proxy_handler(new_proxy), Some(new_handler));
    assert!(heap.promise_result(promise).is_none());
}

#[test]
fn minor_collection_reclaims_unreachable_young_and_promotes_reachable_young() {
    let mut heap = Heap::new();
    let old = heap.alloc(7, crate::RuntimeKind::TypedInstance, 1);
    unsafe { heap.collect(&[old], &|_| std::rc::Rc::from(vec![0usize])) };
    let young = heap.alloc(8, crate::RuntimeKind::TypedInstance, 0);
    let garbage = heap.alloc(9, crate::RuntimeKind::TypedInstance, 0);
    heap.store_field(old, 0, young.addr() as u64, true);

    let freed = unsafe { heap.collect_young(&[], &|_| std::rc::Rc::from(vec![0usize])) };
    assert_eq!(freed, 1);
    assert!(heap.addr_index.contains(old.addr() as usize));
    assert!(heap.addr_index.contains(young.addr() as usize));
    assert!(!heap.addr_index.contains(garbage.addr() as usize));
    assert_eq!(heap.generation_counts(), (0, 2));
}

#[test]
fn evacuating_minor_collection_rewrites_roots_and_old_to_young_fields() {
    let mut heap = Heap::new();
    let old = heap.alloc(7, crate::RuntimeKind::TypedInstance, 1);
    unsafe { heap.collect(&[old], &|_| std::rc::Rc::from(vec![0usize])) };
    let young = heap.alloc(8, crate::RuntimeKind::TypedInstance, 0);
    let old_young_address = young.addr();
    heap.store_field(old, 0, old_young_address as u64, true);
    let mut roots = vec![old, young];
    let mut relocated = false;

    let freed = unsafe {
        heap.collect_young_evacuating(
            &mut roots,
            &|_| std::rc::Rc::from(vec![0usize]),
            &mut |map| {
                relocated =
                    map.relocate_address(old_young_address as usize) != old_young_address as usize;
            },
        )
    };

    assert_eq!(freed, 0);
    assert!(relocated);
    assert_ne!(roots[1].addr(), old_young_address);
    // `old` was promoted in place by the full collection above, so its storage
    // is nursery storage and this evacuation moves it as well; the live handle
    // is the rewritten root, not the stale local.
    assert_eq!(roots[0].field(0), roots[1].addr() as u64);
    assert_eq!(heap.generation_counts(), (0, 2));
}

#[test]
fn evacuating_minor_collection_rewrites_addressed_array_side_tables() {
    let mut heap = Heap::new();
    let array = heap.alloc_array(1);
    let old_address = array.addr();
    let mut roots = vec![array];

    unsafe {
        heap.collect_young_evacuating(&mut roots, &|_| std::rc::Rc::from(Vec::new()), &mut |_| {})
    };

    assert_ne!(roots[0].addr(), old_address);
    assert_eq!(heap.array_len(roots[0]), Some(1));
    assert_eq!(heap.array_len(array), None);
}

#[test]
fn evacuating_minor_collection_rewrites_stopped_native_frame_roots() {
    let mut heap = Heap::new();
    let old = heap.alloc(7, crate::RuntimeKind::TypedInstance, 0);
    unsafe { heap.collect(&[old], &|_| std::rc::Rc::from(Vec::new())) };
    let young = heap.alloc(8, crate::RuntimeKind::TypedInstance, 0);
    let old_address = young.addr();
    let mut frame = [0u8; 8];
    unsafe {
        (frame.as_mut_ptr() as *mut u64).write_unaligned(old_address as u64);
    }
    let mut registry = StackMapRegistry::new();
    registry.replace([NativeStackMap {
        pc: 91,
        span: 1,
        reference_slots: vec![0],
    }]);
    let frames = [StoppedNativeFrame {
        registry: &registry,
        pc: 91,
        sp: frame.as_mut_ptr(),
    }];
    let mut roots = vec![old];

    let freed = unsafe {
        heap.collect_young_evacuating_with_native_frames(
            &mut roots,
            &|_| std::rc::Rc::from(Vec::new()),
            &frames,
            &mut |_| {},
        )
    };

    assert_eq!(freed, 0);
    let moved = unsafe { (frame.as_ptr() as *const u64).read_unaligned() } as *mut u64;
    assert_ne!(moved, old_address);
    assert!(heap.addr_index.contains(moved as usize));
}

#[test]
fn minor_collection_clears_dead_young_weak_references() {
    let mut heap = Heap::new();
    let old = heap.alloc(7, crate::RuntimeKind::TypedInstance, 0);
    unsafe { heap.collect(&[old], &|_| std::rc::Rc::from(Vec::new())) };
    let young = heap.alloc(8, crate::RuntimeKind::TypedInstance, 0);
    let weak = heap.weak_ref_new(young);

    assert_eq!(
        unsafe { heap.collect_young(&[old], &|_| std::rc::Rc::from(Vec::new())) },
        1
    );
    assert_eq!(heap.weak_ref_get(weak), None);
    assert!(heap.addr_index.contains(old.addr() as usize));
}

#[test]
fn side_table_reference_writes_enter_the_remembered_set() {
    let mut heap = Heap::new();
    let array = heap.alloc_array(1);
    let map = heap.alloc_map();
    let set = heap.alloc_set();
    let dynamic = heap.alloc_dynamic();
    let promise = heap.alloc_promise();
    unsafe {
        heap.collect(&[array, map, set, dynamic, promise], &|_| {
            std::rc::Rc::from(Vec::new())
        })
    };
    let child = heap.alloc(8, crate::RuntimeKind::TypedInstance, 0);

    assert!(heap
        .array_set(array, 0, zun_core::Any::object(child.addr() as usize))
        .is_some());
    assert_eq!(heap.remembered_set_len(), 1);
    heap.map_insert(
        map,
        zun_core::Any::object(child.addr() as usize),
        zun_core::Any::int(1),
    );
    assert_eq!(heap.remembered_set_len(), 2);
    heap.set_add(set, zun_core::Any::object(child.addr() as usize));
    assert_eq!(heap.remembered_set_len(), 3);
    heap.dynamic_set(
        dynamic,
        "child",
        zun_core::Any::object(child.addr() as usize),
    );
    assert_eq!(heap.remembered_set_len(), 4);
    heap.promise_resolve(promise, zun_core::Any::object(child.addr() as usize));

    assert_eq!(heap.remembered_set_len(), 5);
}

#[test]
fn weak_map_writes_remember_an_old_owner_for_minor_ephemeron_scanning() {
    let mut heap = Heap::new();
    let weak_map = heap.alloc_weak_map();
    unsafe { heap.collect(&[weak_map], &|_| std::rc::Rc::from(Vec::new())) };
    let key = heap.alloc(8, crate::RuntimeKind::TypedInstance, 0);
    let value = heap.alloc(9, crate::RuntimeKind::TypedInstance, 0);

    assert!(heap.weak_map_set_object(weak_map, key, value));
    assert_eq!(heap.remembered_set_len(), 1);
}

#[test]
fn collection_reuses_freed_blocks() {
    let mut heap = Heap::new();
    let keep = heap.alloc(1, crate::RuntimeKind::TypedInstance, 2);
    let garbage = heap.alloc(1, crate::RuntimeKind::TypedInstance, 2);
    let garbage_addr = garbage.addr();
    let garbage_hash = garbage.identity_hash();
    let no_refs = |_: u32| std::rc::Rc::<[usize]>::from(Vec::new());

    let freed = unsafe { heap.collect(&[keep], &no_refs) };
    assert_eq!(freed, 1);
    // A new allocation of the same size reuses the reclaimed block.
    let reused = heap.alloc(9, crate::RuntimeKind::TypedInstance, 2);
    assert_eq!(reused.addr(), garbage_addr);
    assert_ne!(reused.identity_hash(), garbage_hash);
    assert_eq!(reused.type_rid(), 9);
    assert_eq!(reused.field(0), 0); // reused block was zeroed
}

#[test]
fn transitively_reachable_objects_survive() {
    let mut heap = Heap::new();
    // Chain a -> b -> c, all type 1 with a single reference in slot 0.
    let c = heap.alloc(1, crate::RuntimeKind::TypedInstance, 1);
    let b = heap.alloc(1, crate::RuntimeKind::TypedInstance, 1);
    let a = heap.alloc(1, crate::RuntimeKind::TypedInstance, 1);
    b.set_field(0, c.addr() as u64);
    a.set_field(0, b.addr() as u64);
    let unreachable = heap.alloc(1, crate::RuntimeKind::TypedInstance, 1);
    let _ = unreachable;

    let ref_slots = |_: u32| std::rc::Rc::from(vec![0usize]);
    let freed = unsafe { heap.collect(&[a], &ref_slots) };
    assert_eq!(freed, 1); // only the detached object
    assert_eq!(heap.live_count(), 3);
}

#[test]
fn string_table_roundtrip() {
    let mut heap = Heap::new();
    let h = heap.intern_string("hello");
    assert_eq!(&**heap.string(h), "hello");
}

#[test]
fn extern_alloc_matches_method_alloc() {
    let mut heap = Heap::new();
    let ptr = unsafe { zun_gc_alloc(&mut heap as *mut Heap, 3, 2) };
    let o = unsafe { Obj::from_addr(ptr) };
    assert_eq!(o.type_rid(), 3);
    o.set_field(1, 7);
    assert_eq!(o.field(1), 7);
}

#[test]
fn a_root_array_contributes_to_the_root_set() {
    let mut heap = Heap::new();
    let object = heap.alloc(1, crate::RuntimeKind::TypedInstance, 0);
    let _registered = RootArray::from_objects([object]);
    let mut roots = Vec::new();
    append_native_roots(&mut roots);
    assert_eq!(roots, [object]);
}

#[test]
fn collection_keeps_native_roots_alive() {
    let mut heap = Heap::new();
    let object = heap.alloc(1, crate::RuntimeKind::TypedInstance, 0);
    let _registered = RootArray::from_objects([object]);
    let freed = unsafe { heap.collect_with_native_roots(&[], &|_| std::rc::Rc::from(Vec::new())) };
    assert_eq!(freed, 0);
    assert_eq!(heap.live_count(), 1);
}

#[test]
fn nested_root_arrays_restore_the_outer_frame() {
    let mut heap = Heap::new();
    let outer_object = heap.alloc(1, crate::RuntimeKind::TypedInstance, 0);
    let inner_object = heap.alloc(2, crate::RuntimeKind::TypedInstance, 0);
    let outer = [outer_object];
    let outer_scope = RootArray::from_objects(outer);

    let mut roots = Vec::new();
    append_native_roots(&mut roots);
    assert_eq!(roots, outer);

    {
        let _inner_scope = RootArray::from_objects([inner_object]);
        roots.clear();
        append_native_roots(&mut roots);
        assert_eq!(roots, vec![outer_object, inner_object]);
        let freed =
            unsafe { heap.collect_with_native_roots(&[], &|_| std::rc::Rc::from(Vec::new())) };
        assert_eq!(freed, 0);
        assert_eq!(heap.live_count(), 2);
    }

    roots.clear();
    append_native_roots(&mut roots);
    assert_eq!(roots, outer);
    let freed = unsafe { heap.collect_with_native_roots(&[], &|_| std::rc::Rc::from(Vec::new())) };
    assert_eq!(freed, 1);
    assert_eq!(heap.live_count(), 1);
    drop(outer_scope);
    roots.clear();
    append_native_roots(&mut roots);
    assert!(roots.is_empty());
}

#[test]
fn root_arrays_can_unwind_out_of_order() {
    let mut heap = Heap::new();
    let outer_object = heap.alloc(1, crate::RuntimeKind::TypedInstance, 0);
    let outer = [outer_object];
    let outer_scope = RootArray::from_objects(outer);
    let inner_scope = RootArray::from_objects(outer);

    drop(outer_scope);
    let mut roots = Vec::new();
    append_native_roots(&mut roots);
    assert_eq!(roots, outer);

    drop(inner_scope);
    roots.clear();
    append_native_roots(&mut roots);
    assert!(roots.is_empty());
}

#[test]
fn recycled_root_array_storage_still_roots_and_relocates() {
    // A dropped `RootArray` hands its storage back to a thread-local spare list
    // so a hot JIT entry point roots its arguments without allocating. The
    // hazard is a stale address surviving in recycled storage, which would root
    // a dead object or hand the collector a freed one, so a recycled array must
    // report exactly its own objects and nothing else.
    let mut heap = Heap::new();
    let first = heap.alloc(1, crate::RuntimeKind::TypedInstance, 0);
    let second = heap.alloc(1, crate::RuntimeKind::TypedInstance, 0);

    // Fill and drop, out of order, so storage reaches the spare list.
    let outer = RootArray::from_objects([first, second]);
    let inner = RootArray::from_objects([first]);
    drop(outer);
    drop(inner);

    // The next array takes recycled storage and must report only `second`.
    let reused = RootArray::from_objects([second]);
    let mut roots = Vec::new();
    append_native_roots(&mut roots);
    assert_eq!(roots, [second], "recycled storage reported a stale address");

    // The address form fills recycled storage the same way.
    let by_address =
        RootArray::from_addresses(|out| out.push(second.addr() as usize)).expect("non-empty");
    roots.clear();
    append_native_roots(&mut roots);
    assert_eq!(roots, [second, second], "both arrays hold the same object");

    // An empty fill registers nothing at all.
    assert!(RootArray::from_addresses(|_| {}).is_none());

    drop(by_address);
    drop(reused);
    roots.clear();
    append_native_roots(&mut roots);
    assert!(roots.is_empty());
}

#[test]
fn stack_map_lookup_matches_the_registered_span() {
    let mut registry = StackMapRegistry::new();
    registry.replace([
        NativeStackMap {
            pc: 200,
            span: 8,
            reference_slots: Vec::new(),
        },
        NativeStackMap {
            pc: 100,
            span: 16,
            reference_slots: Vec::new(),
        },
    ]);
    assert_eq!(registry.lookup(100).unwrap().pc, 100);
    assert_eq!(registry.lookup(115).unwrap().pc, 100);
    assert!(registry.lookup(116).is_none());
    assert!(registry.lookup(99).is_none());
    assert_eq!(registry.lookup(203).unwrap().pc, 200);
    assert!(registry.lookup(208).is_none());
}

#[test]
fn active_stack_map_scopes_restore_the_previous_registry() {
    let outer = StackMapRegistry::new();
    let inner = StackMapRegistry::new();
    let outer_scope = unsafe { ActiveStackMapScope::enter(&outer) };
    assert!(with_active_stack_map_registry(|registry| {
        registry.is_some_and(|registry| std::ptr::eq(registry, &outer))
    }));

    let inner_scope = unsafe { ActiveStackMapScope::enter(&inner) };
    assert!(with_active_stack_map_registry(|registry| {
        registry.is_some_and(|registry| std::ptr::eq(registry, &inner))
    }));

    drop(outer_scope);
    assert!(with_active_stack_map_registry(|registry| {
        registry.is_some_and(|registry| std::ptr::eq(registry, &inner))
    }));

    drop(inner_scope);
    assert!(with_active_stack_map_registry(|registry| registry.is_none()));
}

#[test]
fn active_stack_map_collection_consumes_the_thread_registry() {
    let mut heap = Heap::new();
    let object = heap.alloc(1, crate::RuntimeKind::TypedInstance, 0);
    let mut frame = [0u64; 2];
    frame[1] = object.addr() as u64;
    let mut registry = StackMapRegistry::new();
    registry.replace([NativeStackMap {
        pc: 100,
        span: 4,
        reference_slots: vec![8],
    }]);
    let _scope = unsafe { ActiveStackMapScope::enter(&registry) };

    let freed = unsafe {
        heap.collect_with_active_native_frame(&[], 101, frame.as_ptr() as *const u8, &|_| {
            std::rc::Rc::from(Vec::new())
        })
    };
    assert_eq!(freed, 0);
    assert_eq!(heap.live_count(), 1);
}

#[test]
fn active_stack_map_collection_includes_root_arrays() {
    let mut heap = Heap::new();
    let object = heap.alloc(1, crate::RuntimeKind::TypedInstance, 0);
    let _native_roots = RootArray::from_objects([object]);
    let frame = [0u8; 8];
    let mut registry = StackMapRegistry::new();
    registry.replace([NativeStackMap {
        pc: 105,
        span: 1,
        reference_slots: Vec::new(),
    }]);
    let _scope = unsafe { ActiveStackMapScope::enter(&registry) };

    let reclaimed = unsafe {
        heap.collect_with_active_native_frame(&[], 105, frame.as_ptr(), &|_| {
            std::rc::Rc::from(Vec::new())
        })
    };

    assert_eq!(reclaimed, 0);
    assert_eq!(heap.live_count(), 1);
}

#[test]
fn active_stack_map_collection_falls_back_to_explicit_roots() {
    let mut heap = Heap::new();
    let object = heap.alloc(1, crate::RuntimeKind::TypedInstance, 0);
    let freed = unsafe {
        heap.collect_with_active_native_frame(&[object], 100, std::ptr::null(), &|_| {
            std::rc::Rc::from(Vec::new())
        })
    };
    assert_eq!(freed, 0);
    assert_eq!(heap.live_count(), 1);
}

#[test]
fn stack_map_reads_reference_slots_from_a_stopped_frame() {
    let mut heap = Heap::new();
    let object = heap.alloc(1, crate::RuntimeKind::TypedInstance, 0);
    let mut frame = [0u64; 2];
    frame[1] = object.addr() as u64;
    let mut registry = StackMapRegistry::new();
    registry.replace([NativeStackMap {
        pc: 100,
        span: 4,
        reference_slots: vec![8],
    }]);

    let roots = unsafe { registry.roots_at(101, frame.as_ptr() as *const u8) };
    assert_eq!(roots, vec![object]);
}

#[test]
fn native_frame_stack_map_roots_participate_in_collection() {
    let mut heap = Heap::new();
    let object = heap.alloc(1, crate::RuntimeKind::TypedInstance, 0);
    let mut frame = [0u64; 2];
    frame[1] = object.addr() as u64;
    let mut registry = StackMapRegistry::new();
    registry.replace([NativeStackMap {
        pc: 100,
        span: 4,
        reference_slots: vec![8],
    }]);

    let freed = unsafe {
        heap.collect_with_native_frame(&[], &registry, 101, frame.as_ptr() as *const u8, &|_| {
            std::rc::Rc::from(Vec::new())
        })
    };
    assert_eq!(freed, 0);
    assert_eq!(heap.live_count(), 1);
}

#[test]
fn generator_state_keeps_argument_object_alive() {
    let mut heap = Heap::new();
    let generator = heap.alloc_generator(17, Vec::new());
    let child = heap.alloc(2, crate::RuntimeKind::TypedInstance, 0);
    heap.generator_state_mut(generator)
        .expect("generator state")
        .args
        .push(zun_core::Any::object(child.addr() as usize));
    let freed = unsafe { heap.collect(&[generator], &|_| std::rc::Rc::from(Vec::new())) };
    assert_eq!(freed, 0);
    assert_eq!(heap.live_count(), 2);
}

#[test]
fn bigint_payload_is_traced_by_its_managed_owner_and_relocated() {
    let mut heap = Heap::new();
    let _dead = heap.alloc(1, crate::RuntimeKind::TypedInstance, 0);
    let bigint =
        heap.alloc_bigint(zun_core::BigInt::parse_decimal("18446744073709551616").unwrap());
    let mut roots = vec![bigint];
    let result =
        unsafe { heap.collect_and_compact(&mut roots, &|_| std::rc::Rc::from(Vec::new())) };
    assert_eq!(result.reclaimed_objects, 1);
    assert_eq!(
        heap.bigint_value(roots[0]).unwrap().to_string(),
        "18446744073709551616"
    );
    assert_eq!(roots[0].runtime_kind(), Some(zun_core::RuntimeKind::BigInt));
}

#[test]
fn realm_global_object_is_a_heap_singleton_and_relocates() {
    let mut heap = Heap::new();
    let global = heap.global_object();
    assert_eq!(heap.global_object(), global);
    let mut roots = vec![global];
    unsafe {
        heap.collect_young_evacuating(&mut roots, &|_| std::rc::Rc::from(Vec::new()), &mut |_| {})
    };
    assert_eq!(heap.global_object(), roots[0]);
    assert_ne!(roots[0], global);
}

#[test]
fn an_evacuating_collection_releases_nursery_storage() {
    let mut heap = Heap::new();
    let ref_slots = |_: u32| std::rc::Rc::from(Vec::new());
    // One object stays reachable across every collection; everything else in
    // each epoch is garbage by the time the collection runs.
    let mut roots = vec![heap.alloc(1, crate::RuntimeKind::TypedInstance, 0)];
    for _ in 0..200 {
        for _ in 0..256 {
            let _ = heap.alloc_dynamic();
        }
        unsafe { heap.collect_young_evacuating(&mut roots, &ref_slots, &mut |_| {}) };
    }
    assert_eq!(heap.live_count(), 1);
    // The nursery is handed back after each collection instead of being
    // abandoned, and dead record indices are reused at fresh addresses, so
    // neither grows with the number of objects ever allocated (51_200 here).
    assert!(
        heap.nursery_chunk_count() <= 1,
        "nursery chunks: {}",
        heap.nursery_chunk_count()
    );
    assert!(
        heap.record_count() <= 1024,
        "records: {}",
        heap.record_count()
    );
    assert!(
        heap.chunk_bytes() <= 4 * 1024 * 1024,
        "chunk bytes: {}",
        heap.chunk_bytes()
    );
}

/// Allocate garbage, run an evacuating collection that keeps one root, and
/// return the heap with the nursery released.
fn heap_after_evacuating_collection(poison: bool) -> Heap {
    let mut heap = Heap::new();
    heap.set_poison_released_memory(poison);
    let ref_slots = |_: u32| std::rc::Rc::from(Vec::new());
    let mut roots = vec![heap.alloc(1, crate::RuntimeKind::TypedInstance, 2)];
    for _ in 0..16 {
        let garbage = heap.alloc(2, crate::RuntimeKind::TypedInstance, 3);
        garbage.set_field(0, 0x1234);
    }
    unsafe { heap.collect_young_evacuating(&mut roots, &ref_slots, &mut |_| {}) };
    heap
}

#[test]
fn released_nursery_is_not_poisoned_when_poisoning_is_off() {
    // Explicit off, so a ZUN_GC_STRESS in the test environment cannot flip it.
    let mut heap = heap_after_evacuating_collection(false);
    let fresh = heap.alloc(3, crate::RuntimeKind::TypedInstance, 3);
    assert_eq!(fresh.field(0), 0);
    assert_eq!(fresh.field(1), 0);
    assert_eq!(fresh.field(2), 0);
}

#[test]
fn fresh_objects_read_zero_after_the_nursery_was_poisoned() {
    // The bump path relies on zeroed storage; poisoning must not leak into
    // new objects' fields.
    let mut heap = heap_after_evacuating_collection(true);
    for _ in 0..8 {
        let fresh = heap.alloc(3, crate::RuntimeKind::TypedInstance, 3);
        assert_eq!(fresh.field(0), 0);
        assert_eq!(fresh.field(1), 0);
        assert_eq!(fresh.field(2), 0);
    }
}

#[test]
fn released_nursery_holds_the_poison_pattern() {
    let heap = heap_after_evacuating_collection(true);
    let ranges = heap.nursery_ranges();
    assert_eq!(ranges.len(), 1, "one chunk is retained");
    let (start, end) = ranges[0];
    let slots = (end - start) / std::mem::size_of::<u64>();
    // SAFETY: the range is the retained nursery chunk, owned by `heap`, which
    // is alive and not mutated while this slice exists.
    let chunk = unsafe { std::slice::from_raw_parts(start as *const u64, slots) };
    assert!(chunk.iter().all(|&slot| slot == 0xDEAD_BEEF_DEAD_BEEF));
}

#[test]
fn an_object_promoted_in_place_is_evacuated_out_of_the_nursery() {
    let mut heap = Heap::new();
    let ref_slots = |type_rid: u32| {
        if type_rid == 1 {
            std::rc::Rc::from(vec![0usize])
        } else {
            std::rc::Rc::from(Vec::new())
        }
    };
    let holder = heap.alloc(1, crate::RuntimeKind::TypedInstance, 1);
    let target = heap.alloc(2, crate::RuntimeKind::TypedInstance, 0);
    holder.set_field(0, target.addr() as u64);

    // A full collection does not move anything: both objects become old while
    // their storage is still nursery storage. Releasing the nursery without
    // moving them would be a use-after-free, which is why the previous
    // behaviour was to abandon the chunk instead.
    let mut roots = vec![holder];
    unsafe { heap.collect(&roots, &ref_slots) };
    assert_eq!(heap.generation_counts(), (0, 2));
    let before = holder.addr();

    unsafe { heap.collect_young_evacuating(&mut roots, &ref_slots, &mut |_| {}) };
    let holder = roots[0];
    assert_ne!(holder.addr(), before, "the holder should have moved");
    assert_eq!(heap.live_count(), 2);
    let moved_target = unsafe { Obj::from_addr(holder.field(0) as *mut u64) };
    assert_eq!(moved_target.type_rid(), 2, "the reference was rewritten");
    assert!(heap.addr_index.contains(moved_target.addr() as usize));
    assert!(heap.nursery_chunk_count() <= 1);
}

#[test]
fn compaction_releases_dead_records_for_reuse() {
    let mut heap = Heap::new();
    let ref_slots = |_: u32| std::rc::Rc::from(Vec::new());
    for _ in 0..64 {
        let _ = heap.alloc(1, crate::RuntimeKind::TypedInstance, 0);
    }
    let mut roots: Vec<Obj> = Vec::new();
    unsafe { heap.collect_and_compact(&mut roots, &ref_slots) };
    assert_eq!(heap.live_count(), 0);

    let records = heap.record_count();
    for _ in 0..64 {
        let _ = heap.alloc(1, crate::RuntimeKind::TypedInstance, 0);
    }
    assert_eq!(
        heap.record_count(),
        records,
        "a compaction nulls dead records' addresses, so their indices are \
         reusable at freshly allocated ones"
    );
    assert_eq!(heap.live_count(), 64);
}

#[test]
fn a_function_property_keeps_and_rewrites_its_closure_environment() {
    let mut heap = Heap::new();
    let ref_slots = |_: u32| std::rc::Rc::from(Vec::new());
    // The shape a closure stored in a container has: a cell holding the
    // captured value, an environment whose capture slot points at the cell,
    // and a function-valued property whose handle points at the environment.
    // Nothing else references the environment or the cell.
    let cell = heap.alloc_dynamic();
    heap.dynamic_set(cell, "$value", zun_core::Any::int(7));
    let environment = heap.alloc_dynamic();
    let cell_any = zun_core::Any::object(cell.addr() as usize);
    heap.dynamic_set(environment, "c0", cell_any);
    let holder = heap.alloc_dynamic();
    heap.dynamic_set_function(
        holder,
        "f",
        zun_core::FunctionHandle::new(1, Some(environment.addr() as usize)),
    );

    let mut roots = vec![holder];
    unsafe { heap.collect_young_evacuating(&mut roots, &ref_slots, &mut |_| {}) };
    let holder = roots[0];

    let handle = heap
        .dynamic_get_function(holder, "f")
        .expect("the function property survived");
    let moved = handle
        .environment()
        .expect("the handle kept an environment");
    assert!(
        heap.addr_index.contains(moved),
        "the handle's environment address was rewritten after the move"
    );
    let environment = unsafe { Obj::from_addr(moved as *mut u64) };
    let cell = heap
        .dynamic_get(environment, "c0")
        .and_then(|any| any.as_object())
        .expect("the capture slot survived");
    let cell = unsafe { Obj::from_addr(cell as *mut u64) };
    assert_eq!(
        heap.dynamic_get(cell, "$value")
            .and_then(|any| any.as_int()),
        Some(7),
        "the captured value is still readable through the rewritten chain"
    );
}

#[test]
fn an_evacuated_function_box_keeps_and_rewrites_its_closure_environment() {
    // The callable a function box holds lives in a nameless typed slot, not in
    // a property keyed `__boxedFn`: a program's own object carrying that key
    // was otherwise read back as the function it held. The slot stores a
    // `FunctionHandle`, whose captured environment is a managed address, so it
    // has to be traced *and* rewritten like the function-valued maps beside it
    // -- traced but not rewritten, the box points at reclaimed storage after a
    // moving collection; rewritten but not traced, the environment is swept
    // while the box still names it.
    let mut heap = Heap::new();
    let ref_slots = |_: u32| std::rc::Rc::from(Vec::new());
    let cell = heap.alloc_dynamic();
    heap.dynamic_set(cell, "$value", zun_core::Any::int(7));
    let environment = heap.alloc_dynamic();
    heap.dynamic_set(environment, "c0", zun_core::Any::object(cell.addr() as usize));
    let box_object = heap
        .alloc_function_box(zun_core::FunctionHandle::new(1, Some(environment.addr() as usize)));

    let mut roots = vec![box_object];
    unsafe { heap.collect_young_evacuating(&mut roots, &ref_slots, &mut |_| {}) };
    let box_object = roots[0];

    let moved = heap
        .boxed_function(box_object)
        .expect("the box slot survived the move")
        .environment()
        .expect("the handle kept an environment");
    assert!(
        heap.addr_index.contains(moved),
        "the box's environment address was rewritten after the move"
    );
    let environment = unsafe { Obj::from_addr(moved as *mut u64) };
    let cell = heap
        .dynamic_get(environment, "c0")
        .and_then(|any| any.as_object())
        .expect("the capture slot survived");
    let cell = unsafe { Obj::from_addr(cell as *mut u64) };
    assert_eq!(
        heap.dynamic_get(cell, "$value").and_then(|any| any.as_int()),
        Some(7),
        "the captured value is still readable through the rewritten chain"
    );
}

#[test]
fn a_plain_object_is_never_mistaken_for_a_function_box() {
    // Whatever keys it carries, including the two the old encoding used. A NUL
    // prefix bought nothing: `faux["\0fn"] = f` is ordinary JavaScript.
    let mut heap = Heap::new();
    let handle = zun_core::FunctionHandle::new(1, None);
    let object = heap.alloc_dynamic();
    heap.dynamic_set_function(object, "__boxedFn", handle);
    heap.dynamic_set_function(object, "\0fn", handle);
    assert_eq!(heap.boxed_function(object), None);
    assert_eq!(heap.function_of_cell(object), None);
}

#[test]
fn only_a_canonical_cell_is_indexed_as_a_callable_identity() {
    // The `function_cells` index is rebuilt lazily from the live boxes, so what
    // it accepts decides which object answers as a callable's identity. Under
    // the string-key encoding the rebuild matched anything carrying `"\0fn"`:
    // both a carried box and a program's own object were eligible, and a `Set`
    // entry filed under the canonical cell would then be missed by `has`.
    let mut heap = Heap::new();
    let handle = zun_core::FunctionHandle::new(1, None);
    let cell = heap.function_cell(handle);
    let carried = heap.alloc_function_box(handle);
    let faux = heap.alloc_dynamic();
    heap.dynamic_set_function(faux, "\0fn", handle);
    assert_ne!(cell.addr(), carried.addr());
    // Both boxes are the function they hold ...
    assert_eq!(heap.boxed_function(carried), Some(handle));
    // ... but only the canonical cell is its identity, and a forced rebuild of
    // the index must not change that.
    heap.function_cells = None;
    assert_eq!(heap.function_cell(handle).addr(), cell.addr());
}

#[test]
fn an_evacuated_generator_keeps_its_state_and_frame() {
    let mut heap = Heap::new();
    let ref_slots = |_: u32| std::rc::Rc::from(Vec::new());
    let carried = heap.alloc(9, crate::RuntimeKind::TypedInstance, 0);
    let generator =
        heap.alloc_generator(42, vec![zun_core::Any::object(carried.addr() as usize)]);
    heap.generator_frame_set(
        generator,
        crate::GeneratorFrame {
            method_rid: 42,
            pc: 7,
            locals: vec![zun_core::Any::object(carried.addr() as usize)],
            eval_stack: Vec::new(),
        },
    );

    let mut roots = vec![generator];
    unsafe { heap.collect_young_evacuating(&mut roots, &ref_slots, &mut |_| {}) };
    let generator = roots[0];

    // Both tables are keyed by the generator object's address. Left under the
    // old key, the object stops being a generator: the iterator protocol sees
    // no state, so it cannot find `next`.
    let state = heap
        .generator_state(generator)
        .expect("the state follows the generator to its new address");
    assert_eq!(state.method_rid, 42);
    let carried_now = state.args[0]
        .as_object()
        .expect("the carried argument is still an object");
    assert!(
        heap.addr_index.contains(carried_now),
        "the argument was rewritten to its new address"
    );
    let frame = heap
        .generator_frame(generator)
        .expect("the suspended frame follows it too");
    assert_eq!(frame.pc, 7);
    assert_eq!(frame.locals[0].as_object(), Some(carried_now));
}

#[test]
fn an_epoch_spanning_several_chunks_leaves_the_retained_one_clean() {
    // The zero-fill in `reset_nursery` covers only the extent the epoch handed
    // out, because zeroing a whole 512 KiB chunk per collection would be about
    // 64x the work for a typical budget. That extent is the bump cursor *only*
    // while the epoch fits in one chunk: once it grows past one, the retained
    // chunk was filled to capacity and the cursor refers to a later chunk that
    // is about to be dropped. Reading the cursor in that case would leave most
    // of the retained chunk dirty, and `alloc`'s bump path - which writes only
    // the header - would hand out objects holding dead objects' field values.
    let mut heap = Heap::new();
    heap.set_poison_released_memory(false);
    let ref_slots = |_: u32| std::rc::Rc::from(Vec::new());
    let mut roots = vec![heap.alloc(1, crate::RuntimeKind::TypedInstance, 2)];
    // 4 slots each (2 header + 2 fields) over three chunks' worth of slots.
    let per_object = zun_core::OBJECT_HEADER_SLOTS + 2;
    for index in 0..(3 * CHUNK_SLOTS / per_object) {
        let garbage = heap.alloc(2, crate::RuntimeKind::TypedInstance, 2);
        garbage.set_field(0, 0xDEAD_0000 | index as u64);
        garbage.set_field(1, 0xBEEF_0000 | index as u64);
    }
    assert!(
        heap.nursery_chunk_count() > 1,
        "the epoch has to outgrow one chunk for this test to mean anything"
    );
    unsafe { heap.collect_young_evacuating(&mut roots, &ref_slots, &mut |_| {}) };

    let ranges = heap.nursery_ranges();
    assert_eq!(ranges.len(), 1, "one chunk is retained, the rest released");
    let (start, end) = ranges[0];
    // SAFETY: the range is the retained nursery chunk, owned by this heap and
    // untouched since the collection; nothing has been allocated into it yet.
    let slots = unsafe {
        std::slice::from_raw_parts(start as *const u64, (end - start) / size_of::<u64>())
    };
    assert!(
        slots.iter().all(|&slot| slot == 0),
        "the retained chunk still holds {} dirty slots",
        slots.iter().filter(|&&slot| slot != 0).count()
    );
}

/// Evacuates the young generation with native roots appended the way
/// `zun_interp::roots` does, so a `Rooted` guard is both marked and rewritten.
fn evacuate_with_native_roots(heap: &mut Heap) {
    let ref_slots = |_: u32| std::rc::Rc::from(Vec::new());
    let mut roots = Vec::new();
    append_native_roots(&mut roots);
    unsafe { heap.collect_young_evacuating(&mut roots, &ref_slots, &mut |_| {}) };
}

#[test]
fn a_rooted_object_follows_an_evacuating_collection() {
    let mut heap = Heap::new();
    let object = heap.alloc(5, crate::RuntimeKind::TypedInstance, 1);
    object.set_field(0, 0xBEEF);
    let old = object.addr() as usize;
    crate::root!(held = object);

    evacuate_with_native_roots(&mut heap);

    let now = held.get();
    assert_ne!(now.addr() as usize, old, "the object moved");
    assert!(!heap.addr_index.contains(old), "the old address is gone");
    assert!(heap.addr_index.contains(now.addr() as usize));
    assert_eq!(now.field(0), 0xBEEF, "contents survived the move");
}

#[test]
fn a_rooted_function_follows_its_closure_environment() {
    let mut heap = Heap::new();
    let environment = heap.alloc_dynamic();
    heap.dynamic_set(environment, "c0", zun_core::Any::int(7));
    let old = environment.addr() as usize;
    let function = zun_core::FunctionHandle::new(9, Some(old));
    crate::root!(held = function);

    evacuate_with_native_roots(&mut heap);

    let handle = held.get();
    let moved = handle
        .environment()
        .expect("the closure kept its environment");
    assert_ne!(moved, old);
    assert_eq!(handle.method_rid(), 9);
    assert!(heap.addr_index.contains(moved));
    assert!(!heap.addr_index.contains(old));
    let environment = unsafe { Obj::from_addr(moved as *mut u64) };
    assert_eq!(
        heap.dynamic_get(environment, "c0")
            .and_then(|any| any.as_int()),
        Some(7)
    );
}

#[test]
fn a_rooted_function_without_an_environment_is_left_alone() {
    let mut heap = Heap::new();
    // A young object must exist so the collection really moves something.
    let _other = heap.alloc(1, crate::RuntimeKind::TypedInstance, 0);
    let function = zun_core::FunctionHandle::new(4, None);
    crate::root!(held = function);

    evacuate_with_native_roots(&mut heap);

    assert_eq!(held.get(), function);
    assert_eq!(held.get().environment(), None);
}

#[test]
fn a_rooted_bound_function_stays_bound_after_its_record_moves() {
    let mut heap = Heap::new();
    let record = heap.alloc(2, crate::RuntimeKind::TypedInstance, 0);
    let old = record.addr() as usize;
    let bound = zun_core::FunctionHandle::new_bound(old);
    crate::root!(held = bound);

    evacuate_with_native_roots(&mut heap);

    let handle = held.get();
    assert!(handle.is_bound(), "relocation must keep the bound tag");
    let moved = handle
        .environment()
        .expect("the bound record is referenced");
    assert_ne!(moved, old);
    assert!(heap.addr_index.contains(moved));
}

#[test]
fn a_dropped_rooted_guard_is_no_longer_reported_or_rewritten() {
    let mut heap = Heap::new();
    let object = heap.alloc(5, crate::RuntimeKind::TypedInstance, 0);
    {
        crate::root!(held = object);
        let mut roots = Vec::new();
        append_native_roots(&mut roots);
        assert_eq!(roots, vec![held.get()], "a live guard is reported");
    }
    let mut roots = Vec::new();
    append_native_roots(&mut roots);
    assert!(roots.is_empty(), "a dead guard must not be reported");

    let mut relocation = RelocationMap::new();
    relocation.insert_addresses(object.addr() as usize, 0x7770);
    assert_eq!(
        unsafe { rewrite_native_roots(&relocation) },
        0,
        "a dead guard's slot must not be written through"
    );
}

#[test]
fn a_rooted_optional_handle_follows_its_environment() {
    let mut heap = Heap::new();
    let environment = heap.alloc_dynamic();
    let old = environment.addr() as usize;
    let function = Some(zun_core::FunctionHandle::new(3, Some(old)));
    crate::root!(held = function);

    evacuate_with_native_roots(&mut heap);

    let moved = held
        .get()
        .expect("the guard still holds a handle")
        .environment()
        .expect("the closure kept its environment");
    assert_ne!(moved, old);
    assert!(heap.addr_index.contains(moved));
}

#[test]
fn a_rooted_none_is_reported_as_nothing() {
    let mut heap = Heap::new();
    // A young object must exist so the collection really moves something.
    let _other = heap.alloc(1, crate::RuntimeKind::TypedInstance, 0);
    let absent: Option<zun_core::FunctionHandle> = None;
    crate::root!(held = absent);

    let mut roots = Vec::new();
    append_native_roots(&mut roots);
    assert!(roots.is_empty(), "nothing to root means no root reported");

    evacuate_with_native_roots(&mut heap);
    assert_eq!(held.get(), None);
}

#[test]
fn an_unset_static_slot_answers_none_and_a_stored_undefined_is_distinct() {
    let mut heap = Heap::new();
    assert_eq!(heap.static_get(3, 7), None);
    heap.static_set(3, 7, zun_core::Any::void());
    assert_eq!(heap.static_get(3, 7), Some(zun_core::Any::void()));
    assert!(heap.static_remove(3, 7));
    assert_eq!(heap.static_get(3, 7), None);
    assert!(!heap.static_remove(3, 7));
}

#[test]
fn a_static_slot_is_keyed_by_owner_and_field() {
    let mut heap = Heap::new();
    heap.static_set(1, 9, zun_core::Any::float(1.5));
    // An inherited static written through a subclass leaves the base alone.
    heap.static_set(2, 9, zun_core::Any::float(2.5));
    assert_eq!(heap.static_get(1, 9), Some(zun_core::Any::float(1.5)));
    assert_eq!(heap.static_get(2, 9), Some(zun_core::Any::float(2.5)));
    assert!(heap.static_remove(2, 9));
    assert_eq!(heap.static_get(2, 9), None);
    assert_eq!(heap.static_get(1, 9), Some(zun_core::Any::float(1.5)));
}

#[test]
fn a_static_slot_holding_a_young_object_survives_an_evacuating_collection() {
    let mut heap = Heap::new();
    let ref_slots = |_: u32| std::rc::Rc::from(Vec::new());
    let object = heap.alloc(1, crate::RuntimeKind::TypedInstance, 0);
    heap.static_set(4, 11, zun_core::Any::object(object.addr() as usize));
    // The slot is the only reference: no frame root names the object.
    let mut roots: Vec<Obj> = Vec::new();
    unsafe { heap.collect_young_evacuating(&mut roots, &ref_slots, &mut |_| {}) };
    let moved = heap.static_get(4, 11).and_then(|any| any.as_object());
    assert!(moved.is_some());
    assert_eq!(heap.live_count(), 1);
    // And again, after the first collection promoted or moved it.
    unsafe { heap.collect_young_evacuating(&mut roots, &ref_slots, &mut |_| {}) };
    assert!(heap.static_get(4, 11).and_then(|any| any.as_object()).is_some());
    assert_eq!(heap.live_count(), 1);
}

#[test]
fn a_static_slot_keeps_its_object_through_full_and_young_collections() {
    let mut heap = Heap::new();
    let ref_slots = |_: u32| std::rc::Rc::from(Vec::new());
    let object = heap.alloc(5, crate::RuntimeKind::TypedInstance, 0);
    heap.static_set(1, 3, zun_core::Any::object(object.addr() as usize));
    for _ in 0..64 {
        let _ = heap.alloc(5, crate::RuntimeKind::TypedInstance, 0);
    }
    unsafe { heap.collect(&[], &ref_slots) };
    assert_eq!(heap.live_count(), 1);
    unsafe { heap.collect_young(&[], &ref_slots) };
    assert_eq!(heap.live_count(), 1);
    let held = heap.static_get(1, 3).and_then(|any| any.as_object()).unwrap();
    assert_eq!(held, object.addr() as usize);
    // Removing the slot releases the object.
    assert!(heap.static_remove(1, 3));
    unsafe { heap.collect(&[], &ref_slots) };
    assert_eq!(heap.live_count(), 0);
}

#[test]
fn a_weak_map_entry_keyed_by_a_symbol_survives_collections() {
    let mut heap = Heap::new();
    let ref_slots = |_: u32| std::rc::Rc::from(Vec::new());
    let first = heap.symbol_create(Some("dup"));
    let second = heap.symbol_create(Some("dup"));
    let map = heap.alloc_weak_map();
    let value = heap.alloc(7, crate::RuntimeKind::TypedInstance, 0);
    let first_cell = heap.symbol_cell(first);
    assert!(heap.weak_map_set_object(map, first_cell, value));
    // Neither the cell nor the value is a root: a symbol owns no heap object, so
    // only the symbol's identity keeps the entry reachable.
    for _ in 0..3 {
        unsafe { heap.collect(&[map], &ref_slots) };
        let again = heap.symbol_cell(first);
        assert!(heap.weak_map_has_object(map, again), "entry must survive");
        assert!(heap.weak_map_get_value_object(map, again).is_some());
    }
    // A second symbol with the same description is a different key.
    let second_cell = heap.symbol_cell(second);
    assert_ne!(second_cell.addr(), heap.symbol_cell(first).addr());
    assert!(!heap.weak_map_has_object(map, second_cell));
    unsafe { heap.collect_young(&[map], &ref_slots) };
    let again = heap.symbol_cell(first);
    assert!(heap.weak_map_has_object(map, again));
}

#[test]
fn a_symbol_cell_survives_evacuating_and_compacting_collections_when_it_moves() {
    let mut heap = Heap::new();
    let ref_slots = |_: u32| std::rc::Rc::from(Vec::new());
    let symbol = heap.symbol_create(Some("moved"));
    let map = heap.alloc_weak_map();
    let value = heap.alloc(7, crate::RuntimeKind::TypedInstance, 0);
    let cell = heap.symbol_cell(symbol);
    assert!(heap.weak_map_set_object(map, cell, value));
    let before = cell.addr();
    // The cell is young and held only by the root table: evacuation moves it into
    // tenured storage, and the table, the ephemeron and the lookup must follow.
    let mut roots = vec![map];
    unsafe { heap.collect_young_evacuating(&mut roots, &ref_slots, &mut |_| {}) };
    let map = roots[0];
    let after = heap.symbol_cell(symbol);
    assert_ne!(before, after.addr(), "the evacuation must have moved the cell");
    assert!(heap.weak_map_has_object(map, after), "entry follows the moved cell");
    let mut roots = vec![map];
    unsafe { heap.collect_and_compact(&mut roots, &ref_slots) };
    let map = roots[0];
    let compacted = heap.symbol_cell(symbol);
    assert!(heap.weak_map_has_object(map, compacted), "entry survives compaction");
    assert_eq!(heap.symbol_cell(symbol).addr(), compacted.addr());
    unsafe { heap.collect(&[map], &ref_slots) };
    let last = heap.symbol_cell(symbol);
    assert!(heap.weak_map_has_object(map, last));
}

#[test]
fn plain_own_read_answers_a_data_property_and_declines_everything_else() {
    let mut heap = Heap::new();
    let plain = heap.alloc_dynamic();
    heap.dynamic_set(plain, "s", zun_core::Any::int(1));
    assert_eq!(heap.dynamic_plain_own(plain, "s"), Some(zun_core::Any::int(1)));
    assert_eq!(heap.dynamic_plain_own(plain, "missing"), None);

    // An accessor is not a data property: the getter must run.
    let getter = zun_core::FunctionHandle::new_builtin_method(1);
    heap.dynamic_define_accessor(plain, "g", Some(getter), None, true, true);
    assert_eq!(heap.dynamic_plain_own(plain, "g"), None);

    // A typed-instance expando bag and a Proxy keep their own rules.
    let bag = heap.alloc(7, crate::RuntimeKind::TypedInstance, 0);
    heap.ensure_instance_bag(bag);
    heap.dynamic_set(bag, "s", zun_core::Any::int(1));
    assert_eq!(heap.dynamic_plain_own(bag, "s"), None);
    let target = heap.alloc_dynamic();
    heap.dynamic_set(target, "s", zun_core::Any::int(1));
    let handler = heap.alloc_dynamic();
    let proxy = heap.alloc_proxy(target, handler);
    heap.ensure_dynamic_entry(proxy);
    heap.dynamic_set(proxy, "s", zun_core::Any::int(2));
    assert_eq!(heap.dynamic_plain_own(proxy, "s"), None);
}

#[test]
fn plain_store_overwrites_in_place_and_declines_what_the_general_path_must_judge() {
    let mut heap = Heap::new();
    let object = heap.alloc_dynamic();
    heap.dynamic_set(object, "s", zun_core::Any::int(1));
    assert!(heap.dynamic_plain_store_existing(object, "s", |_| Some(zun_core::Any::int(2))));
    assert_eq!(heap.dynamic_get(object, "s"), Some(zun_core::Any::int(2)));

    // An absent key is an addition, which the general path decides.
    let mut called = false;
    assert!(!heap.dynamic_plain_store_existing(object, "t", |_| {
        called = true;
        Some(zun_core::Any::int(3))
    }));
    assert!(!called, "a declined store never builds its value");
    assert_eq!(heap.dynamic_get(object, "t"), None);

    // A frozen object and a non-writable key refuse the write, loudly, on the
    // general path; the fast path must leave the value alone.
    let frozen = heap.alloc_dynamic();
    heap.dynamic_set(frozen, "s", zun_core::Any::int(1));
    heap.dynamic_freeze(frozen);
    assert!(!heap.dynamic_plain_store_existing(frozen, "s", |_| Some(zun_core::Any::int(9))));
    assert_eq!(heap.dynamic_get(frozen, "s"), Some(zun_core::Any::int(1)));
    let readonly = heap.alloc_dynamic();
    heap.dynamic_define_data(readonly, "s", zun_core::Any::int(1), false, true, true);
    assert!(!heap.dynamic_plain_store_existing(readonly, "s", |_| Some(zun_core::Any::int(9))));
    assert_eq!(heap.dynamic_get(readonly, "s"), Some(zun_core::Any::int(1)));

    // An accessor takes its setter, and an array keeps its integrity level
    // outside the property table.
    let setter = zun_core::FunctionHandle::new_builtin_method(1);
    let accessor = heap.alloc_dynamic();
    heap.dynamic_define_accessor(accessor, "a", None, Some(setter), true, true);
    assert!(!heap.dynamic_plain_store_existing(accessor, "a", |_| Some(zun_core::Any::int(9))));
    let array = heap.alloc_array(1);
    heap.ensure_dynamic_entry(array);
    heap.dynamic_set(array, "tag", zun_core::Any::int(1));
    assert!(!heap.dynamic_plain_store_existing(array, "tag", |_| Some(zun_core::Any::int(9))));
}

#[test]
fn reference_layouts_publish_once_per_key_and_again_after_another_module() {
    let mut heap = Heap::new();
    assert!(!heap.reference_layouts_registered(7));
    heap.register_reference_layouts(7, vec![(1, vec![0]), (2, vec![0, 8])]);
    assert!(heap.reference_layouts_registered(7));
    assert_eq!(&*heap.reference_slots[&2], &[0, 8]);

    // Same key: a no-op, so a later per-call publish costs one comparison.
    heap.register_reference_layouts(7, vec![(2, vec![16])]);
    assert_eq!(&*heap.reference_slots[&2], &[0, 8]);

    // Another module takes over the rids; the first one is no longer in place
    // and must publish again, not be skipped by a stale "already done" flag.
    heap.register_reference_layouts(9, vec![(2, vec![24])]);
    assert!(!heap.reference_layouts_registered(7));
    heap.register_reference_layouts(7, vec![(2, vec![0, 8])]);
    assert_eq!(&*heap.reference_slots[&2], &[0, 8]);
}

/// The dense nursery index must give exactly the answers the hash map gave:
/// every chunk indexes its objects, a dead or promoted-away address is "not a
/// live object", an unaligned address inside a chunk is not one either, and a
/// promoted survivor is found at its new (tenured) address.
#[test]
fn the_nursery_index_answers_across_chunks_and_promotion() {
    let mut heap = Heap::new();
    // 6-slot objects: enough of them to fill several 64K-slot chunks.
    let count = 4 * super::CHUNK_SLOTS / 6;
    let objects: Vec<Obj> = (0..count)
        .map(|_| heap.alloc(1, crate::RuntimeKind::TypedInstance, 4))
        .collect();
    assert!(heap.nursery_chunks.len() >= 3, "the test must span chunks");
    for object in &objects {
        assert_eq!(heap.field_count(*object), Some(4));
    }
    // An address inside a chunk that is not an object start has no record.
    let inside = unsafe { Obj::from_addr((objects[10].addr() as usize + 1) as *mut u64) };
    assert_eq!(heap.field_count(inside), None);

    // Keep one object per chunk-ish stride; the rest die.
    let kept: Vec<Obj> = objects.iter().copied().step_by(9_000).collect();
    let mut roots = kept.clone();
    let ref_slots = |_: u32| std::rc::Rc::from(Vec::new());
    unsafe { heap.collect_young_evacuating(&mut roots, &ref_slots, &mut |_| {}) };

    for (old, new) in kept.iter().zip(&roots) {
        assert_ne!(old.addr(), new.addr(), "survivors moved out of the nursery");
        assert_eq!(heap.field_count(*new), Some(4), "a promoted object keeps its record");
        assert_eq!(heap.field_count(*old), None, "the nursery address is gone");
    }
    for object in objects.iter().filter(|o| !kept.contains(o)).take(500) {
        assert_eq!(heap.field_count(*object), None, "a dead object is not live");
    }
    // The nursery is reusable and indexes afresh.
    let again = heap.alloc(1, crate::RuntimeKind::TypedInstance, 4);
    assert_eq!(heap.field_count(again), Some(4));
}

#[test]
fn a_recycled_any_field_map_carries_nothing_from_its_dead_owner() {
    // The sweep keeps a dead owner's inner `any_fields` map instead of freeing
    // it, because allocating one per object is the whole `any`-field surcharge
    // on `new`. The hazard that buys is a stale entry: if the map were reused
    // without being cleared, the next object at a fresh address would be born
    // holding the dead one's `Any` in the same slot.
    let mut heap = Heap::new();
    let dead = heap.alloc(1, crate::RuntimeKind::TypedInstance, 2);
    heap.store_any_field(dead, 0, zun_core::Any::int(111));
    heap.store_any_field(dead, 1, zun_core::Any::int(222));
    assert!(heap.load_any_field(dead, 0).is_some());

    // Nothing roots it, so the collection sweeps it and its map is recycled.
    let no_refs = |_: u32| std::rc::Rc::<[usize]>::from(Vec::new());
    unsafe { heap.collect(&[], &no_refs) };

    // A new owner takes that storage and must see only what it stores itself.
    let live = heap.alloc(1, crate::RuntimeKind::TypedInstance, 2);
    heap.store_any_field(live, 1, zun_core::Any::int(333));
    assert_eq!(
        heap.load_any_field(live, 0),
        None,
        "slot 0 came back holding the dead owner's value"
    );
    assert_eq!(
        heap.load_any_field(live, 1).and_then(|any| any.as_int()),
        Some(333)
    );
}

/// Every mutation that can move or resize an array's dense prefix must leave
/// the cache in the object agreeing with the storage. A missed `sync_array_cache`
/// is a dangling pointer, not a wrong answer, so this walks the whole mutation
/// surface rather than trusting one of them.
#[test]
fn every_array_mutation_leaves_the_dense_cache_in_step() {
    let mut heap = Heap::new();
    let array = heap.alloc_array(0);
    let check = |heap: &Heap, what: &str| {
        assert!(
            heap.verify_array_caches().is_empty(),
            "dense cache stale after {what}"
        );
    };
    check(&heap, "alloc_array");

    // Growth past the prefix is what reallocates the `Vec`, so push far enough
    // to force several reallocations rather than just one.
    for i in 0..64 {
        heap.array_push(array, zun_core::Any::float(f64::from(i)));
        check(&heap, "array_push");
    }
    heap.array_set(array, 3, zun_core::Any::float(99.0));
    check(&heap, "array_set");
    heap.array_insert(array, 2, zun_core::Any::float(7.0));
    check(&heap, "array_insert");
    heap.array_remove(array, 2);
    check(&heap, "array_remove");
    heap.array_pop(array);
    check(&heap, "array_pop");
    heap.array_resize(array, 500);
    check(&heap, "array_resize grow");
    heap.array_resize(array, 4);
    check(&heap, "array_resize shrink");

    // And the values still read back through the fast path.
    assert_eq!(heap.array_get(array, 0).and_then(|v| v.as_float()), Some(0.0));
    assert_eq!(heap.array_get(array, 3).and_then(|v| v.as_float()), Some(99.0));
    assert_eq!(heap.array_len(array), Some(4));
}

/// The cached pointer must survive a moving collection: it addresses the
/// `Vec`'s buffer, which relocation does not move, while the object carrying
/// the cache does move.
#[test]
fn the_dense_cache_survives_a_moving_collection() {
    let mut heap = Heap::new();
    let array = heap.alloc_array(0);
    for i in 0..32 {
        heap.array_push(array, zun_core::Any::float(f64::from(i)));
    }
    let mut roots = vec![array];
    unsafe {
        heap.collect_and_compact(&mut roots, &|_| std::rc::Rc::from(vec![]));
    }
    let moved = roots[0];
    assert!(
        heap.verify_array_caches().is_empty(),
        "dense cache stale after a collection"
    );
    assert_eq!(heap.array_get(moved, 7).and_then(|v| v.as_float()), Some(7.0));
    assert_eq!(heap.array_len(moved), Some(32));
}

#[test]
fn a_null_receiver_reads_as_no_element_rather_than_crashing() {
    // `array_get` is reachable from a JIT thunk whose receiver is a null array
    // reference. Before the dense-prefix cache the address was only a key that
    // missed in `arrays`; the cache reads the object header, so the null test in
    // `dense_prefix` is what keeps that call a miss instead of a crash.
    let heap = Heap::new();
    let null = unsafe { Obj::from_addr(std::ptr::null_mut()) };
    assert_eq!(heap.array_get(null, 0), None);
    assert_eq!(heap.array_get(null, 7), None);
}
#[test]
#[ignore = "timing probe"]
fn alloc_cost_probe_steady() {
    // Mimics `bench/dotnet` b_alloc: every object dies immediately, and the
    // collector runs often enough that `records`, `nursery_records` and the
    // nursery chunks all reach steady state instead of growing. The
    // non-collecting probe overstates both pushes, because there they pay for
    // `Vec` growth and first-touch page faults the real workload does not.
    let batch = 20_000;
    let batches = 40;
    let mut best = u128::MAX;
    for _ in 0..5 {
        let mut heap = Heap::new();
        let mut roots: Vec<Obj> = Vec::new();
        let mut spent = 0u128;
        for _ in 0..batches {
            let start = std::time::Instant::now();
            for _ in 0..batch {
                std::hint::black_box(heap.alloc(1, zun_core::RuntimeKind::TypedInstance, 2).addr());
            }
            spent += start.elapsed().as_nanos();
            unsafe { heap.collect_and_compact(&mut roots, &|_| std::rc::Rc::from(vec![])) };
        }
        best = best.min(spent);
    }
    println!("ALLOC {:.2} ns/object", best as f64 / (batch * batches) as f64);
}

#[test]
fn an_object_reports_its_own_size_from_its_header() {
    let mut heap = Heap::new();
    for (fields, payload) in [(0, 0), (1, 0), (0, 3), (7, 2), (300, 5)] {
        let object = heap.alloc_with_payload(1, zun_core::RuntimeKind::TypedInstance, fields, payload);
        assert_eq!(object.field_count(), fields, "fields of ({fields}, {payload})");
        assert_eq!(object.payload_slots(), payload, "payload of ({fields}, {payload})");
        assert_eq!(
            object.total_slots(),
            zun_core::OBJECT_HEADER_SLOTS + fields + payload
        );
        assert_eq!(object.type_rid(), 1, "the size must not disturb the type id");
        assert_eq!(heap.field_count(object), Some(fields));
    }
    // A built-in keeps its `BUILTIN_BASE + kind` id, whose high bit sits in the
    // same half-word as the type id and must not leak into the size.
    let array = heap.alloc_array(0);
    assert_eq!(
        array.type_rid(),
        zun_core::RuntimeKind::Array.builtin_id().unwrap()
    );
    assert_eq!(array.field_count(), 0);
    assert_eq!(array.payload_slots(), zun_core::ARRAY_ELEMENTS_PAYLOAD_SLOTS);
}

#[test]
fn the_header_word_round_trips_both_sizes_to_the_limit() {
    let max = zun_core::MAX_HEADER_BODY_SLOTS;
    for (id, fields, payload) in [
        (0u32, 0usize, 0usize),
        (1, max, 0),
        (u32::MAX, 0, max),
        (zun_core::BUILTIN_BASE, max, max),
    ] {
        let header = zun_core::object_header(id, fields, payload);
        assert_eq!(zun_core::header_type_id(header), id);
        assert_eq!(zun_core::header_field_count(header), fields);
        assert_eq!(zun_core::header_payload_slots(header), payload);
    }
}

#[test]
#[ignore = "timing probe"]
fn alloc_entry_point_probe() {
    // Same workload as `alloc_cost_probe_steady`, but through the entry point
    // compiled code actually calls, so the thread-local lookup, the collection
    // cadence check and the second (non-inlined) call are included.
    let batch = 20_000;
    let batches = 40;
    let mut best = u128::MAX;
    for _ in 0..5 {
        let mut heap = Heap::new();
        let mut roots: Vec<Obj> = Vec::new();
        let mut spent = 0u128;
        let scope = unsafe { crate::HeapScope::enter(&mut heap as *mut _) };
        for _ in 0..batches {
            let start = std::time::Instant::now();
            for _ in 0..batch {
                std::hint::black_box(unsafe { crate::zun_rt_alloc(1, 2, 0, 0) });
            }
            spent += start.elapsed().as_nanos();
            unsafe { heap.collect_and_compact(&mut roots, &|_| std::rc::Rc::from(vec![])) };
        }
        drop(scope);
        best = best.min(spent);
    }
    println!("ENTRY {:.2} ns/object", best as f64 / (batch * batches) as f64);
}

#[test]
fn the_generation_counters_track_every_birth_promotion_and_death() {
    // Exercises all five sites that change `alive` or `generation`: allocation,
    // the reuse of a dead record's slot, the sweep, and promotion by both the
    // evacuating and the non-moving collection.
    let mut heap = Heap::new();
    let check = |heap: &Heap, what: &str| {
        assert_eq!(heap.verify_generation_counts(), None, "{what}");
    };
    check(&heap, "an empty heap");

    let mut kept: Vec<Obj> = (0..8)
        .map(|i| heap.alloc(1, zun_core::RuntimeKind::TypedInstance, i))
        .collect();
    for _ in 0..24 {
        heap.alloc(2, zun_core::RuntimeKind::TypedInstance, 1);
    }
    assert_eq!(heap.generation_counts(), (32, 0));
    check(&heap, "after allocating");

    // A non-moving collection: the survivors are promoted in place, the rest
    // swept.
    unsafe { heap.collect(&kept, &|_| std::rc::Rc::from(Vec::new())) };
    assert_eq!(heap.generation_counts(), (0, 8));
    check(&heap, "after a non-moving collection");

    // Fresh young objects over the swept slots, which takes the record-reuse
    // path rather than a fresh record.
    for _ in 0..16 {
        heap.alloc(3, zun_core::RuntimeKind::TypedInstance, 1);
    }
    check(&heap, "after reusing swept records");

    // A moving collection: survivors are promoted as they are copied.
    unsafe { heap.collect_and_compact(&mut kept, &|_| std::rc::Rc::from(vec![])) };
    check(&heap, "after a moving collection");
    let (young, old) = heap.generation_counts();
    assert_eq!(young + old, 8, "only the eight rooted objects survive");

    // And once more, so a promoted record that is promoted again is not
    // double-counted.
    unsafe { heap.collect_and_compact(&mut kept, &|_| std::rc::Rc::from(vec![])) };
    check(&heap, "after promoting an already-old record");
    assert_eq!(heap.generation_counts(), (0, 8));
}

#[test]
fn the_reported_length_word_follows_every_mutator() {
    // `a.length` is read out of the object now, so every path that can change
    // what the array reports must leave the word in step. The backstop
    // compares all three cached words against the storage.
    let mut heap = Heap::new();
    let check = |heap: &Heap, what: &str| {
        assert_eq!(heap.verify_array_caches(), Vec::<usize>::new(), "{what}");
        assert_eq!(heap.arrays_without_storage(), Vec::<usize>::new(), "{what}: labelled but no storage");
    };
    let array = heap.alloc_array(0);
    check(&heap, "fresh");
    assert_eq!(heap.array_reported_len(array), Some(0));

    for i in 0..8 {
        heap.array_push(array, zun_core::Any::int(i));
    }
    check(&heap, "after push");
    assert_eq!(heap.array_reported_len(array), Some(8));

    // Past the dense limit the length grows and the prefix does not, which is
    // the case the third word exists for.
    let sparse_len = (1usize << 22) + 1;
    heap.array_resize(array, sparse_len);
    check(&heap, "after growing past the dense limit");
    assert_eq!(heap.array_reported_len(array), Some(sparse_len));
    assert_eq!(heap.array_len(array), Some(sparse_len));

    heap.array_resize(array, 4);
    check(&heap, "after shrinking");
    assert_eq!(heap.array_reported_len(array), Some(4));

    heap.array_pop(array);
    check(&heap, "after pop");
    assert_eq!(heap.array_reported_len(array), Some(3));

    heap.array_insert(array, 0, zun_core::Any::int(9));
    check(&heap, "after insert");
    assert_eq!(heap.array_reported_len(array), Some(4));

    heap.array_remove(array, 0);
    check(&heap, "after remove");
    assert_eq!(heap.array_reported_len(array), Some(3));
}

#[test]
fn an_arguments_object_reports_its_own_length_from_the_object() {
    // The half of this that was a tier divergence: Tier 0 answers the fixed
    // own property and the JIT thunk used to answer the live length, so
    // `arguments[5] = x` made them disagree. Both read this word now.
    let mut heap = Heap::new();
    let array = heap.alloc_array(0);
    for i in 0..3 {
        heap.array_push(array, zun_core::Any::int(i));
    }
    heap.array_mark_arguments(array);
    assert_eq!(heap.array_reported_len(array), Some(3));
    assert!(heap.verify_array_caches().is_empty());

    // Growing the backing array leaves the reported length alone: that is the
    // whole point of the `arguments` own property.
    heap.array_resize(array, 6);
    heap.array_set(array, 5, zun_core::Any::int(7));
    assert_eq!(heap.array_len(array), Some(6), "the live length grew");
    assert_eq!(heap.array_reported_len(array), Some(3), "the reported one did not");
    assert!(heap.verify_array_caches().is_empty());

    // Assigning `arguments.length` is a writable own property.
    heap.array_set_arguments_length(array, 9);
    assert_eq!(heap.array_reported_len(array), Some(9));
    assert!(heap.verify_array_caches().is_empty());
}

#[test]
fn the_reported_length_survives_a_moving_collection() {
    let mut heap = Heap::new();
    let array = heap.alloc_array(0);
    for i in 0..16 {
        heap.array_push(array, zun_core::Any::int(i));
    }
    heap.array_resize(array, 501);
    let mut roots = vec![array];
    let array = unsafe {
        heap.collect_and_compact(&mut roots, &|_| std::rc::Rc::from(vec![]));
        roots[0]
    };
    assert!(heap.verify_array_caches().is_empty());
    assert_eq!(heap.array_reported_len(array), Some(501));
}

#[test]
fn a_tampered_length_word_is_reported_as_stale() {
    // The backstop must actually catch a word that drifts, or it proves
    // nothing about the mutators above.
    let mut heap = Heap::new();
    let array = heap.alloc_array(4);
    assert!(heap.verify_array_caches().is_empty());
    unsafe { *array.addr().add(zun_core::ARRAY_LENGTH_SLOT) = 99 };
    assert_eq!(heap.verify_array_caches(), vec![array.addr() as usize]);
}

#[test]
fn a_null_or_foreign_receiver_reports_no_length() {
    let mut heap = Heap::new();
    let null = unsafe { Obj::from_addr(std::ptr::null_mut()) };
    assert_eq!(heap.array_reported_len(null), None);
    let plain = heap.alloc(1, zun_core::RuntimeKind::TypedInstance, 2);
    assert_eq!(heap.array_reported_len(plain), None);
}

#[test]
fn every_young_side_table_owner_announces_itself() {
    // The completeness check behind `young_side_owners`. While records are
    // still the oracle this proves nothing is lost; once a young collection
    // stops visiting dead objects one at a time, a gap here is a side-table
    // row inherited by whatever is allocated at the same address next.
    let mut heap = Heap::new();
    let check = |heap: &Heap, what: &str| {
        assert_eq!(
            heap.verify_young_side_owners(),
            Vec::<usize>::new(),
            "{what}: a young owner did not announce itself"
        );
    };
    check(&heap, "empty");

    // A kind whose whole state is out of line.
    let array = heap.alloc_array(3);
    check(&heap, "an array");

    // A typed instance owns nothing at first, and must announce itself only
    // when it gains an `any` field.
    let instance = heap.alloc(1, zun_core::RuntimeKind::TypedInstance, 2);
    check(&heap, "a bare typed instance");
    heap.store_any_field(instance, 0, zun_core::Any::int(7));
    check(&heap, "after gaining an any field");

    // Or an expando bag.
    let other = heap.alloc(1, zun_core::RuntimeKind::TypedInstance, 1);
    heap.ensure_instance_bag(other);
    check(&heap, "after gaining an expando bag");

    // An array that gains named properties keeps one announcement, not two.
    heap.ensure_dynamic_entry(array);
    check(&heap, "an array with named properties");

    // A second `any` field on the same owner must not announce again, and the
    // first announcement must still cover it.
    heap.store_any_field(instance, 1, zun_core::Any::int(8));
    check(&heap, "a second any field");

    // And across a collection, where the survivors are promoted out of the
    // nursery and the list is cleared with it.
    let mut roots = vec![array, instance, other];
    unsafe { heap.collect_and_compact(&mut roots, &|_| std::rc::Rc::from(vec![])) };
    check(&heap, "after a collection");
    assert!(
        heap.verify_array_caches().is_empty(),
        "and the array's cached words survived"
    );
}

#[test]
fn a_missing_announcement_is_reported() {
    // The check must catch a gap, or it proves nothing about the sites above.
    let mut heap = Heap::new();
    let array = heap.alloc_array(2);
    assert!(heap.verify_young_side_owners().is_empty());
    let dropped = heap.take_young_side_owners();
    assert!(dropped.contains(&(array.addr() as usize)));
    assert_eq!(
        heap.verify_young_side_owners(),
        vec![array.addr() as usize],
        "with the list emptied, the array is an unannounced owner"
    );
}

#[test]
fn an_evacuating_sweep_drops_the_side_rows_of_the_dead() {
    // The fast dead path does not visit a dead young object, so its side-table
    // rows must come off from `young_side_owners`. A row left behind would be
    // inherited by whatever is allocated at that address next -- the array
    // storage of a dead array becoming a new object's.
    let mut heap = Heap::new();
    let keep = heap.alloc_array(2);
    let mut dead_addrs = Vec::new();
    for _ in 0..64 {
        let doomed = heap.alloc_array(3);
        dead_addrs.push(doomed.addr() as usize);
        let instance = heap.alloc(1, zun_core::RuntimeKind::TypedInstance, 1);
        heap.store_any_field(instance, 0, zun_core::Any::int(5));
        dead_addrs.push(instance.addr() as usize);
    }
    // The *evacuating young* collection, which is the one production runs and
    // the only one that takes the fast dead path. `collect_and_compact` is a
    // whole-heap compaction and sweeps every record the long way, so a test
    // written against it proves nothing about this.
    let mut roots = vec![keep];
    unsafe {
        heap.collect_young_evacuating(&mut roots, &|_| std::rc::Rc::from(vec![]), &mut |_| {})
    };
    let keep = roots[0];

    for address in &dead_addrs {
        assert!(
            !heap.has_any_side_table_row(*address),
            "a dead young object left a side-table row at {address:#x}"
        );
    }
    // The survivor kept its own.
    assert_eq!(heap.array_len(keep), Some(2));
    assert!(heap.verify_array_caches().is_empty());
    assert_eq!(heap.verify_generation_counts(), None);
    assert!(heap.verify_young_side_owners().is_empty());
}

#[test]
fn allocating_over_a_dead_object_does_not_inherit_its_any_fields() {
    // The failure mode driven end to end. Not with arrays: `alloc_array`
    // inserts its own `arrays` row, so a leaked one is overwritten and the bug
    // would be invisible. An `any` field is the real shape -- a fresh typed
    // instance writes no `any_fields` row, so it would read the dead object's.
    // No roots and one shape throughout, so the second batch lands on exactly
    // the addresses the first had. With an anchor of a different size in
    // front, the two runs of allocations interleave and never coincide — the
    // first version of this test passed for that reason and proved nothing.
    let mut heap = Heap::new();
    let mut dead = Vec::new();
    for _ in 0..32 {
        let doomed = heap.alloc(1, zun_core::RuntimeKind::TypedInstance, 2);
        heap.store_any_field(doomed, 0, zun_core::Any::int(777));
        dead.push(doomed.addr() as usize);
    }
    unsafe {
        heap.collect_young_evacuating(&mut [], &|_| std::rc::Rc::from(vec![]), &mut |_| {})
    };
    // The nursery is handed back, so these land on the same storage.
    let mut reused = 0;
    for _ in 0..32 {
        let fresh = heap.alloc(1, zun_core::RuntimeKind::TypedInstance, 2);
        if dead.contains(&(fresh.addr() as usize)) {
            reused += 1;
        }
        assert_eq!(
            heap.load_any_field(fresh, 0),
            None,
            "a fresh object inherited a dead one's `any` field"
        );
    }
    assert!(reused > 0, "no address was reused, so this proved nothing");
}
