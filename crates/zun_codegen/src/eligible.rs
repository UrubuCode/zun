//! JIT eligibility.
//!
//! The typed backend compiles numeric and boolean method bodies: every local,
//! parameter, and the return must be a JIT value type (any `int` width, `f32`,
//! `f64`, or `bool`), and the body may use only opcodes the translator handles.
//! Heap operations (strings, objects, fields, `callvirt`, and unsupported
//! builtins) stay on the interpreter; float remainder is compiled through the
//! `zun_jit_math_fmod` libcall. Numeric array loads are a
//! narrow read-only exception.
//!
//! Corrected 2026-12-10, because the two sentences this paragraph used to end
//! with were both stale:
//!
//! - **"a dynamic op taints the method" is no longer true.** `LoadDynamic` and
//!   `StoreDynamic` are admitted (they lower to one call into the interpreter's
//!   own arms, `translate/dynamic.rs`), as are `LoadFunction`, `CallIndirect`
//!   and any `CallBuiltin` the generic builtin bridge can carry. What a dynamic
//!   op does require is the JIT-to-interp bridge, checked in `method_candidate`
//!   / `eligible_impl`.
//! - **"a JIT frame never calls back into the interpreter" is no longer true**,
//!   and stopped being the design: eligibility is a whole-call-graph fixpoint
//!   *over the unbridged part*, and with a bridge configured a compiled method
//!   may call an ineligible, non-throwing callee through it
//!   (`Jit::new_bridged`, `docs/design/jit-interp-bridge.md`).
//!
//! Eligibility is still all-or-nothing per method; a loop inside an ineligible
//! method reaches Tier 1 only through OSR (`JitHook::try_loop_osr`).

use crate::translate::builtins_table::{hand_lowering_of, HandLowering};
use std::collections::{HashMap, HashSet};
use zun_il::{decode_all, JitKind, NumKind, Opcode, Operand};
use zun_module::{read_body, Module};

/// Whether an opcode is handled by the typed translator.
fn opcode_supported(op: Opcode, instr: &zun_il::Instruction) -> bool {
    let supported = matches!(
        op,
        Opcode::Nop
            | Opcode::ConstI32
            | Opcode::ConstI64
            | Opcode::ConstF64
            | Opcode::ConstTrue
            | Opcode::ConstFalse
            | Opcode::ConstStr
            // `null`, in whichever of its two representations the instruction's
            // kind operand names.
            | Opcode::ConstNull
            // `undefined`: only ever an `any` (the `Void` tag).
            | Opcode::ConstUndef
            | Opcode::Conv
            | Opcode::UnboxAny
            | Opcode::BoxAny
            | Opcode::LoadLocal
            | Opcode::StoreLocal
            | Opcode::Pop
            | Opcode::Dup
            | Opcode::AddI32
            | Opcode::SubI32
            | Opcode::MulI32
            | Opcode::DivI32
            | Opcode::RemI32
            | Opcode::NegI32
            | Opcode::AndI32
            | Opcode::OrI32
            | Opcode::XorI32
            | Opcode::NotI32
            | Opcode::ShlI32
            | Opcode::ShrI32
            | Opcode::UShrI32
            | Opcode::PowI32
            | Opcode::AddF64
            | Opcode::SubF64
            | Opcode::MulF64
            | Opcode::DivF64
            // Float remainder lowers to the `zun_jit_math_fmod` libcall (no
            // Cranelift frem); it cannot throw, so no exception bridge is needed.
            | Opcode::RemF64
            // Float math machine ops: each lowers to a single Cranelift
            // instruction, none can throw, so none needs the exception bridge.
            | Opcode::SqrtF64
            | Opcode::AbsF64
            | Opcode::NegF64
            | Opcode::FloorF64
            | Opcode::CeilF64
            | Opcode::TruncF64
            | Opcode::MinF64
            | Opcode::MaxF64
            | Opcode::RoundF64
            | Opcode::SignF64
            | Opcode::MinI32
            | Opcode::MaxI32
            | Opcode::ClzI32
            | Opcode::CtzI32
            | Opcode::PopcntI32
            | Opcode::CmpEq
            | Opcode::CmpNe
            | Opcode::CmpLt
            | Opcode::CmpLe
            | Opcode::CmpGt
            | Opcode::CmpGe
            | Opcode::Branch
            | Opcode::BranchTrue
            | Opcode::BranchFalse
            | Opcode::Ret
            | Opcode::Call
            | Opcode::CallVirt
            | Opcode::NewObj
            | Opcode::LoadField
            | Opcode::StoreField
            | Opcode::ArrayLength
            | Opcode::NewArray
            | Opcode::LoadArray
            | Opcode::StoreArray
            | Opcode::ArrayPop
            | Opcode::ArrayPush
            // String `+`: lowers to the `zun_jit_string_concat` libcall, the
            // same managed-string helper the `.concat` method uses. Both
            // operands must be JIT string handles.
            | Opcode::Concat
            // Class-static field access: lowers to the `zun_jit_static_get`/`set`
            // helpers over the shared heap statics store. The field's declared
            // kind must be JIT-representable (checked in `instr_fields_ok`).
            | Opcode::LoadStatic
            | Opcode::StoreStatic
            // `throw` / `rethrow`: park the object in the pending slot and branch to the
            // dispatch of the enclosing handlers. `exception_regions_jit_safe` gates the
            // surrounding method.
            | Opcode::Throw
            | Opcode::Rethrow
            // First-class function reference + indirect call. Only reachable
            // transiently (a no-closure `LoadFunction` immediately invoked); both
            // require a bridge (checked in `eligible_impl`), and `CallIndirect`
            // dispatches through it to the target method.
            | Opcode::LoadFunction
            | Opcode::CallIndirect
            // A closure value: the method rid, with its environment carried
            // beside the stack entry (`translate/closures.rs`). Like
            // `LoadFunction` it needs the bridge, which dispatches the
            // reconstructed handle.
            | Opcode::MakeClosure
            // A named dynamic member access: one call into the interpreter's own arms
            // (`translate/dynamic.rs`). Needs the bridge (checked in `method_candidate`).
            | Opcode::LoadDynamic
            | Opcode::StoreDynamic
            // `castclass`: an inline header test, with one cold call into the host that
            // runs Tier 0's own check and raises Tier 0's own `TypeError`
            // (`translate/objects.rs`). It can throw, so it needs the bridge
            // (`requires_exception_bridge`).
            | Opcode::CastClass
    );
    // A builtin is lowerable when it has a specialised helper, or when the generic
    // bridge can carry it (see `translate::builtin_bridge`). There is no name list
    // here: the one definition is `builtins_table::has_specialised_lowering`.
    //
    // An opcode the master table names a host helper for is lowered by the
    // importer's generic default arm (`translate::host_helper`), so it is not
    // listed above: the table row *is* the entry. This is where the `matches!`
    // shrinks as more opcodes get a helper row instead of a hand lowering.
    supported
        || op.host_helper().is_some()
        || (op == Opcode::CallBuiltin && builtin_lowering(instr).is_some())
}

/// How the translator lowers a `CallBuiltin`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum BuiltinLowering {
    /// A typed helper call with a typed result.
    Specialised,
    /// The generic bridge: operands boxed by the call site, an `any` result.
    Bridged,
}

/// The lowering of a `CallBuiltin`, or `None` when it has none (an unknown id, or
/// a native that takes a callback).
fn builtin_lowering(instr: &zun_il::Instruction) -> Option<BuiltinLowering> {
    use crate::translate::builtins_table::{has_specialised_lowering, is_bridgeable_builtin};
    let (Opcode::CallBuiltin, Operand::Imm32(id)) = (instr.opcode, instr.operand) else {
        return None;
    };
    let native = zun_natives::by_id(id as u32)?;
    if has_specialised_lowering(native.name) {
        Some(BuiltinLowering::Specialised)
    } else if is_bridgeable_builtin(id as u32) {
        Some(BuiltinLowering::Bridged)
    } else {
        None
    }
}

/// Whether the `CallBuiltin` is lowered through the generic bridge, which yields an `any`.
fn is_bridged_builtin(instr: &zun_il::Instruction) -> bool {
    builtin_lowering(instr) == Some(BuiltinLowering::Bridged)
}

/// Whether `op` is refused for want of the JIT-to-interpreter bridge. A checked
/// operation can throw, and the throw is raised and routed through the bridge's
/// pending-exception channel (the same handler model as a bridged callee's), so
/// without a bridge (AOT, the codegen-only tests) it has no way to fail the way
/// Tier 0 does. Keep this rule centralized instead of growing type- or
/// container-specific allowlists.
fn requires_exception_bridge(op: Opcode, bridge_available: bool) -> bool {
    matches!(op, Opcode::CastClass) && (!bridge_available || !cast_class_lowering_enabled())
}

/// Kill switch for the `any`-field read and the `unbox.any` receiver of a named access:
/// `ZUN_NO_DYN_FASTPATH` set to any value puts every loop that needed either back on
/// Tier 0, as it was before. (`zun_interp` reads the same variable for the host-side
/// lean path.) Read once per process, so an A/B run inside one binary is two runs of
/// the same build with and without the variable.
pub(crate) fn dyn_receiver_lowering_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("ZUN_NO_DYN_FASTPATH").is_none())
}

/// Kill switch for the `castclass` lowering: `ZUN_JIT_NO_CASTCLASS` set to any value
/// puts a method containing one back on Tier 0, as it was before the lowering. Read
/// once per process, so an A/B run inside one binary is two runs of the same build
/// with and without the variable.
fn cast_class_lowering_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("ZUN_JIT_NO_CASTCLASS").is_none())
}

/// Opcodes allowed inside a protected (`try`) region for the same-frame
/// exception slice. The whitelist admits only operations that cannot raise a
/// *catchable* exception that would need cross-frame unwinding: integer
/// division by zero faults the VM (it is not a catchable throw), so arithmetic
/// is fine, but any call-type op or `CastClass` could surface a thrown value
/// from elsewhere. `BoxAny`/dynamic ops are excluded so the thrown value can
/// never be an `Any` carrier the typed catch edge cannot thread.
fn try_region_op_allowed(op: Opcode) -> bool {
    matches!(
        op,
        Opcode::Nop
            | Opcode::ConstI32
            | Opcode::ConstI64
            | Opcode::ConstF64
            | Opcode::ConstTrue
            | Opcode::ConstFalse
            | Opcode::ConstStr
            | Opcode::ConstNull
            | Opcode::Conv
            | Opcode::LoadLocal
            | Opcode::StoreLocal
            | Opcode::LoadField
            | Opcode::StoreField
            | Opcode::LoadStatic
            | Opcode::StoreStatic
            | Opcode::Pop
            | Opcode::Dup
            | Opcode::AddI32
            | Opcode::SubI32
            | Opcode::MulI32
            | Opcode::DivI32
            | Opcode::RemI32
            | Opcode::NegI32
            | Opcode::AndI32
            | Opcode::OrI32
            | Opcode::XorI32
            | Opcode::NotI32
            | Opcode::ShlI32
            | Opcode::ShrI32
            | Opcode::UShrI32
            | Opcode::PowI32
            | Opcode::AddF64
            | Opcode::SubF64
            | Opcode::MulF64
            | Opcode::DivF64
            | Opcode::RemF64
            | Opcode::MinI32
            | Opcode::MaxI32
            | Opcode::CmpEq
            | Opcode::CmpNe
            | Opcode::CmpLt
            | Opcode::CmpLe
            | Opcode::CmpGt
            | Opcode::CmpGe
            | Opcode::Branch
            | Opcode::BranchTrue
            | Opcode::BranchFalse
            | Opcode::NewObj
            | Opcode::Concat
            | Opcode::Throw
    )
}

/// Upper bounds on the exception structure a method may have and still compile. The
/// corpus tops out at 61 handler records and nesting depth 3; these sit well above that,
/// and a method past them stays on Tier 0 rather than growing the dispatch code.
const MAX_HANDLER_RECORDS: usize = 128;
const MAX_TRY_NESTING: usize = 8;

/// Whether a method's exception regions can run in compiled code through the
/// pending-exception channel (the bridge is available).
///
/// A throw becomes "park the object in the pending slot, branch to the dispatch of the
/// enclosing handlers", and a call or a null dereference already leaves its exception
/// there, so any number of `catch`/`finally` handlers, nested, typed or catch-all, are
/// plain control flow. The channel carries objects only, so a `throw` must follow a
/// `new` (a thrown value that is not provably an object keeps the method on Tier 0). Inside a
/// protected interval an operation must also be one whose failures reach the handler: a
/// call or a null dereference raises through the channel, but the operations in
/// `may_raise_unsignalled` raise a catchable error in Tier 0 that compiled code cannot
/// signal, so a handler around one would stop catching it.
fn pending_channel_rejection(
    body: &zun_module::MethodBody<'_>,
    instrs: &[zun_il::Instruction],
) -> Option<String> {
    if body.handlers.len() > MAX_HANDLER_RECORDS {
        return Some(format!("{} handler records", body.handlers.len()));
    }
    let mut intervals: Vec<(u32, u32)> =
        body.handlers.iter().map(|h| (h.try_start, h.try_end)).collect();
    intervals.sort_unstable();
    intervals.dedup();
    let depth = intervals
        .iter()
        .map(|a| intervals.iter().filter(|b| b.0 <= a.0 && a.1 <= b.1).count())
        .max()
        .unwrap_or(0);
    if depth > MAX_TRY_NESTING {
        return Some(format!("try nesting {depth}"));
    }
    let mut offset = 0usize;
    let mut prev_new = false;
    for instr in instrs {
        let in_try = body
            .handlers
            .iter()
            .any(|h| (h.try_start as usize) <= offset && offset < h.try_end as usize);
        if instr.opcode == Opcode::Throw && !prev_new {
            return Some("throw of a value that is not a fresh object".into());
        }
        if in_try && may_raise_unsignalled(instr) {
            return Some(format!("{:?} in a protected region", instr.opcode));
        }
        prev_new = instr.opcode == Opcode::NewObj;
        offset += instr.encoded_len();
    }
    None
}

/// Whether a method's exception regions are limited to the same-frame slice the
/// typed JIT can lower. The conditions guarantee a `throw` always lands in this
/// frame's catch, so it compiles to a plain branch with no cross-frame unwinding:
///
/// - exactly one handler, a typed `catch` (no `finally`, no catch-all);
/// - exactly one `throw`, inside the protected region, whose value is a freshly
///   constructed object of *exactly* the catch's declared type (`new T` then
///   `throw`), so it is unconditionally caught here (no type-mismatch escape);
/// - every instruction in the protected region is on the `try_region_op_allowed`
///   whitelist (no call-type op whose callee could surface a thrown value).
///
/// A typed catch binds the exception to a concrete object local the typed JIT
/// represents; a catch-all binds it to `any`, which the `local_kinds` gate
/// already rejects.
fn exception_regions_jit_safe(
    module: &Module,
    body: &zun_module::MethodBody<'_>,
    instrs: &[zun_il::Instruction],
    bridge_available: bool,
) -> bool {
    if bridge_available {
        return pending_channel_rejection(body, instrs).is_none();
    }
    // Without the pending-exception channel only the single same-frame typed catch
    // below is lowerable (a `rethrow` always needs the channel).
    if instrs.iter().any(|i| i.opcode == Opcode::Rethrow) {
        return false;
    }
    if body.handlers.len() != 1 {
        return false;
    }
    let handler = &body.handlers[0];
    if handler.kind != zun_module::HandlerKind::Catch {
        return false;
    }
    let Some(catch_type) = handler.catch_type else {
        return false;
    };
    let mut throw_count = 0usize;
    let mut call_in_try = false;
    let mut offset = 0usize;
    let mut prev_newobj_type: Option<u32> = None;
    for instr in instrs {
        let in_try = (handler.try_start as usize) <= offset && offset < handler.try_end as usize;
        if instr.opcode == Opcode::Throw {
            throw_count += 1;
            // An explicit throw must be inside the region and throw a freshly
            // constructed object caught by this frame's handler (so it never
            // escapes to an outer/cross-frame handler).
            match prev_newobj_type {
                Some(throw_rid)
                    if in_try && zun_module::type_is_caught(module, throw_rid, catch_type.rid()) => {}
                _ => return false,
            }
        }
        if in_try {
            // With a bridge, a call inside the region is allowed: a throw from it
            // is routed at run time to this catch (or propagated). `CallBuiltin`
            // stays out — a JIT builtin can't signal a throw through the slot.
            let call_in_region =
                bridge_available && matches!(instr.opcode, Opcode::Call | Opcode::CallVirt);
            if call_in_region {
                call_in_try = true;
            } else if !try_region_op_allowed(instr.opcode) {
                return false;
            }
            // A field access on a null reference raises a TypeError through the same
            // pending-exception slot, so the catch can be reached without a `throw`.
            if bridge_available && matches!(instr.opcode, Opcode::LoadField | Opcode::StoreField) {
                call_in_try = true;
            }
        }
        prev_newobj_type = match (instr.opcode, instr.operand) {
            (Opcode::NewObj, Operand::Token(token)) => Some(token.rid()),
            _ => None,
        };
        offset += instr.encoded_len();
    }
    // The handler must be able to receive a throw: an explicit one, or (with a
    // bridge) a call in the region whose throw is routed at run time. Otherwise
    // the catch block is an unreachable, parameterless stub.
    throw_count >= 1 || call_in_try
}

