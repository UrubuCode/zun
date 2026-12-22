//! Typed ZIL → Cranelift IR translation for one method body.
//!
//! Each evaluation-stack value carries its [`JitKind`], so the translator emits
//! the right machine type and picks signed vs unsigned instructions. Integers
//! use their exact Cranelift integer type (I8..I64), floats F32/F64, booleans
//! I32. Control flow is rebuilt into a CFG (leaders at branch targets and after
//! branches/ret); the front-end leaves the stack empty at block boundaries, so
//! blocks need no stack parameters and locals become typed Variables.

mod any;
mod arith;
mod arrays;
mod builtin_bridge;
mod builtins;
pub(crate) mod builtins_table;
mod calls;
mod closures;
mod deopt;
mod dynamic;
mod exceptions;
mod host_helper;
mod layout;
mod native_indirect;
mod objects;
mod strings;

use std::collections::{BTreeMap, BTreeSet, HashMap};

use cranelift_codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift_codegen::entity::EntityRef;
use cranelift_codegen::ir::{
    types, AbiParam, AtomicRmwOp, Block, BlockArg, Function, Inst, InstBuilder, MemFlags, Signature,
    StackSlotData, StackSlotKind, Type, Value,
};
use cranelift_codegen::Context;
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Variable};
use cranelift_module::Linkage;
use cranelift_module::{DataId, FuncId, Module as ClifModule};
use zun_il::{decode_all, JitKind, NumKind, Opcode, Operand};
use zun_module::{read_body, MethodBody, Module as ZmModule};
use zun_types::TypeSystem;
use any::{AnyConst, ImportKey};
pub(crate) use layout::lineage;
pub(crate) use native_indirect::{native_indirect_callee_ok, native_indirect_enabled};
use objects::{
    field_token_rid, require_reference_agreement, require_reference_receiver, NullDeref,
};

/// The Cranelift type for a JIT value kind.
pub fn clif_ty(kind: JitKind) -> Type {
    match kind {
        JitKind::Bool => types::I32,
        JitKind::Object | JitKind::Array | JitKind::String => types::I64,
        // A transient function value carries its method rid (no-closure case).
        JitKind::Function => types::I64,
        JitKind::Other => types::I64, // never used; eligibility excludes it
        JitKind::Num(n) => match n {
            NumKind::I8 | NumKind::U8 => types::I8,
            NumKind::I16 | NumKind::U16 => types::I16,
            NumKind::I32 | NumKind::U32 => types::I32,
            NumKind::I64 | NumKind::U64 => types::I64,
            NumKind::F32 => types::F32,
            NumKind::F64 => types::F64,
        },
    }
}

pub(crate) fn is_signed(kind: JitKind) -> bool {
    match kind {
        JitKind::Num(n) => n.int_parts().map(|(_, s)| s).unwrap_or(false),
        JitKind::Bool
        | JitKind::Object
        | JitKind::Array
        | JitKind::String
        | JitKind::Function
        | JitKind::Other => false,
    }
}

pub(crate) fn is_float(kind: JitKind) -> bool {
    matches!(
        kind,
        JitKind::Num(NumKind::F32) | JitKind::Num(NumKind::F64)
    )
}

