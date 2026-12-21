use super::state::{AsyncState, ExecutionFrame, ExecutionOutcome, Microstep};
use super::{CallHook, Interp, Output, RunError, Value};
use zun_il::{decode_one, Opcode};
use zun_module::{read_body, Module};

/// Result of one poll of a persistent Tier 0 execution session.
#[derive(Debug)]
pub enum ResumeResult {
    Complete(Value),
    Yielded(Value),
    Suspended,
}

/// Result of advancing a synchronous generator.
#[derive(Debug)]
pub enum GeneratorResult {
    /// The generator produced one value and can be resumed.
    Yielded(Value),
    /// The generator returned and cannot produce more values.
    Complete(Value),
}

/// Iterator-shaped result returned by a generator `next()` operation.
///
/// Keeping the terminal return value alongside `done` is important for the
/// JavaScript iterator contract: the value yielded before completion and the
/// value returned by the generator are distinct observations.
#[derive(Clone, Debug)]
pub struct GeneratorIteratorResult {
    pub value: Value,
    pub done: bool,
}

/// Owned Tier 0 generator state. Host callbacks are supplied only for the
/// duration of `resume`, so no borrowed execution context is retained.
#[derive(Debug)]
pub struct OwnedGeneratorSession<'a> {
    module: &'a Module,
    heap: zun_gc::Heap,
    types: zun_types::TypeSystem,
    method_rid: u32,
    args: Option<Vec<Value>>,
    pending: Option<ExecutionFrame>,
}

impl<'a> OwnedGeneratorSession<'a> {
    pub fn new(module: &'a Module, method_rid: u32, args: Vec<Value>) -> Result<Self, RunError> {
        let types = zun_types::TypeSystem::from_module(module).map_err(|_| RunError::BadToken)?;
        Ok(Self {
            module,
            heap: zun_gc::Heap::new(),
            types,
            method_rid,
            args: Some(args),
            pending: None,
        })
    }

    pub fn resume(
        &mut self,
        output: &mut dyn Output,
        hook: Option<&dyn CallHook>,
        loader: Option<&zun_loader::ModuleLoader>,
    ) -> Result<ResumeResult, RunError> {
        let _scope = unsafe { zun_gc::HeapScope::enter(&mut self.heap as *mut _) };
        let mut interp = Interp {
            module: self.module,
            output,
            hook,
            loader,
            eval_host: None,
            eval_cache: std::collections::HashMap::new(),
            global_code: Default::default(),
            types: self.types.clone(),
            suspended: None,
            resume_frame: None,
            yielded: None,
            class_symbol_methods: std::collections::HashMap::new(),
            class_named_methods: std::collections::HashMap::new(),
            class_field_defaults: std::collections::HashMap::new(),
            decorator_initializers: Vec::new(),
            instance_initializers: Vec::new(),
            field_transforms: Vec::new(),
            active_frame: None,
            call_stack: Vec::new(),
            async_state: AsyncState::default(),
            type_rid_by_name: std::cell::OnceCell::new(),
        source_index: std::cell::OnceCell::new(),
        member_owners: std::cell::OnceCell::new(),
        constructing_at: None,
        replaced_methods: std::collections::HashSet::new(),
            function_rid_by_name: std::cell::OnceCell::new(),
            instance_method_index: std::cell::RefCell::new(std::collections::HashMap::new()),
            instance_field_index: std::cell::RefCell::new(std::collections::HashMap::new()),
            prototype_keys: std::cell::RefCell::new(std::collections::HashMap::new()),
            prepared: Default::default(),
            fast_indirect: crate::prepared::fast_indirect_default(),
            native_link: None,
        };
        let outcome = if let Some(frame) = self.pending.take() {
            interp.resume_suspended(frame)
        } else {
            interp.dispatch_outcome(self.method_rid, self.args.take().unwrap_or_default(), None)
        };
        match outcome {
            ExecutionOutcome::Complete(value) => {
                interp.deliver_finalization_callbacks()?;
                Ok(ResumeResult::Complete(value))
            }
            ExecutionOutcome::Suspended(frame) => {
                self.pending = Some(frame);
                if let Some(value) = interp.yielded.take() {
                    Ok(ResumeResult::Yielded(value))
                } else {
                    Ok(ResumeResult::Suspended)
                }
            }
            ExecutionOutcome::Thrown(value) => Err(RunError::Thrown(value)),
            ExecutionOutcome::Fault(error) => Err(interp.annotate_error(error)),
        }
    }

    pub fn heap_mut(&mut self) -> &mut zun_gc::Heap {
        &mut self.heap
    }

    /// Compact the owned generator heap between resume steps.
    ///
    /// This is an explicit maintenance operation. It is safe to use only
    /// while the session is not executing a resume step.
    pub fn compact_pending_frames(&mut self) -> Option<zun_gc::CompactionResult> {
        let mut frame = self.pending.take()?;
        let mut roots = Vec::new();
        frame.append_managed_roots(&mut roots);
        let types = self.types.clone();
        let mut rewrite = |relocation: &zun_gc::RelocationMap| {
            frame.rewrite_managed_references(relocation);
        };
        let result = unsafe {
            self.heap.compact_with_relocation(
                &mut roots,
                &|type_rid| types.reference_slots(type_rid),
                &mut rewrite,
            )
        };
        self.pending = Some(frame);
        Some(result)
    }

    /// Collect unreachable objects and compact the owned generator heap
    /// between iterator steps.
    pub fn collect_and_compact_pending_frames(
        &mut self,
    ) -> Option<zun_gc::CollectionCompactionResult> {
        let mut frame = self.pending.take()?;
        let mut roots = Vec::new();
        frame.append_managed_roots(&mut roots);
        let types = self.types.clone();
        let mut rewrite = |relocation: &zun_gc::RelocationMap| {
            frame.rewrite_managed_references(relocation);
        };
        let result = unsafe {
            self.heap.collect_and_compact_with_relocation(
                &mut roots,
                &|type_rid| types.reference_slots(type_rid),
                &mut rewrite,
            )
        };
        self.pending = Some(frame);
        Some(result)
    }
}

/// Persistent interpreter boundary for async executions.
///
/// The heap and suspended frame outlive an individual poll, matching the
/// stackless continuation model described by the async runtime design.
pub struct ResumableSession<'a> {
    heap: zun_gc::Heap,
    interp: Interp<'a>,
    method_rid: u32,
    args: Option<Vec<Value>>,
    /// Whether the entry method has been dispatched once. After that, a poll
    /// resumes a woken `await` continuation from the scheduler (or a yielded
    /// frame via `pending`) rather than starting the body again.
    started: bool,
    /// Transport for a yield-style suspension (frame left `Runnable`). `await`
    /// suspensions are parked on the interpreter's scheduler instead.
    pending: Option<ExecutionFrame>,
}

/// Tier 0 generator boundary with an iterator-shaped next operation.
pub struct GeneratorSession<'a> {
    owned: OwnedGeneratorSession<'a>,
    done: bool,
    current: Option<Value>,
    completion: Option<Value>,
}

impl core::fmt::Debug for GeneratorSession<'_> {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("GeneratorSession")
            .field("method_rid", &self.owned.method_rid)
            .field("suspended", &self.owned.pending.is_some())
            .field("done", &self.done)
            .finish()
    }
}

