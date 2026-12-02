/// Runtime tag carried by a dynamically typed `Any` value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum AnyTag {
    Int = 0,
    Float = 1,
    Bool = 2,
    Object = 3,
    String = 4,
    Null = 5,
    Void = 6,
    ClassDescriptor = 7,
    Symbol = 8,
}

impl AnyTag {
    /// The one tag whose payload is a managed heap address. Compiled code splits
    /// an `any` into `bits | obj` by comparing its tag with this constant, and
    /// every Rust-side root scan asks [`AnyTag::is_managed_reference`]; both
    /// derive from this single definition. A string handle is deliberately not
    /// one: handles never move, and the string sweep finds them conservatively.
    pub const MANAGED_REFERENCE: AnyTag = AnyTag::Object;

    /// Whether a value of this tag carries a payload the collector may move or
    /// free (a managed object address). `String` is an index into the
    /// append-only string table, `Symbol` an isolate-local index and
    /// `ClassDescriptor` a metadata token: all immediates. The match is
    /// deliberately exhaustive so a new tag must be classified here.
    pub const fn is_managed_reference(self) -> bool {
        match self {
            AnyTag::Object => true,
            AnyTag::Int
            | AnyTag::Float
            | AnyTag::Bool
            | AnyTag::String
            | AnyTag::Null
            | AnyTag::Void
            | AnyTag::ClassDescriptor
            | AnyTag::Symbol => false,
        }
    }

    /// Decode the stable tag byte used by native/JIT ABI boundaries.
    pub const fn from_raw(value: u8) -> Option<Self> {
        match value {
            0 => Some(Self::Int),
            1 => Some(Self::Float),
            2 => Some(Self::Bool),
            3 => Some(Self::Object),
            4 => Some(Self::String),
            5 => Some(Self::Null),
            6 => Some(Self::Void),
            7 => Some(Self::ClassDescriptor),
            8 => Some(Self::Symbol),
            _ => None,
        }
    }
}

/// Explicit tagged-union representation for opt-in dynamic values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(C)]
pub struct Any {
    tag: AnyTag,
    payload: u64,
}

/// Byte layout of [`Any`], derived from the struct itself so native code cannot
/// drift from it. The fields are private, so only this crate can take their offsets;
/// `zun_codegen::any_abi` consumes these and cross-checks them against its carrier.
pub const ANY_TAG_OFFSET: usize = std::mem::offset_of!(Any, tag);
pub const ANY_PAYLOAD_OFFSET: usize = std::mem::offset_of!(Any, payload);
pub const ANY_SIZE: usize = std::mem::size_of::<Any>();
pub const ANY_ALIGN: usize = std::mem::align_of::<Any>();

