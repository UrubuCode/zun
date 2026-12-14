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
            // A closure method's local 0 is the capture environment, which the
            // *function value* carries rather than the call site, exactly as
            // `callvirt`'s receiver is carried by the dispatched-on value.
            // `param_count` counts that slot (`zun_ilgen` writes
            // `closure.param_count + 1`), so a concrete-token `call.indirect`
            // at a closure method pops one fewer operand than `param_count`
            // suggests: the handle, then `param_count - 1` arguments.
            //
            // This had to be decided rather than discovered, because before
            // `MethodBody::closure_env` existed the four places that compute
            // this arity did not agree, and nothing caught it only because no
            // front end could emit the shape (sema typed every closure as
            // `DYNAMIC_FUNCTION`, so the token was always rid 0). For a
            // one-argument arrow they expected:
            //
            // | site                                      | operands |
            // |-------------------------------------------|----------|
            // | this function (`param_count + handle`)     | 3: handle, env, arg |
            // | `zun_interp` (`param_count`)               | 3: handle, env, arg |
            // | `zun_codegen::translate::calls`            | 3: handle, env, arg |
            // | `zun_vm::jit_bridge` (`- env_offset`)      | 2: handle, arg |
            //
            // The bridge's reading is the one kept: the environment never
            // appears as a ZIL stack operand, because no call site has it --
            // it lives inside the function value. The other three were
            // corrected to match.
            let environment = u8::from(opcode == Opcode::CallIndirect && body.closure_env);
            Some((body.param_count as u8 + handle - environment, 1))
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{write_body, write_closure_body_with_handlers, Module};
    use zun_metadata::{MethodDef, Token};

    /// Add a method with the given body shape and return its rid.
    fn add_method(module: &mut Module, closure_env: bool, param_count: u16) -> u32 {
        let kinds = vec![9u8; param_count as usize];
        let body_offset = if closure_env {
            write_closure_body_with_handlers(
                &mut module.code,
                param_count,
                param_count,
                true,
                9,
                &kinds,
                &[0x63],
                &[],
            )
        } else {
            write_body(
                &mut module.code,
                param_count,
                param_count,
                true,
                9,
                &kinds,
                &[0x63],
            )
        };
        let name = module.strings.intern("m");
        let signature = module.blobs.intern(&[param_count as u8]);
        module.tables.method_defs.push(MethodDef {
            name,
            signature,
            body_offset,
            is_static: false,
        });
        module.tables.method_defs.len() as u32
    }

    fn effect(module: &Module, rid: u32) -> Option<(u8, u8)> {
        resolve_call_effect(
            module,
            Opcode::CallIndirect,
            &Operand::Token(Token::new(TableKind::MethodDef, rid)),
            |_| 0,
        )
    }

    /// The arity decision this whole change turns on.
    ///
    /// An ordinary method's concrete-token `call.indirect` pops the callee
    /// handle plus every declared parameter. A **closure** method's local 0 is
    /// the capture environment, which the function value carries, so the call
    /// site pushes one fewer: for a one-argument arrow, the handle and the
    /// argument — not the handle, the environment and the argument.
    ///
    /// Before `MethodBody::closure_env` existed, four places disagreed about
    /// this and nothing caught it, because sema typed every closure as
    /// `DYNAMIC_FUNCTION` and so no front end could emit the shape. The table
    /// in `resolve_call_effect` records who said what.
    #[test]
    fn a_closure_methods_concrete_call_does_not_pop_its_environment() {
        let mut module = Module::new();
        // Two declared parameters: for the closure that is env + one argument.
        let plain = add_method(&mut module, false, 2);
        let closure = add_method(&mut module, true, 2);

        assert_eq!(
            effect(&module, plain),
            Some((3, 1)),
            "an ordinary method pops the handle and both parameters"
        );
        assert_eq!(
            effect(&module, closure),
            Some((2, 1)),
            "a closure method pops the handle and one argument; the function \
             value supplies local 0"
        );
    }

    /// A closure method taking no user arguments pops the handle alone.
    #[test]
    fn a_closure_with_no_arguments_pops_only_the_handle() {
        let mut module = Module::new();
        let closure = add_method(&mut module, true, 1);
        assert_eq!(effect(&module, closure), Some((1, 1)));
    }

    /// The dynamic (rid 0) shape is untouched: handle plus exactly one
    /// argument, whatever the callee turns out to be. This is the shape every
    /// closure call has today, and the one this stage leaves in place.
    #[test]
    fn the_dynamic_shape_is_unchanged() {
        let module = Module::new();
        assert_eq!(
            resolve_call_effect(
                &module,
                Opcode::CallIndirect,
                &Operand::Token(Token::null(TableKind::MethodDef)),
                |_| 0,
            ),
            Some((2, 1))
        );
    }

    /// A direct `call` at a closure method is unaffected: there is no handle to
    /// carry an environment, so the environment slot counts as a parameter.
    /// Nothing emits this — a closure is always reached through a value — but
    /// the arity must not shift silently if something ever did.
    #[test]
    fn a_direct_call_still_counts_every_parameter() {
        let mut module = Module::new();
        let closure = add_method(&mut module, true, 2);
        assert_eq!(
            resolve_call_effect(
                &module,
                Opcode::Call,
                &Operand::Token(Token::new(TableKind::MethodDef, closure)),
                |_| 0,
            ),
            Some((2, 1))
        );
    }
}
