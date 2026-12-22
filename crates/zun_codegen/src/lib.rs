//! Tier 1: a Cranelift JIT for the numeric ZIL subset.
//!
//! [`Jit`] compiles every eligible method (see [`eligible`]) to native code and
//! calls it directly. Each method becomes a Cranelift function whose parameters
//! and result are all `f64`; booleans travel as `0.0`/`1.0`. Control flow is
//! rebuilt into a Cranelift CFG: because the front-end leaves the evaluation
//! stack empty at every branch and branch target, basic blocks need no stack
//! parameters, and locals become Cranelift [`Variable`]s.
//!
//! This is the second implementation of ZIL execution; the interpreter is the
//! first. The equivalence tests run numeric programs through both and require
//! identical results — the contract the plan sets for Tier 0 vs Tier 1.

mod any_abi;
mod eligible;
mod fn_abi;
mod shim;
mod thunks;
mod translate;

pub use any_abi::{
    builtin_arg_word, builtin_buf_words, builtin_result_word, BUILTIN_ARG_KIND_WORD,
    BUILTIN_ARG_PAYLOAD_WORD, BUILTIN_ARG_TAG_WORD, BUILTIN_ARG_WORDS,
    dyn_buf_byte, JitAnyAbi, CARRIER_WORDS, DYN_BUF_RECEIVER_WORD, DYN_BUF_RESULT_WORD,
    DYN_BUF_VALUE_WORD, DYN_BUF_WORDS,
};
pub use eligible::{
    eligible_methods, eligible_methods_for_aot, eligible_methods_for_aot_excluding, eligible_methods_bridged, eligible_methods_bridged_excluding, eligible_methods_with_literals, loop_region, method_blockers, method_rejections,
    loop_region_eligible, loop_region_rejection, loop_region_rejections, osr_region_handlers_ok, region_local_use, RegionLocalUse,
};
pub use zun_il::{JitKind, NumKind};

// Runtime thunks live in `thunks/`; re-export every public symbol at the
// crate root so the generated native code and the `builder.symbol` calls
// below keep referring to them by their original `zun_codegen::zun_jit_*` paths.
pub use thunks::*;

use std::collections::{HashMap, HashSet};

use cranelift_codegen::ir::{types, AbiParam};
use cranelift_codegen::isa::CallConv;
use cranelift_codegen::settings::{self, Configurable};
use cranelift_frontend::FunctionBuilderContext;
use cranelift_jit::{JITBuilder, JITModule};
use cranelift_module::{DataDescription, DataId, FuncId, Linkage, Module as ClifModule};
use cranelift_object::{ObjectBuilder, ObjectModule};
use zun_module::{read_body, Module};

use translate::clif_ty;

/// The calling convention of managed (user/std) method bodies and of calls between
/// them. The host C convention is used only at the native boundary: entry shims and
/// `zun_jit_*` host thunks.
pub(crate) const MANAGED_CALL_CONV: CallConv = CallConv::Tail;

/// Errors from building or invoking JIT code.
#[derive(Debug)]
pub enum JitError {
    /// The host architecture is not supported by Cranelift.
    UnsupportedHost(String),
    /// A Cranelift module operation failed.
    Module(String),
    /// Compilation of a specific method failed.
    Compile {
        /// The method RID.
        method_rid: u32,
        /// The failure detail.
        detail: String,
    },
    /// The requested method is not JIT-eligible.
    Ineligible(u32),
    /// The method's arity does not match the arguments provided.
    Arity {
        /// Parameters the method declares.
        expected: usize,
        /// Arguments supplied.
        found: usize,
    },
    /// An `Any` carrier contains an unknown runtime tag.
    InvalidAnyTag(u64),
}

impl core::fmt::Display for JitError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            JitError::UnsupportedHost(e) => write!(f, "unsupported host: {e}"),
            JitError::Module(e) => write!(f, "module error: {e}"),
            JitError::Compile { method_rid, detail } => {
                write!(f, "compiling method #{method_rid}: {detail}")
            }
            JitError::Ineligible(rid) => write!(f, "method #{rid} is not JIT-eligible"),
            JitError::Arity { expected, found } => {
                write!(f, "arity mismatch: expected {expected}, found {found}")
            }
            JitError::InvalidAnyTag(tag) => write!(f, "invalid Any tag: {tag}"),
        }
    }
}

impl std::error::Error for JitError {}

/// A JIT that compiles a module's eligible numeric methods to native code.
/// The result of calling a compiled method, carrying its numeric kind.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RetVal {
    /// A float result (f32 widened to f64).
    Float(f64),
    /// An integer result (any width, in an i64; unsigned zero-extended).
    Int(i64),
    /// A boolean result.
    Bool(bool),
    /// No value (void).
    Void,
}

/// A machine-code safepoint carrying a user stack map.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StackMapInfo {
    /// Offset of the safepoint from the method's native entry point.
    pub code_offset: u32,
    /// Number of bytes covered by the map in the native frame.
    pub span: u32,
    /// Frame offsets, relative to the native stack pointer, containing managed
    /// references at this safepoint.
    pub reference_slots: Vec<u32>,
    /// Absolute address of the safepoint after JIT finalization.
    pub pc: usize,
}

/// A compiled method's call shape.
#[derive(Clone)]
struct Sig {
    param_kinds: Vec<JitKind>,
    returns: Option<JitKind>,
}

/// Host entry points and state for the JIT→interpreter bridge, supplied by the
/// VM (which owns the interpreter). All pointers must outlive any compiled code.
#[derive(Debug, Clone, Copy)]
pub struct BridgeConfig {
    /// `extern "C" zun_jit_call_interp(rid, args_ptr, argc, caller_sp, caller_fp) -> u64`
    /// (`caller_sp`/`caller_fp`: the calling compiled frame, published to the GC).
    pub call_interp: *const u8,
    /// `extern "C" zun_jit_call_indirect(identity, environment, args_ptr, argc,
    /// expected_rid, caller_sp, caller_fp) -> u64`:
    /// dispatch a `CallIndirect` on a concrete function value, reconstructing a
    /// `FunctionHandle` from the two carrier words so a captured closure
    /// environment reaches the callee. `expected_rid` is the call site's token
    /// rid; the host asserts the handle names that method, the same
    /// monomorphism check Tier 0 makes, because the argument count and kinds
    /// were derived from the token while dispatch is on the handle.
    pub call_indirect: *const u8,
    /// `extern "C" zun_jit_call_virtual(static_rid, target_rid, args_ptr, argc, caller_sp,
    /// caller_fp) -> u64`: the cold path of a `callvirt` whose vtable slot holds no compiled
    /// code. `target_rid` is the receiver's own implementation of the slot (read from the
    /// table beside the code pointer); the host runs it on the interpreter, or raises the
    /// interpreter's error through the pending channel when its signature is not the static
    /// callee's.
    pub call_virtual: *const u8,
    /// `extern "C" zun_jit_route_pending(catch_type_rid) -> u64` (0 = no/unmatched
    /// pending; else the caught object handle, slot cleared).
    pub route_pending: *const u8,
    /// `extern "C" zun_jit_null_deref(kind, rid, caller_sp, caller_fp)`: raise the `TypeError` for a null
    /// dereference (kind 0 = read field, 1 = write field, 2 = call method; `rid` is
    /// the field or method token) by setting the pending-exception slot.
    pub null_deref: *const u8,
    /// `extern "C" zun_jit_dyn_access(site, buffer, caller_sp, caller_fp)`: one named dynamic
    /// member access (`lddyn` / `stdyn`), answered by the interpreter's own arms. Operands and
    /// the result travel in `buffer` (see `translate/dynamic.rs`); a throw is left pending.
    pub dyn_access: *const u8,
    /// `extern "C" zun_jit_cast_class(tag, payload, target_rid, caller_sp, caller_fp) -> u64`:
    /// the cold path of a `castclass` that the inline layout test could not prove. `(tag,
    /// payload)` is the value as an `any` carrier (a typed reference travels as an object
    /// tag). The host runs Tier 0's own check: it returns the object address (0 for `null`)
    /// when the cast holds, and otherwise leaves Tier 0's `TypeError` pending.
    pub cast_class: *const u8,
    /// `extern "C" zun_jit_call_builtin(site, buffer, caller_sp, caller_fp)`: one `CallBuiltin`
    /// that has no specialised helper, answered by the interpreter's own builtin entry. `site`
    /// is the native's id; operands and the result travel in `buffer` (see
    /// `any_abi::builtin_arg_word`); a throw is left pending.
    pub call_builtin: *const u8,
    /// `extern "C" zun_jit_foreign_access(op, rid, args_ptr, argc, caller_sp, caller_fp) -> u64`:
    /// a typed access to an object its class does not describe, done by name ([`FOREIGN_LOAD`],
    /// [`FOREIGN_STORE`], [`FOREIGN_CALL`]). `args_ptr` holds the packed operands, the object
    /// first; the result is packed for the field's or the method's kind.
    pub foreign_access: *const u8,
    /// Address of the per-thread pending-exception slot the JIT loads after calls.
    pub pending_slot_addr: u64,
}

/// `foreign_access` operations: read a field, write one (rid is the field's), call a method
/// (rid is the static callee's).
pub const FOREIGN_LOAD: i64 = 0;
pub const FOREIGN_STORE: i64 = 1;
pub const FOREIGN_CALL: i64 = 2;

/// The resume value an OSR loop returns when it exits by throwing (a null
/// dereference left the exception pending): not a valid pc, so the interpreter
/// takes the pending exception instead of resuming.
pub const OSR_THROW: u64 = u64::MAX;

/// One deoptimisation site of a loop-region OSR entry: native code left the region
/// at the instruction at `resume_pc` (an IL byte offset strictly inside the
/// region) because it could not represent a value, and Tier 0 must re-execute that
/// instruction.
///
/// The out buffer then holds every local at words `[0, L)` (as at a normal exit)
/// followed by the operand stack as it was BEFORE the instruction popped anything,
/// bottom-first: one word per slot, two (tag, payload) for an `any` (`Other`) slot.
/// The resume pc of a normal exit lies strictly outside the region, so a returned
/// pc that has a site here is a deopt and any other pc is a normal exit.
/// There is at most one descriptor per `resume_pc`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OsrDeoptSite {
    pub resume_pc: u32,
    pub stack: Vec<JitKind>,
    /// Whether taking this exit means the loop is **done**, not that a guard
    /// failed: the `ret` inside an OSR region leaves through the deopt
    /// machinery because Tier 0 owns the method's return, and such an exit
    /// never re-enters the loop.
    ///
    /// The ping-pong policy counts a deopt as wasted work and demotes a loop
    /// after eight. A loop that ends by `return` takes this exit **every**
    /// call, so without this flag it was demoted on the eighth call and ran
    /// interpreted for the rest of the program: measured at 37 ms per call for
    /// calls 0-7 and 810 ms from call 8 on, a 22x cliff introduced by
    /// `702109c4` and caught before it reached a benchmark.
    pub leaves_loop: bool,
}

impl OsrDeoptSite {
    /// Whether the site at `pc` is a **guard failure** — a deopt the ping-pong
    /// policy should count as wasted work — rather than an exit that ends the
    /// loop. `false` when there is no site at `pc` at all, which is an ordinary
    /// loop exit.
    pub fn is_guard_failure_at(sites: &[OsrDeoptSite], pc: u64) -> bool {
        let Ok(pc) = u32::try_from(pc) else {
            return false;
        };
        sites
            .binary_search_by_key(&pc, |site| site.resume_pc)
            .is_ok_and(|index| !sites[index].leaves_loop)
    }

    /// The operand-stack kinds of the site at `pc` in `sites` (sorted by pc), if any.
    pub fn stack_at(sites: &[OsrDeoptSite], pc: u64) -> Option<&[JitKind]> {
        let pc = u32::try_from(pc).ok()?;
        sites
            .binary_search_by_key(&pc, |site| site.resume_pc)
            .ok()
            .map(|index| sites[index].stack.as_slice())
    }

    /// Packed words this site's operand stack occupies in the out buffer.
    pub fn stack_words(&self) -> usize {
        self.stack
            .iter()
            .map(|&kind| any_abi::abi_word_count(kind))
            .sum()
    }
}

/// The value the pending-exception slot holds while an uncatchable fault is pending:
/// nonzero so every compiled post-call check unwinds, and never an object address, so
/// no handler claims it. Anything above it is a thrown object's address.
pub const PENDING_FAULT_SENTINEL: u64 = 1;
/// The `kind` of `zun_jit_null_deref` that raises the `RangeError` of a call
/// made with the native stack nearly used up.
pub const STACK_EXHAUSTED: i64 = 3;

/// The `site` word of `zun_jit_dyn_access`: bit 0 set for a store, bit 1 set when the receiver
/// is a typed reference (one word) rather than an `any`, the property name's string-heap
/// index above `DYN_SITE_NAME_SHIFT`. The compiled call site and the host decode one layout.
pub const DYN_SITE_STORE: i64 = 1;
pub const DYN_SITE_OBJECT_RECEIVER: i64 = 2;
pub const DYN_SITE_NAME_SHIFT: u32 = 3;

/// How a [`FastEntry`] is entered: the three machine signatures of an entry shim.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EntryShape {
    /// `extern "C" fn(*const u64) -> u64`; no `any` parameter, scalar result.
    Scalar,
    /// The same signature, with a two-word carrier for each `any` parameter.
    AnyArgs,
    /// `extern "C" fn(*const u64, *mut JitAnyAbi) -> i32`: an `any` result.
    AnyResult,
}

/// Everything the interpreter's call path needs to enter one compiled method,
/// found with a single `Vec` index instead of several hash lookups and a clone
/// of the signature.
///
/// A record exists **only** for a method that is in `Jit::defined`, i.e. whose
/// body (and every callee's) was finalized. It is built by
/// `Jit::refresh_fast_entries`, which runs at the one place `refresh_virtual_table`
/// runs, and `defined` only grows; so a record cannot outlive the code it names and
/// a method whose translation failed (or failed part-way) never has one.
#[derive(Debug)]
pub struct FastEntry {
    /// Kinds of the parameters, as `Jit::param_kinds` reports them.
    pub param_kinds: Box<[JitKind]>,
    /// Kind of the result; `None` for a void method.
    pub returns: Option<JitKind>,
    /// Packed words the arguments occupy (`any` is two words).
    pub arg_words: usize,
    shape: EntryShape,
    /// Address of the finalized entry shim, rewritten by every refresh so a
    /// redirection that re-runs the refresh is observed by the next call.
    shim: usize,
}

/// The result of [`Jit::call_fast`].
#[derive(Debug, Clone, Copy)]
pub enum FastResult {
    /// The single packed result word of a scalar method.
    Word(u64),
    /// The carrier of a method that returns `any`.
    Any(JitAnyAbi),
}

