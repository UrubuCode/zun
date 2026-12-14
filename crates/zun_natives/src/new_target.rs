//! `zun:core` `newTarget` namespace: the class a constructor was invoked for.
//!
//! Serviced on the interpreter floor: the answer is the receiver's own header
//! rid, which only the heap can read.

use crate::{Effects, NativeFn, NativeTy::*};

unavailable_stub!(unavailable, "newTarget intrinsic requires an interpreter heap");

/// Appended last in [`crate::MODULES`] so every existing dispatch id stays
/// stable.
pub const MODULE: crate::Module = crate::Module {
    name: "newTarget",
    functions: &[
        // `newTargetClass(receiver)`: the canonical class descriptor of the object
        // `receiver` *is*, for `new.target` inside a class constructor, or
        // `undefined` when it is not a typed class instance.
        //
        // Why an intrinsic at all: `new.target` used to be lowered to
        // `box(this).constructor.__classDesc`, two dynamic reads through the
        // prototype chain, so a script that reassigned `C.prototype.constructor`
        // changed it. Measured against node v25.9.0:
        // `(A.prototype as any).constructor = B` made `new A().seen === A`
        // answer `false` (node: `true`), and
        // `(C.prototype as any).constructor = { __classDesc: 5 }` made
        // `typeof new C().t` answer `"number"` (node: `"function"`) -- a value
        // `new.target` cannot have in JavaScript. The object's header rid is
        // the fact the engine already stores and no script can write.
        NativeFn {
            name: "newTargetClass",
            params: &[Opaque],
            ret: Opaque,
            effects: Effects::DEFAULT,
            imp: unavailable,
        },
    ],
};
