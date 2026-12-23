//! RegExp native methods (exec/test/match/replace/flags).
//!
//! Extracted verbatim from the `call_managed_collection_inner` dispatch;
//! each arm routes here by its unique native method name.

use super::*;

impl<'a> Interp<'a> {
    /// `new RegExp(pattern, flags)` (§22.2.4.1), shared by the `regexpNew`
    /// native and `Reflect.construct`. A RegExp pattern lends its source and,
    /// unless overridden, its flags; a `Symbol.match` object lends its
    /// `source` and `flags` properties; anything else goes through ToString,
    /// with `undefined` meaning empty.
    pub(crate) fn regexp_construct(
        &mut self,
        pattern: &Value,
        flags: &Value,
    ) -> Result<Value, RunError> {
        let mut pattern = unbox_arg(pattern)?;
        let mut flags = unbox_arg(flags)?;
        if let Value::Object(object) = pattern {
            let own = zun_gc::with_current_heap(|heap| {
                let source = heap.regex_source(object)?.to_owned();
                Some((source, heap.regex_flags(object).unwrap_or("").to_owned()))
            });
            if let Some((source, own_flags)) = own {
                pattern = Value::Str(source.into());
                if matches!(flags, Value::Void) {
                    flags = Value::Str(own_flags.into());
                }
            } else if self.is_regexp(&Value::Object(object))? {
                pattern = unbox_arg(&self.dynamic_member_get(object, "source")?)?;
                if matches!(flags, Value::Void) {
                    flags = unbox_arg(&self.dynamic_member_get(object, "flags")?)?;
                }
            }
        }
        let source = match pattern {
            Value::Void => String::new(),
            other => self.dyn_to_string(&other)?,
        };
        let flags = match flags {
            Value::Void => String::new(),
            other => self.dyn_to_string(&other)?,
        };
        let object =
            zun_gc::with_current_heap_mut(|heap| heap.alloc_regex_with_flags(source, flags))
                .map_err(|error| {
                    RunError::Native(format!("SyntaxError: Invalid regular expression: {error}"))
                })?;
        Ok(Value::Object(object))
    }

    /// The `exec` that §22.2.7.1 RegExpExec must call instead of the built-in
    /// matcher: a callable own or inherited `exec` other than
    /// `RegExp.prototype.exec`.
    pub(crate) fn regexp_user_exec(
        &mut self,
        regex: zun_gc::Obj,
    ) -> Result<Option<zun_core::FunctionHandle>, RunError> {
        // A regexp with no own `exec` and no prototype link needs no lookup.
        let plain = zun_gc::with_current_heap(|heap| {
            heap.dynamic_prototype(regex).is_none()
                && !heap.dynamic_has_own(regex, "exec")
                && heap.dynamic_get_function(regex, "exec").is_none()
        });
        if plain {
            return Ok(None);
        }
        let exec = self.dynamic_member_get(regex, "exec")?;
        let Some(handle) = self.as_callable(&unbox_arg(&exec)?) else {
            return Ok(None);
        };
        let builtin = crate::intrinsic_meta::prototype_methods_of("RegExp")
            .into_iter()
            .find(|(_, name)| *name == "exec")
            .map(|(kind, _)| zun_core::FunctionHandle::new_builtin_method(kind));
        Ok((builtin != Some(handle)).then_some(handle))
    }

    /// Run the prelude's `helper`, one of the §22.2.6 algorithms written over
    /// the observable `exec`. `None` when the module does not carry it.
    pub(crate) fn regexp_protocol(
        &mut self,
        helper: &str,
        args: Vec<Value>,
    ) -> Result<Option<Value>, RunError> {
        let Some(rid) = self.free_function_rid(helper) else {
            return Ok(None);
        };
        let args = args.into_iter().map(|arg| self.proto_box(arg)).collect();
        self.call(rid, args, None).map(Some)
    }

    /// The observable form of a String method handed a regexp (kinds as in
    /// `string_symbol_dispatch`: 0 match, 1 replace, 2 search, 3 split, 5
    /// replaceAll). `None` when the native matcher answers identically: `exec`
    /// is the built-in one and, for split, no species can be consulted.
    pub(crate) fn regexp_string_method(
        &mut self,
        kind: i64,
        regex: zun_gc::Obj,
        input: &zun_core::ZStr,
        extra: &Value,
    ) -> Result<Option<Value>, RunError> {
        let helper = match kind {
            0 => "__zunRegExpMatch",
            1 | 5 => "__zunRegExpReplace",
            2 => "__zunRegExpSearch",
            3 => "__zunRegExpSplit",
            _ => return Ok(None),
        };
        if self.regexp_user_exec(regex)?.is_none()
            && !(kind == 3 && Self::native_chain_constructor(regex).is_some())
        {
            return Ok(None);
        }
        let mut args = vec![Value::Object(regex), Value::Str(input.clone())];
        match kind {
            1 | 5 => args.push(extra.clone()),
            // A negative limit is how an absent one arrives.
            3 => args.push(match extra {
                Value::Float(n, _) if *n < 0.0 => Value::Void,
                Value::Int(n, _) if *n < 0 => Value::Void,
                other => other.clone(),
            }),
            _ => {}
        }
        self.regexp_protocol(helper, args)
    }

