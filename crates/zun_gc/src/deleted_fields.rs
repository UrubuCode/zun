//! Declared fields that a script deleted.
//!
//! The slot of a declared field stays in the layout of its instance, so a
//! deletion is a note beside it: a hidden property lists the names. A
//! function's `name` and `length` are served from metadata and are noted the
//! same way, on the bag that holds its properties.
//!
//! A deleted field that is stored again is a new property, so it lists after
//! the keys the bag held then (§10.1.11 lists keys in creation order). A
//! second hidden property records, oldest first, each such name with the last
//! bag key present at that moment (none for an empty bag).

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
        let mut readded = self.readded_fields(instance);
        let before = readded.len();
        readded.retain(|(field, _)| field != name);
        if readded.len() != before {
            self.set_readded_fields(instance, &readded);
        }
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
            let anchor = self.dynamic_keys(instance).and_then(|mut keys| keys.pop());
            let mut readded = self.readded_fields(instance);
            readded.retain(|(field, _)| field != name);
            readded.push((name.to_owned(), anchor));
            self.set_readded_fields(instance, &readded);
        }
    }

    /// The fields of `instance` stored again after a deletion, oldest first,
    /// each with the bag key it lists after (`None`: before all of them).
    pub fn readded_fields(&self, instance: Obj) -> Vec<(String, Option<String>)> {
        let list = self
            .readded_fields_key
            .and_then(|key| self.dynamic_get_symbol(instance, key))
            .and_then(|any| any.as_string());
        let Some(list) = list else {
            return Vec::new();
        };
        let list: &str = self.string(list);
        list.split('\0')
            .filter(|entry| !entry.is_empty())
            .map(|entry| match entry.split_once('\u{1}') {
                Some((field, anchor)) => (field.to_owned(), Some(anchor.to_owned())),
                None => (entry.to_owned(), None),
            })
            .collect()
    }

    /// The bag key `name` of `object` is about to be removed: the fields that
    /// list after it now list after the key before it.
    pub(crate) fn reanchor_readded_fields(&mut self, object: Obj, name: &str) {
        let mut readded = self.readded_fields(object);
        if !readded.iter().any(|(_, anchor)| anchor.as_deref() == Some(name)) {
            return;
        }
        let keys = self.dynamic_keys(object).unwrap_or_default();
        let Some(at) = keys.iter().position(|key| key == name) else {
            return;
        };
        let previous = at.checked_sub(1).map(|before| keys[before].clone());
        for (_, anchor) in &mut readded {
            if anchor.as_deref() == Some(name) {
                anchor.clone_from(&previous);
            }
        }
        self.set_readded_fields(object, &readded);
    }

    fn set_readded_fields(&mut self, instance: Obj, readded: &[(String, Option<String>)]) {
        let key = match self.readded_fields_key {
            Some(key) => key,
            None => {
                let key = self.private_symbol_create("re-added fields".to_owned());
                self.readded_fields_key = Some(key);
                key
            }
        };
        let entries: Vec<String> = readded
            .iter()
            .map(|(field, anchor)| match anchor {
                Some(anchor) => format!("{field}\u{1}{anchor}"),
                None => field.clone(),
            })
            .collect();
        let list = self.intern_string(entries.join("\0"));
        self.dynamic_set_symbol(instance, key, zun_core::Any::string(list));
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
