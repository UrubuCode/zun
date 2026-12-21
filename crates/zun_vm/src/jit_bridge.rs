//! JIT → interpreter call bridge (slice 1a: the safe core).
//!
//! When the JIT compiles a method that calls an *ineligible* callee, it cannot
//! jump into native code that does not exist. The bridge runs that callee on the
//! interpreter, on the **current** heap (the JIT frame's heap), and hands the
//! result back packed in the shim ABI the JIT already uses for arguments and
//! results (see `jit_hook::{pack_value, unpack_value}`).
//!
//! This module is only the safe core: [`bridge_call`] takes real references and
//! is unit-tested directly. The `extern "C"` entry point and the thread-local
//! that let JIT-emitted code reach it are added when the code-generation call
//! site is wired (bridge slice 1b); keeping the logic here lets it be verified
//! in isolation first, with no unsafe lifetime erasure and no changes to
//! `zun_codegen`.
//!
//! See `docs/design/jit-interp-bridge.md`.

use std::cell::RefCell;

use zun_codegen::JitKind;
use zun_interp::value::Value;
use zun_interp::{
    run_function_on_current_heap_bare, run_method_on_running_interp, Output, RunError,
};
use zun_loader::ModuleLoader;
use zun_module::{read_body, Module};

use crate::jit_hook::{
    pack_any, pack_any_cell, pack_builtin_result, pack_value, unpack_any, unpack_any_operand,
    unpack_value, unpack_words,
};

/// Outcome of a bridged call: the packed return value and a status (0 = the
/// callee returned normally, 1 = it threw). The thrown value, when present, is
/// packed as an object handle for the JIT frame to route to a catch (a later
/// slice) — today it is surfaced so the status channel is exercised end to end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct BridgeOutcome {
    pub packed: u64,
    pub status: u32,
    /// The (tag, payload) of an `any` result, which does not fit `packed`.
    pub carrier: Option<(u64, u64)>,
}

pub(crate) const STATUS_RETURNED: u32 = 0;
pub(crate) const STATUS_THREW: u32 = 1;

/// Run an ineligible callee `rid` of `scope`'s module on the current heap, with
/// its arguments supplied packed in the shim ABI (one `u64` per JIT value, in
/// declaration order, matching the callee's parameter kinds). Returns the packed
/// result and a status. A VM fault (not a catchable throw) propagates as `Err`.
///
/// Must run with a heap installed (the caller's JIT frame heap). Arguments are
/// unpacked and the result packed in short heap borrows that never overlap the
/// interpreter call, which manages the heap itself.
pub(crate) fn bridge_call(
    module: &Module,
    loader: Option<&ModuleLoader>,
    output: &mut dyn Output,
    rid: u32,
    packed_args: &[u64],
) -> Result<BridgeOutcome, RunError> {
    let method = module
        .tables
        .method_defs
        .get(rid as usize - 1)
        .ok_or(RunError::BadToken)?;
    let body = read_body(&module.code, method.body_offset)
        .map_err(|e| RunError::Malformed(e.to_string()))?;
    let param_count = body.param_count as usize;
    let param_kinds: Vec<JitKind> = body.local_kinds[..param_count]
        .iter()
        .map(|&byte| JitKind::from_byte(byte))
        .collect();
    // One word per scalar or reference, two (tag, payload) per `any`.
    let words: usize = param_kinds
        .iter()
        .map(|&kind| if kind == JitKind::Other { 2 } else { 1 })
        .sum();
    if packed_args.len() != words {
        return Err(RunError::BadToken);
    }
    let return_kind = if body.returns_value {
        Some(JitKind::from_byte(body.return_kind))
    } else {
        None
    };

    // Unpack arguments in a short heap borrow (no overlap with the interpreter
    // call below, which borrows the heap itself).
    let heap = zun_gc::current_heap_ptr().ok_or(RunError::BadToken)?;
    let args: Vec<Value> = unpack_words(packed_args, &param_kinds, unsafe { &*heap });

    match run_method_on_running_interp(module, loader, rid, args, output) {
        Ok(result) => {
            let heap = zun_gc::current_heap_ptr().ok_or(RunError::BadToken)?;
            let (packed, carrier) = match return_kind {
                Some(JitKind::Other) => (0, Some(pack_any(&result, unsafe { &mut *heap }))),
                // A `Function` return is the one kind `pack_value` cannot
                // coerce: the slot is one word holding a method rid, so a
                // closure, a bound function or a built-in method would be
                // returned as a different callable. Every other kind it
                // converts itself, so only this one refuses.
                Some(JitKind::Function) if !crate::jit_hook::packs_into(&result, JitKind::Function) => {
                    return Err(RunError::BadToken);
                }
                Some(kind) => (pack_value(&result, kind, unsafe { &mut *heap }), None),
                None => (0, None),
            };
            Ok(BridgeOutcome {
                packed,
                status: STATUS_RETURNED,
                carrier,
            })
        }
        // A catchable throw becomes a status the JIT frame can route; the thrown
        // object is packed as its handle.
        Err(RunError::Thrown(value)) => {
            let packed = thrown_word(value);
            Ok(BridgeOutcome {
                packed,
                status: STATUS_THREW,
                carrier: None,
            })
        }
        Err(other) => Err(other),
    }
}

/// Invoke a concrete function value (`handle`) through its `CallIndirect`
/// dispatch on the current heap, with the call's explicit arguments supplied
/// packed in the shim ABI (one `u64` per JIT value, in source order, WITHOUT the
/// hidden closure-environment slot — [`run_function_on_current_heap_bare`]
/// prepends that from the handle). Returns the packed result and a status.
///
/// This is the closure-aware counterpart of [`bridge_call`]: the handle may hold
/// a captured environment (`environment() == Some(..)`), which the one-word rid
/// dispatch of [`bridge_call`] cannot carry. Only the concrete function values a
/// JIT `CallIndirect` can reach are handled (plain and closure); dynamic and
/// bound function values stay on Tier 0 and never arrive here.
///
/// `expected_rid` is the call site's `CallIndirect` token rid, or 0 to make no
/// claim. A concrete token is a monomorphism assertion, and Tier 0 enforces it
/// (`handle.method_rid() == token.rid()`) before dispatching. The bridge makes
/// the same check, because the JIT derived this call's argument count and
/// parameter kinds from the *token* while dispatch happens on the handle: if
/// the two could differ, a mismatched arity would be interpreted against the
/// wrong frame and only a word-count coincidence would stand in the way.
pub(crate) fn bridge_call_indirect(
    module: &Module,
    loader: Option<&ModuleLoader>,
    output: &mut dyn Output,
    handle: zun_core::FunctionHandle,
    packed_user_args: &[u64],
    expected_rid: u32,
) -> Result<BridgeOutcome, RunError> {
    let rid = handle.method_rid();
    if expected_rid != 0 && rid != expected_rid {
        return Err(RunError::BadToken);
    }
    let method = module
        .tables
        .method_defs
        .get(rid as usize - 1)
        .ok_or(RunError::BadToken)?;
    let body = read_body(&module.code, method.body_offset)
        .map_err(|e| RunError::Malformed(e.to_string()))?;
    // The closure environment, when present, is the target method's hidden first
    // parameter (local 0); the JIT passes only the explicit arguments after it.
    let env_offset = usize::from(handle.environment().is_some());
    let total_params = body.param_count as usize;
    if total_params < env_offset {
        return Err(RunError::BadToken);
    }
    let user_param_kinds: Vec<JitKind> = body.local_kinds[env_offset..total_params]
        .iter()
        .map(|&byte| JitKind::from_byte(byte))
        .collect();
    let words: usize = user_param_kinds
        .iter()
        .map(|&kind| if kind == JitKind::Other { 2 } else { 1 })
        .sum();
    if words != packed_user_args.len() {
        return Err(RunError::BadToken);
    }
    let return_kind = body
        .returns_value
        .then(|| JitKind::from_byte(body.return_kind));

    // Unpack arguments in a short heap borrow that never overlaps the
    // interpreter call below (which borrows the heap itself).
    let heap = zun_gc::current_heap_ptr().ok_or(RunError::BadToken)?;
    let args: Vec<Value> = unpack_words(packed_user_args, &user_param_kinds, unsafe { &*heap });

    match run_function_on_current_heap_bare(module, loader, handle, args, output) {
        Ok(result) => {
            let heap = zun_gc::current_heap_ptr().ok_or(RunError::BadToken)?;
            let (packed, carrier) = match return_kind {
                Some(JitKind::Other) => (0, Some(pack_any(&result, unsafe { &mut *heap }))),
                // A `Function` return is the one kind `pack_value` cannot
                // coerce: the slot is one word holding a method rid, so a
                // closure, a bound function or a built-in method would be
                // returned as a different callable. Every other kind it
                // converts itself, so only this one refuses.
                Some(JitKind::Function) if !crate::jit_hook::packs_into(&result, JitKind::Function) => {
                    return Err(RunError::BadToken);
                }
                Some(kind) => (pack_value(&result, kind, unsafe { &mut *heap }), None),
                None => (0, None),
            };
            Ok(BridgeOutcome {
                packed,
                status: STATUS_RETURNED,
                carrier,
            })
        }
        Err(RunError::Thrown(value)) => {
            let packed = thrown_word(value);
            Ok(BridgeOutcome {
                packed,
                status: STATUS_THREW,
                carrier: None,
            })
        }
        Err(other) => Err(other),
    }
}