impl Any {
    pub const fn void() -> Self {
        Self {
            tag: AnyTag::Void,
            payload: 0,
        }
    }
    /// An array hole (elision / never-written index): reads as `undefined`
    /// everywhere, but own-key enumeration can tell it from a stored `undefined`.
    pub const fn hole() -> Self {
        Self {
            tag: AnyTag::Void,
            payload: 1,
        }
    }
    pub const fn is_hole(self) -> bool {
        matches!(self.tag, AnyTag::Void) && self.payload == 1
    }
    pub const fn null() -> Self {
        Self {
            tag: AnyTag::Null,
            payload: 0,
        }
    }
    pub const fn int(value: i64) -> Self {
        Self {
            tag: AnyTag::Int,
            payload: value as u64,
        }
    }
    pub const fn float(value: f64) -> Self {
        Self {
            tag: AnyTag::Float,
            payload: value.to_bits(),
        }
    }
    pub const fn bool(value: bool) -> Self {
        Self {
            tag: AnyTag::Bool,
            payload: value as u64,
        }
    }
    pub const fn object(address: usize) -> Self {
        Self {
            tag: AnyTag::Object,
            payload: address as u64,
        }
    }
    pub const fn string(handle: u32) -> Self {
        Self {
            tag: AnyTag::String,
            payload: handle as u64,
        }
    }
    /// An opaque class descriptor for a realm base type (PLAN §3.1). The payload
    /// is a metadata token identifying the base type; the value is immediate
    /// (not a managed reference), so the GC traces straight past it.
    pub const fn class_descriptor(token: u32) -> Self {
        Self {
            tag: AnyTag::ClassDescriptor,
            payload: token as u64,
        }
    }
    /// A first-class Symbol value. The payload is a [`SymbolId`](crate::SymbolId);
    /// the value is immediate (an isolate-local symbol index, not a managed
    /// reference), so the GC traces straight past it like a class descriptor.
    pub const fn symbol(id: crate::SymbolId) -> Self {
        Self {
            tag: AnyTag::Symbol,
            payload: id.get(),
        }
    }
    /// Return the two machine-word components used by the native/JIT ABI.
    pub const fn raw_parts(self) -> (u8, u64) {
        (self.tag as u8, self.payload)
    }
    /// Reconstruct an `Any` value from validated ABI components.
    pub const fn from_raw_parts(tag: u8, payload: u64) -> Option<Self> {
        match AnyTag::from_raw(tag) {
            Some(tag) => Some(Self { tag, payload }),
            None => None,
        }
    }
    pub const fn tag(self) -> AnyTag {
        self.tag
    }
    pub const fn as_int(self) -> Option<i64> {
        match self.tag {
            AnyTag::Int => Some(self.payload as i64),
            _ => None,
        }
    }
    pub const fn as_float(self) -> Option<f64> {
        match self.tag {
            AnyTag::Float => Some(f64::from_bits(self.payload)),
            _ => None,
        }
    }
    pub const fn as_bool(self) -> Option<bool> {
        match self.tag {
            AnyTag::Bool => Some(self.payload != 0),
            _ => None,
        }
    }
    pub const fn as_object(self) -> Option<usize> {
        match self.tag {
            AnyTag::Object => Some(self.payload as usize),
            _ => None,
        }
    }
    pub fn map_object_address(self, map: impl FnOnce(usize) -> usize) -> Self {
        match self.as_object() {
            Some(address) => Self::object(map(address)),
            None => self,
        }
    }
    pub const fn as_string(self) -> Option<u32> {
        match self.tag {
            AnyTag::String => Some(self.payload as u32),
            _ => None,
        }
    }
    pub const fn as_class_descriptor(self) -> Option<u32> {
        match self.tag {
            AnyTag::ClassDescriptor => Some(self.payload as u32),
            _ => None,
        }
    }
    pub const fn as_symbol(self) -> Option<crate::SymbolId> {
        match self.tag {
            AnyTag::Symbol => Some(crate::SymbolId::from_raw(self.payload)),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Any, AnyTag};

    #[test]
    fn any_abi_roundtrips_tag_and_payload_words() {
        for value in [
            Any::int(-7),
            Any::float(2.5),
            Any::bool(true),
            Any::object(0x1234),
            Any::string(9),
            Any::null(),
            Any::void(),
            Any::class_descriptor(3),
            Any::symbol(crate::SymbolId::from_raw(4)),
        ] {
            let (tag, payload) = value.raw_parts();
            assert_eq!(Any::from_raw_parts(tag, payload), Some(value));
        }
        assert_eq!(Any::class_descriptor(3).as_class_descriptor(), Some(3));
        assert_eq!(
            Any::symbol(crate::SymbolId::from_raw(4)).as_symbol(),
            Some(crate::SymbolId::from_raw(4))
        );
        assert_eq!(Any::from_raw_parts(255, 0), None);
        assert_eq!(core::mem::size_of::<Any>(), 16);
        assert_eq!(core::mem::align_of::<Any>(), 8);
        // Exactly one tag is a managed reference, and it is the published constant.
        let managed: Vec<u8> = (0u8..=8)
            .filter(|&raw| AnyTag::from_raw(raw).unwrap().is_managed_reference())
            .collect();
        assert_eq!(managed, vec![AnyTag::MANAGED_REFERENCE as u8]);
        assert_eq!(AnyTag::from_raw(5), Some(AnyTag::Null));
        assert_eq!(AnyTag::from_raw(6), Some(AnyTag::Void));
    }
}
