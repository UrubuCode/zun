//! Deoptimisation exits of a loop-region OSR translation (stage D1a).
//!
//! A loop-region OSR function already returns a resume PC to a parked Tier 0 frame
//! and stores every local to its out buffer on the way out. A deopt exit is the
//! same hand-back at an arbitrary instruction boundary, plus the operand stack:
//! "I cannot represent what comes next; re-execute this instruction in Tier 0".
//!
//! The return-word encoding is unchanged. Normal-exit PCs lie strictly outside the
//! region (`osr_region_info` only records targets `< start` or `>= end`); a deopt
//! site is an instruction offset inside it, so the host tells them apart by looking
//! the returned PC up in the entry's site table ([`crate::OsrDeoptSite`]).
//!
//! Out buffer layout at a deopt: words `[0, L)` are the locals exactly as
//! `store_osr_locals` writes them; words `[L, L + S)` are the operand stack as it
//! was BEFORE the instruction popped anything, bottom-first, one word per slot
//! (`shim::pack_result`) or two (tag, payload) for an `any` slot.
//!
//! The only consumer in this stage is the test-only stress mode
//! (`ZUN_JIT_DEOPT_STRESS`), see [`DeoptStress`].

use super::any::AnyVal;
use super::*;

/// Test-only: force a deopt exit at one instruction boundary of a loop region.
///
/// `ZUN_JIT_DEOPT_STRESS=N` makes the region's translation take the deopt exit
/// unconditionally at the N-th instruction of the region (0-based, counted from
/// the loop header). It is read on every region translation, not cached, so a test
/// can sweep N in one process. A boundary that has no valid site (see
/// [`Translator::maybe_stress_deopt`]) is skipped and the region is translated as
/// usual.
///
/// `ZUN_JIT_DEOPT_STRESS_ANY=1` additionally allows sites whose operand stack
/// holds an `any` slot. They are skipped by default: Tier 0 pushes either a
/// `Value::Any` or a raw value for an `any`-typed operand depending on the path
/// that produced it (`lddyn` fast path vs slow path), and the host reconstructs
/// `Value::Any` only, so equivalence is not established for them.
#[derive(Clone, Copy, Debug)]
pub(crate) struct DeoptStress {
    pub(crate) at: usize,
    pub(crate) any_slots: bool,
}

impl DeoptStress {
    pub(crate) fn from_env() -> Option<Self> {
        let at = std::env::var("ZUN_JIT_DEOPT_STRESS")
            .ok()?
            .trim()
            .parse::<usize>()
            .ok()?;
        let any_slots = std::env::var("ZUN_JIT_DEOPT_STRESS_ANY")
            .is_ok_and(|v| !v.is_empty() && v != "0");
        Some(Self { at, any_slots })
    }
}

