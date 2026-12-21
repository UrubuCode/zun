//! Object and static-field opcodes (`NewObj`, `CastClass`,
//! `LoadStatic`, `StoreStatic`) and their metadata/`FuncRef` helpers
//! (`alloc_fref`, `field_info`, `static_info`, `static_get_fref`,
//! `static_set_fref`, `type_field_range`). Extracted verbatim from
//! `translate/mod.rs`; `LoadField`/`StoreField` stay inline in the dispatcher
//! and call `field_info`/`store_ref_fref` across the module boundary.

use super::*;

impl Translator<'_> {
    pub(crate) fn op_new_obj(
        &mut self,
        instr: &zun_il::Instruction,
        stack: &mut Vec<Slot>,
    ) -> Result<(), String> {
        let type_rid = match instr.operand {
            Operand::Token(t) => t.rid(),
            _ => return Err("newobj operand".into()),
        };
        let (field_start, count) = type_field_range(self.zm, type_rid)?;
        // Pop field initializers (last pushed = last field).
        if stack.len() < count {
            return Err("stack underflow at newobj".into());
        }
        let args: Vec<Slot> = stack.split_off(stack.len() - count);
        // A `null` (an `Object`-kind zero) may only initialize a class-reference field.
        for (i, &(_, kind)) in args.iter().enumerate() {
            // An `any` initializer has no object slot to agree with: it is
            // stored through the heap's side table after the allocation, below.
            if kind == JitKind::Other {
                continue;
            }
            let field = self
                .zm
                .tables
                .field_defs
                .get(field_start as usize + i - 1)
                .ok_or("newobj field")?;
            require_reference_agreement(kind, JitKind::from_byte(field.kind), "newobj")?;
        }
        // Allocation may reach the GC. Keep reference-valued
        // initializers live while the new object is being built.
        for &(value, kind) in &args {
            if kind == JitKind::Object {
                self.builder.declare_value_needs_stack_map(value);
            }
        }
        // ptr = zun_rt_alloc(type_rid, count, caller_sp, caller_fp)
        let alloc = self.alloc_fref();
        let trid = self.builder.ins().iconst(types::I32, type_rid as i64);
        let nfields = self.builder.ins().iconst(types::I64, count as i64);
        let caller_sp = self.builder.ins().get_stack_pointer(types::I64);
        let caller_fp = self.builder.ins().get_frame_pointer(types::I64);
        let inst = self
            .builder
            .ins()
            .call(alloc, &[trid, nfields, caller_sp, caller_fp]);
        let ptr = self.builder.inst_results(inst)[0];
        self.builder.declare_value_needs_stack_map(ptr);
        // Store each field as a full i64 slot (same encoding the
        // interpreter uses), at the shared core layout offset.
        for (i, (val, kind)) in args.into_iter().enumerate() {
            // Keyed on the **field**, not on the value: `class C { f: any = 5 }`
            // pushes a number for an `any` field, and that still belongs in the
            // side table rather than the object's slot.
            let field_is_any = self
                .zm
                .tables
                .field_defs
                .get((field_start as usize + i).wrapping_sub(1))
                .is_some_and(|f| f.kind == zun_il::FIELD_ANY);
            if field_is_any {
                // The side table, through the same thunk `stfld` uses and the
                // same `Heap::store_any_field` Tier 0 runs. `undefined` is the
                // absence of an entry, so a carrier that is `undefined` could
                // be skipped; it is stored anyway, because `box_any` of an
                // explicit `undefined` and a never-written field are the same
                // observable state and the extra store keeps the two paths
                // from having to agree about which one this was.
                let any = if kind == JitKind::Other {
                    self.any_of((val, kind))?
                } else {
                    self.box_to_any(val, kind)?
                };
                let payload = self.join_payload(any);
                let store = self.import(
                    "zun_jit_store_any_field",
                    &[types::I64, types::I64, types::I64, types::I64],
                    &[],
                );
                let field = self.builder.ins().iconst(types::I64, i as i64);
                self.builder
                    .ins()
                    .call(store, &[ptr, field, any.tag, payload]);
            } else if kind == JitKind::Object {
                let store = self.store_ref_fref();
                let field = self.builder.ins().iconst(types::I64, i as i64);
                self.builder.ins().call(store, &[ptr, field, val]);
            } else {
                let raw = crate::shim::pack_result(&mut self.builder, val, kind);
                let off = zun_core::field_offset(i) as i32;
                self.builder.ins().store(MemFlags::trusted(), raw, ptr, off);
            }
        }
        stack.push((ptr, JitKind::Object));
        Ok(())
    }

    /// `castclass <class>`: the operand is `null` or an instance of the class (or a
    /// subclass), else Tier 0's `TypeError`. The operand is a typed reference or an
    /// `any`; the result is always an `Object`.
    ///
    /// The hot cases are inline and allocate nothing: `null` passes, and a header
    /// test (`branch_on_layout`, the check `callvirt` already makes: the exact class,
    /// else the ancestor table of the receiver's own class) accepts the class and its
    /// subclasses. Everything else -- a wrong class, a primitive in an `any`, a
    /// built-in object -- takes one cold call, `zun_jit_cast_class`, which runs Tier
    /// 0's own check and builds Tier 0's own error, so a failing cast throws exactly
    /// what the interpreter throws. A throw is routed like a callee's. The helper is a
    /// safepoint: the values live across it are the frame's stack-map values.
    ///
    /// The result is recorded as an instance of the class, so a field read or
    /// method call on it needs no layout check of its own.
    pub(crate) fn op_cast_class(
        &mut self,
        instr: &zun_il::Instruction,
        i: usize,
        stack: &mut Vec<Slot>,
        block_sigs: &mut HashMap<Block, Vec<JitKind>>,
        offset_of_index: &[usize],
        index_of_offset: &BTreeMap<usize, usize>,
    ) -> Result<(), String> {
        if !self.bridge_enabled {
            // Without a host there is no one to build the error of a failing cast.
            return Err("castclass needs the interpreter bridge".into());
        }
        let target = match instr.operand {
            Operand::Token(token) if token.table() == Some(zun_metadata::TableKind::TypeDef) => {
                token.rid()
            }
            _ => return Err("castclass operand".into()),
        };
        let value = stack.pop().ok_or("stack underflow")?;
        let below: Vec<Slot> = stack.clone();
        let with = |result: Value| -> Vec<Slot> {
            let mut edge = below.clone();
            edge.push((result, JitKind::Object));
            edge
        };
        let object_tag = zun_core::AnyTag::MANAGED_REFERENCE as i64;

        let merge = self.builder.create_block();
        let check = self.builder.create_block();
        let cold = self.builder.create_block();
        self.builder.set_cold_block(cold);

        // `(tag, payload)` is what the cold call takes; `object` is the address the
        // header test reads once the value is known to be a non-null object.
        let (tag, payload, object) = match value.1 {
            JitKind::Object => {
                self.builder.declare_value_needs_stack_map(value.0);
                let tag = self.builder.ins().iconst(types::I64, object_tag);
                // `null` is a zero handle and passes the cast.
                let edge = self.thread_edge(block_sigs, merge, &with(value.0));
                self.builder.ins().brif(value.0, check, &[], merge, &edge);
                (tag, value.0, value.0)
            }
            JitKind::Other => {
                let any = self.any_of(value)?;
                let payload = self.join_payload(any);
                let is_object = self.builder.ins().icmp_imm(IntCC::Equal, any.tag, object_tag);
                let has_object = self.builder.create_block();
                let not_object = self.builder.create_block();
                self.builder.ins().brif(is_object, has_object, &[], not_object, &[]);
                // An object tag with no address is Tier 0's `BadToken`, which the
                // cold call reproduces.
                self.builder.switch_to_block(has_object);
                self.builder.ins().brif(any.obj, check, &[], cold, &[]);
                // A `null` in an `any` passes as a null reference; every other tag
                // is the cold call's TypeError.
                self.builder.switch_to_block(not_object);
                let is_null = self.builder.ins().icmp_imm(
                    IntCC::Equal,
                    any.tag,
                    zun_core::AnyTag::Null as i64,
                );
                let zero = self.builder.ins().iconst(types::I64, 0);
                let edge = self.thread_edge(block_sigs, merge, &with(zero));
                self.builder.ins().brif(is_null, merge, &edge, cold, &[]);
                (any.tag, payload, any.obj)
            }
            other => return Err(format!("castclass of a {other:?} value")),
        };

        self.builder.switch_to_block(check);
        let (typed, foreign) = self.branch_on_layout(object, target);
        self.builder.switch_to_block(typed);
        let edge = self.thread_edge(block_sigs, merge, &with(object));
        self.builder.ins().jump(merge, &edge);
        self.builder.switch_to_block(foreign);
        self.builder.ins().jump(cold, &[]);

        self.builder.switch_to_block(cold);
        let fref = self.import(
            "zun_jit_cast_class",
            &[types::I64, types::I64, types::I64, types::I64, types::I64],
            &[types::I64],
        );
        let target_c = self.builder.ins().iconst(types::I64, i64::from(target));
        let caller_sp = self.builder.ins().get_stack_pointer(types::I64);
        let caller_fp = self.builder.ins().get_frame_pointer(types::I64);
        let call = self
            .builder
            .ins()
            .call(fref, &[tag, payload, target_c, caller_sp, caller_fp]);
        let result = self.builder.inst_results(call)[0];
        self.builder.declare_value_needs_stack_map(result);
        let mut after = with(result);
        self.route_pending_check(block_sigs, &mut after, offset_of_index[i], index_of_offset, true)?;
        let edge = self.thread_edge(block_sigs, merge, &after);
        self.builder.ins().jump(merge, &edge);

        self.builder.switch_to_block(merge);
        *stack = self.rebuild_stack(block_sigs, merge);
        if let Some(&(result, _)) = stack.last() {
            self.known_classes.created(result, target);
        }
        Ok(())
    }

    pub(crate) fn op_load_static(
        &mut self,
        instr: &zun_il::Instruction,
        stack: &mut Vec<Slot>,
    ) -> Result<(), String> {
        let (kind, owner, field) = self.static_info(&instr.operand)?;
        if self.static_inline_f64(kind, field) {
            let v = self.inline_load_static_f64(owner, field);
            stack.push((v, kind));
            return Ok(());
        }
        let get = self.static_get_fref();
        let owner_c = self.builder.ins().iconst(types::I64, owner as i64);
        let field_c = self.builder.ins().iconst(types::I64, field as i64);
        let kind_c = self.builder.ins().iconst(types::I64, kind.to_byte() as i64);
        let call = self.builder.ins().call(get, &[owner_c, field_c, kind_c]);
        let raw = self.builder.inst_results(call)[0];
        let v = crate::shim::unpack_arg(&mut self.builder, raw, kind);
        if matches!(kind, JitKind::Object | JitKind::Array) {
            self.builder.declare_value_needs_stack_map(v);
        }
        stack.push((v, kind));
        Ok(())
    }

    pub(crate) fn op_store_static(
        &mut self,
        instr: &zun_il::Instruction,
        stack: &mut Vec<Slot>,
    ) -> Result<(), String> {
        let (kind, owner, field) = self.static_info(&instr.operand)?;
        let (val, _) = stack.pop().ok_or("stack underflow")?;
        if self.static_inline_f64(kind, field) {
            self.inline_store_static_f64(owner, field, val);
            stack.push((val, kind));
            return Ok(());
        }
        if matches!(kind, JitKind::Object | JitKind::Array) {
            self.builder.declare_value_needs_stack_map(val);
        }
        let raw = crate::shim::pack_result(&mut self.builder, val, kind);
        let set = self.static_set_fref();
        let owner_c = self.builder.ins().iconst(types::I64, owner as i64);
        let field_c = self.builder.ins().iconst(types::I64, field as i64);
        let kind_c = self.builder.ins().iconst(types::I64, kind.to_byte() as i64);
        self.builder
            .ins()
            .call(set, &[owner_c, field_c, raw, kind_c]);
        stack.push((val, kind)); // stsfld leaves the stored value
        Ok(())
    }


    /// Whether a static access of `kind` on `field` is lowered inline: only an
    /// `f64` field, on a little-endian JIT (not AOT, which has no thread cell),
    /// whose RID the flat store indexes. Everything else takes the helper.
    fn static_inline_f64(&self, kind: JitKind, field: u32) -> bool {
        self.statics_cell_addr != 0
            && cfg!(target_endian = "little")
            && zun_gc::STATIC_SLOT_STATE_OFFSET == zun_gc::STATIC_SLOT_OWNER_OFFSET + 4
            && matches!(kind, JitKind::Num(NumKind::F64))
            && field <= zun_gc::STATIC_MAX_FLAT_FIELD
    }

    /// Emit the shared prefix of an inline static access: the thread cell, the
    /// chunk table, the chunk for `field` (any null branches to `slow`). Leaves
    /// the builder in a block holding the chunk pointer, and returns it with the
    /// slot byte offset inside the chunk.
    fn static_slot_prefix(&mut self, field: u32, slow: Block) -> (Value, i32) {
        let cell = self
            .builder
            .ins()
            .iconst(types::I64, self.statics_cell_addr as i64);
        let table = self.builder.ins().load(types::I64, MemFlags::trusted(), cell, 0);
        let have_chunk_table = self.builder.create_block();
        self.builder.ins().brif(table, have_chunk_table, &[], slow, &[]);
        self.builder.switch_to_block(have_chunk_table);
        self.builder.seal_block(have_chunk_table);
        let chunk_index = (field >> zun_gc::STATIC_CHUNK_BITS) as i32;
        let chunk = self
            .builder
            .ins()
            .load(types::I64, MemFlags::trusted(), table, chunk_index * 8);
        let have_chunk = self.builder.create_block();
        self.builder.ins().brif(chunk, have_chunk, &[], slow, &[]);
        self.builder.switch_to_block(have_chunk);
        self.builder.seal_block(have_chunk);
        let in_chunk = (field & ((1 << zun_gc::STATIC_CHUNK_BITS) - 1)) as usize;
        (chunk, (in_chunk * zun_gc::STATIC_SLOT_SIZE) as i32)
    }

    /// `ldsfld` of an `f64` static: load tag and payload straight out of the
    /// flat store when the slot belongs to this owner and holds a float; a cold
    /// block calls the helper for every other case (unset, other owner, other
    /// tag).
    fn inline_load_static_f64(&mut self, owner: u32, field: u32) -> Value {
        let slow = self.builder.create_block();
        let merge = self.builder.create_block();
        self.builder.append_block_param(merge, types::F64);
        self.builder.set_cold_block(slow);

        let (chunk, slot) = self.static_slot_prefix(field, slow);
        let flags = MemFlags::trusted();
        // Owner (low half) and state (high half) are adjacent: one compare.
        let word = self.builder.ins().load(
            types::I64,
            flags,
            chunk,
            slot + zun_gc::STATIC_SLOT_OWNER_OFFSET as i32,
        );
        let expected = ((zun_gc::STATIC_SLOT_SET as i64) << 32) | owner as i64;
        let expected = self.builder.ins().iconst(types::I64, expected);
        let owned_and_set = self.builder.ins().icmp(IntCC::Equal, word, expected);
        let tag = self.builder.ins().uload8(
            types::I32,
            flags,
            chunk,
            slot + zun_gc::STATIC_SLOT_TAG_OFFSET as i32,
        );
        let float_tag = self
            .builder
            .ins()
            .icmp_imm(IntCC::Equal, tag, zun_core::AnyTag::Float as u8 as i64);
        let hit = self.builder.ins().band(owned_and_set, float_tag);
        let payload = self.builder.ins().load(
            types::F64,
            flags,
            chunk,
            slot + zun_gc::STATIC_SLOT_PAYLOAD_OFFSET as i32,
        );
        self.builder
            .ins()
            .brif(hit, merge, &[BlockArg::from(payload)], slow, &[]);

        self.builder.switch_to_block(slow);
        self.builder.seal_block(slow);
        let get = self.static_get_fref();
        let owner_c = self.builder.ins().iconst(types::I64, owner as i64);
        let field_c = self.builder.ins().iconst(types::I64, field as i64);
        let kind = JitKind::Num(NumKind::F64);
        let kind_c = self.builder.ins().iconst(types::I64, kind.to_byte() as i64);
        let call = self.builder.ins().call(get, &[owner_c, field_c, kind_c]);
        let raw = self.builder.inst_results(call)[0];
        let value = crate::shim::unpack_arg(&mut self.builder, raw, kind);
        self.builder.ins().jump(merge, &[BlockArg::from(value)]);

        self.builder.switch_to_block(merge);
        self.builder.seal_block(merge);
        self.builder.block_params(merge)[0]
    }

    /// `stsfld` of an `f64` static: when the slot is already claimed by this
    /// owner (whether or not it holds a value) write tag, payload and state in
    /// place. A float holds no reference, so no barrier or root bookkeeping is
    /// involved; the cold block takes the helper (first write, other owner).
    fn inline_store_static_f64(&mut self, owner: u32, field: u32, value: Value) {
        let slow = self.builder.create_block();
        let done = self.builder.create_block();
        self.builder.set_cold_block(slow);

        let (chunk, slot) = self.static_slot_prefix(field, slow);
        let flags = MemFlags::trusted();
        let word = self.builder.ins().load(
            types::I64,
            flags,
            chunk,
            slot + zun_gc::STATIC_SLOT_OWNER_OFFSET as i32,
        );
        let low = self.builder.ins().ireduce(types::I32, word);
        let same_owner = self
            .builder
            .ins()
            .icmp_imm(IntCC::Equal, low, owner as i64);
        let high = self.builder.ins().ushr_imm(word, 32);
        let claimed = self.builder.ins().icmp_imm(IntCC::NotEqual, high, 0);
        let ok = self.builder.ins().band(same_owner, claimed);
        let fast = self.builder.create_block();
        self.builder.ins().brif(ok, fast, &[], slow, &[]);

        self.builder.switch_to_block(fast);
        self.builder.seal_block(fast);
        let tag = self
            .builder
            .ins()
            .iconst(types::I8, zun_core::AnyTag::Float as u8 as i64);
        self.builder.ins().store(
            flags,
            tag,
            chunk,
            slot + zun_gc::STATIC_SLOT_TAG_OFFSET as i32,
        );
        self.builder.ins().store(
            flags,
            value,
            chunk,
            slot + zun_gc::STATIC_SLOT_PAYLOAD_OFFSET as i32,
        );
        let set = self
            .builder
            .ins()
            .iconst(types::I32, zun_gc::STATIC_SLOT_SET as i64);
        self.builder.ins().store(
            flags,
            set,
            chunk,
            slot + zun_gc::STATIC_SLOT_STATE_OFFSET as i32,
        );
        self.builder.ins().jump(done, &[]);

        self.builder.switch_to_block(slow);
        self.builder.seal_block(slow);
        let kind = JitKind::Num(NumKind::F64);
        let raw = crate::shim::pack_result(&mut self.builder, value, kind);
        let set_fn = self.static_set_fref();
        let owner_c = self.builder.ins().iconst(types::I64, owner as i64);
        let field_c = self.builder.ins().iconst(types::I64, field as i64);
        let kind_c = self.builder.ins().iconst(types::I64, kind.to_byte() as i64);
        self.builder
            .ins()
            .call(set_fn, &[owner_c, field_c, raw, kind_c]);
        self.builder.ins().jump(done, &[]);

        self.builder.switch_to_block(done);
        self.builder.seal_block(done);
    }

    pub(crate) fn alloc_fref(&mut self) -> cranelift_codegen::ir::FuncRef {
        self.import(
            "zun_rt_alloc",
            &[types::I32, types::I64, types::I64, types::I64],
            &[types::I64],
        )
    }

    /// Resolve a field token to its `(kind, slot)` using module metadata.
    pub(crate) fn field_info(&self, operand: &Operand) -> Result<(JitKind, usize), String> {
        let rid = match operand {
            Operand::Token(t) => t.rid(),
            _ => return Err("field operand".into()),
        };
        let field = self.types.get_field(rid).ok_or("bad field token")?;
        Ok((JitKind::from_byte(field.kind), field.slot))
    }

    /// Resolve a static-field token to `(kind, owner type RID, field RID)`. The
    /// `(owner, field)` pair is the shared slot key; it is computed exactly as the
    /// interpreter's `static_field_key`, so both tiers address the same slot.
    pub(crate) fn static_info(&self, operand: &Operand) -> Result<(JitKind, u32, u32), String> {
        let field_rid = match operand {
            Operand::Token(t) => t.rid(),
            _ => return Err("static field operand".into()),
        };
        let field = self
            .zm
            .tables
            .field_defs
            .get(field_rid as usize - 1)
            .ok_or("bad static field token")?;
        let owner = self
            .zm
            .tables
            .type_defs
            .iter()
            .enumerate()
            .find(|(_, ty)| ty.field_start <= field_rid && field_rid < ty.field_end)
            .map(|(index, _)| index as u32 + 1)
            .ok_or("static field has no owner type")?;
        Ok((JitKind::from_byte(field.kind), owner, field_rid))
    }

    pub(crate) fn static_get_fref(&mut self) -> cranelift_codegen::ir::FuncRef {
        self.import(
            "zun_jit_static_get",
            &[types::I64, types::I64, types::I64],
            &[types::I64],
        )
    }

    pub(crate) fn static_set_fref(&mut self) -> cranelift_codegen::ir::FuncRef {
        self.import("zun_jit_static_set", &[types::I64; 4], &[])
    }
}

