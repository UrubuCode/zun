//! Write-barrier coverage.
//!
//! A young collection never traces an old object, so a reference stored into a
//! tenured object is kept alive only if the store passed the write barrier. Each
//! case below tenures an owner, stores a young object into it through one public
//! store path, and requires that
//!
//! * the verifier ([`Heap::unremembered_old_to_young_edges`]) finds no
//!   unremembered old-to-young edge, and
//! * the young object survives (and is found again, relocated) after a young
//!   evacuating collection that sees the owner only as an old object.
//!
//! A new store path that forgets its barrier fails here by adding a case; the
//! verifier also runs before every young collection of every other test and of
//! the interpreter and VM suites when `ZUN_GC_VERIFY=1`.

use super::*;
use zun_core::Any;

type Layout = std::rc::Rc<[usize]>;

/// Type RID 7 has one reference field (slot 0); every other type has none.
fn layout(rid: u32) -> Layout {
    if rid == 7 {
        std::rc::Rc::from(vec![0usize])
    } else {
        std::rc::Rc::from(Vec::new())
    }
}

/// The type RID of the young object every case stores.
const CHILD: u32 = 8;

struct Case {
    name: &'static str,
    /// Allocate the (still young) owner.
    make: fn(&mut Heap) -> Obj,
    /// Store `child` into the (by now old) owner through one store path.
    store: fn(&mut Heap, Obj, Obj),
    /// Read the stored reference back out of the owner.
    read: fn(&Heap, Obj) -> Option<usize>,
}

fn object_any(child: Obj) -> Any {
    Any::object(child.addr() as usize)
}

