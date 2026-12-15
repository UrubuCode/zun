/// Stable identity of a callable Zun function value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(C)]
pub struct FunctionHandle {
    method_rid: u32,
    reserved: u32,
    environment: usize,
}

/// Native layout of [`FunctionHandle`], exported so the JIT function carrier is
/// derived from the real type instead of restating it. The fields are private,
/// so only this crate can take their offsets; `zun_codegen::fn_abi` consumes
/// these and cross-checks them against its carrier. The identity word starts at
/// `method_rid` (with `reserved` packed into its high half).
pub const FUNCTION_HANDLE_IDENTITY_OFFSET: usize = std::mem::offset_of!(FunctionHandle, method_rid);
pub const FUNCTION_HANDLE_ENVIRONMENT_OFFSET: usize =
    std::mem::offset_of!(FunctionHandle, environment);
pub const FUNCTION_HANDLE_SIZE: usize = std::mem::size_of::<FunctionHandle>();
pub const FUNCTION_HANDLE_ALIGN: usize = std::mem::align_of::<FunctionHandle>();

/// `reserved` discriminant marking a `bind`-produced bound function. Its
/// `environment` points to the GC-managed bound record (target + prepended
/// arguments) rather than a closure environment, and `method_rid` is unused.
const BOUND_TAG: u32 = 1;

impl FunctionHandle {
    pub const fn new(method_rid: u32, environment: Option<usize>) -> Self {
        Self {
            method_rid,
            reserved: 0,
            environment: match environment {
                Some(address) => address,
                None => 0,
            },
        }
    }

    /// A bound function value (`Function.prototype.bind`). `record` is the
    /// address of the managed bound record holding the target function and the
    /// prepended arguments; it is traced through the handle's `environment`
    /// slot exactly like a closure environment.
    pub const fn new_bound(record: usize) -> Self {
        Self {
            method_rid: 0,
            reserved: BOUND_TAG,
            environment: record,
        }
    }

    pub const fn method_rid(self) -> u32 {
        self.method_rid
    }
    pub const fn environment(self) -> Option<usize> {
        if self.environment == 0 {
            None
        } else {
            Some(self.environment)
        }
    }

    /// Whether this handle is a `bind`-produced bound function whose
    /// `environment` is a bound record rather than a closure environment.
    pub const fn is_bound(self) -> bool {
        self.reserved == BOUND_TAG
    }

    /// Whether this is an ordinary function value: a declared function or a
    /// closure, and nothing else. Defined as the negation of every other kind
    /// of handle (bound, generator method, built-in method), plus the zero rid
    /// no method has, so a kind added later with its own predicate must be
    /// added here. `reserved` is 0 exactly for the handles [`Self::new`]
    /// builds; the unit tests pin this against every constructor.
    pub const fn is_plain(self) -> bool {
        !self.is_bound()
            && self.generator_method().is_none()
            && self.builtin_method().is_none()
            && self.reserved == 0
            && self.method_rid != 0
    }

    /// Return this handle with its managed closure environment relocated,
    /// preserving the bound discriminant so a bound function stays bound after
    /// a GC compaction.
    pub const fn relocate_environment(self, address: Option<usize>) -> Self {
        Self {
            method_rid: self.method_rid,
            reserved: self.reserved,
            environment: match address {
                Some(address) => address,
                None => 0,
            },
        }
    }

    /// Pack this handle into the two machine words of the JIT function carrier:
    /// the identity word is `method_rid` in the low 32 bits and `reserved`
    /// (the bound discriminant) in the high 32 bits; the second word is the
    /// `environment` address (a managed GC pointer, or 0). The carrier mirrors
    /// this layout so a function value can cross the JIT boundary without
    /// losing its closure environment to the one-word rid representation.
    pub const fn to_carrier_words(self) -> (u64, u64) {
        let identity = (self.method_rid as u64) | ((self.reserved as u64) << 32);
        (identity, self.environment as u64)
    }

    /// Reconstruct a handle from the two carrier words produced by
    /// [`Self::to_carrier_words`]. Inverse of that packing; the bound
    /// discriminant in the high half of `identity` is preserved.
    pub const fn from_carrier_words(identity: u64, environment: u64) -> Self {
        Self {
            method_rid: identity as u32,
            reserved: (identity >> 32) as u32,
            environment: environment as usize,
        }
    }
}

/// `reserved` base marking a generator method value (`gen.next`, `gen.return`,
/// `gen.throw`): the low bits select the method and `environment` is the
/// generator object (traced like a closure environment).
const GENERATOR_METHOD_BASE: u32 = 16;

impl FunctionHandle {
    /// A generator method value; `kind` is 0 = next, 1 = return, 2 = throw.
    pub const fn new_generator_method(kind: u32, generator: usize) -> Self {
        Self {
            method_rid: 0,
            reserved: GENERATOR_METHOD_BASE + kind,
            environment: generator,
        }
    }

