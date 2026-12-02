//! `LoadDynamic` / `StoreDynamic`: a named property access through a receiver
//! whose layout is not known statically (an `any`, or a class reference read by
//! name).
//!
//! Lowered as one call into the runtime, `zun_jit_dyn_access`. The host answers
//! with the code Tier 0's own arms run (see `zun_interp::dynamic_member_access`),
//! so the semantics of every receiver kind -- own property, accessor, Proxy,
//! typed view, string wrapper, `__proto__`, prototype chain -- live in one place.
//! There is no inline cache and no shape test here; those are later stages.
//!
//! The call is a GC safepoint (a getter or setter runs managed code) and a
//! throw site (a getter, setter or Proxy trap can throw):
//!
//! - the receiver and the value cross the call in a stack buffer, which no
//!   stack map describes and the host consumes before anything can collect. The
//!   compiled SSA values stay in the frame's stack maps for whatever the frame
//!   keeps using afterwards, and the call passes its own `sp`/`fp` so the host
//!   publishes this frame to the collector (as every bridged call does);
//! - a throw is left in the pending-exception slot, and the frame routes it
//!   exactly as it routes a bridged callee's: to the enclosing handlers, or out
//!   through the exceptional exit.

use super::*;

use crate::any_abi::{
    dyn_buf_byte, DYN_BUF_RECEIVER_WORD, DYN_BUF_RESULT_WORD, DYN_BUF_VALUE_WORD, DYN_BUF_WORDS,
};

/// Byte offset of the tag / payload word of the carrier starting at buffer `word`.
const fn tag_at(word: usize) -> i32 {
    dyn_buf_byte(word)
}
const fn payload_at(word: usize) -> i32 {
    dyn_buf_byte(word + 1)
}

impl Translator<'_> {
    pub(crate) fn op_dynamic_access(
        &mut self,
        instr: &zun_il::Instruction,
        i: usize,
        stack: &mut Vec<Slot>,
        block_sigs: &mut HashMap<Block, Vec<JitKind>>,
        offset_of_index: &[usize],
        index_of_offset: &BTreeMap<usize, usize>,
    ) -> Result<(), String> {
        if !self.bridge_enabled {
            return Err("a dynamic access needs the interpreter bridge".into());
        }
        let name = match instr.operand {
            Operand::StringRef(index) => index,
            _ => return Err("dynamic access operand".into()),
        };
        let store = instr.opcode == Opcode::StoreDynamic;
        let value = if store {
            let slot = stack.pop().ok_or("stack underflow at stdyn")?;
            Some(self.coerce_slot(slot, JitKind::Other, "stdyn value")?)
        } else {
            None
        };
        let receiver = stack.pop().ok_or("stack underflow at a dynamic access")?;

        let buf_slot = self.builder.create_sized_stack_slot(StackSlotData::new(
            StackSlotKind::ExplicitSlot,
            dyn_buf_byte(DYN_BUF_WORDS) as u32,
            3,
        ));
        let buf = self.builder.ins().stack_addr(types::I64, buf_slot, 0);
        let mut site = (i64::from(name) << crate::DYN_SITE_NAME_SHIFT) | if store { crate::DYN_SITE_STORE } else { 0 };
        match receiver.1 {
            JitKind::Other => {
                let any = self.any_of(receiver)?;
                let payload = self.join_payload(any);
                self.builder
                    .ins()
                    .store(MemFlags::trusted(), any.tag, buf, tag_at(DYN_BUF_RECEIVER_WORD));
                self.builder.ins().store(MemFlags::trusted(), payload, buf, payload_at(DYN_BUF_RECEIVER_WORD));
            }
            JitKind::Object => {
                // A class reference (or a null one: the host reads a zero word as
                // `null` and raises Tier 0's own TypeError).
                self.builder.declare_value_needs_stack_map(receiver.0);
                self.builder
                    .ins()
                    .store(MemFlags::trusted(), receiver.0, buf, payload_at(DYN_BUF_RECEIVER_WORD));
                site |= crate::DYN_SITE_OBJECT_RECEIVER;
            }
            other => return Err(format!("dynamic access on a {other:?} receiver")),
        }
        if let Some(value) = value {
            let any = self.any_of(value)?;
            let payload = self.join_payload(any);
            self.builder
                .ins()
                .store(MemFlags::trusted(), any.tag, buf, tag_at(DYN_BUF_VALUE_WORD));
            self.builder.ins().store(MemFlags::trusted(), payload, buf, payload_at(DYN_BUF_VALUE_WORD));
        }

        let fref = self.import(
            "zun_jit_dyn_access",
            &[types::I64, types::I64, types::I64, types::I64],
            &[],
        );
        let site = self.builder.ins().iconst(types::I64, site);
        let caller_sp = self.builder.ins().get_stack_pointer(types::I64);
        let caller_fp = self.builder.ins().get_frame_pointer(types::I64);
        self.builder.ins().call(fref, &[site, buf, caller_sp, caller_fp]);

        // The host writes the result words (zero on a throw) before returning.
        let tag = self
            .builder
            .ins()
            .load(types::I64, MemFlags::trusted(), buf, tag_at(DYN_BUF_RESULT_WORD));
        let payload = self
            .builder
            .ins()
            .load(types::I64, MemFlags::trusted(), buf, payload_at(DYN_BUF_RESULT_WORD));
        let any = self.any_from_words(tag, payload);
        self.push_any(stack, any);
        // A thrown value is routed like a callee's. In an OSR region it leaves the
        // region the way a null dereference does: the interpreter owns the frame
        // and raises the pending exception at the loop header.
        self.route_pending_check(block_sigs, stack, offset_of_index[i], index_of_offset, true)
    }
}