/// Whether the instruction is a `CallBuiltin` of a native declared to allocate
/// its result ([`zun_natives::Effects::allocates`]).
fn allocation_builtin(instr: &zun_il::Instruction) -> bool {
    if instr.opcode != Opcode::CallBuiltin {
        return false;
    }
    let Operand::Imm32(id) = instr.operand else {
        return false;
    };
    zun_natives::by_id(id as u32).is_some_and(|f| f.effects.allocates)
}

/// Whether the `CallBuiltin`'s native is declared unable to raise
/// ([`zun_natives::Effects::can_raise`]).
fn builtin_cannot_raise(instr: &zun_il::Instruction) -> bool {
    let Operand::Imm32(id) = instr.operand else {
        return false;
    };
    zun_natives::by_id(id as u32).is_some_and(|f| !f.effects.can_raise)
}

/// Whether a field (by FieldDef token RID) is of the dynamically typed `FIELD_ANY` kind.
fn field_is_any(module: &Module, field_rid: u32) -> bool {
    module
        .tables
        .field_defs
        .get((field_rid as usize).wrapping_sub(1))
        .is_some_and(|f| f.kind == zun_il::FIELD_ANY)
}

/// Whether a field (by FieldDef token RID) has a JIT-representable type, i.e.
/// numeric, bool, object, or an interned string handle — not anything else.
fn field_jit_ok(module: &Module, field_rid: u32) -> bool {
    module
        .tables
        .field_defs
        .get(field_rid as usize - 1)
        .map(|f| {
            matches!(
                JitKind::from_byte(f.kind),
                JitKind::Num(_) | JitKind::Bool | JitKind::Object | JitKind::String
            )
        })
        .unwrap_or(false)
}

/// Whether an instruction's field/type operand references only JIT types.
/// `in_loop_region` admits the `any`-field forms. They are lowered, but a method
/// that reaches them can still meet a *different* unlowered shape further on
/// (a numeric array store of an `any`, for one), and in a whole-method
/// translation that is a hard compile failure where eligibility already said
/// yes. In a loop region the same failure only keeps the loop interpreted, so
/// the relaxation is safe there and the gain is there too: an allocating loop
/// over a class with an `any` field is what `bench/gcchurn` is.
fn instr_fields_ok(
    module: &Module,
    instr: &zun_il::Instruction,
    bridge_available: bool,
    in_loop_region: bool,
) -> bool {
    match (instr.opcode, instr.operand) {
        // A read of an `any` field is lowered as a side-table lookup through a host thunk
        // (`zun_jit_load_any_field`); the write has no lowering.
        // The read's relaxation predates this and is not gated on the region:
        // it has shipped for whole methods.
        (Opcode::LoadField, Operand::Token(t)) => {
            field_jit_ok(module, t.rid())
                || (bridge_available
                    && dyn_receiver_lowering_enabled()
                    && field_is_any(module, t.rid()))
        }
        // The write is now lowered too, through `zun_jit_store_any_field`, the
        // counterpart of the read's thunk: both call the `Heap` function Tier 0
        // calls. The translator still declines a receiver whose layout is not
        // statically the field's owner, because the foreign path carries one
        // word per operand and an `any` is two.
        (Opcode::StoreField, Operand::Token(t)) => {
            field_jit_ok(module, t.rid())
                || (bridge_available
                    && in_loop_region
                    && dyn_receiver_lowering_enabled()
                    && field_is_any(module, t.rid()))
        }
        // A static field's declared type must be JIT-representable; the helpers
        // store it in the shared `Any` statics slot by that kind.
        (Opcode::LoadStatic | Opcode::StoreStatic, Operand::Token(t)) => {
            field_jit_ok(module, t.rid())
        }
        // A class holding an `any` field is constructible now: its initializer
        // goes to the side table through the same store thunk, after the
        // allocation. Before this, one `any` field kept every allocating loop
        // of that class on Tier 0 -- which is what `bench/gcchurn` is.
        (Opcode::NewObj, Operand::Token(t)) => {
            match module.tables.type_defs.get(t.rid() as usize - 1) {
                Some(ty) => (ty.field_start..ty.field_end).all(|r| {
                    field_jit_ok(module, r)
                        || (bridge_available
                            && in_loop_region
                            && dyn_receiver_lowering_enabled()
                            && field_is_any(module, r))
                }),
                None => false,
            }
        }
        _ => true,
    }
}

/// Validate a virtual call token. Its target set is added to the call graph
/// below, so overridden implementations can be compiled for indirect calls.
fn callvirt_is_non_overridden(
    module: &Module,
    instr: &zun_il::Instruction,
    string_method_rids: &HashSet<u32>,
) -> bool {
    if instr.opcode != Opcode::CallVirt {
        return true;
    }
    let Operand::Token(token) = instr.operand else {
        return false;
    };
    if module
        .tables
        .method_defs
        .get(token.rid() as usize - 1)
        .is_some_and(|method| {
            string_method_rids.contains(&token.rid())
                && matches!(
                    module.strings.get(method.name),
                    "length"
                            | "contains"
                            | "includes"
                            | "charCodeAt"
                            | "startsWith"
                            | "endsWith"
                            | "indexOf"
                            | "lastIndexOf"
                            | "count"
                            | "compare"
                            | "concat"
                            | "substring"
                            | "trim"
                            | "trimStart"
                            | "trimEnd"
                            | "toLowerCase"
                            | "toUpperCase"
                            | "reverse"
                            | "padStart"
                            | "padEnd"
                            | "replace"
                            | "toInt"
                            | "toFloat"
                            | "toBoolean"
                )
        })
    {
        // Primitive-backed String.length is lowered directly by the JIT and
        // does not use an object vtable.
        return true;
    }
    let Some(method) = module.tables.method_defs.get(token.rid() as usize - 1) else {
        return false;
    };
    if method.body_offset == u32::MAX {
        return false;
    }
    // CallVirt dispatches through an object vtable. Primitive-backed classes
    // (for example `Number`) still use the opcode at Tier 0, but their
    // receiver is a scalar and cannot be represented by the JIT vtable path.
    let Ok(body) = read_body(&module.code, method.body_offset) else {
        return false;
    };
    body.local_kinds
        .first()
        .is_some_and(|&kind| matches!(JitKind::from_byte(kind), JitKind::Object | JitKind::String))
}

/// Whether a value-type code is one the typed JIT can represent.
fn kind_supported(byte: u8) -> bool {
    // Every kind is representable now: an `any` is the (tag, bits, obj) triple of
    // `translate/any.rs`. The predicate stays the one place to refuse a new kind.
    let _ = JitKind::from_byte(byte);
    true
}

/// Allow a narrow integer array ABI without making general collection code
/// eligible. The helper is intentionally limited to scalar instructions and
/// one element access; resizing, iteration, and reference values remain Tier 0.
fn scalar_u64_array_access_only(
    instrs: &[zun_il::Instruction],
    body: &zun_module::MethodBody<'_>,
) -> bool {
    body.returns_value
        && JitKind::from_byte(body.return_kind) == JitKind::Num(zun_il::NumKind::U64)
        && instrs.iter().any(|instruction| {
            matches!(
                instruction.opcode,
                Opcode::LoadArray | Opcode::StoreArray | Opcode::ArrayPop | Opcode::ArrayPush
            )
        })
        && instrs.iter().all(|instruction| {
            matches!(
                instruction.opcode,
                Opcode::Nop
                    | Opcode::ConstI32
                    | Opcode::ConstI64
                    | Opcode::ConstF64
                    | Opcode::ConstTrue
                    | Opcode::ConstFalse
                    | Opcode::Conv
                    | Opcode::UnboxAny
                    | Opcode::BoxAny
                    | Opcode::Pop
                    | Opcode::LoadLocal
                    | Opcode::StoreLocal
                    | Opcode::NewArray
                    | Opcode::LoadArray
                    | Opcode::StoreArray
                    | Opcode::ArrayPop
                    | Opcode::ArrayPush
                    | Opcode::Ret
            )
        })
}

fn scalar_i64_array_access_only(
    instrs: &[zun_il::Instruction],
    body: &zun_module::MethodBody<'_>,
) -> bool {
    body.returns_value
        && JitKind::from_byte(body.return_kind) == JitKind::Num(zun_il::NumKind::I64)
        && instrs.iter().any(|instruction| {
            matches!(
                instruction.opcode,
                Opcode::LoadArray | Opcode::StoreArray | Opcode::ArrayPop | Opcode::ArrayPush
            )
        })
        && instrs.iter().all(|instruction| {
            matches!(
                instruction.opcode,
                Opcode::Nop
                    | Opcode::ConstI32
                    | Opcode::ConstI64
                    | Opcode::ConstF64
                    | Opcode::Conv
                    | Opcode::UnboxAny
                    | Opcode::BoxAny
                    | Opcode::AddI32
                    | Opcode::CmpLt
                    | Opcode::Branch
                    | Opcode::BranchFalse
                    | Opcode::Dup
                    | Opcode::Pop
                    | Opcode::LoadLocal
                    | Opcode::StoreLocal
                    | Opcode::NewArray
                    | Opcode::LoadArray
                    | Opcode::StoreArray
                    | Opcode::ArrayPop
                    | Opcode::ArrayPush
                    | Opcode::Ret
            )
        })
}

fn scalar_i32_array_access_only(
    instrs: &[zun_il::Instruction],
    body: &zun_module::MethodBody<'_>,
) -> bool {
    body.returns_value
        && JitKind::from_byte(body.return_kind) == JitKind::Num(zun_il::NumKind::I32)
        && instrs.iter().any(|instruction| {
            matches!(
                instruction.opcode,
                Opcode::LoadArray | Opcode::StoreArray | Opcode::ArrayPop | Opcode::ArrayPush
            )
        })
        && instrs.iter().all(|instruction| {
            matches!(
                instruction.opcode,
                Opcode::Nop
                    | Opcode::ConstI32
                    | Opcode::ConstI64
                    | Opcode::ConstF64
                    | Opcode::Conv
                    | Opcode::UnboxAny
                    | Opcode::BoxAny
                    | Opcode::AddI32
                    | Opcode::CmpLt
                    | Opcode::Branch
                    | Opcode::BranchFalse
                    | Opcode::Dup
                    | Opcode::Pop
                    | Opcode::LoadLocal
                    | Opcode::StoreLocal
                    | Opcode::NewArray
                    | Opcode::LoadArray
                    | Opcode::StoreArray
                    | Opcode::ArrayPop
                    | Opcode::ArrayPush
                    | Opcode::Ret
            )
        })
}

fn scalar_narrow_array_access_only(
    instrs: &[zun_il::Instruction],
    body: &zun_module::MethodBody<'_>,
) -> bool {
    body.returns_value
        && matches!(
            JitKind::from_byte(body.return_kind),
            JitKind::Num(
                zun_il::NumKind::I8
                    | zun_il::NumKind::U8
                    | zun_il::NumKind::I16
                    | zun_il::NumKind::U16
            )
        )
        && instrs.iter().any(|instruction| {
            matches!(
                instruction.opcode,
                Opcode::LoadArray | Opcode::StoreArray | Opcode::ArrayPop | Opcode::ArrayPush
            )
        })
        && instrs.iter().all(|instruction| {
            matches!(
                instruction.opcode,
                Opcode::Nop
                    | Opcode::ConstI32
                    | Opcode::ConstI64
                    | Opcode::ConstF64
                    | Opcode::Conv
                    | Opcode::UnboxAny
                    | Opcode::BoxAny
                    | Opcode::AddI32
                    | Opcode::CmpLt
                    | Opcode::Branch
                    | Opcode::BranchFalse
                    | Opcode::Dup
                    | Opcode::Pop
                    | Opcode::LoadLocal
                    | Opcode::StoreLocal
                    | Opcode::NewArray
                    | Opcode::LoadArray
                    | Opcode::StoreArray
                    | Opcode::ArrayPop
                    | Opcode::ArrayPush
                    | Opcode::Ret
            )
        })
}

fn scalar_bool_array_access_only(
    instrs: &[zun_il::Instruction],
    body: &zun_module::MethodBody<'_>,
) -> bool {
    body.returns_value
        && JitKind::from_byte(body.return_kind) == JitKind::Bool
        && instrs.iter().any(|instruction| {
            matches!(
                instruction.opcode,
                Opcode::LoadArray | Opcode::StoreArray | Opcode::ArrayPop
            )
        })
        && instrs.iter().all(|instruction| {
            matches!(
                instruction.opcode,
                Opcode::Nop
                    | Opcode::ConstI32
                    | Opcode::ConstI64
                    | Opcode::ConstF64
                    | Opcode::ConstTrue
                    | Opcode::ConstFalse
                    | Opcode::UnboxAny
                    | Opcode::BoxAny
                    | Opcode::Pop
                    | Opcode::LoadLocal
                    | Opcode::StoreLocal
                    | Opcode::NewArray
                    | Opcode::LoadArray
                    | Opcode::StoreArray
                    | Opcode::ArrayPop
                    | Opcode::Ret
            )
        })
}

/// Allow a narrow object-array ABI. The aggregate `Any` carrier remains out
/// of the JIT; only methods whose array result/value is a managed object use
/// the single-pointer helper ABI.
fn object_array_access_only(
    instrs: &[zun_il::Instruction],
    body: &zun_module::MethodBody<'_>,
) -> bool {
    body.returns_value
        && matches!(
            JitKind::from_byte(body.return_kind),
            JitKind::Object | JitKind::Array
        )
        && instrs
            .iter()
            .any(|instruction| matches!(instruction.opcode, Opcode::LoadArray | Opcode::StoreArray))
        && instrs.iter().all(|instruction| {
            matches!(
                instruction.opcode,
                Opcode::Nop
                    | Opcode::ConstI32
                    | Opcode::ConstI64
                    | Opcode::LoadLocal
                    | Opcode::StoreLocal
                    | Opcode::LoadArray
                    | Opcode::StoreArray
                    | Opcode::Pop
                    | Opcode::Ret
            )
        })
}

fn object_array_stack_only(
    instrs: &[zun_il::Instruction],
    body: &zun_module::MethodBody<'_>,
) -> bool {
    (body.returns_value
        && matches!(
            JitKind::from_byte(body.return_kind),
            JitKind::Object | JitKind::Array
        )
        && instrs.iter().any(|i| i.opcode == Opcode::ArrayPop)
        && instrs.iter().all(|i| {
            matches!(
                i.opcode,
                Opcode::Nop
                    | Opcode::LoadLocal
                    | Opcode::StoreLocal
                    | Opcode::ArrayPop
                    | Opcode::Ret
            )
        }))
        || (body.returns_value
            && instrs.iter().any(|i| i.opcode == Opcode::ArrayPush)
            && instrs.iter().all(|i| {
                matches!(
                    i.opcode,
                    Opcode::Nop
                        | Opcode::LoadLocal
                        | Opcode::StoreLocal
                        | Opcode::ArrayPush
                        | Opcode::Ret
                )
            }))
}

fn any_array_return_only(
    instrs: &[zun_il::Instruction],
    body: &zun_module::MethodBody<'_>,
) -> bool {
    body.returns_value
        && JitKind::from_byte(body.return_kind) == JitKind::Other
        && instrs.iter().any(|i| i.opcode == Opcode::LoadArray)
        && instrs.iter().all(|i| {
            matches!(
                i.opcode,
                Opcode::Nop
                    | Opcode::ConstI32
                    | Opcode::ConstI64
                    | Opcode::LoadLocal
                    | Opcode::LoadArray
                    | Opcode::Ret
            )
        })
}

 /// Whether a method's signature can cross the bridge's packed-value ABI. Every
/// kind can: a scalar or reference is one word, an `any` two (tag, payload), and
/// an `any` result comes back in a carrier after the arguments.
pub(crate) fn bridge_marshalable(module: &Module, rid: u32) -> bool {
    let Some(method) = module.tables.method_defs.get(rid as usize - 1) else {
        return false;
    };
    method.body_offset != u32::MAX && read_body(&module.code, method.body_offset).is_ok()
}

