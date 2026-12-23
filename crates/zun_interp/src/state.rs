use crate::RunError;
use super::{CallHook, Output, Value};
use std::collections::HashMap;
use zun_gc::Obj;
use zun_module::Module;
use zun_sched::{
    Continuation, ContinuationId, PromiseId, PromiseTable, Scheduler, Settlement, TaskId,
};

pub(super) struct Interp<'a> {
    pub(super) module: &'a Module,
    pub(super) output: &'a mut dyn Output,
    pub(super) hook: Option<&'a dyn CallHook>,
    pub(super) loader: Option<&'a zun_loader::ModuleLoader>,
    /// Injected compiler for `new Function`; `None` throws (AOT / jitless).
    pub(super) eval_host: Option<&'a dyn super::EvalHost>,
    /// `new Function` results by source so repeats link (and leak a module copy) once.
    pub(super) eval_cache: HashMap<String, (zun_core::FunctionHandle, bool)>,
    /// What separates generated global code (`Function`, indirect `eval`) from
    /// the module that generated it. See [`GlobalCodeScope`].
    pub(super) global_code: GlobalCodeScope,
    pub(super) types: zun_types::TypeSystem,
    pub(super) suspended: Option<ExecutionFrame>,
    pub(super) resume_frame: Option<ExecutionFrame>,
    /// Value produced by a generator yield at the current suspension point.
    pub(super) yielded: Option<Value>,
    /// Class computed-symbol-key methods: `(class TypeDef rid, symbol id)` →
    /// the method as a function value. Populated by `classSetSymbolFunction`
    /// in the module initializer and consulted by `instanceofClass` for a
    /// typed-class `[Symbol.hasInstance]`. The handles are environment-less
    /// (plain method rids), so they hold no managed references to root.
    pub(super) class_symbol_methods: HashMap<(u32, u64), zun_core::FunctionHandle>,
    /// Typed-class `valueOf`/`toString` instance methods by name, keyed
    /// `(class TypeDef rid, method name)`; populated by `classSetMethod`.
    pub(super) class_named_methods: HashMap<u32, HashMap<String, zun_core::FunctionHandle>>,
    /// Literal field-initializer defaults `(class rid, field slot)`; populated
    /// by `classSetFieldDefault`, applied by runtime construction.
    pub(super) class_field_defaults: HashMap<(u32, u32), Value>,
    /// Pending class-decorator `addInitializer` callbacks, queued by
    /// `decoratorAddInitializer` and drained by `decoratorRunInitializers`.
    /// Rooted and relocated with the other decorator side tables (see
    /// `decorators.rs`), so a collection between the decorator call and the
    /// drain cannot free a queued closure environment.
    pub(super) decorator_initializers: Vec<zun_core::FunctionHandle>,
    /// Instance-bound `addInitializer` callbacks `(class rid, fn)`, run by
    /// `classInstanceInit` on every new instance of the class or a subclass.
    pub(super) instance_initializers: Vec<(u32, zun_core::FunctionHandle)>,
    /// Field decorator initializer-transforms `(class rid, field slot, fn)`.
    pub(super) field_transforms: Vec<(u32, u32, zun_core::FunctionHandle)>,
    /// Most recent executing frame/program counter, used for source-aware
    /// diagnostics at the public runner boundary.
    pub(super) active_frame: Option<(u32, u32)>,
    /// Live chain of interpreter activations, innermost last. Each entry is the
    /// callee's method rid and its current program counter; the top entry's pc
    /// is advanced as the method executes. This is the frame walk behind
    /// `Error`'s `.stack` capture (PLAN §3.1): a frame carries no managed
    /// references (just two `u32`s), so it needs no GC rooting or relocation.
    pub(super) call_stack: Vec<CallFrame>,
    /// The machine-level async substrate for `await`, `then`/`catch`/`finally`
    /// and the `Promise.*` combinators: the scheduler, its promise table, and
    /// the side tables that own parked interpreter frames and scheduled
    /// reactions keyed by [`ContinuationId`]. See [`AsyncState`]. Settlement now
    /// flows through the scheduler directly and reactions run as microtasks on
    /// the turn-drain (slice 3); the old eager-at-settle `then`/combinator path
    /// is retired.
    pub(super) async_state: AsyncState,
    /// Lazily built `type name -> TypeDef rid` index (first declaration wins),
    /// so dynamic `instanceof` / managed-error construction resolve a class by
    /// name in O(1) instead of rescanning every `type_def`.
    pub(super) type_rid_by_name: std::cell::OnceCell<HashMap<String, u32>>,
    /// The class of each field and instance method (see `Interp::owners`).
    pub(super) member_owners: std::cell::OnceCell<(Vec<u32>, Vec<u32>)>,
    /// The call depth at which `new` is entering an ordinary function. The
    /// function itself is kept on the heap (see `set_new_target`).
    pub(super) constructing_at: Option<usize>,
    /// Method names the program assigns over (`hostHooks.replacedMethod`).
    pub(super) replaced_methods: std::collections::HashSet<String>,
    /// The program's source text and where each of its functions and classes
    /// is in it, read from the module the first time one is printed.
    pub(super) source_index: std::cell::OnceCell<crate::stack_trace::SourceIndex>,
    /// Lazily built `function name -> MethodDef rid` index (first declaration
    /// wins), so prelude-helper resolution (`__zunMakeAsyncGen`, Set-op helpers)
    /// is O(1) instead of rescanning every `method_def`.
    pub(super) function_rid_by_name: std::cell::OnceCell<HashMap<String, u32>>,
    /// Per type: method name -> most-derived implementation rid (from the
    /// vtable), built on first dynamic method access so `instance_method_rid`
    /// is O(1) instead of scanning the vtable by name each time.
    pub(super) instance_method_index:
        std::cell::RefCell<HashMap<u32, std::rc::Rc<HashMap<String, u32>>>>,
    /// Per type: instance-field name -> layout (own, non-static fields), built
    /// on first dynamic field access so `instance_member_get`/`set` are O(1).
    pub(super) instance_field_index:
        std::cell::RefCell<HashMap<u32, std::rc::Rc<HashMap<String, zun_types::FieldLayout>>>>,
    /// Cached `$classProto#<rid>` anchor key per class, so walking a prototype
    /// chain does not `format!` a fresh key string on every level/access. The
    /// prototype object itself is still looked up on the global each time, so
    /// relocation stays correct.
    pub(super) prototype_keys: std::cell::RefCell<HashMap<u32, String>>,
    /// Fixed per-method facts, indexed by method rid - 1, built on first call.
    /// See [`crate::prepared`]; emptied by `forget_prepared_methods` when
    /// `new Function` replaces the module.
    pub(super) prepared:
        std::cell::RefCell<Vec<Option<std::rc::Rc<crate::prepared::PreparedMethod<'a>>>>>,
    /// Whether a call through a plain function value takes the shared fast path
    /// (see [`crate::prepared`]). Read once, at construction, from
    /// `ZUN_T0_NO_FAST_INDIRECT`, so an A/B runs inside one binary.
    pub(super) fast_indirect: bool,
    /// The calling activation while a native builtin runs, so a managed callee
    /// the native re-enters is dispatched with the caller still in the GC root
    /// chain. See [`ErasedRootLink`]; read through [`Interp::caller_link`].
    pub(super) native_link: Option<ErasedRootLink>,
}

