//! Cold dynamic member opcode arms extracted from the Tier 0 dispatch loop.
//!
//! Each method mirrors exactly one `match instr.opcode` arm from
//! [`Interp::call_inner`]; it borrows the same live frame storage so the GC
//! still scans and relocates through the one set of raw pointers.

use super::*;
use crate::throw_native_arm;
use zun_il::Instruction;

impl Interp<'_> {
    #[inline(always)]
    pub(super) fn op_load_dynamic(
        &mut self,
        stack: &mut Vec<Value>,
        pc: &mut usize,
        body: &zun_module::MethodBody<'_>,
        instr: Instruction,
        next: usize,
        size: usize,
    ) -> Result<ArmFlow, RunError> {
        if crate::object_proto_mode(self.dynamic_name(&instr.operand)?).is_none() {
            return self.load_dynamic(stack, pc, body, instr, next, size);
        }
        // A method every object has: what no nearer holder answered comes from
        // `Object.prototype`.
        let name = self.dynamic_name(&instr.operand)?.to_owned();
        let inherited = self.inherited_member(stack.last(), &name);
        let resume = *pc;
        let flow = self.load_dynamic(stack, pc, body, instr, next, size)?;
        Self::answer_inherited(stack, inherited, *pc == resume);
        Ok(flow)
    }

    /// The `Object.prototype` method `receiver.name` reads when nothing nearer
    /// has one.
    fn inherited_member(&self, receiver: Option<&Value>, name: &str) -> Option<Value> {
        let receiver = crate::collections::unbox_arg(receiver?).ok()?;
        let receiver = zun_gc::with_current_heap(|heap| {
            crate::collections::unbox_function_box(receiver, heap)
        });
        self.inherits_object_method(&receiver, name)
            .then(|| self.object_proto_method_value(name))
            .flatten()
    }

    /// Replace an `undefined` the read just pushed by the inherited method.
    /// `completed` is false when a throw was routed to a handler instead.
    fn answer_inherited(stack: &mut [Value], inherited: Option<Value>, completed: bool) {
        let (Some(method), Some(top)) = (inherited, stack.last_mut()) else {
            return;
        };
        let missing = match top {
            Value::Void => true,
            Value::Any(any) => any.tag() == zun_core::AnyTag::Void,
            _ => false,
        };
        if missing && completed {
            *top = method;
        }
    }

    fn load_dynamic(
        &mut self,
        stack: &mut Vec<Value>,
        pc: &mut usize,
        body: &zun_module::MethodBody<'_>,
        instr: Instruction,
        next: usize,
        size: usize,
    ) -> Result<ArmFlow, RunError> {
        let name = self.dynamic_name(&instr.operand)?.to_owned();
        let popped = pop(stack)?;
        if name == "length" || name == "name" {
            let callee = match &popped {
                Value::Any(any) => zun_gc::with_current_heap(|heap| Value::unbox_any(*any, heap)),
                other => Some(other.clone()),
            };
            let callee = callee.map(|value| {
                zun_gc::with_current_heap(|heap| {
                    crate::collections::unbox_function_box(value, heap)
                })
            });
            if let Some(Value::Function(handle)) = callee {
                // A script-defined own `name` / `length` shadows the metadata.
                let bag = crate::function_expando_bag(handle);
                if let Some(own) =
                    zun_gc::with_current_heap(|heap| heap.dynamic_get(bag, &name))
                {
                    if let Some(value) =
                        zun_gc::with_current_heap(|heap| Value::unbox_any(own, heap))
                    {
                        push(stack, value);
                        return Ok(ArmFlow::Continue);
                    }
                }
                // A deleted `name` / `length` is inherited from
                // `Function.prototype`.
                if Self::function_meta_deleted(handle, &name) {
                    let inherited = self.function_prototype_member(&name).and_then(|member| {
                        match member {
                            Value::Any(any) => zun_gc::with_current_heap(|heap| {
                                Value::unbox_any(any, heap)
                            }),
                            other => Some(other),
                        }
                    });
                    push(stack, inherited.unwrap_or_else(|| {
                        if name == "name" {
                            Value::Str("".into())
                        } else {
                            Value::Float(0.0, zun_il::NumKind::F64)
                        }
                    }));
                    return Ok(ArmFlow::Continue);
                }
                if let Some(meta) = self.function_meta(handle, &name) {
                    push(stack, meta);
                    return Ok(ArmFlow::Continue);
                }
                // An anonymous closure has no name metadata: the same `""` / `0`
                // the compile-time fold used to answer for a dynamic function.
                if handle.builtin_method().is_none() && handle.generator_method().is_none() {
                    push(stack, if name == "name" {
                        Value::Str("".into())
                    } else {
                        Value::Float(0.0, zun_il::NumKind::F64)
                    });
                    return Ok(ArmFlow::Continue);
                }
            }
        }
        if name == "prototype" {
            let callee = match &popped {
                Value::Any(any) => zun_gc::with_current_heap(|heap| Value::unbox_any(*any, heap)),
                other => Some(other.clone()),
            };
            if let Some(Value::Function(handle)) = callee {
                self.ensure_function_prototype(handle);
            }
        }
        if let Some(Value::Function(handle)) = match &popped {
            Value::Any(any) => zun_gc::with_current_heap(|heap| Value::unbox_any(*any, heap)),
            other => Some(other.clone()),
        } {
            // A constant (`Number.EPSILON`) or a static method read as a value
            // (`Number.isInteger`). `Number`/`String`/`Boolean` arrive here as
            // the coercion function sema lowers them to, not as a class
            // descriptor, so the static tables are reached through that name.
            if let Some(member) = self.coerce_ctor_static_value(handle, &name) {
                push(stack, member);
                return Ok(ArmFlow::Continue);
            }
        }
        // A static a constructor function inherits from a class it was
        // chained to (`Object.setPrototypeOf(F, Class)`, as a run-time class
        // over a static base is): the read continues on the class value. A
        // function parent needs nothing here -- its property bag is already
        // the link the ordinary lookup follows.
        let function_handle = match &popped {
            Value::Function(handle) => Some(*handle),
            Value::Any(any) => {
                match zun_gc::with_current_heap(|heap| Value::unbox_any(*any, heap)) {
                    Some(Value::Function(handle)) => Some(handle),
                    _ => None,
                }
            }
            _ => None,
        };
        let popped = match function_handle
            .and_then(|handle| self.function_inherited_static(handle, &name))
        {
            Some(crate::collections::InheritedStatic::Class(class)) => Value::Any(class),
            _ => popped,
        };
        let function_receiver = Self::is_function_value(&popped);
        // A generator, async or async-generator function inherits its own
        // intrinsic prototype (%GeneratorFunction.prototype% and siblings)
        // rather than `Function.prototype`, so `constructor` and the brand
        // come from there. Answered before every other read: the function
        // paths below settle `constructor` from the realm.
        // `prototype` is excluded: a function's `prototype` is always its own
        // property, and `%GeneratorFunction.prototype%` has one of its own too
        // (§27.3.3.2), so consulting the intrinsic first would answer the
        // shared `%GeneratorPrototype%` for every generator function instead of
        // that function's own object.
        if function_receiver && name.as_str() != "prototype" {
            if let Some(found) = super::collections::callback_handle(&popped)
                .and_then(|handle| self.function_kind_ctor(handle))
                .map(|ctor_kind| self.function_kind_prototype(ctor_kind))
                .and_then(|proto| {
                    zun_gc::with_current_heap(|heap| {
                        heap.dynamic_get_function(proto, name.as_str())
                            .map(Value::Function)
                            .or_else(|| heap.dynamic_get(proto, name.as_str()).map(Value::Any))
                    })
                })
            {
                push(stack, found);
                return Ok(ArmFlow::Continue);
            }
        }
        let raw = expando_receiver(popped);
        // A dynamic receiver that unboxes to a primitive string or an
        // array exposes `.length` the same as the typed forms, so a
        // value read through `any` (e.g. a module global) keeps it.
        let concrete = match &raw {
            Value::Any(any) => zun_gc::with_current_heap(|heap| Value::unbox_any(*any, heap))
                .unwrap_or(Value::Void),
            other => other.clone(),
        };
        if matches!(concrete, Value::Void | Value::Null) {
            let kind = if matches!(concrete, Value::Null) {
                "null"
            } else {
                "undefined"
            };
            let message = format!("Cannot read properties of {kind} (reading '{name}')");
            match self.new_error_object("TypeError", &message) {
                Some(error) => {
                    let exception = Value::Object(error);
                    if self.route_exception(body, stack, pc, next - size, &exception) {
                        return Ok(ArmFlow::Continue);
                    }
                    return Err(RunError::Thrown(exception));
                }
                None => return Err(RunError::Native(format!("TypeError: {message}"))),
            }
        }
        // `instance.constructor` of a typed instance is a record standing for
        // the class, so a static read off it is a read off the class (§10.1.8
        // [[Get]] on the constructor). The record's own keys (`name`) stay.
        if let Value::Object(record) = &concrete {
            match self.constructor_record_static(*record, &name) {
                Ok(Some(value)) => {
                    push(stack, value);
                    return Ok(ArmFlow::Continue);
                }
                Ok(None) => {}
                Err(RunError::Thrown(exception)) => {
                    if self.route_exception(body, stack, pc, next - size, &exception) {
                        return Ok(ArmFlow::Continue);
                    }
                    return Err(RunError::Thrown(exception));
                }
                Err(error) => return Err(error),
            }
        }
        // A Proxy reached through `any`: reads go through its `get` trap.
        if let Value::Object(obj) = &concrete {
            if zun_gc::with_current_heap(|heap| heap.proxy_target(*obj).is_some()) {
                match self.proxy_dynamic_get(*obj, &name) {
                    Ok(result) => {
                        push(stack, result);
                        return Ok(ArmFlow::Continue);
                    }
                    Err(RunError::Thrown(exception)) => {
                        if self.route_exception(body, stack, pc, next - size, &exception) {
                            return Ok(ArmFlow::Continue);
                        }
                        return Err(RunError::Thrown(exception));
                    }
                    Err(error) => return Err(error),
                }
            }
        }
        // `gen.map` / `setIterator.toArray` ... read off a built-in iterator
        // are the shared `%Iterator.prototype%` helper method values.
        if let Some(index) = crate::collections::iterator_helpers::iter_helper_index(&name) {
            if let Value::Object(obj) = &concrete {
                if crate::collections::iterator_helpers::is_builtin_iterator_object(*obj) {
                    push(stack, Value::Function(zun_core::FunctionHandle::new_builtin_method(
                        crate::collections::iterator_helpers::BUILTIN_ITER_HELPER_BASE + index,
                    )));
                    return Ok(ArmFlow::Continue);
                }
            }
        }
        // `arguments.callee` and `f.caller` are poisoned accessors: in strict
        // code -- which every zun program is -- reading either throws. Neither
        // was modelled, so both read as `undefined`.
        let poisoned = (name == "callee"
            && matches!(&concrete, Value::Object(obj)
                if zun_gc::with_current_heap(|heap| heap.array_is_arguments(*obj))))
            || (name == "caller" && function_receiver);
        if poisoned {
            let message = "'caller', 'callee', and 'arguments' properties may not be accessed on strict mode functions or the arguments objects for calls to them";
            match self.new_error_object("TypeError", message) {
                Some(error) => {
                    let exception = Value::Object(error);
                    if self.route_exception(body, stack, pc, next - size, &exception) {
                        return Ok(ArmFlow::Continue);
                    }
                    return Err(RunError::Thrown(exception));
                }
                None => return Err(RunError::Native(format!("TypeError: {message}"))),
            }
        }
        // `gen.next` / `gen.return` / `gen.throw` read off a generator
        // object are callable method values.
        if matches!(name.as_str(), "next" | "return" | "throw") {
            if let Value::Object(obj) = &concrete {
                if zun_gc::with_current_heap(|heap| {
                    heap.generator_state(*obj).is_some()
                        || (name == "next" && heap.array_iterator_done(*obj).is_some())
                }) {
                    let kind = match name.as_str() {
                        "next" => 0,
                        "return" => 1,
                        _ => 2,
                    };
                    push(stack, Value::Function(
                        zun_core::FunctionHandle::new_generator_method(kind, obj.addr() as usize),
                    ));
                    return Ok(ArmFlow::Continue);
                }
            }
        }
        // `symbol.description` read through `any`.
        if name == "description" {
            if let Value::Any(any) = &concrete {
                if let Some(id) = any.as_symbol() {
                    // The accessor lives on `Symbol.prototype`; once a program
                    // deletes it there, a symbol no longer answers.
                    let present = self.builtin_prototype_by_name("Symbol").map_or(true, |proto| {
                        zun_gc::with_current_heap(|heap| {
                            heap.dynamic_accessor_getter(proto, "description").is_some()
                        })
                    });
                    let description = zun_gc::with_current_heap(|heap| {
                        heap.symbol_description(id).filter(|_| present).map(|text| text.to_string())
                    });
                    push(stack, match description {
                        Some(text) => Value::Str(text.into()),
                        None => Value::Void,
                    });
                    return Ok(ArmFlow::Continue);
                }
            }
        }
        // A method replaced on the class prototype (an own property wins, below).
        if let Value::Object(obj) = &concrete {
            if !self.replaced_methods.is_empty()
                && zun_gc::with_current_heap(|heap| !heap.dynamic_has_own(*obj, &name))
            {
                if let Some(found) = self.replaced_method(*obj, &name) {
                    push(stack, found);
                    return Ok(ArmFlow::Continue);
                }
            }
        }
        // BigInt / Symbol primitives name their wrapper class.
        if name == "constructor" {
            let is_bigint = matches!(&concrete, Value::Object(obj)
                            if zun_gc::with_current_heap(|heap| heap.bigint_value(*obj).is_some()));
            let is_symbol = matches!(&concrete, Value::Any(any) if any.as_symbol().is_some());
            let wrapper = if is_bigint {
                Some("BigInt")
            } else if is_symbol {
                Some("Symbol")
            } else {
                None
            };
            if let Some(class_name) = wrapper {
                let record = Self::builtin_constructor_record(class_name);
                push(stack, Value::Object(record));
                return Ok(ArmFlow::Continue);
            }
        }
        // A native-backed subclass instance (or a native with its own
        // `constructor`) answers from the value and its prototype chain.
        if name == "constructor" {
            if let Value::Object(obj) = &concrete {
                if let Some(found) = self.native_chain_constructor(*obj) {
                    push(stack, Value::Any(found));
                    return Ok(ArmFlow::Continue);
                }
            }
        }
        // `view.constructor` of a typed array / ArrayBuffer / DataView.
        if name == "constructor" {
            if let Value::Object(obj) = &concrete {
                let class_name = zun_gc::with_current_heap(|heap| {
                    if let Some(kind) = heap.typed_array_element(*obj) {
                        Some(kind.js_name())
                    } else if heap.buffer_len(*obj).is_some() {
                        Some("ArrayBuffer")
                    } else if heap.data_view_buffer(*obj).is_some() {
                        Some("DataView")
                    } else {
                        None
                    }
                });
                if let Some(class_name) = class_name {
                    let record = Self::builtin_constructor_record(class_name);
                    push(stack, Value::Object(record));
                    return Ok(ArmFlow::Continue);
                }
            }
        }
        // An ordinary object reads `constructor` like any other property:
        // its own, else through the prototype chain it was linked to (an
        // instance of a constructor function, or of a run-time class).
        if name == "constructor" {
            if let Value::Object(obj) = &concrete {
                match self.explicit_constructor(*obj) {
                    Ok(Some(found)) => {
                        push(stack, found);
                        return Ok(ArmFlow::Continue);
                    }
                    Ok(None) => {}
                    Err(RunError::Thrown(exception)) => {
                        if self.route_exception(body, stack, pc, next - size, &exception) {
                            return Ok(ArmFlow::Continue);
                        }
                        return Err(RunError::Thrown(exception));
                    }
                    Err(error) => return Err(error),
                }
            }
        }
        if name == "constructor" {
            if let Value::Object(obj) = &concrete {
                if let Some(found) = self.replaced_constructor(*obj) {
                    push(stack, found);
                    return Ok(ArmFlow::Continue);
                }
                // A function reaches here as its property bag, which has no
                // link to `Function.prototype` until something sets one.
                let record = if function_receiver {
                    Some(Self::builtin_constructor_record("Function"))
                } else {
                    self.constructor_record(*obj)
                };
                if let Some(record) = record {
                    push(stack, Value::Object(record));
                    return Ok(ArmFlow::Continue);
                }
            }
        }
        // `prim.constructor` is a record naming the wrapper class.
        if name == "constructor" {
            let wrapper = match &concrete {
                Value::Str(_) => Some("String"),
                Value::Bool(_) => Some("Boolean"),
                Value::Float(..) | Value::Int(..) => Some("Number"),
                Value::Any(any) if any.as_class_descriptor().is_some() => Some("Function"),
                _ => None,
            };
            if let Some(class_name) = wrapper {
                let record = Self::builtin_constructor_record(class_name);
                push(stack, Value::Object(record));
                return Ok(ArmFlow::Continue);
            }
        }
        // Typed array / ArrayBuffer / DataView properties.
        if let Value::Object(view) = &concrete {
            // The `DataView` geometry getters throw over a detached or
            // out-of-bounds buffer (§25.3.4) where a typed array answers 0.
            if matches!(&*name, "byteLength" | "byteOffset")
                && zun_gc::with_current_heap(|heap| heap.data_view_out_of_bounds(*view))
                    == Some(true)
            {
                let exception = self.view_error(
                    "TypeError",
                    "Cannot perform DataView access on a detached or out-of-bounds ArrayBuffer",
                );
                if let RunError::Thrown(value) = &exception {
                    if self.route_exception(body, stack, pc, next - size, value) {
                        return Ok(ArmFlow::Continue);
                    }
                }
                return Err(exception);
            }
            if let Some(found) = self.typed_view_get(*view, &name) {
                let boxed = zun_gc::with_current_heap_mut(|heap| found.box_any(heap));
                push(stack, match boxed {
                    Some(any) => Value::Any(any),
                    None => found,
                });
                return Ok(ArmFlow::Continue);
            }
        }
        if name == "length" {
            match &concrete {
                Value::Str(text) => {
                    push(stack, Value::Float(
                        text.len16() as f64,
                        zun_il::NumKind::F64,
                    ));
                    return Ok(ArmFlow::Continue);
                }
                Value::Object(obj) => {
                    // An `arguments` object reports its fixed own `length`,
                    // not the backing array's live one: `arguments[5] = x`
                    // adds an index and leaves the count alone.
                    if let Some(len) =
                        zun_gc::with_current_heap(|heap| heap.array_arguments_length(*obj))
                    {
                        push(stack, Value::Float(len as f64, zun_il::NumKind::F64));
                        return Ok(ArmFlow::Continue);
                    }
                    if let Some(len) = zun_gc::with_current_heap(|heap| heap.array_len(*obj)) {
                        push(stack, Value::Float(len as f64, zun_il::NumKind::F64));
                        return Ok(ArmFlow::Continue);
                    }
                }
                _ => {}
            }
        }
        // `size` of a Map / Set reached through `any`.
        if name == "size" {
            if let Value::Object(obj) = &concrete {
                match self.relinked_collection_size(*obj) {
                    Ok(Some(value)) => {
                        push(stack, value);
                        return Ok(ArmFlow::Continue);
                    }
                    Ok(None) => {}
                    Err(RunError::Thrown(exception)) => {
                        if self.route_exception(body, stack, pc, next - size, &exception) {
                            return Ok(ArmFlow::Continue);
                        }
                        return Err(RunError::Thrown(exception));
                    }
                    Err(error) => return Err(error),
                }
                // An own `size` shadows the prototype accessor, as any own
                // property shadows an inherited one. This branch used to win
                // outright, so `Object.defineProperty(map, "size", {value: 99})`
                // had no effect until the own property was deleted.
                let shadowed = zun_gc::with_current_heap(|heap| {
                    heap.dynamic_has_own(*obj, "size")
                        || heap.dynamic_accessor_getter(*obj, "size").is_some()
                });
                if let Some(size) = zun_gc::with_current_heap(|heap| {
                    heap.map_len(*obj).or_else(|| heap.set_len(*obj))
                })
                .filter(|_| !shadowed)
                {
                    push(stack, Value::Float(size as f64, zun_il::NumKind::F64));
                    return Ok(ArmFlow::Continue);
                }
            }
        }
        // A named read off a primitive resolves on its wrapper's prototype
        // (`(1).toFixed`, `"s".charAt`), the same lookup `Number.prototype.x`
        // performs; a primitive owns no properties itself.
        let primitive_proto = {
            let class = match &concrete {
                Value::Str(_) => Some("String"),
                Value::Bool(_) => Some("Boolean"),
                Value::Float(..) | Value::Int(..) => Some("Number"),
                Value::Object(o)
                    if zun_gc::with_current_heap(|heap| heap.bigint_value(*o).is_some()) =>
                {
                    Some("BigInt")
                }
                Value::Any(any) if any.as_symbol().is_some() => Some("Symbol"),
                _ => None,
            };
            class.and_then(|class| self.builtin_prototype_by_name(class))
        };
        // Any other named read off a primitive string / number / boolean has no
        // own properties here: it yields `undefined` rather than faulting.
        if primitive_proto.is_none()
            && matches!(
                concrete,
                Value::Str(_) | Value::Int(..) | Value::Float(..) | Value::Bool(_)
            )
        {
            push(stack, Value::Void);
            return Ok(ArmFlow::Continue);
        }
        // A RegExp object read through `any`: the flag accessors
        // and `source`/`flags`/`lastIndex`.
        if let Value::Object(regex) = &concrete {
            let info = zun_gc::with_current_heap(|heap| {
                heap.regex_source(*regex).map(|source| {
                    (
                        source.to_owned(),
                        heap.regex_flags(*regex).unwrap_or("").to_owned(),
                    )
                })
            });
            if let Some((source, flags)) = info {
                let flag_of = |c: char| Some(Value::Bool(flags.contains(c)));
                let answer = match name.as_str() {
                    "source" => Some(Value::Str(
                        crate::collections::escape_regex_source(&source).into(),
                    )),
                    "flags" => Some(Value::Str(zun_core::ordered_flags(&flags).into())),
                    "global" => flag_of('g'),
                    "ignoreCase" => flag_of('i'),
                    "multiline" => flag_of('m'),
                    "dotAll" => flag_of('s'),
                    "unicode" => flag_of('u'),
                    "unicodeSets" => flag_of('v'),
                    "sticky" => flag_of('y'),
                    "hasIndices" => flag_of('d'),
                    "lastIndex" => zun_gc::with_current_heap(|heap| {
                        heap.regex_last_index_any(*regex)
                            .and_then(|any| Value::unbox_any(any, heap))
                    }),
                    _ => None,
                };
                if let Some(answer) = answer {
                    push(stack, answer);
                    return Ok(ArmFlow::Continue);
                }
            }
        }
        // `Class.prototype` on a class descriptor reached through
        // `any` is the descriptor itself (identity); other reads
        // of a descriptor yield undefined.
        if let Value::Any(descriptor) = &concrete {
            if descriptor.as_class_descriptor().is_some() {
                let token = descriptor.as_class_descriptor().unwrap_or(0);
                let user_class = token & zun_natives::USER_CLASS_FLAG != 0
                    && ((token & !zun_natives::USER_CLASS_FLAG) as usize) >= 1
                    && ((token & !zun_natives::USER_CLASS_FLAG) as usize)
                        <= self.module.tables.type_defs.len();
                // A property a script stored on the class value itself shadows
                // a declared static method of the same name (a declared static
                // field is written in place and never reaches the bag).
                if user_class && name != "prototype" {
                    if let Some(value) =
                        Self::class_expando_read_own(token, &Value::Str(name.as_str().into()))
                    {
                        push(stack, value);
                        return Ok(ArmFlow::Continue);
                    }
                }
                if user_class && name != "prototype" {
                    let rid = token & !zun_natives::USER_CLASS_FLAG;
                    match self.class_static_read(rid, &name) {
                        Ok(Some(value)) => {
                            push(stack, value);
                            return Ok(ArmFlow::Continue);
                        }
                        Ok(None) => {}
                        Err(RunError::Thrown(exception)) => {
                            if self.route_exception(body, stack, pc, next - size, &exception) {
                                return Ok(ArmFlow::Continue);
                            }
                            return Err(RunError::Thrown(exception));
                        }
                        Err(error) => return Err(error),
                    }
                }
                if name != "prototype" {
                    if let Some(value) =
                        self.class_expando_read(token, &Value::Str(name.as_str().into()))
                    {
                        push(stack, value);
                        return Ok(ArmFlow::Continue);
                    }
                }
                // A static of the prelude class behind a realm `Error`
                // constructor (`Error.captureStackTrace`).
                if !user_class && !matches!(name.as_str(), "prototype" | "name" | "length") {
                    if let Some(rid) = self.error_family_rid(token) {
                        if let Ok(Some(value)) = self.class_static_read(rid, &name) {
                            push(stack, value);
                            return Ok(ArmFlow::Continue);
                        }
                    }
                }
                if name == "BYTES_PER_ELEMENT" && !user_class {
                    if let Some(kind) = self.typed_ctor_kind(token) {
                        push(stack, Value::Float(kind.size() as f64, zun_il::NumKind::F64));
                        return Ok(ArmFlow::Continue);
                    }
                }
                if !user_class && (name == "length" || name == "name") {
                    if let Some(value) = self.builtin_ctor_own_value(token, &name) {
                        push(stack, value);
                        return Ok(ArmFlow::Continue);
                    }
                }
                if !user_class {
                    if let Some(value) = self.builtin_constant(token, &name) {
                        push(stack, value);
                        return Ok(ArmFlow::Continue);
                    }
                    if let Some(method) = self.builtin_static(token, &name) {
                        push(stack, Value::Function(method));
                        return Ok(ArmFlow::Continue);
                    }
                }
                push(stack, if name == "prototype" && user_class {
                    let proto = self.class_prototype_object(token & !zun_natives::USER_CLASS_FLAG);
                    Value::Any(zun_core::Any::object(proto.addr() as usize))
                } else if name == "prototype" && !self.builtin_ctor_has_prototype(token) {
                    Value::Void
                } else if name == "prototype" {
                    let proto = self.builtin_prototype_object(token);
                    Value::Any(zun_core::Any::object(proto.addr() as usize))
                } else {
                    // Every constructor inherits `Function.prototype`.
                    self.function_prototype_member(&name).unwrap_or(Value::Void)
                });
                return Ok(ArmFlow::Continue);
            }
        }
        // A primitive number/boolean/undefined/null receiver has no own
        // properties here: the read yields `undefined`.
        if primitive_proto.is_none()
            && matches!(
                concrete,
                Value::Bool(_) | Value::Int(..) | Value::Float(..) | Value::Void | Value::Null
            )
        {
            push(stack, Value::Void);
            return Ok(ArmFlow::Continue);
        }
        let object = primitive_proto.unwrap_or_else(|| concrete.as_object());
        // An accessor property invokes its getter (NUCLEUS §6);
        // a data property (or an absent key) reads the value slot.
        let getter = zun_gc::with_current_heap(|heap| heap.dynamic_accessor_getter(object, &name));
        // A typed class instance read through `any` resolves a
        // registered getter (`get_<name>`, e.g. `Error.name`).
        let typed_getter = if getter.is_none() && self.type_rid_describes_object(object) {
            self.class_named_methods
                .get(&object.typedef_rid())
                .and_then(|methods| methods.get(&format!("get_{name}")))
                .copied()
                // Not when the class's prototype chain was relinked away from
                // the ancestor that declares the getter.
                .filter(|getter| {
                    !self.inherited_member_detached(object.typedef_rid(), getter.method_rid())
                })
        } else {
            None
        };
        let value = if let Some(getter) = getter {
            match self.invoke_function_value(getter, self.with_this_arg(getter, object, Vec::new()))
            {
                Ok(v) => v,
                Err(RunError::Thrown(exception)) => {
                    if self.route_exception(body, stack, pc, next - size, &exception) {
                        return Ok(ArmFlow::Continue);
                    }
                    return Err(RunError::Thrown(exception));
                }
                Err(error) => return Err(error),
            }
        } else if let Some(getter) = typed_getter {
            match self.invoke_function_value(getter, vec![Value::Object(object)]) {
                Ok(v) => v,
                Err(RunError::Thrown(exception)) => {
                    if self.route_exception(body, stack, pc, next - size, &exception) {
                        return Ok(ArmFlow::Continue);
                    }
                    return Err(RunError::Thrown(exception));
                }
                Err(error) => return Err(error),
            }
        } else {
            zun_gc::with_current_heap(|heap| {
                if let Some(any) = heap.dynamic_get(object, &name) {
                    Value::Any(any)
                } else if let Some(handle) = heap.dynamic_get_function(object, &name) {
                    // No data slot, but a function slot exists (an
                    // object method, or a `Promise.withResolvers`
                    // settler). Read it out as a callable value so a
                    // binding such as `const { resolve } = ...` is
                    // callable (function values do not box to `Any`).
                    Value::Function(handle)
                } else {
                    Value::Void
                }
            })
        };
        // A typed class instance reached through `any`: read its
        // declared field or getter by name.
        let value = if matches!(value, Value::Void) {
            match self.instance_member_get(object, &name)? {
                Some(member) => match zun_gc::with_current_heap_mut(|heap| member.box_any(heap)) {
                    Some(any) => Value::Any(any),
                    None => member,
                },
                None => Value::Void,
            }
        } else {
            value
        };
        // An inherited property: walk the explicit prototype chain
        // (`Object.create(proto)`); getters run with the original
        // receiver as `this`.
        let value = if matches!(value, Value::Void) {
            match self.prototype_chain_get(object, &name)? {
                Some(inherited) => inherited,
                None => Value::Void,
            }
        } else {
            value
        };
        // A function inherits `call` / `apply` / `bind` / `toString` (and
        // anything a program installs) from `Function.prototype`.
        let value = if matches!(value, Value::Void) && function_receiver {
            self.function_prototype_member(&name).unwrap_or(Value::Void)
        } else {
            value
        };
        // Native storage has no prototype link to walk: `map.entries` read as a
        // value is `Map.prototype.entries`.
        let value = if matches!(value, Value::Void) {
            self.native_prototype_method(object, &name).unwrap_or(Value::Void)
        } else {
            value
        };
        // An inherited `Object.prototype` method read off a plain dynamic
        // object is a callable function value.
        let proto_mode = crate::object_proto_mode(name.as_str());
        let value = if matches!(value, Value::Void)
            && proto_mode.is_some()
            && zun_gc::with_current_heap(|heap| {
                heap.is_dynamic_object(object)
                    && !heap.is_instance_bag(object)
                    && heap.array_len(object).is_none()
            }) && !self.chain_ends_at_null(object)
        {
            self.object_proto_method_value(name.as_str())
                .unwrap_or(Value::Void)
        } else {
            value
        };
        push(stack, value);
        Ok(ArmFlow::Next)
    }

    /// A store whose receiver is `undefined` / `null` raises a TypeError.
    /// `None` means the receiver is fine and the store proceeds. Kept out of
    /// line so the inlined store arm does not grow the interpreter frame.
    #[inline(never)]
    fn reject_nullish_store(
        &mut self,
        stack: &mut Vec<Value>,
        pc: &mut usize,
        body: &zun_module::MethodBody<'_>,
        name: &str,
        next: usize,
        size: usize,
    ) -> Option<Result<ArmFlow, RunError>> {
        let concrete = match stack.last().cloned()? {
            Value::Any(any) => zun_gc::with_current_heap(|heap| Value::unbox_any(any, heap)),
            other => Some(other),
        };
        let kind = match concrete {
            Some(Value::Null) => "null",
            Some(Value::Void) => "undefined",
            _ => return None,
        };
        let message = format!("Cannot set properties of {kind} (setting '{name}')");
        Some(match self.new_error_object("TypeError", &message) {
            Some(error) => {
                let exception = Value::Object(error);
                if self.route_exception(body, stack, pc, next - size, &exception) {
                    Ok(ArmFlow::Continue)
                } else {
                    Err(RunError::Thrown(exception))
                }
            }
            None => Err(RunError::Native(format!("TypeError: {message}"))),
        })
    }

    #[inline(always)]
    pub(super) fn op_store_dynamic(
        &mut self,
        mut stack: &mut Vec<Value>,
        mut pc: &mut usize,
        body: &zun_module::MethodBody<'_>,
        instr: Instruction,
        next: usize,
        size: usize,
    ) -> Result<ArmFlow, RunError> {
        let name = self.dynamic_name(&instr.operand)?.to_owned();
        let value = pop(stack)?;
        // Writing a property of `undefined` / `null` is a TypeError, never an
        // engine panic (e.g. `this.x = 1` in a declared function called with
        // an undefined receiver).
        if let Some(flow) = self.reject_nullish_store(stack, pc, body, &name, next, size) {
            return flow;
        }
        // `__proto__` is an accessor `Object.prototype` owns, so an object
        // whose chain ends at `null` does not inherit it: the write is an
        // ordinary own property, not a prototype change.
        if name == "__proto__" {
            if let Some(target) = stack.last().and_then(super::collections::object) {
                if self.chain_ends_at_null(target) {
                    let any = zun_gc::with_current_heap_mut(|heap| value.box_any(heap))
                        .unwrap_or_else(zun_core::Any::void);
                    zun_gc::with_current_heap_mut(|heap| {
                        heap.dynamic_define_data(
                            target,
                            "__proto__".to_owned(),
                            any,
                            true,
                            true,
                            true,
                        )
                    });
                    stack.pop();
                    push(stack, value);
                    return Ok(ArmFlow::Continue);
                }
            }
        }
        // A class value: the write lands on its static field.
        if let Some(Value::Any(descriptor)) = stack.last() {
            let descriptor = *descriptor;
            if let Some(rid) = descriptor
                .as_class_descriptor()
                .and_then(|t| self.user_class_rid(t))
            {
                // A name the class declares no static for becomes an own
                // property of the class value, kept in its expando bag below.
                match self.class_static_store(rid, &name, &value) {
                    Ok(true) => {
                        stack.pop();
                        push(stack, value);
                        return Ok(ArmFlow::Continue);
                    }
                    Ok(false) => {}
                    Err(RunError::Thrown(exception)) => {
                        if self.route_exception(body, stack, pc, next - size, &exception) {
                            return Ok(ArmFlow::Continue);
                        }
                        return Err(RunError::Thrown(exception));
                    }
                    Err(error) => return Err(error),
                }
            }
        }
        // A Proxy reached through `any`: writes go through its `set` trap.
        {
            let receiver = expando_receiver(stack.last().cloned().ok_or(RunError::BadToken)?);
            let proxy = match &receiver {
                Value::Object(obj) => Some(*obj),
                Value::Any(any) => any
                    .as_object()
                    .map(|address| unsafe { zun_gc::Obj::from_addr(address as *mut u64) }),
                _ => None,
            }
            .filter(|obj| zun_gc::with_current_heap(|heap| heap.proxy_target(*obj).is_some()));
            if let Some(proxy) = proxy {
                stack.pop();
                match self.proxy_dynamic_set(proxy, &name, value.clone()) {
                    Ok(()) => {
                        push(stack, value);
                        return Ok(ArmFlow::Continue);
                    }
                    Err(RunError::Thrown(exception)) => {
                        if self.route_exception(body, stack, pc, next - size, &exception) {
                            return Ok(ArmFlow::Continue);
                        }
                        return Err(RunError::Thrown(exception));
                    }
                    Err(error) => return Err(error),
                }
            }
        }
        if let Value::Function(handle) = value {
            // Function values do not box to `Any`, so they ride the
            // object's function slot (a closure environment is a
            // DynamicObject); `LoadDynamic`'s function-slot fallback
            // reads them back as `Value::Function`.
            let Some(object) = store_receiver(pop(stack)?) else {
                // A primitive receiver keeps no own property.
                push(stack, Value::Function(handle));
                return Ok(ArmFlow::Next);
            };
            // A frozen, sealed or non-extensible object refuses a function
            // value exactly as it refuses a data value.
            if let Some(message) = self.member_store_refusal(object, &name) {
                throw_native_arm!(self, body, stack, pc, next - size, message);
            }
            match self.store_beyond_own_table(object, &name, &value) {
                Ok(StoreTaken::Yes) => {
                    push(stack, value);
                    return Ok(ArmFlow::Next);
                }
                Ok(StoreTaken::GetterOnly) => {
                    throw_native_arm!(self, body, stack, pc, next - size, getter_only(&name));
                }
                Ok(StoreTaken::Refused(message)) => {
                    throw_native_arm!(self, body, stack, pc, next - size, message);
                }
                Ok(StoreTaken::No) => {}
                Err(RunError::Thrown(exception)) => {
                    if self.route_exception(body, stack, pc, next - size, &exception) {
                        return Ok(ArmFlow::Continue);
                    }
                    return Err(RunError::Thrown(exception));
                }
                Err(error) => return Err(error),
            }
            // A receiver with no property table yet gets one on its first
            // named store: an array, a typed class instance (its declared
            // fields stay in the fixed layout), a Map, Set, RegExp ...
            zun_gc::with_current_heap_mut(|heap| {
                if heap.is_dynamic_object(object) {
                    return;
                }
                if heap.array_len(object).is_none() && object.has_typed_layout() {
                    heap.ensure_instance_bag(object);
                } else {
                    heap.ensure_dynamic_entry(object);
                }
            });
            zun_gc::with_current_heap_mut(|heap| {
                heap.dynamic_set_function(object, name, handle);
            });
            push(stack, Value::Function(handle));
        } else {
            // Any non-function value boxes into `Any` for the slot
            // (a primitive assigned to an `any`-typed local reaches
            // here unboxed, e.g. `o.k = 5.0` or `o.k = null`).
            let any = zun_gc::with_current_heap_mut(|heap| value.box_any(heap))
                .ok_or(RunError::BadToken)?;
            let receiver = pop(stack)?;
            let function_receiver = matches!(receiver, Value::Function(_));
            let Some(object) = store_receiver(receiver) else {
                // A primitive receiver keeps no own property.
                push(stack, value);
                return Ok(ArmFlow::Next);
            };
            // A function's built-in `name` and `length` are read-only (one the
            // script defined answers by its own attributes), and a typed
            // array's `length` is an accessor without a setter: the write is
            // ignored rather than kept as an expando that would then list.
            let read_only = (function_receiver
                && matches!(name.as_str(), "name" | "length")
                && !zun_gc::with_current_heap(|heap| heap.dynamic_has_own(object, &name)))
                || (name == "length"
                    && zun_gc::with_current_heap(|heap| {
                        heap.typed_array_element(object).is_some()
                    }))
                || self.string_wrapper_owns(object, &name);
            if read_only {
                push(stack, value);
                return Ok(ArmFlow::Next);
            }
            // `re.lastIndex = n` on a RegExp reached through `any` writes the
            // real match cursor (the one `test` / `exec` advance and the dynamic
            // read answers from), never an expando of the same name.
            if name == "lastIndex"
                && zun_gc::with_current_heap(|heap| heap.regex_source(object).is_some())
            {
                if let Err(error) = zun_gc::with_current_heap_mut(|heap| {
                    heap.regex_assign_last_index(object, any)
                }) {
                    throw_native_arm!(self, body, stack, pc, next - size, error.to_string());
                }
                push(stack, value);
                return Ok(ArmFlow::Continue);
            }
            // `arr.length = n` on an array reached through `any`.
            if name == "length" {
                let level_len = zun_gc::with_current_heap(|heap| {
                    heap.array_len(object)
                        .map(|len| (len, heap.array_integrity(object)))
                });
                if let Some((len, level)) = level_len {
                    zun_gc::root!(array = object);
                    // §10.4.2.4 steps 3-5: the value is coerced with ToNumber,
                    // and anything ToUint32 would change is a RangeError. The
                    // `length` of an `arguments` object is an ordinary property,
                    // which takes only a number here.
                    let arguments = zun_gc::with_current_heap(|heap| {
                        heap.array_is_arguments(array.get())
                    });
                    let wanted = if arguments
                        && any.as_int().is_none()
                        && any.as_float().is_none()
                    {
                        None
                    } else {
                        match self.to_array_length(&value) {
                            Ok(wanted) => Some(wanted),
                            Err(RunError::Native(message)) => {
                                throw_native_arm!(self, body, stack, pc, next - size, message)
                            }
                            Err(error) => return Err(error),
                        }
                    };
                    let object = array.get();
                    // The assignment evaluates to the value assigned; an object
                    // may have moved while it was coerced.
                    let value = match wanted {
                        Some(n) if matches!(value, Value::Object(_)) => {
                            Value::Float(n as f64, zun_il::NumKind::F64)
                        }
                        _ => value,
                    };
                    if let Some(wanted) = wanted {
                        // A non-writable `length` refuses even its own value.
                        if !zun_gc::with_current_heap(|heap| {
                            heap.array_length_is_writable(object)
                        }) {
                            throw_native_arm!(
                                self,
                                body,
                                stack,
                                pc,
                                next - size,
                                integrity::LENGTH_READ_ONLY.to_string()
                            );
                        }
                        if wanted != len {
                            let op = if wanted < len {
                                integrity::ArrayOp::Remove
                            } else {
                                integrity::ArrayOp::Write
                            };
                            if let Some(message) = integrity::array_refusal(level, op) {
                                throw_native_arm!(
                                    self,
                                    body,
                                    stack,
                                    pc,
                                    next - size,
                                    message.to_string()
                                );
                            }
                            let reached = zun_gc::with_current_heap_mut(|heap| {
                                heap.array_resize(object, wanted);
                                heap.array_set_arguments_length(object, wanted);
                                heap.array_len(object) == Some(wanted)
                            });
                            if !reached {
                                throw_native_arm!(
                                    self,
                                    body,
                                    stack,
                                    pc,
                                    next - size,
                                    "TypeError: Cannot delete property of [object Array]"
                                        .to_string()
                                );
                            }
                        }
                    }
                    push(stack, value);
                    return Ok(ArmFlow::Continue);
                }
            }
            let refusal = self.member_store_refusal(object, &name);
            if let Some(message) = refusal {
                throw_native_arm!(self, body, stack, pc, next - size, message);
            }
            // An accessor property invokes its setter; a data property
            // writes the value slot (rejected silently if non-writable).
            match self.store_beyond_own_table(object, &name, &value) {
                Ok(StoreTaken::Yes) => {}
                Ok(StoreTaken::GetterOnly) => {
                    throw_native_arm!(self, body, stack, pc, next - size, getter_only(&name));
                }
                Ok(StoreTaken::Refused(message)) => {
                    throw_native_arm!(self, body, stack, pc, next - size, message);
                }
                Ok(StoreTaken::No) => zun_gc::with_current_heap_mut(|heap| {
                    if heap.array_len(object).is_some() {
                        heap.ensure_dynamic_entry(object);
                    } else if Self::is_typed_instance(heap, object) {
                        heap.ensure_instance_bag(object);
                    } else if !heap.is_dynamic_object(object) {
                        // A Map, Set, RegExp, typed array ...: the write
                        // becomes an own expando property.
                        heap.ensure_dynamic_entry(object);
                    }
                    heap.dynamic_assign(object, name, any);
                }),
                Err(RunError::Thrown(exception)) => {
                    if self.route_exception(body, stack, pc, next - size, &exception) {
                        return Ok(ArmFlow::Continue);
                    }
                    return Err(RunError::Thrown(exception));
                }
                Err(error) => return Err(error),
            }
            push(stack, value);
        }
        Ok(ArmFlow::Next)
    }

    #[inline(always)]
    /// The stable index of a well-known symbol by name, mirroring the fold in
    /// `zun_sema`'s `check/expr/field.rs`. The two must stay in step: the fold
    /// answers a literal key at compile time and this answers a computed one.
    pub(crate) fn well_known_symbol_index(name: &str) -> Option<u64> {
        Some(match name {
            "iterator" => 0,
            "asyncIterator" => 1,
            "hasInstance" => 2,
            "toPrimitive" => 3,
            "toStringTag" => 4,
            "match" => 5,
            "replace" => 6,
            "search" => 7,
            "split" => 8,
            "species" => 9,
            "isConcatSpreadable" => 10,
            "unscopables" => 11,
            "matchAll" => 12,
            "dispose" => 13,
            "asyncDispose" => 14,
            _ => return None,
        })
    }

    pub(super) fn op_load_dynamic_value(
        &mut self,
        stack: &mut Vec<Value>,
        pc: &mut usize,
        body: &zun_module::MethodBody<'_>,
        next: usize,
        size: usize,
    ) -> Result<ArmFlow, RunError> {
        let name = match stack.last() {
            Some(Value::Str(name)) => Some(name.clone()),
            Some(Value::Any(any)) if any.as_string().is_some() => {
                match zun_gc::with_current_heap(|heap| Value::unbox_any(*any, heap)) {
                    Some(Value::Str(name)) => Some(name),
                    _ => None,
                }
            }
            _ => None,
        };
        let receiver = stack.len().checked_sub(2).and_then(|at| stack.get(at));
        let inherited = name
            .filter(|name| crate::object_proto_mode(name).is_some())
            .and_then(|name| self.inherited_member(receiver, &name));
        let resume = *pc;
        let flow = self.load_dynamic_value(stack, pc, body, next, size)?;
        Self::answer_inherited(stack, inherited, *pc == resume);
        Ok(flow)
    }

    fn load_dynamic_value(
        &mut self,
        stack: &mut Vec<Value>,
        pc: &mut usize,
        body: &zun_module::MethodBody<'_>,
        next: usize,
        size: usize,
    ) -> Result<ArmFlow, RunError> {
        // A Symbol key reads the symbol-keyed slot; a string key the
        // ordinary dynamic property.
        let key = pop(stack)?;
        let key = match key {
            Value::Any(any) if any.as_symbol().is_none() => {
                zun_gc::with_current_heap(|heap| Value::unbox_any(any, heap)).unwrap_or(Value::Void)
            }
            other => other,
        };
        // ToPropertyKey: booleans, null/undefined and objects become
        // their string form (objects run toString first).
        // A Symbol object is a *symbol* key, not its string form: ToPropertyKey
        // keeps a symbol that ToPrimitive produced.
        let key = if let Some(symbol) = match &key {
            Value::Object(obj) => self.symbol_property_key(*obj)?,
            _ => None,
        } {
            Value::Any(zun_core::Any::symbol(symbol))
        } else if matches!(
            key,
            Value::Bool(_) | Value::Null | Value::Void | Value::Object(_)
        ) {
            match self.dyn_to_string(&key) {
                Ok(text) => Value::Str(text.into()),
                Err(RunError::Thrown(exception)) => {
                    if self.route_exception(body, stack, pc, next - size, &exception) {
                        return Ok(ArmFlow::Continue);
                    }
                    return Err(RunError::Thrown(exception));
                }
                Err(error) => return Err(error),
            }
        } else {
            key
        };
        let receiver = pop(stack)?;
        // `Number["isInteger"]` / `Number["EPSILON"]` on the coercion function value.
        // A well-known symbol read with a **computed** key: `Symbol[n]` where
        // `n` is a variable answered `undefined`, while `Symbol.iterator` and
        // `Symbol["iterator"]` both work because sema folds a literal key.
        // Nothing answered at run time, and this is the computed-key arm
        // (`lddyn.value`) such a read takes.
        if let Value::Str(name) = &key {
            let descriptor = match &receiver {
                Value::Any(any) => any.as_class_descriptor(),
                _ => None,
            };
            if descriptor
                .is_some_and(|token| Self::builtin_ctor_global_name(token) == Some("Symbol"))
            {
                if let Some(index) = Self::well_known_symbol_index(name) {
                    let id = zun_core::SymbolId::from_raw(index);
                    push(stack, Value::Any(zun_core::Any::symbol(id)));
                    return Ok(ArmFlow::Continue);
                }
            }
        }
        if let Value::Str(name) = &key {
            let callee = match &receiver {
                Value::Any(any) => zun_gc::with_current_heap(|heap| Value::unbox_any(*any, heap)),
                other => Some(other.clone()),
            };
            if let Some(Value::Function(handle)) = callee {
                if let Some(member) = self.coerce_ctor_static_value(handle, name) {
                    push(stack, member);
                    return Ok(ArmFlow::Continue);
                }
                // `fn["prototype"]` reads the same lazily created prototype
                // object `fn.prototype` does.
                if &**name == "prototype" {
                    self.ensure_function_prototype(handle);
                }
            }
        }
        // `Class["prototype"]` on a class descriptor answers the class's
        // prototype object, the same value `Class.prototype` reads.
        if let Value::Str(name) = &key {
            if &**name == "prototype" {
                let descriptor = match &receiver {
                    Value::Any(any) => any.as_class_descriptor(),
                    _ => None,
                };
                if let Some(token) = descriptor {
                    let user_class = token & zun_natives::USER_CLASS_FLAG != 0
                        && ((token & !zun_natives::USER_CLASS_FLAG) as usize) >= 1
                        && ((token & !zun_natives::USER_CLASS_FLAG) as usize)
                            <= self.module.tables.type_defs.len();
                    if user_class {
                        let proto =
                            self.class_prototype_object(token & !zun_natives::USER_CLASS_FLAG);
                        push(stack, Value::Any(zun_core::Any::object(proto.addr() as usize)));
                        return Ok(ArmFlow::Continue);
                    }
                    if self.builtin_ctor_has_prototype(token) {
                        let proto = self.builtin_prototype_object(token);
                        push(stack, Value::Any(zun_core::Any::object(proto.addr() as usize)));
                        return Ok(ArmFlow::Continue);
                    }
                }
            }
        }
        // `"ab"[Symbol.iterator]`, `"ab"["trim"]`: a primitive has no table, so
        // what is not one of its units or its length is of `String.prototype`.
        let text = match &receiver {
            Value::Any(any) => any.as_string().is_some(),
            other => matches!(other, Value::Str(_)),
        };
        if text {
            let inherited = match &key {
                Value::Str(name) if &**name != "length" && zun_core::array_index(name).is_none() => {
                    let proto = Self::string_prototype_singleton();
                    zun_gc::with_current_heap(|heap| {
                        heap.dynamic_get_function(proto, name)
                            .map(Value::Function)
                            .or_else(|| heap.dynamic_get(proto, name).map(Value::Any))
                    })
                }
                Value::Any(wanted)
                    if wanted.as_symbol() == Some(zun_core::WellKnownSymbol::Iterator.id()) =>
                {
                    Some(Value::Function(zun_core::FunctionHandle::new_builtin_method(
                        crate::property_ops::BUILTIN_STRING_ITERATOR,
                    )))
                }
                _ => None,
            };
            if let Some(found) = inherited {
                push(stack, found);
                return Ok(ArmFlow::Continue);
            }
        }
        let function_receiver = Self::is_function_value(&receiver);
        let object_raw = expando_receiver(receiver);
        {
            let concrete = match &object_raw {
                Value::Any(any) => zun_gc::with_current_heap(|heap| Value::unbox_any(*any, heap))
                    .unwrap_or(Value::Void),
                other => other.clone(),
            };
            if matches!(concrete, Value::Void | Value::Null) {
                // Node names the key: `a[0]` on a null `a` is `(reading '0')`.
                let message =
                    crate::proto_methods::member_access_message(&concrete, &key.display(), false);
                match self.new_error_object("TypeError", &message) {
                    Some(error) => {
                        let exception = Value::Object(error);
                        if self.route_exception(body, stack, pc, next - size, &exception) {
                            return Ok(ArmFlow::Continue);
                        }
                        return Err(RunError::Thrown(exception));
                    }
                    None => return Err(RunError::Native(format!("TypeError: {message}"))),
                }
            }
        }
        // A typed array receiver: integer-indexed element read.
        {
            let concrete = match &object_raw {
                Value::Any(any) => zun_gc::with_current_heap(|heap| Value::unbox_any(*any, heap))
                    .unwrap_or(Value::Void),
                other => other.clone(),
            };
            if let Value::Object(view) = &concrete {
                if let Some(answer) = self.typed_view_index_get(*view, &key) {
                    push(stack, match zun_gc::with_current_heap_mut(|heap| answer.box_any(heap)) {
                        Some(any) => Value::Any(any),
                        None => answer,
                    });
                    return Ok(ArmFlow::Continue);
                }
            }
        }
        // A string receiver: `str[i]` is the character, `str.length` its length.
        {
            let concrete = match &object_raw {
                Value::Any(any) => zun_gc::with_current_heap(|heap| Value::unbox_any(*any, heap))
                    .unwrap_or(Value::Void),
                other => other.clone(),
            };
            if let Value::Str(text) = &concrete {
                let answer = match &key {
                    Value::Int(..) | Value::Float(..) => {
                        let at = match &key {
                            Value::Int(n, _) => *n as f64,
                            other => other.as_number(),
                        };
                        if at >= 0.0 && at.fract() == 0.0 {
                            text
                                .unit_at(at as usize)
                                .map(|u| Value::Str(zun_core::wtf16::from_units(&[u]).into()))
                        } else {
                            None
                        }
                    }
                    Value::Str(name) if &**name == "length" => Some(Value::Float(
                        text.len16() as f64,
                        zun_il::NumKind::F64,
                    )),
                    // §10.4.3.5 StringGetOwnProperty goes through
                    // CanonicalNumericIndexString, so only the canonical
                    // spelling is an index. Rust's integer parse also accepts
                    // `"01"` and `"+1"`, which made `"hello"["01"]` answer
                    // `"e"`.
                    Value::Str(name) => zun_core::array_index(name)
                        .and_then(|at| text.unit_at(at as usize))
                        .map(|u| Value::Str(zun_core::wtf16::from_units(&[u]).into())),
                    _ => None,
                };
                push(stack, answer.unwrap_or(Value::Void));
                return Ok(ArmFlow::Continue);
            }
        }
        if matches!(
            object_raw,
            Value::Int(..) | Value::Float(..) | Value::Bool(_)
        ) || matches!(&object_raw, Value::Any(a) if matches!(zun_gc::with_current_heap(|heap| Value::unbox_any(*a, heap)), Some(Value::Int(..) | Value::Float(..) | Value::Bool(_))))
        {
            push(stack, Value::Void);
            return Ok(ArmFlow::Continue);
        }
        // `Class[Symbol.species]`: the class's static species getter, else
        // the constructor itself (the default `get [Symbol.species]() { return this; }`).
        // A constructor record (a class-token slot) stands for its class.
        let species_receiver = match &object_raw {
            Value::Any(any) if any.tag() == zun_core::AnyTag::ClassDescriptor => Some(*any),
            Value::Any(any) => any.as_object().and_then(|address| {
                let obj = unsafe { zun_gc::Obj::from_addr(address as *mut u64) };
                zun_gc::with_current_heap(|heap| {
                    heap.dynamic_class_descriptor(obj)
                })
            }),
            Value::Object(obj) => zun_gc::with_current_heap(|heap| {
                heap.dynamic_class_descriptor(*obj)
            }),
            _ => None,
        };
        if let (Some(descriptor), Value::Any(key_any)) = (&species_receiver, &key) {
            if descriptor.tag() == zun_core::AnyTag::ClassDescriptor
                && key_any.as_symbol().is_some_and(|symbol| {
                    symbol.get() == zun_core::WellKnownSymbol::Species.id().get()
                })
            {
                let species_symbol = key_any.as_symbol().map_or(0, |symbol| symbol.get());
                let handle = descriptor
                    .as_class_descriptor()
                    .and_then(|token| self.user_class_rid(token))
                    .and_then(|rid| {
                        self.class_symbol_methods
                            .get(&(rid, species_symbol))
                            .copied()
                    });
                match handle {
                    Some(handle) => match self.invoke_function_value(handle, Vec::new()) {
                        Ok(value) => push(stack, value),
                        Err(RunError::Thrown(exception)) => {
                            if self.route_exception(body, stack, pc, next - size, &exception) {
                                return Ok(ArmFlow::Continue);
                            }
                            return Err(RunError::Thrown(exception));
                        }
                        Err(error) => return Err(error),
                    },
                    None => push(stack, Value::Any(*descriptor)),
                }
                return Ok(ArmFlow::Continue);
            }
        }
        // A builtin class descriptor (e.g. `Array.prototype`) has no
        // dynamic properties to read: the lookup yields `undefined`.
        if let Value::Any(descriptor) = &object_raw {
            if let Some(token) = descriptor.as_class_descriptor() {
                // A property a script stored on the class value itself shadows
                // a declared static method of the same name.
                if self.user_class_rid(token).is_some() && matches!(key, Value::Str(_)) {
                    if let Some(value) = Self::class_expando_read_own(token, &key) {
                        push(stack, value);
                        return Ok(ArmFlow::Continue);
                    }
                }
                // A static field or method of a user class, read by a computed key.
                if let (Some(rid), Value::Str(name)) = (self.user_class_rid(token), &key) {
                    match self.class_static_read(rid, name) {
                        Ok(Some(value)) => {
                            push(stack, value);
                            return Ok(ArmFlow::Continue);
                        }
                        Ok(None) => {}
                        Err(RunError::Thrown(exception)) => {
                            if self.route_exception(body, stack, pc, next - size, &exception) {
                                return Ok(ArmFlow::Continue);
                            }
                            return Err(RunError::Thrown(exception));
                        }
                        Err(error) => return Err(error),
                    }
                }
                if let Some(value) = self.class_expando_read(token, &key) {
                    push(stack, value);
                    return Ok(ArmFlow::Continue);
                }
                let method = match &key {
                    Value::Str(name) => self.builtin_static(token, name),
                    _ => None,
                };
                push(stack, method.map_or(Value::Void, Value::Function));
                return Ok(ArmFlow::Continue);
            }
        }
        let object = object_raw.as_object();
        // A numeric key on a dynamic object is the canonical string key, so
        // accessors and the ordinary property path apply (`o[0]` -> "0").
        let key = if matches!(key, Value::Int(..) | Value::Float(..))
            && zun_gc::with_current_heap(|heap| {
                if heap.array_len(object).is_some() {
                    names_no_element(&key)
                } else {
                    // A proxy's `[[Get]]` takes a property key too (§10.5.8),
                    // so `p[0]` reaches its trap as `"0"`.
                    heap.is_dynamic_object(object) || heap.proxy_target(object).is_some()
                }
            })
        {
            Value::Str(number_index_key(&key).into())
        } else {
            key
        };
        // `gen["next" | "return" | "throw"]` read off a generator object
        // is a callable method value, like the static-name read.
        if let Value::Str(name) = &key {
            if let Some(index) = crate::collections::iterator_helpers::iter_helper_index(name) {
                if crate::collections::iterator_helpers::is_builtin_iterator_object(object) {
                    push(stack, Value::Function(zun_core::FunctionHandle::new_builtin_method(
                        crate::collections::iterator_helpers::BUILTIN_ITER_HELPER_BASE + index,
                    )));
                    return Ok(ArmFlow::Continue);
                }
            }
            if matches!(&**name, "next" | "return" | "throw")
                && zun_gc::with_current_heap(|heap| {
                    heap.generator_state(object).is_some()
                        || (&**name == "next" && heap.array_iterator_done(object).is_some())
                })
            {
                let kind = match &**name {
                    "next" => 0,
                    "return" => 1,
                    _ => 2,
                };
                push(stack, Value::Function(
                    zun_core::FunctionHandle::new_generator_method(kind, object.addr() as usize),
                ));
                return Ok(ArmFlow::Continue);
            }
        }
        let value = if let Value::Any(any) = &key {
            if let Some(symbol) = any.as_symbol() {
                // A proxy's `get` trap receives the symbol itself as the key,
                // so the string-keyed route cannot stand in for it: `p[sym]`
                // read the proxy object's own (empty) symbol store and
                // answered `undefined` without calling the trap.
                if zun_gc::with_current_heap(|heap| {
                    heap.proxy_target(object).is_some() && heap.proxy_trap(object, "get").is_some()
                }) {
                    let read = self.proxy_dynamic_get_symbol(object, symbol)?;
                    push(stack, read.unwrap_or(Value::Void));
                    return Ok(ArmFlow::Continue);
                }
                if let Some(getter) =
                    zun_gc::with_current_heap(|heap| heap.dynamic_symbol_getter(object, symbol))
                {
                    let call_args = self.with_this_arg(getter, object, Vec::new());
                    match self.invoke_function_value(getter, call_args) {
                        Ok(v) => v,
                        Err(RunError::Thrown(exception)) => {
                            if self.route_exception(body, stack, pc, next - size, &exception) {
                                return Ok(ArmFlow::Continue);
                            }
                            return Err(RunError::Thrown(exception));
                        }
                        Err(error) => return Err(error),
                    }
                } else {
                    let own = zun_gc::with_current_heap(|heap| {
                        heap.dynamic_get_symbol(object, symbol).map(Value::Any)
                    });
                    match own {
                        Some(found) => found,
                        None if symbol == zun_core::WellKnownSymbol::ToStringTag.id()
                            && zun_gc::with_current_heap(|heap| heap.array_iterator_mode(object).is_some()) =>
                        {
                            let text = if zun_gc::with_current_heap(|heap| heap.array_iterator_mode(object)) == Some(3) {
                                "String Iterator"
                            } else {
                                "Array Iterator"
                            };
                            Value::Any(zun_gc::with_current_heap_mut(|heap| {
                                zun_core::Any::string(heap.intern_string(text))
                            }))
                        }
                        None if symbol == zun_core::WellKnownSymbol::ToStringTag.id()
                            && zun_gc::with_current_heap(|heap| heap.typed_array_element(object).is_some()) =>
                        {
                            let text = zun_gc::with_current_heap(|heap| {
                                heap.typed_array_element(object).map(|k| k.js_name())
                            })
                            .unwrap_or("");
                            Value::Any(zun_gc::with_current_heap_mut(|heap| {
                                zun_core::Any::string(heap.intern_string(text))
                            }))
                        }
                        // `ta[Symbol.iterator]` **is** the inherited
                        // `%TypedArray%.prototype.values`, read through the
                        // kind's prototype chain. An own symbol method wins.
                        None if symbol == zun_core::WellKnownSymbol::Iterator.id()
                            && zun_gc::with_current_heap(|heap| {
                                heap.typed_array_element(object).is_some()
                                    && heap.dynamic_get_symbol_function(object, symbol).is_none()
                            }) =>
                        {
                            zun_gc::with_current_heap(|heap| heap.typed_array_element(object))
                                .and_then(|kind| self.builtin_prototype_by_name(kind.js_name()))
                                .and_then(|proto| {
                                    crate::collections::iterator_helpers::symbol_function_in_chain(
                                        proto, symbol,
                                    )
                                })
                                .map_or(Value::Void, Value::Function)
                        }
                        // Built-in iterables expose `[Symbol.iterator]` as a
                        // callable that produces their iterator.
                        // `arr[Symbol.iterator]` **is** `Array.prototype.values`,
                        // the same function object. The receiver-bound generator
                        // handle built below cannot be, so an array answers the
                        // prototype's own handle instead.
                        None if symbol == zun_core::WellKnownSymbol::Iterator.id()
                            && zun_gc::with_current_heap(|heap| heap.array_len(object).is_some())
                            && crate::intrinsic_meta::array_values_kind().is_some() =>
                        {
                            Value::Function(zun_core::FunctionHandle::new_builtin_method(
                                crate::intrinsic_meta::array_values_kind()
                                    .expect("array values kind"),
                            ))
                        }
                        // Likewise `map[Symbol.iterator]` **is**
                        // `Map.prototype.entries` and `set[Symbol.iterator]` is
                        // `Set.prototype.values`: the prototype's own handle.
                        None if symbol == zun_core::WellKnownSymbol::Iterator.id()
                            && zun_gc::with_current_heap(|heap| {
                                heap.map_entries(object).is_some()
                            }) =>
                        {
                            Value::Function(zun_core::FunctionHandle::new_builtin_method(
                                crate::property_ops::BUILTIN_MAP_ITERATOR,
                            ))
                        }
                        None if symbol == zun_core::WellKnownSymbol::Iterator.id()
                            && zun_gc::with_current_heap(|heap| {
                                heap.set_values(object).is_some()
                            }) =>
                        {
                            Value::Function(zun_core::FunctionHandle::new_builtin_method(
                                crate::property_ops::BUILTIN_SET_ITERATOR,
                            ))
                        }
                        None if symbol == zun_core::WellKnownSymbol::Iterator.id()
                            && zun_gc::with_current_heap(|heap| {
                                heap.array_len(object).is_some()
                                    || heap.set_values(object).is_some()
                                    || heap.map_entries(object).is_some()
                                    || heap.array_iterator_done(object).is_some()
                                    || heap.set_iterator_done(object).is_some()
                                    || heap.map_iterator_done(object).is_some()
                            }) =>
                        {
                            Value::Function(zun_core::FunctionHandle::new_generator_method(
                                3,
                                object.addr() as usize,
                            ))
                        }
                        None => {
                            // A symbol-keyed *method* lives in the function
                            // slot (own) or the per-class symbol table.
                            let handle = zun_gc::with_current_heap(|heap| {
                                heap.dynamic_get_symbol_function(object, symbol)
                            })
                            .or_else(|| {
                                self.class_symbol_method(object, symbol)
                            })
                            .or_else(|| {
                                crate::collections::iterator_helpers::symbol_function_in_chain(
                                    object, symbol,
                                )
                            });
                            match handle {
                                Some(handle) => Value::Function(handle),
                                None => {
                                    // A symbol-keyed member installed on
                                    // `Class.prototype` at run time is found
                                    // by walking the class prototype chain.
                                    let mut found = Value::Void;
                                    if self.instance_class_prototype(object).is_some() {
                                        let mut rid = object.typedef_rid();
                                        while rid >= 1 {
                                            let proto = self.class_prototype_object(rid);
                                            // An instance `get [Symbol.x]()` is an accessor
                                            // on the class prototype: run it with the
                                            // instance as receiver.
                                            if let Some(getter) = zun_gc::with_current_heap(|heap| {
                                                heap.dynamic_symbol_getter(proto, symbol)
                                            }) {
                                                let call_args =
                                                    self.with_this_arg(getter, object, Vec::new());
                                                match self.invoke_function_value(getter, call_args) {
                                                    Ok(v) => {
                                                        found = v;
                                                        break;
                                                    }
                                                    Err(RunError::Thrown(exception)) => {
                                                        if self.route_exception(
                                                            body,
                                                            stack,
                                                            pc,
                                                            next - size,
                                                            &exception,
                                                        ) {
                                                            return Ok(ArmFlow::Continue);
                                                        }
                                                        return Err(RunError::Thrown(exception));
                                                    }
                                                    Err(error) => return Err(error),
                                                }
                                            }
                                            let hit = zun_gc::with_current_heap(|heap| {
                                                heap.dynamic_get_symbol_function(proto, symbol)
                                                    .map(Value::Function)
                                                    .or_else(|| {
                                                        heap.dynamic_get_symbol(proto, symbol).map(
                                                            |any| match any.as_object().and_then(
                                                                |addr| {
                                                                    heap.function_of_cell(unsafe {
                                                                        zun_gc::Obj::from_addr(
                                                                            addr as *mut u64,
                                                                        )
                                                                    })
                                                                },
                                                            ) {
                                                                Some(function) => {
                                                                    Value::Function(function)
                                                                }
                                                                None => Value::Any(any),
                                                            },
                                                        )
                                                    })
                                            });
                                            if let Some(hit) = hit {
                                                found = hit;
                                                break;
                                            }
                                            rid = match self
                                                .module
                                                .tables
                                                .type_defs
                                                .get(rid as usize - 1)
                                            {
                                                Some(def)
                                                    if def.base.table()
                                                        == Some(
                                                            zun_metadata::TableKind::TypeDef,
                                                        )
                                                        && !def.base.is_null() =>
                                                {
                                                    def.base.rid()
                                                }
                                                _ => 0,
                                            };
                                        }
                                    }
                                    // A symbol-keyed data property (or accessor) on a
                                    // prototype object of the dynamic chain
                                    // (`Object.create(p)[sym]`, a helper's
                                    // `@@toStringTag`).
                                    if matches!(found, Value::Void) {
                                        let mut current = zun_gc::with_current_heap(|heap| {
                                            heap.dynamic_prototype(object)
                                                .and_then(|any| any.as_object())
                                        });
                                        for _ in 0..256 {
                                            let Some(address) = current else { break };
                                            let holder = unsafe {
                                                zun_gc::Obj::from_addr(address as *mut u64)
                                            };
                                            if let Some(getter) = zun_gc::with_current_heap(|heap| {
                                                heap.dynamic_symbol_getter(holder, symbol)
                                            }) {
                                                let call_args =
                                                    self.with_this_arg(getter, object, Vec::new());
                                                match self.invoke_function_value(getter, call_args) {
                                                    Ok(v) => {
                                                        found = v;
                                                        break;
                                                    }
                                                    Err(RunError::Thrown(exception)) => {
                                                        if self.route_exception(
                                                            body,
                                                            stack,
                                                            pc,
                                                            next - size,
                                                            &exception,
                                                        ) {
                                                            return Ok(ArmFlow::Continue);
                                                        }
                                                        return Err(RunError::Thrown(exception));
                                                    }
                                                    Err(error) => return Err(error),
                                                }
                                            }
                                            if let Some(any) = zun_gc::with_current_heap(|heap| {
                                                heap.dynamic_get_symbol(holder, symbol)
                                            }) {
                                                found = Value::Any(any);
                                                break;
                                            }
                                            current = zun_gc::with_current_heap(|heap| {
                                                heap.dynamic_prototype(holder)
                                                    .and_then(|any| any.as_object())
                                            });
                                        }
                                    }
                                    if matches!(found, Value::Void)
                                        && symbol
                                            == zun_core::WellKnownSymbol::Unscopables.id()
                                    {
                                        found = self.inherited_array_unscopables(object);
                                    }
                                    found
                                }
                            }
                        }
                    }
                }
            } else {
                return Err(RunError::BadToken);
            }
        } else if let Some(unit) = self.string_wrapper_unit(object, &key) {
            unit
        } else if let Some(element) = match &key {
            // A canonical index string on an array addresses the element.
            Value::Str(text) => zun_gc::with_current_heap(|heap| {
                let len = heap.array_len(object)?;
                if &**text == "length" {
                    return Some(Value::Float(len as f64, zun_il::NumKind::F64));
                }
                // §10.4.2: only a canonical index below 2^32 - 1 is an element;
                // "4294967295" and up are ordinary string keys, read below.
                let index = zun_core::array_index(text)? as usize;
                Some(if index < len {
                    heap.array_get(object, index)
                        .and_then(|any| Value::unbox_any(any, heap))
                        .unwrap_or(Value::Void)
                } else {
                    Value::Void
                })
            }),
            _ => None,
        } {
            element
        } else if let Value::Str(key) = &key {
            match self.dynamic_member_get(object, key) {
                // `fn["call"]`: inherited from `Function.prototype`.
                Ok(Value::Void)
                    if function_receiver && self.function_prototype_member(key).is_some() =>
                {
                    self.function_prototype_member(key).unwrap_or(Value::Void)
                }
                Ok(Value::Void) if self.native_prototype_method(object, key).is_some() => {
                    self.native_prototype_method(object, key).unwrap_or(Value::Void)
                }
                // An inherited `Object.prototype` method read off a plain
                // dynamic object is a callable function value.
                Ok(Value::Void)
                    if matches!(
                        &**key,
                        "toString"
                            | "toLocaleString"
                            | "valueOf"
                            | "hasOwnProperty"
                            | "isPrototypeOf"
                            | "propertyIsEnumerable"
                    ) && zun_gc::with_current_heap(|heap| {
                        heap.is_dynamic_object(object)
                            && !heap.is_instance_bag(object)
                            && heap.array_len(object).is_none()
                            && crate::collections::inherits_object_prototype(heap, object)
                    }) =>
                {
                    self.object_proto_method_value(key)
                        .unwrap_or(Value::Void)
                }
                Ok(v) => v,
                Err(RunError::Thrown(exception)) => {
                    if self.route_exception(body, stack, pc, next - size, &exception) {
                        return Ok(ArmFlow::Continue);
                    }
                    return Err(RunError::Thrown(exception));
                }
                Err(error) => return Err(error),
            }
        } else if matches!(key, Value::Int(..) | Value::Float(..)) {
            // A numeric computed key: an array index on an array,
            // otherwise the stringified property on a dynamic object
            // (`obj[2]` -> property "2"). Out of range reads undefined.
            zun_gc::with_current_heap(|heap| {
                if let Some(len) = heap.array_len(object) {
                    let index = match &key {
                        Value::Int(n, _) => *n,
                        other => other.as_number() as i64,
                    };
                    if index >= 0 && (index as usize) < len {
                        heap.array_get(object, index as usize)
                            .and_then(|any| Value::unbox_any(any, heap))
                            .unwrap_or(Value::Void)
                    } else {
                        Value::Void
                    }
                } else {
                    heap.dynamic_get(object, &number_index_key(&key))
                        .map(Value::Any)
                        .unwrap_or(Value::Void)
                }
            })
        } else {
            return Err(RunError::BadToken);
        };
        let value = match self.settle_element(object, value) {
            Ok(value) => value,
            Err(RunError::Thrown(exception)) => {
                if self.route_exception(body, stack, pc, next - size, &exception) {
                    return Ok(ArmFlow::Continue);
                }
                return Err(RunError::Thrown(exception));
            }
            Err(error) => return Err(error),
        };
        push(stack, value);
        Ok(ArmFlow::Next)
    }

    #[inline(always)]
    pub(super) fn op_store_dynamic_value(
        &mut self,
        mut stack: &mut Vec<Value>,
        mut pc: &mut usize,
        body: &zun_module::MethodBody<'_>,
        next: usize,
        size: usize,
    ) -> Result<ArmFlow, RunError> {
        let value = pop(stack)?;
        // Box any non-function value for the slot (a primitive or
        // `null` assigned through a computed key, e.g. `o[k] = v`
        // where `v: any = 5.0`, reaches here unboxed).
        let fn_value = match &value {
            Value::Function(handle) => Some(*handle),
            _ => None,
        };
        let any =
            zun_gc::with_current_heap_mut(|heap| value.box_any(heap)).ok_or(RunError::BadToken)?;
        let key = pop(stack)?;
        let key = match key {
            Value::Any(any) if any.as_symbol().is_none() => {
                zun_gc::with_current_heap(|heap| Value::unbox_any(any, heap)).unwrap_or(Value::Void)
            }
            other => other,
        };
        // ToPropertyKey: booleans, null/undefined and objects become
        // their string form (objects run toString first).
        // A Symbol object is a *symbol* key, not its string form: ToPropertyKey
        // keeps a symbol that ToPrimitive produced.
        let key = if let Some(symbol) = match &key {
            Value::Object(obj) => self.symbol_property_key(*obj)?,
            _ => None,
        } {
            Value::Any(zun_core::Any::symbol(symbol))
        } else if matches!(
            key,
            Value::Bool(_) | Value::Null | Value::Void | Value::Object(_) | Value::Function(_)
        ) {
            match self.dyn_to_string(&key) {
                Ok(text) => Value::Str(text.into()),
                Err(RunError::Thrown(exception)) => {
                    if self.route_exception(body, stack, pc, next - size, &exception) {
                        return Ok(ArmFlow::Continue);
                    }
                    return Err(RunError::Thrown(exception));
                }
                Err(error) => return Err(error),
            }
        } else {
            key
        };
        let receiver = pop(stack)?;
        // A user class value: a declared static takes the write in place; any
        // other key becomes an own property kept in the class's expando bag.
        if let (Value::Any(descriptor), Value::Str(name)) = (&receiver, &key) {
            if let Some(rid) = descriptor
                .as_class_descriptor()
                .and_then(|token| self.user_class_rid(token))
            {
                match self.class_static_store(rid, name, &value) {
                    Ok(true) => {
                        push(stack, value);
                        return Ok(ArmFlow::Next);
                    }
                    Ok(false) => {}
                    Err(RunError::Thrown(exception)) => {
                        if self.route_exception(body, stack, pc, next - size, &exception) {
                            return Ok(ArmFlow::Continue);
                        }
                        return Err(RunError::Thrown(exception));
                    }
                    Err(error) => return Err(error),
                }
            }
        }
        // The indices and `length` of a `String` wrapper are read-only: the
        // write is ignored, as on the primitive.
        if let Some(wrapper) = store_receiver(receiver.clone()) {
            if self.string_wrapper_owns_key(wrapper, &key) {
                push(stack, value);
                return Ok(ArmFlow::Next);
            }
        }
        let Some(object) = store_receiver(receiver.clone()) else {
            let concrete = match receiver {
                Value::Any(any) => zun_gc::with_current_heap(|heap| Value::unbox_any(any, heap))
                    .unwrap_or(Value::Void),
                other => other,
            };
            if !matches!(concrete, Value::Null | Value::Void) {
                // A primitive receiver keeps no own property.
                push(stack, value);
                return Ok(ArmFlow::Next);
            }
            // Node names the key being set, here as everywhere else
            // (`a[0] = 1` on a null `a` is `(setting '0')`). This arm left it
            // out, so the dynamic index route said less than the dynamic
            // *member* route five hundred lines above it.
            throw_native_arm!(
                self,
                body,
                stack,
                pc,
                next - size,
                format!(
                    "TypeError: {}",
                    crate::proto_methods::member_access_message(
                        &concrete,
                        &key.display(),
                        true
                    )
                )
            );
        };
        // A typed array receiver: integer-indexed element write.
        if crate::typed_arrays::element_of(object).is_some() {
            match self.typed_view_index_set(object, &key, &value) {
                Ok(true) => {
                    // The assignment expression evaluates to the stored value.
                    push(stack, value);
                    return Ok(ArmFlow::Next);
                }
                Ok(false) => {}
                Err(RunError::Thrown(exception)) => {
                    if self.route_exception(body, stack, pc, next - size, &exception) {
                        return Ok(ArmFlow::Continue);
                    }
                    return Err(RunError::Thrown(exception));
                }
                Err(error) => return Err(error),
            }
        }
        // A number names an element of an array and, as text, a property of
        // anything else: `o[2] = f` is `o["2"] = f`, setters and all.
        let key = match &key {
            Value::Int(..) | Value::Float(..)
                if crate::typed_arrays::element_of(object).is_none()
                    && (names_no_element(&key)
                        || zun_gc::with_current_heap(|heap| heap.array_len(object).is_none())) =>
            {
                Value::Str(number_index_key(&key).into())
            }
            _ => key,
        };
        {
            let key_name: Option<String> = match &key {
                Value::Str(text) => Some(text.to_string()),
                Value::Int(..) | Value::Float(..) => None,
                _ => None,
            };
            let declared = key_name
                .as_deref()
                .and_then(|name| self.instance_declared_member(object, name));
            let refusal = zun_gc::with_current_heap(|heap| {
                if heap.array_len(object).is_some() {
                    if matches!(key, Value::Int(..) | Value::Float(..)) {
                        let index = match &key {
                            Value::Int(n, _) => *n,
                            other => other.as_number() as i64,
                        };
                        if index < 0 {
                            return None;
                        }
                        return heap
                            .array_write_refusal(object, index as usize)
                            .map(|refusal| {
                                integrity::element_refusal_message(refusal).to_owned()
                            });
                    }
                    // A canonical index string addresses the element too.
                    if let Some(index) = key_name.as_deref().and_then(zun_core::array_index) {
                        return heap
                            .array_write_refusal(object, index as usize)
                            .map(|refusal| {
                                integrity::element_refusal_message(refusal).to_owned()
                            });
                    }
                    // A named (non-index) property of an array obeys the
                    // array's integrity level like any other own property.
                    return match key_name.as_deref() {
                        // §10.4.2: index strings returned above, so what is
                        // left (`"4294967295"` included) is a named key.
                        Some(name) if name != "length" => {
                            integrity::named_store_refusal(heap, object, name)
                        }
                        _ => None,
                    };
                }
                if let Value::Any(key_any) = &key {
                    // A symbol key: an own non-writable data property or
                    // function slot refuses the write.
                    let symbol = key_any.as_symbol()?;
                    if heap.is_dynamic_object(object)
                        && heap.dynamic_has_symbol_key(object, symbol)
                        && heap.dynamic_symbol_getter(object, symbol).is_none()
                        && !heap.dynamic_is_symbol_writable(object, symbol)
                    {
                        let label = heap.symbol_description(symbol).unwrap_or("");
                        return Some(format!(
                            "TypeError: Cannot assign to read only property 'Symbol({label})' of object '#<Object>'"
                        ));
                    }
                    return None;
                }
                let name = key_name.as_deref()?;
                match declared {
                    // A declared field of a typed class instance stays writable
                    // until the instance is frozen; a declared setter always runs.
                    Some(true) => heap.dynamic_is_frozen(object).then(|| {
                        format!(
                            "TypeError: Cannot assign to read only property '{name}' of object '#<Object>'"
                        )
                    }),
                    Some(false) => None,
                    None => integrity::named_store_refusal(heap, object, name),
                }
            });
            if let Some(message) = refusal {
                throw_native_arm!(self, body, stack, pc, next - size, message);
            }
        }
        if let Value::Str(name) = &key {
            // `__proto__` is not special on an object that does not inherit
            // the accessor (see the named store).
            if name.as_ref() == "__proto__" && self.chain_ends_at_null(object) {
                zun_gc::with_current_heap_mut(|heap| {
                    let any = value.box_any(heap).unwrap_or_else(zun_core::Any::void);
                    heap.dynamic_define_data(object, "__proto__".to_owned(), any, true, true, true)
                });
                push(stack, value);
                return Ok(ArmFlow::Next);
            }
            match self.store_beyond_own_table(object, name, &value) {
                Ok(StoreTaken::Yes) => {
                    push(stack, value);
                    return Ok(ArmFlow::Next);
                }
                Ok(StoreTaken::GetterOnly) => {
                    throw_native_arm!(self, body, stack, pc, next - size, getter_only(name));
                }
                Ok(StoreTaken::Refused(message)) => {
                    throw_native_arm!(self, body, stack, pc, next - size, message);
                }
                Ok(StoreTaken::No) => {}
                Err(RunError::Thrown(exception)) => {
                    if self.route_exception(body, stack, pc, next - size, &exception) {
                        return Ok(ArmFlow::Continue);
                    }
                    return Err(RunError::Thrown(exception));
                }
                Err(error) => return Err(error),
            }
        }
        // A symbol-keyed accessor with a setter runs it instead of storing.
        if let Value::Any(key_any) = &key {
            if let Some(setter) = key_any
                .as_symbol()
                .and_then(|symbol| self.symbol_setter_lookup(object, symbol))
            {
                let call_args = self.with_this_arg(setter, object, vec![value.clone()]);
                match self.invoke_function_value(setter, call_args) {
                    Ok(_) => {
                        push(stack, value);
                        return Ok(ArmFlow::Next);
                    }
                    Err(RunError::Thrown(exception)) => {
                        if self.route_exception(body, stack, pc, next - size, &exception) {
                            return Ok(ArmFlow::Continue);
                        }
                        return Err(RunError::Thrown(exception));
                    }
                    Err(error) => return Err(error),
                }
            }
        }
        match &key {
            Value::Any(key_any) if key_any.as_symbol().is_some() => {
                let symbol = key_any.as_symbol().expect("symbol key");
                // A proxy's `set` trap takes the write, receiving the symbol
                // itself as the key: `proxy[sym] = v` used to store on the
                // proxy object and never reach the handler.
                if let Some(accepted) =
                    self.proxy_symbol_set(object, symbol, value.clone())?
                {
                    if !accepted {
                        throw_native_arm!(
                            self,
                            body,
                            stack,
                            pc,
                            next - size,
                            "TypeError: 'set' on proxy: trap returned falsish for a symbol property"
                                .to_owned()
                        );
                    }
                    push(stack, value);
                    return Ok(ArmFlow::Next);
                }
                Self::note_symbol_replaced(object);
                zun_gc::with_current_heap_mut(|heap| {
                    if heap.array_len(object).is_some() || heap.regex_source(object).is_some() {
                        heap.ensure_dynamic_entry(object);
                    }
                    // A typed class instance, Map, Set ... keeps a symbol-keyed
                    // property in the table it gains on its first store.
                    integrity::ensure_property_table(heap, object);
                    if let Some(handle) = fn_value {
                        // A function value rides the symbol-function slot.
                        heap.dynamic_set_symbol_function(object, symbol, handle);
                    } else {
                        heap.dynamic_set_symbol(object, symbol, any);
                    }
                });
            }
            Value::Str(key)
                if fn_value.is_some()
                    && zun_gc::with_current_heap(|heap| heap.array_len(object).is_none()) =>
            {
                // A function value rides the object's function slot.
                let handle = fn_value.expect("function value");
                zun_gc::with_current_heap_mut(|heap| {
                    // A receiver with no property table yet gets one: a typed
                    // class instance keeps its declared fields in the fixed
                    // layout, a Map, Set or RegExp gains an expando table.
                    if !heap.is_dynamic_object(object) {
                        if object.has_typed_layout() {
                            heap.ensure_instance_bag(object);
                        } else {
                            heap.ensure_dynamic_entry(object);
                        }
                    }
                    heap.dynamic_set_function(object, key.as_ref().to_owned(), handle);
                });
            }
            Value::Str(key)
                if zun_gc::with_current_heap(|heap| {
                    // An instance that already took an expando is dynamic too,
                    // but its declared fields still live in the fixed layout.
                    (!heap.is_dynamic_object(object) || heap.is_instance_bag(object))
                        && heap.array_len(object).is_none()
                        && object.has_typed_layout()
                }) =>
            {
                // A typed class instance: any name it does not declare
                // becomes an expando.
                zun_gc::with_current_heap_mut(|heap| {
                    heap.ensure_instance_bag(object);
                    heap.dynamic_set(object, key.as_ref().to_owned(), any);
                });
            }
            Value::Str(key) => {
                zun_gc::with_current_heap_mut(|heap| {
                    if let Some(len) = heap.array_len(object) {
                        // A canonical index string addresses the element;
                        // any other string is an expando on the array.
                        if let Ok(index) = key.parse::<usize>() {
                            if index.to_string() == **key && index < u32::MAX as usize {
                                if index >= len {
                                    heap.array_resize(object, index + 1);
                                }
                                heap.array_set(object, index, any);
                                return;
                            }
                        }
                        heap.ensure_dynamic_entry(object);
                    } else if !heap.is_dynamic_object(object) {
                        // A Map, Set, RegExp ...: the write becomes an own
                        // expando property rather than vanishing.
                        heap.ensure_dynamic_entry(object);
                    }
                    heap.dynamic_assign(object, key.as_ref().to_owned(), any);
                });
            }
            Value::Int(..) | Value::Float(..) => {
                // Array index on an array, else a stringified property
                // on a dynamic object (`obj[2] = v` -> property "2").
                // An out-of-range array write is a no-op (fixed-length
                // managed arrays do not auto-extend).
                zun_gc::with_current_heap_mut(|heap| {
                    if heap.array_len(object).is_some() {
                        let index = match &key {
                            Value::Int(n, _) => *n,
                            other => other.as_number() as i64,
                        };
                        if index >= 0 {
                            let len = heap.array_len(object).unwrap_or(0);
                            if index as usize >= len {
                                heap.array_resize(object, index as usize + 1);
                            }
                            heap.array_set(object, index as usize, any);
                        }
                    } else {
                        // A numeric key on a receiver with no property table yet
                        // (a typed class instance, a Map ...) is an expando too.
                        // A typed array never grows an integer-keyed expando: an
                        // out-of-range element write is ignored.
                        if !heap.is_dynamic_object(object)
                            && heap.typed_array_element(object).is_none()
                        {
                            if object.has_typed_layout() {
                                heap.ensure_instance_bag(object);
                            } else {
                                heap.ensure_dynamic_entry(object);
                            }
                        }
                        heap.dynamic_set(object, number_index_key(&key), any);
                    }
                });
            }
            _ => return Err(RunError::BadToken),
        }
        push(stack, value);
        Ok(ArmFlow::Next)
    }
}