pub struct Jit {
    module: JITModule,
    func_ids: HashMap<u32, FuncId>,
    shim_ids: HashMap<u32, FuncId>,
    eligible: HashSet<u32>,
    /// Eligible callees of each eligible method (for the compile closure).
    callees: HashMap<u32, Vec<u32>>,
    /// Methods whose bodies are defined and finalized.
    defined: HashSet<u32>,
    /// Methods whose translation was attempted and failed. A failure is cached
    /// here so the lazy-tiering path falls back to the interpreter exactly once
    /// instead of re-attempting a full compile on every backedge (see D5 in
    /// docs/refactor-findings.md).
    failed: HashSet<u32>,
    /// Why each failed method failed (the translation or verifier error text).
    failure_details: HashMap<u32, String>,
    /// Count of `define_method` translation attempts per method. Used by the D5
    /// regression test to assert a failed method is attempted exactly once.
    attempts: HashMap<u32, u32>,
    sigs: HashMap<u32, Sig>,
    /// One entry record per method rid (see [`FastEntry`]); `None` until the
    /// method is defined. Rebuilt in `refresh_fast_entries`.
    fast_entries: Vec<Option<FastEntry>>,
    ctx: cranelift_codegen::Context,
    fb_ctx: FunctionBuilderContext,
    types: zun_types::TypeSystem,
    virtual_tables: Vec<Box<[u64]>>,
    virtual_table_ptrs: Box<[u64]>,
    _literal_storage: Vec<Box<[u8]>>,
    literal_ptrs: Box<[u64]>,
    stack_maps: HashMap<u32, Vec<StackMapInfo>>,
    /// Machine-code size of each compiled method body, and of each entry shim.
    code_sizes: HashMap<u32, u32>,
    entry_code_sizes: HashMap<u32, u32>,
    stack_map_registry: zun_gc::StackMapRegistry,
    /// Whether a JIT→interpreter call bridge is wired (its `zun_jit_call_interp`
    /// symbol registered and eligibility relaxed). When set, a call to an
    /// ineligible, non-throwing callee is lowered to a bridged call.
    bridge_enabled: bool,
    /// Address of the per-thread pending-exception slot the JIT loads after a
    /// call to detect a propagated throw (0 when no bridge).
    bridge_pending_addr: u64,
    /// Address of this thread's current-statics cell, loaded by inline static
    /// accesses (see `zun_gc::static_table_cell_addr`); the JIT runs on the
    /// thread that built it. 0 disables inlining (AOT).
    statics_cell_addr: u64,
    /// OSR entry variants compiled by [`Jit::ensure_osr_compiled`]
    /// (module-JIT epic slice 3), indexed by [`OsrEntryId`].
    osr_entries: Vec<OsrEntry>,
}

/// Handle to an OSR entry compiled by [`Jit::ensure_osr_compiled`]
/// (module-JIT epic slice 3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct OsrEntryId(usize);

/// A compiled OSR entry: an all-locals variant of a method that starts at a
/// loop header (module-JIT epic slice 3).
struct OsrEntry {
    method_rid: u32,
    target_pc: usize,
    shim_id: FuncId,
    /// Size in bytes of the entry shim and of the compiled body, for the frame-walk
    /// code ranges.
    shim_size: u32,
    func_id: FuncId,
    code_size: u32,
    /// Every local's kind, in local-index order (the OSR entry's parameters).
    sig: Sig,
    stack_maps: Vec<StackMapInfo>,
    /// Milestone B: a loop-only entry that takes a trailing `out_locals`
    /// pointer and returns the resume PC (see [`Jit::ensure_osr_loop_compiled`]).
    loop_exit: bool,
    /// Deoptimisation sites of a loop-exit entry, sorted by resume pc (empty
    /// otherwise).
    deopt_sites: Vec<OsrDeoptSite>,
    /// Words the out buffer must hold: every local, then the largest site stack.
    out_words: usize,
    /// Which locals the compiled region reads and writes (loop-exit entries only;
    /// empty vectors otherwise). The OSR entry gate uses this to tell a
    /// representation disagreement the region would observe from one it cannot.
    region_locals: eligible::RegionLocalUse,
}

impl core::fmt::Debug for Jit {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Jit")
            .field("compiled", &self.func_ids.len())
            .finish()
    }
}

impl Jit {
    fn register_heap_layouts(&self, heap: &mut zun_gc::Heap) {
        // Published once per type system: the per-call rebuild of every type's
        // slot list was the whole cost of an interpreter-to-JIT call.
        // Keyed on the type system's process-unique id, never its address: see
        // `TypeSystem::id` for the ABA hazard the address scheme had.
        let ref_key = self.types.id();
        if !heap.reference_layouts_registered(ref_key) {
            let layouts = (1..).map_while(|type_rid| {
                self.types
                    .get(type_rid)
                    .map(|_| (type_rid, self.types.reference_slots(type_rid).to_vec()))
            });
            heap.register_reference_layouts(ref_key, layouts);
        }
        // The string sweep reads string-kind slots out of every object, so the
        // layouts must be known before any compiled code allocates one. Merged
        // by union with what the interpreter published for the same module.
        // The string registry is a set keyed per publisher. The interpreter has
        // its own `TypeSystem` for the same module, so its id differs from this
        // one and both still publish — which is what the two different address
        // rotations used to arrange by hand.
        let key = self.types.id();
        if !heap.string_layouts_registered(key) {
            let layouts = (1..=self.types.len() as u32)
                .map(|type_rid| (type_rid, self.types.string_slots(type_rid).to_vec()));
            heap.register_string_layouts(key, layouts);
        }
    }

    /// Create a JIT for `zm`: determine eligible methods and declare their
    /// Cranelift functions, without compiling any bodies yet. Bodies are
    /// defined on demand by [`Jit::ensure_compiled`] (lazy tiering) or all at
    /// once by [`Jit::compile`].
    pub fn new(zm: &Module) -> Result<Self, JitError> {
        Self::new_impl(zm, None, &HashSet::new())
    }

    /// Like [`Jit::new`], but wires a JIT→interpreter call bridge: `bridge_fn` is
    /// the address of the host `zun_jit_call_interp(rid, args_ptr, argc) -> u64`
    /// (provided by the VM, which owns the interpreter). Eligibility is relaxed
    /// so a method calling an ineligible, non-throwing method stays compiled and
    /// that call is bridged. The caller must install the VM-side execution
    /// context before running bridged code.
    ///
    /// # Safety
    /// `bridge_fn` must be a valid `extern "C"` function pointer with the bridge
    /// signature, valid for as long as compiled code can run.
    pub unsafe fn new_bridged(zm: &Module, bridge: BridgeConfig) -> Result<Self, JitError> {
        Self::new_impl(zm, Some(bridge), &HashSet::new())
    }

    /// [`Jit::new_bridged`] with `tier0_only` methods held out of whole-method
    /// Tier 1 (they stay on the interpreter), while their hot loops remain
    /// eligible for OSR, which never consults the whole-method set.
    ///
    /// # Safety
    /// See [`Jit::new_bridged`].
    pub unsafe fn new_bridged_excluding(
        zm: &Module,
        bridge: BridgeConfig,
        tier0_only: &HashSet<u32>,
    ) -> Result<Self, JitError> {
        Self::new_impl(zm, Some(bridge), tier0_only)
    }

    /// Compile every eligible method eagerly with a bridge wired (see
    /// [`Jit::new_bridged`] and [`Jit::compile`]).
    ///
    /// # Safety
    /// See [`Jit::new_bridged`].
    pub unsafe fn compile_with_bridge(zm: &Module, bridge: BridgeConfig) -> Result<Self, JitError> {
        unsafe { Self::compile_with_bridge_excluding(zm, bridge, &HashSet::new()) }
    }

    /// [`Jit::compile_with_bridge`] with `tier0_only` methods held on the
    /// interpreter (see [`Jit::new_bridged_excluding`]): their callers bridge to them.
    ///
    /// # Safety
    /// See [`Jit::new_bridged`].
    pub unsafe fn compile_with_bridge_excluding(
        zm: &Module,
        bridge: BridgeConfig,
        tier0_only: &HashSet<u32>,
    ) -> Result<Self, JitError> {
        let mut jit = unsafe { Self::new_bridged_excluding(zm, bridge, tier0_only)? };
        let all: Vec<u32> = jit.eligible.iter().copied().collect();
        for rid in all {
            jit.ensure_compiled(zm, rid)?;
        }
        Ok(jit)
    }

