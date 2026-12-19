//! Native/JIT frame root registration for precise GC safepoints.
//!
//! Two shapes, and the difference is whether the native reads the reference
//! back after a safepoint:
//!
//! - [`Rooted`] (via [`root!`](crate::root)) holds one managed reference in a
//!   pinned guard. This is what a native wants almost always.
//! - [`RootArray`] holds a run of them in storage the **registry owns**, for a
//!   native that needs more slots than it has guards — a recursive walk with a
//!   slot per nesting level (`JSON.stringify`), or a packed argument list a JIT
//!   entry point only needs kept alive.
//!
//! Both are read through the same storage the collector writes, which is the
//! whole point. The predecessor, `NativeRootScope`, registered a pointer into
//! the caller's non-`mut` local array and the collector wrote through it; that
//! is undefined behaviour, and the compiler acted on it — a re-read of
//! `roots[i]` could legitimately answer the pre-collection address out of a
//! register. There is no API here that hands out that mistake any more.

use super::Obj;
use super::RelocationMap;
use std::cell::{Cell, RefCell, UnsafeCell};
use std::marker::{PhantomData, PhantomPinned};
use std::pin::Pin;

thread_local! {
    static NEXT_ROOT_ID: Cell<usize> = const { Cell::new(0) };
    /// Managed addresses owned by live [`RootArray`]s (0 = an empty slot).
    static ROOT_ARRAYS: RefCell<Vec<(usize, Vec<usize>)>> = const { RefCell::new(Vec::new()) };
    /// Address words of live [`Rooted`] guards. Each is a managed address (0 =
    /// none) that the collector reports and rewrites in place. Kept apart from
    /// `ROOT_ARRAYS` because these slots are owned by their guard and written
    /// through a pointer derived from an `UnsafeCell`.
    static ROOTED_SLOTS: RefCell<Vec<*mut usize>> = const { RefCell::new(Vec::new()) };
    /// Owners registered by live [`ExternalRootScope`]s.
    static EXTERNAL_ROOTS: RefCell<Vec<(usize, *mut (), ExternalRootAppend, ExternalRootRewrite)>> =
        const { RefCell::new(Vec::new()) };
    /// Storage recycled from dropped [`RootArray`]s, so a JIT entry point that
    /// roots its arguments on every call does not allocate on every call. The
    /// allocation census of 2026-12-18 put one allocation per call here, at
    /// `Jit::call_fast`. Always empty: a stashed vector is cleared first, so it
    /// is never a root.
    static SPARE_SLOTS: RefCell<Vec<Vec<usize>>> = const { RefCell::new(Vec::new()) };
}

/// Spare storage kept at most. A deep native nesting returns more than this at
/// once; the excess is freed rather than held for a peak that has passed.
const MAX_SPARE: usize = 32;

/// Empty storage to register, recycled if any is spare.
fn take_storage() -> Vec<usize> {
    SPARE_SLOTS
        .with(|spare| spare.borrow_mut().pop())
        .unwrap_or_default()
}

fn next_root_id() -> usize {
    NEXT_ROOT_ID.with(|next| {
        let id = next.get();
        next.set(id.wrapping_add(1));
        id
    })
}

/// A run of managed references the collector's registry owns on a native's
/// behalf, addressed by index.
///
/// Reads and writes go through the registry, so they see the same storage the
/// collector rewrites: there is no copy in the caller's frame to go stale, and
/// no pointer for the optimiser to assume nothing writes through. Slots start
/// empty, and [`RootArray::get`] answers `None` for one that was never set.
///
/// Drops in any order; the registry is keyed by id, not a stack.
#[derive(Debug)]
pub struct RootArray {
    id: usize,
    /// The registry is thread-local; dropping on another thread would
    /// unregister from the wrong one and leave an entry behind.
    _not_send: PhantomData<*const ()>,
}

impl RootArray {
    /// Register `len` empty slots.
    pub fn new(len: usize) -> Self {
        let mut storage = take_storage();
        storage.resize(len, 0);
        Self::register(storage)
    }

    /// Register the addresses `fill` pushes, answering `None` when it pushes
    /// none — a call with no managed argument registers nothing.
    ///
    /// This is [`RootArray::from_objects`] without the intermediate `Vec`: the
    /// filler writes straight into storage the registry owns, recycled from a
    /// dropped array when one is spare. `fill` must push managed addresses, not
    /// arbitrary words; 0 is the empty slot.
    pub fn from_addresses(fill: impl FnOnce(&mut Vec<usize>)) -> Option<Self> {
        let mut storage = take_storage();
        fill(&mut storage);
        if storage.is_empty() {
            recycle(storage);
            return None;
        }
        Some(Self::register(storage))
    }