/// Whether the method `rid` returns a function value. A call to such a method
/// would push a function value that may be a closure or bound function, which
/// the no-closure one-word JIT representation cannot carry. A bodyless (extern)
/// target is treated as not returning a function (externs returning closures do
/// not occur in practice).
fn call_returns_function(module: &Module, rid: u32, function_byte: u8) -> bool {
    if rid == 0 {
        return false;
    }
    let Some(method) = module.tables.method_defs.get(rid as usize - 1) else {
        return false;
    };
    if method.body_offset == u32::MAX {
        return false;
    }
    match read_body(&module.code, method.body_offset) {
        Ok(body) => body.returns_value && body.return_kind == function_byte,
        Err(_) => false,
    }
}

/// Compute the set of JIT-eligible method RIDs for `module`.
/// The half-open IL byte region `[target_pc, end)` of the loop whose header is
/// at `target_pc`, or `None` when no backedge targets it (or the body cannot be
/// decoded, or `target_pc` is not an instruction boundary). `end` is the end of
/// the furthest instruction that branches back to the header — i.e. the loop
/// body, the unit an OSR entry would compile (slice 3 of the module-JIT epic,
/// `docs/design/module-jit-osr.md`).
pub fn loop_region(module: &Module, method_rid: u32, target_pc: usize) -> Option<(usize, usize)> {
    let method = module.tables.method_defs.get(method_rid as usize - 1)?;
    let body = zun_module::read_body(&module.code, method.body_offset).ok()?;
    let instrs = decode_all(body.code).ok()?;
    let mut offset = 0usize;
    let mut header_on_boundary = false;
    let mut end: Option<usize> = None;
    for instr in &instrs {
        if offset == target_pc {
            header_on_boundary = true;
        }
        let next = offset + instr.encoded_len();
        if let Operand::Branch(displacement) = instr.operand {
            let target = next as i64 + i64::from(displacement);
            if target == target_pc as i64 && next > target_pc {
                end = Some(end.map_or(next, |e| e.max(next)));
            }
        }
        offset = next;
    }
    if !header_on_boundary {
        return None;
    }
    end.map(|e| (target_pc, e))
}

/// The whole-method rule for function values, applied to one instruction: an indirect
/// call must target a concrete (rid != 0), marshalable signature, and no call may
/// return a function value. A loop region is gated per instruction, so it needs the
/// same check or a dynamic rid-0 `CallIndirect` reaches the translator.
fn function_value_call_ok(module: &Module, instr: &zun_il::Instruction) -> bool {
    let function_byte = JitKind::Function.to_byte();
    match (instr.opcode, instr.operand) {
        (Opcode::CallIndirect, Operand::Token(t)) => {
            t.rid() != 0
                && bridge_marshalable(module, t.rid())
                && !call_returns_function(module, t.rid(), function_byte)
        }
        (Opcode::Call | Opcode::CallVirt, Operand::Token(t)) => {
            !call_returns_function(module, t.rid(), function_byte)
        }
        _ => true,
    }
}

/// Refuse a loop region in a method that makes a closure and keeps a function
/// value in a local: an OSR entry cannot reconstruct that closure's environment.
///
/// A closure is carried as **one word, its method rid**, with the environment
/// address riding beside it in `Translator::fn_envs` (a stack entry) or
/// `fn_env_vars` (a local). An OSR entry receives every local as a single
/// parameter word, so the environment has nowhere to arrive, and
/// `translate::build`'s entry prologue defines it as the constant `0` —
/// "no environment", which is correct for a plain `ldftn` function value and
/// *wrong* for a closure. Calling it then runs the closure's method with no
/// environment at local 0, and the body's first `lddyn <capture>` reads a
/// capture off nothing. The rid-equality assertion in Tier 0 and in the bridge
/// cannot catch it: the rid is right, only the environment is missing.
///
/// That prologue's comment claims the protection is `op_make_closure`'s refusal
/// to lower `mkclosure` inside an OSR region. **It does not cover this case.**
/// `op_make_closure` fires only when the closure is created *within* the region;
/// the shape real code has creates it *before* the loop and only calls it
/// inside:
///
/// ```text
/// 0000: new.dynamic              ; the environment
/// 000C: mkclosure MethodDef[790]
/// 0011: stloc 2                  ; a Function local
/// 002C: <loop header>            ; the OSR region starts here
/// 0042: call.indirect MethodDef[790]
/// ```
///
/// Nothing reaches this today only because `zun_sema` types every closure as
/// `DYNAMIC_FUNCTION`, so the token at `0x0042` is rid 0 and
/// `function_value_call_ok` refuses the region first. The day a non-escaping
/// closure gets a concrete `Ty::Function`, this becomes reachable from ordinary
/// TypeScript — which is why the guard lands before that stage rather than with
/// it.
///
/// This is the **conservative half**. The general fix is a two-word OSR entry
/// encoding for a `Function` local, so the environment arrives with the rid;
/// that is an ABI change to the OSR entry contract and deliberately not done
/// here. Until then a method that makes a closure keeps its loops on Tier 0,
/// which is the always-correct fallback.
///
/// **The rule narrowed on 2026-12-21, because its own justification expired.**
///
/// It used to test `MakeClosure` anywhere in the body, and the paragraph here
/// explained why the narrow rule — key on a `Function`-kind local — had been
/// tried and replaced: sema typed every closure `DYNAMIC_FUNCTION`, so such a
/// local was stamped `JitKind::Other` and `local_kinds` held no `Function` byte
/// at all, which was measured against the fixture in `tests/osr_region.rs`.
///
/// That was true at `7fb371e6` (2026-12-14) and stopped being true at
/// `8b2999bd` (2026-12-16), which added `zun_sema`'s `concrete_closure` pass:
/// it retypes a closure local to the closure's own index when every mention is
/// the `let` and its calls, and `zun_ilgen` then stamps the local
/// `JitKind::Function`. The narrow rule fires now, so it is the rule.
///
/// What is refused is therefore the hazard itself and not its whole
/// neighbourhood: a `Function`-kind local the **region reads**, plus a
/// `mkclosure` whose value is stored straight into a local the region reads
/// (the carrier-independent half, for an `any` local the kind test misses), plus
/// a `mkclosure` inside the region, which the translator cannot lower anyway.
///
/// A closure in a slot the region never names is left to the VM, which refuses
/// it on its own terms: `packs_into` rejects a closure in an `any` slot, and
/// `build_osr_loop_untraced` rejects an entry that has a `Function` local at
/// all. Those gates read the actual value, so they cover the routes eligibility
/// cannot see statically — a closure arriving in a parameter, a return value, a
/// field or an array element.
///
/// Measured over the 324 fixtures in `tests/`: 507 closure refusals became 33,
/// and 45 loops reaching native code became 64.
///
/// A method with no `mkclosure` is not touched: there every `Function` slot
/// holds a plain top-level function (`ldftn` + `stloc`) whose environment
/// genuinely *is* 0, and that is the one function-value loop shape which
/// re-enters correctly today.
fn osr_closure_environment_rejection(
    body: &zun_module::MethodBody<'_>,
    instrs: &[zun_il::Instruction],
    region: std::ops::Range<usize>,
    out: &mut Vec<String>,
) {
    let Some(offset) = instrs
        .iter()
        .scan(0usize, |offset, instr| {
            let here = *offset;
            *offset += instr.encoded_len();
            Some((here, instr.opcode))
        })
        .find(|&(_, opcode)| opcode == Opcode::MakeClosure)
        .map(|(offset, _)| offset)
    else {
        return;
    };
    // A `mkclosure` inside the region is refused whatever the slots are: the
    // translator cannot lower it there (`closures.rs`), and this says so with
    // the offset rather than leaving a late translation failure.
    if region.contains(&offset) {
        out.push(format!(
            "a closure is built inside the OSR region: MakeClosure at {offset:#06x}"
        ));
        return;
    }
    // Outside the region, the hazard is exactly a `Function`-kind local the
    // region touches: `fn_env_vars` is `Some` only for those (`translate/mod.rs`),
    // and the entry prologue defines the environment as the constant 0, which is
    // right for an `ldftn` value and wrong for a closure. A local the region
    // never names cannot be read with the wrong environment, and the VM refuses
    // what this lets through on other grounds: `packs_into` rejects a closure in
    // an `any` slot, and `build_osr_loop_untraced` rejects an entry that has a
    // `Function` local at all.
    let locals = region_local_use(body.code, region.start, region.end, body.local_kinds.len());
    let touched_function_local = body
        .local_kinds
        .iter()
        .enumerate()
        .find(|&(slot, &kind)| {
            JitKind::from_byte(kind) == JitKind::Function
                && locals.referenced.get(slot).copied().unwrap_or(true)
        })
        .map(|(slot, _)| slot);
    if let Some(slot) = touched_function_local {
        out.push(format!(
            "a closure environment cannot be re-entered at an OSR entry: \
             MakeClosure at {offset:#06x} and the region reads local {slot}, \
             which is of kind Function"
        ));
        return;
    }
    // The carrier-independent half of the old rule, kept for the shape it was
    // written for: a `mkclosure` whose value is stored straight into a local the
    // region reads. Sema types such a local `Function` when `concrete_closure`
    // proves it (which is why the clause above now fires at all), but an `any`
    // local reached this way is not covered by the kind test.
    let mut offset_of = 0usize;
    for (index, instr) in instrs.iter().enumerate() {
        let here = offset_of;
        offset_of += instr.encoded_len();
        if instr.opcode != Opcode::MakeClosure {
            continue;
        }
        let Some(next) = instrs.get(index + 1) else {
            continue;
        };
        let Operand::Local(slot) = next.operand else {
            continue;
        };
        if next.opcode != Opcode::StoreLocal {
            continue;
        }
        if locals.referenced.get(slot as usize).copied().unwrap_or(true) {
            out.push(format!(
                "a closure environment cannot be re-entered at an OSR entry: \
                 MakeClosure at {here:#06x} stores local {slot}, which the region reads"
            ));
            return;
        }
    }
}

/// Whether `handlers` permit an OSR loop region `[start, end)`. The header sits
/// at `start` (`loop_region` returns the region headed at its `target_pc`), so
/// the header pc needs no separate argument.
///
/// Three conditions, each for its own reason:
///
/// - The try range must be **disjoint from** or **wholly enclose** the region.
///   The exceptional exit needs every pc in the region to have the same
///   enclosing handlers as the header, because Tier 0 rethrows at the pc of the
///   back-edge branch that entered native code (`route_exception(…, next - size,
///   …)` in `zun_interp`), not at the faulting pc. Disjoint gives that
///   vacuously; enclosing gives it exactly. A handler *contained* in the region
///   breaks it, which is why `for (…) { try … catch }` stays refused.
/// - No handler may **start inside** the region: region mode creates blocks only
///   for in-region leaders and passes no handlers, so a handler entry reached
///   there would run with an empty operand stack.
/// - The header may not sit **inside a handler body**: routing does not require
///   it, but a region in a `finally` copy would carry the in-flight exception on
///   the operand stack, which the region entry does not model.
///
/// This is one function because it has two callers that must agree — the
/// eligibility gate in `zun_vm::jit_hook` and the translator's
/// `osr_region_info`. They were separate copies, and had drifted apart in both
/// directions: the gate alone refused a header inside a handler body, and the
/// translator alone refused a handler starting inside the region. Neither
/// mismatch could miscompile, because the gate runs first and translation
/// failure is a soft refusal, but the comment on each claimed the two were
/// identical.
pub fn osr_region_handlers_ok(
    handlers: &[zun_module::ExceptionHandler],
    start: usize,
    end: usize,
) -> bool {
    handlers.iter().all(|h| {
        let (ts, te) = (h.try_start as usize, h.try_end as usize);
        let (hs, he) = (h.handler_start as usize, h.handler_end as usize);
        let disjoint = te <= start || ts >= end;
        let encloses = ts <= start && end <= te;
        (disjoint || encloses) && !(start..end).contains(&hs) && !(hs..he).contains(&start)
    })
}

/// Whether every instruction in the loop region at `target_pc` is JIT-lowerable,
/// independent of any ineligible dynamic op in the method's head or tail. This
/// is the gate an OSR entry compiler consumes: a method whose `<main>`-style
/// body is otherwise ineligible can still have a hot loop region that is. Uses
/// the same per-instruction predicates as whole-method eligibility.
pub fn loop_region_eligible(module: &Module, method_rid: u32, target_pc: usize) -> bool {
    loop_region_rejection(module, method_rid, target_pc).is_none()
}

/// Why the loop region headed at `target_pc` cannot be compiled, or `None`
/// when it can. The reason names the first offending instruction, which is
/// what `ZUN_JIT_TRACE` prints: a loop that stays interpreted is the single
/// largest performance cliff, and the cause is otherwise invisible.
pub fn loop_region_rejection(module: &Module, method_rid: u32, target_pc: usize) -> Option<String> {
    loop_region_rejections(module, method_rid, target_pc)
        .into_iter()
        .next()
}

/// Every reason the loop region headed at `target_pc` cannot be compiled, empty
/// when it can. The first element is exactly what `loop_region_rejection`
/// answers: the category checks run in the same order, then the instruction
/// scan in increasing offset. The three category checks can name the same
/// instruction, so one instruction may appear under more than one reason.
pub fn loop_region_rejections(module: &Module, method_rid: u32, target_pc: usize) -> Vec<String> {
    let Some((start, end)) = loop_region(module, method_rid, target_pc) else {
        return vec!["no loop region".into()];
    };
    let Some(method) = module.tables.method_defs.get(method_rid as usize - 1) else {
        return vec!["no method".into()];
    };
    let Ok(body) = zun_module::read_body(&module.code, method.body_offset) else {
        return vec!["unreadable body".into()];
    };
    let Ok(instrs) = decode_all(body.code) else {
        return vec!["undecodable body".into()];
    };
    let mut reasons = Vec::new();
    let string_method_rids: HashSet<u32> = module
        .tables
        .type_defs
        .iter()
        .filter(|ty| module.strings.get(ty.name) == "String")
        .flat_map(|ty| ty.method_start..ty.method_end)
        .collect();
    osr_closure_environment_rejection(&body, &instrs, start..end, &mut reasons);
    unbox_any_use_rejections(&instrs, start..end, true, false, &mut reasons);
    typed_element_get_rejections(&instrs, start..end, false, &mut reasons);
    any_operand_forms_rejections(module, &body, &instrs, start..end, true, false, &mut reasons);
    let mut offset = 0usize;
    for instr in &instrs {
        let next = offset + instr.encoded_len();
        if offset >= start && offset < end {
            // The same gate `pending_channel_rejection` applies to a whole
            // method, which the region path never had. An operation in
            // `may_raise_unsignalled` raises a catchable error in Tier 0 that
            // compiled code cannot signal, so a handler around it stops
            // catching: `try { for (..) { new Array(-1) } } catch` throws and
            // is caught interpreted, and runs to completion compiled. Harmless
            // outside a protected region (a known gap of those lowerings), and
            // a divergence inside one. Regions became able to contain this
            // when a loop wholly inside a `try` started compiling.
            let in_try = body
                .handlers
                .iter()
                .any(|h| (h.try_start as usize) <= offset && offset < h.try_end as usize);
            let why = if in_try && may_raise_unsignalled(instr) {
                Some("raises a catchable error the channel cannot carry, inside a protected region")
            } else if requires_exception_bridge(instr.opcode, true) {
                Some("needs the exception bridge")
            } else if !opcode_supported(instr.opcode, instr) {
                Some("opcode not lowered")
            } else if !instr_fields_ok(module, instr, true, true) {
                Some("field kind not lowered")
            } else if !callvirt_is_non_overridden(module, instr, &string_method_rids) {
                Some("overridden virtual call")
            } else if !function_value_call_ok(module, instr) {
                Some("dynamic indirect call or call returning a function")
            } else {
                None
            };
            if let Some(why) = why {
                let detail = match (instr.opcode, &instr.operand) {
                    (Opcode::CallBuiltin, Operand::Imm32(id)) => zun_natives::by_id(*id as u32)
                        .map(|f| format!(" {}", f.name))
                        .unwrap_or_default(),
                    _ => String::new(),
                };
                reasons.push(format!("{why}: {:?}{detail} at {offset:#06x}", instr.opcode));
            }
        }
        offset = next;
    }
    reasons
}

pub fn eligible_methods(module: &Module) -> HashSet<u32> {
    eligible_methods_with_literals(module, false)
}

