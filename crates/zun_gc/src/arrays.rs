use super::{Heap, Obj};
use zun_core::{ARRAY_ELEMENTS_LEN_SLOT, ARRAY_ELEMENTS_PTR_SLOT};

/// Header id of a managed array, so the dense fast path can confirm the kind
/// with one load and one compare before it trusts the payload slots.
const ARRAY_ID: u32 = match zun_core::RuntimeKind::Array.builtin_id() {
    Some(id) => id,
    None => unreachable!(),
};

impl Heap {
    /// Refresh the dense-prefix cache in an array object's payload slots.
    ///
    /// Must be called after **every** mutation that can move or resize the
    /// dense prefix. `verify_array_caches` is the backstop: it compares each
    /// array's cache against its storage, so a missed call fails a test instead
    /// of leaving a dangling pointer behind.
    ///
    /// Takes `&self`: the words live in the object, not in the side table.
    pub(crate) fn sync_array_cache(&self, object: Obj) {
        let Some(storage) = self.arrays.get(&(object.addr() as usize)) else {
            return;
        };
        let addr = object.addr();
        unsafe {
            *addr.add(ARRAY_ELEMENTS_LEN_SLOT) = storage.dense_len() as u64;
            *addr.add(ARRAY_ELEMENTS_PTR_SLOT) = storage.dense_ptr() as u64;
            *addr.add(zun_core::ARRAY_LENGTH_SLOT) = storage.reported_len() as u64;
        }
    }

    /// The cached dense prefix of `object`, or `None` when it is not an array.
    /// `(length, first element)`; the pointer is null when the length is 0.
    ///
    /// The null test is load-bearing, not defensive: `array_get` is reachable
    /// from a JIT thunk with a null receiver (a nullable array reference that
    /// holds nothing), and before this cache existed that address was only ever
    /// a key looked up in `arrays`, which simply missed. Reading the header of
    /// address 0 instead would be a crash.
    #[inline]
    fn dense_prefix(object: Obj) -> Option<(usize, *const zun_core::Any)> {
        if object.addr().is_null() || object.type_rid() != ARRAY_ID {
            return None;
        }
        let addr = object.addr();
        unsafe {
            Some((
                *addr.add(ARRAY_ELEMENTS_LEN_SLOT) as usize,
                *addr.add(ARRAY_ELEMENTS_PTR_SLOT) as *const zun_core::Any,
            ))
        }
    }

    /// The length an array reports, straight from the object.
    #[inline]
    fn cached_reported_len(object: Obj) -> Option<usize> {
        if object.addr().is_null() || object.type_rid() != ARRAY_ID {
            return None;
        }
        Some(unsafe { *object.addr().add(zun_core::ARRAY_LENGTH_SLOT) as usize })
    }

    /// Check every array's cached words against its storage.
    ///
    /// The backstop for `sync_array_cache`: a mutation path that forgets to
    /// re-sync leaves a stale length or a dangling pointer, which would be
    /// memory corruption rather than a wrong answer. Returns the addresses that
    /// disagree, so a test can name them.
    pub fn verify_array_caches(&self) -> Vec<usize> {
        let mut stale = Vec::new();
        for (&address, storage) in &self.arrays {
            let object = unsafe { Obj::from_addr(address as *mut u64) };
            let Some((len, ptr)) = Self::dense_prefix(object) else {
                // Not labelled as an array: the address was reused by another
                // kind, which `sync_array_cache` is not responsible for.
                continue;
            };
            let reported = Self::cached_reported_len(object);
            // The dense prefix cannot be longer than the *live* length, or a
            // bounds check against the prefix would admit an index the array
            // does not have. Deliberately not the reported length: an
            // `arguments` object reports a fixed own property, which an index
            // write legitimately grows the backing array past.
            if len != storage.dense_len()
                || ptr != storage.dense_ptr()
                || reported != Some(storage.reported_len())
                || len > storage.len()
            {
                stale.push(address);
            }
        }
        stale
    }

    /// Every live object labelled `Array` that has no row in `arrays`.
    ///
    /// The inline lowerings read an array's words out of the object after one
    /// test on its header id, so "labelled an array" must imply "has storage".
    /// `verify::runtime_kind_violations` checks the other direction — a row
    /// whose object is not labelled — and this is the one the fast paths
    /// depend on.
    pub fn arrays_without_storage(&self) -> Vec<usize> {
        self.records
            .iter()
            .filter(|record| record.alive && !record.addr.is_null())
            .map(|record| unsafe { Obj::from_addr(record.addr) })
            .filter(|object| object.type_rid() == ARRAY_ID)
            .map(|object| object.addr() as usize)
            .filter(|address| !self.arrays.contains_key(address))
            .collect()
    }

