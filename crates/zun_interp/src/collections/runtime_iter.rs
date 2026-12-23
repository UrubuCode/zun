//! Iterator protocol, generator, dynamic member-get, and function-invocation helpers.
//!
//! Methods moved verbatim out of the collection dispatch module.

use super::*;

impl<'a> Interp<'a> {
    /// ECMAScript `GetIterator(source)`: resolve the iterator object that drives
    /// a for-of / spread / collection-constructor over `source`.
    ///
    /// A built-in iterator object drives itself; a raw array/set/map is wrapped
    /// in the matching built-in iterator; a user value implementing
    /// `[Symbol.iterator]` (an object literal's symbol-function slot or a typed
    /// class's computed-symbol method) has it invoked to produce the iterator.
    pub(crate) fn resolve_iterator(
        &mut self,
        source: zun_gc::Obj,
    ) -> Result<zun_gc::Obj, RunError> {
        let iterator_id = zun_core::WellKnownSymbol::Iterator.id();
        let is_builtin_iter = zun_gc::with_current_heap(|heap| {
            heap.array_iterator_done(source).is_some()
                || heap.set_iterator_done(source).is_some()
                || heap.map_iterator_done(source).is_some()
        });
        if is_builtin_iter
            || zun_gc::with_current_heap(|heap| heap.generator_state(source).is_some())
        {
            return Ok(source);
        }
        if let Some(target) = zun_gc::with_current_heap(|heap| heap.proxy_target(source)) {
            return self.proxy_iterator(source, target);
        }
        if zun_gc::with_current_heap(|heap| {
            heap.array_len(source).is_some()
                && heap
                    .dynamic_get_symbol_function(source, iterator_id)
                    .is_none()
        }) {
            return zun_gc::with_current_heap_mut(|heap| heap.alloc_array_iterator(source))
                .ok_or(RunError::BadToken);
        }
        // A typed array walks its live elements unless an own `@@iterator`
        // shadows the built-in one, which the generic lookup below then runs
        // (or refuses, when it is not callable).
        if zun_gc::with_current_heap(|heap| heap.typed_array_element(source).is_some())
            && crate::typed_dyn::own_view_iterator(source).is_none()
        {
            return crate::typed_dyn::alloc_view_iterator(source, 0);
        }
        // An own `@@iterator` (even `undefined`) shadows the built-in one of a
        // Set or Map; the generic `GetMethod` below then reads it.
        let shadowed =
            zun_gc::with_current_heap(|heap| heap.dynamic_has_symbol_key(source, iterator_id));
        if !shadowed && zun_gc::with_current_heap(|heap| heap.set_values(source)).is_some() {
            return zun_gc::with_current_heap_mut(|heap| heap.alloc_set_iterator(source))
                .ok_or(RunError::BadToken);
        }
        if !shadowed && zun_gc::with_current_heap(|heap| heap.map_entries(source)).is_some() {
            return zun_gc::with_current_heap_mut(|heap| heap.alloc_map_iterator(source))
                .ok_or(RunError::BadToken);
        }
        // A `new String("..")` wrapper iterates its primitive by code point.
        if self.json_class_name(source) == "StringObject" {
            if let Some(Value::Str(text)) = self
                .instance_member_get(source, "value")?
                .map(|inner| match inner {
                    Value::Any(any) => zun_gc::with_current_heap(|heap| Value::unbox_any(any, heap))
                        .unwrap_or(Value::Void),
                    other => other,
                })
            {
                let made = self
                    .call_managed_collection("stringIteratorNew", &[Value::Str(text)])?;
                return object(&made).ok_or(RunError::BadToken);
            }
        }
        let handle = self.iteration_method(source, iterator_id)?;
        let Some(handle) = handle else {
            // An object inheriting from an array iterates the inherited elements
            // (`Array.prototype[Symbol.iterator]` reads `length` through the chain).
            let mut cursor = source;
            for _ in 0..64 {
                let Some(parent) = zun_gc::with_current_heap(|heap| {
                    heap.dynamic_prototype(cursor)
                        .and_then(|any| any.as_object())
                        .map(|a| unsafe { zun_gc::Obj::from_addr(a as *mut u64) })
                }) else {
                    break;
                };
                if zun_gc::with_current_heap(|heap| heap.array_len(parent).is_some()) {
                    return zun_gc::with_current_heap_mut(|heap| heap.alloc_array_iterator(parent))
                        .ok_or(RunError::BadToken);
                }
                cursor = parent;
            }
            return Err(RunError::Native("TypeError: value is not iterable".into()));
        };
        let mut call_args = self.with_this_arg(handle, source, Vec::new());
        // `with_this_arg` prepends the receiver for an `@this` closure and for a
        // declared accessor. A class **instance method** also takes its receiver
        // as the first parameter, but by the method's own metadata rather than by
        // a name marker -- and one can land here now that `[Symbol.iterator]`
        // may be registered as an alias of a named method (WebIDL `iterable<>`).
        // Without this the method ran with `this` unset, which aborted the
        // engine rather than raising.
        if call_args.is_empty()
            && !handle.is_bound()
            && handle.builtin_method().is_none()
            && handle.generator_method().is_none()
            && self.method_rid_is_instance_method(handle.method_rid())
        {
            call_args.push(Value::Object(source));
        }
        let result = self.invoke_function_value(handle, call_args)?;
        object(&result).ok_or_else(|| {
            RunError::Native("TypeError: [Symbol.iterator]() did not return an object".into())
        })
    }

    /// `GetIterator` of a proxy (§7.4.2): `@@iterator` is read through
    /// `[[Get]]` and called with the proxy as `this`, so the traps observe the
    /// read and a method needing its receiver's internal slot rejects the proxy.
    fn proxy_iterator(
        &mut self,
        proxy: zun_gc::Obj,
        target: zun_gc::Obj,
    ) -> Result<zun_gc::Obj, RunError> {
        // A proxy's target exists before the proxy does: the walk is finite.
        let mut inner = target;
        while let Some(next) = zun_gc::with_current_heap(|heap| heap.proxy_target(inner)) {
            inner = next;
        }
        // `%TypedArray%.prototype[Symbol.iterator]` requires a real typed array
        // receiver: called on the proxy it throws, it does not unwrap.
        if zun_gc::with_current_heap(|heap| heap.typed_array_element(inner).is_some()) {
            return Err(RunError::Native("TypeError: this is not a typed array.".into()));
        }
        zun_gc::root!(proxy = proxy);
        zun_gc::root!(target = target);
        zun_gc::root!(inner = inner);
        let iterator_id = zun_core::WellKnownSymbol::Iterator.id();
        let key = crate::property_ops::PropKey::Sym(iterator_id);
        let method = self.proxy_get(proxy.get(), &key, Value::Object(proxy.get()))?;
        match crate::proto_methods::proto_concrete(method) {
            Value::Void => {
                // Forwarding finds no own data symbol, which stands for the
                // inherited method. An array's is `values`.
                if zun_gc::with_current_heap(|heap| heap.array_len(inner.get()).is_some()) {
                    return self.proxy_values_iterator(proxy.get());
                }
                // §24.1.3.12, §24.2.4.17: a Map's and a Set's need
                // `[[MapData]]` / `[[SetData]]`, which a proxy has not.
                let builtin_collection = zun_gc::with_current_heap(|heap| {
                    (heap.map_entries(inner.get()).is_some()
                        || heap.set_values(inner.get()).is_some())
                        && !heap.dynamic_has_symbol_key(inner.get(), iterator_id)
                }) && self.class_symbol_method(inner.get(), iterator_id).is_none();
                if builtin_collection {
                    return Err(RunError::Native(
                        "TypeError: Method called on incompatible receiver".into(),
                    ));
                }
                self.resolve_iterator(target.get())
            }
            Value::Function(handle)
                if handle.builtin_method() == crate::intrinsic_meta::array_values_kind() =>
            {
                self.proxy_values_iterator(proxy.get())
            }
            Value::Function(handle)
                if matches!(
                    handle.builtin_method(),
                    Some(
                        crate::property_ops::BUILTIN_MAP_ITERATOR
                            | crate::property_ops::BUILTIN_SET_ITERATOR
                    )
                ) && !handle.is_bound() =>
            {
                Err(RunError::Native(
                    "TypeError: Method called on incompatible receiver".into(),
                ))
            }
            Value::Function(handle) => {
                let mut args = self.with_this_arg(handle, proxy.get(), Vec::new());
                // A class instance method takes its receiver first by its own
                // metadata rather than by a name marker.
                if args.is_empty()
                    && !handle.is_bound()
                    && handle.builtin_method().is_none()
                    && handle.generator_method().is_none()
                    && self.method_rid_is_instance_method(handle.method_rid())
                {
                    args.push(Value::Object(proxy.get()));
                }
                let result = self.invoke_function_value(handle, args)?;
                object(&result).ok_or_else(|| {
                    RunError::Native(
                        "TypeError: [Symbol.iterator]() did not return an object".into(),
                    )
                })
            }
            _ => Err(RunError::Native("TypeError: value is not iterable".into())),
        }
    }

