//! Metadata lookup helpers used by interpreter execution.

use super::operands::operand_strref;
use super::value::Value;
use super::{Interp, RunError};
use zun_il::Operand;

impl<'a> Interp<'a> {
    pub(crate) fn type_field_range(
        &self,
        token: zun_metadata::Token,
    ) -> Result<(u32, usize), RunError> {
        let ty = self
            .module
            .tables
            .type_defs
            .get(token.rid() as usize - 1)
            .ok_or(RunError::BadToken)?;
        Ok((ty.field_start, (ty.field_end - ty.field_start) as usize))
    }

    pub(crate) fn field_kind_at(&self, field_rid: u32) -> Result<u8, RunError> {
        self.module
            .tables
            .field_defs
            .get(field_rid as usize - 1)
            .map(|field| field.kind)
            .ok_or(RunError::BadToken)
    }

    pub(crate) fn static_field_key(
        &self,
        token: zun_metadata::Token,
    ) -> Result<(u32, u32), RunError> {
        if token.table() != Some(zun_metadata::TableKind::FieldDef) || token.rid() == 0 {
            return Err(RunError::BadToken);
        }
        let field = self
            .module
            .tables
            .field_defs
            .get(token.rid() as usize - 1)
            .ok_or(RunError::BadToken)?;
        if !field.is_static {
            return Err(RunError::BadToken);
        }
        let owner = self
            .module
            .tables
            .type_defs
            .iter()
            .enumerate()
            .find(|(_, ty)| ty.field_start <= token.rid() && token.rid() < ty.field_end)
            .map(|(index, _)| index as u32 + 1)
            .ok_or(RunError::BadToken)?;
        Ok((owner, token.rid()))
    }

    /// The declared value-type code of a static field, used to restore the exact
    /// numeric width when loading it back from the width-erasing `Any` store.
    pub(crate) fn static_field_kind(&self, token: zun_metadata::Token) -> Result<u8, RunError> {
        if token.table() != Some(zun_metadata::TableKind::FieldDef) || token.rid() == 0 {
            return Err(RunError::BadToken);
        }
        self.module
            .tables
            .field_defs
            .get(token.rid() as usize - 1)
            .map(|field| field.kind)
            .ok_or(RunError::BadToken)
    }

    /// How many leading parameters of `rid` the program did not write: a
    /// closure's environment and the receiver slot. `arguments` counts neither.
    pub(crate) fn hidden_param_count(&self, rid: u32) -> usize {
        let Some(method) = self
            .module
            .tables
            .method_defs
            .get((rid as usize).wrapping_sub(1))
        else {
            return 0;
        };
        let name = self.module.strings.get(method.name);
        usize::from(name.starts_with("<closure"))
            + usize::from(self.method_declares_this(rid) || self.method_rid_is_instance_method(rid))
    }

    /// Arguments for a dynamic call of method `rid`: when the method ends in a
    /// rest parameter (its signature blob is the rest marker), the trailing
    /// arguments are packed into the array the callee expects; omitted fixed
    /// parameters carry the null sentinel its default prologue consumes.
    pub(crate) fn pack_rest_call_args(&self, rid: u32, mut args: Vec<Value>) -> Vec<Value> {
        let Some(method) = self
            .module
            .tables
            .method_defs
            .get((rid as usize).wrapping_sub(1))
        else {
            return args;
        };
        if !zun_il::MethodSig::is_rest(&self.module.blobs, method.signature) {
            return args;
        }
        let Some(body) = zun_module::read_body(&self.module.code, method.body_offset).ok() else {
            return args;
        };
        // Announce the real count before packing: `arguments.length` is the
        // number of arguments the caller passed, and after the pack the callee
        // sees one array. Without this every dynamic call, `apply` and spread
        // of a function that reads `arguments` reported 1.
        let passed = args.len().saturating_sub(self.hidden_param_count(rid));
        crate::unwind::CALL_ARGC_MARK.with(|mark| mark.set(Some(passed)));
        let fixed = (body.param_count as usize).saturating_sub(1);
        while args.len() < fixed {
            // An omitted dynamic parameter reads as `undefined`; a typed one
            // keeps the `null` sentinel its default-value prologue tests for.
            let kind = body.local_kinds.get(args.len()).copied().unwrap_or(255);
            args.push(match zun_il::JitKind::from_byte(kind) {
                zun_il::JitKind::Other => Value::Void,
                _ => Value::Null,
            });
        }
        let rest = args.split_off(fixed);
        let array = zun_gc::with_current_heap_mut(|heap| {
            let array = heap.alloc_array(rest.len());
            for (index, value) in rest.iter().enumerate() {
                if let Some(any) = value.box_any_cell(heap) {
                    let _ = heap.array_set(array, index, any);
                }
            }
            array
        });
        args.push(Value::Object(array));
        args
    }

