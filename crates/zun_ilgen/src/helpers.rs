//! Small instruction-selection helpers extracted from IL generation.

use zun_il::Opcode;
use zun_sema::hir::{self, Ty};

use super::numkind_of;

/// Whether `ty` is a *concrete* function type — a specific top-level function,
/// not one of the erased dynamic sentinels (`DYNAMIC_FUNCTION`/`_PREDICATE`/
/// `_REDUCER`, which also cover bound functions and closures). Only a concrete
/// function value is representable in the JIT as a bare one-word method rid; the
/// dynamic ones may carry a closure environment or bound arguments and stay on
/// Tier 0.
///
/// This asks `hir::as_plain_function`, a **positive** test for "an index into
/// `Program::functions`". It used to be `index < hir::DYNAMIC_REDUCER`, which is
/// the same answer only while closures are untyped: a
/// `hir::CLOSURE_FUNC_BASE`-tagged index is numerically below the sentinels, so
/// that comparison would have stamped a closure local as `JitKind::Function` —
/// a bare one-word method rid with nowhere to put the captured environment.
///
/// A closure-tagged index (`hir::as_closure_function`) is concrete too, but only
/// `zun_sema::concrete_closure` produces one, and only for a *local* whose every
/// mention is the binding and its calls: the local then has a single callee and
/// no other reader. That is what makes it sound to stamp such a local
/// `Function`:
///
/// * *Within* one JIT frame a `Function` local **can** carry a closure: the
///   environment rides beside the rid in `Translator::fn_env_vars`, and that is
///   the sink `translate/closures.rs` means by "the one sink that was made to
///   carry it".
/// * Across a **method boundary** (a parameter, a return, a field or static
///   slot) and at an **OSR entry** it cannot: each of those is one word, and the
///   environment is dropped. `eligible.rs` refuses every one of them --
///   including a loop region in a method that makes a closure
///   (`osr_closure_environment_rejection`). A closure-typed local never crosses
///   one, because the pass retypes it only when nothing else mentions it.
///
/// Without this stamp the retyped local would be `JitKind::Other` and `StoreLocal`
/// would try to box a function value into an `any`, which is refused.
fn is_concrete_function(ty: Ty) -> bool {
    matches!(ty, Ty::Function(index) if !hir::is_dynamic_sentinel(index))
}

/// Choose between the integer and float opcode for a numeric operation.
pub(crate) fn int_or_float(is_int: bool, int_op: Opcode, float_op: Opcode) -> Opcode {
    if is_int {
        int_op
    } else {
        float_op
    }
}

pub(crate) fn jitkind_byte(ty: Ty) -> u8 {
    use zun_il::JitKind;
    let kind = match numkind_of(ty) {
        Some(n) => JitKind::Num(n),
        None if ty == Ty::Boolean => JitKind::Bool,
        None if ty == Ty::String => JitKind::String,
        None if matches!(
            ty,
            Ty::Instance(_)
                | Ty::Buffer
                | Ty::BufferView(_)
                | Ty::Map
                | Ty::Set
                | Ty::WeakMap
                | Ty::WeakSet
                | Ty::WeakRef
        ) =>
        {
            JitKind::Object
        }
        None if ty == Ty::Array => JitKind::Array,
        // A concrete (non-dynamic) function value: a stored/typed function local
        // or return. Carried as a one-word method rid (`LoadFunction` → rid,
        // `CallIndirect` dispatches it through the bridge). The eligibility gate
        // keeps this sound by refusing a method that could put a *closure* or
        // bound function into such a slot (function-typed param, or a call that
        // returns a function). Dynamic function types stay `Other` (Tier 0).
        None if is_concrete_function(ty) => JitKind::Function,
        None => JitKind::Other,
    };
    kind.to_byte()
}

/// The field value-type code uses distinct codes for slot decoding: strings
/// carry a handle (12) and `any` fields are carried out-of-line in the heap's
/// `any_fields` side table (14), since an `Any` does not fit the 8-byte slot.
pub(crate) fn field_kind_byte(ty: Ty) -> u8 {
    use zun_il::JitKind;
    match ty {
        Ty::String => 12,
        Ty::Any => 14,
        // A function-typed field keeps the opaque `Other` slot code. The typed
        // JIT carries a function value only as a transient operand or a local
        // rid, never in a heap field slot, so field decoding is unchanged by the
        // concrete-function local representation above.
        Ty::Function(_) => JitKind::Other.to_byte(),
        // A kind with no slot encoding of its own (`Promise`, `RegExp`,
        // `symbol`, `bigint`, ...) is carried like an `any` field, which gives
        // back the value that was stored. `Other` slots read `undefined`.
        _ => match jitkind_byte(ty) {
            byte if byte == JitKind::Other.to_byte() => 14,
            byte => byte,
        },
    }
}

/// The `JitKind` byte an `unbox.any` carries for a result of static type `ty`.
///
/// The byte records the static type whether or not Tier 1 can lower that kind today
/// (it lowers only numbers; see `op_unbox_any`), because the point is that the IL says
/// what sema proved. Only kinds whose carrier tag is unambiguous are named: a number
/// (`Int`/`Float`), a boolean (`Bool`), a string (`String`), a class instance or an
/// array (`Object`, or `Null` for a null reference). Everything else stays `Other`,
/// which means "the producer does not know": a function value (it never boxes to an
/// `Any`, and an `Object` tag may be its cell), the other collection types, `any`,
/// unions and the rest.
pub(crate) fn unbox_kind_byte(ty: Ty) -> u8 {
    use zun_il::JitKind;
    let kind = match numkind_of(ty) {
        Some(n) => JitKind::Num(n),
        None if ty == Ty::Boolean => JitKind::Bool,
        None if ty == Ty::String => JitKind::String,
        None if matches!(ty, Ty::Instance(_)) => JitKind::Object,
        None if ty == Ty::Array => JitKind::Array,
        None => JitKind::Other,
    };
    kind.to_byte()
}
