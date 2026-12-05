#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(transparent)]
pub struct IntrinsicId(pub u32);

impl IntrinsicId {
    pub const fn new(raw: u32) -> Self {
        Self(raw)
    }
    pub const fn get(self) -> u32 {
        self.0
    }
}

/// Stable positional identity for the runtime's built-in types.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum CoreTypeId {
    Object = 0,
    String = 1,
    Number = 2,
    Boolean = 3,
    Array = 4,
    Function = 5,
    /// Managed Promise state-machine result object.
    Promise = 6,
    /// Managed arbitrary-precision integer payload.
    BigInt = 7,
}

impl CoreTypeId {
    pub const fn new(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::Object),
            1 => Some(Self::String),
            2 => Some(Self::Number),
            3 => Some(Self::Boolean),
            4 => Some(Self::Array),
            5 => Some(Self::Function),
            6 => Some(Self::Promise),
            7 => Some(Self::BigInt),
            _ => None,
        }
    }
    pub const fn get(self) -> u8 {
        self as u8
    }
}

/// First header id of the built-in band. A user `TypeDef` rid is stored as
/// itself and so must stay below this; a module cannot have 2^31 types.
pub const BUILTIN_BASE: u32 = 0x8000_0000;

/// Defines `RuntimeKind` together with its numeric mapping from one list, so a
/// variant cannot exist without a number and the decode table cannot drift
/// from the encode table.
macro_rules! runtime_kinds {
    ($($(#[$doc:meta])* $name:ident = $value:literal,)+) => {
        /// What an allocated object *is*, as encoded in the single id stored in
        /// header slot 0 (what `Obj::type_rid()` returns).
        ///
        /// That word used to be overloaded: `0` meant both `CoreTypeId::Object` and
        /// "no typed layout", `1..=7` were `CoreTypeId` values that were also valid
        /// `TypeDef` rids, and about two thirds of the allocation sites passed `0`,
        /// so a built-in's kind was encoded only by *which side table held its
        /// address*. Now a user `TypeDef` rid `R` is stored as `R` and a built-in
        /// kind `K` as `BUILTIN_BASE + K`; the two bands cannot collide.
        /// `TypedInstance` is the one kind with no built-in id of its own: its id
        /// is the `TypeDef` rid.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        #[repr(u32)]
        pub enum RuntimeKind {
            $($(#[$doc])* $name = $value,)+
        }

        impl RuntimeKind {
            /// Every kind, in declaration order.
            pub const ALL: &'static [RuntimeKind] = &[$(RuntimeKind::$name,)+];

            /// The header encoding. Never zero.
            pub const fn to_u32(self) -> u32 {
                match self {
                    $(RuntimeKind::$name => $value,)+
                }
            }

            /// The id stored in the header for a built-in kind: `BUILTIN_BASE + K`.
            /// `TypedInstance` has none (its id is a `TypeDef` rid), hence `None`.
            pub const fn builtin_id(self) -> Option<u32> {
                match self {
                    RuntimeKind::TypedInstance => None,
                    other => Some(BUILTIN_BASE + other.to_u32()),
                }
            }

            /// Decode a stored header id. Only values at or above `BUILTIN_BASE`
            /// name a built-in kind; a `TypeDef` rid (or `0`) is `None`.
            pub const fn from_builtin_id(id: u32) -> Option<Self> {
                if id < BUILTIN_BASE {
                    return None;
                }
                match Self::from_u32(id - BUILTIN_BASE) {
                    Some(RuntimeKind::TypedInstance) => None,
                    other => other,
                }
            }

            /// Whether `id` is a `TypeDef` rid rather than a built-in id.
            pub const fn is_typedef_rid(id: u32) -> bool {
                id != 0 && id < BUILTIN_BASE
            }

            /// Decode a header half. `0` (unlabelled) and unknown values are `None`.
            pub const fn from_u32(raw: u32) -> Option<Self> {
                match raw {
                    $($value => Some(RuntimeKind::$name),)+
                    _ => None,
                }
            }
        }
    };
}

runtime_kinds! {
    /// A dynamic property bag (`{}`): `alloc_dynamic`, no typed layout.
    PlainObject = 1,
    /// An instance of a user class; the low half's `TypeDef` rid describes its
    /// fixed field layout.
    TypedInstance = 2,
    Array = 3,
    /// An `ArrayBuffer`.
    ArrayBuffer = 4,
    DataView = 5,
    /// Any typed-array view. A Node `Buffer` is a `TypedArray` with a brand
    /// flag, not a separate kind: the brand is applied after allocation.
    TypedArray = 6,
    ArrayIterator = 7,
    SetIterator = 8,
    MapIterator = 9,
    Generator = 10,
    Date = 11,
    Error = 12,
    Map = 13,
    Set = 14,
    WeakMap = 15,
    WeakSet = 16,
    WeakRef = 17,
    FinalizationRegistry = 18,
    Promise = 19,
    RegExp = 20,
    BigInt = 21,
    Proxy = 22,
}

#[cfg(test)]
mod runtime_kind_tests {
    use super::RuntimeKind;

    #[test]
    fn every_kind_round_trips_and_zero_is_unlabelled() {
        assert_eq!(RuntimeKind::from_builtin_id(0), None);
        assert_eq!(RuntimeKind::from_builtin_id(8), None);
        for &kind in RuntimeKind::ALL {
            match kind.builtin_id() {
                None => assert_eq!(kind, RuntimeKind::TypedInstance),
                Some(id) => {
                    assert!(id >= super::BUILTIN_BASE);
                    assert_eq!(RuntimeKind::from_builtin_id(id), Some(kind));
                }
            }
        }
        assert_eq!(RuntimeKind::from_u32(0), None);
        for &kind in RuntimeKind::ALL {
            assert_ne!(kind.to_u32(), 0);
            assert_eq!(RuntimeKind::from_u32(kind.to_u32()), Some(kind));
        }
        let mut raws: Vec<u32> = RuntimeKind::ALL.iter().map(|k| k.to_u32()).collect();
        raws.sort_unstable();
        raws.dedup();
        assert_eq!(raws.len(), RuntimeKind::ALL.len(), "numbers are unique");
        assert_eq!(RuntimeKind::from_u32(raws.last().unwrap() + 1), None);
    }
}
