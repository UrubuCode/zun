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

// ---------------------------------------------------------------------------
// Model C: the honest floor for a growable array.
//
// Model B above is `ArrayBase`: elements inline in the array object, which a
// JS array cannot be because it grows. Model C is `List<T>`
// (`System/Collections/Generic/List.cs:25-26`, `Add` at 196-210): a header
// that carries `length` and a reference to a separate backing store that
// carries its own capacity. It pays everything a real implementation pays and
// model B does not:
//
//   * the dependent load header -> store on every access,
//   * a mode check (dense/extensible versus the `ArrayStorage` fallback, which
//     is also where a frozen or sealed array lands, so it doubles as the
//     integrity check),
//   * a bounds check per indexed access and a capacity check per push,
//   * real growth (4, then doubling, `List.cs:488-492`) with the copy,
//   * a generational write barrier on a reference store, in CoreCLR's shape
//     (`vm/amd64/JitHelpers_FastWriteBarriers.asm:90-150`, `PostGrow64`):
//     two bounds compares on the child, then a card byte compare/store.
//
// Header loads are `read_volatile` in the "reload" variants: Cranelift does
// not hoist loads out of loops, so a Tier 1 loop over `a[i]` reloads the store
// pointer and the length on every iteration. The "hoisted" variants are what
// an IL-level loop optimisation would additionally buy, not what lowering the
// layout alone delivers. The two are reported apart for that reason.
//
// The typed variant stores bare `f64` (one slot, no tag); a hole is a reserved
// NaN payload, checked on every read.
// ---------------------------------------------------------------------------

const HDR_LEN: usize = 2;
const HDR_STORE: usize = 3;
const HDR_MODE: usize = 4;
const HDR_SLOTS: usize = 5;
const STORE_CAP: usize = 2;
const STORE_ELEMS: usize = 3;
const MODE_ANY: u64 = 0;
const MODE_F64: u64 = 1;
const TAG_FLOAT: u64 = zun_core::AnyTag::Float as u64;
const TAG_OBJECT: u64 = zun_core::AnyTag::Object as u64;
/// A quiet NaN no arithmetic produces: the hole sentinel of an `f64` store.
const HOLE_BITS: u64 = 0x7FF8_DEAD_0000_0001;

static EMPTY_STORE: [u64; STORE_ELEMS] = [0; STORE_ELEMS];

/// A bump arena whose pages are already mapped. `vec![0; n]` is lazily mapped,
/// so a model that first-touches its arena inside the timed region is charged
/// a page fault per 4 KiB -- which a recycled nursery never pays, and which
/// made an accumulating array look slower in the model than in the real heap.
fn touched(slots: usize) -> Bump {
    let mut bump = Bump::new(slots);
    for slot in bump.chunk.iter_mut().step_by(256) {
        unsafe { std::ptr::write_volatile(slot, 0) };
    }
    bump
}

#[inline(always)]
unsafe fn vload(p: *const u64) -> u64 {
    unsafe { std::ptr::read_volatile(p) }
}

#[cold]
#[inline(never)]
fn slow_path() -> ! {
    panic!("the probe never leaves the dense fast path");
}

/// CoreCLR's card-marking barrier, transliterated from `PostGrow64`.
struct Cards {
    _table: Vec<u8>,
    biased: *mut u8,
    lo: u64,
    hi: u64,
}

impl Cards {
    /// Every address in the arena is "ephemeral", so every reference store
    /// takes the long path through the card compare: the barrier's worst
    /// steady-state case (the card is already dirty after the first store).
    fn covering(bump: &Bump) -> Self {
        let lo = bump.chunk.as_ptr() as usize;
        let hi = lo + bump.chunk.len() * 8;
        let first = lo >> 11;
        let mut table = vec![0u8; (hi >> 11) - first + 1];
        let biased = table.as_mut_ptr().wrapping_sub(first);
        Self { _table: table, biased, lo: lo as u64, hi: hi as u64 }
    }

    #[inline(always)]
    unsafe fn store_inline(&self, slot: *mut u64, child: u64) {
        unsafe {
            *slot = child;
            if child < self.lo || child >= self.hi {
                return;
            }
            let card = self.biased.wrapping_add(slot as usize >> 11);
            if *card != 0xFF {
                *card = 0xFF;
            }
        }
    }

