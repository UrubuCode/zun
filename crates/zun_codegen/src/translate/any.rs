//! First-class `any` values in compiled frames.
//!
//! An `any` is two machine words at every boundary (`tag`, `payload`, see
//! `any_abi`), but inside a compiled frame it is **three SSA values / Cranelift
//! variables, never a stack slot**:
//!
//! - `tag`: the [`zun_core::AnyTag`] byte, widened to `i64`;
//! - `bits`: the payload when the tag is not a managed reference, else `0`;
//! - `obj`: the payload when the tag IS a managed reference
//!   ([`zun_core::AnyTag::MANAGED_REFERENCE`]), else `0`. This value is declared
//!   as needing a stack map, so a moving collection rewrites it like a typed
//!   object reference; a zero `obj` is skipped by the root scan exactly like a
//!   null typed reference.
//!
//! The payload is `bits | obj`. The collector only ever learns about a compiled
//! frame through stack maps, which can hold SSA values that ARE references; a
//! value whose reference-ness depends on its tag cannot be scanned
//! conservatively because the collector moves objects. Splitting the payload by
//! tag at the point where an `any` is created makes the question static.
//!
//! On the operand stack an `any` is a [`Slot`] `(tag, JitKind::Other)`; the
//! other two values are found through `Translator::any_parts`, keyed by the tag
//! value. Every stack entry carries a **fresh** tag value (see
//! [`Translator::fresh_tag`]) so the key is never shared by two entries with
//! different parts.

use super::*;

/// The three SSA values of an `any` (see the module documentation).
#[derive(Clone, Copy, Debug)]
pub(crate) struct AnyVal {
    pub(crate) tag: Value,
    pub(crate) bits: Value,
    pub(crate) obj: Value,
}

/// A statically known `any` constant (`null` or `undefined`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AnyConst {
    Null,
    Undef,
}

const OBJECT_TAG: i64 = zun_core::AnyTag::MANAGED_REFERENCE as i64;

/// The cache key of a host-helper import: the symbol and the exact signature it
/// was asked for. See [`Translator::import`] for why the signature is part of
/// the key rather than assumed to follow from the name.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub(crate) struct ImportKey {
    pub(crate) name: &'static str,
    pub(crate) params: Vec<Type>,
    pub(crate) rets: Vec<Type>,
}