    /// Call the typed class instance's own method `name` (virtual dispatch, the
    /// instance as receiver) when `it` is a typed instance that declares it. A
    /// typed instance carries its methods in the class vtable, not as dynamic
    /// properties, so the dynamic member read used for plain objects cannot see
    /// them. `None` means `it` is not a typed instance or has no such method.
    pub(crate) fn typed_method_call(
        &mut self,
        it: zun_gc::Obj,
        name: &str,
    ) -> Result<Option<Value>, RunError> {
        let typed = zun_gc::with_current_heap(|heap| {
            !(heap.is_dynamic_object(it) && !heap.is_instance_bag(it))
                && heap.array_len(it).is_none()
        });
        if !typed {
            return Ok(None);
        }
        let Some(rid) = self.instance_method_rid(it, name) else {
            return Ok(None);
        };
        let args = self.pack_rest_call_args(rid, vec![Value::Object(it)]);
        let result = if self.method_contains_yield(rid) {
            self.create_generator(rid, &args)?
        } else {
            self.call(rid, args, None)?
        };
        Ok(Some(result))
    }

    /// Advance a resolved iterator object once, returning `(value, done)`. A
    /// built-in iterator advances through its native cursor; a user iterator has
    /// its `next()` method called and the `{ value, done }` result read back.
    pub(crate) fn protocol_step(&mut self, it: zun_gc::Obj) -> Result<(Value, bool), RunError> {
        if zun_gc::with_current_heap(|heap| heap.generator_state(it).is_some()) {
            // `generatorIteratorDone` can run managed code and evacuate the
            // generator; the `Next` call must see its relocated address.
            zun_gc::root!(it = it);
            let finished =
                self.call_managed_collection("generatorIteratorDone", &[Value::Object(it.get())])?;
            if matches!(finished, Value::Bool(true)) {
                return Ok((Value::Void, true));
            }
            let value =
                self.call_managed_collection("generatorIteratorNext", &[Value::Object(it.get())])?;
            return Ok((value, false));
        }
        if let Some(done) = zun_gc::with_current_heap(|heap| heap.array_iterator_done(it)) {
            if zun_gc::with_current_heap(|heap| heap.array_iterator_out_of_bounds(it)) {
                return Err(crate::typed_dyn::detached_iteration_error());
            }
            if done {
                zun_gc::with_current_heap_mut(|heap| heap.array_iterator_complete(it));
                return Ok((Value::Void, true));
            }
            let value = zun_gc::with_current_heap_mut(|heap| heap.array_iterator_next(it))
                .and_then(|any| zun_gc::with_current_heap(|heap| Value::unbox_any(any, heap)))
                .unwrap_or(Value::Void);
            return Ok((value, false));
        }
        if let Some(done) =
            zun_gc::with_current_heap_mut(|heap| heap.set_iterator_done_latching(it))
        {
            if done {
                return Ok((Value::Void, true));
            }
            let value = zun_gc::with_current_heap_mut(|heap| heap.set_iterator_next(it))
                .and_then(|any| zun_gc::with_current_heap(|heap| Value::unbox_any(any, heap)))
                .unwrap_or(Value::Void);
            return Ok((value, false));
        }
        if let Some(done) =
            zun_gc::with_current_heap_mut(|heap| heap.map_iterator_done_latching(it))
        {
            if done {
                return Ok((Value::Void, true));
            }
            let value = zun_gc::with_current_heap_mut(|heap| heap.map_iterator_step(it))
                .and_then(|any| zun_gc::with_current_heap(|heap| Value::unbox_any(any, heap)))
                .unwrap_or(Value::Void);
            return Ok((value, false));
        }
        if zun_gc::with_current_heap(|heap| heap.dynamic_has(it, "$ih")) {
            return self.iter_step(it);
        }
        // `iter_method` can run a getter and evacuate `it` before it is `this`.
        zun_gc::root!(it = it);
        let result = match self.typed_method_call(it.get(), "next")? {
            Some(result) => result,
            None => {
                let mut next =
                    zun_gc::with_current_heap(|heap| heap.dynamic_get_function(it.get(), "next"));
                if next.is_none() {
                    next = self.iter_method(it.get(), "next")?;
                }
                let Some(next) = next else {
                    return Err(RunError::Native(
                        "TypeError: iterator has no next() method".into(),
                    ));
                };
                let next_args = self.with_this_arg(next, it.get(), Vec::new());
                self.invoke_function_value(next, next_args)?
            }
        };
        let Some(result_obj) = object(&result) else {
            return Err(RunError::Native(
                "TypeError: iterator.next() did not return an object".into(),
            ));
        };
        let done = zun_gc::with_current_heap(|heap| {
            heap.dynamic_get(result_obj, "done")
                .and_then(|any| Value::unbox_any(any, heap))
                .map(|value| is_truthy(&value, heap))
                .unwrap_or(false)
        });
        if done {
            return Ok((Value::Void, true));
        }
        let value = zun_gc::with_current_heap(|heap| {
            heap.dynamic_get(result_obj, "value")
                .and_then(|any| Value::unbox_any(any, heap))
        })
        .unwrap_or(Value::Void);
        Ok((value, false))
    }

    /// Build the look-ahead wrapper that backs the generic for-of protocol path
    /// (`generatorIterator*` over a non-generator). It carries the resolved
    /// iterator (`__zun_it`) plus a one-slot cache (`__zun_cur` / `__zun_done` /
    /// `__zun_has`) so the desugared `done`/`next` pair reads one lookahead.
    pub(crate) fn protocol_iterator_new(&mut self, source: zun_gc::Obj) -> Result<Value, RunError> {
        let it = self.resolve_iterator(source)?;
        // Defensive: allocating the wrapper never collects by itself, so the iterator cannot
        // move between `resolve_iterator` (which can, via a user `[Symbol.iterator]()`) and
        // the store below.
        zun_gc::root!(it = it);
        let wrapper = zun_gc::with_current_heap_mut(|heap| {
            let wrapper = heap.alloc_dynamic();
            heap.dynamic_set(
                wrapper,
                "__zun_it",
                zun_core::Any::object(it.get().addr() as usize),
            );
            wrapper
        });
        Ok(Value::Object(wrapper))
    }