    /// The barrier as CoreCLR ships it: an out-of-line helper the JIT calls.
    #[inline(never)]
    unsafe fn store_call(&self, slot: *mut u64, child: u64) {
        unsafe { self.store_inline(slot, child) }
    }
}

struct Dense {
    bump: Bump,
    header: TypeRecord,
    store: TypeRecord,
    stride: usize,
    mode: u64,
}

impl Dense {
    fn new(slots: usize, mode: u64) -> Self {
        let stride = if mode == MODE_F64 { 1 } else { 2 };
        Self {
            bump: touched(slots),
            header: TypeRecord { base_slots: HDR_SLOTS, component_slots: 0 },
            store: TypeRecord { base_slots: STORE_ELEMS, component_slots: stride },
            stride,
            mode,
        }
    }

    fn array(&mut self, capacity: usize) -> *mut u64 {
        let hdr = self.bump.alloc(&self.header, 0, 1);
        let store = if capacity == 0 {
            EMPTY_STORE.as_ptr() as *mut u64
        } else {
            self.bump.alloc(&self.store, capacity, 2)
        };
        unsafe {
            *hdr.add(HDR_LEN) = 0;
            *hdr.add(HDR_STORE) = store as u64;
            *hdr.add(HDR_MODE) = self.mode;
        }
        hdr
    }

    #[cold]
    #[inline(never)]
    unsafe fn grow(&mut self, hdr: *mut u64, len: usize) -> *mut u64 {
        unsafe {
            let old = *hdr.add(HDR_STORE) as *mut u64;
            let cap = *old.add(STORE_CAP) as usize;
            let new_cap = if cap == 0 { 4 } else { cap * 2 };
            let new = self.bump.alloc(&self.store, new_cap, 2);
            std::ptr::copy_nonoverlapping(
                old.add(STORE_ELEMS),
                new.add(STORE_ELEMS),
                len * self.stride,
            );
            *hdr.add(HDR_STORE) = new as u64;
            new
        }
    }

    /// The checks every push shares: mode, length, store, capacity.
    #[inline(always)]
    unsafe fn push_slot(&mut self, hdr: *mut u64, mode: u64) -> *mut u64 {
        unsafe {
            if vload(hdr.add(HDR_MODE)) != mode {
                slow_path();
            }
            let len = vload(hdr.add(HDR_LEN)) as usize;
            let mut store = vload(hdr.add(HDR_STORE)) as *mut u64;
            if len >= *store.add(STORE_CAP) as usize {
                store = self.grow(hdr, len);
            }
            *hdr.add(HDR_LEN) = len as u64 + 1;
            store.add(STORE_ELEMS + len * self.stride)
        }
    }

    #[inline(always)]
    unsafe fn push_any(&mut self, hdr: *mut u64, tag: u64, payload: u64) {
        unsafe {
            let slot = self.push_slot(hdr, MODE_ANY);
            *slot = tag;
            *slot.add(1) = payload;
        }
    }

    #[inline(always)]
    unsafe fn push_ref(&mut self, hdr: *mut u64, child: u64, cards: &Cards, call: bool) {
        unsafe {
            let slot = self.push_slot(hdr, MODE_ANY);
            *slot = TAG_OBJECT;
            if call {
                cards.store_call(slot.add(1), child);
            } else {
                cards.store_inline(slot.add(1), child);
            }
        }
    }

    #[inline(always)]
    unsafe fn push_f64(&mut self, hdr: *mut u64, value: f64) {
        unsafe {
            let slot = self.push_slot(hdr, MODE_F64);
            *slot = value.to_bits();
        }
    }
}

/// The element slot for an indexed access, reloading the header each time.
#[inline(always)]
unsafe fn element_slot(hdr: *mut u64, index: usize, mode: u64, stride: usize) -> *mut u64 {
    unsafe {
        if vload(hdr.add(HDR_MODE)) != mode {
            slow_path();
        }
        let store = vload(hdr.add(HDR_STORE)) as *mut u64;
        if index >= vload(hdr.add(HDR_LEN)) as usize {
            slow_path();
        }
        store.add(STORE_ELEMS + index * stride)
    }
}

/// Runs every variant once per round, rotating which goes first, and prints
/// one line per variant.
fn run_variants(title: &str, unit: &str, n: usize, variants: &mut [(&str, &mut dyn FnMut() -> Duration)]) {
    let mut totals = vec![Duration::ZERO; variants.len()];
    for round in 0..ROUNDS {
        for k in 0..variants.len() {
            let i = (k + round) % variants.len();
            totals[i] += (variants[i].1)();
        }
    }
    println!("-- {title}");
    for (i, (label, _)) in variants.iter().enumerate() {
        println!("   {label:<46} {:>7.2} {unit}", ns(totals[i], n * ROUNDS));
    }
}

