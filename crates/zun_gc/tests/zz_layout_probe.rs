//! Probe: how large is the prize in CoreCLR's object/array layout?
//!
//! CoreCLR's allocation fast path is nine instructions
//! (`src/coreclr/runtime/amd64/AllocFast.asm`, `RhpNewFast`): read the thread's
//! alloc context, read the base size from the MethodTable, compare `alloc_ptr`
//! against the limit, branch out if it does not fit, store the MethodTable
//! pointer, store the bumped pointer. No side table, no zeroing (the nursery is
//! already zero), no bookkeeping. `RhpNewArrayFast` adds
//! `align(base + componentSize * len, 8)`, and the elements live **inline**
//! after the length -- which is what lets `Object::GetSize`
//! (`vm/object.inl:33-47`) derive an object's size from the object alone, and
//! therefore what lets the collector walk the heap with no side table at all.
//!
//! Zun's `Heap::alloc` does, per object: a `free` HashMap probe, a `Record`
//! write into a side `Vec`, a `by_addr` HashMap **insert**, and a
//! `nursery_records` push. An array then gets an `ArrayStorage` in a second
//! HashMap keyed by address with its elements **out of line**, so every moving
//! collection also rebuilds that entire map (`zun_gc/src/lib.rs:984-994`).
//!
//! What this probe is for: the layout decision is a frozen-layout change, so it
//! is made against a number rather than an expectation. Model A is the **real**
//! `Heap`/`ArrayStorage`, never an imitation, so the comparison cannot be a
//! strawman in either direction. Model B is **not** a proposed implementation --
//! it traces nothing and frees nothing -- it is the floor the layout makes
//! reachable, so treat each ratio as an upper bound on the win, not a forecast.
//!
//! The three measurements are kept apart on purpose. Allocation and element
//! reads are what the layout buys. `push` is measured separately because it is
//! the operation whose policy (length growth, holes, integrity) would move to
//! `array.zun`: the layout gain and the cost of moving policy out of Rust are
//! independent decisions and must not be summarised into one number.
//!
//! Run with:
//!   cargo test --release -j 1 -p zun_gc --test zz_layout_probe -- --ignored --nocapture

use std::time::{Duration, Instant};

const ROUNDS: usize = 4;

/// Model A with the heap collecting when it asks to, which is the realistic
/// steady state: a never-collecting heap grows `records` and `by_addr` without
/// bound, and that map growth alone costs about 90 ns/object against about 35
/// when minor collections keep them small. Comparing against the
/// never-collecting number would overstate the layout win by roughly 2.5x, so
/// every ratio below is reported against this one.
fn no_refs(_rid: u32) -> std::rc::Rc<[usize]> {
    std::rc::Rc::from(Vec::new())
}

/// Model B's type record: the two fields a `MethodTable` needs for the GC to
/// size an object without consulting anything else.
struct TypeRecord {
    base_slots: usize,
    component_slots: usize,
}

/// Model B's heap: one bump arena, CoreCLR's shape.
///
/// Object: `[type_ptr][identity_hash][fields...]`
/// Array:  `[type_ptr][identity_hash][length][elements inline]`
///
/// An `Any` is a tag plus a payload, so a dense element is two slots. A hole is
/// already expressible as a value (`AnyTag::Void` with payload 1), so a dense
/// block needs no extra primitive to carry JS elisions.
struct Bump {
    chunk: Vec<u64>,
    cursor: usize,
}

impl Bump {
    fn new(slots: usize) -> Self {
        Self { chunk: vec![0u64; slots], cursor: 0 }
    }

    #[inline(always)]
    fn alloc(&mut self, ty: &TypeRecord, len: usize, hash: u64) -> *mut u64 {
        let slots = ty.base_slots + ty.component_slots * len;
        if self.cursor + slots > self.chunk.len() {
            self.cursor = 0; // the probe never collects; wrap instead
        }
        let base = unsafe { self.chunk.as_mut_ptr().add(self.cursor) };
        self.cursor += slots;
        unsafe {
            *base = ty as *const TypeRecord as u64;
            *base.add(1) = hash;
            if ty.component_slots != 0 {
                *base.add(2) = len as u64;
            }
        }
        base
    }
}

fn ns(d: Duration, n: usize) -> f64 {
    d.as_secs_f64() * 1e9 / n as f64
}

