//! Resolution of native builtin ids to interpreter-floor ("managed") handlers.
//!
//! A `CallBuiltin` carries a numeric id. The first call of an id resolves it to
//! a [`Route`] -- the handler name, whether a `Map` / `Set` prototype patch can
//! intercept it, and which of the probes that precede the main dispatch can
//! ever apply to it -- and every later call indexes that record. Nothing here
//! is a second copy of builtin knowledge: the name lists below are the
//! interpreter's existing "which natives run on the managed floor" tables, and
//! the typed-array operation comes from the table-generated
//! `typed_arrays::resolve`.

use super::collections::{Probes, TypedProbe};
use super::native::{from_native_value, owned_native_args, to_native_arg};
use super::stack::{pop_n, push};
use super::{Interp, RunError, Value};

/// What one managed builtin id resolves to.
#[derive(Clone, Copy)]
pub(crate) struct Route {
    /// The handler name (kept for the per-family handlers and diagnostics).
    pub(crate) name: &'static str,
    /// `(class, member)` when a program can replace this native on a `Map` /
    /// `Set` prototype and have the replacement win.
    intercept: Option<(&'static str, &'static str)>,
    /// The probes ahead of the main dispatch that can ever answer this name.
    pub(crate) probes: Probes,
}

thread_local! {
    /// Routes indexed by builtin id; `None` outer = not resolved yet, `None`
    /// inner = not a managed builtin.
    static ROUTES: std::cell::RefCell<Vec<Option<Option<Route>>>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Memoized classification of a builtin id as an interpreter-floor ("managed")
/// native. The underlying lookups scan name tables, so they run once per id.
fn managed_route(id: u32) -> Option<Route> {
    let index = id as usize;
    if let Some(Some(hit)) = ROUTES.with(|routes| routes.borrow().get(index).copied()) {
        return hit;
    }
    let route = resolve_route(id);
    ROUTES.with(|routes| {
        let mut routes = routes.borrow_mut();
        if routes.len() <= index {
            routes.resize(index + 1, None);
        }
        routes[index] = Some(route);
    });
    route
}

fn resolve_route(id: u32) -> Option<Route> {
    let name = managed_collection_builtin(id)
        .or_else(|| managed_buffer_builtin(id))
        .or_else(|| managed_node_buffer_builtin(id))
        .or_else(|| managed_typeinfo_builtin(id))
        .or_else(|| managed_error_builtin(id))
        .or_else(|| managed_timers_builtin(id))
        .or_else(|| managed_realm_builtin(id))
        .or_else(|| managed_object_ext_builtin(id))
        .or_else(|| managed_codegen_builtin(id))
        .or_else(|| managed_host_hooks_builtin(id))
        .or_else(|| managed_brand_builtin(id))
        .or_else(|| managed_shared_buffer_builtin(id))
        .or_else(|| managed_class_shape_builtin(id))
        .or_else(|| managed_new_target_builtin(id))
        .or_else(|| managed_typed_array_any_builtin(id))
        .or_else(|| managed_array_ext_builtin(id))
        .or_else(|| managed_compression_builtin(id))
        .or_else(|| managed_number_builtin(id))?;
    // A chaining member (`Map.prototype.set`, `Set.prototype.add`) returns the
    // collection, so a typed call lowers to its own `*Chain` native rather than
    // the plain one named in `COLLECTION_METHODS`. Matching only the plain name
    // left exactly those two invisible to a prototype patch, while `get`, `has`
    // and `delete` were seen -- which is why `new Set([...])` ignored a patched
    // `add` and `s.add(1)` did too.
    let chain_member = match name {
        "mapSetChain" => Some(("Map", "set")),
        "setAddChain" => Some(("Set", "add")),
        _ => None,
    };
    let intercept = chain_member.or_else(|| {
        crate::property_ops::COLLECTION_METHODS
            .iter()
            .find(|(.., native, _, _)| *native == name)
            .map(|(class, member, ..)| (*class, *member))
    });
    let probes = Probes {
        // The Node `Buffer` brand check runs on the `...ArrayFill` natives only.
        fill: name.ends_with("ArrayFill"),
        // `typed_arrays::resolve` answers `Some` for exactly the typed-array
        // intrinsics, so any other name skips that probe.
        typed: match crate::typed_arrays::resolve(name) {
            Some(op) => TypedProbe::Op(op),
            None => TypedProbe::Never,
        },
        // Both Node-buffer probes only act on `nodeBuffer*` names.
        node_buffer: name.starts_with("nodeBuffer"),
        // Only the `dynamicCall0..6` natives take the optional-member path.
        dynamic_call: name.starts_with("dynamicCall"),
    };
    Some(Route { name, intercept, probes })
}

pub(super) fn call_builtin(
    interp: &mut Interp<'_>,
    id: i32,
    stack: &mut Vec<Value>,
) -> Result<(), RunError> {
    let id = id as u32;
    let mut args = pop_n(stack, zun_natives::param_count(id))?;
    // The arguments are off the interpreter stack now, so for the duration of
    // this call nothing else roots them: a callback's captured environment, or
    // a container the native is about to iterate, is reachable only from this
    // vector. Publish it as the innermost activation, with the caller's frame
    // as its parent, so a collection taken inside the native - including one
    // taken inside a callback the native re-enters - both keeps them alive and
    // rewrites them here when it moves them.
    let mut no_locals: [Value; 0] = [];
    let arg_link = crate::state::RootLink {
        stack: std::ptr::from_mut(args.as_mut_slice()),
        locals: std::ptr::from_mut(no_locals.as_mut_slice()),
        parent: interp.published_link(),
        marks: Default::default(),
    };
    let _arg_scope = interp.publish_native_link(&arg_link);
    if let Some(route) = managed_route(id) {
        let name = route.name;
        // A `Map` / `Set` method a program replaced on the prototype wins over
        // the built-in. A typed call site lowers straight to the native, so
        // without this the patch was invisible to `set.has(x)` while a dynamic
        // call saw it. Only this entry is intercepted: the engine's own
        // `call_managed_collection` calls are internal operations, which the
        // specification keeps away from a patched prototype.
        if let Some((class, js_name)) = route.intercept {
            if let Some(handle) = interp.installed_builtin_method(class, js_name) {
                let call_args =
                    interp.with_this_value(handle, args[0].clone(), args[1..].to_vec());
                let result = interp.invoke_function_value(handle, call_args)?;
                push(stack, result);
                return Ok(());
            }
        }
        push(stack, interp.call_managed_routed(name, route.probes, &args)?);
        return Ok(());
    }
    // `Boolean(x)` needs the heap to see through a boxed string (the native
    // only sees its handle), so truthiness is decided here. The dispatch id is
    // fixed per process, so resolve it once instead of on every CallBuiltin.
    static BOOLEAN_COERCE_ID: std::sync::OnceLock<Option<u32>> = std::sync::OnceLock::new();
    let boolean_coerce_id = *BOOLEAN_COERCE_ID
        .get_or_init(|| zun_natives::resolve_name("booleanCoerce").map(|(id, _)| id));
    if boolean_coerce_id == Some(id) {
        let flag = zun_gc::with_current_heap(|heap| crate::collections::is_truthy(&args[0], heap));
        push(stack, Value::Bool(flag));
        return Ok(());
    }
    // `zun:string` `length` and `concat` work on the string value itself: a
    // rope answers its length and joins in O(1), where handing the native a
    // `&str` would flatten it first.
    static STRING_ROPE_IDS: std::sync::OnceLock<(Option<u32>, Option<u32>)> =
        std::sync::OnceLock::new();
    let (string_length_id, string_concat_id) = *STRING_ROPE_IDS.get_or_init(|| {
        (
            zun_natives::resolve("string", "length").map(|(id, _)| id),
            zun_natives::resolve("string", "concat").map(|(id, _)| id),
        )
    });
    // `charCodeAtNum` / `charAtNum` read one code unit; on the `ZStr` that is
    // O(1) for an ASCII string (see `ZStr::unit_at`).
    static CHAR_ACCESS_IDS: std::sync::OnceLock<(Option<u32>, Option<u32>)> =
        std::sync::OnceLock::new();
    let char_access_ids = *CHAR_ACCESS_IDS.get_or_init(|| {
        (
            zun_natives::resolve("string", "charCodeAtNum").map(|(id, _)| id),
            zun_natives::resolve("string", "charAtNum").map(|(id, _)| id),
        )
    });
    match args.as_slice() {
        [Value::Str(text), index @ (Value::Float(..) | Value::Int(..))]
            if char_access_ids.0 == Some(id) || char_access_ids.1 == Some(id) =>
        {
            // Read the unit on the `ZStr` itself: a flat ASCII string answers
            // in O(1), where the `&str` native would walk from the start.
            let at = match index {
                Value::Int(n, _) => *n as f64,
                other => other.as_number(),
            };
            let unit = zun_core::string_ops::unit_at_number(text, at);
            let native = if char_access_ids.0 == Some(id) {
                zun_natives::NativeValue::Float(unit.map_or(f64::NAN, f64::from))
            } else {
                zun_natives::NativeValue::Str(
                    unit.map(|unit| zun_core::wtf16::from_units(&[unit]))
                        .unwrap_or_default(),
                )
            };
            push(stack, from_native_value(native, id));
            return Ok(());
        }
        [Value::Str(text)] if string_length_id == Some(id) => {
            push(stack, from_native_value(
                zun_natives::NativeValue::Int(text.len16() as i64),
                id,
            ));
            return Ok(());
        }
        [Value::Str(left), Value::Str(right)] if string_concat_id == Some(id) => {
            push(stack, Value::Str(left.concat(right)));
            return Ok(());
        }
        [Value::Str(text), rest @ ..] => {
            use crate::indexed_strings::{self, Answer};
            static INDEXED_IDS: std::sync::OnceLock<Vec<(u32, &'static str)>> =
                std::sync::OnceLock::new();
            let name = INDEXED_IDS
                .get_or_init(|| {
                    ["substring", "slice", "indexOf", "at", "codePointAt", "charCodeAt"]
                        .into_iter()
                        .filter_map(|name| Some((zun_natives::resolve("string", name)?.0, name)))
                        .collect()
                })
                .iter()
                .find(|(candidate, _)| *candidate == id)
                .map(|&(_, name)| name);
            let answer = match name.and_then(|name| indexed_strings::call(text, name, rest)) {
                Some(Answer::Text(part)) => Some(Value::Str(part)),
                Some(Answer::Number(value)) if !value.is_nan() => {
                    Some(from_native_value(zun_natives::NativeValue::Int(value as i64), id))
                }
                Some(Answer::Undefined) if name == Some("at") => {
                    Some(from_native_value(zun_natives::NativeValue::Void, id))
                }
                // Out of range is an error here: the native raises it.
                _ => None,
            };
            if let Some(answer) = answer {
                push(stack, answer);
                return Ok(());
            }
        }
        _ => {}
    }
    let owned = owned_native_args(&args);
    let native_args: Vec<zun_natives::NativeArg> = owned.iter().map(to_native_arg).collect();
    let result = zun_natives::dispatch(id, &native_args, interp.output)
        .map_err(|e| native_error_to_run_error(interp, e.0))?;
    push(stack, from_native_value(result, id));
    Ok(())
}

impl Interp<'_> {
    /// Run one `CallBuiltin` on `stack`: the inline number coercion first, then
    /// [`call_builtin`], with a native failure naming a prelude error class made
    /// into the thrown error object it stands for.
    ///
    /// The one body of the opcode, shared by the dispatch arm and by compiled
    /// code (`dyn_entry::builtin_call`). Routing a throw to a handler is the
    /// caller's: the result is `Err(Thrown(value))` for a throw (a native error
    /// of a prelude class, or a callback that threw) and `Err(Native(..))` for a
    /// failure no handler can catch.
    pub(crate) fn execute_builtin(
        &mut self,
        id: i32,
        stack: &mut Vec<Value>,
    ) -> Result<(), RunError> {
        if try_inline_number_coerce(id, stack) {
            return Ok(());
        }
        match call_builtin(self, id, stack).map_err(|error| match error {
            // This is where a nullish receiver on the **builtin** route ends
            // up, and the message says nothing about it: `t.xs.join(",")` and
            // `t.m.get(k)` on an unassigned `xs: number[]` / `m: Map<..>`
            // answer `TypeError: invalid argument to built-in function`, where
            // node answers `Cannot read properties of undefined (reading
            // 'join')` / `(reading 'get')`. Catchable, so no abort, but not
            // node's text. Naming the member here would mean either peeking
            // the receiver off the stack before every builtin call (a check on
            // the hot dispatch path) or deriving the member from the native's
            // name at each of the dozens of `object(args.first())` sites; both
            // are their own change. Recorded in `docs/refactor-findings.md`.
            RunError::BadToken => {
                RunError::Native("TypeError: invalid argument to built-in function".into())
            }
            other => other,
        }) {
            Err(RunError::Native(message)) => {
                // A native failure naming a prelude error class becomes a
                // catchable thrown error object.
                let exception = crate::native_error::split_native_error(&message)
                    .and_then(|(class, text)| self.make_error_value(class, text));
                Err(match exception {
                    Some(exception) => RunError::Thrown(exception),
                    None => RunError::Native(message),
                })
            }
            other => other,
        }
    }
}

/// A native failure whose message starts with `RangeError: ` or `TypeError: `
/// is thrown as a managed `Error` subclass instance (so `catch (e)` sees the
/// right `name` and `message`); any other message stays an interpreter error.
fn native_error_to_run_error(interp: &mut Interp<'_>, message: String) -> RunError {
    for class in ["RangeError", "TypeError", "ReferenceError"] {
        let Some(text) = message
            .strip_prefix(class)
            .and_then(|rest| rest.strip_prefix(": "))
        else {
            continue;
        };
        if let Some(object) = interp.new_error_object(class, text) {
            return RunError::Thrown(Value::Object(object));
        }
    }
    RunError::Native(message)
}

impl Interp<'_> {
    /// Allocate an instance of the Error-family class `class` (`message`,
    /// `stackFrames`, `cause` layout) without running its constructor.
    pub(crate) fn new_error_object(&mut self, class: &str, message: &str) -> Option<zun_gc::Obj> {
        self.alloc_error_record(class, message, "")
    }
}

