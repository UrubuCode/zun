//! Probe: what does a collection pay per array element, and what would a
//! tag-driven backing store pay against a static reference map?
//!
//! An inline `ArrayBuffer` payload proved the variable-size object, but a
//! buffer payload is bytes: never traced, never rewritten. An `Any` element is
//! a tag plus a payload, so a dense `Any` store is traced **by tag** -- a slot
//! is a reference only when its tag says so. CoreCLR has no such thing: a
//! GCDesc is static per type (`gc/gcinternal.h:2817-2845`, the series walk in
//! `go_through_object`), and even its repeating "array of valuetypes" form
//! (`gcinternal.h:2846-2860`, `val_serie_item` in `gc/gcdesc.h:51`) is a fixed
//! pointers/skip pattern per element, never conditional on the element's own
//! contents.
//!
//! Two things are measured.
//!
//! 1. The real heap today: an evacuating young collection over arrays that
//!    survive, as a function of the element count, so the per-element slope is
//!    separated from the per-array cost. Elements stay in their `Vec` and only
//!    the `arrays` entry is re-keyed, so today a surviving array's elements are
//!    walked but not copied.
//!
//! 2. A model of the collector's work on a surviving inline store: copy it to
//!    to-space, then visit its slots. Three visitors over the same forwarding
//!    scheme (a range compare, then the forwarding word of the target):
//!      * tag-driven over two-slot `Any` elements,
//!      * a static all-references map over one-slot elements (`object[]`),
//!      * nothing at all, for an `f64` store the kind says holds no reference.
//!    The tag-driven visitor is run over all-float, all-object and a random
//!    half-and-half mix, because its cost is a branch and the branch's
//!    predictability is the whole story.
//!
//!   cargo test --release -j 1 -p zun_gc --test zz_array_trace_probe -- --ignored --nocapture --test-threads=1

use std::hint::black_box;
use std::time::{Duration, Instant};

const ROUNDS: usize = 4;
const TAG_FLOAT: u64 = zun_core::AnyTag::Float as u64;
const TAG_OBJECT: u64 = zun_core::AnyTag::Object as u64;

fn no_refs(_rid: u32) -> std::rc::Rc<[usize]> {
    std::rc::Rc::from(Vec::new())
}

#[derive(Clone, Copy, PartialEq)]
enum Fill {
    Float,
    Object,
}

/// Time one evacuating young collection over `arrays` surviving arrays of
/// `elements` elements each.
fn real_collection(arrays: usize, elements: usize, fill: Fill) -> Duration {
    let mut heap = zun_gc::Heap::new();
    let mut roots: Vec<zun_gc::Obj> = Vec::with_capacity(arrays + 16);
    let children: Vec<zun_gc::Obj> =
        (0..16).map(|_| heap.alloc(1, zun_gc::RuntimeKind::TypedInstance, 0)).collect();
    for i in 0..arrays {
        let array = heap.alloc_array(0);
        for e in 0..elements {
            let value = match fill {
                Fill::Float => zun_core::Any::float(e as f64),
                Fill::Object => zun_core::Any::object(children[(i + e) & 15].addr() as usize),
            };
            heap.array_push(array, value);
        }
        roots.push(array);
    }
    roots.extend(children);
    let start = Instant::now();
    unsafe { heap.collect_young_evacuating(&mut roots, &no_refs, &mut |_| {}) };
    let elapsed = start.elapsed();
    assert_eq!(heap.array_len(roots[0]), Some(elements));
    elapsed
}

#[test]
#[ignore = "measurement, not a gate"]
fn what_a_surviving_array_costs_the_real_collector() {
    const ARRAYS: usize = 20_000;
    for (fill, name) in [(Fill::Float, "float elements"), (Fill::Object, "object elements")] {
        let sizes = [0usize, 16, 64, 256];
        let mut totals = [Duration::ZERO; 4];
        for round in 0..ROUNDS {
            for k in 0..sizes.len() {
                let i = (k + round) % sizes.len();
                totals[i] += real_collection(ARRAYS, sizes[i], fill);
            }
        }
        println!("-- real Heap, evacuating young collection, {ARRAYS} surviving arrays, {name}");
        let per_array = |d: Duration| d.as_secs_f64() * 1e9 / (ARRAYS * ROUNDS) as f64;
        let base = per_array(totals[0]);
        println!("   0 elements  : {base:>9.1} ns/array");
        for i in 1..sizes.len() {
            let t = per_array(totals[i]);
            println!(
                "   {:>3} elements: {t:>9.1} ns/array  -> {:.2} ns/element over the empty array",
                sizes[i],
                (t - base) / sizes[i] as f64
            );
        }
    }
}

