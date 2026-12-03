//! Probe: what actually costs 19.3 ns in a JIT array element read?
//!
//! The study's §10 item 4 measures `a[i]` at 19.3 ns against a 1.2 ns target and
//! calls it "a call plus a TLS lookup". Reading the code shows more layers than
//! that, so this separates them with no codegen involved.
//!
//! A managed array's elements do not live in the object. `Heap` holds
//! `arrays: HashMap<usize, ArrayStorage>` keyed by the object's address, and
//! `ArrayStorage` holds a `Vec<Any>` plus a `BTreeMap` for sparse indices. So a
//! single element read pays, in order: the `extern "C"` call, a `thread_local!`
//! lookup (`with_current_heap`), a hash of the array's address, an indirection
//! into the storage, a `Vec` bounds check, and a tag dispatch on the `Any`.
//!
//! Three levels, each measurable from outside the crate:
//!   A  with_current_heap + array_get   = TLS + hash + storage + tag
//!   B  &Heap + array_get               =       hash + storage + tag
//!   C  ArrayStorage::get               =              storage + tag
//! so A-B is the thread-local lookup and B-C is the hash map.
//!
//! Run with:
//!   cargo test --release -j 1 -p zun_gc --test zz_tls_probe -- --ignored --nocapture

use std::time::Instant;

const N: usize = 20_000_000;

#[test]
#[ignore = "measurement, not a gate"]
fn where_the_array_read_cost_is() {
    let mut heap = zun_gc::Heap::new();
    let scope = unsafe { zun_gc::HeapScope::enter(&mut heap as *mut _) };

    let array = zun_gc::with_current_heap_mut(|heap| {
        let array = heap.alloc_array(16);
        for i in 0..16 {
            heap.array_set(array, i, zun_core::Any::float(i as f64));
        }
        array
    });

    let mut sink = 0.0f64;

    // A: the shape every thunk uses today.
    let a = {
        let start = Instant::now();
        for i in 0..N {
            let v = zun_gc::with_current_heap(|heap| heap.array_get(array, i & 15));
            sink += v.and_then(|v| v.as_float()).unwrap_or(0.0);
        }
        start.elapsed()
    };

    // B: the heap already in hand, as a threaded context pointer would give it.
    let b = {
        let heap_ref: &zun_gc::Heap = unsafe { &*zun_gc::current_heap_ptr().expect("heap") };
        let start = Instant::now();
        for i in 0..N {
            let v = heap_ref.array_get(array, i & 15);
            sink += v.and_then(|v| v.as_float()).unwrap_or(0.0);
        }
        start.elapsed()
    };

    // C: the storage itself, which is the floor this data structure allows.
    let c = {
        let mut storage = zun_core::ArrayStorage::with_length(16);
        for i in 0..16 {
            storage.set(i, zun_core::Any::float(i as f64));
        }
        let start = Instant::now();
        for i in 0..N {
            let v = storage.get(i & 15);
            sink += v.and_then(|v| v.as_float()).unwrap_or(0.0);
        }
        start.elapsed()
    };

    drop(scope);

    let ns = |d: std::time::Duration| d.as_secs_f64() * 1e9 / N as f64;
    println!("sink={sink}");
    println!("A  with_current_heap + array_get : {:.3} ns", ns(a));
    println!("B  &Heap + array_get             : {:.3} ns", ns(b));
    println!("C  ArrayStorage::get             : {:.3} ns", ns(c));
    println!("   thread-local lookup  (A-B)    : {:.3} ns", ns(a) - ns(b));
    println!("   hash map lookup      (B-C)    : {:.3} ns", ns(b) - ns(c));
    println!("   storage + tag floor  (C)      : {:.3} ns", ns(c));
}
