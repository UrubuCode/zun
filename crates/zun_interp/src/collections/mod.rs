//! Managed collection dispatch extracted from the interpreter core.

pub(super) use super::state::{
    Aggregate, CombinatorKind, ExecutionFrame, ExecutionOutcome, Reaction, ReactionKind, TimerEntry,
};
pub(super) use super::value::Value;
pub(super) use super::{Interp, RunError};
pub(super) use zun_il::{decode_one, Opcode};
pub(super) use zun_module::read_body;
pub(super) use zun_sched::{Continuation, ContinuationId, Settlement, TaskId};

pub(crate) mod add_any;
mod dynamic_arithmetic;
mod array_construct;
mod array_iterate;
mod array_mutate;
mod dynamic_call;
mod iterators;
pub(crate) mod iterator_helpers;
mod mapset;
pub(crate) mod native_subclass;
mod misc_ops;

mod object_core;
mod object_descriptor;
mod object_primitive;

mod function;
mod function_chain;
mod host_inspection;
pub(crate) use function_chain::InheritedStatic;
mod promise;
pub(crate) mod proxy;
mod reflect;
mod reflect_builtin;
mod to_string_tag;
mod regexp;
mod string_num;

mod bigint;
mod buffer;
mod compression;
mod class_decorator;
mod error_own;
mod generator;
mod runtime_async;
mod runtime_class_proxy;
mod runtime_coerce;
mod runtime_descriptor;
mod runtime_iter;
mod runtime_reaction;
mod runtime_typed_array;
mod weak;

/// `Promise.withResolvers` settle modes, stored in the settler record's
/// `__settleMode` slot (as a float `Any`).
pub(super) const SETTLE_RESOLVE: f64 = 0.0;
pub(super) const SETTLE_REJECT: f64 = 1.0;

/// Resolve a value to a heap object, following an `Any` payload. Promoted from
/// the preamble closure of `call_managed_collection_inner` so extracted helper
/// submodules can share it.
pub(crate) fn object(value: &Value) -> Option<zun_gc::Obj> {
    match value {
        Value::Object(object) => Some(*object),
        Value::Any(any) => any
            .as_object()
            .map(|address| unsafe { zun_gc::Obj::from_addr(address as *mut u64) }),
        _ => None,
    }
}

/// Set by the first accessor defined on an array index; until then no element
/// read has to look for one.
pub(crate) static ARRAY_ACCESSORS: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// The object whose property table holds the own properties scripts stored on
/// `value`: the object itself, or the expando bag standing for a function or a
/// class value. `None` for a primitive.
pub(super) fn property_holder(value: &Value) -> Option<zun_gc::Obj> {
    if let Some(token) = Interp::class_token_of(value) {
        return Some(Interp::class_expando_bag(token));
    }
    match unbox_arg(value) {
        Ok(Value::Function(handle)) => Some(crate::function_expando_bag(handle)),
        _ => object(value),
    }
}

/// Box a value into a heap `Any` cell. Promoted from the preamble closure.
pub(super) fn any(value: &Value) -> Option<zun_core::Any> {
    zun_gc::with_current_heap_mut(|heap| value.box_any_cell(heap))
}

/// A valid weak key: an object (or a function, via its cell). Promoted from the
/// preamble closure.
pub(super) fn weak_key(value: &Value) -> Option<zun_gc::Obj> {
    // A callable carried through `any` arrives as a function cell, and each
    // carrier can be a different cell: keyed by the cell, `m.set(f, i)` through
    // an array and `m.get(f)` on the function missed each other. Resolve to the
    // handle first, which `function_cell` then maps to one cell per function.
    let unwrapped = match value {
        Value::Any(_) | Value::Object(_) => {
            let concrete = crate::proto_methods::proto_concrete(value.clone());
            matches!(concrete, Value::Function(_)).then_some(concrete)
        }
        _ => None,
    };
    let value = unwrapped.as_ref().unwrap_or(value);
    match value {
        Value::Function(handle) => Some(zun_gc::with_current_heap_mut(|heap| {
            heap.function_cell(*handle)
        })),
        // A class value is a legal weak key. It has no heap object of its own;
        // its expando bag (anchored on the realm global, one per class) stands
        // for it, so the key outlives every collection like the class does.
        Value::Any(any) if any.as_class_descriptor().is_some() => {
            any.as_class_descriptor().map(Interp::class_expando_bag)
        }
        // An unregistered symbol (user-created or well-known) is a legal weak key.
        Value::Any(any) if any.as_symbol().is_some() => {
            let id = any.as_symbol()?;
            if zun_gc::with_current_heap(|heap| heap.symbol_key_for(id).is_some()) {
                None
            } else {
                Some(zun_gc::with_current_heap_mut(|heap| heap.symbol_cell(id)))
            }
        }
        other => object(other).filter(|candidate| {
            zun_gc::with_current_heap(|heap| heap.bigint_value(*candidate).is_none())
        }),
    }
}

/// A Promise callback argument: a function value, or absent (the lowering
/// passes `null`/`undefined` for an omitted `then`/`catch`/`finally` slot).
/// Promoted from the preamble closure.
pub(super) fn callback_arg(value: Option<&Value>) -> Option<zun_core::FunctionHandle> {
    // A function carried by an `any` may arrive as a cell or a `functionBox`.
    let value = unbox_arg(value?).ok()?;
    match zun_gc::with_current_heap(|heap| unbox_function_box(value, heap)) {
        Value::Function(handle) => Some(handle),
        _ => None,
    }
}

impl<'a> Interp<'a> {
    /// Run `callback` over a Map / Set with a live cursor: entries appended
    /// while iterating are visited, deleted entries are skipped.
    #[allow(clippy::while_let_loop)] // cursor loop has several distinct break conditions
    pub(super) fn collection_for_each(
        &mut self,
        object: zun_gc::Obj,
        callback: zun_core::FunctionHandle,
        is_set: bool,
    ) -> Result<Value, RunError> {
        // The cursor loop invokes the callback, which re-enters managed code and can collect;
        // the receiver is read back through its guard (it is also the pinned collection).
        zun_gc::root!(object = object);
        zun_gc::root!(callback = callback);
        zun_gc::with_current_heap_mut(|heap| heap.collection_pin(object.get(), true));
        let mut outcome = Ok(Value::Void);
        let mut index = 0usize;
        loop {
            let Some(slot) =
                zun_gc::with_current_heap(|heap| heap.collection_cursor(object.get(), index))
            else {
                break;
            };
            index += 1;
            let Some((key, value)) = slot else { continue };
            let receiver = Value::Any(zun_core::Any::object(object.get().addr() as usize));
            let callback_args = if is_set {
                vec![Value::Any(key), Value::Any(key), receiver]
            } else {
                vec![Value::Any(value), Value::Any(key), receiver]
            };
            if let Err(error) = self.invoke_callback(callback.get(), callback_args) {
                outcome = Err(error);
                break;
            }
        }
        zun_gc::with_current_heap_mut(|heap| heap.collection_pin(object.get(), false));
        outcome
    }

    pub(crate) fn call_managed_collection(
        &mut self,
        name: &str,
        args: &[Value],
    ) -> Result<Value, RunError> {
        self.call_managed_routed(name, Probes::ALL, args)
    }

    /// The managed dispatch with the per-name probe decisions already made
    /// (see [`Probes`]). A caller that has a resolved route passes its probes;
    /// everything else goes through [`Self::call_managed_collection`], which
    /// keeps every probe on.
    pub(crate) fn call_managed_routed(
        &mut self,
        name: &str,
        probes: Probes,
        args: &[Value],
    ) -> Result<Value, RunError> {
        // `recv.m?.(..)` probe: a `?`-prefixed member is called if it resolves and
        // otherwise answers `undefined`.
        let dynamic = probes.dynamic_call && name.starts_with("dynamicCall");
        if dynamic {
            if let Some(Value::Str(member)) = args.get(1) {
                if let Some(real) = member.strip_prefix('?') {
                    let mut stripped = args.to_vec();
                    stripped[1] = Value::Str(real.into());
                    OPTIONAL_PROBE.with(|flag| flag.set(true));
                    let outcome = self.call_managed_collection_inner(name, probes, &stripped);
                    OPTIONAL_PROBE.with(|flag| flag.set(false));
                    return match outcome {
                        Err(RunError::BadToken) => Ok(Value::Any(zun_core::Any::void())),
                        other => other,
                    };
                }
            }
        }
        let result = self.call_managed_collection_inner(name, probes, args);
        // A dynamic member call that resolved to nothing is a JS TypeError.
        if matches!(result, Err(RunError::BadToken)) && dynamic {
            if let Some(inherited) = self.inherited_object_method(args) {
                return inherited;
            }
            if let Some(Value::Str(member)) = args.get(1) {
                let member = member.to_string();
                if let Some(object) =
                    self.new_error_object("TypeError", &format!("{member} is not a function"))
                {
                    return Err(RunError::Thrown(Value::Object(object)));
                }
            }
        }
        result
    }

