//! Object address -> record index.
//!
//! Nursery storage is bump-allocated inside fixed-size chunks, so an address
//! inside one maps to a slot offset with a subtraction and a shift. Those
//! addresses are indexed by a plain `u32` array per chunk, cleared with one
//! `fill` when the nursery is released, instead of paying a hashed insert on
//! every allocation and a hashed remove on every dead object. Every other
//! address (tenured, promoted, or recycled outside the nursery) stays in a hash
//! map.
//!
//! This type is the **only** way to read or write the index: the two backing
//! structures are private, so a caller cannot touch one and forget the other,
//! which would turn into a silently wrong "not a live object" answer
//! (`Heap::field_count`, the finalizer check, `is_live_address`, the weak
//! tables all read that answer from here).
//!
//! `ZUN_GC_NO_DENSE_INDEX=1` routes every address through the map, so one
//! binary can measure both sides (see `tests/zz_sweep_probe.rs`).

use crate::fast_hash::HashMap;
use crate::CHUNK_SLOTS;

/// "No record" in a dense slot.
const NONE: u32 = u32::MAX;
const CHUNK_BYTES: usize = CHUNK_SLOTS * std::mem::size_of::<u64>();

#[derive(Debug, Default)]
pub(crate) struct AddrIndex {
    /// One slot array per nursery chunk, in `Heap::nursery_chunks` order. Empty
    /// when the dense index is disabled.
    dense: Vec<Box<[u32]>>,
    /// `(chunk start address, chunk position)`, sorted by start, so an address
    /// finds its chunk with a binary search rather than a walk of up to 32.
    starts: Vec<(usize, usize)>,
    /// Lowest chunk start and highest chunk end: a tenured address, the common
    /// miss, is rejected by two compares.
    lo: usize,
    hi: usize,
    /// Everything that is not nursery storage.
    map: HashMap<usize, usize>,
}

impl AddrIndex {
    /// The chunk position and slot an address falls on, if it is a slot-aligned
    /// address inside a nursery chunk. An unaligned address inside one is not an
    /// object address and has no entry.
    #[inline]
    fn locate(&self, address: usize) -> Option<(usize, usize)> {
        if address < self.lo || address >= self.hi {
            return None;
        }
        let after = self.starts.partition_point(|&(start, _)| start <= address);
        let &(start, chunk) = self.starts.get(after.checked_sub(1)?)?;
        let offset = address - start;
        (offset < CHUNK_BYTES && offset & 7 == 0).then_some((chunk, offset >> 3))
    }

    /// Whether `address` lies inside nursery storage, aligned or not. An address
    /// in a chunk must never be answered from the map.
    #[inline]
    pub(crate) fn in_nursery(&self, address: usize) -> bool {
        if address < self.lo || address >= self.hi {
            return false;
        }
        let after = self.starts.partition_point(|&(start, _)| start <= address);
        after > 0 && address - self.starts[after - 1].0 < CHUNK_BYTES
    }

    #[inline]
    pub(crate) fn get(&self, address: usize) -> Option<usize> {
        if let Some((chunk, slot)) = self.locate(address) {
            let value = self.dense[chunk][slot];
            return (value != NONE).then_some(value as usize);
        }
        if self.in_nursery(address) {
            return None;
        }
        self.map.get(&address).copied()
    }

    #[inline]
    pub(crate) fn contains(&self, address: usize) -> bool {
        self.get(address).is_some()
    }

    #[inline]
    pub(crate) fn insert(&mut self, address: usize, index: usize) {
        debug_assert!(index < NONE as usize);
        if let Some((chunk, slot)) = self.locate(address) {
            self.dense[chunk][slot] = index as u32;
        } else {
            self.map.insert(address, index);
        }
    }

    /// Index the object the bump allocator just placed at `slot` of nursery
    /// chunk `chunk`. Skips the address arithmetic `insert` would redo.
    #[inline]
    pub(crate) fn insert_bump(&mut self, chunk: usize, slot: usize, address: usize, index: usize) {
        debug_assert!(index < NONE as usize);
        match self.dense.get_mut(chunk) {
            Some(slots) => slots[slot] = index as u32,
            // Dense index disabled.
            None => {
                self.map.insert(address, index);
            }
        }
    }

    #[inline]
    pub(crate) fn remove(&mut self, address: usize) {
        if let Some((chunk, slot)) = self.locate(address) {
            self.dense[chunk][slot] = NONE;
        } else {
            self.map.remove(&address);
        }
    }

    /// Every `(address, index)` entry, in no order.
    pub(crate) fn entries(&self) -> Vec<(usize, usize)> {
        let mut all: Vec<(usize, usize)> = self.map.iter().map(|(&a, &i)| (a, i)).collect();
        for &(start, chunk) in &self.starts {
            for (slot, &value) in self.dense[chunk].iter().enumerate() {
                if value != NONE {
                    all.push((start + slot * 8, value as usize));
                }
            }
        }
        all
    }

    /// Drop every entry, leaving the chunk registrations in place.
    pub(crate) fn clear_entries(&mut self) {
        self.map.clear();
        for slots in &mut self.dense {
            slots.fill(NONE);
        }
    }

    /// A nursery chunk was added at `start`; it is chunk `position` in the
    /// nursery's list.
    pub(crate) fn register_chunk(&mut self, position: usize, start: usize) {
        if dense_index_disabled() {
            return;
        }
        debug_assert_eq!(position, self.dense.len());
        self.dense.push(vec![NONE; CHUNK_SLOTS].into_boxed_slice());
        let at = self.starts.partition_point(|&(s, _)| s < start);
        self.starts.insert(at, (start, position));
        self.refresh_bounds();
    }

    /// The nursery kept only its first `keep` chunks. The caller has already
    /// cleared the dirty extents (`clear_dirty`), so nothing indexed is lost.
    pub(crate) fn truncate_chunks(&mut self, keep: usize) {
        if keep >= self.dense.len() {
            return;
        }
        self.dense.truncate(keep);
        self.starts.retain(|&(_, chunk)| chunk < keep);
        self.refresh_bounds();
    }

    /// Forget the entries of the first `dirty_slots` slots of nursery chunk
    /// `chunk`: everything an epoch can have indexed there.
    pub(crate) fn clear_dirty(&mut self, chunk: usize, dirty_slots: usize) {
        if let Some(slots) = self.dense.get_mut(chunk) {
            slots[..dirty_slots].fill(NONE);
        }
    }

    fn refresh_bounds(&mut self) {
        self.lo = self.starts.first().map_or(0, |&(start, _)| start);
        self.hi = self.starts.last().map_or(0, |&(start, _)| start + CHUNK_BYTES);
    }
}

/// `ZUN_GC_NO_DENSE_INDEX=1` keeps every address in the hash map. Exists to
/// measure both sides in one binary; build-to-build comparison on this machine
/// carries +/-3 ns of noise, which cannot resolve a ~9 ns effect. Read once.
pub(crate) fn dense_index_disabled() -> bool {
    use std::sync::atomic::{AtomicU8, Ordering};
    static STATE: AtomicU8 = AtomicU8::new(0);
    match STATE.load(Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => {
            let disabled = std::env::var_os("ZUN_GC_NO_DENSE_INDEX")
                .is_some_and(|value| !value.is_empty() && value != "0");
            STATE.store(if disabled { 2 } else { 1 }, Ordering::Relaxed);
            disabled
        }
    }
}
