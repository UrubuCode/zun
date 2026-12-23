use super::records::Generation;
use super::{
    Ephemeron, FinalizationId, FinalizerEntry, WeakIdentity, GeneratorState, Heap, Obj, Record, WeakMapId,
    WeakRefId, WeakSlot, CHUNK_SLOTS,
};

/// Written into every slot of released nursery memory under stress. The value
/// is non-canonical on x86-64, so a stale reference dereferenced as a pointer
/// faults at the stale read instead of reading plausible recycled data.
const POISON_SLOT: u64 = 0xDEAD_BEEF_DEAD_BEEF;

impl Heap {
    /// Turn released-memory poisoning on or off without touching the process
    /// environment. Takes effect at the next nursery release.
    pub fn set_poison_released_memory(&mut self, poison: bool) {
        self.poison_released_memory.0 = poison;
    }

    pub fn new() -> Self {
        Self::default()
    }

    pub(super) fn allocate_identity_hash(&mut self) -> u64 {
        if self.next_identity_hash == 0 {
            self.next_identity_hash = 1;
        }
        let hash = self.next_identity_hash;
        self.next_identity_hash = self
            .next_identity_hash
            .checked_add(1)
            .expect("identity hash exhausted");
        hash
    }

    /// How many field slots the object was allocated with, if it is a live
    /// managed object.
    ///
    /// A name-based field lookup (`obj.name` on an `any`) has no other way to
    /// tell that the layout it resolved does not belong to this object. It can
    /// resolve the wrong layout if it assumed a built-in had a `TypeDef`.
    /// Built-ins carry a `BUILTIN_BASE + kind` id that no `TypeDef` rid can
    /// equal, but a user instance can still be read with the wrong layout.
    ///
    /// The count comes from the object's own header; the record is still
    /// consulted, because only it knows whether the object is alive, and a
    /// freed object's header is not cleared.
    pub fn field_count(&self, object: Obj) -> Option<usize> {
        let index = self.addr_index.get(object.addr() as usize)?;
        let record = self.records.get(index)?;
        record.alive.then(|| object.field_count())
    }

    /// Allocate an object. `kind` is required, not defaulted: a site that does
    /// not know what it is allocating must say so here rather than inherit a
    /// wrong label.
    ///
    /// The header stores one id. A `TypedInstance` stores its `type_rid` (a
    /// `TypeDef` rid, below `BUILTIN_BASE`); every built-in kind stores
    /// `BUILTIN_BASE + kind` and its `type_rid` must be `0`, there being no
    /// layout for one to name.
    pub fn alloc(
        &mut self,
        type_rid: u32,
        kind: zun_core::RuntimeKind,
        field_count: usize,
    ) -> Obj {
        self.alloc_with_payload(type_rid, kind, field_count, 0)
    }

