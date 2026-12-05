//! Probe: what does a dead object cost the sweep, and what does skipping the
//! kind-specific tables save?
//!
//! `sweep_dead` unhooks every dead object from the heap's address-keyed side
//! tables. 21 of the 23 are kind-specific, and `verify_runtime_kinds` asserts
//! over the whole conformance corpus that a user class instance and a
//! `PlainObject` are in none of them, so those two kinds can skip the 21.
//! `dynamic_objects` and `any_fields` are *not* kind-specific -- an expando bag
//! or a boxed `any` field sits on any receiver -- so they are always probed.
//!
//! Measuring this end to end does not work: the saving is a few ns inside a
//! ~34 ns allocation, and repeated runs of the same build vary by +/-3 ns on
//! this machine. So this probe **times the collections themselves** with an
//! `Instant` around each `collect_young_evacuating` call, which puts the signal
//! inside a ~21 ns number instead of a ~34 ns one, and reports mutator and GC
//! time separately.
//!
//! `ZUN_GC_NO_DENSE_INDEX=1` likewise routes every address through the hash map
//! instead of the dense nursery index (`src/addr_index.rs`), and the two
//! switches combine.
//!
//! `ZUN_GC_NO_SWEEP_FASTPATH=1` restores the old behaviour, so the comparison is
//! the same binary run twice rather than two builds:
//!
//!   cargo test --release -j 1 -p zun_gc --test zz_sweep_probe -- --ignored --nocapture
//!   ZUN_GC_NO_SWEEP_FASTPATH=1 cargo test --release -j 1 -p zun_gc --test zz_sweep_probe -- --ignored --nocapture
//!
//! Uses `collect_young_evacuating`, the collector production runs
//! (`zun_gc/src/runtime_alloc.rs:83`), not `collect_young` -- an earlier
//! generation of these probes got that wrong and priced a branch the engine
//! never takes.

use std::time::{Duration, Instant};

const N: usize = 400_000;
const ROUNDS: usize = 6;

fn no_refs(_rid: u32) -> std::rc::Rc<[usize]> {
    std::rc::Rc::from(Vec::new())
}

fn measure(label: &str, alloc: &dyn Fn(&mut zun_gc::Heap)) {
    let mut gc_total = Duration::ZERO;
    let mut mutator_total = Duration::ZERO;
    let mut collections = 0usize;

    for _ in 0..ROUNDS {
        let mut heap = zun_gc::Heap::new();
        let mut gc = Duration::ZERO;
        let start = Instant::now();
        for _ in 0..N {
            if heap.nursery_collection_due() {
                let at = Instant::now();
                // Every object is dead: no roots. This is the sweep's worst case
                // and the shape a short-lived allocation loop really has.
                unsafe { heap.collect_young_evacuating(&mut [], &no_refs, &mut |_| {}) };
                gc += at.elapsed();
                collections += 1;
            }
            alloc(&mut heap);
        }
        let total = start.elapsed();
        gc_total += gc;
        mutator_total += total - gc;
    }

    let n = (N * ROUNDS) as f64;
    let ns = |d: Duration| d.as_secs_f64() * 1e9 / n;
    let flag = |name: &str| std::env::var_os(name).is_some_and(|v| !v.is_empty() && v != "0");
    println!(
        "{label}: sweep fast path {}, dense index {}",
        if flag("ZUN_GC_NO_SWEEP_FASTPATH") { "OFF" } else { "on" },
        if flag("ZUN_GC_NO_DENSE_INDEX") { "OFF (hash map)" } else { "on" },
    );
    println!("  total   : {:.2} ns/object", ns(gc_total + mutator_total));
    println!("  mutator : {:.2} ns/object", ns(mutator_total));
    println!("  in GC   : {:.2} ns/object", ns(gc_total));
    println!(
        "  ({} collections, one per {} objects)",
        collections,
        (n as usize) / collections.max(1)
    );
}

#[test]
#[ignore = "measurement, not a gate"]
fn what_a_dead_object_costs_the_sweep() {
    measure("object", &|heap| {
        heap.alloc(1, zun_gc::RuntimeKind::TypedInstance, 2);
    });
}

/// The same loop for an inline-payload `ArrayBuffer`, which is the other shape
/// the dense address index was measured on.
#[test]
#[ignore = "measurement, not a gate"]
fn what_a_dead_buffer_costs_the_sweep() {
    measure("buffer", &|heap| {
        heap.alloc_buffer(16);
    });
}
