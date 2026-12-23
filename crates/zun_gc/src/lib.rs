//! The Zun runtime heap.
//!
//! An object allocator shared, by design, between the interpreter and
//! the JIT (PLAN.md §2, the shared object model). An object is a contiguous run of 8-byte
//! slots: slot 0 holds the type RID, slot 1 holds the identity hash, and slots
//! `2..=field_count + 1` hold the fields.
//! Field slots are **raw** — a number's bits, an integer, a boolean, a nested
//! object pointer, or a string-table handle — interpreted by the field's static
//! type. This is what lets native code load and store fields by offset.
//!
//! Objects are normally stable, but the registered JIT safepoint path may move
//! them during a full collection; native roots are rewritten before release.
//! handed to native code remains stable. Mark-sweep reclaims unreachable
//! objects using the type RID to find reference slots; interpreter roots,
//! native root scopes, and stopped JIT frames described by stack maps are
//! supported. Moving collection rewrites heap-owned references and registered
//! native stack-map locations before releasing old storage.
//!
//! # Safety
//! Object pointers are valid only while the owning [`Heap`] is alive. The
//! interpreter and JIT must not outlive it. Raw pointers remain valid until a
//! collection boundary; callers crossing a moving collection must use the
//! registered root and stack-map contracts so references can be rewritten.

// The crate-level module docs (see `# Safety` above) and the per-contract
// comments on the unsafe root/stack-map APIs document the shared invariants;
// individual `# Safety` sections would only restate them.
#![allow(clippy::missing_safety_doc)]

use crate::fast_hash::{HashMap, HashSet};

mod trace;
mod verify;
mod young_rewrite;
use verify::VerifyBarriers;
mod handles;
mod heap_context;
mod native_roots;
mod runtime_alloc;
mod stack_maps;
pub use heap_context::{current_heap_epoch, current_heap_ptr, static_table_cell_addr, with_current_heap, with_current_heap_mut, HeapScope};
pub use native_roots::{
    append_native_roots, native_root_pass, rewrite_native_roots, ExternalRootAppend, ExternalRootRewrite,
    ExternalRootScope, RootArray, RootCarrier, Rooted,
};
pub use runtime_alloc::{zun_gc_alloc, zun_rt_alloc};
pub use stack_maps::{
    with_active_native_frames, with_active_stack_map_registry, ActiveNativeFrame,
    ActiveNativeFrameScope, ActiveStackMapScope, NativeStackMap, StackMapRegistry,
    suspended_frames, return_pc_before_call, SuspendedFrame, SuspendedFrameScope,
};

mod addr_index;
mod alloc_policy;
mod allocation;
mod arrays;
mod bigints;
mod buffers;
mod collection;
mod dates;
mod diagnostics;
mod dynamic;
mod errors;
mod generators;
pub mod fast_hash;
mod hashing;
mod iterators;
mod maps;
mod nursery;
mod object;
pub use nursery::fast_barrier_enabled;
mod proxies;
mod records;
mod regexes;
mod relocation;
mod sets;
pub use static_store::{
    STATIC_CHUNK_BITS, STATIC_MAX_FLAT_FIELD,
    StaticSlot, STATIC_SLOT_EMPTY, STATIC_SLOT_OWNER_OFFSET, STATIC_SLOT_PAYLOAD_OFFSET,
    STATIC_SLOT_SET, STATIC_SLOT_SIZE, STATIC_SLOT_STATE_OFFSET, STATIC_SLOT_TAG_OFFSET,
};
mod static_store;
pub(crate) mod strings;
mod string_roots;
pub use string_roots::{
    string_sweep_inhibited, ConservativeRangeScope, StringRootAppend, StringRootScope,
    StringSweepInhibit,
};
pub use stack_scan::STACK_SCAN_SUPPORTED;
pub use strings::StringSweepStats;
mod stack_scan;
mod string_sweep;
mod string_trace;
mod typed_views;
mod value_ops;
mod weak;
mod collection_watch;
mod deleted_fields;
mod new_target;
pub use collection_watch::{collection_may_be_requested, CollectionEvent};
mod native_stack;
mod weak_state;
pub use native_stack::{stack_is_exhausted, stack_limit, stack_limit_cell_addr};

pub use handles::{FinalizationId, WeakMapId, WeakRefId};
use records::Record;
use value_ops::any_same_value_zero;
pub use weak_state::{FinalizationRecord, WeakIdentity};
use weak_state::{Ephemeron, FinalizerEntry, WeakSlot};

/// Slots per allocation chunk (objects are bump-allocated within a chunk).
const CHUNK_SLOTS: usize = 64 * 1024;

pub use object::Obj;
pub use relocation::RelocationMap;
/// The size of one object slot in bytes.
pub use zun_core::{RuntimeKind, SLOT_SIZE};

/// Read-only result of the non-moving heap's compaction planning phase.
///
/// Planning is intentionally separate from relocation: the current heap
/// exposes raw object addresses to the interpreter and JIT, so this phase may
/// measure reclaimable space but must not move objects yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompactionPlan {
    pub live_objects: usize,
    pub reclaimable_objects: usize,
    pub live_slots: usize,
}

/// What a safepoint whose allocation budget is spent should collect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SafepointCollection {
    /// Evacuate the nursery; every old object is kept whether it is live or not.
    Young,
    /// Collect the whole heap without moving anything, then compact only if the
    /// fragmentation left behind pays for the copy.
    Full,
    /// Collect the whole heap and compact it: tenured storage has grown by as
    /// much as the last compaction left alive, so the copy is paid for.
    Compacting,
}

/// Result of an explicit stop-the-world heap compaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompactionResult {
    pub moved_objects: usize,
    pub rewritten_references: usize,
}

/// Outcome of the opt-in mark/sweep plus compaction path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CollectionCompactionResult {
    pub reclaimed_objects: usize,
    pub moved_objects: usize,
    pub rewritten_references: usize,
}

/// A stopped native frame whose managed slots are described by a stack map.
#[derive(Debug, Clone, Copy)]
pub struct StoppedNativeFrame<'a> {
    pub registry: &'a StackMapRegistry,
    pub pc: usize,
    pub sp: *mut u8,
}

/// Owned suspended generator state stored by the heap. The interpreter
/// converts its `Value`s to `Any` slots at suspension points.
#[derive(Debug, Clone, PartialEq)]
pub struct GeneratorFrame {
    pub method_rid: u32,
    pub pc: usize,
    pub locals: Vec<zun_core::Any>,
    pub eval_stack: Vec<zun_core::Any>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GeneratorState {
    pub method_rid: u32,
    pub args: Vec<zun_core::Any>,
    pub frame: Option<GeneratorFrame>,
    pub done: bool,
    pub current: zun_core::Any,
    pub has_current: bool,
    /// Value a `return(v)` completion owes the caller once a yielding
    /// `finally` finishes and the generator completes.
    pub pending_return: zun_core::Any,
    pub has_pending_return: bool,
}

/// Whether released nursery memory is poisoned. A newtype so `Heap` can keep
/// `#[derive(Default)]` while its default still comes from the environment.
///
/// `ZUN_GC_STRESS` is one user-facing knob with two consumers: `zun_interp`
/// reads it to pin the collection budget, and this crate reads it to poison
/// released memory. `zun_gc` reads it itself instead of having it plumbed in
/// because a `Heap` is built in many places (five `Interp` literals in
/// `zun_interp/src/runner.rs`, plus test and bridge paths); a knob that depended
/// on who constructed the heap would be silently off in exactly the runs it is
/// meant to help.
#[derive(Debug, Clone, Copy)]
struct PoisonReleasedMemory(bool);

impl Default for PoisonReleasedMemory {
    fn default() -> Self {
        Self(poison_from_env())
    }
}

/// Same rule as `zun_interp`'s `parse_stress`: only a positive integer means
/// stress is on, so a typo does not enable it.
fn parse_stress_on(value: Option<&str>) -> bool {
    value
        .and_then(|v| v.trim().parse::<u32>().ok())
        .is_some_and(|n| n > 0)
}

/// Read once per process; `Heap`s are created often.
fn poison_from_env() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| parse_stress_on(std::env::var("ZUN_GC_STRESS").ok().as_deref()))
}

/// Smallest nursery byte budget; also the budget when none was configured.
const NURSERY_BUDGET_FLOOR: usize = 32 * 1024;

/// Largest nursery byte budget, whatever the survival rate.
const NURSERY_BUDGET_CEILING: usize = 16 * 1024 * 1024;

/// The nursery budget never exceeds `tenured bytes / NURSERY_TENURED_DIVISOR`
/// (but not below `NURSERY_TENURED_MIN_CEILING`): a young heap gets a small
/// nursery that fits in cache, a big heap may afford a bigger one.
const NURSERY_TENURED_DIVISOR: usize = 2;
const NURSERY_TENURED_MIN_CEILING: usize = 512 * 1024;

/// The next budget aims for `survived bytes * NURSERY_SURVIVAL_MULTIPLE`: a
/// collection whose survivors are more than 1/16 of the budget is paying to copy
/// objects that a longer epoch might have let die (or, when they never die, is
/// paying its fixed cost too often), so the budget grows to that target at once;
/// below 1/16 it decays toward the target by halves, so one lucky epoch does not
/// collapse it.
const NURSERY_SURVIVAL_MULTIPLE: usize = 16;

/// Fewest young collections between two compactions, however much was promoted.
const COMPACT_MIN_INTERVAL: usize = 4;

/// Promoted bytes since the last compaction below which a compaction is never
/// worth its full copy of the heap.
const COMPACT_MIN_PROMOTED_BYTES: usize = 64 * 1024;

/// A compaction is due once the bytes promoted since the last one reach this
/// percentage of what that compaction left alive: tenured
/// storage has then grown by at least 1x, so the full copy is paid for once per
/// doubling and costs O(1) amortised per promoted byte.
const COMPACT_GROWTH_PERCENT: usize = 100;

/// Young collections after which a full collection may run even if little was
/// promoted, so a tenured object that died without any new promotion is still
/// reclaimed. It also waits until the allocation since the last compaction
/// reaches `COMPACT_BACKSTOP_MULTIPLE_START * tenured live bytes`, so the work
/// is paid for by allocation.
const COMPACT_BACKSTOP_INTERVAL: usize = 64;

/// Tenured free storage, as a percentage of the tenured storage in use, below
/// which compacting would free nothing worth a full copy of the live set.
///
/// Measured in the steady state this gate exists for (`policy_tests.rs`,
/// `measure_backstop_pauses_with_a_large_steady_live_set`): 100 000 tenured
/// objects with short-lived objects allocated over them promote nothing, so
/// every backstop compaction copied the whole live set and reclaimed nothing,
/// at a pause of ~130 ms per compaction (debug build) every ~120 young
/// collections.
const COMPACT_MIN_FRAGMENTATION_PERCENT: usize = 10;