fn report(label: &str, unit: &str, a: Duration, b: Duration, n: usize) {
    let (a, b) = (ns(a, n), ns(b, n));
    println!("{label:<22} A real Heap: {a:>8.2} {unit}   B inline: {b:>6.2} {unit}   ratio {:.1}x", a / b);
}

/// Plain objects with two fields.
#[test]
#[ignore = "measurement, not a gate"]
fn plain_object_allocation() {
    const N: usize = 400_000;
    let ty = TypeRecord { base_slots: 2 + 2, component_slots: 0 };
    let (mut a, mut b) = (Duration::ZERO, Duration::ZERO);

    for round in 0..ROUNDS {
        let run_a = || {
            let mut heap = zun_gc::Heap::new();
            let start = Instant::now();
            let mut last = std::ptr::null_mut();
            for _ in 0..N {
                if heap.nursery_collection_due() {
                    unsafe { heap.collect_young_evacuating(&mut [], &no_refs, &mut |_| {}) };
                }
                last = heap.alloc(1, zun_gc::RuntimeKind::TypedInstance, 2).addr();
            }
            let e = start.elapsed();
            assert!(!last.is_null());
            e
        };
        let run_b = || {
            let mut bump = Bump::new(N * 8);
            let start = Instant::now();
            let mut last = std::ptr::null_mut();
            for i in 0..N {
                last = bump.alloc(&ty, 0, i as u64);
            }
            let e = start.elapsed();
            assert!(!last.is_null());
            e
        };
        // Alternate the order so neither model always gets the warm cache.
        if round % 2 == 0 {
            a += run_a();
            b += run_b();
        } else {
            b += run_b();
            a += run_a();
        }
    }
    report("object alloc", "ns/obj", a, b, N * ROUNDS);
}

/// Array creation and element reads: what the layout buys.
#[test]
#[ignore = "measurement, not a gate"]
fn array_creation_and_element_reads() {
    const ARRAYS: usize = 100_000;
    const ELEMENTS: usize = 8;
    let ty = TypeRecord { base_slots: 3, component_slots: 2 };
    let (mut a_alloc, mut b_alloc) = (Duration::ZERO, Duration::ZERO);
    let (mut a_read, mut b_read) = (Duration::ZERO, Duration::ZERO);

    for round in 0..ROUNDS {
        let run_a = || {
            let mut heap = zun_gc::Heap::new();
            let start = Instant::now();
            let mut objects = Vec::with_capacity(ARRAYS);
            for _ in 0..ARRAYS {
                let array = heap.alloc_array(ELEMENTS);
                for e in 0..ELEMENTS {
                    heap.array_set(array, e, zun_core::Any::float(e as f64 + 1.0));
                }
                objects.push(array);
            }
            let alloc = start.elapsed();
            let start = Instant::now();
            let mut sum = 0.0f64;
            for &array in &objects {
                let len = heap.array_len(array).unwrap_or(0);
                for e in 0..len {
                    sum += heap.array_get(array, e).and_then(|v| v.as_float()).unwrap_or(0.0);
                }
            }
            let read = start.elapsed();
            assert!(sum > 0.0, "model A read nothing");
            (alloc, read)
        };

        let run_b = || {
            let mut bump = Bump::new(ARRAYS * (3 + 2 * ELEMENTS) + 32);
            let start = Instant::now();
            let mut objects = Vec::with_capacity(ARRAYS);
            for i in 0..ARRAYS {
                let array = bump.alloc(&ty, ELEMENTS, i as u64);
                for e in 0..ELEMENTS {
                    unsafe {
                        *array.add(3 + e * 2) = zun_core::AnyTag::Float as u64;
                        *array.add(4 + e * 2) = (e as f64 + 1.0).to_bits();
                    }
                }
                objects.push(array);
            }
            let alloc = start.elapsed();
            let start = Instant::now();
            let mut sum = 0.0f64;
            for &array in &objects {
                let len = unsafe { *array.add(2) } as usize;
                for e in 0..len {
                    let tag = unsafe { *array.add(3 + e * 2) };
                    let bits = unsafe { *array.add(4 + e * 2) };
                    if tag == zun_core::AnyTag::Float as u64 {
                        sum += f64::from_bits(bits);
                    }
                }
            }
            let read = start.elapsed();
            assert!(sum > 0.0, "model B read nothing");
            (alloc, read)
        };

        if round % 2 == 0 {
            let (al, rd) = run_a();
            a_alloc += al;
            a_read += rd;
            let (al, rd) = run_b();
            b_alloc += al;
            b_read += rd;
        } else {
            let (al, rd) = run_b();
            b_alloc += al;
            b_read += rd;
            let (al, rd) = run_a();
            a_alloc += al;
            a_read += rd;
        }
    }
    // This one does NOT collect in model A. Collecting here would hold every
    // array built so far as a root, so each collection costs O(live set) and the
    // growing live set dominates the measurement (it moved 418 -> 678 ns/array,
    // which is the probe, not the layout). Read it as an upper bound.
    report("array create+fill*", "ns/arr", a_alloc, b_alloc, ARRAYS * ROUNDS);
    report("element read", "ns/elem", a_read, b_read, ARRAYS * ELEMENTS * ROUNDS);
}