fn real_arrays(heap: &mut zun_gc::Heap, arrays: usize, elements: usize) -> Vec<zun_gc::Obj> {
    (0..arrays)
        .map(|_| {
            let array = heap.alloc_array(0);
            for e in 0..elements {
                heap.array_push(array, zun_core::Any::float(e as f64 + 1.0));
            }
            array
        })
        .collect()
}

/// Model C arrays built by `push`, so a store that grew sits away from its
/// header exactly as it would in a program. `presize` reserves instead, for
/// the one configuration whose growth garbage would not fit the arena.
fn dense_arrays(arrays: usize, elements: usize, mode: u64, presize: bool) -> (Dense, Vec<*mut u64>) {
    let stride = if mode == MODE_F64 { 1 } else { 2 };
    let per = HDR_SLOTS + if presize { STORE_ELEMS + elements * stride } else { 4 * (STORE_ELEMS + elements * stride) + 64 };
    let mut dense = Dense::new(arrays * per + 64, mode);
    let list = (0..arrays)
        .map(|_| {
            let hdr = dense.array(if presize { elements } else { 0 });
            for e in 0..elements {
                unsafe {
                    if mode == MODE_F64 {
                        dense.push_f64(hdr, e as f64 + 1.0);
                    } else {
                        dense.push_any(hdr, TAG_FLOAT, (e as f64 + 1.0).to_bits());
                    }
                }
            }
            hdr
        })
        .collect();
    (dense, list)
}

