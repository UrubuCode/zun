//! A per-thread memo of `class descriptor token -> built-in prototype object`.
//!
//! `Interp::builtin_prototype_object` re-derives its answer on every call (a
//! scan of the realm global's keys to name the class, a `format!`, a global
//! lookup). The answer never changes for the life of a heap, so the hot callers
//! (the `Map.prototype.get` patch check in `call_builtin` among them) read it
//! from here instead.
//!
//! The collector moves objects, so each cached address is registered with the
//! external root registry: it is both scanned and rewritten on every
//! collection. The cache belongs to one heap registration
//! ([`zun_gc::current_heap_epoch`]); when the current heap changes it is
//! emptied before use.

use std::cell::{Cell, UnsafeCell};

/// Slot value marking a token that must not be cached (see `Lookup`).
const UNCACHEABLE: u64 = 1;

/// Tokens at or above this are not cached (built-in descriptors are small).
const MAX_TOKEN: u32 = 4096;

struct Slots {
    /// Heap registration the addresses belong to.
    epoch: u64,
    /// `slots[token]` is the object address, 0 when unknown, or `UNCACHEABLE`.
    slots: Vec<u64>,
}

thread_local! {
    /// Leaked once per thread so the registered owner pointer stays valid.
    static CACHE: Cell<*mut UnsafeCell<Slots>> = const { Cell::new(std::ptr::null_mut()) };
}

fn cache() -> &'static UnsafeCell<Slots> {
    let ptr = CACHE.with(|cell| {
        if cell.get().is_null() {
            let leaked = Box::leak(Box::new(UnsafeCell::new(Slots { epoch: 0, slots: Vec::new() })));
            let owner = leaked as *mut UnsafeCell<Slots> as *mut ();
            // SAFETY: the allocation is leaked, so it outlives every collection
            // on this thread, and the callbacks only run inside a collection,
            // when no lookup or insert is in progress (neither touches the heap).
            let scope = unsafe { zun_gc::ExternalRootScope::enter(owner, append, rewrite) };
            std::mem::forget(scope);
            cell.set(leaked);
        }
        cell.get()
    });
    // SAFETY: leaked and never freed.
    unsafe { &*ptr }
}

unsafe fn append(owner: *mut (), roots: &mut Vec<zun_gc::Obj>) {
    // SAFETY: see `cache`.
    let state = unsafe { &*(*(owner as *const UnsafeCell<Slots>)).get() };
    // An entry of another heap registration is stale and holds a foreign address.
    if state.epoch != zun_gc::current_heap_epoch() {
        return;
    }
    for &address in state.slots.iter().filter(|&&a| a > UNCACHEABLE) {
        // SAFETY: a nonzero slot is the address of a live object of this heap.
        roots.push(unsafe { zun_gc::Obj::from_addr(address as *mut u64) });
    }
}

unsafe fn rewrite(owner: *mut (), relocation: &zun_gc::RelocationMap) {
    // SAFETY: see `cache`.
    let state = unsafe { &mut *(*(owner as *const UnsafeCell<Slots>)).get() };
    if state.epoch != zun_gc::current_heap_epoch() {
        return;
    }
    for address in state.slots.iter_mut().filter(|a| **a > UNCACHEABLE) {
        *address = relocation.relocate_address(*address as usize) as u64;
    }
}

/// What the cache knows about a token.
pub(crate) enum Lookup {
    /// The memoized prototype object.
    Hit(zun_gc::Obj),
    /// The token's answer is not stable enough to memoize (the `Error`
    /// family); callers resolve it every time, as before the cache existed.
    Uncacheable,
    /// Not seen yet in this heap registration.
    Miss,
}

/// Look `token` up for the current heap registration.
pub(crate) fn get(token: u32) -> Lookup {
    if token >= MAX_TOKEN {
        return Lookup::Uncacheable;
    }
    // SAFETY: single-threaded access; no reentrancy while the reference lives.
    let state = unsafe { &mut *cache().get() };
    let epoch = zun_gc::current_heap_epoch();
    if state.epoch != epoch {
        state.epoch = epoch;
        state.slots.clear();
        return Lookup::Miss;
    }
    match state.slots.get(token as usize) {
        Some(&UNCACHEABLE) => Lookup::Uncacheable,
        // SAFETY: a larger nonzero slot is a live object's address, kept current by `rewrite`.
        Some(&address) if address != 0 => {
            Lookup::Hit(unsafe { zun_gc::Obj::from_addr(address as *mut u64) })
        }
        _ => Lookup::Miss,
    }
}

/// Record the answer for `token` in the current heap registration: the
/// prototype `proto`, or `None` to mark the token uncacheable.
pub(crate) fn put(token: u32, proto: Option<zun_gc::Obj>) {
    if token >= MAX_TOKEN {
        return;
    }
    // SAFETY: as in `get`.
    let state = unsafe { &mut *cache().get() };
    let epoch = zun_gc::current_heap_epoch();
    if state.epoch != epoch {
        state.epoch = epoch;
        state.slots.clear();
    }
    if state.slots.len() <= token as usize {
        state.slots.resize(token as usize + 1, 0);
    }
    state.slots[token as usize] = proto.map_or(UNCACHEABLE, |p| p.addr() as u64);
}
