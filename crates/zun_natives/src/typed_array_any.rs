//! `zun:core` typed-array element reads that keep `undefined`.
//!
//! `<kind>ArrayGet` yields the element type, so an out-of-range read has no
//! value to report and the typed result is a placeholder (`NaN`, `255`).
//! `<kind>ArrayGetAny` yields an `any`: the element as a JS `number`, or
//! `undefined` when the index is outside the view. The checker lowers an
//! element read to this form and narrows it back to `<kind>ArrayGet` at every
//! consumer that converts it to a number anyway (arithmetic, comparisons,
//! stores, `Math.*`), so only a read that is *observed* pays for the `any`.
//!
//! One row per element kind, generated from the master table in `zun_core`, plus
//! `numberToIndex`, the index coercion that keeps a narrowed read's `NaN` out of range.
//! Serviced on the interpreter floor like the rest of `zun:buffer`, and
//! appended last in [`crate::MODULES`] so every existing dispatch id stays
//! stable.

use crate::{Effects, NativeFn, NativeTy::*};

unavailable_stub!(unavailable, "typed-array intrinsic requires an interpreter heap");

macro_rules! typed_array_any_module {
    ($({
        variant: $variant:ident, repr: $repr:ty, arg: $arg:ty, width: $width:expr,
        js: $js:literal, native: $native:literal,
        elem_ty: $elem_ty:literal, arg_ty: $arg_ty:literal,
        view_ty: $view_ty:ident, elem_native: $elem_native:ident,
        arg_native: $arg_native:ident,
        encode: $encode:path,
        read: $read:ident, write: $write:ident,
        get: $get:ident, set: $set:ident
    }),+ $(,)?) => {
        pub const MODULE: crate::Module = crate::Module {
            name: "typedArrayAny",
            functions: &[
                $(
                    NativeFn {
                        name: concat!($native, "GetAny"),
                        params: &[$view_ty, U64],
                        ret: Opaque,
                        effects: Effects::DEFAULT,
                        imp: unavailable,
                    },
                )+
                // `number` -> element index: the ordinary conversion, except that `NaN`
                // (a read outside the view, narrowed) is out of range rather than 0.
                NativeFn {
                    name: "numberToIndex",
                    params: &[F64],
                    ret: U64,
                    effects: Effects::DEFAULT,
                    imp: unavailable,
                },
            ],
        };
    };
}

zun_core::typed_element_table!(typed_array_any_module);
