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
    heap.finalization_register_identity(target.into(), Any::int(7), FunctionHandle::new(5, None), None, 0);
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
    heap.finalization_register_identity(target.into(), Any::int(7), cleanup, Some(target.into()), 0);
    collect(&mut heap, &[]);
    assert!(heap.finalization_drain_records().is_empty());
    assert!(!heap.finalization_unregister_identity(FunctionHandle::new(4, None).into(), 0));
    assert!(heap.finalization_unregister_identity(target.into(), 0));
    assert!(!heap.finalization_unregister_identity(target.into(), 0));
}

#[test]
fn functions_sharing_an_environment_are_different_tokens() {
    let mut heap = Heap::new();
    let environment = heap.alloc(1, RuntimeKind::TypedInstance, 0);
    let shared = Some(environment.addr() as usize);
    let (first, second) = (FunctionHandle::new(3, shared), FunctionHandle::new(4, shared));
    let cleanup = FunctionHandle::new(5, None);
    heap.finalization_register_identity(first.into(), Any::int(1), cleanup, Some(first.into()), 0);
    assert!(!heap.finalization_unregister_identity(second.into(), 0));
    assert!(!heap.finalization_unregister_identity(environment.into(), 0));
    assert!(heap.finalization_unregister_identity(first.into(), 0));
}

/// §26.2.3.3: `unregister` removes only cells of the registry it was called
/// on. The scan matched the token alone, so two registries sharing a token
/// cleared each other's cells.
#[test]
fn a_token_is_scoped_to_the_registry_that_registered_it() {
    let mut heap = Heap::new();
    let first = heap.alloc(1, RuntimeKind::TypedInstance, 0);
    let second = heap.alloc(1, RuntimeKind::TypedInstance, 0);
    let token = heap.alloc(1, RuntimeKind::TypedInstance, 0);
    let target = FunctionHandle::new(3, None);
    let cleanup = FunctionHandle::new(5, None);
    let registries = [first.addr() as usize, second.addr() as usize];
    for registry in registries {
        heap.finalization_register_identity(
            target.into(),
            Any::int(1),
            cleanup,
            Some(token.into()),
            registry,
        );
    }
    // Each registry clears exactly its own cell, and only once.
    assert!(heap.finalization_unregister_identity(token.into(), registries[1]));
    assert!(!heap.finalization_unregister_identity(token.into(), registries[1]));
    assert!(heap.finalization_unregister_identity(token.into(), registries[0]));
    assert!(!heap.finalization_unregister_identity(token.into(), registries[0]));
}

/// The registry address is held weakly, so compaction has to rewrite it or the
/// scoping above starts matching nothing.
#[test]
fn the_registry_address_survives_a_compaction() {
    let mut heap = Heap::new();
    let doomed = heap.alloc(1, RuntimeKind::TypedInstance, 0);
    let registry = heap.alloc(1, RuntimeKind::TypedInstance, 0);
    let token = heap.alloc(1, RuntimeKind::TypedInstance, 0);
    heap.finalization_register_identity(
        FunctionHandle::new(3, None).into(),
        Any::int(1),
        FunctionHandle::new(5, None),
        Some(token.into()),
        registry.addr() as usize,
    );
    drop(doomed);
    // Compaction reports the relocated addresses by rewriting the root list.
    let mut roots = vec![registry, token];
    unsafe { heap.collect_and_compact(&mut roots, &|_| std::rc::Rc::from(Vec::new())) };
    let (registry, token) = (roots[0], roots[1]);
    assert!(heap.finalization_unregister_identity(token.into(), registry.addr() as usize));
}
