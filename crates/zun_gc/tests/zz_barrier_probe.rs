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

// ---------------------------------------------------------------------------
// The production shape.
//
// The rows above call `Heap::store_field` with the heap in hand, so the Zun
// barrier is INLINED into the loop while the CoreCLR models are called: that is
// not what compiled code does. A compiled reference store is a call to
// `zun_jit_store_ref` (`zun_codegen/src/thunks/misc.rs`), which finds the heap
// through a thread-local (`with_current_heap_mut`) and then runs `store_field`.
// The thunks below are that function's body, term by term, and every one is
// called through an opaque `extern "C"` pointer, as generated code calls an
// imported symbol. Each difference substitutes one term for another that does
// real work; none deletes one:
//
//   call            = thunk_plain      - the same store inline
//   barrier         = thunk_heap_arg   - thunk_plain
//   TLS read        = thunk_tls_direct - thunk_heap_arg
//   closure wrapper = thunk_production - thunk_tls_direct
//
// The last term exists because `with_current_heap_mut` is not inlined into the
// thunk in the shipped binary (read from its disassembly: 877 out-of-line
// instances, one per thunk). `thunk_tls_number` shows the same wrapper when
// nothing waits on the heap pointer, which is why the terms are measured by
// substitution and not summed from separate rows.
//
// What this cannot see is the caller's side of the call in generated code
// (caller-saved values spilled around it), which is on top of every row.

type Thunk = extern "C" fn(i64, i64, i64) -> i32;

/// The call and the store, nothing else.
#[inline(never)]
extern "C" fn thunk_plain(address: i64, slot: i64, value: i64) -> i32 {
    if slot < 0 {
        return 0;
    }
    let owner = unsafe { zun_gc::Obj::from_addr(address as *mut u64) };
    owner.set_field(slot as usize, value as u64);
    1
}

/// The thunk with the thread-local lookup but a non-reference store.
#[inline(never)]
extern "C" fn thunk_tls_number(address: i64, slot: i64, value: i64) -> i32 {
    if slot < 0 {
        return 0;
    }
    let owner = unsafe { zun_gc::Obj::from_addr(address as *mut u64) };
    zun_gc::with_current_heap_mut(|heap| {
        heap.store_field(owner, slot as usize, value as u64, false);
        1
    })
}

/// `zun_jit_store_ref`, verbatim.
#[inline(never)]
extern "C" fn thunk_production(address: i64, slot: i64, value: i64) -> i32 {
    if slot < 0 {
        return 0;
    }
    let owner = unsafe { zun_gc::Obj::from_addr(address as *mut u64) };
    zun_gc::with_current_heap_mut(|heap| {
        heap.store_field(owner, slot as usize, value as u64, true);
        1
    })
}

/// The same store with the heap passed in, as a context register would.
#[inline(never)]
extern "C" fn thunk_heap_arg(heap: *mut zun_gc::Heap, address: i64, slot: i64, value: i64) -> i32 {
    if slot < 0 {
        return 0;
    }
    let owner = unsafe { zun_gc::Obj::from_addr(address as *mut u64) };
    unsafe { &mut *heap }.store_field(owner, slot as usize, value as u64, true);
    1
}

/// The production store with the thread-local read written out, instead of a
/// closure handed to `with_current_heap_mut`. In the shipped binary that
/// generic is NOT inlined into the thunk (a second call, the three arguments
/// passed through the stack, five registers saved): this row is what the same
/// thread-local costs without that wrapper.
#[inline(never)]
extern "C" fn thunk_tls_direct(address: i64, slot: i64, value: i64) -> i32 {
    if slot < 0 {
        return 0;
    }
    let owner = unsafe { zun_gc::Obj::from_addr(address as *mut u64) };
    let Some(heap) = zun_gc::current_heap_ptr() else {
        return 0;
    };
    unsafe { &mut *heap }.store_field(owner, slot as usize, value as u64, true);
    1
}