fn read_config(title: &str, arrays: usize, elements: usize, passes: usize, presize: bool) {
    let n = arrays * elements * passes;
    let expected = (passes * arrays) as f64 * (elements * (elements + 1) / 2) as f64;

    let mut a = || {
        let mut heap = zun_gc::Heap::new();
        let list = real_arrays(&mut heap, arrays, elements);
        let start = Instant::now();
        let mut sum = 0.0f64;
        for _ in 0..passes {
            for &array in &list {
                let len = heap.array_len(array).unwrap_or(0);
                for e in 0..len {
                    sum += heap.array_get(array, e).and_then(|v| v.as_float()).unwrap_or(0.0);
                }
            }
        }
        let e = start.elapsed();
        assert_eq!(sum, expected);
        e
    };
    let mut b = || {
        let ty = TypeRecord { base_slots: 3, component_slots: 2 };
        let mut bump = touched(arrays * (3 + 2 * elements) + 32);
        let list: Vec<*mut u64> = (0..arrays)
            .map(|i| {
                let array = bump.alloc(&ty, elements, i as u64);
                for e in 0..elements {
                    unsafe {
                        *array.add(3 + e * 2) = TAG_FLOAT;
                        *array.add(4 + e * 2) = (e as f64 + 1.0).to_bits();
                    }
                }
                array
            })
            .collect();
        let start = Instant::now();
        let mut sum = 0.0f64;
        for _ in 0..passes {
            for &array in &list {
                let len = unsafe { *array.add(2) } as usize;
                for e in 0..len {
                    let tag = unsafe { *array.add(3 + e * 2) };
                    let bits = unsafe { *array.add(4 + e * 2) };
                    if tag == TAG_FLOAT {
                        sum += f64::from_bits(bits);
                    }
                }
            }
        }
        let e = start.elapsed();
        assert_eq!(sum, expected);
        e
    };
    let mut c_any = || {
        let (_dense, list) = dense_arrays(arrays, elements, MODE_ANY, presize);
        let start = Instant::now();
        let mut sum = 0.0f64;
        for _ in 0..passes {
            for &hdr in &list {
                let len = unsafe { vload(hdr.add(HDR_LEN)) } as usize;
                for e in 0..len {
                    unsafe {
                        let slot = element_slot(hdr, e, MODE_ANY, 2);
                        if *slot == TAG_FLOAT {
                            sum += f64::from_bits(*slot.add(1));
                        }
                    }
                }
            }
        }
        let e = start.elapsed();
        assert_eq!(sum, expected);
        e
    };
    let mut c_any_hoisted = || {
        let (_dense, list) = dense_arrays(arrays, elements, MODE_ANY, presize);
        let start = Instant::now();
        let mut sum = 0.0f64;
        for _ in 0..passes {
            for &hdr in &list {
                unsafe {
                    if vload(hdr.add(HDR_MODE)) != MODE_ANY {
                        slow_path();
                    }
                    let len = vload(hdr.add(HDR_LEN)) as usize;
                    let store = vload(hdr.add(HDR_STORE)) as *mut u64;
                    for e in 0..len {
                        let slot = store.add(STORE_ELEMS + e * 2);
                        if *slot == TAG_FLOAT {
                            sum += f64::from_bits(*slot.add(1));
                        }
                    }
                }
            }
        }
        let e = start.elapsed();
        assert_eq!(sum, expected);
        e
    };
    let mut c_f64 = || {
        let (_dense, list) = dense_arrays(arrays, elements, MODE_F64, presize);
        let start = Instant::now();
        let mut sum = 0.0f64;
        for _ in 0..passes {
            for &hdr in &list {
                let len = unsafe { vload(hdr.add(HDR_LEN)) } as usize;
                for e in 0..len {
                    unsafe {
                        let bits = *element_slot(hdr, e, MODE_F64, 1);
                        if bits == HOLE_BITS {
                            slow_path();
                        }
                        sum += f64::from_bits(bits);
                    }
                }
            }
        }
        let e = start.elapsed();
        assert_eq!(sum, expected);
        e
    };
    let mut c_f64_hoisted = || {
        let (_dense, list) = dense_arrays(arrays, elements, MODE_F64, presize);
        let start = Instant::now();
        let mut sum = 0.0f64;
        for _ in 0..passes {
            for &hdr in &list {
                unsafe {
                    if vload(hdr.add(HDR_MODE)) != MODE_F64 {
                        slow_path();
                    }
                    let len = vload(hdr.add(HDR_LEN)) as usize;
                    let store = vload(hdr.add(HDR_STORE)) as *mut u64;
                    for e in 0..len {
                        let bits = *store.add(STORE_ELEMS + e);
                        if bits == HOLE_BITS {
                            slow_path();
                        }
                        sum += f64::from_bits(bits);
                    }
                }
            }
        }
        let e = start.elapsed();
        assert_eq!(sum, expected);
        e
    };
    run_variants(
        title,
        "ns/elem",
        n,
        &mut [
            ("A real Heap", &mut a),
            ("B inline, no checks (old floor)", &mut b),
            ("C any  reload: indirection+mode+bounds+tag", &mut c_any),
            ("C any  hoisted", &mut c_any_hoisted),
            ("C f64  reload: indirection+mode+bounds+hole", &mut c_f64),
            ("C f64  hoisted", &mut c_f64_hoisted),
        ],
    );
}

/// Element reads against the honest floor, cold and hot.
#[test]
#[ignore = "measurement, not a gate"]
fn honest_element_read() {
    read_config("read, cold: 100k arrays x 8, one pass", 100_000, 8, 1, false);
    read_config("read, hot: 1k arrays x 8, 200 passes", 1_000, 8, 200, false);
    read_config("read, hot: 64 arrays x 256, 100 passes", 64, 256, 100, false);
    read_config("read, streaming: 8 arrays x 262144, one pass", 8, 262_144, 1, true);
}