pub(crate) fn managed_collection_builtin(id: u32) -> Option<&'static str> {
    [
        "bufferNew",
        "bufferLength",
        "bufferSlice",
        "bufferGetU8",
        "bufferSetU8",
        "mapNew",
        "mapSet",
        "mapGet",
        "mapHas",
        "mapSize",
        "optionalProbeOk",
        "mapDelete",
        "mapClear",
        "mapValues",
        "mapKeys",
        "mapEntries",
        "mapForEach",
        "mapFrom",
        "mapFromIterable",
        "setFromIterable",
        "setForEach",
        "setFrom",
        "mapHasF64",
        "mapGetF64Or",
        "mapSetF64",
        "mapDeleteF64",
        "mapHasI64",
        "mapGetI64Or",
        "mapSetI64",
        "mapDeleteI64",
        "mapHasI32",
        "mapGetI32Or",
        "mapSetI32",
        "mapDeleteI32",
        "setNew",
        "setAdd",
        "setHas",
        "setSize",
        "setDelete",
        "setClear",
        "setValues",
        "setEntries",
        "setHasF64",
        "setAddF64",
        "setDeleteF64",
        "setHasI64",
        "setAddI64",
        "setDeleteI64",
        "setHasI32",
        "setAddI32",
        "setDeleteI32",
        "weakMapNew",
        "weakMapSet",
        "weakMapGet",
        "weakMapHas",
        "weakMapDelete",
        "weakSetNew",
        "weakSetAdd",
        "weakSetHas",
        "weakSetDelete",
        "weakRefNew",
        "weakRefDeref",
        "regexpNew",
        "bigIntNew",
        "bigIntAdd",
        "bigIntSub",
        "bigIntMul",
        "bigIntDiv",
        "bigIntRem",
        "bigIntNeg",
        "bigIntCompare",
        "bigIntEq",
        "bigIntNe",
        "bigIntLt",
        "bigIntLe",
        "bigIntGt",
        "bigIntGe",
        "bigIntToString",
        "bigIntFromNumber",
        "bigIntFromAny",
        "bigIntToStringRadix",
        "bigIntPow",
        "bigIntAnd",
        "bigIntOr",
        "bigIntXor",
        "bigIntNot",
        "bigIntShl",
        "bigIntShr",
        "bigIntAsIntN",
        "bigIntAsUintN",
        "regexpIsMatch",
        "regexpExec",
        "regexpSearch",
        "regexpSplit",
        "regexpSplitLimit",
        "regexpReplace",
        "regexpSource",
        "regexpFlags",
        "regexpFlag",
        "regexpTest",
        "regexpLastIndex",
        "regexpSetLastIndex",
        "finalizationRegistryNew",
        "finalizationRegister",
        "finalizationUnregister",
        "reflectHas",
        "forInHas",
        "generatorSent",
        "asyncAwaitMark",
        "asyncGenResume",
        "asyncIterOpen",
        "syncIterOpen",
        "generatorReturnValue",
        "setCallArgc",
        "argumentsObject",
        "arrayMakeHole",
        "arrayDeleteIndex",
        "arrayPushHole",
        "arrayHas",
        "collectionHas",
        "reflectDelete",
        "reflectSet",
        "reflectSetReceiver",
        "reflectRequireObject",
        "reflectGetReceiver",
        "reflectDefineProperty",
        "deleteStrict",
        "objectPrototype",
        "regexpPrototype",
        "stringPrototype",
        "functionPrototype",
        "objectJsonStringify",
        "objectRawJson",
        "objectIsRawJson",
        "proxyNew",
        "proxyGet",
        "proxySet",
        "proxyHas",
        "proxyDelete",
        "dynamicSetFunction",
        "dynamicCall0",
        "dynamicCall1",
        "dynamicCall2",
        "dynamicCall3",
        "dynamicCall4",
        "dynamicCall5",
        "dynamicCall6",
        "stringMethod",
        "replaceFn",
        "dynamicConstruct",
        "promiseNew",
        "promiseWithResolvers",
        "promiseResolve",
        "promiseReject",
        "promiseState",
        "promiseResult",
        "promiseIsReady",
        "promiseThen",
        "promiseCatch",
        "promiseFinally",
        "promiseResolveStatic",
        "promiseRejectStatic",
        "promiseAll",
        "promiseAllSettled",
        "promiseRace",
        "promiseAny",
        "promiseNewExecutor",
        "objectKeys",
        "objectForInKeys",
        "objectValues",
        "objectEntries",
        "objectAssign",
        "objectFreeze",
        "objectIsFrozen",
        "objectCreate",
        "objectGetPrototypeOf",
        "objectSetPrototypeOf",
        "reflectSetPrototypeOf",
        "objectFromEntries",
        "objectGroupBy",
        "templateObject",
        "objectIs",
        "objectHasOwn",
        "objectIsPrototypeOf",
        "functionApply",
        "functionCallSpread",
        "functionBind",
        "arrayForEach",
        "arrayMap",
        "arrayFilter",
        "arrayFind",
        "arrayFindIndex",
        "arraySome",
        "arrayEvery",
        "arrayReduce",
        "arrayReduceRight",
        "arraySortBy",
        "arraySortDefault",
        "arrayJoin",
        "arrayShift",
        "arrayUnshift",
        "arraySplice",
        "globalSet",
        "globalGet",
        "globalRead",
        "realmDescriptor",
        "classDescriptorToken",
        "symbolNew",
        "symbolFor",
        "symbolKeyFor",
        "symbolWellKnown",
        "symbolDescription",
        "stringSplit",
        "dynamicSetSymbolFunction",
        "stringSymbolDispatch",
        "objectDefineProperty",
        "objectDefineProperties",
        "objectGetOwnPropertyDescriptor",
        "objectGetOwnPropertyDescriptors",
        "objectGetOwnPropertyNames",
        "objectSeal",
        "objectIsSealed",
        "objectPreventExtensions",
        "reflectPreventExtensions",
        "objectIsExtensible",
        "objectPropertyIsEnumerable",
        "stringMatchAll",
        "regexpReplaceAllGuard",
        "regexpMatch",
        "functionBox",
        "functionBoxIs",
        "mapSetChain",
        "setAddChain",
        "stringCoerce",
        "stringCoerceStrict",
        "applyDecorator",
        "classSetSymbolFunction",
        "serialize",
        "deserialize",
        "proxyNewCallable",
        "proxyApply",
        "objectGetOwnPropertySymbols",
        "reflectOwnKeys",
        "numberCoerce",
        "splitLimit",
        "addAny",
        "decoratorAddInitializer",
        "decoratorRunInitializers",
        "classBox",
        "reflectConstruct",
        "reflectConstructNew",
        "symbolHas",
        "proxyConstruct",
        "classSetMethod",
        "classSetFieldDefault",
        "functionConstruct",
        "classReplaceMethod",
        "classBoundMethod",
        "classMethodBox",
        "classSetFieldTransform",
        "classInstanceInit",
        "decoratorAddInstanceInitializer",
        "decoratorAccessGet",
        "decoratorAccessSet",
        "looseEquals",
        "numberCoerceStrict",
        "mathApply",
        "bigIntUshr",
        "proxyRevocable",
        "classSetSymbolGetter",
    ]
    .into_iter()
    .find(|&name| {
        zun_natives::resolve("collections", name)
            .or_else(|| zun_natives::resolve("promise", name))
            .or_else(|| zun_natives::resolve("serde", name))
            .map(|(candidate, _)| candidate)
            == Some(id)
    })
    .map(|v| v as _)
}

