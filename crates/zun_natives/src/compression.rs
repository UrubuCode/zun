//! `zun:core` `compression` namespace: the codecs behind `CompressionStream`
//! and `DecompressionStream`.
//!
//! Serviced on the interpreter floor: the bytes live on the managed heap.

use crate::{Effects, NativeFn, NativeTy::*};

unavailable_stub!(unavailable, "compression intrinsic requires an interpreter heap");

/// Appended last in [`crate::MODULES`]: dispatch ids are positions, so placing
/// this group anywhere else would silently renumber every later native.
pub const MODULE: crate::Module = crate::Module {
    name: "compression",
    functions: &[
        // `compressionChunk(chunk)`: a private copy of a BufferSource's bytes,
        // or a TypeError for any other value.
        NativeFn {
            name: "compressionChunk",
            params: &[Opaque],
            ret: U8Array,
            effects: Effects::DEFAULT,
            imp: unavailable,
        },
        // `compressionCompress(format, chunks)` over an Array of byte copies.
        NativeFn {
            name: "compressionCompress",
            params: &[Str, Opaque],
            ret: U8Array,
            effects: Effects::DEFAULT,
            imp: unavailable,
        },
        // `compressionDecompress(format, chunks)`.
        NativeFn {
            name: "compressionDecompress",
            params: &[Str, Opaque],
            ret: U8Array,
            effects: Effects::DEFAULT,
            imp: unavailable,
        },
    ],
};
