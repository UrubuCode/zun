//! Array opcodes (`ArrayLength`, `NewArray`, `ArrayPop`, `ArrayPush`) and the
//! imported array-helper `FuncRef` constructors (load/store/pop/push per kind,
//! plus `store_ref`). Extracted verbatim from `translate/mod.rs`; `LoadArray`
//! and `StoreArray` stay inline in the dispatcher and call these helpers across
//! the module boundary.

use super::*;

impl Translator<'_> {
    /// `a.length`, inline and with no call on any path.
    ///
    /// This was a host call per evaluation — a thread-local heap lookup and a
    /// hash probe of `Heap::arrays` — and `for (j = 0; j < a.length; j++)` is
    /// the commonest loop in JavaScript. Worse than its own cost: a call in a
    /// loop spills every live floating-point value, because the managed
    /// convention has no callee-saved FP register (the back-edge poll's cold
    /// call was 113 ms against 29 on `bench/loop_floor.ts` for exactly that).
    ///
    /// The lowering is **total**, so there is no cold block and nothing to
    /// merge back: `zun_jit_array_length` answers `-1` for anything that is
    /// not an array, including a null receiver, and so does this. The two
    /// guards are the first two of `emit_array_load_inline`, in the same order
    /// and for the same reason — the header read needs the address to be real.
    ///
    /// It depends on "labelled `Array`" implying "has storage", which
    /// `Heap::arrays_without_storage` is the backstop for.
    pub(crate) fn op_array_length(&mut self, stack: &mut Vec<Slot>) -> Result<(), String> {
        const ARRAY_ID: i64 = match zun_core::RuntimeKind::Array.builtin_id() {
            Some(id) => id as i64,
            None => unreachable!(),
        };
        let (array, kind) = stack.pop().ok_or("stack underflow")?;
        if kind == JitKind::Object {
            self.builder.declare_value_needs_stack_map(array);
        }
        // `ZUN_CALL_ARRAY_LEN=1` emits the host call this replaced, so one
        // binary measures both. Answers the same thing, only slower.
        if std::env::var_os("ZUN_CALL_ARRAY_LEN").is_some() {
            let length = self.array_length_fref();
            let inst = self.builder.ins().call(length, &[array]);
            let result = self.builder.inst_results(inst)[0];
            stack.push((result, JitKind::Num(NumKind::U64)));
            return Ok(());
        }
        let merge = self.builder.create_block();
        self.builder.append_block_param(merge, types::I64);
        let typed = self.builder.create_block();
        let fast = self.builder.create_block();
        let miss = self.builder.create_block();
        self.builder.set_cold_block(miss);

        let non_null = self.builder.ins().icmp_imm(IntCC::NotEqual, array, 0);
        self.builder.ins().brif(non_null, typed, &[], miss, &[]);

        self.builder.switch_to_block(typed);
        self.builder.seal_block(typed);
        let header = self
            .builder
            .ins()
            .load(types::I64, MemFlags::trusted(), array, 0);
        let rid = self.builder.ins().band_imm(header, 0xffff_ffffi64);
        let is_array = self.builder.ins().icmp_imm(IntCC::Equal, rid, ARRAY_ID);
        self.builder.ins().brif(is_array, fast, &[], miss, &[]);

        self.builder.switch_to_block(fast);
        self.builder.seal_block(fast);
        let length = self.builder.ins().load(
            types::I64,
            MemFlags::trusted(),
            array,
            (zun_core::ARRAY_LENGTH_SLOT * 8) as i32,
        );
        self.builder.ins().jump(merge, &[BlockArg::from(length)]);

        self.builder.switch_to_block(miss);
        self.builder.seal_block(miss);
        let absent = self.builder.ins().iconst(types::I64, -1);
        self.builder.ins().jump(merge, &[BlockArg::from(absent)]);

        self.builder.switch_to_block(merge);
        self.builder.seal_block(merge);
        let result = self.builder.block_params(merge)[0];
        stack.push((result, JitKind::Num(NumKind::U64)));
        Ok(())
    }

    pub(crate) fn op_new_array(&mut self, stack: &mut Vec<Slot>) -> Result<(), String> {
        let (length, length_kind) = stack.pop().ok_or("stack underflow")?;
        if !matches!(length_kind, JitKind::Num(kind) if kind.int_parts().is_some()) {
            return Err("array length must be an integer".into());
        }
        let length = match clif_ty(length_kind) {
            types::I64 => length,
            ty if ty.is_int() => self.builder.ins().uextend(types::I64, length),
            _ => return Err("array length must be an integer".into()),
        };
        let alloc = self.array_new_fref();
        let inst = self.builder.ins().call(alloc, &[length]);
        let result = self.builder.inst_results(inst)[0];
        self.builder.declare_value_needs_stack_map(result);
        stack.push((result, JitKind::Array));
        Ok(())
    }

    pub(crate) fn op_array_pop(&mut self, stack: &mut Vec<Slot>) -> Result<(), String> {
        let (array, kind) = stack.pop().ok_or("stack underflow")?;
        if !matches!(kind, JitKind::Object | JitKind::Array) {
            return Err("array pop requires an object receiver".into());
        }
        self.builder.declare_value_needs_stack_map(array);
        // As for `LoadArray`: the pop kind comes from the method return kind,
        // which in an OSR loop region is the resume PC, not the element kind.
        if self.osr_exit.is_some() {
            return Err("array pop in an OSR loop region has no known element kind".into());
        }
        let pop_u64 = self.method_return_kind == JitKind::Num(NumKind::U64);
        let pop_i64 = self.method_return_kind == JitKind::Num(NumKind::I64);
        let pop_i32 = self.method_return_kind == JitKind::Num(NumKind::I32);
        let pop_narrow = matches!(
            self.method_return_kind,
            JitKind::Num(NumKind::I8 | NumKind::U8 | NumKind::I16 | NumKind::U16)
        );
        let pop_bool = self.method_return_kind == JitKind::Bool;
        let pop_object = self.method_return_kind == JitKind::Object;
        let pop = if pop_object {
            self.array_pop_object_fref()
        } else if pop_bool {
            self.array_pop_bool_fref()
        } else if pop_u64 || pop_i64 {
            self.array_pop_u64_fref()
        } else if pop_i32 || pop_narrow {
            self.array_pop_i32_fref()
        } else {
            self.array_pop_f64_fref()
        };
        let inst = self.builder.ins().call(pop, &[array]);
        if pop_object {
            self.builder
                .declare_value_needs_stack_map(self.builder.inst_results(inst)[0]);
        }
        let result = self.builder.inst_results(inst)[0];
        if pop_narrow {
            let width = match self.method_return_kind {
                JitKind::Num(NumKind::I8 | NumKind::U8) => types::I8,
                _ => types::I16,
            };
            let result = self.builder.ins().ireduce(width, result);
            stack.push((result, self.method_return_kind));
        } else {
            stack.push((
                result,
                if pop_object {
                    JitKind::Object
                } else if pop_bool {
                    JitKind::Bool
                } else if pop_u64 {
                    JitKind::Num(NumKind::U64)
                } else if pop_i64 {
                    JitKind::Num(NumKind::I64)
                } else if pop_i32 {
                    JitKind::Num(NumKind::I32)
                } else {
                    JitKind::Num(NumKind::F64)
                },
            ));
        }
        Ok(())
    }

    pub(crate) fn op_array_push(&mut self, stack: &mut Vec<Slot>) -> Result<(), String> {
        let (value, value_kind) = stack.pop().ok_or("stack underflow")?;
        let (array, array_kind) = stack.pop().ok_or("stack underflow")?;
        if value_kind == JitKind::Other {
            if !matches!(array_kind, JitKind::Object | JitKind::Array) {
                return Err("array push requires an object receiver".into());
            }
            self.builder.declare_value_needs_stack_map(array);
            let any = self.any_of((value, value_kind))?;
            let payload = self.join_payload(any);
            let push = self.import(
                "zun_jit_array_push_any",
                &[types::I64, types::I64, types::I64],
                &[types::I64],
            );
            let inst = self.builder.ins().call(push, &[array, any.tag, payload]);
            stack.push((
                self.builder.inst_results(inst)[0],
                JitKind::Num(NumKind::I64),
            ));
            return Ok(());
        }
        let push_object = matches!(value_kind, JitKind::Object | JitKind::Array);
        let push_u64 = value_kind == JitKind::Num(NumKind::U64);
        let push_i64 = value_kind == JitKind::Num(NumKind::I64);
        let push_i32 = value_kind == JitKind::Num(NumKind::I32);
        let push_narrow = matches!(
            value_kind,
            JitKind::Num(NumKind::I8 | NumKind::U8 | NumKind::I16 | NumKind::U16)
        );
        let push_bool = value_kind == JitKind::Bool;
        if !matches!(array_kind, JitKind::Object | JitKind::Array)
            || (!push_object
                && !push_u64
                && !push_i64
                && !push_i32
                && !push_narrow
                && !push_bool
                && value_kind != JitKind::Num(NumKind::F64))
        {
            return Err("numeric array push requires object and f64/u64 value".into());
        }
        self.builder.declare_value_needs_stack_map(array);
        if push_object {
            self.builder.declare_value_needs_stack_map(value);
        }
        let push_value = if push_narrow {
            match value_kind {
                JitKind::Num(NumKind::I8 | NumKind::U8) => {
                    self.builder.ins().uextend(types::I32, value)
                }
                _ => self.builder.ins().sextend(types::I32, value),
            }
        } else {
            value
        };
        let push = if push_object {
            self.array_push_object_fref()
        } else if push_bool {
            self.array_push_bool_fref()
        } else if push_u64 || push_i64 {
            self.array_push_u64_fref()
        } else if push_i32 || push_narrow {
            self.array_push_i32_fref()
        } else {
            self.array_push_f64_fref()
        };
        let inst = self.builder.ins().call(push, &[array, push_value]);
        stack.push((
            self.builder.inst_results(inst)[0],
            JitKind::Num(NumKind::I64),
        ));
        Ok(())
    }

    pub(crate) fn array_length_fref(&mut self) -> cranelift_codegen::ir::FuncRef {
        self.import("zun_jit_array_length", &[types::I64], &[types::I64])
    }

    pub(crate) fn array_new_fref(&mut self) -> cranelift_codegen::ir::FuncRef {
        self.import("zun_jit_array_new", &[types::I64], &[types::I64])
    }

    pub(crate) fn array_load_f64_fref(&mut self) -> cranelift_codegen::ir::FuncRef {
        self.import(
            "zun_jit_array_load_f64",
            &[types::I64, types::I64],
            &[types::F64],
        )
    }

    pub(crate) fn array_load_u64_fref(&mut self) -> cranelift_codegen::ir::FuncRef {
        self.import(
            "zun_jit_array_load_u64",
            &[types::I64, types::I64],
            &[types::I64],
        )
    }

    pub(crate) fn array_load_i32_fref(&mut self) -> cranelift_codegen::ir::FuncRef {
        self.import(
            "zun_jit_array_load_i32",
            &[types::I64, types::I64],
            &[types::I32],
        )
    }

    pub(crate) fn array_load_bool_fref(&mut self) -> cranelift_codegen::ir::FuncRef {
        self.import(
            "zun_jit_array_load_bool",
            &[types::I64, types::I64],
            &[types::I32],
        )
    }

    pub(crate) fn array_load_object_fref(&mut self) -> cranelift_codegen::ir::FuncRef {
        self.import(
            "zun_jit_array_load_object",
            &[types::I64, types::I64],
            &[types::I64],
        )
    }

    pub(crate) fn array_store_f64_fref(&mut self) -> cranelift_codegen::ir::FuncRef {
        self.import(
            "zun_jit_array_store_f64",
            &[types::I64, types::I64, types::F64],
            &[types::I32],
        )
    }

    pub(crate) fn array_store_u64_fref(&mut self) -> cranelift_codegen::ir::FuncRef {
        self.import(
            "zun_jit_array_store_u64",
            &[types::I64, types::I64, types::I64],
            &[types::I32],
        )
    }

    pub(crate) fn array_store_i32_fref(&mut self) -> cranelift_codegen::ir::FuncRef {
        self.import(
            "zun_jit_array_store_i32",
            &[types::I64, types::I64, types::I32],
            &[types::I32],
        )
    }

    pub(crate) fn array_store_bool_fref(&mut self) -> cranelift_codegen::ir::FuncRef {
        self.import(
            "zun_jit_array_store_bool",
            &[types::I64, types::I64, types::I32],
            &[types::I32],
        )
    }

    pub(crate) fn array_store_object_fref(&mut self) -> cranelift_codegen::ir::FuncRef {
        self.import(
            "zun_jit_array_store_object",
            &[types::I64, types::I64, types::I64],
            &[types::I32],
        )
    }

    pub(crate) fn store_ref_fref(&mut self) -> cranelift_codegen::ir::FuncRef {
        self.import(
            "zun_jit_store_ref",
            &[types::I64, types::I64, types::I64],
            &[types::I32],
        )
    }

    pub(crate) fn array_pop_f64_fref(&mut self) -> cranelift_codegen::ir::FuncRef {
        self.import("zun_jit_array_pop_f64", &[types::I64], &[types::F64])
    }

    pub(crate) fn array_pop_u64_fref(&mut self) -> cranelift_codegen::ir::FuncRef {
        self.import("zun_jit_array_pop_u64", &[types::I64], &[types::I64])
    }

    pub(crate) fn array_pop_i32_fref(&mut self) -> cranelift_codegen::ir::FuncRef {
        self.import("zun_jit_array_pop_i32", &[types::I64], &[types::I32])
    }

    pub(crate) fn array_pop_bool_fref(&mut self) -> cranelift_codegen::ir::FuncRef {
        self.import("zun_jit_array_pop_bool", &[types::I64], &[types::I32])
    }

    pub(crate) fn array_pop_object_fref(&mut self) -> cranelift_codegen::ir::FuncRef {
        self.import("zun_jit_array_pop_object", &[types::I64], &[types::I64])
    }

    pub(crate) fn array_push_f64_fref(&mut self) -> cranelift_codegen::ir::FuncRef {
        self.import(
            "zun_jit_array_push_f64",
            &[types::I64, types::F64],
            &[types::I64],
        )
    }

    pub(crate) fn array_push_u64_fref(&mut self) -> cranelift_codegen::ir::FuncRef {
        self.import(
            "zun_jit_array_push_u64",
            &[types::I64, types::I64],
            &[types::I64],
        )
    }

    pub(crate) fn array_push_i32_fref(&mut self) -> cranelift_codegen::ir::FuncRef {
        self.import(
            "zun_jit_array_push_i32",
            &[types::I64, types::I32],
            &[types::I64],
        )
    }

    pub(crate) fn array_push_bool_fref(&mut self) -> cranelift_codegen::ir::FuncRef {
        self.import(
            "zun_jit_array_push_bool",
            &[types::I64, types::I32],
            &[types::I64],
        )
    }

    pub(crate) fn array_push_object_fref(&mut self) -> cranelift_codegen::ir::FuncRef {
        self.import(
            "zun_jit_array_push_object",
            &[types::I64, types::I64],
            &[types::I64],
        )
    }
}