    pub(super) fn call_managed_collection_inner(
        &mut self,
        name: &str,
        probes: Probes,
        args: &[Value],
    ) -> Result<Value, RunError> {
        // The typed-array intrinsics are generated from the master table in
        // `zun_core`, so every kind the checker accepts runs on Tier 0.
        // A Node `Buffer` keeps its own `fill`, whose arguments are validated
        // rather than clamped, and whose value may be a string or a view. A
        // Buffer *is* a `Uint8Array`, so the typed-array intrinsic the checker
        // folds onto would otherwise answer -- only the brand tells them apart.
        if probes.fill && name.ends_with("ArrayFill") {
            if let Some(view) = args.first().and_then(object) {
                if zun_gc::with_current_heap(|heap| heap.is_node_buffer(view)) {
                    return self.call_managed_collection("nodeBufferFill", args);
                }
            }
        }
        let typed_answer = match probes.typed {
            TypedProbe::Never => None,
            TypedProbe::Op(op) => Some(crate::typed_arrays::run(op, args)),
            TypedProbe::Unknown => crate::typed_arrays::call(name, args),
        };
        if let Some(result) = typed_answer {
            // A view constructor the buffer cannot back (misaligned or
            // out-of-range window) is a RangeError, not a malformed call.
            if matches!(result, Err(RunError::BadToken)) && name.ends_with("ArrayNew") {
                // The message names the offending length, as V8 does.
                let shown = match args.first() {
                    Some(Value::Int(n, _)) => format!(": {n}"),
                    Some(Value::Float(n, _)) => format!(": {}", zun_natives::js_to_radix_string(*n, None).unwrap_or_default()),
                    _ => String::new(),
                };
                return match self.new_error_object("RangeError", &format!("Invalid typed array length{shown}")) {
                    Some(error) => Err(RunError::Thrown(Value::Object(error))),
                    None => result,
                };
            }
            return result;
        }
        if probes.node_buffer {
            if let Some(result) = self.node_buffer_checked(name, args) {
                return result;
            }
            if let Some(result) = crate::node_buffer::call(name, args) {
                return result;
            }
        }
        if let Some(result) = self.call_typed_array_ext(name, args) {
            if matches!(result, Err(RunError::BadToken)) && name == "typedArrayTrackingNew" {
                return match self.new_error_object("RangeError", "Invalid typed array length") {
                    Some(error) => Err(RunError::Thrown(Value::Object(error))),
                    None => result,
                };
            }
            return result;
        }
        if let Some(result) = self.call_decorator_native(name, args) {
            return result;
        }
        self.guard_array_native(name, args)?;
        // Reflection over a regexp sees its `lastIndex` as a real own property.
        if matches!(
            name,
            "reflectSet"
                | "reflectSetReceiver"
                | "reflectHas"
                | "reflectDelete"
                | "reflectOwnKeys"
                | "reflectDefineProperty"
                | "objectDefineProperty"
                | "objectDefineProperties"
                | "objectGetOwnPropertyDescriptor"
                | "objectGetOwnPropertyDescriptors"
                | "objectGetOwnPropertyNames"
                | "objectKeys"
                | "objectValues"
                | "objectEntries"
                | "objectFreeze"
                | "objectIsFrozen"
                | "objectSeal"
                | "objectIsSealed"
                | "objectPreventExtensions"
                | "reflectPreventExtensions"
                | "objectIsExtensible"
                | "objectHasOwn"
                | "deleteStrict"
        ) {
            let regex_target = args.first().and_then(object);
            if let Some(target) = regex_target {
                zun_gc::with_current_heap_mut(|heap| {
                    if heap.regex_source(target).is_some() {
                        heap.regex_materialize_last_index(target);
                    }
                });
            }
        }
        match name {
            "bufferNew" => self.col_buffer(name, args),
            "bufferMarkShared" => self.col_buffer(name, args),
            "dynamicBase" => {
                // Recorded as a hidden global, the way class prototypes are:
                // `$dynamicBase#<rid>` names the run-time value whose statics
                // the class inherits.
                let rid = match args.first().ok_or(RunError::BadToken)? {
                    Value::Int(value, _) => *value as u32,
                    Value::Float(value, _) => *value as u32,
                    _ => return Err(RunError::BadToken),
                };
                let Value::Str(base) = unbox_arg(args.get(1).ok_or(RunError::BadToken)?)? else {
                    return Err(RunError::BadToken);
                };
                zun_gc::with_current_heap_mut(|heap| {
                    let global = heap.global_object();
                    let handle = heap.intern_string(base.to_string());
                    heap.dynamic_define(
                        global,
                        format!("$dynamicBase#{rid}"),
                        zun_core::Any::string(handle),
                        false,
                    );
                });
                Ok(Value::Void)
            }
            "nullPrototype" => {
                // `class C extends null {}`: the prototype object inherits
                // nothing, so `C.prototype.toString` is undefined and
                // `Object.getPrototypeOf(C.prototype)` is null.
                let rid = match args.first().ok_or(RunError::BadToken)? {
                    Value::Int(value, _) => *value as u32,
                    Value::Float(value, _) => *value as u32,
                    _ => return Err(RunError::BadToken),
                };
                let proto = self.class_prototype_object(rid);
                zun_gc::with_current_heap_mut(|heap| {
                    heap.dynamic_set_prototype(proto, Some(zun_core::Any::null()))
                });
                Ok(Value::Void)
            }
            "bufferLength" => self.col_buffer(name, args),
            "bufferSlice" => self.col_buffer(name, args),
            "bufferResizableNew" => self.col_buffer(name, args),
            "bufferResize" => self.col_buffer(name, args),
            "bufferTransfer" | "bufferTransferFixed" => self.col_buffer(name, args),
            "bufferDetached" => self.col_buffer(name, args),
            "bufferMaxByteLength" => self.col_buffer(name, args),
            "bufferResizable" => self.col_buffer(name, args),
            "bufferGetU8" => self.col_buffer(name, args),
            "bufferSetU8" => self.col_buffer(name, args),
            "bufferReadU32" => self.col_buffer(name, args),
            "bufferWriteU32" => self.col_buffer(name, args),
            "bufferReadF64" => self.col_buffer(name, args),
            "bufferWriteF64" => self.col_buffer(name, args),
            "dataViewNew" => self.col_buffer(name, args),
            "dataViewTrackingNew" => self.col_buffer(name, args),
            "dataViewLength" => self.col_buffer(name, args),
            "dataViewByteLength" => self.col_buffer(name, args),
            "dataViewByteOffset" => self.col_buffer(name, args),
            "dataViewBuffer" => self.col_buffer(name, args),
            "isView" => self.col_buffer(name, args),
            "dataViewGetU32" => self.col_buffer(name, args),
            "dataViewSetU32" => self.col_buffer(name, args),
            "dataViewGetInt8" => self.col_buffer(name, args),
            "dataViewSetInt8" => self.col_buffer(name, args),
            "dataViewGetUint8" => self.col_buffer(name, args),
            "dataViewSetUint8" => self.col_buffer(name, args),
            "dataViewGetInt16" => self.col_buffer(name, args),
            "dataViewSetInt16" => self.col_buffer(name, args),
            "dataViewGetInt32" => self.col_buffer(name, args),
            "dataViewSetInt32" => self.col_buffer(name, args),
            "dataViewGetFloat32" => self.col_buffer(name, args),
            "dataViewSetFloat32" => self.col_buffer(name, args),
            "dataViewGetFloat16" => self.col_buffer(name, args),
            "dataViewSetFloat16" => self.col_buffer(name, args),
            "dataViewGetInt64" => self.col_buffer(name, args),
            "dataViewSetInt64" => self.col_buffer(name, args),
            "dataViewGetUint64" => self.col_buffer(name, args),
            "dataViewSetUint64" => self.col_buffer(name, args),
            "dataViewGetU16" => self.col_buffer(name, args),
            "dataViewSetU16" => self.col_buffer(name, args),
            "dataViewGetF64" => self.col_buffer(name, args),
            "dataViewSetF64" => self.col_buffer(name, args),
            "arrayIteratorNew" => self.col_iterator(name, args),
            "stringSplit" => self.col_iterator(name, args),
            "stringIteratorNew" => self.col_iterator(name, args),
            "arrayIteratorNext" => self.col_iterator(name, args),
            "arrayIteratorDone" => self.col_iterator(name, args),
            "setIteratorNew" => self.col_iterator(name, args),
            "setIteratorNext" => self.col_iterator(name, args),
            "setIteratorDone" => self.col_iterator(name, args),
            "mapIteratorNew" => self.col_iterator(name, args),
            "mapIteratorNext" => self.col_iterator(name, args),
            "mapIteratorDone" => self.col_iterator(name, args),
            "generatorIteratorNew" => self.col_generator(name, args),
            "generatorIteratorNewArgs" => self.col_generator(name, args),
            "generatorIteratorDone" => self.col_generator(name, args),
            "symbolIteratorCall" => self.col_generator(name, args),
            "generatorIteratorClose" => self.col_generator(name, args),
            "generatorIteratorNext" => self.col_generator(name, args),
            "mapNew" => self.col_mapset(name, args),
            "mapFrom" => self.col_mapset(name, args),
            "mapSet" => self.col_mapset(name, args),
            "mapSetChain" => self.col_mapset(name, args),
            "setAddChain" => self.col_mapset(name, args),
            "mapSetI32" => self.col_mapset(name, args),
            "mapSetI64" => self.col_mapset(name, args),
            "mapSetF64" => self.col_mapset(name, args),
            "mapHasI32" => self.col_mapset(name, args),
            "mapHasI64" => self.col_mapset(name, args),
            "mapHasF64" => self.col_mapset(name, args),
            "mapGetI32Or" => self.col_mapset(name, args),
            "mapGetI64Or" => self.col_mapset(name, args),
            "mapGetF64Or" => self.col_mapset(name, args),
            "mapDeleteI32" => self.col_mapset(name, args),
            "mapDeleteI64" => self.col_mapset(name, args),
            "mapDeleteF64" => self.col_mapset(name, args),
            "mapGet" => self.col_mapset(name, args),
            "optionalProbeOk" => self.col_mapset(name, args),
            "mapHas" => self.col_mapset(name, args),
            "mapSize" => self.col_mapset(name, args),
            "mapDelete" => self.col_mapset(name, args),
            "mapClear" => self.col_mapset(name, args),
            "mapValues" => self.col_mapset(name, args),
            "mapKeys" | "mapEntries" => self.col_mapset(name, args),
            "mapForEach" => self.col_mapset(name, args),
            "setNew" => self.col_mapset(name, args),
            "setFrom" => self.col_mapset(name, args),
            "setFromIterable" => self.col_mapset(name, args),
            "mapFromIterable" => self.col_mapset(name, args),
            "setAdd" => self.col_mapset(name, args),
            "setAddI32" => self.col_mapset(name, args),
            "setAddI64" => self.col_mapset(name, args),
            "setAddF64" => self.col_mapset(name, args),
            "setHasI32" => self.col_mapset(name, args),
            "setHasI64" => self.col_mapset(name, args),
            "setHasF64" => self.col_mapset(name, args),
            "setDeleteI32" => self.col_mapset(name, args),
            "setDeleteI64" => self.col_mapset(name, args),
            "setDeleteF64" => self.col_mapset(name, args),
            "setHas" => self.col_mapset(name, args),
            "setSize" => self.col_mapset(name, args),
            "setDelete" => self.col_mapset(name, args),
            "setClear" => self.col_mapset(name, args),
            "setValues" => self.col_mapset(name, args),
            "setEntries" => self.col_mapset(name, args),
            "setForEach" => self.col_mapset(name, args),
            "weakMapNew" => self.col_weak(name, args),
            "weakMapSet" => self.col_weak(name, args),
            "weakMapGet" => self.col_weak(name, args),
            "weakMapHas" => self.col_weak(name, args),
            "weakMapDelete" => self.col_weak(name, args),
            "weakSetNew" => self.col_weak(name, args),
            "weakSetAdd" => self.col_weak(name, args),
            "weakSetHas" => self.col_weak(name, args),
            "weakSetDelete" => self.col_weak(name, args),
            "weakRefNew" => self.col_weak(name, args),
            "weakRefDeref" => self.col_weak(name, args),
            "regexpNew" => self.col_regexp(name, args),
            "regexpExec" => self.col_regexp(name, args),
            "regexpTest" => self.col_regexp(name, args),
            "regexpLastIndex" => self.col_regexp(name, args),
            "regexpSetLastIndex" => self.col_regexp(name, args),
            "regexpReplaceAllGuard" => self.col_regexp(name, args),
            "regexpMatch" => self.col_regexp(name, args),
            "stringMatchAll" => self.col_regexp(name, args),
            "bigIntNew" => self.col_bigint(name, args),
            "bigIntFromNumber" => self.col_bigint(name, args),
            "bigIntFromAny" => self.col_bigint(name, args),
            "bigIntToStringRadix" => self.col_bigint(name, args),
            "bigIntUshr" => self.col_bigint(name, args),
            "bigIntPow" | "bigIntAnd" | "bigIntOr" | "bigIntXor" | "bigIntShl" | "bigIntShr" => {
                self.col_bigint(name, args)
            }
            "bigIntNot" => self.col_bigint(name, args),
            "bigIntAsIntN" | "bigIntAsUintN" => self.col_bigint(name, args),
            "bigIntAdd" | "bigIntSub" | "bigIntMul" | "bigIntDiv" | "bigIntRem"
            | "bigIntCompare" | "bigIntEq" | "bigIntNe" | "bigIntLt" | "bigIntLe" | "bigIntGt"
            | "bigIntGe" => self.col_bigint(name, args),
            "bigIntNeg" => self.col_bigint(name, args),
            "bigIntToString" => self.col_bigint(name, args),
            "regexpIsMatch" => self.col_regexp(name, args),
            "regexpSearch" | "regexpSplit" | "regexpSplitLimit" | "regexpReplace" => {
                self.col_regexp(name, args)
            }
            "regexpSource" => self.col_regexp(name, args),
            "regexpFlags" | "regexpFlag" => self.col_regexp(name, args),
            "finalizationRegistryNew" => self.col_weak(name, args),
            "finalizationRegister" => self.col_weak(name, args),
            "finalizationUnregister" => self.col_weak(name, args),
            "collectionHas" => self.col_reflect(name, args),
            "symbolHas" => self.col_reflect(name, args),
            "reflectHas" => self.col_reflect(name, args),
            "arrayDeleteIndex" => self.col_misc(name, args),
            "arrayMakeHole" => self.col_misc(name, args),
            "arrayPushHole" => self.col_misc(name, args),
            "setCallArgc" => self.col_misc(name, args),
            "argumentsObject" => self.col_misc(name, args),
            "generatorReturnValue" => self.col_misc(name, args),
            "asyncAwaitMark" => self.col_misc(name, args),
            "asyncGenResume" => self.col_misc(name, args),
            "syncIterOpen" => self.col_misc(name, args),
            "asyncIterOpen" => self.col_misc(name, args),
            "generatorSent" => self.col_misc(name, args),
            "forInHas" | "chainHas" => self.col_misc(name, args),
            "arrayHas" => self.col_misc(name, args),
            "reflectDelete" => self.col_reflect(name, args),
            "deleteStrict" => self.col_reflect(name, args),
            "reflectSet" | "reflectSetReceiver" | "reflectRequireObject" | "reflectGetReceiver" => {
                self.col_reflect(name, args)
            }
            "proxyNew" => self.col_proxy(name, args),
            "proxyGet" => self.col_proxy(name, args),
            "proxySet" => self.col_proxy(name, args),
            "proxyHas" | "proxyDelete" => self.col_proxy(name, args),
            "proxyNewCallable" | "proxyRevocable" => self.col_proxy(name, args),
            "proxyApply" => self.col_proxy(name, args),
            "replaceFn" => self.col_string_num(name, args),
            "stringMethod" => self.col_string_num(name, args),
            "dynamicCall0" | "dynamicCall1" | "dynamicCall2" | "dynamicCall3" | "dynamicCall4"
            | "dynamicCall5" | "dynamicCall6" => self.col_dynamic_call(name, args),
            "dynamicConstruct" => self.col_class_decorator(name, args),
            "dynamicSetFunction" => self.col_class_decorator(name, args),
            "decoratorAddInitializer" => self.col_class_decorator(name, args),
            "decoratorRunInitializers" => self.col_class_decorator(name, args),
            "classBox" => self.col_class_decorator(name, args),
            "reflectConstruct" | "reflectConstructNew" => self.col_reflect(name, args),
            "proxyConstruct" => match self.construct_if_bound_class(args) {
                Some(built) => built,
                None => self.col_proxy(name, args),
            },
            "applyDecorator" => self.col_class_decorator(name, args),
            "classSetSymbolFunction" | "classSetSymbolGetter" => {
                self.col_class_decorator(name, args)
            }
            "classSetMethod" => self.col_class_decorator(name, args),
            "classSetFieldDefault" => self.col_class_decorator(name, args),
            "dynamicSetSymbolFunction" => self.col_class_decorator(name, args),
            "instanceofBuiltin" => self.col_class_decorator(name, args),
            "instanceofDynamic" => {
                // §13.10.2: a proxy on the right answers through its traps.
                if let Some(proxy) = args.get(1).and_then(object).filter(|found| {
                    zun_gc::with_current_heap(|heap| {
                        heap.proxy_target(*found).is_some() || heap.proxy_is_revoked(*found)
                    })
                }) {
                    let value = args.first().ok_or(RunError::BadToken)?.clone();
                    return self.proxy_has_instance(value, proxy);
                }
                // `x instanceof boundClass` tests against the class (§7.3.22).
                let class = args.get(1).and_then(|right| match unbox_arg(right) {
                    Ok(Value::Function(handle)) => Self::bound_class(handle),
                    _ => None,
                });
                match (args.first(), class) {
                    (Some(value), Some((token, _))) => {
                        let class = zun_core::Any::class_descriptor(token);
                        self.col_class_decorator(name, &[value.clone(), Value::Any(class)])
                    }
                    _ => self.col_class_decorator(name, args),
                }
            }
            "stringCoerce" | "stringCoerceStrict" => self.col_string_num(name, args),
            "splitLimit" => self.col_string_num(name, args),
            "numberCoerce" => self.col_string_num(name, args),
            "mathApply" => self.col_string_num(name, args),
            "numberCoerceStrict" => self.col_string_num(name, args),
            "looseEquals" => self.col_string_num(name, args),
            "numberToFixedJs"
            | "numberToExponentialJs"
            | "numberToPrecisionJs"
            | "numberToStringRadixJs" => self.col_string_num(name, args),
            "stringSymbolDispatch" => self.col_string_num(name, args),
            "addAny" => {
                // Both operands plain numbers: nothing below can change the answer.
                // Anything else declines and falls through to the general path.
                if let Some(sum) = add_any::try_numeric_add(args) {
                    return Ok(sum);
                }
                // ECMAScript `+`: ToPrimitive(default) on each operand, then
                // string concat if either is a string, else numeric add.
                // BigInt operands: two BigInts add; a BigInt mixed with a non-string
                // primitive is a TypeError; with a string it concatenates.
                {
                    let big = |v: Option<&Value>| -> bool {
                        match v.and_then(|v| unbox_arg(v).ok()) {
                            Some(Value::Object(obj)) => {
                                zun_gc::with_current_heap(|heap| heap.bigint_value(obj).is_some())
                            }
                            _ => false,
                        }
                    };
                    let (a_big, b_big) = (big(args.first()), big(args.get(1)));
                    if a_big && b_big {
                        return self.call_managed_collection(
                            "bigIntAdd",
                            &[unbox_arg(&args[0])?, unbox_arg(&args[1])?],
                        );
                    }
                    if a_big || b_big {
                        let other = if a_big { args.get(1) } else { args.first() };
                        let is_str_or_obj = matches!(
                            other.and_then(|v| unbox_arg(v).ok()),
                            Some(Value::Str(_)) | Some(Value::Object(_))
                        );
                        if !is_str_or_obj {
                            return Err(RunError::Native(
                                "TypeError: Cannot mix BigInt and other types, use explicit conversions".into(),
                            ));
                        }
                    }
                }
                let mut prims = Vec::with_capacity(2);
                for index in 0..2 {
                    if let Some(Value::Any(any)) = args.get(index) {
                        if any.tag() == zun_core::AnyTag::Symbol {
                            let other_is_string = matches!(
                                args.get(1 - index).map(unbox_arg),
                                Some(Ok(Value::Str(_)))
                            );
                            let kind = if other_is_string { "string" } else { "number" };
                            return Err(RunError::Native(format!(
                                "TypeError: Cannot convert a Symbol value to a {kind}"
                            )));
                        }
                    }
                    let value = unbox_arg(args.get(index).ok_or(RunError::BadToken)?)?;
                    let prim = match value {
                        Value::Object(obj) => {
                            let overridden = self.array_own_primitive(obj, "default")?;
                            if let Some(primitive) = overridden {
                                primitive
                            } else if let Some(text) = self.array_join_dyn(obj, ",")? {
                                Value::Str(text.into())
                            } else {
                                // The fallback below reads the object again after managed code ran.
                                zun_gc::root!(held = obj);
                                match self.ordinary_to_primitive(obj, "default")? {
                                    Some(prim) => prim,
                                    // A regexp's primitive is `/source/flags`,
                                    // through the one canonical assembly. The
                                    // ordinary path cannot find its `toString`,
                                    // so without this `"x" + /a/g` answered
                                    // `"x[object Object]"`. It is consulted
                                    // *after* `ordinary_to_primitive` so a
                                    // user-defined `toString` still wins.
                                    None => match zun_gc::with_current_heap(|heap| {
                                        regex_to_string(heap, held.get())
                                    }) {
                                        Some(text) => Value::Str(text.into()),
                                        None => Value::Str(
                                            self.default_object_string(held.get())?.into(),
                                        ),
                                    },
                                }
                            }
                        }
                        // A built-in function is an object whose primitive is its
                        // native-code text.
                        Value::Function(function) => {
                            match self.function_own_primitive(function, "default")? {
                                Some(primitive) => primitive,
                                None => Value::Str(
                                    self.native_function_text(&Value::Function(function))
                                        .unwrap_or_default()
                                        .into(),
                                ),
                            }
                        }
                        other => match self.native_function_text(&other) {
                            Some(text) => Value::Str(text.into()),
                            None => other,
                        },
                    };
                    prims.push(prim);
                }
                // A symbol that came out of ToPrimitive (`Object(sym) + ""`)
                // refuses the same way a symbol operand does. The guard above
                // only sees a symbol *operand*, so the wrapper slipped through
                // and concatenated as its placeholder text.
                for (index, prim) in prims.iter().enumerate() {
                    if matches!(prim, Value::Any(any) if any.as_symbol().is_some()) {
                        let kind = if matches!(prims.get(1 - index), Some(Value::Str(_))) {
                            "string"
                        } else {
                            "number"
                        };
                        return Err(RunError::Native(format!(
                            "TypeError: Cannot convert a Symbol value to a {kind}"
                        )));
                    }
                }
                let result = if prims.iter().any(|p| matches!(p, Value::Str(_))) {
                    let operand = |p: &Value| -> zun_core::ZStr {
                        match p {
                            Value::Str(text) => text.clone(),
                            other => self
                                .native_function_text(other)
                                .unwrap_or_else(|| other.display())
                                .into(),
                        }
                    };
                    Value::Str(operand(&prims[0]).concat(&operand(&prims[1])))
                } else {
                    let left = self.to_number_value(prims[0].clone())?;
                    let right = self.to_number_value(prims[1].clone())?;
                    add_any::add_numbers(left, right)
                };
                Ok(add_any::box_sum(result))
            }
            "functionApply" => self.col_function(name, args),
            "functionCallSpread" => self.col_function(name, args),
            "functionBind" => self.col_function(name, args),
            "functionConstruct" => self.col_function(name, args),
            "functionBoxIs" => self.col_function(name, args),
            "functionBox" => self.col_function(name, args),
            "arrayForEach" | "arrayMap" | "arrayFilter" | "arrayFind" | "arrayFindIndex"
            | "arraySome" | "arrayEvery" => self.col_array_iterate(name, args),
            "arrayReduce" | "arrayReduceRight" => self.col_array_iterate(name, args),
            "arraySortBy" | "arraySortDefault" => self.col_array_iterate(name, args),
            "arrayJoin" => self.col_array_iterate(name, args),
            "arrayShift" => self.col_array_iterate(name, args),
            "arrayUnshift" => self.col_array_iterate(name, args),
            "arraySplice" => self.col_array_iterate(name, args),
            "arrayAt" => self.col_array_iterate(name, args),
            "arrayFindLast" | "arrayFindLastIndex" => self.col_array_iterate(name, args),
            "arrayFlat" => self.col_array_iterate(name, args),
            "arrayFlatMap" => self.col_array_iterate(name, args),
            "arrayGroup" | "arrayGroupToMap" => self.col_array_iterate(name, args),
            "arrayKeys" | "arrayValues" | "arrayEntries" => self.col_array_iterate(name, args),
            "arrayFill" | "arrayCopyWithin" => self.col_array_iterate(name, args),
            "methodCallSpread" => self.col_array_iterate(name, args),
            "arraySliceArgs" => self.col_array_mutate(name, args),
            "arraySpliceArgs" => self.col_array_mutate(name, args),
            "arraySpliceInsert" => self.col_array_mutate(name, args),
            "arraySlice" => self.col_array_mutate(name, args),
            "arraySliceRange" => self.col_array_mutate(name, args),
            "arrayReverse" => self.col_array_mutate(name, args),
            "arrayIndexOf" | "arrayLastIndexOf" | "arrayIncludes" => {
                self.col_array_mutate(name, args)
            }
            "anyIsUndefined" => self.col_array_mutate(name, args),
            "coalesceUndefined" => self.col_array_mutate(name, args),
            "objectRest" => self.col_array_mutate(name, args),
            "arrayReduceNoInit" | "arrayReduceRightNoInit" => self.col_array_mutate(name, args),
            "arrayToSorted" | "arrayToSortedBy" => self.col_array_mutate(name, args),
            "arrayToReversed" => self.col_array_mutate(name, args),
            "arrayWith" => self.col_array_mutate(name, args),
            "arrayToSpliced" => self.col_array_mutate(name, args),
            "arrayConcat" => self.col_array_mutate(name, args),
            "arrayIsArray" => {
                if let Some(value) = args.first() {
                    self.proxy_check_is_array(value)?;
                }
                self.col_array_construct(name, args)
            }
            "arrayDestructure" => self.col_array_construct(name, args),
            "arrayLikeFill" => self.col_array_construct(name, args),
            "arrayLikeReverse" => self.col_array_construct(name, args),
            "arrayLikePush" | "arrayLikePop" => self.col_array_construct(name, args),
            "arrayFromArrayLike" | "arrayFromArgumentList" | "arraySearchReceiver" => {
                self.col_array_construct(name, args)
            }
            "destructOpen" => self.col_array_construct(name, args),
            "destructStep" => self.col_array_construct(name, args),
            "destructRest" => self.col_array_construct(name, args),
            "destructFinish" => self.col_array_construct(name, args),
            "arrayFrom" | "arrayFromMapped" => self.col_array_construct(name, args),
            "arraySpreadAppend" => self.col_array_construct(name, args),
            "promiseNew" => self.col_promise(name, args),
            "promiseWithResolvers" => self.col_promise(name, args),
            "promiseNewExecutor" => self.col_promise(name, args),
            "promiseResolve" => self.col_promise(name, args),
            "promiseReject" => self.col_promise(name, args),
            "promiseState" => self.col_promise(name, args),
            "promiseResult" => self.col_promise(name, args),
            "promiseIsReady" => self.col_promise(name, args),
            "promiseThen" => self.col_promise(name, args),
            "promiseCatch" => self.col_promise(name, args),
            "promiseFinally" => self.col_promise(name, args),
            "promiseResolveStatic" => self.col_promise(name, args),
            "promiseRejectStatic" => self.col_promise(name, args),
            "promiseAll" | "promiseAllSettled" | "promiseRace" | "promiseAny" => {
                self.col_promise(name, args)
            }
            "setTimeout" | "setInterval" | "setImmediate" => self.col_promise(name, args),
            "setTimeoutArgs" | "setIntervalArgs" => self.col_promise(name, args),
            "clearTimeout" | "clearInterval" => self.col_promise(name, args),
            "queueMicrotask" => self.col_promise(name, args),
            "objectForInKeys" => self.col_object_core(name, args),
            "objectKeys" => self.col_object_core(name, args),
            "objectValues" => self.col_object_core(name, args),
            "objectEntries" => self.col_object_core(name, args),
            "objectAssign" => self.col_object_assign(name, args),
            "globalSet" => self.col_object_core(name, args),
            "globalDefineBuiltin" => self.col_object_core(name, args),
            "globalGet" => self.col_object_core(name, args),
            "globalRead" => self.col_object_core(name, args),
            "globalAssign" => self.col_object_core(name, args),
            "moduleSet" => self.col_object_core(name, args),
            "realmDescriptor" => self.col_object_core(name, args),
            "classDescriptorToken" => self.col_object_core(name, args),
            "symbolNew" => self.col_object_core(name, args),
            "symbolFor" => self.col_object_core(name, args),
            "symbolKeyFor" => self.col_object_core(name, args),
            "symbolWellKnown" => self.col_object_core(name, args),
            "symbolDescription" => self.col_object_core(name, args),
            "objectFreeze" => self.col_object_core(name, args),
            "objectIsFrozen" => self.col_object_core(name, args),
            "objectCreate" => self.col_object_core(name, args),
            "objectGetPrototypeOf" => self.col_object_core(name, args),
            "objectJsonStringify" | "objectRawJson" | "objectIsRawJson" => {
                self.col_object_core(name, args)
            }
            "objectPrototype" => self.col_object_core(name, args),
            "regexpPrototype" | "stringPrototype" | "functionPrototype" => self.col_object_core(name, args),
            "objectSetPrototypeOf" | "reflectSetPrototypeOf" => self.col_object_core(name, args),
            "templateObject" => self.col_object_descriptor(name, args),
            "objectGroupBy" => self.col_object_descriptor(name, args),
            "objectFromEntries" => self.col_object_descriptor(name, args),
            "objectIs" => self.col_object_descriptor(name, args),
            "objectHasOwn" => self.col_object_descriptor(name, args),
            "objectProtoCall" => self.object_proto_call(args),
            "indirectEval" => self.indirect_eval(args),
            "asyncContextGet" => Ok(self.async_state.context.0.clone()),
            "asyncContextSet" => {
                let value = args.first().map_or(Ok(Value::Void), unbox_arg)?;
                self.async_state.context = crate::state::ContextValue(value);
                Ok(Value::Void)
            }
            "dynamicArithmetic" => self.dynamic_arithmetic(args),
            "proxyDetails" | "privateSymbol" | "collectGarbage" | "garbageCollections"
            | "heapStatistics" | "eventLoopMetrics" => self.host_inspection(name, args),
            "takeNewTarget" => Ok(self.take_new_target()),
            "newTargetClass" => self.new_target_class(args),
            "replacedMethod" => {
                if let Some(Value::Str(name)) = args.first() {
                    self.replaced_methods.insert(name.to_string());
                }
                Ok(Value::Void)
            }
            "onUncaughtException" | "onUnhandledRejection" => self.set_host_hook(name, args),
            "objectIsPrototypeOf" => self.col_object_descriptor(name, args),
            "objectDefineProperty" | "reflectDefineProperty" => {
                self.col_object_descriptor(name, args)
            }
            "objectDefineProperties" => self.col_object_descriptor(name, args),
            "objectGetOwnPropertyDescriptor" => self.col_object_descriptor(name, args),
            "objectGetOwnPropertyDescriptors" => self.col_object_descriptor(name, args),
            "objectGetOwnPropertyNames" => self.col_object_descriptor(name, args),
            "reflectOwnKeys" => self.col_object_descriptor(name, args),
            "objectGetOwnPropertySymbols" => self.col_object_descriptor(name, args),
            "objectSeal" => self.col_object_descriptor(name, args),
            "objectIsSealed" => self.col_object_descriptor(name, args),
            "objectPreventExtensions" => self.col_object_descriptor(name, args),
            "reflectPreventExtensions" => self.col_object_descriptor(name, args),
            "objectIsExtensible" => self.col_object_descriptor(name, args),
            "objectPropertyIsEnumerable" => self.col_object_descriptor(name, args),
            "captureStackTrace" => self.col_object_descriptor(name, args),
            "typeofAny" => self.col_object_descriptor(name, args),
            "objectToStringTag" => self.col_object_descriptor(name, args),
            "instanceofClass" => self.col_object_descriptor(name, args),
            "hasPrivateBrand" => self.col_object_descriptor(name, args),
            "compressionChunk" | "compressionCompress" | "compressionDecompress" => {
                self.col_compression(name, args)
            }
            "serialize" => self.col_object_descriptor(name, args),
            "deserialize" => self.col_object_descriptor(name, args),
            _ => Err(RunError::BadToken),
        }
    }
}

