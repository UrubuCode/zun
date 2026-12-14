//! Host helpers reached by the generic helper-call path of the Tier 1 importer
//! (`translate::host_helper`), one per [`zun_il::Opcode::host_helper`] row.
//!
//! These `extern "C"` symbols are linked into generated native code by address
//! (see `Jit::build_*_builder` in `lib.rs`). Signatures, visibility and
//! attributes are the FFI contract and must not change.
//!
//! **One semantic, two callers.** Each body here is marshalling plus the
//! safepoint protocol around *the same `zun_gc::Heap` method Tier 0's own arm
//! calls* — `heap.alloc_dynamic()` for `new.dynamic`, `heap.global_object()`
//! for `realm.global` (see the arms in `zun_interp/src/lib.rs`). There is no
//! second copy of the semantic to drift: if the heap method changes, both tiers
//! change with it.

/// The address of the helper named by a [`zun_il::Opcode::host_helper`] row.
///
/// Rust has no way to look a symbol up by name in its own binary, so this is
/// where a name from the master table meets a function pointer. It is not a
/// second list of opcode knowledge: it holds no opcode, arity or operand fact,
/// and `every_table_helper_has_an_address` fails if the table names a symbol
/// this does not answer for.
///
/// # Panics
/// On an unknown symbol, which means a new table row landed without its thunk.
pub fn host_thunk_address(symbol: &str) -> *const u8 {
    match symbol {
        "zun_jit_new_dynamic" => zun_jit_new_dynamic as *const u8,
        "zun_jit_realm_global" => zun_jit_realm_global as *const u8,
        other => panic!("the opcode table names host helper {other}, which has no thunk"),
    }
}

/// The frame-publication half of a helper declared `may_gc`.
///
/// The compiled call site has already stopped at this call and passed its
/// `sp`/`fp`; publishing them lets a collection taken inside the helper consume
/// the registered stack maps of this compiled frame and of every compiled
/// caller, exactly as `zun_gc::zun_rt_alloc`'s slow path does. With no stack-map
/// registry active (an AOT or test process that never registered one) there is
/// nothing to publish and the closure runs as it stands.
///
/// Today `Heap::alloc_dynamic` and `Heap::global_object` do not themselves run a
/// collection — the cadence lives in `zun_rt_alloc` — so this never *observes* a
/// move. It is here because the call site already treats the call as a safepoint
/// (stack maps on every live reference), and a helper that allocates without
/// publishing its frame is the exact shape of bug that only shows up under GC
/// pressure much later.
///
/// It is not a cost worth avoiding: measured on the release build, 2 000 000
/// iterations of a hot loop allocating one dynamic object each, removing the
/// publication entirely changed nothing (6775–6932 ms against 6887–7029 ms with
/// it). So the publication stays, and whatever makes a helper-heavy loop slow is
/// elsewhere — see the `new.dynamic` note in `docs/refactor-findings.md`.
///
/// # Safety
/// `caller_sp` / `caller_fp` must be the live compiled frame of the call site.
unsafe fn at_safepoint<R>(caller_sp: usize, caller_fp: usize, body: impl FnOnce() -> R) -> R {
    if !zun_gc::with_active_stack_map_registry(|registry| registry.is_some()) {
        return body();
    }
    let _frame = unsafe { zun_gc::SuspendedFrameScope::enter_at_call(caller_sp, caller_fp) };
    body()
}

/// `new.dynamic`: allocate an object backed by a dynamic property dictionary.
///
/// Tier 0's arm is `with_current_heap_mut(|heap| heap.alloc_dynamic())`; this is
/// that call, at a published safepoint.
///
/// # Safety
/// As [`at_safepoint`].
pub unsafe extern "C" fn zun_jit_new_dynamic(caller_sp: usize, caller_fp: usize) -> i64 {
    unsafe {
        at_safepoint(caller_sp, caller_fp, || {
            zun_gc::with_current_heap_mut(|heap| heap.alloc_dynamic().addr() as i64)
        })
    }
}

/// `realm.global`: the per-realm global singleton, allocated on first use.
///
/// Tier 0's arm is `with_current_heap_mut(|heap| heap.global_object())`.
///
/// # Safety
/// As [`at_safepoint`].
pub unsafe extern "C" fn zun_jit_realm_global(caller_sp: usize, caller_fp: usize) -> i64 {
    unsafe {
        at_safepoint(caller_sp, caller_fp, || {
            zun_gc::with_current_heap_mut(|heap| heap.global_object().addr() as i64)
        })
    }
}

#[cfg(test)]
mod tests {
    /// Every helper the master opcode table names has a thunk here. Without
    /// this, a new table row would compile and only fail when the JIT built its
    /// symbol list at run time.
    #[test]
    fn every_table_helper_has_an_address() {
        for &op in zun_il::Opcode::ALL {
            if let Some(helper) = op.host_helper() {
                assert!(
                    !super::host_thunk_address(helper.symbol).is_null(),
                    "{}: {} resolved to null",
                    op.mnemonic(),
                    helper.symbol
                );
            }
        }
    }
}
