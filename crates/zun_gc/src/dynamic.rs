use super::{Heap, Obj};

impl Heap {
    pub fn dynamic_get(&self, object: Obj, name: &str) -> Option<zun_core::Any> {
        self.dynamic_objects
            .get(&(object.addr() as usize))
            .and_then(|properties| properties.get(name))
    }

    pub fn dynamic_has(&self, object: Obj, name: &str) -> bool {
        self.dynamic_objects
            .get(&(object.addr() as usize))
            .is_some_and(|properties| properties.get(name).is_some())
    }

    /// Whether `name` is an own string key of any kind: a data value, a
    /// function slot or an accessor. [`Self::dynamic_has`] answers only for a
    /// readable data value, so an own-property question (`in`, `hasOwnProperty`,
    /// a descriptor lookup, `delete`) asks this instead.
    pub fn dynamic_has_own(&self, object: Obj, name: &str) -> bool {
        self.dynamic_objects
            .get(&(object.addr() as usize))
            .is_some_and(|properties| properties.contains(name))
    }

    pub fn dynamic_get_symbol(
        &self,
        object: Obj,
        symbol: zun_core::SymbolId,
    ) -> Option<zun_core::Any> {
        self.dynamic_objects
            .get(&(object.addr() as usize))
            .and_then(|properties| properties.get_symbol(symbol))
    }

    pub fn dynamic_set(
        &mut self,
        object: Obj,
        name: impl Into<String>,
        value: zun_core::Any,
    ) -> Option<zun_core::Any> {
        let result = self
            .dynamic_objects
            .get_mut(&(object.addr() as usize))?
            .set(name, value);
        if let Some(child) = value.as_object() {
            self.write_barrier(object, child as u64);
        }
        result
    }

    /// Overwrite an existing data property, answering whether the write
    /// happened. Takes the key by reference, so a caller that would otherwise
    /// build an owned key for every write (a static-field slot) pays nothing
    /// for it; `false` means the caller must go through `dynamic_set`.
    pub fn dynamic_set_existing(&mut self, object: Obj, name: &str, value: zun_core::Any) -> bool {
        let Some(properties) = self.dynamic_objects.get_mut(&(object.addr() as usize)) else {
            return false;
        };
        if !properties.set_existing(name, value) {
            return false;
        }
        if let Some(child) = value.as_object() {
            self.write_barrier(object, child as u64);
        }
        true
    }

    /// User-level property assignment: `obj.__proto__ = v` / `{ __proto__: v }`
    /// sets `[[Prototype]]` (object or null; other values are ignored) instead
    /// of creating an own property. Everything else is `dynamic_set`.
    pub fn dynamic_assign(
        &mut self,
        object: Obj,
        name: String,
        value: zun_core::Any,
    ) -> Option<zun_core::Any> {
        if name == "__proto__" {
            match value.tag() {
                zun_core::AnyTag::Object => {
                    self.dynamic_set_prototype(object, Some(value));
                }
                zun_core::AnyTag::Null => {
                    self.dynamic_set_prototype(object, Some(zun_core::Any::null()));
                }
                _ => {}
            }
            return None;
        }
        self.dynamic_set(object, name, value)
    }

    /// Define or redefine a string data property with an explicit `writable`
    /// attribute, bypassing the per-entry writable guard (the definition path,
    /// backing `global.set` and a future `Object.defineProperty`). Returns
    /// `false` if `object` is not a dynamic object or is frozen.
    pub fn dynamic_define(
        &mut self,
        object: Obj,
        name: impl Into<String>,
        value: zun_core::Any,
        writable: bool,
    ) -> bool {
        let ok = self
            .dynamic_objects
            .get_mut(&(object.addr() as usize))
            .is_some_and(|properties| properties.define(name, value, writable));
        if ok {
            if let Some(child) = value.as_object() {
                self.write_barrier(object, child as u64);
            }
        }
        ok
    }

    /// Whether `name` may be reassigned on `object` through the dynamic store
    /// path. Unknown objects/keys report writable.
    pub fn dynamic_is_writable(&self, object: Obj, name: &str) -> bool {
        self.dynamic_objects
            .get(&(object.addr() as usize))
            .is_none_or(|properties| properties.is_writable(name))
    }

    /// `Object.defineProperty` with a **data** descriptor: set `name` with the
    /// given attributes, enforcing configurability/extensibility. Returns
    /// `false` if `object` is not a dynamic object or the definition is
    /// rejected.
    pub fn dynamic_define_data(
        &mut self,
        object: Obj,
        name: impl Into<String>,
        value: zun_core::Any,
        writable: bool,
        enumerable: bool,
        configurable: bool,
    ) -> bool {
        let ok = self
            .dynamic_objects
            .get_mut(&(object.addr() as usize))
            .is_some_and(|properties| {
                properties.define_data(name, value, writable, enumerable, configurable)
            });
        if ok {
            if let Some(child) = value.as_object() {
                self.write_barrier(object, child as u64);
            }
        }
        ok
    }