fn cases() -> Vec<Case> {
    vec![
        Case {
            name: "field slot (store_field)",
            make: |heap| heap.alloc(7, crate::RuntimeKind::TypedInstance, 1),
            store: |heap, owner, child| heap.store_field(owner, 0, child.addr() as u64, true),
            read: |_, owner| Some(owner.field(0) as usize),
        },
        Case {
            // The compiled reference store: `zun_jit_store_ref` asks the
            // address test first and only falls back to `store_field`.
            name: "field slot (barrier_need, as the compiled store does)",
            make: |heap| heap.alloc(7, crate::RuntimeKind::TypedInstance, 1),
            store: |heap, owner, child| {
                // `barrier_need` never reads the switch itself; read it here so
                // this case exercises the address answer, not only `Unknown`.
                let _ = crate::fast_barrier_enabled();
                match heap.barrier_need(owner, child.addr() as u64) {
                    BarrierNeed::Nothing => owner.set_field(0, child.addr() as u64),
                    BarrierNeed::RememberOwner => {
                        owner.set_field(0, child.addr() as u64);
                        heap.remember_old_owner(owner);
                    }
                    BarrierNeed::Unknown => {
                        heap.store_field(owner, 0, child.addr() as u64, true)
                    }
                }
            },
            read: |_, owner| Some(owner.field(0) as usize),
        },
        Case {
            name: "any-typed field (store_any_field)",
            make: |heap| heap.alloc(1, crate::RuntimeKind::TypedInstance, 1),
            store: |heap, owner, child| heap.store_any_field(owner, 0, object_any(child)),
            read: |heap, owner| heap.load_any_field(owner, 0).and_then(|any| any.as_object()),
        },
        Case {
            name: "array element (array_set)",
            make: |heap| heap.alloc_array(1),
            store: |heap, owner, child| {
                heap.array_set(owner, 0, object_any(child));
            },
            read: |heap, owner| heap.array_get(owner, 0).and_then(|any| any.as_object()),
        },
        Case {
            name: "array element (array_push)",
            make: |heap| heap.alloc_array(0),
            store: |heap, owner, child| {
                heap.array_push(owner, object_any(child));
            },
            read: |heap, owner| heap.array_get(owner, 0).and_then(|any| any.as_object()),
        },
        Case {
            name: "array element (array_insert)",
            make: |heap| heap.alloc_array(0),
            store: |heap, owner, child| {
                heap.array_insert(owner, 0, object_any(child));
            },
            read: |heap, owner| heap.array_get(owner, 0).and_then(|any| any.as_object()),
        },
        Case {
            name: "map value (map_insert)",
            make: |heap| heap.alloc_map(),
            store: |heap, owner, child| {
                heap.map_insert(owner, Any::int(1), object_any(child));
            },
            read: |heap, owner| heap.map_get(owner, Any::int(1)).and_then(|any| any.as_object()),
        },
        Case {
            name: "map key (map_insert)",
            make: |heap| heap.alloc_map(),
            store: |heap, owner, child| {
                heap.map_insert(owner, object_any(child), Any::int(1));
            },
            read: |heap, owner| {
                heap.map_entries(owner)
                    .and_then(|entries| entries.first().and_then(|(key, _)| key.as_object()))
            },
        },
        Case {
            name: "set element (set_add)",
            make: |heap| heap.alloc_set(),
            store: |heap, owner, child| {
                heap.set_add(owner, object_any(child));
            },
            read: |heap, owner| {
                heap.set_values(owner)
                    .and_then(|values| values.first().and_then(|value| value.as_object()))
            },
        },
        Case {
            name: "dynamic property (dynamic_set)",
            make: |heap| heap.alloc_dynamic(),
            store: |heap, owner, child| {
                heap.dynamic_set(owner, "p", object_any(child));
            },
            read: |heap, owner| heap.dynamic_get(owner, "p").and_then(|any| any.as_object()),
        },
        Case {
            name: "dynamic property (dynamic_define)",
            make: |heap| heap.alloc_dynamic(),
            store: |heap, owner, child| {
                heap.dynamic_define(owner, "p", object_any(child), true);
            },
            read: |heap, owner| heap.dynamic_get(owner, "p").and_then(|any| any.as_object()),
        },
        Case {
            name: "dynamic property (dynamic_define_data)",
            make: |heap| heap.alloc_dynamic(),
            store: |heap, owner, child| {
                heap.dynamic_define_data(owner, "p", object_any(child), true, true, true);
            },
            read: |heap, owner| heap.dynamic_get(owner, "p").and_then(|any| any.as_object()),
        },
        Case {
            name: "dynamic symbol property (dynamic_set_symbol)",
            make: |heap| heap.alloc_dynamic(),
            store: |heap, owner, child| {
                let symbol = heap.symbol_for("k");
                heap.dynamic_set_symbol(owner, symbol, object_any(child));
            },
            read: |heap, owner| {
                let symbol = *heap.dynamic_symbol_keys(owner).first()?;
                heap.dynamic_get_symbol(owner, symbol)
                    .and_then(|any| any.as_object())
            },
        },
        Case {
            name: "dynamic function property (dynamic_set_function)",
            make: |heap| heap.alloc_dynamic(),
            store: |heap, owner, child| {
                let function = zun_core::FunctionHandle::new(5, Some(child.addr() as usize));
                heap.dynamic_set_function(owner, "f", function);
            },
            read: |heap, owner| {
                heap.dynamic_get_function(owner, "f")
                    .and_then(|function| function.environment())
            },
        },
        Case {
            name: "dynamic accessor (dynamic_define_accessor)",
            make: |heap| heap.alloc_dynamic(),
            store: |heap, owner, child| {
                let getter = zun_core::FunctionHandle::new(5, Some(child.addr() as usize));
                heap.dynamic_define_accessor(owner, "a", Some(getter), None, true, true);
            },
            read: |heap, owner| {
                heap.dynamic_accessor_getter(owner, "a")
                    .and_then(|function| function.environment())
            },
        },
        Case {
            name: "prototype (dynamic_set_prototype)",
            make: |heap| heap.alloc_dynamic(),
            store: |heap, owner, child| {
                heap.dynamic_set_prototype(owner, Some(object_any(child)));
            },
            read: |heap, owner| {
                heap.dynamic_prototype(owner).and_then(|any| any.as_object())
            },
        },
        Case {
            name: "promise result (promise_resolve)",
            make: |heap| heap.alloc_promise(),
            store: |heap, owner, child| {
                heap.promise_resolve(owner, object_any(child));
            },
            read: |heap, owner| heap.promise_result(owner).and_then(|any| any.as_object()),
        },
        Case {
            name: "promise reason (promise_reject_value)",
            make: |heap| heap.alloc_promise(),
            store: |heap, owner, child| {
                heap.promise_reject_value(owner, object_any(child), "boom");
            },
            read: |heap, owner| heap.promise_reason(owner).and_then(|any| any.as_object()),
        },
        Case {
            name: "generator state (generator_state_mut)",
            make: |heap| heap.alloc_generator(3, Vec::new()),
            store: |heap, owner, child| {
                heap.generator_state_mut(owner).unwrap().current = object_any(child);
            },
            read: |heap, owner| {
                heap.generator_state(owner)
                    .and_then(|state| state.current.as_object())
            },
        },
        Case {
            name: "generator state (generator_state_set)",
            make: |heap| heap.alloc_generator(3, Vec::new()),
            store: |heap, owner, child| {
                let mut state = heap.generator_state(owner).unwrap().clone();
                state.args = vec![object_any(child)];
                heap.generator_state_set(owner, state);
            },
            read: |heap, owner| {
                heap.generator_state(owner)
                    .and_then(|state| state.args.first().and_then(|any| any.as_object()))
            },
        },
        Case {
            name: "generator frame (generator_frame_set)",
            make: |heap| heap.alloc_generator(3, Vec::new()),
            store: |heap, owner, child| {
                heap.generator_frame_set(
                    owner,
                    GeneratorFrame {
                        method_rid: 3,
                        pc: 0,
                        locals: vec![object_any(child)],
                        eval_stack: Vec::new(),
                    },
                );
            },
            read: |heap, owner| {
                heap.generator_frame(owner)
                    .and_then(|frame| frame.locals.first().and_then(|any| any.as_object()))
            },
        },
        Case {
            name: "generator frame (generator_frame_mut)",
            make: |heap| {
                let generator = heap.alloc_generator(3, Vec::new());
                heap.generator_frame_set(
                    generator,
                    GeneratorFrame {
                        method_rid: 3,
                        pc: 0,
                        locals: vec![Any::int(0)],
                        eval_stack: Vec::new(),
                    },
                );
                generator
            },
            store: |heap, owner, child| {
                heap.generator_frame_mut(owner).unwrap().locals[0] = object_any(child);
            },
            read: |heap, owner| {
                heap.generator_frame(owner)
                    .and_then(|frame| frame.locals.first().and_then(|any| any.as_object()))
            },
        },
        Case {
            name: "proxy target (proxy_revoke)",
            make: |heap| {
                let target = heap.alloc(1, crate::RuntimeKind::TypedInstance, 0);
                let handler = heap.alloc(2, crate::RuntimeKind::TypedInstance, 0);
                heap.alloc_proxy(target, handler)
            },
            // `proxy_revoke` allocates its own young target; the case checks that
            // one, so the pre-allocated `child` is simply unused here.
            store: |heap, owner, _child| {
                heap.proxy_revoke(owner);
            },
            read: |heap, owner| heap.proxy_target(owner).map(|target| target.addr() as usize),
        },
    ]
}