    /// IteratorClose for a real generator: resume the suspended frame as a
    /// `return()` completion so its `finally` clauses run, then mark it done.
    pub(crate) fn close_generator(
        &mut self,
        generator: zun_gc::Obj,
        throwing: bool,
    ) -> Result<Value, RunError> {
        let mut state = zun_gc::with_current_heap_mut(|heap| heap.generator_state_take(generator))
            .ok_or(RunError::BadToken)?;
        let saved = if state.done { None } else { state.frame.take() };
        state.has_current = false;
        state.current = zun_core::Any::void();
        let Some(saved) = saved else {
            state.done = true;
            zun_gc::with_current_heap_mut(|heap| heap.generator_state_set(generator, state));
            return Ok(Value::Bool(true));
        };
        let locals = zun_gc::with_current_heap(|heap| {
            saved
                .locals
                .iter()
                .map(|value| gen_unbox(*value, heap))
                .collect::<Option<Vec<_>>>()
        })
        .ok_or(RunError::BadToken)?;
        let stack = zun_gc::with_current_heap(|heap| {
            saved
                .eval_stack
                .iter()
                .map(|value| gen_unbox(*value, heap))
                .collect::<Option<Vec<_>>>()
        })
        .ok_or(RunError::BadToken)?;
        let mut frame = ExecutionFrame::new(state.method_rid, locals);
        frame.pc = saved.pc;
        frame.stack = stack;
        // Mark done first so re-entrant calls see a finished generator.
        state.done = true;
        zun_gc::with_current_heap_mut(|heap| heap.generator_state_set(generator, state));
        // Keep-alive: `resume_suspended` runs the `finally` blocks and can collect, but the
        // generator is not read after it.
        zun_gc::root!(generator = generator);
        crate::unwind::GENERATOR_RETURN_PENDING.with(|flag| flag.set(true));
        let outcome = self.resume_suspended(frame);
        crate::unwind::GENERATOR_RETURN_PENDING.with(|flag| flag.set(false));
        match outcome {
            ExecutionOutcome::Thrown(value) if crate::unwind::is_generator_return(&value) => {
                Ok(Value::Bool(true))
            }
            ExecutionOutcome::Thrown(value) if !throwing => Err(RunError::Thrown(value)),
            ExecutionOutcome::Fault(error) => Err(error),
            _ => Ok(Value::Bool(true)),
        }
    }

    /// The `done` side of the protocol for-of path: prefetch the next value into
    /// the wrapper's cache (unless one is already pending or the iterator is
    /// exhausted) and report whether iteration is complete.
    pub(crate) fn protocol_done(&mut self, wrapper: zun_gc::Obj) -> Result<Value, RunError> {
        // `protocol_step` below runs user or generator code and can evacuate the
        // wrapper; the cache slots are written to its relocated address.
        zun_gc::root!(wrapper = wrapper);
        let has = zun_gc::with_current_heap(|heap| {
            heap.dynamic_get(wrapper.get(), "__zun_has")
                .and_then(|any| any.as_bool())
        })
        .unwrap_or(false);
        let done_cached = zun_gc::with_current_heap(|heap| {
            heap.dynamic_get(wrapper.get(), "__zun_done")
                .and_then(|any| any.as_bool())
        })
        .unwrap_or(false);
        if has || done_cached {
            return Ok(Value::Bool(done_cached));
        }
        let it = zun_gc::with_current_heap(|heap| {
            heap.dynamic_get(wrapper.get(), "__zun_it")
                .and_then(|any| any.as_object())
        })
        .map(|address| unsafe { zun_gc::Obj::from_addr(address as *mut u64) })
        .ok_or(RunError::BadToken)?;
        let (value, done) = self.protocol_step(it)?;
        let boxed = if done {
            zun_core::Any::void()
        } else {
            zun_gc::with_current_heap_mut(|heap| value.box_any(heap))
                .unwrap_or_else(zun_core::Any::null)
        };
        zun_gc::with_current_heap_mut(|heap| {
            heap.dynamic_set(wrapper.get(), "__zun_cur", boxed);
            heap.dynamic_set(wrapper.get(), "__zun_done", zun_core::Any::bool(done));
            heap.dynamic_set(wrapper.get(), "__zun_has", zun_core::Any::bool(true));
        });
        Ok(Value::Bool(done))
    }

    /// The `next` side of the protocol for-of path: hand back the value the
    /// matching `protocol_done` prefetched and clear the cache slot.
    pub(crate) fn protocol_next(&mut self, wrapper: zun_gc::Obj) -> Result<Value, RunError> {
        let current = zun_gc::with_current_heap(|heap| {
            heap.dynamic_get(wrapper, "__zun_cur")
                .and_then(|any| Value::unbox_any(any, heap))
        })
        .unwrap_or(Value::Void);
        zun_gc::with_current_heap_mut(|heap| {
            heap.dynamic_set(wrapper, "__zun_has", zun_core::Any::bool(false));
        });
        Ok(current)
    }

    /// Invoke a generator method value (`gen.next` / `gen.return` / `gen.throw`)
    /// obtained by reading the property off a generator object.
    /// Allocate a fresh `{ value, done }` iterator-result object.
    pub(crate) fn make_iter_result(&mut self, value: Value, done: bool) -> Value {
        let boxed = zun_gc::with_current_heap_mut(|heap| value.box_any(heap))
            .unwrap_or_else(zun_core::Any::void);
        // Defensive: `alloc_dynamic` never collects by itself, so the boxed value cannot
        // move before it is stored; the guard carries an `Option` because the value is only
        // sometimes an object.
        let value_object = boxed
            .as_object()
            .map(|address| unsafe { zun_gc::Obj::from_addr(address as *mut u64) });
        zun_gc::root!(value_root = value_object);
        let result = zun_gc::with_current_heap_mut(|heap| {
            let result = heap.alloc_dynamic();
            let value_any = match value_root.get() {
                Some(object) => zun_core::Any::object(object.addr() as usize),
                None => boxed,
            };
            heap.dynamic_set(result, "value", value_any);
            heap.dynamic_set(result, "done", zun_core::Any::bool(done));
            result
        });
        Value::Any(zun_core::Any::object(result.addr() as usize))
    }

    /// `generator.return(value)`: resume a suspended generator as a return
    /// completion so its `finally` clauses run. A `finally` may override the
    /// result with its own `return` or suspend the completion with a `yield`.
    pub(crate) fn generator_return(
        &mut self,
        generator: zun_gc::Obj,
        value: Value,
    ) -> Result<Value, RunError> {
        let mut state = zun_gc::with_current_heap_mut(|heap| heap.generator_state_take(generator))
            .ok_or(RunError::BadToken)?;
        let saved = if state.done { None } else { state.frame.take() };
        state.has_current = false;
        state.current = zun_core::Any::void();
        let Some(saved) = saved else {
            state.done = true;
            zun_gc::with_current_heap_mut(|heap| heap.generator_state_set(generator, state));
            return Ok(self.make_iter_result(value, true));
        };
        let locals = zun_gc::with_current_heap(|heap| {
            saved
                .locals
                .iter()
                .map(|v| gen_unbox(*v, heap))
                .collect::<Option<Vec<_>>>()
        })
        .ok_or(RunError::BadToken)?;
        let stack = zun_gc::with_current_heap(|heap| {
            saved
                .eval_stack
                .iter()
                .map(|v| gen_unbox(*v, heap))
                .collect::<Option<Vec<_>>>()
        })
        .ok_or(RunError::BadToken)?;
        let mut frame = ExecutionFrame::new(state.method_rid, locals);
        frame.pc = saved.pc;
        frame.stack = stack;
        // The state stays taken while the body runs, so a re-entrant call
        // finds no live generator.
        // `resume_suspended` runs the generator's `finally` blocks and can evacuate it.
        // `NativeRootScope::enter(&[generator])` registered a copy of it, and re-reading
        // `roots[0]` afterwards came back stale in the release build (the slice is never
        // `mut`, so the read is not reliably redone): `generator_state_set` re-keyed the
        // state under a dead address and the object stopped being a generator once a
        // `finally` threw.
        zun_gc::root!(generator = generator);
        crate::unwind::GENERATOR_RETURN_PENDING.with(|flag| flag.set(true));
        let previous_value = crate::unwind::GENERATOR_RETURN_VALUE
            .with(|slot| slot.borrow_mut().replace(value.clone()));
        let outcome = self.resume_suspended(frame);
        crate::unwind::GENERATOR_RETURN_VALUE.with(|slot| *slot.borrow_mut() = previous_value);
        crate::unwind::GENERATOR_RETURN_PENDING.with(|flag| flag.set(false));
        let generator = generator.get();
        let result = match outcome {
            ExecutionOutcome::Thrown(thrown) if crate::unwind::is_generator_return(&thrown) => {
                state.done = true;
                self.make_iter_result(value, true)
            }
            ExecutionOutcome::Complete(returned) => {
                state.done = true;
                self.make_iter_result(returned, true)
            }
            ExecutionOutcome::Suspended(frame) => {
                let yielded = self.yielded.take().ok_or(RunError::Malformed(
                    "generator suspended without yielding a value".into(),
                ))?;
                let locals = zun_gc::with_current_heap_mut(|heap| {
                    frame
                        .locals
                        .iter()
                        .map(|v| gen_box(v, heap))
                        .collect::<Option<Vec<_>>>()
                })
                .ok_or(RunError::BadToken)?;
                let eval_stack = zun_gc::with_current_heap_mut(|heap| {
                    frame
                        .stack
                        .iter()
                        .map(|v| gen_box(v, heap))
                        .collect::<Option<Vec<_>>>()
                })
                .ok_or(RunError::BadToken)?;
                state.frame = Some(zun_gc::GeneratorFrame {
                    method_rid: frame.method_rid,
                    pc: frame.pc,
                    locals,
                    eval_stack,
                });
                state.pending_return = zun_gc::with_current_heap_mut(|heap| value.box_any(heap))
                    .ok_or(RunError::BadToken)?;
                state.has_pending_return = true;
                zun_gc::with_current_heap_mut(|heap| heap.generator_state_set(generator, state));
                return Ok(self.make_iter_result(yielded, false));
            }
            ExecutionOutcome::Thrown(thrown) => {
                state.done = true;
                zun_gc::with_current_heap_mut(|heap| heap.generator_state_set(generator, state));
                return Err(RunError::Thrown(thrown));
            }
            ExecutionOutcome::Fault(error) => return Err(error),
        };
        zun_gc::with_current_heap_mut(|heap| heap.generator_state_set(generator, state));
        Ok(result)
    }

