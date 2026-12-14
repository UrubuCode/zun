//! The adaptive budgets: the nursery budget follows the survival rate and the
//! tenured size, and the compaction trigger follows the tenured size.

use super::*;

const MIB: usize = 1024 * 1024;

#[test]
fn the_nursery_budget_starts_at_the_floor() {
    let heap = Heap::new();
    assert_eq!(heap.nursery_budget(), NURSERY_BUDGET_FLOOR);
}

#[test]
fn a_high_survival_rate_grows_the_budget_to_a_multiple_of_the_survivors() {
    let mut heap = Heap::new();
    heap.tenured_live_bytes = 64 * MIB;
    // Every byte of a 32 KiB epoch survived.
    heap.note_young_collection(32 * 1024, 32 * 1024);
    assert_eq!(heap.nursery_budget(), 32 * 1024 * NURSERY_SURVIVAL_MULTIPLE);
    // The next epoch fills that budget and again everything survives: it grows
    // again, until the ceiling.
    let budget = heap.nursery_budget();
    heap.note_young_collection(budget, budget);
    assert_eq!(heap.nursery_budget(), budget * NURSERY_SURVIVAL_MULTIPLE);
    let budget = heap.nursery_budget();
    heap.note_young_collection(budget, budget);
    assert_eq!(heap.nursery_budget(), NURSERY_BUDGET_CEILING);
}

#[test]
fn the_budget_decays_toward_the_floor_when_nothing_survives() {
    let mut heap = Heap::new();
    heap.tenured_live_bytes = 64 * MIB;
    heap.nursery_budget = NURSERY_BUDGET_CEILING;
    let mut previous = heap.nursery_budget();
    for _ in 0..32 {
        heap.note_young_collection(previous, 0);
        let next = heap.nursery_budget();
        assert!(next <= previous && next >= NURSERY_BUDGET_FLOOR);
        previous = next;
    }
    assert_eq!(previous, NURSERY_BUDGET_FLOOR);
}

#[test]
fn a_small_heap_keeps_a_small_nursery_whatever_survives() {
    let mut heap = Heap::new();
    heap.note_young_collection(NURSERY_BUDGET_FLOOR, NURSERY_BUDGET_FLOOR);
    assert!(heap.nursery_budget() <= NURSERY_TENURED_MIN_CEILING);
}

#[test]
fn the_compaction_trigger_scales_with_the_tenured_size() {
    // A heap that left nothing alive compacts as soon as 64 KiB was promoted
    // and the minimum interval has passed.
    let mut heap = Heap::new();
    heap.promoted_since_compaction = COMPACT_MIN_PROMOTED_BYTES;
    let fired: Vec<SafepointCollection> =
        (0..COMPACT_MIN_INTERVAL).map(|_| heap.next_collection()).collect();
    assert_eq!(
        fired,
        vec![
            SafepointCollection::Young,
            SafepointCollection::Young,
            SafepointCollection::Young,
            SafepointCollection::Compacting,
        ]
    );

    // A heap that left 8 MiB alive does not compact for 1 MiB of promotion, nor
    // however many collections pass...
    let mut heap = Heap::new();
    heap.tenured_live_bytes = 8 * MIB;
    heap.promoted_since_compaction = MIB;
    assert!((0..COMPACT_BACKSTOP_INTERVAL - 1)
        .all(|_| heap.next_collection() == SafepointCollection::Young));
    // ...but does once the tenured storage has doubled.
    heap.promoted_since_compaction = 8 * MIB;
    assert_eq!(heap.next_collection(), SafepointCollection::Compacting);
}

#[test]
fn the_backstop_waits_until_allocation_has_paid_for_the_work() {
    let mut heap = Heap::new();
    heap.tenured_live_bytes = 8 * MIB;
    // Sixty-four young collections, but only 1 MiB allocated since the last
    // compaction: collecting 8 MiB now would not be paid for.
    heap.allocated_since_compaction = MIB;
    assert!((0..COMPACT_BACKSTOP_INTERVAL + 8)
        .all(|_| heap.next_collection() == SafepointCollection::Young));
    // After allocating as much as is tenured, the backstop fires. It asks for a
    // full collection, not a compaction: nothing here says the copy would free
    // anything, and in the steady state this backstop exists for it does not.
    heap.allocated_since_compaction = 8 * MIB;
    assert_eq!(heap.next_collection(), SafepointCollection::Full);
}