/// Eligibility when a JIT→interpreter call bridge is available: a method may be
/// eligible even if it directly calls an **ineligible, non-throwing** method,
/// because that call is bridged to the interpreter. (Throwing ineligible callees
/// still disqualify the caller until the exceptional-return channel lands.)
pub fn eligible_methods_bridged(module: &Module, allow_const_str: bool) -> HashSet<u32> {
    eligible_impl(module, allow_const_str, true)
}

/// [`eligible_methods_bridged`] with `excluded` methods held on Tier 0. A test
/// harness uses it to keep a method out of whole-method Tier 1 on purpose, so a
/// hot loop in it is only ever entered through on-stack replacement (OSR never
/// consults this set).
pub fn eligible_methods_bridged_excluding(
    module: &Module,
    allow_const_str: bool,
    excluded: &HashSet<u32>,
) -> HashSet<u32> {
    analyze(module, allow_const_str, true, false, excluded).eligible
}

/// Compute runtime-JIT eligibility when the JIT owns stable copies of module
/// string bytes. Relocatable/AOT objects must keep the default false mode:
/// their code cannot embed a process-local module-string pointer.
pub fn eligible_methods_with_literals(module: &Module, allow_const_str: bool) -> HashSet<u32> {
    eligible_impl(module, allow_const_str, false)
}

/// Shared eligibility implementation. `bridge_available` relaxes the
/// whole-call-graph fixpoint so a method that directly calls an ineligible but
/// non-throwing method stays eligible (the call is bridged to the interpreter).
fn eligible_impl(module: &Module, allow_const_str: bool, bridge_available: bool) -> HashSet<u32> {
    analyze(module, allow_const_str, bridge_available, false, &HashSet::new()).eligible
}

/// Eligibility for a relocatable (AOT) object. The string sweep's roots are
/// audited for the in-process JIT; a relocatable image keeps the old, narrow
/// rule for string literals (see `aot_literal_mix_rejection`).
pub fn eligible_methods_for_aot(module: &Module) -> HashSet<u32> {
    eligible_methods_for_aot_excluding(module, &HashSet::new())
}

/// [`eligible_methods_for_aot`] with `excluded` methods forced onto the Tier 0
/// fallback. `compile_object` uses it for methods whose lowering needs a host
/// thunk an AOT executable cannot link: dropping one makes it an ineligible
/// callee of its callers, so the call-graph fixpoint drops them too.
pub fn eligible_methods_for_aot_excluding(
    module: &Module,
    excluded: &HashSet<u32>,
) -> HashSet<u32> {
    analyze(module, true, false, true, excluded).eligible
}

/// Why each method with a body is not JIT-eligible, keyed by method rid. The
/// text is the `Err` of the same per-method analysis `eligible_impl` decides
/// with, so the explanation cannot drift from the decision. A method rejected
/// only because of a callee reads `callee <name>: <callee reason>`.
pub fn method_rejections(
    module: &Module,
    allow_const_str: bool,
    bridge_available: bool,
) -> HashMap<u32, String> {
    analyze(module, allow_const_str, bridge_available, false, &HashSet::new()).rejected
}

struct Analysis {
    eligible: HashSet<u32>,
    rejected: HashMap<u32, String>,
}


/// Whether `instr` pushes a function value (a `JitKind::Function` slot): a function
/// reference, or a local or field of that kind.
fn pushes_function(
    module: &Module,
    body: &zun_module::MethodBody<'_>,
    instr: &zun_il::Instruction,
) -> bool {
    let function_byte = JitKind::Function.to_byte();
    match (instr.opcode, instr.operand) {
        (Opcode::LoadFunction | Opcode::MakeClosure, _) => true,
        (Opcode::LoadLocal, Operand::Local(slot)) => {
            body.local_kinds.get(slot as usize) == Some(&function_byte)
        }
        (Opcode::LoadField | Opcode::LoadStatic, Operand::Token(token)) => module
            .tables
            .field_defs
            .get((token.rid() as usize).wrapping_sub(1))
            .is_some_and(|field| field.kind == function_byte),
        _ => false,
    }
}

/// The `JitKind` an `unbox.any` instruction declares for its result, when `instr` is one.
/// Whether the `unbox.any` at `index` yields the receiver of the named access that
/// consumes it: a `lddyn` straight after, or a `stdyn` whose value is built by the
/// straight-line code between (fixed stack effects only: a branch or a call in
/// between is not decided here, and answers `false`).
///
/// Such an `unbox.any` stays an `any` carrier in Tier 1 whatever kind sema proved: the
/// access takes its receiver as a carrier, and the bridge unboxes it as Tier 0 does for
/// an `any` local. Any other consumer would read the slot as a typed value.
pub(crate) fn unbox_is_dynamic_receiver(instrs: &[zun_il::Instruction], index: usize) -> bool {
    dyn_receiver_lowering_enabled() && unbox_feeds_named_access(instrs, index)
}

/// The shape test of [`unbox_is_dynamic_receiver`], without the switches.
fn unbox_feeds_named_access(instrs: &[zun_il::Instruction], index: usize) -> bool {
    let mut above = 0usize;
    for instr in instrs.iter().skip(index + 1) {
        if matches!(instr.operand, Operand::Branch(_)) {
            return false;
        }
        let zun_il::StackEffect::Fixed { pops, pushes } = instr.opcode.stack_effect() else {
            return false;
        };
        let (pops, pushes) = (usize::from(pops), usize::from(pushes));
        match instr.opcode {
            Opcode::LoadDynamic if above == 0 => return true,
            Opcode::StoreDynamic if above == 1 => return true,
            _ => {}
        }
        if pops > above {
            return false;
        }
        above = above - pops + pushes;
    }
    false
}

fn unbox_any_kind(instr: &zun_il::Instruction) -> Option<JitKind> {
    match (instr.opcode, instr.operand) {
        (Opcode::UnboxAny, Operand::Imm32(imm)) => u8::try_from(imm).ok().map(JitKind::from_byte),
        _ => None,
    }
}

/// Whether instruction `instr` pushes a class reference (an `Object`-kind value).
fn pushes_object(
    module: &Module,
    body: &zun_module::MethodBody<'_>,
    instr: &zun_il::Instruction,
) -> bool {
    let field_is_object = |rid: u32| {
        module
            .tables
            .field_defs
            .get((rid as usize).wrapping_sub(1))
            .is_some_and(|field| JitKind::from_byte(field.kind) == JitKind::Object)
    };
    match (instr.opcode, instr.operand) {
        (Opcode::LoadLocal, Operand::Local(slot)) => body
            .local_kinds
            .get(slot as usize)
            .is_some_and(|&kind| JitKind::from_byte(kind) == JitKind::Object),
        (Opcode::LoadField | Opcode::LoadStatic, Operand::Token(token)) => {
            field_is_object(token.rid())
        }
        (Opcode::NewObj, _) => true,
        // A `const.null` is a class reference only when its kind operand says so.
        (Opcode::ConstNull, Operand::Imm32(imm)) => {
            zun_il::NullKind::from_imm(imm) == Some(zun_il::NullKind::Reference)
        }
        (Opcode::Call | Opcode::CallVirt, Operand::Token(token)) => module
            .tables
            .method_defs
            .get((token.rid() as usize).wrapping_sub(1))
            .and_then(|method| read_body(&module.code, method.body_offset).ok())
            .is_some_and(|callee| {
                callee.returns_value && JitKind::from_byte(callee.return_kind) == JitKind::Object
            }),
        _ => false,
    }
}

/// Whether `instr` is a literal nullish `any`: `const.undef`, or a `const.null`
/// whose kind operand says it is the `null` of an `any`. The translator pushes
/// an `Any` with the `Void` / `Null` tag for these, so they can be stored into
/// an `any` or boxed; they are kept apart from [`pushes_any`] because a
/// comparison against a literal is decided by `decidable` instead.
fn pushes_nullish_any(instr: &zun_il::Instruction) -> bool {
    match (instr.opcode, instr.operand) {
        (Opcode::ConstUndef, _) => true,
        (Opcode::ConstNull, Operand::Imm32(imm)) => {
            zun_il::NullKind::from_imm(imm) == Some(zun_il::NullKind::Any)
        }
        _ => false,
    }
}

/// Whether `instr` loads a local that only `arrayIteratorNew` ever writes: the one
/// shape where an `any` operand of `arrayIteratorDone` / `arrayIteratorNext` is
/// known to be an iterator object. The `zun:core` export can hand those natives
/// an arbitrary object, which stays on Tier 0.
fn is_array_iterator_local(
    body: &zun_module::MethodBody<'_>,
    instrs: &[zun_il::Instruction],
    instr: &zun_il::Instruction,
) -> bool {
    let (Opcode::LoadLocal, Operand::Local(slot)) = (instr.opcode, instr.operand) else {
        return false;
    };
    if slot < body.param_count {
        return false;
    }
    let mut writes = 0;
    for (i, other) in instrs.iter().enumerate() {
        if other.opcode == Opcode::StoreLocal && other.operand == Operand::Local(slot) {
            writes += 1;
            let from_new = i > 0
                && matches!(
                    (instrs[i - 1].opcode, instrs[i - 1].operand),
                    (Opcode::CallBuiltin, Operand::Imm32(id))
                        if hand_lowering_of(id as u32) == Some(HandLowering::ArrayIteratorNew)
                );
            if !from_new {
                return false;
            }
        }
    }
    writes > 0
}

/// Whether instruction `index` pushes an `any` value (a `JitKind::Other` stack
/// entry in the translator): an `any` local, a call returning one, a `box.any`,
/// or an element / `Map.get` read. Used to decide what a `null` is compared with,
/// so a literal `null` / `undefined` is deliberately *not* one of these: see
/// [`pushes_nullish_any`] for the places where the literal itself counts.
fn pushes_any(
    module: &Module,
    body: &zun_module::MethodBody<'_>,
    instrs: &[zun_il::Instruction],
    index: usize,
) -> bool {
    let instr = &instrs[index];
    match (instr.opcode, instr.operand) {
        (Opcode::LoadLocal, Operand::Local(slot)) => body
            .local_kinds
            .get(slot as usize)
            .is_some_and(|&kind| JitKind::from_byte(kind) == JitKind::Other),
        (Opcode::BoxAny, _) => true,
        // `unbox.any` of a kind Tier 1 has no lowering for stays an `any` carrier, and a
        // named read takes it as its receiver (`op_unbox_any`).
        (Opcode::UnboxAny, _) => {
            unbox_is_dynamic_receiver(instrs, index)
                && unbox_any_kind(instr)
                    .is_some_and(|kind| !matches!(kind, JitKind::Num(_) | JitKind::String))
        }
        (Opcode::LoadDynamic | Opcode::StoreDynamic, _) => true,
        (Opcode::Call | Opcode::CallVirt, Operand::Token(token)) => module
            .tables
            .method_defs
            .get((token.rid() as usize).wrapping_sub(1))
            .and_then(|method| read_body(&module.code, method.body_offset).ok())
            .is_some_and(|callee| {
                callee.returns_value && JitKind::from_byte(callee.return_kind) == JitKind::Other
            }),
        (Opcode::LoadArray, _) => array_load_is_any(body, instrs, index),
        (Opcode::CallBuiltin, Operand::Imm32(id)) => {
            matches!(
                hand_lowering_of(id as u32),
                Some(HandLowering::MapGet | HandLowering::ArrayIteratorNext)
            ) || is_bridged_builtin(instr)
        }
        _ => false,
    }
}

/// Whether the `ldelem` at `index` is lowered as an `any` read. The element kind
/// is not in the instruction; the translator reads an `any` when the element is
/// unboxed next, when the method returns an `any`, or when the method has any
/// `any` local (a typed read is only sound in the narrow all-scalar shapes).
pub(crate) fn array_load_is_any(
    body: &zun_module::MethodBody<'_>,
    instrs: &[zun_il::Instruction],
    index: usize,
) -> bool {
    (body.returns_value && JitKind::from_byte(body.return_kind) == JitKind::Other)
        || instrs
            .get(index + 1)
            .is_some_and(|next| matches!(next.opcode, Opcode::UnboxAny | Opcode::CastClass))
        || body
            .local_kinds
            .iter()
            .any(|&kind| JitKind::from_byte(kind) == JitKind::Other)
}

/// The instruction that produced the value `depth` places below the top of the
/// operand stack just before instruction `at`, found by walking backwards over
/// straight-line code. `None` when a branch, a duplicating instruction or an
/// unknown stack effect is in the way.
fn producer_of(
    module: &Module,
    instrs: &[zun_il::Instruction],
    at: usize,
    mut depth: usize,
) -> Option<usize> {
    for k in (0..at).rev() {
        let instr = &instrs[k];
        if matches!(instr.operand, Operand::Branch(_)) || instr.opcode == Opcode::Dup {
            return None;
        }
        // The master table states the fixed effects; the operand-dependent ones
        // (calls, `newobj`, builtins) are resolved by the resolver the verifier uses.
        let (pops, pushes) = match instr.opcode.stack_effect() {
            zun_il::StackEffect::Fixed { pops, pushes } => (pops, pushes),
            zun_il::StackEffect::Call => zun_module::resolve_call_effect(
                module,
                instr.opcode,
                &instr.operand,
                zun_natives::param_count,
            )?,
            _ => return None,
        };
        let (pops, pushes) = (pops as usize, pushes as usize);
        if depth < pushes {
            return Some(k);
        }
        depth = depth - pushes + pops;
    }
    None
}

/// Why an integer-element typed-array read inside `within` has no lowered form,
/// or `None` when every one of them is in the shape Tier 1 can answer.
///
/// `translate::builtins_table::integer_element_read_as_number` explains the
/// shape: the lowered read is the element as a `number`, with `NaN` for a read
/// outside the view, because no value of the element type can stand for Tier 0's
/// `undefined` — the old `-1`-as-the-element-type sentinel is an ordinary
/// element value, and as an index a valid one, so `t[a[i]]` answered a miss with
/// a real element from the wrong place.
///
/// `NaN` matches Tier 0 only after the `conv f64` the checker emits right after
/// the read (`zun_sema::check::expr::element_reads::narrow_element_read`): Tier 0
/// reads `undefined`, which that `conv` turns into `NaN`. Where there is no such
/// `conv` — the checker undid the widening because the consumer wants the
/// integer element type (`zun_sema::numeric_literals::narrow_js_number`), or the
/// read came straight from the `zun:core` intrinsic — Tier 1 has nothing to
/// answer a miss with and the method or region stays interpreted. A `conv` that
/// is also a branch target is refused too: control could reach it carrying
/// another value, so it is not this read's consumer alone.
fn typed_element_get_rejection(
    instrs: &[zun_il::Instruction],
    within: std::ops::Range<usize>,
) -> Option<String> {
    let mut all = Vec::new();
    typed_element_get_rejections(instrs, within, true, &mut all);
    all.into_iter().next()
}

/// Every offender `typed_element_get_rejection` knows, in increasing offset.
/// `first_only` stops at the first: whole-method eligibility runs this per
/// method in the module and must not pay for a full scan it discards.
fn typed_element_get_rejections(
    instrs: &[zun_il::Instruction],
    within: std::ops::Range<usize>,
    first_only: bool,
    out: &mut Vec<String>,
) {
    let mut targets: HashSet<usize> = HashSet::new();
    let mut offset = 0usize;
    for instr in instrs {
        let next = offset + instr.encoded_len();
        if let Operand::Branch(displacement) = instr.operand {
            let target = next as i64 + i64::from(displacement);
            if target >= 0 {
                targets.insert(target as usize);
            }
        }
        offset = next;
    }
    let mut offset = 0usize;
    for (i, instr) in instrs.iter().enumerate() {
        let here = offset;
        let next = offset + instr.encoded_len();
        offset = next;
        if first_only && !out.is_empty() {
            return;
        }
        let (Opcode::CallBuiltin, Operand::Imm32(id)) = (instr.opcode, instr.operand) else {
            continue;
        };
        if !within.contains(&here) {
            continue;
        }
        let Some(native) = zun_natives::by_id(id as u32) else {
            continue;
        };
        if !crate::translate::builtins_table::integer_element_read_as_number(native.name) {
            continue;
        }
        let widened = instrs.get(i + 1).is_some_and(|consumer| {
            consumer.opcode == Opcode::Conv
                && matches!(consumer.operand, Operand::Imm32(imm)
                    if zun_il::NumKind::from_imm(imm) == Some(zun_il::NumKind::F64))
        }) && !targets.contains(&next);
        if !widened {
            out.push(format!(
                "{} is only lowered as a number read: no conv f64 consumes it at {here:#06x}",
                native.name
            ));
        }
    }
}