    pub(crate) fn call_generator_method(
        &mut self,
        kind: u32,
        generator: zun_gc::Obj,
        args: &[Value],
    ) -> Result<Value, RunError> {
        let first = match args.first() {
            Some(Value::Any(any)) => zun_gc::with_current_heap(|heap| Value::unbox_any(*any, heap))
                .unwrap_or(Value::Void),
            Some(other) => other.clone(),
            None => Value::Void,
        };
        match kind {
            0 => {
                crate::unwind::GENERATOR_SENT
                    .with(|sent| *sent.borrow_mut() = args.first().map(|_| first.clone()));
                let result = self.builtin_iterator_result(generator);
                crate::unwind::GENERATOR_SENT.with(|sent| *sent.borrow_mut() = None);
                Ok(result?.unwrap_or(Value::Void))
            }
            1 => self.generator_return(generator, first),
            // `iterable[Symbol.iterator]` read off a built-in iterable, called.
            3 => self.call_managed_collection("symbolIteratorCall", &[Value::Object(generator)]),
            _ => {
                let suspended = zun_gc::with_current_heap(|heap| {
                    heap.generator_state(generator)
                        .map(|state| !state.done && !state.has_current && state.frame.is_some())
                })
                .unwrap_or(false);
                if suspended {
                    // Raise the exception at the suspended `yield`; a surrounding
                    // try/catch in the generator may handle it and keep going.
                    crate::unwind::GENERATOR_THROW_PENDING
                        .with(|slot| *slot.borrow_mut() = Some(first));
                    let result = self.builtin_iterator_result(generator);
                    crate::unwind::GENERATOR_THROW_PENDING.with(|slot| *slot.borrow_mut() = None);
                    return Ok(result?.unwrap_or(Value::Void));
                }
                self.close_generator(generator, true)?;
                Err(RunError::Thrown(first))
            }
        }
    }

    /// `iterator.next()` for a built-in iterator object reached through a dynamic
    /// member call (`[10, 20].values().next()`): advance it and return a fresh
    /// `{ value, done }` result object. Returns `None` for a non-iterator so the
    /// dynamic-call dispatch carries on.
    pub(crate) fn builtin_iterator_result(
        &mut self,
        it: zun_gc::Obj,
    ) -> Result<Option<Value>, RunError> {
        let is_builtin = zun_gc::with_current_heap(|heap| {
            heap.array_iterator_done(it).is_some()
                || heap.set_iterator_done(it).is_some()
                || heap.map_iterator_done(it).is_some()
        });
        let is_generator = zun_gc::with_current_heap(|heap| heap.generator_state(it).is_some());
        if !is_builtin && !is_generator {
            return Ok(None);
        }
        let (value, done) = if is_generator {
            // Both generator helpers run managed code (the body allocates), so the
            // collector can evacuate the generator. Its side tables are keyed by
            // address: a stale `it` afterwards answers `None` and the object stops
            // behaving like a generator.
            zun_gc::root!(it = it);
            let finished =
                self.call_managed_collection("generatorIteratorDone", &[Value::Object(it.get())])?;
            if matches!(finished, Value::Bool(true)) {
                // The first completion reports the generator's return value
                // (what `yield*` evaluates to); later ones report undefined.
                let returned = zun_gc::with_current_heap_mut(|heap| {
                    heap.generator_state_mut(it.get())
                        .map(|state| std::mem::replace(&mut state.current, zun_core::Any::void()))
                });
                let value = returned
                    .and_then(|any| zun_gc::with_current_heap(|heap| Value::unbox_any(any, heap)))
                    .unwrap_or(Value::Void);
                (value, true)
            } else {
                (
                    self.call_managed_collection(
                        "generatorIteratorNext",
                        &[Value::Object(it.get())],
                    )?,
                    false,
                )
            }
        } else {
            self.protocol_step(it)?
        };
        let boxed = if done && !is_generator {
            zun_core::Any::void()
        } else {
            zun_gc::with_current_heap_mut(|heap| value.box_any(heap))
                .unwrap_or_else(zun_core::Any::null)
        };
        // Defensive: `alloc_dynamic` never collects by itself, so the boxed value cannot
        // move before it is stored; the guard carries an `Option` because the value is only
        // sometimes an object.
        let value_object = boxed
            .as_object()
            .map(|address| unsafe { zun_gc::Obj::from_addr(address as *mut u64) });
        zun_gc::root!(value_root = value_object);
        let result = zun_gc::with_current_heap_mut(|heap| {
            let result = heap.alloc_dynamic();
            let value_any = match value_root.get() {
                Some(object) => zun_core::Any::object(object.addr() as usize),
                None => boxed,
            };
            heap.dynamic_set(result, "value", value_any);
            heap.dynamic_set(result, "done", zun_core::Any::bool(done));
            result
        });
        Ok(Some(Value::Any(zun_core::Any::object(
            result.addr() as usize
        ))))
    }

    /// Drive `source` fully through the iteration protocol, handing each boxed
    /// value to `sink` to deposit into `target`. `target` (and the look-ahead
    /// wrapper) stay rooted across the drive, and the possibly-relocated target
    /// is returned. Backs the `Set`/`Map` iterable constructors and array spread
    /// for arbitrary user iterables.
    pub(crate) fn drive_iterable<F>(
        &mut self,
        source: zun_gc::Obj,
        target: zun_gc::Obj,
        mut sink: F,
    ) -> Result<zun_gc::Obj, RunError>
    where
        F: FnMut(&mut zun_gc::Heap, zun_gc::Obj, zun_core::Any),
    {
        // `protocol_iterator_new` resolves the iterator (may call `[Symbol.iterator]()`),
        // so `target` is already rooted before it runs.
        zun_gc::root!(target = target);
        let wrapper = object(&self.protocol_iterator_new(source)?).ok_or(RunError::BadToken)?;
        // `protocol_done` steps the iterator, which can run a generator body or a
        // user `next()` and evacuate both objects; every read goes through `get()`
        // so the loop sees the relocated addresses.
        zun_gc::root!(wrapper = wrapper);
        loop {
            if matches!(self.protocol_done(wrapper.get())?, Value::Bool(true)) {
                break;
            }
            let value = self.protocol_next(wrapper.get())?;
            let boxed = zun_gc::with_current_heap_mut(|heap| value.box_any(heap))
                .unwrap_or_else(zun_core::Any::null);
            zun_gc::with_current_heap_mut(|heap| sink(heap, target.get(), boxed));
        }
        Ok(target.get())
    }