/// Settlement of a managed Promise, read into owned data so it survives a
/// re-entry that may relocate the heap.
pub(super) enum PromiseSettlement {
    Pending,
    Resolved(zun_core::Any),
    /// The display message plus an optional first-class reason value (an object
    /// such as an `AggregateError`, or any boxed value) when the rejection
    /// carried one.
    Rejected(String, Option<zun_core::Any>),
}

/// A stored reaction callback's function handle, if present.
pub(super) fn as_function(value: &Option<Value>) -> Option<zun_core::FunctionHandle> {
    match value {
        Some(Value::Function(handle)) => Some(*handle),
        _ => None,
    }
}

/// The real wall-clock time in milliseconds, read through the `zun:core`
/// `time` group's `nowMillis` native. Used only as the *base* the virtual timer clock is
/// seeded from; the event loop advances from there by fast-forward.
pub(super) fn real_now_millis(output: &mut dyn super::Output) -> i64 {
    match zun_natives::resolve("time", "nowMillis") {
        Some((id, _)) => match zun_natives::dispatch(id, &[], output) {
            Ok(zun_natives::NativeValue::Int(ms)) => ms,
            _ => 0,
        },
        None => 0,
    }
}

/// Unwrap a `functionBox` wrapper back to its callable. Function values cannot
/// be boxed into `Any`, so a function carried through an `Any`-boxing argument
/// lane (the bound-function record's `__args` array) is wrapped in a dynamic
/// object holding the callable in a nameless internal slot. A plain object
/// without that slot, and every non-object value, passes through unchanged --
/// a program's object carrying a property named `__boxedFn` included, which is
/// what the old string-key encoding took for a box.
pub(crate) fn unbox_function_box(value: Value, heap: &zun_gc::Heap) -> Value {
    if let Value::Object(object) = value {
        if let Some(handle) = heap.boxed_function(object) {
            return Value::Function(handle);
        }
    }
    value
}

