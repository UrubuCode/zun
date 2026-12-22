//! Nursery chunk storage, carved from one contiguous reserved address range.
//!
//! # Why contiguity is a correctness-adjacent requirement
//!
//! The write barrier (`Heap::write_barrier`) answers "is this address young?"
//! from the address alone, as two compares: `addr.wrapping_sub(base) < span`.
//! That is only a *sound* question if every nursery chunk lies inside
//! `[base, base + span)`. A chunk outside it would hold young objects the test
//! calls "not young", so the barrier would skip the remembered-set insert for a
//! reference to one, a young collection would then miss that root, and it would
//! free a still-referenced object. That is heap corruption, not a wrong answer,
//! and no assertion fails. So a chunk that cannot be carved from the range
//! (reservation failed, or the nursery outgrew it) is a boxed chunk, and
//! `has_boxed` makes the heap refuse the address-based barrier for as long as
//! one exists; see `Heap::address_barrier_sound`.
//!
//! The range is reserved once at the budget ceiling and committed one chunk at
//! a time. Committed pages are zero, which `Heap::alloc`'s bump path relies on
//! (it writes only the header); a chunk past the retained ones is decommitted on
//! release, so it comes back zero when committed again.
//!
//! Windows reserves with `VirtualAlloc`, 64-bit POSIX with `mmap`/`mprotect`.
//! Anywhere else `reserve` reports failure and every chunk is an independent
//! boxed slice, which is the layout the nursery had before; the barrier then
//! takes its record-based path, which stays correct and costs about 6 ns more
//! per reference store. Until this, that slower path was the only one any
//! Linux measurement in `bench/README.md` ever exercised, while the Windows
//! development machine exercised only the fast one.

use crate::{CHUNK_SLOTS, NURSERY_BUDGET_CEILING};

/// Bytes in one nursery chunk.
pub(crate) const CHUNK_BYTES: usize = CHUNK_SLOTS * std::mem::size_of::<u64>();

/// Chunks the reserved range holds: enough for the largest nursery budget.
const ARENA_CHUNKS: usize = NURSERY_BUDGET_CEILING / CHUNK_BYTES;

#[cfg(windows)]
mod sys {
    use std::ffi::c_void;

    pub const MEM_COMMIT: u32 = 0x1000;
    pub const MEM_RESERVE: u32 = 0x2000;
    pub const MEM_DECOMMIT: u32 = 0x4000;
    pub const MEM_RELEASE: u32 = 0x8000;
    pub const PAGE_NOACCESS: u32 = 0x01;
    pub const PAGE_READWRITE: u32 = 0x04;

    extern "system" {
        pub fn VirtualAlloc(address: *mut c_void, size: usize, kind: u32, protect: u32)
            -> *mut c_void;
        pub fn VirtualFree(address: *mut c_void, size: usize, kind: u32) -> i32;
    }
}

/// The POSIX half of the same three operations: reserve without committing,
/// commit a chunk, give a chunk's pages back.
///
/// Declared here rather than taken from `libc`, in the style the Windows half
/// above already set: three calls and a handful of constants, against a
/// dependency in the crate that the collector is the whole point of.
///
/// `MAP_FIXED` over the reserved range is what gives a decommitted chunk back
/// as zero pages when it is committed again, which `Heap::alloc`'s bump path
/// requires (it writes only the header). `madvise(MADV_DONTNEED)` would do on
/// Linux and would *not* on Apple, where it may keep the old contents.
#[cfg(all(unix, target_pointer_width = "64"))]
mod sys {
    use std::ffi::c_void;

    pub const PROT_NONE: i32 = 0;
    pub const PROT_READ: i32 = 1;
    pub const PROT_WRITE: i32 = 2;
    pub const MAP_PRIVATE: i32 = 0x0002;
    pub const MAP_FIXED: i32 = 0x0010;

    #[cfg(target_vendor = "apple")]
    pub const MAP_ANONYMOUS: i32 = 0x1000;
    #[cfg(not(target_vendor = "apple"))]
    pub const MAP_ANONYMOUS: i32 = 0x0020;

    /// Do not charge the reservation against commit limits. Linux only; on
    /// Apple the flag does not exist and reserving `PROT_NONE` is already free.
    #[cfg(target_os = "linux")]
    pub const MAP_NORESERVE: i32 = 0x4000;
    #[cfg(not(target_os = "linux"))]
    pub const MAP_NORESERVE: i32 = 0;

    pub const MAP_FAILED: *mut c_void = usize::MAX as *mut c_void;

    extern "C" {
        pub fn mmap(
            address: *mut c_void,
            length: usize,
            protection: i32,
            flags: i32,
            fd: i32,
            offset: i64,
        ) -> *mut c_void;
        pub fn mprotect(address: *mut c_void, length: usize, protection: i32) -> i32;
        pub fn munmap(address: *mut c_void, length: usize) -> i32;
    }
}

