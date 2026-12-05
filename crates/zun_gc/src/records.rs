#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Generation {
    /// Newly allocated objects are candidates for a future nursery collection.
    Young,
    /// Objects that survived a full collection are retained in the old set.
    Old,
}

#[derive(Debug)]
pub(super) struct Record {
    pub(super) addr: *mut u64,
    pub(super) field_count: usize,
    /// Slots of inline payload after the fields (bytes, never references).
    /// The object occupies `OBJECT_HEADER_SLOTS + field_count + payload_slots`.
    pub(super) payload_slots: usize,
    pub(super) alive: bool,
    pub(super) marked: bool,
    pub(super) generation: Generation,
}

impl Record {
    /// Total slots the object occupies: header, fields and inline payload. The
    /// one place every size computation (relocation copy, free-list bucket,
    /// compaction accounting) must go through.
    pub(super) fn total_slots(&self) -> usize {
        zun_core::OBJECT_HEADER_SLOTS + self.field_count + self.payload_slots
    }
}
