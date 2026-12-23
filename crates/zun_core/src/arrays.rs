use super::Any;
use std::collections::BTreeMap;

/// Element attribute bits (§6.2.6). Each one records an attribute the element
/// **lacks**, so an ordinary element is `0` and needs no record at all.
pub const ELEMENT_READ_ONLY: u8 = 1;
/// The element was defined `enumerable: false`.
pub const ELEMENT_HIDDEN: u8 = 2;
/// The element was defined `configurable: false`.
pub const ELEMENT_PINNED: u8 = 4;

/// Why a plain `[[Set]]` of an element is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ElementRefusal {
    /// The element is non-writable.
    ReadOnly,
    /// The write would add an index the array cannot take.
    NotExtensible,
}

/// Largest dense prefix an array grows to eagerly. Growth past this (for
/// example `a[4294967294] = x` or `a.length = 4294967295`) keeps the extra
/// length virtual and stores far elements in a sparse map, so a huge length
/// never costs a huge allocation.
const DENSE_LIMIT: usize = 1 << 22;

/// Contiguous storage contract for a managed array: a dense prefix plus a
/// sparse tail for far-away indices. Every slot not in either is a hole.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ArrayStorage {
    elements: Vec<Any>,
    /// Elements at indices `>= elements.len()` (never holes).
    sparse: BTreeMap<usize, Any>,
    /// Logical length; always `>= elements.len()`.
    length: usize,
    /// Integrity level: 0 open, 1 non-extensible, 2 sealed, 3 frozen.
    integrity: u8,
    /// Set on the array that backs a function's `arguments` object.
    is_arguments: bool,
    /// The `length` an `arguments` object reports. It is an own data property
    /// fixed when the object is built, not the array's live length: writing
    /// `arguments[5]` adds an index without changing it.
    arguments_length: usize,
    /// Attribute bits of the elements a program restricted with
    /// `defineProperty` (`ELEMENT_*`). Empty, and unallocated, for every other
    /// array.
    attributes: BTreeMap<usize, u8>,
    /// `length` was defined `writable: false` (§10.4.2.4). Separate from
    /// `integrity`: the elements stay writable.
    length_fixed: bool,
}

impl ArrayStorage {
    /// Create an array with `length` initialized to `undefined`-like void values.
    pub fn with_length(length: usize) -> Self {
        let mut array = Self::default();
        array.resize(length);
        array
    }
    pub fn is_arguments(&self) -> bool {
        self.is_arguments
    }
    pub fn mark_arguments(&mut self) {
        self.is_arguments = true;
        self.arguments_length = self.length;
    }

    /// The fixed `length` of an `arguments` object.
    pub fn arguments_length(&self) -> usize {
        self.arguments_length
    }

    /// Set the reported `length`. It is a *writable* own property, so
    /// `arguments.length = 9` takes effect while an index write does not.
    pub fn set_arguments_length(&mut self, length: usize) {
        self.arguments_length = length;
    }
    pub fn len(&self) -> usize {
        self.length
    }

    /// The length this array reports as its `length` property.
    ///
    /// The one definition of that question. An `arguments` object reports its
    /// fixed own property, every other array its live length. Tier 0's
    /// `ArrayLength`, the `zun_jit_array_length` thunk and the word compiled
    /// code reads out of [`crate::ARRAY_LENGTH_SLOT`] all come from here, so
    /// the three cannot drift.
    pub fn reported_len(&self) -> usize {
        if self.is_arguments {
            self.arguments_length
        } else {
            self.length
        }
    }
    pub fn integrity(&self) -> u8 {
        self.integrity
    }
    pub fn raise_integrity(&mut self, level: u8) {
        if level > self.integrity {
            self.integrity = level;
        }
    }
    pub fn is_empty(&self) -> bool {
        self.length == 0
    }
    /// Whether any slot lives outside the dense prefix (the array is sparse).
    pub fn is_sparse(&self) -> bool {
        self.length > self.elements.len()
    }
    /// Indices of every non-hole slot, ascending, without walking holes.
    pub fn present_indices(&self) -> Vec<usize> {
        let mut indices: Vec<usize> = self
            .elements
            .iter()
            .enumerate()
            .filter(|(_, value)| **value != Any::hole())
            .map(|(index, _)| index)
            .collect();
        indices.extend(self.sparse.keys().copied());
        indices
    }
    /// Length of the dense prefix. Every index below it reads straight from
    /// [`Self::dense_ptr`]; holes inside the prefix are stored as
    /// [`Any::hole`], so the fast path needs no extra test.
    pub fn dense_len(&self) -> usize {
        self.elements.len()
    }

    /// Address of the first dense element, or null when the prefix is empty.
    ///
    /// Valid until the prefix reallocates. The heap caches this in the array
    /// object (see `ARRAY_ELEMENTS_PTR_SLOT`) and re-syncs after any mutation;
    /// nothing else may hold it across one.
    pub fn dense_ptr(&self) -> *const Any {
        if self.elements.is_empty() {
            std::ptr::null()
        } else {
            self.elements.as_ptr()
        }
    }

