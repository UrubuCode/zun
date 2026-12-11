//! The ZIL verifier.
//!
//! Before a method body is interpreted or JIT-compiled, the verifier proves a
//! set of structural invariants so neither the interpreter nor codegen has to
//! guard against malformed code:
//!
//! - every opcode decodes and every branch lands on an instruction boundary in
//!   range;
//! - the evaluation stack never underflows, and its height is identical on
//!   every path that reaches a given instruction (consistency at join points);
//! - the stack is empty when control leaves via `ret` (phase-1 rule; values are
//!   returned through a dedicated slot later) — except a single return value,
//!   which `ret` may leave;
//! - local-slot accesses are within the frame's declared `local_count`;
//! - every token operand names an existing row of a table its opcode allows
//!   ([`zun_il::Opcode::token_tables`]), with the indirect-call family's RID 0
//!   sentinel as the one sanctioned exception.
//!
//! This is a stack-*height* analysis plus token *existence*; full type tracking
//! (StackValueKind) lands
//! with the type system. It grows alongside the IL: every opcode must declare a
//! [`StackEffect`], so a new instruction cannot be added without teaching the
//! verifier about it.
//!
//! [`StackEffect`]: zun_il::StackEffect

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Bound;

use zun_il::{decode_one, Opcode, Operand, StackEffect};

/// Describes the method being verified.
#[derive(Debug, Clone, Copy)]
pub struct MethodInfo {
    /// Number of local slots (parameters included).
    pub local_count: u16,
    /// Whether the method returns a value (so `ret` expects height 1, not 0).
    pub returns_value: bool,
}

/// A verification failure, naming the byte offset where it was found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifyError {
    /// Byte offset of the offending instruction (or branch target).
    pub offset: usize,
    /// What went wrong.
    pub kind: ErrorKind,
}

/// The kinds of verification failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ErrorKind {
    /// An opcode byte did not decode, or an operand was truncated.
    BadEncoding,
    /// A branch target is out of range or not on an instruction boundary.
    BadBranchTarget(usize),
    /// An instruction would pop more values than are on the stack.
    StackUnderflow,
    /// Two paths reach the same instruction with different stack heights.
    StackMismatch {
        /// Height seen on the first path.
        expected: usize,
        /// Height seen on a later path.
        found: usize,
    },
    /// A local slot index is >= `local_count`.
    LocalOutOfRange(u16),
    /// A call's resolved arity is unknown (no signature provided).
    UnknownCallArity,
    /// `ret` left the stack at the wrong height.
    BadReturnHeight {
        /// Height the method's return convention requires.
        expected: usize,
        /// Height actually present.
        found: usize,
    },
    /// Control reached the end of the code without a terminator.
    FallsOffEnd,
    /// A handler region is malformed or crosses another region.
    InvalidHandlerRegion,
    /// A catch token is not an `Error` type or one of its derived types.
    InvalidCatchType,
    /// A token operand does not name an existing row of a table the opcode
    /// allows ([`zun_il::Opcode::token_tables`]).
    ///
    /// Existence only: what *kind* of row it is beyond the table is the job of
    /// the type tracking that is still future work. Before this check a token
    /// naming a row that does not exist passed verification, and both tiers
    /// then trusted it.
    BadToken {
        /// The token's table discriminant, or `None` when it is not a known table.
        table: Option<u8>,
        /// The token's row id. `0` is a dangling token unless the opcode
        /// sanctions it ([`zun_il::Opcode::allows_null_token`]).
        rid: u32,
    },
    /// A `const.null` immediate is not a `NullKind` (`0` = class reference,
    /// `1` = `any`).
    InvalidNullKind(i32),
    /// An `unbox.any` immediate is not a `JitKind` byte (`JitKind::to_byte`).
    InvalidJitKind(i32),
    /// The method's signature blob does not decode.
    MalformedSignature(zun_il::SigError),
    /// The method's signature blob decodes but contradicts its body frame.
    SignatureMismatch(SignatureField),
}