    /// Validated redefinition of an existing property (data descriptor).
    pub fn dynamic_force_define_data(
        &mut self,
        object: Obj,
        name: impl Into<String>,
        value: zun_core::Any,
        writable: bool,
        enumerable: bool,
        configurable: bool,
    ) -> bool {
        let ok = self
            .dynamic_objects
            .get_mut(&(object.addr() as usize))
            .is_some_and(|p| p.force_define_data(name, value, writable, enumerable, configurable));
        if ok {
            if let Some(child) = value.as_object() {
                self.write_barrier(object, child as u64);
            }
        }
        ok
    }

    /// Validated redefinition of an existing property (accessor descriptor).
    pub fn dynamic_force_define_accessor(
        &mut self,
        object: Obj,
        name: impl Into<String>,
        get: Option<zun_core::FunctionHandle>,
        set: Option<zun_core::FunctionHandle>,
        enumerable: bool,
        configurable: bool,
    ) -> bool {
        let name = name.into();
        self.note_accessor_name(&name);
        let ok = self
            .dynamic_objects
            .get_mut(&(object.addr() as usize))
            .is_some_and(|p| p.force_define_accessor(name, get, set, enumerable, configurable));
        if ok {
            for environment in [get, set]
                .into_iter()
                .flatten()
                .filter_map(|f| f.environment())
            {
                self.write_barrier(object, environment as u64);
            }
        }
        ok
    }

    /// `Object.defineProperty` with an **accessor** descriptor.
    pub fn dynamic_define_accessor(
        &mut self,
        object: Obj,
        name: impl Into<String>,
        get: Option<zun_core::FunctionHandle>,
        set: Option<zun_core::FunctionHandle>,
        enumerable: bool,
        configurable: bool,
    ) -> bool {
        let name = name.into();
        self.note_accessor_name(&name);
        let ok = self
            .dynamic_objects
            .get_mut(&(object.addr() as usize))
            .is_some_and(|properties| {
                properties.define_accessor(name, get, set, enumerable, configurable)
            });
        if ok {
            for environment in [get, set]
                .into_iter()
                .flatten()
                .filter_map(|f| f.environment())
            {
                self.write_barrier(object, environment as u64);
            }
        }
        ok
    }

    /// The own property descriptor for `name`, or `None` if there is no own
    /// property (or `object` is not dynamic).
    pub fn dynamic_descriptor(
        &self,
        object: Obj,
        name: &str,
    ) -> Option<zun_core::PropertyDescriptor> {
        self.dynamic_objects
            .get(&(object.addr() as usize))
            .and_then(|properties| properties.descriptor(name))
    }

    pub fn dynamic_is_enumerable(&self, object: Obj, name: &str) -> bool {
        self.dynamic_objects
            .get(&(object.addr() as usize))
            .is_some_and(|properties| properties.is_enumerable(name))
    }

    fn note_accessor_name(&mut self, name: &str) {
        if !self.accessor_names.contains(name) {
            self.accessor_names.insert(name.to_owned());
        }
    }

    /// Whether any object was ever given an accessor of this name.
    pub fn names_an_accessor(&self, name: &str) -> bool {
        self.accessor_names.contains(name)
    }

    pub fn dynamic_is_accessor(&self, object: Obj, name: &str) -> bool {
        self.dynamic_objects
            .get(&(object.addr() as usize))
            .is_some_and(|properties| properties.is_accessor(name))
    }

    pub fn dynamic_accessor_getter(
        &self,
        object: Obj,
        name: &str,
    ) -> Option<zun_core::FunctionHandle> {
        self.dynamic_objects
            .get(&(object.addr() as usize))
            .and_then(|properties| properties.accessor_getter(name))
    }

    pub fn dynamic_accessor_setter(
        &self,
        object: Obj,
        name: &str,
    ) -> Option<zun_core::FunctionHandle> {
        self.dynamic_objects
            .get(&(object.addr() as usize))
            .and_then(|properties| properties.accessor_setter(name))
    }

    /// `Object.seal`: non-extensible, every own key non-configurable.
    pub fn dynamic_seal(&mut self, object: Obj) -> bool {
        match self.dynamic_objects.get_mut(&(object.addr() as usize)) {
            Some(properties) => {
                properties.seal();
                true
            }
            None => false,
        }
    }

    pub fn dynamic_is_sealed(&self, object: Obj) -> bool {
        self.dynamic_objects
            .get(&(object.addr() as usize))
            .is_some_and(|properties| properties.is_sealed())
    }

