//! Arithmetic, comparison, and numeric-conversion lowering for the typed JIT.
//!
//! Each method pops its operands from the evaluation stack, emits the signed or
//! unsigned integer, float, or conversion instruction selected by the operand
//! kind, and pushes the result. Extracted verbatim from `translate/mod.rs`; the
//! single opcode dispatcher that calls these lives there.

use super::*;

impl Translator<'_> {
    pub(crate) fn int_bin(&mut self, stack: &mut Vec<Slot>, op: IntOp) -> Result<(), String> {
        let (b, _) = stack.pop().ok_or("stack underflow")?;
        let (a, k) = stack.pop().ok_or("stack underflow")?;
        let signed = is_signed(k);
        let ins = self.builder.ins();
        let r = match op {
            IntOp::Add => ins.iadd(a, b),
            IntOp::Sub => ins.isub(a, b),
            IntOp::Mul => ins.imul(a, b),
            IntOp::Div if signed => ins.sdiv(a, b),
            IntOp::Div => ins.udiv(a, b),
            IntOp::Rem if signed => ins.srem(a, b),
            IntOp::Rem => ins.urem(a, b),
            IntOp::And => ins.band(a, b),
            IntOp::Or => ins.bor(a, b),
            IntOp::Xor => ins.bxor(a, b),
            // Cranelift masks the shift amount to the controlling type's width,
            // matching JS's `& 31` for i32 and the Tier 0 masking.
            IntOp::Shl => ins.ishl(a, b),
            // `>>` is arithmetic for signed operands, logical for unsigned.
            IntOp::Shr if signed => ins.sshr(a, b),
            IntOp::Shr => ins.ushr(a, b),
            // `>>>` is always logical.
            IntOp::UShr => ins.ushr(a, b),
        };
        stack.push((r, k));
        Ok(())
    }

    /// Integer exponentiation `a ** b`, wrapping to the operand kind, as an
    /// inline loop (exponentiation by squaring). Wrapping multiply is a ring
    /// homomorphism, so this agrees with the Tier 0 `bin_int_pow` bit-for-bit
    /// regardless of the squaring order. A negative exponent yields 1.
    pub(crate) fn int_pow(&mut self, stack: &mut Vec<Slot>) -> Result<(), String> {
        let (b, _) = stack.pop().ok_or("stack underflow")?;
        let (a, k) = stack.pop().ok_or("stack underflow")?;
        let ty = self.builder.func.dfg.value_type(a);

        // The exponent as an unsigned i64 count: negative clamps to 0.
        let exp0 = if is_signed(k) {
            let wide = if ty == types::I64 {
                b
            } else {
                self.builder.ins().sextend(types::I64, b)
            };
            let zero = self.builder.ins().iconst(types::I64, 0);
            self.builder.ins().smax(wide, zero)
        } else if ty == types::I64 {
            b
        } else {
            self.builder.ins().uextend(types::I64, b)
        };
        let acc0 = self.builder.ins().iconst(ty, 1);

        let header = self.builder.create_block();
        let body = self.builder.create_block();
        let exit = self.builder.create_block();
        self.builder.append_block_param(header, ty); // acc
        self.builder.append_block_param(header, ty); // base
        self.builder.append_block_param(header, types::I64); // exp
        self.builder.append_block_param(exit, ty); // result

        self.builder.ins().jump(
            header,
            &[
                BlockArg::from(acc0),
                BlockArg::from(a),
                BlockArg::from(exp0),
            ],
        );

        self.builder.switch_to_block(header);
        let acc = self.builder.block_params(header)[0];
        let base = self.builder.block_params(header)[1];
        let exp = self.builder.block_params(header)[2];
        let zero64 = self.builder.ins().iconst(types::I64, 0);
        let done = self.builder.ins().icmp(IntCC::Equal, exp, zero64);
        self.builder
            .ins()
            .brif(done, exit, &[BlockArg::from(acc)], body, &[]);

        self.builder.switch_to_block(body);
        let one64 = self.builder.ins().iconst(types::I64, 1);
        let bit = self.builder.ins().band(exp, one64);
        let take = self.builder.ins().icmp(IntCC::NotEqual, bit, zero64);
        let acc_mul = self.builder.ins().imul(acc, base);
        let acc_next = self.builder.ins().select(take, acc_mul, acc);
        let base_next = self.builder.ins().imul(base, base);
        let exp_next = self.builder.ins().ushr(exp, one64);
        self.builder.ins().jump(
            header,
            &[
                BlockArg::from(acc_next),
                BlockArg::from(base_next),
                BlockArg::from(exp_next),
            ],
        );

        // The loop header is only fully known once the back-edge from `body`
        // is emitted; seal in dependency order.
        self.builder.seal_block(body);
        self.builder.seal_block(header);
        self.builder.seal_block(exit);

        self.builder.switch_to_block(exit);
        let result = self.builder.block_params(exit)[0];
        stack.push((result, k));
        Ok(())
    }

    pub(crate) fn float_bin(&mut self, stack: &mut Vec<Slot>, op: FloatOp) -> Result<(), String> {
        let (b, _) = stack.pop().ok_or("stack underflow")?;
        let (a, k) = stack.pop().ok_or("stack underflow")?;
        let ins = self.builder.ins();
        let r = match op {
            FloatOp::Add => ins.fadd(a, b),
            FloatOp::Sub => ins.fsub(a, b),
            FloatOp::Mul => ins.fmul(a, b),
            FloatOp::Div => ins.fdiv(a, b),
            // IEEE-754 2019 minimum/maximum: NaN propagates and -0.0 sorts
            // below +0.0, which is what `Math.min`/`Math.max` and the Tier 0
            // `js_min`/`js_max` do. The equivalence suite pins both edges.
            FloatOp::Min => ins.fmin(a, b),
            FloatOp::Max => ins.fmax(a, b),
        };
        stack.push((r, k));
        Ok(())
    }

    /// Float remainder (`RemF64`, JS `%`). Cranelift has no float-remainder
    /// instruction, and the inline identity `a - b*trunc(a/b)` diverges when the
    /// divisor is infinite (it yields NaN where C `fmod`, and the Tier 0 `a % b`,
    /// return `a`), so the remainder is a libcall to `zun_jit_math_fmod`.
    pub(crate) fn float_rem(&mut self, stack: &mut Vec<Slot>) -> Result<(), String> {
        let (b, _) = stack.pop().ok_or("stack underflow")?;
        let (a, k) = stack.pop().ok_or("stack underflow")?;
        let fref = self.math_fmod_fref();
        let inst = self.builder.ins().call(fref, &[a, b]);
        let r = self.builder.inst_results(inst)[0];
        stack.push((r, k));
        Ok(())
    }

    /// `min`/`max` over integers, picking the signed or unsigned instruction
    /// from the operand kind — the same rule `compare` uses for `icmp`.
    pub(crate) fn int_minmax(&mut self, stack: &mut Vec<Slot>, is_min: bool) -> Result<(), String> {
        let (b, _) = stack.pop().ok_or("stack underflow")?;
        let (a, k) = stack.pop().ok_or("stack underflow")?;
        let signed = is_signed(k);
        let ins = self.builder.ins();
        let r = match (is_min, signed) {
            (true, true) => ins.smin(a, b),
            (true, false) => ins.umin(a, b),
            (false, true) => ins.smax(a, b),
            (false, false) => ins.umax(a, b),
        };
        stack.push((r, k));
        Ok(())
    }

    /// `Math.round`, branchlessly.
    ///
    /// Mirrors the Tier 0 `js_round`: take the fractional part rather than
    /// adding 0.5, because `0.49999999999999994 + 0.5` rounds up to exactly
    /// `1.0` and would answer 1 where JS answers 0. NaN and the infinities
    /// need no special case — the subtraction yields NaN, the comparison is
    /// false, and `floor` already returned the right value.
    pub(crate) fn round_f64(&mut self, stack: &mut Vec<Slot>) -> Result<(), String> {
        let (x, k) = stack.pop().ok_or("stack underflow")?;
        let ty = self.builder.func.dfg.value_type(x);
        let half = self.fconst(ty, 0.5)?;
        let one = self.fconst(ty, 1.0)?;
        let zero = self.fconst(ty, 0.0)?;

        let truncated = self.builder.ins().floor(x);
        let fraction = self.builder.ins().fsub(x, truncated);
        let round_up = self
            .builder
            .ins()
            .fcmp(FloatCC::GreaterThanOrEqual, fraction, half);
        let incremented = self.builder.ins().fadd(truncated, one);
        let rounded = self.builder.ins().select(round_up, incremented, truncated);

        // A zero result takes the sign of the input: -0.4 rounds to -0.
        let is_zero = self.builder.ins().fcmp(FloatCC::Equal, rounded, zero);
        let signed_zero = self.builder.ins().fcopysign(zero, x);
        let result = self.builder.ins().select(is_zero, signed_zero, rounded);

        stack.push((result, k));
        Ok(())
    }

    /// `Math.sign`: NaN and both zeros pass through, everything else is ±1.
    pub(crate) fn sign_f64(&mut self, stack: &mut Vec<Slot>) -> Result<(), String> {
        let (x, k) = stack.pop().ok_or("stack underflow")?;
        let ty = self.builder.func.dfg.value_type(x);
        let one = self.fconst(ty, 1.0)?;
        let zero = self.fconst(ty, 0.0)?;

        // `Unordered(x, x)` is the NaN test; equality with zero catches both
        // signed zeros at once.
        let is_nan = self.builder.ins().fcmp(FloatCC::Unordered, x, x);
        let is_zero = self.builder.ins().fcmp(FloatCC::Equal, x, zero);
        let passthrough = self.builder.ins().bor(is_nan, is_zero);
        let magnitude = self.builder.ins().fcopysign(one, x);
        let result = self.builder.ins().select(passthrough, x, magnitude);

        stack.push((result, k));
        Ok(())
    }

    /// A float constant of `ty`, which is F32 or F64.
    pub(crate) fn fconst(&mut self, ty: Type, value: f64) -> Result<Value, String> {
        Ok(match ty {
            types::F32 => self.builder.ins().f32const(value as f32),
            types::F64 => self.builder.ins().f64const(value),
            other => return Err(format!("expected a float type, got {other}")),
        })
    }

    pub(crate) fn int_un(&mut self, stack: &mut Vec<Slot>, op: IntUnOp) -> Result<(), String> {
        let (a, k) = stack.pop().ok_or("stack underflow")?;
        let ins = self.builder.ins();
        let r = match op {
            IntUnOp::Clz => ins.clz(a),
            IntUnOp::Ctz => ins.ctz(a),
            IntUnOp::Popcnt => ins.popcnt(a),
        };
        stack.push((r, k));
        Ok(())
    }

    pub(crate) fn float_un(&mut self, stack: &mut Vec<Slot>, op: FloatUnOp) -> Result<(), String> {
        let (a, k) = stack.pop().ok_or("stack underflow")?;
        let ins = self.builder.ins();
        let r = match op {
            FloatUnOp::Sqrt => ins.sqrt(a),
            FloatUnOp::Abs => ins.fabs(a),
            FloatUnOp::Neg => ins.fneg(a),
            FloatUnOp::Floor => ins.floor(a),
            FloatUnOp::Ceil => ins.ceil(a),
            FloatUnOp::Trunc => ins.trunc(a),
        };
        stack.push((r, k));
        Ok(())
    }

    /// `cmp.lt` / `cmp.le` / `cmp.gt` / `cmp.ge` where exactly one operand is an
    /// `any` and the other is a typed `f64`, behind a numeric tag guard with a
    /// deopt exit.
    ///
    /// Tier 0 runs `coerce_relational_operands` then `compare` for these opcodes.
    /// When the `any` carries an `Int` or a `Float`, both operands are already
    /// numeric: the coercion is a no-op (`needs` is false) and `compare` takes its
    /// `Int`/`Float` x `Float` arm, which is exactly `x as f64` against `y`. So the
    /// guarded path is an ordered `fcmp` of that conversion, and nothing else needs
    /// to be modelled here.
    ///
    /// Every other tag (a string, an object with `valueOf`, a BigInt, a Symbol that
    /// throws, `null`/`undefined`, a bool) goes through ToPrimitive, BigInt ordering
    /// or a TypeError, none of which has an inline form. Those deopt: Tier 0
    /// re-executes this whole instruction, so a user `valueOf` runs exactly once.
    /// The guard is pure -- `any_of` emits no IR and calls nothing -- so the
    /// compiled side has executed no part of the comparison when it hands back.
    ///
    /// **Not** `any_to_f64` / `zun_jit_any_to_number`: those implement
    /// `stack::to_number`, where an object or a symbol becomes `NaN` with no
    /// `valueOf`, no throw and no BigInt ordering. They are the wrong semantic here
    /// even though they have the right shape.
    fn relational_any_f64(
        &mut self,
        a: Slot,
        b: Slot,
        cmp: Cmp,
        pc: usize,
        residual: &[Slot],
    ) -> Result<Value, String> {
        let f64_kind = JitKind::Num(NumKind::F64);
        // Exactly one `any`, the other exactly an `f64`. An integer or bool kind on
        // the other side would make Tier 0 take a different `compare` arm (an exact
        // integer compare), and `f32` is not a representation Tier 0 ever holds here.
        let any_slot = match (a.1, b.1) {
            (JitKind::Other, other) if other == f64_kind => a,
            (other, JitKind::Other) if other == f64_kind => b,
            _ => return Err("relational comparison of an any value".into()),
        };
        // A literal `null` / `undefined` fails the guard on every iteration, so the
        // lowering would be a loop that only ever deopts.
        if self.any_consts.contains_key(&any_slot.0) {
            return Err("relational comparison of a literal null/undefined".into());
        }
        // Same restriction as the `unbox.any` string guard (`op_unbox_any`): another
        // `any` further down the stack has an unknown consumer, so the "Tier 0
        // re-executes this instruction" argument does not cover it.
        if residual.iter().any(|slot| slot.1 == JitKind::Other) {
            return Err(
                "relational comparison of an any value below another any operand".into(),
            );
        }
        // A whole-method translation has no deopt exit; leave it on Tier 0 as before.
        if self.osr_exit.is_none() {
            return Err("relational comparison of an any value needs a deopt exit".into());
        }
        let any = self.any_of(any_slot)?;
        // `AnyTag::Int` is 0 and `AnyTag::Float` is 1, so "not a number" is one
        // unsigned compare against `Float` -- the idiom `any_truthy` uses for the
        // scalar tags.
        let not_numeric = self.builder.ins().icmp_imm(
            IntCC::UnsignedGreaterThan,
            any.tag,
            zun_core::AnyTag::Float as i64,
        );
        // The site stack is the state before this instruction popped anything:
        // the residual stack plus both operands in source order.
        let mut site = residual.to_vec();
        site.push(a);
        site.push(b);
        self.emit_deopt_exit(not_numeric, pc, &site)?;

        let as_float = self
            .builder
            .ins()
            .bitcast(types::F64, MemFlags::new(), any.bits);
        // Tier 0 unboxes an `Int` tag as `Value::Int(bits, I64)` and its
        // `Int` x `Float` arm is `bits as f64`, on the full signed word -- including
        // a `u64` above `i64::MAX`, which Tier 0 also reads as a negative `i64`.
        let as_int = self.builder.ins().fcvt_from_sint(types::F64, any.bits);
        let is_float = self.builder.ins().icmp_imm(
            IntCC::Equal,
            any.tag,
            zun_core::AnyTag::Float as i64,
        );
        let numeric = self.builder.ins().select(is_float, as_float, as_int);
        // Source order: `a` is the deeper operand, `b` the shallower one.
        let (lhs, rhs) = if a.1 == JitKind::Other {
            (numeric, b.0)
        } else {
            (a.0, numeric)
        };
        // Ordered conditions: `NaN` answers false for all four, as Tier 0's
        // `PartialOrd` on `f64` does.
        let cc = match cmp {
            Cmp::Lt => FloatCC::LessThan,
            Cmp::Le => FloatCC::LessThanOrEqual,
            Cmp::Gt => FloatCC::GreaterThan,
            Cmp::Ge => FloatCC::GreaterThanOrEqual,
            Cmp::Eq | Cmp::Ne => {
                return Err("equality is not a relational comparison".into())
            }
        };
        let flag = self.builder.ins().fcmp(cc, lhs, rhs);
        Ok(self.builder.ins().uextend(types::I32, flag))
    }

    pub(crate) fn compare(
        &mut self,
        stack: &mut Vec<Slot>,
        cmp: Cmp,
        pc: usize,
    ) -> Result<(), String> {
        let (b, kb) = stack.pop().ok_or("stack underflow")?;
        let (a, k) = stack.pop().ok_or("stack underflow")?;
        if k == JitKind::Other || kb == JitKind::Other {
            let equal = match cmp {
                Cmp::Eq => true,
                Cmp::Ne => false,
                _ => {
                    let flag = self.relational_any_f64((a, k), (b, kb), cmp, pc, stack)?;
                    stack.push((flag, JitKind::Bool));
                    return Ok(());
                }
            };
            let flag = self.compare_any((a, k), (b, kb), equal)?;
            stack.push((flag, JitKind::Bool));
            return Ok(());
        }
        // Two strings compare by text. Their handles are not canonical (equal text
        // can occupy two table slots), so an integer compare of the handles would
        // answer `false` for equal strings. A relational compare has no lowering
        // here (the thunk would have to match the interpreter's ordering), so the
        // method stays on Tier 0.
        if k == JitKind::String && kb == JitKind::String {
            if !matches!(cmp, Cmp::Eq | Cmp::Ne) {
                return Err("relational comparison of strings".into());
            }
            self.builder.declare_value_needs_stack_map(a);
            self.builder.declare_value_needs_stack_map(b);
            let equals = self.import("zun_jit_string_equals", &[types::I64, types::I64], &[types::I32]);
            let call = self.builder.ins().call(equals, &[a, b]);
            let same = self.builder.inst_results(call)[0];
            let flag = if matches!(cmp, Cmp::Eq) {
                same
            } else {
                let one = self.builder.ins().iconst(types::I32, 1);
                self.builder.ins().bxor(same, one)
            };
            stack.push((flag, JitKind::Bool));
            return Ok(());
        }
        // A reference compares with a reference only (`p === null` is `Object` against
        // the zero handle); an `any` carrier is a pointer to a carrier, not a value.
        super::objects::require_reference_agreement(k, kb, "compare")?;
        let flag = if is_float(k) {
            let cc = match cmp {
                Cmp::Eq => FloatCC::Equal,
                Cmp::Ne => FloatCC::NotEqual,
                Cmp::Lt => FloatCC::LessThan,
                Cmp::Le => FloatCC::LessThanOrEqual,
                Cmp::Gt => FloatCC::GreaterThan,
                Cmp::Ge => FloatCC::GreaterThanOrEqual,
            };
            self.builder.ins().fcmp(cc, a, b)
        } else {
            let signed = is_signed(k);
            let cc = match cmp {
                Cmp::Eq => IntCC::Equal,
                Cmp::Ne => IntCC::NotEqual,
                Cmp::Lt if signed => IntCC::SignedLessThan,
                Cmp::Lt => IntCC::UnsignedLessThan,
                Cmp::Le if signed => IntCC::SignedLessThanOrEqual,
                Cmp::Le => IntCC::UnsignedLessThanOrEqual,
                Cmp::Gt if signed => IntCC::SignedGreaterThan,
                Cmp::Gt => IntCC::UnsignedGreaterThan,
                Cmp::Ge if signed => IntCC::SignedGreaterThanOrEqual,
                Cmp::Ge => IntCC::UnsignedGreaterThanOrEqual,
            };
            self.builder.ins().icmp(cc, a, b)
        };
        // icmp/fcmp yield I8; widen to the I32 boolean representation.
        let as_i32 = self.builder.ins().uextend(types::I32, flag);
        stack.push((as_i32, JitKind::Bool));
        Ok(())
    }

    /// Convert `v` of kind `from` to kind `to`, emitting the right widening,
    /// narrowing, and int/float conversions.
    pub(crate) fn convert(&mut self, v: Value, from: JitKind, to: JitKind) -> Value {
        let from_ty = clif_ty(from);
        let to_ty = clif_ty(to);
        let from_float = is_float(from);
        let to_float = is_float(to);

        match (from_float, to_float) {
            (false, false) => {
                // int -> int: match widths, extending by source signedness.
                let fb = from_ty.bits();
                let tb = to_ty.bits();
                if tb == fb {
                    v
                } else if tb < fb {
                    self.builder.ins().ireduce(to_ty, v)
                } else if is_signed(from) {
                    self.builder.ins().sextend(to_ty, v)
                } else {
                    self.builder.ins().uextend(to_ty, v)
                }
            }
            (false, true) => {
                // int -> float. Widen narrow ints to I32 first for the convert.
                let wide = self.widen_for_convert(v, from);
                if is_signed(from) {
                    self.builder.ins().fcvt_from_sint(to_ty, wide)
                } else {
                    self.builder.ins().fcvt_from_uint(to_ty, wide)
                }
            }
            (true, false) if to_ty.bits() < 64 => {
                // float -> narrow int: ECMAScript ToInt8/16/32 and ToUint8/16/32
                // (same result as `zun_core::to_int_wrapping`). Saturating alone
                // is wrong: `Infinity` would become the type's maximum and
                // `1e10` would lose its low bits. Never traps.
                let x = if from_ty == types::F64 { v } else { self.builder.ins().fpromote(types::F64, v) };
                let zero = self.builder.ins().f64const(0.0);
                // `x - x` is 0.0 for every finite x and NaN for NaN/+-Infinity.
                let diff = self.builder.ins().fsub(x, x);
                let finite = self.builder.ins().fcmp(FloatCC::Equal, diff, zero);
                // Reduce |x| modulo 2^64 exactly (power-of-two scaling, trunc
                // and the subtraction are all exact), then convert unsigned.
                let magnitude = self.builder.ins().fabs(x);
                let inv = self.builder.ins().f64const(1.0 / 18446744073709551616.0);
                let two64 = self.builder.ins().f64const(18446744073709551616.0);
                let scaled = self.builder.ins().fmul(magnitude, inv);
                let whole = self.builder.ins().trunc(scaled);
                let drop = self.builder.ins().fmul(whole, two64);
                let reduced = self.builder.ins().fsub(magnitude, drop);
                let low = self.builder.ins().fcvt_to_uint_sat(types::I64, reduced);
                let negated = self.builder.ins().ineg(low);
                let is_neg = self.builder.ins().fcmp(FloatCC::LessThan, x, zero);
                let signed = self.builder.ins().select(is_neg, negated, low);
                let zero_int = self.builder.ins().iconst(types::I64, 0);
                let wrapped = self.builder.ins().select(finite, signed, zero_int);
                self.builder.ins().ireduce(to_ty, wrapped)
            }
            (true, false) => {
                // float -> 64-bit int (the narrower kinds took the arm above). Tier 0
                // does `as_f64 as i64` for both `i64` and `u64` and reinterprets the
                // bits, so `-1.0` is `u64::MAX` (an index that is out of range), not
                // 0. `fcvt_to_uint_sat` saturates every negative to 0, which made
                // `a[-1]` read element 0, so both kinds use the signed saturating
                // convert (NaN -> 0, never traps). Same instruction count as before.
                self.builder.ins().fcvt_to_sint_sat(to_ty, v)
            }
            (true, true) => {
                if from_ty == to_ty {
                    v
                } else if to_ty == types::F64 {
                    self.builder.ins().fpromote(to_ty, v)
                } else {
                    self.builder.ins().fdemote(to_ty, v)
                }
            }
        }
    }

    /// Widen a narrow integer to I32 (for feeding int→float conversions).
    pub(crate) fn widen_for_convert(&mut self, v: Value, from: JitKind) -> Value {
        let ty = clif_ty(from);
        if ty.bits() >= 32 {
            v
        } else if is_signed(from) {
            self.builder.ins().sextend(types::I32, v)
        } else {
            self.builder.ins().uextend(types::I32, v)
        }
    }

    pub(crate) fn math_fmod_fref(&mut self) -> cranelift_codegen::ir::FuncRef {
        self.import(
            "zun_jit_math_fmod",
            &[types::F64, types::F64],
            &[types::F64],
        )
    }
}
