//! Dynamic `String.prototype` methods with full ECMAScript argument coercion.
//!
//! The statically-typed string natives take exact `string`/integer arguments.
//! JS code passes optional, `undefined`, fractional, negative, or non-number
//! arguments; those calls are routed here, where every argument goes through
//! `ToIntegerOrInfinity` / `ToString` exactly as the specification describes.
//! Indices are UTF-16 code units.

use super::collections::{
    array_join_text, is_truthy, regex_to_string, unbox_arg,
};
use super::value::Value;
use super::{Interp, RunError};
use zun_core::string_ops::{
    clamp_index, find_from, integer_or_infinity, last_index_from, relative_index,
};

fn units(text: &str) -> Vec<u16> {
    zun_core::wtf16::encode(text).collect()
}

fn from_units(units: &[u16]) -> String {
    zun_core::wtf16::from_units(units)
}

fn number(value: f64) -> Value {
    Value::Float(value, zun_il::NumKind::F64)
}

impl<'a> Interp<'a> {
    /// ECMAScript ToNumber over any value (objects run OrdinaryToPrimitive).
    ///
    /// The single ToNumber implementation: an array coerces through its
    /// comma-joined text, any other object through `valueOf`/`toString`, and
    /// the resulting primitive is converted by the same rules (so a `valueOf`
    /// returning `null` is `0`).
    pub(crate) fn dyn_to_number(&mut self, value: &Value) -> Result<f64, RunError> {
        Ok(match unbox_arg(value)? {
            Value::Int(n, _) => n as f64,
            Value::Float(n, _) => n,
            Value::Bool(flag) => f64::from(u8::from(flag)),
            Value::Null => 0.0,
            Value::Void => f64::NAN,
            Value::Str(text) => zun_core::js_string_to_number(&text),
            Value::Object(obj) if array_join_text(obj).is_some() => {
                // An array with an own `valueOf` / `toString` / `join` converts
                // through the primitive that override answers.
                if let Some(primitive) = self.array_own_primitive(obj, "number")? {
                    return self.dyn_to_number(&primitive);
                }
                zun_core::js_string_to_number(&array_join_text(obj).unwrap_or_default())
            }
            Value::Object(obj) => match self.ordinary_to_primitive(obj, "number")? {
                Some(Value::Str(text)) => zun_core::js_string_to_number(&text),
                Some(Value::Int(n, _)) => n as f64,
                Some(Value::Float(n, _)) => n,
                Some(Value::Bool(flag)) => f64::from(u8::from(flag)),
                Some(Value::Null) => 0.0,
                _ => f64::NAN,
            },
            Value::Function(function) => {
                match self.function_own_primitive(function, "number")? {
                    Some(primitive) => self.dyn_to_number(&primitive)?,
                    None => f64::NAN,
                }
            }
            _ => f64::NAN,
        })
    }

    /// ECMAScript ToString over any value (objects run OrdinaryToPrimitive).
    pub(crate) fn dyn_to_string(&mut self, value: &Value) -> Result<String, RunError> {
        if let Ok(Value::Any(any)) = unbox_arg(value) {
            if any.as_symbol().is_some() {
                return Err(RunError::Native(
                    "TypeError: Cannot convert a Symbol value to a string".into(),
                ));
            }
        }
        Ok(match unbox_arg(value)? {
            Value::Object(obj) => {
                if let Some(text) =
                    zun_gc::with_current_heap(|heap| regex_to_string(heap, obj))
                {
                    return Ok(text);
                }
                // An array stringifies as its comma-joined elements.
                if let Some(len) = zun_gc::with_current_heap(|heap| heap.array_len(obj)) {
                    if let Some(primitive) = self.array_own_primitive(obj, "string")? {
                        return Ok(primitive.display());
                    }
                    let mut parts: Vec<String> = Vec::with_capacity(len);
                    for index in 0..len {
                        let element = zun_gc::with_current_heap(|heap| heap.array_get(obj, index));
                        parts.push(match element {
                            Some(any) => match unbox_arg(&Value::Any(any))? {
                                Value::Void | Value::Null => String::new(),
                                other => self.dyn_to_string(&other)?,
                            },
                            None => String::new(),
                        });
                    }
                    return Ok(parts.join(","));
                }
                zun_gc::root!(held = obj);
                match self.ordinary_to_primitive(obj, "string")? {
                    // A symbol out of ToPrimitive still goes through ToString,
                    // which throws: `Object(sym) + ""` is a TypeError.
                    Some(Value::Any(any)) if any.as_symbol().is_some() => {
                        return Err(RunError::Native(
                            "TypeError: Cannot convert a Symbol value to a string".into(),
                        ));
                    }
                    Some(primitive) => primitive.display(),
                    None => self.default_object_string(held.get())?,
                }
            }
            Value::Function(function) => {
                match self.function_own_primitive(function, "string")? {
                    Some(primitive) => self.dyn_to_string(&primitive)?,
                    None => self
                        .native_function_text(&Value::Function(function))
                        .unwrap_or_default(),
                }
            }
            // A built-in function value reads as its native-code text.
            other => match self.native_function_text(&other) {
                Some(text) => text,
                None => other.display(),
            },
        })
    }