fn write_config(title: &str, arrays: usize, elements: usize, passes: usize) {
    let n = arrays * elements * passes;
    let mut a_float = || {
        let mut heap = zun_gc::Heap::new();
        let list = real_arrays(&mut heap, arrays, elements);
        let start = Instant::now();
        for pass in 0..passes {
            for &array in &list {
                for e in 0..elements {
                    heap.array_set(array, e, zun_core::Any::float((e + pass) as f64));
                }
            }
        }
        start.elapsed()
    };
    let mut a_ref_young = || {
        let mut heap = zun_gc::Heap::new();
        let list = real_arrays(&mut heap, arrays, elements);
        let child = heap.alloc(1, zun_gc::RuntimeKind::TypedInstance, 0);
        let value = zun_core::Any::object(child.addr() as usize);
        let start = Instant::now();
        for _ in 0..passes {
            for &array in &list {
                for e in 0..elements {
                    heap.array_set(array, e, value);
                }
            }
        }
        start.elapsed()
    };
    let mut a_ref_old = || {
        let mut heap = zun_gc::Heap::new();
        let mut list = real_arrays(&mut heap, arrays, elements);
        unsafe { heap.collect_young_evacuating(&mut list, &no_refs, &mut |_| {}) };
        let child = heap.alloc(1, zun_gc::RuntimeKind::TypedInstance, 0);
        let value = zun_core::Any::object(child.addr() as usize);
        let start = Instant::now();
        for _ in 0..passes {
            for &array in &list {
                for e in 0..elements {
                    heap.array_set(array, e, value);
                }
            }
        }
        start.elapsed()
    };
    let mut c_float = || {
        let (_dense, list) = dense_arrays(arrays, elements, MODE_ANY, false);
        let start = Instant::now();
        for pass in 0..passes {
            for &hdr in &list {
                for e in 0..elements {
                    unsafe {
                        let slot = element_slot(hdr, e, MODE_ANY, 2);
                        *slot = TAG_FLOAT;
                        *slot.add(1) = ((e + pass) as f64).to_bits();
                    }
                }
            }
        }
        start.elapsed()
    };
    let mut c_ref_inline = || write_refs(arrays, elements, passes, false);
    let mut c_ref_call = || write_refs(arrays, elements, passes, true);
    let mut c_f64 = || {
        let (_dense, list) = dense_arrays(arrays, elements, MODE_F64, false);
        let start = Instant::now();
        for pass in 0..passes {
            for &hdr in &list {
                for e in 0..elements {
                    unsafe { *element_slot(hdr, e, MODE_F64, 1) = ((e + pass) as f64).to_bits() };
                }
            }
        }
        start.elapsed()
    };
    run_variants(
        title,
        "ns/elem",
        n,
        &mut [
            ("A real Heap, float", &mut a_float),
            ("A real Heap, ref, young owner", &mut a_ref_young),
            ("A real Heap, ref, old owner + young child", &mut a_ref_old),
            ("C any  float", &mut c_float),
            ("C any  ref, inline card barrier", &mut c_ref_inline),
            ("C any  ref, called card barrier", &mut c_ref_call),
            ("C f64", &mut c_f64),
        ],
    );
}

/// Element writes against the honest floor.
#[test]
#[ignore = "measurement, not a gate"]
fn honest_element_write() {
    write_config("write, cold: 100k arrays x 8, one pass", 100_000, 8, 1);
    write_config("write, hot: 1k arrays x 8, 200 passes", 1_000, 8, 200);
}

/// `push` against the honest floor, from empty unless the label says the
/// capacity was reserved: many short arrays (growth and cold stores dominate)
/// and a few long ones (the steady state of one accumulating array).
#[test]
#[ignore = "measurement, not a gate"]
fn honest_push() {
    push_config(50_000, 16);
    push_config(8, 100_000);
}