/// `zun_jit_store_ref` as it is written now: the cases the two addresses
/// settle, with nothing called except in tail position, so the fast path needs
/// no frame, no unwind state and no saved registers. `thunk_production` above
/// is the form it replaced and is what its general continuation still runs.
#[inline(never)]
extern "C" fn thunk_call_free(address: i64, slot: i64, value: i64) -> i32 {
    if slot < 0 {
        return 0;
    }
    let Some(heap) = zun_gc::current_heap_ptr() else {
        return thunk_general(address, slot, value);
    };
    let owner = unsafe { zun_gc::Obj::from_addr(address as *mut u64) };
    match unsafe { &*heap }.barrier_need(owner, value as u64) {
        zun_gc::BarrierNeed::Nothing => {
            owner.set_field(slot as usize, value as u64);
            1
        }
        zun_gc::BarrierNeed::RememberOwner => {
            owner.set_field(slot as usize, value as u64);
            thunk_remember(heap, address)
        }
        zun_gc::BarrierNeed::Unknown => thunk_general(address, slot, value),
    }
}

/// The call-free thunk with the barrier taken out: the thread-local read and
/// the store, nothing else. What is left between this row and
/// `thunk_call_free` is the gate and the two address tests, which is the most
/// a cheaper gate could still save; between this row and `thunk_plain` is the
/// thread-local read, which only a heap pointer in a register would remove.
#[inline(never)]
extern "C" fn thunk_call_free_no_barrier(address: i64, slot: i64, value: i64) -> i32 {
    if slot < 0 {
        return 0;
    }
    let Some(heap) = zun_gc::current_heap_ptr() else {
        return thunk_general(address, slot, value);
    };
    black_box(heap);
    let owner = unsafe { zun_gc::Obj::from_addr(address as *mut u64) };
    owner.set_field(slot as usize, value as u64);
    1
}

#[inline(never)]
extern "C" fn thunk_remember(heap: *mut zun_gc::Heap, address: i64) -> i32 {
    let owner = unsafe { zun_gc::Obj::from_addr(address as *mut u64) };
    unsafe { &mut *heap }.remember_old_owner(owner);
    1
}

#[cold]
#[inline(never)]
extern "C" fn thunk_general(address: i64, slot: i64, value: i64) -> i32 {
    let owner = unsafe { zun_gc::Obj::from_addr(address as *mut u64) };
    zun_gc::with_current_heap_mut(|heap| {
        heap.store_field(owner, slot as usize, value as u64, true);
        1
    })
}

#[derive(Clone, Copy, PartialEq)]
enum Shape {
    CallFree,
    CallFreeNoBarrier,
    InlineStore,
    InlineBarrier,
    Plain,
    TlsNumber,
    Production,
    TlsDirect,
    HeapArg,
}

fn setup(case: Case, chunks: usize) -> (Box<zun_gc::Heap>, zun_gc::Obj, [u64; 2]) {
    let mut heap = Box::new(zun_gc::Heap::new());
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
    (heap, owner, [a.addr() as u64, b.addr() as u64])
}

fn through(case: Case, shape: Shape) -> Duration {
    let (mut heap, owner, values) = setup(case, 8);
    let heap_ptr: *mut zun_gc::Heap = &mut *heap;
    let scope = unsafe { zun_gc::HeapScope::enter(heap_ptr) };
    let address = owner.addr() as i64;
    let start = Instant::now();
    match shape {
        Shape::InlineStore => {
            for i in 0..N {
                black_box(owner).set_field(0, values[i & 1]);
            }
        }
        Shape::InlineBarrier => {
            let heap = unsafe { &mut *heap_ptr };
            for i in 0..N {
                heap.store_field(black_box(owner), 0, values[i & 1], true);
            }
        }
        Shape::HeapArg => {
            let thunk = black_box(
                thunk_heap_arg as extern "C" fn(*mut zun_gc::Heap, i64, i64, i64) -> i32,
            );
            for i in 0..N {
                thunk(heap_ptr, black_box(address), 0, values[i & 1] as i64);
            }
        }
        Shape::Plain
        | Shape::TlsNumber
        | Shape::Production
        | Shape::TlsDirect
        | Shape::CallFree
        | Shape::CallFreeNoBarrier => {
            let thunk: Thunk = black_box(match shape {
                Shape::Plain => thunk_plain,
                Shape::CallFree => thunk_call_free,
                Shape::CallFreeNoBarrier => thunk_call_free_no_barrier,
                Shape::TlsNumber => thunk_tls_number,
                Shape::TlsDirect => thunk_tls_direct,
                _ => thunk_production,
            });
            for i in 0..N {
                thunk(black_box(address), 0, values[i & 1] as i64);
            }
        }
    }
    let elapsed = start.elapsed();
    drop(scope);
    let barriered = matches!(
        shape,
        Shape::InlineBarrier
            | Shape::Production
            | Shape::TlsDirect
            | Shape::HeapArg
            | Shape::CallFree
    );
    let expected = usize::from(barriered && case == Case::OldOwnerYoungChild);
    assert_eq!(heap.remembered_set_len(), expected, "the case is not what its name says");
    elapsed
}