/// Recognize the Node `Buffer` intrinsics (the `nodeBuffer` namespace),
/// serviced on the interpreter's managed byte-view floor.
pub(crate) fn managed_node_buffer_builtin(id: u32) -> Option<&'static str> {
    [
        "nodeBufferFromString",
        "nodeBufferFromArray",
        "nodeBufferFromArrayBuffer",
        "nodeBufferAlloc",
        "nodeBufferAllocUnsafe",
        "nodeBufferConcat",
        "nodeBufferIsBuffer",
        "nodeBufferByteLength",
        "nodeBufferByteLengthAny",
        "nodeBufferToString",
        "nodeBufferWrite",
        "nodeBufferSlice",
        "nodeBufferFill",
        "nodeBufferEquals",
        "nodeBufferCopy",
        "nodeBufferReadUInt8",
        "nodeBufferWriteUInt8",
        "nodeBufferReadInt8",
        "nodeBufferWriteInt8",
        "nodeBufferReadUInt16LE",
        "nodeBufferWriteUInt16LE",
        "nodeBufferReadUInt16BE",
        "nodeBufferWriteUInt16BE",
        "nodeBufferReadInt16LE",
        "nodeBufferWriteInt16LE",
        "nodeBufferReadInt16BE",
        "nodeBufferWriteInt16BE",
        "nodeBufferReadUInt32LE",
        "nodeBufferWriteUInt32LE",
        "nodeBufferReadUInt32BE",
        "nodeBufferWriteUInt32BE",
        "nodeBufferReadInt32LE",
        "nodeBufferWriteInt32LE",
        "nodeBufferReadInt32BE",
        "nodeBufferWriteInt32BE",
        "nodeBufferReadBigInt64LE",
        "nodeBufferWriteBigInt64LE",
        "nodeBufferReadBigInt64BE",
        "nodeBufferWriteBigInt64BE",
        "nodeBufferReadBigUInt64LE",
        "nodeBufferWriteBigUInt64LE",
        "nodeBufferReadBigUInt64BE",
        "nodeBufferWriteBigUInt64BE",
        // NUCLEUS #21 gap closure.
        "nodeBufferReadFloatLE",
        "nodeBufferReadFloatBE",
        "nodeBufferWriteFloatLE",
        "nodeBufferWriteFloatBE",
        "nodeBufferReadDoubleLE",
        "nodeBufferReadDoubleBE",
        "nodeBufferWriteDoubleLE",
        "nodeBufferWriteDoubleBE",
        "nodeBufferReadUIntLE",
        "nodeBufferReadUIntBE",
        "nodeBufferReadIntLE",
        "nodeBufferReadIntBE",
        "nodeBufferWriteUIntLE",
        "nodeBufferWriteUIntBE",
        "nodeBufferWriteIntLE",
        "nodeBufferWriteIntBE",
        "nodeBufferSwap16",
        "nodeBufferSwap32",
        "nodeBufferSwap64",
        "nodeBufferIndexOf",
        "nodeBufferLastIndexOf",
        "nodeBufferIncludes",
        "nodeBufferAllocFillString",
        "nodeBufferFillString",
        "nodeBufferFromAny",
        "nodeBufferIsEncoding",
        "nodeBufferCompare",
        "nodeBufferCompareRange",
        "nodeBufferToJSON",
        "nodeBufferCtor",
        "nodeBufferCopyBytesFrom",
    ]
    .into_iter()
    .find(|&name| {
        zun_natives::resolve("nodeBuffer", name)
            .or_else(|| zun_natives::resolve("nodeBufferExt", name))
            .map(|(candidate, _)| candidate)
            == Some(id)
    })
    .map(|v| v as _)
}