    /// Allocate an object followed by `payload_slots` slots of inline payload.
    ///
    /// The payload is bytes, not references: it is never traced and never
    /// rewritten, only copied (relocation copies the object's total slot count).
    /// Where the payload's length is recorded is the kind's business and must be
    /// a fixed slot (see the rule beside `ARRAY_BUFFER_LENGTH_SLOT`); the heap
    /// only needs the slot count to size, free and move the block.
    pub fn alloc_with_payload(
        &mut self,
        type_rid: u32,
        kind: zun_core::RuntimeKind,
        field_count: usize,
        payload_slots: usize,
    ) -> Obj {
        let body = field_count + payload_slots;
        let type_id = match kind.builtin_id() {
            Some(id) => {
                debug_assert_eq!(type_rid, 0, "a built-in {kind:?} has no TypeDef rid");
                id
            }
            None => {
                debug_assert!(type_rid < zun_core::BUILTIN_BASE, "TypeDef rid in the built-in band");
                type_rid
            }
        };
        // The header carries the size as well as the id, so the object can
        // answer how big it is without a record beside it.
        let header = zun_core::object_header(type_id, field_count, payload_slots);
        let identity_hash = self.allocate_identity_hash();
        self.allocations = self.allocations.saturating_add(1);
        if !self.free_nursery.is_empty() {
            if let Some(idx) = self.free_nursery.get_mut(&body).and_then(Vec::pop) {
                return self.reuse_nursery_slot(idx, header, identity_hash, field_count, payload_slots);
            }
        }
        let slots = zun_core::OBJECT_HEADER_SLOTS + body;
        assert!(slots <= CHUNK_SLOTS, "object larger than a heap chunk");
        if self.nursery_chunks.is_empty() || self.nursery_cursor + slots > CHUNK_SLOTS {
            if !self.nursery_chunks.is_empty()
                && self.nursery_active + 1 < self.nursery_chunks.len()
            {
                // A chunk the last release retained: already clean.
                self.nursery_active += 1;
            } else {
                let position = self.nursery_chunks.len();
                // A chunk outside the reserved range is noticed by the barrier's
                // gate through `NurseryChunks::has_boxed`, not flagged here.
                let start = self.nursery_chunks.push();
                self.addr_index.register_chunk(position, start as usize);
                self.nursery_active = self.nursery_chunks.len() - 1;
            }
            self.nursery_cursor = 0;
        }
        let base = unsafe {
            self.nursery_chunks
                .start(self.nursery_active)
                .add(self.nursery_cursor)
        };
        let slot = self.nursery_cursor;
        self.nursery_cursor += slots;
        unsafe {
            // The bump path normally relies on the chunk being zero-initialised
            // for the object's fields. A poisoned retained chunk is not zero, so
            // without this every new object would start with 0xDEADBEEF fields:
            // the diagnostic would corrupt the program. Gated so the normal hot
            // path is untouched.
            if self.poison_released_memory.0 {
                std::ptr::write_bytes(base, 0, slots);
            }
            *base = header;
            *base.add(1) = identity_hash;
        }
        let record = Record {
            addr: base,
            alive: true,
            marked: false,
            generation: Generation::Young,
        };
        // A record whose storage was released by a moving collection carries a
        // null address and is reusable with this fresh one, so `records` stays
        // proportional to the live set rather than to every object ever made.
        let idx = match self.free_records.pop() {
            Some(idx) => {
                debug_assert!(self.records[idx].addr.is_null());
                debug_assert!(!self.records[idx].alive);
                self.records[idx] = record;
                idx
            }
            None => {
                self.records.push(record);
                self.records.len() - 1
            }
        };
        self.note_record_born();
        self.addr_index
            .insert_bump(self.nursery_active, slot, base as usize, idx);
        // Every kind but a typed instance keeps its state in one of the
        // address-keyed side tables, so it announces itself for the sweep that
        // will not visit it individually. A typed instance announces itself
        // later, if it ever gains an `any` field or an expando bag. One
        // predictable compare on the bump path; see `young_side_owners`.
        if kind != zun_core::RuntimeKind::TypedInstance {
            self.young_side_owners.push(base as usize);
        }
        self.nursery_records.push(idx);
        self.nursery_bytes = self
            .nursery_bytes
            .saturating_add(slots * std::mem::size_of::<u64>());
        Obj(base)
    }

    /// Hand the dead nursery-resident record `idx`'s block to a new young object.
    /// The block is exactly `field_count + payload_slots` big (the list is keyed by
    /// total body size) and still inside the nursery, so the address barrier's
    /// premise holds.
    #[cold]
    #[inline(never)]
    fn reuse_nursery_slot(
        &mut self,
        idx: usize,
        header: u64,
        identity_hash: u64,
        field_count: usize,
        payload_slots: usize,
    ) -> Obj {
        // The list is emptied by whatever releases the nursery, which is also the
        // only thing that clears `nursery_pinned`: a slot popped while unpinned
        // would be storage the bump allocator has been given back.
        debug_assert!(self.nursery_pinned, "a nursery slot outlived the nursery release");
        let body = field_count + payload_slots;
        let addr = self.records[idx].addr;
        unsafe {
            std::ptr::write_bytes(addr, 0, zun_core::OBJECT_HEADER_SLOTS + body);
            *addr = header;
            *addr.add(1) = identity_hash;
        }
        let record = &mut self.records[idx];
        record.alive = true;
        record.marked = false;
        record.generation = Generation::Young;
        // The record was dead, so it counted in neither generation.
        self.note_record_born();
        self.addr_index.insert(addr as usize, idx);
        self.nursery_records.push(idx);
        self.nursery_bytes = self.nursery_bytes.saturating_add(
            (zun_core::OBJECT_HEADER_SLOTS + body) * std::mem::size_of::<u64>(),
        );
        Obj(addr)
    }