    /// Read `name` from the explicit prototype chain of `receiver` (not the
    /// receiver itself): data slots, function slots, and accessors (invoked
    /// with `receiver` as `this`).
    pub(crate) fn prototype_chain_get(
        &mut self,
        receiver: zun_gc::Obj,
        name: &str,
    ) -> Result<Option<Value>, RunError> {
        // §10.1.8.1 OrdinaryGet: an accessor property whose [[Get]] is
        // undefined answers `undefined`. The chain is *not* consulted past
        // it, so a set-only `set lower(v)` shadowing an inherited getter
        // reads as undefined, not as the inherited value.
        let setter_only = |object: zun_gc::Obj| {
            zun_gc::with_current_heap(|heap| {
                heap.dynamic_accessor_getter(object, name).is_none()
                    && heap.dynamic_accessor_setter(object, name).is_some()
            })
        };
        if setter_only(receiver) {
            return Ok(None);
        }
        let mut current = receiver;
        for hop in 0..256 {
            // A typed class instance inherits from its class's prototype object.
            let class_proto = if hop == 0 {
                self.instance_class_prototype(receiver)
            } else {
                None
            };
            let Some(next) = class_proto.or_else(|| {
                zun_gc::with_current_heap(|heap| {
                    heap.dynamic_prototype(current)
                        .and_then(|any| any.as_object())
                        .map(|address| unsafe { zun_gc::Obj::from_addr(address as *mut u64) })
                })
            }) else {
                // The chain ends without an explicit link: an ordinary object
                // implicitly inherits `Object.prototype`, whose accessor (`__proto__`)
                // runs with the original receiver. An explicit `null` prototype ends
                // the chain for good.
                let (explicit_null, unlinked) = zun_gc::with_current_heap(|heap| {
                    match heap.dynamic_prototype(current) {
                        Some(link) => (link.as_object().is_none(), false),
                        None => (false, true),
                    }
                });
                if explicit_null || !unlinked {
                    return Ok(None);
                }
                // A built-in object (a Map, a Set, an array) carries no
                // explicit link: its prototype is the built-in's, which
                // `Object.getPrototypeOf` already answers. Without this hop the
                // walk jumped straight to `Object.prototype` and missed
                // `Map.prototype`'s `size` accessor.
                let builtin = zun_gc::with_current_heap(|heap| {
                    // An `arguments` object is array-backed but inherits
                    // `Object.prototype`, not `Array.prototype`.
                    if heap.array_is_arguments(current) {
                        return None;
                    }
                    crate::collections::builtin_constructor_name(heap, current).map(str::to_owned)
                })
                .filter(|name| name != "Object")
                .and_then(|name| self.builtin_prototype_by_name(&name));
                if let Some(proto) = builtin.filter(|proto| *proto != current) {
                    let getter = zun_gc::with_current_heap(|heap| {
                        heap.dynamic_accessor_getter(proto, name)
                    });
                    if let Some(getter) = getter {
                        let args = self.with_this_arg(getter, receiver, Vec::new());
                        return self.invoke_function_value(getter, args).map(Some);
                    }
                    // A method the built-in's prototype holds is a value too:
                    // `promise.then` read without calling it used to be
                    // `undefined` while `Promise.prototype.then` was a
                    // function.
                    let member = zun_gc::with_current_heap(|heap| {
                        heap.dynamic_get_function(proto, name)
                            .map(Value::Function)
                            .or_else(|| heap.dynamic_get(proto, name).map(Value::Any))
                    });
                    if member.is_some() {
                        return Ok(member);
                    }
                }
                let root = Self::object_prototype_singleton();
                if current == root {
                    return Ok(None);
                }
                let getter = zun_gc::with_current_heap(|heap| heap.dynamic_accessor_getter(root, name));
                return match getter {
                    Some(getter) => {
                        let args = self.with_this_arg(getter, receiver, Vec::new());
                        self.invoke_function_value(getter, args).map(Some)
                    }
                    None => Ok(None),
                };
            };
            current = next;
            if zun_gc::with_current_heap(|heap| heap.proxy_target(current).is_some()) {
                return self.proxy_get_for(current, name, receiver).map(Some);
            }
            let getter =
                zun_gc::with_current_heap(|heap| heap.dynamic_accessor_getter(current, name));
            if let Some(getter) = getter {
                let args = self.with_this_arg(getter, receiver, Vec::new());
                return self.invoke_function_value(getter, args).map(Some);
            }
            if setter_only(current) {
                return Ok(None);
            }
            let found = zun_gc::with_current_heap(|heap| {
                if let Some(any) = heap.dynamic_get(current, name) {
                    Some(Value::Any(any))
                } else {
                    heap.dynamic_get_function(current, name)
                        .map(Value::Function)
                }
            });
            if found.is_some() {
                return Ok(found);
            }
        }
        Ok(None)
    }

    /// Read member `name` of a dynamic object for `o[name]`: own accessor,
    /// own data slot, own function slot, then the explicit prototype chain.
    /// The `obj.constructor` record (`{ name }` plus the class token slot) of a typed class
    /// instance, or one naming `Array`/`Object` for arrays and plain objects
    /// without an own `constructor`.
    /// `{ name }` plus class token for a built-in constructor, with the descriptor
    /// read off the realm global so `x.constructor === Array` holds.
    pub(crate) fn builtin_constructor_record(class_name: &str) -> zun_gc::Obj {
        zun_gc::with_current_heap_mut(|heap| {
            let record = heap.alloc_dynamic();
            let name_any = Value::Str(class_name.into())
                .box_any(heap)
                .unwrap_or_else(zun_core::Any::null);
            heap.dynamic_set(record, "name", name_any);
            let global = heap.global_object();
            if let Some(token) = heap
                .dynamic_get(global, class_name)
                .and_then(|desc| desc.as_class_descriptor())
            {
                heap.dynamic_set_class_token(record, token);
            }
            record
        })
    }

    /// The `constructor` a script put on the prototype of `obj`'s class in place
    /// of the class itself.
    pub(crate) fn replaced_constructor(&self, obj: zun_gc::Obj) -> Option<Value> {
        if !obj.has_typed_layout() {
            return None;
        }
        let prototype = self.instance_class_prototype(obj)?;
        zun_gc::with_current_heap(|heap| {
            if let Some(function) = heap.dynamic_get_function(prototype, "constructor") {
                return Some(Value::Function(function));
            }
            let found = heap.dynamic_get(prototype, "constructor")?;
            let own_class = self.canonical_class_descriptor(obj.typedef_rid());
            (found != own_class).then_some(Value::Any(found))
        })
    }

    pub(crate) fn constructor_record(&mut self, obj: zun_gc::Obj) -> Option<zun_gc::Obj> {
        let builtin_name = zun_gc::with_current_heap(|heap| builtin_constructor_name(heap, obj));
        if let Some(class_name) = builtin_name {
            return Some(Self::builtin_constructor_record(class_name));
        }
        let typed = zun_gc::with_current_heap(|heap| {
            (!heap.is_dynamic_object(obj) || heap.is_instance_bag(obj))
                && heap.array_len(obj).is_none()
        });
        let type_rid = obj.typedef_rid();
        if !typed || !obj.has_typed_layout() {
            return None;
        }
        let def = self.module.tables.type_defs.get(type_rid as usize - 1)?;
        let class_name = self.module.strings.get(def.name).to_string();
        let descriptor = self.canonical_class_descriptor(type_rid);
        Some(zun_gc::with_current_heap_mut(|heap| {
            let record = heap.alloc_dynamic();
            let name_any = Value::Str(class_name.into())
                .box_any(heap)
                .unwrap_or_else(zun_core::Any::null);
            heap.dynamic_set(record, "name", name_any);
            if let Some(token) = descriptor.as_class_descriptor() {
                heap.dynamic_set_class_token(record, token);
            }
            record
        }))
    }