impl Translator<'_> {
    /// Import a host helper once per function (the `FuncRef` is only valid in the
    /// function being built, so the cache lives on the translator).
    ///
    /// The key is the symbol **together with its signature**, not the symbol
    /// alone. Keying on the name alone would make a mismatch invisible: the
    /// first caller's signature would be handed to every later caller that
    /// asked for the same symbol with a different one, and the call would be
    /// lowered against the wrong ABI with no diagnostic at all. With the
    /// signature in the key, a second shape still reaches
    /// `Module::declare_function`, which is the component that detects this -
    /// it returns `ModuleError::IncompatibleSignature` when a symbol is
    /// re-declared with a different signature. So the cache cannot hide a
    /// collision; it can only skip work that would have succeeded.
    pub(crate) fn import(
        &mut self,
        name: &'static str,
        params: &[Type],
        rets: &[Type],
    ) -> cranelift_codegen::ir::FuncRef {
        let key = ImportKey {
            name,
            params: params.to_vec(),
            rets: rets.to_vec(),
        };
        if let Some(&fref) = self.imports.get(&key) {
            return fref;
        }
        let mut sig = Signature::new(self.module.isa().default_call_conv());
        for &ty in params {
            sig.params.push(AbiParam::new(ty));
        }
        for &ty in rets {
            sig.returns.push(AbiParam::new(ty));
        }
        let id = self
            .module
            .declare_function(name, Linkage::Import, &sig)
            .unwrap_or_else(|e| panic!("declare {name}: {e}"));
        let fref = self.func_ref(id);
        self.imports.insert(key, fref);
        fref
    }

    /// The `FuncRef` for `id` in the function being built, declared once.
    ///
    /// Every use of a callee goes through here. Declaring the same `FuncId`
    /// again would hand back a second `FuncRef` and a duplicate entry in the
    /// function's external-name table, which is the project rule this enforces:
    /// one `FuncRef` per `FuncId` per function.
    pub(crate) fn func_ref(&mut self, id: cranelift_module::FuncId) -> cranelift_codegen::ir::FuncRef {
        if let Some(&fref) = self.func_refs.get(&id) {
            return fref;
        }
        let fref = self.module.declare_func_in_func(id, self.builder.func);
        self.func_refs.insert(id, fref);
        fref
    }

    /// A tag value no other stack entry shares.
    fn fresh_tag(&mut self, tag: Value) -> Value {
        self.builder.ins().iadd_imm(tag, 0)
    }

    /// Split a boundary `(tag, payload)` pair into `(bits, obj)`. This is the
    /// only place where the tag decides whether a payload is a reference.
    pub(crate) fn split_payload(&mut self, tag: Value, payload: Value) -> (Value, Value) {
        split_payload_in(&mut self.builder, tag, payload)
    }

    /// The boundary payload word of an `any`: `bits | obj`.
    pub(crate) fn join_payload(&mut self, any: AnyVal) -> Value {
        self.builder.ins().bor(any.bits, any.obj)
    }

    /// Build an [`AnyVal`] from a boundary `(tag, payload)` pair.
    pub(crate) fn any_from_words(&mut self, tag: Value, payload: Value) -> AnyVal {
        let (bits, obj) = self.split_payload(tag, payload);
        AnyVal { tag, bits, obj }
    }

    /// Push an `any` onto the operand stack.
    pub(crate) fn push_any(&mut self, stack: &mut Vec<Slot>, any: AnyVal) {
        let tag = self.fresh_tag(any.tag);
        self.builder.declare_value_needs_stack_map(any.obj);
        self.any_parts.insert(tag, (any.bits, any.obj));
        stack.push((tag, JitKind::Other));
    }

    /// Push a statically known `null` / `undefined`.
    pub(crate) fn push_any_const(&mut self, stack: &mut Vec<Slot>, what: AnyConst) {
        let tag = match what {
            AnyConst::Null => zun_core::AnyTag::Null,
            AnyConst::Undef => zun_core::AnyTag::Void,
        };
        let tag = self.builder.ins().iconst(types::I64, tag as i64);
        let zero = self.builder.ins().iconst(types::I64, 0);
        self.push_any(
            stack,
            AnyVal {
                tag,
                bits: zero,
                obj: zero,
            },
        );
        let pushed = stack.last().expect("just pushed").0;
        self.any_consts.insert(pushed, what);
    }

    /// The parts of an `any` stack entry.
    pub(crate) fn any_of(&self, slot: Slot) -> Result<AnyVal, String> {
        if slot.1 != JitKind::Other {
            return Err(format!("expected an any value, found {:?}", slot.1));
        }
        let &(bits, obj) = self
            .any_parts
            .get(&slot.0)
            .ok_or("an any stack entry has no parts")?;
        Ok(AnyVal {
            tag: slot.0,
            bits,
            obj,
        })
    }

    /// Read an `any` local's current parts.
    pub(crate) fn load_any_local(&mut self, local: usize) -> Result<AnyVal, String> {
        let (bits_var, obj_var) = self.any_vars[local].ok_or("not an any local")?;
        let tag = self.builder.use_var(self.vars[local]);
        let bits = self.builder.use_var(bits_var);
        let obj = self.builder.use_var(obj_var);
        Ok(AnyVal { tag, bits, obj })
    }

    /// Write an `any` into a local's three variables.
    pub(crate) fn store_any_local(&mut self, local: usize, any: AnyVal) -> Result<(), String> {
        let (bits_var, obj_var) = self.any_vars[local].ok_or("not an any local")?;
        self.builder.def_var(self.vars[local], any.tag);
        self.builder.def_var(bits_var, any.bits);
        self.builder.def_var(obj_var, any.obj);
        Ok(())
    }

    /// Read a result carrier written by a helper **immediately** after the call,
    /// with no safepoint in between, and turn it into an [`AnyVal`]. The carrier
    /// is dead afterwards: the caller continues with the SSA triple, which the
    /// stack map keeps current.
    pub(crate) fn load_carrier(&mut self, base: Value) -> AnyVal {
        let tag = self.builder.ins().load(
            types::I64,
            MemFlags::trusted(),
            base,
            crate::any_abi::TAG_OFFSET,
        );
        let payload = self.builder.ins().load(
            types::I64,
            MemFlags::trusted(),
            base,
            crate::any_abi::PAYLOAD_OFFSET,
        );
        self.any_from_words(tag, payload)
    }

    /// A fresh carrier-sized outgoing area (used only around one helper call).
    pub(crate) fn carrier_area(&mut self) -> Value {
        let slot = self.builder.create_sized_stack_slot(StackSlotData::new(
            StackSlotKind::ExplicitSlot,
            crate::any_abi::CARRIER_SIZE,
            crate::any_abi::CARRIER_ALIGN_SHIFT,
        ));
        self.builder.ins().stack_addr(types::I64, slot, 0)
    }

    /// `box.any`: Tier 0 boxes with `Value::box_any` (`Int` -> `Any::int`, `Float`
    /// -> `Any::float`, `Bool`, a non-null object -> `Any::object`, `Null` ->
    /// `Any::null`, an `any` unchanged).
    pub(crate) fn op_box_any(&mut self, stack: &mut Vec<Slot>) -> Result<(), String> {
        let slot = stack.pop().ok_or("stack underflow")?;
        if slot.1 == JitKind::Other {
            stack.push(slot);
            return Ok(());
        }
        let any = self.box_to_any(slot.0, slot.1)?;
        self.push_any(stack, any);
        // A boxed number or bool stays decidable at a comparison (`switch` boxes both
        // sides of every `case` test).
        if matches!(slot.1, JitKind::Num(_) | JitKind::Bool) {
            let pushed = stack.last().expect("just pushed").0;
            self.any_boxed.insert(pushed, slot);
        }
        Ok(())
    }

    /// Box a typed (non-`any`) value into the triple, as `Value::box_any` does.
    pub(crate) fn box_to_any(&mut self, value: Value, kind: JitKind) -> Result<AnyVal, String> {
        let zero = self.builder.ins().iconst(types::I64, 0);
        let any = match kind {
            JitKind::Other => return Err("box_to_any of an any".into()),
            JitKind::Num(NumKind::F64) => {
                let bits = self
                    .builder
                    .ins()
                    .bitcast(types::I64, MemFlags::new(), value);
                let tag = self
                    .builder
                    .ins()
                    .iconst(types::I64, zun_core::AnyTag::Float as i64);
                AnyVal {
                    tag,
                    bits,
                    obj: zero,
                }
            }
            JitKind::Num(NumKind::F32) => {
                let wide = self.builder.ins().fpromote(types::F64, value);
                let bits = self
                    .builder
                    .ins()
                    .bitcast(types::I64, MemFlags::new(), wide);
                let tag = self
                    .builder
                    .ins()
                    .iconst(types::I64, zun_core::AnyTag::Float as i64);
                AnyVal {
                    tag,
                    bits,
                    obj: zero,
                }
            }
            JitKind::Num(_) => {
                let bits = widen_to_i64(&mut self.builder, value, kind);
                let tag = self
                    .builder
                    .ins()
                    .iconst(types::I64, zun_core::AnyTag::Int as i64);
                AnyVal {
                    tag,
                    bits,
                    obj: zero,
                }
            }
            JitKind::Bool => {
                let bits = self.builder.ins().uextend(types::I64, value);
                let tag = self
                    .builder
                    .ins()
                    .iconst(types::I64, zun_core::AnyTag::Bool as i64);
                AnyVal {
                    tag,
                    bits,
                    obj: zero,
                }
            }
            JitKind::Object | JitKind::Array => {
                // A zero handle is `null`: `Value::Null` boxes to `Any::null`.
                self.builder.declare_value_needs_stack_map(value);
                let is_null = self.builder.ins().icmp_imm(IntCC::Equal, value, 0);
                let object = self.builder.ins().iconst(types::I64, OBJECT_TAG);
                let null = self
                    .builder
                    .ins()
                    .iconst(types::I64, zun_core::AnyTag::Null as i64);
                let tag = self.builder.ins().select(is_null, null, object);
                AnyVal {
                    tag,
                    bits: zero,
                    obj: value,
                }
            }
            // A string is a handle into the heap's append-only string table, which is
            // exactly what `Any::string` carries (no copy, no interning, never moved).
            JitKind::String => {
                let tag = self
                    .builder
                    .ins()
                    .iconst(types::I64, zun_core::AnyTag::String as i64);
                AnyVal {
                    tag,
                    bits: value,
                    obj: zero,
                }
            }
            JitKind::Function => {
                return Err("box.any of a Function value is not lowered".into());
            }
        };
        Ok(any)
    }

    /// `unbox.any <kind>`. The operand is the `JitKind` byte of the result, recorded by
    /// the producer from the static type:
    ///
    /// - a number: `Int` converts, `Float` is its bits, `undefined` is `NaN` (all as
    ///   Tier 0's `convert`); every other tag runs ToNumber in the
    ///   `zun_jit_any_to_number` thunk, as Tier 0 does.
    /// - `Other`: the producer did not know the kind. Tier 0 hands on whatever the tag
    ///   unboxes to (an `Object` tag may be a function cell, which becomes a function
    ///   value), which a typed slot cannot represent, so the `any` is only kept for the
    ///   one consumer that reads it the same either way: a branch (truthiness).
    /// - `String`: a tag check with a deopt exit on mismatch (loop-region translations only;
    ///   the eligibility mirror refuses it elsewhere, where deopt does not exist).
    /// - `Bool`, `Object`, `Array`, `Function`: refused. The mismatch is
    ///   reachable (a `string` parameter reached through an `any` call can hold an
    ///   `Int`), and Tier 0 passes the value on and fails in the *consumer* (for
    ///   example `length: expected a string`). Matching that needs a deopt back to
    ///   Tier 0, which the engine does not have; a tag check here would raise a
    ///   different error. (`String` deopts instead, see above.)
    ///
    /// A non-`any` operand passes through (Tier 0 pushes it as is).
    pub(crate) fn op_unbox_any(
        &mut self,
        instr: &zun_il::Instruction,
        pc: usize,
        next: Option<&zun_il::Instruction>,
        stack: &mut Vec<Slot>,
    ) -> Result<(), String> {
        self.op_unbox_any_for(instr, pc, next, false, stack)
    }

    /// [`Self::op_unbox_any`], told whether the value is the receiver of the named access that
    /// consumes it (`eligible::unbox_is_dynamic_receiver`): then it stays an `any` carrier
    /// whatever kind sema proved.
    pub(crate) fn op_unbox_any_for(
        &mut self,
        instr: &zun_il::Instruction,
        pc: usize,
        next: Option<&zun_il::Instruction>,
        dynamic_receiver: bool,
        stack: &mut Vec<Slot>,
    ) -> Result<(), String> {
        let slot = stack.pop().ok_or("stack underflow")?;
        if slot.1 != JitKind::Other {
            stack.push(slot);
            return Ok(());
        }
        let Operand::Imm32(imm) = instr.operand else {
            return Err("unbox.any without a kind operand".into());
        };
        let kind = u8::try_from(imm)
            .map(JitKind::from_byte)
            .map_err(|_| format!("unbox.any kind {imm} is not a JitKind"))?;
        // The byte states the type sema proved; what Tier 1 does with it is Tier 1's decision.
        // `Num` and `String` have a lowering. Every other kind (`Bool`, `Object`, `Array`,
        // `Function`) has none, and "treat the slot as opaque" is a legitimate answer: it is
        // exactly what the `Other` byte means, so those kinds take the `Other` path below
        // instead of refusing the method. Keeping this decision here, and not in the compiler,
        // is what lets `zun_ilgen` record the proved type unconditionally.
        let mut kind = kind;
        if kind == JitKind::String {
            // The guard needs a loop-region translation (a deopt exit) and no other `any`
            // operand below it. Without those, or if the exit cannot be described (the
            // failure leaves the function untouched), the slot is opaque like any other.
            let guardable = self.osr_exit.is_some() && !stack.iter().any(|s| s.1 == JitKind::Other);
            if guardable {
                // A tag check is complete for a string: `AnyTag::String` carries the
                // string-table handle, which is the JIT's `String` representation, the exact
                // inverse of `box_any`. Every other tag (`Null` and `Void` included) deopts:
                // Tier 0 re-executes this `unbox.any` and fails in the consumer as it always
                // did.
                //
                // The deopt site is the state BEFORE this instruction popped anything, so its
                // operand stack is `stack` plus `slot` back on top. Tier 0 re-executes the
                // `unbox.any` and pops that operand itself; omitting `slot` would leave it
                // popping one value too many. The reconstructed operand is always
                // `Value::Any`; Tier 0's `UnboxAny` accepts that form and a raw one alike.
                // Any OTHER `any` slot below it is not covered by that argument (its consumer
                // is unknown), which is why `guardable` excludes it.
                let any = self.any_of(slot)?;
                let is_string = zun_core::AnyTag::String as i64;
                let not_string = self.builder.ins().icmp_imm(IntCC::NotEqual, any.tag, is_string);
                let mut site = stack.clone();
                site.push(slot);
                if self.emit_deopt_exit(not_string, pc, &site).is_ok() {
                    stack.push((any.bits, JitKind::String));
                    return Ok(());
                }
            }
            kind = JitKind::Other;
        }
        match kind {
            JitKind::Num(target) => {
                let any = self.any_of(slot)?;
                let value = self.any_to_num(any, target);
                stack.push((value, JitKind::Num(target)));
            }
            // `Other`, and every kind with no lowering: the carrier stays an `any`, which the
            // consumer can only use as a branch condition.
            _ => match next.map(|n| n.opcode) {
                Some(Opcode::BranchTrue | Opcode::BranchFalse) => stack.push(slot),
                // The receiver of a named access is taken as an `any` carrier whatever the
                // proven kind, and the bridge unboxes it as Tier 0 does for an `any` local.
                _ if dynamic_receiver => stack.push(slot),
                other => {
                    return Err(format!(
                        "unbox.any of an opaque {kind:?} kind consumed by {other:?}, not a branch"
                    ))
                }
            },
        }
        Ok(())
    }

    /// The cold arm of `unbox.any; conv`: every tag the inline arms do not handle
    /// (`Bool`, `Null`, a string, an object, ...) runs ECMAScript ToNumber in the host
    /// thunk `zun_jit_any_to_number`, as Tier 0's `convert` does through
    /// `stack::to_number`. The thunk is compiled into this crate, so the arm behaves
    /// the same with and without a bridge.
    fn any_cold_to_f64(&mut self, any: AnyVal) -> Value {
        let payload = self.join_payload(any);
        let to_number = self.import("zun_jit_any_to_number", &[types::I64, types::I64], &[types::F64]);
        let call = self.builder.ins().call(to_number, &[any.tag, payload]);
        self.builder.inst_results(call)[0]
    }

    /// `unbox.any; conv <target>`: Tier 0 `convert` of the unboxed value. `Int` and
    /// `Float` convert (a float to an integer wraps like `to_int_wrapping`, 64-bit
    /// targets saturate), `undefined` is `NaN` (`0` for an integer target), and every
    /// other tag runs ToNumber in the thunk and then converts like the `Float` arm,
    /// which is what Tier 0's `convert` does through `stack::to_number`.
    fn any_to_num(&mut self, any: AnyVal, target: NumKind) -> Value {
        if matches!(target, NumKind::F64 | NumKind::F32) {
            let wide = self.any_to_f64(any);
            return self.convert(wide, JitKind::Num(NumKind::F64), JitKind::Num(target));
        }
        let to = JitKind::Num(target);
        let merge = self.builder.create_block();
        self.builder.append_block_param(merge, clif_ty(to));
        let cold = self.builder.create_block();
        self.builder.set_cold_block(cold);
        let is_int = self.builder.ins().icmp_imm(IntCC::Equal, any.tag, zun_core::AnyTag::Int as i64);
        let from_int = self.convert(any.bits, JitKind::Num(NumKind::I64), to);
        let not_int = self.builder.create_block();
        self.builder.ins().brif(is_int, merge, &[BlockArg::from(from_int)], not_int, &[]);
        self.builder.switch_to_block(not_int);
        self.builder.seal_block(not_int);
        let is_float = self.builder.ins().icmp_imm(IntCC::Equal, any.tag, zun_core::AnyTag::Float as i64);
        let as_float = self.builder.ins().bitcast(types::F64, MemFlags::new(), any.bits);
        let from_float = self.convert(as_float, JitKind::Num(NumKind::F64), to);
        let not_float = self.builder.create_block();
        self.builder.ins().brif(is_float, merge, &[BlockArg::from(from_float)], not_float, &[]);
        self.builder.switch_to_block(not_float);
        self.builder.seal_block(not_float);
        let is_void = self.builder.ins().icmp_imm(IntCC::Equal, any.tag, zun_core::AnyTag::Void as i64);
        let zero = typed_zero(&mut self.builder, to);
        self.builder.ins().brif(is_void, merge, &[BlockArg::from(zero)], cold, &[]);
        self.builder.switch_to_block(cold);
        self.builder.seal_block(cold);
        let wide = self.any_cold_to_f64(any);
        let narrowed = self.convert(wide, JitKind::Num(NumKind::F64), to);
        self.builder.ins().jump(merge, &[BlockArg::from(narrowed)]);
        self.builder.switch_to_block(merge);
        self.builder.seal_block(merge);
        self.builder.block_params(merge)[0]
    }

    fn any_to_f64(&mut self, any: AnyVal) -> Value {
        let merge = self.builder.create_block();
        self.builder.append_block_param(merge, types::F64);
        let cold = self.builder.create_block();
        self.builder.set_cold_block(cold);
        let is_float = self.builder.ins().icmp_imm(
            IntCC::Equal,
            any.tag,
            zun_core::AnyTag::Float as i64,
        );
        let as_float = self
            .builder
            .ins()
            .bitcast(types::F64, MemFlags::new(), any.bits);
        let not_float = self.builder.create_block();
        self.builder
            .ins()
            .brif(is_float, merge, &[BlockArg::from(as_float)], not_float, &[]);
        self.builder.switch_to_block(not_float);
        self.builder.seal_block(not_float);
        let is_int = self.builder.ins().icmp_imm(
            IntCC::Equal,
            any.tag,
            zun_core::AnyTag::Int as i64,
        );
        let as_int = self.builder.ins().fcvt_from_sint(types::F64, any.bits);
        let not_int = self.builder.create_block();
        self.builder
            .ins()
            .brif(is_int, merge, &[BlockArg::from(as_int)], not_int, &[]);
        self.builder.switch_to_block(not_int);
        self.builder.seal_block(not_int);
        let is_void = self.builder.ins().icmp_imm(
            IntCC::Equal,
            any.tag,
            zun_core::AnyTag::Void as i64,
        );
        let nan = self.builder.ins().f64const(f64::NAN);
        self.builder
            .ins()
            .brif(is_void, merge, &[BlockArg::from(nan)], cold, &[]);
        self.builder.switch_to_block(cold);
        self.builder.seal_block(cold);
        let wide = self.any_cold_to_f64(any);
        self.builder.ins().jump(merge, &[BlockArg::from(wide)]);
        self.builder.switch_to_block(merge);
        self.builder.seal_block(merge);
        self.builder.block_params(merge)[0]
    }

    /// Truthiness of an `any`, as the interpreter's `is_truthy` (which unboxes
    /// first): `false`, `0`, `-0`, `NaN`, `""`, `null` and `undefined` are falsy;
    /// everything else, including every object but a zero BigInt, is truthy.
    /// Returns an `I8` flag.
    pub(crate) fn any_truthy(&mut self, any: AnyVal) -> Value {
        let merge = self.builder.create_block();
        self.builder.append_block_param(merge, types::I8);
        let fast = self.builder.create_block();
        let slow = self.builder.create_block();
        self.builder.set_cold_block(slow);
        // Int, Float and Bool are the tags 0..=2.
        let is_scalar = self.builder.ins().icmp_imm(
            IntCC::UnsignedLessThanOrEqual,
            any.tag,
            zun_core::AnyTag::Bool as i64,
        );
        self.builder.ins().brif(is_scalar, fast, &[], slow, &[]);

        self.builder.switch_to_block(fast);
        self.builder.seal_block(fast);
        let as_float = self
            .builder
            .ins()
            .bitcast(types::F64, MemFlags::new(), any.bits);
        let zero_f = self.builder.ins().f64const(0.0);
        let float_truthy = self
            .builder
            .ins()
            .fcmp(FloatCC::OrderedNotEqual, as_float, zero_f);
        let bits_truthy = self.builder.ins().icmp_imm(IntCC::NotEqual, any.bits, 0);
        let is_float = self.builder.ins().icmp_imm(
            IntCC::Equal,
            any.tag,
            zun_core::AnyTag::Float as i64,
        );
        let scalar = self.builder.ins().select(is_float, float_truthy, bits_truthy);
        self.builder.ins().jump(merge, &[BlockArg::from(scalar)]);

        self.builder.switch_to_block(slow);
        self.builder.seal_block(slow);
        let object_block = self.builder.create_block();
        let not_object = self.builder.create_block();
        let string_block = self.builder.create_block();
        let immediate = self.builder.create_block();
        let is_object = self.builder.ins().icmp_imm(IntCC::Equal, any.tag, OBJECT_TAG);
        self.builder
            .ins()
            .brif(is_object, object_block, &[], not_object, &[]);

        self.builder.switch_to_block(object_block);
        self.builder.seal_block(object_block);
        let truthy_fn = self.import("zun_jit_any_object_truthy", &[types::I64], &[types::I32]);
        let call = self.builder.ins().call(truthy_fn, &[any.obj]);
        let flag = self.builder.inst_results(call)[0];
        let flag = self.builder.ins().icmp_imm(IntCC::NotEqual, flag, 0);
        self.builder.ins().jump(merge, &[BlockArg::from(flag)]);

        self.builder.switch_to_block(not_object);
        self.builder.seal_block(not_object);
        let is_string = self.builder.ins().icmp_imm(
            IntCC::Equal,
            any.tag,
            zun_core::AnyTag::String as i64,
        );
        self.builder
            .ins()
            .brif(is_string, string_block, &[], immediate, &[]);

        self.builder.switch_to_block(string_block);
        self.builder.seal_block(string_block);
        let length_fn = self.import("zun_jit_string_length", &[types::I64], &[types::I64]);
        let call = self.builder.ins().call(length_fn, &[any.bits]);
        let length = self.builder.inst_results(call)[0];
        let non_empty = self.builder.ins().icmp_imm(IntCC::SignedGreaterThan, length, 0);
        self.builder
            .ins()
            .jump(merge, &[BlockArg::from(non_empty)]);

        // `null` and `undefined` are falsy; a class descriptor and a symbol are
        // truthy (`Value::Any(_) => true`).
        self.builder.switch_to_block(immediate);
        self.builder.seal_block(immediate);
        let truthy = self.builder.ins().icmp_imm(
            IntCC::UnsignedGreaterThanOrEqual,
            any.tag,
            zun_core::AnyTag::ClassDescriptor as i64,
        );
        self.builder.ins().jump(merge, &[BlockArg::from(truthy)]);

        self.builder.switch_to_block(merge);
        self.builder.seal_block(merge);
        self.builder.block_params(merge)[0]
    }

    /// Strict `===` / `!==` where at least one operand is an `any`.
    ///
    /// Lowered without a helper only where Tier 0's `cmp` is decidable from tag
    /// and payload: against a literal `null` / `undefined` (`tag ==`), and
    /// against an `f64` or `bool` operand (`Float`/`Int`/`Bool` payload compare,
    /// every other tag unequal). Two non-constant `any`s can be objects whose
    /// equality goes through function boxes and constructor records, or strings
    /// whose handles are not canonical (equal text can have different handles),
    /// so that form is not lowered.
    pub(crate) fn compare_any(
        &mut self,
        a: Slot,
        b: Slot,
        equal: bool,
    ) -> Result<Value, String> {
        // The operand that is decidable on its own: a literal `null` / `undefined`, or
        // a typed number / bool (also one that was just boxed). The other operand is
        // the `any` whose tag and payload are inspected.
        let typed_view = |this: &Self, slot: Slot| -> Option<Slot> {
            if slot.1 != JitKind::Other {
                Some(slot)
            } else {
                this.any_boxed.get(&slot.0).copied()
            }
        };
        let is_const = |this: &Self, slot: Slot| this.any_consts.contains_key(&slot.0);
        let (any_slot, other) = if a.1 == JitKind::Other && is_const(self, b) {
            (a, b)
        } else if b.1 == JitKind::Other && is_const(self, a) {
            (b, a)
        } else if a.1 == JitKind::Other && typed_view(self, b).is_some() {
            (a, typed_view(self, b).expect("checked"))
        } else if b.1 == JitKind::Other && typed_view(self, a).is_some() {
            (b, typed_view(self, a).expect("checked"))
        } else {
            return Err(
                "comparison of two any values that are not a literal null/undefined or a number/bool"
                    .into(),
            );
        };
        let any = self.any_of(any_slot)?;
        let same = if let Some(&constant) = self.any_consts.get(&other.0) {
            let tag = match constant {
                AnyConst::Null => zun_core::AnyTag::Null,
                AnyConst::Undef => zun_core::AnyTag::Void,
            };
            self.builder
                .ins()
                .icmp_imm(IntCC::Equal, any.tag, tag as i64)
        } else {
            match other.1 {
                JitKind::Num(NumKind::F64 | NumKind::F32) => {
                    let operand = if other.1 == JitKind::Num(NumKind::F32) {
                        self.builder.ins().fpromote(types::F64, other.0)
                    } else {
                        other.0
                    };
                    let as_float = self
                        .builder
                        .ins()
                        .bitcast(types::F64, MemFlags::new(), any.bits);
                    let as_int = self.builder.ins().fcvt_from_sint(types::F64, any.bits);
                    let float_eq = self.builder.ins().fcmp(FloatCC::Equal, as_float, operand);
                    let int_eq = self.builder.ins().fcmp(FloatCC::Equal, as_int, operand);
                    let is_float = self.builder.ins().icmp_imm(
                        IntCC::Equal,
                        any.tag,
                        zun_core::AnyTag::Float as i64,
                    );
                    let is_int = self.builder.ins().icmp_imm(
                        IntCC::Equal,
                        any.tag,
                        zun_core::AnyTag::Int as i64,
                    );
                    let float_hit = self.builder.ins().band(is_float, float_eq);
                    let int_hit = self.builder.ins().band(is_int, int_eq);
                    self.builder.ins().bor(float_hit, int_hit)
                }
                JitKind::Num(_) => {
                    // An integer container: `Int` compares exactly, `Float` by value.
                    let widened = widen_to_i64(&mut self.builder, other.0, other.1);
                    let as_float = self
                        .builder
                        .ins()
                        .bitcast(types::F64, MemFlags::new(), any.bits);
                    let wide_float = self.builder.ins().fcvt_from_sint(types::F64, widened);
                    let float_eq = self.builder.ins().fcmp(FloatCC::Equal, as_float, wide_float);
                    let int_eq = self.builder.ins().icmp(IntCC::Equal, any.bits, widened);
                    let is_float = self.builder.ins().icmp_imm(
                        IntCC::Equal,
                        any.tag,
                        zun_core::AnyTag::Float as i64,
                    );
                    let is_int = self.builder.ins().icmp_imm(
                        IntCC::Equal,
                        any.tag,
                        zun_core::AnyTag::Int as i64,
                    );
                    let float_hit = self.builder.ins().band(is_float, float_eq);
                    let int_hit = self.builder.ins().band(is_int, int_eq);
                    self.builder.ins().bor(float_hit, int_hit)
                }
                JitKind::Bool => {
                    let is_bool = self.builder.ins().icmp_imm(
                        IntCC::Equal,
                        any.tag,
                        zun_core::AnyTag::Bool as i64,
                    );
                    let flag = self.builder.ins().uextend(types::I64, other.0);
                    let bits_equal = self.builder.ins().icmp(IntCC::Equal, any.bits, flag);
                    // Tier 0 reads a boxed bool as `payload != 0`; a stored
                    // payload is only ever 0 or 1.
                    self.builder.ins().band(is_bool, bits_equal)
                }
                kind => return Err(format!("comparison of an any with a {kind:?} value")),
            }
        };
        let result = if equal {
            same
        } else {
            self.builder.ins().bxor_imm(same, 1)
        };
        Ok(self.builder.ins().uextend(types::I32, result))
    }

    /// `x == null` and `x != null`, the one loose comparison with a closed form.
    ///
    /// Sema turns `==`/`!=` into a `looseEquals` builtin call whenever the two
    /// static types are not the same primitive, which includes every comparison
    /// against the `null` literal — so `while (p != null)` on a list walk became
    /// a host call per iteration, or, because `!=` wraps the call in
    /// `const.false; cmp.eq`, kept the whole loop on Tier 0.
    ///
    /// Against a literal `null` or `undefined` the answer does not need the
    /// general algorithm: ECMAScript's loose equality says `x == null` is true
    /// exactly when `x` is `null` or `undefined`, for every other operand type.
    /// That is two tag compares. `compare_any` already emits one of them for the
    /// strict form; the loose one differs only in accepting both tags.
    ///
    /// `None` when the shape is not this one, so the caller falls through to the
    /// ordinary bridged call.
    pub(crate) fn emit_loose_equals_nullish(&mut self, a: Slot, b: Slot) -> Option<Value> {
        // One side must be a literal nullish constant this region pushed, the
        // other an `any` carrier whose tag can be read.
        let nullish = |this: &Self, slot: Slot| {
            matches!(
                this.any_consts.get(&slot.0),
                Some(AnyConst::Null | AnyConst::Undef)
            )
        };
        let any_slot = match (a.1 == JitKind::Other, b.1 == JitKind::Other) {
            (true, _) if nullish(self, b) => a,
            (_, true) if nullish(self, a) => b,
            _ => return None,
        };
        // Both constants mean the same test, so which literal was written does
        // not matter: `x == null` and `x == undefined` are the same predicate.
        let any = self.any_of(any_slot).ok()?;
        let is_null =
            self.builder
                .ins()
                .icmp_imm(IntCC::Equal, any.tag, zun_core::AnyTag::Null as i64);
        let is_void =
            self.builder
                .ins()
                .icmp_imm(IntCC::Equal, any.tag, zun_core::AnyTag::Void as i64);
        let nullish = self.builder.ins().bor(is_null, is_void);
        // `icmp` answers `I8`; a boolean slot is wider, so extend before it is
        // stored or compared (the project's Cranelift rule 4).
        Some(self.builder.ins().uextend(types::I32, nullish))
    }

    /// `ldelem` into an `any`: the helper writes a carrier, which is read back
    /// right after the call (the helper does not allocate or collect).
    pub(crate) fn emit_array_load_any(
        &mut self,
        stack: &mut Vec<Slot>,
        array: Value,
        index: Value,
    ) {
        let carrier = self.carrier_area();
        // An out-of-bounds read leaves the area untouched; seed it as `undefined`.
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
        let any = self.load_carrier(carrier);
        self.push_any(stack, any);
    }

    /// `<kind>ArrayGetAny`: one typed-array element as an `any`, or `undefined`
    /// outside the view. Same carrier protocol as [`Self::emit_array_load_any`]:
    /// the helper writes the carrier only for an in-range read, so it is seeded
    /// as `undefined`, and the helper neither allocates nor collects.
    pub(crate) fn emit_typed_array_get_any(
        &mut self,
        stack: &mut Vec<Slot>,
    ) -> Result<(), String> {
        let (index, index_kind) = stack.pop().ok_or("typed array read index")?;
        let (view, view_kind) = stack.pop().ok_or("typed array read receiver")?;
        if view_kind != JitKind::Object {
            return Err("a typed array read requires a managed view".into());
        }
        if !matches!(index_kind, JitKind::Num(_)) {
            return Err("a typed array read requires a numeric index".into());
        }
        self.builder.declare_value_needs_stack_map(view);
        let index = widen_to_i64(&mut self.builder, index, index_kind);
        let carrier = self.carrier_area();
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
            "zun_jit_typed_array_get_any",
            &[types::I64, types::I64, types::I64],
            &[types::I32],
        );
        self.builder.ins().call(load, &[view, index, carrier]);
        let any = self.load_carrier(carrier);
        self.push_any(stack, any);
        Ok(())
    }

    /// `Map.get` with an `any` key and an `any` result.
    pub(crate) fn emit_map_get_any(
        &mut self,
        stack: &mut Vec<Slot>,
        map: Value,
        key: AnyVal,
    ) {
        let key_payload = self.join_payload(key);
        let out = self.carrier_area();
        let helper = self.import(
            "zun_jit_map_get_any",
            &[types::I64, types::I64, types::I64, types::I64],
            &[types::I32],
        );
        self.builder
            .ins()
            .call(helper, &[map, key.tag, key_payload, out]);
        let any = self.load_carrier(out);
        self.push_any(stack, any);
    }
}