/// Execution context the `extern "C"` bridge entry reads to reach the
/// interpreter. The pointers are lifetime-erased; [`BridgeScope`] installs them
/// for the duration of a JIT call and restores the previous value on drop, so
/// they are valid whenever bridged code can run.
#[derive(Clone, Copy)]
struct BridgeContext {
    module: *const Module,
    loader: Option<*const ModuleLoader>,
    output: *mut (dyn Output + 'static),
}

thread_local! {
    static BRIDGE_CONTEXT: RefCell<Option<BridgeContext>> = const { RefCell::new(None) };
    /// Set to a thrown object's handle (nonzero) when a bridged callee throws;
    /// 0 means no pending exception. The JIT reads it after a call to decide
    /// whether to route to a catch or propagate; the interpreter consults it
    /// (via `JitHook::take_pending_exception`) after a hooked JIT call.
    static PENDING_EXCEPTION: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// An uncatchable run error raised by compiled code (see [`park_fault`]).
    /// While set, the pending-exception slot holds [`FAULT_SENTINEL`] so every compiled
    /// frame unwinds, and no handler may claim it.
    static PENDING_FAULT: RefCell<Option<RunError>> = const { RefCell::new(None) };
}

/// The value the pending-exception slot holds while a fault is pending: nonzero so the
/// compiled post-call checks unwind, and never a valid object handle.
const FAULT_SENTINEL: u64 = zun_codegen::PENDING_FAULT_SENTINEL;

/// Record a thrown object handle as the pending exception (set by the bridge
/// wrapper when a bridged callee throws).
pub(crate) fn set_pending_exception(handle: u64) {
    root_pending_slot();
    PENDING_EXCEPTION.with(|slot| slot.set(handle));
}

thread_local! {
    /// Whether this thread's pending-exception slot is registered as a GC root.
    static PENDING_ROOTED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Register the pending-exception slot with the collector, once per thread.
///
/// The slot holds the thrown object's *address* while the exception is pending,
/// and the collector moves objects, so it is both a root and a word to rewrite.
/// [`FAULT_SENTINEL`] is not an address and is skipped by both callbacks. The
/// registration lives as long as the thread (the slot is a thread-local, so its
/// address is stable), which is why the scope is forgotten instead of stored.
pub(crate) fn root_pending_slot() {
    if PENDING_ROOTED.with(|rooted| rooted.replace(true)) {
        return;
    }
    unsafe fn append(owner: *mut (), roots: &mut Vec<zun_gc::Obj>) {
        // SAFETY: `owner` is the thread-local slot word, valid for the thread's life.
        let word = unsafe { *(owner as *const u64) };
        if word > FAULT_SENTINEL {
            // SAFETY: a nonzero, non-sentinel slot word is a live object's address.
            roots.push(unsafe { zun_gc::Obj::from_addr(word as *mut u64) });
        }
    }
    unsafe fn rewrite(owner: *mut (), relocation: &zun_gc::RelocationMap) {
        let slot = owner as *mut u64;
        // SAFETY: as in `append`; nothing else accesses the slot during a collection.
        let word = unsafe { *slot };
        if word > FAULT_SENTINEL {
            // SAFETY: as above.
            unsafe { *slot = relocation.relocate_address(word as usize) as u64 };
        }
    }
    let owner = PENDING_EXCEPTION.with(|slot| slot.as_ptr()).cast::<()>();
    // SAFETY: the slot outlives every collection on this thread, and only this
    // thread's compiled code and bridge write it, never during a collection.
    let scope = unsafe { zun_gc::ExternalRootScope::enter(owner, append, rewrite) };
    std::mem::forget(scope);
}

/// Address of the per-thread pending-exception slot, for the JIT to load after a
/// call. Stable for the thread's life; the JIT runs on the thread that built it.
pub(crate) fn pending_slot_addr() -> u64 {
    root_pending_slot();
    PENDING_EXCEPTION.with(|slot| slot.as_ptr() as u64)
}

/// The bridge wiring handed to [`zun_codegen::Jit`]: the two `extern "C"` entry
/// points and this thread's pending-exception slot address.
pub(crate) fn bridge_config() -> zun_codegen::BridgeConfig {
    zun_codegen::BridgeConfig {
        call_interp: zun_jit_call_interp as *const u8,
        call_indirect: zun_jit_call_indirect as *const u8,
        call_virtual: zun_jit_call_virtual as *const u8,
        route_pending: zun_jit_route_pending as *const u8,
        null_deref: zun_jit_null_deref as *const u8,
        dyn_access: zun_jit_dyn_access as *const u8,
        cast_class: zun_jit_cast_class as *const u8,
        call_builtin: zun_jit_call_builtin as *const u8,
        foreign_access: zun_jit_foreign_access as *const u8,
        pending_slot_addr: pending_slot_addr(),
    }
}

/// Route a pending exception against a same-frame catch of type `catch_type_rid`.
/// Returns the thrown object handle and CLEARS the pending slot when the throw is
/// caught by that type (the JIT then branches to the catch with the object);
/// returns 0 (leaving any pending throw set to propagate) when there is no
/// pending throw or it does not match. The exception type is read from the
/// object header; the hierarchy comes from the installed bridge context's module.
pub(crate) extern "C" fn zun_jit_route_pending(catch_type_rid: i64) -> i64 {
    // A fault is not an exception: no handler claims it, it keeps unwinding.
    if PENDING_FAULT.with(|fault| fault.borrow().is_some()) {
        return 0;
    }
    let handle = PENDING_EXCEPTION.with(|slot| slot.get());
    if handle == 0 {
        return 0;
    }
    let type_rid = unsafe { zun_gc::Obj::from_addr(handle as *mut u64) }.typedef_rid();
    let Some(context) = BRIDGE_CONTEXT.with(|cell| *cell.borrow()) else {
        return 0;
    };
    let module = unsafe { &*context.module };
    if zun_module::type_is_caught(module, type_rid, catch_type_rid as u32) {
        PENDING_EXCEPTION.with(|slot| slot.set(0));
        handle as i64
    } else {
        0
    }
}

/// Raise the `TypeError` for a null dereference in compiled code: build the same
/// error the interpreter throws and leave it pending, so the JIT frame's post-call
/// check routes it to a catch or out of the frame like a bridged callee's throw.
pub(crate) extern "C" fn zun_jit_null_deref(kind: i64, rid: i64, caller_sp: usize, caller_fp: usize) {
    // Building the error runs interpreter code, which can collect.
    let _frame = unsafe { zun_gc::SuspendedFrameScope::enter_at_call(caller_sp, caller_fp) };
    let Some(context) = BRIDGE_CONTEXT.with(|cell| *cell.borrow()) else {
        return;
    };
    let module = unsafe { &*context.module };
    let loader = context.loader.map(|loader| unsafe { &*loader });
    let output = unsafe { &mut *context.output };
    if let Some(handle) = zun_interp::null_dereference_error_on_current_heap(
        module,
        loader,
        output,
        kind as u32,
        rid as u32,
    ) {
        set_pending_exception(handle);
    }
}

/// The cold path of `castclass`: the inline layout test could not prove the value is
/// an instance of `target_rid` (or `null`), so Tier 0's own check runs here
/// ([`zun_interp::cast_class_on_current_heap`]). `(tag, payload)` is the value as an
/// `any` carrier; compiled code passes a typed reference as an object tag.
///
/// Returns the object address (0 for `null`) when the cast holds. A failing cast leaves
/// the `TypeError` Tier 0 throws in the pending slot and returns 0, for the frame's
/// post-call check to route. Building that error runs interpreter code, which can
/// collect, so the calling frame is published first.
pub(crate) extern "C" fn zun_jit_cast_class(
    tag: u64,
    payload: u64,
    target_rid: u64,
    caller_sp: usize,
    caller_fp: usize,
) -> u64 {
    let _frame = unsafe { zun_gc::SuspendedFrameScope::enter_at_call(caller_sp, caller_fp) };
    let context = BRIDGE_CONTEXT
        .with(|cell| *cell.borrow())
        .expect("bridge context must be installed before bridged code runs");
    let module = unsafe { &*context.module };
    let loader = context.loader.map(|loader| unsafe { &*loader });
    let output = unsafe { &mut *context.output };
    // Tier 0 reads an object-tagged carrier with no address as a corrupt value, not a
    // wrong class: a fault, never a catchable `TypeError`.
    if tag == zun_core::AnyTag::Object as u64 && payload == 0 {
        park_fault(RunError::BadToken);
        return 0;
    }
    let heap = zun_gc::current_heap_ptr().expect("a heap is installed while compiled code runs");
    let value = unpack_any(tag, payload, unsafe { &*heap });
    match zun_interp::cast_class_on_current_heap(module, loader, output, value, target_rid as u32) {
        Ok(Value::Object(object)) => object.addr() as u64,
        Ok(_) => 0,
        Err(RunError::Thrown(value)) => {
            park_thrown(value);
            0
        }
        Err(other) => {
            park_fault(other);
            0
        }
    }
}

/// Park a value a dynamic access threw so every compiled frame unwinds and the
/// interpreter that entered compiled code re-throws it.
///
/// The pending-exception channel carries object addresses, so an object goes
/// through it and is caught by compiled handlers like any other throw. A value
/// that is not an object (`throw "x"`, `throw 1`) has no address: it travels as
/// `RunError::Thrown` in the fault slot, which no compiled handler claims and
/// which the interpreter delivers as an ordinary throw (see the report: a
/// compiled `catch` between the throw and the interpreter does not see it).
fn park_thrown(value: Value) {
    let value = match value {
        Value::Any(any) => zun_gc::with_current_heap(|heap| Value::unbox_any(any, heap))
            .unwrap_or(Value::Any(any)),
        other => other,
    };
    match value {
        Value::Object(object) => set_pending_exception(object.addr() as u64),
        other => park_fault(RunError::Thrown(other)),
    }
}

/// The pending-slot word for a value a bridged callee threw: an object travels as its
/// address; any other value (`throw "x"`, `throw 1`) has none, so it is parked as a fault
/// and the word is [`FAULT_SENTINEL`]. A `0` here would read as "nothing pending" and
/// the throw would vanish, the caller carrying on with the callee's dummy result.
fn thrown_word(value: Value) -> u64 {
    match value {
        Value::Object(object) => object.addr() as u64,
        other => {
            park_fault(RunError::Thrown(other));
            FAULT_SENTINEL
        }
    }
}

/// Park an uncatchable error and leave the slot at the fault sentinel.
fn park_fault(error: RunError) {
    root_pending_fault();
    PENDING_FAULT.with(|fault| *fault.borrow_mut() = Some(error));
    set_pending_exception(FAULT_SENTINEL);
}

thread_local! {
    /// Whether the fault slot is registered as a GC root on this thread.
    static FAULT_ROOTED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// A fault can carry a thrown function value, whose closure environment is a managed
/// reference. Register the fault slot with the collector, once per thread, so that
/// environment is kept and rewritten while the throw unwinds.
fn root_pending_fault() {
    if FAULT_ROOTED.with(|rooted| rooted.replace(true)) {
        return;
    }
    unsafe fn append(owner: *mut (), roots: &mut Vec<zun_gc::Obj>) {
        // SAFETY: `owner` is the thread-local fault cell, valid for the thread's life.
        let fault = unsafe { &*(owner as *const RefCell<Option<RunError>>) };
        let Ok(fault) = fault.try_borrow() else { return };
        if let Some(RunError::Thrown(Value::Function(handle))) = &*fault {
            if let Some(address) = handle.environment() {
                // SAFETY: an environment address is a live object.
                roots.push(unsafe { zun_gc::Obj::from_addr(address as *mut u64) });
            }
        }
    }
    unsafe fn rewrite(owner: *mut (), relocation: &zun_gc::RelocationMap) {
        // SAFETY: as in `append`; nothing else touches the cell during a collection.
        let fault = unsafe { &*(owner as *const RefCell<Option<RunError>>) };
        let Ok(mut fault) = fault.try_borrow_mut() else { return };
        if let Some(RunError::Thrown(value)) = fault.as_mut() {
            value.rewrite_managed_reference(relocation);
        }
    }
    let owner = PENDING_FAULT.with(|fault| fault.as_ptr()).cast::<()>();
    // SAFETY: the cell outlives every collection on this thread.
    let scope = unsafe { zun_gc::ExternalRootScope::enter(owner, append, rewrite) };
    std::mem::forget(scope);
}

/// Take and clear the pending fault, if any (clearing the slot with it).
pub(crate) fn take_pending_fault() -> Option<RunError> {
    let fault = PENDING_FAULT.with(|fault| fault.borrow_mut().take())?;
    set_pending_exception(0);
    Some(fault)
}

/// Take and clear the pending exception handle, if any.
pub(crate) fn take_pending_exception() -> Option<u64> {
    PENDING_EXCEPTION.with(|slot| {
        let handle = slot.get();
        if handle != 0 {
            slot.set(0);
            Some(handle)
        } else {
            None
        }
    })
}

/// Install the bridge execution context for the current thread, restoring the
/// previous one when dropped. Must wrap any JIT execution that can reach a
/// bridged call; the borrowed `module`/`loader`/`output` must outlive the guard.
pub(crate) struct BridgeScope {
    previous: Option<BridgeContext>,
}

impl BridgeScope {
    pub(crate) fn enter(
        module: &Module,
        loader: Option<&ModuleLoader>,
        output: &mut dyn Output,
    ) -> Self {
        // Erase the output's lifetime; the guard's Drop clears the context before
        // the borrow can end (the caller must keep the borrows alive until then).
        let output: *mut (dyn Output + 'static) =
            unsafe { std::mem::transmute::<*mut dyn Output, *mut (dyn Output + 'static)>(output) };
        let context = BridgeContext {
            module,
            loader: loader.map(|loader| loader as *const ModuleLoader),
            output,
        };
        let previous = BRIDGE_CONTEXT.with(|cell| cell.borrow_mut().replace(context));
        BridgeScope { previous }
    }
}

impl Drop for BridgeScope {
    fn drop(&mut self) {
        BRIDGE_CONTEXT.with(|cell| *cell.borrow_mut() = self.previous);
    }
}

/// Write the result carrier of a bridged call returning an `any` right after the
/// argument words of the caller's outgoing buffer (which the caller sized for it
/// and reads straight after the call, before anything can collect).
fn write_result_carrier(args_ptr: *const u64, argc: i64, carrier: Option<(u64, u64)>) {
    let Some((tag, payload)) = carrier else {
        return;
    };
    let base = args_ptr as *mut u64;
    unsafe {
        base.add(argc.max(0) as usize).write(tag);
        base.add(argc.max(0) as usize + 1).write(payload);
    }
}

/// The `extern "C"` entry JIT code calls for a bridged call. Reads the installed
/// context, runs the ineligible callee via [`bridge_call`], and returns the
/// packed result. Only non-throwing callees are bridged (eligibility guarantees
/// it), so a throw cannot occur here; a VM fault returns 0 (the callee cannot
/// fault on valid input, and faults are abort-level in both tiers).
pub(crate) extern "C" fn zun_jit_call_interp(
    rid: i64,
    args_ptr: *const u64,
    argc: i64,
    caller_sp: usize,
    caller_fp: usize,
) -> u64 {
    // The interpreter this call enters can collect: publish the calling compiled
    // frame so the collection scans it and every compiled caller above it.
    let _frame = unsafe { zun_gc::SuspendedFrameScope::enter_at_call(caller_sp, caller_fp) };
    // Copy the context out and drop the borrow before re-entering the
    // interpreter (which could, in principle, reach another bridged call).
    let context = BRIDGE_CONTEXT
        .with(|cell| *cell.borrow())
        .expect("bridge context must be installed before bridged code runs");
    let module = unsafe { &*context.module };
    let loader = context.loader.map(|loader| unsafe { &*loader });
    let output = unsafe { &mut *context.output };
    let args: &[u64] = if argc > 0 {
        unsafe { std::slice::from_raw_parts(args_ptr, argc as usize) }
    } else {
        &[]
    };
    match bridge_call(module, loader, output, rid as u32, args) {
        Ok(outcome) => {
            if outcome.status == STATUS_THREW {
                // Record the thrown object; the JIT frame's post-call check
                // routes it (to a catch, or out of the frame).
                set_pending_exception(outcome.packed);
                0
            } else {
                write_result_carrier(args_ptr, argc, outcome.carrier);
                outcome.packed
            }
        }
        // Park the fault so the frame's post-call check raises it, as
        // `zun_jit_call_indirect` does and as every other host helper does.
        // Returning a bare 0 handed the compiled caller a result that was never
        // computed, with nothing recorded anywhere: a wrong answer rather than a
        // failure. Reached for a `RunError` the interpreter cannot express as a
        // throw, such as a bad token.
        Err(error) => {
            park_fault(error);
            0
        }
    }
}

/// Whether the method a virtual slot resolved to can be called with the arguments
/// packed for the static callee: the same parameter kinds and the same return shape,
/// which is what a well-typed virtual call guarantees and what the packed words are
/// laid out for. `Err` carries the reason.
fn virtual_target_matches_static(
    module: &Module,
    static_rid: u32,
    target_rid: u32,
) -> Result<(), String> {
    let body_of = |rid: u32| {
        let method = module
            .tables
            .method_defs
            .get((rid as usize).wrapping_sub(1))
            .ok_or_else(|| format!("method {rid} does not exist"))?;
        read_body(&module.code, method.body_offset).map_err(|e| e.to_string())
    };
    let (static_body, target_body) = (body_of(static_rid)?, body_of(target_rid)?);
    let params = |body: &zun_module::MethodBody<'_>| {
        body.local_kinds[..body.param_count as usize].to_vec()
    };
    if static_body.param_count != target_body.param_count {
        return Err(format!(
            "virtual call expects {} arguments, the receiver's method takes {}",
            static_body.param_count, target_body.param_count
        ));
    }
    if params(&static_body) != params(&target_body)
        || static_body.returns_value != target_body.returns_value
        || (static_body.returns_value && static_body.return_kind != target_body.return_kind)
    {
        return Err("virtual call and the receiver's method differ in signature".into());
    }
    Ok(())
}

/// The `extern "C"` entry for the cold path of a compiled `callvirt`: the vtable slot
/// the receiver's type holds has no compiled code, so the receiver's own
/// implementation (`target_rid`, read at run time from the table beside the code
/// pointer) runs on the interpreter, exactly as the interpreter's `CallVirt` would
/// dispatch it. The arguments are packed for the *static* callee, so a target whose
/// signature differs is not called: the failure the interpreter raises for an
/// unresolvable or mismatched target is parked as a fault and every compiled frame
/// unwinds to the host.
pub(crate) extern "C" fn zun_jit_call_virtual(
    static_rid: i64,
    target_rid: i64,
    args_ptr: *const u64,
    argc: i64,
    caller_sp: usize,
    caller_fp: usize,
) -> u64 {
    let context = BRIDGE_CONTEXT
        .with(|cell| *cell.borrow())
        .expect("bridge context must be installed before bridged code runs");
    let module = unsafe { &*context.module };
    if target_rid == 0 {
        // `resolve_virtual` finds no implementation: the interpreter's `BadToken`.
        park_fault(RunError::BadToken);
        return 0;
    }
    if let Err(why) = virtual_target_matches_static(module, static_rid as u32, target_rid as u32) {
        park_fault(RunError::Malformed(why));
        return 0;
    }
    zun_jit_call_interp(target_rid, args_ptr, argc, caller_sp, caller_fp)
}


#[cfg(test)]
thread_local! {
    /// How many times compiled code entered the indirect bridge on this thread: a
    /// concrete `call.indirect` lowered natively never does, so a test reads this
    /// to tell the two lowerings apart.
    pub(crate) static INDIRECT_BRIDGE_CALLS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// The `extern "C"` entry JIT code calls for a `CallIndirect` on a concrete
/// function value. `identity`/`environment` are the two carrier words of a
/// [`zun_core::FunctionHandle`] (see `FunctionHandle::to_carrier_words`): the
/// JIT reconstructs the handle so a captured environment reaches the callee.
/// Reads the installed context, dispatches via [`bridge_call_indirect`], and
/// returns the packed result; a propagated throw is recorded like
/// [`zun_jit_call_interp`].
pub(crate) extern "C" fn zun_jit_call_indirect(
    identity: i64,
    environment: i64,
    args_ptr: *const u64,
    argc: i64,
    expected_rid: i64,
    caller_sp: usize,
    caller_fp: usize,
) -> u64 {
    #[cfg(test)]
    INDIRECT_BRIDGE_CALLS.with(|calls| calls.set(calls.get() + 1));
    let _frame = unsafe { zun_gc::SuspendedFrameScope::enter_at_call(caller_sp, caller_fp) };
    let handle = zun_core::FunctionHandle::from_carrier_words(identity as u64, environment as u64);
    let context = BRIDGE_CONTEXT
        .with(|cell| *cell.borrow())
        .expect("bridge context must be installed before bridged code runs");
    let module = unsafe { &*context.module };
    let loader = context.loader.map(|loader| unsafe { &*loader });
    let output = unsafe { &mut *context.output };
    let args: &[u64] = if argc > 0 {
        unsafe { std::slice::from_raw_parts(args_ptr, argc as usize) }
    } else {
        &[]
    };
    match bridge_call_indirect(module, loader, output, handle, args, expected_rid as u32) {
        Ok(outcome) => {
            if outcome.status == STATUS_THREW {
                set_pending_exception(outcome.packed);
                0
            } else {
                write_result_carrier(args_ptr, argc, outcome.carrier);
                outcome.packed
            }
        }
        // A fault (the token's rid does not name the handle's method, an arity
        // mismatch) is the interpreter's own error. Park it so the frame's
        // post-call check raises it, as every other host helper does; returning 0
        // would hand the compiled caller a result that was never computed.
        Err(error) => {
            park_fault(error);
            0
        }
    }
}

/// The `extern "C"` entry JIT code calls for one named dynamic member access (`lddyn` /
/// `stdyn`). `site` encodes the access (see `zun_codegen::translate::dynamic`), `buffer`
/// holds the receiver, the value and the result as `(tag, payload)` word pairs.
///
/// The access is answered by the interpreter's own arms on the interpreter that entered
/// compiled code, so every receiver kind behaves as it does in Tier 0. A throw is
/// parked for the frame's post-call check; the result words are zero then.
pub(crate) extern "C" fn zun_jit_dyn_access(
    site: i64,
    buffer: *mut u64,
    caller_sp: usize,
    caller_fp: usize,
) {
    use zun_codegen::{DYN_BUF_RECEIVER_WORD as RECV, DYN_BUF_RESULT_WORD as RESULT, DYN_BUF_VALUE_WORD as VALUE, DYN_BUF_WORDS, DYN_SITE_NAME_SHIFT as NAME_SHIFT, DYN_SITE_OBJECT_RECEIVER as OBJECT_RECEIVER, DYN_SITE_STORE as STORE};
    // SAFETY: the compiled caller passes its own `DYN_BUF_WORDS`-word stack buffer.
    let words = unsafe { std::slice::from_raw_parts_mut(buffer, DYN_BUF_WORDS) };
    words[RESULT] = 0;
    words[RESULT + 1] = 0;
    // The interpreter this call enters can collect: publish the calling compiled frame so
    // the collection scans it and every compiled caller above it.
    let _frame = unsafe { zun_gc::SuspendedFrameScope::enter_at_call(caller_sp, caller_fp) };
    let context = BRIDGE_CONTEXT
        .with(|cell| *cell.borrow())
        .expect("bridge context must be installed before bridged code runs");
    let module = unsafe { &*context.module };
    let loader = context.loader.map(|loader| unsafe { &*loader });
    let output = unsafe { &mut *context.output };
    let heap = zun_gc::current_heap_ptr().expect("a heap is installed while compiled code runs");
    let (receiver, value) = {
        let heap = unsafe { &*heap };
        let receiver = if site & OBJECT_RECEIVER != 0 {
            unpack_value(words[RECV + 1], Some(JitKind::Object), heap)
        } else {
            unpack_any(words[RECV], words[RECV + 1], heap)
        };
        let value = (site & STORE != 0).then(|| unpack_any(words[VALUE], words[VALUE + 1], heap));
        (receiver, value)
    };
    let access = if site & STORE != 0 {
        zun_interp::DynamicAccess::Store
    } else {
        zun_interp::DynamicAccess::Load
    };
    let name = (site >> NAME_SHIFT) as u32;
    match zun_interp::dynamic_member_access(module, loader, output, access, name, receiver, value) {
        Ok(result) => {
            let heap = zun_gc::current_heap_ptr().expect("a heap is installed while compiled code runs");
            let (tag, payload) = pack_any_cell(&result, unsafe { &mut *heap });
            words[RESULT] = tag;
            words[RESULT + 1] = payload;
        }
        Err(RunError::Thrown(value)) => park_thrown(value),
        Err(other) => park_fault(other),
    }
}

/// The `extern "C"` entry JIT code calls for a field access or a method call on an
/// object the static class does not describe (see `zun_codegen::translate::layout`):
/// an instance of another class or a plain object that came through an `any`. The
/// interpreter does it by name. What comes back is converted to the kind the
/// compiled code holds, since a machine slot has no room for anything else.
pub(crate) extern "C" fn zun_jit_foreign_access(
    op: i64,
    rid: i64,
    args_ptr: *const u64,
    argc: i64,
    caller_sp: usize,
    caller_fp: usize,
) -> u64 {
    let _frame = unsafe { zun_gc::SuspendedFrameScope::enter_at_call(caller_sp, caller_fp) };
    let context = BRIDGE_CONTEXT
        .with(|cell| *cell.borrow())
        .expect("bridge context must be installed before bridged code runs");
    let module = unsafe { &*context.module };
    let loader = context.loader.map(|loader| unsafe { &*loader });
    let output = unsafe { &mut *context.output };
    // SAFETY: the compiled caller passes `argc` packed words (at least the object).
    let words = unsafe { std::slice::from_raw_parts(args_ptr, argc as usize) };
    let rid = rid as u32;
    let heap = || zun_gc::current_heap_ptr().expect("a heap is installed while compiled code runs");
    let (answer, kind) = if op == zun_codegen::FOREIGN_CALL {
        let method = &module.tables.method_defs[rid as usize - 1];
        let body = read_body(&module.code, method.body_offset).expect("a verified body");
        let kinds: Vec<JitKind> = body.local_kinds[..body.param_count as usize]
            .iter()
            .map(|&byte| JitKind::from_byte(byte))
            .collect();
        let mut args = unpack_words(words, &kinds, unsafe { &*heap() });
        let name = module.strings.get(method.name);
        args.insert(1, Value::Str(name.into()));
        let native = format!("dynamicCall{}", args.len() - 2);
        let answer = match zun_natives::resolve("collections", &native) {
            Some((id, _)) => zun_interp::builtin_call(module, loader, output, id, args),
            None => Err(RunError::Malformed(format!("no dynamic call of `{name}`"))),
        };
        (answer, body.returns_value.then(|| JitKind::from_byte(body.return_kind)))
    } else {
        let field = &module.tables.field_defs[rid as usize - 1];
        let kind = JitKind::from_byte(field.kind);
        let store = op == zun_codegen::FOREIGN_STORE;
        let kinds: &[JitKind] = if store { &[JitKind::Object, kind] } else { &[JitKind::Object] };
        let mut args = unpack_words(words, kinds, unsafe { &*heap() });
        let value = store.then(|| args.pop()).flatten();
        let receiver = args.pop().unwrap_or(Value::Void);
        let access = if store {
            zun_interp::DynamicAccess::Store
        } else {
            zun_interp::DynamicAccess::Load
        };
        let answer = if module.strings.get(field.name).starts_with('#') {
            Err(RunError::Native(
                "TypeError: Cannot access a private member of an object whose class did not declare it"
                    .into(),
            ))
        } else {
            let name = field.name.0;
            zun_interp::dynamic_member_access(module, loader, output, access, name, receiver, value)
        };
        (answer, (!store).then_some(kind))
    };
    match (answer, kind) {
        (Ok(_), None) => 0,
        (Ok(value), Some(JitKind::Other)) => {
            write_result_carrier(args_ptr, argc, Some(pack_any(&value, unsafe { &mut *heap() })));
            0
        }
        (Ok(value), Some(kind)) => {
            let value = slot_value(value, kind);
            // Unlike a call entry this is not gated by `packs_into`, and for a
            // `Function` slot the mismatch is unrepresentable rather than
            // coercible: one word is a method rid, so a closure, a bound
            // function or a built-in method would come back as a *different
            // callable*. Every other kind is coerced by `pack_value` itself
            // (`Void` through `as_number`, and so on), so only this one is
            // checked -- checking them all refuses reads that worked.
            if kind == JitKind::Function && !crate::jit_hook::packs_into(&value, kind) {
                park_fault(RunError::BadToken);
                return 0;
            }
            pack_value(&value, kind, unsafe { &mut *heap() })
        }
        (Err(RunError::Thrown(value)), _) => {
            park_thrown(value);
            0
        }
        (Err(other), _) => {
            park_fault(other);
            0
        }
    }
}

/// `value` as one a slot of `kind` can hold: converted for a number, a string or a
/// boolean, and `null` for a reference of another sort.
fn slot_value(value: Value, kind: JitKind) -> Value {
    let value = match value {
        Value::Any(any) => zun_gc::with_current_heap(|heap| Value::unbox_any(any, heap))
            .unwrap_or(Value::Void),
        other => other,
    };
    let number = |value: &Value| match value {
        Value::Float(n, _) => *n,
        Value::Int(n, _) => *n as f64,
        Value::Bool(flag) => f64::from(u8::from(*flag)),
        Value::Null => 0.0,
        Value::Str(text) => zun_core::js_string_to_number(text),
        _ => f64::NAN,
    };
    match kind {
        JitKind::Num(zun_il::NumKind::F64 | zun_il::NumKind::F32) => {
            Value::Float(number(&value), zun_il::NumKind::F64)
        },
        JitKind::Num(int) => Value::Int(number(&value) as i64, int),
        JitKind::Bool => Value::Bool(match &value {
            Value::Bool(flag) => *flag,
            Value::Void | Value::Null => false,
            Value::Str(text) => !text.is_empty(),
            Value::Object(_) | Value::Function(_) => true,
            other => number(other) != 0.0 && !number(other).is_nan(),
        }),
        JitKind::String => match value {
            Value::Str(text) => Value::Str(text),
            other => Value::Str(other.display().into()),
        },
        JitKind::Object => match value {
            Value::Object(object) => Value::Object(object),
            _ => Value::Null,
        },
        JitKind::Array => match value {
            Value::Object(object)
                if zun_gc::with_current_heap(|heap| heap.array_len(object).is_some()) =>
            {
                Value::Object(object)
            }
            _ => Value::Null,
        },
        JitKind::Function | JitKind::Other => Value::Void,
    }
}

/// The `extern "C"` entry JIT code calls for a `CallBuiltin` that has no specialised helper.
/// `site` is the native's id; `buffer` holds one `(kind, tag, payload)` triple per operand
/// followed by the result carrier (see `zun_codegen::builtin_arg_word`).
///
/// The call is answered by the interpreter's own builtin entry on the interpreter that entered
/// compiled code ([`zun_interp::builtin_call`]), so every native behaves as it does in Tier 0.
/// Each operand is rebuilt as the `Value` the interpreter's stack would hold: a typed operand
/// from its kind and raw bits, an `any` operand as its carrier. The result is boxed into an
/// `any` carrier by what the native actually returned (see [`pack_builtin_result`]). A throw is
/// parked for the frame's post-call check; the result words are zero then.
pub(crate) extern "C" fn zun_jit_call_builtin(
    site: i64,
    buffer: *mut u64,
    caller_sp: usize,
    caller_fp: usize,
) {
    use zun_codegen::{
        builtin_arg_word, builtin_buf_words, builtin_result_word, BUILTIN_ARG_KIND_WORD as KIND,
        BUILTIN_ARG_PAYLOAD_WORD as PAYLOAD, BUILTIN_ARG_TAG_WORD as TAG,
    };
    let id = site as u32;
    let argc = zun_natives::param_count(id);
    // SAFETY: the compiled caller passes its own stack buffer, sized for `argc` operands.
    let words = unsafe { std::slice::from_raw_parts_mut(buffer, builtin_buf_words(argc)) };
    let result = builtin_result_word(argc);
    words[result] = 0;
    words[result + 1] = 0;
    // The interpreter this call enters can collect: publish the calling compiled frame so
    // the collection scans it and every compiled caller above it.
    let _frame = unsafe { zun_gc::SuspendedFrameScope::enter_at_call(caller_sp, caller_fp) };
    let context = BRIDGE_CONTEXT
        .with(|cell| *cell.borrow())
        .expect("bridge context must be installed before bridged code runs");
    let module = unsafe { &*context.module };
    let loader = context.loader.map(|loader| unsafe { &*loader });
    let output = unsafe { &mut *context.output };
    let heap = zun_gc::current_heap_ptr().expect("a heap is installed while compiled code runs");
    let args: Vec<Value> = {
        let heap = unsafe { &*heap };
        (0..argc)
            .map(|index| {
                let base = builtin_arg_word(index);
                let kind = JitKind::from_byte(words[base + KIND] as u8);
                if kind == JitKind::Other {
                    unpack_any_operand(words[base + TAG], words[base + PAYLOAD])
                } else {
                    unpack_value(words[base + PAYLOAD], Some(kind), heap)
                }
            })
            .collect()
    };
    match zun_interp::builtin_call(module, loader, output, id, args) {
        Ok(value) => {
            let heap = zun_gc::current_heap_ptr().expect("a heap is installed while compiled code runs");
            let (tag, payload) = pack_builtin_result(&value, unsafe { &mut *heap });
            words[result] = tag;
            words[result + 1] = payload;
        }
        Err(RunError::Thrown(value)) => park_thrown(value),
        Err(other) => park_fault(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zun_interp::{run_method_on_current_heap_bare, CaptureOutput};

    /// A bridged scalar call returns the same value the interpreter would.
    #[test]
    fn bridges_a_scalar_call_on_the_current_heap() {
        let module = zun_compiler::compile(
            "function add(a: int, b: int): int { return a + b; } function main(): int { return 0; }",
        )
        .expect("compile");
        let loader = {
            let mut loader = ModuleLoader::new();
            loader.load_bytes("app", &module.write()).unwrap();
            loader
        };
        let scope = loader.get("app").unwrap();
        let rid = scope
            .module()
            .tables
            .method_defs
            .iter()
            .position(|m| scope.module().strings.get(m.name) == "add")
            .expect("add method") as u32
            + 1;

        let mut heap = zun_gc::Heap::new();
        let _scope = unsafe { zun_gc::HeapScope::enter(&mut heap as *mut _) };
        let mut output = CaptureOutput::default();
        // pack(19), pack(23) as i32 values.
        let outcome =
            bridge_call(scope.module(), Some(&loader), &mut output, rid, &[19, 23]).unwrap();
        assert_eq!(outcome.status, STATUS_RETURNED);
        assert_eq!(outcome.packed as i64, 42);
    }

    /// A callee that throws surfaces the throw as a status, not a hard error.
    #[test]
    fn bridges_a_throwing_call_as_a_status() {
        let module = zun_compiler::compile(
            "class Boom {} \
             function boom(n: int): int { if (n < 0) { throw new Boom(); } return n; } \
             function main(): int { return 0; }",
        )
        .expect("compile");
        let loader = {
            let mut loader = ModuleLoader::new();
            loader.load_bytes("app", &module.write()).unwrap();
            loader
        };
        let scope = loader.get("app").unwrap();
        let rid = scope
            .module()
            .tables
            .method_defs
            .iter()
            .position(|m| scope.module().strings.get(m.name) == "boom")
            .expect("boom method") as u32
            + 1;

        let mut heap = zun_gc::Heap::new();
        let _scope = unsafe { zun_gc::HeapScope::enter(&mut heap as *mut _) };
        let mut output = CaptureOutput::default();

        let ok = bridge_call(scope.module(), Some(&loader), &mut output, rid, &[7]).unwrap();
        assert_eq!((ok.status, ok.packed as i64), (STATUS_RETURNED, 7));

        let thrown = bridge_call(
            scope.module(),
            Some(&loader),
            &mut output,
            rid,
            &[(-1i64) as u64],
        )
        .unwrap();
        assert_eq!(thrown.status, STATUS_THREW);
    }

    /// End-to-end: a JIT-compiled method that calls an ineligible, non-throwing
    /// method (one using dynamic-object ops) is eligible via the bridge, and the
    /// bridged call routes through the interpreter to the same result.
    #[test]
    fn jit_bridges_a_call_to_an_ineligible_nonthrowing_callee() {
        let module = zun_compiler::compile(
            "function helper(n: int): int { let o: any = {}; o.v = n; return (o.v) as int; } \
             function caller(n: int): int { return helper(n) + 1; } \
             function main(): int { return 0; }",
        )
        .expect("compile");
        let loader = {
            let mut loader = ModuleLoader::new();
            loader.load_bytes("app", &module.write()).unwrap();
            loader
        };
        let scope = loader.get("app").unwrap();
        let find = |name: &str| {
            scope
                .module()
                .tables
                .method_defs
                .iter()
                .position(|m| scope.module().strings.get(m.name) == name)
                .expect("method") as u32
                + 1
        };
        let (helper_rid, caller_rid) = (find("helper"), find("caller"));

        let jit = unsafe { zun_codegen::Jit::compile_with_bridge(scope.module(), bridge_config()) }
            .expect("jit compiles with bridge");
        assert!(
            !jit.is_compiled(helper_rid),
            "the dynamic helper must stay on the interpreter"
        );
        assert!(
            jit.is_compiled(caller_rid),
            "caller should be JIT-eligible via the bridge to the ineligible helper"
        );

        let mut heap = zun_gc::Heap::new();
        let _hscope = unsafe { zun_gc::HeapScope::enter(&mut heap as *mut _) };
        let mut output = CaptureOutput::default();
        let _bridge = BridgeScope::enter(scope.module(), Some(&loader), &mut output);
        // caller(5) = helper(5) + 1 = 5 + 1 = 6.
        let result = jit
            .call_packed_with_heap(caller_rid, &[5], &mut heap)
            .expect("bridged call");
        assert_eq!(result as i64, 6);
    }

    /// An `any` argument crosses the bridge as two words and an `any` result
    /// comes back in the carrier written after the arguments. The compiled
    /// `caller` holds its own `any` across the bridged call while the interpreted
    /// callee allocates and collects, and the object must be found again, moved.
    #[test]
    fn jit_bridges_any_arguments_and_results_through_the_carrier() {
        let module = zun_compiler::compile_with_oxc(
            "class B { v: number = 0; w: number = 0; } \
             function churn(n: number): number { let t = 0; for (let i = 0; i < n; i++) { const p = new B(); p.v = i; t += p.v; } return t; } \
             function describe(a: any): any { churn(2000); if (a === null) { return 1.5; } return (a as B); } \
             function caller(a: any): any { const held: any = a; const r: any = describe(a); if (held === null) { return r; } return held; } \
             function main(): number { return 0; }",
            true,
        )
        .expect("compile");
        let loader = {
            let mut loader = ModuleLoader::new();
            loader.load_bytes("app", &module.write()).unwrap();
            loader
        };
        let scope = loader.get("app").unwrap();
        let find = |name: &str| {
            scope
                .module()
                .tables
                .method_defs
                .iter()
                .position(|m| scope.module().strings.get(m.name) == name)
                .expect("method") as u32
                + 1
        };
        let (describe_rid, caller_rid, b_type) = (find("describe"), find("caller"), {
            scope
                .module()
                .tables
                .type_defs
                .iter()
                .position(|t| scope.module().strings.get(t.name) == "B")
                .expect("class B") as u32
                + 1
        });
        // `describe` is held on the interpreter by the harness (it used to be refused on its
        // own, because Tier 1 had no checked cast), so `caller`'s call to it is bridged.
        let held_off: std::collections::HashSet<u32> = [describe_rid].into();
        let jit = unsafe {
            zun_codegen::Jit::compile_with_bridge_excluding(scope.module(), bridge_config(), &held_off)
        }
        .expect("jit compiles with bridge");
        assert!(
            !jit.is_compiled(describe_rid),
            "the held-off callee stays on the interpreter, so the call is bridged"
        );
        assert!(jit.is_compiled(caller_rid), "the caller compiles with an any signature");

        let mut heap = zun_gc::Heap::new();
        let object = heap.alloc(b_type, zun_gc::RuntimeKind::TypedInstance, 2);
        object.set_field(0, 99.0f64.to_bits());
        let before = object.addr() as usize;
        let _hscope = unsafe { zun_gc::HeapScope::enter(&mut heap as *mut _) };
        let mut output = CaptureOutput::default();
        let _bridge = BridgeScope::enter(scope.module(), Some(&loader), &mut output);
        let (tag, payload) = zun_codegen::JitAnyAbi::from_any(zun_core::Any::object(before)).raw_words();
        let result = jit
            .call_packed_any_with_heap(caller_rid, &[tag, payload], &mut heap)
            .expect("bridged any call");
        assert_eq!(result.tag, zun_core::AnyTag::Object as u64);
        assert_ne!(result.payload as usize, before, "the collections must have moved the object");
        let moved = unsafe { zun_gc::Obj::from_addr(result.payload as *mut u64) };
        assert_eq!(f64::from_bits(moved.field(0)), 99.0, "the same object, read through its new address");
        // A `null` argument comes back as the callee's number result.
        let (tag, payload) = zun_codegen::JitAnyAbi::from_any(zun_core::Any::null()).raw_words();
        let result = jit
            .call_packed_any_with_heap(caller_rid, &[tag, payload], &mut heap)
            .expect("bridged any call");
        assert_eq!(result.tag, zun_core::AnyTag::Float as u64);
        assert_eq!(f64::from_bits(result.payload), 1.5);
    }

    /// Mask the address Tier 0 prints for an object so two runs compare equal.
    fn mask_addresses(text: String) -> String {
        let mut out = String::new();
        let mut rest = text.as_str();
        while let Some(at) = rest.find("Obj(0x") {
            out.push_str(&rest[..at]);
            out.push_str("Obj(..)");
            let tail = &rest[at..];
            rest = &tail[tail.find(')').map_or(tail.len(), |end| end + 1)..];
        }
        out.push_str(rest);
        out
    }

    /// What one paired Tier 0 / bridged-JIT run observed.
    struct PairedRun {
        plain: (Vec<String>, Option<String>),
        jitted: (Vec<String>, Option<String>),
        defined: bool,
        /// Hook-global OSR transfers: any loop in the program counts.
        osr_transfers: u64,
        /// Per-loop OSR counts of the named method only.
        /// Interpreted back-edges the hook saw in the named method (and its clones).
        backedges: u64,
        loops: Vec<crate::jit_hook::OsrLoopReport>,
    }

    /// Run `src` on Tier 0 alone and again with the bridged JIT at the default
    /// threshold. With `hold_off_whole_method`, the named method is excluded from
    /// whole-method Tier 1 (as a harness input, not a trick in the source), so any
    /// native execution of its loops can only be on-stack replacement.
    fn paired_run(src: &str, method: &str, hold_off_whole_method: bool) -> PairedRun {
        let module = zun_compiler::compile_with_oxc(src, true).expect("compiles");
        let loaded = crate::load(&module.write()).expect("loads");
        let outcome = |out: CaptureOutput, result: Result<Value, RunError>| {
            (out.lines, result.err().map(|e| mask_addresses(e.to_string())))
        };
        let mut plain = CaptureOutput::default();
        let plain_result = zun_interp::run_with(&loaded, &mut plain, None);
        let plain = outcome(plain, plain_result.map(|_| Value::Void));

        let first = loaded
            .tables
            .method_defs
            .iter()
            .position(|m| loaded.strings.get(m.name) == method)
            .map(|i| i as u32 + 1)
            .expect("method");
        // The compiler may monomorphise a function that takes an `any` into
        // `<name>$mono$<shape>` clones, and the program then runs the clone. Holding
        // off only the original would leave the loop that actually runs eligible
        // (or, as here, leave the test measuring a method nobody calls), so the
        // exclusion and the per-loop counts cover the whole family.
        let clones = format!("{method}$mono$");
        let family: Vec<u32> = if hold_off_whole_method {
            loaded
                .tables
                .method_defs
                .iter()
                .enumerate()
                .filter(|(_, m)| {
                    let name = loaded.strings.get(m.name);
                    name == method || name.starts_with(&clones)
                })
                .map(|(i, _)| i as u32 + 1)
                .collect()
        } else {
            vec![first]
        };
        let excluded: std::collections::HashSet<u32> =
            if hold_off_whole_method { family.iter().copied().collect() } else { Default::default() };
        if hold_off_whole_method {
            let eligible = zun_codegen::eligible_methods_bridged_excluding(&loaded, true, &excluded);
            assert!(
                family.iter().all(|rid| !eligible.contains(rid)),
                "{method} (and its clones) must be absent from the whole-method eligible set"
            );
        }
        let jit = unsafe { zun_codegen::Jit::new_bridged_excluding(&loaded, bridge_config(), &excluded) }
            .unwrap();
        let hook = crate::JitHook::with_threshold(jit, &loaded, 2);
        let mut out = CaptureOutput::default();
        let result = {
            let _bridge = BridgeScope::enter(&loaded, None, &mut out);
            zun_interp::run_with(&loaded, &mut out, Some(&hook))
        };
        let jitted = outcome(out, result.map(|_| Value::Void));
        let loops = hook
            .osr_loop_report()
            .into_iter()
            .filter(|report| family.contains(&report.method_rid))
            .collect();
        PairedRun {
            plain,
            jitted,
            defined: family.iter().any(|&rid| hook.jit_is_defined(rid)),
            osr_transfers: hook.osr_transfers(),
            backedges: family.iter().map(|&rid| hook.total_loop_backedges(rid)).sum(),
            loops,
        }
    }

    /// Run `src` on Tier 0 alone and again with the bridged JIT at the default
    /// threshold. Returns each run's `(lines, error text)`, and whether the named
    /// method was compiled / any loop was OSR-transferred in the JIT run.
    fn tier0_and_jit(
        src: &str,
        method: &str,
    ) -> ((Vec<String>, Option<String>), (Vec<String>, Option<String>), bool, u64) {
        let run = paired_run(src, method, false);
        (run.plain, run.jitted, run.defined, run.osr_transfers)
    }

    /// The loops ran natively and cleanly: at least one OSR run, no deoptimisation, and
    /// no loop demoted by the ping-pong policy.
    fn assert_native_loops(loops: &[crate::jit_hook::OsrLoopReport], what: &str) {
        let total = loop_totals(loops);
        assert!(total.transfers > 0, "{what}: no OSR run completed: {loops:?}");
        assert_eq!(total.deopts, 0, "{what}: {loops:?}");
        assert!(loops.iter().all(|l| !l.demoted), "{what}: {loops:?}");
    }

    /// Sum of the OSR counts over `loops`.
    fn loop_totals(loops: &[crate::jit_hook::OsrLoopReport]) -> crate::jit_hook::OsrLoopStats {
        let mut total = crate::jit_hook::OsrLoopStats::default();
        for report in loops {
            total.transfers += report.stats.transfers;
            total.deopts += report.stats.deopts;
        }
        total
    }

    /// [`tier0_and_jit`] for a method held out of whole-method Tier 1: returns the
    /// two outcomes and the named method's own per-loop OSR counts (not the
    /// hook-global total, which another loop in the program could satisfy). The
    /// method is checked absent from the eligible set and undefined, so a caller
    /// that asserts on the loops is asserting on OSR and nothing else.
    fn tier0_and_jit_osr_only(
        src: &str,
        method: &str,
    ) -> (
        (Vec<String>, Option<String>),
        (Vec<String>, Option<String>),
        Vec<crate::jit_hook::OsrLoopReport>,
    ) {
        let run = paired_run(src, method, true);
        assert!(!run.defined, "{method} is held on Tier 0, so only its loops can run natively");
        assert!(run.backedges > 0, "{method}: its loop must have been interpreted hot under the hook");
        (run.plain, run.jitted, run.loops)
    }


    /// What Node prints for `bad` in `mismatch_program` (the sum over 2000 iterations
    /// whose last 500 read the tag), per tag and numeric target. These are Node's
    /// answers for the equivalent JavaScript (`s + Number(x)`, and
    /// `(s + (Number(x) | 0)) | 0` for `int`), not Zun's: `true` is 1, `false` and
    /// `null` are 0, `undefined`, a string and an object are NaN for `number` and 0
    /// for `int` (ToInt32 of NaN).
    fn node_answer(tag: &str, target: &str) -> &'static str {
        match (tag, target) {
            ("float", "number") => "2750",
            ("float", "int") => "2500",
            ("int", _) => "4000",
            ("true", _) => "2000",
            ("false" | "null", _) => "1500",
            ("undefined" | "string" | "object", "number") => "NaN",
            ("undefined" | "string" | "object", "int") => "1500",
            _ => unreachable!("{tag} <- {target}"),
        }
    }

    /// Like `tier0_and_jit`, but reports how many closure methods (`<closure@...>`) the
    /// JIT run compiled as a whole, next to the OSR transfers.
    fn tier0_and_jit_closures(
        src: &str,
    ) -> ((Vec<String>, Option<String>), (Vec<String>, Option<String>), usize, u64) {
        let module = zun_compiler::compile_with_oxc(src, true).expect("compiles");
        let loaded = crate::load(&module.write()).expect("loads");
        let outcome = |out: CaptureOutput, result: Result<Value, RunError>| {
            (out.lines, result.err().map(|e| mask_addresses(e.to_string())))
        };
        let mut plain = CaptureOutput::default();
        let plain_result = zun_interp::run_with(&loaded, &mut plain, None);
        let plain = outcome(plain, plain_result.map(|_| Value::Void));
        let closures: Vec<u32> = loaded
            .tables
            .method_defs
            .iter()
            .enumerate()
            .filter(|(_, m)| loaded.strings.get(m.name).starts_with("<closure@"))
            .map(|(i, _)| i as u32 + 1)
            .collect();
        assert!(!closures.is_empty(), "the program must contain a closure");
        let jit = unsafe { zun_codegen::Jit::new_bridged(&loaded, bridge_config()) }.unwrap();
        let hook = crate::JitHook::with_threshold(jit, &loaded, 2);
        let mut out = CaptureOutput::default();
        let result = {
            let _bridge = BridgeScope::enter(&loaded, None, &mut out);
            zun_interp::run_with(&loaded, &mut out, Some(&hook))
        };
        let jitted = outcome(out, result.map(|_| Value::Void));
        let defined = closures.iter().filter(|&&rid| hook.jit_is_defined(rid)).count();
        (plain, jitted, defined, hook.osr_transfers())
    }

    /// A closure capturing a module-level variable of each kind (a number, a string, an
    /// object, an array, a boolean) and using each in a hot loop agrees with Tier 0, once
    /// with every capture read-only (by value) and once with every one reassigned
    /// elsewhere (so each travels through a shared cell). Only the numeric captures can
    /// reach Tier 1 (`unbox.any` of a bool, string, object or array is refused: Tier 0's
    /// mismatch error comes from the consumer, which needs a deopt), so a second closure
    /// capturing only numbers must be compiled (whole method or OSR).
    #[test]
    fn closures_capturing_every_kind_match_tier0_and_numeric_ones_reach_tier1() {
        for (shape, writes, numeric_writes) in [
            ("by value", "", ""),
            (
                "by cell",
                "n = n + 1; s = s + 'd'; o = new B(); arr = [1, 2, 3, 4]; flag = !flag; flag = !flag; m = m + 1;",
                "n = n + 1; m = m + 1;",
            ),
        ] {
            let mixed = format!(
                "class B {{ v: number = 2; }}\n\
                 let n = 3; let s = 'abc'; let o = new B(); let arr = [1, 2, 3]; let flag = true; let m = 5;\n\
                 function make(): () => number {{ return (): number => {{ let t = 0; \
                   for (let i = 0; i < 3000; i++) {{ t += n; t += s.length; t += o.v; t += arr.length; if (flag) {{ t += 1; }} }} \
                   return t; }}; }}\n\
                 const f = make();\n\
                 for (let r = 0; r < 4; r++) {{ console.log(f()); }}\n\
                 {writes}\n\
                 for (let r = 0; r < 3; r++) {{ console.log(f()); }}"
            );
            let (plain, jitted, _, _) = tier0_and_jit_closures(&mixed);
            assert_eq!(plain.1, None, "{shape} mixed: {plain:?}");
            assert_eq!(plain.0.len(), 7, "{shape} mixed: {plain:?}");
            assert_eq!(plain, jitted, "{shape} mixed");

            let numeric = format!(
                "let n = 3; let m = 5;\n\
                 function make(): () => number {{ return (): number => {{ let t = 0; \
                   for (let i = 0; i < 3000; i++) {{ t += n; t += m; }} return t; }}; }}\n\
                 const f = make();\n\
                 for (let r = 0; r < 4; r++) {{ console.log(f()); }}\n\
                 {numeric_writes}\n\
                 for (let r = 0; r < 3; r++) {{ console.log(f()); }}"
            );
            let (plain, jitted, defined, osr) = tier0_and_jit_closures(&numeric);
            assert_eq!(plain.1, None, "{shape} numeric: {plain:?}");
            assert_eq!(plain.0.len(), 7, "{shape} numeric: {plain:?}");
            assert!(
                defined > 0 || osr > 0,
                "{shape}: the numeric closure must reach Tier 1 (defined {defined}, osr {osr})"
            );
            assert_eq!(plain, jitted, "{shape} numeric");
        }
    }

    const TAGS: &[(&str, &str)] = &[
        ("float", "(2.5 as any)"),
        ("int", "(ii as any)"),
        ("true", "(true as any)"),
        ("false", "(false as any)"),
        ("null", "(null as any)"),
        ("undefined", "(undefined as any)"),
        ("string", "(('a') as any)"),
        ("object", "(new B() as any)"),
    ];

    fn mismatch_program(function: &str, call: &str, bad: &str) -> String {
        format!(
            "class B {{ v: number = 1; }}\n{function}\n\
             const ii: int = 5;\nconst o: any = new B();\nconst bad: any = {bad};\n\
             {t_decl}\nfor (let i = 0; i < 4; i++) {{ t += {call}; }}\nconsole.log('warm', t);\n\
             try {{ console.log('bad', {call_bad}); }} catch (e) {{ console.log('caught', String(e)); }}\n\
             console.log('after');",
            call_bad = call.replace("2, ", "bad, "),
            t_decl = if function.contains("): int {") { "let t: int = 0;" } else { "let t = 0;" },
        )
    }

    /// Every tag a numeric `unbox.any; conv` can meet, into each numeric target, in a
    /// whole-method compile: the compiled code agrees with Tier 0 on the value, or on
    /// the uncatchable error and its text, and the process does not fault.
    #[test]
    fn a_mismatching_unbox_matches_tier0_in_a_compiled_method() {
        for (target, function, call) in [
            (
                "number",
                "function pick(x: any, y: any, n: number): number { let s = 0; for (let k = 0; k < n; k++) { if (k === 1500) { x = y; } s = s + (x as number); } return s; }",
                "pick(1, 2, 2000)",
            ),
            (
                "int",
                "function pick(x: any, y: any, n: number): int { let s: int = 0; for (let k = 0; k < n; k++) { if (k === 1500) { x = y; } s = s + (x as int); } return s; }",
                "pick(1, 2, 2000)",
            ),
        ] {
            for (tag, bad) in TAGS {
                let src = mismatch_program(function, call, bad);
                let (plain, jitted, defined, _) = tier0_and_jit(&src, "pick");
                assert!(defined, "pick must be compiled ({target} <- {tag})");
                assert_eq!(plain, jitted, "{target} <- {tag}");
                // ToNumber coerces every tag: the run succeeds with Node's value.
                assert_eq!(plain.1, None, "Tier 0 outcome for {target} <- {tag}: {plain:?}");
                assert_eq!(
                    plain.0,
                    ["warm 10000".to_string(), format!("bad {}", node_answer(tag, target)), "after".to_string()],
                    "{target} <- {tag}"
                );
            }
        }
    }

    /// The same matrix when the unbox sits in an OSR loop region of a method that is
    /// not eligible as a whole (it is held off whole-method Tier 1 by the harness).
    #[test]
    fn a_mismatching_unbox_matches_tier0_in_an_osr_loop() {
        for (target, function) in [
            (
                "number",
                "function pick(x: any, y: any, n: number): number { let s = 0; for (let k = 0; k < n; k++) { if (k === 1500) { x = y; } s = s + (x as number); } return s; }",
            ),
            (
                "int",
                "function pick(x: any, y: any, n: number): int { let s: int = 0; for (let k = 0; k < n; k++) { if (k === 1500) { x = y; } s = s + (x as int); } return s; }",
            ),
        ] {
            for (tag, bad) in TAGS {
                let src = mismatch_program(function, "pick(1, 2, 2000)", bad);
                let (plain, jitted, loops) = tier0_and_jit_osr_only(&src, "pick");
                let osr = loop_totals(&loops);
                assert!(osr.transfers > 0, "the loop must have run natively ({target} <- {tag})");
                assert_eq!(plain, jitted, "{target} <- {tag}");
                assert_eq!(plain.1, None, "Tier 0 outcome for {target} <- {tag}: {plain:?}");
                assert_eq!(
                    plain.0,
                    ["warm 10000".to_string(), format!("bad {}", node_answer(tag, target)), "after".to_string()],
                    "{target} <- {tag}"
                );
            }
        }
    }

    /// A JIT-compiled method that stores a concrete function value and calls it
    /// indirectly dispatches natively through `zun_jit_call_indirect` (the
    /// handle-reconstructing path), reaching the target on the interpreter with
    /// the no-closure environment word 0. Exercises the compiled `CallIndirect`
    /// lowering end to end, which the once-called e2e test leaves on Tier 0.
    #[test]
    fn jit_compiled_indirect_call_dispatches_a_stored_function_value() {
        let module = zun_compiler::compile(
            "function inc(n: int): int { return n + 1; } \
             function choose(n: int): int { let f = inc; return f(n); } \
             function main(): int { return 0; }",
        )
        .expect("compile");
        let loader = {
            let mut loader = ModuleLoader::new();
            loader.load_bytes("app", &module.write()).unwrap();
            loader
        };
        let scope = loader.get("app").unwrap();
        let choose_rid = scope
            .module()
            .tables
            .method_defs
            .iter()
            .position(|m| scope.module().strings.get(m.name) == "choose")
            .expect("choose method") as u32
            + 1;

        let jit = unsafe { zun_codegen::Jit::compile_with_bridge(scope.module(), bridge_config()) }
            .expect("jit compiles with bridge");
        assert!(
            jit.is_compiled(choose_rid),
            "a concrete stored-function method must be JIT-compiled under the bridge"
        );

        let mut heap = zun_gc::Heap::new();
        let _hscope = unsafe { zun_gc::HeapScope::enter(&mut heap as *mut _) };
        let mut output = CaptureOutput::default();
        let _bridge = BridgeScope::enter(scope.module(), Some(&loader), &mut output);
        // choose(10) stores `inc` and calls it indirectly → inc(10) = 11.
        let result = jit
            .call_packed_with_heap(choose_rid, &[10], &mut heap)
            .expect("native indirect call");
        assert_eq!(result as i64, 11);
    }

    /// Full exceptional-return channel: a JIT `caller` bridges an ineligible,
    /// throwing `helper`; the throw propagates out of the JIT frame (pending
    /// slot → exceptional exit) back to the interpreter, which routes it to the
    /// same-frame catch in the interpreted `main`.
    #[test]
    fn a_bridged_throw_propagates_to_an_interpreter_catch() {
        let module = zun_compiler::compile(
            "class Boom {} \
             function helper(n: int): int { let o: any = {}; o.v = n; throw new Boom(); return (o.v) as int; } \
             function caller(n: int): int { return helper(n) + 1; } \
             function main(): int { try { return caller(5); } catch (e: Boom) { return 42; } }",
        )
        .expect("compile");
        let bytes = module.write();
        let mut output = CaptureOutput::default();
        // Runs through the production `execute` path (bridge + JitHook active).
        let result = crate::execute_with(&bytes, &mut output).expect("run");
        assert!(
            matches!(result, Value::Int(42, _)),
            "the bridged throw should reach main's catch, got {result:?}"
        );
    }

    /// A bridged throw is routed to a catch in the SAME JIT frame: `run` (JIT)
    /// wraps a call to the throwing dynamic `helper` in a `try`/`catch`, and the
    /// throw is caught in-frame via the runtime type match (no propagation out).
    #[test]
    fn a_bridged_throw_is_caught_in_the_same_jit_frame() {
        let module = zun_compiler::compile(
            "class Boom {} \
             function helper(n: int): int { let o: any = {}; o.v = n; if (n < 0) { throw new Boom(); } return (o.v) as int; } \
             function run(n: int): int { try { return helper(n); } catch (e: Boom) { return 99; } } \
             function main(): int { return run(-1); }",
        )
        .expect("compile");
        let bytes = module.write();
        let mut output = CaptureOutput::default();
        let caught = crate::execute_with(&bytes, &mut output).expect("run");
        assert!(
            matches!(caught, Value::Int(99, _)),
            "the bridged throw should be caught in run's own catch, got {caught:?}"
        );

        // The non-throwing path returns the value through the bridge normally.
        let module_ok = zun_compiler::compile(
            "class Boom {} \
             function helper(n: int): int { let o: any = {}; o.v = n; if (n < 0) { throw new Boom(); } return (o.v) as int; } \
             function run(n: int): int { try { return helper(n); } catch (e: Boom) { return 99; } } \
             function main(): int { return run(7); }",
        )
        .expect("compile");
        let ok = crate::execute_with(&module_ok.write(), &mut output).expect("run");
        assert!(matches!(ok, Value::Int(7, _)), "non-throw path, got {ok:?}");
    }

    /// First-class function: a transient function reference is called indirectly
    /// (`LoadFunction` + `CallIndirect`), dispatched through the bridge to the
    /// target method.
    #[test]
    fn a_transient_indirect_call_dispatches_through_the_bridge() {
        let module = zun_compiler::compile(
            "function target(n: int): int { return n + 10; } \
             function invoke(n: int): int { return (target)(n); } \
             function main(): int { return invoke(5); }",
        )
        .expect("compile");
        let mut output = CaptureOutput::default();
        let result = crate::execute_with(&module.write(), &mut output).expect("run");
        assert!(
            matches!(result, Value::Int(15, _)),
            "indirect call should reach target(5)=15, got {result:?}"
        );
    }

    /// A function value selected by a ternary and stored in a local, then called
    /// indirectly. The two branches are distinct `Ty::Function` with the same
    /// signature; sema joins them to a single typed function so `f(n)` resolves.
    #[test]
    fn a_ternary_selected_function_value_is_called_indirectly() {
        let src = "function inc(n: int): int { return n + 1; } \
             function dec(n: int): int { return n - 1; } \
             function choose(up: boolean, n: int): int { let f = up ? inc : dec; return f(n) as int; } \
             function main(): int { return choose(MAIN_UP, 10); }";
        let mut output = CaptureOutput::default();

        let up = zun_compiler::compile(&src.replace("MAIN_UP", "true")).expect("compile");
        let r_up = crate::execute_with(&up.write(), &mut output).expect("run");
        assert!(
            matches!(r_up, Value::Int(11, _)),
            "choose(true,10)=inc(10)=11, got {r_up:?}"
        );

        let dn = zun_compiler::compile(&src.replace("MAIN_UP", "false")).expect("compile");
        let r_dn = crate::execute_with(&dn.write(), &mut output).expect("run");
        assert!(
            matches!(r_dn, Value::Int(9, _)),
            "choose(false,10)=dec(10)=9, got {r_dn:?}"
        );
    }

    /// The handle-reconstructing indirect bridge reproduces the plain rid bridge
    /// for a no-closure function value (environment word 0) — the case a JIT
    /// `CallIndirect` exercises today. Mirrors
    /// `bridges_a_scalar_call_on_the_current_heap` through the new entry.
    #[test]
    fn indirect_bridge_matches_the_rid_bridge_for_a_no_closure_handle() {
        let module = zun_compiler::compile(
            "function add(a: int, b: int): int { return a + b; } function main(): int { return 0; }",
        )
        .expect("compile");
        let loader = {
            let mut loader = ModuleLoader::new();
            loader.load_bytes("app", &module.write()).unwrap();
            loader
        };
        let scope = loader.get("app").unwrap();
        let rid = scope
            .module()
            .tables
            .method_defs
            .iter()
            .position(|m| scope.module().strings.get(m.name) == "add")
            .expect("add method") as u32
            + 1;

        let mut heap = zun_gc::Heap::new();
        let _scope = unsafe { zun_gc::HeapScope::enter(&mut heap as *mut _) };
        let mut output = CaptureOutput::default();
        let handle = zun_core::FunctionHandle::new(rid, None);
        let outcome = bridge_call_indirect(
            scope.module(),
            Some(&loader),
            &mut output,
            handle,
            &[19, 23],
            rid,
        )
        .unwrap();
        assert_eq!(outcome.status, STATUS_RETURNED);
        assert_eq!(outcome.packed as i64, 42);
    }

    /// A closure produced by the interpreter (capturing a local) is invoked
    /// through the indirect bridge with its captured environment intact: the
    /// environment travels as the handle's second carrier word, so the callee
    /// still reads its capture. This is the interpreter-side primitive the JIT
    /// closure carrier dispatches through.
    #[test]
    fn indirect_bridge_invokes_a_closure_with_its_captured_environment() {
        let module = zun_compiler::compile(
            "function cap(n: number): (x: number) => number { return (x: number) => x + n; } \
             function main(): int { return 0; }",
        )
        .expect("compile");
        let loader = {
            let mut loader = ModuleLoader::new();
            loader.load_bytes("app", &module.write()).unwrap();
            loader
        };
        let scope = loader.get("app").unwrap();
        let cap_rid = scope
            .module()
            .tables
            .method_defs
            .iter()
            .position(|m| scope.module().strings.get(m.name) == "cap")
            .expect("cap method") as u32
            + 1;

        let mut heap = zun_gc::Heap::new();
        let _scope = unsafe { zun_gc::HeapScope::enter(&mut heap as *mut _) };
        let mut output = CaptureOutput::default();

        // Produce a real closure (environment != 0) on the current heap.
        let closure = run_method_on_current_heap_bare(
            scope.module(),
            Some(&loader),
            cap_rid,
            vec![Value::Float(5.0, zun_il::NumKind::F64)],
            &mut output,
        )
        .expect("run cap to produce a closure");
        let Value::Function(handle) = closure else {
            panic!("cap must return a function value, got {closure:?}");
        };
        assert!(
            handle.environment().is_some(),
            "the returned closure must capture an environment"
        );

        // Invoke the closure via the indirect bridge with x = 10 → 10 + 5 = 15.
        let outcome = bridge_call_indirect(
            scope.module(),
            Some(&loader),
            &mut output,
            handle,
            &[10.0f64.to_bits()],
            handle.method_rid(),
        )
        .unwrap();
        assert_eq!(outcome.status, STATUS_RETURNED);
        assert_eq!(f64::from_bits(outcome.packed), 15.0);

        // The other half of the monomorphism assertion: a token rid that does
        // not name the handle's method is refused rather than dispatched, which
        // is what Tier 0's `handle.method_rid() != token.rid()` check does. A
        // mismatch here would interpret the call's token-derived arity against
        // the wrong frame.
        let wrong = bridge_call_indirect(
            scope.module(),
            Some(&loader),
            &mut output,
            handle,
            &[10.0f64.to_bits()],
            handle.method_rid() + 1,
        );
        assert!(
            matches!(wrong, Err(RunError::BadToken)),
            "a mismatched expected rid must fault, got {wrong:?}"
        );
    }

    /// A pending exception survives a collection that moves it: the slot is a GC
    /// root (the object is not reclaimed) and is rewritten to the new address.
    /// The fault sentinel in the same slot is not an object and is left alone.
    #[test]
    fn a_pending_exception_is_rooted_and_rewritten_when_the_collector_moves_it() {
        let mut heap = zun_gc::Heap::new();
        let _scope = unsafe { zun_gc::HeapScope::enter(&mut heap as *mut _) };
        let object = heap.alloc(1, zun_gc::RuntimeKind::TypedInstance, 0);
        let old_address = object.addr() as u64;
        set_pending_exception(old_address);
        let mut roots = Vec::new();

        let result = unsafe {
            heap.collect_and_compact_with_native_frames(&mut roots, &|_| std::rc::Rc::from(Vec::new()), &[])
        };

        assert_eq!(result.reclaimed_objects, 0, "the pending exception must keep its object alive");
        assert_eq!(result.moved_objects, 1);
        let moved = take_pending_exception().expect("still pending");
        assert_ne!(moved, old_address, "the slot must follow the moved object");
        assert_eq!(unsafe { zun_gc::Obj::from_addr(moved as *mut u64) }.type_rid(), 1);
        assert_eq!(heap.live_count(), 1);

        set_pending_exception(FAULT_SENTINEL);
        let result = unsafe {
            heap.collect_and_compact_with_native_frames(&mut roots, &|_| std::rc::Rc::from(Vec::new()), &[])
        };
        assert_eq!(result.reclaimed_objects, 1, "the object is now unreachable");
        assert_eq!(take_pending_exception(), Some(FAULT_SENTINEL));
    }

    /// A program calling `probe` on `arg` four times (the threshold is two, so the
    /// later calls run compiled), logging what each call answered or threw.
    fn dyn_program(decls: &str, func: &str, arg: &str) -> String {
        format!(
            "{decls}\n{func}\nconst o: any = {arg};\nlet t = 0;\n\
             for (let i = 0; i < 4; i++) {{ try {{ t = t + probe(o); }} catch (e) {{ console.log('caught', String(e)); }} }}\n\
             console.log('t', t);"
        )
    }

    /// Run `src` on both tiers and require the same output, with `probe` compiled.
    fn assert_dyn_equivalent(what: &str, src: &str) {
        let (plain, jitted, defined, _) = tier0_and_jit(src, "probe");
        assert!(defined, "probe must be compiled ({what}):\n{src}");
        assert_eq!(plain, jitted, "{what}:\n{src}");
    }

    /// Every receiver kind the Tier 0 arm distinguishes, read by name from a
    /// compiled method: own data property, absent key, accessor, prototype chain,
    /// Proxy trap, class getter, array / typed-array `length`, a string's `length`,
    /// `__proto__`.
    #[test]
    fn a_compiled_named_read_answers_as_tier0_for_every_receiver_kind() {
        let read = "function probe(o: any): number { return (o.s as number) + 1; }";
        let length = "function probe(o: any): number { return (o.length as number) + 1; }";
        let proto = "function probe(o: any): number { return o.__proto__ === null ? 1 : 2; }";
        for (what, decls, func, arg) in [
            ("own", "", read, "{ s: 2 }"),
            ("absent", "", read, "{ t: 2 }"),
            ("accessor", "", read, "{ get s() { return 5; } }"),
            ("proto chain", "", read, "Object.create({ s: 9 })"),
            ("proxy", "", read, "new Proxy({}, { get: (t: any, k: any) => 7 })"),
            ("class getter", "class A { get s(): number { return 4; } }", read, "new A()"),
            ("class field", "class A { s: number = 6; }", read, "new A()"),
            ("array length", "", length, "[1, 2, 3]"),
            ("typed array length", "", length, "new Uint8Array(4)"),
            ("string length", "", length, "'abc'"),
            ("string wrapper length", "", length, "new String('abcd')"),
            ("null proto", "", proto, "Object.create(null)"),
            ("plain proto", "", proto, "{}"),
            ("null receiver", "", read, "null"),
            ("undefined receiver", "", read, "undefined"),
            ("number receiver", "", read, "5"),
        ] {
            assert_dyn_equivalent(what, &dyn_program(decls, func, arg));
        }
    }

    /// The store forms: an own writable property, a new key, a frozen object, a
    /// read-only key, a setter, a Proxy `set` trap, a class field.
    #[test]
    fn a_compiled_named_write_answers_as_tier0_for_every_receiver_kind() {
        let write = "function probe(o: any): number { o.s = 3; return (o.s as number) + 1; }";
        for (what, decls, func, arg) in [
            ("own", "", write, "{ s: 2 }"),
            ("new key", "", write, "{}"),
            ("frozen", "", write, "Object.freeze({ s: 1 })"),
            (
                "read-only key",
                "",
                write,
                "Object.defineProperty({}, 's', { value: 1, writable: false })",
            ),
            (
                "setter",
                "let seen = 0;",
                write,
                "{ set s(v: number) { seen = v; }, get s() { return seen; } }",
            ),
            (
                "proxy trap",
                "",
                write,
                "new Proxy({}, { set: (t: any, k: any, v: any) => { t[k] = v + 1; return true; }, get: (t: any, k: any) => t[k] })",
            ),
            ("class field", "class A { s: number = 6; }", write, "new A()"),
            ("null receiver", "", write, "null"),
        ] {
            assert_dyn_equivalent(what, &dyn_program(decls, func, arg));
        }
    }

    /// A getter, setter or trap that throws lands in the right handler: out of the
    /// compiled frame to the interpreter's `catch`, and into a `try` of the compiled
    /// method itself, for an object throw and for a value that is not an object.
    #[test]
    fn a_throw_from_a_dynamic_access_reaches_the_right_handler() {
        let read = "function probe(o: any): number { return (o.s as number) + 1; }";
        let guarded = "function probe(o: any): number { let r = 0; try { r = (o.s as number) + 1; } catch (e) { r = -1; } finally { r = r + 10; } return r; }";
        let store = "function probe(o: any): number { o.s = 1; return 2; }";
        let throwing = "{ get s() { throw new Error('boom'); } }";
        for (what, func, arg) in [
            ("error to interpreter catch", read, throwing),
            ("error to compiled catch", guarded, throwing),
            ("string to interpreter catch", read, "{ get s() { throw 'text'; } }"),
            ("number to interpreter catch", read, "{ get s() { throw 42; } }"),
            ("setter error", store, "{ set s(v: number) { throw new RangeError('no'); } }"),
            ("trap error", read, "new Proxy({}, { get: () => { throw new TypeError('trap'); } })"),
            ("null receiver to compiled catch", guarded, "null"),
        ] {
            assert_dyn_equivalent(what, &dyn_program("", func, arg));
        }
    }

    /// The receiver and the value are managed references across a call that
    /// collects: a getter that allocates enough to trigger collections, while the
    /// compiled frame keeps other objects live across it.
    #[test]
    fn a_dynamic_access_that_collects_keeps_the_compiled_frame_alive() {
        let churn = "class B { v: number = 0; } let sink: any = 0; function burn(): number { let x: any = [0]; for (let k = 0; k < 4000; k++) { x = [k, x]; } sink = x; return 7; }";
        let read = "function probe(o: any, p: any): number { const b = new B(); b.v = 5; const q: any = b; const a = o.s as number; return a + (p.k as number) + (p.m.length as number) + b.v + (q.v as number); }";
        let write = "function probe(o: any, p: any): number { const b = new B(); b.v = 5; const q: any = b; o.s = p; return (o.s.k as number) + (p.k as number) + b.v + (q.v as number); }";
        for (what, func, arg) in [
            ("getter allocates", read, "{ get s() { return burn(); } }"),
            (
                "setter allocates",
                write,
                "{ set s(v: any) { burn(); }, get s() { return { k: 1 }; } }",
            ),
            ("trap allocates", read, "new Proxy({}, { get: () => burn() })"),
        ] {
            // `p` is a dynamic object the compiled frame holds across the call.
            let src = format!(
                "{churn}
{func}
const o: any = {arg};
const p: any = {{ k: 5, m: [1, 2, 3] }};
let t = 0;
\n                 for (let i = 0; i < 4; i++) {{ try {{ t = t + probe(o, p); }} catch (e) {{ console.log('caught', String(e)); }} }}
\n                 console.log('t', t, p.k);"
            );
            assert_dyn_equivalent(what, &src);
        }
    }

    /// The same accesses inside an OSR loop of a method that is not eligible as a
    /// whole: the loop runs natively and a throw leaves it like a null dereference.
    #[test]
    fn a_dynamic_access_in_an_osr_loop_matches_tier0() {
        let src = "\
            function probe(o: any, n: number): number { let s = 0; for (let k = 0; k < n; k++) { s = s + (o.s as number); } return s; }\n\
            console.log(probe({ s: 2 }, 3000));\n\
            try { console.log(probe({ get s() { return 1; } }, 3000)); } catch (e) { console.log('c1', String(e)); }\n\
            try { console.log(probe({ get s() { throw new Error('late'); } }, 3000)); } catch (e) { console.log('c2', String(e)); }\n\
            try { console.log(probe({ get s() { throw 'raw'; } }, 3000)); } catch (e) { console.log('c3', String(e)); }";
        let (plain, jitted, loops) = tier0_and_jit_osr_only(src, "probe");
        assert_native_loops(&loops, "the loop must have run natively");
        assert_eq!(plain, jitted);
    }

    /// A builtin with no specialised helper (`addAny` for `a + b` over `any` operands,
    /// `at` whose declared `string` result is `undefined` out of range) compiles in a
    /// whole method through the generic bridge and gives Tier 0's value for every kind of
    /// result the native can produce: a number, a string, `undefined`, `NaN`, a BigInt
    /// object, and a throw caught in the same function.
    #[test]
    fn a_bridged_builtin_matches_tier0_in_a_compiled_method() {
        let src = "function add(a: any, b: any): any { return a + b; }\n\
            function sum(a: any, b: any): number { return (a + b) as number; }\n\
            function at(s: string, i: number): any { return s.at(i); }\n\
            function build(n: number): any { let s: any = ''; for (let k = 0; k < n; k++) { s = s + 'ab'; } return s; }\n\
            function guarded(a: any, b: any): number { try { return (a + b) as number; } catch (e) { return -1; } }\n\
            for (let i = 0; i < 4; i++) {\n\
              console.log(add(i, 2), add(1.5, i), add('a', i), add('x', 'y'), add(true, 1), add(undefined, 1));\n\
              console.log(add(null, 1), add(1n, 2n), sum(i, 40), sum(1.5, i), sum(undefined, 1));\n\
              console.log(at('abc', i), at('abc', 10), at('abc', -1));\n\
              console.log(build(50 + i), guarded(i, 2), guarded(1n, 1), guarded(undefined, 1));\n\
            }";
        let mut compiled_methods = 0;
        let mut reference = None;
        for method in ["add", "sum", "at", "build", "guarded"] {
            let (plain, jitted, defined, _) = tier0_and_jit(src, method);
            assert_eq!(plain, jitted, "{method}");
            assert!(defined, "{method} must compile through the generic builtin bridge");
            compiled_methods += 1;
            reference = Some(plain);
        }
        assert_eq!(compiled_methods, 5);
        let (lines, error) = reference.expect("a run");
        assert_eq!(error, None, "{lines:?}");
        assert_eq!(lines.len(), 16, "{lines:?}");
        // The throw was caught in the compiled function, in both tiers.
        assert!(lines[3].contains("-1"), "{}", lines[3]);
    }

    /// The same bridged builtins in an OSR loop of a method that is not eligible as a
    /// whole: the loop runs natively, a string result is interned on the way out, and a
    /// throw leaves the loop like a null dereference.
    #[test]
    fn a_bridged_builtin_in_an_osr_loop_matches_tier0() {
        let src = "\
            function probe(a: any, b: any, n: number): number { let s: any = 0; for (let k = 0; k < n; k++) { s = a + b; } return s as number; }\n\
            function chars(a: any, n: number): number { let s: any = ''; for (let k = 0; k < n; k++) { s = s + a; } return (s as string).length; }\n\
            console.log(probe(1, 2, 3000), probe(1.5, 2, 3000), probe(undefined, 1, 3000));\n\
            console.log(chars('ab', 3000));\n\
            try { console.log(probe(1n, 1, 3000)); } catch (e) { console.log('c1', String(e)); }";
        for method in ["probe", "chars"] {
            let (plain, jitted, loops) = tier0_and_jit_osr_only(src, method);
            assert_native_loops(&loops, &format!("{method}: the loop"));
            assert_eq!(plain, jitted, "{method}");
            assert_eq!(plain.0.len(), 3, "{plain:?}");
        }
    }

    /// The classes and helpers the call-in-an-OSR-loop programs share. `run` is not
    /// eligible as a whole (it is held off whole-method Tier 1 by the harness), so only its loop can run
    /// natively; `relay` is a compiled callee, `thrower` and `throwerStr` are interpreted
    /// ones reached through the bridge.
    const LOOP_CALL_PRELUDE: &str = "class C { n: number = 0; acc: number = 0; limit: number; \
        constructor(limit: number) { this.limit = limit; } \
        one(): number { return 1; } \
        relay(): number { return thrower(this); } \
        relayStr(): number { return throwerStr(this); } }\n\
        function thrower(c: C): number { c.n += 1; if (c.n === c.limit) { throw new Error('t' + c.n); } return 1; }\n\
        function throwerStr(c: C): number { c.n += 1; if (c.n === c.limit) { throw 'raw'; } return 1; }\n\
        function run(c: C, n: number, which: number): number { let a = 0; \
            for (let k = 0; k < n; k++) { \
                if (which === 0) { a = a + c.one(); } else if (which === 1) { a = a + c.relay(); } else { a = a + c.relayStr(); } \
                c.acc = a; } \
            return a; }\n";

    /// A loop that calls through the vtable and through a bridged function runs natively,
    /// and the answer is the interpreter's. Reverting the OSR exit for a call's throw
    /// makes the loop refuse to compile, so the transfer count drops to zero.
    #[test]
    fn a_call_in_an_osr_loop_runs_natively_and_matches_tier0() {
        let src = format!(
            "{LOOP_CALL_PRELUDE}\
            for (let r = 0; r < 4; r++) {{ const c = new C(1000000); console.log(run(c, 500, 0), c.n, c.acc); }}\n\
            for (let r = 0; r < 4; r++) {{ const c = new C(1000000); console.log(run(c, 500, 1), c.n, c.acc); }}"
        );
        let (plain, jitted, loops) = tier0_and_jit_osr_only(&src, "run");
        assert_native_loops(&loops, "the loop must have run natively");
        assert_eq!(plain.0.len(), 8, "{plain:?}");
        assert_eq!(plain, jitted);
    }

    const FOR_OF_PRELUDE: &str = "\
        function total(a: number[]): number { let s = 0; for (const x of a) { s += x * 2; } return s; }\n\
        function fill(n: number, hole: number): number[] { const r: number[] = []; for (let i = 0; i < n; i++) { r.push(i); } if (hole >= 0) { r[hole + n] = 1; } return r; }\n";

    /// `for (const x of numbers)` in a method that is only OSR-compiled (held off whole-method
    /// Tier 1 by the harness) runs natively through the array-iterator thunks and gives
    /// the interpreter's answer, including over an array with holes.
    #[test]
    fn a_for_of_in_an_osr_loop_runs_natively_and_matches_tier0() {
        let src = format!(
            "{FOR_OF_PRELUDE}\
            for (let r = 0; r < 4; r++) {{ console.log(total(fill(3000, -1))); }}\n\
            for (let r = 0; r < 4; r++) {{ console.log(total(fill(3000, 5))); }}"
        );
        let (plain, jitted, loops) = tier0_and_jit_osr_only(&src, "total");
        assert_native_loops(&loops, "the for-of loop must have run natively");
        assert_eq!(plain.0.len(), 8, "{plain:?}");
        assert_eq!(plain, jitted);
    }

    /// A string put into a `number[]` through `any` meets the loop's numeric read in
    /// a compiled loop exactly as it does in Tier 0: ToNumber of `'a'` is NaN, so the
    /// total is NaN, after the same output.
    #[test]
    fn a_string_in_a_number_array_fails_alike_in_an_osr_for_of() {
        let src = format!(
            "{FOR_OF_PRELUDE}\
            for (let r = 0; r < 4; r++) {{ console.log(total(fill(3000, -1))); }}\n\
            const bag: any = fill(3000, -1); bag[2500] = 'a';\n\
            console.log('before'); console.log(total(bag)); console.log('after');"
        );
        let (plain, jitted, loops) = tier0_and_jit_osr_only(&src, "total");
        assert_native_loops(&loops, "the for-of loop must have run natively");
        // Node: the four warm totals are 8997000; the total over the array holding 'a'
        // is NaN (`s += 'a' * 2`).
        assert_eq!(plain.1, None, "{plain:?}");
        assert_eq!(
            plain.0,
            ["8997000", "8997000", "8997000", "8997000", "before", "NaN", "after"],
            "{plain:?}"
        );
        assert_eq!(plain, jitted);
    }


    /// A throw out of a call inside an OSR loop (an object, then a non-object) leaves the
    /// loop as it leaves the interpreter: the work before the throwing iteration stays,
    /// the work after never happens, and the caller's `catch` sees the same value.
    #[test]
    fn a_throw_out_of_a_call_in_an_osr_loop_matches_tier0() {
        let src = format!(
            "{LOOP_CALL_PRELUDE}\
            for (let which = 1; which <= 2; which++) {{\n\
              for (let r = 0; r < 4; r++) {{\n\
                const c = new C(300);\n\
                try {{ console.log('ret', run(c, 500, which)); }} catch (e) {{ console.log('caught', String(e), c.n, c.acc); }}\n\
              }}\n\
            }}"
        );
        let (plain, jitted, loops) = tier0_and_jit_osr_only(&src, "run");
        assert_native_loops(&loops, "the loop must have run natively");
        assert_eq!(plain.1, None, "{plain:?}");
        assert!(
            plain.0.iter().any(|l| l == "caught Error: t300 300 299"),
            "{plain:?}"
        );
        assert!(plain.0.iter().any(|l| l == "caught raw 300 299"), "{plain:?}");
        assert_eq!(plain, jitted);
    }

    /// A virtual call whose static callee is not compiled used to keep the loop
    /// interpreted: its own receivers would dispatch through a null vtable entry.
    /// Since the call site tests the slot (`zun_jit_call_virtual`), a null slot is a
    /// cold path to the interpreter rather than a call into address zero, which is
    /// what the whole-method rule already relies on. The loop now runs natively and
    /// must still answer exactly as Tier 0 does.
    #[test]
    fn a_loop_calling_an_uncompiled_virtual_method_runs_natively_through_the_bridge() {
        let src = "class D { v: number = 1; s: string = ''; step(i: number): number { this.s = 'k' + i; return this.v; } }\n\
            function run(d: D, n: number): number { let a = 0; for (let k = 0; k < n; k++) { a = a + d.step(k); } \
                return a; }\n\
            for (let r = 0; r < 4; r++) { console.log(run(new D(), 300)); }";
        let (plain, jitted, loops) = tier0_and_jit_osr_only(src, "run");
        assert_native_loops(&loops, "the loop must run natively");
        assert_eq!(plain.0, vec!["300"; 4], "{plain:?}");
        assert_eq!(plain, jitted);
    }

    /// A handler **inside the loop body** keeps the loop on the interpreter:
    /// `osr_region_info` refuses a handler whose try range overlaps the region
    /// without containing it, because then a pc inside the region has a
    /// different enclosing-handler set from the header and the pc the
    /// interpreter rethrows at would route differently. The throw out of the
    /// call is still caught exactly as Tier 0 catches it.
    #[test]
    fn a_handler_inside_an_osr_loop_keeps_it_interpreted() {
        let body =
            "for (let k = 0; k < n; k++) { try { a = a + 1; } finally { c.acc += 1; } a = a + c.relay(); }";
        let src = format!(
            "{LOOP_CALL_PRELUDE}\
            function guarded(c: C, n: number): number {{ let a = 0; {body} return a; }}\n\
            for (let r = 0; r < 4; r++) {{ const c = new C(300); \
                try {{ console.log('ret', guarded(c, 500)); }} catch (e) {{ console.log('caught', String(e), c.n, c.acc); }} }}"
        );
        let (plain, jitted, loops) = tier0_and_jit_osr_only(&src, "guarded");
        assert!(loops.is_empty(), "no loop may have run natively, got {loops:?}");
        assert!(plain.0.iter().any(|l| l.starts_with("caught Error: t300 300")), "{plain:?}");
        assert_eq!(plain, jitted);
    }

    /// A loop **wholly inside** a `try`, by contrast, now runs natively.
    ///
    /// The old rule refused any header inside a protected range, which is the
    /// ordinary `try { for (…) … } catch` shape and cost about 10x on a probe
    /// (828 ms against 83 for the same loop outside the `try`). The region does
    /// not need the header to be outside every handler: it needs every pc in
    /// the region to have the same enclosing handlers as the header, which a
    /// handler containing the whole region satisfies.
    ///
    /// The throw is what this pins. It comes out of a bridged callee while
    /// native code is running the region, takes the `OSR_THROW` exit, and Tier
    /// 0 routes it with its own handler search — so the `catch` must see the
    /// same error, `a` must be the value it had at the throw (the exceptional
    /// exit's locals were unobservable in-frame before this change and are
    /// observable now), and `finally` must run once.
    #[test]
    fn a_loop_wholly_inside_a_try_runs_natively_and_still_throws_to_its_handler() {
        let src = format!(
            "{LOOP_CALL_PRELUDE}\
            function guarded(c: C, n: number): number {{ let a = 0; \
              try {{ for (let k = 0; k < n; k++) {{ a = a + c.relay(); }} }} \
              catch (e) {{ console.log('inner', String(e), a); return -a; }} \
              finally {{ c.acc += 5000; }} \
              return a; }}\n\
            for (let r = 0; r < 4; r++) {{ const c = new C(300); \
                console.log('ret', guarded(c, 500), c.n, c.acc); }}"
        );
        let (plain, jitted, loops) = tier0_and_jit_osr_only(&src, "guarded");
        assert_native_loops(&loops, "a loop wholly inside a `try` must run natively");
        assert!(
            loops.iter().all(|report| report.stats.deopts == 0),
            "the enclosing handler must not make the loop deopt: {loops:?}"
        );
        // The callee throws on the 300th call, so `a` is 299 when it does.
        assert!(
            plain.0.iter().any(|l| l.starts_with("inner Error: t300 299")),
            "the handler must see the error and the local as of the throw: {plain:?}"
        );
        assert!(
            plain.0.iter().any(|l| l.starts_with("ret -299 300 5000")),
            "the handler's return and `finally` must both take effect: {plain:?}"
        );
        assert_eq!(plain, jitted, "the two tiers must agree");
    }
}
