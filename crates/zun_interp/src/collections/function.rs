//! Function apply/call/bind/construct native methods.
//!
//! Extracted verbatim from the `call_managed_collection_inner` dispatch;
//! each arm routes here by its unique native method name.

use super::*;

impl<'a> Interp<'a> {
    /// The function that calling `callee` runs, or the TypeError it throws.
    fn call_target(&self, callee: &Value) -> Result<zun_core::FunctionHandle, RunError> {
        if let Value::Function(handle) = callee {
            return Ok(*handle);
        }
        self.callable_ctor_handle(callee).ok_or_else(|| {
            let message = self
                .class_call_refusal(callee)
                .unwrap_or_else(|| "value is not a function".to_string());
            RunError::Native(format!("TypeError: {message}"))
        })
    }

    pub(super) fn col_function(&mut self, name: &str, args: &[Value]) -> Result<Value, RunError> {
        match name {
            "functionApply" => {
                // `f.apply(thisArg, argsArray)`: invoke `f` with `thisArg` as
                // the leading positional argument, spread with the array.
                // A callee carried as `any` (a decorator's method `value`) arrives
                // as a `functionBox` record; restore the callable.
                let callee = unbox_arg(args.first().ok_or(RunError::BadToken)?)?;
                let callee = zun_gc::with_current_heap(|heap| unbox_function_box(callee, heap));
                // A callable proxy has `[[Call]]` but no function handle, so
                // `call_target` refused it and `Reflect.apply(proxy, …)` threw
                // "value is not a function" (§10.5.12).
                if let Some(proxy) = object(&callee)
                    .filter(|o| zun_gc::with_current_heap(|heap| heap.proxy_target(*o).is_some()))
                {
                    let this_arg = args.get(1).ok_or(RunError::BadToken)?.clone();
                    let array =
                        object(args.get(2).ok_or(RunError::BadToken)?).ok_or(RunError::BadToken)?;
                    let spread = self.read_array_values(array)?;
                    return self.proxy_call(proxy, this_arg, spread);
                }
                let target = self.call_target(&callee)?;
                let this_arg = args.get(1).ok_or(RunError::BadToken)?.clone();
                let array =
                    object(args.get(2).ok_or(RunError::BadToken)?).ok_or(RunError::BadToken)?;
                let spread = self.read_array_values(array)?;
                // Argument-marshalling site: restore function values that rode
                // the `Any` lane as `functionBox` wrappers.
                let spread = zun_gc::with_current_heap(|heap| {
                    spread
                        .into_iter()
                        .map(|value| unbox_function_box(value, heap))
                        .collect::<Vec<_>>()
                });
                let mut call_args = Vec::with_capacity(1 + spread.len());
                if self.handle_takes_this(target) {
                    call_args.push(this_arg);
                }
                call_args.extend(spread);
                self.invoke_function_value(target, call_args)
            }
            "functionCallSpread" => {
                // `f(...xs)` / `f(a, ...xs, b)`: invoke `f` with the array's
                // elements as the positional arguments.
                let callee = unbox_arg(args.first().ok_or(RunError::BadToken)?)?;
                let callee = zun_gc::with_current_heap(|heap| unbox_function_box(callee, heap));
                let target = self.call_target(&callee)?;
                let array =
                    object(args.get(1).ok_or(RunError::BadToken)?).ok_or(RunError::BadToken)?;
                let spread = self.read_array_values(array)?;
                let mut call_args = zun_gc::with_current_heap(|heap| {
                    spread
                        .into_iter()
                        .map(|value| unbox_function_box(value, heap))
                        .collect::<Vec<_>>()
                });
                // A plain spread call of a receiver-taking closure: `this` is
                // `undefined`, and the hidden parameter must not take an argument.
                if self.handle_declares_this(target) {
                    call_args.insert(0, Value::Void);
                }
                self.invoke_function_value(target, call_args)
            }
            "functionBind" => {
                // `f.bind(thisArg, ...partial)`: allocate a bound function whose
                // prepended arguments are `[thisArg, ...partial]` (the array
                // argument), carrying the target function in a GC-traced record.
                // The target is a function, or a class value.
                let (target, class) = match args.first().ok_or(RunError::BadToken)? {
                    Value::Function(handle) => (Some(*handle), None),
                    Value::Any(any) if any.as_class_descriptor().is_some() => (None, Some(*any)),
                    _ => return Err(RunError::BadToken),
                };
                let array =
                    object(args.get(1).ok_or(RunError::BadToken)?).ok_or(RunError::BadToken)?;
                let record = zun_gc::with_current_heap_mut(|heap| {
                    let record = heap.alloc_dynamic();
                    if let Some(target) = target {
                        heap.dynamic_set_function(record, "__target", target);
                    }
                    if let Some(class) = class {
                        heap.dynamic_set(record, "__targetClass", class);
                    }
                    heap.dynamic_set(
                        record,
                        "__args",
                        zun_core::Any::object(array.addr() as usize),
                    );
                    record
                });
                Ok(Value::Function(zun_core::FunctionHandle::new_bound(
                    record.addr() as usize,
                )))
            }
            "functionConstruct" => self.function_construct(args),
            "functionBoxIs" => {
                // Handle identity between a `functionBox` record and a function.
                let boxed = unbox_arg(args.first().ok_or(RunError::BadToken)?)?;
                let target = match args.get(1).ok_or(RunError::BadToken)? {
                    Value::Function(handle) => *handle,
                    _ => return Err(RunError::BadToken),
                };
                Ok(Value::Bool(matches!(boxed, Value::Function(stored) if stored == target)))
            }
            "functionBox" => {
                // Wrap a callable in a GC-traced object so it can ride through
                // an `Any`-boxing argument lane. The callable lives in a
                // nameless internal slot (its captured environment stays
                // traced), which is the sole marker `unbox_function_box` keys
                // on: a string key made every user object carrying it a
                // function.
                let target = match args.first().ok_or(RunError::BadToken)? {
                    Value::Function(handle) => *handle,
                    _ => return Err(RunError::BadToken),
                };
                let record = zun_gc::with_current_heap_mut(|heap| heap.alloc_function_box(target));
                Ok(Value::Object(record))
            }
            _ => Err(RunError::BadToken),
        }
    }
}