    fn new_impl(
        zm: &Module,
        bridge: Option<BridgeConfig>,
        tier0_only: &HashSet<u32>,
    ) -> Result<Self, JitError> {
        let bridge_fn = bridge.as_ref().map(|b| b.call_interp);
        let bridge_pending_addr = bridge.as_ref().map(|b| b.pending_slot_addr).unwrap_or(0);
        let mut flags = settings::builder();
        // Optimize for speed; the e-graph optimizer is on by default in this
        // Cranelift version, so there is no flag to set for it.
        flags.set("opt_level", "speed").unwrap();
        // Keep a stable frame chain so a future GC safepoint can capture the
        // JIT frame pointer and return address alongside its stack map.
        flags.set("preserve_frame_pointers", "true").unwrap();
        let isa = cranelift_native::builder()
            .map_err(|e| JitError::UnsupportedHost(e.to_string()))?
            .finish(settings::Flags::new(flags))
            .map_err(|e| JitError::UnsupportedHost(e.to_string()))?;

        let mut builder = JITBuilder::with_isa(isa, cranelift_module::default_libcall_names());
        // Make the runtime allocator callable from native `newobj`.
        builder.symbol("zun_rt_alloc", zun_gc::zun_rt_alloc as *const u8);
        // Every host helper the master opcode table names, registered from the
        // table itself: a new `host_helper` row needs no second list here.
        for &op in zun_il::Opcode::ALL {
            if let Some(helper) = op.host_helper() {
                builder.symbol(helper.symbol, host_thunk_address(helper.symbol));
            }
        }
        builder.symbol("zun_jit_array_length", zun_jit_array_length as *const u8);
        builder.symbol("zun_jit_load_any_field", zun_jit_load_any_field as *const u8);
        builder.symbol("zun_jit_store_any_field", zun_jit_store_any_field as *const u8);
        builder.symbol("zun_jit_any_to_number", zun_jit_any_to_number as *const u8);
        builder.symbol("zun_jit_string_length", zun_jit_string_length as *const u8);
        builder.symbol(
            "zun_jit_any_object_truthy",
            zun_jit_any_object_truthy as *const u8,
        );
        builder.symbol("zun_jit_array_push_any", zun_jit_array_push_any as *const u8);
        builder.symbol(
            "zun_jit_string_literal",
            zun_jit_string_literal as *const u8,
        );
        builder.symbol(
            "zun_jit_string_contains",
            zun_jit_string_contains as *const u8,
        );
        builder.symbol(
            "zun_jit_string_char_code_at",
            zun_jit_string_char_code_at as *const u8,
        );
        builder.symbol(
            "zun_jit_string_char_code_at_num",
            zun_jit_string_char_code_at_num as *const u8,
        );
        builder.symbol(
            "zun_jit_string_starts_with",
            zun_jit_string_starts_with as *const u8,
        );
        builder.symbol(
            "zun_jit_string_ends_with",
            zun_jit_string_ends_with as *const u8,
        );
        builder.symbol(
            "zun_jit_string_index_of",
            zun_jit_string_index_of as *const u8,
        );
        builder.symbol(
            "zun_jit_string_last_index_of",
            zun_jit_string_last_index_of as *const u8,
        );
        builder.symbol("zun_jit_string_count", zun_jit_string_count as *const u8);
        builder.symbol(
            "zun_jit_string_compare",
            zun_jit_string_compare as *const u8,
        );
        builder.symbol("zun_jit_string_equals", zun_jit_string_equals as *const u8);
        builder.symbol("zun_jit_string_concat", zun_jit_string_concat as *const u8);
        builder.symbol(
            "zun_jit_string_substring",
            zun_jit_string_substring as *const u8,
        );
        builder.symbol("zun_jit_string_trim", zun_jit_string_trim as *const u8);
        builder.symbol(
            "zun_jit_string_trim_start",
            zun_jit_string_trim_start as *const u8,
        );
        builder.symbol(
            "zun_jit_string_trim_end",
            zun_jit_string_trim_end as *const u8,
        );
        builder.symbol(
            "zun_jit_string_to_lower_case",
            zun_jit_string_to_lower_case as *const u8,
        );
        builder.symbol(
            "zun_jit_string_to_upper_case",
            zun_jit_string_to_upper_case as *const u8,
        );
        builder.symbol(
            "zun_jit_string_reverse",
            zun_jit_string_reverse as *const u8,
        );
        builder.symbol(
            "zun_jit_string_pad_start",
            zun_jit_string_pad_start as *const u8,
        );
        builder.symbol(
            "zun_jit_string_pad_end",
            zun_jit_string_pad_end as *const u8,
        );
        builder.symbol(
            "zun_jit_string_replace",
            zun_jit_string_replace as *const u8,
        );
        builder.symbol("zun_jit_string_to_int", zun_jit_string_to_int as *const u8);
        builder.symbol(
            "zun_jit_string_to_float",
            zun_jit_string_to_float as *const u8,
        );
        builder.symbol(
            "zun_jit_string_to_boolean",
            zun_jit_string_to_boolean as *const u8,
        );
        builder.symbol("zun_jit_buffer_length", zun_jit_buffer_length as *const u8);
        builder.symbol(
            "zun_jit_data_view_length",
            zun_jit_data_view_length as *const u8,
        );
        builder.symbol(
            "zun_jit_typed_array_length",
            zun_jit_typed_array_length as *const u8,
        );
        builder.symbol(
            "zun_jit_data_view_byte_length",
            zun_jit_data_view_byte_length as *const u8,
        );
        builder.symbol(
            "zun_jit_typed_array_byte_length",
            zun_jit_typed_array_byte_length as *const u8,
        );
        builder.symbol("zun_jit_buffer_get_u8", zun_jit_buffer_get_u8 as *const u8);
        builder.symbol(
            "zun_jit_buffer_read_u32",
            zun_jit_buffer_read_u32 as *const u8,
        );
        builder.symbol(
            "zun_jit_buffer_read_f64",
            zun_jit_buffer_read_f64 as *const u8,
        );
        builder.symbol("zun_jit_buffer_set_u8", zun_jit_buffer_set_u8 as *const u8);
        builder.symbol(
            "zun_jit_buffer_write_u32",
            zun_jit_buffer_write_u32 as *const u8,
        );
        builder.symbol(
            "zun_jit_buffer_write_f64",
            zun_jit_buffer_write_f64 as *const u8,
        );
        builder.symbol(
            "zun_jit_data_view_get_u32",
            zun_jit_data_view_get_u32 as *const u8,
        );
        builder.symbol(
            "zun_jit_data_view_get_u16",
            zun_jit_data_view_get_u16 as *const u8,
        );
        builder.symbol(
            "zun_jit_data_view_get_f64",
            zun_jit_data_view_get_f64 as *const u8,
        );
        builder.symbol(
            "zun_jit_data_view_set_u32",
            zun_jit_data_view_set_u32 as *const u8,
        );
        builder.symbol(
            "zun_jit_data_view_set_u16",
            zun_jit_data_view_set_u16 as *const u8,
        );
        builder.symbol(
            "zun_jit_data_view_set_f64",
            zun_jit_data_view_set_f64 as *const u8,
        );
        builder.symbol(
            "zun_jit_data_view_get_i8",
            zun_jit_data_view_get_i8 as *const u8,
        );
        builder.symbol(
            "zun_jit_data_view_get_u8",
            zun_jit_data_view_get_u8 as *const u8,
        );
        builder.symbol(
            "zun_jit_data_view_get_i16",
            zun_jit_data_view_get_i16 as *const u8,
        );
        builder.symbol(
            "zun_jit_data_view_get_i32",
            zun_jit_data_view_get_i32 as *const u8,
        );
        builder.symbol(
            "zun_jit_data_view_get_f32",
            zun_jit_data_view_get_f32 as *const u8,
        );
        builder.symbol(
            "zun_jit_data_view_set_i8",
            zun_jit_data_view_set_i8 as *const u8,
        );
        builder.symbol(
            "zun_jit_data_view_set_u8",
            zun_jit_data_view_set_u8 as *const u8,
        );
        builder.symbol(
            "zun_jit_data_view_set_i16",
            zun_jit_data_view_set_i16 as *const u8,
        );
        builder.symbol(
            "zun_jit_data_view_set_i32",
            zun_jit_data_view_set_i32 as *const u8,
        );
        builder.symbol(
            "zun_jit_data_view_set_f32",
            zun_jit_data_view_set_f32 as *const u8,
        );
        builder.symbol("zun_jit_u8_array_get", zun_jit_u8_array_get as *const u8);
        builder.symbol("zun_jit_u8_array_set", zun_jit_u8_array_set as *const u8);
        builder.symbol("zun_jit_u16_array_get", zun_jit_u16_array_get as *const u8);
        builder.symbol("zun_jit_u16_array_set", zun_jit_u16_array_set as *const u8);
        builder.symbol("zun_jit_u32_array_get", zun_jit_u32_array_get as *const u8);
        builder.symbol("zun_jit_u32_array_set", zun_jit_u32_array_set as *const u8);
        builder.symbol("zun_jit_f64_array_get", zun_jit_f64_array_get as *const u8);
        builder.symbol("zun_jit_f64_array_set", zun_jit_f64_array_set as *const u8);
        builder.symbol("zun_jit_map_size", zun_jit_map_size as *const u8);
        builder.symbol("zun_jit_map_new", zun_jit_map_new as *const u8);
        builder.symbol("zun_jit_map_clear", zun_jit_map_clear as *const u8);
        builder.symbol("zun_jit_map_values", zun_jit_map_values as *const u8);
        builder.symbol("zun_jit_map_keys", zun_jit_map_keys as *const u8);
        builder.symbol("zun_jit_map_entries", zun_jit_map_entries as *const u8);
        builder.symbol("zun_jit_set_values", zun_jit_set_values as *const u8);
        builder.symbol("zun_jit_set_entries", zun_jit_set_entries as *const u8);
        builder.symbol("zun_jit_set_size", zun_jit_set_size as *const u8);
        builder.symbol("zun_jit_set_new", zun_jit_set_new as *const u8);
        builder.symbol("zun_jit_set_clear", zun_jit_set_clear as *const u8);
        builder.symbol("zun_jit_map_has_f64", zun_jit_map_has_f64 as *const u8);
        builder.symbol("zun_jit_set_has_f64", zun_jit_set_has_f64 as *const u8);
        builder.symbol("zun_jit_set_add_f64", zun_jit_set_add_f64 as *const u8);
        builder.symbol(
            "zun_jit_map_delete_f64",
            zun_jit_map_delete_f64 as *const u8,
        );
        builder.symbol(
            "zun_jit_set_delete_f64",
            zun_jit_set_delete_f64 as *const u8,
        );
        builder.symbol("zun_jit_map_set_f64", zun_jit_map_set_f64 as *const u8);
        builder.symbol(
            "zun_jit_map_get_f64_or",
            zun_jit_map_get_f64_or as *const u8,
        );
        builder.symbol("zun_jit_map_get_any", zun_jit_map_get_any as *const u8);
        builder.symbol(
            "zun_jit_array_iterator_new",
            zun_jit_array_iterator_new as *const u8,
        );
        builder.symbol(
            "zun_jit_array_iterator_done",
            zun_jit_array_iterator_done as *const u8,
        );
        builder.symbol(
            "zun_jit_array_iterator_next",
            zun_jit_array_iterator_next as *const u8,
        );
        builder.symbol("zun_jit_map_has_i64", zun_jit_map_has_i64 as *const u8);
        builder.symbol("zun_jit_map_has_i32", zun_jit_map_has_i32 as *const u8);
        builder.symbol("zun_jit_set_has_i64", zun_jit_set_has_i64 as *const u8);
        builder.symbol("zun_jit_set_has_i32", zun_jit_set_has_i32 as *const u8);
        builder.symbol("zun_jit_set_add_i64", zun_jit_set_add_i64 as *const u8);
        builder.symbol("zun_jit_set_add_i32", zun_jit_set_add_i32 as *const u8);
        builder.symbol(
            "zun_jit_map_delete_i32",
            zun_jit_map_delete_i32 as *const u8,
        );
        builder.symbol(
            "zun_jit_set_delete_i32",
            zun_jit_set_delete_i32 as *const u8,
        );
        builder.symbol(
            "zun_jit_map_delete_i64",
            zun_jit_map_delete_i64 as *const u8,
        );
        builder.symbol(
            "zun_jit_set_delete_i64",
            zun_jit_set_delete_i64 as *const u8,
        );
        builder.symbol("zun_jit_map_set_i64", zun_jit_map_set_i64 as *const u8);
        builder.symbol(
            "zun_jit_map_get_i64_or",
            zun_jit_map_get_i64_or as *const u8,
        );
        builder.symbol(
            "zun_jit_map_get_i32_or",
            zun_jit_map_get_i32_or as *const u8,
        );
        builder.symbol("zun_jit_map_set_i32", zun_jit_map_set_i32 as *const u8);
        builder.symbol("zun_jit_array_new", zun_jit_array_new as *const u8);
        builder.symbol("zun_jit_osr_poll", zun_jit_osr_poll as *const u8);
        builder.symbol(
            "zun_jit_poll_flag",
            std::ptr::addr_of!(ZUN_JIT_POLL_FLAG) as *const u8,
        );
        builder.symbol(
            "zun_jit_poll_hits",
            std::ptr::addr_of!(crate::thunks::POLL_HITS) as *const u8,
        );
        builder.symbol(
            "zun_jit_array_load_f64",
            zun_jit_array_load_f64 as *const u8,
        );
        builder.symbol(
            "zun_jit_array_load_u64",
            zun_jit_array_load_u64 as *const u8,
        );
        builder.symbol(
            "zun_jit_array_load_i32",
            zun_jit_array_load_i32 as *const u8,
        );
        builder.symbol(
            "zun_jit_array_load_bool",
            zun_jit_array_load_bool as *const u8,
        );
        builder.symbol(
            "zun_jit_array_load_object",
            zun_jit_array_load_object as *const u8,
        );
        builder.symbol(
            "zun_jit_array_store_f64",
            zun_jit_array_store_f64 as *const u8,
        );
        builder.symbol(
            "zun_jit_array_store_u64",
            zun_jit_array_store_u64 as *const u8,
        );
        builder.symbol(
            "zun_jit_array_store_i32",
            zun_jit_array_store_i32 as *const u8,
        );
        builder.symbol(
            "zun_jit_array_store_bool",
            zun_jit_array_store_bool as *const u8,
        );
        builder.symbol(
            "zun_jit_array_store_object",
            zun_jit_array_store_object as *const u8,
        );
        builder.symbol("zun_jit_store_ref", zun_jit_store_ref as *const u8);
        builder.symbol("zun_jit_array_pop_f64", zun_jit_array_pop_f64 as *const u8);
        builder.symbol(
            "zun_jit_array_push_f64",
            zun_jit_array_push_f64 as *const u8,
        );
        builder.symbol("zun_jit_array_pop_u64", zun_jit_array_pop_u64 as *const u8);
        builder.symbol("zun_jit_array_pop_i32", zun_jit_array_pop_i32 as *const u8);
        builder.symbol(
            "zun_jit_array_push_u64",
            zun_jit_array_push_u64 as *const u8,
        );
        builder.symbol(
            "zun_jit_array_push_i32",
            zun_jit_array_push_i32 as *const u8,
        );
        builder.symbol(
            "zun_jit_array_pop_bool",
            zun_jit_array_pop_bool as *const u8,
        );
        builder.symbol(
            "zun_jit_array_push_bool",
            zun_jit_array_push_bool as *const u8,
        );
        builder.symbol(
            "zun_jit_array_pop_object",
            zun_jit_array_pop_object as *const u8,
        );
        builder.symbol(
            "zun_jit_array_push_object",
            zun_jit_array_push_object as *const u8,
        );
        builder.symbol(
            "zun_jit_array_load_any",
            zun_jit_array_load_any as *const u8,
        );
        builder.symbol(
            "zun_jit_typed_array_get_any",
            zun_jit_typed_array_get_any as *const u8,
        );
        builder.symbol(
            "zun_jit_array_store_any",
            zun_jit_array_store_any as *const u8,
        );
        builder.symbol("zun_jit_date_year", zun_jit_date_year as *const u8);
        builder.symbol("zun_jit_date_is_valid", zun_jit_date_is_valid as *const u8);
        builder.symbol("zun_jit_date_month", zun_jit_date_month as *const u8);
        builder.symbol("zun_jit_date_day", zun_jit_date_day as *const u8);
        builder.symbol("zun_jit_date_hour", zun_jit_date_hour as *const u8);
        builder.symbol("zun_jit_date_minute", zun_jit_date_minute as *const u8);
        builder.symbol("zun_jit_date_second", zun_jit_date_second as *const u8);
        builder.symbol(
            "zun_jit_date_millisecond",
            zun_jit_date_millisecond as *const u8,
        );
        builder.symbol("zun_jit_date_weekday", zun_jit_date_weekday as *const u8);
        builder.symbol(
            "zun_jit_date_day_of_year",
            zun_jit_date_day_of_year as *const u8,
        );
        builder.symbol("zun_jit_math_abs", zun_jit_math_abs as *const u8);
        builder.symbol("zun_jit_math_sqrt", zun_jit_math_sqrt as *const u8);
        builder.symbol("zun_jit_math_cbrt", zun_jit_math_cbrt as *const u8);
        builder.symbol("zun_jit_math_sign", zun_jit_math_sign as *const u8);
        builder.symbol("zun_jit_math_floor", zun_jit_math_floor as *const u8);
        builder.symbol("zun_jit_math_ceil", zun_jit_math_ceil as *const u8);
        builder.symbol("zun_jit_math_round", zun_jit_math_round as *const u8);
        builder.symbol("zun_jit_math_trunc", zun_jit_math_trunc as *const u8);
        builder.symbol("zun_jit_math_sin", zun_jit_math_sin as *const u8);
        builder.symbol("zun_jit_math_cos", zun_jit_math_cos as *const u8);
        builder.symbol("zun_jit_math_exp", zun_jit_math_exp as *const u8);
        builder.symbol("zun_jit_math_log", zun_jit_math_log as *const u8);
        builder.symbol("zun_jit_math_log10", zun_jit_math_log10 as *const u8);
        builder.symbol("zun_jit_math_log2", zun_jit_math_log2 as *const u8);
        builder.symbol("zun_jit_math_expm1", zun_jit_math_expm1 as *const u8);
        builder.symbol("zun_jit_math_log1p", zun_jit_math_log1p as *const u8);
        builder.symbol("zun_jit_math_sinh", zun_jit_math_sinh as *const u8);
        builder.symbol("zun_jit_math_cosh", zun_jit_math_cosh as *const u8);
        builder.symbol("zun_jit_math_tanh", zun_jit_math_tanh as *const u8);
        builder.symbol("zun_jit_math_asinh", zun_jit_math_asinh as *const u8);
        builder.symbol("zun_jit_math_acosh", zun_jit_math_acosh as *const u8);
        builder.symbol("zun_jit_math_atanh", zun_jit_math_atanh as *const u8);
        builder.symbol("zun_jit_math_tan", zun_jit_math_tan as *const u8);
        builder.symbol("zun_jit_math_min", zun_jit_math_min as *const u8);
        builder.symbol("zun_jit_math_max", zun_jit_math_max as *const u8);
        builder.symbol("zun_jit_math_pow", zun_jit_math_pow as *const u8);
        builder.symbol("zun_jit_math_atan2", zun_jit_math_atan2 as *const u8);
        builder.symbol("zun_jit_math_hypot", zun_jit_math_hypot as *const u8);
        builder.symbol("zun_jit_math_random", zun_jit_math_random as *const u8);
        builder.symbol("zun_jit_math_fmod", zun_jit_math_fmod as *const u8);
        builder.symbol("zun_jit_static_get", zun_jit_static_get as *const u8);
        builder.symbol("zun_jit_static_set", zun_jit_static_set as *const u8);
        builder.symbol(
            "zun_jit_number_is_finite",
            zun_jit_number_is_finite as *const u8,
        );
        builder.symbol("zun_jit_number_is_nan", zun_jit_number_is_nan as *const u8);
        builder.symbol(
            "zun_jit_number_is_negative_zero",
            zun_jit_number_is_negative_zero as *const u8,
        );
        builder.symbol(
            "zun_jit_number_is_safe_integer",
            zun_jit_number_is_safe_integer as *const u8,
        );
        if let Some(ref bridge) = bridge {
            builder.symbol("zun_jit_call_interp", bridge.call_interp);
            builder.symbol("zun_jit_call_indirect", bridge.call_indirect);
            builder.symbol("zun_jit_call_virtual", bridge.call_virtual);
            builder.symbol("zun_jit_route_pending", bridge.route_pending);
            builder.symbol("zun_jit_null_deref", bridge.null_deref);
            builder.symbol("zun_jit_dyn_access", bridge.dyn_access);
            builder.symbol("zun_jit_cast_class", bridge.cast_class);
            builder.symbol("zun_jit_call_builtin", bridge.call_builtin);
            builder.symbol("zun_jit_foreign_access", bridge.foreign_access);
        }
        let module = JITModule::new(builder);

        let mut literal_storage = Vec::new();
        let mut string_offset = 0usize;
        while string_offset < zm.strings.as_bytes().len() {
            let value = zm
                .strings
                .get(zun_metadata::StringIndex(string_offset as u32));
            literal_storage.push(value.as_bytes().to_vec().into_boxed_slice());
            string_offset = zm.strings.next_offset(string_offset);
        }
        let mut literal_ptrs = vec![0u64; zm.strings.as_bytes().len()];
        let mut string_offset = 0usize;
        let mut storage_index = 0usize;
        while string_offset < zm.strings.as_bytes().len() {
            literal_ptrs[string_offset] = literal_storage[storage_index].as_ptr() as u64;
            let _value = zm
                .strings
                .get(zun_metadata::StringIndex(string_offset as u32));
            string_offset = zm.strings.next_offset(string_offset);
            storage_index += 1;
        }
        let literal_ptrs = literal_ptrs.into_boxed_slice();
        let eligible = if bridge_fn.is_some() {
            eligible_methods_bridged_excluding(zm, true, tier0_only)
        } else {
            eligible_methods_with_literals(zm, true)
        };
        let types =
            zun_types::TypeSystem::from_module(zm).map_err(|e| JitError::Module(e.to_string()))?;
        // Every type's table has the same shape: `slots` code pointers (0 until the
        // method is defined), then `slots` method rids (the implementation each slot
        // resolves to, 0 for none). A call site that loads a null code pointer reads
        // the rid next to it and has the interpreter run that method. The tables are
        // padded to the module-wide slot count so a receiver whose own vtable is
        // shorter still reads a null entry instead of the next table's memory.
        let slots = types.virtual_slot_count();
        let depths = (1..=types.len() as u32)
            .map(|type_rid| translate::lineage(zm, type_rid).len())
            .max()
            .unwrap_or(0);
        let virtual_tables: Vec<Box<[u64]>> = (1..=types.len() as u32)
            .map(|type_rid| {
                // After the slots, the class's ancestors from the root down, itself
                // last: an instance of `C` is one whose table holds `C` at the depth
                // of `C` (see `translate/layout.rs`).
                let mut table = vec![0u64; slots * 2 + depths];
                let lineage = translate::lineage(zm, type_rid);
                for (entry, &ancestor) in table[slots * 2..].iter_mut().zip(&lineage) {
                    *entry = u64::from(ancestor);
                }
                if let Some(ty) = types.get(type_rid) {
                    for (slot, &rid) in ty.vtable.iter().enumerate().take(slots) {
                        table[slots + slot] = u64::from(rid);
                    }
                }
                table.into_boxed_slice()
            })
            .collect();
        let mut virtual_table_ptrs = vec![0u64; types.len() + 1];
        for (index, table) in virtual_tables.iter().enumerate() {
            virtual_table_ptrs[index + 1] = table.as_ptr() as usize as u64;
        }

        // Declare every eligible function and shim up front (signatures only) so
        // calls can reference any of them; bodies are defined later, eagerly by
        // `compile` or lazily by `ensure_compiled`.
        let mut jit = Self {
            module,
            func_ids: HashMap::new(),
            shim_ids: HashMap::new(),
            eligible: eligible.clone(),
            callees: HashMap::new(),
            defined: HashSet::new(),
            failed: HashSet::new(),
            failure_details: HashMap::new(),
            attempts: HashMap::new(),
            sigs: HashMap::new(),
            fast_entries: Vec::new(),
            ctx: cranelift_codegen::Context::new(),
            fb_ctx: FunctionBuilderContext::new(),
            types,
            virtual_tables,
            virtual_table_ptrs: virtual_table_ptrs.into_boxed_slice(),
            _literal_storage: literal_storage,
            literal_ptrs,
            stack_maps: HashMap::new(),
            code_sizes: HashMap::new(),
            entry_code_sizes: HashMap::new(),
            stack_map_registry: zun_gc::StackMapRegistry::new(),
            bridge_enabled: bridge_fn.is_some(),
            bridge_pending_addr,
            statics_cell_addr: zun_gc::static_table_cell_addr(),
            osr_entries: Vec::new(),
        };

        let mut methods_by_name: HashMap<_, Vec<u32>> = HashMap::new();
        for (index, method) in zm.tables.method_defs.iter().enumerate() {
            methods_by_name
                .entry(method.name)
                .or_default()
                .push(index as u32 + 1);
        }

        for &rid in &eligible {
            let body = read_body(
                &zm.code,
                zm.tables.method_defs[rid as usize - 1].body_offset,
            )
            .map_err(|e| JitError::Compile {
                method_rid: rid,
                detail: e.to_string(),
            })?;
            let sig = body_signature(&body);
            let fid = jit
                .module
                .declare_function(&format!("m{rid}"), Linkage::Local, &sig)
                .map_err(|e| JitError::Module(e.to_string()))?;
            jit.func_ids.insert(rid, fid);

            let param_kinds: Vec<JitKind> = body.local_kinds[..body.param_count as usize]
                .iter()
                .map(|&b| JitKind::from_byte(b))
                .collect();
            jit.sigs.insert(
                rid,
                Sig {
                    param_kinds,
                    returns: body
                        .returns_value
                        .then(|| JitKind::from_byte(body.return_kind)),
                },
            );
            let instrs = zun_il::decode_all(body.code).map_err(|e| JitError::Compile {
                method_rid: rid,
                detail: e.to_string(),
            })?;
            let mut callees = Vec::new();
            for instr in instrs.iter().filter(|i| {
                matches!(
                    i.opcode,
                    zun_il::Opcode::Call | zun_il::Opcode::CallVirt | zun_il::Opcode::CallIndirect
                )
            }) {
                let zun_il::Operand::Token(token) = instr.operand else {
                    continue;
                };
                if instr.opcode == zun_il::Opcode::CallIndirect {
                    // A concrete `call.indirect` is a native call to its callee when
                    // the callee is compiled and the lowering takes it
                    // (`translate::native_indirect`), so the callee is defined first.
                    // The edge exists exactly under the lowering's own conditions.
                    if translate::native_indirect_enabled()
                        && bridge_fn.is_some()
                        && token.rid() != 0
                        && eligible.contains(&token.rid())
                    {
                        let callee_body = read_body(
                            &zm.code,
                            zm.tables.method_defs[token.rid() as usize - 1].body_offset,
                        )
                        .map_err(|e| JitError::Compile {
                            method_rid: rid,
                            detail: e.to_string(),
                        })?;
                        if translate::native_indirect_callee_ok(zm, token.rid(), &callee_body) {
                            callees.push(token.rid());
                        }
                    }
                    continue;
                }
                if instr.opcode == zun_il::Opcode::CallVirt {
                    let name = zm.tables.method_defs[token.rid() as usize - 1].name;
                    callees.extend(
                        methods_by_name
                            .get(&name)
                            .into_iter()
                            .flatten()
                            .copied()
                            .filter(|rid| eligible.contains(rid)),
                    );
                } else if eligible.contains(&token.rid()) {
                    callees.push(token.rid());
                }
            }
            jit.callees.insert(rid, callees);
        }
        Ok(jit)
    }