/// `push`: the operation whose policy would move to `array.zun`. Model B is a
/// bare dense append into reserved capacity -- deliberately the floor, with no
/// length policy, no growth and no integrity check, so the gap here is the
/// budget that moving policy out of Rust has to fit inside.
#[test]
#[ignore = "measurement, not a gate"]
fn array_push() {
    const ARRAYS: usize = 50_000;
    const PUSHES: usize = 16;
    let ty = TypeRecord { base_slots: 3, component_slots: 2 };
    let (mut a, mut b) = (Duration::ZERO, Duration::ZERO);

    for round in 0..ROUNDS {
        let run_a = || {
            let mut heap = zun_gc::Heap::new();
            let mut arrays: Vec<zun_gc::Obj> = Vec::with_capacity(ARRAYS);
            for _ in 0..ARRAYS {
                if heap.nursery_collection_due() {
                    unsafe { heap.collect_young_evacuating(&mut arrays, &no_refs, &mut |_| {}) };
                }
                arrays.push(heap.alloc_array(0));
            }
            let start = Instant::now();
            for &array in &arrays {
                for e in 0..PUSHES {
                    heap.array_push(array, zun_core::Any::float(e as f64));
                }
            }
            start.elapsed()
        };
        let run_b = || {
            let mut bump = Bump::new(ARRAYS * (3 + 2 * PUSHES) + 32);
            let arrays: Vec<_> = (0..ARRAYS).map(|i| bump.alloc(&ty, PUSHES, i as u64)).collect();
            let start = Instant::now();
            for &array in &arrays {
                unsafe { *array.add(2) = 0 };
                for e in 0..PUSHES {
                    let len = unsafe { *array.add(2) } as usize;
                    unsafe {
                        *array.add(3 + len * 2) = zun_core::AnyTag::Float as u64;
                        *array.add(4 + len * 2) = (e as f64).to_bits();
                        *array.add(2) = len as u64 + 1;
                    }
                }
            }
            start.elapsed()
        };
        if round % 2 == 0 {
            a += run_a();
            b += run_b();
        } else {
            b += run_b();
            a += run_a();
        }
    }
    report("push", "ns/push", a, b, ARRAYS * PUSHES * ROUNDS);
}

