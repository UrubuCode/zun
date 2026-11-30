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
    run_function_on_current_heap_bare, run_method_on_current_heap_bare, Output, RunError,
};
use zun_loader::ModuleLoader;
use zun_module::{read_body, Module};

use crate::jit_hook::{pack_any, pack_value, unpack_words};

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

    match run_method_on_current_heap_bare(module, loader, rid, args, output) {
        Ok(result) => {
            let heap = zun_gc::current_heap_ptr().ok_or(RunError::BadToken)?;
            let (packed, carrier) = match return_kind {
                Some(JitKind::Other) => (0, Some(pack_any(&result, unsafe { &mut *heap }))),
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
            let packed = match value {
                Value::Object(object) => object.addr() as u64,
                _ => 0,
            };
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
pub(crate) fn bridge_call_indirect(
    module: &Module,
    loader: Option<&ModuleLoader>,
    output: &mut dyn Output,
    handle: zun_core::FunctionHandle,
    packed_user_args: &[u64],
) -> Result<BridgeOutcome, RunError> {
    let rid = handle.method_rid();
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
            let packed = match value {
                Value::Object(object) => object.addr() as u64,
                _ => 0,
            };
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
    /// An uncatchable run error raised by compiled code (see [`zun_jit_unbox_fault`]).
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
        route_pending: zun_jit_route_pending as *const u8,
        null_deref: zun_jit_null_deref as *const u8,
        unbox_fault: zun_jit_unbox_fault as *const u8,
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
    let type_rid = unsafe { zun_gc::Obj::from_addr(handle as *mut u64) }.type_rid();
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

/// Tier 0's failure for `unbox.any; conv` of a value that has no numeric reading, raised
/// from compiled code: rebuild the very error the interpreter's `Conv` arm returns
/// (`Malformed("cannot convert <value>")`, framed at the `conv` of `method_rid`), park
/// it, and leave the slot set so each compiled frame unwinds to the host. The
/// interpreter picks it up through `CallHook::take_pending_fault` and fails the run.
pub(crate) extern "C" fn zun_jit_unbox_fault(method_rid: i64, pc: i64, tag: u64, payload: u64) {
    let Some(context) = BRIDGE_CONTEXT.with(|cell| *cell.borrow()) else {
        return;
    };
    let module = unsafe { &*context.module };
    let value = crate::jit_hook::unpack_any(tag, payload, unsafe {
        &*zun_gc::current_heap_ptr().expect("a heap is installed while compiled code runs")
    });
    let error = RunError::Malformed(format!("cannot convert {value:?}"))
        .annotate(module, method_rid as u32, pc as u32);
    PENDING_FAULT.with(|fault| *fault.borrow_mut() = Some(error));
    set_pending_exception(FAULT_SENTINEL);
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
        Err(_) => 0,
    }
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
    caller_sp: usize,
    caller_fp: usize,
) -> u64 {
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
    match bridge_call_indirect(module, loader, output, handle, args) {
        Ok(outcome) => {
            if outcome.status == STATUS_THREW {
                set_pending_exception(outcome.packed);
                0
            } else {
                write_result_carrier(args_ptr, argc, outcome.carrier);
                outcome.packed
            }
        }
        Err(_) => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zun_interp::CaptureOutput;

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
        let jit = unsafe { zun_codegen::Jit::compile_with_bridge(scope.module(), bridge_config()) }
            .expect("jit compiles with bridge");
        assert!(
            !jit.is_compiled(describe_rid),
            "the casting callee stays on the interpreter, so the call is bridged"
        );
        assert!(jit.is_compiled(caller_rid), "the caller compiles with an any signature");

        let mut heap = zun_gc::Heap::new();
        let object = heap.alloc(b_type, 2);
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

    /// Run `src` on Tier 0 alone and again with the bridged JIT at the default
    /// threshold. Returns each run's `(lines, error text)`, and whether the named
    /// method was compiled / any loop was OSR-transferred in the JIT run.
    fn tier0_and_jit(
        src: &str,
        method: &str,
    ) -> ((Vec<String>, Option<String>), (Vec<String>, Option<String>), bool, u64) {
        let module = zun_compiler::compile_with_oxc(src, true).expect("compiles");
        let loaded = crate::load(&module.write()).expect("loads");
        let outcome = |out: CaptureOutput, result: Result<Value, RunError>| {
            (out.lines, result.err().map(|e| mask_addresses(e.to_string())))
        };
        let mut plain = CaptureOutput::default();
        let plain_result = zun_interp::run_with(&loaded, &mut plain, None);
        let plain = outcome(plain, plain_result.map(|_| Value::Void));

        let rid = loaded
            .tables
            .method_defs
            .iter()
            .position(|m| loaded.strings.get(m.name) == method)
            .map(|i| i as u32 + 1)
            .expect("method");
        let jit = unsafe { zun_codegen::Jit::new_bridged(&loaded, bridge_config()) }.unwrap();
        let hook = crate::JitHook::with_threshold(jit, &loaded, 2);
        let mut out = CaptureOutput::default();
        let result = {
            let _bridge = BridgeScope::enter(&loaded, None, &mut out);
            zun_interp::run_with(&loaded, &mut out, Some(&hook))
        };
        let jitted = outcome(out, result.map(|_| Value::Void));
        (plain, jitted, hook.jit_is_defined(rid), hook.osr_transfers())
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
                let errors = matches!(*tag, "true" | "false" | "null" | "string" | "object");
                assert_eq!(
                    plain.1.as_deref().is_some_and(|e| e.contains("cannot convert")),
                    errors,
                    "Tier 0 outcome for {target} <- {tag}: {plain:?}"
                );
                assert_eq!(plain.0.first().map(String::as_str).map(|l| l.starts_with("warm")), Some(true));
            }
        }
    }

    /// The same matrix when the unbox sits in an OSR loop region of a method that is
    /// not eligible as a whole (it casts to a class after the loop).
    #[test]
    fn a_mismatching_unbox_matches_tier0_in_an_osr_loop() {
        for (target, function) in [
            (
                "number",
                "function pick(x: any, y: any, n: number, p: any): number { let s = 0; for (let k = 0; k < n; k++) { if (k === 1500) { x = y; } s = s + (x as number); } return s + (p as B).v; }",
            ),
            (
                "int",
                "function pick(x: any, y: any, n: number, p: any): int { let s: int = 0; for (let k = 0; k < n; k++) { if (k === 1500) { x = y; } s = s + (x as int); } return s + ((p as B).v as int); }",
            ),
        ] {
            for (tag, bad) in TAGS {
                let src = mismatch_program(function, "pick(1, 2, 2000, o)", bad);
                let (plain, jitted, defined, osr) = tier0_and_jit(&src, "pick");
                assert!(!defined, "pick casts to a class, so it is only OSR-compiled");
                assert!(osr > 0, "the loop must have run natively ({target} <- {tag})");
                assert_eq!(plain, jitted, "{target} <- {tag}");
                let errors = matches!(*tag, "true" | "false" | "null" | "string" | "object");
                assert_eq!(
                    plain.1.as_deref().is_some_and(|e| e.contains("cannot convert")),
                    errors,
                    "Tier 0 outcome for {target} <- {tag}: {plain:?}"
                );
                assert_eq!(plain.0.first().map(String::as_str).map(|l| l.starts_with("warm")), Some(true));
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
        )
        .unwrap();
        assert_eq!(outcome.status, STATUS_RETURNED);
        assert_eq!(f64::from_bits(outcome.packed), 15.0);
    }

    /// A pending exception survives a collection that moves it: the slot is a GC
    /// root (the object is not reclaimed) and is rewritten to the new address.
    /// The fault sentinel in the same slot is not an object and is left alone.
    #[test]
    fn a_pending_exception_is_rooted_and_rewritten_when_the_collector_moves_it() {
        let mut heap = zun_gc::Heap::new();
        let _scope = unsafe { zun_gc::HeapScope::enter(&mut heap as *mut _) };
        let object = heap.alloc(1, 0);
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
}
