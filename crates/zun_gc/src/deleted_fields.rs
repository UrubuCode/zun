//! Declared fields that a script deleted.
//!
//! The slot of a declared field stays in the layout of its instance, so a
//! deletion is a note beside it: a hidden property lists the names. A
//! function's `name` and `length` are served from metadata and are noted the
//! same way, on the bag that holds its properties.

use crate::{Heap, Obj};

impl Heap {
    /// Whether the declared field `name` was deleted from `instance`.
    pub fn field_is_deleted(&self, instance: Obj, name: &str) -> bool {
        self.deleted_fields(instance)
            .is_some_and(|list| list.split('\0').any(|deleted| deleted == name))
    }

    /// Note that the declared field `name` is no longer a property of `instance`.
    pub fn delete_field(&mut self, instance: Obj, name: &str) {
        self.ensure_instance_bag(instance);
        self.note_deleted(instance, name);
    }

    /// Note that the built-in property `name` of the dynamic object `bag` is
    /// gone. Unlike [`Self::delete_field`], this leaves the bag a plain object.
    pub fn delete_builtin_property(&mut self, bag: Obj, name: &str) {
        self.note_deleted(bag, name);
    }

    fn note_deleted(&mut self, instance: Obj, name: &str) {
        if self.field_is_deleted(instance, name) {
            return;
        }
        let list = match self.deleted_fields(instance) {
            Some(list) => format!("{list}\0{name}"),
            None => name.to_owned(),
        };
        self.set_deleted_fields(instance, list);
    }

    /// The field has a value again.
    pub fn restore_field(&mut self, instance: Obj, name: &str) {
        if self.field_is_deleted(instance, name) {
            let list = self.deleted_fields(instance).unwrap_or_default();
            let rest: Vec<&str> = list.split('\0').filter(|deleted| *deleted != name).collect();
            let rest = rest.join("\0");
            self.set_deleted_fields(instance, rest);
        }
    }

    fn deleted_fields(&self, instance: Obj) -> Option<&str> {
        let list = self.dynamic_get_symbol(instance, self.deleted_fields_key?)?;
        let list: &str = self.string(list.as_string()?);
        (!list.is_empty()).then_some(list)
    }

    fn set_deleted_fields(&mut self, instance: Obj, list: String) {
        let key = match self.deleted_fields_key {
            Some(key) => key,
            None => {
                let key = self.private_symbol_create("deleted fields".to_owned());
                self.deleted_fields_key = Some(key);
                key
            }
        };
        let list = self.intern_string(list);
        self.dynamic_set_symbol(instance, key, zun_core::Any::string(list));
    }
}
