//! The one resolver for the operand-dependent stack effects.
//!
//! The master opcode table (`zun_il::Opcode::stack_effect`) states a fixed
//! `(pops, pushes)` for most opcodes and `StackEffect::Call` for the ones whose
//! arity comes from metadata (a callee's frame, a member-ref signature, a type's
//! field count, a builtin's parameter list). This resolves those from a [`Module`],
//! and is shared by the verifier and by the JIT's operand analysis so the two cannot
//! disagree about what a call leaves on the stack.

use crate::{read_body, Module};
use zun_il::{Opcode, Operand};
use zun_metadata::TableKind;

/// Resolve a `StackEffect::Call` opcode's `(pops, pushes)` from module metadata.
///
/// `builtin_param_count` answers the arity of a `call.builtin` id; the native table
/// lives above the format crates, so the caller supplies it. `None` means the
/// effect cannot be resolved (a malformed operand or an unknown token).
pub fn resolve_call_effect(
    module: &Module,
    opcode: Opcode,
    operand: &Operand,
    builtin_param_count: impl Fn(u32) -> usize,
) -> Option<(u8, u8)> {
    match opcode {
        // `call.indirect.n` pops its counted arguments plus the callee handle.
        Opcode::CallIndirectN => match operand {
            Operand::Imm32(count) if (0..255).contains(count) => Some((*count as u8 + 1, 1)),
            _ => None,
        },
        // A direct or virtual call pops the (statically named) callee's
        // parameters and pushes its single result value. For callvirt the
        // static method's arity matches every override's, so it is exact.
        Opcode::Call | Opcode::CallVirt | Opcode::CallIndirect => {
            let token = match operand {
                Operand::Token(t) => *t,
                _ => return None,
            };
            if token.rid() != 0 && token.table() == Some(TableKind::MemberRef) {
                let member = module.tables.member_refs.get(token.rid() as usize - 1)?;
                let arity = module.blobs.get(member.signature).first().copied()?;
                return Some((arity, 1));
            }
            if opcode == Opcode::CallIndirect && token.rid() == 0 {
                return Some((
                    if token.table() == Some(TableKind::MemberRef) {
                        3
                    } else {
                        2
                    },
                    1,
                ));
            }
            let callee = module
                .tables
                .method_defs
                .get((token.rid() as usize).checked_sub(1)?)?;
            if callee.body_offset == u32::MAX {
                return None;
            }
            let body = read_body(&module.code, callee.body_offset).ok()?;
            let handle = u8::from(opcode == Opcode::CallIndirect);
            Some((body.param_count as u8 + handle, 1))
        }
        // Rest-parameter calls: the count immediate states the pushed operands
        // (the callee packs the trailing ones into its rest array).
        Opcode::CallRest | Opcode::CallVirtRest => match operand {
            Operand::TokenImm32(_, count) if (0..255).contains(count) => Some((*count as u8, 1)),
            _ => None,
        },
        Opcode::CallIndirectRest => match operand {
            Operand::TokenImm32(_, count) if (0..255).contains(count) => {
                Some((*count as u8 + 1, 1))
            }
            _ => None,
        },
        Opcode::CallRestArray => Some((1, 1)),
        Opcode::CallVirtRestArray => Some((2, 1)),
        Opcode::CallRestArrayFixed => match operand {
            Operand::TokenImm32(_, count) if (0..255).contains(count) => {
                Some((*count as u8 + 1, 1))
            }
            _ => None,
        },
        Opcode::CallVirtRestArrayFixed => match operand {
            Operand::TokenImm32(_, count) if (0..255).contains(count) => {
                Some((*count as u8 + 2, 1))
            }
            _ => None,
        },
        // newobj pops one initializer per field and pushes the new reference.
        Opcode::NewObj => {
            let token = match operand {
                Operand::Token(t) => *t,
                _ => return None,
            };
            let ty = module
                .tables
                .type_defs
                .get((token.rid() as usize).checked_sub(1)?)?;
            let field_count = (ty.field_end - ty.field_start) as u8;
            Some((field_count, 1))
        }
        // An intrinsic pops its parameters (by id) and pushes one result value
        // (void intrinsics push a void value, discarded by the always-pop rule).
        Opcode::CallBuiltin => {
            let id = match operand {
                Operand::Imm32(v) => *v as u32,
                _ => return None,
            };
            Some((builtin_param_count(id) as u8, 1))
        }
        _ => None,
    }
}