    /// The RID of the module-level function `name` (a prelude helper such as
    /// `__zunSetOpSet`), or `None` when the module does not carry it. Resolved
    /// through a lazily built name index (first declaration wins), so repeated
    /// helper lookups do not rescan the whole method table.
    pub(crate) fn free_function_rid(&self, name: &str) -> Option<u32> {
        self.function_rid_by_name
            .get_or_init(|| {
                let mut map = std::collections::HashMap::new();
                for (index, method) in self.module.tables.method_defs.iter().enumerate() {
                    map.entry(self.module.strings.get(method.name).to_string())
                        .or_insert(index as u32 + 1);
                }
                map
            })
            .get(name)
            .copied()
    }

    /// The RID of the TypeDef named `name` (first declaration wins), via a
    /// lazily built name index, so dynamic class resolution is O(1).
    pub(crate) fn type_rid_of(&self, name: &str) -> Option<u32> {
        self.type_rid_by_name
            .get_or_init(|| {
                let mut map = std::collections::HashMap::new();
                // The runtime asks for its own classes. The prelude's follow
                // the program's, which may have one of the same name: last wins.
                for (index, ty) in self.module.tables.type_defs.iter().enumerate() {
                    map.insert(self.module.strings.get(ty.name).to_string(), index as u32 + 1);
                }
                map
            })
            .get(name)
            .copied()
    }

    /// Whether `method_rid` is an *instance* method owned by some class, as
    /// opposed to a free function, a closure or a class static.
    ///
    /// A class instance method takes its receiver as a hidden first argument, so
    /// `Class.prototype.m.call(obj, x)` has to pass `obj` along. A free function
    /// does not, and handing it the receiver shifts every real argument one
    /// place — which is what a `virtual_slot` test did here, because a free
    /// function can own a virtual slot too.
    pub(crate) fn method_rid_is_instance_method(&self, method_rid: u32) -> bool {
        let owned_by_a_class = self
            .module
            .tables
            .type_defs
            .iter()
            .any(|def| (def.method_start..def.method_end).contains(&method_rid));
        owned_by_a_class
            && self
                .module
                .tables
                .method_defs
                .get((method_rid as usize).wrapping_sub(1))
                .is_some_and(|method| {
                    // A closure declared inside a class body falls in the
                    // class's method range but is not an instance method, so
                    // it takes no receiver. Callers used to apply this guard
                    // themselves; it belongs here, which is also where the
                    // upstream twin of this helper (`is_class_instance_method`,
                    // deleted in the merge that unified them) kept it.
                    !method.is_static && !self.module.strings.get(method.name).starts_with('<')
                })
    }

    /// The method RID implementing `name` on a typed instance (most-derived
    /// override), or `None` when the object is not a typed instance or has no
    /// such method.
    pub(crate) fn instance_method_rid(&self, object: zun_gc::Obj, name: &str) -> Option<u32> {
        if !self.type_rid_describes_object(object) {
            return None;
        }
        self.instance_method_map(object.typedef_rid())?
            .get(name)
            .copied()
    }