/// Element shape an inline array read produces. The slow path of each shape is
/// the very thunk the whole read used to go through, so a value this lowering
/// does not reach inline is decoded exactly as before.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ElementForm {
    /// The two-word `Any` carrier (tag word, payload word).
    Carrier,
    /// `as_float().or(as_int() as f64)`, else NaN.
    F64,
    /// `as_int()`, else 0, as a full word.
    Int64,
    /// `as_int() as i32`, else 0.
    Int32,
    /// `as_bool()`, else false, in the narrow I32 boolean ABI.
    Bool,
    /// `as_object()`, else 0.
    Object,
}

impl Translator<'_> {
    /// Read one array element without leaving compiled code when it sits in the
    /// array's dense prefix.
    ///
    /// Measured on 150,000,000 reads (`bench/elem_read.ts`): the whole read cost
    /// 8.51 ns, of which the `extern "C"` call was 5.14 ns and the element load
    /// itself about 0.06 ns. The call is not expensive because of the `call`
    /// instruction: it ends the loop body for the register allocator, spilling
    /// every live value around it, and it bars Cranelift from scheduling across
    /// it. Deleting it is worth far more than shrinking it.
    ///
    /// The fast path is reachable because `zun_gc` keeps the dense prefix's
    /// length and base address in two payload slots of the array object itself
    /// (`ARRAY_ELEMENTS_LEN_SLOT`, `ARRAY_ELEMENTS_PTR_SLOT`), kept in step by
    /// `Heap::sync_array_cache` and checked by `Heap::verify_array_caches`.
    ///
    /// Three guards stand before the element load, in this order, because each
    /// makes the next one's memory access legal:
    /// 1. **non-null** — a null receiver reaches Tier 0's helper today and reads
    ///    as `undefined`/NaN; inline it would dereference address 0.
    /// 2. **the object is an array** — the receiver's static kind may be
    ///    `Object`, and only an array has those two payload slots.
    /// 3. **the index is inside the dense prefix** — an unsigned compare, so a
    ///    negative index (sign-extended to a huge word) fails it and takes the
    ///    slow path, where the helper applies its own negative-index rule.
    ///
    /// A hole inside the prefix is stored as `Any::hole()`, so reading it raw is
    /// what `ArrayStorage::get` returns for it as well.
    ///
    /// No collection can happen between loading the base address and loading the
    /// element: there is no call between them. The array itself is still
    /// declared stack-map live by the caller.
    pub(crate) fn emit_array_load_inline(
        &mut self,
        array: Value,
        index: Value,
        form: ElementForm,
    ) -> (Value, Option<Value>) {
        const ARRAY_ID: i64 = match zun_core::RuntimeKind::Array.builtin_id() {
            Some(id) => id as i64,
            None => unreachable!(),
        };

        let merge = self.builder.create_block();
        match form {
            ElementForm::Carrier => {
                self.builder.append_block_param(merge, types::I64);
                self.builder.append_block_param(merge, types::I64);
            }
            ElementForm::F64 => {
                self.builder.append_block_param(merge, types::F64);
            }
            ElementForm::Int64 | ElementForm::Object => {
                self.builder.append_block_param(merge, types::I64);
            }
            ElementForm::Int32 | ElementForm::Bool => {
                self.builder.append_block_param(merge, types::I32);
            }
        }
        let typed = self.builder.create_block();
        let in_prefix = self.builder.create_block();
        let fast = self.builder.create_block();
        let slow = self.builder.create_block();
        self.builder.set_cold_block(slow);

        // Guard 1: a null receiver has no header to read.
        let non_null = self.builder.ins().icmp_imm(IntCC::NotEqual, array, 0);
        self.builder.ins().brif(non_null, typed, &[], slow, &[]);

        // Guard 2: only an array object carries the two dense-prefix slots.
        self.builder.switch_to_block(typed);
        self.builder.seal_block(typed);
        let header = self
            .builder
            .ins()
            .load(types::I64, MemFlags::trusted(), array, 0);
        // `Obj::type_rid` is the low 32 bits of the header word.
        let rid = self.builder.ins().band_imm(header, 0xffff_ffffi64);
        let is_array = self.builder.ins().icmp_imm(IntCC::Equal, rid, ARRAY_ID);
        self.builder.ins().brif(is_array, in_prefix, &[], slow, &[]);

        // Guard 3: the index is inside the dense prefix (unsigned, so a negative
        // index takes the slow path).
        self.builder.switch_to_block(in_prefix);
        self.builder.seal_block(in_prefix);
        let len = self.builder.ins().load(
            types::I64,
            MemFlags::trusted(),
            array,
            (zun_core::ARRAY_ELEMENTS_LEN_SLOT * 8) as i32,
        );
        let within = self
            .builder
            .ins()
            .icmp(IntCC::UnsignedLessThan, index, len);
        self.builder.ins().brif(within, fast, &[], slow, &[]);

        self.builder.switch_to_block(fast);
        self.builder.seal_block(fast);
        let base = self.builder.ins().load(
            types::I64,
            MemFlags::trusted(),
            array,
            (zun_core::ARRAY_ELEMENTS_PTR_SLOT * 8) as i32,
        );
        let offset = self
            .builder
            .ins()
            .imul_imm(index, zun_core::ANY_SIZE as i64);
        let element = self.builder.ins().iadd(base, offset);
        // `Any`'s tag is one byte followed by padding; only that byte is defined.
        let tag = self.builder.ins().uload8(
            types::I64,
            MemFlags::trusted(),
            element,
            zun_core::ANY_TAG_OFFSET as i32,
        );
        let payload = self.builder.ins().load(
            types::I64,
            MemFlags::trusted(),
            element,
            zun_core::ANY_PAYLOAD_OFFSET as i32,
        );
        let fast_result = self.decode_element(tag, payload, form);
        let args: Vec<BlockArg> = fast_result.iter().map(|&v| BlockArg::from(v)).collect();
        self.builder.ins().jump(merge, &args);

        self.builder.switch_to_block(slow);
        self.builder.seal_block(slow);
        let slow_result = self.emit_array_load_helper(array, index, form);
        let args: Vec<BlockArg> = slow_result.iter().map(|&v| BlockArg::from(v)).collect();
        self.builder.ins().jump(merge, &args);

        self.builder.switch_to_block(merge);
        self.builder.seal_block(merge);
        let params = self.builder.block_params(merge).to_vec();
        (params[0], params.get(1).copied())
    }

    /// Turn a raw `(tag, payload)` pair into the value `form` names, with the
    /// same rule the matching thunk applies to `Any`.
    fn decode_element(&mut self, tag: Value, payload: Value, form: ElementForm) -> Vec<Value> {
        let is = |me: &mut Self, want: zun_core::AnyTag| {
            me.builder.ins().icmp_imm(IntCC::Equal, tag, want as i64)
        };
        match form {
            ElementForm::Carrier => vec![tag, payload],
            ElementForm::F64 => {
                // `as_float().or_else(|| as_int() as f64).unwrap_or(NAN)`.
                let is_float = is(self, zun_core::AnyTag::Float);
                let is_int = is(self, zun_core::AnyTag::Int);
                let as_float = self
                    .builder
                    .ins()
                    .bitcast(types::F64, MemFlags::new(), payload);
                let as_int = self.builder.ins().fcvt_from_sint(types::F64, payload);
                let nan = self.builder.ins().f64const(f64::NAN);
                let from_int = self.builder.ins().select(is_int, as_int, nan);
                vec![self.builder.ins().select(is_float, as_float, from_int)]
            }
            ElementForm::Int64 => {
                let is_int = is(self, zun_core::AnyTag::Int);
                let zero = self.builder.ins().iconst(types::I64, 0);
                vec![self.builder.ins().select(is_int, payload, zero)]
            }
            ElementForm::Int32 => {
                let is_int = is(self, zun_core::AnyTag::Int);
                let zero = self.builder.ins().iconst(types::I64, 0);
                let wide = self.builder.ins().select(is_int, payload, zero);
                vec![self.builder.ins().ireduce(types::I32, wide)]
            }
            ElementForm::Bool => {
                let is_bool = is(self, zun_core::AnyTag::Bool);
                let set = self.builder.ins().icmp_imm(IntCC::NotEqual, payload, 0);
                let set = self.builder.ins().uextend(types::I32, set);
                let zero = self.builder.ins().iconst(types::I32, 0);
                vec![self.builder.ins().select(is_bool, set, zero)]
            }
            ElementForm::Object => {
                let is_object = is(self, zun_core::AnyTag::Object);
                let zero = self.builder.ins().iconst(types::I64, 0);
                vec![self.builder.ins().select(is_object, payload, zero)]
            }
        }
    }

    /// The out-of-prefix path: the helper this read used before it was inlined.
    fn emit_array_load_helper(
        &mut self,
        array: Value,
        index: Value,
        form: ElementForm,
    ) -> Vec<Value> {
        // `ZUN_NO_ARRAY_SLOWPATH=1` answers `undefined` instead of calling the
        // helper. Not a supported mode -- a sparse or out-of-prefix read then
        // gives the wrong answer -- but the only way to price what the *call*
        // costs the hot path around it. The poll taught this: a call in a cold
        // block spills every live `f64` on the hot path, because the managed
        // convention has no callee-saved FP register and the two paths merge.
        if std::env::var_os("ZUN_NO_ARRAY_SLOWPATH").is_some() {
            let zero = self.builder.ins().iconst(types::I64, 0);
            return match form {
                ElementForm::Carrier => {
                    let void = self
                        .builder
                        .ins()
                        .iconst(types::I64, zun_core::AnyTag::Void as i64);
                    vec![void, zero]
                }
                ElementForm::F64 => vec![self.builder.ins().f64const(f64::NAN)],
                ElementForm::Int64 | ElementForm::Object => vec![zero],
                ElementForm::Int32 | ElementForm::Bool => {
                    vec![self.builder.ins().iconst(types::I32, 0)]
                }
            };
        }
        if form == ElementForm::Carrier {
            let carrier = self.carrier_area();
            // The helper leaves the area untouched for a read it cannot serve;
            // seed it as `undefined`.
            let void_tag = self
                .builder
                .ins()
                .iconst(types::I64, zun_core::AnyTag::Void as i64);
            let zero = self.builder.ins().iconst(types::I64, 0);
            self.builder.ins().store(
                MemFlags::trusted(),
                void_tag,
                carrier,
                crate::any_abi::TAG_OFFSET,
            );
            self.builder.ins().store(
                MemFlags::trusted(),
                zero,
                carrier,
                crate::any_abi::PAYLOAD_OFFSET,
            );
            let load = self.import(
                "zun_jit_array_load_any",
                &[types::I64, types::I64, types::I64],
                &[types::I32],
            );
            self.builder.ins().call(load, &[array, index, carrier]);
            let tag = self.builder.ins().load(
                types::I64,
                MemFlags::trusted(),
                carrier,
                crate::any_abi::TAG_OFFSET,
            );
            let payload = self.builder.ins().load(
                types::I64,
                MemFlags::trusted(),
                carrier,
                crate::any_abi::PAYLOAD_OFFSET,
            );
            return vec![tag, payload];
        }
        let helper = match form {
            ElementForm::Carrier => unreachable!("handled above"),
            ElementForm::F64 => self.array_load_f64_fref(),
            ElementForm::Int64 => self.array_load_u64_fref(),
            ElementForm::Int32 => self.array_load_i32_fref(),
            ElementForm::Bool => self.array_load_bool_fref(),
            ElementForm::Object => self.array_load_object_fref(),
        };
        let inst = self.builder.ins().call(helper, &[array, index]);
        vec![self.builder.inst_results(inst)[0]]
    }
}