#[test]
fn an_unproductive_backstop_doubles_the_multiple_it_waits_for() {
    let mut heap = Heap::new();
    heap.tenured_live_bytes = 8 * MIB;
    // Nothing was worth compacting, so the next backstop waits for twice the
    // allocation: 16 MiB over a live set of 8 MiB. Measured reason: in a steady
    // state that promotes nothing, the 1x backstop collected the whole heap
    // once per live-set's worth of allocation and freed nothing.
    heap.note_backstop_collection(false);
    assert_eq!(heap.compact_backstop_multiple(), 2);
    // The empty heap of this test has no live bytes of its own to measure, so
    // stand in for what the collection would have recorded.
    heap.tenured_live_bytes = 8 * MIB;
    heap.allocated_since_compaction = 8 * MIB;
    assert!((0..COMPACT_BACKSTOP_INTERVAL + 8)
        .all(|_| heap.next_collection() == SafepointCollection::Young));
    heap.allocated_since_compaction = 16 * MIB;
    assert_eq!(heap.next_collection(), SafepointCollection::Full);
    // It keeps doubling, up to the cap, and resets as soon as a backstop does
    // find something worth compacting.
    for _ in 0..8 {
        heap.note_backstop_collection(false);
    }
    assert_eq!(heap.compact_backstop_multiple(), COMPACT_BACKSTOP_MAX_MULTIPLE);
    heap.note_backstop_collection(true);
    assert_eq!(heap.compact_backstop_multiple(), COMPACT_BACKSTOP_MULTIPLE_START);
}

#[test]
fn an_unproductive_backstop_records_what_the_full_collection_left_alive() {
    // The backstop measures growth from the last time the whole heap was
    // collected, whether or not that collection compacted. Without this, a heap
    // that has only ever evacuated measures growth against 0 bytes and fires
    // again every `COMPACT_BACKSTOP_INTERVAL` collections forever.
    let mut heap = Heap::new();
    let keep = heap.alloc(1, crate::RuntimeKind::TypedInstance, 2);
    heap.allocated_since_compaction = 5 * MIB;
    heap.promoted_since_compaction = 5 * MIB;
    let mut roots = vec![keep];
    unsafe { heap.collect(&roots, &|_| std::rc::Rc::from(Vec::new())) };
    heap.note_backstop_collection(false);
    assert_eq!(
        heap.tenured_live_bytes,
        (zun_core::OBJECT_HEADER_SLOTS + 2) * std::mem::size_of::<u64>()
    );
    assert_eq!(heap.promoted_since_compaction, 0);
    assert_eq!(heap.allocated_since_compaction, 0);
    roots.clear();
}

#[test]
fn compaction_is_warranted_only_by_measured_fragmentation() {
    let layout = |_rid: u32| -> std::rc::Rc<[usize]> { std::rc::Rc::from(Vec::new()) };
    // A heap whose tenured objects are all live has nothing to hand back.
    let mut heap = Heap::new();
    let mut roots: Vec<Obj> =
        (0..64).map(|_| heap.alloc(1, crate::RuntimeKind::TypedInstance, 4)).collect();
    unsafe { heap.collect_young_evacuating(&mut roots, &layout, &mut |_| {}) };
    assert_eq!(heap.tenured_fragmentation_percent(), 0);
    assert!(!heap.compaction_warranted());
    // Allocate a nursery's worth of garbage: dead *young* objects are not
    // fragmentation, because releasing the nursery already reclaims them.
    for _ in 0..64 {
        heap.alloc(2, crate::RuntimeKind::TypedInstance, 4);
    }
    unsafe { heap.collect(&roots, &layout) };
    assert!(!heap.compaction_warranted());
    // Drop half the tenured set and collect: the old generation's free list now
    // holds about half of its storage, which is worth copying the rest to get.
    roots.truncate(32);
    unsafe { heap.collect(&roots, &layout) };
    assert!(heap.tenured_fragmentation_percent() >= COMPACT_MIN_FRAGMENTATION_PERCENT);
    assert!(heap.compaction_warranted());
}

#[test]
fn a_compaction_records_what_it_left_alive_and_resets_the_counters() {
    let mut heap = Heap::new();
    let keep = heap.alloc(1, crate::RuntimeKind::TypedInstance, 2);
    heap.allocated_since_compaction = 5 * MIB;
    heap.promoted_since_compaction = 5 * MIB;
    let mut roots = vec![keep];
    unsafe { heap.collect_and_compact(&mut roots, &|_| std::rc::Rc::from(Vec::new())) };
    assert_eq!(
        heap.tenured_live_bytes,
        (zun_core::OBJECT_HEADER_SLOTS + 2) * std::mem::size_of::<u64>()
    );
    assert_eq!(heap.promoted_since_compaction, 0);
    assert_eq!(heap.allocated_since_compaction, 0);
}