    /// Lazily built `method name -> implementation rid` index for a type's
    /// vtable (first vtable entry for a name wins, matching the previous
    /// `.find`), so repeated dynamic method lookups are O(1).
    fn instance_method_map(
        &self,
        type_rid: u32,
    ) -> Option<std::rc::Rc<std::collections::HashMap<String, u32>>> {
        if type_rid == 0 {
            return None;
        }
        if let Some(cached) = self.instance_method_index.borrow().get(&type_rid) {
            return Some(cached.clone());
        }
        let descriptor = self.types.get(type_rid)?;
        let mut map = std::collections::HashMap::new();
        for &rid in &descriptor.vtable {
            if rid == 0 {
                continue;
            }
            if let Some(method) = self.module.tables.method_defs.get(rid as usize - 1) {
                map.entry(self.module.strings.get(method.name).to_string())
                    .or_insert(rid);
            }
        }
        let rc = std::rc::Rc::new(map);
        self.instance_method_index
            .borrow_mut()
            .insert(type_rid, rc.clone());
        Some(rc)
    }

    /// Lazily built `field name -> layout` index for a type's own non-static
    /// instance fields (first occurrence wins), so dynamic field access is O(1).
    pub(crate) fn instance_field_map(
        &self,
        type_rid: u32,
    ) -> Option<std::rc::Rc<std::collections::HashMap<String, zun_types::FieldLayout>>> {
        if type_rid == 0 {
            return None;
        }
        if let Some(cached) = self.instance_field_index.borrow().get(&type_rid) {
            return Some(cached.clone());
        }
        let type_def = self.module.tables.type_defs.get(type_rid as usize - 1)?;
        let (start, end) = (type_def.field_start, type_def.field_end);
        let mut map = std::collections::HashMap::new();
        for field_rid in start..end {
            let Some(field) = self.module.tables.field_defs.get(field_rid as usize - 1) else {
                continue;
            };
            if field.is_static {
                continue;
            }
            // A private never answers to its internal name. Source cannot
            // name a typed slot with a leading `#`, so `obj["#C##x"]` must
            // fall through to the expando path the way node treats an
            // ordinary property -- before this, it READ and WROTE the
            // private field (42 where node says undefined), while `in` and
            // every listing correctly denied it: works-and-does-not-list.
            if field.is_private || self.module.strings.get(field.name).starts_with('#') {
                continue;
            }
            let Some(layout) = self.types.get_field(field_rid) else {
                continue;
            };
            map.entry(self.module.strings.get(field.name).to_string())
                .or_insert(layout);
        }
        let rc = std::rc::Rc::new(map);
        self.instance_field_index
            .borrow_mut()
            .insert(type_rid, rc.clone());
        Some(rc)
    }

    /// Whether `object` really has the field slot a resolved layout names.
    ///
    /// A name-based lookup resolves the layout from `object.typedef_rid()`, and
    /// that rid is not proof of the layout (see
    /// [`Self::type_rid_describes_object`]), so the read or write is bounded by
    /// the object's own storage. Reading past it answered a neighbour's bytes as
    /// a string handle - with released memory poisoned, an out-of-bounds index
    /// into the string table - and writing past it corrupted the next object.
    pub(crate) fn object_has_slot(object: zun_gc::Obj, slot: usize) -> bool {
        zun_gc::with_current_heap(|heap| heap.field_count(object)).is_some_and(|count| slot < count)
    }