/// The `await` substrate owned by one interpreter session.
///
/// A managed promise (a heap `Obj`) is bridged to a [`PromiseId`] on the
/// scheduler via [`AsyncState::pid_by_obj`]; its settled *value* stays in the
/// language-layer promise cell in `zun_gc` (read back by re-executing `await`),
/// so this substrate holds control/ordering state only. Parked frames live in
/// [`AsyncState::parked`], which is their GC-root owner.
#[derive(Debug, Default)]
pub(super) struct AsyncState {
    pub(super) scheduler: Scheduler,
    pub(super) promises: PromiseTable,
    /// Heap promise address → its scheduler `PromiseId`. Keys are rewritten on a
    /// moving collection so a promise relocated while a frame is parked keeps
    /// its identity.
    ///
    /// The value carries the promise's identity hash next to the id. Nothing roots
    /// a key, so a bridged promise that dies leaves its entry behind and a later
    /// allocation can reuse the address; the hash (unique per object, kept across
    /// a move) tells that new promise apart from the dead one.
    pub(super) pid_by_obj: HashMap<usize, (PromiseId, u64)>,
    /// Parked frames (the control/value state + GC roots), keyed by the id the
    /// scheduler holds. This table is the root owner for a parked `await`.
    pub(super) parked: HashMap<ContinuationId, ParkedFrame>,
    /// Scheduled `then`/`catch`/`finally`/combinator reactions, keyed by the id
    /// the scheduler holds. A reaction waits on a *source* promise and, when
    /// that source settles, runs its callback (or passes the settlement
    /// through) as a microtask and settles a *new* target promise. This table
    /// is the root owner for the source/target promises and the callbacks a
    /// pending reaction holds.
    pub(super) reactions: HashMap<ContinuationId, Reaction>,
    /// Shared aggregate state for `Promise.all/allSettled/race/any`: one entry
    /// per in-flight combinator, referenced by index from every per-input
    /// [`ReactionKind::Combinator`]. Kept here (single ownership) rather than
    /// inside the reactions so its rooted result array is rewritten exactly once
    /// on a moving collection.
    pub(super) aggregates: Vec<Aggregate>,
    pub(super) next_cont: u32,
    /// The macrotask timer source feeding the scheduler's task tier (ASYNC
    /// slice 4). Pending timers live here, keyed by due time; a due timer is
    /// scheduled as a [`TaskId`] on the scheduler and its callback fired as a
    /// macrotask. This table is the GC-root owner for the callbacks (and any
    /// forwarded arguments) of pending timers, rooted and rewritten alongside
    /// the reaction/parked-frame tables.
    pub(super) timers: TimerHeap,
    /// Monotonic allocator for timer [`TaskId`]s, which double as the numeric
    /// handles `setTimeout`/`setInterval`/`setImmediate` return.
    pub(super) next_task: u32,
    /// The result promises of the `async` functions being resumed, innermost
    /// last: what a stack follows to the functions that await them.
    pub(super) resumed: Vec<PromiseId>,
    /// `asyncContext`: one value the program sets, carried by every reaction
    /// from where it was registered to where it runs.
    pub(super) context: ContextValue,
    /// The contexts of the reactions being run, outermost first, each to be put
    /// back when the one inside it ends.
    pub(super) outer_contexts: Vec<ContextValue>,
}

/// A value of `asyncContext` (`undefined` until the program sets one).
#[derive(Debug, Clone)]
pub(super) struct ContextValue(pub(super) Value);

impl Default for ContextValue {
    fn default() -> Self {
        Self(Value::Void)
    }
}

impl AsyncState {
    /// Every context held outside the program: the current one, those to be put
    /// back, and those of pending reactions and parked frames.
    pub(super) fn contexts(&self) -> impl Iterator<Item = &Value> {
        std::iter::once(&self.context)
            .chain(&self.outer_contexts)
            .chain(self.reactions.values().map(|reaction| &reaction.context))
            .chain(self.parked.values().map(|parked| &parked.context))
            .map(|context| &context.0)
    }
}

/// A min-heap (by due time) of pending timers — the timer source of the
/// unified event loop. Kept as a `Vec` with linear min-selection rather than a
/// `BinaryHeap` so its managed callbacks can be iterated and rewritten in place
/// on a moving collection; timer populations are small on Tier 0.
#[derive(Debug, Default)]
pub(super) struct TimerHeap {
    pub(super) entries: Vec<TimerEntry>,
    /// The timers whose callbacks are running, innermost last. They stay here
    /// so that a collection meanwhile keeps, and follows, what an interval is
    /// armed again with.
    pub(super) firing: Vec<TimerEntry>,
    /// Virtual current time (ms). Seeded lazily from the real `nowMillis` clock
    /// when the first timer is armed, then advanced by fast-forward: when only
    /// not-yet-due timers remain, the loop jumps the clock to the earliest due
    /// time instead of sleeping, so `run()` terminates deterministically
    /// without real wall-clock blocking (PLAN §5.1).
    pub(super) clock: i64,
    pub(super) seeded: bool,
    /// Insertion order, the tie-breaker among equal due times so timers armed
    /// earlier fire first (FIFO within a due instant).
    pub(super) next_seq: u64,
    pub(super) metrics: LoopMetrics,
}

/// What the event loop did so far (`hostHooks.eventLoopMetrics`).
#[derive(Debug, Default)]
pub(super) struct LoopMetrics {
    pub(super) iterations: u64,
    /// Time spent waiting for a timer to be due.
    pub(super) idle: std::time::Duration,
    pub(super) tasks: u64,
    /// Timers armed from this number on belong to the next iteration.
    pub(super) iteration_end: u64,
}

/// One pending timer: the scheduler task it feeds, when it is due, the callback
/// to run, and — for an interval — the period it re-arms with.
#[derive(Debug)]
pub(super) struct TimerEntry {
    pub(super) task: TaskId,
    pub(super) due: i64,
    pub(super) seq: u64,
    /// `Some(period_ms)` for an interval (re-arms itself), `None` for a one-shot.
    pub(super) period: Option<i64>,
    /// The callback closure (`Value::Function`).
    pub(super) callback: Value,
    /// Extra arguments forwarded to the callback (currently always empty; the
    /// `...args` tail is reserved).
    pub(super) args: Vec<Value>,
}

/// Which `Promise.*` combinator an [`Aggregate`] is driving.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CombinatorKind {
    All,
    AllSettled,
    Race,
    Any,
}