#[allow(non_snake_case)]
fn push_config(ARRAYS: usize, PUSHES: usize) {
    let n = ARRAYS * PUSHES;
    let mut per_array = HDR_SLOTS;
    let mut cap = 4;
    while cap < PUSHES {
        per_array += STORE_ELEMS + 2 * cap;
        cap *= 2;
    }
    per_array += STORE_ELEMS + 2 * cap;
    let arena = ARRAYS * per_array + 64;

    let empty_real = |heap: &mut zun_gc::Heap| -> Vec<zun_gc::Obj> {
        (0..ARRAYS).map(|_| heap.alloc_array(0)).collect()
    };
    let a_float = || {
        let mut heap = zun_gc::Heap::new();
        let list = empty_real(&mut heap);
        let start = Instant::now();
        for &array in &list {
            for e in 0..PUSHES {
                heap.array_push(array, zun_core::Any::float(e as f64));
            }
        }
        start.elapsed()
    };
    let a_ref_young = || {
        let mut heap = zun_gc::Heap::new();
        let list = empty_real(&mut heap);
        let child = heap.alloc(1, zun_gc::RuntimeKind::TypedInstance, 0);
        let value = zun_core::Any::object(child.addr() as usize);
        let start = Instant::now();
        for &array in &list {
            for _ in 0..PUSHES {
                heap.array_push(array, value);
            }
        }
        start.elapsed()
    };
    let a_ref_old = || {
        let mut heap = zun_gc::Heap::new();
        let mut list = empty_real(&mut heap);
        unsafe { heap.collect_young_evacuating(&mut list, &no_refs, &mut |_| {}) };
        let child = heap.alloc(1, zun_gc::RuntimeKind::TypedInstance, 0);
        let value = zun_core::Any::object(child.addr() as usize);
        let start = Instant::now();
        for &array in &list {
            for _ in 0..PUSHES {
                heap.array_push(array, value);
            }
        }
        start.elapsed()
    };
    let b = || {
        let ty = TypeRecord { base_slots: 3, component_slots: 2 };
        let mut bump = touched(ARRAYS * (3 + 2 * PUSHES) + 32);
        let list: Vec<_> = (0..ARRAYS).map(|i| bump.alloc(&ty, PUSHES, i as u64)).collect();
        let start = Instant::now();
        for &array in &list {
            unsafe { *array.add(2) = 0 };
            for e in 0..PUSHES {
                let len = unsafe { *array.add(2) } as usize;
                unsafe {
                    *array.add(3 + len * 2) = TAG_FLOAT;
                    *array.add(4 + len * 2) = (e as f64).to_bits();
                    *array.add(2) = len as u64 + 1;
                }
            }
        }
        start.elapsed()
    };
    let c_any = |capacity: usize| {
        let mut dense = Dense::new(arena, MODE_ANY);
        let list: Vec<_> = (0..ARRAYS).map(|_| dense.array(capacity)).collect();
        let start = Instant::now();
        for &hdr in &list {
            for e in 0..PUSHES {
                unsafe { dense.push_any(hdr, TAG_FLOAT, (e as f64).to_bits()) };
            }
        }
        start.elapsed()
    };
    let c_ref = |call: bool| {
        let mut dense = Dense::new(arena, MODE_ANY);
        let cards = Cards::covering(&dense.bump);
        let list: Vec<_> = (0..ARRAYS).map(|_| dense.array(0)).collect();
        let start = Instant::now();
        for &hdr in &list {
            for _ in 0..PUSHES {
                unsafe { dense.push_ref(hdr, hdr as u64, &cards, call) };
            }
        }
        start.elapsed()
    };
    let c_f64 = |capacity: usize| {
        let mut dense = Dense::new(arena, MODE_F64);
        let list: Vec<_> = (0..ARRAYS).map(|_| dense.array(capacity)).collect();
        let start = Instant::now();
        for &hdr in &list {
            for e in 0..PUSHES {
                unsafe { dense.push_f64(hdr, e as f64) };
            }
        }
        start.elapsed()
    };
    let mut results: Vec<(&str, Duration)> = vec![
        ("A real Heap, float", Duration::ZERO),
        ("A real Heap, ref, young owner", Duration::ZERO),
        ("A real Heap, ref, old owner + young child", Duration::ZERO),
        ("B inline, reserved, no checks (old floor)", Duration::ZERO),
        ("C any  float, from empty (growth)", Duration::ZERO),
        ("C any  float, capacity reserved", Duration::ZERO),
        ("C any  ref, from empty, inline card barrier", Duration::ZERO),
        ("C any  ref, from empty, called card barrier", Duration::ZERO),
        ("C f64  from empty (growth)", Duration::ZERO),
        ("C f64  capacity reserved", Duration::ZERO),
    ];
    let count = results.len();
    for round in 0..ROUNDS {
        for k in 0..count {
            let i = (k + round) % count;
            results[i].1 += match i {
                0 => a_float(),
                1 => a_ref_young(),
                2 => a_ref_old(),
                3 => b(),
                4 => c_any(0),
                5 => c_any(PUSHES),
                6 => c_ref(false),
                7 => c_ref(true),
                8 => c_f64(0),
                _ => c_f64(PUSHES),
            };
        }
    }
    println!("-- push: {ARRAYS} arrays x {PUSHES}");
    for (label, total) in &results {
        println!("   {label:<46} {:>7.2} ns/push", ns(*total, n * ROUNDS));
    }
}

fn write_refs(arrays: usize, elements: usize, passes: usize, call: bool) -> Duration {
    let (dense, list) = dense_arrays(arrays, elements, MODE_ANY, false);
    let cards = Cards::covering(&dense.bump);
    let start = Instant::now();
    for _ in 0..passes {
        for &hdr in &list {
            for e in 0..elements {
                unsafe {
                    let slot = element_slot(hdr, e, MODE_ANY, 2);
                    *slot = TAG_OBJECT;
                    if call {
                        cards.store_call(slot.add(1), hdr as u64);
                    } else {
                        cards.store_inline(slot.add(1), hdr as u64);
                    }
                }
            }
        }
    }
    start.elapsed()
}