impl Translator<'_> {
    /// `arrayIteratorNew`: the iterator is a raw object reference (Tier 0 pushes a
    /// `Value::Object`, with no `box.any`); a following `stloc` into an `any` local
    /// boxes it.
    pub(crate) fn emit_array_iterator_new(&mut self, stack: &mut Vec<Slot>) -> Result<(), String> {
        let (array, kind) = stack.pop().ok_or("arrayIteratorNew operand")?;
        if !matches!(kind, JitKind::Array | JitKind::Object) {
            return Err("arrayIteratorNew requires an array".into());
        }
        self.builder.declare_value_needs_stack_map(array);
        let new = self.import("zun_jit_array_iterator_new", &[types::I64], &[types::I64]);
        let call = self.builder.ins().call(new, &[array]);
        let iterator = self.builder.inst_results(call)[0];
        self.builder.declare_value_needs_stack_map(iterator);
        stack.push((iterator, JitKind::Object));
        Ok(())
    }

    /// The iterator reference of an `any` operand. Eligibility admits an `any`
    /// here only on a local written solely by `arrayIteratorNew`, so the payload
    /// is always the iterator object.
    fn array_iterator_operand(&mut self, stack: &mut Vec<Slot>) -> Result<Value, String> {
        let slot = stack.pop().ok_or("array iterator operand")?;
        match slot.1 {
            JitKind::Other => {
                let any = self.any_of(slot)?;
                self.builder.declare_value_needs_stack_map(any.obj);
                Ok(self.join_payload(any))
            }
            JitKind::Object => {
                self.builder.declare_value_needs_stack_map(slot.0);
                Ok(slot.0)
            }
            other => Err(format!("array iterator operand of kind {other:?}")),
        }
    }

    /// `arrayIteratorDone`: a flag, from the same `Heap::array_iterator_done` as Tier 0.
    pub(crate) fn emit_array_iterator_done(&mut self, stack: &mut Vec<Slot>) -> Result<(), String> {
        let iterator = self.array_iterator_operand(stack)?;
        let done = self.import("zun_jit_array_iterator_done", &[types::I64], &[types::I32]);
        let call = self.builder.ins().call(done, &[iterator]);
        let flag = self.builder.inst_results(call)[0];
        stack.push((flag, JitKind::Bool));
        Ok(())
    }

    /// `arrayIteratorNext`: an `any` through the carrier, `undefined` when the
    /// iterator is exhausted (as Tier 0's `unwrap_or(Value::Void)`). The step can
    /// allocate in key/entries mode, so the result is an ordinary stack-mapped `any`.
    pub(crate) fn emit_array_iterator_next(&mut self, stack: &mut Vec<Slot>) -> Result<(), String> {
        let iterator = self.array_iterator_operand(stack)?;
        let carrier = self.carrier_area();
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
        let next = self.import(
            "zun_jit_array_iterator_next",
            &[types::I64, types::I64],
            &[types::I32],
        );
        self.builder.ins().call(next, &[iterator, carrier]);
        let any = self.load_carrier(carrier);
        self.push_any(stack, any);
        Ok(())
    }
}