impl<'a> GeneratorSession<'a> {
    /// Create a generator session for a checked generator method.
    pub fn new(
        module: &'a Module,
        method_rid: u32,
        args: Vec<Value>,
        _output: &mut dyn Output,
    ) -> Result<Self, RunError> {
        Self::new_with_context(module, method_rid, args, _output, None, None)
    }

    /// Create a generator while preserving the host/JIT context used by its
    /// body.  A generator is resumed by a different call to `next`, but its
    /// native hook and module loader are part of the state-machine boundary,
    /// not per-poll state.
    pub fn new_with_context(
        module: &'a Module,
        method_rid: u32,
        args: Vec<Value>,
        _output: &mut dyn Output,
        _hook: Option<&dyn CallHook>,
        _loader: Option<&zun_loader::ModuleLoader>,
    ) -> Result<Self, RunError> {
        let method = module
            .tables
            .method_defs
            .get(method_rid as usize - 1)
            .ok_or(RunError::BadToken)?;
        let body = read_body(&module.code, method.body_offset)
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
            return Err(RunError::Malformed(
                "generator session requires a method containing yield".into(),
            ));
        }
        Ok(Self {
            owned: OwnedGeneratorSession::new(module, method_rid, args)?,
            done: false,
            current: None,
            completion: None,
        })
    }

    /// Advance the generator once.
    #[allow(clippy::should_implement_trait)] // generator step, deliberately not Iterator::next
    pub fn next(&mut self) -> Result<GeneratorResult, RunError> {
        if self.done {
            return Ok(GeneratorResult::Complete(
                self.completion
                    .clone()
                    .expect("completed generator stores its result"),
            ));
        }
        let mut output = super::CaptureOutput::default();
        match self.owned.resume(&mut output, None, None)? {
            ResumeResult::Yielded(value) => {
                self.current = Some(value.clone());
                Ok(GeneratorResult::Yielded(value))
            }
            ResumeResult::Complete(value) => {
                self.done = true;
                self.current = None;
                self.completion = Some(value.clone());
                Ok(GeneratorResult::Complete(value))
            }
            ResumeResult::Suspended => Err(RunError::Malformed(
                "generator suspended without yielding a value".into(),
            )),
        }
    }

    /// Advance the generator using the source-level iterator result shape.
    pub fn next_result(&mut self) -> Result<GeneratorIteratorResult, RunError> {
        match self.next()? {
            GeneratorResult::Yielded(value) => Ok(GeneratorIteratorResult { value, done: false }),
            GeneratorResult::Complete(value) => Ok(GeneratorIteratorResult { value, done: true }),
        }
    }

    /// Advance through the owned state-machine path. Host context is borrowed
    /// only for this resume and is never retained by the generator state.
    pub fn next_with_context(
        &mut self,
        output: &mut dyn Output,
        hook: Option<&dyn CallHook>,
        loader: Option<&zun_loader::ModuleLoader>,
    ) -> Result<GeneratorResult, RunError> {
        if self.done {
            return Ok(GeneratorResult::Complete(
                self.completion
                    .clone()
                    .expect("completed generator stores its result"),
            ));
        }
        match self.owned.resume(output, hook, loader)? {
            ResumeResult::Yielded(value) => {
                self.current = Some(value.clone());
                Ok(GeneratorResult::Yielded(value))
            }
            ResumeResult::Complete(value) => {
                self.done = true;
                self.current = None;
                self.completion = Some(value.clone());
                Ok(GeneratorResult::Complete(value))
            }
            ResumeResult::Suspended => Err(RunError::Malformed(
                "generator suspended without yielding a value".into(),
            )),
        }
    }

    pub fn next_result_with_context(
        &mut self,
        output: &mut dyn Output,
        hook: Option<&dyn CallHook>,
        loader: Option<&zun_loader::ModuleLoader>,
    ) -> Result<GeneratorIteratorResult, RunError> {
        match self.next_with_context(output, hook, loader)? {
            GeneratorResult::Yielded(value) => Ok(GeneratorIteratorResult { value, done: false }),
            GeneratorResult::Complete(value) => Ok(GeneratorIteratorResult { value, done: true }),
        }
    }

    /// Access the generator heap for host integration.
    pub fn heap_mut(&mut self) -> &mut zun_gc::Heap {
        self.owned.heap_mut()
    }

    /// Compact the generator's owned heap between iterator steps.
    pub fn compact_pending_frames(&mut self) -> Option<zun_gc::CompactionResult> {
        self.owned.compact_pending_frames()
    }

    /// Collect unreachable objects and compact between iterator steps.
    pub fn collect_and_compact_pending_frames(
        &mut self,
    ) -> Option<zun_gc::CollectionCompactionResult> {
        self.owned.collect_and_compact_pending_frames()
    }

    /// Return the value produced by the most recent successful `next` call.
    /// The value is cleared once the generator completes, matching the
    /// iterator contract described by the runtime design.
    pub fn current(&self) -> Option<&Value> {
        self.current.as_ref()
    }

    /// Report whether the generator has reached its terminal result.
    pub fn is_done(&self) -> bool {
        self.done
    }
}

impl Iterator for GeneratorSession<'_> {
    type Item = Value;

    fn next(&mut self) -> Option<Self::Item> {
        match GeneratorSession::next(self).ok()? {
            GeneratorResult::Yielded(value) => Some(value),
            GeneratorResult::Complete(_) => None,
        }
    }
}

impl core::fmt::Debug for ResumableSession<'_> {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("ResumableSession")
            .field("method_rid", &self.method_rid)
            .field("has_arguments", &self.args.is_some())
            .field("suspended", &self.pending.is_some())
            .finish()
    }
}

impl<'a> ResumableSession<'a> {
    pub fn new(
        module: &'a Module,
        method_rid: u32,
        args: Vec<Value>,
        output: &'a mut dyn Output,
        hook: Option<&'a dyn CallHook>,
        loader: Option<&'a zun_loader::ModuleLoader>,
    ) -> Result<Self, RunError> {
        let types = zun_types::TypeSystem::from_module(module).map_err(|_| RunError::BadToken)?;
        Ok(Self {
            heap: zun_gc::Heap::new(),
            interp: Interp {
                module,
                output,
                hook,
                loader,
                eval_host: None,
                eval_cache: std::collections::HashMap::new(),
                global_code: Default::default(),
                types,
                suspended: None,
                resume_frame: None,
                yielded: None,
                class_symbol_methods: std::collections::HashMap::new(),
                class_named_methods: std::collections::HashMap::new(),
                class_field_defaults: std::collections::HashMap::new(),
                decorator_initializers: Vec::new(),
                instance_initializers: Vec::new(),
                field_transforms: Vec::new(),
                active_frame: None,
                call_stack: Vec::new(),
                async_state: AsyncState::default(),
                type_rid_by_name: std::cell::OnceCell::new(),
        source_index: std::cell::OnceCell::new(),
        member_owners: std::cell::OnceCell::new(),
        constructing_at: None,
        replaced_methods: std::collections::HashSet::new(),
                function_rid_by_name: std::cell::OnceCell::new(),
                instance_method_index: std::cell::RefCell::new(std::collections::HashMap::new()),
                instance_field_index: std::cell::RefCell::new(std::collections::HashMap::new()),
                prototype_keys: std::cell::RefCell::new(std::collections::HashMap::new()),
                prepared: Default::default(),
                fast_indirect: crate::prepared::fast_indirect_default(),
                native_link: None,
            },
            method_rid,
            args: Some(args),
            started: false,
            pending: None,
        })
    }