    /// Eagerly compile every eligible method. Used where all compiled code is
    /// wanted up front (e.g. equivalence tests).
    pub fn compile(zm: &Module) -> Result<Self, JitError> {
        let mut jit = Self::new(zm)?;
        let all: Vec<u32> = jit.eligible.iter().copied().collect();
        for rid in all {
            jit.ensure_compiled(zm, rid)?;
        }
        Ok(jit)
    }

    /// Ensure `rid` and every eligible method reachable from it are defined and
    /// finalized, so calling `rid` cannot jump into an undefined function.
    /// Returns whether `rid` is JIT-executable (i.e. eligible).
    pub fn ensure_compiled(&mut self, zm: &Module, rid: u32) -> Result<bool, JitError> {
        if !self.eligible.contains(&rid) {
            return Ok(false);
        }
        if self.defined.contains(&rid) {
            return Ok(true);
        }
        // A prior translation failure (of this method or one of its eligible
        // callees) is cached: fall back to the interpreter without re-attempting
        // the compile. This is the fix for the per-backedge recompile storm (D5).
        if self.failed.contains(&rid) {
            return Ok(false);
        }
        // Collect the transitive eligible-callee closure that still needs
        // defining, then define and finalize it as one batch. The batch is in
        // post-order (a callee ahead of its callers), so when a member fails to
        // translate, everything defined before it is complete: its callees were
        // defined earlier still.
        let mut batch = Vec::new();
        let mut seen = HashSet::from([rid]);
        let mut path: Vec<(u32, usize)> = vec![(rid, 0)];
        while let Some(&(m, next)) = path.last() {
            if let Some(&callee) = self.callees[&m].get(next) {
                path.last_mut().expect("non-empty").1 += 1;
                if !self.defined.contains(&callee) && seen.insert(callee) {
                    path.push((callee, 0));
                }
            } else {
                batch.push(m);
                path.pop();
            }
        }
        let mut done: Vec<u32> = Vec::new();
        for &m in &batch {
            if let Err(error) = self.define_method(zm, m) {
                // Cache the failure for the whole requested closure so neither
                // the failing member `m` nor the entry `rid` is retried; both
                // stay on the interpreter from here on.
                let why = match &error {
                    JitError::Compile { detail, .. } => detail.clone(),
                    other => format!("{other:?}"),
                };
                self.failure_details.entry(m).or_insert(why.clone());
                self.failure_details.entry(rid).or_insert(why);
                self.failed.insert(m);
                self.failed.insert(rid);
                // A failed method has no entry record, whatever an earlier
                // refresh may have left (it cannot have one: `defined` and
                // `failed` are disjoint; this keeps that true if it ever isn't).
                for failed in [m, rid] {
                    if let Some(slot) = self.fast_entries.get_mut(failed as usize) {
                        *slot = None;
                    }
                }
                // The members defined before the failure stay defined in the
                // module and cannot be undefined. Finalize them now when they are
                // complete, and remember them: left pending they would be defined
                // a second time by the next batch that reaches them, and a later
                // finalize would trip over any callee that never got defined.
                let complete = done.iter().all(|d| {
                    self.callees[d]
                        .iter()
                        .all(|c| self.defined.contains(c) || done.contains(c))
                });
                if complete && !done.is_empty() && self.module.finalize_definitions().is_ok() {
                    self.defined.extend(done.iter().copied());
                    self.refresh_stack_map_pcs();
                    self.refresh_virtual_table();
                }
                return Err(error);
            }
            done.push(m);
        }
        self.module
            .finalize_definitions()
            .map_err(|e| JitError::Module(e.to_string()))?;
        for m in batch {
            self.defined.insert(m);
        }
        self.refresh_stack_map_pcs();
        self.refresh_virtual_table();
        Ok(true)
    }

    /// Translate and define one method body and its shim (no finalize).
    fn define_method(&mut self, zm: &Module, rid: u32) -> Result<(), JitError> {
        *self.attempts.entry(rid).or_insert(0) += 1;
        let body = read_body(
            &zm.code,
            zm.tables.method_defs[rid as usize - 1].body_offset,
        )
        .map_err(|e| JitError::Compile {
            method_rid: rid,
            detail: e.to_string(),
        })?;
        self.ctx.func.signature = body_signature(&body);
        if let Err(detail) = translate::translate_body(
            &mut self.module,
            zm,
            &mut self.ctx,
            &mut self.fb_ctx,
            &self.func_ids,
            &self.types,
            self.virtual_table_ptrs.as_ptr(),
            self.literal_ptrs.as_ptr(),
            core::ptr::null(),
            &body,
            self.bridge_enabled,
            self.bridge_pending_addr,
            self.statics_cell_addr,
            None,
            None,
            rid,
        ) {
            // Translation failed partway, so `FunctionBuilder::finalize` never
            // ran: the builder context is left dirty and `ctx.func` holds a
            // half-built body. Reset both before returning, or the next
            // method's `FunctionBuilder::new` panics on `func_ctx.is_empty()`
            // and `define_function` would see stale IR. The method simply stays
            // on the interpreter (the tiering fallback).
            self.fb_ctx = FunctionBuilderContext::new();
            self.module.clear_context(&mut self.ctx);
            return Err(JitError::Compile {
                method_rid: rid,
                detail,
            });
        }
        // `ZUN_JIT_ASM=1` prints the machine code Cranelift settled on, per
        // method. The only way to stop guessing how many instructions a hot
        // loop really costs; off by default, and it costs one `env::var_os`
        // per compiled method.
        let dump_asm = std::env::var_os("ZUN_JIT_ASM").is_some();
        if dump_asm {
            self.ctx.set_disasm(true);
        }
        if let Err(e) = self
            .module
            .define_function(self.func_ids[&rid], &mut self.ctx)
        {
            // A failed definition leaves the half-built function in the context; the
            // next method must not start from it.
            self.fb_ctx = FunctionBuilderContext::new();
            self.module.clear_context(&mut self.ctx);
            return Err(JitError::Compile {
                method_rid: rid,
                detail: format!("{e}: {e:?}"),
            });
        }
        if dump_asm {
            if let Some(text) = self.ctx.compiled_code().and_then(|c| c.vcode.as_deref()) {
                eprintln!("=== ZUN_JIT_ASM method rid {rid} ===\n{text}");
            }
            self.ctx.set_disasm(false);
        }
        let code_size = self
            .ctx
            .compiled_code()
            .map_or(0, |code| code.code_info().total_size);
        self.code_sizes.insert(rid, code_size);
        let maps = self
            .ctx
            .compiled_code()
            .map(|code| {
                code.buffer
                    .user_stack_maps()
                    .iter()
                    .map(|&(code_offset, span, ref stack_map)| StackMapInfo {
                        code_offset,
                        span,
                        pc: 0,
                        reference_slots: stack_map.entries().map(|(_, offset)| offset).collect(),
                    })
                    .collect()
            })
            .unwrap_or_default();
        self.stack_maps.insert(rid, maps);
        self.module.clear_context(&mut self.ctx);

        let sig = self.sigs[&rid].clone();
        let (shim_id, shim_size) = if sig.returns == Some(JitKind::Other) {
            shim::define_any_return_shim(
                &mut self.module,
                &mut self.ctx,
                &mut self.fb_ctx,
                &format!("m{rid}_any_shim"),
                self.func_ids[&rid],
                &sig.param_kinds,
            )
        } else {
            shim::define_shim(
                &mut self.module,
                &mut self.ctx,
                &mut self.fb_ctx,
                &format!("m{rid}_shim"),
                self.func_ids[&rid],
                &sig.param_kinds,
                sig.returns,
            )
        }
        .map_err(|detail| JitError::Compile {
            method_rid: rid,
            detail,
        })?;
        self.shim_ids.insert(rid, shim_id);
        self.entry_code_sizes.insert(rid, shim_size);
        Ok(())
    }

    /// Compile an OSR entry variant of `method_rid` that begins at the loop
    /// header at byte offset `target_pc` (module-JIT epic slice 3, milestone A).
    ///
    /// The result is a native function taking EVERY local of the method (in
    /// local-index order) that jumps straight to the header and then runs the
    /// rest of the body to its own `ret`s ("OSR to method end"). Milestone A
    /// requires the whole method to be JIT-eligible (a conservative superset of
    /// "the body from the patchpoint is eligible"), no `Any` locals/return, and
    /// a stack-empty header; otherwise it returns an error and nothing is
    /// compiled. Compiled entries are cached per `(method, pc)`.
    pub fn ensure_osr_compiled(
        &mut self,
        zm: &Module,
        method_rid: u32,
        target_pc: usize,
    ) -> Result<OsrEntryId, JitError> {
        self.osr_compile(zm, method_rid, target_pc, false)
    }

    /// Compile a return-to-interpreter OSR entry for the loop whose header is at
    /// `target_pc` (module-JIT epic slice 3, milestone B). Only the loop region
    /// is lowered, so an ineligible method tail does not matter; the region
    /// itself must be eligible, have no `ret`/`throw`/handlers and exactly one
    /// exit target, and the method no `Any` locals.
    ///
    /// Exit ABI: the native entry takes every local (like milestone A) plus a
    /// trailing `out_locals: *mut u64`, and returns the IL byte PC to resume at
    /// (the exit target). On exit every local is stored to `out_locals[i]`,
    /// packed as in [`Self::call_osr_packed`]. Call it through
    /// [`Self::call_osr_loop_packed`].
    pub fn ensure_osr_loop_compiled(
        &mut self,
        zm: &Module,
        method_rid: u32,
        target_pc: usize,
    ) -> Result<OsrEntryId, JitError> {
        self.osr_compile(zm, method_rid, target_pc, true)
    }

