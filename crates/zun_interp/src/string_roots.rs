//! String-handle roots held by the interpreter, for the string sweep.
//!
//! A handle is held in a [`Value::Any`] carrying the `String` tag (a plain
//! [`Value::Str`] owns its text through an `Rc` and has no handle). This module
//! is the string counterpart of `roots.rs`: it visits the same frames and side
//! tables, so a holder added to one is visible from the other.
//!
//! When may the interpreter sweep? Everything it can enumerate is a root, but a
//! native that re-entered the interpreter may keep handles in a `Vec` nobody
//! knows about. So an interpreter sweeps only while it is *pure*: no native link
//! is published and every activation on the Rust stack is one of the chain of
//! frames it can walk (`call_stack` has exactly the chain's depth). Anything
//! else leaves the strings allocated.

use super::state::{ExecutionFrame, Interp, ReactionKind, RootLink};
use super::Value;

thread_local! {
    /// Safepoint polls to skip before the next attempt after a refused sweep,
    /// so a loop inside a native does not re-measure the chain on every poll.
    static RETRY_AFTER: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Safepoint polls to wait after a refused sweep before asking again.
const RETRY_INTERVAL: u32 = 256;

/// The handle a value carries, if any.
pub(crate) fn push_value(value: &Value, out: &mut Vec<u32>) {
    if let Value::Any(any) = value {
        if let Some(handle) = any.as_string() {
            out.push(handle);
        }
    }
}

pub(crate) fn push_values(values: &[Value], out: &mut Vec<u32>) {
    for value in values {
        push_value(value, out);
    }
}

impl RootLink<'_> {
    /// Handles in this activation and every ancestor.
    pub(super) unsafe fn append_string_roots(&self, out: &mut Vec<u32>) {
        unsafe {
            push_values(&*self.stack, out);
            push_values(&*self.locals, out);
        }
        if let Some(parent) = self.parent {
            unsafe { parent.append_string_roots(out) };
        }
    }

    /// Number of activations from this link to the outermost.
    pub(super) fn chain_len(link: Option<&RootLink<'_>>) -> usize {
        let mut length = 0;
        let mut cursor = link;
        while let Some(frame) = cursor {
            length += 1;
            cursor = frame.parent;
        }
        length
    }
}

impl ExecutionFrame {
    /// Handles in this frame and its owned caller chain.
    pub(super) fn append_string_roots(&self, out: &mut Vec<u32>) {
        push_values(&self.stack, out);
        push_values(&self.locals, out);
        if let Some(parent) = self.parent.as_ref() {
            parent.append_string_roots(out);
        }
    }
}

fn reaction_kind_values(kind: &ReactionKind, out: &mut Vec<u32>) {
    // Exhaustive on purpose: a new variant must say where its values live.
    match kind {
        ReactionKind::Then {
            on_fulfilled,
            on_rejected,
        } => {
            for value in [on_fulfilled, on_rejected].into_iter().flatten() {
                push_value(value, out);
            }
        }
        ReactionKind::Finally { on_finally } => {
            if let Some(value) = on_finally {
                push_value(value, out);
            }
        }
        ReactionKind::FinallyPass { original } => push_value(original, out),
        ReactionKind::Combinator { .. } => {}
        ReactionKind::ThenableJob { thenable, then } => {
            push_value(thenable, out);
            push_value(then, out);
        }
        ReactionKind::AsyncStep { generator } => push_value(generator, out),
        ReactionKind::Microtask { callback } => push_value(callback, out),
    }
}

impl<'a> Interp<'a> {
    /// Handles held by this interpreter outside the executing frames: frames in
    /// transit, the async side tables, class field defaults, the thread-local
    /// hand-off slots of the generator protocol, and whatever the tiering hook
    /// retains.
    pub(super) fn append_owned_string_roots(&self, out: &mut Vec<u32>) {
        for frame in [self.suspended.as_ref(), self.resume_frame.as_ref()]
            .into_iter()
            .flatten()
        {
            frame.append_string_roots(out);
        }
        if let Some(value) = self.yielded.as_ref() {
            push_value(value, out);
        }
        for parked in self.async_state.parked.values() {
            parked.frame.append_string_roots(out);
        }
        for context in self.async_state.contexts() {
            push_value(context, out);
        }
        for reaction in self.async_state.reactions.values() {
            push_value(&reaction.source, out);
            push_value(&reaction.target, out);
            reaction_kind_values(&reaction.kind, out);
        }
        for aggregate in &self.async_state.aggregates {
            push_value(&aggregate.target, out);
            push_value(&aggregate.holder, out);
        }
        for timer in self.async_state.timers.entries.iter().chain(&self.async_state.timers.firing) {
            push_value(&timer.callback, out);
            push_values(&timer.args, out);
        }
        for value in self.class_field_defaults.values() {
            push_value(value, out);
        }
        for slot in [
            &super::unwind::GENERATOR_RETURN_VALUE,
            &super::unwind::GENERATOR_THROW_PENDING,
            &super::unwind::GENERATOR_SENT,
        ] {
            slot.with(|cell| {
                if let Ok(value) = cell.try_borrow() {
                    if let Some(value) = value.as_ref() {
                        push_value(value, out);
                    }
                }
            });
        }
        if let Some(hook) = self.hook {
            hook.append_string_roots(out);
        }
    }