    /// Register the given objects, in order.
    ///
    /// This is the form a native uses when it only needs the objects **kept
    /// alive** across a call and never reads them back — the JIT entry points
    /// pack their arguments into raw words before the call, and what a
    /// collection would have to rewrite afterwards is those words and the JIT
    /// frame's own slots, which Cranelift stack maps describe, not this array.
    pub fn from_objects(objects: impl IntoIterator<Item = Obj>) -> Self {
        let mut storage = take_storage();
        storage.extend(objects.into_iter().map(|object| object.addr() as usize));
        Self::register(storage)
    }

    fn register(addresses: Vec<usize>) -> Self {
        let id = next_root_id();
        ROOT_ARRAYS.with(|arrays| arrays.borrow_mut().push((id, addresses)));
        Self {
            id,
            _not_send: PhantomData,
        }
    }

    fn with_slots<R>(&self, apply: impl FnOnce(&mut Vec<usize>) -> R) -> R {
        ROOT_ARRAYS.with(|arrays| {
            let mut arrays = arrays.borrow_mut();
            let entry = arrays
                .iter_mut()
                .find(|(id, _)| *id == self.id)
                .expect("a live RootArray is registered");
            apply(&mut entry.1)
        })
    }

    /// The object in `index`, at its current address, or `None` when the slot
    /// is empty or out of range.
    pub fn get(&self, index: usize) -> Option<Obj> {
        let address = self.with_slots(|slots| slots.get(index).copied())?;
        // SAFETY: the collector only ever writes a live object's address here.
        (address != 0).then(|| unsafe { Obj::from_addr(address as *mut u64) })
    }

    /// Put `object` in `index`, growing the array if it is past the end.
    pub fn set(&self, index: usize, object: Obj) {
        self.with_slots(|slots| {
            if index >= slots.len() {
                slots.resize(index + 1, 0);
            }
            slots[index] = object.addr() as usize;
        });
    }

    /// Empty the slot at `index`.
    pub fn clear(&self, index: usize) {
        self.with_slots(|slots| {
            if let Some(slot) = slots.get_mut(index) {
                *slot = 0;
            }
        });
    }
}

/// Keep a dropped array's storage for the next one, cleared so it roots
/// nothing. Bounded, and an over-large block is freed rather than held.
fn recycle(mut storage: Vec<usize>) {
    storage.clear();
    if storage.capacity() == 0 {
        return;
    }
    SPARE_SLOTS.with(|spare| {
        let mut spare = spare.borrow_mut();
        if spare.len() < MAX_SPARE {
            spare.push(storage);
        }
    });
}

impl Drop for RootArray {
    fn drop(&mut self) {
        let storage = ROOT_ARRAYS.with(|arrays| {
            let mut arrays = arrays.borrow_mut();
            arrays
                .iter()
                .rposition(|(id, _)| *id == self.id)
                .map(|index| arrays.remove(index).1)
        });
        // Outside the `ROOT_ARRAYS` borrow: `recycle` borrows `SPARE_SLOTS`,
        // and keeping the two borrows disjoint leaves no path where a drop
        // during a collection's walk of the registry re-enters it.
        if let Some(storage) = storage {
            recycle(storage);
        }
    }
}

mod sealed {
    pub trait Sealed {}
}

/// A value whose managed reference is a single address word, so a [`Rooted`]
/// guard can hand that word to the collector and splice the relocated word back.
///
/// Sealed: a carrier is only correct if rewriting the word preserves every
/// other bit of the value, and that is a per-type decision (see the
/// `FunctionHandle` impl). Adding a carrier is an impl here, not a new guard.
pub trait RootCarrier: Copy + sealed::Sealed {
    /// The managed address held by the value; 0 means "references nothing".
    fn address(&self) -> usize;
    /// The value with only its managed address replaced.
    fn with_address(self, address: usize) -> Self;
}

impl sealed::Sealed for Obj {}
impl RootCarrier for Obj {
    fn address(&self) -> usize {
        self.addr() as usize
    }
    fn with_address(self, address: usize) -> Self {
        // SAFETY: the collector only hands back addresses of live objects.
        unsafe { Obj::from_addr(address as *mut u64) }
    }
}

