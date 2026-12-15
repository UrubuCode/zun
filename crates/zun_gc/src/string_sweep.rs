//! The string sweep: mark every handle that can still be used, free the rest.
//!
//! Sources of liveness, in the order they are marked:
//!
//! 1. the explicit roots the caller passes (its frames, side tables, the handle
//!    a thunk is about to return);
//! 2. every string slot of the heap ([`Heap::mark_heap_strings`]);
//! 3. the providers and raw ranges registered in `string_roots`;
//! 4. the native stack and callee-saved registers, conservatively
//!    (`stack_scan`).
//!
//! The sweep needs no object roots and no published frame: handles do not move,
//! and anything that merely looks like a handle is kept. That is also why it may
//! run from a host thunk called by compiled code, provided the scan covers the
//! compiled frames below the thunk, which it does (they are on the same stack).

use super::stack_scan::{scan_native_stack, STACK_SCAN_SUPPORTED};
use super::string_roots::{collect_provider_roots, string_sweep_inhibited, visit_ranges};
use super::strings::StringSweepStats;
use super::*;

impl Heap {
    /// Publish the string-field layout of a module type: the slots of an object
    /// of `type_rid` that hold a string-table handle. A type with no layout is
    /// scanned conservatively.
    ///
    /// Layouts are merged by union: two modules that share a heap and reuse a
    /// type RID end up with the slots of both, which can only over-retain.
    pub fn register_string_slots(&mut self, type_rid: u32, slots: Vec<usize>) {
        let merged: Vec<usize> = match self.string_slots.get(&type_rid) {
            Some(existing) => {
                let mut merged: Vec<usize> = existing.to_vec();
                for slot in slots {
                    if !merged.contains(&slot) {
                        merged.push(slot);
                    }
                }
                merged.sort_unstable();
                merged
            }
            None => slots,
        };
        self.string_slots.insert(type_rid, std::rc::Rc::from(merged));
    }

    /// Whether the layouts registered under `key` (one module's type system) are
    /// already published, so a caller can skip rebuilding them.
    pub fn string_layouts_registered(&self, key: u64) -> bool {
        if self.last_string_layout_key.get() == Some(key) {
            return true;
        }
        let present = self.string_layout_keys.contains(&key);
        if present {
            self.last_string_layout_key.set(Some(key));
        }
        present
    }

    /// Publish one module's string layouts under `key`. Every interpreter and
    /// JIT entry that can allocate objects of the module's types calls this
    /// first, so no object exists whose layout the sweep does not know.
    pub fn register_string_layouts(
        &mut self,
        key: u64,
        layouts: impl IntoIterator<Item = (u32, Vec<usize>)>,
    ) {
        if !self.string_layout_keys.insert(key) {
            return;
        }
        for (type_rid, slots) in layouts {
            self.register_string_slots(type_rid, slots);
        }
    }

    /// Whether a string sweep is warranted and possible right now: enough text
    /// was interned since the last sweep, no inhibit guard is held, and this
    /// target can scan its stack.
    pub fn string_sweep_due(&self) -> bool {
        STACK_SCAN_SUPPORTED && self.strings.due() && !string_sweep_inhibited()
    }

    /// Whether interning has made a sweep due, ignoring whether one may run.
    pub fn string_sweep_wanted(&self) -> bool {
        self.strings.due()
    }

    /// Whether this target can scan its stack at all (the sweep is a no-op
    /// otherwise).
    pub fn string_sweep_supported() -> bool {
        STACK_SCAN_SUPPORTED
    }

    /// Turn verification of string handles on or off for this heap: a freed
    /// slot is held back from reuse for a few sweeps and a read of a freed
    /// handle panics. Default: `ZUN_GC_VERIFY=1`, or a debug build.
    pub fn set_verify_strings(&mut self, verify: bool) {
        self.strings.set_verify(verify);
    }

    /// Sweep the string table at every opportunity (`ZUN_GC_STRESS`): a sweep is
    /// due after any interning.
    pub fn set_stress_strings(&mut self, stress: bool) {
        self.strings.set_stress(stress);
    }

    /// Free every string no root can reach. `roots` are the handles the caller
    /// holds that nothing else describes. Returns `None` (and frees nothing)
    /// when a sweep is not permitted: an inhibit guard is held, or the native
    /// stack cannot be scanned on this target.
    pub fn sweep_strings(&mut self, roots: &[u32]) -> Option<StringSweepStats> {
        if string_sweep_inhibited() || !STACK_SCAN_SUPPORTED {
            return None;
        }
        self.sweep_strings_inner(roots, true)
    }

    /// The sweep with the native-stack scan optional, so a unit test can tell
    /// "reachable only from this container" from "also still in a local".
    pub(crate) fn sweep_strings_inner(
        &mut self,
        roots: &[u32],
        scan_stack: bool,
    ) -> Option<StringSweepStats> {
        // The providers run first: they only read, and a failure to bound the
        // stack must leave the table untouched.
        let mut provided = Vec::new();
        if !collect_provider_roots(&mut provided) {
            return None;
        }

        self.strings.begin_mark();
        for &handle in roots.iter().chain(&provided) {
            self.strings.mark(handle);
        }
        self.mark_heap_strings();
        visit_ranges(&mut |unit| self.strings.mark(unit));
        let mut stack_units = 0;
        if scan_stack {
            let strings = &mut self.strings;
            match scan_native_stack(&mut |unit| strings.mark(unit)) {
                Some(units) => stack_units = units,
                // Bounds unavailable: nothing was freed yet, so back out.
                None => return None,
            }
        }
        Some(self.strings.finish_sweep(stack_units, self.records.len()))
    }
}

impl Heap {
    /// Intern `text` on behalf of compiled code and, when enough has been
    /// interned since the last sweep, sweep before returning.
    ///
    /// This is the trigger of a compiled string loop, which allocates no object
    /// and so never reaches an object safepoint. The new handle is kept as an
    /// explicit root because it exists only in the thunk's return register. The
    /// thunk must have finished reading its operands (they were cloned out of
    /// the table or converted to Rust strings), since their handles may be dead
    /// by now. The sweep scans the native stack, so every compiled frame below
    /// the thunk is covered, and it is refused while an interpreter below cannot
    /// vouch for its own frames (see [`StringRootScope`](crate::StringRootScope)).
    pub fn intern_string_for_compiled(&mut self, text: impl Into<zun_core::ZStr>) -> u32 {
        let handle = self.intern_string(text);
        if self.string_sweep_due() {
            self.sweep_strings(&[handle]);
        }
        handle
    }
}
