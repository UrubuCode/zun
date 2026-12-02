//! The kind operand of `const.null`.
//!
//! `null` has two machine representations in Zun, and which one a given `null`
//! stands for is a *front-end* fact: the compiler knows whether the `null` it is
//! emitting is the zero handle of a nullable class reference or the `null` value
//! of an `any`. The IL therefore carries it, exactly as `conv` carries a
//! [`NumKind`](crate::NumKind): a small integer immediate, written once by
//! `zun_ilgen` and read by both tiers instead of being re-derived from the
//! surrounding code.
//!
//! Tier 0 represents both as `Value::Null`, so the kind does not change what the
//! interpreter does; Tier 1 needs it to pick between an `Object`-kind zero handle
//! and an `Any` with the `Null` tag. `undefined` is a separate opcode
//! (`const.undef`) because it is a distinct JS value, observably different from
//! `null`; it is only ever an `any`, so it needs no kind.

/// What a `const.null` stands for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NullKind {
    /// The zero handle of a nullable class reference.
    Reference,
    /// The `null` value of an `any`.
    Any,
}

impl NullKind {
    /// Encode as an `i32` for a ZIL immediate.
    pub fn to_imm(self) -> i32 {
        match self {
            NullKind::Reference => 0,
            NullKind::Any => 1,
        }
    }

    /// Decode from a ZIL immediate; `None` when the value is not a kind.
    pub fn from_imm(v: i32) -> Option<NullKind> {
        match v {
            0 => Some(NullKind::Reference),
            1 => Some(NullKind::Any),
            _ => None,
        }
    }

    /// The mnemonic suffix the disassembler prints.
    pub fn as_str(self) -> &'static str {
        match self {
            NullKind::Reference => "ref",
            NullKind::Any => "any",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::NullKind;

    #[test]
    fn imm_roundtrip() {
        for k in [NullKind::Reference, NullKind::Any] {
            assert_eq!(NullKind::from_imm(k.to_imm()), Some(k));
        }
        assert_eq!(NullKind::from_imm(2), None);
        assert_eq!(NullKind::from_imm(-1), None);
    }
}