    pub fn get(&self, index: usize) -> Option<Any> {
        if let Some(value) = self.elements.get(index) {
            return Some(*value);
        }
        if index < self.length {
            return Some(self.sparse.get(&index).copied().unwrap_or_else(Any::hole));
        }
        None
    }

    pub fn set(&mut self, index: usize, value: Any) -> Option<Any> {
        if index >= self.length {
            return None;
        }
        // Storing a hole deletes the property, and its attributes with it.
        if !self.attributes.is_empty() && value == Any::hole() {
            self.attributes.remove(&index);
        }
        if let Some(slot) = self.elements.get_mut(index) {
            return Some(std::mem::replace(slot, value));
        }
        if self.sparse.is_empty() && index < DENSE_LIMIT {
            self.elements.resize(index + 1, Any::hole());
            let slot = &mut self.elements[index];
            return Some(std::mem::replace(slot, value));
        }
        Some(self.sparse.insert(index, value).unwrap_or_else(Any::hole))
    }

    pub fn push(&mut self, value: Any) -> usize {
        let index = self.length;
        self.length += 1;
        if index == self.elements.len() {
            self.elements.push(value);
        } else {
            self.sparse.insert(index, value);
        }
        index
    }
    pub fn pop(&mut self) -> Option<Any> {
        if self.length == 0 {
            return None;
        }
        self.length -= 1;
        self.drop_stale_attributes();
        if self.length < self.elements.len() {
            self.elements.pop()
        } else {
            Some(self.sparse.remove(&self.length).unwrap_or_else(Any::hole))
        }
    }
    /// The `ELEMENT_*` bits recorded for `index` by `defineProperty`.
    fn recorded_attributes(&self, index: usize) -> u8 {
        self.attributes.get(&index).copied().unwrap_or(0)
    }

    /// The `ELEMENT_*` bits in force at `index`: the recorded ones plus what
    /// sealing and freezing imply for every element (§7.3.15).
    pub fn element_attributes(&self, index: usize) -> u8 {
        let mut bits = self.recorded_attributes(index);
        if self.integrity >= 2 {
            bits |= ELEMENT_PINNED;
        }
        if self.integrity >= 3 {
            bits |= ELEMENT_READ_ONLY;
        }
        bits
    }

    /// Replace the recorded bits of `index`; `0` drops the record.
    pub fn set_element_attributes(&mut self, index: usize, bits: u8) {
        if bits == 0 {
            self.attributes.remove(&index);
        } else {
            self.attributes.insert(index, bits);
        }
    }

    /// Whether any element carries a recorded attribute.
    pub fn has_element_attributes(&self) -> bool {
        !self.attributes.is_empty()
    }

    /// Whether `index` was defined `configurable: false`.
    pub fn is_pinned(&self, index: usize) -> bool {
        self.recorded_attributes(index) & ELEMENT_PINNED != 0
    }

    /// Whether `length` is writable.
    pub fn length_writable(&self) -> bool {
        !self.length_fixed && self.integrity < 3
    }

    /// Make `length` non-writable. One way: there is no way back.
    pub fn fix_length(&mut self) {
        self.length_fixed = true;
    }

    /// Why a `[[Set]]` of element `index` is refused (§10.4.2.1 step 3.b,
    /// §10.1.9.2 step 2.a), or `None` when it may proceed.
    pub fn write_refusal(&self, index: usize) -> Option<ElementRefusal> {
        // The ordinary array answers without touching the attribute map.
        if self.integrity == 0 && !self.length_fixed && self.attributes.is_empty() {
            return None;
        }
        if index >= self.length {
            (self.integrity >= 1 || self.length_fixed).then_some(ElementRefusal::NotExtensible)
        } else {
            (self.element_attributes(index) & ELEMENT_READ_ONLY != 0)
                .then_some(ElementRefusal::ReadOnly)
        }
    }

    /// Forget the records of indices a removal pushed past the end.
    fn drop_stale_attributes(&mut self) {
        if !self.attributes.is_empty() {
            self.attributes.split_off(&self.length);
        }
    }

    /// Set the length. A shrink stops just above the highest non-configurable
    /// element, so a caller that has to report the refusal compares the length
    /// afterwards.
    pub fn resize(&mut self, new_length: usize) {
        // §10.4.2.4 step 17: deletion runs downwards and stops at the first
        // non-configurable element.
        // Looked for on a shrink only, so growth never walks the map.
        let highest_pinned = (new_length < self.length)
            .then(|| {
                self.attributes
                    .iter()
                    .rev()
                    .find(|(_, bits)| **bits & ELEMENT_PINNED != 0)
            })
            .flatten()
            .map(|(&index, _)| index);
        let new_length = highest_pinned.map_or(new_length, |highest| new_length.max(highest + 1));
        if new_length < self.length {
            self.elements.truncate(new_length);
            self.sparse.split_off(&new_length);
        } else if self.sparse.is_empty() && new_length <= DENSE_LIMIT {
            self.elements.resize(new_length, Any::hole());
        }
        let shrunk = new_length < self.length;
        self.length = new_length;
        if shrunk {
            self.drop_stale_attributes();
        }
    }

