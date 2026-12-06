//! Probe: what does one generational write barrier cost in Zun, and what does
//! CoreCLR's cost on the same loop?
//!
//! `ZUN_GC_FAST_BARRIER=0` selects the record-based barrier described next;
//! unset, the heap answers from the address when that is sound (see
//! `src/nursery.rs`) and falls back to it otherwise.
//!
//! The record-based barrier (`Heap::write_barrier`, `src/lib.rs`) answers "is the owner
//! old?" by turning the owner's address into a record index (`AddrIndex::get`:
//! two bound compares, a binary search over the nursery chunk starts, a dense
//! `u32` load, or a hash probe for a tenured address) and then loading that
//! `Record`'s generation. Generation is a property of the *record*, so no
//! address compare can answer it.
//!
//! CoreCLR answers from the address alone. Two barriers are transliterated
//! here from `src/coreclr/vm/amd64/JitHelpers_FastWriteBarriers.asm`:
//!
//!   * `JIT_WriteBarrier_PostGrow64` (lines 90-150): store; child below or
//!     above the ephemeral range -> return; else compare the owner's card byte
//!     (`shr rcx, 0Bh`) with 0xFF and store it when it differs. It never looks
//!     at the owner's generation: a young owner's card is simply dirtied.
//!   * `JIT_WriteBarrier_Byte_Region64` (lines 198-266): store; load the
//!     owner's byte from the region-to-generation table (`shr rcx, 16h`);
//!     generation 0 -> return. Otherwise bounds-check the child, compare the
//!     two regions' generations, and only then touch the card.
//!
//! Both are out-of-line helpers the JIT calls, so the models are
//! `#[inline(never)]`. CoreCLR patches the bounds and table addresses into the
//! code as immediates; the models load them from a struct, which is one L1 hit
//! pessimistic.
//!
//! The real-heap rows subtract the same loop with `is_reference == false`,
//! which is a configuration production runs (a number store), not a deletion.
//!
//!   cargo test --release -j 1 -p zun_gc --test zz_barrier_probe -- --ignored --nocapture --test-threads=1

use std::hint::black_box;
use std::time::{Duration, Instant};

const N: usize = 8_000_000;
const ROUNDS: usize = 4;
const CHUNK_BYTES: usize = 64 * 1024 * 8;

fn no_refs(_rid: u32) -> std::rc::Rc<[usize]> {
    std::rc::Rc::from(Vec::new())
}

fn ns(d: Duration) -> f64 {
    d.as_secs_f64() * 1e9 / (N * ROUNDS) as f64
}

#[derive(Clone, Copy, PartialEq)]
enum Case {
    YoungOwner,
    OldOwnerOldChild,
    OldOwnerYoungChild,
}

/// Grow the nursery to about `chunks` chunks of dead objects.
fn fill(heap: &mut zun_gc::Heap, chunks: usize) {
    let objects = chunks.saturating_sub(1) * CHUNK_BYTES / 32 + 64;
    for _ in 0..objects {
        heap.alloc(1, zun_gc::RuntimeKind::TypedInstance, 2);
    }
}

