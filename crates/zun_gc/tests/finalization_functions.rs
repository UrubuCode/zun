//! Functions as targets and unregister tokens of a finalization registry.

use zun_core::{Any, FunctionHandle, RuntimeKind};
use zun_gc::{Heap, Obj};

fn collect(heap: &mut Heap, roots: &[Obj]) {
    unsafe { heap.collect(roots, &|_| std::rc::Rc::from(Vec::new())) };
}

#[test]
fn a_capturing_function_is_finalized_with_its_environment() {
    let mut heap = Heap::new();
    let environment = heap.alloc(1, RuntimeKind::TypedInstance, 0);
    let target = FunctionHandle::new(3, Some(environment.addr() as usize));
    heap.finalization_register_identity(target.into(), Any::int(7), FunctionHandle::new(5, None), None);
    collect(&mut heap, &[environment]);
    assert!(heap.finalization_drain_records().is_empty());
    collect(&mut heap, &[]);
    assert_eq!(heap.finalization_drain_records().len(), 1);
    collect(&mut heap, &[]);
    assert!(heap.finalization_drain_records().is_empty());
}

#[test]
fn a_function_without_captures_is_never_finalized_and_can_be_unregistered() {
    let mut heap = Heap::new();
    let target = FunctionHandle::new(3, None);
    let cleanup = FunctionHandle::new(5, None);
    heap.finalization_register_identity(target.into(), Any::int(7), cleanup, Some(target.into()));
    collect(&mut heap, &[]);
    assert!(heap.finalization_drain_records().is_empty());
    assert!(!heap.finalization_unregister_identity(FunctionHandle::new(4, None).into()));
    assert!(heap.finalization_unregister_identity(target.into()));
    assert!(!heap.finalization_unregister_identity(target.into()));
}

#[test]
fn functions_sharing_an_environment_are_different_tokens() {
    let mut heap = Heap::new();
    let environment = heap.alloc(1, RuntimeKind::TypedInstance, 0);
    let shared = Some(environment.addr() as usize);
    let (first, second) = (FunctionHandle::new(3, shared), FunctionHandle::new(4, shared));
    let cleanup = FunctionHandle::new(5, None);
    heap.finalization_register_identity(first.into(), Any::int(1), cleanup, Some(first.into()));
    assert!(!heap.finalization_unregister_identity(second.into()));
    assert!(!heap.finalization_unregister_identity(environment.into()));
    assert!(heap.finalization_unregister_identity(first.into()));
}