    pub(crate) fn dynamic_member_get(
        &mut self,
        object: zun_gc::Obj,
        name: &str,
    ) -> Result<Value, RunError> {
        if zun_gc::with_current_heap(|heap| heap.proxy_target(object).is_some()) {
            return self.proxy_dynamic_get(object, name);
        }
        if let Some(found) = self.constructor_record_static(object, name)? {
            return Ok(found);
        }
        if name == "constructor" {
            if let Some(found) = self.native_chain_constructor(object) {
                return Ok(Value::Any(found));
            }
            if let Some(found) = self.explicit_constructor(object)? {
                return Ok(found);
            }
            if let Some(found) = self.replaced_constructor(object) {
                return Ok(found);
            }
            if let Some(record) = self.constructor_record(object) {
                return Ok(Value::Object(record));
            }
        }
        if name == "size" {
            if let Some(value) = self.relinked_collection_size(object)? {
                return Ok(value);
            }
            let size = zun_gc::with_current_heap(|heap| {
                heap.map_len(object).or_else(|| heap.set_len(object))
            });
            if let Some(size) = size {
                return Ok(Value::Float(size as f64, zun_il::NumKind::F64));
            }
        }
        let getter = zun_gc::with_current_heap(|heap| heap.dynamic_accessor_getter(object, name));
        if let Some(getter) = getter {
            let args = self.with_this_arg(getter, object, Vec::new());
            return self.invoke_function_value(getter, args);
        }
        let own = zun_gc::with_current_heap(|heap| {
            if let Some(any) = heap.dynamic_get(object, name) {
                Some(Value::Any(any))
            } else {
                heap.dynamic_get_function(object, name).map(Value::Function)
            }
        });
        if let Some(value) = own {
            return Ok(value);
        }
        // `DataView.prototype` accessors read off a view are function values.
        if let Some(index) = crate::property_ops::DATA_VIEW_METHODS
            .iter()
            .position(|entry| entry.0 == name)
        {
            if zun_gc::with_current_heap(|heap| heap.data_view_len(object).is_some()) {
                return Ok(Value::Function(zun_core::FunctionHandle::new_builtin_method(
                    crate::property_ops::BUILTIN_DV_BASE + index as u32,
                )));
            }
        }
        // A typed class instance exposes its declared fields and getters.
        let typed = zun_gc::with_current_heap(|heap| {
            (!heap.is_dynamic_object(object) || heap.is_instance_bag(object))
                && heap.array_len(object).is_none()
                && object.has_typed_layout()
        });
        if typed {
            if let Some(value) = self.instance_member_get(object, name)? {
                return Ok(value);
            }
        }
        Ok(self
            .prototype_chain_get(object, name)?
            .unwrap_or(Value::Void))
    }

    /// Arguments for invoking an object-literal accessor/method closure: a
    /// closure that uses `this` (marked `@this`) takes the receiver first.
    /// `proxy.key` read through an `any` receiver: the handler's `get` trap
    /// (called as `(target, key, receiver)` with the handler as `this`), or the
    /// target's own property when there is none.
    pub(crate) fn proxy_dynamic_get(
        &mut self,
        proxy: zun_gc::Obj,
        key: &str,
    ) -> Result<Value, RunError> {
        self.proxy_get_for(proxy, key, proxy)
    }

    /// `[[Get]]` of a proxy (§10.5.8) for a read that began at `receiver`,
    /// which inherits from it. The answer is boxed, because the dynamic member
    /// paths that call this expect a carried value.
    pub(crate) fn proxy_get_for(
        &mut self,
        proxy: zun_gc::Obj,
        key: &str,
        receiver: zun_gc::Obj,
    ) -> Result<Value, RunError> {
        let key = crate::property_ops::PropKey::Str(key.to_owned());
        let result = self.proxy_get(proxy, &key, Value::Object(receiver))?;
        Ok(match result {
            Value::Function(_) | Value::Any(_) => result,
            other => zun_gc::with_current_heap_mut(|heap| other.box_any(heap))
                .map(Value::Any)
                .unwrap_or(Value::Void),
        })
    }

    /// `LengthOfArrayLike(proxy)` (§7.3.19), through its `[[Get]]`.
    pub(crate) fn proxy_array_length(&mut self, proxy: zun_gc::Obj) -> Result<f64, RunError> {
        let raw = self.proxy_dynamic_get(proxy, "length")?;
        let raw = match raw {
            Value::Any(any) => zun_gc::with_current_heap(|heap| Value::unbox_any(any, heap))
                .unwrap_or(Value::Void),
            other => other,
        };
        let raw = self.to_number_value(raw)?;
        Ok(if raw.is_nan() || raw <= 0.0 {
            0.0
        } else {
            raw.trunc().min(9007199254740991.0)
        })
    }

    /// `Array.prototype.indexOf` / `lastIndexOf` / `includes` (§23.1.3) over a
    /// proxy: `length`, then per index `[[HasProperty]]` (not for `includes`)
    /// and `[[Get]]`. `name` is the native's name.
    pub(crate) fn proxy_array_search(
        &mut self,
        proxy: zun_gc::Obj,
        name: &str,
        needle: Value,
        from: Option<f64>,
    ) -> Result<Value, RunError> {
        zun_gc::root!(proxy = proxy);
        let needle = crate::collections::proxy::trap::RootedValue::new(needle);
        let includes = name == "arrayIncludes";
        let backwards = name == "arrayLastIndexOf";
        let answer = |found: Option<f64>| {
            if includes {
                Value::Bool(found.is_some())
            } else {
                Value::Float(found.unwrap_or(-1.0), zun_il::NumKind::F64)
            }
        };
        let length = self.proxy_array_length(proxy.get())?;
        if length == 0.0 {
            return Ok(answer(None));
        }
        let integer = |n: f64| if n.is_nan() { 0.0 } else { n.trunc() };
        let mut index = if backwards {
            let start = from.map_or(length - 1.0, integer);
            if start < 0.0 {
                length + start
            } else {
                start.min(length - 1.0)
            }
        } else {
            let start = integer(from.unwrap_or(0.0));
            if start < 0.0 {
                (length + start).max(0.0)
            } else {
                start
            }
        };
        let step = if backwards { -1.0 } else { 1.0 };
        while index >= 0.0 && index < length {
            let key = (index as u64).to_string();
            if includes || self.proxy_key_op(proxy.get(), &key, false)? {
                let element = self.proxy_dynamic_get(proxy.get(), &key)?;
                let element = unbox_arg(&element).unwrap_or(Value::Void);
                if strict_equals(&element, &needle.get(), includes) {
                    // `+ 0.0` turns a `-0` start into `0`.
                    return Ok(answer(Some(index + 0.0)));
                }
            }
            index += step;
        }
        Ok(answer(None))
    }

    /// Generic `Array.prototype.push/pop` over a proxy receiver: every step is a
    /// proxy get / set / delete so the handler traps observe the algorithm.
    pub(crate) fn proxy_push_pop(
        &mut self,
        proxy: zun_gc::Obj,
        is_push: bool,
        items: Vec<zun_core::Any>,
    ) -> Result<Value, RunError> {
        let length = self.proxy_array_length(proxy)?;
        let num = |n: f64| Value::Float(n, zun_il::NumKind::F64);
        if is_push {
            let count = items.len() as f64;
            for (offset, item) in items.into_iter().enumerate() {
                let key = format!("{}", length as u64 + offset as u64);
                self.proxy_dynamic_set(proxy, &key, Value::Any(item))?;
            }
            self.proxy_dynamic_set(proxy, "length", num(length + count))?;
            return Ok(num(length + count));
        }
        if length == 0.0 {
            self.proxy_dynamic_set(proxy, "length", num(0.0))?;
            return Ok(Value::Void);
        }
        let last = format!("{}", length as u64 - 1);
        let value = self.proxy_dynamic_get(proxy, &last)?;
        let value = match value {
            Value::Any(any) => zun_gc::with_current_heap(|heap| Value::unbox_any(any, heap))
                .unwrap_or(Value::Void),
            other => other,
        };
        self.proxy_key_op(proxy, &last, true)?;
        self.proxy_dynamic_set(proxy, "length", num(length - 1.0))?;
        Ok(value)
    }

    /// `key in proxy` / `delete proxy[key]` for the generic array algorithms:
    /// the proxy's `[[HasProperty]]` (§10.5.7) or `[[Delete]]` (§10.5.10).
    pub(crate) fn proxy_key_op(
        &mut self,
        proxy: zun_gc::Obj,
        key: &str,
        delete: bool,
    ) -> Result<bool, RunError> {
        let key = crate::property_ops::PropKey::Str(key.to_owned());
        if delete {
            self.proxy_delete(proxy, &key)
        } else {
            self.proxy_has_property(proxy, &key)
        }
    }