/// Convert an integer or bool scalar to the `i64` an `Any::int` carries (sign or
/// zero extended by the source kind, as `Value::Int`'s `i64` container is).
pub(crate) fn widen_to_i64(builder: &mut FunctionBuilder, value: Value, kind: JitKind) -> Value {
    let ty = builder.func.dfg.value_type(value);
    if ty == types::I64 {
        value
    } else if is_signed(kind) {
        builder.ins().sextend(types::I64, value)
    } else {
        builder.ins().uextend(types::I64, value)
    }
}

/// Split a boundary `(tag, payload)` pair into `(bits, obj)` with a builder that
/// is not (yet) owned by a [`Translator`] (the function prologue). Together with
/// [`Translator::join_payload`] this is the only place where the tag decides
/// whether a payload is a reference, derived from
/// [`zun_core::AnyTag::MANAGED_REFERENCE`].
pub(crate) fn split_payload_in(
    builder: &mut FunctionBuilder,
    tag: Value,
    payload: Value,
) -> (Value, Value) {
    let object_tag = builder.ins().iconst(types::I64, OBJECT_TAG);
    let is_object = builder.ins().icmp(IntCC::Equal, tag, object_tag);
    let zero = builder.ins().iconst(types::I64, 0);
    let obj = builder.ins().select(is_object, payload, zero);
    let bits = builder.ins().select(is_object, zero, payload);
    (bits, obj)
}