    /// Make every callee of the loop region `[start, end)` safe to reach from a loop-exit
    /// OSR body: an eligible callee is defined (with its own callees) before the region
    /// is translated, and a virtual callee needs every same-named method defined too,
    /// because the translator dispatches through the vtable and an undefined entry is
    /// null. A direct call to an ineligible method goes through the bridge instead. A
    /// callee that cannot be prepared refuses the region, which then stays interpreted.
    fn prepare_region_callees(
        &mut self,
        zm: &Module,
        method_rid: u32,
        start: usize,
        end: usize,
    ) -> Result<(), JitError> {
        let refuse = |detail: String| JitError::Compile { method_rid, detail };
        let body = read_body(
            &zm.code,
            zm.tables.method_defs[method_rid as usize - 1].body_offset,
        )
        .map_err(|e| refuse(e.to_string()))?;
        let instrs = zun_il::decode_all(body.code).map_err(|e| refuse(e.to_string()))?;
        let mut offset = 0usize;
        for instr in &instrs {
            let next = offset + instr.encoded_len();
            let in_region = offset >= start && offset < end;
            offset = next;
            if in_region && instr.opcode == zun_il::Opcode::CallIndirect {
                // A concrete indirect call the translator lowers as a native call
                // needs its callee defined first, exactly as a direct call does.
                let zun_il::Operand::Token(token) = instr.operand else {
                    continue;
                };
                let callee_rid = token.rid();
                if translate::native_indirect_enabled()
                    && self.bridge_enabled
                    && callee_rid != 0
                    && self.eligible.contains(&callee_rid)
                {
                    let callee_body = read_body(
                        &zm.code,
                        zm.tables.method_defs[callee_rid as usize - 1].body_offset,
                    )
                    .map_err(|e| refuse(e.to_string()))?;
                    if translate::native_indirect_callee_ok(zm, callee_rid, &callee_body)
                        && !self.ensure_compiled(zm, callee_rid)?
                    {
                        return Err(refuse("a callee of the loop did not compile".into()));
                    }
                }
                continue;
            }
            if !in_region || !matches!(instr.opcode, zun_il::Opcode::Call | zun_il::Opcode::CallVirt)
            {
                continue;
            }
            let zun_il::Operand::Token(token) = instr.operand else {
                continue;
            };
            let rid = token.rid();
            let Some(callee) = zm.tables.method_defs.get(rid as usize - 1) else {
                return Err(refuse("call to an unknown method".into()));
            };
            if instr.opcode == zun_il::Opcode::Call {
                if self.eligible.contains(&rid) {
                    if !self.ensure_compiled(zm, rid)? {
                        return Err(refuse("a callee of the loop did not compile".into()));
                    }
                } else if !self.bridge_enabled || callee.body_offset == u32::MAX {
                    return Err(refuse("a callee of the loop cannot be bridged".into()));
                }
                continue;
            }
            // A `String` method is lowered inline, not through the vtable.
            let owner_is_string = zm.tables.type_defs.iter().any(|ty| {
                zm.strings.get(ty.name) == "String" && (ty.method_start..ty.method_end).contains(&rid)
            });
            if owner_is_string {
                continue;
            }
            let name = callee.name;
            let targets: Vec<u32> = zm
                .tables
                .method_defs
                .iter()
                .enumerate()
                .filter(|(_, m)| m.name == name && m.body_offset != u32::MAX)
                .map(|(index, _)| index as u32 + 1)
                .collect();
            for target in targets {
                if self.eligible.contains(&target) {
                    if !self.ensure_compiled(zm, target)? {
                        return Err(refuse(
                            "a virtual callee of the loop has an implementation that did not compile"
                                .into(),
                        ));
                    }
                } else if !self.bridge_enabled {
                    // Without a bridge an undefined slot would be null and called.
                    return Err(refuse(
                        "a virtual callee of the loop has an implementation that is not compiled"
                            .into(),
                    ));
                }
                // With a bridge an ineligible implementation keeps a null slot, and the
                // call site dispatches it through the interpreter (as eligibility assumes).
            }
            // The static callee needs no more than its same-named siblings: with a
            // bridge its slot may stay null too, and the call site dispatches a null
            // slot through the interpreter. What it does have to be is marshalable by
            // the packed-value ABI, because its signature is the one that cold path
            // marshals. This mirrors `CalleeKind::VirtualStatic` in
            // `eligible::analyze`, which the whole-method rule was relaxed to in
            // `66df8fca` while this OSR path was left requiring a compiled callee.
            //
            // Without a bridge the refusal stands, and the loop above has already
            // issued it: a null slot is only safe where there is a cold path to take.
            if self.bridge_enabled && !eligible::bridge_marshalable(zm, rid) {
                return Err(refuse(
                    "the static callee of a virtual call in the loop cannot be bridged".into(),
                ));
            }
        }
        Ok(())
    }

    fn osr_compile(
        &mut self,
        zm: &Module,
        method_rid: u32,
        target_pc: usize,
        loop_exit: bool,
    ) -> Result<OsrEntryId, JitError> {
        if let Some(index) = self.osr_entries.iter().position(|e| {
            e.method_rid == method_rid && e.target_pc == target_pc && e.loop_exit == loop_exit
        }) {
            return Ok(OsrEntryId(index));
        }
        let region = if loop_exit {
            let (start, end) = eligible::loop_region(zm, method_rid, target_pc).ok_or_else(|| {
                JitError::Compile {
                    method_rid,
                    detail: "no loop region at the OSR patchpoint".into(),
                }
            })?;
            if !eligible::loop_region_eligible(zm, method_rid, target_pc) {
                return Err(JitError::Ineligible(method_rid));
            }
            self.prepare_region_callees(zm, method_rid, start, end)?;
            Some((start, end))
        } else {
            if !self.ensure_compiled(zm, method_rid)? {
                return Err(JitError::Ineligible(method_rid));
            }
            None
        };
        let region_end = region.map(|(_, end)| end);
        let body = read_body(
            &zm.code,
            zm.tables.method_defs[method_rid as usize - 1].body_offset,
        )
        .map_err(|e| JitError::Compile {
            method_rid,
            detail: e.to_string(),
        })?;
        let local_kinds: Vec<JitKind> = body
            .local_kinds
            .iter()
            .map(|&b| JitKind::from_byte(b))
            .collect();
        // Which locals the region itself touches. Read from the decoded body over
        // the region's own byte range; the entry gate needs it to decide whether a
        // slot whose representation disagrees with the signature is observable.
        let region_locals = match region {
            Some((start, end)) => {
                eligible::region_local_use(body.code, start, end, local_kinds.len())
            }
            None => eligible::RegionLocalUse::default(),
        };
        // An `any` local is two words (tag, payload) in the entry signature and in the
        // packed local buffers. A run-to-the-end entry cannot return one (its shim
        // returns one word); a loop-exit entry returns the resume PC instead.
        if !loop_exit
            && body.returns_value
            && JitKind::from_byte(body.return_kind) == JitKind::Other
        {
            return Err(JitError::Compile {
                method_rid,
                detail: "OSR run-to-end entry does not support an Any result".into(),
            });
        }
        let mut signature = body_signature(&body);
        signature.params.clear();
        for &kind in &local_kinds {
            for _ in 0..any_abi::abi_word_count(kind) {
                signature.params.push(AbiParam::new(clif_ty(kind)));
            }
        }
        if loop_exit {
            // Trailing out_locals pointer; the entry returns the resume PC.
            signature.params.push(AbiParam::new(types::I64));
            signature.returns.clear();
            signature.returns.push(AbiParam::new(types::I64));
        }
        let func_id = self
            .module
            .declare_function(
                &format!(
                    "m{method_rid}_osr{target_pc}{}",
                    if loop_exit { "_loop" } else { "" }
                ),
                Linkage::Local,
                &signature,
            )
            .map_err(|e| JitError::Module(e.to_string()))?;
        self.ctx.func.signature = signature;
        let deopt_sites = match translate::translate_body(
            &mut self.module,
            zm,
            &mut self.ctx,
            &mut self.fb_ctx,
            &self.func_ids,
            &self.types,
            self.virtual_table_ptrs.as_ptr(),
            self.literal_ptrs.as_ptr(),
            core::ptr::null(),
            &body,
            self.bridge_enabled,
            self.bridge_pending_addr,
            self.statics_cell_addr,
            Some(target_pc),
            region_end,
            method_rid,
        ) {
            Ok(sites) => sites,
            Err(detail) => {
                self.fb_ctx = FunctionBuilderContext::new();
                self.module.clear_context(&mut self.ctx);
                return Err(JitError::Compile { method_rid, detail });
            }
        };
        // `ZUN_JIT_ASM=1` for a loop region too. `define_method` already dumps a
        // whole method, but a function that is called once runs its loop from
        // *this* entry, and its code is not the whole method's.
        let dump_asm = std::env::var_os("ZUN_JIT_ASM").is_some();
        if dump_asm {
            self.ctx.set_disasm(true);
        }
        if let Err(e) = self.module.define_function(func_id, &mut self.ctx) {
            self.fb_ctx = FunctionBuilderContext::new();
            self.module.clear_context(&mut self.ctx);
            return Err(JitError::Compile {
                method_rid,
                detail: format!("{e}: {e:?}"),
            });
        }
        if dump_asm {
            if let Some(text) = self.ctx.compiled_code().and_then(|c| c.vcode.as_deref()) {
                eprintln!(
                    "=== ZUN_JIT_ASM osr rid {method_rid} pc {target_pc:#06x} loop_exit {loop_exit} ===\n{text}"
                );
            }
            self.ctx.set_disasm(false);
        }
        let code_size = self
            .ctx
            .compiled_code()
            .map_or(0, |code| code.code_info().total_size);
        let stack_maps = self
            .ctx
            .compiled_code()
            .map(|code| {
                code.buffer
                    .user_stack_maps()
                    .iter()
                    .map(|&(code_offset, span, ref stack_map)| StackMapInfo {
                        code_offset,
                        span,
                        pc: 0,
                        reference_slots: stack_map.entries().map(|(_, offset)| offset).collect(),
                    })
                    .collect()
            })
            .unwrap_or_default();
        self.module.clear_context(&mut self.ctx);

        let returns = if loop_exit {
            Some(JitKind::Num(NumKind::U64))
        } else {
            body.returns_value
                .then(|| JitKind::from_byte(body.return_kind))
        };
        let sig = Sig {
            param_kinds: local_kinds,
            returns,
        };
        // The out buffer of a loop entry: every local, then the largest deopt-site stack.
        let local_words: usize = sig
            .param_kinds
            .iter()
            .map(|&kind| any_abi::abi_word_count(kind))
            .sum();
        let out_words = local_words
            + deopt_sites
                .iter()
                .map(OsrDeoptSite::stack_words)
                .max()
                .unwrap_or(0);
        let (shim_id, shim_size) = if loop_exit {
            shim::define_osr_loop_shim(
                &mut self.module,
                &mut self.ctx,
                &mut self.fb_ctx,
                &format!("m{method_rid}_osr{target_pc}_loop_shim"),
                func_id,
                &sig.param_kinds,
            )
        } else {
            shim::define_shim(
                &mut self.module,
                &mut self.ctx,
                &mut self.fb_ctx,
                &format!("m{method_rid}_osr{target_pc}_shim"),
                func_id,
                &sig.param_kinds,
                sig.returns,
            )
        }
        .map_err(|detail| JitError::Compile { method_rid, detail })?;
        self.module
            .finalize_definitions()
            .map_err(|e| JitError::Module(e.to_string()))?;
        self.osr_entries.push(OsrEntry {
            method_rid,
            target_pc,
            shim_id,
            shim_size,
            func_id,
            code_size,
            sig,
            stack_maps,
            loop_exit,
            deopt_sites,
            out_words,
            region_locals,
        });
        self.refresh_stack_map_pcs();
        self.refresh_virtual_table();
        Ok(OsrEntryId(self.osr_entries.len() - 1))
    }

    /// The parameter kinds of an OSR entry: every local of the method, in
    /// local-index order (module-JIT epic slice 3).
    pub fn osr_param_kinds(&self, id: OsrEntryId) -> Option<&[JitKind]> {
        self.osr_entries
            .get(id.0)
            .map(|e| e.sig.param_kinds.as_slice())
    }

    /// Which locals the compiled region of a loop-exit OSR entry reads and
    /// writes, in local-index order (see [`eligible::RegionLocalUse`]). Empty
    /// vectors for a run-to-the-end entry, which compiles the whole body.
    pub fn osr_region_locals(&self, id: OsrEntryId) -> Option<&eligible::RegionLocalUse> {
        self.osr_entries.get(id.0).map(|e| &e.region_locals)
    }

    /// The return kind of an OSR entry (the method's), `None` for void.
    pub fn osr_return_kind(&self, id: OsrEntryId) -> Option<JitKind> {
        self.osr_entries.get(id.0).and_then(|e| e.sig.returns)
    }

    /// Words the out buffer of a loop-exit OSR entry must have: every local, then
    /// room for the largest deopt-site operand stack.
    pub fn osr_out_words(&self, id: OsrEntryId) -> Option<usize> {
        self.osr_entries.get(id.0).map(|e| e.out_words)
    }

    /// The deoptimisation sites of a loop-exit OSR entry, sorted by resume pc.
    pub fn osr_deopt_sites(&self, id: OsrEntryId) -> Option<&[OsrDeoptSite]> {
        self.osr_entries.get(id.0).map(|e| e.deopt_sites.as_slice())
    }

    /// The operand-stack kinds (bottom-first) the entry's deopt site at `pc` left
    /// in the out buffer, or `None` when `pc` is not a deopt site (a normal exit).
    pub fn osr_deopt_stack(&self, id: OsrEntryId, pc: u64) -> Option<&[JitKind]> {
        OsrDeoptSite::stack_at(self.osr_deopt_sites(id)?, pc)
    }

    /// Call an OSR entry with every local packed into `u64` slots (the same
    /// packing as [`Self::call_packed`]) while `heap` is the current managed
    /// heap, returning the packed result (module-JIT epic slice 3).
    pub fn call_osr_packed_with_heap(
        &self,
        id: OsrEntryId,
        locals: &[u64],
        heap: &mut zun_gc::Heap,
    ) -> Result<u64, JitError> {
        self.register_heap_layouts(heap);
        let _scope = unsafe { zun_gc::HeapScope::enter(heap as *mut _) };
        self.call_osr_packed(id, locals)
    }

    /// Call an OSR entry with every local packed into `u64` slots.
    ///
    /// # Safety contract
    /// Same as [`Self::call_packed`]: `locals` must match the entry's local
    /// kinds, and object locals must be valid managed pointers.
    pub fn call_osr_packed(&self, id: OsrEntryId, locals: &[u64]) -> Result<u64, JitError> {
        let entry = self
            .osr_entries
            .get(id.0)
            .ok_or(JitError::Ineligible(0))?;
        if entry.loop_exit {
            // A loop-exit entry needs an out buffer; use `call_osr_loop_packed`.
            return Err(JitError::Ineligible(entry.method_rid));
        }
        let expected_words: usize = entry
            .sig
            .param_kinds
            .iter()
            .map(|&kind| any_abi::abi_word_count(kind))
            .sum();
        if expected_words != locals.len() {
            return Err(JitError::Arity {
                expected: expected_words,
                found: locals.len(),
            });
        }
        let native_roots = any_abi::collect_native_roots(&entry.sig.param_kinds, locals, true)?;
        let _roots = zun_gc::RootArray::from_objects(native_roots);
        // The packed words are a heap buffer, invisible to the native-stack scan of a
        // string sweep; scan them as raw words for the duration of the call.
        let _strings_locals = zun_gc::ConservativeRangeScope::of(locals);
        let _stack_maps = unsafe { zun_gc::ActiveStackMapScope::enter(&self.stack_map_registry) };
        let ptr = self.module.get_finalized_function(entry.shim_id);
        let f: extern "C" fn(*const u64) -> u64 = unsafe { std::mem::transmute(ptr) };
        Ok(f(locals.as_ptr()))
    }

