//! The `Throw` opcode and the post-call pending-exception protocol. Extracted
//! verbatim from `translate/mod.rs`: the same-frame throw lowering, the lazily
//! created exceptional-exit block (`exc_exit_block`/`finish_exc_exit`), the
//! after-call routing check (`after_call_pending_check`), its `rebuild_stack`
//! helper, and the `route_pending` import. `finish_exc_exit` is still called
//! exactly once by the dispatcher after the main loop.

use super::*;

impl Translator<'_> {
    pub(crate) fn op_throw(
        &mut self,
        i: usize,
        stack: &mut Vec<Slot>,
        block_sigs: &mut HashMap<Block, Vec<JitKind>>,
        offset_of_index: &[usize],
        index_of_offset: &BTreeMap<usize, usize>,
    ) -> Result<(), String> {
        let Some((exc, exc_kind)) = stack.pop() else {
            // Only unreachable code reaches a `throw`/`rethrow` with nothing on the stack (the
            // verifier guarantees a reachable one has its operand): `rethrow` after a
            // `return` in a `finally` is the usual case. The block needs a terminator.
            let exit = self.exc_exit_block();
            self.builder.ins().jump(exit, &[]);
            return Ok(());
        };
        let throw_off = offset_of_index[i];
        if self.bridge_enabled {
            // `throw` and `rethrow` both route from their own pc, exactly as Tier 0's
            // `op_throw`/`op_rethrow` do through `route_exception`. The value is parked in
            // the pending slot (a GC root, rewritten when the object moves) and the
            // shared dispatch picks the handler.
            if exc_kind != JitKind::Object {
                return Err("throw of a value that is not an object".into());
            }
            self.builder.declare_value_needs_stack_map(exc);
            let addr = self
                .builder
                .ins()
                .iconst(types::I64, self.pending_slot_addr as i64);
            self.builder
                .ins()
                .store(MemFlags::trusted(), exc, addr, 0);
            return self.emit_dispatch(block_sigs, exc, throw_off, index_of_offset, false, false);
        }
        // No bridge (no pending slot): a same-frame throw branches to the innermost
        // enclosing handler (smallest region, as the interpreter picks), carrying only
        // the thrown value — the interpreter clears the operand stack and pushes the
        // exception before entering the handler. Eligibility guarantees one exists.
        let handler = self
            .handlers
            .iter()
            .filter(|h| h.try_start as usize <= throw_off && throw_off < h.try_end as usize)
            .min_by_key(|h| h.try_end - h.try_start)
            .ok_or("throw has no enclosing handler")?;
        let target_idx = *index_of_offset
            .get(&(handler.handler_start as usize))
            .ok_or("handler start not on an instruction boundary")?;
        let target = *self
            .blocks
            .get(&target_idx)
            .ok_or("handler block missing")?;
        if matches!(exc_kind, JitKind::Object | JitKind::Array | JitKind::String) {
            self.builder.declare_value_needs_stack_map(exc);
        }
        let args = self.thread_edge(block_sigs, target, &[(exc, exc_kind)]);
        self.builder.ins().jump(target, &args);
        Ok(())
    }

    /// The handlers whose protected interval contains `offset`, in the order Tier 0
    /// tries them: the smallest interval first, ties in table order (`min_by_key`
    /// returns the first minimum, and the sort is stable).
    pub(crate) fn enclosing_handlers(&self, offset: usize) -> Vec<zun_module::ExceptionHandler> {
        let mut found: Vec<_> = self
            .handlers
            .iter()
            .filter(|h| (h.try_start as usize) <= offset && offset < h.try_end as usize)
            .copied()
            .collect();
        found.sort_by_key(|h| h.try_end - h.try_start);
        found
    }

    /// Give every handler's entry block its `[exception]` signature up front, so a
    /// handler no edge reaches (nothing in its region can raise) is still a
    /// well-formed block.
    pub(crate) fn declare_handler_blocks(
        &mut self,
        block_sigs: &mut HashMap<Block, Vec<JitKind>>,
        index_of_offset: &BTreeMap<usize, usize>,
    ) -> Result<(), String> {
        if !self.bridge_enabled {
            return Ok(());
        }
        let starts: Vec<usize> = self.handlers.iter().map(|h| h.handler_start as usize).collect();
        for start in starts {
            let &idx = index_of_offset
                .get(&start)
                .ok_or("handler start not on an instruction boundary")?;
            let Some(&block) = self.blocks.get(&idx) else {
                continue;
            };
            if let std::collections::hash_map::Entry::Vacant(e) = block_sigs.entry(block) {
                let param = self.builder.append_block_param(block, types::I64);
                self.builder.declare_value_needs_stack_map(param);
                e.insert(vec![JitKind::Object]);
            }
        }
        Ok(())
    }

    /// Route the exception in `pending` (an object address, nonzero) raised at IL
    /// `offset`, ending the current block. The enclosing handlers are tried in Tier 0's
    /// order: a catch-all or `finally` takes it unconditionally, a typed catch asks
    /// `zun_jit_route_pending` (the shared base-chain walk), and a handler that does not
    /// match falls to the next. A taken handler clears the pending slot and receives the
    /// object as its only stack entry; with none, the throw stays pending and the frame
    /// takes its exceptional exit. `maybe_fault`: the slot may hold the fault sentinel,
    /// which no handler claims.
    pub(crate) fn emit_dispatch(
        &mut self,
        block_sigs: &mut HashMap<Block, Vec<JitKind>>,
        pending: Value,
        offset: usize,
        index_of_offset: &BTreeMap<usize, usize>,
        maybe_fault: bool,
        from_null: bool,
    ) -> Result<(), String> {
        let candidates = self.enclosing_handlers(offset);
        let exit = if from_null {
            self.null_exit_block()
        } else {
            self.exc_exit_block()
        };
        if candidates.is_empty() {
            self.builder.ins().jump(exit, &[]);
            return Ok(());
        }
        self.builder.declare_value_needs_stack_map(pending);
        if maybe_fault {
            let sentinel = self
                .builder
                .ins()
                .iconst(types::I64, crate::PENDING_FAULT_SENTINEL as i64);
            let is_object = self
                .builder
                .ins()
                .icmp(IntCC::UnsignedGreaterThan, pending, sentinel);
            let go = self.builder.create_block();
            self.builder.ins().brif(is_object, go, &[], exit, &[]);
            self.builder.switch_to_block(go);
        }
        for handler in candidates {
            let &idx = index_of_offset
                .get(&(handler.handler_start as usize))
                .ok_or("handler start not on an instruction boundary")?;
            let target = *self.blocks.get(&idx).ok_or("handler block missing")?;
            let unconditional =
                handler.kind == zun_module::HandlerKind::Finally || handler.catch_type.is_none();
            if unconditional {
                let addr = self
                    .builder
                    .ins()
                    .iconst(types::I64, self.pending_slot_addr as i64);
                let zero = self.builder.ins().iconst(types::I64, 0);
                self.builder
                    .ins()
                    .store(MemFlags::trusted(), zero, addr, 0);
                let args = self.thread_edge(block_sigs, target, &[(pending, JitKind::Object)]);
                self.builder.ins().jump(target, &args);
                return Ok(());
            }
            let catch_rid = handler.catch_type.map_or(0, |token| token.rid());
            let fref = self.route_pending_fref();
            let crid = self.builder.ins().iconst(types::I64, catch_rid as i64);
            let call = self.builder.ins().call(fref, &[crid]);
            let caught = self.builder.inst_results(call)[0];
            self.builder.declare_value_needs_stack_map(caught);
            let zero = self.builder.ins().iconst(types::I64, 0);
            let hit_flag = self.builder.ins().icmp(IntCC::NotEqual, caught, zero);
            let hit = self.builder.create_block();
            let miss = self.builder.create_block();
            self.builder.ins().brif(hit_flag, hit, &[], miss, &[]);
            self.builder.switch_to_block(hit);
            let args = self.thread_edge(block_sigs, target, &[(caught, JitKind::Object)]);
            self.builder.ins().jump(target, &args);
            self.builder.switch_to_block(miss);
        }
        self.builder.ins().jump(exit, &[]);
        Ok(())
    }

    pub(crate) fn route_pending_fref(&mut self) -> cranelift_codegen::ir::FuncRef {
        // (catch type rid) -> caught object handle, or 0
        self.import("zun_jit_route_pending", &[types::I64], &[types::I64])
    }

    /// Leave the method with a `RangeError` when the stack is nearly used up.
    pub(crate) fn emit_stack_check(&mut self) {
        let cell = self
            .builder
            .ins()
            .iconst(types::I64, zun_gc::stack_limit_cell_addr() as i64);
        let limit = self.builder.ins().load(types::I64, MemFlags::trusted(), cell, 0);
        let here = self.builder.ins().get_stack_pointer(types::I64);
        let low = self.builder.ins().icmp(IntCC::UnsignedLessThan, here, limit);
        let (exhausted, go) = (self.builder.create_block(), self.builder.create_block());
        self.builder.set_cold_block(exhausted);
        self.builder.ins().brif(low, exhausted, &[], go, &[]);
        self.builder.switch_to_block(exhausted);
        let fref = self.import("zun_jit_null_deref", &[types::I64; 4], &[]);
        let kind = self.builder.ins().iconst(types::I64, crate::STACK_EXHAUSTED);
        let none = self.builder.ins().iconst(types::I64, 0);
        let frame = self.builder.ins().get_frame_pointer(types::I64);
        self.builder.ins().call(fref, &[kind, none, here, frame]);
        // (The shared exceptional exit has its body by now.)
        self.return_unused_value();
        self.builder.switch_to_block(go);
    }

    /// The method's single exceptional-exit block (created lazily). Its body is
    /// emitted by [`Self::finish_exc_exit`] after the main translation, so this
    /// only needs to hand back the block to branch to.
    pub(crate) fn exc_exit_block(&mut self) -> Block {
        // In an OSR region this is the same exit a null dereference takes: the locals are
        // stored and `OSR_THROW` returned, so the interpreter throws the pending
        // exception. It throws at the pc of the **back-edge branch that entered native
        // code** -- `route_exception(…, next - size, …)` in `zun_interp` -- not at the
        // loop header and not at the faulting pc.
        //
        // That imprecision is unobservable only because every pc in the region has the
        // same enclosing handlers as the header, which is exactly what
        // `osr_region_handlers_ok` (eligible.rs) guarantees: a handler must be disjoint
        // from the region or wholly enclose it. So routing at any pc of the region picks
        // the same handler the faulting pc would.
        //
        // A loop wholly inside a `try` therefore *is* admitted (it enclosed the region),
        // and Tier 0 routes to that handler correctly; region mode passes no handlers of
        // its own so every throw takes this exit. A handler *contained* in the region
        // would break the invariant and stays refused -- lifting that needs an exit that
        // carries the exact throw pc.
        self.null_exit_block()
    }

    /// The exceptional exit as reached from a null dereference. In an OSR region it
    /// stores the locals and returns [`crate::OSR_THROW`] so the interpreter, which owns
    /// the frame, throws the pending exception at the pc of the back-edge branch that
    /// entered native code (see [`Self::exc_exit_block`] for why that is sound).
    pub(crate) fn null_exit_block(&mut self) -> Block {
        if let Some(block) = self.exc_exit {
            return block;
        }
        let block = self.builder.create_block();
        self.exc_exit = Some(block);
        block
    }

    /// Emit the exceptional-exit block's body: return an ABI-shaped dummy value
    /// (never used — the pending exception the interpreter reads overrides it),
    /// leaving the pending slot set so callers up the chain also unwind.
    pub(crate) fn finish_exc_exit(&mut self, osr_out_ptr: Option<Value>) {
        let Some(block) = self.exc_exit else {
            return;
        };
        self.builder.switch_to_block(block);
        if let Some(out_ptr) = osr_out_ptr {
            // An OSR region: hand the locals back and return the throw sentinel; the
            // interpreter picks the pending exception up and throws it from the pc of
            // the back-edge branch that entered native code (`JitHook::try_loop_osr`).
            self.store_osr_locals(out_ptr);
            let sentinel = self.builder.ins().iconst(types::I64, crate::OSR_THROW as i64);
            self.builder.ins().return_(&[sentinel]);
            return;
        }
        self.return_unused_value();
    }

    /// Return a zero of the method's result type: with an exception pending no
    /// caller reads it.
    fn return_unused_value(&mut self) {
        if !self.method_returns_value {
            self.builder.ins().return_(&[]);
        } else if self.method_return_kind == JitKind::Other {
            let zero = self.builder.ins().iconst(types::I64, 0);
            self.builder.ins().return_(&[zero, zero]);
        } else {
            let zero = typed_zero(&mut self.builder, self.method_return_kind);
            self.builder.ins().return_(&[zero]);
        }
    }

    /// After a method call (when the bridge is enabled), check the pending-
    /// exception slot and route a propagated throw. If the call sits inside a
    /// protected region, route via `zun_jit_route_pending(catch_type)`: a caught
    /// throw branches to the same-frame catch block with the thrown object (and
    /// the slot is cleared by the helper), while an unmatched throw falls through
    /// to the exceptional exit (leaving it pending to propagate). Outside any
    /// region, a pending throw always goes to the exceptional exit. The non-throw
    /// path continues in a fresh block with the operand stack threaded through.
    pub(crate) fn after_call_pending_check(
        &mut self,
        block_sigs: &mut HashMap<Block, Vec<JitKind>>,
        stack: &mut Vec<Slot>,
        call_offset: usize,
        index_of_offset: &BTreeMap<usize, usize>,
    ) -> Result<(), String> {
        self.route_pending_check(block_sigs, stack, call_offset, index_of_offset, false)
    }

    /// [`Self::after_call_pending_check`], also usable right after a null
    /// dereference raised the throw (`from_null`): that one may leave an OSR region.
    pub(crate) fn route_pending_check(
        &mut self,
        block_sigs: &mut HashMap<Block, Vec<JitKind>>,
        stack: &mut Vec<Slot>,
        call_offset: usize,
        index_of_offset: &BTreeMap<usize, usize>,
        from_null: bool,
    ) -> Result<(), String> {
        if !self.bridge_enabled {
            return Ok(());
        }
        let addr = self
            .builder
            .ins()
            .iconst(types::I64, self.pending_slot_addr as i64);
        let zero = self.builder.ins().iconst(types::I64, 0);

        if !self.enclosing_handlers(call_offset).is_empty() {
            // Inside a protected region: a pending throw (rare, so the block is cold)
            // goes to the dispatch, which picks the handler as Tier 0 would.
            let pending = self
                .builder
                .ins()
                .load(types::I64, MemFlags::trusted(), addr, 0);
            let is_pending = self.builder.ins().icmp(IntCC::NotEqual, pending, zero);
            let dispatch = self.builder.create_block();
            self.builder.set_cold_block(dispatch);
            let cont = self.builder.create_block();
            let args = self.thread_edge(block_sigs, cont, stack);
            self.builder
                .ins()
                .brif(is_pending, dispatch, &[], cont, &args);
            self.builder.switch_to_block(dispatch);
            self.emit_dispatch(block_sigs, pending, call_offset, index_of_offset, true, from_null)?;
            self.builder.switch_to_block(cont);
            *stack = self.rebuild_stack(block_sigs, cont);
            return Ok(());
        }

        // No enclosing region: a pending throw propagates straight out.
        let pending = self
            .builder
            .ins()
            .load(types::I64, MemFlags::trusted(), addr, 0);
        let is_pending = self.builder.ins().icmp(IntCC::NotEqual, pending, zero);
        let cont = self.builder.create_block();
        let args = self.thread_edge(block_sigs, cont, stack);
        let exc = if from_null {
            self.null_exit_block()
        } else {
            self.exc_exit_block()
        };
        self.builder.ins().brif(is_pending, exc, &[], cont, &args);
        self.builder.switch_to_block(cont);
        *stack = self.rebuild_stack(block_sigs, cont);
        Ok(())
    }

    /// Write every local, packed, to the OSR out buffer (the loop exit and the
    /// exceptional exit both hand the frame back to the interpreter).
    pub(crate) fn store_osr_locals(&mut self, out_ptr: Value) {
        // One word per local, two (tag, payload) for an `any`.
        let mut word = 0usize;
        for slot in 0..self.local_kinds.len() {
            let kind = self.local_kinds[slot];
            if kind == JitKind::Other {
                let any = self.load_any_local(slot).expect("an any local has its variables");
                let payload = self.join_payload(any);
                self.builder
                    .ins()
                    .store(MemFlags::trusted(), any.tag, out_ptr, (word * 8) as i32);
                self.builder
                    .ins()
                    .store(MemFlags::trusted(), payload, out_ptr, (word * 8 + 8) as i32);
                word += 2;
                continue;
            }
            let v = self.builder.use_var(self.vars[slot]);
            let packed = crate::shim::pack_result(&mut self.builder, v, kind);
            self.builder
                .ins()
                .store(MemFlags::trusted(), packed, out_ptr, (word * 8) as i32);
            word += 1;
        }
    }

    /// Rebuild the operand stack from a continuation block's parameters.
    pub(crate) fn rebuild_stack(
        &mut self,
        block_sigs: &HashMap<Block, Vec<JitKind>>,
        block: Block,
    ) -> Vec<Slot> {
        match block_sigs.get(&block).cloned() {
            Some(kinds) => self.stack_from_params(block, &kinds),
            None => Vec::new(),
        }
    }
}