/// Translate `body` into `ctx.func`. `zm` provides callee frames (arity and
/// return kind); `func_ids` maps method RIDs to declared Cranelift functions.
///
/// With `osr_entry_pc = Some(pc)` (module-JIT epic slice 3) this builds an OSR
/// entry variant: the caller-set signature carries EVERY local (not just the
/// params), and control enters at the loop-header block starting at byte offset
/// `pc` instead of block 0. The header must have an empty operand stack. The
/// rest of the body then runs normally to its own `ret`s. `None` is the
/// ordinary method translation.
///
/// With `osr_region_end = Some(end)` as well (milestone B, "return-to-interpreter
/// exit") only the loop region `[pc, end)` is lowered. The caller-set signature
/// is `(every local..., out_locals: *mut u64) -> u64`; the region must have
/// exactly one exit target, which becomes an exit block that stores every local
/// into `out_locals` (packed like `call_osr_packed`) and returns that target's
/// IL byte offset as the resume PC.
///
/// The deoptimisation sites emitted into a loop region (see `deopt.rs`) are
/// returned, sorted by resume pc; every other translation returns none.
#[allow(clippy::too_many_arguments)] // mirrors the codegen translation live state
pub fn translate_body(
    module: &mut dyn ClifModule,
    zm: &ZmModule,
    ctx: &mut Context,
    fb_ctx: &mut FunctionBuilderContext,
    func_ids: &HashMap<u32, FuncId>,
    types: &TypeSystem,
    virtual_table_ptrs: *const u64,
    literal_ptrs: *const u64,
    literal_data_ids: *const u32,
    body: &MethodBody<'_>,
    bridge_enabled: bool,
    pending_slot_addr: u64,
    statics_cell_addr: u64,
    osr_entry_pc: Option<usize>,
    osr_region_end: Option<usize>,
    method_rid: u32,
) -> Result<Vec<crate::OsrDeoptSite>, String> {
    let instrs = decode_all(body.code).map_err(|e| e.to_string())?;

    let mut offset_of_index = Vec::with_capacity(instrs.len());
    let mut index_of_offset = BTreeMap::new();
    {
        let mut off = 0usize;
        for (i, instr) in instrs.iter().enumerate() {
            index_of_offset.insert(off, i);
            offset_of_index.push(off);
            off += instr.encoded_len();
        }
        index_of_offset.insert(off, instrs.len());
    }

    // Milestone B: validate the loop region and find its single exit.
    let region = match (osr_entry_pc, osr_region_end) {
        (Some(start), Some(end)) => Some(osr_region_info(
            body,
            &instrs,
            &offset_of_index,
            &index_of_offset,
            start,
            end,
        )?),
        (None, Some(_)) => return Err("an OSR region needs an entry pc".into()),
        _ => None,
    };
    let mut leaders = find_leaders(&instrs, &offset_of_index, &index_of_offset)?;
    // Each catch handler's entry is a branch target (the `throw` jumps to it), so
    // it must be a block leader even though no textual branch points at it.
    for handler in &body.handlers {
        let &idx = index_of_offset
            .get(&(handler.handler_start as usize))
            .ok_or("handler start not on an instruction boundary")?;
        leaders.insert(idx);
    }

    let mut builder = FunctionBuilder::new(&mut ctx.func, fb_ctx);
    let mut blocks: BTreeMap<usize, Block> = BTreeMap::new();
    for &leader in &leaders {
        if let Some(r) = &region {
            // Region mode lowers only the loop's own blocks.
            if leader < r.start_idx || leader >= r.end_idx {
                continue;
            }
        }
        blocks.insert(leader, builder.create_block());
    }
    // One OSR-exit block per exit target, each standing in for the (never
    // lowered) block at that target.
    let osr_exit_blocks: Vec<(Block, i64)> = region
        .as_ref()
        .map(|r| {
            r.exits
                .iter()
                .map(|&(idx, pc)| {
                    let block = builder.create_block();
                    blocks.insert(idx, block);
                    (block, pc as i64)
                })
                .collect()
        })
        .unwrap_or_default();
    // The prologue gets its own entry block: a method whose first instruction is a
    // loop header makes `blocks[&0]` a branch target, and Cranelift forbids
    // jumping to the entry block.
    let first = if region.is_some() {
        None
    } else {
        Some(blocks[&0])
    };
    // OSR entry: resolve the patchpoint's block (it must be a block leader).
    let osr_block = match osr_entry_pc {
        None => None,
        Some(pc) => {
            let &idx = index_of_offset
                .get(&pc)
                .ok_or("OSR patchpoint is not on an instruction boundary")?;
            Some(
                *blocks
                    .get(&idx)
                    .ok_or("OSR patchpoint is not a block leader")?,
            )
        }
    };
    let entry = builder.create_block();
    builder.append_block_params_for_function_params(entry);

    // Local kinds (params first); declare a typed Variable per local.
    let local_kinds: Vec<JitKind> = body
        .local_kinds
        .iter()
        .map(|&b| JitKind::from_byte(b))
        .collect();
    // An `any` local is three variables: the tag in `vars`, then `bits` and `obj`
    // in `any_vars` (`obj` is the only one a collection must see).
    let mut vars = Vec::with_capacity(local_kinds.len());
    let mut any_vars: Vec<Option<(Variable, Variable)>> = Vec::with_capacity(local_kinds.len());
    let mut fn_env_vars: Vec<Option<Variable>> = Vec::with_capacity(local_kinds.len());
    for &k in &local_kinds {
        let var = builder.declare_var(clif_ty(k));
        if matches!(k, JitKind::Object | JitKind::Array) {
            builder.declare_var_needs_stack_map(var);
        }
        vars.push(var);
        // A `Function` local gets a second variable for its closure environment:
        // a managed reference, so the collector must see it (`Translator::fn_envs`
        // explains why the environment rides beside the one-word rid).
        if k == JitKind::Function {
            let env = builder.declare_var(types::I64);
            builder.declare_var_needs_stack_map(env);
            fn_env_vars.push(Some(env));
        } else {
            fn_env_vars.push(None);
        }
        if k == JitKind::Other {
            let bits = builder.declare_var(types::I64);
            let obj = builder.declare_var(types::I64);
            builder.declare_var_needs_stack_map(obj);
            any_vars.push(Some((bits, obj)));
        } else {
            any_vars.push(None);
        }
    }

    builder.switch_to_block(entry);
    let entry_params: Vec<Value> = builder.block_params(entry).to_vec();
    let mut param_value = 0usize;
    // An OSR entry receives every local as a parameter; a normal entry only the
    // method params (the remaining locals are zero-initialized below).
    let entry_locals = if osr_block.is_some() {
        local_kinds.len()
    } else {
        body.param_count as usize
    };
    for (i, &kind) in local_kinds.iter().take(entry_locals).enumerate() {
        if kind == JitKind::Other {
            // An `any` parameter arrives as two words (tag, payload) and is split
            // into the triple at once; nothing about it lives in a stack slot.
            let (bits_var, obj_var) = any_vars[i].expect("an any local has its variables");
            let tag = entry_params[param_value];
            let payload = entry_params[param_value + 1];
            let (bits, obj) = any::split_payload_in(&mut builder, tag, payload);
            builder.declare_value_needs_stack_map(obj);
            builder.def_var(vars[i], tag);
            builder.def_var(bits_var, bits);
            builder.def_var(obj_var, obj);
            param_value += 2;
        } else {
            let p = entry_params[param_value];
            builder.def_var(vars[i], p);
            if matches!(kind, JitKind::Object | JitKind::Array) {
                builder.declare_value_needs_stack_map(p);
            }
            if let Some(env) = fn_env_vars[i] {
                // A function value crosses a call boundary as one word, so an
                // incoming `Function` parameter has no environment. Eligibility
                // refuses a function-typed parameter outright.
                //
                // For an OSR entry, which receives *every* local as a parameter,
                // this comment used to name `op_make_closure`'s refusal as the
                // protection. **That was wrong**: `op_make_closure` fires only
                // for a `mkclosure` inside the region, and the shape real code
                // has creates the closure before the loop and calls it inside,
                // which would re-enter here with a closure local and a constant
                // 0 environment -- the closure's captures read off nothing, with
                // the right rid, so neither Tier 0's nor the bridge's
                // rid-equality assertion sees it. The protection is
                // `eligible::osr_closure_environment_rejection`, which refuses a
                // loop region in any method that makes a closure. A two-word OSR
                // entry encoding for a `Function` local is the general fix and
                // would let this `def_var` take a real environment.
                let zero = builder.ins().iconst(types::I64, 0);
                builder.def_var(env, zero);
            }
            param_value += 1;
        }
    }
    // Zero-initialize non-parameter locals to a typed zero (an `any` to
    // `undefined`, what Tier 0 starts every local at).
    for i in entry_locals..local_kinds.len() {
        if let Some((bits_var, obj_var)) = any_vars[i] {
            let tag = builder
                .ins()
                .iconst(types::I64, zun_core::AnyTag::Void as i64);
            let zero = builder.ins().iconst(types::I64, 0);
            builder.def_var(vars[i], tag);
            builder.def_var(bits_var, zero);
            builder.def_var(obj_var, zero);
            continue;
        }
        let z = typed_zero(&mut builder, local_kinds[i]);
        builder.def_var(vars[i], z);
        if let Some(env) = fn_env_vars[i] {
            let zero = builder.ins().iconst(types::I64, 0);
            builder.def_var(env, zero);
        }
    }
    // Built whenever this is a region translation, even with no exit target at
    // all: `osr_exit.is_some()` is the region-mode flag everywhere else.
    let osr_exit = match &region {
        Some(_) => {
            let out_ptr = *entry_params
                .get(param_value)
                .ok_or("OSR loop entry is missing its out_locals parameter")?;
            Some(OsrExit {
                blocks: osr_exit_blocks,
                out_ptr,
            })
        }
        None => None,
    };
    // OSR: jump straight to the patchpoint block; IL block 0 is left
    // unreachable but is still lowered so every block ends up filled.
    let entry_target = osr_block.or(first).expect("entry target");
    // The checks of the parameters' classes go between the two once the body is
    // translated and has said which ones it relies on (see `layout.rs`).
    let entry_checks = builder.create_block();
    builder.ins().jump(entry_checks, &[]);
    builder.switch_to_block(if region.is_some() {
        osr_block.expect("OSR region has a patchpoint block")
    } else {
        first.expect("block 0")
    });
    let known_classes = layout::KnownClasses::new(&instrs, body, &local_kinds, osr_block.is_some());

    let mut t = Translator {
        builder,
        vars,
        any_vars,
        fn_env_vars,
        fn_envs: HashMap::new(),
        // Whether this body can put a non-zero environment into a `Function`
        // slot at all. In a body with no `mkclosure` every environment is the
        // constant 0, so nothing is recorded and nothing is refused: the
        // no-closure `ldftn`/`call.indirect` shape keeps the eligibility it had,
        // including across a block edge, which `thread_edge` would otherwise
        // refuse for every `Function` local.
        body_has_closure: instrs.iter().any(|i| i.opcode == Opcode::MakeClosure),
        imports: HashMap::new(),
        func_refs: HashMap::new(),
        vtable_sigs: HashMap::new(),
        any_parts: HashMap::new(),
        any_consts: HashMap::new(),
        any_boxed: HashMap::new(),
        method_rid,
        body_returns_any: body.returns_value && JitKind::from_byte(body.return_kind) == JitKind::Other,
        local_kinds,
        blocks,
        func_ids,
        types,
        virtual_table_ptrs,
        literal_ptrs,
        literal_data_ids,
        module,
        zm,
        poll_flag: None,
        poll_hits: None,
        // Region mode returns the resume PC (u64).
        method_return_kind: if region.is_some() {
            JitKind::Num(NumKind::U64)
        } else {
            JitKind::from_byte(body.return_kind)
        },
        method_returns_value: body.returns_value || region.is_some(),
        // A region lowers none of this frame's handlers: each is disjoint from
        // it or encloses all of it (the check in `osr_region_info`), so every
        // throw takes the `OSR_THROW` exit and Tier 0 routes it with its own
        // handler search. Leaving them here made `route_pending_check` look up
        // a handler block that region mode never created -- blocks exist only
        // for in-region leaders -- and fail with "handler block missing".
        handlers: if region.is_some() {
            Vec::new()
        } else {
            body.handlers.clone()
        },
        bridge_enabled,
        pending_slot_addr,
        statics_cell_addr,
        exc_exit: None,
        osr_pinned: osr_block,
        osr_error: None,
        run_range: region
            .as_ref()
            .map_or((0, instrs.len()), |r| (r.start_idx, r.end_idx)),
        osr_exit,
        known_classes,
        deopt_sites: Vec::new(),
        deopt_stress: if region.is_some() { deopt::DeoptStress::from_env() } else { None },
    };
    t.run(&instrs, &offset_of_index, &index_of_offset)?;
    // A function that calls others may be one link of an endless recursion.
    let calls = region.is_none()
        && instrs.iter().any(|instr| {
            matches!(
                instr.opcode,
                Opcode::Call | Opcode::CallVirt | Opcode::CallIndirect | Opcode::CallIndirectN
            )
        });
    t.finish_entry_checks(entry_checks, entry_target, &entry_params, body, calls)?;
    t.builder.seal_all_blocks();
    if let Some(error) = t.osr_error.take() {
        return Err(error);
    }
    // `finalize` spills and reloads the stack-map values live across a safepoint,
    // but it rewrites only operands that name the value itself. A use that went
    // through an SSA alias (a variable read in a later block, whose redundant block
    // parameter the builder replaced by the dominating value) was left reading the
    // stale register, so a moving collection at an allocation left it pointing at
    // the old copy. Resolving aliases first makes every use name its value.
    //
    // `DataFlowGraph::resolve_all_aliases` cannot do it: it leaves `types::INVALID`
    // in each alias slot (documented there as a type nobody reads afterwards), and
    // `finalize` does read it -- it propagates the needs-stack-map bit from every
    // variable to that variable's values and asserts each value's type matches the
    // variable's, which a blanked alias fails. That propagation is the only thing
    // that roots the block parameters the SSA builder threads through predecessors
    // for a reference local, so it must keep working. Rewrite the uses by hand
    // instead, leaving the alias slots intact.
    resolve_uses_through_aliases(t.builder.func);
    t.builder.finalize();
    let mut sites = std::mem::take(&mut t.deopt_sites);
    sites.sort_by_key(|site| site.resume_pc);
    Ok(sites)
}

/// Point every instruction operand (jump arguments included) at the value its SSA
/// alias chain ends in, leaving the alias values themselves untouched.
fn resolve_uses_through_aliases(func: &mut Function) {
    // Indexed by value index, so an operand maps in one lookup. A value the iterator
    // does not reach keeps naming itself.
    let mut resolved: Vec<Value> = (0..func.dfg.num_values()).map(Value::new).collect();
    for value in func.dfg.values() {
        resolved[value.index()] = func.dfg.resolve_aliases(value);
    }
    let instructions: Vec<Inst> = func
        .layout
        .blocks()
        .flat_map(|block| func.layout.block_insts(block))
        .collect();
    for inst in instructions {
        func.dfg
            .map_inst_values(inst, |value| resolved[value.index()]);
    }
}