/// Render a thrown value / rejection reason as a Promise rejection message
/// (Zun's managed Promise stores a string reason). A boxed `Any` is unwrapped
/// first, so a `string` reason survives being carried as `any`.
pub(super) fn value_to_error_string(value: &Value) -> String {
    match value {
        Value::Str(message) => message.to_string(),
        Value::Any(any) => match zun_gc::with_current_heap(|heap| Value::unbox_any(*any, heap)) {
            Some(Value::Str(message)) => message.to_string(),
            Some(inner) => inner.display(),
            None => value.display(),
        },
        other => other.display(),
    }
}

/// Interpret an argument as a `[[Prototype]]` link: `null`/`undefined` clears
/// it, an object reference becomes the prototype, anything else is ignored.
pub(super) fn prototype_from_arg(value: &Value) -> Option<zun_core::Any> {
    match value {
        Value::Null | Value::Void => None,
        // A function has no heap object of its own, so the link goes to its
        // expando bag -- which `Object.getPrototypeOf` already reads back as
        // the function. Without this `Object.create(fn)` lost the prototype.
        Value::Function(handle) => {
            let bag = crate::function_expando_bag(*handle);
            // Reflection answers the function, not the bag.
            let cell = zun_gc::with_current_heap_mut(|heap| heap.function_cell(*handle));
            crate::record_linked_function_bag(bag, zun_core::Any::object(cell.addr() as usize));
            Some(zun_core::Any::object(bag.addr() as usize))
        }
        Value::Object(object) => Some(zun_core::Any::object(object.addr() as usize)),
        Value::Any(any) => match any.tag() {
            zun_core::AnyTag::Null | zun_core::AnyTag::Void => None,
            zun_core::AnyTag::Object => Some(*any),
            _ => None,
        },
        _ => None,
    }
}