    /// Whether `object.typedef_rid()` can be trusted to name the `TypeDef` the
    /// object is an instance of.
    ///
    /// The core runtime type ids alias the `TypeDef` rid space: a promise is
    /// allocated as `CoreTypeId::Promise` (6) with no fields at all, so a
    /// name-based member lookup resolved whatever class is `TypeDef` 6 and
    /// bound its `get_name()` to the promise, which then read a field slot the
    /// promise does not own. A real instance is allocated with exactly its
    /// type's declared field count, so a core id whose count disagrees is an
    /// alias rather than an instance. Both conditions are required: a prelude
    /// class really living at a low rid still answers true.
    pub(crate) fn type_rid_describes_object(&self, object: zun_gc::Obj) -> bool {
        let rid = object.typedef_rid();
        if !object.has_typed_layout() {
            // Not a typed instance at all (a generator's identity object, say).
            return false;
        }
        if rid > u8::MAX as u32 {
            return true;
        }
        let Some(core) = zun_core::CoreTypeId::new(rid as u8) else {
            return true;
        };
        // The core type ids share their numbering with the TypeDef rids, so a
        // promise (`CoreTypeId::Promise`, 6) reads as the module's sixth class
        // and a BigInt as its seventh. The heap settles it: an object carrying
        // the core kind's native state is that core object and no class
        // instance. The field-count comparison below cannot tell them apart
        // when the class declares no fields, so every promise in a program
        // with six or more classes inherited the sixth class's prototype --
        // which is how `p.then` came back `undefined` in a large program and a
        // function in a small one.
        let native = zun_gc::with_current_heap(|heap| match core {
            zun_core::CoreTypeId::Promise => heap.promise_state(object).is_some(),
            zun_core::CoreTypeId::BigInt => heap.bigint_value(object).is_some(),
            zun_core::CoreTypeId::Array => heap.array_len(object).is_some(),
            _ => false,
        });
        if native {
            return false;
        }
        let token = zun_metadata::Token::new(zun_metadata::TableKind::TypeDef, rid);
        let Ok((_, declared)) = self.type_field_range(token) else {
            return false;
        };
        zun_gc::with_current_heap(|heap| heap.field_count(object)) == Some(declared)
    }

    /// What a script put on the prototype chain of a typed instance in place of
    /// the method `name` its class declares.
    pub(crate) fn replaced_method(&self, object: zun_gc::Obj, name: &str) -> Option<Value> {
        if self.replaced_methods.is_empty() || !self.replaced_methods.contains(name) {
            return None;
        }
        let declared = self.instance_method_rid(object, name);
        let mut holder = self.instance_class_prototype(object)?;
        for _ in 0..256 {
            let found = zun_gc::with_current_heap(|heap| {
                heap.dynamic_get_function(holder, name).map(Value::Function).or_else(|| {
                    heap.dynamic_get(holder, name).and_then(|any| Value::unbox_any(any, heap))
                })
            });
            if let Some(found) = found {
                let own = crate::collections::callback_handle(&found)
                    .is_some_and(|handle| Some(handle.method_rid()) == declared);
                return (!own).then_some(found);
            }
            holder = zun_gc::with_current_heap(|heap| heap.dynamic_prototype(holder))
                .and_then(|link| link.as_object())
                .map(|address| unsafe { zun_gc::Obj::from_addr(address as *mut u64) })?;
        }
        None
    }

    /// Read member `name` of a typed class instance reached through `any`: an
    /// instance field, else a `get_<name>` accessor. `Ok(None)` when the object
    /// is not a typed instance or has no such member.
    pub(crate) fn instance_member_get(
        &mut self,
        object: zun_gc::Obj,
        name: &str,
    ) -> Result<Option<Value>, RunError> {
        let type_rid = object.typedef_rid();
        if !object.has_typed_layout() || !self.type_rid_describes_object(object) {
            return Ok(None);
        }
        if let Some(layout) = self
            .instance_field_map(type_rid)
            .and_then(|map| map.get(name).copied())
            .filter(|layout| Self::object_has_slot(object, layout.slot))
        {
            // By name, so a store the slot could not represent answers with the
            // value JS wrote (`null`), not with the coercion the slot keeps.
            let value = zun_gc::with_current_heap(|heap| {
                crate::value::load_field_by_name(layout.kind, object, layout.slot, heap)
            });
            if Self::is_deleted_field(object, name, layout.kind, &value) {
                return Ok(None);
            }
            // An error made without a message owns none: the empty field stands
            // for `Error.prototype.message`, which `get message()` overrides.
            let unowned = name == "message"
                && matches!(&value, Value::Str(text) if text.is_empty())
                && self.instance_method_rid(object, "get_message").is_some()
                && !matches!(
                    self.instance_member_get(object, "hasMessage"),
                    Ok(Some(Value::Bool(true)))
                );
            if !unowned {
                return Ok(Some(value));
            }
        }
        let getter = format!("get_{name}");
        if let Some(rid) = self.instance_method_rid(object, &getter) {
            if zun_gc::with_current_heap(|heap| heap.field_is_deleted(object, name)) {
                return Ok(None);
            }
            if self.inherited_member_detached(type_rid, rid) {
                return Ok(None);
            }
            return self.call(rid, vec![Value::Object(object)], None).map(Some);
        }
        Ok(None)
    }