/// The first allocation multiple the backstop waits for: allocating as much as
/// is tenured pays for one copy of it.
const COMPACT_BACKSTOP_MULTIPLE_START: usize = 1;

/// The largest allocation multiple the backstop grows to. Each backstop full
/// collection that finds nothing worth compacting doubles the multiple, so a
/// program whose old objects never die converges on one full collection per
/// eight live-set's worth of allocation instead of one per live set.
const COMPACT_BACKSTOP_MAX_MULTIPLE: usize = 8;

/// The runtime heap: bump-allocated chunks, object records for mark-sweep, a
/// per-size free list, and a string handle table.
#[derive(Debug, Default)]
pub struct Heap {
    /// Boxed chunks; their contents have stable addresses for the heap's life.
    chunks: Vec<Box<[u64]>>,
    /// Bump cursor within the last chunk.
    cursor: usize,
    /// Ephemeral chunks owned exclusively by the current nursery epoch.
    nursery_chunks: nursery::NurseryChunks,
    /// Index of the nursery chunk the bump allocator is filling; the chunks
    /// after it, if any, were retained by the last release and are clean.
    nursery_active: usize,
    /// Bump cursor within the active nursery chunk.
    nursery_cursor: usize,
    /// Bytes allocated in the current young-generation nursery epoch.
    nursery_bytes: usize,
    /// Fill released nursery memory with a trap pattern (see `allocation.rs`).
    poison_released_memory: PoisonReleasedMemory,
    /// Allocation budget that requests a minor collection at a safepoint.
    nursery_budget: usize,
    /// Objects allocated since the last collection. Counted here, at the one
    /// allocation point, so a safepoint's decision to collect cannot be missed
    /// by an allocation site that forgot to report itself.
    allocations: usize,
    /// Interned strings, referenced from field slots by index.
    strings: strings::StringTable,
    /// Symbols belong to this heap/isolate and never share identity globally.
    symbols: zun_core::SymbolRegistry,
    /// Weak references are cleared after marking and never keep targets alive.
    weak_refs: Vec<WeakSlot>,
    /// WeakMap entries promoted only when their keys are marked.
    weak_maps: Vec<Ephemeron>,
    /// Finalizers are queued after sweep and never run during collection.
    finalizers: Vec<FinalizerEntry>,
    finalization_queue: Vec<FinalizationRecord>,
    /// Cleanup callback per `FinalizationRegistry` object, keyed by the
    /// registry object's address identity. Seeded when the registry is
    /// constructed and copied into each registration at `register` time.
    finalization_registries: HashMap<usize, zun_core::FunctionHandle>,
    /// One record per object ever allocated (dead ones are reused).
    records: Vec<Record>,
    /// Reference-field layouts published by the active module/JIT boundary.
    reference_slots: HashMap<u32, std::rc::Rc<[usize]>>,
    /// String-field layouts (slots holding a string-table handle) published by
    /// the same boundary. A type with no entry is scanned conservatively by the
    /// string sweep: every field word is a candidate handle.
    string_slots: HashMap<u32, std::rc::Rc<[usize]>>,
    /// Keys of the module layouts already merged into `string_slots`.
    string_layout_keys: HashSet<u64>,
    /// The key last confirmed present in `string_layout_keys`. The compiled-code
    /// entry asks the same question on every call; one word compare answers it
    /// where the set would hash. It only ever holds a key that is in the set,
    /// and the set never loses one.
    last_string_layout_key: std::cell::Cell<Option<u64>>,
    /// Key of the module whose reference layouts were published last. Layouts are
    /// keyed by type rid, so a second module overwrites the first; only the most
    /// recent publisher is known to be in place.
    reference_layout_key: Option<u64>,
    /// Allocations a safepoint lets pass before it collects (0 = not yet read
    /// from the environment; see `Heap::allocation_budget`). One budget for
    /// both tiers, in `alloc_policy.rs`.
    gc_interval: u32,
    /// Young objects the heap held when `next_collection` last chose to
    /// collect, which is what the budget adaptation measures survival against.
    young_before_collection: usize,
    /// Young native safepoint collections since the last native compaction.
    native_young_collections: usize,
    /// Multiple of the tenured live size that must be allocated before the
    /// backstop fires again, in `[COMPACT_BACKSTOP_MULTIPLE_START,
    /// COMPACT_BACKSTOP_MAX_MULTIPLE]`; 0 means the start value. It doubles
    /// after a backstop collection that found nothing worth compacting and
    /// resets as soon as one does, the same adaptation shape the nursery
    /// budget uses for its survival rate.
    compact_backstop_multiple: usize,
    /// Bytes evacuated into tenured storage since the last compaction. Old
    /// storage only grows by promotion, so a compaction has nothing new to
    /// reclaim until something has been promoted.
    promoted_since_compaction: usize,
    /// Dynamic property bags associated with dynamic objects.
    dynamic_objects: HashMap<usize, zun_core::DynamicObject>,
    /// Where the function cells are (see [`Heap::function_cell`]), `None` once
    /// a collection has moved them. Not a root: a hit is checked.
    function_cells: Option<std::collections::HashMap<zun_core::FunctionHandle, usize>>,
    /// Contiguous array storage associated with array objects.
    arrays: HashMap<usize, zun_core::ArrayStorage>,
    /// Side storage for frozen-layout `any`-typed fields (PLAN §2: the dynamic
    /// `Any` carrier is the explicit, costly exception). A field slot of kind
    /// `FIELD_ANY` is 8 bytes but an `Any` is 16, so the value lives here keyed
    /// by `(owner address, field slot)` — the exact analogue of `arrays` — and
    /// is traced, relocated, swept, and write-barriered like array elements.
    any_fields: HashMap<usize, HashMap<usize, zun_core::Any>>,
    /// Inner maps of dead owners, kept for the next owner that needs one.
    ///
    /// Every object with an `any` field gets an entry in `any_fields`, and the
    /// inner `HashMap` was allocated per object: measured at exactly **one Rust
    /// allocation per `new`** for a class holding one `any` field (1.06 against
    /// 0.06 for the same class without it), which is most of what `bench/gcchurn`
    /// spends. An allocation-churn workload creates and drops these at the same
    /// rate, so the sweep hands them back here instead of freeing them.
    ///
    /// Always empty: a recycled map is cleared before it is stored, so it can
    /// never carry a dead owner's `Any` into a live one.
    spare_any_fields: Vec<HashMap<usize, zun_core::Any>>,
    /// Byte storage for the ArrayBuffers whose bytes are NOT inline: resizable
    /// ones (an inline payload cannot grow in place) and fixed ones above
    /// `ARRAY_BUFFER_INLINE_MAX_BYTES`. A small fixed-length buffer is in no table.
    buffers: HashMap<usize, zun_core::ByteBuffer>,
    /// DataView descriptors associated with managed view objects.
    data_views: HashMap<usize, zun_core::DataView>,
    /// Typed-array descriptors associated with managed view objects.
    typed_views: HashMap<usize, (Obj, zun_core::TypedArrayView)>,
    /// Array iterator state associated with managed iterator objects.
    array_iterators: HashMap<usize, (Obj, zun_core::ArrayIterator)>,
    /// Suspended generator state associated with managed generator objects.
    generator_frames: HashMap<usize, GeneratorFrame>,
    /// State-machine metadata associated with managed generator objects.
    generator_states: HashMap<usize, GeneratorState>,
    /// Set iterator state associated with managed iterator objects.
    set_iterators: HashMap<usize, (Obj, zun_core::SetIterator)>,
    /// Map iterator state associated with managed iterator objects.
    map_iterators: HashMap<usize, (Obj, zun_core::MapIterator)>,
    /// Date values associated with Date objects.
    dates: HashMap<usize, zun_core::DateValue>,
    /// Error values associated with Error objects.
    errors: HashMap<usize, zun_core::ErrorValue>,
    /// Ordered hash tables associated with Map objects.
    maps: HashMap<usize, zun_core::OrderedMap>,
    /// Ordered hash tables associated with Set objects.
    sets: HashMap<usize, zun_core::OrderedMap>,
    /// WeakMap handles owned by managed WeakMap objects.
    weak_map_objects: HashMap<usize, WeakMapId>,
    /// The typed-array views created as a Node `Buffer`. A Buffer *is* a
    /// `Uint8Array`, so nothing else tells the two apart -- and they differ:
    /// `Buffer.isBuffer`, `fill`'s argument validation, JSON serialization.
    node_buffers: crate::fast_hash::HashSet<usize>,
    /// The addresses in `weak_map_objects` that are `WeakSet`s rather than
    /// `WeakMap`s. The two share one ephemeron floor, so this is the only
    /// thing that distinguishes them (brands, `instanceof`, receiver checks).
    weak_set_objects: crate::fast_hash::HashSet<usize>,
    /// WeakRef slots owned by managed WeakRef objects.
    weak_ref_objects: HashMap<usize, WeakRefId>,
    /// Promise state associated with managed Promise objects.
    promises: HashMap<usize, zun_core::ManagedPromise>,
    /// Compiled regular expressions associated with managed RegExp objects.
    regexes: HashMap<usize, zun_core::RegexValue>,
    /// Arbitrary-precision integer payloads associated with BigInt objects.
    bigints: HashMap<usize, zun_core::BigInt>,
    /// Strong target/handler pairs owned by managed Proxy objects.
    proxies: HashMap<usize, proxies::ProxyRecord>,
    /// Record index by object address, for tracing child references and for
    /// "is this a live object" answers. Nursery addresses are indexed densely
    /// per chunk, everything else by hash; see `addr_index.rs`.
    addr_index: addr_index::AddrIndex,
    /// Dead record indices available for reuse, keyed by the TOTAL body size
    /// (`field_count + payload_slots`): a block is only reusable at exactly the
    /// size it was allocated with, and keying by fields alone would hand an
    /// object with an inline payload an undersized block. A
    /// record reused from here keeps its address, so it may only be reused
    /// while that storage is still exclusively its own.
    /// Tenured storage only. It feeds the old generation: a promotion takes a
    /// block of exactly its size (`alloc_old_slots`). Young allocation never
    /// touches it, so it cannot leave a young object at a tenured address.
    free: HashMap<usize, Vec<usize>>,
    /// Dead slots in NURSERY storage left by a non-moving collection, same keying.
    /// A nursery slot is young storage, so a young allocation reuses it in place
    /// (this is what keeps a nested frame, which cannot evacuate, from growing the
    /// nursery forever). Non-empty only while `nursery_pinned`; the evacuation that
    /// releases the nursery gives every entry's storage up, and a compaction
    /// clears it.
    free_nursery: HashMap<usize, Vec<usize>>,
    /// Dead record indices whose storage has been released (their `addr` is
    /// null). A record reused from here is given a freshly bump-allocated
    /// address, which is what keeps `records` bounded by the peak live count
    /// instead of by the number of objects ever allocated.
    free_records: Vec<usize>,
    /// Monotonic identity hashes. Zero is reserved as the uninitialized value.
    next_identity_hash: u64,
    /// Old objects that have received a reference to a young object.
    ///
    /// A young collection treats an old object as live and traces only the
    /// edges of the objects listed here, so every store of a reference into an
    /// object that can be old must reach [`Heap::write_barrier`]. Every
    /// survivor of a collection is old, so the set is empty after each one.
    remembered_set: HashSet<usize>,
    /// The owner `remember_owner` last confirmed to be in `remembered_set`, or 0
    /// (never an object address).
    ///
    /// Invariant: it is 0 or a member of `remembered_set`, so a hit needs no
    /// probe. The set loses or re-keys members in exactly two places, and each
    /// resets this: `clear` at the end of every collection (collection.rs) and
    /// the address remap after a relocation (`rewrite_runtime_references_impl`).
    /// Inserting only adds members. The one `remove` (in `remember_owner`)
    /// takes back an address that was just inserted and never cached. An
    /// address can only be freed or reused by a collection, and every
    /// collection clears the set, so a cached address cannot come to name a
    /// different object than the one that was remembered.
    last_remembered: usize,
    /// Indices of the records whose storage is, or may still be, nursery
    /// storage: every young record, plus old ones a non-moving collection
    /// promoted in place. A young collection visits these and nothing else.
    nursery_records: Vec<usize>,
    /// Live records by generation, maintained at the few sites that change
    /// `Record::alive` or `Record::generation`.
    ///
    /// [`Heap::generation_counts`] used to fold over the whole of `records`,
    /// and it runs **twice per collection** -- once in
    /// [`Heap::next_collection`] and once in `note_collection_outcome` -- so
    /// the cadence that decides when to collect was itself O(records) per
    /// collection. With a collection every few hundred allocations that is
    /// several record visits per object allocated, and it grows with the heap.
    /// [`Heap::verify_generation_counts`] is the backstop: it compares these
    /// against the fold they replaced.
    young_live: usize,
    old_live: usize,
    /// Collector scratch, retained across collections so a sweep does not grow
    /// a `Vec` from empty every time: the dead nursery records an evacuating
    /// collection must release. This is `docs/analysis/allocation-and-arenas.md`
    /// §3 item 2, the smallest of its arena items -- storage the collector owns
    /// rather than borrows from the allocator on every cycle. Always empty
    /// between collections.
    released_dead_scratch: Vec<usize>,
    /// Addresses of young objects that may own a row in one of the 23
    /// address-keyed side tables.
    ///
    /// A young collection that stops visiting dead objects one at a time still
    /// has to drop those rows, or the next object allocated at the same address
    /// inherits them. Scanning the tables for nursery-range keys would be
    /// O(whole table) per collection -- the `generation_counts` mistake again,
    /// at a few hundred allocations' cadence -- so the few owners announce
    /// themselves instead. A superset is fine and cheap: `forget_side_tables`
    /// on an object that owns nothing is a handful of emptiness tests.
    ///
    /// Cleared with the nursery.
    young_side_owners: Vec<usize>,
    /// A non-moving collection ran since the nursery was last released, so old
    /// objects or free-list slots may sit in nursery storage and an evacuation
    /// cannot assume only young objects move.
    nursery_pinned: bool,
    /// A compaction left young records in tenured storage, so the barrier cannot
    /// treat "not in the nursery" as "not young". This is the one cause that is
    /// not about where a nursery chunk came from (that is `NurseryChunks::has_boxed`,
    /// derived from the chunk storage). Set by compaction, cleared when a
    /// collection ends (every survivor is old afterwards). Allocation never sets it.
    young_outside_nursery: bool,
    /// Check, before every young collection, that no old object holds an
    /// unremembered young reference. See `verify.rs`.
    verify_barriers: VerifyBarriers,
    /// Bytes the last compaction left in tenured storage.
    tenured_live_bytes: usize,
    /// Nursery bytes allocated by the young collections since the last
    /// compaction.
    allocated_since_compaction: usize,
    /// Per-heap realm singleton used by `globalThis`/`global` bindings.
    global_object: Option<Obj>,
    /// Every name some object was ever given an accessor for, so that the search
    /// for an inherited setter ends at once for all the others.
    accessor_names: std::collections::HashSet<String>,
    /// Symbols whose properties no listing of keys shows.
    private_symbols: std::collections::HashSet<u64>,
    /// The hidden key that lists the declared fields a script deleted from an
    /// instance; made by the first such deletion (see [`deleted_fields`]).
    deleted_fields_key: Option<zun_core::SymbolId>,
    /// The hidden key that orders the deleted fields stored again (see
    /// [`deleted_fields`]); made by the first such store.
    readded_fields_key: Option<zun_core::SymbolId>,
    /// Private symbol under which an instance records a `new.target` that is
    /// not its own class (see `new_target.rs`).
    new_target_key: Option<zun_core::SymbolId>,
    /// What the host wants to know of collections, and to ask of them.
    pub(crate) collection_watch: collection_watch::CollectionWatch,
    /// The program's own top-level bindings that are looked up by name: they
    /// are not properties of the realm global.
    module_scope: Option<Obj>,
    /// Per-heap store for class-static field values, keyed by
    /// `(owner type RID, field RID)`. A single dynamic object whose properties
    /// are the static slots, so both the interpreter and JIT reach the same
    /// values through one GC-rooted object (see [`Heap::statics_object`]).
    statics: Option<Obj>,
    /// Flat store for class-static *data* fields, indexed by field RID (see
    /// `static_store`). Function-valued statics stay on `statics`.
    static_store: static_store::StaticStore,
    /// Weak-key cell of each unregistered symbol used as a WeakMap/WeakSet key,
    /// by symbol id (see [`Heap::symbol_cell`]). A heap-internal root table: every
    /// collection marks it and every relocation rewrites it, and no object user
    /// code can reach holds it.
    symbol_cells: HashMap<u64, Obj>,
}