impl<T: RootCarrier> sealed::Sealed for Option<T> {}
impl<T: RootCarrier> RootCarrier for Option<T> {
    fn address(&self) -> usize {
        self.map(|value| value.address()).unwrap_or(0)
    }
    fn with_address(self, address: usize) -> Self {
        // `None` carries no address, so the collector is told 0 for it and
        // `with_address` is only ever called back with that same 0.
        self.map(|value| value.with_address(address))
    }
}

impl sealed::Sealed for zun_core::FunctionHandle {}
impl RootCarrier for zun_core::FunctionHandle {
    fn address(&self) -> usize {
        self.environment().unwrap_or(0)
    }
    fn with_address(self, address: usize) -> Self {
        // `relocate_environment`, not `FunctionHandle::new`: `new` drops the
        // bound discriminant, turning a relocated bound function into a plain
        // closure over its bound record.
        self.relocate_environment((address != 0).then_some(address))
    }
}

/// A managed reference held by a native across a call that can collect and move
/// objects. The guard owns the value; the only way to read it is [`Rooted::get`],
/// which answers the current address. There is no un-rooted copy to use by
/// mistake, which is what the predecessor invited: the registered slice and
/// the variable the author kept using were two different places.
///
/// Create one with [`root!`](crate::root).
#[derive(Debug)]
pub struct Rooted<T: RootCarrier> {
    /// Everything about the value except its managed address (e.g. a bound
    /// handle's discriminant). Its own address part is stale and never read.
    shell: Cell<T>,
    /// The managed address, rewritten by the collector. `UnsafeCell` so that
    /// the registered raw pointer is legitimately derived from interior-mutable
    /// storage rather than from a shared reference to plain data.
    slot: UnsafeCell<usize>,
    registered: Cell<bool>,
    /// Registration stores the slot's address, so the guard must not move
    /// afterwards; `!Unpin` makes that a `Pin` obligation.
    _pinned: PhantomPinned,
    /// The registry is thread-local; dropping on another thread would unregister
    /// from the wrong one and leave a dangling entry behind.
    _not_send: PhantomData<*const ()>,
}

impl<T: RootCarrier> Rooted<T> {
    /// An inert guard: nothing is rooted until [`Rooted::enter`]. Use
    /// [`root!`](crate::root), which pins and enters in one step.
    pub fn new(value: T) -> Self {
        Self {
            shell: Cell::new(value),
            slot: UnsafeCell::new(value.address()),
            registered: Cell::new(false),
            _pinned: PhantomPinned,
            _not_send: PhantomData,
        }
    }

    /// Register the pinned guard with the collector. Idempotent.
    pub fn enter(self: Pin<&Self>) -> Pin<&Self> {
        if !self.registered.replace(true) {
            let slot = self.slot.get();
            ROOTED_SLOTS.with(|slots| slots.borrow_mut().push(slot));
        }
        self
    }

    /// The value, at its current (possibly relocated) address.
    ///
    /// # Panics
    /// If the guard was never entered: its address could be stale already, and
    /// a loud failure beats a silent read of a recycled object.
    pub fn get(self: Pin<&Self>) -> T {
        assert!(
            self.registered.get(),
            "Rooted::get on a guard that was never entered; use root!"
        );
        // SAFETY: the slot is only touched on this thread (`!Send`), and the
        // collector writes it synchronously, never during this read.
        self.shell.get().with_address(unsafe { *self.slot.get() })
    }
}

impl<T: RootCarrier> Drop for Rooted<T> {
    fn drop(&mut self) {
        if self.registered.get() {
            let slot = self.slot.get();
            ROOTED_SLOTS.with(|slots| {
                let mut slots = slots.borrow_mut();
                if let Some(index) = slots.iter().rposition(|&s| s == slot) {
                    slots.remove(index);
                }
            });
        }
    }
}

/// Reports an owner's managed references into a root set.
pub type ExternalRootAppend = unsafe fn(owner: *mut (), roots: &mut Vec<Obj>);
/// Rewrites an owner's managed references after relocation.
pub type ExternalRootRewrite = unsafe fn(owner: *mut (), relocation: &RelocationMap);