    fn dyn_integer(&mut self, value: &Value) -> Result<f64, RunError> {
        Ok(integer_or_infinity(self.dyn_to_number(value)?))
    }

    /// ECMAScript IsRegExp: a truthy `Symbol.match` property, else a real regexp.
    pub(crate) fn is_regexp(&mut self, value: &Value) -> Result<bool, RunError> {
        let Ok(Value::Object(obj)) = unbox_arg(value) else {
            return Ok(false);
        };
        // §7.2.8 step 2 is a `Get`: an inherited `@@match` counts, and an
        // accessor is read exactly once.
        let symbol = zun_core::WellKnownSymbol::Match.id();
        let mut current = obj;
        for _ in 0..256 {
            let (getter, function, data) = zun_gc::with_current_heap(|heap| {
                (
                    heap.dynamic_symbol_getter(current, symbol),
                    heap.dynamic_get_symbol_function(current, symbol),
                    heap.dynamic_get_symbol(current, symbol),
                )
            });
            if let Some(getter) = getter {
                let args = self.with_this_arg(getter, obj, Vec::new());
                let result = self.invoke_function_value(getter, args)?;
                return Ok(zun_gc::with_current_heap(|heap| is_truthy(&result, heap)));
            }
            if function.is_some() {
                return Ok(true);
            }
            if let Some(any) = data {
                return Ok(zun_gc::with_current_heap(|heap| is_truthy(&Value::Any(any), heap)));
            }
            let next = zun_gc::with_current_heap(|heap| heap.dynamic_prototype(current))
                .and_then(|link| link.as_object());
            let Some(address) = next else { break };
            current = unsafe { zun_gc::Obj::from_addr(address as *mut u64) };
        }
        Ok(zun_gc::with_current_heap(|heap| heap.regex_source(obj).is_some()))
    }

    /// Whether an argument is `undefined` (an absent argument arrives as one).
    fn is_undefined(value: &Value) -> bool {
        matches!(unbox_arg(value), Ok(Value::Void))
    }

    /// The first locale of a `locales` argument (a tag or an array of them);
    /// empty, the root locale, for `undefined`.
    fn first_locale(&mut self, locales: &Value) -> Result<String, RunError> {
        let mut locale = unbox_arg(locales)?;
        if let Value::Object(list) = locale {
            let first = zun_gc::with_current_heap(|heap| heap.array_get(list, 0));
            locale = first.map_or(Ok(Value::Void), |first| unbox_arg(&Value::Any(first)))?;
        }
        match locale {
            Value::Void => Ok(String::new()),
            Value::Str(tag) => Ok(tag.to_string()),
            _ => Err(RunError::Native(
                "TypeError: Incorrect locale information provided".into(),
            )),
        }
    }