/// What a scheduled reaction does when its source promise settles.
#[derive(Debug)]
pub(super) enum ReactionKind {
    /// `then(onFulfilled?, onRejected?)` / `catch`. A missing callback forwards
    /// the matching settlement to the target (pass-through), which is also how
    /// a pending adopted promise is wired to its adopter.
    Then {
        on_fulfilled: Option<Value>,
        on_rejected: Option<Value>,
    },
    /// `finally(onFinally)`: runs the cleanup on settlement and passes the
    /// source settlement through unless the cleanup throws.
    Finally { on_finally: Option<Value> },
    /// Tail of `finally` whose cleanup returned a promise/thenable: once that
    /// wait promise (the reaction source) fulfils, copy `original`'s
    /// settlement to the target; if it rejects, reject the target with it.
    FinallyPass { original: Value },
    /// One input of a combinator; updates `aggregates[aggregate]` at `index`.
    Combinator { aggregate: usize, index: usize },
    /// Thenable-adoption job (ECMAScript NewPromiseResolveThenableJob): calls
    /// `thenable.then(resolve, reject)` with fresh settlers for the reaction's
    /// target. `then` is the callable (`Value::Function`), `thenable` its
    /// receiver object (kept alive here).
    ThenableJob { thenable: Value, then: Value },
    /// Resumption of an `async` coroutine awaiting the source promise; the
    /// reaction target is the async function's own result promise.
    AsyncStep { generator: Value },
    /// `queueMicrotask(cb)`: runs `cb` with no arguments; the result is ignored.
    Microtask { callback: Value },
}

/// A scheduled reaction: the control ids the scheduler holds, the heap promises
/// it reads from and settles, and the callback policy.
#[derive(Debug)]
pub(super) struct Reaction {
    /// The source promise whose settlement wakes this reaction
    /// (`Value::Object`).
    pub(super) source: Value,
    /// The new promise this reaction settles (`Value::Object`).
    pub(super) target: Value,
    pub(super) kind: ReactionKind,
    /// The context it was registered in.
    pub(super) context: ContextValue,
}

/// Shared state for one combinator: the result holder it fills and the counter
/// that decides when the aggregate target settles.
#[derive(Debug)]
pub(super) struct Aggregate {
    pub(super) kind: CombinatorKind,
    /// The aggregate's result promise (`Value::Object`).
    pub(super) target: Value,
    /// The managed array collecting per-input results/descriptors
    /// (`Value::Object`), or `Value::Void` for `race`/`any` (no array result).
    pub(super) holder: Value,
    /// Inputs still outstanding before the aggregate can conclude.
    pub(super) remaining: usize,
    /// Set once the target has settled, so later inputs are ignored.
    pub(super) settled: bool,
}

/// A parked interpreter frame and the scheduler promise whose settlement wakes
/// it.
#[derive(Debug)]
pub(super) struct ParkedFrame {
    pub(super) frame: ExecutionFrame,
    /// The context it was suspended in.
    pub(super) context: ContextValue,
}

/// One live interpreter activation, used for runtime stack capture.
#[derive(Debug, Clone, Copy)]
pub(super) struct CallFrame {
    pub(super) method_rid: u32,
    pub(super) pc: u32,
}

impl<'a> Interp<'a> {
    /// `name: message` of a thrown **typed** object, read from its fields.
    ///
    /// The eight fixtures that printed a bare `Object(Obj(0x...))` all throw a
    /// typed class instance -- an `Error` subclass the compiler laid out with
    /// fixed slots. A trace showed `dyn=false`, no error side-table entry, and
    /// no dynamic `name`, `message` or prototype, so every lookup in
    /// `errors::thrown_text` necessarily failed: that function is handed only a
    /// `&Heap` and cannot reach the metadata saying which slot holds `name`.
    /// `Interp` can, so the typed case is resolved here and `annotate_error`
    /// prefers it.
    pub(super) fn thrown_object_text(&self, object: zun_gc::Obj) -> Option<String> {
        let field = |key: &str| -> Option<String> {
            let layout = self
                .instance_field_map(object.typedef_rid())?
                .get(key)
                .copied()?;
            if !Self::object_has_slot(object, layout.slot) {
                return None;
            }
            // `name`/`message` by name, as `errors::thrown_text` reads them off
            // a dynamic object: a foreign `null` is not the text of either.
            match zun_gc::with_current_heap(|heap| {
                crate::value::load_field_by_name(layout.kind, object, layout.slot, heap)
            }) {
                Value::Str(text) => Some(text.to_string()),
                _ => None,
            }
        };
        // A class that declares neither field still names itself, which beats
        // printing a heap address.
        let declared = self
            .module
            .tables
            .type_defs
            .get((object.typedef_rid() as usize).wrapping_sub(1))
            .map(|type_def| self.module.strings.get(type_def.name).to_owned())
            .filter(|name| !name.is_empty());
        let name = field("name").or(declared)?;
        match field("message") {
            Some(message) if !message.is_empty() => Some(format!("{name}: {message}")),
            _ => Some(name),
        }
    }

    pub(super) fn annotate_error(&self, error: super::RunError) -> super::RunError {
        // Render a thrown typed instance here, where the heap is alive, and
        // leave the text for `Display` to find. The variant is deliberately
        // left alone: collapsing `Thrown` into `Native` is observable, and
        // four tests match on it.
        if let super::RunError::Thrown(Value::Object(object)) = &error {
            if let Some(text) = self.thrown_object_text(*object) {
                super::errors::remember_thrown_text(object.addr() as usize, text);
            }
        }
        match self.active_frame {
            Some((method, pc)) => error.annotate(self.module, method, pc),
            None => error,
        }
    }

    /// Rewrite owned suspended frames after a moving collection.
    #[allow(dead_code)] // JIT<->interp bridge scaffolding
    pub(super) fn rewrite_suspended_frames(&mut self, relocation: &zun_gc::RelocationMap) -> usize {
        let mut rewritten = 0;
        if let Some(frame) = self.suspended.as_mut() {
            rewritten += frame.rewrite_managed_references(relocation);
        }
        if let Some(frame) = self.resume_frame.as_mut() {
            rewritten += frame.rewrite_managed_references(relocation);
        }
        rewritten += self.rewrite_parked_frames(relocation);
        rewritten
    }

    /// Rewrite every parked `await` frame and the promise→id bridge after a
    /// moving collection, so a frame that was parked across the collection and
    /// the identity of the promise it waits on both survive relocation.
    pub(super) fn rewrite_parked_frames(&mut self, relocation: &zun_gc::RelocationMap) -> usize {
        self.rewrite_decorator_tables(relocation);
        self.async_state.rewrite_after_move(relocation)
    }
}