    /// `proxy.key = value` through an `any` receiver: the `set` trap
    /// (`(target, key, value, receiver)`) or a plain store on the target.
    /// A refused `[[Set]]` throws, as PutValue (§6.2.5.6) and
    /// `Set(O, P, V, true)` (§7.3.4) both require.
    pub(crate) fn proxy_dynamic_set(
        &mut self,
        proxy: zun_gc::Obj,
        key: &str,
        value: Value,
    ) -> Result<(), RunError> {
        if self.proxy_set_for(proxy, key, value, proxy)? {
            return Ok(());
        }
        Err(self.proxy_invariant_error(
            "set",
            &format!("trap returned falsish for property '{key}'"),
        ))
    }

    /// The proxy with a `set` trap an assignment of `object[name]` reaches
    /// before any holder of the property, if the prototype chain has one.
    pub(crate) fn inherited_set_trap(object: zun_gc::Obj, name: &str) -> Option<zun_gc::Obj> {
        zun_gc::with_current_heap(|heap| {
            let mut current = object;
            for _ in 0..256 {
                if heap.dynamic_has_own(current, name) {
                    return None;
                }
                let link = heap.dynamic_prototype(current)?.as_object()?;
                current = unsafe { zun_gc::Obj::from_addr(link as *mut u64) };
                if heap.proxy_target(current).is_some() {
                    return heap.proxy_trap(current, "set").map(|_| current);
                }
            }
            None
        })
    }

    /// `[[Set]]` of a proxy (§10.5.9) for an assignment that began at
    /// `receiver`: whether it was accepted.
    pub(crate) fn proxy_set_for(
        &mut self,
        proxy: zun_gc::Obj,
        key: &str,
        value: Value,
        receiver: zun_gc::Obj,
    ) -> Result<bool, RunError> {
        let boxed = match &value {
            Value::Function(_) | Value::Any(_) => value,
            other => zun_gc::with_current_heap_mut(|heap| other.box_any(heap))
                .map(Value::Any)
                .unwrap_or(Value::Void),
        };
        let key = crate::property_ops::PropKey::Str(key.to_owned());
        self.proxy_set(proxy, &key, boxed, Value::Object(receiver))
    }

    /// `length` / `name` of a class symbol-keyed method value (for example
    /// `Date.prototype[Symbol.toPrimitive]`), read off the method metadata.
    /// Other function values keep their existing expando-bag behavior.
    pub(crate) fn function_meta(
        &self,
        handle: zun_core::FunctionHandle,
        name: &str,
    ) -> Option<Value> {
        // A promise resolving function (`resolve` / `reject`): length 1, empty name.
        if self.settler_of(handle).is_some() {
            return Some(if name == "name" {
                Value::Str("".into())
            } else {
                Value::Float(1.0, zun_il::NumKind::F64)
            });
        }
        if let Some(kind) = handle.builtin_method() {
            // §22.2.6: the symbol methods of `RegExp.prototype`, installed by
            // `regexp_prototype_singleton` as kinds 0..5 in this order.
            const REGEXP_SYMBOL_METHODS: [(&str, f64); 5] = [
                ("[Symbol.match]", 1.0),
                ("[Symbol.matchAll]", 1.0),
                ("[Symbol.replace]", 2.0),
                ("[Symbol.search]", 1.0),
                ("[Symbol.split]", 2.0),
            ];
            if let Some((label, length)) = REGEXP_SYMBOL_METHODS.get(kind as usize) {
                return Some(if name == "name" {
                    Value::Str((*label).into())
                } else {
                    Value::Float(*length, zun_il::NumKind::F64)
                });
            }
            return Self::builtin_method_meta(kind, name);
        }
        if let Some(ctor) = self.coerce_ctor_name(handle) {
            return Some(if name == "name" {
                Value::Str(ctor.into())
            } else {
                Value::Float(1.0, zun_il::NumKind::F64)
            });
        }
        if handle.is_bound() {
            return self.bound_function_meta(handle, name);
        }
        if handle.generator_method().is_some() {
            return None;
        }
        let rid = handle.method_rid();
        let method = self
            .module
            .tables
            .method_defs
            .get((rid as usize).wrapping_sub(1))?;
        let method_name = self.module.strings.get(method.name);
        if !method_name.starts_with("[symbol]") {
            // A plain method / static method / accessor reached as a value:
            // derive `name` and `length` from the method metadata.
            if name == "name" {
                if method_name.starts_with('<') {
                    // A closure carries a named function expression's own name
                    // as a `:<name>` segment before its markers; everything
                    // else has no name at all.
                    let written = method_name
                        .split_once(':')
                        .map(|(_, rest)| {
                            rest.split(['@', '>'])
                                .next()
                                .unwrap_or_default()
                                .to_string()
                        })
                        .unwrap_or_default();
                    if written.is_empty() {
                        return None;
                    }
                    return Some(Value::Str(written.into()));
                }
                let plain = method_name
                    .trim_end_matches("@generator")
                    .trim_end_matches("@async")
                    .split("@this")
                    .next()
                    .unwrap_or(method_name);
                let plain = plain.strip_suffix("@static").unwrap_or(plain);
                // A platform function whose *value* is carried by a mangled
                // prelude helper (the timers, `Buffer.compare`) reports the
                // public name, not the helper's. Interim: a typed
                // `display_name` on the method row replaces this table.
                let plain = crate::intrinsic_meta::value_helper_public_name(plain).unwrap_or(plain);
                return Some(Value::Str(
                    if let Some(rest) = plain.strip_prefix("get_") {
                        format!("get {rest}")
                    } else if let Some(rest) = plain.strip_prefix("set_") {
                        format!("set {rest}")
                    } else {
                        plain.to_string()
                    }
                    .into(),
                ));
            }
            let body = read_body(&self.module.code, method.body_offset).ok()?;
            // `param_count` counts every hidden parameter: the `@this`
            // receiver, a class instance method's implicit receiver, the
            // captured environment of a closure, and the rest array, none of
            // which ECMAScript's `length` includes.
            let mut receiver = usize::from(self.method_declares_this(rid));
            // Only a method a class owns takes the instance as its receiver; a
            // free function's parameters are all its own.
            if self.method_rid_is_instance_method(rid) {
                receiver = 1;
            }
            // No environment adjustment here. The merge brought in a clause
            // that added 1 for any closure with an environment, which is wrong
            // for an arrow: the environment exists but is not a declared
            // parameter, so `((a, b, c) => ...).length` answered 2. Measured
            // against node (3, 1, 2 for a three-, one- and two-parameter
            // arrow): this branch answers 3, 1, 2; with that clause it answered
            // 2, 0, 1; and the upstream build it came from answered 0, 0, 0 --
            // which is why `function-identity-recursion-and-hof` *passed*
            // there, since an arity of 0 makes a curry helper call through
            // immediately instead of reaching the bad path.
            // The rest parameter is not counted: closures mark it in their name,
            // declared functions in their signature blob -- and a closure must
            // not be read through the blob, which belongs to its enclosing
            // method.
            let rest = self.method_is_closure_rest(rid)
                || (!method_name.starts_with('<')
                    && zun_il::MethodSig::is_rest(&self.module.blobs, method.signature));
            if rest {
                receiver += 1;
            }
            let length = (body.param_count as usize).saturating_sub(receiver + usize::from(handle.environment().is_some()) + self.defaulted_params(rid));
            return Some(Value::Float(length as f64, zun_il::NumKind::F64));
        }
        if name == "name" {
            let symbol = self
                .class_symbol_methods
                .iter()
                .find(|(_, candidate)| candidate.method_rid() == rid)
                .map(|(key, _)| key.1)?;
            let well_known = zun_core::WellKnownSymbol::ALL.get(symbol as usize)?;
            return Some(Value::Str(format!("[{}]", well_known.description()).into()));
        }
        let body = read_body(&self.module.code, method.body_offset).ok()?;
        let receiver = usize::from(self.method_declares_this(rid));
        let length = (body.param_count as usize).saturating_sub(receiver + usize::from(handle.environment().is_some()) + self.defaulted_params(rid));
        Some(Value::Float(length as f64, zun_il::NumKind::F64))
    }