    /// Call a loop-exit OSR entry (see [`Self::ensure_osr_loop_compiled`]) with
    /// every local packed into `u64` slots. On return `out_locals` holds every
    /// local's value at the loop exit (same packing) and the result is the IL
    /// byte PC at which the interpreter must resume.
    ///
    /// `locals` must have one slot per local and `out_locals` [`Self::osr_out_words`]
    /// slots; the same safety contract as [`Self::call_osr_packed`] applies.
    pub fn call_osr_loop_packed(
        &self,
        id: OsrEntryId,
        locals: &[u64],
        out_locals: &mut [u64],
    ) -> Result<u64, JitError> {
        let entry = self
            .osr_entries
            .get(id.0)
            .ok_or(JitError::Ineligible(0))?;
        if !entry.loop_exit {
            return Err(JitError::Ineligible(entry.method_rid));
        }
        let expected: usize = entry
            .sig
            .param_kinds
            .iter()
            .map(|&kind| any_abi::abi_word_count(kind))
            .sum();
        if expected != locals.len() {
            return Err(JitError::Arity {
                expected,
                found: locals.len(),
            });
        }
        // The out buffer also holds a deopt site's operand stack after the locals.
        if entry.out_words != out_locals.len() {
            return Err(JitError::Arity {
                expected: entry.out_words,
                found: out_locals.len(),
            });
        }
        let native_roots = any_abi::collect_native_roots(&entry.sig.param_kinds, locals, true)?;
        let _roots = zun_gc::RootArray::from_objects(native_roots);
        // The packed words are a heap buffer, invisible to the native-stack scan of a
        // string sweep; scan them as raw words for the duration of the call.
        let _strings_locals = zun_gc::ConservativeRangeScope::of(locals);
        // The packed words are a heap buffer, invisible to the native-stack scan of a
        // string sweep; scan them as raw words for the duration of the call.
        let _strings_out_locals = zun_gc::ConservativeRangeScope::of(out_locals);
        let _stack_maps = unsafe { zun_gc::ActiveStackMapScope::enter(&self.stack_map_registry) };
        let ptr = self.module.get_finalized_function(entry.shim_id);
        let f: extern "C" fn(*const u64, *mut u64) -> u64 = unsafe { std::mem::transmute(ptr) };
        Ok(f(locals.as_ptr(), out_locals.as_mut_ptr()))
    }

    /// [`Self::call_osr_loop_packed`] while `heap` is the current managed heap.
    pub fn call_osr_loop_packed_with_heap(
        &self,
        id: OsrEntryId,
        locals: &[u64],
        out_locals: &mut [u64],
        heap: &mut zun_gc::Heap,
    ) -> Result<u64, JitError> {
        self.register_heap_layouts(heap);
        let _scope = unsafe { zun_gc::HeapScope::enter(heap as *mut _) };
        self.call_osr_loop_packed(id, locals, out_locals)
    }

    /// Rebuild the per-rid entry records from `defined`, the single source of
    /// truth for "has finalized code". Called from [`Self::refresh_virtual_table`],
    /// so every event that publishes new code (a finished batch, the complete
    /// part of a failed one, an OSR variant) refreshes the records and the vtable
    /// together, and a pointer a redirection rewrites is re-read here.
    ///
    /// A record is never built for a rid in `failed` (the two sets are disjoint
    /// by construction in `ensure_compiled`; this is the belt to that braces),
    /// and a record present for a rid that is not `defined` is dropped.
    fn refresh_fast_entries(&mut self) {
        let wanted = self
            .defined
            .iter()
            .copied()
            .max()
            .map_or(0, |max| max as usize + 1);
        if self.fast_entries.len() < wanted {
            self.fast_entries.resize_with(wanted, || None);
        }
        for rid in 0..self.fast_entries.len() as u32 {
            if !self.defined.contains(&rid) || self.failed.contains(&rid) {
                self.fast_entries[rid as usize] = None;
                continue;
            }
            let (Some(sig), Some(&shim_id)) = (self.sigs.get(&rid), self.shim_ids.get(&rid)) else {
                self.fast_entries[rid as usize] = None;
                continue;
            };
            let shim = self.module.get_finalized_function(shim_id) as usize;
            let shape = if sig.returns == Some(JitKind::Other) {
                EntryShape::AnyResult
            } else if sig.param_kinds.contains(&JitKind::Other) {
                EntryShape::AnyArgs
            } else {
                EntryShape::Scalar
            };
            let arg_words = sig
                .param_kinds
                .iter()
                .map(|&kind| any_abi::abi_word_count(kind))
                .sum();
            self.fast_entries[rid as usize] = Some(FastEntry {
                param_kinds: sig.param_kinds.clone().into_boxed_slice(),
                returns: sig.returns,
                arg_words,
                shape,
                shim,
            });
        }
    }

    /// The entry record of a defined method (one `Vec` index), or `None` when
    /// the method has no finalized code: not eligible, not yet compiled, or its
    /// translation failed. `None` always means "take the slow path", never "call
    /// anyway".
    pub fn fast_entry(&self, method_rid: u32) -> Option<&FastEntry> {
        self.fast_entries.get(method_rid as usize)?.as_ref()
    }

    /// Enter a compiled method through its [`FastEntry`] with the arguments
    /// already packed (`words.len() == entry.arg_words`), publishing `heap` as the
    /// current heap for the call.
    ///
    /// This is [`Self::call_packed_with_heap`] and its `any` counterparts minus
    /// their per-call setup: no hash lookups, no signature clone, and a root
    /// registration only when an object argument exists.
    ///
    /// # Safety
    /// `words` must have been packed against `entry.param_kinds` (an `any` as a
    /// valid two-word carrier) and `heap` must be the live current heap.
    pub unsafe fn call_fast(
        &self,
        entry: &FastEntry,
        words: &[u64],
        heap: &mut zun_gc::Heap,
    ) -> Result<FastResult, JitError> {
        if words.len() != entry.arg_words {
            return Err(JitError::Arity {
                expected: entry.arg_words,
                found: words.len(),
            });
        }
        self.register_heap_layouts(heap);
        let _scope = unsafe { zun_gc::HeapScope::enter(heap as *mut _) };
        // Keep every managed argument visible for the whole call, exactly as
        // `call_packed*` do: from the words, so an object that arrived inside an
        // `any` carrier is covered as well. Nothing is registered, and nothing
        // allocated, for a call with no object argument.
        let carrier_any = entry.shape != EntryShape::Scalar;
        let _roots = if entry
            .param_kinds
            .iter()
            .any(|&kind| any_abi::is_gc_reference(kind) || kind == JitKind::Other)
        {
            // The walk fills storage the registry owns and recycles, so a hot
            // call roots its arguments without allocating: the census of
            // 2026-12-18 put one allocation per interpreter-to-JIT call here.
            let mut invalid = None;
            let roots = zun_gc::RootArray::from_addresses(|out| {
                invalid =
                    any_abi::push_native_root_addresses(&entry.param_kinds, words, carrier_any, out)
                        .err();
            });
            if let Some(error) = invalid {
                return Err(error);
            }
            roots
        } else {
            None
        };
        let _strings_args = zun_gc::ConservativeRangeScope::of(words);
        let _stack_maps = unsafe { zun_gc::ActiveStackMapScope::enter(&self.stack_map_registry) };
        match entry.shape {
            EntryShape::Scalar | EntryShape::AnyArgs => {
                // SAFETY: `shim` is the finalized entry shim of this method.
                let f: extern "C" fn(*const u64) -> u64 =
                    unsafe { std::mem::transmute(entry.shim) };
                Ok(FastResult::Word(f(words.as_ptr())))
            }
            EntryShape::AnyResult => {
                let f: extern "C" fn(*const u64, *mut JitAnyAbi) -> i32 =
                    unsafe { std::mem::transmute(entry.shim) };
                let mut result = JitAnyAbi { tag: 0, payload: 0 };
                if f(words.as_ptr(), &mut result) == 0 {
                    return Err(JitError::InvalidAnyTag(result.tag));
                }
                Ok(FastResult::Any(result))
            }
        }
    }

    fn refresh_virtual_table(&mut self) {
        for type_rid in 1..=self.types.len() as u32 {
            let Some(ty) = self.types.get(type_rid) else {
                continue;
            };
            for (slot, &method_rid) in ty.vtable.iter().enumerate() {
                if method_rid == 0 {
                    continue;
                }
                let Some(&func_id) = self.func_ids.get(&method_rid) else {
                    continue;
                };
                if !self.defined.contains(&method_rid) {
                    continue;
                }
                let ptr = self.module.get_finalized_function(func_id);
                self.virtual_tables[type_rid as usize - 1][slot] = ptr as usize as u64;
            }
        }
        self.refresh_fast_entries();
    }

    fn refresh_stack_map_pcs(&mut self) {
        for (&rid, maps) in &mut self.stack_maps {
            let Some(&func_id) = self.func_ids.get(&rid) else {
                continue;
            };
            let base = self.module.get_finalized_function(func_id) as usize;
            for map in maps {
                map.pc = base + map.code_offset as usize;
            }
        }
        for entry in &mut self.osr_entries {
            let base = self.module.get_finalized_function(entry.func_id) as usize;
            for map in &mut entry.stack_maps {
                map.pc = base + map.code_offset as usize;
            }
        }
        let osr_maps = self.osr_entries.iter().map(|e| &e.stack_maps);
        self.stack_map_registry
            .replace(self.stack_maps.values().chain(osr_maps).flat_map(|maps| {
                maps.iter().map(|map| zun_gc::NativeStackMap {
                    pc: map.pc,
                    span: map.span,
                    reference_slots: map.reference_slots.clone(),
                })
            }));
        // The address ranges the collector's frame walk needs: a return address in
        // a method body (or an OSR body) is a compiled caller to climb into; one in
        // an entry shim is the host entry, where the chain ends.
        let mut compiled = Vec::new();
        for (&rid, &size) in &self.code_sizes {
            if let Some(&func_id) = self.func_ids.get(&rid) {
                let base = self.module.get_finalized_function(func_id) as usize;
                compiled.push((base, base + size as usize));
            }
        }
        let mut entry = Vec::new();
        for (&rid, &size) in &self.entry_code_sizes {
            if let Some(&shim_id) = self.shim_ids.get(&rid) {
                let base = self.module.get_finalized_function(shim_id) as usize;
                entry.push((base, base + size as usize));
            }
        }
        for osr in &self.osr_entries {
            let base = self.module.get_finalized_function(osr.func_id) as usize;
            compiled.push((base, base + osr.code_size as usize));
            let base = self.module.get_finalized_function(osr.shim_id) as usize;
            entry.push((base, base + osr.shim_size as usize));
        }
        self.stack_map_registry.set_code_ranges(compiled, entry);
    }

    /// Whether `method_rid` is eligible for JIT compilation.
    pub fn is_compiled(&self, method_rid: u32) -> bool {
        // Eligible AND not known to have failed translation. A method whose body
        // could not be translated is not "compiled": reporting it as such made
        // the lazy-tiering path retry `ensure_compiled` on every backedge (D5).
        self.eligible.contains(&method_rid) && !self.failed.contains(&method_rid)
    }

    /// The error text of a cached translation failure, for `ZUN_JIT_TRACE`.
    pub fn failure_detail(&self, method_rid: u32) -> Option<&str> {
        self.failure_details.get(&method_rid).map(String::as_str)
    }

    /// Whether `method_rid`'s translation was attempted and failed (cached).
    pub fn is_failed(&self, method_rid: u32) -> bool {
        self.failed.contains(&method_rid)
    }

    /// Number of `define_method` translation attempts for `method_rid`. After a
    /// failure the negative cache keeps this at 1 (D5 regression gate).
    pub fn compile_attempts(&self, method_rid: u32) -> u32 {
        self.attempts.get(&method_rid).copied().unwrap_or(0)
    }

    /// Whether `method_rid`'s body has actually been compiled and finalized.
    pub fn is_defined(&self, method_rid: u32) -> bool {
        self.defined.contains(&method_rid)
    }

    /// Return the native safepoint maps emitted for a method, if it is JIT-defined.
    pub fn stack_maps(&self, method_rid: u32) -> Option<&[StackMapInfo]> {
        self.stack_maps.get(&method_rid).map(Vec::as_slice)
    }

    /// Access the GC-facing registry of absolute native safepoint maps.
    pub fn stack_map_registry(&self) -> &zun_gc::StackMapRegistry {
        &self.stack_map_registry
    }

    /// The parameter kinds of a compiled method (for marshalling arguments).
    pub fn param_kinds(&self, method_rid: u32) -> Option<&[JitKind]> {
        self.sigs.get(&method_rid).map(|s| s.param_kinds.as_slice())
    }

    /// The return kind of a compiled method, or `None` for void / unknown.
    pub fn return_kind(&self, method_rid: u32) -> Option<JitKind> {
        self.sigs.get(&method_rid).and_then(|s| s.returns)
    }

    /// Call a compiled method through its shim with arguments already packed
    /// into `u64` slots (ints as their i64 bits, floats as float bits), and
    /// return the packed result. zun_vm marshals `Value`s to and from this.
    ///
    /// # Safety contract
    /// The module was verified before compilation, and `args` must match the
    /// method's parameter count and kinds. Object arguments must be valid
    /// managed pointers for the current GC heap.
    pub fn call_packed(&self, method_rid: u32, args: &[u64]) -> Result<u64, JitError> {
        // Borrowed, not cloned: the signature's `param_kinds` is a `Vec`, and
        // cloning it was one Rust allocation on every call through this entry
        // point. Nothing here mutates `self.sigs`, so the borrow holds for the
        // whole call.
        let signature = self
            .sigs
            .get(&method_rid)
            .ok_or(JitError::Ineligible(method_rid))?;
        if signature.returns == Some(JitKind::Other) {
            return Err(JitError::Ineligible(method_rid));
        }
        if signature.param_kinds.contains(&JitKind::Other) {
            return Err(JitError::Ineligible(method_rid));
        }
        let param_kinds = signature.param_kinds.as_slice();
        if param_kinds.len() != args.len() {
            return Err(JitError::Arity {
                expected: param_kinds.len(),
                found: args.len(),
            });
        }
        // Keep managed arguments visible for the complete native call. The VM
        // hook also registers its Value-level roots; this scope protects direct
        // callers of the public packed entry point as well. Filled from the
        // walk rather than a `Vec`, as `call_fast` does.
        let mut invalid = None;
        let _roots = zun_gc::RootArray::from_addresses(|out| {
            invalid = any_abi::push_native_root_addresses(param_kinds, args, false, out).err();
        });
        if let Some(error) = invalid {
            return Err(error);
        }
        // The packed words are a heap buffer, invisible to the native-stack scan of a
        // string sweep; scan them as raw words for the duration of the call.
        let _strings_args = zun_gc::ConservativeRangeScope::of(args);
        let _stack_maps = unsafe { zun_gc::ActiveStackMapScope::enter(&self.stack_map_registry) };
        let id = *self
            .shim_ids
            .get(&method_rid)
            .ok_or(JitError::Ineligible(method_rid))?;
        let ptr = self.module.get_finalized_function(id);
        let f: extern "C" fn(*const u64) -> u64 = unsafe { std::mem::transmute(ptr) };
        Ok(f(args.as_ptr()))
    }

