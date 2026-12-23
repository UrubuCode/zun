//! Class construction from descriptors, proxy trap invocation, and promise settler records.
//!
//! Methods moved verbatim out of the collection dispatch module.

use super::*;

impl<'a> Interp<'a> {
    /// Invoke a proxy handler trap, threading its closure environment (if any)
    /// as the leading positional slot and appending `leading` (the target and
    /// the trap-specific operands). Mirrors the dispatch convention of the
    /// `get`/`set`/`has`/`deleteProperty` traps.
    /// Construct an instance of a user class from a runtime class descriptor
    /// token (`USER_CLASS_FLAG | TypeDef rid`) and positional field values: the
    /// runtime twin of `NewObj` (which `new C(...)` lowers to). The value count
    /// may be shorter than the class's field count: trailing slots take the
    /// literal initializer default recorded by `classSetFieldDefault` (non-literal
    /// initializers are not reachable here and make the call fail).
    /// Design boundary: only typed classes are constructible (no
    /// `function.prototype` + `this` model for arbitrary function constructors),
    /// and `newTarget` is approximated by the target class.
    /// Returns the instance boxed as an `Any`.
    pub(crate) fn construct_class_from_descriptor(
        &mut self,
        token: u32,
        values: Vec<Value>,
    ) -> Result<Value, RunError> {
        self.construct_class(token, values, false, None)
    }

    /// [`Self::construct_class_from_descriptor`] for a construction that names
    /// a `new.target` other than the class itself — `Reflect.construct(C, args,
    /// NT)`. It is recorded on the instance before the constructor body runs,
    /// because §13.3.12 makes it readable there (and from an arrow created
    /// there and called afterwards).
    pub(crate) fn construct_class_with_new_target(
        &mut self,
        token: u32,
        values: Vec<Value>,
        new_target: Value,
    ) -> Result<Value, RunError> {
        self.construct_class(token, values, false, Some(new_target))
    }

    /// An instance of one of the runtime's own wrapper classes with its fields
    /// set to `fields`, in order. (Also how a class of another module is built,
    /// whose arguments are its fields; a missing one without default is refused.)
    pub(crate) fn instantiate_with_fields(
        &mut self,
        token: u32,
        fields: Vec<Value>,
    ) -> Result<Value, RunError> {
        self.construct_class(token, fields, true, None)
    }

