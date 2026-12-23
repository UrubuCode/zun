//! The descriptor algebra the proxy invariants of §10.5 are stated in.
//!
//! Everything here is a pure function over descriptor *shapes*: which
//! attributes a descriptor carries and the value of the boolean ones. The
//! three identity questions the specification also asks -- `SameValue` over
//! `[[Value]]`, `[[Get]]` and `[[Set]]` -- need the managed heap, so the
//! caller answers them and passes the answers in ([`SameFields`]). That keeps
//! `ValidateAndApplyPropertyDescriptor` (§10.1.6.2) testable without a heap,
//! which is where the proxy invariants actually live.

/// A property descriptor reduced to what §10.1.6.2 inspects when `O` is
/// `undefined`: the presence of each attribute, and the value of the three
/// boolean ones.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct DescShape {
    pub(crate) has_value: bool,
    pub(crate) has_writable: bool,
    pub(crate) has_get: bool,
    pub(crate) has_set: bool,
    pub(crate) has_enumerable: bool,
    pub(crate) has_configurable: bool,
    pub(crate) writable: bool,
    pub(crate) enumerable: bool,
    pub(crate) configurable: bool,
}

impl DescShape {
    /// IsAccessorDescriptor (§6.2.6.1).
    pub(crate) fn is_accessor(&self) -> bool {
        self.has_get || self.has_set
    }

    /// IsDataDescriptor (§6.2.6.2).
    pub(crate) fn is_data(&self) -> bool {
        self.has_value || self.has_writable
    }

    /// IsGenericDescriptor (§6.2.6.3).
    pub(crate) fn is_generic(&self) -> bool {
        !self.is_accessor() && !self.is_data()
    }

    /// Whether the descriptor carries no attribute at all. §10.1.6.2 step 3
    /// accepts such a descriptor unconditionally.
    pub(crate) fn is_empty(&self) -> bool {
        !(self.has_value
            || self.has_writable
            || self.has_get
            || self.has_set
            || self.has_enumerable
            || self.has_configurable)
    }

    /// CompletePropertyDescriptor (§6.2.6.6): fill every absent attribute with
    /// its default. A generic descriptor completes as a data descriptor.
    pub(crate) fn complete(mut self) -> Self {
        if self.is_generic() || self.is_data() {
            self.has_value = true;
            if !self.has_writable {
                self.has_writable = true;
                self.writable = false;
            }
        } else {
            self.has_get = true;
            self.has_set = true;
        }
        if !self.has_enumerable {
            self.has_enumerable = true;
            self.enumerable = false;
        }
        if !self.has_configurable {
            self.has_configurable = true;
            self.configurable = false;
        }
        self
    }
}

/// The `SameValue` answers §10.1.6.2 needs about the non-boolean attributes of
/// the two descriptors it compares. Each field is only consulted when both
/// descriptors carry the matching attribute, so the default -- "they differ" --
/// is never read for an attribute that is absent.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct SameFields {
    /// `SameValue(Desc.[[Value]], current.[[Value]])`.
    pub(crate) value: bool,
    /// `SameValue(Desc.[[Get]], current.[[Get]])`.
    pub(crate) get: bool,
    /// `SameValue(Desc.[[Set]], current.[[Set]])`.
    pub(crate) set: bool,
}

#[cfg(test)]
impl SameFields {
    /// Every attribute compares equal. Useful where the caller already knows
    /// the two descriptors describe the same property.
    pub(crate) fn all_equal() -> Self {
        Self {
            value: true,
            get: true,
            set: true,
        }
    }
}

/// ValidateAndApplyPropertyDescriptor (§10.1.6.2) with `O` set to `undefined`:
/// the validation half of the algorithm, with the "apply" steps skipped
/// because there is no object to apply to.
///
/// `current` is `None` for `undefined`, meaning the property does not exist.
pub(crate) fn validate_and_apply(
    extensible: bool,
    desc: &DescShape,
    current: Option<&DescShape>,
    same: SameFields,
) -> bool {
    // Step 1: the property does not exist yet.
    let Some(current) = current else {
        return extensible;
    };
    // Step 3: a descriptor with no attributes asks for nothing.
    if desc.is_empty() {
        return true;
    }
    // Step 4: a non-configurable property refuses most changes.
    if current.has_configurable && !current.configurable {
        // 4.a
        if desc.has_configurable && desc.configurable {
            return false;
        }
        // 4.b
        if desc.has_enumerable && desc.enumerable != current.enumerable {
            return false;
        }
        // 4.c
        if !desc.is_generic() && desc.is_accessor() != current.is_accessor() {
            return false;
        }
        // 4.d
        if current.is_accessor() {
            if desc.has_get && !same.get {
                return false;
            }
            if desc.has_set && !same.set {
                return false;
            }
        } else if !current.writable {
            // 4.e
            if desc.has_writable && desc.writable {
                return false;
            }
            if desc.has_value && !same.value {
                return false;
            }
        }
    }
    true
}

