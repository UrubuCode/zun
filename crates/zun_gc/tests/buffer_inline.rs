//! Fixed-length `ArrayBuffer`s keep their bytes inline in the heap object;
//! resizable ones (and fixed ones above the inline limit) keep a `ByteBuffer` in
//! a side table. Every `buffer_*` method must answer the same for both, and the
//! inline payload must survive the collector moving and recycling its block.

use std::rc::Rc;
use zun_core::{RuntimeKind, ARRAY_BUFFER_INLINE_MAX_BYTES};
use zun_gc::{Heap, Obj};

fn no_refs(_rid: u32) -> Rc<[usize]> {
    Rc::from(Vec::new())
}

/// Same observable contents, different representation: a small fixed buffer
/// (inline) and a resizable one (side table), both `len` bytes long.
fn pair(heap: &mut Heap, len: usize) -> (Obj, Obj) {
    (
        heap.alloc_buffer(len),
        heap.alloc_resizable_buffer(len, len + 64).unwrap(),
    )
}

/// A fixed-length buffer forced onto the side-table path by its size.
fn big_fixed(heap: &mut Heap) -> Obj {
    heap.alloc_buffer(ARRAY_BUFFER_INLINE_MAX_BYTES + 1)
}

#[test]
fn byte_access_answers_the_same_for_both_representations() {
    let mut heap = Heap::new();
    let (inline, table) = pair(&mut heap, 24);
    let mut answers: Vec<Vec<String>> = Vec::new();
    for buffer in [inline, table] {
        let mut a = Vec::new();
        a.push(format!("{:?}", heap.buffer_len(buffer)));
        a.push(format!("{:?}", heap.buffer_set(buffer, 0, 0xAB)));
        a.push(format!("{:?}", heap.buffer_set(buffer, 23, 0xCD)));
        a.push(format!("{:?}", heap.buffer_set(buffer, 24, 1))); // out of range
        a.push(format!("{:?}", heap.buffer_get(buffer, 0)));
        a.push(format!("{:?}", heap.buffer_get(buffer, 23)));
        a.push(format!("{:?}", heap.buffer_get(buffer, 24)));
        a.push(format!("{:?}", heap.buffer_write_u32(buffer, 4, 0xDEAD_BEEF)));
        a.push(format!("{:?}", heap.buffer_write_u32(buffer, 21, 1))); // straddles the end
        a.push(format!("{:?}", heap.buffer_read_u32(buffer, 4)));
        a.push(format!("{:?}", heap.buffer_read_u32(buffer, 21)));
        a.push(format!("{:?}", heap.buffer_write_f64(buffer, 8, 2.5)));
        a.push(format!("{:?}", heap.buffer_write_f64(buffer, 17, 2.5)));
        a.push(format!("{:?}", heap.buffer_read_f64(buffer, 8)));
        a.push(format!("{:?}", heap.buffer_read_f64(buffer, usize::MAX)));
        let view = heap.buffer_view(buffer, 4, 8).unwrap();
        a.push(format!("{:?}", heap.buffer_view_write_u32(buffer, view, 0, 7)));
        a.push(format!("{:?}", heap.buffer_view_read_u32(buffer, view, 0)));
        a.push(format!("{:?}", heap.buffer_view_read_u32(buffer, view, 8)));
        let dv = heap.data_view(buffer, 0, 24).unwrap();
        a.push(format!("{:?}", heap.data_view_write_u16(buffer, dv, 2, 0x1234, false)));
        a.push(format!("{:?}", heap.data_view_read_u16(buffer, dv, 2, false)));
        a.push(format!("{:?}", heap.data_view_read_u16(buffer, dv, 2, true)));
        a.push(format!("{:?}", heap.data_view_write_f64(buffer, dv, 16, -1.5, true)));
        a.push(format!("{:?}", heap.data_view_read_f64(buffer, dv, 16, true)));
        a.push(format!("{:?}", heap.data_view_read_u32(buffer, dv, 22, true)));
        let slice = heap.buffer_slice(buffer, 2, 20).unwrap();
        let bytes: Vec<_> = (0..heap.buffer_len(slice).unwrap())
            .map(|i| heap.buffer_get(slice, i).unwrap())
            .collect();
        a.push(format!("{bytes:?}"));
        // A slice of an inverted range clamps to empty.
        let empty = heap.buffer_slice(buffer, 30, 3).unwrap();
        a.push(format!("{:?}", heap.buffer_len(empty)));
        answers.push(a);
    }
    assert_eq!(answers[0], answers[1]);
}

#[test]
fn a_non_buffer_is_not_a_buffer() {
    let mut heap = Heap::new();
    let plain = heap.alloc(1, RuntimeKind::TypedInstance, 0);
    let array = heap.alloc_array(2);
    for object in [plain, array] {
        assert_eq!(heap.buffer_len(object), None);
        assert_eq!(heap.buffer_get(object, 0), None);
        assert_eq!(heap.buffer_set(object, 0, 1), None);
        assert_eq!(heap.buffer_detached(object), None);
        assert_eq!(heap.buffer_shared(object), None);
        assert_eq!(heap.buffer_resizable(object), None);
        assert_eq!(heap.buffer_transfer(object, None, true), None);
    }
}