/// Where an assignment went, short of an own data property.
pub(crate) enum StoreTaken {
    /// A declared field took the value, or a setter ran.
    Yes,
    /// The property is an inherited accessor with no setter.
    GetterOnly,
    /// A declared field refused the value: it is not of the field's type.
    ///
    /// Carried back rather than raised here, as `GetterOnly` is: the caller
    /// owns the throw machinery, and a `RunError::Native` would be fatal where
    /// this must be an ordinary catchable `TypeError`.
    Refused(String),
    /// Nothing claims the name: it becomes an own property.
    No,
}

fn getter_only(name: &str) -> String {
    format!("TypeError: Cannot set property {name} of #<Object> which has only a getter")
}

impl Interp<'_> {
    /// The method `name` of the built-in prototype of a collection, buffer or
    /// view, as a function value.
    fn native_prototype_method(&self, object: zun_gc::Obj, name: &str) -> Option<Value> {
        let class = zun_gc::with_current_heap(|heap| {
            if heap.map_entries(object).is_some() {
                Some("Map")
            } else if heap.set_values(object).is_some() {
                Some("Set")
            } else if heap.typed_array_element(object).is_some() {
                Some("TypedArray")
            } else if heap.data_view_len(object).is_some() {
                Some("DataView")
            } else if heap.buffer_len(object).is_some() {
                Some("ArrayBuffer")
            } else {
                None
            }
        })?;
        let proto = match class {
            "TypedArray" => Self::typed_array_prototype_singleton(),
            _ => self.builtin_prototype_by_name(class)?,
        };
        zun_gc::with_current_heap(|heap| heap.dynamic_get_function(proto, name)).map(Value::Function)
    }

    /// Whether `object` keeps declared fields in the fixed layout of its class.
    fn is_typed_instance(heap: &zun_gc::Heap, object: zun_gc::Obj) -> bool {
        (!heap.is_dynamic_object(object) || heap.is_instance_bag(object))
            && heap.array_len(object).is_none()
            && object.has_typed_layout()
    }

    /// The part of `object[name] = value` that comes before an own data
    /// property: an own accessor, a declared field, a declared setter, or an
    /// accessor found on the prototype chain.
    pub(crate) fn store_beyond_own_table(
        &mut self,
        object: zun_gc::Obj,
        name: &str,
        value: &Value,
    ) -> Result<StoreTaken, RunError> {
        let (own_accessor, typed_instance, own_data) = zun_gc::with_current_heap(|heap| {
            let typed = Self::is_typed_instance(heap, object);
            (
                heap.dynamic_is_accessor(object, name)
                    .then(|| heap.dynamic_accessor_setter(object, name)),
                typed,
                typed && heap.dynamic_has_own(object, name),
            )
        });
        // `Object.defineProperty(instance, "name", ...)` made an own property
        // of it, which hides the declared field or setter of that name.
        if own_data && own_accessor.is_none() {
            self.sync_declared_member(object, name, value);
            return Ok(StoreTaken::No);
        }
        let setter = match own_accessor {
            // Without a setter the write is dropped.
            Some(None) => return Ok(StoreTaken::Yes),
            Some(setter) => setter,
            None => {
                // A declared `set <name>` accessor takes the write, as the read
                // path resolves `get <name>`; it must never be shadowed by an
                // expando.
                if typed_instance {
                    match self.instance_member_set(object, name, value) {
                        crate::metadata::MemberStore::Stored => return Ok(StoreTaken::Yes),
                        // The declared field refuses the value: a catchable
                        // `TypeError`, never an expando shadowing the slot.
                        crate::metadata::MemberStore::Refused(message) => {
                            return Ok(StoreTaken::Refused(message));
                        }
                        crate::metadata::MemberStore::Unhandled => {}
                    }
                    if self.instance_member_setter_call(object, name, value)? {
                        return Ok(StoreTaken::Yes);
                    }
                }
                // An accessor defined on the class prototype chain
                // (`Object.defineProperty(C.prototype, ...)`), one a
                // native-backed subclass declares, or one on the prototype chain
                // of an ordinary object (an instance of a run-time class).
                let inherited = if typed_instance {
                    self.proto_chain_accessor_setter(object, name)
                } else {
                    Self::native_chain_accessor_setter(object, name)
                        .or_else(|| Self::dynamic_chain_accessor_setter(object, name))
                        .or_else(|| Self::unlinked_accessor_setter(object, name))
                };
                match inherited {
                    None => {
                        if let Some(proxy) = Self::inherited_set_trap(object, name) {
                            if !self.proxy_set_for(proxy, name, value.clone(), object)? {
                                return Ok(StoreTaken::Refused(format!(
                                    "TypeError: 'set' on proxy: trap returned falsish for property '{name}'"
                                )));
                            }
                            return Ok(StoreTaken::Yes);
                        }
                        return Ok(StoreTaken::No);
                    }
                    Some(None) => return Ok(StoreTaken::GetterOnly),
                    Some(setter) => setter,
                }
            }
        };
        if let Some(setter) = setter {
            let argument = match value {
                Value::Function(_) => value.clone(),
                other => zun_gc::with_current_heap_mut(|heap| other.box_any(heap))
                    .map_or_else(|| value.clone(), Value::Any),
            };
            self.invoke_function_value(setter, self.with_this_arg(setter, object, vec![argument]))?;
        }
        Ok(StoreTaken::Yes)
    }
}

