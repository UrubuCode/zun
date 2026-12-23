use super::{Any, FunctionHandle, ModuleBoundClass, ModuleBoundFunction, SymbolId};
use std::collections::{BTreeMap, HashMap, HashSet};

/// A dictionary-backed object for opt-in dynamic property access.
///
/// String-keyed properties keep **insertion order** (the ECMAScript own-key
/// order for string keys), so `Object.keys`/`values`/`entries` and
/// `getOwnPropertyNames` observe the order in which properties were first
/// added. Lookups stay O(1) through a side index. Symbol-keyed slots and
/// function slots are auxiliary and are not part of the string-key enumeration.
///
/// Each own string key carries the full ECMAScript property-attribute set
/// (NUCLEUS §6):
/// - a **data property** = `{ value, writable, enumerable, configurable }`;
/// - an **accessor property** = `{ get?, set?, enumerable, configurable }`
///   whose `get`/`set` are function values held in the dedicated accessor slots
///   (function values do not box into `Any`).
///
/// The default attributes depend on the creation path: an ordinary assignment
/// (`obj.k = v`, via [`set`](Self::set)) creates an enumerable + writable +
/// configurable data property, while `Object.defineProperty` defaults every
/// omitted flag to `false`. Attributes are stored as "cleared" sets
/// (`non_writable`/`non_enumerable`/`non_configurable`), so a key absent from a
/// set has that attribute set to its default-true value (writable / enumerable
/// / configurable). `non_extensible` blocks adding new keys.
#[derive(Debug, Clone, Default)]
pub struct DynamicObject {
    /// String properties, in insertion order. For an accessor property the
    /// stored `Any` is an unused placeholder (the key is listed in `accessors`
    /// and the functions live in `accessor_get`/`accessor_set`); it is kept in
    /// the vector only so the key participates in own-key ordering.
    properties: Vec<(String, Any)>,
    /// Name → position in `properties`, kept in sync for O(1) access.
    index: HashMap<String, usize>,
    /// Optional `[[Prototype]]` link (`Object.create`/`setPrototypeOf`).
    prototype: Option<Any>,
    /// Fast flag set by `Object.freeze`; also reconciled with the granular
    /// attribute state below (a frozen object is non-extensible and every key
    /// is non-writable + non-configurable).
    frozen: bool,
    /// When set, adding a **new** string key is rejected (`preventExtensions`,
    /// `seal`, `freeze`).
    non_extensible: bool,
    /// Data-property keys whose **writable** attribute is cleared: a plain
    /// assignment (`set`) is rejected for these; the definition path
    /// (`define`/`define_data`) may still redefine a writable or configurable
    /// one. A key absent from the set is writable (the default).
    non_writable: HashSet<String>,
    /// Keys whose **enumerable** attribute is cleared: skipped by
    /// `keys`/`values`/`entries` (and `Object.assign`), still reported by
    /// `getOwnPropertyNames`/`getOwnPropertyDescriptor`.
    non_enumerable: HashSet<String>,
    /// Keys whose **configurable** attribute is cleared: re-`defineProperty`
    /// and `delete` are rejected for these.
    non_configurable: HashSet<String>,
    /// Keys that are **accessor** properties (not data properties). Their entry
    /// in `properties` is a placeholder; the functions are in the maps below.
    accessors: HashSet<String>,
    /// Getter functions for accessor properties.
    accessor_get: BTreeMap<String, FunctionHandle>,
    /// Setter functions for accessor properties.
    accessor_set: BTreeMap<String, FunctionHandle>,
    symbol_properties: BTreeMap<SymbolId, Any>,
    /// Symbol keys in first-insertion order (the order own-key enumeration reports).
    symbol_order: Vec<SymbolId>,
    /// This table backs expando properties of a typed class instance (its
    /// declared fields still live in the fixed object layout).
    instance_bag: bool,
    /// Internal slot of a `JSON.rawJSON` box.
    raw_json: bool,
    /// Internal slot of a weak-collection value box: the primitive a `WeakMap`
    /// was asked to store, boxed so the ephemeron floor (object -> object) can
    /// hold it. A nameless slot, not a property: the previous encoding wrote the
    /// payload under the string key `__wmv` and unwrapped anything carrying that
    /// key, so `wm.set(k, {__wmv: 42, real: 1})` gave `42` back from `get`
    /// instead of the stored object (node: the object). JS can produce any
    /// string, including `"\0fn"`, so no key is unreachable; only a typed slot
    /// is unforgeable.
    weak_value: Option<Any>,
    /// Internal slot of an **array element accessor record**: the one-slot
    /// object an array index holds when `Object.defineProperty(arr, "3", {get})`
    /// puts an accessor there (the getter lives under its `"v"` key). A nameless
    /// slot, not a property, for the same reason as `weak_value`: the previous
    /// encoding set the string key `__elemAcc` and every element reader treated
    /// anything carrying it as a record, so `JSON.stringify([{__elemAcc: true,
    /// v: 5}])` answered `[null]` where node v25 answers
    /// `[{"__elemAcc":true,"v":5}]` — and `arr.map(x => x)` the same. Direct
    /// indexing (`arr[0]`) was already right, which is how the element readers
    /// were identified as the mistaken ones.
    element_accessor: bool,
    /// Internal slot of a **function box**: the callable this object stands
    /// for. A function has no `Any` tag, so every function that rides an `Any`
    /// lane (an array element, a dynamic call argument, a `Set`/`Map` entry) is
    /// wrapped in one of these. A nameless slot for the same reason as
    /// `weak_value`: the previous encoding stored the callable under the string
    /// key `__boxedFn` (or `"\0fn"` for the canonical cell) and every reader
    /// treated anything carrying one as the function it held, so measured
    /// against node v25.9.0:
    ///
    /// ```text
    ///   const o: any = {}; o.__boxedFn = function () { return 1; };
    ///   typeof o                    Zun "function"   node "object"
    ///   class K { v: number = 1 } const k: any = new K();
    ///   k.__boxedFn = function () {}; k.v   Zun undefined   node 1
    /// ```
    ///
    /// A NUL prefix bought nothing: `faux["\u0000fn"] = () => 7` forged the
    /// canonical cell just as easily, and a `WeakMap` then handed back the
    /// callable in place of the stored object.
    boxed_function: Option<FunctionHandle>,
    /// Whether this box is the **canonical** cell of its callable, the one
    /// `Heap::function_cell` hands out, as opposed to a carried box an array or
    /// a call minted for one value. The distinction is load-bearing: the lazy
    /// `function_cells` index is rebuilt from the live boxes after a
    /// collection, and if it indexed carried boxes too, a later `function_cell`
    /// could answer with one of those, so a `Set` entry filed under the
    /// canonical cell would no longer be found by `set.has(f)`.
    canonical_cell: bool,
    /// Internal slot of a **class record**: the metadata token of the class
    /// this object stands for (`USER_CLASS_FLAG | typedef rid` for a user class,
    /// the realm token for a built-in). The record is what `x.constructor`
    /// answers and what `classBox` wraps a class value in. A nameless slot for
    /// the same reason as `weak_value`: the previous encoding stored the
    /// descriptor under the string key `__classDesc`, so a program object
    /// holding a class under that key (`{ __classDesc: SomeClass }`) answered
    /// `typeof` "function" and was compared as that class. A token is the
    /// CLR's identity for a type; a name never is. It is a `u32` with no GC
    /// edge, so tracing and relocation have nothing to visit.
    class_token: Option<u32>,
    /// Symbol keys whose **enumerable** attribute is cleared (skipped by spread
    /// and `Object.assign`).
    non_enumerable_symbols: HashSet<SymbolId>,
    /// Symbol keys whose **writable** attribute is cleared (reported by
    /// `getOwnPropertyDescriptor`; e.g. a built-in prototype's
    /// `Symbol.toStringTag`).
    non_writable_symbols: HashSet<SymbolId>,
    /// Symbol keys whose **configurable** attribute is cleared (re-definition
    /// and `delete` are refused; e.g. `Function.prototype[Symbol.hasInstance]`).
    non_configurable_symbols: HashSet<SymbolId>,
    /// Symbol-keyed function slots. Their writable / enumerable / configurable
    /// attributes live in the three symbol attribute sets above, like the
    /// symbol data properties; a slot absent from them is writable, enumerable
    /// and configurable (a plain `o[sym] = fn`).
    symbol_functions: BTreeMap<SymbolId, FunctionHandle>,
    /// Getter functions of symbol-keyed accessor properties.
    symbol_getters: BTreeMap<SymbolId, FunctionHandle>,
    /// Setter functions of symbol-keyed accessor properties.
    symbol_setters: BTreeMap<SymbolId, FunctionHandle>,
    string_functions: BTreeMap<String, FunctionHandle>,
    module_functions: BTreeMap<String, ModuleBoundFunction>,
    module_classes: BTreeMap<String, ModuleBoundClass>,
}