    /// `Object.preventExtensions`.
    pub fn dynamic_prevent_extensions(&mut self, object: Obj) -> bool {
        match self.dynamic_objects.get_mut(&(object.addr() as usize)) {
            Some(properties) => {
                properties.prevent_extensions();
                true
            }
            None => false,
        }
    }

    pub fn dynamic_is_extensible(&self, object: Obj) -> bool {
        self.dynamic_objects
            .get(&(object.addr() as usize))
            .is_some_and(|properties| properties.is_extensible())
    }

    pub fn dynamic_set_symbol(
        &mut self,
        object: Obj,
        symbol: zun_core::SymbolId,
        value: zun_core::Any,
    ) -> Option<zun_core::Any> {
        let result = self
            .dynamic_objects
            .get_mut(&(object.addr() as usize))?
            .set_symbol(symbol, value);
        if let Some(child) = value.as_object() {
            self.write_barrier(object, child as u64);
        }
        result
    }

    /// The object's own symbol keys in a stable order (backs
    /// `Object.getOwnPropertySymbols`). An unknown/non-dynamic object has none.
    pub fn dynamic_symbol_keys(&self, object: Obj) -> Vec<zun_core::SymbolId> {
        self.dynamic_objects
            .get(&(object.addr() as usize))
            .map(|properties| {
                let keys = properties.symbol_keys();
                keys.filter(|symbol| !self.symbol_is_private(*symbol)).collect()
            })
            .unwrap_or_default()
    }

    /// Whether properties under this symbol are left out of every listing.
    pub fn symbol_is_private(&self, symbol: zun_core::SymbolId) -> bool {
        !self.private_symbols.is_empty() && self.private_symbols.contains(&symbol.get())
    }

    /// A symbol that keys properties only its holder can find.
    pub fn private_symbol_create(&mut self, description: String) -> zun_core::SymbolId {
        let symbol = self.symbol_create(Some(description));
        self.private_symbols.insert(symbol.get());
        symbol
    }

    pub fn dynamic_symbol_getter(
        &self,
        object: Obj,
        symbol: zun_core::SymbolId,
    ) -> Option<zun_core::FunctionHandle> {
        self.dynamic_objects
            .get(&(object.addr() as usize))
            .and_then(|properties| properties.get_symbol_getter(symbol))
    }
    pub fn dynamic_symbol_setter(
        &self,
        object: Obj,
        symbol: zun_core::SymbolId,
    ) -> Option<zun_core::FunctionHandle> {
        self.dynamic_objects
            .get(&(object.addr() as usize))
            .and_then(|properties| properties.get_symbol_setter(symbol))
    }
    pub fn dynamic_set_symbol_setter(
        &mut self,
        object: Obj,
        symbol: zun_core::SymbolId,
        function: zun_core::FunctionHandle,
    ) {
        self.ensure_dynamic_entry(object);
        if let Some(properties) = self.dynamic_objects.get_mut(&(object.addr() as usize)) {
            properties.set_symbol_setter(symbol, function);
        }
        if let Some(environment) = function.environment() {
            self.write_barrier(object, environment as u64);
        }
    }
    pub fn dynamic_set_symbol_getter(
        &mut self,
        object: Obj,
        symbol: zun_core::SymbolId,
        function: zun_core::FunctionHandle,
    ) {
        self.ensure_dynamic_entry(object);
        if let Some(properties) = self.dynamic_objects.get_mut(&(object.addr() as usize)) {
            properties.set_symbol_getter(symbol, function);
        }
        if let Some(environment) = function.environment() {
            self.write_barrier(object, environment as u64);
        }
    }

    pub fn dynamic_get_symbol_function(
        &self,
        object: Obj,
        symbol: zun_core::SymbolId,
    ) -> Option<zun_core::FunctionHandle> {
        self.dynamic_objects
            .get(&(object.addr() as usize))
            .and_then(|properties| properties.get_symbol_function(symbol))
    }
    /// Own function-slot entries (string-keyed methods, then symbol-keyed ones).
    #[allow(clippy::type_complexity)] // returns the named and symbol-keyed entry lists
    pub fn dynamic_function_entries(
        &self,
        object: Obj,
    ) -> (
        Vec<(String, zun_core::FunctionHandle)>,
        Vec<(zun_core::SymbolId, zun_core::FunctionHandle)>,
    ) {
        self.dynamic_objects
            .get(&(object.addr() as usize))
            .map(|properties| {
                (
                    properties.function_entries(),
                    properties.symbol_function_entries(),
                )
            })
            .unwrap_or_default()
    }
    pub fn dynamic_get_function(
        &self,
        object: Obj,
        name: &str,
    ) -> Option<zun_core::FunctionHandle> {
        self.dynamic_objects
            .get(&(object.addr() as usize))
            .and_then(|properties| properties.get_function(name))
    }

