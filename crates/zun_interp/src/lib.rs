//! Tier 0: the ZIL interpreter.
//!
//! A straightforward stack-machine loop over a method body's ZIL. It is the
//! always-correct baseline the JIT must match (the equivalence suite in a later
//! phase runs programs through both). Calls recurse through [`Interp::call`];
//! the `print` builtin writes through a pluggable [`Output`] sink so tests can
//! capture it.

mod builtin_proto_cache;
mod builtins;
mod call_fast;
mod call_rest;
mod collections;
mod decoded;
mod decorators;
mod dyn_member;
mod dyn_entry;
mod dyn_fast;
mod errors;
mod eval;
pub mod feedback;
mod hooks;
mod indexed_strings;
mod integrity;
mod intrinsic_meta;
mod json;
mod metadata;
mod namespace;
mod native;
mod native_error;
mod node_buffer;
mod node_buffer_checked;
mod node_buffer_ops;
mod operands;
mod output;
mod prepared;
mod property_ops;
mod proto_methods;
mod static_methods;
mod rare_ops;
mod roots;
mod runner;
mod serde;
mod stack;
mod stack_trace;
mod state;
mod string_dyn;
mod string_roots;
mod typed_arrays;
mod typed_dyn;
mod typed_generic;
mod typed_set;
mod unwind;
pub mod value;

/// Throw a native failure message (`"TypeError: ..."`) from inside the opcode
/// loop: route it to the innermost handler, or propagate it uncaught.
macro_rules! throw_native {
    ($self:ident, $body:ident, $stack:ident, $pc:ident, $at:expr, $message:expr) => {{
        let message: String = $message;
        let exception = native_error::split_native_error(&message)
            .and_then(|(class, text)| $self.make_error_value(class, text));
        let Some(exception) = exception else {
            return Err(RunError::Native(message));
        };
        if $self.route_exception(&$body, &mut $stack, &mut $pc, $at, &exception) {
            continue;
        }
        return Err(RunError::Thrown(exception));
    }};
}

/// Control-flow outcome of a cold opcode arm that lives in its own method
/// outside the dispatch loop (see `dyn_member`, `call_rest`, `rare_ops`).
/// The arm cannot `continue`/`return` the loop directly, so it reports what
/// the dispatcher should do next; a fault travels the `Err` channel instead.
/// The arm methods are `#[inline(always)]` so the compiler folds them back
/// into `call_inner`, keeping the hot dispatch loop's code generation intact.
pub(crate) enum ArmFlow {
    /// Fall through to the next loop iteration (an arm that ran to its end).
    Next,
    /// `continue` the dispatch loop (routed exception or early fast-path exit).
    Continue,
}

/// `throw_native!` for extracted arm methods: identical semantics, but it
/// signals "routed, re-enter the loop" by returning [`ArmFlow::Continue`]
/// instead of executing `continue`. `$body` is already a `&MethodBody`.
macro_rules! throw_native_arm {
    ($self:ident, $body:ident, $stack:ident, $pc:ident, $at:expr, $message:expr) => {{
        let message: String = $message;
        let exception = native_error::split_native_error(&message)
            .and_then(|(class, text)| $self.make_error_value(class, text));
        let Some(exception) = exception else {
            return Err(RunError::Native(message));
        };
        if $self.route_exception($body, &mut $stack, &mut $pc, $at, &exception) {
            return Ok(ArmFlow::Continue);
        }
        return Err(RunError::Thrown(exception));
    }};
}
pub(crate) use throw_native_arm;

use operands::{
    branch_target, operand_f64, operand_i32, operand_i64, operand_local, operand_strref,
    operand_token, operand_token_imm32,
};
use runner::run_method_with;
pub use runner::{
    GeneratorIteratorResult, GeneratorResult, GeneratorSession, OwnedGeneratorSession,
    ResumableSession, ResumeResult,
};
use stack::{
    bin_float, bin_int, bin_int_minmax, bin_int_pow, bin_int_shift, bin_int_signed_aware, cmp,
    compare, convert, js_max, js_min, js_round, js_sign, pop, pop_n, push, un_float, un_int_bits,
    underflow, Ordering, ShiftOp,
};
use state::{ExecutionFrame, ExecutionOutcome, Interp, RootLink};

/// Read the result of a settled managed Promise for the synchronous await
/// fast path. Pending promises deliberately return `None` and must be routed
/// through the future continuation/state-machine path.
/// Whether a numeric key is a property of an array and not one of its elements
/// (`a[-1]`, `a[1.5]`, `a[NaN]`).
fn names_no_element(key: &Value) -> bool {
    let number = match key {
        Value::Int(number, _) => *number as f64,
        other => other.as_number(),
    };
    !(number >= 0.0 && number.fract() == 0.0 && number < f64::from(u32::MAX))
}

/// The property-key string for a numeric computed key on a plain dynamic object
/// (`obj[2]` reads/writes property `"2"`, matching JS). Integral values render
/// without a fractional part.
fn number_index_key(key: &Value) -> String {
    match key {
        Value::Int(n, _) => n.to_string(),
        Value::Float(n, _) if n.is_finite() && n.fract() == 0.0 && n.abs() < 9007199254740992.0 => {
            (*n as i64).to_string()
        }
        Value::Float(n, _) => Value::Float(*n, zun_il::NumKind::F64).display(),
        other => other.as_number().to_string(),
    }
}

fn settled_await_value(promise: zun_gc::Obj) -> Result<Option<Value>, RunError> {
    zun_gc::with_current_heap(|heap| {
        match heap.promise_state(promise) {
            Some(zun_core::ManagedPromiseState::Pending) => Ok(None),
            Some(zun_core::ManagedPromiseState::Resolved) => Ok(heap
                .promise_result(promise)
                .and_then(|value| value::Value::unbox_any(value, heap))),
            Some(zun_core::ManagedPromiseState::Rejected) => {
                // A rejection carrying a first-class reason (an object such as
                // an `AggregateError`, or any boxed value) throws that value;
                // otherwise the plain string message is thrown.
                if let Some(reason) = heap.promise_reason(promise) {
                    if let Some(value) = value::Value::unbox_any(reason, heap) {
                        return Err(RunError::Thrown(value));
                    }
                }
                Err(RunError::Thrown(Value::Str(zun_core::ZStr::from(
                    heap.promise_error(promise)
                        .unwrap_or_else(|| "Promise rejected".into()),
                ))))
            }
            None => Err(RunError::BadToken),
        }
    })
}
use value::Value;
use zun_il::{decode_one, Opcode, Operand};
use zun_metadata::TableKind;
use zun_module::{read_body, Module};

pub use errors::RunError;
pub use stack_trace::set_script_path;
pub use eval::{EvalError, EvalHost, Generated, CODEGEN_DISALLOWED};
pub use dyn_entry::{builtin_call, dynamic_member_access, DynamicAccess};
pub use hooks::CallHook;
pub use namespace::{call_namespace_member, materialize_namespace, zun_dynamic_import};
pub use output::{CaptureOutput, StdoutOutput};
/// Sink for program output: the native modules' [`Sink`](zun_natives::Sink),
/// re-exported so callers keep using `Output`.
pub use zun_natives::Sink as Output;

/// A hook the interpreter consults before interpreting a call, so a faster
/// backend (the JIT) can execute an eligible method instead. Returning `None`
/// means "not handled — interpret it".
/// Run a module's entry point with no arguments, on the interpreter alone.
pub fn run(module: &Module, output: &mut dyn Output) -> Result<Value, RunError> {
    run_with(module, output, None)
}

/// Run a module's entry point, consulting `hook` on each call (tiering: the JIT
/// handles eligible methods, the interpreter the rest).
pub fn run_with(
    module: &Module,
    output: &mut dyn Output,
    hook: Option<&dyn CallHook>,
) -> Result<Value, RunError> {
    let entry = module.entry_point.ok_or(RunError::NoEntryPoint)?;
    run_method_with(module, entry.rid(), Vec::new(), output, hook, None, None)
}

/// Run a module's entry point with an [`EvalHost`] that compiles source strings for
/// `new Function(...)`. Every other entry point has no host, so that intrinsic throws
/// "code generation from strings disallowed".
pub fn run_with_eval_host(
    module: &Module,
    output: &mut dyn Output,
    hook: Option<&dyn CallHook>,
    eval_host: Option<&dyn EvalHost>,
) -> Result<Value, RunError> {
    let entry = module.entry_point.ok_or(RunError::NoEntryPoint)?;
    run_method_with(
        module,
        entry.rid(),
        Vec::new(),
        output,
        hook,
        None,
        eval_host,
    )
}

/// Execute a specific method body with positional arguments.
///
/// Hosts use this primitive when a loader resolves a method outside the entry
/// module. The method still runs with the same heap, native output, and GC
/// safeguards as entry-point execution.
pub fn run_method(
    module: &Module,
    method_rid: u32,
    args: Vec<Value>,
    output: &mut dyn Output,
) -> Result<Value, RunError> {
    run_method_with(module, method_rid, args, output, None, None, None)
}

/// Execute a callable function handle with its captured environment.
///
/// Closure environments are represented as the hidden first argument, exactly
/// as they are for `CallIndirect`; hosts and schedulers can therefore invoke a
/// queued callback without reconstructing its capture layout.
pub fn run_function(
    module: &Module,
    handle: zun_core::FunctionHandle,
    args: Vec<Value>,
    output: &mut dyn Output,
) -> Result<Value, RunError> {
    let mut call_args = Vec::with_capacity(args.len() + 1);
    if let Some(address) = handle.environment() {
        let environment = unsafe { zun_gc::Obj::from_addr(address as *mut u64) };
        call_args.push(Value::Object(environment));
    }
    call_args.extend(args);
    run_method(module, handle.method_rid(), call_args, output)
}

/// Invoke a callable function handle with its captured environment on the
/// **current** heap (no fresh heap, no module initializer), for the
/// JIT→interpreter call bridge's `CallIndirect` dispatch.
///
/// Like [`run_function`], the closure environment (or bound record) is supplied
/// as the hidden first argument, so a closure keeps reading its captures; unlike
/// it, execution reuses the JIT frame's live heap (where the environment object
/// and managed arguments already live). `user_args` are the call's explicit
/// arguments, in source order, without the hidden environment slot.
///
/// This handles the concrete function values a JIT `CallIndirect` can hold:
/// a plain function (`environment() == None`) and a closure of a specific
/// function (`environment() == Some(address)`). A bound function is not
/// reachable here — it is a dynamic function value, kept on Tier 0 — so its
/// dedicated dispatch is intentionally not duplicated.
pub fn run_function_on_current_heap_bare(
    module: &Module,
    loader: Option<&zun_loader::ModuleLoader>,
    handle: zun_core::FunctionHandle,
    user_args: Vec<Value>,
    output: &mut dyn Output,
) -> Result<Value, RunError> {
    let mut call_args = Vec::with_capacity(user_args.len() + 1);
    if let Some(address) = handle.environment() {
        let environment = unsafe { zun_gc::Obj::from_addr(address as *mut u64) };
        call_args.push(Value::Object(environment));
    }
    call_args.extend(user_args);
    run_method_on_running_interp(module, loader, handle.method_rid(), call_args, output)
}

/// Execute a method from a loaded module set, allowing top-level MemberRef calls.
pub fn run_method_loaded(
    scope: &zun_loader::ModuleScope,
    loader: &zun_loader::ModuleLoader,
    method_rid: u32,
    args: Vec<Value>,
    output: &mut dyn Output,
) -> Result<Value, RunError> {
    run_method_with(
        scope.module(),
        method_rid,
        args,
        output,
        None,
        Some(loader),
        None,
    )
}

/// Run a loaded method on the **current** heap (no fresh heap, no module
/// initializer), for callers that already hold a heap with live managed values —
/// notably the JIT→interpreter call bridge, which invokes an ineligible callee
/// from a JIT frame on that frame's heap. Thin public wrapper over
/// [`runner::run_method_loaded_on_current_heap`].
pub fn run_method_on_current_heap(
    scope: &zun_loader::ModuleScope,
    loader: &zun_loader::ModuleLoader,
    method_rid: u32,
    args: Vec<Value>,
    output: &mut dyn Output,
) -> Result<Value, RunError> {
    runner::run_method_loaded_on_current_heap(scope, loader, method_rid, args, output)
}

/// As [`run_method_on_current_heap`], but taking the module directly and an
/// optional loader (for the JIT→interpreter bridge in a single-module run).
pub fn run_method_on_current_heap_bare(
    module: &Module,
    loader: Option<&zun_loader::ModuleLoader>,
    method_rid: u32,
    args: Vec<Value>,
    output: &mut dyn Output,
) -> Result<Value, RunError> {
    runner::run_method_loaded_on_current_heap_bare(module, loader, method_rid, args, output)
}

/// As [`run_method_on_current_heap_bare`], for a call made by compiled code under a
/// running interpreter (the JIT bridge): the callee runs on that interpreter, so
/// what it schedules joins the program's own event loop instead of draining at
/// the end of the call. With no interpreter published for `module`, it is exactly
/// [`run_method_on_current_heap_bare`].
pub fn run_method_on_running_interp(
    module: &Module,
    loader: Option<&zun_loader::ModuleLoader>,
    method_rid: u32,
    args: Vec<Value>,
    output: &mut dyn Output,
) -> Result<Value, RunError> {
    runner::run_method_on_running_interp(module, loader, method_rid, args, output)
}

/// `castclass <target_rid>` of `value` for compiled code: the value back when the cast
/// holds, else the `TypeError` Tier 0's arm throws. See
/// [`runner::cast_class_on_current_heap`].
pub fn cast_class_on_current_heap(
    module: &Module,
    loader: Option<&zun_loader::ModuleLoader>,
    output: &mut dyn Output,
    value: Value,
    target_rid: u32,
) -> Result<Value, RunError> {
    runner::cast_class_on_current_heap(module, loader, output, value, target_rid)
}

/// Build the `TypeError` for a null dereference raised by JIT-compiled code and
/// return its object handle. `kind` is 0 (read field), 1 (write field) or 2 (call
/// method); `rid` is the field or method token. See
/// [`runner::null_dereference_error_on_current_heap`].
pub fn null_dereference_error_on_current_heap(
    module: &Module,
    loader: Option<&zun_loader::ModuleLoader>,
    output: &mut dyn Output,
    kind: u32,
    rid: u32,
) -> Option<u64> {
    runner::null_dereference_error_on_current_heap(module, loader, output, kind, rid)
}

