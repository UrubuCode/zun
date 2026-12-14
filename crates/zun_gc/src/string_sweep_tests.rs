//! The string sweep: one test per container kind that can hold a handle, the
//! native-stack scan, the explicit roots and the verification mode.
//!
//! Container tests sweep with the native-stack scan off (`sweep_strings_inner`
//! with `scan_stack = false`): the test keeps the handles in locals to assert on
//! them afterwards, and the stack scan would (correctly) keep those alive.

use super::*;

fn keep_and_drop(heap: &mut Heap) -> (u32, u32) {
    (heap.intern_string("kept"), heap.intern_string("dropped"))
}

fn sweep(heap: &mut Heap) {
    heap.sweep_strings_inner(&[], false).expect("sweep ran");
}

fn assert_kept_and_freed(heap: &Heap, kept: u32, dropped: u32) {
    assert!(heap.string_is_allocated(kept), "the reachable handle was freed");
    assert!(!heap.string_is_allocated(dropped), "the unreachable handle survived");
}

/// A heap whose slot 0 is occupied, so every handle a test interns is non-zero
/// and the pinned slot cannot be mistaken for one of them.
///
/// It used to intern a string here and assert it landed in slot 0, which held
/// only because nothing had interned yet. `Heap::new()` now reserves slot 0 as
/// the empty string, so the occupying intern is gone and the first handle a
/// test gets is 1.
fn heap_with_pinned_zero() -> Heap {
    let heap = Heap::new();
    assert!(heap.string_is_allocated(0), "slot 0 is reserved at heap birth");
    heap
}

#[test]
fn slot_zero_is_pinned() {
    let mut heap = heap_with_pinned_zero();
    sweep(&mut heap);
    assert!(heap.string_is_allocated(0));
}

#[test]
fn explicit_roots_keep_a_handle() {
    let mut heap = heap_with_pinned_zero();
    let (kept, dropped) = keep_and_drop(&mut heap);
    heap.sweep_strings_inner(&[kept], false).unwrap();
    assert_kept_and_freed(&heap, kept, dropped);
}

#[test]
fn typed_string_field_keeps_a_handle_and_a_layout_is_honoured() {
    let mut heap = heap_with_pinned_zero();
    heap.register_string_slots(7, vec![1]);
    let owner = heap.alloc(7, crate::RuntimeKind::TypedInstance, 3);
    let (kept, dropped) = keep_and_drop(&mut heap);
    owner.set_field(1, u64::from(kept));
    // Slot 0 is an integer that happens to equal `dropped`: a published layout
    // says it is not a handle, so it must not retain the string.
    owner.set_field(0, u64::from(dropped));
    sweep(&mut heap);
    assert_kept_and_freed(&heap, kept, dropped);
}

#[test]
fn a_type_without_a_layout_is_scanned_conservatively() {
    let mut heap = heap_with_pinned_zero();
    let owner = heap.alloc(9, crate::RuntimeKind::TypedInstance, 2);
    let (kept, dropped) = keep_and_drop(&mut heap);
    owner.set_field(1, u64::from(kept));
    sweep(&mut heap);
    assert!(heap.string_is_allocated(kept));
    assert!(!heap.string_is_allocated(dropped));
}

#[test]
fn any_typed_field_keeps_a_handle() {
    let mut heap = heap_with_pinned_zero();
    heap.register_string_slots(7, vec![]);
    let owner = heap.alloc(7, crate::RuntimeKind::TypedInstance, 2);
    let (kept, dropped) = keep_and_drop(&mut heap);
    heap.store_any_field(owner, 1, zun_core::Any::string(kept));
    sweep(&mut heap);
    assert_kept_and_freed(&heap, kept, dropped);
}

#[test]
fn array_element_keeps_a_handle() {
    let mut heap = heap_with_pinned_zero();
    let array = heap.alloc_array(0);
    let (kept, dropped) = keep_and_drop(&mut heap);
    heap.array_push(array, zun_core::Any::string(kept));
    sweep(&mut heap);
    assert_kept_and_freed(&heap, kept, dropped);
}