    /// `name` / `length` of a `bind`-produced function: `"bound " + target.name`
    /// and the target's length minus the bound arguments (floored at zero).
    /// The first prepended value is `thisArg`, not a bound argument.
    fn bound_function_meta(
        &self,
        handle: zun_core::FunctionHandle,
        name: &str,
    ) -> Option<Value> {
        let record = unsafe { zun_gc::Obj::from_addr(handle.environment()? as *mut u64) };
        let (target, prepended) = zun_gc::with_current_heap(|heap| {
            let target = heap.dynamic_get_function(record, "__target");
            let array = heap.dynamic_get(record, "__args")?.as_object()?;
            let array = unsafe { zun_gc::Obj::from_addr(array as *mut u64) };
            Some((target, heap.array_len(array)?))
        })?;
        let class = Self::bound_target_class(handle);
        // The target's own (script-defined) property shadows its metadata.
        let target_meta = |key: &str| -> Option<Value> {
            let bag = match class {
                Some(token) => Self::class_expando_bag(token),
                None => crate::function_expando_bag(target?),
            };
            zun_gc::with_current_heap(|heap| {
                heap.dynamic_get(bag, key).and_then(|own| Value::unbox_any(own, heap))
            })
            .or_else(|| match class {
                Some(token) if key == "name" => self
                    .class_value_name(&Value::Any(zun_core::Any::class_descriptor(token)))
                    .map(|text| Value::Str(text.into())),
                Some(token) => self
                    .user_class_rid(token)
                    .map(|rid| Value::Float(self.class_ctor_length(rid), zun_il::NumKind::F64)),
                None => self.function_meta(target?, key),
            })
        };
        if name == "name" {
            let base = match target_meta("name") {
                Some(Value::Str(text)) => text.to_string(),
                _ => String::new(),
            };
            return Some(Value::Str(format!("bound {base}").into()));
        }
        let length = match target_meta("length") {
            Some(Value::Float(n, _)) => n,
            Some(Value::Int(n, _)) => n as f64,
            _ => 0.0,
        };
        let bound = prepended.saturating_sub(1) as f64;
        Some(Value::Float((length - bound).max(0.0), zun_il::NumKind::F64))
    }

    pub(crate) fn with_this_arg(
        &self,
        handle: zun_core::FunctionHandle,
        receiver: zun_gc::Obj,
        args: Vec<Value>,
    ) -> Vec<Value> {
        self.with_this_value(handle, Value::Object(receiver), args)
    }

    /// Like [`Self::with_this_arg`] for a receiver that is not a heap object
    /// (a Symbol primitive reached through `any`).
    pub(crate) fn with_this_value(
        &self,
        handle: zun_core::FunctionHandle,
        receiver: Value,
        mut args: Vec<Value>,
    ) -> Vec<Value> {
        if handle.builtin_method().is_some_and(|kind| kind >= 16) {
            args.insert(0, receiver);
            return args;
        }
        if !handle.is_bound() {
            let takes_this = self
                .module
                .tables
                .method_defs
                .get((handle.method_rid() as usize).wrapping_sub(1))
                .map(|method| {
                    let name = self.module.strings.get(method.name);
                    // A declared class accessor (`get_x` / `set_x` instance
                    // method) takes its receiver as the first parameter too.
                    self.method_declares_this(handle.method_rid())
                        || (!method.is_static
                            && (name.starts_with("get_") || name.starts_with("set_")))
                })
                .unwrap_or(false);
            if takes_this {
                args.insert(0, receiver);
            }
        }
        args
    }

    /// Invoke a function value with the given positional arguments. The engine
    /// behind `apply`; exceptions propagate as `RunError::Thrown` (matching the
    /// proxy-trap invocation path).
    pub(crate) fn invoke_function_value(
        &mut self,
        handle: zun_core::FunctionHandle,
        call_args: Vec<Value>,
    ) -> Result<Value, RunError> {
        // A plain function value skips the bound-chain, settler, rest and
        // generator probes below: none of them can apply to it. See
        // `Interp::plain_callee`.
        if self.plain_callee(handle).is_some() {
            let (method_rid, final_args) = Self::finish_call_target(handle, call_args);
            return self.call(method_rid, final_args, None);
        }
        if let Some(kind) = handle.builtin_method().filter(|kind| *kind >= 16) {
            let mut call_args = call_args;
            let this = if call_args.is_empty() { Value::Void } else { call_args.remove(0) };
            let _ = kind;
            return self.invoke_builtin_with_this(handle, this, call_args);
        }
        if handle.builtin_method().is_some() {
            return Err(RunError::Native(
                "TypeError: RegExp.prototype method called on an incompatible receiver".into(),
            ));
        }
        if let Some(kind) = handle.generator_method() {
            let generator = handle
                .environment()
                .map(|address| unsafe { zun_gc::Obj::from_addr(address as *mut u64) })
                .ok_or(RunError::BadToken)?;
            return self.call_generator_method(kind, generator, &call_args);
        }
        if let Some((promise, mode)) = self.settler_of(handle) {
            return self.invoke_promise_settler(promise, mode, call_args);
        }
        let (target, call_args) = self.unwrap_bound_chain(handle, call_args)?;
        if target != handle && (target.builtin_method().is_some() || target.generator_method().is_some())
        {
            // A bound built-in method value (`Function.prototype.bind.bind(f)`).
            return self.invoke_function_value(target, call_args);
        }
        let (method_rid, final_args) = Self::finish_call_target(target, call_args);
        // A declared function ending in a rest parameter receives its trailing
        // arguments packed into the array it expects.
        let final_args = self.pack_rest_call_args(method_rid, final_args);
        // Calling a generator function value creates the generator object.
        if self.method_contains_yield(method_rid) {
            return self.create_generator(method_rid, &final_args);
        }
        self.call(method_rid, final_args, None)
    }
}

impl Interp<'_> {
    /// `proxy.[[Set]](sym, value, proxy)` (§10.5.9) with a symbol key, or
    /// `None` when `obj` is not a proxy and the caller's own store answers.
    pub(crate) fn proxy_symbol_set(
        &mut self,
        obj: zun_gc::Obj,
        symbol: zun_core::SymbolId,
        value: Value,
    ) -> Result<Option<bool>, RunError> {
        if !Self::is_proxy(obj) {
            return Ok(None);
        }
        let boxed = match &value {
            Value::Function(_) | Value::Any(_) => value,
            other => zun_gc::with_current_heap_mut(|heap| other.box_any(heap))
                .map(Value::Any)
                .unwrap_or(Value::Void),
        };
        let key = crate::property_ops::PropKey::Sym(symbol);
        Ok(Some(self.proxy_set(obj, &key, boxed, Value::Object(obj))?))
    }

    /// `proxy.[[HasProperty]](sym)` / `proxy.[[Delete]](sym)`, or `None` when
    /// `obj` is not a proxy and the caller's own route has to answer.
    ///
    /// A proxy without the trap is **not** `None`: §10.5.7 and §10.5.10
    /// forward it to the target through the target's own internal method, and
    /// the caller's prototype walk over the proxy record would answer for an
    /// object that owns nothing.
    pub(crate) fn proxy_symbol_key_op(
        &mut self,
        obj: zun_gc::Obj,
        symbol: zun_core::SymbolId,
        delete: bool,
    ) -> Result<Option<bool>, RunError> {
        if !Self::is_proxy(obj) {
            return Ok(None);
        }
        let key = crate::property_ops::PropKey::Sym(symbol);
        Ok(Some(if delete {
            self.proxy_delete(obj, &key)?
        } else {
            self.proxy_has_property(obj, &key)?
        }))
    }

    /// `proxy.[[Get]](sym, proxy)` (§10.5.8) with a symbol key. `None` means
    /// the read found nothing.
    pub(crate) fn proxy_dynamic_get_symbol(
        &mut self,
        proxy: zun_gc::Obj,
        symbol: zun_core::SymbolId,
    ) -> Result<Option<Value>, RunError> {
        let key = crate::property_ops::PropKey::Sym(symbol);
        let result = self.proxy_get(proxy, &key, Value::Object(proxy))?;
        let concrete = unbox_arg(&result).unwrap_or(Value::Void);
        Ok(match concrete {
            Value::Void => None,
            other => Some(other),
        })
    }
}
