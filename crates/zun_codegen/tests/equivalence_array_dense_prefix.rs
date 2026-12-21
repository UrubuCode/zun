//! The inline dense-prefix element read (`Translator::emit_array_load_inline`)
//! against the helper call it replaced.
//!
//! The oracle is the slow path itself. Every read is taken twice from the same
//! array: once as compiled (the element sits in the dense prefix, so the three
//! guards pass and the load is inline), and once with the array's cached prefix
//! length forced to zero, which fails the third guard and sends the very same
//! read through `zun_jit_array_load_any` -- the single path all of these reads
//! took before this lowering existed. The two must agree for every element.
//!
//! Zeroing the cached length is sound as a test device and not corruption: a
//! short prefix only means "ask the storage", which is what `ArrayStorage::get`
//! answers from either way.

mod common;
use common::*;

/// `fn read(values: Array, at: int): number`.
fn compile_reader() -> (zun_module::Module, u32) {
    let src = "function read(values: Array, at: int): number { return values[at] as number; }\n\
               function main(): number { let values = new Array(1); values[0] = box_any(1.0); return read(values, 0); }";
    let module = compile(src);
    let rid = module
        .tables
        .method_defs
        .iter()
        .position(|method| module.strings.get(method.name) == "read")
        .map(|index| index as u32 + 1)
        .expect("read method");
    (module, rid)
}

fn read_all(
    jit: &zun_codegen::Jit,
    rid: u32,
    heap: &mut zun_gc::Heap,
    array: zun_gc::Obj,
    indices: &[i64],
) -> Vec<f64> {
    let _scope = unsafe { zun_gc::HeapScope::enter(heap as *mut _) };
    indices
        .iter()
        .map(|&index| {
            f64::from_bits(
                jit.call_packed(rid, &[array.addr() as u64, index as u64])
                    .expect("jit array load"),
            )
        })
        .collect()
}

/// Read every index twice -- inline, then through the helper -- and require the
/// same answer.
fn assert_fast_matches_slow(
    heap: &mut zun_gc::Heap,
    array: zun_gc::Obj,
    indices: &[i64],
    what: &str,
) {
    let (module, rid) = compile_reader();
    let jit = zun_codegen::Jit::compile(&module).expect("jit compiles the reader");
    assert!(jit.is_compiled(rid), "the reader should be JIT-eligible");

    let fast = read_all(&jit, rid, heap, array, indices);

    let cached_len = unsafe {
        let slot = array.addr().add(zun_core::ARRAY_ELEMENTS_LEN_SLOT);
        let saved = *slot;
        *slot = 0;
        saved
    };
    let slow = read_all(&jit, rid, heap, array, indices);
    unsafe { *array.addr().add(zun_core::ARRAY_ELEMENTS_LEN_SLOT) = cached_len };

    for (position, &index) in indices.iter().enumerate() {
        let (a, b) = (fast[position], slow[position]);
        assert_eq!(
            a.is_nan(),
            b.is_nan(),
            "{what}: index {index} read {a} inline and {b} through the helper"
        );
        if !a.is_nan() {
            assert_eq!(a, b, "{what}: index {index}");
        }
    }
}

#[test]
fn a_dense_read_agrees_with_the_helper_it_replaced() {
    let mut heap = zun_gc::Heap::new();
    let array = heap.alloc_array(0);
    for i in 0..8 {
        heap.array_push(array, zun_core::Any::float(i as f64 * 1.5));
    }
    assert_fast_matches_slow(&mut heap, array, &[0, 1, 7, 8, 9, -1, -2], "dense");
    // ... and the values themselves are the ones that were stored.
    let (module, rid) = compile_reader();
    let jit = zun_codegen::Jit::compile(&module).expect("jit compiles the reader");
    let read = read_all(&jit, rid, &mut heap, array, &[0, 3, 7]);
    assert_eq!(read, vec![0.0, 4.5, 10.5]);
}