#[test]
fn dynamic_property_keeps_a_handle() {
    let mut heap = heap_with_pinned_zero();
    let object = heap.alloc_dynamic();
    let (kept, dropped) = keep_and_drop(&mut heap);
    heap.dynamic_set(object, "name", zun_core::Any::string(kept));
    sweep(&mut heap);
    assert_kept_and_freed(&heap, kept, dropped);
}

#[test]
fn dynamic_prototype_link_keeps_a_handle() {
    let mut heap = heap_with_pinned_zero();
    let object = heap.alloc_dynamic();
    let (kept, dropped) = keep_and_drop(&mut heap);
    heap.dynamic_set_prototype(object, Some(zun_core::Any::string(kept)));
    sweep(&mut heap);
    assert_kept_and_freed(&heap, kept, dropped);
}

#[test]
fn symbol_keyed_property_keeps_a_handle() {
    let mut heap = heap_with_pinned_zero();
    let object = heap.alloc_dynamic();
    let symbol = heap.symbol_create(Some("tag"));
    let (kept, dropped) = keep_and_drop(&mut heap);
    heap.dynamic_set_symbol(object, symbol, zun_core::Any::string(kept));
    sweep(&mut heap);
    assert_kept_and_freed(&heap, kept, dropped);
}

#[test]
fn map_key_and_value_keep_handles() {
    let mut heap = heap_with_pinned_zero();
    let map = heap.alloc_map();
    let key = heap.intern_string("key");
    let value = heap.intern_string("value");
    let dropped = heap.intern_string("dropped");
    heap.map_insert(map, zun_core::Any::string(key), zun_core::Any::string(value));
    sweep(&mut heap);
    assert!(heap.string_is_allocated(key));
    assert!(heap.string_is_allocated(value));
    assert!(!heap.string_is_allocated(dropped));
    // The key still compares by text after the sweep.
    let probe = heap.intern_string("key");
    assert!(heap.map_get(map, zun_core::Any::string(probe)).is_some());
}

#[test]
fn deleted_map_key_stays_readable_for_probes() {
    let mut heap = heap_with_pinned_zero();
    let map = heap.alloc_map();
    let key = heap.intern_string("gone");
    heap.map_insert(map, zun_core::Any::string(key), zun_core::Any::int(1));
    heap.map_remove(map, zun_core::Any::string(key));
    sweep(&mut heap);
    // Whatever the table kept of the deleted entry, a later probe must be safe.
    let probe = heap.intern_string("gone");
    assert_eq!(heap.map_has(map, zun_core::Any::string(probe)), Some(false));
}

#[test]
fn set_member_keeps_a_handle() {
    let mut heap = heap_with_pinned_zero();
    let set = heap.alloc_set();
    let (kept, dropped) = keep_and_drop(&mut heap);
    heap.set_add(set, zun_core::Any::string(kept));
    sweep(&mut heap);
    assert_kept_and_freed(&heap, kept, dropped);
}

#[test]
fn promise_result_keeps_a_handle() {
    let mut heap = heap_with_pinned_zero();
    let promise = heap.alloc_promise();
    let (kept, dropped) = keep_and_drop(&mut heap);
    heap.promise_resolve(promise, zun_core::Any::string(kept));
    sweep(&mut heap);
    assert_kept_and_freed(&heap, kept, dropped);
}

#[test]
fn promise_rejection_reason_keeps_a_handle() {
    let mut heap = heap_with_pinned_zero();
    let promise = heap.alloc_promise();
    let (kept, dropped) = keep_and_drop(&mut heap);
    heap.promise_reject_value(promise, zun_core::Any::string(kept), "boom");
    sweep(&mut heap);
    assert_kept_and_freed(&heap, kept, dropped);
}