/// The target element kind a `from`/`of` static carries, decoded from its
/// table-order discriminant argument.
pub(super) fn kind_arg(value: Option<&Value>) -> Result<zun_core::TypedElement, RunError> {
    match value.ok_or(RunError::BadToken)? {
        Value::Int(value, _) => {
            zun_core::TypedElement::from_index(*value as u32).ok_or(RunError::BadToken)
        }
        _ => Err(RunError::BadToken),
    }
}

/// Coerce a boxed value to a property-key string (ECMAScript ToPropertyKey for
/// the string cases this floor supports).
pub(super) fn stringify_any(any: zun_core::Any, heap: &zun_gc::Heap) -> Option<String> {
    match Value::unbox_any(any, heap)? {
        Value::Str(text) => Some(text.to_string()),
        Value::Int(value, _) => Some(value.to_string()),
        Value::Float(value, _) => Some(zun_natives::format_float(value)),
        Value::Bool(value) => Some(value.to_string()),
        // A nested array joins recursively (`[[1, 2], 3].join()` is "1,2,3").
        Value::Object(obj) => {
            if let Some(big) = heap.bigint_value(obj) {
                return Some(big.to_string());
            }
            // A regex element: `String([/a/])` is "/a/", so `[/a/] == "/a/"`
            // is true. Without this the element stringified to nothing and
            // the comparison was false, while `String(/a/)` on its own was
            // right -- the two went down different paths.
            if let Some(text) = regex_to_string(heap, obj) {
                return Some(text);
            }
            let length = heap.array_len(obj)?;
            let parts: Vec<String> = (0..length)
                .map(|index| {
                    let element = heap
                        .array_get(obj, index)
                        .unwrap_or_else(zun_core::Any::void);
                    stringify_any(element, heap).unwrap_or_default()
                })
                .collect();
            Some(parts.join(","))
        }
        _ => None,
    }
}