impl PartialEq for DynamicObject {
    fn eq(&self, other: &Self) -> bool {
        self.properties == other.properties
            && self.prototype == other.prototype
            && self.frozen == other.frozen
            && self.non_extensible == other.non_extensible
            && self.non_writable == other.non_writable
            && self.non_enumerable == other.non_enumerable
            && self.non_configurable == other.non_configurable
            && self.accessors == other.accessors
            && self.accessor_get == other.accessor_get
            && self.accessor_set == other.accessor_set
            && self.symbol_properties == other.symbol_properties
            && self.weak_value == other.weak_value
            // Included, unlike `raw_json` and `instance_bag`: an engine record
            // and a program object that happens to hold the same `"v"` accessor
            // are not the same thing, and leaving the marker out of equality is
            // the same confusion this stage removes from the element readers.
            // The two older markers want the same treatment; that is a separate
            // change (see docs/refactor-findings.md).
            && self.element_accessor == other.element_accessor
            // Same reasoning: a box around a callable and a program's object
            // that happens to hold the same properties are not the same thing.
            && self.boxed_function == other.boxed_function
            && self.canonical_cell == other.canonical_cell
            && self.class_token == other.class_token
            && self.non_enumerable_symbols == other.non_enumerable_symbols
            && self.non_writable_symbols == other.non_writable_symbols
            && self.non_configurable_symbols == other.non_configurable_symbols
            && self.symbol_functions == other.symbol_functions
            && self.symbol_getters == other.symbol_getters
            && self.symbol_setters == other.symbol_setters
            && self.string_functions == other.string_functions
            && self.module_functions == other.module_functions
            && self.module_classes == other.module_classes
    }
}

impl Eq for DynamicObject {}

/// A read-only view of one own string property's attributes, for
/// `Object.getOwnPropertyDescriptor`/`getOwnPropertyDescriptors`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PropertyDescriptor {
    Data {
        value: Any,
        writable: bool,
        enumerable: bool,
        configurable: bool,
    },
    Accessor {
        get: Option<FunctionHandle>,
        set: Option<FunctionHandle>,
        enumerable: bool,
        configurable: bool,
    },
}