    pub(super) fn col_regexp(&mut self, name: &str, args: &[Value]) -> Result<Value, RunError> {
        match name {
            "regexpNew" => {
                let pattern = args.first().ok_or(RunError::BadToken)?;
                let flags = args.get(1).cloned().unwrap_or(Value::Void);
                self.regexp_construct(pattern, &flags)
            }
            "regexpExec" => {
                let object =
                    object(args.first().ok_or(RunError::BadToken)?).ok_or(RunError::BadToken)?;
                let input = match args.get(1).ok_or(RunError::BadToken)? {
                    Value::Str(input) => input.clone(),
                    _ => return Err(RunError::BadToken),
                };
                match zun_gc::with_current_heap_mut(|heap| heap.regex_exec_stateful(object, &input))
                    .ok_or(RunError::BadToken)?
                    .map_err(|error| RunError::Native(error.to_string()))?
                {
                    Some(array) => Ok(Value::Object(array)),
                    None => Ok(Value::Null),
                }
            }
            "regexpTest" => {
                let object =
                    object(args.first().ok_or(RunError::BadToken)?).ok_or(RunError::BadToken)?;
                zun_gc::root!(object = object);
                let input: zun_core::ZStr = match args.get(1).ok_or(RunError::BadToken)? {
                    Value::Str(input) => input.clone(),
                    other => self.dyn_to_string(other)?.into(),
                };
                let object = object.get();
                if self.regexp_user_exec(object)?.is_some() {
                    let call = vec![Value::Object(object), Value::Str(input.clone())];
                    if let Some(found) = self.regexp_protocol("__zunRegExpTest", call)? {
                        return unbox_arg(&found);
                    }
                }
                Ok(Value::Bool(
                    zun_gc::with_current_heap_mut(|heap| heap.regex_test_stateful(object, &input))
                        .ok_or(RunError::BadToken)?
                        .map_err(|error| RunError::Native(error.to_string()))?,
                ))
            }
            "regexpLastIndex" => {
                let object =
                    object(args.first().ok_or(RunError::BadToken)?).ok_or(RunError::BadToken)?;
                let value = zun_gc::with_current_heap(|heap| heap.regex_last_index_any(object))
                    .ok_or(RunError::BadToken)?;
                Ok(Value::Any(value))
            }
            "regexpSetLastIndex" => {
                let object =
                    object(args.first().ok_or(RunError::BadToken)?).ok_or(RunError::BadToken)?;
                let value = args.get(1).ok_or(RunError::BadToken)?.clone();
                let any = zun_gc::with_current_heap_mut(|heap| value.box_any(heap))
                    .ok_or(RunError::BadToken)?;
                zun_gc::with_current_heap_mut(|heap| heap.regex_assign_last_index(object, any))
                    .map_err(|error| RunError::Native(error.to_string()))?;
                Ok(Value::Any(any))
            }
            "regexpReplaceAllGuard" => {
                let regex =
                    object(args.first().ok_or(RunError::BadToken)?).ok_or(RunError::BadToken)?;
                let global = zun_gc::with_current_heap(|heap| {
                    heap.regex_flags(regex).map(|flags| flags.contains('g'))
                })
                .ok_or(RunError::BadToken)?;
                if !global {
                    return Err(RunError::Native(
                        "TypeError: replaceAll must be called with a global RegExp".into(),
                    ));
                }
                Ok(Value::Object(regex))
            }
            "regexpMatch" => {
                let object =
                    object(args.first().ok_or(RunError::BadToken)?).ok_or(RunError::BadToken)?;
                let input = match args.get(1).ok_or(RunError::BadToken)? {
                    Value::Str(input) => input.clone(),
                    _ => return Err(RunError::BadToken),
                };
                let global = zun_gc::with_current_heap(|heap| {
                    heap.regex_flags(object).map(|flags| flags.contains('g'))
                })
                .ok_or(RunError::BadToken)?;
                let found = if global {
                    zun_gc::with_current_heap_mut(|heap| {
                        match heap.regex_store_last_index(object, 0.0) {
                            Ok(()) => heap.regex_match_global(object, &input),
                            Err(error) => Some(Err(error)),
                        }
                    })
                } else {
                    zun_gc::with_current_heap_mut(|heap| heap.regex_exec(object, &input))
                }
                .ok_or(RunError::BadToken)?
                .map_err(|error| RunError::Native(error.to_string()))?;
                match found {
                    Some(array) => Ok(Value::Object(array)),
                    None => Ok(Value::Null),
                }
            }
            "stringMatchAll" => {
                let object =
                    object(args.first().ok_or(RunError::BadToken)?).ok_or(RunError::BadToken)?;
                let input = match args.get(1).ok_or(RunError::BadToken)? {
                    Value::Str(input) => input.clone(),
                    _ => return Err(RunError::BadToken),
                };
                // ECMAScript requires the `g` flag; V8/Node throw a TypeError
                // otherwise. Surface it as a native error (project convention).
                let global = zun_gc::with_current_heap(|heap| {
                    heap.regex_flags(object).map(|flags| flags.contains('g'))
                })
                .ok_or(RunError::BadToken)?;
                if !global {
                    return Err(RunError::Native(
                        "matchAll must be called with a global RegExp (the `g` flag)".into(),
                    ));
                }
                let array =
                    zun_gc::with_current_heap_mut(|heap| heap.regex_exec_all(object, &input))
                        .ok_or(RunError::BadToken)?
                        .map_err(|error| RunError::Native(error.to_string()))?;
                Ok(Value::Object(array))
            }
            "regexpIsMatch" => {
                let object =
                    object(args.first().ok_or(RunError::BadToken)?).ok_or(RunError::BadToken)?;
                let input = match args.get(1).ok_or(RunError::BadToken)? {
                    Value::Str(input) => input,
                    _ => return Err(RunError::BadToken),
                };
                Ok(Value::Bool(
                    zun_gc::with_current_heap(|heap| heap.regex_is_match(object, input))
                        .ok_or(RunError::BadToken)?
                        .map_err(|error| RunError::Native(error.to_string()))?,
                ))
            }
            "regexpSearch" | "regexpSplit" | "regexpSplitLimit" | "regexpReplace" => {
                let object =
                    object(args.first().ok_or(RunError::BadToken)?).ok_or(RunError::BadToken)?;
                let input = match args.get(1).ok_or(RunError::BadToken)? {
                    Value::Str(input) => input.clone(),
                    _ => return Err(RunError::BadToken),
                };
                match name {
                    "regexpSearch" => {
                        let index =
                            zun_gc::with_current_heap(|heap| heap.regex_search(object, &input))
                                .ok_or(RunError::BadToken)?
                                .map_err(|error| RunError::Native(error.to_string()))?;
                        Ok(Value::Int(index, zun_il::NumKind::I32))
                    }
                    "regexpSplit" | "regexpSplitLimit" => {
                        let limit = match (name, args.get(2)) {
                            ("regexpSplitLimit", Some(Value::Int(n, _))) => {
                                Some((*n as u64 & 0xFFFF_FFFF) as usize)
                            }
                            _ => None,
                        };
                        let array = zun_gc::with_current_heap_mut(|heap| {
                            heap.regex_split(object, &input, limit)
                        })
                        .ok_or(RunError::BadToken)?
                        .map_err(|error| RunError::Native(error.to_string()))?;
                        Ok(Value::Object(array))
                    }
                    _ => {
                        let replacement = match args.get(2).ok_or(RunError::BadToken)? {
                            Value::Str(text) => text.clone(),
                            _ => return Err(RunError::BadToken),
                        };
                        let result = zun_gc::with_current_heap_mut(|heap| {
                            heap.regex_replace_first(object, &input, &replacement)
                        })
                        .ok_or(RunError::BadToken)?
                        .map_err(|error| RunError::Native(error.to_string()))?;
                        zun_gc::with_current_heap_mut(|heap| {
                            if heap
                                .regex_flags(object)
                                .is_some_and(|flags| flags.contains('g'))
                            {
                                heap.regex_store_last_index(object, 0.0)
                            } else {
                                Ok(())
                            }
                        })
                        .map_err(|error| RunError::Native(error.to_string()))?;
                        Ok(Value::Str(result.into()))
                    }
                }
            }
            "regexpSource" => {
                let object =
                    object(args.first().ok_or(RunError::BadToken)?).ok_or(RunError::BadToken)?;
                let source =
                    zun_gc::with_current_heap(|heap| heap.regex_source(object).map(str::to_owned))
                        .ok_or(RunError::BadToken)?;
                Ok(Value::Str(escape_regex_source(&source).into()))
            }
            "regexpFlags" | "regexpFlag" => {
                let object =
                    object(args.first().ok_or(RunError::BadToken)?).ok_or(RunError::BadToken)?;
                let flags =
                    zun_gc::with_current_heap(|heap| heap.regex_flags(object).map(str::to_owned))
                        .ok_or(RunError::BadToken)?;
                if name == "regexpFlags" {
                    // The `flags` accessor reports canonical (alphabetical
                    // by spec order) `dgimsuvy`.
                    return Ok(Value::Str(zun_core::ordered_flags(&flags).into()));
                }
                let flag = match args.get(1) {
                    Some(Value::Str(text)) => match &**text {
                        "hasIndices" => 'd',
                        "global" => 'g',
                        "ignoreCase" => 'i',
                        "multiline" => 'm',
                        "dotAll" => 's',
                        "unicode" => 'u',
                        "unicodeSets" => 'v',
                        "sticky" => 'y',
                        _ => return Err(RunError::BadToken),
                    },
                    _ => return Err(RunError::BadToken),
                };
                Ok(Value::Bool(flags.contains(flag)))
            }
            _ => Err(RunError::BadToken),
        }
    }
}