#[test]
fn generator_arguments_and_frame_keep_handles() {
    let mut heap = heap_with_pinned_zero();
    let argument = heap.intern_string("argument");
    let local = heap.intern_string("local");
    let pending = heap.intern_string("pending");
    let dropped = heap.intern_string("dropped");
    let generator = heap.alloc_generator(1, vec![zun_core::Any::string(argument)]);
    heap.generator_frame_set(
        generator,
        GeneratorFrame {
            method_rid: 1,
            pc: 0,
            locals: vec![zun_core::Any::string(local)],
            eval_stack: vec![],
        },
    );
    heap.generator_state_mut(generator).unwrap().pending_return = zun_core::Any::string(pending);
    sweep(&mut heap);
    assert!(heap.string_is_allocated(argument));
    assert!(heap.string_is_allocated(local));
    assert!(heap.string_is_allocated(pending));
    assert!(!heap.string_is_allocated(dropped));
}

#[test]
fn static_store_keeps_a_handle() {
    let mut heap = heap_with_pinned_zero();
    let (kept, dropped) = keep_and_drop(&mut heap);
    heap.static_set(1, 1, zun_core::Any::string(kept));
    sweep(&mut heap);
    assert_kept_and_freed(&heap, kept, dropped);
}

#[test]
fn statics_object_and_global_object_keep_handles() {
    let mut heap = heap_with_pinned_zero();
    let statics = heap.statics_object();
    let global = heap.global_object();
    let (a, b) = keep_and_drop(&mut heap);
    heap.dynamic_set(statics, "1:2", zun_core::Any::string(a));
    heap.dynamic_set(global, "x", zun_core::Any::string(b));
    sweep(&mut heap);
    assert!(heap.string_is_allocated(a));
    assert!(heap.string_is_allocated(b));
}

#[test]
fn pending_finalizer_held_value_keeps_a_handle() {
    let mut heap = heap_with_pinned_zero();
    let target = heap.alloc(3, crate::RuntimeKind::TypedInstance, 0);
    let (kept, dropped) = keep_and_drop(&mut heap);
    heap.finalization_register_with_held(
        target,
        zun_core::Any::string(kept),
        zun_core::FunctionHandle::new(1, None),
        0,
    );
    sweep(&mut heap);
    assert_kept_and_freed(&heap, kept, dropped);
}

#[test]
fn a_freed_slot_is_reused_once_quarantine_allows() {
    let mut heap = heap_with_pinned_zero();
    heap.set_verify_strings(false);
    let doomed = heap.intern_string("doomed");
    sweep(&mut heap);
    assert!(!heap.string_is_allocated(doomed));
    let reused = heap.intern_string("fresh");
    assert_eq!(reused, doomed, "a freed slot goes back on the free list");
    assert_eq!(heap.string(reused).as_str(), "fresh");
}

#[test]
fn verification_mode_holds_a_freed_slot_back_and_catches_a_stale_read() {
    let mut heap = heap_with_pinned_zero();
    heap.set_verify_strings(true);
    let doomed = heap.intern_string("doomed");
    sweep(&mut heap);
    // Held back: the next interning does not take the slot.
    let fresh = heap.intern_string("fresh");
    assert_ne!(fresh, doomed);
    let stale = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        heap.try_string(doomed).map(|text| text.len())
    }));
    assert!(stale.is_err(), "a read of a freed handle must be caught");
    // After enough sweeps the quarantine releases the slot.
    for _ in 0..6 {
        sweep(&mut heap);
    }
    let again = heap.intern_string("again");
    assert!(again == doomed || again == fresh, "a released slot is reused");
}

#[test]
fn a_handle_held_only_on_the_native_stack_survives() {
    if !Heap::string_sweep_supported() {
        return;
    }
    let mut heap = heap_with_pinned_zero();
    let held = heap.intern_string("held on the stack");
    let stats = heap.sweep_strings(&[]).expect("the sweep ran");
    assert!(stats.stack_units > 0);
    assert!(heap.string_is_allocated(std::hint::black_box(held)));
}