    pub fn insert(&mut self, index: usize, value: Any) -> bool {
        if index > self.length {
            return false;
        }
        if !self.is_sparse() {
            self.elements.insert(index, value);
            self.length += 1;
            return true;
        }
        // Sparse: re-key every slot at or after `index` one step up.
        let dense_tail = if index < self.elements.len() {
            self.elements.split_off(index)
        } else {
            Vec::new()
        };
        let tail = self.sparse.split_off(&index);
        let moved: Vec<(usize, Any)> = dense_tail
            .into_iter()
            .enumerate()
            .filter(|(_, v)| *v != Any::hole())
            .map(|(offset, v)| (index + offset, v))
            .chain(tail)
            .collect();
        self.length += 1;
        self.sparse.insert(index, value);
        for (key, v) in moved {
            self.sparse.insert(key + 1, v);
        }
        true
    }

    pub fn remove(&mut self, index: usize) -> Option<Any> {
        if index >= self.length {
            return None;
        }
        if !self.is_sparse() {
            self.length -= 1;
            self.drop_stale_attributes();
            return Some(self.elements.remove(index));
        }
        let removed = self.get(index);
        let dense_tail = if index < self.elements.len() {
            self.elements.split_off(index)
        } else {
            Vec::new()
        };
        let mut tail = self.sparse.split_off(&index);
        tail.remove(&index);
        let moved: Vec<(usize, Any)> = dense_tail
            .into_iter()
            .enumerate()
            .skip(1)
            .filter(|(_, v)| *v != Any::hole())
            .map(|(offset, v)| (index + offset, v))
            .chain(tail)
            .collect();
        self.length -= 1;
        for (key, v) in moved {
            self.sparse.insert(key - 1, v);
        }
        self.drop_stale_attributes();
        removed
    }
    pub fn iter(&self) -> impl Iterator<Item = Any> + '_ {
        (0..self.length).map(|index| self.get(index).unwrap_or_else(Any::hole))
    }
    pub fn object_references(&self) -> impl Iterator<Item = usize> + '_ {
        self.elements
            .iter()
            .chain(self.sparse.values())
            .filter_map(|value| value.as_object())
    }

    /// Every string-table handle an element holds. The string counterpart of
    /// [`Self::object_references`]: the two must cover the same storage.
    pub fn string_references(&self) -> impl Iterator<Item = u32> + '_ {
        self.elements
            .iter()
            .chain(self.sparse.values())
            .filter_map(|value| value.as_string())
    }

    pub fn rewrite_object_references(&mut self, map: impl Fn(usize) -> usize + Copy) -> usize {
        let mut rewritten = 0;
        for value in self.elements.iter_mut().chain(self.sparse.values_mut()) {
            let mapped = value.map_object_address(map);
            if mapped != *value {
                rewritten += 1;
                *value = mapped;
            }
        }
        rewritten
    }
}

/// State for the default `Array[Symbol.iterator]()` protocol.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArrayIterator {
    next_index: usize,
    /// 0 = values, 1 = keys, 2 = entries.
    mode: u8,
}

impl ArrayIterator {
    pub fn new() -> Self {
        Self {
            next_index: 0,
            mode: 0,
        }
    }
    pub fn with_mode(mode: u8) -> Self {
        Self {
            next_index: 0,
            mode,
        }
    }
    pub fn mode(&self) -> u8 {
        self.mode
    }
    /// Read the element at the cursor and advance, returning its index too.
    pub fn advance(&mut self, array: &ArrayStorage) -> Option<(usize, Any)> {
        let index = self.next_index;
        let value = array.get(index)?;
        self.next_index += 1;
        Some((index, value))
    }
    pub fn next(&mut self, array: &ArrayStorage) -> Option<Any> {
        let value = array.get(self.next_index)?;
        self.next_index += 1;
        Some(value)
    }
    pub fn is_done(&self, array: &ArrayStorage) -> bool {
        self.next_index >= array.len()
    }

    /// Whether a source of `len` elements that is not an [`ArrayStorage`] (a
    /// typed array) has nothing left.
    pub fn is_done_within(&self, len: usize) -> bool {
        self.completed() || self.next_index >= len
    }

    /// [`Self::advance`] over such a source: the index to read, if any.
    pub fn advance_within(&mut self, len: usize) -> Option<usize> {
        if self.is_done_within(len) {
            return None;
        }
        let index = self.next_index;
        self.next_index += 1;
        Some(index)
    }

    /// Latch completion: the iterator stays done even if the source grows.
    pub fn complete(&mut self) {
        self.next_index = usize::MAX;
    }

    pub fn completed(&self) -> bool {
        self.next_index == usize::MAX
    }
}

impl Default for ArrayIterator {
    fn default() -> Self {
        Self::new()
    }
}