fn tenure(heap: &mut Heap, owner: Obj) -> Obj {
    let mut roots = [owner];
    unsafe { heap.collect_young_evacuating(&mut roots, &layout, &mut |_| {}) };
    let owner = roots[0];
    let index = heap.addr_index.get(owner.addr() as usize).unwrap();
    assert_eq!(heap.records[index].generation, records::Generation::Old);
    owner
}

#[test]
fn every_store_path_remembers_an_old_owner_and_keeps_the_young_object_alive() {
    for case in cases() {
        let mut heap = Heap::new();
        heap.set_verify_barriers(true);
        heap.set_poison_released_memory(true);
        let owner = (case.make)(&mut heap);
        let owner = tenure(&mut heap, owner);
        let child = heap.alloc(CHILD, crate::RuntimeKind::TypedInstance, 0);
        (case.store)(&mut heap, owner, child);

        let violations = heap.unremembered_old_to_young_edges(&layout);
        assert!(violations.is_empty(), "{}: {violations:?}", case.name);
        assert!(
            heap.remembered_set.contains(&(owner.addr() as usize)),
            "{}: the owner was not remembered",
            case.name
        );

        // The owner is old and the only reference to the child: a young
        // collection must keep the child through the remembered set alone.
        let mut roots = [owner];
        unsafe { heap.collect_young_evacuating(&mut roots, &layout, &mut |_| {}) };
        let stored = (case.read)(&heap, roots[0])
            .unwrap_or_else(|| panic!("{}: the stored reference is gone", case.name));
        let survivor = unsafe { Obj::from_addr(stored as *mut u64) };
        assert!(
            heap.addr_index.contains(stored),
            "{}: the stored reference dangles",
            case.name
        );
        // A revoked proxy stands over a fresh empty plain object.
        if case.name.starts_with("proxy") {
            assert_eq!(survivor.runtime_kind(), Some(crate::RuntimeKind::PlainObject));
        } else {
            assert_eq!(survivor.type_rid(), CHILD);
        }
    }
}