fn real(case: Case, chunks: usize, is_reference: bool) -> Duration {
    let mut heap = zun_gc::Heap::new();
    let (owner, a, b) = match case {
        Case::YoungOwner => {
            fill(&mut heap, chunks);
            let owner = heap.alloc(1, zun_gc::RuntimeKind::TypedInstance, 1);
            let a = heap.alloc(1, zun_gc::RuntimeKind::TypedInstance, 1);
            let b = heap.alloc(1, zun_gc::RuntimeKind::TypedInstance, 1);
            (owner, a, b)
        }
        Case::OldOwnerOldChild => {
            let mut roots = vec![
                heap.alloc(1, zun_gc::RuntimeKind::TypedInstance, 1),
                heap.alloc(1, zun_gc::RuntimeKind::TypedInstance, 1),
                heap.alloc(1, zun_gc::RuntimeKind::TypedInstance, 1),
            ];
            unsafe { heap.collect_young_evacuating(&mut roots, &no_refs, &mut |_| {}) };
            fill(&mut heap, chunks);
            (roots[0], roots[1], roots[2])
        }
        Case::OldOwnerYoungChild => {
            let mut roots = vec![heap.alloc(1, zun_gc::RuntimeKind::TypedInstance, 1)];
            unsafe { heap.collect_young_evacuating(&mut roots, &no_refs, &mut |_| {}) };
            fill(&mut heap, chunks);
            let a = heap.alloc(1, zun_gc::RuntimeKind::TypedInstance, 1);
            let b = heap.alloc(1, zun_gc::RuntimeKind::TypedInstance, 1);
            (roots[0], a, b)
        }
    };
    let values = [a.addr() as u64, b.addr() as u64];
    let is_reference = black_box(is_reference);
    let start = Instant::now();
    for i in 0..N {
        heap.store_field(black_box(owner), 0, values[i & 1], is_reference);
    }
    let elapsed = start.elapsed();
    let expected = match (case, is_reference) {
        (Case::OldOwnerYoungChild, true) => 1,
        _ => 0,
    };
    assert_eq!(heap.remembered_set_len(), expected, "the case is not what its name says");
    elapsed
}

/// What CoreCLR patches into the barrier as immediates.
struct Patched {
    lo: u64,
    hi: u64,
    cards: *mut u8,
    region_generation: *mut u8,
}

#[inline(never)]
unsafe fn plain_store(_p: &Patched, slot: *mut u64, value: u64) {
    unsafe { *slot = value };
}

#[inline(never)]
unsafe fn post_grow(p: &Patched, slot: *mut u64, value: u64) {
    unsafe {
        *slot = value;
        if value < p.lo || value >= p.hi {
            return;
        }
        let card = p.cards.wrapping_add(slot as usize >> 11);
        if *card != 0xFF {
            *card = 0xFF;
        }
    }
}

#[inline(never)]
unsafe fn byte_region(p: &Patched, slot: *mut u64, value: u64) {
    unsafe {
        *slot = value;
        let owner_generation = *p.region_generation.wrapping_add(slot as usize >> 22);
        if owner_generation == 0 {
            return;
        }
        if value < p.lo || value >= p.hi {
            return;
        }
        let child_generation = *p.region_generation.wrapping_add(value as usize >> 22);
        if child_generation >= owner_generation {
            return;
        }
        let card = p.cards.wrapping_add(slot as usize >> 11);
        if *card != 0xFF {
            *card = 0xFF;
        }
    }
}

type Barrier = unsafe fn(&Patched, *mut u64, u64);

fn model(case: Case, barrier: Barrier) -> Duration {
    const REGION: usize = 1 << 22;
    // Three regions' worth, so two whole aligned regions fit: one old, one young.
    let mut arena = vec![0u64; 3 * REGION / 8];
    let base = arena.as_mut_ptr() as usize;
    let old = (base + REGION - 1) & !(REGION - 1);
    let young = old + REGION;
    let end = base + 3 * REGION;

    let first_card = base >> 11;
    let mut cards = vec![0u8; (end >> 11) - first_card + 1];
    let first_region = base >> 22;
    let mut generations = vec![2u8; (end >> 22) - first_region + 1];
    generations[(young >> 22) - first_region] = 0;
    let patched = Patched {
        lo: young as u64,
        hi: (young + REGION) as u64,
        cards: cards.as_mut_ptr().wrapping_sub(first_card),
        region_generation: generations.as_mut_ptr().wrapping_sub(first_region),
    };
    let (owner, a, b) = match case {
        Case::YoungOwner => (young + 4096, young + 8192, young + 8256),
        Case::OldOwnerOldChild => (old + 4096, old + 8192, old + 8256),
        Case::OldOwnerYoungChild => (old + 4096, young + 8192, young + 8256),
    };
    let values = [a as u64, b as u64];
    let slot = owner as *mut u64;
    let barrier = black_box(barrier);
    let start = Instant::now();
    for i in 0..N {
        unsafe { barrier(&patched, black_box(slot), values[i & 1]) };
    }
    let elapsed = start.elapsed();
    black_box(&arena);
    elapsed
}

