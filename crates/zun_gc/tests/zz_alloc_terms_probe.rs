//! Probe: which term keeps buffer allocation 3x above the floor?
//!
//! `zz_layout_probe` measures the ends: a real `Heap` buffer allocation costs
//! about 44 ns and a bare CoreCLR-shaped bump about 14. This separates the
//! middle, because the gap is bookkeeping every object pays and guessing which
//! part dominates has been wrong twice in this work (the array-element
//! decomposition turned out to be 2.3 ns of hash in 19.3, and a thread-local
//! I was sure about measured 0.014 ns).
//!
//! A buffer is already self-sizing: its kind is in the header word and its
//! length in slot 2, so `Record::field_count`/`payload_slots` are redundant
//! *for a buffer today*. What a buffer still pays is the generic machinery:
//!
//!   T0  bump + header stores                      the floor
//!   T1  + `free` probe (HashMap<usize, Vec<usize>>)
//!   T2  + `Record` build and `records` push
//!   T3  + `by_addr` insert (HashMap<usize, usize>)
//!   T4  + `nursery_records` push
//!
//! T4 is the real `Heap`'s per-allocation work, so T4 should land near the 44 ns
//! `zz_layout_probe` reports; if it does not, this model is missing something
//! and the terms below cannot be trusted.
//!
//! Both maps use the heap's own `FastHasher` (multiply-rotate, not SipHash), so
//! no term is inflated by a hasher the heap does not use.
//!
//! Run with:
//!   cargo test --release -j 1 -p zun_gc --test zz_alloc_terms_probe -- --ignored --nocapture

use std::collections::HashMap;
use std::hash::BuildHasherDefault;
use std::hint::black_box;
use std::time::{Duration, Instant};

/// Same scheme as `zun_gc::fast_hash`, duplicated because it is `pub` only
/// inside the crate. Keeping it identical is the point: a different hasher
/// would price a term the heap does not pay.
#[derive(Default, Clone, Copy)]
struct FastHasher {
    hash: u64,
}

const SEED: u64 = 0xf135_7aea_2e62_a9c5;

impl std::hash::Hasher for FastHasher {
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.hash = (self.hash.wrapping_add(b as u64)).wrapping_mul(SEED);
        }
    }
    #[inline]
    fn write_usize(&mut self, value: usize) {
        self.hash = (self.hash.wrapping_add(value as u64)).wrapping_mul(SEED);
    }
    #[inline]
    fn finish(&self) -> u64 {
        self.hash.rotate_left(20)
    }
}

type FastMap<K, V> = HashMap<K, V, BuildHasherDefault<FastHasher>>;

#[derive(Debug)]
struct Record {
    addr: *mut u64,
    field_count: usize,
    payload_slots: usize,
    alive: bool,
    marked: bool,
    generation: u8,
}

const BUFFERS: usize = 300_000;
/// 64 payload bytes = 8 slots, plus header and length word.
const PAYLOAD_SLOTS: usize = 8;
const TOTAL: usize = 2 + 1 + PAYLOAD_SLOTS;
const ROUNDS: usize = 4;

struct Arena {
    chunk: Vec<u64>,
    cursor: usize,
}

impl Arena {
    fn new() -> Self {
        Self { chunk: vec![0u64; BUFFERS * TOTAL + 64], cursor: 0 }
    }

    #[inline(always)]
    fn bump(&mut self, hash: u64) -> *mut u64 {
        if self.cursor + TOTAL > self.chunk.len() {
            self.cursor = 0;
        }
        let base = unsafe { self.chunk.as_mut_ptr().add(self.cursor) };
        self.cursor += TOTAL;
        unsafe {
            *base = 0x8000_0003;
            *base.add(1) = hash;
            *base.add(2) = (PAYLOAD_SLOTS * 8) as u64;
        }
        base
    }
}

fn ns(d: Duration, n: usize) -> f64 {
    d.as_secs_f64() * 1e9 / n as f64
}

/// `terms` selects how much of the bookkeeping to do, 0..=4.
fn run(terms: u8, cadence: usize) -> Duration {
    let mut arena = Arena::new();
    let mut free: FastMap<usize, Vec<usize>> = FastMap::default();
    let mut by_addr: FastMap<usize, usize> = FastMap::default();
    let mut records: Vec<Record> = Vec::new();
    let mut nursery: Vec<usize> = Vec::new();

    let start = Instant::now();
    for i in 0..BUFFERS {
        // The live set must stay bounded, or every term above the floor is
        // charged for unbounded map growth instead of its own work. `zz_alloc_probe`
        // measures the real heap collecting once per ~1024 objects, so clear at
        // that cadence. Without this the model overshot the real 44 ns by 20,
        // and `by_addr` looked like 37 ns of the gap.
        if cadence != 0 && i % cadence == 0 {
            free.clear();
            by_addr.clear();
            records.clear();
            nursery.clear();
        }
        if terms >= 1 {
            // The real heap probes the free list on every allocation, before
            // falling through to the bump.
            if let Some(idx) = free.get_mut(&TOTAL).and_then(Vec::pop) {
                black_box(idx);
            }
        }
        let base = arena.bump(i as u64);
        if terms >= 2 {
            records.push(Record {
                addr: base,
                field_count: 0,
                payload_slots: PAYLOAD_SLOTS,
                alive: true,
                marked: false,
                generation: 0,
            });
        }
        let idx = records.len().saturating_sub(1);
        if terms >= 3 {
            by_addr.insert(base as usize, idx);
        }
        if terms >= 4 {
            nursery.push(idx);
        }
        black_box(base);
    }
    let elapsed = start.elapsed();
    black_box((&free, &by_addr, &records, &nursery));
    elapsed
}

#[test]
#[ignore = "measurement, not a gate"]
fn which_term_costs_what() {
  for cadence in [0usize, 65536, 4096, 1024] {
    println!("
--- live set cleared every {} allocations ---", if cadence == 0 { "never".to_string() } else { cadence.to_string() });
    let mut totals = [Duration::ZERO; 5];
    // Sweep the terms in both directions each round, so a term is not charged
    // for the cache state the previous one left.
    for round in 0..ROUNDS {
        if round % 2 == 0 {
            for t in 0..=4u8 {
                totals[t as usize] += run(t, cadence);
            }
        } else {
            for t in (0..=4u8).rev() {
                totals[t as usize] += run(t, cadence);
            }
        }
    }

    let per = |t: usize| ns(totals[t], BUFFERS * ROUNDS);
    let names = [
        "T0 bump + header stores (floor)",
        "T1 + free-list probe",
        "T2 + Record build and push",
        "T3 + by_addr insert",
        "T4 + nursery_records push",
    ];
    let mut previous = 0.0;
    for t in 0..5 {
        let total = per(t);
        let delta = if t == 0 { total } else { total - previous };
        println!("{:<34}: {total:>6.2} ns   (+{delta:.2})", names[t]);
        previous = total;
    }
    println!();
  }
    println!();
    println!("The real heap, collecting, measures ~44 ns per buffer allocation.");
    println!("These regimes bracket it rather than reproducing it: the bookkeeping");
    println!("cost is not a fixed per-object term, it is set by how large the maps");
    println!("are allowed to grow, and collection is what keeps them small.");
}