    /// The address ranges currently owned by nursery chunks, as
    /// `[start, end)` byte bounds. Computed once per collection so testing a
    /// record's storage does not re-walk the chunk list for every record.
    pub(super) fn nursery_ranges(&self) -> Vec<(usize, usize)> {
        let mut ranges: Vec<(usize, usize)> = (0..self.nursery_chunks.len())
            .map(|index| {
                let start = self.nursery_chunks.start(index) as usize;
                (start, start + crate::nursery::CHUNK_BYTES)
            })
            .collect();
        ranges.sort_unstable();
        ranges
    }

    /// Release the nursery back to the bump allocator.
    ///
    /// The caller must have moved or swept every live object out of nursery
    /// storage first: this hands the same addresses out again. Enough chunks to
    /// hold one epoch of the current budget are kept, so the common case does
    /// not free and re-zero them on every collection, and any further chunks the
    /// epoch grew are returned to the system allocator.
    pub(super) fn reset_nursery(&mut self) {
        let keep = (self.nursery_budget() / (CHUNK_SLOTS * std::mem::size_of::<u64>())).max(1);
        let active = self.nursery_active;
        self.nursery_chunks.truncate(keep);
        self.addr_index.truncate_chunks(keep);
        for index in 0..self.nursery_chunks.len() {
            let chunk = self.nursery_chunks.slice_mut(index);
            if self.poison_released_memory.0 {
                self.addr_index.clear_dirty(index, CHUNK_SLOTS);
                // The whole chunk, not just the dirty extent: this is the
                // diagnostic path, where being thorough is worth more than
                // being quick. `alloc` re-zeroes what it hands back out.
                chunk.fill(POISON_SLOT);
                continue;
            }
            // How much of this chunk the epoch actually handed out: all of it
            // for every chunk but the last one in use, which is filled only up
            // to the bump cursor. Everything past that was never written and is
            // still clean, so zeroing a whole 512 KiB chunk would be about 64x
            // the work for a typical epoch.
            let dirty = match index.cmp(&active) {
                std::cmp::Ordering::Less => CHUNK_SLOTS,
                std::cmp::Ordering::Equal => self.nursery_cursor,
                std::cmp::Ordering::Greater => 0,
            };
            // `alloc`'s bump path writes only the header and relies on the chunk
            // being zero for the object's fields. Reusing the chunk (rather than
            // abandoning it, as the collector did before `020e678b`) broke that
            // invariant: a new object started with a dead object's field
            // values. Restoring it here keeps the per-allocation path free of a
            // memset.
            chunk[..dirty].fill(0);
            // The index slots of the same extent: an entry exists only where an
            // object was handed out, so the extent that needed zeroing is the
            // extent that needs clearing. Measured free beside the zeroing.
            self.addr_index.clear_dirty(index, dirty);
        }
        self.nursery_active = 0;
        self.nursery_cursor = 0;
        self.nursery_bytes = 0;
        self.nursery_records.clear();
        // Nothing young is left in nursery storage, so no announcement from
        // this epoch is still wanted. The sweep that precedes this has already
        // walked the list; anything that survived was promoted out and its
        // rows were re-keyed with it.
        self.young_side_owners.clear();
        self.nursery_pinned = false;
    }

    /// Queue a dead record for reuse at a fresh address, marking it with a
    /// null one. Idempotent: a record already queued is left alone, so a
    /// second moving collection cannot hand the same index out twice.
    pub(super) fn release_record_storage(&mut self, idx: usize) {
        debug_assert!(!self.records[idx].alive);
        if self.records[idx].addr.is_null() {
            return;
        }
        self.records[idx].addr = std::ptr::null_mut();
        self.free_records.push(idx);
    }