/// The part of a signature that disagrees with the body frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignatureField {
    /// Different number of parameters.
    ParamCount {
        /// Count the signature declares.
        signature: usize,
        /// `param_count` in the body frame.
        body: usize,
    },
    /// Parameter `index` has a different kind byte.
    ParamKind {
        /// Zero-based parameter index.
        index: usize,
        /// Kind byte the signature declares.
        signature: u8,
        /// Kind byte of the body frame's local slot.
        body: u8,
    },
    /// `returns_value` differs.
    ReturnsValue,
    /// `return_kind` differs.
    ReturnKind {
        /// Kind byte the signature declares.
        signature: u8,
        /// `return_kind` in the body frame.
        body: u8,
    },
    /// The signature marks a rest parameter but declares no parameter to be it.
    RestWithoutParam,
}

/// Check that a decoded signature agrees with the body frame it describes.
///
/// "Present implies agrees": a method with no signature is not checked (the
/// caller skips it); one that has a signature must match the frame exactly,
/// because consumers may trust either source.
pub fn verify_signature(
    sig: &zun_il::MethodSig,
    body: &zun_module::MethodBody<'_>,
) -> Result<(), ErrorKind> {
    let mismatch = |field| Err(ErrorKind::SignatureMismatch(field));
    if sig.param_kinds.len() != usize::from(body.param_count) {
        return mismatch(SignatureField::ParamCount {
            signature: sig.param_kinds.len(),
            body: usize::from(body.param_count),
        });
    }
    for (index, kind) in sig.param_kinds.iter().enumerate() {
        // A frame whose `param_count` exceeds its locals is the body's own
        // problem; report it here rather than index out of range.
        let body_kind = body.local_kinds.get(index).copied();
        if body_kind != Some(kind.to_byte()) {
            return mismatch(SignatureField::ParamKind {
                index,
                signature: kind.to_byte(),
                body: body_kind.unwrap_or(0),
            });
        }
    }
    if sig.returns_value != body.returns_value {
        return mismatch(SignatureField::ReturnsValue);
    }
    if sig.return_kind.to_byte() != body.return_kind {
        return mismatch(SignatureField::ReturnKind {
            signature: sig.return_kind.to_byte(),
            body: body.return_kind,
        });
    }
    if sig.rest_param && sig.param_kinds.is_empty() {
        return mismatch(SignatureField::RestWithoutParam);
    }
    Ok(())
}

/// Verify a framed method body, including its exception regions.
///
/// `is_error_type` is supplied by the metadata/type system because the
/// verifier deliberately does not own class inheritance information, and so is
/// `token_exists`, which answers whether a token names a live metadata row.
pub fn verify_body(
    body: &zun_module::MethodBody<'_>,
    info: MethodInfo,
    resolve: &CallResolver<'_>,
    is_error_type: &dyn Fn(zun_metadata::Token) -> bool,
    token_exists: &TokenExists<'_>,
) -> Result<(), VerifyError> {
    verify(body.code, info, resolve, token_exists)?;
    let mut boundaries = std::collections::BTreeSet::new();
    let mut pos = 0usize;
    while pos < body.code.len() {
        boundaries.insert(pos);
        let (_, size) = decode_one(&body.code[pos..]).map_err(|_| VerifyError {
            offset: pos,
            kind: ErrorKind::BadEncoding,
        })?;
        pos += size;
    }
    boundaries.insert(body.code.len());

    for handler in &body.handlers {
        let valid_bounds = boundaries.contains(&(handler.try_start as usize))
            && boundaries.contains(&(handler.try_end as usize))
            && boundaries.contains(&(handler.handler_start as usize))
            && boundaries.contains(&(handler.handler_end as usize));
        if !valid_bounds
            || handler.try_start >= handler.try_end
            || handler.handler_start >= handler.handler_end
            || handler.try_end as usize > body.code.len()
            || handler.handler_end as usize > body.code.len()
        {
            return Err(VerifyError {
                offset: handler.try_start as usize,
                kind: ErrorKind::InvalidHandlerRegion,
            });
        }
        if let Some(token) = handler.catch_type {
            if !is_error_type(token) {
                return Err(VerifyError {
                    offset: handler.handler_start as usize,
                    kind: ErrorKind::InvalidCatchType,
                });
            }
        }
    }
    // A region crosses another when it starts strictly inside it and ends
    // strictly outside it. Sort by start and sweep the active end offsets; a
    // proper crossing is an active end strictly inside the current region.
    // This replaces the previous pairwise O(H²) scan with O(H log H).
    let try_crossing = first_crossing(
        body.handlers
            .iter()
            .enumerate()
            .map(|(index, handler)| (index, handler.try_start, handler.try_end)),
    );
    let handler_crossing = first_crossing(
        body.handlers
            .iter()
            .enumerate()
            .map(|(index, handler)| (index, handler.handler_start, handler.handler_end)),
    );
    if let Some(other) = try_crossing.or(handler_crossing) {
        return Err(VerifyError {
            offset: body.handlers[other].try_start as usize,
            kind: ErrorKind::InvalidHandlerRegion,
        });
    }
    Ok(())
}