    pub fn dynamic_set_symbol_function(
        &mut self,
        object: Obj,
        symbol: zun_core::SymbolId,
        function: zun_core::FunctionHandle,
    ) -> Option<zun_core::FunctionHandle> {
        let result = self
            .dynamic_objects
            .get_mut(&(object.addr() as usize))?
            .set_symbol_function(symbol, function);
        if let Some(environment) = function.environment() {
            self.write_barrier(object, environment as u64);
        }
        result
    }
    /// Install a built-in or class method under a symbol key: writable and
    /// configurable, not enumerable (`Array.prototype[Symbol.iterator]`,
    /// `class C { [Symbol.iterator]() {} }`).
    pub fn dynamic_set_symbol_method(
        &mut self,
        object: Obj,
        symbol: zun_core::SymbolId,
        function: zun_core::FunctionHandle,
    ) -> Option<zun_core::FunctionHandle> {
        let result = self
            .dynamic_objects
            .get_mut(&(object.addr() as usize))?
            .set_symbol_method(symbol, function);
        if let Some(environment) = function.environment() {
            self.write_barrier(object, environment as u64);
        }
        result
    }
    /// Set the writable / configurable attributes of an existing own symbol key.
    pub fn dynamic_set_symbol_attributes(
        &mut self,
        object: Obj,
        symbol: zun_core::SymbolId,
        writable: Option<bool>,
        configurable: Option<bool>,
    ) {
        if let Some(properties) = self.dynamic_objects.get_mut(&(object.addr() as usize)) {
            if let Some(writable) = writable {
                properties.set_symbol_writable(symbol, writable);
            }
            if let Some(configurable) = configurable {
                properties.set_symbol_configurable(symbol, configurable);
            }
        }
    }
    /// Set the enumerable attribute of an existing own symbol key.
    pub fn dynamic_set_symbol_enumerable(
        &mut self,
        object: Obj,
        symbol: zun_core::SymbolId,
        enumerable: bool,
    ) {
        if let Some(properties) = self.dynamic_objects.get_mut(&(object.addr() as usize)) {
            properties.set_symbol_enumerable(symbol, enumerable);
        }
    }
    /// Whether an own symbol key is configurable.
    pub fn dynamic_is_symbol_configurable(&self, object: Obj, symbol: zun_core::SymbolId) -> bool {
        self.dynamic_objects
            .get(&(object.addr() as usize))
            .is_none_or(|p| p.is_symbol_configurable(symbol))
    }
    /// Whether `symbol` names an own property of any kind (value, function slot
    /// or accessor).
    pub fn dynamic_has_symbol_key(&self, object: Obj, symbol: zun_core::SymbolId) -> bool {
        self.dynamic_objects
            .get(&(object.addr() as usize))
            .is_some_and(|p| p.has_symbol_key(symbol))
    }
    pub fn dynamic_set_function(
        &mut self,
        object: Obj,
        name: impl Into<String>,
        function: zun_core::FunctionHandle,
    ) -> Option<zun_core::FunctionHandle> {
        let result = self
            .dynamic_objects
            .get_mut(&(object.addr() as usize))
            .and_then(|properties| properties.set_function(name, function));
        if let Some(environment) = function.environment() {
            self.write_barrier(object, environment as u64);
        }
        result
    }

    /// Install a built-in method value (non-enumerable function slot).
    pub fn dynamic_set_method(
        &mut self,
        object: Obj,
        name: impl Into<String>,
        function: zun_core::FunctionHandle,
    ) -> Option<zun_core::FunctionHandle> {
        let result = self
            .dynamic_objects
            .get_mut(&(object.addr() as usize))
            .and_then(|properties| properties.set_method(name, function));
        if let Some(environment) = function.environment() {
            self.write_barrier(object, environment as u64);
        }
        result
    }

    pub fn dynamic_get_module_function(
        &self,
        object: Obj,
        name: &str,
    ) -> Option<zun_core::ModuleBoundFunction> {
        self.dynamic_objects
            .get(&(object.addr() as usize))
            .and_then(|properties| properties.get_module_function(name).cloned())
    }

    pub fn dynamic_set_module_function(
        &mut self,
        object: Obj,
        name: impl Into<String>,
        function: zun_core::ModuleBoundFunction,
    ) -> Option<zun_core::ModuleBoundFunction> {
        self.dynamic_objects
            .get_mut(&(object.addr() as usize))
            .and_then(|properties| properties.set_module_function(name, function))
    }

    pub fn dynamic_get_module_class(
        &self,
        object: Obj,
        name: &str,
    ) -> Option<zun_core::ModuleBoundClass> {
        self.dynamic_objects
            .get(&(object.addr() as usize))
            .and_then(|properties| properties.get_module_class(name).cloned())
    }

    pub fn dynamic_set_module_class(
        &mut self,
        object: Obj,
        name: impl Into<String>,
        class: zun_core::ModuleBoundClass,
    ) -> Option<zun_core::ModuleBoundClass> {
        self.dynamic_objects
            .get_mut(&(object.addr() as usize))
            .and_then(|properties| properties.set_module_class(name, class))
    }

