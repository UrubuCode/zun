use crate::fast_hash::HashMap;

use crate::Obj;

static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Address translations produced by a future compacting collection.
///
/// The map is intentionally separate from collection: building it and using
/// it to rewrite known reference slots can be tested before relocation is
/// enabled in the collector.
#[derive(Debug)]
pub struct RelocationMap {
    addresses: HashMap<usize, usize>,
    /// Unique to this relocation (see [`RelocationMap::id`]).
    id: u64,
}

impl Default for RelocationMap {
    fn default() -> Self {
        Self::with_capacity(0)
    }
}

impl RelocationMap {
    pub fn new() -> Self {
        Self::default()
    }

    /// An empty map with room for `capacity` translations, so a collection that
    /// knows how many objects it moves does not regrow the table as it fills.
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            addresses: HashMap::with_capacity_and_hasher(capacity, Default::default()),
            id: NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        }
    }

    /// A number no other relocation has, never zero. A holder of references that
    /// several root owners reach records it to be rewritten only once: a new
    /// address can equal the old one of another object.
    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn is_empty(&self) -> bool {
        self.addresses.is_empty()
    }

    /// The number of objects the map relocates.
    pub fn len(&self) -> usize {
        self.addresses.len()
    }

    pub fn insert(&mut self, old: Obj, new: Obj) {
        self.insert_addresses(old.addr() as usize, new.addr() as usize);
    }

    pub fn insert_addresses(&mut self, old: usize, new: usize) {
        self.addresses.insert(old, new);
    }

    pub fn relocate(&self, object: Obj) -> Obj {
        let address = self.relocate_address(object.addr() as usize);
        unsafe { Obj::from_addr(address as *mut u64) }
    }

    pub fn relocate_address(&self, address: usize) -> usize {
        self.addresses.get(&address).copied().unwrap_or(address)
    }

    /// Rewrite a slot known by the collector to contain a managed object
    /// reference. Non-reference slots must never be passed here.
    ///
    /// # Safety
    /// `slot` must be a valid, writable pointer to an eight-byte reference
    /// slot for the duration of this call.
    pub unsafe fn rewrite_slot(&self, slot: *mut u64) -> bool {
        let old = unsafe { slot.read_unaligned() as usize };
        let new = self.relocate_address(old);
        if old == new {
            false
        } else {
            unsafe { slot.write_unaligned(new as u64) };
            true
        }
    }
}

#[cfg(test)]
mod tests {
    use super::RelocationMap;

    #[test]
    fn translates_objects_and_reference_slots() {
        let old = 0x1000usize;
        let new = 0x2000usize;
        let mut map = RelocationMap::new();
        map.insert_addresses(old, new);

        assert_eq!(map.relocate_address(old), new);
        assert_eq!(map.relocate_address(0), 0);

        let mut slot = old as u64;
        assert!(unsafe { map.rewrite_slot(&mut slot) });
        assert_eq!(slot, new as u64);
        assert!(!unsafe { map.rewrite_slot(&mut slot) });
    }
}