// ---------------------------------------------------------------------------
// Model D: the same header, but the store is a `malloc` block the object owns
// (what `ArrayStorage`'s `Vec<Any>` is today, minus the address-keyed map).
// The access path is instruction-for-instruction model C's, so only creation,
// growth and death differ: `malloc`/`realloc`/`free` against bump + copy.
// ---------------------------------------------------------------------------

fn any_layout(capacity: usize) -> std::alloc::Layout {
    std::alloc::Layout::array::<u64>(STORE_ELEMS + 2 * capacity).unwrap()
}

#[cold]
#[inline(never)]
unsafe fn grow_malloc(hdr: *mut u64) -> *mut u64 {
    unsafe {
        let old = *hdr.add(HDR_STORE) as *mut u64;
        let cap = *old.add(STORE_CAP) as usize;
        let new_cap = if cap == 0 { 4 } else { cap * 2 };
        let new = if cap == 0 {
            std::alloc::alloc(any_layout(new_cap))
        } else {
            std::alloc::realloc(old.cast(), any_layout(cap), any_layout(new_cap).size())
        } as *mut u64;
        *new.add(STORE_CAP) = new_cap as u64;
        *hdr.add(HDR_STORE) = new as u64;
        new
    }
}

#[inline(always)]
unsafe fn push_malloc(hdr: *mut u64, tag: u64, payload: u64) {
    unsafe {
        if vload(hdr.add(HDR_MODE)) != MODE_ANY {
            slow_path();
        }
        let len = vload(hdr.add(HDR_LEN)) as usize;
        let mut store = vload(hdr.add(HDR_STORE)) as *mut u64;
        if len >= *store.add(STORE_CAP) as usize {
            store = grow_malloc(hdr);
        }
        *hdr.add(HDR_LEN) = len as u64 + 1;
        let slot = store.add(STORE_ELEMS + len * 2);
        *slot = tag;
        *slot.add(1) = payload;
    }
}

unsafe fn free_malloc(hdr: *mut u64) {
    unsafe {
        let store = *hdr.add(HDR_STORE) as *mut u64;
        let cap = *store.add(STORE_CAP) as usize;
        if cap != 0 {
            std::alloc::dealloc(store.cast(), any_layout(cap));
        }
    }
}

/// A short-lived array: created empty, given `ELEMENTS` floats by `push`, then
/// dropped. Model A collects when the heap asks (nothing is rooted, so every
/// array is dead at each collection); model C is charged nothing for
/// reclamation, which is the floor; model D is charged its `free`.
#[test]
#[ignore = "measurement, not a gate"]
fn honest_short_lived_array() {
    const N: usize = 400_000;
    for elements in [0usize, 8, 64] {
        let mut a = || {
            let mut heap = zun_gc::Heap::new();
            let start = Instant::now();
            for _ in 0..N {
                if heap.nursery_collection_due() {
                    unsafe { heap.collect_young_evacuating(&mut [], &no_refs, &mut |_| {}) };
                }
                let array = heap.alloc_array(0);
                for e in 0..elements {
                    heap.array_push(array, zun_core::Any::float(e as f64));
                }
            }
            start.elapsed()
        };
        let mut c = || {
            // One nursery's worth, reused: the arena wraps, as a nursery does.
            let mut dense = Dense::new(1 << 16, MODE_ANY);
            let start = Instant::now();
            for _ in 0..N {
                let hdr = dense.array(0);
                for e in 0..elements {
                    unsafe { dense.push_any(hdr, TAG_FLOAT, (e as f64).to_bits()) };
                }
            }
            start.elapsed()
        };
        let mut d = || {
            let mut dense = Dense::new(1 << 16, MODE_ANY);
            let start = Instant::now();
            for _ in 0..N {
                let hdr = dense.array(0);
                for e in 0..elements {
                    unsafe { push_malloc(hdr, TAG_FLOAT, (e as f64).to_bits()) };
                }
                unsafe { free_malloc(hdr) };
            }
            start.elapsed()
        };
        run_variants(
            &format!("short-lived array, {elements} pushes from empty"),
            "ns/array",
            N,
            &mut [
                ("A real Heap, collecting", &mut a),
                ("C header + bump store (no reclamation)", &mut c),
                ("D header + malloc store (realloc, free)", &mut d),
            ],
        );
    }
}