impl Heap {
    /// Return the per-heap realm singleton, allocating it lazily.
    pub fn global_object(&mut self) -> Obj {
        if let Some(object) = self.global_object {
            return object;
        }
        let object = self.alloc_dynamic();
        self.global_object = Some(object);
        object
    }

    /// The object holding the program's top-level bindings, allocated lazily.
    pub fn module_scope(&mut self) -> Obj {
        if let Some(object) = self.module_scope {
            return object;
        }
        let object = self.alloc_dynamic();
        self.module_scope = Some(object);
        object
    }

    /// The realm singleton if it was allocated already.
    pub fn existing_global_object(&self) -> Option<Obj> {
        self.global_object
    }

    /// Return the per-heap class-statics object, allocating it lazily. It is a
    /// dynamic object whose string keys are static-field slots; both tiers read
    /// and write it so static state is shared between interpreter and JIT.
    pub fn statics_object(&mut self) -> Obj {
        if let Some(object) = self.statics {
            return object;
        }
        let object = self.alloc_dynamic();
        self.statics = Some(object);
        object
    }

    /// The slot key for a class-static field. Centralized here so the
    /// interpreter and the JIT helpers derive the identical key.
    fn static_slot_key(owner_type_rid: u32, field_rid: u32) -> String {
        format!("{owner_type_rid}:{field_rid}")
    }