#[test]
fn every_store_path_also_survives_a_non_moving_young_collection() {
    for case in cases() {
        let mut heap = Heap::new();
        heap.set_verify_barriers(true);
        let owner = (case.make)(&mut heap);
        let owner = tenure(&mut heap, owner);
        let child = heap.alloc(CHILD, crate::RuntimeKind::TypedInstance, 0);
        (case.store)(&mut heap, owner, child);
        unsafe { heap.collect_young(&[owner], &layout) };
        let stored = (case.read)(&heap, owner)
            .unwrap_or_else(|| panic!("{}: the stored reference is gone", case.name));
        assert!(heap.addr_index.contains(stored), "{}: dangling", case.name);
    }
}

#[test]
fn the_verifier_reports_a_store_that_skipped_the_barrier() {
    let mut heap = Heap::new();
    let owner = heap.alloc(7, crate::RuntimeKind::TypedInstance, 1);
    let owner = tenure(&mut heap, owner);
    let child = heap.alloc(CHILD, crate::RuntimeKind::TypedInstance, 0);
    // A raw slot write: exactly the store a missing barrier call would leave.
    owner.set_field(0, child.addr() as u64);
    let violations = heap.unremembered_old_to_young_edges(&layout);
    assert_eq!(violations.len(), 1, "{violations:?}");
    assert!(violations[0].contains("without a write barrier"));
}

#[test]
#[should_panic(expected = "remembered-set invariant broken")]
fn a_young_collection_refuses_to_run_over_an_unbarriered_store() {
    let mut heap = Heap::new();
    heap.set_verify_barriers(true);
    let owner = heap.alloc(7, crate::RuntimeKind::TypedInstance, 1);
    let owner = tenure(&mut heap, owner);
    let child = heap.alloc(CHILD, crate::RuntimeKind::TypedInstance, 0);
    owner.set_field(0, child.addr() as u64);
    unsafe { heap.collect_young(&[owner], &layout) };
}

#[test]
fn a_young_collection_does_not_trace_old_objects() {
    // With the verifier off, an unbarriered old-to-young edge is invisible to a
    // young collection: the old object is trusted, not traced. This pins the
    // design -- the cost of a young collection does not include the old
    // generation -- and shows what the barrier is for.
    let mut heap = Heap::new();
    heap.set_verify_barriers(false);
    let owner = heap.alloc(7, crate::RuntimeKind::TypedInstance, 1);
    let owner = tenure(&mut heap, owner);
    let child = heap.alloc(CHILD, crate::RuntimeKind::TypedInstance, 0);
    owner.set_field(0, child.addr() as u64);
    unsafe { heap.collect_young(&[owner], &layout) };
    assert!(!heap.addr_index.contains(child.addr() as usize));
}

#[test]
fn old_garbage_is_not_reclaimed_by_a_young_collection_but_by_a_full_one() {
    let mut heap = Heap::new();
    let owner = heap.alloc(7, crate::RuntimeKind::TypedInstance, 1);
    let owner = tenure(&mut heap, owner);
    unsafe { heap.collect_young(&[], &layout) };
    assert!(heap.addr_index.contains(owner.addr() as usize));
    unsafe { heap.collect(&[], &layout) };
    assert!(!heap.addr_index.contains(owner.addr() as usize));
}

