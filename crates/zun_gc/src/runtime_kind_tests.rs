//! The header's runtime-kind label against the side tables that define the
//! truth today. See `Heap::runtime_kind_violations`.

use super::{Heap, Obj, RuntimeKind as K};

#[test]
fn every_allocator_labels_its_kind_and_leaves_the_type_rid_alone() {
    let mut heap = Heap::new();
    let buffer = heap.alloc_buffer(8);
    let target = heap.alloc_dynamic();
    let handler = heap.alloc_dynamic();
    let array = heap.alloc_array(0);
    let map = heap.alloc_map();
    let set = heap.alloc_set();
    let cases: Vec<(Obj, K, u32)> = vec![
        (heap.alloc_dynamic(), K::PlainObject, 0),
        (heap.alloc_promise(), K::Promise, 0),
        (heap.alloc_generator(1, Vec::new()), K::Generator, 0),
        (array, K::Array, 0),
        (buffer, K::ArrayBuffer, 0),
        (heap.alloc_data_view(buffer, 0, 4).unwrap(), K::DataView, 0),
        (
            heap.alloc_typed_array(buffer, 0, 4, zun_core::TypedElement::U8)
                .unwrap(),
            K::TypedArray,
            0,
        ),
        (heap.alloc_array_iterator(array).unwrap(), K::ArrayIterator, 0),
        (heap.alloc_set_iterator(set).unwrap(), K::SetIterator, 0),
        (heap.alloc_map_iterator(map).unwrap(), K::MapIterator, 0),
        (heap.alloc_date(Some(0)), K::Date, 0),
        (heap.alloc_error("Error", "x"), K::Error, 0),
        (map, K::Map, 0),
        (set, K::Set, 0),
        (heap.alloc_weak_map(), K::WeakMap, 0),
        (heap.alloc_weak_set(), K::WeakSet, 0),
        (heap.alloc_weak_ref(target), K::WeakRef, 0),
        (heap.alloc_regex("a").unwrap(), K::RegExp, 0),
        (heap.alloc_bigint(zun_core::BigInt::from_i64(1)), K::BigInt, 0),
        (heap.alloc_proxy(target, handler), K::Proxy, 0),
        (heap.alloc(12, K::TypedInstance, 2), K::TypedInstance, 12),
    ];
    for (object, kind, rid) in cases {
        if kind == K::TypedInstance {
            assert_eq!(object.runtime_kind(), None);
            assert!(object.has_typed_layout());
            assert_eq!(object.type_rid(), rid, "a user rid is stored as itself");
        } else {
            assert_eq!(object.runtime_kind(), Some(kind));
            assert!(!object.has_typed_layout(), "{kind:?}");
            assert_eq!(object.type_rid(), kind.builtin_id().unwrap());
            assert!(object.type_rid() >= zun_core::BUILTIN_BASE);
        }
    }
    assert_eq!(heap.runtime_kind_violations(), Vec::<String>::new());
}

#[test]
fn a_typedef_rid_or_zero_is_not_a_builtin_kind() {
    for raw in [0u64, 7, 0x7fff_ffff] {
        let mut words = [raw, 1, 0];
        let object = unsafe { Obj::from_addr(words.as_mut_ptr()) };
        assert_eq!(object.type_rid() as u64, raw);
        assert_eq!(object.runtime_kind(), None);
    }
}

#[test]
fn a_header_that_disagrees_with_its_table_is_reported_with_both_kinds() {
    let mut heap = Heap::new();
    let array = heap.alloc_array(0);
    unsafe { *array.addr() = K::Map.builtin_id().unwrap() as u64 };
    let violations = heap.runtime_kind_violations();
    assert_eq!(violations.len(), 1, "{violations:?}");
    assert!(violations[0].contains(&format!("{:#x}", array.addr() as usize)));
    assert!(violations[0].contains("Array") && violations[0].contains("Map"));
}

#[test]
fn a_typed_instance_inside_a_kind_table_is_reported() {
    let mut heap = Heap::new();
    let array = heap.alloc_array(0);
    unsafe { *array.addr() = 9 };
    let violations = heap.runtime_kind_violations();
    assert!(
        violations.iter().any(|v| v.contains("typed instance")),
        "{violations:?}"
    );
}

#[test]
fn an_object_in_two_kind_tables_is_reported() {
    let mut heap = Heap::new();
    let array = heap.alloc_array(0);
    heap.maps
        .insert(array.addr() as usize, zun_core::OrderedMap::new());
    let violations = heap.runtime_kind_violations();
    assert!(
        violations.iter().any(|v| v.contains("two kind-specific tables")),
        "{violations:?}"
    );
}

#[test]
fn labels_survive_a_moving_collection() {
    let mut heap = Heap::new();
    heap.set_verify_barriers(true);
    let mut roots = vec![heap.alloc_array(2), heap.alloc_dynamic(), heap.alloc_map()];
    unsafe {
        heap.collect_young_evacuating(&mut roots, &|_| std::rc::Rc::from(Vec::new()), &mut |_| {});
    }
    assert_eq!(roots[0].runtime_kind(), Some(K::Array));
    assert_eq!(roots[1].runtime_kind(), Some(K::PlainObject));
    assert_eq!(roots[2].runtime_kind(), Some(K::Map));
    assert_eq!(heap.runtime_kind_violations(), Vec::<String>::new());
}