    /// The same key written into a caller-owned buffer, which costs no
    /// allocation. A static field is read inside loops -- a module binding that
    /// lives in the synthetic module type is read and written on every
    /// iteration -- and a heap string per access was the larger half of what
    /// one access cost. The buffer holds two `u32` decimals and a separator,
    /// so it can never be too small.
    fn static_slot_key_in(buffer: &mut [u8; 24], owner_type_rid: u32, field_rid: u32) -> &str {
        use core::fmt::Write as _;
        struct Sink<'a> {
            buffer: &'a mut [u8; 24],
            len: usize,
        }
        impl core::fmt::Write for Sink<'_> {
            fn write_str(&mut self, text: &str) -> core::fmt::Result {
                let end = self.len + text.len();
                self.buffer[self.len..end].copy_from_slice(text.as_bytes());
                self.len = end;
                Ok(())
            }
        }
        let mut sink = Sink { buffer, len: 0 };
        let _ = write!(sink, "{owner_type_rid}:{field_rid}");
        let len = sink.len;
        // Written from `{integer}:{integer}`, so the bytes are ASCII.
        core::str::from_utf8(&buffer[..len]).unwrap_or("")
    }

    /// Remove a class-static field slot (value or function), answering whether
    /// one was present.
    pub fn static_remove(&mut self, owner_type_rid: u32, field_rid: u32) -> bool {
        let removed = self.static_store.remove(owner_type_rid, field_rid);
        let Some(object) = self.statics else {
            return removed;
        };
        let key = Self::static_slot_key(owner_type_rid, field_rid);
        let had_function = self.dynamic_get_function(object, &key).is_some();
        let removed_function = self.dynamic_remove(object, &key).is_some();
        removed || removed_function || had_function
    }

    /// Read a class-static field value (or `None` if unset).
    pub fn static_get(&self, owner_type_rid: u32, field_rid: u32) -> Option<zun_core::Any> {
        self.static_store.get(owner_type_rid, field_rid)
    }

    /// Write a class-static field value. The store is a root scanned by every
    /// collection, so no write barrier is needed.
    pub fn static_set(&mut self, owner_type_rid: u32, field_rid: u32, value: zun_core::Any) {
        self.static_store.set(owner_type_rid, field_rid, value);
    }

    /// Read a class-static field holding a function value (closures do not box
    /// into `Any`, so they ride the dynamic function slot, like object methods).
    pub fn static_get_function(
        &self,
        owner_type_rid: u32,
        field_rid: u32,
    ) -> Option<zun_core::FunctionHandle> {
        let object = self.statics?;
        let mut buffer = [0u8; 24];
        self.dynamic_get_function(
            object,
            Self::static_slot_key_in(&mut buffer, owner_type_rid, field_rid),
        )
    }

    /// Write a class-static field holding a function value.
    pub fn static_set_function(
        &mut self,
        owner_type_rid: u32,
        field_rid: u32,
        function: zun_core::FunctionHandle,
    ) {
        let object = self.statics_object();
        self.dynamic_set_function(
            object,
            Self::static_slot_key(owner_type_rid, field_rid),
            function,
        );
    }
    /// The published reference-slot list of `type_rid`, if any module published one.
    pub fn reference_slots_for(&self, type_rid: u32) -> Option<std::rc::Rc<[usize]>> {
        self.reference_slots.get(&type_rid).cloned()
    }

    /// Whether the reference layouts under `key` (one module type system) are the
    /// ones currently published, so a caller can skip rebuilding them.
    pub fn reference_layouts_registered(&self, key: u64) -> bool {
        self.reference_layout_key == Some(key)
    }

    /// Publish a whole module's reference layouts under `key`, until another module publishes.
    /// A repeat call with the same key is a no-op; a type system that grew has a
    /// different key and is published again in full.
    pub fn register_reference_layouts(
        &mut self,
        key: u64,
        layouts: impl IntoIterator<Item = (u32, Vec<usize>)>,
    ) {
        if self.reference_layout_key == Some(key) {
            return;
        }
        self.reference_layout_key = Some(key);
        for (type_rid, slots) in layouts {
            self.register_reference_slots(type_rid, slots);
        }
    }

    /// Publish the reference slots for a module type before entering JIT code.
    pub fn register_reference_slots(&mut self, type_rid: u32, slots: Vec<usize>) {
        self.reference_slots
            .insert(type_rid, std::rc::Rc::from(slots));
    }

    /// Whether the current nursery epoch has exhausted its allocation budget.
    pub fn nursery_collection_due(&self) -> bool {
        self.nursery_bytes >= self.nursery_budget()
    }

    /// Return the current nursery allocation budget in bytes.
    pub fn nursery_budget(&self) -> usize {
        self.nursery_budget.max(NURSERY_BUDGET_FLOOR)
    }

    /// The most the nursery budget may grow to right now: half of the
    /// tenured storage (so a young heap keeps a cache-sized nursery), within
    /// fixed bounds.
    fn nursery_budget_ceiling(&self) -> usize {
        let tenured = self.tenured_live_bytes + self.promoted_since_compaction;
        (tenured / NURSERY_TENURED_DIVISOR)
            .clamp(NURSERY_TENURED_MIN_CEILING, NURSERY_BUDGET_CEILING)
            .max(NURSERY_BUDGET_FLOOR)
    }

    /// Fold the outcome of one evacuating young collection into the budget:
    /// `allocated` bytes were allocated in the epoch and `survived` bytes were
    /// promoted out of it. The next budget aims for `survived *
    /// NURSERY_SURVIVAL_MULTIPLE`: it grows at once when survival is high and
    /// decays by halves when it is low.
    pub(crate) fn note_young_collection(&mut self, allocated: usize, survived: usize) {
        self.allocated_since_compaction = self.allocated_since_compaction.saturating_add(allocated);
        if allocated == 0 {
            return;
        }
        let current = self.nursery_budget();
        let desired = survived.saturating_mul(NURSERY_SURVIVAL_MULTIPLE);
        let next = if desired >= current {
            desired
        } else {
            (current + desired) / 2
        };
        self.nursery_budget = next.clamp(NURSERY_BUDGET_FLOOR, self.nursery_budget_ceiling());
    }

    /// What this safepoint should collect. A compaction copies every live
    /// object into fresh chunks, so it is paid for once tenured storage has
    /// grown by as much as the last compaction left alive (and by at least
    /// `COMPACT_MIN_PROMOTED_BYTES`), and not more often than every
    /// `COMPACT_MIN_INTERVAL` young collections.
    ///
    /// The longer backstop reclaims an old object that died on its own. It asks
    /// for a *full* collection, not a compaction: in a steady state that
    /// promotes nothing there is nothing to compact, and compacting anyway
    /// copied the whole live set to free nothing. Whether that full collection
    /// then compacts is decided from the fragmentation it leaves behind, by
    /// [`Heap::compaction_warranted`].
    pub fn next_collection(&mut self) -> SafepointCollection {
        self.young_before_collection = self.generation_counts().0;
        self.native_young_collections = self.native_young_collections.saturating_add(1);
        let threshold = (self.tenured_live_bytes / 100 * COMPACT_GROWTH_PERCENT)
            .max(COMPACT_MIN_PROMOTED_BYTES);
        let grown = self.promoted_since_compaction >= threshold;
        if grown && self.native_young_collections >= COMPACT_MIN_INTERVAL {
            self.native_young_collections = 0;
            return SafepointCollection::Compacting;
        }
        let allocated = self.allocated_since_compaction.saturating_add(self.nursery_bytes);
        let paid_for = self
            .tenured_live_bytes
            .saturating_mul(self.compact_backstop_multiple());
        if self.native_young_collections >= COMPACT_BACKSTOP_INTERVAL && allocated >= paid_for {
            self.native_young_collections = 0;
            return SafepointCollection::Full;
        }
        SafepointCollection::Young
    }

    /// The allocation multiple the backstop currently waits for.
    fn compact_backstop_multiple(&self) -> usize {
        self.compact_backstop_multiple
            .max(COMPACT_BACKSTOP_MULTIPLE_START)
    }

    /// Bytes of tenured storage on the old generation's free list: blocks a
    /// full collection reclaimed from old objects, which only a promotion of
    /// exactly that size, or a compaction, hands back. This is the storage a
    /// compaction would return to fresh allocation; dead *young* objects are
    /// not in it, because releasing the nursery already reclaims them.
    fn tenured_free_bytes(&self) -> usize {
        self.free
            .iter()
            .map(|(body, blocks)| {
                (body + zun_core::OBJECT_HEADER_SLOTS) * SLOT_SIZE * blocks.len()
            })
            .sum()
    }

    /// Tenured free storage as a percentage of the tenured storage in use:
    /// the share of a compaction's copy that would actually be reclaimed.
    ///
    /// The live figure is measured rather than read from `tenured_live_bytes`,
    /// which only a compaction updates.
    pub fn tenured_fragmentation_percent(&self) -> usize {
        let free = self.tenured_free_bytes();
        let live = self.compaction_plan().live_slots * SLOT_SIZE;
        let total = free + live;
        if total == 0 {
            return 0;
        }
        free * 100 / total
    }

    /// Whether compacting now would free enough storage to pay for copying the
    /// live set. Ask it right after a full collection: before one, an old
    /// object that has died is still marked live and counts as live storage.
    pub fn compaction_warranted(&self) -> bool {
        self.tenured_fragmentation_percent() >= COMPACT_MIN_FRAGMENTATION_PERCENT
    }

    /// Fold the outcome of a backstop full collection into the backstop
    /// multiple: one that found nothing worth compacting doubles it, one that
    /// compacted resets it. Either way the backstop is the point from which
    /// growth is measured again, so the counters restart here.
    pub fn note_backstop_collection(&mut self, compacted: bool) {
        if compacted {
            // `compact_impl` already reset the byte counters and recorded what
            // it left alive.
            self.compact_backstop_multiple = COMPACT_BACKSTOP_MULTIPLE_START;
            return;
        }
        self.compact_backstop_multiple = self
            .compact_backstop_multiple()
            .saturating_mul(2)
            .min(COMPACT_BACKSTOP_MAX_MULTIPLE);
        // A non-moving full collection does not go through `compact_impl`, so
        // record what it left alive here; without it the backstop would keep
        // measuring growth against the size of a compaction that may never have
        // run (0 bytes on a heap that has only ever evacuated), and so fire
        // again on the very next `COMPACT_BACKSTOP_INTERVAL` collections.
        self.tenured_live_bytes = self.compaction_plan().live_slots * SLOT_SIZE;
        self.promoted_since_compaction = 0;
        self.allocated_since_compaction = 0;
    }

    /// Calculate the amount of live object storage, and how many records are
    /// reclaimable.
    ///
    /// This is the first plan-phase primitive for future compaction. It has no
    /// side effects and deliberately does not relocate or rewrite references.
    ///
    /// Dead records are counted but not measured. An object's size lives in its
    /// own header now, and a dead record's storage has been swept: it may have
    /// been released (a null address), poisoned, or handed to a new object, so
    /// its header is no longer its own to read. No caller needed the figure --
    /// both production callers read `live_slots` only.
    pub fn compaction_plan(&self) -> CompactionPlan {
        self.records.iter().fold(
            CompactionPlan {
                live_objects: 0,
                reclaimable_objects: 0,
                live_slots: 0,
            },
            |mut plan, record| {
                if record.alive {
                    plan.live_objects += 1;
                    plan.live_slots += record.total_slots();
                } else {
                    plan.reclaimable_objects += 1;
                }
                plan
            },
        )
    }

    /// Compact live objects into fresh chunks and rewrite all heap-owned
    /// references before the old chunks are released.
    ///
    /// # Safety
    /// The caller must stop all managed execution and rewrite any native/JIT
    /// roots separately using the forwarding map before resuming execution.
    /// `roots` must contain every interpreter root, and `ref_slots` must
    /// describe every managed reference field in each object type.
    pub unsafe fn compact(
        &mut self,
        roots: &mut [Obj],
        ref_slots: &dyn Fn(u32) -> std::rc::Rc<[usize]>,
    ) -> CompactionResult {
        unsafe { self.compact_impl(roots, ref_slots, &[], None) }
    }

    /// Compact while also rewriting the reference slots of one stopped JIT
    /// frame selected by its program counter and stack pointer.
    pub unsafe fn compact_with_native_frame(
        &mut self,
        roots: &mut [Obj],
        ref_slots: &dyn Fn(u32) -> std::rc::Rc<[usize]>,
        registry: &StackMapRegistry,
        pc: usize,
        sp: *mut u8,
    ) -> CompactionResult {
        let frames = [StoppedNativeFrame { registry, pc, sp }];
        unsafe { self.compact_impl(roots, ref_slots, &frames, None) }
    }

    /// Compact while rewriting all stopped native frames supplied by the
    /// runtime's stop-the-world coordinator.
    pub unsafe fn compact_with_native_frames(
        &mut self,
        roots: &mut [Obj],
        ref_slots: &dyn Fn(u32) -> std::rc::Rc<[usize]>,
        frames: &[StoppedNativeFrame<'_>],
    ) -> CompactionResult {
        unsafe { self.compact_impl(roots, ref_slots, frames, None) }
    }

    /// Compact using every native frame currently registered by the runtime's
    /// stop-the-world coordinator.
    ///
    /// # Safety
    /// The caller must stop managed execution and ensure that every registered
    /// frame remains stopped until this method returns. Each registration must
    /// point to a live [`StackMapRegistry`] and stack memory described by it.
    pub unsafe fn compact_with_registered_native_frames(
        &mut self,
        roots: &mut [Obj],
        ref_slots: &dyn Fn(u32) -> std::rc::Rc<[usize]>,
    ) -> CompactionResult {
        with_active_native_frames(|active| {
            let frames: Vec<_> = active
                .iter()
                .map(|frame| StoppedNativeFrame {
                    registry: unsafe { &*frame.registry },
                    pc: frame.pc,
                    sp: frame.sp,
                })
                .collect();
            unsafe { self.compact_with_native_frames(roots, ref_slots, &frames) }
        })
    }

    /// Compact and invoke `on_relocation` while the forwarding map is valid.
    ///
    /// The callback runs after heap and stopped-native references have been
    /// rewritten, but before the old chunks are released. This is the safe
    /// bridge for owners of managed values that are not stored in the heap.
    ///
    /// # Safety
    /// The caller must stop all managed execution and ensure that the callback
    /// rewrites every external managed reference before it returns.
    pub unsafe fn compact_with_relocation(
        &mut self,
        roots: &mut [Obj],
        ref_slots: &dyn Fn(u32) -> std::rc::Rc<[usize]>,
        on_relocation: &mut dyn FnMut(&RelocationMap),
    ) -> CompactionResult {
        unsafe { self.compact_impl(roots, ref_slots, &[], Some(on_relocation)) }
    }

    unsafe fn compact_impl(
        &mut self,
        roots: &mut [Obj],
        ref_slots: &dyn Fn(u32) -> std::rc::Rc<[usize]>,
        native_frames: &[StoppedNativeFrame<'_>],
        mut on_relocation: Option<&mut dyn FnMut(&RelocationMap)>,
    ) -> CompactionResult {
        fn allocate(chunks: &mut Vec<Box<[u64]>>, cursor: &mut usize, slots: usize) -> *mut u64 {
            if chunks.is_empty() || *cursor + slots > CHUNK_SLOTS {
                chunks.push(vec![0u64; CHUNK_SLOTS].into_boxed_slice());
                *cursor = 0;
            }
            let chunk = chunks.last_mut().expect("just pushed a chunk");
            let base = unsafe { chunk.as_mut_ptr().add(*cursor) };
            *cursor += slots;
            base
        }

        let mut new_chunks = Vec::new();
        let mut new_cursor = 0;
        let mut relocation = RelocationMap::new();
        self.promoted_since_compaction = 0;
        self.allocated_since_compaction = 0;
        let mut moved_objects = 0;
        let mut live_bytes = 0usize;
        let mut still_young: Vec<usize> = Vec::new();
        for (idx, record) in self.records.iter_mut().enumerate() {
            if !record.alive {
                continue;
            }
            if record.generation == records::Generation::Young {
                still_young.push(idx);
            }
            let slots = record.total_slots();
            let old = record.addr;
            let new = allocate(&mut new_chunks, &mut new_cursor, slots);
            live_bytes += slots * std::mem::size_of::<u64>();
            unsafe {
                std::ptr::copy_nonoverlapping(old, new, slots);
            }
            relocation.insert_addresses(old as usize, new as usize);
            record.addr = new;
            moved_objects += 1;
        }

        for root in roots {
            let address = root.addr() as usize;
            let mapped = relocation.relocate_address(address);
            if mapped != address {
                *root = unsafe { Obj::from_addr(mapped as *mut u64) };
            }
        }
        let mut rewritten_references = self.rewrite_all_references(&relocation, ref_slots);
        rewritten_references += unsafe { rewrite_native_roots(&relocation) };
        for frame in native_frames {
            rewritten_references += unsafe {
                frame
                    .registry
                    .rewrite_slots_at(frame.pc, frame.sp, &relocation)
            };
        }
        if let Some(callback) = on_relocation.as_mut() {
            callback(&relocation);
        }
        let dead: Vec<usize> = self
            .records
            .iter()
            .enumerate()
            .filter(|(_, record)| !record.alive && !record.addr.is_null())
            .map(|(idx, _)| idx)
            .collect();
        // Every live object was copied into `new_chunks`, so both the old
        // tenured chunks and the whole nursery are now free storage. Dead
        // records lose their address and become reusable at a fresh one; the
        // address-preserving free list cannot survive this.
        self.free.clear();
        self.free_nursery.clear();
        for idx in dead {
            self.release_record_storage(idx);
        }
        self.chunks = new_chunks;
        self.cursor = new_cursor;
        self.reset_nursery();
        // A record that is still young (compaction without a preceding full
        // collection) now lives in tenured storage but remains a young record:
        // the next young collection must still see it.
        self.young_outside_nursery = !still_young.is_empty();
        self.nursery_records = still_young;
        self.tenured_live_bytes = live_bytes;
        if self.verify_barriers.0 {
            self.verify_address_invariant();
        }
        CompactionResult {
            moved_objects,
            rewritten_references,
        }
    }

    /// Run a full collection and immediately compact its survivors.
    ///
    /// This is opt-in until the runtime has a stop-the-world coordinator for
    /// every native/JIT frame. Native roots must be rewritten separately while
    /// stopped; `roots` contains the interpreter roots owned by this call.
    #[allow(clippy::ptr_arg)] // `roots` is the fixed VM<->GC boundary buffer
    pub unsafe fn collect_and_compact(
        &mut self,
        roots: &mut Vec<Obj>,
        ref_slots: &dyn Fn(u32) -> std::rc::Rc<[usize]>,
    ) -> CollectionCompactionResult {
        let mark_roots = roots.clone();
        let reclaimed_objects = unsafe { self.collect(&mark_roots, ref_slots) };
        let compacted = unsafe { self.compact(roots, ref_slots) };
        CollectionCompactionResult {
            reclaimed_objects,
            moved_objects: compacted.moved_objects,
            rewritten_references: compacted.rewritten_references,
        }
    }

    /// Run mark/sweep and compact while exposing the forwarding map to an
    /// owner of managed values stored outside the heap.
    ///
    /// # Safety
    /// The caller must stop managed execution and rewrite every external
    /// managed reference from the callback before it returns.
    #[allow(clippy::ptr_arg)] // `roots` is the fixed VM<->GC boundary buffer
    pub unsafe fn collect_and_compact_with_relocation(
        &mut self,
        roots: &mut Vec<Obj>,
        ref_slots: &dyn Fn(u32) -> std::rc::Rc<[usize]>,
        on_relocation: &mut dyn FnMut(&RelocationMap),
    ) -> CollectionCompactionResult {
        let mark_roots = roots.clone();
        let reclaimed_objects = unsafe { self.collect(&mark_roots, ref_slots) };
        let compacted = unsafe { self.compact_with_relocation(roots, ref_slots, on_relocation) };
        CollectionCompactionResult {
            reclaimed_objects,
            moved_objects: compacted.moved_objects,
            rewritten_references: compacted.rewritten_references,
        }
    }

    /// Run mark/sweep and compaction using interpreter roots plus every
    /// stopped native frame currently registered at the GC boundary.
    ///
    /// # Safety
    /// The caller must stop managed execution and keep every registered frame,
    /// stack-map registry, and stack pointer valid until this method returns.
    pub unsafe fn collect_and_compact_with_registered_native_frames(
        &mut self,
        roots: &mut Vec<Obj>,
        ref_slots: &dyn Fn(u32) -> std::rc::Rc<[usize]>,
    ) -> CollectionCompactionResult {
        with_active_native_frames(|active| {
            let frames: Vec<_> = active
                .iter()
                .map(|frame| StoppedNativeFrame {
                    registry: unsafe { &*frame.registry },
                    pc: frame.pc,
                    sp: frame.sp,
                })
                .collect();
            unsafe { self.collect_and_compact_with_native_frames(roots, ref_slots, &frames) }
        })
    }

    /// Run mark/sweep and compaction using an explicit stop-the-world frame
    /// list supplied by the runtime coordinator.
    ///
    /// # Safety
    /// Every frame must remain stopped and valid, with a live registry and a
    /// stack pointer covered by its stack map, until this method returns.
    #[allow(clippy::ptr_arg)] // `roots` is the fixed VM<->GC boundary buffer
    pub unsafe fn collect_and_compact_with_native_frames(
        &mut self,
        roots: &mut Vec<Obj>,
        ref_slots: &dyn Fn(u32) -> std::rc::Rc<[usize]>,
        frames: &[StoppedNativeFrame<'_>],
    ) -> CollectionCompactionResult {
        let mut mark_roots = roots.clone();
        append_native_roots(&mut mark_roots);
        for frame in frames {
            mark_roots.extend(unsafe { frame.registry.roots_at(frame.pc, frame.sp) });
        }
        let reclaimed_objects = unsafe { self.collect(&mark_roots, ref_slots) };
        let compacted = unsafe { self.compact_with_native_frames(roots, ref_slots, frames) };
        CollectionCompactionResult {
            reclaimed_objects,
            moved_objects: compacted.moved_objects,
            rewritten_references: compacted.rewritten_references,
        }
    }

    /// Rewrite managed references stored in object fields using a forwarding
    /// map. This is the object-heap portion of a future relocate phase;
    /// interpreter roots, side tables, and native stack-map slots are handled
    /// by their respective owners before compaction is enabled.
    pub fn rewrite_object_references(
        &mut self,
        relocation: &RelocationMap,
        ref_slots: &dyn Fn(u32) -> std::rc::Rc<[usize]>,
    ) -> usize {
        self.rewrite_object_references_impl(relocation, ref_slots, false)
    }

    /// `evacuating` is the young evacuating collection, which calls this before
    /// its sweep: an unmarked young record is about to be swept, so its fields
    /// are never read again and rewriting them (a layout lookup per dead object)
    /// is wasted work.
    fn rewrite_object_references_impl(
        &mut self,
        relocation: &RelocationMap,
        ref_slots: &dyn Fn(u32) -> std::rc::Rc<[usize]>,
        evacuating: bool,
    ) -> usize {
        let mut rewritten = 0;
        for record in self.records.iter().filter(|record| {
            record.alive
                && (!evacuating
                    || record.marked
                    || record.generation == records::Generation::Old)
        }) {
            let object = Obj(record.addr);
            for &field in ref_slots(object.type_rid()).iter() {
                let slot = unsafe { object.addr().add(zun_core::OBJECT_HEADER_SLOTS + field) };
                if unsafe { relocation.rewrite_slot(slot) } {
                    rewritten += 1;
                }
            }
        }
        rewritten
    }

    /// Rewrite strong object references held by collection side tables. Hashes
    /// remain valid because object identity hashes are stored independently of
    /// addresses; weak tables and iterator/handle state need separate passes.
    pub fn rewrite_auxiliary_references(&mut self, relocation: &RelocationMap) -> usize {
        let map = |address| relocation.relocate_address(address);
        let mut rewritten = 0;
        let arrays = std::mem::take(&mut self.arrays);
        let mut mapped_arrays = HashMap::with_capacity_and_hasher(arrays.len(), Default::default());
        for (address, mut array) in arrays {
            let mapped = map(address);
            if mapped != address {
                rewritten += 1;
            }
            rewritten += array.rewrite_object_references(map);
            mapped_arrays.insert(mapped, array);
        }
        self.arrays = mapped_arrays;

        let any_fields = std::mem::take(&mut self.any_fields);
        let mut mapped_any_fields = HashMap::with_capacity_and_hasher(any_fields.len(), Default::default());
        for (address, mut fields) in any_fields {
            let mapped = map(address);
            if mapped != address {
                rewritten += 1;
            }
            for value in fields.values_mut() {
                if let Some(old) = value.as_object() {
                    let new = map(old);
                    if new != old {
                        *value = value.map_object_address(|_| new);
                        rewritten += 1;
                    }
                }
            }
            mapped_any_fields.insert(mapped, fields);
        }
        self.any_fields = mapped_any_fields;

        self.function_cells = None;
        let objects = std::mem::take(&mut self.dynamic_objects);
        let mut mapped_objects = HashMap::with_capacity_and_hasher(objects.len(), Default::default());
        for (address, mut object) in objects {
            let mapped = map(address);
            if mapped != address {
                rewritten += 1;
            }
            rewritten += object.rewrite_object_references(map);
            mapped_objects.insert(mapped, object);
        }
        self.dynamic_objects = mapped_objects;

        let maps = std::mem::take(&mut self.maps);
        let mut mapped_maps = HashMap::with_capacity_and_hasher(maps.len(), Default::default());
        for (address, mut map_storage) in maps {
            let mapped = map(address);
            if mapped != address {
                rewritten += 1;
            }
            rewritten += map_storage.rewrite_object_references(map);
            mapped_maps.insert(mapped, map_storage);
        }
        self.maps = mapped_maps;

        let sets = std::mem::take(&mut self.sets);
        let mut mapped_sets = HashMap::with_capacity_and_hasher(sets.len(), Default::default());
        for (address, mut set_storage) in sets {
            let mapped = map(address);
            if mapped != address {
                rewritten += 1;
            }
            rewritten += set_storage.rewrite_object_references(map);
            mapped_sets.insert(mapped, set_storage);
        }
        self.sets = mapped_sets;
        rewritten
    }

    /// Rewrite strong references in iterator and typed-view side tables,
    /// including their address-keyed indexes and object header fields.
    pub fn rewrite_iterator_references(&mut self, relocation: &RelocationMap) -> usize {
        fn relocated(relocation: &RelocationMap, object: Obj) -> Obj {
            unsafe {
                Obj::from_addr(relocation.relocate_address(object.addr() as usize) as *mut u64)
            }
        }

        let mut rewritten = 0;
        let mut arrays = std::mem::take(&mut self.array_iterators);
        let mut new_arrays = HashMap::with_capacity_and_hasher(arrays.len(), Default::default());
        for (address, (array, state)) in arrays.drain() {
            let iterator = unsafe { Obj::from_addr(address as *mut u64) };
            let new_iterator = relocated(relocation, iterator);
            let new_array = relocated(relocation, array);
            if new_iterator.addr() != iterator.addr() {
                rewritten += 1;
            }
            if new_array.addr() != array.addr() {
                rewritten += 1;
            }
            new_iterator.set_field(0, new_array.addr() as u64);
            new_arrays.insert(new_iterator.addr() as usize, (new_array, state));
        }
        self.array_iterators = new_arrays;

        let mut sets = std::mem::take(&mut self.set_iterators);
        let mut new_sets = HashMap::with_capacity_and_hasher(sets.len(), Default::default());
        for (address, (set, state)) in sets.drain() {
            let iterator = unsafe { Obj::from_addr(address as *mut u64) };
            let new_iterator = relocated(relocation, iterator);
            let new_set = relocated(relocation, set);
            if new_iterator.addr() != iterator.addr() {
                rewritten += 1;
            }
            if new_set.addr() != set.addr() {
                rewritten += 1;
            }
            new_iterator.set_field(0, new_set.addr() as u64);
            new_sets.insert(new_iterator.addr() as usize, (new_set, state));
        }
        self.set_iterators = new_sets;

        let mut maps = std::mem::take(&mut self.map_iterators);
        let mut new_maps = HashMap::with_capacity_and_hasher(maps.len(), Default::default());
        for (address, (map, state)) in maps.drain() {
            let iterator = unsafe { Obj::from_addr(address as *mut u64) };
            let new_iterator = relocated(relocation, iterator);
            let new_map = relocated(relocation, map);
            if new_iterator.addr() != iterator.addr() {
                rewritten += 1;
            }
            if new_map.addr() != map.addr() {
                rewritten += 1;
            }
            new_iterator.set_field(0, new_map.addr() as u64);
            new_maps.insert(new_iterator.addr() as usize, (new_map, state));
        }
        self.map_iterators = new_maps;

        let mut views = std::mem::take(&mut self.typed_views);
        let mut new_views = HashMap::with_capacity_and_hasher(views.len(), Default::default());
        for (address, (buffer, view)) in views.drain() {
            let object = unsafe { Obj::from_addr(address as *mut u64) };
            let new_object = relocated(relocation, object);
            let new_buffer = relocated(relocation, buffer);
            if new_object.addr() != object.addr() {
                rewritten += 1;
            }
            if new_buffer.addr() != buffer.addr() {
                rewritten += 1;
            }
            new_object.set_field(0, new_buffer.addr() as u64);
            new_views.insert(new_object.addr() as usize, (new_buffer, view));
        }
        self.typed_views = new_views;
        rewritten
    }

    /// Relocate weak metadata without changing its weak/ephemeron liveness
    /// rules. Targets are translated only so the next collection can still
    /// observe the same registrations after object movement.
    fn rewrite_weak_lists(&mut self, relocation: &RelocationMap) -> usize {
        let map = |address: usize| relocation.relocate_address(address);
        let mut rewritten = 0;
        for weak in &mut self.weak_refs {
            if let Some(target) = weak.target {
                let mapped = map(target);
                if mapped != target {
                    rewritten += 1;
                    weak.target = Some(mapped);
                }
            }
        }
        for ephemeron in &mut self.weak_maps {
            for (key, value) in &mut ephemeron.entries {
                let mapped_key = map(*key);
                let mapped_value = map(*value);
                if mapped_key != *key {
                    rewritten += 1;
                    *key = mapped_key;
                }
                if mapped_value != *value {
                    rewritten += 1;
                    *value = mapped_value;
                }
            }
        }
        for finalizer in &mut self.finalizers {
            let mapped = map(finalizer.target);
            if mapped != finalizer.target {
                rewritten += 1;
                finalizer.target = mapped;
            }
            if let Some(address) = finalizer.held.as_object() {
                let mapped_held = map(address);
                if mapped_held != address {
                    rewritten += 1;
                    finalizer.held = zun_core::Any::object(mapped_held);
                }
            }
            if finalizer.unregister_token != 0 {
                let mapped_token = map(finalizer.unregister_token);
                if mapped_token != finalizer.unregister_token {
                    rewritten += 1;
                    finalizer.unregister_token = mapped_token;
                }
            }
            if finalizer.registry != 0 {
                let mapped_registry = map(finalizer.registry);
                if mapped_registry != finalizer.registry {
                    rewritten += 1;
                    finalizer.registry = mapped_registry;
                }
            }
            if let Some(callback) = finalizer.callback {
                if let Some(environment) = callback.environment() {
                    let mapped_environment = map(environment);
                    if mapped_environment != environment {
                        rewritten += 1;
                        // `relocate_environment`, not `new`: it preserves the
                        // bound discriminant, so a bound callback stays bound.
                        finalizer.callback =
                            Some(callback.relocate_environment(Some(mapped_environment)));
                    }
                }
            }
        }
        for record in &mut self.finalization_queue {
            if let Some(address) = record.held.as_object() {
                let mapped_held = map(address);
                if mapped_held != address {
                    rewritten += 1;
                    record.held = zun_core::Any::object(mapped_held);
                }
            }
            if let Some(callback) = record.callback {
                if let Some(environment) = callback.environment() {
                    let mapped_environment = map(environment);
                    if mapped_environment != environment {
                        rewritten += 1;
                        record.callback =
                            Some(callback.relocate_environment(Some(mapped_environment)));
                    }
                }
            }
        }
        let registries = std::mem::take(&mut self.finalization_registries);
        let mut mapped_registries = HashMap::with_capacity_and_hasher(registries.len(), Default::default());
        for (owner, mut cleanup) in registries {
            let mapped_owner = map(owner);
            if mapped_owner != owner {
                rewritten += 1;
            }
            if let Some(environment) = cleanup.environment() {
                let mapped_environment = map(environment);
                if mapped_environment != environment {
                    rewritten += 1;
                    cleanup = cleanup.relocate_environment(Some(mapped_environment));
                }
            }
            mapped_registries.insert(mapped_owner, cleanup);
        }
        self.finalization_registries = mapped_registries;
        rewritten
    }

    /// Relocate weak metadata without changing its weak/ephemeron liveness
    /// rules (see [`Heap::rewrite_weak_lists`]) and re-key the weak-owner
    /// indexes.
    pub fn rewrite_weak_references(&mut self, relocation: &RelocationMap) -> usize {
        self.rewrite_weak_lists(relocation) + self.rewrite_weak_owner_keys(relocation)
    }

    /// Re-key the address-indexed weak-owner tables.
    fn rewrite_weak_owner_keys(&mut self, relocation: &RelocationMap) -> usize {
        let map = |address: usize| relocation.relocate_address(address);
        let mut rewritten = 0;
        let owners = std::mem::take(&mut self.weak_map_objects);
        let mut mapped_owners = HashMap::with_capacity_and_hasher(owners.len(), Default::default());
        for (owner, id) in owners {
            let mapped = map(owner);
            if mapped != owner {
                rewritten += 1;
            }
            mapped_owners.insert(mapped, id);
        }
        self.weak_map_objects = mapped_owners;
        let node_buffers = std::mem::take(&mut self.node_buffers);
        self.node_buffers = node_buffers
            .into_iter()
            .map(|owner| {
                let mapped = map(owner);
                if mapped != owner {
                    rewritten += 1;
                }
                mapped
            })
            .collect();
        let weak_sets = std::mem::take(&mut self.weak_set_objects);
        self.weak_set_objects = weak_sets
            .into_iter()
            .map(|owner| {
                let mapped = map(owner);
                if mapped != owner {
                    rewritten += 1;
                }
                mapped
            })
            .collect();
        let ref_owners = std::mem::take(&mut self.weak_ref_objects);
        let mut mapped_ref_owners = HashMap::with_capacity_and_hasher(ref_owners.len(), Default::default());
        for (owner, id) in ref_owners {
            let mapped = map(owner);
            if mapped != owner {
                rewritten += 1;
            }
            mapped_ref_owners.insert(mapped, id);
        }
        self.weak_ref_objects = mapped_ref_owners;
        rewritten
    }

    /// Rewrite remaining strong side-table state held by promises and
    /// proxies, including their address-keyed indexes.
    pub fn rewrite_runtime_references(&mut self, relocation: &RelocationMap) -> usize {
        self.rewrite_runtime_references_impl(relocation, true)
    }

    /// `remap_index` is false when the caller already moved each record and its
    /// `addr_index` entry itself (the evacuating collection does), where rebuilding
    /// the index would only re-insert every entry at the address it already has.
    fn rewrite_runtime_references_impl(
        &mut self,
        relocation: &RelocationMap,
        remap_index: bool,
    ) -> usize {
        let map = |address| relocation.relocate_address(address);
        let mut rewritten = 0;

        // Only side-table buffers are walked: an inline buffer's bytes are moved
        // with its object by the copy of its total slots, and hold no references.
        let buffers = std::mem::take(&mut self.buffers);
        let mut mapped_buffers = HashMap::with_capacity_and_hasher(buffers.len(), Default::default());
        for (address, buffer) in buffers {
            let mapped = map(address);
            if mapped != address {
                rewritten += 1;
            }
            mapped_buffers.insert(mapped, buffer);
        }
        self.buffers = mapped_buffers;

        let data_views = std::mem::take(&mut self.data_views);
        let mut mapped_data_views = HashMap::with_capacity_and_hasher(data_views.len(), Default::default());
        for (address, view) in data_views {
            let mapped = map(address);
            if mapped != address {
                rewritten += 1;
            }
            let object = unsafe { Obj::from_addr(mapped as *mut u64) };
            let old_buffer = object.field(0) as usize;
            let new_buffer = map(old_buffer);
            if new_buffer != old_buffer {
                object.set_field(0, new_buffer as u64);
                rewritten += 1;
            }
            mapped_data_views.insert(mapped, view);
        }
        self.data_views = mapped_data_views;

        let dates = std::mem::take(&mut self.dates);
        let mut mapped_dates = HashMap::with_capacity_and_hasher(dates.len(), Default::default());
        for (address, value) in dates {
            let mapped = map(address);
            if mapped != address {
                rewritten += 1;
            }
            mapped_dates.insert(mapped, value);
        }
        self.dates = mapped_dates;

        let errors = std::mem::take(&mut self.errors);
        let mut mapped_errors = HashMap::with_capacity_and_hasher(errors.len(), Default::default());
        for (address, value) in errors {
            let mapped = map(address);
            if mapped != address {
                rewritten += 1;
            }
            mapped_errors.insert(mapped, value);
        }
        self.errors = mapped_errors;

        let regexes = std::mem::take(&mut self.regexes);
        let mut mapped_regexes = HashMap::with_capacity_and_hasher(regexes.len(), Default::default());
        for (address, value) in regexes {
            let mapped = map(address);
            if mapped != address {
                rewritten += 1;
            }
            mapped_regexes.insert(mapped, value);
        }
        self.regexes = mapped_regexes;

        let bigints = std::mem::take(&mut self.bigints);
        let mut mapped_bigints = HashMap::with_capacity_and_hasher(bigints.len(), Default::default());
        for (address, value) in bigints {
            let mapped = map(address);
            if mapped != address {
                rewritten += 1;
            }
            mapped_bigints.insert(mapped, value);
        }
        self.bigints = mapped_bigints;

        if remap_index {
            let records = &mut self.records;
            for record in records.iter_mut().filter(|record| record.alive) {
                let address = record.addr as usize;
                let mapped = map(address);
                if mapped != address {
                    rewritten += 1;
                    record.addr = mapped as *mut u64;
                }
            }
            // The index holds nursery and tenured addresses in different
            // structures, and a relocated address may change which one it
            // belongs in (a nursery object compacted into tenured storage), so
            // every entry is read out and re-inserted at its mapped address.
            let entries = self.addr_index.entries();
            self.addr_index.clear_entries();
            for (address, index) in entries {
                self.addr_index.insert(map(address), index);
            }
        }
        self.remembered_set = self
            .remembered_set
            .iter()
            .map(|&address| map(address))
            .collect();
        self.last_remembered = 0;

        let promises = std::mem::take(&mut self.promises);
        let mut mapped_promises = HashMap::with_capacity_and_hasher(promises.len(), Default::default());
        for (address, mut promise) in promises {
            let mapped_address = map(address);
            if mapped_address != address {
                rewritten += 1;
            }
            rewritten += promise.rewrite_object_references(map);
            mapped_promises.insert(mapped_address, promise);
        }
        self.promises = mapped_promises;

        let proxies = std::mem::take(&mut self.proxies);
        let mut mapped_proxies = HashMap::with_capacity_and_hasher(proxies.len(), Default::default());
        for (address, proxy) in proxies {
            let mapped_address = map(address);
            let target = unsafe { Obj::from_addr(map(proxy.target.addr() as usize) as *mut u64) };
            let handler = unsafe { Obj::from_addr(map(proxy.handler.addr() as usize) as *mut u64) };
            if mapped_address != address {
                rewritten += 1;
            }
            if target.addr() != proxy.target.addr() {
                rewritten += 1;
            }
            if handler.addr() != proxy.handler.addr() {
                rewritten += 1;
            }
            mapped_proxies.insert(
                mapped_address,
                proxies::ProxyRecord {
                    target,
                    handler,
                    revoked: proxy.revoked,
                    callable: proxy.callable,
                    constructor: proxy.constructor,
                },
            );
        }
        self.proxies = mapped_proxies;
        rewritten
    }

    /// Run every heap-owned relocation pass in dependency order.
    ///
    /// Native roots and stopped JIT frames are intentionally not implicit:
    /// callers must invoke [`rewrite_native_roots`] and
    /// [`StackMapRegistry::rewrite_slots_at`] while those frames are stopped.
    pub fn rewrite_all_references(
        &mut self,
        relocation: &RelocationMap,
        ref_slots: &dyn Fn(u32) -> std::rc::Rc<[usize]>,
    ) -> usize {
        self.rewrite_all_references_impl(relocation, ref_slots, false)
    }

    /// Rewrite the heap-owned roots: the realm global, the class-statics object
    /// and the flat static store. Every relocation does this, young or full.
    pub(crate) fn rewrite_global_roots(&mut self, relocation: &RelocationMap) -> usize {
        let mut rewritten = 0;
        if let Some(object) = self.global_object {
            let mapped = relocation.relocate(object);
            if mapped != object {
                self.global_object = Some(mapped);
                rewritten += 1;
            }
        }
        if let Some(object) = self.module_scope {
            let mapped = relocation.relocate(object);
            if mapped != object {
                self.module_scope = Some(mapped);
                rewritten += 1;
            }
        }
        if let Some(object) = self.statics {
            let mapped = relocation.relocate(object);
            if mapped != object {
                self.statics = Some(mapped);
                rewritten += 1;
            }
        }
        for cell in self.symbol_cells.values_mut() {
            let mapped = relocation.relocate(*cell);
            if mapped != *cell {
                *cell = mapped;
                rewritten += 1;
            }
        }
        rewritten
            + self
                .static_store
                .rewrite_object_references(|address| relocation.relocate_address(address))
    }

    /// Shared body of the full and the evacuating relocation; see
    /// `rewrite_object_references_impl` and `rewrite_runtime_references_impl`.
    pub(crate) fn rewrite_all_references_impl(
        &mut self,
        relocation: &RelocationMap,
        ref_slots: &dyn Fn(u32) -> std::rc::Rc<[usize]>,
        evacuating: bool,
    ) -> usize {
        let rewritten = self.rewrite_global_roots(relocation);
        rewritten
            + self.rewrite_object_references_impl(relocation, ref_slots, evacuating)
            + self.rewrite_auxiliary_references(relocation)
            + self.rewrite_generator_frames(relocation)
            + self.rewrite_generator_states(relocation)
            + self.rewrite_iterator_references(relocation)
            + self.rewrite_weak_references(relocation)
            + self.rewrite_runtime_references_impl(relocation, !evacuating)
    }

    /// Return the number of live objects in each generation.
    pub fn generation_counts(&self) -> (usize, usize) {
        (self.young_live, self.old_live)
    }

    /// The fold [`Heap::generation_counts`] replaced: the authoritative answer,
    /// at O(records). Only the backstop and its tests call it.
    fn generation_counts_scan(&self) -> (usize, usize) {
        self.records
            .iter()
            .filter(|record| record.alive)
            .fold((0, 0), |(young, old), record| match record.generation {
                records::Generation::Young => (young + 1, old),
                records::Generation::Old => (young, old + 1),
            })
    }

    /// `(maintained, scanned)` when the two disagree, so a site that forgets to
    /// adjust a counter fails a test instead of skewing the collection cadence
    /// quietly. Cheap enough for every GC test to call; not for production.
    pub fn verify_generation_counts(&self) -> Option<((usize, usize), (usize, usize))> {
        let scanned = self.generation_counts_scan();
        (scanned != self.generation_counts()).then_some((self.generation_counts(), scanned))
    }

    /// A record just became live and young: at allocation, or when a dead
    /// record's storage is handed to a new object.
    /// Record that `object` may own a row in an address-keyed side table, so a
    /// young collection that does not visit it individually still drops that
    /// row. A no-op for an object outside the nursery, which is swept the long
    /// way. Deliberately over-inclusive -- see [`Heap::young_side_owners`].
    pub(crate) fn note_side_table_owner(&mut self, object: Obj) {
        let address = object.addr() as usize;
        if self.addr_index.in_nursery(address) {
            self.young_side_owners.push(address);
        }
    }

    /// Every young side-table owner recorded since the last nursery reset,
    /// taken out so the caller can walk it while holding `&mut self`.
    pub(crate) fn take_young_side_owners(&mut self) -> Vec<usize> {
        std::mem::take(&mut self.young_side_owners)
    }

    /// Young objects that own a side-table row and are **not** in
    /// `young_side_owners`.
    ///
    /// The completeness check that makes the list safe to sweep from. While
    /// records are still the oracle this is pure verification; once a young
    /// collection stops visiting dead objects individually, a gap here is a
    /// row inherited by whatever is allocated at the same address next. Empty
    /// is the only acceptable answer.
    pub fn verify_young_side_owners(&self) -> Vec<usize> {
        let announced: std::collections::HashSet<usize> =
            self.young_side_owners.iter().copied().collect();
        self.records
            .iter()
            .filter(|record| {
                record.alive
                    && !record.addr.is_null()
                    && record.generation == records::Generation::Young
            })
            .map(|record| record.addr as usize)
            .filter(|&address| self.addr_index.in_nursery(address))
            .filter(|address| !announced.contains(address))
            .filter(|&address| self.owns_side_table_row(address))
            .collect()
    }

    /// Whether any address-keyed side table holds a row for `address`. Public
    /// so a test can assert the sweep left none behind for a dead object.
    pub fn has_any_side_table_row(&self, address: usize) -> bool {
        self.owns_side_table_row(address)
    }

    /// Whether any address-keyed side table holds a row for `address`.
    fn owns_side_table_row(&self, address: usize) -> bool {
        // A `HashSet` answers `contains`, a `HashMap` `contains_key`; the two
        // kinds are listed apart rather than unified, so adding a table to the
        // wrong list fails to compile.
        macro_rules! maps_hold {
            ($($table:ident),*) => { $( self.$table.contains_key(&address) || )* false };
        }
        macro_rules! sets_hold {
            ($($table:ident),*) => { $( self.$table.contains(&address) || )* false };
        }
        maps_hold!(
            dynamic_objects, any_fields, arrays, buffers, data_views, typed_views,
            array_iterators, generator_frames, generator_states, set_iterators,
            map_iterators, dates, errors, maps, sets, weak_map_objects,
            weak_ref_objects, promises, regexes, bigints, proxies,
            finalization_registries
        ) || sets_hold!(node_buffers, weak_set_objects)
    }

    pub(crate) fn note_record_born(&mut self) {
        self.young_live += 1;
    }

    /// A live record just died. Takes the generation it was in, because the
    /// caller has already read the record.
    pub(crate) fn note_record_died(&mut self, generation: records::Generation) {
        let counter = match generation {
            records::Generation::Young => &mut self.young_live,
            records::Generation::Old => &mut self.old_live,
        };
        *counter = counter.saturating_sub(1);
    }

    /// Move a live record to the old generation. A no-op on a record that is
    /// already old, which is why this is a method and not two `+= 1`s: two of
    /// the three promotion sites can see a record that is already old.
    pub(crate) fn promote_record(&mut self, idx: usize) {
        if self.records[idx].generation == records::Generation::Young {
            self.records[idx].generation = records::Generation::Old;
            self.young_live = self.young_live.saturating_sub(1);
            self.old_live += 1;
        }
    }

    /// Store a raw field and record an old-to-young reference when applicable.
    /// The caller has already resolved the field's metadata; this helper only
    /// owns the GC write-barrier bookkeeping.
    pub fn store_field(&mut self, owner: Obj, index: usize, value: u64, is_reference: bool) {
        owner.set_field(index, value);
        if is_reference {
            self.write_barrier(owner, value);
        }
    }

    /// Store an `Any` into a frozen-layout `any`-typed field slot. The value
    /// lives in the `any_fields` side table (an `Any` does not fit the 8-byte
    /// slot); the slot itself is left as a sentinel. An object-tagged payload is
    /// write-barriered like any other old-to-young reference.
    pub fn store_any_field(&mut self, owner: Obj, slot: usize, value: zun_core::Any) {
        // `or_insert_with` and not `or_default`: a recycled map from a dead
        // owner costs nothing, and allocating one per object was the whole
        // `any`-field surcharge on `new`.
        let spare = &mut self.spare_any_fields;
        let fresh = !self.any_fields.contains_key(&(owner.addr() as usize));
        self.any_fields
            .entry(owner.addr() as usize)
            .or_insert_with(|| spare.pop().unwrap_or_default())
            .insert(slot, value);
        if fresh {
            // A typed instance owns no side state until this: it must announce
            // itself, or a young collection that does not visit it leaves the
            // row for whatever is allocated at its address next.
            self.note_side_table_owner(owner);
        }
        if let Some(child) = value.as_object() {
            self.write_barrier(owner, child as u64);
        }
    }

    /// Read an `Any` from a frozen-layout `any`-typed field slot. An absent
    /// entry means the field was never assigned (JS `undefined`).
    pub fn load_any_field(&self, owner: Obj, slot: usize) -> Option<zun_core::Any> {
        self.any_fields
            .get(&(owner.addr() as usize))
            .and_then(|fields| fields.get(&slot).copied())
    }

    /// Whether "inside the nursery's reserved range" means "young". Sound only
    /// while nursery storage holds exactly the young objects: a reservation must
    /// exist, no chunk may lie outside it (`has_boxed`, read from the storage),
    /// no old object may sit in nursery chunks (`nursery_pinned`), and no young
    /// record may sit in tenured storage (`young_outside_nursery`).
    #[inline]
    fn address_barrier_sound(&self) -> bool {
        self.nursery_chunks.bounds().1 != 0
            && !self.nursery_pinned
            && !self.young_outside_nursery
            && !self.nursery_chunks.has_boxed()
    }

    /// Whether the barrier will actually take the address path: the invariant
    /// above, and the `ZUN_GC_FAST_BARRIER` switch that lets one binary measure
    /// both. Kept apart from `address_barrier_sound` so that a test about the
    /// invariant means the invariant, whichever path the switch selects.
    #[inline]
    fn address_barrier_taken(&self) -> bool {
        self.address_barrier_sound() && nursery::fast_barrier_enabled()
    }

    /// Apply the generational write barrier for a raw object reference.
    #[inline]
    pub fn write_barrier(&mut self, owner: Obj, value: u64) {
        // The address-only path. It is sound only while nursery storage holds
        // exactly the young objects: `nursery_pinned` (old objects promoted in
        // place still sit in nursery chunks) and `young_outside_nursery` (young
        // objects sit in tenured storage) are the two ways that stops being
        // true, and `span == 0` means there is no reserved range to compare to.
        let (base, span) = self.nursery_chunks.bounds();
        if self.address_barrier_taken() {
            // A young owner needs nothing, and is the common case.
            if (owner.addr() as usize).wrapping_sub(base) < span {
                return;
            }
            // The owner is old. Only a young child needs remembering.
            if (value as usize).wrapping_sub(base) >= span {
                return;
            }
            self.remember_owner(owner);
            return;
        }
        self.write_barrier_by_record(owner, value);
    }

    /// What a reference store of `value` into `owner` needs from the barrier,
    /// answered from the two addresses alone and without calling anything.
    ///
    /// This is [`Heap::write_barrier`]'s address path with its two outcomes
    /// named instead of acted on, for a caller that must keep its own fast path
    /// free of calls: the store thunk compiled code reaches is an `extern "C"`
    /// function, and one call in it that may unwind costs every store a frame
    /// pointer, an unwind-state store and six saved registers, whether or not
    /// the call is ever made. [`BarrierNeed::Unknown`] is every case the
    /// address test cannot answer; the caller then runs `write_barrier` itself.
    #[inline(always)]
    pub fn barrier_need(&self, owner: Obj, value: u64) -> BarrierNeed {
        if !(self.address_barrier_sound() && nursery::fast_barrier_known_enabled()) {
            return BarrierNeed::Unknown;
        }
        let (base, span) = self.nursery_chunks.bounds();
        // A young owner needs nothing, and is the common case.
        if (owner.addr() as usize).wrapping_sub(base) < span {
            return BarrierNeed::Nothing;
        }
        // The owner is old. Only a young child needs remembering.
        if (value as usize).wrapping_sub(base) >= span {
            return BarrierNeed::Nothing;
        }
        BarrierNeed::RememberOwner
    }

    /// Finish a store that [`Heap::barrier_need`] answered with
    /// [`BarrierNeed::RememberOwner`]: the address test has already found
    /// `owner` old and its new child young, so this goes straight to the
    /// remembered set, exactly as [`Heap::write_barrier`] does from there.
    #[inline]
    pub fn remember_old_owner(&mut self, owner: Obj) {
        self.remember_owner(owner);
    }

    /// The record-based barrier: sound whatever the heap's shape.
    #[inline(never)]
    fn write_barrier_by_record(&mut self, owner: Obj, value: u64) {
        // The owner is checked first: it is young in the common case, and then
        // the child's record is never looked up.
        let Some(owner_index) = self.addr_index.get(owner.addr() as usize) else {
            return;
        };
        let owner_record = &self.records[owner_index];
        if !owner_record.alive || owner_record.generation != records::Generation::Old {
            return;
        }
        let Some(child_index) = self.addr_index.get(value as usize) else {
            return;
        };
        let child = &self.records[child_index];
        if child.alive && child.generation == records::Generation::Young {
            self.remembered_set.insert(owner.addr() as usize);
        }
    }

    /// Remember `owner` if it is old, whatever it was handed. For a mutation
    /// the heap cannot observe value by value -- a `&mut` into a side table --
    /// the owner is conservatively treated as having received a young reference.
    pub fn remember_if_old(&mut self, owner: Obj) {
        let (base, span) = self.nursery_chunks.bounds();
        if self.address_barrier_taken() {
            if (owner.addr() as usize).wrapping_sub(base) >= span {
                self.remember_owner(owner);
            }
            return;
        }
        let Some(owner_index) = self.addr_index.get(owner.addr() as usize) else {
            return;
        };
        let owner_record = &self.records[owner_index];
        if owner_record.alive && owner_record.generation == records::Generation::Old {
            self.remembered_set.insert(owner.addr() as usize);
        }
    }

    /// Remember an owner the address test found old. The record is consulted
    /// only when the owner is not already remembered, so a hot owner costs one
    /// probe, and an address that is not a live object (a dead slot, or
    /// something the heap does not own) is still never remembered, as before.
    #[inline(never)]
    fn remember_owner(&mut self, owner: Obj) {
        let address = owner.addr() as usize;
        if address == self.last_remembered {
            return;
        }
        if self.remembered_set.contains(&address) {
            self.last_remembered = address;
            return;
        }
        // A new owner: the record check keeps a dead or non-object address out.
        if let Some(index) = self.addr_index.get(address) {
            if self.records[index].alive {
                self.remembered_set.insert(address);
                self.last_remembered = address;
            }
        }
    }

    /// Number of old objects currently recorded in the remembered set.
    pub fn remembered_set_len(&self) -> usize {
        self.remembered_set.len()
    }

    pub fn data_view_get_f64(
        &self,
        object: Obj,
        relative: usize,
        little_endian: bool,
    ) -> Option<f64> {
        let buffer = unsafe { Obj::from_addr(object.field(0) as *mut u64) };
        self.resolved_data_view(object)?.get_f64(
            &self.buffer_bytes(buffer)?,
            relative,
            little_endian,
        )
    }

    pub fn data_view_set_f64(
        &mut self,
        object: Obj,
        relative: usize,
        value: f64,
        little_endian: bool,
    ) -> Option<bool> {
        let buffer = unsafe { Obj::from_addr(object.field(0) as *mut u64) };
        let view = self.resolved_data_view(object)?;
        Some(view.set_f64(
            &mut self.buffer_bytes_mut(buffer)?,
            relative,
            value,
            little_endian,
        ))
    }
}

/// The answer of [`Heap::barrier_need`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BarrierNeed {
    /// The store needs no barrier work: the owner is young, or the child is not.
    Nothing,
    /// An old owner received a young child: [`Heap::remember_old_owner`] it.
    RememberOwner,
    /// The address test does not apply to this heap right now (or its switch
    /// has not been read yet): run [`Heap::write_barrier`].
    Unknown,
}

#[cfg(test)]
mod barrier_tests;
#[cfg(test)]
mod policy_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod string_sweep_tests;
#[cfg(test)]
mod runtime_kind_tests;