#[test]
fn a_young_value_behind_an_old_weak_map_key_survives() {
    let mut heap = Heap::new();
    heap.set_verify_barriers(true);
    let map = heap.alloc_weak_map();
    let key = heap.alloc(1, crate::RuntimeKind::TypedInstance, 0);
    let mut roots = [map, key];
    unsafe { heap.collect_young_evacuating(&mut roots, &layout, &mut |_| {}) };
    let (map, key) = (roots[0], roots[1]);
    let value = heap.alloc(CHILD, crate::RuntimeKind::TypedInstance, 0);
    assert!(heap.weak_map_set_object(map, key, value));
    let mut roots = [map, key];
    unsafe { heap.collect_young_evacuating(&mut roots, &layout, &mut |_| {}) };
    let value = heap.weak_map_get_value_object(roots[0], roots[1]).expect("value kept");
    assert_eq!(value.type_rid(), CHILD);
    assert!(heap.addr_index.contains(value.addr() as usize));
}

// The address-only barrier path (see `Heap::write_barrier`) is sound only while
// nursery storage holds exactly the young objects. The three tests below build
// the three heaps where that stops being true and require the barrier to still
// remember the owner: a miss there is a freed, still-referenced object, which
// no assertion on the store itself would reveal.

fn child_survives_a_young_evacuation(heap: &mut Heap, owner: Obj) {
    let mut roots = [owner];
    unsafe { heap.collect_young_evacuating(&mut roots, &layout, &mut |_| {}) };
    let child = roots[0].field(0) as usize;
    assert!(heap.addr_index.contains(child), "the young child was freed");
    let child = unsafe { Obj::from_addr(child as *mut u64) };
    assert_eq!(child.type_rid(), CHILD);
}

#[test]
fn an_owner_promoted_in_place_still_remembers_a_young_child() {
    let mut heap = Heap::new();
    heap.set_verify_barriers(true);
    let owner = heap.alloc(7, crate::RuntimeKind::TypedInstance, 1);
    // A non-moving full collection promotes the owner where it stands.
    unsafe { heap.collect(&[owner], &layout) };
    let index = heap.addr_index.get(owner.addr() as usize).unwrap();
    assert_eq!(heap.records[index].generation, records::Generation::Old);
    assert!(heap.nursery_pinned, "the collection left old objects in the nursery");
    let (base, span) = heap.nursery_chunks.bounds();
    if span != 0 {
        // This is the hazard itself: an old owner at a nursery address.
        assert!((owner.addr() as usize).wrapping_sub(base) < span);
    }

    let child = heap.alloc(CHILD, crate::RuntimeKind::TypedInstance, 0);
    heap.store_field(owner, 0, child.addr() as u64, true);
    assert_eq!(heap.remembered_set_len(), 1);
    child_survives_a_young_evacuation(&mut heap, owner);
}

#[test]
fn a_slot_freed_in_tenured_storage_never_makes_a_young_child_leave_the_nursery() {
    let mut heap = Heap::new();
    heap.set_verify_barriers(true);
    let owner = heap.alloc(7, crate::RuntimeKind::TypedInstance, 1);
    let spare = heap.alloc(CHILD, crate::RuntimeKind::TypedInstance, 1);
    let mut roots = [owner, spare];
    unsafe { heap.collect_young_evacuating(&mut roots, &layout, &mut |_| {}) };
    let owner = roots[0];
    // `spare` dies in a full collection: its tenured slot goes on the free list.
    unsafe { heap.collect(&[owner], &layout) };
    let mut roots = [owner];
    unsafe { heap.collect_young_evacuating(&mut roots, &layout, &mut |_| {}) };
    let owner = roots[0];
    assert!(!heap.nursery_pinned);

    // Same body size as `spare`: a young allocation does not take the tenured
    // slot (that storage feeds the old generation), so the child is in the nursery
    // and the address barrier stays on.
    let child = heap.alloc(CHILD, crate::RuntimeKind::TypedInstance, 1);
    let (base, span) = heap.nursery_chunks.bounds();
    assert!(span == 0 || (child.addr() as usize).wrapping_sub(base) < span);
    // Whatever the platform reserves, the child is in a nursery chunk.
    assert!(crate::collection::address_in(&heap.nursery_ranges(), child.addr()));
    assert!(!heap.young_outside_nursery);
    assert!(heap.address_barrier_sound() || span == 0);
    heap.store_field(owner, 0, child.addr() as u64, true);
    assert_eq!(heap.remembered_set_len(), 1);
    child_survives_a_young_evacuation(&mut heap, owner);
}