/// Return the index of the later-declared handler in a pair of crossing
/// half-open `(start, end)` regions, if any. Regions are identified by their
/// declaration index so the reported handler matches the old scan's
/// `other.try_start` (the later-declared one).
fn first_crossing(regions: impl Iterator<Item = (usize, u32, u32)>) -> Option<usize> {
    let mut sorted: Vec<(usize, u32, u32)> = regions.collect();
    sorted.sort_by_key(|&(_, start, _)| start);
    let mut active: BTreeSet<(u32, usize)> = BTreeSet::new();
    let mut index = 0;
    while index < sorted.len() {
        let group_start = sorted[index].1;
        // Drop regions that end at or before this start: they cannot cross
        // this or any later region.
        while let Some(&entry) = active.first() {
            if entry.0 <= group_start {
                active.remove(&entry);
            } else {
                break;
            }
        }
        let mut next = index;
        while next < sorted.len() && sorted[next].1 == group_start {
            let (orig, _, end) = sorted[next];
            let lower = Bound::Excluded((group_start, usize::MAX));
            let upper = Bound::Excluded((end, 0));
            if let Some(&(_, earlier)) = active.range((lower, upper)).next() {
                return Some(earlier.max(orig));
            }
            next += 1;
        }
        // Equal-start regions cannot cross each other, so insert the whole
        // group only after every member has been queried.
        for &(orig, _, end) in &sorted[index..next] {
            active.insert((end, orig));
        }
        index = next;
    }
    None
}

/// Resolves a call instruction's arity: `(args_popped, results_pushed)`.
///
/// Returns `None` when the callee is unknown, which the verifier reports as
/// [`ErrorKind::UnknownCallArity`]. The signature is `(opcode, operand)` so one
/// resolver can serve `call`, `callvirt`, `newobj`, and `call.builtin`.
pub type CallResolver<'a> = dyn Fn(Opcode, &Operand) -> Option<(u8, u8)> + 'a;

/// Answers whether a metadata token names an existing row of its own table.
///
/// Supplied by the module side, like `is_error_type`, because the verifier
/// deliberately does not own the metadata tables. `ANY_TOKEN_EXISTS` is the
/// identity answer for hand-written IL that has no module behind it.
pub type TokenExists<'a> = dyn Fn(zun_metadata::Token) -> bool + 'a;

/// A [`TokenExists`] for code verified without metadata (unit-test IL and
/// fixtures). Every token is taken to exist, so the existence check is a no-op;
/// a real module must pass a resolver that reads its tables.
pub const ANY_TOKEN_EXISTS: &TokenExists<'static> = &|_| true;