    pub fn poll(&mut self) -> Result<ResumeResult, RunError> {
        let _scope = unsafe { zun_gc::HeapScope::enter(&mut self.heap as *mut _) };
        let outcome = if let Some(frame) = self.pending.take() {
            // A yield-style suspension resumes directly.
            self.interp.resume_suspended(frame)
        } else if !self.started {
            self.started = true;
            self.interp.dispatch_outcome(
                self.method_rid,
                self.args.take().unwrap_or_default(),
                None,
            )
        } else {
            // Drive the scheduler: run queued reactions (as microtasks) and
            // resume woken `await` continuations. A promise the host settled on
            // the heap is picked up by the reconcile pass inside `next_microstep`.
            // If nothing is runnable yet, the session stays suspended.
            loop {
                match self.interp.next_microstep()? {
                    Microstep::RanReaction => continue,
                    Microstep::Frame(frame) => break self.interp.resume_suspended(frame),
                    Microstep::Idle => {
                        // Microtasks are idle: fire the earliest-due timer to
                        // make progress on the unified loop. Only when no timer
                        // remains either does this poll stay suspended.
                        if self.interp.fire_one_timer()? {
                            continue;
                        }
                        return Ok(ResumeResult::Suspended);
                    }
                }
            }
        };
        match outcome {
            ExecutionOutcome::Complete(value) => {
                // Flush reactions and timers queued by the completed body before
                // reporting completion, matching the turn-drain of a plain
                // `run()` (the full unified loop).
                self.interp.run_event_loop()?;
                self.interp.deliver_finalization_callbacks()?;
                Ok(ResumeResult::Complete(value))
            }
            ExecutionOutcome::Suspended(frame) => {
                if let Some(value) = self.interp.yielded.take() {
                    // A yield: keep the frame on the direct-resume transport.
                    self.pending = Some(frame);
                    Ok(ResumeResult::Yielded(value))
                } else {
                    // An `await` on a pending promise: park on the scheduler.
                    self.interp.park_suspended(frame)?;
                    Ok(ResumeResult::Suspended)
                }
            }
            ExecutionOutcome::Thrown(value) => Err(RunError::Thrown(value)),
            ExecutionOutcome::Fault(error) => Err(error),
        }
    }

    pub fn heap_mut(&mut self) -> &mut zun_gc::Heap {
        &mut self.heap
    }

    /// Collect unreachable objects and compact the owned async frame(s) between
    /// poll steps. The parked `await` frames (root owner) and any yield-style
    /// `pending` frame are rooted and rewritten together.
    pub fn collect_and_compact_pending_frame(
        &mut self,
    ) -> Option<zun_gc::CollectionCompactionResult> {
        let mut roots = Vec::new();
        self.interp.append_parked_roots(&mut roots);
        if let Some(frame) = self.pending.as_ref() {
            frame.append_managed_roots(&mut roots);
        }
        if roots.is_empty() {
            return None;
        }
        let types = self.interp.types.clone();
        let interp = &mut self.interp;
        let pending = &mut self.pending;
        let mut rewrite = |relocation: &zun_gc::RelocationMap| {
            interp.rewrite_parked_frames(relocation);
            if let Some(frame) = pending.as_mut() {
                frame.rewrite_managed_references(relocation);
            }
        };
        let result = unsafe {
            self.heap.collect_and_compact_with_relocation(
                &mut roots,
                &|type_rid| types.reference_slots(type_rid),
                &mut rewrite,
            )
        };
        Some(result)
    }

    pub fn awaited_promise(&self) -> Option<zun_gc::Obj> {
        self.interp.parked_awaited_promise().or_else(|| {
            self.pending.as_ref().and_then(|frame| match frame.state {
                super::state::FrameState::Suspended { promise, .. } => Some(promise),
                super::state::FrameState::Runnable => None,
            })
        })
    }
}

pub(super) fn run_method_with(
    module: &Module,
    method_rid: u32,
    args: Vec<Value>,
    output: &mut dyn Output,
    hook: Option<&dyn CallHook>,
    loader: Option<&zun_loader::ModuleLoader>,
    eval_host: Option<&dyn super::EvalHost>,
) -> Result<Value, RunError> {
    let mut heap = zun_gc::Heap::new();
    let _scope = unsafe { zun_gc::HeapScope::enter(&mut heap as *mut _) };
    // SAFETY: the scope lives for this whole run, which is what `eval_host`
    // borrows against, and its `Drop` clears the publication.
    let _eval_scope = unsafe { super::dyn_entry::EvalHostScope::enter(eval_host) };
    let types = zun_types::TypeSystem::from_module(module).map_err(|_| RunError::BadToken)?;
    let mut interp = Interp {
        module,
        output,
        hook,
        loader,
        eval_host,
        eval_cache: std::collections::HashMap::new(),
        global_code: Default::default(),
        types,
        suspended: None,
        resume_frame: None,
        yielded: None,
        class_symbol_methods: std::collections::HashMap::new(),
        class_named_methods: std::collections::HashMap::new(),
        class_field_defaults: std::collections::HashMap::new(),
        decorator_initializers: Vec::new(),
        instance_initializers: Vec::new(),
        field_transforms: Vec::new(),
        active_frame: None,
        call_stack: Vec::new(),
        async_state: AsyncState::default(),
        type_rid_by_name: std::cell::OnceCell::new(),
        source_index: std::cell::OnceCell::new(),
        member_owners: std::cell::OnceCell::new(),
        constructing_at: None,
        replaced_methods: std::collections::HashSet::new(),
        function_rid_by_name: std::cell::OnceCell::new(),
        instance_method_index: std::cell::RefCell::new(std::collections::HashMap::new()),
        instance_field_index: std::cell::RefCell::new(std::collections::HashMap::new()),
        prototype_keys: std::cell::RefCell::new(std::collections::HashMap::new()),
        prepared: Default::default(),
        fast_indirect: crate::prepared::fast_indirect_default(),
        native_link: None,
    };
    // Run the module initializer once before the entry point (PLAN §3.1, doc 02
    // area 10): it seeds the realm global on this same heap so `globalThis.Map`
    // holds its class descriptor before `main` runs. It runs only when invoking
    // the entry point itself, not for arbitrary host method calls, and an error
    // it raises is surfaced like any other startup error.
    if let (Some(init), Some(entry)) = (module.module_initializer, module.entry_point) {
        if entry.rid() == method_rid && init.rid() != method_rid {
            if let Err(error) = interp.call(init.rid(), Vec::new(), None) {
                return Err(interp.annotate_error(error));
            }
        }
    }
    // The entry point may contain a top-level `await` on a pending promise, or
    // schedule `then`/combinator reactions: run it, then drain the scheduler to
    // empty (the turn-drain) so reactions queued by reactions run too.
    let first = interp.call(method_rid, args, None);
    let outcome = match first {
        Err(RunError::Suspended) => interp
            .suspended
            .take()
            .map(ExecutionOutcome::Suspended)
            .unwrap_or_else(|| {
                ExecutionOutcome::Fault(RunError::Malformed(
                    "suspended execution did not provide a frame".into(),
                ))
            }),
        other => ExecutionOutcome::from_result(other),
    };
    let result = match interp.drive_to_completion(outcome) {
        Ok(value) => value,
        Err(error) => return Err(interp.describe_uncaught(error)),
    };
    if let Err(error) = interp.deliver_finalization_callbacks() {
        return Err(interp.annotate_error(error));
    }
    Ok(result)
}