    pub fn dynamic_remove(&mut self, object: Obj, name: &str) -> Option<zun_core::Any> {
        if self.readded_fields_key.is_some() {
            self.reanchor_readded_fields(object, name);
        }
        self.dynamic_objects
            .get_mut(&(object.addr() as usize))?
            .remove(name)
    }

    /// Give a non-dynamic object (an array) an expando-property table so
    /// named properties (`arr.toJSON = fn`) can be stored on it.
    pub fn ensure_dynamic_entry(&mut self, object: Obj) {
        let fresh = !self.dynamic_objects.contains_key(&(object.addr() as usize));
        self.dynamic_objects
            .entry(object.addr() as usize)
            .or_default();
        if fresh {
            self.note_side_table_owner(object);
        }
    }

    /// Whether a plain `obj.name = v` would be accepted (see `DynamicObject::can_set`).
    /// Non-dynamic objects report `true`.
    pub fn dynamic_can_set(&self, object: Obj, name: &str) -> bool {
        self.dynamic_objects
            .get(&(object.addr() as usize))
            .is_none_or(|p| p.can_set(name))
    }

    /// [`dynamic_can_set`](Self::dynamic_can_set) for a property that exists
    /// without being in the table: a typed class instance's declared field,
    /// which lives in the fixed layout. A frozen object refuses it; a sealed
    /// one does not.
    pub fn dynamic_can_set_declared(&self, object: Obj, name: &str) -> bool {
        self.dynamic_objects
            .get(&(object.addr() as usize))
            .is_none_or(|p| p.can_set_existing(name))
    }

    /// Whether `object` restricts writing a property that exists: the name-free
    /// guard the typed store path asks before naming the field, since a typed
    /// instance with no expandos has no table at all and answers `false`
    /// without allocating.
    pub fn dynamic_restricts_existing_writes(&self, object: Obj) -> bool {
        self.dynamic_objects
            .get(&(object.addr() as usize))
            .is_some_and(|p| p.restricts_existing_writes())
    }
    pub fn dynamic_can_delete(&self, object: Obj, name: &str) -> bool {
        self.dynamic_objects
            .get(&(object.addr() as usize))
            .is_none_or(|p| p.can_delete(name))
    }

    pub fn dynamic_define_symbol(
        &mut self,
        object: Obj,
        symbol: zun_core::SymbolId,
        value: zun_core::Any,
        enumerable: bool,
    ) -> bool {
        let ok = self
            .dynamic_objects
            .get_mut(&(object.addr() as usize))
            .is_some_and(|p| p.define_symbol(symbol, value, enumerable));
        if ok {
            if let Some(child) = value.as_object() {
                self.write_barrier(object, child as u64);
            }
        }
        ok
    }

    /// Clear the writable attribute of an existing own symbol data property.
    pub fn dynamic_mark_symbol_readonly(&mut self, object: Obj, symbol: zun_core::SymbolId) {
        if let Some(properties) = self.dynamic_objects.get_mut(&(object.addr() as usize)) {
            properties.mark_symbol_readonly(symbol);
        }
    }

    /// Whether an own symbol data property is writable.
    pub fn dynamic_is_symbol_writable(&self, object: Obj, symbol: zun_core::SymbolId) -> bool {
        self.dynamic_objects
            .get(&(object.addr() as usize))
            .is_none_or(|p| p.is_symbol_writable(symbol))
    }

    pub fn dynamic_is_symbol_enumerable(&self, object: Obj, symbol: zun_core::SymbolId) -> bool {
        self.dynamic_objects
            .get(&(object.addr() as usize))
            .is_some_and(|p| p.is_symbol_enumerable(symbol))
    }

    /// `delete obj[symbol]`; `false` when the object refuses (frozen).
    pub fn dynamic_delete_symbol(&mut self, object: Obj, symbol: zun_core::SymbolId) -> bool {
        match self.dynamic_objects.get_mut(&(object.addr() as usize)) {
            Some(properties) => properties.remove_symbol(symbol),
            None => true,
        }
    }

    pub fn dynamic_delete(&mut self, object: Obj, name: &str) -> bool {
        self.dynamic_remove(object, name).is_some()
    }

    /// Whether `object` is a dictionary-backed dynamic object (as opposed to a
    /// fixed-layout typed object).
    pub fn is_dynamic_object(&self, object: Obj) -> bool {
        self.dynamic_objects.contains_key(&(object.addr() as usize))
    }

    /// Own string data-property keys of a dynamic object, in insertion order.
    pub fn dynamic_keys(&self, object: Obj) -> Option<Vec<String>> {
        self.dynamic_objects
            .get(&(object.addr() as usize))
            .map(|properties| properties.keys().map(str::to_owned).collect())
    }