#[test]
fn a_young_collection_over_a_large_tenured_heap_moves_only_the_survivors() {
    let layout = |_rid: u32| -> std::rc::Rc<[usize]> { std::rc::Rc::from(Vec::new()) };
    let mut heap = Heap::new();
    heap.set_verify_barriers(true);
    // Tenure two thousand objects.
    let mut roots: Vec<Obj> = (0..2000).map(|_| heap.alloc(1, crate::RuntimeKind::TypedInstance, 1)).collect();
    unsafe { heap.collect_young_evacuating(&mut roots, &layout, &mut |_| {}) };
    assert_eq!(heap.generation_counts(), (0, 2000));
    // A fresh epoch: one survivor, many dead.
    let keep = heap.alloc(2, crate::RuntimeKind::TypedInstance, 0);
    for _ in 0..500 {
        heap.alloc(3, crate::RuntimeKind::TypedInstance, 0);
    }
    let mut relocated = 0usize;
    let mut epoch_roots = roots.clone();
    epoch_roots.push(keep);
    unsafe {
        heap.collect_young_evacuating(&mut epoch_roots, &layout, &mut |relocation| {
            for root in &roots {
                // No tenured object moved.
                assert_eq!(relocation.relocate(*root), *root);
            }
            relocated = relocation.len();
        })
    };
    assert_eq!(relocated, 1);
    assert_eq!(heap.generation_counts(), (0, 2001));
}

/// The pause shape the compaction policy produces under the allocation profile
/// that triggers the backstop: a large live set that is retained for the whole
/// run while short-lived objects are allocated over it, so almost nothing is
/// promoted and only the backstop can fire.
///
/// It is a measurement harness, not an assertion: it prints the amortised cost
/// per allocation and the worst single pause per 250 000-allocation chunk,
/// because averaging over the whole run hides the compaction spikes entirely.
/// Run it with
/// `cargo test -p zun_gc --lib measure_backstop -- --ignored --nocapture`,
/// and read the absolute numbers as debug-build figures.
#[test]
#[ignore = "measurement harness, not a regression test"]
fn measure_backstop_pauses_with_a_large_steady_live_set() {
    use std::time::{Duration, Instant};
    let layout = |_rid: u32| -> std::rc::Rc<[usize]> { std::rc::Rc::from(Vec::new()) };
    let live: usize = std::env::var("ZUN_MEASURE_LIVE")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(100_000);
    let chunks: usize = std::env::var("ZUN_MEASURE_CHUNKS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(4);
    // 250 000 per chunk: the chunk is timed on its own, because averaging over
    // the whole run hid the compaction spikes completely. Smaller only for a
    // `ZUN_GC_STRESS` run, where every allocation collects.
    let per_chunk: usize = std::env::var("ZUN_MEASURE_PER_CHUNK")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(250_000);

    let mut heap = Heap::new();
    let mut roots: Vec<Obj> = (0..live)
        .map(|_| heap.alloc(1, crate::RuntimeKind::TypedInstance, 4))
        .collect();
    // Tenure the live set, so what follows promotes almost nothing.
    unsafe { heap.collect_young_evacuating(&mut roots, &layout, &mut |_| {}) };
    println!("live set: {live} objects, tenured bytes {}", heap.tenured_live_bytes);

    let mut young = 0usize;
    let mut backstops = 0usize;
    let mut compactions = 0usize;
    for chunk in 0..chunks {
        let mut worst = Duration::ZERO;
        let started = Instant::now();
        for _ in 0..per_chunk {
            if heap.collection_due() {
                let pause = Instant::now();
                // The same three arms as the JIT allocation slow path in
                // `runtime_alloc.rs`, minus the stopped native frames.
                let reclaimed = match heap.next_collection() {
                    SafepointCollection::Compacting => {
                        compactions += 1;
                        unsafe { heap.collect_and_compact(&mut roots, &layout) }.reclaimed_objects
                    }
                    SafepointCollection::Full => {
                        backstops += 1;
                        let reclaimed = unsafe { heap.collect(&roots, &layout) };
                        let compacted = heap.compaction_warranted();
                        if compacted {
                            compactions += 1;
                            unsafe { heap.compact(&mut roots, &layout) };
                        } else {
                            unsafe {
                                heap.collect_young_evacuating(&mut roots, &layout, &mut |_| {})
                            };
                        }
                        heap.note_backstop_collection(compacted);
                        reclaimed
                    }
                    SafepointCollection::Young => {
                        young += 1;
                        unsafe { heap.collect_young_evacuating(&mut roots, &layout, &mut |_| {}) }
                    }
                };
                heap.note_collection_outcome(reclaimed);
                worst = worst.max(pause.elapsed());
            }
            heap.alloc(2, crate::RuntimeKind::TypedInstance, 4);
        }
        let elapsed = started.elapsed();
        println!(
            "chunk {chunk}: budget {} gens {:?} {:>8.1} ns/alloc, worst pause {:>9.3} ms, young {young}, backstops {backstops}, compactions {compactions}",
            heap.allocation_budget(),
            heap.generation_counts(),
            elapsed.as_nanos() as f64 / per_chunk as f64,
            worst.as_secs_f64() * 1000.0,
        );
    }
    assert_eq!(roots.len(), live);
}