#[test]
fn a_hole_in_the_prefix_reads_as_it_does_through_the_helper() {
    let mut heap = zun_gc::Heap::new();
    let array = heap.alloc_array(0);
    heap.array_push(array, zun_core::Any::float(1.0));
    heap.array_push(array, zun_core::Any::hole());
    heap.array_push(array, zun_core::Any::float(3.0));
    assert!(
        heap.array_get(array, 1).is_some_and(|value| value.is_hole()),
        "the hole must sit inside the dense prefix, or this tests nothing"
    );
    assert_fast_matches_slow(&mut heap, array, &[0, 1, 2], "hole");
}

#[test]
fn every_tag_in_the_prefix_reads_as_it_does_through_the_helper() {
    let mut heap = zun_gc::Heap::new();
    let array = heap.alloc_array(0);
    let object = heap.alloc(1, zun_gc::RuntimeKind::TypedInstance, 0);
    for value in [
        zun_core::Any::float(1.5),
        zun_core::Any::bool(true),
        zun_core::Any::bool(false),
        zun_core::Any::null(),
        zun_core::Any::void(),
        zun_core::Any::int(42),
        zun_core::Any::int(-7),
        zun_core::Any::object(object.addr() as usize),
    ] {
        heap.array_push(array, value);
    }
    assert_fast_matches_slow(&mut heap, array, &[0, 1, 2, 3, 4, 5, 6, 7], "every tag");
}

#[test]
fn an_index_past_the_prefix_but_inside_the_array_takes_the_helper() {
    let mut heap = zun_gc::Heap::new();
    let array = heap.alloc_array(16);
    heap.array_set(array, 12, zun_core::Any::float(12.5));
    assert_eq!(heap.array_len(array), Some(16));
    assert_fast_matches_slow(&mut heap, array, &[0, 11, 12, 15, 16], "sparse");
}

#[test]
fn a_receiver_that_is_not_an_array_still_reads_as_undefined() {
    let mut heap = zun_gc::Heap::new();
    // A typed instance has no dense-prefix slots; the kind guard must send it to
    // the helper rather than read its fields as a length and a base address.
    let object = heap.alloc(1, zun_gc::RuntimeKind::TypedInstance, 0);
    let (module, rid) = compile_reader();
    let jit = zun_codegen::Jit::compile(&module).expect("jit compiles the reader");
    let read = read_all(&jit, rid, &mut heap, object, &[0, 1]);
    assert!(
        read.iter().all(|value| value.is_nan()),
        "a non-array receiver has no elements: {read:?}"
    );
}

#[test]
fn a_null_receiver_does_not_reach_the_inline_load() {
    let (module, rid) = compile_reader();
    let jit = zun_codegen::Jit::compile(&module).expect("jit compiles the reader");
    let mut heap = zun_gc::Heap::new();
    let value = {
        let _scope = unsafe { zun_gc::HeapScope::enter(&mut heap as *mut _) };
        f64::from_bits(jit.call_packed(rid, &[0, 0]).expect("jit array load"))
    };
    assert!(
        value.is_nan(),
        "a null receiver reads as undefined, as it does through the helper"
    );
}

#[test]
fn the_inline_read_follows_the_array_across_a_collection() {
    let mut heap = zun_gc::Heap::new();
    let array = heap.alloc_array(0);
    for i in 0..32 {
        heap.array_push(array, zun_core::Any::float(i as f64));
    }
    // Garbage before the array, so compaction moves it and rewrites its cache.
    let mut roots = vec![array];
    let array = unsafe {
        heap.collect_and_compact(&mut roots, &|_| std::rc::Rc::from(vec![]));
        roots[0]
    };
    assert!(
        heap.verify_array_caches().is_empty(),
        "the dense cache must survive the collection"
    );
    assert_fast_matches_slow(&mut heap, array, &[0, 17, 31, 32], "after a collection");
    let (module, rid) = compile_reader();
    let jit = zun_codegen::Jit::compile(&module).expect("jit compiles the reader");
    assert_eq!(read_all(&jit, rid, &mut heap, array, &[17]), vec![17.0]);
}