impl Interp<'_> {
    /// Create the managed identity of a generator invocation. The execution
    /// body is deliberately not entered here; `generatorIteratorNext` owns
    /// resume and stores the suspended state after the first yield.
    /// Whether the method body at `method_rid` contains a `yield` (cached).
    pub(crate) fn method_contains_yield(&self, method_rid: u32) -> bool {
        thread_local! {
            static CACHE: std::cell::RefCell<std::collections::HashMap<(usize, u32), bool>> =
                std::cell::RefCell::new(std::collections::HashMap::new());
        }
        let key = (self.module as *const Module as usize, method_rid);
        if let Some(known) = CACHE.with(|cache| cache.borrow().get(&key).copied()) {
            return known;
        }
        let found = (|| {
            let method = self
                .module
                .tables
                .method_defs
                .get((method_rid as usize).checked_sub(1)?)?;
            let body = read_body(&self.module.code, method.body_offset).ok()?;
            let mut offset = 0;
            while offset < body.code.len() {
                let (instruction, size) = decode_one(&body.code[offset..]).ok()?;
                if instruction.opcode == Opcode::AsyncStart {
                    return Some(false);
                }
                if instruction.opcode == Opcode::Yield {
                    return Some(true);
                }
                offset += size;
            }
            Some(false)
        })()
        .unwrap_or(false);
        CACHE.with(|cache| cache.borrow_mut().insert(key, found));
        found
    }

    pub(crate) fn create_generator(
        &mut self,
        method_rid: u32,
        args: &[Value],
    ) -> Result<Value, RunError> {
        let method = self
            .module
            .tables
            .method_defs
            .get(method_rid as usize - 1)
            .ok_or(RunError::BadToken)?;
        let body = read_body(&self.module.code, method.body_offset)
            .map_err(|error| RunError::Malformed(error.to_string()))?;
        let mut offset = 0;
        let mut is_generator = false;
        while offset < body.code.len() {
            let (instruction, size) = decode_one(&body.code[offset..])
                .map_err(|error| RunError::Malformed(error.to_string()))?;
            is_generator |= instruction.opcode == Opcode::Yield;
            offset += size;
        }
        if !is_generator {
            return Err(RunError::BadToken);
        }
        let boxed = zun_gc::with_current_heap_mut(|heap| {
            args.iter()
                .map(|value| crate::collections::gen_box(value, heap))
                .collect::<Option<Vec<_>>>()
        })
        .ok_or(RunError::BadToken)?;
        let object =
            zun_gc::with_current_heap_mut(|heap| heap.alloc_generator(method_rid, boxed));
        self.finish_generator_creation(method_rid, object)
    }

    /// Call the method at `method_rid` (1-based) with `args`, returning its
    /// result ([`Value::Void`] for a void method).
    ///
    /// This wrapper keeps `self.call_stack` balanced: it pushes the activation
    /// on entry and pops it on every exit path (including the error returns
    /// deep inside [`Self::call_inner`]), so a runtime stack capture (see
    /// `Error.stack`) sees exactly the methods currently executing.
    /// Publish `link` as the calling activation for the duration of a native
    /// call, restoring the previous one when the returned scope drops.
    ///
    /// The scope holds a raw pointer to the field rather than a borrow, so the
    /// interpreter stays usable for the native call itself. `link` must
    /// therefore outlive the scope: declare it first, so it drops last.
    pub(crate) fn publish_native_link(
        &mut self,
        link: &RootLink<'_>,
    ) -> crate::state::NativeLinkScope {
        let slot = std::ptr::from_mut(&mut self.native_link);
        // SAFETY: `slot` is this interpreter's own field, and the caller keeps
        // `link` alive for at least as long as the returned scope.
        unsafe { crate::state::NativeLinkScope::enter(slot, link) }
    }

    /// The activation to treat as a dispatch's caller: the explicit link when
    /// the call site has one, otherwise the one published for the native call
    /// this dispatch is nested inside.
    ///
    /// Resolved here, at the one point every managed dispatch goes through,
    /// rather than at each of the dozen native call sites that would otherwise
    /// have to thread a link they do not have.
    fn caller_link<'a>(&self, parent: Option<&'a RootLink<'a>>) -> Option<&'a RootLink<'a>> {
        parent.or_else(|| self.published_link())
    }

    /// The currently published activation, if a native call is in progress.
    pub(crate) fn published_link<'a>(&self) -> Option<&'a RootLink<'a>> {
        self.native_link
            // SAFETY: a published link is only readable while the scope that
            // published it is alive, which is inside the native call this
            // dispatch was reached from.
            .map(|link| unsafe { &*(link as *const RootLink<'a>) })
    }

    fn call(
        &mut self,
        method_rid: u32,
        args: Vec<Value>,
        parent: Option<&RootLink>,
    ) -> Result<Value, RunError> {
        if zun_gc::stack_is_exhausted() {
            let message = "Maximum call stack size exceeded";
            return Err(match self.make_error_value("RangeError", message) {
                Some(error) => RunError::Thrown(error),
                None => RunError::Native(format!("RangeError: {message}")),
            });
        }
        let parent = self.caller_link(parent);
        if self.call_stack.is_empty() {
            self.publish_string_layouts();
        }
        self.call_stack
            .push(crate::state::CallFrame { method_rid, pc: 0 });
        let result = self.call_inner(method_rid, args, parent);
        self.call_stack.pop();
        result
    }

    fn call_inner(
        &mut self,
        method_rid: u32,
        mut args: Vec<Value>,
        parent: Option<&RootLink>,
    ) -> Result<Value, RunError> {
        // Every fixed fact of this method (header, decoded instructions,
        // `has_rest`, `async_start`) comes from one lookup; `prepare` runs once
        // per method. See `prepared.rs` for what this replaced.
        let prepared = self.prepared(method_rid)?;
        let body = &prepared.body;

        let resumed = self.resume_frame.is_some();
        if resumed {
            // A resumed coroutine frame never consumes the async-start bypass; leaving
            // it set would let a callee async function skip its coroutine setup.
            unwind::ASYNC_BYPASS.with(|flag| flag.set(false));
        }
        let mut frame = if let Some(frame) = self.resume_frame.take() {
            if frame.method_rid != method_rid {
                return Err(RunError::Malformed(
                    "resumed frame method does not match dispatch target".into(),
                ));
            }
            frame
        } else {
            // Remember how many arguments the caller really passed (a static call
            // site announces it; dynamic calls pass exactly what they carry).
            // An async function is entered twice: the start of its coroutine
            // passes on the arguments the call itself counted and adapted.
            let adapted = unwind::ASYNC_BYPASS.with(|flag| flag.get());
            if !adapted {
                let announced = unwind::CALL_ARGC_MARK.with(|mark| mark.take());
                unwind::CALL_ARGC_CURRENT
                    .with(|current| current.set(announced.unwrap_or(args.len())));
                unwind::CALL_ARGC_RAW_RID
                    .with(|raw| raw.set(if announced.is_some() { 0 } else { method_rid }));
            }
            // Dynamic-call argument adaptation (ECMAScript semantics): a
            // closure with a rest parameter (`<closure@..@rest>`) packs its
            // trailing arguments into an array; any other callee drops
            // surplus arguments (missing ones read as `undefined`).
            let declared = body.param_count as usize;
            if !adapted && prepared.has_rest && declared > 0 {
                let fixed = declared - 1;
                let rest_values: Vec<Value> = if args.len() > fixed {
                    args.split_off(fixed)
                } else {
                    Vec::new()
                };
                args.resize(fixed, Value::Void);
                let rest_array = zun_gc::with_current_heap_mut(|heap| -> Result<_, RunError> {
                    let array = heap.alloc_array(rest_values.len());
                    for (index, value) in rest_values.iter().enumerate() {
                        // A function has no `Any` form: it rides in a `functionBox` record.
                        let any = match value {
                            Value::Function(handle) => {
                                let record = heap.alloc_function_box(*handle);
                                Value::Object(record).box_any(heap)
                            }
                            other => other.box_any(heap),
                        }
                        .ok_or(RunError::BadToken)?;
                        let _ = heap.array_set(array, index, any);
                    }
                    Ok(array)
                })?;
                args.push(Value::Object(rest_array));
            } else if args.len() > declared {
                args.truncate(declared);
            }
            // Coerce boxed `Any` arguments to the callee's typed parameter
            // representation (dynamic callers cannot know the parameter types).
            for (index, arg) in args.iter_mut().enumerate() {
                if let Value::Any(any) = *arg {
                    let kind = body.local_kinds.get(index).copied().unwrap_or(255);
                    let unboxed = zun_gc::with_current_heap_mut(|heap| Value::unbox_any(any, heap));
                    if let Some(inner) = unboxed {
                        use zun_il::{JitKind, NumKind};
                        let coerced = match (JitKind::from_byte(kind), inner) {
                            (
                                JitKind::Num(n @ (NumKind::F32 | NumKind::F64)),
                                Value::Float(f, _),
                            ) => Some(Value::Float(f, n)),
                            (JitKind::Num(n @ (NumKind::F32 | NumKind::F64)), Value::Int(i, _)) => {
                                Some(Value::Float(i as f64, n))
                            }
                            (JitKind::Num(n @ (NumKind::F32 | NumKind::F64)), Value::Bool(b)) => {
                                Some(Value::Float(if b { 1.0 } else { 0.0 }, n))
                            }
                            // `undefined` for a parameter with a default value
                            // is left for the prologue to replace.
                            (JitKind::Num(NumKind::F32 | NumKind::F64), Value::Void)
                                if prepared.decoded.tests_omitted_param(index as u16) =>
                            {
                                Some(Value::Void)
                            }
                            (JitKind::Num(n @ (NumKind::F32 | NumKind::F64)), Value::Void) => {
                                Some(Value::Float(f64::NAN, n))
                            }
                            (JitKind::Num(n @ (NumKind::F32 | NumKind::F64)), Value::Null) => {
                                Some(Value::Float(0.0, n))
                            }
                            (JitKind::Num(n), Value::Int(i, _)) => Some(Value::Int(i, n)),
                            (JitKind::Num(n), Value::Float(f, _)) => Some(Value::Int(f as i64, n)),
                            (JitKind::Bool, Value::Bool(b)) => Some(Value::Bool(b)),
                            (JitKind::String, Value::Str(s)) => Some(Value::Str(s)),
                            (JitKind::Object | JitKind::Array, Value::Object(o)) => {
                                Some(Value::Object(o))
                            }
                            _ => None,
                        };
                        if let Some(v) = coerced {
                            *arg = v;
                        }
                    }
                }
            }
            if prepared.starts_with_async_start
                && !unwind::ASYNC_BYPASS.with(|flag| flag.replace(false))
            {
                // `async_start` runs the body to its first `await` through
                // `generatorIteratorNext`, which has no link of its own. Publish the
                // caller's activation so a collection taken inside that body still
                // roots and rewrites the caller's stack and locals; without it the
                // caller's eval stack (an array under construction, say) goes stale.
                let _caller = parent.map(|link| self.publish_native_link(link));
                return self.async_start(method_rid, args);
            }
            let mut locals: Vec<Value> = Vec::with_capacity(body.local_count as usize);
            locals.extend(args);
            locals.resize(body.local_count as usize, Value::Void);
            ExecutionFrame::new(method_rid, locals)
        };
        let mut stack = &mut frame.stack;
        let locals = &mut frame.locals;
        let code = body.code;
        let decoded = &prepared.decoded;
        let mut pc = &mut frame.pc;

        if resumed && unwind::GENERATOR_RETURN_PENDING.with(|flag| flag.replace(false)) {
            // Close protocol: resume the generator as a `return()` completion so
            // only its `finally` clauses run.
            let sentinel = Value::Str(unwind::GENERATOR_RETURN_SENTINEL.into());
            let throw_pc = (*pc).saturating_sub(1);
            if !self.route_exception(&body, stack, pc, throw_pc, &sentinel) {
                return Err(RunError::Thrown(sentinel));
            }
        }

        if resumed {
            if let Some(thrown) =
                unwind::GENERATOR_THROW_PENDING.with(|slot| slot.borrow_mut().take())
            {
                let throw_pc = (*pc).saturating_sub(1);
                if !self.route_exception(&body, stack, pc, throw_pc, &thrown) {
                    return Err(RunError::Thrown(thrown));
                }
            }
        }

        while *pc < code.len() {
            self.active_frame = Some((method_rid, *pc as u32));
            if let Some(frame) = self.call_stack.last_mut() {
                frame.pc = *pc as u32;
            }
            let (instr, size) = match decoded.at(*pc) {
                Some(hit) => hit,
                None => decode_one(&code[*pc..])
                    .map_err(|e| RunError::Malformed(e.to_string()))?,
            };
            let next = *pc + size;
            *pc = next;

            match instr.opcode {
                Opcode::Nop | Opcode::AsyncStart | Opcode::AsyncGenStart => {}
                Opcode::LoadStatic => {
                    let token = operand_token(&instr.operand);
                    let (owner, field) = self.static_field_key(token)?;
                    let kind = self.static_field_kind(token)?;
                    let value = zun_gc::with_current_heap(|heap| {
                        // Prefer the data slot; a function-valued static (closures
                        // do not box into `Any`) rides the function slot instead.
                        if let Some(any) = heap.static_get(owner, field) {
                            let value = Value::unbox_any(any, heap).unwrap_or(Value::Void);
                            Some(crate::value::retag_static_numeric(value, kind))
                        } else {
                            heap.static_get_function(owner, field).map(Value::Function)
                        }
                    })
                    .or_else(|| self.static_inherited_read(owner, field))
                    .unwrap_or(Value::Void);
                    push(stack, value);
                }
                Opcode::StoreStatic => {
                    let (owner, field) = self.static_field_key(operand_token(&instr.operand))?;
                    let value = pop(stack)?;
                    zun_gc::with_current_heap_mut(|heap| {
                        if let Value::Function(handle) = value {
                            heap.static_set_function(owner, field, handle);
                        } else {
                            let any = value.box_any(heap).unwrap_or_else(zun_core::Any::null);
                            heap.static_set(owner, field, any);
                        }
                    });
                    push(stack, value);
                }
                Opcode::ConstF64 => push(stack, Value::Float(
                    operand_f64(&instr.operand),
                    zun_il::NumKind::F64,
                )),
                Opcode::ConstStr => {
                    let idx = operand_strref(&instr.operand);
                    let s: zun_core::ZStr = self
                        .module
                        .strings
                        .get(zun_metadata::StringIndex(idx))
                        .into();
                    push(stack, Value::Str(s));
                }
                Opcode::ConstTrue => push(stack, Value::Bool(true)),
                Opcode::ConstFalse => push(stack, Value::Bool(false)),
                Opcode::LoadFunction => {
                    let token = match instr.operand {
                        Operand::Token(token)
                            if token.table() == Some(zun_metadata::TableKind::MethodDef) =>
                        {
                            token
                        }
                        _ => return Err(RunError::BadToken),
                    };
                    let rid = token.rid();
                    if rid == 0
                        || self
                            .module
                            .tables
                            .method_defs
                            .get(rid as usize - 1)
                            .is_none()
                    {
                        return Err(RunError::BadToken);
                    }
                    push(stack, Value::Function(zun_core::FunctionHandle::new(rid, None)));
                }
                Opcode::MakeClosure => {
                    let token = match instr.operand {
                        Operand::Token(token)
                            if token.table() == Some(zun_metadata::TableKind::MethodDef) =>
                        {
                            token
                        }
                        _ => return Err(RunError::BadToken),
                    };
                    let rid = token.rid();
                    if rid == 0
                        || self
                            .module
                            .tables
                            .method_defs
                            .get(rid as usize - 1)
                            .is_none()
                    {
                        return Err(RunError::BadToken);
                    }
                    let environment = pop(stack)?;
                    let Value::Object(environment) = environment else {
                        return Err(RunError::BadToken);
                    };
                    push(stack, Value::Function(zun_core::FunctionHandle::new(
                        rid,
                        Some(environment.addr() as usize),
                    )));
                }
                Opcode::BoxAny => {
                    let value = pop(stack)?;
                    // A callable has no `Any` representation; it stays a raw
                    // function value (a null-sentinel default check, for one,
                    // only needs to see that it is not null).
                    if matches!(value, Value::Function(_)) {
                        push(stack, value);
                    } else {
                        let any = zun_gc::with_current_heap_mut(|heap| value.box_any(heap))
                            .ok_or(RunError::BadToken)?;
                        push(stack, Value::Any(any));
                    }
                }
                Opcode::UnboxAny => {
                    // The `Imm32` operand is the JitKind byte Tier 1 types its slot with; this
                    // tier's stack is tagged, so it is decoded and deliberately ignored.
                    let value = pop(stack)?;
                    if let Value::Any(any) = value {
                        let value =
                            zun_gc::with_current_heap(|heap| value::Value::unbox_any(any, heap))
                                .ok_or(RunError::BadToken)?;
                        push(stack, value);
                    } else {
                        // Array slots retain the tagged runtime value directly;
                        // an explicit numeric cast must accept that representation
                        // as well as a heap-backed `Any` box.
                        push(stack, value);
                    }
                }
                Opcode::CastClass => {
                    match self.op_cast_class(stack, pc, &body, instr, next, size)? {
                        ArmFlow::Next => {}
                        ArmFlow::Continue => continue,
                    }
                }
                Opcode::NewDynamic => {
                    let object = zun_gc::with_current_heap_mut(|heap| heap.alloc_dynamic());
                    push(stack, Value::Object(object));
                }
                Opcode::InitDynamic => self.op_init_dynamic(stack, &instr)?,
                Opcode::RealmGlobal => {
                    let object = zun_gc::with_current_heap_mut(|heap| heap.global_object());
                    push(stack, Value::Object(object));
                }
                Opcode::LoadDynamic
                | Opcode::StoreDynamic
                | Opcode::LoadDynamicValue
                | Opcode::StoreDynamicValue
                | Opcode::InitDynamicValue => {
                    if instr.opcode == Opcode::InitDynamicValue && Self::try_define_computed(stack)? {
                        continue;
                    }
                    // An own data property of a plain object needs no published
                    // activation: the fast path runs no managed code.
                    let inline = match instr.opcode {
                        Opcode::LoadDynamic => self.try_load_dynamic_fast(stack, &instr),
                        Opcode::StoreDynamic => self.try_store_dynamic_fast(stack, &instr),
                        _ => false,
                    };
                    if inline {
                        continue;
                    }
                    // Safepoint: a getter, setter, `valueOf` or `toString` reached
                    // from any of these ops runs managed code that can collect and
                    // move objects. Publish this activation so a collection taken
                    // down there still roots and rewrites this frame. `link` is
                    // declared first so it outlives the scope.
                    let link = RootLink {
                        stack: std::ptr::from_mut(stack.as_mut_slice()),
                        locals: std::ptr::from_mut(locals.as_mut_slice()),
                        parent,
                        marks: Default::default(),
                    };
                    let _published = self.publish_native_link(&link);
                    let outcome = match instr.opcode {
                        Opcode::LoadDynamic => {
                            self.op_load_dynamic(stack, pc, &body, instr, next, size)
                        }
                        Opcode::StoreDynamic => {
                            self.op_store_dynamic(stack, pc, &body, instr, next, size)
                        }
                        Opcode::LoadDynamicValue => {
                            self.op_load_dynamic_value(stack, pc, &body, next, size)
                        }
                        _ => self.op_store_dynamic_value(stack, pc, &body, next, size),
                    };
                    let flow = match outcome {
                        Ok(flow) => flow,
                        // An accessor reached by a path that did not route its
                        // exception: the handler around this access still gets it.
                        Err(RunError::Thrown(exception)) => {
                            if self.route_exception(&body, stack, pc, next - size, &exception) {
                                continue;
                            }
                            return Err(RunError::Thrown(exception));
                        }
                        Err(error) => return Err(error),
                    };
                    match flow {
                        ArmFlow::Next => {}
                        ArmFlow::Continue => continue,
                    }
                }
                Opcode::NewArray => {
                    let length = pop(stack)?.as_int();
                    if length < 0 {
                        throw_native!(
                            self,
                            body,
                            stack,
                            pc,
                            next - size,
                            "RangeError: Invalid array length".to_string()
                        );
                    }
                    let array =
                        zun_gc::with_current_heap_mut(|heap| heap.alloc_array(length as usize));
                    push(stack, Value::Object(array));
                }
                Opcode::LoadArray => {
                    let index_value = pop(stack)?;
                    let index = index_value.as_int();
                    let receiver = pop(stack)?;
                    // Node names the index as the property being read:
                    // `t.xs[0]` on a null `xs` is `(reading '0')`.
                    let array = match proto_methods::array_receiver(
                        &receiver,
                        &index_value.display(),
                        false,
                    ) {
                        Ok(array) => array,
                        Err(message) => {
                            throw_native!(self, body, stack, pc, next - size, message)
                        }
                    };
                    if index < 0 {
                        self.negative_element(array, index, None, stack, locals, parent, pc, &body, next, size)?;
                        continue;
                    }
                    // Reading past the end answers `undefined`, as in JS.
                    let past_end = zun_gc::with_current_heap(|heap| {
                        heap.array_len(array)
                            .is_some_and(|len| (index as usize) >= len)
                    });
                    if past_end {
                        push(stack, Value::Void);
                        continue;
                    }
                    let value = zun_gc::with_current_heap(|heap| {
                        heap.array_get(array, index as usize)
                            .and_then(|any| value::Value::unbox_any(any, heap))
                    })
                    .ok_or(RunError::BadToken)?;
                    let value = match self.settle_element(array, value) {
                        Ok(value) => value,
                        Err(RunError::Thrown(exception)) => {
                            if self.route_exception(&body, stack, pc, next - size, &exception) {
                                continue;
                            }
                            return Err(RunError::Thrown(exception));
                        }
                        Err(error) => return Err(error),
                    };
                    push(stack, value);
                }
                Opcode::StoreArray => {
                    let value = pop(stack)?;
                    let index_value = pop(stack)?;
                    let index = index_value.as_int();
                    let receiver = pop(stack)?;
                    let array = match proto_methods::array_receiver(
                        &receiver,
                        &index_value.display(),
                        true,
                    ) {
                        Ok(array) => array,
                        Err(message) => {
                            throw_native!(self, body, stack, pc, next - size, message)
                        }
                    };
                    if index < 0 {
                        self.negative_element(array, index, Some(value), stack, locals, parent, pc, &body, next, size)?;
                        continue;
                    }
                    if let Err(RunError::Native(message)) =
                        self.guard_array(array, integrity::ArrayOp::Write)
                    {
                        throw_native!(self, body, stack, pc, next - size, message);
                    }
                    // A function element rides the array as a function-box record
                    // (a callable is not boxable into `Any` directly); calls
                    // through the element unwrap it again.
                    let any = zun_gc::with_current_heap_mut(|heap| match &value {
                        Value::Function(handle) => {
                            let record = heap.alloc_function_box(*handle);
                            Some(zun_core::Any::object(record.addr() as usize))
                        }
                        other => other.box_any(heap),
                    })
                    .ok_or(RunError::BadToken)?;
                    // Writing at or past the end extends the array (JS semantics);
                    // the gap slots stay empty.
                    zun_gc::with_current_heap_mut(|heap| {
                        if let Some(len) = heap.array_len(array) {
                            if (index as usize) >= len {
                                heap.array_resize(array, index as usize + 1);
                                for gap in len..(index as usize) {
                                    heap.array_set(array, gap, zun_core::Any::hole());
                                }
                            }
                        }
                        heap.array_set(array, index as usize, any)
                    })
                    .ok_or(RunError::BadToken)?;
                    push(stack, value);
                }
                Opcode::ArrayLength => {
                    let receiver = pop(stack)?;
                    let array = match proto_methods::array_receiver(&receiver, "length", false) {
                        Ok(array) => array,
                        Err(message) => {
                            throw_native!(self, body, stack, pc, next - size, message)
                        }
                    };
                    // An `arguments` object reports its fixed own `length`, not
                    // the backing array's live one: `arguments[5] = x` adds an
                    // index and leaves the count alone.
                    let length =
                        zun_gc::with_current_heap(|heap| heap.array_reported_len(array))
                            .ok_or(RunError::BadToken)?;
                    push(stack, Value::Int(length as i64, zun_il::NumKind::U64));
                }
                Opcode::ArrayPop => {
                    let receiver = pop(stack)?;
                    let array = match proto_methods::array_receiver(&receiver, "pop", false) {
                        Ok(array) => array,
                        Err(message) => {
                            throw_native!(self, body, stack, pc, next - size, message)
                        }
                    };
                    // `pop()` on an empty array answers `undefined`.
                    if zun_gc::with_current_heap(|heap| heap.array_len(array)) == Some(0) {
                        push(stack, Value::Void);
                        continue;
                    }
                    if zun_gc::with_current_heap(|heap| heap.array_len(array)) != Some(0) {
                        if let Err(RunError::Native(message)) =
                            self.guard_array(array, integrity::ArrayOp::Remove)
                        {
                            throw_native!(self, body, stack, pc, next - size, message);
                        }
                    }
                    let value = zun_gc::with_current_heap_mut(|heap| {
                        heap.array_pop(array)
                            .and_then(|any| value::Value::unbox_any(any, heap))
                    })
                    .ok_or(RunError::BadToken)?;
                    push(stack, value);
                }
                Opcode::ArrayPush => {
                    let value = pop(stack)?;
                    let receiver = pop(stack)?;
                    let array = match proto_methods::array_receiver(&receiver, "push", false) {
                        Ok(array) => array,
                        Err(message) => {
                            throw_native!(self, body, stack, pc, next - size, message)
                        }
                    };
                    if let Err(RunError::Native(message)) =
                        self.guard_array(array, integrity::ArrayOp::Add)
                    {
                        throw_native!(self, body, stack, pc, next - size, message);
                    }
                    let any = zun_gc::with_current_heap_mut(|heap| match &value {
                        Value::Function(handle) => {
                            let record = heap.alloc_function_box(*handle);
                            Some(zun_core::Any::object(record.addr() as usize))
                        }
                        other => other.box_any(heap),
                    })
                    .ok_or(RunError::BadToken)?;
                    let length = zun_gc::with_current_heap_mut(|heap| heap.array_push(array, any))
                        .ok_or(RunError::BadToken)?;
                    push(stack, Value::Int(length as i64, zun_il::NumKind::U64));
                }
                Opcode::LoadLocal => push(stack, locals[operand_local(&instr.operand)].clone()),
                Opcode::StoreLocal => {
                    let v = pop(stack)?;
                    locals[operand_local(&instr.operand)] = v;
                }
                Opcode::Pop => {
                    pop(stack)?;
                }
                Opcode::Dup => {
                    let top = stack.last().cloned().ok_or_else(underflow)?;
                    push(stack, top);
                }
                // `+` concatenates when either operand is a string, even in a
                // slot the compiler typed `number`: `(f as any)("7", 1)` must
                // answer `"71"` as node does, not `8`. Every other typed
                // arithmetic opcode runs ToNumber, which `bin_float` now does.
                Opcode::AddF64 => {
                    let stringy = stack
                        .iter()
                        .rev()
                        .take(2)
                        .any(|value| matches!(value, Value::Str(_)));
                    if stringy {
                        let b = pop(stack)?;
                        let a = pop(stack)?;
                        let text = |value: &Value| -> zun_core::ZStr {
                            match value {
                                Value::Str(s) => s.clone(),
                                other => other.display().into(),
                            }
                        };
                        push(stack, Value::Str(text(&a).concat(&text(&b))));
                    } else {
                        bin_float(stack, |a, b| a + b)?;
                    }
                }
                Opcode::SubF64 => bin_float(stack, |a, b| a - b)?,
                Opcode::MulF64 => bin_float(stack, |a, b| a * b)?,
                Opcode::DivF64 => bin_float(stack, |a, b| a / b)?,
                // `js_rem` and not `a % b`: the same `zun_core` helper the Tier 1
                // thunk calls, so the tiers share one semantic. `%` resolves to
                // `compiler_builtins`' portable software `fmod` in a Rust
                // binary, which is ~4x the platform's; see that module.
                Opcode::RemF64 => bin_float(stack, zun_core::float_rem::js_rem)?,
                // Float math machine ops. Tier 1 lowers each of these to the
                // matching Cranelift instruction; these are the reference
                // results that equivalence testing holds it to.
                Opcode::SqrtF64 => un_float(stack, f64::sqrt)?,
                Opcode::AbsF64 => un_float(stack, f64::abs)?,
                Opcode::NegF64 => un_float(stack, |a| -a)?,
                Opcode::FloorF64 => un_float(stack, f64::floor)?,
                Opcode::CeilF64 => un_float(stack, f64::ceil)?,
                Opcode::TruncF64 => un_float(stack, f64::trunc)?,
                Opcode::MinF64 => bin_float(stack, js_min)?,
                Opcode::MaxF64 => bin_float(stack, js_max)?,
                // Integer machine ops. Widths come from the operand kind, so
                // the bit counts are relative to that width, not to i64.
                Opcode::RoundF64 => un_float(stack, js_round)?,
                Opcode::SignF64 => un_float(stack, js_sign)?,
                Opcode::MinI32 => bin_int_minmax(stack, true)?,
                Opcode::MaxI32 => bin_int_minmax(stack, false)?,
                Opcode::ClzI32 => un_int_bits(stack, |value, bits| {
                    (value.leading_zeros() - (64 - bits)) as u64
                })?,
                Opcode::CtzI32 => un_int_bits(stack, |value, bits| {
                    if value == 0 {
                        bits as u64
                    } else {
                        value.trailing_zeros() as u64
                    }
                })?,
                Opcode::PopcntI32 => un_int_bits(stack, |value, _| value.count_ones() as u64)?,
                // Integer arithmetic is width-generic here: the result kind
                // comes from the operands (which sema guarantees match) and the
                // value wraps to that width. A future typed-stack JIT will
                // specialize these by stack type (PLAN.md §2.1).
                Opcode::ConstI32 => push(stack, Value::Int(
                    operand_i32(&instr.operand) as i64,
                    zun_il::NumKind::I32,
                )),
                Opcode::ConstI64 => push(stack, Value::Int(
                    operand_i64(&instr.operand),
                    zun_il::NumKind::I64,
                )),
                Opcode::AddI32 => bin_int(stack, |a, b| a.wrapping_add(b))?,
                Opcode::SubI32 => bin_int(stack, |a, b| a.wrapping_sub(b))?,
                Opcode::MulI32 => bin_int(stack, |a, b| a.wrapping_mul(b))?,
                Opcode::DivI32 => bin_int_signed_aware(stack, true)?,
                Opcode::RemI32 => bin_int_signed_aware(stack, false)?,
                Opcode::NegI32 => {
                    let v = pop(stack)?;
                    let k = v.int_kind();
                    push(stack, Value::Int(value::wrap_int(v.as_int().wrapping_neg(), k), k));
                }
                // Integer bitwise, shift, and exponent machine ops, width- and
                // signedness-generic from the operand kind.
                Opcode::AndI32 => bin_int(stack, |a, b| a & b)?,
                Opcode::OrI32 => bin_int(stack, |a, b| a | b)?,
                Opcode::XorI32 => bin_int(stack, |a, b| a ^ b)?,
                Opcode::NotI32 => {
                    let v = pop(stack)?;
                    let k = v.int_kind();
                    push(stack, Value::Int(value::wrap_int(!v.as_int(), k), k));
                }
                Opcode::ShlI32 => bin_int_shift(stack, ShiftOp::Left)?,
                Opcode::ShrI32 => bin_int_shift(stack, ShiftOp::Right)?,
                Opcode::UShrI32 => bin_int_shift(stack, ShiftOp::UnsignedRight)?,
                Opcode::PowI32 => bin_int_pow(stack)?,
                Opcode::ConstUndef => push(stack, Value::Void),
                Opcode::Conv => {
                    let target = zun_il::NumKind::from_imm(operand_i32(&instr.operand))
                        .ok_or_else(|| RunError::Malformed("bad conv kind".into()))?;
                    let v = pop(stack)?;
                    push(stack, convert(&v, target));
                }
                Opcode::Concat => {
                    let b = pop(stack)?;
                    let a = pop(stack)?;
                    // A string carried through `any` is unboxed before joining.
                    let unbox = |value: Value| match value {
                        Value::Any(any) => {
                            zun_gc::with_current_heap(|heap| Value::unbox_any(any, heap))
                                .unwrap_or(Value::Any(any))
                        }
                        other => other,
                    };
                    let (a, b) = (unbox(a), unbox(b));
                    // `display()`, not `as_str()`: a statically `string`-typed
                    // operand can hold a non-string at run time (a caller's
                    // `as any`), and asserting on it **aborted the engine** --
                    // `function f(s?: string) { return "" + s }` called as
                    // `(f as any)(5)` panicked where node answers `"5"`.
                    // `display()` is ToString for every primitive, which is
                    // what the concatenation needs anyway.
                    let text = |value: &Value| -> zun_core::ZStr {
                        match value {
                            Value::Str(s) => s.clone(),
                            other => other.display().into(),
                        }
                    };
                    push(stack, Value::Str(text(&a).concat(&text(&b))));
                }
                Opcode::CmpEq => {
                    self.unify_constructor_operands(stack);
                    cmp(stack, true)?
                }
                Opcode::CmpNe => {
                    self.unify_constructor_operands(stack);
                    cmp(stack, false)?
                }
                Opcode::CmpLt | Opcode::CmpLe | Opcode::CmpGt | Opcode::CmpGe => {
                    // Objects run ToPrimitive(number) and a string meeting a non-string
                    // compares numerically, before the primitive comparison.
                    match self.coerce_relational_operands(stack) {
                        Ok(()) => {}
                        Err(RunError::Thrown(exception)) => {
                            if self.route_exception(&body, stack, pc, next - size, &exception) {
                                continue;
                            }
                            return Err(RunError::Thrown(exception));
                        }
                        Err(RunError::Native(message)) if message.starts_with("TypeError: ") => {
                            throw_native!(self, body, stack, pc, next - size, message);
                        }
                        Err(error) => return Err(error),
                    }
                    let ordering = match instr.opcode {
                        Opcode::CmpLt => Ordering::Lt,
                        Opcode::CmpLe => Ordering::Le,
                        Opcode::CmpGt => Ordering::Gt,
                        _ => Ordering::Ge,
                    };
                    compare(stack, ordering)?
                }
                Opcode::Branch => {
                    let target = branch_target(next, &instr.operand);
                    if target < *pc {
                        match self.loop_backedge(method_rid, target, stack, locals, parent) {
                            Ok(Some(resume)) => {
                                *pc = resume;
                                continue;
                            }
                            Ok(None) => {}
                            Err(RunError::Thrown(exception)) => {
                                if self.route_exception(&body, stack, pc, next - size, &exception) {
                                    continue;
                                }
                                return Err(RunError::Thrown(exception));
                            }
                            Err(error) => return Err(error),
                        }
                    }
                    *pc = target;
                }
                Opcode::BranchTrue => {
                    let condition = pop(stack)?;
                    if zun_gc::with_current_heap(|heap| {
                        crate::collections::is_truthy(&condition, heap)
                    }) {
                        let target = branch_target(next, &instr.operand);
                        if target < *pc {
                            match self.loop_backedge(method_rid, target, stack, locals, parent) {
                            Ok(Some(resume)) => {
                                *pc = resume;
                                continue;
                            }
                            Ok(None) => {}
                            Err(RunError::Thrown(exception)) => {
                                if self.route_exception(&body, stack, pc, next - size, &exception) {
                                    continue;
                                }
                                return Err(RunError::Thrown(exception));
                            }
                            Err(error) => return Err(error),
                        }
                        }
                        *pc = target;
                    }
                }
                Opcode::BranchFalse => {
                    let condition = pop(stack)?;
                    if !zun_gc::with_current_heap(|heap| {
                        crate::collections::is_truthy(&condition, heap)
                    }) {
                        let target = branch_target(next, &instr.operand);
                        if target < *pc {
                            match self.loop_backedge(method_rid, target, stack, locals, parent) {
                            Ok(Some(resume)) => {
                                *pc = resume;
                                continue;
                            }
                            Ok(None) => {}
                            Err(RunError::Thrown(exception)) => {
                                if self.route_exception(&body, stack, pc, next - size, &exception) {
                                    continue;
                                }
                                return Err(RunError::Thrown(exception));
                            }
                            Err(error) => return Err(error),
                        }
                        }
                        *pc = target;
                    }
                }
                Opcode::Ret => {
                    return Ok(stack.pop().unwrap_or(Value::Void));
                }
                Opcode::Throw => match self.op_throw(stack, pc, &body, size)? {
                    ArmFlow::Next => {}
                    ArmFlow::Continue => continue,
                },
                Opcode::Rethrow => match self.op_rethrow(stack, pc, &body, next, size)? {
                    ArmFlow::Next => {}
                    ArmFlow::Continue => continue,
                },
                Opcode::Call => {
                    let token = operand_token(&instr.operand);
                    if token.table() == Some(TableKind::MemberRef) {
                        let member = self
                            .module
                            .tables
                            .member_refs
                            .get(token.rid() as usize - 1)
                            .ok_or(RunError::BadToken)?;
                        let module_ref = self
                            .module
                            .tables
                            .module_refs
                            .get(member.parent.rid() as usize - 1)
                            .ok_or(RunError::BadToken)?;
                        let module_name = self.module.strings.get(module_ref.name);
                        let member_name = self.module.strings.get(member.name);
                        if let Some(hook) = self.hook {
                            let signature = self.module.blobs.get(member.signature);
                            let arity = signature.first().copied().map(usize::from);
                            if let Some(arity) = arity {
                                if stack.len() < arity {
                                    return Err(RunError::BadToken);
                                }
                                let start = stack.len() - arity;
                                // Host code runs here, possibly calling back into the interpreter
                                // with a chain this activation does not publish.
                                let _host = zun_gc::StringSweepInhibit::enter();
                                if let Some(result) = hook.try_call_external_typed(
                                    module_name,
                                    member_name,
                                    signature,
                                    &stack[start..],
                                ) {
                                    stack.truncate(start);
                                    match result {
                                        Ok(value) => push(stack, value),
                                        // What the extension throws is caught
                                        // like any other exception.
                                        Err(RunError::Thrown(exception)) => {
                                            let at = next - size;
                                            if !self.route_exception(&body, stack, pc, at, &exception) {
                                                return Err(RunError::Thrown(exception));
                                            }
                                        }
                                        Err(RunError::Native(message)) => {
                                            throw_native!(self, body, stack, pc, next - size, message)
                                        }
                                        Err(error) => return Err(error),
                                    }
                                    continue;
                                }
                            }
                        }
                        let loader = self.loader.ok_or(RunError::BadToken)?;
                        let resolved = loader
                            .resolve_member_ref_in_module(self.module, token)
                            .map_err(|_| RunError::BadToken)?;
                        let callee = resolved.scope.module();
                        let callee_body = read_body(
                            &callee.code,
                            callee.tables.method_defs[resolved.token.rid() as usize - 1]
                                .body_offset,
                        )
                        .map_err(|e| RunError::Malformed(e.to_string()))?;
                        let args = pop_n(stack, callee_body.param_count as usize)?;
                        if args.iter().any(|arg| matches!(arg, Value::Object(_))) {
                            return Err(RunError::BadToken);
                        }
                        let result = match run_method_loaded(
                            resolved.scope,
                            loader,
                            resolved.token.rid(),
                            args,
                            self.output,
                        ) {
                            Ok(value) => value,
                            Err(RunError::Thrown(exception)) => {
                                if self.route_exception(&body, stack, pc, next - size, &exception) {
                                    continue;
                                }
                                return Err(RunError::Thrown(exception));
                            }
                            Err(error) => return Err(error),
                        };
                        push(stack, result);
                        continue;
                    }
                    if token.table() != Some(TableKind::MethodDef) {
                        return Err(RunError::BadToken);
                    }
                    let callee_rid = token.rid();
                    // The callee's own dispatch prepares it anyway; reading the
                    // arity from the prepared form here means the header is
                    // parsed once per method instead of twice per call.
                    let callee_params = self.prepared(callee_rid)?.body.param_count;
                    // Offer the arguments to the JIT where they already are, on
                    // the operand stack, and move them into a `Vec` only for a
                    // Tier 0 callee. The census of 2026-12-18 put one allocation
                    // per call on this `pop_n`.
                    //
                    // The caller link covers `stack[..base]` only, so it and the
                    // argument slice are disjoint: `RootLink` de-duplicates a
                    // relocation pass per link, not per slot, and two links over
                    // overlapping slices would relocate the same address twice.
                    // That is also exactly today's link, which was built after
                    // the pop and so already excluded the arguments.
                    let base = stack
                        .len()
                        .checked_sub(callee_params as usize)
                        .ok_or(RunError::BadToken)?;
                    let native = {
                        let (below, args) = stack.split_at_mut(base);
                        let link = RootLink {
                            stack: std::ptr::from_mut(below),
                            locals: std::ptr::from_mut(locals.as_mut_slice()),
                            parent,
                            marks: Default::default(),
                        };
                        self.dispatch_native(callee_rid, args, Some(&link))
                    };
                    let outcome = match native {
                        Some(result) => {
                            // Before any routing: a handler resumes on the depth
                            // it recorded, which does not include these.
                            stack.truncate(base);
                            self.outcome_of(result)
                        }
                        None => {
                            let args = stack.split_off(base);
                            // Rebuilt rather than reused across `split_off`: the
                            // buffer does not move, but a raw pointer taken from
                            // the earlier split borrow is a provenance question
                            // not worth carrying.
                            let link = RootLink {
                                stack: std::ptr::from_mut(stack.as_mut_slice()),
                                locals: std::ptr::from_mut(locals.as_mut_slice()),
                                parent,
                                marks: Default::default(),
                            };
                            let result = self.call(callee_rid, args, Some(&link));
                            self.outcome_of(result)
                        }
                    };
                    let result = match outcome {
                        ExecutionOutcome::Complete(value) => value,
                        ExecutionOutcome::Thrown(exception) => {
                            if self.route_exception(&body, stack, pc, next - size, &exception) {
                                continue;
                            }
                            return Err(RunError::Thrown(exception));
                        }
                        ExecutionOutcome::Fault(error) => return Err(error),
                        ExecutionOutcome::Suspended(frame) => {
                            return Err(self.propagate_suspended(
                                frame,
                                ExecutionFrame::snapshot(method_rid, *pc, stack, locals),
                            ));
                        }
                    };
                    push(stack, result);
                }
                Opcode::CallRest => {
                    match self.op_call_rest(
                        stack, pc, locals, &body, instr, next, size, method_rid, parent,
                    )? {
                        ArmFlow::Next => {}
                        ArmFlow::Continue => continue,
                    }
                }
                Opcode::CallRestArray => {
                    match self.op_call_rest_array(
                        stack, pc, locals, &body, instr, next, size, method_rid, parent,
                    )? {
                        ArmFlow::Next => {}
                        ArmFlow::Continue => continue,
                    }
                }
                Opcode::CallRestArrayFixed => {
                    match self.op_call_rest_array_fixed(
                        stack, pc, locals, &body, instr, next, size, method_rid, parent,
                    )? {
                        ArmFlow::Next => {}
                        ArmFlow::Continue => continue,
                    }
                }
                Opcode::CallIndirect | Opcode::CallIndirectN => {
                    // `call.indirect.n` is the dynamic form with an explicit
                    // argument count (operand) instead of a signature token.
                    let counted = instr.opcode == Opcode::CallIndirectN;
                    let token = if counted {
                        zun_metadata::Token::null(TableKind::MethodDef)
                    } else {
                        operand_token(&instr.operand)
                    };
                    if !matches!(
                        token.table(),
                        Some(TableKind::MethodDef | TableKind::MemberRef)
                    ) {
                        return Err(RunError::BadToken);
                    }
                    let dynamic = token.rid() == 0;
                    let reducer = dynamic && token.table() == Some(TableKind::MemberRef);
                    let expected_params = if counted {
                        let count = operand_i32(&instr.operand);
                        if count < 0 {
                            return Err(RunError::BadToken);
                        }
                        count as usize
                    } else if dynamic {
                        if reducer {
                            2
                        } else {
                            1
                        }
                    } else {
                        let signature = self.prepared(token.rid())?;
                        // A closure method's local 0 is the capture
                        // environment, carried by the function value and not
                        // pushed by the call site (see `MethodBody::closure_env`
                        // and the arity table in `zun_module::stack_effect`).
                        signature.body.param_count as usize
                            - usize::from(signature.body.closure_env)
                    };
                    // The common case, a plain function value, takes the shared
                    // fast path; anything it cannot prove plain falls through to
                    // the general path below with the stack untouched.
                    if let Some(flow) = self.op_call_indirect_plain(
                        stack,
                        pc,
                        locals,
                        &body,
                        token,
                        expected_params,
                        next,
                        size,
                        method_rid,
                        parent,
                    ) {
                        flow?;
                        continue;
                    }
                    let args = pop_n(stack, expected_params)?;
                    let function = pop(stack)?;
                    // A function value carried through `any` is unboxed first.
                    let function = match function {
                        Value::Any(any) => {
                            zun_gc::with_current_heap(|heap| Value::unbox_any(any, heap))
                                .unwrap_or(Value::Any(any))
                        }
                        other => other,
                    };
                    // A function stored in an array/`any` slot rides a function-box record.
                    let function = zun_gc::with_current_heap(|heap| {
                        crate::collections::unbox_function_box(function, heap)
                    });
                    // A proxy reached through `any` is called through its `apply` trap
                    // (or forwarded to the callable it wraps).
                    if let Value::Object(proxy) = &function {
                        if zun_gc::with_current_heap(|heap| heap.proxy_target(*proxy).is_some()) {
                            let array = zun_gc::with_current_heap_mut(|heap| heap.alloc_array(0));
                            // `proxyApply` runs the trap, which can collect: the proxy and the
                            // argument array are read back through guards.
                            zun_gc::root!(proxy = *proxy);
                            zun_gc::root!(array = array);
                            for arg in &args {
                                zun_gc::with_current_heap_mut(|heap| {
                                    let boxed =
                                        arg.box_any(heap).unwrap_or_else(zun_core::Any::void);
                                    heap.array_push(array.get(), boxed);
                                });
                            }
                            let outcome = self.call_managed_collection(
                                "proxyApply",
                                &[
                                    Value::Object(proxy.get()),
                                    Value::Null,
                                    Value::Object(array.get()),
                                ],
                            );
                            match outcome {
                                Ok(result) => {
                                    push(stack, result);
                                    continue;
                                }
                                Err(RunError::Thrown(exception)) => {
                                    if self.route_exception(
                                        &body,
                                        stack,
                                        pc,
                                        next - size,
                                        &exception,
                                    ) {
                                        continue;
                                    }
                                    return Err(RunError::Thrown(exception));
                                }
                                // A `Native` error from the trap path carries a
                                // JS error message; route it so it is catchable
                                // rather than ending the process. Without this,
                                // `new Proxy({}, {})()` reported a TypeError
                                // that no `try` could see.
                                Err(RunError::Native(message)) => {
                                    throw_native!(self, body, stack, pc, next - size, message);
                                }
                                Err(error) => return Err(error),
                            }
                        }
                    }
                    // A built-in constructor that is a plain function when called
                    // (`const S: any = Symbol; S("d")`) runs its call behaviour.
                    let function = match self.callable_ctor_handle(&function) {
                        Some(handle) => Value::Function(handle),
                        None => function,
                    };
                    let Value::Function(handle) = function else {
                        // `Function(p1, ..., body)` reached as a value: calling the
                        // constructor is identical to constructing it.
                        if self.is_function_constructor(&function) {
                            match self.function_from_strings(args) {
                                Ok(built) => {
                                    push(stack, Value::Function(built));
                                    continue;
                                }
                                Err(RunError::Thrown(exception)) => {
                                    if self.route_exception(
                                        &body,
                                        stack,
                                        pc,
                                        next - size,
                                        &exception,
                                    ) {
                                        continue;
                                    }
                                    return Err(RunError::Thrown(exception));
                                }
                                Err(error) => return Err(error),
                            }
                        }
                        // Calling a non-callable value is a catchable TypeError.
                        let what = match &function {
                            Value::Void => "undefined",
                            Value::Null => "null",
                            Value::Bool(_) => "boolean",
                            Value::Int(..) | Value::Float(..) => "number",
                            Value::Str(_) => "string",
                            Value::Any(any) if any.tag() == zun_core::AnyTag::ClassDescriptor => {
                                "class"
                            }
                            // A constructor record (a class value boxed into a GC
                            // object) is a class; any other object is not callable.
                            Value::Object(obj)
                                if zun_gc::with_current_heap(|heap| {
                                    heap.dynamic_class_token(*obj).is_some()
                                }) =>
                            {
                                "class"
                            }
                            Value::Object(_) => "object",
                            _ => "value",
                        };
                        if what == "value" {
                            return Err(RunError::BadToken);
                        }
                        let message = if what == "class" {
                            self.class_call_refusal(&function).unwrap_or_default()
                        } else {
                            format!("{what} is not a function")
                        };
                        match self.new_error_object("TypeError", &message) {
                            Some(error) => {
                                let exception = Value::Object(error);
                                if self.route_exception(&body, stack, pc, next - size, &exception) {
                                    continue;
                                }
                                return Err(RunError::Thrown(exception));
                            }
                            None => return Err(RunError::Native(format!("TypeError: {message}"))),
                        }
                    };
                    if handle.generator_method().is_some() {
                        let result = self.invoke_function_value(handle, args)?;
                        push(stack, result);
                        continue;
                    }
                    if handle.builtin_method().is_some_and(|kind| kind >= 16) {
                        // A built-in method value called on its own (`const f = Math.max;
                        // f(1, 2)`): no receiver, so `this` is `undefined`.
                        let link = RootLink {
                            stack: std::ptr::from_mut(stack.as_mut_slice()),
                            locals: std::ptr::from_mut(locals.as_mut_slice()),
                            parent,
                            marks: Default::default(),
                        };
                        let _native_link = self.publish_native_link(&link);
                        match self.invoke_builtin_with_this(handle, Value::Void, args) {
                            Ok(result) => {
                                push(stack, result);
                                continue;
                            }
                            Err(RunError::Native(message)) => {
                                let exception = native_error::split_native_error(&message)
                                    .and_then(|(class, text)| self.make_error_value(class, text));
                                let Some(exception) = exception else {
                                    return Err(RunError::Native(message));
                                };
                                if self.route_exception(&body, stack, pc, next - size, &exception) {
                                    continue;
                                }
                                return Err(RunError::Thrown(exception));
                            }
                            Err(RunError::Thrown(exception)) => {
                                if self.route_exception(&body, stack, pc, next - size, &exception) {
                                    continue;
                                }
                                return Err(RunError::Thrown(exception));
                            }
                            Err(error) => return Err(error),
                        }
                    }
                    if let Some((promise, mode)) = self.settler_of(handle) {
                        // A `Promise.withResolvers` settler: settle natively and
                        // push its `undefined` result (no method body to run).
                        let result = self.invoke_promise_settler(promise, mode, args)?;
                        push(stack, result);
                        continue;
                    }
                    // A plain call of a receiver-taking closure value (`const f =
                    // function () { this.x }; f(1)`): the receiver is `undefined`,
                    // so the hidden first parameter must not swallow an argument.
                    let args = if (counted || dynamic) && self.handle_declares_this(handle) {
                        let mut with_receiver = Vec::with_capacity(args.len() + 1);
                        with_receiver.push(Value::Void);
                        with_receiver.extend(args);
                        with_receiver
                    } else {
                        args
                    };
                    if handle.is_bound() {
                        // A `bind`-produced bound function: resolve its target and
                        // prepended arguments, then dispatch through the shared
                        // interpreter path (routing exceptions like a direct call).
                        let (inner, chain_args) = match self.unwrap_bound_chain(handle, args) {
                            Ok(unwrapped) => unwrapped,
                            // Calling a bound class: the TypeError is catchable
                            // in this frame, as one thrown by the callee is.
                            Err(RunError::Native(message)) => {
                                let exception = native_error::split_native_error(&message)
                                    .and_then(|(class, text)| self.make_error_value(class, text));
                                let Some(exception) = exception else {
                                    return Err(RunError::Native(message));
                                };
                                if self.route_exception(&body, stack, pc, next - size, &exception) {
                                    continue;
                                }
                                return Err(RunError::Thrown(exception));
                            }
                            Err(error) => return Err(error),
                        };
                        if inner.builtin_method().is_some() || inner.generator_method().is_some() {
                            // A bound built-in method value
                            // (`Function.prototype.bind.bind(f)`): invoke it as a value.
                            let link = RootLink {
                                stack: std::ptr::from_mut(stack.as_mut_slice()),
                                locals: std::ptr::from_mut(locals.as_mut_slice()),
                                parent,
                                marks: Default::default(),
                            };
                            let _native_link = self.publish_native_link(&link);
                            match self.invoke_function_value(inner, chain_args) {
                                Ok(result) => {
                                    push(stack, result);
                                    continue;
                                }
                                Err(RunError::Native(message)) => {
                                    let exception = native_error::split_native_error(&message)
                                        .and_then(|(class, text)| {
                                            self.make_error_value(class, text)
                                        });
                                    let Some(exception) = exception else {
                                        return Err(RunError::Native(message));
                                    };
                                    if self.route_exception(&body, stack, pc, next - size, &exception)
                                    {
                                        continue;
                                    }
                                    return Err(RunError::Thrown(exception));
                                }
                                Err(RunError::Thrown(exception)) => {
                                    if self.route_exception(&body, stack, pc, next - size, &exception)
                                    {
                                        continue;
                                    }
                                    return Err(RunError::Thrown(exception));
                                }
                                Err(error) => return Err(error),
                            }
                        }
                        let (target_rid, call_args) = Self::finish_call_target(inner, chain_args);
                        // A declared target ending in a rest parameter takes its
                        // trailing arguments (bound ones included) packed.
                        let call_args = self.pack_rest_call_args(target_rid, call_args);
                        let link = RootLink {
                            stack: std::ptr::from_mut(stack.as_mut_slice()),
                            locals: std::ptr::from_mut(locals.as_mut_slice()),
                            parent,
                            marks: Default::default(),
                        };
                        let result = match self.dispatch_outcome(target_rid, call_args, Some(&link))
                        {
                            ExecutionOutcome::Complete(value) => value,
                            ExecutionOutcome::Thrown(exception) => {
                                if self.route_exception(&body, stack, pc, next - size, &exception) {
                                    continue;
                                }
                                return Err(RunError::Thrown(exception));
                            }
                            ExecutionOutcome::Fault(error) => return Err(error),
                            ExecutionOutcome::Suspended(frame) => {
                                return Err(self.propagate_suspended(
                                    frame,
                                    ExecutionFrame::snapshot(method_rid, *pc, stack, locals),
                                ));
                            }
                        };
                        push(stack, result);
                        continue;
                    }
                    // A concrete token is a *monomorphism assertion*: the
                    // compiler proved this site only ever reaches that one
                    // method, so the value's rid must match. That half stays.
                    //
                    // The half that used to be here, rejecting any handle
                    // carrying an environment, is gone: a closure's function
                    // value always carries one (`MakeClosure` passes
                    // `Some(..)` unconditionally, even with no captures), so
                    // that test refused the entire shape rather than an unsafe
                    // subset of it. The environment is supplied below, as local
                    // 0, which is what `MethodBody::closure_env` records.
                    if !dynamic && handle.method_rid() != token.rid() {
                        return Err(RunError::BadToken);
                    }
                    let environment = handle
                        .environment()
                        .map(|address| unsafe { zun_gc::Obj::from_addr(address as *mut u64) });
                    let target = self
                        .module
                        .tables
                        .method_defs
                        .get(handle.method_rid() as usize - 1)
                        .ok_or(RunError::BadToken)?;
                    let _target_body = read_body(&self.module.code, target.body_offset)
                        .map_err(|e| RunError::Malformed(e.to_string()))?;
                    let hidden_environment = environment.is_some();
                    // A dynamic call adapts surplus/missing arguments to the
                    // callee's parameters in `call_inner` (JS semantics), so a
                    // count mismatch is not an error here.
                    let _ = hidden_environment;
                    let call_args = if let Some(environment) = environment {
                        let mut closure_args = Vec::with_capacity(args.len() + 1);
                        closure_args.push(Value::Object(environment));
                        closure_args.extend(args);
                        closure_args
                    } else {
                        args
                    };
                    // A *declared* function ending in a rest parameter expects
                    // its trailing arguments packed into an array. A typed call
                    // site packs them itself; a dynamic one (`const g: any = f;
                    // g(1, 2, 3)`) arrives unpacked. Every other dynamic entry
                    // already packed here -- this opcode was the one that did
                    // not, so the body read a loose argument where it expects
                    // the array and aborted the engine.
                    let call_args = if counted || dynamic {
                        self.pack_rest_call_args(handle.method_rid(), call_args)
                    } else {
                        call_args
                    };
                    // Calling a generator function through a function value creates
                    // the generator object instead of running the body.
                    let link = RootLink {
                        stack: std::ptr::from_mut(stack.as_mut_slice()),
                        locals: std::ptr::from_mut(locals.as_mut_slice()),
                        parent,
                        marks: Default::default(),
                    };
                    if self.method_contains_yield(handle.method_rid()) {
                        // An `async function*` hands its coroutine to the prelude's
                        // `__zunMakeAsyncGen`, a managed call that can collect. It has
                        // no link of its own, so publish this activation or the
                        // caller's locals (an array built before the call) go
                        // unrooted and are left stale when the heap moves.
                        let _native_link = self.publish_native_link(&link);
                        let generator = self.create_generator(handle.method_rid(), &call_args)?;
                        push(stack, generator);
                        continue;
                    }
                    let result =
                        match self.dispatch_outcome(handle.method_rid(), call_args, Some(&link)) {
                            ExecutionOutcome::Complete(value) => value,
                            ExecutionOutcome::Thrown(exception) => {
                                if self.route_exception(&body, stack, pc, next - size, &exception) {
                                    continue;
                                }
                                return Err(RunError::Thrown(exception));
                            }
                            ExecutionOutcome::Fault(error) => return Err(error),
                            ExecutionOutcome::Suspended(frame) => {
                                return Err(self.propagate_suspended(
                                    frame,
                                    ExecutionFrame::snapshot(method_rid, *pc, stack, locals),
                                ));
                            }
                        };
                    push(stack, result);
                }
                Opcode::CallIndirectRest => {
                    match self.op_call_indirect_rest(
                        stack, pc, locals, &body, instr, next, size, method_rid, parent,
                    )? {
                        ArmFlow::Next => {}
                        ArmFlow::Continue => continue,
                    }
                }
                Opcode::CallBuiltin => {
                    let id = operand_i32(&instr.operand);
                    // An index conversion precedes every `a[i]` of a `number`
                    // and runs no managed code.
                    if id == typed_arrays::number_to_index_id() {
                        if let Some(top @ Value::Float(..)) = stack.last_mut() {
                            let index = zun_core::number_to_index(top.as_number());
                            *top = Value::Int(index as i64, zun_il::NumKind::U64);
                            continue;
                        }
                    }
                    // Safepoint: a builtin allocates, and many of them re-enter
                    // a managed callee (a callback, or a method reached through
                    // a dynamic member) which has no link of its own to thread.
                    // Publish this activation so a collection taken down there
                    // still roots and rewrites this frame. `link` is declared
                    // first so it outlives the scope.
                    let link = RootLink {
                        stack: std::ptr::from_mut(stack.as_mut_slice()),
                        locals: std::ptr::from_mut(locals.as_mut_slice()),
                        parent,
                        marks: Default::default(),
                    };
                    let native_link = self.publish_native_link(&link);
                    let outcome = self.execute_builtin(id, stack);
                    drop(native_link);
                    match outcome {
                        Ok(()) => {
                            // `hostHooks.collectGarbage()` asks; this frame is
                            // at a safepoint again and can.
                            if zun_gc::collection_may_be_requested() {
                                self.collect_if_requested(stack, locals, parent);
                            }
                        }
                        Err(RunError::Thrown(exception)) => {
                            // A native failure naming a prelude error class, or
                            // a user callback invoked by the native, threw.
                            if self.route_exception(&body, stack, pc, next - size, &exception) {
                                continue;
                            }
                            return Err(RunError::Thrown(exception));
                        }
                        Err(error) => return Err(error),
                    }
                }
                Opcode::NewObj => {
                    // Safepoint: only the interpreter triggers GC, and only
                    // here, where every live object reference is reachable from
                    // the current frame plus the ancestor root chain (no JIT
                    // frame is executing at this point).
                    self.poll_gc(stack, locals, parent);
                    let token = operand_token(&instr.operand);
                    let (field_start, field_count) = self.type_field_range(token)?;
                    // Validate by *peeking*, before `pop_n`. Throwing after the
                    // pop left the operand stack shorter than the handler's
                    // recorded depth, so a `catch` resumed on a short stack and
                    // the *next* construction read a stale slot: two of these
                    // in one program aborted in `as_number` while either alone
                    // threw cleanly. `throw_native!` restores the stack to the
                    // handler, not the values this arm already consumed.
                    let base = stack.len().checked_sub(field_count).ok_or(RunError::BadToken)?;
                    // The message names the value the slot would see, so the
                    // refusal is judged on the unboxed value, not the carrier.
                    // The field kinds are read one at a time from the metadata
                    // rather than collected into a `Vec`: this arm runs once per
                    // `new`, and the census of 2026-12-18 put two of this
                    // object's four allocations here and at the `pop_n` below.
                    let misfit = zun_gc::with_current_heap(|h| {
                        for i in 0..field_count {
                            let kind = self.field_kind_at(field_start + i as u32)?;
                            let value = &stack[base + i];
                            if value::slot_fit(kind, value, h) != value::SlotFit::Fits {
                                return Ok(Some((i as u32, value::unboxed_slot_value(value, h))));
                            }
                        }
                        Ok::<_, RunError>(None)
                    })?;
                    if let Some((offset, value)) = misfit {
                        let message = self.field_slot_message(field_start + offset, &value);
                        throw_native!(self, body, stack, pc, next - size, message);
                    }
                    // The arguments stay on the operand stack across the
                    // allocation instead of moving into a `Vec`, so they are
                    // still reachable from the frame if `alloc` has to take a
                    // chunk. `stack.truncate` below is the pop, and it must
                    // happen before the push, not before the allocation.
                    let obj = zun_gc::with_current_heap_mut(|h| {
                        let obj = h.alloc(token.rid(), zun_gc::RuntimeKind::TypedInstance, field_count);
                        for i in 0..field_count {
                            let kind = self.field_kind_at(field_start + i as u32)?;
                            let stored = value::store_field(kind, obj, i, &stack[base + i], h);
                            debug_assert!(stored, "every argument fit its slot above");
                        }
                        Ok::<_, RunError>(obj)
                    })?;
                    stack.truncate(base);
                    push(stack, Value::Object(obj));
                }
                Opcode::LoadField => {
                    let token = operand_token(&instr.operand);
                    let field = self
                        .types
                        .get_field(token.rid())
                        .ok_or(RunError::BadToken)?;
                    let slot = field.slot;
                    let kind = field.kind;
                    let receiver = pop(stack)?;
                    let obj = match value::field_receiver(&receiver) {
                        Some(obj) => obj,
                        None => {
                            let message = format!(
                                "TypeError: {}",
                                self.field_receiver_message(token, &receiver, false)
                            );
                            throw_native!(self, body, stack, pc, next - size, message);
                        }
                    };
                    // A private field only answers to a receiver that carries
                    // its brand. See `private_field_brand_ok`: without this a
                    // prototype swap reinterpreted another class's slot bits.
                    if self.field_rid_is_private(token.rid())
                        && !self.private_field_brand_ok(token.rid(), obj)
                    {
                        let message = "TypeError: Cannot read a private member \
                                       from an object whose class did not declare it"
                            .to_string();
                        throw_native!(self, body, stack, pc, next - size, message);
                    }
                    // A dynamic object never carries a class's fixed fields
                    // (a private-brand mismatch): TypeError, not a bad read.
                    // An *instance bag* is the exception: a typed instance that
                    // gained an expando property still has every fixed field, so
                    // reading one is valid. Without this, any typed class with a
                    // getter stopped working the moment an instance took an
                    // expando. `instance_class_prototype` draws the same line.
                    // An instance of another class keeps other fields, or none,
                    // in these slots: it is read by name as well.
                    let foreign = !self.private_field_brand_ok(token.rid(), obj);
                    let loaded = zun_gc::with_current_heap(|h| {
                        if foreign || (h.is_dynamic_object(obj) && !h.is_instance_bag(obj)) {
                            None
                        } else {
                            Some(value::load_field(kind, obj, slot, h))
                        }
                    });
                    let v = match loaded {
                        Some(v) => v,
                        // A plain dynamic object that *carries* the property is
                        // a legitimate borrowed receiver:
                        // `Counter.prototype.bump` called on `{ n: 10 }` reads
                        // `n` by name in JS. The property has to be present,
                        // not merely public: a built-in's internal slot is
                        // declared as an ordinary field too, so falling back
                        // whenever the name was public made
                        // `Date.prototype.getTime.call({})` answer `undefined`
                        // where node throws. A `#private` field keeps the brand
                        // check in every case, which is what this rule was
                        // written for.
                        None => match self
                            .public_field_name(token)
                            .and_then(|name| zun_gc::with_current_heap(|h| h.dynamic_get(obj, &name)))
                        {
                            // Typed code works on the value, not its carrier.
                            Some(any) => zun_gc::with_current_heap(|h| Value::unbox_any(any, h))
                                .unwrap_or(Value::Void),
                            // A method of the program's own class, called on
                            // another object: a property it lacks.
                            None if self.field_of_written_class(token) => {
                                match self
                                    .public_field_name(token)
                                    .map(|name| self.dynamic_member_get(obj, &name))
                                {
                                    Some(Ok(value)) => value,
                                    Some(Err(RunError::Thrown(exception))) => {
                                        if self.route_exception(&body, stack, pc, next - size, &exception) {
                                            continue;
                                        }
                                        return Err(RunError::Thrown(exception));
                                    }
                                    Some(Err(error)) => return Err(error),
                                    None => Value::Void,
                                }
                            }
                            None => {
                                // The stored name is class-qualified
                                // (`#P##secret`); node names only the member.
                                let named = self
                                    .module
                                    .tables
                                    .field_defs
                                    .get((token.rid() as usize).wrapping_sub(1))
                                    .map(|f| self.module.strings.get(f.name))
                                    .and_then(|raw| raw.rsplit('#').find(|part| !part.is_empty()))
                                    .map(|member| format!(" #{member}"))
                                    .unwrap_or_default();
                                throw_native!(self, body, stack, pc, next - size, format!("TypeError: Cannot read private member{named} from an object whose class did not declare it"));
                            }
                        },
                    };
                    push(stack, v);
                }
                Opcode::StoreField => {
                    let token = operand_token(&instr.operand);
                    let field = self
                        .types
                        .get_field(token.rid())
                        .ok_or(RunError::BadToken)?;
                    let slot = field.slot;
                    let kind = field.kind;
                    let value = pop(stack)?;
                    let receiver = pop(stack)?;
                    let obj = match value::field_receiver(&receiver) {
                        Some(obj) => obj,
                        None => {
                            let message = format!(
                                "TypeError: {}",
                                self.field_receiver_message(token, &receiver, true)
                            );
                            throw_native!(self, body, stack, pc, next - size, message);
                        }
                    };
                    // Same brand gate as the read path.
                    if self.field_rid_is_private(token.rid())
                        && !self.private_field_brand_ok(token.rid(), obj)
                    {
                        let message = "TypeError: Cannot write a private member \
                                       to an object whose class did not declare it"
                            .to_string();
                        throw_native!(self, body, stack, pc, next - size, message);
                    }
                    // The mirror of the load side: writing a class's fixed slot
                    // into a plain dynamic object would scribble on whatever
                    // that object keeps there, so a public field stores by
                    // name instead.
                    let dynamic_target = zun_gc::with_current_heap(|h| {
                        h.is_dynamic_object(obj) && !h.is_instance_bag(obj)
                    });
                    let plain = zun_gc::with_current_heap(|h| {
                        h.is_dynamic_object(obj) && !h.is_instance_bag(obj)
                    });
                    // `Object.freeze` applies to a declared field reached
                    // through its fixed slot as much as to one reached by name,
                    // and answers it the same way.
                    //
                    // Asked name-free first: naming the field allocates a
                    // `String` (`public_field_name`), and this arm runs on
                    // every typed store, so the common case must not pay for
                    // it. A typed instance with no expandos has no property
                    // table, so the guard is one probe and no allocation.
                    //
                    // The predicate is the *existing property* one: a declared
                    // field is always already there, so freezing refuses a
                    // write to it and sealing does not. Both of the obvious
                    // spellings are wrong here and were measured to be --
                    // `dynamic_is_frozen` reads a sealed instance as frozen
                    // (its granular arm scans the property table, which a
                    // typed instance leaves empty, so `all` holds vacuously),
                    // and `named_store_refusal` judges the field a *new* key
                    // for the same reason and reports "not extensible".
                    // `Object.seal(s); s.x = 5` answered a `TypeError` under
                    // both, where node writes 5.
                    if zun_gc::with_current_heap(|h| h.dynamic_restricts_existing_writes(obj)) {
                        if let Some(name) = self.public_field_name(token) {
                            let refused = zun_gc::with_current_heap(|heap| {
                                !heap.dynamic_can_set_declared(obj, &name)
                            });
                            if refused {
                                let message = integrity::read_only_store_message(&name);
                                throw_native!(self, body, stack, pc, next - size, message);
                            }
                        }
                    }
                    if !plain && !self.private_field_brand_ok(token.rid(), obj) {
                        // An instance of another class: its own field or setter
                        // of that name, else a new property of it.
                        let Some(name) = self.public_field_name(token) else {
                            return Err(RunError::BadToken);
                        };
                        let stored = match self.instance_member_set(obj, &name, &value) {
                            metadata::MemberStore::Stored => Ok(true),
                            metadata::MemberStore::Refused(message) => {
                                throw_native!(self, body, stack, pc, next - size, message);
                            }
                            metadata::MemberStore::Unhandled => {
                                self.instance_member_setter_call(obj, &name, &value)
                            }
                        };
                        match stored {
                            Ok(true) => {}
                            Ok(false) => {
                                let boxed = zun_gc::with_current_heap_mut(|h| value.box_any_cell(h))
                                    .unwrap_or_else(zun_core::Any::void);
                                zun_gc::with_current_heap_mut(|h| {
                                    if obj.has_typed_layout() {
                                        h.ensure_instance_bag(obj);
                                    } else {
                                        h.ensure_dynamic_entry(obj);
                                    }
                                    h.dynamic_set(obj, &name, boxed);
                                });
                            }
                            Err(RunError::Thrown(exception)) => {
                                if self.route_exception(&body, stack, pc, next - size, &exception) {
                                    continue;
                                }
                                return Err(RunError::Thrown(exception));
                            }
                            Err(error) => return Err(error),
                        }
                        push(stack, value);
                        continue;
                    }
                    let by_name = self
                        .public_field_name(token)
                        .filter(|_| dynamic_target)
                        .filter(|name| {
                            zun_gc::with_current_heap(|h| h.dynamic_get(obj, name).is_some())
                                || self.field_of_written_class(token)
                        });
                    match by_name {
                        Some(name) => {
                            let boxed = self.proto_box(value.clone());
                            let any = match boxed {
                                Value::Any(any) => any,
                                _ => zun_core::Any::void(),
                            };
                            zun_gc::with_current_heap_mut(|h| h.dynamic_set(obj, &name, any));
                        }
                        None => {
                            // Judged on the value the slot actually sees. This
                            // used to check the still-boxed carrier and unbox
                            // afterwards, so an `any` holding a string reached
                            // `as_int` and aborted the engine on an ordinary
                            // `i.n = v` with no cast anywhere.
                            let stored = zun_gc::with_current_heap_mut(|h| {
                                value::store_field(kind, obj, slot, &value, h)
                            });
                            if !stored {
                                let offered = zun_gc::with_current_heap(|h| {
                                    value::unboxed_slot_value(&value, h)
                                });
                                let message = self.field_slot_message(token.rid(), &offered);
                                throw_native!(self, body, stack, pc, next - size, message);
                            }
                        }
                    }
                    push(stack, value);
                }
                Opcode::CallVirt => {
                    let token = operand_token(&instr.operand);
                    if token.table() != Some(TableKind::MethodDef) {
                        return Err(RunError::BadToken);
                    }
                    // The static method gives the call's name and arity.
                    let static_method = self
                        .module
                        .tables
                        .method_defs
                        .get(token.rid() as usize - 1)
                        .ok_or(RunError::BadToken)?;
                    // Arity from the prepared form: the same header parse the
                    // callee's own dispatch would do, done once per method.
                    let static_params = self.prepared(token.rid())?.body.param_count;
                    // The receiver tests below read the arguments where they
                    // are, on the operand stack, so a call that the JIT takes
                    // never moves them into a `Vec`: that `pop_n` was one
                    // allocation per method call in the census of 2026-12-18.
                    // `stack.get(base)` and not `stack[base]`, because a
                    // zero-parameter virtual call has no receiver slot and
                    // indexing would read the caller's own value.
                    let base = stack
                        .len()
                        .checked_sub(static_params as usize)
                        .ok_or(RunError::BadToken)?;
                    let receiver = stack.get(base);
                    // Primitive-backed classes use static method binding: the
                    // receiver is still passed as `this`, but has no heap type
                    // to consult for virtual dispatch.
                    let primitive_receiver =
                        matches!(receiver, Some(Value::Str(_) | Value::Float(_, _)))
                            || (self.is_array_method(token.rid())
                                && matches!(receiver, Some(Value::Object(object))
                            if zun_gc::with_current_heap(|heap| heap.array_len(*object).is_some())));
                    // `null.m()` is a TypeError at the call, as in node; a null receiver has
                    // no header to dispatch on.
                    if matches!(receiver, Some(Value::Null | Value::Void)) {
                        let shown = if matches!(receiver, Some(Value::Null)) {
                            "null"
                        } else {
                            "undefined"
                        };
                        let message = format!(
                            "TypeError: Cannot read properties of {shown} (reading '{}')",
                            self.module.strings.get(static_method.name)
                        );
                        // The arguments are still on the stack here; the handler
                        // resumes on its recorded depth, which `throw_native!`
                        // restores, so they are not popped first.
                        throw_native!(self, body, stack, pc, next - size, message);
                    }
                    let target = if primitive_receiver {
                        token.rid()
                    } else {
                        let type_rid = stack
                            .get(base)
                            .ok_or(RunError::BadToken)?
                            .as_object()
                            .typedef_rid();
                        let Some(target) = self.types.resolve_virtual(type_rid, token.rid()) else {
                            // The method runs on an object of another kind
                            // (`C.prototype.m.call({})`): its own calls on `this`
                            // are by name. A rare path, which keeps the `Vec`.
                            let args = stack.split_off(base);
                            let name = self.module.strings.get(static_method.name).to_string();
                            let mut call = vec![args[0].clone(), Value::Str(name.into())];
                            call.extend(args.into_iter().skip(1));
                            match self.call_managed_collection("dynamicCall6", &call) {
                                Ok(value) => {
                                    let value = match value {
                                        Value::Any(any) => zun_gc::with_current_heap(|h| {
                                            Value::unbox_any(any, h)
                                        })
                                        .unwrap_or(Value::Void),
                                        other => other,
                                    };
                                    push(stack, value);
                                    continue;
                                }
                                Err(RunError::Thrown(exception)) => {
                                    if self.route_exception(&body, stack, pc, next - size, &exception) {
                                        continue;
                                    }
                                    return Err(RunError::Thrown(exception));
                                }
                                Err(error) => return Err(error),
                            }
                        };
                        target
                    };
                    // As in the `Call` arm: the caller link covers
                    // `stack[..base]` only, disjoint from the argument slice,
                    // because a relocation pass de-duplicates per link and two
                    // links over overlapping slices would relocate twice.
                    let native = {
                        let (below, args) = stack.split_at_mut(base);
                        let link = RootLink {
                            stack: std::ptr::from_mut(below),
                            locals: std::ptr::from_mut(locals.as_mut_slice()),
                            parent,
                            marks: Default::default(),
                        };
                        self.dispatch_native(target, args, Some(&link))
                    };
                    let outcome = match native {
                        Some(result) => {
                            stack.truncate(base);
                            self.outcome_of(result)
                        }
                        None => {
                            let args = stack.split_off(base);
                            let link = RootLink {
                                stack: std::ptr::from_mut(stack.as_mut_slice()),
                                locals: std::ptr::from_mut(locals.as_mut_slice()),
                                parent,
                                marks: Default::default(),
                            };
                            let result = self.call(target, args, Some(&link));
                            self.outcome_of(result)
                        }
                    };
                    let result = match outcome {
                        ExecutionOutcome::Complete(value) => value,
                        ExecutionOutcome::Thrown(exception) => {
                            if self.route_exception(&body, stack, pc, next - size, &exception) {
                                continue;
                            }
                            return Err(RunError::Thrown(exception));
                        }
                        ExecutionOutcome::Fault(error) => return Err(error),
                        ExecutionOutcome::Suspended(frame) => {
                            return Err(self.propagate_suspended(
                                frame,
                                ExecutionFrame::snapshot(method_rid, *pc, stack, locals),
                            ));
                        }
                    };
                    push(stack, result);
                }
                Opcode::CallVirtRest => {
                    match self.op_call_virt_rest(
                        stack, pc, locals, &body, instr, next, size, method_rid, parent,
                    )? {
                        ArmFlow::Next => {}
                        ArmFlow::Continue => continue,
                    }
                }
                Opcode::CallVirtRestArray | Opcode::CallVirtRestArrayFixed => {
                    let (token, fixed_count) = if instr.opcode == Opcode::CallVirtRestArray {
                        (operand_token(&instr.operand), 0)
                    } else {
                        let (token, count) = operand_token_imm32(&instr.operand);
                        if count < 0 {
                            return Err(RunError::BadToken);
                        }
                        (token, count as usize)
                    };
                    if token.table() != Some(TableKind::MethodDef) {
                        return Err(RunError::BadToken);
                    }
                    let static_method = self
                        .module
                        .tables
                        .method_defs
                        .get(token.rid() as usize - 1)
                        .ok_or(RunError::BadToken)?;
                    let static_body = read_body(&self.module.code, static_method.body_offset)
                        .map_err(|e| RunError::Malformed(e.to_string()))?;
                    if static_body.param_count != fixed_count as u16 + 2 {
                        return Err(RunError::BadToken);
                    }
                    let mut values = pop_n(stack, fixed_count + 2)?;
                    let rest_array = values.pop().ok_or(RunError::BadToken)?.as_object();
                    let receiver = values.first().ok_or(RunError::BadToken)?;
                    let primitive_receiver = matches!(receiver, Value::Str(_) | Value::Float(_, _))
                        || matches!(receiver, Value::Object(object)
                            if zun_gc::with_current_heap(|heap| heap.array_len(*object).is_some()));
                    // `null.m(...rest)` is a TypeError at the call, exactly as
                    // the fixed-arity `CallVirt` arm above already answers it:
                    // a null receiver has no header to dispatch on, and
                    // `as_object` below aborted the engine on one.
                    if matches!(receiver, Value::Null | Value::Void) {
                        let name = self.module.strings.get(static_method.name).to_owned();
                        let message = format!(
                            "TypeError: {}",
                            proto_methods::member_access_message(receiver, &name, false)
                        );
                        throw_native!(self, body, stack, pc, next - size, message);
                    }
                    let target = if primitive_receiver {
                        token.rid()
                    } else {
                        self.types
                            .resolve_virtual(receiver.as_object().typedef_rid(), token.rid())
                            .ok_or(RunError::BadToken)?
                    };
                    values.push(Value::Object(rest_array));
                    let link = RootLink {
                        stack: std::ptr::from_mut(stack.as_mut_slice()),
                        locals: std::ptr::from_mut(locals.as_mut_slice()),
                        parent,
                        marks: Default::default(),
                    };
                    let result = match self.dispatch_outcome(target, values, Some(&link)) {
                        ExecutionOutcome::Complete(value) => value,
                        ExecutionOutcome::Thrown(exception) => {
                            if self.route_exception(&body, stack, pc, next - size, &exception) {
                                continue;
                            }
                            return Err(RunError::Thrown(exception));
                        }
                        ExecutionOutcome::Fault(error) => return Err(error),
                        ExecutionOutcome::Suspended(frame) => {
                            return Err(self.propagate_suspended(
                                frame,
                                ExecutionFrame::snapshot(method_rid, *pc, stack, locals),
                            ));
                        }
                    };
                    push(stack, result);
                }
                Opcode::Await => {
                    let operand = collections::unbox_arg(&pop(stack)?)?;
                    let is_promise = matches!(&operand, Value::Object(object)
                        if zun_gc::with_current_heap(|heap| heap.promise_state(*object).is_some()));
                    let promise = if is_promise {
                        operand.as_object()
                    } else {
                        // `await 5`, or a thenable: PromiseResolve wraps it.
                        self.call_managed_collection("promiseResolveStatic", &[operand])?
                            .as_object()
                    };
                    // Awaiting a promise handles it — clear any
                    // unhandled-rejection tracking even on the synchronous
                    // already-settled fast path below.
                    self.notice_promise(promise);
                    match settled_await_value(promise) {
                        Ok(Some(value)) => push(stack, value),
                        Ok(None) => {
                            let await_pc = (*pc).saturating_sub(size);
                            let mut suspended = ExecutionFrame::new(method_rid, locals.to_vec());
                            suspended.stack = stack.to_vec();
                            suspended.stack.push(Value::Object(promise));
                            suspended.pc = await_pc;
                            suspended.suspend(promise, await_pc);
                            self.suspended = Some(suspended);
                            return Err(RunError::Suspended);
                        }
                        // A rejected await resumes through the unwinding path:
                        // route the rejection into this method's handler table
                        // (finally / catch) exactly as `throw` does, rather than
                        // escaping the body unconditionally.
                        Err(RunError::Thrown(exception)) => {
                            if self.route_exception(&body, stack, pc, next - size, &exception) {
                                continue;
                            }
                            return Err(RunError::Thrown(exception));
                        }
                        Err(error) => return Err(error),
                    }
                }
                Opcode::Yield => {
                    let value = pop(stack)?;
                    self.yielded = Some(value);
                    self.suspended = Some(ExecutionFrame::snapshot(method_rid, *pc, stack, locals));
                    return Err(RunError::Suspended);
                }
                Opcode::ImportDynamic => match self.op_import_dynamic(stack)? {
                    ArmFlow::Next => {}
                    ArmFlow::Continue => continue,
                },
                // Tier 0 has one representation of `null`, so the instruction's
                // `NullKind` operand says nothing new here: it exists for the
                // typed JIT, which must choose between a zero class handle and
                // an `any` with the `Null` tag. `undefined` is `const.undef`
                // above and stays a distinct value (`Value::Void`).
                Opcode::ConstNull => {
                    push(stack, Value::Null);
                }
            }
        }
        // Falling off the end with no `ret` returns void; ilgen always appends
        // a trailing `ret`, so this is a safety net.
        Ok(Value::Void)
    }

    /// Run a mark-sweep collection with precise roots: the object references in
    /// the current frame's stack and locals, plus every ancestor frame in the
    /// `parent` chain. Reference fields are traced via the module's type layout.
    fn collect(
        &mut self,
        stack: &mut [Value],
        locals: &mut [Value],
        parent: Option<&RootLink>,
        full: bool,
        compact: bool,
    ) -> usize {
        // This collection reports the parked side tables itself; the registration the
        // parking scope made for other collectors must not report them a second time.
        let _collecting = dyn_entry::CollectScope::enter(self);
        let mut extra_roots = Vec::new();
        // Class-static fields now live on the heap's statics object (a persistent
        // GC root), so the heap marks and rewrites them; no interpreter-side root
        // handling is needed here.
        if let Some(hook) = self.hook {
            hook.append_roots(&mut extra_roots);
        }
        // Pending `await` frames, scheduled reactions and combinator aggregates
        // are live across a collection that happens while a reaction callback or
        // a resumed frame is executing: root them here so a promise still owed a
        // reaction is not reclaimed, and rewrite them when the heap moves.
        self.append_parked_roots(&mut extra_roots);
        debug_assert!(full || !compact, "a compaction is a full collection");
        if compact && parent.is_none() {
            let hook = self.hook;
            roots::collect_and_compact_current(
                &self.types,
                stack,
                locals,
                &extra_roots,
                &mut |relocation| {
                    decorators::rewrite_decorator_fields(
                        &mut self.decorator_initializers,
                        &mut self.class_named_methods,
                        &mut self.instance_initializers,
                        &mut self.field_transforms,
                        relocation,
                    );
                    decorators::rewrite_class_tables(
                        &mut self.class_symbol_methods,
                        &mut self.class_field_defaults,
                        relocation,
                    );
                    for frame in [self.suspended.as_mut(), self.resume_frame.as_mut()]
                        .into_iter()
                        .flatten()
                    {
                        frame.rewrite_managed_references(relocation);
                    }
                    if let Some(value) = self.yielded.as_mut() {
                        value.rewrite_managed_reference(relocation);
                    }
                    self.async_state.rewrite_after_move(relocation);
                    if let Some(hook) = hook {
                        hook.rewrite_managed_roots(relocation);
                    }
                },
            )
        } else {
            // A nested frame cannot compact (see `collect_and_compact_current`), so
            // its full collection is the non-moving one. That promotes the nursery
            // survivors where they stand and leaves the nursery pinned: until it is
            // released, old objects sit at nursery addresses and every write barrier
            // answers from the record instead of from the address. The evacuation
            // below releases it at once. It finds nothing young (the full collection
            // has just promoted every survivor), so all it does is move those
            // survivors out, which the next young collection would have done anyway,
            // one whole epoch of record-path barriers later.
            let reclaimed_full = if full {
                roots::collect(&self.types, stack, locals, parent, &extra_roots)
            } else {
                0
            };
            let hook = self.hook;
            reclaimed_full + roots::collect_young_evacuating(
                &self.types,
                stack,
                locals,
                parent,
                &extra_roots,
                &mut |relocation| {
                    decorators::rewrite_decorator_fields(
                        &mut self.decorator_initializers,
                        &mut self.class_named_methods,
                        &mut self.instance_initializers,
                        &mut self.field_transforms,
                        relocation,
                    );
                    decorators::rewrite_class_tables(
                        &mut self.class_symbol_methods,
                        &mut self.class_field_defaults,
                        relocation,
                    );
                    for frame in [self.suspended.as_mut(), self.resume_frame.as_mut()]
                        .into_iter()
                        .flatten()
                    {
                        frame.rewrite_managed_references(relocation);
                    }
                    if let Some(value) = self.yielded.as_mut() {
                        value.rewrite_managed_reference(relocation);
                    }
                    self.async_state.rewrite_after_move(relocation);
                    if let Some(hook) = hook {
                        hook.rewrite_managed_roots(relocation);
                    }
                },
            )
        }
    }

    /// Handle a taken backward branch to `target`. First offers a stack-empty
    /// loop to the hook for native OSR; on success returns the resume PC with
    /// `locals` already updated. Otherwise reports the backedge to the hook.
    /// Either way the GC safepoint is polled. The caller sets `*pc` itself.
    fn loop_backedge(
        &mut self,
        method_rid: u32,
        target: usize,
        stack: &mut Vec<Value>,
        locals: &mut [Value],
        parent: Option<&RootLink>,
    ) -> Result<Option<usize>, RunError> {
        if let Some(hook) = self.hook {
            if stack.is_empty()
                && !hook.osr_loop_declined(method_rid, target)
                && !self.receiver_is_foreign(method_rid, locals.first())
            {
                // While the loop runs natively this activation is parked: offer its
                // locals, its callers and this interpreter's tables to a string
                // sweep taken by the compiled body.
                let parked_locals = std::ptr::from_mut(locals);
                let parked_chain = string_roots::ParkedChain {
                    interp: self as *const Interp<'_> as *const Interp<'static>,
                    args: &[] as *const [Value],
                    locals: parked_locals.cast_const(),
                    parent: parent.map(|link| {
                        link as *const RootLink<'_> as *const RootLink<'static>
                    }),
                    executing: true,
                };
                // SAFETY: `parked_chain` and what it points at outlive the scope;
                // the interpreter is not touched while the loop runs.
                let string_roots = unsafe {
                    zun_gc::StringRootScope::enter(
                        &parked_chain as *const _ as *mut (),
                        string_roots::append_parked_chain,
                    )
                };
                // The loop may call out (a bridged call runs a nested interpreter that
                // collects and evacuates). This activation and its callers are invisible
                // to that collection, so publish them for the interval, as `dispatch` does
                // for a hooked call; it rewrites them in place. A loop that did not run
                // leaves the locals as they are, and one that did overwrites them.
                let link = RootLink {
                    stack: &mut [],
                    locals: parked_locals,
                    parent,
                    marks: Default::default(),
                };
                // SAFETY: the chain is suspended until the loop returns.
                let native_roots = unsafe { link.park() };
                let side_tables = self.park_side_tables();
                let running = dyn_entry::RunningInterpScope::enter(self);
                let osr = hook.try_loop_osr(method_rid, target, unsafe { &mut *parked_locals }, stack);
                drop(running);
                drop(side_tables);
                drop(string_roots);
                drop(native_roots);
                if let Some(resume) = osr {
                    // `usize::MAX` is no pc: the compiled loop left by a throw (a null
                    // dereference), the locals are already written back, and the
                    // exception is pending in the hook.
                    if resume == usize::MAX {
                        if let Some(fault) = hook.take_pending_fault() {
                            return Err(fault);
                        }
                        return match hook.take_pending_exception() {
                            Some(exception) => Err(RunError::Thrown(exception)),
                            None => Err(RunError::BadToken),
                        };
                    }
                    self.poll_gc(stack, locals, parent);
                    return Ok(Some(resume));
                }
            }
            hook.on_backedge(method_rid, target);
        }
        self.poll_gc(stack, locals, parent);
        Ok(None)
    }

    /// Run the full collection the program asked for, if it did.
    #[cold]
    #[inline(never)]
    fn collect_if_requested(
        &mut self,
        stack: &mut [Value],
        locals: &mut [Value],
        parent: Option<&RootLink>,
    ) {
        if zun_gc::with_current_heap_mut(|heap| heap.take_collection_request()) {
            self.collect(stack, locals, parent, true, true);
        }
    }

    /// `array[-1]`, read or (with a `value`) written: it names a property, not
    /// an element. The key of a computed fraction is not kept.
    ///
    /// Out of line, as the other rare forms are: what the dispatch loop holds
    /// is on the native stack once per active call.
    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn negative_element(
        &mut self,
        array: zun_gc::Obj,
        index: i64,
        value: Option<Value>,
        stack: &mut Vec<Value>,
        locals: &mut [Value],
        parent: Option<&RootLink>,
        pc: &mut usize,
        body: &zun_module::MethodBody<'_>,
        next: usize,
        size: usize,
    ) -> Result<(), RunError> {
        let key = index.to_string();
        let absent = value.is_none()
            && !zun_gc::with_current_heap(|heap| heap.dynamic_has(array, &key));
        if absent || index == zun_core::NOT_AN_INDEX {
            push(stack, value.unwrap_or(Value::Void));
            return Ok(());
        }
        push(stack, Value::Object(array));
        push(stack, Value::Str(key.into()));
        let store = value.is_some();
        stack.extend(value);
        let link = RootLink {
            stack: std::ptr::from_mut(stack.as_mut_slice()),
            locals: std::ptr::from_mut(locals),
            parent,
            marks: Default::default(),
        };
        let _published = self.publish_native_link(&link);
        if store {
            self.op_store_dynamic_value(stack, pc, body, next, size)?;
        } else {
            self.op_load_dynamic_value(stack, pc, body, next, size)?;
        }
        Ok(())
    }

    /// Poll the adaptive GC budget at an interpreter safepoint.
    ///
    /// Backedges and allocation sites are both safe because the current frame
    /// and its caller chain are fully materialized for precise root scanning.
    fn poll_gc(&mut self, stack: &mut [Value], locals: &mut [Value], parent: Option<&RootLink>) {
        // The string table is swept on its own trigger (bytes interned since the
        // last sweep), independent of the object budget below.
        if zun_gc::with_current_heap(|heap| heap.string_sweep_wanted()) {
            self.maybe_sweep_strings(stack, locals, parent);
        }
        // The budget and the choice of collection both come from the heap,
        // which counts every managed allocation and owns the one policy both
        // tiers follow (`zun_gc::alloc_policy`). Counting `newobj` here instead
        // meant that a program allocating only dynamic objects, arrays, strings
        // or promises never reached the budget and so never collected at all;
        // deciding the kind here instead meant the same program had different
        // pause behaviour depending on which tier allocated.
        if !zun_gc::with_current_heap(|heap| heap.collection_due()) {
            return;
        }
        let reclaimed = match zun_gc::with_current_heap_mut(|heap| heap.next_collection()) {
            zun_gc::SafepointCollection::Young => self.collect(stack, locals, parent, false, false),
            zun_gc::SafepointCollection::Compacting => {
                self.collect(stack, locals, parent, true, true)
            }
            zun_gc::SafepointCollection::Full => {
                // The backstop: collect the whole heap without moving it, and
                // copy the live set only if the storage that freed pays for the
                // copy. A nested frame cannot compact at all (see
                // `collect_and_compact_current`), so there it never does.
                let reclaimed = self.collect(stack, locals, parent, true, false);
                let compacted = parent.is_none()
                    && zun_gc::with_current_heap(|heap| heap.compaction_warranted());
                let moved = if compacted {
                    self.collect(stack, locals, parent, true, true)
                } else {
                    0
                };
                zun_gc::with_current_heap_mut(|heap| heap.note_backstop_collection(compacted));
                reclaimed + moved
            }
        };
        zun_gc::with_current_heap_mut(|heap| heap.note_collection_outcome(reclaimed));
    }
}

#[cfg(test)]
mod method_tests;

/// The `Object.prototype` methods a plain object inherits, in the order the
/// receiver-bound stand-in encodes them (mode 100 upwards). One list, shared by
/// the member read in `dyn_member` and the direct call in `dynamic_call`, so
/// the two cannot drift apart.
pub(crate) const OBJECT_PROTO_METHODS: [&str; 10] = [
    "toString",
    "toLocaleString",
    "valueOf",
    "hasOwnProperty",
    "isPrototypeOf",
    "propertyIsEnumerable",
    "__defineGetter__",
    "__defineSetter__",
    "__lookupGetter__",
    "__lookupSetter__",
];

/// The stand-in mode for an `Object.prototype` method name.
pub(crate) fn object_proto_mode(name: &str) -> Option<f64> {
    OBJECT_PROTO_METHODS
        .iter()
        .position(|candidate| *candidate == name)
        .map(|index| 100.0 + index as f64)
}

/// Resolve the expando property bag of a function object, creating it on
/// first use. Bags are dynamic objects rooted in the statics object under a
/// hidden `__fnbag:<method>:<env>` key, so `fn['x'] = v` on a function value
/// behaves like a property write on a JS function object.
pub(crate) fn function_expando_bag(handle: zun_core::FunctionHandle) -> zun_gc::Obj {
    // The key identifies the captured environment by its identity hash, never
    // by its address. A collection reuses an address once its object dies and
    // changes it when it evacuates the object, so an address-keyed bag would
    // both alias a dead closure's properties onto a new closure and lose the
    // bag whenever the environment moved. Identity hashes are per-object,
    // monotonic, and survive a move.
    let key = format!("__fnbag:{}", function_identity_key(handle));
    zun_gc::with_current_heap_mut(|heap| {
        let statics = heap.statics_object();
        if let Some(any) = heap.dynamic_get(statics, &key) {
            if let Some(Value::Object(obj)) = Value::unbox_any(any, heap) {
                return obj;
            }
        }
        let bag = heap.alloc_dynamic();
        if let Some(any) = Value::Object(bag).box_any(heap) {
            heap.dynamic_set(statics, key, any);
        }
        bag
    })
}

/// The part of a hidden statics-object key that names one function object:
/// its method, whether it is bound, and its captured environment.
fn function_identity_key(handle: zun_core::FunctionHandle) -> String {
    let environment = handle
        .environment()
        .map(|address| unsafe { zun_gc::Obj::from_addr(address as *mut u64) }.identity_hash())
        .unwrap_or(0);
    format!(
        "{}:{}:{}",
        handle.method_rid(),
        handle.is_bound(),
        environment
    )
}

/// The `[[Prototype]]` a script gave a function with `Object.setPrototypeOf`,
/// or `None` while it still inherits `Function.prototype`. Kept beside the
/// expando bag under a hidden `__fnproto:<function>` key, because the bag's own
/// link points at the parent's *bag* (so static lookup inherits through it) and
/// cannot name a parent function.
pub(crate) fn function_prototype_override(
    handle: zun_core::FunctionHandle,
) -> Option<zun_core::Any> {
    let key = format!("__fnproto:{}", function_identity_key(handle));
    zun_gc::with_current_heap_mut(|heap| {
        let statics = heap.statics_object();
        heap.dynamic_get(statics, &key)
            .filter(|link| link.tag() != zun_core::AnyTag::Void)
    })
}

/// Record (`Some`) or clear (`None`) a function's relinked `[[Prototype]]`;
/// see [`function_prototype_override`].
pub(crate) fn set_function_prototype_override(
    handle: zun_core::FunctionHandle,
    link: Option<zun_core::Any>,
) {
    let key = format!("__fnproto:{}", function_identity_key(handle));
    zun_gc::with_current_heap_mut(|heap| {
        let statics = heap.statics_object();
        heap.dynamic_set(statics, key, link.unwrap_or_else(zun_core::Any::void));
    });
}

thread_local! {
    /// Whether any function's expando bag has been linked as a prototype on
    /// this thread; keeps [`function_of_linked_bag`] off the common path.
    static FUNCTION_BAG_LINKED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Remember that `bag` is the expando bag of `parent`, now serving as another
/// function's `[[Prototype]]` link, so reflection can answer the function
/// instead of leaking the bag.
pub(crate) fn record_linked_function_bag(bag: zun_gc::Obj, parent: zun_core::Any) {
    let key = format!("__bagfn:{}", bag.identity_hash());
    zun_gc::with_current_heap_mut(|heap| {
        let statics = heap.statics_object();
        heap.dynamic_set(statics, key, parent);
    });
    FUNCTION_BAG_LINKED.with(|flag| flag.set(true));
}

/// The function (as its function cell) whose expando bag `bag` is, when that
/// bag was linked as a prototype; see [`record_linked_function_bag`].
pub(crate) fn function_of_linked_bag(bag: zun_gc::Obj) -> Option<zun_core::Any> {
    if !FUNCTION_BAG_LINKED.with(std::cell::Cell::get) {
        return None;
    }
    let key = format!("__bagfn:{}", bag.identity_hash());
    zun_gc::with_current_heap_mut(|heap| {
        let statics = heap.statics_object();
        heap.dynamic_get(statics, &key)
    })
}

/// Map a function-valued receiver to its expando bag; other values pass through.
pub(crate) fn expando_receiver(value: Value) -> Value {
    // An array holds a function in a box of its own, which is not where the
    // function keeps its properties.
    let boxed = match &value {
        Value::Object(object) => Some(*object),
        Value::Any(any) => any
            .as_object()
            .filter(|address| *address != 0)
            .map(|address| unsafe { zun_gc::Obj::from_addr(address as *mut u64) }),
        _ => None,
    }
    .and_then(|object| zun_gc::with_current_heap(|heap| heap.boxed_function(object)));
    if let Some(handle) = boxed {
        return Value::Object(function_expando_bag(handle));
    }
    match value {
        Value::Function(handle) => Value::Object(function_expando_bag(handle)),
        // A function in its `any` cell is the same function.
        Value::Any(any) => {
            match zun_gc::with_current_heap(|heap| Value::unbox_any(any, heap)) {
                Some(Value::Function(handle)) => Value::Object(function_expando_bag(handle)),
                _ => Value::Any(any),
            }
        }
        other => other,
    }
}

/// The heap object a dynamic property store lands on: the object itself, or
/// the expando bag standing for a function or a class value (user-defined or
/// built-in). `None` is a primitive receiver, which has nowhere to keep an own
/// property: the caller drops the store, as sloppy-mode JS does, and must
/// never unwrap the receiver as an object.
pub(crate) fn store_receiver(value: Value) -> Option<zun_gc::Obj> {
    match expando_receiver(value) {
        Value::Object(object) => Some(object),
        Value::Any(any) => match any.as_class_descriptor() {
            Some(token) => Some(Interp::class_expando_bag(token)),
            None => any
                .as_object()
                .filter(|address| *address != 0)
                .map(|address| unsafe { zun_gc::Obj::from_addr(address as *mut u64) }),
        },
        _ => None,
    }
}

impl Interp<'_> {
    /// The function value of the `Object.prototype` method `name`, whatever
    /// inherits it: the one function, which takes its receiver from the call.
    pub(crate) fn object_proto_method_value(&self, name: &str) -> Option<Value> {
        object_proto_mode(name)?;
        crate::intrinsic_meta::prototype_methods_of("Object")
            .into_iter()
            .find(|(_, method)| *method == name)
            .map(|(kind, _)| Value::Function(zun_core::FunctionHandle::new_builtin_method(kind)))
    }
}
#[cfg(test)]
mod string_sweep_tests;

#[cfg(test)]
mod add_any_tests;