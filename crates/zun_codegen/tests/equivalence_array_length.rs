//! `a.length` lowered inline against the helper it replaced.
//!
//! The lowering is total -- no cold block, no call -- so the oracle is
//! `zun_jit_array_length` itself, which answers `-1` for anything that is not
//! an array. Modelled on `equivalence_array_dense_prefix.rs`.

mod common;
use common::*;

/// `fn len(values: Array): int { return values.length; }`
fn compile_reader() -> (zun_module::Module, u32) {
    let src = "function len(values: Array): int { return values.length; }\n\
               function main(): int { let values = new Array(3); return len(values); }";
    let module = compile(src);
    let rid = module
        .tables
        .method_defs
        .iter()
        .position(|method| module.strings.get(method.name) == "len")
        .map(|index| index as u32 + 1)
        .expect("len method");
    (module, rid)
}

fn jit_len(jit: &zun_codegen::Jit, rid: u32, heap: &mut zun_gc::Heap, object: zun_gc::Obj) -> i64 {
    let _scope = unsafe { zun_gc::HeapScope::enter(heap as *mut _) };
    jit.call_packed(rid, &[object.addr() as u64])
        .expect("jit array length") as i64
}

fn assert_matches_helper(heap: &mut zun_gc::Heap, object: zun_gc::Obj, what: &str) {
    let (module, rid) = compile_reader();
    let jit = zun_codegen::Jit::compile(&module).expect("jit compiles the reader");
    assert!(jit.is_compiled(rid), "the reader should be JIT-eligible");
    // The helper is not exported; its answer is `reported_len`, or -1.
    let expected = heap
        .array_reported_len(object)
        .map(|len| len as i64)
        .unwrap_or(-1);
    let actual = jit_len(&jit, rid, heap, object);
    assert_eq!(actual, expected, "{what}");
}

#[test]
fn an_empty_array_reports_zero() {
    let mut heap = zun_gc::Heap::new();
    let array = heap.alloc_array(0);
    assert_matches_helper(&mut heap, array, "empty");
}

#[test]
fn a_dense_array_reports_its_element_count() {
    let mut heap = zun_gc::Heap::new();
    let array = heap.alloc_array(0);
    for i in 0..7 {
        heap.array_push(array, zun_core::Any::int(i));
    }
    assert_matches_helper(&mut heap, array, "dense");
}

#[test]
fn a_sparse_array_reports_its_length_not_its_prefix() {
    // The whole reason this is a third word and not the dense-prefix one.
    let mut heap = zun_gc::Heap::new();
    let array = heap.alloc_array(0);
    for i in 0..3 {
        heap.array_push(array, zun_core::Any::int(i));
    }
    // Past the dense limit the length grows and the prefix stays put.
    let sparse_len = (1usize << 22) + 1;
    heap.array_resize(array, sparse_len);
    assert_eq!(heap.array_len(array), Some(sparse_len));
    assert_matches_helper(&mut heap, array, "sparse");
}

#[test]
fn the_length_follows_push_pop_and_resize() {
    let mut heap = zun_gc::Heap::new();
    let array = heap.alloc_array(2);
    assert_matches_helper(&mut heap, array, "allocated with a length");
    heap.array_push(array, zun_core::Any::int(5));
    assert_matches_helper(&mut heap, array, "after push");
    heap.array_pop(array);
    assert_matches_helper(&mut heap, array, "after pop");
    heap.array_resize(array, 40);
    assert_matches_helper(&mut heap, array, "after growing");
    heap.array_resize(array, 1);
    assert_matches_helper(&mut heap, array, "after shrinking");
}

#[test]
fn an_arguments_object_reports_its_fixed_length() {
    let mut heap = zun_gc::Heap::new();
    let array = heap.alloc_array(0);
    for i in 0..4 {
        heap.array_push(array, zun_core::Any::int(i));
    }
    heap.array_mark_arguments(array);
    heap.array_set(array, 9, zun_core::Any::int(1));
    assert_matches_helper(&mut heap, array, "arguments after an index write");
    heap.array_set_arguments_length(array, 2);
    assert_matches_helper(&mut heap, array, "arguments after assigning length");
}

#[test]
fn a_non_array_receiver_reports_minus_one() {
    let mut heap = zun_gc::Heap::new();
    let object = heap.alloc(1, zun_gc::RuntimeKind::TypedInstance, 2);
    assert_matches_helper(&mut heap, object, "a typed instance");
}

#[test]
fn a_null_receiver_reports_minus_one_without_reading_it() {
    let (module, rid) = compile_reader();
    let jit = zun_codegen::Jit::compile(&module).expect("jit compiles the reader");
    let mut heap = zun_gc::Heap::new();
    let actual = {
        let _scope = unsafe { zun_gc::HeapScope::enter(&mut heap as *mut _) };
        jit.call_packed(rid, &[0]).expect("jit array length") as i64
    };
    assert_eq!(actual, -1);
}

#[test]
fn the_length_survives_a_collection_that_moves_the_array() {
    let mut heap = zun_gc::Heap::new();
    let array = heap.alloc_array(0);
    for i in 0..32 {
        heap.array_push(array, zun_core::Any::int(i));
    }
    let mut roots = vec![array];
    let array = unsafe {
        heap.collect_and_compact(&mut roots, &|_| std::rc::Rc::from(vec![]));
        roots[0]
    };
    assert_matches_helper(&mut heap, array, "after a moving collection");
}