    /// Run `recv.name(...args)` with JS argument coercion. Unknown methods
    /// return `None` so the caller can fall back to its other dispatch.
    pub(super) fn string_method_dyn(
        &mut self,
        recv: &zun_core::ZStr,
        name: &str,
        args: &[Value],
    ) -> Result<Option<Value>, RunError> {
        use super::indexed_strings::{self, Answer};
        if args.len() <= 2 {
            let plain = args.iter().map(unbox_arg).collect::<Result<Vec<_>, _>>()?;
            if let Some(answer) = indexed_strings::call(recv, name, &plain) {
                return Ok(Some(match answer {
                    Answer::Text(text) => Value::Str(text),
                    Answer::Number(value) => number(value),
                    Answer::Bool(value) => Value::Bool(value),
                    Answer::Undefined => Value::Void,
                }));
            }
        }
        let recv: &str = recv;
        let absent = Value::Void;
        let a0 = args.first().unwrap_or(&absent).clone();
        let a1 = args.get(1).unwrap_or(&absent).clone();
        let s = units(recv);
        let len = s.len();
        let text = |u: &[u16]| Value::Str(from_units(u).into());
        Ok(Some(match name {
            "substring" => {
                let start = clamp_index(self.dyn_integer(&a0)?, len);
                let end = if Self::is_undefined(&a1) {
                    len
                } else {
                    clamp_index(self.dyn_integer(&a1)?, len)
                };
                text(zun_core::string_ops::substring_units(&s, start, end))
            }
            "slice" => {
                let start = relative_index(self.dyn_integer(&a0)?, len);
                let end = if Self::is_undefined(&a1) {
                    len
                } else {
                    relative_index(self.dyn_integer(&a1)?, len)
                };
                text(zun_core::string_ops::slice_units(&s, start, end))
            }
            "substr" => {
                let start = relative_index(self.dyn_integer(&a0)?, len);
                let count = if Self::is_undefined(&a1) {
                    len as f64
                } else {
                    self.dyn_integer(&a1)?
                };
                let end = (start as f64 + count.max(0.0)).min(len as f64) as usize;
                text(zun_core::string_ops::slice_units(&s, start, end))
            }
            "indexOf" => {
                let needle = units(&self.dyn_to_string(&a0)?);
                let from = clamp_index(self.dyn_integer(&a1)?, len);
                match find_from(&s, &needle, from) {
                    Some(index) => number(index as f64),
                    None => number(-1.0),
                }
            }
            "lastIndexOf" => {
                let needle = units(&self.dyn_to_string(&a0)?);
                let position = self.dyn_to_number(&a1)?;
                let from = if position.is_nan() {
                    len
                } else {
                    clamp_index(integer_or_infinity(position), len)
                };
                match last_index_from(&s, &needle, from) {
                    Some(index) => number(index as f64),
                    None => number(-1.0),
                }
            }
            "includes" | "startsWith" | "endsWith" if self.is_regexp(&a0)? => {
                return Err(RunError::Native(format!(
                    "TypeError: First argument to String.prototype.{name} must not be a regular expression"
                )));
            }
            "repeat" => {
                if let Ok(Value::Any(any)) = unbox_arg(&a0) {
                    if any.as_symbol().is_some() {
                        return Err(RunError::Native(
                            "TypeError: Cannot convert a Symbol value to a number".into(),
                        ));
                    }
                }
                if let Ok(Value::Object(obj)) = unbox_arg(&a0) {
                    if zun_gc::with_current_heap(|heap| heap.bigint_value(obj).is_some()) {
                        return Err(RunError::Native(
                            "TypeError: Cannot convert a BigInt value to a number".into(),
                        ));
                    }
                }
                // `dyn_to_number` counts an array as its joined text (`[2]` is 2).
                let count = integer_or_infinity(self.dyn_to_number(&a0)?);
                if count < 0.0 || count.is_infinite() {
                    return Err(RunError::Native(format!(
                        "RangeError: Invalid count value: {}",
                        self.dyn_to_string(&a0)?
                    )));
                }
                match zun_core::string_ops::repeat(recv, count as usize) {
                    Some(result) => Value::Str(result.into()),
                    None => {
                        return Err(RunError::Native("RangeError: Invalid string length".into()))
                    }
                }
            }
            "includes" => {
                let needle = units(&self.dyn_to_string(&a0)?);
                let from = clamp_index(self.dyn_integer(&a1)?, len);
                Value::Bool(find_from(&s, &needle, from).is_some())
            }
            "startsWith" => {
                let needle = units(&self.dyn_to_string(&a0)?);
                let from = clamp_index(self.dyn_integer(&a1)?, len);
                Value::Bool(from + needle.len() <= len && s[from..from + needle.len()] == *needle)
            }
            "endsWith" => {
                let needle = units(&self.dyn_to_string(&a0)?);
                let end = if Self::is_undefined(&a1) {
                    len
                } else {
                    clamp_index(self.dyn_integer(&a1)?, len)
                };
                Value::Bool(needle.len() <= end && s[end - needle.len()..end] == *needle)
            }
            "padStart" | "padEnd" => {
                let target = self.dyn_integer(&a0)?;
                let fill = if Self::is_undefined(&a1) {
                    units(" ")
                } else {
                    units(&self.dyn_to_string(&a1)?)
                };
                if target <= len as f64 || fill.is_empty() {
                    Value::Str(recv.into())
                } else {
                    text(&zun_core::string_ops::pad_units(
                        &s,
                        target as usize,
                        &fill,
                        name == "padStart",
                    ))
                }
            }
            "charAt" => {
                let index = self.dyn_integer(&a0)?;
                if index >= 0.0 && index < len as f64 {
                    text(&s[index as usize..index as usize + 1])
                } else {
                    Value::Str("".into())
                }
            }
            "charCodeAt" => {
                let index = self.dyn_integer(&a0)?;
                if index >= 0.0 && index < len as f64 {
                    number(f64::from(s[index as usize]))
                } else {
                    number(f64::NAN)
                }
            }
            "codePointAt" => {
                let index = self.dyn_integer(&a0)?;
                if index >= 0.0 && index < len as f64 {
                    match zun_core::string_ops::code_point_at(&s, index as usize) {
                        Some(code) => number(f64::from(code)),
                        None => Value::Void,
                    }
                } else {
                    Value::Void
                }
            }
            "at" => {
                let index = self.dyn_integer(&a0)?;
                match zun_core::string_ops::at_index(len, index) {
                    Some(i) => text(&s[i..i + 1]),
                    None => Value::Void,
                }
            }
            "split" if !self.is_regexp(&a0)? => {
                // `split(separator?, limit?)` with a string (or absent) separator.
                let limit = if Self::is_undefined(&a1) {
                    usize::MAX
                } else {
                    let n = self.dyn_to_number(&a1)?;
                    if n.is_nan() || n <= 0.0 {
                        0
                    } else if n >= 4294967295.0 {
                        usize::MAX
                    } else {
                        n as usize
                    }
                };
                let pieces: Vec<String> = if Self::is_undefined(&a0) {
                    vec![recv.to_owned()]
                } else {
                    zun_core::string_ops::split_on(recv, &self.dyn_to_string(&a0)?)
                };
                let pieces: Vec<String> = pieces.into_iter().take(limit).collect();
                let array = zun_gc::with_current_heap_mut(|heap| {
                    let array = heap.alloc_array(pieces.len());
                    for (index, piece) in pieces.iter().enumerate() {
                        let id = heap.intern_string(piece.as_str());
                        heap.array_set(array, index, zun_core::Any::string(id));
                    }
                    array
                });
                Value::Object(array)
            }
            "normalize" => {
                let form = if Self::is_undefined(&a0) {
                    "NFC".to_string()
                } else {
                    self.dyn_to_string(&a0)?
                };
                let normalized = zun_natives::string_normalize_form(recv, &form).ok_or_else(|| {
                    RunError::Native("RangeError: The normalization form should be one of NFC, NFD, NFKC, NFKD.".into())
                })?;
                Value::Str(normalized.into())
            }
            "toString" | "valueOf" => Value::Str(recv.into()),
            // The Annex B legacy HTML methods (`big`, `anchor`, `link`, ...):
            // CreateHTML over the receiver, with the attribute value, when the
            // method takes one, converted with ToString (so a Symbol throws
            // and an object's `toString` runs, after the receiver's own).
            _ if zun_natives::string_html_method(name).is_some() => {
                let (tag, attribute) =
                    zun_natives::string_html_method(name).ok_or(RunError::BadToken)?;
                let value = if attribute.is_empty() {
                    None
                } else {
                    Some(self.dyn_to_string(&a0)?)
                };
                Value::Str(zun_natives::create_html(recv, tag, attribute, value.as_deref()).into())
            }
            "localeCompare" => {
                let that = self.dyn_to_string(&a0)?;
                let locale = self.first_locale(&a1)?;
                let option = |interp: &mut Self, name: &str| match args.get(2).map(unbox_arg) {
                    Some(Ok(Value::Object(options))) => interp.dynamic_member_get(options, name),
                    _ => Ok(Value::Void),
                };
                let sensitivity = option(self, "sensitivity")?;
                let sensitivity = if Self::is_undefined(&sensitivity) {
                    "variant".to_string()
                } else {
                    self.dyn_to_string(&sensitivity)?
                };
                if !matches!(sensitivity.as_str(), "base" | "accent" | "case" | "variant") {
                    return Err(RunError::Native(format!(
                        "RangeError: Value {sensitivity} out of range for Intl.Collator options property sensitivity"
                    )));
                }
                let numeric = option(self, "numeric")?;
                let numeric = zun_gc::with_current_heap(|heap| is_truthy(&numeric, heap));
                let order = zun_natives::collate(recv, &that, &locale, &sensitivity, numeric)
                    .map_err(|error| RunError::Native(error.0))?;
                number(order as f64)
            }
            "toLocaleUpperCase" | "toLocaleLowerCase" => {
                let locale = self.first_locale(&a0)?;
                Value::Str(zun_natives::locale_case(recv, &locale, name == "toLocaleUpperCase").into())
            }
            "toUpperCase" => Value::Str(recv.to_uppercase().into()),
            "toLowerCase" => Value::Str(recv.to_lowercase().into()),
            _ => return Ok(None),
        }))
    }
}