pub(crate) fn typed_zero(builder: &mut FunctionBuilder, kind: JitKind) -> Value {
    match clif_ty(kind) {
        types::F32 => builder.ins().f32const(0.0),
        types::F64 => builder.ins().f64const(0.0),
        ty => builder.ins().iconst(ty, 0),
    }
}

/// A validated OSR loop region (milestone B).
struct RegionInfo {
    start_idx: usize,
    end_idx: usize,
    /// Instruction index and IL byte offset of each exit target. A region may
    /// have several (a `break` to an outer loop leaves at a different pc from
    /// the fall-through) and, when every way out is a `ret`, none.
    exits: Vec<(usize, usize)>,
}

/// The OSR-exit block (milestone B): stores every local to `out_ptr` and returns
/// `resume_pc`.
pub(crate) struct OsrExit {
    /// One block per exit target, each storing the locals and returning **its
    /// own** resume pc. The host already accepts whatever pc comes back
    /// (`try_loop_osr` treats a pc with no deopt site as an ordinary exit), so
    /// a region with two exits — `break outer` from a nested loop, say — needs
    /// nothing downstream. Measured on a 3,000,000-iteration inner loop:
    /// 1,964 ms refused against 83 ms for the same loop with one exit.
    pub(crate) blocks: Vec<(Block, i64)>,
    pub(crate) out_ptr: Value,
}