/// Construct an instance of a user class defined in `module` on the **current**
/// heap, mirroring [`run_method_with`] but invoking the class-construction twin
/// of `NewObj` instead of a method body.
///
/// Unlike [`run_method_with`], this does **not** install a fresh heap: the caller
/// must have a current heap installed, because the constructed instance lives on
/// it and is read back by the caller (the dynamic-namespace snapshot path).
///
/// The defining module's initializer is run first (on this same interpreter and
/// heap), so the class's field defaults, field transforms, and instance
/// initializers registered by it are present. That lets a caller supply fewer
/// args than the field count — trailing fields take their recorded defaults — and
/// makes decorator-driven instance hooks fire, matching normal entry-point
/// construction.
pub(crate) fn construct_class_loaded(
    scope: &zun_loader::ModuleScope,
    loader: &zun_loader::ModuleLoader,
    type_rid: u32,
    args: Vec<Value>,
    output: &mut dyn Output,
) -> Result<Value, RunError> {
    let module = scope.module();
    let types = zun_types::TypeSystem::from_module(module).map_err(|_| RunError::BadToken)?;
    let mut interp = Interp {
        module,
        output,
        hook: None,
        loader: Some(loader),
        eval_host: None,
        eval_cache: std::collections::HashMap::new(),
        global_code: Default::default(),
        types,
        suspended: None,
        resume_frame: None,
        yielded: None,
        class_symbol_methods: std::collections::HashMap::new(),
        class_named_methods: std::collections::HashMap::new(),
        class_field_defaults: std::collections::HashMap::new(),
        decorator_initializers: Vec::new(),
        instance_initializers: Vec::new(),
        field_transforms: Vec::new(),
        active_frame: None,
        call_stack: Vec::new(),
        async_state: AsyncState::default(),
        type_rid_by_name: std::cell::OnceCell::new(),
        source_index: std::cell::OnceCell::new(),
        member_owners: std::cell::OnceCell::new(),
        constructing_at: None,
        replaced_methods: std::collections::HashSet::new(),
        function_rid_by_name: std::cell::OnceCell::new(),
        instance_method_index: std::cell::RefCell::new(std::collections::HashMap::new()),
        instance_field_index: std::cell::RefCell::new(std::collections::HashMap::new()),
        prototype_keys: std::cell::RefCell::new(std::collections::HashMap::new()),
        prepared: Default::default(),
        fast_indirect: crate::prepared::fast_indirect_default(),
        native_link: None,
    };
    // Run the defining module's initializer first so field defaults, field
    // transforms, and instance initializers are registered on this interpreter
    // before the instance is built (see `run_method_with` for the entry-point
    // equivalent). Without it, trailing-absent args have no defaults to fall back
    // on and decorator hooks never fire. The initializer runs on the current heap
    // (where the instance will live); its own side effects, such as seeding the
    // realm global, are intended.
    if let Some(init) = module.module_initializer {
        if let Err(error) = interp.call(init.rid(), Vec::new(), None) {
            return Err(interp.annotate_error(error));
        }
    }
    interp.instantiate_with_fields(type_rid | zun_natives::USER_CLASS_FLAG, args)
}

/// Run a method of a loaded module on the **current** heap, mirroring
/// [`super::run_method_loaded`] but without installing a fresh heap and without
/// running the module initializer.
///
/// This is required by the dynamic-namespace instance-method path: the receiver
/// (`this`) is a typed instance built earlier by [`construct_class_loaded`] and
/// living on the caller's current heap, so the method must execute against that
/// same heap. Installing a new heap (as [`super::run_method_loaded`] does) would
/// leave the receiver pointer dangling into a discarded heap.
pub(crate) fn run_method_loaded_on_current_heap(
    scope: &zun_loader::ModuleScope,
    loader: &zun_loader::ModuleLoader,
    method_rid: u32,
    args: Vec<Value>,
    output: &mut dyn Output,
) -> Result<Value, RunError> {
    run_method_loaded_on_current_heap_bare(scope.module(), Some(loader), method_rid, args, output)
}

/// An interpreter with no hook, eval host or suspended state, for a call made from
/// native code (the JIT bridge) on the current heap.
pub(crate) fn bare_interp<'a>(
    module: &'a Module,
    loader: Option<&'a zun_loader::ModuleLoader>,
    output: &'a mut dyn Output,
) -> Result<Interp<'a>, RunError> {
    let types = zun_types::TypeSystem::from_module(module).map_err(|_| RunError::BadToken)?;
    Ok(bare_interp_with(module, loader, output, types))
}

/// [`bare_interp`] over a type system the caller already has, so a hot cold path
/// need not rebuild one for every call.
pub(crate) fn bare_interp_with<'a>(
    module: &'a Module,
    loader: Option<&'a zun_loader::ModuleLoader>,
    output: &'a mut dyn Output,
    types: zun_types::TypeSystem,
) -> Interp<'a> {
    Interp {
        module,
        output,
        hook: None,
        loader,
        // Inherited from the run rather than `None`: a bare interpreter that
        // could not answer `new Function` made the result depend on which tier
        // reached it. See `dyn_entry::EvalHostScope`.
        eval_host: super::dyn_entry::published_eval_host(),
        eval_cache: std::collections::HashMap::new(),
        global_code: Default::default(),
        types,
        suspended: None,
        resume_frame: None,
        yielded: None,
        class_symbol_methods: std::collections::HashMap::new(),
        class_named_methods: std::collections::HashMap::new(),
        class_field_defaults: std::collections::HashMap::new(),
        decorator_initializers: Vec::new(),
        instance_initializers: Vec::new(),
        field_transforms: Vec::new(),
        active_frame: None,
        call_stack: Vec::new(),
        async_state: AsyncState::default(),
        type_rid_by_name: std::cell::OnceCell::new(),
        source_index: std::cell::OnceCell::new(),
        member_owners: std::cell::OnceCell::new(),
        constructing_at: None,
        replaced_methods: std::collections::HashSet::new(),
        function_rid_by_name: std::cell::OnceCell::new(),
        instance_method_index: std::cell::RefCell::new(std::collections::HashMap::new()),
        instance_field_index: std::cell::RefCell::new(std::collections::HashMap::new()),
        prototype_keys: std::cell::RefCell::new(std::collections::HashMap::new()),
        prepared: Default::default(),
        fast_indirect: crate::prepared::fast_indirect_default(),
        native_link: None,
    }
}