pub(crate) fn type_field_range(zm: &ZmModule, type_rid: u32) -> Result<(u32, usize), String> {
    let ty = zm
        .tables
        .type_defs
        .get(type_rid as usize - 1)
        .ok_or("bad type token")?;
    Ok((ty.field_start, (ty.field_end - ty.field_start) as usize))
}

/// What a null check guards, for the `TypeError` text (shared with Tier 0).
#[derive(Clone, Copy)]
pub(crate) enum NullDeref {
    /// `ldfld` (`storing: false`) or `stfld` (`storing: true`) of this field token.
    Field { rid: u32, storing: bool },
    /// `callvirt` of this method token.
    Call { rid: u32 },
}

impl NullDeref {
    /// The `(kind, rid)` pair `zun_jit_null_deref` takes.
    fn operands(self) -> (i64, i64) {
        match self {
            NullDeref::Field { rid, storing } => (i64::from(storing), i64::from(rid)),
            NullDeref::Call { rid } => (2, i64::from(rid)),
        }
    }
}

/// The RID of a field-token operand.
pub(crate) fn field_token_rid(operand: &Operand) -> Result<u32, String> {
    match operand {
        Operand::Token(token) => Ok(token.rid()),
        _ => Err("field operand".into()),
    }
}

/// `null` is a zero `Object` handle, so an `Object` value and a non-`Object` slot
/// (or the reverse) never agree: refusing the pair keeps a null out of an `any`,
/// array or string slot, where zero is a different thing.
pub(crate) fn require_reference_agreement(
    got: JitKind,
    want: JitKind,
    what: &str,
) -> Result<(), String> {
    if (got == JitKind::Object) != (want == JitKind::Object) {
        return Err(format!(
            "{what}: {got:?} value meets a {want:?} slot (null reference cannot be represented)"
        ));
    }
    Ok(())
}