/// Check a single instruction's token operand, if it has one.
fn check_token(
    opcode: Opcode,
    operand: &Operand,
    offset: usize,
    token_exists: &TokenExists<'_>,
) -> Result<(), VerifyError> {
    let tables = opcode.token_tables();
    if tables.is_empty() {
        return Ok(());
    }
    let token = match operand {
        Operand::Token(token) => *token,
        Operand::TokenImm32(token, _) => *token,
        // The operand shape disagrees with the opcode's declared kind, which is
        // the decoder's business, not this check's.
        _ => return Ok(()),
    };
    let bad = || {
        Err(VerifyError {
            offset,
            kind: ErrorKind::BadToken {
                table: token.table().map(|t| t as u8),
                rid: token.rid(),
            },
        })
    };
    let Some(table) = token.table() else {
        return bad();
    };
    if !tables.contains(&table) {
        return bad();
    }
    if token.rid() == 0 {
        // A null token is a dangling reference unless the opcode sanctions it.
        return if opcode.allows_null_token() {
            Ok(())
        } else {
            bad()
        };
    }
    if !token_exists(token) {
        return bad();
    }
    Ok(())
}

/// Verify `code` under `info`, resolving call arities with `resolve` and token
/// existence with `token_exists`.
pub fn verify(
    code: &[u8],
    info: MethodInfo,
    resolve: &CallResolver<'_>,
    token_exists: &TokenExists<'_>,
) -> Result<(), VerifyError> {
    // Pass 1: decode every instruction, recording the stack effect and the set
    // of valid instruction-start offsets.
    let mut instrs: Vec<DecodedInstr> = Vec::new();
    let mut offset_to_index: BTreeMap<usize, usize> = BTreeMap::new();
    let mut pos = 0usize;
    while pos < code.len() {
        offset_to_index.insert(pos, instrs.len());
        let (instr, size) = decode_one(&code[pos..]).map_err(|_| VerifyError {
            offset: pos,
            kind: ErrorKind::BadEncoding,
        })?;
        instrs.push(DecodedInstr {
            offset: pos,
            end: pos + size,
            opcode: instr.opcode,
            operand: instr.operand,
        });
        pos += size;
    }
    let code_len = code.len();

    // Pass 2: resolve branch targets to instruction indices.
    let targets = resolve_targets(&instrs, &offset_to_index, code_len)?;

    // Pass 3: abstract stack-height propagation from the entry.
    verify_stack(&instrs, &targets, info, resolve, token_exists)
}

struct DecodedInstr {
    offset: usize,
    end: usize,
    opcode: Opcode,
    operand: Operand,
}

/// For each instruction index, its successor index on branch (if any).
struct Targets {
    /// `branch_to[i]` = Some(target index) for a branch instruction.
    branch_to: Vec<Option<usize>>,
}

fn resolve_targets(
    instrs: &[DecodedInstr],
    offset_to_index: &BTreeMap<usize, usize>,
    code_len: usize,
) -> Result<Targets, VerifyError> {
    let mut branch_to = vec![None; instrs.len()];
    for (i, instr) in instrs.iter().enumerate() {
        if let Operand::Branch(disp) = instr.operand {
            let target = instr.end as i64 + disp as i64;
            if target < 0 || target as usize > code_len {
                return Err(VerifyError {
                    offset: instr.offset,
                    kind: ErrorKind::BadBranchTarget(target.max(0) as usize),
                });
            }
            let target = target as usize;
            let &idx = offset_to_index.get(&target).ok_or(VerifyError {
                offset: instr.offset,
                kind: ErrorKind::BadBranchTarget(target),
            })?;
            branch_to[i] = Some(idx);
        }
    }
    Ok(Targets { branch_to })
}