#[inline(never)]
unsafe fn bit_region(p: &Patched, slot: *mut u64, value: u64) {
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
        // One card BIT per 256 bytes, set with a locked `or` only when clear
        // (`JIT_WriteBarrier_Bit_Region64`, lines 301-314).
        let card = p.cards.wrapping_add(slot as usize >> 11);
        let bit = 1u8 << ((slot as usize >> 8) & 7);
        if *card & bit == 0 {
            (*card.cast::<std::sync::atomic::AtomicU8>())
                .fetch_or(bit, std::sync::atomic::Ordering::SeqCst);
        }
    }
}

#[test]
#[ignore = "measurement, not a gate"]
fn what_a_reference_store_costs_through_the_thunk() {
    let cases = [
        (Case::YoungOwner, "young owner"),
        (Case::OldOwnerOldChild, "old owner, old child"),
        (Case::OldOwnerYoungChild, "old owner, young child (remembered)"),
    ];
    for (case, name) in cases {
        let mut totals = [Duration::ZERO; 12];
        for round in 0..ROUNDS {
            for k in 0..totals.len() {
                let i = (k + round) % totals.len();
                totals[i] += match i {
                    0 => through(case, Shape::InlineStore),
                    1 => through(case, Shape::InlineBarrier),
                    2 => through(case, Shape::Plain),
                    3 => through(case, Shape::TlsNumber),
                    4 => through(case, Shape::Production),
                    5 => through(case, Shape::HeapArg),
                    6 => model(case, plain_store),
                    7 => model(case, byte_region),
                    8 => model(case, bit_region),
                    9 => through(case, Shape::TlsDirect),
                    10 => through(case, Shape::CallFree),
                    _ => through(case, Shape::CallFreeNoBarrier),
                };
            }
        }
        let t: Vec<f64> = totals.iter().map(|&d| ns(d)).collect();
        let fast = zun_gc::fast_barrier_enabled();
        println!("-- {name} (fast barrier {})", if fast { "ON" } else { "OFF (record path)" });
        println!("   inline store                         {:.2} ns", t[0]);
        println!("   inline store + barrier (probe shape) {:.2} ns", t[1]);
        println!("   thunk: store                         {:.2} ns", t[2]);
        println!("   thunk: TLS + store                   {:.2} ns", t[3]);
        println!("   thunk: TLS + store + barrier (closure form, PROD until the call-free thunk) {:.2} ns", t[4]);
        println!("   thunk: call-free fast path (PROD)    {:.2} ns", t[10]);
        println!("   thunk: call-free, TLS + store only   {:.2} ns", t[11]);
        println!(
            "   => left in PROD over a bare call+store {:.2}: TLS read {:.2}, gate and address tests {:.2}",
            t[10] - t[2],
            t[11] - t[2],
            t[10] - t[11],
        );
        println!("   thunk: TLS read inline + store+barrier {:.2} ns", t[9]);
        println!("   thunk: heap argument + store+barrier {:.2} ns", t[5]);
        println!("   CoreCLR helper: store                {:.2} ns", t[6]);
        println!("   CoreCLR helper: Byte_Region64        {:.2} ns", t[7]);
        println!("   CoreCLR helper: Bit_Region64         {:.2} ns", t[8]);
        println!(
            "   => call {:.2}   TLS read {:.2}   closure wrapper {:.2}   barrier in a thunk {:.2}   CoreCLR barrier {:.2}",
            t[2] - t[0],
            t[9] - t[5],
            t[4] - t[9],
            t[5] - t[2],
            t[8] - t[6],
        );
    }
}

// ---------------------------------------------------------------------------
// The remembered case as the live set grows, against two structures that do
// not hash: CoreCLR's card bit, and a remembered bit in the owner's own header
// with a plain list beside it. The second needs no object enumeration by
// address, because the list still names owners exactly; it is modelled here on
// a flat arena of 4-slot objects whose word 0 is the header.