/// Outcome of a `GetMethod(obj, @@symbol)` walk.
enum SymbolLookup {
    Getter(zun_core::FunctionHandle),
    Function(zun_core::FunctionHandle),
    Value(zun_core::Any),
    Missing,
}

impl<'a> Interp<'a> {
    /// ECMAScript `GetMethod(obj, symbol)` over the object's prototype chain:
    /// `Ok(None)` for `undefined`/`null`, a `TypeError` for any other
    /// non-callable value.
    pub(super) fn symbol_method(
        &mut self,
        start: zun_gc::Obj,
        symbol: zun_core::SymbolId,
    ) -> Result<Option<zun_core::FunctionHandle>, RunError> {
        let mut current = start;
        for _ in 0..64 {
            let found = zun_gc::with_current_heap(|heap| {
                if let Some(getter) = heap.dynamic_symbol_getter(current, symbol) {
                    SymbolLookup::Getter(getter)
                } else if let Some(function) = heap.dynamic_get_symbol_function(current, symbol) {
                    SymbolLookup::Function(function)
                } else if let Some(any) = heap.dynamic_get_symbol(current, symbol) {
                    SymbolLookup::Value(any)
                } else {
                    SymbolLookup::Missing
                }
            });
            match found {
                SymbolLookup::Function(function) => return Ok(Some(function)),
                SymbolLookup::Getter(getter) => {
                    let args = self.with_this_arg(getter, start, Vec::new());
                    let value = self.invoke_function_value(getter, args)?;
                    return self.callable_or_nullish(&value);
                }
                SymbolLookup::Value(any) => return self.callable_or_nullish(&Value::Any(any)),
                SymbolLookup::Missing => {
                    let next = zun_gc::with_current_heap(|heap| heap.dynamic_prototype(current))
                        .and_then(|proto| proto.as_object());
                    match next {
                        Some(addr) => current = unsafe { zun_gc::Obj::from_addr(addr as *mut u64) },
                        None => return Ok(None),
                    }
                }
            }
        }
        Ok(None)
    }