/// As [`run_method_loaded_on_current_heap`], but taking the module directly and
/// an optional loader. The JIT→interpreter bridge uses this: it holds the
/// running module but, for a single-module program, no loader (a bridged callee
/// that attempts a cross-module call then fails cleanly with `BadToken`).
pub(crate) fn run_method_loaded_on_current_heap_bare(
    module: &Module,
    loader: Option<&zun_loader::ModuleLoader>,
    method_rid: u32,
    args: Vec<Value>,
    output: &mut dyn Output,
) -> Result<Value, RunError> {
    let mut interp = bare_interp(module, loader, output)?;
    let first = interp.call(method_rid, args, None);
    let outcome = match first {
        Err(RunError::Suspended) => interp
            .suspended
            .take()
            .map(ExecutionOutcome::Suspended)
            .unwrap_or_else(|| {
                ExecutionOutcome::Fault(RunError::Malformed(
                    "suspended execution did not provide a frame".into(),
                ))
            }),
        other => ExecutionOutcome::from_result(other),
    };
    let result = match interp.drive_to_completion(outcome) {
        Ok(value) => value,
        Err(error) => return Err(interp.annotate_error(error)),
    };
    if let Err(error) = interp.deliver_finalization_callbacks() {
        return Err(interp.annotate_error(error));
    }
    Ok(result)
}

/// Run `method_rid` for a call made from compiled code (the JIT bridge) on the
/// current heap, on the interpreter that handed control to that code when one is
/// published for `module`, and on a bare one otherwise.
///
/// The real interpreter owns the scheduler, the promise table and the timer
/// source, so a microtask or timer the callee queues goes where the rest of the
/// program's do and runs when the outer run drains: this path never pumps the
/// event loop, and leaves finalization callbacks queued on the heap for the outer
/// run too. A fresh interpreter has its own empty scheduler, which is why the
/// bare path (a host that enters compiled code directly) must drain at the end
/// of the call instead.
pub(crate) fn run_method_on_running_interp(
    module: &Module,
    loader: Option<&zun_loader::ModuleLoader>,
    method_rid: u32,
    args: Vec<Value>,
    output: &mut dyn Output,
) -> Result<Value, RunError> {
    // SAFETY: see `running_interp_for`; this call is the hook call's callee.
    let running = unsafe { super::dyn_entry::running_interp_for(module) };
    // A frame queued for resumption belongs to the dispatch the interpreter is
    // parked in, and `call` would take it for this callee: answer on a bare
    // interpreter instead.
    let Some(interp) = running.filter(|interp| interp.resume_frame.is_none()) else {
        return run_method_loaded_on_current_heap_bare(module, loader, method_rid, args, output);
    };
    // The callee runs on the interpreter alone, as it does on a bare one: the hook
    // is mid-call (it holds its compiler state across the native frame that bridged
    // here) and is not re-entrant, so a loop or call inside the callee must not
    // reach it. It is put back before returning.
    let hook = interp.hook.take();
    let first = interp.call(method_rid, args, None);
    let outcome = match first {
        Err(RunError::Suspended) => interp
            .suspended
            .take()
            .map(ExecutionOutcome::Suspended)
            .unwrap_or_else(|| {
                ExecutionOutcome::Fault(RunError::Malformed(
                    "suspended execution did not provide a frame".into(),
                ))
            }),
        other => ExecutionOutcome::from_result(other),
    };
    // A suspension (an `await` that no coroutine wraps) is parked on the shared
    // scheduler and pumped until it resumes, as the bare path does on its own.
    let result = interp
        .drive_outcome(outcome, false)
        .map_err(|error| interp.annotate_error(error));
    interp.hook = hook;
    result
}