    /// The generator method selector (0 next, 1 return, 2 throw) when this
    /// handle is a generator method value.
    pub const fn generator_method(self) -> Option<u32> {
        if self.reserved >= GENERATOR_METHOD_BASE && self.reserved < GENERATOR_METHOD_BASE + 3 {
            Some(self.reserved - GENERATOR_METHOD_BASE)
        } else {
            None
        }
    }

    /// A built-in method value with no code of its own (`RegExp.prototype[Symbol.replace]`
    /// and friends); `kind` is the built-in's selector.
    pub const fn new_builtin_method(kind: u32) -> Self {
        Self {
            method_rid: 0,
            reserved: BUILTIN_METHOD_BASE + kind,
            environment: 0,
        }
    }

    /// A built-in method value carrying a managed object in its environment
    /// slot (traced like a closure environment).
    pub const fn new_builtin_method_with_env(kind: u32, environment: usize) -> Self {
        Self {
            method_rid: 0,
            reserved: BUILTIN_METHOD_BASE + kind,
            environment,
        }
    }

    /// The built-in selector when this handle is a built-in method value.
    pub const fn builtin_method(self) -> Option<u32> {
        if self.reserved >= BUILTIN_METHOD_BASE {
            Some(self.reserved - BUILTIN_METHOD_BASE)
        } else {
            None
        }
    }
}

/// `reserved` base marking a built-in method value (identity only).
const BUILTIN_METHOD_BASE: u32 = 1 << 16;

#[cfg(test)]
mod tests {
    use super::FunctionHandle;

    #[test]
    fn only_new_builds_a_plain_handle() {
        assert!(FunctionHandle::new(7, None).is_plain());
        assert!(FunctionHandle::new(7, Some(0x1000)).is_plain());
        assert!(!FunctionHandle::new(0, None).is_plain());
        assert!(!FunctionHandle::new_bound(0x2000).is_plain());
        for kind in 0..3 {
            assert!(!FunctionHandle::new_generator_method(kind, 0x3000).is_plain());
        }
        for kind in [0, 1, 15, 16, 200] {
            assert!(!FunctionHandle::new_builtin_method(kind).is_plain());
            assert!(!FunctionHandle::new_builtin_method_with_env(kind, 0x4000).is_plain());
        }
        // The carrier round trip and a relocation keep the kind.
        let plain = FunctionHandle::new(9, Some(0x10));
        let (identity, environment) = plain.to_carrier_words();
        assert!(FunctionHandle::from_carrier_words(identity, environment).is_plain());
        assert!(plain.relocate_environment(Some(0x20)).is_plain());
        let bound = FunctionHandle::new_bound(0x10);
        assert!(!bound.relocate_environment(Some(0x20)).is_plain());
        // Any other `reserved` value is not a handle this crate builds, and is
        // not plain either.
        for reserved in [2u64, 15, 19, 65535] {
            let odd = FunctionHandle::from_carrier_words(9 | (reserved << 32), 0x10);
            assert!(!odd.is_plain(), "reserved {reserved}");
        }
    }

    #[test]
    fn plain_handle_is_not_bound() {
        let handle = FunctionHandle::new(7, Some(0x1000));
        assert!(!handle.is_bound());
        assert_eq!(handle.method_rid(), 7);
        assert_eq!(handle.environment(), Some(0x1000));
    }

    #[test]
    fn bound_handle_carries_its_record_and_relocates_preserving_the_tag() {
        let handle = FunctionHandle::new_bound(0x2000);
        assert!(handle.is_bound());
        assert_eq!(handle.environment(), Some(0x2000));
        let moved = handle.relocate_environment(Some(0x3000));
        assert!(
            moved.is_bound(),
            "relocation must keep the bound discriminant"
        );
        assert_eq!(moved.environment(), Some(0x3000));
    }

    #[test]
    fn carrier_words_round_trip_a_plain_closure_handle() {
        let handle = FunctionHandle::new(7, Some(0x4000));
        let (identity, environment) = handle.to_carrier_words();
        assert_eq!(identity, 7, "no bound tag, so identity is just the rid");
        assert_eq!(environment, 0x4000);
        assert_eq!(
            FunctionHandle::from_carrier_words(identity, environment),
            handle
        );
    }

    #[test]
    fn carrier_words_round_trip_a_no_environment_handle() {
        let handle = FunctionHandle::new(42, None);
        let (identity, environment) = handle.to_carrier_words();
        assert_eq!(
            environment, 0,
            "a no-closure function has a zero environment word"
        );
        let back = FunctionHandle::from_carrier_words(identity, environment);
        assert_eq!(back, handle);
        assert_eq!(back.environment(), None);
    }

    #[test]
    fn carrier_words_round_trip_a_bound_handle_preserving_the_tag() {
        let handle = FunctionHandle::new_bound(0x5000);
        let (identity, environment) = handle.to_carrier_words();
        let back = FunctionHandle::from_carrier_words(identity, environment);
        assert_eq!(back, handle);
        assert!(
            back.is_bound(),
            "the bound discriminant survives the carrier round-trip"
        );
        assert_eq!(back.environment(), Some(0x5000));
    }
}
