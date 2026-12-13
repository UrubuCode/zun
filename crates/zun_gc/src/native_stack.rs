//! How far the native stack of a thread may be used before a call must fail.
//!
//! Both tiers nest native frames for managed calls, so unbounded recursion in a
//! program would run off the end of the thread's stack and kill the process. A
//! call made past [`stack_limit`] throws a `RangeError` instead. What is left
//! below the limit is for the runtime itself: a thunk, a collection, the error.

use std::cell::Cell;

/// The least and the most that is kept for the runtime.
const RESERVE: (usize, usize) = (128 << 10, 4 << 20);

thread_local! {
    /// The lowest stack pointer a managed call may start at: `usize::MAX` until
    /// it is known, and zero where the bounds of the stack are not available.
    static LIMIT: Cell<usize> = const { Cell::new(usize::MAX) };
}

/// The address a managed call may not go below on this thread, or zero.
pub fn stack_limit() -> usize {
    LIMIT.with(|cell| {
        if cell.get() == usize::MAX {
            cell.set(bounds().map_or(0, |(low, high)| {
                low + ((high - low) / 8).clamp(RESERVE.0, RESERVE.1)
            }));
        }
        cell.get()
    })
}

/// Where [`stack_limit`] is kept, for compiled code to load. Stable for the life
/// of the thread.
pub fn stack_limit_cell_addr() -> u64 {
    stack_limit();
    LIMIT.with(|cell| cell.as_ptr() as u64)
}

/// Whether the calling frame is already past the limit.
#[inline]
pub fn stack_is_exhausted() -> bool {
    let here = 0u8;
    (std::ptr::from_ref(&here) as usize) < stack_limit()
}

/// The low and high end of the calling thread's stack.
#[cfg(windows)]
fn bounds() -> Option<(usize, usize)> {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentThreadStackLimits(low: *mut usize, high: *mut usize);
    }
    let (mut low, mut high) = (0, 0);
    // SAFETY: writes the two out-parameters and nothing else.
    unsafe { GetCurrentThreadStackLimits(&mut low, &mut high) };
    (low != 0 && low < high).then_some((low, high))
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn bounds() -> Option<(usize, usize)> {
    // Larger than `pthread_attr_t` on every target.
    type Attributes = [u64; 16];
    extern "C" {
        fn pthread_self() -> usize;
        fn pthread_getattr_np(thread: usize, attributes: *mut Attributes) -> i32;
        fn pthread_attr_getstack(
            attributes: *const Attributes,
            address: *mut usize,
            size: *mut usize,
        ) -> i32;
        fn pthread_attr_destroy(attributes: *mut Attributes) -> i32;
    }
    let mut attributes: Attributes = [0; 16];
    let (mut low, mut size) = (0, 0);
    // SAFETY: the attributes are filled by the first call before they are read,
    // and destroyed once.
    let found = unsafe {
        if pthread_getattr_np(pthread_self(), &mut attributes) != 0 {
            return None;
        }
        let found = pthread_attr_getstack(&attributes, &mut low, &mut size) == 0;
        pthread_attr_destroy(&mut attributes);
        found
    };
    (found && low != 0 && size != 0).then(|| (low, low + size))
}

#[cfg(target_vendor = "apple")]
fn bounds() -> Option<(usize, usize)> {
    extern "C" {
        fn pthread_self() -> usize;
        fn pthread_get_stackaddr_np(thread: usize) -> usize;
        fn pthread_get_stacksize_np(thread: usize) -> usize;
    }
    // SAFETY: both only read the calling thread's descriptor.
    let (high, size) =
        unsafe { (pthread_get_stackaddr_np(pthread_self()), pthread_get_stacksize_np(pthread_self())) };
    (size != 0 && size < high).then(|| (high - size, high))
}

#[cfg(not(any(
    windows,
    target_os = "linux",
    target_os = "android",
    target_vendor = "apple"
)))]
fn bounds() -> Option<(usize, usize)> {
    None
}