/// Fixed-length `ArrayBuffer`: bytes inline in the object versus a `ByteBuffer`
/// in a side table keyed by address.
///
/// Bytes are not references, so this is the one case where the inline layout can
/// be measured without touching the reference graph. Model A is the real `Heap`,
/// **collecting** when it asks to (the realistic steady state; see
/// `no_refs` above). Nothing allocated here is held as a root, so collection
/// stays O(nursery), not O(live set) -- the second documented trap. Model B is
/// the floor: `[type][hash][byte_len][payload]`, no side table, no tracing.
///
/// Access is measured on a fixed working set held without collecting, because
/// what is being priced there is the lookup (one hashed probe per access before
/// the change, a header compare and a length-word load after), not allocation.
///
/// Recorded results (release, `-j 1`, 4 rounds, order alternated, two runs each;
/// "before" measured on a pristine copy of HEAD with this same probe):
///
///   before: alloc 172.6 / 190.5 ns/buf   read 2.30 / 2.46 ns/byte   write 2.58 / 2.72 ns/byte
///   after:  alloc  43.7 /  43.5 ns/buf   read 0.75 / 0.76 ns/byte   write 1.13 / 1.15 ns/byte
///   floor (model B, same runs): alloc 12-19 ns/buf, read 0.5-0.6, write 1.0-1.1
///
/// Re-measure rather than trust this once the layout changes again.
#[test]
#[ignore = "measurement, not a gate"]
fn fixed_buffer_allocation_and_byte_access() {
    const N: usize = 400_000;
    const BYTES: usize = 64;
    const WORKING_SET: usize = 2_000;
    const PASSES: usize = 200;
    // Model B's payload is counted in slots: `[type][hash][len][8 slots]`.
    let ty = TypeRecord { base_slots: 3, component_slots: 1 };
    let (mut a_alloc, mut b_alloc) = (Duration::ZERO, Duration::ZERO);
    let (mut a_read, mut b_read) = (Duration::ZERO, Duration::ZERO);
    let (mut a_write, mut b_write) = (Duration::ZERO, Duration::ZERO);

    for round in 0..ROUNDS {
        let run_a = || {
            let mut heap = zun_gc::Heap::new();
            let start = Instant::now();
            let mut last = None;
            for _ in 0..N {
                if heap.nursery_collection_due() {
                    unsafe { heap.collect_young_evacuating(&mut [], &no_refs, &mut |_| {}) };
                }
                last = Some(heap.alloc_buffer(BYTES));
            }
            let alloc = start.elapsed();
            assert!(last.is_some());

            let set: Vec<zun_gc::Obj> = (0..WORKING_SET).map(|_| heap.alloc_buffer(BYTES)).collect();
            let start = Instant::now();
            for pass in 0..PASSES {
                for &buffer in &set {
                    for i in 0..BYTES {
                        heap.buffer_set(buffer, std::hint::black_box(i), (i + pass) as u8);
                    }
                }
            }
            let write = start.elapsed();
            let start = Instant::now();
            let mut sum = 0u64;
            for _ in 0..PASSES {
                for &buffer in &set {
                    for i in 0..BYTES {
                        sum += heap.buffer_get(buffer, std::hint::black_box(i)).unwrap_or(0) as u64;
                    }
                }
            }
            let read = start.elapsed();
            assert!(sum > 0, "model A read nothing");
            (alloc, read, write)
        };
        let run_b = || {
            let mut bump = Bump::new(N * 16);
            let start = Instant::now();
            let mut last = std::ptr::null_mut();
            for i in 0..N {
                last = bump.alloc(&ty, BYTES / 8, i as u64);
            }
            let alloc = start.elapsed();
            assert!(!last.is_null());

            let mut bump = Bump::new(WORKING_SET * 16);
            let set: Vec<*mut u64> =
                (0..WORKING_SET).map(|i| bump.alloc(&ty, BYTES / 8, i as u64)).collect();
            let start = Instant::now();
            for pass in 0..PASSES {
                for &buffer in &set {
                    let len = unsafe { *buffer.add(2) } as usize * 8;
                    let payload = unsafe { buffer.add(3) } as *mut u8;
                    for i in 0..BYTES {
                        let i = std::hint::black_box(i);
                        if i < len {
                            unsafe { *payload.add(i) = (i + pass) as u8 };
                        }
                    }
                }
            }
            let write = start.elapsed();
            let start = Instant::now();
            let mut sum = 0u64;
            for _ in 0..PASSES {
                for &buffer in &set {
                    let len = unsafe { *buffer.add(2) } as usize * 8;
                    let payload = unsafe { buffer.add(3) } as *const u8;
                    for i in 0..BYTES {
                        let i = std::hint::black_box(i);
                        if i < len {
                            sum += unsafe { *payload.add(i) } as u64;
                        }
                    }
                }
            }
            let read = start.elapsed();
            assert!(sum > 0, "model B read nothing");
            (alloc, read, write)
        };
        if round % 2 == 0 {
            let (al, rd, wr) = run_a();
            a_alloc += al;
            a_read += rd;
            a_write += wr;
            let (al, rd, wr) = run_b();
            b_alloc += al;
            b_read += rd;
            b_write += wr;
        } else {
            let (al, rd, wr) = run_b();
            b_alloc += al;
            b_read += rd;
            b_write += wr;
            let (al, rd, wr) = run_a();
            a_alloc += al;
            a_read += rd;
            a_write += wr;
        }
    }
    report("buffer alloc", "ns/buf", a_alloc, b_alloc, N * ROUNDS);
    report("byte read", "ns/byte", a_read, b_read, WORKING_SET * BYTES * PASSES * ROUNDS);
    report("byte write", "ns/byte", a_write, b_write, WORKING_SET * BYTES * PASSES * ROUNDS);
}