    fn construct_class(
        &mut self,
        token: u32,
        mut values: Vec<Value>,
        values_are_fields: bool,
        new_target: Option<Value>,
    ) -> Result<Value, RunError> {
        // A realm `Error`-family constructor is backed by its prelude class.
        let token = match self.error_family_rid(token) {
            Some(rid) => zun_natives::USER_CLASS_FLAG | rid,
            None => token,
        };
        if token & zun_natives::USER_CLASS_FLAG == 0 {
            return Err(RunError::Native("TypeError: value is not a constructor".into()));
        }
        let token = zun_metadata::Token::new(
            zun_metadata::TableKind::TypeDef,
            token & !zun_natives::USER_CLASS_FLAG,
        );
        let (field_start, field_count) = self.type_field_range(token)?;
        // A class with a `constructor` (own or inherited): allocate the instance
        // with its recorded defaults and run the constructor on it.
        if let Some(ctor) = self.class_constructor(token.rid()) {
            let kinds: Vec<u8> = (0..field_count as u32)
                .map(|i| self.field_kind_at(field_start + i))
                .collect::<Result<_, _>>()?;
            // Slots without a recorded default stay zeroed (0, false, null,
            // undefined), but for text: handle zero is some other string.
            let defaults: Vec<Option<Value>> = (0..field_count)
                .map(|slot| {
                    let recorded = self.class_field_defaults.get(&(token.rid(), slot as u32));
                    if recorded.is_some() || kinds[slot] != crate::value::FIELD_STRING {
                        return recorded.cloned();
                    }
                    let field = self.module.tables.field_defs.get(field_start as usize + slot - 1)?;
                    let text = match self.module.strings.get(field.name) {
                        "stackFrames" => self.render_stack_trace(),
                        _ => String::new(),
                    };
                    Some(Value::Str(text.into()))
                })
                .collect();
            let obj = zun_gc::with_current_heap_mut(|h| {
                let obj = h.alloc(token.rid(), zun_gc::RuntimeKind::TypedInstance, field_count);
                for (i, value) in defaults.iter().enumerate() {
                    if let Some(value) = value.as_ref().filter(|v| {
                        !matches!(v, Value::Void) || kinds[i] == crate::value::FIELD_ANY
                    }) {
                        // A recorded default came from the field's own
                        // initializer, so it fits; a slot that refused one
                        // keeps its zero rather than aborting.
                        let stored = crate::value::store_field(kinds[i], obj, i, value, h);
                        debug_assert!(stored, "a recorded field default fits its own slot");
                    }
                }
                obj
            });
            self.init_builtin_collection_field(obj);
            // The constructor body allocates and can evacuate the instance; the hooks and
            // the boxed result below must see its relocated address.
            zun_gc::root!(obj = obj);
            // Before the body, so `new.target` reads it (§13.3.12). Only a
            // NewTarget that differs from the class is recorded; otherwise the
            // header type id already is NewTarget, for free.
            if let Some(new_target) = &new_target {
                let same = Self::class_token_of(new_target)
                    .is_some_and(|named| named & !zun_natives::USER_CLASS_FLAG == token.rid());
                if !same {
                    zun_gc::with_current_heap_mut(|heap| match new_target {
                        Value::Function(handle) => {
                            heap.set_new_target_override_function(obj.get(), *handle);
                        }
                        other => {
                            if let Some(any) = other
                                .clone()
                                .box_any(heap)
                                .filter(|any| any.tag() != zun_core::AnyTag::Void)
                            {
                                heap.set_new_target_override(obj.get(), any);
                            }
                        }
                    });
                }
            }
            let mut call_args = Vec::with_capacity(values.len() + 1);
            call_args.push(Value::Object(obj.get()));
            call_args.extend(values);
            let call_args = self.pack_rest_call_args(ctor, call_args);
            let mut call_args = call_args;
            // An omitted trailing parameter is `undefined`, which is both what
            // JS says and what the callee's default-parameter prologue
            // consumes: an explicit `undefined` triggers the default, while
            // `null` does not.
            //
            // This used to pad with `Value::Null`, on the belief that null was
            // the prologue's sentinel. It is not, so a defaulted parameter
            // arrived as `null` (`Reflect.construct(Two, ["X"])` answered
            // `X|null` where node answers `X|D`), and an *optional* parameter
            // with no default -- `constructor(input: any, base?: any)` --
            // leaked the raw `null` into the body, so `URL`'s
            // `if (base !== undefined)` took the base branch and every dynamic
            // `new URL(...)` died with "Invalid URL: null".
            let declared = self
                .module
                .tables
                .method_defs
                .get(ctor as usize - 1)
                .and_then(|method| read_body(&self.module.code, method.body_offset).ok())
                .map_or(call_args.len(), |body| body.param_count as usize);
            while call_args.len() < declared {
                call_args.push(Value::Void);
            }
            let returned = self.call(ctor, call_args, None)?;
            // A constructor that returns another object replaces the instance.
            if let Some(other) = object(&returned) {
                if other.addr() != obj.get().addr() {
                    let boxed = zun_gc::with_current_heap_mut(|heap| Value::Object(other).box_any(heap))
                        .unwrap_or_else(zun_core::Any::null);
                    return Ok(Value::Any(boxed));
                }
            }
            // A native-backed class: the typed object is only the construction
            // shell, and the instance is the native value behind it.
            if let Some(native) = self.adopt_native_shell(obj.get())? {
                return Ok(native);
            }
            let obj = self.run_instance_hooks(obj.get())?;
            let boxed = zun_gc::with_current_heap_mut(|heap| Value::Object(obj).box_any(heap))
                .unwrap_or_else(zun_core::Any::null);
            return Ok(Value::Any(boxed));
        }
        // Without a constructor the arguments mean nothing to the program, as
        // in JS, except for a slot with no default: those take them in order.
        values.truncate(field_count);
        for slot in 0..field_count {
            let default = self.class_field_defaults.get(&(token.rid(), slot as u32)).cloned();
            match (values.get_mut(slot), default) {
                (Some(value), Some(default)) if !values_are_fields => *value = default,
                (Some(_), _) => {}
                (None, None) if values_are_fields => return Err(RunError::BadToken),
                (None, default) => values.push(default.unwrap_or(Value::Void)),
            }
        }
        let kinds: Vec<u8> = (0..field_count as u32)
            .map(|i| self.field_kind_at(field_start + i))
            .collect::<Result<_, _>>()?;
        // `new (C as any)(...)` puts the arguments straight into the declared
        // slots, so one of the wrong type is a `TypeError` here, as it is for
        // `newobj`. Checked before the instance exists, so a refusal cannot
        // leave a half-initialised object behind.
        let misfit = zun_gc::with_current_heap(|h| {
            values
                .iter()
                .enumerate()
                .filter(|(i, value)| {
                    !matches!(value, Value::Void) || kinds[*i] == crate::value::FIELD_ANY
                })
                .find(|(i, value)| {
                    crate::value::slot_fit(kinds[*i], value, h) != crate::value::SlotFit::Fits
                })
                .map(|(i, value)| (i as u32, crate::value::unboxed_slot_value(value, h)))
        });
        if let Some((index, offered)) = misfit {
            return Err(RunError::Native(
                self.field_slot_message(field_start + index, &offered),
            ));
        }
        let obj = zun_gc::with_current_heap_mut(|h| {
            let obj = h.alloc(token.rid(), zun_gc::RuntimeKind::TypedInstance, field_count);
            for (i, value) in values.iter().enumerate() {
                // A typed slot without a value stays zeroed.
                if !matches!(value, Value::Void) || kinds[i] == crate::value::FIELD_ANY {
                    let stored = crate::value::store_field(kinds[i], obj, i, value, h);
                    debug_assert!(stored, "every value fit its slot above");
                }
            }
            obj
        });
        let obj = self.run_instance_hooks(obj)?;
        let boxed = zun_gc::with_current_heap_mut(|heap| Value::Object(obj).box_any(heap))
            .unwrap_or_else(zun_core::Any::null);
        Ok(Value::Any(boxed))
    }