#[test]
fn the_stack_scan_finds_a_handle_inside_a_deeper_frame() {
    if !Heap::string_sweep_supported() {
        return;
    }
    #[inline(never)]
    fn holder(heap: &mut Heap, depth: u32, handle: u32) -> bool {
        let local = std::hint::black_box([handle, handle ^ 0]);
        if depth == 0 {
            heap.sweep_strings(&[]).expect("the sweep ran");
        } else {
            holder(heap, depth - 1, handle);
        }
        heap.string_is_allocated(std::hint::black_box(local[0]))
    }
    let mut heap = heap_with_pinned_zero();
    let handle = heap.intern_string("deep");
    assert!(holder(&mut heap, 8, handle));
}

#[test]
fn a_handle_that_nothing_holds_is_freed_by_the_real_sweep() {
    if !Heap::string_sweep_supported() {
        return;
    }
    #[inline(never)]
    fn churn(heap: &mut Heap) {
        for index in 0..2000 {
            heap.intern_string(format!("temporary {index}"));
        }
    }
    let mut heap = heap_with_pinned_zero();
    churn(&mut heap);
    let stats = heap.sweep_strings(&[]).expect("the sweep ran");
    // A few units of stack debris may keep a handful alive; nothing like 2000.
    assert!(stats.live < 64, "{} of 2000 temporaries survived", stats.live);
    assert!(heap.string_live_count() < 64);
}

#[test]
fn a_registered_range_is_scanned_conservatively() {
    let mut heap = heap_with_pinned_zero();
    let (kept, dropped) = keep_and_drop(&mut heap);
    let packed: Vec<u64> = vec![7, u64::from(kept), 0];
    let scope = ConservativeRangeScope::of(&packed);
    sweep(&mut heap);
    assert_kept_and_freed(&heap, kept, dropped);
    drop(scope);
    sweep(&mut heap);
    assert!(!heap.string_is_allocated(kept));
}

#[test]
fn a_provider_keeps_handles_only_while_registered() {
    unsafe fn append(owner: *mut (), out: &mut Vec<u32>) -> bool {
        out.push(unsafe { *(owner as *const u32) });
        true
    }
    let mut heap = heap_with_pinned_zero();
    let (kept, dropped) = keep_and_drop(&mut heap);
    let mut cell = kept;
    let scope = unsafe { StringRootScope::enter(&mut cell as *mut u32 as *mut (), append) };
    sweep(&mut heap);
    assert_kept_and_freed(&heap, kept, dropped);
    drop(scope);
    sweep(&mut heap);
    assert!(!heap.string_is_allocated(kept));
}

#[test]
fn an_inhibit_guard_refuses_the_sweep() {
    if !Heap::string_sweep_supported() {
        return;
    }
    let mut heap = heap_with_pinned_zero();
    let guard = StringSweepInhibit::enter();
    assert!(heap.sweep_strings(&[]).is_none());
    assert!(!heap.string_sweep_due());
    drop(guard);
    assert!(heap.sweep_strings(&[]).is_some());
}

#[test]
fn the_trigger_is_bytes_interned_against_what_survived() {
    let mut heap = heap_with_pinned_zero();
    heap.set_stress_strings(false);
    assert!(!heap.string_sweep_wanted());
    let block = "x".repeat(300 * 1024);
    for _ in 0..3 {
        heap.intern_string(block.as_str());
    }
    assert!(!heap.string_sweep_wanted(), "900 KiB is below the 1 MiB floor");
    heap.intern_string(block.as_str());
    assert!(heap.string_sweep_wanted());
    // What survives raises the bar: after a sweep that kept 1.2 MiB alive, the
    // next one waits for as much new text as that.
    let mut keep = Vec::new();
    let array = heap.alloc_array(0);
    for _ in 0..4 {
        let handle = heap.intern_string(block.as_str());
        heap.array_push(array, zun_core::Any::string(handle));
        keep.push(handle);
    }
    sweep(&mut heap);
    assert!(!heap.string_sweep_wanted());
    heap.intern_string(block.as_str());
    assert!(!heap.string_sweep_wanted(), "300 KiB against 1.2 MiB kept alive");
    for _ in 0..4 {
        heap.intern_string(block.as_str());
    }
    assert!(heap.string_sweep_wanted());
    assert_eq!(keep.len(), 4);
    sweep(&mut heap);
    assert!(!heap.string_sweep_wanted());
}