/// Unbox an argument to its concrete value (an `Any` carrier is unwrapped).
pub(super) fn unbox_arg(value: &Value) -> Result<Value, RunError> {
    let concrete = match value {
        Value::Any(any) => zun_gc::with_current_heap(|heap| Value::unbox_any(*any, heap))
            .ok_or(RunError::BadToken)?,
        other => other.clone(),
    };
    // Also unwrap a function *cell*. A function stored in a container comes
    // back as an object holding the handle, and that cell was visible to every
    // native that inspects an argument: `Object.getOwnPropertyNames(f)` and
    // `Object.keys(f)` answered `["__boxedFn"]`, leaking what was then the
    // internal slot name to user code (it has no name now), while `"length" in f`,
    // `getOwnPropertyDescriptor(f, "length")`,
    // `getPrototypeOf(f) === Function.prototype` and `f instanceof Function`
    // all answered for the cell instead of the function. The cell carries a
    // callable through `any`-typed storage; it is never a value the language
    // should show.
    Ok(zun_gc::with_current_heap(|heap| {
        unbox_function_box(concrete, heap)
    }))
}

/// ECMAScript truthiness for a callback result (unboxing an `Any` carrier
/// first): `false`, `0`/`NaN`, `""`, `null` and `undefined` are falsy; every
/// object, function and non-empty string is truthy.
pub(crate) fn is_truthy(value: &Value, heap: &zun_gc::Heap) -> bool {
    let concrete = match value {
        Value::Any(any) => Value::unbox_any(*any, heap).unwrap_or(Value::Void),
        other => other.clone(),
    };
    match concrete {
        Value::Bool(flag) => flag,
        Value::Int(number, _) => number != 0,
        Value::Float(number, _) => number != 0.0 && !number.is_nan(),
        Value::Str(text) => !text.is_empty(),
        Value::Null | Value::Void => false,
        Value::Object(object) => !heap
            .bigint_value(object)
            .map(|big| big.is_zero())
            .unwrap_or(false),
        Value::Function(_) | Value::Any(_) => true,
    }
}