    /// Call a scalar-returning method whose parameters may include two-word
    /// `Any` carriers. This is the mixed counterpart to `call_packed_any`.
    pub fn call_packed_with_any_args(
        &self,
        method_rid: u32,
        args: &[u64],
    ) -> Result<u64, JitError> {
        let signature = self
            .sigs
            .get(&method_rid)
            .ok_or(JitError::Ineligible(method_rid))?
            .clone();
        if signature.returns == Some(JitKind::Other) {
            return Err(JitError::Ineligible(method_rid));
        }
        let expected_words: usize = signature
            .param_kinds
            .iter()
            .map(|&kind| any_abi::abi_word_count(kind))
            .sum();
        if expected_words != args.len() {
            return Err(JitError::Arity {
                expected: expected_words,
                found: args.len(),
            });
        }
        let native_roots = any_abi::collect_native_roots(&signature.param_kinds, args, true)?;
        let _roots = zun_gc::RootArray::from_objects(native_roots);
        // The packed words are a heap buffer, invisible to the native-stack scan of a
        // string sweep; scan them as raw words for the duration of the call.
        let _strings_args = zun_gc::ConservativeRangeScope::of(args);
        let _stack_maps = unsafe { zun_gc::ActiveStackMapScope::enter(&self.stack_map_registry) };
        let id = *self
            .shim_ids
            .get(&method_rid)
            .ok_or(JitError::Ineligible(method_rid))?;
        let ptr = self.module.get_finalized_function(id);
        let f: extern "C" fn(*const u64) -> u64 = unsafe { std::mem::transmute(ptr) };
        Ok(f(args.as_ptr()))
    }

    /// [`Self::call_packed_with_any_args`] while `heap` is the current managed heap.
    pub fn call_packed_with_any_args_with_heap(
        &self,
        method_rid: u32,
        args: &[u64],
        heap: &mut zun_gc::Heap,
    ) -> Result<u64, JitError> {
        self.register_heap_layouts(heap);
        let _scope = unsafe { zun_gc::HeapScope::enter(heap as *mut _) };
        self.call_packed_with_any_args(method_rid, args)
    }

    /// Call a compiled method using the explicit two-word `Any` return ABI.
    ///
    /// This is intentionally separate from [`Self::call_packed`], whose
    /// scalar return contract is exactly one `u64`. `Any` methods remain
    /// outside the eligibility set until their parameters and internal calls
    /// are lowered to the same carrier ABI.
    pub fn call_packed_any(&self, method_rid: u32, args: &[u64]) -> Result<JitAnyAbi, JitError> {
        let signature = self
            .sigs
            .get(&method_rid)
            .ok_or(JitError::Ineligible(method_rid))?
            .clone();
        if signature.returns != Some(JitKind::Other) {
            return Err(JitError::Ineligible(method_rid));
        }
        let expected_words: usize = signature
            .param_kinds
            .iter()
            .map(|&kind| any_abi::abi_word_count(kind))
            .sum();
        if expected_words != args.len() {
            return Err(JitError::Arity {
                expected: expected_words,
                found: args.len(),
            });
        }
        let native_roots = any_abi::collect_native_roots(&signature.param_kinds, args, true)?;
        let _roots = zun_gc::RootArray::from_objects(native_roots);
        // The packed words are a heap buffer, invisible to the native-stack scan of a
        // string sweep; scan them as raw words for the duration of the call.
        let _strings_args = zun_gc::ConservativeRangeScope::of(args);
        let _stack_maps = unsafe { zun_gc::ActiveStackMapScope::enter(&self.stack_map_registry) };
        let id = *self
            .shim_ids
            .get(&method_rid)
            .ok_or(JitError::Ineligible(method_rid))?;
        let ptr = self.module.get_finalized_function(id);
        let f: extern "C" fn(*const u64, *mut JitAnyAbi) -> i32 =
            unsafe { std::mem::transmute(ptr) };
        let mut result = JitAnyAbi { tag: 0, payload: 0 };
        if f(args.as_ptr(), &mut result) == 0 {
            return Err(JitError::InvalidAnyTag(result.tag));
        }
        Ok(result)
    }

    pub fn call_packed_any_with_heap(
        &self,
        method_rid: u32,
        args: &[u64],
        heap: &mut zun_gc::Heap,
    ) -> Result<JitAnyAbi, JitError> {
        self.register_heap_layouts(heap);
        let _scope = unsafe { zun_gc::HeapScope::enter(heap as *mut _) };
        self.call_packed_any(method_rid, args)
    }

    /// Call a compiled method while registering `heap` as the current managed
    /// heap for runtime allocation and helper calls.
    ///
    /// This is the explicit host boundary for JIT code that can allocate or
    /// otherwise access managed storage. The scope is restored before return,
    /// so nested hosts keep ownership of their previous heap registration.
    pub fn call_packed_with_heap(
        &self,
        method_rid: u32,
        args: &[u64],
        heap: &mut zun_gc::Heap,
    ) -> Result<u64, JitError> {
        self.register_heap_layouts(heap);
        let _scope = unsafe { zun_gc::HeapScope::enter(heap as *mut _) };
        self.call_packed(method_rid, args)
    }

    /// Call a compiled method while publishing the caller-supplied native
    /// safepoint coordinates to the GC boundary.
    ///
    /// The host must provide a stopped frame stack pointer and a program
    /// counter covered by [`Self::stack_map_registry`]. This is the explicit
    /// coordinator path; automatic machine-context discovery remains a host
    /// responsibility.
    ///
    /// # Safety
    /// `pc` and `sp` must identify a live native frame whose stack memory stays
    /// valid for the complete call and remains stopped whenever the GC scans
    /// it. The packed arguments must satisfy the same contract as
    /// [`Self::call_packed`].
    pub unsafe fn call_packed_with_heap_and_native_frame(
        &self,
        method_rid: u32,
        args: &[u64],
        heap: &mut zun_gc::Heap,
        pc: usize,
        sp: *mut u8,
    ) -> Result<u64, JitError> {
        let _frame =
            unsafe { zun_gc::ActiveNativeFrameScope::enter(self.stack_map_registry(), pc, sp) };
        let _scope = unsafe { zun_gc::HeapScope::enter(heap as *mut _) };
        self.call_packed(method_rid, args)
    }

    /// Call a compiled method while publishing caller-supplied native
    /// safepoint coordinates, assuming the caller already registered the
    /// managed heap with [`zun_gc::HeapScope`].
    ///
    /// # Safety
    /// The frame coordinates and packed arguments must satisfy the same
    /// contract as [`Self::call_packed_with_heap_and_native_frame`], and a
    /// current heap must already be installed for any runtime helper calls.
    pub unsafe fn call_packed_with_native_frame(
        &self,
        method_rid: u32,
        args: &[u64],
        pc: usize,
        sp: *mut u8,
    ) -> Result<u64, JitError> {
        let _frame =
            unsafe { zun_gc::ActiveNativeFrameScope::enter(self.stack_map_registry(), pc, sp) };
        self.call_packed(method_rid, args)
    }

    /// Call a compiled zero-argument method (an entry point), returning its
    /// result tagged by kind.
    ///
    /// Only nullary methods are callable from Rust for now; methods that take
    /// arguments are still reached through Cranelift-to-Cranelift calls inside
    /// compiled code. The compiled code is trusted because the module was
    /// verified before compilation.
    pub fn call_entry(&self, method_rid: u32) -> Result<RetVal, JitError> {
        let sig = self
            .sigs
            .get(&method_rid)
            .ok_or(JitError::Ineligible(method_rid))?
            .clone();
        if !sig.param_kinds.is_empty() {
            return Err(JitError::Arity {
                expected: 0,
                found: sig.param_kinds.len(),
            });
        }
        // Enter through the method's shim, which keeps the host C convention (the
        // body itself uses the managed convention and is never called from Rust).
        // The shim returns one packed word: float bits, or an integer already
        // sign/zero-extended to 64 bits.
        let shim_id = *self
            .shim_ids
            .get(&method_rid)
            .ok_or(JitError::Ineligible(method_rid))?;
        let ptr = self.module.get_finalized_function(shim_id);

        // Publish the finalized stack-map registry for the complete native
        // entry call. This keeps direct JIT entry points on the same precise
        // GC boundary as packed calls when a runtime safepoint is reached.
        let _stack_maps = unsafe { zun_gc::ActiveStackMapScope::enter(&self.stack_map_registry) };

        // A nullary entry reads no arguments, so the argument pointer is never
        // dereferenced.
        let f: extern "C" fn(*const u64) -> u64 = unsafe { std::mem::transmute(ptr) };
        let packed = match sig.returns {
            Some(JitKind::Other | JitKind::Array | JitKind::Function) => {
                return Err(JitError::Ineligible(method_rid))
            }
            _ => f(std::ptr::null()),
        };
        use zun_il::NumKind::*;
        Ok(match sig.returns {
            None => RetVal::Void,
            Some(JitKind::Bool) => RetVal::Bool(packed as u32 != 0),
            Some(JitKind::Num(F64)) => RetVal::Float(f64::from_bits(packed)),
            Some(JitKind::Num(F32)) => RetVal::Float(f32::from_bits(packed as u32) as f64),
            Some(JitKind::Num(_)) | Some(JitKind::Object) | Some(JitKind::String) => {
                RetVal::Int(packed as i64)
            }
            Some(JitKind::Other | JitKind::Array | JitKind::Function) => {
                return Err(JitError::Ineligible(method_rid))
            }
        })
    }

    /// Call a zero-argument entry point with an explicitly registered managed
    /// heap. This is the entry-point counterpart to [`Self::call_packed_with_heap`].
    pub fn call_entry_with_heap(
        &self,
        method_rid: u32,
        heap: &mut zun_gc::Heap,
    ) -> Result<RetVal, JitError> {
        self.register_heap_layouts(heap);
        let _scope = unsafe { zun_gc::HeapScope::enter(heap as *mut _) };
        self.call_entry(method_rid)
    }

    /// Call a zero-argument entry point while publishing caller-supplied
    /// native safepoint coordinates to the GC boundary.
    ///
    /// # Safety
    /// `pc` and `sp` must identify a live frame covered by this JIT's stack-map
    /// registry, and that frame must remain valid for the complete call.
    pub unsafe fn call_entry_with_heap_and_native_frame(
        &self,
        method_rid: u32,
        heap: &mut zun_gc::Heap,
        pc: usize,
        sp: *mut u8,
    ) -> Result<RetVal, JitError> {
        let _frame =
            unsafe { zun_gc::ActiveNativeFrameScope::enter(self.stack_map_registry(), pc, sp) };
        let _scope = unsafe { zun_gc::HeapScope::enter(heap as *mut _) };
        self.call_entry(method_rid)
    }
}

/// Emit the JIT-eligible portion of a ZIL module as a relocatable native
/// object. The `.zm` module remains the fallback for methods that are not in
/// the typed Cranelift subset; linking and runtime entry-point selection are
/// deliberately left to the host build step.
pub fn compile_object(zm: &Module) -> Result<Vec<u8>, JitError> {
    compile_object_for_target(zm, target_lexicon::Triple::host())
}

/// Emit a relocatable object for an explicitly selected target ISA.
///
/// The host wrapper above preserves the existing AOT behavior. Cross-target
/// callers must still provide a matching runtime library and linker inputs;
/// this API only selects the Cranelift object ISA.
pub fn compile_object_for_target(
    zm: &Module,
    target: target_lexicon::Triple,
) -> Result<Vec<u8>, JitError> {
    // A method whose lowering imports a thunk the runtime library does not export
    // cannot be linked. Such a method is dropped to the Tier 0 fallback (with its
    // callers, through the eligibility fixpoint) and the object is built again;
    // each round excludes at least one new method, so this terminates.
    let mut excluded = HashSet::new();
    loop {
        match compile_object_pass(zm, &target, &excluded)? {
            ObjectPass::Built(object) => return Ok(object),
            ObjectPass::Unlinkable(rids) => excluded.extend(rids),
        }
    }
}

/// Outcome of one attempt to build a relocatable object.
enum ObjectPass {
    Built(Vec<u8>),
    /// Eligible methods that import a `zun_jit_*` symbol outside [`AOT_THUNKS`].
    Unlinkable(Vec<u32>),
}

fn compile_object_pass(
    zm: &Module,
    target: &target_lexicon::Triple,
    excluded: &HashSet<u32>,
) -> Result<ObjectPass, JitError> {
    let mut flags = settings::builder();
    flags.set("opt_level", "speed").unwrap();
    flags.set("preserve_frame_pointers", "true").unwrap();
    let isa = cranelift_codegen::isa::lookup(target.clone())
        .map_err(|e| JitError::UnsupportedHost(e.to_string()))?
        .finish(settings::Flags::new(flags))
        .map_err(|e| JitError::UnsupportedHost(e.to_string()))?;
    let builder = ObjectBuilder::new(isa, "zun-aot", cranelift_module::default_libcall_names())
        .map_err(|e| JitError::Module(e.to_string()))?;
    let mut module = ObjectModule::new(builder);
    let eligible = eligible_methods_for_aot_excluding(zm, excluded);
    if let Some(entry) = zm.entry_point {
        let rid = entry.rid();
        if !eligible.contains(&rid) {
            return Err(JitError::Ineligible(rid));
        }
    }
    let types =
        zun_types::TypeSystem::from_module(zm).map_err(|e| JitError::Module(e.to_string()))?;
    let mut literal_data = Vec::<(DataId, DataDescription)>::new();
    let mut literal_data_ids = vec![0u32; zm.strings.as_bytes().len()];
    let mut string_offset = 0usize;
    while string_offset < zm.strings.as_bytes().len() {
        let value = zm
            .strings
            .get(zun_metadata::StringIndex(string_offset as u32));
        let data_id = module
            .declare_anonymous_data(false, false)
            .map_err(|e| JitError::Module(e.to_string()))?;
        let mut description = DataDescription::new();
        description.define(value.as_bytes().to_vec().into_boxed_slice());
        description.set_used(true);
        module
            .define_data(data_id, &description)
            .map_err(|e| JitError::Module(e.to_string()))?;
        literal_data_ids[string_offset] = data_id.as_u32();
        literal_data.push((data_id, description));
        string_offset = zm.strings.next_offset(string_offset);
    }
    let mut func_ids = HashMap::new();
    let mut ctx = cranelift_codegen::Context::new();
    let mut fb_ctx = FunctionBuilderContext::new();

    for &rid in &eligible {
        let body = read_body(
            &zm.code,
            zm.tables.method_defs[rid as usize - 1].body_offset,
        )
        .map_err(|e| JitError::Compile {
            method_rid: rid,
            detail: e.to_string(),
        })?;
        let sig = body_signature(&body);
        // The entry point's body keeps the managed convention; the exported `m<rid>`
        // symbol the launcher calls is a C-convention wrapper defined below.
        let name = if zm.entry_point.is_some_and(|token| token.rid() == rid) {
            format!("m{rid}_body")
        } else {
            format!("m{rid}")
        };
        let fid = module
            .declare_function(&name, Linkage::Local, &sig)
            .map_err(|e| JitError::Module(e.to_string()))?;
        func_ids.insert(rid, fid);
    }

    let mut unlinkable = Vec::new();
    for &rid in &eligible {
        let body = read_body(
            &zm.code,
            zm.tables.method_defs[rid as usize - 1].body_offset,
        )
        .map_err(|e| JitError::Compile {
            method_rid: rid,
            detail: e.to_string(),
        })?;
        ctx.func.signature = body_signature(&body);
        translate::translate_body(
            &mut module,
            zm,
            &mut ctx,
            &mut fb_ctx,
            &func_ids,
            &types,
            core::ptr::null(),
            core::ptr::null(),
            literal_data_ids.as_ptr(),
            &body,
            false,
            0,
            0,
            None,
            None,
            rid,
        )
        .map_err(|detail| JitError::Compile {
            method_rid: rid,
            detail,
        })?;
        // The object is linked by a real linker against the runtime library, which
        // exports only `AOT_THUNKS`. A method that imports any other host thunk
        // would fail to link, so it is reported and left on the Tier 0 fallback.
        if unlinkable_thunk(&module, &ctx.func).is_some() {
            unlinkable.push(rid);
            ctx.clear();
            continue;
        }
        module
            .define_function(func_ids[&rid], &mut ctx)
            .map_err(|e| JitError::Compile {
                method_rid: rid,
                detail: e.to_string(),
            })?;
    }
    if !unlinkable.is_empty() {
        return Ok(ObjectPass::Unlinkable(unlinkable));
    }
    if let Some(entry) = zm.entry_point {
        let rid = entry.rid();
        let body = read_body(
            &zm.code,
            zm.tables.method_defs[rid as usize - 1].body_offset,
        )
        .map_err(|e| JitError::Compile {
            method_rid: rid,
            detail: e.to_string(),
        })?;
        shim::define_c_export(
            &mut module,
            &mut ctx,
            &mut fb_ctx,
            &format!("m{rid}"),
            func_ids[&rid],
            &body_signature(&body),
        )
        .map_err(|detail| JitError::Compile {
            method_rid: rid,
            detail,
        })?;
    }
    module
        .finish()
        .emit()
        .map(ObjectPass::Built)
        .map_err(|e| JitError::Module(e.to_string()))
}