#[test]
fn a_promotion_takes_a_dead_tenured_slot_of_its_size_instead_of_growing() {
    let mut heap = Heap::new();
    heap.set_verify_barriers(true);
    let owner = heap.alloc(7, crate::RuntimeKind::TypedInstance, 1);
    let dying = heap.alloc(CHILD, crate::RuntimeKind::TypedInstance, 3);
    let mut roots = [owner, dying];
    unsafe { heap.collect_young_evacuating(&mut roots, &layout, &mut |_| {}) };
    let owner = roots[0];
    let dying_addr = roots[1].addr();
    // `dying` becomes garbage; the full collection frees its tenured block.
    unsafe { heap.collect(&[owner], &layout) };
    let mut roots = [owner];
    unsafe { heap.collect_young_evacuating(&mut roots, &layout, &mut |_| {}) };
    let owner = roots[0];
    assert_eq!(heap.free.get(&3).map_or(0, Vec::len), 1);
    let cursor = heap.cursor;
    let chunks = heap.chunks.len();

    // A different body size must not match, and a matching one must.
    let other = heap.alloc(CHILD, crate::RuntimeKind::TypedInstance, 2);
    let same = heap.alloc(CHILD, crate::RuntimeKind::TypedInstance, 3);
    let mut roots = [owner, other, same];
    unsafe { heap.collect_young_evacuating(&mut roots, &layout, &mut |_| {}) };
    assert_eq!(roots[2].addr(), dying_addr, "the promotion reused the dead slot");
    assert_ne!(roots[1].addr(), dying_addr);
    assert_eq!(heap.free.get(&3).map_or(0, Vec::len), 0);
    // Only `other` grew the tenured heap.
    assert_eq!(heap.chunks.len(), chunks);
    assert_eq!(
        heap.cursor,
        cursor + zun_core::OBJECT_HEADER_SLOTS + 2,
        "the reused slot did not advance the bump cursor"
    );
    assert!(heap.addr_index.contains(roots[2].addr() as usize));
}

#[test]
fn a_retained_boxed_chunk_keeps_the_address_barrier_off() {
    // Fault injection: the OS refuses to commit more of the reservation, so the
    // nursery grows into a boxed chunk outside it. The release then retains that
    // chunk, and the next epoch enters it WITHOUT `NurseryChunks::push`. The
    // gate must still see it: it reads the chunk storage, not a flag set on the
    // creating path.
    struct Restore;
    impl Drop for Restore {
        fn drop(&mut self) {
            crate::nursery::FAIL_COMMIT.with(|fail| fail.set(false));
        }
    }
    let mut heap = Heap::new();
    heap.set_verify_barriers(true);
    let owner = heap.alloc(7, crate::RuntimeKind::TypedInstance, 1);
    let owner = tenure(&mut heap, owner);
    let (base, span) = heap.nursery_chunks.bounds();
    if span == 0 {
        return; // no reservation on this platform: the record path is always taken
    }
    let _restore = Restore;
    crate::nursery::FAIL_COMMIT.with(|fail| fail.set(true));
    for _ in 0..(super::CHUNK_SLOTS / 4 + 8) {
        heap.alloc(1, crate::RuntimeKind::TypedInstance, 2);
    }
    assert_eq!(heap.nursery_chunks.len(), 2);
    assert!(heap.nursery_chunks.has_boxed());
    assert!(!heap.address_barrier_sound());
    // A budget of two chunks: the release keeps the boxed chunk.
    heap.nursery_budget = 2 * crate::nursery::CHUNK_BYTES;
    let mut roots = [owner];
    unsafe { heap.collect_young_evacuating(&mut roots, &layout, &mut |_| {}) };
    let owner = roots[0];
    assert_eq!(heap.nursery_chunks.len(), 2, "the boxed chunk was retained");
    assert!(!heap.nursery_pinned && !heap.young_outside_nursery);
    assert!(!heap.address_barrier_sound(), "a retained boxed chunk still counts");

    // The next epoch walks into the retained boxed chunk without a `push`.
    let child = loop {
        let object = heap.alloc(CHILD, crate::RuntimeKind::TypedInstance, 2);
        if (object.addr() as usize).wrapping_sub(base) >= span {
            break object;
        }
    };
    let index = heap.addr_index.get(child.addr() as usize).unwrap();
    assert_eq!(heap.records[index].generation, records::Generation::Young);
    heap.store_field(owner, 0, child.addr() as u64, true);
    assert_eq!(
        heap.remembered_set_len(),
        1,
        "old owner -> young child in a retained boxed chunk was not remembered"
    );
    child_survives_a_young_evacuation(&mut heap, owner);
}