    /// Reserve storage in the tenured heap for a survivor promoted out of the
    /// nursery. The caller copies the object payload and updates its record.
    pub(super) fn alloc_old_slots(&mut self, slots: usize) -> *mut u64 {
        assert!(slots <= CHUNK_SLOTS, "object larger than a heap chunk");
        // The old generation's own free space first: a tenured slot a full
        // collection freed, of exactly this size. The block belonged to a dead
        // record, which gives it up (its index is reusable at a fresh address).
        // `free` holds tenured storage only (nursery slots live in `free_nursery`).
        let body = slots - zun_core::OBJECT_HEADER_SLOTS;
        if let Some(idx) = self.free.get_mut(&body).and_then(Vec::pop) {
            let addr = self.records[idx].addr;
            debug_assert!(!self.records[idx].alive && !addr.is_null());
            self.records[idx].addr = std::ptr::null_mut();
            self.free_records.push(idx);
            return addr;
        }
        if self.chunks.is_empty() || self.cursor + slots > CHUNK_SLOTS {
            self.chunks.push(vec![0u64; CHUNK_SLOTS].into_boxed_slice());
            self.cursor = 0;
        }
        let chunk = self.chunks.last_mut().expect("just pushed an old chunk");
        let base = &mut chunk[self.cursor] as *mut u64;
        self.cursor += slots;
        base
    }

    pub fn alloc_dynamic(&mut self) -> Obj {
        let object = self.alloc(0, zun_core::RuntimeKind::PlainObject, 0);
        self.dynamic_objects
            .insert(object.addr() as usize, zun_core::DynamicObject::new());
        object
    }

    /// Allocate a managed Promise object with pending settlement.
    pub fn alloc_promise(&mut self) -> Obj {
        let object = self.alloc(0, zun_core::RuntimeKind::Promise, 0);
        self.promises
            .insert(object.addr() as usize, zun_core::ManagedPromise::new());
        object
    }

    /// Allocate the managed identity of a generator before its first resume.
    /// The state table owns arguments and the eventual suspended frame.
    pub fn alloc_generator(
        &mut self,
        method_rid: u32,
        args: Vec<zun_core::Any>,
    ) -> Obj {
        let object = self.alloc(0, zun_core::RuntimeKind::Generator, 0);
        self.generator_states.insert(
            object.addr() as usize,
            GeneratorState {
                method_rid,
                args,
                frame: None,
                done: false,
                current: zun_core::Any::null(),
                has_current: false,
                pending_return: zun_core::Any::void(),
                has_pending_return: false,
            },
        );
        object
    }

    pub fn promise_state(&self, object: Obj) -> Option<zun_core::ManagedPromiseState> {
        self.promises
            .get(&(object.addr() as usize))
            .map(|promise| promise.state())
    }

    pub fn promise_result(&self, object: Obj) -> Option<zun_core::Any> {
        self.promises
            .get(&(object.addr() as usize))
            .and_then(|promise| promise.result())
    }

    pub fn promise_is_ready(&self, object: Obj) -> Option<bool> {
        self.promises
            .get(&(object.addr() as usize))
            .map(|promise| promise.is_ready())
    }

    pub fn promise_error(&self, object: Obj) -> Option<String> {
        self.promises
            .get(&(object.addr() as usize))
            .and_then(|promise| promise.error().map(str::to_owned))
    }

    pub fn promise_resolve(&mut self, object: Obj, value: zun_core::Any) -> Option<bool> {
        let result = self
            .promises
            .get_mut(&(object.addr() as usize))
            .map(|promise| promise.resolve(value));
        if let Some(child) = value.as_object() {
            self.write_barrier(object, child as u64);
        }
        result
    }

    pub fn promise_reject(&mut self, object: Obj, error: impl Into<String>) -> Option<bool> {
        self.promises
            .get_mut(&(object.addr() as usize))
            .map(|promise| promise.reject(error))
    }

    /// Reject a managed Promise with a first-class reason value (an object, or
    /// any boxed value) plus its display message. The reason object is kept
    /// alive via the write barrier, exactly like a resolved result.
    pub fn promise_reject_value(
        &mut self,
        object: Obj,
        reason: zun_core::Any,
        message: impl Into<String>,
    ) -> Option<bool> {
        let result = self
            .promises
            .get_mut(&(object.addr() as usize))
            .map(|promise| promise.reject_value(reason, message));
        if let Some(child) = reason.as_object() {
            self.write_barrier(object, child as u64);
        }
        result
    }

    /// The first-class rejection reason of a managed Promise, if it carried
    /// one (otherwise the rejection was a plain string message).
    pub fn promise_reason(&self, object: Obj) -> Option<zun_core::Any> {
        self.promises
            .get(&(object.addr() as usize))
            .and_then(|promise| promise.reason())
    }