    /// Whether method `method_rid`, declared by an ancestor of class
    /// `type_rid`, is no longer inherited because the class's prototype chain
    /// was relinked away from that ancestor
    /// (`Object.setPrototypeOf(Broken.prototype, Object.prototype)`).
    ///
    /// Typed dispatch resolves inherited members from metadata, which cannot
    /// see such a relink; `instanceof` already honoured it while an inherited
    /// getter kept answering. Free until the first `setPrototypeOf` in the
    /// program: the walk only runs once the flag is set.
    pub(crate) fn inherited_member_detached(&self, type_rid: u32, method_rid: u32) -> bool {
        if !PROTOTYPE_RELINKED.load(std::sync::atomic::Ordering::Relaxed) {
            return false;
        }
        let owner = self
            .module
            .tables
            .type_defs
            .iter()
            .position(|def| (def.method_start..def.method_end).contains(&method_rid))
            .map(|index| index as u32 + 1);
        let Some(owner) = owner.filter(|owner| *owner != type_rid) else {
            return false;
        };
        let target = self.class_prototype_object(owner);
        let mut current = self.class_prototype_object(type_rid);
        for _ in 0..64 {
            if current.addr() == target.addr() {
                return false;
            }
            let next = zun_gc::with_current_heap(|heap| {
                heap.dynamic_prototype(current)
                    .and_then(|any| any.as_object())
                    .map(|address| unsafe { zun_gc::Obj::from_addr(address as *mut u64) })
            });
            match next {
                Some(next) => current = next,
                None => return true,
            }
        }
        true
    }

    pub(crate) fn dynamic_name(&self, operand: &Operand) -> Result<&str, RunError> {
        let index = operand_strref(operand);
        Ok(self.module.strings.get(zun_metadata::StringIndex(index)))
    }
}

/// What a dynamic member store found when it reached a typed class instance.
#[derive(Clone, Debug)]
pub(crate) enum MemberStore {
    /// A declared field took the value.
    Stored,
    /// The instance declares no field of that name. The caller goes on to a
    /// declared setter and finally an expando.
    ///
    /// A *declared* field never answers this any more: a slot with no encoding
    /// for `null`/`undefined` ([`crate::value::SlotFit::NoRepresentation`])
    /// used to, and the expando that followed shadowed the slot for every
    /// by-name read and was never invalidated.
    Unhandled,
    /// A declared field refused the value because it is not of the field's
    /// type: a `TypeError`, carrying its message.
    Refused(String),
}

impl MemberStore {
    /// Whether a declared field took the value.
    pub(crate) fn stored(&self) -> bool {
        matches!(self, MemberStore::Stored)
    }
}