/// The canonical array index of `name` (`"0"`, `"17"`, no leading zeros, below
/// 2^32 - 1), if it is one. Such keys enumerate first, in ascending order.
pub fn array_index(name: &str) -> Option<u32> {
    if name.is_empty() || name.len() > 10 || (name.len() > 1 && name.starts_with('0')) {
        return None;
    }
    if !name.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    name.parse::<u64>()
        .ok()
        .filter(|&n| n < u32::MAX as u64)
        .map(|n| n as u32)
}

impl DynamicObject {
    pub fn new() -> Self {
        Self::default()
    }
    /// Mark this table as the expando bag of a typed class instance.
    pub fn mark_instance_bag(&mut self) {
        self.instance_bag = true;
    }
    pub fn is_instance_bag(&self) -> bool {
        self.instance_bag
    }
    /// Whether `name` is an existing own data property a plain assignment would
    /// overwrite in place: present, not an accessor, not non-writable, and the
    /// object not frozen. The exact condition [`Self::set_existing`] checks.
    pub fn can_overwrite_data(&self, name: &str) -> bool {
        self.index.contains_key(name)
            && !self.accessors.contains(name)
            && !self.frozen
            && !self.non_writable.contains(name)
    }
    /// Append a brand-new string key in ECMAScript own-key order: canonical
    /// array indices first (ascending), then other strings by insertion.
    fn insert_new(&mut self, name: String, value: Any) {
        let position = match array_index(&name) {
            Some(new_index) => self
                .properties
                .iter()
                .position(|(key, _)| array_index(key).is_none_or(|existing| existing > new_index))
                .unwrap_or(self.properties.len()),
            None => self.properties.len(),
        };
        if position < self.properties.len() {
            for slot in self.index.values_mut() {
                if *slot >= position {
                    *slot += 1;
                }
            }
        }
        self.index.insert(name.clone(), position);
        self.properties.insert(position, (name, value));
    }
    /// Read a data property's value. Returns `None` for an absent key **or an
    /// accessor property** (reading an accessor requires invoking its getter,
    /// which happens a layer up in the interpreter).
    pub fn get(&self, name: &str) -> Option<Any> {
        // A function-slot key keeps only an ordering placeholder in the table.
        if self.accessors.contains(name) || self.string_functions.contains_key(name) {
            return None;
        }
        self.index.get(name).map(|&i| self.properties[i].1)
    }

    /// Overwrite an existing data property without allocating a key,
    /// answering whether the write happened. A caller holding only a `&str`
    /// (a static-field slot key built in a stack buffer) uses this to avoid
    /// the `String` that [`Self::set`] needs in order to insert, and falls
    /// back to `set` when this answers `false`.
    pub fn set_existing(&mut self, name: &str, value: Any) -> bool {
        let Some(&i) = self.index.get(name) else {
            return false;
        };
        if self.accessors.contains(name) || self.frozen || self.non_writable.contains(name) {
            return false;
        }
        if self.string_functions.contains_key(name) {
            self.string_functions.remove(name);
        }
        self.properties[i].1 = value;
        true
    }