#[test]
fn releasing_the_nursery_empties_its_free_list() {
    // A non-moving collection leaves a dead nursery slot on `free_nursery`. The
    // evacuation that releases the nursery hands that storage out again from
    // its start, so an entry that survived the release would give the next
    // allocation of that size an address on top of a newer object. The
    // verifier is off on purpose: this asserts the behaviour, not the check.
    let mut heap = Heap::new();
    heap.set_verify_barriers(false);
    let dying = heap.alloc(CHILD, crate::RuntimeKind::TypedInstance, 3);
    let keeper = heap.alloc(7, crate::RuntimeKind::TypedInstance, 1);
    unsafe { heap.collect(&[keeper], &layout) };
    assert_eq!(heap.free_nursery.get(&3).map_or(0, Vec::len), 1);
    assert!(heap.nursery_pinned);

    let mut roots = [keeper];
    unsafe { heap.collect_young_evacuating(&mut roots, &layout, &mut |_| {}) };
    assert!(!heap.nursery_pinned);
    assert!(heap.free_nursery.values().all(Vec::is_empty), "a released slot stayed reusable");
    assert!(heap.address_invariant_violations().is_empty());

    // The bump allocator starts over at the address the dead slot had.
    let first = heap.alloc(CHILD, crate::RuntimeKind::TypedInstance, 5);
    assert_eq!(first.addr(), dying.addr(), "the released storage is handed out again");
    first.set_field(0, 0xABCD);
    let second = heap.alloc(CHILD, crate::RuntimeKind::TypedInstance, 3);
    assert_ne!(second.addr(), first.addr(), "a stale slot was reused over a live object");
    assert_eq!(first.type_rid(), CHILD);
    assert_eq!(first.field(0), 0xABCD);
}

#[test]
fn the_verifier_reports_storage_that_contradicts_the_address_barrier() {
    let mut heap = Heap::new();
    heap.set_verify_barriers(false);
    let owner = heap.alloc(7, crate::RuntimeKind::TypedInstance, 1);
    let owner = tenure(&mut heap, owner);
    let young = heap.alloc(CHILD, crate::RuntimeKind::TypedInstance, 0);
    if heap.nursery_chunks.bounds().1 == 0 {
        return; // no reservation on this platform: the address barrier is never taken
    }
    assert!(heap.address_barrier_sound());
    assert!(heap.address_invariant_violations().is_empty());

    // An old record at a nursery address without `nursery_pinned`.
    let index = heap.addr_index.get(young.addr() as usize).unwrap();
    heap.records[index].generation = records::Generation::Old;
    assert_eq!(heap.address_invariant_violations().len(), 1);
    heap.records[index].generation = records::Generation::Young;

    // A young record at a tenured address without `young_outside_nursery`.
    let index = heap.addr_index.get(owner.addr() as usize).unwrap();
    heap.records[index].generation = records::Generation::Young;
    assert_eq!(heap.address_invariant_violations().len(), 1);
    heap.records[index].generation = records::Generation::Old;
    assert!(heap.address_invariant_violations().is_empty());
}