/// The first `zun_jit_*` host thunk `func` calls that an AOT executable cannot
/// link, or `None` when every thunk it imports is in [`AOT_THUNKS`].
///
/// Read from the lowered function itself, not from the opcodes, so it covers every
/// way a lowering can import a thunk (the cached `import` helper and the older
/// one-off declarations alike) and a thunk added later is refused until it is
/// moved into `thunks/aot.rs`.
fn unlinkable_thunk(module: &ObjectModule, func: &cranelift_codegen::ir::Function) -> Option<String> {
    use cranelift_codegen::ir::ExternalName;
    func.dfg.ext_funcs.values().find_map(|data| {
        let ExternalName::User(reference) = &data.name else {
            return None;
        };
        let user = &func.params.user_named_funcs()[*reference];
        let declaration = module
            .declarations()
            .get_function_decl(FuncId::from_u32(user.index));
        let name = declaration.name.as_deref()?;
        (declaration.linkage == Linkage::Import
            && name.starts_with("zun_jit_")
            && !AOT_THUNKS.contains(&name))
        .then(|| name.to_string())
    })
}

/// Emit the serialized `.zm` payload as a read-only data object with a stable
/// exported symbol. The AOT linker can include this object alongside native
/// code so the fallback interpreter has the original IL available at runtime.
pub fn compile_metadata_object(module_bytes: &[u8]) -> Result<Vec<u8>, JitError> {
    compile_metadata_object_for_target(module_bytes, target_lexicon::Triple::host())
}

/// Emit the embedded module data object for an explicitly selected target.
pub fn compile_metadata_object_for_target(
    module_bytes: &[u8],
    target: target_lexicon::Triple,
) -> Result<Vec<u8>, JitError> {
    use object::write::{Object, Symbol, SymbolSection};
    use object::{
        Architecture, BinaryFormat, Endianness, SectionKind, SymbolFlags, SymbolKind, SymbolScope,
    };

    let format = match target.binary_format {
        target_lexicon::BinaryFormat::Coff => BinaryFormat::Coff,
        target_lexicon::BinaryFormat::Macho => BinaryFormat::MachO,
        target_lexicon::BinaryFormat::Elf => BinaryFormat::Elf,
        _ => {
            return Err(JitError::UnsupportedHost(format!(
                "unsupported metadata object format for target {target}"
            )))
        }
    };
    let architecture = match target.architecture {
        target_lexicon::Architecture::X86_64 => Architecture::X86_64,
        target_lexicon::Architecture::Aarch64(_) => Architecture::Aarch64,
        _ => {
            return Err(JitError::UnsupportedHost(format!(
                "unsupported metadata object architecture for target {target}"
            )))
        }
    };
    let mut object = Object::new(format, architecture, Endianness::Little);
    let section = object.add_section(Vec::new(), b".zun_meta".to_vec(), SectionKind::ReadOnlyData);
    let symbol = object.add_symbol(Symbol {
        name: b"zun_embedded_module".to_vec(),
        value: 0,
        size: module_bytes.len() as u64,
        kind: SymbolKind::Data,
        scope: SymbolScope::Linkage,
        weak: false,
        section: SymbolSection::Section(section),
        flags: SymbolFlags::None,
    });
    object.add_symbol_data(symbol, section, module_bytes, 1);
    let length_symbol = object.add_symbol(Symbol {
        name: b"zun_embedded_module_len".to_vec(),
        value: 0,
        size: std::mem::size_of::<u64>() as u64,
        kind: SymbolKind::Data,
        scope: SymbolScope::Linkage,
        weak: false,
        section: SymbolSection::Section(section),
        flags: SymbolFlags::None,
    });
    object.add_symbol_data(
        length_symbol,
        section,
        &(module_bytes.len() as u64).to_le_bytes(),
        8,
    );
    object.write().map_err(|e| JitError::Module(e.to_string()))
}

/// Build a method's Cranelift signature from its recorded value-type codes: one
/// parameter per leading local kind, and a result when it returns a value.
///
/// Managed bodies and managed-to-managed calls use [`MANAGED_CALL_CONV`]. The host
/// never calls a body through a pointer: it enters through a shim (see `shim.rs`)
/// that keeps the host's native (C) convention, and every `zun_jit_*` thunk is
/// imported with the ISA default convention.
fn body_signature(body: &zun_module::MethodBody<'_>) -> cranelift_codegen::ir::Signature {
    let mut sig = cranelift_codegen::ir::Signature::new(MANAGED_CALL_CONV);
    for &k in &body.local_kinds[..body.param_count as usize] {
        let kind = JitKind::from_byte(k);
        if kind == JitKind::Other {
            sig.params.push(AbiParam::new(types::I64));
            sig.params.push(AbiParam::new(types::I64));
        } else {
            sig.params.push(AbiParam::new(clif_ty(kind)));
        }
    }
    if body.returns_value {
        let return_kind = JitKind::from_byte(body.return_kind);
        if return_kind == JitKind::Other {
            // `Any` is a stable two-word carrier: tag followed by payload.
            sig.returns.push(AbiParam::new(types::I64));
            sig.returns.push(AbiParam::new(types::I64));
        } else {
            sig.returns.push(AbiParam::new(clif_ty(return_kind)));
        }
    }
    sig
}

#[cfg(test)]
mod tests {
    use super::{
        compile_metadata_object, zun_jit_array_load_any, zun_jit_array_load_object,
        zun_jit_array_store_any, zun_jit_array_store_object, zun_jit_map_size, zun_jit_set_size,
        zun_jit_store_ref, JitAnyAbi,
    };
    use object::{Object as _, ObjectSection as _, ObjectSymbol as _};

    // D5: a JIT-eligible method whose body fails to translate must be attempted
    // exactly once, then cached as failed and left on the interpreter — never
    // recompiled on subsequent backedges. We simulate the eligibility/lowering
    // mismatch by force-marking a method that contains `print` (an unlisted
    // CallBuiltin, which the translator rejects) as eligible.
    #[test]
    fn failed_translation_is_attempted_once_then_cached() {
        let module = zun_compiler::compile(
            "function main(): void { let i = 0; while (i < 3) { print(i); i = i + 1; } }",
        )
        .expect("compile");
        let rid = module.entry_point.expect("entry").rid();
        let mut jit = super::Jit::new(&module).expect("jit builds");

        // `main` contains `print`, so the real predicate excludes it. Force the
        // mismatch and give it an (empty) callee set so the batch is just `main`.
        jit.eligible.insert(rid);
        jit.callees.entry(rid).or_default();

        assert!(!jit.is_failed(rid));
        // First attempt: translation fails and is cached.
        assert!(jit.ensure_compiled(&module, rid).is_err());
        assert!(jit.is_failed(rid), "failure must be cached");
        assert!(!jit.is_compiled(rid), "a failed method is not compiled");
        assert_eq!(jit.compile_attempts(rid), 1);

        // Subsequent calls (simulating repeated backedges) must not re-attempt.
        for _ in 0..1000 {
            assert_eq!(jit.ensure_compiled(&module, rid).ok(), Some(false));
        }
        assert_eq!(
            jit.compile_attempts(rid),
            1,
            "a cached failure is never recompiled"
        );
    }

    #[test]
    fn metadata_object_exports_the_embedded_module_symbol() {
        let payload = b"ZUN-IL";
        let object = compile_metadata_object(payload).expect("metadata object");
        let file = object::File::parse(object.as_slice()).expect("parse metadata object");
        let _symbol = file
            .symbols()
            .find(|symbol| symbol.name().ok() == Some("zun_embedded_module"))
            .expect("embedded module symbol");
        assert!(file
            .symbols()
            .any(|symbol| symbol.name().ok() == Some("zun_embedded_module_len")));
        assert!(file.sections().any(|section| section
            .data()
            .ok()
            .is_some_and(|data| data.starts_with(payload))));
    }

    #[test]
    fn dynamic_array_load_helper_preserves_both_abi_words() {
        let mut heap = zun_gc::Heap::new();
        let array = heap.alloc_array(1);
        heap.array_set(array, 0, zun_core::Any::object(0x1234));
        let _scope = unsafe { zun_gc::HeapScope::enter(&mut heap) };
        let mut carrier = JitAnyAbi { tag: 5, payload: 0 };
        let loaded = unsafe { zun_jit_array_load_any(array.addr() as i64, 0, &mut carrier) };
        assert_eq!(loaded, 1);
        assert_eq!(
            carrier,
            JitAnyAbi {
                tag: 3,
                payload: 0x1234
            }
        );
        assert_eq!(
            unsafe { zun_jit_array_load_any(array.addr() as i64, -1, &mut carrier) },
            0
        );
        assert_eq!(
            unsafe { zun_jit_array_load_any(array.addr() as i64, 0, std::ptr::null_mut()) },
            0
        );
    }

    #[test]
    fn dynamic_array_store_helper_validates_and_preserves_both_abi_words() {
        let mut heap = zun_gc::Heap::new();
        let array = heap.alloc_array(1);
        let _scope = unsafe { zun_gc::HeapScope::enter(&mut heap as *mut _) };
        assert_eq!(
            zun_jit_array_store_any(array.addr() as i64, 0, 3, 0x1234),
            1
        );
        assert_eq!(
            heap.array_get(array, 0),
            Some(zun_core::Any::object(0x1234))
        );
        assert_eq!(zun_jit_array_store_any(array.addr() as i64, 0, 255, 0), 0);
        // A negative index names a property; a fraction has no name left.
        assert_eq!(zun_jit_array_store_any(array.addr() as i64, -1, 3, 0x1234), 1);
        assert_eq!(heap.dynamic_get(array, "-1"), Some(zun_core::Any::object(0x1234)));
        assert_eq!(zun_jit_array_store_any(array.addr() as i64, zun_core::NOT_AN_INDEX, 0, 0), 0);
        assert_eq!(heap.array_len(array), Some(1));
    }

    #[test]
    fn dynamic_array_store_helper_keeps_object_payload_traced() {
        let mut heap = zun_gc::Heap::new();
        let child = heap.alloc(1, zun_gc::RuntimeKind::TypedInstance, 1);
        let array = heap.alloc_array(1);
        let _scope = unsafe { zun_gc::HeapScope::enter(&mut heap as *mut _) };
        assert_eq!(
            zun_jit_array_store_any(array.addr() as i64, 0, 3, child.addr() as u64),
            1
        );
        assert_eq!(unsafe { heap.collect(&[array], &|_| std::rc::Rc::from(Vec::new())) }, 0);
        assert_eq!(
            heap.array_get(array, 0).and_then(|value| value.as_object()),
            Some(child.addr() as usize)
        );
        assert_eq!(unsafe { heap.collect(&[], &|_| std::rc::Rc::from(Vec::new())) }, 2);
    }

    #[test]
    fn object_array_helpers_round_trip_managed_pointer() {
        let mut heap = zun_gc::Heap::new();
        let array = heap.alloc_array(1);
        let child = heap.alloc(1, zun_gc::RuntimeKind::TypedInstance, 0);
        let _scope = unsafe { zun_gc::HeapScope::enter(&mut heap as *mut _) };

        assert_eq!(
            zun_jit_array_store_object(array.addr() as i64, 0, child.addr() as i64),
            1
        );
        assert_eq!(
            zun_jit_array_load_object(array.addr() as i64, 0),
            child.addr() as i64
        );
    }

    #[test]
    fn collection_size_helpers_read_managed_lengths() {
        let mut heap = zun_gc::Heap::new();
        let map = heap.alloc_map();
        let set = heap.alloc_set();
        let _scope = unsafe { zun_gc::HeapScope::enter(&mut heap as *mut _) };
        assert_eq!(zun_jit_map_size(map.addr() as i64), 0);
        assert_eq!(zun_jit_set_size(set.addr() as i64), 0);
        heap.map_insert(map, zun_core::Any::int(1), zun_core::Any::int(2));
        heap.set_add(set, zun_core::Any::int(3));
        assert_eq!(zun_jit_map_size(map.addr() as i64), 1);
        assert_eq!(zun_jit_set_size(set.addr() as i64), 1);
    }

    #[test]
    fn jit_reference_store_preserves_young_target_through_minor_collection() {
        let mut heap = zun_gc::Heap::new();
        let owner = heap.alloc(1, zun_gc::RuntimeKind::TypedInstance, 1);
        unsafe { heap.collect(&[owner], &|_| std::rc::Rc::from(vec![0usize])) };
        let child = heap.alloc(2, zun_gc::RuntimeKind::TypedInstance, 0);
        let _scope = unsafe { zun_gc::HeapScope::enter(&mut heap as *mut _) };

        assert_eq!(
            zun_jit_store_ref(owner.addr() as i64, 0, child.addr() as i64),
            1
        );
        assert_eq!(unsafe { heap.collect_young(&[owner], &|_| std::rc::Rc::from(vec![0usize])) }, 0);
        assert_eq!(owner.field(0), child.addr() as u64);
    }
}