impl Interp<'_> {
    /// Assign member `name` of a typed class instance reached through `any`
    /// when it names a declared instance field (searching base classes too).
    pub(crate) fn instance_member_set(
        &mut self,
        object: zun_gc::Obj,
        name: &str,
        value: &Value,
    ) -> MemberStore {
        if !self.type_rid_describes_object(object) {
            return MemberStore::Unhandled;
        }
        let mut current = object.typedef_rid();
        for _ in 0..64 {
            if current == 0 {
                return MemberStore::Unhandled;
            }
            let Some(type_def) = self.module.tables.type_defs.get(current as usize - 1) else {
                return MemberStore::Unhandled;
            };
            let base = type_def.base;
            if let Some(layout) = self
                .instance_field_map(current)
                .and_then(|map| map.get(name).copied())
                .filter(|layout| Self::object_has_slot(object, layout.slot))
            {
                let (slot, kind) = (layout.slot, layout.kind);
                let value = match value {
                    Value::Any(any) => {
                        zun_gc::with_current_heap(|heap| Value::unbox_any(*any, heap))
                            .unwrap_or(Value::Void)
                    }
                    other => other.clone(),
                };
                // A string-typed slot cannot hold another value: coerce with
                // ECMAScript ToString, which may run a `toString` method and so
                // cannot happen inside `value::store_field`.
                //
                // `null`/`undefined` are deliberately **not** coerced here: they
                // are what `SlotFit::NoRepresentation` is for, and going that way
                // records the foreign value beside the slot so a by-name read
                // answers `null` as node does. (`undefined` used to become the
                // empty string here, which matched node on neither reading.)
                let value = if kind == crate::value::FIELD_STRING
                    && !matches!(value, Value::Str(_) | Value::Null | Value::Void)
                {
                    match self.dyn_to_string(&value) {
                        Ok(text) => Value::Str(text.as_str().into()),
                        Err(_) => Value::Str("".into()),
                    }
                } else {
                    value
                };
                // A value the slot refuses outright is a `TypeError`, the same
                // answer the typed `stfld` gives for it. Everything else the
                // slot takes -- including `null`/`undefined`, which it stores as
                // the kind's own coercion with the foreign value recorded beside
                // it -- is a store, so this route no longer hands the write to
                // an expando. That expando listed the field twice in
                // `Object.keys` and survived every later typed store
                // (`docs/refactor-findings.md`).
                if zun_gc::with_current_heap(|heap| crate::value::slot_refuses(kind, &value, heap)) {
                    return MemberStore::Refused(crate::proto_methods::slot_refusal_message(
                        name, &value,
                    ));
                }
                let stored = zun_gc::with_current_heap_mut(|heap| {
                    crate::value::store_field(kind, object, slot, &value, heap)
                });
                debug_assert!(stored, "a value the slot does not refuse is stored");
                zun_gc::with_current_heap_mut(|heap| heap.restore_field(object, name));
                return MemberStore::Stored;
            }
            if base.is_null() || base.table() != Some(zun_metadata::TableKind::TypeDef) {
                return MemberStore::Unhandled;
            }
            current = base.rid();
        }
        MemberStore::Unhandled
    }
}