/// Recognize the `timers` macrotask intrinsics (ASYNC slice 4), serviced on the
/// interpreter floor because each needs the scheduler, timer heap and heap.
pub(crate) fn managed_timers_builtin(id: u32) -> Option<&'static str> {
    [
        "setTimeout",
        "setInterval",
        "clearTimeout",
        "clearInterval",
        "queueMicrotask",
        "setImmediate",
        "setTimeoutArgs",
        "setIntervalArgs",
    ]
    .into_iter()
    .find(|&name| zun_natives::resolve("timers", name).map(|(candidate, _)| candidate) == Some(id))
    .map(|v| v as _)
}

/// Recognize the `Number.prototype` formatters whose argument needs ToNumber
/// coercion (which can run user `valueOf` hooks) and whose range errors must
/// be thrown as managed `RangeError` instances.
pub(crate) fn managed_number_builtin(id: u32) -> Option<&'static str> {
    [
        "numberToFixedJs",
        "numberToExponentialJs",
        "numberToPrecisionJs",
        "numberToStringRadixJs",
    ]
    .into_iter()
    .find(|&name| zun_natives::resolve("number", name).map(|(candidate, _)| candidate) == Some(id))
    .map(|v| v as _)
}

/// Recognize the extended Array surface (NUCLEUS #7), serviced on the
/// interpreter floor because each re-enters the interpreter or touches the
/// managed heap.
pub(crate) fn managed_array_ext_builtin(id: u32) -> Option<&'static str> {
    [
        "arrayAt",
        "arrayFindLast",
        "arrayFindLastIndex",
        "arrayFlat",
        "arrayFlatMap",
        "arrayKeys",
        "arrayValues",
        "arrayEntries",
        "arraySpliceInsert",
        "arraySpliceArgs",
        "methodCallSpread",
        "arraySliceArgs",
        "arrayFill",
        "arrayCopyWithin",
        "arrayReduceNoInit",
        "arrayReduceRightNoInit",
        "arrayIsArray",
        "arrayFrom",
        "arrayDestructure",
        "arrayLikePush",
        "arrayLikeFill",
        "arrayLikeReverse",
        "arrayLikePop",
        "arrayFromArrayLike",
        "arrayFromArgumentList",
        "arraySearchReceiver",
        "destructOpen",
        "destructStep",
        "destructRest",
        "destructFinish",
        "arrayFromMapped",
        "arraySpreadAppend",
        "arraySlice",
        "coalesceUndefined",
        "anyIsUndefined",
        "objectRest",
        "arrayToSorted",
        "arrayToSortedBy",
        "arrayToReversed",
        "arrayWith",
        "arrayToSpliced",
        "arrayGroup",
        "arrayGroupToMap",
        "arrayConcat",
        "arraySliceRange",
        "arrayIndexOf",
        "arrayLastIndexOf",
        "arrayIncludes",
        "arrayReverse",
    ]
    .into_iter()
    .find(|&name| zun_natives::resolve("array", name).map(|(candidate, _)| candidate) == Some(id))
    .map(|v| v as _)
}