    /// How many own string keys a dynamic object has.
    pub fn dynamic_key_count(&self, object: Obj) -> Option<usize> {
        self.dynamic_objects
            .get(&(object.addr() as usize))
            .map(zun_core::DynamicObject::len)
    }

    /// Own string data-property entries of a dynamic object, in insertion order.
    pub fn dynamic_entries(&self, object: Obj) -> Option<Vec<(String, zun_core::Any)>> {
        self.dynamic_objects
            .get(&(object.addr() as usize))
            .map(|properties| {
                properties
                    .entries()
                    .map(|(name, value)| (name.to_owned(), value))
                    .collect()
            })
    }

    /// Freeze a dynamic object: later adds/mutations through the dynamic path
    /// are rejected. Returns `false` if `object` is not a dynamic object.
    pub fn dynamic_freeze(&mut self, object: Obj) -> bool {
        match self.dynamic_objects.get_mut(&(object.addr() as usize)) {
            Some(properties) => {
                properties.freeze();
                true
            }
            None => false,
        }
    }

    /// Mark a dynamic object as a `JSON.rawJSON` box.
    pub fn dynamic_mark_raw_json(&mut self, object: Obj) {
        if let Some(properties) = self.dynamic_objects.get_mut(&(object.addr() as usize)) {
            properties.mark_raw_json();
        }
    }

    /// Box `value` into a fresh dynamic object so the ephemeron floor
    /// (object -> object) can hold a weak-collection value that is not an
    /// object. The payload lives in a nameless internal slot, so no program can
    /// forge a box: a user object carrying any key whatsoever reads back as
    /// itself from [`Self::dynamic_weak_value`].
    pub fn alloc_weak_value_box(&mut self, value: zun_core::Any) -> Obj {
        let cell = self.alloc_dynamic();
        if let Some(properties) = self.dynamic_objects.get_mut(&(cell.addr() as usize)) {
            properties.set_weak_value(value);
        }
        if let Some(child) = value.as_object() {
            self.write_barrier(cell, child as u64);
        }
        cell
    }

    /// The value boxed by [`Self::alloc_weak_value_box`], or `None` when
    /// `object` is anything else — including a program's own object that
    /// happens to look like a box.
    pub fn dynamic_weak_value(&self, object: Obj) -> Option<zun_core::Any> {
        self.dynamic_objects
            .get(&(object.addr() as usize))
            .and_then(|properties| properties.weak_value())
    }

    /// Allocate a class record: the object `x.constructor` answers and
    /// `classBox` wraps a class value in. The class is a nameless token slot,
    /// not a `__classDesc` property, so no program object can pose as one.
    pub fn alloc_class_record(&mut self, token: u32) -> Obj {
        let record = self.alloc_dynamic();
        self.dynamic_set_class_token(record, token);
        record
    }

    /// Make an existing dynamic object the record of class `token`.
    pub fn dynamic_set_class_token(&mut self, object: Obj, token: u32) {
        if let Some(properties) = self.dynamic_objects.get_mut(&(object.addr() as usize)) {
            properties.set_class_token(token);
        }
    }

    /// The class token of a class record, or `None` for anything else.
    pub fn dynamic_class_token(&self, object: Obj) -> Option<u32> {
        self.dynamic_objects
            .get(&(object.addr() as usize))
            .and_then(|properties| properties.class_token())
    }

    /// The class record's class as a descriptor `Any`.
    pub fn dynamic_class_descriptor(&self, object: Obj) -> Option<zun_core::Any> {
        self.dynamic_class_token(object).map(zun_core::Any::class_descriptor)
    }

    /// Allocate the one-slot record an array index holds when a script puts an
    /// accessor on it. The marker is a nameless internal slot, so no program
    /// object is ever mistaken for a record: `[{__elemAcc: true, v: 5}]` used to
    /// serialize as `[null]` (node v25: the object) because the element readers
    /// recognised the record by that string key.
    pub fn alloc_element_accessor_record(&mut self) -> Obj {
        let record = self.alloc_dynamic();
        if let Some(properties) = self.dynamic_objects.get_mut(&(record.addr() as usize)) {
            properties.mark_element_accessor();
        }
        record
    }

    /// Whether a dynamic object is an array element accessor record.
    pub fn dynamic_is_element_accessor(&self, object: Obj) -> bool {
        self.dynamic_objects
            .get(&(object.addr() as usize))
            .is_some_and(|properties| properties.is_element_accessor())
    }

    /// Whether a dynamic object is a `JSON.rawJSON` box.
    pub fn dynamic_is_raw_json(&self, object: Obj) -> bool {
        self.dynamic_objects
            .get(&(object.addr() as usize))
            .is_some_and(|properties| properties.is_raw_json())
    }