impl Interp<'_> {
    /// Whether a script deleted the declared field `name`, whose slot holds
    /// `value`. Code that knows the class stores into a dynamic slot and
    /// leaves the note, so a value there says the field is back.
    pub(crate) fn is_deleted_field(object: zun_gc::Obj, name: &str, kind: u8, value: &Value) -> bool {
        (kind != crate::value::FIELD_ANY || matches!(value, Value::Void))
            && zun_gc::with_current_heap(|heap| heap.field_is_deleted(object, name))
    }

    /// Whether `delete object.name` may remove the property: not a fixed one,
    /// and not a declared field of a sealed instance.
    pub(crate) fn member_can_delete(&self, object: zun_gc::Obj, name: &str) -> bool {
        zun_gc::with_current_heap(|heap| heap.dynamic_can_delete(object, name))
            && !(zun_gc::with_current_heap(|heap| heap.dynamic_is_sealed(object))
                && self.instance_declared_member(object, name) == Some(true))
    }

    /// `delete instance.name` for a declared field, or the `stack` of an error;
    /// whether it was one.
    pub(crate) fn delete_declared_member(
        &mut self,
        object: zun_gc::Obj,
        name: &str,
    ) -> Result<bool, RunError> {
        let own_accessor = name == "stack" && self.is_error_instance(object);
        if self.instance_declared_member(object, name) != Some(true) && !own_accessor {
            return Ok(false);
        }
        zun_gc::root!(object = object);
        if own_accessor {
            self.instance_member_setter_call(object.get(), name, &Value::Void)?;
        } else {
            self.instance_member_set(object.get(), name, &Value::Void);
        }
        zun_gc::with_current_heap_mut(|heap| heap.delete_field(object.get(), name));
        Ok(true)
    }

    /// Whether the typed class instance `object` declares member `name`
    /// (searching base classes too): `Some(true)` for an instance field,
    /// `Some(false)` for a `set <name>` accessor, `None` when it declares
    /// neither or `object` is not a typed class instance.
    pub(crate) fn instance_declared_member(&self, object: zun_gc::Obj, name: &str) -> Option<bool> {
        let typed = zun_gc::with_current_heap(|heap| {
            (!heap.is_dynamic_object(object) || heap.is_instance_bag(object))
                && heap.array_len(object).is_none()
                && object.has_typed_layout()
        });
        // An own property (`Object.defineProperty(instance, ...)`) hides the
        // declaration.
        if !typed
            || !self.type_rid_describes_object(object)
            || zun_gc::with_current_heap(|heap| heap.dynamic_has_own(object, name))
        {
            return None;
        }
        let mut current = object.typedef_rid();
        for _ in 0..64 {
            if current == 0 {
                break;
            }
            let Some(type_def) = self.module.tables.type_defs.get(current as usize - 1) else {
                break;
            };
            let base = type_def.base;
            if self
                .instance_field_map(current)
                .and_then(|map| map.get(name).copied())
                .filter(|layout| Self::object_has_slot(object, layout.slot))
                .is_some()
            {
                return Some(true);
            }
            if base.is_null() || base.table() != Some(zun_metadata::TableKind::TypeDef) {
                break;
            }
            current = base.rid();
        }
        self.instance_method_rid(object, &format!("set_{name}"))
            .map(|_| false)
    }

    /// Why a plain assignment to the named property `name` of `object` is
    /// refused, as the `TypeError` message, or `None` when it may proceed. A
    /// declared field of a typed class instance stays writable until the
    /// instance is frozen and a declared setter always runs; every other name
    /// follows [`crate::integrity::named_store_refusal`].
    pub(crate) fn member_store_refusal(&self, object: zun_gc::Obj, name: &str) -> Option<String> {
        match self.instance_declared_member(object, name) {
            Some(true) => zun_gc::with_current_heap(|heap| heap.dynamic_is_frozen(object)).then(|| {
                format!(
                    "TypeError: Cannot assign to read only property '{name}' of object '#<Object>'"
                )
            }),
            Some(false) => self.getter_only_refusal(object, name),
            None => zun_gc::with_current_heap(|heap| {
                crate::integrity::named_store_refusal(heap, object, name)
            })
            .or_else(|| self.getter_only_refusal(object, name))
            .or_else(|| self.inherited_read_only_refusal(object, name)),
        }
    }

    /// §10.1.9.2 step 2.a: a non-writable data property inherited from the
    /// class prototype chain of a typed instance refuses the assignment. The
    /// nearest holder of the key decides.
    fn inherited_read_only_refusal(&self, object: zun_gc::Obj, name: &str) -> Option<String> {
        if zun_gc::with_current_heap(|heap| heap.dynamic_has_own(object, name)) {
            return None;
        }
        let mut current = self.instance_class_prototype(object)?;
        for _ in 0..256 {
            let next = zun_gc::with_current_heap(|heap| {
                match heap.dynamic_descriptor(current, name) {
                    Some(zun_core::PropertyDescriptor::Data { writable, .. }) => {
                        Err(!writable)
                    }
                    Some(_) => Err(false),
                    None => Ok(heap
                        .dynamic_prototype(current)
                        .and_then(|link| link.as_object())
                        .map(|address| unsafe { zun_gc::Obj::from_addr(address as *mut u64) })),
                }
            });
            match next {
                Ok(Some(next)) => current = next,
                Ok(None) | Err(false) => return None,
                Err(true) => return Some(crate::integrity::read_only_store_message(name)),
            }
        }
        None
    }

    /// Give the declared field `name` the value of the own property that hides
    /// it, since code that knows the class reads the field directly; `name` of
    /// an error is kept by the setter its prelude class declares.
    pub(crate) fn sync_declared_member(&mut self, object: zun_gc::Obj, name: &str, value: &Value) {
        if let MemberStore::Stored = self.instance_member_set(object, name, value) {
            return;
        }
        let setter = self.instance_method_rid(object, &format!("set_{name}"));
        if setter.is_some_and(|rid| !self.source_index().spans.contains_key(&rid)) {
            // The prelude's setter only stores; it has nothing to throw.
            let _ = self.instance_member_setter_call(object, name, value);
        }
    }

    /// The refusal of a write to an accessor the class of `object` declares
    /// with a getter and no setter.
    fn getter_only_refusal(&self, object: zun_gc::Obj, name: &str) -> Option<String> {
        if !object.has_typed_layout()
            || self.instance_method_rid(object, &format!("get_{name}")).is_none()
            || self.instance_method_rid(object, &format!("set_{name}")).is_some()
            || zun_gc::with_current_heap(|heap| heap.dynamic_has_own(object, name))
        {
            return None;
        }
        let class = self.json_class_name(object);
        Some(format!(
            "TypeError: Cannot set property {name} of #<{class}> which has only a getter"
        ))
    }

    /// Run the `set <name>` accessor a typed class instance declares (searching
    /// base classes too) with `value`, the way a dynamic write must: a declared
    /// accessor takes the assignment, never an expando shadowing it. `Ok(false)`
    /// when the instance declares no such setter.
    pub(crate) fn instance_member_setter_call(
        &mut self,
        object: zun_gc::Obj,
        name: &str,
        value: &Value,
    ) -> Result<bool, RunError> {
        let Some(rid) = self.instance_method_rid(object, &format!("set_{name}")) else {
            return Ok(false);
        };
        let value = match value {
            Value::Any(any) => zun_gc::with_current_heap(|heap| Value::unbox_any(*any, heap))
                .unwrap_or(Value::Void),
            other => other.clone(),
        };
        zun_gc::with_current_heap_mut(|heap| heap.restore_field(object, name));
        self.call(rid, vec![Value::Object(object), value], None)?;
        Ok(true)
    }
}