    /// Read every element of a managed array, unboxing each `Any` slot to its
    /// concrete interpreter value.
    pub(crate) fn read_array_values(&self, array: zun_gc::Obj) -> Result<Vec<Value>, RunError> {
        zun_gc::with_current_heap(|heap| {
            let length = heap.array_len(array).ok_or(RunError::BadToken)?;
            let mut values = Vec::with_capacity(length);
            for index in 0..length {
                let any = heap.array_get(array, index).ok_or(RunError::BadToken)?;
                values.push(Value::unbox_any(any, heap).ok_or(RunError::BadToken)?);
            }
            Ok(values)
        })
    }

    /// Resolve a function value and positional arguments to the concrete target
    /// method RID and the final argument vector, peeling a `bind` chain (each
    /// bound record prepends its recorded `[thisArg, ...partial]`) and threading
    /// the target closure environment (if any) as the leading slot. Shared by
    /// `apply`, `bind`-chain calls, and the bound-function path of `CallIndirect`.
    /// Build a `Promise.withResolvers` settler: a bound-function handle over a
    /// record naming the promise and the settle mode. It is callable like any
    /// function value, but is dispatched natively (see [`Self::settler_of`] /
    /// the interception in [`Self::invoke_function_value`] and `CallIndirect`),
    /// not through a method body.
    pub(crate) fn make_promise_settler(
        &mut self,
        promise: zun_gc::Obj,
        mode: f64,
    ) -> zun_core::FunctionHandle {
        // Defensive: allocating the record never collects by itself (only the dispatch loop
        // polls the GC budget), so the promise cannot move before it is read.
        zun_gc::root!(promise = promise);
        let record = zun_gc::with_current_heap_mut(|heap| {
            let record = heap.alloc_dynamic();
            heap.dynamic_set(record, "__settleMode", zun_core::Any::float(mode));
            heap.dynamic_set(
                record,
                "__settlePromise",
                zun_core::Any::object(promise.get().addr() as usize),
            );
            record
        });
        zun_core::FunctionHandle::new_bound(record.addr() as usize)
    }

    /// If `handle` is a `withResolvers` settler, return the promise it settles
    /// and its mode (`SETTLE_RESOLVE` / `SETTLE_REJECT`). A settler is a bound
    /// handle whose record carries `__settleMode`; an ordinary `bind` record
    /// carries `__target` instead, so the two never collide.
    pub(crate) fn settler_of(
        &self,
        handle: zun_core::FunctionHandle,
    ) -> Option<(zun_gc::Obj, f64)> {
        if !handle.is_bound() {
            return None;
        }
        let record = unsafe { zun_gc::Obj::from_addr(handle.environment()? as *mut u64) };
        zun_gc::with_current_heap(|heap| {
            let mode = heap.dynamic_get(record, "__settleMode")?.as_float()?;
            let promise = heap.dynamic_get(record, "__settlePromise")?.as_object()?;
            let promise = unsafe { zun_gc::Obj::from_addr(promise as *mut u64) };
            Some((promise, mode))
        })
    }