impl Translator<'_> {
    /// Words the locals occupy at the start of the out buffer (`L`).
    fn osr_local_words(&self) -> usize {
        self.local_kinds
            .iter()
            .map(|&kind| crate::any_abi::abi_word_count(kind))
            .sum()
    }

    /// Record the descriptor of the site at `resume_pc`. There is at most one per
    /// PC: a second registration must describe the same stack.
    fn register_deopt_site(
        &mut self,
        resume_pc: u32,
        stack: Vec<JitKind>,
        leaves_loop: bool,
    ) -> Result<(), String> {
        if let Some(existing) = self
            .deopt_sites
            .iter_mut()
            .find(|site| site.resume_pc == resume_pc)
        {
            // The stress mode can register the same pc first; a site is
            // leaving-the-loop if any registration says so.
            existing.leaves_loop |= leaves_loop;
            // A translation failure must stay soft: the host turns an `Err` into a
            // rejected loop, which keeps running in Tier 0. A panic here would take
            // the process down for a compile-time disagreement.
            if existing.stack != stack {
                return Err(format!(
                    "two deopt sites at pc {resume_pc} disagree about the operand stack"
                ));
            }
            return Ok(());
        }
        self.deopt_sites.push(crate::OsrDeoptSite {
            resume_pc,
            stack,
            leaves_loop,
        });
        Ok(())
    }

    /// Emit a guarded deopt exit before the instruction at byte offset
    /// `resume_pc`, whose operand stack is `stack` (nothing popped yet).
    ///
    /// The hot path continues in a fresh block when `cond` is zero; when it is
    /// non-zero control takes a cold block that stores the locals, then the
    /// operand stack at byte offset `L * 8`, and returns `resume_pc`. No helper
    /// call, no bridge, no safepoint: the stack values are plain SSA values.
    ///
    /// Everything that can fail is checked before any IR is emitted, so an `Err`
    /// leaves the function exactly as it was.
    pub(crate) fn emit_deopt_exit(
        &mut self,
        cond: Value,
        resume_pc: usize,
        stack: &[Slot],
    ) -> Result<(), String> {
        self.emit_deopt_exit_kind(cond, resume_pc, stack, false)
    }

    /// [`Self::emit_deopt_exit`], stating whether taking the exit **ends the
    /// loop** rather than abandoning a guard. See `OsrDeoptSite::leaves_loop`:
    /// the ping-pong policy must not count a `return` as wasted work.
    pub(crate) fn emit_deopt_exit_kind(
        &mut self,
        cond: Value,
        resume_pc: usize,
        stack: &[Slot],
        leaves_loop: bool,
    ) -> Result<(), String> {
        let out_ptr = match self.osr_exit.as_ref() {
            Some(exit) => exit.out_ptr,
            None => {
                return Err(
                    "a deopt exit needs a loop-region translation (whole-method deopt is not implemented)"
                        .into(),
                )
            }
        };
        let resume_pc =
            u32::try_from(resume_pc).map_err(|_| "deopt resume pc does not fit in 32 bits")?;
        let mut kinds = Vec::with_capacity(stack.len());
        let mut anys: Vec<Option<AnyVal>> = Vec::with_capacity(stack.len());
        for &slot in stack {
            match slot.1 {
                // A function value may carry a closure environment that one word
                // cannot hold; refuse rather than guess.
                JitKind::Function => {
                    return Err("a function value on the operand stack has no deopt encoding".into())
                }
                JitKind::Other => anys.push(Some(self.any_of(slot)?)),
                _ => anys.push(None),
            }
            kinds.push(slot.1);
        }
        self.register_deopt_site(resume_pc, kinds, leaves_loop)?;

        let cold = self.builder.create_block();
        let cont = self.builder.create_block();
        self.builder.ins().brif(cond, cold, &[], cont, &[]);
        self.builder.set_cold_block(cold);
        self.builder.seal_block(cold);
        self.builder.switch_to_block(cold);
        self.store_osr_locals(out_ptr);
        let mut word = self.osr_local_words();
        for (&(value, kind), any) in stack.iter().zip(&anys) {
            if let Some(any) = *any {
                let payload = self.join_payload(any);
                self.builder
                    .ins()
                    .store(MemFlags::trusted(), any.tag, out_ptr, (word * 8) as i32);
                self.builder
                    .ins()
                    .store(MemFlags::trusted(), payload, out_ptr, (word * 8 + 8) as i32);
                word += 2;
            } else {
                let packed = crate::shim::pack_result(&mut self.builder, value, kind);
                self.builder
                    .ins()
                    .store(MemFlags::trusted(), packed, out_ptr, (word * 8) as i32);
                word += 1;
            }
        }
        let pc = self.builder.ins().iconst(types::I64, i64::from(resume_pc));
        self.builder.ins().return_(&[pc]);
        // `cont` has one predecessor (the branch above), so it is complete.
        self.builder.seal_block(cont);
        self.builder.switch_to_block(cont);
        Ok(())
    }

    /// The stress mode's hook, called at the top of every instruction of the
    /// region. Takes the deopt exit unconditionally at the chosen boundary, unless
    /// that boundary has no valid site:
    ///
    /// - right after an `unbox.any` (its kind operand and the translator's
    ///   lookahead at the next instruction decide what ends up on the stack, so the
    ///   stack there is not Tier 0's), nor between `ldarr` and an `unbox.any`
    ///   consumer (the load then yields an `any` instead of a typed element);
    /// - when the stack holds an `any` slot, unless `ZUN_JIT_DEOPT_STRESS_ANY` is set;
    /// - when the stack cannot be described (a function value).
    ///
    /// Best effort by design: a skipped boundary just leaves the code unchanged.
    pub(crate) fn maybe_stress_deopt(
        &mut self,
        instrs: &[zun_il::Instruction],
        i: usize,
        pc: usize,
        stack: &[Slot],
    ) {
        let Some(stress) = self.deopt_stress else {
            return;
        };
        let (lo, _) = self.run_range;
        if i - lo != stress.at || self.osr_exit.is_none() {
            return;
        }
        if i > lo {
            let prev = instrs[i - 1].opcode;
            if prev == Opcode::UnboxAny
                || (prev == Opcode::LoadArray && instrs[i].opcode == Opcode::UnboxAny)
            {
                return;
            }
        }
        if !stress.any_slots && stack.iter().any(|slot| slot.1 == JitKind::Other) {
            return;
        }
        let cond = self.builder.ins().iconst(types::I32, 1);
        // An `Err` here means this boundary cannot be described; nothing was emitted.
        let _ = self.emit_deopt_exit(cond, pc, stack);
    }
}