#[test]
fn a_fixed_buffer_answers_the_same_inline_and_out_of_line() {
    let mut heap = Heap::new();
    let small = heap.alloc_buffer(16);
    let big = big_fixed(&mut heap);
    for (buffer, len) in [(small, 16), (big, ARRAY_BUFFER_INLINE_MAX_BYTES + 1)] {
        assert_eq!(heap.buffer_len(buffer), Some(len));
        assert_eq!(heap.buffer_max_byte_length(buffer), Some(len));
        assert_eq!(heap.buffer_resizable(buffer), Some(false));
        assert_eq!(heap.buffer_resize(buffer, 4), Some(false));
        assert_eq!(heap.buffer_len(buffer), Some(len), "a failed resize changed the length");
        assert_eq!(heap.buffer_detached(buffer), Some(false));
        assert_eq!(heap.buffer_shared(buffer), Some(false));
        assert_eq!(heap.buffer_mark_shared(buffer), Some(()));
        assert_eq!(heap.buffer_shared(buffer), Some(true));
        assert_eq!(heap.buffer_get(buffer, len - 1), Some(0));
        assert_eq!(heap.buffer_get(buffer, len), None);
    }
    // The inline one really is inline: it never reached the side table, so
    // growing is impossible by construction, and the resizable one grows.
    let resizable = heap.alloc_resizable_buffer(16, 32).unwrap();
    assert_eq!(heap.buffer_resizable(resizable), Some(true));
    assert_eq!(heap.buffer_max_byte_length(resizable), Some(32));
    assert_eq!(heap.buffer_resize(resizable, 32), Some(true));
    assert_eq!(heap.buffer_resize(resizable, 33), Some(false));
}

#[test]
fn a_detached_buffer_has_no_bytes_in_either_representation() {
    let mut heap = Heap::new();
    let small = heap.alloc_buffer(16);
    let big = big_fixed(&mut heap);
    let resizable = heap.alloc_resizable_buffer(16, 32).unwrap();
    for buffer in [small, big, resizable] {
        let len = heap.buffer_len(buffer).unwrap();
        heap.buffer_set(buffer, 0, 0x5A);
        heap.buffer_set(buffer, 15, 0xA5);
        let target = heap.buffer_transfer(buffer, None, false).expect("transfer");

        assert_eq!(heap.buffer_detached(buffer), Some(true));
        assert_eq!(heap.buffer_len(buffer), Some(0));
        assert_eq!(heap.buffer_get(buffer, 0), None);
        assert_eq!(heap.buffer_set(buffer, 0, 1), Some(false));
        assert_eq!(heap.buffer_read_u32(buffer, 0), None);
        assert_eq!(heap.buffer_write_f64(buffer, 0, 1.0), Some(false));
        assert_eq!(heap.buffer_resize(buffer, 4), Some(false));
        assert_eq!(heap.buffer_resizable(buffer), Some(false));
        assert_eq!(heap.buffer_max_byte_length(buffer), Some(0));
        assert_eq!(heap.buffer_transfer(buffer, None, false), None, "detached twice");

        assert_eq!(heap.buffer_detached(target), Some(false));
        assert_eq!(heap.buffer_len(target), Some(len));
        assert_eq!(heap.buffer_get(target, 0), Some(0x5A));
        assert_eq!(heap.buffer_get(target, 15), Some(0xA5));
    }
    // Only the resizable source passes its growth cap on.
    let last = heap.alloc_resizable_buffer(8, 40).unwrap();
    let kept = heap.buffer_transfer(last, Some(24), false).unwrap();
    assert_eq!(heap.buffer_resizable(kept), Some(true));
    assert_eq!(heap.buffer_max_byte_length(kept), Some(40));
    let fixed = heap.buffer_transfer(kept, Some(4), true).unwrap();
    assert_eq!(heap.buffer_resizable(fixed), Some(false));
    assert_eq!(heap.buffer_len(fixed), Some(4));
    // Growing past a source's cap fails, as it did before.
    let capped = heap.alloc_resizable_buffer(4, 8).unwrap();
    assert_eq!(heap.buffer_transfer(capped, Some(9), false), None);
}

#[test]
fn shared_brand_survives_detach_for_inline_buffers() {
    let mut heap = Heap::new();
    let buffer = heap.alloc_buffer(8);
    heap.buffer_mark_shared(buffer);
    let target = heap.buffer_transfer(buffer, None, true).unwrap();
    assert_eq!(heap.buffer_shared(buffer), Some(true));
    assert_eq!(heap.buffer_shared(target), Some(false));
}