    /// Insert or update a string data property through the ordinary assignment
    /// path (`obj.k = v`). Rejection returns `None` (non-throwing, matching
    /// `Object.freeze`): a new key is rejected on a non-extensible/frozen
    /// object; an existing non-writable data key (or any key on a frozen
    /// object) rejects the overwrite; an accessor key is left to the
    /// interpreter's setter path (no data value is written here).
    pub fn set(&mut self, name: impl Into<String>, value: Any) -> Option<Any> {
        let name = name.into();
        if let Some(&i) = self.index.get(&name) {
            if self.accessors.contains(&name) {
                // Accessor property: the data store does not apply; the
                // interpreter invokes the setter (if any) separately.
                return None;
            }
            if self.frozen || self.non_writable.contains(&name) {
                return None;
            }
            self.string_functions.remove(&name);
            return Some(std::mem::replace(&mut self.properties[i].1, value));
        }
        if self.frozen || self.non_extensible {
            return None;
        }
        self.insert_new(name, value);
        None
    }
    /// Define or redefine a string data property with an explicit `writable`
    /// attribute, leaving `enumerable`/`configurable` at their defaults (true).
    /// This is the legacy definition path backing `global.set`. A frozen object
    /// rejects it (returns `false`); a non-extensible object rejects adding a
    /// new key. Otherwise it inserts or overwrites and records writability.
    pub fn define(&mut self, name: impl Into<String>, value: Any, writable: bool) -> bool {
        let name = name.into();
        if self.frozen {
            return false;
        }
        let exists = self.index.contains_key(&name);
        if !exists && self.non_extensible {
            return false;
        }
        self.define_data(name, value, writable, true, true)
    }
    /// The full-descriptor definition path for `Object.defineProperty` with a
    /// **data** descriptor. Enforces configurability (an existing
    /// non-configurable key is rejected) and extensibility (a new key on a
    /// non-extensible object is rejected). Returns `true` on success.
    pub fn define_data(
        &mut self,
        name: impl Into<String>,
        value: Any,
        writable: bool,
        enumerable: bool,
        configurable: bool,
    ) -> bool {
        let name = name.into();
        let exists = self.index.contains_key(&name);
        if exists {
            if self.non_configurable.contains(&name) {
                return false;
            }
        } else if self.non_extensible {
            return false;
        }
        self.accessors.remove(&name);
        self.accessor_get.remove(&name);
        self.accessor_set.remove(&name);
        self.string_functions.remove(&name);
        if let Some(&i) = self.index.get(&name) {
            self.properties[i].1 = value;
        } else {
            self.insert_new(name.clone(), value);
        }
        self.apply_flags(&name, Some(writable), enumerable, configurable);
        true
    }
    /// The full-descriptor definition path for `Object.defineProperty` with an
    /// **accessor** descriptor. Same configurability/extensibility rules as
    /// [`define_data`](Self::define_data). A `None` getter/setter means the
    /// attribute is absent.
    pub fn define_accessor(
        &mut self,
        name: impl Into<String>,
        get: Option<FunctionHandle>,
        set: Option<FunctionHandle>,
        enumerable: bool,
        configurable: bool,
    ) -> bool {
        let name = name.into();
        let exists = self.index.contains_key(&name);
        if exists {
            if self.non_configurable.contains(&name) {
                return false;
            }
        } else if self.non_extensible {
            return false;
        }
        if !self.index.contains_key(&name) {
            self.insert_new(name.clone(), Any::null());
        }
        self.accessors.insert(name.clone());
        match get {
            Some(handle) => {
                self.accessor_get.insert(name.clone(), handle);
            }
            None => {
                self.accessor_get.remove(&name);
            }
        }
        match set {
            Some(handle) => {
                self.accessor_set.insert(name.clone(), handle);
            }
            None => {
                self.accessor_set.remove(&name);
            }
        }
        self.apply_flags(&name, None, enumerable, configurable);
        true
    }
    /// Redefine a property after the caller validated the change against the
    /// current descriptor (skips the non-configurable guard of
    /// [`define_data`](Self::define_data)).
    pub fn force_define_data(
        &mut self,
        name: impl Into<String>,
        value: Any,
        writable: bool,
        enumerable: bool,
        configurable: bool,
    ) -> bool {
        let name = name.into();
        self.non_configurable.remove(&name);
        self.define_data(name, value, writable, enumerable, configurable)
    }
    /// Accessor counterpart of [`force_define_data`](Self::force_define_data).
    pub fn force_define_accessor(
        &mut self,
        name: impl Into<String>,
        get: Option<FunctionHandle>,
        set: Option<FunctionHandle>,
        enumerable: bool,
        configurable: bool,
    ) -> bool {
        let name = name.into();
        self.non_configurable.remove(&name);
        self.define_accessor(name, get, set, enumerable, configurable)
    }
    /// Record the `writable`/`enumerable`/`configurable` cleared-attribute sets
    /// for `name`. `writable` is `None` for an accessor property (writability
    /// does not apply).
    fn apply_flags(
        &mut self,
        name: &str,
        writable: Option<bool>,
        enumerable: bool,
        configurable: bool,
    ) {
        match writable {
            Some(true) | None => {
                self.non_writable.remove(name);
            }
            Some(false) => {
                self.non_writable.insert(name.to_owned());
            }
        }
        if enumerable {
            self.non_enumerable.remove(name);
        } else {
            self.non_enumerable.insert(name.to_owned());
        }
        if configurable {
            self.non_configurable.remove(name);
        } else {
            self.non_configurable.insert(name.to_owned());
        }
    }
    /// Whether `name` may be reassigned through the ordinary [`set`](Self::set)
    /// path. An absent key is writable (a plain assignment would create it).
    pub fn is_writable(&self, name: &str) -> bool {
        !self.non_writable.contains(name)
    }
    /// Whether `name` is an enumerable own property (default true). An absent
    /// key reports `false`.
    pub fn is_enumerable(&self, name: &str) -> bool {
        self.index.contains_key(name) && !self.non_enumerable.contains(name)
    }
    /// Whether `name` is configurable (default true). An absent key reports
    /// `false`.
    pub fn is_configurable(&self, name: &str) -> bool {
        self.index.contains_key(name) && !self.non_configurable.contains(name)
    }
    /// Whether `name` is an accessor (get/set) property.
    pub fn is_accessor(&self, name: &str) -> bool {
        self.accessors.contains(name)
    }
    pub fn accessor_getter(&self, name: &str) -> Option<FunctionHandle> {
        self.accessor_get.get(name).copied()
    }
    pub fn accessor_setter(&self, name: &str) -> Option<FunctionHandle> {
        self.accessor_set.get(name).copied()
    }
    /// The own descriptor for `name`, or `None` if there is no own property.
    pub fn descriptor(&self, name: &str) -> Option<PropertyDescriptor> {
        let &i = self.index.get(name)?;
        let enumerable = !self.non_enumerable.contains(name);
        let configurable = !self.non_configurable.contains(name);
        if self.accessors.contains(name) {
            Some(PropertyDescriptor::Accessor {
                get: self.accessor_get.get(name).copied(),
                set: self.accessor_set.get(name).copied(),
                enumerable,
                configurable,
            })
        } else {
            Some(PropertyDescriptor::Data {
                value: self.properties[i].1,
                writable: !self.non_writable.contains(name),
                enumerable,
                configurable,
            })
        }
    }
    /// All own string-data-property keys, in insertion order
    /// (`getOwnPropertyNames`): both enumerable and non-enumerable, data and
    /// accessor.
    pub fn keys(&self) -> impl Iterator<Item = &str> + '_ {
        self.properties.iter().map(|(name, _)| name.as_str())
    }
    /// Own **enumerable** string-data-property keys, in insertion order
    /// (`Object.keys`).
    pub fn enumerable_keys(&self) -> impl Iterator<Item = &str> + '_ {
        self.properties
            .iter()
            .map(|(name, _)| name.as_str())
            .filter(move |name| !self.non_enumerable.contains(*name))
    }
    /// Own **enumerable** data entries, in insertion order
    /// (`Object.values`/`entries`/`assign`). Accessor properties are skipped
    /// (their value is produced by invoking the getter, a layer up).
    pub fn entries(&self) -> impl Iterator<Item = (&str, Any)> + '_ {
        self.properties
            .iter()
            .filter(move |(name, _)| {
                !self.non_enumerable.contains(name)
                    && !self.accessors.contains(name)
                    && !self.string_functions.contains_key(name)
            })
            .map(|(name, value)| (name.as_str(), *value))
    }
    pub fn is_frozen(&self) -> bool {
        if self.frozen {
            return true;
        }
        // Granular freeze: non-extensible and every own key non-configurable,
        // with every data key non-writable.
        self.non_extensible
            && self.properties.iter().all(|(name, _)| {
                self.non_configurable.contains(name)
                    && (self.accessors.contains(name) || self.non_writable.contains(name))
            })
    }
    /// `Object.freeze`: non-extensible, every own key non-writable (data) and
    /// non-configurable.
    pub fn freeze(&mut self) {
        self.frozen = true;
        self.non_extensible = true;
        let names: Vec<String> = self.properties.iter().map(|(n, _)| n.clone()).collect();
        for name in names {
            if !self.accessors.contains(&name) {
                self.non_writable.insert(name.clone());
            }
            self.non_configurable.insert(name);
        }
    }
    /// `Object.seal`: non-extensible, every own key non-configurable (values of
    /// data properties stay writable).
    pub fn seal(&mut self) {
        self.non_extensible = true;
        let names: Vec<String> = self.properties.iter().map(|(n, _)| n.clone()).collect();
        for name in names {
            self.non_configurable.insert(name);
        }
    }
    /// Whether every own key is non-configurable and the object is
    /// non-extensible (`Object.isSealed`).
    pub fn is_sealed(&self) -> bool {
        self.non_extensible
            && self
                .properties
                .iter()
                .all(|(name, _)| self.non_configurable.contains(name))
    }
    /// `Object.preventExtensions`.
    pub fn prevent_extensions(&mut self) {
        self.non_extensible = true;
    }
    /// Whether new keys may be added (`Object.isExtensible`).
    /// Mark this object as a `JSON.rawJSON` box.
    pub fn mark_raw_json(&mut self) {
        self.raw_json = true;
    }
    /// Whether this object carries the `[[IsRawJSON]]` internal slot.
    pub fn is_raw_json(&self) -> bool {
        self.raw_json
    }
    /// Make this object the accessor record of an array element.
    pub fn mark_element_accessor(&mut self) {
        self.element_accessor = true;
    }
    /// Whether this object is an array element accessor record. A program's own
    /// object can never answer `true` here, whatever keys it carries.
    pub fn is_element_accessor(&self) -> bool {
        self.element_accessor
    }
    /// Make this object a box around `function`.
    pub fn set_boxed_function(&mut self, function: FunctionHandle) {
        self.boxed_function = Some(function);
    }
    /// The callable this object is a box around, if it is one. `None` for every
    /// object a program can reach, whatever keys it carries.
    pub fn boxed_function(&self) -> Option<FunctionHandle> {
        self.boxed_function
    }
    /// Make this box the canonical cell of its callable (see `canonical_cell`).
    pub fn mark_canonical_cell(&mut self) {
        self.canonical_cell = true;
    }
    /// Whether this is the canonical cell of its callable, rather than a box an
    /// array or a call minted for one value.
    pub fn is_canonical_cell(&self) -> bool {
        self.canonical_cell
    }
    /// Make this object the record of the class with metadata token `token`.
    pub fn set_class_token(&mut self, token: u32) {
        self.class_token = Some(token);
    }
    /// The class token this record stands for, if it is a class record. `None`
    /// for every object a program can build, whatever keys it carries.
    pub fn class_token(&self) -> Option<u32> {
        self.class_token
    }
    /// Make this object the box of a weak-collection value, holding `value`.
    pub fn set_weak_value(&mut self, value: Any) {
        self.weak_value = Some(value);
    }
    /// The boxed weak-collection value, if this object is such a box. `None`
    /// for every object a program can reach, whatever keys it carries.
    pub fn weak_value(&self) -> Option<Any> {
        self.weak_value
    }
    pub fn is_extensible(&self) -> bool {
        !self.non_extensible && !self.frozen
    }
    pub fn prototype(&self) -> Option<Any> {
        self.prototype
    }
    pub fn set_prototype(&mut self, prototype: Option<Any>) {
        self.prototype = prototype;
    }
    pub fn get_symbol(&self, symbol: SymbolId) -> Option<Any> {
        self.symbol_properties.get(&symbol).copied()
    }
    /// The object's own symbol keys in a stable order (the id order of the
    /// backing store). Backs `Object.getOwnPropertySymbols` and, later,
    /// symbol-key copying for object spread and serialization.
    pub fn symbol_keys(&self) -> impl Iterator<Item = SymbolId> + '_ {
        self.symbol_order
            .iter()
            .copied()
            .filter(|symbol| self.has_symbol_key(*symbol))
    }
    /// Whether `symbol` names an own property of any kind: a data value, a
    /// function slot or an accessor.
    pub fn has_symbol_key(&self, symbol: SymbolId) -> bool {
        self.symbol_properties.contains_key(&symbol)
            || self.symbol_functions.contains_key(&symbol)
            || self.symbol_getters.contains_key(&symbol)
            || self.symbol_setters.contains_key(&symbol)
    }
    /// Record a symbol key in first-insertion order (idempotent).
    fn note_symbol_key(&mut self, symbol: SymbolId) {
        if !self.has_symbol_key(symbol) {
            self.symbol_order.push(symbol);
        }
    }
    /// Define a symbol-keyed data property with an explicit enumerable flag
    /// (`Object.defineProperty(o, sym, ...)`). Rejected on a non-extensible
    /// object when the key is new.
    pub fn define_symbol(&mut self, symbol: SymbolId, value: Any, enumerable: bool) -> bool {
        if !self.has_symbol_key(symbol) && (self.non_extensible || self.frozen) {
            return false;
        }
        self.note_symbol_key(symbol);
        self.symbol_properties.insert(symbol, value);
        // A (re)definition as a data or accessor property supersedes any
        // function slot or getter held under the key.
        self.symbol_functions.remove(&symbol);
        self.symbol_getters.remove(&symbol);
        self.symbol_setters.remove(&symbol);
        if enumerable {
            self.non_enumerable_symbols.remove(&symbol);
        } else {
            self.non_enumerable_symbols.insert(symbol);
        }
        true
    }
    /// Clear the **writable** attribute of an existing own symbol data property
    /// or function slot.
    pub fn mark_symbol_readonly(&mut self, symbol: SymbolId) {
        if self.has_symbol_key(symbol) {
            self.non_writable_symbols.insert(symbol);
        }
    }
    /// Set the **enumerable** attribute of an existing own symbol key.
    pub fn set_symbol_enumerable(&mut self, symbol: SymbolId, enumerable: bool) {
        if !self.has_symbol_key(symbol) {
            return;
        }
        if enumerable {
            self.non_enumerable_symbols.remove(&symbol);
        } else {
            self.non_enumerable_symbols.insert(symbol);
        }
    }
    /// Set the **writable** attribute of an existing own symbol key.
    pub fn set_symbol_writable(&mut self, symbol: SymbolId, writable: bool) {
        if writable {
            self.non_writable_symbols.remove(&symbol);
        } else {
            self.mark_symbol_readonly(symbol);
        }
    }
    /// Set the **configurable** attribute of an existing own symbol key.
    pub fn set_symbol_configurable(&mut self, symbol: SymbolId, configurable: bool) {
        if !self.has_symbol_key(symbol) {
            return;
        }
        if configurable {
            self.non_configurable_symbols.remove(&symbol);
        } else {
            self.non_configurable_symbols.insert(symbol);
        }
    }
    /// Whether an own symbol key is configurable (a frozen or sealed
    /// object's are not).
    pub fn is_symbol_configurable(&self, symbol: SymbolId) -> bool {
        !self.frozen && !self.non_configurable_symbols.contains(&symbol)
    }
    /// Whether an own symbol data property is writable (a frozen object's are not).
    pub fn is_symbol_writable(&self, symbol: SymbolId) -> bool {
        !self.frozen && !self.non_writable_symbols.contains(&symbol)
    }
    /// Whether the symbol key is an own enumerable property.
    pub fn is_symbol_enumerable(&self, symbol: SymbolId) -> bool {
        self.has_symbol_key(symbol) && !self.non_enumerable_symbols.contains(&symbol)
    }
    /// Whether a plain assignment `obj.name = v` would be accepted by the data
    /// path (strict-mode callers throw when this is `false`). An accessor key
    /// is accepted here (its setter is dispatched separately).
    pub fn can_set(&self, name: &str) -> bool {
        if self.index.contains_key(name) {
            self.can_set_existing(name)
        } else {
            !(self.frozen || self.non_extensible)
        }
    }
    /// Whether a write to an own property that **exists** succeeds, for one
    /// this table does not hold.
    ///
    /// A typed class instance keeps its declared fields in the fixed layout, so
    /// `can_set` judges one a new key and refuses it on a merely sealed object
    /// -- a write node performs. Sealing forbids adding and removing keys, not
    /// writing the ones already there, and a declared field is always already
    /// there.
    pub fn can_set_existing(&self, name: &str) -> bool {
        self.accessors.contains(name) || !(self.frozen || self.non_writable.contains(name))
    }
    /// Whether this table restricts writing a property that **exists**.
    ///
    /// The cheap half of [`can_set_existing`](Self::can_set_existing): it needs
    /// no name, so a store path can ask this first and only look the name up
    /// when the answer is `true`. Sealing and non-extensibility are not
    /// restrictions on an existing property, so they are not consulted.
    pub fn restricts_existing_writes(&self) -> bool {
        self.frozen || !self.non_writable.is_empty()
    }
    /// Whether `delete obj.name` succeeds (absent keys succeed vacuously).
    pub fn can_delete(&self, name: &str) -> bool {
        !self.index.contains_key(name) || !(self.frozen || self.non_configurable.contains(name))
    }
    /// `delete obj[symbol]`: removes the own symbol property. Absent keys succeed;
    /// a frozen object refuses (returns `false`).
    pub fn remove_symbol(&mut self, symbol: SymbolId) -> bool {
        if !self.has_symbol_key(symbol) {
            return true;
        }
        if !self.is_symbol_configurable(symbol) {
            return false;
        }
        self.symbol_properties.remove(&symbol);
        self.symbol_functions.remove(&symbol);
        self.symbol_getters.remove(&symbol);
        self.symbol_setters.remove(&symbol);
        self.non_enumerable_symbols.remove(&symbol);
        self.non_writable_symbols.remove(&symbol);
        self.non_configurable_symbols.remove(&symbol);
        self.symbol_order.retain(|s| *s != symbol);
        true
    }
    pub fn set_symbol(&mut self, symbol: SymbolId, value: Any) -> Option<Any> {
        self.note_symbol_key(symbol);
        // A data write replaces a function value held in the function slot.
        self.symbol_functions.remove(&symbol);
        self.symbol_properties.insert(symbol, value)
    }
    pub fn get_symbol_getter(&self, symbol: SymbolId) -> Option<FunctionHandle> {
        self.symbol_getters.get(&symbol).copied()
    }
    pub fn set_symbol_getter(
        &mut self,
        symbol: SymbolId,
        function: FunctionHandle,
    ) -> Option<FunctionHandle> {
        self.note_symbol_key(symbol);
        self.symbol_getters.insert(symbol, function)
    }
    pub fn get_symbol_setter(&self, symbol: SymbolId) -> Option<FunctionHandle> {
        self.symbol_setters.get(&symbol).copied()
    }
    pub fn set_symbol_setter(
        &mut self,
        symbol: SymbolId,
        function: FunctionHandle,
    ) -> Option<FunctionHandle> {
        self.note_symbol_key(symbol);
        self.symbol_setters.insert(symbol, function)
    }
    pub fn get_symbol_function(&self, symbol: SymbolId) -> Option<FunctionHandle> {
        self.symbol_functions.get(&symbol).copied()
    }
    /// Own string-keyed function-slot entries (methods), in no particular order.
    pub fn function_entries(&self) -> Vec<(String, FunctionHandle)> {
        self.string_functions
            .iter()
            .map(|(name, handle)| (name.clone(), *handle))
            .collect()
    }
    /// Own symbol-keyed function-slot entries.
    pub fn symbol_function_entries(&self) -> Vec<(SymbolId, FunctionHandle)> {
        self.symbol_functions
            .iter()
            .map(|(symbol, handle)| (*symbol, *handle))
            .collect()
    }
    pub fn get_function(&self, name: &str) -> Option<FunctionHandle> {
        self.string_functions.get(name).copied()
    }
    pub fn set_function(
        &mut self,
        name: impl Into<String>,
        function: FunctionHandle,
    ) -> Option<FunctionHandle> {
        let name = name.into();
        // Register the key in the ordered property table so own-key
        // enumeration sees function-valued properties in insertion order.
        // A key that holds a data value keeps its place and loses the value.
        if let Some(&at) = self.index.get(&name) {
            self.properties[at].1 = Any::void();
        } else if !self.non_extensible {
            self.insert_new(name.clone(), Any::void());
        }
        self.string_functions.insert(name, function)
    }
    /// Install a built-in method value: a function-slot property that is
    /// writable and configurable but not enumerable (ECMAScript 18: built-in
    /// function properties).
    pub fn set_method(
        &mut self,
        name: impl Into<String>,
        function: FunctionHandle,
    ) -> Option<FunctionHandle> {
        let name = name.into();
        self.non_enumerable.insert(name.clone());
        self.set_function(name, function)
    }
    /// Store a function under a symbol key. A new key is writable, enumerable
    /// and configurable (a plain `o[sym] = fn`); an existing key keeps its
    /// attributes. Its slot in the data table, if any, is superseded.
    pub fn set_symbol_function(
        &mut self,
        symbol: SymbolId,
        function: FunctionHandle,
    ) -> Option<FunctionHandle> {
        self.note_symbol_key(symbol);
        self.symbol_properties.remove(&symbol);
        self.symbol_functions.insert(symbol, function)
    }
    /// Install a built-in or class method value under a symbol key: writable
    /// and configurable but not enumerable (ECMAScript 18: built-in function
    /// properties; ClassDefinitionEvaluation methods).
    pub fn set_symbol_method(
        &mut self,
        symbol: SymbolId,
        function: FunctionHandle,
    ) -> Option<FunctionHandle> {
        let previous = self.set_symbol_function(symbol, function);
        self.non_enumerable_symbols.insert(symbol);
        previous
    }
    pub fn get_module_function(&self, name: &str) -> Option<&ModuleBoundFunction> {
        self.module_functions.get(name)
    }
    pub fn set_module_function(
        &mut self,
        name: impl Into<String>,
        function: ModuleBoundFunction,
    ) -> Option<ModuleBoundFunction> {
        self.module_functions.insert(name.into(), function)
    }
    pub fn module_function_names(&self) -> impl Iterator<Item = &str> + '_ {
        self.module_functions.keys().map(String::as_str)
    }
    pub fn get_module_class(&self, name: &str) -> Option<&ModuleBoundClass> {
        self.module_classes.get(name)
    }
    pub fn set_module_class(
        &mut self,
        name: impl Into<String>,
        class: ModuleBoundClass,
    ) -> Option<ModuleBoundClass> {
        self.module_classes.insert(name.into(), class)
    }
    /// Remove a string property. A frozen object, or a **non-configurable**
    /// property, rejects removal (returns `None`).
    pub fn remove(&mut self, name: &str) -> Option<Any> {
        if self.frozen || self.non_configurable.contains(name) {
            return None;
        }
        let position = self.index.remove(name)?;
        self.non_writable.remove(name);
        self.non_enumerable.remove(name);
        self.non_configurable.remove(name);
        self.accessors.remove(name);
        self.accessor_get.remove(name);
        self.accessor_set.remove(name);
        self.string_functions.remove(name);
        let (_, value) = self.properties.remove(position);
        for slot in self.index.values_mut() {
            if *slot > position {
                *slot -= 1;
            }
        }
        Some(value)
    }
    pub fn contains(&self, name: &str) -> bool {
        self.index.contains_key(name)
    }
    pub fn len(&self) -> usize {
        self.properties.len()
    }
    pub fn is_empty(&self) -> bool {
        self.properties.is_empty()
    }
    pub fn object_references(&self) -> impl Iterator<Item = usize> + '_ {
        self.properties
            .iter()
            .filter_map(|(_, value)| value.as_object())
            .chain(self.prototype.iter().filter_map(|value| value.as_object()))
            .chain(
                self.symbol_properties
                    .values()
                    .filter_map(|value| value.as_object()),
            )
            .chain(
                self.function_handles()
                    .filter_map(|handle| handle.environment()),
            )
            // The weak-value slot is ordinary strong storage of this box; the
            // box itself is what a `WeakMap` holds weakly, through the
            // ephemeron, so an object stored by value must be traced from here
            // or it is swept while the box is still reachable from a live key.
            .chain(self.weak_value.iter().filter_map(|value| value.as_object()))
    }

    /// Every string-table handle this object stores as a value: string
    /// properties, the prototype link and symbol-keyed properties. Property
    /// *keys* are Rust strings, not handles. The string counterpart of
    /// [`Self::object_references`]; the two cover the same value storage.
    /// Function handles hold a method rid and an environment address, never a
    /// string handle.
    pub fn string_references(&self) -> impl Iterator<Item = u32> + '_ {
        self.properties
            .iter()
            .filter_map(|(_, value)| value.as_string())
            .chain(self.prototype.iter().filter_map(|value| value.as_string()))
            .chain(
                self.symbol_properties
                    .values()
                    .filter_map(|value| value.as_string()),
            )
            // `wm.set(key, "hello")` boxes a string handle into this slot; a
            // handle traced nowhere is swept out of the string table.
            .chain(self.weak_value.iter().filter_map(|value| value.as_string()))
    }

    /// Every `FunctionHandle` this object stores. A closure environment is a
    /// managed reference, so the trace in [`Self::object_references`] and the
    /// rewrite in [`Self::rewrite_object_references`] must cover exactly the
    /// same handles: one that is traced but not rewritten keeps a stale
    /// address after a moving collection, and one that is rewritten but not
    /// traced points at reclaimed storage. Both go through this iterator so
    /// adding a function-valued map cannot update only one of them.
    fn function_handles(&self) -> impl Iterator<Item = &FunctionHandle> + '_ {
        self.symbol_functions
            .values()
            .chain(self.symbol_getters.values())
            .chain(self.symbol_setters.values())
            .chain(self.string_functions.values())
            .chain(self.accessor_get.values())
            .chain(self.accessor_set.values())
            // The box slot is a function-valued slot like the maps beside it:
            // its captured environment is a managed reference, so it must be
            // traced and rewritten through this pair, or a moving collection
            // leaves the box pointing at reclaimed storage.
            .chain(self.boxed_function.iter())
    }

    /// The mutable counterpart of [`Self::function_handles`].
    fn function_handles_mut(&mut self) -> impl Iterator<Item = &mut FunctionHandle> + '_ {
        self.symbol_functions
            .values_mut()
            .chain(self.symbol_getters.values_mut())
            .chain(self.symbol_setters.values_mut())
            .chain(self.string_functions.values_mut())
            .chain(self.accessor_get.values_mut())
            .chain(self.accessor_set.values_mut())
            // The mutable half of the pair above: adding to one and not the
            // other is the bug both comments exist to prevent.
            .chain(self.boxed_function.iter_mut())
    }

    pub fn rewrite_object_references(&mut self, map: impl Fn(usize) -> usize + Copy) -> usize {
        let mut rewritten = 0;
        for (_, value) in self.properties.iter_mut() {
            let mapped = value.map_object_address(map);
            if mapped != *value {
                rewritten += 1;
                *value = mapped;
            }
        }
        if let Some(prototype) = self.prototype.as_mut() {
            let mapped = prototype.map_object_address(map);
            if mapped != *prototype {
                rewritten += 1;
                *prototype = mapped;
            }
        }
        for value in self.symbol_properties.values_mut() {
            let mapped = value.map_object_address(map);
            if mapped != *value {
                rewritten += 1;
                *value = mapped;
            }
        }
        // Traced in `object_references`, so it must move with the rest: a slot
        // traced but not rewritten keeps a stale address after a moving
        // collection.
        if let Some(value) = self.weak_value.as_mut() {
            let mapped = value.map_object_address(map);
            if mapped != *value {
                rewritten += 1;
                *value = mapped;
            }
        }
        // A function-valued property (a method, an accessor, a boxed closure)
        // holds its captured environment as a raw managed address, so it moves
        // with the object it points at. `relocate_environment` keeps the bound
        // discriminant, which `FunctionHandle::new` would drop.
        for handle in self.function_handles_mut() {
            let Some(environment) = handle.environment() else {
                continue;
            };
            let mapped = map(environment);
            if mapped != environment {
                *handle = handle.relocate_environment(Some(mapped));
                rewritten += 1;
            }
        }
        rewritten
    }
}
