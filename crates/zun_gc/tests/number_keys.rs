//! Numbers and functions as keys of a set must not all share one bucket.

use zun_core::{Any, FunctionHandle};
use zun_gc::Heap;

/// Adding is linear when keys spread: a hundred thousand of them took minutes
/// when each one probed past all the others.
#[test]
fn a_large_set_of_numbers_fills_quickly() {
    let mut heap = Heap::new();
    let set = heap.alloc_set();
    let start = std::time::Instant::now();
    for key in 0..100_000 {
        heap.set_add(set, Any::float(f64::from(key)));
    }
    assert_eq!(heap.set_len(set), Some(100_000));
    assert!(start.elapsed().as_secs() < 10, "{:?}", start.elapsed());
}

#[test]
fn zeros_and_nans_are_one_key_each() {
    let mut heap = Heap::new();
    let set = heap.alloc_set();
    for key in [0.0, -0.0, f64::NAN, -f64::NAN, 1.0, 1.0] {
        heap.set_add(set, Any::float(key));
    }
    assert_eq!(heap.set_len(set), Some(3));
}

#[test]
fn the_cell_of_a_function_stays_one_key() {
    let mut heap = Heap::new();
    let set = heap.alloc_set();
    for rid in [1, 2, 3, 1, 2, 3] {
        let cell = heap.function_cell(FunctionHandle::new(rid, None));
        heap.set_add(set, Any::object(cell.addr() as usize));
    }
    assert_eq!(heap.set_len(set), Some(3));
}