/// One accumulating array per model: where `realloc` and bump-and-copy part.
#[test]
#[ignore = "measurement, not a gate"]
fn honest_long_push_malloc() {
    const ARRAYS: usize = 8;
    const PUSHES: usize = 100_000;
    let mut d = || {
        let mut dense = Dense::new(1 << 12, MODE_ANY);
        let list: Vec<_> = (0..ARRAYS).map(|_| dense.array(0)).collect();
        let start = Instant::now();
        for &hdr in &list {
            for e in 0..PUSHES {
                unsafe { push_malloc(hdr, TAG_FLOAT, (e as f64).to_bits()) };
            }
        }
        let e = start.elapsed();
        for &hdr in &list {
            unsafe { free_malloc(hdr) };
        }
        e
    };
    run_variants(
        "push: 8 arrays x 100000, from empty",
        "ns/push",
        ARRAYS * PUSHES,
        &mut [("D header + malloc store (realloc)", &mut d)],
    );
}

/// Model E: the smallest possible step. The array object holds one pointer to
/// a `malloc`ed descriptor (`ArrayStorage` as it is today, reached without the
/// address-keyed map), and the descriptor holds the element pointer and the
/// length. Three dependent loads instead of model C's two; everything is
/// reloaded per access.
#[test]
#[ignore = "measurement, not a gate"]
fn honest_read_through_a_descriptor() {
    for (title, arrays, elements, passes) in [
        ("read, cold: 100k arrays x 8, one pass", 100_000usize, 8usize, 1usize),
        ("read, hot: 1k arrays x 8, 200 passes", 1_000, 8, 200),
        ("read, hot: 64 arrays x 256, 100 passes", 64, 256, 100),
    ] {
        let expected = (passes * arrays) as f64 * (elements * (elements + 1) / 2) as f64;
        let mut c = || {
            let (_dense, list) = dense_arrays(arrays, elements, MODE_ANY, false);
            let start = Instant::now();
            let mut sum = 0.0f64;
            for _ in 0..passes {
                for &hdr in &list {
                    for e in 0..elements {
                        unsafe {
                            let slot = element_slot(hdr, e, MODE_ANY, 2);
                            if *slot == TAG_FLOAT {
                                sum += f64::from_bits(*slot.add(1));
                            }
                        }
                    }
                }
            }
            let e = start.elapsed();
            assert_eq!(sum, expected);
            e
        };
        let mut e = || {
            // Descriptor: [elements ptr][len][mode], each its own allocation,
            // as is each element block -- the allocator decides locality.
            let mut bump = touched(arrays * 3 + 8);
            let object = TypeRecord { base_slots: 3, component_slots: 0 };
            let mut owned: Vec<(Box<[u64; 3]>, Vec<u64>)> = Vec::with_capacity(arrays);
            let list: Vec<*mut u64> = (0..arrays)
                .map(|_| {
                    let mut elems = Vec::with_capacity(4);
                    for e in 0..elements {
                        elems.push(TAG_FLOAT);
                        elems.push((e as f64 + 1.0).to_bits());
                    }
                    let mut descriptor = Box::new([elems.as_ptr() as u64, elements as u64, MODE_ANY]);
                    let obj = bump.alloc(&object, 0, 1);
                    unsafe { *obj.add(2) = descriptor.as_mut_ptr() as u64 };
                    owned.push((descriptor, elems));
                    obj
                })
                .collect();
            let start = Instant::now();
            let mut sum = 0.0f64;
            for _ in 0..passes {
                for &obj in &list {
                    for e in 0..elements {
                        unsafe {
                            let descriptor = vload(obj.add(2)) as *const u64;
                            if vload(descriptor.add(2)) != MODE_ANY {
                                slow_path();
                            }
                            let elems = vload(descriptor) as *const u64;
                            if e >= vload(descriptor.add(1)) as usize {
                                slow_path();
                            }
                            let slot = elems.add(e * 2);
                            if *slot == TAG_FLOAT {
                                sum += f64::from_bits(*slot.add(1));
                            }
                        }
                    }
                }
            }
            let t = start.elapsed();
            assert_eq!(sum, expected);
            drop(owned);
            t
        };
        run_variants(
            title,
            "ns/elem",
            arrays * elements * passes,
            &mut [
                ("C header -> store (2 loads)", &mut c),
                ("E object -> descriptor -> elements (3 loads)", &mut e),
            ],
        );
    }
}