/// Set by the first store, definition or deletion of a symbol-keyed property on
/// the prototype of a class: until then the methods a class declares under
/// symbols are the ones its instances have.
static CLASS_SYMBOLS_CHANGED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

impl Interp<'_> {
    /// A script is changing a symbol-keyed property of `object`.
    pub(crate) fn note_symbol_replaced(object: zun_gc::Obj) {
        let of_class = zun_gc::with_current_heap(|heap| heap.dynamic_get(object, "constructor"))
            .is_some_and(|constructor| constructor.as_class_descriptor().is_some());
        if of_class {
            CLASS_SYMBOLS_CHANGED.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// The method the class of `object` supplies under `symbol`: what it or a
    /// base declares, or what a script has put on a prototype since.
    pub(crate) fn class_symbol_method(
        &self,
        object: zun_gc::Obj,
        symbol: zun_core::SymbolId,
    ) -> Option<zun_core::FunctionHandle> {
        let declared = self.class_symbol_methods.get(&(object.typedef_rid(), symbol.get()));
        if !CLASS_SYMBOLS_CHANGED.load(std::sync::atomic::Ordering::Relaxed) {
            return declared.copied();
        }
        let Some(mut holder) = self.instance_class_prototype(object) else {
            return declared.copied();
        };
        for _ in 0..256 {
            let (found, next) = zun_gc::with_current_heap(|heap| {
                let found = heap.dynamic_get_symbol_function(holder, symbol).or_else(|| {
                    let held = heap.dynamic_get_symbol(holder, symbol)?.as_object()?;
                    heap.boxed_function(unsafe { zun_gc::Obj::from_addr(held as *mut u64) })
                });
                (found, heap.dynamic_prototype(holder).and_then(|link| link.as_object()))
            });
            if found.is_some() {
                return found;
            }
            holder = unsafe { zun_gc::Obj::from_addr(next? as *mut u64) };
        }
        None
    }
}

/// Set by the first `Object.setPrototypeOf` / `Reflect.setPrototypeOf` of the
/// program; until then no class prototype chain can differ from the metadata.
pub(crate) static PROTOTYPE_RELINKED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