impl Interp<'_> {
    /// Deliver callbacks queued by completed GC cycles on this interpreter's
    /// heap; whether there were any. Callback invocation reuses the same
    /// interpreter and heap, so closure environments and managed arguments
    /// remain valid. Records leave the queue one at a time: the queue is what
    /// keeps the others alive while a callback runs.
    fn deliver_finalization_callbacks(&mut self) -> Result<bool, RunError> {
        let mut delivered = false;
        while let Some(record) =
            zun_gc::with_current_heap_mut(|heap| heap.finalization_take_next())
        {
            let Some(callback) = record.callback else {
                continue;
            };
            delivered = true;
            // The held value is delivered as it was registered: an `Any`
            // carrier unboxed back into a runtime value (object, string,
            // number, …), falling back to the raw `Any` if it cannot unbox.
            let held = zun_gc::with_current_heap(|heap| Value::unbox_any(record.held, heap))
                .unwrap_or(Value::Any(record.held));
            let environment = callback
                .environment()
                .map(|address| unsafe { zun_gc::Obj::from_addr(address as *mut u64) });
            let mut args = Vec::with_capacity(2);
            if let Some(environment) = environment {
                args.push(Value::Object(environment));
            }
            args.push(held);
            self.call(callback.method_rid(), args, None)?;
        }
        Ok(delivered)
    }

    /// Drive one synchronous turn to completion: run the entry's outcome, and
    /// whenever it is suspended on a pending `await`, park it and pump the
    /// scheduler (running reactions, resuming woken frames) until the entry
    /// resumes to a terminal result. On completion, drain any remaining queued
    /// reactions (the turn-drain) before returning.
    pub(super) fn drive_to_completion(
        &mut self,
        outcome: ExecutionOutcome,
    ) -> Result<Value, RunError> {
        self.drive_outcome(outcome, true)
    }

    /// [`Self::drive_to_completion`], with the final turn-drain optional. A call
    /// nested inside a running interpreter (a bridged call) passes `false`: the
    /// outer run owns the event loop and drains it when it gets control back.
    pub(super) fn drive_outcome(
        &mut self,
        mut outcome: ExecutionOutcome,
        drain: bool,
    ) -> Result<Value, RunError> {
        loop {
            match outcome {
                ExecutionOutcome::Complete(value) => {
                    if drain {
                        self.run_event_loop()?;
                    }
                    return Ok(value);
                }
                ExecutionOutcome::Thrown(_) | ExecutionOutcome::Fault(_) => {
                    let error = match outcome {
                        ExecutionOutcome::Thrown(value) => RunError::Thrown(value),
                        ExecutionOutcome::Fault(error) => error,
                        _ => unreachable!(),
                    };
                    if !drain {
                        return Err(error);
                    }
                    // A handled exception ends the script, not the program:
                    // what it had queued still runs.
                    self.handle_uncaught(error)?;
                    self.run_event_loop()?;
                    return Ok(Value::Void);
                }
                ExecutionOutcome::Suspended(frame) => {
                    // A top-level `await` on a pending promise: park it, then
                    // pump the unified loop (microtasks, then a timer macrotask
                    // when microtasks go idle) until something resumes it.
                    self.park_suspended(frame)?;
                    outcome = loop {
                        match self.next_microstep()? {
                            Microstep::RanReaction => continue,
                            Microstep::Frame(frame) => break self.resume_suspended(frame),
                            Microstep::Idle => {
                                // No microtask is runnable: fire the earliest-due
                                // timer to make progress (its callback may settle
                                // the promise the entry awaits). Only when no
                                // timer remains either is the turn a real deadlock.
                                if self.fire_one_timer()? {
                                    continue;
                                }
                                return Err(RunError::Malformed(
                                    "async turn went idle with the entry point still suspended"
                                        .into(),
                                ));
                            }
                        }
                    };
                }
            }
        }
    }

    /// The unified micro+macrotask event loop (PLAN §5.1): drain the microtask
    /// queue (Promise reactions / awaits) to empty, then fire the single
    /// earliest-due ready timer as one macrotask, then drain microtasks again,
    /// and so on until **no microtask and no pending timer remain**. A
    /// `setTimeout(cb, 0)` therefore fires only after every currently-queued
    /// microtask has run (macrotask < microtask drain). Whether a timer's delay
    /// is waited for or skipped is the output's choice (see
    /// [`Interp::fire_one_timer`]).
    pub(super) fn run_event_loop(&mut self) -> Result<(), RunError> {
        loop {
            self.drain_microtasks()?;
            if self.offer_unhandled_rejections()? || self.deliver_finalization_callbacks()? {
                continue;
            }
            if !self.fire_one_timer()? {
                // Turn end: every microtask has drained and no timer remains.
                // Any promise that rejected with no handler ever attached (by
                // now) is an unhandled rejection — report it. Checking here,
                // not at settle time, is what makes `const p =
                // Promise.reject(...); p.catch(f)` *not* unhandled (the
                // `.catch` attaches before the drain completes and notices it).
                self.report_unhandled_rejections();
                return Ok(());
            }
        }
    }

    /// The heap cell of a scheduler promise, if it still exists. The hash must
    /// be checked exactly as `bridged_pid` checks it on the forward lookup:
    /// nothing roots these addresses, and an entry for a promise that did not
    /// survive a collection is still in the map, so matching on the id alone
    /// could read a *reused* cell as a promise.
    fn promise_of_pid(&self, pid: zun_sched::PromiseId) -> Option<zun_gc::Obj> {
        let (address, hash) = self
            .async_state
            .pid_by_obj
            .iter()
            .find_map(|(&addr, &(bridged, hash))| (bridged == pid).then_some((addr, hash)))?;
        let promise = unsafe { zun_gc::Obj::from_addr(address as *mut u64) };
        (promise.identity_hash() == hash).then_some(promise)
    }

    /// `hostHooks.onUncaughtException(handler)` / `onUnhandledRejection`: keep
    /// the handler where the collector sees it, or drop it when the argument is
    /// not a function.
    pub(crate) fn set_host_hook(&mut self, name: &str, args: &[Value]) -> Result<Value, RunError> {
        let handler = args.first().and_then(crate::collections::callback_handle);
        zun_gc::with_current_heap_mut(|heap| {
            let statics = heap.statics_object();
            let key = format!("__hook:{name}");
            match handler {
                Some(handler) => {
                    heap.dynamic_set_function(statics, key, handler);
                }
                None => {
                    heap.dynamic_delete(statics, &key);
                }
            }
        });
        Ok(Value::Void)
    }

    fn host_hook(name: &str) -> Option<zun_core::FunctionHandle> {
        zun_gc::with_current_heap_mut(|heap| {
            let statics = heap.statics_object();
            heap.dynamic_get_function(statics, &format!("__hook:{name}"))
        })
    }

    /// Call a hook; whether it answered `true`. What it throws is the error the
    /// program ends with.
    fn call_host_hook(
        &mut self,
        handler: zun_core::FunctionHandle,
        args: Vec<Value>,
    ) -> Result<bool, RunError> {
        let answer = self.invoke_callback(handler, args)?;
        Ok(match answer {
            Value::Bool(handled) => handled,
            Value::Any(any) => any.as_bool() == Some(true),
            _ => false,
        })
    }

    /// Offer an exception nothing caught to the registered handler: `Ok` when
    /// it was handled, else the error again.
    pub(crate) fn handle_uncaught(&mut self, error: RunError) -> Result<(), RunError> {
        let Some(handler) = Self::host_hook("onUncaughtException") else {
            return Err(error);
        };
        let value = match &error {
            RunError::Thrown(value) => value.clone(),
            // An error the runtime raised itself, as `Name: message`.
            RunError::Native(text) => {
                let (name, message) = text.split_once(": ").unwrap_or(("Error", text));
                match self.new_error_object(name, message) {
                    Some(object) => Value::Object(object),
                    None => return Err(error),
                }
            }
            _ => return Err(error),
        };
        // The handler can collect, and the error has to survive it.
        let Value::Object(object) = value else {
            return match self.call_host_hook(handler, vec![value])? {
                true => Ok(()),
                false => Err(error),
            };
        };
        zun_gc::root!(object = object);
        if self.call_host_hook(handler, vec![Value::Object(object.get())])? {
            return Ok(());
        }
        Err(RunError::Thrown(Value::Object(object.get())))
    }

    /// Take the promises rejected without a handler, as an array that keeps
    /// them alive: once taken, nothing else may refer to them, and what is run
    /// for one can collect the others.
    fn hold_unnoticed_rejections(&mut self) -> zun_gc::Obj {
        let taken = self.async_state.promises.take_unnoticed_rejections();
        // (An allocation only collects at the safepoints of running code.)
        let promises: Vec<_> = taken.into_iter().map(|pid| self.promise_of_pid(pid)).collect();
        zun_gc::with_current_heap_mut(|heap| {
            let held = heap.alloc_array(promises.len());
            for (index, promise) in promises.into_iter().enumerate() {
                let value = promise.map_or(zun_core::Any::void(), |promise| {
                    zun_core::Any::object(promise.addr() as usize)
                });
                heap.array_set(held, index, value);
            }
            held
        })
    }

    fn held_promise(held: zun_gc::Obj, index: usize) -> Option<zun_gc::Obj> {
        let address = zun_gc::with_current_heap(|heap| heap.array_get(held, index))?.as_object()?;
        // SAFETY: an object the array holds is alive.
        Some(unsafe { zun_gc::Obj::from_addr(address as *mut u64) })
    }

    /// With a rejection handler registered, give it each promise rejected
    /// without one so far. Whether any was offered (its handler may have queued
    /// work).
    fn offer_unhandled_rejections(&mut self) -> Result<bool, RunError> {
        if !self.async_state.promises.has_unnoticed_rejections() {
            return Ok(false);
        }
        if Self::host_hook("onUnhandledRejection").is_none() {
            return Ok(false);
        }
        let waiting = self.hold_unnoticed_rejections();
        zun_gc::root!(waiting = waiting);
        let count = zun_gc::with_current_heap(|heap| heap.array_len(waiting.get())).unwrap_or(0);
        for index in 0..count {
            let reason_of = |promise| {
                let (reason, text) = zun_gc::with_current_heap(|heap| {
                    (heap.promise_reason(promise), heap.promise_error(promise))
                });
                match reason {
                    Some(reason) => Value::Any(reason),
                    None => Value::Str(text.unwrap_or_default().to_string().into()),
                }
            };
            let Some(promise) = Self::held_promise(waiting.get(), index) else {
                continue;
            };
            let message = self.dyn_to_string(&reason_of(promise)).unwrap_or_default();
            // Writing the reason out may have run code and moved everything.
            let (Some(promise), Some(handler)) = (
                Self::held_promise(waiting.get(), index),
                Self::host_hook("onUnhandledRejection"),
            ) else {
                continue;
            };
            let reason = reason_of(promise);
            match self.call_host_hook(handler, vec![reason, Value::Object(promise)]) {
                Ok(true) => {}
                Ok(false) => {
                    self.output
                        .eprintln(&format!("UnhandledPromiseRejection: {message}"));
                    self.output.exit(1);
                }
                Err(error) => self.handle_uncaught(error)?,
            }
        }
        Ok(true)
    }

    /// Report each promise that rejected with no handler attached by turn end
    /// (see [`Self::run_event_loop`]). The scheduler's `unnoticed` set is the
    /// source of truth (a handler attaching clears a promise from it); this
    /// maps each surviving `PromiseId` back to its heap cell for the message
    /// and emits a diagnostic line through the output sink. Draining the set
    /// means each rejection is reported at most once.
    pub(super) fn report_unhandled_rejections(&mut self) {
        if !self.async_state.promises.has_unnoticed_rejections() {
            return;
        }
        let waiting = self.hold_unnoticed_rejections();
        zun_gc::root!(waiting = waiting);
        let count = zun_gc::with_current_heap(|heap| heap.array_len(waiting.get())).unwrap_or(0);
        for index in 0..count {
            let promise = Self::held_promise(waiting.get(), index);
            let (reason, text) = match promise {
                Some(promise) => zun_gc::with_current_heap(|heap| {
                    (heap.promise_reason(promise), heap.promise_error(promise))
                }),
                None => (None, None),
            };
            // An object reason reads as its own string form (`Error: boom`).
            let message = reason
                .filter(|reason| reason.as_object().is_some())
                .and_then(|reason| self.dyn_to_string(&Value::Any(reason)).ok())
                .or_else(|| text.map(|text| text.to_string()))
                .unwrap_or_else(|| "Promise rejected".to_string());
            self.output
                .eprintln(&format!("UnhandledPromiseRejection: {message}"));
        }
        // An unhandled rejection fails the program (Node since v15).
        self.output.exit(1);
    }

    /// Drain the scheduler's runnable queue to empty: run reactions, and resume
    /// any woken detached `await` frames (fire-and-forget async tasks). Reactions
    /// queued by reactions run in the same drain (the rts `drain_microtasks`
    /// model). An unhandled throw from a detached task is swallowed here so one
    /// failed task does not abort the turn; promise-level unhandled-rejection
    /// reporting is a later addition (the scheduler has no `unnoticed` list yet).
    pub(super) fn drain_microtasks(&mut self) -> Result<(), RunError> {
        loop {
            match self.next_microstep()? {
                Microstep::RanReaction => continue,
                Microstep::Frame(frame) => match self.resume_suspended(frame) {
                    ExecutionOutcome::Complete(_) => continue,
                    ExecutionOutcome::Suspended(frame) => {
                        self.park_suspended(frame)?;
                        continue;
                    }
                    ExecutionOutcome::Thrown(_) => continue,
                    ExecutionOutcome::Fault(error) => return Err(error),
                },
                Microstep::Idle => return Ok(()),
            }
        }
    }

    pub(super) fn propagate_suspended(
        &mut self,
        mut frame: ExecutionFrame,
        caller: ExecutionFrame,
    ) -> RunError {
        frame.parent = Some(Box::new(caller));
        self.suspended = Some(frame);
        RunError::Suspended
    }

    /// Resume a previously suspended frame from its saved program counter.
    /// The scheduler owns the decision about when the awaited Promise settled.
    pub(super) fn resume_suspended(&mut self, mut frame: ExecutionFrame) -> ExecutionOutcome {
        loop {
            let caller = frame.parent.take();
            let method_rid = frame.method_rid;
            self.resume_frame = Some(frame);
            // The frames in `caller` are owned by this Rust frame, not by any table a
            // string sweep can read, so none may run while the callee executes.
            let _caller_frames = caller
                .is_some()
                .then(zun_gc::StringSweepInhibit::enter);
            let outcome = self.dispatch_outcome(method_rid, Vec::new(), None);
            drop(_caller_frames);
            match outcome {
                ExecutionOutcome::Complete(value) => {
                    let Some(mut caller) = caller else {
                        return ExecutionOutcome::Complete(value);
                    };
                    caller.stack.push(value);
                    frame = *caller;
                }
                ExecutionOutcome::Suspended(mut suspended) => {
                    suspended.parent = caller;
                    return ExecutionOutcome::Suspended(suspended);
                }
                other => return other,
            }
        }
    }

    pub(super) fn dispatch_outcome(
        &mut self,
        method_rid: u32,
        args: Vec<Value>,
        parent: Option<&super::RootLink>,
    ) -> ExecutionOutcome {
        let result = self.dispatch(method_rid, args, parent);
        self.outcome_of(result)
    }

    /// Classify a completed call. `Suspended` is the one result that is not
    /// self-describing: the frame is parked on `self`, and a missing one is a
    /// malformed program rather than a suspension.
    pub(super) fn outcome_of(&mut self, result: Result<Value, RunError>) -> ExecutionOutcome {
        match result {
            Err(RunError::Suspended) => self
                .suspended
                .take()
                .map(ExecutionOutcome::Suspended)
                .unwrap_or_else(|| {
                    ExecutionOutcome::Fault(RunError::Malformed(
                        "suspended execution did not provide a frame".into(),
                    ))
                }),
            result => ExecutionOutcome::from_result(result),
        }
    }

    /// Route a call to the JIT hook when it handles the method, otherwise
    /// continue with the Tier 0 interpreter.
    pub(super) fn dispatch(
        &mut self,
        method_rid: u32,
        mut args: Vec<Value>,
        parent: Option<&super::RootLink>,
    ) -> Result<Value, RunError> {
        // A native that re-enters a managed callee passes no link; the real
        // caller is the activation published for that native call.
        let parent = self.caller_link(parent);
        if let Some(result) = self.dispatch_native(method_rid, &mut args, parent) {
            return result;
        }
        self.call(method_rid, args, parent)
    }

    /// Offer the call to the JIT hook, with the arguments rooted where they
    /// already are. `None` means Tier 0 must run the callee: there is no hook,
    /// the receiver is foreign to it, or it declined.
    ///
    /// Separate from [`Self::dispatch`] so an interpreter arm can offer the
    /// arguments **in place on its operand stack** instead of moving them into a
    /// `Vec` first. It must be attempted at most once per call: a decline is
    /// not free, it advances the method's tiering counter
    /// (`zun_vm::JitHook::try_call`), so a second attempt would compile the
    /// method a call earlier than Tier 0 alone would.
    ///
    /// `parent` is already resolved by the caller; this does not call
    /// `caller_link` again.
    pub(super) fn dispatch_native(
        &mut self,
        method_rid: u32,
        args: &mut [Value],
        parent: Option<&super::RootLink>,
    ) -> Option<Result<Value, RunError>> {
        let foreign = self.hook.is_some() && self.receiver_is_foreign(method_rid, args.first());
        if let Some(hook) = self.hook.filter(|_| !foreign) {
            // A JIT allocation may collect while the interpreter caller is
            // parked in this dispatch. Publish the arguments and the caller chain
            // for that interval; the active Cranelift stack map covers the JIT
            // frame itself. A collection there may evacuate, and rewrites them in
            // place.
            let arguments = std::ptr::from_mut(args);
            let link = super::RootLink {
                stack: arguments,
                locals: &mut [],
                parent,
                marks: Default::default(),
            };
            // SAFETY: the chain is suspended until the hook returns.
            let native_roots = unsafe { link.park() };
            // The side tables (pending reactions, parked frames, timers) are as
            // invisible to that collection as the caller chain is; `self` is not
            // touched again until the scope drops.
            let side_tables = self.park_side_tables();
            // The same interval, for the string table: this interpreter's frames
            // and tables are invisible to a string sweep taken by the compiled
            // body (an interning thunk), so offer them through a provider that is
            // read only if a sweep happens. It refuses the sweep when this
            // interpreter is nested in a native it cannot see into.
            let parked_chain = super::string_roots::ParkedChain {
                interp: self as *const Interp<'_> as *const Interp<'static>,
                args: arguments.cast_const(),
                locals: &[] as *const [Value],
                parent: parent.map(|link| link as *const super::RootLink<'_> as *const super::RootLink<'static>),
                executing: false,
            };
            // SAFETY: `parked_chain` and everything it points at outlive the
            // scope, and the interpreter is not touched while it is registered.
            let string_roots = unsafe {
                zun_gc::StringRootScope::enter(
                    &parked_chain as *const _ as *mut (),
                    super::string_roots::append_parked_chain,
                )
            };
            // Compiled code reaches this interpreter (for a dynamic member access)
            // only through the scope, which lasts exactly as long as the hook call.
            let running = super::dyn_entry::RunningInterpScope::enter(self);
            // SAFETY: nothing else holds the arguments while the hook runs.
            let outcome = hook.try_call(method_rid, unsafe { &*arguments });
            drop(running);
            drop(string_roots);
            drop(side_tables);
            drop(native_roots);
            if let Some(result) = outcome {
                // A hooked (JIT) method may have unwound a throw out of a bridged
                // call; route it as a thrown value rather than the result.
                if let Some(fault) = hook.take_pending_fault() {
                    return Some(Err(fault));
                }
                if let Some(exception) = hook.take_pending_exception() {
                    return Some(Err(RunError::Thrown(exception)));
                }
                return Some(Ok(result));
            }
        }
        None
    }
}