/// The `unbox.any` kind byte states what sema proved; whether Tier 1 can use it is decided
/// here and in `translate::any::op_unbox_any`, which this mirrors. `Num` is lowered, and so is
/// `String` where a deopt exit exists (`string_deopt`, true only for the loop-region check).
/// Every other kind (`Other`, `Bool`, `Object`, `Array`, `Function`, and `String` without a
/// deopt exit) is an opaque `any` slot, which only a branch reads the same way Tier 0 does (a
/// typed slot cannot hold what the tag unboxes to, e.g. a function cell becomes a function
/// value). The compiler never filters kinds by what Tier 1 lowers.
fn unbox_any_use_rejection(
    instrs: &[zun_il::Instruction],
    within: std::ops::Range<usize>,
    string_deopt: bool,
) -> Option<String> {
    let mut all = Vec::new();
    unbox_any_use_rejections(instrs, within, string_deopt, true, &mut all);
    all.into_iter().next()
}

/// Every offender `unbox_any_use_rejection` knows, in increasing offset.
/// `first_only` stops at the first: whole-method eligibility runs this per
/// method in the module and must not pay for a full scan it discards.
fn unbox_any_use_rejections(
    instrs: &[zun_il::Instruction],
    within: std::ops::Range<usize>,
    string_deopt: bool,
    first_only: bool,
    out: &mut Vec<String>,
) {
    let mut offset = 0usize;
    for (i, instr) in instrs.iter().enumerate() {
        let here = offset;
        offset += instr.encoded_len();
        if first_only && !out.is_empty() {
            return;
        }
        if instr.opcode != Opcode::UnboxAny || !within.contains(&here) {
            continue;
        }
        let kind = match unbox_any_kind(instr) {
            Some(kind) => kind,
            None => {
                out.push(format!("unbox.any without a kind operand at {here:#06x}"));
                continue;
            }
        };
        match kind {
            // `Num` is lowered unconditionally. A loop-region translation also lowers `String`
            // with a deopt guard; a whole-method one has no deopt exit. Mirrors `op_unbox_any`.
            JitKind::Num(_) => {}
            JitKind::String if string_deopt => {}
            // `Other`, and every kind Tier 1 has no lowering for (`Bool`, `Object`, `Array`,
            // `Function`, and `String` where no deopt exit exists): the byte states what sema
            // proved, and Tier 1 treats the slot as an opaque `any`, which is usable only as a
            // branch condition. Mirrors the opaque arm of `op_unbox_any`.
            _ => {
                let ok = instrs
                    .get(i + 1)
                    .is_some_and(|next| matches!(next.opcode, Opcode::BranchTrue | Opcode::BranchFalse))
                    || unbox_is_dynamic_receiver(instrs, i);
                if !ok {
                    let consumer = instrs
                        .get(i + 1)
                        .map_or("nothing".to_string(), |next| format!("{:?}", next.opcode));
                    out.push(format!(
                        "unbox.any of an unknown kind consumed by {consumer}, not a branch at {here:#06x}"
                    ));
                }
            }
        }
    }
}

/// Whether instruction `index` pushes a value whose JIT kind is exactly
/// `Num(F64)`.
///
/// Strictly narrower than [`produces_scalar`], which admits any `Num` or `Bool`.
/// The relational `any` lowering needs the exact representation, because an
/// integer or bool operand makes Tier 0's `compare` take a different arm
/// (an exact integer compare, or a kind mismatch) than the `f64` one the guarded
/// path emits.
///
/// `CallBuiltin` is deliberately absent, even for a native whose declared return
/// kind is `F64`: Tier 0 natives are free to hand back a `Value::Int`, and the two
/// tiers would then take different `compare` arms. Closing that by construction
/// costs nothing here.
fn produces_f64(
    module: &Module,
    body: &zun_module::MethodBody<'_>,
    instrs: &[zun_il::Instruction],
    index: usize,
) -> bool {
    let instr = &instrs[index];
    let is_f64 = |kind: u8| JitKind::from_byte(kind) == JitKind::Num(NumKind::F64);
    match (instr.opcode, instr.operand) {
        (Opcode::LoadLocal, Operand::Local(slot)) => body
            .local_kinds
            .get(slot as usize)
            .is_some_and(|&kind| is_f64(kind)),
        (Opcode::LoadField | Opcode::LoadStatic, Operand::Token(token)) => module
            .tables
            .field_defs
            .get((token.rid() as usize).wrapping_sub(1))
            .is_some_and(|field| is_f64(field.kind)),
        (Opcode::Call | Opcode::CallVirt, Operand::Token(token)) => module
            .tables
            .method_defs
            .get((token.rid() as usize).wrapping_sub(1))
            .and_then(|method| read_body(&module.code, method.body_offset).ok())
            .is_some_and(|callee| callee.returns_value && is_f64(callee.return_kind)),
        // `conv` carries a `NumKind` immediate; `unbox.any` carries a `JitKind` byte.
        (Opcode::Conv, Operand::Imm32(imm)) => NumKind::from_imm(imm) == Some(NumKind::F64),
        (Opcode::UnboxAny, _) => unbox_any_kind(instr) == Some(JitKind::Num(NumKind::F64)),
        (
            Opcode::ConstF64
            | Opcode::AddF64
            | Opcode::SubF64
            | Opcode::MulF64
            | Opcode::DivF64
            | Opcode::RemF64
            | Opcode::NegF64
            | Opcode::SqrtF64
            | Opcode::AbsF64
            | Opcode::FloorF64
            | Opcode::CeilF64
            | Opcode::TruncF64
            | Opcode::MinF64
            | Opcode::MaxF64
            | Opcode::RoundF64
            | Opcode::SignF64,
            _,
        ) => true,
        _ => false,
    }
}

/// Whether instruction `index` pushes a number or a bool (a scalar the translator
/// can compare with, or box into, an `any` without a helper).
fn produces_scalar(
    module: &Module,
    body: &zun_module::MethodBody<'_>,
    instrs: &[zun_il::Instruction],
    index: usize,
) -> bool {
    let instr = &instrs[index];
    let scalar_kind = |kind: u8| matches!(JitKind::from_byte(kind), JitKind::Num(_) | JitKind::Bool);
    match (instr.opcode, instr.operand) {
        (Opcode::LoadLocal, Operand::Local(slot)) => body
            .local_kinds
            .get(slot as usize)
            .is_some_and(|&kind| scalar_kind(kind)),
        (Opcode::UnboxAny, _) => {
            matches!(unbox_any_kind(instr), Some(JitKind::Num(_)))
        }
        (Opcode::LoadField | Opcode::LoadStatic, Operand::Token(token)) => module
            .tables
            .field_defs
            .get((token.rid() as usize).wrapping_sub(1))
            .is_some_and(|field| scalar_kind(field.kind)),
        (Opcode::Call | Opcode::CallVirt, Operand::Token(token)) => module
            .tables
            .method_defs
            .get((token.rid() as usize).wrapping_sub(1))
            .and_then(|method| read_body(&module.code, method.body_offset).ok())
            .is_some_and(|callee| callee.returns_value && scalar_kind(callee.return_kind)),
        (
            Opcode::ConstI32
            | Opcode::ConstI64
            | Opcode::ConstF64
            | Opcode::ConstTrue
            | Opcode::ConstFalse
            | Opcode::Conv
            | Opcode::CmpEq
            | Opcode::CmpNe
            | Opcode::CmpLt
            | Opcode::CmpLe
            | Opcode::CmpGt
            | Opcode::CmpGe
            | Opcode::AddI32
            | Opcode::SubI32
            | Opcode::MulI32
            | Opcode::DivI32
            | Opcode::RemI32
            | Opcode::NegI32
            | Opcode::AndI32
            | Opcode::OrI32
            | Opcode::XorI32
            | Opcode::NotI32
            | Opcode::ShlI32
            | Opcode::ShrI32
            | Opcode::UShrI32
            | Opcode::PowI32
            | Opcode::AddF64
            | Opcode::SubF64
            | Opcode::MulF64
            | Opcode::DivF64
            | Opcode::RemF64
            | Opcode::NegF64
            | Opcode::SqrtF64
            | Opcode::AbsF64
            | Opcode::FloorF64
            | Opcode::CeilF64
            | Opcode::TruncF64
            | Opcode::MinF64
            | Opcode::MaxF64
            | Opcode::RoundF64
            | Opcode::SignF64
            | Opcode::MinI32
            | Opcode::MaxI32
            | Opcode::ArrayLength,
            _,
        ) => true,
        _ => false,
    }
}

/// Whether instruction `index` pushes a string handle.
fn produces_string(
    module: &Module,
    body: &zun_module::MethodBody<'_>,
    instrs: &[zun_il::Instruction],
    index: usize,
) -> bool {
    let instr = &instrs[index];
    let string_kind = |kind: u8| JitKind::from_byte(kind) == JitKind::String;
    match (instr.opcode, instr.operand) {
        (Opcode::ConstStr | Opcode::Concat, _) => true,
        (Opcode::LoadLocal, Operand::Local(slot)) => body
            .local_kinds
            .get(slot as usize)
            .is_some_and(|&kind| string_kind(kind)),
        (Opcode::LoadField | Opcode::LoadStatic, Operand::Token(token)) => module
            .tables
            .field_defs
            .get((token.rid() as usize).wrapping_sub(1))
            .is_some_and(|field| string_kind(field.kind)),
        (Opcode::Call | Opcode::CallVirt, Operand::Token(token)) => module
            .tables
            .method_defs
            .get((token.rid() as usize).wrapping_sub(1))
            .and_then(|method| read_body(&module.code, method.body_offset).ok())
            .is_some_and(|callee| callee.returns_value && string_kind(callee.return_kind)),
        _ => false,
    }
}

/// How an `any` meets the other operand of a comparison, and what may be boxed
/// into one. Mirrors `translate::any::compare_any` / `box_to_any`:
///
/// - `===` / `!==` of an `any` is lowered against a literal `null` / `undefined`
///   and against a number or bool (also one just boxed); two arbitrary `any`s can
///   hold objects whose equality goes through function boxes, constructor records
///   or BigInts, or strings whose handles are not canonical, so that form stays on
///   Tier 0. A relational operator on an `any` coerces (`ToPrimitive`), which only
///   `relational_deopt` below admits, and then only behind a tag guard.
/// - `box.any` lowers a number, a bool, a class reference or an `any`; a string or
///   a function value has no inline form.
///
/// `relational_deopt` (true only for the loop-region check, which has a deopt exit)
/// additionally admits a relational operator with exactly one `any` operand whose
/// other operand is an `f64`: see `translate::arith::relational_any_f64`. The
/// translator refuses two cases this mirror cannot see -- a literal
/// `null`/`undefined` `any`, and another `any` below the two operands on the
/// residual stack -- the same looseness `JitKind::String if string_deopt` has in
/// `unbox_any_use_rejections`.
fn any_operand_forms_rejection(
    module: &Module,
    body: &zun_module::MethodBody<'_>,
    instrs: &[zun_il::Instruction],
    within: std::ops::Range<usize>,
    relational_deopt: bool,
) -> Option<String> {
    let mut all = Vec::new();
    any_operand_forms_rejections(module, body, instrs, within, relational_deopt, true, &mut all);
    all.into_iter().next()
}