/// A field or method receiver must be a managed reference.
pub(crate) fn require_reference_receiver(got: JitKind, what: &str) -> Result<(), String> {
    if matches!(got, JitKind::Object | JitKind::Array) {
        Ok(())
    } else {
        Err(format!("{what} receiver is a {got:?} value"))
    }
}

impl Translator<'_> {
    /// Guard a dereference of `receiver`: a zero handle is `null`, which raises the
    /// JS `TypeError` Tier 0 raises instead of reading address 0. The raise goes
    /// through the host (`zun_jit_null_deref` leaves the exception pending) and the
    /// usual after-call routing sends it to a catch in this frame or out of it. The
    /// check is a compare and a cold branch; execution continues in the new block.
    ///
    /// Without a bridge (AOT, the codegen-only tests) there is no host to build the
    /// error, so the cold path traps. A null receiver cannot be reported there, and
    /// reading address 0 would not be better.
    pub(crate) fn emit_null_check(
        &mut self,
        receiver: Value,
        what: NullDeref,
        stack: &[Slot],
        block_sigs: &mut HashMap<Block, Vec<JitKind>>,
        call_offset: usize,
        index_of_offset: &BTreeMap<usize, usize>,
    ) -> Result<(), String> {
        let proceed = self.builder.create_block();
        let slow = self.builder.create_block();
        self.builder.set_cold_block(slow);
        self.builder.ins().brif(receiver, proceed, &[], slow, &[]);

        self.builder.switch_to_block(slow);
        if self.bridge_enabled {
            let (kind, rid) = what.operands();
            let raise = self.null_deref_fref();
            let kind = self.builder.ins().iconst(types::I64, kind);
            let rid = self.builder.ins().iconst(types::I64, rid);
            let caller_sp = self.builder.ins().get_stack_pointer(types::I64);
            let caller_fp = self.builder.ins().get_frame_pointer(types::I64);
            self.builder
                .ins()
                .call(raise, &[kind, rid, caller_sp, caller_fp]);
            // The throw is pending now: route it exactly like a callee's. Its
            // continuation block is unreachable, so it only needs a terminator.
            let mut after = stack.to_vec();
            self.route_pending_check(block_sigs, &mut after, call_offset, index_of_offset, true)?;
        }
        self.builder
            .ins()
            .trap(cranelift_codegen::ir::TrapCode::unwrap_user(1));

        self.builder.switch_to_block(proceed);
        Ok(())
    }

    fn null_deref_fref(&mut self) -> cranelift_codegen::ir::FuncRef {
        // (kind, detail, caller stack pointer, caller frame pointer)
        self.import("zun_jit_null_deref", &[types::I64; 4], &[])
    }
}