/// `Array.prototype.toString` (join with `,`) for an array object, or `None`
/// when `obj` is not an array.
pub(crate) fn array_join_text(obj: zun_gc::Obj) -> Option<String> {
    zun_gc::with_current_heap(|heap| {
        let length = heap.array_len(obj)?;
        let mut parts = Vec::with_capacity(length);
        for index in 0..length {
            let element = heap
                .array_get(obj, index)
                .unwrap_or_else(zun_core::Any::void);
            parts.push(stringify_any(element, heap).unwrap_or_default());
        }
        Some(parts.join(","))
    })
}

/// Whether the prototype chain of an ordinary object reaches
/// `Object.prototype`. The link is implicit (`None`) on a plain object and an
/// explicit `null` ends the chain (`Object.create(null)`), so nothing found
/// past such an end may come from `Object.prototype`.
pub(crate) fn inherits_object_prototype(heap: &zun_gc::Heap, start: zun_gc::Obj) -> bool {
    let mut current = start;
    for _ in 0..1024 {
        let Some(link) = heap.dynamic_prototype(current) else {
            return true;
        };
        let Some(address) = link.as_object() else {
            return false;
        };
        current = unsafe { zun_gc::Obj::from_addr(address as *mut u64) };
    }
    true
}

/// EscapeRegExpPattern: the pattern text as it reads between two slashes. A
/// `/` outside a character class and a line terminator are escaped, and an
/// empty pattern is `(?:)`.
pub(crate) fn escape_regex_source(source: &str) -> String {
    if source.is_empty() {
        return "(?:)".to_string();
    }
    let mut out = String::with_capacity(source.len());
    let mut in_class = false;
    let mut chars = source.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                out.push(c);
                match chars.next() {
                    // An escaped line terminator keeps one backslash.
                    Some('\n') => out.push('n'),
                    Some('\r') => out.push('r'),
                    Some('\u{2028}') => out.push_str("u2028"),
                    Some('\u{2029}') => out.push_str("u2029"),
                    Some(next) => out.push(next),
                    None => {}
                }
                continue;
            }
            '[' => in_class = true,
            ']' => in_class = false,
            '/' if !in_class => out.push('\\'),
            '\n' => {
                out.push_str("\\n");
                continue;
            }
            '\r' => {
                out.push_str("\\r");
                continue;
            }
            '\u{2028}' => {
                out.push_str("\\u2028");
                continue;
            }
            '\u{2029}' => {
                out.push_str("\\u2029");
                continue;
            }
            _ => {}
        }
        out.push(c);
    }
    out
}

/// A regexp object's string form, `/source/flags`, with the flags in canonical
/// order; `None` when `obj` is not a regexp. The one assembly every
/// stringification path (`String(re)`, `re.toString()`, template literals)
/// goes through.
pub(crate) fn regex_to_string(heap: &zun_gc::Heap, obj: zun_gc::Obj) -> Option<String> {
    let source = escape_regex_source(heap.regex_source(obj)?);
    let flags = zun_core::ordered_flags(heap.regex_flags(obj).unwrap_or(""));
    Some(format!("/{source}/{flags}"))
}

/// ECMAScript strict equality (`===`); with `zero_aware` it is SameValueZero
/// (`NaN` equals `NaN`, as `includes` requires).
pub(super) fn strict_equals(left: &Value, right: &Value, zero_aware: bool) -> bool {
    let number = |value: &Value| match value {
        Value::Int(value, _) => Some(*value as f64),
        Value::Float(value, _) => Some(*value),
        _ => None,
    };
    if let (Some(left), Some(right)) = (number(left), number(right)) {
        if left.is_nan() && right.is_nan() {
            return zero_aware;
        }
        return left == right;
    }
    same_value(left, right)
}

/// ECMAScript `SameValue`: like `===` but `NaN` equals `NaN` and `+0` differs
/// from `-0`. Numbers compare by IEEE-754 bit pattern after the `NaN` check.
pub(super) fn same_value(left: &Value, right: &Value) -> bool {
    // Two BigInts are the same value when their digits are, which is what
    // `===` already answers through `bigIntEq`. Comparing the boxes instead
    // made `Object.is(1n, 1n)` **false**, and `Object.is(-0n, 0n)` with it --
    // BigInt has no negative zero, so node says true for both. A BigInt
    // reaches here either boxed in an `Any` or as a bare `Value::Object`, so
    // both spellings are resolved before the match below.
    let as_obj = |value: &Value| match value {
        Value::Object(object) => Some(*object),
        Value::Any(any) => any
            .as_object()
            .map(|address| unsafe { zun_gc::Obj::from_addr(address as *mut u64) }),
        _ => None,
    };
    // A function is boxed anew each time it enters an `any`.
    let function = |value: &Value| match value {
        Value::Function(handle) => Some(*handle),
        other => as_obj(other)
            .and_then(|object| zun_gc::with_current_heap(|heap| heap.boxed_function(object))),
    };
    if let Some(function_of_left) = function(left) {
        return function(right) == Some(function_of_left);
    }
    if let (Some(left), Some(right)) = (as_obj(left), as_obj(right)) {
        if let Some(same) = zun_gc::with_current_heap(|heap| {
            let left = heap.bigint_value(left)?.clone();
            let right = heap.bigint_value(right)?.clone();
            Some(left == right)
        }) {
            return same;
        }
    }
    let number = |value: &Value| match value {
        Value::Int(value, _) => Some(*value as f64),
        Value::Float(value, _) => Some(*value),
        _ => None,
    };
    if let (Some(left), Some(right)) = (number(left), number(right)) {
        if left.is_nan() && right.is_nan() {
            return true;
        }
        return left.to_bits() == right.to_bits();
    }
    match (left, right) {
        (Value::Bool(left), Value::Bool(right)) => left == right,
        (Value::Str(left), Value::Str(right)) => left == right,
        (Value::Object(left), Value::Object(right)) => left.addr() == right.addr(),
        (Value::Null, Value::Null) => true,
        (Value::Void, Value::Void) => true,
        (Value::Any(left), Value::Any(right)) => {
            // Two BigInts are the same value when their digits are, which is
            // what `===` already answers through `bigIntEq`. Comparing the
            // boxes instead made `Object.is(1n, 1n)` **false**, and
            // `Object.is(-0n, 0n)` with it -- BigInt has no negative zero, so
            // node says true for both.
            if let (Some(left), Some(right)) = (left.as_object(), right.as_object()) {
                let left = unsafe { zun_gc::Obj::from_addr(left as *mut u64) };
                let right = unsafe { zun_gc::Obj::from_addr(right as *mut u64) };
                if let Some(same) = zun_gc::with_current_heap(|heap| {
                    let left = heap.bigint_value(left)?.clone();
                    let right = heap.bigint_value(right)?.clone();
                    Some(left == right)
                }) {
                    return same;
                }
            }
            match (left.as_symbol(), right.as_symbol()) {
                (Some(left), Some(right)) => left == right,
                _ => false,
            }
        }
        _ => false,
    }
}

/// Marker slot naming a holder object that carries a suspended function value.
pub(super) const GENERATOR_FUNCTION_SLOT: &str = "$genfn";

/// Box a value for a generator's saved frame. Function values have no `Any`
/// form, so they ride in a holder object's function slot.
pub(crate) fn gen_box(value: &Value, heap: &mut zun_gc::Heap) -> Option<zun_core::Any> {
    if let Value::Function(function) = value {
        let holder = heap.alloc_dynamic();
        heap.dynamic_set_function(holder, GENERATOR_FUNCTION_SLOT.to_string(), *function);
        return Some(zun_core::Any::object(holder.addr() as usize));
    }
    value.box_any(heap)
}