/// The JIT's null-dereference raise: build the `TypeError` node throws for
/// `null.v` (`kind` 0 = read field, 1 = write field, 2 = call method; `rid` is the
/// field or method token) and return its object handle. The text is produced by
/// the same code the interpreter's `ldfld`/`stfld`/`callvirt` arms use.
pub(crate) fn null_dereference_error_on_current_heap(
    module: &Module,
    loader: Option<&zun_loader::ModuleLoader>,
    output: &mut dyn Output,
    kind: u32,
    rid: u32,
) -> Option<u64> {
    with_cached_bare_interp(module, loader, output, |interp| {
        let class = if kind == 3 { "RangeError" } else { "TypeError" };
        let message = match kind {
            3 => "Maximum call stack size exceeded".to_string(),
            0 | 1 => {
                let token = zun_metadata::Token::new(zun_metadata::TableKind::FieldDef, rid);
                interp.field_receiver_message(token, &Value::Null, kind == 1)
            }
            _ => {
                let method = module.tables.method_defs.get((rid as usize).checked_sub(1)?)?;
                format!(
                    "Cannot read properties of null (reading '{}')",
                    module.strings.get(method.name)
                )
            }
        };
        match interp.make_error_value(class, &message)? {
            Value::Object(object) => Some(object.addr() as u64),
            _ => None,
        }
    })
    .ok()
    .flatten()
}