impl Translator<'_> {
    /// Pop a branch condition. An `any` runs the interpreter's `is_truthy`; any
    /// other kind is already a flag.
    pub(crate) fn branch_condition(&mut self, stack: &mut Vec<Slot>) -> Result<Value, String> {
        let slot = stack.pop().ok_or("stack underflow")?;
        match slot.1 {
            JitKind::Other => {
                let any = self.any_of(slot)?;
                Ok(self.any_truthy(any))
            }
            // A number is truthy unless it is 0, -0 or NaN, as Tier 0's `is_truthy`.
            JitKind::Num(NumKind::F64 | NumKind::F32) => {
                let zero = if slot.1 == JitKind::Num(NumKind::F32) {
                    self.builder.ins().f32const(0.0)
                } else {
                    self.builder.ins().f64const(0.0)
                };
                Ok(self
                    .builder
                    .ins()
                    .fcmp(FloatCC::OrderedNotEqual, slot.0, zero))
            }
            // A string is truthy when it is not empty (a handle is never the test).
            JitKind::String => {
                let length_fn = self.import("zun_jit_string_length", &[types::I64], &[types::I64]);
                let call = self.builder.ins().call(length_fn, &[slot.0]);
                let length = self.builder.inst_results(call)[0];
                Ok(self
                    .builder
                    .ins()
                    .icmp_imm(IntCC::SignedGreaterThan, length, 0))
            }
            _ => Ok(slot.0),
        }
    }
}

