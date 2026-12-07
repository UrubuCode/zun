//! Current-heap registration shared by interpreter, JIT, and native calls.

use super::Heap;
use std::cell::Cell;

thread_local! {
    static CURRENT_HEAP: Cell<*mut Heap> = const { Cell::new(std::ptr::null_mut()) };
    /// Bumped whenever the current heap changes (a scope is entered or left),
    /// so a cache of heap-owned addresses can tell it belongs to another heap.
    static HEAP_EPOCH: Cell<u64> = const { Cell::new(1) };
    /// Chunk-pointer table of the current heap's static store (null with no
    /// heap). JIT code embeds this cell's address and loads the table through it
    /// on every inline static access, so compiled code is never bound to one
    /// heap -- only to the thread that built it, the same contract as the
    /// pending-exception slot.
    static CURRENT_STATICS: Cell<*const *mut ()> = const { Cell::new(std::ptr::null()) };
}

#[derive(Debug)]
pub struct HeapScope {
    prev: *mut Heap,
}

impl HeapScope {
    /// # Safety
    /// `heap` must remain valid and unmoved until this guard is dropped.
    pub unsafe fn enter(heap: *mut Heap) -> Self {
        let prev = CURRENT_HEAP.with(|cell| cell.replace(heap));
        bump_heap_epoch();
        set_current_statics(heap);
        Self { prev }
    }
}

impl Drop for HeapScope {
    fn drop(&mut self) {
        CURRENT_HEAP.with(|cell| cell.set(self.prev));
        bump_heap_epoch();
        set_current_statics(self.prev);
    }
}

fn set_current_statics(heap: *mut Heap) {
    let table = if heap.is_null() {
        std::ptr::null()
    } else {
        // SAFETY: a scope's heap pointer is valid while the scope is live.
        unsafe { (*heap).static_store.table_ptr().cast::<*mut ()>() }
    };
    CURRENT_STATICS.with(|cell| cell.set(table));
}

/// Address of this thread's current-statics cell (see `CURRENT_STATICS`).
/// Stable for the thread's life.
pub fn static_table_cell_addr() -> u64 {
    CURRENT_STATICS.with(|cell| cell.as_ptr() as u64)
}


/// Run `f` on the thread's current heap.
///
/// Inlined unconditionally. Without this the compiler leaves one out-of-line
/// instance per closure type -- 877 of them in the shipped binary -- and each
/// one costs a second call, a five-register frame, and the arguments spilled
/// and reloaded through memory on top of the work the thunk came to do. That
/// wrapper is about 1.0-1.7 ns of every reference store. The body is three
/// instructions once the panic is out of line, so inlining it leaves less code
/// at the call site than the call sequence it replaces.
#[inline(always)]
pub fn with_current_heap_mut<R>(f: impl FnOnce(&mut Heap) -> R) -> R {
    let ptr = CURRENT_HEAP.with(|cell| cell.get());
    if ptr.is_null() {
        no_current_heap();
    }
    // SAFETY: HeapScope keeps the pointer valid for this thread.
    f(unsafe { &mut *ptr })
}

/// Kept out of line so that inlining the accessors above does not copy the
/// panic into every one of their call sites.
#[cold]
#[inline(never)]
fn no_current_heap() -> ! {
    panic!("no current heap registered");
}

#[inline(always)]
pub fn with_current_heap<R>(f: impl FnOnce(&Heap) -> R) -> R {
    with_current_heap_mut(|heap| f(heap))
}

/// Return the thread-local heap pointer for native/JIT boundaries.
///
/// The pointer is valid only while the corresponding [`HeapScope`] remains
/// alive. Callers must not retain it beyond that scope.
///
/// Inlined unconditionally, like the closure forms above: it is one
/// thread-local load, and it is the form to use where the caller cannot afford
/// the panic those carry (an `extern "C"` thunk's fast path).
#[inline(always)]
pub fn current_heap_ptr() -> Option<*mut Heap> {
    let ptr = CURRENT_HEAP.with(|cell| cell.get());
    (!ptr.is_null()).then_some(ptr)
}

fn bump_heap_epoch() {
    HEAP_EPOCH.with(|epoch| epoch.set(epoch.get() + 1));
}

/// Identifies the current heap registration: it changes every time a
/// [`HeapScope`] is entered or dropped on this thread, so two different heaps
/// (even ones reusing an address) never share a value while one is current.
pub fn current_heap_epoch() -> u64 {
    HEAP_EPOCH.with(|epoch| epoch.get())
}