/// Validate the loop region `[start, end)` for a return-to-interpreter OSR entry:
/// no `ret`/`throw`, no exception handler touching it, and exactly one distinct
/// exit target (a branch target outside the region, or the fall-through past its
/// last instruction).
fn osr_region_info(
    body: &MethodBody<'_>,
    instrs: &[zun_il::Instruction],
    offset_of_index: &[usize],
    index_of_offset: &BTreeMap<usize, usize>,
    start: usize,
    end: usize,
) -> Result<RegionInfo, String> {
    let &start_idx = index_of_offset
        .get(&start)
        .ok_or("OSR patchpoint is not on an instruction boundary")?;
    let &end_idx = index_of_offset
        .get(&end)
        .ok_or("OSR region end is not on an instruction boundary")?;
    if start_idx >= end_idx {
        return Err("empty OSR region".into());
    }
    // The same predicate the eligibility gate in `zun_vm::jit_hook` applies, so
    // the two cannot drift; see `osr_region_handlers_ok` for why each of its
    // three conditions is needed.
    if !crate::osr_region_handlers_ok(&body.handlers, start, end) {
        return Err("OSR loop exit does not support exception handlers in the loop".into());
    }
    let mut exits: BTreeSet<usize> = BTreeSet::new();
    for i in start_idx..end_idx {
        let instr = &instrs[i];
        let next = offset_of_index[i] + instr.encoded_len();
        match instr.opcode {
            // A `ret` leaves the region through its deopt exit (see the `Ret`
            // arm in `build`), so it contributes no fall-through exit target
            // and no longer refuses the region. A `throw` still does: it has no
            // deopt form here, and routing it would have to agree with the
            // handler search Tier 0 performs.
            Opcode::Ret => {}
            Opcode::Throw => {
                return Err("OSR loop exit does not support throw in the loop".into());
            }
            Opcode::Branch | Opcode::BranchTrue | Opcode::BranchFalse => {
                if let Operand::Branch(disp) = instr.operand {
                    let target = (next as i64 + disp as i64) as usize;
                    if target < start || target >= end {
                        exits.insert(target);
                    }
                }
                if instr.opcode != Opcode::Branch && next >= end {
                    exits.insert(next);
                }
            }
            _ => {
                if next >= end {
                    exits.insert(next);
                }
            }
        }
    }
    // Any number of exit targets is admissible: each gets its own block, which
    // stores the locals and returns its own pc, and the host already takes
    // whatever pc comes back. Zero is legal too — a `while (true)` whose only
    // way out is a `ret`, which leaves through the deopt exit.
    let exits = exits
        .iter()
        .map(|&pc| {
            index_of_offset
                .get(&pc)
                .map(|&idx| (idx, pc))
                .ok_or_else(|| "OSR exit target is not on an instruction boundary".to_string())
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(RegionInfo {
        start_idx,
        end_idx,
        exits,
    })
}

fn find_leaders(
    instrs: &[zun_il::Instruction],
    offset_of_index: &[usize],
    index_of_offset: &BTreeMap<usize, usize>,
) -> Result<BTreeSet<usize>, String> {
    let mut leaders = BTreeSet::new();
    leaders.insert(0);
    for (i, instr) in instrs.iter().enumerate() {
        match instr.opcode {
            Opcode::Branch | Opcode::BranchTrue | Opcode::BranchFalse => {
                if let Operand::Branch(disp) = instr.operand {
                    let end = offset_of_index[i] + instr.encoded_len();
                    let target = (end as i64 + disp as i64) as usize;
                    let &idx = index_of_offset
                        .get(&target)
                        .ok_or("branch target not on an instruction boundary")?;
                    leaders.insert(idx);
                }
                if i + 1 < instrs.len() {
                    leaders.insert(i + 1);
                }
            }
            Opcode::Ret | Opcode::Throw | Opcode::Rethrow
                // `throw` lowers to a branch to the catch block, so it ends its
                // block like `ret`: the next instruction begins a new one.
                if i + 1 < instrs.len() => {
                    leaders.insert(i + 1);
                }
            _ => {}
        }
    }
    Ok(leaders)
}

/// A typed stack entry.
pub(crate) type Slot = (Value, JitKind);

pub(crate) struct Translator<'a> {
    pub(crate) builder: FunctionBuilder<'a>,
    pub(crate) vars: Vec<Variable>,
    /// For an `any` local, the `bits` and `obj` variables (the tag is in `vars`).
    pub(crate) any_vars: Vec<Option<(Variable, Variable)>>,
    /// Host helpers imported into the function being built, once each. Keyed by
    /// symbol **and** signature, never by symbol alone; see `Translator::import`.
    pub(crate) imports: HashMap<ImportKey, cranelift_codegen::ir::FuncRef>,
    /// One `FuncRef` per `FuncId` in the function being built; see `func_ref`.
    pub(crate) func_refs: HashMap<FuncId, cranelift_codegen::ir::FuncRef>,
    /// The `SigRef` of the indirect vtable call to each callee method rid, built
    /// once per rid in the function being built; see `vtable_sig_ref`.
    pub(crate) vtable_sigs: HashMap<u32, cranelift_codegen::ir::SigRef>,
    /// `bits` and `obj` of every `any` stack entry, keyed by its (fresh) tag value.
    pub(crate) any_parts: HashMap<Value, (Value, Value)>,
    /// For a `Function` local that may hold a closure, the variable carrying its
    /// environment address (the method rid is in `vars`). See `fn_envs`.
    pub(crate) fn_env_vars: Vec<Option<Variable>>,
    /// The closure environment of a `Function` stack entry, keyed by the entry's
    /// rid value. A function value is carried as one word — its method rid — and
    /// that cannot hold an environment, which is why `MakeClosure` pinned every
    /// method containing a closure to Tier 0. The environment rides beside the
    /// stack entry in this side table, exactly as an `any`'s `bits`/`obj` ride
    /// in `any_parts`, so no `JitKind::Function` ABI anywhere else has to widen.
    /// Absent means environment 0 (a plain top-level function).
    pub(crate) fn_envs: HashMap<Value, Value>,
    /// Whether the body contains `mkclosure`, i.e. whether a `Function` slot
    /// here can hold anything but the constant-0 environment. See the comment
    /// where it is set.
    pub(crate) body_has_closure: bool,
    /// Stack entries known to be a literal `null` / `undefined`.
    pub(crate) any_consts: HashMap<Value, AnyConst>,
    /// Stack entries that are a just-boxed number or bool, with the typed original.
    pub(crate) any_boxed: HashMap<Value, Slot>,
    /// The method being translated (named by an unbox fault so the host can rebuild Tier 0's error).
    pub(crate) method_rid: u32,
    pub(crate) known_classes: layout::KnownClasses,
    /// Whether the method body returns an `any` (an OSR region itself returns the resume pc).
    pub(crate) body_returns_any: bool,
    pub(crate) local_kinds: Vec<JitKind>,
    pub(crate) blocks: BTreeMap<usize, Block>,
    pub(crate) func_ids: &'a HashMap<u32, FuncId>,
    pub(crate) module: &'a mut dyn ClifModule,
    pub(crate) zm: &'a ZmModule,
    pub(crate) types: &'a TypeSystem,
    pub(crate) virtual_table_ptrs: *const u64,
    pub(crate) literal_ptrs: *const u64,
    pub(crate) literal_data_ids: *const u32,
    /// The `zun_jit_poll_flag` data import of the function being built.
    pub(crate) poll_flag: Option<cranelift_codegen::ir::GlobalValue>,
    /// Address of the poll-hit counter, which the inline slow path bumps.
    pub(crate) poll_hits: Option<cranelift_codegen::ir::GlobalValue>,
    pub(crate) method_return_kind: JitKind,
    /// Exception regions of the method body (same-frame catch-all slice only).
    pub(crate) handlers: Vec<zun_module::ExceptionHandler>,
    /// Whether a call to an ineligible (non-`func_ids`) method is lowered to a
    /// bridged call to the interpreter instead of an error.
    pub(crate) bridge_enabled: bool,
    /// Whether the method returns a value (for the exceptional-exit block's ABI).
    pub(crate) method_returns_value: bool,
    /// Address of the pending-exception slot loaded after each call when the
    /// bridge is enabled (0 otherwise).
    pub(crate) pending_slot_addr: u64,
    /// Address of the current-statics cell (0 = no inline static access).
    pub(crate) statics_cell_addr: u64,
    /// The method's single exceptional-exit block (returns an ABI-shaped dummy,
    /// leaving the pending slot set), created lazily on the first post-call check.
    pub(crate) exc_exit: Option<Block>,
    /// OSR entry (module-JIT slice 3): the patchpoint block, whose operand-stack
    /// signature is pinned empty because the entry jumps to it with no args.
    pub(crate) osr_pinned: Option<Block>,
    /// Set when an edge into the pinned patchpoint block carries a non-empty
    /// stack; the translation is then rejected rather than miscompiled.
    pub(crate) osr_error: Option<String>,
    /// Half-open instruction-index range `run` lowers (the whole body, or the
    /// OSR loop region).
    pub(crate) run_range: (usize, usize),
    /// Milestone B: the return-to-interpreter exit, when lowering a loop region.
    pub(crate) osr_exit: Option<OsrExit>,
    /// Deoptimisation sites emitted so far, one descriptor per resume pc.
    pub(crate) deopt_sites: Vec<crate::OsrDeoptSite>,
    /// Test-only: force a deopt exit at one instruction boundary of the region.
    pub(crate) deopt_stress: Option<deopt::DeoptStress>,
}

impl Translator<'_> {
    /// Thread the operand stack across a block edge. The front end may leave a
    /// value on the stack at a block boundary (a `&&`/`||`/ternary result, or a
    /// value live across a branch), which Cranelift models as a block parameter.
    /// This ensures `target` has one parameter per stack slot — created once, on
    /// the first edge into it — and returns the stack values as the jump
    /// arguments so the value survives into the successor block. GC references
    /// get a stack map on the parameter.
    pub(crate) fn thread_edge(
        &mut self,
        block_sigs: &mut HashMap<Block, Vec<JitKind>>,
        target: Block,
        stack: &[Slot],
    ) -> Vec<BlockArg> {
        if self.osr_pinned == Some(target)
            || self
                .osr_exit
                .as_ref()
                .is_some_and(|x| x.blocks.iter().any(|&(block, _)| block == target))
        {
            // The OSR entry jumps here with no arguments, so the signature is
            // fixed empty; a non-empty edge cannot be threaded.
            block_sigs.entry(target).or_default();
            if !stack.is_empty() {
                self.osr_error = Some("OSR patchpoint block has a non-empty stack".into());
                return Vec::new();
            }
        }
        if let std::collections::hash_map::Entry::Vacant(e) = block_sigs.entry(target) {
            for &(_, kind) in stack {
                if kind == JitKind::Other {
                    // An `any` crosses an edge as its three values; only `obj`
                    // is a reference.
                    self.builder.append_block_param(target, types::I64);
                    self.builder.append_block_param(target, types::I64);
                    let obj = self.builder.append_block_param(target, types::I64);
                    self.builder.declare_value_needs_stack_map(obj);
                    continue;
                }
                let param = self.builder.append_block_param(target, clif_ty(kind));
                if matches!(kind, JitKind::Object | JitKind::Array | JitKind::String) {
                    self.builder.declare_value_needs_stack_map(param);
                }
            }
            e.insert(stack.iter().map(|&(_, k)| k).collect());
        }
        let signature = block_sigs[&target].clone();
        if signature.len() != stack.len() {
            self.osr_error = Some("operand stack depth differs between edges into a block".into());
            return Vec::new();
        }
        let mut args = Vec::new();
        for (&slot, &wanted) in stack.iter().zip(&signature) {
            let (value, kind) = slot;
            if kind == wanted && kind != JitKind::Other {
                // A block parameter is one word, which a closure's environment
                // does not fit beside its rid (see `Translator::fn_envs`). A
                // plain function value (no recorded environment) crosses as it
                // always has.
                if kind == JitKind::Function && self.fn_envs.contains_key(&value) {
                    self.osr_error =
                        Some("a closure value cannot cross a block edge in one word".into());
                    return Vec::new();
                }
                args.push(BlockArg::from(value));
                continue;
            }
            // An `any` slot, or a value an `any` block parameter must receive:
            // a typed reference or scalar meeting an `any` is boxed on the edge.
            let any = if kind == JitKind::Other && wanted == JitKind::Other {
                self.any_of(slot)
            } else if wanted == JitKind::Other {
                self.box_to_any(value, kind)
            } else {
                Err(format!(
                    "a {kind:?} value meets a {wanted:?} block parameter"
                ))
            };
            match any {
                Ok(any) => {
                    args.push(BlockArg::from(any.tag));
                    args.push(BlockArg::from(any.bits));
                    args.push(BlockArg::from(any.obj));
                }
                Err(error) => {
                    self.osr_error = Some(error);
                    return Vec::new();
                }
            }
        }
        args
    }

    /// Rebuild the operand stack from a block's parameters, given the kinds in
    /// its signature (an `any` is three consecutive parameters).
    pub(crate) fn stack_from_params(&mut self, block: Block, kinds: &[JitKind]) -> Vec<Slot> {
        let params = self.builder.block_params(block).to_vec();
        let mut stack = Vec::with_capacity(kinds.len());
        let mut cursor = 0usize;
        for &kind in kinds {
            if kind == JitKind::Other {
                let (tag, bits, obj) = (params[cursor], params[cursor + 1], params[cursor + 2]);
                self.any_parts.insert(tag, (bits, obj));
                stack.push((tag, kind));
                cursor += 3;
            } else {
                stack.push((params[cursor], kind));
                cursor += 1;
            }
        }
        stack
    }

    fn run(
        &mut self,
        instrs: &[zun_il::Instruction],
        offset_of_index: &[usize],
        index_of_offset: &BTreeMap<usize, usize>,
    ) -> Result<(), String> {
        let mut stack: Vec<Slot> = Vec::new();
        // Per-block operand-stack signature (the kinds of its entry parameters),
        // filled lazily by `thread_edge` on the first edge into a block.
        let mut block_sigs: HashMap<Block, Vec<JitKind>> = HashMap::new();
        let mut builtin_ids: HashMap<&'static str, FuncId> = HashMap::new();
        self.declare_handler_blocks(&mut block_sigs, index_of_offset)?;

        let (lo, hi) = self.run_range;
        for (i, instr) in instrs.iter().enumerate().take(hi).skip(lo) {
            if i != lo {
                if let Some(&block) = self.blocks.get(&i) {
                    if !terminated(instrs, i) {
                        let args = self.thread_edge(&mut block_sigs, block, &stack);
                        self.builder.ins().jump(block, &args);
                    }
                    self.builder.switch_to_block(block);
                    // Rebuild the operand stack from the block's parameters (the
                    // threaded edge values) rather than discarding it.
                    stack = match block_sigs.get(&block).cloned() {
                        Some(kinds) => self.stack_from_params(block, &kinds),
                        None => Vec::new(),
                    };
                }
            }

            // An `any` reaches an operator only through the forms lowered for it. Any
            // other consumer would read its tag as a number or a reference, so refuse
            // it here rather than miscompile (the method stays on Tier 0).
            self.refuse_any_operands(instr, &stack)?;

            // Test-only: the stress mode forces a deopt exit before this instruction.
            self.maybe_stress_deopt(instrs, i, offset_of_index[i], &stack);

            match instr.opcode {
                Opcode::Nop => {}
                Opcode::ConstI32 => {
                    let v = imm32(&instr.operand);
                    let c = self.builder.ins().iconst(types::I32, v as i64);
                    stack.push((c, JitKind::Num(NumKind::I32)));
                }
                Opcode::ConstI64 => {
                    let v = imm64(&instr.operand);
                    let c = self.builder.ins().iconst(types::I64, v);
                    stack.push((c, JitKind::Num(NumKind::I64)));
                }
                Opcode::ConstF64 => {
                    let v = f64v(&instr.operand);
                    let c = self.builder.ins().f64const(v);
                    stack.push((c, JitKind::Num(NumKind::F64)));
                }
                Opcode::ConstTrue => {
                    let c = self.builder.ins().iconst(types::I32, 1);
                    stack.push((c, JitKind::Bool));
                }
                Opcode::ConstFalse => {
                    let c = self.builder.ins().iconst(types::I32, 0);
                    stack.push((c, JitKind::Bool));
                }
                // Which `null` this is comes from the instruction's own kind
                // operand, written by the front end: the zero handle of a
                // nullable class reference, or the `null` of an `any`.
                Opcode::ConstNull => {
                    match zun_il::NullKind::from_imm(imm32(&instr.operand))
                        .ok_or("bad const.null kind")?
                    {
                        zun_il::NullKind::Any => self.push_any_const(&mut stack, AnyConst::Null),
                        zun_il::NullKind::Reference => {
                            let zero = self.builder.ins().iconst(types::I64, 0);
                            stack.push((zero, JitKind::Object));
                        }
                    }
                }
                // `undefined` is only ever an `any` (the `Void` tag).
                Opcode::ConstUndef => self.push_any_const(&mut stack, AnyConst::Undef),
                Opcode::ConstStr => self.op_const_str(instr, &mut stack)?,
                Opcode::Conv => {
                    let target = NumKind::from_imm(imm32(&instr.operand)).ok_or("bad conv kind")?;
                    let (v, from) = stack.pop().ok_or("stack underflow")?;
                    if from == JitKind::Other {
                        // An `any` has no machine value to convert: `unbox.any` carries the
                        // kind that makes it one.
                        return Err("conv of an any value".into());
                    }
                    let out = self.convert(v, from, JitKind::Num(target));
                    stack.push((out, JitKind::Num(target)));
                }
                Opcode::LoadLocal => {
                    let slot = local_index(&instr.operand)?;
                    if self.local_kinds[slot] == JitKind::Other {
                        let any = self.load_any_local(slot)?;
                        self.push_any(&mut stack, any);
                    } else {
                        let v = self.builder.use_var(self.vars[slot]);
                        self.known_classes.loaded(slot, v);
                        // A `Function` local's closure environment comes back
                        // with it (see `Translator::fn_envs`).
                        if self.body_has_closure {
                            if let Some(env) = self.fn_env_vars[slot] {
                                let env = self.builder.use_var(env);
                                self.fn_envs.insert(v, env);
                            }
                        }
                        stack.push((v, self.local_kinds[slot]));
                    }
                }
                Opcode::StoreLocal => {
                    let slot = local_index(&instr.operand)?;
                    let (v, kind) = stack.pop().ok_or("stack underflow")?;
                    if self.local_kinds[slot] == JitKind::Other {
                        // A typed value stored into an `any` local is boxed, as
                        // `Value::box_any` would (a typed null becomes `null`).
                        let any = if kind == JitKind::Other {
                            self.any_of((v, kind))?
                        } else {
                            self.box_to_any(v, kind)?
                        };
                        self.store_any_local(slot, any)?;
                    } else {
                        require_reference_agreement(kind, self.local_kinds[slot], "stloc")?;
                        if kind == JitKind::Other {
                            return Err("stloc: an any value meets a typed local".into());
                        }
                        self.known_classes.stored(slot, v);
                        self.builder.def_var(self.vars[slot], v);
                        // Store the closure environment with the rid, so a later
                        // `LoadLocal` of this slot can call the closure rather
                        // than the bare method (see `Translator::fn_envs`).
                        if let Some(env_var) = self.fn_env_vars[slot] {
                            let env = self.fn_env_of(v);
                            self.builder.def_var(env_var, env);
                        }
                    }
                }
                Opcode::Pop => {
                    stack.pop().ok_or("stack underflow")?;
                }
                Opcode::Dup => {
                    let top = *stack.last().ok_or("stack underflow")?;
                    stack.push(top);
                }
                Opcode::AddI32 => self.int_bin(&mut stack, IntOp::Add)?,
                Opcode::SubI32 => self.int_bin(&mut stack, IntOp::Sub)?,
                Opcode::MulI32 => self.int_bin(&mut stack, IntOp::Mul)?,
                Opcode::DivI32 => self.int_bin(&mut stack, IntOp::Div)?,
                Opcode::RemI32 => self.int_bin(&mut stack, IntOp::Rem)?,
                Opcode::NegI32 => {
                    let (v, k) = stack.pop().ok_or("stack underflow")?;
                    let r = self.builder.ins().ineg(v);
                    stack.push((r, k));
                }
                Opcode::AndI32 => self.int_bin(&mut stack, IntOp::And)?,
                Opcode::OrI32 => self.int_bin(&mut stack, IntOp::Or)?,
                Opcode::XorI32 => self.int_bin(&mut stack, IntOp::Xor)?,
                Opcode::ShlI32 => self.int_bin(&mut stack, IntOp::Shl)?,
                Opcode::ShrI32 => self.int_bin(&mut stack, IntOp::Shr)?,
                Opcode::UShrI32 => self.int_bin(&mut stack, IntOp::UShr)?,
                Opcode::NotI32 => {
                    let (v, k) = stack.pop().ok_or("stack underflow")?;
                    let r = self.builder.ins().bnot(v);
                    stack.push((r, k));
                }
                Opcode::PowI32 => self.int_pow(&mut stack)?,
                Opcode::AddF64 => self.float_bin(&mut stack, FloatOp::Add)?,
                Opcode::SubF64 => self.float_bin(&mut stack, FloatOp::Sub)?,
                Opcode::MulF64 => self.float_bin(&mut stack, FloatOp::Mul)?,
                Opcode::DivF64 => self.float_bin(&mut stack, FloatOp::Div)?,
                Opcode::RemF64 => self.float_rem(&mut stack)?,
                Opcode::Concat => self.op_concat(&mut stack)?,
                // Float math machine ops: one Cranelift instruction each, so
                // these are instructions in the generated code rather than the
                // libm calls the native path still uses for transcendentals.
                Opcode::SqrtF64 => self.float_un(&mut stack, FloatUnOp::Sqrt)?,
                Opcode::AbsF64 => self.float_un(&mut stack, FloatUnOp::Abs)?,
                Opcode::NegF64 => self.float_un(&mut stack, FloatUnOp::Neg)?,
                Opcode::FloorF64 => self.float_un(&mut stack, FloatUnOp::Floor)?,
                Opcode::CeilF64 => self.float_un(&mut stack, FloatUnOp::Ceil)?,
                Opcode::TruncF64 => self.float_un(&mut stack, FloatUnOp::Trunc)?,
                Opcode::MinF64 => self.float_bin(&mut stack, FloatOp::Min)?,
                Opcode::MaxF64 => self.float_bin(&mut stack, FloatOp::Max)?,
                // Integer machine ops. The Cranelift value already has the
                // operand kind's width (clif_ty maps u8 to I8), so the
                // bit-counting instructions answer for that width natively,
                // matching Tier 0's explicit masking.
                Opcode::RoundF64 => self.round_f64(&mut stack)?,
                Opcode::SignF64 => self.sign_f64(&mut stack)?,
                Opcode::MinI32 => self.int_minmax(&mut stack, true)?,
                Opcode::MaxI32 => self.int_minmax(&mut stack, false)?,
                Opcode::ClzI32 => self.int_un(&mut stack, IntUnOp::Clz)?,
                Opcode::CtzI32 => self.int_un(&mut stack, IntUnOp::Ctz)?,
                Opcode::PopcntI32 => self.int_un(&mut stack, IntUnOp::Popcnt)?,
                Opcode::CmpEq => self.compare(&mut stack, Cmp::Eq, offset_of_index[i])?,
                Opcode::CmpNe => self.compare(&mut stack, Cmp::Ne, offset_of_index[i])?,
                Opcode::CmpLt => self.compare(&mut stack, Cmp::Lt, offset_of_index[i])?,
                Opcode::CmpLe => self.compare(&mut stack, Cmp::Le, offset_of_index[i])?,
                Opcode::CmpGt => self.compare(&mut stack, Cmp::Gt, offset_of_index[i])?,
                Opcode::CmpGe => self.compare(&mut stack, Cmp::Ge, offset_of_index[i])?,
                Opcode::Branch => {
                    let target = self.target(instr, i, offset_of_index, index_of_offset)?;
                    if self.is_backedge(instr, i, offset_of_index, index_of_offset)? {
                        self.poll_backedge();
                    }
                    let args = self.thread_edge(&mut block_sigs, target, &stack);
                    self.builder.ins().jump(target, &args);
                }
                Opcode::BranchTrue => {
                    let target = self.target(instr, i, offset_of_index, index_of_offset)?;
                    if self.is_backedge(instr, i, offset_of_index, index_of_offset)? {
                        self.poll_backedge();
                    }
                    let cond = self.branch_condition(&mut stack)?;
                    let ft = self.fallthrough(i)?;
                    // The remaining stack (after the condition) is live on both
                    // edges, so it is threaded to each target.
                    let args = self.thread_edge(&mut block_sigs, target, &stack);
                    let ft_args = self.thread_edge(&mut block_sigs, ft, &stack);
                    self.builder.ins().brif(cond, target, &args, ft, &ft_args);
                }
                Opcode::BranchFalse => {
                    let target = self.target(instr, i, offset_of_index, index_of_offset)?;
                    if self.is_backedge(instr, i, offset_of_index, index_of_offset)? {
                        self.poll_backedge();
                    }
                    let cond = self.branch_condition(&mut stack)?;
                    let ft = self.fallthrough(i)?;
                    // Taken when false: the true edge is the fall-through. The
                    // remaining stack is live on both edges.
                    let args = self.thread_edge(&mut block_sigs, target, &stack);
                    let ft_args = self.thread_edge(&mut block_sigs, ft, &stack);
                    self.builder.ins().brif(cond, ft, &ft_args, target, &args);
                }
                Opcode::Ret => {
                    // Inside an OSR region a `ret` leaves through the deopt
                    // exit rather than returning natively: the entry was
                    // reached mid-method, so the native frame's return contract
                    // is the *loop's*, not the method's, and Tier 0 owns the
                    // method's return. The exit hands back the interpreter
                    // state at this pc and Tier 0 re-executes the `ret`, which
                    // is the same mechanism `maybe_stress_deopt` uses and the
                    // reason the region analysis no longer refuses `ret`.
                    if self.osr_exit.is_some() {
                        let here = offset_of_index[i];
                        let cond = self.builder.ins().iconst(types::I32, 1);
                        // The site is the state before the `ret` pops, so the
                        // operand stays on the reconstructed stack: Tier 0 pops
                        // it itself, exactly as the arm below would have.
                        self.emit_deopt_exit_kind(cond, here, &stack, true)?;
                        // The condition is the constant 1, so the block
                        // `emit_deopt_exit` leaves current is unreachable. It is
                        // still a block and Cranelift requires it terminated, so
                        // trap: without this the verifier rejected the function
                        // with "invalid block reference", because the next
                        // instruction's block bookkeeping found an unterminated
                        // predecessor it had not created.
                        self.builder
                            .ins()
                            .trap(cranelift_codegen::ir::TrapCode::unwrap_user(1));
                        continue;
                    }
                    if let Some((v, kind)) = stack.pop() {
                        if self.method_returns_value && self.method_return_kind != JitKind::Other {
                            require_reference_agreement(kind, self.method_return_kind, "ret")?;
                        }
                        if kind == JitKind::Other {
                            if self.method_return_kind != JitKind::Other {
                                return Err("ret: an any value meets a typed return".into());
                            }
                            let any = self.any_of((v, kind))?;
                            let payload = self.join_payload(any);
                            self.builder.ins().return_(&[any.tag, payload]);
                        } else if self.method_return_kind == JitKind::Other && self.method_returns_value {
                            let any = self.box_to_any(v, kind)?;
                            let payload = self.join_payload(any);
                            self.builder.ins().return_(&[any.tag, payload]);
                        } else {
                            self.builder.ins().return_(&[v]);
                        }
                    } else {
                        self.builder.ins().return_(&[]);
                    }
                }
                Opcode::Call | Opcode::CallVirt => self.op_call(
                    instr,
                    i,
                    &mut stack,
                    &mut block_sigs,
                    offset_of_index,
                    index_of_offset,
                )?,
                Opcode::CallBuiltin => self.op_call_builtin(
                    instr,
                    i,
                    &mut stack,
                    &mut block_sigs,
                    offset_of_index,
                    index_of_offset,
                    &mut builtin_ids,
                )?,
                Opcode::NewObj => {
                    self.op_new_obj(instr, &mut stack)?;
                    if let (Operand::Token(class), Some(&(object, _))) = (instr.operand, stack.last()) {
                        self.known_classes.created(object, class.rid());
                    }
                }
                Opcode::ArrayLength => self.op_array_length(&mut stack)?,
                Opcode::NewArray => self.op_new_array(&mut stack)?,
                Opcode::UnboxAny => self.op_unbox_any_for(
                    instr,
                    offset_of_index[i],
                    instrs.get(i + 1),
                    crate::eligible::unbox_is_dynamic_receiver(instrs, i),
                    &mut stack,
                )?,
                Opcode::CastClass => self.op_cast_class(
                    instr,
                    i,
                    &mut stack,
                    &mut block_sigs,
                    offset_of_index,
                    index_of_offset,
                )?,
                Opcode::BoxAny => self.op_box_any(&mut stack)?,
                Opcode::LoadArray => {
                    let (index, index_kind) = stack.pop().ok_or("stack underflow")?;
                    let (array, array_kind) = stack.pop().ok_or("stack underflow")?;
                    if index_kind == JitKind::Other {
                        return Err("array index is an any".into());
                    }
                    if !matches!(array_kind, JitKind::Object | JitKind::Array) {
                        return Err("array load requires an object receiver".into());
                    }
                    self.builder.declare_value_needs_stack_map(array);
                    let index = match clif_ty(index_kind) {
                        types::I64 => index,
                        ty if ty.is_int() => self.widen_index(index, index_kind),
                        _ => return Err("array index must be an integer".into()),
                    };
                    // The element is an `any` when it is unboxed next, when the method
                    // returns an `any`, or when the method has any `any` local (a typed
                    // read infers the element kind from the return kind and is only
                    // sound in the all-scalar shapes). Mirrors `eligible::array_load_is_any`.
                    let carrier_load = self.body_returns_any
                        || self.local_kinds.contains(&JitKind::Other)
                        || instrs
                            .get(i + 1)
                            .is_some_and(|next| matches!(next.opcode, Opcode::UnboxAny | Opcode::CastClass));
                    let load_u64 = self.method_return_kind == JitKind::Num(NumKind::U64);
                    let load_i64 = self.method_return_kind == JitKind::Num(NumKind::I64);
                    let load_i32 = self.method_return_kind == JitKind::Num(NumKind::I32);
                    let load_narrow = matches!(
                        self.method_return_kind,
                        JitKind::Num(NumKind::I8 | NumKind::U8 | NumKind::I16 | NumKind::U16)
                    );
                    let load_bool = self.method_return_kind == JitKind::Bool;
                    let load_object = self.method_return_kind == JitKind::Object;
                    // The element kind of a typed load is inferred from the
                    // method's return kind. A loop region returns its resume PC
                    // (u64), which says nothing about the array's elements, so
                    // an uncarried load would read e.g. `any` elements as raw
                    // u64 and yield 0. Refuse the region instead (interpreted).
                    if !carrier_load && self.osr_exit.is_some() {
                        return Err("array element load in an OSR loop region needs an Any carrier".into());
                    }
                    if carrier_load {
                        self.emit_array_load_any(&mut stack, array, index);
                        continue;
                    }
                    let form = if load_object {
                        arrays::ElementForm::Object
                    } else if load_bool {
                        arrays::ElementForm::Bool
                    } else if load_i32 || load_narrow {
                        arrays::ElementForm::Int32
                    } else if load_u64 || load_i64 {
                        arrays::ElementForm::Int64
                    } else {
                        arrays::ElementForm::F64
                    };
                    let (raw_result, _) = self.emit_array_load_inline(array, index, form);
                    let kind = if load_object {
                        JitKind::Object
                    } else if load_u64 {
                        JitKind::Num(NumKind::U64)
                    } else if load_i64 {
                        JitKind::Num(NumKind::I64)
                    } else if load_bool {
                        JitKind::Bool
                    } else if load_i32 {
                        JitKind::Num(NumKind::I32)
                    } else if load_narrow {
                        let width = match self.method_return_kind {
                            JitKind::Num(NumKind::I8 | NumKind::U8) => types::I8,
                            _ => types::I16,
                        };
                        let narrowed = self.builder.ins().ireduce(width, raw_result);
                        stack.push((narrowed, self.method_return_kind));
                        continue;
                    } else {
                        JitKind::Num(NumKind::F64)
                    };
                    stack.push((raw_result, kind));
                }
                Opcode::StoreArray => {
                    let (value, value_kind) = stack.pop().ok_or("stack underflow")?;
                    let (index, index_kind) = stack.pop().ok_or("stack underflow")?;
                    if index_kind == JitKind::Other {
                        return Err("array index is an any".into());
                    }
                    let (array, array_kind) = stack.pop().ok_or("stack underflow")?;
                    if value_kind == JitKind::Other {
                        // An `any` element: the helper validates the tag and runs the
                        // write barrier; the array itself is kept live by its stack map.
                        if !matches!(array_kind, JitKind::Object | JitKind::Array) {
                            return Err("array store requires an object receiver".into());
                        }
                        self.builder.declare_value_needs_stack_map(array);
                        let index = match clif_ty(index_kind) {
                            types::I64 => index,
                            ty if ty.is_int() => self.widen_index(index, index_kind),
                            _ => return Err("array index must be an integer".into()),
                        };
                        let any = self.any_of((value, value_kind))?;
                        let payload = self.join_payload(any);
                        let store = self.import(
                            "zun_jit_array_store_any",
                            &[types::I64, types::I64, types::I64, types::I64],
                            &[types::I32],
                        );
                        self.builder
                            .ins()
                            .call(store, &[array, index, any.tag, payload]);
                        stack.push((value, value_kind));
                        continue;
                    }
                    let store_object = matches!(value_kind, JitKind::Object | JitKind::Array);
                    let store_u64 = value_kind == JitKind::Num(NumKind::U64);
                    let store_i64 = value_kind == JitKind::Num(NumKind::I64);
                    let store_i32 = value_kind == JitKind::Num(NumKind::I32);
                    let store_narrow = matches!(
                        value_kind,
                        JitKind::Num(NumKind::I8 | NumKind::U8 | NumKind::I16 | NumKind::U16)
                    );
                    let store_bool = value_kind == JitKind::Bool;
                    if !matches!(array_kind, JitKind::Object | JitKind::Array)
                        || (!store_object
                            && !store_u64
                            && !store_i64
                            && !store_i32
                            && !store_narrow
                            && !store_bool
                            && value_kind != JitKind::Num(NumKind::F64))
                    {
                        return Err("numeric array store requires object and f64/u64 value".into());
                    }
                    self.builder.declare_value_needs_stack_map(array);
                    let index = match clif_ty(index_kind) {
                        types::I64 => index,
                        ty if ty.is_int() => self.widen_index(index, index_kind),
                        _ => return Err("array index must be an integer".into()),
                    };
                    let store_value = if store_narrow {
                        match value_kind {
                            JitKind::Num(NumKind::I8 | NumKind::U8) => {
                                self.builder.ins().uextend(types::I32, value)
                            }
                            _ => self.builder.ins().sextend(types::I32, value),
                        }
                    } else {
                        value
                    };
                    let store = if store_object {
                        self.array_store_object_fref()
                    } else if store_u64 || store_i64 {
                        self.array_store_u64_fref()
                    } else if store_bool {
                        self.array_store_bool_fref()
                    } else if store_i32 || store_narrow {
                        self.array_store_i32_fref()
                    } else {
                        self.array_store_f64_fref()
                    };
                    self.builder.ins().call(store, &[array, index, store_value]);
                    stack.push((value, value_kind));
                }
                Opcode::ArrayPop => self.op_array_pop(&mut stack)?,
                Opcode::ArrayPush => self.op_array_push(&mut stack)?,
                Opcode::LoadField if self.is_any_field(&instr.operand) => self.op_load_any_field(
                    instrs,
                    i,
                    &mut stack,
                    &mut block_sigs,
                    offset_of_index,
                    index_of_offset,
                )?,
                Opcode::LoadField => {
                    let (kind, slot) = self.field_info(&instr.operand)?;
                    let (ptr, ptr_kind) = stack.pop().ok_or("stack underflow")?;
                    require_reference_receiver(ptr_kind, "ldfld")?;
                    self.builder.declare_value_needs_stack_map(ptr);
                    let field_rid = field_token_rid(&instr.operand)?;
                    self.emit_null_check(
                        ptr,
                        NullDeref::Field { rid: field_rid, storing: false },
                        &stack,
                        &mut block_sigs,
                        offset_of_index[i],
                        index_of_offset,
                    )?;
                    let off = zun_core::field_offset(slot) as i32;
                    // `this` was checked where the method was entered.
                    let receiver_known = self.is_instance_method()
                        && i > 0
                        && instrs[i - 1].opcode == Opcode::LoadLocal
                        && instrs[i - 1].operand == Operand::Local(0);
                    let owner = self
                        .field_owner(field_rid)
                        .filter(|_| self.bridge_enabled && ptr_kind == JitKind::Object && !receiver_known)
                        .filter(|&owner| !self.class_is_known(ptr, owner));
                    let v = if let Some(owner) = owner {
                        let (typed, foreign) = self.branch_on_layout(ptr, owner);
                        let join = self.builder.create_block();
                        let v = self.builder.append_block_param(join, clif_ty(kind));
                        self.builder.switch_to_block(foreign);
                        let named = self.emit_foreign_access(
                            crate::FOREIGN_LOAD,
                            field_rid,
                            &[(ptr, ptr_kind)],
                            Some(kind),
                        )?;
                        let mut after = stack.to_vec();
                        self.route_pending_check(
                            &mut block_sigs,
                            &mut after,
                            offset_of_index[i],
                            index_of_offset,
                            true,
                        )?;
                        self.builder.ins().jump(join, &[BlockArg::from(named[0])]);
                        self.builder.switch_to_block(typed);
                        let raw = self.builder.ins().load(types::I64, MemFlags::trusted(), ptr, off);
                        let loaded = crate::shim::unpack_arg(&mut self.builder, raw, kind);
                        self.builder.ins().jump(join, &[BlockArg::from(loaded)]);
                        self.builder.switch_to_block(join);
                        v
                    } else {
                        let raw = self.builder.ins().load(types::I64, MemFlags::trusted(), ptr, off);
                        crate::shim::unpack_arg(&mut self.builder, raw, kind)
                    };
                    if kind == JitKind::Object {
                        self.builder.declare_value_needs_stack_map(v);
                    }
                    stack.push((v, kind));
                }
                Opcode::StoreField => {
                    let (kind, slot) = self.field_info(&instr.operand)?;
                    let (val, val_kind) = stack.pop().ok_or("stack underflow")?;
                    let (ptr, ptr_kind) = stack.pop().ok_or("stack underflow")?;
                    // An `any` field takes any representation: the store boxes
                    // what it is given, so the reference-agreement rule (which
                    // reads "a null reference cannot be represented") does not
                    // apply. Without this skip, `a.next = b` for a typed `b`
                    // was refused before reaching the lowering below.
                    if kind != JitKind::Other {
                        require_reference_agreement(val_kind, kind, "stfld value")?;
                    }
                    require_reference_receiver(ptr_kind, "stfld")?;
                    let field_rid = field_token_rid(&instr.operand)?;
                    self.emit_null_check(
                        ptr,
                        NullDeref::Field { rid: field_rid, storing: true },
                        &stack,
                        &mut block_sigs,
                        offset_of_index[i],
                        index_of_offset,
                    )?;
                    let owner = self
                        .field_owner(field_rid)
                        .filter(|_| self.bridge_enabled && ptr_kind == JitKind::Object)
                        .filter(|&owner| !self.class_is_known(ptr, owner));
                    let join = match owner {
                        None => None,
                        Some(owner) => {
                            let (typed, foreign) = self.branch_on_layout(ptr, owner);
                            let join = self.builder.create_block();
                            self.builder.switch_to_block(foreign);
                            self.emit_foreign_access(
                                crate::FOREIGN_STORE,
                                field_rid,
                                &[(ptr, ptr_kind), (val, kind)],
                                None,
                            )?;
                            let mut after = stack.to_vec();
                            self.route_pending_check(
                                &mut block_sigs,
                                &mut after,
                                offset_of_index[i],
                                index_of_offset,
                                true,
                            )?;
                            self.builder.ins().jump(join, &[]);
                            self.builder.switch_to_block(typed);
                            Some(join)
                        }
                    };
                    // An `any` field is not in the object's slot at all: it
                    // lives in the heap's side table, so the store is the
                    // counterpart of the `zun_jit_load_any_field` read. The
                    // thunk calls `Heap::store_any_field`, which is what Tier 0
                    // runs, so the barrier and the placement are shared.
                    if kind == JitKind::Other {
                        // The typed half of the layout branch; a receiver whose
                        // layout is not the owner's took the foreign path
                        // above, which carries an `any` as its two words
                        // already (`pack_bridge_args`).
                        // The value is boxed when it arrives typed: `o.f = 1`
                        // and `o.f = other` push a number or a reference, not a
                        // carrier, and the field holds a carrier.
                        let any = if val_kind == JitKind::Other {
                            self.any_of((val, val_kind))?
                        } else {
                            self.box_to_any(val, val_kind)?
                        };
                        let payload = self.join_payload(any);
                        self.builder.declare_value_needs_stack_map(ptr);
                        let store = self.import(
                            "zun_jit_store_any_field",
                            &[types::I64, types::I64, types::I64, types::I64],
                            &[],
                        );
                        let field = self.builder.ins().iconst(types::I64, slot as i64);
                        self.builder
                            .ins()
                            .call(store, &[ptr, field, any.tag, payload]);
                    }
                    // An array field is a managed reference like an object field: it
                    // takes the host store, which runs the generational write barrier.
                    else if matches!(kind, JitKind::Object | JitKind::Array) {
                        self.builder.declare_value_needs_stack_map(ptr);
                        self.builder.declare_value_needs_stack_map(val);
                        let store = self.store_ref_fref();
                        let field = self.builder.ins().iconst(types::I64, slot as i64);
                        self.builder.ins().call(store, &[ptr, field, val]);
                    } else {
                        let raw = crate::shim::pack_result(&mut self.builder, val, kind);
                        let off = zun_core::field_offset(slot) as i32;
                        self.builder.ins().store(MemFlags::trusted(), raw, ptr, off);
                    }
                    if let Some(join) = join {
                        self.builder.ins().jump(join, &[]);
                        self.builder.switch_to_block(join);
                    }
                    stack.push((val, kind)); // stfld leaves the stored value
                }
                Opcode::LoadStatic => self.op_load_static(instr, &mut stack)?,
                Opcode::StoreStatic => self.op_store_static(instr, &mut stack)?,
                Opcode::Throw | Opcode::Rethrow => self.op_throw(
                    i,
                    &mut stack,
                    &mut block_sigs,
                    offset_of_index,
                    index_of_offset,
                )?,
                Opcode::LoadFunction => {
                    // A no-closure function value is carried as its method rid.
                    let rid = match instr.operand {
                        Operand::Token(token) => token.rid(),
                        _ => return Err("ldftn operand".into()),
                    };
                    let value = self.builder.ins().iconst(types::I64, rid as i64);
                    stack.push((value, JitKind::Function));
                }
                Opcode::MakeClosure => self.op_make_closure(instr, &mut stack)?,
                Opcode::LoadDynamic | Opcode::StoreDynamic => self.op_dynamic_access(
                    instr,
                    i,
                    &mut stack,
                    &mut block_sigs,
                    offset_of_index,
                    index_of_offset,
                )?,
                Opcode::CallIndirect => self.op_call_indirect(
                    instr,
                    i,
                    &mut stack,
                    &mut block_sigs,
                    offset_of_index,
                    index_of_offset,
                )?,
                // The default arm: an opcode the generator does not open-code,
                // but which the master table names a host helper for, is one
                // call into the runtime (see `translate/host_helper.rs`). The
                // CLR's answer to the same problem — a method is never refused
                // for want of an inline lowering.
                other => match other.host_helper() {
                    Some(helper) => self.op_host_helper(
                        instr,
                        helper,
                        i,
                        &mut stack,
                        &mut block_sigs,
                        offset_of_index,
                        index_of_offset,
                    )?,
                    None => return Err(format!("opcode {other:?} not supported by the typed JIT")),
                },
            }
        }

        let osr_out_ptr = self.osr_exit.as_ref().map(|exit| exit.out_ptr);
        if let Some(exit) = self.osr_exit.take() {
            // Falling off the region's last instruction is the exit edge.
            let last = &instrs[hi - 1];
            if !matches!(
                last.opcode,
                Opcode::Branch
                    | Opcode::Ret
                    | Opcode::Throw
                    | Opcode::Rethrow
                    | Opcode::BranchTrue
                    | Opcode::BranchFalse
            ) {
                // A normal exit resumes Tier 0 with an EMPTY operand stack: a non-empty
                // stack at a returned pc means "deopt site" to the host, so it must
                // never leave this way.
                if !stack.is_empty() {
                    return Err("OSR loop exit with a non-empty operand stack".into());
                }
                // The fall-through leaves at the pc just past the region, which
                // is the exit whose block the leader map holds for `hi`.
                let block = *self
                    .blocks
                    .get(&hi)
                    .ok_or("OSR fall-through exit has no block")?;
                let args = self.thread_edge(&mut block_sigs, block, &stack);
                self.builder.ins().jump(block, &args);
            }
            for (block, resume_pc) in exit.blocks {
                self.builder.switch_to_block(block);
                self.store_osr_locals(exit.out_ptr);
                let pc = self.builder.ins().iconst(types::I64, resume_pc);
                self.builder.ins().return_(&[pc]);
            }
        }
        self.finish_exc_exit(osr_out_ptr);
        Ok(())
    }

    fn target(
        &self,
        instr: &zun_il::Instruction,
        i: usize,
        offset_of_index: &[usize],
        index_of_offset: &BTreeMap<usize, usize>,
    ) -> Result<Block, String> {
        let disp = match instr.operand {
            Operand::Branch(d) => d,
            _ => return Err("branch operand".into()),
        };
        let end = offset_of_index[i] + instr.encoded_len();
        let target = (end as i64 + disp as i64) as usize;
        let &idx = index_of_offset.get(&target).ok_or("bad branch target")?;
        self.blocks
            .get(&idx)
            .copied()
            .ok_or_else(|| "target not a leader".into())
    }

    fn is_backedge(
        &self,
        instr: &zun_il::Instruction,
        i: usize,
        offset_of_index: &[usize],
        index_of_offset: &BTreeMap<usize, usize>,
    ) -> Result<bool, String> {
        let disp = match instr.operand {
            Operand::Branch(d) => d,
            _ => return Err("branch operand".into()),
        };
        let end = offset_of_index[i] + instr.encoded_len();
        let target = (end as i64 + disp as i64) as usize;
        let &idx = index_of_offset.get(&target).ok_or("bad branch target")?;
        Ok(idx <= i)
    }

    /// Back-edge safepoint poll, CoreCLR's `GCPOLL_INLINE` shape: load the
    /// runtime-owned poll flag, and only when it is non-zero take a cold block
    /// that calls `zun_jit_osr_poll`. The hot path is one load, a compare and a
    /// not-taken branch, and no call.
    ///
    /// The load must stay in the loop. It is deliberately not `readonly` and
    /// not `can_move` (the only flavours Cranelift's e-graph pass will hoist or
    /// merge), and the cold block's call clobbers the alias analysis state on
    /// the taken path. The behavioural test
    /// `jit_backedge_poll_observes_a_flag_set_while_the_loop_runs` fails if the
    /// load is ever hoisted.
    fn poll_backedge(&mut self) {
        // `ZUN_NO_BACKEDGE_POLL=1` emits no poll at all. Not a supported mode
        // -- a compiled loop then cannot be interrupted -- but the only way to
        // price what the poll costs the loop around it, which is more than the
        // three instructions it looks like: its cold block calls, the calling
        // convention has no callee-saved XMM, and so every live `f64` is
        // spilled and reloaded on the hot path.
        if std::env::var_os("ZUN_NO_BACKEDGE_POLL").is_some() {
            return;
        }
        let global = match self.poll_flag {
            Some(global) => global,
            None => {
                let id = self
                    .module
                    .declare_data("zun_jit_poll_flag", Linkage::Import, true, false)
                    .expect("declare zun_jit_poll_flag");
                let global = self.module.declare_data_in_func(id, self.builder.func);
                self.poll_flag = Some(global);
                global
            }
        };
        let addr = self.builder.ins().global_value(types::I64, global);
        let flag = self
            .builder
            .ins()
            .load(types::I32, MemFlags::new().with_notrap().with_aligned(), addr, 0);
        let cold = self.builder.create_block();
        let resume = self.builder.create_block();
        self.builder.ins().brif(flag, cold, &[], resume, &[]);
        self.builder.set_cold_block(cold);
        self.builder.seal_block(cold);
        self.builder.switch_to_block(cold);
        // The slow path is emitted inline rather than called, and this is the
        // single most valuable instruction in the function.
        //
        // A `call` here, even in a block marked cold, costs the *hot* path
        // every live floating-point value. The managed convention clobbers all
        // of XMM (there are no callee-saved FP registers in System V, and
        // `CallConv::Tail` inherits its clobbers), so a value live across the
        // branch has nowhere safe to sit and is spilled before it and reloaded
        // after -- on both paths, because the two merge. Measured on
        // `bench/loop_floor.ts`, 30,000,000 iterations of `s = s + 2`:
        // **113 ms with the call, 28-33 ms without it**, a 3.4x difference on
        // a loop whose real work is two `vaddsd`. The poll is three
        // instructions; what it was costing was five 16-byte stack moves.
        //
        // What the helper did is two atomic operations, so compiled code does
        // them itself. If the poll ever needs to do real work -- frame
        // replacement, tier transfer, a scheduler -- it must come back as a
        // call, and then it needs CoreCLR's shape: a helper with a restricted
        // kill set (`CallConv::PreserveAll` plus a callee that truly preserves),
        // not a plain `extern "C"` one.
        let hits = match self.poll_hits {
            Some(global) => global,
            None => {
                let id = self
                    .module
                    .declare_data("zun_jit_poll_hits", Linkage::Import, true, false)
                    .expect("declare zun_jit_poll_hits");
                let global = self.module.declare_data_in_func(id, self.builder.func);
                self.poll_hits = Some(global);
                global
            }
        };
        let hits_addr = self.builder.ins().global_value(types::I64, hits);
        let one = self.builder.ins().iconst(types::I64, 1);
        self.builder.ins().atomic_rmw(
            types::I64,
            MemFlags::trusted(),
            AtomicRmwOp::Add,
            hits_addr,
            one,
        );
        // Consume the request, so the loop returns to the flag-test-only path.
        let zero = self.builder.ins().iconst(types::I32, 0);
        self.builder
            .ins()
            .atomic_store(MemFlags::trusted(), zero, addr);
        self.builder.ins().jump(resume, &[]);
        self.builder.seal_block(resume);
        self.builder.switch_to_block(resume);
    }

    fn fallthrough(&self, i: usize) -> Result<Block, String> {
        self.blocks
            .get(&(i + 1))
            .copied()
            .ok_or_else(|| "missing fall-through block".into())
    }
}