pub(crate) fn managed_typeinfo_builtin(id: u32) -> Option<&'static str> {
    [
        "typeofAny",
        "objectToStringTag",
        "instanceofClass",
        "instanceofDynamic",
        "instanceofBuiltin",
    ]
    .into_iter()
    .find(|&name| {
        zun_natives::resolve("typeinfo", name).map(|(candidate, _)| candidate) == Some(id)
    })
    .map(|v| v as _)
}

/// Recognize the `zun:error` intrinsics the interpreter services directly on
/// its managed floor (the live frame-stack capture behind `Error.stack`).
pub(crate) fn managed_error_builtin(id: u32) -> Option<&'static str> {
    ["captureStackTrace"]
        .into_iter()
        .find(|&name| {
            zun_natives::resolve("error", name).map(|(candidate, _)| candidate) == Some(id)
        })
        .map(|v| v as _)
}

pub(crate) fn managed_buffer_builtin(id: u32) -> Option<&'static str> {
    [
        "bufferNew",
        "bufferLength",
        "bufferSlice",
        "bufferGetU8",
        "bufferSetU8",
        "bufferReadU32",
        "bufferWriteU32",
        "bufferReadF64",
        "bufferWriteF64",
        "dataViewNew",
        "dataViewLength",
        "dataViewByteLength",
        "dataViewByteOffset",
        "dataViewBuffer",
        "isView",
        "dataViewGetU32",
        "dataViewSetU32",
        "dataViewGetInt8",
        "dataViewSetInt8",
        "dataViewGetUint8",
        "dataViewSetUint8",
        "dataViewGetInt16",
        "dataViewSetInt16",
        "dataViewGetInt32",
        "dataViewSetInt32",
        "dataViewGetFloat32",
        "dataViewSetFloat32",
        "dataViewGetFloat16",
        "dataViewSetFloat16",
        "dataViewGetInt64",
        "dataViewSetInt64",
        "dataViewGetUint64",
        "dataViewSetUint64",
        "dataViewGetU16",
        "dataViewSetU16",
        "dataViewGetF64",
        "dataViewSetF64",
        "arrayIteratorNew",
        "arrayIteratorNext",
        "arrayIteratorDone",
        "setIteratorNew",
        "setIteratorNext",
        "setIteratorDone",
        "mapIteratorNew",
        "mapIteratorNext",
        "mapIteratorDone",
        "generatorIteratorNew",
        "generatorIteratorNewArgs",
        "generatorIteratorNext",
        "generatorIteratorDone",
        "generatorIteratorClose",
        "symbolIteratorCall",
        "stringIteratorNew",
        // Kind-agnostic second-generation typed-array surface (bulk set,
        // slice/copyWithin, functional methods, from/of). One native each;
        // the element kind is a runtime property or a discriminant argument.
        "typedArraySetFrom",
        "typedArraySlice",
        "typedArrayCopyWithin",
        "typedArrayIndexOf",
        "typedArrayIncludes",
        "typedArrayJoin",
        "typedArrayForEach",
        "typedArrayMap",
        "typedArrayFilter",
        "typedArrayReduce",
        "typedArrayFind",
        "typedArrayFindIndex",
        "typedArraySome",
        "typedArrayEvery",
        "typedArrayFrom",
        "typedArrayFromMapped",
        "typedArrayOf",
        // ES2024 resizable ArrayBuffer.
        "bufferResizableNew",
        "bufferResize",
        "bufferMaxByteLength",
        "bufferResizable",
        "typedArrayTrackingNew",
        "typedArrayReduceNoInit",
        "typedArrayReduceRight",
        "typedArrayReduceRightNoInit",
        "bufferTransfer",
        "bufferTransferFixed",
        "bufferDetached",
        "dataViewTrackingNew",
    ]
    .into_iter()
    // The typed-array intrinsics come from the master table, so a kind
    // cannot be callable from compiled code but unknown here.
    .chain(crate::typed_arrays::NATIVES.iter().copied())
    .find(|&name| zun_natives::resolve("buffer", name).map(|(candidate, _)| candidate) == Some(id))
    .map(|v| v as _)
}

