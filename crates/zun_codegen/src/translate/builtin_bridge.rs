//! `CallBuiltin` through the generic bridge: any native that has no specialised
//! helper (see `builtins_table::has_specialised_lowering`).
//!
//! Lowered as one call into the runtime, `zun_jit_call_builtin`. The host answers
//! with the interpreter's own builtin entry (`zun_interp::builtin_call`), so the
//! managed-floor routes, the prototype-patch intercept and the dispatch live in
//! one place, and a native behaves as it does in Tier 0.
//!
//! The result is **always an `any`**. The native's declared return type is not
//! consulted: a native declared `Map` returns an `Any` carrier, one declared
//! `Array` returns `null` on no match, one declared `Str` can return `undefined`,
//! and an `Opaque` one is anything at all. The host inspects the actual value and
//! boxes it (a value that already is a carrier is not boxed again); the consumer
//! narrows through `unbox.any` + `conv`, as it does after `lddyn`.
//!
//! The call is a GC safepoint (a native can re-enter managed code) and a throw
//! site:
//!
//! - the operands cross the call in a stack buffer, which no stack map describes
//!   and the host consumes before anything can collect. The compiled SSA values
//!   stay in the frame's stack maps for whatever the frame keeps using afterwards,
//!   and the call passes its own `sp`/`fp` so the host publishes this frame to the
//!   collector (as every bridged call does);
//! - a throw is left in the pending-exception slot, and the frame routes it
//!   exactly as it routes a bridged callee's.

use super::any::widen_to_i64;
use super::builtins_table::is_bridgeable_builtin;
use super::*;

use crate::any_abi::{
    builtin_arg_word, builtin_buf_words, builtin_result_word, dyn_buf_byte,
    BUILTIN_ARG_KIND_WORD, BUILTIN_ARG_PAYLOAD_WORD, BUILTIN_ARG_TAG_WORD,
};

/// Byte offset of buffer `word`.
const fn at(word: usize) -> i32 {
    dyn_buf_byte(word)
}

impl Translator<'_> {
    pub(crate) fn emit_builtin_bridge(
        &mut self,
        id: u32,
        i: usize,
        stack: &mut Vec<Slot>,
        block_sigs: &mut HashMap<Block, Vec<JitKind>>,
        offset_of_index: &[usize],
        index_of_offset: &BTreeMap<usize, usize>,
    ) -> Result<(), String> {
        if !self.bridge_enabled {
            return Err("a builtin without a specialised lowering needs the interpreter bridge".into());
        }
        if !is_bridgeable_builtin(id) {
            return Err("a builtin that takes a callback is not bridged".into());
        }
        let argc = zun_natives::param_count(id);
        if stack.len() < argc {
            return Err("builtin stack underflow".into());
        }
        let args: Vec<Slot> = stack.split_off(stack.len() - argc);

        let buf_slot = self.builder.create_sized_stack_slot(StackSlotData::new(
            StackSlotKind::ExplicitSlot,
            at(builtin_buf_words(argc)) as u32,
            3,
        ));
        let buf = self.builder.ins().stack_addr(types::I64, buf_slot, 0);
        for (index, &(value, kind)) in args.iter().enumerate() {
            let base = builtin_arg_word(index);
            let kind_word = self
                .builder
                .ins()
                .iconst(types::I64, i64::from(kind.to_byte()));
            self.builder
                .ins()
                .store(MemFlags::trusted(), kind_word, buf, at(base + BUILTIN_ARG_KIND_WORD));
            let (tag, payload) = match kind {
                JitKind::Other => {
                    let any = self.any_of((value, kind))?;
                    (any.tag, self.join_payload(any))
                }
                JitKind::Function => {
                    return Err("a function value passed to a bridged builtin".into());
                }
                JitKind::Object | JitKind::Array => {
                    self.builder.declare_value_needs_stack_map(value);
                    (self.builder.ins().iconst(types::I64, 0), value)
                }
                JitKind::String => (self.builder.ins().iconst(types::I64, 0), value),
                JitKind::Bool => {
                    let bits = self.builder.ins().uextend(types::I64, value);
                    (self.builder.ins().iconst(types::I64, 0), bits)
                }
                JitKind::Num(NumKind::F64) => {
                    let bits = self.builder.ins().bitcast(types::I64, MemFlags::new(), value);
                    (self.builder.ins().iconst(types::I64, 0), bits)
                }
                JitKind::Num(NumKind::F32) => {
                    let narrow = self.builder.ins().bitcast(types::I32, MemFlags::new(), value);
                    let bits = self.builder.ins().uextend(types::I64, narrow);
                    (self.builder.ins().iconst(types::I64, 0), bits)
                }
                JitKind::Num(_) => {
                    let bits = widen_to_i64(&mut self.builder, value, kind);
                    (self.builder.ins().iconst(types::I64, 0), bits)
                }
            };
            self.builder
                .ins()
                .store(MemFlags::trusted(), tag, buf, at(base + BUILTIN_ARG_TAG_WORD));
            self.builder
                .ins()
                .store(MemFlags::trusted(), payload, buf, at(base + BUILTIN_ARG_PAYLOAD_WORD));
        }

        let fref = self.import(
            "zun_jit_call_builtin",
            &[types::I64, types::I64, types::I64, types::I64],
            &[],
        );
        let site = self.builder.ins().iconst(types::I64, i64::from(id));
        let caller_sp = self.builder.ins().get_stack_pointer(types::I64);
        let caller_fp = self.builder.ins().get_frame_pointer(types::I64);
        self.builder.ins().call(fref, &[site, buf, caller_sp, caller_fp]);

        // The host writes the result words (zero on a throw) before returning.
        let result = builtin_result_word(argc);
        let tag = self
            .builder
            .ins()
            .load(types::I64, MemFlags::trusted(), buf, at(result));
        let payload = self
            .builder
            .ins()
            .load(types::I64, MemFlags::trusted(), buf, at(result + 1));
        let any = self.any_from_words(tag, payload);
        self.push_any(stack, any);
        // A thrown value is routed like a callee's. In an OSR region it leaves the
        // region the way a null dereference does: the interpreter owns the frame
        // and raises the pending exception at the loop header.
        self.route_pending_check(block_sigs, stack, offset_of_index[i], index_of_offset, true)
    }
}