impl AsyncState {
    /// Rewrite every parked `await` frame, every pending reaction and
    /// aggregate, and the promise→id bridge after a moving collection, so the
    /// control state carried across a collection survives relocation.
    pub(super) fn rewrite_after_move(&mut self, relocation: &zun_gc::RelocationMap) -> usize {
        let mut rewritten = 0;
        let contexts = std::iter::once(&mut self.context)
            .chain(&mut self.outer_contexts)
            .chain(self.reactions.values_mut().map(|reaction| &mut reaction.context))
            .chain(self.parked.values_mut().map(|parked| &mut parked.context));
        for context in contexts {
            rewritten += usize::from(context.0.rewrite_managed_reference(relocation));
        }
        for parked in self.parked.values_mut() {
            rewritten += parked.frame.rewrite_managed_references(relocation);
        }
        for reaction in self.reactions.values_mut() {
            rewritten += usize::from(reaction.source.rewrite_managed_reference(relocation));
            rewritten += usize::from(reaction.target.rewrite_managed_reference(relocation));
            match &mut reaction.kind {
                ReactionKind::Then {
                    on_fulfilled,
                    on_rejected,
                } => {
                    if let Some(value) = on_fulfilled {
                        rewritten += usize::from(value.rewrite_managed_reference(relocation));
                    }
                    if let Some(value) = on_rejected {
                        rewritten += usize::from(value.rewrite_managed_reference(relocation));
                    }
                }
                ReactionKind::Finally { on_finally } => {
                    if let Some(value) = on_finally {
                        rewritten += usize::from(value.rewrite_managed_reference(relocation));
                    }
                }
                ReactionKind::FinallyPass { original } => {
                    rewritten += usize::from(original.rewrite_managed_reference(relocation));
                }
                ReactionKind::Combinator { .. } => {}
                ReactionKind::AsyncStep { generator } => {
                    rewritten += usize::from(generator.rewrite_managed_reference(relocation));
                }
                ReactionKind::Microtask { callback } => {
                    rewritten += usize::from(callback.rewrite_managed_reference(relocation));
                }
                ReactionKind::ThenableJob { thenable, then } => {
                    rewritten += usize::from(thenable.rewrite_managed_reference(relocation));
                    rewritten += usize::from(then.rewrite_managed_reference(relocation));
                }
            }
        }
        for aggregate in self.aggregates.iter_mut() {
            rewritten += usize::from(aggregate.target.rewrite_managed_reference(relocation));
            rewritten += usize::from(aggregate.holder.rewrite_managed_reference(relocation));
        }
        for timer in self.timers.entries.iter_mut().chain(&mut self.timers.firing) {
            rewritten += usize::from(timer.callback.rewrite_managed_reference(relocation));
            rewritten += Value::rewrite_managed_references(&mut timer.args, relocation);
        }
        // Keys in the promise→id bridge are heap addresses, which move with the
        // objects they name.
        //
        // An entry whose key is not in the relocation map either did not move or
        // names a promise that died. A dead key can equal the address a live
        // promise moved to, so moved entries go in first and an unmoved entry
        // never displaces one.
        if !self.pid_by_obj.is_empty() {
            let old: Vec<(usize, (PromiseId, u64))> = self.pid_by_obj.drain().collect();
            let (moved, unmoved): (Vec<_>, Vec<_>) = old
                .into_iter()
                .partition(|(addr, _)| relocation.relocate_address(*addr) != *addr);
            for (addr, entry) in moved {
                self.pid_by_obj.insert(relocation.relocate_address(addr), entry);
            }
            for (addr, entry) in unmoved {
                self.pid_by_obj.entry(addr).or_insert(entry);
            }
        }
        rewritten
    }
}

impl<'a> Interp<'a> {
    /// Append the GC roots held by every parked `await` frame, every pending
    /// reaction (its source/target promises and callbacks), and every in-flight
    /// combinator aggregate (its target and result holder). All of these are
    /// owned by [`AsyncState`] and are rooted from here while they sit in their
    /// side tables, exactly as the actively suspended frame is.
    pub(super) fn append_parked_roots(&self, roots: &mut Vec<Obj>) {
        self.append_decorator_roots(roots);
        // A frame held in transit between a suspension and the boundary that
        // takes it (a generator's yield, a resume about to start) owns managed
        // values that nothing else references, and so does a yielded value
        // waiting to be handed over. A collection can run at any safepoint in
        // between, including one reached from inside the suspension itself.
        for frame in [self.suspended.as_ref(), self.resume_frame.as_ref()]
            .into_iter()
            .flatten()
        {
            frame.append_managed_roots(roots);
        }
        if let Some(value) = self.yielded.as_ref() {
            super::roots::collect_frame_roots(std::slice::from_ref(value), &[], roots);
        }
        for context in self.async_state.contexts() {
            super::roots::collect_frame_roots(std::slice::from_ref(context), &[], roots);
        }
        for parked in self.async_state.parked.values() {
            parked.frame.append_managed_roots(roots);
        }
        for reaction in self.async_state.reactions.values() {
            let mut values = vec![reaction.source.clone(), reaction.target.clone()];
            match &reaction.kind {
                ReactionKind::Then {
                    on_fulfilled,
                    on_rejected,
                } => {
                    values.extend(on_fulfilled.clone());
                    values.extend(on_rejected.clone());
                }
                ReactionKind::Finally { on_finally } => values.extend(on_finally.clone()),
                ReactionKind::FinallyPass { original } => values.push(original.clone()),
                ReactionKind::Combinator { .. } => {}
                ReactionKind::AsyncStep { generator } => {
                    values.push(generator.clone());
                }
                ReactionKind::Microtask { callback } => {
                    values.push(callback.clone());
                }
                ReactionKind::ThenableJob { thenable, then } => {
                    values.push(thenable.clone());
                    values.push(then.clone());
                }
            }
            super::roots::collect_frame_roots(&values, &[], roots);
        }
        for aggregate in &self.async_state.aggregates {
            super::roots::collect_frame_roots(
                &[aggregate.target.clone(), aggregate.holder.clone()],
                &[],
                roots,
            );
        }
        // A promise rejected without a handler is reported at the end of the
        // turn, with its reason, whether or not the program still holds it.
        let promises = &self.async_state.promises;
        if promises.has_unnoticed_rejections() {
            for (&address, &(pid, hash)) in &self.async_state.pid_by_obj {
                if promises.is_unnoticed(pid) {
                    // SAFETY: rooted here since it was rejected, so alive.
                    let promise = unsafe { Obj::from_addr(address as *mut u64) };
                    if promise.identity_hash() == hash {
                        roots.push(promise);
                    }
                }
            }
        }
        for timer in self.async_state.timers.entries.iter().chain(&self.async_state.timers.firing) {
            let mut values = vec![timer.callback.clone()];
            values.extend(timer.args.iter().cloned());
            super::roots::collect_frame_roots(&values, &[], roots);
        }
    }