impl Interp<'_> {
    /// Whether `method_rid`'s body yields, which is how a generator is
    /// recognized -- there is no metadata flag, so `create_generator` scans for
    /// `Yield` the same way and calls this rather than repeating the walk.
    /// Needed because a generator function is **not** a constructor: once a
    /// `Ty::Function` callee started reaching the runtime construct path,
    /// `new (g as any)()` built an object where node throws a TypeError.
    pub(crate) fn method_yields(&self, method_rid: u32) -> bool {
        let Some(method) = self
            .module
            .tables
            .method_defs
            .get((method_rid as usize).wrapping_sub(1))
        else {
            return false;
        };
        let Ok(body) = crate::read_body(&self.module.code, method.body_offset) else {
            return false;
        };
        let mut offset = 0;
        while offset < body.code.len() {
            let Ok((instruction, size)) = zun_il::decode_one(&body.code[offset..]) else {
                return false;
            };
            if instruction.opcode == zun_il::Opcode::Yield {
                return true;
            }
            offset += size;
        }
        false
    }

    /// Whether `handle` is an arrow function (its closure name carries `@arrow`).
    /// Whether `handle` owns a `prototype` key, which is node's shape: a plain
    /// function and a generator do; an arrow, an async function and a method
    /// shorthand do not. The exclusions are explicit because
    /// `function_is_constructor` does not reject an arrow (that rejection lives
    /// in the construct path) and it *does* reject a generator, which owns one.
    pub(crate) fn function_owns_prototype(&self, handle: zun_core::FunctionHandle) -> bool {
        // A **bound** function owns no `prototype`: `function_is_constructor`
        // answers true for one by an early return, so exclude it here.
        !handle.is_bound()
            && !self.is_arrow_closure(handle)
            && !self.is_method_closure(handle)
            && !self.is_value_helper(handle)
            && (self.is_generator_function(handle)
                || (handle.builtin_method().is_none() && self.method_yields(handle.method_rid()))
                || (self.function_is_constructor(handle)
                    && !self.is_async_function(handle)))
    }

    /// Whether `handle` is the mangled prelude helper that carries a platform
    /// function's value (`parseInt`, the timers). Such a function is not a
    /// constructor and owns no `prototype`, where the helper -- an ordinary
    /// prelude function -- would.
    pub(crate) fn is_value_helper(&self, handle: zun_core::FunctionHandle) -> bool {
        !handle.is_bound()
            && handle.builtin_method().is_none()
            && self
                .module
                .tables
                .method_defs
                .get((handle.method_rid() as usize).wrapping_sub(1))
                .is_some_and(|method| {
                    let name = self.module.strings.get(method.name);
                    let plain = name.split("@this").next().unwrap_or(name);
                    crate::intrinsic_meta::value_helper_public_name(plain).is_some()
                })
    }

    /// Whether `handle` is a `function*` (its declared name carries the
    /// `@generator` marker). Needed beside `method_yields` because a generator
    /// with no `yield` in its body is invisible to that scan.
    pub(crate) fn is_generator_function(&self, handle: zun_core::FunctionHandle) -> bool {
        !handle.is_bound()
            && handle.builtin_method().is_none()
            && self
                .module
                .tables
                .method_defs
                .get((handle.method_rid() as usize).wrapping_sub(1))
                .is_some_and(|method| {
                    self.module.strings.get(method.name).contains("@generator")
                })
    }

    /// Whether `handle` is an `async function` (its declared name carries the
    /// `@async` marker). An async function is not a constructor and owns no
    /// `prototype`, and nothing else at run time distinguishes one: zun
    /// compiles it as a generator, so `method_yields` answers the same for an
    /// async function and a real generator, and an empty body defeats that
    /// scan outright.
    pub(crate) fn is_async_function(&self, handle: zun_core::FunctionHandle) -> bool {
        if handle.is_bound() || handle.builtin_method().is_some() {
            return false;
        }
        let Some(method) = self
            .module
            .tables
            .method_defs
            .get((handle.method_rid() as usize).wrapping_sub(1))
        else {
            return false;
        };
        // The `@async` marker is a closure name's; a declared `async f()` and a
        // class method keep their plain names, so the body's opening
        // instruction stands in -- an async body starts by building its
        // coroutine.
        self.module.strings.get(method.name).contains("@async")
            || crate::read_body(&self.module.code, method.body_offset).is_ok_and(|body| {
                matches!(
                    zun_il::decode_one(body.code),
                    Ok((first, _))
                        if matches!(
                            first.opcode,
                            zun_il::Opcode::AsyncStart | zun_il::Opcode::AsyncGenStart
                        )
                )
            })
    }

    pub(crate) fn is_arrow_closure(&self, handle: zun_core::FunctionHandle) -> bool {
        !handle.is_bound()
            && handle.builtin_method().is_none()
            && self
                .module
                .tables
                .method_defs
                .get((handle.method_rid() as usize).wrapping_sub(1))
                .is_some_and(|method| self.module.strings.get(method.name).contains("@arrow"))
    }

    /// Whether `handle` is an object-literal method shorthand closure (`@method`).
    pub(crate) fn is_method_closure(&self, handle: zun_core::FunctionHandle) -> bool {
        !handle.is_bound()
            && handle.builtin_method().is_none()
            && self
                .module
                .tables
                .method_defs
                .get((handle.method_rid() as usize).wrapping_sub(1))
                .is_some_and(|method| self.module.strings.get(method.name).contains("@method"))
    }

    /// An ordinary function owns a `prototype` object (with a non-enumerable
    /// back-reference `constructor`) from the moment it is created. Functions
    /// here materialise it lazily, on the first read of `fn.prototype`, unless
    /// the script already stored its own value.
    /// `w[i]` on a `String` wrapper object: the code unit at the canonical
    /// index `key`, an own property of the wrapper exactly as on its primitive.
    fn string_wrapper_unit(&mut self, object: zun_gc::Obj, key: &Value) -> Option<Value> {
        let index = match key {
            Value::Int(n, _) if *n >= 0 => *n as usize,
            Value::Float(n, _) if *n >= 0.0 && n.fract() == 0.0 && *n < 4_294_967_295.0 => {
                *n as usize
            }
            Value::Str(text) => text.parse::<usize>().ok().filter(|i| i.to_string() == **text)?,
            _ => return None,
        };
        let text = self.string_wrapper_text(object)?;
        let unit = zun_core::wtf16::encode(&text).nth(index)?;
        Some(Value::Str(zun_core::wtf16::from_units(&[unit]).into()))
    }

    /// Whether `value` is a function value, bare or carried through `any`
    /// (a callable rides in a function-box record there).
    fn is_function_value(value: &Value) -> bool {
        let concrete = match value {
            Value::Any(any) => zun_gc::with_current_heap(|heap| Value::unbox_any(*any, heap)),
            other => Some(other.clone()),
        };
        concrete.is_some_and(|value| {
            matches!(
                zun_gc::with_current_heap(|heap| crate::collections::unbox_function_box(value, heap)),
                Value::Function(_)
            )
        })
    }

    /// `size` of a `Map` / `Set` whose prototype chain was replaced by one
    /// that does not reach the built-in prototype: it is then whatever that
    /// chain says (§10.1.8 [[Get]]), not the native count. `None` when the
    /// native answer applies.
    pub(crate) fn relinked_collection_size(
        &mut self,
        object: zun_gc::Obj,
    ) -> Result<Option<Value>, RunError> {
        let (is_map, is_set, link, own) = zun_gc::with_current_heap(|heap| {
            (
                heap.map_len(object).is_some(),
                heap.set_len(object).is_some(),
                heap.dynamic_prototype(object),
                heap.dynamic_has_own(object, "size")
                    || heap.dynamic_accessor_getter(object, "size").is_some(),
            )
        });
        let Some(mut link) = link.filter(|_| (is_map || is_set) && !own) else {
            return Ok(None);
        };
        let (builtin, wrapper) = if is_map {
            ("Map", "__BuiltinMap")
        } else {
            ("Set", "__BuiltinSet")
        };
        // The prelude wrapper's prototype also stands for the built-in one.
        let ends = [
            self.builtin_prototype_by_name(builtin),
            self.type_rid_of(wrapper)
                .map(|rid| self.class_prototype_object(rid)),
        ]
        .map(|proto| proto.map(|proto| proto.addr() as usize));
        for _ in 0..256 {
            let Some(address) = link.as_object() else {
                break;
            };
            if ends.contains(&Some(address)) {
                return Ok(None);
            }
            let holder = unsafe { zun_gc::Obj::from_addr(address as *mut u64) };
            let (getter, accessor, data, function, next) = zun_gc::with_current_heap(|heap| {
                (
                    heap.dynamic_accessor_getter(holder, "size"),
                    heap.dynamic_is_accessor(holder, "size"),
                    heap.dynamic_get(holder, "size"),
                    heap.dynamic_get_function(holder, "size"),
                    heap.dynamic_prototype(holder),
                )
            });
            if let Some(getter) = getter {
                let args = self.with_this_arg(getter, object, Vec::new());
                return self.invoke_function_value(getter, args).map(Some);
            }
            if accessor {
                break;
            }
            if let Some(found) = data.map(Value::Any).or(function.map(Value::Function)) {
                return Ok(Some(found));
            }
            let Some(next) = next else {
                break;
            };
            link = next;
        }
        Ok(Some(Value::Void))
    }

    /// The static `name` of the user class a constructor record stands for, or
    /// `None` when `record` is no such record or keeps `name` itself.
    pub(crate) fn constructor_record_static(
        &mut self,
        record: zun_gc::Obj,
        name: &str,
    ) -> Result<Option<Value>, RunError> {
        if matches!(name, "prototype" | "length") {
            return Ok(None);
        }
        let token = zun_gc::with_current_heap(|heap| {
            heap.dynamic_class_token(record)
                .filter(|_| !heap.dynamic_has(record, name))
        });
        match token.and_then(|token| self.user_class_rid(token)) {
            Some(rid) => self.class_static_read(rid, name),
            None => Ok(None),
        }
    }

    /// The member `name` a function value inherits from `Function.prototype`:
    /// one of the built-in method values (`call`, `apply`, `bind`, `toString`)
    /// or whatever a program stored there. Read off the prototype object, so a
    /// write to or a `delete` from `Function.prototype` is seen.
    pub(crate) fn function_prototype_member(&self, name: &str) -> Option<Value> {
        let proto = Self::function_prototype_singleton();
        zun_gc::with_current_heap(|heap| {
            if let Some(any) = heap.dynamic_get(proto, name) {
                return Some(Value::Any(any));
            }
            heap.dynamic_get_function(proto, name).map(Value::Function)
        })
    }

    pub(crate) fn ensure_function_prototype(&self, handle: zun_core::FunctionHandle) {
        if handle.builtin_method().is_some() || handle.is_bound() {
            return;
        }
        // A generator function's `prototype` is the shared object keyed by its
        // method rid, so the `g.prototype` read and the generator-creation path
        // land on the same one; it inherits %GeneratorPrototype% and holds no
        // `constructor`, a generator being no constructor.
        let generator = self.is_generator_function(handle)
            || (handle.builtin_method().is_none() && self.method_yields(handle.method_rid()));
        // An arrow function owns no `prototype` (and is not constructible); its
        // closure name carries the `@arrow` marker. Nor does an ordinary method
        // shorthand -- but a *generator* method does (GeneratorMethod creates a
        // generator function object), and without its own one the read walked
        // to `%GeneratorFunction.prototype%` instead.
        if self.is_arrow_closure(handle) || (!generator && self.is_method_closure(handle)) {
            return;
        }
        let bag = crate::function_expando_bag(handle);
        if generator {
            let shared = self.generator_prototype_for(handle.method_rid());
            zun_gc::with_current_heap_mut(|heap| {
                if heap.dynamic_get(bag, "prototype").is_some() {
                    return;
                }
                let any = zun_core::Any::object(shared.addr() as usize);
                heap.dynamic_define_data(bag, "prototype", any, true, false, false);
            });
            return;
        }
        if zun_gc::with_current_heap(|heap| heap.dynamic_get(bag, "prototype").is_some()) {
            return;
        }
        // Nor does a method of a class, static or not. (A closure written in a
        // class body falls in the class's range too.)
        let rid = handle.method_rid();
        let tables = &self.module.tables;
        let method = tables.method_defs.get((rid as usize).wrapping_sub(1));
        let closure =
            method.is_some_and(|method| self.module.strings.get(method.name).starts_with('<'));
        if !closure
            && tables.type_defs.iter().any(|def| (def.method_start..def.method_end).contains(&rid))
        {
            return;
        }
        zun_gc::with_current_heap_mut(|heap| {
            let proto = heap.alloc_dynamic();
            // `F.prototype.constructor === F`, writable, non-enumerable and
            // configurable. A function value does not box into an `Any`, so
            // it is installed as a (non-enumerable) function slot; boxing it
            // here used to yield nothing and leave the property undefined.
            heap.dynamic_set_method(proto, "constructor", handle);
            let proto_any = zun_core::Any::object(proto.addr() as usize);
            heap.dynamic_define_data(bag, "prototype", proto_any, true, false, false);
        });
    }
}

impl Interp<'_> {
    /// Whether the prototype chain from `object` ends at an explicit `null`
    /// rather than at `Object.prototype`.
    ///
    /// Such an object inherits nothing: `o.toString` is `undefined`. Testing
    /// only the object's *own* link missed the case one level down -- an
    /// instance of `class C extends null {}`, whose link is `C.prototype` and
    /// whose chain ends there.
    pub(crate) fn chain_ends_at_null(&self, object: zun_gc::Obj) -> bool {
        let root = Self::object_prototype_singleton();
        let mut current = object;
        for _ in 0..256 {
            if current.addr() == root.addr() {
                return false;
            }
            let link = zun_gc::with_current_heap(|heap| heap.dynamic_prototype(current));
            match link {
                Some(any) if any.tag() == zun_core::AnyTag::Null => return true,
                Some(any) => match any.as_object() {
                    Some(address) => {
                        current = unsafe { zun_gc::Obj::from_addr(address as *mut u64) };
                    }
                    None => return true,
                },
                // No explicit link: the object inherits `Object.prototype`.
                None => return false,
            }
        }
        false
    }
}