/// A root owner the collector calls back into, for references that live in
/// tables too large to copy into a [`RootArray`] on every native call.
///
/// An interpreter parked under a JIT body owns side tables (pending promise
/// reactions, parked frames, timers) that a collection started by that body,
/// or by a nested interpreter it bridged into, cannot see. Copying them into
/// the registry for every call would cost a pass over all of them per call;
/// this registers one pointer instead and the tables are read only when a
/// collection actually runs.
///
/// Every collection path reaches the owner, because it rides the two entry
/// points they all share: [`append_native_roots`] and [`rewrite_native_roots`].
///
/// Drops in any order; the registry is keyed by id, not a stack.
#[derive(Debug)]
pub struct ExternalRootScope {
    id: usize,
    /// The registry is thread-local; see [`RootArray`].
    _not_send: PhantomData<*const ()>,
}

impl ExternalRootScope {
    /// Register `owner` until the returned scope drops.
    ///
    /// # Safety
    /// `owner` must stay valid for `append` to read and `rewrite` to write
    /// until the scope drops, and nothing else may access it in that interval:
    /// the registrant is parked, having derived `owner` from its exclusive
    /// borrow, and resumes using that borrow only after dropping the scope.
    /// Neither function may touch the heap or this registry.
    pub unsafe fn enter(
        owner: *mut (),
        append: ExternalRootAppend,
        rewrite: ExternalRootRewrite,
    ) -> Self {
        let id = next_root_id();
        EXTERNAL_ROOTS.with(|owners| owners.borrow_mut().push((id, owner, append, rewrite)));
        Self {
            id,
            _not_send: PhantomData,
        }
    }
}

impl Drop for ExternalRootScope {
    fn drop(&mut self) {
        EXTERNAL_ROOTS.with(|owners| {
            let mut owners = owners.borrow_mut();
            // Scopes nest as calls do: the last one is nearly always this one.
            if let Some(index) = owners.iter().rposition(|(id, ..)| *id == self.id) {
                owners.remove(index);
            }
        });
    }
}

/// Root a managed reference for the rest of the enclosing scope:
/// `root!(callback = callback);` then `callback.get()` after anything that can
/// collect.
///
/// The guard lives in a hidden, pinned local the caller cannot name, so it can
/// be neither moved nor dropped early; `callback` is rebound to a shared
/// `Pin<&Rooted<_>>`.
#[macro_export]
macro_rules! root {
    ($name:ident = $value:expr) => {
        let $name = ::core::pin::pin!($crate::Rooted::new($value));
        let $name = $crate::Rooted::enter($name.into_ref());
    };
}