const HEADER_OLD: u64 = 1 << 63;
const HEADER_REMEMBERED: u64 = 1 << 62;

#[inline(never)]
unsafe fn header_bits(log: &mut Vec<usize>, owner: *mut u64, slot: usize, value: u64) {
    unsafe {
        *owner.add(2 + slot) = value;
        let header = *owner;
        // A young owner, or an old one already on the list: nothing to do.
        if header & (HEADER_OLD | HEADER_REMEMBERED) != HEADER_OLD {
            return;
        }
        if value == 0 || *(value as *const u64) & HEADER_OLD != 0 {
            return;
        }
        *owner = header | HEADER_REMEMBERED;
        log.push(owner as usize);
    }
}

/// `owners` old 32-byte objects stored into round-robin, the child young.
/// Returns (plain store, Bit_Region64, header bit + list).
fn model_owners(owners: usize) -> [Duration; 3] {
    const REGION: usize = 1 << 22;
    assert!(owners * 32 <= REGION - 8192);
    let mut arena = vec![0u64; 3 * REGION / 8];
    let base = arena.as_mut_ptr() as usize;
    let old = (base + REGION - 1) & !(REGION - 1);
    let young = old + REGION;
    let end = base + 3 * REGION;
    let first_card = base >> 11;
    let first_region = base >> 22;
    let values = [(young + 8192) as u64, (young + 8256) as u64];
    let mut out = [Duration::ZERO; 3];
    for (which, slot_out) in out.iter_mut().enumerate() {
        let mut cards = vec![0u8; (end >> 11) - first_card + 1];
        let mut generations = vec![2u8; (end >> 22) - first_region + 1];
        generations[(young >> 22) - first_region] = 0;
        let patched = Patched {
            lo: young as u64,
            hi: (young + REGION) as u64,
            cards: cards.as_mut_ptr().wrapping_sub(first_card),
            region_generation: generations.as_mut_ptr().wrapping_sub(first_region),
        };
        for i in 0..owners {
            unsafe { *((old + i * 32) as *mut u64) = HEADER_OLD | 1 };
        }
        let mut log: Vec<usize> = Vec::new();
        let barrier: Barrier = black_box(if which == 0 { plain_store } else { bit_region });
        let headers = black_box(
            header_bits as unsafe fn(&mut Vec<usize>, *mut u64, usize, u64),
        );
        let start = Instant::now();
        for i in 0..N {
            let owner = old + black_box(i % owners) * 32;
            if which == 2 {
                unsafe { headers(&mut log, owner as *mut u64, 0, values[i & 1]) };
            } else {
                unsafe { barrier(&patched, (owner + 16) as *mut u64, values[i & 1]) };
            }
        }
        *slot_out = start.elapsed();
        if which == 2 {
            assert_eq!(log.len(), owners, "every owner is listed exactly once");
        }
        black_box((&cards, &generations));
    }
    black_box(&arena);
    out
}

#[test]
#[ignore = "measurement, not a gate"]
fn what_a_remembered_barrier_costs_as_the_live_set_grows() {
    let counts = [1usize, 1024, 65_536];
    let mut real = vec![[Duration::ZERO; 2]; counts.len()];
    let mut models = vec![[Duration::ZERO; 3]; counts.len()];
    for _ in 0..ROUNDS {
        for (k, &owners) in counts.iter().enumerate() {
            real[k][0] += real_owners(owners, false);
            real[k][1] += real_owners(owners, true);
            for (total, run) in models[k].iter_mut().zip(model_owners(owners)) {
                *total += run;
            }
        }
    }
    let fast = zun_gc::fast_barrier_enabled();
    println!(
        "-- old owner, young child, N distinct owners round-robin (fast barrier {})",
        if fast { "ON" } else { "OFF (record path)" }
    );
    for (k, &owners) in counts.iter().enumerate() {
        let (store, both) = (ns(real[k][0]), ns(real[k][1]));
        let m: Vec<f64> = models[k].iter().map(|&d| ns(d)).collect();
        println!(
            "   {owners:>6} owner(s): Zun HashSet (inline) {:.2}   Bit_Region64 (called) {:.2}   \
             header bit + list (called) {:.2} ns   [stores: {store:.2} / {:.2}]",
            both - store,
            m[1] - m[0],
            m[2] - m[0],
            m[0]
        );
    }
}
