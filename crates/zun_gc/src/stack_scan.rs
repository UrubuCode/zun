//! Conservative scan of the native stack, for the string sweep.
//!
//! A compiled frame keeps string handles in plain `i64` values that no stack map
//! describes, so the sweep reads every 4-byte unit of the live stack and offers
//! it as a candidate handle. A unit that is not a handle can only keep a string
//! alive a little longer; a unit that is one keeps it from being freed.
//!
//! Bounds. The low end is the stack pointer at the moment of the scan, taken
//! after the callee-saved registers have been captured into a local array that
//! the scan covers: a handle that lives only in a callee-saved register of a
//! compiled frame (the thunk that called the sweep never spilled it) is
//! otherwise invisible. The high end is the stack base the OS recorded for the
//! thread (on Windows x86-64 the `StackBase` field of the thread information
//! block, read through `gs:[0x08]`), so the scan covers every frame between the
//! sweep and the thread's first function, which includes the outermost host
//! entry and all compiled and interpreter frames above it. The part above the
//! host entry is a few kilobytes of runtime start-up frames.
//!
//! Targets without an implementation report themselves unsupported and the
//! sweep does not run at all (strings stay allocated), never a guess.

/// Whether this target can scan its native stack.
pub const STACK_SCAN_SUPPORTED: bool = cfg!(all(windows, target_arch = "x86_64"));

/// Offer every 4-byte unit of the live native stack, and the callee-saved
/// registers, to `visit`. Returns the number of units offered, or `None` when
/// the stack bounds are unavailable.
#[cfg(all(windows, target_arch = "x86_64"))]
#[inline(never)]
pub(crate) fn scan_native_stack(visit: &mut dyn FnMut(u32)) -> Option<usize> {
    let mut registers = [0usize; 8];
    let stack_pointer: usize;
    let stack_base: usize;
    // SAFETY: reads registers and the TEB's stack base; touches no memory but
    // the local array.
    unsafe {
        core::arch::asm!(
            "mov [{regs}], rbx",
            "mov [{regs} + 8], rbp",
            "mov [{regs} + 16], rdi",
            "mov [{regs} + 24], rsi",
            "mov [{regs} + 32], r12",
            "mov [{regs} + 40], r13",
            "mov [{regs} + 48], r14",
            "mov [{regs} + 56], r15",
            "mov {sp}, rsp",
            "mov {base}, gs:[8]",
            regs = in(reg) registers.as_mut_ptr(),
            sp = out(reg) stack_pointer,
            base = out(reg) stack_base,
            options(nostack, preserves_flags),
        );
    }
    let registers = std::hint::black_box(registers);
    let mut units = 0usize;
    for word in registers {
        visit(word as u32);
        visit((word >> 32) as u32);
        units += 2;
    }
    // A bound that does not make sense means the TEB read is not what this code
    // assumes: report it rather than scan arbitrary memory. One gibibyte is far
    // beyond any thread stack the runtime creates.
    if stack_base <= stack_pointer || stack_base - stack_pointer > (1 << 30) {
        return None;
    }
    let mut cursor = stack_pointer & !3;
    let end = stack_base & !3;
    while cursor < end {
        // SAFETY: `[sp, base)` is the committed, live part of this thread's
        // stack. The read is volatile because the bytes may be padding.
        visit(unsafe { (cursor as *const u32).read_volatile() });
        cursor += 4;
        units += 1;
    }
    Some(units)
}

#[cfg(not(all(windows, target_arch = "x86_64")))]
pub(crate) fn scan_native_stack(_visit: &mut dyn FnMut(u32)) -> Option<usize> {
    None
}