    /// Whether every Rust activation above this point is one this interpreter
    /// can walk: no native link is published, and the activations it knows about
    /// (`call_stack`) are exactly the ones in the chain it was handed.
    /// `callers` is the number of frames in the caller chain, not counting an
    /// activation that is itself executing.
    pub(super) fn string_roots_are_complete(&self, callers: usize, executing: bool) -> bool {
        self.native_link.is_none() && self.call_stack.len() == callers + usize::from(executing)
    }

    /// Publish this module's string layouts to the current heap, once per module.
    /// Every entry that can allocate an object of the module's types calls this
    /// first, so the sweep never meets an object whose layout it does not know.
    pub(super) fn publish_string_layouts(&self) {
        // Keyed on this type system's process-unique id, never on the module's
        // address: see `zun_types::TypeSystem::id` for the ABA hazard the
        // address scheme had.
        let key = self.types.id();
        let Some(heap) = zun_gc::current_heap_ptr() else {
            return;
        };
        // SAFETY: the pointer is the installed heap, valid for this thread's scope.
        let heap = unsafe { &mut *heap };
        if heap.string_layouts_registered(key) {
            return;
        }
        let layouts = (1..=self.types.len() as u32)
            .map(|type_rid| (type_rid, self.types.string_slots(type_rid).to_vec()));
        heap.register_string_layouts(key, layouts);
    }

    /// Sweep the string table from an interpreter safepoint when enough was
    /// interned since the last sweep and the interpreter can account for every
    /// handle it holds. Quietly does nothing otherwise.
    pub(super) fn maybe_sweep_strings(
        &self,
        stack: &[Value],
        locals: &[Value],
        parent: Option<&RootLink>,
    ) {
        if RETRY_AFTER.with(|cell| {
            let left = cell.get();
            cell.set(left.saturating_sub(1));
            left > 0
        }) {
            return;
        }
        let refuse = || RETRY_AFTER.with(|cell| cell.set(RETRY_INTERVAL));
        if zun_gc::string_sweep_inhibited()
            || !self.string_roots_are_complete(RootLink::chain_len(parent), true)
        {
            return refuse();
        }
        let mut roots = Vec::new();
        push_values(stack, &mut roots);
        push_values(locals, &mut roots);
        if let Some(link) = parent {
            // SAFETY: the chain is live: its frames are suspended callers of this one.
            unsafe { link.append_string_roots(&mut roots) };
        }
        self.append_owned_string_roots(&mut roots);
        let ran = zun_gc::with_current_heap_mut(|heap| heap.sweep_strings(&roots).is_some());
        if !ran {
            refuse();
        }
    }
}

/// What an interpreter parks while it hands control to compiled code.
pub(crate) struct ParkedChain {
    pub(crate) interp: *const Interp<'static>,
    pub(crate) args: *const [Value],
    pub(crate) locals: *const [Value],
    pub(crate) parent: Option<*const RootLink<'static>>,
    /// Whether the activation that parked is itself an interpreter activation
    /// (an OSR transfer) rather than a call about to be made (a dispatch).
    pub(crate) executing: bool,
}

/// Provider for [`zun_gc::StringRootScope`]: the parked interpreter's frames and
/// tables, or a refusal when it is not in a state it can vouch for.
///
/// # Safety
/// `owner` must be a live `ParkedChain` whose pointers are valid.
pub(crate) unsafe fn append_parked_chain(owner: *mut (), out: &mut Vec<u32>) -> bool {
    let chain = unsafe { &*(owner as *const ParkedChain) };
    let interp = unsafe { &*chain.interp };
    let parent = chain.parent.map(|link| unsafe { &*link });
    // Compiled code runs the callee, so for a dispatch the chain it was handed is
    // the whole of what is on the Rust stack; for an OSR transfer the executing
    // activation counts too.
    if !interp.string_roots_are_complete(RootLink::chain_len(parent), chain.executing) {
        return false;
    }
    unsafe {
        push_values(&*chain.args, out);
        push_values(&*chain.locals, out);
    }
    if let Some(link) = parent {
        unsafe { link.append_string_roots(out) };
    }
    interp.append_owned_string_roots(out);
    true
}