/// Recognize the `objectExt` intrinsics, serviced on the interpreter floor
/// because they read the managed heap and can run a script-installed method.
pub(crate) fn managed_object_ext_builtin(id: u32) -> Option<&'static str> {
    ["objectProtoCall"].into_iter().find(|&name| {
        zun_natives::resolve("objectExt", name).map(|(candidate, _)| candidate) == Some(id)
    })
}

/// Recognize the `realm` intrinsics (built-in global definitions), serviced on
/// the interpreter floor because they write the realm global object.
pub(crate) fn managed_realm_builtin(id: u32) -> Option<&'static str> {
    ["globalDefineBuiltin", "globalAssign", "moduleSet"]
        .into_iter()
        .find(|&name| zun_natives::resolve("realm", name).map(|(candidate, _)| candidate) == Some(id))
}

/// Recognize the `codegen` intrinsics, serviced on the interpreter floor
/// because they need the injected `EvalHost` and re-enter the interpreter.
pub(crate) fn managed_codegen_builtin(id: u32) -> Option<&'static str> {
    ["indirectEval"]
        .into_iter()
        .find(|&name| zun_natives::resolve("codegen", name).map(|(candidate, _)| candidate) == Some(id))
}

/// Recognize the `hostHooks` intrinsics, serviced on the interpreter floor
/// because the handlers live on the managed heap.
pub(crate) fn managed_host_hooks_builtin(id: u32) -> Option<&'static str> {
    ["onUncaughtException", "onUnhandledRejection", "replacedMethod", "takeNewTarget", "asyncContextGet", "asyncContextSet", "dynamicArithmetic", "proxyDetails", "privateSymbol", "collectGarbage", "garbageCollections", "heapStatistics", "eventLoopMetrics"].into_iter().find(|&name| {
        zun_natives::resolve("hostHooks", name).map(|(candidate, _)| candidate) == Some(id)
    })
}