impl Translator<'_> {
    /// Make `slot` fit a parameter / local of kind `want`: an `any` slot meets an
    /// `any` slot unchanged, a typed value meeting an `any` slot is boxed (as the
    /// interpreter's `box_any` would), an `any` meeting a typed slot is refused
    /// (it needs an `unbox.any`), and typed meets typed as before.
    pub(crate) fn coerce_slot(
        &mut self,
        slot: Slot,
        want: JitKind,
        what: &str,
    ) -> Result<Slot, String> {
        match (slot.1 == JitKind::Other, want == JitKind::Other) {
            (true, true) => Ok(slot),
            (false, true) => {
                let any = self.box_to_any(slot.0, slot.1)?;
                let mut tmp = Vec::with_capacity(1);
                self.push_any(&mut tmp, any);
                Ok(tmp[0])
            }
            (true, false) => Err(format!("{what}: an any value meets a {want:?} slot")),
            (false, false) => {
                require_reference_agreement(slot.1, want, what)?;
                Ok(slot)
            }
        }
    }
}

impl Translator<'_> {
    /// Whether this instruction consumes an `any` **into an `any`-kind field**,
    /// which both `stfld` and `newobj` lower through
    /// `zun_jit_store_any_field`. A `newobj` qualifies when any field of the
    /// class is `any`; `op_new_obj` then checks each initializer against its own
    /// field, and eligibility checks the same thing, so the two cannot disagree
    /// about which class is constructible.
    fn any_field_consumer(&self, instr: &zun_il::Instruction, stack: &[Slot]) -> bool {
        let Operand::Token(token) = instr.operand else {
            return false;
        };
        let field_is_any = |rid: u32| {
            self.zm
                .tables
                .field_defs
                .get((rid as usize).wrapping_sub(1))
                .is_some_and(|f| f.kind == zun_il::FIELD_ANY)
        };
        match instr.opcode {
            Opcode::StoreField => field_is_any(token.rid()),
            // Per operand, not per instruction: a class may hold an `any` field
            // *and* typed ones, and an `any` initializer for a typed field has
            // no lowering. Answering `true` for the whole `newobj` dispensed
            // with the check for every initializer, which let such a method
            // past the gate and fail later inside the translator.
            Opcode::NewObj => self
                .zm
                .tables
                .type_defs
                .get((token.rid() as usize).wrapping_sub(1))
                .is_some_and(|ty| {
                    let count = (ty.field_end - ty.field_start) as usize;
                    let top = stack.len().saturating_sub(count);
                    (ty.field_start..ty.field_end).enumerate().all(
                        |(position, field_rid)| match stack.get(top + position) {
                            Some(&(_, JitKind::Other)) => field_is_any(field_rid),
                            _ => true,
                        },
                    )
                }),
            _ => false,
        }
    }

    /// Refuse an opcode whose operands include an `any` unless the opcode has a
    /// lowered form for it. The IL is not strictly typed (an `any` can reach a
    /// number parameter, an arithmetic operand or a field store without an
    /// `unbox.any`), and an unlowered consumer would read the tag word as a
    /// number or an address.
    pub(crate) fn refuse_any_operands(
        &self,
        instr: &zun_il::Instruction,
        stack: &[Slot],
    ) -> Result<(), String> {
        let opcode = instr.opcode;
        // An `any`-kind field takes an `any`: both `stfld` and `newobj` store
        // it through `zun_jit_store_any_field` rather than into the object's
        // slot. Decided per field, not per opcode, so an `any` reaching a
        // *typed* field is still refused below.
        if self.any_field_consumer(instr, stack) {
            return Ok(());
        }
        let handles_any = matches!(
            opcode,
            Opcode::Nop
                | Opcode::LoadLocal
                | Opcode::StoreLocal
                | Opcode::Pop
                | Opcode::Dup
                | Opcode::BranchTrue
                | Opcode::BranchFalse
                | Opcode::Branch
                | Opcode::Ret
                | Opcode::Call
                | Opcode::CallVirt
                | Opcode::CallIndirect
                | Opcode::CallBuiltin
                | Opcode::CmpEq
                | Opcode::CmpNe
                // A relational compare has a lowered form for exactly one shape
                // (one `any` against an `f64`, behind a tag guard with a deopt
                // exit). Every other shape is refused by `compare` itself, which
                // owns the decision because only it can see the operand kinds and
                // the residual stack.
                | Opcode::CmpLt
                | Opcode::CmpLe
                | Opcode::CmpGt
                | Opcode::CmpGe
                | Opcode::BoxAny
                | Opcode::UnboxAny
                | Opcode::CastClass
                | Opcode::LoadArray
                | Opcode::StoreArray
                | Opcode::LoadDynamic
                | Opcode::StoreDynamic
                | Opcode::ArrayPush
        );
        if handles_any {
            return Ok(());
        }
        let zun_il::StackEffect::Fixed { pops, .. } = opcode.stack_effect() else {
            return Ok(());
        };
        let top = stack.len().saturating_sub(pops as usize);
        if stack[top..].iter().any(|&(_, kind)| kind == JitKind::Other) {
            return Err(format!("{opcode:?} on an any operand has no lowered form"));
        }
        Ok(())
    }
}