/// What a raise from compiled code keeps between calls: the module's type system, the
/// class-name index and the source index that building an error object needs (its
/// text renders a stack trace). Rebuilding them costs far more than the check and
/// the allocation together: a loop of 4 200 failing casts took 2.4 s with them
/// rebuilt every time, against 0.14 s in Tier 0, so a throw in a hot `try` would
/// otherwise be a cliff.
struct RaiseCache {
    /// What the cached state was built for; see [`raise_cache_key`].
    key: u64,
    types: zun_types::TypeSystem,
    type_rid_by_name: std::cell::OnceCell<std::collections::HashMap<String, u32>>,
    source_index: std::cell::OnceCell<crate::stack_trace::SourceIndex>,
}

thread_local! {
    static RAISE_CACHE: std::cell::RefCell<Option<RaiseCache>> =
        const { std::cell::RefCell::new(None) };
}

/// Identity of a module's class table for [`RaiseCache`]: its address and every
/// class's name, base and member ranges. An address alone is not an identity (a
/// module dropped and another allocated in its place would match), and the type
/// system and the name index depend on exactly these rows.
fn raise_cache_key(module: &Module) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    (module as *const Module as usize).hash(&mut hasher);
    module.tables.type_defs.len().hash(&mut hasher);
    module.tables.method_defs.len().hash(&mut hasher);
    module.tables.field_defs.len().hash(&mut hasher);
    module.code.len().hash(&mut hasher);
    module.strings.as_bytes().len().hash(&mut hasher);
    for ty in &module.tables.type_defs {
        module.strings.get(ty.name).hash(&mut hasher);
        (ty.base, ty.field_start, ty.field_end, ty.method_start, ty.method_end).hash(&mut hasher);
    }
    hasher.finish()
}

/// Run `body` on a [`bare_interp`] whose type system and lookup indexes come from
/// [`RaiseCache`] and go back to it afterwards.
fn with_cached_bare_interp<R>(
    module: &Module,
    loader: Option<&zun_loader::ModuleLoader>,
    output: &mut dyn Output,
    body: impl FnOnce(&Interp<'_>) -> R,
) -> Result<R, RunError> {
    let key = raise_cache_key(module);
    let cached = RAISE_CACHE.with(|cache| cache.borrow_mut().take());
    let (types, type_rid_by_name, source_index) = match cached {
        Some(cache) if cache.key == key => {
            (cache.types, cache.type_rid_by_name, cache.source_index)
        }
        _ => (
            zun_types::TypeSystem::from_module(module).map_err(|_| RunError::BadToken)?,
            std::cell::OnceCell::new(),
            std::cell::OnceCell::new(),
        ),
    };
    let mut interp = bare_interp_with(module, loader, output, types);
    interp.type_rid_by_name = type_rid_by_name;
    interp.source_index = source_index;
    let result = body(&interp);
    let Interp { types, type_rid_by_name, source_index, .. } = interp;
    RAISE_CACHE.with(|cache| {
        *cache.borrow_mut() = Some(RaiseCache { key, types, type_rid_by_name, source_index });
    });
    Ok(result)
}

/// `castclass <target_rid>` of `value` for compiled code's cold path: the value
/// back when the cast holds, else the `TypeError` Tier 0 throws, built by the same
/// code (`Interp::cast_class_outcome`, `rare_ops::CAST_CLASS_FAILURE`).
///
/// `value` is what Tier 0 sees after unboxing an `any`. A failure that cannot
/// build its error object (a module compiled without the prelude) is the same
/// `RunError::Native` the arm's `throw_native_arm!` returns.
pub(crate) fn cast_class_on_current_heap(
    module: &Module,
    loader: Option<&zun_loader::ModuleLoader>,
    output: &mut dyn Output,
    value: Value,
    target_rid: u32,
) -> Result<Value, RunError> {
    with_cached_bare_interp(module, loader, output, |interp| {
        if let Some(cast) = interp.cast_class_outcome(value, target_rid) {
            return Ok(cast);
        }
        let message = crate::rare_ops::CAST_CLASS_FAILURE;
        let exception = crate::native_error::split_native_error(message)
            .and_then(|(class, text)| interp.make_error_value(class, text));
        match exception {
            Some(exception) => Err(RunError::Thrown(exception)),
            None => Err(RunError::Native(message.to_string())),
        }
    })?
}