    pub fn array_len(&self, object: Obj) -> Option<usize> {
        self.arrays
            .get(&(object.addr() as usize))
            .map(zun_core::ArrayStorage::len)
    }

    /// The length `object` reports as its `length` property, read from the
    /// object's own cached word with no side-table lookup.
    ///
    /// Tier 0's `ArrayLength`, the `zun_jit_array_length` thunk and the
    /// lowering compiled code uses all answer from here or from the same slot,
    /// so the three agree by construction rather than by three matching
    /// implementations of "what is an `arguments` object's length".
    pub fn array_reported_len(&self, object: Obj) -> Option<usize> {
        Self::cached_reported_len(object).filter(|_| {
            // The slot is only this array's to read while it has storage; a
            // swept address keeps its header until the block is reused.
            self.arrays.contains_key(&(object.addr() as usize))
        })
    }

    pub fn array_get(&self, object: Obj, index: usize) -> Option<zun_core::Any> {
        // The dense prefix comes straight out of the object, with no lookup in
        // the address-keyed side table: that hash probe was 3.31 ns of the
        // 8.51 ns an element read cost (`bench/README.md`). Holes inside the
        // prefix are stored as `Any::hole()`, exactly what `ArrayStorage::get`
        // returns for them, so the fast path needs no extra test.
        if let Some((dense_len, ptr)) = Self::dense_prefix(object) {
            if index < dense_len {
                return Some(unsafe { *ptr.add(index) });
            }
        }
        self.arrays.get(&(object.addr() as usize))?.get(index)
    }

    pub fn array_set(
        &mut self,
        object: Obj,
        index: usize,
        value: zun_core::Any,
    ) -> Option<zun_core::Any> {
        let result = self
            .arrays
            .get_mut(&(object.addr() as usize))?
            .set(index, value)?;
        self.sync_array_cache(object);
        if let Some(child) = value.as_object() {
            self.write_barrier(object, child as u64);
        }
        Some(result)
    }

    pub fn array_insert(&mut self, object: Obj, index: usize, value: zun_core::Any) -> bool {
        let inserted = self
            .arrays
            .get_mut(&(object.addr() as usize))
            .is_some_and(|array| array.insert(index, value));
        self.sync_array_cache(object);
        if inserted {
            if let Some(child) = value.as_object() {
                self.write_barrier(object, child as u64);
            }
        }
        inserted
    }

    pub fn array_remove(&mut self, object: Obj, index: usize) -> Option<zun_core::Any> {
        let removed = self
            .arrays
            .get_mut(&(object.addr() as usize))?
            .remove(index);
        self.sync_array_cache(object);
        removed
    }

    pub fn array_pop(&mut self, object: Obj) -> Option<zun_core::Any> {
        let popped = self.arrays.get_mut(&(object.addr() as usize))?.pop();
        self.sync_array_cache(object);
        popped
    }

    pub fn array_push(&mut self, object: Obj, value: zun_core::Any) -> Option<usize> {
        let length = {
            let array = self.arrays.get_mut(&(object.addr() as usize))?;
            array.push(value);
            array.len()
        };
        self.sync_array_cache(object);
        if let Some(child) = value.as_object() {
            self.write_barrier(object, child as u64);
        }
        Some(length)
    }
}

impl Heap {
    /// Integrity level of an array: 0 open, 1 non-extensible, 2 sealed, 3 frozen.
    /// Unknown objects report 0.
    /// Whether `object` is the array backing an `arguments` object.
    pub fn array_is_arguments(&self, object: Obj) -> bool {
        self.arrays
            .get(&(object.addr() as usize))
            .is_some_and(zun_core::ArrayStorage::is_arguments)
    }

    /// Mark an array as the backing store of an `arguments` object.
    /// The fixed `length` an `arguments` object reports, if `object` is one.
    pub fn array_arguments_length(&self, object: Obj) -> Option<usize> {
        self.arrays
            .get(&(object.addr() as usize))
            .filter(|storage| storage.is_arguments())
            .map(zun_core::ArrayStorage::arguments_length)
    }