    pub fn alloc_array(&mut self, length: usize) -> Obj {
        // Two payload slots hold the dense-prefix cache (length, first element)
        // so an element read reaches the data from the object alone; see the
        // rule beside `zun_core::ARRAY_ELEMENTS_LEN_SLOT`.
        let object = self.alloc_with_payload(
            0,
            zun_core::RuntimeKind::Array,
            0,
            zun_core::ARRAY_ELEMENTS_PAYLOAD_SLOTS,
        );
        self.arrays.insert(
            object.addr() as usize,
            zun_core::ArrayStorage::with_length(length),
        );
        self.sync_array_cache(object);
        object
    }

    pub fn alloc_data_view(&mut self, buffer: Obj, offset: usize, length: usize) -> Option<Obj> {
        let view = zun_core::DataView::new(self.buffer_len(buffer)?, offset, length)?;
        let object = self.alloc(0, zun_core::RuntimeKind::DataView, 1);
        object.set_field(0, buffer.addr() as u64);
        self.data_views.insert(object.addr() as usize, view);
        Some(object)
    }

    /// A length-tracking `DataView` (no explicit length): its `byteLength`
    /// follows the buffer's current length minus `offset`.
    pub fn alloc_data_view_tracking(&mut self, buffer: Obj, offset: usize) -> Option<Obj> {
        let view = zun_core::DataView::new_tracking(self.buffer_len(buffer)?, offset)?;
        let object = self.alloc(0, zun_core::RuntimeKind::DataView, 1);
        object.set_field(0, buffer.addr() as u64);
        self.data_views.insert(object.addr() as usize, view);
        Some(object)
    }

    pub fn alloc_array_iterator(&mut self, array: Obj) -> Option<Obj> {
        self.alloc_array_iterator_mode(array, 0)
    }

    /// Live array iterator over an array or a typed array: mode 0 = values,
    /// 1 = keys, 2 = entries.
    pub fn alloc_array_iterator_mode(&mut self, array: Obj, mode: u8) -> Option<Obj> {
        if self.typed_array_element(array).is_none() {
            self.array_len(array)?;
        }
        let iterator = self.alloc(0, zun_core::RuntimeKind::ArrayIterator, 1);
        iterator.set_field(0, array.addr() as u64);
        self.array_iterators.insert(
            iterator.addr() as usize,
            (array, zun_core::ArrayIterator::with_mode(mode)),
        );
        Some(iterator)
    }

    pub fn alloc_set_iterator(&mut self, set: Obj) -> Option<Obj> {
        self.set_len(set)?;
        let iterator = self.alloc(0, zun_core::RuntimeKind::SetIterator, 1);
        iterator.set_field(0, set.addr() as u64);
        self.set_iterators.insert(
            iterator.addr() as usize,
            (set, zun_core::SetIterator::new()),
        );
        Some(iterator)
    }

    pub fn alloc_map_iterator(&mut self, map: Obj) -> Option<Obj> {
        self.map_len(map)?;
        let iterator = self.alloc(0, zun_core::RuntimeKind::MapIterator, 1);
        iterator.set_field(0, map.addr() as u64);
        self.map_iterators.insert(
            iterator.addr() as usize,
            (map, zun_core::MapIterator::new()),
        );
        Some(iterator)
    }

    /// A live `Map` cursor yielding entries (0), keys (1) or values (2).
    pub fn alloc_map_iterator_mode(&mut self, map: Obj, mode: u8) -> Option<Obj> {
        self.map_len(map)?;
        let iterator = self.alloc(0, zun_core::RuntimeKind::MapIterator, 1);
        iterator.set_field(0, map.addr() as u64);
        self.map_iterators.insert(
            iterator.addr() as usize,
            (map, zun_core::MapIterator::with_mode(mode)),
        );
        Some(iterator)
    }

    pub fn alloc_date(&mut self, millis: Option<i64>) -> Obj {
        let object = self.alloc(0, zun_core::RuntimeKind::Date, 0);
        self.dates.insert(
            object.addr() as usize,
            millis.map_or(
                zun_core::DateValue::invalid(),
                zun_core::DateValue::from_millis,
            ),
        );
        object
    }

