/// A pointer to an allocated object: slot 0 is the type id (a `TypeDef` rid, or
/// `BUILTIN_BASE + kind` for a built-in), slot 1 is the
/// identity hash, and the remaining slots are fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Obj(pub(crate) *mut u64);

impl Obj {
    pub fn addr(self) -> *mut u64 {
        self.0
    }

    pub unsafe fn from_addr(addr: *mut u64) -> Obj {
        Obj(addr)
    }

    pub fn type_rid(self) -> u32 {
        zun_core::header_type_id(self.header())
    }

    /// The object's header word (slot 0): its type id and its body size.
    #[inline]
    pub fn header(self) -> u64 {
        unsafe { *self.0 }
    }

    /// Field slots the object was allocated with, from its own header.
    #[inline]
    pub fn field_count(self) -> usize {
        zun_core::header_field_count(self.header())
    }

    /// Inline payload slots after the fields, from its own header.
    #[inline]
    pub fn payload_slots(self) -> usize {
        zun_core::header_payload_slots(self.header())
    }

    /// Total slots the object occupies: header, fields and inline payload.
    /// This is what makes a bump-allocated region walkable without a table.
    #[inline]
    pub fn total_slots(self) -> usize {
        zun_core::header_total_slots(self.header())
    }

    /// The built-in kind this object was allocated as, or `None` for an
    /// instance of a user class (a `TypeDef` rid) and for an unlabelled word.
    pub fn runtime_kind(self) -> Option<zun_core::RuntimeKind> {
        zun_core::RuntimeKind::from_builtin_id(self.type_rid())
    }

    /// Whether the id is a user `TypeDef` rid, i.e. the object has a typed
    /// field layout. False for every built-in and for the unlabelled `0`.
    /// This is what `type_rid() != 0` meant before built-ins got ids of their
    /// own; use it where the intent is "a user class instance".
    pub fn has_typed_layout(self) -> bool {
        zun_core::RuntimeKind::is_typedef_rid(self.type_rid())
    }

    /// The `TypeDef` rid of a user-class instance, and `0` for everything else
    /// (every built-in, and an unlabelled word). Readers that walk a class
    /// chain, index `type_defs` or treat `0` as "no class" want this, not the raw
    /// id: it is what `type_rid()` answered for every built-in before built-ins
    /// got ids of their own, so a `0` sentinel downstream still means the same.
    pub fn typedef_rid(self) -> u32 {
        if self.has_typed_layout() {
            self.type_rid()
        } else {
            0
        }
    }

    pub fn identity_hash(self) -> u64 {
        unsafe { *self.0.add(1) }
    }

    pub fn field(self, index: usize) -> u64 {
        unsafe { *self.0.add(zun_core::OBJECT_HEADER_SLOTS + index) }
    }

    pub fn set_field(self, index: usize, value: u64) {
        unsafe { *self.0.add(zun_core::OBJECT_HEADER_SLOTS + index) = value }
    }
}