    /// `GetMethod(source, @@iterator)`, or of `@@asyncIterator`: like
    /// [`Self::symbol_method`], over class instances too, whose methods are in
    /// the class tables or on the class prototype, wherever in the chain the
    /// instance is.
    pub(crate) fn iteration_method(
        &mut self,
        source: zun_gc::Obj,
        symbol: zun_core::SymbolId,
    ) -> Result<Option<zun_core::FunctionHandle>, RunError> {
        let mut current = source;
        for _ in 0..256 {
            let (getter, function, value) = zun_gc::with_current_heap(|heap| {
                (
                    heap.dynamic_symbol_getter(current, symbol),
                    heap.dynamic_get_symbol_function(current, symbol),
                    heap.dynamic_get_symbol(current, symbol),
                )
            });
            if let Some(getter) = getter {
                let args = self.with_this_arg(getter, source, Vec::new());
                let value = self.invoke_function_value(getter, args)?;
                return self.callable_or_nullish(&value);
            }
            if function.is_some() {
                return Ok(function);
            }
            if let Some(value) = value {
                return self.callable_or_nullish(&Value::Any(value));
            }
            if current == source || self.type_rid_describes_object(current) {
                if let Some(declared) = self.class_symbol_method(current, symbol) {
                    return Ok(Some(declared));
                }
            }
            let next = self.instance_class_prototype(current).or_else(|| {
                zun_gc::with_current_heap(|heap| heap.dynamic_prototype(current))
                    .and_then(|link| link.as_object())
                    .map(|address| unsafe { zun_gc::Obj::from_addr(address as *mut u64) })
            });
            match next {
                Some(next) => current = next,
                None => return Ok(None),
            }
        }
        Ok(None)
    }

    fn callable_or_nullish(
        &self,
        value: &Value,
    ) -> Result<Option<zun_core::FunctionHandle>, RunError> {
        match unbox_arg(value)? {
            Value::Void | Value::Null => Ok(None),
            other => match self.as_callable(&other) {
                Some(handle) => Ok(Some(handle)),
                None => Err(RunError::Native(
                    "TypeError: value is not a function".into(),
                )),
            },
        }
    }

    /// The callable a value stands for (a function, a function cell or a
    /// `functionBox` record), if any.
    pub(super) fn as_callable(&self, value: &Value) -> Option<zun_core::FunctionHandle> {
        match value {
            Value::Function(handle) => Some(*handle),
            Value::Object(object) => zun_gc::with_current_heap(|heap| {
                heap.boxed_function(*object)
            }),
            _ => None,
        }
    }