    /// Run a `withResolvers` settler: `resolve(v)` fulfils the promise with `v`;
    /// `reject(e)` rejects it with `e` (a first-class reason when `e` is an
    /// object/boxed value, else its string message). Returns `undefined`, like
    /// the JS resolver functions.
    pub(crate) fn invoke_promise_settler(
        &mut self,
        promise: zun_gc::Obj,
        mode: f64,
        mut args: Vec<Value>,
    ) -> Result<Value, RunError> {
        if mode >= 100.0 {
            // An `Object.prototype` method value: `valueOf` answers the receiver
            // object, the predicates answer false, the string forms the tag.
            let index = mode as usize - 100;
            let name = crate::OBJECT_PROTO_METHODS.get(index).copied().ok_or(RunError::BadToken)?;
            return self.call_object_prototype_method(name, Value::Object(promise), args);
        }
        let value = if args.is_empty() {
            Value::Void
        } else {
            args.remove(0)
        };
        if mode == SETTLE_REJECT {
            match &value {
                // An object/boxed reason is carried first-class; a plain string
                // keeps the string surface.
                Value::Str(message) => {
                    self.settle_promise_reject(promise, message.to_string());
                }
                other => {
                    let reason = zun_gc::with_current_heap_mut(|heap| other.clone().box_any(heap))
                        .unwrap_or_else(zun_core::Any::null);
                    let message = value_to_error_string(other);
                    self.settle_promise_reject_value(promise, reason, message);
                }
            }
        } else {
            // Resolving with a Promise adopts it (chaining, not wrapping): the
            // settled promise tracks the adopted one. Any other value fulfils
            // directly. Generic (non-Promise) thenables are not yet detected —
            // only managed Promise adoption is handled here.
            self.settle_target_with(promise, value);
        }
        Ok(Value::Void)
    }


    /// Whether `target` is an unbound function marked `@this`: it declares or
    /// reads a receiver as its hidden first parameter. Both a closure
    /// (`<closure@N@this>`) and a declaration (`name@this`) carry the marker;
    /// asking for the closure spelling alone shifted every argument of a
    /// declaration called through `any`.
    pub(crate) fn handle_declares_this(&self, target: zun_core::FunctionHandle) -> bool {
        if target.is_bound() || target.builtin_method().is_some() {
            return false;
        }
        self.method_declares_this(target.method_rid())
    }

    /// Whether a function value receives the `this` argument of `apply` /
    /// `bind` as its leading parameter: an unbound function marked `@this`, a
    /// class instance method and a receiver-taking built-in. Every other callee
    /// has no receiver slot and ignores `this`, however few arguments it is
    /// given; guessing from the argument count put the receiver in the first
    /// parameter of `Reflect.apply(f, obj, [1])` when `f` declared two.
    pub(crate) fn handle_takes_this(&self, target: zun_core::FunctionHandle) -> bool {
        if target.is_bound() {
            return false;
        }
        target.builtin_method().is_some_and(|kind| kind >= 16)
            || self.handle_declares_this(target)
            || self.method_rid_is_instance_method(target.method_rid())
    }

    pub(crate) fn resolve_call_target(
        &self,
        handle: zun_core::FunctionHandle,
        call_args: Vec<Value>,
    ) -> Result<(u32, Vec<Value>), RunError> {
        let (handle, call_args) = self.unwrap_bound_chain(handle, call_args)?;
        Ok(Self::finish_call_target(handle, call_args))
    }

    /// The record behind a bound handle.
    fn bound_record(handle: zun_core::FunctionHandle) -> Option<zun_gc::Obj> {
        if !handle.is_bound() {
            return None;
        }
        Some(unsafe { zun_gc::Obj::from_addr(handle.environment()? as *mut u64) })
    }

    /// The function a bound handle was bound from, unless that was a class.
    fn bound_target(handle: zun_core::FunctionHandle) -> Option<zun_core::FunctionHandle> {
        let record = Self::bound_record(handle)?;
        zun_gc::with_current_heap(|heap| heap.dynamic_get_function(record, "__target"))
    }

    /// The class descriptor token `handle` was bound from. A class is not a
    /// function handle, so its record carries `__targetClass` for `__target`.
    pub(crate) fn bound_target_class(handle: zun_core::FunctionHandle) -> Option<u32> {
        let record = Self::bound_record(handle)?;
        zun_gc::with_current_heap(|heap| heap.dynamic_get(record, "__targetClass"))
            .and_then(|any| any.as_class_descriptor())
    }