/// One reserved address range. Pages are committed and decommitted whole chunks
/// at a time.
#[derive(Debug)]
struct Arena {
    base: *mut u8,
}

impl Arena {
    #[cfg(windows)]
    fn reserve() -> Option<Arena> {
        let base = unsafe {
            sys::VirtualAlloc(
                std::ptr::null_mut(),
                ARENA_CHUNKS * CHUNK_BYTES,
                sys::MEM_RESERVE,
                sys::PAGE_NOACCESS,
            )
        };
        (!base.is_null()).then_some(Arena { base: base.cast() })
    }

    #[cfg(all(unix, target_pointer_width = "64"))]
    fn reserve() -> Option<Arena> {
        let base = unsafe {
            sys::mmap(
                std::ptr::null_mut(),
                ARENA_CHUNKS * CHUNK_BYTES,
                sys::PROT_NONE,
                sys::MAP_PRIVATE | sys::MAP_ANONYMOUS | sys::MAP_NORESERVE,
                -1,
                0,
            )
        };
        (base != sys::MAP_FAILED && !base.is_null()).then_some(Arena { base: base.cast() })
    }

    #[cfg(not(any(windows, all(unix, target_pointer_width = "64"))))]
    fn reserve() -> Option<Arena> {
        None
    }

    /// Commit chunk `index` (zeroed by the OS). `None` if the OS refuses.
    #[cfg(windows)]
    fn commit(&self, index: usize) -> Option<*mut u64> {
        #[cfg(test)]
        if FAIL_COMMIT.with(|fail| fail.get()) {
            return None;
        }
        let at = unsafe { self.base.add(index * CHUNK_BYTES) };
        let got = unsafe {
            sys::VirtualAlloc(at.cast(), CHUNK_BYTES, sys::MEM_COMMIT, sys::PAGE_READWRITE)
        };
        (!got.is_null()).then_some(got.cast())
    }

    /// Commit chunk `index`. Pages first made readable are zero.
    #[cfg(all(unix, target_pointer_width = "64"))]
    fn commit(&self, index: usize) -> Option<*mut u64> {
        #[cfg(test)]
        if FAIL_COMMIT.with(|fail| fail.get()) {
            return None;
        }
        let at = unsafe { self.base.add(index * CHUNK_BYTES) };
        let ok = unsafe {
            sys::mprotect(at.cast(), CHUNK_BYTES, sys::PROT_READ | sys::PROT_WRITE) == 0
        };
        ok.then(|| at.cast())
    }

    #[cfg(not(any(windows, all(unix, target_pointer_width = "64"))))]
    fn commit(&self, _index: usize) -> Option<*mut u64> {
        None
    }

    /// Return chunk `index`'s pages to the OS; the address range stays reserved.
    #[cfg(windows)]
    fn decommit(&self, index: usize) {
        let at = unsafe { self.base.add(index * CHUNK_BYTES) };
        unsafe { sys::VirtualFree(at.cast(), CHUNK_BYTES, sys::MEM_DECOMMIT) };
    }

    /// Re-map the chunk `PROT_NONE` over the same addresses. Not `madvise`:
    /// the next commit must see zero pages, which `MAP_FIXED` guarantees on
    /// Linux and Apple alike and `MADV_DONTNEED` does not guarantee on Apple.
    #[cfg(all(unix, target_pointer_width = "64"))]
    fn decommit(&self, index: usize) {
        let at = unsafe { self.base.add(index * CHUNK_BYTES) };
        unsafe {
            sys::mmap(
                at.cast(),
                CHUNK_BYTES,
                sys::PROT_NONE,
                sys::MAP_PRIVATE | sys::MAP_ANONYMOUS | sys::MAP_FIXED | sys::MAP_NORESERVE,
                -1,
                0,
            )
        };
    }

    #[cfg(not(any(windows, all(unix, target_pointer_width = "64"))))]
    fn decommit(&self, _index: usize) {}
}

impl Drop for Arena {
    fn drop(&mut self) {
        #[cfg(windows)]
        unsafe {
            sys::VirtualFree(self.base.cast(), 0, sys::MEM_RELEASE);
        }
        #[cfg(all(unix, target_pointer_width = "64"))]
        unsafe {
            sys::munmap(self.base.cast(), ARENA_CHUNKS * CHUNK_BYTES);
        }
    }
}

/// The nursery's chunks. Chunk `i` for `i < committed` is slot `i` of the
/// reserved range; later chunks are boxed slices outside it.
#[derive(Debug, Default)]
pub(crate) struct NurseryChunks {
    arena: Option<Arena>,
    /// The reservation was tried (successfully or not); never retried.
    tried: bool,
    committed: usize,
    boxed: Vec<Box<[u64]>>,
    /// `[base, base + span)` is the reserved range; `span == 0` without one.
    base: usize,
    span: usize,
}

