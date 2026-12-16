//! A concrete `call.indirect` lowered as a native `call` in the managed calling
//! convention, instead of the interpreter bridge.
//!
//! `op_call_indirect` used to end every concrete call in
//! `emit_bridged_indirect_dispatch`, which runs the callee on Tier 0. The token
//! of a concrete `call.indirect` is a monomorphism assertion (Tier 0 faults when
//! the function value is any other method, `zun_interp::call_fast` and the
//! general arm), so the callee is known at compile time. No inline cache and no
//! deoptimization is needed: a failed guard is not a speculation miss, it is the
//! very fault the interpreter raises, and it takes the same bridged call.
//!
//! ## Redirectable entries (drift)
//!
//! `CLAUDE.md` asks every JIT entry point to be patchable by an atomic pointer
//! swap. A direct `call fref` is a relocation resolved when the module is
//! finalized, so it is **not** patchable. `op_call` has the same property; this
//! lowering inherits it rather than fixing it. Tiering a callee up or down later
//! means recompiling its callers (or routing the call through the entry table),
//! and that is not done here.

use super::*;

impl Translator<'_> {
    /// Whether a concrete `call.indirect` to method `rid` may be a native `call`
    /// rather than the interpreter bridge, and the Cranelift function to call.
    ///
    /// The token proves *which method* the value names; it does not prove the
    /// value carries what that method's frame needs, so each condition below
    /// either answers `None` (keep the bridge, which behaves as Tier 0 does) or
    /// refuses the translation outright:
    ///
    /// - the callee is compiled (`func_ids`, the set whose definition
    ///   `Jit::callees` orders ahead of this method);
    /// - no rest parameter and no hidden receiver: the concrete path neither
    ///   packs trailing arguments nor prepends `undefined`, which is what the
    ///   dynamic path does for those (read from the recorded body facts);
    /// - no generator or async start, whose call creates a suspended object;
    /// - a closure body (`MethodBody::closure_env`) takes its environment as
    ///   local 0, an object reference. `fn_env_of` invents a constant 0 when no
    ///   environment was recorded for the value; a native call would hand that 0
    ///   to a body that reads captures from it, so the translation is **refused**
    ///   (the method stays on Tier 0, which faults the way a handle without an
    ///   environment always has).
    pub(crate) fn native_indirect_target(
        &self,
        rid: u32,
        callee: &MethodBody<'_>,
        recorded_environment: Option<Value>,
    ) -> Result<Option<FuncId>, String> {
        if !native_indirect_enabled() || !self.bridge_enabled {
            return Ok(None);
        }
        let Some(&target) = self.func_ids.get(&rid) else {
            return Ok(None);
        };
        if !native_indirect_callee_ok(self.zm, rid, callee) {
            return Ok(None);
        }
        if callee.closure_env {
            if recorded_environment.is_none() {
                return Err(
                    "a closure body is called through a function value with no recorded environment"
                        .into(),
                );
            }
            if callee.local_kinds.first().map(|&k| JitKind::from_byte(k)) != Some(JitKind::Object)
            {
                return Ok(None);
            }
        }
        Ok(Some(target))
    }

    /// Lower a concrete `call.indirect` as `call fref`, exactly as `op_call`
    /// lowers a direct call, with the closure environment prepended as argument 0
    /// for a closure body.
    ///
    /// The guard is `function value == token rid` and, for a recorded environment,
    /// `(environment != 0) == callee.closure_env`: an environment where the body
    /// takes none, or none where it needs one, is a mismatch Tier 0 faults on. A
    /// failed guard goes to a **cold** block that makes the bridged call, which
    /// then raises whatever the interpreter raises. When the function value is a
    /// constant (`ldftn`) the first compare folds away.
    ///
    /// The environment and every reference argument are in the call's stack map.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn emit_native_indirect_call(
        &mut self,
        target: FuncId,
        fn_value: Value,
        recorded_environment: Option<Value>,
        arg_values: &[Slot],
        callee: &MethodBody<'_>,
        return_kind: Option<JitKind>,
        rid: u32,
        stack: &mut Vec<Slot>,
    ) -> Result<(), String> {
        let rid_c = self.builder.ins().iconst(types::I64, i64::from(rid));
        let mut guard = self.builder.ins().icmp(IntCC::Equal, fn_value, rid_c);
        if let Some(environment) = recorded_environment {
            let zero = self.builder.ins().iconst(types::I64, 0);
            let cc = if callee.closure_env { IntCC::NotEqual } else { IntCC::Equal };
            let environment_ok = self.builder.ins().icmp(cc, environment, zero);
            guard = self.builder.ins().band(guard, environment_ok);
        }
        let hot = self.builder.create_block();
        let cold = self.builder.create_block();
        let join = self.builder.create_block();
        self.builder.set_cold_block(cold);
        match return_kind {
            None => {}
            Some(JitKind::Other) => {
                self.builder.append_block_param(join, types::I64);
                self.builder.append_block_param(join, types::I64);
            }
            Some(kind) => {
                self.builder.append_block_param(join, clif_ty(kind));
            }
        }
        self.builder.ins().brif(guard, hot, &[], cold, &[]);

        self.builder.switch_to_block(hot);
        self.builder.seal_block(hot);
        let mut call_args = Vec::new();
        if callee.closure_env {
            let environment = recorded_environment.ok_or("closure environment")?;
            self.builder.declare_value_needs_stack_map(environment);
            call_args.push(environment);
        }
        for &slot in arg_values {
            if matches!(slot.1, JitKind::Object | JitKind::String | JitKind::Array) {
                self.builder.declare_value_needs_stack_map(slot.0);
            }
            if slot.1 == JitKind::Other {
                let any = self.any_of(slot)?;
                let payload = self.join_payload(any);
                call_args.push(any.tag);
                call_args.push(payload);
            } else {
                call_args.push(slot.0);
            }
        }
        let fref = self.func_ref(target);
        let inst = self.builder.ins().call(fref, &call_args);
        let hot_results: Vec<BlockArg> = self
            .builder
            .inst_results(inst)
            .iter()
            .map(|&value| BlockArg::from(value))
            .collect();
        self.builder.ins().jump(join, &hot_results);

        self.builder.switch_to_block(cold);
        self.builder.seal_block(cold);
        let environment = match recorded_environment {
            Some(environment) => environment,
            None => self.builder.ins().iconst(types::I64, 0),
        };
        let cold_results =
            self.emit_bridged_indirect_words(fn_value, environment, arg_values, return_kind, rid)?;
        let cold_results: Vec<BlockArg> = cold_results.into_iter().map(BlockArg::from).collect();
        self.builder.ins().jump(join, &cold_results);

        self.builder.switch_to_block(join);
        self.builder.seal_block(join);
        let results = self.builder.block_params(join).to_vec();
        match return_kind {
            None => {
                // The IL follows a void call with a `Pop`; leave it something to pop.
                let placeholder = self.builder.ins().iconst(types::I32, 0);
                stack.push((placeholder, JitKind::Bool));
            }
            Some(JitKind::Other) => {
                let any = self.any_from_words(results[0], results[1]);
                self.push_any(stack, any);
            }
            Some(kind) => {
                let value = results[0];
                if matches!(kind, JitKind::Object | JitKind::String | JitKind::Array) {
                    self.builder.declare_value_needs_stack_map(value);
                }
                stack.push((value, kind));
            }
        }
        Ok(())
    }
}

/// Whether the callee's shape can be called with only the explicit arguments
/// (plus its environment): no hidden receiver, no rest packing, and no
/// generator or async start. Shared by the translator and by `Jit::callees`, so
/// the call-graph edge exists exactly when the lowering can use it.
pub(crate) fn native_indirect_callee_ok(zm: &ZmModule, rid: u32, callee: &MethodBody<'_>) -> bool {
    let facts = zm.method_facts(rid).unwrap_or_default();
    if facts.declares_this || facts.closure_rest {
        return false;
    }
    let Ok(code) = decode_all(callee.code) else {
        return false;
    };
    !code.iter().any(|instr| {
        matches!(instr.opcode, Opcode::AsyncStart | Opcode::AsyncGenStart | Opcode::Yield)
    })
}

/// Kill switch for the native `call.indirect`: `ZUN_JIT_NO_NATIVE_INDIRECT` set to
/// any value puts every concrete indirect call back on the interpreter bridge.
/// Read once per process, so an A/B run inside one binary is two runs of the same
/// build with and without the variable.
pub(crate) fn native_indirect_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("ZUN_JIT_NO_NATIVE_INDIRECT").is_none())
}
