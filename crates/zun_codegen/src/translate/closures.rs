//! `mkclosure`: build a closure value from a managed environment and a method
//! token.
//!
//! Tier 0's arm (`zun_interp/src/lib.rs`, `Opcode::MakeClosure`) validates the
//! token's rid against `method_defs`, pops an `Object` environment and pushes
//! `Value::Function(FunctionHandle::new(rid, Some(env)))`. It allocates nothing,
//! throws nothing and calls into no runtime, so — unlike `new.dynamic` beside it
//! — there is no host helper to extract and no safepoint to publish: the whole
//! semantic is "pair this rid with this address". The rid is checked here at
//! *compile* time, against the same `method_defs` table, which is strictly
//! stronger than Tier 0's per-execution check.
//!
//! What actually pinned every closure-bearing method to Tier 0 was therefore not
//! a missing helper but the **representation**: a `JitKind::Function` operand is
//! one machine word holding the method rid, and one word cannot also hold the
//! environment. `Translator::fn_envs` carries the environment beside the stack
//! entry, the way an `any`'s `bits`/`obj` ride beside its tag in `any_parts`,
//! which leaves every other `JitKind::Function` ABI (the shim, the deopt
//! encoding, call arguments) exactly as it was.
//!
//! The consumer was already in place: `emit_bridged_indirect_dispatch` has taken
//! `(identity, environment)` since the dispatch half landed (commit `334cadd7`)
//! and passed a constant 0 for want of a producer. This is the producer.
//!
//! ## Where an environment may not go
//!
//! A one-word sink would silently drop it, so each is refused and the method
//! stays on Tier 0 (the always-correct fallback):
//!
//! - a block edge — `thread_edge` refuses a `Function` stack entry that carries
//!   an environment, because a block parameter is one word;
//! - an OSR entry — every local arrives as a single parameter word, so an
//!   environment made inside the region could not be re-entered;
//! - `box.any`, the deopt encoding and a bridged builtin argument already
//!   refused every `Function` value before this change, and still do;
//! - a function-typed parameter, and a call returning a function, stay refused
//!   by `eligible.rs` — those cross a method boundary, where ilgen erases the
//!   type to `DYNAMIC_FUNCTION` anyway.
//!
//! A `Function` local is the one sink that was *made* to carry it, because that
//! is the shape real code has: `const add = v => v + n;` then `add(i)` in a loop.
//!
//! "Made to carry it" means **within one JIT frame**, and the companion comment
//! on `zun_ilgen::helpers::is_concrete_function` — which says flatly that a
//! closure index must never be stamped `JitKind::Function` — is about crossing
//! out of the frame. Both were written in the same change and neither says which
//! it meant; the rule is that a `Function` *local* carries a closure because
//! `fn_env_vars` gives it a second variable, while a parameter, a return value, a
//! field slot and an OSR entry parameter are one word each and drop it. The
//! refusal list above is that rule enumerated, and `eligible.rs` now also refuses
//! a **loop region** in a method that makes a closure
//! (`osr_closure_environment_rejection`): the refusal below fires only for a
//! `mkclosure` *inside* the region, and real code creates the closure before the
//! loop and calls it inside.
//!
//! # Reaching this from a `CallIndirect`
//!
//! The lowering above was unreachable from TypeScript when it landed, and the
//! blocker was *not* in this crate. A closure call needs a concrete MethodDef
//! token to be eligible (`eligible::function_value_call_ok` requires
//! `rid != 0`), and that shape did not exist: Tier 0 faulted with `BadToken` on
//! any concrete token whose handle carried an environment, and the arity of
//! such a call was defined four different ways across the tree. Both are now
//! settled — see `MethodBody::closure_env` and the arity table in
//! `zun_module::stack_effect` — and `op_call_indirect` skips the environment
//! slot when reading the token's parameter kinds.
//!
//! What is still missing is sema: it types every closure as
//! `DYNAMIC_FUNCTION`, so the token at a closure call site is still rid 0.
//!
//! **That is not the only thing missing, and this doc used to say it was.**
//! Measured on the release CLI, `ZUN_JIT_TRACE=1` on a captured arrow in a hot
//! loop prints *two* declines, not one:
//!
//! ```text
//! [jit] loop run@0x002c stays interpreted: dynamic indirect call or call
//!       returning a function: CallIndirect at 0x0042
//! [jit] method run stays interpreted (2 calls): opcode NewDynamic
//! ```
//!
//! The second is the closure **environment**: `zun_ilgen`'s `lower_closure`
//! builds it as a `DynamicObject` (`new.dynamic`, then `box.any` + `stdyn
//! <name>` per capture), and `NewDynamic` has no lowering here, so every method
//! that creates a closure declines as a whole however its closures are typed.
//! A reader who makes sema concrete and expects the loop to get fast will find
//! it still interpreted. Measured, 2M iterations, release: captured arrow
//! 1755 ms, the same loop with a top-level function value (no environment at
//! all) 492 ms, hand-inlined floor 93 ms. A typed, fixed-layout environment is
//! what closes most of that gap; the concrete type is the step after it.
//! See `docs/refactor-findings.md`.

use super::*;

impl Translator<'_> {
    /// The closure environment of a `Function` stack entry: the recorded one, or
    /// a constant 0 for a plain function value with no environment.
    pub(crate) fn fn_env_of(&mut self, value: Value) -> Value {
        match self.fn_envs.get(&value) {
            Some(&env) => env,
            None => self.builder.ins().iconst(types::I64, 0),
        }
    }

    pub(crate) fn op_make_closure(
        &mut self,
        instr: &zun_il::Instruction,
        stack: &mut Vec<Slot>,
    ) -> Result<(), String> {
        let rid = match instr.operand {
            Operand::Token(token) => token.rid(),
            _ => return Err("mkclosure operand".into()),
        };
        // Tier 0 faults `BadToken` on a rid that names no method; checking it
        // here keeps the two tiers' accepted programs identical, and a rejected
        // method simply runs on Tier 0, which raises that fault.
        if rid == 0
            || self
                .zm
                .tables
                .method_defs
                .get((rid as usize).wrapping_sub(1))
                .is_none()
        {
            return Err("mkclosure names no method".into());
        }
        // An OSR entry re-enters with every local as one parameter word, which
        // cannot carry an environment created inside the region; the enclosing
        // method still compiles whole, which is what the measurement needs.
        if self.osr_pinned.is_some() || self.osr_exit.is_some() {
            return Err("mkclosure inside an OSR region has no re-entry encoding".into());
        }
        let (environment, kind) = stack.pop().ok_or("stack underflow at mkclosure")?;
        if kind != JitKind::Object {
            return Err(format!("mkclosure expects an Object environment, found {kind:?}"));
        }
        // The environment is a managed reference the frame now holds until the
        // closure is called, across any number of safepoints: a stack-map value,
        // or a collection leaves the closure pointing at a stale address.
        self.builder.declare_value_needs_stack_map(environment);

        // The rid word. `iconst` is not deduplicated while the function is being
        // built (the e-graph runs later, over code this side table no longer
        // keys into), so two `mkclosure` of the same method still get distinct
        // SSA values and therefore distinct environments. `any.rs::fresh_tag`
        // relies on the same property.
        let value = self.builder.ins().iconst(types::I64, i64::from(rid));
        self.fn_envs.insert(value, environment);
        stack.push((value, JitKind::Function));
        Ok(())
    }
}