    /// The `String.prototype.<name>.call(receiver, searcher, ..)` form of the
    /// symbol-method hooks: `Some` when `searcher` is an object with a method the
    /// program supplied, called with `receiver` as it is. `None` leaves every
    /// other case (a null receiver, a regexp with built-in methods, a primitive
    /// searcher, `replaceAll` / `matchAll` with their flag check) to the caller.
    pub(super) fn string_symbol_hook(
        &mut self,
        name: &str,
        receiver: &Value,
        args: &[Value],
    ) -> Result<Option<Value>, RunError> {
        let (symbol, takes_extra) = match name {
            "match" => (zun_core::WellKnownSymbol::Match, false),
            "replace" => (zun_core::WellKnownSymbol::Replace, true),
            "search" => (zun_core::WellKnownSymbol::Search, false),
            "split" => (zun_core::WellKnownSymbol::Split, true),
            _ => return Ok(None),
        };
        if matches!(unbox_arg(receiver), Ok(Value::Void | Value::Null)) {
            return Ok(None);
        }
        let Some(Ok(Value::Object(searcher))) = args.first().map(unbox_arg) else {
            return Ok(None);
        };
        let Some(handle) = self
            .symbol_method(searcher, symbol.id())?
            .filter(|handle| !handle.builtin_method().is_some_and(|k| k < 16))
        else {
            return Ok(None);
        };
        let mut call_args = vec![receiver.clone()];
        if takes_extra {
            call_args.push(args.get(1).cloned().unwrap_or(Value::Void));
        }
        let call_args = self.with_this_arg(handle, searcher, call_args);
        self.invoke_function_value(handle, call_args).map(Some)
    }

