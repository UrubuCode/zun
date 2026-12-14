//! The generic host-helper call path: the importer's default arm for an opcode
//! the code generator does not open-code but the master opcode table gives a
//! helper for ([`zun_il::Opcode::host_helper`]).
//!
//! This generalises the shape `translate/dynamic.rs` wrote by hand for
//! `lddyn`/`stdyn`: call the runtime entry that runs Tier 0's own code, at a
//! published safepoint, then check the pending-exception slot. The difference is
//! that nothing here is per-opcode — what to call, whether it can collect and
//! whether it can throw are read off the table row, so a new row is a lowering.
//!
//! What it buys: before this, an opcode with no inline lowering was simply
//! missing from `eligible.rs`'s allowlist, and **one such opcode anywhere in a
//! method pinned the whole method to Tier 0** (21 of 102 opcodes did). That is
//! not how the CLR behaves: it compiles every method and calls a helper for what
//! it does not open-code, degrading the *optimization* rather than the execution
//! engine (`vm/tieredcompilation.cpp:44-49`).
//!
//! ## The contract a row buys into
//!
//! - **`may_gc`** — the helper publishes the compiled frame around its work, so
//!   a collection taken inside it consumes this frame's registered stack map and
//!   those of every compiled caller. (The `sp`/`fp` it needs are passed to every
//!   helper, collecting or not; see the call site below for why.)
//!   Every managed reference the frame keeps using
//!   is already a stack-map value at its definition site (`translate/mod.rs`
//!   declares `Object`/`Array`/`String` values and `any` payloads as they are
//!   produced), so a Cranelift stack map is emitted *at this call* for all of
//!   them; the result reference is declared here, before anything else can
//!   collect.
//! - **`may_throw`** — the post-call pending check runs, routing a throw to the
//!   enclosing handlers or to the exceptional exit exactly as a bridged callee's
//!   throw is routed. The dispatch and exit blocks `route_pending_check` builds
//!   are already marked cold.
//!
//! The arm deliberately refuses any shape it was not written for (an inline
//! operand, popped operands, a result other than one object reference) instead
//! of guessing; `zun_il`'s `host_helper_agrees_with_the_row` fails first, at
//! compile time of the table, so the refusal here is a second line only.

use super::*;

use zun_il::{HelperResult, HostHelper};

impl Translator<'_> {
    pub(crate) fn op_host_helper(
        &mut self,
        instr: &zun_il::Instruction,
        helper: HostHelper,
        i: usize,
        stack: &mut Vec<Slot>,
        block_sigs: &mut HashMap<Block, Vec<JitKind>>,
        offset_of_index: &[usize],
        index_of_offset: &BTreeMap<usize, usize>,
    ) -> Result<(), String> {
        if instr.operand != Operand::None {
            return Err(format!(
                "host helper {} takes no inline operand",
                helper.symbol
            ));
        }
        if helper.may_throw && !self.bridge_enabled {
            // Without the bridge there is no pending-exception slot to route a
            // throw through, so the method stays on Tier 0.
            return Err(format!(
                "host helper {} can throw and needs the interpreter bridge",
                helper.symbol
            ));
        }

        // Every host helper takes the calling frame's `sp`/`fp`, whatever its
        // `may_gc` says, so that one `extern "C"` shape serves them all.
        //
        // This was measured the hard way: with the arguments conditional on
        // `may_gc`, `realm.global` was declared `may_gc: false` while its thunk
        // still took `(sp, fp)`, so the call passed none and the thunk published
        // a frame at two garbage registers — `zun.exe run` segfaulted on the
        // first program that used `globalThis` in a compiled loop. Nothing on
        // either side of an FFI boundary can catch that mismatch, so the shape
        // is fixed instead of derived; two argument registers on a helper that
        // never collects is the price.
        let sp = self.builder.ins().get_stack_pointer(types::I64);
        let fp = self.builder.ins().get_frame_pointer(types::I64);
        let params: &[Type] = &[types::I64, types::I64];
        let args = vec![sp, fp];
        let rets: &[Type] = match helper.result {
            HelperResult::None => &[],
            HelperResult::Object => &[types::I64],
        };
        let fref = self.import(helper.symbol, params, rets);
        let call = self.builder.ins().call(fref, &args);

        match helper.result {
            HelperResult::None => {}
            HelperResult::Object => {
                let value = self.builder.inst_results(call)[0];
                // A freshly allocated managed reference: a root from the moment
                // it exists, so the next safepoint relocates it rather than
                // leaving the frame holding a stale address.
                self.builder.declare_value_needs_stack_map(value);
                stack.push((value, JitKind::Object));
            }
        }

        if helper.may_throw {
            self.route_pending_check(
                block_sigs,
                stack,
                offset_of_index[i],
                index_of_offset,
                true,
            )?;
        }
        Ok(())
    }
}
