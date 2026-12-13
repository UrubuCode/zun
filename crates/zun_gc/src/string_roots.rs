//! Roots of the string sweep that live outside the heap.
//!
//! Three registries, all thread-local like the heap itself:
//!
//! * [`StringRootScope`]: a provider callback, called only when a sweep runs.
//!   An interpreter parks one while it hands control to compiled code, so the
//!   values its suspended frames hold stay reachable without being copied on
//!   every call.
//! * [`ConservativeRangeScope`]: a buffer of raw words (a packed argument or
//!   OSR local buffer) scanned for anything that looks like a handle. These
//!   buffers are heap-allocated `Vec<u64>`s, so the native stack scan cannot see
//!   them.
//! * [`StringSweepInhibit`]: a depth counter. While it is nonzero no sweep runs.
//!   Held across code that keeps handles in places no registry describes (a
//!   native that re-entered the interpreter, with its intermediates in a `Vec`).
//!   A string that cannot be proven reachable is never freed rather than guessed.

use std::cell::{Cell, RefCell};

/// Append every string handle `owner` keeps alive to `out`. Called from inside a
/// sweep: it must not touch the heap or any registry in this module.
///
/// Answers whether the owner can vouch for its handles. `false` means "I hold
/// some I cannot enumerate right now" (an interpreter nested in a native that
/// keeps intermediates in a `Vec`): the sweep is refused, so nothing is freed on
/// a guess.
pub type StringRootAppend = unsafe fn(owner: *mut (), out: &mut Vec<u32>) -> bool;

thread_local! {
    static NEXT_ID: Cell<usize> = const { Cell::new(1) };
    static PROVIDERS: RefCell<Vec<(usize, *mut (), StringRootAppend)>> =
        const { RefCell::new(Vec::new()) };
    static RANGES: RefCell<Vec<(usize, *const u32, usize)>> = const { RefCell::new(Vec::new()) };
    static INHIBIT: Cell<u32> = const { Cell::new(0) };
}

fn next_id() -> usize {
    NEXT_ID.with(|next| {
        let id = next.get();
        next.set(id.wrapping_add(1));
        id
    })
}

/// A registered string-root provider; unregisters on drop.
#[derive(Debug)]
pub struct StringRootScope {
    id: usize,
}

impl StringRootScope {
    /// # Safety
    /// `owner` must stay valid, and must not be mutated in a way the provider
    /// would race with, until the scope drops.
    pub unsafe fn enter(owner: *mut (), append: StringRootAppend) -> Self {
        let id = next_id();
        PROVIDERS.with(|providers| providers.borrow_mut().push((id, owner, append)));
        Self { id }
    }
}

impl Drop for StringRootScope {
    fn drop(&mut self) {
        PROVIDERS.with(|providers| {
            let mut providers = providers.borrow_mut();
            if let Some(index) = providers.iter().rposition(|entry| entry.0 == self.id) {
                providers.remove(index);
            }
        });
    }
}

/// A raw word buffer scanned conservatively by every sweep while registered.
#[derive(Debug)]
pub struct ConservativeRangeScope {
    id: usize,
}

impl ConservativeRangeScope {
    /// Register `len` words starting at `words`.
    ///
    /// # Safety
    /// The buffer must stay allocated, and must not be resized, until the scope
    /// drops.
    pub unsafe fn enter(words: *const u64, len: usize) -> Self {
        let id = next_id();
        RANGES.with(|ranges| ranges.borrow_mut().push((id, words.cast::<u32>(), len * 2)));
        Self { id }
    }

    /// Register a slice. The slice must not be reallocated while the scope lives.
    pub fn of(words: &[u64]) -> Self {
        // SAFETY: a shared slice is valid for the borrow, and the caller keeps it
        // alive and unmoved for the scope (documented above).
        unsafe { Self::enter(words.as_ptr(), words.len()) }
    }
}

impl Drop for ConservativeRangeScope {
    fn drop(&mut self) {
        RANGES.with(|ranges| ranges.borrow_mut().retain(|entry| entry.0 != self.id));
    }
}

/// While alive, string sweeps on this thread are refused.
#[derive(Debug)]
pub struct StringSweepInhibit {
    _private: (),
}

impl StringSweepInhibit {
    pub fn enter() -> Self {
        INHIBIT.with(|depth| depth.set(depth.get() + 1));
        Self { _private: () }
    }
}

impl Drop for StringSweepInhibit {
    fn drop(&mut self) {
        INHIBIT.with(|depth| depth.set(depth.get().saturating_sub(1)));
    }
}

/// Whether a [`StringSweepInhibit`] is held on this thread.
pub fn string_sweep_inhibited() -> bool {
    INHIBIT.with(|depth| depth.get() > 0)
}

/// Run every registered provider, appending to `out`. `false` when any provider
/// could not vouch for its handles.
pub(crate) fn collect_provider_roots(out: &mut Vec<u32>) -> bool {
    PROVIDERS.with(|providers| {
        let mut vouched = true;
        for &(_, owner, append) in providers.borrow().iter() {
            // SAFETY: the scope that registered the entry is still alive.
            vouched &= unsafe { append(owner, out) };
        }
        vouched
    })
}

/// Offer every 4-byte unit of every registered range to `visit`.
pub(crate) fn visit_ranges(visit: &mut dyn FnMut(u32)) {
    RANGES.with(|ranges| {
        for &(_, start, units) in ranges.borrow().iter() {
            for index in 0..units {
                // SAFETY: the scope keeps the buffer alive; a volatile read
                // tolerates padding bytes the optimizer knows nothing about.
                visit(unsafe { start.add(index).read_volatile() });
            }
        }
    });
}