    /// `str.match/replace/search/split/matchAll/replaceAll(arg, extra?)` with a
    /// dynamic `arg`: call `arg[Symbol.<kind>](str, extra?)` when present,
    /// otherwise the String.prototype algorithm (kind 0 match, 1 replace,
    /// 2 search, 3 split, 4 matchAll, 5 replaceAll).
    pub(super) fn string_symbol_dispatch(&mut self, args: &[Value]) -> Result<Value, RunError> {
        let receiver = match args.first().ok_or(RunError::BadToken)? {
            Value::Str(text) => text.clone(),
            _ => return Err(RunError::BadToken),
        };
        let arg = unbox_arg(args.get(1).ok_or(RunError::BadToken)?)?;
        let extra = unbox_arg(args.get(2).ok_or(RunError::BadToken)?)?;
        let kind = match args.get(3) {
            Some(Value::Int(kind, _)) => *kind,
            _ => return Err(RunError::BadToken),
        };
        let symbol = match kind {
            0 => zun_core::WellKnownSymbol::Match,
            1 | 5 => zun_core::WellKnownSymbol::Replace,
            2 => zun_core::WellKnownSymbol::Search,
            3 => zun_core::WellKnownSymbol::Split,
            4 | 6 => zun_core::WellKnownSymbol::MatchAll,
            _ => return Err(RunError::BadToken),
        };
        let regex_obj = match &arg {
            Value::Object(obj)
                if zun_gc::with_current_heap(|heap| heap.regex_source(*obj).is_some()) =>
            {
                Some(*obj)
            }
            _ => None,
        };
        // matchAll / replaceAll refuse a regexp-like argument without `g`.
        if (kind == 4 || kind == 5) && (regex_obj.is_some() || self.is_regexp(&arg)?) {
            let flags = match (&arg, regex_obj) {
                (_, Some(obj)) => {
                    zun_gc::with_current_heap(|heap| heap.regex_flags(obj).unwrap_or("").to_owned())
                }
                (Value::Object(obj), None) => {
                    match zun_gc::with_current_heap(|heap| heap.dynamic_get(*obj, "flags")) {
                        Some(any) => self.dyn_to_string(&Value::Any(any))?,
                        None => String::new(),
                    }
                }
                _ => String::new(),
            };
            if !flags.contains('g') {
                return Err(RunError::Native(if kind == 4 {
                    "TypeError: String.prototype.matchAll called with a non-global RegExp argument"
                        .into()
                } else {
                    "TypeError: replaceAll must be called with a global RegExp".into()
                }));
            }
        }
        // §22.1.3: the method is looked up on a regexp too, so one the program
        // installed wins over the native matcher. The built-in methods of
        // `RegExp.prototype` (kinds below 16) are what the matcher implements.
        let handler = match (&arg, regex_obj) {
            (Value::Object(obj), None) => self.symbol_method(*obj, symbol.id())?,
            (Value::Object(obj), Some(_)) => self
                .symbol_method(*obj, symbol.id())?
                .filter(|handle| !handle.builtin_method().is_some_and(|k| k < 16)),
            _ => None,
        };
        // `"a".split(RegExp.prototype)` answers `["a"]`, where the other four
        // symbol methods throw. Only `@@split` is generic in this way:
        // §22.2.6.14 does SpeciesConstructor and `new C(rx, flags)`, building
        // a *fresh* regex from the receiver's `source` and `flags`, so it
        // never needs the receiver to carry [[RegExpMatcher]]. `@@match`,
        // `@@matchAll`, `@@search` and `@@replace` all reach
        // RegExpBuiltinExec, which requires it -- so for them the throw below
        // is correct, and making all five generic regressed four lines.
        let mut regex_obj = regex_obj.filter(|_| handler.is_none());
        let mut handler = handler;
        if let (Some(handle), Value::Object(obj)) = (handler, &arg) {
            if kind == 3 && handle.builtin_method().is_some_and(|k| k < 16) {
                let source = self.dynamic_member_get(*obj, "source")?;
                let flags = self.dynamic_member_get(*obj, "flags")?;
                let source = self.dyn_to_string(&source)?;
                let flags = self.dyn_to_string(&flags)?;
                let source = if source.is_empty() {
                    "(?:)".to_string()
                } else {
                    source
                };
                let built = zun_gc::with_current_heap_mut(|heap| {
                    heap.alloc_regex_with_flags(source, &flags)
                })
                .map_err(|error| {
                    RunError::Native(format!("SyntaxError: Invalid regular expression: {error}"))
                })?;
                regex_obj = Some(built);
                handler = None;
            }
        }
        // A regexp whose `exec` or species the program replaced runs the
        // observable protocol instead of the native matcher.
        let observed = match regex_obj {
            Some(regex) => self.regexp_string_method(kind, regex, &receiver, &extra)?,
            None => None,
        };
        let result = if let Some(result) = observed {
            result
        } else if let (Some(handle), Value::Object(obj)) = (handler, &arg) {
            let mut call_args = vec![Value::Str(receiver)];
            let pass_extra = match kind {
                1 | 5 => true,
                3 => {
                    !matches!(&extra, Value::Float(n, _) if *n < 0.0)
                        && !matches!(&extra, Value::Int(n, _) if *n < 0)
                }
                _ => false,
            };
            if pass_extra {
                call_args.push(extra);
            }
            let call_args = self.with_this_arg(handle, *obj, call_args);
            self.invoke_function_value(handle, call_args)?
        } else {
            match kind {
                0 | 2 | 4 | 6 => {
                    let regex = match regex_obj {
                        Some(regex) => regex,
                        None => {
                            let source = match &arg {
                                Value::Void => "(?:)".to_string(),
                                other => {
                                    let text = self.dyn_to_string(other)?;
                                    if text.is_empty() {
                                        "(?:)".to_string()
                                    } else {
                                        text
                                    }
                                }
                            };
                            let flags = if kind == 4 { "g" } else { "" };
                            zun_gc::with_current_heap_mut(|heap| {
                                heap.alloc_regex_with_flags(source, flags)
                            })
                            .map_err(|error| {
                                RunError::Native(format!(
                                    "SyntaxError: Invalid regular expression: {error}"
                                ))
                            })?
                        }
                    };
                    match kind {
                        0 => self.call_managed_collection(
                            "regexpMatch",
                            &[Value::Object(regex), Value::Str(receiver)],
                        )?,
                        2 => self.call_managed_collection(
                            "regexpSearch",
                            &[Value::Object(regex), Value::Str(receiver)],
                        )?,
                        _ => self.match_all_iterator(regex, &receiver)?,
                    }
                }
                1 | 5 => {
                    let callable = self.as_callable(&extra);
                    let all = kind == 5;
                    if let Some(regex) = regex_obj {
                        match callable {
                            Some(callback) => self.call_managed_collection(
                                "replaceFn",
                                &[
                                    Value::Object(regex),
                                    Value::Str(receiver),
                                    Value::Function(callback),
                                    Value::Bool(all),
                                ],
                            )?,
                            None => {
                                let replacement = self.dyn_to_string(&extra)?;
                                self.call_managed_collection(
                                    "regexpReplace",
                                    &[
                                        Value::Object(regex),
                                        Value::Str(receiver),
                                        Value::Str(replacement.into()),
                                    ],
                                )?
                            }
                        }
                    } else {
                        let needle = self.dyn_to_string(&arg)?;
                        match callable {
                            Some(callback) => self.call_managed_collection(
                                "replaceFn",
                                &[
                                    Value::Str(needle.into()),
                                    Value::Str(receiver),
                                    Value::Function(callback),
                                    Value::Bool(all),
                                ],
                            )?,
                            None => {
                                let replacement = self.dyn_to_string(&extra)?;
                                let (id, _) = zun_natives::resolve(
                                    "string",
                                    if all { "replaceAll" } else { "replace" },
                                )
                                .ok_or(RunError::BadToken)?;
                                let values = [
                                    Value::Str(receiver),
                                    Value::Str(needle.into()),
                                    Value::Str(replacement.into()),
                                ];
                                let native_args: Vec<zun_natives::NativeArg> =
                                    values.iter().map(super::native::to_native_arg).collect();
                                let out = zun_natives::dispatch(id, &native_args, self.output)
                                    .map_err(|e| RunError::Native(e.0))?;
                                super::native::from_native_value(out, id)
                            }
                        }
                    }
                }
                _ => {
                    // split
                    let limit: Option<usize> = match &extra {
                        Value::Float(n, _) if *n < 0.0 => None,
                        Value::Int(n, _) if *n < 0 => None,
                        Value::Void => None,
                        other => {
                            let n = self.dyn_to_number(other)?;
                            Some(if n.is_finite() {
                                n.trunc().rem_euclid(4294967296.0) as usize
                            } else {
                                0
                            })
                        }
                    };
                    if let Some(regex) = regex_obj {
                        let mut call = vec![Value::Object(regex), Value::Str(receiver)];
                        match limit {
                            Some(n) => {
                                call.push(Value::Int(n as i64, zun_il::NumKind::I64));
                                self.call_managed_collection("regexpSplitLimit", &call)?
                            }
                            None => self.call_managed_collection("regexpSplit", &call)?,
                        }
                    } else {
                        let mut pieces: Vec<String> = match &arg {
                            Value::Void => vec![receiver.to_string()],
                            other => zun_core::string_ops::split_on(
                                &receiver,
                                &self.dyn_to_string(other)?,
                            ),
                        };
                        if let Some(limit) = limit {
                            pieces.truncate(limit);
                        }
                        let array = zun_gc::with_current_heap_mut(|heap| {
                            let array = heap.alloc_array(pieces.len());
                            for (index, piece) in pieces.iter().enumerate() {
                                let value =
                                    zun_core::Any::string(heap.intern_string(piece.as_str()));
                                heap.array_set(array, index, value);
                            }
                            array
                        });
                        Value::Object(array)
                    }
                }
            }
        };
        let boxed = zun_gc::with_current_heap_mut(|heap| result.box_any(heap))
            .unwrap_or_else(zun_core::Any::void);
        Ok(Value::Any(boxed))
    }

