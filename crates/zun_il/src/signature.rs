//! Method signatures: the metadata-side description of a method's shape.
//!
//! Until this module a method's arity and parameter kinds were only knowable by
//! parsing its body frame (`zun_module::read_body`), so metadata was not
//! self-describing. A [`MethodSig`] is stored in the blob heap and referenced
//! from `MethodDef::signature`. The codec lives here (not in `zun_metadata`)
//! because the kind vocabulary, [`JitKind`], is a `zun_il` type and the crate
//! graph is `zun_metadata <- zun_il <- zun_module`.
//!
//! # Blob layout
//!
//! ```text
//! offset  size      field
//!   0      1        flags: bit 0 = returns a value, bit 1 = last parameter is
//!                   a rest parameter; bits 2..7 must be zero
//!   1      1        return kind (a `JitKind` byte; `Other` when void)
//!   2      1..3     parameter count, unsigned LEB128, at most 65535
//!   ..     count    one `JitKind` byte per parameter, in order
//! ```
//!
//! The blob is self-delimiting: it must end exactly after the last parameter
//! kind, so trailing bytes are an error. Every kind byte must be the canonical
//! encoding of a `JitKind` (so `decode` then `encode` reproduces the bytes
//! exactly). The flag byte makes the legacy one-byte `R` marker (0x52) that
//! older modules stored for rest-parameter methods decode as malformed, never as
//! a valid signature. The empty blob (`BlobIndex(0)`) means "no signature" and
//! is not itself decodable; callers test for it first.

use zun_metadata::{BlobHeap, BlobIndex};

use crate::JitKind;

const FLAG_RETURNS_VALUE: u8 = 0b01;
const FLAG_REST_PARAM: u8 = 0b10;
const FLAG_MASK: u8 = FLAG_RETURNS_VALUE | FLAG_REST_PARAM;

/// A decoded method signature.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MethodSig {
    /// Kind of each parameter, in order (a receiver or closure environment
    /// counts, exactly as in the body frame's leading local slots).
    pub param_kinds: Vec<JitKind>,
    /// Whether the method returns a value.
    pub returns_value: bool,
    /// Kind of the returned value (`Other` for a void method).
    pub return_kind: JitKind,
    /// Whether the last parameter collects the call's trailing arguments.
    pub rest_param: bool,
}

/// Why a signature blob could not be decoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SigError {
    /// The blob is empty (no signature recorded).
    Empty,
    /// The blob ended before a field was complete.
    Truncated,
    /// Reserved flag bits are set.
    BadFlags(u8),
    /// A kind byte is not the canonical encoding of any `JitKind`.
    BadKind(u8),
    /// The parameter count is malformed or above `u16::MAX`.
    BadParamCount,
    /// Bytes remain after the last parameter kind.
    TrailingBytes,
}

impl core::fmt::Display for SigError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            SigError::Empty => write!(f, "empty signature blob"),
            SigError::Truncated => write!(f, "truncated signature blob"),
            SigError::BadFlags(b) => write!(f, "reserved signature flag bits set ({b:#04x})"),
            SigError::BadKind(b) => write!(f, "non-canonical kind byte {b:#04x} in signature"),
            SigError::BadParamCount => write!(f, "malformed signature parameter count"),
            SigError::TrailingBytes => write!(f, "trailing bytes after signature"),
        }
    }
}

impl std::error::Error for SigError {}

fn canonical_kind(b: u8) -> Result<JitKind, SigError> {
    let kind = JitKind::from_byte(b);
    // `from_byte` is total (unknown bytes become `Other`); a signature read off
    // disk must not silently launder a garbage byte into `Other`.
    if kind.to_byte() == b {
        Ok(kind)
    } else {
        Err(SigError::BadKind(b))
    }
}