    /// Whether a dynamic object has been frozen.
    pub fn dynamic_is_frozen(&self, object: Obj) -> bool {
        self.dynamic_objects
            .get(&(object.addr() as usize))
            .is_some_and(|properties| properties.is_frozen())
    }

    /// The `[[Prototype]]` link of a dynamic object, if any.
    pub fn dynamic_prototype(&self, object: Obj) -> Option<zun_core::Any> {
        self.dynamic_objects
            .get(&(object.addr() as usize))
            .and_then(|properties| properties.prototype())
    }

    /// Set the `[[Prototype]]` link of a dynamic object. Returns `false` if
    /// `object` is not a dynamic object.
    pub fn dynamic_set_prototype(&mut self, object: Obj, prototype: Option<zun_core::Any>) -> bool {
        let Some(properties) = self.dynamic_objects.get_mut(&(object.addr() as usize)) else {
            return false;
        };
        properties.set_prototype(prototype);
        if let Some(child) = prototype.and_then(|value| value.as_object()) {
            self.write_barrier(object, child as u64);
        }
        true
    }
}

impl Heap {
    /// Give a typed class instance an expando-property table (properties added
    /// with `(obj as any).extra = v`); its declared fields stay in the fixed layout.
    pub fn ensure_instance_bag(&mut self, object: Obj) {
        let fresh = !self.dynamic_objects.contains_key(&(object.addr() as usize));
        self.dynamic_objects
            .entry(object.addr() as usize)
            .or_default()
            .mark_instance_bag();
        if fresh {
            self.note_side_table_owner(object);
        }
    }

    /// Whether `object` is a typed class instance carrying an expando table.
    pub fn is_instance_bag(&self, object: Obj) -> bool {
        self.dynamic_objects
            .get(&(object.addr() as usize))
            .is_some_and(|properties| properties.is_instance_bag())
    }
}

impl Heap {
    /// The dynamic object that stands for `function` inside an `Any` (a
    /// `Set`/`Map` entry, for instance): functions have no `Any` tag, so each
    /// distinct callable (method + environment) is wrapped in a one-entry
    /// dynamic object. The same callable always maps to the same cell while one
    /// is alive: an index finds it, rebuilt from the cells themselves after a
    /// collection has moved them.
    ///
    /// The rebuild indexes **only canonical cells**. A carried box
    /// ([`Self::alloc_function_box`]) holds the same callable, so indexing one
    /// would let a later call answer with it, and the `Set`/`Map` entry filed
    /// under the canonical cell would no longer be found by `set.has(f)`. Under
    /// the previous string-key encoding the rebuild matched anything carrying
    /// `"\0fn"`, so a *program's* object (`faux["\u{0}fn"] = f`) could be
    /// chosen as a callable's canonical cell.
    pub fn function_cell(&mut self, function: zun_core::FunctionHandle) -> Obj {
        let objects = &self.dynamic_objects;
        let cells = self.function_cells.get_or_insert_with(|| {
            objects
                .iter()
                .filter(|(_, properties)| properties.is_canonical_cell())
                .filter_map(|(address, properties)| {
                    Some((properties.boxed_function()?, *address))
                })
                .collect()
        });
        let existing = cells.get(&function).copied().filter(|address| {
            // The cell may have died, and its address have been given away.
            objects.get(address).is_some_and(|it| {
                it.is_canonical_cell() && it.boxed_function() == Some(function)
            })
        });
        if let Some(address) = existing {
            return unsafe { Obj::from_addr(address as *mut u64) };
        }
        let cell = self.alloc_dynamic();
        self.set_boxed_function(cell, function, true);
        if let Some(cells) = &mut self.function_cells {
            cells.insert(function, cell.addr() as usize);
        }
        cell
    }

    /// The weak-key cell standing for an unregistered symbol: one per symbol.
    ///
    /// A symbol owns no heap object (it is an id in the heap's registry and is never
    /// reclaimed), so nothing but this cell can keep the cell reachable. Left
    /// unanchored it died at the first collection after it was created, and the next
    /// lookup minted a different cell: the entry filed under the dead cell was
    /// dropped and `get` missed. The cell is therefore held by a heap-internal root
    /// table (`symbol_cells`, never a property of an object user code can reach)
    /// for as long as the symbol exists, which is forever.
    pub fn symbol_cell(&mut self, symbol: zun_core::SymbolId) -> Obj {
        if let Some(&cell) = self.symbol_cells.get(&symbol.get()) {
            return cell;
        }
        // The cell carries no payload: it is an identity, and `symbol_cells`
        // already maps the symbol to it. It used to store the symbol under the
        // key `"\u{1}sym"`, which nothing ever read back.
        let cell = self.alloc_dynamic();
        self.symbol_cells.insert(symbol.get(), cell);
        cell
    }

