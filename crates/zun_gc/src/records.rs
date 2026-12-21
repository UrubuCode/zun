#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Generation {
    /// Newly allocated objects are candidates for a future nursery collection.
    Young,
    /// Objects that survived a full collection are retained in the old set.
    Old,
}

/// What the heap knows about one object that the object cannot say itself.
///
/// The field count and the payload length used to live here too. They are now
/// in the object's header word (see `zun_core::object_header`), which is read
/// through `Obj::field_count` / `Obj::payload_slots`: an allocation then writes
/// one cache line instead of two, and a record is half the size, so marking and
/// sweeping walk half the memory.
///
/// `addr` is kept because a record must be reachable from the record side (the
/// sweep walks records, not objects), and the liveness bits because a freed
/// object's header is not cleared -- asking a dead object for its size would
/// read whatever its storage now holds.
#[derive(Debug)]
pub(super) struct Record {
    pub(super) addr: *mut u64,
    pub(super) alive: bool,
    pub(super) marked: bool,
    pub(super) generation: Generation,
}

impl Record {
    /// Field slots of the object this record points at. Reads the object, so it
    /// is only meaningful while the record is alive and its storage is valid.
    pub(super) fn field_count(&self) -> usize {
        zun_core::header_field_count(unsafe { *self.addr })
    }

    /// Inline payload slots (bytes, never references) after the fields.
    pub(super) fn payload_slots(&self) -> usize {
        zun_core::header_payload_slots(unsafe { *self.addr })
    }

    /// Total slots the object occupies: header, fields and inline payload. The
    /// one place every size computation (relocation copy, free-list bucket,
    /// compaction accounting) must go through.
    pub(super) fn total_slots(&self) -> usize {
        zun_core::header_total_slots(unsafe { *self.addr })
    }
}