impl NurseryChunks {
    #[inline]
    pub(crate) fn len(&self) -> usize {
        self.committed + self.boxed.len()
    }

    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// `(base, span)` of the reserved range, or `(0, 0)` when there is none.
    /// With a range, `addr.wrapping_sub(base) < span` is "inside the nursery's
    /// reservation"; without one the test is meaningless and callers must not
    /// use it (`span == 0`).
    #[inline]
    pub(crate) fn bounds(&self) -> (usize, usize) {
        (self.base, self.span)
    }

    /// Whether any chunk lives outside the reserved range (a boxed one). Exact by
    /// construction: it reads the chunk storage, so no allocation path can forget
    /// to report it, and it clears itself when `truncate` drops the last boxed
    /// chunk. A boxed chunk is only ever created after every committed one, so
    /// the boxed list is the complete set of chunks the address test cannot see.
    #[inline]
    pub(crate) fn has_boxed(&self) -> bool {
        !self.boxed.is_empty()
    }

    /// Whether `address` is inside the reserved range.
    #[inline]
    pub(crate) fn in_range(&self, address: usize) -> bool {
        address.wrapping_sub(self.base) < self.span
    }

    /// Add one zeroed chunk and return its start. Whether it lies inside the reserved
    /// range is answered by `has_boxed`, from the storage itself.
    pub(crate) fn push(&mut self) -> *mut u64 {
        if !self.tried {
            self.tried = true;
            if let Some(arena) = Arena::reserve() {
                self.base = arena.base as usize;
                self.span = ARENA_CHUNKS * CHUNK_BYTES;
                self.arena = Some(arena);
            }
        }
        if self.boxed.is_empty() && self.committed < ARENA_CHUNKS {
            if let Some(arena) = &self.arena {
                if let Some(start) = arena.commit(self.committed) {
                    self.committed += 1;
                    return start;
                }
            }
        }
        let mut chunk = vec![0u64; CHUNK_SLOTS].into_boxed_slice();
        let start = chunk.as_mut_ptr();
        self.boxed.push(chunk);
        start
    }

    #[inline]
    pub(crate) fn start(&self, index: usize) -> *mut u64 {
        if index < self.committed {
            let base = self.base as *mut u8;
            unsafe { base.add(index * CHUNK_BYTES) }.cast()
        } else {
            self.boxed[index - self.committed].as_ptr() as *mut u64
        }
    }

    /// The whole chunk as a slice.
    pub(crate) fn slice_mut(&mut self, index: usize) -> &mut [u64] {
        let start = self.start(index);
        unsafe { std::slice::from_raw_parts_mut(start, CHUNK_SLOTS) }
    }

    /// Keep only the first `keep` chunks; the rest are returned to the system.
    pub(crate) fn truncate(&mut self, keep: usize) {
        if keep >= self.len() {
            return;
        }
        self.boxed.truncate(keep.saturating_sub(self.committed));
        if keep < self.committed {
            if let Some(arena) = &self.arena {
                for index in keep..self.committed {
                    arena.decommit(index);
                }
            }
            self.committed = keep;
        }
    }
}

/// `ZUN_GC_FAST_BARRIER=0` makes the write barrier answer from records instead
/// of addresses, so one binary can measure both. Both are configurations the
/// engine really runs: the record path is what a heap takes whenever the
/// address test is unsound. Unset or any other value means the fast path. Read
/// once.
#[inline]
pub fn fast_barrier_enabled() -> bool {
    use std::sync::atomic::Ordering;
    #[cold]
    fn read() -> bool {
        let off = std::env::var_os("ZUN_GC_FAST_BARRIER").is_some_and(|value| value == "0");
        FAST_BARRIER_STATE.store(if off { 2 } else { 1 }, Ordering::Relaxed);
        !off
    }
    match FAST_BARRIER_STATE.load(Ordering::Relaxed) {
        1 => true,
        2 => false,
        _ => read(),
    }
}

/// The switch as last read: 0 not read yet, 1 fast path, 2 record path.
static FAST_BARRIER_STATE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// Whether the switch has been read and selects the fast path.
///
/// Unlike [`fast_barrier_enabled`] this never reads the environment, so it
/// contains no call at all: a switch nobody has read yet answers `false`, and
/// the caller falls back to a path that does read it. That is what lets a
/// caller keep its own fast path free of anything that could unwind.
#[inline(always)]
pub(crate) fn fast_barrier_known_enabled() -> bool {
    FAST_BARRIER_STATE.load(std::sync::atomic::Ordering::Relaxed) == 1
}

#[cfg(test)]
thread_local! {
    /// Fault injection for tests: make `Arena::commit` report an OS refusal, so
    /// the nursery grows into boxed chunks outside the reservation. Compiled out
    /// of every non-test build.
    pub(crate) static FAIL_COMMIT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}