#[test]
fn inline_bytes_survive_moves_and_recycling() {
    let mut heap = Heap::new();
    let mut keep: Vec<Obj> = Vec::new();
    for round in 0..40usize {
        let len = round * 5; // 0, 5, 10, ... crosses slot boundaries
        let buffer = heap.alloc_buffer(len);
        for i in 0..len {
            heap.buffer_set(buffer, i, (round + i) as u8);
        }
        if round % 3 == 0 {
            keep.push(buffer);
        }
        // Garbage of assorted sizes, including ones that share a total size
        // with the buffers above.
        for g in 0..6 {
            heap.alloc_buffer(round + g);
            heap.alloc(1, RuntimeKind::TypedInstance, g);
        }
    }
    let check = |heap: &Heap, keep: &[Obj]| {
        for (n, &buffer) in keep.iter().enumerate() {
            let round = n * 3;
            let len = round * 5;
            assert_eq!(heap.buffer_len(buffer), Some(len));
            for i in 0..len {
                assert_eq!(heap.buffer_get(buffer, i), Some((round + i) as u8), "round {round} byte {i}");
            }
        }
        heap.verify_runtime_kinds();
    };
    check(&heap, &keep);

    // Non-moving full collection: the garbage's blocks go on the free list.
    unsafe { heap.collect(&keep, &no_refs) };
    check(&heap, &keep);

    // Reuse those blocks, then move everything.
    for i in 0..200 {
        heap.alloc_buffer(i % 37);
    }
    check(&heap, &keep);
    unsafe { heap.collect_young_evacuating(&mut keep, &no_refs, &mut |_| {}) };
    check(&heap, &keep);
    unsafe { heap.compact(&mut keep, &no_refs) };
    check(&heap, &keep);
}

/// The free list is keyed by the TOTAL body size, so a block freed by a typed
/// instance with 3 fields may be handed to a buffer whose payload is 3 slots
/// (a 16-byte buffer: 1 length word + 2 byte slots), and vice versa. Keying by
/// field count alone would size the buffer at 0 fields and hand it an
/// undersized block; its writes would then land in the neighbour.
#[test]
fn the_free_list_is_keyed_by_total_size_not_field_count() {
    let mut heap = Heap::new();
    const N: usize = 50;

    // 3-field instances die; their blocks are 5 slots each.
    for _ in 0..N {
        heap.alloc(1, RuntimeKind::TypedInstance, 3);
    }
    unsafe { heap.collect(&[], &no_refs) };
    assert_eq!(heap.compaction_plan().live_objects, 0);

    // 16-byte buffers (payload 3 slots, total 5) take those blocks.
    let buffers: Vec<Obj> = (0..N).map(|_| heap.alloc_buffer(16)).collect();
    for (n, &buffer) in buffers.iter().enumerate() {
        for i in 0..16 {
            assert_eq!(heap.buffer_get(buffer, i), Some(0), "a recycled block was not zeroed");
            heap.buffer_set(buffer, i, (n + 0x80) as u8);
        }
    }
    let plan = heap.compaction_plan();
    assert_eq!(plan.live_objects, N);
    assert_eq!(plan.live_slots, N * 5, "a buffer was sized as something else");
    for (n, &buffer) in buffers.iter().enumerate() {
        for i in 0..16 {
            assert_eq!(heap.buffer_get(buffer, i), Some((n + 0x80) as u8), "buffer {n} was clobbered");
        }
    }

    // And back: the buffers die, 3-field instances take their blocks and must
    // see themselves as 3-field objects.
    unsafe { heap.collect(&[], &no_refs) };
    let objects: Vec<Obj> = (0..N)
        .map(|_| heap.alloc(1, RuntimeKind::TypedInstance, 3))
        .collect();
    for &object in &objects {
        assert_eq!(heap.field_count(object), Some(3));
        for slot in 0..3 {
            assert_eq!(object.field(slot), 0, "a recycled block was not zeroed");
        }
    }
    assert_eq!(heap.compaction_plan().live_slots, N * 5);
    heap.verify_runtime_kinds();
}

/// The dangerous direction: small blocks recycled for a much larger payload.
/// Zero-length buffers are 3 slots; a 64-byte buffer needs 2 + 9. Handing it a
/// 3-slot block would let its bytes run over the next object's header.
#[test]
fn a_small_freed_block_is_never_handed_to_a_larger_payload() {
    let mut heap = Heap::new();
    const N: usize = 50;
    for _ in 0..N {
        heap.alloc_buffer(0);
    }
    unsafe { heap.collect(&[], &no_refs) };

    let buffers: Vec<Obj> = (0..N).map(|_| heap.alloc_buffer(64)).collect();
    for (n, &buffer) in buffers.iter().enumerate() {
        for i in 0..64 {
            heap.buffer_set(buffer, i, n as u8);
        }
    }
    for (n, &buffer) in buffers.iter().enumerate() {
        assert_eq!(heap.buffer_len(buffer), Some(64), "buffer {n} lost its length word");
        for i in 0..64 {
            assert_eq!(heap.buffer_get(buffer, i), Some(n as u8), "buffer {n} byte {i}");
        }
    }
    assert_eq!(heap.compaction_plan().live_slots, N * (2 + 1 + 8));
    heap.verify_runtime_kinds();
}