fn verify_stack(
    instrs: &[DecodedInstr],
    targets: &Targets,
    info: MethodInfo,
    resolve: &CallResolver<'_>,
    token_exists: &TokenExists<'_>,
) -> Result<(), VerifyError> {
    // Stack height on entry to each instruction; None = not yet reached.
    let mut entry_height: Vec<Option<usize>> = vec![None; instrs.len()];
    if instrs.is_empty() {
        return Err(VerifyError {
            offset: 0,
            kind: ErrorKind::FallsOffEnd,
        });
    }
    // Worklist of (instruction index, stack height on entry).
    let mut work = vec![(0usize, 0usize)];

    while let Some((idx, height_in)) = work.pop() {
        // Consistency at join points: a second visit must agree.
        if let Some(existing) = entry_height[idx] {
            if existing != height_in {
                return Err(VerifyError {
                    offset: instrs[idx].offset,
                    kind: ErrorKind::StackMismatch {
                        expected: existing,
                        found: height_in,
                    },
                });
            }
            continue;
        }
        entry_height[idx] = Some(height_in);

        let instr = &instrs[idx];
        let mut height = height_in;

        // Validate local-slot operands.
        if let Operand::Local(slot) = instr.operand {
            if slot >= info.local_count {
                return Err(VerifyError {
                    offset: instr.offset,
                    kind: ErrorKind::LocalOutOfRange(slot),
                });
            }
        }

        // Validate a token operand: it must name an existing row of a table the
        // opcode allows. Done per reachable instruction, like the local-slot and
        // immediate checks, so an unreachable blob is not rejected for it.
        check_token(instr.opcode, &instr.operand, instr.offset, token_exists)?;

        // Validate the `const.null` kind immediate.
        if instr.opcode == Opcode::ConstNull {
            let Operand::Imm32(imm) = instr.operand else {
                return Err(VerifyError {
                    offset: instr.offset,
                    kind: ErrorKind::BadEncoding,
                });
            };
            if zun_il::NullKind::from_imm(imm).is_none() {
                return Err(VerifyError {
                    offset: instr.offset,
                    kind: ErrorKind::InvalidNullKind(imm),
                });
            }
        }

        // Validate the `unbox.any` kind immediate: it must be a byte `JitKind::to_byte`
        // can produce, or a module could claim a kind Tier 1 would silently read as `Other`.
        if instr.opcode == Opcode::UnboxAny {
            let Operand::Imm32(imm) = instr.operand else {
                return Err(VerifyError {
                    offset: instr.offset,
                    kind: ErrorKind::BadEncoding,
                });
            };
            let valid = u8::try_from(imm)
                .is_ok_and(|byte| zun_il::JitKind::from_byte(byte).to_byte() == byte);
            if !valid {
                return Err(VerifyError {
                    offset: instr.offset,
                    kind: ErrorKind::InvalidJitKind(imm),
                });
            }
        }

        // Apply the stack effect.
        let (pops, pushes) = match instr.opcode.stack_effect() {
            StackEffect::Fixed { pops, pushes } => (pops as usize, pushes as usize),
            StackEffect::Call => {
                let (pops, pushes) = resolve(instr.opcode, &instr.operand).ok_or(VerifyError {
                    offset: instr.offset,
                    kind: ErrorKind::UnknownCallArity,
                })?;
                (pops as usize, pushes as usize)
            }
            StackEffect::Terminator => {
                match instr.opcode {
                    Opcode::Ret => {
                        let expected = if info.returns_value { 1 } else { 0 };
                        if height != expected {
                            return Err(VerifyError {
                                offset: instr.offset,
                                kind: ErrorKind::BadReturnHeight {
                                    expected,
                                    found: height,
                                },
                            });
                        }
                    }
                    Opcode::Branch => {
                        let target = targets.branch_to[idx].expect("branch has a target");
                        work.push((target, height));
                    }
                    Opcode::Throw | Opcode::Rethrow => {
                        if height == 0 {
                            return Err(VerifyError {
                                offset: instr.offset,
                                kind: ErrorKind::StackUnderflow,
                            });
                        }
                    }
                    _ => unreachable!("unexpected terminator {:?}", instr.opcode),
                }
                // Terminators do not fall through.
                continue;
            }
        };

        if height < pops {
            return Err(VerifyError {
                offset: instr.offset,
                kind: ErrorKind::StackUnderflow,
            });
        }
        height = height - pops + pushes;

        // Conditional branch: both the taken and fall-through edges continue
        // with the post-effect height.
        if let Some(target) = targets.branch_to[idx] {
            work.push((target, height));
        }

        // Fall-through edge.
        let next = idx + 1;
        if next < instrs.len() {
            work.push((next, height));
        } else {
            // Ran past the last instruction without a terminator.
            return Err(VerifyError {
                offset: instr.end,
                kind: ErrorKind::FallsOffEnd,
            });
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests;