// ---------------------------------------------------------------------------
// The model.
// ---------------------------------------------------------------------------

/// From-space targets: `[forwarding | 1][hash]`, already forwarded, as every
/// reachable young object is by the time a slot that points at it is visited.
struct Space {
    from: Vec<u64>,
    lo: u64,
    hi: u64,
    old_target: u64,
}

const TARGETS: usize = 4096;

impl Space {
    fn new() -> Self {
        let mut from = vec![0u64; TARGETS * 2];
        let lo = from.as_ptr() as u64;
        let hi = lo + (TARGETS * 16) as u64;
        for t in 0..TARGETS {
            from[t * 2] = (0x1000_0000 + t as u64 * 16) | 1;
        }
        Self { from, lo, hi, old_target: 0x7000_0000 }
    }

    fn target(&self, n: usize, young: bool) -> u64 {
        if young { self.lo + ((n % TARGETS) * 16) as u64 } else { self.old_target }
    }

    /// Relocate one reference: outside from-space it is left alone, inside it
    /// the target's forwarding word is read.
    #[inline(always)]
    unsafe fn forward(&self, slot: *mut u64) {
        unsafe {
            let value = *slot;
            if value >= self.lo && value < self.hi {
                *slot = *(value as *const u64) & !1;
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Mix {
    AllFloat,
    AllObject,
    RandomHalf,
}

fn xorshift(state: &mut u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}

struct Timed {
    copy: Duration,
    visit: Duration,
}

/// Tag-driven: two slots per element, a reference only when the tag says so.
fn any_store(space: &Space, stores: usize, elements: usize, mix: Mix, young: bool) -> Timed {
    let stride = 3 + elements * 2;
    let mut from = vec![0u64; stores * stride];
    let mut rng = 0x9E37_79B9_7F4A_7C15u64;
    for s in 0..stores {
        from[s * stride + 2] = elements as u64;
        for e in 0..elements {
            let object = match mix {
                Mix::AllFloat => false,
                Mix::AllObject => true,
                Mix::RandomHalf => xorshift(&mut rng) & 1 == 0,
            };
            let at = s * stride + 3 + e * 2;
            if object {
                from[at] = TAG_OBJECT;
                from[at + 1] = space.target(s * elements + e, young);
            } else {
                from[at] = TAG_FLOAT;
                from[at + 1] = (e as f64).to_bits();
            }
        }
    }
    let mut to = mapped(stores * stride);
    let start = Instant::now();
    for s in 0..stores {
        unsafe {
            let src = from.as_ptr().add(s * stride);
            let len = *src.add(2) as usize;
            std::ptr::copy_nonoverlapping(src, to.as_mut_ptr().add(s * stride), 3 + len * 2);
        }
    }
    let copy = start.elapsed();
    let start = Instant::now();
    for s in 0..stores {
        unsafe {
            let base = to.as_mut_ptr().add(s * stride);
            let len = *base.add(2) as usize;
            let mut slot = base.add(3);
            let end = slot.add(len * 2);
            while slot < end {
                if *slot == TAG_OBJECT {
                    space.forward(slot.add(1));
                }
                slot = slot.add(2);
            }
        }
    }
    let visit = start.elapsed();
    black_box(&to);
    Timed { copy, visit }
}

/// Static map: one slot per element, every slot a reference (null allowed).
fn ref_store(space: &Space, stores: usize, elements: usize, young: bool) -> Timed {
    let stride = 3 + elements;
    let mut from = vec![0u64; stores * stride];
    for s in 0..stores {
        from[s * stride + 2] = elements as u64;
        for e in 0..elements {
            from[s * stride + 3 + e] = space.target(s * elements + e, young);
        }
    }
    let mut to = mapped(stores * stride);
    let start = Instant::now();
    for s in 0..stores {
        unsafe {
            let src = from.as_ptr().add(s * stride);
            let len = *src.add(2) as usize;
            std::ptr::copy_nonoverlapping(src, to.as_mut_ptr().add(s * stride), 3 + len);
        }
    }
    let copy = start.elapsed();
    let start = Instant::now();
    for s in 0..stores {
        unsafe {
            let base = to.as_mut_ptr().add(s * stride);
            let len = *base.add(2) as usize;
            let mut slot = base.add(3);
            let end = slot.add(len);
            while slot < end {
                space.forward(slot);
                slot = slot.add(1);
            }
        }
    }
    let visit = start.elapsed();
    black_box(&to);
    Timed { copy, visit }
}

/// `f64` store: the kind says there is nothing to visit; it is only copied.
fn f64_store(stores: usize, elements: usize) -> Timed {
    let stride = 3 + elements;
    let mut from = vec![0u64; stores * stride];
    for s in 0..stores {
        from[s * stride + 2] = elements as u64;
        for e in 0..elements {
            from[s * stride + 3 + e] = (e as f64).to_bits();
        }
    }
    let mut to = mapped(stores * stride);
    let start = Instant::now();
    for s in 0..stores {
        unsafe {
            let src = from.as_ptr().add(s * stride);
            let len = *src.add(2) as usize;
            std::ptr::copy_nonoverlapping(src, to.as_mut_ptr().add(s * stride), 3 + len);
        }
    }
    let copy = start.elapsed();
    black_box(&to);
    Timed { copy, visit: Duration::ZERO }
}

fn trace_config(stores: usize, elements: usize) {
    let space = Space::new();
    let labels = [
        "Any store, tag-driven, all float",
        "Any store, tag-driven, all object -> young",
        "Any store, tag-driven, all object -> old",
        "Any store, tag-driven, random half -> young",
        "ref store, static map, all -> young",
        "ref store, static map, all -> old",
        "f64 store, not visited",
    ];
    let mut copy = [Duration::ZERO; 7];
    let mut visit = [Duration::ZERO; 7];
    for round in 0..ROUNDS {
        for k in 0..labels.len() {
            let i = (k + round) % labels.len();
            let t = match i {
                0 => any_store(&space, stores, elements, Mix::AllFloat, true),
                1 => any_store(&space, stores, elements, Mix::AllObject, true),
                2 => any_store(&space, stores, elements, Mix::AllObject, false),
                3 => any_store(&space, stores, elements, Mix::RandomHalf, true),
                4 => ref_store(&space, stores, elements, true),
                5 => ref_store(&space, stores, elements, false),
                _ => f64_store(stores, elements),
            };
            copy[i] += t.copy;
            visit[i] += t.visit;
        }
    }
    black_box(&space.from);
    let per = |d: Duration| d.as_secs_f64() * 1e9 / (stores * elements * ROUNDS) as f64;
    println!("-- model: {stores} surviving stores x {elements} elements");
    for i in 0..labels.len() {
        println!(
            "   {:<44} copy {:>5.2}  visit {:>5.2}  total {:>5.2} ns/element",
            labels[i],
            per(copy[i]),
            per(visit[i]),
            per(copy[i] + visit[i])
        );
    }
}

#[test]
#[ignore = "measurement, not a gate"]
fn tag_driven_tracing_against_a_static_reference_map() {
    trace_config(20_000, 16);
    trace_config(5_000, 64);
    trace_config(64, 16_384);
}

/// To-space whose pages are already mapped: `vec![0; n]` is mapped lazily, and
/// a first touch inside the timed copy charges a page fault per 4 KiB that a
/// recycled tenured chunk never pays (it more than doubled the copy figure).
fn mapped(slots: usize) -> Vec<u64> {
    let mut space = vec![0u64; slots];
    for slot in space.iter_mut().step_by(256) {
        unsafe { std::ptr::write_volatile(slot, 0) };
    }
    space
}