/// Recognize the `brand` intrinsics, serviced on the interpreter floor because
/// they read the operand's run-time type from the managed heap.
pub(crate) fn managed_brand_builtin(id: u32) -> Option<&'static str> {
    ["hasPrivateBrand"]
        .into_iter()
        .find(|&name| zun_natives::resolve("brand", name).map(|(candidate, _)| candidate) == Some(id))
}

/// Recognize the `compression` intrinsics, serviced on the interpreter floor
/// because their input and output bytes live on the managed heap.
pub(crate) fn managed_compression_builtin(id: u32) -> Option<&'static str> {
    ["compressionChunk", "compressionCompress", "compressionDecompress"]
        .into_iter()
        .find(|&name| zun_natives::resolve("compression", name).map(|(candidate, _)| candidate) == Some(id))
}

/// Recognize the `sharedBuffer` intrinsics, serviced on the interpreter floor
/// because the brand lives on the managed buffer.
pub(crate) fn managed_shared_buffer_builtin(id: u32) -> Option<&'static str> {
    ["bufferMarkShared"]
        .into_iter()
        .find(|&name| zun_natives::resolve("sharedBuffer", name).map(|(candidate, _)| candidate) == Some(id))
}

/// Recognize the `typedArrayAny` intrinsics (`<kind>ArrayGetAny`), serviced on
/// the interpreter floor because they read the managed heap. The names come
/// from the master table, so a kind cannot be callable from compiled code but
/// unknown here.
pub(crate) fn managed_typed_array_any_builtin(id: u32) -> Option<&'static str> {
    crate::typed_arrays::ANY_NATIVES.iter().copied().find(|&name| {
        zun_natives::resolve("typedArrayAny", name).map(|(candidate, _)| candidate) == Some(id)
    })
}

