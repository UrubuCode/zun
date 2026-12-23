//! The `new.target` an instance was constructed with, when it is not its own
//! class.
//!
//! On the typed path `new.target` is the instance's header type id, for free:
//! `new C()` allocates C's layout, so the header *is* NewTarget. The exception
//! is a construction that names a different one —
//! `Reflect.construct(F, args, NT)`, a bound constructor, or a run-time class
//! calling `super` into a typed class. Those record it beside the instance, the
//! way a deleted declared field is recorded: a private-symbol property on the
//! instance bag, which the collector already traces and relocates.
//!
//! It has to live on the instance rather than in a frame: `new.target` stays
//! readable from an arrow created in the constructor and called afterwards.

use crate::{Heap, Obj};

impl Heap {
    /// The recorded `new.target` of `instance` when it is a class descriptor or
    /// another non-function value.
    pub fn new_target_override(&self, instance: Obj) -> Option<zun_core::Any> {
        self.dynamic_get_symbol(instance, self.new_target_key?)
    }

    /// The recorded `new.target` of `instance` when it is a function value.
    /// A function does not box into `Any`, so it rides the function lane of the
    /// same key; exactly one of the two accessors answers.
    pub fn new_target_override_function(&self, instance: Obj) -> Option<zun_core::FunctionHandle> {
        self.dynamic_get_symbol_function(instance, self.new_target_key?)
    }

    /// Record the `new.target` an instance was constructed with.
    pub fn set_new_target_override(&mut self, instance: Obj, new_target: zun_core::Any) {
        let key = self.ensure_new_target_key();
        self.ensure_instance_bag(instance);
        self.dynamic_set_symbol(instance, key, new_target);
    }

    /// [`Heap::set_new_target_override`] for a function-valued NewTarget.
    pub fn set_new_target_override_function(
        &mut self,
        instance: Obj,
        new_target: zun_core::FunctionHandle,
    ) {
        let key = self.ensure_new_target_key();
        self.ensure_instance_bag(instance);
        self.dynamic_set_symbol_function(instance, key, new_target);
    }

    fn ensure_new_target_key(&mut self) -> zun_core::SymbolId {
        match self.new_target_key {
            Some(key) => key,
            None => {
                let key = self.private_symbol_create("new.target".to_owned());
                self.new_target_key = Some(key);
                key
            }
        }
    }
}