#[test]
fn stress_mode_wants_a_sweep_after_any_interning() {
    let mut heap = Heap::new();
    heap.set_stress_strings(true);
    assert!(!heap.string_sweep_wanted());
    heap.intern_string("one");
    assert!(heap.string_sweep_wanted());
}

#[test]
fn a_provider_that_cannot_vouch_refuses_the_sweep() {
    unsafe fn cannot(_owner: *mut (), _out: &mut Vec<u32>) -> bool {
        false
    }
    let mut heap = heap_with_pinned_zero();
    let doomed = heap.intern_string("doomed");
    let scope = unsafe { StringRootScope::enter(std::ptr::null_mut(), cannot) };
    assert!(heap.sweep_strings_inner(&[], false).is_none());
    assert!(heap.string_is_allocated(doomed));
    drop(scope);
    assert!(heap.sweep_strings_inner(&[], false).is_some());
}

#[test]
fn a_rope_node_is_accounted_at_its_own_size_until_it_is_flattened() {
    let mut heap = heap_with_pinned_zero();
    let before = heap.string_live_bytes();
    let big = zun_core::ZStr::from("a".repeat(2 * 1024 * 1024));
    let piece = zun_core::ZStr::from("b");
    // 2 MiB of text, but the node holds only two references: it must not count
    // as 2 MiB, or a loop of appends would sweep on every step.
    let mut handles = Vec::new();
    for _ in 0..1000 {
        handles.push(heap.intern_string(big.concat(&piece)));
    }
    assert!(
        !heap.string_sweep_wanted(),
        "1000 unflattened nodes over a 2 MiB string must not trigger a sweep"
    );
    let node_cost = (heap.string_live_bytes() - before) / 1000;
    assert!(node_cost < 512, "a node was charged {node_cost} bytes");

    // Flattening materializes the text: it counts towards the next sweep, and a
    // sweep re-measures the survivors at their real size.
    let wanted_before = heap.string_sweep_wanted();
    let text_len = heap.string(handles[0]).as_str().len();
    assert_eq!(text_len, 2 * 1024 * 1024 + 1);
    assert!(!wanted_before);
    assert!(heap.string_sweep_wanted(), "a flatten of 2 MiB must make a sweep due");
    let stats = heap.sweep_strings_inner(&[handles[0]], false).expect("sweep ran");
    assert!(
        stats.live_bytes >= text_len,
        "the survivor's flattened text must be counted after the sweep ({})",
        stats.live_bytes
    );
    // Freed nodes subtract exactly what they were charged.
    assert_eq!(stats.live, 2, "slot zero and the kept node");
}

/// Slot 0 is the empty string because the table reserves it, not because of
/// what a program happens to intern first.
///
/// A zero handle is the "no string" of a string field that was never written,
/// so the text it reads back is observable. It used to be whatever was interned
/// first: reorder the prelude and every unwritten string field answers a
/// different live string. `class B0 { s: string } class T extends B0 { s: string }`
/// reaches that state, and `new T().s` is the read.
#[test]
fn slot_zero_is_the_empty_string_before_anything_is_interned() {
    let mut heap = Heap::new();
    assert_eq!(heap.string(0).as_str(), "", "the reserved slot must be empty");
    // Whatever a program interns first lands elsewhere, so it cannot become the
    // answer an unwritten field reads.
    let first = heap.intern_string("Math");
    assert_ne!(first, 0, "an interned string must never take the reserved slot");
    assert_eq!(heap.string(0).as_str(), "", "interning must not redefine slot 0");
}