#[test]
fn a_young_child_left_in_tenured_storage_by_compaction_is_still_remembered() {
    let mut heap = Heap::new();
    heap.set_verify_barriers(true);
    let owner = heap.alloc(7, crate::RuntimeKind::TypedInstance, 1);
    let owner = tenure(&mut heap, owner);
    let child = heap.alloc(CHILD, crate::RuntimeKind::TypedInstance, 0);
    // Compaction moves everything into tenured storage but keeps `child` young.
    let mut roots = [owner, child];
    unsafe { heap.compact(&mut roots, &layout) };
    let (owner, child) = (roots[0], roots[1]);
    let (base, span) = heap.nursery_chunks.bounds();
    assert!(span == 0 || (child.addr() as usize).wrapping_sub(base) >= span);
    let index = heap.addr_index.get(child.addr() as usize).unwrap();
    assert_eq!(heap.records[index].generation, records::Generation::Young);
    heap.store_field(owner, 0, child.addr() as u64, true);
    assert_eq!(heap.remembered_set_len(), 1);
    child_survives_a_young_evacuation(&mut heap, owner);
}

#[test]
fn the_nursery_is_one_contiguous_range_when_the_platform_reserves_one() {
    let mut heap = Heap::new();
    let count = 4 * super::CHUNK_SLOTS / 6;
    for _ in 0..count {
        heap.alloc(1, crate::RuntimeKind::TypedInstance, 4);
    }
    assert!(heap.nursery_chunks.len() >= 3);
    let (base, span) = heap.nursery_chunks.bounds();
    // Both supported reservation backends must actually reserve. Until the
    // POSIX one existed this only covered Windows, so every Linux run silently
    // took the boxed-chunk layout and the record-based barrier with it.
    if cfg!(windows) || cfg!(all(unix, target_pointer_width = "64")) {
        assert_ne!(span, 0, "the reservation must succeed on this target");
    }
    if span != 0 {
        assert!(!heap.young_outside_nursery);
        for (start, end) in heap.nursery_ranges() {
            assert!(start.wrapping_sub(base) < span && (end - 1).wrapping_sub(base) < span);
        }
    }
}

#[test]
fn the_fast_barrier_agrees_with_the_record_barrier_on_a_plain_young_owner() {
    let mut heap = Heap::new();
    let owner = heap.alloc(7, crate::RuntimeKind::TypedInstance, 1);
    let child = heap.alloc(CHILD, crate::RuntimeKind::TypedInstance, 0);
    heap.store_field(owner, 0, child.addr() as u64, true);
    assert_eq!(heap.remembered_set_len(), 0);
    let owner = tenure(&mut heap, owner);
    let child = heap.alloc(CHILD, crate::RuntimeKind::TypedInstance, 0);
    heap.remember_if_old(owner);
    assert_eq!(heap.remembered_set_len(), 1);
    heap.store_field(owner, 0, child.addr() as u64, true);
    assert_eq!(heap.remembered_set_len(), 1);
}

#[test]
fn the_last_owner_cache_does_not_outlive_the_collection_that_clears_the_set() {
    // `remember_owner` answers a repeat of the last owner from one cached
    // address. A collection empties the remembered set, so the cache must go
    // with it: otherwise the next young child stored into the same old owner
    // is skipped, and a young collection frees a child only the owner reaches.
    let mut heap = Heap::new();
    heap.set_verify_barriers(true);
    let owner = heap.alloc(7, crate::RuntimeKind::TypedInstance, 1);
    let owner = tenure(&mut heap, owner);

    let first = heap.alloc(CHILD, crate::RuntimeKind::TypedInstance, 0);
    heap.store_field(owner, 0, first.addr() as u64, true);
    assert_eq!(heap.remembered_set_len(), 1);
    // Repeating the store takes the cached path and changes nothing.
    heap.store_field(owner, 0, first.addr() as u64, true);
    assert_eq!(heap.remembered_set_len(), 1);

    // The owner is a root, so it stays at its address; the set is emptied.
    let mut roots = [owner];
    unsafe { heap.collect_young_evacuating(&mut roots, &layout, &mut |_| {}) };
    let owner = roots[0];
    assert_eq!(heap.remembered_set_len(), 0);

    // The same old owner again, now with a different young child.
    let second = heap.alloc(CHILD, crate::RuntimeKind::TypedInstance, 0);
    heap.store_field(owner, 0, second.addr() as u64, true);
    assert_eq!(heap.remembered_set_len(), 1, "the stale cache skipped the store");
    assert!(heap.unremembered_old_to_young_edges(&layout).is_empty());
    child_survives_a_young_evacuation(&mut heap, owner);
}