    pub fn alloc_date_now(&mut self) -> Obj {
        let millis = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_millis().min(i64::MAX as u128) as i64)
            .ok();
        self.alloc_date(millis)
    }

    pub fn alloc_error(&mut self, name: impl Into<String>, message: impl Into<String>) -> Obj {
        let object = self.alloc(0, zun_core::RuntimeKind::Error, 0);
        self.errors.insert(
            object.addr() as usize,
            zun_core::ErrorValue::new(name, message),
        );
        object
    }

    pub fn weak_ref_new(&mut self, target: Obj) -> WeakRefId {
        let id = WeakRefId(self.weak_refs.len() as u32);
        self.weak_refs.push(WeakSlot {
            target: Some(target.addr() as usize),
            callee: None,
            env_bearing: false,
            symbol: None,
        });
        id
    }

    /// Allocate a managed WeakRef object holding a single weak reference to
    /// `target`. The reference never keeps `target` alive and is cleared on the
    /// collection that reclaims it (mirrors the WeakMap ephemeron floor).
    pub fn alloc_weak_ref(&mut self, target: Obj) -> Obj {
        let object = self.alloc(0, zun_core::RuntimeKind::WeakRef, 0);
        let id = self.weak_ref_new(target);
        self.weak_ref_objects.insert(object.addr() as usize, id);
        object
    }

    /// Allocate a managed WeakRef object whose referent is a function value.
    /// A function has no heap object of its own, so a closure is held weakly
    /// through its captured environment (the object that dies with it) and
    /// rebuilt by [`Heap::weak_ref_get_function`]; a function with no
    /// environment owns no managed storage and never goes away.
    pub fn alloc_weak_ref_function(&mut self, function: zun_core::FunctionHandle) -> Obj {
        let object = self.alloc(0, zun_core::RuntimeKind::WeakRef, 0);
        let id = WeakRefId(self.weak_refs.len() as u32);
        self.weak_refs.push(WeakSlot {
            target: function.environment(),
            callee: Some(function.relocate_environment(None)),
            env_bearing: function.environment().is_some(),
            symbol: None,
        });
        self.weak_ref_objects.insert(object.addr() as usize, id);
        object
    }

    /// Allocate a managed WeakRef object whose referent is an unregistered symbol.
    pub fn alloc_weak_ref_symbol(&mut self, symbol: zun_core::SymbolId) -> Obj {
        let object = self.alloc(0, zun_core::RuntimeKind::WeakRef, 0);
        let id = WeakRefId(self.weak_refs.len() as u32);
        self.weak_refs.push(WeakSlot {
            target: None,
            callee: None,
            env_bearing: false,
            symbol: Some(symbol),
        });
        self.weak_ref_objects.insert(object.addr() as usize, id);
        object
    }

    /// Allocate a managed `WeakSet`: the same ephemeron floor as a `WeakMap`,
    /// with the brand that tells the two apart.
    pub fn alloc_weak_set(&mut self) -> Obj {
        let object = self.alloc_weak_map_of_kind(zun_core::RuntimeKind::WeakSet);
        self.weak_set_objects.insert(object.addr() as usize);
        object
    }

    pub fn weak_map_new(&mut self) -> WeakMapId {
        let id = WeakMapId(self.weak_maps.len() as u32);
        self.weak_maps.push(Ephemeron::default());
        id
    }

    pub fn alloc_weak_map(&mut self) -> Obj {
        self.alloc_weak_map_of_kind(zun_core::RuntimeKind::WeakMap)
    }

    /// A `WeakSet` shares the `WeakMap` ephemeron floor, so the two differ only
    /// in the header label (and the `weak_set_objects` brand).
    fn alloc_weak_map_of_kind(&mut self, kind: zun_core::RuntimeKind) -> Obj {
        let object = self.alloc(0, kind, 0);
        let id = self.weak_map_new();
        self.weak_map_objects.insert(object.addr() as usize, id);
        object
    }

    pub fn finalization_register(&mut self, target: Obj, token: u64) -> FinalizationId {
        self.finalization_register_with_callback(target, token, 0)
    }

    pub fn finalization_register_with_callback(
        &mut self,
        target: Obj,
        token: u64,
        callback_id: u64,
    ) -> FinalizationId {
        let id = FinalizationId(self.finalizers.len() as u32);
        self.finalizers.push(FinalizerEntry {
            target: target.addr() as usize,
            held: zun_core::Any::int(token as i64),
            callback_id,
            callback: None,
            unregister_token: 0,
            registry: 0,
            unregister_function: None,
            queued: false,
        });
        id
    }

    /// Register a closure callback while retaining its complete callable
    /// identity, including the captured environment.
    pub fn finalization_register_with_function(
        &mut self,
        target: Obj,
        token: u64,
        callback: zun_core::FunctionHandle,
    ) -> FinalizationId {
        self.finalization_register_with_held(target, zun_core::Any::int(token as i64), callback, 0)
    }

    /// Register a closure callback together with an arbitrary held value and an
    /// unregister-token object identity. `unregister_token` is the address of
    /// the token object, or `0` when the registration was made without one (and
    /// so can never be unregistered, per the ECMAScript spec). The held value
    /// is delivered to the cleanup callback on collection; an object reference
    /// it carries is kept alive until then and rewritten on compaction.
    pub fn finalization_register_with_held(
        &mut self,
        target: Obj,
        held: zun_core::Any,
        callback: zun_core::FunctionHandle,
        unregister_token: usize,
    ) -> FinalizationId {
        let token = (unregister_token != 0).then_some(WeakIdentity {
            address: unregister_token,
            function: None,
        });
        self.finalization_register_identity(target.into(), held, callback, token, 0)
    }

    /// [`Heap::finalization_register_with_held`] for a target and a token that
    /// may be functions.
    pub fn finalization_register_identity(
        &mut self,
        target: WeakIdentity,
        held: zun_core::Any,
        callback: zun_core::FunctionHandle,
        token: Option<WeakIdentity>,
        registry: usize,
    ) -> FinalizationId {
        let id = FinalizationId(self.finalizers.len() as u32);
        self.finalizers.push(FinalizerEntry {
            target: target.address,
            held,
            callback_id: callback.method_rid() as u64,
            callback: Some(callback),
            unregister_token: token.map_or(0, |token| token.address),
            registry,
            unregister_function: token.and_then(|token| token.function),
            queued: false,
        });
        id
    }

    /// Record the cleanup callback a `FinalizationRegistry` object was
    /// constructed with, keyed by the registry object's address identity.
    /// `register` later copies this callback into each registration.
    pub fn finalization_registry_set_cleanup(
        &mut self,
        registry: Obj,
        cleanup: zun_core::FunctionHandle,
    ) {
        self.finalization_registries
            .insert(registry.addr() as usize, cleanup);
    }

    /// The cleanup callback a registry object was constructed with, if any.
    pub fn finalization_registry_cleanup(&self, registry: Obj) -> Option<zun_core::FunctionHandle> {
        self.finalization_registries
            .get(&(registry.addr() as usize))
            .copied()
    }

    /// Cancel a finalization registration before its target is queued.
    ///
    /// The slot is retained so existing `FinalizationId` values remain stable;
    /// clearing the target makes the registration inert without shifting any
    /// later IDs.
    pub fn finalization_unregister(&mut self, id: FinalizationId) -> bool {
        let Some(entry) = self.finalizers.get_mut(id.0 as usize) else {
            return false;
        };
        if entry.target == 0 || entry.queued {
            return false;
        }
        entry.target = 0;
        entry.queued = true;
        true
    }

    /// Remove every live registration whose unregister token matches the given
    /// token object address identity. Returns `true` when at least one
    /// registration was removed. A zero address never matches, so registrations
    /// made without an unregister token are never affected.
    pub fn finalization_unregister_by_token(&mut self, unregister_token: usize) -> bool {
        self.finalization_unregister_identity(
            WeakIdentity {
                address: unregister_token,
                function: None,
            },
            0,
        )
    }

    /// [`Heap::finalization_unregister_by_token`] for a token that may be a
    /// function.
    ///
    /// `registry` restricts the removal to that registry's own cells
    /// (§26.2.3.3). A zero `registry` matches any, which is what the
    /// registry-less registration helpers want.
    pub fn finalization_unregister_identity(
        &mut self,
        token: WeakIdentity,
        registry: usize,
    ) -> bool {
        if token.address == 0 && token.function.is_none() {
            return false;
        }
        let mut removed = false;
        for entry in &mut self.finalizers {
            if entry.unregister_token == token.address
                && entry.unregister_function == token.function
                && (registry == 0 || entry.registry == registry)
                && !entry.queued
            {
                entry.target = 0;
                entry.queued = true;
                removed = true;
            }
        }
        removed
    }
}