thread_local! {
    static ROOT_PASS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// The number of the current walk over the registered roots, never zero during
/// one. An owner that shares part of what it reports with other owners (the
/// caller chains of nested calls do) records it to report that part once.
pub fn native_root_pass() -> u64 {
    ROOT_PASS.with(std::cell::Cell::get)
}

/// Append roots registered by active native frames to a GC root set.
///
/// Reports both registries ([`Rooted`] guards and [`RootArray`] slots), so
/// every collection path honours both.
pub fn append_native_roots(roots: &mut Vec<Obj>) {
    ROOT_PASS.with(|pass| pass.set(pass.get() + 1));
    ROOT_ARRAYS.with(|arrays| {
        for (_, slots) in arrays.borrow().iter() {
            for &address in slots {
                if address != 0 {
                    // SAFETY: a slot only ever holds a live object's address.
                    roots.push(unsafe { Obj::from_addr(address as *mut u64) });
                }
            }
        }
    });
    ROOTED_SLOTS.with(|slots| {
        for &slot in slots.borrow().iter() {
            // SAFETY: a guard unregisters its slot before the slot is freed.
            let address = unsafe { *slot };
            if address != 0 {
                roots.push(unsafe { Obj::from_addr(address as *mut u64) });
            }
        }
    });
    EXTERNAL_ROOTS.with(|owners| {
        for &(_, owner, append, _) in owners.borrow().iter() {
            // SAFETY: the scope's contract keeps `owner` valid and unaliased.
            unsafe { append(owner, roots) };
        }
    });
    // Compiled frames suspended in a call that can collect (see `SuspendedFrameScope`).
    crate::stack_maps::append_compiled_frame_roots(roots);
}

/// Rewrite the managed references held by active [`Rooted`] guards and
/// [`RootArray`]s after relocation.
///
/// # Safety
/// Every live guard must still own its slot, which is what `Drop` guarantees.
/// Nothing else is borrowed from a caller, so there is no lifetime promise
/// left for a caller to break.
pub unsafe fn rewrite_native_roots(relocation: &RelocationMap) -> usize {
    let mut rewritten = 0;
    ROOTED_SLOTS.with(|slots| {
        for &slot in slots.borrow().iter() {
            // SAFETY: a guard unregisters its slot before the slot is freed, and
            // the pointer comes from an `UnsafeCell`, so writing is permitted.
            let address = unsafe { *slot };
            if address == 0 {
                continue;
            }
            let mapped = relocation.relocate_address(address);
            if mapped != address {
                unsafe { *slot = mapped };
                rewritten += 1;
            }
        }
    });
    ROOT_ARRAYS.with(|arrays| {
        for (_, slots) in arrays.borrow_mut().iter_mut() {
            for slot in slots.iter_mut() {
                if *slot == 0 {
                    continue;
                }
                let mapped = relocation.relocate_address(*slot);
                if mapped != *slot {
                    *slot = mapped;
                    rewritten += 1;
                }
            }
        }
    });
    EXTERNAL_ROOTS.with(|owners| {
        for &(_, owner, _, rewrite) in owners.borrow().iter() {
            // SAFETY: the scope's contract keeps `owner` valid and unaliased.
            unsafe { rewrite(owner, relocation) };
        }
    });
    // Compiled frames suspended in a call that can collect (see `SuspendedFrameScope`).
    rewritten += unsafe { crate::stack_maps::rewrite_compiled_frame_roots(relocation) };
    rewritten
}

#[cfg(test)]
mod tests {
    use super::{append_native_roots, rewrite_native_roots, RootArray};
    use crate::{Obj, RelocationMap};

    fn obj(address: usize) -> Obj {
        unsafe { Obj::from_addr(address as *mut u64) }
    }

    #[test]
    fn a_root_array_slot_is_read_back_at_its_relocated_address() {
        let array = RootArray::new(2);
        array.set(1, obj(0x1000));
        let mut relocation = RelocationMap::new();
        relocation.insert_addresses(0x1000, 0x2000);

        assert_eq!(unsafe { rewrite_native_roots(&relocation) }, 1);

        assert_eq!(array.get(1).map(|o| o.addr() as usize), Some(0x2000));
        assert_eq!(array.get(0), None, "an unset slot stays empty");
        assert_eq!(array.get(9), None, "an index past the end is empty");
    }

    #[test]
    fn a_root_array_reports_only_its_filled_slots() {
        let array = RootArray::from_objects([obj(0x1000), obj(0x1040)]);
        let empty = RootArray::new(4);
        let mut roots = Vec::new();
        append_native_roots(&mut roots);
        assert_eq!(roots, vec![obj(0x1000), obj(0x1040)]);
        drop(empty);

        array.clear(0);
        roots.clear();
        append_native_roots(&mut roots);
        assert_eq!(roots, vec![obj(0x1040)]);
    }

    #[test]
    fn a_dropped_root_array_is_no_longer_reported() {
        {
            let _array = RootArray::from_objects([obj(0x1000)]);
        }
        let mut roots = Vec::new();
        append_native_roots(&mut roots);
        assert!(roots.is_empty());
    }

    #[test]
    fn an_external_owner_is_reported_and_rewritten_until_its_scope_drops() {
        // The owner stands in for a parked interpreter's side tables: the
        // collector must see its reference and write the new address back
        // through the registered pointer, and stop doing both once it resumes.
        unsafe fn append(owner: *mut (), roots: &mut Vec<Obj>) {
            roots.push(unsafe { *(owner as *const Obj) });
        }
        unsafe fn rewrite(owner: *mut (), relocation: &RelocationMap) {
            let slot = owner as *mut Obj;
            unsafe { *slot = relocation.relocate(*slot) };
        }
        let mut held = obj(0x1000);
        let mut relocation = RelocationMap::new();
        relocation.insert(obj(0x1000), obj(0x2000));
        {
            let owner = std::ptr::from_mut(&mut held).cast::<()>();
            let _scope = unsafe { super::ExternalRootScope::enter(owner, append, rewrite) };
            let mut roots = Vec::new();
            append_native_roots(&mut roots);
            assert_eq!(roots, vec![obj(0x1000)]);
            unsafe { rewrite_native_roots(&relocation) };
        }
        assert_eq!(held, obj(0x2000));

        let mut roots = Vec::new();
        append_native_roots(&mut roots);
        assert!(roots.is_empty());
        let mut back = RelocationMap::new();
        back.insert(obj(0x2000), obj(0x3000));
        unsafe { rewrite_native_roots(&back) };
        assert_eq!(held, obj(0x2000));
    }
}