    /// Hand the side tables to the collector for an interval in which this
    /// interpreter is parked and code it does not control may collect: a JIT
    /// body's allocation slow path, or a bridged callee running on a nested
    /// `Interp` over the same heap.
    ///
    /// Neither collector knows this interpreter. Its own `collect` is the only
    /// caller of [`Self::append_parked_roots`], so without this a pending
    /// reaction's promises and callbacks were reclaimed under it, and the ones
    /// that survived through another root moved while the reaction table and
    /// the promise→id bridge kept the old addresses. A promise settled at its
    /// new address then woke a fresh scheduler id nothing waited on, and the
    /// rest of the chain never ran - with a clean exit.
    ///
    /// The tables are read only if a collection actually happens, so parking
    /// costs the same however many reactions are pending.
    ///
    /// The interpreter must not be touched until the returned scope drops: the
    /// collector reaches it through the pointer registered here.
    pub(super) fn park_side_tables(&mut self) -> zun_gc::ExternalRootScope {
        unsafe fn append(owner: *mut (), roots: &mut Vec<Obj>) {
            if super::dyn_entry::is_collecting(owner) {
                return;
            }
            let interp = unsafe { &*(owner as *const Interp<'_>) };
            interp.append_parked_roots(roots);
        }
        unsafe fn rewrite(owner: *mut (), relocation: &zun_gc::RelocationMap) {
            if super::dyn_entry::is_collecting(owner) {
                return;
            }
            let interp = unsafe { &mut *(owner as *mut Interp<'_>) };
            for frame in [interp.suspended.as_mut(), interp.resume_frame.as_mut()]
                .into_iter()
                .flatten()
            {
                frame.rewrite_managed_references(relocation);
            }
            if let Some(value) = interp.yielded.as_mut() {
                value.rewrite_managed_reference(relocation);
            }
            interp.rewrite_parked_frames(relocation);
        }
        // SAFETY: the pointer is derived from the exclusive borrow and the
        // caller leaves the interpreter alone until the scope drops, so the
        // collector's accesses through it are the only ones in that interval.
        unsafe {
            zun_gc::ExternalRootScope::enter(self as *mut Self as *mut (), append, rewrite)
        }
    }

    /// Park an `await`-suspended frame on the scheduler and store it in the
    /// frame side table, returning its continuation id. The scheduler holds only
    /// the id; this table owns the frame (and its roots).
    pub(super) fn park_suspended(
        &mut self,
        frame: ExecutionFrame,
    ) -> Result<ContinuationId, super::RunError> {
        let promise = match frame.state {
            FrameState::Suspended { promise, .. } => promise,
            FrameState::Runnable => {
                return Err(super::RunError::Malformed(
                    "parked a frame that is not awaiting a promise".into(),
                ))
            }
        };
        let pid = self.bridge_pid(promise);
        let cid = ContinuationId(self.async_state.next_cont);
        self.async_state.next_cont += 1;
        let state = &mut self.async_state;
        state
            .scheduler
            .park(&mut state.promises, Continuation::new(cid, pid));
        let context = state.context.clone();
        state.parked.insert(cid, ParkedFrame { frame, context });
        Ok(cid)
    }

    /// The scheduler id bridged to `promise`, if this very promise (not a dead
    /// one that once lived at its address) was bridged.
    pub(super) fn bridged_pid(&self, promise: Obj) -> Option<PromiseId> {
        self.async_state
            .pid_by_obj
            .get(&(promise.addr() as usize))
            .filter(|(_, hash)| *hash == promise.identity_hash())
            .map(|(pid, _)| *pid)
    }

    /// The scheduler [`PromiseId`] bridged to a managed promise `Obj`, created
    /// on first use. Crucially, a newly created bridge is *reconciled* against
    /// the heap immediately: if the heap promise has already settled, the
    /// scheduler promise is settled to match now, so a reaction or frame that
    /// attaches afterwards sees `ReadyNow` (enqueued) rather than parking on a
    /// scheduler promise that can never settle. This is the attach-after-settle
    /// half of keeping the heap cell and the scheduler in step; the settle
    /// paths ([`Interp::settle_promise_resolve`]/`settle_promise_reject`) are
    /// the settle-after-attach half.

    pub(super) fn bridge_pid(&mut self, promise: Obj) -> PromiseId {
        let addr = promise.addr() as usize;
        if let Some(pid) = self.bridged_pid(promise) {
            return pid;
        }
        let pid = self.async_state.promises.create();
        self.async_state.pid_by_obj.insert(addr, (pid, promise.identity_hash()));
        let settlement = zun_gc::with_current_heap(|heap| heap.promise_state(promise));
        let settlement = match settlement {
            Some(zun_core::ManagedPromiseState::Resolved) => Some(Settlement::Fulfilled),
            Some(zun_core::ManagedPromiseState::Rejected) => Some(Settlement::Rejected),
            _ => None,
        };
        if let Some(settlement) = settlement {
            let state = &mut self.async_state;
            state.scheduler.settle(&mut state.promises, pid, settlement);
        }
        pid
    }

    /// Settle the scheduler promise bridged to `promise` (if any) to `settlement`,
    /// waking every reaction and parked frame attached to it. Called whenever
    /// the heap promise cell is resolved/rejected so control flows through the
    /// scheduler directly (the settle-after-attach half of heap↔scheduler sync).
    /// Mark a promise as noticed (handled), so a rejection it carries is not
    /// reported as unhandled at turn end. Bridges the promise first so the
    /// scheduler knows its identity even on `await`'s synchronous fast path,
    /// which settles an already-rejected promise without attaching a waiter.
    pub(super) fn notice_promise(&mut self, promise: Obj) {
        let pid = self.bridge_pid(promise);
        self.async_state.promises.notice(pid);
    }

    pub(super) fn wake_scheduler(&mut self, promise: Obj, settlement: Settlement) {
        if let Some(pid) = self.bridged_pid(promise) {
            let state = &mut self.async_state;
            state.scheduler.settle(&mut state.promises, pid, settlement);
        }
    }

    /// Safety-net reconciliation: settle the scheduler promise of any bridged
    /// heap promise that has settled on the heap without the scheduler being
    /// told (for example a promise the *host* resolved directly through
    /// `heap_mut()` between polls, which never runs the in-program settle path).
    ///
    /// Settlement normally flows through the scheduler directly
    /// ([`Interp::settle_promise_resolve`]/`settle_promise_reject` and
    /// [`Interp::bridge_pid`]); this pass is kept only to cover host-driven
    /// settlement, and double-settle is a no-op, so running it is always safe.
    pub(super) fn reconcile_settlements(&mut self) {
        let mut to_settle: Vec<(PromiseId, Settlement)> = Vec::new();
        for (&addr, &(pid, hash)) in &self.async_state.pid_by_obj {
            if self.async_state.promises.state(pid) != zun_sched::PromiseState::Pending {
                continue;
            }
            let promise = unsafe { Obj::from_addr(addr as *mut u64) };
            // A promise that settled at this address is only the bridged one when
            // its identity matches; otherwise the entry is a dead key.
            let state = zun_gc::with_current_heap(|heap| {
                heap.promise_state(promise).filter(|_| promise.identity_hash() == hash)
            });
            match state {
                Some(zun_core::ManagedPromiseState::Resolved) => {
                    to_settle.push((pid, Settlement::Fulfilled))
                }
                Some(zun_core::ManagedPromiseState::Rejected) => {
                    to_settle.push((pid, Settlement::Rejected))
                }
                _ => {}
            }
        }
        let state = &mut self.async_state;
        for (pid, settlement) in to_settle {
            state.scheduler.settle(&mut state.promises, pid, settlement);
        }
    }

    /// Advance the scheduler by one microtask: pull the next runnable
    /// continuation and either run its reaction (synchronously, settling the
    /// reaction's target) or hand back the woken `await` frame for the caller to
    /// resume. Reactions are drained in place; only frames cross back out,
    /// because resuming a frame re-enters the interpreter and may suspend again.
    pub(super) fn next_microstep(&mut self) -> Result<Microstep, super::RunError> {
        loop {
            // Pick up any host-driven heap settlement before asking what runs.
            self.reconcile_settlements();
            match self.async_state.scheduler.next() {
                Some(zun_sched::Ran::Continuation(cid)) => {
                    if self.async_state.reactions.contains_key(&cid) {
                        self.run_reaction(cid)?;
                        return Ok(Microstep::RanReaction);
                    }
                    if let Some(parked) = self.async_state.parked.remove(&cid) {
                        self.async_state.context = parked.context;
                        return Ok(Microstep::Frame(parked.frame));
                    }
                    // A woken id with no owner (cancelled or already taken):
                    // skip it and keep draining.
                    continue;
                }
                // Tasks (timers/macrotasks) are slice 4; ignore them here.
                Some(zun_sched::Ran::Task(_)) => continue,
                None => return Ok(Microstep::Idle),
            }
        }
    }

    /// The promise the single parked `await` frame is waiting on, if any.
    pub(super) fn parked_awaited_promise(&self) -> Option<Obj> {
        self.async_state
            .parked
            .values()
            .find_map(|parked| match parked.frame.state {
                FrameState::Suspended { promise, .. } => Some(promise),
                FrameState::Runnable => None,
            })
    }

    /// Compact the heap while suspended interpreter frames are owned and
    /// stopped, rewriting their managed values during the forwarding pass.
    ///
    /// # Safety
    /// The caller must ensure no managed execution is active while this
    /// operation runs. The current interpreter is single-threaded, so this is
    /// an explicit opt-in boundary rather than an automatic GC policy.
    #[allow(dead_code)] // JIT<->interp bridge scaffolding
    pub(super) unsafe fn compact_suspended_frames(&mut self) -> Option<zun_gc::CompactionResult> {
        let mut roots = Vec::new();
        if let Some(frame) = self.suspended.as_ref() {
            frame.append_managed_roots(&mut roots);
        }
        if let Some(frame) = self.resume_frame.as_ref() {
            frame.append_managed_roots(&mut roots);
        }
        if roots.is_empty() {
            return None;
        }

        let types = self.types.clone();
        let mut rewrite = |relocation: &zun_gc::RelocationMap| {
            self.rewrite_suspended_frames(relocation);
        };
        Some(zun_gc::with_current_heap_mut(|heap| unsafe {
            heap.compact_with_relocation(
                &mut roots,
                &|type_rid| types.reference_slots(type_rid),
                &mut rewrite,
            )
        }))
    }
}

/// A link in the chain of suspended caller frames, used to find precise GC
/// roots.
pub(super) struct RootLink<'a> {
    pub(super) stack: *mut [Value],
    pub(super) locals: *mut [Value],
    pub(super) parent: Option<&'a RootLink<'a>>,
    pub(super) marks: RootMarks,
}

/// The last root walk and the last relocation that visited an activation. Each
/// call into compiled code registers its whole caller chain (see
/// [`RootLink::park`]), so a deep stack is reached once per such call; whoever
/// comes second stops, the rest of the chain having been visited with it.
#[derive(Default)]
pub(super) struct RootMarks {
    reported: std::cell::Cell<u64>,
    relocated: std::cell::Cell<u64>,
}

/// A lifetime-erased pointer to the innermost [`RootLink`], published by the
/// interpreter for the duration of a native call.
///
/// A static call site builds a `RootLink` over the caller's stack and locals
/// and threads it into the callee, so a collection taken inside the callee
/// sees the whole frame chain. A native cannot: when it re-enters a managed
/// callee - a `forEach` or `sort` callback, a method reached through a dynamic
/// member - it has no link of its own and passes `None`. The calling
/// activation was then neither a GC root nor rewritten after a moving
/// collection, so anything held only by the caller's locals was freed by the
/// first collection the callee triggered, and anything that survived through
/// another root was relocated while the caller kept the stale address.
///
/// Erasing the lifetime is what lets the link live in a field instead of
/// being threaded through every native signature. It is sound because the
/// pointer is only ever read while the [`NativeLinkScope`] that published it
/// is alive, and that interval is strictly inside the activation it points at.
pub(super) type ErasedRootLink = *const RootLink<'static>;

/// Restores the previously published link when it drops, so a nested native
/// call cannot leave a stale one behind on any return path - including the
/// error paths a `?` takes.
pub(super) struct NativeLinkScope {
    slot: *mut Option<ErasedRootLink>,
    previous: Option<ErasedRootLink>,
}

impl NativeLinkScope {
    /// # Safety
    /// `slot` must point at the live `native_link` field of the interpreter
    /// that created this scope, and `link` must outlive the scope.
    pub(super) unsafe fn enter(slot: *mut Option<ErasedRootLink>, link: &RootLink<'_>) -> Self {
        let previous = unsafe { *slot };
        unsafe { *slot = Some(link as *const RootLink<'_> as ErasedRootLink) };
        Self { slot, previous }
    }
}

impl Drop for NativeLinkScope {
    fn drop(&mut self) {
        unsafe { *self.slot = self.previous };
    }
}

impl<'a> RootLink<'a> {
    /// Read the frame roots while the linked activation remains live.
    pub(super) unsafe fn append_roots(&self, roots: &mut Vec<Obj>) {
        let mut next = Some(self);
        while let Some(link) = next {
            unsafe { super::roots::collect_frame_roots(&*link.stack, &*link.locals, roots) };
            next = link.parent;
        }
    }

    /// Register this activation and its callers with the collector while
    /// compiled code runs, which may collect without knowing of them. Only a
    /// pointer is registered: the chain is walked when a collection happens, not
    /// on every call, whose cost would grow with the depth of the stack.
    ///
    /// # Safety
    /// The linked activations must stay suspended until the scope drops, and
    /// their values be reached only through the link.
    pub(super) unsafe fn park(&self) -> zun_gc::ExternalRootScope {
        unsafe fn append(owner: *mut (), roots: &mut Vec<Obj>) {
            let pass = zun_gc::native_root_pass();
            let mut next = Some(unsafe { &*(owner as *const RootLink<'_>) });
            while let Some(link) = next {
                if link.marks.reported.replace(pass) == pass {
                    return;
                }
                unsafe { super::roots::collect_frame_roots(&*link.stack, &*link.locals, roots) };
                next = link.parent;
            }
        }
        unsafe fn rewrite(owner: *mut (), relocation: &zun_gc::RelocationMap) {
            unsafe { (*(owner as *const RootLink<'_>)).rewrite_managed_references(relocation) };
        }
        let owner = std::ptr::from_ref(self).cast_mut().cast();
        unsafe { zun_gc::ExternalRootScope::enter(owner, append, rewrite) }
    }

    /// Rewrite every linked activation after a moving collection, each once.
    pub(super) unsafe fn rewrite_managed_references(
        &self,
        relocation: &zun_gc::RelocationMap,
    ) -> usize {
        let mut rewritten = 0;
        let mut next = Some(self);
        while let Some(link) = next {
            if link.marks.relocated.replace(relocation.id()) == relocation.id() {
                break;
            }
            unsafe {
                rewritten += Value::rewrite_managed_references(&mut *link.stack, relocation);
                rewritten += Value::rewrite_managed_references(&mut *link.locals, relocation);
            }
            next = link.parent;
        }
        rewritten
    }
}

/// Explicit interpreter activation record. Keeping the resumable pieces
/// together is the first step toward async suspension; the synchronous loop
/// still owns and advances one frame at a time for now.
#[derive(Debug)]
pub(super) struct ExecutionFrame {
    pub(super) method_rid: u32,
    pub(super) pc: usize,
    pub(super) stack: Vec<Value>,
    pub(super) locals: Vec<Value>,
    pub(super) state: FrameState,
    pub(super) parent: Option<Box<ExecutionFrame>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FrameState {
    Runnable,
    Suspended { promise: Obj, resume_pc: usize },
}

/// Result of advancing the scheduler by one microtask via
/// [`Interp::next_microstep`].
pub(super) enum Microstep {
    /// A reaction ran to completion in place; keep draining.
    RanReaction,
    /// An `await` frame woke and must be resumed by the caller.
    Frame(ExecutionFrame),
    /// Nothing is runnable.
    Idle,
}

/// Internal outcome used by the resumable interpreter boundary.
pub(super) enum ExecutionOutcome {
    Complete(Value),
    Suspended(ExecutionFrame),
    Thrown(Value),
    Fault(super::RunError),
}

impl ExecutionOutcome {
    pub(super) fn from_result(result: Result<Value, super::RunError>) -> Self {
        match result {
            Ok(value) => Self::Complete(value),
            Err(super::RunError::Thrown(value)) => Self::Thrown(value),
            Err(error) => Self::Fault(error),
        }
    }

    #[allow(dead_code)] // JIT<->interp bridge scaffolding
    pub(super) fn into_result(self) -> Result<Value, super::RunError> {
        match self {
            Self::Complete(value) => Ok(value),
            Self::Thrown(value) => Err(super::RunError::Thrown(value)),
            Self::Fault(error) => Err(error),
            Self::Suspended(_) => Err(super::RunError::Malformed(
                "suspended execution cannot cross the synchronous boundary".into(),
            )),
        }
    }
}

impl ExecutionFrame {
    pub(super) fn new(method_rid: u32, locals: Vec<Value>) -> Self {
        Self {
            method_rid,
            pc: 0,
            stack: Vec::new(),
            locals,
            state: FrameState::Runnable,
            parent: None,
        }
    }

    pub(super) fn snapshot(method_rid: u32, pc: usize, stack: &[Value], locals: &[Value]) -> Self {
        Self {
            method_rid,
            pc,
            stack: stack.to_vec(),
            locals: locals.to_vec(),
            state: FrameState::Runnable,
            parent: None,
        }
    }

    pub(super) fn suspend(&mut self, promise: Obj, resume_pc: usize) {
        self.state = FrameState::Suspended { promise, resume_pc };
    }

    #[allow(dead_code)] // JIT<->interp bridge scaffolding
    pub(super) fn resume(&mut self) -> Option<Obj> {
        let FrameState::Suspended { promise, resume_pc } = self.state else {
            return None;
        };
        self.pc = resume_pc;
        self.state = FrameState::Runnable;
        Some(promise)
    }

    /// Rewrite all managed values in this owned frame and its caller chain.
    pub(super) fn rewrite_managed_references(
        &mut self,
        relocation: &zun_gc::RelocationMap,
    ) -> usize {
        let mut rewritten = Value::rewrite_managed_references(&mut self.stack, relocation);
        rewritten += Value::rewrite_managed_references(&mut self.locals, relocation);
        if let FrameState::Suspended { promise, .. } = &mut self.state {
            let relocated = relocation.relocate(*promise);
            if relocated != *promise {
                *promise = relocated;
                rewritten += 1;
            }
        }
        if let Some(parent) = self.parent.as_mut() {
            rewritten += parent.rewrite_managed_references(relocation);
        }
        rewritten
    }

    pub(super) fn append_managed_roots(&self, roots: &mut Vec<Obj>) {
        super::roots::collect_frame_roots(&self.stack, &self.locals, roots);
        if let FrameState::Suspended { promise, .. } = self.state {
            roots.push(promise);
        }
        if let Some(parent) = self.parent.as_ref() {
            parent.append_managed_roots(roots);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::RunError;

    #[test]
    fn frame_preserves_resume_pc_and_promise_identity() {
        let promise = unsafe { Obj::from_addr(0x1000usize as *mut u64) };
        let mut frame = ExecutionFrame::new(7, vec![Value::Void]);
        frame.suspend(promise, 42);
        assert_eq!(
            frame.state,
            FrameState::Suspended {
                promise,
                resume_pc: 42
            }
        );
        assert_eq!(frame.resume(), Some(promise));
        assert_eq!(frame.pc, 42);
        assert_eq!(frame.state, FrameState::Runnable);
    }

    #[test]
    fn execution_outcome_can_own_a_suspended_frame() {
        let frame = ExecutionFrame::new(3, vec![Value::Void]);
        let outcome = ExecutionOutcome::Suspended(frame);
        assert!(matches!(outcome, ExecutionOutcome::Suspended(_)));
    }

    #[test]
    fn execution_outcome_adapts_existing_sync_results() {
        let outcome = ExecutionOutcome::from_result(Ok(Value::Bool(true)));
        assert!(matches!(
            outcome,
            ExecutionOutcome::Complete(Value::Bool(true))
        ));
        let result = ExecutionOutcome::from_result(Err(RunError::BadToken)).into_result();
        assert!(matches!(result, Err(RunError::BadToken)));
    }

    #[test]
    fn moving_collection_rewrites_owned_frame_chains() {
        let old = unsafe { Obj::from_addr(0x1000usize as *mut u64) };
        let new = unsafe { Obj::from_addr(0x2000usize as *mut u64) };
        let mut relocation = zun_gc::RelocationMap::new();
        relocation.insert(old, new);

        let mut frame = ExecutionFrame::new(1, vec![Value::Object(old)]);
        frame.stack.push(Value::Any(zun_core::Any::object(0x1000)));
        frame.parent = Some(Box::new(ExecutionFrame::new(2, vec![Value::Object(old)])));

        assert_eq!(frame.rewrite_managed_references(&relocation), 3);
        assert!(matches!(frame.locals[0], Value::Object(object) if object == new));
        assert!(matches!(frame.stack[0], Value::Any(any) if any.as_object() == Some(0x2000)));
        assert!(
            matches!(frame.parent.as_ref().unwrap().locals[0], Value::Object(object) if object == new)
        );
    }

    #[test]
    fn moving_collection_rewrites_suspended_promise() {
        let old = unsafe { Obj::from_addr(0x3000usize as *mut u64) };
        let new = unsafe { Obj::from_addr(0x4000usize as *mut u64) };
        let mut relocation = zun_gc::RelocationMap::new();
        relocation.insert(old, new);
        let mut frame = ExecutionFrame::new(1, vec![]);
        frame.suspend(old, 9);

        let mut roots = Vec::new();
        frame.append_managed_roots(&mut roots);
        assert_eq!(roots, vec![old]);
        assert_eq!(frame.rewrite_managed_references(&relocation), 1);
        assert!(matches!(frame.state, FrameState::Suspended { promise, .. } if promise == new));
    }

    #[test]
    fn moving_collection_rewrites_a_pending_timers_callback() {
        // A timer callback (and any forwarded arg) is a GC root held by the
        // timer heap; a moving collection while it is pending must relocate it.
        let old = unsafe { Obj::from_addr(0x5000usize as *mut u64) };
        let new = unsafe { Obj::from_addr(0x6000usize as *mut u64) };
        let mut relocation = zun_gc::RelocationMap::new();
        relocation.insert(old, new);

        let mut state = AsyncState::default();
        state.timers.entries.push(TimerEntry {
            task: TaskId(0),
            due: 10,
            seq: 0,
            period: None,
            callback: Value::Object(old),
            args: vec![Value::Object(old)],
        });

        let rewritten = state.rewrite_after_move(&relocation);
        assert_eq!(rewritten, 2, "both the callback and its arg are rewritten");
        assert!(matches!(state.timers.entries[0].callback, Value::Object(object) if object == new));
        assert!(matches!(state.timers.entries[0].args[0], Value::Object(object) if object == new));
    }

    fn link_over<'a>(
        stack: &'a mut [Value],
        locals: &'a mut [Value],
        parent: Option<&'a RootLink<'a>>,
    ) -> RootLink<'a> {
        RootLink {
            stack: std::ptr::from_mut(stack),
            locals: std::ptr::from_mut(locals),
            parent,
            marks: Default::default(),
        }
    }

    #[test]
    fn a_linked_caller_frame_contributes_its_roots() {
        // Why the parent matters at all: without the link, a collection taken
        // in the callee sees only the callee's own values.
        let mut caller_stack = [Value::Any(zun_core::Any::object(0x1000))];
        let mut caller_locals = [Value::Any(zun_core::Any::object(0x2000))];
        let caller = link_over(&mut caller_stack, &mut caller_locals, None);
        let mut callee_stack = [Value::Any(zun_core::Any::object(0x3000))];
        let mut callee_locals: [Value; 0] = [];
        let callee = link_over(&mut callee_stack, &mut callee_locals, Some(&caller));

        let mut roots = Vec::new();
        unsafe { callee.append_roots(&mut roots) };
        let mut addresses: Vec<usize> = roots.iter().map(|root| root.addr() as usize).collect();
        addresses.sort_unstable();
        assert_eq!(addresses, vec![0x1000, 0x2000, 0x3000]);
    }

    #[test]
    fn a_native_link_scope_restores_the_previous_link() {
        // Nesting is the whole contract: a native that calls a native must not
        // leave the inner activation published once it returns, or a later
        // dispatch would root a frame that is gone.
        let mut slot: Option<ErasedRootLink> = None;
        let mut outer_stack: [Value; 0] = [];
        let mut outer_locals: [Value; 0] = [];
        let outer = link_over(&mut outer_stack, &mut outer_locals, None);
        let outer_address = &outer as *const RootLink<'_> as usize;
        {
            let _outer_scope = unsafe { NativeLinkScope::enter(&mut slot, &outer) };
            assert_eq!(slot.map(|link| link as usize), Some(outer_address));
            let mut inner_stack: [Value; 0] = [];
            let mut inner_locals: [Value; 0] = [];
            let inner = link_over(&mut inner_stack, &mut inner_locals, Some(&outer));
            let inner_address = &inner as *const RootLink<'_> as usize;
            {
                let _inner_scope = unsafe { NativeLinkScope::enter(&mut slot, &inner) };
                assert_eq!(slot.map(|link| link as usize), Some(inner_address));
            }
            assert_eq!(
                slot.map(|link| link as usize),
                Some(outer_address),
                "the inner scope restored the outer activation"
            );
        }
        assert_eq!(slot, None, "nothing stays published after the last scope");
    }
}

#[cfg(test)]
mod bridge_tests {
    use super::AsyncState;

    #[test]
    fn a_dead_bridge_key_never_displaces_a_promise_that_moved_onto_its_address() {
        // Nothing roots a bridge key, so a bridged promise that dies leaves its
        // entry at an address that is never relocated. A live promise can then
        // move onto exactly that address.
        let mut state = AsyncState::default();
        let dead = state.promises.create();
        let live = state.promises.create();
        state.pid_by_obj.insert(0x2000, (dead, 11));
        state.pid_by_obj.insert(0x1000, (live, 22));

        let mut relocation = zun_gc::RelocationMap::new();
        relocation.insert_addresses(0x1000, 0x2000);
        state.rewrite_after_move(&relocation);

        assert_eq!(state.pid_by_obj.get(&0x2000), Some(&(live, 22)));
        assert_eq!(state.pid_by_obj.get(&0x1000), None);
    }
}

/// The boundary between a module's lexical scope and generated global code.
///
/// A module-level `let`/`const`/`var` is mirrored onto the realm global object
/// so the module's own functions can read it, but it is a *lexical* binding:
/// code compiled from a string (`Function`, an indirect `eval`) runs in the
/// global scope and must not see it. Generated methods are always linked after
/// the module's own, so a method rid at or past the first linked one identifies
/// generated code, and the names recorded here are hidden from its identifier
/// lookups.
#[derive(Debug, Default)]
pub(super) struct GlobalCodeScope {
    /// The rid of the first method ever linked from a compiled string.
    pub(super) first_generated_rid: Option<u32>,
}

impl Interp<'_> {
    /// Whether the method was compiled from a string.
    pub(super) fn is_generated_method(&self, rid: u32) -> bool {
        self.global_code.first_generated_rid.is_some_and(|first| rid >= first)
    }

    /// Whether the innermost running method was compiled from a string: the
    /// module's bindings are out of its scope.
    fn runs_generated_code(&self) -> bool {
        self.global_code.first_generated_rid.is_some_and(|first| {
            self.call_stack
                .last()
                .is_some_and(|frame| frame.method_rid >= first)
        })
    }

    /// The value of a name no enclosing function binds: a binding of the
    /// module, or a property of the realm global, whose accessor runs.
    pub(super) fn read_free_name(&mut self, name: &str) -> Result<Option<Value>, RunError> {
        let of_module = !self.runs_generated_code();
        let (found, accessor) = zun_gc::with_current_heap_mut(|heap| {
            let global = heap.global_object();
            let module = heap.module_scope();
            let own = |object| {
                heap.dynamic_get(object, name)
                    .map(Value::Any)
                    .or_else(|| heap.dynamic_get_function(object, name).map(Value::Function))
            };
            let found = of_module.then(|| own(module)).flatten();
            let accessor = found.is_none() && heap.dynamic_is_accessor(global, name);
            let found = if accessor { None } else { found.or_else(|| own(global)) };
            (found, accessor.then_some(global))
        });
        match accessor {
            Some(global) => self.dynamic_member_get(global, name).map(Some),
            None => Ok(found),
        }
    }

    /// `name = value` where no enclosing scope binds `name`.
    pub(super) fn assign_free_name(
        &mut self,
        name: &str,
        value: Value,
        strict: bool,
    ) -> Result<Value, RunError> {
        let (global, exists) = zun_gc::with_current_heap_mut(|heap| {
            let global = heap.global_object();
            let exists = heap.dynamic_descriptor(global, name).is_some()
                || heap.dynamic_get_function(global, name).is_some();
            (global, exists)
        });
        if !exists && strict {
            return Err(RunError::Native(format!("ReferenceError: {name} is not defined")));
        }
        if let Some(message) = self.member_store_refusal(global, name) {
            return if strict {
                Err(RunError::Native(message))
            } else {
                Ok(value)
            };
        }
        match self.store_beyond_own_table(global, name, &value)? {
            crate::dyn_member::StoreTaken::No => {}
            crate::dyn_member::StoreTaken::Refused(message) if strict => {
                return Err(RunError::Native(message));
            }
            _ => return Ok(value),
        }
        if let Value::Function(handle) = value {
            zun_gc::with_current_heap_mut(|heap| {
                heap.dynamic_set_function(global, name.to_owned(), handle);
            });
            return Ok(value);
        }
        let stored = zun_gc::with_current_heap_mut(|heap| value.box_any(heap))
            .ok_or(RunError::BadToken)?;
        zun_gc::with_current_heap_mut(|heap| heap.dynamic_assign(global, name.to_owned(), stored));
        Ok(value)
    }
}