    /// Set the `length` an `arguments` object reports, when `object` is one.
    pub fn array_set_arguments_length(&mut self, object: Obj, length: usize) {
        if let Some(storage) = self
            .arrays
            .get_mut(&(object.addr() as usize))
            .filter(|storage| storage.is_arguments())
        {
            storage.set_arguments_length(length);
            // Changes what the array reports, so the cached word must follow.
            // These two were the only `arrays.get_mut` sites that did not sync,
            // and they could not matter until the length was cached.
            self.sync_array_cache(object);
        }
    }

    pub fn array_mark_arguments(&mut self, object: Obj) {
        if let Some(array) = self.arrays.get_mut(&(object.addr() as usize)) {
            array.mark_arguments();
            self.sync_array_cache(object);
        }
    }

    /// The `ELEMENT_*` bits in force on one element; `0` for a non-array.
    pub fn array_element_attributes(&self, object: Obj, index: usize) -> u8 {
        self.arrays
            .get(&(object.addr() as usize))
            .map_or(0, |array| array.element_attributes(index))
    }

    /// Record the `ELEMENT_*` bits of one element.
    pub fn array_set_element_attributes(&mut self, object: Obj, index: usize, bits: u8) {
        if let Some(array) = self.arrays.get_mut(&(object.addr() as usize)) {
            array.set_element_attributes(index, bits);
        }
    }

    /// Whether any element of an array carries a recorded attribute.
    pub fn array_has_element_attributes(&self, object: Obj) -> bool {
        self.arrays
            .get(&(object.addr() as usize))
            .is_some_and(zun_core::ArrayStorage::has_element_attributes)
    }

    /// Whether an array's `length` is writable; `true` for a non-array.
    pub fn array_length_is_writable(&self, object: Obj) -> bool {
        self.arrays
            .get(&(object.addr() as usize))
            .is_none_or(zun_core::ArrayStorage::length_writable)
    }

    /// Make an array's `length` non-writable.
    pub fn array_fix_length(&mut self, object: Obj) {
        if let Some(array) = self.arrays.get_mut(&(object.addr() as usize)) {
            array.fix_length();
        }
    }

    /// Why a `[[Set]]` of one element is refused, in a single table lookup.
    pub fn array_write_refusal(
        &self,
        object: Obj,
        index: usize,
    ) -> Option<zun_core::ElementRefusal> {
        self.arrays
            .get(&(object.addr() as usize))
            .and_then(|array| array.write_refusal(index))
    }

    /// `(integrity, length writable, has element attributes)` in a single table
    /// lookup, for the guards of the array mutators.
    pub fn array_guard_state(&self, object: Obj) -> (u8, bool, bool) {
        self.arrays
            .get(&(object.addr() as usize))
            .map_or((0, true, false), |array| {
                (
                    array.integrity(),
                    array.length_writable(),
                    array.has_element_attributes(),
                )
            })
    }

    /// Whether an element of an array was defined `configurable: false`.
    pub fn array_index_is_pinned(&self, object: Obj, index: usize) -> bool {
        self.arrays
            .get(&(object.addr() as usize))
            .is_some_and(|array| array.is_pinned(index))
    }

    pub fn array_integrity(&self, object: Obj) -> u8 {
        self.arrays
            .get(&(object.addr() as usize))
            .map_or(0, zun_core::ArrayStorage::integrity)
    }

    /// Raise (never lower) the integrity level of an array. Returns `false` for
    /// a non-array.
    pub fn array_raise_integrity(&mut self, object: Obj, level: u8) -> bool {
        match self.arrays.get_mut(&(object.addr() as usize)) {
            Some(array) => {
                array.raise_integrity(level);
                true
            }
            None => false,
        }
    }

    /// Shrink or grow an array to `new_length` (new slots are `0`-filled).
    pub fn array_resize(&mut self, object: Obj, new_length: usize) -> bool {
        let resized = match self.arrays.get_mut(&(object.addr() as usize)) {
            Some(array) => {
                array.resize(new_length);
                true
            }
            None => false,
        };
        // Outside the match: `sync_array_cache` reads the table, so the mutable
        // borrow above has to have ended.
        if resized {
            self.sync_array_cache(object);
        }
        resized
    }
}

impl Heap {
    /// Indices of every non-hole element of an array, ascending, without
    /// walking the holes of a sparse array.
    pub fn array_present_indices(&self, object: Obj) -> Option<Vec<usize>> {
        self.arrays
            .get(&(object.addr() as usize))
            .map(zun_core::ArrayStorage::present_indices)
    }
}