/// Recognize the `classShape` intrinsics, serviced on the interpreter floor
/// because they edit the managed prototype object a class owns.
pub(crate) fn managed_class_shape_builtin(id: u32) -> Option<&'static str> {
    ["nullPrototype", "dynamicBase"].into_iter().find(|&name| {
        zun_natives::resolve("classShape", name).map(|(candidate, _)| candidate) == Some(id)
    })
}

/// Recognize the `newTarget` intrinsic, serviced on the interpreter floor
/// because the answer is the receiver's header rid, which only the heap reads.
pub(crate) fn managed_new_target_builtin(id: u32) -> Option<&'static str> {
    ["newTargetClass"].into_iter().find(|&name| {
        zun_natives::resolve("newTarget", name).map(|(candidate, _)| candidate) == Some(id)
    })
}

/// `numberCoerceStrict` (unary `+`, and the coercion sema emits for an `any`
/// operand of a numeric operator) of a value that is already a number: the
/// answer is that number, with no argument vector, no published frame and no
/// walk through the managed-builtin name cascade. Anything else -- a string,
/// an object, a BigInt, a symbol, a boolean -- keeps the general path.
///
/// Returns whether it handled the call. Runs no managed code and allocates
/// nothing, so it needs no safepoint.
pub(super) fn try_inline_number_coerce(id: i32, stack: &mut [Value]) -> bool {
    static NUMBER_COERCE_STRICT: std::sync::OnceLock<Option<u32>> = std::sync::OnceLock::new();
    let wanted = *NUMBER_COERCE_STRICT
        .get_or_init(|| zun_natives::resolve("collections", "numberCoerceStrict").map(|(id, _)| id));
    if wanted != Some(id as u32) {
        return false;
    }
    let Some(top) = stack.last_mut() else {
        return false;
    };
    let number = match top {
        Value::Float(n, _) => *n,
        Value::Int(n, _) => *n as f64,
        Value::Any(any) => match any.tag() {
            zun_core::AnyTag::Float => match any.as_float() {
                Some(n) => n,
                None => return false,
            },
            zun_core::AnyTag::Int => match any.as_int() {
                Some(n) => n as f64,
                None => return false,
            },
            _ => return false,
        },
        _ => return false,
    };
    *top = Value::Float(number, zun_il::NumKind::F64);
    true
}

#[cfg(test)]
mod route_tests {
    use super::resolve_route;

    #[test]
    fn a_managed_id_routes_to_the_name_the_cascade_used() {
        let (id, _) = zun_natives::resolve_name("mapGet").expect("mapGet is registered");
        let route = resolve_route(id).expect("mapGet is a managed builtin");
        assert_eq!(route.name, "mapGet");
        assert_eq!(route.intercept, Some(("Map", "get")));
        assert!(!route.probes.node_buffer && !route.probes.fill);
    }

    #[test]
    fn the_buffer_fill_check_and_the_typed_probe_are_both_kept_for_a_fill() {
        let (id, _) = zun_natives::resolve_name("u8ArrayFill").expect("u8ArrayFill is registered");
        let route = resolve_route(id).expect("u8ArrayFill is a managed builtin");
        assert!(route.probes.fill);
        assert!(matches!(route.probes.typed, super::TypedProbe::Op(_)));
    }

    #[test]
    fn only_dynamic_call_natives_take_the_optional_member_path() {
        let (call, _) = zun_natives::resolve_name("dynamicCall1").expect("registered");
        assert!(resolve_route(call).expect("managed").probes.dynamic_call);
        let (add, _) = zun_natives::resolve_name("addAny").expect("registered");
        assert!(!resolve_route(add).expect("managed").probes.dynamic_call);
    }
}