impl Translator<'_> {
    /// A narrow index as 64 bits: `-1` stays negative, and so out of range.
    pub(crate) fn widen_index(&mut self, index: Value, kind: JitKind) -> Value {
        if matches!(kind, JitKind::Num(NumKind::I8 | NumKind::I16 | NumKind::I32)) {
            self.builder.ins().sextend(types::I64, index)
        } else {
            self.builder.ins().uextend(types::I64, index)
        }
    }

    /// `numberToIndex`: an `f64` as an unsigned 64-bit element index. The ordinary
    /// conversion (`fcvt_to_sint_sat`, which is what Tier 0's `as i64` does) for a
    /// whole number, and out of range for anything else, which names no element.
    /// Same function as `zun_core::number_to_index`.
    pub(crate) fn emit_number_to_index(&mut self, stack: &mut Vec<Slot>) -> Result<(), String> {
        let (value, kind) = stack.pop().ok_or("numberToIndex operand")?;
        if kind != JitKind::Num(NumKind::F64) {
            return Err(format!("numberToIndex takes an f64, not {kind:?}"));
        }
        let converted = self.builder.ins().fcvt_to_sint_sat(types::I64, value);
        let back = self.builder.ins().fcvt_from_sint(types::F64, converted);
        let whole = self.builder.ins().fcmp(FloatCC::Equal, back, value);
        let out_of_range = self.builder.ins().iconst(types::I64, zun_core::NOT_AN_INDEX);
        let index = self.builder.ins().select(whole, converted, out_of_range);
        stack.push((index, JitKind::Num(NumKind::U64)));
        Ok(())
    }

    /// `numberCoerceStrict` — the ToNumber sema emits for the `any` operand of a
    /// numeric operator, and so for every unary `+` (desugared to `(x as any) - 0`).
    ///
    /// Lowered as the identity it is, and **only** where it is one: when the
    /// operand is a carrier this region itself produced by `box.any` from a slot
    /// of kind exactly `Num(F64)`. `op_box_any` records that pair in `any_boxed`,
    /// so the lookup succeeding *is* the proof. The carrier's tag is then
    /// `AnyTag::Float` by construction and the native hands the payload straight
    /// back — which is also what Tier 0 does without a call, in
    /// `builtins::try_inline_number_coerce`. So this emits no IR and the two
    /// tiers run the same semantic.
    ///
    /// The restriction is not conservatism, it is the whole soundness argument.
    /// ToNumber of a value that is *not* a number is a string parse, a `valueOf`
    /// call, or a TypeError for a BigInt or a Symbol, and none of those is the
    /// identity. An `f64`-typed slot can hold such a value in **Tier 0** — one
    /// `as any` at a call site is enough (`(f as any)({ valueOf() { return 42 } })`
    /// reaches a `number` parameter) — but never in Tier 1: `jit_hook::packs_into`
    /// refuses to enter compiled code when a referenced slot's representation
    /// disagrees with its declared kind, so a `Num(F64)` slot here is a float
    /// register. Anything else returns `Err` and keeps the region on Tier 0, where
    /// the native runs; `eligible::any_operand_forms_rejections` mirrors the same
    /// shape so eligibility and this decision agree.
    pub(crate) fn emit_number_coerce_strict(
        &mut self,
        stack: &mut Vec<Slot>,
        pc: usize,
    ) -> Result<(), String> {
        let slot = stack.pop().ok_or("numberCoerceStrict operand")?;
        if let Some(inner) = self.any_boxed.get(&slot.0).copied() {
            if inner.1 == JitKind::Num(NumKind::F64) {
                stack.push(inner);
                return Ok(());
            }
        }
        // The carrier came from somewhere this region cannot see into — a
        // dynamic property load, most often. Its tag is not known statically,
        // so the identity above is not available; but a **guard** is, and the
        // same deopt exit the `unbox.any` string guard uses answers the rest.
        //
        // Tag `Float` and the payload is the number, exactly as above. Any
        // other tag leaves: Tier 0 re-executes this `numberCoerceStrict` and
        // runs the native, which is what makes the string parse, the `valueOf`
        // call and the BigInt/Symbol `TypeError` keep working without a
        // throwing thunk here. The guard is what buys the loop its native
        // code; before it, one `o.s` read kept a whole loop on Tier 0 (the
        // `obj_literal` row of `bench/dotnet`, 1,005 ms against .NET's 220 ms).
        //
        // The conditions mirror the string guard, and for its reasons: an OSR
        // exit must exist to deopt into, and no other `any` may sit below on
        // the operand stack, because the deopt site has to be reconstructible
        // and an opaque carrier below is not.
        let guardable = self.osr_exit.is_some() && !stack.iter().any(|s| s.1 == JitKind::Other);
        if guardable {
            if let Ok(any) = self.any_of(slot) {
                let not_float = self.builder.ins().icmp_imm(
                    IntCC::NotEqual,
                    any.tag,
                    zun_core::AnyTag::Float as i64,
                );
                // The site is the state BEFORE the pop, so the operand goes
                // back on top: Tier 0 pops it itself.
                let mut site = stack.clone();
                site.push(slot);
                if self.emit_deopt_exit(not_float, pc, &site).is_ok() {
                    let value = self
                        .builder
                        .ins()
                        .bitcast(types::F64, MemFlags::new(), any.bits);
                    stack.push((value, JitKind::Num(NumKind::F64)));
                    return Ok(());
                }
            }
        }
        stack.push(slot);
        Err("numberCoerceStrict of an operand this region did not box from an f64".into())
    }
}