/// Every offender `any_operand_forms_rejection` knows, in increasing offset;
/// one reason per instruction, the first that instruction trips. `first_only`
/// stops at the first: whole-method eligibility runs this per method in the
/// module and must not pay for a full scan it discards.
fn any_operand_forms_rejections(
    module: &Module,
    body: &zun_module::MethodBody<'_>,
    instrs: &[zun_il::Instruction],
    within: std::ops::Range<usize>,
    relational_deopt: bool,
    first_only: bool,
    out: &mut Vec<String>,
) {
    let mut offset = 0usize;
    for (i, instr) in instrs.iter().enumerate() {
        let here = offset;
        offset += instr.encoded_len();
        if !within.contains(&here) {
            continue;
        }
        if first_only && !out.is_empty() {
            return;
        }
        match instr.opcode {
            Opcode::BoxAny => {
                let ok = producer_of(module, instrs, i, 0).is_some_and(|p| {
                    produces_string(module, body, instrs, p)
                        || produces_scalar(module, body, instrs, p)
                        || pushes_object(module, body, &instrs[p])
                        || pushes_any(module, body, instrs, p)
                        || pushes_nullish_any(&instrs[p])
                });
                if !ok {
                    out.push(format!(
                        "box.any of a value that is not a number, bool, class reference or any at {here:#06x}"
                    ));
                }
            }
            Opcode::CmpEq
            | Opcode::CmpNe
            | Opcode::CmpLt
            | Opcode::CmpLe
            | Opcode::CmpGt
            | Opcode::CmpGe => {
                let top = producer_of(module, instrs, i, 0);
                let below = producer_of(module, instrs, i, 1);
                let is_any =
                    |p: Option<usize>| p.is_some_and(|p| pushes_any(module, body, instrs, p));
                if !is_any(top) && !is_any(below) {
                    continue;
                }
                let relational = !matches!(instr.opcode, Opcode::CmpEq | Opcode::CmpNe);
                // The decidable other side: a literal null/undefined, a scalar, or a
                // box.any of a scalar.
                let decidable = |p: Option<usize>| {
                    p.is_some_and(|p| {
                        matches!(instrs[p].opcode, Opcode::ConstNull | Opcode::ConstUndef)
                            || produces_scalar(module, body, instrs, p)
                            || (instrs[p].opcode == Opcode::BoxAny
                                && producer_of(module, instrs, p, 0)
                                    .is_some_and(|q| produces_scalar(module, body, instrs, q)))
                    })
                };
                if relational {
                    // Exactly one `any` against an `f64`, where a deopt exit exists.
                    let one_any = is_any(top) != is_any(below);
                    let f64_side = |p: Option<usize>| {
                        p.is_some_and(|p| produces_f64(module, body, instrs, p))
                    };
                    let ok = relational_deopt
                        && one_any
                        && ((is_any(top) && f64_side(below)) || (is_any(below) && f64_side(top)));
                    if !ok {
                        out.push(format!(
                            "relational comparison of an any with an operand that is not a number at {here:#06x}"
                        ));
                    }
                    continue;
                }
                let ok = (is_any(top) && decidable(below)) || (is_any(below) && decidable(top));
                if !ok {
                    out.push(format!(
                        "comparison of an any with an operand that is not a literal null/undefined, number or bool at {here:#06x}"
                    ));
                }
            }
            // A named access takes its receiver (an `any` or a class reference, never a
            // string, array or function value) and, for a store, an `any` value.
            Opcode::LoadDynamic | Opcode::StoreDynamic => {
                let store = instr.opcode == Opcode::StoreDynamic;
                if store
                    && !producer_of(module, instrs, i, 0).is_some_and(|p| {
                        pushes_any(module, body, instrs, p) || pushes_nullish_any(&instrs[p])
                    })
                {
                    out.push(format!(
                        "stdyn of a value that is not an any at {here:#06x}"
                    ));
                    continue;
                }
                let receiver_ok = producer_of(module, instrs, i, usize::from(store)).is_some_and(|p| {
                    // A literal `null` receiver is declined whichever kind it is:
                    // the access would fault, and only the nullish guard around
                    // it keeps it unreached.
                    instrs[p].opcode != Opcode::ConstNull
                        && (pushes_any(module, body, instrs, p)
                            || pushes_object(module, body, &instrs[p]))
                });
                if !receiver_ok {
                    out.push(format!(
                        "{:?} on a receiver that is not an any or a class reference at {here:#06x}",
                        instr.opcode
                    ));
                }
            }
            Opcode::Call | Opcode::CallVirt => {
                let Operand::Token(token) = instr.operand else {
                    continue;
                };
                let Some(callee) = module
                    .tables
                    .method_defs
                    .get((token.rid() as usize).wrapping_sub(1))
                    .and_then(|method| read_body(&module.code, method.body_offset).ok())
                else {
                    continue;
                };
                let params = callee.param_count as usize;
                for arg in 0..params {
                    let any_arg = producer_of(module, instrs, i, params - 1 - arg)
                        .is_some_and(|p| pushes_any(module, body, instrs, p));
                    let want = callee.local_kinds.get(arg).map(|&k| JitKind::from_byte(k));
                    if any_arg && want != Some(JitKind::Other) {
                        out.push(format!(
                            "an any value passed to a typed parameter at {here:#06x}"
                        ));
                        break;
                    }
                }
            }
            Opcode::StoreLocal => {
                let Operand::Local(slot) = instr.operand else {
                    continue;
                };
                let local_is_any = body
                    .local_kinds
                    .get(slot as usize)
                    .is_some_and(|&k| JitKind::from_byte(k) == JitKind::Other);
                let value_is_any = producer_of(module, instrs, i, 0)
                    .is_some_and(|p| pushes_any(module, body, instrs, p));
                if value_is_any && !local_is_any {
                    out.push(format!("an any value stored into a typed local at {here:#06x}"));
                }
            }
            Opcode::Ret => {
                let value_is_any = producer_of(module, instrs, i, 0)
                    .is_some_and(|p| pushes_any(module, body, instrs, p));
                let returns_any = body.returns_value
                    && JitKind::from_byte(body.return_kind) == JitKind::Other;
                if value_is_any && !returns_any {
                    out.push(format!("an any value returned as a typed value at {here:#06x}"));
                }
            }
            // An element access takes an array and an index, never an `any`.
            Opcode::LoadArray | Opcode::StoreArray | Opcode::ArrayPush => {
                let value_slots = usize::from(matches!(instr.opcode, Opcode::StoreArray | Opcode::ArrayPush));
                let operands = match instr.opcode {
                    Opcode::LoadArray => 2,
                    Opcode::StoreArray => 3,
                    _ => 2,
                };
                for depth in value_slots..operands {
                    if producer_of(module, instrs, i, depth)
                        .is_some_and(|p| pushes_any(module, body, instrs, p))
                    {
                        out.push(format!(
                            "an any used as an array or index operand at {here:#06x}"
                        ));
                        break;
                    }
                }
            }
            // A builtin other than `Map.get` / `clear` takes typed operands.
            Opcode::CallBuiltin => {
                let Operand::Imm32(id) = instr.operand else {
                    continue;
                };
                let shape = hand_lowering_of(id as u32);
                if matches!(
                    shape,
                    Some(HandLowering::ArrayIteratorDone | HandLowering::ArrayIteratorNext)
                ) {
                    if !producer_of(module, instrs, i, 0)
                        .is_some_and(|p| is_array_iterator_local(body, instrs, &instrs[p]))
                    {
                        out.push(format!(
                            "an array iterator operand that is not a local written only by arrayIteratorNew at {here:#06x}"
                        ));
                    }
                    continue;
                }
                if matches!(
                    shape,
                    Some(HandLowering::MapGet | HandLowering::MapClear | HandLowering::SetClear)
                ) {
                    continue;
                }
                // `looseEquals` has an inline form for exactly one shape: an
                // operand compared against a literal `null` or `undefined`,
                // which `emit_loose_equals_nullish` answers with two tag tests.
                // Every other operand pair needs the interpreter bridge, and
                // this builtin has no bridged lowering, so admitting it
                // unconditionally made whole-method translation fail with "a
                // builtin without a specialised lowering needs the interpreter
                // bridge" (caught by `equivalence_optional_chain`). The shape
                // is checked here, as the `numberCoerceStrict` arm checks its
                // own, so eligibility and the translator agree.
                if shape == Some(HandLowering::LooseEquals) {
                    let literal_nullish = |operand: usize| {
                        producer_of(module, instrs, i, operand).is_some_and(|p| {
                            let producer = &instrs[p];
                            matches!(producer.opcode, Opcode::ConstUndef)
                                || (producer.opcode == Opcode::ConstNull
                                    && zun_il::NullKind::from_imm(match producer.operand {
                                        Operand::Imm32(imm) => imm,
                                        _ => -1,
                                    }) == Some(zun_il::NullKind::Any))
                        })
                    };
                    if literal_nullish(0) || literal_nullish(1) {
                        continue;
                    }
                    out.push(format!(
                        "looseEquals of two operands, neither a literal null or undefined at {here:#06x}"
                    ));
                    continue;
                }
                // `numberCoerceStrict` is lowered as the identity it is on one
                // shape only: a `box.any` of a value this region produces as an
                // exact `f64`, which is what `translate::any::op_box_any` records
                // in `any_boxed`. ToNumber of anything else is a string parse, a
                // `valueOf` call or a TypeError, so the region stays on Tier 0 and
                // the native runs — see `emit_number_coerce_strict` for why an
                // `f64` slot is a float register in Tier 1 and need not be in
                // Tier 0.
                if shape == Some(HandLowering::NumberCoerceStrict) {
                    // Where a deopt exit exists — a loop region — the tag does
                    // not have to be known statically: `emit_number_coerce_strict`
                    // guards on `AnyTag::Float` and leaves for Tier 0 otherwise,
                    // which is where the string parse, the `valueOf` call and the
                    // BigInt/Symbol TypeError live. Whole-method translation has
                    // nowhere to deopt to, so there the boxed-f64 shape is still
                    // the only one with a lowering.
                    if relational_deopt {
                        continue;
                    }
                    let boxed_f64 = producer_of(module, instrs, i, 0).is_some_and(|p| {
                        instrs[p].opcode == Opcode::BoxAny
                            && producer_of(module, instrs, p, 0)
                                .is_some_and(|q| produces_f64(module, body, instrs, q))
                    });
                    if !boxed_f64 {
                        out.push(format!(
                            "numberCoerceStrict of an operand that is not a boxed f64 at {here:#06x}"
                        ));
                    }
                    continue;
                }
                if is_bridged_builtin(instr) {
                    // The result is an `any` whatever the native declares, so it
                    // must meet a consumer that takes one. The producer walk behind
                    // the other forms checks cannot follow a value across a join or a
                    // `dup`, so only an immediate, understood consumer is admitted;
                    // anything else would reach the translator as an `any` meeting a
                    // typed slot and fail there, after eligibility said yes.
                    // An assignment used as a statement is `dup; stloc any-local; pop`.
                    let assigned_then_dropped = instrs
                        .get(i + 1)
                        .is_some_and(|next| next.opcode == Opcode::Dup)
                        && matches!(
                            (instrs.get(i + 2), instrs.get(i + 3)),
                            (Some(store), Some(pop))
                                if store.opcode == Opcode::StoreLocal
                                    && pop.opcode == Opcode::Pop
                                    && matches!(store.operand, Operand::Local(slot)
                                        if body.local_kinds.get(slot as usize)
                                            .is_some_and(|&k| JitKind::from_byte(k) == JitKind::Other))
                        );
                    let consumer_ok = instrs.get(i + 1).is_some_and(|next| {
                        matches!(
                            next.opcode,
                            Opcode::Pop
                                | Opcode::StoreLocal
                                | Opcode::UnboxAny
                                | Opcode::CastClass
                                | Opcode::BranchTrue
                                | Opcode::BranchFalse
                                | Opcode::Ret
                                | Opcode::StoreDynamic
                                | Opcode::LoadDynamic
                                | Opcode::CallBuiltin
                                | Opcode::Call
                                | Opcode::CallVirt
                                | Opcode::ArrayPush
                                | Opcode::CmpEq
                                | Opcode::CmpNe
                                | Opcode::BoxAny
                        ) || (
                            // `x != y` desugars to `call.builtin looseEquals;
                            // const.false; cmp.eq`, so the instruction right
                            // after the call pushes the constant and the real
                            // consumer is the compare behind it. Admitted only
                            // in exactly that sequence: allowing `ConstFalse`
                            // and `ConstTrue` as consumers in general let
                            // through results whose true consumer is not fine,
                            // and `equivalence_builtin_bridge` caught it as
                            // "ret: an any value meets a typed return".
                            matches!(next.opcode, Opcode::ConstFalse | Opcode::ConstTrue)
                                && instrs.get(i + 2).is_some_and(|after| {
                                    matches!(after.opcode, Opcode::CmpEq | Opcode::CmpNe)
                                })
                        )
                    });
                    if !consumer_ok && !assigned_then_dropped {
                        out.push(format!(
                            "a bridged builtin result without a lowered consumer ({:?}) at {here:#06x}",
                            instrs.get(i + 1).map(|next| next.opcode)
                        ));
                        continue;
                    }
                    // The generic bridge boxes every operand, so an `any` is fine;
                    // a function value has no `Any` representation (it is refused
                    // at the call site), so decline it here and keep the loop on Tier 0.
                    for depth in 0..zun_natives::param_count(id as u32) {
                        if producer_of(module, instrs, i, depth)
                            .is_some_and(|p| pushes_function(module, body, &instrs[p]))
                        {
                            out.push(format!(
                                "a function value passed to a bridged builtin at {here:#06x}"
                            ));
                            break;
                        }
                    }
                    continue;
                }
                let Some((_, arg_count, _, _, _)) = crate::translate::builtins_table::builtin_desc(
                    zun_natives::by_id(id as u32).map(|f| f.name),
                ) else {
                    continue;
                };
                for depth in 0..arg_count {
                    if producer_of(module, instrs, i, depth)
                        .is_some_and(|p| pushes_any(module, body, instrs, p))
                    {
                        out.push(format!("a builtin takes an any operand at {here:#06x}"));
                        break;
                    }
                }
            }
            // `stfld` of an **`any` field** takes an `any` value: the lowering
            // stores it through `zun_jit_store_any_field` rather than into the
            // object's slot, so the carrier is what it wants. The receiver is
            // still a reference, which `require_reference_receiver` enforces in
            // the translator and which depth 1 checks here. A typed field keeps
            // the generic rule below, where an `any` value has no lowering.
            Opcode::StoreField
                if matches!(instr.operand, Operand::Token(t) if field_is_any(module, t.rid())) =>
            {
                if producer_of(module, instrs, i, 1)
                    .is_some_and(|p| pushes_any(module, body, instrs, p))
                {
                    out.push(format!(
                        "StoreField of an any field on an any receiver at {here:#06x}"
                    ));
                }
            }
            // `newobj` of a class with an `any` field, for the same reason: each
            // `any` initializer is stored to the side table after the
            // allocation. An initializer for a typed field must still not be an
            // `any`, so the fields are checked one by one against their own
            // kind rather than the opcode being admitted wholesale.
            Opcode::NewObj
                if matches!(instr.operand, Operand::Token(t)
                    if module.tables.type_defs.get(t.rid() as usize - 1).is_some_and(|ty| {
                        (ty.field_start..ty.field_end).any(|r| field_is_any(module, r))
                    })) =>
            {
                let Operand::Token(token) = instr.operand else {
                    continue;
                };
                let Some(ty) = module.tables.type_defs.get(token.rid() as usize - 1) else {
                    continue;
                };
                let count = (ty.field_end - ty.field_start) as usize;
                for (position, field_rid) in (ty.field_start..ty.field_end).enumerate() {
                    // The last field was pushed last, so it is at depth 0.
                    let depth = count - 1 - position;
                    let initializer_is_any = producer_of(module, instrs, i, depth)
                        .is_some_and(|p| pushes_any(module, body, instrs, p));
                    if initializer_is_any && !field_is_any(module, field_rid) {
                        out.push(format!(
                            "NewObj with an any initializer for a typed field at {here:#06x}"
                        ));
                        break;
                    }
                }
            }
            op if !any_aware(op) => {
                // Every other operator reads its operands as numbers or references.
                if let zun_il::StackEffect::Fixed { pops, .. } = op.stack_effect() {
                    for depth in 0..pops as usize {
                        if producer_of(module, instrs, i, depth)
                            .is_some_and(|p| pushes_any(module, body, instrs, p))
                        {
                            out.push(format!("{op:?} on an any operand at {here:#06x}"));
                            break;
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

fn kind_name(byte: u8) -> String {
    match JitKind::from_byte(byte) {
        JitKind::Other => format!("Other(byte {byte})"),
        k => format!("{k:?}"),
    }
}

/// The first instruction `opcode_supported` refuses, formatted for a report.
fn first_unsupported(instrs: &[zun_il::Instruction]) -> Option<String> {
    let i = instrs.iter().find(|i| !opcode_supported(i.opcode, i))?;
    Some(match (i.opcode, &i.operand) {
        (Opcode::CallBuiltin, Operand::Imm32(id)) => format!(
            "builtin {}",
            zun_natives::by_id(*id as u32)
                .map(|f| f.name.to_string())
                .unwrap_or_else(|| format!("#{id}"))
        ),
        (op, _) => format!("opcode {op:?}"),
    })
}

/// How a method's call reaches a callee, for the call-graph fixpoint.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum CalleeKind {
    /// A direct `Call`: an ineligible callee is bridged to the interpreter.
    Direct,
    /// The static callee of a `CallVirt`. Like the other implementations it may stay
    /// uncompiled: the slots of the types that resolve to it are then null, and the call
    /// site's cold path runs it on the interpreter (which shares the program's scheduler,
    /// so what it queues joins the program's own event loop).
    VirtualStatic,
    /// Another method of the same name, which the `CallVirt` may dispatch to. It may stay
    /// uncompiled: its slot is null and the call site dispatches a null slot through the
    /// interpreter.
    VirtualOther,
}

fn analyze(
    module: &Module,
    allow_const_str: bool,
    bridge_available: bool,
    aot_literals: bool,
    excluded: &HashSet<u32>,
) -> Analysis {
    let mut methods_by_name: HashMap<_, Vec<u32>> = HashMap::new();
    for (index, method) in module.tables.method_defs.iter().enumerate() {
        methods_by_name
            .entry(method.name)
            .or_default()
            .push(index as u32 + 1);
    }
    // Method rids owned by the `String` type, precomputed once. The CallVirt
    // non-override check only needs to know whether a method belongs to String,
    // which previously meant scanning every type_def for every CallVirt
    // instruction (O(instructions * type_defs)).
    let string_method_rids: HashSet<u32> = module
        .tables
        .type_defs
        .iter()
        .filter(|ty| module.strings.get(ty.name) == "String")
        .flat_map(|ty| ty.method_start..ty.method_end)
        .collect();
    // Callees per candidate, tagged with how the call reaches them (`CalleeKind`).
    let mut candidate: HashMap<u32, Vec<(u32, CalleeKind)>> = HashMap::new();
    let mut rejected: HashMap<u32, String> = HashMap::new();
    for (i, method) in module.tables.method_defs.iter().enumerate() {
        let rid = i as u32 + 1;
        if method.body_offset == u32::MAX {
            continue;
        }
        if excluded.contains(&rid) {
            rejected.insert(
                rid,
                "held on Tier 0 by the caller (excluded from Tier 1)".into(),
            );
            continue;
        }
        match method_candidate(
            module,
            method.body_offset,
            allow_const_str,
            bridge_available,
            aot_literals,
            &methods_by_name,
            &string_method_rids,
        ) {
            Ok(callees) => {
                candidate.insert(rid, callees);
            }
            Err(why) => {
                rejected.insert(rid, why);
            }
        }
    }

    // A thrown value that is not an object has no address, so it cannot travel the
    // pending-exception channel a compiled handler reads: it reaches the interpreter
    // as a fault no compiled `catch` claims. A compiled method whose protected region
    // calls something that can surface such a throw would therefore skip its own
    // `catch`, so it stays on Tier 0. Dropping a method makes it a bridged callee of
    // its callers, so this shares the call-graph fixpoint below.
    let exposure: HashMap<u32, RegionExposure> = if bridge_available {
        candidate
            .keys()
            .filter_map(|&rid| {
                let method = module.tables.method_defs.get(rid as usize - 1)?;
                Some((
                    rid,
                    region_exposure(module, method.body_offset, &methods_by_name),
                ))
            })
            .collect()
    } else {
        HashMap::new()
    };
    let mut eligible: HashSet<u32> = candidate.keys().copied().collect();
    loop {
        let prev = eligible.clone();
        // A callee must be eligible, OR (with a bridge) ineligible but provably
        // non-throwing — then the call is routed to the interpreter.
        eligible.retain(|rid| {
            candidate[rid].iter().all(|&(c, kind)| {
                if prev.contains(&c) {
                    return true;
                }
                // A direct `Call` to an ineligible method is bridged. With the
                // exceptional-return channel, such a callee may be bridged whether
                // or not it can throw — a throw propagates out via the pending
                // slot — as long as its signature is marshalable by the
                // packed-value ABI.
                //
                // A `CallVirt` does not need any implementation compiled, its static
                // callee included (virtual slots are assigned by name across the whole
                // module, so an unrelated class's uncompilable `step` would otherwise keep
                // every `step` caller on Tier 0). With a bridge, such a method's vtable
                // slot stays null and the call site dispatches a null slot through the
                // interpreter, with the static callee's signature.
                match kind {
                    CalleeKind::Direct => bridge_available && bridge_marshalable(module, c),
                    CalleeKind::VirtualStatic => bridge_available && bridge_marshalable(module, c),
                    CalleeKind::VirtualOther => bridge_available,
                }
            })
        });
        let clean = object_only_throwers(&eligible, &candidate);
        eligible.retain(|rid| {
            let Some(found) = exposure.get(rid) else {
                return true;
            };
            let ok = !found.opaque && found.callees.iter().all(|c| clean.contains(c));
            if !ok {
                rejected.insert(
                    *rid,
                    "protected region calls a callee that may throw a non-object".into(),
                );
            }
            ok
        });
        if eligible.len() == prev.len() {
            break;
        }
    }
    // Locally-fine methods dropped by the fixpoint: name the blocking callee.
    for (rid, callees) in &candidate {
        if eligible.contains(rid) {
            continue;
        }
        let blocker = callees.iter().find(|&&(c, kind)| {
            !eligible.contains(&c)
                && match kind {
                    CalleeKind::Direct => !(bridge_available && bridge_marshalable(module, c)),
                    CalleeKind::VirtualStatic => !(bridge_available && bridge_marshalable(module, c)),
                    CalleeKind::VirtualOther => !bridge_available,
                }
        });
        let why = match blocker {
            Some(&(c, _)) => {
                let name = module
                    .tables
                    .method_defs
                    .get(c as usize - 1)
                    .map(|m| module.strings.get(m.name).to_string())
                    .unwrap_or_default();
                let root = rejected
                    .get(&c)
                    .cloned()
                    .unwrap_or_else(|| "callee chain".into());
                format!("callee {name}: {root}")
            }
            None => "callee chain".into(),
        };
        rejected.entry(*rid).or_insert(why);
    }
    Analysis {
        eligible,
        rejected,
    }
}


/// The rule a relocatable (AOT) image keeps for string literals: a literal only
/// beside the short list of opcodes whose handles the earlier, append-only table
/// could carry safely. The in-process JIT dropped it when the string table became
/// collectable (its roots are audited); an AOT image runs no interpreter and its
/// runtime entry is outside that audit, so it stays as it was.
fn aot_literal_mix_rejection(instrs: &[zun_il::Instruction]) -> Option<String> {
    if !instrs.iter().any(|i| i.opcode == Opcode::ConstStr) {
        return None;
    }
    let extended_literal_path = instrs.iter().all(|i| {
        matches!(
            i.opcode,
            Opcode::Nop
                | Opcode::ConstStr
                | Opcode::NewObj
                | Opcode::LoadLocal
                | Opcode::StoreLocal
                | Opcode::LoadField
                | Opcode::StoreField
                | Opcode::Concat
                | Opcode::LoadStatic
                | Opcode::StoreStatic
                | Opcode::Pop
                | Opcode::Ret
        )
    }) && !instrs.iter().any(|i| i.opcode == Opcode::CallVirt);
    let direct_literal_callvirt = instrs.iter().all(|i| {
        matches!(
            i.opcode,
            Opcode::Nop | Opcode::ConstStr | Opcode::CallVirt | Opcode::Ret
        )
    }) && instrs
        .iter()
        .filter(|i| i.opcode == Opcode::CallVirt)
        .count()
        == 1;
    let relocatable_literal_only = instrs
        .iter()
        .all(|i| matches!(i.opcode, Opcode::Nop | Opcode::ConstStr | Opcode::Ret));
    if extended_literal_path || direct_literal_callvirt || relocatable_literal_only {
        None
    } else {
        Some("ConstStr literal mixed with an opcode outside the literal allowlist (AOT)".into())
    }
}

/// Local (per-method) eligibility: `Ok` with the method's callees, or `Err`
/// with the first reason it cannot be compiled. Call-graph effects are applied
/// by the caller.
fn method_candidate(
    module: &Module,
    body_offset: u32,
    allow_const_str: bool,
    bridge_available: bool,
    aot_literals: bool,
    methods_by_name: &HashMap<zun_metadata::StringIndex, Vec<u32>>,
    string_method_rids: &HashSet<u32>,
) -> Result<Vec<(u32, CalleeKind)>, String> {
    let Ok(body) = read_body(&module.code, body_offset) else {
        return Err("unreadable body".into());
    };
    // Return and every local must be a representable JIT type.
    if !kind_supported(body.return_kind) && body.returns_value {
        return Err(format!("return kind {}", kind_name(body.return_kind)));
    }
    let Ok(instrs) = decode_all(body.code) else {
        return Err("undecodable body".into());
    };
    // Exception regions are supported only for the same-frame slice the typed
    // JIT can lower (an explicit `throw` routed to a catch-all handler in this
    // frame, with no call-type op in the protected region). A cross-frame
    // throw — one unwound out of a callee — still needs the deferred Cranelift
    // unwinding bridge, so such methods stay on Tier 0.
    // A `throw` needs the same gate with no handler at all: it leaves the frame through
    // the pending-exception channel, which only exists with the bridge.
    if (!body.handlers.is_empty() || instrs.iter().any(|i| i.opcode == Opcode::Throw))
        && !exception_regions_jit_safe(module, &body, &instrs, bridge_available)
    {
        return Err(match pending_channel_rejection(&body, &instrs) {
            Some(why) if bridge_available => format!("exception region shape: {why}"),
            _ => "exception region shape (try/catch/finally)".into(),
        });
    }
    if !body.local_kinds.iter().all(|&k| kind_supported(k)) {
        let bad = body
            .local_kinds
            .iter()
            .position(|&k| !kind_supported(k))
            .map(|p| {
                let which = if p < body.param_count as usize {
                    "param"
                } else {
                    "local"
                };
                format!("{which} kind {}", kind_name(body.local_kinds[p]))
            })
            .unwrap_or_default();
        return Err(bad);
    }
    if !kind_supported(body.return_kind) && body.returns_value {
        return Err(format!("return kind {}", kind_name(body.return_kind)));
    }
    // A literal is interned on every execution of `const.str` and the resulting
    // handle lives in the compiled frame like any other string. That used to be
    // a leak (the string table never freed), so a literal was admitted only
    // beside a short allowlist of opcodes. The table is now swept (`zun_gc`
    // string sweep: heap edges, parked interpreter frames, the native stack), so
    // a literal is as safe as any other string and the allowlist is gone. What
    // stays declined is the relocatable/AOT path, whose roots the sweep audit
    // does not cover.
    if !allow_const_str && instrs.iter().any(|i| i.opcode == Opcode::ConstStr) {
        return Err("ConstStr literal in AOT mode".into());
    }
    if aot_literals {
        if let Some(why) = aot_literal_mix_rejection(&instrs) {
            return Err(why);
        }
    }
    if !bridge_available
        && instrs
            .iter()
            .any(|i| matches!(i.opcode, Opcode::LoadDynamic | Opcode::StoreDynamic))
    {
        return Err("dynamic member access without a bridge".into());
    }
    if !bridge_available && instrs.iter().any(is_bridged_builtin) {
        return Err("builtin without a specialised lowering needs the bridge".into());
    }
    if let Some(i) = instrs.iter().find(|i| requires_exception_bridge(i.opcode, bridge_available)) {
        return Err(format!("opcode {:?} needs the exception bridge", i.opcode));
    }
    if instrs.iter().any(allocation_builtin)
        && JitKind::from_byte(body.return_kind) != JitKind::Object
    {
        return Err("allocation builtin in a method not returning Object".into());
    }
    if let Some(why) = first_unsupported(&instrs) {
        return Err(why);
    }
    if let Some(why) = unbox_any_use_rejection(&instrs, 0..usize::MAX, false) {
        return Err(why);
    }
    if let Some(why) = typed_element_get_rejection(&instrs, 0..usize::MAX) {
        return Err(why);
    }
    if let Some(why) = any_operand_forms_rejection(module, &body, &instrs, 0..usize::MAX, false) {
        return Err(why);
    }
    // Function values in the typed JIT are carried as a one-word method rid
    // (`LoadFunction` → rid, `CallIndirect` dispatches it through the bridge).
    // That is sound only for a *concrete, closure-free* function value, so a
    // method is refused if it could place a closure or bound function into a
    // Function slot: a function-typed parameter (the caller could pass one),
    // or a call that returns a function (the callee could). Dynamic function
    // types map to `Other` (so a Function-typed local/param here is always
    // concrete).
    //
    // `MakeClosure` *is* now lowered, and a closure it makes stays inside this
    // method: its environment rides beside the operand-stack entry and beside a
    // `Function` local (`translate/closures.rs`), neither of which crosses a
    // method boundary. Returning it would, and a return value is one word, so a
    // method that both makes a closure and returns a function value is refused.
    // Each `CallIndirect` must target a concrete (rid != 0), marshalable
    // signature — a dynamic rid-0 indirect call stays on Tier 0. All of this
    // needs the bridge for dispatch.
    let function_byte = JitKind::Function.to_byte();
    let uses_function_value = body.local_kinds.contains(&function_byte)
        || instrs
            .iter()
            .any(|i| {
                matches!(
                    i.opcode,
                    Opcode::LoadFunction | Opcode::MakeClosure | Opcode::CallIndirect
                )
            });
    if uses_function_value && !bridge_available {
        return Err("function value without a bridge".into());
    }
    if instrs.iter().any(|i| i.opcode == Opcode::MakeClosure) {
        if body.returns_value && JitKind::from_byte(body.return_kind) == JitKind::Function {
            return Err("a method that makes a closure cannot return a function value".into());
        }
        // A field or static slot holds one word, so storing a closure into one
        // would drop its environment and leave a function value that calls the
        // method with no captures. The operand stack and `Function` locals are
        // the only places the environment is carried (`translate/closures.rs`).
        let stores_a_function_slot = instrs.iter().any(|i| match (i.opcode, i.operand) {
            (Opcode::StoreField | Opcode::StoreStatic, Operand::Token(token)) => module
                .tables
                .field_defs
                .get((token.rid() as usize).wrapping_sub(1))
                .is_some_and(|field| field.kind == function_byte),
            _ => false,
        });
        if stores_a_function_slot {
            return Err("a closure stored into a function-typed field or static".into());
        }
    }
    if uses_function_value && body.local_kinds[..body.param_count as usize].contains(&function_byte)
    {
        return Err("function-typed parameter".into());
    }
    if uses_function_value
        && !instrs.iter().all(|i| match (i.opcode, i.operand) {
            (Opcode::CallIndirect, Operand::Token(t)) => {
                t.rid() != 0
                    && bridge_marshalable(module, t.rid())
                    && !call_returns_function(module, t.rid(), function_byte)
            }
            (Opcode::Call | Opcode::CallVirt, Operand::Token(t)) => {
                !call_returns_function(module, t.rid(), function_byte)
            }
            _ => true,
        })
    {
        return Err("function value: dynamic indirect call or call returning a function".into());
    }
    // `LoadArray` and `ArrayPop` carry no element type in the IL: the translator
    // picks the helper (f64, u64, i32, bool, object, or an `any` carrier) from the
    // method's *return* kind, so a method that returns nothing, or a kind the
    // shape predicates below do not vouch for, would read the elements with the
    // wrong ABI. These two rules are therefore about the element ABI and keep
    // their return-kind dependence until the IL types the element.
    if instrs.iter().any(|i| i.opcode == Opcode::LoadArray)
        && (!body.returns_value
            || (JitKind::from_byte(body.return_kind) != JitKind::Num(zun_il::NumKind::F64)
                && !object_array_access_only(&instrs, &body)
                && !object_array_stack_only(&instrs, &body)
                && !scalar_bool_array_access_only(&instrs, &body)
                && !scalar_u64_array_access_only(&instrs, &body)
                && !scalar_i64_array_access_only(&instrs, &body)
                && !scalar_i32_array_access_only(&instrs, &body)
                && !scalar_narrow_array_access_only(&instrs, &body)
                && !any_array_return_only(&instrs, &body)))
    {
        return Err("LoadArray shape (element ABI follows the return kind)".into());
    }
    // `StoreArray` and `NewArray` have no such dependence and so no rule here.
    // A store picks its helper from the kind of the *value* on the stack (f64,
    // u64/i64, i32 and the narrow ints, bool, object, or an `any` carrier), and a
    // value kind the helpers cannot take makes `translate_body` refuse the method
    // (cached, interpreted), which is the second tier of the usual two-tier "no".
    // A new array is a stack-mapped managed reference whatever the method returns;
    // what is done to it is judged by the rules for its consumers. The old rule
    // keyed both on the return kind (a `void` method with any store, or a method
    // returning a non-f64 scalar that builds a local array, never compiled).
    if instrs.iter().any(|i| i.opcode == Opcode::ArrayPop)
        && (!body.returns_value
            || (JitKind::from_byte(body.return_kind) != JitKind::Num(zun_il::NumKind::F64)
                && JitKind::from_byte(body.return_kind) != JitKind::Num(zun_il::NumKind::U64)
                && JitKind::from_byte(body.return_kind) != JitKind::Bool
                && !scalar_i32_array_access_only(&instrs, &body)
                && !scalar_narrow_array_access_only(&instrs, &body)
                && !scalar_bool_array_access_only(&instrs, &body)
                && !object_array_stack_only(&instrs, &body)))
    {
        return Err("ArrayPop shape (array kind / return kind)".into());
    }
    // Reject methods whose field/newobj operands touch non-JIT types.
    if let Some(i) = instrs.iter().find(|i| !instr_fields_ok(module, i, bridge_available, false)) {
        return Err(format!(
            "field kind of {:?} {}",
            i.opcode,
            field_kind_detail(module, i)
        ));
    }
    if instrs
        .iter()
        .any(|i| !callvirt_is_non_overridden(module, i, string_method_rids))
    {
        return Err("overridden virtual call".into());
    }
    let mut callees = Vec::new();
    for instr in &instrs {
        if !matches!(instr.opcode, Opcode::Call | Opcode::CallVirt) {
            continue;
        }
        let Operand::Token(token) = instr.operand else {
            continue;
        };
        if instr.opcode == Opcode::CallVirt {
            let Some(method) = module.tables.method_defs.get(token.rid() as usize - 1) else {
                continue;
            };
            callees.extend(
                methods_by_name
                    .get(&method.name)
                    .into_iter()
                    .flatten()
                    .copied()
                    .filter(|rid| {
                        module.tables.method_defs[*rid as usize - 1].body_offset != u32::MAX
                    })
                    .map(|rid| (rid, CalleeKind::VirtualOther)),
            );
            // The static callee is the one whose signature the cold path marshals, and
            // the one the vtables of the receivers it is meant for hold: it is required
            // (listed again, as such, next to the same-named methods it shares a slot with).
            if method.body_offset != u32::MAX {
                callees.push((token.rid(), CalleeKind::VirtualStatic));
            }
        } else {
            callees.push((token.rid(), CalleeKind::Direct));
        }
    }
    Ok(callees)
}

/// What a method's protected regions can reach: the direct and virtual callees of
/// every call inside one, and whether one holds a call whose target is unknown
/// (`CallIndirect`), which can surface any thrown value.
struct RegionExposure {
    callees: Vec<u32>,
    opaque: bool,
}

fn region_exposure(
    module: &Module,
    body_offset: u32,
    methods_by_name: &HashMap<zun_metadata::StringIndex, Vec<u32>>,
) -> RegionExposure {
    let mut found = RegionExposure {
        callees: Vec::new(),
        opaque: false,
    };
    let Ok(body) = read_body(&module.code, body_offset) else {
        return found;
    };
    if body.handlers.is_empty() {
        return found;
    }
    let Ok(instrs) = decode_all(body.code) else {
        return found;
    };
    let mut offset = 0usize;
    for instr in &instrs {
        let in_try = body
            .handlers
            .iter()
            .any(|h| (h.try_start as usize) <= offset && offset < h.try_end as usize);
        offset += instr.encoded_len();
        if !in_try {
            continue;
        }
        match (instr.opcode, instr.operand) {
            (Opcode::CallIndirect, _) => found.opaque = true,
            (Opcode::Call, Operand::Token(token)) => found.callees.push(token.rid()),
            (Opcode::CallVirt, Operand::Token(token)) => {
                if let Some(method) = module.tables.method_defs.get(token.rid() as usize - 1) {
                    found.callees.extend(
                        methods_by_name
                            .get(&method.name)
                            .into_iter()
                            .flatten()
                            .copied(),
                    );
                }
            }
            _ => {}
        }
    }
    found
}

/// The eligible methods that can only throw an object: they and everything they call
/// are eligible, so no bridged (interpreted) frame, which may throw any value, sits
/// below them. The greatest fixpoint, so a recursive cycle of such methods stays in.
fn object_only_throwers(
    eligible: &HashSet<u32>,
    candidate: &HashMap<u32, Vec<(u32, CalleeKind)>>,
) -> HashSet<u32> {
    let mut clean = eligible.clone();
    loop {
        let before = clean.len();
        let snapshot = clean.clone();
        clean.retain(|rid| {
            candidate
                .get(rid)
                .is_none_or(|callees| callees.iter().all(|(c, _)| snapshot.contains(c)))
        });
        if clean.len() == before {
            return clean;
        }
    }
}

/// The offending field's declared kind, for `instr_fields_ok` rejections.
fn field_kind_detail(module: &Module, instr: &zun_il::Instruction) -> String {
    let kind_of = |rid: u32| {
        module
            .tables
            .field_defs
            .get(rid as usize - 1)
            .map(|f| kind_name(f.kind))
            .unwrap_or_default()
    };
    match (instr.opcode, instr.operand) {
        (Opcode::NewObj, Operand::Token(t)) => module
            .tables
            .type_defs
            .get(t.rid() as usize - 1)
            .and_then(|ty| (ty.field_start..ty.field_end).find(|&r| !field_jit_ok(module, r)))
            .map(|r| format!("(a field of the class: {})", kind_of(r)))
            .unwrap_or_default(),
        (_, Operand::Token(t)) => format!("({})", kind_of(t.rid())),
        _ => String::new(),
    }
}


/// Every independent local blocker of a method, not just the first. The
/// first-reason report in `method_rejections` is order-sensitive (a method with
/// an `any` parameter never reaches the opcode check), so a census also needs
/// this view to rank blockers by how many methods each one touches. Built from
/// the same predicates (`opcode_supported`, `kind_supported`, `instr_fields_ok`).
pub fn method_blockers(module: &Module, method_rid: u32) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let Some(method) = module.tables.method_defs.get(method_rid as usize - 1) else {
        return out;
    };
    let Ok(body) = read_body(&module.code, method.body_offset) else {
        return out;
    };
    let Ok(instrs) = decode_all(body.code) else {
        return out;
    };
     if !body.handlers.is_empty() {
        out.push("has exception region".into());
    }
    for i in &instrs {
        let why = if requires_exception_bridge(i.opcode, true) {
            Some(format!("opcode {:?} needs the exception bridge", i.opcode))
        } else if !opcode_supported(i.opcode, i) {
            first_unsupported(std::slice::from_ref(i))
        } else if !instr_fields_ok(module, i, true, false) {
            Some(format!("field kind of {:?}", i.opcode))
        } else {
            None
        };
        if let Some(why) = why {
            if !out.contains(&why) {
                out.push(why);
            }
        }
    }
    if let Some(why) = unbox_any_use_rejection(&instrs, 0..usize::MAX, false) {
        let why = why.split(" at ").next().unwrap_or(&why).to_string();
        if !out.contains(&why) {
            out.push(why);
        }
    }
    if let Some(why) = typed_element_get_rejection(&instrs, 0..usize::MAX) {
        // Without the offset, so the census groups methods by the form.
        let why = why.split(" at ").next().unwrap_or(&why).to_string();
        if !out.contains(&why) {
            out.push(why);
        }
    }
    if let Some(why) = any_operand_forms_rejection(module, &body, &instrs, 0..usize::MAX, false) {
        // Without the offset, so the census groups methods by the form.
        let why = why.split(" at ").next().unwrap_or(&why).to_string();
        if !out.contains(&why) {
            out.push(why);
        }
    }
    out
}

#[cfg(test)]
mod invariant_tests {
    use super::*;
    use zun_il::{Instruction, Opcode, Operand};

    /// The names `eligible.rs` used to hold in `math_builtin`, verbatim as of
    /// `797b5788`. This list is frozen on purpose: it is the transcription gate
    /// for moving the "cannot raise" judgement into `zun_natives::Effects`.
    /// Moving a native in or out of it is a *new judgement about that native*
    /// and does not belong in that move; change it only in a commit that argues
    /// the reclassification.
    const LEGACY_MATH_BUILTINS: &[&str] = &[
        "abs",
        "sqrt",
        "cbrtNumber",
        "min",
        "max",
        "sqrtNumber",
        "minNumber",
        "maxNumber",
        "floor",
        "ceil",
        "round",
        "truncNumber",
        "floorNumber",
        "ceilNumber",
        "roundNumber",
        "powNumber",
        "sinNumber",
        "cosNumber",
        "expNumber",
        "logNumber",
        "log10Number",
        "log2Number",
        "expm1Number",
        "log1pNumber",
        "sinhNumber",
        "coshNumber",
        "tanhNumber",
        "tanNumber",
        "atan2Number",
        "hypotNumber",
        "signNumber",
        "isFinite",
        "isNaN",
        "isNegativeZero",
        "isSafeInteger",
        "asinhNumber",
        "acoshNumber",
        "atanhNumber",
    ];

    /// The names `eligible.rs` used to hold in `allocation_builtin`, verbatim as
    /// of `797b5788`. Frozen for the same reason as `LEGACY_MATH_BUILTINS`.
    const LEGACY_ALLOCATION_BUILTINS: &[&str] = &["mapNew", "setNew"];

    /// Every native in the registry, in dispatch-id order.
    fn all_natives() -> Vec<&'static zun_natives::NativeFn> {
        (0u32..)
            .map_while(zun_natives::by_id)
            .collect::<Vec<_>>()
    }

    /// The set of natives declared unable to raise must be exactly the old
    /// hand-written `math_builtin` list.
    ///
    /// A machine check, not care: the move touched 660 table rows. A slip
    /// towards "cannot raise" is an unsignalled throw inside a `try` (unsafe);
    /// a slip the other way is lost compilation (safe, but silent). Both fail
    /// here.
    #[test]
    fn the_cannot_raise_set_is_exactly_the_old_math_list() {
        let mut declared: Vec<&str> = all_natives()
            .iter()
            .filter(|f| !f.effects.can_raise)
            .map(|f| f.name)
            .collect();
        declared.sort_unstable();
        declared.dedup();
        let mut expected: Vec<&str> = LEGACY_MATH_BUILTINS.to_vec();
        expected.sort_unstable();
        assert_eq!(declared, expected);
        // Every name in the old list must still name a native, or the set
        // comparison above could pass by both sides missing it.
        for name in LEGACY_MATH_BUILTINS {
            assert!(
                all_natives().iter().any(|f| f.name == *name),
                "no native named {name}"
            );
        }
    }

    /// The set of natives declared to allocate must be exactly the old
    /// hand-written `allocation_builtin` list.
    #[test]
    fn the_allocates_set_is_exactly_the_old_allocation_list() {
        let mut declared: Vec<&str> = all_natives()
            .iter()
            .filter(|f| f.effects.allocates)
            .map(|f| f.name)
            .collect();
        declared.sort_unstable();
        declared.dedup();
        let mut expected: Vec<&str> = LEGACY_ALLOCATION_BUILTINS.to_vec();
        expected.sort_unstable();
        assert_eq!(declared, expected);
        for name in LEGACY_ALLOCATION_BUILTINS {
            assert!(
                all_natives().iter().any(|f| f.name == *name),
                "no native named {name}"
            );
        }
    }

    /// D5 invariant: every builtin the eligibility predicates admit must have a
    /// lowering the translator will actually pick. A builtin is either
    /// *specialised* (a `builtin_desc` descriptor or one of the hand-lowered
    /// special cases in `op_call_builtin`) or *bridged* (the generic fallback
    /// arm), and the two are disjoint: `op_call_builtin` tries the specialised
    /// forms first and falls back to the bridge, so a builtin eligibility calls
    /// bridged must have no specialised form, or the translator would lower it
    /// differently from what eligibility reasoned about (the eligible/lowerable
    /// mismatch that caused the D5 recompile storm). A native the bridge cannot
    /// carry (it takes a callback) is not admitted at all.
    #[test]
    fn every_eligible_builtin_has_a_lowering() {
        use crate::translate::builtins_table::{
            builtin_desc, has_specialised_lowering, is_bridgeable_builtin, is_hand_lowered,
            HAND_LOWERED_BUILTINS, NUMBER_TO_INDEX, TYPED_ARRAY_GET_ANY,
        };
        for name in HAND_LOWERED_BUILTINS.iter().chain(TYPED_ARRAY_GET_ANY).chain([&NUMBER_TO_INDEX]) {
            assert!(
                zun_natives::resolve_name(name).is_some(),
                "hand-lowered builtin `{name}` is not a registered native"
            );
        }
        let mut specialised = 0;
        let mut bridged = 0;
        let mut refused = 0;
        for id in 0u32..4096 {
            let Some(f) = zun_natives::by_id(id) else {
                continue;
            };
            let instr = Instruction {
                opcode: Opcode::CallBuiltin,
                operand: Operand::Imm32(id as i32),
            };
            let hand = is_hand_lowered(f.name);
            match builtin_lowering(&instr) {
                Some(BuiltinLowering::Specialised) => {
                    specialised += 1;
                    assert!(
                        builtin_desc(Some(f.name)).is_some() || hand,
                        "builtin `{}` (id {id}) is called specialised but has no lowering in \
                         builtins_table.rs or op_call_builtin (D5 invariant)",
                        f.name
                    );
                }
                Some(BuiltinLowering::Bridged) => {
                    bridged += 1;
                    assert!(
                        builtin_desc(Some(f.name)).is_none() && !hand,
                        "builtin `{}` (id {id}) is called bridged but also has a specialised \
                         lowering",
                        f.name
                    );
                    assert!(is_bridgeable_builtin(id));
                }
                None => {
                    refused += 1;
                    assert!(
                        !has_specialised_lowering(f.name) && !is_bridgeable_builtin(id),
                        "builtin `{}` (id {id}) is refused although it can be lowered",
                        f.name
                    );
                    assert!(
                        f.name.starts_with("dynamicCall")
                            || f.params.contains(&zun_natives::NativeTy::Function),
                        "builtin `{}` (id {id}) is refused for no callback parameter",
                        f.name
                    );
                }
            }
        }
        assert!(specialised > 0 && bridged > 0 && refused > 0);
    }
}

/// The opcodes that have a lowered form for an `any` operand (mirrors
/// `Translator::refuse_any_operands`); every other operator reads its operands as
/// numbers or references.
fn any_aware(op: Opcode) -> bool {
    matches!(
        op,
        Opcode::Nop
            | Opcode::LoadLocal
            | Opcode::StoreLocal
            | Opcode::Pop
            | Opcode::Dup
            | Opcode::BranchTrue
            | Opcode::BranchFalse
            | Opcode::Branch
            | Opcode::Ret
            | Opcode::Call
            | Opcode::CallVirt
            | Opcode::CallIndirect
            | Opcode::CallBuiltin
            | Opcode::CmpEq
            | Opcode::CmpNe
            | Opcode::BoxAny
            | Opcode::UnboxAny
            // `castclass` takes the `any` itself: the tag test is part of its lowering.
            | Opcode::CastClass
            | Opcode::LoadArray
            | Opcode::StoreArray
            | Opcode::ArrayPush
            | Opcode::LoadDynamic
            | Opcode::StoreDynamic
    )
}

/// Operations Tier 0 can fail with a *catchable* error (a `RangeError` for a bad array
/// length, a frozen or non-extensible array) that the lowered code does not signal
/// through the pending-exception channel. Outside a protected region that is a known
/// gap of those lowerings; inside one it would turn "caught" into "not raised", so a
/// method with one in a `try` stays on Tier 0. Whether a builtin can raise is the
/// native's own declared [`zun_natives::Effects`], not a list kept here.
fn may_raise_unsignalled(instr: &zun_il::Instruction) -> bool {
    match instr.opcode {
        Opcode::NewArray | Opcode::StoreArray | Opcode::ArrayPush | Opcode::ArrayPop => true,
        // A bridged builtin signals its throw through the pending channel, so a
        // handler around one still catches what Tier 0 raised.
        Opcode::CallBuiltin => !builtin_cannot_raise(instr) && !is_bridged_builtin(instr),
        _ => false,
    }
}

/// Which locals a compiled loop region actually touches.
///
/// `referenced[i]` is true when the region contains any `ldloc i` or `stloc i`;
/// `written[i]` is true only for `stloc i`. Both vectors have one entry per
/// local of the method, so a slot index from the OSR entry signature indexes
/// them directly.
///
/// This is a read over the already-decoded body, not a new analysis: an OSR
/// entry is compiled for one half-open byte range and the two local opcodes
/// (`LoadLocal`, `StoreLocal`) are the only ones that carry an
/// [`Operand::Local`], so the set is exact rather than conservative.
///
/// It exists so the OSR entry gate can tell "this slot's representation
/// disagrees with the compiled entry *and the region uses it*" from "…and the
/// region never looks at it". Only the second case may be relaxed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RegionLocalUse {
    pub referenced: Vec<bool>,
    pub written: Vec<bool>,
}

/// Compute [`RegionLocalUse`] for the half-open byte range `start..end` of
/// `code`. A local index beyond `local_count` (impossible in a verified body)
/// is ignored rather than panicking.
pub fn region_local_use(
    code: &[u8],
    start: usize,
    end: usize,
    local_count: usize,
) -> RegionLocalUse {
    let mut use_ = RegionLocalUse {
        referenced: vec![false; local_count],
        written: vec![false; local_count],
    };
    let Ok(instrs) = decode_all(code) else {
        // Undecodable: claim every local is read and written, which refuses
        // every relaxation. The caller's other gates reject such a body anyway.
        use_.referenced.iter_mut().for_each(|r| *r = true);
        use_.written.iter_mut().for_each(|w| *w = true);
        return use_;
    };
    let mut offset = 0usize;
    for instr in &instrs {
        let next = offset + instr.encoded_len();
        if offset >= start && offset < end {
            if let Operand::Local(slot) = instr.operand {
                let slot = slot as usize;
                if slot < local_count {
                    use_.referenced[slot] = true;
                    if instr.opcode == Opcode::StoreLocal {
                        use_.written[slot] = true;
                    }
                }
            }
        }
        offset = next;
    }
    use_
}

#[cfg(test)]
mod region_local_use_tests {
    use super::*;
    use zun_il::{encode, Instruction};

    fn body(instrs: &[(Opcode, Operand)]) -> Vec<u8> {
        let mut out = Vec::new();
        for &(opcode, operand) in instrs {
            encode(&Instruction { opcode, operand }, &mut out);
        }
        out
    }

    #[test]
    fn a_region_reports_only_the_locals_inside_it() {
        // pc 0 (before), pc 3 and pc 6 (inside), pc 9 (after).
        let code = body(&[
            (Opcode::LoadLocal, Operand::Local(0)),
            (Opcode::StoreLocal, Operand::Local(1)),
            (Opcode::LoadLocal, Operand::Local(2)),
            (Opcode::LoadLocal, Operand::Local(3)),
        ]);
        let use_ = region_local_use(&code, 3, 9, 4);
        assert_eq!(use_.referenced, vec![false, true, true, false]);
        assert_eq!(use_.written, vec![false, true, false, false]);
    }
}

#[cfg(test)]
mod unbox_receiver_tests {
    use super::*;
    use zun_il::Instruction;

    fn at(opcode: Opcode, operand: Operand) -> Instruction {
        Instruction { opcode, operand }
    }

    fn unbox() -> Instruction {
        at(Opcode::UnboxAny, Operand::Imm32(255))
    }

    #[test]
    fn a_read_straight_after_takes_the_unboxed_value_as_its_receiver() {
        let code = [unbox(), at(Opcode::LoadDynamic, Operand::StringRef(1))];
        assert!(unbox_feeds_named_access(&code, 0));
    }

    #[test]
    fn a_write_takes_it_when_the_value_is_built_in_between() {
        let code = [
            unbox(),
            at(Opcode::LoadLocal, Operand::Local(3)),
            at(Opcode::BoxAny, Operand::None),
            at(Opcode::StoreDynamic, Operand::StringRef(1)),
        ];
        assert!(unbox_feeds_named_access(&code, 0));
    }

    #[test]
    fn a_read_of_another_value_in_between_does_not_consume_it() {
        // `ldloc; lddyn` reads the local; the stdyn then takes the unboxed value.
        let code = [
            unbox(),
            at(Opcode::LoadLocal, Operand::Local(3)),
            at(Opcode::LoadDynamic, Operand::StringRef(1)),
            at(Opcode::StoreDynamic, Operand::StringRef(2)),
        ];
        assert!(unbox_feeds_named_access(&code, 0));
    }

    #[test]
    fn any_other_consumer_is_not_a_receiver() {
        // A typed return, a store, a call and a branch all read the slot as a value.
        for consumer in [
            at(Opcode::Ret, Operand::None),
            at(Opcode::StoreLocal, Operand::Local(1)),
            at(Opcode::Pop, Operand::None),
            at(Opcode::BoxAny, Operand::None),
        ] {
            let code = [unbox(), consumer, at(Opcode::LoadDynamic, Operand::StringRef(1))];
            assert!(!unbox_feeds_named_access(&code, 0), "{consumer:?}");
        }
    }

    #[test]
    fn a_write_whose_value_comes_from_a_call_is_not_decided_here() {
        let code = [
            unbox(),
            at(Opcode::CallBuiltin, Operand::Imm32(1)),
            at(Opcode::StoreDynamic, Operand::StringRef(1)),
        ];
        assert!(!unbox_feeds_named_access(&code, 0));
    }
}