#[derive(Clone, Copy)]
pub(crate) enum IntOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    And,
    Or,
    Xor,
    Shl,
    Shr,
    UShr,
}
#[derive(Clone, Copy)]
pub(crate) enum FloatOp {
    Add,
    Sub,
    Mul,
    Div,
    Min,
    Max,
}

/// Integer operations that take a single operand and lower to one Cranelift
/// instruction.
#[derive(Clone, Copy)]
pub(crate) enum IntUnOp {
    Clz,
    Ctz,
    Popcnt,
}

/// Float operations that take a single operand and lower to one Cranelift
/// instruction.
#[derive(Clone, Copy)]
pub(crate) enum FloatUnOp {
    Sqrt,
    Abs,
    Neg,
    Floor,
    Ceil,
    Trunc,
}
#[derive(Clone, Copy)]
pub(crate) enum Cmp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

fn terminated(instrs: &[zun_il::Instruction], i: usize) -> bool {
    matches!(
        instrs[i - 1].opcode,
        Opcode::Branch | Opcode::Ret | Opcode::BranchTrue | Opcode::BranchFalse | Opcode::Throw | Opcode::Rethrow
    )
}

fn local_index(operand: &Operand) -> Result<usize, String> {
    match operand {
        Operand::Local(v) => Ok(*v as usize),
        _ => Err("expected a local operand".into()),
    }
}

fn imm32(o: &Operand) -> i32 {
    match o {
        Operand::Imm32(v) => *v,
        _ => 0,
    }
}
fn imm64(o: &Operand) -> i64 {
    match o {
        Operand::Imm64(v) => *v,
        _ => 0,
    }
}
fn f64v(o: &Operand) -> f64 {
    match o {
        Operand::Float64(v) => *v,
        _ => 0.0,
    }
}