/// Inverse of [`gen_box`].
pub(super) fn gen_unbox(any: zun_core::Any, heap: &zun_gc::Heap) -> Option<Value> {
    let value = Value::unbox_any(any, heap)?;
    if let Value::Object(object) = &value {
        if let Some(function) = heap.dynamic_get_function(*object, GENERATOR_FUNCTION_SLOT) {
            return Some(Value::Function(function));
        }
    }
    Some(value)
}

/// The built-in constructor name of a runtime-owned heap object (`Array`,
/// `Map`, `Set`, `Promise`, `RegExp`, plain `Object`), or `None` for a typed
/// class instance.
pub(crate) fn builtin_constructor_name(
    heap: &zun_gc::Heap,
    obj: zun_gc::Obj,
) -> Option<&'static str> {
    if heap.array_len(obj).is_some() {
        Some("Array")
    } else if heap.map_len(obj).is_some() {
        Some("Map")
    } else if heap.set_len(obj).is_some() {
        Some("Set")
    } else if heap.is_weak_collection(obj) {
        if heap.is_weak_set(obj) {
            Some("WeakSet")
        } else {
            Some("WeakMap")
        }
    } else if heap.is_weak_ref(obj) {
        Some("WeakRef")
    } else if heap.finalization_registry_cleanup(obj).is_some() {
        Some("FinalizationRegistry")
    } else if heap.promise_state(obj).is_some() {
        Some("Promise")
    } else if heap.regex_source(obj).is_some() {
        Some("RegExp")
    } else if heap.date_millis(obj).is_some() {
        Some("Date")
    } else if let Some(kind) = heap.typed_array_element(obj) {
        Some(kind.js_name())
    } else if heap.buffer_len(obj).is_some() {
        Some("ArrayBuffer")
    } else if heap.data_view_buffer(obj).is_some() {
        Some("DataView")
    } else if heap.is_dynamic_object(obj)
        && !heap.is_instance_bag(obj)
        && heap.dynamic_get(obj, "constructor").is_none()
        && heap.dynamic_get_function(obj, "constructor").is_none()
    {
        Some("Object")
    } else {
        None
    }
}

thread_local! {
    /// Set while a `recv.m?.(..)` probe call runs: a missing member answers
    /// `BadToken` (-> `undefined`) instead of throwing `TypeError`.
    static OPTIONAL_PROBE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

thread_local! {
    /// Set for exactly one dynamic member call: the call is a *borrowed built-in*
    /// (`Array.prototype.push.call(x, ...)`, and `super.push(...)` in a class
    /// extending `Array`), so a same-named method the receiver inherits from a
    /// class prototype must not be selected, or an override that delegates to
    /// the built-in would call itself forever.
    static BUILTIN_MEMBER_ONLY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Mark the next dynamic member call as a borrowed built-in.
///
/// **Invariant:** the call to this function must sit immediately before the
/// dynamic member call it describes, with nothing fallible in between. The
/// mark is consumed by the first `take_builtin_member_only` that runs, so a
/// request whose call never happens -- because a step between them returned
/// `Err` -- would hand the mark to the next, unrelated dynamic call and make
/// it select a built-in over an inherited override.
pub(crate) fn request_builtin_member_only() {
    BUILTIN_MEMBER_ONLY.with(|flag| flag.set(true));
}

/// Consume the borrowed-built-in mark (see [`request_builtin_member_only`]).
pub(crate) fn take_builtin_member_only() -> bool {
    BUILTIN_MEMBER_ONLY.with(|flag| flag.replace(false))
}

/// How Node words the offending value in an `ERR_INVALID_ARG_TYPE` message
/// (`Received undefined`, `Received type string ('abc')`, ...), without the
/// leading `Received `.
pub(crate) fn describe_received(value: &Value) -> String {
    match value {
        Value::Void => "undefined".to_string(),
        Value::Null => "null".to_string(),
        Value::Str(text) => {
            let text = text.to_string();
            let shown: String = if text.chars().count() > 28 {
                format!("{}...", text.chars().take(25).collect::<String>())
            } else {
                text
            };
            format!("type string ('{shown}')")
        }
        Value::Bool(flag) => format!("type boolean ({flag})"),
        Value::Int(number, _) => format!("type number ({number})"),
        Value::Float(number, _) if number.fract() == 0.0 && number.is_finite() => {
            format!("type number ({})", *number as i64)
        }
        Value::Float(number, _) => format!("type number ({number})"),
        _ => "an instance of Object".to_string(),
    }
}

/// The callable behind a value handed to a built-in that takes a callback.
///
/// A plain function arrives as `Value::Function`, but a **bound** function
/// travels through an `Any` lane as a `functionBox` object (see
/// [`unbox_function_box`]), so matching only on `Value::Function` rejected
/// every bound callback: `xs.map(f.bind(null))` answered
/// `TypeError: invalid argument to built-in function` for `map`, `filter`,
/// `forEach` and the rest, where node runs it.
pub(crate) fn callback_handle(value: &Value) -> Option<zun_core::FunctionHandle> {
    match value {
        Value::Function(handle) => Some(*handle),
        Value::Object(object) => {
            zun_gc::with_current_heap(|heap| heap.boxed_function(*object))
                .or_else(|| callable_proxy_handle(*object))
        }
        Value::Any(any) => {
            let inner = zun_gc::with_current_heap(|heap| Value::unbox_any(*any, heap))?;
            match inner {
                Value::Any(_) => None,
                other => callback_handle(&other),
            }
        }
        _ => None,
    }
}

/// The function value a callable proxy stands for where a function is expected
/// (`xs.map(proxy)`): calling it performs the proxy's `[[Call]]` (§10.5.12),
/// with the handle's environment keeping the proxy alive. A revoked proxy is
/// still callable and throws when called. A proxy's target exists before the
/// proxy does, so the forward through a chain of proxies is finite.
fn callable_proxy_handle(object: zun_gc::Obj) -> Option<zun_core::FunctionHandle> {
    let callable = zun_gc::with_current_heap(|heap| {
        (heap.proxy_target(object).is_some() || heap.proxy_is_revoked(object))
            && heap.proxy_is_callable(object)
    });
    callable.then(|| {
        zun_core::FunctionHandle::new_builtin_method_with_env(
            crate::property_ops::BUILTIN_PROXY_FORWARD,
            object.addr() as usize,
        )
    })
}

/// Which of the probes ahead of the main dispatch can ever answer a name,
/// decided once when a builtin id is resolved (see `builtins::Route`) instead
/// of by testing the name on every call. A probe left `true` / `Unknown` still
/// runs exactly as before, in the same order, so every precedence survives:
/// the Node `Buffer` brand check on `...ArrayFill` runs ahead of the typed-array
/// intrinsic because a `Buffer` is a `Uint8Array`, and the typed-array probe
/// runs ahead of the Node-buffer, typed-array-extension, decorator and
/// array-integrity probes and the main dispatch.
#[derive(Clone, Copy)]
pub(crate) struct Probes {
    /// The name may be a `...ArrayFill` native (the Node `Buffer` brand check).
    pub(crate) fill: bool,
    /// What the typed-array probe does for the name.
    pub(crate) typed: TypedProbe,
    /// The name may be a `nodeBuffer*` native.
    pub(crate) node_buffer: bool,
    /// The name may be a `dynamicCall*` native (optional-member probe).
    pub(crate) dynamic_call: bool,
}

impl Probes {
    /// Every probe on and nothing pre-resolved: the behaviour of a caller that
    /// only has a name.
    pub(crate) const ALL: Probes = Probes {
        fill: true,
        typed: TypedProbe::Unknown,
        node_buffer: true,
        dynamic_call: true,
    };
}

/// The typed-array probe's decision for one name.
#[derive(Clone, Copy)]
pub(crate) enum TypedProbe {
    /// Not resolved: parse the name.
    Unknown,
    /// The name is not a typed-array intrinsic.
    Never,
    /// The resolved typed-array operation.
    Op(crate::typed_arrays::TypedOp),
}
