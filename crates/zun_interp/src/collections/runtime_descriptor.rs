//! Error-stack rendering and object own-entry / property-descriptor builders.
//!
//! Methods moved verbatim out of the collection dispatch module.

use super::*;

impl<'a> Interp<'a> {
    /// Enumerate the own enumerable string keys and their values for either a
    /// dynamic object (insertion-ordered dynamic keys) or a fixed-layout typed
    /// object (declared instance fields, base classes first, static and private
    /// fields excluded).
    pub(crate) fn object_own_entries(
        &mut self,
        obj: zun_gc::Obj,
    ) -> Result<Vec<(String, Value)>, RunError> {
        self.object_own_entries_impl(obj, true)
    }

    /// Enumerate own enumerable keys; `read_values` false skips getters (values
    /// come back as `undefined`), as `Object.keys` never reads property values.
    pub(crate) fn object_own_entries_impl(
        &mut self,
        obj: zun_gc::Obj,
        read_values: bool,
    ) -> Result<Vec<(String, Value)>, RunError> {
        // A primitive wrapper object (`new String("hi")`, `new Number(1)`):
        // a string wrapper exposes its characters; number/boolean wrappers
        // have no own enumerable properties.
        // The internal `value` slot of the wrapper is never listed; a property
        // a script stored on the wrapper follows the indices.
        if let Some(kind) = self.wrapper_instance_kind(obj) {
            let mut out: Vec<(String, Value)> = Vec::new();
            if kind == "String" {
                let text = self.string_wrapper_text(obj).unwrap_or_default();
                out.extend(
                    text.chars()
                        .enumerate()
                        .map(|(index, ch)| (index.to_string(), Value::Str(ch.to_string().into()))),
                );
            }
            out.extend(Self::wrapper_expandos(obj, true));
            return Ok(out);
        }
        // A typed array: its elements by index.
        if let Some(len) = crate::typed_arrays::element_len(obj) {
            let mut out: Vec<(String, Value)> = Vec::with_capacity(len);
            for index in 0..len {
                if let Some(element) = crate::typed_arrays::read_element(obj, index) {
                    out.push((index.to_string(), element));
                }
            }
            // Named properties a script stored on the view follow its elements.
            let expandos = zun_gc::with_current_heap(|heap| {
                heap.dynamic_keys(obj)
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|key| heap.dynamic_is_enumerable(obj, key))
                    .filter_map(|key| {
                        if let Some(function) = heap.dynamic_get_function(obj, &key) {
                            return Some((key, Value::Function(function)));
                        }
                        heap.dynamic_get(obj, &key)
                            .and_then(|any| Value::unbox_any(any, heap))
                            .map(|value| (key, value))
                    })
                    .collect::<Vec<_>>()
            });
            out.extend(expandos);
            return Ok(out);
        }
        // An array: its present indices (as strings), then enumerable expando
        // properties.
        if let Some(len) = zun_gc::with_current_heap(|heap| heap.array_len(obj)) {
            let mut out: Vec<(String, Value)> = Vec::new();
            let mut present = zun_gc::with_current_heap(|heap| heap.array_present_indices(obj))
                .unwrap_or_default();
            // An index defined `enumerable: false` is not an entry (§7.3.23).
            // Only an array that recorded attributes is filtered.
            zun_gc::with_current_heap(|heap| {
                if heap.array_has_element_attributes(obj) {
                    present.retain(|&index| {
                        heap.array_element_attributes(obj, index) & zun_core::ELEMENT_HIDDEN == 0
                    });
                }
            });
            let _ = len;
            for index in present {
                let element = zun_gc::with_current_heap(|heap| {
                    heap.array_get(obj, index)
                        .filter(|any| !any.is_hole())
                        .and_then(|any| Value::unbox_any(any, heap))
                });
                if let Some(element) = element {
                    out.push((index.to_string(), element));
                }
            }
            let expandos = zun_gc::with_current_heap(|heap| {
                heap.dynamic_keys(obj)
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|key| heap.dynamic_is_enumerable(obj, key))
                    .filter_map(|key| {
                        // A method installed on the array (`arr.join = fn`)
                        // rides in the function slot and is an own property too.
                        if let Some(function) = heap.dynamic_get_function(obj, &key) {
                            return Some((key, Value::Function(function)));
                        }
                        heap.dynamic_get(obj, &key)
                            .and_then(|any| Value::unbox_any(any, heap))
                            .map(|value| (key, value))
                    })
                    .collect::<Vec<_>>()
            });
            out.extend(expandos);
            return Ok(out);
        }
        // A proxy that defines `ownKeys` or `getOwnPropertyDescriptor` answers
        // through those traps.
        if let Some(entries) = self.proxy_own_entries(obj, read_values)? {
            return Ok(entries);
        }
        // A proxy without the relevant trap defers to its target, where the
        // properties actually live. `Object.keys(new Proxy({b: 2}, {}))`
        // answered empty and `JSON.stringify` of any proxy answered `{}`,
        // while `getOwnPropertyNames` already routed correctly.
        let obj = self.enumerability_holder(obj);
        if zun_gc::with_current_heap(|heap| {
            heap.is_dynamic_object(obj) && !heap.is_instance_bag(obj)
        }) {
            let keys = zun_gc::with_current_heap(|heap| heap.dynamic_keys(obj))
                .ok_or(RunError::BadToken)?;
            let mut out = Vec::with_capacity(keys.len());
            for key in keys {
                let (enumerable, getter, data, function) = zun_gc::with_current_heap(|heap| {
                    (
                        heap.dynamic_is_enumerable(obj, &key),
                        heap.dynamic_accessor_getter(obj, &key),
                        heap.dynamic_get(obj, &key),
                        heap.dynamic_get_function(obj, &key),
                    )
                });
                if !enumerable {
                    continue;
                }
                if !read_values {
                    out.push((key, Value::Void));
                    continue;
                }
                // A function-valued own property rides in the function slot;
                // it is an entry like any other, in its insertion position.
                let value = if let Some(function) = function {
                    Value::Function(function)
                } else if let Some(getter) = getter {
                    self.invoke_function_value(getter, self.with_this_arg(getter, obj, Vec::new()))?
                } else if zun_gc::with_current_heap(|heap| heap.dynamic_is_accessor(obj, &key)) {
                    Value::Void
                } else if let Some(data) = data {
                    zun_gc::with_current_heap(|heap| Value::unbox_any(data, heap))
                        .ok_or(RunError::BadToken)?
                } else {
                    continue;
                };
                out.push((key, value));
            }
            return Ok(out);
        }
        // Typed object: walk the declared-field layout from the base-most type
        // down to the concrete type so keys read in definition order.
        let type_rid = obj.typedef_rid();
        // A platform interface keeps its state in internal slots, reachable
        // only through its accessors: `Object.getOwnPropertyNames(new URL(..))`
        // is empty. The prelude models those slots as declared fields, which
        // listed them all.
        if self.platform_internal_slots(type_rid) {
            return Ok(Self::wrapper_expandos(obj, true));
        }
        let mut chain = Vec::new();
        let mut current = type_rid;
        loop {
            // A zero rid is not a valid TypeDef (1-based); stop walking rather
            // than underflow on `current - 1`.
            if current == 0 {
                break;
            }
            chain.push(current);
            let ty = self
                .module
                .tables
                .type_defs
                .get(current as usize - 1)
                .ok_or(RunError::BadToken)?;
            if ty.base.is_null() || ty.base.table() != Some(zun_metadata::TableKind::TypeDef) {
                break;
            }
            current = ty.base.rid();
        }
        // Every TypeDef's field range already includes the inherited fields
        // (base-first), so only the concrete type is walked. The leading fields
        // that belong to a runtime-internal base (the `Error` record slots,
        // `AggregateError.errors`, a `__Builtin*` wrapper's native value) are
        // not own enumerable properties and are skipped.
        let mut hidden_prefix = 0usize;
        for &rid in &chain {
            let ty = self
                .module
                .tables
                .type_defs
                .get(rid as usize - 1)
                .ok_or(RunError::BadToken)?;
            let name = self.module.strings.get(ty.name);
            if matches!(name, "Error" | "AggregateError" | "Date") || name.starts_with("__Builtin") {
                hidden_prefix = hidden_prefix.max((ty.field_end - ty.field_start) as usize);
            }
        }
        chain.reverse();
        let mut out = Vec::new();
        for type_rid in chain.into_iter().rev().take(1) {
            let (field_start, field_end) = {
                let ty = self
                    .module
                    .tables
                    .type_defs
                    .get(type_rid as usize - 1)
                    .ok_or(RunError::BadToken)?;
                (ty.field_start, ty.field_end)
            };
            for field_rid in field_start..field_end {
                if ((field_rid - field_start) as usize) < hidden_prefix {
                    continue;
                }
                let field = self
                    .module
                    .tables
                    .field_defs
                    .get(field_rid as usize - 1)
                    .ok_or(RunError::BadToken)?;
                if field.is_static || field.is_private {
                    continue;
                }
                let name = self.module.strings.get(field.name).to_string();
                let layout = self.types.get_field(field_rid).ok_or(RunError::BadToken)?;
                // By name: `Object.keys`/`values`/`entries` and `JSON.stringify`
                // read this, so a foreign `null` in a typed slot is listed as
                // `null` -- and listed **once**, because the store that put it
                // there no longer also writes an expando of the same name.
                let value = zun_gc::with_current_heap(|heap| {
                    crate::value::load_field_by_name(layout.kind, obj, layout.slot, heap)
                });
                if Self::is_deleted_field(obj, &name, layout.kind, &value) {
                    continue;
                }
                out.push((name, value));
            }
        }
        // An assigned `Error.name` is an own enumerable data property.
        if let Some(value) = self.error_assigned_name(obj) {
            out.push(("name".to_string(), value));
        }
        // Expando properties of a typed instance follow its declared fields;
        // canonical integer keys sort first, as for any ordinary object.
        if zun_gc::with_current_heap(|heap| heap.is_instance_bag(obj)) {
            // A deleted field stored again is taken out of the layout order
            // and listed among the expandos, after the key it was added after.
            let mut moved: Vec<(Option<String>, (String, Value))> = Vec::new();
            for (name, anchor) in
                zun_gc::with_current_heap(|heap| heap.readded_fields(obj))
            {
                if let Some(at) = out.iter().position(|(key, _)| *key == name) {
                    moved.push((anchor, out.remove(at)));
                }
            }
            let extras: Vec<(String, Value)> = zun_gc::with_current_heap(|heap| {
                let mut extras = Vec::new();
                let mut place = |after: Option<&str>, extras: &mut Vec<(String, Value)>| {
                    moved.retain(|(anchor, entry)| {
                        let here = anchor.as_deref() == after;
                        if here {
                            extras.push(entry.clone());
                        }
                        !here
                    });
                };
                place(None, &mut extras);
                for key in heap.dynamic_keys(obj).unwrap_or_default() {
                    if heap.dynamic_is_enumerable(obj, &key) {
                        // A function-valued expando rides in the function slot.
                        let value = match heap.dynamic_get_function(obj, &key) {
                            Some(function) => Some(Value::Function(function)),
                            None => heap
                                .dynamic_get(obj, &key)
                                .and_then(|any| Value::unbox_any(any, heap)),
                        };
                        if let Some(value) = value {
                            extras.push((key.clone(), value));
                        }
                    }
                    place(Some(&key), &mut extras);
                }
                extras.extend(moved.drain(..).map(|(_, entry)| entry));
                extras
            });
            out.extend(extras);
            let is_index = |key: &str| {
                key.parse::<u32>()
                    .is_ok_and(|n| n.to_string() == key && n != u32::MAX)
            };
            let (mut indexed, rest): (Vec<_>, Vec<_>) =
                out.into_iter().partition(|(key, _)| is_index(key));
            indexed.sort_by_key(|(key, _)| key.parse::<u32>().unwrap_or(0));
            indexed.extend(rest);
            out = indexed;
        }
        Ok(out)
    }

    /// The properties a script stored on the primitive-wrapper instance `obj`,
    /// in insertion order; `enumerable_only` drops the non-enumerable ones.
    fn wrapper_expandos(obj: zun_gc::Obj, enumerable_only: bool) -> Vec<(String, Value)> {
        zun_gc::with_current_heap(|heap| {
            heap.dynamic_keys(obj)
                .unwrap_or_default()
                .into_iter()
                .filter(|key| !enumerable_only || heap.dynamic_is_enumerable(obj, key))
                .map(|key| {
                    let value = match heap.dynamic_get_function(obj, &key) {
                        Some(function) => Value::Function(function),
                        None => heap
                            .dynamic_get(obj, &key)
                            .and_then(|any| Value::unbox_any(any, heap))
                            .unwrap_or(Value::Void),
                    };
                    (key, value)
                })
                .collect()
        })
    }

    /// Own string property names of `obj` (dynamic or typed), including
    /// non-enumerable keys (`getOwnPropertyNames`).
    pub(crate) fn object_own_names(&mut self, obj: zun_gc::Obj) -> Result<Vec<String>, RunError> {
        if let Some(kind) = self.wrapper_instance_kind(obj) {
            let mut names: Vec<String> = Vec::new();
            if kind == "String" {
                let text = self.string_wrapper_text(obj).unwrap_or_default();
                names.extend((0..text.chars().count()).map(|index| index.to_string()));
                names.push("length".to_owned());
            }
            names.extend(Self::wrapper_expandos(obj, false).into_iter().map(|(name, _)| name));
            return Ok(names);
        }
        if let Some(len) = zun_gc::with_current_heap(|heap| heap.array_len(obj)) {
            let mut names: Vec<String> = zun_gc::with_current_heap(|heap| {
                (0..len)
                    .filter(|&index| !heap.array_get(obj, index).is_some_and(|any| any.is_hole()))
                    .map(|index| index.to_string())
                    .collect()
            });
            names.push("length".to_owned());
            let expandos =
                zun_gc::with_current_heap(|heap| heap.dynamic_keys(obj)).unwrap_or_default();
            names.extend(expandos);
            return Ok(names);
        }
        if zun_gc::with_current_heap(|heap| {
            heap.is_dynamic_object(obj) && !heap.is_instance_bag(obj)
        }) {
            // A typed array lists its element indices before the expandos in
            // its table (§10.4.5.7).
            let elements = crate::typed_arrays::element_len(obj).unwrap_or(0);
            zun_gc::with_current_heap(|heap| heap.dynamic_keys(obj))
                .map(|keys| (0..elements).map(|i| i.to_string()).chain(keys).collect())
                .ok_or(RunError::BadToken)
        } else {
            let mut names: Vec<String> = self
                .object_own_entries(obj)?
                .into_iter()
                .map(|(name, _)| name)
                .collect();
            // A typed instance that took an expando keeps its declared fields;
            // the bag's non-enumerable keys follow them.
            let bag_keys = zun_gc::with_current_heap(|heap| {
                if heap.is_instance_bag(obj) {
                    heap.dynamic_keys(obj).unwrap_or_default()
                } else {
                    Vec::new()
                }
            });
            for key in bag_keys {
                if !names.contains(&key) {
                    names.push(key);
                }
            }
            for (name, _) in self.error_hidden_own(obj) {
                if !names.contains(&name) {
                    names.push(name);
                }
            }
            // `name` is assigned after construction, so it follows `message`.
            if let Some(position) = names.iter().position(|n| n == "name") {
                if self.error_assigned_name(obj).is_some() {
                    let name = names.remove(position);
                    names.push(name);
                }
            }
            Ok(names)
        }
    }

    /// Build a descriptor object `{ value, writable, enumerable, configurable }`
    /// or `{ get, set, enumerable, configurable }` for `obj[key]`, or `None` if
    /// there is no own property.
    /// Data descriptor of an own symbol-keyed property (`None` when absent).
    pub(crate) fn build_symbol_descriptor(
        &mut self,
        obj: zun_gc::Obj,
        symbol: zun_core::SymbolId,
    ) -> Option<zun_gc::Obj> {
        zun_gc::with_current_heap_mut(|heap| {
            let getter = heap.dynamic_symbol_getter(obj, symbol);
            let setter = heap.dynamic_symbol_setter(obj, symbol);
            if getter.is_some() || setter.is_some() {
                let out = heap.alloc_dynamic();
                match getter {
                    Some(getter) => {
                        heap.dynamic_set_function(out, "get", getter);
                    }
                    None => {
                        heap.dynamic_set(out, "get".to_owned(), zun_core::Any::void());
                    }
                };
                match setter {
                    Some(setter) => {
                        heap.dynamic_set_function(out, "set", setter);
                    }
                    None => {
                        heap.dynamic_set(out, "set".to_owned(), zun_core::Any::void());
                    }
                };
                let enumerable = heap.dynamic_is_symbol_enumerable(obj, symbol);
                let configurable = heap.dynamic_is_symbol_configurable(obj, symbol);
                heap.dynamic_set(
                    out,
                    "enumerable".to_owned(),
                    zun_core::Any::bool(enumerable),
                );
                heap.dynamic_set(
                    out,
                    "configurable".to_owned(),
                    zun_core::Any::bool(configurable),
                );
                return Some(out);
            }
            if let Some(function) = heap.dynamic_get_symbol_function(obj, symbol) {
                let out = heap.alloc_dynamic();
                heap.dynamic_set_function(out, "value", function);
                let writable = heap.dynamic_is_symbol_writable(obj, symbol);
                let enumerable = heap.dynamic_is_symbol_enumerable(obj, symbol);
                let configurable = heap.dynamic_is_symbol_configurable(obj, symbol);
                heap.dynamic_set(out, "writable".to_owned(), zun_core::Any::bool(writable));
                heap.dynamic_set(
                    out,
                    "enumerable".to_owned(),
                    zun_core::Any::bool(enumerable),
                );
                heap.dynamic_set(
                    out,
                    "configurable".to_owned(),
                    zun_core::Any::bool(configurable),
                );
                return Some(out);
            }
            let value = heap.dynamic_get_symbol(obj, symbol)?;
            let enumerable = heap.dynamic_is_symbol_enumerable(obj, symbol);
            let frozen = !heap.dynamic_can_set(obj, " __symbol_probe");
            let writable = heap.dynamic_is_symbol_writable(obj, symbol);
            let out = heap.alloc_dynamic();
            heap.dynamic_set(out, "value".to_owned(), value);
            heap.dynamic_set(out, "writable".to_owned(), zun_core::Any::bool(writable));
            heap.dynamic_set(
                out,
                "enumerable".to_owned(),
                zun_core::Any::bool(enumerable),
            );
            let configurable = !frozen && heap.dynamic_is_symbol_configurable(obj, symbol);
            heap.dynamic_set(
                out,
                "configurable".to_owned(),
                zun_core::Any::bool(configurable),
            );
            Some(out)
        })
    }

    pub(crate) fn build_descriptor(
        &mut self,
        obj: zun_gc::Obj,
        key: &str,
    ) -> Result<Option<zun_gc::Obj>, RunError> {
        // A typed array's elements live in its buffer, never in a property
        // table (§10.4.5.1). Answered first: a view that gained an expando is a
        // dynamic object, and the table lookup below would not find them.
        if crate::typed_arrays::element_of(obj).is_some() {
            if let Some(n) = crate::typed_dyn::typed_numeric_key(&Value::Str(key.into())) {
                let len = crate::typed_arrays::element_len(obj).unwrap_or(0);
                let in_range = n.fract() == 0.0
                    && n >= 0.0
                    && n < len as f64
                    && !(n == 0.0 && n.is_sign_negative());
                if !in_range {
                    return Ok(None);
                }
                let element = self.view_read(obj, n as usize);
                let out = zun_gc::with_current_heap_mut(|heap| {
                    let value = element.box_any(heap).unwrap_or_else(zun_core::Any::void);
                    let out = heap.alloc_dynamic();
                    heap.dynamic_set(out, "value".to_owned(), value);
                    for flag in ["writable", "enumerable", "configurable"] {
                        heap.dynamic_set(out, flag.to_owned(), zun_core::Any::bool(true));
                    }
                    out
                });
                return Ok(Some(out));
            }
        }
        // Arrays: indexed elements and the `length` data property.
        if let Some((len, length_writable)) = zun_gc::with_current_heap(|heap| {
            heap.array_len(obj)
                .map(|len| (len, heap.array_length_is_writable(obj)))
        }) {
            let entry = if key == "length" {
                Some((zun_core::Any::int(len as i64), length_writable, false, false))
            } else {
                match key.parse::<usize>() {
                    Ok(index) if index < len => {
                        zun_gc::with_current_heap(|heap| {
                            let bits = heap.array_element_attributes(obj, index);
                            heap.array_get(obj, index)
                                .filter(|value| !value.is_hole())
                                .map(|value| {
                                    (
                                        value,
                                        bits & zun_core::ELEMENT_READ_ONLY == 0,
                                        bits & zun_core::ELEMENT_HIDDEN == 0,
                                        bits & zun_core::ELEMENT_PINNED == 0,
                                    )
                                })
                        })
                    }
                    _ => None,
                }
            };
            // A non-index expando on an array (e.g. a template object's `raw`)
            // reports through the dynamic-property path below.
            let expando = entry.is_none()
                && key.parse::<usize>().is_err()
                && zun_gc::with_current_heap(|heap| heap.dynamic_descriptor(obj, key).is_some());
            if !expando {
                let Some((value, writable, enumerable, configurable)) = entry else {
                    return Ok(None);
                };
                let out = zun_gc::with_current_heap_mut(|heap| {
                    let out = heap.alloc_dynamic();
                    heap.dynamic_set(out, "value".to_owned(), value);
                    heap.dynamic_set(out, "writable".to_owned(), zun_core::Any::bool(writable));
                    heap.dynamic_set(
                        out,
                        "enumerable".to_owned(),
                        zun_core::Any::bool(enumerable),
                    );
                    heap.dynamic_set(
                        out,
                        "configurable".to_owned(),
                        zun_core::Any::bool(configurable),
                    );
                    out
                });
                return Ok(Some(out));
            }
        }
        let is_dynamic = zun_gc::with_current_heap(|heap| heap.is_dynamic_object(obj));
        // A typed instance with an expando bag is a dynamic object too, but a declared
        // field lives in its fixed layout: only a key present in the bag is read there.
        let in_dynamic_storage = (is_dynamic
            || zun_gc::with_current_heap(|heap| heap.array_len(obj).is_some()))
            && (!zun_gc::with_current_heap(|heap| heap.is_instance_bag(obj))
                || zun_gc::with_current_heap(|heap| heap.dynamic_descriptor(obj, key).is_some()));
        if in_dynamic_storage {
            let Some(descriptor) =
                zun_gc::with_current_heap(|heap| heap.dynamic_descriptor(obj, key))
            else {
                return Ok(None);
            };
            let out = zun_gc::with_current_heap_mut(|heap| heap.alloc_dynamic());
            let set_bool = |name: &str, flag: bool| {
                zun_gc::with_current_heap_mut(|heap| {
                    heap.dynamic_set(out, name.to_owned(), zun_core::Any::bool(flag));
                });
            };
            match descriptor {
                zun_core::PropertyDescriptor::Data {
                    value,
                    writable,
                    enumerable,
                    configurable,
                } => {
                    zun_gc::with_current_heap_mut(|heap| {
                        // A function-slot property reports its function as the value.
                        match heap.dynamic_get_function(obj, key) {
                            Some(handle) => {
                                heap.dynamic_set_function(out, "value", handle);
                            }
                            None => {
                                heap.dynamic_set(out, "value".to_owned(), value);
                            }
                        }
                    });
                    set_bool("writable", writable);
                    set_bool("enumerable", enumerable);
                    set_bool("configurable", configurable);
                }
                zun_core::PropertyDescriptor::Accessor {
                    get,
                    set,
                    enumerable,
                    configurable,
                } => {
                    zun_gc::with_current_heap_mut(|heap| {
                        if let Some(handle) = get {
                            heap.dynamic_set_function(out, "get", handle);
                        } else {
                            heap.dynamic_set(out, "get".to_owned(), zun_core::Any::void());
                        }
                        if let Some(handle) = set {
                            heap.dynamic_set_function(out, "set", handle);
                        } else {
                            heap.dynamic_set(out, "set".to_owned(), zun_core::Any::void());
                        }
                    });
                    set_bool("enumerable", enumerable);
                    set_bool("configurable", configurable);
                }
            }
            Ok(Some(out))
        } else {
            // Typed object: a declared field is an enumerable data property
            // whose attributes follow the integrity level of the instance.
            let entries = self.object_own_entries(obj)?;
            let assigned_name = key == "name" && self.error_assigned_name(obj).is_some();
            let (value, enumerable) = match entries.into_iter().find(|(name, _)| name == key) {
                Some((_, value)) => (value, true),
                None => match self
                    .error_hidden_own(obj)
                    .into_iter()
                    .find(|(name, _)| name == key)
                {
                    Some((_, value)) => (value, false),
                    None => return Ok(None),
                },
            };
            // An `Error`'s hidden own properties (the non-enumerable ones) stay
            // writable and configurable.
            let writable = !enumerable
                || zun_gc::with_current_heap(|heap| heap.dynamic_can_set_declared(obj, key));
            // `configurable` answers as `delete` does.
            let configurable = !enumerable || assigned_name || self.member_can_delete(obj, key);
            let boxed = zun_gc::with_current_heap_mut(|heap| value.box_any(heap))
                .unwrap_or_else(zun_core::Any::null);
            let out = zun_gc::with_current_heap_mut(|heap| heap.alloc_dynamic());
            zun_gc::with_current_heap_mut(|heap| {
                heap.dynamic_set(out, "value".to_owned(), boxed);
                heap.dynamic_set(out, "writable".to_owned(), zun_core::Any::bool(writable));
                heap.dynamic_set(
                    out,
                    "enumerable".to_owned(),
                    zun_core::Any::bool(enumerable),
                );
                heap.dynamic_set(
                    out,
                    "configurable".to_owned(),
                    zun_core::Any::bool(configurable),
                );
            });
            Ok(Some(out))
        }
    }

    /// The own enumerable *symbol* keys of a proxy and their values, through
    /// its internal methods: `[[OwnPropertyKeys]]` offers them,
    /// `[[GetOwnProperty]]` decides enumerability, `[[Get]]` reads them.
    /// `None` when `obj` is not a proxy.
    ///
    /// `Object.assign` and object spread read a source's symbol store
    /// directly, which for a proxy is empty, so a symbol key the trap offered
    /// was dropped from the copy.
    pub(crate) fn proxy_own_symbol_entries(
        &mut self,
        obj: zun_gc::Obj,
    ) -> Result<Option<Vec<(zun_core::SymbolId, Value)>>, RunError> {
        if !Self::is_proxy(obj) {
            return Ok(None);
        }
        let keys = self.proxy_own_property_keys(obj)?;
        let mut out: Vec<(zun_core::SymbolId, Value)> = Vec::new();
        for key in keys {
            let crate::property_ops::PropKey::Sym(symbol) = key else {
                continue;
            };
            let key = crate::property_ops::PropKey::Sym(symbol);
            let Some(descriptor) = self.proxy_get_own_property(obj, &key)? else {
                continue;
            };
            if crate::property_ops::Desc::parse(descriptor).enumerable != Some(true) {
                continue;
            }
            // The descriptor says the key is there, so it is copied even when
            // the read finds nothing: a trapless `get` reads the target, which
            // need not hold a key the `ownKeys` trap invented.
            let value = self.proxy_get(obj, &key, Value::Object(obj))?;
            out.push((symbol, value));
        }
        Ok(Some(out))
    }

    /// The own enumerable string keys of a proxy, and optionally their values,
    /// resolved the way `EnumerableOwnPropertyNames` (§7.3.23) does:
    /// `[[OwnPropertyKeys]]` supplies the candidate keys and
    /// `[[GetOwnProperty]]` decides which of them are enumerable. `None` for
    /// an object that is not a proxy.
    ///
    /// Without this, a proxy reported no own keys at all: `Object.keys`,
    /// `Object.values`, `Object.entries` and `JSON.stringify` all read the
    /// proxy object's own (empty) property table.
    pub(crate) fn proxy_own_entries(
        &mut self,
        proxy: zun_gc::Obj,
        read_values: bool,
    ) -> Result<Option<Vec<(String, Value)>>, RunError> {
        if !Self::is_proxy(proxy) {
            return Ok(None);
        }
        let keys = self.proxy_own_property_keys(proxy)?;
        let mut out: Vec<(String, Value)> = Vec::with_capacity(keys.len());
        for key in keys {
            let crate::property_ops::PropKey::Str(name) = &key else {
                continue;
            };
            let name = name.clone();
            // An absent `enumerable` field completes to `false`, and a trap
            // that answers `undefined` reports no such property.
            let Some(descriptor) = self.proxy_get_own_property(proxy, &key)? else {
                continue;
            };
            if crate::property_ops::Desc::parse(descriptor).enumerable != Some(true) {
                continue;
            }
            let value = if read_values {
                self.proxy_get(proxy, &key, Value::Object(proxy))?
            } else {
                Value::Void
            };
            out.push((name, value));
        }
        Ok(Some(out))
    }

    /// The `TypeError` every operation on a revoked proxy throws.
    pub(crate) fn revoked_proxy_error(&mut self, op: &str) -> RunError {
        let message = format!("Cannot perform '{op}' on a proxy that has been revoked");
        match self.new_error_object("TypeError", &message) {
            Some(object) => RunError::Thrown(Value::Object(object)),
            None => RunError::Native(format!("TypeError: {message}")),
        }
    }
}