impl MethodSig {
    /// Serialize to the blob layout in the module docs.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut flags = 0;
        if self.returns_value {
            flags |= FLAG_RETURNS_VALUE;
        }
        if self.rest_param {
            flags |= FLAG_REST_PARAM;
        }
        let mut out = vec![flags, self.return_kind.to_byte()];
        let mut count = self.param_kinds.len() as u32;
        loop {
            let low = (count & 0x7F) as u8;
            count >>= 7;
            if count == 0 {
                out.push(low);
                break;
            }
            out.push(low | 0x80);
        }
        out.extend(self.param_kinds.iter().map(|k| k.to_byte()));
        out
    }

    /// Intern into `blobs`. Identical signatures share one blob (the heap
    /// dedups by content).
    pub fn encode(&self, blobs: &mut BlobHeap) -> BlobIndex {
        blobs.intern(&self.to_bytes())
    }

    /// Parse a blob. Never panics: the blob comes off disk and is untrusted.
    pub fn decode(blob: &[u8]) -> Result<MethodSig, SigError> {
        let (&flags, rest) = blob.split_first().ok_or(SigError::Empty)?;
        if flags & !FLAG_MASK != 0 {
            return Err(SigError::BadFlags(flags));
        }
        let (&ret, mut rest) = rest.split_first().ok_or(SigError::Truncated)?;
        let return_kind = canonical_kind(ret)?;

        let mut count: u32 = 0;
        let mut shift = 0;
        loop {
            let (&b, tail) = rest.split_first().ok_or(SigError::Truncated)?;
            rest = tail;
            if shift >= 21 {
                return Err(SigError::BadParamCount);
            }
            count |= u32::from(b & 0x7F) << shift;
            shift += 7;
            if b & 0x80 == 0 {
                break;
            }
        }
        if count > u32::from(u16::MAX) {
            return Err(SigError::BadParamCount);
        }
        let count = count as usize;
        if rest.len() < count {
            return Err(SigError::Truncated);
        }
        if rest.len() > count {
            return Err(SigError::TrailingBytes);
        }
        let param_kinds = rest
            .iter()
            .map(|&b| canonical_kind(b))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(MethodSig {
            param_kinds,
            returns_value: flags & FLAG_RETURNS_VALUE != 0,
            return_kind,
            rest_param: flags & FLAG_REST_PARAM != 0,
        })
    }

    /// Build from the raw values a method body frame carries: the leading
    /// `param_count` entries of `local_kinds`, plus the return shape. Emission
    /// sites pass the same values they give `write_body`, so the two cannot
    /// drift. Returns `None` if the frame is itself inconsistent
    /// (`param_count > local_kinds.len()`).
    pub fn from_frame(
        param_count: u16,
        local_kinds: &[u8],
        returns_value: bool,
        return_kind: u8,
        rest_param: bool,
    ) -> Option<MethodSig> {
        let params = local_kinds.get(..usize::from(param_count))?;
        Some(MethodSig {
            param_kinds: params.iter().map(|&b| JitKind::from_byte(b)).collect(),
            returns_value,
            return_kind: JitKind::from_byte(return_kind),
            rest_param,
        })
    }

    /// Read and decode the signature at `idx`. `Ok(None)` for the empty blob
    /// (no signature recorded); an out-of-range or malformed index is an error,
    /// not a panic.
    pub fn read(blobs: &BlobHeap, idx: BlobIndex) -> Result<Option<MethodSig>, SigError> {
        if idx.0 == 0 {
            return Ok(None);
        }
        let blob = blobs.try_get(idx).ok_or(SigError::Truncated)?;
        MethodSig::decode(blob).map(Some)
    }

    /// Whether the signature at `idx` marks a rest-parameter method. A missing
    /// or undecodable signature is "not rest".
    pub fn is_rest(blobs: &BlobHeap, idx: BlobIndex) -> bool {
        matches!(MethodSig::read(blobs, idx), Ok(Some(sig)) if sig.rest_param)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::NumKind;

    fn all_kinds() -> Vec<JitKind> {
        let mut v: Vec<JitKind> = [
            NumKind::I8,
            NumKind::I16,
            NumKind::I32,
            NumKind::I64,
            NumKind::U8,
            NumKind::U16,
            NumKind::U32,
            NumKind::U64,
            NumKind::F32,
            NumKind::F64,
        ]
        .into_iter()
        .map(JitKind::Num)
        .collect();
        v.extend([
            JitKind::Bool,
            JitKind::Object,
            JitKind::String,
            JitKind::Array,
            JitKind::Function,
            JitKind::Other,
        ]);
        v
    }

    fn roundtrip(sig: &MethodSig) {
        let mut heap = BlobHeap::new();
        let idx = sig.encode(&mut heap);
        assert_ne!(idx.0, 0);
        assert_eq!(MethodSig::read(&heap, idx), Ok(Some(sig.clone())));
        assert_eq!(MethodSig::decode(&sig.to_bytes()).as_ref(), Ok(sig));
    }

    #[test]
    fn empty_blob_is_no_signature() {
        let heap = BlobHeap::new();
        assert_eq!(MethodSig::read(&heap, BlobIndex(0)), Ok(None));
        assert_eq!(MethodSig::decode(&[]), Err(SigError::Empty));
    }

    #[test]
    fn no_params_no_return() {
        roundtrip(&MethodSig {
            param_kinds: vec![],
            returns_value: false,
            return_kind: JitKind::Other,
            rest_param: false,
        });
    }

    #[test]
    fn no_params_with_return() {
        roundtrip(&MethodSig {
            param_kinds: vec![],
            returns_value: true,
            return_kind: JitKind::Num(NumKind::F64),
            rest_param: false,
        });
    }

    #[test]
    fn mixed_params_and_rest() {
        roundtrip(&MethodSig {
            param_kinds: vec![
                JitKind::Object,
                JitKind::Num(NumKind::I32),
                JitKind::String,
                JitKind::Array,
            ],
            returns_value: true,
            return_kind: JitKind::Bool,
            rest_param: true,
        });
    }

    #[test]
    fn every_kind_roundtrips_as_param_and_return() {
        let kinds = all_kinds();
        roundtrip(&MethodSig {
            param_kinds: kinds.clone(),
            returns_value: false,
            return_kind: JitKind::Other,
            rest_param: false,
        });
        for k in kinds {
            roundtrip(&MethodSig {
                param_kinds: vec![k],
                returns_value: true,
                return_kind: k,
                rest_param: false,
            });
        }
    }

    #[test]
    fn large_param_count_uses_multibyte_count() {
        let sig = MethodSig {
            param_kinds: vec![JitKind::Bool; 300],
            returns_value: false,
            return_kind: JitKind::Other,
            rest_param: false,
        };
        assert_eq!(sig.to_bytes().len(), 2 + 2 + 300);
        roundtrip(&sig);
    }

    #[test]
    fn identical_signatures_share_one_blob() {
        let a = MethodSig {
            param_kinds: vec![JitKind::Object, JitKind::Num(NumKind::I32)],
            returns_value: true,
            return_kind: JitKind::Num(NumKind::I32),
            rest_param: false,
        };
        let mut b = a.clone();
        let mut heap = BlobHeap::new();
        let first = a.encode(&mut heap);
        let len_after_first = heap.as_bytes().len();
        assert_eq!(b.encode(&mut heap), first);
        assert_eq!(heap.as_bytes().len(), len_after_first);
        b.rest_param = true;
        assert_ne!(b.encode(&mut heap), first);
    }

    #[test]
    fn from_frame_takes_leading_slots_as_params() {
        let kinds = [
            JitKind::Object.to_byte(),
            JitKind::Bool.to_byte(),
            JitKind::String.to_byte(),
        ];
        let sig = MethodSig::from_frame(2, &kinds, true, JitKind::String.to_byte(), false).unwrap();
        assert_eq!(sig.param_kinds, vec![JitKind::Object, JitKind::Bool]);
        assert!(MethodSig::from_frame(4, &kinds, false, 255, false).is_none());
    }

    #[test]
    fn malformed_blobs_are_rejected() {
        // Legacy rest marker.
        assert_eq!(MethodSig::decode(b"R"), Err(SigError::BadFlags(b'R')));
        // Truncated at each field boundary.
        assert_eq!(MethodSig::decode(&[0]), Err(SigError::Truncated));
        assert_eq!(MethodSig::decode(&[0, 255]), Err(SigError::Truncated));
        assert_eq!(MethodSig::decode(&[0, 255, 0x80]), Err(SigError::Truncated));
        assert_eq!(MethodSig::decode(&[0, 255, 2, 10]), Err(SigError::Truncated));
        // Trailing bytes.
        assert_eq!(MethodSig::decode(&[0, 255, 0, 10]), Err(SigError::TrailingBytes));
        // Non-canonical kinds (14 is reserved, 99 is nothing).
        assert_eq!(MethodSig::decode(&[0, 14, 0]), Err(SigError::BadKind(14)));
        assert_eq!(MethodSig::decode(&[0, 255, 1, 99]), Err(SigError::BadKind(99)));
        // Count above u16::MAX, and an over-long varint.
        assert_eq!(
            MethodSig::decode(&[0, 255, 0x80, 0x80, 0x04]),
            Err(SigError::BadParamCount)
        );
        assert_eq!(
            MethodSig::decode(&[0, 255, 0x80, 0x80, 0x80, 0x01]),
            Err(SigError::BadParamCount)
        );
    }

    #[test]
    fn out_of_range_index_is_an_error_not_a_panic() {
        let heap = BlobHeap::new();
        assert!(MethodSig::read(&heap, BlobIndex(9999)).is_err());
    }

    #[test]
    fn arbitrary_bytes_never_panic() {
        // A cheap deterministic sweep: every 1..=3 byte prefix pattern plus a
        // pseudo-random set of longer blobs.
        let mut seed = 0x2545_F491_4F6C_DD1Du64;
        for len in 0..40usize {
            for _ in 0..200 {
                let blob: Vec<u8> = (0..len)
                    .map(|_| {
                        seed ^= seed << 13;
                        seed ^= seed >> 7;
                        seed ^= seed << 17;
                        (seed >> 24) as u8
                    })
                    .collect();
                if let Ok(sig) = MethodSig::decode(&blob) {
                    assert_eq!(sig.to_bytes(), blob);
                }
            }
        }
        for a in 0..=255u8 {
            for b in 0..=255u8 {
                let _ = MethodSig::decode(&[a, b]);
                let _ = MethodSig::decode(&[0, a, b]);
            }
        }
    }
}
