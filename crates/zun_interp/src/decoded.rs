//! Decoded instruction table for one method body.
//!
//! A method body is decoded once into `(Instruction, size)` pairs plus a dense
//! byte-offset -> index map, so the loop indexes instead of re-decoding. `pc`
//! stays a byte offset everywhere else (branches, handlers, OSR, generators).
//!
//! The table is owned by the method's [`crate::prepared::PreparedMethod`], so
//! it is built once per method. It used to live behind a thread-local map keyed
//! by the body slice's address and validated with a `memcmp` of the whole body
//! on every hit; that lookup was pure per-call overhead for a fact that never
//! changes.

use zun_il::{decode_one, Instruction, Opcode};

const NOT_START: u32 = u32::MAX;

pub(crate) struct DecodedBody {
    instructions: Vec<(Instruction, u32)>,
    /// Byte offset -> index into `instructions`, `NOT_START` between instructions.
    index_of: Vec<u32>,
}

impl DecodedBody {
    /// Whether the body replaces an omitted typed parameter `slot` with its
    /// default: the `slot === undefined` test the default-value prologue emits.
    pub(crate) fn tests_omitted_param(&self, slot: u16) -> bool {
        use zun_il::Operand;
        self.instructions.windows(4).any(|window| {
            window[0].0.opcode == Opcode::LoadLocal
                && matches!(window[0].0.operand, Operand::Local(local) if local == slot)
                && window[1].0.opcode == Opcode::BoxAny
                && window[2].0.opcode == Opcode::ConstUndef
                && window[3].0.opcode == Opcode::CmpEq
        })
    }

    /// Whether the body is a generator: a `yield` reached before any
    /// `async_start` (an async function's own coroutine start ends the scan).
    pub(crate) fn contains_yield(&self) -> bool {
        for (instruction, _) in &self.instructions {
            match instruction.opcode {
                Opcode::AsyncStart => return false,
                Opcode::Yield => return true,
                _ => {}
            }
        }
        false
    }

    /// The opcode of the body's first instruction, if it decodes.
    pub(crate) fn first_opcode(&self) -> Option<Opcode> {
        self.instructions.first().map(|(instr, _)| instr.opcode)
    }

    pub(crate) fn build(code: &[u8]) -> Self {
        let mut instructions = Vec::new();
        let mut index_of = vec![NOT_START; code.len()];
        let mut pc = 0;
        // Stop at the first undecodable byte: the loop falls back to `decode_one`
        // there and reports the same error as before.
        while pc < code.len() {
            let Ok((instruction, size)) = decode_one(&code[pc..]) else {
                break;
            };
            index_of[pc] = instructions.len() as u32;
            instructions.push((instruction, size as u32));
            pc += size;
        }
        Self {
            instructions,
            index_of,
        }
    }

    /// The instruction starting at byte offset `pc`, if it is a known start.
    #[inline(always)]
    pub(crate) fn at(&self, pc: usize) -> Option<(Instruction, usize)> {
        let index = *self.index_of.get(pc)?;
        if index == NOT_START {
            return None;
        }
        let (instruction, size) = self.instructions[index as usize];
        Some((instruction, size as usize))
    }
}