    /// The bound list (`[thisArg, ...partial]`) of one bound handle.
    fn bound_list(handle: zun_core::FunctionHandle) -> Result<Vec<Value>, RunError> {
        let record = Self::bound_record(handle).ok_or(RunError::BadToken)?;
        zun_gc::with_current_heap(|heap| {
            let array = heap
                .dynamic_get(record, "__args")
                .and_then(|any| any.as_object())
                .ok_or(RunError::BadToken)?;
            let array = unsafe { zun_gc::Obj::from_addr(array as *mut u64) };
            let length = heap.array_len(array).ok_or(RunError::BadToken)?;
            let mut bound = Vec::with_capacity(length);
            for index in 0..length {
                let any = heap.array_get(array, index).ok_or(RunError::BadToken)?;
                let value = Value::unbox_any(any, heap).ok_or(RunError::BadToken)?;
                // A function-typed partial argument was stored as a
                // `functionBox` wrapper (functions do not box into `Any`);
                // restore the callable before it is threaded as an argument.
                bound.push(unbox_function_box(value, heap));
            }
            Ok(bound)
        })
    }

    /// The class at the bottom of a bound chain, with the arguments the chain
    /// prepends to a construction (§10.4.1.2: every `thisArg` is discarded).
    /// `None` when the chain ends in a function.
    pub(crate) fn bound_class(
        mut handle: zun_core::FunctionHandle,
    ) -> Option<(u32, Vec<Value>)> {
        let mut partial: Vec<Value> = Vec::new();
        while handle.is_bound() {
            let mut level = Self::bound_list(handle).ok()?;
            if !level.is_empty() {
                level.remove(0);
            }
            level.append(&mut partial);
            partial = level;
            if let Some(token) = Self::bound_target_class(handle) {
                return Some((token, partial));
            }
            handle = Self::bound_target(handle)?;
        }
        None
    }

    /// `new` on a bound class, for the natives handed `[callee, argsArray]`.
    /// `None` when the callee is anything else.
    pub(crate) fn construct_if_bound_class(
        &mut self,
        args: &[Value],
    ) -> Option<Result<Value, RunError>> {
        let Ok(Value::Function(handle)) = unbox_arg(args.first()?) else {
            return None;
        };
        let (token, mut values) = Self::bound_class(handle)?;
        let array = object(args.get(1)?)?;
        Some(self.read_array_values(array).and_then(|rest| {
            values.extend(rest);
            self.construct_class_from_descriptor(token, values)
        }))
    }

    /// Unwrap a chain of bound functions down to the first non-bound target,
    /// prepending each level's bound arguments. The target may be a built-in
    /// method value (`Function.prototype.bind.bind(f)`), which has no method
    /// to dispatch to and is invoked as a value instead.
    pub(crate) fn unwrap_bound_chain(
        &self,
        mut handle: zun_core::FunctionHandle,
        mut call_args: Vec<Value>,
    ) -> Result<(zun_core::FunctionHandle, Vec<Value>), RunError> {
        while handle.is_bound() {
            if Self::bound_target_class(handle).is_some() {
                return Err(RunError::Native(
                    "TypeError: Class constructor cannot be invoked without 'new'".into(),
                ));
            }
            let target = Self::bound_target(handle).ok_or(RunError::BadToken)?;
            let prepended = Self::bound_list(handle)?;
            // The first bound argument is `thisArg`; a target that has no
            // receiver parameter (a plain function, or another bound
            // function) ignores it.
            let mut prepended = prepended;
            let takes_this = self.handle_takes_this(target);
            if !takes_this && !prepended.is_empty() {
                prepended.remove(0);
            }
            let mut combined = prepended;
            combined.append(&mut call_args);
            call_args = combined;
            handle = target;
        }
        Ok((handle, call_args))
    }

    /// The method and final argument list for a non-bound call target: a
    /// closure receives its environment as the leading argument.
    pub(crate) fn finish_call_target(
        handle: zun_core::FunctionHandle,
        call_args: Vec<Value>,
    ) -> (u32, Vec<Value>) {
        let final_args = if let Some(address) = handle.environment() {
            let environment = unsafe { zun_gc::Obj::from_addr(address as *mut u64) };
            let mut args = Vec::with_capacity(call_args.len() + 1);
            args.push(Value::Object(environment));
            args.extend(call_args);
            args
        } else {
            call_args
        };
        (handle.method_rid(), final_args)
    }
}