/// IsCompatiblePropertyDescriptor (§10.1.6.3): the same algorithm with no
/// object and no property name.
pub(crate) fn is_compatible(
    extensible: bool,
    desc: &DescShape,
    current: Option<&DescShape>,
    same: SameFields,
) -> bool {
    validate_and_apply(extensible, desc, current, same)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data(writable: bool, enumerable: bool, configurable: bool) -> DescShape {
        DescShape {
            has_value: true,
            has_writable: true,
            has_enumerable: true,
            has_configurable: true,
            writable,
            enumerable,
            configurable,
            ..DescShape::default()
        }
    }

    fn accessor(enumerable: bool, configurable: bool) -> DescShape {
        DescShape {
            has_get: true,
            has_set: true,
            has_enumerable: true,
            has_configurable: true,
            enumerable,
            configurable,
            ..DescShape::default()
        }
    }

    #[test]
    fn absent_property_needs_an_extensible_object() {
        let desc = data(true, true, true);
        assert!(validate_and_apply(true, &desc, None, SameFields::default()));
        assert!(!validate_and_apply(
            false,
            &desc,
            None,
            SameFields::default()
        ));
    }

    #[test]
    fn an_empty_descriptor_is_always_accepted() {
        let current = data(false, false, false);
        assert!(validate_and_apply(
            false,
            &DescShape::default(),
            Some(&current),
            SameFields::default(),
        ));
    }

    #[test]
    fn a_configurable_property_accepts_every_change() {
        let current = data(false, false, true);
        let desc = accessor(true, true);
        assert!(validate_and_apply(
            false,
            &desc,
            Some(&current),
            SameFields::default(),
        ));
    }

    #[test]
    fn non_configurable_refuses_becoming_configurable() {
        let current = data(true, true, false);
        let desc = DescShape {
            has_configurable: true,
            configurable: true,
            ..DescShape::default()
        };
        assert!(!validate_and_apply(
            true,
            &desc,
            Some(&current),
            SameFields::all_equal(),
        ));
    }

    #[test]
    fn non_configurable_refuses_changing_enumerability() {
        let current = data(true, true, false);
        let desc = DescShape {
            has_enumerable: true,
            enumerable: false,
            ..DescShape::default()
        };
        assert!(!validate_and_apply(
            true,
            &desc,
            Some(&current),
            SameFields::all_equal(),
        ));
    }

    #[test]
    fn non_configurable_refuses_switching_between_data_and_accessor() {
        let current = data(true, true, false);
        let desc = accessor(true, false);
        assert!(!validate_and_apply(
            true,
            &desc,
            Some(&current),
            SameFields::all_equal(),
        ));
        let current = accessor(true, false);
        let desc = data(true, true, false);
        assert!(!validate_and_apply(
            true,
            &desc,
            Some(&current),
            SameFields::all_equal(),
        ));
    }

    #[test]
    fn non_configurable_accessor_refuses_a_different_getter() {
        let current = accessor(true, false);
        let desc = DescShape {
            has_get: true,
            ..DescShape::default()
        };
        assert!(!validate_and_apply(
            true,
            &desc,
            Some(&current),
            SameFields {
                get: false,
                ..SameFields::all_equal()
            },
        ));
        assert!(validate_and_apply(
            true,
            &desc,
            Some(&current),
            SameFields::all_equal(),
        ));
    }

    #[test]
    fn non_configurable_accessor_refuses_a_different_setter() {
        let current = accessor(true, false);
        let desc = DescShape {
            has_set: true,
            ..DescShape::default()
        };
        assert!(!validate_and_apply(
            true,
            &desc,
            Some(&current),
            SameFields {
                set: false,
                ..SameFields::all_equal()
            },
        ));
    }

    #[test]
    fn frozen_data_property_refuses_becoming_writable() {
        let current = data(false, true, false);
        let desc = DescShape {
            has_writable: true,
            writable: true,
            ..DescShape::default()
        };
        assert!(!validate_and_apply(
            true,
            &desc,
            Some(&current),
            SameFields::all_equal(),
        ));
    }

    #[test]
    fn frozen_data_property_refuses_a_different_value() {
        let current = data(false, true, false);
        let desc = DescShape {
            has_value: true,
            ..DescShape::default()
        };
        assert!(!validate_and_apply(
            true,
            &desc,
            Some(&current),
            SameFields {
                value: false,
                ..SameFields::all_equal()
            },
        ));
        assert!(validate_and_apply(
            true,
            &desc,
            Some(&current),
            SameFields::all_equal(),
        ));
    }

    #[test]
    fn a_writable_non_configurable_property_still_takes_a_new_value() {
        let current = data(true, true, false);
        let desc = DescShape {
            has_value: true,
            ..DescShape::default()
        };
        assert!(validate_and_apply(
            true,
            &desc,
            Some(&current),
            SameFields {
                value: false,
                ..SameFields::all_equal()
            },
        ));
    }

    #[test]
    fn complete_fills_a_generic_descriptor_as_data() {
        let completed = DescShape::default().complete();
        assert!(completed.is_data());
        assert!(completed.has_value);
        assert!(completed.has_writable && !completed.writable);
        assert!(completed.has_enumerable && !completed.enumerable);
        assert!(completed.has_configurable && !completed.configurable);
    }

    #[test]
    fn complete_keeps_an_accessor_an_accessor() {
        let completed = DescShape {
            has_get: true,
            ..DescShape::default()
        }
        .complete();
        assert!(completed.is_accessor());
        assert!(completed.has_set);
        assert!(!completed.has_value);
        assert!(!completed.has_writable);
    }

    #[test]
    fn complete_does_not_overwrite_a_present_attribute() {
        let completed = DescShape {
            has_writable: true,
            writable: true,
            has_configurable: true,
            configurable: true,
            ..DescShape::default()
        }
        .complete();
        assert!(completed.writable);
        assert!(completed.configurable);
    }

    #[test]
    fn is_compatible_is_validate_with_no_object() {
        let current = data(false, true, false);
        let desc = DescShape {
            has_writable: true,
            writable: true,
            ..DescShape::default()
        };
        assert_eq!(
            is_compatible(true, &desc, Some(&current), SameFields::all_equal()),
            validate_and_apply(true, &desc, Some(&current), SameFields::all_equal()),
        );
    }
}