    /// The callable a function cell stands for, or `None` for any other object.
    pub fn function_of_cell(&self, object: Obj) -> Option<zun_core::FunctionHandle> {
        // Two kinds of box exist, the canonical cell and the one an array or a
        // call makes for each value; both are the function they hold.
        if self.dynamic_objects.is_empty() {
            return None;
        }
        self.boxed_function(object)
    }
}

/// The function that the object with these properties stands for, when it is a
/// box around one.
pub(super) fn boxed_function(
    properties: &zun_core::DynamicObject,
) -> Option<zun_core::FunctionHandle> {
    properties.boxed_function()
}

impl Heap {
    /// The function `object` is a box around, if it is one.
    pub fn boxed_function(&self, object: Obj) -> Option<zun_core::FunctionHandle> {
        self.dynamic_objects.get(&(object.addr() as usize)).and_then(boxed_function)
    }

    /// Wrap `function` in a fresh dynamic object so it can ride an `Any` lane
    /// (an array element, a dynamic call argument, a `JSON` callback): a
    /// callable has no `Any` tag of its own.
    ///
    /// The **carried** box, as opposed to the canonical
    /// [`Self::function_cell`]: a call or an array makes one per value, so two
    /// of them may stand for the same callable and neither is the identity a
    /// `Set`/`Map` keys on. Every writer goes through here and every reader
    /// through [`Self::boxed_function`], so the marker has exactly one
    /// encoding.
    pub fn alloc_function_box(&mut self, function: zun_core::FunctionHandle) -> Obj {
        let record = self.alloc_dynamic();
        self.set_boxed_function(record, function, false);
        record
    }

    /// Install the box slot on `record`: `canonical` for [`Self::function_cell`],
    /// otherwise a carried box.
    fn set_boxed_function(
        &mut self,
        record: Obj,
        function: zun_core::FunctionHandle,
        canonical: bool,
    ) {
        if let Some(properties) = self.dynamic_objects.get_mut(&(record.addr() as usize)) {
            properties.set_boxed_function(function);
            if canonical {
                properties.mark_canonical_cell();
            }
        }
        // A captured environment is a managed reference, and the box may
        // already be old while the environment is young: without the barrier
        // that old-to-young edge is invisible to a young collection, exactly as
        // it would be for `dynamic_set_function` or `alloc_weak_value_box`.
        if let Some(environment) = function.environment() {
            self.write_barrier(record, environment as u64);
        }
    }
}

impl Heap {
    /// Whether `object`, which owns the property table `properties`, is a
    /// plain dynamic object. A typed-instance expando bag, a function box, a
    /// Proxy, a BigInt, a typed array, an `ArrayBuffer`, a `DataView` and a
    /// RegExp all answer some named reads or writes through rules of their
    /// own rather than through the table alone, so they are not plain.
    fn is_plain_property_holder(&self, object: Obj, properties: &zun_core::DynamicObject) -> bool {
        let address = object.addr() as usize;
        !properties.is_instance_bag()
            && properties.boxed_function().is_none()
            && !self.proxies.contains_key(&address)
            && !self.bigints.contains_key(&address)
            && !self.typed_views.contains_key(&address)
            && self.buffer_word(object).is_none()
            && !self.data_views.contains_key(&address)
            && !self.regexes.contains_key(&address)
    }

    /// The own data property `name` of a plain dynamic object, for the
    /// interpreter's inline read: `None` when the key is absent, an accessor or
    /// a function slot, or when `object` is not plain (see
    /// [`Self::is_plain_property_holder`]). A pure lookup: it runs no managed
    /// code and allocates nothing.
    pub fn dynamic_plain_own(&self, object: Obj, name: &str) -> Option<zun_core::Any> {
        let properties = self.dynamic_objects.get(&(object.addr() as usize))?;
        let value = properties.get(name)?;
        self.is_plain_property_holder(object, properties).then_some(value)
    }

    /// Overwrite the existing own data property `name` of a plain dynamic
    /// object with the value `make` produces, answering whether the write
    /// happened. `false` leaves everything untouched, `make` uncalled, and
    /// means the caller must take the general store path: the key is absent, an
    /// accessor, non-writable or frozen, or `object` is not plain, or it is an
    /// array (whose integrity level lives outside the property table).
    pub fn dynamic_plain_store_existing(
        &mut self,
        object: Obj,
        name: &str,
        make: impl FnOnce(&mut Heap) -> Option<zun_core::Any>,
    ) -> bool {
        let address = object.addr() as usize;
        let storable = self.dynamic_objects.get(&address).is_some_and(|properties| {
            properties.can_overwrite_data(name)
                && self.is_plain_property_holder(object, properties)
                && !self.arrays.contains_key(&address)
        });
        if !storable {
            return false;
        }
        let Some(value) = make(self) else {
            return false;
        };
        self.dynamic_set_existing(object, name, value)
    }
}