impl Translator<'_> {
    /// Whether `operand` names a field of the `FIELD_ANY` kind: a dynamically
    /// typed slot whose two-word value lives in the heap's `any_fields` side
    /// table rather than in the object.
    pub(crate) fn is_any_field(&self, operand: &Operand) -> bool {
        let Operand::Token(token) = operand else {
            return false;
        };
        self.types
            .get_field(token.rid())
            .is_some_and(|field| field.kind == zun_il::FIELD_ANY)
    }

    /// `ldfld` of a `FIELD_ANY` field: push the field's `any`.
    ///
    /// Structured as the typed `ldfld` is: a null receiver raises Tier 0's
    /// `TypeError`, a receiver known to be the declaring class (or a derived one)
    /// reads the side table through `zun_jit_load_any_field`, and any other object
    /// is read by name through the interpreter, as every typed access to an object
    /// its class does not describe is.
    #[allow(dead_code)] // as `is_any_field`
    pub(crate) fn op_load_any_field(
        &mut self,
        instrs: &[zun_il::Instruction],
        i: usize,
        stack: &mut Vec<Slot>,
        block_sigs: &mut HashMap<Block, Vec<JitKind>>,
        offset_of_index: &[usize],
        index_of_offset: &BTreeMap<usize, usize>,
    ) -> Result<(), String> {
        let instr = &instrs[i];
        let (_, slot) = self.field_info(&instr.operand)?;
        let (ptr, ptr_kind) = stack.pop().ok_or("stack underflow")?;
        require_reference_receiver(ptr_kind, "ldfld")?;
        self.builder.declare_value_needs_stack_map(ptr);
        let field_rid = field_token_rid(&instr.operand)?;
        self.emit_null_check(
            ptr,
            NullDeref::Field { rid: field_rid, storing: false },
            stack,
            block_sigs,
            offset_of_index[i],
            index_of_offset,
        )?;
        // `this` was checked where the method was entered.
        let receiver_known = self.is_instance_method()
            && i > 0
            && instrs[i - 1].opcode == Opcode::LoadLocal
            && instrs[i - 1].operand == Operand::Local(0);
        let owner = self
            .field_owner(field_rid)
            .filter(|_| self.bridge_enabled && ptr_kind == JitKind::Object && !receiver_known)
            .filter(|&owner| !self.class_is_known(ptr, owner));
        let (tag, payload) = if let Some(owner) = owner {
            let (typed, foreign) = self.branch_on_layout(ptr, owner);
            let join = self.builder.create_block();
            let tag = self.builder.append_block_param(join, types::I64);
            let payload = self.builder.append_block_param(join, types::I64);
            self.builder.switch_to_block(foreign);
            let named = self.emit_foreign_access(
                crate::FOREIGN_LOAD,
                field_rid,
                &[(ptr, ptr_kind)],
                Some(JitKind::Other),
            )?;
            let mut after = stack.to_vec();
            self.route_pending_check(block_sigs, &mut after, offset_of_index[i], index_of_offset, true)?;
            self.builder.ins().jump(join, &[BlockArg::from(named[0]), BlockArg::from(named[1])]);
            self.builder.switch_to_block(typed);
            let (tag_word, payload_word) = self.emit_any_field_read(ptr, slot);
            self.builder
                .ins()
                .jump(join, &[BlockArg::from(tag_word), BlockArg::from(payload_word)]);
            self.builder.switch_to_block(join);
            (tag, payload)
        } else {
            self.emit_any_field_read(ptr, slot)
        };
        let any = self.any_from_words(tag, payload);
        self.push_any(stack, any);
        Ok(())
    }

    /// The `(tag, payload)` words `zun_jit_load_any_field` leaves for `slot` of
    /// `owner`, `undefined` when the field was never stored.
    fn emit_any_field_read(&mut self, owner: Value, slot: usize) -> (Value, Value) {
        let carrier = self.carrier_area();
        let void_tag = self.builder.ins().iconst(types::I64, zun_core::AnyTag::Void as i64);
        let zero = self.builder.ins().iconst(types::I64, 0);
        self.builder.ins().store(MemFlags::trusted(), void_tag, carrier, crate::any_abi::TAG_OFFSET);
        self.builder.ins().store(MemFlags::trusted(), zero, carrier, crate::any_abi::PAYLOAD_OFFSET);
        let load = self.import(
            "zun_jit_load_any_field",
            &[types::I64, types::I64, types::I64],
            &[types::I32],
        );
        let slot = self.builder.ins().iconst(types::I64, slot as i64);
        self.builder.ins().call(load, &[owner, slot, carrier]);
        let tag =
            self.builder.ins().load(types::I64, MemFlags::trusted(), carrier, crate::any_abi::TAG_OFFSET);
        let payload = self.builder.ins().load(
            types::I64,
            MemFlags::trusted(),
            carrier,
            crate::any_abi::PAYLOAD_OFFSET,
        );
        (tag, payload)
    }
}