    /// `String.prototype.matchAll` over a (cloned) global regexp: the matches
    /// are collected through `exec` on a clone seeded with the caller's
    /// `lastIndex`, then handed out by an iterator.
    pub(super) fn match_all_iterator(
        &mut self,
        regex: zun_gc::Obj,
        input: &str,
    ) -> Result<Value, RunError> {
        let (source, flags, last_index) = zun_gc::with_current_heap(|heap| {
            (
                heap.regex_source(regex).unwrap_or("").to_owned(),
                heap.regex_flags(regex).unwrap_or("").to_owned(),
                heap.regex_last_index(regex).unwrap_or(0.0),
            )
        });
        let unicode = flags.contains('u') || flags.contains('v');
        let global = flags.contains('g');
        let input_units: Vec<u16> = units(input);
        let clone = zun_gc::with_current_heap_mut(|heap| {
            let clone = heap.alloc_regex_with_flags(source, flags)?;
            heap.regex_set_last_index(clone, last_index);
            Ok::<_, zun_core::RegexError>(clone)
        })
        .map_err(|error| RunError::Native(error.to_string()))?;
        let mut matches: Vec<zun_gc::Obj> = Vec::new();
        loop {
            let found =
                zun_gc::with_current_heap_mut(|heap| heap.regex_exec_stateful(clone, input))
                    .ok_or(RunError::BadToken)?
                    .map_err(|error| RunError::Native(error.to_string()))?;
            let Some(array) = found else { break };
            let empty = zun_gc::with_current_heap(|heap| {
                heap.array_get(array, 0)
                    .and_then(|any| any.as_string())
                    .is_some_and(|handle| heap.string(handle).is_empty())
            });
            if empty {
                zun_gc::with_current_heap_mut(|heap| {
                    let at = heap.regex_last_index(clone).unwrap_or(0.0).max(0.0) as usize;
                    let step = match (input_units.get(at), input_units.get(at + 1)) {
                        (Some(high), Some(low))
                            if unicode
                                && (0xD800..=0xDBFF).contains(high)
                                && (0xDC00..=0xDFFF).contains(low) =>
                        {
                            2
                        }
                        _ => 1,
                    };
                    heap.regex_set_last_index(clone, (at + step) as f64);
                });
            }
            matches.push(array);
            if !global {
                break;
            }
        }
        let iterator = zun_gc::with_current_heap_mut(|heap| {
            let outer = heap.alloc_array(matches.len());
            for (index, array) in matches.iter().enumerate() {
                heap.array_set(outer, index, zun_core::Any::object(array.addr() as usize));
            }
            let iterator = heap.alloc_array_iterator(outer)?;
            heap.ensure_dynamic_entry(iterator);
            let tag = zun_core::Any::string(heap.intern_string("RegExp String Iterator"));
            heap.dynamic_set_symbol(iterator, zun_core::WellKnownSymbol::ToStringTag.id(), tag);
            Some(iterator)
        })
        .ok_or(RunError::BadToken)?;
        Ok(Value::Object(iterator))
    }
}