#[test]
#[ignore = "measurement, not a gate"]
fn what_a_write_barrier_costs() {
    let cases = [
        (Case::YoungOwner, "young owner"),
        (Case::OldOwnerOldChild, "old owner, old child"),
        (Case::OldOwnerYoungChild, "old owner, young child (remembered)"),
    ];
    for (case, name) in cases {
        let mut totals = [Duration::ZERO; 9];
        for round in 0..ROUNDS {
            for k in 0..totals.len() {
                let i = (k + round) % totals.len();
                totals[i] += match i {
                    0 => real(case, 1, false),
                    1 => real(case, 1, true),
                    2 => real(case, 8, false),
                    3 => real(case, 8, true),
                    4 => real(case, 32, false),
                    5 => real(case, 32, true),
                    6 => model(case, plain_store),
                    7 => model(case, post_grow),
                    _ => model(case, byte_region),
                };
            }
        }
        let t: Vec<f64> = totals.iter().map(|&d| ns(d)).collect();
        let fast = zun_gc::fast_barrier_enabled();
        println!("-- {name} (fast barrier {})", if fast { "ON" } else { "OFF (record path)" });
        for (chunks, at) in [(1, 0), (8, 2), (32, 4)] {
            println!(
                "   Zun, {chunks:>2}-chunk nursery : store {:.2}  store+barrier {:.2}  barrier {:.2} ns",
                t[at],
                t[at + 1],
                t[at + 1] - t[at]
            );
        }
        println!(
            "   CoreCLR PostGrow64     : store {:.2}  store+barrier {:.2}  barrier {:.2} ns",
            t[6],
            t[7],
            t[7] - t[6]
        );
        println!(
            "   CoreCLR Byte_Region64  : store {:.2}  store+barrier {:.2}  barrier {:.2} ns",
            t[6],
            t[8],
            t[8] - t[6]
        );
    }
}

/// The remembered case again, but with `owners` distinct old owners stored into
/// round-robin. `owners == 1` is the single-owner loop above (a hit every
/// time); larger counts are the "initialize many objects, one store each" shape,
/// where a one-entry owner cache never hits.
fn real_owners(owners: usize, is_reference: bool) -> Duration {
    let mut heap = zun_gc::Heap::new();
    let mut roots: Vec<_> = (0..owners)
        .map(|_| heap.alloc(1, zun_gc::RuntimeKind::TypedInstance, 1))
        .collect();
    unsafe { heap.collect_young_evacuating(&mut roots, &no_refs, &mut |_| {}) };
    fill(&mut heap, 8);
    let a = heap.alloc(1, zun_gc::RuntimeKind::TypedInstance, 1);
    let b = heap.alloc(1, zun_gc::RuntimeKind::TypedInstance, 1);
    let values = [a.addr() as u64, b.addr() as u64];
    let is_reference = black_box(is_reference);
    let start = Instant::now();
    for i in 0..N {
        let owner = roots[black_box(i % owners)];
        heap.store_field(owner, 0, values[i & 1], is_reference);
    }
    let elapsed = start.elapsed();
    let expected = if is_reference { owners } else { 0 };
    assert_eq!(heap.remembered_set_len(), expected, "the case is not what its name says");
    elapsed
}

#[test]
#[ignore = "measurement, not a gate"]
fn what_a_remembered_barrier_costs_by_owner_count() {
    let counts = [1usize, 8, 64, 1024];
    let mut totals = vec![[Duration::ZERO; 2]; counts.len()];
    for _ in 0..ROUNDS {
        for (k, &owners) in counts.iter().enumerate() {
            totals[k][0] += real_owners(owners, false);
            totals[k][1] += real_owners(owners, true);
        }
    }
    let fast = zun_gc::fast_barrier_enabled();
    println!(
        "-- old owner, young child, N distinct owners round-robin (fast barrier {})",
        if fast { "ON" } else { "OFF (record path)" }
    );
    for (k, &owners) in counts.iter().enumerate() {
        let (store, both) = (ns(totals[k][0]), ns(totals[k][1]));
        println!(
            "   {owners:>5} owner(s): store {store:.2}  store+barrier {both:.2}  barrier {:.2} ns",
            both - store
        );
    }
}
