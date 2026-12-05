//! Probe: where do the ~46 ns of an object allocation go?
//!
//! `bench/alloc_obj.ts` against `bench/alloc_none.ts` measures ~46 ns per `new`
//! in JIT code, including collection. That is one number for at least three
//! things, so this separates them with no codegen involved:
//!
//!   A  `Heap::alloc` alone, never collecting   = the allocation path itself
//!      (free-list probe, bump, `by_addr` insert, record and nursery pushes)
//!   B  the same allocations with a minor collection whenever the heap asks for
//!      one, every object dead                  = A + reclaiming garbage
//!
//! so B-A is what it costs to *free* a dead object. In a bump-pointer nursery
//! that term is zero: dead objects are never visited. Here every dead object has
//! a record and a `by_addr` entry that something must remove.
//!
//! Run with:
//!   cargo test --release -j 1 -p zun_gc --test zz_alloc_probe -- --ignored --nocapture

use std::time::Instant;

const N: usize = 2_000_000;

fn no_refs(_rid: u32) -> std::rc::Rc<[usize]> {
    std::rc::Rc::from(Vec::new())
}

#[test]
#[ignore = "measurement, not a gate"]
fn where_the_allocation_cost_is() {
    // A: allocate only. The objects are never reclaimed, so this is the raw path.
    let alloc_only = {
        let mut heap = zun_gc::Heap::new();
        let start = Instant::now();
        let mut last = 0usize;
        for _ in 0..N {
            last = heap.alloc(1, zun_gc::RuntimeKind::TypedInstance, 2).addr() as usize;
        }
        let elapsed = start.elapsed();
        assert_ne!(last, 0);
        elapsed
    };

    // B: allocate, collecting the nursery whenever the heap says it is due. No
    // roots, so every object is garbage -- the shape of `alloc_obj.ts`.
    let (with_collection, collections) = {
        let mut heap = zun_gc::Heap::new();
        let mut collections = 0usize;
        let start = Instant::now();
        for _ in 0..N {
            if heap.nursery_collection_due() {
                unsafe { heap.collect_young(&[], &no_refs) };
                collections += 1;
            }
            heap.alloc(1, zun_gc::RuntimeKind::TypedInstance, 2);
        }
        (start.elapsed(), collections)
    };

    let ns = |d: std::time::Duration| d.as_secs_f64() * 1e9 / N as f64;
    println!("A  alloc only                 : {:.2} ns/object", ns(alloc_only));
    println!(
        "B  alloc + minor collections  : {:.2} ns/object ({collections} collections, one per {} objects)",
        ns(with_collection),
        if collections == 0 { 0 } else { N / collections }
    );
    println!(
        "   reclaiming a dead object (B-A): {:.2} ns/object",
        ns(with_collection) - ns(alloc_only)
    );
}
